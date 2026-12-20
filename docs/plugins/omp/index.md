# OMP (`com.tasty.omp`)

Tasty에서 Oh My Pi를 실행하고 턴 상태를 추적한다. Tasty 첫 실행 설정에서 플러그인을 선택할 수 있다. CLI는 별도로 설치한다. POSIX 셸과 PATH의 `omp`가 필요하다. Linux arm64에서 OMP 19.4.11로 검증했다.

```sh
tasty omp launch --directory "$PWD" --task "현재 프로젝트를 요약해 줘"
tasty omp spawn --surface "$parent" --workspace "$workspace" --cwd "$PWD" --prompt "테스트 목록을 정리해 줘"
tasty omp state --surface "$child"
tasty omp tell --surface "$child" --caller-surface "$parent" "실패한 항목만 설명해 줘"
```

`parent`는 부모 surface ID, `workspace`는 작업 공간 ID 또는 이름이다. `child`에는 spawn 응답의 `child_surface_id`를 쓴다. `children --surface`로 목록을 보고 `parent --surface`로 부모를 조회한다. `kill --surface "$parent" --child "$index"`는 목록의 자식 인덱스를 받는다.

새 세션은 UUID를 생성해 `omp --session-id`로 시작한다. `launch`와 `spawn`에 `--session`을 주면 같은 작업 폴더에서 `omp --resume`으로 재개한다. Tasty가 터미널을 복원할 때도 이 명령을 쓰며 첫 지시를 반복하지 않는다.

`spawn --model openai/gpt-5.2 --effort high`는 OMP의 `--model`과 `--thinking`을 설정한다. `--extended-context true` 또는 `--extended-context false`로 지원 모델의 확장 창을 켜거나 끈다. `--auto-compact-tokens 120000`은 OMP의 고정 압축 임계값을 설정하며 실제 적용은 모델 창과 OMP의 압축 정책을 따른다. 두 설정은 실행마다 별도의 임시 `--config` 오버레이로 전달된다.

`omp.spawn` IPC 필드는 `model`과 `effort`(문자열), `extended_context`(불리언), `auto_compact_tokens`(양의 정수)다. 임의의 컨텍스트 창 크기를 지정하는 `context_window`는 지원하지 않는다. Tasty의 터미널 복원은 지정한 spawn 옵션을 다시 적용한다.

실행마다 `-e`로 전용 확장을 불러오므로 전역 확장 설치가 필요 없다. `agent_start`와 `agent_end`로 턴을 구분하고 `ask` 도구를 실행하는 동안 `needs_input`으로 표시한다. 다른 확장의 대화 상자나 임의의 권한 요청까지 감지하지는 않는다. 부모의 완료 로그에 기록되는 턴 종료는 작업의 성공을 보장하지 않는다.

## Workflow에서 턴 결과 받기

`kind: agent`에서 새 세션의 `parent_surface`를 생략하면 Workflow 실행(`run:…`) 또는 독립 작업(`task:…`)이 자식의 부모가 된다. 이 경우 물리 부모의 완료 알림 훅은 등록하지 않는다.

Workflow는 시작 지시와 후속 `tell`이 실제 턴에 들어갈 때 사용자 메시지의 회차 표지를 확인한다. 확장의 마지막 `agent_end`에서 그 턴의 최종 assistant 텍스트 또는 실패를 회수한다. 자동으로 이어지는 루프의 중간 종료는 Workflow 결과가 되지 않는다. 턴 도중 다른 사용자 메시지가 끼어들면 실패로 보고한다.

확장과 브리지는 보고용 CLI에 본문을 표준 입력의 JSON으로 전달한다. 시작 보고에서 호스트로 넘어가는 값은 회차 표지뿐이다.

## 부모가 자식 알림을 받는 방식

Tasty로 실행한 OMP는 자기 surface의 완료 로그를 0.5초마다 읽는다. 자식의 턴 종료, 입력 대기, 터미널 종료 알림이 오면 OMP 확장에서 `sendMessage`를 `deliverAs: "followUp"`, `triggerTurn: true`로 호출한다. 대기 중이면 새 턴을 시작하고, 답변 중이면 후속 메시지로 처리한다. 메시지 큐 도착 알림도 같은 경로로 받는다. 알림은 모델 요청을 발생시키므로 사용 중인 공급자에 따라 비용이 들 수 있다.

새 프로세스는 기존 로그의 끝에서 시작한다. 이미 기록된 알림을 다시 처리하지 않는다. 자식의 최종 답변 본문은 알림에 포함되지 않는다. `tasty read screen --surface "$child" --lines 80`으로 자식의 출력을 볼 수 있다.
