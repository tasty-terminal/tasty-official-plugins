# pi (`com.tasty.pi`)

- **Status**: Implemented
- **주체**: AI Agent / 로컬 사용자 (`tasty pi` CLI · IPC)
- **배포/통합**: cli + ipc_namespace + 멀티에이전트 — [plugins 개념](https://github.com/tasty-terminal/tasty/blob/develop/docs/concepts/plugins.md). 매니페스트의 `bundle = true`를 `scripts/release-meta.sh`가 릴리스 메타데이터에 기록한다. 본체가 이 릴리스를 잠금 파일과 번들 목록에 반영하면 전체 설치 패키지에 포함된다.
  - 이전 릴리스 v0.1.9를 사용하는 본체에서는 pi 플러그인을 따로 설치한다. 플러그인을 동봉해도 pi CLI 설치와 확장 설정은 별개다.
- **코드**: `crates/tasty-plugin-pi/`
- **화면**: 없음 — CLI/IPC 실행 관리 플러그인 (headless).
- **검증한 pi 판**: pi 코딩 에이전트(`@earendil-works/pi-coding-agent`) 1.7.0. 확장 API와 패키지 명령(`pi install`·`pi list`·`pi remove`)을 이 판에서 확인했다. 다른 판은 보장하지 않는다([한계와 보장 밖](#한계와-보장-밖)).

> CLI·IPC로 자식 프로세스를 실행하고 관리하는 예제다. [플러그인 개발](https://github.com/tasty-terminal/tasty/blob/develop/docs/dev-guide/plugin-development.md#cli--ipc-namespace)을 참고한다.

## 부모의 완료 수신 채널

자식 pi의 턴 종료·입력 대기·터미널 셸 종료와 저장한 턴 결과의 안내는 caller surface의 `<parent_home>/notify/<caller_surface>.log`에 한 줄로 기록한다. 자식 CLI 종류로 경로를 바꾸지 않는다. 줄의 종류는 `crates/tasty-plugin-pi/src/notice.rs`의 `NoticeKind`이고, 종류마다 타입 표지가 붙는다(`NoticeKind::notice_type`). 문구의 정본은 `lang/*.toml`의 `[pi.notify]`다. 로그 형식과 reader 계약은 [완료 알림 로그](https://github.com/tasty-terminal/tasty/blob/develop/docs/dev-guide/external-interaction.md#child-완료-알림--completion-log)를 따른다.

- 턴 종료·입력 대기·종료 줄은 작업 성공을 뜻하지 않는다. 부모는 결과를 직접 확인한다. pi 부모가 받는 결과 줄은 [결과 반환](#결과-반환)에 있다.
- 줄을 쓸지는 `spawn`·`tell`이 건 완료 훅이 실행하는 내부 명령 `tasty pi notify-done`이 정한다(`src/notify.rs`의 `handle_notify_done`). 판정과 다시 걸기는 Claude·Codex 플러그인과 같은 공용 `completion_gate`(`crates/tasty-plugin-agent-common/src/completion_gate.rs`의 `evaluate`·`decide`·`finish`)가 맡는다. 경우별 동작은 `src/gate_tests.rs`의 시나리오 시험이 고정한다.
- 턴 종료 줄과 입력 대기 줄은 자식 pi에 Tasty 확장이 실려 있어야 나온다([확장이 실려야 하는 것](#확장이-실려야-하는-것)).
- 종료 줄은 pi가 아니라 그 터미널의 셸이 끝날 때 쓴다. 완료 그룹에는 호스트 내장 이벤트 `process-exit` 훅이 들어 있어서(`src/notify.rs`의 `HOOK_EVENTS`, `arm_spawn`) 확장이 실리지 않은 자식에서도 훅 등록이 성공했다면 셸이 끝날 때 종료 줄이 쓰일 수 있다. pi만 끝나고 셸이 살아 있으면 종료 줄은 없다. pi의 정상 종료는 턴 종료와 같은 발화로 알린다(`gate_tests.rs`의 `a_quit_during_a_turn_then_the_shell_exit`, `a_quit_without_a_turn_follows_the_arm_made_before_it`, `spawn_notices_its_first_turn_once_and_an_exit_after_the_hook_is_set`).
- 부모가 pi이면 이 로그를 [부모 pi의 알림 전달](#부모-pi의-알림-전달)이 읽어 대화에 넣는다. 부모가 Claude이면 [Claude 완료 알림 mod](../claude/notify-mod.md)가 읽는다.

## Tasty 자식에서 지우는 세션 변수

매니페스트 `[contributes.strip_inherited_env]`로 `PI_SESSION_ID`·`PI_SESSION_FILE`·`PI_PROVIDER`·`PI_MODEL`·`PI_REASONING_LEVEL`·`PI_CODING_AGENT` 여섯 이름을 선언한다. pi는 bash 도구 자식에 자기 세션 값을 이 이름들로 넣는다. pi 도구가 Tasty를 띄우면 이 값이 새 터미널에 남아, 그 안의 pi나 셸이 바깥 pi 세션의 값을 물려받는다. 이 플러그인이 설치·활성이면 Tasty는 터미널 셸·훅·작업 자식에서 이 값을 지운다([선언 형식과 적용 조건](https://github.com/tasty-terminal/tasty/blob/develop/docs/dev-guide/plugin-development.md#상속-환경변수-제거-contributesstrip_inherited_env)). 플러그인을 비활성화하거나 제거하면 지우지 않는다.

- `PI_CODING_AGENT_DIR` 등 사용자 설정 값은 지우지 않는다. 사용자가 고른 agent dir을 그 터미널의 pi가 그대로 써야 한다.
- `AI_AGENT`는 지우지 않는다. pi 전용 이름이 아니어서 이름째 지우면 사용자나 다른 도구가 넣은 값도 지워진다.
- 정본은 매니페스트의 그 절과 그 위 주석, 시험 `a_new_terminal_drops_exactly_the_six_pi_variables`(`src/manifest_tests.rs`)다.

## 목적

**pi 코딩 에이전트를 Tasty 안에서 띄우고, 지시하고, 상태를 받는** 통합이다. [claude](../claude/index.md)·[codex](../codex/index.md) 플러그인과 같은 부모-자식 구조를 쓴다. 부모 surface가 자식 pi를 spawn하고, tell로 지시하고, 완료 알림 로그로 턴 종료를 받는다. pi가 부모일 때는 자식(pi·Claude·Codex)의 알림을 pi 대화로 받는다.

## 명령

`tasty pi <명령>`의 인자와 설명은 매니페스트 `[[contributes.cli]]`가 정본이다. 여기에는 인자 표를 옮기지 않는다. `tasty pi <명령> --help`로 본다. 각 명령이 가는 IPC 메서드는 `src/main.rs`의 `route`·`dispatch`와 시험 `each_declared_command_reaches_its_fixed_host_method`가 고정한다. 명령마다 `--help`의 `Output:` 절(번역문은 `출력:` 등)이 출력 형식과 다음 명령에 넘길 필드를 적는다. 정본은 매니페스트의 `description`이다.

| 명령 | 하는 일 |
|---|---|
| `launch` | 새 workspace의 터미널에 pi를 띄운다 |
| `spawn` | 부모 surface 아래 workspace에 자식 pi를 띄우고 부모의 완료 알림을 건다 |
| `tell` | pi가 도는 surface에 메시지를 보내고, 호출자가 있으면 완료 알림을 건다 |
| `result` | 저장한 턴 결과의 본문이나 목록을 읽는다 |
| `children` | 부모의 자식 목록 |
| `parent` | 자식 surface의 부모 |
| `state` | surface 하나의 상태 |
| `install` | Tasty 확장을 pi에 등록한다 |
| `uninstall` | 등록을 해제하고 확장 파일을 지운다 |
| `kill` | 자식 인덱스로 자식 surface를 닫는다 |

내부 명령 `hook`(pi 확장이 부르는 상태 보고)과 `notify-done`(완료 훅이 부르는 판정)은 사람이 부르는 명령이 아니다.

## 실행 (launch · spawn)

Pi 1.7.0에서 자식별 모델과 thinking 단계를 지정할 수 있다.

```sh
tasty pi spawn --surface 12 --workspace workers --model openai/gpt-5.4 --effort high --context-window 24000
```

- `pi.spawn`의 최상위 문자열 `model`·`effort`는 각각 Pi의 `--model`·`--thinking` 인자로 전달된다. 모델은 Pi가 ID 또는 패턴으로 해석한다. `effort`는 `off`, `minimal`, `low`, `medium`, `high`, `xhigh`, `max` 중 하나다. 모델 패턴에 thinking 접미사를 붙이고 `effort`도 지정하면 `effort`가 우선하며, Pi가 모델의 기능에 맞춰 실제 단계를 조정한다. 옵션을 생략하면 Pi의 기본 선택을 따른다. 대화가 세션 파일에 저장되면 Pi가 모델과 실제 thinking 단계를 기록하고, 같은 세션을 열 때 복원한다.
- 최상위 `context_window` 또는 `--context-window`에는 양의 정수를 준다. 해당 Pi 환경에 이 플래그를 지원하는 Tasty 확장이 설치·활성화되어 있어야 한다. 확장이 선택된 실제 모델의 한도를 해당 세션에서만 낮춘다. Pi는 이 한도를 요청의 출력 예산과 자동 압축 판단에 사용한다. `spawn` 응답은 터미널 생성 결과이며, 확장 누락이나 적용할 수 없는 값은 이후 Pi 시작 과정에서 터미널에 표시된다. 적용 실패 시 확장은 시작 프롬프트의 전송을 막고 Pi를 종료한다. 모델 한도보다 큰 값, 한도를 알 수 없는 모델, 요청마다 실제 모델이 달라지는 가상 모델은 거절한다. 같은 실행에서 해당 세션을 다시 로드하면 옵션을 다시 적용한다. 모델을 바꾸거나 Pi를 종료하고 플래그 없이 세션을 열면 Pi의 모델 한도를 쓴다.
- `auto_compact_tokens`는 거절한다. Pi는 컨텍스트 한도와 기존 `compaction.reserveTokens` 설정으로 자동 압축 기준을 계산하며, 확장에 해당 기준을 세션 단위로 지정하는 API가 없다.

요청마다 세대와 pi 세션 id를 새로 만든다(`src/ids.rs`). 세대는 같은 surface의 이전 pi 실행과 지금 실행을 구분하는 값으로, surface meta와 실행 줄의 환경 변수(`src/start.rs`의 `GENERATION_META_KEY`·`GENERATION_ENV`)에 같은 값이 들어간다. 세션 id는 `pi --session-id`와 응답 `session_id`에 들어간다. 정본은 `src/start.rs`의 `handle_launch`·`handle_spawn`이다.

- **실행 줄**: 새 터미널의 대화형 셸에 한 줄을 보내 pi를 띄운다. 줄은 서브셸 안에서 `exec env …`로 pi를 실행한다. `exec`해야 pi가 전경 프로세스 그룹의 대표가 되어 호스트가 pi를 셸로 읽지 않고, `env`로 값을 정해야 바깥 셸의 `readonly`·export 상태와 무관하게 pi 환경이 정해진다(`src/line.rs`의 모듈 주석과 `render`, 시험 `src/line_tests.rs`).
- **프롬프트**: 첫 메시지는 줄에 넣지 않고 그 실행만의 임시 파일로 넘긴다. 실행 줄은 파일을 읽은 직후 지우고, 읽지 못하면 pi를 띄우지 않는다(`line.rs`의 `render`, 시험 `the_prompt_file_is_gone_once_the_line_has_read_it`). 실행 줄을 보내지 못한 실행의 파일은 플러그인이 바로 지우고(`start.rs`의 `settle_prompt`), 그래도 남은 파일은 10분 뒤 다음 프롬프트 파일을 만들 때나 플러그인을 시작할 때 지운다. 그래서 셸 기록으로 같은 실행 줄을 다시 실행하면 프롬프트 파일이 없어 pi가 뜨지 않는다. pi가 그대로 받을 수 없는 프롬프트는 호스트를 부르기 전에 거절한다(`start.rs`의 `prompt_text`, 문구 `[pi.prompt]`, 시험 `a_prompt_pi_cannot_take_as_is_is_refused_before_any_host_call`). `-x`처럼 `-`로 시작하는 첫 메시지는 `--task=-x`(launch)·`--prompt=-x`(spawn)처럼 등호로 붙이면 어느 Tasty에서든 통한다. `--prompt -x`처럼 띄어 쓰는 형태는 `-`로 시작하는 값을 받는 CLI 인자 선언(`allow_hyphen_values`)을 지원하는 Tasty 빌드에 이 플러그인 0.1.43 이상을 설치했을 때만 통하고, 이 선언을 모르는 Tasty 빌드는 등호 형태만 받는다. 띄어 쓰는 형태에서 값을 빠뜨리면 다음 토큰이 값이 된다(`--prompt --help`는 `--help`를 첫 메시지로 보낸다). 어느 형태로 준 값에도 위 거절은 그대로 적용된다. 프롬프트가 OS의 한 인자 상한을 넘으면 셸의 `exec`가 실패해 pi가 뜨지 않고 셸만 남는다.
- **자식 세션 권한**: spawn은 자식에 세션 토큰을 발급한다. 권한 목록은 `start.rs`의 `CHILD_PERMISSIONS`다. pi 자식은 `tasty pi`·`tasty claude`·`tasty codex`를 부를 수 있다. Claude 플러그인이 띄운 자식 Claude 세션도 `tasty pi`를 부를 수 있다(`crates/tasty-plugin-claude/src/handlers.rs`의 `issue_session_token`). 토큰 발급에 실패하면 자식은 상속 토큰 없이 뜬다(시험 `spawn_without_a_token_clears_the_inherited_one_and_still_succeeds`). launch는 사람이 쓰는 최상위 실행이라 토큰을 붙이지 않는다.
- **호출 순서**: spawn이 호스트에 거는 호출의 순서는 시험 `spawn_creates_marks_issues_sends_and_counts_in_this_order`가 고정한다.
- **자식 수 경고**: 부모의 자식 수가 기준을 넘으면 spawn 응답에 `warning`이 붙는다. spawn 자체는 성공한다(`start.rs`의 `spawn_warning`, 공용 `spawn_census`).
- **확장**: 실행 줄은 확장을 실어 주지 않는다(줄에 `-e`가 없다). 자식 pi는 pi 자신의 로딩 경로로 확장을 싣는다. Tasty가 안내하는 경로는 자식 pi가 실제로 쓰는 agent dir에 `tasty pi install`로 패키지를 등록해 두는 것이다([설치](#설치-install--uninstall)).

### 확장이 실려야 하는 것

- **확장에 달린 것**: 자식의 상태 보고(`tasty pi state`의 `idle`·`needs_input`), 부모 로그의 턴 종료 줄과 입력 대기 줄(훅 `pi-idle`·`needs-input`은 `pi.hook` 처리기가 보고를 받아야 발화한다). 그리고 [부모 pi의 알림 전달](#부모-pi의-알림-전달)은 자식이 아니라 알림을 받는 부모 pi에 확장이 실려 있어야 한다.
- **확장과 무관한 것**: 셸 종료 줄([부모의 완료 수신 채널](#부모의-완료-수신-채널)).
- **확장이 실리지 않은 자식**: 등록이 없거나, `pi config`로 껐거나, 자식 셸의 agent dir이 install한 곳과 다르면 pi는 뜨지만 상태 보고와 턴 종료·입력 대기 줄이 오지 않는다. 이때 `tasty pi state`는 호스트가 터미널을 보고 낸 값이고([상태 판정](https://github.com/tasty-terminal/tasty/blob/develop/docs/features/child-terminal/index.md#훅과-출력-관측을-함께-사용하는-상태-판정)), `spawn-wait`·`tell-wait`는 성공으로 끝나지 않는다([완료 전략](#완료-전략)).
- **패키지 등록이 유일한 길은 아니다**: pi는 `-e <파일>`로도 같은 확장을 싣는다. Tasty의 실행 줄은 고정이라 launch·spawn으로 띄운 자식에는 `-e`를 더할 수 없고, `-e`는 사용자가 직접 띄우는 pi(부모 pi 등)에서 쓸 수 있다. 설치본과 `-e` 사본이 함께 실려도 보고와 알림은 한 벌이다(`src/ext/report.ts`의 `claim`, 시험 `two copies of one runtime arm once and send each line once`·`a second copy in the same runtime stays silent`).

## tell

`tell`은 호스트 `terminal.tell`로 메시지를 보내고, 호출자 surface가 있으면 보낸 뒤 그 호출자의 완료 알림을 건다(`src/notify.rs`의 `handle_tell`). 보내기에 실패하면 걸지 않는다.

- 실행 중이거나 입력 대기 중인 대상에 tell하면 턴 종료 줄이 두 번 나올 수 있다(지금 턴과 이 메시지가 연 턴). 시험 `a_tell_to_a_running_or_waiting_target_notices_this_turn_and_the_next`, 쉬고 있는 대상은 `one_finished_turn_line_per_tell`.
- 본문의 탭 문자는 pi 편집기가 공백으로 바꾼다. 탭이 바이트 그대로 가야 하는 본문은 tell로 보내지 않는다.
- `-`로 시작하는 메시지는 `tell -- -x`처럼 `--` 뒤에 쓰면 어느 Tasty에서든 통한다. 위 [프롬프트](#실행-launch--spawn)의 띄어 쓰는 형태와 같은 조건에서는 `tell -x`도 되지만, `tell --help`는 그때도 도움말을 보이므로 문자 그대로 보내려면 `tell -- --help`로 쓴다.

## 호출자 문맥

매니페스트 `[[contributes.caller_context]]`가 provider `pi`를 선언한다. pi 대화의 `bash`·`powershell` 도구에서 부른 `tasty`는 `PI_SESSION_ID`로 그 pi 세션의 호출임을 알린다. 값의 형식과 전달은 [호출자 환경](https://github.com/tasty-terminal/tasty/blob/develop/docs/dev-guide/cli-structure.md#호출자-환경-caller_contextrs)을 따르고, 선언 값은 시험 `a_pi_conversation_is_read_as_a_caller_that_keeps_its_surface`가 고정한다.

- 부모와 알림을 받을 surface는 그대로 `TASTY_SURFACE_ID`나 명시한 `--surface`·`--caller-surface`로 정한다. pi는 그 surface의 셸 안에서 돌기 때문이다(`suppress_env_surface = false`). Tasty 밖 터미널의 pi처럼 `TASTY_SURFACE_ID`가 없으면 `spawn`은 surface 누락으로 거절되고, `--surface`를 주면 그 surface가 부모이자 결과를 받는 곳이 된다.
- Codex 대화에서 부르면 `codex.parent`로 그 대화의 부모와 수신처를 정한다. `spawn`에 명시한 `--surface`가 그 부모와 다르거나 `tell`의 대상이 그 대화의 자식이 아니면 거절한다. `children`·`kill`은 Codex 대화의 부모를 찾지 않으므로 `--surface`를 준다.
- 호출자 판별은 `src/caller.rs`가 맡는다. 문맥은 환경 변수에서 온 값이며 인증된 신원이 아니다.

## 결과 반환

pi 대화나 Codex 대화가 `spawn`·`tell`로 지시한 자식은 턴이 끝날 때마다 마지막 답을 그 대화로 돌려준다. 정본은 `src/result.rs`의 모듈 주석이고 경우별 동작은 `src/result_tests.rs`가 고정한다.

| 지시한 곳 | 받는 방법 |
|---|---|
| pi 대화 | 본문을 저장하고 부모 완료 로그에 결과 ID 한 줄을 쓴다. `tasty pi result <ID>`로 본문을 읽는다 |
| Codex 대화 | `codex.deliver`로 넘긴다. Codex에서 `tasty codex result <event>`로 읽는다([Codex 원장](../codex/index.md#기록과-송신)) |
| 그 밖(Claude, 셸, Workflow) | 결과를 돌려주지 않는다. 턴 종료 줄이나 Workflow의 작업 결과는 그대로다 |

- **수신처**: 마지막으로 지시한 호출자가 받는다(고리가 되는 지시는 아래 항목대로 받는 곳이 없다). 수신처는 자식 surface meta(`result.rs`의 `ROUTE_META_KEY`)에 자식 세대와 함께 둔다. 사용자가 자식에 직접 입력한 턴과 알림으로 시작한 턴의 결과도 그 수신처로 간다. 결과를 받지 않는 호출자가 `tell`하면 이전 수신처를 지우고, 지우지 못하면 메시지를 보내지 않는다. 실행 중인 자식에 다른 대화가 `tell`하면 진행 중이던 턴의 결과도 새 수신처로 간다.
- **고리**: 결과 줄은 받는 pi의 새 턴을 연다. 부모가 이미 결과를 받는 자식이 그 부모에게 `tell`하면 그 자식을 수신처로 삼지 않는다. 삼으면 두 대화가 끝없이 서로를 깨운다. 부모의 이전 수신처는 결과를 받지 않는 호출자의 `tell`과 같이 지우므로, 그 뒤 부모의 턴은 다음 지시가 올 때까지 결과를 돌려주지 않는다. 여러 단계를 거쳐 돌아오는 경우와 자기 자신에게 보낸 `tell`도 같다(시험 `a_tell_back_along_the_route_does_not_close_a_loop`, `a_tell_that_would_close_a_loop_stops_the_return_to_the_earlier_receiver`).
- **상태**: `turn_ended`는 턴이 끝났다는 뜻이고 `turn_failed`는 중단·모델 오류·출력 한도 초과다. 작업의 성공 여부가 아니다. 실패 본문은 고정 문구다. 답이 비어 있으면 본문이 null이다.
- **순서**: 결과 줄은 같은 턴의 턴 종료 줄보다 먼저 쓴다. Codex 대화의 `spawn`은 완료 훅을 걸지 않으므로 그 자식의 턴 종료·입력 대기·종료 줄이 없다. Codex 대화의 `tell`도 `--caller-surface`를 명시하면 그 surface에 완료 훅을 걸어 세 줄을 쓴다(Claude 플러그인의 `tell`과 같다).
- **부모 세션이 바뀐 뒤**: 부모 pi가 `/new` 등으로 세션을 바꿔도 같은 surface에 알린다. 지금 세션이 지시한 세션과 다르거나 확인되지 않으면 줄에 지시한 세션 ID를 적는다. Tasty가 띄우지 않은 부모 pi는 세션을 보고하지 않으므로 항상 이 줄을 받는다.
- **보관**: 결과는 플러그인 데이터 폴더의 `results/`에 둔다. 기간과 개수는 공용 `remote_results`의 `KEPT`(7일)·`MAX`를 따른다. 기간이 지났거나 개수 상한(`MAX`, 1024개)을 넘은 결과는 다음 결과를 저장할 때 오래된 것부터 지우며, 알림 줄을 쓰지 못한 결과(`notified`가 false이고 `undelivered`가 없는 것)는 지우지 않는다(`remote_results.rs`의 `prune`·`remove_concluded`·`concluded`). 본문이 1MiB를 넘으면 문자 경계에서 자르고 `body_truncated`를 표시한다. ID 없이 `tasty pi result`를 부르면 본문을 뺀 목록이 나온다. 목록과 본문은 `tasty pi`를 부를 수 있는 모든 호출자가 읽을 수 있다.
- **전하지 못한 결과**: 부모 surface가 닫혔으면 `undelivered`가 `parent_gone`, Codex에 넘기지 못했으면 `codex_deliver_failed`로 저장한다. 완료 로그에 쓰지 못한 결과는 `notified`가 false로 남는다. 셋 다 목록에서 찾는다.

## Workflow의 에이전트 작업

- `kind=agent`가 새 pi 세션을 열 때 부모 surface를 지정하면 기존 자식 관계와 완료 알림을 사용한다. 부모 surface가 없으면 Workflow는 `pi.spawn`에 `parent_external`을 넘긴다. Workflow 실행의 키는 `run:<실행 ID>`, 독립 작업의 키는 `task:<작업 ID>`다. Pi는 그 키를 `terminal.spawn`에 전달하고 외부 부모를 위한 surface 알림 훅은 등록하지 않는다.
- `spawn`의 첫 프롬프트와 기존 세션에 대한 `tell`은 실제 턴이 시작되면 같은 확장 경로로 보고된다. `before_agent_start`에서 읽은 회차 표지만 표준 입력 JSON으로 보내고, 호스트는 현재 작업의 표지와 대조한다. 표지 없는 입력과 알림으로 시작한 턴은 현재 작업의 지시로 귀속되지 않는다.
- 확장은 `agent_end`의 마지막 assistant 메시지에서 텍스트를 읽고, 재시도까지 끝난 `agent_settled`에서 최종 답변 또는 실패를 표준 입력 JSON으로 보낸다. 중단·모델 오류·출력 한도 초과는 실패로 보고한다. 오류 보고는 고정 문구를 사용한다. 기존 세대·순번 검증을 통과한 보고만 `agent.task_turn_report`로 전달한다.
- 이 경로는 Pi 1.7.0 확장과 턴 보고를 받는 Tasty 호스트가 필요하다. 프롬프트가 실제 턴을 열기 전에 실패하면 확장이 보고할 시작이나 답변이 없으며 호스트가 작업 기한을 적용한다.

## 자식 조회와 닫기

`children`·`parent`·`state`·`kill`은 호스트의 `terminal.*` IPC에 맡기고 응답을 그대로 돌려준다(`src/handlers.rs`의 모듈 주석과 `handle_children`·`handle_parent_of`·`handle_state`·`handle_kill`, 시험 `src/handlers_tests.rs`). 상태 값 목록은 매니페스트의 `state` 설명이 정본이고, 값을 정하는 것은 호스트다([상태 판정](https://github.com/tasty-terminal/tasty/blob/develop/docs/features/child-terminal/index.md#훅과-출력-관측을-함께-사용하는-상태-판정)).

## 상태 보고 (확장 → `tasty pi hook`)

pi 확장(`src/ext/index.ts`)은 pi 이벤트를 여섯 가지 보고로 바꿔 `tasty pi hook <이벤트>`를 부른다. 이벤트 대응은 `src/ext/report.ts`의 `HOOK_EVENTS`, 표준 입력 키는 `STDIN_KEYS`이고, 처리기 쪽 이름과의 일치는 `src/ext_tests.rs`가 대조한다.

- **켜지는 조건**: 보고는 Tasty가 띄운 pi에서만 켜진다. surface와 세대가 환경에 있어야 한다(`report.ts`의 `slotOf`). 사용자가 직접 친 pi나 pi의 bash 도구가 띄운 중첩 pi처럼 세대가 없는 pi는 상태를 보고하지 않는다. 확장은 세대 변수를 읽은 뒤 환경에서 지워, pi가 이후에 실행하는 명령이 그 값을 보지 않게 한다(시험 `a well-formed surface and generation turn reporting on and remove the generation variable`, `a missing or malformed value turns reporting off and still removes the generation variable`).
- **보내기**: 보고는 처리기가 돈 순서대로 순번을 받고 `tasty` CLI를 한 번에 하나씩 실행한다(`report.ts`의 `send`). 보고 하나의 시간 상한은 `REPORT_TIMEOUT_MS`, pi 종료 때 남은 보고를 기다리는 전체 상한은 `QUIT_DEADLINE_MS`다(`shutdown`).
- **받기**: 처리기 `src/hook.rs`의 `handle_hook`은 세대와 보고 순번으로 낡은 보고를 버리고, 이벤트에 따라 자식 상태를 쓰고 완료 훅을 발화한다. 판정 순서는 그 파일의 모듈 주석, surface meta 키는 `ORDER_META_KEY`·`DIALOG_META_KEY`·`SESSION_META_KEY`·`LAUNCH_PROMPT_META_KEY`·`ACTIVITY_SEQ_META_KEY`(`notify.rs`)·`GENERATION_META_KEY`(`start.rs`)다. 경우별 동작은 `src/hook_tests.rs`가 고정한다.
- **입력 대기**: 입력 대기(`needs_input`)는 확장 UI 대화가 열렸을 때만 생긴다. 대화가 열린 동안 끝난 턴의 완료 알림은 그 자리에서 나가지 않고 미뤄지며, 뒤따르는 보고(대화 닫힘, `settled`, `/reload`·세션 교체, pi 종료)를 처리할 때 나간다. 어느 보고에서 알리고 어느 경우에 `active`만 쓰는지는 `src/hook.rs`의 모듈 주석과 `handle_hook`이 정본이고, 경우별 동작은 `src/hook_tests.rs`와 `src/gate_tests.rs`가 고정한다.
- **시작 직후 상태**: 프롬프트 없이 띄운 pi는 그 세대의 첫 시작 보고에서 `idle`이 된다. 프롬프트를 주고 띄운 pi는 시작 보고가 `idle`을 쓰지 않는다. 그 뒤는 보통의 보고 규칙을 따른다. 첫 턴이 시작되면 `active`이고, 첫 턴 도중에도 확장 대화가 열리면 `needs_input`이 된다(`the_first_startup_report_writes_idle_only_without_a_marker_of_this_generation`, `the_first_turn_consumes_the_marker_and_until_then_a_closed_dialog_reads_as_active`).
- **확장 시험**: `tests/ext/report.test.ts`·`index.test.ts`·`cli.test.ts`.

## 완료 전략

작업(task)이 `pi.spawn`·`pi.tell`의 끝을 기다릴 때 쓰는 완료 전략 `spawn-wait`·`tell-wait`를 매니페스트 `[[contributes.completion_strategy]]`가 선언한다. 둘 다 `pi.state`를 조회하고, 입력 대기도 끝으로 본다. 성공·실패로 보는 상태는 그 절의 `terminal_states`·`failure_states`와 위 주석이 정본이다(시험 `the_wait_strategies_poll_the_pi_state_of_the_child_or_the_told_surface`).

- 프롬프트 없이 spawn한 자식은 첫 시작 보고에서 `idle`이 되므로 `spawn-wait`가 그때 끝난다.
- 성공 상태는 확장 보고만 쓰는 값이다. 확장이 실리지 않은 자식에서는 pi가 턴을 끝내도 `spawn-wait`·`tell-wait`가 성공으로 끝나지 않는다. 자식 surface가 닫히면 실패로 끝난다.
- 첫 메시지를 pi가 턴 없이 처리하면(확장 명령 등) `active`가 남고 `spawn-wait`가 끝나지 않는다(`closing_a_held_dialog_before_the_first_turn_writes_active_and_reports_nothing`이 관련 경우를 고정한다).
- 호스트는 등록된 자식에 입력을 보낼 때 이전 `idle`·`needs_input`을 지운다. 매니페스트 `tell-wait` 위 주석이 말하는 범위는 등록된 자식까지다. 부모 없이 launch로 띄운 surface처럼 등록된 자식이 아닌 대상에서는 이전 `idle`이 지워지지 않아 `tell-wait`가 곧바로 끝날 수 있다. 이 경우는 호스트 동작이고 실행으로 확인하지 않았다.

## 부모 pi의 알림 전달

pi 확장의 감시기(`src/ext/watch.ts`)는 이 surface의 완료 알림 로그를 읽어 새 줄을 pi 대화에 followUp 메시지로 넣는다. 자식이 pi·Claude·Codex 어느 것이든 같은 로그를 읽는다.

- **켜지는 조건**: surface 번호와 절대 경로인 부모 홈이 환경에 있고(`watchSlotOf`, `logPath`), pi가 대화형(TUI) 또는 RPC 모드일 때 켜진다(`startWatch`). 세대는 필요 없다. 사용자가 Tasty 터미널에서 직접 띄운 pi도 받는다(시험 `an interactive or RPC parent arms without a generation and marks its log`). print·json 모드의 pi는 알림을 받지 않는다(`print, json and an unreadable mode leave the watcher off and the slot free`).
- **전달 방식**: 알림은 지금 작업을 끊지 않는다. 쉬고 있는 부모는 알림으로 새 실행을 열고, 실행 중인 부모는 같은 실행이 멈추려는 지점의 다음 모델 요청에서 알림을 받는다. 정본은 `tests/ext-sdk/sdk.test.ts`의 `S1: a line for an idle parent starts one run whose request ends with the notification`과 `S2: a line during a tool call waits until the run would stop and then goes in the same run`이다. 메시지의 custom 타입은 `watch.ts`의 `CUSTOM_TYPE`, 폴링 간격은 `POLL_MS`다.
- **읽기 규칙**: 줄 단위 묶음, 보존 누계, 시작 위치 계산은 Claude 알림 mod와 같은 reader다(`src/ext/reader.ts`의 `retention`·`batch`·`position`·`MAX_READ`·`MAX_BATCH`). 두 구현이 같다는 것은 가드 `crates/plugin-guards/tests/pi_watcher_notify_mod.rs`가 지킨다([docs/ci.md](../../ci.md)의 `pi_watcher_notify_mod` 항목, Claude 쪽 [Session watcher](../claude/notify-mod.md#session-watcher)).
- **읽기 시작점**: 부모 pi를 띄운 시점이 아니라 감시기가 첫 스냅숏에서 커서를 잡는 시점(그때의 파일 끝)이다. 그 전에 쓰인 줄은 pi를 띄운 뒤에 쓰였더라도 전달하지 않는다. 첫 스냅숏 때 로그가 없으면 생긴 뒤 처음부터 읽는다. 첫 읽기가 줄 중간이면 나머지가 한 줄로 간다. 첫 스냅숏이 실패하면 켜지지 않고 다음 시작 때 다시 시도한다(`watch.ts`의 `arm`, 시험 `lines written before arming are not sent; a complete line after it is one message`, `a missing log is read from its first byte once it appears`, `an incomplete line waits for its newline; a first end of file inside a line sends the rest`, `a failed first read leaves no marker and the next start tries again`).
- **교체를 건너는 커서**: `/reload`와 세션 교체(`/new`·`/resume`·`/fork`)는 이미 잡힌 커서를 이어 가고, 교체 사이에 쓰인 줄은 다음 런타임이 한 번 전달한다(`lines written between runtimes go to the next runtime once, with one timer`).
- **제목**: 메시지는 제목 줄 다음에 로그 줄을 읽은 그대로 싣는다. 제목 언어는 `TASTY_LOCALE`을 따르고, 큐 도착 줄(`[queue]`)에는 큐 제목이 붙는다(`src/ext/messages.ts`의 `notificationText`·`headingFor`, 시험 `tests/ext/messages.test.ts`).
- **활성 표지**: 감시기가 켜져 있는 동안 환경 변수 `MARKER_ENV`(`watch.ts`)에 읽는 로그 경로를 둔다. 그 pi의 bash 도구가 띄운 자식 pi는 같은 로그의 표지를 물려받아 감시기를 켜지 않는다(`an inherited marker of the same log turns the watcher off; another one is replaced and put back`).
- **시험**: `tests/ext/watch.test.ts`·`reader.test.ts`·`messages.test.ts`, SDK 세션 시험 `tests/ext-sdk/sdk.test.ts`.

## 설치 (install · uninstall)

`tasty pi install`은 확장 파일을 pi 패키지로 등록한다. 정본은 `src/install.rs`의 모듈 주석이다.

- **install**: 확장 파일(`src/ext.rs`의 `EXT_FILES`)과 pi 매니페스트(`MANIFEST`)를 플러그인 데이터 폴더 아래 패키지 폴더(`PACKAGE_DIR`)에 쓰고, pi 실행 파일에 `pi install <패키지 폴더>`를 시킨 뒤 `pi list`로 등록됐는지 확인한다.
- **uninstall**: `pi remove`로 등록을 해제하고 `pi list`로 확인한 뒤, 패키지 폴더의 자산을 이름으로 지운다. 사용자가 고친 자산도 이름이 같으면 지운다. 모르는 파일은 남기고 응답 `kept`에 적는다(`an_edited_asset_is_deleted_by_name`, `unknown_names_in_the_package_folder_are_kept_and_listed`). 중단으로 패키지 폴더에 남은 임시 파일은 지워도 된다.
- **pi 설정 파일**: Tasty는 pi의 `settings.json`을 열지 않는다. 등록 항목은 pi가 자기 명령으로 쓴다(`install_never_touches_the_agent_directory`). pi는 그때 `settings.json` 전체를 다시 쓰므로 들여쓰기, 옛 키의 이름, 등록 항목의 경로 철자가 바뀔 수 있다. 이미 있는 agent dir 폴더에 설정 파일만 없으면 pi가 새로 만든다. 마지막 항목을 지운 uninstall 뒤에는 `"packages": []`가 남을 수 있다. `pi config`로 꺼 둔 설정은 uninstall이 항목과 함께 지운다.
- **pi 실행 파일**: Tasty 플러그인 프로세스의 `PATH`에서 찾는다(`find_pi`). 없으면 아무것도 쓰지 않고 오류로 끝난다(문구 `pi_not_found`, 시험 `without_pi_on_the_path_nothing_is_written`). pi 호출 하나의 시간 상한은 `PI_CALL_LIMIT`이고, pi에는 `NO_APPROVE` 플래그를 주며, 호스트가 플러그인 프로세스에 넣은 값(`HOST_ENV`)은 pi에 넘기지 않는다(`child_env`).
- **확인**: `pi list` 출력을 알아보지 못하면 성공으로 보지 않는다(`read_list`·`comparison_key`, 문구 `verify_failed`, 시험 `install_trusts_only_a_list_it_can_read`).
- **실행 중인 pi**: 이미 떠 있는 pi는 `/reload`나 재시작 뒤에 확장을 싣거나 내린다. 파일을 갱신하는 도중에 pi가 읽으면 옛 파일과 새 파일이 섞일 수 있다.
- **플러그인 설치와 별개**: 플러그인이 Tasty에 설치돼도 `tasty pi install`은 따로 부른다.
- **시험**: `src/install_tests.rs`, 실행 파일을 띄우는 `tests/install_entry.rs`.

### 설치 대상 agent dir

agent dir은 pi가 정한다. `--agent-dir <폴더>`를 주면 그 값이 pi에 `PI_CODING_AGENT_DIR`로 간다. 주지 않으면 pi가 Tasty 플러그인 프로세스의 환경에서 평소대로 정한다(`child_env`, 매니페스트 `install_args`).

- `--agent-dir`는 이미 있는 폴더의 절대 경로여야 한다. 없는 경로나 폴더가 아닌 경로는 아무것도 쓰기 전에 거절한다(`install.rs`의 `agent_dir`, 문구 `bad_agent_dir`, 시험 `a_bad_agent_dir_argument_is_refused_before_anything_runs`). UTF-8이 아닌 이름의 폴더는 지원하지 않는다.
- 환경의 `PI_CODING_AGENT_DIR`는 절대 경로로 둔다.
- Tasty를 띄운 환경과 pi를 쓰는 셸의 agent dir이 다르면 `--agent-dir`로 그 셸의 agent dir을 준다. 자식 pi가 실제로 쓰는 agent dir에 등록돼 있어야 확장이 실린다.
- 패키지 폴더는 agent dir마다 따로 있지 않고 하나를 함께 쓴다. uninstall은 고른 agent dir 하나의 등록만 해제하고 그 공유 패키지 폴더의 자산을 지운다. 같은 패키지를 등록해 둔 다른 agent dir에는 등록 항목이 남지만 가리키는 파일이 없어, 그 agent dir을 쓰는 pi는 새로 뜨거나 `/reload`할 때 확장을 싣지 못한다(그 pi의 상태 보고, 턴 종료·입력 대기 줄, 알림 전달이 빠진다). 남은 등록은 그 agent dir마다 uninstall하거나 `pi remove`로 지운다. 계속 쓰려면 다시 install한다.
- 고른 agent dir에 등록이 없어도 uninstall은 오류로 끝나지 않고 자산을 지운다. `--agent-dir`를 잘못 골랐거나 인자 없이 불러 pi가 정한 agent dir이 install한 곳과 다르면, 해제된 등록은 없는데 다른 agent dir이 쓰던 확장 파일만 사라진다. uninstall은 install 때와 같은 agent dir로 부르고, 응답의 `unregistered`로 실제로 해제됐는지 본다(`a_missing_registration_still_deletes_but_another_remove_failure_keeps_everything`).

### 오류와 다시 부르기

오류 문구의 정본은 `lang/*.toml`의 `[pi.install]`이다. 문구가 다시 부를지를 말해 준다.

- `pi_failed`: pi 명령이 실패했다. pi가 찍은 내용이 문구에 실린다. pi를 부르기 전에 패키지 폴더에 쓴 자산은 남는다.
- `pi_timeout`: pi가 시간 안에 끝나지 않아 멈췄다. pi가 설정을 이미 바꿨을 수 있으니 같은 명령을 다시 부른다.
- `busy`: 다른 install·uninstall이 도는 중이다. 한 번에 하나만 처리한다.
- `not_registered`·`not_unregistered`·`verify_failed`: pi 명령은 끝났지만 `pi list`로 확인하지 못했다. uninstall은 이때 아무것도 지우지 않는다.
- `target_changed`: 해제 도중 패키지 폴더가 바뀌어 지우지 않았다. 등록은 해제됐다.
- `cleanup_failed`: 등록은 해제됐지만 자산을 다 지우지 못했다. 같은 명령을 다시 부르면 끝낸다(`a_failed_delete_names_what_is_left_and_the_same_command_finishes_it`).

### 호출자

`install`·`uninstall`은 사용자 CLI뿐 아니라 다른 플러그인과 `pi` 호출 권한이 있는 에이전트 세션(pi 자식, Claude 자식)도 부를 수 있다. 플러그인은 호출자를 가리지 않는다(`src/main.rs`의 `route`, 매니페스트에 호출자 제한 선언이 없다). pi 패키지 명령은 플러그인 데이터 폴더를 작업 폴더로 삼아 실행된다. 호출자가 `--agent-dir`로 고른 agent dir은 `PI_CODING_AGENT_DIR`로 pi에 전달되고(`child_env`), pi가 그 agent dir의 `settings.json`에 등록·해제를 쓴다. 플러그인이 직접 쓰는 곳은 패키지 폴더뿐이다. 호출자별 권한 판정은 호스트가 한다([plugins 개념](https://github.com/tasty-terminal/tasty/blob/develop/docs/concepts/plugins.md)).

## 한계와 보장 밖

### pi 판

- 확장 API는 pi 1.7.0에서 확인했다(매니페스트 머리 주석, `sdk.test.ts`의 판 단언). 다른 판에서 이벤트 이름이나 동작이 다르면 상태 보고와 알림 전달이 조용히 빠질 수 있다.
- 패키지 명령은 1.7.0에서 install·list·remove가 도는 것을 확인했다. `NO_APPROVE` 플래그가 없는 판(0.74.0에서 관측)에서는 `tasty pi install`·`uninstall`이 `pi_failed`로 끝난다. 그 관측에서 agent dir(`settings.json`의 등록 포함)은 바뀌지 않았다. 패키지 폴더는 pi를 부르기 전에 쓰므로 install은 자산을 쓴 채로, uninstall은 빠진 자산을 채운 채로 끝난다(`install.rs`의 `install`·`uninstall`, 시험 `a_failing_pi_install_reports_its_exit_code_and_messages_and_skips_the_list`).

### 상태 보고

- Tasty 밖에서 띄웠거나 세대가 없는 pi는 상태를 보고하지 않는다([상태 보고](#상태-보고-확장--tasty-pi-hook)).
- pi가 `agent_settled` 없이 쉬는 상태로 돌아가는 경로(실행 준비 실패, 수동 compaction, 트리 이동, 그 사이 다른 확장이 연 대화)에서는 완료가 알려지지 않거나 `active`가 남을 수 있다. 확장은 완료를 꾸며 보내지 않는다(`pi events outside the table send nothing`, `a_running_close_without_a_next_turn_leaves_the_held_end_undelivered_until_a_settled_comes`).
- 앞에 실린 다른 확장의 처리기가 오래 걸리면 보고도 그만큼 늦는다.
- abort를 따르지 않는 도구 대화는 pi 종료와 종료 보고를 늦춘다.
- 확장은 보고 실패를 기록하지 않는다. `tasty` CLI가 접속 대상 Tasty 홈의 `hook-failures.log`에 남기려 하지만 최선 노력이다([에이전트 훅 전달 실패 기록](https://github.com/tasty-terminal/tasty/blob/develop/docs/dev-guide/cli-structure.md#에이전트-훅-전달-실패-기록)). 실패 응답뿐 아니라 일부 호스트 호출이 실패한 성공 응답(`host_call_failures`, `hook.rs` 모듈 주석)도 남는다. 보고 하나의 시간 상한이나 종료 때의 전체 상한을 넘긴 보고가 적용됐는지는 보장하지 않는다(`the quit deadline resolves without waiting for a running CLI and starts nothing after it`).
- 확장이 부르는 `tasty`는 `TASTY_HOME`을 터미널의 부모 홈 값으로 덮는다(`report.ts`의 `childEnv`). 부모 홈 변수가 없는 터미널에서는 빈 값이 가고(`without TASTY_PARENT_HOME the CLI gets an empty TASTY_HOME`), 그때 어느 Tasty로 가는지는 `tasty` CLI의 기본 규칙이 정한다.

### 결과 반환

- 확장이 실린 자식만 결과를 보고한다. 턴 도중 종료한 pi의 결과는 없다.
- 실패한 `codex.deliver`와 완료 로그 쓰기를 다시 시도하지 않는다. `codex.deliver`의 응답이 늦어 실패로 센 결과는 Codex에 이미 도착했을 수 있다.
- 세션 ID에 영문자·숫자·`-`·`_` 밖의 문자가 있는 pi 대화(예: `pi --session-id a.b`)에서는 `spawn`·`tell`을 거절한다. 줄에 그대로 싣는 값이기 때문이다.
- 사용자가 치는 `!`·`!!` 명령과, 다른 확장이 `exposeSessionEnvironment: false`로 만든 셸 도구에는 `PI_SESSION_ID`가 없다. 여기서 부른 `spawn`·`tell`은 셸에서 부른 것과 같아 결과를 돌려받지 않는다.
- Codex 도구가 띄운 pi 안에서 `CODEX_THREAD_ID`가 남아 있으면 `tasty`는 Codex 대화의 호출로 읽힌다. 여러 provider가 유효하면 플러그인 ID 순으로 고른다.
- 플러그인에 데이터 폴더가 없으면 pi 대화의 지시는 결과 없이 진행한다.
- 결과 줄도 [알림 전달](#알림-전달)의 한계를 따른다. 줄을 놓쳐도 본문은 `tasty pi result` 목록에 남는다.
- 확장이 보내는 보고 하나가 CLI의 요청 한 줄 상한을 넘을 만큼 답이 길면 그 턴의 보고 전체가 실패한다.

### 알림 전달

- **부모가 죽으면**: 부모 pi가 강제 종료되거나 크래시하면 큐에 있던 알림은 사라지고, 새 프로세스는 자기 첫 스냅숏의 파일 끝부터 읽는다.
- **첫 읽기 전에 닫히면**: 프로세스의 첫 읽기가 끝나기 전에 런타임이 닫히면 그 사이에 쓰인 줄은 전달하지 않는다(`a shutdown during the first read leaves nothing armed`).
- **세션 교체와 큐**: `/new`·`/resume`·`/fork`로 세션을 교체하면 큐에 남아 있던 알림은 사라진다(`S6: a queued notification is lost when the session is replaced …`). `/reload`는 같은 세션을 이어 가므로 큐에 남아 있던 알림을 지우지 않는다. 로그 커서는 둘 다 이어 간다([부모 pi의 알림 전달](#부모-pi의-알림-전달)).
- **교체 중**: 교체 도중 앞에 실린 다른 확장의 비동기 종료 처리를 기다리는 동안 감시기가 보낸 알림은 사라진다.
- **큐 비우기**: 실행 중 Escape(큐 되돌리기)와 RPC `clear_queue`는 큐의 알림을 지운다.
- **알림이 연 실행의 준비 실패**:
  - 쉬고 있는 부모에 전달한 알림이 연 실행의 준비가 실패하면 그 알림은 사라진다.
  - 그 실패한 준비 도중에 들어온 다음 알림은 큐에 남아 같은 세션의 다음 실행에서 전달된다. 그 전에 세션을 교체하면 사라진다.
  - 한 번의 `agent_settled` 처리 중에 여러 알림이 미뤄졌을 때 앞 알림의 실행 준비가 실패하면 뒤 알림도 실행되지 않고 사라진다. 정상일 때는 순서대로 실행된다(`S3: lines delivered while agent_settled runs start their runs afterwards, in order`).
- **쓰는 쪽의 로그 정리**: 로그가 커지면 쓰는 쪽이 비우고 보존 누계를 올린다([완료 알림 로그](https://github.com/tasty-terminal/tasty/blob/develop/docs/dev-guide/external-interaction.md#child-완료-알림--completion-log)). 감시기가 본 시점에 따라 결과가 다르다.
  - 정리가 정상으로 끝나도, 감시기가 아직 읽지 않은 줄이 정리 범위에 들었으면 그 줄은 전달되지 않는다. 그 뒤의 새 줄은 이어서 전달한다(`reader.ts`의 `position`, `a truncation the writer counted continues with the new lines`).
  - 누계를 올리지 않은 비우기나 재생성이면 처음부터 다시 읽어 이미 보낸 줄을 다시 보낼 수 있다(`a shrink without the total starts over and sends a line it already sent`, `a log removed and made again starts over when the removal or the change shows`).
  - 누계 갱신이 끝나지 못해 메타 파일이 바뀐 채 남으면 남은 값대로 읽는다. 다른 숫자나 숫자 없는 내용이면 처음부터 읽거나 위치를 잘못 잡을 수 있고, 읽을 수 없거나 숫자가 범위를 넘으면 메타가 고쳐질 때까지 전달하지 않는다(`a meta update the writer could not finish is read as it is left`, `a meta number past the safe integers refuses the read until fixed`, `no meta file or a meta without a number token reads as total zero`).
  - 비우기와 누계 갱신 사이에 덧붙은 새 줄을 감시기가 그 사이에 읽으면, 누계가 정상으로 갱신돼도 같은 줄을 한 번 더 보낸다(`a read between the truncation and the total update sends the new line twice`).
  - 감지하지 못하는 재생성·비우기가 있다(`a log emptied without the total between two reads and grown back to the cursor or past it is not noticed`).
- **같은 로그를 읽는 pi 둘**: 조상 pi의 bash 도구가 띄운 자식 pi는 상속 표지로 꺼진다. 같은 폴더를 다른 철자(링크, `..`, 대소문자)로 가리키는 두 pi는 둘 다 켜질 수 있다.
- **Claude 알림 mod와 함께**: 같은 surface에서 Claude 알림 mod와 pi 감시기가 같은 로그를 읽으면 둘 다 전달한다.

### 설치

- 검사와 실제 쓰기·지우기 사이에 같은 사용자 권한으로 폴더를 바꾸는 경쟁은 막지 않는다. 동시에 도는 다른 pi 패키지 명령이 `settings.json`에 한 변경도 보장하지 않는다(`install.rs` 모듈 주석).
- 여러 agent dir이 패키지 폴더 하나를 함께 쓰는 데서 오는 결과는 [설치 대상 agent dir](#설치-대상-agent-dir)에 있다.

### Windows

확장이 `tasty`를 찾는 것, 로그와 패키지 폴더의 링크 검사, pi 실행 파일 찾기는 Windows에서 실행으로 확인하지 않았다. pi 실행 파일 찾기는 단위 시험만 있다(`on_windows_pathext_names_are_tried_in_order_on_absolute_entries`).

## 시험과 검증 범위

- Rust 시험(`src/*_tests.rs`, `tests/install_entry.rs`, `tests/sdk_entry.rs`)과 가드(`crates/plugin-guards`)는 CI에서 돈다([docs/ci.md](../../ci.md)).
- 확장 TS 시험(`tests/ext/`)은 CI에서 돌지 않는다. Node로 따로 돌린다.
- SDK 세션 및 RPC 시험(`tests/ext-sdk/`)에는 Pi 1.7.0 패키지 폴더를 가리키는 `TASTY_PI_SDK_DIR`이 필요하다. `context.test.ts`는 루프백 모델로 실제 요청의 출력 예산, 자동 압축 판단과 세션 전환을 확인한다.

## 아직 없는 것

- reboot과 Tasty 재시작 뒤의 pi 세션 복원이 없다.
- 원격 attach 자식이 없다.
- `broadcast`·`respawn` 명령이 없다.
