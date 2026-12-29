//! 계정별 Claude 실행.
//!
//! 터미널 셸은 `claude`를 직접 실행하지 않고 이 플러그인 실행 파일의 `run` 모드(helper)를 실행한다.
//! helper는 플러그인의 `account-run`으로 계정을 해석한 뒤 그 계정 홈을 `CLAUDE_CONFIG_DIR`로 준 자식
//! `claude`를 띄운다. 계정 홈은 공유 루트의 설정·기록을 링크로 나눠 쓰고 인증 파일만 따로 둔다.

mod auth;
pub(crate) mod commands;
#[cfg(windows)]
mod console;
pub(crate) mod entry;
pub(crate) mod helper;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
// reason: macOS에서만 부르고 이름 규칙 시험은 모든 OS에서 돈다.
mod keychain;
pub(crate) mod line;
pub(crate) mod login;
pub(crate) mod meta;
pub(crate) mod mismatch;
pub(crate) mod page;
pub(crate) mod remote;
pub(crate) mod resolve;
pub(crate) mod restart_all;
pub(crate) mod resume;
pub(crate) mod shell_env;
pub(crate) mod shell_fn;
pub(crate) mod spec;
mod word;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_commands;
#[cfg(test)]
mod tests_runs;
