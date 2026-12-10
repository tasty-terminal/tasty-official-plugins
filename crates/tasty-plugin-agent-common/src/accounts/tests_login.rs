//! 계정 추가·재인증의 확정 순서 시험.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::faults::Point;
use super::tests_support::*;
use super::*;

fn finish_ok(store: &AccountStore, job: AddJob, shared: &Path) -> AddEnd {
    store.finish_add(
        job,
        LoginOutcome::Success,
        shared,
        &spec(),
        &mut ok_prepare,
        &mut ok_discard,
    )
}

/// 진행 중 작업·예약·스테이징이 하나도 없는가.
fn no_leftovers(env: &Env) -> bool {
    names_in(&env.root().join(".jobs")).is_empty()
        && names_in(&env.root().join(".names")).is_empty()
        && names_in(&env.root().join(".staging")).is_empty()
}

#[test]
fn add_publishes_the_row_after_preparing_the_home() {
    let env = env();
    fill_shared(&env.shared);
    let job = env.store.begin_add("  Work  Account ").unwrap();
    assert_eq!(job.name(), "Work Account");
    assert!(job.home().is_dir());
    assert!(
        env.store.list(None).unwrap().rows.is_empty(),
        "the home is not listed before the row is published"
    );
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    let rows_at_prepare = {
        let other = env.other();
        move |home: &Path, report: &ShareReport| {
            log.lock().unwrap().push((
                home.to_path_buf(),
                report.state_of("skills").cloned(),
                other.list(None).unwrap().rows.len(),
            ));
            Ok::<(), std::io::Error>(())
        }
    };
    let mut prepare = rows_at_prepare;
    let home = job.home().to_path_buf();
    let end = env.store.finish_add(
        job,
        LoginOutcome::Success,
        &env.shared,
        &spec(),
        &mut prepare,
        &mut ok_discard,
    );
    let AddEnd::Done(done) = end else {
        panic!("expected Done, got {end:?}");
    };
    assert_eq!(
        *seen.lock().unwrap(),
        vec![(home.clone(), Some(ShareState::Linked), 0)]
    );
    let list = env.store.list(None).unwrap();
    assert_eq!(list.rows.len(), 1);
    assert_eq!(list.rows[0].id, done.id);
    assert_eq!(list.rows[0].name, "Work Account");
    assert!(no_leftovers(&env));
    assert!(home.join("skills").is_dir());
}

#[test]
fn same_name_adds_end_with_one_done() {
    let env = env();
    // 시작 때 예약 충돌.
    let first = env.store.begin_add("Work").unwrap();
    assert_eq!(
        env.store.begin_add(" work ").err(),
        Some(BeginError::Add(AddError::NameDuplicate))
    );
    // 예약을 우회한 두 번째 작업은 확정 때 재검사에 걸린다.
    std::fs::remove_file(
        env.root()
            .join(".names")
            .join(names_in(&env.root().join(".names"))[0].clone()),
    )
    .unwrap();
    let second = env.store.begin_add("WORK").unwrap();
    let end1 = finish_ok(&env.store, first, &env.shared);
    let second_home = second.home().to_path_buf();
    let end2 = finish_ok(&env.store, second, &env.shared);
    assert!(matches!(end1, AddEnd::Done(_)), "{end1:?}");
    assert_eq!(end2, AddEnd::Failed(FailReason::NameDuplicate));
    assert!(!second_home.exists());
    assert_eq!(env.store.list(None).unwrap().rows.len(), 1);
}

#[test]
fn a_released_name_can_be_added_again() {
    let env = env();
    let a = add_account(&env.store, "Work", &env.shared);
    assert!(names_in(&env.root().join(".names")).is_empty());
    add_account(&env.store, "Other", &env.shared);
    env.store.delete(&a, &mut ok_discard).unwrap();
    add_account(&env.store, "wORK", &env.shared);
    assert_eq!(env.store.list(None).unwrap().rows.len(), 2);
}

#[test]
fn a_failed_reservation_removal_still_ends_done_and_recovery_cleans_up() {
    let env = env();
    let job = env.store.begin_add("Work").unwrap();
    let job_id = job.job_id().clone();
    fail_at(&env.store, Point::ReserveRemove, 0, Some(1));
    assert!(matches!(
        finish_ok(&env.store, job, &env.shared),
        AddEnd::Done(_)
    ));
    assert!(
        env.root()
            .join(".jobs")
            .join(format!("{job_id}.json"))
            .exists()
    );
    assert_eq!(names_in(&env.root().join(".names")).len(), 1);
    let report = env.store.recover(&mut ok_discard, &mut gone).unwrap();
    assert!(report.failed.is_empty(), "{report:?}");
    assert!(no_leftovers(&env));
    assert_eq!(env.store.list(None).unwrap().rows.len(), 1);
    assert_eq!(homes(&env.store).len(), 1);
}

