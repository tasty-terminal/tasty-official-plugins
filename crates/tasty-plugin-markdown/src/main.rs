#![forbid(unsafe_code)]

//! Markdown 파일을 HTML로 렌더해 호스트 WebView에 표시한다.
//! 로컬 문서의 Mermaid 번들은 호스트가 지원하면 화면별로 등록해 재사용한다.
//! 파일 감시는 SDK의 file_watch를 사용하고, 링크 열기는 호스트에 요청한다.
//! 대용량 파일 확인과 파일 열기 팝업은 egui-mesh로 그린다.
//! 상세: docs/surfaces/markdown/index.md#내부-동작.

// 이유: 테스트의 let _ = 사용은 제품 코드의 오류 무시 목록에서 제외한다.
#![cfg_attr(test, allow(clippy::let_underscore_must_use))]

mod addr_nav;
mod browse;
mod mermaid_reg;
mod mirror_events;
mod new_window;
mod popup;
mod refresh;
mod render;
mod zoom;

/// 팝업 아이콘의 빌드 시점 SVG 변환 결과. 0..24 좌표의 경로를
/// baked_icon::draw에서 크기에 맞춰 그린다.
mod baked_icons {
    include!(concat!(env!("OUT_DIR"), "/plugin_icons.rs"));
}

use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc;
use tasty_plugin_protocol::ThemeWire;
use tasty_plugin_sdk::file_watch::{self, ContentDigest, WatchCmd};
use tasty_plugin_sdk::{
    BusHandle, CommandInvokeCtx, EventDispatchCtx, HostHandle, IpcMethodCtx, IpcMethodError,
    LogicalPx, Plugin, PluginEnv, PluginError, PopupClosedCtx, PopupDeclSpec, PopupInstances,
    PopupKeyboard, PopupOpenCtx, PopupOpenResult, PopupOutsideClick, PopupScopeKind,
    PopupSetContextCtx, PopupShowTarget, PopupSize, SurfaceCreateCtx, SurfaceRestoreCtx,
    SurfaceResult, Translator, WebviewNavigationAttemptCtx,
};
use tasty_type_appearance::theme::Theme;

#[cfg(test)]
use addr_nav::classify_navigate_run;
use addr_nav::{ADDR_RESULT_METHOD, AddrOutcome, NavAction, nav_action, spawn_addr_watch};
use browse::PickerOwner;
use popup::{
    FILE_PICKER_RESULT_EVENT, FileOpenState, FilePickerResultWire, LargeFileConfirm, PickerStart,
};
#[cfg(test)]
use refresh::{RefreshAction, SurfaceTarget, refresh_action};
#[cfg(any(unix, windows))]
use tasty_plugin_sdk::EguiMeshPopup;

const PLUGIN_ID: &str = "com.tasty.markdown";
const PLUGIN_VERSION: &str = env!("CARGO_PKG_VERSION");

/// 로컬 파일을 열 때 확인 팝업을 띄우는 기준(1 MiB 초과).
/// 전체 읽기 크기를 제한하는 상수는 아니다.
const LARGE_FILE_LIMIT_BYTES: u64 = 1024 * 1024;

/// 대용량 확인 팝업의 로컬 id. 플러그인이 그 문서의 surface를 대상으로 연다.
const LARGE_FILE_POPUP_ID: &str = "large-file-confirm";
/// 파일 열기 팝업의 로컬 id. 매니페스트 `convert_input_popup`이 이 id로 실행 중 선언을 찾고,
/// host가 변환 대상 surface에 연다.
const FILE_OPEN_POPUP_ID: &str = "file-open";

const FILE_CONVERT_POPUP_ID: &str = "file-convert";

/// `on_start`에서 선언하는 팝업. 모두 surface 범위 가운데에 열리고 바깥을 누르면 닫힌다.
/// 인스턴스는 하나이고 키를 받는다.
fn popup_decls() -> [(&'static str, PopupDeclSpec); 3] {
    let decl = |width: f32, height: f32| PopupDeclSpec {
        instances: Some(PopupInstances::Single),
        keyboard: Some(PopupKeyboard::Text),
        outside_click: Some(PopupOutsideClick::Close),
        ..PopupDeclSpec::new(
            PopupScopeKind::Surface,
            PopupSize {
                width: LogicalPx(width),
                height: LogicalPx(height),
            },
        )
    };
    [
        (LARGE_FILE_POPUP_ID, decl(360.0, 150.0)),
        (FILE_OPEN_POPUP_ID, decl(420.0, 170.0)),
        (FILE_CONVERT_POPUP_ID, decl(420.0, 170.0)),
    ]
}

/// host 가 발행하는 전역 테마 변경 이벤트 key(`event_subscribe`). webview-kind surface 는
/// `surface.set_context` 를 받지 않아 Theme 변경이 자동으로 밀리지 않으므로, 이 이벤트를
/// 받을 때마다 살아있는 모든 문서를 재생성한다.
const SHOWN_EVENT: &str = "surface.shown";
const THEME_CHANGED_EVENT: &str = "theme.changed";
/// host 동작의 단축키가 바뀌면 발행된다. 문서에 넣은 검색 조합을 다시 만든다.
const HOST_SHORTCUT_CHANGED_EVENT: &str = "command.host_shortcut_changed";
/// 사용자가 공통 새로고침을 실행했다. 모든 구독자에게 가므로 자기 문서인 surface 만 처리한다.
const REFRESH_REQUESTED_EVENT: &str = "surface.refresh_requested";
/// 사용자가 markdown 문서에서 확대·축소·되돌리기를 실행했다. host 는 설정 값을 바꾸지 않고 이 요청만
/// 보내므로 문서의 임시 배율을 이 plugin 이 바꾼다. 모든 구독자에게 가므로 자기 문서인 surface 만 처리한다.
const ZOOM_REQUESTED_EVENT: &str = "surface.zoom_requested";
/// debug 빌드에서 값이 있으면 파일 감시 워커를 띄우지 않는다. 검증 전용이며 release 는 이 값을 읽지 않는다.
const DEBUG_NO_WATCH_ENV: &str = "TASTY_DEBUG_MARKDOWN_NO_WATCH";
/// 문서 내 검색 바를 여는 host 단축키 동작.
const FIND_ACTION: &str = "find";
/// 주소창 이동. Explorer·HTML과 같은 사용자 설정을 쓴다.
const ADDRESS_ACTION: &str = "explorer_focus_address";

/// attach mirror 문서의 원문 조회를 host 에 거는 메서드. host 는 `request_id` 만 즉시
/// 돌려주고 원문은 [`MIRROR_CONTENT_RESULT_EVENT`] 로 나중에 온다
/// (`docs/dev-guide/attach-behavior.md#markdown-content-채널`).
const MIRROR_CONTENT_REQUEST_METHOD: &str = "mirror.content.request";

/// 원문 요청의 출처. 에이전트 요청에는 원문 잘림 토스트를 띄우지 않는다.
/// docs/design/systems/toast.md#origin이-적용되는-경로.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RemoteRequester {
    /// 최초 열기 · 원격 변경 신호 재조회 · 새로고침 버튼 — 이 plugin 이 스스로 또는 사용자
    /// 클릭으로 건 요청.
    Plugin,
    /// 문서 안 새로고침 버튼으로 시작한 요청.
    User,
    /// `markdown.reload` IPC — 바깥 호출자(에이전트)가 건 요청.
    Agent,
}

/// 에이전트가 요청한 원문 조회에만 agent_origin: true를 넣는다.
fn mirror_content_request_params(surface_id: u32, requester: RemoteRequester) -> Value {
    match requester {
        RemoteRequester::Plugin => json!({ "surface_id": surface_id }),
        RemoteRequester::User => json!({ "surface_id": surface_id, "user_initiated": true }),
        RemoteRequester::Agent => json!({ "surface_id": surface_id, "agent_origin": true }),
    }
}

/// host 가 이 plugin 에 unicast 하는 원문 조회 회신 이벤트.
const MIRROR_CONTENT_RESULT_EVENT: &str = "mirror.content.result";

/// 원격 변경 통지. 정상 문서는 stale 표시를 켜고, 끊김·실패 상태는 다시 조회한다.
const MIRROR_CHANGED_EVENT: &str = "mirror.content.changed";

/// host 가 대기 중인 요청을 버리라고 알릴 때 쓰는 `request_id`. host 는 이 값을 발급하지
/// 않는다(attach 연결이 끊겨 회신이 영영 안 올 때 보낸다).
const MIRROR_ABANDON_REQUEST_ID: u64 = 0;

/// 로컬 문서를 다시 읽으라는 요청의 출처.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReloadOrigin {
    /// 에이전트·CLI의 `markdown.reload`, 사용자의 공통 새로고침, 대용량 대기 문서의 열기 버튼.
    /// 그 다시 그리기는 [`SetUrlKind::ExplicitReload`]로 보낸다.
    Explicit,
    /// SDK 파일 감시의 자기 호출.
    Watch,
}

/// `webview.set_url` 의 명시적 새로고침 인자 이름. 정본은 tasty `tasty_ipc::webview_reload::PARAM_EXPLICIT_RELOAD`
/// (tasty ee9343ae17)다. 상수 하나 때문에 tasty-ipc 를 의존하지 않도록 이름만 옮겨 둔다.
const PARAM_EXPLICIT_RELOAD: &str = "explicit_reload";

