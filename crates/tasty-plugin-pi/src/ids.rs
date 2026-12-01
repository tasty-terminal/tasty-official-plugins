//! 실행마다 새로 만드는 값(세대와 세션 id)과 세대 형식 판정.

/// 세대. 같은 surface의 이전 pi 실행과 구분하는 64비트 OS 난수를 소문자 16진수 16자로 돌려준다.
pub(crate) fn new_generation() -> std::io::Result<String> {
    let mut buf = [0u8; 8];
    getrandom::fill(&mut buf).map_err(|e| std::io::Error::other(e.to_string()))?;
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

/// 세대 형식(소문자 16진수 16자)인지 본다. hook 보고의 `--gen`이 이 형식이 아니면 처리하지 않는다.
pub(crate) fn is_generation(value: &str) -> bool {
    value.len() == 16
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// pi `--session-id`에 넘길 새 세션 id(UUID v4, 소문자).
pub(crate) fn new_session_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_lower_hex(value: &str, len: usize) -> bool {
        value.len() == len
            && value
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    }

    /// pi 1.7.0이 `--session-id`로 받는 형식: 8-4-4-4-12의 16진수와 하이픈. v4는 셋째 묶음이 4로 시작하고
    /// 넷째 묶음이 8·9·a·b로 시작한다.
    fn is_uuid_v4(value: &str) -> bool {
        let parts: Vec<&str> = value.split('-').collect();
        parts.len() == 5
            && [8, 4, 4, 4, 12]
                .iter()
                .zip(&parts)
                .all(|(len, part)| is_lower_hex(part, *len))
            && parts[2].starts_with('4')
            && parts[3].starts_with(['8', '9', 'a', 'b'])
    }

    #[test]
    fn a_generation_is_sixteen_lower_hex_digits_and_each_call_differs() {
        let a = new_generation().unwrap();
        let b = new_generation().unwrap();
        assert!(is_lower_hex(&a, 16), "{a}");
        assert!(is_lower_hex(&b, 16), "{b}");
        assert_ne!(a, b);
    }

    #[test]
    fn a_session_id_is_a_lower_case_uuid_v4_and_each_call_differs() {
        let a = new_session_id();
        let b = new_session_id();
        assert!(is_uuid_v4(&a), "{a}");
        assert!(is_uuid_v4(&b), "{b}");
        assert_ne!(a, b);
        assert!(
            !is_uuid_v4("01a12f74-dab9-7a00-8000-0123456789ab"),
            "v7 shape"
        );
        assert!(
            !is_uuid_v4("01A12F74-DAB9-4A00-8000-0123456789AB"),
            "upper case"
        );
    }
}
