//! pi 확장 소스. pi가 확장으로 불러 들이면 상태를 `tasty pi hook`으로 보낸다.

/// 확장 폴더에 놓을 파일: (파일 이름, 내용). 시험 파일은 싣지 않는다.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the install command that writes these files is not part of the plugin yet"
    )
)]
pub(crate) const EXT_FILES: &[(&str, &str)] = &[
    ("index.ts", include_str!("ext/index.ts")),
    ("report.ts", include_str!("ext/report.ts")),
    ("reader.ts", include_str!("ext/reader.ts")),
    ("messages.ts", include_str!("ext/messages.ts")),
    ("watch.ts", include_str!("ext/watch.ts")),
];
