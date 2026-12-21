//! 이미지의 도구 모음과 캔버스를 플러그인에서 그린다.
//! 문서의 보기·편집 상태에 따라 버튼과 그리기 영역을 구성한다.

/// 빌드 때 만든 아이콘 폴리라인. 런타임에 크기를 맞춰 선으로 그린다.
mod baked_icons {
    include!(concat!(env!("OUT_DIR"), "/plugin_icons.rs"));
}

use egui::emath::GuiRounding as _;
use tasty_plugin_sdk::Translator;
use tasty_plugin_sdk::egui_surface::edit::EditProbe;
use tasty_type_appearance::theme::Theme;
use tasty_ui_widgets::{
    Button, ButtonVariant, ControlSize, IconButton, Input, StateGlyph, StateScreenView,
    state_screen,
};

use crate::doc::{
    DragState, EditState, ImageDoc, LoadFailure, MAX_DECODE_ALLOC, MAX_IMAGE_SIDE, ResizeHandle,
};
use crate::tiled::TiledTexture;

/// 새 이미지 너비 입력칸의 id.
pub(crate) fn new_width_id() -> egui::Id {
    egui::Id::unique("image.new_width")
}

/// 새 이미지 높이 입력칸의 id.
pub(crate) fn new_height_id() -> egui::Id {
    egui::Id::unique("image.new_height")
}

/// Save As 저장 경로 입력칸의 id.
pub(crate) fn save_path_id() -> egui::Id {
    egui::Id::unique("image.save_path")
}

/// 지금 그려지는 팝업의 입력칸이 포커스를 가졌는지. [`draw`]는 새 이미지 팝업과 Save As 중 하나만 그리므로
/// 그 팝업의 입력칸만 본다. 팝업을 닫은 직후에는 옛 입력칸 id 의 포커스가 남아 있을 수 있어 id 만 보지 않는다.
pub(crate) fn field_has_focus(ctx: &egui::Context, doc: &ImageDoc) -> bool {
    let ids = if doc.new_image_popup {
        vec![new_width_id(), new_height_id()]
    } else if doc.save_path_popup {
        vec![save_path_id()]
    } else {
        Vec::new()
    };
    ctx.memory(|m| ids.iter().any(|id| m.has_focus(*id)))
}

/// 입력칸을 [`EditProbe`]로 감싸 그린다. 포커스를 가진 칸이 호스트 편집 요청을 받으면 결과를 정한다.
fn probed_input(
    ui: &mut egui::Ui,
    theme: &Theme,
    input: Input<'_>,
    id: egui::Id,
    buf: &mut String,
) -> egui::Response {
    let probe = EditProbe::begin(ui.ctx(), id, buf, false);
    let resp = input.id(id).show(ui, theme, buf);
    probe.finish(ui.ctx(), buf);
    resp
}

/// Render one frame of the image surface into `ctx`.
pub(crate) fn draw(ctx: &egui::Context, theme: &Theme, tr: &Translator, doc: &mut ImageDoc) {
    // Leave the canvas transparent. The host composites its local focus bed under the shared mesh.
    let mut frame = egui::Frame::new();
    if doc.new_image_popup || doc.save_path_popup {
        frame = frame.fill(theme.bg_panel().to_egui());
    }
    ctx.root_ui(|root_ui| {
        egui::CentralPanel::default()
            .frame(frame)
            .show(root_ui, |ui| {
                #[cfg(test)]
                {
                    probe::reset(ui.ctx());
                }
                if doc.new_image_popup {
                    draw_new_image_popup(ui, theme, tr, doc);
                    return;
                }
                if doc.save_path_popup {
                    draw_save_path_popup(ui, theme, tr, doc);
                    return;
                }

                let toolbar = ui.painter().add(egui::Shape::Noop);
                let pad = theme.spacing_sm.value();
                // 표시 모드와 비율 문구는 프레임 시작 값으로 고정한다. Edit·Cancel 과 줌 버튼은 그리는 도중 문서를
                // 바꾸므로, 고정하지 않으면 툴바의 측정과 그리기가 다른 값을 본다. 바뀐 값은 다음 프레임에 그려진다.
                let editing = doc.is_editing();
                let zoom_pct = zoom_text(doc.zoom);

                ui.add_space(pad);
                draw_toolbar(ui, theme, tr, doc, editing, &zoom_pct);
                ui.add_space(pad);

                // 구분선은 툴바 아래(캔버스 top)에 긋는다. 캔버스 바탕이 획을 덮지 않도록 캔버스 다음에 그린다.
                let sep_y = ui.available_rect_before_wrap().top();
                let mut bar = ui.max_rect();
                bar.max.y = sep_y;
                ui.painter().set(
                    toolbar,
                    egui::Shape::rect_filled(bar, 0.0, theme.bg_panel().to_egui()),
                );
                let sep_x = ui.max_rect().x_range();
                draw_canvas(ui, theme, tr, doc);
                ui.painter().hline(
                    sep_x,
                    sep_y,
                    egui::Stroke::new(
                        theme.border_width.value(),
                        theme.separator.to_egui_premultiplied(),
                    ),
                );
                #[cfg(test)]
                {
                    probe::update(ui.ctx(), |p| p.sep_y = sep_y);
                }
            })
    });
}

