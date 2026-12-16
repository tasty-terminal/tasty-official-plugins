//! macOS Keychain에 든 Claude 로그인의 정리.
//!
//! Claude Code는 macOS에서 로그인을 구성 폴더가 아니라 Keychain에 둔다. `CLAUDE_CONFIG_DIR`을 준 실행의 항목
//! 이름은 `Claude Code-credentials-<그 값의 SHA-256 앞 8자리>`다(Claude Code 2.1.345에서 확인). 값의 글자로
//! 정해지므로 같은 폴더라도 끝의 `/`나 심볼릭 링크로 적으면 다른 로그인이 된다.

use std::path::Path;

use sha2::{Digest, Sha256};

/// `security`가 항목을 찾지 못했을 때의 종료 코드(errSecItemNotFound).
#[cfg(target_os = "macos")]
const NOT_FOUND: i32 = 44;

/// 구성 폴더가 쓰는 Keychain 항목 이름.
pub(crate) fn service_name(config_dir: &Path) -> String {
    let digest = Sha256::digest(config_dir.to_string_lossy().as_bytes());
    let hash: String = digest[..4].iter().map(|b| format!("{b:02x}")).collect();
    format!("Claude Code-credentials-{hash}")
}

/// 그 구성 폴더의 로그인을 Keychain에서 지운다. 항목이 없으면 성공이다.
#[cfg(target_os = "macos")]
pub(crate) fn delete(config_dir: &Path) -> std::io::Result<()> {
    let status = std::process::Command::new("/usr/bin/security")
        .args(["delete-generic-password", "-s", &service_name(config_dir)])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()?;
    if status.success() || status.code() == Some(NOT_FOUND) {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "security exited with {status}"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 실제 Claude Code가 만든 항목 이름으로 확인한 규칙이다. 경로의 글자가 다르면 이름도 다르다.
    #[test]
    fn the_service_name_is_the_path_hash() {
        // printf %s /tmp/claude-home | shasum -a 256
        let expected = format!(
            "Claude Code-credentials-{}",
            &format!("{:x}", Sha256::digest(b"/tmp/claude-home"))[..8]
        );
        assert_eq!(service_name(Path::new("/tmp/claude-home")), expected);
        assert_ne!(
            service_name(Path::new("/tmp/claude-home")),
            service_name(Path::new("/tmp/claude-home/"))
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn deleting_a_missing_login_succeeds() {
        let dir = tempfile::tempdir().unwrap();
        delete(dir.path()).unwrap();
    }
}
