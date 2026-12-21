//! Local account selection. Only labels, stable IDs and status strings enter the UI.
pub mod banner;

use serde_json::Value;
use std::time::{Duration, Instant};
use tasty_plugin_sdk::{
    EguiMeshPopup, HostHandle, IpcMethodError, LogicalPx, PopupDeclSpec, PopupInstances,
    PopupKeyboard, PopupOutsideClick, PopupScopeKind, PopupSetContextCtx, PopupSize, Translator,
};
use tasty_type_appearance::theme::Theme;
use tasty_ui_widgets::{Button, ButtonVariant, ControlSize};

const ID: &str = "accounts";
const POLL: Duration = Duration::from_millis(500);

pub fn declare(host: &HostHandle) {
    let spec = PopupDeclSpec {
        instances: Some(PopupInstances::Single),
        keyboard: Some(PopupKeyboard::Text),
        outside_click: Some(PopupOutsideClick::Close),
        covers_scope: Some(true),
        ..PopupDeclSpec::new(
            PopupScopeKind::Window,
            PopupSize {
                width: LogicalPx(440.0),
                height: LogicalPx(360.0),
            },
        )
    };
    if let Err(error) = host.declare_popup(ID, spec) {
        tracing::warn!("Account popup declaration failed: {error}");
    }
}

pub enum Request {
    List,
    Select(String),
    Add(String),
    Reauth(String),
    /// 실행 중인 세션을 기본 계정으로 다시 띄운다. 응답의 `message`를 보여 준다.
    Restart,
    Status(String),
    Cancel(String),
}

#[derive(Default)]
struct Row {
    id: String,
    name: String,
    status: String,
}

#[derive(Default)]
struct Model {
    current: String,
    rows: Vec<Row>,
    name: Option<String>,
    error: Option<String>,
    job: Option<(String, Instant)>,
    refresh: bool,
    /// 재시작 버튼을 보이는가.
    restart: bool,
    /// 마지막 재시작 결과.
    note: Option<String>,
}

impl Model {
    fn load(&mut self, data: &Value) {
        self.current = data["default"].as_str().unwrap_or_default().to_owned();
        self.rows = data["rows"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|raw| {
                let id = raw["id"].as_str()?;
                if id == "system" || id.is_empty() {
                    return None;
                }
                Some(Row {
                    id: id.into(),
                    name: raw["name"].as_str()?.into(),
                    status: raw["status"].as_str().unwrap_or("unknown").into(),
                })
            })
            .collect();
        self.refresh = false;
    }

    fn respond(&mut self, req: &Request, response: Result<Value, IpcMethodError>, tr: &Translator) {
        self.error = None;
        if !matches!(req, Request::List | Request::Status(_)) {
            self.note = None;
        }
        let data = match response {
            Ok(data) => data,
            Err(err) => {
                if matches!(req, Request::List) {
                    self.current.clear();
                    self.rows.clear();
                }
                if matches!(req, Request::Status(_)) {
                    self.job = None;
                }
                self.refresh = false;
                self.error = Some(err.message);
                return;
            }
        };
        match req {
            Request::List => self.load(&data),
            Request::Select(_) => self.refresh = true,
            Request::Restart => self.note = data["message"].as_str().map(String::from),
            Request::Add(_) | Request::Reauth(_) => {
                if let Some(id) = data["job"].as_str().or_else(|| data["job_id"].as_str()) {
                    self.job = Some((id.to_owned(), Instant::now() + POLL));
                    self.name = None;
                } else {
                    self.error = Some(tr.t("picker.sign_in_failed").to_owned());
                }
            }
            Request::Status(_) | Request::Cancel(_) => match data["state"].as_str() {
                Some("done" | "cancelled" | "failed") => {
                    self.job = None;
                    self.refresh = true;
                    if data["state"] == "failed" {
                        self.error = Some(tr.t("picker.sign_in_failed").into());
                    }
                }
                _ => {
                    if let Some((_, next)) = &mut self.job {
                        *next = Instant::now() + POLL;
                    }
                }
            },
        }
    }
}

#[derive(Default)]
pub struct Picker {
    popup: Option<EguiMeshPopup>,
    model: Model,
}

impl Picker {
    /// 실행 중인 세션의 재시작 버튼이 있는 메뉴.
    pub fn with_restart() -> Self {
        Self {
            model: Model {
                restart: true,
                ..Model::default()
            },
            ..Self::default()
        }
    }

    pub fn close(&mut self, id: u64) {
        if self
            .popup
            .as_ref()
            .is_some_and(|popup| popup.instance_id() == id)
        {
            self.popup = None;
            self.model.name = None;
            self.model.error = None;
            self.model.note = None;
        }
    }