/// 보기·편집 툴바. 왼쪽 고정 컨트롤, 캡션, 줌 묶음을 따로 잡은 rect 에 그려 서로 겹치지 않게 하고 줌 묶음의
/// 오른쪽 기준을 늘 표면 오른쪽 끝에 둔다. 한 줄에 다 들어가지 않으면 줌 묶음을 둘째 줄 오른쪽 끝에 둔다.
/// 부모에는 툴바 전체 rect 만 한 번 반영하므로, 표면보다 넓은 왼쪽 컨트롤이 패널과 캔버스를 넓히지 않는다.
fn draw_toolbar(
    ui: &mut egui::Ui,
    theme: &Theme,
    tr: &Translator,
    doc: &mut ImageDoc,
    editing: bool,
    zoom_pct: &str,
) {
    let pad = theme.spacing_sm.value();
    let gap = theme.spacing_xs.value();
    let sm = ControlSize::Sm.height(theme);
    let row = ui.available_rect_before_wrap();
    let (top, row_left, row_right) = (row.top(), row.left(), row.right());

    // 왼쪽 고정 컨트롤을 먼저 그린다. 그래서 Tab 순서가 왼쪽 컨트롤 다음 줌 묶음이다.
    let left_max = egui::Rect::from_min_max(
        egui::pos2(row_left + pad, top),
        egui::pos2(
            row_right.max(row_left + pad),
            top + ui.spacing().interact_size.y,
        ),
    );
    let mut left = ui.new_child(
        egui::UiBuilder::new()
            .id_salt("image.toolbar.left")
            .max_rect(left_max)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    left.spacing_mut().item_spacing.x = gap;
    if editing {
        draw_edit_controls(&mut left, theme, tr, doc);
    } else {
        draw_viewer_controls(&mut left, theme, tr, doc);
    }
    // 마지막 컨트롤의 오른쪽 끝(시작 여백 포함 x). 커서에는 그 뒤 간격이 들어 있어 min_rect 를 쓴다.
    let left_end = left.min_rect().right();
    let left_h = left.min_rect().bottom() - top;

    // 한 줄에 필요한 폭. 왼쪽 컨트롤, 간격 하나, 줌 묶음이다.
    let zoom_w = zoom_group_width(ui, theme, tr, zoom_pct);
    let one_line_width = (left_end + gap + zoom_w).round_ui();
    let one_line = row_right >= one_line_width;
    let zoom_left = (row_right - zoom_w).round_ui();

    // 캡션(보기의 `name (i/n)`)은 왼쪽 컨트롤과 줌 묶음 사이에 남은 구간에 말줄임해 그린다.
    let caption_text = if editing { None } else { viewer_caption(doc) };
    let ellipsis = ui.painter().layout_no_wrap(
        "…".to_owned(),
        egui::FontId::proportional(theme.font_size_caption.value()),
        egui::Color32::PLACEHOLDER,
    );
    let caption_h = if caption_text.is_some() {
        ellipsis.size().y
    } else {
        0.0
    };
    let h1 = left_h.max(sm).max(caption_h);
    let cell_left = (left_end + gap + theme.spacing_sm.value()).clamp(row_left, row_right);
    let cell_right = if one_line {
        zoom_left - gap
    } else {
        row_right - pad
    }
    .clamp(cell_left, row_right);
    let cell =
        egui::Rect::from_min_max(egui::pos2(cell_left, top), egui::pos2(cell_right, top + h1));
    match caption_text {
        // 말줄임표 하나도 안 들어가는 칸에 그리면 글자 rect 가 칸을 넘어 줌 묶음과 겹친다.
        Some(text) if cell.width() >= ellipsis.size().x => {
            let mut cap = ui.new_child(
                egui::UiBuilder::new()
                    .id_salt("image.toolbar.caption")
                    .max_rect(cell)
                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
            );
            cap.set_clip_rect(cell.intersect(ui.clip_rect()));
            // 잘리면 egui 가 전체 문자열을 hover 말풍선으로 보여 준다.
            let _resp = cap.add(egui::Label::new(caption(theme, &text)).truncate());
            #[cfg(test)]
            {
                probe::update(ui.ctx(), |p| {
                    p.caption = Some(_resp.id);
                    p.caption_cell = Some(cell);
                });
            }
        }
        _ => {
            // 캡션 자식이 쓸 자동 Id 하나를 건너뛴다. 캡션이 있든 없든 줌 버튼의 Id 가 같아 포커스가 유지된다.
            ui.skip_ahead_auto_ids(1);
        }
    }

    let row_gap = ui.spacing().item_spacing.y;
    let zoom_rect = if one_line {
        egui::Rect::from_min_max(egui::pos2(zoom_left, top), egui::pos2(row_right, top + h1))
    } else {
        let top2 = top + h1 + row_gap;
        egui::Rect::from_min_max(
            egui::pos2(zoom_left, top2),
            egui::pos2(row_right, top2 + sm),
        )
    };
    let mut zoom = ui.new_child(
        egui::UiBuilder::new()
            .id_salt("image.toolbar.zoom")
            .max_rect(zoom_rect)
            .layout(egui::Layout::right_to_left(egui::Align::Center)),
    );
    zoom.spacing_mut().item_spacing.x = gap;
    // 왼쪽과 같은 여백이다. 마지막 버튼의 포커스 링이 표면 오른쪽 끝에 잘리지 않는다.
    zoom.add_space(theme.spacing_sm.value());
    draw_zoom_controls(&mut zoom, theme, tr, doc, zoom_pct);

    let height = if one_line { h1 } else { h1 + row_gap + sm };
    ui.advance_cursor_after_rect(egui::Rect::from_min_size(
        egui::pos2(row_left, top),
        egui::vec2(row_right - row_left, height),
    ));
    #[cfg(test)]
    {
        probe::update(ui.ctx(), |p| {
            p.editing = editing;
            p.zoom_pct = zoom_pct.to_owned();
            p.left_end = left_end;
            p.zoom_w = zoom_w;
            p.one_line_width = one_line_width;
            p.one_line = one_line;
            p.h1 = h1;
            p.height = height;
        });
    }
}

/// 보기 툴바의 파일 이름. 같은 폴더에 이미지가 여럿이면 순번을 붙인다.
fn viewer_caption(doc: &ImageDoc) -> Option<String> {
    let path = doc.file_path.as_ref()?;
    let name = std::path::Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    Some(if doc.dir_images.len() > 1 {
        format!(
            "{} ({}/{})",
            name,
            doc.current_index + 1,
            doc.dir_images.len()
        )
    } else {
        name
    })
}

fn draw_viewer_controls(ui: &mut egui::Ui, theme: &Theme, tr: &Translator, doc: &mut ImageDoc) {
    let has_dir = doc.dir_images.len() > 1;

    if has_dir {
        let prev = step_button(
            ui,
            theme,
            baked_icons::CHEVRON_LEFT,
            tr.t("image_viewer.prev"),
            true,
        );
        #[cfg(test)]
        {
            probe::left(ui.ctx(), "prev", prev.id);
        }
        if prev.clicked() && !doc.is_editing() && doc.step_prev().is_some() {
            doc.load_after_navigation();
        }
        let list = icon_button(ui, theme, baked_icons::LIST, tr.t("folder.list"), true);
        #[cfg(test)]
        probe::left(ui.ctx(), "list", list.id);
        if let Some(index) = file_menu(
            ui,
            theme,
            &list,
            &doc.dir_images,
            doc.current_index,
            &mut doc.menu_cursor,
        ) && !doc.is_editing()
        {
            doc.current_index = index;
            doc.file_path = Some(doc.dir_images[index].clone());
            doc.load_after_navigation();
        }
        let next = step_button(
            ui,
            theme,
            baked_icons::CHEVRON_RIGHT,
            tr.t("image_viewer.next"),
            true,
        );
        #[cfg(test)]
        {
            probe::left(ui.ctx(), "next", next.id);
        }
        if next.clicked() && !doc.is_editing() && doc.step_next().is_some() {
            doc.load_after_navigation();
        }
    }

    let refresh = icon_button(
        ui,
        theme,
        baked_icons::REFRESH,
        tr.t("image_viewer.refresh"),
        true,
    );
    #[cfg(test)]
    {
        probe::left(ui.ctx(), "refresh", refresh.id);
    }
    if refresh.clicked() {
        doc.refresh_folder();
        doc.reload_from_disk();
    }

    if doc.original_image.is_some() {
        let edit = icon_button(
            ui,
            theme,
            baked_icons::EDIT,
            tr.t("image_viewer.edit"),
            true,
        );
        #[cfg(test)]
        {
            probe::left(ui.ctx(), "edit", edit.id);
        }
        if edit.clicked() {
            doc.enter_edit_mode();
        }
    }

    let new_image = icon_button(
        ui,
        theme,
        baked_icons::PLUS,
        tr.t("image_viewer.new_image"),
        true,
    );
    #[cfg(test)]
    {
        probe::left(ui.ctx(), "new_image", new_image.id);
    }
    if new_image.clicked() {
        doc.new_image_popup = true;
    }
}

fn draw_edit_controls(ui: &mut egui::Ui, theme: &Theme, tr: &Translator, doc: &mut ImageDoc) {
    let save = Button::new(tr.t("image_viewer.save"))
        .variant(ButtonVariant::Secondary)
        .size(ControlSize::Sm)
        .show(ui, theme);
    #[cfg(test)]
    {
        probe::left(ui.ctx(), "save", save.id);
    }
    if save.clicked() {
        doc.save_from_toolbar();
    }

    let cancel = Button::new(tr.t("image_viewer.cancel"))
        .variant(ButtonVariant::Ghost)
        .size(ControlSize::Sm)
        .show(ui, theme);
    #[cfg(test)]
    {
        probe::left(ui.ctx(), "cancel", cancel.id);
    }
    if cancel.clicked() {
        doc.exit_edit_mode();
    }

    let undo_enabled = doc.can_undo();
    let undo = icon_button(
        ui,
        theme,
        baked_icons::UNDO,
        tr.t("image_viewer.undo"),
        undo_enabled,
    );
    #[cfg(test)]
    {
        probe::left(ui.ctx(), "undo", undo.id);
    }
    if undo.clicked() {
        doc.undo();
    }
    let redo_enabled = doc.can_redo();
    let redo = icon_button(
        ui,
        theme,
        baked_icons::REDO,
        tr.t("image_viewer.redo"),
        redo_enabled,
    );
    #[cfg(test)]
    {
        probe::left(ui.ctx(), "redo", redo.id);
    }
    if redo.clicked() {
        doc.redo();
    }

    let _sep = ui.separator();
    let _size_label = ui.label(caption(theme, tr.t("image_viewer.brush_size")));
    let _slider = ui.add(egui::Slider::new(&mut doc.brush_size, 1.0..=20.0).show_value(false));
    let _color_label = ui.label(caption(theme, tr.t("image_viewer.color")));
    #[cfg(test)]
    {
        probe::left(ui.ctx(), "separator", _sep.id);
        probe::left(ui.ctx(), "brush_size_label", _size_label.id);
        probe::left(ui.ctx(), "brush_size", _slider.id);
        probe::left(ui.ctx(), "color_label", _color_label.id);
    }
    let mut color_arr = [
        doc.brush_color.r(),
        doc.brush_color.g(),
        doc.brush_color.b(),
    ];
    let color = ui.color_edit_button_srgb(&mut color_arr);
    #[cfg(test)]
    {
        probe::left(ui.ctx(), "color", color.id);
    }
    if color.changed() {
        // 사용자가 색상 선택기에서 고른 값이다.
        #[allow(clippy::disallowed_methods)]
        let new_color = egui::Color32::from_rgb(color_arr[0], color_arr[1], color_arr[2]);
        doc.brush_color = new_color;
    }
}

/// 확대 비율 문구.
fn zoom_text(zoom: f32) -> String {
    format!("{}%", (zoom * 100.0).round_ui() as i32)
}

/// 시안 ZoomGroup 의 Fit: Secondary sm Button. 폭 측정과 그리기가 같은 버튼을 쓴다.
fn fit_button(tr: &Translator) -> Button<'_> {
    Button::new(tr.t("image_viewer.fit"))
        .variant(ButtonVariant::Secondary)
        .size(ControlSize::Sm)
}

