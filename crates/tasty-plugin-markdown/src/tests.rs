use super::*;
use crate::addr_nav::AddrEffect;
use crate::popup::format_size;

#[test]
fn reload_of_an_open_document_returns_ok() {
    let mut p = MarkdownPlugin::new(Translator::default());
    p.docs.insert(42, MdDoc::new(None));
    let resp = p
        .markdown_reload(&json!({ "surface": 42 }))
        .expect("reload should succeed");
    assert_eq!(resp["ok"], json!(true));
    assert_eq!(resp["surface_id"], json!(42));
}

/// 이 plugin이 모르는 surface ID는 성공으로 답하지 않는다.
#[test]
fn reload_of_an_unknown_surface_is_invalid_params() {
    let mut p = MarkdownPlugin::new(Translator::default());
    let err = p
        .markdown_reload(&json!({ "surface": 42 }))
        .expect_err("unknown surface must be rejected");
    assert_eq!(err.code, -32602);
    assert!(err.message.contains("42"), "{}", err.message);
    assert!(
        err.message.contains("not a markdown surface"),
        "{}",
        err.message
    );
}

/// 감시의 자기 호출은 surface 해제와 엇갈릴 수 있어 닫힌 surface를 오류로 다루지 않는다.
#[test]
fn watch_reload_of_a_closed_surface_is_ignored() {
    let mut p = MarkdownPlugin::new(Translator::default());
    let resp = p
        .watch_reload(&json!({ "surface": 42 }))
        .expect("closed surface must not fail the watch request");
    assert_eq!(resp["ok"], json!(true));
    assert!(p.docs.is_empty());
}

#[test]
fn reload_without_surface_id_is_invalid_params() {
    let mut p = MarkdownPlugin::new(Translator::default());
    let err = p.markdown_reload(&json!({})).unwrap_err();
    assert_eq!(err.code, -32602);
    assert!(err.message.contains("surface"));
}

#[test]
fn create_surface_loads_missing_file_as_error() {
    let mut p = MarkdownPlugin::new(Translator::default());
    // SDK 가 넘기는 envelope 형태(file 은 nested `params.file`)로 구성한다.
    p.create_surface(SurfaceCreateCtx {
        surface_id: 1,
        kind: "markdown".into(),
        cwd: None,
        params: json!({
            "surface_id": 1,
            "kind": "markdown",
            "params": { "file": "\0nonexistent-md-for-test" }
        }),
    });
    let doc = p.docs.get(&1).expect("doc inserted");
    assert!(doc.load_error.is_some());
    assert!(doc.content.is_empty());
}

// 생성 결과의 snapshot에 경로를 넣어 다음 실행에서 복원할 수 있어야 한다.
#[test]
fn create_surface_carries_file_in_snapshot() {
    let mut p = MarkdownPlugin::new(Translator::default());
    let res = p.create_surface(SurfaceCreateCtx {
        surface_id: 1,
        kind: "markdown".into(),
        cwd: None,
        params: json!({
            "surface_id": 1,
            "kind": "markdown",
            "params": { "file": "/tmp/x.md" }
        }),
    });
    assert_eq!(
        res.snapshot,
        Some(json!({ "file": "/tmp/x.md" })),
        "create 는 file 을 snapshot 으로 실어야 한다"
    );
}

// layout 재시작 복원 경로: restore 는 create 가 실은 snapshot({file}) 을 그대로
// 받아 같은 문서를 열고, snapshot 을 재반환해 다음 저장에도 file 을 유지한다.
#[test]
fn restore_surface_reopens_from_snapshot_and_re_carries_it() {
    let mut p = MarkdownPlugin::new(Translator::default());
    let res = p.restore_surface(SurfaceRestoreCtx {
        surface_id: 2,
        kind: "markdown".into(),
        data: json!({ "file": "/tmp/x.md" }),
    });
    assert!(p.docs.contains_key(&2), "restore 가 문서를 연다");
    assert_eq!(
        res.snapshot,
        Some(json!({ "file": "/tmp/x.md" })),
        "restore 도 snapshot 을 재반환해야 다음 저장에 file 이 남는다"
    );
}

// file 없는 빈 markdown 은 저장할 snapshot 이 없어 None — 호스트는 기존 캐시 유지.
#[test]
fn create_without_file_yields_no_snapshot() {
    let mut p = MarkdownPlugin::new(Translator::default());
    let res = p.create_surface(SurfaceCreateCtx {
        surface_id: 3,
        kind: "markdown".into(),
        cwd: None,
        params: json!({ "surface_id": 3, "kind": "markdown", "params": {} }),
    });
    assert_eq!(res.snapshot, None);
}

/// `tasty-md-<tag>-` 로 시작하는 시험 전용 폴더. 정상 경로는 시험 끝에서 `close`로 지우고,
/// 패닉으로 풀리면 drop 이 지운다.
fn md_scratch(tag: &str) -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix(&format!("tasty-md-{tag}-"))
        .tempdir()
        .expect("시험 폴더 생성")
}

/// 확인 기준을 초과한 파일만 대용량으로 판정한다.
#[test]
fn file_exceeds_limit_gates_over_only() {
    let dir = md_scratch("limit");
    let big = dir
        .path()
        .join(format!("tasty-md-big-{}.md", std::process::id()));
    let exact = dir
        .path()
        .join(format!("tasty-md-exact-{}.md", std::process::id()));
    let small = dir
        .path()
        .join(format!("tasty-md-small-{}.md", std::process::id()));
    std::fs::write(&big, vec![b'x'; LARGE_FILE_LIMIT_BYTES as usize + 1]).unwrap();
    std::fs::write(&exact, vec![b'x'; LARGE_FILE_LIMIT_BYTES as usize]).unwrap();
    std::fs::write(&small, vec![b'x'; 500 * 1024]).unwrap();

    assert_eq!(
        file_exceeds_limit(big.to_str().unwrap()),
        Some(LARGE_FILE_LIMIT_BYTES + 1)
    );
    // 정확히 임계값 → None (초과만 게이트).
    assert_eq!(file_exceeds_limit(exact.to_str().unwrap()), None);
    assert_eq!(file_exceeds_limit(small.to_str().unwrap()), None);
    // 없는 파일 → None (게이트 통과, 로드 시 error 표시).
    assert_eq!(file_exceeds_limit("\0nonexistent-md-for-test"), None);

    dir.close().expect("시험 폴더 정리 실패");
}

/// deferred 문서는 [열기] 확정(`resume_load`) 전까지 read 를 보류한다.
#[test]
fn deferred_doc_holds_read_until_resume() {
    let dir = md_scratch("deferred");
    let path = dir
        .path()
        .join(format!("tasty-md-deferred-{}.md", std::process::id()));
    std::fs::write(&path, b"# hello deferred").unwrap();
    let mut doc = MdDoc::new_deferred(Some(path.to_string_lossy().into_owned()));
    assert!(doc.pending_large);
    assert!(doc.content.is_empty());
    // 확정 후 실제 로드.
    doc.resume_load();
    assert!(!doc.pending_large);
    assert!(doc.content.contains("hello deferred"));
    dir.close().expect("시험 폴더 정리 실패");
}

/// 파일이 삭제되면 다시 읽을 때 load_error에 기록한다.
#[test]
fn force_reload_detects_external_deletion_as_error() {
    let dir = md_scratch("delpoll");
    let path = dir
        .path()
        .join(format!("tasty-md-delpoll-{}.md", std::process::id()));
    std::fs::write(&path, b"# hello poll").unwrap();
    let mut doc = MdDoc::new(Some(path.to_string_lossy().into_owned()));
    // 정상 로드 baseline.
    assert!(!doc.content.is_empty());
    assert!(doc.load_error.is_none());

    // 외부 삭제 → force_reload 가 read_now 실패를 load_error 로 남긴다.
    std::fs::remove_file(&path).unwrap();
    doc.force_reload();
    assert!(
        doc.load_error.is_some(),
        "삭제가 error 상태로 감지되어야 한다"
    );
    dir.close().expect("시험 폴더 정리 실패");
}

#[test]
fn format_size_and_basename_examples() {
    assert_eq!(format_size(2 * 1024 * 1024 + 200 * 1024), "2.2 MB");
    assert_eq!(format_size(12 * 1024 * 1024), "12 MB");
    #[cfg(not(windows))]
    assert_eq!(crate::popup::basename("/docs/big-notes.md"), "big-notes.md");
}

#[test]
fn parse_recent_extracts_paths_in_order() {
    let v = json!({ "recent": [
        { "path": "/a/first.md", "file_name": "first.md" },
        { "path": "/b/second.md", "file_name": "second.md" },
    ]});
    assert_eq!(parse_recent(&v), vec!["/a/first.md", "/b/second.md"]);
}

#[test]
fn parse_recent_tolerates_missing_or_malformed() {
    assert!(parse_recent(&json!({})).is_empty());
    assert!(parse_recent(&json!({ "recent": "nope" })).is_empty());
    // path 없는 항목은 건너뛴다.
    assert_eq!(
        parse_recent(&json!({ "recent": [{ "file_name": "x" }, { "path": "/ok.md" }] })),
        vec!["/ok.md"]
    );
}

#[test]
fn surface_param_file_reads_nested_and_flat() {
    assert_eq!(
        surface_param_file(&json!({ "params": { "file": "/a/b.md" } })).as_deref(),
        Some("/a/b.md")
    );
    assert_eq!(
        surface_param_file(&json!({ "file": "/c/d.md" })).as_deref(),
        Some("/c/d.md")
    );
    assert_eq!(surface_param_file(&json!({ "params": {} })), None);
}

/// `reload_webview` 는 `self.host` 가 없으면(on_start 전) 조용히 no-op 해야 한다 —
/// panic 하지 않고 경고 로그만 남긴다.
#[test]
fn reload_webview_without_host_is_noop() {
    let mut p = MarkdownPlugin::new(Translator::default());
    p.docs.insert(7, MdDoc::new(None));
    p.reload_webview(7, SetUrlKind::Plain); // host 없음 — panic 하지 않아야 한다.
}

#[test]
fn reopening_or_destroying_a_surface_discards_its_mermaid_url() {
    let mut p = MarkdownPlugin::new(Translator::default());
    let host = mermaid_reg::tests::ScriptHost::default();
    for sid in 1..=4 {
        p.open_file_surface(sid, None);
        let scripts = p.mermaid_scripts.get_mut();
        assert!(scripts.resolve(&host, sid, true, true, "js").is_some());
    }
    assert_eq!(host.take().len(), 4);
    p.open_file_surface(1, None);
    p.open_remote_surface(2, "remote.md".into());
    p.destroy_surface(3);

    assert_eq!(p.resolve_mermaid(&host, 2, &p.docs[&2], true), None);
    assert!(host.take().is_empty());
    // 교체하거나 닫은 문서의 등록은 없어야 하고, 그대로인 4번 화면만 해제할 수 있다.
    for sid in 1..=4 {
        p.mermaid_scripts.get_mut().reset(&host, sid);
    }
    assert_eq!(
        host.take(),
        [json!({"surface_id": 4, "name": "mermaid.min.js", "source": null})]
    );
    assert!(p.resolve_mermaid(&host, 1, &p.docs[&1], true).is_some());
    assert_eq!(host.take().len(), 1);
}

fn mirror_create(p: &mut MarkdownPlugin, surface_id: u32, file: &str) -> SurfaceResult {
    p.create_surface(SurfaceCreateCtx {
        surface_id,
        kind: "markdown".into(),
        cwd: None,
        params: json!({
            "surface_id": surface_id,
            "kind": "markdown",
            "params": { "display_name": "notes.md", "remote": { "file": file } }
        }),
    })
}

fn content_result(
    surface_id: u32,
    request_id: u64,
    ok: bool,
    source: &str,
) -> MirrorContentResultWire {
    MirrorContentResultWire {
        surface_id,
        request_id,
        ok,
        file: None,
        source: ok.then(|| source.to_string()),
        reason: (!ok).then(|| source.to_string()),
    }
}

/// mirror 문서는 경로가 이 머신에 실재해도 읽지 않는다 — 그 경로는 원격 호스트의 것이다.
#[test]
fn remote_create_never_reads_the_local_file() {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let seq = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = md_scratch("remote");
    let path = dir
        .path()
        .join(format!("tasty-md-remote-{}-{seq}.md", std::process::id()));
    std::fs::write(&path, b"# local content").unwrap();
    let mut p = MarkdownPlugin::new(Translator::default());
    let res = mirror_create(&mut p, 5, &path.to_string_lossy());
    let doc = p.docs.get(&5).expect("doc inserted");
    assert!(doc.content.is_empty(), "로컬 파일을 읽으면 안 된다");
    assert!(doc.load_error.is_none());
    assert!(
        doc.base_dir.is_none(),
        "상대경로가 로컬 디렉토리로 풀리면 안 된다"
    );
    assert_eq!(
        doc.file_path.as_deref(),
        Some(path.to_string_lossy().as_ref())
    );
    assert!(doc.remote.is_some());
    // mirror 워크스페이스는 저장되지 않는다 — 원격 경로를 로컬 layout 에 남기지 않는다.
    assert_eq!(res.snapshot, None);

    // 재읽기 경로(idle 감시·markdown.reload)도 로컬 read 로 흘러가지 않는다.
    p.docs.get_mut(&5).unwrap().force_reload();
    assert!(p.docs[&5].content.is_empty());
    let resp = p.markdown_reload(&json!({ "surface": 5 })).unwrap();
    assert_eq!(resp["ok"], json!(true));
    assert!(p.docs[&5].content.is_empty());

    dir.close().expect("시험 폴더 정리 실패");
}

