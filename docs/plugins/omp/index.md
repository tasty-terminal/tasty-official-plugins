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

실행마다 `-e`로 전용 확장을 불러오므로 전역 확장 설치가 필요 없다. `agent_start`와 `agent_end`로 턴을 구분하고 `ask` 도구를 실행하는 동안 `needs_input`으로 표시한다. 다른 확장의 대화 상자나 임의의 권한 요청까지 감지하지는 않는다. 부모의 완료 로그에 기록되는 턴 종료는 작업의 성공을 보장하지 않는다.

## 부모가 자식 알림을 받는 방식

Tasty로 실행한 OMP는 자기 surface의 완료 로그를 0.5초마다 읽는다. 자식의 턴 종료, 입력 대기, 터미널 종료 알림이 오면 OMP 확장에서 `sendMessage`를 `deliverAs: "followUp"`, `triggerTurn: true`로 호출한다. 대기 중이면 새 턴을 시작하고, 답변 중이면 후속 메시지로 처리한다. 메시지 큐 도착 알림도 같은 경로로 받는다. 알림은 모델 요청을 발생시키므로 사용 중인 공급자에 따라 비용이 들 수 있다.

새 프로세스는 기존 로그의 끝에서 시작한다. 이미 기록된 알림을 다시 처리하지 않는다. 자식의 최종 답변 본문은 알림에 포함되지 않는다. `tasty read screen --surface "$child" --lines 80`으로 자식의 출력을 볼 수 있다.
