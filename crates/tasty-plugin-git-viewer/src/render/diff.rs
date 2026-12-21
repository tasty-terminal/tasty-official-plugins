//! diff의 도구 모음과 이전·이후 줄 번호, 부호, 텍스트를 그린다.
//! 가로 스크롤 너비는 전체 줄의 최댓값으로 고정한다.
//! 줄 배경은 표시 영역과 해당 줄에 필요한 너비 중 큰 값으로 칠한다.

use egui::{Align, Align2, Color32, Layout, Rect, Sense, UiBuilder, vec2};
use tasty_plugin_sdk::Translator;
use tasty_type_appearance::theme::Theme;
use tasty_ui_widgets::{Button, ButtonVariant, ControlSize};

use tasty_git_core::{DiffData, DiffLine, DiffLineKind};

use super::{bottom_separator, empty_line, mono};

/// diff old/new 라인번호 거터 폭(jsx `width: 34`).
const DIFF_GUTTER_W: f32 = 34.0;
/// diff `+`/`-`/context 부호 컬럼 폭(jsx `width: 14`).
const DIFF_SIGN_W: f32 = 14.0;

/// diff 툴바: Back(ghost) + 파일 경로(mono muted). Back 클릭 여부 반환.
pub(super) fn diff_toolbar(
    ui: &mut egui::Ui,
    theme: &Theme,
    tr: &Translator,
    area: Rect,
    diff: Option<&DiffData>,
) -> bool {
    ui.painter()
        .rect_filled(area, 0.0, theme.bg_sidebar().to_egui());
    bottom_separator(ui, theme, area);
    let pad_x = theme.spacing_sm.value();
    let mut cui = ui.new_child(
        UiBuilder::new()
            .max_rect(area.shrink2(vec2(pad_x, 0.0)))
            .layout(Layout::left_to_right(Align::Center)),
    );
    cui.spacing_mut().item_spacing.x = theme.spacing_sm.value();
    let back = Button::new(tr.t("git_viewer.back_to_log"))
        .variant(ButtonVariant::Ghost)
        .size(ControlSize::Sm)
        .show(&mut cui, theme)
        .clicked();
    if let Some(diff) = diff {
        cui.label(
            egui::RichText::new(&diff.file_path)
                .font(mono(theme.font_size_caption.value()))
                .color(theme.text_muted().to_egui()),
        );
    }
    back
}

pub(super) fn draw_diff(
    ui: &mut egui::Ui,
    theme: &Theme,
    tr: &Translator,
    diff: &DiffData,
    width_cache: &mut Option<(f32, f32)>,
    area: Rect,
) {
    ui.painter()
        .rect_filled(area, 0.0, theme.bg_app().to_egui());
    let mut pane = ui.new_child(
        UiBuilder::new()
            .max_rect(area)
            .layout(Layout::top_down(Align::Min)),
    );
    pane.spacing_mut().item_spacing = vec2(0.0, 0.0);
    if diff.hunks.is_empty() {
        empty_line(&mut pane, theme, tr.t("git_viewer.no_changes"));
        return;
    }
    // 각 hunk 헤더의 전체 행 인덱스를 계산한다.
    let mut starts: Vec<usize> = Vec::with_capacity(diff.hunks.len());
    let mut total_rows = 0usize;
    for hunk in &diff.hunks {
        starts.push(total_rows);
        total_rows += 1 + hunk.lines.len();
    }

    // 보이는 줄만 재면 스크롤 범위가 흔들리므로 전체 최장 너비를 캐시한다.
    // 글꼴 크기가 바뀌거나 set_diff가 내용을 바꾸면 다시 계산한다.
    let sz = theme.font_size_caption.value();
    let row_w = match *width_cache {
        Some((cached_sz, w)) if cached_sz == sz => w,
        _ => {
            let w = diff_content_w(&pane, theme, diff, sz);
            *width_cache = Some((sz, w));
            w
        }
    };

    egui::ScrollArea::both()
        .id_salt("gv_diff")
        .scroll_source(egui::scroll_area::ScrollSource {
            drag: egui::scroll_area::DragScroll::Never,
            ..Default::default()
        })
        .auto_shrink([false, false])
        .show_rows(&mut pane, diff_row_h(theme), total_rows, |ui, row_range| {
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
            for row in row_range {
                // flat 행 → (hunk, 헤더 | 라인). `starts` 는 오름차순이라 이분 탐색.
                let h = starts
                    .partition_point(|&start| start <= row)
                    .wrapping_sub(1);
                let (Some(hunk), Some(start)) = (diff.hunks.get(h), starts.get(h)) else {
                    continue;
                };
                let off = row - start;
                ui.push_id(row, |ui| {
                    if off == 0 {
                        diff_line(ui, theme, DiffRow::hunk(&hunk.header), row_w);
                    } else if let Some(line) = hunk.lines.get(off - 1) {
                        diff_line(ui, theme, DiffRow::line(line), row_w);
                    }
                });
            }
        });
}

