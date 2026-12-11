//! 플러그인 쪽 계정 해석: helper의 `account-run` 호출과 실행 줄을 만들 때의 계정 확정.
//!
//! 해석에 실패하면 다른 계정으로 대체하지 않는다. 알림 1건을 내고 오류를 돌려주며, helper는 자식
//! `claude`를 띄우지 않고 끝난다.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::{Value, json};
use tasty_plugin_agent_common::accounts::{
    AccountArg, AccountId, AccountList, AccountStatus, AccountStore, DefaultAccount, ShareError,
};
use tasty_plugin_agent_common::host_call::HostCall;
use tasty_plugin_sdk::{IpcMethodError, i18n::Translator};

use super::auth::{self, Finding};
use super::meta::{self, RunRecord};
use super::spec::{self, Judged, RootView, Unsupported};

/// 계정 저장소. 플러그인 데이터 폴더 아래 `accounts`다.
pub(crate) fn store(data_dir: &Path) -> AccountStore {
    AccountStore::new(data_dir.join("accounts"))
}

/// 플러그인 프로세스 안에서 한 번만 내는 알림의 표지.
#[derive(Default)]
pub(crate) struct Notices {
    seen: Mutex<HashSet<String>>,
}

impl Notices {
    /// 처음 보는 표지면 true.
    pub(crate) fn first(&self, key: &str) -> bool {
        tasty_utils::poison::recover_mutex(self.seen.lock(), "claude account notices", &POISONED)
            .insert(key.to_owned())
    }
}

static POISONED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 실패 알림을 내고 같은 문구의 오류를 돌려준다.
pub(crate) fn refuse<H: HostCall>(
    host: &H,
    surface_id: Option<u32>,
    tr: &Translator,
    body: String,
) -> IpcMethodError {
    notify(host, surface_id, tr, &body);
    IpcMethodError::new(body)
}

fn notify<H: HostCall>(host: &H, surface_id: Option<u32>, tr: &Translator, body: &str) {
    let mut params = json!({ "title": tr.t("claude.accounts.run_title"), "body": body });
    if let Some(sid) = surface_id {
        params["surface_id"] = json!(sid);
    }
    if let Err(e) = host.call("notification.create", params) {
        tracing::warn!("claude account notification failed: {e}");
    }
}

/// 알림에 쓰는 계정 이름. 목록에 이름이 있으면 `이름 (ID)`다.
pub(crate) fn display(account: &AccountArg, list: Option<&AccountList>) -> String {
    match account {
        AccountArg::SystemDefault => "System default".to_owned(),
        AccountArg::Id(id) => match list.and_then(|l| l.rows.iter().find(|r| &r.id == id)) {
            Some(row) => format!("{} ({id})", row.name),
            None => id.to_string(),
        },
    }
}

/// 계정 값을 해석한다. 형식이 틀리면 알림 없이 인자 오류다.
pub(crate) fn parse_account(value: &str, tr: &Translator) -> Result<AccountArg, IpcMethodError> {
    AccountArg::parse(value).ok_or_else(|| {
        IpcMethodError::invalid_params(&tr.t_fmt("claude.accounts.invalid_account", value))
    })
}

/// 실행 줄을 만들 때 쓸 계정.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Launcher {
    /// 계정 기능이 꺼졌다(플러그인 데이터 폴더 없음). 지금 줄(`claude …`)을 쓴다.
    Direct,
    /// helper 줄.
    Helper {
        program: String,
        account: AccountArg,
    },
}

/// 계정이 정해지지 않았을 때 쓰는 규칙.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Fallback {
    /// 새 실행: 기본 계정, 기본이 System default거나 없으면 System default.
    Default,
    /// 기존 실행의 승계: 기록이 없으면 System default.
    Recorded(Option<meta::Recorded>),
}

