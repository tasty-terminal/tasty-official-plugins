# Markdown Viewer (`com.tasty.markdown`)

- **Status** — Implemented (bundled plugin)
- **코드** — `crates/tasty-plugin-markdown/`

## Mermaid 번들

Windows GUI에서 로컬 문서에 Mermaid 블록이 처음 나타나면 플러그인이
`webview.set_script`로 `mermaid.min.js`를 호스트에 등록한다.
호스트가 돌려준 주소를 `<script src="…">`에 넣고 바로 다음 스크립트에서
Mermaid를 초기화한다. 같은 화면에서 문서를 저장하거나 새로고침하거나 테마를
바꾸면 주소를 재사용하므로 HTML에 번들 본문을 다시 보내지 않는다.

마지막 Mermaid 블록을 지우거나 같은 화면에 새 문서를 열면 등록을 해제한다.
다시 필요해지면 새로 등록한다. 화면을 닫으면 호스트가 등록을 지운다.
주소와 등록 수명은 [호스트의 WebView 계약](https://github.com/tasty-terminal/tasty/blob/develop/docs/design/systems/webview.md)을 따른다.

이전 호스트나 Windows GUI 이외의 환경에서 등록을 지원하지 않거나 등록에
실패하면 그 플러그인 프로세스에서는 이후에도 번들을 HTML에 직접 넣는다.
attach로 받은 원격 미러 문서는 항상 등록 없이 HTML에 직접 넣는다.
KaTeX와 highlight.js도 필요한 문서의 HTML에 그대로 넣는다.
