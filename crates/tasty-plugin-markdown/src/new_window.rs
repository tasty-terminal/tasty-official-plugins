//! 우클릭 메뉴의 "새 윈도우로 열기". 같은 파일을 플러그인 창에 한 번 더 연다.
//! 창의 제목 표시줄·크기·닫기는 호스트가 관리하고, 창 안의 문서는 일반 markdown surface다.

use serde_json::{Value, json};
use tasty_plugin_protocol::window::{Declaration, Owner};
use tasty_plugin_sdk::HostHandle;

use crate::MdDoc;

/// 매니페스트 `[[contributes.commands]]`와 `[[contributes.menu_items]]`가 가리키는 명령 id.
pub(crate) const OPEN_IN_NEW_WINDOW_COMMAND: &str = "open_in_new_window";
/// `on_start`에서 선언하는 문서 창의 id.
const DOCUMENT_WINDOW_ID: &str = "document";

/// 문서 창 선언. 크기를 정하지 않아 호스트의 새 창 크기를 쓴다.
/// 인스턴스가 하나이면 다시 열 때 앞서 연 문서가 그대로 남으므로 여러 개를 허용한다.
fn document_window() -> Declaration {
    Declaration {
        id: DOCUMENT_WINDOW_ID.to_string(),
        kind: "markdown".to_string(),
        title_i18n_key: "surface.kind.markdown".to_string(),
        default_size: None,
        min_size: None,
        resizable: true,
        multi_instance: true,
        owner: Owner::None,
    }
}

/// 선언은 프로세스가 끝나면 지워지므로 시작할 때마다 한다. 실패하면 새 창이 열리지 않는다.
pub(crate) fn declare(host: &HostHandle) {
    if let Err(e) = host.declare_window(&document_window()) {
        tracing::warn!("markdown: window '{DOCUMENT_WINDOW_ID}' declaration failed: {e}");
    }
}

/// 새 창의 surface 인자. 이 머신에서 읽을 파일이 없는 문서(파일 없이 연 문서, 원격 mirror)는 None이다.
fn window_params(doc: &MdDoc) -> Option<Value> {
    if doc.remote.is_some() {
        return None;
    }
    doc.file_path.as_ref().map(|file| json!({ "file": file }))
}

/// `doc`의 파일을 새 창에 연다. 원래 surface의 문서는 바꾸지 않는다.
/// 명령 콜백 안에서 불러야 호스트가 사용자 요청으로 보고 새 창에 포커스를 준다.
pub(crate) fn open(host: &HostHandle, surface_id: u32, doc: &MdDoc) {
    let Some(params) = window_params(doc) else {
        tracing::info!("markdown surface {surface_id}: no local file to open in a new window");
        return;
    };
    if let Err(e) = host.open_window(DOCUMENT_WINDOW_ID, params) {
        tracing::warn!("markdown surface {surface_id}: new window did not open: {e}");
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use tasty_plugin_manifest::{CommandScope, Manifest};
    use tasty_plugin_sdk::Translator;

    use super::*;

    fn crate_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
    }

    /// 메뉴 항목은 markdown surface에만 있고, 그 명령은 이 플러그인이 처리한다.
    #[test]
    fn the_menu_item_runs_the_command_on_markdown_surfaces_only() {
        let m = Manifest::load(&crate_dir()).expect("manifest");
        let items: Vec<_> = m
            .contributes
            .menu_items
            .iter()
            .map(|i| (i.menu.as_str(), i.when.as_deref(), i.command.as_str()))
            .collect();
        assert_eq!(
            items,
            [("surface", Some("kind=markdown"), OPEN_IN_NEW_WINDOW_COMMAND)]
        );
        let command = m
            .contributes
            .commands
            .iter()
            .find(|c| c.id == OPEN_IN_NEW_WINDOW_COMMAND)
            .expect("command");
        assert_eq!(command.scope, CommandScope::Surface);
        assert!(command.action.is_none());
        assert_eq!(command.default_keybinding, None);
    }

    #[test]
    fn the_label_and_window_title_exist_in_every_language() {
        let m = Manifest::load(&crate_dir()).expect("manifest");
        let label = &m
            .contributes
            .commands
            .iter()
            .find(|c| c.id == OPEN_IN_NEW_WINDOW_COMMAND)
            .expect("command")
            .title_i18n_key;
        let title = document_window().title_i18n_key;
        let mut labels = std::collections::HashSet::new();
        for locale in ["en", "ko", "ja", "zh-Hans"] {
            let tr = Translator::load(&crate_dir().join("lang"), locale);
            assert_ne!(&tr.t(label), label, "{locale}");
            assert_ne!(tr.t(&title), title, "{locale}");
            labels.insert(tr.t(label).to_string());
        }
        // 빠진 언어는 영어로 대신하므로 네 문구가 서로 다른지로 확인한다.
        assert_eq!(labels.len(), 4, "{labels:?}");
    }

    #[test]
    fn the_window_declaration_is_valid_and_allows_several_documents() {
        let decl = document_window();
        decl.validate().expect("valid declaration");
        assert!(decl.multi_instance);
        let m = Manifest::load(&crate_dir()).expect("manifest");
        assert!(m.surface_kinds.iter().any(|k| k.kind == decl.kind));
    }

    /// 새 창은 같은 파일을 연다. 읽기를 미룬 대용량 문서도 같고, 새 창에서 확인을 다시 묻는다.
    #[test]
    fn a_local_document_opens_the_same_file() {
        let file = "/no/such/dir/a.md".to_string();
        for doc in [
            MdDoc::new(Some(file.clone())),
            MdDoc::new_deferred(Some(file.clone())),
        ] {
            assert_eq!(window_params(&doc), Some(json!({ "file": file })));
        }
    }

    /// 원격 경로를 이 머신에서 열면 다른 파일이 뜬다.
    #[test]
    fn a_document_without_a_local_file_opens_nothing() {
        assert_eq!(window_params(&MdDoc::new(None)), None);
        assert_eq!(
            window_params(&MdDoc::new_remote("/srv/a.md".to_string())),
            None
        );
    }
}
