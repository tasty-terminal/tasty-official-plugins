//! Explicit integration setup, independent of package approval. The plugin owns
//! persistence and supplies the same apply operation as its CLI.
use tasty_plugin_sdk::{
    EguiMeshPopup, HostHandle, LogicalPx, PopupDeclSpec, PopupInstances, PopupKeyboard,
    PopupOutsideClick, PopupScopeKind, PopupSetContextCtx, PopupSize,
};
use tasty_type_appearance::theme::Theme;
use tasty_ui_widgets::{
    Button, ButtonVariant, ControlSize, Ground, IconButton, Input, Spinner, checkbox,
};

pub const ID: &str = "setup";
pub fn declare(host: &HostHandle) {
    let spec = PopupDeclSpec {
        instances: Some(PopupInstances::Single),
        keyboard: Some(PopupKeyboard::Text),
        outside_click: Some(PopupOutsideClick::Close),
        covers_scope: Some(true),
        ..PopupDeclSpec::new(
            PopupScopeKind::Window,
            PopupSize {
                width: LogicalPx(440.),
                height: LogicalPx(414.),
            },
        )
    };
    if let Err(e) = host.declare_popup(ID, spec) {
        tracing::warn!("Setup popup declaration failed: {e}");
    }
}

pub struct Labels<'a> {
    pub title: &'a str,
    pub description: &'a str,
    pub apply: &'a str,
    pub close: &'a str,
}
pub enum Value {
    Toggle(bool),
    Text(String),
}
pub struct Field {
    pub key: &'static str,
    pub label: String,
    pub help: String,
    /// Read from the original value and discarded when that value changes.
    pub initial_status: Option<String>,
    pub value: Value,
}
#[derive(Default)]
pub struct Panel {
    popup: Option<EguiMeshPopup>,
    fields: Vec<Field>,
    result: Option<Result<String, String>>,
    loaded: bool,
    pending: bool,
}
impl Panel {
    pub fn open(&mut self, id: u64, fields: Result<Vec<Field>, String>) {
        let popup = EguiMeshPopup::new(id);
        install_fonts(popup.context());
        tasty_icons::install_texture_loader(popup.context());
        self.pending = false;
        self.popup = Some(popup);
        self.loaded = fields.is_ok();
        self.result = fields.as_ref().err().map(|e| Err(e.clone()));
        self.fields = fields.unwrap_or_default();
    }
    pub fn owns(&self, id: u64) -> bool {
        self.popup.as_ref().is_some_and(|p| p.instance_id() == id)
    }
    pub fn close(&mut self, id: u64) {
        if self.owns(id) {
            *self = Self::default();
        }
    }
    pub fn paint(
        &mut self,
        ctx: PopupSetContextCtx,
        labels: Labels<'_>,
        apply: impl FnOnce(&serde_json::Value) -> Result<String, String>,
    ) {
        let Some(wire) = &ctx.params.theme else {
            return;
        };
        let theme = Theme::with_colors_and_zoom(wire.colors.clone(), wire.is_light, wire.ui_zoom);
        let Some(popup) = &mut self.popup else { return };
        let busy = self.pending;
        let mut submit = false;
        let mut close = false;
        let result = popup.paint(&ctx.host, &ctx.params, |ctx| {
            tasty_egui_theme::apply_theme_to_egui(&theme, ctx);
            let frame = egui::Frame::new()
                .fill(theme.bg_panel().to_egui())
                .inner_margin(egui::Margin::symmetric(
                    theme.account_pad_x().value() as i8,
                    theme.account_header_pad_y().value() as i8,
                ));
            ctx.root_ui(|root_ui| {
                egui::CentralPanel::default()
                    .frame(frame)
                    .show(root_ui, |ui| {
                        ui.spacing_mut().item_spacing.y = theme.account_gap().value();
                        ui.horizontal(|ui| {
                            ui.heading(labels.title);
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    close |= IconButton::new()
                                        .size(ControlSize::Sm)
                                        .show(ui, &theme, &|ui, r, c| {
                                            tasty_icons::CLOSE.image(r.width(), c).paint_at(ui, r);
                                        })
                                        .on_hover_text(labels.close)
                                        .clicked();
                                },
                            );
                        });
                        ui.separator();
                        let footer = theme.account_footer_pad_y().value() * 2.
                            + theme.account_gap().value()
                            + if self.result.is_some() {
                                ui.text_style_height(&egui::TextStyle::Body) * 5.
                            } else {
                                0.
                            }
                            + ControlSize::Sm.height(&theme);
                        egui::ScrollArea::vertical()
                            .scroll_source(egui::scroll_area::ScrollSource {
                                drag: egui::scroll_area::DragScroll::Always,
                                ..Default::default()
                            })
                            .max_height((ui.available_height() - footer).max(0.))
                            .show(ui, |ui| {
                                ui.colored_label(
                                    theme.text_secondary().to_egui(),
                                    labels.description,
                                );
                                for field in &mut self.fields {
                                    ui.push_id(field.key, |ui| {
                                        let changed = match &mut field.value {
                                            Value::Toggle(v) => checkbox(
                                                ui,
                                                &theme,
                                                v,
                                                &field.label,
                                                !busy,
                                                Ground::Panel,
                                            )
                                            .changed(),
                                            Value::Text(v) => {
                                                ui.small(&field.label);
                                                Input::new()
                                                    .mono(true)
                                                    .enabled(!busy)
                                                    .width(ui.available_width())
                                                    .show(ui, &theme, v)
                                                    .changed()
                                            }
                                        };
                                        if changed {
                                            field.initial_status = None;
                                            self.result = None;
                                        }
                                        if let Some(status) = &field.initial_status {
                                            ui.small(status);
                                        }
                                        if !field.help.is_empty() {
                                            ui.horizontal(|ui| {
                                                if matches!(field.value, Value::Toggle(_)) {
                                                    ui.add_space(theme.checkbox_size().value());
                                                }
                                                ui.add(
                                                    egui::Label::new(
                                                        egui::RichText::new(&field.help).small(),
                                                    )
                                                    .wrap(),
                                                );
                                            });
                                        }
                                    });
                                }
                            });
                        ui.separator();
                        if self.loaded && !matches!(self.result, Some(Ok(_))) {
                            ui.horizontal(|ui| {
                                if busy {
                                    Spinner::new().show(ui, &theme);
                                }
                                submit |= Button::new(labels.apply)
                                    .size(ControlSize::Sm)
                                    .variant(ButtonVariant::Primary)
                                    .enabled(!busy)
                                    .show(ui, &theme)
                                    .clicked();
                            });
                        }
                        if let Some(outcome) = &self.result {
                            let (icon, color, note) = match outcome {
                                Ok(note) => (tasty_icons::INFO, theme.text_secondary(), note),
                                Err(reason) => (
                                    tasty_icons::ALERT_CIRCLE,
                                    theme.accent_danger_raised(),
                                    reason,
                                ),
                            };
                            egui::ScrollArea::vertical()
                                .scroll_source(egui::scroll_area::ScrollSource {
                                    drag: egui::scroll_area::DragScroll::Always,
                                    ..Default::default()
                                })
                                .id_salt("setup-result")
                                .show(ui, |ui| {
                                    ui.horizontal_top(|ui| {
                                        ui.add(icon.image(
                                            theme.icon_glyph_size_sm.value(),
                                            color.to_egui(),
                                        ));
                                        ui.add(
                                            egui::Label::new(
                                                egui::RichText::new(note).color(color.to_egui()),
                                            )
                                            .wrap(),
                                        );
                                    });
                                });
                        }
                    })
            });
            if submit || busy {
                ctx.request_repaint();
            }
        });
        if let Err(e) = result {
            tracing::warn!("Setup popup paint failed: {e}");
            return;
        }
        if close {
            if let Err(e) = ctx.host.call(
                "popup.close",
                serde_json::json!({"instance_id":ctx.params.instance_id}),
            ) {
                tracing::warn!("Setup popup close failed: {e}");
            }
        } else if std::mem::replace(&mut self.pending, submit) {
            // Apply once after the completed frame, never inside egui's multi-pass closure.
            self.result = Some(apply(&arguments(&self.fields)));
        }
    }
}
fn arguments(fields: &[Field]) -> serde_json::Value {
    let mut params = serde_json::json!({});
    for f in fields {
        params[f.key] = match &f.value {
            Value::Toggle(v) => if *v { "on" } else { "off" }.into(),
            Value::Text(v) => v.as_str().into(),
        };
    }
    params
}
#[test]
fn a_second_integration_can_explicitly_disable_an_option() {
    let fields = [Field {
        key: "auto_preview",
        label: "Preview files".into(),
        help: "Only when opening a file".into(),
        initial_status: None,
        value: Value::Toggle(false),
    }];
    assert_eq!(
        arguments(&fields),
        serde_json::json!({"auto_preview":"off"})
    );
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
