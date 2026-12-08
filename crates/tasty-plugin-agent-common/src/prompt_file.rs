//! 자식 CLI에 넘길 프롬프트를 임시 파일로 쓰고, 다 쓴 파일과 오래된 파일을 정리한다.
//!
//! 프롬프트 파일 하나는 실행 하나의 것이다. 파일명에 플러그인별 접두어, 프로세스 PID, surface, 실행 구분 값을
//! 넣어 다른 플러그인·인스턴스·실행과 구분한다. 파일은 그 실행이 새로 만들고([`PromptFile::create`]),
//! 읽는 쪽(셸의 실행 줄이나 helper)이 읽은 직후 지운다. 실행 줄을 보내지 못한 실행의 파일은 [`PromptFile`]이
//! 놓일 때 지워지고, 그래도 남은 파일은 [`sweep_stale`]이 TTL 뒤에 지운다.

use std::path::{Path, PathBuf};

/// 프롬프트 파일의 공통 확장자. 정리할 파일을 고를 때도 사용한다.
pub const SUFFIX: &str = ".txt";

/// 이 시간보다 오래된 파일은 정리 대상이다.
/// 파일을 이미 읽었는지는 확인하지 않으므로 아직 사용할 파일이 지워지지 않는다는 보장은 아니다.
pub const TTL: std::time::Duration = std::time::Duration::from_secs(600);

/// {prefix}{pid}-{surface_id}{SUFFIX} 형태의 파일 경로.
/// 접두어 뒤에 PID를 넣어 이전 버전의 PID 없는 파일도 같은 정리 패턴에 포함한다.
pub fn path_for(dir: &Path, prefix: &str, surface_id: u32) -> PathBuf {
    dir.join(format!(
        "{prefix}{}-{surface_id}{SUFFIX}",
        std::process::id()
    ))
}

/// {prefix}{pid}-{surface_id}-{run}{SUFFIX} 형태의 파일 경로.
///
/// `run`은 그 실행만의 값이다(세션 id, 세대, 난수). 같은 surface를 다시 띄워도 경로가 달라, 이전 실행의
/// 줄이나 helper가 새 실행의 파일을 읽거나 지우지 않는다. 접두어와 확장자는 실행 구분이 없던 이름과 같아
/// [`sweep_stale`]이 두 꼴을 모두 고른다. `run`은 소문자 16진수와 `-`만 받는다.
pub fn path_for_run(dir: &Path, prefix: &str, surface_id: u32, run: &str) -> PathBuf {
    debug_assert!(
        !run.is_empty()
            && run
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b) || b == b'-'),
        "run must be lowercase hex or '-': {run:?}"
    );
    dir.join(format!(
        "{prefix}{}-{surface_id}-{run}{SUFFIX}",
        std::process::id()
    ))
}

/// 프롬프트 폴더나 경로를 쓸 수 없는 이유. 문구는 플러그인이 정한다.
#[derive(Debug)]
pub enum PathRefusal {
    /// 상대 폴더를 절대 경로로 풀지 못했다(작업 폴더를 읽지 못함).
    Unresolved { dir: PathBuf, error: std::io::Error },
    /// 경로가 UTF-8이 아니다. 손실 변환하면 읽는 쪽이 다른 파일을 찾는다.
    NotUtf8 { path: PathBuf },
    /// 경로에 줄 바꿈(LF)이 아닌 제어 문자가 있다.
    Control { path: String },
}