#[test]
fn surface_param_remote_file_requires_the_remote_object() {
    assert_eq!(
        surface_param_remote_file(&json!({ "params": { "remote": { "file": "/r/a.md" } } }))
            .as_deref(),
        Some("/r/a.md")
    );
    // 원격이 파일 없이 연 문서도 mirror 문서다.
    assert_eq!(
        surface_param_remote_file(&json!({ "params": { "remote": {} } })).as_deref(),
        Some("")
    );
    assert_eq!(
        surface_param_remote_file(&json!({ "params": { "file": "/l/a.md" } })),
        None
    );
    assert_eq!(
        surface_param_remote_file(&json!({ "remote": { "file": "/r/a.md" } })),
        None
    );
}

/// restore data 는 envelope 이 아니라 params 객체 그 자체다 — kind 대기 placeholder 가
/// 실제화될 때 host 가 생성 params 와 같은 모양을 싣는다. 로컬 문서의 snapshot
/// (`{"file": ...}`)은 mirror 문서로 읽히면 안 된다.
#[test]
fn remote_file_of_reads_restore_data_and_ignores_local_snapshots() {
    assert_eq!(
        remote_file_of(&json!({ "display_name": "a.md", "remote": { "file": "/r/a.md" } }))
            .as_deref(),
        Some("/r/a.md")
    );
    assert_eq!(remote_file_of(&json!({ "file": "/l/a.md" })), None);
}

#[test]
fn remote_result_applies_only_to_the_pending_request() {
    let mut doc = MdDoc::new_remote("/r/notes.md".into());
    // 대기 중인 요청이 없으면 아무것도 반영하지 않는다.
    assert!(!doc.apply_remote_result(content_result(1, 7, true, "# a")));
    assert!(doc.content.is_empty());

    doc.remote.as_mut().unwrap().pending = Some(8);
    doc.remote.as_mut().unwrap().stale = true;
    // 옛 요청의 늦은 회신은 버린다.
    assert!(!doc.apply_remote_result(content_result(1, 7, true, "# old")));
    assert!(doc.content.is_empty());

    assert!(doc.apply_remote_result(content_result(1, 8, true, "# new")));
    assert_eq!(doc.content, "# new");
    let remote = doc.remote.as_ref().unwrap();
    assert_eq!(remote.pending, None);
    assert!(remote.loaded);
    assert!(!remote.stale, "최신 원문을 받으면 stale 표시가 풀린다");
    assert_eq!(
        doc.remote_view(),
        Some(render::RemoteView {
            loading: false,
            stale: false,
            disconnected: false,
            addr_failure: None,
            addr_waiting: None,
        })
    );
}

#[test]
fn remote_failure_moves_reason_into_load_error() {
    let mut doc = MdDoc::new_remote("/r/notes.md".into());
    doc.remote.as_mut().unwrap().pending = Some(3);
    assert!(doc.apply_remote_result(content_result(1, 3, false, "permission denied")));
    assert_eq!(doc.load_error.as_deref(), Some("permission denied"));
    assert_eq!(doc.remote.as_ref().unwrap().pending, None);
}

/// 연결이 끊겨 회신이 영영 안 올 때 host 가 보내는 abandon 은 기다리던 요청을 끝내고 문서를
/// 끊김 상태로 둔다 — 이미 원문을 받은 문서도 그렇다. 받은 원문은 지우지 않고, 다음 성공
/// 회신이 끊김을 푼다.
#[test]
fn abandon_marks_the_document_disconnected_even_after_content_arrived() {
    let mut loading = MdDoc::new_remote("/r/notes.md".into());
    loading.remote.as_mut().unwrap().pending = Some(4);
    assert!(loading.apply_remote_result(content_result(
        1,
        MIRROR_ABANDON_REQUEST_ID,
        false,
        "gone"
    )));
    assert_eq!(loading.remote.as_ref().unwrap().pending, None);
    assert!(loading.remote_view().unwrap().disconnected);

    let mut loaded = MdDoc::new_remote("/r/notes.md".into());
    loaded.remote.as_mut().unwrap().pending = Some(5);
    assert!(loaded.apply_remote_result(content_result(1, 5, true, "# kept")));
    assert!(
        loaded.apply_remote_result(content_result(1, MIRROR_ABANDON_REQUEST_ID, false, "gone")),
        "원문을 받은 문서도 끊김을 그리러 다시 그린다"
    );
    assert!(loaded.remote_view().unwrap().disconnected);
    assert_eq!(loaded.content, "# kept", "받은 원문은 지우지 않는다");
    assert!(
        !loaded.apply_remote_result(content_result(1, MIRROR_ABANDON_REQUEST_ID, false, "gone")),
        "이미 끊김이면 다시 그리지 않는다"
    );

    loaded.remote.as_mut().unwrap().pending = Some(6);
    assert!(loaded.apply_remote_result(content_result(1, 6, true, "# back")));
    assert!(!loaded.remote_view().unwrap().disconnected);
    assert_eq!(loaded.content, "# back");
}

#[test]
fn change_signal_marks_a_shown_document_stale_once_and_ignores_local_documents() {
    let mut doc = MdDoc::new_remote("/r/notes.md".into());
    doc.remote.as_mut().unwrap().pending = Some(1);
    assert!(doc.apply_remote_result(content_result(1, 1, true, "# shown")));
    assert_eq!(doc.on_remote_changed(), RemoteChange::Redraw);
    assert_eq!(
        doc.on_remote_changed(),
        RemoteChange::Ignore,
        "이미 stale 이면 다시 그리지 않는다"
    );
    assert_eq!(doc.content, "# shown", "신호만으로 원문을 다시 받지 않는다");
    assert_eq!(MdDoc::new(None).on_remote_changed(), RemoteChange::Ignore);
}

/// 원문 대신 끊김·실패를 보여 주는 문서는 신호에 다시 요청한다 — 재연결 직후 host 가 보내는
/// 신호가 끊김 화면을 스스로 걷어내는 경로다. 이미 받는 중이면 그 회신을 기다린다.
#[test]
fn change_signal_refetches_a_document_that_shows_no_content() {
    let mut disconnected = MdDoc::new_remote("/r/notes.md".into());
    disconnected.remote.as_mut().unwrap().pending = Some(1);
    assert!(disconnected.apply_remote_result(content_result(1, 1, true, "# shown")));
    assert!(disconnected.apply_remote_result(content_result(
        1,
        MIRROR_ABANDON_REQUEST_ID,
        false,
        "gone"
    )));
    assert_eq!(disconnected.on_remote_changed(), RemoteChange::Refetch);
    assert!(
        !disconnected.remote.as_ref().unwrap().stale,
        "끊김 화면에는 stale 표시를 켜지 않는다"
    );

    let mut failed = MdDoc::new_remote("/r/notes.md".into());
    failed.remote.as_mut().unwrap().pending = Some(2);
    assert!(failed.apply_remote_result(content_result(1, 2, false, "permission denied")));
    assert_eq!(failed.on_remote_changed(), RemoteChange::Refetch);

    failed.remote.as_mut().unwrap().pending = Some(3);
    assert_eq!(failed.on_remote_changed(), RemoteChange::Ignore);
}

// ---- 찾아보기… 의 출발 폴더 ----

#[test]
fn picker_start_reads_local_observed_cwd_not_the_gated_cwd() {
    // `inherit_cwd` 가 꺼져 `cwd` 가 null 이어도 피커는 보고 있던 폴더에서 출발한다.
    let start = PickerStart::from_context(&json!({
        "cwd": null,
        "observed_cwd": "/work/proj",
        "origin_surface_id": 7,
    }));
    assert_eq!(start.dir.as_deref(), Some("/work/proj"));
    assert_eq!(start.origin_surface_id, Some(7));
}

#[test]
fn picker_start_on_mirror_reads_remote_cwd_only() {
    // mirror 면 원격 경로 키만 읽는다 — 로컬 키가 섞여 와도 원격 피커에 로컬 경로를 싣지 않는다.
    let start = PickerStart::from_context(&json!({
        "mirror": true,
        "local_surface_id": 9,
        "origin_surface_id": 9,
        "remote_cwd": "/srv/remote",
        "observed_cwd": "/should/not/be/used",
    }));
    assert_eq!(start.dir.as_deref(), Some("/srv/remote"));
    assert_eq!(start.origin_surface_id, Some(9));
    assert!(start.remote);
}

// ---- 확정 경로 조합 ----

fn start(dir: Option<&str>, remote: bool) -> PickerStart {
    PickerStart {
        dir: dir.map(str::to_string),
        origin_surface_id: Some(1),
        remote,
    }
}

/// 로컬 surface의 상대경로는 observed_cwd 기준으로 조합한다. 구분자는 로컬 OS 규칙이다.
#[test]
fn a_local_relative_path_joins_the_observed_cwd() {
    let expected = std::path::Path::new("/work/proj")
        .join("docs/a.md")
        .to_string_lossy()
        .into_owned();
    assert_eq!(
        popup::resolve_confirmed_path("docs/a.md", &start(Some("/work/proj"), false)),
        expected
    );
}

#[cfg(unix)]
#[test]
fn a_local_absolute_path_is_kept() {
    assert_eq!(
        popup::resolve_confirmed_path("/etc/a.md", &start(Some("/work/proj"), false)),
        "/etc/a.md"
    );
}

/// 원격 경로는 로컬 OS와 관계없이 원격 cwd의 모양으로 구분자를 고른다.
#[test]
fn a_remote_relative_path_uses_the_remote_separator() {
    let r = |dir: &str, input: &str| popup::resolve_confirmed_path(input, &start(Some(dir), true));
    assert_eq!(r("/srv/remote", "a.md"), "/srv/remote/a.md");
    assert_eq!(r("/srv/remote/", "docs/a.md"), "/srv/remote/docs/a.md");
    assert_eq!(r("C:\\Users\\me", "a.md"), "C:\\Users\\me\\a.md");
    assert_eq!(r("C:\\Users\\me\\", "a.md"), "C:\\Users\\me\\a.md");
    assert_eq!(r("\\\\host\\share", "a.md"), "\\\\host\\share\\a.md");
}

#[test]
fn a_remote_absolute_path_is_kept_whatever_its_os() {
    let r = |input: &str| popup::resolve_confirmed_path(input, &start(Some("/srv/remote"), true));
    assert_eq!(r("/etc/a.md"), "/etc/a.md");
    assert_eq!(r("D:\\notes\\a.md"), "D:\\notes\\a.md");
    assert_eq!(r("D:/notes/a.md"), "D:/notes/a.md");
    assert_eq!(r("\\\\host\\share\\a.md"), "\\\\host\\share\\a.md");
}

/// cwd를 모르거나 `~`로 시작하면 조합하지 않고 입력을 그대로 보낸다.
#[test]
fn an_unresolvable_path_is_sent_as_typed() {
    assert_eq!(
        popup::resolve_confirmed_path("a.md", &start(None, true)),
        "a.md"
    );
    assert_eq!(
        popup::resolve_confirmed_path("a.md", &start(Some(""), false)),
        "a.md"
    );
    assert_eq!(
        popup::resolve_confirmed_path("~/a.md", &start(Some("/srv/remote"), true)),
        "~/a.md"
    );
}

#[test]
fn picker_start_tolerates_missing_keys() {
    // 구버전 host(`cwd` 만 싣는다) — 깨지지 않고 비어 있다.
    assert_eq!(
        PickerStart::from_context(&json!({ "cwd": "/old" })),
        PickerStart::default()
    );
}

#[cfg(any(unix, windows))]
#[test]
fn trigger_params_carry_start_dir_and_origin() {
    let start = PickerStart {
        dir: Some("/work/proj".to_string()),
        origin_surface_id: Some(7),
        remote: false,
    };
    let params = popup::file_picker_trigger_params(42, &start);
    assert_eq!(params["owner_popup_instance"], json!(42));
    assert_eq!(params["start_dir"], json!("/work/proj"));
    assert_eq!(params["origin_surface_id"], json!(7));
    assert_eq!(params["filters"], json!(["md", "markdown"]));
}

/// 파일열기 팝업 [열기] 는 자기 팝업을 실어 보낸다 — host 가 이것으로 사용자 조작을 알아본다.
/// 빠지면 사용자가 연 탭이 에이전트 요청으로 분류된다(docs/features/file-handler/index.md#origin-소유권과-비동기-완료).
#[cfg(any(unix, windows))]
#[test]
fn file_open_dispatch_params_carry_the_owner_popup() {
    let params = popup::file_open_dispatch_params(42, "/work/a.md");
    assert_eq!(params["owner_popup_instance"], json!(42));
    assert_eq!(params["path"], json!("/work/a.md"));
    assert_eq!(params["depth"], json!("deep"));
    assert!(params.get("origin_surface_id").is_none());
}

/// 파일열기 팝업의 제자리 변환도 자기 팝업을 실어 보낸다. 주소창 이동은 팝업이 없어 싣지 않는다.
#[test]
fn navigate_params_carry_the_owner_popup_only_from_the_popup() {
    let from_popup = navigate_params(3, " /work/a.md ", Some(42)).expect("params");
    assert_eq!(
        from_popup,
        json!({ "surface_id": 3, "path": "/work/a.md", "owner_popup_instance": 42 })
    );
    let from_addr = navigate_params(3, "/work/a.md", None).expect("params");
    assert!(from_addr.get("owner_popup_instance").is_none());
    assert!(navigate_params(3, "  ", Some(42)).is_none());
}

/// 외부 호출자가 사용자 출처 증명 필드를 넣어도 host 로 다시 보낼 때는 모두 빠진다.
#[test]
fn a_forwarded_external_navigate_drops_every_user_proof_field() {
    let forwarded = forwarded_navigate_params(json!({
        "surface_id": 3,
        "path": "/work/a.md",
        "owner_popup_instance": 42,
        "picker_request_id": 9,
        "user_navigation_url": "about:blank#tasty-nav:browse:1",
        "origin_surface_id": 3,
    }));
    assert_eq!(forwarded, json!({ "surface_id": 3, "path": "/work/a.md" }));
}

