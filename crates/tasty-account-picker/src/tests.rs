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
    width: f32,
    events: Vec<egui::Event>,
) -> (egui::FullOutput, Option<Request>) {
    let theme = Theme::with_colors_and_zoom(tasty_themes::mocha_fallback_colors(), false, 1.0);
    let mut action = None;
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(width, 480.0),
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

/// 화면에 그린 `text`들의 가운데.
fn drawn(output: &egui::FullOutput, text: &str) -> Vec<egui::Pos2> {
    output
        .shapes
        .iter()
        .filter_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.text() == text => {
                Some(t.visual_bounding_rect().center())
            }
            _ => None,
        })
        .collect()
}

/// 하나뿐인 `label` 버튼을 누르고 그 요청을 돌려준다.
fn click(model: &mut Model, ctx: &egui::Context, width: f32, label: &str) -> Option<Request> {
    let (output, action) = frame(model, ctx, width, vec![]);
    assert!(action.is_none());
    let found = drawn(&output, label);
    assert_eq!(found.len(), 1, "{label}");
    let pos = found[0];
    let button = |pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Default::default(),
    };
    let press = vec![egui::Event::PointerMoved(pos), button(true)];
    frame(model, ctx, width, press);
    frame(model, ctx, width, vec![button(false)]).1
}

#[test]
fn a_click_picks_the_stable_id_and_a_broken_row_has_no_action() {
    for width in [440.0, 700.0] {
        let ctx = tasty_egui_theme::new_context();
        let mut model = Model::default();
        model.load(&json!({"default":"system","rows":[
            {"name":"same","id":"broken","status":"unreadable"},
            {"name":"same","id":"valid","status":"ready"}
        ]}));
        let action = click(&mut model, &ctx, width, "picker.make_default");
        assert!(matches!(action, Some(Request::Select(id)) if id == "valid"));
    }
}

const PAGE: f32 = 700.0;

#[test]
fn a_typed_name_starts_a_sign_in() {
    let ctx = tasty_egui_theme::new_context();
    let mut model = Model::default();
    model.load(&json!({"default":"system","rows":[]}));
    assert!(click(&mut model, &ctx, PAGE, "picker.add").is_none());
    // 이름 라벨 아래의 입력칸을 눌러 포커스를 준다.
    let (output, _) = frame(&mut model, &ctx, PAGE, vec![]);
    let label = drawn(&output, "picker.name_label")[0];
    let sign_in = drawn(&output, "picker.sign_in")[0];
    let field = egui::pos2(label.x, (label.y + sign_in.y) / 2.0);
    let button = |pressed| egui::Event::PointerButton {
        pos: field,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Default::default(),
    };
    let press = vec![egui::Event::PointerMoved(field), button(true)];
    frame(&mut model, &ctx, PAGE, press);
    frame(&mut model, &ctx, PAGE, vec![button(false)]);
    let text = vec![egui::Event::Text(" Work ".into())];
    frame(&mut model, &ctx, PAGE, text);
    assert_eq!(model.name.as_deref(), Some(" Work "));
    let action = click(&mut model, &ctx, PAGE, "picker.sign_in");
    assert!(matches!(action, Some(Request::Add(name)) if name == "Work"));
}

#[test]
fn a_running_sign_in_leaves_only_cancel() {
    let ctx = tasty_egui_theme::new_context();
    let mut model = Picker::with_restart().model;
    model.load(&json!({"default":"system","rows":[
        {"name":"Old","id":"old","status":"expired"}
    ]}));
    let actions = [
        "picker.make_default",
        "picker.sign_in_again",
        "picker.add",
        "picker.restart_running",
    ];
    let (idle, _) = frame(&mut model, &ctx, PAGE, vec![]);
    for label in actions {
        assert_eq!(drawn(&idle, label).len(), 1, "{label}");
    }
    model.job = Some(("j".into(), Instant::now()));
    let (busy, _) = frame(&mut model, &ctx, PAGE, vec![]);
    for label in actions {
        assert!(drawn(&busy, label).is_empty(), "{label}");
    }
    assert_eq!(drawn(&busy, "picker.signing_in").len(), 1);
    let action = click(&mut model, &ctx, PAGE, "picker.cancel");
    assert!(matches!(action, Some(Request::Cancel(job)) if job == "j"));
}

#[test]
fn only_the_restart_page_restarts_and_shows_the_result() {
    let ctx = tasty_egui_theme::new_context();
    let accounts = json!({"default":"system","rows":[]});
    let mut plain = Picker::default().model;
    plain.load(&accounts);
    let (output, _) = frame(&mut plain, &ctx, PAGE, vec![]);
    assert!(drawn(&output, "picker.restart_running").is_empty());

    let ctx = tasty_egui_theme::new_context();
    let mut model = Picker::with_restart().model;
    model.load(&accounts);
    let action = click(&mut model, &ctx, PAGE, "picker.restart_running").unwrap();
    assert!(matches!(action, Request::Restart));
    let done = json!({"message":"2 restarted"});
    model.respond(&action, Ok(done), &Translator::default());
    let (output, _) = frame(&mut model, &ctx, PAGE, vec![]);
    assert_eq!(drawn(&output, "2 restarted").len(), 1);
}

/// 요청을 기록하는 가짜 제공자. 로그인 작업 하나의 상태와 계정 행을 정해 둔다.
struct Provider {
    job: &'static str,
    state: &'static str,
    rows: Value,
    log: Vec<String>,
}