/// 프롬프트 폴더를 이 프로세스 기준의 절대 경로로 한 번 정하고, 문자열로 그대로 넘길 수 있는지 확인한다.
///
/// 파일을 쓰는 경로와 셸·helper에 넘기는 경로가 이 값 하나에서 나온다. 상대 경로를 그대로 넘기면 작업
/// 폴더가 다른 새 터미널의 셸이 다른 파일을 찾는다. `current_dir`는 폴더가 상대 경로일 때만 부른다.
pub fn resolve_dir(
    dir: PathBuf,
    current_dir: impl FnOnce() -> std::io::Result<PathBuf>,
) -> Result<PathBuf, PathRefusal> {
    let dir = if dir.is_absolute() {
        dir
    } else {
        match current_dir() {
            Ok(cwd) => cwd.join(&dir),
            Err(error) => return Err(PathRefusal::Unresolved { dir, error }),
        }
    };
    shell_text(&dir)?;
    Ok(dir)
}

/// 경로를 실행 줄에 넣을 문자열로 읽는다.
///
/// UTF-8이 아니면 거절한다. LF가 아닌 제어 문자가 든 경로도 거절한다: 실행 줄은 터미널 입력으로 들어가므로
/// 셸이 읽기 전에 줄 편집기가 탭·CR 같은 문자를 바꾸고, 그러면 셸이 다른 파일을 찾는다. LF는 인용 안에서
/// 그대로 간다.
pub fn shell_text(path: &Path) -> Result<&str, PathRefusal> {
    let text = path.to_str().ok_or_else(|| PathRefusal::NotUtf8 {
        path: path.to_owned(),
    })?;
    if text.chars().any(|c| c.is_control() && c != '\n') {
        return Err(PathRefusal::Control {
            path: text.to_owned(),
        });
    }
    Ok(text)
}

/// 실행 하나의 프롬프트 파일. 만든 호출이 이 값을 쥐고, 값이 놓이면 파일을 지운다.
///
/// 실행 줄을 보냈거나 보냈는지 알 수 없으면 [`Self::hand_over`]로 놓아 읽는 쪽이 지우게 한다. 그 밖의
/// 길(보내기 전 실패, 줄이 가지 않았다고 확정된 오류)에서는 값이 그냥 놓이면서 파일이 지워진다.
#[derive(Debug)]
#[must_use = "dropping a PromptFile removes the file"]
pub struct PromptFile {
    path: PathBuf,
    keep: bool,
}

impl PromptFile {
    /// 파일을 새로 만들고 내용을 쓴다. Unix에서는 0600으로 만든다.
    ///
    /// 같은 경로에 파일이 있으면 `AlreadyExists`로 끝나고 그 파일은 건드리지 않는다. 파일을 만든 뒤 쓰기가
    /// 실패하면 만든 파일을 지우고 오류를 돌려준다. 그래서 끝까지 쓴 파일만 이 값으로 돌아온다.
    pub fn create(path: &Path, content: &str) -> std::io::Result<Self> {
        Self::create_with(path, |file| {
            std::io::Write::write_all(file, content.as_bytes())
        })
    }

    fn create_with(
        path: &Path,
        fill: impl FnOnce(&mut std::fs::File) -> std::io::Result<()>,
    ) -> std::io::Result<Self> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        // Windows 에는 mode 개념이 없다 — 임시 디렉터리의 ACL 을 따른다.
        let mut file = options.open(path)?;
        let owned = Self {
            path: path.to_owned(),
            keep: false,
        };
        let filled = fill(&mut file);
        // 실패한 파일을 지우기 전에 핸들을 닫는다.
        drop(file);
        filled?;
        Ok(owned)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 파일을 지우지 않고 놓는다. 읽는 쪽이 읽은 직후 지우고, 읽히지 않은 파일은 [`sweep_stale`]이 맡는다.
    pub fn hand_over(mut self) {
        self.keep = true;
    }
}

impl Drop for PromptFile {
    fn drop(&mut self) {
        if self.keep {
            return;
        }
        if let Err(error) = std::fs::remove_file(&self.path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(
                "could not remove the unsent prompt file {}: {error}",
                self.path.display()
            );
        }
    }
}