/// mirror 문서의 주소창 이동은 버리지 않고 같은 surface 의 원격 이동으로 보낸다. 로컬은 로컬 이동이다.
#[test]
fn a_mirror_address_entry_navigates_the_same_surface_on_the_remote() {
    let mut p = MarkdownPlugin::new(Translator::default());
    mirror_create(&mut p, 1, "/remote/a.md");
    let intent = render::parse_nav_fragment("about:blank#tasty-nav:addr:17:%2Fremote%2Fb.md")
        .expect("addr intent");
    assert_eq!(
        nav_action(intent.clone(), p.docs.get(&1)),
        NavAction::NavigateRemote("/remote/b.md".into())
    );
    assert_eq!(
        navigate_params(1, "/remote/b.md", None),
        Some(json!({ "surface_id": 1, "path": "/remote/b.md" }))
    );
    p.docs.insert(2, MdDoc::new(None));
    assert_eq!(
        nav_action(intent.clone(), p.docs.get(&2)),
        NavAction::NavigateLocal("/remote/b.md".into())
    );
    // 연결이 끊긴 문서는 주소창이 읽기 전용이다. 늦게 온 신호도 보내지 않는다.
    p.docs
        .get_mut(&1)
        .unwrap()
        .remote
        .as_mut()
        .unwrap()
        .disconnected = true;
    assert_eq!(nav_action(intent, p.docs.get(&1)), NavAction::Ignore);
    // mirror 문서의 파일 링크는 원격 경로라 열지 않는다.
    assert_eq!(
        nav_action(render::NavIntent::Link("b.md".into()), p.docs.get(&1)),
        NavAction::Ignore
    );
}

/// `run.result` 의 실패 종류는 상태와 `reason_code`·`remote_reason` 필드로만 정한다. 결과 문장을 해석하지
/// 않으므로 문장에 "not found" 가 있어도 파일 없음이 아니다. 진행 중이면 결과가 아니다.
#[test]
fn navigate_run_results_are_classified_without_guessing_not_found() {
    use render::AddrFailureKind::{Cancelled, ConnectionLost, Internal, NotFound, Rejected};
    let failed = |kind| Some(AddrOutcome::Failed(kind));
    assert_eq!(
        classify_navigate_run(&json!({ "done": false, "state": "running" })),
        None
    );
    assert_eq!(
        classify_navigate_run(&json!({ "done": true, "state": "succeeded" })),
        Some(AddrOutcome::Succeeded)
    );
    assert_eq!(
        classify_navigate_run(
            &json!({ "done": true, "state": "failed", "reason_code": "not_found",
                     "remote_reason": "path not found: /x",
                     "result": "the remote could not apply the change: path not found: /x" })
        ),
        failed(NotFound)
    );
    assert_eq!(
        classify_navigate_run(
            &json!({ "done": true, "state": "failed", "remote_reason": "remote tab not found",
                     "result": "the remote could not apply the change: remote tab not found" })
        ),
        failed(Rejected("remote tab not found".into()))
    );
    // 원격 사유가 없는 실패(보내기 전 host 실패 포함)는 내부 실패다.
    assert_eq!(
        classify_navigate_run(&json!({ "done": true, "state": "failed",
                     "result": "the remote change was not sent because the journal stopped: x" })),
        failed(Internal)
    );
    assert_eq!(
        classify_navigate_run(&json!({ "done": true, "state": "unknown" })),
        failed(ConnectionLost)
    );
    assert_eq!(
        classify_navigate_run(&json!({ "done": true, "state": "cancelled" })),
        failed(Cancelled)
    );
    assert_eq!(
        classify_navigate_run(&json!({ "done": true, "state": "partial" })),
        failed(Internal)
    );
    for outcome in [
        AddrOutcome::Succeeded,
        AddrOutcome::Failed(NotFound),
        AddrOutcome::Failed(Rejected("permission denied".into())),
        AddrOutcome::Failed(ConnectionLost),
        AddrOutcome::Failed(Cancelled),
        AddrOutcome::Failed(Internal),
    ] {
        let (wire, reason) = outcome.as_wire();
        assert_eq!(AddrOutcome::from_wire(wire, reason), Some(outcome.clone()));
    }
    // 사유 없이 온 거절은 내부 실패 문장이 된다.
    assert_eq!(
        AddrOutcome::from_wire("rejected", None),
        Some(AddrOutcome::Failed(Internal))
    );
}

/// 실패는 입력값과 함께 보관하고, 더 새 이동이 있으면 옛 결과를 버린다. 성공과 dismiss 는 실패를 지운다.
#[test]
fn address_failures_follow_the_latest_entry_only() {
    let mut p = MarkdownPlugin::new(Translator::default());
    mirror_create(&mut p, 1, "/remote/a.md");
    let doc = p.docs.get_mut(&1).unwrap();
    doc.remote.as_mut().unwrap().addr_ticket = 2;
    let not_found = AddrOutcome::Failed(render::AddrFailureKind::NotFound);
    assert!(!doc.apply_addr_outcome(1, "/remote/old.md".into(), not_found.clone()));
    assert!(doc.apply_addr_outcome(2, "/remote/typo.md".into(), not_found.clone()));
    assert_eq!(
        doc.remote_view().unwrap().addr_failure,
        Some(render::AddrFailure {
            typed: "/remote/typo.md".into(),
            kind: render::AddrFailureKind::NotFound,
        })
    );
    assert!(!doc.apply_addr_outcome(2, "/remote/typo.md".into(), not_found.clone()));
    assert!(doc.apply_addr_outcome(2, "/remote/typo.md".into(), AddrOutcome::Succeeded));
    assert_eq!(doc.remote_view().unwrap().addr_failure, None);

    assert!(doc.apply_addr_outcome(2, "/remote/typo.md".into(), not_found.clone()));
    assert_eq!(
        nav_action(render::NavIntent::AddrDismiss, p.docs.get(&1)),
        NavAction::DismissAddr
    );
    // 로컬 문서에는 실패 상태가 없다.
    let mut local = MdDoc::new(None);
    assert!(!local.apply_addr_outcome(0, "/x.md".into(), not_found));
}

/// 결과를 기다리는 이동은 다시 그려도 입력값과 대기 상태를 잇는다. 결과가 오면 앞선 실패와 같아도 다시
/// 그려 페이지의 대기 행 타이머를 끝내고, 다음 입력·Esc(dismiss)는 대기 상태를 버린다.
#[test]
fn a_waiting_remote_entry_survives_a_redraw_until_its_result() {
    let mut p = MarkdownPlugin::new(Translator::default());
    mirror_create(&mut p, 1, "/remote/a.md");
    p.docs
        .get_mut(&1)
        .unwrap()
        .remote
        .as_mut()
        .unwrap()
        .addr_ticket = 4;
    p.begin_addr_waiting(1, 4, "/remote/slow.md");
    let view = p.docs[&1].remote_view().unwrap().addr_waiting.unwrap();
    assert_eq!(view.typed, "/remote/slow.md");
    assert!(view.after_ms > 0 && view.after_ms <= render::ADDR_WAITING_AFTER_MS);

    let doc = p.docs.get_mut(&1).unwrap();
    let lost = AddrOutcome::Failed(render::AddrFailureKind::ConnectionLost);
    // 옛 이동의 결과는 대기 상태를 건드리지 않는다.
    assert!(!doc.apply_addr_outcome(3, "/remote/old.md".into(), lost.clone()));
    assert!(doc.remote.as_ref().unwrap().addr_waiting.is_some());
    doc.remote.as_mut().unwrap().addr_failure = Some(render::AddrFailure {
        typed: "/remote/slow.md".into(),
        kind: render::AddrFailureKind::ConnectionLost,
    });
    assert!(doc.apply_addr_outcome(4, "/remote/slow.md".into(), lost));
    assert_eq!(doc.remote_view().unwrap().addr_waiting, None);

    p.begin_addr_waiting(1, 4, "/remote/slow.md");
    let intent = render::NavIntent::AddrDismiss;
    assert_eq!(nav_action(intent, p.docs.get(&1)), NavAction::DismissAddr);
    let remote = p.docs.get_mut(&1).unwrap().remote.as_mut().unwrap();
    remote.dismiss_addr();
    assert_eq!(remote.addr_waiting, None);
    assert_eq!(remote.addr_ticket, 4, "a late result still applies");
}

fn remote_of(p: &mut MarkdownPlugin, sid: u32) -> &mut RemoteDoc {
    p.docs.get_mut(&sid).unwrap().remote.as_mut().unwrap()
}

fn addr_result(ticket: u64, path: &str, outcome: &str) -> Value {
    json!({ "surface_id": 1, "ticket": ticket, "path": path, "outcome": outcome })
}

/// 다음 입력·Esc 로 지운 이동의 늦은 실패는 오류 행을 되살리거나 문서를 다시 그리지 않는다. 쓰던 입력과
/// IME 조합을 이전 경로로 덮기 때문이다. 같은 이동의 늦은 성공은 그대로 반영하고, 그 뒤의 새 이동은
/// 실패를 다시 보인다.
#[test]
fn a_dismissed_entry_does_not_bring_back_its_late_failure() {
    let mut p = MarkdownPlugin::new(Translator::default());
    mirror_create(&mut p, 1, "/remote/a.md");
    remote_of(&mut p, 1).addr_ticket = 5;
    p.begin_addr_waiting(1, 5, "/remote/typo.md");
    // 페이지의 input·Esc 는 모두 같은 addr-dismiss 신호를 보낸다.
    assert_eq!(
        nav_action(render::NavIntent::AddrDismiss, p.docs.get(&1)),
        NavAction::DismissAddr
    );
    remote_of(&mut p, 1).dismiss_addr();

    p.on_addr_result(&addr_result(5, "/remote/typo.md", "not_found"));
    let remote = remote_of(&mut p, 1);
    assert_eq!(remote.addr_failure, None, "지운 이동의 실패가 되살아났다");
    assert_eq!(remote.addr_waiting, None);
    let lost = AddrOutcome::Failed(render::AddrFailureKind::ConnectionLost);
    let typo = || "/remote/typo.md".to_string();
    assert_eq!(
        p.settle_addr_outcome(1, 5, typo(), lost.clone(), false),
        AddrEffect::Nothing,
        "지운 이동의 실패로 문서를 다시 그린다"
    );
    assert_eq!(
        p.settle_addr_outcome(1, 5, typo(), AddrOutcome::Succeeded, false),
        AddrEffect::Refetch,
        "지운 이동의 늦은 성공도 반영한다"
    );

    // 새 이동(새 순번)의 실패는 지운 표시와 상관없이 보인다.
    remote_of(&mut p, 1).addr_ticket = 6;
    assert_eq!(
        p.settle_addr_outcome(1, 6, "/remote/next.md".into(), lost, false),
        AddrEffect::Redraw
    );
    assert!(remote_of(&mut p, 1).addr_failure.is_some());
}

/// 폴더 버튼 확정이 결과를 기다리던 직접 이동을 대신하면 그 대기를 끝내야 한다고 알린다(다시 그려 페이지의
/// 30초 타이머와 대기 행을 지운다). 대신한 이동의 늦은 결과와 피커 경유 실패는 오류 행을 만들지 않는다.
/// 피커 취소는 직접 이동을 그대로 기다리게 둔다.
#[test]
fn a_picked_file_ends_the_direct_entry_it_replaces_and_a_cancel_keeps_it() {
    let mut p = MarkdownPlugin::new(Translator::default());
    mirror_create(&mut p, 1, "/remote/a.md");
    remote_of(&mut p, 1).addr_ticket = 2;
    p.begin_addr_waiting(1, 2, "/remote/slow.md");

    // 피커 취소: 직접 이동은 계속 기다리고, 그 실패는 원래대로 오류 행이 된다.
    p.track_surface_picker(1, 20);
    assert_eq!(p.take_picker_result(picker_reply(20, &[], true)), None);
    assert!(remote_of(&mut p, 1).addr_waiting.is_some());
    assert_eq!(remote_of(&mut p, 1).addr_ticket, 2);

    // 피커 확정: 기다리던 직접 이동을 대신한다.
    p.track_surface_picker(1, 21);
    assert!(
        p.take_picker_result(picker_reply(21, &["/remote/b.md"], false))
            .is_some()
    );
    assert_eq!(remote_of(&mut p, 1).replace_with_picked(), (3, true));
    assert_eq!(remote_of(&mut p, 1).addr_waiting, None);
    p.on_addr_result(&addr_result(2, "/remote/slow.md", "not_found"));
    let fail = AddrOutcome::Failed(render::AddrFailureKind::NotFound);
    assert_eq!(
        p.settle_addr_outcome(1, 3, "/remote/b.md".into(), fail, true),
        AddrEffect::Nothing
    );
    assert_eq!(
        remote_of(&mut p, 1).addr_failure,
        None,
        "피커 실패는 toast 만"
    );
    // 기다리던 이동이 없으면 다시 그리지 않는다.
    assert_eq!(remote_of(&mut p, 1).replace_with_picked(), (4, false));

    // 취소한 뒤 직접 이동의 실패가 오면 원래 계약대로 보인다.
    remote_of(&mut p, 1).addr_ticket = 7;
    p.begin_addr_waiting(1, 7, "/remote/slow.md");
    p.track_surface_picker(1, 22);
    assert_eq!(p.take_picker_result(picker_reply(22, &[], true)), None);
    p.on_addr_result(&addr_result(7, "/remote/slow.md", "not_found"));
    assert!(remote_of(&mut p, 1).addr_failure.is_some());
}

/// 결과 회신 자기 호출이 그 surface 의 마지막 이동을 실패로 표시한다.
#[test]
fn an_address_result_self_call_marks_the_latest_entry_failed() {
    let mut p = MarkdownPlugin::new(Translator::default());
    mirror_create(&mut p, 1, "/remote/a.md");
    p.docs
        .get_mut(&1)
        .unwrap()
        .remote
        .as_mut()
        .unwrap()
        .addr_ticket = 1;
    let params =
        json!({ "surface_id": 1, "ticket": 1, "path": "/remote/x.md", "outcome": "not_found" });
    assert!(
        p.docs
            .get(&1)
            .unwrap()
            .remote
            .as_ref()
            .unwrap()
            .addr_failure
            .is_none(),
        "precondition"
    );
    p.on_addr_result(&params);
    assert!(
        p.docs
            .get(&1)
            .unwrap()
            .remote
            .as_ref()
            .unwrap()
            .addr_failure
            .is_some()
    );
}