/// 줌 묶음이 차지할 폭(오른쪽 여백 포함). 각 칸은 [`draw_zoom_controls`]가 그리는 것과 같은 함수로 재고,
/// egui 가 칸마다 하는 반올림(1/32)을 거친 값을 더한다.
fn zoom_group_width(ui: &egui::Ui, theme: &Theme, tr: &Translator, zoom_pct: &str) -> f32 {
    let gap = theme.spacing_xs.value();
    let sm = ControlSize::Sm.height(theme).round_ui();
    let pct = zoom_label_width(theme, &zoom_label_galley(ui, theme, zoom_pct)).round_ui();
    let fit = fit_button(tr).desired_width(ui, theme).value().round_ui();
    theme.spacing_sm.value() + sm + gap + pct + gap + sm + gap + fit
}

/// 시안 ZoomGroup: Fit은 Secondary sm Button, +/−는 sm IconButton이다.
fn draw_zoom_controls(
    ui: &mut egui::Ui,
    theme: &Theme,
    tr: &Translator,
    doc: &mut ImageDoc,
    zoom_pct: &str,
) {
    // right_to_left layout: add in reverse visual order (-, %, +, Fit).
    let zoom_out = step_button(
        ui,
        theme,
        baked_icons::MINUS,
        tr.t("image_viewer.zoom_out"),
        true,
    );
    if zoom_out.clicked() {
        doc.zoom = (doc.zoom / 1.25).max(0.1);
    }
    let _pct = zoom_label(ui, theme, zoom_pct);
    let zoom_in = step_button(
        ui,
        theme,
        baked_icons::PLUS,
        tr.t("image_viewer.zoom_in"),
        true,
    );
    if zoom_in.clicked() {
        doc.zoom = (doc.zoom * 1.25).min(20.0);
    }
    let fit = fit_button(tr).show(ui, theme);
    if fit.clicked() {
        doc.zoom = 1.0;
        doc.pan_offset = egui::Vec2::ZERO;
    }
    #[cfg(test)]
    {
        probe::zoom(ui.ctx(), "zoom_out", zoom_out.id);
        probe::zoom(ui.ctx(), "zoom_pct", _pct.id);
        probe::zoom(ui.ctx(), "zoom_in", zoom_in.id);
        probe::zoom(ui.ctx(), "fit", fit.id);
    }
}