#[test]
fn a_stale_reservation_without_a_job_is_taken_over() {
    let env = env();
    let job = env.store.begin_add("Work").unwrap();
    let name_file = names_in(&env.root().join(".names"))[0].clone();
    // 작업 표지가 사라지고 예약만 남은 상태를 만든다.
    let job_id = job.job_id().clone();
    drop(job);
    std::fs::remove_file(env.root().join(".jobs").join(format!("{job_id}.json"))).unwrap();
    std::fs::remove_file(env.root().join(".jobs").join(format!("{job_id}.lock"))).unwrap();
    let job = env.store.begin_add("work").unwrap();
    assert_eq!(
        std::fs::read_to_string(env.root().join(".names").join(name_file)).unwrap(),
        job.job_id().as_str()
    );
}

#[test]
fn different_names_published_at_once_both_stay() {
    let env = env();
    let first = env.store.begin_add("Work").unwrap();
    let second = env.store.begin_add("Home").unwrap();
    let (reached, resume) = pause(&env.store, Point::AfterMetaRead);
    let other = env.other();
    let (end1, end2) = std::thread::scope(|scope| {
        let h1 = scope.spawn(|| finish_ok(&env.store, first, &env.shared));
        reached.recv().unwrap();
        let h2 = scope.spawn(|| finish_ok(&other, second, &env.shared));
        std::thread::sleep(Duration::from_millis(300));
        resume.send(()).unwrap();
        (h1.join().unwrap(), h2.join().unwrap())
    });
    assert!(matches!(end1, AddEnd::Done(_)), "{end1:?}");
    assert!(matches!(end2, AddEnd::Done(_)), "{end2:?}");
    assert_eq!(env.store.list(None).unwrap().rows.len(), 2);
}

#[test]
fn publish_failure_reclaims_home_and_keeps_list() {
    let env = env();
    add_account(&env.store, "Existing", &env.shared);
    let before = meta_bytes(&env.store);
    let job = env.store.begin_add("Work").unwrap();
    let home = job.home().to_path_buf();
    fail_at(&env.store, Point::MetaBeforeRename, 0, Some(1));
    let calls = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&calls);
    let mut discard = move |h: &Path| -> Result<(), DiscardError> {
        log.lock().unwrap().push(h.is_dir());
        Ok(())
    };
    let end = env.store.finish_add(
        job,
        LoginOutcome::Success,
        &env.shared,
        &spec(),
        &mut ok_prepare,
        &mut discard,
    );
    assert!(
        matches!(
            end,
            AddEnd::Failed(FailReason::Io {
                step: Step::WriteMeta,
                ..
            })
        ),
        "{end:?}"
    );
    assert!(!home.exists());
    assert_eq!(*calls.lock().unwrap(), vec![true]);
    assert_eq!(meta_bytes(&env.store), before);
    assert!(no_leftovers(&env));
}

#[test]
fn reclaim_failures_leave_the_home_for_recovery() {
    let env = env();
    let job = env.store.begin_add("Work").unwrap();
    let home = job.home().to_path_buf();
    let mut failing = |_: &Path| -> Result<(), DiscardError> {
        Err(DiscardError {
            kind: std::io::ErrorKind::ResourceBusy,
        })
    };
    let end = env.store.finish_add(
        job,
        LoginOutcome::Cancelled,
        &env.shared,
        &spec(),
        &mut ok_prepare,
        &mut failing,
    );
    assert!(matches!(
        end,
        AddEnd::Failed(FailReason::CleanupFailed {
            reason: CleanupReason::Discard,
            ..
        })
    ));
    assert!(home.is_dir());
    assert!(env.store.list(None).unwrap().rows.is_empty());
    std::fs::remove_dir_all(&home).unwrap();

    let job = env.store.begin_add("Work").unwrap();
    let home = job.home().to_path_buf();
    fail_at(&env.store, Point::RemoveHome, 0, Some(1));
    let calls = Arc::new(Mutex::new(0));
    let count = Arc::clone(&calls);
    let mut discard = move |_: &Path| -> Result<(), DiscardError> {
        *count.lock().unwrap() += 1;
        Ok(())
    };
    let end = env.store.finish_add(
        job,
        LoginOutcome::Failed(LoginFailure::Exited { code: Some(1) }),
        &env.shared,
        &spec(),
        &mut ok_prepare,
        &mut discard,
    );
    assert!(matches!(
        end,
        AddEnd::Failed(FailReason::CleanupFailed {
            reason: CleanupReason::RemoveDir,
            ..
        })
    ));
    assert!(home.is_dir());
    let report = env.store.recover(&mut discard, &mut gone).unwrap();
    assert_eq!(*calls.lock().unwrap(), 2, "recovery calls discard again");
    assert!(!home.exists());
    assert!(report.removed.contains(&home));
}

