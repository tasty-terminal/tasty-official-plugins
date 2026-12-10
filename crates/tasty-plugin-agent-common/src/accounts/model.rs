//! 계정 모델 타입과 이름·ID 규칙.
//!
//! 어느 타입에도 비밀(토큰)을 담을 필드가 없다. 로그인 실패 사유도 구조화된 공개 값뿐이라
//! 제품 CLI의 출력 문자열이 공통 응답·로그로 흘러갈 길이 없다.

use std::fmt;
use std::path::PathBuf;

/// 세션 메타와 복원 명령에서 System default를 나타내는 값. 계정 ID는 16진 32자라 겹치지 않는다.
pub const SYSTEM_DEFAULT_ARG: &str = "system";

/// ID(128비트)의 16진 길이.
const ID_HEX_LEN: usize = 32;

/// 계정 ID 형식(소문자 16진 32자)인가. 경로에 쓰기 전에 이 검사를 지나야 한다.
pub fn is_account_id(value: &str) -> bool {
    value.len() == ID_HEX_LEN
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// 바이트 수만큼의 OS 난수를 소문자 16진수로 돌려준다.
pub(crate) fn random_hex(bytes: usize) -> std::io::Result<String> {
    let mut buf = vec![0u8; bytes];
    getrandom::fill(&mut buf).map_err(|e| std::io::Error::other(e.to_string()))?;
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

/// 계정 ID. 생성 때 한 번 정하고 바꾸지 않는다.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AccountId(String);

impl AccountId {
    /// 형식을 지난 값만 받는다.
    pub fn parse(value: &str) -> Option<AccountId> {
        is_account_id(value).then(|| AccountId(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub(crate) fn generate() -> std::io::Result<AccountId> {
        random_hex(ID_HEX_LEN / 2).map(AccountId)
    }
}

impl fmt::Display for AccountId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// 로그인 작업 ID. 계정 ID와 같은 형식이다.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct JobId(String);

impl JobId {
    pub fn parse(value: &str) -> Option<JobId> {
        is_account_id(value).then(|| JobId(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub(crate) fn generate() -> std::io::Result<JobId> {
        random_hex(ID_HEX_LEN / 2).map(JobId)
    }
}

impl fmt::Display for JobId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// 계정 상태. 저장하지 않고 목록을 만들 때 제품 콜백이 채운다.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountStatus {
    Ready,
    Expired,
    Unreadable,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountRow {
    pub id: AccountId,
    pub name: String,
    pub status: AccountStatus,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DefaultAccount {
    SystemDefault,
    Account(AccountId),
}

/// 목록 응답 `{default, rows[]}`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountList {
    pub default: DefaultAccount,
    pub rows: Vec<AccountRow>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoginKind {
    Add { name: String },
    Reauth { id: AccountId },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoginState {
    SigningIn,
    Cancelled,
    Failed(FailReason),
    Done,
}

impl LoginState {
    /// 끝 상태인가(`SigningIn`만 아니다).
    pub fn is_terminal(&self) -> bool {
        !matches!(self, LoginState::SigningIn)
    }
}

/// 메모리 표([`super::LoginJobs`])의 한 작업.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoginJob {
    pub job_id: JobId,
    pub kind: LoginKind,
    pub state: LoginState,
    /// 취소가 요청됐는가. `SigningIn`에서만 표시된다. 로그인 프로세스 종료는 제품 몫이다.
    pub cancel_requested: bool,
}

/// 제품이 `finish_*`에 넘기는 로그인 결과. 제품은 로그인 자식의 종료를 기다린 뒤 부른다.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoginOutcome {
    Success,
    Cancelled,
    Failed(LoginFailure),
}

/// 로그인 실패의 공개 사유. CLI 출력 문자열을 담을 필드를 두지 않는다.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoginFailure {
    Exited { code: Option<i32> },
    Timeout,
    SpawnFailed,
    Unsupported,
}

/// 실패가 난 단계.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    CreateDir,
    Lock,
    ReadMeta,
    WriteMeta,
    SyncDir,
    WriteMarker,
    ReadMarker,
    Reserve,
    CreateHome,
    CreateStaging,
    Share,
    Prepare,
    PrepareTemp,
    Replace,
    Random,
}

/// 정리 실패의 종류.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CleanupReason {
    /// 제품의 자격 증명 정리 콜백이 실패했다. 홈은 지우지 않았다.
    Discard,
    /// 홈 폴더를 지우지 못했다.
    RemoveDir,
    /// 재인증 임시 파일을 지우지 못했다.
    RemoveTemp,
}

/// 메타데이터 무결성 규칙. 어기면 읽기도 쓰기도 하지 않는다.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CorruptRule {
    /// JSON 형식이 아니거나 필드가 다르다.
    Format,
    /// 모르는 판이다.
    Version,
    /// 계정 ID 형식이 아니다.
    BadId,
    DuplicateId,
    /// 이름이 정규화한 값과 다르거나 비었다.
    NameNotNormalized,
    DuplicateName,
    /// 기본 계정이 행에 없다.
    UnknownDefault,
    /// 파일이 상한보다 크다.
    TooLarge,
}

/// 로그인 작업의 실패 사유.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FailReason {
    /// 저장 방식이 이 확정 순서를 지원하지 않는다(OS 키 저장소의 재인증).
    Unsupported,
    LoginFailed(LoginFailure),
    NameDuplicate,
    AccountMissing,
    /// `message`는 OS 오류 메시지, `path`는 저장소가 만든 경로뿐이다.
    Io {
        step: Step,
        path: PathBuf,
        message: String,
    },
    /// 행이 게시되지 않은 홈(또는 재인증 임시 파일)을 정리하지 못했다. 다음 복구가 다시 한다.
    CleanupFailed {
        reason: CleanupReason,
        left: Vec<PathBuf>,
    },
    /// 재인증 교체 단계 도중 실패. 항목 사이 교체는 원자적이지 않다.
    PartialReplace {
        replaced: Vec<String>,
        failed: Vec<String>,
    },
    PathRejected(super::PathRejected),
    /// 행 게시 결과를 모른다. 홈과 이름 예약을 남겼고 다음 복구가 판정한다.
    OutcomeUnknown {
        home: PathBuf,
    },
    StoreCorrupt {
        rule: CorruptRule,
    },
    /// 새 홈의 공유 구성이 실패했다.
    Share(super::ShareError),
    /// 시험의 중단 주입. 그 자리에서 프로세스가 죽은 것처럼 남은 정리를 하지 않았다.
    #[cfg(test)]
    InjectedCrash,
}

impl FailReason {
    /// 중단 주입 자리의 결과. 일반 빌드에서는 주입이 없어 쓰이지 않는다.
    pub(crate) fn crashed() -> FailReason {
        #[cfg(test)]
        {
            FailReason::InjectedCrash
        }
        #[cfg(not(test))]
        {
            FailReason::Io {
                step: Step::Lock,
                path: PathBuf::new(),
                message: "interrupted".to_owned(),
            }
        }
    }

    pub(crate) fn io(step: Step, path: impl Into<PathBuf>, err: &std::io::Error) -> FailReason {
        FailReason::Io {
            step,
            path: path.into(),
            message: err.to_string(),
        }
    }
}

impl From<StoreError> for FailReason {
    fn from(err: StoreError) -> FailReason {
        match err {
            StoreError::Corrupt { rule } => FailReason::StoreCorrupt { rule },
            StoreError::Io {
                step,
                path,
                message,
            } => FailReason::Io {
                step,
                path,
                message,
            },
            StoreError::NotReplaced { path, message } => FailReason::Io {
                step: Step::WriteMeta,
                path,
                message,
            },
            StoreError::WriteUnknown { path, message } => FailReason::Io {
                step: Step::SyncDir,
                path,
                message,
            },
            StoreError::AccountMissing => FailReason::AccountMissing,
        }
    }
}

/// 계정 실행이 거절되는 사유. 쓰는 곳은 제품이다.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunFailure {
    Expired(AccountId),
    Unreadable(AccountId),
    Missing(AccountId),
    RemoteMissing { id: AccountId, host: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddError {
    NameEmpty,
    NameDuplicate,
}

/// 메타데이터 저장 오류.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoreError {
    Io {
        step: Step,
        path: PathBuf,
        message: String,
    },
    Corrupt {
        rule: CorruptRule,
    },
    /// 교체(rename) 전에 실패했다. 파일은 그대로다.
    NotReplaced {
        path: PathBuf,
        message: String,
    },
    /// 교체 뒤 디렉터리 동기화가 실패해 결과를 모른다. 호출자는 목록을 다시 읽어 확인한다.
    WriteUnknown {
        path: PathBuf,
        message: String,
    },
    /// 없는 계정 ID다.
    AccountMissing,
}

impl StoreError {
    pub(crate) fn io(step: Step, path: impl Into<PathBuf>, err: &std::io::Error) -> StoreError {
        StoreError::Io {
            step,
            path: path.into(),
            message: err.to_string(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeleteError {
    /// 기본 계정은 지울 수 없다.
    DefaultBlocked,
    Missing,
    /// 행 제거가 디스크에 남았는지 모른다. 홈은 남겼다.
    OutcomeUnknown {
        home: PathBuf,
    },
    Store(StoreError),
}

/// 행을 지운 뒤 홈 정리 결과.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cleanup {
    Complete,
    /// 행은 지워졌고 정리는 다음 복구가 다시 한다. 호출자는 정리 완료로 표시하지 않는다.
    Pending {
        reason: CleanupReason,
        left: Vec<PathBuf>,
    },
}

/// `delete`의 성공값.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Deleted {
    pub cleanup: Cleanup,
}

/// 제품의 자격 증명 정리 콜백 오류. 자유 문자열을 두지 않는다(콜백의 메시지에 섞인 비밀이 로그나
/// 실패값으로 나가지 않게). 자세한 내용은 제품이 자기 쪽에서 남긴다.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiscardError {
    pub kind: std::io::ErrorKind,
}

/// 명령·세션 메타에 쓰는 계정 값. 문자열과 왕복한다.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AccountArg {
    SystemDefault,
    Id(AccountId),
}

impl AccountArg {
    pub fn parse(value: &str) -> Option<AccountArg> {
        if value == SYSTEM_DEFAULT_ARG {
            return Some(AccountArg::SystemDefault);
        }
        AccountId::parse(value).map(AccountArg::Id)
    }

    pub fn as_arg(&self) -> &str {
        match self {
            AccountArg::SystemDefault => SYSTEM_DEFAULT_ARG,
            AccountArg::Id(id) => id.as_str(),
        }
    }
}

/// 표시용 계정 참조.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AccountRef {
    SystemDefault,
    Account { id: AccountId, name: String },
}

impl AccountRef {
    /// 목록에서 이름을 채운다. 행이 없으면 `None`.
    pub fn resolve(arg: &AccountArg, list: &AccountList) -> Option<AccountRef> {
        match arg {
            AccountArg::SystemDefault => Some(AccountRef::SystemDefault),
            AccountArg::Id(id) => {
                list.rows
                    .iter()
                    .find(|row| &row.id == id)
                    .map(|row| AccountRef::Account {
                        id: row.id.clone(),
                        name: row.name.clone(),
                    })
            }
        }
    }
}

/// 재개 대상 선택. 쓰는 곳은 제품이다.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResumeTargets {
    pub host: Option<String>,
    pub current: AccountRef,
    pub choices: Vec<AccountRef>,
}

/// 이름을 정규화한다: 제어 문자를 공백으로, 앞뒤 공백을 자르고, 연속 공백을 하나로.
/// 돌려주는 값은 (표시 이름, 중복 판정 키). 키는 표시 이름의 소문자다. 유니코드 정규화는 하지 않는다.
pub fn normalize_name(raw: &str) -> Result<(String, String), AddError> {
    let mut display = String::with_capacity(raw.len());
    let mut pending_space = false;
    for c in raw.chars() {
        if c.is_control() || c.is_whitespace() {
            pending_space = !display.is_empty();
            continue;
        }
        if pending_space {
            display.push(' ');
            pending_space = false;
        }
        display.push(c);
    }
    if display.is_empty() {
        return Err(AddError::NameEmpty);
    }
    let key = display.to_lowercase();
    Ok((display, key))
}