/// 다시 그린 HTML 을 보내는 `webview.set_url` 의 종류.
///
/// 명시적 새로고침이 지금 실린 본문과 같은 HTML 을 보내면 호스트가 native WebView 를 새로 만들어 싣는다
/// (멈춘 WebView 를 되살리는 수단이다). 그래서 새 view 의 스크롤은 처음부터 시작한다. 구 호스트는 인자를
/// 버리므로 지원 여부를 묻지 않고 보낸다.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SetUrlKind {
    /// 일반 다시 그리기. 인자를 넣지 않는다.
    Plain,
    /// 사용자·에이전트의 명시적 새로고침. `explicit_reload: true` 를 넣는다.
    ExplicitReload,
}

impl From<ReloadOrigin> for SetUrlKind {
    fn from(origin: ReloadOrigin) -> Self {
        match origin {
            ReloadOrigin::Explicit => SetUrlKind::ExplicitReload,
            ReloadOrigin::Watch => SetUrlKind::Plain,
        }
    }
}

/// 로컬 문서 reload가 할 일.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReloadStep {
    /// 읽지 않는다.
    Skip,
    /// 파일을 읽는다.
    Read,
    /// 읽지 않고 대용량 확인을 묻는다. 값은 파일 크기다.
    Ask(u64),
}

/// 생성 때와 같은 대용량 확인을 reload에도 적용한다.
///
/// 확인을 기다리거나 취소한 문서는 감시로 읽지 않는다. 명시적 reload는 확인을 다시 묻되,
/// 이미 확인을 요청했고 그 팝업이 닫히지 않았으면 겹쳐 띄우지 않는다. 사용자가 [열기]를 고른 문서는 다시 묻지
/// 않는다. 확인을 띄울 수 없으면 생성 때처럼 그대로 읽는다.
fn reload_step(
    doc: &MdDoc,
    origin: ReloadOrigin,
    over_limit: Option<u64>,
    can_ask: bool,
) -> ReloadStep {
    if doc.pending_large && (origin == ReloadOrigin::Watch || doc.confirm_requested) {
        return ReloadStep::Skip;
    }
    match over_limit {
        Some(size) if can_ask && !doc.large_confirmed => ReloadStep::Ask(size),
        _ => ReloadStep::Read,
    }
}

/// `markdown.reload`의 대상 surface ID.
fn reload_surface_param(params: &Value) -> Result<u32, IpcMethodError> {
    params
        .get("surface")
        .and_then(|v| v.as_u64())
        .map(|v| v as u32)
        .ok_or_else(|| IpcMethodError::invalid_params("missing 'surface'"))
}

/// Surface별 문서 내용, 읽기 결과와 상대경로 기준 디렉터리.
/// 다시 읽을 시점은 SDK의 파일 감시가 결정한다.
struct MdDoc {
    files: Vec<String>,
    file_path: Option<String>,
    base_dir: Option<PathBuf>,
    content: String,
    load_error: Option<String>,
    /// 대용량 확인 대기 중이면 true — 새 내용을 아직 읽지 않았다. 처음 열 때는 빈 콘텐츠이고,
    /// 읽어 둔 파일이 커진 경우에는 이전 내용을 그대로 둔다. 확인 팝업의 [열기] 확정 시
    /// [`MdDoc::resume_load`] 가 실제 read 를 재개한다. 취소한 뒤에도 남는다.
    pending_large: bool,
    /// 사용자가 이 문서의 대용량 확인에서 [열기]를 골랐다. 이후 파일이 커져도 다시 묻지 않는다.
    large_confirmed: bool,
    /// 확인 팝업을 열었고 그 팝업이 아직 닫히지 않았다. 열기 전에 세워, 팝업이 열리기
    /// 전에 온 reload가 같은 확인을 겹쳐 띄우지 않게 한다.
    confirm_requested: bool,
    /// 원격 문서 상태. file_path는 표시용 원격 경로이며 로컬에서 읽지 않는다.
    remote: Option<RemoteDoc>,
    /// 이 화면의 임시 배율(%). host 가 받아들인 마지막 `webview.set_zoom` 값이고, 없으면 설정 배율이다.
    /// 설정 값과 snapshot 에는 넣지 않는다([`MarkdownPlugin::apply_zoom_request`]).
    temp_zoom: Option<f64>,
}

/// attach mirror 문서의 원격 조회 상태.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct RemoteDoc {
    /// 회신을 기다리는 요청. 새 요청이 나가면 덮어써져 늦게 온 옛 회신은 버려진다.
    pending: Option<u64>,
    /// 대기 중인 요청이 명시적 새로고침에서 나왔으면 그 id. 그 회신을 그린 `webview.set_url` 에만
    /// 명시적 새로고침 표지를 붙인다. `pending` 과 함께 세우고 지운다.
    explicit_request: Option<u64>,
    /// 원문을 한 번이라도 받았는가 — 받기 전에는 본문 자리에 로딩 상태를 그린다.
    loaded: bool,
    /// 받은 뒤 원격 파일이 바뀌었다는 신호가 왔는가.
    stale: bool,
    /// 연결 종료 통지 후 아직 원문을 다시 받지 못했는가.
    /// 기존 원문은 보관하되 화면에는 연결이 끊겼음을 표시한다.
    disconnected: bool,
    /// 주소창 직접 이동의 순번. 결과는 마지막 이동의 순번과 같을 때만 반영한다.
    addr_ticket: u64,
    /// 마지막 직접 이동이 실패했다. 입력값을 다시 보이며 다음 입력·Esc·성공에서 지운다.
    addr_failure: Option<render::AddrFailure>,
    /// 마지막 직접 이동이 결과를 기다린다. 결과·다음 입력·Esc 에서 지운다.
    addr_waiting: Option<addr_nav::AddrWaiting>,
    /// 페이지가 오류·대기 행을 지운(다음 입력·Esc) 이동의 순번. 그 이동의 늦은 실패는 쓰던 입력을 덮지
    /// 않도록 다시 보이지 않는다. 늦은 성공은 그대로 반영한다.
    addr_dismissed: Option<u64>,
}

/// [`MdDoc::on_remote_changed`] 의 결정 — 변경 신호 하나에 plugin 이 할 일.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RemoteChange {
    /// 할 일이 없다(로컬 문서 · 이미 stale · 이미 받는 중).
    Ignore,
    /// stale 표시를 켰다 — 다시 그린다.
    Redraw,
    /// 원문을 보여 주지 못하는 문서다 — 다시 요청한다.
    Refetch,
}

/// `mirror.content.result` 페이로드. host 가 surface_id 를 로컬 id 로 바꿔 보낸다.
#[derive(Debug, serde::Deserialize)]
struct MirrorContentResultWire {
    surface_id: u32,
    request_id: u64,
    ok: bool,
    /// 원격 surface 가 지금 보여 주는 파일. 원격이 같은 surface 를 다른 파일로 바꾸면 이 값이 바뀐다.
    #[serde(default)]
    file: Option<String>,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    reason: Option<String>,
}

fn folder_files(dir: Option<&std::path::Path>) -> Vec<String> {
    let mut paths: Vec<_> =
        dir.and_then(|d| std::fs::read_dir(d).ok())
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.extension().and_then(|x| x.to_str()).is_some_and(|x| {
                    x.eq_ignore_ascii_case("md") || x.eq_ignore_ascii_case("markdown")
                }) && p.is_file()
            })
            .filter_map(|p| p.into_os_string().into_string().ok())
            .collect();
    paths.sort();
    paths
}

impl MdDoc {
    fn new(file: Option<String>) -> Self {
        let base_dir = file
            .as_ref()
            .and_then(|f| PathBuf::from(f).parent().map(|p| p.to_path_buf()));
        let (content, load_error) = match &file {
            Some(f) => match std::fs::read_to_string(f) {
                Ok(text) => (text, None),
                Err(e) => (String::new(), Some(e.to_string())),
            },
            None => (String::new(), None),
        };
        Self {
            files: folder_files(base_dir.as_deref()),
            file_path: file,
            base_dir,
            content,
            load_error,
            pending_large: false,
            large_confirmed: false,
            confirm_requested: false,
            remote: None,
            temp_zoom: None,
        }
    }

    /// attach mirror 문서 — 파일을 읽지 않고 `base_dir` 도 두지 않는다. 상대경로 이미지·
    /// 링크가 이 머신의 파일로 풀리면 원격 문서가 로컬 파일을 끌어다 쓰게 된다.
    fn new_remote(file: String) -> Self {
        Self {
            files: Vec::new(),
            file_path: (!file.is_empty()).then_some(file),
            base_dir: None,
            content: String::new(),
            load_error: None,
            pending_large: false,
            large_confirmed: false,
            confirm_requested: false,
            remote: Some(RemoteDoc::default()),
            temp_zoom: None,
        }
    }