/// hunk 헤더와 일반 줄에 같은 높이를 사용한다.
fn diff_row_h(theme: &Theme) -> f32 {
    (theme.font_size_caption.value() * 1.65).round()
}

/// hunk 헤더를 포함한 전체 줄에서 필요한 최대 너비를 구한다.
fn diff_content_w(ui: &egui::Ui, theme: &Theme, diff: &DiffData, sz: f32) -> f32 {
    let p = ui.painter();
    let mut w = 0.0f32;
    for hunk in &diff.hunks {
        w = w.max(diff_min_w(p, theme, &hunk.header, sz));
        for line in &hunk.lines {
            w = w.max(diff_min_w(p, theme, &line.content, sz));
        }
    }
    w
}

/// 줄 번호 두 칸·부호·텍스트·여백을 포함한 한 줄의 너비.
fn diff_min_w(p: &egui::Painter, theme: &Theme, text: &str, sz: f32) -> f32 {
    DIFF_GUTTER_W * 2.0
        + DIFF_SIGN_W
        + p.layout_no_wrap(text.to_owned(), mono(sz), Color32::PLACEHOLDER)
            .rect
            .width()
        + theme.spacing_md.value()
}

/// diff 한 줄의 렌더 입력 — hunk 헤더와 일반 라인을 한 모양으로 다룬다.
struct DiffRow<'a> {
    kind: DiffLineKind,
    is_hunk: bool,
    old_no: Option<u32>,
    new_no: Option<u32>,
    text: &'a str,
}

impl<'a> DiffRow<'a> {
    fn hunk(header: &'a str) -> Self {
        Self {
            kind: DiffLineKind::Context,
            is_hunk: true,
            old_no: None,
            new_no: None,
            text: header,
        }
    }

    fn line(line: &'a DiffLine) -> Self {
        Self {
            kind: line.kind,
            is_hunk: false,
            old_no: line.old_lineno,
            new_no: line.new_lineno,
            text: &line.content,
        }
    }
}

/// diff 한 행의 잉크와 채움. 그리기 호출은 이 값만 받는다.
/// 정본: tasty-page `vendor/ui_kits/terminal/overlays/git_viewer.jsx` `DiffLine`.
/// 채움은 component `git-diff-{hunk,add,del}-bg` 토큰이다.
#[derive(Debug, Clone, Copy, PartialEq)]
struct DiffRowInk {
    /// 본문과 `+`/`-` 부호의 잉크.
    text: Color32,
    /// 줄 번호 잉크. hunk 머리는 번호를 그리지 않는다.
    number: Color32,
    /// 행 채움. context 행은 채우지 않는다.
    fill: Option<Color32>,
}

