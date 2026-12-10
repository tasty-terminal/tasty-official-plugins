//! 계정 홈 안의 상대 경로 검사.
//!
//! 두 단계다. 어휘 검사([`checked_rel`])는 문자열만 보고 홈 밖으로 나가거나 플랫폼마다 다르게
//! 풀리는 경로를 막는다. 링크 검사([`home_local_path`])는 홈부터 구성 요소를 하나씩 보고
//! 링크·정션을 거치는 경로를 막는다(공유 루트에 쓰지 않게).

use std::path::{Component, Path, PathBuf};

use super::fsio;

/// 거절된 경로와 사유. `item`은 호출자가 넘긴 상대 경로다.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathRejected {
    pub item: String,
    pub why: RejectWhy,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RejectWhy {
    Empty,
    /// `\`·`:`·NUL이 있다(Windows 구분자, 드라이브 상대 경로, 대체 데이터 스트림).
    ForbiddenChar,
    /// 빈 조각(앞·끝·연속 `/`).
    EmptySegment,
    /// `.` 또는 `..` 조각.
    DotSegment,
    /// 플랫폼 해석이 일반 이름 조각만 내지 않는다(루트·접두사).
    NotPlain,
    /// 이름 하나여야 하는데 조각이 여럿이다.
    NotSingle,
    /// 이 경로가 링크·정션을 거친다.
    Link {
        at: PathBuf,
    },
    /// 일반 파일이어야 하는데 아니다.
    NotFile {
        at: PathBuf,
    },
    /// 검사 중 파일시스템 오류.
    Io {
        at: PathBuf,
        message: String,
    },
    /// 항목 목록이 비었다.
    NoItems,
}

impl PathRejected {
    pub(crate) fn new(item: &str, why: RejectWhy) -> PathRejected {
        PathRejected {
            item: item.to_owned(),
            why,
        }
    }
}

/// 어휘 검사. `/`로만 나눈 조각 목록을 돌려준다.
pub fn checked_rel(rel: &str) -> Result<Vec<&str>, PathRejected> {
    if rel.is_empty() {
        return Err(PathRejected::new(rel, RejectWhy::Empty));
    }
    if rel.contains(['\\', ':', '\0']) {
        return Err(PathRejected::new(rel, RejectWhy::ForbiddenChar));
    }
    let segments: Vec<&str> = rel.split('/').collect();
    for seg in &segments {
        if seg.is_empty() {
            return Err(PathRejected::new(rel, RejectWhy::EmptySegment));
        }
        if *seg == "." || *seg == ".." {
            return Err(PathRejected::new(rel, RejectWhy::DotSegment));
        }
    }
    // 조각 검사를 지난 뒤 플랫폼 해석이 끼어들지 않았는지 한 번 더 본다.
    let components: Vec<Component<'_>> = Path::new(rel).components().collect();
    if components.len() != segments.len()
        || !components.iter().all(|c| matches!(c, Component::Normal(_)))
    {
        return Err(PathRejected::new(rel, RejectWhy::NotPlain));
    }
    Ok(segments)
}

/// 이름 하나(경로 구성 요소 하나)인지 검사한다.
pub(crate) fn checked_name(name: &str) -> Result<&str, PathRejected> {
    let segments = checked_rel(name)?;
    if segments.len() != 1 {
        return Err(PathRejected::new(name, RejectWhy::NotSingle));
    }
    Ok(segments[0])
}

/// `base` 아래 `rel`을 가리키는 경로. 어휘 검사를 지나고, `base`부터 있는 구성 요소마다
/// 링크·정션이 아니어야 한다. 없는 구성 요소부터는 링크일 수 없으므로 거기서 멈춘다.
///
/// 계정 홈을 준비하는 제품 콜백은 쓰기 전에 이 함수를 거친 경로에만 쓴다.
pub fn home_local_path(base: &Path, rel: &str) -> Result<PathBuf, PathRejected> {
    let segments = checked_rel(rel)?;
    match std::fs::symlink_metadata(base) {
        Ok(m) if fsio::is_link(&m) => {
            return Err(PathRejected::new(
                rel,
                RejectWhy::Link {
                    at: base.to_path_buf(),
                },
            ));
        }
        Ok(_) => {}
        Err(e) => {
            return Err(PathRejected::new(
                rel,
                RejectWhy::Io {
                    at: base.to_path_buf(),
                    message: e.to_string(),
                },
            ));
        }
    }
    let mut path = base.to_path_buf();
    let mut exists = true;
    for seg in segments {
        path.push(seg);
        if !exists {
            continue;
        }
        match std::fs::symlink_metadata(&path) {
            Ok(m) if fsio::is_link(&m) => {
                return Err(PathRejected::new(rel, RejectWhy::Link { at: path }));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => exists = false,
            Err(e) => {
                return Err(PathRejected::new(
                    rel,
                    RejectWhy::Io {
                        message: e.to_string(),
                        at: path,
                    },
                ));
            }
        }
    }
    Ok(path)
}