#[test]
fn an_unknown_publish_with_the_row_present_is_done() {
    let env = env();
    let job = env.store.begin_add("Work").unwrap();
    let home = job.home().to_path_buf();
    fail_at(&env.store, Point::MetaSync, 0, Some(1));
    assert!(matches!(
        finish_ok(&env.store, job, &env.shared),
        AddEnd::Done(_)
    ));
    assert!(home.is_dir());
    assert_eq!(env.store.list(None).unwrap().rows.len(), 1);
}

#[test]
fn an_unknown_publish_without_a_reread_keeps_home_and_name() {
    let env = env();
    let job = env.store.begin_add("Work").unwrap();
    let home = job.home().to_path_buf();
    fail_at(&env.store, Point::MetaSync, 0, Some(1));
    fail_at(&env.store, Point::MetaReread, 0, Some(1));
    let end = finish_ok(&env.store, job, &env.shared);
    assert_eq!(
        end,
        AddEnd::Failed(FailReason::OutcomeUnknown { home: home.clone() })
    );
    assert!(home.is_dir());
    assert_eq!(names_in(&env.root().join(".names")).len(), 1);
    // 행은 실제로 게시됐다. 복구는 홈을 남기고 예약만 지운다.
    let report = env.store.recover(&mut ok_discard, &mut gone).unwrap();
    assert!(report.failed.is_empty(), "{report:?}");
    assert!(home.is_dir());
    assert!(no_leftovers(&env));
}

#[test]
fn begin_failures_leave_no_resource_without_a_marker() {
    for point in [
        Point::MarkerBeforeRename,
        Point::MarkerSync,
        Point::MarkerLock,
        Point::Reserve,
        Point::CreateHome,
    ] {
        let env = env();
        fail_at(&env.store, point, 0, Some(1));
        let result = env.store.begin_add("Work");
        assert!(result.is_err(), "{point:?}");
        if point == Point::MarkerSync {
            assert!(matches!(
                result,
                Err(BeginError::Failed(FailReason::Io {
                    step: Step::SyncDir,
                    ..
                }))
            ));
        }
        assert!(homes(&env.store).is_empty(), "{point:?}");
        assert!(no_leftovers(&env), "{point:?}");
    }
    for point in [Point::MarkerSync, Point::CreateStaging] {
        let env = env();
        let a = add_account(&env.store, "A", &env.shared);
        fail_at(&env.store, point, 0, Some(1));
        let items = ReauthStore::File {
            items: vec!["auth.json".to_owned()],
        };
        assert!(env.store.begin_reauth(&a, &items).is_err(), "{point:?}");
        assert!(no_leftovers(&env), "{point:?}");
    }
}

/// 인증 항목 두 개를 가진 계정 A.
fn reauth_env() -> (Env, AccountId) {
    let env = env();
    fill_shared(&env.shared);
    let a = add_account(&env.store, "A", &env.shared);
    let home = env.store.home_path(&a);
    std::fs::write(home.join("auth.json"), "OLD-1").unwrap();
    std::fs::create_dir_all(home.join("keys")).unwrap();
    std::fs::write(home.join("keys").join("token"), "OLD-2").unwrap();
    std::fs::write(home.join("history.jsonl"), "keep").unwrap();
    (env, a)
}

fn auth_items() -> ReauthStore {
    ReauthStore::File {
        items: vec!["auth.json".to_owned(), "keys/token".to_owned()],
    }
}

fn stage_new_auth(job: &ReauthJob) {
    std::fs::write(job.staging().join("auth.json"), "NEW-1").unwrap();
    std::fs::create_dir_all(job.staging().join("keys")).unwrap();
    std::fs::write(job.staging().join("keys").join("token"), "NEW-2").unwrap();
}

