# Naru Browser v1.0.0 Release Notes (Open-Source GA)

Naru Browser `1.0.0` (Windows x64)은 Rust, Chromium Embedded Framework(**CEF** 156.0.26), 그리고 Windows 내장 Microsoft Edge WebView2 인라인 DRM 격리 엔진을 결합한 최초 오픈소스 정식 공개 버전입니다.

## 주요 기능

### 1. 보안 우선 CEF Chrome Views 데스크톱 브라우저
- **프레임리스 브라우저 셸**: 접이식·크기 조절 가능한 세로 탭 사이드바, 탭 그룹, 분할 보기, 고정 탭, 최근 닫은 탭/창 복원, 다중 프로필 완전 격리, 비공개(InPrivate) 창 무흔적 종료.
- **메모리·편집 보호**: 유휴 탭 자동 절전/즉시 복원 및 입력·작성 중인 웹 문서 절전 자동 보호(`edit_guard`), 구독 기반 광고 차단 필터.
- **OS 보안 경계 (`D-1` ~ `D-6`)**: Zero-TCP `https://naru-api.localhost/` 스킴 브리지, Chromium 네이티브 샌드박스(`no_sandbox: 0`), 5중 격리 JS REPL, Job Object 자식 프로세스 격리, NTFS `SE_DACL_PROTECTED` 프로필/Vault 보호, 세션 잠금·절전 시 Vault 즉시 잠금.

### 2. 보호된 영상 / DRM 인라인 재생 (WebView2 영상 모드)
- **인라인 탭 전환 (`inline_media`)**: 넷플릭스 주요 경로 진입 시 같은 탭의 콘텐츠 영역만 Windows Edge WebView2로 자동 전환되며(`영상 모드` 상태 배지 표시), 일반 사이트 이동 시 다시 CEF로 자동 복귀합니다. 기타 사이트는 `⋯ → 탭 영상 모드` 또는 탭 우클릭 메뉴로 수동 전환할 수 있습니다.
- **PlayReady (SL2000 / SL3000) & Widevine 지원**: `PermissionRequested` DRM 권한 정책 분리, `ContentHost` 최상단 Z-order·콘텐츠 좌표 정렬, HTML5 전체화면 창 연동, WebView2 격리 저장소(`<프로필>\naru\media-webview2`)를 통한 로그인 상태 유지를 지원합니다. ([자세한 안내](../docs/MEDIA_PLAYBACK.md))

### 3. BYOK AI 에이전트 런타임, CLI & 독립 동기화 서버
- **BYOK AI (`agent_rt`)**: 사용자가 직접 연결한 OpenAI / Anthropic / Gemini API 키 또는 공식 구독 CLI와 연동한 페이지 질의, 승인 기반 도구 실행, 루틴·로컬 기억·의미 검색.
- **CLI & MCP (`naru-cli.exe`)**: `doctor`, `profiles`, `sessions`, `update check|verify`, `mcp` 제공.
- **독립 서버 (`server/` — `naru-server`)**: 선택적 자체 호스팅 Merkle 델타 동기화 및 승인형 원격 명령 지원.

## 배포 산출물 (Windows x64)

- `NaruBrowser-1.0.0-win-x64.msi` (+ `.sha256`): 사용자별 설치기 (`UpgradeCode = {6F19719F-BEF4-4D2A-B16B-EEE0B12D0A11}`)
- `NaruBrowser-1.0.0-win-x64.zip` (+ `.sha256`): 무설치 포터블 압축판
- `naru-release-manifest-1.0.0.json` (+ `.sha256`): 업데이트 매니페스트
- `SHA256SUMS.txt`: 전체 아티팩트 체크섬 목록

## 알려진 제한 및 안내

- **미서명 빌드 (Windows SmartScreen)**: 상용 Authenticode 코드 서명이 적용되어 있지 않으므로, `SHA256SUMS.txt`로 해시를 검증한 뒤 실행하시기 바랍니다.
- **자동 업데이트 서버 미연결**: 공개 v1.0.0 바이너리는 컴파일 타임 업데이트 URL이 고정돼 있지 않으며, 향후 릴리스 또는 사용자 지정 매니페스트 검증(`naru-cli update verify`)을 지원합니다.
- **플랫폼 범위**: 본 1.0.0 바이너리 릴리스는 **Windows x64**를 지원합니다. Linux/macOS 지원 상태는 [CROSS_PLATFORM_ROADMAP.md](CROSS_PLATFORM_ROADMAP.md)를 참고하세요.
