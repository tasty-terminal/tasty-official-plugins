//! 재시작 복구 시험.

use std::path::Path;
use std::sync::{Arc, Mutex};

use super::faults::Point;
use super::tests_support::*;
use super::*;

fn recover_gone(store: &AccountStore) -> RecoverReport {
    store.recover(&mut ok_discard, &mut gone).unwrap()
}

fn marker_files(env: &Env) -> Vec<String> {
    names_in(&env.root().join(".jobs"))
}

#[test]
fn leftovers_are_reclaimed_and_live_jobs_are_kept() {
    let env = env();
    let a = add_account(&env.store, "Kept", &env.shared);
    // 주인 없는 작업(시작만 하고 끝난 추가).
    let dead = env.store.begin_add("Dead").unwrap();
    let dead_home = dead.home().to_path_buf();
    drop(dead);
    // 살아 있는 작업.
    let live = env.store.begin_add("Live").unwrap();
    let live_reauth = env
        .store
        .begin_reauth(
            &a,
            &ReauthStore::File {
                items: vec!["auth.json".to_owned()],
            },
        )
        .unwrap();
    // 표지 없는 잔여물.
    std::fs::create_dir_all(env.root().join(".staging").join("x")).unwrap();
    let rowless = id(0xee);
    std::fs::create_dir_all(env.store.home_path(&rowless)).unwrap();
    std::fs::write(env.root().join(".names").join("orphan"), "x").unwrap();
    std::fs::create_dir_all(env.root().join("not-an-id")).unwrap();

    let report = recover_gone(&env.store);
    assert!(!dead_home.exists());
    assert!(!env.store.home_path(&rowless).exists());
    assert!(!env.root().join(".staging").join("x").exists());
    assert!(!env.root().join(".names").join("orphan").exists());
    assert!(live.home().is_dir());
    assert!(live_reauth.staging().is_dir());
    assert!(env.store.home_path(&a).is_dir());
    assert!(env.root().join("not-an-id").is_dir());
    assert!(report.failed.iter().any(|(p, _)| p.ends_with("not-an-id")));
    assert_eq!(
        names_in(&env.root().join(".names")).len(),
        1,
        "the live reservation stays"
    );
    assert_eq!(marker_files(&env).len(), 4, "two live jobs keep both files");
    // 살아 있는 작업은 그대로 끝낼 수 있다.
    assert!(matches!(
        env.store.finish_add(
            live,
            LoginOutcome::Success,
            &env.shared,
            &spec(),
            &mut ok_prepare,
            &mut ok_discard
        ),
        AddEnd::Done(_)
    ));
}

#[test]
fn a_crash_after_publishing_keeps_the_account() {
    let env = env();
    let job = env.store.begin_add("Work").unwrap();
    let home = job.home().to_path_buf();
    crash_at(&env.store, Point::AfterPublish, 0);
    let end = env.store.finish_add(
        job,
        LoginOutcome::Success,
        &env.shared,
        &spec(),
        &mut ok_prepare,
        &mut ok_discard,
    );
    assert_eq!(end, AddEnd::Failed(FailReason::InjectedCrash));
    assert_eq!(marker_files(&env).len(), 2);
    let report = recover_gone(&env.store);
    assert!(report.failed.is_empty(), "{report:?}");
    assert!(home.is_dir());
    assert_eq!(env.store.list(None).unwrap().rows.len(), 1);
    assert!(marker_files(&env).is_empty());
    assert!(names_in(&env.root().join(".names")).is_empty());
}

