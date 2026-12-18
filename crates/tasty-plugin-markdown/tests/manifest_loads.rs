//! 본 plugin 의 매니페스트가 `tasty-plugin-manifest` 의 schema 검증을 통과하는지
//! self-contained 검증. crate 가 `BUILTINS` 에 등록되지 않아 host 머지 경로가
//! 회귀를 잡지 못하므로, 본 통합 테스트가 schema 정합성 안전망 역할을 한다.

use std::path::{Path, PathBuf};
use tasty_plugin_manifest::{Manifest, SettingsItemDecl};
use tasty_plugin_sdk::Translator;

#[test]
fn manifest_loads_and_validates() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let m = Manifest::load(&dir).expect("manifest should load + validate");
    assert_eq!(m.id, "com.tasty.markdown");
    assert_eq!(m.surface_kinds.len(), 1);
    assert_eq!(m.surface_kinds[0].kind, "markdown");
    assert!(
        m.surface_kinds[0].default_colors.is_some(),
        "default_colors block should be preserved (F.H schema demo)"
    );
}

/// markdown kind 는 원문 mirror 와 바탕 포커스만 선언한다.
#[test]
fn markdown_kind_declares_mirror_content_and_bed_focus() {
    let m = tasty_plugin_manifest::Manifest::load(&std::path::PathBuf::from(env!(
        "CARGO_MANIFEST_DIR"
    )))
    .expect("load");
    let kind = m
        .surface_kinds
        .iter()
        .find(|k| k.kind == "markdown")
        .expect("markdown kind");
    assert_eq!(
        kind.capabilities,
        tasty_plugin_manifest::SurfaceKindCapabilityDecl {
            remote_control: Some(true),
            remote_display: Some(true),
            mirror_mesh: Some(false),
            mirror_content: Some(true),
            bed_focus: Some(true),
            ..Default::default()
        }
    );
}

/// 확대·축소 요청을 받도록 구독을 선언한다.
#[test]
fn markdown_subscribes_to_zoom_requests() {
    let m = Manifest::load(&PathBuf::from(env!("CARGO_MANIFEST_DIR"))).expect("load");
    assert!(
        m.event_subscribe
            .iter()
            .any(|k| k == "surface.zoom_requested"),
        "{:?}",
        m.event_subscribe
    );
}

/// 설정 페이지의 `zoom` 수치 항목.
#[derive(Debug)]
struct ZoomItem {
    label_key: String,
    storage_key: String,
    default: f64,
    min: Option<f64>,
    max: Option<f64>,
    suffix_key: String,
}

fn zoom_item(crate_dir: &Path, page_id: &str) -> ZoomItem {
    let m = Manifest::load(crate_dir).expect("load");
    let page = m
        .contributes
        .settings_pages
        .iter()
        .find(|p| p.id == page_id)
        .expect("settings page");
    page.items
        .iter()
        .find_map(|item| match item {
            SettingsItemDecl::Number {
                id,
                label_key,
                storage_key,
                default,
                min,
                max,
                suffix_key,
                integer: _,
            } if id == "zoom" => Some(ZoomItem {
                label_key: label_key.clone(),
                storage_key: storage_key.clone(),
                default: default.value(),
                min: min.map(|v| v.value()),
                max: max.map(|v| v.value()),
                suffix_key: suffix_key.clone().expect("suffix"),
            }),
            _ => None,
        })
        .expect("zoom item")
}

/// markdown 설정 창의 기본 배율 항목은 html 항목과 같은 모양이고, 라벨·단위 문구도 언어마다 같다.
#[test]
fn the_zoom_setting_matches_the_html_viewer() {
    let md_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let html_dir = md_dir.join("../tasty-plugin-html");
    let md = zoom_item(&md_dir, "markdown");
    let html = zoom_item(&html_dir, "html");
    assert_eq!(
        (&md.storage_key, md.default, md.min, md.max),
        (&html.storage_key, html.default, html.min, html.max)
    );
    for locale in ["en", "ko", "ja", "zh-Hans"] {
        let md_tr = Translator::load(&md_dir.join("lang"), locale);
        let html_tr = Translator::load(&html_dir.join("lang"), locale);
        assert_eq!(
            md_tr.t(&md.label_key),
            html_tr.t(&html.label_key),
            "{locale}"
        );
        assert_eq!(
            md_tr.t(&md.suffix_key),
            html_tr.t(&html.suffix_key),
            "{locale}"
        );
        assert_ne!(md_tr.t(&md.label_key), md.label_key, "{locale}");
    }
}

#[test]
fn markdown_fallback_backgrounds_match_the_host_focus_palette() {
    let manifest = Manifest::load(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
    let colors = manifest.surface_kinds[0].default_colors.as_ref().unwrap();
    let host = tasty_themes::mocha_fallback();
    assert_eq!(colors.focused_bg, Some(host.surface_bed_focused()));
    assert_eq!(colors.unfocused_bg, Some(host.surface_bed_unfocused()));
    assert_ne!(colors.focused_bg, colors.unfocused_bg);
}
