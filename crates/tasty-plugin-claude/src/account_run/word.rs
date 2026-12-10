//! 지원 셸 모두가 같은 바이트로 푸는 단어 인용. 계정 실행 줄([`super::line`])의 모든 값에 쓴다.
//!
//! 이 파일은 표준 라이브러리만 쓴다. 실행 파일을 직접 돌리는 통합 시험이 같은 규칙으로 줄을 만들려고
//! `#[path]`로 이 파일을 그대로 읽는다.

/// 값을 작은따옴표 구간으로 감싸되 `'`와 `\`는 작은따옴표 밖의 큰따옴표 단어(`"'"`·`"\\"`)로 낸다.
///
/// POSIX 셸(sh·bash·zsh, Windows Git Bash)은 작은따옴표 안의 모든 글자를 그대로 둔다. fish는 작은따옴표
/// 안에서도 `\\`와 `\'`를 해석하므로 두 글자를 작은따옴표 밖으로 뺀다. 큰따옴표 안의 `\\`는 모든 셸이
/// 역슬래시 하나로, `'`는 그대로 푼다. 인접한 인용 구간은 한 단어로 이어진다.
///
/// 제어 문자(줄바꿈·CR·탭·NUL 포함)가 든 값은 `None`이다. 줄바꿈은 셸 입력을 끝내고, 그 밖의 제어 문자는
/// 셸마다 다르게 다뤄 같은 바이트로 풀린다고 보장할 수 없다.
pub(crate) fn shell_word(value: &str) -> Option<String> {
    if value.chars().any(char::is_control) {
        return None;
    }
    let mut out = String::with_capacity(value.len() + 2);
    let mut quoted = false;
    for c in value.chars() {
        match c {
            '\'' | '\\' => {
                if quoted {
                    out.push('\'');
                    quoted = false;
                }
                out.push_str(if c == '\'' { "\"'\"" } else { "\"\\\\\"" });
            }
            _ => {
                if !quoted {
                    out.push('\'');
                    quoted = true;
                }
                out.push(c);
            }
        }
    }
    if quoted {
        out.push('\'');
    }
    if out.is_empty() {
        out.push_str("''");
    }
    Some(out)
}