#[test]
fn partial_markers_from_interrupted_creation_and_release_are_removed() {
    let env = env();
    crash_at(&env.store, Point::AfterMarkerWrite, 0);
    assert!(env.store.begin_add("Work").is_err());
    let files = marker_files(&env);
    assert_eq!(files.len(), 1);
    assert!(files[0].ends_with(".json"));
    assert!(homes(&env.store).is_empty(), "no resource before the lock");
    recover_gone(&env.store);
    assert!(marker_files(&env).is_empty());

    let job = env.store.begin_add("Work").unwrap();
    crash_at(&env.store, Point::ReleaseAfterJson, 0);
    assert!(matches!(
        env.store.finish_add(
            job,
            LoginOutcome::Cancelled,
            &env.shared,
            &spec(),
            &mut ok_prepare,
            &mut ok_discard
        ),
        AddEnd::Cancelled
    ));
    let files = marker_files(&env);
    assert_eq!(files.len(), 1);
    assert!(files[0].ends_with(".lock"));
    recover_gone(&env.store);
    assert!(marker_files(&env).is_empty());

    // 형식 밖 `.json` 단독도 그 파일만 지운다.
    std::fs::write(
        env.root()
            .join(".jobs")
            .join(format!("{}.json", "1".repeat(32))),
        "garbage",
    )
    .unwrap();
    let rowless = id(0xee);
    std::fs::create_dir_all(env.store.home_path(&rowless)).unwrap();
    recover_gone(&env.store);
    assert!(marker_files(&env).is_empty());
    assert!(!env.store.home_path(&rowless).exists());
}

#[test]
fn corrupt_content_of_an_ownerless_job_holds_recovery() {
    let env = env();
    let job = env.store.begin_add("Work").unwrap();
    let job_id = job.job_id().clone();
    drop(job);
    std::fs::write(
        env.root().join(".jobs").join(format!("{job_id}.json")),
        "garbage",
    )
    .unwrap();
    let rowless = id(0xee);
    std::fs::create_dir_all(env.store.home_path(&rowless)).unwrap();
    std::fs::create_dir_all(env.root().join(".staging").join("x")).unwrap();
    let report = recover_gone(&env.store);
    assert!(env.store.home_path(&rowless).is_dir());
    assert!(env.root().join(".staging").join("x").is_dir());
    assert_eq!(names_in(&env.root().join(".names")).len(), 1);
    assert_eq!(marker_files(&env).len(), 2);
    assert!(
        report
            .failed
            .iter()
            .any(|(p, _)| p.ends_with(format!("{job_id}.json")))
    );
}

#[test]
fn corrupt_metadata_holds_every_reclaim() {
    let env = env();
    let a = id(1);
    seed(&env.store, &[(&a, "A"), (&a, "B")], None);
    let rowless = id(0xee);
    std::fs::create_dir_all(env.store.home_path(&rowless)).unwrap();
    assert!(matches!(
        env.store.recover(&mut ok_discard, &mut gone),
        Err(StoreError::Corrupt {
            rule: CorruptRule::DuplicateId
        })
    ));
    assert!(env.store.home_path(&rowless).is_dir());
    let env = super::tests_support::env();
    seed(&env.store, &[(&a, "A")], Some(&id(5)));
    std::fs::create_dir_all(env.store.home_path(&rowless)).unwrap();
    assert!(env.store.recover(&mut ok_discard, &mut gone).is_err());
    assert!(env.store.home_path(&rowless).is_dir());
}

#[cfg(unix)]
#[test]
fn an_unreadable_live_job_holds_recovery_and_unremovable_paths_are_reported() {
    let env = env();
    if !permissions_enforced(env.dir.path()) {
        return;
    }
    let live = env.store.begin_add("Live").unwrap();
    let json = env
        .root()
        .join(".jobs")
        .join(format!("{}.json", live.job_id()));
    chmod(&json, 0o000);
    let rowless = id(0xee);
    std::fs::create_dir_all(env.store.home_path(&rowless)).unwrap();
    std::fs::create_dir_all(env.root().join(".staging").join("x")).unwrap();
    let report = recover_gone(&env.store);
    assert!(env.store.home_path(&rowless).is_dir());
    assert!(env.root().join(".staging").join("x").is_dir());
    assert!(report.failed.iter().any(|(p, _)| *p == json));
    assert!(report.removed.is_empty(), "{report:?}");
    chmod(&json, 0o600);

    // 지우지 못한 경로가 보고된다.
    let staging = env.root().join(".staging");
    std::fs::create_dir_all(staging.join("y").join("inner")).unwrap();
    std::fs::write(staging.join("y").join("inner").join("f"), "x").unwrap();
    chmod(&staging.join("y").join("inner"), 0o500);
    let report = recover_gone(&env.store);
    assert!(
        report.failed.iter().any(|(p, _)| *p == staging.join("y")),
        "{report:?}"
    );
    chmod(&staging.join("y").join("inner"), 0o700);
    recover_gone(&env.store);
    assert!(!staging.join("y").exists());
}