fn diff_row_ink(theme: &Theme, is_hunk: bool, kind: DiffLineKind) -> DiffRowInk {
    let (text, number, fill) = match (is_hunk, kind) {
        (true, _) => (
            theme.accent_info_raised(),
            theme.text_muted(),
            Some(theme.git_diff_hunk_bg()),
        ),
        (false, DiffLineKind::Addition) => (
            theme.accent_success_raised(),
            theme.text_muted_raised(),
            Some(theme.git_diff_add_bg()),
        ),
        (false, DiffLineKind::Deletion) => (
            theme.accent_danger_raised(),
            theme.text_muted_raised(),
            Some(theme.git_diff_del_bg()),
        ),
        (false, DiffLineKind::Context) => (theme.text_primary(), theme.text_muted(), None),
    };
    DiffRowInk {
        text: text.to_egui(),
        number: number.to_egui(),
        fill: fill.map(|c| c.to_egui()),
    }
}

/// diff 한 줄: gutter(old/new) + sign + text. hunk 헤더 밴드 / ± 라인 tint.
fn diff_line(ui: &mut egui::Ui, theme: &Theme, row: DiffRow<'_>, row_w: f32) {
    let DiffRow {
        kind,
        is_hunk,
        old_no,
        new_no,
        text,
    } = row;
    let sz = theme.font_size_caption.value();
    let h = diff_row_h(theme);
    // 모든 행에 같은 전체 너비를 할당해 스크롤 범위를 유지한다.
    let avail = ui.available_width();
    let full_w = avail.max(row_w);
    let (rect, _) = ui.allocate_exact_size(vec2(full_w, h), Sense::hover());
    let ink = diff_row_ink(theme, is_hunk, kind);
    if let Some(fill) = ink.fill {
        // 배경은 최소한 표시 영역을 채우고, 긴 줄이면 해당 줄 너비까지 늘린다.
        let band_w = avail.max(diff_min_w(ui.painter(), theme, text, sz));
        ui.painter()
            .rect_filled(Rect::from_min_size(rect.min, vec2(band_w, h)), 0.0, fill);
    }
    let p = ui.painter();
    let cy = rect.center().y;
    if !is_hunk {
        let old_s = old_no.map(|n| n.to_string()).unwrap_or_default();
        let new_s = new_no.map(|n| n.to_string()).unwrap_or_default();
        p.text(
            egui::pos2(rect.left() + DIFF_GUTTER_W - 6.0, cy),
            Align2::RIGHT_CENTER,
            old_s,
            mono(sz),
            ink.number,
        );
        p.text(
            egui::pos2(rect.left() + DIFF_GUTTER_W * 2.0 - 8.0, cy),
            Align2::RIGHT_CENTER,
            new_s,
            mono(sz),
            ink.number,
        );
        let sign = match kind {
            DiffLineKind::Addition => "+",
            DiffLineKind::Deletion => "-",
            DiffLineKind::Context => "",
        };
        // 부호는 추가·삭제를 가르는 글자라 본문과 같은 줄 잉크로 그린다.
        p.text(
            egui::pos2(rect.left() + DIFF_GUTTER_W * 2.0 + DIFF_SIGN_W * 0.5, cy),
            Align2::CENTER_CENTER,
            sign,
            mono(sz),
            ink.text,
        );
    }
    let text_x = rect.left() + DIFF_GUTTER_W * 2.0 + DIFF_SIGN_W;
    p.text(
        egui::pos2(text_x, cy),
        Align2::LEFT_CENTER,
        text,
        mono(sz),
        ink.text,
    );
}

#[cfg(test)]
mod tests {
    use super::super::paint_probe::{self, Painted};
    use super::*;
    use egui::Pos2;
    use tasty_git_core::DiffHunk;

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

    /// 줄 번호는 행 바탕의 text-muted 셀을 쓴다.
    /// Latte는 text_muted와 text_muted_raised를 가르고, Mocha는 text_muted_raised와 text_primary를 가른다.
    #[test]
    fn line_numbers_take_the_muted_cell_of_the_row() {
        let l = latte();
        assert_ne!(l.text_muted(), l.text_muted_raised());
        let m = mocha();
        assert_ne!(m.text_muted_raised(), m.text_primary());
        for t in [m, l] {
            assert_eq!(
                diff_row_ink(&t, false, DiffLineKind::Context).number,
                t.text_muted().to_egui()
            );
            for k in [DiffLineKind::Addition, DiffLineKind::Deletion] {
                assert_eq!(
                    diff_row_ink(&t, false, k).number,
                    t.text_muted_raised().to_egui()
                );
            }
        }
    }

