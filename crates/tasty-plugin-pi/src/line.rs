//! 새 터미널의 대화형 셸에 보내 pi를 띄우는 한 줄을 만든다.
//!
//! 줄은 POSIX 셸 문법이다. 서브셸 안에서 자동 export를 끄고, 마지막 실행은 `exec env`로 한다.
//! `exec`하면 pi가 서브셸 프로세스를 대신해 전경 프로세스 그룹의 대표가 된다. 그러지 않으면 여러
//! 명령이 든 Bash 서브셸이 대표로 보여 호스트가 pi를 셸로 읽는다. 환경 값과 토큰은 셸 대입이 아니라
//! `env`로 정하므로 바깥 셸의 `readonly`·export 상태와 무관하게 pi가 받는 환경이 정해진다.
//!
//! 프롬프트 본문은 줄에 넣지 않고 파일로 넘긴다. 명령 치환은 끝 줄바꿈을 지우므로 표지 한 글자를
//! 붙여 읽고 그 한 글자만 뗀다. 파일 읽기가 성공했을 때만 pi를 실행하고, 읽은 직후 그 파일을 지운다.
//! 지우기에 실패해도 pi는 뜬다(`|| :`가 바깥 셸에서 이어진 `set -e`를 막는다). 그 오류는 터미널에 보인다.

use std::borrow::Cow;

/// 서브셸 안에서만 쓰는 프롬프트 변수 이름. export하지 않고 `env`가 만드는 pi 환경에도 넣지 않는다.
pub(crate) const PROMPT_VAR: &str = "__tasty_pi_prompt";

/// pi 환경의 `TASTY_SESSION_TOKEN`을 어떻게 정할지.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Token<'a> {
    /// 셸이 가진 값을 그대로 둔다(launch).
    Inherit,
    /// 새로 발급한 값으로 정한다.
    Set(&'a str),
    /// 값을 지운다. 발급에 실패한 자식이 셸 설정의 이전 토큰을 받지 않게 한다.
    Clear,
}

/// POSIX 작은따옴표 인용. 플랫폼 기본 함수는 Windows에서 `MSYSTEM` 유무로 방식이 바뀌므로 쓰지 않는다.
pub(crate) fn quote(value: &str) -> String {
    shell_escape::unix::escape(Cow::Borrowed(value)).into_owned()
}

/// 실행 줄 전체. 끝의 제출 CR 하나는 이 함수만 붙인다.
///
/// `env`는 (이름, 값) 순서대로 들어간다. `model_args`의 플래그는 고정 문자열이며 값은 셸 인용을 한다.
/// `prompt_path`가 있으면 그 파일 내용이 `--` 뒤의 첫 위치 인자가 된다.
pub(crate) fn render(
    token: Token<'_>,
    env: &[(&str, &str)],
    session_id: &str,
    model_args: &[(&'static str, String)],
    prompt_path: Option<&str>,
) -> String {
    let mut out = String::from("( set +a; ");
    if let Some(path) = prompt_path {
        let file = quote(path);
        out.push_str(&format!(
            "unset {PROMPT_VAR}; {PROMPT_VAR}=\"$(cat -- {file} && printf .)\" && \
             {{ rm -f -- {file} || :; "
        ));
    }
    out.push_str("exec env");
    match token {
        Token::Inherit => {}
        Token::Set(value) => {
            out.push_str(" TASTY_SESSION_TOKEN=");
            out.push_str(&quote(value));
        }
        Token::Clear => out.push_str(" -u TASTY_SESSION_TOKEN"),
    }
    for (name, value) in env {
        out.push(' ');
        out.push_str(name);
        out.push('=');
        out.push_str(&quote(value));
    }
    out.push_str(" pi --session-id ");
    out.push_str(&quote(session_id));
    for (flag, value) in model_args {
        out.push(' ');
        out.push_str(flag);
        out.push(' ');
        out.push_str(&quote(value));
    }
    if prompt_path.is_some() {
        out.push_str(&format!(" -- \"${{{PROMPT_VAR}%.}}\"; }}"));
    }
    out.push_str(" )\r");
    out
}

#[cfg(test)]
#[path = "line_tests.rs"]
pub(crate) mod tests;