#[test]
fn login_children_that_may_be_alive_keep_their_jobs() {
    let env = env();
    // NotStarted: 판정을 묻지 않고 회수한다.
    let job = env.store.begin_add("Never").unwrap();
    let never_home = job.home().to_path_buf();
    drop(job);
    let asked = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&asked);
    let mut alive = move |mark: Option<&ProcessMark>, _: &JobResources| {
        log.lock().unwrap().push(mark.cloned());
        Liveness::Alive
    };
    let report = env.store.recover(&mut ok_discard, &mut alive).unwrap();
    assert!(asked.lock().unwrap().is_empty());
    assert!(!never_home.exists());
    assert!(report.deferred.is_empty());

    // Attached + Alive: 남긴다. Gone: 회수한다.
    let job = env.store.begin_add("Attached").unwrap();
    let (job_id, home) = (job.job_id().clone(), job.home().to_path_buf());
    env.store.mark_spawning(&job_id).unwrap();
    let mark = ProcessMark {
        pid: 4242,
        pgid: Some(4242),
        job: false,
    };
    env.store
        .attach_login_process(&job_id, mark.clone())
        .unwrap();
    drop(job);
    let report = env.store.recover(&mut ok_discard, &mut alive).unwrap();
    assert_eq!(report.deferred, vec![(job_id.clone(), DeferReason::Alive)]);
    assert_eq!(*asked.lock().unwrap(), vec![Some(mark)]);
    assert!(home.is_dir());
    assert_eq!(names_in(&env.root().join(".names")).len(), 1);
    assert_eq!(marker_files(&env).len(), 2);
    let report = recover_gone(&env.store);
    assert!(report.deferred.is_empty());
    assert!(!home.exists());
    assert!(marker_files(&env).is_empty());

    // Pending(식별값 없음) + Unknown: NoMark로 남긴다.
    let job = env.store.begin_add("Pending").unwrap();
    let (job_id, home) = (job.job_id().clone(), job.home().to_path_buf());
    env.store.mark_spawning(&job_id).unwrap();
    drop(job);
    let mut unknown = |mark: Option<&ProcessMark>, res: &JobResources| {
        assert!(mark.is_none());
        assert_eq!(res.home.as_deref(), Some(home.as_path()));
        Liveness::Unknown
    };
    let report = env.store.recover(&mut ok_discard, &mut unknown).unwrap();
    assert_eq!(report.deferred, vec![(job_id, DeferReason::NoMark)]);
    assert!(home.is_dir());
    recover_gone(&env.store);
    assert!(!home.exists());
}

#[test]
fn a_failed_spawn_mark_leaves_the_job_not_started() {
    let env = env();
    let job = env.store.begin_add("Work").unwrap();
    fail_at(&env.store, Point::MarkerSync, 0, Some(1));
    assert!(env.store.mark_spawning(job.job_id()).is_err());
    let record = env.store.read_marker(job.job_id()).unwrap().unwrap();
    assert_eq!(record.spawn, SpawnState::NotStarted);
}

fn reauth_setup() -> (Env, AccountId, ReauthJob) {
    let env = env();
    let a = add_account(&env.store, "A", &env.shared);
    let home = env.store.home_path(&a);
    std::fs::write(home.join("auth.json"), "OLD-1").unwrap();
    std::fs::write(home.join("token"), "OLD-2").unwrap();
    // 이름이 비슷한 미끼 파일.
    std::fs::write(home.join("auth.json.decoy.reauth-tmp"), "decoy").unwrap();
    let items = ReauthStore::File {
        items: vec!["auth.json".to_owned(), "token".to_owned()],
    };
    let job = env.store.begin_reauth(&a, &items).unwrap();
    std::fs::write(job.staging().join("auth.json"), "NEW-1").unwrap();
    std::fs::write(job.staging().join("token"), "NEW-2").unwrap();
    (env, a, job)
}

