//! 메타데이터 저장·목록·기본 선택·삭제·잠금 시험.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::faults::Point;
use super::fsio::{self, TryLock};
use super::tests_support::*;
use super::*;

#[test]
fn empty_store_lists_system_default() {
    let env = env();
    let list = env.store.list(None).unwrap();
    assert_eq!(list.default, DefaultAccount::SystemDefault);
    assert!(list.rows.is_empty());
}

#[test]
fn list_fills_status_from_callback_and_unknown_without_one() {
    let env = env();
    let a = id(1);
    seed(&env.store, &[(&a, "Work")], None);
    let list = env.store.list(None).unwrap();
    assert_eq!(list.rows[0].status, AccountStatus::Unknown);
    let status = |_: &AccountId, home: &Path| {
        if home.is_dir() {
            AccountStatus::Ready
        } else {
            AccountStatus::Unreadable
        }
    };
    let list = env.store.list(Some(&status)).unwrap();
    assert_eq!(list.rows[0].name, "Work");
    assert_eq!(list.rows[0].status, AccountStatus::Ready);
}

#[test]
fn set_default_accepts_rows_and_rejects_missing_ids() {
    let env = env();
    let a = id(1);
    seed(&env.store, &[(&a, "Work")], None);
    assert_eq!(
        env.store.set_default(DefaultAccount::Account(id(9))),
        Err(StoreError::AccountMissing)
    );
    env.store
        .set_default(DefaultAccount::Account(a.clone()))
        .unwrap();
    assert_eq!(
        env.store.list(None).unwrap().default,
        DefaultAccount::Account(a)
    );
    env.store
        .set_default(DefaultAccount::SystemDefault)
        .unwrap();
    assert_eq!(
        env.store.list(None).unwrap().default,
        DefaultAccount::SystemDefault
    );
}

#[test]
fn set_default_reports_an_unknown_write_outcome() {
    let env = env();
    let a = id(1);
    seed(&env.store, &[(&a, "Work")], None);
    fail_at(&env.store, Point::MetaSync, 0, Some(1));
    assert!(matches!(
        env.store.set_default(DefaultAccount::Account(a)),
        Err(StoreError::WriteUnknown { .. })
    ));
}

#[test]
fn delete_default_is_blocked() {
    let env = env();
    let a = id(1);
    seed(&env.store, &[(&a, "Work")], Some(&a));
    let before = meta_bytes(&env.store);
    assert_eq!(
        env.store.delete(&a, &mut ok_discard),
        Err(DeleteError::DefaultBlocked)
    );
    assert_eq!(meta_bytes(&env.store), before);
    assert!(env.store.home_path(&a).is_dir());
}

#[test]
fn delete_missing_id_is_missing() {
    let env = env();
    let a = id(1);
    seed(&env.store, &[(&a, "Work")], None);
    let before = meta_bytes(&env.store);
    assert_eq!(
        env.store.delete(&id(2), &mut ok_discard),
        Err(DeleteError::Missing)
    );
    assert_eq!(meta_bytes(&env.store), before);
}

#[test]
fn delete_removes_row_then_home_after_discard() {
    let env = env();
    let (a, b) = (id(1), id(2));
    seed(&env.store, &[(&a, "Work"), (&b, "Home")], None);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&calls);
    let mut discard = move |home: &Path| -> Result<(), DiscardError> {
        seen.lock().unwrap().push(home.is_dir());
        Ok(())
    };
    let deleted = env.store.delete(&a, &mut discard).unwrap();
    assert_eq!(deleted.cleanup, Cleanup::Complete);
    assert_eq!(
        *calls.lock().unwrap(),
        vec![true],
        "discard runs before the home goes"
    );
    assert!(!env.store.home_path(&a).exists());
    let list = env.store.list(None).unwrap();
    assert_eq!(list.rows.len(), 1);
    assert_eq!(list.rows[0].id, b);
    // 홈 잠금 파일은 남는다.
    assert!(
        env.root()
            .join(".home-locks")
            .join(format!("{a}.lock"))
            .exists()
    );
}