/// 원본 이미지와 편집 레이어 텍스처를 필요할 때만 올린다.
fn ensure_textures(ui: &egui::Ui, doc: &mut ImageDoc) {
    if doc.texture.is_none()
        && let Some(img) = doc.original_image.as_ref()
    {
        doc.texture = Some(TiledTexture::load(
            ui.ctx(),
            "image_original",
            img,
            egui::TextureOptions::LINEAR,
        ));
    }
    if doc.is_editing()
        && let Some(layer) = doc.draw_layer.as_ref()
        && (doc.draw_texture.is_none() || doc.draw_texture_dirty)
    {
        doc.draw_texture = Some(TiledTexture::load(
            ui.ctx(),
            "image_draw",
            layer,
            egui::TextureOptions::LINEAR,
        ));
        doc.draw_texture_dirty = false;
    }
}

fn draw_canvas(ui: &mut egui::Ui, theme: &Theme, tr: &Translator, doc: &mut ImageDoc) {
    let available = ui.available_rect_before_wrap();
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(available.width(), available.height()),
        egui::Sense::click_and_drag(),
    );
    #[cfg(test)]
    {
        probe::update(ui.ctx(), |p| p.canvas = Some(response.id));
    }

    let Some(img) = doc.original_image.as_ref() else {
        if canvas_state(ui, theme, tr, rect, doc) {
            doc.reload_from_disk();
        }
        return;
    };
    let [img_w, img_h] = img.size;
    ensure_textures(ui, doc);

    // Compute display size with zoom; fit-to-window when zoom <= 1.0.
    let zoom = doc.zoom;
    let (final_w, final_h, effective_zoom) = if zoom <= 1.0 {
        let scale_x = rect.width() / img_w as f32;
        let scale_y = rect.height() / img_h as f32;
        let fit = scale_x.min(scale_y).min(1.0);
        (img_w as f32 * fit, img_h as f32 * fit, fit)
    } else {
        (img_w as f32 * zoom, img_h as f32 * zoom, zoom)
    };

    let center = rect.center() + doc.pan_offset;
    let img_rect = egui::Rect::from_center_size(center, egui::vec2(final_w, final_h));

    if let Some(ref tex) = doc.texture {
        tex.paint(ui.painter(), img_rect, egui::Color32::WHITE);
    }
    if doc.is_editing()
        && let Some(ref tex) = doc.draw_texture
    {
        tex.paint(ui.painter(), img_rect, egui::Color32::WHITE);
    }

    // Zoom with mouse wheel (only over the canvas).
    let scroll_delta = ui.input(|i| i.smooth_scroll_delta.y);
    if scroll_delta != 0.0
        && rect.contains(ui.input(|i| i.pointer.latest_pos().unwrap_or_default()))
    {
        let factor = if scroll_delta > 0.0 { 1.1 } else { 1.0 / 1.1 };
        doc.zoom = (doc.zoom * factor).clamp(0.1, 20.0);
    }

    // Double click resets zoom / pan.
    if response.double_clicked() {
        doc.zoom = 1.0;
        doc.pan_offset = egui::Vec2::ZERO;
    }

    // Esc cancels a floating selection.
    let esc_pressed = ui.input(|i| i.key_pressed(egui::Key::Escape));
    if esc_pressed && matches!(doc.edit_state, EditState::FloatingSelection { .. }) {
        doc.cancel_floating();
    }

    if matches!(doc.edit_state, EditState::FloatingSelection { .. }) {
        draw_floating_selection(ui, theme, doc, img_rect, effective_zoom, &response);
    } else if doc.is_editing() {
        // Drawing mode: drag to draw.
        if response.dragged() {
            if let Some(pos) = response.interact_pointer_pos() {
                let img_x = (pos.x - img_rect.min.x) / effective_zoom;
                let img_y = (pos.y - img_rect.min.y) / effective_zoom;
                let img_pos = egui::pos2(img_x, img_y);
                if doc.last_draw_pos.is_none() {
                    doc.start_stroke();
                }
                if let Some(last) = doc.last_draw_pos {
                    doc.draw_line(last, img_pos);
                } else {
                    doc.draw_line(img_pos, img_pos);
                }
                doc.last_draw_pos = Some(img_pos);
            }
        } else {
            if doc.last_draw_pos.is_some() {
                doc.finish_stroke();
            }
            doc.last_draw_pos = None;
        }
    } else if response.dragged() && doc.zoom > 1.0 {
        // Viewer mode: drag to pan (only when zoomed in).
        doc.pan_offset += response.drag_delta();
    }
}