fn temps_in(home: &Path, job_id: &JobId) -> Vec<String> {
    names_in(home)
        .into_iter()
        .filter(|n| n.contains(job_id.as_str()))
        .collect()
}

#[test]
fn recovery_removes_only_the_temporary_files_of_an_interrupted_reauth() {
    let (env, a, job) = reauth_setup();
    let home = env.store.home_path(&a);
    let job_id = job.job_id().clone();
    crash_at(&env.store, Point::AfterPrepareItem, 0);
    assert_eq!(
        env.store.finish_reauth(job, LoginOutcome::Success),
        LoginState::Failed(FailReason::InjectedCrash)
    );
    assert_eq!(temps_in(&home, &job_id).len(), 1);
    let report = recover_gone(&env.store);
    assert!(report.failed.is_empty(), "{report:?}");
    assert!(temps_in(&home, &job_id).is_empty());
    assert_eq!(
        std::fs::read_to_string(home.join("auth.json")).unwrap(),
        "OLD-1"
    );
    assert_eq!(
        std::fs::read_to_string(home.join("token")).unwrap(),
        "OLD-2"
    );
    assert_eq!(
        std::fs::read_to_string(home.join("auth.json.decoy.reauth-tmp")).unwrap(),
        "decoy"
    );
    assert!(marker_files(&env).is_empty());
    assert!(names_in(&env.root().join(".staging")).is_empty());
}

#[test]
fn an_interrupted_replace_is_reported_as_partial() {
    let (env, a, job) = reauth_setup();
    crash_at(&env.store, Point::AfterReplaceItem, 0);
    assert_eq!(
        env.store.finish_reauth(job, LoginOutcome::Success),
        LoginState::Failed(FailReason::InjectedCrash)
    );
    let report = recover_gone(&env.store);
    assert_eq!(report.partial_reauth.len(), 1);
    assert_eq!(report.partial_reauth[0].0, a);
    assert_eq!(
        report.partial_reauth[0].1.len(),
        1,
        "one item was not replaced"
    );
    assert!(marker_files(&env).is_empty());
}

#[test]
fn temporary_files_that_cannot_be_removed_keep_the_marker() {
    let (env, a, job) = reauth_setup();
    let home = env.store.home_path(&a);
    let job_id = job.job_id().clone();
    crash_at(&env.store, Point::AfterPrepareItem, 0);
    env.store.finish_reauth(job, LoginOutcome::Success);
    fail_at(&env.store, Point::RemoveTemp, 0, Some(1));
    let report = recover_gone(&env.store);
    assert!(!report.failed.is_empty());
    assert_eq!(marker_files(&env).len(), 2);
    assert_eq!(temps_in(&home, &job_id).len(), 1);
    let report = recover_gone(&env.store);
    assert!(report.failed.is_empty(), "{report:?}");
    assert!(temps_in(&home, &job_id).is_empty());
    assert!(marker_files(&env).is_empty());

    // finish_reauth의 실패 경로에서 임시 파일을 지우지 못하면 표지를 남긴다.
    let items = ReauthStore::File {
        items: vec!["auth.json".to_owned(), "token".to_owned()],
    };
    let job = env.store.begin_reauth(&a, &items).unwrap();
    let job_id = job.job_id().clone();
    std::fs::write(job.staging().join("auth.json"), "NEW-1").unwrap();
    std::fs::write(job.staging().join("token"), "NEW-2").unwrap();
    fail_at(&env.store, Point::PrepareItem, 1, Some(1));
    fail_at(&env.store, Point::RemoveTemp, 0, Some(1));
    let state = env.store.finish_reauth(job, LoginOutcome::Success);
    assert!(matches!(
        state,
        LoginState::Failed(FailReason::CleanupFailed {
            reason: CleanupReason::RemoveTemp,
            ..
        })
    ));
    assert!(
        env.root()
            .join(".jobs")
            .join(format!("{job_id}.json"))
            .exists()
    );
    assert_eq!(
        std::fs::read_to_string(home.join("auth.json")).unwrap(),
        "OLD-1"
    );
    recover_gone(&env.store);
    assert!(temps_in(&home, &job_id).is_empty());
    assert!(marker_files(&env).is_empty());
}

