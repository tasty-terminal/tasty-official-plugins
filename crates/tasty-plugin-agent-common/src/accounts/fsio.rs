//! 원자 쓰기, 배타 생성, 디렉터리 동기화, 비공개 폴더, OS 권고 잠금.
//!
//! 원자 쓰기의 결과는 세 갈래다: 교체됨(`Ok`), 교체 전 실패(`NotReplaced`, 파일 그대로),
//! 교체 뒤 디렉터리 동기화 실패(`Unknown`, 결과 불명). 같은 크레이트의 `remote_results::write`는
//! 동기화 실패를 성공으로 치므로 여기서는 쓰지 않는다.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use super::faults::{Faults, Point};
use super::model::random_hex;

/// 읽을 파일의 최대 크기.
pub(crate) const MAX_READ: u64 = 8 * 1024 * 1024;

/// 원자 쓰기의 결과.
#[derive(Debug)]
pub(crate) enum Written {
    Ok,
    NotReplaced(std::io::Error),
    Unknown(std::io::Error),
}

/// 원자 쓰기 대상의 종류. 장애 주입점을 고른다.
#[derive(Clone, Copy)]
pub(crate) enum Target {
    Meta,
    Marker,
    ShareRoots,
}

impl Target {
    fn before_rename(self) -> Point {
        match self {
            Target::Meta => Point::MetaBeforeRename,
            Target::Marker => Point::MarkerBeforeRename,
            Target::ShareRoots => Point::ShareRootsBeforeRename,
        }
    }

    fn sync(self) -> Point {
        match self {
            Target::Meta => Point::MetaSync,
            Target::Marker => Point::MarkerSync,
            Target::ShareRoots => Point::ShareRootsSync,
        }
    }
}

/// 비공개 폴더를 하나 만든다(Unix `0700`, 생성 시점부터). 이미 있으면 그대로 둔다.
pub(crate) fn private_dir(path: &Path) -> std::io::Result<()> {
    match private_dir_new(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && is_real_dir(path) => Ok(()),
        Err(e) => Err(e),
    }
}

/// 없던 비공개 폴더만 만든다. 이미 있으면 `AlreadyExists`다.
pub(crate) fn private_dir_new(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().mode(0o700).create(path)
    }
    #[cfg(not(unix))]
    {
        std::fs::DirBuilder::new().create(path)
    }
}

/// 저장소 뿌리 폴더를 준비한다. 상위 폴더는 만들고, 뿌리 자신은 `0700`으로 맞춘다.
///
/// 뿌리가 링크·정션이거나 폴더가 아니면 권한도 잠금 파일도 건드리지 않고 `NotADirectory`다
/// (링크 너머의 사용자 폴더 권한을 바꾸거나 그 안을 회수하지 않게).
pub(crate) fn private_root(path: &Path) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    match private_dir_new(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            if !is_real_dir(path) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::NotADirectory,
                    "the account store root is a link or not a directory",
                ));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
            }
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// 경로에 항목(링크 포함)이 있는가. 없음(`NotFound`)만 `false`이고, 조회 오류는 오류로 돌려준다
/// (접근 오류를 없음으로 읽어 살아 있는 작업의 자원을 회수하지 않게).
pub(crate) fn present(path: &Path) -> std::io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// 링크·정션이 아닌 실제 폴더인가.
pub(crate) fn is_real_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| !is_link(&m) && m.is_dir())
}

/// 메타데이터가 링크(심볼릭 링크, Windows 정션 등 재분석 지점)인가.
pub(crate) fn is_link(meta: &std::fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

/// 새 파일을 쓰기 전용으로 만든다(Unix `0600`). 이미 있으면 실패한다.
fn create_private_file(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

/// 디렉터리 항목 변경(rename·create·remove)을 디스크에 반영한다.
///
/// Unix가 아니면 생략한다(같은 레포 Codex 플러그인 `store.rs`의 `sync_dir`와 같다). Windows에는
/// 디렉터리 항목을 동기화하는 표준 API가 없고, 디렉터리 핸들의 `FlushFileBuffers`가 성공하는지
/// 확인되지 않았다. 그 실패를 결과 불명으로 다루면 계정 추가·기본 변경·삭제·재인증이 늘 실패한다.
pub(crate) fn sync_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        File::open(dir)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _unused = dir;
        Ok(())
    }
}

fn split(path: &Path) -> std::io::Result<(&Path, String)> {
    let dir = path
        .parent()
        .ok_or_else(|| std::io::Error::other("path without a parent directory"))?;
    let name = path
        .file_name()
        .ok_or_else(|| std::io::Error::other("path without a file name"))?
        .to_string_lossy()
        .into_owned();
    Ok((dir, name))
}