    /// 테마마다 세 component 채움이 서로 다르다. 아래 채움 시험이 행을 가를 수 있다는 전제다.
    #[test]
    fn the_git_diff_fills_differ_from_each_other() {
        for (name, t) in [("mocha", mocha()), ("latte", latte())] {
            let hunk = t.git_diff_hunk_bg().to_egui();
            let add = t.git_diff_add_bg().to_egui();
            let del = t.git_diff_del_bg().to_egui();
            assert_ne!(hunk, add, "{name}: hunk와 추가 채움");
            assert_ne!(hunk, del, "{name}: hunk와 삭제 채움");
            assert_ne!(add, del, "{name}: 추가와 삭제 채움");
        }
    }

    /// 채움은 각 행의 component `git-diff-*-bg` 토큰이고 context 행은 채우지 않는다.
    #[test]
    fn row_fills_read_the_git_diff_tokens() {
        for t in [mocha(), latte()] {
            assert_eq!(
                diff_row_ink(&t, true, DiffLineKind::Context).fill,
                Some(t.git_diff_hunk_bg().to_egui())
            );
            assert_eq!(
                diff_row_ink(&t, false, DiffLineKind::Addition).fill,
                Some(t.git_diff_add_bg().to_egui())
            );
            assert_eq!(
                diff_row_ink(&t, false, DiffLineKind::Deletion).fill,
                Some(t.git_diff_del_bg().to_egui())
            );
            assert_eq!(diff_row_ink(&t, false, DiffLineKind::Context).fill, None);
        }
    }

    /// 줄 잉크는 -raised accent이고 context는 text_primary다.
    /// Mocha는 기본 accent와 -raised가 같아 -raised 판별은 Latte가 맡고,
    /// Latte는 text_primary와 text_muted_raised가 같아 context 본문 판별은 Mocha가 맡는다.
    #[test]
    fn line_ink_is_the_raised_accent() {
        let l = latte();
        assert_ne!(l.accent_info_raised(), l.accent_info());
        assert_ne!(l.accent_success_raised(), l.accent_success());
        assert_ne!(l.accent_danger_raised(), l.accent_danger());
        let m = mocha();
        assert_ne!(m.text_primary(), m.text_muted_raised());
        for t in [m, l] {
            assert_eq!(
                diff_row_ink(&t, true, DiffLineKind::Context).text,
                t.accent_info_raised().to_egui()
            );
            assert_eq!(
                diff_row_ink(&t, false, DiffLineKind::Addition).text,
                t.accent_success_raised().to_egui()
            );
            assert_eq!(
                diff_row_ink(&t, false, DiffLineKind::Deletion).text,
                t.accent_danger_raised().to_egui()
            );
            assert_eq!(
                diff_row_ink(&t, false, DiffLineKind::Context).text,
                t.text_primary().to_egui()
            );
        }
    }

    const HUNK: &str = "@@ -10,2 +20,2 @@";
    const KEPT: &str = "kept_body";
    const GONE: &str = "gone_body";
    const CAME: &str = "came_body";

    /// hunk 하나에 context·삭제·추가 줄이 하나씩 있다. 본문과 줄 번호는 서로 겹치지 않는다.
    fn sample_diff() -> DiffData {
        let line = |kind, content: &str, old, new| DiffLine {
            kind,
            content: content.to_owned(),
            old_lineno: old,
            new_lineno: new,
        };
        DiffData {
            file_path: "src/lib.rs".to_owned(),
            hunks: vec![DiffHunk {
                header: HUNK.to_owned(),
                lines: vec![
                    line(DiffLineKind::Context, KEPT, Some(10), Some(20)),
                    line(DiffLineKind::Deletion, GONE, Some(11), None),
                    line(DiffLineKind::Addition, CAME, None, Some(21)),
                ],
            }],
        }
    }

