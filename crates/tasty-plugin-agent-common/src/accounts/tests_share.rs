//! 공유 홈 구성과 경로 검사 시험.

use std::path::Path;
use std::sync::Barrier;

use super::faults::Point;
use super::tests_support::*;
use super::*;

fn link_target(path: &Path) -> std::path::PathBuf {
    std::fs::read_link(path).unwrap()
}

fn is_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

#[test]
fn shared_items_link_to_the_root_and_only_separate_items_stay_local() {
    let env = env();
    fill_shared(&env.shared);
    std::fs::write(env.shared.join(".credentials.json"), "ROOT-AUTH").unwrap();
    let (a, b) = (id(1), id(2));
    seed(&env.store, &[(&a, "A"), (&b, "B")], None);
    std::fs::write(env.store.home_path(&a).join(".credentials.json"), "A-AUTH").unwrap();
    let ready = env
        .store
        .ensure_shared_home(&a, &env.shared, &spec())
        .unwrap();
    env.store
        .ensure_shared_home(&b, &env.shared, &spec())
        .unwrap();
    let home_a = env.store.home_path(&a);
    for name in ["skills", "settings.json", "projects"] {
        assert!(is_link(&home_a.join(name)), "{name} must be a link");
        assert_eq!(link_target(&home_a.join(name)), env.shared.join(name));
        assert_eq!(ready.report.state_of(name), Some(&ShareState::Linked));
    }
    assert!(
        env.shared.join("projects").is_dir(),
        "ensure_dirs are made in the root"
    );
    let auth = home_a.join(".credentials.json");
    assert!(!is_link(&auth));
    assert_eq!(std::fs::read_to_string(&auth).unwrap(), "A-AUTH");
    assert_eq!(ready.report.state_of(".credentials.json"), None);
    // 공유 루트에 새로 넣은 스킬이 두 홈에서 보인다.
    std::fs::write(env.shared.join("skills").join("new.md"), "fresh").unwrap();
    for home in [env.store.home_path(&a), env.store.home_path(&b)] {
        assert_eq!(
            std::fs::read_to_string(home.join("skills").join("new.md")).unwrap(),
            "fresh"
        );
    }
    // 다시 부르면 그대로다.
    let again = env
        .store
        .ensure_shared_home(&a, &env.shared, &spec())
        .unwrap();
    assert_eq!(again.report.state_of("skills"), Some(&ShareState::Ok));
}

#[test]
fn real_files_in_link_places_are_kept_and_reported() {
    let env = env();
    fill_shared(&env.shared);
    let a = id(1);
    seed(&env.store, &[(&a, "A")], None);
    let home = env.store.home_path(&a);
    std::fs::create_dir_all(home.join("skills")).unwrap();
    std::fs::write(home.join("skills").join("mine.md"), "mine").unwrap();
    std::fs::write(home.join("settings.json"), "local settings").unwrap();
    let ready = env
        .store
        .ensure_shared_home(&a, &env.shared, &spec())
        .unwrap();
    assert_eq!(ready.report.state_of("skills"), Some(&ShareState::Conflict));
    assert_eq!(
        ready.report.state_of("settings.json"),
        Some(&ShareState::Conflict)
    );
    assert_eq!(
        std::fs::read_to_string(home.join("skills").join("mine.md")).unwrap(),
        "mine"
    );
    assert_eq!(
        std::fs::read_to_string(home.join("settings.json")).unwrap(),
        "local settings"
    );
    assert_eq!(
        std::fs::read_to_string(env.shared.join("skills").join("a.md")).unwrap(),
        "skill a"
    );
}

#[test]
fn files_without_permission_are_not_shared_or_copied() {
    let env = env();
    fill_shared(&env.shared);
    std::fs::write(env.shared.join("notes.txt"), "n").unwrap();
    let a = id(1);
    seed(&env.store, &[(&a, "A")], None);
    let ready = env
        .store
        .ensure_shared_home(&a, &env.shared, &spec())
        .unwrap();
    assert_eq!(
        ready.report.state_of("notes.txt"),
        Some(&ShareState::Unshared {
            reason: UnsharedReason::FileNotAllowed
        })
    );
    assert!(!env.store.home_path(&a).join("notes.txt").exists());
}

