//! 명시 재개: surface의 세션을 고른 계정으로 다시 띄운다. 기록은 공유 `projects/`에 있어 옮기지 않는다.

use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tasty_plugin_agent_common::accounts::{AccountArg, AccountRef};
use tasty_plugin_agent_common::host_call::HostCall;
use tasty_plugin_agent_common::remote_attach::AttachOrigin;
use tasty_plugin_sdk::{IpcMethodError, i18n::Translator};

use super::meta;
use super::remote::{self, Place};
use super::resolve::{parse_account, store};

fn ref_json(account: &AccountRef) -> Value {
    match account {
        AccountRef::SystemDefault => json!({ "account": "system", "name": "System default" }),
        AccountRef::Account { id, name } => json!({ "account": id.as_str(), "name": name }),
    }
}

/// `claude.accounts_resume_targets {surface}`: 지금 세션의 계정과 재개에 고를 수 있는 계정.
///
/// 지금 계정은 그 세션과 함께 기록된 계정이다(기록 없음 = System default). 그 계정이 목록에서 지워졌으면
/// `missing: true`로 알린다.
///
/// 원격 출처 호출(서버)이면 host가 확인한 대상 자식으로 답하고 서버 이름을 싣는다. 이 Tasty의 mirror surface면
/// 그 서버에 묻는다([`super::remote`]).
pub(crate) fn targets<H: HostCall>(
    host: &H,
    params: &Value,
    data_dir: Option<&Path>,
    tr: &Translator,
) -> Result<Value, IpcMethodError> {
    if let Some(origin) = AttachOrigin::of(params) {
        let surface_id = remote::origin_surface(host, &origin, tr)?;
        return targets_of(host, surface_id, data_dir, tr).map(remote::with_host);
    }
    let surface_id = crate::handlers::require_target_surface(params, tr)?;
    match remote::place_of(host, surface_id, tr)? {
        Place::Local => targets_of(host, surface_id, data_dir, tr),
        place => remote::resume_targets(host, surface_id, place, tr),
    }
}

/// 이 Tasty(서버면 서버)의 surface 재개 대상.
fn targets_of<H: HostCall>(
    host: &H,
    surface_id: u32,
    data_dir: Option<&Path>,
    tr: &Translator,
) -> Result<Value, IpcMethodError> {
    let data_dir = data_dir.ok_or_else(|| IpcMethodError::new(tr.t("claude.accounts.no_data")))?;
    let session_id = host
        .call(
            "surface.meta.get",
            json!({ "surface_id": surface_id, "key": "claude-session-id" }),
        )
        .map_err(IpcMethodError::from)?
        .get("value")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .ok_or_else(|| {
            IpcMethodError::new(
                tr.t_fmt("claude.reboot.no_active_session", &surface_id.to_string()),
            )
        })?;
    let current = match meta::read_session_account(host, surface_id, &session_id) {
        None => AccountArg::SystemDefault,
        Some(Ok(account)) => account,
        Some(Err(raw)) => {
            return Err(IpcMethodError::new(
                tr.t_fmt("claude.accounts.invalid_account", &raw),
            ));
        }
    };
    let list = store(data_dir).list(None).map_err(|e| {
        IpcMethodError::new(tr.t_fmt("claude.accounts.list_failed", &format!("{e:?}")))
    })?;
    let current = match AccountRef::resolve(&current, &list) {
        Some(found) => ref_json(&found),
        None => json!({ "account": current.as_arg(), "name": null, "missing": true }),
    };
    let choices: Vec<Value> = std::iter::once(AccountRef::SystemDefault)
        .chain(list.rows.iter().map(|row| AccountRef::Account {
            id: row.id.clone(),
            name: row.name.clone(),
        }))
        .map(|r| ref_json(&r))
        .collect();
    Ok(json!({
        "surface_id": surface_id,
        "session_id": session_id,
        "current": current,
        "choices": choices,
    }))
}

/// 계정 인자(`account`) 검사. 비었거나 형식이 틀리면 인자 오류다.
pub(crate) fn require_account<'a>(
    params: &'a Value,
    tr: &Translator,
) -> Result<&'a str, IpcMethodError> {
    let value = params
        .get("account")
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| {
            IpcMethodError::invalid_params(&tr.t_fmt("claude.accounts.bad_param", "account"))
        })?;
    parse_account(value, tr).map(|_| value)
}

/// `claude.accounts_resume_with {surface, account}`: 계정 인자를 반드시 받는 reboot다. 같은 진행 중 집합을 쓴다.
///
/// 원격 출처 호출(서버)이면 host가 확인한 대상 자식을 재개한다. 이 Tasty의 원격 자식이면 서버에 보내고, 일반
/// mirror면 서버의 그 surface를 가릴 수 없어 거절한다.
pub(crate) fn resume_with<H: crate::reboot::RebootHost>(
    inflight: &Arc<Mutex<HashSet<u32>>>,
    host: &H,
    params: &Value,
    data_dir: Option<&Path>,
    tr: &Translator,
) -> Result<Value, IpcMethodError> {
    let account = require_account(params, tr)?;
    let surface_id = match AttachOrigin::of(params) {
        Some(origin) => remote::origin_surface(host, &origin, tr)?,
        None => {
            let surface_id = crate::handlers::require_target_surface(params, tr)?;
            // 공개 호출이 서버의 attach 원격 자식을 바꾸지 못하게 reboot과 같이 막는다.
            crate::remote::refuse_public(host, "reboot", params, tr)?;
            match remote::place_of(host, surface_id, tr)? {
                Place::Local => surface_id,
                place => return remote::resume_with(host, surface_id, place, account, tr),
            }
        }
    };
    let reboot = json!({ "surface": surface_id, "account": account });
    crate::reboot::reboot_surface(inflight, host, surface_id, &reboot, data_dir, tr)
}

/// `claude.accounts_list`. 원격 출처 호출(서버)이면 서버 이름을 싣고, `remote_surface`가 이 Tasty의 mirror surface면 그
/// 서버의 목록이다.
pub(crate) fn list<H: HostCall>(
    accounts: &super::commands::Accounts,
    host: &H,
    params: &Value,
    data_dir: Option<&Path>,
    tr: &Translator,
) -> Result<Value, IpcMethodError> {
    if AttachOrigin::of(params).is_some() {
        return accounts.list(host, data_dir, tr).map(remote::with_host);
    }
    if let Some(surface) = params
        .get("remote_surface")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
    {
        match remote::place_of(host, surface, tr)? {
            Place::Local => {}
            Place::Child { anchor } | Place::Mirror { anchor } => {
                return remote::list(host, anchor, tr);
            }
        }
    }
    accounts.list(host, data_dir, tr)
}
