//! image 매니페스트의 kind 능력 선언을 검사한다.

use std::path::PathBuf;
use tasty_plugin_manifest::{Manifest, SurfaceKindCapabilityDecl};

/// image kind는 원격 제어·표시와 메시 전송, 바탕 포커스를 지원한다.
#[test]
fn image_kind_declares_remote_mesh_and_bed_focus() {
    let m = Manifest::load(&PathBuf::from(env!("CARGO_MANIFEST_DIR"))).expect("load");
    let kind = m
        .surface_kinds
        .iter()
        .find(|k| k.kind == "image")
        .expect("image kind");
    assert_eq!(
        kind.capabilities,
        SurfaceKindCapabilityDecl {
            remote_control: Some(true),
            remote_display: Some(true),
            mirror_mesh: Some(true),
            bed_focus: Some(true),
            ..Default::default()
        }
    );
}