#[test]
fn a_failed_sync_before_home_reclaim_keeps_the_home() {
    let env = env();
    let (a, b) = (id(1), id(2));
    seed(&env.store, &[(&a, "A"), (&b, "B")], None);
    fail_at(&env.store, Point::MetaSync, 0, Some(1));
    fail_at(&env.store, Point::MetaSyncRetry, 0, Some(1));
    assert!(matches!(
        env.store.delete(&a, &mut ok_discard),
        Err(DeleteError::OutcomeUnknown { .. })
    ));
    fail_at(&env.store, Point::RecoverSync, 0, Some(1));
    let report = recover_gone(&env.store);
    assert!(env.store.home_path(&a).is_dir());
    assert!(
        report
            .failed
            .iter()
            .any(|(p, _)| *p == env.store.home_path(&a))
    );
    recover_gone(&env.store);
    assert!(!env.store.home_path(&a).exists());
}

#[test]
fn home_lock_files_outlive_deletes_until_recovery_finds_them_unused() {
    let env = env();
    let (a, b) = (id(1), id(2));
    seed(&env.store, &[(&a, "A"), (&b, "B")], None);
    let lock_a = env.root().join(".home-locks").join(format!("{a}.lock"));
    let lock_b = env.root().join(".home-locks").join(format!("{b}.lock"));
    env.store
        .ensure_shared_home(&b, &env.shared, &spec())
        .unwrap();
    env.store.delete(&a, &mut ok_discard).unwrap();
    assert!(lock_a.exists());
    assert_eq!(
        env.store.ensure_shared_home(&a, &env.shared, &spec()),
        Err(ShareError::HomeMissing)
    );
    assert!(!env.store.home_path(&a).exists());
    recover_gone(&env.store);
    assert!(!lock_a.exists());
    assert!(
        lock_b.exists(),
        "an account that exists keeps its lock file"
    );
}

#[cfg(unix)]
#[test]
fn markers_that_cannot_be_looked_up_hold_recovery() {
    let env = env();
    if !permissions_enforced(env.dir.path()) {
        return;
    }
    let live = env.store.begin_add("Live").unwrap();
    let home = live.home().to_path_buf();
    let jobs = env.root().join(".jobs");
    // 목록은 읽히지만 안의 파일은 조회되지 않는다.
    chmod(&jobs, 0o400);
    let report = env.store.recover(&mut ok_discard, &mut gone);
    chmod(&jobs, 0o700);
    let report = report.unwrap();
    assert!(home.is_dir(), "{report:?}");
    assert_eq!(names_in(&env.root().join(".names")).len(), 1);
    assert!(report.removed.is_empty(), "{report:?}");
    assert!(!report.failed.is_empty());
    drop(live);
}

#[cfg(unix)]
#[test]
fn managed_folders_that_are_links_are_not_followed() {
    let env = env();
    env.store.list(None).unwrap();
    let user = env.dir.path().join("user");
    std::fs::create_dir_all(user.join("project")).unwrap();
    std::fs::write(user.join("project").join("work.txt"), "user data").unwrap();
    std::fs::write(user.join("note.txt"), "note").unwrap();
    for managed in [".staging", ".names"] {
        std::os::unix::fs::symlink(&user, env.root().join(managed)).unwrap();
    }
    let report = recover_gone(&env.store);
    assert_eq!(
        std::fs::read_to_string(user.join("project").join("work.txt"))
            .ok()
            .as_deref(),
        Some("user data"),
        "files behind a linked managed folder must stay"
    );
    assert_eq!(
        std::fs::read_to_string(user.join("note.txt"))
            .ok()
            .as_deref(),
        Some("note"),
        "files behind a linked managed folder must stay"
    );
    for managed in [".staging", ".names"] {
        assert!(
            report
                .failed
                .iter()
                .any(|(p, _)| *p == env.root().join(managed)),
            "{report:?}"
        );
    }
}

