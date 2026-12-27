//! Git 팝업의 내용 영역을 그린다.
//! 워크트리·파일 선택이 같은 프레임에 반영되도록 선택 버튼 뒤에 상세 내용을 그린다.

mod diff;
#[cfg(test)]
mod paint_probe;

/// build.rs가 tasty-icons SVG를 구운 폴리라인 상수.
mod baked_icons {
    include!(concat!(env!("OUT_DIR"), "/plugin_icons.rs"));
}

use egui::emath::GuiRounding as _;
use egui::{
    Align, Align2, Color32, FontId, Galley, Layout, Pos2, Rect, Sense, Stroke, UiBuilder, vec2,
};
use tasty_plugin_sdk::{Translator, baked_icon};
use tasty_type_appearance::theme::Theme;
use tasty_ui_widgets::{
    Button, ButtonVariant, ControlSize, TagVariant, tag, tag_mono, tag_mono_width,
};
use tasty_ui_widgets::{RowParent, RowState};

use diff::{diff_toolbar, draw_diff};
use jiff::tz::TimeZone;

use crate::ViewerState;
use crate::commit_time::{commit_time_text, local_zone};
use tasty_git_core::{FileStatus, LogEntry, StatusEntry, WorktreeEntry};

// 공용 토큰에 대응하지 않는 화면 전용 치수.
/// 워크트리 목록 너비.
const RAIL_W: f32 = 232.0;
/// 섹션 헤더 strip 높이(jsx `gvHeadStrip height: 28`).
const SECTION_H: f32 = 28.0;
/// context strip 높이(jsx `height: 30`).
const CTX_H: f32 = 30.0;
/// Changes 행 높이(jsx `ChRow height: 26`).
const CH_ROW_H: f32 = 26.0;
/// Commits 행 높이(jsx `CmRow height: 28`).
const CM_ROW_H: f32 = 28.0;
/// 상태 pill 고정 폭(jsx `GBadge width: 18`).
const STATUS_BADGE_W: f32 = 18.0;
/// 헤더·context strip·오류 띠 좌우 여백 기준값(jsx `var(--tasty-size-14)`). [`zoomed`]로 UI 배율을 곱해 쓴다.
const EDGE_PAD_X: f32 = 14.0;
/// 오류 띠 글자·안내 보조 문구 크기 기준값(jsx `fontSize: 12`). [`zoomed`]로 UI 배율을 곱해 쓴다.
const NOTE_TEXT_SIZE: f32 = 12.0;
/// context strip `gitTree` 아이콘 크기 기준값(jsx `size={13}`). [`zoomed`]로 UI 배율을 곱해 쓴다.
const CTX_ICON_SIZE: f32 = 13.0;
/// 비-repo 안내 `gitBranch` 아이콘 크기 기준값(jsx `size={30}`). [`zoomed`]로 UI 배율을 곱해 쓴다.
const NONREPO_ICON_SIZE: f32 = 30.0;

/// 화면 전용 기준값에 UI 배율을 곱해 Theme 접근자와 같은 식으로 반올림한다.
fn zoomed(theme: &Theme, base: f32) -> f32 {
    (base * theme.ui_zoom).round()
}

fn mono(size: f32) -> FontId {
    FontId::monospace(size)
}
fn prop(size: f32) -> FontId {
    FontId::proportional(size)
}

/// 팝업의 헤더·저장소 정보·본문을 그린다.
pub(crate) fn draw(ctx: &egui::Context, theme: &Theme, state: &mut ViewerState, tr: &Translator) {
    draw_in_zone(ctx, theme, state, tr, &local_zone());
}

/// [`draw`]를 커밋 시각의 시간대 `zone`으로 그린다.
fn draw_in_zone(
    ctx: &egui::Context,
    theme: &Theme,
    state: &mut ViewerState,
    tr: &Translator,
    zone: &TimeZone,
) {
    let frame = egui::Frame::new()
        .fill(theme.bg_panel().to_egui())
        .inner_margin(egui::Margin::ZERO);
    ctx.root_ui(|root_ui| {
        egui::CentralPanel::default()
            .frame(frame)
            .show(root_ui, |ui| {
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                header(ui, theme, state, tr);
                context_strip(ui, theme, state, tr);
                if let Some(err) = state.error.clone() {
                    error_line(ui, theme, &err);
                }
                if state.repo_path.is_none() {
                    if state.loading {
                        loading(ui, theme, tr);
                    } else {
                        nonrepo(ui, theme, tr);
                    }
                    return;
                }
                body(ui, theme, state, tr, zone);
            })
    });
}

/// 추가 인스턴스에 이미 열려 있다는 안내를 표시한다.
pub(crate) fn draw_busy(ctx: &egui::Context, theme: &Theme, tr: &Translator) {
    let frame = egui::Frame::new().fill(theme.bg_panel().to_egui());
    ctx.root_ui(|root_ui| {
        egui::CentralPanel::default()
            .frame(frame)
            .show(root_ui, |ui| {
                // `draw`와 같이 기본 간격을 없애고 두 줄 사이는 키트 간격만 둔다.
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                let h = ui.available_height().max(1.0);
                ui.allocate_ui_with_layout(
                    vec2(ui.available_width(), h),
                    Layout::centered_and_justified(egui::Direction::TopDown),
                    |ui| {
                        ui.vertical_centered(|ui| {
                            ui.label(
                                egui::RichText::new(tr.t("git_viewer.already_open"))
                                    .size(theme.font_size_body.value())
                                    .strong()
                                    .color(theme.text_secondary().to_egui()),
                            );
                            ui.add_space(theme.spacing_sm.value());
                            ui.label(
                                egui::RichText::new(tr.t("git_viewer.already_open_hint"))
                                    .size(zoomed(theme, NOTE_TEXT_SIZE))
                                    .color(theme.text_muted().to_egui()),
                            );
                        });
                    },
                );
            })
    });
}

fn header(ui: &mut egui::Ui, theme: &Theme, state: &mut ViewerState, tr: &Translator) {
    let full_w = ui.available_width();
    let pad_x = zoomed(theme, EDGE_PAD_X);
    let pad_y = theme.spacing_md.value();
    let btn_h = ControlSize::Sm.height(theme);
    let h = pad_y * 2.0 + btn_h;
    let icon = theme.icon_glyph_size_md.value();
    let gap = theme.spacing_sm.value();
    let (rect, _) = ui.allocate_exact_size(vec2(full_w, h), Sense::hover());

    // 키트 헤더: 왼쪽에 gitBranch 아이콘(icon-size-md, text-muted)과 제목, 오른쪽에 refresh 아이콘을
    // 앞에 둔 Refresh 버튼. Refresh를 먼저 놓고, 왼쪽 묶음은 그 왼쪽에서 space-sm 앞까지의 클립 안에
    // 그린다. 팝업이 좁아도 제목 글자가 버튼과 겹치지 않고 제목 끝이 잘린다.
    let ctrl_rect = Rect::from_min_max(
        egui::pos2(rect.left(), rect.top() + pad_y),
        egui::pos2(rect.right() - pad_x, rect.top() + pad_y + btn_h),
    );
    let mut cui = ui.new_child(
        UiBuilder::new()
            .max_rect(ctrl_rect)
            .layout(Layout::right_to_left(Align::Center)),
    );
    let refresh = Button::new(tr.t("git_viewer.refresh"))
        .variant(ButtonVariant::Secondary)
        .size(ControlSize::Sm)
        .leading_icon(&|ui, r, c| {
            draw_baked_icon(ui.painter(), baked_icons::REFRESH, r.center(), r.width(), c);
        })
        .leading_icon_size(theme.icon_glyph_size_sm)
        .show(&mut cui, theme);
    if refresh.clicked() {
        state.refresh();
    }

    let clip = Rect::from_min_max(
        rect.left_top(),
        egui::pos2(refresh.rect.left() - gap, rect.bottom()),
    );
    if clip.width() > 0.0 {
        let painter = ui.painter().with_clip_rect(clip);
        draw_baked_icon(
            &painter,
            baked_icons::GIT_BRANCH,
            egui::pos2(rect.left() + pad_x + icon * 0.5, rect.center().y),
            icon,
            theme.text_muted().to_egui(),
        );
        painter.text(
            egui::pos2(rect.left() + pad_x + icon + gap, rect.center().y),
            Align2::LEFT_CENTER,
            tr.t("git_viewer.heading"),
            prop(theme.font_size_max.value()),
            theme.text_primary().to_egui(),
        );
    }
    bottom_separator(ui, theme, rect);
}

fn context_strip(ui: &mut egui::Ui, theme: &Theme, state: &ViewerState, tr: &Translator) {
    let full_w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(vec2(full_w, CTX_H), Sense::hover());
    ui.painter()
        .rect_filled(rect, 0.0, theme.bg_sidebar().to_egui());
    bottom_separator(ui, theme, rect);

    let active = state.worktrees.get(state.active_worktree);
    let name = active
        .map(|w| w.name.clone())
        .unwrap_or_else(|| "—".to_string());
    let branch = active
        .and_then(|w| w.branch.clone())
        .unwrap_or_else(|| tr.t("git_viewer.detached").to_string());
    let oid = active.and_then(|w| w.oid.clone());

    let pad_x = zoomed(theme, EDGE_PAD_X);
    let content = rect.shrink2(vec2(pad_x, 0.0));
    let mut cui = ui.new_child(
        UiBuilder::new()
            .max_rect(content)
            .layout(Layout::left_to_right(Align::Center)),
    );
    cui.spacing_mut().item_spacing.x = theme.spacing_sm.value();
    // 키트 context strip: 이름 앞에 gitTree 아이콘(13, text-muted). 이름과의 간격은 item_spacing이다.
    let icon = zoomed(theme, CTX_ICON_SIZE);
    let (icon_rect, _) = cui.allocate_exact_size(vec2(icon, icon), Sense::hover());
    draw_baked_icon(
        cui.painter(),
        baked_icons::GIT_TREE,
        icon_rect.center(),
        icon,
        theme.text_muted().to_egui(),
    );
    cui.label(
        egui::RichText::new(name)
            .font(mono(theme.font_size_term_sm.value()))
            .color(theme.text_primary().to_egui()),
    );
    cui.label(
        egui::RichText::new("·")
            .size(theme.font_size_term_sm.value())
            .color(theme.text_disabled().to_egui()),
    );
    cui.label(
        egui::RichText::new(branch)
            .font(mono(theme.font_size_term_sm.value()))
            .color(theme.text_secondary().to_egui()),
    );
    if let Some(oid) = oid {
        tag_mono(&mut cui, theme, &oid, TagVariant::Info, false);
    }

    if let Some(path) = state
        .repo_path
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned())
    {
        // 경로는 오른쪽 60% 안에 그리되, 긴 이름·branch가 그 선을 넘으면 왼쪽 항목 끝에서
        // space-sm 뒤부터 그려 왼쪽 항목을 덮지 않는다. 남는 폭이 없으면 그리지 않는다.
        let clip_left = (content.left() + content.width() * 0.4)
            .max(cui.min_rect().right() + theme.spacing_sm.value());
        if clip_left < content.right() {
            let clip = Rect::from_min_max(
                egui::pos2(clip_left, rect.top()),
                egui::pos2(content.right(), rect.bottom()),
            );
            ui.painter().with_clip_rect(clip).text(
                egui::pos2(content.right(), rect.center().y),
                Align2::RIGHT_CENTER,
                path,
                mono(theme.font_size_caption.value()),
                theme.text_muted().to_egui(),
            );
        }
    }
}

fn error_line(ui: &mut egui::Ui, theme: &Theme, err: &str) {
    let full_w = ui.available_width();
    let pad_x = zoomed(theme, EDGE_PAD_X);
    let text_size = zoomed(theme, NOTE_TEXT_SIZE);
    let icon = theme.icon_glyph_size_sm.value();
    let gap = theme.spacing_sm.value();
    // 높이는 오류 문자열과 무관하게 한 줄 상자로 고정한다.
    let h = (theme.spacing_sm.value() * 2.0 + icon.max(text_size * theme.line_height_ui)).ceil();
    let (rect, resp) = ui.allocate_exact_size(vec2(full_w, h), Sense::hover());
    let ink = theme.accent_danger_raised().to_egui();
    // 키트 git-viewer 오류 띠: 바탕 tint-danger-bg, 앞에 alertTriangle 아이콘, 글자 accent-danger-raised.
    // 잘린 오류는 띠 hover 툴팁으로 원문을 보인다.
    ui.painter()
        .rect_filled(rect, 0.0, theme.tint_danger_bg().to_egui());
    bottom_separator(ui, theme, rect);
    draw_baked_icon(
        ui.painter(),
        baked_icons::ALERT_TRIANGLE,
        egui::pos2(rect.left() + pad_x + icon * 0.5, rect.center().y),
        icon,
        ink,
    );

    let text_left = rect.left() + pad_x + icon + gap;
    let text_right = rect.right() - pad_x;
    let fits = if text_right > text_left {
        // 글자 클립의 왼쪽은 글자 시작보다 한 물리 픽셀 바깥(보통 아이콘과의 빈 간격 안)에 둔다.
        // 아이콘은 이 클립 밖에서 따로 그린다. 첫 글리프가 클립 왼쪽 경계에 붙어 있으면, 호스트가
        // 표면 원점만큼 옮긴 뒤 반올림한 scissor에 첫 열이 잘릴 수 있다([`text_fits_clip`]).
        // 글자 시작 왼쪽으로 한 물리 픽셀 안에서 나가는 글리프(`j`, `/`)는 이 클립 안에 그려진다.
        let edge = 1.0 / ui.ctx().pixels_per_point();
        let text_clip = Rect::from_min_max(
            egui::pos2(text_left - edge, rect.top()),
            egui::pos2(text_right, rect.bottom()),
        );
        let painter = ui.painter().with_clip_rect(text_clip);
        let galley = painter.layout_no_wrap(err.to_owned(), prop(text_size), ink);
        let pos = Align2::LEFT_CENTER
            .anchor_size(egui::pos2(text_left, rect.center().y), galley.size())
            .min;
        let fits = text_fits_clip(ui.ctx(), &galley, pos, painter.clip_rect());
        painter.galley(pos, galley, ink);
        fits
    } else {
        false
    };
    if !fits {
        resp.on_hover_text(err);
    }
}

/// 한 줄 글자(오류 띠, 커밋 시각)가 실제 글자 클립 안에 다 그려지는가.
/// 테셀레이터가 글자 원점을 물리 픽셀에 맞춘 뒤의 메시 경계를, 호스트가 반올림해 쓰는
/// 물리 픽셀 클립과 비교한다. 레이아웃 폭(`galley.rect`)은 글리프 메시보다 좁을 수 있어 쓰지 않는다.
///
/// 호스트는 메시와 클립을 팝업 표면의 물리 픽셀 원점만큼 옮긴 뒤 scissor를 반올림하는데,
/// 플러그인은 그 원점을 받지 못한다(popup.open·popup.set_context 인자에 없다). 그 원점은
/// 정수로 맞춰지지 않는다. 창 가운데 맞춤과 콘텐츠 여백에 ppp를 곱한 값을 그대로 쓰므로
/// 분수 물리 픽셀일 수 있다. 그래서 어떤 원점에서도 잘린 글자가 툴팁 없이 남지 않도록 판정한다.
/// 변 위에 놓인 픽셀 중심은 덮인 것으로 본다(래스터라이저의 동점 규칙에 기대지 않는다).
///
/// - 왼쪽·위: 원점이 무엇이든 호스트 scissor의 시작은 반올림 전 클립 경계에서 반 픽셀 넘게
///   안쪽으로 오지 않는다. 경계와 같은 거리면(원점 소수부가 맞아 반올림이 올라가면) 메시 시작에
///   놓인 첫 픽셀 중심이 잘린다. 그래서 메시 시작이 반올림 전 경계보다 뒤일 때만 다 보인다.
///   그 차이는 [`TEXT_CLIP_START_MARGIN_PX`] 이상이어야 한다. 호스트는 두 값에 같은 원점을
///   f32로 더하므로, 로컬에서 그보다 작은 차이(ppp가 1보다 한 f32 간격 작을 때의 4e-6 px 등)는
///   더한 뒤 사라져 두 값이 같은 반 픽셀에 놓일 수 있다. 오류 띠는 글자 클립 왼쪽을 글자 시작보다 한 물리
///   픽셀 바깥에 두므로([`error_line`]) 글리프가 글자 시작 왼쪽으로 나가지 않으면 이 조건을 만족한다.
/// - 오른쪽·아래: ppp가 2의 거듭제곱이고 반올림 전 클립 끝 × ppp가 정수 물리 픽셀이면, 이동과
///   반올림이 f32에서 정확하고 원점이 분수여도 호스트 scissor 끝이 그 경계와 반 픽셀 안에서
///   어긋나지 않아 반올림한 클립 경계와의 비교가 호스트와 맞는다. 호스트가 보내는 폭은 정수
///   물리 px이지만 여백(pt)에 ppp를 곱한 값은 ppp가 1보다 작으면 정수가 아닐 수 있어, 이 조건은
///   계산한 끝 값으로 본다. 그 밖에는 호스트의 이동과 반올림이 경계를 한 픽셀 옮길 수 있으므로
///   끝이 반올림한 클립 경계에서 한 픽셀 안이면 잘린 것으로 본다([`text_clip_slack_px`]).
fn text_fits_clip(ctx: &egui::Context, galley: &Galley, pos: Pos2, clip: Rect) -> bool {
    if clip.width() <= 0.0 || clip.height() <= 0.0 {
        return false;
    }
    let mesh = galley.mesh_bounds;
    if mesh.is_negative() {
        // 글리프가 없으면 잘릴 것도 없다.
        return true;
    }
    let ppp = ctx.pixels_per_point();
    let origin = if ctx.tessellation_options(|o| o.round_text_to_pixels) {
        pos.round_to_pixels(ppp)
    } else {
        pos
    };
    let mesh = mesh.translate(origin.to_vec2());
    let px = |v: f32| v * ppp;
    let clip_px = |v: f32| (v * ppp).round();
    let end_fits = |end: f32, edge: f32| {
        let slack = text_clip_slack_px(ppp, px(edge));
        let edge = clip_px(edge);
        if slack > 0.0 {
            edge - end > slack
        } else {
            end <= edge
        }
    };
    let start_fits = |start: f32, edge: f32| px(start) - px(edge) >= TEXT_CLIP_START_MARGIN_PX;
    start_fits(mesh.min.x, clip.min.x)
        && end_fits(px(mesh.max.x), clip.max.x)
        && start_fits(mesh.min.y, clip.min.y)
        && end_fits(px(mesh.max.y), clip.max.y)
}

/// 왼쪽·위에서 메시 시작이 반올림 전 클립 경계보다 이만큼(물리 px) 이상 뒤여야 다 보인다.
/// 호스트가 더하는 표면 원점은 창 안에 있고, 창 한 변은 GPU 텍스처 한도(흔히 16384 물리 px)를
/// 넘지 않는다. 그 크기에서 f32 간격은 1/512 px이고, 호스트의 이동(원점 ÷ ppp를 더한 뒤 ppp를
/// 곱함)은 그 간격 몇 개만큼 값을 옮긴다. 1/64 px는 그 간격의 8배라 이보다 큰 차이는 더한 뒤에도
/// 남는다. 차이가 이보다 작아 잘림으로 보는 경우에는 실제로 다 그려져도 툴팁이 붙을 뿐이다.
const TEXT_CLIP_START_MARGIN_PX: f32 = 1.0 / 64.0;

