# OpenCode (`com.tasty.opencode`)

Tasty 첫 실행 설정에서 플러그인을 선택할 수 있다. CLI는 별도로 설치한다. POSIX 셸과 PATH의 `node`, `opencode`가 필요하다. Linux arm64에서 Node.js 22.22.1과 OpenCode 1.19.6으로 검증했다. 옵션을 생략하면 모델과 공급자는 OpenCode 설정을 따른다.

```sh
tasty opencode launch --directory "$PWD" --task "현재 프로젝트를 요약해 줘"
tasty opencode spawn --surface "$parent" --workspace "$workspace" --cwd "$PWD" --prompt "테스트 목록을 정리해 줘"
tasty opencode state --surface "$child"
tasty opencode tell --surface "$child" --caller-surface "$parent" "실패한 항목만 설명해 줘"
```

`parent`는 부모 surface ID, `workspace`는 작업 공간 ID 또는 이름이다. `child`에는 spawn 응답의 `child_surface_id`를 쓴다. 새 세션은 서버가 ID를 발급하므로 첫 응답의 `session_id`는 null이다. `state`에 ID가 표시된 뒤 후속 지시를 보낼 수 있다. `launch`와 `spawn`의 `--session`은 저장된 `ses_...` ID를 받는다. Tasty의 터미널 복원도 같은 ID를 쓰며 첫 지시를 반복하지 않는다.

`children --surface`로 자식 목록을 보고 `parent --surface`로 부모를 조회한다. `kill --surface "$parent" --child "$index"`는 목록의 자식 인덱스를 받는다.

터미널마다 임의의 인증 암호로 루프백 서버를 시작하고 `opencode attach`를 연결한다. 첫 지시는 `prompt_async`로, 후속 지시는 Tasty의 터미널 입력으로 보낸다. 서버 이벤트 중 지정한 세션의 실행·대기·질문·권한 요청을 추적한다. 다른 세션으로 TUI를 전환하면 기존 세션의 추적이 유지된다. 턴 종료 알림은 작업의 성공을 보장하지 않는다. TUI 종료 시 해당 실행에서 시작한 서버를 정리한다.

`spawn --model openai/gpt-5.2 --effort high`로 모델과 모델별 variant를 선택한다. `opencode.spawn` IPC의 `model`은 `provider/model` 형식, `effort`는 variant 이름이며 둘 다 문자열이다. 지정한 값은 해당 세션의 첫 지시, 알림과 터미널 입력에 적용되며 Tasty의 터미널 복원에도 다시 적용한다. 터미널 입력에는 해당 루프백 서버에만 로드하는 OpenCode 훅을 사용한다. 기존 `OPENCODE_CONFIG_CONTENT`가 있다면 옵션과 함께 사용하려면 JSON 객체 형식이어야 한다.

`--model 제공자/모델 --context-window 128000 --max-output-tokens 8192`처럼 컨텍스트와 출력 한도를 함께 지정한다. IPC나 새 세션의 `options`에는 `model`, `context_window`, `max_output_tokens`를 넣는다. 두 토큰 수는 양의 정수이며 출력 한도는 컨텍스트보다 작아야 한다. 이 터미널의 서버에만 모델 한도를 전달한다. 제공자가 지원하는 범위 안에서 선택한다. OpenCode는 모델의 입력·출력 한도와 예약량에 따라 압축하므로 `auto_compact_tokens`와 `extended_context`는 지원하지 않는다.

## Workflow에서 턴 결과 받기

`kind: agent`에서 새 세션의 `parent_surface`를 생략하면 Workflow 실행(`run:…`) 또는 독립 작업(`task:…`)이 자식의 부모가 된다. 이 경우 물리 부모의 완료 알림 훅은 등록하지 않는다.

Workflow는 시작 지시와 후속 `tell`의 회차 표지를 서버에 저장된 사용자 메시지에서 확인한다. 턴이 끝나면 그 사용자 메시지에 연결된 최종 assistant 메시지를 읽어 텍스트 또는 실패를 회수한다. Workflow가 세션을 이어 쓸 때는 TUI를 처음 연결한 세션에 둔다. TUI가 다른 세션으로 전환된 상태에서 입력한 후속 지시는 그 세션에 들어가며, 원래 Workflow 턴의 결과로 처리되지 않는다.

확장과 브리지는 보고용 CLI에 본문을 표준 입력의 JSON으로 전달한다. 시작 보고에서 호스트로 넘어가는 값은 회차 표지뿐이다.

## 부모가 자식 알림을 받는 방식

Tasty로 실행한 OpenCode는 자기 surface의 완료 로그를 0.5초마다 읽는다. 자식의 턴 종료, 입력 대기, 터미널 종료 알림과 메시지 큐 도착 알림을 처음 연결한 부모 세션의 `prompt_async`로 전달한다. 대기 중이면 새 턴을 시작한다. 기존 답변을 생성하거나 질문·권한 요청에 답을 기다리는 동안은 전송을 미룬다. 알림은 모델 요청을 발생시키므로 사용 중인 공급자에 따라 비용이 들 수 있다.

새 프로세스는 기존 로그의 끝에서 시작한다. 이미 기록된 알림을 다시 처리하지 않는다. 자식의 최종 답변 본문은 알림에 포함되지 않는다. `tasty read screen --surface "$child" --lines 80`으로 자식의 출력을 볼 수 있다.