/// 이전 파일을 지우고 내용을 쓴다. Unix에서는 새 파일에 0600 모드를 지정한다.
/// mode는 기존 파일을 열 때 권한을 바꾸지 않으므로 먼저 삭제를 시도한다.
pub fn write(path: &Path, content: &str) -> std::io::Result<()> {
    // Opening and writing below remain authoritative, including when the old file cannot be removed.
    if let Err(error) = std::fs::remove_file(path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::debug!(%error, "could not remove the previous prompt file before writing");
    }
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(content.as_bytes())
    }
    #[cfg(not(unix))]
    {
        // Windows 에는 mode 개념이 없다 — 임시 디렉터리의 ACL 을 따른다.
        std::fs::write(path, content)
    }
}

/// 접두어·확장자가 맞고 mtime이 TTL보다 오래된 파일을 지운다.
/// 프로세스 생존 여부는 확인하지 않으며 삭제 실패는 기동을 막지 않는다.
pub fn sweep_stale(dir: &Path, prefix: &str) {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) => {
            tracing::debug!(
                "prompt tempfile sweep: read_dir({}) failed: {e}",
                dir.display()
            );
            return;
        }
    };
    let now = std::time::SystemTime::now();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with(prefix) || !name.ends_with(SUFFIX) {
            continue;
        }
        let is_stale = entry
            .metadata()
            .and_then(|m| m.modified())
            .and_then(|modified| {
                now.duration_since(modified)
                    .map_err(|e| std::io::Error::other(e.to_string()))
            })
            .is_ok_and(|age| age >= TTL);
        if is_stale && let Err(e) = std::fs::remove_file(entry.path()) {
            tracing::debug!(
                "prompt tempfile sweep: remove({:?}) failed: {e}",
                entry.path()
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 실제 플러그인과 겹치지 않는 시험용 접두어.
    const PREFIX: &str = "tasty-test-prompt-";

    fn age_back(path: &Path) {
        let old = std::time::SystemTime::now() - (TTL + std::time::Duration::from_secs(60));
        // Windows `SetFileTime` 은 핸들에 `FILE_WRITE_ATTRIBUTES` 를 요구한다 —
        // `File::open` 의 읽기 전용 핸들로는 `PermissionDenied(os error 5)` 가 난다.
        // POSIX `futimens` 는 읽기 전용 fd 로도 되므로 Linux·macOS 에선 안 드러난다.
        std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(old)
            .unwrap();
    }

    #[cfg(unix)]
    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[cfg(unix)]
    #[test]
    fn a_created_file_is_owner_only() {
        // 고유 임시 디렉터리로 다른 시험의 파일과 격리한다.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("prompt.txt");
        let file = PromptFile::create(&path, "secret").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "secret");
        let mode = mode_of(&path);
        assert_eq!(mode, 0o600, "got mode {mode:o}");
        drop(file);
    }

    /// 같은 경로에 파일이 있으면 만들지 않는다. 있던 파일의 내용·권한은 그대로이고, 실패한 호출이 그 파일을
    /// 지우지도 않는다. 있던 파일이 TTL을 넘겼어도 같다.
    #[test]
    fn create_refuses_an_existing_file_and_leaves_it_alone() {
        for aged in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("prompt.txt");
            std::fs::write(&path, "old").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
            }
            if aged {
                age_back(&path);
            }

            let error = PromptFile::create(&path, "new").unwrap_err();

            assert_eq!(
                error.kind(),
                std::io::ErrorKind::AlreadyExists,
                "aged={aged}"
            );
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                "old",
                "aged={aged}"
            );
            #[cfg(unix)]
            assert_eq!(mode_of(&path), 0o644, "aged={aged}");
        }
    }

    #[test]
    fn dropping_removes_the_file_and_handing_over_keeps_it() {
        let dir = tempfile::tempdir().unwrap();
        let dropped = dir.path().join("dropped.txt");
        let handed = dir.path().join("handed.txt");

        let file = PromptFile::create(&dropped, "x").unwrap();
        assert_eq!(file.path(), dropped);
        assert!(dropped.exists(), "대조: 놓기 전에는 파일이 있다");
        drop(file);
        assert!(!dropped.exists(), "놓인 값의 파일이 남았다");

        PromptFile::create(&handed, "x").unwrap().hand_over();
        assert!(handed.exists(), "넘긴 파일이 지워졌다");
    }

    /// 읽는 쪽이 먼저 지운 파일은 놓일 때 조용히 지나간다.
    #[test]
    fn dropping_after_the_reader_removed_the_file_is_quiet() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("prompt.txt");
        let file = PromptFile::create(&path, "x").unwrap();
        std::fs::remove_file(&path).unwrap();
        drop(file);
        assert!(!path.exists());
    }

    /// 파일을 만든 뒤 쓰기 단계가 실패하면 파일이 남지 않고 오류가 돌아온다.
    #[test]
    fn a_failed_write_leaves_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("prompt.txt");

        let error = PromptFile::create_with(&path, |file| {
            std::io::Write::write_all(file, b"half")?;
            Err(std::io::Error::other("disk full"))
        })
        .unwrap_err();

        assert_eq!(error.to_string(), "disk full");
        assert!(!path.exists(), "쓰다 만 파일이 남았다");
        // 대조: 같은 길에서 쓰기가 성공하면 파일이 있다.
        let kept =
            PromptFile::create_with(&path, |file| std::io::Write::write_all(file, b"all")).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "all");
        drop(kept);
    }

    /// 프로세스 PID와 실행 구분이 파일명에 포함돼야 한다.
    #[test]
    fn the_path_carries_this_process_id_and_the_run() {
        let name = path_for_run(Path::new("/tmp"), PREFIX, 7, "0a-f9")
            .file_name()
            .expect("file name")
            .to_string_lossy()
            .into_owned();
        assert_eq!(
            name,
            format!("{PREFIX}{}-7-0a-f9{SUFFIX}", std::process::id()),
            "이름 규칙이 바뀌었다"
        );
    }

    #[test]
    fn two_runs_on_one_surface_get_different_paths() {
        let dir = Path::new("/tmp");
        assert_ne!(
            path_for_run(dir, PREFIX, 7, "aa"),
            path_for_run(dir, PREFIX, 7, "ab")
        );
    }

    #[test]
    fn a_relative_dir_resolves_against_the_current_dir() {
        let cwd = if cfg!(windows) { r"C:\work" } else { "/work" };
        let resolved = resolve_dir(PathBuf::from("tmp"), || Ok(PathBuf::from(cwd))).unwrap();
        assert_eq!(resolved, Path::new(cwd).join("tmp"));
        assert!(resolved.is_absolute());
    }

    #[test]
    fn an_absolute_dir_does_not_ask_for_the_current_dir() {
        let dir = std::env::temp_dir();
        assert!(dir.is_absolute(), "시험 전제: 임시 폴더가 절대 경로다");
        let resolved = resolve_dir(dir.clone(), || panic!("current dir was read")).unwrap();
        assert_eq!(resolved, dir);
    }

    #[test]
    fn a_relative_dir_without_a_current_dir_is_refused() {
        let refusal = resolve_dir(PathBuf::from("tmp"), || {
            Err(std::io::Error::other("no cwd"))
        })
        .unwrap_err();
        match refusal {
            PathRefusal::Unresolved { dir, error } => {
                assert_eq!(dir, Path::new("tmp"));
                assert_eq!(error.to_string(), "no cwd");
            }
            other => panic!("unexpected refusal: {other:?}"),
        }
    }

    #[test]
    fn control_characters_other_than_line_feed_are_refused() {
        for bad in ["a\tb", "a\rb", "a\u{1b}b", "a\u{7f}b"] {
            match shell_text(Path::new(bad)) {
                Err(PathRefusal::Control { path }) => assert_eq!(path, bad),
                other => panic!("{bad:?}: {other:?}"),
            }
        }
        assert_eq!(shell_text(Path::new("a\nb")).unwrap(), "a\nb");
        assert_eq!(shell_text(Path::new("plain dir/x")).unwrap(), "plain dir/x");
    }

    #[cfg(unix)]
    #[test]
    fn a_path_that_is_not_utf8_is_refused() {
        use std::os::unix::ffi::OsStrExt;
        let raw = std::ffi::OsStr::from_bytes(b"/tmp/\xff");
        assert!(matches!(
            shell_text(Path::new(raw)),
            Err(PathRefusal::NotUtf8 { .. })
        ));
        assert!(matches!(
            resolve_dir(PathBuf::from(raw), || panic!("current dir was read")),
            Err(PathRefusal::NotUtf8 { .. })
        ));
    }

    /// 이전 버전의 PID 없는 파일명도 정리할 수 있어야 한다.
    #[test]
    fn sweep_still_catches_the_name_shape_that_had_no_pid() {
        let tmp = tempfile::tempdir().unwrap();
        let legacy = tmp.path().join(format!("{PREFIX}7{SUFFIX}"));
        std::fs::write(&legacy, "x").unwrap();
        age_back(&legacy);

        sweep_stale(tmp.path(), PREFIX);

        assert!(!legacy.exists(), "pid 없던 옛 이름이 안 지워졌다");
    }

    /// 실행 구분이 없던 이름도 정리 대상이다.
    #[test]
    fn sweep_still_catches_the_name_shape_that_had_no_run() {
        let tmp = tempfile::tempdir().unwrap();
        let legacy = tmp
            .path()
            .join(format!("{PREFIX}{}-7{SUFFIX}", std::process::id()));
        std::fs::write(&legacy, "x").unwrap();
        age_back(&legacy);

        sweep_stale(tmp.path(), PREFIX);

        assert!(!legacy.exists(), "실행 구분 없던 옛 이름이 안 지워졌다");
    }

    #[test]
    fn sweep_removes_files_past_ttl() {
        let tmp = tempfile::tempdir().unwrap();
        let stale = path_for_run(tmp.path(), PREFIX, 7, "aa");
        std::fs::write(&stale, "x").unwrap();
        age_back(&stale);

        sweep_stale(tmp.path(), PREFIX);

        assert!(!stale.exists(), "stale prompt file should have been swept");
    }

    #[test]
    fn sweep_keeps_files_within_ttl() {
        let tmp = tempfile::tempdir().unwrap();
        let fresh = path_for_run(tmp.path(), PREFIX, 7, "aa");
        std::fs::write(&fresh, "x").unwrap();

        sweep_stale(tmp.path(), PREFIX);

        assert!(fresh.exists(), "fresh prompt file should not be swept");
    }

    #[test]
    fn sweep_ignores_non_matching_names() {
        let tmp = tempfile::tempdir().unwrap();
        let unrelated = tmp.path().join("some-other-file.txt");
        std::fs::write(&unrelated, "x").unwrap();
        age_back(&unrelated);

        sweep_stale(tmp.path(), PREFIX);

        assert!(unrelated.exists(), "non-matching file must not be swept");
    }

    /// 다른 플러그인의 접두어를 가진 파일은 지우지 않는다.
    #[test]
    fn sweep_does_not_touch_another_prefix() {
        let tmp = tempfile::tempdir().unwrap();
        let mine = path_for_run(tmp.path(), PREFIX, 7, "aa");
        let theirs = path_for_run(tmp.path(), "tasty-other-prompt-", 7, "aa");
        std::fs::write(&mine, "x").unwrap();
        std::fs::write(&theirs, "x").unwrap();
        age_back(&mine);
        age_back(&theirs);

        sweep_stale(tmp.path(), PREFIX);

        assert!(!mine.exists(), "자기 prefix 의 낡은 파일은 지운다");
        assert!(theirs.exists(), "다른 prefix 의 파일은 낡았어도 남긴다");
    }
}