#[test]
fn a_marker_naming_other_files_as_temporaries_holds_recovery() {
    let (env, a, job) = reauth_setup();
    let home = env.store.home_path(&a);
    let json = env
        .root()
        .join(".jobs")
        .join(format!("{}.json", job.job_id()));
    let mut record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&json).unwrap()).unwrap();
    record["phase"] = serde_json::json!("preparing");
    record["reauth_temps"] = serde_json::json!(["auth.json"]);
    std::fs::write(&json, serde_json::to_vec(&record).unwrap()).unwrap();
    drop(job);
    let report = recover_gone(&env.store);
    assert_eq!(
        std::fs::read_to_string(home.join("auth.json"))
            .ok()
            .as_deref(),
        Some("OLD-1"),
        "a corrupt marker must not remove the account's auth file"
    );
    assert!(report.failed.iter().any(|(p, _)| *p == json), "{report:?}");
    assert!(report.removed.is_empty(), "{report:?}");
}

#[test]
fn recovery_removes_the_folders_an_interrupted_reauth_made() {
    let env = env();
    let a = add_account(&env.store, "A", &env.shared);
    let home = env.store.home_path(&a);
    std::fs::write(home.join("auth.json"), "OLD-1").unwrap();
    let items = ReauthStore::File {
        items: vec!["deep/keys/token".to_owned(), "auth.json".to_owned()],
    };
    let job = env.store.begin_reauth(&a, &items).unwrap();
    std::fs::create_dir_all(job.staging().join("deep").join("keys")).unwrap();
    std::fs::write(
        job.staging().join("deep").join("keys").join("token"),
        "NEW-2",
    )
    .unwrap();
    std::fs::write(job.staging().join("auth.json"), "NEW-1").unwrap();
    // 첫 항목을 준비한 뒤 프로세스가 죽는다.
    crash_at(&env.store, Point::AfterPrepareItem, 0);
    let state = env.store.finish_reauth(job, LoginOutcome::Success);
    assert_eq!(state, LoginState::Failed(FailReason::crashed()));
    assert!(home.join("deep").join("keys").is_dir());

    let report = recover_gone(&env.store);
    assert!(report.failed.is_empty(), "{report:?}");
    assert!(
        std::fs::symlink_metadata(home.join("deep")).is_err(),
        "folders the reauth made must be reclaimed: {report:?}"
    );
    assert_eq!(
        std::fs::read_to_string(home.join("auth.json")).unwrap(),
        "OLD-1"
    );
    assert!(marker_files(&env).is_empty());
}

#[test]
fn recovery_keeps_a_reauth_folder_that_is_not_empty() {
    let env = env();
    let a = add_account(&env.store, "A", &env.shared);
    let home = env.store.home_path(&a);
    let items = ReauthStore::File {
        items: vec!["deep/token".to_owned(), "auth.json".to_owned()],
    };
    let job = env.store.begin_reauth(&a, &items).unwrap();
    std::fs::create_dir_all(job.staging().join("deep")).unwrap();
    std::fs::write(job.staging().join("deep").join("token"), "NEW-2").unwrap();
    std::fs::write(job.staging().join("auth.json"), "NEW-1").unwrap();
    crash_at(&env.store, Point::AfterPrepareItem, 0);
    env.store.finish_reauth(job, LoginOutcome::Success);
    // 중단 뒤 다른 것이 그 폴더에 파일을 둔다.
    std::fs::write(home.join("deep").join("other"), "keep").unwrap();
    let report = recover_gone(&env.store);
    assert!(report.failed.is_empty(), "{report:?}");
    assert_eq!(
        std::fs::read_to_string(home.join("deep").join("other")).unwrap(),
        "keep"
    );
    assert!(marker_files(&env).is_empty());
}

#[cfg(unix)]
#[test]
fn recovery_refuses_a_root_that_is_a_dangling_link() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("missing");
    let root = dir.path().join("accounts");
    std::os::unix::fs::symlink(&target, &root).unwrap();
    let store = AccountStore::new(&root);
    let result = store.recover(&mut ok_discard, &mut gone);
    assert!(
        matches!(result, Err(StoreError::Io { .. })),
        "a dangling root link is not an empty store: {result:?}"
    );
    assert!(std::fs::symlink_metadata(&target).is_err());
}