fn draw_floating_selection(
    ui: &mut egui::Ui,
    theme: &Theme,
    doc: &mut ImageDoc,
    img_rect: egui::Rect,
    effective_zoom: f32,
    response: &egui::Response,
) {
    let handle_size = theme.image_handle_size().value();

    let sel_screen_rect = if let EditState::FloatingSelection {
        ref mut selection, ..
    } = doc.edit_state
    {
        if selection.texture.is_none() {
            selection.texture = Some(TiledTexture::load(
                ui.ctx(),
                "image_float",
                &selection.image,
                egui::TextureOptions::LINEAR,
            ));
        }
        let sel_x = img_rect.min.x + selection.position.x * effective_zoom;
        let sel_y = img_rect.min.y + selection.position.y * effective_zoom;
        let sel_w = selection.size[0] as f32 * effective_zoom;
        let sel_h = selection.size[1] as f32 * effective_zoom;
        let sel_rect =
            egui::Rect::from_min_size(egui::pos2(sel_x, sel_y), egui::vec2(sel_w, sel_h));

        if let Some(ref tex) = selection.texture {
            tex.paint(ui.painter(), sel_rect, egui::Color32::WHITE);
        }

        let stroke =
            egui::Stroke::new(theme.border_width.value(), theme.accent_primary().to_egui());
        ui.painter()
            .rect_stroke(sel_rect, 0.0, stroke, egui::StrokeKind::Outside);

        for (_handle, handle_rect) in resize_handle_rects(sel_rect, handle_size) {
            ui.painter()
                .rect_filled(handle_rect, 0.0, theme.accent_primary().to_egui());
        }
        sel_rect
    } else {
        return;
    };

    let handles = resize_handle_rects(sel_screen_rect, handle_size);

    if response.drag_started() {
        if let Some(pos) = response.interact_pointer_pos() {
            let found_handle = handles
                .iter()
                .find(|(_, r)| r.contains(pos))
                .map(|(h, _)| *h);

            let should_commit = if let EditState::FloatingSelection {
                ref mut selection, ..
            } = doc.edit_state
            {
                if let Some(handle) = found_handle {
                    selection.drag_state = DragState::Resizing {
                        handle,
                        drag_start_pos: pos,
                        initial_rect: sel_screen_rect,
                    };
                    false
                } else if sel_screen_rect.contains(pos) {
                    selection.drag_state = DragState::Moving {
                        drag_start_pos: pos,
                        initial_position: selection.position,
                    };
                    false
                } else {
                    true
                }
            } else {
                false
            };
            if should_commit {
                doc.commit_floating();
            }
        }
    } else if response.dragged() {
        if let Some(pos) = response.interact_pointer_pos()
            && let EditState::FloatingSelection {
                ref mut selection, ..
            } = doc.edit_state
        {
            match selection.drag_state.clone() {
                DragState::Moving {
                    drag_start_pos,
                    initial_position,
                } => {
                    let delta = pos - drag_start_pos;
                    selection.position = initial_position + delta / effective_zoom;
                }
                DragState::Resizing {
                    handle: _,
                    drag_start_pos,
                    initial_rect,
                } => {
                    let delta = pos - drag_start_pos;
                    let new_w =
                        ((initial_rect.width() + delta.x).max(10.0) / effective_zoom) as usize;
                    let new_h =
                        ((initial_rect.height() + delta.y).max(10.0) / effective_zoom) as usize;
                    selection.size = [new_w.max(1), new_h.max(1)];
                }
                DragState::Idle => {}
            }
        }
    } else if response.drag_stopped() {
        if let EditState::FloatingSelection {
            ref mut selection, ..
        } = doc.edit_state
        {
            selection.drag_state = DragState::Idle;
        }
    } else if response.clicked()
        && let Some(pos) = response.interact_pointer_pos()
        && !sel_screen_rect.contains(pos)
    {
        doc.commit_floating();
    }
}

fn resize_handle_rects(sel_rect: egui::Rect, handle_size: f32) -> Vec<(ResizeHandle, egui::Rect)> {
    let hs = handle_size;
    let mid_x = sel_rect.center().x;
    let mid_y = sel_rect.center().y;
    let l = sel_rect.left();
    let r = sel_rect.right();
    let t = sel_rect.top();
    let b = sel_rect.bottom();
    let sq = |x: f32, y: f32| egui::Rect::from_center_size(egui::pos2(x, y), egui::vec2(hs, hs));
    vec![
        (ResizeHandle::TopLeft, sq(l, t)),
        (ResizeHandle::Top, sq(mid_x, t)),
        (ResizeHandle::TopRight, sq(r, t)),
        (ResizeHandle::Right, sq(r, mid_y)),
        (ResizeHandle::BottomRight, sq(r, b)),
        (ResizeHandle::Bottom, sq(mid_x, b)),
        (ResizeHandle::BottomLeft, sq(l, b)),
        (ResizeHandle::Left, sq(l, mid_y)),
    ]
}

/// 확대 비율 — 시안 ZoomGroup 의 mono caption. 최소 폭 칸 가운데에 두어 자릿수가 바뀌어도 버튼이 흔들리지 않는다.
fn zoom_label(ui: &mut egui::Ui, theme: &Theme, text: &str) -> egui::Response {
    let galley = zoom_label_galley(ui, theme, text);
    let w = zoom_label_width(theme, &galley);
    let (rect, resp) = ui.allocate_exact_size(
        egui::vec2(w, ControlSize::Sm.height(theme)),
        egui::Sense::hover(),
    );
    let at = rect.center() - galley.size() * 0.5;
    ui.painter()
        .galley(at, galley, theme.text_muted().to_egui());
    resp
}

/// 확대 비율 글자를 배치한다. 그리기와 [`zoom_group_width`]가 같이 쓴다.
fn zoom_label_galley(ui: &egui::Ui, theme: &Theme, text: &str) -> std::sync::Arc<egui::Galley> {
    ui.painter().layout_no_wrap(
        text.to_owned(),
        egui::FontId::monospace(theme.image_zoom_font_size().value()),
        theme.text_muted().to_egui(),
    )
}

/// 확대 비율 칸의 폭. 최소 폭보다 좁지 않다.
fn zoom_label_width(theme: &Theme, galley: &egui::Galley) -> f32 {
    galley.size().x.max(theme.image_zoom_min_width().value())
}

