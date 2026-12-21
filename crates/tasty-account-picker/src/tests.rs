use super::*;
use serde_json::json;

#[test]
fn selection_changes_only_after_the_provider_confirms_it() {
    let tr = Translator::default();
    let mut model = Model::default();
    model.load(&json!({"default": "system","rows":[
        {"name":"Work", "id":"work","status":"ready"},
        {"id":"system","name":"Bad duplicate"},
        {"name":"Missing ID"}
    ]}));
    assert_eq!(model.rows.len(), 1);
    let request = Request::Select("work".into());
    model.respond(&request, Err(IpcMethodError::new("not available")), &tr);
    assert_eq!(model.current, "system");
    assert!(!model.refresh);
    assert!(model.error.is_some());
    model.respond(&request, Ok(json!({"default":"work"})), &tr);
    assert!(model.refresh);
    model.respond(&Request::List, Ok(json!({"default":"work","rows":[]})), &tr);
    assert_eq!(model.current, "work");
    assert!(model.error.is_none());
    model.load(&json!({"default":"work","rows":[{"name":"Work","id":"work"}]}));
    model.respond(&Request::List, Err(IpcMethodError::new("unavailable")), &tr);
    assert!(model.error.is_some());
    assert!(model.current.is_empty());
    assert!(model.rows.is_empty());
}

#[test]
fn both_job_formats_work_and_cancellation_waits_for_a_terminal_result() {
    let tr = Translator::default();
    for started in [json!({"job":"a"}), json!({"job_id":"a"})] {
        let mut model = Model::default();
        model.respond(&Request::Add("Work".into()), Ok(started), &tr);
        assert_eq!(model.job.as_ref().unwrap().0, "a");
        model.respond(
            &Request::Cancel("a".into()),
            Ok(json!({"cancel_requested":true})),
            &tr,
        );
        assert!(model.job.is_some());
        model.respond(
            &Request::Status("a".into()),
            Ok(json!({"state":"cancelled"})),
            &tr,
        );
        assert!(model.job.is_none());
        assert!(model.refresh);
    }
}

fn frame(
    model: &mut Model,
    ctx: &egui::Context,
    events: Vec<egui::Event>,
) -> (egui::FullOutput, Option<Request>) {
    let theme = Theme::with_colors_and_zoom(tasty_themes::mocha_fallback_colors(), false, 1.0);
    let mut action = None;
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(theme.account_popup_width().value(), 360.0),
        )),
        events,
        ..Default::default()
    };
    let mut result = ctx.run_pass(input, |ctx| {
        ctx.root_ui(|root_ui| {
            egui::CentralPanel::default().show(root_ui, |ui| {
                draw(ui, &theme, &Translator::default(), model, &mut action);
            })
        });
    });
    result.textures_delta.clear();
    (result, action)
}

#[test]
fn a_click_picks_the_stable_id_and_a_broken_row_has_no_action() {
    let ctx = tasty_egui_theme::new_context();
    let mut model = Model::default();
    model.load(&json!({"default":"system","rows":[
        {"name":"same","id":"broken","status":"unreadable"},
        {"name":"same","id":"valid","status":"ready"}
    ]}));
    let (first, action) = frame(&mut model, &ctx, vec![]);
    assert!(action.is_none());
    let buttons: Vec<_> = first
        .shapes
        .iter()
        .filter_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.text() == "picker.make_default" => {
                Some(t.visual_bounding_rect().center())
            }
            _ => None,
        })
        .collect();
    assert_eq!(buttons.len(), 1);
    let pos = buttons[0];
    let click = |pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Default::default(),
    };
    frame(
        &mut model,
        &ctx,
        vec![egui::Event::PointerMoved(pos), click(true)],
    );
    let (_, action) = frame(&mut model, &ctx, vec![click(false)]);
    assert!(matches!(action,Some(Request::Select(id)) if id=="valid"));
}

#[test]
fn both_tools_open_the_declared_popup_in_each_locale() {
    use tasty_plugin_manifest::types::{Manifest, ToolAction};
    let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap();
    for plugin in ["claude", "codex"] {
        let dir = crates.join(format!("tasty-plugin-{plugin}"));
        let manifest = Manifest::load(&dir).unwrap();
        let item = manifest
            .contributes
            .tool
            .iter()
            .find(|item| item.id == ID)
            .unwrap();
        assert!(
            matches!(&item.action, ToolAction::OpenPopup {popup_id} if popup_id == &format!("{}/{ID}",manifest.id))
        );
        for locale in ["en", "ko", "ja", "zh-Hans"] {
            let tr = Translator::load(&dir.join("lang"), locale);
            assert_ne!(tr.t(&item.label_i18n_key), item.label_i18n_key);
            assert_ne!(tr.t("picker.make_default"), "picker.make_default");
        }
    }
}