#[test]
fn delete_cleanup_failures_are_pending_not_errors() {
    let env = env();
    let (a, b) = (id(1), id(2));
    seed(&env.store, &[(&a, "Work"), (&b, "Home")], None);
    let mut failing = |_: &Path| -> Result<(), DiscardError> {
        Err(DiscardError {
            kind: std::io::ErrorKind::ResourceBusy,
        })
    };
    let deleted = env.store.delete(&a, &mut failing).unwrap();
    assert!(matches!(
        deleted.cleanup,
        Cleanup::Pending {
            reason: CleanupReason::Discard,
            ..
        }
    ));
    assert!(env.store.home_path(&a).is_dir());
    fail_at(&env.store, Point::RemoveHome, 0, Some(1));
    let deleted = env.store.delete(&b, &mut ok_discard).unwrap();
    assert!(matches!(
        deleted.cleanup,
        Cleanup::Pending {
            reason: CleanupReason::RemoveDir,
            ..
        }
    ));
    assert!(env.store.list(None).unwrap().rows.is_empty());
}

#[test]
fn delete_keeps_home_when_the_row_removal_is_not_durable() {
    let env = env();
    let (a, b) = (id(1), id(2));
    seed(&env.store, &[(&a, "Work"), (&b, "Home")], None);
    fail_at(&env.store, Point::MetaSync, 0, Some(1));
    fail_at(&env.store, Point::MetaSyncRetry, 0, Some(1));
    assert!(matches!(
        env.store.delete(&a, &mut ok_discard),
        Err(DeleteError::OutcomeUnknown { .. })
    ));
    assert!(env.store.home_path(&a).is_dir());
    let list = env.store.list(None).unwrap();
    assert!(list.rows.iter().all(|row| row.id != a));
    // 재시도 동기화가 되면 홈을 지운다.
    fail_at(&env.store, Point::MetaSync, 0, Some(1));
    assert_eq!(
        env.store.delete(&b, &mut ok_discard).unwrap().cleanup,
        Cleanup::Complete
    );
}

#[test]
fn delete_not_replaced_changes_nothing() {
    let env = env();
    let (a, b) = (id(1), id(2));
    seed(&env.store, &[(&a, "Work"), (&b, "Home")], None);
    let before = meta_bytes(&env.store);
    fail_at(&env.store, Point::MetaBeforeRename, 0, Some(1));
    assert!(matches!(
        env.store.delete(&a, &mut ok_discard),
        Err(DeleteError::Store(StoreError::NotReplaced { .. }))
    ));
    assert_eq!(meta_bytes(&env.store), before);
    assert!(env.store.home_path(&a).is_dir());
}

#[test]
fn delete_waits_for_the_home_lock() {
    let env = env();
    let (a, b) = (id(1), id(2));
    seed(&env.store, &[(&a, "Work"), (&b, "Home")], None);
    let guard = env.store.lock_home(&a).unwrap();
    let other = env.other();
    let a2 = a.clone();
    let worker = std::thread::spawn(move || other.delete(&a2, &mut ok_discard));
    std::thread::sleep(Duration::from_millis(300));
    assert!(!worker.is_finished(), "delete must wait for the home lock");
    assert!(env.store.home_path(&a).is_dir());
    drop(guard);
    assert_eq!(worker.join().unwrap().unwrap().cleanup, Cleanup::Complete);
    assert!(!env.store.home_path(&a).exists());
}

#[test]
fn store_lock_handles_block_each_other() {
    let env = env();
    let held = env.store.lock_store().unwrap();
    let path = env.root().join(".lock");
    let other = std::thread::spawn(move || matches!(fsio::try_lock_existing(&path), TryLock::Busy));
    assert!(other.join().unwrap());
    drop(held);
    assert!(matches!(
        fsio::try_lock_existing(&env.root().join(".lock")),
        TryLock::Locked(_)
    ));
}