#[cfg(unix)]
#[test]
fn links_to_an_old_root_are_repaired() {
    let env = env();
    fill_shared(&env.shared);
    let old_root = env.dir.path().join("old-root");
    std::fs::create_dir_all(old_root.join("skills")).unwrap();
    let a = id(1);
    seed(&env.store, &[(&a, "A")], None);
    let home = env.store.home_path(&a);
    std::os::unix::fs::symlink(old_root.join("skills"), home.join("skills")).unwrap();
    // 새 링크 만들기가 실패하면 이전 링크가 그대로다.
    fail_at(&env.store, Point::RepairCreate, 0, Some(1));
    let ready = env
        .store
        .ensure_shared_home(&a, &env.shared, &spec())
        .unwrap();
    assert!(matches!(
        ready.report.state_of("skills"),
        Some(ShareState::RepairFailed { old_target, .. }) if *old_target == old_root.join("skills")
    ));
    assert_eq!(link_target(&home.join("skills")), old_root.join("skills"));
    let ready = env
        .store
        .ensure_shared_home(&a, &env.shared, &spec())
        .unwrap();
    assert_eq!(ready.report.state_of("skills"), Some(&ShareState::Repaired));
    assert_eq!(link_target(&home.join("skills")), env.shared.join("skills"));
    assert!(
        old_root.join("skills").is_dir(),
        "the old target is untouched"
    );
}

#[cfg(unix)]
#[test]
fn links_to_missing_root_items_are_reported_as_orphans() {
    let env = env();
    fill_shared(&env.shared);
    let a = id(1);
    seed(&env.store, &[(&a, "A")], None);
    let home = env.store.home_path(&a);
    std::os::unix::fs::symlink(env.shared.join("gone"), home.join("gone")).unwrap();
    let ready = env
        .store
        .ensure_shared_home(&a, &env.shared, &spec())
        .unwrap();
    assert!(matches!(
        ready.report.state_of("gone"),
        Some(ShareState::Orphan { .. })
    ));
    assert!(is_link(&home.join("gone")));
}

#[cfg(unix)]
#[test]
fn a_link_in_a_separate_place_blocks_the_run() {
    let env = env();
    fill_shared(&env.shared);
    std::fs::write(env.shared.join(".credentials.json"), "ROOT-AUTH").unwrap();
    let a = id(1);
    seed(&env.store, &[(&a, "A")], None);
    let home = env.store.home_path(&a);
    std::os::unix::fs::symlink(
        env.shared.join(".credentials.json"),
        home.join(".credentials.json"),
    )
    .unwrap();
    let result = env.store.ensure_shared_home(&a, &env.shared, &spec());
    let Err(ShareError::Blocked { report }) = result else {
        panic!("expected Blocked, got {result:?}");
    };
    assert!(matches!(
        report.state_of(".credentials.json"),
        Some(ShareState::SeparateLinked { .. })
    ));
    assert!(is_link(&home.join(".credentials.json")));
    assert_eq!(
        std::fs::read_to_string(env.shared.join(".credentials.json")).unwrap(),
        "ROOT-AUTH"
    );
}