/// 오른쪽·아래 끝의 잘림 여유(물리 px). ppp가 2의 거듭제곱이고 반올림 전 클립 끝
/// `edge_px`가 정수 물리 픽셀이면 호스트와 같은 경계를 계산할 수 있어 0, 그 밖에는 1이다.
fn text_clip_slack_px(ppp: f32, edge_px: f32) -> f32 {
    let power_of_two = ppp.is_normal() && ppp > 0.0 && ppp.to_bits() & 0x007f_ffff == 0;
    if power_of_two && edge_px.fract() == 0.0 {
        0.0
    } else {
        1.0
    }
}

/// 구운 아이콘을 SDK 경로로 그리되, 길이가 stroke 폭보다 짧은 서브패스(점)는 그 중심에
/// 지름이 stroke 폭인 원으로 칠한다. 열린 polyline은 SVG의 round cap 없이 그려져
/// `h.01` 같은 점이 거의 칠해지지 않는다.
fn draw_baked_icon(
    painter: &egui::Painter,
    icon: &[&[[f32; 2]]],
    center: Pos2,
    size: f32,
    color: Color32,
) {
    let scale = size / 24.0;
    let width = 2.0 * scale;
    let origin = center - vec2(size * 0.5, size * 0.5);
    for sub in icon {
        let len: f32 = sub
            .windows(2)
            .map(|w| (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]))
            .sum::<f32>()
            * scale;
        if sub.len() >= 2 && len < width {
            let (mut lo, mut hi) = (sub[0], sub[0]);
            for p in sub.iter() {
                lo = [lo[0].min(p[0]), lo[1].min(p[1])];
                hi = [hi[0].max(p[0]), hi[1].max(p[1])];
            }
            let mid = origin + vec2((lo[0] + hi[0]) * 0.5 * scale, (lo[1] + hi[1]) * 0.5 * scale);
            painter.circle_filled(mid, width * 0.5, color);
        } else {
            baked_icon::draw(painter, std::slice::from_ref(sub), center, size, color);
        }
    }
}

/// 원격 스냅샷 응답을 기다리는 동안 표시한다.
fn loading(ui: &mut egui::Ui, theme: &Theme, tr: &Translator) {
    let h = ui.available_height().max(1.0);
    ui.allocate_ui_with_layout(
        vec2(ui.available_width(), h),
        Layout::centered_and_justified(egui::Direction::TopDown),
        |ui| {
            ui.label(
                egui::RichText::new(tr.t("git_viewer.loading"))
                    .size(theme.font_size_body.value())
                    .color(theme.text_muted().to_egui()),
            );
        },
    );
}

/// 키트 비-repo 안내: gitBranch 아이콘(30, 흐림)·제목·보조 문구를 space-sm 간격으로 쌓아 본문
/// 가운데에 놓는다. 묶음 높이를 같은 프레임에서 먼저 재고 위 여백을 둔다. 아이콘은 그리는 크기의
/// 정사각 상자로 센다.
fn nonrepo(ui: &mut egui::Ui, theme: &Theme, tr: &Translator) {
    let w = ui.available_width();
    let h = ui.available_height().max(1.0);
    let icon = zoomed(theme, NONREPO_ICON_SIZE);
    let gap = theme.spacing_sm.value();
    let title = centered_galley(
        ui,
        egui::RichText::new(tr.t("git_viewer.no_repo_title"))
            .size(theme.font_size_body.value())
            .strong()
            .color(theme.text_secondary().to_egui()),
        w,
    );
    let hint = centered_galley(
        ui,
        egui::RichText::new(tr.t("git_viewer.no_repo"))
            .size(zoomed(theme, NOTE_TEXT_SIZE))
            .color(theme.text_muted().to_egui()),
        w,
    );
    let group_h = icon + gap + title.size().y + gap + hint.size().y;
    let top = ((h - group_h) * 0.5).max(0.0);
    let ink = faded_icon_ink(theme.text_muted().to_egui(), theme.bg_panel().to_egui());
    ui.allocate_ui_with_layout(vec2(w, h), Layout::top_down(Align::Center), |ui| {
        ui.add_space(top);
        let (icon_rect, _) = ui.allocate_exact_size(vec2(icon, icon), Sense::hover());
        draw_baked_icon(
            ui.painter(),
            baked_icons::GIT_BRANCH,
            icon_rect.center(),
            icon,
            ink,
        );
        ui.add_space(gap);
        ui.label(title);
        ui.add_space(gap);
        ui.label(hint);
    });
}

/// 가운데 정렬 label과 같은 배치(폭 `width`에서 줄바꿈, 가운데 맞춤)로 글자를 미리 잰다.
fn centered_galley(ui: &egui::Ui, text: egui::RichText, width: f32) -> std::sync::Arc<Galley> {
    let job = egui::WidgetText::from(text).into_layout_job(
        ui.style(),
        egui::FontSelection::Default,
        ui.text_valign(),
    );
    let mut job = std::sync::Arc::unwrap_or_clone(job);
    job.wrap.max_width = width;
    job.halign = Align::Center;
    job.justify = false;
    ui.fonts_mut(|f| f.layout_job(job))
}

/// 키트 아이콘 `opacity: 0.5`를 잉크 `ink`에 적용한 색. CSS는 아이콘 묶음을 한 번에 합성하므로
/// 획이 겹친 자리도 진해지지 않는다. 바탕 `panel`이 불투명하면 그 위에 반 투명도로 합성한 불투명
/// 색 하나로 그려 같은 결과를 낸다. 바탕이 반투명이면 바탕이 비치도록 잉크 알파만 반으로 줄인다.
fn faded_icon_ink(ink: Color32, panel: Color32) -> Color32 {
    if panel.a() == 255 {
        let [r, g, b, a] = ink.to_srgba_unmultiplied();
        let k = 0.5 * f32::from(a) / 255.0;
        let mix = |i: u8, p: u8| (f32::from(p) + (f32::from(i) - f32::from(p)) * k).round() as u8;
        Color32::from_rgb(mix(r, panel.r()), mix(g, panel.g()), mix(b, panel.b()))
    } else {
        ink.gamma_multiply(0.5)
    }
}

fn body(
    ui: &mut egui::Ui,
    theme: &Theme,
    state: &mut ViewerState,
    tr: &Translator,
    zone: &TimeZone,
) {
    let avail = ui.available_rect_before_wrap();
    let rail_rect = Rect::from_min_size(avail.min, vec2(RAIL_W, avail.height()));
    let right_rect = Rect::from_min_max(egui::pos2(avail.min.x + RAIL_W, avail.min.y), avail.max);

    ui.painter().vline(
        avail.min.x + RAIL_W,
        rail_rect.y_range(),
        Stroke::new(
            theme.border_width.value(),
            theme.separator.to_egui_premultiplied(),
        ),
    );

    draw_rail(ui, theme, state, tr, rail_rect);
    draw_right(ui, theme, state, tr, zone, right_rect);
    ui.allocate_rect(avail, Sense::hover());
}

fn draw_rail(
    ui: &mut egui::Ui,
    theme: &Theme,
    state: &mut ViewerState,
    tr: &Translator,
    area: Rect,
) {
    let mut pane = ui.new_child(
        UiBuilder::new()
            .max_rect(area)
            .layout(Layout::top_down(Align::Min)),
    );
    pane.spacing_mut().item_spacing = vec2(0.0, 0.0);
    pane_head(
        &mut pane,
        theme,
        &format!(
            "{} ({})",
            tr.t("git_viewer.worktrees_heading"),
            state.worktrees.len()
        ),
    );
    if state.worktrees.is_empty() {
        empty_line(&mut pane, theme, tr.t("git_viewer.no_worktrees"));
        return;
    }
    let mut clicked: Option<usize> = None;
    // 보이는 행만 그리되 인덱스는 전체 목록 기준으로 전달한다.
    egui::ScrollArea::vertical()
        .id_salt("gv_rail")
        .auto_shrink([false, false])
        .scroll_source(egui::scroll_area::ScrollSource {
            drag: egui::scroll_area::DragScroll::Never,
            ..Default::default()
        })
        .show_rows(
            &mut pane,
            wt_row_h(theme),
            state.worktrees.len(),
            |ui, row_range| {
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                for idx in row_range {
                    let Some(wt) = state.worktrees.get(idx) else {
                        continue;
                    };
                    let selected = idx == state.active_worktree;
                    if ui
                        .push_id(idx, |ui| wt_row(ui, theme, tr, wt, selected))
                        .inner
                    {
                        clicked = Some(idx);
                    }
                }
            },
        );
    // 오른쪽 내용을 그리기 전에 선택한 워크트리를 반영한다.
    if let Some(idx) = clicked {
        state.select_worktree(idx);
    }
}

/// 모든 워크트리 행에 같은 높이를 사용해야 show_rows가 올바른 행을 고른다.
fn wt_row_h(theme: &Theme) -> f32 {
    let pad_y = theme.spacing_sm.value();
    let line_gap = theme.spacing_xs.value();
    let l1_h = theme.font_size_term_sm.value() + 4.0;
    let l2_h = theme.font_size_caption.value() + 4.0;
    pad_y * 2.0 + l1_h + line_gap + l2_h
}

/// 첫 줄은 이름·타입, 둘째 줄은 짧은 커밋 ID·상태를 표시한다.
fn wt_row(
    ui: &mut egui::Ui,
    theme: &Theme,
    tr: &Translator,
    wt: &WorktreeEntry,
    selected: bool,
) -> bool {
    let full_w = ui.available_width();
    let pad_x = theme.spacing_md.value();
    let pad_y = theme.spacing_sm.value();
    let line_gap = theme.spacing_xs.value();
    let l1_h = theme.font_size_term_sm.value() + 4.0;
    let l2_h = theme.font_size_caption.value() + 4.0;
    let h = wt_row_h(theme);
    let (rect, resp) = ui.allocate_exact_size(vec2(full_w, h), Sense::click());

    let state = RowState::from_response(selected, &resp);
    state.paint_fill(ui.painter(), rect, 0.0, theme);

    let name_color = if !wt.is_valid {
        state.meta(theme, RowParent::Mantle)
    } else {
        state.label(theme, RowParent::Mantle, theme.text_secondary())
    };

    let l1 = Rect::from_min_size(
        egui::pos2(rect.left() + pad_x, rect.top() + pad_y),
        vec2(full_w - pad_x * 2.0, l1_h),
    );
    let (type_key, type_variant) = if wt.is_main {
        ("git_viewer.wt_main", TagVariant::Info)
    } else {
        ("git_viewer.wt_linked", TagVariant::Default)
    };
    let mut t1 = ui.new_child(
        UiBuilder::new()
            .max_rect(l1)
            .layout(Layout::right_to_left(Align::Center)),
    );
    let type_resp = tag(&mut t1, theme, tr.t(type_key), type_variant, false);
    let name_right = type_resp.rect.left() - theme.spacing_sm.value();
    let name_clip = Rect::from_min_max(l1.min, egui::pos2(name_right, l1.max.y));
    ui.painter().with_clip_rect(name_clip).text(
        egui::pos2(l1.left(), l1.center().y),
        Align2::LEFT_CENTER,
        &wt.name,
        mono(theme.font_size_term_sm.value()),
        name_color.to_egui(),
    );

    let l2 = Rect::from_min_size(
        egui::pos2(rect.left() + pad_x, l1.max.y + line_gap),
        vec2(full_w - pad_x * 2.0, l2_h),
    );
    if let Some((label_key, variant)) = wt_state_pill(wt) {
        let mut t2 = ui.new_child(
            UiBuilder::new()
                .max_rect(l2)
                .layout(Layout::right_to_left(Align::Center)),
        );
        let resp = tag(&mut t2, theme, tr.t(label_key), variant, true);
        // 잠금·무효 상태의 이유를 툴팁으로 보여 준다.
        if let Some(reason) = &wt.lock_reason
            && !reason.is_empty()
        {
            resp.on_hover_text(reason);
        }
    }
    if let Some(oid) = &wt.oid {
        ui.painter().text(
            egui::pos2(l2.left(), l2.center().y),
            Align2::LEFT_CENTER,
            oid,
            mono(theme.font_size_caption.value()),
            if selected {
                state.meta(theme, RowParent::Mantle)
            } else {
                theme.accent_info_raised()
            }
            .to_egui(),
        );
    }

    if selected {
        ui.painter().rect_filled(
            Rect::from_min_size(
                rect.min,
                vec2(theme.listctrl_selected_bar_width().value(), rect.height()),
            ),
            0.0,
            theme.accent_primary_on_active().to_egui(),
        );
    }
    bottom_separator(ui, theme, rect);
    resp.clicked() && wt.is_valid
}

/// 워크트리 상태 태그. 무효·잠김·현재 위치 순으로 우선한다.
fn wt_state_pill(wt: &WorktreeEntry) -> Option<(&'static str, TagVariant)> {
    if !wt.is_valid {
        Some(("git_viewer.wt_invalid", TagVariant::Danger))
    } else if wt.locked {
        Some(("git_viewer.wt_locked", TagVariant::Warning))
    } else if wt.is_current {
        Some(("git_viewer.wt_current", TagVariant::Success))
    } else {
        None
    }
}

fn draw_right(
    ui: &mut egui::Ui,
    theme: &Theme,
    state: &mut ViewerState,
    tr: &Translator,
    zone: &TimeZone,
    area: Rect,
) {
    let half = (area.height() * 0.5).round();
    let top = Rect::from_min_size(area.min, vec2(area.width(), half));
    let bottom = Rect::from_min_max(egui::pos2(area.left(), area.top() + half), area.max);

    ui.painter().hline(
        area.x_range(),
        area.top() + half,
        Stroke::new(
            theme.border_width.value(),
            theme.separator.to_egui_premultiplied(),
        ),
    );

    draw_changes(ui, theme, state, tr, top);
    draw_bottom(ui, theme, state, tr, zone, bottom);
}

fn draw_changes(
    ui: &mut egui::Ui,
    theme: &Theme,
    state: &mut ViewerState,
    tr: &Translator,
    area: Rect,
) {
    let mut pane = ui.new_child(
        UiBuilder::new()
            .max_rect(area)
            .layout(Layout::top_down(Align::Min)),
    );
    pane.spacing_mut().item_spacing = vec2(0.0, 0.0);
    pane_head(
        &mut pane,
        theme,
        &format!(
            "{} ({})",
            tr.t("git_viewer.status_heading"),
            state.status_entries.len()
        ),
    );
    if state.status_entries.is_empty() {
        empty_line(&mut pane, theme, tr.t("git_viewer.no_changes"));
        return;
    }
    let mut clicked: Option<usize> = None;
    // 화면에 보이는 행의 전체 목록 인덱스로 diff를 연다.
    egui::ScrollArea::vertical()
        .id_salt("gv_changes")
        .auto_shrink([false, false])
        .scroll_source(egui::scroll_area::ScrollSource {
            drag: egui::scroll_area::DragScroll::Never,
            ..Default::default()
        })
        .show_rows(
            &mut pane,
            CH_ROW_H,
            state.status_entries.len(),
            |ui, row_range| {
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                for idx in row_range {
                    let Some(entry) = state.status_entries.get(idx) else {
                        continue;
                    };
                    let selected = state.selected_file == Some(idx);
                    if ui
                        .push_id(idx, |ui| ch_row(ui, theme, entry, selected))
                        .inner
                    {
                        clicked = Some(idx);
                    }
                }
            },
        );
    if let Some(idx) = clicked {
        state.load_diff(idx);
    }
}

/// 상태 태그와 파일 경로를 그린다.
fn ch_row(ui: &mut egui::Ui, theme: &Theme, entry: &StatusEntry, selected: bool) -> bool {
    let full_w = ui.available_width();
    let pad_x = theme.spacing_md.value();
    let (rect, resp) = ui.allocate_exact_size(vec2(full_w, CH_ROW_H), Sense::click());
    let state = RowState::from_response(selected, &resp);
    state.paint_fill(ui.painter(), rect, 0.0, theme);

    let (glyph, variant) = status_pill(entry.status);
    let content = Rect::from_min_size(
        egui::pos2(rect.left() + pad_x, rect.top()),
        vec2(full_w - pad_x * 2.0, CH_ROW_H),
    );
    let mut cui = ui.new_child(
        UiBuilder::new()
            .max_rect(content)
            .layout(Layout::left_to_right(Align::Center)),
    );
    cui.spacing_mut().item_spacing.x = theme.spacing_sm.value();
    cui.allocate_ui_with_layout(
        vec2(STATUS_BADGE_W, CH_ROW_H),
        Layout::left_to_right(Align::Center),
        |ui| {
            tag_mono(ui, theme, glyph, variant, false);
        },
    );
    let (dir, file) = split_path(&entry.path);
    let path_clip = Rect::from_min_max(
        egui::pos2(cui.cursor().left(), rect.top()),
        egui::pos2(content.right(), rect.bottom()),
    );
    let p = ui.painter().with_clip_rect(path_clip);
    let cy = rect.center().y;
    let mut x = cui.cursor().left();
    let (dir_fg, file_fg) = if selected {
        let ink = state.meta(theme, RowParent::Mantle).to_egui();
        (ink, ink)
    } else {
        (
            state.meta(theme, RowParent::Mantle).to_egui(),
            theme.text_primary().to_egui(),
        )
    };
    if !dir.is_empty() {
        let g = p.layout_no_wrap(dir, mono(theme.font_size_term_sm.value()), dir_fg);
        p.galley(egui::pos2(x, cy - g.rect.height() * 0.5), g.clone(), dir_fg);
        x += g.rect.width();
    }
    let gf = p.layout_no_wrap(file, mono(theme.font_size_term_sm.value()), file_fg);
    p.galley(egui::pos2(x, cy - gf.rect.height() * 0.5), gf, file_fg);

    if selected {
        ui.painter().rect_filled(
            Rect::from_min_size(
                rect.min,
                vec2(theme.listctrl_selected_bar_width().value(), rect.height()),
            ),
            0.0,
            theme.accent_primary_on_active().to_egui(),
        );
    }
    resp.clicked()
}

fn draw_bottom(
    ui: &mut egui::Ui,
    theme: &Theme,
    state: &mut ViewerState,
    tr: &Translator,
    zone: &TimeZone,
    area: Rect,
) {
    // 뒤로 가기를 먼저 처리해 같은 프레임에 커밋 목록으로 돌아간다.
    let showing_diff = state.selected_file.is_some() && state.diff_content.is_some();
    let toolbar_h = if showing_diff {
        theme.git_toolbar_height().value()
    } else {
        0.0
    };
    if showing_diff {
        let toolbar = Rect::from_min_size(area.min, vec2(area.width(), toolbar_h));
        if diff_toolbar(ui, theme, tr, toolbar, state.diff_content.as_ref()) {
            state.close_diff();
        }
    }
    let content = Rect::from_min_max(egui::pos2(area.left(), area.top() + toolbar_h), area.max);
    if state.selected_file.is_some()
        && let Some(diff) = state.diff_content.as_ref()
    {
        draw_diff(ui, theme, tr, diff, &mut state.diff_width, content);
    } else {
        draw_commits(ui, theme, tr, zone, &state.log_entries, content);
    }
}

fn draw_commits(
    ui: &mut egui::Ui,
    theme: &Theme,
    tr: &Translator,
    zone: &TimeZone,
    log: &[LogEntry],
    area: Rect,
) {
    let mut pane = ui.new_child(
        UiBuilder::new()
            .max_rect(area)
            .layout(Layout::top_down(Align::Min)),
    );
    pane.spacing_mut().item_spacing = vec2(0.0, 0.0);
    pane_head(
        &mut pane,
        theme,
        &format!("{} ({})", tr.t("git_viewer.log_heading"), log.len()),
    );
    if log.is_empty() {
        empty_line(&mut pane, theme, tr.t("git_viewer.no_commits"));
        return;
    }
    // 보이는 커밋 행만 그린다.
    egui::ScrollArea::vertical()
        .id_salt("gv_commits")
        .auto_shrink([false, false])
        .scroll_source(egui::scroll_area::ScrollSource {
            drag: egui::scroll_area::DragScroll::Never,
            ..Default::default()
        })
        .show_rows(&mut pane, CM_ROW_H, log.len(), |ui, row_range| {
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
            for idx in row_range {
                let Some(entry) = log.get(idx) else {
                    continue;
                };
                ui.push_id(idx, |ui| cm_row(ui, theme, tr, zone, entry));
            }
        });
}