    /// 원문 조회 회신을 반영한다. 다시 그려야 하면 true.
    ///
    /// 대기 중인 요청과 id 가 다르면 버린다(새로고침을 연달아 눌러 옛 회신이 늦게 온 경우).
    /// abandon id 는 연결이 끊겼다는 통지다 — 기다리던 요청을 끝내고, 원문을 이미 받은
    /// 문서도 끊김 상태로 둔다. 받은 원문은 지우지 않는다(다시 받으면 그대로 갈아끼운다).
    fn apply_remote_result(&mut self, reply: MirrorContentResultWire) -> bool {
        let Some(remote) = self.remote.as_mut() else {
            return false;
        };
        if reply.request_id == MIRROR_ABANDON_REQUEST_ID {
            remote.pending = None;
            remote.explicit_request = None;
            let changed = !remote.disconnected;
            remote.disconnected = true;
            return changed;
        }
        let Some(pending) = remote.pending else {
            return false;
        };
        if reply.request_id != pending {
            return false;
        }
        remote.pending = None;
        remote.explicit_request = None;
        if reply.ok {
            // 원격에서 이동한 문서는 surface 가 그대로라 새 파일 경로를 이 회신으로만 안다.
            if let Some(file) = reply.file.filter(|f| !f.is_empty()) {
                self.file_path = Some(file);
            }
            self.content = reply.source.unwrap_or_default();
            self.load_error = None;
            remote.loaded = true;
            remote.stale = false;
            remote.disconnected = false;
        } else {
            self.load_error = Some(reply.reason.unwrap_or_default());
        }
        true
    }

    /// 원격 주소창 이동의 결과를 반영한다. 다시 그려야 하면 true.
    /// 마지막 이동이 아닌 결과는 버린다. 성공하면 보관한 실패를 지운다(문서는 host 가 바꾼다).
    /// 대기 중이던 이동이면 페이지의 대기 행 타이머를 끝내도록 항상 다시 그린다.
    /// 페이지가 이미 지운 이동의 실패는 보관하지도 다시 그리지도 않는다. 다시 그리면 그사이 쓰던 입력과
    /// IME 조합을 이전 경로로 덮는다.
    fn apply_addr_outcome(&mut self, ticket: u64, typed: String, outcome: AddrOutcome) -> bool {
        let Some(remote) = self.remote.as_mut() else {
            return false;
        };
        if remote.addr_ticket != ticket {
            return false;
        }
        if remote.addr_dismissed == Some(ticket)
            && let AddrOutcome::Failed(kind) = &outcome
        {
            tracing::info!(
                "markdown: address entry {ticket} failed after it was dismissed ({kind:?}) — not shown"
            );
            return false;
        }
        let was_waiting = remote.addr_waiting.take().is_some();
        let next = match outcome {
            AddrOutcome::Succeeded => None,
            AddrOutcome::Failed(kind) => Some(render::AddrFailure { typed, kind }),
        };
        if remote.addr_failure == next {
            return was_waiting;
        }
        remote.addr_failure = next;
        true
    }

    /// 원격 파일 변경에 반응한다. 읽던 위치를 보호하기 위해 정상 문서는 stale 표시만 켠다.
    /// 이미 stale이면 다시 그리지 않는다. 끊김·실패 상태는 원문을 다시 요청하고,
    /// 요청 중이면 기존 응답을 기다린다.
    /// docs/dev-guide/attach-behavior.md#markdown-content-채널.
    fn on_remote_changed(&mut self) -> RemoteChange {
        let showing_error = self.load_error.is_some();
        let Some(remote) = self.remote.as_mut() else {
            return RemoteChange::Ignore;
        };
        if remote.loaded && !remote.disconnected && !showing_error {
            if remote.stale {
                return RemoteChange::Ignore;
            }
            remote.stale = true;
            return RemoteChange::Redraw;
        }
        if remote.pending.is_some() {
            return RemoteChange::Ignore;
        }
        RemoteChange::Refetch
    }

    fn remote_view(&self) -> Option<render::RemoteView> {
        self.remote.as_ref().map(|r| render::RemoteView {
            loading: !r.loaded,
            stale: r.stale,
            disconnected: r.disconnected,
            addr_failure: r.addr_failure.clone(),
            addr_waiting: r.addr_waiting.as_ref().map(addr_nav::AddrWaiting::view),
        })
    }

    /// 대용량 파일을 **읽지 않고** 경로만 보관한 문서를 만든다(확인 팝업 대기). 확인
    /// 시 [`MdDoc::resume_load`] 가 read 를 재개한다.
    fn new_deferred(file: Option<String>) -> Self {
        let base_dir = file
            .as_ref()
            .and_then(|f| PathBuf::from(f).parent().map(|p| p.to_path_buf()));
        Self {
            files: folder_files(base_dir.as_deref()),
            file_path: file,
            base_dir,
            content: String::new(),
            load_error: None,
            pending_large: true,
            large_confirmed: false,
            confirm_requested: true,
            remote: None,
            temp_zoom: None,
        }
    }

    /// 확인 팝업이 이 문서에 열리지 않았다. 요청 표시를 내려 페이지의 [열기] 버튼과 명시적
    /// reload가 다시 묻게 한다. 내리지 않으면 닫힘 알림이 오지 않아 버튼이 아무것도 하지 않는다.
    fn confirm_refused(&mut self) {
        self.confirm_requested = false;
    }

    /// 대용량 확인 [열기] 후 실제 read 를 재개한다.
    fn resume_load(&mut self) {
        self.pending_large = false;
        self.large_confirmed = true;
        if let Some(f) = self.file_path.clone() {
            self.read_now(&f);
        }
    }

    /// 본문 자리에 대용량 대기 상태를 보이는가. 커진 파일의 확인을 기다리는 동안에는
    /// 이전 내용을 보이므로 대기 상태가 아니다.
    fn shows_large_deferred(&self) -> bool {
        self.pending_large && self.content.is_empty()
    }

    /// 대용량 확인을 취소했다. 확인을 기다리는 동안 보이던 이전 내용을 버린다.
    fn decline_large(&mut self) {
        self.content.clear();
        self.load_error = None;
    }

    /// 로컬 파일을 다시 읽는다. IPC와 SDK 파일 감시에서 호출한다.
    fn force_reload(&mut self) {
        // mirror 문서의 경로는 원격 호스트의 것이다 — 로컬에서 읽으면 엉뚱한 파일이 뜬다.
        if self.remote.is_some() {
            return;
        }
        let Some(f) = self.file_path.clone() else {
            return;
        };
        self.read_now(&f);
    }

    fn read_now(&mut self, path: &str) {
        match std::fs::read_to_string(path) {
            Ok(text) => {
                self.content = text;
                self.load_error = None;
            }
            Err(e) => self.load_error = Some(e.to_string()),
        }
    }
}

struct MarkdownPlugin {
    /// surface_id → markdown document state.
    docs: HashMap<u32, MdDoc>,
    mermaid_scripts: std::cell::RefCell<mermaid_reg::MermaidScripts>,
    // Older hosts do not advertise surface.shown and still need eager refresh.
    receives_shown: std::cell::Cell<bool>,
    pending_style: std::cell::RefCell<std::collections::HashSet<u32>>,
    /// HostHandle을 받지 않는 surface·이벤트 콜백에서 사용할 핸들.
    host: Option<HostHandle>,
    /// popup instance_id → 대용량 확인 대상.
    confirm: HashMap<u64, LargeFileConfirm>,
    /// popup instance_id → 파일열기 팝업 상태(경로 입력 버퍼).
    file_open: HashMap<u64, FileOpenState>,
    /// `file_picker.trigger`(docs/dev-guide/popup-implementation.md#플러그인이-호스트-팝업-결과를-기다릴-때) 로 보낸 요청의 `request_id` → 그
    /// 요청을 낸 쪽(파일열기 팝업 또는 주소창 폴더 버튼의 surface). `"file_picker.result"` 이벤트 수신 시
    /// 이 맵으로 상관관계를 맞춘다. 낸 쪽이 닫히거나 같은 쪽이 새 요청을 내면 항목을 버린다.
    pending_file_picker: HashMap<u64, PickerOwner>,
    /// Popup 인스턴스별 egui-mesh 렌더 상태(폰트 atlas와 공유 버퍼).
    #[cfg(any(unix, windows))]
    popups: HashMap<u64, EguiMeshPopup>,
    /// CJK fallback 폰트를 이미 설치한 popup instance_id — set_fonts 재업로드 방지.
    #[cfg(any(unix, windows))]
    popup_fonts_installed: std::collections::HashSet<u64>,
    /// plugin lang 카탈로그 (state.failed / state.empty / addr.* 등 UI 문자열).
    tr: Translator,
    /// 파일 감시 워커에 등록·해제 명령을 보내는 채널. on_start에서 생성한다.
    watch_tx: Option<mpsc::Sender<WatchCmd>>,
    /// 시험 기록: [`MarkdownPlugin::reload_webview`] 가 받은 (surface, 종류). 호스트 확인 전에 남긴다.
    #[cfg(test)]
    pushed: std::cell::RefCell<Vec<(u32, SetUrlKind)>>,
    /// 시험 기록: [`MarkdownPlugin::request_remote_content`] 가 받은 (surface, 요청자, 종류).
    #[cfg(test)]
    remote_requests: Vec<(u32, RemoteRequester, SetUrlKind)>,
}