    fn paint_frame(
        ctx: &egui::Context,
        theme: &Theme,
        diff: &DiffData,
        width_cache: &mut Option<(f32, f32)>,
    ) -> Painted {
        let tr = Translator::load(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("lang"),
            "en",
        );
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 600.0))),
            ..Default::default()
        };
        let mut out = ctx.run_pass(input, |ctx| {
            ctx.root_ui(|root_ui| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(root_ui, |ui| {
                        let area = ui.max_rect();
                        draw_diff(ui, theme, &tr, diff, width_cache, area);
                    })
            });
        });
        out.textures_delta.clear();
        paint_probe::collect(ctx, &out)
    }

    /// 그리기 호출이 `diff_row_ink`의 값을 쓴다. 같은 Context·diff·너비 캐시로 Mocha 다음 Latte를 그리고,
    /// 프레임마다 그 테마로 글자의 유효 글리프 색·불투명도와 행별 채움을 본다.
    /// 채움은 본문 글자 아래에 칠해지는 순서의 스택(`paint_probe`)과 사각형 채움 보완 검사로 본다.
    #[test]
    fn painted_rows_use_the_row_ink() {
        let ctx = paint_probe::probe_context();
        let diff = sample_diff();
        let mut width_cache = None;
        for (name, theme) in [("mocha", mocha()), ("latte", latte())] {
            let painted = paint_frame(&ctx, &theme, &diff, &mut width_cache);
            for t in &painted.texts {
                assert_eq!(t.opacity_factor, 1.0, "{name}: '{}' opacity", t.text);
            }
            let find = |s: &str| painted.text(name, s);
            let hunk = diff_row_ink(&theme, true, DiffLineKind::Context);
            let ctx_ink = diff_row_ink(&theme, false, DiffLineKind::Context);
            let del = diff_row_ink(&theme, false, DiffLineKind::Deletion);
            let add = diff_row_ink(&theme, false, DiffLineKind::Addition);
            let expected = [
                (HUNK, hunk.text, theme.accent_info_raised().to_egui()),
                (KEPT, ctx_ink.text, theme.text_primary().to_egui()),
                (GONE, del.text, theme.accent_danger_raised().to_egui()),
                ("-", del.text, theme.accent_danger_raised().to_egui()),
                (CAME, add.text, theme.accent_success_raised().to_egui()),
                ("+", add.text, theme.accent_success_raised().to_egui()),
                ("10", ctx_ink.number, theme.text_muted().to_egui()),
                ("20", ctx_ink.number, theme.text_muted().to_egui()),
                ("11", del.number, theme.text_muted_raised().to_egui()),
                ("21", add.number, theme.text_muted_raised().to_egui()),
            ];
            for (s, ink, token) in expected {
                assert_eq!(ink, token, "{name}: '{s}' 행 잉크와 토큰");
                paint_probe::assert_glyph_ink(name, find(s), token);
            }
            // 행 채움: 본문 전체 바탕(well, bg_app) 위에 그 행 tint가 한 겹 칠해진다. context 행은 well뿐이다.
            let well = theme.bg_app().to_egui();
            assert_eq!(well.a(), 255, "{name}: well은 불투명하다");
            for (s, tint, what) in [
                (HUNK, Some(theme.git_diff_hunk_bg().to_egui()), "hunk"),
                (GONE, Some(theme.git_diff_del_bg().to_egui()), "삭제"),
                (CAME, Some(theme.git_diff_add_bg().to_egui()), "추가"),
                (KEPT, None, "context"),
            ] {
                let body = find(s).rect;
                let msg = format!("{name}: {what} 행");
                let stack: Vec<Color32> = std::iter::once(well).chain(tint).collect();
                painted.assert_stack(&msg, body, &stack);
                painted.assert_rect_fill(&msg, body, well, tint);
            }
        }
    }
}
