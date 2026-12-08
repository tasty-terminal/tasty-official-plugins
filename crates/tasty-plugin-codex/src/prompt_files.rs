//! 프롬프트 파일을 둘 폴더, 파일 쓰기, 플러그인 시작 때의 정리.
//!
//! 수명 규칙은 공용 [`prompt_file`] 모듈에 있다. 이 플러그인의 파일은 세션 helper가 읽은 직후 지운다
//! (`session::helper`의 `read_prompt`).

use std::path::{Path, PathBuf};

use tasty_plugin_agent_common::prompt_file::{self, PathRefusal, PromptFile};
use tasty_plugin_sdk::IpcMethodError;

/// Claude 프롬프트 파일과 구분해 정리할 수 있도록 별도 접두어를 사용한다.
pub(crate) const PREFIX: &str = "tasty-codex-prompt-";

/// 프롬프트 파일을 둘 폴더. 이 프로세스 기준의 절대 경로로 정한 시스템 임시 폴더다.
#[cfg(not(test))]
pub(crate) fn dir() -> Result<PathBuf, PathRefusal> {
    prompt_file::resolve_dir(std::env::temp_dir(), std::env::current_dir)
}

/// 시험에서는 시험이 쥔 폴더만 돌려준다([`test_dir::scoped`]). 실제 임시 폴더에 쓰지 않는다.
#[cfg(test)]
pub(crate) fn dir() -> Result<PathBuf, PathRefusal> {
    test_dir::current()
}

/// 그 실행의 프롬프트 파일을 만든다. 이름의 실행 구분은 실행마다 새로 만드는 난수다.
///
/// 폴더를 정하지 못하거나 경로를 helper 명령에 그대로 넣을 수 없거나 쓰기에 실패하면 오류다. 만든 뒤에는
/// TTL을 넘긴 이전 파일을 정리한다. 만들기 전에 정리하면 같은 경로의 낡은 파일을 이 요청이 지우고 다시
/// 쓰게 된다.
pub(crate) fn create(surface_id: u32, prompt: &str) -> Result<PromptFile, IpcMethodError> {
    let dir = dir().map_err(|refusal| refused(&refusal))?;
    let run = crate::ids::random_hex(8)
        .map_err(|e| IpcMethodError::new(format!("codex prompt file: {e}")))?;
    let path = prompt_file::path_for_run(&dir, PREFIX, surface_id, &run);
    prompt_file::shell_text(&path).map_err(|refusal| refused(&refusal))?;
    let file = PromptFile::create(&path, prompt)
        .map_err(|e| IpcMethodError::new(format!("codex prompt file: {e}")))?;
    sweep_in(&dir);
    Ok(file)
}

fn refused(refusal: &PathRefusal) -> IpcMethodError {
    IpcMethodError::new(match refusal {
        PathRefusal::Unresolved { dir, error } => format!(
            "codex prompt file: the temporary folder {} could not be resolved to an absolute path: {error}",
            dir.to_string_lossy()
        ),
        PathRefusal::NotUtf8 { path } => format!(
            "codex prompt file: the path {} is not valid UTF-8",
            path.to_string_lossy()
        ),
        PathRefusal::Control { path } => format!(
            "codex prompt file: the path {} contains a control character",
            path.escape_debug()
        ),
    })
}

/// 폴더에서 TTL을 넘긴 이 플러그인의 프롬프트 파일을 지운다.
pub(crate) fn sweep_in(dir: &Path) {
    prompt_file::sweep_stale(dir, PREFIX);
}

/// 플러그인 시작 때 한 번 부른다. helper가 읽지 못한 채 남은 파일이 다음 실행을 기다리지 않고 정리된다.
/// 폴더를 정하지 못해도 기동을 막지 않는다.
pub(crate) fn sweep_at_start() {
    match dir() {
        Ok(dir) => sweep_in(&dir),
        Err(refusal) => tracing::debug!("prompt tempfile sweep at start skipped: {refusal:?}"),
    }
}