/// New Image · Save As 가 공유하는 카드 — 시안 `image-popup-*`. 제목 · 본문 줄 · 오른쪽 정렬 Cancel + 확인.
/// 확인 버튼을 눌렀으면 참을 돌려준다. Cancel 은 `cancel` 로 처리한다.
fn popup_card(
    ui: &mut egui::Ui,
    theme: &Theme,
    title: &str,
    confirm: &str,
    cancel: &str,
    body: impl FnOnce(&mut egui::Ui),
) -> (bool, bool) {
    let width = theme.image_popup_width().value();
    let pad_x = theme.image_popup_pad_x().value() as i8;
    let pad_top = theme.image_popup_pad_top().value() as i8;
    let gap = theme.image_popup_gap().value();
    let btn_gap = theme.image_popup_btn_gap().value();
    let (mut confirmed, mut cancelled) = (false, false);
    ui.add_space(theme.spacing_lg.value());
    ui.vertical_centered(|ui| {
        egui::Frame::new()
            .fill(theme.bg_panel().to_egui())
            .stroke(egui::Stroke::new(
                theme.border_width.value(),
                theme.border_strong().to_egui(),
            ))
            .corner_radius(theme.corner_radius.value())
            .shadow(theme.shadow_modal().to_egui())
            .show(ui, |ui| {
                ui.set_width(width);
                ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    egui::Frame::new()
                        .inner_margin(egui::Margin {
                            left: pad_x,
                            right: pad_x,
                            top: pad_top,
                            bottom: gap as i8,
                        })
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            // 시안 제목은 14 / semibold 다. egui 에 semibold 글꼴이 없어 굵기는 재현하지 않는다.
                            ui.label(
                                egui::RichText::new(title)
                                    .size(theme.image_popup_title_font_size().value())
                                    .color(theme.text_primary().to_egui()),
                            );
                            ui.add_space(gap);
                            body(ui);
                        });
                    egui::Frame::new()
                        .inner_margin(egui::Margin {
                            left: pad_x,
                            right: pad_x,
                            top: 0,
                            bottom: pad_top,
                        })
                        .show(ui, |ui| {
                            let row =
                                egui::vec2(ui.available_width(), ControlSize::Sm.height(theme));
                            ui.allocate_ui_with_layout(
                                row,
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.spacing_mut().item_spacing.x = btn_gap;
                                    confirmed = Button::new(confirm)
                                        .variant(ButtonVariant::Primary)
                                        .size(ControlSize::Sm)
                                        .show(ui, theme)
                                        .clicked();
                                    cancelled = Button::new(cancel)
                                        .variant(ButtonVariant::Ghost)
                                        .size(ControlSize::Sm)
                                        .show(ui, theme)
                                        .clicked();
                                },
                            );
                        });
                });
            });
    });
    (confirmed, cancelled)
}

fn draw_new_image_popup(ui: &mut egui::Ui, theme: &Theme, tr: &Translator, doc: &mut ImageDoc) {
    let (ok, cancel) = popup_card(
        ui,
        theme,
        tr.t("image_viewer.new_image_title"),
        tr.t("button.ok"),
        tr.t("button.cancel"),
        |ui| {
            ui.horizontal(|ui| {
                // 라벨을 입력칸 높이의 가운데에 맞추려면 줄 높이를 먼저 정한다.
                ui.set_min_height(theme.input_height().value());
                ui.spacing_mut().item_spacing.x = theme.image_popup_btn_gap().value();
                let input_w = theme.image_size_input_width().value();
                ui.label(body(theme, tr.t("image_viewer.width")));
                probed_input(
                    ui,
                    theme,
                    Input::new().width(input_w),
                    new_width_id(),
                    &mut doc.new_image_width,
                );
                ui.label(caption(theme, "×"));
                ui.label(body(theme, tr.t("image_viewer.height")));
                probed_input(
                    ui,
                    theme,
                    Input::new().width(input_w),
                    new_height_id(),
                    &mut doc.new_image_height,
                );
            });
        },
    );
    if cancel {
        doc.new_image_popup = false;
    }
    if ok {
        let w = doc
            .new_image_width
            .parse::<usize>()
            .unwrap_or(800)
            .clamp(1, 8192);
        let h = doc
            .new_image_height
            .parse::<usize>()
            .unwrap_or(600)
            .clamp(1, 8192);
        doc.create_blank_canvas(w, h);
    }
}

fn draw_save_path_popup(ui: &mut egui::Ui, theme: &Theme, tr: &Translator, doc: &mut ImageDoc) {
    let (save, cancel) = popup_card(
        ui,
        theme,
        tr.t("image_viewer.save_path_title"),
        tr.t("button.save"),
        tr.t("button.cancel"),
        |ui| {
            // 같은 이름의 .png 가 있어 열렸으면 입력칸 위에 caption accent-warning 으로 알린다.
            if let Some(taken) = doc.save_path_clash.as_deref() {
                ui.label(
                    egui::RichText::new(tr.t_fmt("image.save_as.exists", taken))
                        .size(theme.font_size_caption.value())
                        .color(theme.accent_warning_raised().to_egui()),
                );
                ui.add_space(theme.spacing_xs.value());
            }
            // 찾아보기 IconButton을 오른쪽 끝에 먼저 놓고 남은 폭을 경로 입력칸이 채운다.
            let row = egui::vec2(ui.available_width(), ControlSize::Sm.height(theme));
            ui.allocate_ui_with_layout(
                row,
                egui::Layout::right_to_left(egui::Align::Center),
                |ui| {
                    ui.spacing_mut().item_spacing.x = theme.image_path_row_gap().value();
                    if icon_button(
                        ui,
                        theme,
                        baked_icons::FOLDER_OPEN,
                        tr.t("image_viewer.browse"),
                        true,
                    )
                    .clicked()
                    {
                        doc.browse.queue();
                    }
                    let resp = probed_input(
                        ui,
                        theme,
                        Input::new().placeholder(tr.t("image_viewer.save_path_placeholder")),
                        save_path_id(),
                        &mut doc.save_path_buffer,
                    );
                    if !resp.has_focus() && doc.save_path_buffer.is_empty() {
                        resp.request_focus();
                    }
                    // 제안한 다음 빈 이름은 stem 만 선택해 바로 고쳐 쓸 수 있게 한다.
                    if doc.save_path_select_stem {
                        resp.request_focus();
                        if let Some(mut state) = egui::TextEdit::load_state(ui.ctx(), resp.id) {
                            let (start, end) = crate::doc::stem_char_range(&doc.save_path_buffer);
                            state
                                .cursor
                                .set_char_range(Some(egui::text::CCursorRange::two(
                                    egui::text::CCursor::new(start),
                                    egui::text::CCursor::new(end),
                                )));
                            state.store(ui.ctx(), resp.id);
                            doc.save_path_select_stem = false;
                        }
                    }
                },
            );
        },
    );
    if cancel {
        doc.close_save_as();
    }
    if save && !doc.save_path_buffer.is_empty() {
        let mut path = doc.save_path_buffer.clone();
        if !path.ends_with(".png") {
            path.push_str(".png");
        }
        let path = match crate::doc::resolve_save_path(&path) {
            Ok(path) => path,
            Err(err) => {
                tracing::warn!("failed to resolve image save path: {err}");
                return;
            }
        };
        if let Err(e) = doc.save_png(&path) {
            tracing::warn!("failed to save image: {e}");
        } else {
            doc.adopt_saved_path(path);
            doc.close_save_as();
            doc.exit_edit_mode();
            doc.reload_from_disk();
        }
    }
}