/// 비어 있는 커밋 제목은 플러그인의 언어로 안내한다. Git 데이터 자체는 번역하지 않는다.
fn summary_text<'a>(tr: &'a Translator, entry: &'a LogEntry) -> &'a str {
    if entry.summary.is_empty() {
        tr.t("git_viewer.no_message")
    } else {
        &entry.summary
    }
}

/// 비어 있는 작성자 이름을 번역 문구로 대체한다.
fn author_text<'a>(tr: &'a Translator, entry: &'a LogEntry) -> &'a str {
    if entry.author.is_empty() {
        tr.t("git_viewer.unknown_author")
    } else {
        &entry.author
    }
}

/// 커밋 ID·참조 태그·제목·작성자·시각을 그린다. 시각이 잘리면 행 hover 툴팁으로 전체를 보인다.
fn cm_row(ui: &mut egui::Ui, theme: &Theme, tr: &Translator, zone: &TimeZone, entry: &LogEntry) {
    let full_w = ui.available_width();
    let pad_x = theme.spacing_md.value();
    let (rect, resp) = ui.allocate_exact_size(vec2(full_w, CM_ROW_H), Sense::hover());
    if resp.hovered() {
        ui.painter()
            .rect_filled(rect, 0.0, theme.overlay_hover().to_egui_premultiplied());
    }
    let content = Rect::from_min_size(
        egui::pos2(rect.left() + pad_x, rect.top()),
        vec2(full_w - pad_x * 2.0, CM_ROW_H),
    );
    let gap = theme.spacing_sm.value();

    // 작성자 영역이 커밋 ID를 가리지 않도록 ID 너비를 먼저 구한다.
    let oid_w = ui
        .painter()
        .layout_no_wrap(
            entry.oid_short.clone(),
            mono(theme.font_size_caption.value()),
            Color32::PLACEHOLDER,
        )
        .rect
        .width();
    let right_clip_left = content.left() + oid_w + gap;

    // 긴 작성자 이름을 자르되 스크롤 영역 밖으로 그리지 않도록 부모 clip과 교차한다.
    let mut right = ui.new_child(
        UiBuilder::new()
            .max_rect(content)
            .layout(Layout::right_to_left(Align::Center)),
    );
    let right_clip = Rect::from_min_max(
        egui::pos2(right_clip_left, rect.top()),
        egui::pos2(content.right(), rect.bottom()),
    );
    right.shrink_clip_rect(right_clip);
    right.spacing_mut().item_spacing.x = gap;
    let time = commit_time_text(entry, zone);
    let mut time_cut = false;
    if !time.is_empty() {
        let ink = theme.text_muted().to_egui();
        // 시각은 오른쪽 끝에 맞추므로 왼쪽에서만 잘린다. 클립 오른쪽은 행의 빈 여백까지 두어,
        // 클립 끝에 붙은 글자를 잘림으로 보는 분수 배율에서도 다 보이는 시각에 툴팁이 붙지 않게 한다.
        let time_clip = Rect::from_min_max(right_clip.min, rect.max);
        let painter = ui
            .painter()
            .with_clip_rect(time_clip.intersect(ui.clip_rect()));
        let galley =
            painter.layout_no_wrap(time.clone(), mono(theme.font_size_caption.value()), ink);
        let (time_rect, _) = right.allocate_exact_size(galley.size(), Sense::hover());
        time_cut = !text_fits_clip(ui.ctx(), &galley, time_rect.min, painter.clip_rect());
        painter.galley(time_rect.min, galley, ink);
    }
    right.label(
        egui::RichText::new(author_text(tr, entry))
            .size(theme.font_size_term_sm.value())
            .color(theme.text_muted().to_egui()),
    );
    // 논리적 전체 너비 대신 실제로 보이는 작성자 영역을 태그 배치의 경계로 쓴다.
    let right_start = right.min_rect().left().max(right_clip_left);

    // 남은 너비만큼 참조 태그를 표시하고 나머지 개수는 +N으로 줄인다.
    let mut left = ui.new_child(
        UiBuilder::new()
            .max_rect(content)
            .layout(Layout::left_to_right(Align::Center)),
    );
    left.spacing_mut().item_spacing.x = gap;
    let oid = left.label(
        egui::RichText::new(&entry.oid_short)
            .font(mono(theme.font_size_caption.value()))
            .color(theme.accent_info_raised().to_egui()),
    );
    if time_cut {
        // 선택할 수 있는 ID 글자 위에서는 egui가 아래의 행을 hover로 치지 않으므로 둘 다에 붙인다.
        oid.on_hover_text(time.as_str());
        resp.on_hover_text(time);
    }
    let pill_limit = (right_start - gap).max(left.min_rect().right());
    let mut cursor_x = left.min_rect().right();
    let mut shown = 0usize;
    for r in &entry.refs {
        let remaining_after = entry.refs.len() - shown - 1;
        // 이 pill을 그린 뒤에도 남는 게 있으면 "+N" pill 자리를 반드시 남겨둔다.
        let reserve = if remaining_after > 0 {
            gap + tag_mono_width(&left, theme, &format!("+{remaining_after}"))
        } else {
            0.0
        };
        let w = tag_mono_width(&left, theme, r);
        if cursor_x + gap + w + reserve > pill_limit {
            break;
        }
        tag_mono(&mut left, theme, r, TagVariant::Info, false);
        cursor_x += gap + w;
        shown += 1;
    }
    if shown < entry.refs.len() {
        let remaining = entry.refs.len() - shown;
        tag_mono(
            &mut left,
            theme,
            &format!("+{remaining}"),
            TagVariant::Info,
            false,
        );
    }
    let left_end = left.min_rect().right();

    // summary — 가운데 남는 폭에 clip(truncate).
    let sx = left_end + gap;
    let clip = Rect::from_min_max(
        egui::pos2(sx, rect.top()),
        egui::pos2((right_start - gap).max(sx), rect.bottom()),
    );
    ui.painter().with_clip_rect(clip).text(
        egui::pos2(sx, rect.center().y),
        Align2::LEFT_CENTER,
        summary_text(tr, entry),
        prop(theme.font_size_body.value()),
        theme.text_primary().to_egui(),
    );
}

/// 섹션 헤더와 아래 구분선을 그린다.
fn pane_head(ui: &mut egui::Ui, theme: &Theme, text: &str) {
    let full_w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(vec2(full_w, SECTION_H), Sense::hover());
    ui.painter()
        .rect_filled(rect, 0.0, theme.bg_sidebar().to_egui());
    bottom_separator(ui, theme, rect);
    ui.painter().text(
        egui::pos2(rect.left() + theme.spacing_md.value(), rect.center().y),
        Align2::LEFT_CENTER,
        text.to_uppercase(),
        tasty_ui_widgets::label_font(theme.font_size_micro.value()),
        theme.text_muted().to_egui(),
    );
}

/// 비어 있는 목록의 안내를 중앙에 표시한다.
fn empty_line(ui: &mut egui::Ui, theme: &Theme, text: &str) {
    let full_w = ui.available_width();
    let h = ui
        .available_height()
        .max(theme.item_height_interactive.value());
    let (rect, _) = ui.allocate_exact_size(vec2(full_w, h), Sense::hover());
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        text,
        prop(theme.font_size_term_sm.value()),
        theme.text_muted().to_egui(),
    );
}

/// rect 하단에 1px separator.
fn bottom_separator(ui: &mut egui::Ui, theme: &Theme, rect: Rect) {
    ui.painter().hline(
        rect.x_range(),
        rect.bottom() - theme.border_width.value() * 0.5,
        Stroke::new(
            theme.border_width.value(),
            theme.separator.to_egui_premultiplied(),
        ),
    );
}

/// 경로를 (dir, file) 로 분리 — 마지막 `/` 기준. dir 은 trailing `/` 포함.
fn split_path(path: &str) -> (String, String) {
    match path.rfind('/') {
        Some(i) => (path[..=i].to_string(), path[i + 1..].to_string()),
        None => (String::new(), path.to_string()),
    }
}