impl MarkdownPlugin {
    fn new(tr: Translator) -> Self {
        Self {
            docs: HashMap::new(),
            mermaid_scripts: Default::default(),
            receives_shown: Default::default(),
            pending_style: Default::default(),
            host: None,
            confirm: HashMap::new(),
            file_open: HashMap::new(),
            pending_file_picker: HashMap::new(),
            #[cfg(any(unix, windows))]
            popups: HashMap::new(),
            #[cfg(any(unix, windows))]
            popup_fonts_installed: std::collections::HashSet::new(),
            tr,
            watch_tx: None,
            #[cfg(test)]
            pushed: std::cell::RefCell::default(),
            #[cfg(test)]
            remote_requests: Vec::new(),
        }
    }
}

/// 대용량 확인 팝업을 그 문서의 surface 범위에 연다.
fn show_large_confirm(
    host: &HostHandle,
    surface_id: u32,
    path: &str,
    size: u64,
) -> Result<u64, PluginError> {
    let context = json!({
        "surface_id": surface_id,
        "path": path,
        "size": size,
    });
    host.show_popup(
        LARGE_FILE_POPUP_ID,
        PopupShowTarget::Surface { id: surface_id },
        context,
    )
}

/// `on_start` 에서 구독하는 이벤트. 매니페스트 `event_subscribe` 와 같은 목록이다.
fn subscribed_events() -> [&'static str; 6] {
    [
        SHOWN_EVENT,
        THEME_CHANGED_EVENT,
        HOST_SHORTCUT_CHANGED_EVENT,
        REFRESH_REQUESTED_EVENT,
        "surface.file_step_requested",
        ZOOM_REQUESTED_EVENT,
    ]
}

fn subscribe_events(bus: &BusHandle) {
    for key in subscribed_events() {
        if let Err(e) = bus.subscribe(key) {
            tracing::warn!("markdown: {key} subscribe failed: {e}");
        }
    }
}

/// debug 빌드 검증에서 감시의 자동 갱신과 명시적 갱신을 구별하려고 감시를 끌 수 있다. release 는 항상 false.
fn debug_watch_disabled() -> bool {
    cfg!(debug_assertions) && std::env::var_os(DEBUG_NO_WATCH_ENV).is_some_and(|v| !v.is_empty())
}

impl Plugin for MarkdownPlugin {
    fn id(&self) -> &str {
        PLUGIN_ID
    }

    fn version(&self) -> &str {
        PLUGIN_VERSION
    }

    fn on_start(&mut self, host: HostHandle, bus: BusHandle) {
        // `theme.changed` 등 문서를 다시 만드는 이벤트를 구독한다.
        subscribe_events(&bus);
        // 선언은 프로세스가 끝나면 지워지므로 시작할 때마다 한다. 실패하면 그 팝업이 열리지 않는다.
        for (popup_id, decl) in popup_decls() {
            if let Err(e) = host.declare_popup(popup_id, decl) {
                tracing::warn!("markdown: popup '{popup_id}' declaration failed: {e}");
            }
        }
        new_window::declare(&host);
        // HostHandle이 없는 콜백에서도 사용할 수 있도록 보관한다.
        self.host = Some(host.clone());

        if debug_watch_disabled() {
            tracing::warn!("markdown: {DEBUG_NO_WATCH_ENV} is set — idle auto-reload disabled");
            return;
        }
        // 파일 감시 워커는 ContentDigest로 파일을 읽어 변경 여부를 확인한다.
        // 변경되면 markdown.reload를 호출해 문서를 다시 읽고 렌더한다.
        // WebView는 paint 콜백을 받지 않으므로 별도 워커에서 감시한다.
        let (tx, rx) = mpsc::channel();
        self.watch_tx = Some(tx);
        if let Err(e) = std::thread::Builder::new()
            .name("markdown-watch".to_string())
            .spawn(move || file_watch::run::<ContentDigest>(host, rx, "markdown.reload"))
        {
            tracing::warn!("markdown watch worker spawn failed — idle auto-reload disabled: {e}");
        }
    }

    fn create_surface(&mut self, ctx: SurfaceCreateCtx) -> SurfaceResult {
        // SDK가 전달하는 envelope의 params 안에 실제 생성 인자가 있다.
        if let Some(remote_file) = surface_param_remote_file(&ctx.params) {
            return self.open_remote_surface(ctx.surface_id, remote_file);
        }
        let file = surface_param_file(&ctx.params);
        self.open_file_surface(ctx.surface_id, file)
    }

    // 저장된 snapshot의 file을 사용해 같은 문서를 복원한다.
    fn restore_surface(&mut self, ctx: SurfaceRestoreCtx) -> SurfaceResult {
        // 미러 문서 복원 데이터는 {display_name, remote: {file}} 형식이다.
        if let Some(remote_file) = remote_file_of(&ctx.data) {
            let mut result = self.open_remote_surface(ctx.surface_id, remote_file);
            result.display_name = ctx
                .data
                .get("display_name")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            return result;
        }
        let file = ctx
            .data
            .get("file")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        self.open_file_surface(ctx.surface_id, file)
    }

    fn destroy_surface(&mut self, surface_id: u32) {
        self.pending_style.get_mut().remove(&surface_id);
        self.mermaid_scripts.get_mut().forget(surface_id);
        self.docs.remove(&surface_id);
        self.pending_file_picker
            .retain(|_, owner| *owner != PickerOwner::Surface(surface_id));
        self.watch_unregister(surface_id);
    }

    /// 호스트가 실행을 맡지 않은 명령(`action` 없음)만 온다. 원래 surface는 그대로이므로 빈 결과를 돌려준다.
    fn handle_command(&mut self, ctx: CommandInvokeCtx) -> SurfaceResult {
        match ctx.command_id.as_str() {
            new_window::OPEN_IN_NEW_WINDOW_COMMAND => {
                if let (Some(host), Some(doc)) = (&self.host, self.docs.get(&ctx.surface_id)) {
                    new_window::open(host, ctx.surface_id, doc);
                }
            }
            other => tracing::warn!("markdown: unknown command '{other}'"),
        }
        SurfaceResult::default()
    }

    fn handle_ipc_method(&mut self, ctx: IpcMethodCtx) -> Result<Value, IpcMethodError> {
        match ctx.method.as_str() {
            // 파일 감시는 같은 메서드를 자기 호출한다. 닫힌 문서를 가리키는 감시 요청은
            // surface 해제와 엇갈린 것이므로 오류 대신 무시한다.
            "markdown.reload" if ctx.caller_plugin_id.as_deref() == Some(PLUGIN_ID) => {
                self.watch_reload(&ctx.params)
            }
            "markdown.reload" => self.markdown_reload(&ctx.params),
            ADDR_RESULT_METHOD if ctx.caller_plugin_id.as_deref() == Some(PLUGIN_ID) => {
                self.on_addr_result(&ctx.params);
                Ok(json!({ "ok": true }))
            }
            // 이 네임스페이스의 외부 요청은 플러그인에 먼저 오므로 호스트 구현에 다시 전달한다.
            "markdown.navigate" => Ok(ctx
                .host
                .call(&ctx.method, forwarded_navigate_params(ctx.params))?),
            // 최근 파일은 호스트가 관리하므로 kind를 지정해 조회한다.
            "markdown.recent" => Ok(ctx
                .host
                .call("recent.query", json!({ "kind": "markdown" }))?),
            other => Err(IpcMethodError::not_found(other)),
        }
    }

    fn open_popup(&mut self, ctx: PopupOpenCtx) -> PopupOpenResult {
        // egui-mesh popup 이라 tree 를 반환하지 않는다(mesh 채널 paint_popup 로 그린다).
        match ctx.popup_id.as_str() {
            // large-file 확인 — 플러그인이 `show_popup`에 넣은 {surface_id, path, size}가 context 로 온다.
            LARGE_FILE_POPUP_ID => {
                if let (Some(surface_id), Some(path), Some(size)) = (
                    ctx.context.get("surface_id").and_then(|v| v.as_u64()),
                    ctx.context.get("path").and_then(|v| v.as_str()),
                    ctx.context.get("size").and_then(|v| v.as_u64()),
                ) {
                    self.confirm.insert(
                        ctx.instance_id,
                        LargeFileConfirm::new(surface_id as u32, path, size),
                    );
                }
            }
            FILE_OPEN_POPUP_ID | FILE_CONVERT_POPUP_ID => {
                // 명령은 입력 시점의 화면을 고정한다. 기존 종류 전환 요청은 surface_id를 명시한다.
                let key = if ctx.popup_id == FILE_CONVERT_POPUP_ID {
                    "origin_surface_id"
                } else {
                    "surface_id"
                };
                let convert_surface_id = ctx
                    .context
                    .get(key)
                    .and_then(|v| v.as_u64())
                    .and_then(|id| u32::try_from(id).ok());
                if ctx.popup_id == FILE_CONVERT_POPUP_ID && convert_surface_id.is_none() {
                    tracing::warn!("markdown: missing conversion target");
                    return PopupOpenResult::default();
                }
                self.file_open.insert(
                    ctx.instance_id,
                    FileOpenState {
                        path_input: String::new(),
                        convert_surface_id,
                        picker_start: PickerStart::from_context(&ctx.context),
                    },
                );
            }
            other => {
                tracing::warn!("markdown open_popup: unknown popup_id '{other}'");
            }
        }
        PopupOpenResult::default()
    }