/// 이미지가 없을 때의 캔버스 상태 화면. 파일 없음 · 권한 없음 · 디코드 실패는 Retry 를 두고 상한 초과는 두지 않으며
/// 원인을 읽지 못한 빈 캔버스는 한 줄만 보인다. Retry 를 눌렀으면 true 다.
fn canvas_state(
    ui: &mut egui::Ui,
    theme: &Theme,
    tr: &Translator,
    rect: egui::Rect,
    doc: &ImageDoc,
) -> bool {
    let danger = theme.image_error_fg().to_egui();
    let warning = theme.accent_warning().to_egui();
    let muted = theme.text_muted().to_egui();
    let secondary = theme.text_secondary().to_egui();
    let too_large_sub = tr.t_args(
        "image.state.too_large_sub",
        &[
            &MAX_IMAGE_SIDE.to_string(),
            &format!("{}\u{a0}MiB", MAX_DECODE_ALLOC >> 20),
        ],
    );
    let too_large_size = match &doc.load_failure {
        Some(LoadFailure::TooLarge(Some([w, h]))) => Some(tr.t_args(
            "image.state.too_large_size",
            &[&w.to_string(), &h.to_string()],
        )),
        _ => None,
    };
    let (icon, glyph_color, title, title_color, sub, reason): (
        &'static [&'static [[f32; 2]]],
        _,
        _,
        _,
        _,
        Option<&str>,
    ) = match &doc.load_failure {
        None => (
            baked_icons::IMAGE,
            muted,
            tr.t("image_viewer.no_image"),
            secondary,
            None,
            None,
        ),
        Some(LoadFailure::Missing) => (
            baked_icons::ALERT_TRIANGLE,
            danger,
            tr.t("image.state.missing"),
            danger,
            Some(tr.t("image.state.missing_sub")),
            doc.file_path.as_deref(),
        ),
        Some(LoadFailure::Permission) => (
            baked_icons::LOCK,
            warning,
            tr.t("image.state.permission"),
            warning,
            Some(tr.t("image.state.permission_sub")),
            None,
        ),
        Some(LoadFailure::Decode(msg)) => (
            baked_icons::ALERT_TRIANGLE,
            danger,
            tr.t("image.state.decode"),
            danger,
            Some(tr.t("image.state.decode_sub")),
            Some(msg.as_str()),
        ),
        // 파일은 정상이고 상한으로 거절했으므로 디코드 실패 톤을 쓰지 않는다.
        Some(LoadFailure::TooLarge(_)) => (
            baked_icons::IMAGE,
            theme.image_too_large_fg().to_egui(),
            tr.t("image.state.too_large"),
            theme.text_primary().to_egui(),
            Some(too_large_sub.as_str()),
            too_large_size.as_deref(),
        ),
    };
    let retry = [(tr.t("image.state.retry"), ButtonVariant::Secondary)];
    // 너무 큼은 같은 파일을 다시 읽어도 결과가 같아 Retry 를 두지 않는다. 파일이 바뀌면 감시가 다시 읽는다.
    let retryable = doc
        .load_failure
        .as_ref()
        .is_some_and(|f| !matches!(f, LoadFailure::TooLarge(_)));
    let actions: &[(&str, ButtonVariant)] = if retryable { &retry } else { &[] };
    let paint = |ui: &mut egui::Ui, r: egui::Rect, c: egui::Color32| {
        tasty_plugin_sdk::baked_icon::draw(ui.painter(), icon, r.center(), r.height(), c);
    };
    let view = StateScreenView {
        glyph: StateGlyph::Paint(&paint),
        glyph_color,
        title,
        title_color,
        sub,
        reason,
        actions,
    };
    state_screen(ui, theme, rect, &view).is_some()
}

/// A caption-sized muted label (filename / zoom % / field labels).
fn caption(theme: &Theme, text: &str) -> egui::RichText {
    egui::RichText::new(text)
        .size(theme.font_size_caption.value())
        .color(theme.text_muted().to_egui())
}

/// New Image 의 Width · Height 라벨 — 시안 13 · text-secondary.
fn body(theme: &Theme, text: &str) -> egui::RichText {
    egui::RichText::new(text)
        .size(theme.font_size_body.value())
        .color(theme.text_secondary().to_egui())
}

/// 시안 ImgBtn: 도구 모음·zoom 그룹·찾아보기의 sm IconButton.
/// 위젯이 정한 글리프 칸과 상태별 색으로 폴리라인 아이콘을 그린다.
fn icon_button(
    ui: &mut egui::Ui,
    theme: &Theme,
    icon: &'static [&'static [[f32; 2]]],
    tooltip: &str,
    enabled: bool,
) -> egui::Response {
    toolbar_button(ui, theme, icon, tooltip, enabled, false)
}

fn step_button(
    ui: &mut egui::Ui,
    theme: &Theme,
    icon: &'static [&'static [[f32; 2]]],
    tooltip: &str,
    enabled: bool,
) -> egui::Response {
    toolbar_button(ui, theme, icon, tooltip, enabled, true)
}

fn toolbar_button(
    ui: &mut egui::Ui,
    theme: &Theme,
    icon: &'static [&'static [[f32; 2]]],
    tooltip: &str,
    enabled: bool,
    stepper: bool,
) -> egui::Response {
    let mut response = IconButton::new()
        .size(ControlSize::Sm)
        .enabled(enabled)
        .show(ui, theme, &|ui, rect, color| {
            tasty_plugin_sdk::baked_icon::draw(
                ui.painter(),
                icon,
                rect.center(),
                rect.height(),
                color,
            );
        })
        .on_hover_text(tooltip);
    // The pinned widget predates IconButton::stepper. Keep pointer clicks and
    // filter only egui's synthetic keyboard clicks for this response.
    let id = response.id.with("toolbar_key_owner");
    let mut held = ui
        .data(|d| d.get_temp::<(bool, bool)>(id))
        .unwrap_or_default();
    if enabled && response.has_focus() {
        let mut saw = false;
        let mut fire = false;
        ui.input(|input| {
            for e in &input.events {
                if let egui::Event::Key {
                    key: key @ (egui::Key::Enter | egui::Key::Space),
                    pressed,
                    repeat,
                    ..
                } = e
                {
                    saw = true;
                    let down = if *key == egui::Key::Enter {
                        &mut held.0
                    } else {
                        &mut held.1
                    };
                    if *pressed {
                        if !repeat {
                            *down = true;
                        }
                        fire |= if stepper {
                            *key == egui::Key::Enter && *down
                        } else {
                            !repeat
                        };
                    } else {
                        fire |= stepper && *key == egui::Key::Space && *down;
                        *down = false;
                    }
                }
            }
        });
        if saw {
            response
                .flags
                .set(egui::response::Flags::FAKE_PRIMARY_CLICKED, fire);
        }
    } else {
        held = (false, false);
    }
    ui.data_mut(|d| d.insert_temp(id, held));
    response
}

