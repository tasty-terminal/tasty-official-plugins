# OpenCode (`com.tasty.opencode`)

`com.tasty.opencode`를 공식 ID로 등록한 Tasty에 별도로 설치한다. POSIX 셸과 PATH의 `node`, `opencode`가 필요하다. Linux arm64에서 Node.js 22.22.1과 OpenCode 1.19.6으로 검증했다. 모델과 공급자는 OpenCode 설정을 따른다.

```sh
tasty opencode launch --directory "$PWD" --task "현재 프로젝트를 요약해 줘"
tasty opencode spawn --surface "$parent" --workspace "$workspace" --cwd "$PWD" --prompt "테스트 목록을 정리해 줘"
tasty opencode state --surface "$child"
tasty opencode tell --surface "$child" --caller-surface "$parent" "실패한 항목만 설명해 줘"
```

`parent`는 부모 surface ID, `workspace`는 작업 공간 ID 또는 이름이다. `child`에는 spawn 응답의 `child_surface_id`를 쓴다. 새 세션은 서버가 ID를 발급하므로 첫 응답의 `session_id`는 null이다. `state`에 ID가 표시된 뒤 후속 지시를 보낼 수 있다. `launch`와 `spawn`의 `--session`은 저장된 `ses_...` ID를 받는다. Tasty의 터미널 복원도 같은 ID를 쓰며 첫 지시를 반복하지 않는다.

`children --surface`로 자식 목록을 보고 `parent --surface`로 부모를 조회한다. `kill --surface "$parent" --child "$index"`는 목록의 자식 인덱스를 받는다.

터미널마다 임의의 인증 암호로 루프백 서버를 시작하고 `opencode attach`를 연결한다. 첫 지시는 `prompt_async`로, 후속 지시는 Tasty의 터미널 입력으로 보낸다. 서버 이벤트 중 지정한 세션의 실행·대기·질문·권한 요청을 추적한다. 다른 세션으로 TUI를 전환하면 기존 세션의 추적이 유지된다. 턴 종료 알림은 작업의 성공을 보장하지 않는다. TUI 종료 시 해당 실행에서 시작한 서버를 정리한다.
