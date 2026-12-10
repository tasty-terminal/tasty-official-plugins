//! 계정 전환 공통 저장소: Claude·Codex 플러그인이 같이 쓰는 계정 모델, 메타데이터 저장,
//! 로그인 작업(추가·재인증)의 확정 순서, 재시작 복구, 공유 홈 구성.
//!
//! 계정마다 나누는 것은 인증 저장분뿐이다. 그 밖의 항목(스킬·지침·설정·대화 기록)은 계정 홈에서
//! 공유 루트(System default 실행이 쓰는 홈)의 같은 항목을 가리키는 링크로 둔다([`share`]).
//! 어느 항목을 나눌지, 로그인을 어떻게 실행할지, 공유 루트가 어디인지는 각 제품 플러그인이 정한다.
//!
//! 저장 배치(`AccountStore::new`에 넘기는 `<데이터>/accounts` 아래):
//!
//! - `accounts.json`: 기본 계정과 행 목록. 목록은 이 파일의 행만 읽는다.
//! - `<id>/`: 계정 홈. 계정 추가는 이 경로를 먼저 만들고 거기서 로그인한다(로그인 뒤 옮기지 않는다).
//! - `.staging/<job>/`: 재인증 로그인 자리. 성공한 뒤에만 인증 항목을 계정 홈으로 옮긴다.
//! - `.names/<sha256>`: 진행 중인 추가의 이름 예약.
//! - `.jobs/<job>.json`·`.jobs/<job>.lock`: 진행 중 작업의 내용과 잠금. 복구는 이 표지로 살아 있는
//!   작업의 자원을 보호한다.
//! - `.lock`: 저장소 잠금(OS 권고 잠금). 메타데이터 읽기·쓰기와 작업 표지 변경은 이 잠금 아래 직렬이다.
//! - `.home-locks/<id>.lock`: 계정 홈 잠금. 같은 홈의 링크 점검·수리, 홈 회수를 직렬화한다.
//!   잠금 순서는 저장소 잠금 → 홈 잠금 한 방향이다.
//!
//! 불변식과 그 시험:
//!
//! - 추가는 메타데이터 행 게시 뒤에만 `Done`이고, 실패·취소면 홈을 회수하고 목록은 그대로다
//!   (`tests_login::publish_failure_reclaims_home_and_keeps_list` 등).
//! - 재인증은 로그인 성공 뒤 준비 단계가 모두 끝나야 기존 인증을 바꾼다
//!   (`tests_login::reauth_*`).
//! - 기본 계정은 지울 수 없다(`tests_store::delete_default_is_blocked`).
//! - 계정 홈의 공유 항목은 공유 루트를 가리키는 링크이고, 링크 자리의 실제 파일·폴더는
//!   지우거나 덮지 않고 보고한다(`tests_share`).
//! - 비밀(토큰)은 어느 타입에도 필드가 없다. 인증 파일은 옮기기만 하고 읽지 않는다.

mod faults;
mod fsio;
mod jobs;
mod login;
mod model;
mod paths;
mod recover;
mod share;
mod store;

#[cfg(test)]
mod tests_login;
#[cfg(test)]
mod tests_recover;
#[cfg(test)]
mod tests_share;
#[cfg(test)]
mod tests_store;
#[cfg(test)]
mod tests_support;

pub use jobs::{LoginJobs, TransitionError};
pub use login::{
    AddDone, AddEnd, AddJob, BeginError, ProcessMark, ReauthJob, ReauthStore, SpawnState,
};
pub use model::{
    AccountArg, AccountId, AccountList, AccountRef, AccountRow, AccountStatus, AddError, Cleanup,
    CleanupReason, CorruptRule, DefaultAccount, DeleteError, Deleted, DiscardError, FailReason,
    JobId, LoginFailure, LoginJob, LoginKind, LoginOutcome, LoginState, ResumeTargets, RunFailure,
    SYSTEM_DEFAULT_ARG, Step, StoreError, is_account_id, normalize_name,
};
pub use paths::{PathRejected, RejectWhy, checked_rel, home_local_path};
pub use recover::{DeferReason, JobResources, Liveness, RecoverReport};
pub use share::{
    ShareError, ShareItem, ShareReady, ShareReport, ShareSpec, ShareState, UnsharedReason,
};
pub use store::{AccountStore, HomeLock, StatusFn};