fn auth_bytes(env: &Env, a: &AccountId) -> (String, String) {
    let home = env.store.home_path(a);
    (
        std::fs::read_to_string(home.join("auth.json")).unwrap(),
        std::fs::read_to_string(home.join("keys").join("token")).unwrap(),
    )
}

fn old() -> (String, String) {
    ("OLD-1".to_owned(), "OLD-2".to_owned())
}

#[test]
fn reauth_cancel_and_login_failure_keep_the_old_auth() {
    let (env, a) = reauth_env();
    let job = env.store.begin_reauth(&a, &auth_items()).unwrap();
    stage_new_auth(&job);
    let staging = job.staging().to_path_buf();
    assert_eq!(
        env.store.finish_reauth(job, LoginOutcome::Cancelled),
        LoginState::Cancelled
    );
    assert_eq!(auth_bytes(&env, &a), old());
    assert!(!staging.exists());

    let job = env.store.begin_reauth(&a, &auth_items()).unwrap();
    stage_new_auth(&job);
    assert_eq!(
        env.store
            .finish_reauth(job, LoginOutcome::Failed(LoginFailure::Timeout)),
        LoginState::Failed(FailReason::LoginFailed(LoginFailure::Timeout))
    );
    assert_eq!(auth_bytes(&env, &a), old());
    assert!(no_leftovers(&env));
}

#[test]
fn reauth_prepare_failure_changes_no_item() {
    let (env, a) = reauth_env();
    let job = env.store.begin_reauth(&a, &auth_items()).unwrap();
    stage_new_auth(&job);
    fail_at(&env.store, Point::PrepareItem, 1, Some(1));
    let state = env.store.finish_reauth(job, LoginOutcome::Success);
    assert!(
        matches!(
            state,
            LoginState::Failed(FailReason::Io {
                step: Step::PrepareTemp,
                ..
            })
        ),
        "{state:?}"
    );
    assert_eq!(auth_bytes(&env, &a), old());
    let home = env.store.home_path(&a);
    assert!(names_in(&home).iter().all(|n| !n.ends_with(".reauth-tmp")));
    assert!(no_leftovers(&env));
}

#[test]
fn reauth_replace_failure_reports_the_partial_result() {
    let (env, a) = reauth_env();
    let job = env.store.begin_reauth(&a, &auth_items()).unwrap();
    stage_new_auth(&job);
    fail_at(&env.store, Point::ReplaceItem, 1, Some(1));
    let state = env.store.finish_reauth(job, LoginOutcome::Success);
    assert_eq!(
        state,
        LoginState::Failed(FailReason::PartialReplace {
            replaced: vec!["auth.json".to_owned()],
            failed: vec!["keys/token".to_owned()],
        })
    );
    assert_eq!(
        auth_bytes(&env, &a),
        ("NEW-1".to_owned(), "OLD-2".to_owned())
    );
    assert!(no_leftovers(&env));
}

#[test]
fn reauth_success_replaces_only_the_auth_items() {
    let (env, a) = reauth_env();
    let job = env.store.begin_reauth(&a, &auth_items()).unwrap();
    stage_new_auth(&job);
    assert_eq!(
        env.store.finish_reauth(job, LoginOutcome::Success),
        LoginState::Done
    );
    assert_eq!(
        auth_bytes(&env, &a),
        ("NEW-1".to_owned(), "NEW-2".to_owned())
    );
    let home = env.store.home_path(&a);
    assert_eq!(
        std::fs::read_to_string(home.join("history.jsonl")).unwrap(),
        "keep"
    );
    assert!(home.join("skills").is_dir());
    assert!(no_leftovers(&env));
}

#[test]
fn reauth_keystore_is_unsupported_and_paths_are_checked_first() {
    let (env, a) = reauth_env();
    assert_eq!(
        env.store.begin_reauth(&a, &ReauthStore::KeyStore).err(),
        Some(FailReason::Unsupported)
    );
    for bad in [
        "../auth.json",
        "/etc/x",
        "C:auth.json",
        "a/./b",
        "auth.json/",
        "",
    ] {
        let store = ReauthStore::File {
            items: vec![bad.to_owned()],
        };
        assert!(
            matches!(
                env.store.begin_reauth(&a, &store),
                Err(FailReason::PathRejected(_))
            ),
            "{bad:?}"
        );
    }
    assert_eq!(
        env.store.begin_reauth(&id(9), &auth_items()).err(),
        Some(FailReason::AccountMissing)
    );
    assert_eq!(auth_bytes(&env, &a), old());
    assert!(no_leftovers(&env));
}