#[test]
fn case_aliases_of_separate_items_are_not_linked() {
    let env = env();
    fill_shared(&env.shared);
    std::fs::write(env.shared.join("Auth.json"), "ROOT").unwrap();
    let a = id(1);
    seed(&env.store, &[(&a, "A")], None);
    let spec = ShareSpec {
        separate: vec!["auth.json".to_owned()],
        file_links: vec!["settings.json".to_owned(), "Auth.json".to_owned()],
        ensure_dirs: Vec::new(),
    };
    let ready = env
        .store
        .ensure_shared_home(&a, &env.shared, &spec)
        .unwrap();
    assert_eq!(
        ready.report.state_of("Auth.json"),
        Some(&ShareState::Unshared {
            reason: UnsharedReason::SeparateAlias {
                separate: "auth.json".to_owned()
            }
        })
    );
    assert!(std::fs::symlink_metadata(env.store.home_path(&a).join("Auth.json")).is_err());
    // 분리 항목의 실제 파일시스템 검사는 모든 링크를 만든 뒤에 한다.
    let trace = env.store.faults.trace();
    let last_link = trace.iter().rposition(|t| t.starts_with("link:")).unwrap();
    let check = trace
        .iter()
        .position(|t| t == "check-separate:auth.json")
        .unwrap();
    assert!(check > last_link, "{trace:?}");
}

#[test]
fn self_references_and_missing_homes_are_refused() {
    let env = env();
    let a = id(1);
    seed(&env.store, &[(&a, "A")], None);
    let home = env.store.home_path(&a);
    assert_eq!(
        env.store.ensure_shared_home(&a, &home, &spec()),
        Err(ShareError::SelfReference)
    );
    assert_eq!(
        env.store
            .ensure_shared_home(&a, &home.join("inner"), &spec()),
        Err(ShareError::SelfReference)
    );
    assert_eq!(
        env.store.ensure_shared_home(&a, env.root(), &spec()),
        Err(ShareError::SelfReference)
    );
    let missing = id(7);
    assert_eq!(
        env.store.ensure_shared_home(&missing, &env.shared, &spec()),
        Err(ShareError::HomeMissing)
    );
    assert!(!env.store.home_path(&missing).exists());
}

#[test]
fn share_names_must_be_single_plain_components() {
    let env = env();
    let a = id(1);
    seed(&env.store, &[(&a, "A")], None);
    for bad in ["skills/", "a/b", "..", ".", "", "C:x", "a\\b"] {
        let spec = ShareSpec {
            separate: Vec::new(),
            file_links: Vec::new(),
            ensure_dirs: vec![bad.to_owned()],
        };
        assert!(
            matches!(
                env.store.ensure_shared_home(&a, &env.shared, &spec),
                Err(ShareError::Rejected(_))
            ),
            "{bad}"
        );
    }
}

#[test]
fn lexical_checks_reject_paths_that_leave_the_home() {
    for bad in [
        "../x",
        "a/../../x",
        "/etc/x",
        "C:auth.json",
        "C:\\x",
        "a\\b",
        "x:y",
        "./x",
        "",
        "a/./b",
        "a//b",
        "auth.json/",
        "skills/",
        "a\0b",
    ] {
        assert!(checked_rel(bad).is_err(), "{bad:?}");
    }
    assert_eq!(checked_rel("a/b.json").unwrap(), ["a", "b.json"]);
    assert_eq!(
        checked_rel(".credentials.json").unwrap(),
        [".credentials.json"]
    );
}

#[cfg(unix)]
#[test]
fn home_local_paths_refuse_links() {
    let env = env();
    fill_shared(&env.shared);
    let a = id(1);
    seed(&env.store, &[(&a, "A")], None);
    let home = env.store.home_path(&a);
    std::os::unix::fs::symlink(env.shared.join("settings.json"), home.join("settings.json"))
        .unwrap();
    std::os::unix::fs::symlink(env.shared.join("skills"), home.join("skills")).unwrap();
    std::fs::create_dir_all(home.join("real")).unwrap();
    assert!(matches!(
        home_local_path(&home, "settings.json"),
        Err(PathRejected {
            why: RejectWhy::Link { .. },
            ..
        })
    ));
    assert!(matches!(
        home_local_path(&home, "skills/new.md"),
        Err(PathRejected {
            why: RejectWhy::Link { .. },
            ..
        })
    ));
    assert_eq!(
        home_local_path(&home, "real/hooks.json").unwrap(),
        home.join("real").join("hooks.json")
    );
    assert_eq!(
        home_local_path(&home, "new/x").unwrap(),
        home.join("new").join("x")
    );
    assert!(home_local_path(&home, "../outside").is_err());
    assert!(!env.store.root().join("outside").exists());
}

