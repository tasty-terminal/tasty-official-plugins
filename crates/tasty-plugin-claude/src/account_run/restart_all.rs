//! 실행 중인 로컬 Claude를 기본 계정으로 한꺼번에 다시 띄운다.

use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tasty_plugin_agent_common::accounts::{AccountArg, DefaultAccount};
use tasty_plugin_sdk::{IpcMethodError, i18n::Translator};

use super::meta;
use super::remote::{self, Place};
use super::resolve::store;

/// `claude.accounts_restart_all`: 세션이 있고 입력을 기다리는 로컬 Claude를 기본 계정으로 재개한다.
///
/// 작업 중이거나 승인을 기다리는 세션은 끊지 않고 `busy`로 센다. 이미 기본 계정이면 건드리지 않는다. 한
/// surface의 실패는 나머지를 막지 않는다. 다른 계정의 대화를 이을지는 Claude Code가 터미널에서 사용자에게 묻는다.
pub(crate) fn restart_all<H: crate::reboot::RebootHost>(
    inflight: &Arc<Mutex<HashSet<u32>>>,
    host: &H,
    data_dir: Option<&Path>,
    tr: &Translator,
) -> Result<Value, IpcMethodError> {
    let dir = data_dir.ok_or_else(|| IpcMethodError::new(tr.t("claude.accounts.no_data")))?;
    let list = store(dir).list(None).map_err(|e| {
        IpcMethodError::new(tr.t_fmt("claude.accounts.list_failed", &format!("{e:?}")))
    })?;
    let default = match list.default {
        DefaultAccount::SystemDefault => AccountArg::SystemDefault,
        DefaultAccount::Account(id) => AccountArg::Id(id),
    };
    let surfaces = host
        .call("surface.list", json!({}))
        .map_err(IpcMethodError::from)?;
    let ids = surfaces
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s.get("id").and_then(Value::as_u64))
        .filter_map(|id| u32::try_from(id).ok());
    let (mut restarted, mut busy, mut failed) = (Vec::new(), Vec::new(), Vec::new());
    for surface in ids {
        let Some(session) = running_session(host, surface) else {
            continue;
        };
        if !matches!(remote::place_of(host, surface, tr), Ok(Place::Local)) {
            continue;
        }
        let current = meta::read_session_account(host, surface, &session)
            .unwrap_or(Ok(AccountArg::SystemDefault));
        if current.as_ref() == Ok(&default) {
            continue;
        }
        let state = host.call("terminal.state", json!({ "surface": surface }));
        if state
            .ok()
            .and_then(|s| s["state"].as_str().map(|s| s == "idle"))
            != Some(true)
        {
            busy.push(surface);
            continue;
        }
        let params = json!({ "surface": surface, "account": default.as_arg(), "delay": 0 });
        let done = crate::remote::refuse_public(host, "reboot", &params, tr).and_then(|()| {
            crate::reboot::reboot_surface(inflight, host, surface, &params, data_dir, tr)
        });
        match done {
            Ok(_) => restarted.push(surface),
            Err(e) => failed.push(json!({ "surface_id": surface, "error": e.message })),
        }
    }
    let message = tr.t_args(
        "claude.accounts.restart_all_done",
        &[
            &restarted.len().to_string(),
            &busy.len().to_string(),
            &failed.len().to_string(),
        ],
    );
    Ok(json!({
        "account": default.as_arg(),
        "restarted": restarted,
        "busy": busy,
        "failed": failed,
        "message": message,
    }))
}

/// 전경에서 도는 Claude의 세션 ID.
pub(crate) fn running_session<H: tasty_plugin_agent_common::host_call::HostCall>(
    host: &H,
    surface: u32,
) -> Option<String> {
    let session = host
        .call(
            "surface.meta.get",
            json!({ "surface_id": surface, "key": "claude-session-id" }),
        )
        .ok()?["value"]
        .as_str()
        .filter(|s| !s.is_empty())?
        .to_owned();
    let front = host
        .call(
            "surface.foreground_process",
            json!({ "surface_id": surface }),
        )
        .ok()?;
    let name = front["name"].as_str()?;
    let claude = crate::auto_resume::is_claude_process_name(name)
        || super::entry::owned_helper_foreground(host, surface, name, front["pid"].as_u64());
    claude.then_some(session)
}