/// 실행 줄에 쓸 계정을 정한다. 등록 계정은 목록에 있어야 한다(해석의 나머지는 helper 기동 때 한다).
pub(crate) fn launcher<H: HostCall>(
    host: &H,
    surface_id: Option<u32>,
    data_dir: Option<&Path>,
    explicit: Option<&str>,
    fallback: Fallback,
    tr: &Translator,
) -> Result<Launcher, IpcMethodError> {
    let explicit = explicit
        .filter(|v| !v.is_empty())
        .map(|v| parse_account(v, tr))
        .transpose()?;
    let Some(data_dir) = data_dir else {
        // 등록 계정을 쓰던 실행을 잇는 경우도 System default로 대체하지 않는다.
        let needs_account = match (&explicit, &fallback) {
            (Some(AccountArg::Id(_)), _) => true,
            (None, Fallback::Recorded(Some(recorded))) => {
                !matches!(recorded, Ok(AccountArg::SystemDefault))
            }
            _ => false,
        };
        if needs_account {
            return Err(refuse(
                host,
                surface_id,
                tr,
                tr.t("claude.accounts.unavailable").to_owned(),
            ));
        }
        return Ok(Launcher::Direct);
    };
    let needs_list = match (&explicit, &fallback) {
        (Some(AccountArg::Id(_)), _) => true,
        (Some(AccountArg::SystemDefault), _) => false,
        (None, Fallback::Default) => true,
        (None, Fallback::Recorded(recorded)) => matches!(recorded, Some(Ok(AccountArg::Id(_)))),
    };
    let list = if needs_list {
        Some(store(data_dir).list(None).map_err(|e| {
            refuse(
                host,
                surface_id,
                tr,
                tr.t_fmt("claude.accounts.store_failed", &format!("{e:?}")),
            )
        })?)
    } else {
        None
    };
    let account = match (explicit, fallback) {
        (Some(account), _) => account,
        (None, Fallback::Default) => match list.as_ref().map(|l| &l.default) {
            Some(DefaultAccount::Account(id)) => AccountArg::Id(id.clone()),
            _ => AccountArg::SystemDefault,
        },
        (None, Fallback::Recorded(None)) => AccountArg::SystemDefault,
        (None, Fallback::Recorded(Some(Ok(account)))) => account,
        (None, Fallback::Recorded(Some(Err(raw)))) => {
            return Err(refuse(
                host,
                surface_id,
                tr,
                tr.t_fmt("claude.accounts.invalid_account", &raw),
            ));
        }
    };
    if let AccountArg::Id(id) = &account
        && !list
            .as_ref()
            .is_some_and(|l| l.rows.iter().any(|r| &r.id == id))
    {
        return Err(refuse(
            host,
            surface_id,
            tr,
            tr.t_fmt("claude.accounts.missing", id.as_str()),
        ));
    }
    let program = super::line::helper_program().map_err(|e| {
        refuse(
            host,
            surface_id,
            tr,
            tr.t_fmt("claude.accounts.helper_unavailable", &e.to_string()),
        )
    })?;
    Ok(Launcher::Helper { program, account })
}

/// `claude.account_run`의 입력.
struct RunParams {
    surface_id: Option<u32>,
    account: AccountArg,
    run_id: String,
    pid: u32,
    cwd: PathBuf,
    root: RootView,
    settings: Vec<String>,
}

fn parse_params(params: &Value, tr: &Translator) -> Result<RunParams, IpcMethodError> {
    let bad =
        |key: &str| IpcMethodError::invalid_params(&tr.t_fmt("claude.accounts.bad_param", key));
    let str_of = |key: &str| params.get(key).and_then(Value::as_str);
    let account = parse_account(str_of("account").ok_or_else(|| bad("account"))?, tr)?;
    let run_id = str_of("run_id")
        .filter(|v| super::line::is_run_id(v))
        .ok_or_else(|| bad("run_id"))?
        .to_owned();
    let pid = params
        .get("pid")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .ok_or_else(|| bad("pid"))?;
    let cwd = str_of("cwd")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or_else(|| bad("cwd"))?;
    let root = match (str_of("root"), str_of("root_unsupported")) {
        (Some(path), None) if Path::new(path).is_absolute() => RootView::Path(PathBuf::from(path)),
        (None, Some(kind)) => RootView::Unsupported(
            Unsupported::from_arg(kind).ok_or_else(|| bad("root_unsupported"))?,
        ),
        _ => return Err(bad("root")),
    };
    let settings = match str_of("settings_json") {
        Some(raw) => serde_json::from_str::<Vec<String>>(raw).map_err(|_| bad("settings_json"))?,
        None => Vec::new(),
    };
    let surface_id = params
        .get("surface")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok());
    Ok(RunParams {
        surface_id,
        account,
        run_id,
        pid,
        cwd,
        root,
        settings,
    })
}