/// 같은 폴더에 내용을 다 쓰고 동기화한 임시 파일을 만든다.
fn synced_temp(dir: &Path, name: &str, content: &[u8]) -> std::io::Result<PathBuf> {
    let suffix = random_hex(8)?;
    let tmp = dir.join(format!(".{name}.{suffix}.tmp"));
    let written = (|| {
        let mut file = create_private_file(&tmp)?;
        file.write_all(content)?;
        file.sync_all()
    })();
    match written {
        Ok(()) => Ok(tmp),
        Err(e) => {
            remove_quietly(&tmp);
            Err(e)
        }
    }
}

/// 지우고, 실패하면 경고만 남긴다(임시 파일 정리).
pub(crate) fn remove_quietly(path: &Path) {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => tracing::warn!("accounts: could not remove {}: {e}", path.display()),
    }
}

/// 내용을 원자적으로 쓴다: 임시 파일 동기화 → rename → 디렉터리 동기화.
///
/// 읽기 상한([`MAX_READ`])을 넘는 내용은 쓰지 않는다(`NotReplaced`). 쓰고 나면 다시 읽지 못해
/// 저장소 전체가 막히므로 기존 파일을 그대로 둔다.
pub(crate) fn write_atomic(faults: &Faults, target: Target, path: &Path, bytes: &[u8]) -> Written {
    if u64::try_from(bytes.len()).is_ok_and(|len| len > MAX_READ) {
        return Written::NotReplaced(std::io::Error::from(std::io::ErrorKind::FileTooLarge));
    }
    let (dir, name) = match split(path) {
        Ok(v) => v,
        Err(e) => return Written::NotReplaced(e),
    };
    let tmp = match synced_temp(dir, &name, bytes) {
        Ok(tmp) => tmp,
        Err(e) => return Written::NotReplaced(e),
    };
    if let Err(e) = faults
        .fail(target.before_rename())
        .and_then(|()| std::fs::rename(&tmp, path))
    {
        remove_quietly(&tmp);
        return Written::NotReplaced(e);
    }
    match faults.fail(target.sync()).and_then(|()| sync_dir(dir)) {
        Ok(()) => Written::Ok,
        Err(e) => Written::Unknown(e),
    }
}

/// 최종 경로를 배타적으로 만든다. 이미 있으면 `Ok(false)`. 내용을 다 쓴 임시 파일을 hard link로
/// 붙이므로 중단돼도 최종 경로에는 완성된 내용만 보인다.
pub(crate) fn create_exclusive(path: &Path, content: &[u8]) -> std::io::Result<bool> {
    let (dir, name) = split(path)?;
    let tmp = synced_temp(dir, &name, content)?;
    let linked = std::fs::hard_link(&tmp, path);
    remove_quietly(&tmp);
    match linked {
        Ok(()) => {
            if let Err(e) = sync_dir(dir) {
                remove_quietly(path);
                return Err(e);
            }
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(e),
    }
}

/// 상한을 넘지 않는 파일을 읽는다. 없으면 `None`.
pub(crate) fn read_bounded(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if meta.len() > MAX_READ {
        return Err(std::io::Error::from(std::io::ErrorKind::FileTooLarge));
    }
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// 잠금 파일을 연다(없으면 만든다). 내용은 두지 않는다.
pub(crate) fn open_lock_file(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).truncate(false).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

/// 잠금 파일을 열고 잠근다. 파일이 닫히거나 프로세스가 죽으면 OS가 푼다.
pub(crate) fn lock_file(path: &Path) -> std::io::Result<File> {
    let file = open_lock_file(path)?;
    file.lock()?;
    Ok(file)
}

/// 잠금 시도 결과.
pub(crate) enum TryLock {
    /// 잠갔다(주인 없음).
    Locked(File),
    /// 다른 핸들이 잡고 있다.
    Busy,
    /// 판정할 수 없다.
    Error(std::io::Error),
}

/// 있는 잠금 파일만 열어 잠금을 시도한다.
pub(crate) fn try_lock_existing(path: &Path) -> TryLock {
    let file = match OpenOptions::new().write(true).open(path) {
        Ok(f) => f,
        Err(e) => return TryLock::Error(e),
    };
    match file.try_lock() {
        Ok(()) => TryLock::Locked(file),
        Err(std::fs::TryLockError::WouldBlock) => TryLock::Busy,
        Err(std::fs::TryLockError::Error(e)) => TryLock::Error(e),
    }
}
