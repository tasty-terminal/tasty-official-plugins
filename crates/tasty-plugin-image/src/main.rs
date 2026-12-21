#![forbid(unsafe_code)]

//! 이미지 픽셀과 편집 상태를 플러그인에서 관리하고 egui-mesh로 그린다.
//! 저장·붙여넣기·파일 탐색은 문서 상태를 바꾸며, 화면 변환·목록 조회는 호스트에 맡긴다.

// 이유: 시험의 let _는 제품 코드에서 반환값을 버리는 목록에 포함하지 않는다.
#![cfg_attr(test, allow(clippy::let_underscore_must_use))]

mod doc;
mod picker;
#[cfg(any(unix, windows))]
mod render;
mod tiled;

use std::collections::HashMap;
use std::sync::mpsc;

use doc::{ImageDoc, SaveFailure, SaveTarget};
use serde_json::{Value, json};
use tasty_plugin_protocol::ThemeWire;
use tasty_plugin_sdk::file_watch::{self, StatGatedDigest, WatchCmd};
use tasty_plugin_sdk::{
    IpcMethodCtx, IpcMethodError, Plugin, PluginEnv, SurfaceCreateCtx, SurfaceResult,
    SurfaceSetContextCtx, Translator, host::HostHandle,
};
use tasty_type_appearance::theme::Theme;

#[cfg(any(unix, windows))]
use tasty_plugin_protocol::EditRequestWire;
#[cfg(any(unix, windows))]
use tasty_plugin_sdk::EguiMeshSurface;
#[cfg(any(unix, windows))]
use tasty_plugin_sdk::egui_surface::edit::{edit_request, report_edit};

const PLUGIN_ID: &str = "com.tasty.image";
const PLUGIN_VERSION: &str = env!("CARGO_PKG_VERSION");

struct ImagePlugin {
    host: Option<HostHandle>,
    /// 화면별 egui 렌더 상태와 공유 버퍼.
    #[cfg(any(unix, windows))]
    meshes: HashMap<u32, EguiMeshSurface>,
    /// surface_id 들 중 폰트(CJK fallback)를 이미 설치한 것 — set_fonts 재업로드 방지.
    #[cfg(any(unix, windows))]
    fonts_installed: std::collections::HashSet<u32>,
    /// surface_id → image document state.
    docs: HashMap<u32, ImageDoc>,
    /// plugin lang 카탈로그 (UI 문자열).
    tr: Translator,
    /// 외부 변경 감시 스레드에 파일 등록·해제를 보내는 채널.
    watch_tx: Option<mpsc::Sender<WatchCmd>>,
}

impl ImagePlugin {
    fn new(tr: Translator) -> Self {
        Self {
            #[cfg(any(unix, windows))]
            meshes: HashMap::new(),
            #[cfg(any(unix, windows))]
            fonts_installed: std::collections::HashSet::new(),
            docs: HashMap::new(),
            tr,
            host: None,
            watch_tx: None,
        }
    }
}

impl Plugin for ImagePlugin {
    fn id(&self) -> &str {
        PLUGIN_ID
    }

    fn version(&self) -> &str {
        PLUGIN_VERSION
    }

    /// 입력칸은 모두 `EditProbe`로 판정하고, 입력칸 밖 붙여넣기는 요청 패스에서 직접 처리해 알리므로
    /// 편집 요청마다 결과를 회신한다.
    fn reports_edit_outcomes(&self) -> bool {
        true
    }

    fn on_start(&mut self, host: HostHandle, bus: tasty_plugin_sdk::BusHandle) {
        self.host = Some(host.clone());
        for event in ["surface.file_step_requested", "surface.refresh_requested"] {
            if let Err(err) = bus.subscribe(event) {
                tracing::warn!("{event}: {err}");
            }
        }
        // 입력이 없을 때도 외부 저장을 반영하도록 별도 스레드에서 감시한다.
        // 메타데이터가 바뀔 때만 내용을 비교해 불필요한 읽기·디코딩을 줄인다.
        let (tx, rx) = mpsc::channel();
        self.watch_tx = Some(tx);
        if let Err(e) = std::thread::Builder::new()
            .name("image-watch".to_string())
            .spawn(move || file_watch::run::<StatGatedDigest>(host, rx, "image.reload"))
        {
            tracing::warn!("image watch worker spawn failed — idle auto-reload disabled: {e}");
        }
    }

    fn on_event(&mut self, ctx: tasty_plugin_sdk::EventDispatchCtx) {
        let Some(host) = self.host.clone() else {
            return;
        };
        let payload = &ctx.envelope.payload;
        if payload["kind"] == "image"
            && let Some(sid) = payload["surface_id"]
                .as_u64()
                .and_then(|v| u32::try_from(v).ok())
        {
            let params = json!({"surface":sid});
            match ctx.envelope.key.as_str() {
                "surface.file_step_requested" => {
                    if let Some(forward) = payload["forward"].as_bool()
                        && self.docs.get(&sid).is_some_and(|d| d.dir_images.len() > 1)
                        && self.image_step(&params, forward).is_ok()
                    {
                        self.repaint_after_edit(&host, &params);
                        self.announce_pending_path(&host, &params);
                    }
                }
                "surface.refresh_requested" => {
                    if let Some(doc) = self.docs.get_mut(&sid)
                        && !doc.is_editing()
                    {
                        doc.refresh_folder();
                        doc.reload_from_disk();
                        self.repaint_after_edit(&host, &params);
                    }
                }
                _ => {}
            }
        }
        if ctx.envelope.key == "file_picker.result" {
            for doc in self.docs.values_mut() {
                picker::receive(doc, &ctx.envelope.payload);
            }
        }
    }

    fn create_surface(&mut self, ctx: SurfaceCreateCtx) -> SurfaceResult {
        // SDK가 전달한 전체 요청에서 중첩된 파일 파라미터를 읽는다.
        let file = surface_param_file(&ctx.params);
        self.watch_register(ctx.surface_id, file.clone());
        self.docs.insert(ctx.surface_id, ImageDoc::new(file));
        SurfaceResult::default()
    }

    fn destroy_surface(&mut self, surface_id: u32) {
        #[cfg(any(unix, windows))]
        {
            self.meshes.remove(&surface_id);
            self.fonts_installed.remove(&surface_id);
        }
        self.docs.remove(&surface_id);
        self.watch_unregister(surface_id);
    }

    fn handle_ipc_method(&mut self, ctx: IpcMethodCtx) -> Result<Value, IpcMethodError> {
        match ctx.method.as_str() {
            // 이전 IPC 호출자가 변환을 기다리면 호스트가 이 worker의 화면을 회수할 수 없다.
            "image.open" => Err(IpcMethodError::invalid_params(
                "use surface.file.open with kind=image and surface_id",
            )),
            "image.list" => Ok(ctx
                .host
                .call("surface.file.list", json!({"kind":"image"}))?),
            // 사용자 입력 없이 문서가 바뀌므로 마지막 컨텍스트로 다시 그린다.
            "image.save" | "image.export_png" => {
                let out = self.image_save(&ctx.params)?;
                self.repaint_after_edit(&ctx.host, &ctx.params);
                self.announce_pending_path(&ctx.host, &ctx.params);
                Ok(out)
            }
            // 파일 읽기와 문서 변경은 플러그인 처리 스레드에서 수행한다.
            "image.reload" => {
                let out = self.image_reload(&ctx.params)?;
                self.repaint_after_edit(&ctx.host, &ctx.params);
                Ok(out)
            }
            "image.paste" => {
                let out = self.image_paste(&ctx.params)?;
                self.repaint_after_edit(&ctx.host, &ctx.params);
                Ok(out)
            }
            "image.next" => {
                let out = self.image_step(&ctx.params, true)?;
                self.repaint_after_edit(&ctx.host, &ctx.params);
                self.announce_pending_path(&ctx.host, &ctx.params);
                Ok(out)
            }
            "image.prev" => {
                let out = self.image_step(&ctx.params, false)?;
                self.repaint_after_edit(&ctx.host, &ctx.params);
                self.announce_pending_path(&ctx.host, &ctx.params);
                Ok(out)
            }
            other => Err(IpcMethodError::not_found(other)),
        }
    }

    fn paint_surface(&mut self, ctx: SurfaceSetContextCtx) {
        self.paint(ctx);
    }
}

impl ImagePlugin {
    /// IPC 처리로 문서 경로가 바뀌었으면 호스트에 알린다.
    fn announce_pending_path(&mut self, host: &HostHandle, params: &Value) {
        if let Ok(sid) = require_surface(params)
            && let Some(path) = self
                .docs
                .get_mut(&sid)
                .and_then(ImageDoc::take_path_for_host)
        {
            announce_surface_path(host, sid, path);
        }
    }

    fn image_save(&mut self, params: &Value) -> Result<Value, IpcMethodError> {
        let sid = require_surface(params)?;
        let explicit = params
            .get("path")
            .and_then(|v| v.as_str())
            .map(String::from);
        let doc = self.docs.get_mut(&sid).ok_or_else(|| {
            IpcMethodError::invalid_params(&format!("Surface {sid} is not an image"))
        })?;
        let explicit_given = explicit.is_some();
        let final_path = match explicit {
            Some(p) => {
                doc::resolve_save_path(&p).map_err(|err| IpcMethodError::invalid_params(&err))?
            }
            None => match doc.save_target() {
                SaveTarget::Write(p) => p,
                SaveTarget::NoPath => {
                    return Err(IpcMethodError::invalid_params(
                        "No save path: provide 'path' or open a file first",
                    ));
                }
                SaveTarget::Exists(p) => {
                    return Err(IpcMethodError::invalid_params(&format!(
                        "Save target already exists: {p}. Provide 'path' to save elsewhere"
                    )));
                }
            },
        };
        // 경로 없는 저장은 옆 `.png` 를 새 파일로만 만든다. 명시한 경로는 덮어쓴다.
        let written = if explicit_given {
            doc.save_png(&final_path).map_err(SaveFailure::Failed)
        } else {
            doc.write_save_target(&final_path)
        };
        match written {
            Ok(()) => {
                if doc.is_blank() {
                    doc.adopt_saved_path(final_path.clone());
                } else if !explicit_given {
                    doc.adopt_if_saved_elsewhere(&final_path);
                }
                // 직접 저장한 내용을 외부 변경으로 다시 읽지 않도록 감시 기준을 갱신한다.
                let watched = doc.file_path.clone();
                self.watch_register(sid, watched);
                Ok(json!({ "ok": true, "path": final_path }))
            }
            Err(SaveFailure::Exists(p)) => Err(IpcMethodError::invalid_params(&format!(
                "Save target already exists: {p}. Provide 'path' to save elsewhere"
            ))),
            Err(SaveFailure::Failed(e)) => Err(IpcMethodError::new(format!("save failed: {e}"))),
        }
    }

    /// 파일을 다시 읽어 문서에 반영한다. 편집 중이면 미뤄 둔다(`apply_external_change`).
    fn image_reload(&mut self, params: &Value) -> Result<Value, IpcMethodError> {
        let sid = require_surface(params)?;
        let doc = self.docs.get_mut(&sid).ok_or_else(|| {
            IpcMethodError::invalid_params(&format!("Surface {sid} is not an image"))
        })?;
        let applied = doc.apply_external_change();
        Ok(json!({ "ok": true, "surface_id": sid, "applied": applied }))
    }

    /// 감시 파일과 비교 기준을 등록·갱신한다.
    fn watch_register(&self, surface_id: u32, path: Option<String>) {
        let Some(tx) = &self.watch_tx else { return };
        if tx.send(WatchCmd::Register { surface_id, path }).is_err() {
            tracing::warn!(
                "image watch: register send failed for surface {surface_id} (worker gone)"
            );
        }
    }

    fn watch_unregister(&self, surface_id: u32) {
        let Some(tx) = &self.watch_tx else { return };
        if tx.send(WatchCmd::Unregister { surface_id }).is_err() {
            tracing::warn!(
                "image watch: unregister send failed for surface {surface_id} (worker gone)"
            );
        }
    }

    fn image_paste(&mut self, params: &Value) -> Result<Value, IpcMethodError> {
        let sid = require_surface(params)?;
        let color_image = read_clipboard_image()?;
        let doc = self.docs.get_mut(&sid).ok_or_else(|| {
            IpcMethodError::invalid_params(&format!("Surface {sid} is not an image"))
        })?;
        doc.ensure_loaded();
        doc.paste_image(color_image);
        Ok(json!({ "ok": true, "surface_id": sid }))
    }

    fn image_step(&mut self, params: &Value, forward: bool) -> Result<Value, IpcMethodError> {
        let sid = require_surface(params)?;
        let doc = self.docs.get_mut(&sid).ok_or_else(|| {
            IpcMethodError::invalid_params(&format!("Surface {sid} is not an image"))
        })?;
        doc.ensure_loaded();
        // 편집 중 이동하면 화면은 그대로인데 저장·감시 경로만 바뀐다. 편집을 끝낸 뒤 이동하게 한다.
        if doc.is_editing() {
            return Err(IpcMethodError::invalid_params(
                "Image is being edited: save or cancel the edit before moving to another image",
            ));
        }
        let new_path = if forward {
            doc.step_next()
        } else {
            doc.step_prev()
        };
        match new_path {
            Some(path) => {
                doc.load_after_navigation();
                // 선택한 파일로 감시 대상도 바꾼다.
                self.watch_register(sid, Some(path.clone()));
                Ok(json!({ "ok": true, "path": path }))
            }
            None => Err(IpcMethodError::invalid_params(
                "No sibling images available",
            )),
        }
    }