#[test]
fn concurrent_checks_of_one_home_serialize() {
    let env = env();
    fill_shared(&env.shared);
    let a = id(1);
    seed(&env.store, &[(&a, "A")], None);
    let (reached, resume) = pause(&env.store, Point::InShare);
    let other = env.other();
    let barrier = Barrier::new(2);
    let (r1, r2) = std::thread::scope(|scope| {
        let h1 = scope.spawn(|| env.store.ensure_shared_home(&a, &env.shared, &spec()));
        reached.recv().unwrap();
        let h2 = scope.spawn(|| {
            barrier.wait();
            other.ensure_shared_home(&a, &env.shared, &spec())
        });
        barrier.wait();
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(
            !h2.is_finished(),
            "the second check waits for the home lock"
        );
        resume.send(()).unwrap();
        (h1.join().unwrap(), h2.join().unwrap())
    });
    assert_eq!(
        r1.unwrap().report.state_of("skills"),
        Some(&ShareState::Linked)
    );
    assert_eq!(r2.unwrap().report.state_of("skills"), Some(&ShareState::Ok));
    let home = env.store.home_path(&a);
    assert_eq!(link_target(&home.join("skills")), env.shared.join("skills"));
}

#[test]
fn a_skill_added_to_the_root_later_shows_in_every_home() {
    let env = env();
    fill_shared(&env.shared);
    let (a, b) = (id(1), id(2));
    seed(&env.store, &[(&a, "A"), (&b, "B")], None);
    for account in [&a, &b] {
        env.store
            .ensure_shared_home(account, &env.shared, &spec())
            .unwrap();
    }
    std::fs::write(env.shared.join("skills").join("later.md"), "later").unwrap();
    for account in [&a, &b] {
        let home = env.store.home_path(account);
        assert_eq!(
            std::fs::read_to_string(home.join("skills").join("a.md"))
                .ok()
                .as_deref(),
            Some("skill a"),
            "the first skill must show in {account}"
        );
        assert_eq!(
            std::fs::read_to_string(home.join("skills").join("later.md"))
                .ok()
                .as_deref(),
            Some("later"),
            "a skill added to the root later must show in {account}"
        );
    }
}

#[cfg(unix)]
#[test]
fn file_links_no_longer_allowed_are_removed_and_other_links_kept() {
    let env = env();
    fill_shared(&env.shared);
    std::fs::write(env.shared.join("notes.txt"), "shared notes").unwrap();
    let elsewhere = env.dir.path().join("elsewhere.txt");
    std::fs::write(&elsewhere, "mine").unwrap();
    let a = id(1);
    seed(&env.store, &[(&a, "A")], None);
    let home = env.store.home_path(&a);
    let ready = env
        .store
        .ensure_shared_home(&a, &env.shared, &spec())
        .unwrap();
    assert_eq!(
        ready.report.state_of("settings.json"),
        Some(&ShareState::Linked)
    );
    std::os::unix::fs::symlink(&elsewhere, home.join("notes.txt")).unwrap();
    let withdrawn = ShareSpec {
        file_links: Vec::new(),
        ..spec()
    };
    let ready = env
        .store
        .ensure_shared_home(&a, &env.shared, &withdrawn)
        .unwrap();
    assert_eq!(
        ready.report.state_of("settings.json"),
        Some(&ShareState::Unlinked)
    );
    assert!(std::fs::symlink_metadata(home.join("settings.json")).is_err());
    assert_eq!(
        std::fs::read_to_string(env.shared.join("settings.json")).unwrap(),
        "{\"hooks\":{}}"
    );
    // 다른 곳을 가리키는 링크는 링크 자리가 아니므로 남긴다.
    assert_eq!(
        ready.report.state_of("notes.txt"),
        Some(&ShareState::Unshared {
            reason: UnsharedReason::FileNotAllowed
        })
    );
    assert_eq!(link_target(&home.join("notes.txt")), elsewhere);
    let again = env
        .store
        .ensure_shared_home(&a, &env.shared, &withdrawn)
        .unwrap();
    assert_eq!(
        again.report.state_of("settings.json"),
        Some(&ShareState::Unshared {
            reason: UnsharedReason::FileNotAllowed
        })
    );
}

