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