impl Provider {
    fn new(job: &'static str) -> Self {
        Self {
            job,
            state: "signing_in",
            rows: json!([]),
            log: Vec::new(),
        }
    }

    fn answer(&mut self, request: &Request) -> Result<Value, IpcMethodError> {
        let (entry, reply) = match request {
            Request::List => ("list".into(), json!({"default":"system","rows":self.rows})),
            Request::Add(name) => (format!("add {name}"), json!({"job":self.job})),
            Request::Status(job) => (format!("status {job}"), json!({"state":self.state})),
            _ => panic!("unexpected request"),
        };
        self.log.push(entry);
        Ok(reply)
    }

    /// 페이지를 열어 상태 조회 기한이 지난 뒤의 첫 그리기까지의 조회를 돌린다.
    fn show(&mut self, picker: &mut Picker, instance: u64) {
        let (_, model) = picker.page(instance);
        self.tick(model);
    }

    fn tick(&mut self, model: &mut Model) {
        let due = Instant::now() + 2 * POLL;
        model.tick(due, &Translator::default(), &mut |r| self.answer(r));
    }

    fn sign_in(&mut self, picker: &mut Picker) {
        let request = Request::Add("Work".into());
        let reply = self.answer(&request);
        picker
            .model
            .respond(&request, reply, &Translator::default());
        self.log.clear();
    }
}

fn job(picker: &Picker) -> Option<&str> {
    picker.model.job.as_ref().map(|(job, _)| job.as_str())
}

fn ids(picker: &Picker) -> Vec<&str> {
    picker
        .model
        .rows
        .iter()
        .map(|row| row.id.as_str())
        .collect()
}

#[test]
fn a_reopened_page_picks_up_the_sign_in_and_the_list() {
    for (state, left, error, accounts) in [
        ("signing_in", Some("a"), false, vec![]),
        ("done", None, false, vec!["work"]),
        ("failed", None, true, vec![]),
    ] {
        let mut provider = Provider::new("a");
        let mut picker = Picker::default();
        provider.show(&mut picker, 1);
        provider.sign_in(&mut picker);
        // 다른 인스턴스의 닫힘은 이 페이지와 무관하다.
        picker.model.name = Some("draft".into());
        picker.close(9);
        assert!(picker.popup.is_some());
        assert_eq!(picker.model.name.as_deref(), Some("draft"));
        assert!(picker.model.rows.is_empty(), "{state}");
        picker.close(1);
        assert!(picker.popup.is_none());
        assert!(picker.model.name.is_none());
        assert_eq!(job(&picker), Some("a"), "{state}");

        // 닫힌 사이 로그인이 끝나면 제공자의 목록에 새 계정이 생긴다.
        provider.state = state;
        if state == "done" {
            provider.rows = json!([{"name":"Work","id":"work","status":"ok"}]);
        }
        provider.show(&mut picker, 2);
        // 다시 연 뒤의 첫 목록 조회만으로 이미 보인다.
        assert_eq!(ids(&picker), accounts, "{state}");
        assert_eq!(provider.log, ["list", "status a"], "{state}");
        assert_eq!(job(&picker), left, "{state}");
        provider.log.clear();
        provider.tick(&mut picker.model);
        let next = if left.is_some() { "status a" } else { "list" };
        assert_eq!(provider.log, [next], "{state}");
        assert_eq!(picker.model.error.is_some(), error, "{state}");
        assert_eq!(ids(&picker), accounts, "{state}");
    }
}

#[test]
fn a_sign_in_stays_with_its_own_provider() {
    let (mut one, mut two) = (Provider::new("a"), Provider::new("b"));
    let (mut a, mut b) = (Picker::with_restart(), Picker::default());
    one.show(&mut a, 1);
    one.sign_in(&mut a);
    a.close(1);
    two.show(&mut b, 2);
    assert_eq!(job(&b), None);
    b.close(2);
    one.show(&mut a, 3);
    assert_eq!(job(&a), Some("a"));
    assert_eq!(one.log, ["list", "status a"]);
    assert_eq!(two.log, ["list"]);
}

#[test]
fn both_plugins_register_the_page_and_keep_only_setup_in_the_tools_menu() {
    use tasty_plugin_manifest::types::{Manifest, ToolAction};
    let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap();
    let mut titles = std::collections::BTreeSet::new();
    for plugin in ["claude", "codex"] {
        let dir = crates.join(format!("tasty-plugin-{plugin}"));
        let manifest = Manifest::load(&dir).unwrap();
        assert_eq!(manifest.api_version, "1.2");
        let [page] = manifest.contributes.account_pages.as_slice() else {
            panic!("{plugin} declares one account page");
        };
        assert_eq!(page.popup_id, ID);
        let tools = &manifest.contributes.tool;
        assert!(tools.iter().all(|item| item.id != ID));
        assert!(tools.iter().any(|item| item.id == "setup"));
        let popup = format!("{}/{ID}", manifest.id);
        assert!(!tools.iter().any(
            |item| matches!(&item.action, ToolAction::OpenPopup { popup_id } if *popup_id == popup)
        ));
        for locale in ["en", "ko", "ja", "zh-Hans"] {
            let tr = Translator::load(&dir.join("lang"), locale);
            assert_ne!(tr.t(&page.title_key), page.title_key);
            assert_ne!(tr.t("picker.make_default"), "picker.make_default");
        }
        assert!(titles.insert(page.title_key.clone()));
    }
}
