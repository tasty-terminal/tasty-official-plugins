//! 계정 창 페이지의 요청 처리. 계정 명령과 같은 함수를 쓴다.

use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tasty_account_picker::Request;
use tasty_plugin_sdk::{IpcMethodError, i18n::Translator};

use super::commands::Accounts;

/// `sync`는 기본 계정을 바꾼 뒤 터미널 환경을 맞춘다(`shell_env::sync`).
pub(crate) fn request<H: crate::reboot::RebootHost>(
    request: &Request,
    accounts: &Accounts,
    rebooting: &Arc<Mutex<HashSet<u32>>>,
    host: &H,
    dir: Option<&Path>,
    sync: impl FnOnce(&Path),
    tr: &Translator,
) -> Result<Value, IpcMethodError> {
    match request {
        Request::List => accounts.list(host, dir, tr),
        Request::Select(id) => {
            let set = accounts.set_default(&json!({ "account": id }), dir, tr)?;
            if let Some(dir) = dir {
                sync(dir);
            }
            Ok(set)
        }
        Request::Add(name) => accounts.begin_login(host, &json!({ "name": name }), false, dir, tr),
        Request::Reauth(id) => accounts.begin_login(host, &json!({ "account": id }), true, dir, tr),
        Request::Restart => super::restart_all::restart_all(rebooting, host, dir, tr),
        Request::Status(job) => accounts.status(host, &json!({ "job": job }), dir, tr),
        Request::Cancel(job) => accounts.cancel(host, &json!({ "job": job }), dir, tr),
    }
}