/// 링크 열기 요청에 호스트가 보낸 URL과 원래 surface를 전달한다.
/// 호스트가 사용자 입력을 확인하고 같은 Pane에 새 탭을 연다.
#[test]
fn a_file_link_echoes_the_navigation_it_came_from() {
    let url = "about:blank#tasty-nav:link:b.md";
    let params = file_link_params(7, url, std::path::Path::new("/work/b.md"));
    assert_eq!(
        params,
        json!({
            "path": "/work/b.md",
            "depth": "deep",
            "origin_surface_id": 7,
            "user_navigation_url": url,
        })
    );
}

/// 외부 링크는 host `webview.open_external` 로 간다 — host 가 읽는 두 키(`surface_id` · `url`)를
/// 싣는다. 이 plugin 은 OS 열기를 직접 하지 않는다(docs/surfaces/markdown/index.md#내부-동작).
#[test]
fn external_link_params_name_the_clicked_surface_and_the_url() {
    let params = external_link_params(7, "https://example.com/a?b=1");
    assert_eq!(params["surface_id"], json!(7));
    assert_eq!(params["url"], json!("https://example.com/a?b=1"));
}

/// 원격 원문 요청은 에이전트가 건 것에만 `agent_origin` 을 싣는다 — host 는 그 회신의 잘림
/// toast 를 사용자에게 띄우지 않는다(docs/design/systems/toast.md#origin이-적용되는-경로). plugin 이 건 요청은 종전 모양 그대로다.
#[test]
fn only_an_agent_content_request_carries_the_agent_origin() {
    assert_eq!(
        mirror_content_request_params(3, RemoteRequester::Agent),
        json!({ "surface_id": 3, "agent_origin": true })
    );
    assert_eq!(
        mirror_content_request_params(3, RemoteRequester::Plugin),
        json!({ "surface_id": 3 })
    );
    assert_eq!(
        mirror_content_request_params(3, RemoteRequester::User),
        json!({ "surface_id": 3, "user_initiated": true })
    );
}

#[test]
fn set_url_sends_the_document_path_as_the_chrome_label() {
    let params = set_url_params(
        7,
        "/docs/readme.md",
        "<html>body</html>".to_string(),
        SetUrlKind::Plain,
    );
    assert_eq!(params["surface_id"], json!(7));
    assert_eq!(params["url"], json!("<html>body</html>"));
    assert_eq!(params["label"], json!("/docs/readme.md"));
}

#[test]
fn set_url_without_a_path_omits_the_label() {
    let params = set_url_params(7, "", "<html>body</html>".to_string(), SetUrlKind::Plain);
    assert!(params.get("label").is_none());
}

/// 시험 전용 폴더 안에 `body`를 쓴 `.md` 파일. 폴더는 시험 끝에 `close`로 지운다.
fn temp_md(tag: &str, body: &[u8]) -> (tempfile::TempDir, std::path::PathBuf) {
    static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = md_scratch(tag);
    let path = dir
        .path()
        .join(format!("tasty-md-{tag}-{}-{seq}.md", std::process::id()));
    std::fs::write(&path, body).unwrap();
    (dir, path)
}

/// 읽은 원문은 앞 BOM까지 그대로 저장한다. BOM은 그릴 때만 하나 뗀다.
#[test]
fn reading_keeps_leading_boms_in_the_stored_source() {
    for body in ["\u{FEFF}\u{FEFF}# Title\n", "\u{FEFF}"] {
        let (dir, path) = temp_md("bom", body.as_bytes());
        let mut doc = MdDoc::new(Some(path.to_string_lossy().into_owned()));
        assert!(doc.load_error.is_none());
        assert!(!doc.content.is_empty());
        assert_eq!(doc.content, body);
        doc.content.clear();
        doc.force_reload();
        assert!(doc.load_error.is_none());
        assert_eq!(doc.content, body);
        dir.close().expect("시험 폴더 정리 실패");

        let mut remote = MdDoc::new_remote("/r/bom.md".into());
        remote.remote.as_mut().unwrap().pending = Some(1);
        assert!(remote.apply_remote_result(content_result(1, 1, true, body)));
        assert_eq!(remote.content, body);
    }
}

/// 확인을 기다리거나 취소한 문서는 파일이 바뀌어도 감시로 읽지 않는다.
#[test]
fn watch_does_not_read_a_document_waiting_for_the_large_file_answer() {
    let (dir, path) = temp_md("watch-pending", b"# changed while pending");
    let mut p = MarkdownPlugin::new(Translator::default());
    p.docs.insert(
        7,
        MdDoc::new_deferred(Some(path.to_string_lossy().into_owned())),
    );
    p.watch_reload(&json!({ "surface": 7 })).unwrap();
    assert!(p.docs[&7].pending_large);
    assert!(p.docs[&7].content.is_empty());
    dir.close().expect("시험 폴더 정리 실패");
}

/// 명시적 reload는 확인을 다시 거친다. 파일이 기준 아래로 줄었으면 바로 읽는다.
#[test]
fn explicit_reload_reads_a_pending_document_that_is_now_small() {
    let (dir, path) = temp_md("reload-pending", b"# now small");
    let mut p = MarkdownPlugin::new(Translator::default());
    p.docs.insert(
        8,
        MdDoc::new_deferred(Some(path.to_string_lossy().into_owned())),
    );
    // 확인을 취소해 팝업이 닫힌 상태.
    p.on_large_confirm_closed(8);
    let resp = p.markdown_reload(&json!({ "surface": 8 })).unwrap();
    assert_eq!(resp["deferred"], json!(false));
    assert!(!p.docs[&8].pending_large);
    assert!(p.docs[&8].content.contains("now small"));
    dir.close().expect("시험 폴더 정리 실패");
}

#[test]
fn reload_step_applies_the_large_file_gate() {
    use ReloadOrigin::{Explicit, Watch};
    let loaded = MdDoc::new(None);
    // 확인을 취소한 문서: 대기 상태이고 팝업은 닫혔다.
    let mut pending = MdDoc::new_deferred(None);
    pending.confirm_requested = false;
    // 확인을 요청했고 팝업이 아직 닫히지 않은 문서(팝업이 열리기 전 포함).
    let asking = MdDoc::new_deferred(None);
    let mut confirmed = MdDoc::new(None);
    confirmed.large_confirmed = true;
    let big = Some(LARGE_FILE_LIMIT_BYTES + 1);

    // 확인을 기다리거나 취소한 문서: 감시는 읽지 않고, 명시 reload는 다시 묻는다.
    assert_eq!(reload_step(&pending, Watch, big, true), ReloadStep::Skip);
    assert_eq!(reload_step(&pending, Watch, None, true), ReloadStep::Skip);
    assert_eq!(
        reload_step(&pending, Explicit, big, true),
        ReloadStep::Ask(LARGE_FILE_LIMIT_BYTES + 1)
    );
    // 이미 확인을 요청했으면 팝업이 열리기 전이라도 겹쳐 묻지 않는다.
    assert_eq!(reload_step(&asking, Explicit, big, true), ReloadStep::Skip);
    assert_eq!(
        reload_step(&pending, Explicit, None, true),
        ReloadStep::Read
    );

    // 읽어 둔 문서가 기준을 넘게 커지면 감시와 명시 reload 모두 묻는다.
    assert_eq!(
        reload_step(&loaded, Watch, big, true),
        ReloadStep::Ask(LARGE_FILE_LIMIT_BYTES + 1)
    );
    assert_eq!(
        reload_step(&loaded, Explicit, big, true),
        ReloadStep::Ask(LARGE_FILE_LIMIT_BYTES + 1)
    );
    assert_eq!(reload_step(&loaded, Watch, None, true), ReloadStep::Read);

    // [열기]를 고른 문서는 다시 묻지 않는다.
    assert_eq!(reload_step(&confirmed, Watch, big, true), ReloadStep::Read);

    // 확인을 띄울 수 없으면 생성 때처럼 읽는다.
    assert_eq!(reload_step(&loaded, Watch, big, false), ReloadStep::Read);
    assert_eq!(
        reload_step(&pending, Explicit, big, false),
        ReloadStep::Read
    );
}

/// [열기]를 고르면 이후 reload에서 다시 묻지 않도록 기록한다.
#[test]
fn resume_load_remembers_the_confirmation() {
    let (dir, path) = temp_md("confirm", b"# confirmed body");
    let mut doc = MdDoc::new_deferred(Some(path.to_string_lossy().into_owned()));
    assert!(!doc.large_confirmed);
    doc.resume_load();
    assert!(doc.large_confirmed);
    assert!(doc.content.contains("confirmed body"));
    dir.close().expect("시험 폴더 정리 실패");
}

/// 읽어 둔 문서가 커져 확인을 묻는 동안 이전 내용을 보이고, 취소하면 그때 비운다.
/// [열기]로 닫히면 새 내용이 남는다.
#[test]
fn a_grown_document_keeps_old_content_until_the_answer() {
    let (dir, path) = temp_md("grown", b"# old body");
    let file = path.to_string_lossy().into_owned();
    let mut p = MarkdownPlugin::new(Translator::default());
    p.docs.insert(9, MdDoc::new(Some(file.clone())));
    p.docs.get_mut(&9).unwrap().pending_large = true;
    std::fs::write(&path, b"# new body").unwrap();

    // 확인을 기다리는 동안 감시는 읽지 않고 이전 내용이 남는다.
    p.watch_reload(&json!({ "surface": 9 })).unwrap();
    assert!(p.docs[&9].content.contains("old body"));

    // 취소로 닫히면 비우고 대기 상태로 남는다.
    p.on_large_confirm_closed(9);
    assert!(p.docs[&9].pending_large);
    assert!(p.docs[&9].content.is_empty());

    // [열기]로 닫히면(읽기를 먼저 마친다) 새 내용이 남는다.
    p.docs.get_mut(&9).unwrap().resume_load();
    p.on_large_confirm_closed(9);
    assert!(p.docs[&9].content.contains("new body"));
    dir.close().expect("시험 폴더 정리 실패");
}

/// 확인 요청 표시는 팝업이 열리기 전부터 서고, 팝업이 닫히면([열기]·취소 모두) 내린다.
#[test]
fn the_confirm_request_mark_is_set_before_the_popup_and_cleared_on_close() {
    let (dir, path) = temp_md("asking", b"# body");
    let mut p = MarkdownPlugin::new(Translator::default());
    p.docs.insert(
        11,
        MdDoc::new_deferred(Some(path.to_string_lossy().into_owned())),
    );
    assert!(p.docs[&11].confirm_requested);
    assert!(p.confirm.is_empty(), "팝업은 아직 열리지 않았다");
    p.on_large_confirm_closed(11);
    assert!(!p.docs[&11].confirm_requested);
    dir.close().expect("시험 폴더 정리 실패");
}

/// 파일을 읽지 않고 사용자 확인을 기다리면 reload 응답이 그 사실을 알린다.
#[test]
fn reload_reports_whether_the_read_was_deferred() {
    let (dir, path) = temp_md("deferred-resp", b"# small");
    let file = path.to_string_lossy().into_owned();
    let mut p = MarkdownPlugin::new(Translator::default());
    // 확인 팝업이 아직 닫히지 않은 대기 문서는 읽지 않는다.
    p.docs.insert(12, MdDoc::new_deferred(Some(file.clone())));
    let resp = p.markdown_reload(&json!({ "surface": 12 })).unwrap();
    assert_eq!(resp["deferred"], json!(true));
    assert!(p.docs[&12].content.is_empty());
    // 읽은 문서는 false.
    p.docs.insert(13, MdDoc::new(Some(file)));
    let resp = p.markdown_reload(&json!({ "surface": 13 })).unwrap();
    assert_eq!(resp["deferred"], json!(false));
    dir.close().expect("시험 폴더 정리 실패");
}

fn deferred_state_document(source: &str, load_error: Option<&str>, large_deferred: bool) -> String {
    let theme = Theme::with_colors_and_zoom(tasty_themes::mocha_fallback_colors(), false, 1.0);
    let tr = Translator::default();
    render::render_document(render::DocumentInput {
        find_bindings: &[],
        address_bindings: &[],
        theme: &theme,
        tr: &tr,
        file_path: "/a/big.md",
        source,
        load_error,
        base_dir: None,
        recent: &[],
        remote: None,
        large_deferred,
    })
}

/// 대용량 확인을 기다리거나 취소한 문서는 빈 파일로 보이지 않는다.
#[test]
fn a_deferred_large_document_is_not_shown_as_empty() {
    let tr = Translator::default();
    let deferred = tr.t("markdown.state.large_deferred");
    let empty = tr.t("markdown.state.empty");

    let html = deferred_state_document("", None, true);
    assert!(html.contains(deferred));
    assert!(!html.contains(empty));

    // 같은 빈 원문이라도 읽은 문서는 빈 파일 상태다.
    let html = deferred_state_document("", None, false);
    assert!(html.contains(empty));
    assert!(!html.contains(deferred));

    // 읽기 실패는 대기 상태보다 앞선다.
    let html = deferred_state_document("", Some("boom"), true);
    assert!(html.contains(tr.t("markdown.state.failed")));
    assert!(!html.contains(deferred));
}