    fn paint_popup(&mut self, ctx: PopupSetContextCtx) {
        // instance 가 어느 팝업 맵에 있는지로 분기한다(paint 시점엔 popup_id 가 없다).
        let iid = ctx.params.instance_id;
        if self.file_open.contains_key(&iid) {
            self.paint_file_open(ctx);
        } else {
            self.paint_confirm(ctx);
        }
    }

    fn on_popup_closed(&mut self, ctx: PopupClosedCtx) {
        let iid = ctx.instance_id;
        #[cfg(any(unix, windows))]
        {
            self.popups.remove(&iid);
            self.popup_fonts_installed.remove(&iid);
        }
        // 확인 없이 닫힘(취소/outside-click/Esc)이면 surface 는 대기(빈) 상태로 유지한다.
        if let Some(confirm) = self.confirm.remove(&iid) {
            self.on_large_confirm_closed(confirm.surface_id);
        }
        self.file_open.remove(&iid);
        // 이 팝업이 낸 file_picker.trigger 요청이 아직 응답 전이면 상관관계 항목을
        // 같이 정리한다 — 늦게 도착한 결과는 (그때 iid 를 못 찾으므로) 조용히 무시된다.
        self.pending_file_picker
            .retain(|_, owner| *owner != PickerOwner::Popup(iid));
    }

    /// 파일 피커 결과, 테마 변경, 새로고침·확대 요청과 미러 문서 이벤트를 처리한다.
    fn on_event(&mut self, ctx: EventDispatchCtx) {
        match ctx.envelope.key.as_str() {
            FILE_PICKER_RESULT_EVENT => {
                let Ok(reply) =
                    serde_json::from_value::<FilePickerResultWire>(ctx.envelope.payload)
                else {
                    tracing::warn!("markdown: malformed file_picker.result event");
                    return;
                };
                if let Some((sid, path, request_id)) = self.take_picker_result(reply) {
                    self.navigate_picked(sid, &path, request_id);
                }
            }
            // WebView에는 surface.set_context가 오지 않으므로 테마 변경 시 문서를 다시 만든다.
            SHOWN_EVENT => self.shown(&ctx.envelope.payload),
            THEME_CHANGED_EVENT => self.style_changed(),
            HOST_SHORTCUT_CHANGED_EVENT
                if shortcut_change_touches_page_keys(&ctx.envelope.payload) =>
            {
                self.style_changed()
            }
            "surface.file_step_requested" => {
                let pay = &ctx.envelope.payload;
                if pay["kind"] == "markdown"
                    && let Some(sid) = pay["surface_id"]
                        .as_u64()
                        .and_then(|id| u32::try_from(id).ok())
                    && let Some(doc) = self.docs.get(&sid)
                    && let Some(forward) = pay["forward"].as_bool()
                    && let Some(file) = &doc.file_path
                    && doc.files.len() > 1
                    && let Ok(i) = doc.files.binary_search(file)
                {
                    let n = doc.files.len();
                    let index = if forward {
                        (i + 1) % n
                    } else {
                        (i + n - 1) % n
                    };
                    if let Some(host) = &self.host {
                        navigate(host, sid, &doc.files[index], None);
                    }
                }
            }
            REFRESH_REQUESTED_EVENT => self.on_refresh_requested(&ctx.envelope.payload),
            ZOOM_REQUESTED_EVENT => self.on_zoom_requested(&ctx.envelope.payload),
            MIRROR_CONTENT_RESULT_EVENT => self.on_mirror_content_result(ctx.envelope.payload),
            MIRROR_CHANGED_EVENT => self.on_mirror_changed(&ctx.envelope.payload),
            _ => {}
        }
    }

    /// WebView 이동 요청에서 render.rs가 사용하는 #tasty-nav 마커를 해석한다.
    /// 마커가 없는 요청은 무시한다. 사용자 동작인지는 호스트가 별도로 판단한다.
    fn on_webview_navigation_attempt(&mut self, ctx: WebviewNavigationAttemptCtx) {
        let Some(intent) = render::parse_nav_fragment(&ctx.url) else {
            return;
        };
        let Some(host) = self.host.clone() else {
            tracing::warn!(
                "markdown surface {}: navigation attempt before host handle ready — dropping",
                ctx.surface_id
            );
            return;
        };
        let sid = ctx.surface_id;
        match nav_action(intent, self.docs.get(&sid)) {
            NavAction::Ignore => {}
            NavAction::RefetchRemote => {
                self.request_remote_content(sid, RemoteRequester::User, SetUrlKind::ExplicitReload)
            }
            NavAction::OpenDeferred => self.open_deferred_local(sid),
            NavAction::ReloadLocal => self.reload_local(sid, ReloadOrigin::Explicit),
            NavAction::External(url) => dispatch_external_link(&host, sid, &url),
            NavAction::Link(dest) => {
                let base_dir = self.docs.get(&sid).and_then(|d| d.base_dir.clone());
                if let Some(click) = render::classify_link(&dest, base_dir.as_deref()) {
                    dispatch_link(&host, sid, &ctx.url, click);
                }
            }
            NavAction::NavigateRemote(path) => self.navigate_remote_addr(&host, sid, &path),
            NavAction::NavigateLocal(path) => navigate(&host, sid, &path, None),
            NavAction::Browse(start_dir) => {
                let resp = host.call(
                    "file_picker.trigger",
                    browse::trigger_params(sid, start_dir, &ctx.url),
                );
                if let Some(request_id) = browse::request_id_of(sid, resp) {
                    self.track_surface_picker(sid, request_id);
                }
            }
            NavAction::DismissAddr => {
                if let Some(remote) = self.docs.get_mut(&sid).and_then(|d| d.remote.as_mut()) {
                    remote.dismiss_addr();
                }
            }
        }
    }
}

impl MarkdownPlugin {
    /// mirror 문서 주소창의 직접 이동. 접수되면 `run.result` 를 별도 스레드에서 기다렸다가
    /// [`ADDR_RESULT_METHOD`] 자기 호출로 결과를 돌려받는다. 사용자 출처 증명을 싣지 않으므로 host 는
    /// 실패 toast 를 띄우지 않고, 실패는 주소창 오류 상태로 보인다.
    fn navigate_remote_addr(&mut self, host: &HostHandle, sid: u32, path: &str) {
        let Some(params) = navigate_params(sid, path, None) else {
            return;
        };
        let Some(remote) = self.docs.get_mut(&sid).and_then(|d| d.remote.as_mut()) else {
            return;
        };
        remote.addr_ticket += 1;
        let ticket = remote.addr_ticket;
        let typed = path.trim().to_string();
        // 새 이동이 앞선 실패를 대신한다. 결과가 앞선 실패와 같아도 다시 그려 대기 행 타이머를 끝낸다.
        remote.addr_failure = None;
        remote.addr_waiting = None;
        match host.call("markdown.navigate", params) {
            Ok(v) => match v.get("run").and_then(Value::as_u64) {
                Some(run) => {
                    self.begin_addr_waiting(sid, ticket, &typed);
                    spawn_addr_watch(host.clone(), sid, ticket, typed, run, false);
                }
                None => {
                    tracing::warn!(
                        "markdown surface {sid}: markdown.navigate gave no run — the result cannot be shown"
                    );
                    // 페이지가 띄울 대기 행 타이머를 끝낸다. 결과를 알 수 없어 대기를 보이지 않는다.
                    self.reload_webview(sid, SetUrlKind::Plain);
                }
            },
            Err(e) => {
                tracing::warn!("markdown surface {sid}: remote navigate was refused: {e}");
                self.apply_addr_outcome(
                    sid,
                    ticket,
                    typed,
                    AddrOutcome::Failed(render::AddrFailureKind::Internal),
                    false,
                );
            }
        }
    }

    /// 파일 감시의 자기 호출. 닫힌 surface면 아무것도 하지 않는다.
    fn watch_reload(&mut self, params: &Value) -> Result<Value, IpcMethodError> {
        let surface_id = reload_surface_param(params)?;
        if self
            .docs
            .get(&surface_id)
            .is_some_and(|d| d.remote.is_none())
        {
            self.reload_local(surface_id, ReloadOrigin::Watch);
        }
        Ok(json!({ "ok": true, "surface_id": surface_id }))
    }

    fn markdown_reload(&mut self, params: &Value) -> Result<Value, IpcMethodError> {
        let surface_id = reload_surface_param(params)?;
        // 이 plugin이 연 문서가 아니면 성공으로 답하지 않는다. 오타 ID를 성공으로 오인하게 된다.
        let Some(doc) = self.docs.get_mut(&surface_id) else {
            return Err(IpcMethodError::invalid_params(&format!(
                "Surface {surface_id} is not a markdown surface"
            )));
        };
        // 원격 문서는 파일 감시에 등록하지 않는다. 이 IPC에서 시작한 원문 조회에는
        // 에이전트 출처를 표시해 사용자 토스트를 띄우지 않도록 한다.
        if doc.remote.is_some() {
            self.request_remote_content(
                surface_id,
                RemoteRequester::Agent,
                SetUrlKind::ExplicitReload,
            );
            return Ok(json!({ "ok": true, "surface_id": surface_id }));
        }
        self.reload_local(surface_id, ReloadOrigin::Explicit);
        // 파일을 읽지 않고 사용자의 대용량 확인을 기다리면 알린다. 성공 응답만으로는
        // 다시 읽은 것으로 오인한다.
        let deferred = self.docs.get(&surface_id).is_some_and(|d| d.pending_large);
        Ok(json!({ "ok": true, "surface_id": surface_id, "deferred": deferred }))
    }

