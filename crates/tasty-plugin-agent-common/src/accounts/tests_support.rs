//! 시험 공용 도구. 모든 시험은 격리 임시 폴더만 쓴다.

use std::path::{Path, PathBuf};
use std::sync::mpsc;

use super::faults::{Action, Point};
use super::*;

pub(crate) struct Env {
    /// 놓으면 폴더가 지워진다.
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) dir: tempfile::TempDir,
    pub(crate) store: AccountStore,
    pub(crate) shared: PathBuf,
}

impl Env {
    /// 같은 폴더를 쓰는 다른 저장소 값(다른 프로세스처럼).
    pub(crate) fn other(&self) -> AccountStore {
        AccountStore::new(self.store.root())
    }

    pub(crate) fn root(&self) -> &Path {
        self.store.root()
    }
}

pub(crate) fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let store = AccountStore::new(dir.path().join("data").join("accounts"));
    let shared = dir.path().join("shared");
    std::fs::create_dir_all(&shared).unwrap();
    Env { dir, store, shared }
}

pub(crate) fn id(n: u8) -> AccountId {
    AccountId::parse(&format!("{n:032x}")).unwrap()
}

/// 메타데이터를 직접 쓰고 행마다 홈을 만든다.
pub(crate) fn seed(store: &AccountStore, rows: &[(&AccountId, &str)], default: Option<&AccountId>) {
    std::fs::create_dir_all(store.root()).unwrap();
    let accounts: Vec<serde_json::Value> = rows
        .iter()
        .map(|(id, name)| serde_json::json!({"id": id.as_str(), "name": name}))
        .collect();
    let value = serde_json::json!({
        "version": 1,
        "default": default.map_or("system".to_owned(), |id| id.as_str().to_owned()),
        "accounts": accounts,
    });
    std::fs::write(store.root().join("accounts.json"), value.to_string()).unwrap();
    for (id, _) in rows {
        std::fs::create_dir_all(store.home_path(id)).unwrap();
    }
}

pub(crate) fn meta_bytes(store: &AccountStore) -> Option<Vec<u8>> {
    std::fs::read(store.root().join("accounts.json")).ok()
}

pub(crate) fn ok_discard(_home: &Path) -> Result<(), DiscardError> {
    Ok(())
}

/// 대표 명세: 인증 파일은 분리, `settings.json`은 파일 링크 허용, `projects`는 루트에 없으면 만든다.
pub(crate) fn spec() -> ShareSpec {
    ShareSpec {
        separate: vec![".credentials.json".to_owned()],
        file_links: vec!["settings.json".to_owned()],
        ensure_dirs: vec!["projects".to_owned()],
    }
}

/// 대표 공유 루트: `skills/`, `settings.json`.
pub(crate) fn fill_shared(shared: &Path) {
    std::fs::create_dir_all(shared.join("skills")).unwrap();
    std::fs::write(shared.join("skills").join("a.md"), "skill a").unwrap();
    std::fs::write(shared.join("settings.json"), "{\"hooks\":{}}").unwrap();
}

/// 대기 주입. (도착 신호, 재개 신호)를 돌려준다.
pub(crate) fn pause(store: &AccountStore, point: Point) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
    let (reached_tx, reached_rx) = mpsc::channel();
    let (resume_tx, resume_rx) = mpsc::channel();
    store.faults.inject(
        point,
        0,
        Some(1),
        Action::Pause {
            reached: reached_tx,
            resume: resume_rx,
        },
    );
    (reached_rx, resume_tx)
}

pub(crate) fn fail_at(store: &AccountStore, point: Point, skip: usize, times: Option<usize>) {
    store.faults.inject(point, skip, times, Action::Fail);
}

#[cfg(unix)]
pub(crate) fn chmod(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}