#[cfg(unix)]
#[test]
fn reauth_refuses_links_on_either_side() {
    let (env, a) = reauth_env();
    let home = env.store.home_path(&a);
    let shared_settings = std::fs::read(env.shared.join("settings.json")).unwrap();
    // 스테이징 쪽 원본이 링크.
    let job = env.store.begin_reauth(&a, &auth_items()).unwrap();
    stage_new_auth(&job);
    std::fs::remove_file(job.staging().join("auth.json")).unwrap();
    std::os::unix::fs::symlink(
        env.shared.join("settings.json"),
        job.staging().join("auth.json"),
    )
    .unwrap();
    assert!(matches!(
        env.store.finish_reauth(job, LoginOutcome::Success),
        LoginState::Failed(FailReason::PathRejected(_))
    ));
    // 계정 홈 쪽 상위 폴더가 공유 루트를 가리키는 링크.
    let items = ReauthStore::File {
        items: vec!["skills/token".to_owned()],
    };
    let job = env.store.begin_reauth(&a, &items).unwrap();
    std::fs::create_dir_all(job.staging().join("skills")).unwrap();
    std::fs::write(job.staging().join("skills").join("token"), "NEW").unwrap();
    assert!(matches!(
        env.store.finish_reauth(job, LoginOutcome::Success),
        LoginState::Failed(FailReason::PathRejected(_))
    ));
    assert!(!env.shared.join("skills").join("token").exists());
    // 대상이 링크.
    let items = ReauthStore::File {
        items: vec!["settings.json".to_owned()],
    };
    let job = env.store.begin_reauth(&a, &items).unwrap();
    std::fs::write(job.staging().join("settings.json"), "NEW").unwrap();
    assert!(matches!(
        env.store.finish_reauth(job, LoginOutcome::Success),
        LoginState::Failed(FailReason::PathRejected(_))
    ));
    assert_eq!(
        std::fs::read(env.shared.join("settings.json")).unwrap(),
        shared_settings
    );
    assert!(home.join("settings.json").is_symlink());
    assert_eq!(auth_bytes(&env, &a), old());
    assert!(no_leftovers(&env));
}

#[test]
fn login_jobs_only_finish_once() {
    let mut jobs = LoginJobs::new();
    let job = JobId::parse(&"1".repeat(32)).unwrap();
    jobs.start(
        job.clone(),
        LoginKind::Add {
            name: "Work".to_owned(),
        },
    )
    .unwrap();
    assert_eq!(
        jobs.finish(&job, LoginState::SigningIn),
        Err(TransitionError::NotTerminal)
    );
    jobs.request_cancel(&job).unwrap();
    assert!(jobs.get(&job).unwrap().cancel_requested);
    jobs.finish(&job, LoginState::Cancelled).unwrap();
    assert_eq!(
        jobs.finish(&job, LoginState::Done),
        Err(TransitionError::AlreadyFinished)
    );
    assert_eq!(
        jobs.request_cancel(&job),
        Err(TransitionError::AlreadyFinished)
    );
    assert_eq!(jobs.get(&job).unwrap().state, LoginState::Cancelled);
}

#[test]
fn the_new_home_is_prepared_under_one_home_lock() {
    let env = env();
    fill_shared(&env.shared);
    let job = env.store.begin_add("Work").unwrap();
    let id = job.id().clone();
    let (reached, resume) = pause(&env.store, Point::BeforePrepare);
    let order = Arc::new(Mutex::new(Vec::new()));
    let other = env.other();
    let (store, shared) = (&env.store, &env.shared);
    std::thread::scope(|scope| {
        let log = Arc::clone(&order);
        let h1 = scope.spawn(move || {
            let mut prepare = |_: &Path, _: &ShareReport| -> std::io::Result<()> {
                log.lock().unwrap().push("prepare");
                Ok(())
            };
            store.finish_add(
                job,
                LoginOutcome::Success,
                shared,
                &spec(),
                &mut prepare,
                &mut ok_discard,
            )
        });
        reached.recv().unwrap();
        let log = Arc::clone(&order);
        let other = &other;
        let h2 = scope.spawn(move || {
            let result = other.ensure_shared_home(&id, shared, &spec());
            log.lock().unwrap().push("ensure");
            result
        });
        std::thread::sleep(Duration::from_millis(300));
        assert!(!h2.is_finished());
        resume.send(()).unwrap();
        assert!(matches!(h1.join().unwrap(), AddEnd::Done(_)));
        assert!(h2.join().unwrap().is_ok());
    });
    assert_eq!(*order.lock().unwrap(), vec!["prepare", "ensure"]);
}