    /// 대용량 대기 상태의 "Open file…" 버튼. 명시적 reload 와 같은 경로로 확인을 다시 띄운다.
    /// 대기 상태가 아닌 로컬 문서는 버튼이 없으므로 무시한다.
    fn open_deferred_local(&mut self, surface_id: u32) {
        if self
            .docs
            .get(&surface_id)
            .is_some_and(MdDoc::shows_large_deferred)
        {
            self.reload_local(surface_id, ReloadOrigin::Explicit);
        }
    }

    /// 로컬 문서를 대용량 확인을 거쳐 다시 읽고 화면을 갱신한다.
    fn reload_local(&mut self, surface_id: u32, origin: ReloadOrigin) {
        if matches!(origin, ReloadOrigin::Explicit)
            && let Some(doc) = self.docs.get_mut(&surface_id)
        {
            doc.files = folder_files(doc.base_dir.as_deref());
        }
        let Some(doc) = self.docs.get(&surface_id) else {
            return;
        };
        let path = doc.file_path.clone();
        let over_limit = path.as_deref().and_then(file_exceeds_limit);
        let step = reload_step(doc, origin, over_limit, self.host.is_some());
        match (step, path) {
            (ReloadStep::Skip, _) => return,
            (ReloadStep::Ask(size), Some(path)) => {
                // 이전 내용은 답을 받을 때까지 그대로 보인다. 취소하면 그때 비운다.
                if let Some(doc) = self.docs.get_mut(&surface_id) {
                    doc.pending_large = true;
                    doc.confirm_requested = true;
                }
                if let Some(host) = self.host.clone() {
                    let shown = show_large_confirm(&host, surface_id, &path, size);
                    self.apply_reload_confirm(surface_id, &path, size, shown);
                } else if let Some(doc) = self.docs.get_mut(&surface_id) {
                    doc.confirm_refused();
                }
            }
            _ => {
                if let Some(doc) = self.docs.get_mut(&surface_id) {
                    doc.pending_large = false;
                    doc.force_reload();
                }
            }
        }
        self.reload_webview(surface_id, origin.into());
    }

    /// 같은 화면에 새 문서를 열 때 이전 문서의 등록 주소를 넘기지 않는다.
    fn insert_doc(&mut self, surface_id: u32, doc: MdDoc) {
        let scripts = self.mermaid_scripts.get_mut();
        if let Some(host) = &self.host {
            scripts.reset(host, surface_id);
        } else {
            scripts.forget(surface_id);
        }
        self.docs.insert(surface_id, doc);
    }

    /// 로컬 파일을 열고 경로를 snapshot에 저장한다. 생성과 복원에서 함께 사용한다.
    /// 크기가 기준을 초과하면 읽기를 보류하고 그 surface에 확인 팝업을 연다.
    /// host handle이 없으면 확인 없이 읽는다. 파일 경로가 없으면 snapshot도 반환하지 않는다.
    fn open_file_surface(&mut self, surface_id: u32, file: Option<String>) -> SurfaceResult {
        let doc = self.make_doc(file.clone(), surface_id);
        self.insert_doc(surface_id, doc);
        // 같은 surface의 경로가 바뀌면 감시 등록도 갱신한다.
        self.watch_register(surface_id, file.clone());
        // 문서를 HTML 로 렌더해 host WebView 에 싣는다 — 이 kind 는 mesh 를 그리지 않는다.
        self.reload_webview(surface_id, SetUrlKind::Plain);
        SurfaceResult {
            display_name: None,
            snapshot: file.as_ref().map(|f| json!({ "file": f })),
        }
    }

    /// attach mirror 문서를 연다. 파일 감시도 snapshot 도 없다 — 원문의 주인은 원격이고,
    /// mirror 워크스페이스는 저장되지 않는다. 원문 요청을 먼저 걸고 로딩 상태를 그린다.
    fn open_remote_surface(&mut self, surface_id: u32, file: String) -> SurfaceResult {
        self.insert_doc(surface_id, MdDoc::new_remote(file));
        self.request_remote_content(surface_id, RemoteRequester::Plugin, SetUrlKind::Plain);
        SurfaceResult {
            display_name: None,
            snapshot: None,
        }
    }

    /// mirror 문서의 원문을 host 에 요청하고 다시 그린다. 호출이 실패하면 그 사유를 문서의
    /// 실패 상태로 둔다 — 회신이 올 길이 없으므로 로딩 상태로 남기지 않는다.
    /// `kind` 는 이 요청의 회신을 그릴 때 쓴다. 요청 직후의 다시 그리기는 언제나 일반이다.
    pub(crate) fn request_remote_content(
        &mut self,
        surface_id: u32,
        requester: RemoteRequester,
        kind: SetUrlKind,
    ) {
        #[cfg(test)]
        self.remote_requests.push((surface_id, requester, kind));
        let Some(host) = self.host.clone() else {
            tracing::warn!(
                "markdown surface {surface_id}: no host handle yet — cannot request remote content"
            );
            return;
        };
        let outcome = host
            .call(
                MIRROR_CONTENT_REQUEST_METHOD,
                mirror_content_request_params(surface_id, requester),
            )
            .map_err(|e| e.to_string())
            .and_then(|v| {
                v.get("request_id")
                    .and_then(|id| id.as_u64())
                    .ok_or_else(|| format!("{MIRROR_CONTENT_REQUEST_METHOD}: no request_id"))
            });
        self.finish_remote_request(surface_id, requester, kind, outcome);
    }

    /// 원문 요청의 결과(받은 request_id 또는 실패 사유)를 문서에 기록하고 다시 그린다. 이 다시 그리기는
    /// 회신 전의 로딩·실패 화면이라 요청이 명시적이어도 일반 요청으로 보낸다. `kind` 는 회신을 그릴 때
    /// 쓰도록 기록만 한다.
    fn finish_remote_request(
        &mut self,
        surface_id: u32,
        requester: RemoteRequester,
        kind: SetUrlKind,
        outcome: Result<u64, String>,
    ) {
        let Some(doc) = self.docs.get_mut(&surface_id) else {
            return;
        };
        if !doc.record_remote_request(surface_id, requester, kind, outcome) {
            return;
        }
        self.reload_webview(surface_id, SetUrlKind::Plain);
    }

    /// 문서를 만든다. 크기가 기준을 넘으면 확인 팝업을 열고 읽지 않은 대기 문서를 돌려준다.
    /// 문서는 이 함수가 돌아온 뒤에 `docs`에 들어가므로 열기 결과를 여기서 반영한다.
    fn make_doc(&mut self, file: Option<String>, surface_id: u32) -> MdDoc {
        if let Some(path) = file.as_deref()
            && let Some(size) = file_exceeds_limit(path)
        {
            if let Some(host) = self.host.clone() {
                let shown = show_large_confirm(&host, surface_id, path, size);
                return self.deferred_doc_after_show(surface_id, path.to_string(), size, shown);
            }
            tracing::warn!("markdown large-file gate: host handle unavailable — loading anyway");
        }
        MdDoc::new(file)
    }

    /// 대용량 확인 팝업이 닫혔다. [열기]는 닫기 전에 읽기를 마치므로 아직 대기 중이면
    /// 취소(버튼·Esc·바깥 클릭)다.
    fn on_large_confirm_closed(&mut self, surface_id: u32) {
        let Some(doc) = self.docs.get_mut(&surface_id) else {
            return;
        };
        doc.confirm_requested = false;
        if doc.pending_large {
            doc.decline_large();
            self.reload_webview(surface_id, SetUrlKind::Plain);
        }
    }

    /// 생성·복원에서 연 확인 팝업의 `show_popup` 결과를 반영한 대기 문서를 만든다.
    /// 문서는 이 함수가 돌아온 뒤에 `docs`에 들어가므로, 열리지 않았으면 요청 표시를 여기서 내린다.
    fn deferred_doc_after_show(
        &mut self,
        surface_id: u32,
        path: String,
        size: u64,
        shown: Result<u64, PluginError>,
    ) -> MdDoc {
        let shown = self.record_confirm(surface_id, &path, size, shown);
        let mut doc = MdDoc::new_deferred(Some(path));
        if !shown {
            doc.confirm_refused();
        }
        doc
    }

    /// reload에서 연 확인 팝업의 `show_popup` 결과를 `docs`에 있는 문서에 반영한다.
    /// 열리지 않았으면 요청 표시를 내린다.
    fn apply_reload_confirm(
        &mut self,
        surface_id: u32,
        path: &str,
        size: u64,
        shown: Result<u64, PluginError>,
    ) {
        if !self.record_confirm(surface_id, path, size, shown)
            && let Some(doc) = self.docs.get_mut(&surface_id)
        {
            doc.confirm_refused();
        }
    }

