//! pi 확장 소스. pi가 확장으로 불러 들이면 상태를 `tasty pi hook`으로 보고하고, 자식 에이전트의 알림을 부모 pi 대화로 전달한다.

/// 패키지 폴더에 쓸 확장 파일: (파일 이름, 내용). 시험 파일은 싣지 않는다.
pub(crate) const EXT_FILES: &[(&str, &str)] = &[
    ("index.ts", include_str!("ext/index.ts")),
    ("context.ts", include_str!("ext/context.ts")),
    ("report.ts", include_str!("ext/report.ts")),
    ("reader.ts", include_str!("ext/reader.ts")),
    ("messages.ts", include_str!("ext/messages.ts")),
    ("watch.ts", include_str!("ext/watch.ts")),
];