fn write_meta(env: &Env, value: serde_json::Value) {
    std::fs::create_dir_all(env.root()).unwrap();
    std::fs::write(env.root().join("accounts.json"), value.to_string()).unwrap();
}

#[test]
fn corrupt_metadata_is_never_read_or_overwritten() {
    let a = id(1);
    let cases = [
        (
            serde_json::json!({"version":1,"default":"system","accounts":[{"id":a.as_str(),"name":"A"},{"id":a.as_str(),"name":"B"}]}),
            CorruptRule::DuplicateId,
        ),
        (
            serde_json::json!({"version":1,"default":"system","accounts":[{"id":a.as_str(),"name":"Work"},{"id":id(2).as_str(),"name":"work"}]}),
            CorruptRule::DuplicateName,
        ),
        (
            serde_json::json!({"version":1,"default":"system","accounts":[{"id":"../x","name":"A"}]}),
            CorruptRule::BadId,
        ),
        (
            serde_json::json!({"version":1,"default":id(5).as_str(),"accounts":[{"id":a.as_str(),"name":"A"}]}),
            CorruptRule::UnknownDefault,
        ),
        (
            serde_json::json!({"version":1,"default":"system","accounts":[{"id":a.as_str(),"name":" A "}]}),
            CorruptRule::NameNotNormalized,
        ),
        (
            serde_json::json!({"version":2,"default":"system","accounts":[]}),
            CorruptRule::Version,
        ),
        (
            serde_json::json!({"version":1,"default":"system","accounts":[],"token":"x"}),
            CorruptRule::Format,
        ),
    ];
    for (value, rule) in cases {
        let env = env();
        write_meta(&env, value);
        std::fs::create_dir_all(env.store.home_path(&a)).unwrap();
        let before = meta_bytes(&env.store);
        assert_eq!(
            env.store.list(None),
            Err(StoreError::Corrupt { rule }),
            "{rule:?}"
        );
        assert!(
            env.store
                .set_default(DefaultAccount::SystemDefault)
                .is_err()
        );
        assert!(env.store.delete(&a, &mut ok_discard).is_err());
        assert!(env.store.begin_add("New").is_err());
        assert_eq!(meta_bytes(&env.store), before, "{rule:?}");
        assert!(env.store.home_path(&a).is_dir());
    }
}

#[test]
fn metadata_holds_only_ids_names_and_the_default() {
    let env = env();
    let a = id(1);
    seed(&env.store, &[(&a, "Work")], None);
    env.store
        .set_default(DefaultAccount::Account(a.clone()))
        .unwrap();
    let value: serde_json::Value =
        serde_json::from_slice(&meta_bytes(&env.store).unwrap()).unwrap();
    let sorted = |v: &serde_json::Value| {
        let mut keys: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        keys
    };
    assert_eq!(sorted(&value), ["accounts", "default", "version"]);
    for row in value["accounts"].as_array().unwrap() {
        assert_eq!(sorted(row), ["id", "name"]);
    }
    assert_eq!(value["default"], a.as_str());
}

#[test]
fn account_arg_round_trips_and_resolves_names() {
    assert_eq!(AccountArg::parse("system"), Some(AccountArg::SystemDefault));
    assert_eq!(AccountArg::SystemDefault.as_arg(), SYSTEM_DEFAULT_ARG);
    let a = id(1);
    let arg = AccountArg::parse(a.as_str()).unwrap();
    assert_eq!(arg, AccountArg::Id(a.clone()));
    assert_eq!(arg.as_arg(), a.as_str());
    for bad in ["", "SYSTEM", "../x", &"A".repeat(32), &"a".repeat(31)] {
        assert_eq!(AccountArg::parse(bad), None, "{bad}");
    }
    let list = AccountList {
        default: DefaultAccount::SystemDefault,
        rows: vec![AccountRow {
            id: a.clone(),
            name: "Work".to_owned(),
            status: AccountStatus::Ready,
        }],
    };
    assert_eq!(
        AccountRef::resolve(&arg, &list),
        Some(AccountRef::Account {
            id: a,
            name: "Work".to_owned()
        })
    );
    assert_eq!(
        AccountRef::resolve(&AccountArg::SystemDefault, &list),
        Some(AccountRef::SystemDefault)
    );
    assert_eq!(AccountRef::resolve(&AccountArg::Id(id(2)), &list), None);
}