    /// `show_popup` 결과를 반영한다. 이 surface의 확인 팝업이면 인스턴스를 기록하고 true를 돌려준다.
    ///
    /// host가 거절하면(-32004: surface가 창에 없거나 사라짐, -32602: 선언 없음 등) false다.
    /// host는 같은 팝업이 이미 열려 있으면 새로 열지 않고 그 인스턴스 id를 돌려준다. 그 인스턴스가
    /// 다른 surface의 확인이면 이 surface에는 팝업이 없으므로 역시 false다. 열기 콜백보다 먼저
    /// 기록해야 연달아 연 두 번째 요청이 첫 인스턴스를 알아본다. 다시 열기를 시도하지 않는다.
    fn record_confirm(
        &mut self,
        surface_id: u32,
        path: &str,
        size: u64,
        shown: Result<u64, PluginError>,
    ) -> bool {
        let instance_id = match shown {
            Ok(id) => id,
            Err(e) => {
                tracing::warn!(
                    "markdown surface {surface_id}: popup '{LARGE_FILE_POPUP_ID}' did not open: {e}"
                );
                return false;
            }
        };
        if let Some(other) = self
            .confirm
            .get(&instance_id)
            .filter(|c| c.surface_id != surface_id)
        {
            tracing::warn!(
                "markdown surface {surface_id}: popup '{LARGE_FILE_POPUP_ID}' is already open for surface {} (instance {instance_id}) — not shown here",
                other.surface_id
            );
            return false;
        }
        self.confirm
            .insert(instance_id, LargeFileConfirm::new(surface_id, path, size));
        true
    }

    /// 파일 감시 대상을 등록하거나 갱신한다. 워커 생성에 실패했다면 자동 갱신은
    /// 동작하지 않으며 markdown.reload를 호출하거나 파일을 다시 열어야 한다.
    fn watch_register(&self, surface_id: u32, path: Option<String>) {
        let Some(tx) = &self.watch_tx else { return };
        if tx.send(WatchCmd::Register { surface_id, path }).is_err() {
            tracing::warn!(
                "markdown watch: register send failed for surface {surface_id} (worker gone)"
            );
        }
    }

    /// 파일 감시 대상에서 surface를 해제한다.
    fn watch_unregister(&self, surface_id: u32) {
        let Some(tx) = &self.watch_tx else { return };
        if tx.send(WatchCmd::Unregister { surface_id }).is_err() {
            tracing::warn!(
                "markdown watch: unregister send failed for surface {surface_id} (worker gone)"
            );
        }
    }

    fn resolve_mermaid(
        &self,
        host: &impl zoom::HostCall,
        surface_id: u32,
        doc: &MdDoc,
        needed: bool,
    ) -> Option<String> {
        self.mermaid_scripts.borrow_mut().resolve(
            host,
            surface_id,
            doc.remote.is_none(),
            needed,
            render::MERMAID_JS_RAW,
        )
    }

    /// 문서를 (재)렌더해 host WebView 에 싣는다: 현재 Theme + recent 목록을 조회하고
    /// [`render::render_with_mermaid`] 로 sanitize 된 HTML 문서를 만들어 `webview.set_url` 로
    /// 전달한다. host 의 `sync_webviews` 가 scheme 없는 문자열을 raw HTML 로 인식해
    /// `PlatformWebView::load_html` 을 호출한다(`src/app/webview_sync.rs`).
    /// `kind` 가 [`SetUrlKind::ExplicitReload`] 면 명시적 새로고침 표지를 함께 보낸다.
    pub(crate) fn reload_webview(&self, surface_id: u32, kind: SetUrlKind) {
        self.pending_style.borrow_mut().remove(&surface_id);
        #[cfg(test)]
        self.pushed.borrow_mut().push((surface_id, kind));
        let Some(host) = &self.host else {
            tracing::warn!(
                "markdown surface {surface_id}: no host handle yet (on_start not called?) — cannot load webview"
            );
            return;
        };
        let Some(doc) = self.docs.get(&surface_id) else {
            tracing::warn!(
                "markdown surface {surface_id}: no document registered — nothing to load"
            );
            return;
        };
        // 테마 조회 실패는 fetch_theme에서 기록한다. 새 HTML을 보내지 않아 이전 표시가 남는다.
        let Some(theme) = fetch_theme(host, surface_id) else {
            return;
        };
        let recent = fetch_recent(host);
        let find_bindings = fetch_bindings(host, FIND_ACTION, &["ctrl+f", "alt+f"]);
        let address_bindings = fetch_bindings(host, ADDRESS_ACTION, &["alt+l"]);
        let file_path = doc.file_path.as_deref().unwrap_or_default();
        let html = render::render_with_mermaid(
            render::DocumentInput {
                find_bindings: &find_bindings,
                address_bindings: &address_bindings,
                theme: &theme,
                tr: &self.tr,
                file_path,
                source: &doc.content,
                load_error: doc.load_error.as_deref(),
                base_dir: doc.base_dir.as_deref(),
                recent: &recent,
                remote: doc.remote_view(),
                large_deferred: doc.shows_large_deferred(),
            },
            &doc.files,
            |needed| self.resolve_mermaid(host, surface_id, doc, needed),
        );
        if push_html(host, surface_id, file_path, html, kind) {
            self.receives_shown.set(true);
        }
    }

    fn style_changed(&mut self) {
        if self.receives_shown.get() {
            self.pending_style
                .get_mut()
                .extend(self.docs.keys().copied());
        } else {
            for &id in self.docs.keys() {
                self.reload_webview(id, SetUrlKind::Plain);
            }
        }
    }

    fn shown(&mut self, payload: &Value) {
        let Some(target) = refresh::surface_target(payload) else {
            return;
        };
        self.receives_shown.set(true);
        if target.kind == "markdown"
            && self.docs.contains_key(&target.surface_id)
            && self.pending_style.get_mut().remove(&target.surface_id)
        {
            self.reload_webview(target.surface_id, SetUrlKind::Plain);
        }
    }
}

/// surface.create envelope 에서 attach mirror 문서의 원격 경로를 꺼낸다(`params.remote.file`).
/// `remote` 객체가 있으면 mirror 문서다 — 경로가 비어 있어도(원격이 파일 없이 연 문서) 그렇다.
/// 최상위 `file` 과 자리를 나눈 것은 그 키가 로컬 읽기·감시·cwd 도출을 모두 켜기 때문이다.
fn surface_param_remote_file(envelope: &Value) -> Option<String> {
    remote_file_of(envelope.get("params")?)
}

/// 생성 params(또는 restore data) 객체에서 mirror 문서의 원격 경로를 꺼낸다(`remote.file`).
fn remote_file_of(params: &Value) -> Option<String> {
    let remote = params.get("remote")?.as_object()?;
    Some(
        remote
            .get("file")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
    )
}

