//! 터미널이 키 포커스를 받을 때, 그 안의 Claude가 기본 계정과 다른 이메일로 로그인돼 있으면 배너로 알린다.
//!
//! 이메일은 구성 폴더의 계정 파일([`spec::CLAUDE_JSON`]의 `oauthAccount.emailAddress`)에서 읽는다. 폴더가 달라도 이메일이 같으면
//! 알리지 않는다. 어느 쪽이든 이메일을 모르면 알리지 않는다.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use tasty_plugin_agent_common::accounts::{AccountArg, DefaultAccount};
use tasty_plugin_agent_common::host_call::HostCall;
use tasty_plugin_protocol::BannerCloseReason;
use tasty_plugin_sdk::{BannerDecl, BannerScopeKind, BannerTarget, HostHandle};
use tasty_plugin_sdk::{BannerSetContextCtx, BannerSizeHint, i18n::Translator};

use super::{meta, resolve, shell_env, spec};

const BANNER: &str = "account-mismatch";
/// 고를 동작이 없는 배너라 스스로 닫힌다.
const TTL_SECONDS: u32 = 10;
/// 제목 한 줄과 본문 두 줄.
const HEIGHT: u32 = 56;
/// 세션과 그 세션이 쓰는 구성 폴더.
pub(crate) const CONFIG_DIR_META_KEY: &str = "claude-config-dir";

/// 두 로그인의 이메일. 실행 중인 세션, 기본 계정 순서다.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Mismatch {
    pub running: String,
    pub default: String,
}

/// 구성 폴더와 계정 파일을 찾는 기준.
pub(crate) struct Places {
    /// 공유 루트(System default의 구성 폴더).
    pub root: PathBuf,
    /// System default의 계정 파일.
    pub root_json: PathBuf,
}

impl Places {
    /// `CLAUDE_CONFIG_DIR`이 없으면 계정 파일은 구성 폴더가 아니라 홈 바로 아래에 있다.
    fn from_env() -> Option<Places> {
        let spec::RootView::Path(root) = spec::root_from_env() else {
            return None;
        };
        let root_json = match shell_env::base_config_dir_from_env() {
            Some(_) => root.join(spec::CLAUDE_JSON),
            None => root.parent()?.join(spec::CLAUDE_JSON),
        };
        Some(Places { root, root_json })
    }

    fn email(&self, config_dir: &Path) -> Option<String> {
        let path = if config_dir == self.root {
            self.root_json.clone()
        } else {
            config_dir.join(spec::CLAUDE_JSON)
        };
        let value: Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
        value["oauthAccount"]["emailAddress"]
            .as_str()
            .filter(|e| !e.is_empty())
            .map(String::from)
    }
}

/// surface에서 도는 Claude의 이메일이 기본 계정과 다르면 둘을 돌려준다.
pub(crate) fn check<H: HostCall>(
    host: &H,
    surface: u32,
    data_dir: &Path,
    places: &Places,
) -> Option<Mismatch> {
    let session = super::restart_all::running_session(host, surface)?;
    let store = resolve::store(data_dir);
    let dir_of = |account: &AccountArg| match account {
        AccountArg::SystemDefault => places.root.clone(),
        AccountArg::Id(id) => store.home_path(id),
    };
    let recorded = host
        .call(
            "surface.meta.get",
            json!({ "surface_id": surface, "key": CONFIG_DIR_META_KEY }),
        )
        .ok()
        .and_then(|v| serde_json::from_str::<Value>(v["value"].as_str()?).ok())
        .filter(|v| v["session_id"] == session.as_str())
        .and_then(|v| v["dir"].as_str().map(PathBuf::from));
    let running = match recorded {
        Some(dir) => dir,
        None => dir_of(
            &meta::read_session_account(host, surface, &session)
                .unwrap_or(Ok(AccountArg::SystemDefault))
                .ok()?,
        ),
    };
    let default = match store.list(None).ok()?.default {
        DefaultAccount::SystemDefault => AccountArg::SystemDefault,
        DefaultAccount::Account(id) => AccountArg::Id(id),
    };
    let found = Mismatch {
        running: places.email(&running)?,
        default: places.email(&dir_of(&default))?,
    };
    (!found.running.eq_ignore_ascii_case(&found.default)).then_some(found)
}

/// 배너의 상태.
#[derive(Default)]
pub(crate) struct Watch {
    host: Option<HostHandle>,
    banners: tasty_account_picker::banner::Banners,
    /// surface마다 떠 있는 인스턴스와 그 내용.
    open: HashMap<u32, (u64, Mismatch)>,
    /// 사용자가 닫은 내용. 이메일이 바뀌기 전에는 그 surface에 다시 띄우지 않는다.
    dismissed: HashMap<u32, Mismatch>,
}

impl Watch {
    /// 배너를 선언한다. 시작할 때 한 번 부른다.
    pub(crate) fn start(&mut self, host: &HostHandle) {
        let decl = BannerDecl {
            scope_kind: BannerScopeKind::Surface,
            ttl_seconds: std::num::NonZeroU32::new(TTL_SECONDS),
            size_hint: std::num::NonZeroU32::new(HEIGHT).map(|height| BannerSizeHint { height }),
        };
        if let Err(e) = host.declare_banner(BANNER, decl) {
            tracing::warn!("claude account banner not declared: {e}");
        }
        self.host = Some(host.clone());
    }

    /// `surface.focused` 콜백 안에서 부른다. 호스트는 그 안에서만 배너를 받는다.
    pub(crate) fn focused(&mut self, surface: u32, data_dir: &Path, tr: &Translator) {
        let (Some(host), Some(places)) = (self.host.clone(), Places::from_env()) else {
            return;
        };
        let Some(found) = check(&host, surface, data_dir, &places) else {
            self.dismissed.remove(&surface);
            if let Some((instance, _)) = self.open.remove(&surface)
                && let Err(e) = host.close_banner(instance)
            {
                tracing::debug!("claude account banner not closed: {e}");
            }
            return;
        };
        if self.dismissed.get(&surface) == Some(&found) {
            return;
        }
        match host.show_banner(BANNER, BannerTarget::Surface(surface)) {
            Ok(instance) => {
                let body = tr.t_args(
                    "claude.accounts.mismatch_body",
                    &[&found.running, &found.default],
                );
                let title = tr.t("claude.accounts.mismatch_title").to_owned();
                self.banners.set(instance, title, body);
                self.open.insert(surface, (instance, found));
            }
            Err(e) => tracing::warn!("claude account banner not shown on s{surface}: {e}"),
        }
    }

    pub(crate) fn paint(&mut self, ctx: &BannerSetContextCtx) {
        self.banners.paint(ctx);
    }

    pub(crate) fn closed(&mut self, instance: u64, reason: BannerCloseReason) {
        self.banners.closed(instance);
        let surface = self
            .open
            .iter()
            .find(|(_, (id, _))| *id == instance)
            .map(|(surface, _)| *surface);
        if let Some(surface) = surface
            && let Some((_, found)) = self.open.remove(&surface)
            && reason == BannerCloseReason::UserClose
        {
            self.dismissed.insert(surface, found);
        }
    }
}