#[test]
fn names_are_normalized_and_keyed_case_insensitively() {
    assert_eq!(
        normalize_name("  My\tWork \n Account "),
        Ok(("My Work Account".to_owned(), "my work account".to_owned()))
    );
    assert_eq!(normalize_name(" \t\u{7}"), Err(AddError::NameEmpty));
    assert_eq!(normalize_name("").unwrap_err(), AddError::NameEmpty);
}

#[cfg(unix)]
#[test]
fn store_files_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let env = env();
    let a = id(1);
    seed(&env.store, &[(&a, "Work")], None);
    // 이미 있던 뿌리도 0700으로 맞춘다.
    chmod(env.root(), 0o755);
    env.store
        .set_default(DefaultAccount::SystemDefault)
        .unwrap();
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(env.root()), 0o700);
    assert_eq!(mode(&env.root().join("accounts.json")), 0o600);
    let _guard = env.store.lock_home(&a).unwrap();
    assert_eq!(mode(&env.root().join(".home-locks")), 0o700);
}

#[cfg(unix)]
#[test]
fn delete_does_not_follow_links_into_the_shared_root() {
    let env = env();
    let (a, b) = (id(1), id(2));
    seed(&env.store, &[(&a, "Work"), (&b, "Home")], None);
    fill_shared(&env.shared);
    let home = env.store.home_path(&a);
    std::os::unix::fs::symlink(env.shared.join("skills"), home.join("skills")).unwrap();
    std::os::unix::fs::symlink(env.shared.join("settings.json"), home.join("settings.json"))
        .unwrap();
    env.store.delete(&a, &mut ok_discard).unwrap();
    assert!(!home.exists());
    assert_eq!(
        std::fs::read_to_string(env.shared.join("skills").join("a.md")).unwrap(),
        "skill a"
    );
    assert_eq!(
        std::fs::read_to_string(env.shared.join("settings.json")).unwrap(),
        "{\"hooks\":{}}"
    );
}

#[cfg(unix)]
#[test]
fn a_store_root_that_is_a_link_is_refused_and_its_target_untouched() {
    use std::os::unix::fs::PermissionsExt;
    let env = env();
    let target = env.dir.path().join("user-folder");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join("keep.txt"), "user").unwrap();
    chmod(&target, 0o755);
    std::fs::create_dir_all(env.root().parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&target, env.root()).unwrap();
    assert!(matches!(
        env.store.list(None),
        Err(StoreError::Io {
            step: Step::CreateDir,
            ..
        })
    ));
    assert!(env.store.lock_home(&id(1)).is_err());
    let mode = std::fs::metadata(&target).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o755);
    assert_eq!(
        std::fs::read_to_string(target.join("keep.txt")).unwrap(),
        "user"
    );
    assert_eq!(std::fs::read_dir(&target).unwrap().count(), 1);
}

#[test]
fn metadata_over_the_read_limit_is_not_written() {
    let env = env();
    let a = id(1);
    seed(&env.store, &[(&a, "Work")], None);
    let before = meta_bytes(&env.store);
    let lock = env.store.lock_store().unwrap();
    let mut meta = env.store.read_meta(&lock).unwrap();
    let limit = usize::try_from(fsio::MAX_READ).unwrap();
    meta.rows.push((id(2), "x".repeat(limit)));
    assert!(matches!(
        env.store.write_meta(&lock, &meta),
        fsio::Written::NotReplaced(_)
    ));
    drop(lock);
    assert_eq!(meta_bytes(&env.store), before);
    assert_eq!(env.store.list(None).unwrap().rows.len(), 1);
}