/// helper가 자식 `claude`를 띄우기 직전에 부르는 내부 메서드. 등록 계정이면 공유 링크를 맞추고 그
/// 계정 홈을 돌려준다(`{"home": <경로>}`). System default면 `{"home": null}`이다. 성공하면 실행 메타를 쓴다.
pub(crate) fn handle_account_run<H: HostCall>(
    host: &H,
    params: &Value,
    data_dir: Option<&Path>,
    notices: &Notices,
    tr: &Translator,
) -> Result<Value, IpcMethodError> {
    handle_account_run_in(host, params, data_dir, &spec::root_from_env(), notices, tr)
}

/// [`handle_account_run`]에서 플러그인 쪽 구성 폴더(`plugin_root`)를 받는 판. 시험이 격리 루트를 넘긴다.
pub(crate) fn handle_account_run_in<H: HostCall>(
    host: &H,
    params: &Value,
    data_dir: Option<&Path>,
    plugin_root: &RootView,
    notices: &Notices,
    tr: &Translator,
) -> Result<Value, IpcMethodError> {
    let run = parse_params(params, tr)?;
    let sid = run.surface_id;
    let home = match &run.account {
        AccountArg::SystemDefault => {
            if let (RootView::Path(helper), RootView::Path(plugin)) = (&run.root, plugin_root)
                && !spec::same_root(helper, plugin)
            {
                tracing::info!(
                    "claude account-run: System default in a terminal whose Claude folder {} differs from Tasty's {}",
                    helper.display(),
                    plugin.display()
                );
            }
            None
        }
        AccountArg::Id(id) => Some(prepare_account(
            host,
            &run,
            id,
            data_dir,
            plugin_root,
            notices,
            tr,
        )?),
    };
    warn_old_hooks(host, &run, plugin_root, notices, tr);
    if let Some(sid) = sid {
        meta::write_last_account(host, sid, &run.account);
        meta::write_run(
            host,
            sid,
            &RunRecord {
                run_id: run.run_id.clone(),
                account: run.account.clone(),
                pid: run.pid,
                pid_start: meta::process_start(run.pid),
                ended: false,
            },
        );
    }
    Ok(json!({ "home": home.map(|h| h.to_string_lossy().into_owned()) }))
}

/// 이 실행이 읽을 사용자 설정·`--settings`에 실행 표지 없는 Tasty 훅이 있으면 플러그인 프로세스당 한 번
/// 알린다. 실행은 막지 않는다. 그 훅은 앞 실행의 늦은 훅을 가리지 못하므로 훅을 다시 설치하라고 안내한다.
fn warn_old_hooks<H: HostCall>(
    host: &H,
    run: &RunParams,
    plugin_root: &RootView,
    notices: &Notices,
    tr: &Translator,
) {
    let root = match (&run.root, plugin_root) {
        (RootView::Path(path), _) | (_, RootView::Path(path)) => {
            Some(crate::install::claude_settings_path(path))
        }
        _ => None,
    };
    let old = root
        .map(auth::Source::File)
        .into_iter()
        .chain(auth::given(&run.settings, &run.cwd))
        .filter_map(|source| auth::read(&source))
        .any(|value| crate::install::has_hooks_without_run_marker(&value));
    if old && notices.first("old_hooks") {
        notify(host, run.surface_id, tr, tr.t("claude.accounts.old_hooks"));
    }
}