fn file_menu(
    ui: &mut egui::Ui,
    theme: &Theme,
    response: &egui::Response,
    files: &[impl AsRef<std::path::Path>],
    current: usize,
    cursor: &mut usize,
) -> Option<usize> {
    let id = response.id.with("folder-files");
    let opened = response.clicked();
    if opened {
        *cursor = current;
        egui::Popup::toggle_id(ui.ctx(), id);
    }
    if !egui::Popup::is_id_open(ui.ctx(), id) {
        return None;
    }
    if files.len() < 2
        || !response.enabled()
        || ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
    {
        egui::Popup::close_id(ui.ctx(), id);
        return None;
    }
    let mut picked = None;
    *cursor = (*cursor).min(files.len() - 1);
    let key = |k| ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, k));
    let up = key(egui::Key::ArrowUp);
    let down = key(egui::Key::ArrowDown);
    if up {
        *cursor = (*cursor + files.len() - 1) % files.len();
    }
    if down {
        *cursor = (*cursor + 1) % files.len();
    }
    if !opened && key(egui::Key::Enter) {
        picked = Some(*cursor);
    }
    tasty_egui_theme::with_popover_frame(ui, theme, |ui| {
        tasty_egui_theme::popup_below_widget(
            ui,
            id,
            response,
            egui::PopupCloseBehavior::CloseOnClick,
            |ui| {
                egui::ScrollArea::vertical()
                    .scroll_source(egui::scroll_area::ScrollSource {
                        drag: egui::scroll_area::DragScroll::Always,
                        ..Default::default()
                    })
                    .max_height(ui.ctx().viewport_rect().height() / 2.0)
                    .show(ui, |ui| {
                        for (index, path) in files.iter().enumerate() {
                            let Some(name) = path.as_ref().file_name() else {
                                continue;
                            };
                            // Mesh surfaces paint baked icons without a native SVG loader.
                            let marker =
                                |ui: &mut egui::Ui, rect: egui::Rect, color: egui::Color32| {
                                    if index == current {
                                        tasty_plugin_sdk::baked_icon::draw(
                                            ui.painter(),
                                            baked_icons::CHECK,
                                            rect.center(),
                                            rect.height(),
                                            color,
                                        );
                                    }
                                };
                            let row = tasty_ui_widgets::menu_option_icon(
                                ui,
                                theme,
                                Some(&marker),
                                &name.to_string_lossy(),
                                false,
                            );
                            if index == *cursor {
                                tasty_ui_widgets::paint_inset_ring(
                                    ui.painter(),
                                    theme,
                                    row.rect,
                                    theme.border_width,
                                    theme.border_focus().to_egui(),
                                );
                                if opened || up || down {
                                    row.scroll_to_me(Some(egui::Align::Center));
                                }
                            }
                            if row.clicked() {
                                picked = Some(index);
                            }
                        }
                    });
            },
        );
    });
    if picked.is_some() {
        egui::Popup::close_id(ui.ctx(), id);
    }
    picked.filter(|&index| index != current)
}

/// 시험이 읽는 툴바 기록. 한 프레임의 역할별 응답 Id 와 배치 측정값을 egui 임시 데이터에 남긴다.
#[cfg(test)]
pub(crate) mod probe {
    #[derive(Clone, Debug, Default)]
    pub(crate) struct Toolbar {
        /// 이 프레임의 툴바가 쓴 표시 모드(프레임 시작 값).
        pub(crate) editing: bool,
        /// 이 프레임의 비율 문구(프레임 시작 값).
        pub(crate) zoom_pct: String,
        /// 왼쪽 고정 컨트롤. 그린 순서다.
        pub(crate) left: Vec<(&'static str, egui::Id)>,
        pub(crate) caption: Option<egui::Id>,
        /// 캡션을 그린 칸.
        pub(crate) caption_cell: Option<egui::Rect>,
        /// 줌 묶음. 그린 순서(−, 비율, +, Fit)다.
        pub(crate) zoom: Vec<(&'static str, egui::Id)>,
        pub(crate) canvas: Option<egui::Id>,
        pub(crate) left_end: f32,
        pub(crate) zoom_w: f32,
        pub(crate) one_line_width: f32,
        pub(crate) one_line: bool,
        /// 첫 줄 높이.
        pub(crate) h1: f32,
        /// 툴바 전체 높이.
        pub(crate) height: f32,
        pub(crate) sep_y: f32,
    }

    impl Toolbar {
        pub(crate) fn zoom_id(&self, role: &str) -> egui::Id {
            self.zoom
                .iter()
                .find(|(r, _)| *r == role)
                .map(|(_, id)| *id)
                .unwrap_or_else(|| panic!("줌 묶음에 {role} 이 없다: {self:?}"))
        }

        pub(crate) fn left_id(&self, role: &str) -> Option<egui::Id> {
            self.left
                .iter()
                .find(|(r, _)| *r == role)
                .map(|(_, id)| *id)
        }
    }

    fn key() -> egui::Id {
        egui::Id::unique("image.toolbar.probe")
    }

    pub(crate) fn reset(ctx: &egui::Context) {
        ctx.data_mut(|d| d.insert_temp(key(), Toolbar::default()));
    }

    pub(crate) fn update(ctx: &egui::Context, f: impl FnOnce(&mut Toolbar)) {
        ctx.data_mut(|d| f(d.get_temp_mut_or_default::<Toolbar>(key())));
    }

    pub(crate) fn left(ctx: &egui::Context, role: &'static str, id: egui::Id) {
        update(ctx, |p| p.left.push((role, id)));
    }

    pub(crate) fn zoom(ctx: &egui::Context, role: &'static str, id: egui::Id) {
        update(ctx, |p| p.zoom.push((role, id)));
    }

    pub(crate) fn read(ctx: &egui::Context) -> Toolbar {
        ctx.data(|d| d.get_temp::<Toolbar>(key()))
            .unwrap_or_default()
    }
}