/// surface.create envelope 에서 `file` 을 꺼낸다. SDK 가 `ctx.params` 로 넘기는 것은
/// `{surface_id, kind, cwd, params:{file, ...}}` 전체이므로 `params.file` 을 본다(중첩).
/// 혹시 flat 으로 온 경우(`file` top-level)도 fallback 으로 받는다.
fn surface_param_file(envelope: &Value) -> Option<String> {
    envelope
        .get("params")
        .and_then(|p| p.get("file"))
        .or_else(|| envelope.get("file"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
}

/// 파일이 대용량 임계값([`LARGE_FILE_LIMIT_BYTES`])을 *초과* 하면 그 크기(bytes)를 반환.
/// stat 실패/이하/경계값은 `None`(게이트 통과 — 즉시 로드). 경계값(정확히 limit)은 통과.
fn file_exceeds_limit(path: &str) -> Option<u64> {
    std::fs::metadata(path)
        .ok()
        .map(|m| m.len())
        .filter(|&len| len > LARGE_FILE_LIMIT_BYTES)
}

/// wire 스냅샷을 host 와 동일한 `Theme` 인스턴스로 재구성 (sizing 은 zoom 으로 재도출).
fn theme_from_wire(w: &ThemeWire) -> Theme {
    Theme::with_colors_and_zoom(w.colors.clone(), w.is_light, w.ui_zoom)
}

/// `webview.set_url` 인자. url에는 렌더한 HTML을 싣고, host chrome이 보일 이름은 `label`에
/// 문서 경로로 따로 보낸다. 경로가 없으면 label을 빼서 chrome이 HTML 원문을 보이지 않게 한다.
/// 명시적 새로고침이면 `explicit_reload: true` 를 넣고, 아니면 그 키를 넣지 않는다.
fn set_url_params(surface_id: u32, file_path: &str, html: String, kind: SetUrlKind) -> Value {
    let mut params = json!({ "surface_id": surface_id, "url": html });
    if !file_path.is_empty() {
        params["label"] = json!(file_path);
    }
    if kind == SetUrlKind::ExplicitReload {
        params[PARAM_EXPLICIT_RELOAD] = json!(true);
    }
    params
}

/// 렌더한 HTML을 호스트 WebView에 보내고 결과를 기록한다.
/// Returns whether the host advertised deferred refresh on reveal.
fn push_html(
    host: &HostHandle,
    surface_id: u32,
    file_path: &str,
    html: String,
    kind: SetUrlKind,
) -> bool {
    let html_len = html.len();
    match host.call(
        "webview.set_url",
        set_url_params(surface_id, file_path, html, kind),
    ) {
        Err(e) => {
            tracing::warn!("markdown surface {surface_id}: webview.set_url failed: {e}");
            false
        }
        Ok(reply) => {
            tracing::info!(
                "markdown surface {surface_id}: loaded {html_len} bytes of HTML (file={file_path})"
            );
            reply.get("surface_shown").and_then(Value::as_bool) == Some(true)
        }
    }
}

/// theme.query로 현재 테마를 조회한다. WebView surface는 set_context로 테마를 받지 않는다.
/// 실패하면 None을 반환하고 해당 surface를 로그에 남긴다. 호출자는 갱신을 건너뛴다.
fn fetch_theme(host: &HostHandle, surface_id: u32) -> Option<Theme> {
    match host.call("theme.query", json!({})) {
        Ok(v) => match serde_json::from_value::<ThemeWire>(v) {
            Ok(wire) => Some(theme_from_wire(&wire)),
            Err(e) => {
                tracing::warn!(
                    "markdown surface {surface_id}: malformed theme.query response: {e} — \
                     skipping webview load"
                );
                None
            }
        },
        Err(e) => {
            tracing::warn!(
                "markdown surface {surface_id}: theme.query failed: {e} — skipping webview load"
            );
            None
        }
    }
}

/// 단축키 설정 `action` 의 바인딩을 조회한다. 조회하지 못하면 기본 프리셋 값으로 문서 내
/// 검색·주소창 이동을 계속 쓸 수 있게 한다. 사용자 설정과 다를 수 있어 경고를 남긴다.
fn fetch_bindings(host: &HostHandle, action: &str, defaults: &[&str]) -> Vec<String> {
    let fallback = || defaults.iter().map(|s| s.to_string()).collect();
    match host.call("settings.get_keybinding", json!({ "action": action })) {
        Ok(v) => match v.get("bindings").and_then(|b| b.as_array()) {
            Some(arr) => arr
                .iter()
                .filter_map(Value::as_str)
                .map(|binding| {
                    page_binding(
                        binding,
                        cfg!(target_os = "macos")
                            && v.get("mac_alt_key").and_then(Value::as_str) == Some("option"),
                    )
                })
                .collect(),
            None => {
                tracing::warn!("settings.get_keybinding returned no bindings array: {v}");
                fallback()
            }
        },
        Err(e) => {
            tracing::warn!(
                "settings.get_keybinding({action}) failed: {e} — using the default keys"
            );
            fallback()
        }
    }
}

/// DOM 변환기가 쓰는 기본 축으로 바꾼다. 빈 조각도 보존해 + 키를 잃지 않는다.
fn page_binding(binding: &str, swap: bool) -> String {
    if !swap {
        return binding.to_owned();
    }
    binding
        .trim()
        .split('+')
        .map(|part| {
            if part.eq_ignore_ascii_case("alt") {
                "extra"
            } else if part.eq_ignore_ascii_case("extra") {
                "alt"
            } else {
                part
            }
        })
        .collect::<Vec<_>>()
        .join("+")
}

/// `command.host_shortcut_changed` 가 문서에 넣은 검색·주소창 이동 바인딩을 바꾸는지.
fn shortcut_change_touches_page_keys(payload: &Value) -> bool {
    payload
        .get("action_ids")
        .and_then(|a| a.as_array())
        .is_some_and(|ids| {
            ids.iter()
                .any(|id| matches!(id.as_str(), Some(FIND_ACTION | ADDRESS_ACTION)))
        })
}

/// 호스트의 recent.query에서 최신 경로를 최대 10개 조회한다.
/// 문서를 생성할 때 주소창 후보에 넣으며, 조회에 실패하면 빈 목록을 쓴다.
fn fetch_recent(host: &HostHandle) -> Vec<String> {
    match host.call("recent.query", json!({ "kind": "markdown" })) {
        Ok(v) => parse_recent(&v),
        Err(e) => {
            tracing::warn!("recent.query fetch failed: {e}");
            Vec::new()
        }
    }
}

/// recent.query 응답의 recent 배열에서 경로를 꺼낸다. 배열이 없으면 빈 목록을 반환한다.
fn parse_recent(v: &Value) -> Vec<String> {
    v.get("recent")
        .and_then(|r| r.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|e| e.get("path").and_then(|p| p.as_str()).map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// 문서 링크를 호스트에 전달한다. 파일은 같은 Pane의 새 탭으로 열도록 요청하고,
/// 외부 URL은 OS의 기본 앱으로 열도록 요청한다.
/// nav_url은 사용자 동작 판정을 위해 호스트가 보낸 값을 그대로 돌려준다.
fn dispatch_link(host: &HostHandle, sid: u32, nav_url: &str, click: render::LinkClick) {
    match click {
        render::LinkClick::File(path) => dispatch_file_link(host, sid, nav_url, &path),
        render::LinkClick::External(url) => dispatch_external_link(host, sid, &url),
    }
}

fn dispatch_file_link(host: &HostHandle, sid: u32, nav_url: &str, path: &std::path::Path) {
    if !path.exists() {
        tracing::debug!("markdown link target does not exist: {}", path.display());
        return;
    }
    if let Err(e) = host.call(
        "file_handler.dispatch",
        file_link_params(sid, nav_url, path),
    ) {
        tracing::warn!("markdown link file dispatch failed: {e}");
    }
}

/// 파일 링크 열기 요청. user_navigation_url을 호스트에 돌려주면 호스트가
/// 페이지 소유자와 엔진의 사용자 제스처 정보를 확인한다. macOS처럼 해당 정보를
/// 제공하지 않거나 확인에 실패하면 에이전트 요청으로 처리해 기존 선택을 유지한다.
/// docs/features/file-handler/index.md#origin-소유권과-비동기-완료.
fn file_link_params(sid: u32, nav_url: &str, path: &std::path::Path) -> Value {
    json!({
        "path": path.to_string_lossy(),
        "depth": "deep",
        "origin_surface_id": sid,
        "user_navigation_url": nav_url,
    })
}

/// 외부 URL 열기를 호스트에 요청한다. 호스트는 surface 소유자를 확인한다.
/// OS 열기 기록: docs/dev-guide/self-verification.md#os-열기와-지연-주입.
fn dispatch_external_link(host: &HostHandle, sid: u32, url: &str) {
    match host.call("webview.open_external", external_link_params(sid, url)) {
        Ok(v) if v.get("opened").and_then(Value::as_bool) == Some(false) => {
            tracing::warn!("markdown external link was not opened by the OS ({url})");
        }
        Ok(_) => {}
        Err(e) => tracing::warn!("markdown external link open failed ({url}): {e}"),
    }
}

/// `webview.open_external` 파라미터. 호출(`HostHandle`)과 떼어 두어 단위 테스트가 wire 모양을 본다.
fn external_link_params(sid: u32, url: &str) -> Value {
    json!({ "surface_id": sid, "url": url })
}

/// 주소창·file-open 팝업의 확정 이동을 host `markdown.navigate` 로 보낸다 — 같은 surface 제자리 이동.
/// 팝업에서 확정했으면 `owner_popup_instance` 로 그 팝업을 실어 host 가 사용자 요청으로 판정하게 한다.
fn navigate(host: &HostHandle, sid: u32, path: &str, owner_popup_instance: Option<u64>) {
    let Some(params) = navigate_params(sid, path, owner_popup_instance) else {
        return;
    };
    if let Err(e) = host.call("markdown.navigate", params) {
        tracing::warn!("markdown navigate failed: {e}");
    }
}

/// `markdown.navigate` 파라미터. 빈 경로면 None이다.
fn navigate_params(sid: u32, path: &str, owner_popup_instance: Option<u64>) -> Option<Value> {
    let path = path.trim();
    if path.is_empty() {
        return None;
    }
    let mut params = json!({ "surface_id": sid, "path": path });
    if let Some(instance) = owner_popup_instance {
        params["owner_popup_instance"] = json!(instance);
    }
    Some(params)
}

/// 외부 `markdown.navigate` 를 host 로 다시 보낼 때 빼는 사용자 출처 증명 필드.
/// host 는 이 플러그인을 호출자로 보므로, 남기면 외부 요청이 사용자 요청으로 판정될 수 있다(docs/features/file-handler/index.md).
const USER_PROOF_FIELDS: [&str; 4] = [
    "owner_popup_instance",
    "picker_request_id",
    "user_navigation_url",
    "origin_surface_id",
];

fn forwarded_navigate_params(mut params: Value) -> Value {
    if let Some(map) = params.as_object_mut() {
        for field in USER_PROOF_FIELDS {
            map.remove(field);
        }
    }
    params
}

fn main() -> anyhow::Result<()> {
    // The pinned SDK predates launch directory initialization in run().
    tasty_utils::path_resolve::init_from_env();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let env = PluginEnv::load()?;
    let tr = Translator::from_plugin_env(&env);
    tasty_plugin_sdk::run(MarkdownPlugin::new(tr))
}

#[cfg(test)]
// 테스트의 let _ = 사용은 제품 코드의 오류 무시 목록에서 제외한다.
#[allow(clippy::let_underscore_must_use)]
mod tests;