/// 등록 계정 실행을 준비한다. 공유 루트 일치, 계정 상태, 공유 링크, 설정 인증을 차례로 본다.
fn prepare_account<H: HostCall>(
    host: &H,
    run: &RunParams,
    id: &AccountId,
    data_dir: Option<&Path>,
    plugin_root: &RootView,
    notices: &Notices,
    tr: &Translator,
) -> Result<PathBuf, IpcMethodError> {
    let sid = run.surface_id;
    let Some(data_dir) = data_dir else {
        return Err(refuse(
            host,
            sid,
            tr,
            tr.t("claude.accounts.unavailable").to_owned(),
        ));
    };
    let store = store(data_dir);
    let list = store.list(Some(&spec::status)).map_err(|e| {
        refuse(
            host,
            sid,
            tr,
            tr.t_fmt("claude.accounts.store_failed", &format!("{e:?}")),
        )
    })?;
    let who = display(&run.account, Some(&list));
    let Some(row) = list.rows.iter().find(|r| &r.id == id) else {
        return Err(refuse(
            host,
            sid,
            tr,
            tr.t_fmt("claude.accounts.missing", id.as_str()),
        ));
    };
    let helper_root = match &run.root {
        RootView::Path(path) => path.clone(),
        RootView::Unsupported(_) => {
            return Err(refuse(
                host,
                sid,
                tr,
                tr.t_fmt("claude.accounts.root_unsupported_terminal", &who),
            ));
        }
    };
    let root = match plugin_root {
        RootView::Path(path) => path.clone(),
        RootView::Unsupported(_) => {
            return Err(refuse(
                host,
                sid,
                tr,
                tr.t_fmt("claude.accounts.root_unsupported_tasty", &who),
            ));
        }
    };
    if !spec::same_root(&helper_root, &root) {
        return Err(refuse(
            host,
            sid,
            tr,
            tr.t_args(
                "claude.accounts.root_mismatch",
                &[
                    &who,
                    &helper_root.display().to_string(),
                    &root.display().to_string(),
                ],
            ),
        ));
    }
    if matches!(
        row.status,
        AccountStatus::Unreadable | AccountStatus::Expired
    ) {
        return Err(refuse(
            host,
            sid,
            tr,
            tr.t_fmt("claude.accounts.unreadable", &who),
        ));
    }
    let ready = store
        .ensure_shared_home(id, &root, &spec::share_spec())
        .map_err(|e| refuse(host, sid, tr, share_error_text(&e, &who, tr)))?;
    match spec::judge(&ready.report) {
        Judged::Refuse { item, state } => {
            return Err(refuse(
                host,
                sid,
                tr,
                tr.t_args("claude.accounts.share_required", &[&who, &item, &state]),
            ));
        }
        Judged::Run { warn } => {
            let fresh: Vec<String> = warn
                .iter()
                .filter(|(name, state)| notices.first(&format!("share:{id}:{name}:{state}")))
                .map(|(name, state)| format!("{name} ({state})"))
                .collect();
            if !fresh.is_empty() {
                notify(
                    host,
                    sid,
                    tr,
                    &tr.t_args("claude.accounts.share_partial", &[&who, &fresh.join(", ")]),
                );
            }
        }
    }
    let findings = auth::scan(&auth::sources(&root, &run.settings, &run.cwd));
    if let Some(finding) = findings.first() {
        let body = match finding {
            Finding::Keys { source, keys } => tr.t_args(
                "claude.accounts.settings_auth",
                &[&who, source, &keys.join(", ")],
            ),
            Finding::Unreadable { source, error } => tr.t_args(
                "claude.accounts.settings_unreadable",
                &[&who, source, error],
            ),
        };
        return Err(refuse(host, sid, tr, body));
    }
    Ok(store.home_path(id))
}

fn share_error_text(err: &ShareError, who: &str, tr: &Translator) -> String {
    match err {
        ShareError::Blocked { report } => {
            let items: Vec<&str> = report
                .items
                .iter()
                .filter(|i| {
                    matches!(
                        i.state,
                        tasty_plugin_agent_common::accounts::ShareState::SeparateLinked { .. }
                    )
                })
                .map(|i| i.name.as_str())
                .collect();
            tr.t_args("claude.accounts.share_blocked", &[who, &items.join(", ")])
        }
        other => tr.t_args(
            "claude.accounts.share_failed",
            &[who, &format!("{other:?}")],
        ),
    }
}
