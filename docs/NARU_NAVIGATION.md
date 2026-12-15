# 나루의 설정과 탭 탐색

2026-12-12 기준으로 CEF 설정, 새 탭, 사이드바를 고칠 때 쓰는 설계 기록이다. 다음 세 가지 사용 흐름과 나루에서 직접 촬영한 화면을 기준으로 삼는다. 이전 비교 문서는 당시 의사결정을 확인할 때만 참고한다.

## 설정을 찾고 돌아오기

설정 본문 위에는 주제와 현재 주제의 항목을 둔다. 자주 가는 화면은 검색으로 바로 찾을 수 있다. 위치를 모르면 **전체 항목**을 열어 다섯 주제를 한눈에 볼 수 있다. 좁은 창에서도 전체 항목과 검색은 항상 남긴다.

| 주제 | 설정 항목 |
| --- | --- |
| 시작과 화면 | 기본 및 시작, 화면 및 모양, 미니 팝업 |
| 정보 보호 | 방패 및 개인정보, 비밀번호 금고 |
| AI와 대화 | AI 모델, 에이전트 및 권한, 보관된 대화 |
| 작업과 기억 | 프로젝트, 루틴, 기억 및 컨텍스트, 상황 인식 |
| 도구 연결 | 스킬 및 MCP, 채널, CLI 및 개발자, 확장 프로그램 |

본문 폭에 여유가 있으면 오른쪽에 **이 페이지에서** 목차를 표시한다. 현재 읽는 항목은 선과 글자 굵기로 구분한다. 전체 항목은 Escape로 닫을 수 있고, 닫은 뒤에는 해당 버튼으로 초점이 돌아간다.

![나루 설정과 현재 페이지 목차](../evidence/ui-navigation-2026-12-12/settings.png)

[전체 항목](../evidence/ui-navigation-2026-12-12/settings-directory.png) · [좁은 창에서 검색](../evidence/ui-navigation-2026-12-12/settings-search-narrow-dark.png) · [비밀번호 금고](../evidence/ui-navigation-2026-12-12/settings-passwords.png)

## 새 탭에서 목적지 고르기

**웹 검색**과 **AI 질문**은 입력창 위에서 바꾼다. 탭과 기록을 기기 안에서 찾는 **내 기록 검색**은 별도 버튼으로 둔다. 방문 사이트와 주소 제안은 **표시 설정**에서 바꾼다. 목록이 생기거나 사라져도 조작 중인 스위치는 같은 자리에 둔다.

![시험용 바로가기와 방문 사이트를 넣은 새 탭](../evidence/ui-navigation-2026-12-12/newtab-sites.png)

[빈 새 탭](../evidence/ui-navigation-2026-12-12/newtab.png) · [320px 창](../evidence/ui-navigation-2026-12-12/newtab-narrow-dark.png) · [표시 설정](../evidence/ui-navigation-2026-12-12/newtab-options.png)

## 탭 구분과 관리

같은 사이트에 여러 탭을 고정해도 구분할 수 있게 제목과 아이콘을 같이 표시한다. 고정 목록은 접을 수 있다. 열린 탭과 대화는 좌우 방향키로 전환한다. 우클릭 메뉴에는 대상 탭의 제목 아래에 복제, 주소 복사, 고정을 모은다. 창 하단에는 탭 절전과 메모리 상태를 둔다.

![고정 탭 목록](../evidence/ui-navigation-2026-12-12/sidebar.png)
![탭 우클릭 메뉴](../evidence/ui-navigation-2026-12-12/sidebar-menu.png)
![좁은 창의 고정 탭 메뉴](../evidence/ui-navigation-2026-12-12/sidebar-menu-narrow-dark.png)

## 구현과 확인

- [나루 강 풍경](../cef-host/extension/naru-river.svg)은 나루용으로 직접 그린 정적 벡터다. 강과 돛단배를 설정 제목과 새 탭에 함께 쓴다. 외부 그림이나 폰트를 받지 않는다.
- [설정 목록](../cef-host/extension/settings-catalog.js)의 항목 ID와 고정 경로를 공유한다. 비밀번호와 상황 인식은 각 보호 문서에서 데이터를 읽는다. 검색 결과에서 이동할 때 정해진 항목 식별자만 전달한다.
- [실창 시험](../tests/cef-ui-navigation-live.cjs)은 별도 임시 프로필에 가상 도메인의 방문 기록과 바로가기를 넣는다. 설정 검색, 보호 문서 전환과 복귀, 고정과 해제, 좁은 메뉴를 확인한다. 실행 형식은 `node tests/cef-ui-navigation-live.cjs <디버그 번들의 naru-cef.exe 경로> [캡처 폴더]`다.