    pub fn paint(
        &mut self,
        ctx: PopupSetContextCtx,
        tr: &Translator,
        mut request: impl FnMut(&Request) -> Result<Value, IpcMethodError>,
    ) {
        let Some(wire) = &ctx.params.theme else {
            return;
        };
        let id = ctx.params.instance_id;
        let theme = Theme::with_colors_and_zoom(wire.colors.clone(), wire.is_light, wire.ui_zoom);
        if self.popup.as_ref().is_none_or(|p| p.instance_id() != id) {
            let popup = EguiMeshPopup::new(id);
            install_fonts(popup.context());
            self.popup = Some(popup);
            self.model.refresh = true;
        }
        let Some(popup) = self.popup.as_mut() else {
            return;
        };
        let model = &mut self.model;
        if model.refresh {
            let prior = model.error.take();
            model.respond(&Request::List, request(&Request::List), tr);
            if model.error.is_none() {
                model.error = prior;
            }
        }
        if let Some((job, next)) = &model.job
            && Instant::now() >= *next
        {
            let req = Request::Status(job.clone());
            model.respond(&req, request(&req), tr);
        }
        let mut close = false;
        let mut action = None;
        let result = popup.paint(&ctx.host, &ctx.params, |egui_ctx| {
            tasty_egui_theme::apply_theme_to_egui(&theme, egui_ctx);
            let panel = egui::Frame::new()
                .fill(theme.bg_panel().to_egui())
                .inner_margin(egui::Margin::symmetric(
                    theme.account_pad_x().value() as i8,
                    theme.account_header_pad_y().value() as i8,
                ));
            egui_ctx.root_ui(|root_ui| {
                egui::CentralPanel::default()
                    .frame(panel)
                    .show(root_ui, |ui| {
                        ui.spacing_mut().item_spacing =
                            egui::Vec2::splat(theme.account_gap().value());
                        ui.horizontal(|ui| {
                            ui.heading(tr.t("picker.title"));
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    close |= button(ui, &theme, tr.t("picker.close"));
                                },
                            );
                        });
                        ui.separator();
                        egui::ScrollArea::vertical()
                            .scroll_source(egui::scroll_area::ScrollSource {
                                drag: egui::scroll_area::DragScroll::Always,
                                ..Default::default()
                            })
                            .show(ui, |ui| {
                                draw(ui, &theme, tr, model, &mut action);
                            });
                    })
            });
            if model.job.is_some() {
                egui_ctx.request_repaint_after(POLL);
            }
            if action.is_some() || model.refresh {
                egui_ctx.request_repaint();
            }
        });
        if let Err(error) = result {
            tracing::warn!("Account popup paint failed: {error}");
            return;
        }
        if close {
            if let Err(error) = ctx
                .host
                .call("popup.close", serde_json::json!({"instance_id":id}))
            {
                tracing::warn!("Account popup close failed: {error}");
            }
        } else if let Some(req) = action {
            model.respond(&req, request(&req), tr);
        }
    }
}

fn button(ui: &mut egui::Ui, theme: &Theme, label: &str) -> bool {
    Button::new(label)
        .variant(ButtonVariant::Ghost)
        .size(ControlSize::Sm)
        .show(ui, theme)
        .clicked()
}

fn draw(
    ui: &mut egui::Ui,
    theme: &Theme,
    tr: &Translator,
    model: &mut Model,
    action: &mut Option<Request>,
) {
    if let Some(err) = &model.error {
        ui.label(err);
        if button(ui, theme, tr.t("picker.try_again")) {
            *action = Some(Request::List);
        }
    }
    if model.current.is_empty() && model.job.is_none() {
        return;
    }
    let system = Row {
        id: "system".into(),
        name: tr.t("picker.system_default").into(),
        ..Default::default()
    };
    for row in std::iter::once(&system).chain(model.rows.iter()) {
        ui.push_id(&row.id, |ui| {
            ui.horizontal(|ui| {
                if row.id == model.current {
                    ui.strong(tr.t("picker.default_tag"));
                } else if model.job.is_none()
                    && row.status != "unreadable"
                    && button(ui, theme, tr.t("picker.make_default"))
                {
                    *action = Some(Request::Select(row.id.clone()));
                }
                ui.add(egui::Label::new(&row.name).truncate())
                    .on_hover_text(&row.name);
            });
            if row.id == "system" {
                ui.weak(tr.t("picker.system_default_desc"));
            } else {
                ui.add(
                    egui::Label::new(egui::RichText::new(&row.id).monospace().weak()).truncate(),
                )
                .on_hover_text(&row.id);
                if row.status == "unreadable" {
                    ui.weak(tr.t("picker.status_unreadable"));
                }
                if row.status == "expired" {
                    ui.horizontal(|ui| {
                        ui.weak(tr.t("picker.status_expired"));
                        if model.job.is_none() && button(ui, theme, tr.t("picker.sign_in_again")) {
                            *action = Some(Request::Reauth(row.id.clone()));
                        }
                    });
                }
            }
            ui.separator();
        });
    }
    ui.weak(tr.t(if model.rows.is_empty() {
        "picker.empty_note"
    } else {
        "picker.default_note"
    }));
    if model.restart && model.job.is_none() {
        if button(ui, theme, tr.t("picker.restart_running")) {
            *action = Some(Request::Restart);
        }
        if let Some(note) = &model.note {
            ui.label(note);
        }
    }
    if let Some((job, _)) = &model.job {
        ui.label(tr.t("picker.signing_in"));
        if button(ui, theme, tr.t("picker.cancel")) {
            *action = Some(Request::Cancel(job.clone()));
        }
    } else if let Some(name) = &mut model.name {
        ui.label(tr.t("picker.name_label"));
        ui.text_edit_singleline(name);
        if Button::new(tr.t("picker.sign_in"))
            .enabled(!name.trim().is_empty())
            .show(ui, theme)
            .clicked()
        {
            *action = Some(Request::Add(name.trim().to_owned()));
        }
        if button(ui, theme, tr.t("picker.cancel")) {
            model.name = None;
        }
    } else if button(ui, theme, tr.t("picker.add")) {
        model.name = Some(String::new());
    }
}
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

#[cfg(test)]
mod tests;