    /// `set_context` 한 frame 을 그려 host 에 mesh 를 회신한다.
    #[cfg(any(unix, windows))]
    fn paint(&mut self, ctx: SurfaceSetContextCtx) {
        let sid = ctx.params.surface_id;

        // host 가 Theme 을 아직 안 보냈으면 토큰을 풀 수 없으므로 이 frame 은 건너뛴다.
        let Some(theme) = ctx.params.theme.as_ref().map(theme_from_wire) else {
            tracing::debug!("image surface {sid}: set_context without theme — skipping paint");
            return;
        };

        let tr = &self.tr;

        let doc = self.docs.entry(sid).or_insert_with(|| ImageDoc::new(None));
        doc.ensure_loaded();
        doc.ensure_brush_themed(theme.accent_danger().to_egui());

        let is_new = !self.meshes.contains_key(&sid);
        let mesh = self
            .meshes
            .entry(sid)
            .or_insert_with(|| EguiMeshSurface::new(sid));
        if is_new {
            // 인스턴스마다 CJK 대체 폰트를 한 번 설치한다.
            install_fonts(mesh.context());
            self.fonts_installed.insert(sid);
        }

        let result = mesh.paint(&ctx.host, &ctx.params, |egui_ctx| {
            paint_pass(egui_ctx, &theme, tr, doc, || {
                read_clipboard_image().map_err(|e| e.message)
            });
        });
        if let Err(e) = result {
            tracing::warn!("image surface {sid} paint failed: {e}");
        }
        picker::dispatch(doc, sid, |method, params| {
            ctx.host.call(method, params).map_err(|e| e.to_string())
        });
        if let Some(path) = doc.take_path_for_host() {
            announce_surface_path(&ctx.host, sid, path);
        }
    }

    /// IPC로 바뀐 문서를 마지막 컨텍스트와 빈 입력으로 다시 그린다. 테마가 없으면 생략한다.
    #[cfg(any(unix, windows))]
    fn repaint_after_edit(&mut self, host: &HostHandle, params: &Value) {
        let Ok(sid) = require_surface(params) else {
            return;
        };
        let Some(theme) = self
            .meshes
            .get(&sid)
            .and_then(|m| m.last_theme())
            .map(theme_from_wire)
        else {
            return;
        };
        let tr = &self.tr;
        let Some(doc) = self.docs.get_mut(&sid) else {
            return;
        };
        doc.ensure_loaded();
        doc.ensure_brush_themed(theme.accent_danger().to_egui());
        let Some(mesh) = self.meshes.get_mut(&sid) else {
            return;
        };
        let result = mesh.repaint_last(host, |egui_ctx| {
            render::draw(egui_ctx, &theme, tr, doc);
        });
        if let Err(e) = result {
            tracing::warn!("image surface {sid} repaint failed: {e}");
        }
    }

    /// Unix·Windows 외에는 공유 버퍼 그리기를 생략한다.
    #[cfg(not(any(unix, windows)))]
    fn paint(&mut self, _ctx: SurfaceSetContextCtx) {}

    /// Unix·Windows 외에는 다시 그리기도 생략한다.
    #[cfg(not(any(unix, windows)))]
    fn repaint_after_edit(&mut self, _host: &HostHandle, _params: &Value) {}
}

/// 새 경로로 저장하거나 이동한 이미지를 호스트의 `surface.file.open`으로 같은 surface에서 다시 연다.
/// 호스트가 탭 제목과 복원 경로를 바꾸고 surface를 다시 만들어, 새 문서가 그 파일을 감시한다.
/// 호스트는 다시 만들 때 이 플러그인의 응답을 기다리므로 플러그인 처리 스레드에서 호출하면
/// 서로 기다리다 호출 시한(60초)까지 멈춘다. 그래서 별도 스레드에서 호출한다.
fn announce_surface_path(host: &HostHandle, surface_id: u32, path: String) {
    let host = host.clone();
    let spawned = std::thread::Builder::new()
        .name("image-path-announce".to_string())
        .spawn(move || {
            let params = json!({ "kind":"image", "surface_id": surface_id, "path": path });
            if let Err(e) = host.call("surface.file.open", params) {
                tracing::warn!(
                    "image surface {surface_id}: surface.file.open after path change failed: {e}"
                );
            }
        });
    if let Err(e) = spawned {
        tracing::warn!("image surface {surface_id}: path announce thread spawn failed: {e}");
    }
}

/// IPC의 surface 인자를 읽는다.
fn require_surface(params: &Value) -> Result<u32, IpcMethodError> {
    params
        .get("surface")
        .and_then(|v| v.as_u64())
        .map(|v| v as u32)
        .ok_or_else(|| IpcMethodError::invalid_params("missing 'surface'"))
}

/// `paint` 의 egui 패스 하나. 붙여넣기와 편집 요청을 먼저 처리하고 그 결과를 같은 패스에서 그린다.
#[cfg(any(unix, windows))]
fn paint_pass(
    ctx: &egui::Context,
    theme: &Theme,
    tr: &Translator,
    doc: &mut ImageDoc,
    read: impl FnOnce() -> Result<egui::ColorImage, String>,
) {
    handle_edit_input(ctx, doc, read);
    render::draw(ctx, theme, tr, doc);
}

/// 이 egui 패스의 붙여넣기와 편집 요청을 처리한다. `render::draw` 앞에서 부른다. 요청 앞 입력(클릭 등)이
/// 처리된 뒤의 포커스를 보도록 패스 안에서 판정한다. 이미지는 이 프로세스가 클립보드에서 직접 읽는다.
///
/// - 입력칸에 포커스가 있으면 아무것도 하지 않는다. 그 칸의 `EditProbe`가 결과를 정하고, 이미지는 읽지
///   않는다(입력칸에는 텍스트만 붙인다).
/// - 붙여넣기(`Paste`·`PasteText`)는 클립보드 이미지를 떠 있는 선택으로 붙이고 붙였는지 알린다. 텍스트와
///   이미지가 함께 든 클립보드에서도 이미지가 붙도록 `PasteText`도 이미지를 읽는다.
/// - 잘라내기는 입력칸 밖에서 할 일이 없으므로 실행 안 함으로 알린다. 복사와 모르는 동작은 SDK가 정한다.
/// - 요청 패스가 아닌데 빈 붙여넣기가 있으면 회신을 모르는 호스트가 보낸 형식 붙여넣기다. 같은 포커스
///   판정으로 이미지를 붙이고 회신은 하지 않는다.
#[cfg(any(unix, windows))]
fn handle_edit_input(
    ctx: &egui::Context,
    doc: &mut ImageDoc,
    read: impl FnOnce() -> Result<egui::ColorImage, String>,
) {
    let Some(request) = edit_request(ctx) else {
        let raw_paste = ctx.input(|i| {
            i.events
                .iter()
                .any(|e| matches!(e, egui::Event::Paste(text) if text.is_empty()))
        });
        if raw_paste && !render::field_has_focus(ctx, doc) {
            doc.paste_from_clipboard(read);
        }
        return;
    };
    if render::field_has_focus(ctx, doc) {
        return;
    }
    match request.edit {
        EditRequestWire::Paste | EditRequestWire::PasteText { .. } => {
            let pasted = doc.paste_from_clipboard(read);
            report_edit(ctx, pasted);
        }
        EditRequestWire::Cut => report_edit(ctx, false),
        EditRequestWire::Copy | EditRequestWire::Unknown => {}
    }
}

/// Read the system clipboard image into a `ColorImage` (paste → floating selection).
fn read_clipboard_image() -> Result<egui::ColorImage, IpcMethodError> {
    let mut cb = arboard::Clipboard::new()
        .map_err(|e| IpcMethodError::new(format!("clipboard open failed: {e}")))?;
    let image = cb
        .get_image()
        .map_err(|e| IpcMethodError::invalid_params(&format!("no image on clipboard: {e}")))?;
    // 외부 입력 (클립보드 이미지 바이트) → ColorImage 픽셀.
    #[allow(clippy::disallowed_methods)]
    let pixels: Vec<egui::Color32> = image
        .bytes
        .chunks_exact(4)
        .map(|c| egui::Color32::from_rgba_unmultiplied(c[0], c[1], c[2], c[3]))
        .collect();
    Ok(egui::ColorImage::new([image.width, image.height], pixels))
}