/// 시험의 프롬프트 폴더. 스레드마다 정하고, 쥔 값이 놓이면(panic으로 풀릴 때 포함) 폴더가 지워진다.
#[cfg(test)]
pub(crate) mod test_dir {
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};

    use tasty_plugin_agent_common::prompt_file::{self, PathRefusal};

    thread_local! {
        /// 이 스레드에서 쥐고 있는 폴더들. 마지막 것이 지금의 프롬프트 폴더다.
        static DIRS: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
    }

    /// 이 스레드의 프롬프트 폴더를 쥔 값. 놓이면 자기 폴더만 목록에서 빠진다(놓이는 순서와 무관).
    pub(crate) struct Scoped {
        path: PathBuf,
        _owned: Option<tempfile::TempDir>,
    }

    impl Scoped {
        pub(crate) fn path(&self) -> &Path {
            &self.path
        }

        /// 이 폴더에 남은 항목.
        pub(crate) fn files(&self) -> Vec<PathBuf> {
            let mut files: Vec<PathBuf> = std::fs::read_dir(&self.path)
                .map(|entries| entries.flatten().map(|e| e.path()).collect())
                .unwrap_or_default();
            files.sort();
            files
        }
    }

    impl Drop for Scoped {
        fn drop(&mut self) {
            DIRS.with(|dirs| {
                let mut dirs = dirs.borrow_mut();
                if let Some(at) = dirs.iter().rposition(|dir| dir == &self.path) {
                    dirs.remove(at);
                }
            });
        }
    }

    /// 새 임시 폴더를 이 스레드의 프롬프트 폴더로 정한다.
    pub(crate) fn scoped() -> Scoped {
        let owned = tempfile::tempdir().unwrap();
        let path = owned.path().to_owned();
        DIRS.with(|dirs| dirs.borrow_mut().push(path.clone()));
        Scoped {
            path,
            _owned: Some(owned),
        }
    }

    /// 주어진 경로를 그대로 프롬프트 폴더로 정한다. 쓸 수 없는 폴더나 거절되는 경로를 시험할 때 쓴다.
    pub(crate) fn scoped_at(path: PathBuf) -> Scoped {
        DIRS.with(|dirs| dirs.borrow_mut().push(path.clone()));
        Scoped { path, _owned: None }
    }

    pub(crate) fn current() -> Result<PathBuf, PathRefusal> {
        let dir = DIRS.with(|dirs| dirs.borrow().last().cloned()).expect(
            "this test reaches a prompt file: hold prompt_files::test_dir::scoped() for its duration",
        );
        prompt_file::resolve_dir(dir, std::env::current_dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn age_back(path: &Path) {
        let old =
            std::time::SystemTime::now() - (prompt_file::TTL + std::time::Duration::from_secs(60));
        std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(old)
            .unwrap();
    }

    /// 시작 정리는 TTL을 넘긴 이 플러그인의 파일만 지운다.
    #[test]
    fn the_start_sweep_removes_only_stale_files_with_this_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let stale = dir.path().join(format!("{PREFIX}1-2-aa.txt"));
        let fresh = dir.path().join(format!("{PREFIX}1-3-aa.txt"));
        let other = dir.path().join("tasty-prompt-1-2-aa.txt");
        for path in [&stale, &fresh, &other] {
            std::fs::write(path, "x").unwrap();
        }
        age_back(&stale);
        age_back(&other);

        sweep_in(dir.path());

        assert!(!stale.exists(), "자기 접두어의 낡은 파일이 남았다");
        assert!(fresh.exists(), "TTL 안의 파일이 지워졌다");
        assert!(other.exists(), "다른 접두어의 파일이 지워졌다");
    }

    /// 시작 때의 호출은 정해진 폴더를 정리한다.
    #[test]
    fn the_start_call_sweeps_the_prompt_dir() {
        let scope = test_dir::scoped();
        let stale = scope.path().join(format!("{PREFIX}1-2-aa.txt"));
        std::fs::write(&stale, "x").unwrap();
        age_back(&stale);

        sweep_at_start();

        assert_eq!(scope.files(), Vec::<PathBuf>::new());
    }

    /// 같은 surface의 두 실행은 다른 파일을 쓰고, 둘째 쓰기가 첫 파일을 바꾸지 않는다. 이름은
    /// `{접두어}{pid}-{surface}-{16진수 16자}.txt`다.
    #[test]
    fn two_runs_on_one_surface_keep_their_own_files() {
        let scope = test_dir::scoped();
        let first = create(7, "one").unwrap();
        let second = create(7, "two").unwrap();

        assert_ne!(first.path(), second.path());
        assert_eq!(std::fs::read_to_string(first.path()).unwrap(), "one");
        assert_eq!(std::fs::read_to_string(second.path()).unwrap(), "two");
        let lead = format!("{PREFIX}{}-7-", std::process::id());
        for file in [&first, &second] {
            let name = file.path().file_name().unwrap().to_str().unwrap();
            let run = name
                .strip_prefix(&lead)
                .and_then(|rest| rest.strip_suffix(".txt"))
                .unwrap_or_else(|| panic!("unexpected name {name}"));
            assert!(crate::ids::is_generation(run), "{name}");
            assert_eq!(file.path().parent(), Some(scope.path()));
        }
        drop((first, second));
        assert_eq!(scope.files(), Vec::<PathBuf>::new());
    }

    /// 만든 뒤의 정리는 다른 낡은 파일을 지우고 방금 만든 파일은 남긴다.
    #[test]
    fn create_sweeps_other_stale_files_after_writing() {
        let scope = test_dir::scoped();
        let stale = scope.path().join(format!("{PREFIX}1-2-old.txt"));
        std::fs::write(&stale, "x").unwrap();
        age_back(&stale);

        let file = create(7, "mine").unwrap();

        assert_eq!(scope.files(), vec![file.path().to_owned()]);
        file.hand_over();
    }

    /// 쓸 수 없는 폴더와 줄에 넣을 수 없는 경로는 파일을 만들지 않고 오류로 끝난다.
    #[test]
    fn a_folder_that_cannot_hold_the_file_is_an_error() {
        let base = tempfile::tempdir().unwrap();
        for (dir, want) in [
            (base.path().join("missing"), "codex prompt file: "),
            (base.path().join("a\tb"), "contains a control character"),
        ] {
            let _dir = test_dir::scoped_at(dir);
            let error = create(7, "mine").unwrap_err();
            assert!(error.message.contains(want), "{}", error.message);
        }
        assert_eq!(std::fs::read_dir(base.path()).unwrap().count(), 0);
    }
}