#[test]
fn a_check_waiting_on_a_reclaim_finds_no_home() {
    let env = env();
    fill_shared(&env.shared);
    let job = env.store.begin_add("Work").unwrap();
    let (id, home) = (job.id().clone(), job.home().to_path_buf());
    let (reached, resume) = pause(&env.store, Point::InReclaim);
    let other = env.other();
    std::thread::scope(|scope| {
        let h1 = scope.spawn(|| {
            env.store.finish_add(
                job,
                LoginOutcome::Cancelled,
                &env.shared,
                &spec(),
                &mut ok_prepare,
                &mut ok_discard,
            )
        });
        reached.recv().unwrap();
        let h2 = scope.spawn(|| other.ensure_shared_home(&id, &env.shared, &spec()));
        std::thread::sleep(Duration::from_millis(300));
        assert!(!h2.is_finished());
        resume.send(()).unwrap();
        assert_eq!(h1.join().unwrap(), AddEnd::Cancelled);
        assert_eq!(h2.join().unwrap(), Err(ShareError::HomeMissing));
    });
    assert!(!home.exists());
}

#[test]
fn items_made_by_the_login_are_adopted_or_reported() {
    let env = env();
    fill_shared(&env.shared);
    let spec = ShareSpec {
        separate: vec![".credentials.json".to_owned()],
        file_links: vec!["settings.json".to_owned()],
        ensure_dirs: vec!["x".to_owned()],
    };
    let job = env.store.begin_add("Work").unwrap();
    let home = job.home().to_path_buf();
    // 로그인이 만든 항목(흉내).
    std::fs::create_dir_all(home.join("x")).unwrap();
    std::fs::write(home.join("x").join("f"), "from login").unwrap();
    std::fs::create_dir_all(home.join("skills")).unwrap();
    std::fs::write(home.join("skills").join("own.md"), "own").unwrap();
    std::fs::write(home.join(".credentials.json"), "AUTH").unwrap();
    let end = env.store.finish_add(
        job,
        LoginOutcome::Success,
        &env.shared,
        &spec,
        &mut ok_prepare,
        &mut ok_discard,
    );
    let AddEnd::Done(done) = end else {
        panic!("expected Done, got {end:?}");
    };
    assert_eq!(done.share.state_of("x"), Some(&ShareState::Adopted));
    assert_eq!(
        std::fs::read_to_string(env.shared.join("x").join("f")).unwrap(),
        "from login"
    );
    assert_eq!(
        std::fs::read_link(home.join("x")).unwrap(),
        env.shared.join("x")
    );
    assert_eq!(done.share.state_of("skills"), Some(&ShareState::Conflict));
    assert_eq!(
        std::fs::read_to_string(home.join("skills").join("own.md")).unwrap(),
        "own"
    );
    assert!(!env.shared.join("skills").join("own.md").exists());
    assert_eq!(
        std::fs::read_to_string(home.join(".credentials.json")).unwrap(),
        "AUTH"
    );
    // 이미 있는 계정은 옮기지 않고 보고만 한다.
    std::fs::create_dir_all(home.join("y")).unwrap();
    let spec_y = ShareSpec {
        ensure_dirs: vec!["y".to_owned()],
        ..spec
    };
    let ready = env
        .store
        .ensure_shared_home(&done.id, &env.shared, &spec_y)
        .unwrap();
    assert_eq!(ready.report.state_of("y"), Some(&ShareState::Conflict));
    assert!(!env.shared.join("y").exists());
}