#[cfg(unix)]
#[test]
fn links_to_an_earlier_root_are_removed_when_the_file_link_is_withdrawn() {
    let env = env();
    fill_shared(&env.shared);
    let a = id(1);
    seed(&env.store, &[(&a, "A")], None);
    let home = env.store.home_path(&a);
    env.store
        .ensure_shared_home(&a, &env.shared, &spec())
        .unwrap();
    assert_eq!(
        link_target(&home.join("settings.json")),
        env.shared.join("settings.json")
    );
    // 사용자가 다른 폴더의 같은 이름 파일에 건 링크(기록된 공유 루트가 아니다).
    let dotfiles = env.dir.path().join("dotfiles");
    std::fs::create_dir_all(&dotfiles).unwrap();
    std::fs::write(dotfiles.join("notes.txt"), "mine").unwrap();
    std::os::unix::fs::symlink(dotfiles.join("notes.txt"), home.join("notes.txt")).unwrap();
    // 사용자가 이전 공유 루트의 파일에 직접 건 링크. 파일 링크를 허용한 적이 없는 이름이다.
    std::fs::write(env.shared.join("memo.txt"), "old memo").unwrap();
    std::os::unix::fs::symlink(env.shared.join("memo.txt"), home.join("memo.txt")).unwrap();

    // 공유 루트를 바꾸면서 파일 링크 허용을 거둔다.
    let moved = env.dir.path().join("shared2");
    fill_shared(&moved);
    std::fs::write(moved.join("notes.txt"), "shared notes").unwrap();
    std::fs::write(moved.join("memo.txt"), "new memo").unwrap();
    let withdrawn = ShareSpec {
        file_links: Vec::new(),
        ..spec()
    };
    let ready = env
        .store
        .ensure_shared_home(&a, &moved, &withdrawn)
        .unwrap();
    assert_eq!(
        ready.report.state_of("settings.json"),
        Some(&ShareState::Unlinked),
        "a link to the earlier root must be removed"
    );
    assert!(std::fs::symlink_metadata(home.join("settings.json")).is_err());
    assert_eq!(
        std::fs::read_to_string(env.shared.join("settings.json")).unwrap(),
        "{\"hooks\":{}}"
    );
    assert_eq!(
        ready.report.state_of("notes.txt"),
        Some(&ShareState::Unshared {
            reason: UnsharedReason::FileNotAllowed
        })
    );
    assert_eq!(
        link_target(&home.join("notes.txt")),
        dotfiles.join("notes.txt")
    );
    assert_eq!(
        ready.report.state_of("memo.txt"),
        Some(&ShareState::Unshared {
            reason: UnsharedReason::FileNotAllowed
        }),
        "a user link under a name never allowed as a file link must be kept"
    );
    assert_eq!(
        link_target(&home.join("memo.txt")),
        env.shared.join("memo.txt")
    );
    // 폴더 링크는 새 루트로 고친다.
    assert_eq!(link_target(&home.join("skills")), moved.join("skills"));

    // 계정을 지우면 기록도 지운다.
    let record = env
        .root()
        .join(".share-roots")
        .join(format!("{}.json", a.as_str()));
    assert!(record.is_file());
    env.store.delete(&a, &mut ok_discard).unwrap();
    assert!(std::fs::symlink_metadata(&record).is_err());
}
