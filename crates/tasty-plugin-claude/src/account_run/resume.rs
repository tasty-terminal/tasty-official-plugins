//! 명시 재개: surface의 세션을 고른 계정으로 다시 띄운다. 기록은 공유 `projects/`에 있어 옮기지 않는다.

use std::path::Path;

use serde_json::{Value, json};
use tasty_plugin_agent_common::accounts::{AccountArg, AccountRef};
use tasty_plugin_agent_common::host_call::HostCall;
use tasty_plugin_sdk::{IpcMethodError, i18n::Translator};

use super::meta;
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
pub(crate) fn targets<H: HostCall>(
    host: &H,
    params: &Value,
    data_dir: Option<&Path>,
    tr: &Translator,
) -> Result<Value, IpcMethodError> {
    let surface_id = crate::handlers::require_target_surface(params, tr)?;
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

/// `claude.accounts_resume_with {surface, account}`의 계정 값 검사. 재개 자체는 reboot 경로가 한다.
pub(crate) fn require_account(params: &Value, tr: &Translator) -> Result<(), IpcMethodError> {
    let value = params
        .get("account")
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| {
            IpcMethodError::invalid_params(&tr.t_fmt("claude.accounts.bad_param", "account"))
        })?;
    parse_account(value, tr).map(|_| ())
}