#[test]
fn failures_never_carry_auth_contents() {
    let (env, a) = reauth_env();
    let home = env.store.home_path(&a);
    std::fs::write(home.join("auth.json"), "SECRET-TOKEN-XYZ").unwrap();
    let mut outputs = Vec::new();
    let job = env.store.begin_reauth(&a, &auth_items()).unwrap();
    std::fs::write(job.staging().join("auth.json"), "SECRET-TOKEN-XYZ").unwrap();
    std::fs::create_dir_all(job.staging().join("keys")).unwrap();
    std::fs::write(job.staging().join("keys").join("token"), "SECRET-TOKEN-XYZ").unwrap();
    fail_at(&env.store, Point::ReplaceItem, 1, Some(1));
    outputs.push(format!(
        "{:?}",
        env.store.finish_reauth(job, LoginOutcome::Success)
    ));
    let job = env.store.begin_reauth(&a, &auth_items()).unwrap();
    fail_at(&env.store, Point::PrepareItem, 0, Some(1));
    std::fs::write(job.staging().join("auth.json"), "SECRET-TOKEN-XYZ").unwrap();
    std::fs::create_dir_all(job.staging().join("keys")).unwrap();
    std::fs::write(job.staging().join("keys").join("token"), "SECRET-TOKEN-XYZ").unwrap();
    outputs.push(format!(
        "{:?}",
        env.store.finish_reauth(job, LoginOutcome::Success)
    ));
    outputs.push(format!("{:?}", env.store.list(None)));
    outputs.push(String::from_utf8(meta_bytes(&env.store).unwrap()).unwrap());
    for out in outputs {
        assert!(!out.contains("SECRET-TOKEN-XYZ"), "{out}");
    }
}

#[test]
fn a_folder_made_in_the_root_while_adopting_is_kept() {
    let env = env();
    let spec = ShareSpec {
        separate: vec![".credentials.json".to_owned()],
        file_links: Vec::new(),
        ensure_dirs: vec!["x".to_owned()],
    };
    let job = env.store.begin_add("Work").unwrap();
    let home = job.home().to_path_buf();
    // 로그인이 만든 폴더(흉내).
    std::fs::create_dir_all(home.join("x")).unwrap();
    std::fs::write(home.join("x").join("f"), "from login").unwrap();
    let (reached, resume) = pause(&env.store, Point::BeforeAdopt);
    let end = std::thread::scope(|scope| {
        let handle = scope.spawn(|| {
            env.store.finish_add(
                job,
                LoginOutcome::Success,
                &env.shared,
                &spec,
                &mut ok_prepare,
                &mut ok_discard,
            )
        });
        reached.recv().unwrap();
        // 다른 실행이 그 사이 공유 루트에 빈 폴더를 만든다.
        std::fs::create_dir(env.shared.join("x")).unwrap();
        resume.send(()).unwrap();
        handle.join().unwrap()
    });
    let AddEnd::Done(done) = end else {
        panic!("expected Done, got {end:?}");
    };
    assert_eq!(done.share.state_of("x"), Some(&ShareState::Conflict));
    assert!(names_in(&env.shared.join("x")).is_empty());
    assert!(
        std::fs::symlink_metadata(home.join("x")).is_ok_and(|m| m.is_dir()),
        "the login's folder stays in the home"
    );
    assert_eq!(
        std::fs::read_to_string(home.join("x").join("f")).unwrap(),
        "from login"
    );
}

#[test]
fn a_prepare_error_carries_no_callback_text() {
    let env = env();
    let mut outputs = Vec::new();
    for err in [
        std::io::Error::other("CLI said SECRET-TOKEN-XYZ"),
        std::io::Error::new(std::io::ErrorKind::PermissionDenied, "SECRET-TOKEN-XYZ"),
    ] {
        let job = env.store.begin_add("Work").unwrap();
        let mut slot = Some(err);
        let mut prepare =
            |_: &Path, _: &ShareReport| -> std::io::Result<()> { Err(slot.take().unwrap()) };
        let end = env.store.finish_add(
            job,
            LoginOutcome::Success,
            &env.shared,
            &spec(),
            &mut prepare,
            &mut ok_discard,
        );
        assert!(
            matches!(
                &end,
                AddEnd::Failed(FailReason::Io {
                    step: Step::Prepare,
                    ..
                })
            ),
            "{end:?}"
        );
        outputs.push(format!("{end:?}"));
    }
    // OS 오류 번호는 그 번호의 OS 메시지로 남는다.
    let job = env.store.begin_add("Work").unwrap();
    let os = std::io::Error::from_raw_os_error(13);
    let expected = os.to_string();
    let mut slot = Some(os);
    let mut prepare =
        |_: &Path, _: &ShareReport| -> std::io::Result<()> { Err(slot.take().unwrap()) };
    let end = env.store.finish_add(
        job,
        LoginOutcome::Success,
        &env.shared,
        &spec(),
        &mut prepare,
        &mut ok_discard,
    );
    let AddEnd::Failed(FailReason::Io { message, .. }) = &end else {
        panic!("expected Io, got {end:?}");
    };
    assert_eq!(*message, expected);
    for out in outputs {
        assert!(!out.contains("SECRET-TOKEN-XYZ"), "{out}");
    }
    assert!(env.store.list(None).unwrap().rows.is_empty());
}