/// surface.create envelope 에서 `file` 을 꺼낸다 (nested `params.file`, flat fallback).
fn surface_param_file(envelope: &Value) -> Option<String> {
    envelope
        .get("params")
        .and_then(|p| p.get("file"))
        .or_else(|| envelope.get("file"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
}

/// 전달받은 색·밝기·확대 비율로 테마를 만든다.
fn theme_from_wire(w: &ThemeWire) -> Theme {
    Theme::with_colors_and_zoom(w.colors.clone(), w.is_light, w.ui_zoom)
}

/// 구할 수 있는 시스템 CJK 폰트를 대체 폰트로 추가한다.
#[cfg(any(unix, windows))]
fn install_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    tasty_egui_theme::install_system_cjk_fallback(&mut fonts);
    // 호스트와 같은 검사 함수로 언어팩 폰트를 대체 폰트 목록 끝에 추가한다.
    if let Some(path) = std::env::var_os("TASTY_LOCALE_FONT").filter(|v| !v.is_empty()) {
        let path = std::path::PathBuf::from(path);
        let face = tasty_egui_theme::locale_font_face_from_env();
        if let Err(e) = tasty_egui_theme::install_locale_font_fallback(&mut fonts, &path, face) {
            tracing::warn!(
                "locale font at {} could not be installed: {e}",
                path.display()
            );
        }
    }
    ctx.set_fonts(fonts);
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
    tasty_plugin_sdk::run(ImagePlugin::new(tr))
}

/// 시험 전용 임시 폴더. main.rs 와 doc.rs 시험이 함께 쓴다.
#[cfg(test)]
mod scratch {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// 만든 순간부터 소유하는 `tasty-image-<what>-<pid>-<n>` 폴더. 정상 경로는 `close`로 지우고 그
    /// 결과를 돌려준다. `close` 없이 풀리면(패닉) drop 이 지우되 실패는 버린다.
    pub(crate) struct ScratchDir {
        path: Option<PathBuf>,
    }

    impl ScratchDir {
        /// 새 폴더를 만든다. 같은 이름이 이미 있으면 그 폴더는 건드리지 않고 다음 번호로 만든다.
        pub(crate) fn new(what: &str) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            for _ in 0..1000 {
                let path = std::env::temp_dir().join(format!(
                    "tasty-image-{what}-{}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                ));
                match std::fs::create_dir(&path) {
                    Ok(()) => return Self { path: Some(path) },
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(e) => panic!("시험 폴더 {} 생성 실패: {e}", path.display()),
                }
            }
            panic!("시험 폴더 이름 tasty-image-{what}-* 를 1000번 안에 얻지 못했다")
        }

        pub(crate) fn path(&self) -> &Path {
            self.path.as_deref().expect("닫지 않은 폴더여야 한다")
        }

        pub(crate) fn join(&self, name: impl AsRef<Path>) -> PathBuf {
            self.path().join(name)
        }

        /// 폴더를 지우고 그 결과를 돌려준다. 그 뒤 drop 은 다시 지우지 않는다.
        pub(crate) fn close(mut self) -> std::io::Result<()> {
            let path = self.path.take().expect("닫지 않은 폴더여야 한다");
            std::fs::remove_dir_all(path)
        }
    }

    impl Drop for ScratchDir {
        fn drop(&mut self) {
            if let Some(path) = self.path.take() {
                let _ = std::fs::remove_dir_all(path); // 패닉 경로 best-effort — 실패는 버린다.
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch::ScratchDir;

    #[test]
    fn surface_param_file_reads_nested_and_flat() {
        assert_eq!(
            surface_param_file(&json!({ "params": { "file": "/a/b.png" } })).as_deref(),
            Some("/a/b.png")
        );
        assert_eq!(
            surface_param_file(&json!({ "file": "/c/d.png" })).as_deref(),
            Some("/c/d.png")
        );
        assert_eq!(surface_param_file(&json!({ "params": {} })), None);
    }

    #[test]
    fn create_surface_inserts_doc() {
        let mut p = ImagePlugin::new(Translator::default());
        p.create_surface(SurfaceCreateCtx {
            surface_id: 1,
            kind: "image".into(),
            cwd: None,
            params: json!({ "surface_id": 1, "kind": "image", "params": { "file": "/x/y.png" } }),
        });
        assert_eq!(
            p.docs.get(&1).unwrap().file_path.as_deref(),
            Some("/x/y.png")
        );
    }

    #[test]
    fn save_without_surface_is_invalid_params() {
        let mut p = ImagePlugin::new(Translator::default());
        let err = p.image_save(&json!({})).unwrap_err();
        assert_eq!(err.code, -32602);
    }

    /// 시험 전용 폴더와 그 안의 PNG 경로. 폴더는 시험 끝에 `close`로 지운다.
    fn probe_path(what: &str) -> (ScratchDir, std::path::PathBuf) {
        let dir = ScratchDir::new(what);
        let path = dir.join(format!("{what}.png"));
        (dir, path)
    }

    #[test]
    fn relative_save_writes_and_adopts_the_host_path() {
        use tasty_utils::path_resolve::{
            LaunchDir, pop_launch_dir_override, push_launch_dir_override,
        };

        let (dir, path) = probe_path("host-relative");
        let mut plugin = ImagePlugin::new(Translator::default());
        let mut doc = ImageDoc::new(None);
        doc.ensure_loaded();
        plugin.docs.insert(1, doc);
        push_launch_dir_override(LaunchDir::Known(path.parent().unwrap().to_owned()));
        let result = plugin.image_save(&json!({"surface": 1, "path": "host-relative.png"}));
        pop_launch_dir_override();
        let expected = path.to_str().unwrap();
        assert_eq!(result.unwrap()["path"], expected);
        assert!(image::open(&path).is_ok());
        assert_eq!(
            plugin
                .docs
                .get_mut(&1)
                .unwrap()
                .take_path_for_host()
                .as_deref(),
            Some(expected)
        );
        dir.close().unwrap();
    }

    #[test]
    fn missing_host_directory_never_falls_back_to_the_plugin_directory() {
        use tasty_utils::path_resolve::{
            LaunchDir, pop_launch_dir_override, push_launch_dir_override,
        };

        let absolute = std::env::current_dir().unwrap().join("absolute.png");
        let raw = absolute.to_str().unwrap();
        push_launch_dir_override(LaunchDir::Unavailable("missing".into()));
        let relative = doc::resolve_save_path("relative.png");
        let resolved = doc::resolve_save_path(raw);
        pop_launch_dir_override();
        assert!(relative.is_err());
        assert_eq!(resolved.unwrap(), raw);
    }

    /// 새 캔버스를 경로를 주어 저장하면 그 경로를 호스트에 한 번 알릴 경로로 남겨야 한다.
    #[test]
    fn saving_a_new_canvas_to_a_path_queues_that_path_for_the_host_once() {
        let mut p = ImagePlugin::new(Translator::default());
        p.create_surface(SurfaceCreateCtx {
            surface_id: 1,
            kind: "image".into(),
            cwd: None,
            params: json!({ "surface_id": 1, "kind": "image", "params": {} }),
        });
        p.docs
            .get_mut(&1)
            .expect("문서가 있어야 한다")
            .ensure_loaded();
        let (dir, path) = probe_path("saveas-host");
        let file = path.to_string_lossy().into_owned();

        p.image_save(&json!({ "surface": 1, "path": file }))
            .expect("새 캔버스 저장이 성공해야 한다");
        let doc = p.docs.get_mut(&1).expect("문서가 있어야 한다");
        assert_eq!(doc.file_path.as_deref(), Some(file.as_str()));
        assert_eq!(
            doc.take_path_for_host().as_deref(),
            Some(file.as_str()),
            "저장한 경로를 호스트에 알려 탭 제목·복원 경로·감시 대상을 바꾸게 해야 한다"
        );
        assert_eq!(
            doc.take_path_for_host(),
            None,
            "같은 경로를 두 번 알리지 않아야 한다"
        );
        dir.close().expect("시험 폴더 정리 실패");
    }

    /// 같은 폴더에 PNG 두 장을 둔 시험용 폴더와 첫 파일 경로.
    fn two_image_dir(what: &str) -> (ScratchDir, String, String) {
        let dir = ScratchDir::new(what);
        let first = dir.join("a.png");
        let second = dir.join("b.png");
        for (path, rgb) in [(&first, [255, 0, 0]), (&second, [0, 0, 255])] {
            image::RgbImage::from_pixel(4, 4, image::Rgb(rgb))
                .save(path)
                .expect("probe png 저장 실패");
        }
        (
            dir,
            first.to_string_lossy().into_owned(),
            second.to_string_lossy().into_owned(),
        )
    }

    fn plugin_with_file(file: &str) -> ImagePlugin {
        let mut p = ImagePlugin::new(Translator::default());
        p.create_surface(SurfaceCreateCtx {
            surface_id: 1,
            kind: "image".into(),
            cwd: None,
            params: json!({ "surface_id": 1, "kind": "image", "params": { "file": file } }),
        });
        p.docs
            .get_mut(&1)
            .expect("문서가 있어야 한다")
            .ensure_loaded();
        p
    }

    /// 다음 이미지로 넘어가면 그 경로를 호스트에 알려 탭 제목·복원 경로·감시 대상을 바꾸게 해야 한다.
    #[test]
    fn stepping_to_a_sibling_queues_its_path_for_the_host() {
        let (dir, first, second) = two_image_dir("step-host");
        let mut p = plugin_with_file(&first);

        p.image_step(&json!({ "surface": 1 }), true)
            .expect("다음 이미지로 넘어가야 한다");
        let doc = p.docs.get_mut(&1).expect("문서가 있어야 한다");
        assert_eq!(doc.file_path.as_deref(), Some(second.as_str()));
        assert_eq!(doc.take_path_for_host().as_deref(), Some(second.as_str()));
        dir.close().expect("시험 폴더 정리 실패");
    }

    /// 편집 중 next/prev 는 거절한다. 문서 경로·위치가 바뀌면 이후 저장이 다른 파일에 쓰고,
    /// 호스트에 알리면 다시 만들면서 편집을 잃는다.
    #[test]
    fn stepping_during_an_edit_is_refused_and_keeps_the_document_path() {
        let (dir, first, _second) = two_image_dir("step-edit");
        let mut p = plugin_with_file(&first);
        p.docs
            .get_mut(&1)
            .expect("문서가 있어야 한다")
            .enter_edit_mode();

        for forward in [true, false] {
            let err = p
                .image_step(&json!({ "surface": 1 }), forward)
                .expect_err("편집 중 이동은 거절해야 한다");
            assert_eq!(err.code, -32602);
        }
        let doc = p.docs.get_mut(&1).expect("문서가 있어야 한다");
        assert!(doc.is_editing(), "편집 세션이 유지되어야 한다");
        assert_eq!(doc.file_path.as_deref(), Some(first.as_str()));
        assert_eq!(doc.current_index, 0);
        assert_eq!(doc.take_path_for_host(), None);
        dir.close().expect("시험 폴더 정리 실패");
    }

    /// 파일을 연 문서를 다른 경로로 내보내는 저장은 문서 경로를 바꾸지 않으므로 호스트에 알리지 않는다.
    #[test]
    fn exporting_an_opened_file_to_another_path_does_not_move_the_surface() {
        let (dir, src) = probe_path("export-src");
        image::RgbImage::from_pixel(4, 4, image::Rgb([255, 0, 0]))
            .save(&src)
            .expect("probe png 저장 실패");
        let dst = dir.join("export-dst.png");
        let mut p = ImagePlugin::new(Translator::default());
        p.create_surface(SurfaceCreateCtx {
            surface_id: 1,
            kind: "image".into(),
            cwd: None,
            params: json!({ "surface_id": 1, "kind": "image", "params": { "file": src.to_string_lossy() } }),
        });
        p.docs
            .get_mut(&1)
            .expect("문서가 있어야 한다")
            .ensure_loaded();

        p.image_save(&json!({ "surface": 1, "path": dst.to_string_lossy() }))
            .expect("내보내기 저장이 성공해야 한다");
        let doc = p.docs.get_mut(&1).expect("문서가 있어야 한다");
        assert_eq!(
            doc.file_path.as_deref(),
            Some(src.to_string_lossy().as_ref())
        );
        assert_eq!(doc.take_path_for_host(), None);
        dir.close().expect("시험 폴더 정리 실패");
    }

    /// 파일을 연 서피스에서 새 캔버스를 만든 뒤 경로 없이 저장하면 원래 파일을 덮어쓰지 않아야 한다.
    #[test]
    fn saving_a_new_canvas_without_a_path_leaves_the_opened_file_intact() {
        let (dir, path) = probe_path("newcanvas-save");
        image::RgbImage::from_pixel(4, 4, image::Rgb([255, 0, 0]))
            .save(&path)
            .expect("probe png 저장 실패");
        let file = path.to_string_lossy().into_owned();
        let mut p = ImagePlugin::new(Translator::default());
        p.create_surface(SurfaceCreateCtx {
            surface_id: 1,
            kind: "image".into(),
            cwd: None,
            params: json!({ "surface_id": 1, "kind": "image", "params": { "file": file } }),
        });
        let doc = p.docs.get_mut(&1).expect("문서가 있어야 한다");
        doc.ensure_loaded();
        doc.create_blank_canvas(8, 8);

        let err = p.image_save(&json!({ "surface": 1 })).unwrap_err();
        assert_eq!(err.code, -32602, "경로가 없으면 저장을 거절해야 한다");
        let on_disk = image::open(&path).expect("원래 파일을 읽을 수 있어야 한다");
        assert_eq!(
            (on_disk.width(), on_disk.height()),
            (4, 4),
            "원래 파일이 새 캔버스로 덮어써지지 않아야 한다"
        );
        dir.close().expect("시험 폴더 정리 실패");
    }

    /// 경로 없는 `image.save` 도 비-PNG 문서를 옆 `.png` 로 쓰고 문서를 옮기며, 그 파일이 이미
    /// 있으면 -32602 로 거절하고 아무 파일도 바꾸지 않는다.
    #[test]
    fn saving_a_jpg_without_a_path_follows_the_png_beside_it_rule() {
        let (dir, png) = probe_path("ipc-save-jpg");
        let jpg = png.with_extension("jpg");
        image::RgbImage::from_pixel(4, 4, image::Rgb([255, 0, 0]))
            .save(&jpg)
            .expect("probe jpg 저장 실패");
        let jpg_bytes = std::fs::read(&jpg).expect("jpg 읽기");
        let (jpg_s, png_s) = (
            jpg.to_string_lossy().into_owned(),
            png.to_string_lossy().into_owned(),
        );

        let mut p = plugin_with_file(&jpg_s);
        let out = p
            .image_save(&json!({ "surface": 1 }))
            .expect("옆 .png 가 없으면 저장해야 한다");
        assert_eq!(out["path"], png_s.as_str());
        let doc = p.docs.get_mut(&1).expect("문서가 있어야 한다");
        assert_eq!(doc.file_path.as_deref(), Some(png_s.as_str()));
        assert_eq!(doc.take_path_for_host().as_deref(), Some(png_s.as_str()));

        let png_bytes = std::fs::read(&png).expect("png 읽기");
        let mut p = plugin_with_file(&jpg_s);
        let err = p.image_save(&json!({ "surface": 1 })).unwrap_err();
        assert_eq!(err.code, -32602, "이미 있는 .png 는 덮어쓰지 않는다");
        let doc = p.docs.get_mut(&1).expect("문서가 있어야 한다");
        assert_eq!(doc.file_path.as_deref(), Some(jpg_s.as_str()));
        assert_eq!(doc.take_path_for_host(), None);
        assert_eq!(std::fs::read(&png).expect("png 읽기"), png_bytes);
        assert_eq!(std::fs::read(&jpg).expect("jpg 읽기"), jpg_bytes);
        dir.close().expect("시험 폴더 정리 실패");
    }

    #[test]
    fn the_plugin_promises_edit_outcomes() {
        assert!(ImagePlugin::new(Translator::default()).reports_edit_outcomes());
    }

    /// 호스트 편집 요청과 붙여넣기 처리 시험. 실제 paint 와 같은 순서(`handle_edit_input` 뒤 `render::draw`)로
    /// 프레임을 돌리고 회신을 읽는다.
    #[cfg(any(unix, windows))]
    mod edit_input {
        use super::*;
        use std::cell::Cell;
        use tasty_plugin_protocol::{
            EditResultWire, PointerButtonWire, RawInputEventWire, RawInputWire,
            SurfaceSetContextParams,
        };

        type Outcomes = Vec<(u64, EditResultWire, Option<String>)>;
        type Reader<'a> = &'a mut dyn FnMut() -> Result<egui::ColorImage, String>;

        struct Rig {
            mesh: EguiMeshSurface,
            theme: Theme,
            tr: Translator,
            doc: ImageDoc,
            width_px: u32,
            height_px: u32,
            ppp: f32,
        }

        /// 내장 언어 문구 폴더.
        fn lang_dir() -> std::path::PathBuf {
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("lang")
        }

        impl Rig {
            fn new(doc: ImageDoc) -> Self {
                Self {
                    mesh: EguiMeshSurface::new(1),
                    theme: Theme::with_colors_and_zoom(
                        tasty_themes::mocha_fallback_colors(),
                        false,
                        1.0,
                    ),
                    tr: Translator::default(),
                    doc,
                    width_px: 800,
                    height_px: 600,
                    ppp: 1.0,
                }
            }

            /// UI 배율과 내장 언어 문구로 그리는 표면. 제품처럼 시스템 CJK 대체 글꼴을 설치한다.
            fn with_setup(doc: ImageDoc, scale: f32, locale: &str) -> Self {
                let mesh = EguiMeshSurface::new(1);
                install_fonts(mesh.context());
                Self {
                    mesh,
                    theme: Theme::with_colors_and_zoom(
                        tasty_themes::mocha_fallback_colors(),
                        false,
                        scale,
                    ),
                    tr: Translator::load(&lang_dir(), locale),
                    doc,
                    width_px: 800,
                    height_px: 600,
                    ppp: 1.0,
                }
            }

            fn frame(&mut self, events: Vec<RawInputEventWire>, read: Reader<'_>) -> Outcomes {
                let params = SurfaceSetContextParams {
                    surface_id: 1,
                    width_px: self.width_px,
                    height_px: self.height_px,
                    pixels_per_point: self.ppp,
                    raw_input: RawInputWire {
                        events,
                        ..Default::default()
                    },
                    theme: None,
                    need_full_textures: false,
                };
                let Self { theme, tr, doc, .. } = self;
                let _ = self.mesh.run_frame(&params, |ctx| {
                    paint_pass(ctx, theme, tr, doc, &mut *read);
                });
                self.mesh.take_edit_outcomes()
            }

            fn ctx(&self) -> &egui::Context {
                self.mesh.context()
            }

            fn has_focus(&self, id: egui::Id) -> bool {
                self.ctx().memory(|m| m.has_focus(id))
            }

            fn center_of(&self, id: egui::Id) -> egui::Pos2 {
                self.ctx()
                    .read_response(id)
                    .expect("직전 프레임에 그린 위젯이어야 한다")
                    .rect
                    .center()
            }
        }

        fn no_read() -> Result<egui::ColorImage, String> {
            panic!("입력칸이 받은 붙여넣기는 클립보드 이미지를 읽지 않아야 한다")
        }

        fn image() -> Result<egui::ColorImage, String> {
            Ok(egui::ColorImage::filled([2, 2], egui::Color32::YELLOW))
        }

        fn request(edit_id: u64, edit: EditRequestWire) -> RawInputEventWire {
            RawInputEventWire::EditRequest { edit_id, edit }
        }

        fn paste_text(text: &str) -> EditRequestWire {
            EditRequestWire::PasteText { text: text.into() }
        }

        fn click_at(pos: egui::Pos2) -> Vec<RawInputEventWire> {
            let button = |pressed| RawInputEventWire::PointerButton {
                x: pos.x,
                y: pos.y,
                button: PointerButtonWire::Primary,
                pressed,
                modifiers: Default::default(),
            };
            vec![
                RawInputEventWire::PointerMoved { x: pos.x, y: pos.y },
                button(true),
                button(false),
            ]
        }

        fn floating(doc: &ImageDoc) -> bool {
            matches!(doc.edit_state, doc::EditState::FloatingSelection { .. })
        }

        /// 이미지를 연 보기 모드 문서. 돌려준 폴더는 시험 끝에 지운다.
        fn loaded_doc(what: &str) -> (ScratchDir, ImageDoc) {
            let (dir, first, _second) = two_image_dir(what);
            let mut doc = ImageDoc::new(Some(first));
            doc.ensure_loaded();
            (dir, doc)
        }

        /// Save As 팝업을 열고 빈 저장 경로 칸이 스스로 포커스를 가진 상태.
        fn save_as_focused() -> Rig {
            let mut doc = ImageDoc::new(None);
            doc.open_save_as();
            let mut rig = Rig::new(doc);
            rig.frame(Vec::new(), &mut no_read);
            rig.frame(Vec::new(), &mut no_read);
            assert!(rig.has_focus(render::save_path_id()));
            rig
        }

        #[test]
        fn save_path_field_takes_pasted_text_and_skips_the_clipboard_image() {
            let mut rig = save_as_focused();
            let out = rig.frame(vec![request(1, paste_text("out.png"))], &mut no_read);
            assert_eq!(rig.doc.save_path_buffer, "out.png");
            assert_eq!(out, vec![(1, EditResultWire::Acted, None)]);
        }

        #[test]
        fn a_format_paste_into_the_focused_field_does_nothing() {
            let mut rig = save_as_focused();
            let out = rig.frame(vec![request(2, EditRequestWire::Paste)], &mut no_read);
            assert_eq!(rig.doc.save_path_buffer, "");
            assert_eq!(out, vec![(2, EditResultWire::NotActed, None)]);
        }

        #[test]
        fn a_format_paste_on_the_canvas_floats_the_clipboard_image() {
            let (dir, doc) = loaded_doc("edit-format-paste");
            let mut rig = Rig::new(doc);
            rig.frame(Vec::new(), &mut no_read);
            let out = rig.frame(vec![request(3, EditRequestWire::Paste)], &mut image);
            assert!(floating(&rig.doc), "떠 있는 선택으로 붙어야 한다");
            assert_eq!(out, vec![(3, EditResultWire::Acted, None)]);
            dir.close().expect("시험 폴더 정리 실패");
        }

        #[test]
        fn a_text_paste_on_the_canvas_still_pastes_the_clipboard_image() {
            let (dir, doc) = loaded_doc("edit-text-paste");
            let mut rig = Rig::new(doc);
            rig.frame(Vec::new(), &mut no_read);
            let out = rig.frame(vec![request(4, paste_text("/tmp/a.png"))], &mut image);
            assert!(floating(&rig.doc), "텍스트와 함께 든 이미지도 붙어야 한다");
            assert_eq!(out, vec![(4, EditResultWire::Acted, None)]);
            dir.close().expect("시험 폴더 정리 실패");
        }

        #[test]
        fn a_paste_without_a_clipboard_image_on_the_canvas_is_not_acted() {
            let (dir, doc) = loaded_doc("edit-no-image");
            let mut rig = Rig::new(doc);
            rig.frame(Vec::new(), &mut no_read);
            let out = rig.frame(vec![request(5, EditRequestWire::Paste)], &mut || {
                Err("no image".to_string())
            });
            assert!(!rig.doc.is_editing(), "문서가 바뀌지 않아야 한다");
            assert_eq!(out, vec![(5, EditResultWire::NotActed, None)]);
            dir.close().expect("시험 폴더 정리 실패");
        }

        #[test]
        fn a_cut_on_the_canvas_is_not_acted() {
            let (dir, doc) = loaded_doc("edit-cut");
            let mut rig = Rig::new(doc);
            rig.frame(Vec::new(), &mut no_read);
            let out = rig.frame(vec![request(6, EditRequestWire::Cut)], &mut no_read);
            assert_eq!(out, vec![(6, EditResultWire::NotActed, None)]);
            dir.close().expect("시험 폴더 정리 실패");
        }

        #[test]
        fn cut_and_copy_in_the_save_path_field_reply_with_the_text() {
            let mut rig = save_as_focused();
            rig.doc.save_path_buffer = "abc".into();
            let id = render::save_path_id();
            rig.frame(Vec::new(), &mut no_read);
            let mut state = egui::TextEdit::load_state(rig.ctx(), id).expect("입력칸 상태");
            state
                .cursor
                .set_char_range(Some(egui::text::CCursorRange::two(
                    egui::text::CCursor::new(0),
                    egui::text::CCursor::new(3),
                )));
            state.store(rig.ctx(), id);

            let out = rig.frame(vec![request(7, EditRequestWire::Copy)], &mut no_read);
            assert_eq!(out, vec![(7, EditResultWire::Acted, Some("abc".into()))]);
            assert_eq!(rig.doc.save_path_buffer, "abc");

            let out = rig.frame(vec![request(8, EditRequestWire::Cut)], &mut no_read);
            assert_eq!(out, vec![(8, EditResultWire::Acted, Some("abc".into()))]);
            assert_eq!(rig.doc.save_path_buffer, "");
        }

        #[test]
        fn new_image_size_fields_take_pasted_digits() {
            let fields = [
                (render::new_width_id(), "1024", 9),
                (render::new_height_id(), "768", 10),
            ];
            for (id, digits, edit_id) in fields {
                let mut doc = ImageDoc::new(None);
                doc.new_image_popup = true;
                doc.new_image_width = String::new();
                doc.new_image_height = String::new();
                let mut rig = Rig::new(doc);
                rig.frame(Vec::new(), &mut no_read);
                rig.ctx().memory_mut(|m| m.request_focus(id));
                rig.frame(Vec::new(), &mut no_read);
                assert!(rig.has_focus(id), "{digits}: 그 칸이 포커스를 가져야 한다");
                let out = rig.frame(vec![request(edit_id, paste_text(digits))], &mut no_read);
                let (pasted, other) = if id == render::new_width_id() {
                    (&rig.doc.new_image_width, &rig.doc.new_image_height)
                } else {
                    (&rig.doc.new_image_height, &rig.doc.new_image_width)
                };
                assert_eq!(pasted, digits);
                assert_eq!(other, "", "{digits}: 다른 칸은 그대로여야 한다");
                assert_eq!(out, vec![(edit_id, EditResultWire::Acted, None)]);
            }
        }

        /// 요청 패스에서 붙인 이미지는 같은 패스의 그리기에 나온다. 요청이 입력의 마지막이면 그 패스가
        /// 이 프레임의 화면이므로, 그리기 뒤에 붙이면 붙인 선택이 화면에 없다.
        #[test]
        fn a_pasted_image_is_drawn_in_the_frame_of_the_request() {
            let (dir, doc) = loaded_doc("edit-paste-drawn");
            let mut rig = Rig::new(doc);
            rig.frame(Vec::new(), &mut no_read);
            let out = rig.frame(vec![request(13, EditRequestWire::Paste)], &mut image);
            assert_eq!(out, vec![(13, EditResultWire::Acted, None)]);
            let doc::EditState::FloatingSelection { selection, .. } = &rig.doc.edit_state else {
                panic!("떠 있는 선택으로 붙어야 한다");
            };
            assert!(
                selection.texture.is_some(),
                "붙인 선택을 같은 패스에서 그려야 한다"
            );
            dir.close().expect("시험 폴더 정리 실패");
        }

        /// 회신을 모르는 호스트는 내용 없는 Paste 를 보낸다. 그 입력에 Paste 가 있을 때만 이미지를 붙인다.
        #[test]
        fn a_raw_paste_in_the_frame_input_pastes_the_clipboard_image() {
            let (dir, doc) = loaded_doc("raw-paste");
            let mut rig = Rig::new(doc);
            let key = RawInputEventWire::Key {
                key: "V".into(),
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            };
            let out = rig.frame(vec![key.clone()], &mut || {
                panic!("Paste 가 없으면 클립보드를 읽지 않아야 한다")
            });
            assert!(out.is_empty());
            assert!(!rig.doc.is_editing());

            let out = rig.frame(vec![key, RawInputEventWire::Paste], &mut image);
            assert!(out.is_empty(), "요청이 아니므로 회신하지 않는다");
            assert!(
                floating(&rig.doc),
                "떠 있는 선택으로 편집 모드에 들어가야 한다"
            );
            dir.close().expect("시험 폴더 정리 실패");
        }

        #[test]
        fn a_raw_paste_with_the_save_path_field_focused_reads_no_image() {
            let mut rig = save_as_focused();
            let out = rig.frame(vec![RawInputEventWire::Paste], &mut no_read);
            assert!(out.is_empty());
            assert_eq!(rig.doc.save_path_buffer, "");
            assert!(!rig.doc.is_editing());
        }

        #[test]
        fn a_click_then_paste_in_one_input_judges_focus_after_the_click() {
            let mut doc = ImageDoc::new(None);
            doc.open_save_as();
            // 비어 있지 않으면 입력칸이 스스로 포커스를 요청하지 않는다.
            doc.save_path_buffer = "a.png".into();
            let mut rig = Rig::new(doc);
            let id = render::save_path_id();
            rig.frame(Vec::new(), &mut no_read);
            rig.ctx().memory_mut(|m| m.surrender_focus(id));
            rig.frame(Vec::new(), &mut no_read);
            assert!(!rig.has_focus(id), "클릭 전에는 포커스가 없어야 한다");

            let reads = Cell::new(0);
            let mut events = click_at(rig.center_of(id));
            events.push(request(10, paste_text("x")));
            let out = rig.frame(events, &mut || {
                reads.set(reads.get() + 1);
                image()
            });
            assert_eq!(
                reads.get(),
                0,
                "클릭으로 포커스를 받은 칸에는 이미지를 읽지 않는다"
            );
            assert_eq!(rig.doc.save_path_buffer.len(), "a.png".len() + 1);
            assert!(rig.doc.save_path_buffer.contains('x'));
            assert_eq!(out, vec![(10, EditResultWire::Acted, None)]);
        }

        #[test]
        fn a_paste_right_after_the_popup_closes_goes_to_the_canvas() {
            let mut rig = save_as_focused();
            // 카드 아래 줄의 두 버튼 중 왼쪽이 Cancel 이다.
            let cancel = rig.ctx().viewport(|v| {
                let buttons: Vec<egui::Rect> = v
                    .prev_pass
                    .widgets
                    .layers()
                    .flat_map(|(_, rects)| rects.iter())
                    .filter(|w| w.sense.senses_click() && w.id != render::save_path_id())
                    .map(|w| w.rect)
                    .collect();
                let bottom = buttons.iter().map(|r| r.min.y).fold(f32::MIN, f32::max);
                buttons
                    .into_iter()
                    .filter(|r| (r.min.y - bottom).abs() < 1.0)
                    .min_by(|a, b| a.min.x.total_cmp(&b.min.x))
                    .expect("Cancel 버튼")
                    .center()
            });
            let mut events = click_at(cancel);
            events.push(request(11, EditRequestWire::Paste));
            let out = rig.frame(events, &mut image);
            assert!(!rig.doc.save_path_popup, "Cancel 로 팝업이 닫혀야 한다");
            assert!(
                floating(&rig.doc),
                "닫힌 팝업의 입력칸 대신 캔버스에 붙어야 한다"
            );
            assert_eq!(out, vec![(11, EditResultWire::Acted, None)]);
        }

        #[test]
        fn a_paste_after_clicking_off_the_field_goes_to_the_canvas() {
            let mut doc = ImageDoc::new(None);
            doc.open_save_as();
            // 빈 칸은 매 프레임 스스로 포커스를 다시 요청하므로 비어 있지 않은 칸으로 본다.
            doc.save_path_buffer = "a.png".into();
            let mut rig = Rig::new(doc);
            let id = render::save_path_id();
            rig.frame(Vec::new(), &mut no_read);
            rig.ctx().memory_mut(|m| m.request_focus(id));
            rig.frame(Vec::new(), &mut no_read);
            assert!(rig.has_focus(id));
            // 팝업 카드 밖의 빈 패널.
            let mut events = click_at(egui::pos2(4.0, 590.0));
            events.push(request(12, EditRequestWire::Paste));
            let out = rig.frame(events, &mut image);
            assert!(!rig.has_focus(id), "입력칸 밖을 누르면 포커스가 풀린다");
            assert!(rig.doc.save_path_popup);
            assert!(floating(&rig.doc));
            assert_eq!(out, vec![(12, EditResultWire::Acted, None)]);
        }

        /// 직전 프레임의 툴바에서 클릭을 받는 위젯 중 오른쪽 끝이 가장 먼 것의 rect.
        /// 캔버스처럼 큰 영역은 크기로 거른다.
        fn rightmost_toolbar_control(rig: &Rig) -> egui::Rect {
            rig.ctx().viewport(|v| {
                v.prev_pass
                    .widgets
                    .layers()
                    .flat_map(|(_, widgets)| widgets.iter())
                    .filter(|w| {
                        w.sense.senses_click() && w.rect.width() < 200.0 && w.rect.height() < 100.0
                    })
                    .map(|w| w.rect)
                    .max_by(|a, b| a.right().total_cmp(&b.right()))
                    .expect("툴바 컨트롤이 그려져야 한다")
            })
        }

        /// 오른쪽 끝 컨트롤(줌 아웃 IconButton)을 포커스 링 바깥 폭만큼 넓혀도 표면 안에 든다.
        fn assert_last_ring_inside_the_surface(rig: &Rig) {
            let theme = &rig.theme;
            let outer =
                tasty_ui_widgets::control_ring_gap(theme).value() + theme.focus_ring_width.value();
            let control = rightmost_toolbar_control(rig);
            assert_eq!(
                control.width(),
                control.height(),
                "오른쪽 끝은 정사각 줌 아웃 버튼이어야 한다: {control:?}"
            );
            let ring = control.expand(outer);
            let surface = rig.ctx().viewport_rect();
            assert!(
                surface.contains_rect(ring),
                "포커스 링 {ring:?}이 표면 {surface:?} 밖으로 나간다"
            );
        }

        #[test]
        fn the_viewer_zoom_out_ring_stays_inside_the_surface() {
            let (dir, doc) = loaded_doc("ring-viewer");
            let mut rig = Rig::new(doc);
            rig.frame(Vec::new(), &mut no_read);
            rig.frame(Vec::new(), &mut no_read);
            assert!(!rig.doc.is_editing());
            assert_last_ring_inside_the_surface(&rig);
            dir.close().expect("시험 폴더 정리 실패");
        }

        #[test]
        fn the_edit_zoom_out_ring_stays_inside_the_surface() {
            let (dir, mut doc) = loaded_doc("ring-edit");
            doc.enter_edit_mode();
            let mut rig = Rig::new(doc);
            rig.frame(Vec::new(), &mut no_read);
            rig.frame(Vec::new(), &mut no_read);
            assert!(rig.doc.is_editing());
            assert_last_ring_inside_the_surface(&rig);
            dir.close().expect("시험 폴더 정리 실패");
        }

        /// 보기 모드 캔버스는 표면과 좌우가 같다. 툴바 행 끝의 여백이 행과 중앙 패널을 표면 밖으로 늘리면
        /// 캔버스도 그 폭을 받아 표면보다 넓어지고 중심이 오른쪽으로 간다.
        #[test]
        fn the_canvas_is_as_wide_as_the_surface() {
            let (dir, doc) = loaded_doc("canvas-width");
            let mut rig = Rig::new(doc);
            rig.frame(Vec::new(), &mut no_read);
            rig.frame(Vec::new(), &mut no_read);
            assert!(!rig.doc.is_editing());
            let surface = rig.ctx().viewport_rect();
            let wide: Vec<egui::WidgetRect> = rig.ctx().viewport(|v| {
                v.prev_pass
                    .widgets
                    .layers()
                    .flat_map(|(_, widgets)| widgets.iter())
                    .filter(|w| w.rect.width() >= 200.0 && w.sense.senses_drag())
                    .copied()
                    .collect()
            });
            let [canvas] = wide.as_slice() else {
                panic!("끌기를 받는 폭 200 이상 위젯은 캔버스 하나여야 한다: {wide:?}");
            };
            assert!(
                canvas.sense.senses_click() && canvas.sense.senses_drag(),
                "캔버스는 클릭과 끌기를 받는다: {canvas:?}"
            );
            assert!(
                canvas.rect.top() > surface.top() && canvas.rect.bottom() == surface.bottom(),
                "캔버스는 툴바 아래에서 표면 바닥까지 찬다: {canvas:?}"
            );
            assert_eq!(
                (canvas.rect.left(), canvas.rect.right()),
                (surface.left(), surface.right()),
                "캔버스 {:?}의 좌우가 표면 {surface:?}과 같아야 한다",
                canvas.rect
            );
            dir.close().expect("시험 폴더 정리 실패");
        }

        /// 표면 포커스를 가진 프레임 하나를 SDK 프레임 경로로 그리고 보낸 mesh 를 돌려준다. 출력이 직전과
        /// 같으면 `None` 이다. 호스트는 pane 표면에 키 누름만 보내므로 이 프레임으로는 뗌을 보내지 않는다.
        fn focused_frame(rig: &mut Rig, events: Vec<RawInputEventWire>) -> Option<Vec<u8>> {
            let params = SurfaceSetContextParams {
                surface_id: 1,
                width_px: rig.width_px,
                height_px: rig.height_px,
                pixels_per_point: rig.ppp,
                raw_input: RawInputWire {
                    events,
                    focused: true,
                    ..Default::default()
                },
                theme: None,
                need_full_textures: false,
            };
            let Rig {
                mesh,
                theme,
                tr,
                doc,
                ..
            } = rig;
            mesh.run_frame(&params, |ctx| paint_pass(ctx, theme, tr, doc, no_read))
        }

        fn key_press(key: &str) -> Vec<RawInputEventWire> {
            vec![RawInputEventWire::Key {
                key: key.into(),
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            }]
        }

        /// 직전 프레임의 Fit 응답이 포커스를 가지는지(표면 포커스와 위젯 포커스 모두).
        fn fit_has_focus(rig: &Rig, fit: egui::Id) -> bool {
            rig.ctx().read_response(fit).is_some_and(|r| r.has_focus())
        }

        /// 화면에 보이는 Fit 의 눌림 덮개(button-overlay-active 색 정점이 Fit rect 안에 있는지).
        /// 보내지 않은 프레임(`None`)은 직전 화면이 남으므로 직전 판정과 직전 rect 를 이어 쓴다.
        struct FitLook {
            overlay: egui::Color32,
            rect: egui::Rect,
            shown: bool,
        }

        impl FitLook {
            fn new(theme: &Theme) -> Self {
                Self {
                    overlay: theme.button_overlay_active().to_egui_premultiplied(),
                    rect: egui::Rect::NOTHING,
                    shown: false,
                }
            }

            /// `events` 로 표면 포커스 프레임 하나를 그리고 그 뒤 화면의 덮개를 돌려준다. 보낸 프레임의
            /// Fit rect 는 그 프레임에서 다시 읽는다(비율 문구 폭이 바뀌면 Fit 이 밀린다).
            fn frame(
                &mut self,
                rig: &mut Rig,
                fit: egui::Id,
                events: Vec<RawInputEventWire>,
            ) -> bool {
                if let Some(bytes) = focused_frame(rig, events) {
                    self.rect = rig
                        .ctx()
                        .read_response(fit)
                        .expect("Fit 을 그린 프레임이어야 한다")
                        .rect;
                    let mut decoded = tasty_plugin_protocol::mesh_wire::decode_paint(&bytes)
                        .expect("보낸 mesh 를 풀 수 있어야 한다");
                    self.shown = decoded.primitives.iter().any(|p| match &p.primitive {
                        egui::epaint::Primitive::Mesh(m) => m
                            .vertices
                            .iter()
                            .any(|v| v.color == self.overlay && self.rect.contains(v.pos)),
                        egui::epaint::Primitive::Callback(_) => false,
                    });
                    decoded.textures_delta.clear();
                }
                self.shown
            }
        }

        /// 포커스를 가진 Fit 을 `key` 누름만으로 누른다. 눌림 덮개는 누른 프레임에만 있고 사건 없는 다음
        /// 프레임에 풀린다. 위젯 포커스는 그대로이고, 누름은 Fit 결과(맞춤 배율)를 낸다.
        fn assert_fit_press_look_ends_without_a_release(key: &str) {
            let (dir, doc) = loaded_doc(&format!("fit-press-{key}"));
            let mut rig = Rig::new(doc);
            focused_frame(&mut rig, Vec::new());
            focused_frame(&mut rig, Vec::new());
            // 100% 와 자릿수가 같은 비율이라 Fit 뒤 문구 폭이 같다. 포인터는 보내지 않는다.
            rig.doc.zoom = 2.0;
            let fit = render::probe::read(rig.ctx()).zoom_id("fit");
            rig.ctx().memory_mut(|m| m.request_focus(fit));
            let mut look = FitLook::new(&rig.theme);

            let before = look.frame(&mut rig, fit, Vec::new());
            assert!(
                fit_has_focus(&rig, fit),
                "{key}: 누르기 전 Fit 이 포커스를 가진다"
            );
            assert!(!before, "{key}: 누르기 전에는 눌림 덮개가 없다");
            assert_eq!(render::probe::read(rig.ctx()).zoom_pct, "200%", "{key}");

            let pressed = look.frame(&mut rig, fit, key_press(key));
            assert!(
                fit_has_focus(&rig, fit),
                "{key}: 누른 프레임에 Fit 이 포커스를 가진다"
            );
            assert!(pressed, "{key}: 누른 프레임에 눌림 덮개가 있다");
            assert_eq!(
                (rig.doc.zoom, rig.doc.pan_offset),
                (1.0, egui::Vec2::ZERO),
                "{key}: 누른 프레임에 Fit 이 맞춤 배율로 돌린다"
            );

            let first = look.frame(&mut rig, fit, Vec::new());
            assert!(
                fit_has_focus(&rig, fit),
                "{key}: 첫 빈 프레임에도 Fit 이 포커스를 가진다"
            );
            assert!(!first, "{key}: 뗌 없이도 첫 빈 프레임에 눌림 덮개가 풀린다");
            assert_eq!(
                render::probe::read(rig.ctx()).zoom_pct,
                "100%",
                "{key}: 다음 프레임은 맞춤 비율 문구를 그린다"
            );

            let second = look.frame(&mut rig, fit, Vec::new());
            assert!(!second, "{key}: 둘째 빈 프레임에도 눌림 덮개가 없다");
            assert_eq!(
                (rig.doc.zoom, rig.doc.pan_offset),
                (1.0, egui::Vec2::ZERO),
                "{key}: 빈 프레임은 Fit 결과 외에 바꾸지 않는다"
            );

            // 뗌이 없어 egui 가 반복으로 표시하는 누름도 그 프레임의 누름이다.
            let again = look.frame(&mut rig, fit, key_press(key));
            assert!(again, "{key}: 다시 누른 프레임에 눌림 덮개가 다시 있다");
            dir.close().expect("시험 폴더 정리 실패");
        }

        #[test]
        fn a_fit_space_press_look_ends_on_the_next_frame_without_a_release() {
            assert_fit_press_look_ends_without_a_release("Space");
        }

        #[test]
        fn a_fit_enter_press_look_ends_on_the_next_frame_without_a_release() {
            assert_fit_press_look_ends_without_a_release("Enter");
        }

        /// 툴바 배치 시험. 렌더가 `render::probe`에 남긴 역할별 Id 로 직전 프레임 위젯 rect 를 읽는다.
        /// 경계 폭은 이 환경의 글꼴로 넓은 폭 프레임에서 잰 rect 로 구한다.
        mod toolbar {
            use super::*;
            use egui::emath::GuiRounding as _;
            use render::probe::Toolbar;

            /// 지원 UI 배율. 정본은 tasty `crates/tasty-settings/src/appearance.rs`의 `ui_scale_factor_for`다
            /// (공개 상수가 없다).
            const SCALES: [f32; 3] = [0.85, 1.0, 1.2];
            const LANGS: [&str; 2] = ["en", "ko"];

            #[derive(Clone, Copy, Debug, PartialEq)]
            enum Mode {
                View,
                Edit,
            }

            #[derive(Clone, Copy, Debug, PartialEq)]
            enum Name {
                Short,
                Long,
            }

            /// 시험 하나가 쓰는 문서와 표면. 폴더는 시험 끝에 `close`로 지운다.
            struct Case {
                rig: Rig,
                dir: ScratchDir,
                mode: Mode,
                name: Name,
                scale: f32,
                lang: &'static str,
            }

            impl Case {
                /// 시험 폴더를 지우고 그 결과를 돌려준다.
                fn close(self) -> std::io::Result<()> {
                    self.dir.close()
                }
            }

            impl std::fmt::Display for Case {
                fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    write!(
                        f,
                        "{:?} {:?} 배율 {} {} 폭 {}px ppp {}",
                        self.mode,
                        self.name,
                        self.scale,
                        self.lang,
                        self.rig.width_px,
                        self.rig.ppp
                    )
                }
            }

            /// 긴 이름(W 100자) PNG 두 장 폴더의 첫 장을 연 문서.
            fn long_name_doc(what: &str) -> (ScratchDir, ImageDoc) {
                let dir = ScratchDir::new(what);
                let stem = "W".repeat(100);
                let first = dir.join(format!("{stem}-a.png"));
                let second = dir.join(format!("{stem}-b.png"));
                for (path, rgb) in [(&first, [255, 0, 0]), (&second, [0, 0, 255])] {
                    image::RgbImage::from_pixel(4, 4, image::Rgb(rgb))
                        .save(path)
                        .expect("probe png 저장 실패");
                }
                let mut doc = ImageDoc::new(Some(first.to_string_lossy().into_owned()));
                doc.ensure_loaded();
                (dir, doc)
            }

            fn case(
                what: &str,
                mode: Mode,
                name: Name,
                scale: f32,
                lang: &'static str,
                ppp: f32,
            ) -> Case {
                let (dir, mut doc) = match name {
                    Name::Short => loaded_doc(what),
                    Name::Long => long_name_doc(what),
                };
                if mode == Mode::Edit {
                    doc.enter_edit_mode();
                }
                let mut rig = Rig::with_setup(doc, scale, lang);
                rig.ppp = ppp;
                Case {
                    rig,
                    dir,
                    mode,
                    name,
                    scale,
                    lang,
                }
            }

            /// 그 표면 폭으로 두 프레임을 그린다.
            fn settle(rig: &mut Rig, width_px: u32) {
                rig.width_px = width_px;
                rig.height_px = (600.0 * rig.ppp) as u32;
                rig.frame(Vec::new(), &mut no_read);
                rig.frame(Vec::new(), &mut no_read);
            }

            /// 한 프레임의 툴바 위젯. 역할 순서는 왼쪽 컨트롤, 캡션, 줌 묶음이다.
            struct Shot {
                probe: Toolbar,
                surface: egui::Rect,
                items: Vec<(&'static str, egui::WidgetRect)>,
                canvas: egui::WidgetRect,
            }

            impl Shot {
                fn rect(&self, role: &str) -> egui::Rect {
                    self.items
                        .iter()
                        .find(|(r, _)| *r == role)
                        .map(|(_, w)| w.rect)
                        .unwrap_or_else(|| panic!("{role} 이 그려지지 않았다"))
                }

                fn left_end(&self) -> f32 {
                    let n = self.probe.left.len();
                    self.items[..n]
                        .iter()
                        .map(|(_, w)| w.rect.right())
                        .fold(f32::MIN, f32::max)
                }

                /// 그려진 줌 묶음 폭. Fit 왼쪽부터 `−` 오른쪽 + 오른쪽 여백까지다.
                fn zoom_w(&self, theme: &Theme) -> f32 {
                    self.rect("zoom_out").right() + theme.spacing_sm.value()
                        - self.rect("fit").left()
                }

                fn zoom_rects(&self) -> [egui::Rect; 4] {
                    ["zoom_out", "zoom_pct", "zoom_in", "fit"].map(|r| self.rect(r))
                }

                fn roles(&self) -> Vec<&'static str> {
                    self.items.iter().map(|(r, _)| *r).collect()
                }
            }

            fn widget(ctx: &egui::Context, id: egui::Id) -> egui::WidgetRect {
                ctx.viewport(|v| v.prev_pass.widgets.get(id).copied())
                    .unwrap_or_else(|| panic!("직전 프레임에 그린 위젯이어야 한다: {id:?}"))
            }

            fn shot(ctx: &egui::Context) -> Shot {
                let probe = render::probe::read(ctx);
                let mut items: Vec<(&'static str, egui::WidgetRect)> = probe
                    .left
                    .iter()
                    .map(|(r, id)| (*r, widget(ctx, *id)))
                    .collect();
                if let Some(id) = probe.caption {
                    items.push(("caption", widget(ctx, id)));
                }
                items.extend(probe.zoom.iter().map(|(r, id)| (*r, widget(ctx, *id))));
                let canvas = widget(ctx, probe.canvas.expect("캔버스가 그려져야 한다"));
                Shot {
                    probe,
                    surface: ctx.viewport_rect(),
                    items,
                    canvas,
                }
            }

            /// 포커스 링이 컨트롤 rect 밖으로 나가는 폭.
            fn ring_outer(theme: &Theme) -> f32 {
                tasty_ui_widgets::control_ring_gap(theme).value() + theme.focus_ring_width.value()
            }

            /// 넓은 폭에서 잰 한 줄 경계 `W1 = left_end + gap + zoom_w`.
            fn one_line_width(theme: &Theme, wide: &Shot) -> f32 {
                wide.left_end() + theme.spacing_xs.value() + wide.zoom_w(theme)
            }

            /// 이 ppp 로 Rig 에 넘겼을 때 egui 화면 폭이 `w1` 이상인 가장 작은 물리 픽셀 값.
            fn smallest_one_line_px(rig: &mut Rig, w1: f32) -> u32 {
                let mut px = ((w1 * rig.ppp).floor() as u32).saturating_sub(2);
                loop {
                    settle(rig, px);
                    if rig.ctx().viewport_rect().width() >= w1 {
                        return px;
                    }
                    px += 1;
                }
            }

            /// 캡션 글꼴의 말줄임표 폭.
            fn ellipsis_width(ctx: &egui::Context, theme: &Theme) -> f32 {
                ctx.fonts_mut(|f| {
                    f.layout_no_wrap(
                        "…".to_owned(),
                        egui::FontId::proportional(theme.font_size_caption.value()),
                        egui::Color32::PLACEHOLDER,
                    )
                })
                .size()
                .x
            }

            /// 한 줄 화면 폭 `w`의 캡션 칸 폭. 칸은 `left_end + gap + pad`에서 `zoom_left − gap`까지이고
            /// `zoom_left = w − zoom_w`(1/32 반올림)다. `probe`는 같은 문서의 넓은 폭 기록이다.
            fn expected_cell_width(theme: &Theme, probe: &Toolbar, w: f32) -> f32 {
                let gap = theme.spacing_xs.value();
                let left = probe.left_end + gap + theme.spacing_sm.value();
                let right = ((w - probe.zoom_w).round_ui() - gap).clamp(left, w);
                right - left
            }

            /// 캡션 칸 폭이 `cell`이 되는 한 줄 화면 폭.
            fn caption_cell_screen(theme: &Theme, w1: f32, cell: f32) -> f32 {
                w1 + theme.spacing_xs.value() + theme.spacing_sm.value() + cell
            }

            /// 경계 폭들. 넓은 폭, `P`·`P−1`, 캡션 칸이 말줄임표 폭 절반인 폭, 512, 왼쪽 고정 합보다 좁은 220,
            /// 링 하한 폭.
            fn widths(c: &mut Case) -> Vec<u32> {
                settle(&mut c.rig, 800);
                let wide = shot(c.rig.ctx());
                let w1 = one_line_width(&c.rig.theme, &wide);
                let p = smallest_one_line_px(&mut c.rig, w1);
                let theme = &c.rig.theme;
                let ring_min = theme.spacing_sm.value()
                    + tasty_ui_widgets::ControlSize::Sm.height(theme)
                    + ring_outer(theme);
                let ring_px = ring_min.ceil() as u32 + 1;
                assert!(
                    (ring_px as f32) < wide.zoom_w(theme),
                    "{c}: 링 하한 폭은 줌 묶음보다 좁아야 한다"
                );
                let e = ellipsis_width(c.rig.ctx(), theme);
                let half = caption_cell_screen(theme, w1, e / 2.0).round() as u32;
                let cell = expected_cell_width(theme, &wide.probe, half as f32);
                assert!(
                    0.0 < cell && cell < e,
                    "{c}: 폭 {half}의 캡션 칸 {cell} 은 0 과 말줄임표 폭 {e} 사이다"
                );
                vec![800, p, p - 1, half, 512, 220, ring_px]
            }

            /// 모든 조합에서 각 폭의 프레임을 `check`에 넘긴다.
            fn sweep(what: &str, check: impl Fn(&Case, &Shot)) {
                for mode in [Mode::View, Mode::Edit] {
                    for name in [Name::Short, Name::Long] {
                        for scale in SCALES {
                            for lang in LANGS {
                                let mut c = case(what, mode, name, scale, lang, 1.0);
                                for w in widths(&mut c) {
                                    settle(&mut c.rig, w);
                                    let s = shot(c.rig.ctx());
                                    check(&c, &s);
                                }
                                c.close().expect("시험 폴더 정리 실패");
                            }
                        }
                    }
                }
            }

            /// T1: 역할로 고른 툴바 위젯의 원본 rect 가 쌍마다 넓이 있는 교집합이 없다.
            #[test]
            fn toolbar_widgets_never_overlap() {
                sweep("tb-overlap", |c, s| {
                    for (i, (ra, a)) in s.items.iter().enumerate() {
                        for (rb, b) in &s.items[i + 1..] {
                            let x = a.rect.intersect(b.rect);
                            assert!(
                                !(x.width() > 0.0 && x.height() > 0.0),
                                "{c}: {ra} {:?} 와 {rb} {:?} 가 겹친다",
                                a.rect,
                                b.rect
                            );
                        }
                    }
                });
            }

            /// T2: `−`의 포커스 링은 링 하한 이상인 폭에서 표면 안에 든다. 줌 묶음과 링 바깥 폭이 다 들어가는
            /// 폭이면 줌 네 요소와 Fit 링도 표면 안이다.
            #[test]
            fn zoom_out_ring_and_zoom_group_stay_inside_the_surface() {
                sweep("tb-ring", |c, s| {
                    let theme = &c.rig.theme;
                    let outer = ring_outer(theme);
                    let ring = s.rect("zoom_out").expand(outer);
                    assert!(
                        s.surface.contains_rect(ring),
                        "{c}: 링 {ring:?} 이 표면 {:?} 밖이다",
                        s.surface
                    );
                    if s.surface.width() >= s.probe.zoom_w + outer {
                        for r in s.zoom_rects() {
                            assert!(s.surface.contains_rect(r), "{c}: 줌 {r:?} 이 표면 밖이다");
                        }
                        let fit_ring = s.rect("fit").expand(outer);
                        assert!(
                            s.surface.contains_rect(fit_ring),
                            "{c}: Fit 링 {fit_ring:?} 이 표면 밖이다"
                        );
                    }
                });
            }

            /// T3: 캔버스 좌우가 표면 좌우와 같고 바닥이 표면 바닥이다. 왼쪽 컨트롤이 표면보다 넓어도 같다.
            #[test]
            fn the_canvas_spans_the_surface_at_every_width() {
                sweep("tb-canvas", |c, s| {
                    let canvas = s.canvas;
                    assert!(
                        canvas.sense.senses_click() && canvas.sense.senses_drag(),
                        "{c}: 캔버스는 클릭과 끌기를 받는다"
                    );
                    assert_eq!(
                        (
                            canvas.rect.left(),
                            canvas.rect.right(),
                            canvas.rect.bottom()
                        ),
                        (s.surface.left(), s.surface.right(), s.surface.bottom()),
                        "{c}: 캔버스 {:?} 가 표면 {:?} 을 덮어야 한다",
                        canvas.rect,
                        s.surface
                    );
                });
            }

            /// 첫 줄 높이 기대값. Sm 높이, 편집이면 슬라이더·색 버튼 높이(egui `interact_size.y`), 보기면 캡션
            /// 줄 높이 중 큰 값이다.
            fn expected_h1(ctx: &egui::Context, theme: &Theme, editing: bool) -> f32 {
                let sm = tasty_ui_widgets::ControlSize::Sm.height(theme);
                if editing {
                    sm.max(ctx.global_style().spacing.interact_size.y)
                } else {
                    let font = egui::FontId::proportional(theme.font_size_caption.value());
                    sm.max(ctx.fonts_mut(|f| f.row_height(&font)))
                }
            }

            /// 한 줄·두 줄 배치를 여백·줄 높이·줄 간격으로 구한 기대값과 맞춘다. 첫 줄은 `[pad, pad + h1]`,
            /// 둘째 줄은 그 아래 `item_spacing.y` 뒤 Sm 높이, 캔버스 top 은 툴바 아래 `item_spacing.y`와 `pad`
            /// 뒤다. 줌 묶음은 줄 가운데에 서고 오른쪽 끝이 표면 오른쪽 끝에서 `pad` 안쪽이다.
            fn assert_rows(
                what: &dyn std::fmt::Display,
                ctx: &egui::Context,
                theme: &Theme,
                s: &Shot,
                editing: bool,
                one_line: bool,
            ) {
                let row_gap = ctx.global_style().spacing.item_spacing.y;
                let sm = tasty_ui_widgets::ControlSize::Sm.height(theme);
                let pad = theme.spacing_sm.value();
                let h1 = expected_h1(ctx, theme, editing);
                assert_eq!(s.probe.one_line, one_line, "{what}: 한 줄 여부");
                assert_eq!(s.probe.h1, h1, "{what}: 첫 줄 높이");
                let (row_top, row_h) = if one_line {
                    (pad, h1)
                } else {
                    (pad + h1 + row_gap, sm)
                };
                let zoom_top = row_top + (row_h - sm) / 2.0;
                for r in s.zoom_rects() {
                    assert_eq!(
                        (r.top(), r.bottom()),
                        (zoom_top, zoom_top + sm),
                        "{what}: 줌 {r:?} 의 줄"
                    );
                }
                assert_eq!(
                    s.rect("zoom_out").right(),
                    s.surface.right() - pad,
                    "{what}: `−` 오른쪽 끝"
                );
                let toolbar = if one_line { h1 } else { h1 + row_gap + sm };
                let top = pad + toolbar + row_gap + pad;
                assert_eq!(s.canvas.rect.top(), top, "{what}: 캔버스 top");
                assert_eq!(s.probe.sep_y, top, "{what}: 구분선 y");
            }

            fn boundary_case(c: &mut Case) {
                let wide_px = (800.0 * c.rig.ppp) as u32;
                let editing = c.mode == Mode::Edit;
                settle(&mut c.rig, wide_px);
                let wide = shot(c.rig.ctx());
                let theme = c.rig.theme.clone();
                let w1 = one_line_width(&theme, &wide);
                assert_eq!(w1, wide.probe.one_line_width, "{c}: 잰 W1 = 기록한 W1");
                assert_rows(c, c.rig.ctx(), &theme, &wide, editing, true);
                let p = smallest_one_line_px(&mut c.rig, w1);
                settle(&mut c.rig, p);
                assert_rows(c, c.rig.ctx(), &theme, &shot(c.rig.ctx()), editing, true);
                settle(&mut c.rig, p - 1);
                assert_rows(c, c.rig.ctx(), &theme, &shot(c.rig.ctx()), editing, false);
                // 512 는 그 환경의 경계로 기대값을 정한다(영어 편집 1.0 은 두 줄, 한국어는 한 줄이 되는 폭).
                if c.rig.ppp == 1.0 {
                    settle(&mut c.rig, 512);
                    let s = shot(c.rig.ctx());
                    assert_rows(c, c.rig.ctx(), &theme, &s, editing, 512.0 >= w1);
                }
            }

            /// T4: 한 줄 경계. `P`에서 한 줄, `P−1`에서 두 줄이고 구분선은 캔버스 top 에 있다.
            #[test]
            fn the_zoom_group_wraps_exactly_below_the_one_line_width() {
                for mode in [Mode::View, Mode::Edit] {
                    for scale in SCALES {
                        for lang in LANGS {
                            let mut c = case("tb-w1", mode, Name::Short, scale, lang, 1.0);
                            boundary_case(&mut c);
                            c.close().expect("시험 폴더 정리 실패");
                        }
                    }
                    // 배율 1.2 의 긴 Fit 문구.
                    for lang in ["ja", "zh-Hans"] {
                        let mut c = case("tb-w1", mode, Name::Short, 1.2, lang, 1.0);
                        boundary_case(&mut c);
                        c.close().expect("시험 폴더 정리 실패");
                    }
                    // 물리 픽셀을 ppp 로 나눈 화면 폭은 1/32 로 반올림된다.
                    let mut c = case("tb-w1", mode, Name::Short, 1.0, "en", 1.25);
                    boundary_case(&mut c);
                    c.close().expect("시험 폴더 정리 실패");
                }
            }

            /// 논리 좌표로 그리는 표면. 화면 rect·시간·이벤트를 직접 준다.
            struct Bench {
                ctx: egui::Context,
                theme: Theme,
                tr: Translator,
                doc: ImageDoc,
                dir: ScratchDir,
                time: f64,
            }

            impl Bench {
                fn new(dir: ScratchDir, doc: ImageDoc, scale: f32, lang: &str) -> Self {
                    let ctx = tasty_egui_theme::new_context();
                    install_fonts(&ctx);
                    Self {
                        ctx,
                        theme: Theme::with_colors_and_zoom(
                            tasty_themes::mocha_fallback_colors(),
                            false,
                            scale,
                        ),
                        tr: Translator::load(&lang_dir(), lang),
                        doc,
                        dir,
                        time: 0.0,
                    }
                }

                fn run(&mut self, width: f32, events: Vec<egui::Event>) -> egui::FullOutput {
                    let raw = egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(width, 600.0),
                        )),
                        time: Some(self.time),
                        events,
                        ..Default::default()
                    };
                    let Self {
                        ctx,
                        theme,
                        tr,
                        doc,
                        ..
                    } = self;
                    {
                        let mut output = ctx.run_pass(raw, |ctx| render::draw(ctx, theme, tr, doc));
                        output.textures_delta.clear();
                        output
                    }
                }

                fn settle(&mut self, width: f32) -> egui::FullOutput {
                    self.run(width, Vec::new());
                    self.run(width, Vec::new())
                }

                /// 시험 폴더를 지우고 그 결과를 돌려준다.
                fn close(self) -> std::io::Result<()> {
                    self.dir.close()
                }
            }

            /// 배율과 언어 조합. 지원 배율 × en/ko 와 배율 1.2 의 긴 Fit 문구(ja·zh-Hans)다.
            fn scale_langs() -> Vec<(f32, &'static str)> {
                let mut v: Vec<(f32, &'static str)> = SCALES
                    .iter()
                    .flat_map(|&s| LANGS.iter().map(move |&l| (s, l)))
                    .collect();
                v.extend([(1.2, "ja"), (1.2, "zh-Hans")]);
                v
            }

            /// T4 논리 좌표: 화면 폭 `W1`에서 한 줄, `W1 − 1/32`에서 두 줄. 넓은 폭과 두 경계 폭의 줌 줄·캔버스
            /// top·구분선 y 를 여백·줄 높이·줄 간격으로 구한 값과 맞춘다.
            #[test]
            fn the_one_line_width_is_exact_in_logical_points() {
                for mode in [Mode::View, Mode::Edit] {
                    let editing = mode == Mode::Edit;
                    for (scale, lang) in scale_langs() {
                        let (dir, mut doc) = loaded_doc("tb-logical");
                        if editing {
                            doc.enter_edit_mode();
                        }
                        let mut b = Bench::new(dir, doc, scale, lang);
                        b.settle(800.0);
                        let wide = shot(&b.ctx);
                        let what = format!("{mode:?} 배율 {scale} {lang}");
                        assert_rows(
                            &format!("{what} 폭 800"),
                            &b.ctx,
                            &b.theme,
                            &wide,
                            editing,
                            true,
                        );
                        let w1 = one_line_width(&b.theme, &wide);
                        for (w, one) in [(w1, true), (w1 - 1.0 / 32.0, false)] {
                            b.settle(w);
                            let s = shot(&b.ctx);
                            assert_eq!(s.surface.width(), w, "{what}: 화면 폭");
                            assert_rows(
                                &format!("{what} 폭 {w}"),
                                &b.ctx,
                                &b.theme,
                                &s,
                                editing,
                                one,
                            );
                        }
                        b.close().expect("시험 폴더 정리 실패");
                    }
                }
            }

            /// 마우스 왼쪽 단추 클릭 한 번.
            fn click(pos: egui::Pos2) -> Vec<egui::Event> {
                let button = |pressed| egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Default::default(),
                };
                vec![egui::Event::PointerMoved(pos), button(true), button(false)]
            }

            /// 그 프레임에 그린 비율 글자. `pct`는 역할로 읽은 비율 칸 rect 다.
            fn drawn_pct(out: &egui::FullOutput, pct: egui::Rect) -> Vec<String> {
                texts(out)
                    .iter()
                    .filter(|(_, pos, g)| {
                        pct.contains(egui::Rect::from_min_size(*pos, g.size()).center())
                    })
                    .map(|(_, _, g)| g.text().to_owned())
                    .collect()
            }

            /// 비율 문구 `text`로 구한 비율 칸 폭. 글자 폭과 최소 폭 중 큰 값을 1/32 로 반올림한다.
            fn pct_width(b: &Bench, text: &str) -> f32 {
                let galley = b.ctx.fonts_mut(|f| {
                    f.layout_no_wrap(
                        text.to_owned(),
                        egui::FontId::monospace(b.theme.image_zoom_font_size().value()),
                        egui::Color32::PLACEHOLDER,
                    )
                });
                galley
                    .size()
                    .x
                    .max(b.theme.image_zoom_min_width().value())
                    .round_ui()
            }

            /// T5: 기록한 줌 묶음 폭이 그려진 폭과 같다. `−`를 누른 프레임은 클릭 전 문구를 그리고, 비율 칸 폭은
            /// 그 글자로 구한 폭이다. 다음 첫 프레임은 `−` 한 번(÷1.25) 뒤의 문구를 그린다. 클릭 전·뒤 문구는
            /// 입력마다 고정값이고, 렌더 기록의 문구는 그 고정값과 같은지만 본다.
            #[test]
            fn the_measured_zoom_width_is_the_drawn_width() {
                for mode in [Mode::View, Mode::Edit] {
                    for scale in SCALES {
                        for lang in LANGS {
                            for (zoom, before, after) in
                                [(1.0, "100%", "80%"), (20.0, "2000%", "1600%")]
                            {
                                let (dir, mut doc) = loaded_doc("tb-zoomw");
                                if mode == Mode::Edit {
                                    doc.enter_edit_mode();
                                }
                                doc.zoom = zoom;
                                let mut b = Bench::new(dir, doc, scale, lang);
                                let what = format!("{mode:?} 배율 {scale} {lang} 비율 {zoom}");
                                let out = b.settle(800.0);
                                let s = shot(&b.ctx);
                                assert_eq!(s.probe.zoom_w, s.zoom_w(&b.theme), "{what}");
                                assert_eq!(
                                    drawn_pct(&out, s.rect("zoom_pct")),
                                    vec![before.to_owned()],
                                    "{what}: 클릭 전 문구를 그린다"
                                );
                                assert_eq!(
                                    s.rect("zoom_pct").width(),
                                    pct_width(&b, before),
                                    "{what}: 클릭 전 비율 칸 폭"
                                );
                                assert_eq!(s.probe.zoom_pct, before, "{what}: 클릭 전 기록 문구");

                                let out = b.run(800.0, click(s.rect("zoom_out").center()));
                                let clicked = shot(&b.ctx);
                                assert!(b.doc.zoom < zoom, "{what}: `−` 가 눌려야 한다");
                                assert_eq!(
                                    clicked.probe.zoom_pct, before,
                                    "{what}: 프레임 시작 문구"
                                );
                                let pct = clicked.rect("zoom_pct");
                                assert_eq!(
                                    drawn_pct(&out, pct),
                                    vec![before.to_owned()],
                                    "{what}: 누른 프레임은 클릭 전 문구를 그린다"
                                );
                                assert_eq!(
                                    pct.width(),
                                    pct_width(&b, before),
                                    "{what}: 누른 프레임의 비율 칸 폭"
                                );
                                assert_eq!(
                                    clicked.probe.zoom_w,
                                    clicked.zoom_w(&b.theme),
                                    "{what}: 누른 프레임"
                                );

                                let out = b.run(800.0, Vec::new());
                                let next = shot(&b.ctx);
                                let next_pct = next.rect("zoom_pct");
                                assert_eq!(
                                    drawn_pct(&out, next_pct),
                                    vec![after.to_owned()],
                                    "{what}: 다음 첫 프레임은 새 문구를 그린다"
                                );
                                assert_eq!(
                                    next_pct.width(),
                                    pct_width(&b, after),
                                    "{what}: 다음 프레임의 비율 칸 폭"
                                );
                                assert_eq!(
                                    next.probe.zoom_pct, after,
                                    "{what}: 다음 프레임 기록 문구"
                                );
                                assert_eq!(
                                    next.probe.zoom_w,
                                    next.zoom_w(&b.theme),
                                    "{what}: 다음 프레임"
                                );
                                b.close().expect("시험 폴더 정리 실패");
                            }
                        }
                    }
                }
            }

            fn tab() -> Vec<RawInputEventWire> {
                [true, false]
                    .map(|pressed| RawInputEventWire::Key {
                        key: "Tab".into(),
                        pressed,
                        repeat: false,
                        modifiers: Default::default(),
                    })
                    .to_vec()
            }

            fn focused(rig: &Rig) -> Option<egui::Id> {
                rig.ctx().memory(|m| m.focused())
            }

            /// T6(a): 포커스 없는 상태에서 Tab 으로 도는 순서가 왼쪽 컨트롤, `−`, `+`, Fit, 캔버스다. 편집은 획 둘을
            /// 그리고 하나를 되돌려 Undo·Redo 가 모두 켜진 상태다.
            #[test]
            fn tab_visits_the_left_controls_then_the_zoom_group_then_the_canvas() {
                const VIEW: [&str; 10] = [
                    "prev",
                    "list",
                    "next",
                    "refresh",
                    "edit",
                    "new_image",
                    "zoom_out",
                    "zoom_in",
                    "fit",
                    "canvas",
                ];
                const EDIT: [&str; 10] = [
                    "save",
                    "cancel",
                    "undo",
                    "redo",
                    "brush_size",
                    "color",
                    "zoom_out",
                    "zoom_in",
                    "fit",
                    "canvas",
                ];
                for (mode, width) in [
                    (Mode::View, 800),
                    (Mode::View, 250),
                    (Mode::Edit, 800),
                    (Mode::Edit, 512),
                ] {
                    let mut c = case("tb-tab", mode, Name::Short, 1.0, "en", 1.0);
                    let want: &[&str] = if mode == Mode::Edit {
                        let doc = &mut c.rig.doc;
                        for x in [0.0, 2.0] {
                            doc.start_stroke();
                            doc.draw_line(egui::pos2(x, 0.0), egui::pos2(x, 3.0));
                            doc.finish_stroke();
                        }
                        doc.undo();
                        assert!(
                            doc.can_undo() && doc.can_redo(),
                            "{c}: Undo·Redo 가 켜져 있다"
                        );
                        &EDIT
                    } else {
                        &VIEW
                    };
                    settle(&mut c.rig, width);
                    let s = shot(c.rig.ctx());
                    assert!(
                        s.surface.right() >= s.left_end(),
                        "{c}: 첫 줄 컨트롤이 모두 보이는 폭이어야 한다"
                    );
                    assert_eq!(focused(&c.rig), None, "{c}: 처음에는 포커스가 없다");
                    let canvas = s.probe.canvas.expect("캔버스");
                    let role = |id: egui::Id| {
                        s.probe
                            .left
                            .iter()
                            .chain(s.probe.zoom.iter())
                            .find(|(_, x)| *x == id)
                            .map(|(r, _)| *r)
                            .or((id == canvas).then_some("canvas"))
                            .unwrap_or("?")
                    };
                    let mut stops = Vec::new();
                    for _ in 0..30 {
                        c.rig.frame(tab(), &mut no_read);
                        c.rig.frame(Vec::new(), &mut no_read);
                        let Some(id) = focused(&c.rig) else {
                            continue;
                        };
                        stops.push(role(id));
                        if id == canvas {
                            break;
                        }
                    }
                    assert_eq!(stops, want, "{c}: Tab 순서 (그린 역할 {:?})", s.roles());
                    c.close().expect("시험 폴더 정리 실패");
                }
            }

            /// T6(b): `−`의 포커스는 폭이 캡션 생략 경계를 넘나들어도 유지된다.
            #[test]
            fn zoom_repeats_enter_and_waits_for_its_own_space_release() {
                let (dir, mut doc) = loaded_doc("tb-step");
                doc.zoom = 1.0;
                let mut b = Bench::new(dir, doc, 1.0, "en");
                b.settle(800.0);
                let id = shot(&b.ctx).probe.zoom_id("zoom_out");
                b.ctx.memory_mut(|m| m.request_focus(id));
                let mut press = |key, pressed, repeat| {
                    let before = b.doc.zoom;
                    b.run(
                        800.0,
                        vec![egui::Event::Key {
                            key,
                            physical_key: None,
                            pressed,
                            repeat,
                            modifiers: Default::default(),
                        }],
                    );
                    b.doc.zoom < before
                };
                use egui::Key::{Enter, Space};
                assert!(!press(Space, false, false));
                assert!(press(Enter, true, false));
                assert!(press(Enter, true, true));
                assert!(!press(Enter, false, false));
                assert!(!press(Space, true, false));
                assert!(!press(Space, true, true));
                assert!(press(Space, false, false));
                b.close().unwrap();
            }

            #[test]
            fn the_zoom_out_focus_survives_the_caption_coming_and_going() {
                let mut c = case("tb-focus", Mode::View, Name::Long, 1.0, "en", 1.0);
                settle(&mut c.rig, 800);
                let s = shot(c.rig.ctx());
                assert!(s.probe.caption.is_some(), "{c}: 넓은 폭에서는 캡션이 있다");
                let minus = s.probe.zoom_id("zoom_out");
                c.rig.ctx().memory_mut(|m| m.request_focus(minus));
                settle(&mut c.rig, 800);
                assert_eq!(focused(&c.rig), Some(minus), "{c}: `−`가 포커스를 받는다");
                let w1 = one_line_width(&c.rig.theme, &s);
                let p = smallest_one_line_px(&mut c.rig, w1);
                for w in [p, 800] {
                    settle(&mut c.rig, w);
                    let now = shot(c.rig.ctx());
                    assert_eq!(
                        now.probe.caption.is_some(),
                        w == 800,
                        "{c}: 폭 {w}의 캡션 여부"
                    );
                    assert_eq!(now.probe.zoom_id("zoom_out"), minus, "{c}: `−` Id 가 같다");
                    assert_eq!(
                        focused(&c.rig),
                        Some(minus),
                        "{c}: 폭 {w}에서도 포커스 유지"
                    );
                }
                c.close().expect("시험 폴더 정리 실패");
            }

            /// T7: 모드를 바꾸는 클릭 프레임은 이전 모드로, 그다음 첫 프레임은 새 모드의 배치로 그린다.
            #[test]
            fn a_mode_switch_lays_out_the_new_mode_in_the_next_frame() {
                for width in [512, 800] {
                    let mut c = case("tb-switch", Mode::View, Name::Short, 1.0, "en", 1.0);
                    settle(&mut c.rig, 800);
                    let view_w1 = shot(c.rig.ctx()).probe.one_line_width;
                    let edit_w1 = {
                        let mut e = case("tb-switch-e", Mode::Edit, Name::Short, 1.0, "en", 1.0);
                        settle(&mut e.rig, 800);
                        let w1 = shot(e.rig.ctx()).probe.one_line_width;
                        e.close().expect("시험 폴더 정리 실패");
                        w1
                    };
                    if width == 512 {
                        assert!(
                            view_w1 <= 512.0 && 512.0 < edit_w1,
                            "{c}: 512 는 편집 W1 {edit_w1} 보다 좁고 보기 W1 {view_w1} 이상이다"
                        );
                    }
                    let edit_one = width as f32 >= edit_w1;
                    // 보기는 새로고침·편집 버튼, 편집은 Save·Cancel 이 있다.
                    let is_view = |s: &Shot| {
                        s.probe.left_id("refresh").is_some()
                            && s.probe.left_id("edit").is_some()
                            && s.probe.left_id("save").is_none()
                            && s.probe.left_id("cancel").is_none()
                    };
                    let is_edit = |s: &Shot| {
                        s.probe.left_id("save").is_some()
                            && s.probe.left_id("cancel").is_some()
                            && s.probe.left_id("refresh").is_none()
                            && s.probe.left_id("edit").is_none()
                    };
                    let rows = |c: &Case, s: &Shot, editing: bool, one_line: bool| {
                        assert_rows(c, c.rig.ctx(), &c.rig.theme, s, editing, one_line)
                    };

                    settle(&mut c.rig, width);
                    let view = shot(c.rig.ctx());
                    assert!(is_view(&view), "{c}: 보기 모드 {:?}", view.roles());
                    rows(&c, &view, false, true);
                    c.rig
                        .frame(click_at(view.rect("edit").center()), &mut no_read);
                    assert!(c.rig.doc.is_editing(), "{c}: Edit 클릭으로 편집 모드");
                    let click = shot(c.rig.ctx());
                    assert!(
                        is_view(&click),
                        "{c}: 클릭 프레임은 이전 모드(보기) {:?}",
                        click.roles()
                    );
                    rows(&c, &click, false, true);

                    c.rig.frame(Vec::new(), &mut no_read);
                    let next = shot(c.rig.ctx());
                    assert!(
                        is_edit(&next),
                        "{c}: 다음 첫 프레임은 편집 모드 {:?}",
                        next.roles()
                    );
                    rows(&c, &next, true, edit_one);

                    c.rig
                        .frame(click_at(next.rect("cancel").center()), &mut no_read);
                    assert!(!c.rig.doc.is_editing(), "{c}: Cancel 클릭으로 보기 모드");
                    let click = shot(c.rig.ctx());
                    assert!(
                        is_edit(&click),
                        "{c}: 클릭 프레임은 이전 모드(편집) {:?}",
                        click.roles()
                    );
                    rows(&c, &click, true, edit_one);

                    c.rig.frame(Vec::new(), &mut no_read);
                    let back = shot(c.rig.ctx());
                    assert!(
                        is_view(&back),
                        "{c}: 다음 첫 프레임은 보기 모드 {:?}",
                        back.roles()
                    );
                    rows(&c, &back, false, true);
                    c.close().expect("시험 폴더 정리 실패");
                }
            }

            /// 출력 도형 중 글자 도형의 클립, 위치, 글자.
            type Text = (egui::Rect, egui::Pos2, std::sync::Arc<egui::Galley>);

            fn texts(out: &egui::FullOutput) -> Vec<Text> {
                fn walk(clip: egui::Rect, shape: &egui::Shape, acc: &mut Vec<Text>) {
                    match shape {
                        egui::Shape::Text(t) => acc.push((clip, t.pos, t.galley.clone())),
                        egui::Shape::Vec(v) => v.iter().for_each(|s| walk(clip, s, acc)),
                        _ => {}
                    }
                }
                let mut acc = Vec::new();
                for c in &out.shapes {
                    walk(c.clip_rect, &c.shape, &mut acc);
                }
                acc
            }

            /// T8: 한 줄의 긴 이름은 끝을 말줄임하고 칸 안에 그리며, hover 하면 전체 `name (i/n)`이 보인다.
            /// 칸이 캡션 글꼴의 말줄임표보다 좁으면 캡션을 그리지 않고, 말줄임표 폭 이상이면 그린다.
            #[test]
            fn a_long_caption_is_elided_inside_its_cell_and_shown_whole_on_hover() {
                for scale in SCALES {
                    let (dir, doc) = long_name_doc("tb-elide");
                    let full = format!(
                        "{} ({}/{})",
                        std::path::Path::new(doc.file_path.as_deref().expect("경로"))
                            .file_name()
                            .expect("이름")
                            .to_string_lossy(),
                        doc.current_index + 1,
                        doc.dir_images.len()
                    );
                    let mut b = Bench::new(dir, doc, scale, "en");
                    let out = b.settle(800.0);
                    let s = shot(&b.ctx);
                    assert!(s.probe.one_line, "배율 {scale}: 800 은 한 줄");
                    let cell = s.probe.caption_cell.expect("캡션 칸");
                    let caption = s
                        .items
                        .iter()
                        .find(|(r, _)| *r == "caption")
                        .expect("캡션")
                        .1;
                    let shown = texts(&out);
                    let (clip, _, galley) = shown
                        .iter()
                        .find(|(_, _, g)| g.text() == full)
                        .unwrap_or_else(|| panic!("배율 {scale}: 캡션 글자 도형이 없다"));
                    assert!(galley.elided, "배율 {scale}: 긴 이름은 말줄임된다");
                    let last = galley
                        .rows
                        .last()
                        .and_then(|r| r.glyphs.last())
                        .map(|g| g.chr);
                    assert_eq!(last, Some('…'), "배율 {scale}: 끝 글리프");
                    assert!(
                        cell.contains_rect(caption.interact_rect),
                        "배율 {scale}: 캡션 반응 rect {:?} 가 칸 {cell:?} 안",
                        caption.interact_rect
                    );
                    assert!(
                        cell.contains_rect(*clip),
                        "배율 {scale}: 글자 클립 {clip:?} 이 칸 {cell:?} 안"
                    );
                    let whole = |out: &egui::FullOutput| {
                        texts(out)
                            .iter()
                            .any(|(_, _, g)| !g.elided && g.text() == full)
                    };
                    assert!(!whole(&out), "배율 {scale}: hover 전에는 말풍선이 없다");

                    b.run(
                        800.0,
                        vec![egui::Event::PointerMoved(caption.rect.center())],
                    );
                    let mut seen = false;
                    for _ in 0..20 {
                        b.time += 0.2;
                        seen |= whole(&b.run(800.0, Vec::new()));
                    }
                    assert!(seen, "배율 {scale}: hover 하면 전체 {full:?} 가 보인다");

                    // 칸 폭 하한. 한 줄 경계 폭 W1 의 칸 폭은 0, 칸 폭이 말줄임표 폭 e 의 절반인 폭과 배율 1.0 의 경계 직후
                    // 은 0 보다 넓고 e 보다 좁아 캡션을 생략한다. 칸 폭이 e 인 폭에서는 그린다.
                    b.run(800.0, vec![egui::Event::PointerGone]);
                    let w1 = one_line_width(&b.theme, &s);
                    let e = ellipsis_width(&b.ctx, &b.theme);
                    let grid = |x: f32, up: bool| {
                        if up {
                            (x * 32.0).ceil() / 32.0
                        } else {
                            (x * 32.0).round() / 32.0
                        }
                    };
                    let mut cases = vec![
                        (w1, false),
                        (
                            grid(caption_cell_screen(&b.theme, w1, e / 2.0), false),
                            false,
                        ),
                        (grid(caption_cell_screen(&b.theme, w1, e), true), true),
                    ];
                    if scale == 1.0 {
                        cases.push((caption_cell_screen(&b.theme, w1, 1.0), false));
                    }
                    for (w, drawn) in cases {
                        let what = format!("배율 {scale} 폭 {w}");
                        let cw = expected_cell_width(&b.theme, &s.probe, w);
                        if w == w1 {
                            assert_eq!(cw, 0.0, "{what}: W1 의 칸 폭");
                        } else {
                            assert!(cw > 0.0, "{what}: 칸 폭 {cw} 은 0 보다 넓다");
                        }
                        assert_eq!(cw >= e, drawn, "{what}: 칸 폭 {cw} 과 말줄임표 폭 {e}");
                        let out = b.settle(w);
                        let now = shot(&b.ctx);
                        assert!(now.probe.one_line, "{what}: 한 줄");
                        assert_eq!(now.probe.caption.is_some(), drawn, "{what}: 캡션 여부");
                        assert_eq!(
                            texts(&out).iter().any(|(_, _, g)| g.text() == full),
                            drawn,
                            "{what}: 캡션 글자 도형 여부"
                        );
                        if drawn {
                            assert_eq!(
                                now.probe.caption_cell.map(|r| r.width()),
                                Some(cw),
                                "{what}: 캡션 칸 폭"
                            );
                        }
                    }
                    b.close().expect("시험 폴더 정리 실패");
                }
            }
        }
    }

    #[test]
    fn step_on_missing_surface_is_invalid_params() {
        let mut p = ImagePlugin::new(Translator::default());
        let err = p.image_step(&json!({ "surface": 7 }), true).unwrap_err();
        assert_eq!(err.code, -32602);
    }

    /// 너무 큼 문구는 내장 언어 모두 숫자와 단위를 NBSP 로 붙여 그 사이에서 줄이 바뀌지 않는다.
    #[test]
    fn too_large_lines_keep_each_number_with_its_unit() {
        let lang = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("lang");
        for locale in tasty_i18n::BUILTIN_CODES {
            let tr = Translator::load(&lang, locale);
            let sub = tr.t_args("image.state.too_large_sub", &["16384", "512\u{a0}MiB"]);
            assert!(sub.contains("16384\u{a0}px"), "{locale}: {sub}");
            assert!(!sub.contains("16384 px"), "{locale}: {sub}");
            let size = tr.t_args("image.state.too_large_size", &["20000", "300"]);
            assert_eq!(size, "20000 × 300\u{a0}px", "{locale}");
        }
    }
}