/// 대기 상태 블록은 "Open file…" 버튼을 싣고, 그 버튼은 새로고침 nav 를 보낸다.
#[test]
fn the_deferred_state_carries_an_open_file_button() {
    let tr = Translator::default();
    let html = deferred_state_document("", None, true);
    assert!(html.contains(r#"<button class="tasty-state-action" type="button">"#));
    assert!(html.contains(tr.t("markdown.state.large_deferred_open")));
    assert!(html.contains(".tasty-state-action{"));
    assert!(
        html.contains("querySelector('.tasty-state-action')"),
        "버튼이 nav 요청을 보내야 한다"
    );
    let html = deferred_state_document("", None, false);
    assert!(!html.contains(r#"class="tasty-state-action""#));
}

/// 버튼은 취소한 대기 문서를 명시적 reload 경로로 보낸다. 대기 상태가 아닌 문서는 다시 읽지 않는다.
#[test]
fn the_open_file_button_reloads_only_a_deferred_document() {
    let (dir, path) = temp_md("open-deferred", b"# small now");
    let file = path.to_string_lossy().into_owned();
    let mut p = MarkdownPlugin::new(Translator::default());
    p.docs.insert(14, MdDoc::new_deferred(Some(file.clone())));
    // 확인 팝업이 열려 있는 동안에는 겹쳐 묻지 않는다.
    p.open_deferred_local(14);
    assert!(p.docs[&14].content.is_empty());
    p.on_large_confirm_closed(14);
    p.open_deferred_local(14);
    assert!(!p.docs[&14].pending_large);
    assert!(p.docs[&14].content.contains("small now"));

    p.docs.insert(15, MdDoc::new(Some(file)));
    std::fs::write(&path, b"# changed").unwrap();
    p.open_deferred_local(15);
    assert!(p.docs[&15].content.contains("small now"));
    dir.close().expect("시험 폴더 정리 실패");
}

/// 처음 열 때와 취소한 뒤에는 대기 상태를, 커진 파일을 묻는 동안에는 이전 내용을 보인다.
#[test]
fn the_deferred_state_is_shown_only_without_previous_content() {
    let mut doc = MdDoc::new_deferred(None);
    assert!(doc.shows_large_deferred());
    doc.content = "# previous".into();
    assert!(!doc.shows_large_deferred());
    doc.decline_large();
    assert!(doc.shows_large_deferred());
    doc.pending_large = false;
    assert!(!doc.shows_large_deferred());
}

/// 주소창 폴더 버튼은 문서 폴더에서 팝업 없이 피커를 연다. 끊긴 mirror 문서는 열지 않는다.
#[test]
fn the_folder_button_opens_the_picker_in_the_document_folder() {
    let mut p = MarkdownPlugin::new(Translator::default());
    p.docs.insert(1, MdDoc::new(Some("/tmp/md/a.md".into())));
    assert_eq!(
        nav_action(render::NavIntent::Browse, p.docs.get(&1)),
        NavAction::Browse(Some("/tmp/md".into()))
    );
    assert_eq!(
        browse::trigger_params(1, Some("/tmp/md".into()), "about:blank#tasty-nav:browse:7"),
        json!({
            "filters": ["md", "markdown"],
            "start_dir": "/tmp/md",
            "origin_surface_id": 1,
            "user_navigation_url": "about:blank#tasty-nav:browse:7",
        })
    );

    mirror_create(&mut p, 2, "/srv/docs/a.md");
    assert_eq!(
        nav_action(render::NavIntent::Browse, p.docs.get(&2)),
        NavAction::Browse(Some("/srv/docs".into()))
    );
    p.docs
        .get_mut(&2)
        .unwrap()
        .remote
        .as_mut()
        .unwrap()
        .disconnected = true;
    assert_eq!(
        nav_action(render::NavIntent::Browse, p.docs.get(&2)),
        NavAction::Ignore
    );
    assert_eq!(
        nav_action(render::NavIntent::Browse, None),
        NavAction::Ignore
    );
}

/// 원격 경로의 부모는 원격 OS 의 구분자로 나눈다.
#[test]
fn remote_document_folders_follow_the_remote_path_shape() {
    assert_eq!(
        browse::remote_parent("/srv/docs/a.md").as_deref(),
        Some("/srv/docs")
    );
    assert_eq!(browse::remote_parent("/a.md").as_deref(), Some("/"));
    assert_eq!(
        browse::remote_parent("C:\\docs\\a.md").as_deref(),
        Some("C:\\docs")
    );
    assert_eq!(browse::remote_parent("C:\\a.md").as_deref(), Some("C:\\"));
    assert_eq!(
        browse::remote_parent("\\\\srv\\share\\a.md").as_deref(),
        Some("\\\\srv\\share")
    );
    assert_eq!(browse::remote_parent("a.md"), None);
    assert_eq!(browse::remote_parent("C:notes.md").as_deref(), Some("C:"));
    assert_eq!(
        browse::remote_parent("/srv/a\\b.md").as_deref(),
        Some("/srv")
    );
    assert_eq!(
        popup::resolve_confirmed_path("file.md", &start(Some("C:"), true)),
        "C:file.md"
    );
}

/// 피커가 이미 열려 있으면(-32000) 두 번째 피커를 열지 않고 요청도 기록하지 않는다.
#[test]
fn a_busy_picker_is_left_alone() {
    let busy = tasty_plugin_sdk::PluginError::HostCall {
        method: "file_picker.trigger".into(),
        message: "file_picker popup is already open".into(),
        code: Some(-32000),
    };
    assert_eq!(browse::request_id_of(1, Err(busy)), None);
    assert_eq!(
        browse::request_id_of(1, Ok(json!({ "request_id": 7 }))),
        Some(7)
    );
}

fn picker_reply(request_id: u64, paths: &[&str], cancelled: bool) -> FilePickerResultWire {
    FilePickerResultWire {
        request_id,
        paths: paths.iter().map(|p| p.to_string()).collect(),
        cancelled,
    }
}

/// 폴더 버튼의 결과는 같은 surface 의 마지막 요청일 때만 이동으로 이어진다. 취소·늦은 결과·닫힌
/// surface 는 아무것도 하지 않는다. 이동 요청은 피커 요청 번호를 싣고 경로를 바꾸지 않는다.
#[test]
fn folder_button_results_navigate_only_the_latest_request_of_a_live_surface() {
    let mut p = MarkdownPlugin::new(Translator::default());
    p.docs.insert(1, MdDoc::new(Some("/tmp/md/a.md".into())));

    p.track_surface_picker(1, 10);
    assert_eq!(p.take_picker_result(picker_reply(10, &[], true)), None);
    assert!(p.pending_file_picker.is_empty(), "취소한 요청이 남았다");

    p.track_surface_picker(1, 11);
    p.track_surface_picker(1, 12);
    assert_eq!(
        p.take_picker_result(picker_reply(11, &["/tmp/md/old.md"], false)),
        None,
        "새 요청이 대체한 결과"
    );
    assert_eq!(
        p.take_picker_result(picker_reply(12, &["/tmp/md/b.md "], false)),
        Some((1, "/tmp/md/b.md ".to_string(), 12))
    );
    assert_eq!(
        browse::navigate_params(1, "/tmp/md/b.md ", 12),
        json!({ "surface_id": 1, "path": "/tmp/md/b.md ", "picker_request_id": 12 })
    );
    assert_eq!(
        p.take_picker_result(picker_reply(12, &["/tmp/md/b.md"], false)),
        None,
        "같은 결과를 두 번 쓰지 않는다"
    );

    p.track_surface_picker(1, 13);
    p.destroy_surface(1);
    assert!(
        p.pending_file_picker.is_empty(),
        "닫힌 surface 의 요청이 남았다"
    );
    assert_eq!(
        p.take_picker_result(picker_reply(13, &["/tmp/md/c.md"], false)),
        None
    );
}

/// 파일 열기 팝업의 찾아보기 결과는 입력칸만 채우고 이동하지 않는다.
#[test]
fn a_popup_picker_result_never_navigates() {
    let mut p = MarkdownPlugin::new(Translator::default());
    p.docs.insert(1, MdDoc::new(Some("/tmp/md/a.md".into())));
    p.pending_file_picker.insert(20, PickerOwner::Popup(5));
    assert_eq!(
        p.take_picker_result(picker_reply(20, &["/tmp/md/b.md"], false)),
        None
    );
}

/// 원격이 같은 surface 를 다른 파일로 바꾸면 원문 회신의 `file` 로 주소창 경로도 바뀐다.
#[test]
fn a_remote_content_result_carries_the_file_the_remote_now_shows() {
    let mut p = MarkdownPlugin::new(Translator::default());
    mirror_create(&mut p, 1, "/srv/docs/a.md");
    let doc = p.docs.get_mut(&1).unwrap();
    doc.remote.as_mut().unwrap().pending = Some(5);
    let mut reply = content_result(1, 5, true, "# Bravo");
    reply.file = Some("/srv/docs/b.md".into());
    assert!(doc.apply_remote_result(reply));
    assert_eq!(doc.file_path.as_deref(), Some("/srv/docs/b.md"));

    // 파일을 싣지 않은 회신은 경로를 지우지 않는다.
    doc.remote.as_mut().unwrap().pending = Some(6);
    assert!(doc.apply_remote_result(content_result(1, 6, true, "# Bravo")));
    assert_eq!(doc.file_path.as_deref(), Some("/srv/docs/b.md"));
}

/// 폴더 버튼으로 시작한 원격 이동의 실패는 주소창 오류가 아니라 host toast 다.
#[test]
fn a_failed_folder_button_navigate_leaves_the_address_bar_alone() {
    let mut p = MarkdownPlugin::new(Translator::default());
    mirror_create(&mut p, 1, "/srv/docs/a.md");
    p.docs
        .get_mut(&1)
        .unwrap()
        .remote
        .as_mut()
        .unwrap()
        .addr_ticket = 3;
    p.on_addr_result(&json!({
        "surface_id": 1, "ticket": 3, "path": "/srv/docs/gone.md",
        "outcome": "not_found", "browse": true,
    }));
    assert_eq!(p.docs[&1].remote.as_ref().unwrap().addr_failure, None);
    p.on_addr_result(&json!({
        "surface_id": 1, "ticket": 3, "path": "/srv/docs/gone.md", "outcome": "not_found",
    }));
    assert!(p.docs[&1].remote.as_ref().unwrap().addr_failure.is_some());
}

/// 원격 이동 결과를 기다리는 동안 어느 5분 구간에서도 같은 run 을 host slow_loop 경고 수(20번)만큼
/// 묻지 않는다. 대기 행 시점(30초)까지는 짧게 묻고, 그 뒤에도 늦은 결과를 받으려고 시간 상한 없이 묻는다.
#[test]
fn waiting_for_a_remote_navigate_stays_under_the_slow_loop_warning() {
    use std::time::Duration;
    let hour = Duration::from_secs(3600);
    // 첫 조회는 0초, 그 뒤 간격마다 1번. 한 시간 동안을 본다.
    let mut at = vec![Duration::ZERO];
    for d in addr_nav::poll_delays() {
        let next = *at.last().unwrap() + d;
        if next > hour {
            break;
        }
        at.push(next);
    }
    let window = Duration::from_secs(300);
    let busiest = at
        .iter()
        .map(|start| {
            at.iter()
                .filter(|t| **t >= *start && **t < *start + window)
                .count()
        })
        .max()
        .unwrap();
    assert!(busiest < 20, "{busiest} queries in one 5 minute window");
    assert_eq!(at[1], Duration::from_millis(200));
    let waiting = Duration::from_millis(render::ADDR_WAITING_AFTER_MS);
    for pair in at.windows(2) {
        let limit = if pair[0] < waiting { 3 } else { 60 };
        assert!(pair[1] - pair[0] <= Duration::from_secs(limit), "{pair:?}");
    }
    // 대기 행을 보인 뒤에도 끝까지 묻는다(늦은 결과 반영).
    assert!(
        *at.last().unwrap() + Duration::from_secs(60) > hour,
        "{:?}",
        at.last()
    );
}

/// 공통 새로고침 신호는 대상 문서 하나만 다시 읽는다. 다른 문서·다른 kind·모르는 surface 는 그대로다.
#[test]
fn a_refresh_signal_rereads_only_its_own_local_document() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.md");
    let b = dir.path().join("b.md");
    std::fs::write(&a, "before-a").unwrap();
    std::fs::write(&b, "before-b").unwrap();
    let mut p = MarkdownPlugin::new(Translator::default());
    p.docs
        .insert(1, MdDoc::new(Some(a.to_string_lossy().into_owned())));
    p.docs
        .insert(2, MdDoc::new(Some(b.to_string_lossy().into_owned())));
    std::fs::write(&a, "after-a").unwrap();
    std::fs::write(&b, "after-b").unwrap();

    // kind 가 다르거나 이 plugin 이 모르는 surface 면 아무것도 읽지 않는다.
    p.on_refresh_requested(&json!({ "surface_id": 1, "kind": "html", "trigger": "shortcut" }));
    p.on_refresh_requested(&json!({ "surface_id": 9, "kind": "markdown", "trigger": "shortcut" }));
    p.on_refresh_requested(&json!({ "kind": "markdown" }));
    assert_eq!(p.docs[&1].content, "before-a");

    p.on_refresh_requested(&json!({ "surface_id": 1, "kind": "markdown", "trigger": "shortcut" }));
    assert_eq!(p.docs[&1].content, "after-a");
    assert_eq!(
        p.docs[&2].content, "before-b",
        "다른 문서는 갱신하지 않는다"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

/// 원격 문서는 서버 원문을 사용자 출처로 다시 요청하고, 로컬 파일을 읽지 않는다.
#[test]
fn a_refresh_signal_on_a_mirror_document_asks_the_server_as_the_user() {
    let remote = MdDoc::new_remote("/r/notes.md".into());
    let target = SurfaceTarget {
        surface_id: 3,
        kind: "markdown",
    };
    assert_eq!(refresh_action(target, Some(&remote)), RefreshAction::Remote);
    assert_eq!(
        refresh_action(target, Some(&MdDoc::new(None))),
        RefreshAction::Local
    );
    assert_eq!(refresh_action(target, None), RefreshAction::Ignore);
    assert_eq!(
        mirror_content_request_params(3, RemoteRequester::User),
        json!({ "surface_id": 3, "user_initiated": true })
    );
}

/// 대용량 파일은 공통 새로고침에서도 문서 안 새로고침과 같은 확인을 거치며 확인 대기 중에는 겹쳐 묻지 않는다.
#[test]
fn a_refresh_signal_on_a_large_local_file_waits_for_the_same_confirm() {
    let doc = MdDoc::new(None);
    assert_eq!(
        reload_step(
            &doc,
            ReloadOrigin::Explicit,
            Some(LARGE_FILE_LIMIT_BYTES + 1),
            true
        ),
        ReloadStep::Ask(LARGE_FILE_LIMIT_BYTES + 1)
    );
    let mut waiting = MdDoc::new(None);
    waiting.pending_large = true;
    waiting.confirm_requested = true;
    assert_eq!(
        reload_step(
            &waiting,
            ReloadOrigin::Explicit,
            Some(LARGE_FILE_LIMIT_BYTES + 1),
            true
        ),
        ReloadStep::Skip
    );
}

/// 매니페스트 선언에서 옮긴 값이 그대로다: surface 범위, 바깥 클릭으로 닫힘, 크기.
#[test]
fn the_popups_keep_their_manifest_behavior() {
    use tasty_plugin_sdk::{
        LogicalPx, PopupInstances, PopupKeyboard, PopupOutsideClick, PopupScopeKind,
    };
    let decls = popup_decls();
    let sizes: Vec<_> = decls
        .iter()
        .map(|(id, d)| (*id, d.size.width, d.size.height))
        .collect();
    assert_eq!(
        sizes,
        [
            ("large-file-confirm", LogicalPx(360.0), LogicalPx(150.0)),
            ("file-open", LogicalPx(420.0), LogicalPx(170.0)),
            ("file-convert", LogicalPx(420.0), LogicalPx(170.0)),
        ]
    );
    for (id, d) in decls {
        assert_eq!(d.scope_kind, PopupScopeKind::Surface, "{id}");
        assert_eq!(d.outside_click, Some(PopupOutsideClick::Close), "{id}");
        assert_eq!(d.keyboard, Some(PopupKeyboard::Text), "{id}");
        assert_eq!(d.instances, Some(PopupInstances::Single), "{id}");
        assert_eq!(d.anchor, None, "{id}");
    }
}

fn refused(code: i32) -> tasty_plugin_sdk::PluginError {
    tasty_plugin_sdk::PluginError::HostCall {
        method: "popup.show".into(),
        message: "refused".into(),
        code: Some(code),
    }
}

/// host가 확인 팝업을 열지 않으면 요청 표시를 내려 페이지 [열기] 버튼이 다시 묻게 한다.
#[test]
fn a_refused_confirm_lets_the_page_button_ask_again() {
    let mut doc = MdDoc::new_deferred(Some("/big.md".into()));
    // 열리지 않은 채 두면 명시 reload(버튼)도 건너뛴다.
    assert_eq!(
        reload_step(
            &doc,
            ReloadOrigin::Explicit,
            Some(LARGE_FILE_LIMIT_BYTES + 1),
            true
        ),
        ReloadStep::Skip
    );
    doc.confirm_refused();
    assert!(!doc.confirm_requested);
    assert!(doc.shows_large_deferred(), "대기 페이지와 버튼은 남는다");
    assert_eq!(
        reload_step(
            &doc,
            ReloadOrigin::Explicit,
            Some(LARGE_FILE_LIMIT_BYTES + 1),
            true
        ),
        ReloadStep::Ask(LARGE_FILE_LIMIT_BYTES + 1)
    );
}

/// `show_popup` 거절(-32004, -32602)은 열리지 않은 것으로 보고 아무 인스턴스도 기록하지 않는다.
#[test]
fn a_refused_show_records_no_confirm() {
    let mut p = MarkdownPlugin::new(Translator::default());
    assert!(!p.record_confirm(3, "/a/big.md", 2 << 20, Err(refused(-32004))));
    assert!(!p.record_confirm(3, "/a/big.md", 2 << 20, Err(refused(-32602))));
    assert!(p.confirm.is_empty());
}

/// 열린 확인은 열기 콜백 전에 그 surface의 인스턴스로 기록한다.
#[test]
fn a_shown_confirm_is_recorded_before_the_open_callback() {
    let mut p = MarkdownPlugin::new(Translator::default());
    assert!(p.record_confirm(3, "/a/big.md", 2 << 20, Ok(41)));
    let c = &p.confirm[&41];
    assert_eq!(c.surface_id, 3);
    assert_eq!(c.file_name, "big.md");
}

/// 큰 파일 둘을 연달아 열면 host가 두 번째 요청을 첫 인스턴스로 합친다. 두 번째 문서에는
/// 팝업이 없으므로 열리지 않은 것으로 보고, 첫 문서의 확인은 그대로 둔다.
#[test]
fn a_confirm_merged_into_another_surface_counts_as_not_shown() {
    let mut p = MarkdownPlugin::new(Translator::default());
    assert!(p.record_confirm(3, "/a/first.md", 2 << 20, Ok(41)));
    assert!(!p.record_confirm(4, "/a/second.md", 3 << 20, Ok(41)));
    assert_eq!(p.confirm.len(), 1);
    assert_eq!(p.confirm[&41].surface_id, 3);
    assert_eq!(p.confirm[&41].file_name, "first.md");
    // 같은 surface에 같은 인스턴스가 돌아오면 그 surface의 팝업이 떠 있는 것이다.
    assert!(p.record_confirm(3, "/a/first.md", 2 << 20, Ok(41)));
}

const BIG: u64 = LARGE_FILE_LIMIT_BYTES + 1;

/// 페이지 [열기] 버튼(명시 reload)이 다시 확인을 묻는가.
fn button_asks_again(doc: &MdDoc) -> bool {
    reload_step(doc, ReloadOrigin::Explicit, Some(BIG), true) == ReloadStep::Ask(BIG)
}

/// 생성·복원에서 확인이 거절되면 돌려받은 대기 문서는 `docs`에 들어가기 전에 이미 요청 표시가
/// 내려가 있고, 버튼이 다시 묻는다.
#[test]
fn a_refused_confirm_on_creation_returns_a_doc_that_asks_again() {
    for code in [-32004, -32602] {
        let mut p = MarkdownPlugin::new(Translator::default());
        let doc = p.deferred_doc_after_show(7, "/a/big.md".into(), BIG, Err(refused(code)));
        assert!(!p.docs.contains_key(&7), "{code}");
        assert!(doc.pending_large, "{code}");
        assert!(!doc.confirm_requested, "{code}");
        assert!(button_asks_again(&doc), "{code}");
        assert!(p.confirm.is_empty(), "{code}");
    }
}

/// 생성·복원에서 다른 surface의 열린 확인으로 합쳐지면 이 문서에는 팝업이 없으므로 다시 묻는다.
/// 첫 문서의 확인은 그대로다.
#[test]
fn a_confirm_merged_on_creation_returns_a_doc_that_asks_again() {
    let mut p = MarkdownPlugin::new(Translator::default());
    let first = p.deferred_doc_after_show(3, "/a/first.md".into(), BIG, Ok(41));
    p.docs.insert(3, first);
    let second = p.deferred_doc_after_show(4, "/a/second.md".into(), BIG, Ok(41));
    assert!(!second.confirm_requested);
    assert!(button_asks_again(&second));
    assert!(p.docs[&3].confirm_requested);
    assert!(
        !button_asks_again(&p.docs[&3]),
        "열린 확인을 겹쳐 묻지 않는다"
    );
    assert_eq!(p.confirm[&41].surface_id, 3);
}

/// 생성·복원에서 이 surface에 확인이 열리면 요청 표시가 유지되고 버튼은 겹쳐 묻지 않는다.
#[test]
fn a_confirm_shown_on_creation_keeps_the_request_mark() {
    let mut p = MarkdownPlugin::new(Translator::default());
    let doc = p.deferred_doc_after_show(3, "/a/big.md".into(), BIG, Ok(41));
    assert!(doc.confirm_requested);
    assert!(!button_asks_again(&doc));
    assert_eq!(p.confirm[&41].surface_id, 3);
}

/// reload가 연 확인이 거절되면 `docs`의 문서 요청 표시를 내려 버튼이 다시 묻는다.
#[test]
fn a_refused_confirm_on_reload_lets_the_button_ask_again() {
    for code in [-32004, -32602] {
        let mut p = MarkdownPlugin::new(Translator::default());
        // reload_local은 열기 전에 대기·요청 표시를 세운다.
        p.docs
            .insert(7, MdDoc::new_deferred(Some("/a/big.md".into())));
        p.apply_reload_confirm(7, "/a/big.md", BIG, Err(refused(code)));
        assert!(!p.docs[&7].confirm_requested, "{code}");
        assert!(button_asks_again(&p.docs[&7]), "{code}");
        assert!(p.confirm.is_empty(), "{code}");
    }
}

/// reload가 연 확인이 다른 surface의 열린 확인으로 합쳐지면 다시 묻고, 같은 surface면 표시를 유지한다.
#[test]
fn a_confirm_merged_on_reload_asks_again_and_a_shown_one_keeps_the_mark() {
    let mut p = MarkdownPlugin::new(Translator::default());
    p.docs
        .insert(3, MdDoc::new_deferred(Some("/a/first.md".into())));
    p.docs
        .insert(4, MdDoc::new_deferred(Some("/a/second.md".into())));
    p.apply_reload_confirm(3, "/a/first.md", BIG, Ok(41));
    p.apply_reload_confirm(4, "/a/second.md", BIG, Ok(41));
    assert!(p.docs[&3].confirm_requested);
    assert!(!button_asks_again(&p.docs[&3]));
    assert!(!p.docs[&4].confirm_requested);
    assert!(button_asks_again(&p.docs[&4]));
    assert_eq!(p.confirm[&41].surface_id, 3);
}

/// `reload_webview` 에 넘어간 종류를 꺼내고 기록을 비운다.
fn take_pushed(p: &MarkdownPlugin) -> Vec<(u32, SetUrlKind)> {
    std::mem::take(&mut *p.pushed.borrow_mut())
}

/// 명시적 새로고침만 `explicit_reload: true` 를 싣고, 일반 다시 그리기는 그 키를 넣지 않는다.
#[test]
fn set_url_params_adds_explicit_reload_only_for_an_explicit_reload() {
    for path in ["/docs/readme.md", ""] {
        let plain = set_url_params(7, path, "<p>a</p>".to_string(), SetUrlKind::Plain);
        assert!(plain.get("explicit_reload").is_none(), "{plain}");
        let explicit = set_url_params(7, path, "<p>a</p>".to_string(), SetUrlKind::ExplicitReload);
        assert_eq!(explicit["explicit_reload"], json!(true), "{explicit}");
        assert_eq!(explicit["url"], json!("<p>a</p>"));
        assert_eq!(explicit.get("label").is_some(), !path.is_empty());
    }
}

/// 호스트(tasty ee9343ae17 `tasty_ipc::webview_reload::PARAM_EXPLICIT_RELOAD`)가 읽는 이름과 같다.
#[test]
fn explicit_reload_param_name_matches_the_host_contract() {
    assert_eq!(PARAM_EXPLICIT_RELOAD, "explicit_reload");
}

#[test]
fn reload_origin_maps_explicit_to_an_explicit_reload() {
    assert_eq!(
        SetUrlKind::from(ReloadOrigin::Explicit),
        SetUrlKind::ExplicitReload
    );
    assert_eq!(SetUrlKind::from(ReloadOrigin::Watch), SetUrlKind::Plain);
}

/// 공통 새로고침, `markdown.reload`, 대기 문서의 열기 버튼은 로컬 문서를 명시적 새로고침으로 다시 싣는다.
#[test]
fn explicit_local_reloads_push_an_explicit_reload() {
    let (dir, path) = temp_md("explicit-kind", b"# body");
    let file = path.to_string_lossy().into_owned();
    let mut p = MarkdownPlugin::new(Translator::default());

    p.docs.insert(1, MdDoc::new(Some(file.clone())));
    p.on_refresh_requested(&json!({ "surface_id": 1, "kind": "markdown", "trigger": "shortcut" }));
    assert_eq!(
        take_pushed(&p),
        [(1, SetUrlKind::ExplicitReload)],
        "refresh"
    );

    p.docs.insert(2, MdDoc::new(Some(file.clone())));
    p.markdown_reload(&json!({ "surface": 2 })).unwrap();
    assert_eq!(
        take_pushed(&p),
        [(2, SetUrlKind::ExplicitReload)],
        "markdown.reload"
    );

    let mut deferred = MdDoc::new_deferred(Some(file));
    deferred.confirm_requested = false;
    p.docs.insert(3, deferred);
    p.open_deferred_local(3);
    assert_eq!(
        take_pushed(&p),
        [(3, SetUrlKind::ExplicitReload)],
        "open button"
    );
    dir.close().expect("시험 폴더 정리 실패");
}

/// 감시·테마·생성·대용량 취소·mirror 변경 통지·주소칸 결과의 다시 그리기는 일반 요청이다.
#[test]
fn non_explicit_redraws_push_plain() {
    use SetUrlKind::Plain;
    let (dir, path) = temp_md("plain-kind", b"# body");
    let file = path.to_string_lossy().into_owned();
    let mut p = MarkdownPlugin::new(Translator::default());

    p.docs.insert(1, MdDoc::new(Some(file.clone())));
    p.watch_reload(&json!({ "surface": 1 })).unwrap();
    assert_eq!(take_pushed(&p), [(1, Plain)], "watch");

    p.style_changed();
    assert_eq!(take_pushed(&p), [(1, Plain)], "theme");

    p.open_file_surface(2, Some(file));
    assert_eq!(take_pushed(&p), [(2, Plain)], "create");

    let mut declined = MdDoc::new_deferred(None);
    declined.content = "# kept".into();
    p.docs.insert(3, declined);
    p.on_large_confirm_closed(3);
    assert_eq!(take_pushed(&p), [(3, Plain)], "large-file cancel");

    let mut loaded = MdDoc::new_remote("/remote/a.md".into());
    loaded.remote.as_mut().unwrap().loaded = true;
    p.docs.insert(4, loaded);
    p.on_mirror_changed(&json!({ "surface_id": 4 }));
    assert_eq!(take_pushed(&p), [(4, Plain)], "mirror change");

    let mut addr = MdDoc::new_remote("/remote/b.md".into());
    addr.remote.as_mut().unwrap().addr_ticket = 1;
    p.docs.insert(5, addr);
    p.apply_addr_outcome(
        5,
        1,
        "/remote/typo.md".into(),
        AddrOutcome::Failed(render::AddrFailureKind::NotFound),
        false,
    );
    assert_eq!(take_pushed(&p), [(5, Plain)], "address entry");
    dir.close().expect("시험 폴더 정리 실패");
}

fn reply(surface_id: u32, request_id: u64, ok: bool) -> Value {
    json!({
        "surface_id": surface_id,
        "request_id": request_id,
        "ok": ok,
        "source": "# remote",
        "reason": "denied",
    })
}

/// mirror 문서는 명시적 요청이 받은 id 의 회신을 그릴 때만 표지를 싣는다.
#[test]
fn mirror_reply_is_explicit_only_for_the_explicit_request() {
    use SetUrlKind::{ExplicitReload, Plain};
    let mut p = MarkdownPlugin::new(Translator::default());
    p.docs.insert(1, MdDoc::new_remote("/remote/a.md".into()));
    let record = |p: &mut MarkdownPlugin, kind, outcome| {
        let doc = p.docs.get_mut(&1).unwrap();
        assert!(doc.record_remote_request(1, RemoteRequester::User, kind, outcome));
    };

    record(&mut p, ExplicitReload, Ok(5));
    p.on_mirror_content_result(reply(1, 5, true));
    assert_eq!(take_pushed(&p), [(1, ExplicitReload)], "explicit reply");

    // 실패 회신은 명시적 요청의 회신이어도 싣지 않는다. 그 요청의 회신이라 표지는 지운다.
    record(&mut p, ExplicitReload, Ok(6));
    p.on_mirror_content_result(reply(1, 6, false));
    assert_eq!(take_pushed(&p), [(1, Plain)], "explicit failure reply");
    assert_eq!(p.docs[&1].remote.as_ref().unwrap().explicit_request, None);

    // 반영한 회신은 표지를 지운다. 같은 id 가 다시 와도 그리지 않는다.
    p.on_mirror_content_result(reply(1, 6, true));
    assert!(take_pushed(&p).is_empty());
    assert_eq!(p.docs[&1].reply_kind(6, true), Plain);

    record(&mut p, Plain, Ok(7));
    p.on_mirror_content_result(reply(1, 7, true));
    assert_eq!(take_pushed(&p), [(1, Plain)], "plain reply");

    // 뒤의 일반 요청이 명시적 요청을 대신한다. 옛 회신은 버리고 새 회신은 일반이다.
    record(&mut p, ExplicitReload, Ok(8));
    record(&mut p, Plain, Ok(9));
    p.on_mirror_content_result(reply(1, 8, true));
    assert!(take_pushed(&p).is_empty(), "superseded reply");
    p.on_mirror_content_result(reply(1, 9, true));
    assert_eq!(take_pushed(&p), [(1, Plain)], "superseding reply");

    // 요청이 실패하면 앞 요청의 표지도 남기지 않는다.
    record(&mut p, ExplicitReload, Ok(11));
    record(&mut p, ExplicitReload, Err("refused".into()));
    assert_eq!(p.docs[&1].remote.as_ref().unwrap().explicit_request, None);

    // abandon 통지는 명시적 요청을 끝내고 일반으로 그린다.
    record(&mut p, ExplicitReload, Ok(10));
    p.on_mirror_content_result(reply(1, MIRROR_ABANDON_REQUEST_ID, false));
    assert_eq!(take_pushed(&p), [(1, Plain)], "abandon");
    assert_eq!(p.docs[&1].remote.as_ref().unwrap().explicit_request, None);
    p.on_mirror_content_result(reply(1, 10, true));
    assert!(take_pushed(&p).is_empty(), "reply after abandon");
}

/// mirror 원문 요청은 공통 새로고침과 `markdown.reload` 에서만 명시적이다.
#[test]
fn mirror_requests_carry_the_origin_kind() {
    use SetUrlKind::{ExplicitReload, Plain};
    let mut p = MarkdownPlugin::new(Translator::default());
    p.docs.insert(1, MdDoc::new_remote("/remote/a.md".into()));

    p.on_refresh_requested(&json!({ "surface_id": 1, "kind": "markdown", "trigger": "shortcut" }));
    p.markdown_reload(&json!({ "surface": 1 })).unwrap();
    assert_eq!(
        std::mem::take(&mut p.remote_requests),
        [
            (1, RemoteRequester::User, ExplicitReload),
            (1, RemoteRequester::Agent, ExplicitReload),
        ]
    );

    p.open_remote_surface(2, "/remote/b.md".into());
    // 원문을 받지 못한 문서의 변경 통지는 다시 요청한다.
    p.on_mirror_changed(&json!({ "surface_id": 2 }));
    let mut addr = MdDoc::new_remote("/remote/c.md".into());
    addr.remote.as_mut().unwrap().addr_ticket = 1;
    p.docs.insert(3, addr);
    p.apply_addr_outcome(3, 1, "/remote/d.md".into(), AddrOutcome::Succeeded, false);
    assert_eq!(
        std::mem::take(&mut p.remote_requests),
        [
            (2, RemoteRequester::Plugin, Plain),
            (2, RemoteRequester::Plugin, Plain),
            (3, RemoteRequester::User, Plain),
        ]
    );
}

/// mirror 원문 요청 직후의 다시 그리기는 회신 전 화면이라 명시적 요청이어도 일반 요청이다.
#[test]
fn the_redraw_right_after_a_mirror_request_is_plain() {
    use SetUrlKind::{ExplicitReload, Plain};
    let mut p = MarkdownPlugin::new(Translator::default());
    p.docs.insert(1, MdDoc::new_remote("/remote/a.md".into()));

    p.finish_remote_request(1, RemoteRequester::User, ExplicitReload, Ok(5));
    assert_eq!(take_pushed(&p), [(1, Plain)], "request accepted");
    assert_eq!(
        p.docs[&1].remote.as_ref().unwrap().explicit_request,
        Some(5)
    );

    p.finish_remote_request(
        1,
        RemoteRequester::Agent,
        ExplicitReload,
        Err("refused".into()),
    );
    assert_eq!(take_pushed(&p), [(1, Plain)], "request refused");
    assert_eq!(p.docs[&1].remote.as_ref().unwrap().explicit_request, None);
}

/// 뒤늦게 온 옛 요청의 실패 회신은 그리지 않고, 최신 명시적 요청의 표지도 지우지 않는다.
#[test]
fn a_late_failed_reply_keeps_the_mark_of_the_latest_explicit_request() {
    use SetUrlKind::ExplicitReload;
    let mut p = MarkdownPlugin::new(Translator::default());
    p.docs.insert(1, MdDoc::new_remote("/remote/a.md".into()));
    for id in [41, 42] {
        let doc = p.docs.get_mut(&1).unwrap();
        assert!(doc.record_remote_request(1, RemoteRequester::User, ExplicitReload, Ok(id)));
    }

    p.on_mirror_content_result(reply(1, 41, false));
    assert!(take_pushed(&p).is_empty(), "late reply to request 41");
    p.on_mirror_content_result(reply(1, 42, true));
    assert_eq!(
        take_pushed(&p),
        [(1, ExplicitReload)],
        "reply to request 42"
    );
}

/// 주소 이동 성공 뒤의 재요청(사용자 출처, 일반)은 요청 직후와 회신 모두 일반으로 그린다.
#[test]
fn the_reply_to_a_refetch_after_an_address_move_is_plain() {
    use SetUrlKind::Plain;
    let mut p = MarkdownPlugin::new(Translator::default());
    p.docs.insert(1, MdDoc::new_remote("/remote/a.md".into()));

    p.finish_remote_request(1, RemoteRequester::User, Plain, Ok(42));
    assert_eq!(take_pushed(&p), [(1, Plain)], "right after the request");
    p.on_mirror_content_result(reply(1, 42, true));
    assert_eq!(take_pushed(&p), [(1, Plain)], "reply");
}

// 확대·축소 요청(`surface.zoom_requested`)과 임시 배율.

/// 대역 host 가 메서드 이름으로 만드는 오류.
type HostFailure = fn(&str) -> PluginError;

/// host 호출을 순서대로 적는 대역. `fail` 이 있으면 호출을 적은 뒤 그 오류를 돌려준다.
#[derive(Default)]
struct ZoomHost {
    calls: std::cell::RefCell<Vec<(String, Value)>>,
    fail: std::cell::Cell<Option<HostFailure>>,
}

impl zoom::HostCall for ZoomHost {
    fn call(&self, method: &str, params: Value) -> Result<Value, PluginError> {
        self.calls
            .borrow_mut()
            .push((method.to_string(), params.clone()));
        if let Some(fail) = self.fail.get() {
            return Err(fail(method));
        }
        Ok(json!({ "zoom": params["zoom"] }))
    }
}

impl ZoomHost {
    fn take(&self) -> Vec<(String, Value)> {
        std::mem::take(&mut *self.calls.borrow_mut())
    }

    /// 지금까지 보낸 `webview.set_zoom` 의 (surface, zoom) 를 꺼낸다. 다른 메서드가 섞이면 실패한다.
    fn take_zooms(&self) -> Vec<(u64, Value)> {
        self.take()
            .into_iter()
            .map(|(method, params)| {
                assert_eq!(method, "webview.set_zoom", "{params}");
                (
                    params["surface_id"].as_u64().unwrap(),
                    params["zoom"].clone(),
                )
            })
            .collect()
    }
}

fn set_zoom_refused(method: &str) -> PluginError {
    PluginError::HostCall {
        method: method.to_string(),
        message: "mock: refused".to_string(),
        code: Some(-32602),
    }
}

fn set_zoom_timed_out(method: &str) -> PluginError {
    PluginError::HostCallTimeout {
        method: method.to_string(),
        timeout: std::time::Duration::from_secs(5),
    }
}

fn set_zoom_host_closed(_: &str) -> PluginError {
    PluginError::HostClosed
}

fn zoom_req(surface_id: u32, change: &str, zoom: Value) -> Value {
    json!({
        "surface_id": surface_id,
        "kind": "markdown",
        "change": change,
        "trigger": "shortcut",
        "zoom": zoom,
    })
}

fn zoom_plugin(ids: &[u32]) -> MarkdownPlugin {
    let mut p = MarkdownPlugin::new(Translator::default());
    for id in ids {
        p.docs.insert(*id, MdDoc::new(None));
    }
    p
}

/// 요청은 그 화면의 임시 배율에 누적되고 payload 배율은 시작점으로만 쓴다. 다른 화면에는 영향이 없다.
/// 플러그인이 부르는 host 메서드는 `webview.set_zoom` 뿐이다(설정 쓰기 0건).
#[test]
fn zoom_requests_accumulate_per_surface_and_only_call_set_zoom() {
    let host = ZoomHost::default();
    let mut p = zoom_plugin(&[1, 2]);
    p.apply_zoom_request(&host, &zoom_req(1, "in", json!(100.0)));
    p.apply_zoom_request(&host, &zoom_req(1, "in", json!(100.0)));
    p.apply_zoom_request(&host, &zoom_req(2, "out", json!(100.0)));
    let calls = host.take();
    let settings_calls = calls
        .iter()
        .filter(|(m, p)| m.starts_with("settings.") || p.to_string().contains("plugin_settings"))
        .count();
    let set_zoom_calls = calls
        .iter()
        .filter(|(m, _)| m == "webview.set_zoom")
        .count();
    assert_eq!((settings_calls, set_zoom_calls), (0, 3), "{calls:?}");
    assert_eq!(
        calls,
        [
            (
                "webview.set_zoom".to_string(),
                json!({ "surface_id": 1, "zoom": 110.0 })
            ),
            (
                "webview.set_zoom".to_string(),
                json!({ "surface_id": 1, "zoom": 120.0 })
            ),
            (
                "webview.set_zoom".to_string(),
                json!({ "surface_id": 2, "zoom": 90.0 })
            ),
        ]
    );
    assert_eq!(p.docs[&1].temp_zoom, Some(120.0));
    assert_eq!(p.docs[&2].temp_zoom, Some(90.0));

    // 되돌리기는 임시 배율을 놓고 설정 배율로(null) 돌려보낸다. 다음 요청은 payload 에서 시작한다.
    p.apply_zoom_request(&host, &zoom_req(1, "reset", json!(120.0)));
    assert_eq!(host.take_zooms(), [(1, Value::Null)]);
    assert_eq!(p.docs[&1].temp_zoom, None);
    p.apply_zoom_request(&host, &zoom_req(1, "in", json!(100.0)));
    assert_eq!(host.take_zooms(), [(1, json!(110.0))]);
    assert_eq!(p.docs[&2].temp_zoom, Some(90.0), "다른 화면은 그대로");
}

/// host 가 되돌리기를 기록하기 전에 만든 확대 요청은 옛 배율을 담을 수 있다. 계약상 한계라
/// 그 payload 에서 시작한다.
#[test]
fn an_in_made_before_the_reset_was_recorded_starts_from_its_payload() {
    let host = ZoomHost::default();
    let mut p = zoom_plugin(&[1]);
    p.apply_zoom_request(&host, &zoom_req(1, "in", json!(140.0)));
    p.apply_zoom_request(&host, &zoom_req(1, "reset", json!(150.0)));
    p.apply_zoom_request(&host, &zoom_req(1, "in", json!(150.0)));
    assert_eq!(
        host.take_zooms(),
        [(1, json!(150.0)), (1, Value::Null), (1, json!(160.0))]
    );
}

/// 배율은 WebView 범위(25..=500)에서 멈추고, 끝에서도 같은 값을 다시 보낸다.
#[test]
fn zoom_stops_at_the_webview_range() {
    let host = ZoomHost::default();
    let mut p = zoom_plugin(&[1, 2, 3, 4]);
    for _ in 0..50 {
        p.apply_zoom_request(&host, &zoom_req(1, "in", json!(100.0)));
    }
    let sent = host.take_zooms();
    assert_eq!(sent.len(), 50);
    assert_eq!(sent[48..], [(1, json!(500.0)), (1, json!(500.0))]);
    p.apply_zoom_request(&host, &zoom_req(1, "out", json!(500.0)));
    assert_eq!(host.take_zooms(), [(1, json!(490.0))]);

    for _ in 0..50 {
        p.apply_zoom_request(&host, &zoom_req(2, "out", json!(100.0)));
    }
    assert_eq!(host.take_zooms().last(), Some(&(2, json!(25.0))));
    assert_eq!(p.docs[&2].temp_zoom, Some(25.0));

    // payload 가 범위 밖이어도 보내는 값은 범위 안이다.
    p.apply_zoom_request(&host, &zoom_req(3, "in", json!(600.0)));
    p.apply_zoom_request(&host, &zoom_req(4, "out", json!(10.0)));
    assert_eq!(host.take_zooms(), [(3, json!(500.0)), (4, json!(25.0))]);
}

/// payload 배율이 명시적 null 이면 100 에서 시작한다.
#[test]
fn a_null_payload_zoom_starts_from_100() {
    let host = ZoomHost::default();
    let mut p = zoom_plugin(&[1, 2]);
    p.apply_zoom_request(&host, &zoom_req(1, "in", Value::Null));
    p.apply_zoom_request(&host, &zoom_req(2, "out", Value::Null));
    assert_eq!(host.take_zooms(), [(1, json!(110.0)), (2, json!(90.0))]);
}

/// 다른 kind·이 plugin 이 모르는 화면·깨진 payload 는 호출 없이 무시하고 임시 배율도 그대로 둔다.
#[test]
fn foreign_or_malformed_zoom_requests_are_ignored() {
    let host = ZoomHost::default();
    let mut p = zoom_plugin(&[1]);
    let ignored = [
        json!({ "surface_id": 1, "kind": "html", "change": "in", "trigger": "shortcut", "zoom": 100.0 }),
        zoom_req(9, "in", json!(100.0)),
        zoom_req(1, "sideways", json!(100.0)),
        json!({ "kind": "markdown", "change": "in", "trigger": "shortcut", "zoom": 100.0 }),
        json!({ "surface_id": u64::from(u32::MAX) + 1, "kind": "markdown", "change": "in", "zoom": 100.0 }),
        json!({ "surface_id": 1, "kind": 7, "change": "in", "trigger": "shortcut", "zoom": 100.0 }),
        json!({ "surface_id": 1, "kind": "markdown", "trigger": "shortcut", "zoom": 100.0 }),
        json!({ "surface_id": 1, "kind": "markdown", "change": "in", "trigger": "shortcut" }),
        zoom_req(1, "in", json!("100")),
    ];
    for payload in &ignored {
        p.apply_zoom_request(&host, payload);
        assert!(host.take().is_empty(), "{payload}");
        assert_eq!(p.docs[&1].temp_zoom, None, "{payload}");
    }
    // 대조: 같은 화면의 올바른 요청은 호출 하나를 낸다. 모르는 trigger 값은 계산에 쓰지 않는다.
    p.apply_zoom_request(
        &host,
        &json!({ "surface_id": 1, "kind": "markdown", "change": "in", "trigger": "gesture", "zoom": 100.0 }),
    );
    assert_eq!(host.take_zooms(), [(1, json!(110.0))]);
}

/// host 가 `webview.set_zoom` 을 받아들이지 않으면(거절·응답 시간 초과·연결 종료) 임시 배율은 그대로다.
/// 다음 요청은 같은 값부터 다시 계산한다. 되돌리기가 실패해도 임시 배율이 남는다.
#[test]
fn a_failed_set_zoom_keeps_the_temporary_zoom() {
    let host = ZoomHost::default();
    let mut p = zoom_plugin(&[1]);
    p.apply_zoom_request(&host, &zoom_req(1, "in", json!(100.0)));
    assert_eq!(host.take_zooms(), [(1, json!(110.0))]);
    assert_eq!(p.docs[&1].temp_zoom, Some(110.0));
    for fail in [
        set_zoom_refused as HostFailure,
        set_zoom_timed_out,
        set_zoom_host_closed,
    ] {
        host.fail.set(Some(fail));
        p.apply_zoom_request(&host, &zoom_req(1, "in", json!(100.0)));
        p.apply_zoom_request(&host, &zoom_req(1, "reset", json!(110.0)));
        assert_eq!(host.take_zooms(), [(1, json!(120.0)), (1, Value::Null)]);
        assert_eq!(p.docs[&1].temp_zoom, Some(110.0));
        host.fail.set(None);
    }
    p.apply_zoom_request(&host, &zoom_req(1, "in", json!(100.0)));
    assert_eq!(host.take_zooms(), [(1, json!(120.0))]);
    assert_eq!(p.docs[&1].temp_zoom, Some(120.0));
}

/// `webview.set_zoom` 인자에는 `zoom` 키가 null 이어도 들어간다.
#[test]
fn set_zoom_params_always_carry_the_zoom_key() {
    assert_eq!(
        zoom::set_zoom_params(3, Some(110.0)),
        json!({ "surface_id": 3, "zoom": 110.0 })
    );
    let reset = zoom::set_zoom_params(3, None);
    assert_eq!(reset, json!({ "surface_id": 3, "zoom": null }));
    assert!(reset.as_object().unwrap().contains_key("zoom"));
}

/// 임시 배율은 문서와 함께 없어지고, 새로고침·원문 갱신처럼 같은 문서를 고치는 경로에서는 남는다.
#[test]
fn the_temporary_zoom_lives_and_dies_with_its_document() {
    let host = ZoomHost::default();
    let dir = md_scratch("zoom");
    let file = dir.path().join("a.md");
    std::fs::write(&file, "before").unwrap();
    let mut p = MarkdownPlugin::new(Translator::default());
    p.docs
        .insert(1, MdDoc::new(Some(file.to_string_lossy().into_owned())));
    let mut remote = MdDoc::new_remote("/r/notes.md".into());
    remote.remote.as_mut().unwrap().pending = Some(8);
    p.docs.insert(2, remote);
    p.apply_zoom_request(&host, &zoom_req(1, "in", json!(100.0)));
    p.apply_zoom_request(&host, &zoom_req(2, "out", json!(100.0)));

    std::fs::write(&file, "after").unwrap();
    p.on_refresh_requested(&json!({ "surface_id": 1, "kind": "markdown", "trigger": "shortcut" }));
    p.on_mirror_content_result(
        json!({ "surface_id": 2, "request_id": 8, "ok": true, "source": "# new" }),
    );
    assert_eq!(p.docs[&1].content, "after");
    assert_eq!(p.docs[&2].content, "# new");
    assert_eq!(p.docs[&1].temp_zoom, Some(110.0));
    assert_eq!(p.docs[&2].temp_zoom, Some(90.0));

    assert_eq!(host.take_zooms(), [(1, json!(110.0)), (2, json!(90.0))]);

    // 닫힌 문서의 요청은 무시하고, 같은 id 로 다시 만든 문서는 설정 배율에서 시작한다.
    p.destroy_surface(1);
    p.apply_zoom_request(&host, &zoom_req(1, "in", json!(100.0)));
    assert!(host.take().is_empty());
    let _ = p.create_surface(SurfaceCreateCtx {
        surface_id: 1,
        kind: "markdown".into(),
        cwd: None,
        params: json!({ "surface_id": 1, "kind": "markdown", "params": {} }),
    });
    assert_eq!(p.docs[&1].temp_zoom, None);
    p.apply_zoom_request(&host, &zoom_req(1, "in", json!(100.0)));
    assert_eq!(host.take_zooms(), [(1, json!(110.0))]);
}

/// host 핸들을 받기 전(on_start 전)의 요청은 무시한다.
#[test]
fn a_zoom_request_before_start_is_dropped() {
    let mut p = zoom_plugin(&[1]);
    p.on_zoom_requested(&zoom_req(1, "in", json!(100.0)));
    assert_eq!(p.docs[&1].temp_zoom, None);
}

/// 실행 중 구독 목록과 매니페스트 `event_subscribe` 가 같고, zoom 요청이 둘 다에 있다.
#[test]
fn runtime_subscriptions_match_the_manifest() {
    let m = tasty_plugin_manifest::Manifest::load(&PathBuf::from(env!("CARGO_MANIFEST_DIR")))
        .expect("manifest");
    let mut declared: Vec<&str> = m.event_subscribe.iter().map(String::as_str).collect();
    let mut subscribed = subscribed_events().to_vec();
    declared.sort_unstable();
    subscribed.sort_unstable();
    assert_eq!(subscribed, declared);
    assert!(subscribed.contains(&"surface.zoom_requested"));
}

/// 플러그인이 자르는 범위가 host 가 `webview.set_zoom` 값을 자르는 범위와 같다.
#[test]
fn zoom_range_matches_the_host_webview_range() {
    assert_eq!(
        (zoom::ZOOM_MIN, zoom::ZOOM_MAX),
        (
            tasty_plugin_manifest::WEBVIEW_ZOOM_MIN,
            tasty_plugin_manifest::WEBVIEW_ZOOM_MAX
        )
    );
}

#[test]
fn page_keys_follow_the_selected_mac_modifier() {
    assert_eq!(super::page_binding("alt+f", false), "alt+f");
    assert_eq!(super::page_binding("alt+f", true), "extra+f");
    assert_eq!(super::page_binding("Ctrl+EXTRA++", true), "Ctrl+alt++");
    assert_eq!(super::page_binding("option+k", true), "option+k");
}

#[test]
fn commands_bind_the_input_surface_only_for_conversion() {
    let manifest =
        tasty_plugin_manifest::Manifest::load(&PathBuf::from(env!("CARGO_MANIFEST_DIR"))).unwrap();
    let mut plugin = MarkdownPlugin::new(Translator::default());
    for (instance_id, command_id, expected) in [
        (1, "open_markdown", None),
        (2, "convert_to_markdown", Some(27)),
    ] {
        let command = manifest
            .contributes
            .commands
            .iter()
            .find(|cmd| cmd.id == command_id)
            .unwrap();
        assert!(command.default_keybinding.is_none());
        let Some(tasty_plugin_manifest::ToolAction::OpenPopup { popup_id }) = &command.action
        else {
            panic!("{command_id} must open an input popup");
        };
        let id = popup_id.strip_prefix("com.tasty.markdown/").unwrap();
        assert!(popup_decls().iter().any(|(key, _)| *key == id));
        plugin.open_popup(PopupOpenCtx {
            popup_id: id.into(),
            instance_id,
            context: serde_json::json!({"origin_surface_id":27}),
        });
        assert_eq!(plugin.file_open[&instance_id].convert_surface_id, expected);
    }
    plugin.open_popup(PopupOpenCtx {
        popup_id: FILE_OPEN_POPUP_ID.into(),
        instance_id: 3,
        context: serde_json::json!({"origin_surface_id":27,"surface_id":45}),
    });
    assert_eq!(plugin.file_open[&3].convert_surface_id, Some(45));
    plugin.open_popup(PopupOpenCtx {
        popup_id: FILE_CONVERT_POPUP_ID.into(),
        instance_id: 4,
        context: serde_json::json!({}),
    });
    assert!(!plugin.file_open.contains_key(&4));
}

#[test]
fn explicit_refresh_rescans_only_local_markdown_files() {
    let dir = md_scratch("folder");
    let path = dir.path().join("b.md");
    std::fs::write(&path, "hello").unwrap();
    let file = path.to_string_lossy().into_owned();
    let mut plugin = MarkdownPlugin::new(Translator::default());
    plugin.docs.insert(1, MdDoc::new(Some(file.clone())));
    for name in ["a.MARKDOWN", "z.png"] {
        std::fs::write(dir.path().join(name), "").unwrap();
    }
    std::fs::create_dir(dir.path().join("folder.md")).unwrap();
    assert_eq!(plugin.docs[&1].files.len(), 1);
    plugin.reload_local(1, ReloadOrigin::Explicit);
    let files = &plugin.docs[&1].files;
    assert_eq!(files.len(), 2);
    assert!(files[0].ends_with("a.MARKDOWN"));
    assert_eq!(files[1], file);
    assert!(MdDoc::new_remote(file).files.is_empty());
}

#[test]
fn hidden_documents_consume_latest_style_once_when_revealed() {
    let mut p = MarkdownPlugin::new(Translator::default());
    for id in 1..=20 {
        p.docs.insert(id, MdDoc::new(None));
    }
    let reveal = |id: u32| json!({"surface_id":id, "kind":"markdown"});
    p.shown(&reveal(1));
    for _ in 0..3 {
        p.style_changed();
        assert!(take_pushed(&p).is_empty());
        p.shown(&reveal(1));
        assert_eq!(take_pushed(&p), [(1, SetUrlKind::Plain)]);
    }
    p.shown(&json!({"surface_id":2,"kind":"html"}));
    p.shown(&reveal(99));
    assert!(take_pushed(&p).is_empty());
    p.shown(&reveal(2));
    p.shown(&reveal(2));
    assert_eq!(take_pushed(&p), [(2, SetUrlKind::Plain)]);
    p.reload_webview(3, SetUrlKind::ExplicitReload);
    p.shown(&reveal(3));
    assert_eq!(take_pushed(&p), [(3, SetUrlKind::ExplicitReload)]);
    p.destroy_surface(4);
    p.docs.insert(4, MdDoc::new(None));
    p.shown(&reveal(4));
    assert!(take_pushed(&p).is_empty());
}