#[test]
fn an_add_too_large_to_read_back_fails_and_keeps_the_list() {
    let env = env();
    add_account(&env.store, "Work", &env.shared);
    let before = meta_bytes(&env.store);
    let big = "x".repeat(8 * 1024 * 1024);
    let job = env.store.begin_add(&big).unwrap();
    let home = job.home().to_path_buf();
    let end = finish_ok(&env.store, job, &env.shared);
    assert!(
        matches!(
            &end,
            AddEnd::Failed(FailReason::Io {
                step: Step::WriteMeta,
                ..
            })
        ),
        "{end:?}"
    );
    assert!(!home.exists());
    assert_eq!(meta_bytes(&env.store), before);
    assert_eq!(env.store.list(None).unwrap().rows.len(), 1);
    assert!(no_leftovers(&env));
}

#[test]
fn a_reauth_prepare_failure_removes_the_folders_it_made() {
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
    // 첫 항목은 상위 폴더를 만들어 준비하고, 둘째 항목에서 실패한다.
    fail_at(&env.store, Point::PrepareItem, 1, Some(1));
    let state = env.store.finish_reauth(job, LoginOutcome::Success);
    assert!(
        matches!(
            &state,
            LoginState::Failed(FailReason::Io {
                step: Step::PrepareTemp,
                ..
            })
        ),
        "{state:?}"
    );
    assert!(std::fs::symlink_metadata(home.join("deep")).is_err());
    assert_eq!(
        std::fs::read_to_string(home.join("auth.json")).unwrap(),
        "OLD-1"
    );
}

#[test]
fn a_share_check_waits_for_a_reauth_and_never_takes_its_auth() {
    let env = env();
    let a = add_account(&env.store, "A", &env.shared);
    let home = env.store.home_path(&a);
    let items = ReauthStore::File {
        items: vec!["keys/token".to_owned()],
    };
    let job = env.store.begin_reauth(&a, &items).unwrap();
    std::fs::create_dir_all(job.staging().join("keys")).unwrap();
    std::fs::write(job.staging().join("keys").join("token"), "NEW").unwrap();
    // 공유 점검이 `keys`를 공유 루트에 만들어 링크하려 한다.
    let keys_shared = ShareSpec {
        ensure_dirs: vec!["keys".to_owned()],
        ..spec()
    };
    let (reached, resume) = pause(&env.store, Point::AfterReauthCheck);
    let other = env.other();
    std::thread::scope(|scope| {
        let h1 = scope.spawn(|| env.store.finish_reauth(job, LoginOutcome::Success));
        reached.recv().unwrap();
        let h2 = scope.spawn(|| other.ensure_shared_home(&a, &env.shared, &keys_shared));
        std::thread::sleep(Duration::from_millis(300));
        let waited = !h2.is_finished();
        // 단언 전에 재개한다(실패해도 멈춘 작업이 풀려 시험이 끝난다).
        resume.send(()).unwrap();
        assert!(waited, "the share check must wait for the reauth");
        assert_eq!(h1.join().unwrap(), LoginState::Done);
        let ready = h2.join().unwrap().unwrap();
        assert_eq!(ready.report.state_of("keys"), Some(&ShareState::Conflict));
    });
    assert_eq!(
        std::fs::read_to_string(home.join("keys").join("token")).unwrap(),
        "NEW"
    );
    assert!(
        std::fs::symlink_metadata(env.shared.join("keys").join("token")).is_err(),
        "the new auth must not land in the shared root"
    );
}

#[cfg(unix)]
#[test]
fn a_read_only_auth_file_is_still_replaced() {
    let (env, a) = reauth_env();
    if !permissions_enforced(env.dir.path()) {
        return;
    }
    let job = env.store.begin_reauth(&a, &auth_items()).unwrap();
    stage_new_auth(&job);
    chmod(&job.staging().join("auth.json"), 0o400);
    chmod(&job.staging().join("keys").join("token"), 0o400);
    assert_eq!(
        env.store.finish_reauth(job, LoginOutcome::Success),
        LoginState::Done
    );
    assert_eq!(
        auth_bytes(&env, &a),
        ("NEW-1".to_owned(), "NEW-2".to_owned())
    );
}
