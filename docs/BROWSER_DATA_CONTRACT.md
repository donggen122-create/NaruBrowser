# 방문기록·북마크 HTML 통합 계약

2026-11-11. UI와 호스트의 독립 파일 구현을 위한 고정 계약. 제품 실행 검증 완료 문서가 아니다.

`FeaturePanel`에 `history`를 추가한다. `FeatureState.history`는 아래 값을 제공한다.

```json
{"ready":true,"error":"","query":"","entries":[{"url":"https://example.com/","title":"Example","last_visited":1,"visit_count":1}],"total":1,"bookmark_import":null,"bookmark_result":""}
```

`entries`는 검색에 맞는 최근 200개, `total`은 저장된 URL 수다. 로딩/저장 오류는 `error`, HTML 작업 결과는 `bookmark_result`에 나타난다. `bookmark_import`는 `{path,count}` 또는 null이다. 실제 읽은 목록은 호스트에 유지하고 화면은 개수와 원본 경로를 확인한 뒤 명시적으로 적용한다.

명령:

- `history_search {query}` (200자 상한)
- `history_remove {url}`
- `history_clear {range}` (`hour`, `day`, `all`)
- `history_open {url}` (HTTP(S) 새 탭)
- `bookmarks_import_preview {path}` (절대 경로 HTML 읽기, source 파일 수정 없음)
- `bookmarks_import_apply` (검토한 목록을 URL 기준 중복 제외 후 현재 북마크와 합치고 session 저장 성공 시 상태 적용)
- `bookmarks_export {path}` (절대 경로, 기존 파일이면 오류로 중단; 새 HTML 파일로 저장)

`history.json` 손상은 원본을 보존하고 기록 기능을 비활성화한다. HTTP(S) 성공 탐색만 최종 navigation ID당 한 번 기록하고 제목 이벤트는 이미 기록된 항목의 제목만 갱신한다. Wry finished만으로 성공 여부를 추정하지 않는다. 방문 기록은 최근 URL별 집계이며 시간 범위 삭제는 해당 URL의 마지막 방문 시각을 기준으로 한다. UI에 이 뜻을 설명한다.

일괄 방문 기록 삭제는 UI 안에서 한 번 확인한다. 북마크 HTML의 폴더는 단일 목록으로 가져오며 UI에 설명한다. 입력 값과 파일/페이지 제목은 textContent로 표시한다. 기록과 북마크 가져오기는 AI 전송을 수행하지 않는다.

소유권: `browser_data_store`는 `src/desktop.rs`, `src/desktop/features.rs`만 연결, 루트가 `src/lib.rs`를 등록한다. `workspace_ui`는 `ui/features.js`, `ui/features.css`, `ui/shell.html`, `tests/ui.test.cjs`만 연결한다. 공통 Cargo 빌드와 실제 앱 시험은 두 작업 반환 후 루트가 수행한다.
