# Tasty 공식 플러그인

[Tasty](https://github.com/tasty-terminal/tasty) 개발자가 만들어 제공하는 플러그인의 소스 레포다. 공개 레포다.

## 역할

- 공식 플러그인의 소스, 빌드, 릴리스를 맡는다.
- 플러그인 프로토콜, 매니페스트, SDK의 정본은 본체 레포에 있다. 계약을 바꿔야 하면 본체 레포에서 먼저 바꾼다.
- 플러그인은 별도 OS 프로세스로 실행되며 본체 바이너리와 링크되지 않는다.

플러그인 소스는 `crates/`에, 플러그인 문서는 `docs/plugins/`에 있다.

## 버전 정책

- 레포 릴리스는 `VERSION`의 semver로 `v*` 태그(`v` + `VERSION`)를 찍는다. 태그의 Release가 곧 정식 Release이고, Tasty 릴리스를 기다리는 승격 단계는 없다(2026-12-28 결정).
- 플러그인 빌드 결과가 바뀌면 그 플러그인의 패치 버전을 하나 올린다. 크레이트 `Cargo.toml`과 `tasty-plugin.toml`의 `version`은 같이 움직인다.
- Rust 주석(문서 주석 포함)만 바뀐 것은 빌드 결과 변경이 아니므로 올리지 않는다(2026-12-28 결정). 문자열, `#[doc = ...]` 속성, `include_str!`·`include_bytes!`로 읽는 파일은 내용이다. 문서 주석을 실행 파일에 넣는 매크로(clap derive 등)를 들이면 이 규칙을 다시 정한다.
- 기준 tasty 커밋을 옮기면 바뀐 tasty 크레이트가 의존 폐포에 든 플러그인을 올린다. 이때 바뀐 crates.io 항목은 다음 항목을 따른다.
- `Cargo.lock`의 crates.io 크레이트가 바뀌어도 그 크레이트가 의존 폐포에 든 플러그인의 패치 버전을 올린다. 한 릴리스 안의 여러 lock 변경은 한 번만 올린다.
- 아카이브 내용(루트 고지 세트, 루트와 `crates/` 바로 아래의 `.gitattributes`, 아카이브를 정하는 패키징 코드)과 빌드 설정(릴리스 프로필 `dist`의 상속 사슬에 든 `[profile.*]`, `rust-toolchain.toml`, `.cargo/config.toml`)이 바뀌면 아카이브가 있는 플러그인 전부를 올리고, 한 릴리스 안에서는 한 번만 올린다. 루트 `[patch]` 항목 변경은 `Cargo.lock`에 보이는 원천 변경으로 판정한다(lock이 같으면 올리지 않는다). path `[patch]`는 커밋하지 않는다.
- 검사는 `scripts/check-plugin-version-bump.sh`(git 훅)와 `.github/workflows/plugin-version-check.yml`(`v*` 태그 push와 수동 실행에서만)이 한다. 자세한 규칙은 [docs/branching.md](docs/branching.md)와 [docs/ci.md](docs/ci.md#plugin-version-check)에 있다.

## 빌드와 검사

- 개발 중 빌드와 검사는 debug 프로필로 한다. release·dist 빌드와 검사 CI는 `v*` 태그를 push해 릴리스할 때만 돈다(2026-12-27 결정). 릴리스 후보를 확인하는 `release.yml` 수동 실행은 릴리스 절차에 든다.
- 브랜치 push와 PR에서는 CI가 돌지 않는다. 개발 중에는 로컬 훅(`scripts/dev-setup.sh`로 켠다)과 `scripts/check.sh`가 유일한 검사다.

## Git 규칙

- 커밋 형식과 단위는 [커밋 컨벤션](https://github.com/tasty-terminal/tasty/blob/develop/docs/dev-guide/commit-convention.md)을 따른다.
- `--no-verify`를 쓰지 않는다. 훅이 막으면 우회하지 말고 고치거나 보고한다.
- 에이전트가 쓰는 로컬 설정·작업 폴더(`.gitignore`가 제외한다)는 git에 넣지 않는다. 로컬 경로와 로컬 작업 문서를 이 레포에 적지 않는다.
