//! 실행 중인 세션의 계정이 기본 계정과 다르다는 배너의 그리기.
use std::collections::HashMap;

use tasty_plugin_sdk::{BannerSetContextCtx, EguiMeshBanner};
use tasty_type_appearance::theme::Theme;

struct Shown {
    mesh: EguiMeshBanner,
    title: String,
    body: String,
}

/// 떠 있는 배너. 인스턴스 ID로 찾는다.
#[derive(Default)]
pub struct Banners {
    shown: HashMap<u64, Shown>,
}

impl Banners {
    pub fn set(&mut self, instance: u64, title: String, body: String) {
        let shown = self.shown.entry(instance).or_insert_with(|| {
            let mesh = EguiMeshBanner::new(instance);
            crate::install_fonts(mesh.context());
            Shown {
                mesh,
                title: String::new(),
                body: String::new(),
            }
        });
        (shown.title, shown.body) = (title, body);
    }

    pub fn closed(&mut self, instance: u64) {
        self.shown.remove(&instance);
    }

    pub fn paint(&mut self, ctx: &BannerSetContextCtx) {
        let (Some(shown), Some(wire)) = (
            self.shown.get_mut(&ctx.params.instance_id),
            &ctx.params.theme,
        ) else {
            return;
        };
        let theme = Theme::with_colors_and_zoom(wire.colors.clone(), wire.is_light, wire.ui_zoom);
        let (title, body) = (&shown.title, &shown.body);
        let painted = shown.mesh.paint(&ctx.host, &ctx.params, |egui_ctx| {
            tasty_egui_theme::apply_theme_to_egui(&theme, egui_ctx);
            egui_ctx.root_ui(|root_ui| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::new())
                    .show(root_ui, |ui| {
                        ui.spacing_mut().item_spacing.y = theme.banner_text_gap().value();
                        let title = egui::RichText::new(title)
                            .size(theme.banner_title_font_size().value())
                            .color(theme.banner_fg().to_egui());
                        ui.add(egui::Label::new(title).truncate());
                        tasty_ui_widgets::plugin_banner_body(ui, &theme, body);
                    })
            });
        });
        if let Err(error) = painted {
            tracing::warn!("Account banner paint failed: {error}");
        }
    }
}