/// status → (표시 글리프, Tag variant). (jsx `ST` 매핑)
fn status_pill(s: FileStatus) -> (&'static str, TagVariant) {
    match s {
        FileStatus::Modified => ("M", TagVariant::Warning),
        FileStatus::Added => ("A", TagVariant::Success),
        FileStatus::Deleted => ("D", TagVariant::Danger),
        FileStatus::Renamed => ("R", TagVariant::Accent),
        FileStatus::Untracked => ("?", TagVariant::Default),
        FileStatus::Conflicted => ("U", TagVariant::Danger),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::epaint::{ClippedShape, ColorMode, PathShape, Stroke as PaintStroke};
    use egui::{Event, LayerId, Order, Pos2, Shape};

    mod tooltip_clock;

    fn entry(summary: &str, author: &str) -> LogEntry {
        LogEntry {
            unix_secs: None,
            offset_minutes: None,
            oid_short: "0123abc".to_string(),
            summary: summary.to_string(),
            author: author.to_string(),
            time: String::new(),
            refs: Vec::new(),
        }
    }

    /// 배포하는 언어 파일. 컴파일할 때 박아 두므로 시험이 도는 동안 소스 폴더를 다시 읽지 않는다.
    const LANG_FILES: [(&str, &str); 4] = [
        ("en", include_str!("../lang/en.toml")),
        ("ko", include_str!("../lang/ko.toml")),
        ("ja", include_str!("../lang/ja.toml")),
        ("zh-Hans", include_str!("../lang/zh-Hans.toml")),
    ];

    /// 시험마다 자기 임시 폴더에 언어 파일을 펼쳐 읽는다. `Translator::load`는 읽지 못한 파일을
    /// 조용히 건너뛰어 키를 그대로 돌려주므로, 실행 중 소스의 `lang/`이 잠시 안 보이면 번역 시험이
    /// 키 누락처럼 실패했다. 펼치기 실패는 그 자리에서 드러낸다.
    fn translator(locale: &str) -> Translator {
        assert!(
            LANG_FILES.iter().any(|(code, _)| *code == locale),
            "{locale}: 시험용 언어 파일 목록에 없음"
        );
        let dir = tempfile::tempdir().expect("언어 파일 임시 폴더");
        for (code, text) in LANG_FILES {
            std::fs::write(dir.path().join(format!("{code}.toml")), text).expect("언어 파일 쓰기");
        }
        Translator::load(dir.path(), locale)
    }

    /// 빈 값은 번역 문구로 대체하고 값이 있으면 그대로 표시한다.
    #[test]
    fn empty_summary_and_author_fall_back_to_lang_keys() {
        let tr = translator("en");
        let e = entry("", "");
        assert_eq!(summary_text(&tr, &e), "(no message)");
        assert_eq!(author_text(&tr, &e), "(unknown)");
        let e = entry("feat: x", "alice");
        assert_eq!(summary_text(&tr, &e), "feat: x");
        assert_eq!(author_text(&tr, &e), "alice");
    }

    /// 받은 언어 설정에 따라 빈 값 안내를 번역해야 한다.
    #[test]
    fn fallback_follows_plugin_locale() {
        let e = entry("", "");
        for locale in tasty_i18n::BUILTIN_CODES
            .iter()
            .filter(|code| **code != "en")
        {
            let tr = translator(locale);
            let summary = summary_text(&tr, &e);
            let author = author_text(&tr, &e);
            assert_ne!(summary, "(no message)", "{locale}: summary 가 번역돼야 함");
            assert_ne!(author, "(unknown)", "{locale}: author 가 번역돼야 함");
            assert_ne!(summary, "git_viewer.no_message", "{locale}: 키 누락");
            assert_ne!(author, "git_viewer.unknown_author", "{locale}: 키 누락");
        }
    }

    fn mocha() -> Theme {
        Theme::with_colors_and_zoom(tasty_themes::mocha_fallback_colors(), false, 1.0)
    }

    /// 내장 Latte와 팔레트·밝기 분기가 같은 테마.
    fn latte() -> Theme {
        let file =
            tasty_themes::ThemeFile::parse(tasty_themes::LATTE_TOML_TEXT).expect("latte.toml");
        let (partial, is_light) = file.to_partial();
        let mut colors = tasty_themes::mocha_fallback_colors();
        colors.apply_partial(&partial);
        Theme::with_colors(colors, is_light.unwrap_or(true))
    }

    /// 오류 띠는 패널 바탕 위에 danger tint를 한 겹 칠하고 글자는 danger -raised 잉크로 그린다.
    /// 팝업과 같은 `bg_panel` 프레임 안에서 그린다. Mocha는 기본 accent와 -raised가 같아
    /// 잉크 판별은 Latte가 맡는다. 오류 문자열은 글자 클립 안에 드는 짧은 값이다.
    #[test]
    fn error_band_paints_the_danger_tint_and_raised_ink() {
        const ERR: &str = "bad index";
        let l = latte();
        assert_ne!(l.accent_danger(), l.accent_danger_raised());
        let ctx = paint_probe::probe_context();
        for (name, theme) in [("mocha", mocha()), ("latte", l)] {
            let panel = theme.bg_panel().to_egui();
            assert_eq!(panel.a(), 255, "{name}: 패널 바탕은 불투명하다");
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 600.0))),
                ..Default::default()
            };
            let mut out = ctx.run_pass(input, |ctx| {
                let frame = egui::Frame::new()
                    .fill(panel)
                    .inner_margin(egui::Margin::ZERO);
                ctx.root_ui(|root_ui| {
                    egui::CentralPanel::default()
                        .frame(frame)
                        .show(root_ui, |ui| {
                            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                            error_line(ui, &theme, ERR);
                        })
                });
            });
            out.textures_delta.clear();
            let painted = paint_probe::collect(&ctx, &out);
            let text = painted.text(name, ERR);
            let msg = format!("{name}: 오류 띠");
            let tint = theme.tint_danger_bg().to_egui();
            painted.assert_stack(&msg, text.rect, &[panel, tint]);
            painted.assert_rect_fill(&msg, text.rect, panel, Some(tint));
            paint_probe::assert_glyph_ink(&msg, text, theme.accent_danger_raised().to_egui());
        }
    }

    /// 배율별 독립 기대값(키트 값 × UI 배율, 계획의 배율 표). 제품 상수·접근자에서 만들지 않는다.
    struct Zoom {
        z: f32,
        pad: f32,
        icon: f32,
        gap: f32,
        text: f32,
        /// 띠 왼쪽에서 글자 원점까지(여백 + 아이콘 + 간격).
        start: f32,
        h: f32,
    }

    const ZOOMS: [Zoom; 3] = [
        Zoom {
            z: 0.85,
            pad: 12.0,
            icon: 12.0,
            gap: 7.0,
            text: 10.0,
            start: 31.0,
            h: 28.0,
        },
        Zoom {
            z: 1.0,
            pad: 14.0,
            icon: 14.0,
            gap: 8.0,
            text: 12.0,
            start: 36.0,
            h: 33.0,
        },
        Zoom {
            z: 1.2,
            pad: 17.0,
            icon: 17.0,
            gap: 10.0,
            text: 14.0,
            start: 44.0,
            h: 40.0,
        },
    ];

    /// 테마별 띠 잉크(accent-danger-raised)와 Latte 기본 accent-danger.
    const MOCHA_INK: Color32 = Color32::from_rgb(0xf3, 0x8b, 0xa8);
    const LATTE_INK: Color32 = Color32::from_rgb(0x9c, 0x29, 0x4c);
    const LATTE_DANGER: Color32 = Color32::from_rgb(0xd2, 0x0f, 0x39);

    /// Mocha·Latte를 배율 `z`로 만든다. (이름, 테마, 기대 잉크)
    fn themes_at(z: f32) -> [(&'static str, Theme, Color32); 2] {
        let mocha = Theme::with_colors_and_zoom(tasty_themes::mocha_fallback_colors(), false, z);
        let file =
            tasty_themes::ThemeFile::parse(tasty_themes::LATTE_TOML_TEXT).expect("latte.toml");
        let (partial, is_light) = file.to_partial();
        let mut colors = tasty_themes::mocha_fallback_colors();
        colors.apply_partial(&partial);
        let latte = Theme::with_colors_and_zoom(colors, is_light.unwrap_or(true), z);
        [("mocha", mocha, MOCHA_INK), ("latte", latte, LATTE_INK)]
    }

    /// 접근자 값은 전제로만 본다.
    fn assert_theme_premise(msg: &str, theme: &Theme, zz: &Zoom, ink: Color32) {
        assert_eq!(theme.ui_zoom, zz.z, "{msg}: ui_zoom");
        assert_eq!(
            theme.icon_glyph_size_sm.value(),
            zz.icon,
            "{msg}: icon_glyph_size_sm"
        );
        assert_eq!(theme.spacing_sm.value(), zz.gap, "{msg}: spacing_sm");
        assert_eq!(
            theme.accent_danger_raised().to_egui(),
            ink,
            "{msg}: accent_danger_raised"
        );
        if ink == LATTE_INK {
            assert_eq!(
                theme.accent_danger().to_egui(),
                LATTE_DANGER,
                "{msg}: accent_danger"
            );
        }
    }

    /// 헤더·context strip·안내 시험의 배율별 독립 기대값(계획의 배율 표). 여백·보조 글자·간격은
    /// [`ZOOMS`]를 같이 쓰고, 여기에는 헤더 높이와 옛 값 전제만 둔다.
    struct Edge {
        z: f32,
        /// 헤더 높이(세로 여백 × 2 + Sm 컨트롤 높이).
        header_h: f32,
        /// 옛 좌우 여백(`spacing_md`).
        old_pad: f32,
        /// 옛 보조 문구 크기(`font_size_caption`).
        old_note: f32,
        /// 옛 already-open 간격에 더하던 `spacing_xs`.
        old_xs: f32,
    }

    const EDGES: [Edge; 3] = [
        Edge {
            z: 0.85,
            header_h: 40.0,
            old_pad: 10.0,
            old_note: 9.0,
            old_xs: 3.0,
        },
        Edge {
            z: 1.0,
            header_h: 48.0,
            old_pad: 12.0,
            old_note: 11.0,
            old_xs: 4.0,
        },
        Edge {
            z: 1.2,
            header_h: 57.0,
            old_pad: 14.0,
            old_note: 13.0,
            old_xs: 5.0,
        },
    ];

    /// 팝업 시험 화면 폭과 context strip 높이(jsx `height: 30`).
    const SCREEN_W: f32 = 960.0;
    const STRIP_H: f32 = 30.0;

    /// 옛 값과 Theme 접근자가 맞고, 옛 값이 새 기대와 다르다(전제).
    fn assert_edge_premise(msg: &str, theme: &Theme, zz: &Zoom, e: &Edge) {
        assert_eq!(e.z, zz.z, "{msg}: 배율 표 짝");
        assert_eq!(theme.spacing_md.value(), e.old_pad, "{msg}: spacing_md");
        assert_eq!(
            theme.spacing_md.value() * 2.0 + ControlSize::Sm.height(theme),
            e.header_h,
            "{msg}: 헤더 높이"
        );
        assert_eq!(
            theme.font_size_caption.value(),
            e.old_note,
            "{msg}: font_size_caption"
        );
        assert_eq!(theme.spacing_xs.value(), e.old_xs, "{msg}: spacing_xs");
        let base = egui::style::Spacing::default().item_spacing.y;
        assert_ne!(e.old_pad, zz.pad, "{msg}: 옛 여백과 새 여백");
        assert_ne!(e.old_note, zz.text, "{msg}: 옛 보조 크기와 새 크기");
        assert_ne!(base + e.old_xs, zz.gap, "{msg}: 옛 간격과 새 간격");
    }

    /// 팝업 한 프레임의 입력: 화면 `width × 640`, ppp 1, 시간 0.
    fn screen_input(width: f32) -> egui::RawInput {
        let mut input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 640.0))),
            time: Some(0.0),
            ..Default::default()
        };
        input
            .viewports
            .entry(input.viewport_id)
            .or_default()
            .native_pixels_per_point = Some(1.0);
        input
    }

    /// 실제 진입점 [`draw`]를 한 프레임 돈다.
    fn popup_frame(
        ctx: &egui::Context,
        theme: &Theme,
        state: &mut ViewerState,
        tr: &Translator,
        width: f32,
    ) -> egui::FullOutput {
        {
            let mut output = ctx.run_pass(screen_input(width), |ctx| draw(ctx, theme, state, tr));
            output.textures_delta.clear();
            output
        }
    }

    /// [`commit_frame`]의 결과. `tooltip`은 툴팁 층의 도형이다.
    struct CommitFrame {
        out: egui::FullOutput,
        tooltip: Vec<ClippedShape>,
    }

    /// 커밋 시각의 시간대를 `zone`으로 고정해 팝업 한 프레임을 `ppp`로 돈다.
    fn commit_frame(
        ctx: &egui::Context,
        state: &mut ViewerState,
        zone: &TimeZone,
        (width, ppp): (f32, f32),
        events: Vec<Event>,
        time: f64,
    ) -> CommitFrame {
        let mut input = screen_input(width);
        input.time = Some(time);
        input.events = events;
        input
            .viewports
            .entry(input.viewport_id)
            .or_default()
            .native_pixels_per_point = Some(ppp);
        let tr = translator("en");
        let mut tooltip = Vec::new();
        let mut out = ctx.run_pass(input, |ctx| {
            draw_in_zone(ctx, &mocha(), state, &tr, zone);
            let layers: Vec<LayerId> = ctx.memory(|m| {
                m.layer_ids()
                    .filter(|l| l.order == Order::Tooltip)
                    .collect()
            });
            tooltip = ctx.graphics(|g| {
                layers
                    .iter()
                    .filter_map(|l| g.get(*l))
                    .flat_map(|list| list.all_entries().cloned())
                    .collect()
            });
        });
        out.textures_delta.clear();
        CommitFrame { out, tooltip }
    }

    /// 커밋 행을 찾는 ID. `repo_state`의 워크트리 `oid`와 달라야 화면에 하나만 나온다.
    const COMMIT_ROW_OID: &str = "c0ffee1";

    fn commit_state(unix_secs: Option<i64>, time: &str) -> ViewerState {
        ViewerState {
            log_entries: vec![LogEntry {
                unix_secs,
                offset_minutes: unix_secs.map(|_| 540),
                time: time.to_string(),
                oid_short: COMMIT_ROW_OID.to_string(),
                ..entry("feat: x", "alice")
            }],
            ..repo_state()
        }
    }

    fn seoul() -> TimeZone {
        TimeZone::get("Asia/Seoul").expect("Asia/Seoul 시간대")
    }

    /// 커밋 행에서 포인터를 올릴 곳.
    #[derive(Clone, Copy, Debug)]
    enum HoverAt {
        Oid,
        /// 행 오른쪽 끝에 맞춘 시각 글자.
        Time,
    }

    /// 커밋 행의 `at`에 포인터를 올리고 툴팁이 나올 만큼 프레임을 이어 돈 뒤 마지막 프레임을 돌려준다.
    fn hover_commit_row(
        ctx: &egui::Context,
        state: &mut ViewerState,
        zone: &TimeZone,
        size: (f32, f32),
        at: HoverAt,
    ) -> CommitFrame {
        const FRAMES: u32 = 10;
        ctx.global_style_mut(|s| s.interaction.tooltip_delay = 0.0);
        let first = commit_frame(ctx, state, zone, size, Vec::new(), 0.0);
        let mut pointer = paint_probe::collect(ctx, &first.out)
            .text("커밋 행", COMMIT_ROW_OID)
            .rect
            .center();
        if let HoverAt::Time = at {
            pointer.x = size.0 - mocha().spacing_md.value() - 8.0;
        }
        let moved = vec![Event::PointerMoved(pointer)];
        let mut last = commit_frame(ctx, state, zone, size, moved, 0.1);
        for i in 2..=FRAMES {
            last = commit_frame(ctx, state, zone, size, Vec::new(), f64::from(i) * 0.1);
        }
        last
    }

    fn painted_texts(shapes: &paint_probe::Painted) -> Vec<&str> {
        shapes.texts.iter().map(|t| t.text.as_str()).collect()
    }

    /// 같은 상태를 다른 시간대로 다시 그리면 시각이 새 시간대로 바뀐다.
    #[test]
    fn commit_time_is_redrawn_in_the_current_zone() {
        let ctx = paint_probe::probe_context();
        let mut state = commit_state(Some(1_794_961_800), "2026-11-18 00:30");
        for (zone, want) in [
            (seoul(), "2026-11-18 09:30 KST"),
            (TimeZone::UTC, "2026-11-18 00:30 UTC"),
        ] {
            let f = commit_frame(&ctx, &mut state, &zone, (960.0, 1.0), Vec::new(), 0.0);
            let painted = paint_probe::collect(&ctx, &f.out);
            let text = painted.text("커밋 시각", want);
            paint_probe::assert_glyph_ink(want, text, mocha().text_muted().to_egui());
        }
    }

    /// 시각이 잘릴 때만 행 hover 툴팁이 전체 시각을 보인다. 분수 배율에서도 다 보이는 시각에는
    /// 툴팁이 붙지 않는다.
    #[test]
    fn cut_commit_time_is_shown_in_the_row_tooltip() {
        let cases = [
            (Some(1_794_961_800), "2026-11-18 09:30 KST"),
            (None, "2026-11-18 00:30 UTC"),
        ];
        for (secs, want) in cases {
            for (width, ppp, cut) in [
                (960.0, 1.0, false),
                (960.0, 1.25, false),
                (960.0, 1.5, false),
                (380.0, 1.0, true),
                (380.0, 1.5, true),
            ] {
                for at in [HoverAt::Oid, HoverAt::Time] {
                    let msg = format!("{want}, 폭 {width}, ppp {ppp}, {at:?}");
                    let ctx = paint_probe::probe_context();
                    let mut state = commit_state(secs, "2026-11-18 00:30");
                    let f = hover_commit_row(&ctx, &mut state, &seoul(), (width, ppp), at);
                    assert_eq!(f.out.pixels_per_point, ppp, "{msg}: ppp");
                    assert_eq!(
                        paint_probe::text_visible(&ctx, &f.tooltip, want, ppp),
                        cut,
                        "{msg}: 툴팁"
                    );
                }
            }
        }
    }

    /// 표시 범위를 벗어난 시각은 글자도 툴팁도 없고, 행의 나머지는 그대로 그린다.
    #[test]
    fn unrepresentable_commit_time_draws_nothing() {
        for width in [960.0, 380.0] {
            let ctx = paint_probe::probe_context();
            let mut state = commit_state(Some(i64::MAX), "1970-01-01 00:00");
            let f = hover_commit_row(&ctx, &mut state, &seoul(), (width, 1.0), HoverAt::Time);
            assert!(f.tooltip.is_empty(), "폭 {width}: 툴팁");
            let painted = paint_probe::collect(&ctx, &f.out);
            let texts = painted_texts(&painted);
            assert!(texts.contains(&"alice"), "폭 {width}: 작성자 {texts:?}");
            assert!(
                texts.iter().all(|t| !t.is_empty() && !t.contains("1970")),
                "폭 {width}: 시각 {texts:?}"
            );
        }
    }

    /// [`draw_busy`]를 한 프레임 돈다.
    fn busy_frame(
        ctx: &egui::Context,
        theme: &Theme,
        tr: &Translator,
        width: f32,
    ) -> egui::FullOutput {
        {
            let mut output = ctx.run_pass(screen_input(width), |ctx| draw_busy(ctx, theme, tr));
            output.textures_delta.clear();
            output
        }
    }

    /// worktree 하나와 오류가 있는 저장소 상태.
    fn repo_state() -> ViewerState {
        ViewerState {
            repo_path: Some(std::path::PathBuf::from("/repo/demo")),
            worktrees: vec![WorktreeEntry {
                name: "main".to_string(),
                path: std::path::PathBuf::from("/repo/demo"),
                branch: Some("develop".to_string()),
                oid: Some("0123abc".to_string()),
                is_main: true,
                is_current: true,
                locked: false,
                lock_reason: None,
                is_valid: true,
            }],
            error: Some("bad index".to_string()),
            ..Default::default()
        }
    }

    /// 관측 수집기. 항목마다 기대와 다른 관측을 한 줄씩 쌓고, 시험 끝에서 한 번에 실패시킨다.
    struct Observed {
        failures: Vec<String>,
    }

    impl Observed {
        fn new() -> Self {
            Self {
                failures: Vec::new(),
            }
        }

        /// 조회 결과. 찾기 실패는 그 항목만 적고 `None`을 돌려준다.
        fn found<T>(&mut self, msg: &str, item: &str, r: Result<T, String>) -> Option<T> {
            match r {
                Ok(v) => Some(v),
                Err(e) => {
                    self.failures.push(format!("{msg} {item}: 찾기 실패: {e}"));
                    None
                }
            }
        }

        /// `got`이 `want`에서 `tol`보다 멀면 적는다.
        fn near(&mut self, msg: &str, item: &str, want: f32, got: f32, tol: f32) {
            if (got - want).abs() > tol || got.is_nan() {
                self.failures
                    .push(format!("{msg} {item}: 기대 {want} 실제 {got}"));
            }
        }

        fn check(&mut self, msg: &str, item: &str, r: Result<(), String>) {
            if let Err(e) = r {
                self.failures.push(format!("{msg} {item}: {e}"));
            }
        }

        fn finish(self) {
            assert!(
                self.failures.is_empty(),
                "관측 실패 {}건\n{}",
                self.failures.len(),
                self.failures.join("\n")
            );
        }
    }

    /// 헤더·context strip·비-repo 아이콘과 제목의 배율별 독립 기대값(키트 값 × UI 배율 반올림,
    /// 계획의 배율 표). Refresh 아이콘(icon-size-sm)과 간격은 [`ZOOMS`]의 `icon`·`gap`을 같이 쓴다.
    struct IconZoom {
        z: f32,
        /// 헤더 `gitBranch`(icon-size-md 16).
        md: f32,
        /// 헤더 제목 글꼴(14).
        title: f32,
        /// context strip `gitTree`(13).
        tree: f32,
        /// 비-repo `gitBranch` 상자(30).
        notice_icon: f32,
        /// 비-repo 제목 글꼴(13).
        notice_title: f32,
    }

    const ICON_ZOOMS: [IconZoom; 3] = [
        IconZoom {
            z: 0.85,
            md: 14.0,
            title: 12.0,
            tree: 11.0,
            notice_icon: 26.0,
            notice_title: 11.0,
        },
        IconZoom {
            z: 1.0,
            md: 16.0,
            title: 14.0,
            tree: 13.0,
            notice_icon: 30.0,
            notice_title: 13.0,
        },
        IconZoom {
            z: 1.2,
            md: 19.0,
            title: 17.0,
            tree: 16.0,
            notice_icon: 36.0,
            notice_title: 16.0,
        },
    ];

    /// 접근자 값은 전제로만 본다.
    fn assert_icon_premise(msg: &str, theme: &Theme, zz: &Zoom, iz: &IconZoom) {
        assert_eq!(iz.z, zz.z, "{msg}: 배율 표 짝");
        assert_eq!(
            theme.icon_glyph_size_md.value(),
            iz.md,
            "{msg}: icon_glyph_size_md"
        );
        assert_eq!(
            theme.font_size_max.value(),
            iz.title,
            "{msg}: font_size_max"
        );
        assert_eq!(
            theme.font_size_body.value(),
            iz.notice_title,
            "{msg}: font_size_body"
        );
    }

    /// 점이 모두 `region` 안인 선(구운 아이콘 서브패스)을 그린 순서대로.
    fn lines_in(painted: &paint_probe::Painted, region: Rect) -> Vec<(Rect, PathShape)> {
        painted
            .paths
            .iter()
            .filter(|(_, p)| p.points.iter().all(|q| region.contains(*q)))
            .cloned()
            .collect()
    }

    /// 선들이 구운 `icon`을 왼쪽 위 `origin`, 변 `size`인 논리 상자로 옮긴 점열(오차 0.01)과
    /// 같고, 폭이 SVG 획 2를 같은 비율로 줄인 값이며, 잉크가 `ink`인가. 테셀레이션 전 점열을 본다.
    fn match_icon(
        lines: &[(Rect, PathShape)],
        icon: &[&[[f32; 2]]],
        origin: Pos2,
        size: f32,
        ink: Color32,
    ) -> Result<(), String> {
        if lines.len() != icon.len() {
            return Err(format!("선 수 기대 {} 실제 {}", icon.len(), lines.len()));
        }
        let scale = size / 24.0;
        for (i, ((_, line), sub)) in lines.iter().zip(icon).enumerate() {
            if line.points.len() != sub.len() {
                return Err(format!(
                    "서브패스 {i} 점 수 기대 {} 실제 {}",
                    sub.len(),
                    line.points.len()
                ));
            }
            for (g, p) in line.points.iter().zip(sub.iter()) {
                let w = origin + vec2(p[0] * scale, p[1] * scale);
                if g.distance(w) > 0.01 || g.x.is_nan() {
                    return Err(format!("서브패스 {i} 점 {g:?}, 기대 {w:?}"));
                }
            }
            if (line.stroke.width - 2.0 * scale).abs() > 1.0e-4 {
                return Err(format!(
                    "서브패스 {i} 폭 {}, 기대 {}",
                    line.stroke.width,
                    2.0 * scale
                ));
            }
            if line.stroke.color != ColorMode::Solid(ink) {
                return Err(format!(
                    "서브패스 {i} 잉크 {:?}, 기대 {ink:?}",
                    line.stroke.color
                ));
            }
        }
        Ok(())
    }

    /// 첫 선의 첫 점에서 구운 `icon`의 첫 점을 빼 논리 상자 왼쪽 위를 얻는다. 나머지 점은
    /// [`match_icon`]이 그 원점으로 대조한다.
    fn icon_origin(lines: &[(Rect, PathShape)], icon: &[&[[f32; 2]]], size: f32) -> Option<Pos2> {
        let first = lines.first()?.1.points.first()?;
        let p = icon[0][0];
        Some(*first - vec2(p[0] * size / 24.0, p[1] * size / 24.0))
    }

    /// 선마다 클립이 `want`인가.
    fn lines_clipped_to(lines: &[(Rect, PathShape)], want: Rect) -> Result<(), String> {
        for (i, (clip, _)) in lines.iter().enumerate() {
            if !rect_near(*clip, want, 1.0e-3) {
                return Err(format!(
                    "선 {i} 클립 {}, 기대 {}",
                    paint_probe_rect(*clip),
                    paint_probe_rect(want)
                ));
            }
        }
        Ok(())
    }

    fn rect_near(a: Rect, b: Rect, tol: f32) -> bool {
        let off = (a.min.x - b.min.x)
            .abs()
            .max((a.min.y - b.min.y).abs())
            .max((a.max.x - b.max.x).abs())
            .max((a.max.y - b.max.y).abs());
        off <= tol
    }

    /// 헤더 제목·Refresh 오른쪽·context strip 이름·경로가 키트 좌우 여백을 쓰고, 오류 띠의 실제 원점과
    /// 같은 열에서 시작한다. 여백 뒤 첫 요소는 아이콘이므로 같은 열은 아이콘 viewBox 시작의 논리
    /// 좌표이고, 글자 원점은 그 뒤 아이콘 크기와 `space-sm`만큼 떨어진다.
    #[test]
    fn header_and_context_strip_use_the_kit_side_padding() {
        let tr = translator("en");
        let heading = tr.t("git_viewer.heading").to_string();
        let mut obs = Observed::new();
        for ((zz, edge), iz) in ZOOMS.iter().zip(&EDGES).zip(&ICON_ZOOMS) {
            for (name, theme, ink) in themes_at(zz.z) {
                let msg = format!("{name} 배율 {}", zz.z);
                assert_theme_premise(&msg, &theme, zz, ink);
                assert_edge_premise(&msg, &theme, zz, edge);
                assert_icon_premise(&msg, &theme, zz, iz);
                let ctx = paint_probe::probe_context();
                let mut state = repo_state();
                let out = popup_frame(&ctx, &theme, &mut state, &tr, SCREEN_W);
                let painted = paint_probe::collect(&ctx, &out);
                let header = Rect::from_min_max(Pos2::ZERO, egui::pos2(SCREEN_W, edge.header_h));
                let strip = Rect::from_min_max(
                    egui::pos2(0.0, edge.header_h),
                    egui::pos2(SCREEN_W, edge.header_h + STRIP_H),
                );

                // (가) 헤더 제목 원점(여백 + gitBranch + space-sm).
                let title = painted.text_in(&msg, &heading, header);
                let title_x = obs.found(&msg, "(가) 제목", title).map(|t| t.pos.x);
                if let Some(x) = title_x {
                    obs.near(&msg, "(가) 제목 원점 x", zz.pad + iz.md + zz.gap, x, 0.0);
                }

                // (나) 헤더 안 Refresh 상자 오른쪽.
                let refresh =
                    painted.rect_with_fill_in(&msg, theme.button_secondary_bg().to_egui(), header);
                if let Some(r) = obs.found(&msg, "(나) Refresh 상자", refresh) {
                    obs.near(
                        &msg,
                        "(나) Refresh 오른쪽",
                        SCREEN_W - zz.pad,
                        r.right(),
                        0.0,
                    );
                }

                // (다) context strip 이름 원점.
                let name_x =
                    match obs.found(&msg, "(다) 이름", painted.text_in(&msg, "main", strip)) {
                        Some(t) => {
                            obs.near(
                                &msg,
                                "(다) 이름 원점 x",
                                zz.pad + iz.tree + zz.gap,
                                t.pos.x,
                                0.0,
                            );
                            if t.font_id != FontId::monospace(12.0) {
                                obs.failures.push(format!(
                                    "{msg} (다) 이름 글꼴: 기대 {:?} 실제 {:?}",
                                    FontId::monospace(12.0),
                                    t.font_id
                                ));
                            }
                            Some(t.pos.x)
                        }
                        None => None,
                    };

                // (라) 경로 클립과 레이아웃 오른쪽. 0.4 곱과 앵커 뺄셈의 f32 오차로 1e-3 허용.
                // 이 입력은 왼쪽 항목 끝 + space-sm이 40% 선 안이라 클립 왼쪽이 그 선이다(전제).
                let inner = SCREEN_W - 2.0 * zz.pad;
                let left_end = left_items_right(&painted, strip, "/repo/demo");
                assert!(
                    left_end + zz.gap <= zz.pad + 0.4 * inner,
                    "{msg}: 왼쪽 항목 끝 {left_end} + 간격이 40% 선 밖"
                );
                let path = painted.text_in(&msg, "/repo/demo", strip);
                if let Some(t) = obs.found(&msg, "(라) 경로", path) {
                    let want = Rect::from_min_max(
                        egui::pos2(zz.pad + 0.4 * inner, edge.header_h),
                        egui::pos2(SCREEN_W - zz.pad, edge.header_h + STRIP_H),
                    );
                    let c = t.clip;
                    let off = (c.min.x - want.min.x)
                        .abs()
                        .max((c.min.y - want.min.y).abs())
                        .max((c.max.x - want.max.x).abs())
                        .max((c.max.y - want.max.y).abs());
                    if off > 1e-3 || off.is_nan() {
                        obs.failures.push(format!(
                            "{msg} (라) 경로 clip: 기대 ({}, {})-({}, {}) 실제 ({}, {})-({}, {})",
                            want.min.x,
                            want.min.y,
                            want.max.x,
                            want.max.y,
                            c.min.x,
                            c.min.y,
                            c.max.x,
                            c.max.y
                        ));
                    }
                    obs.near(
                        &msg,
                        "(라) 경로 레이아웃 오른쪽",
                        SCREEN_W - zz.pad,
                        t.pos.x + t.galley.size().x,
                        1e-3,
                    );
                }

                // (마) 세 줄 정렬: 오류 띠·제목·이름의 실제 글자 원점에서 각 아이콘과 간격을 뺀 원점이
                // 각각 키트 여백이다. 헤더·strip 아이콘 viewBox 시작은 실제 선에서도 잰다.
                if let Some(x) = title_x {
                    obs.near(&msg, "(마) 제목 줄 원점 x", zz.pad, x - iz.md - zz.gap, 0.0);
                }
                if let Some(x) = name_x {
                    obs.near(
                        &msg,
                        "(마) 이름 줄 원점 x",
                        zz.pad,
                        x - iz.tree - zz.gap,
                        0.0,
                    );
                }
                let head_lines = lines_in(
                    &painted,
                    Rect::from_min_max(Pos2::ZERO, egui::pos2(SCREEN_W * 0.5, edge.header_h)),
                );
                if let Some(o) = icon_origin(&head_lines, baked_icons::GIT_BRANCH, iz.md) {
                    obs.near(&msg, "(마) gitBranch viewBox 시작 x", zz.pad, o.x, 1.0e-3);
                } else {
                    obs.failures.push(format!("{msg} (마) gitBranch 선 없음"));
                }
                let strip_lines = lines_in(&painted, strip);
                if let Some(o) = icon_origin(&strip_lines, baked_icons::GIT_TREE, iz.tree) {
                    obs.near(&msg, "(마) gitTree viewBox 시작 x", zz.pad, o.x, 1.0e-3);
                } else {
                    obs.failures.push(format!("{msg} (마) gitTree 선 없음"));
                }
                let err = painted.find_text(&msg, "bad index");
                if let Some(t) = obs.found(&msg, "(마) 오류 띠 글자", err) {
                    obs.near(
                        &msg,
                        "(마) 오류 띠 원점 x",
                        zz.pad,
                        t.pos.x - zz.icon - zz.gap,
                        0.0,
                    );
                }
            }
        }
        obs.finish();
    }

    /// context strip 왼쪽 항목(아이콘·이름·점·branch·oid pill)의 오른쪽 끝. strip 안 글자 중 경로가
    /// 아닌 것과 strip 바탕이 아닌 사각형(pill)의 오른쪽 끝, 아이콘 선의 점 가운데 가장 큰 값이다.
    fn left_items_right(painted: &paint_probe::Painted, strip: Rect, path: &str) -> f32 {
        let texts = painted
            .texts
            .iter()
            .filter(|t| t.text != path && strip.contains(t.rect.center()))
            .map(|t| t.rect.right());
        let rects = painted
            .rects_in(strip)
            .into_iter()
            .filter(|(r, _)| r.width() < strip.width() - 1.0)
            .map(|(r, _)| r.right());
        let lines = lines_in(painted, strip)
            .into_iter()
            .flat_map(|(_, p)| p.points.into_iter().map(|q| q.x));
        texts.chain(rects).chain(lines).fold(f32::MIN, f32::max)
    }

    /// 구운 서브패스의 점이 모두 중심 `c`에서 반지름 `r`(오차 0.01)인 원 위인가.
    fn on_circle(msg: &str, sub: &[[f32; 2]], c: [f32; 2], r: f32) {
        for p in sub {
            let d = (p[0] - c[0]).hypot(p[1] - c[1]);
            assert!(
                (d - r).abs() <= 0.01,
                "{msg}: 점 {p:?}가 중심 {c:?}에서 {d}, 기대 {r}"
            );
        }
    }

    fn assert_near_point(msg: &str, got: [f32; 2], want: [f32; 2]) {
        assert!(
            (got[0] - want[0]).abs() <= BAKE_TOL && (got[1] - want[1]).abs() <= BAKE_TOL,
            "{msg}: 점 {got:?}, 기대 {want:?}"
        );
    }

    /// 구운 `gitBranch`·`gitTree`·`refresh`의 점열이 정본 SVG(tasty-icons) 도형의 중심선 좌표다.
    /// 서브패스 수, 직선 끝점, 원의 중심·반지름, 호의 끝점·중심·반지름을 path 문자열에서 손으로
    /// 계산한 값과 대조한다. 획 끝·닫힘 표현은 이 시험의 대상이 아니다.
    #[test]
    fn baked_popup_icons_follow_the_kit_shapes() {
        // gitBranch: 원 (6,6)·(6,18)·(18,9) r 2.5, `M18 11.5a6 6 0 0 1-6 6H8.5`, `M6 8.5v7`.
        let b = baked_icons::GIT_BRANCH;
        assert_eq!(b.len(), 5, "GIT_BRANCH 서브패스 수 {b:?}");
        for (i, c) in [[6.0, 6.0], [6.0, 18.0], [18.0, 9.0]]
            .into_iter()
            .enumerate()
        {
            let sub = b[i];
            assert_eq!(sub.first(), sub.last(), "GIT_BRANCH 원 {i}는 닫힌 경로다");
            on_circle(&format!("GIT_BRANCH 원 {i}"), sub, c, 2.5);
            let (mut lo, mut hi) = ([f32::MAX; 2], [f32::MIN; 2]);
            for p in sub.iter() {
                lo = [lo[0].min(p[0]), lo[1].min(p[1])];
                hi = [hi[0].max(p[0]), hi[1].max(p[1])];
            }
            for (k, (l, h)) in lo.iter().zip(&hi).enumerate() {
                assert!(
                    (l - (c[k] - 2.5)).abs() <= 0.01 && (h - (c[k] + 2.5)).abs() <= 0.01,
                    "GIT_BRANCH 원 {i} 점 상자 {lo:?}-{hi:?}"
                );
            }
        }
        let arc = b[3];
        assert_near_point("GIT_BRANCH 호 시작", arc[0], [18.0, 11.5]);
        assert_near_point("GIT_BRANCH H 끝", arc[arc.len() - 1], [8.5, 17.5]);
        assert_near_point("GIT_BRANCH 호 끝", arc[arc.len() - 2], [12.0, 17.5]);
        on_circle("GIT_BRANCH 호", &arc[..arc.len() - 1], [12.0, 11.5], 6.0);
        assert!(arc.len() > 3, "GIT_BRANCH 호가 평탄화되지 않았다 {arc:?}");
        assert_points("GIT_BRANCH 세로선", b[4], &[[6.0, 8.5], [6.0, 15.5]]);

        // gitTree: `M12 3v6`, 중심 (12,12) r 3 반원 두 개(왼쪽·오른쪽), `M12 15v6`.
        let t = baked_icons::GIT_TREE;
        assert_eq!(t.len(), 4, "GIT_TREE 서브패스 수 {t:?}");
        assert_points("GIT_TREE 위 선", t[0], &[[12.0, 3.0], [12.0, 9.0]]);
        assert_points("GIT_TREE 아래 선", t[3], &[[12.0, 15.0], [12.0, 21.0]]);
        let mut sides = Vec::new();
        for (i, half) in [t[1], t[2]].into_iter().enumerate() {
            let msg = format!("GIT_TREE 반원 {i}");
            assert_near_point(&msg, half[0], [12.0, 9.0]);
            assert_near_point(&msg, half[half.len() - 1], [12.0, 15.0]);
            on_circle(&msg, half, [12.0, 12.0], 3.0);
            let min_x = half.iter().map(|p| p[0]).fold(f32::MAX, f32::min);
            let max_x = half.iter().map(|p| p[0]).fold(f32::MIN, f32::max);
            sides.push((min_x, max_x));
        }
        sides.sort_by(|a, b| a.0.total_cmp(&b.0));
        assert!(
            (sides[0].0 - 9.0).abs() <= 0.01 && sides[0].1 <= 12.0 + BAKE_TOL,
            "GIT_TREE 왼쪽 반원 x 범위 {:?}",
            sides[0]
        );
        assert!(
            (sides[1].1 - 15.0).abs() <= 0.01 && sides[1].0 >= 12.0 - BAKE_TOL,
            "GIT_TREE 오른쪽 반원 x 범위 {:?}",
            sides[1]
        );

        // refresh: `M21 12a9 9 0 1 1-2.6-6.4`(큰 호), `M21 3v6h-6`.
        // 호 중심: 현 (21,12)-(18.4,5.6)의 중점 (19.7,8.8)에서 현에 수직으로 √(81 − |현/2|²)만큼,
        // (12,12) 쪽 후보다(큰 호이고 시계 방향).
        let r = baked_icons::REFRESH;
        assert_eq!(r.len(), 2, "REFRESH 서브패스 수 {r:?}");
        let (ax, ay, bx, by) = (21.0_f64, 12.0_f64, 18.4_f64, 5.6_f64);
        let (mx, my) = ((ax + bx) / 2.0, (ay + by) / 2.0);
        let (dx, dy) = (bx - ax, by - ay);
        let half = (dx * dx + dy * dy).sqrt() / 2.0;
        let k = (81.0 - half * half).sqrt() / (2.0 * half);
        let cands = [(mx - dy * k, my + dx * k), (mx + dy * k, my - dx * k)];
        let center = if (cands[0].0 - 12.0).hypot(cands[0].1 - 12.0)
            < (cands[1].0 - 12.0).hypot(cands[1].1 - 12.0)
        {
            cands[0]
        } else {
            cands[1]
        };
        let c = [center.0 as f32, center.1 as f32];
        let arc = r[0];
        assert_near_point("REFRESH 호 시작", arc[0], [21.0, 12.0]);
        assert_near_point("REFRESH 호 끝", arc[arc.len() - 1], [18.4, 5.6]);
        on_circle("REFRESH 호", arc, c, 9.0);
        let min_x = arc.iter().map(|p| p[0]).fold(f32::MAX, f32::min);
        assert!(
            (min_x - (c[0] - 9.0)).abs() <= 0.01,
            "REFRESH 큰 호가 왼쪽 끝 {}에 닿아야 함, 실제 {min_x}",
            c[0] - 9.0
        );
        assert_points(
            "REFRESH 화살촉",
            r[1],
            &[[21.0, 3.0], [21.0, 9.0], [15.0, 9.0]],
        );
    }

    /// 헤더 왼쪽에 키트 `gitBranch`(icon-size-md, text-muted)를 여백 뒤 세로 가운데에, 제목을 그 뒤
    /// `space-sm`에 proportional 14 계열·text-primary로 그리고, 둘 다 Refresh 왼쪽 − `space-sm`에서
    /// 끝나는 클립 안이다. Refresh 버튼 안 왼쪽에 `refresh`(icon-size-sm, 버튼 아이콘 잉크), context
    /// strip 이름 앞에 `gitTree`(13, text-muted)를 여백 뒤 세로 가운데에 그린다.
    /// 제목 굵기는 디자인이 받아들인 크기·색 근사라 600 굵기는 보지 않는다.
    #[test]
    fn header_and_strip_draw_the_kit_icons() {
        let tr = translator("en");
        let heading = tr.t("git_viewer.heading").to_string();
        let refresh_label = tr.t("git_viewer.refresh").to_string();
        let mut obs = Observed::new();
        for ((zz, edge), iz) in ZOOMS.iter().zip(&EDGES).zip(&ICON_ZOOMS) {
            for (name, theme, ink) in themes_at(zz.z) {
                let msg = format!("{name} 배율 {}", zz.z);
                assert_theme_premise(&msg, &theme, zz, ink);
                assert_edge_premise(&msg, &theme, zz, edge);
                assert_icon_premise(&msg, &theme, zz, iz);
                let muted = theme.text_muted().to_egui();
                let ctx = paint_probe::probe_context();
                let mut state = repo_state();
                let out = popup_frame(&ctx, &theme, &mut state, &tr, SCREEN_W);
                let painted = paint_probe::collect(&ctx, &out);
                let header = Rect::from_min_max(Pos2::ZERO, egui::pos2(SCREEN_W, edge.header_h));
                let strip = Rect::from_min_max(
                    egui::pos2(0.0, edge.header_h),
                    egui::pos2(SCREEN_W, edge.header_h + STRIP_H),
                );
                let refresh = obs.found(
                    &msg,
                    "Refresh 상자",
                    painted.rect_with_fill_in(&msg, theme.button_secondary_bg().to_egui(), header),
                );
                let Some(refresh) = refresh else {
                    continue;
                };
                let left_clip = Rect::from_min_max(
                    Pos2::ZERO,
                    egui::pos2(refresh.left() - zz.gap, edge.header_h),
                );

                // (가) 헤더 gitBranch.
                let lines = lines_in(
                    &painted,
                    Rect::from_min_max(Pos2::ZERO, egui::pos2(refresh.left(), edge.header_h)),
                );
                let origin = egui::pos2(zz.pad, edge.header_h * 0.5 - iz.md * 0.5);
                obs.check(
                    &msg,
                    "(가) 헤더 gitBranch",
                    match_icon(&lines, baked_icons::GIT_BRANCH, origin, iz.md, muted),
                );
                obs.check(
                    &msg,
                    "(가) 헤더 아이콘 클립",
                    lines_clipped_to(&lines, left_clip),
                );

                // (나) 헤더 제목.
                if let Some(t) =
                    obs.found(&msg, "(나) 제목", painted.text_in(&msg, &heading, header))
                {
                    obs.near(
                        &msg,
                        "(나) 제목 원점 x",
                        zz.pad + iz.md + zz.gap,
                        t.pos.x,
                        0.0,
                    );
                    let want = FontId::proportional(iz.title);
                    if t.font_id != want {
                        obs.failures.push(format!(
                            "{msg} (나) 제목 글꼴: 기대 {want:?} 실제 {:?}",
                            t.font_id
                        ));
                    }
                    obs.check(
                        &msg,
                        "(나) 제목 잉크",
                        paint_probe::check_glyph_ink(&msg, t, theme.text_primary().to_egui()),
                    );
                    if !rect_near(t.clip, left_clip, 1.0e-3) {
                        obs.failures.push(format!(
                            "{msg} (나) 제목 클립 {}, 기대 {}",
                            paint_probe_rect(t.clip),
                            paint_probe_rect(left_clip)
                        ));
                    }
                }

                // (다) Refresh 안 refresh 아이콘: 버튼 세로 가운데, 버튼 왼쪽과 라벨 사이.
                let rlines = lines_in(&painted, refresh);
                match icon_origin(&rlines, baked_icons::REFRESH, zz.icon) {
                    Some(o) => {
                        obs.check(
                            &msg,
                            "(다) refresh",
                            match_icon(
                                &rlines,
                                baked_icons::REFRESH,
                                o,
                                zz.icon,
                                theme.text_secondary().to_egui(),
                            ),
                        );
                        obs.near(
                            &msg,
                            "(다) refresh 세로 가운데",
                            refresh.center().y,
                            o.y + zz.icon * 0.5,
                            1.0e-3,
                        );
                        let label = painted.text_in(&msg, &refresh_label, refresh);
                        if let Some(l) = obs.found(&msg, "(다) Refresh 라벨", label)
                            && (o.x < refresh.left() || o.x + zz.icon > l.pos.x)
                        {
                            obs.failures.push(format!(
                                "{msg} (다) refresh 상자 x {}..{}가 버튼 왼쪽 {}과 라벨 {} 사이가 아님",
                                o.x,
                                o.x + zz.icon,
                                refresh.left(),
                                l.pos.x
                            ));
                        }
                    }
                    None => obs.failures.push(format!("{msg} (다) refresh 선 없음")),
                }

                // (라) strip gitTree.
                let slines = lines_in(&painted, strip);
                let origin = egui::pos2(zz.pad, edge.header_h + STRIP_H * 0.5 - iz.tree * 0.5);
                obs.check(
                    &msg,
                    "(라) strip gitTree",
                    match_icon(&slines, baked_icons::GIT_TREE, origin, iz.tree, muted),
                );
            }
        }
        obs.finish();
    }

    /// 화면 `width × height`, ppp 1, 시간 0의 팝업 한 프레임.
    fn popup_frame_sized(
        ctx: &egui::Context,
        theme: &Theme,
        state: &mut ViewerState,
        tr: &Translator,
        width: f32,
        height: f32,
    ) -> egui::FullOutput {
        let mut input = screen_input(width);
        input.screen_rect = Some(Rect::from_min_size(Pos2::ZERO, vec2(width, height)));
        {
            let mut output = ctx.run_pass(input, |ctx| draw(ctx, theme, state, tr));
            output.textures_delta.clear();
            output
        }
    }

    /// 키트 `opacity: 0.5`를 불투명 바탕 위에 합성한 색(채널별, sRGB 값 공간).
    fn expected_faded(ink: Color32, panel: Color32) -> Color32 {
        let [r, g, b, a] = ink.to_srgba_unmultiplied();
        let k = 0.5 * a as f32 / 255.0;
        let mix = |i: u8, p: u8| (p as f32 + (i as f32 - p as f32) * k).round() as u8;
        Color32::from_rgb(mix(r, panel.r()), mix(g, panel.g()), mix(b, panel.b()))
    }

    /// 비-repo 안내: 키트 `gitBranch` 상자(30 계열)를 가로 가운데, 제목 위 `space-sm`에 놓고, 아이콘
    /// 상자 위끝~보조 문구 아래끝 묶음을 본문 세로 가운데에 둔다. 제목은 proportional 13 계열·
    /// text-secondary다. 아이콘 잉크는 mesh 입력만 본다: 불투명 바탕에서는 정점이 합성색 `T`와
    /// feathering의 투명색뿐이고, 반투명 바탕에서는 text-muted 알파를 반으로 줄인 색이다.
    #[test]
    fn nonrepo_notice_centers_the_faded_kit_icon() {
        let tr = translator("en");
        let title = tr.t("git_viewer.no_repo_title").to_string();
        let hint = tr.t("git_viewer.no_repo").to_string();
        let mut obs = Observed::new();
        for ((zz, edge), iz) in ZOOMS.iter().zip(&EDGES).zip(&ICON_ZOOMS) {
            for (name, theme, ink) in themes_at(zz.z) {
                let msg = format!("{name} 배율 {}", zz.z);
                assert_theme_premise(&msg, &theme, zz, ink);
                assert_edge_premise(&msg, &theme, zz, edge);
                assert_icon_premise(&msg, &theme, zz, iz);
                let muted = theme.text_muted().to_egui();
                let panel = theme.bg_panel().to_egui();
                assert_eq!(panel.a(), 255, "{msg}: 패널 바탕은 불투명하다");
                assert_eq!(muted.a(), 255, "{msg}: text_muted는 불투명하다");
                let faded = expected_faded(muted, panel);
                assert_ne!(faded, muted, "{msg}: 흐림 색과 text_muted");

                for height in [640.0, 420.0] {
                    let msg = format!("{msg} 높이 {height}");
                    let ctx = paint_probe::probe_context();
                    let mut state = ViewerState::default();
                    let out = popup_frame_sized(&ctx, &theme, &mut state, &tr, SCREEN_W, height);
                    let painted = paint_probe::collect(&ctx, &out);
                    let body = Rect::from_min_max(
                        egui::pos2(0.0, edge.header_h + STRIP_H),
                        egui::pos2(SCREEN_W, height),
                    );
                    let lines = lines_in(&painted, body);
                    let Some(o) = icon_origin(&lines, baked_icons::GIT_BRANCH, iz.notice_icon)
                    else {
                        obs.failures.push(format!("{msg} 아이콘 선 없음"));
                        continue;
                    };
                    obs.check(
                        &msg,
                        "gitBranch",
                        match_icon(&lines, baked_icons::GIT_BRANCH, o, iz.notice_icon, faded),
                    );
                    obs.near(
                        &msg,
                        "아이콘 가로 가운데",
                        (SCREEN_W - iz.notice_icon) * 0.5,
                        o.x,
                        0.01,
                    );
                    let t = obs.found(&msg, "제목", painted.find_text(&msg, &title));
                    let h = obs.found(&msg, "보조 문구", painted.find_text(&msg, &hint));
                    if let Some(t) = t {
                        obs.near(
                            &msg,
                            "아이콘~제목 간격",
                            zz.gap,
                            t.pos.y - (o.y + iz.notice_icon),
                            0.01,
                        );
                        let want = FontId::proportional(iz.notice_title);
                        if t.font_id != want {
                            obs.failures.push(format!(
                                "{msg} 제목 글꼴: 기대 {want:?} 실제 {:?}",
                                t.font_id
                            ));
                        }
                        obs.check(
                            &msg,
                            "제목 잉크",
                            paint_probe::check_glyph_ink(&msg, t, theme.text_secondary().to_egui()),
                        );
                    }
                    if let Some(h) = h {
                        let above = o.y - body.top();
                        let below = body.bottom() - (h.pos.y + h.galley.size().y);
                        println!("{msg}: 묶음 위 여백 {above}, 아래 여백 {below}");
                        if (above - below).abs() > 0.5 || above.is_nan() {
                            obs.failures.push(format!(
                                "{msg} 세로 가운데: 위 여백 {above}, 아래 여백 {below}"
                            ));
                        }
                    }
                }

                // 정점 색: feathering을 켠 Context에서 아이콘 선만 테셀레이트한다.
                let ctx = tasty_egui_theme::new_context();
                let mut state = ViewerState::default();
                let out = popup_frame(&ctx, &theme, &mut state, &tr, SCREEN_W);
                let body = Rect::from_min_max(
                    egui::pos2(0.0, edge.header_h + STRIP_H),
                    egui::pos2(SCREEN_W, 640.0),
                );
                obs.check(&msg, "정점 색", icon_vertex_colors(&ctx, &out, body, faded));
            }
        }

        // 반투명 바탕: 잉크 알파만 반으로 줄인 색(premultiplied 채널 × 0.5)으로 그린다.
        let file = tasty_themes::ThemeFile::parse("[palette]\nbase = \"#1e1e2e80\"\n")
            .expect("반투명 테마");
        let (partial, _) = file.to_partial();
        let mut colors = tasty_themes::mocha_fallback_colors();
        colors.apply_partial(&partial);
        let theme = Theme::with_colors_and_zoom(colors, false, 1.0);
        let panel = theme.bg_panel().to_egui();
        assert!(panel.a() < 255, "반투명 바탕 전제 {panel:?}");
        let muted = theme.text_muted().to_egui();
        let half = |c: u8| (c as f32 * 0.5).round() as u8;
        let want = Color32::from_rgba_premultiplied(
            half(muted.r()),
            half(muted.g()),
            half(muted.b()),
            half(muted.a()),
        );
        assert_ne!(
            want,
            expected_faded(muted, panel),
            "반투명 바탕 기대와 불투명 합성색"
        );
        let ctx = paint_probe::probe_context();
        let mut state = ViewerState::default();
        let out = popup_frame(&ctx, &theme, &mut state, &tr, SCREEN_W);
        let painted = paint_probe::collect(&ctx, &out);
        let body = Rect::from_min_max(egui::pos2(0.0, 78.0), egui::pos2(SCREEN_W, 640.0));
        let lines = lines_in(&painted, body);
        match icon_origin(&lines, baked_icons::GIT_BRANCH, 30.0) {
            Some(o) => obs.check(
                "반투명 바탕",
                "gitBranch",
                match_icon(&lines, baked_icons::GIT_BRANCH, o, 30.0, want),
            ),
            None => obs.failures.push("반투명 바탕 아이콘 선 없음".to_string()),
        }
        obs.finish();
    }

    /// `region` 안 아이콘 선을 테셀레이트한 정점이 불투명 `opaque`와 feathering의 투명색뿐이고,
    /// 둘 다 하나 이상인가.
    fn icon_vertex_colors(
        ctx: &egui::Context,
        out: &egui::FullOutput,
        region: Rect,
        opaque: Color32,
    ) -> Result<(), String> {
        let mut shapes = Vec::new();
        for clipped in &out.shapes {
            collect_paths(clipped.clip_rect, &clipped.shape, region, &mut shapes);
        }
        if shapes.is_empty() {
            return Err("아이콘 선 없음".to_string());
        }
        let prims = ctx.tessellate(shapes, out.pixels_per_point);
        let (mut solid, mut clear) = (0usize, 0usize);
        for prim in &prims {
            let egui::epaint::Primitive::Mesh(mesh) = &prim.primitive else {
                continue;
            };
            for v in &mesh.vertices {
                if v.color == opaque {
                    solid += 1;
                } else if v.color == Color32::TRANSPARENT {
                    clear += 1;
                } else {
                    return Err(format!("정점 색 {:?}, 기대 {opaque:?} 또는 투명", v.color));
                }
            }
        }
        if solid == 0 || clear == 0 {
            return Err(format!("불투명 정점 {solid}개, 투명 정점 {clear}개"));
        }
        Ok(())
    }

    fn collect_paths(clip: Rect, shape: &Shape, region: Rect, out: &mut Vec<ClippedShape>) {
        match shape {
            Shape::Vec(v) => v.iter().for_each(|s| collect_paths(clip, s, region, out)),
            Shape::Path(p) if p.points.iter().all(|q| region.contains(*q)) => {
                out.push(ClippedShape {
                    clip_rect: clip,
                    shape: shape.clone(),
                    transform_after_tessellation: Default::default(),
                });
            }
            _ => {}
        }
    }

    /// already-open 안내(`draw_busy`) 본문에는 아이콘을 더하지 않는다(키트 busy 본문에 아이콘이 없다).
    /// 대조값으로 같은 배율의 비-repo 프레임 선 수를 함께 본다.
    #[test]
    fn busy_notice_draws_no_icon() {
        let tr = translator("en");
        for zz in &ZOOMS {
            for (name, theme, _) in themes_at(zz.z) {
                let msg = format!("{name} 배율 {}", zz.z);
                let ctx = paint_probe::probe_context();
                let out = busy_frame(&ctx, &theme, &tr, SCREEN_W);
                let busy = paint_probe::collect(&ctx, &out);
                let ctx = paint_probe::probe_context();
                let mut state = ViewerState::default();
                let out = popup_frame(&ctx, &theme, &mut state, &tr, SCREEN_W);
                let nonrepo = paint_probe::collect(&ctx, &out);
                println!(
                    "{msg}: already-open 선 {}개·원 {}개, 비-repo 선 {}개",
                    busy.paths.len(),
                    busy.circles.len(),
                    nonrepo.paths.len()
                );
                assert!(!nonrepo.paths.is_empty(), "{msg}: 대조 비-repo 선 없음");
                assert!(
                    busy.paths.is_empty() && busy.circles.is_empty(),
                    "{msg}: already-open 본문에 아이콘 도형"
                );
            }
        }
    }

    /// 좁은 팝업에서 헤더 제목·아이콘은 Refresh 왼쪽 − `space-sm`에서 잘리고, context strip 경로는
    /// 왼쪽 항목 끝 + `space-sm` 앞으로 오지 않는다. 왼쪽 항목 끝 + `space-sm`이 40% 선 안이면
    /// 경로 클립 왼쪽은 그 선이고, 선 바깥이면 왼쪽 항목 끝 + `space-sm`이다.
    #[test]
    fn narrow_popup_keeps_header_and_strip_text_apart() {
        let tr = translator("en");
        let heading = tr.t("git_viewer.heading").to_string();
        const LONG_PATH: &str = "/repo/a-checkout-with-a-long-path";
        let long_state = || {
            let mut s = repo_state();
            s.repo_path = Some(std::path::PathBuf::from(LONG_PATH));
            s.worktrees[0].name = "feature-worktree-with-a-long-name".to_string();
            s.worktrees[0].branch = Some("work/a-very-long-branch-name-for-the-strip".to_string());
            s
        };
        let mut obs = Observed::new();
        for ((zz, edge), iz) in ZOOMS.iter().zip(&EDGES).zip(&ICON_ZOOMS) {
            for (name, theme, ink) in themes_at(zz.z) {
                let msg = format!("{name} 배율 {}", zz.z);
                assert_theme_premise(&msg, &theme, zz, ink);
                assert_icon_premise(&msg, &theme, zz, iz);
                let header_at =
                    |w: f32| Rect::from_min_max(Pos2::ZERO, egui::pos2(w, edge.header_h));
                let strip_at = |w: f32| {
                    Rect::from_min_max(
                        egui::pos2(0.0, edge.header_h),
                        egui::pos2(w, edge.header_h + STRIP_H),
                    )
                };

                // 960 폭에서 제목 폭·Refresh 폭을 재 헤더 겹침이 시작되는 폭을 정한다.
                let ctx = paint_probe::probe_context();
                let mut state = repo_state();
                let out = popup_frame(&ctx, &theme, &mut state, &tr, SCREEN_W);
                let wide = paint_probe::collect(&ctx, &out);
                let t = wide
                    .text_in(&msg, &heading, header_at(SCREEN_W))
                    .expect("제목");
                let r = wide
                    .rect_with_fill_in(
                        &msg,
                        theme.button_secondary_bg().to_egui(),
                        header_at(SCREEN_W),
                    )
                    .expect("Refresh");
                assert!(
                    t.clip.contains_rect(t.rect),
                    "{msg}: 960 폭 제목 {}가 클립 {} 안이어야 함",
                    paint_probe_rect(t.rect),
                    paint_probe_rect(t.clip)
                );
                let title_w = t.galley.size().x;
                let start = zz.pad + iz.md + zz.gap + title_w + zz.gap + r.width() + zz.pad;
                let base_refresh_w = r.width() - zz.icon - theme.button_gap().value();
                let base_start = zz.pad + title_w + base_refresh_w + zz.pad;
                println!(
                    "{msg}: 헤더 겹침 시작 폭 이 lane {start} (기점 {base_start}), 제목 폭 {title_w}, Refresh 폭 {}",
                    r.width()
                );

                // 960, 제목 끝이 막 잘리는 폭, 제목이 다 잘리는 폭, 아이콘까지 반쯤 잘리는 폭.
                let icon_cut = zz.pad + iz.md * 0.5 + zz.gap + r.width() + zz.pad;
                let widths = [
                    SCREEN_W,
                    start.floor() - 1.0,
                    start - title_w - zz.gap,
                    icon_cut,
                ];
                for w in widths {
                    let msg = format!("{msg} 폭 {w}");
                    let ctx = paint_probe::probe_context();
                    let mut state = repo_state();
                    let out = popup_frame(&ctx, &theme, &mut state, &tr, w);
                    let painted = paint_probe::collect(&ctx, &out);
                    let header = header_at(w);
                    let refresh = painted.rect_with_fill_in(
                        &msg,
                        theme.button_secondary_bg().to_egui(),
                        header,
                    );
                    let Some(refresh) = obs.found(&msg, "Refresh", refresh) else {
                        continue;
                    };
                    let limit = refresh.left() - zz.gap;
                    if let Some(t) =
                        obs.found(&msg, "제목", painted.text_in(&msg, &heading, header))
                    {
                        if t.clip.right() > limit + 1.0e-3 {
                            obs.failures.push(format!(
                                "{msg} 제목 클립 오른쪽 {} > Refresh 왼쪽 − 간격 {limit}",
                                t.clip.right()
                            ));
                        }
                        // 겹침 시작 폭보다 좁으면 제목 끝이 실제로 잘린다(이 폭이 자르는 경우임을 확인).
                        if w < start && t.rect.right() <= t.clip.right() {
                            obs.failures.push(format!(
                                "{msg} 전제: 제목 {}가 클립 {} 안이라 자르는 폭이 아님",
                                paint_probe_rect(t.rect),
                                paint_probe_rect(t.clip)
                            ));
                        }
                    }
                    let lines: Vec<_> = lines_in(&painted, header)
                        .into_iter()
                        .filter(|(_, p)| !p.points.iter().all(|q| refresh.contains(*q)))
                        .collect();
                    if lines.len() != baked_icons::GIT_BRANCH.len() {
                        obs.failures
                            .push(format!("{msg} 헤더 gitBranch 선 {}개", lines.len()));
                    }
                    for (clip, _) in &lines {
                        if clip.right() > limit + 1.0e-3 {
                            obs.failures.push(format!(
                                "{msg} 헤더 아이콘 클립 오른쪽 {} > {limit}",
                                clip.right()
                            ));
                        }
                    }
                }

                // strip: 긴 이름·branch.
                for w in [SCREEN_W, 260.0, 200.0] {
                    let msg = format!("{msg} 긴 strip 폭 {w}");
                    let ctx = paint_probe::probe_context();
                    let mut state = long_state();
                    let out = popup_frame(&ctx, &theme, &mut state, &tr, w);
                    let painted = paint_probe::collect(&ctx, &out);
                    let strip = strip_at(w);
                    let left_end = left_items_right(&painted, strip, LONG_PATH);
                    let line = zz.pad + 0.4 * (w - 2.0 * zz.pad);
                    let want_left = line.max(left_end + zz.gap);
                    match painted.text_in(&msg, LONG_PATH, strip) {
                        Ok(p) => {
                            if p.clip.left() < left_end + zz.gap - 1.0e-3 {
                                obs.failures.push(format!(
                                    "{msg} 경로 클립 왼쪽 {} < 왼쪽 항목 끝 {left_end} + 간격",
                                    p.clip.left()
                                ));
                            }
                            obs.near(&msg, "경로 클립 왼쪽", want_left, p.clip.left(), 1.0e-3);
                        }
                        Err(_) => {
                            if want_left < w - zz.pad {
                                obs.failures.push(format!(
                                    "{msg} 경로가 그려질 폭({want_left}..{})이 있는데 없음",
                                    w - zz.pad
                                ));
                            }
                        }
                    }
                    if w == SCREEN_W && left_end + zz.gap <= line {
                        obs.failures.push(format!(
                            "{msg} 전제: 긴 왼쪽 항목 끝 {left_end}이 40% 선 {line} 안"
                        ));
                    }
                }

                // 왼쪽 항목 끝이 40% 선 안이지만 선과의 거리가 space-sm보다 작은 폭: 클립 왼쪽은
                // 왼쪽 항목 끝 + space-sm(기점의 40% 선과 다름).
                let strip = strip_at(SCREEN_W);
                let short_end = left_items_right(&wide, strip, "/repo/demo");
                let w = (short_end + zz.gap * 0.5 - zz.pad) / 0.4 + 2.0 * zz.pad;
                let msg = format!("{msg} 간격 안쪽 폭 {w}");
                let ctx = paint_probe::probe_context();
                let mut state = repo_state();
                let out = popup_frame(&ctx, &theme, &mut state, &tr, w);
                let painted = paint_probe::collect(&ctx, &out);
                let strip = strip_at(w);
                let left_end = left_items_right(&painted, strip, "/repo/demo");
                let line = zz.pad + 0.4 * (w - 2.0 * zz.pad);
                assert!(
                    left_end < line && line - left_end < zz.gap,
                    "{msg}: 전제 왼쪽 항목 끝 {left_end}, 40% 선 {line}"
                );
                if let Some(p) = obs.found(&msg, "경로", painted.text_in(&msg, "/repo/demo", strip))
                {
                    obs.near(
                        &msg,
                        "경로 클립 왼쪽",
                        left_end + zz.gap,
                        p.clip.left(),
                        1.0e-3,
                    );
                }
            }
        }
        obs.finish();
    }

    /// 안내 제목과 보조 문구 한 쌍의 관측. 보조 문구는 UI 글꼴 `text`, 잉크 `text_muted`이고,
    /// 제목 아래와의 간격은 `gap`이다. 한쪽을 못 찾아도 나머지는 잰다.
    #[allow(clippy::too_many_arguments)]
    fn observe_notice(
        obs: &mut Observed,
        msg: &str,
        what: &str,
        painted: &paint_probe::Painted,
        title: &str,
        hint: &str,
        zz: &Zoom,
        muted: Color32,
    ) {
        let title = obs.found(msg, &format!("{what} 제목"), painted.find_text(msg, title));
        let hint = obs.found(
            msg,
            &format!("{what} 보조 문구"),
            painted.find_text(msg, hint),
        );
        if let Some(h) = hint {
            let want = FontId::proportional(zz.text);
            if h.font_id != want {
                obs.failures.push(format!(
                    "{msg} {what} 글꼴: 기대 {want:?} 실제 {:?}",
                    h.font_id
                ));
            }
            obs.check(
                msg,
                &format!("{what} 잉크"),
                paint_probe::check_glyph_ink(msg, h, muted),
            );
        }
        if let (Some(t), Some(h)) = (title, hint) {
            obs.near(
                msg,
                &format!("{what} 간격"),
                zz.gap,
                h.pos.y - (t.pos.y + t.galley.size().y),
                0.0,
            );
        }
    }

    /// 비-repo·already-open 보조 문구는 키트 UI 글꼴 12 계열이고, 제목과의 간격은 키트 `space-sm`이다.
    #[test]
    fn notices_use_the_kit_note_size_and_gap() {
        let tr = translator("en");
        let no_repo_title = tr.t("git_viewer.no_repo_title").to_string();
        let no_repo = tr.t("git_viewer.no_repo").to_string();
        let busy_title = tr.t("git_viewer.already_open").to_string();
        let busy_hint = tr.t("git_viewer.already_open_hint").to_string();
        let mut obs = Observed::new();
        for (zz, edge) in ZOOMS.iter().zip(&EDGES) {
            for (name, theme, ink) in themes_at(zz.z) {
                let msg = format!("{name} 배율 {}", zz.z);
                assert_theme_premise(&msg, &theme, zz, ink);
                assert_edge_premise(&msg, &theme, zz, edge);
                let muted = theme.text_muted().to_egui();

                let ctx = paint_probe::probe_context();
                let mut state = ViewerState::default();
                let out = popup_frame(&ctx, &theme, &mut state, &tr, SCREEN_W);
                let painted = paint_probe::collect(&ctx, &out);
                observe_notice(
                    &mut obs,
                    &msg,
                    "비-repo",
                    &painted,
                    &no_repo_title,
                    &no_repo,
                    zz,
                    muted,
                );

                let ctx = paint_probe::probe_context();
                let out = busy_frame(&ctx, &theme, &tr, SCREEN_W);
                let painted = paint_probe::collect(&ctx, &out);
                observe_notice(
                    &mut obs,
                    &msg,
                    "already-open",
                    &painted,
                    &busy_title,
                    &busy_hint,
                    zz,
                    muted,
                );
            }
        }
        obs.finish();
    }

    /// 오류 띠 한 프레임의 출력. 띠 다음에 할당한 탐침 rect의 top(본문 시작 y), 패널 클립,
    /// 그 프레임 안에서 읽은 `Order::Tooltip` 층의 도형을 함께 돌려준다.
    struct BandFrame {
        out: egui::FullOutput,
        next_top: f32,
        panel_clip: Rect,
        tooltip: Vec<ClippedShape>,
    }

    fn band_frame(
        ctx: &egui::Context,
        theme: &Theme,
        err: &str,
        width: f32,
        events: Vec<Event>,
        time: f64,
    ) -> BandFrame {
        band_frame_at(ctx, theme, err, width, 1.0, events, time)
    }

    /// [`band_frame`]을 호스트가 보내는 pixels-per-point `ppp`로 그린다(SDK와 같이
    /// viewport의 `native_pixels_per_point`로 넣는다). `width`는 논리 포인트다.
    fn band_frame_at(
        ctx: &egui::Context,
        theme: &Theme,
        err: &str,
        width: f32,
        ppp: f32,
        events: Vec<Event>,
        time: f64,
    ) -> BandFrame {
        let panel = theme.bg_panel().to_egui();
        let mut input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 600.0))),
            time: Some(time),
            events,
            ..Default::default()
        };
        input
            .viewports
            .entry(input.viewport_id)
            .or_default()
            .native_pixels_per_point = Some(ppp);
        let mut next_top = f32::NAN;
        let mut panel_clip = Rect::NOTHING;
        let mut tooltip = Vec::new();
        let mut out = ctx.run_pass(input, |ctx| {
            let frame = egui::Frame::new()
                .fill(panel)
                .inner_margin(egui::Margin::ZERO);
            ctx.root_ui(|root_ui| {
                egui::CentralPanel::default()
                    .frame(frame)
                    .show(root_ui, |ui| {
                        ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                        panel_clip = ui.clip_rect();
                        error_line(ui, theme, err);
                        let (probe, _) =
                            ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
                        next_top = probe.top();
                    })
            });
            let layers: Vec<LayerId> = ctx.memory(|m| {
                m.layer_ids()
                    .filter(|l| l.order == Order::Tooltip)
                    .collect()
            });
            tooltip = ctx.graphics(|g| {
                layers
                    .iter()
                    .filter_map(|l| g.get(*l))
                    .flat_map(|list| list.all_entries().cloned())
                    .collect()
            });
        });
        out.textures_delta.clear();
        BandFrame {
            out,
            next_top,
            panel_clip,
            tooltip,
        }
    }

    /// 원문 접근 절차. 포인터 없이 한 프레임 그려 위젯을 등록하고, 띠 안 같은 위치의 포인터와
    /// 단조 증가하는 시간으로 프레임을 이어 돌려 툴팁 크기 측정 뒤 프레임까지 간 다음,
    /// 마지막 프레임의 툴팁 층에 원문 글자가 보이는지 돌려준다.
    fn hover_shows_tooltip(theme: &Theme, err: &str, width: f32) -> bool {
        hover_shows_tooltip_at(theme, err, width, 1.0)
    }

    /// [`hover_shows_tooltip`]을 pixels-per-point `ppp`로 확인한다.
    fn hover_shows_tooltip_at(theme: &Theme, err: &str, width: f32, ppp: f32) -> bool {
        const FRAMES: u32 = 10;
        let ctx = paint_probe::probe_context();
        ctx.global_style_mut(|s| s.interaction.tooltip_delay = 0.0);
        let _ = band_frame_at(&ctx, theme, err, width, ppp, Vec::new(), 0.0);
        let at = egui::pos2(width * 0.5, 10.0);
        let mut shown = false;
        for i in 1..=FRAMES {
            let events = if i == 1 {
                vec![Event::PointerMoved(at)]
            } else {
                Vec::new()
            };
            let f = band_frame_at(&ctx, theme, err, width, ppp, events, f64::from(i) * 0.1);
            shown = paint_probe::text_visible(&ctx, &f.tooltip, err, f.out.pixels_per_point);
        }
        shown
    }

    /// 굽기 산출물 좌표의 허용 오차(소수 넷째 자리 반올림).
    const BAKE_TOL: f32 = 2.0e-4;

    fn assert_points(msg: &str, got: &[[f32; 2]], want: &[[f32; 2]]) {
        assert_eq!(got.len(), want.len(), "{msg}: 점 수 {got:?}");
        for (g, w) in got.iter().zip(want) {
            assert!(
                (g[0] - w[0]).abs() <= BAKE_TOL && (g[1] - w[1]).abs() <= BAKE_TOL,
                "{msg}: 점 {g:?}, 기대 {w:?}"
            );
        }
    }

    /// 오류 띠 앞에 키트 `alertTriangle`(정본 tasty-icons 도형)을 띠 잉크로, 왼쪽 여백 뒤 세로 가운데에
    /// 그린다. 굽기 산출물을 정본 SVG(`M10.3 3.9 … z`, `M12 9v4`, `M12 17h.01`)와 따로 대조하고,
    /// 그린 선은 같은 클립에서 SDK로 외곽·수직선만 그린 기준 프레임과, 점은 독립 기대 원과 비교한다.
    #[test]
    fn error_band_draws_the_kit_warning_icon() {
        const ERR: &str = "bad index";
        let icon = baked_icons::ALERT_TRIANGLE;
        assert_eq!(icon.len(), 3, "ALERT_TRIANGLE 서브패스 수 {icon:?}");
        // (a) 닫힌 외곽. 꼭짓점 상자 ⊆ 굽기 점 상자 ⊆ 호까지 포함한 정본 경로 상자.
        let outer = icon[0];
        assert_eq!(outer.first(), outer.last(), "외곽은 닫힌 경로다 {outer:?}");
        let (mut lo, mut hi) = ([f32::MAX; 2], [f32::MIN; 2]);
        for p in outer {
            lo = [lo[0].min(p[0]), lo[1].min(p[1])];
            hi = [hi[0].max(p[0]), hi[1].max(p[1])];
        }
        const VERTEX_BOX: [f32; 4] = [1.8, 3.9, 22.2, 19.5];
        const PATH_BOX: [f32; 4] = [1.665_685, 3.426_783, 22.334_315, 19.500_59];
        assert!(
            lo[0] >= PATH_BOX[0] - BAKE_TOL
                && lo[1] >= PATH_BOX[1] - BAKE_TOL
                && hi[0] <= PATH_BOX[2] + BAKE_TOL
                && hi[1] <= PATH_BOX[3] + BAKE_TOL
                && lo[0] <= VERTEX_BOX[0] + BAKE_TOL
                && lo[1] <= VERTEX_BOX[1] + BAKE_TOL
                && hi[0] >= VERTEX_BOX[2] - BAKE_TOL
                && hi[1] >= VERTEX_BOX[3] - BAKE_TOL,
            "외곽 상자 {lo:?}-{hi:?}, 꼭짓점 상자 {VERTEX_BOX:?}, 정본 경로 상자 {PATH_BOX:?}"
        );
        // (b) 수직선, (c) 점.
        assert_points("수직선", icon[1], &[[12.0, 9.0], [12.0, 13.0]]);
        assert_points("점", icon[2], &[[12.0, 17.0], [12.01, 17.0]]);

        for zz in &ZOOMS {
            for (name, theme, ink) in themes_at(zz.z) {
                let msg = format!("{name} 배율 {}", zz.z);
                assert_theme_premise(&msg, &theme, zz, ink);
                let ctx = paint_probe::probe_context();
                let f = band_frame(&ctx, &theme, ERR, 900.0, Vec::new(), 0.0);
                let painted = paint_probe::collect(&ctx, &f.out);
                let band = painted.rect_with_fill(&msg, theme.tint_danger_bg().to_egui());
                let center = egui::pos2(band.left() + zz.pad + zz.icon * 0.5, band.center().y);
                let scale = zz.icon / 24.0;
                let origin = center - vec2(zz.icon * 0.5, zz.icon * 0.5);
                let dot = origin + vec2(12.005 * scale, 17.0 * scale);
                let radius = zz.icon / 24.0;
                let ratio = painted.icon_cover_ratio(&ctx, dot, radius, ink);
                println!(
                    "{msg}: 띠 {}, 아이콘 중심 ({}, {}), 점 ({}, {}) 반지름 {radius}, 덮음 {ratio}",
                    paint_probe_rect(band),
                    center.x,
                    center.y,
                    dot.x,
                    dot.y
                );

                // 기준 프레임: 같은 Context, 같은 클립의 ui.painter()로 외곽·수직선만 SDK에 넘긴다.
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 600.0))),
                    ..Default::default()
                };
                let panel = theme.bg_panel().to_egui();
                let mut reference_out = ctx.run_pass(input, |ctx| {
                    let frame = egui::Frame::new()
                        .fill(panel)
                        .inner_margin(egui::Margin::ZERO);
                    ctx.root_ui(|root_ui| {
                        egui::CentralPanel::default()
                            .frame(frame)
                            .show(root_ui, |ui| {
                                baked_icon::draw(
                                    ui.painter(),
                                    &[icon[0], icon[1]],
                                    center,
                                    zz.icon,
                                    ink,
                                );
                            })
                    });
                });
                reference_out.textures_delta.clear();
                let reference = paint_probe::collect(&ctx, &reference_out);
                assert_eq!(reference.paths.len(), 2, "{msg}: 기준 프레임 경로 수");
                assert_eq!(
                    painted.paths, reference.paths,
                    "{msg}: 아이콘 선(클립, 경로)이 기준 프레임과 다르다"
                );
                assert_eq!(
                    painted.circles.len(),
                    1,
                    "{msg}: 점 원 {:?}",
                    painted.circles
                );
                let (clip, circle) = painted.circles[0];
                assert_eq!(clip, reference.paths[0].0, "{msg}: 점 원 클립");
                assert!(
                    circle.center.distance(dot) <= 1.0e-3,
                    "{msg}: 점 원 중심 {:?}, 기대 {dot:?}",
                    circle.center
                );
                assert!(
                    (circle.radius - radius).abs() <= 1.0e-5,
                    "{msg}: 점 원 반지름 {}, 기대 {radius}",
                    circle.radius
                );
                assert_eq!(circle.fill, ink, "{msg}: 점 원 채움");
                assert_eq!(circle.stroke, PaintStroke::NONE, "{msg}: 점 원 테두리");
                assert!(
                    ratio >= 0.5,
                    "{msg}: 점 원 넓이 가운데 잉크로 덮인 비 {ratio} < 0.5"
                );
            }
        }
    }

    fn paint_probe_rect(r: Rect) -> String {
        format!("({}, {})-({}, {})", r.min.x, r.min.y, r.max.x, r.max.y)
    }

    /// 오류 띠의 높이·글자 원점·글꼴·글자 클립·잉크가 키트 값(여백 14, 아이콘 14, 간격 8, 글자 12)에
    /// UI 배율을 곱한 값이다. 짧은 문자열이라 다 보여 hover 원문이 붙지 않는다.
    #[test]
    fn error_band_lays_out_the_kit_padding_and_text_size() {
        const ERR: &str = "bad index";
        for zz in &ZOOMS {
            for (name, theme, ink) in themes_at(zz.z) {
                let msg = format!("{name} 배율 {}", zz.z);
                assert_theme_premise(&msg, &theme, zz, ink);
                let ctx = paint_probe::probe_context();
                let f = band_frame(&ctx, &theme, ERR, 900.0, Vec::new(), 0.0);
                let painted = paint_probe::collect(&ctx, &f.out);
                let band = painted.rect_with_fill(&msg, theme.tint_danger_bg().to_egui());
                assert_eq!(band.height(), zz.h, "{msg}: 띠 {}", paint_probe_rect(band));
                assert_eq!(f.next_top, band.top() + zz.h, "{msg}: 본문 시작 y");
                let text = painted.text(&msg, ERR);
                assert_eq!(text.pos.x, band.left() + zz.start, "{msg}: 글자 원점 x");
                assert_eq!(
                    text.rect.center().y,
                    band.center().y,
                    "{msg}: 글자 세로 중심"
                );
                assert_eq!(text.font_id, FontId::proportional(zz.text), "{msg}: 글꼴");
                // 글자 클립 왼쪽은 글자 시작보다 한 물리 픽셀(ppp 1에서 1pt) 바깥이다.
                let clip = Rect::from_min_max(
                    egui::pos2(band.left() + zz.start - 1.0, band.top()),
                    egui::pos2(band.right() - zz.pad, band.bottom()),
                );
                assert_eq!(
                    text.clip,
                    clip,
                    "{msg}: 글자 클립 {}",
                    paint_probe_rect(text.clip)
                );
                paint_probe::assert_glyph_ink(&msg, text, ink);
                assert!(
                    text_fits_clip(&ctx, &text.galley, text.pos, text.clip),
                    "{msg}: 짧은 문자열은 다 보인다"
                );
                assert!(
                    !hover_shows_tooltip(&theme, ERR, 900.0),
                    "{msg}: 짧은 문자열에 hover 원문"
                );
            }
        }
    }

    /// 긴 오류·개행·좁은 폭에서도 띠 높이와 본문 시작 y는 그대로이고, 실제 글자 클립에서
    /// 잘린 오류(가로 mesh 경계, 세로 경계, 글자 영역 없음)만 hover 툴팁으로 원문을 보인다.
    /// 레이아웃 상자만 클립을 넘고 글리프 메시는 클립 안이면 잘리지 않은 것으로 본다.
    #[test]
    fn error_band_keeps_its_height_and_exposes_cut_text() {
        let long_words = format!(
            "collect_status failed: {}",
            "the index file is corrupt and cannot be read ".repeat(30)
        );
        let long_path = format!("/{}", "nested-directory-name/".repeat(60));
        // (사례, 오류, 화면 폭, 잘림). 다 보이는 대조 폭은 호스트가 보내는 정수 물리 px이다
        // (클립 끝이 반 픽셀이면 원점에 따라 호스트가 끝 열을 자를 수 있어 잘림이다).
        let cases: [(&str, &str, f32, bool); 8] = [
            ("가 긴 공백 문자열", long_words.as_str(), 900.0, true),
            ("나 공백 없는 긴 경로", long_path.as_str(), 900.0, true),
            ("다 두 줄 개행", "first\nsecond", 900.0, false),
            (
                "마 다섯 줄 개행",
                "one\ntwo\nthree\nfour\nfive",
                900.0,
                true,
            ),
            ("라 좁은 폭", "bad index", 40.0, true),
            ("바 클립 경계", "f", 54.4375, true),
            ("바 대조", "f", 55.0, false),
            ("사 레이아웃 상자만 넘음", "1", 56.0, false),
        ];
        let zz = &ZOOMS[1];
        for (name, theme, ink) in themes_at(zz.z) {
            for (case, err, width, cut) in cases {
                let msg = format!("{name} ({case})");
                assert_theme_premise(&msg, &theme, zz, ink);
                let ctx = paint_probe::probe_context();
                let f = band_frame(&ctx, &theme, err, width, Vec::new(), 0.0);
                assert_eq!(f.out.pixels_per_point, 1.0, "{msg}: ppp");
                let painted = paint_probe::collect(&ctx, &f.out);
                let band = painted.rect_with_fill(&msg, theme.tint_danger_bg().to_egui());
                assert_eq!(band.height(), zz.h, "{msg}: 띠 {}", paint_probe_rect(band));
                assert_eq!(f.next_top, band.top() + zz.h, "{msg}: 본문 시작 y");
                let clip = Rect::from_min_max(
                    egui::pos2(band.left() + zz.start - 1.0, band.top()),
                    egui::pos2(band.right() - zz.pad, band.bottom()),
                )
                .intersect(f.panel_clip);

                if case.starts_with("라") {
                    assert!(
                        painted.texts.iter().all(|t| t.text != err),
                        "{msg}: 글자 영역이 없으면 오류 글자를 그리지 않는다"
                    );
                    assert!(!painted.paths.is_empty(), "{msg}: 아이콘은 그린다");
                    let galley = ctx.fonts_mut(|fonts| {
                        fonts.layout_no_wrap(err.to_owned(), prop(zz.text), ink)
                    });
                    let pos = egui::pos2(clip.left(), band.top());
                    assert!(
                        !text_fits_clip(&ctx, &galley, pos, clip),
                        "{msg}: 글자 영역 {} 폭 0 이하는 잘림",
                        paint_probe_rect(clip)
                    );
                } else {
                    let text = painted.text(&msg, err);
                    assert_eq!(
                        text.clip,
                        clip,
                        "{msg}: 글자 클립 {}",
                        paint_probe_rect(text.clip)
                    );
                    let mesh = text
                        .galley
                        .mesh_bounds
                        .translate(text.pos.round_to_pixels(1.0).to_vec2());
                    println!(
                        "{msg}: 원점 ({}, {}), 레이아웃 오른쪽 {}, mesh {}, 클립 {}",
                        text.pos.x,
                        text.pos.y,
                        text.pos.x + text.galley.rect.max.x,
                        paint_probe_rect(mesh),
                        paint_probe_rect(text.clip)
                    );
                    if case.starts_with("다") {
                        assert!(
                            mesh.min.y >= text.clip.min.y && mesh.max.y <= text.clip.max.y,
                            "{msg}: 두 줄 mesh {}가 띠 세로 클립 안",
                            paint_probe_rect(mesh)
                        );
                        let rows = text
                            .galley
                            .rows
                            .iter()
                            .filter(|r| !r.visuals.mesh.vertices.is_empty())
                            .count();
                        assert_eq!(rows, 2, "{msg}: 글리프 메시가 있는 행 수");
                    }
                    if case.starts_with("마") {
                        assert!(
                            mesh.max.y > text.clip.max.y,
                            "{msg}: 전제 — mesh {}가 띠 세로 경계를 넘는다",
                            paint_probe_rect(mesh)
                        );
                    }
                    if case.starts_with("바") {
                        let layout_right = text.pos.x + text.galley.rect.max.x;
                        assert!(
                            layout_right <= text.clip.max.x,
                            "{msg}: 전제 — 레이아웃 오른쪽 {layout_right}이 논리 클립 안"
                        );
                        let px_right = text.clip.max.x.round();
                        if cut {
                            assert!(
                                mesh.max.x > px_right,
                                "{msg}: 전제 — mesh 오른쪽 {}이 물리 픽셀 클립 {px_right} 밖",
                                mesh.max.x
                            );
                        } else {
                            assert!(
                                mesh.max.x <= px_right,
                                "{msg}: 대조 — mesh 오른쪽 {}이 물리 픽셀 클립 {px_right} 안",
                                mesh.max.x
                            );
                        }
                    }
                    if case.starts_with("사") {
                        let layout_right = text.pos.x + text.galley.rect.max.x;
                        let px_right = text.clip.max.x.round();
                        assert!(
                            layout_right > px_right,
                            "{msg}: 전제 — 레이아웃 오른쪽 {layout_right}이 물리 픽셀 클립 {px_right} 밖"
                        );
                        assert!(
                            mesh.max.x <= px_right,
                            "{msg}: 전제 — mesh 오른쪽 {}이 물리 픽셀 클립 {px_right} 안",
                            mesh.max.x
                        );
                    }
                    assert_eq!(
                        !text_fits_clip(&ctx, &text.galley, text.pos, text.clip),
                        cut,
                        "{msg}: 잘림 판정"
                    );
                }
                assert_eq!(
                    hover_shows_tooltip(&theme, err, width),
                    cut,
                    "{msg}: hover 툴팁의 원문"
                );
            }
        }
    }

    /// pixels-per-point가 2의 거듭제곱이 아니면 호스트가 표면 원점만큼 옮긴 뒤의 scissor 경계를
    /// 알 수 없으므로, 오른쪽 끝이 물리 픽셀 클립에서 한 픽셀 안인 오류는 잘린 것으로 보고 hover
    /// 툴팁으로 원문을 보인다. 2의 거듭제곱이면 경계에 닿아도 다 보인다(배율 1은 T3).
    #[test]
    fn error_band_treats_the_uncertain_pixel_edge_as_cut() {
        let wide_w = format!("repo lost at /segment/{}i", "w".repeat(101));
        let wide_a = format!("repo lost at /segment/{}i", "a".repeat(124));
        // (사례, 배율 번호, ppp, 오류, 화면 폭(None이면 메시 오른쪽에 클립을 맞춘 폭), 잘림)
        type EdgeCase<'a> = (&'a str, usize, f32, &'a str, Option<f32>, bool);
        let cases: [EdgeCase; 5] = [
            (
                "가 경계 바로 밖",
                0,
                1.25,
                wide_w.as_str(),
                Some(952.0),
                true,
            ),
            (
                "나 경계에 닿음",
                1,
                1.75,
                wide_a.as_str(),
                Some(952.0),
                true,
            ),
            ("다 원점 반올림", 0, 1.25, "bad index", Some(86.0), true),
            ("라 클립 반올림", 0, 1.25, "bad index", Some(86.4375), true),
            ("마 2배 경계에 닿음", 1, 2.0, "f", None, false),
        ];
        // 물리 px로 잰 (물리 픽셀 클립 오른쪽 − 메시 오른쪽).
        let right_room =
            |text: &paint_probe::PaintedText, ppp: f32, round_origin: bool, round_clip: bool| {
                let origin = if round_origin {
                    text.pos.round_to_pixels(ppp)
                } else {
                    text.pos
                };
                let mesh = text.galley.mesh_bounds.translate(origin.to_vec2());
                let edge = text.clip.max.x * ppp;
                let edge = if round_clip { edge.round() } else { edge };
                edge - mesh.max.x * ppp
            };
        for (case, zi, ppp, err, width, cut) in cases {
            let zz = &ZOOMS[zi];
            let [(name, theme, ink), _] = themes_at(zz.z);
            let msg = format!("{name} ({case}) 배율 {} ppp {ppp}", zz.z);
            assert_theme_premise(&msg, &theme, zz, ink);
            let width = width.unwrap_or_else(|| {
                let ctx = paint_probe::probe_context();
                let f = band_frame_at(&ctx, &theme, err, 900.0, ppp, Vec::new(), 0.0);
                let painted = paint_probe::collect(&ctx, &f.out);
                let text = painted.text(&msg, err);
                let origin = text.pos.round_to_pixels(ppp);
                text.galley.mesh_bounds.translate(origin.to_vec2()).max.x + zz.pad
            });
            let ctx = paint_probe::probe_context();
            let f = band_frame_at(&ctx, &theme, err, width, ppp, Vec::new(), 0.0);
            assert_eq!(f.out.pixels_per_point, ppp, "{msg}: ppp");
            let painted = paint_probe::collect(&ctx, &f.out);
            let text = painted.text(&msg, err);
            let room = right_room(text, ppp, true, true);
            println!(
                "{msg}: 폭 {width}, 원점 ({}, {}), 클립 {}, 오른쪽 여유 {room}px",
                text.pos.x,
                text.pos.y,
                paint_probe_rect(text.clip)
            );
            if case.starts_with("가") {
                assert!(
                    room.abs() <= 1.0,
                    "{msg}: 전제 — 오른쪽 여유 {room}px가 경계에서 한 픽셀 안"
                );
            } else if case.starts_with("마") {
                assert_eq!(
                    room, 0.0,
                    "{msg}: 전제 — 메시 오른쪽이 물리 픽셀 클립에 닿는다"
                );
            } else {
                assert!(
                    (0.0..=1.0).contains(&room),
                    "{msg}: 전제 — 오른쪽 여유 {room}px가 0 이상 한 픽셀 이하"
                );
            }
            if case.starts_with("다") {
                let unrounded = right_room(text, ppp, false, true);
                assert!(
                    unrounded > 1.0,
                    "{msg}: 전제 — 원점을 반올림하지 않으면 여유 {unrounded}px가 한 픽셀을 넘는다"
                );
            }
            if case.starts_with("라") {
                let unrounded = right_room(text, ppp, true, false);
                assert!(
                    unrounded > 1.0,
                    "{msg}: 전제 — 클립을 반올림하지 않으면 여유 {unrounded}px가 한 픽셀을 넘는다"
                );
            }
            assert_eq!(
                !text_fits_clip(&ctx, &text.galley, text.pos, text.clip),
                cut,
                "{msg}: 잘림 판정"
            );
            assert_eq!(
                hover_shows_tooltip_at(&theme, err, width, ppp),
                cut,
                "{msg}: hover 툴팁의 원문"
            );
        }
    }

    /// 호스트 합성 모의. 메시와 클립을 표면 원점 `origin`(물리 px)의 `/ ppp`만큼 옮긴 뒤
    /// `(v × ppp).round()`로 scissor를 만들고, 메시가 덮는 픽셀 중심이 scissor 밖에 있는 변을
    /// [왼쪽, 오른쪽, 위, 아래]로 돌려준다. `clip`은 판정과 따로 바꿔 볼 수 있게 받는다.
    /// 덮는 픽셀은 중심이 [시작, 끝) 안인 것이다. 시작 변 위에 놓인 중심은 덮인 것으로 센다.
    fn host_cut_edges(
        text: &paint_probe::PaintedText,
        clip: Rect,
        ppp: f32,
        origin: egui::Vec2,
    ) -> [bool; 4] {
        let mesh = text
            .galley
            .mesh_bounds
            .translate(text.pos.round_to_pixels(ppp).to_vec2());
        let off = origin / ppp;
        let place = |v: f32, o: f32| (v + o) * ppp;
        let scissor = |v: f32, o: f32| ((v + o) * ppp).round();
        [
            (place(mesh.min.x, off.x) - 0.5).ceil() < scissor(clip.min.x, off.x),
            place(mesh.max.x, off.x) > scissor(clip.max.x, off.x) + 0.5,
            (place(mesh.min.y, off.y) - 0.5).ceil() < scissor(clip.min.y, off.y),
            place(mesh.max.y, off.y) > scissor(clip.max.y, off.y) + 0.5,
        ]
    }

    /// 호스트의 표면 원점은 분수 물리 픽셀일 수 있다. 첫 글리프가 글자 시작에 붙어 있어도
    /// 글자 클립 왼쪽이 한 물리 픽셀 바깥이라 어떤 원점에서도 첫 열이 잘리지 않고, 판정도
    /// 다 보임(툴팁 없음)으로 호스트와 맞는다. 클립을 글자 시작에 두면 같은 원점에서 첫 열이 잘린다.
    #[test]
    fn error_band_keeps_the_first_glyph_inside_the_host_scissor() {
        // (사례, 배율 번호, ppp, 오류, 물리 폭, 첫 열이 잘리던 원점 x)
        let cases: [(&str, usize, f32, &str, f32, f32); 2] = [
            ("가 ppp 1.1", 0, 1.1, "bad index", 95.0, 0.45),
            ("나 ppp 0.75", 0, 0.75, "f", 61.0, 0.25),
        ];
        let origins = [0.0f32, 7.0, 0.25, 0.45, 0.5, 0.75, 14.45];
        for (case, zi, ppp, err, width_px, cut_at) in cases {
            let zz = &ZOOMS[zi];
            let [(name, theme, ink), _] = themes_at(zz.z);
            let msg = format!("{name} ({case}) 배율 {}", zz.z);
            assert_theme_premise(&msg, &theme, zz, ink);
            let width = width_px / ppp;
            let ctx = paint_probe::probe_context();
            let f = band_frame_at(&ctx, &theme, err, width, ppp, Vec::new(), 0.0);
            assert_eq!(f.out.pixels_per_point, ppp, "{msg}: ppp");
            let painted = paint_probe::collect(&ctx, &f.out);
            let text = painted.text(&msg, err);
            let mesh_left = text
                .galley
                .mesh_bounds
                .translate(text.pos.round_to_pixels(ppp).to_vec2())
                .min
                .x;
            println!(
                "{msg}: 폭 {width}, 원점 ({}, {}), 메시 왼쪽 {mesh_left}, 클립 {}",
                text.pos.x,
                text.pos.y,
                paint_probe_rect(text.clip)
            );
            assert!(
                ((text.pos.x - text.clip.min.x) * ppp - 1.0).abs() <= 1.0e-3,
                "{msg}: 글자 클립 왼쪽 {}이 글자 시작 {}보다 한 물리 픽셀 바깥",
                text.clip.min.x,
                text.pos.x
            );
            let at_start =
                Rect::from_min_max(egui::pos2(text.pos.x, text.clip.min.y), text.clip.max);
            assert_eq!(
                (mesh_left * ppp).round(),
                (text.pos.x * ppp).round(),
                "{msg}: 전제 — 첫 글리프가 글자 시작에 붙어 있다"
            );
            assert!(
                host_cut_edges(text, at_start, ppp, vec2(cut_at, 0.0))[0],
                "{msg}: 전제 — 클립을 글자 시작에 두면 원점 x {cut_at}에서 첫 열이 잘린다"
            );
            for ox in origins {
                for oy in origins {
                    let cut = host_cut_edges(text, text.clip, ppp, vec2(ox, oy));
                    assert_eq!(
                        cut, [false; 4],
                        "{msg}: 원점 ({ox}, {oy})에서 호스트가 자르는 변 [왼, 오, 위, 아래]"
                    );
                }
            }
            assert!(
                text_fits_clip(&ctx, &text.galley, text.pos, text.clip),
                "{msg}: 잘림 판정 — 호스트와 같이 다 보임"
            );
            assert!(
                !hover_shows_tooltip_at(&theme, err, width, ppp),
                "{msg}: 다 보이므로 hover 툴팁이 없다"
            );
        }
    }

    /// 판정은 변 위에 놓인 픽셀 중심을 덮인 것으로 본다. (가)·(나) 메시 시작이 넓힌 클립
    /// 왼쪽과 같으면(글자 시작 왼쪽으로 한 물리 픽셀 나가는 `j`·`/`) 원점 소수부 0.5에서 첫 열이
    /// 잘리므로 잘림이다. (다) ppp 1 `j`의 왼쪽 꼬리는 넓힌 클립 안이라 정수 원점에서는 다 그려지지만
    /// 판정은 같은 동점이라 잘림이다. (라) 메시 시작이 반올림 전 경계보다 뒤이면 반올림한 경계와
    /// 같아도 다 보인다. (마)~(사) 2의 거듭제곱 ppp라도 오른쪽 클립 끝이 정수 물리 픽셀이 아니면
    /// 호스트가 다른 픽셀에서 자를 수 있어 한 픽셀 여유를 둔다.
    #[test]
    fn error_band_counts_the_pixel_center_on_an_edge_as_covered() {
        let wide_107 = format!("repo lost at /segment/{}f", "w".repeat(107));
        let wide_24 = format!("repo lost at /segment/{}f", "w".repeat(24));
        // (사례, 배율 번호, ppp, 오류, 물리 폭, 첫 열·끝 열이 잘리는 원점(물리 px), 잘림)
        type EdgeTie<'a> = (&'a str, usize, f32, &'a str, f32, Option<(f32, f32)>, bool);
        let cases: [EdgeTie; 7] = [
            ("가 왼쪽 동점 j", 1, 0.75, "j", 42.0, Some((7.5, 0.0)), true),
            (
                "나 왼쪽 동점 /f",
                1,
                1.0,
                "/f",
                900.0,
                Some((0.5, 0.0)),
                true,
            ),
            (
                "다 ppp 1 j 꼬리",
                1,
                1.0,
                "j",
                952.0,
                Some((204.5, 133.0)),
                true,
            ),
            ("라 반올림 전 경계 뒤 j", 1, 1.1, "j", 990.0, None, false),
            (
                "마 ppp 0.125 오른쪽 반 픽셀",
                0,
                0.125,
                wide_107.as_str(),
                119.0,
                Some((190.875, 160.875)),
                true,
            ),
            (
                "바 ppp 0.5 오른쪽 반 픽셀",
                2,
                0.5,
                wide_24.as_str(),
                251.0,
                Some((710.75, 853.75)),
                true,
            ),
            ("사 ppp 0.5 좁은 j", 2, 0.5, "j", 32.0, None, true),
        ];
        let whole = [0.0f32, 7.0, 204.0];
        let fracs = [0.1f32, 0.25, 0.37, 0.45, 0.5, 0.63, 0.75, 0.9];
        for (case, zi, ppp, err, width_px, cut_at, cut) in cases {
            let zz = &ZOOMS[zi];
            let [(name, theme, ink), _] = themes_at(zz.z);
            let msg = format!("{name} ({case}) 배율 {} ppp {ppp}", zz.z);
            assert_theme_premise(&msg, &theme, zz, ink);
            let width = width_px / ppp;
            let ctx = paint_probe::probe_context();
            let f = band_frame_at(&ctx, &theme, err, width, ppp, Vec::new(), 0.0);
            assert_eq!(f.out.pixels_per_point, ppp, "{msg}: ppp");
            let painted = paint_probe::collect(&ctx, &f.out);
            let text = painted.text(&msg, err);
            let mesh = text
                .galley
                .mesh_bounds
                .translate(text.pos.round_to_pixels(ppp).to_vec2());
            println!(
                "{msg}: 폭 {width}, 원점 ({}, {}), 메시 {}, 클립 {}",
                text.pos.x,
                text.pos.y,
                paint_probe_rect(mesh),
                paint_probe_rect(text.clip)
            );
            let any_cut = |edge: usize| {
                (0..60).any(|k| {
                    fracs.iter().any(|fr| {
                        let o = (k * 7) as f32 + fr;
                        host_cut_edges(text, text.clip, ppp, vec2(o, o))[edge]
                    })
                })
            };
            if case.starts_with("가") || case.starts_with("나") || case.starts_with("다") {
                assert_eq!(
                    mesh.min.x * ppp,
                    text.clip.min.x * ppp,
                    "{msg}: 전제 — 메시 시작이 넓힌 클립 왼쪽(반올림 전)과 같다"
                );
                assert!(
                    mesh.min.x < text.pos.x,
                    "{msg}: 전제 — 글리프가 글자 시작 {} 왼쪽으로 나간다",
                    text.pos.x
                );
            }
            if case.starts_with("다") {
                for ox in whole {
                    for oy in whole {
                        assert_eq!(
                            host_cut_edges(text, text.clip, ppp, vec2(ox, oy)),
                            [false; 4],
                            "{msg}: 정수 원점 ({ox}, {oy})에서는 왼쪽 꼬리까지 다 그려진다"
                        );
                    }
                }
            }
            if case.starts_with("라") {
                let edge = text.clip.min.x * ppp;
                assert!(
                    mesh.min.x * ppp > edge && mesh.min.x * ppp == edge.round(),
                    "{msg}: 전제 — 메시 시작 {}이 반올림 전 경계 {edge} 뒤이고 반올림한 경계와 같다",
                    mesh.min.x * ppp
                );
                assert!(
                    !(0..4).any(any_cut),
                    "{msg}: 어떤 원점에서도 호스트가 자르지 않는다"
                );
            }
            if case.starts_with("마") || case.starts_with("바") || case.starts_with("사") {
                let edge = text.clip.max.x * ppp;
                assert_ne!(
                    edge.fract(),
                    0.0,
                    "{msg}: 전제 — 오른쪽 클립 끝 {edge}px가 정수 물리 픽셀이 아니다"
                );
                assert!(
                    mesh.max.x * ppp <= edge.round(),
                    "{msg}: 전제 — 메시 끝 {}이 반올림한 클립 끝 {} 안(여유 0이면 다 보임)",
                    mesh.max.x * ppp,
                    edge.round()
                );
                assert!(
                    any_cut(1),
                    "{msg}: 전제 — 호스트가 오른쪽 끝 열을 자르는 원점이 있다"
                );
            }
            if let Some((ox, oy)) = cut_at {
                let edges = host_cut_edges(text, text.clip, ppp, vec2(ox, oy));
                let side = if case.starts_with("마") || case.starts_with("바") {
                    1
                } else {
                    0
                };
                assert!(
                    edges[side],
                    "{msg}: 전제 — 원점 ({ox}, {oy})에서 호스트가 자르는 변 {edges:?}"
                );
            }
            assert_eq!(
                !text_fits_clip(&ctx, &text.galley, text.pos, text.clip),
                cut,
                "{msg}: 잘림 판정"
            );
            assert_eq!(
                hover_shows_tooltip_at(&theme, err, width, ppp),
                cut,
                "{msg}: hover 툴팁의 원문"
            );
        }
    }

    /// 호스트는 메시와 클립 경계에 같은 표면 원점을 f32로 더한다. ppp가 1·0.75보다 한 f32 간격
    /// 작으면 로컬에서는 메시 시작이 클립 경계보다 아주 조금(1/64 px 미만) 뒤지만, 창 가운데에
    /// 놓인 원점을 더하면 그 차이가 사라져 첫 열이 잘린다. 그래서 잘림으로 보고 툴팁을 붙인다.
    /// 1/64 px 이상 뒤인 경우(ppp 1.1 `j`의 0.4 px)는 다 보인다
    /// (`error_band_counts_the_pixel_center_on_an_edge_as_covered` (라)).
    #[test]
    fn error_band_keeps_a_start_margin_the_host_origin_cannot_erase() {
        // 팝업 선언 960×640pt, 콘텐츠 여백 4pt를 창 가운데에 놓는 호스트 배치식.
        const POPUP: (f32, f32) = (960.0, 640.0);
        const MARGIN: f32 = 4.0;
        // (사례, ppp, 창 물리 크기)
        let cases: [(&str, f32, (f32, f32)); 2] = [
            (
                "가 ppp 1 − 1ulp",
                f32::from_bits(0x3f7f_ffff),
                (2001.0, 1001.0),
            ),
            (
                "나 ppp 0.75 − 1ulp",
                f32::from_bits(0x3f3f_ffff),
                (1601.0, 1001.0),
            ),
        ];
        let zz = &ZOOMS[1];
        let [(name, theme, ink), _] = themes_at(zz.z);
        for (case, ppp, (win_w, win_h)) in cases {
            let msg = format!("{name} ({case}) ppp {ppp}");
            assert_theme_premise(&msg, &theme, zz, ink);
            let origin = vec2(
                ((win_w / ppp - POPUP.0) / 2.0 + MARGIN) * ppp,
                ((win_h / ppp - POPUP.1) / 2.0 + MARGIN) * ppp,
            );
            let width_px = ((POPUP.0 - 2.0 * MARGIN) * ppp).round();
            let width = width_px / ppp;
            let ctx = paint_probe::probe_context();
            let f = band_frame_at(&ctx, &theme, "j", width, ppp, Vec::new(), 0.0);
            assert_eq!(f.out.pixels_per_point, ppp, "{msg}: ppp");
            let painted = paint_probe::collect(&ctx, &f.out);
            let text = painted.text(&msg, "j");
            let mesh = text
                .galley
                .mesh_bounds
                .translate(text.pos.round_to_pixels(ppp).to_vec2());
            let room = mesh.min.x * ppp - text.clip.min.x * ppp;
            println!(
                "{msg}: 원점 ({}, {}), 물리 폭 {width_px}, 메시 왼쪽 {}px, 클립 왼쪽 {}px, 차이 {room}px",
                origin.x,
                origin.y,
                mesh.min.x * ppp,
                text.clip.min.x * ppp
            );
            assert!(
                // 판정 여유 상수와 독립인 값으로 잰다. 여유를 이 차이보다 작게 줄이면 아래 잘림 판정이 실패한다.
                room > 0.0 && room < 1.0e-4,
                "{msg}: 전제 — 로컬에서 메시 시작이 클립 경계보다 {room}px(0 초과 1e-4 미만) 뒤"
            );
            assert!(
                host_cut_edges(text, text.clip, ppp, origin)[0],
                "{msg}: 전제 — 원점을 더하면 호스트가 첫 열을 자른다"
            );
            assert!(
                !text_fits_clip(&ctx, &text.galley, text.pos, text.clip),
                "{msg}: 잘림 판정"
            );
            assert!(
                hover_shows_tooltip_at(&theme, "j", width, ppp),
                "{msg}: hover 툴팁의 원문"
            );
        }
    }
}
