# Naru Browser (`v1.0.0`)

**Naru Browser**는 Rust, Chromium Embedded Framework(**CEF**), 그리고 Windows Edge WebView2 인라인 미디어 격리 엔진을 결합해 만든 **보안 우선 독립 데스크톱 브라우저**입니다.

- **핵심 구성**:
  - `cef-host` (`naru-cef.exe` → `naru-cef.dll`): CEF 156.0.26 Chrome Views 프레임리스 호스트 + 내장 확장 UI (`cef-host/extension/`) + 인라인 DRM 영상 모드(`inline_media` / `media_window`)
  - `naru-browser` (`src/`): 보안 경계, NTFS `PROTECTED_DACL`, Vault 암호화, BYOK AI 에이전트 런타임(`agent_rt`), 로컬 의미 검색, 업데이트 검증, 개발자 CLI (`naru-cli.exe`)
  - `naru-server` (`server/`): 선택적 자체 호스팅 동기화 및 원격 작업 서버 (`naru-server.exe`)

---

## 주요 기능

### 1. 일상 브라우징 & 작업 공간 UX
- **세로 탭 & 탐색**: 접이식/크기 조절 가능한 세로 탭 사이드바, 탭 그룹, 분할 보기(좌/우 리사이즈 스플리터), 고정 탭, 최근 닫은 탭/창 복원, 커스텀 단축키.
- **메모리·배터리 보호**: 유휴 탭 자동 절전 및 즉시 복원, 입력·작성 중인 웹 문서 자동 절전 제외(`edit_guard`), 광고/추적 차단 필터 구독.
- **프로필 & 프라이버시**: 다중 프로필 완전 격리, 비공개(InPrivate) 창 무흔적 종료, 사이트별 권한 관리, Chrome/Edge/Firefox/Safari 북마크·방문 기록 가져오기, 비밀번호 금고(`DPAPI` + 마스터 암호 + 복구 키 + OS 잠금 시 즉시 잠금).

### 2. 보호된 영상 / DRM 재생 (인라인 WebView2 영상 모드)
- 오픈소스 CEF 기본 빌드는 Widevine/PlayReady/H.264/HEVC 라이선스를 포함하지 않으므로, 보호된 영상 재생이 필요한 탭의 **웹 콘텐츠 영역만** Windows 내장 **Microsoft Edge WebView2**로 격리 실행합니다.
- **넷플릭스 자동 전환 & 기타 OTT 수동 전환**: 넷플릭스 주요 경로 진입 시 같은 탭 안에서 자동 전환되며(`영상 모드` 상태 배지 표시), 다른 사이트는 `⋯ → 탭 영상 모드` 또는 탭 우클릭 `이 탭에서 영상 모드 켜기`로 전환할 수 있습니다.
- **PlayReady (SL2000 / SL3000) & Widevine 지원**: WebView2 격리 데이터 폴더(`<프로필>\naru\media-webview2`)를 통해 최초 1회 로그인 상태를 유지하며 일반 탭의 쿠키·비밀번호·AI 대화는 공유하지 않습니다. 자세한 내용은 [docs/MEDIA_PLAYBACK.md](docs/MEDIA_PLAYBACK.md)를 참고하세요.

### 3. BYOK AI 에이전트 런타임 & 개발자 CLI
- **단일 에이전트 런타임 (`agent_rt`)**: 사용자가 직접 연결한 OpenAI / Anthropic / Gemini API 키 또는 공식 구독 CLI와 연동해 현재 페이지 요약·질의·반복 루틴·메모리·MCP 도구를 승인 기반으로 실행합니다.
- **CLI & MCP (`naru-cli.exe`)**: `naru-cli doctor`, `naru-cli profiles`, `naru-cli sessions`, `naru-cli update verify`, `naru-cli mcp` 등을 제공합니다.

---

## 6대 보안 불변식

1. **D-1 Zero-TCP 스킴 브리지**: 로컬 TCP 포트 대신 고정 확장 공개키와 `https://naru-api.localhost/` 커스텀 스킴 + `initiator` 검증만 허용합니다.
2. **D-2 Chromium 네이티브 샌드박스 강제**: `no_sandbox: 0` 고정, 릴리스 빌드에서 `--no-sandbox`·원격 디버깅 스위치를 제거합니다.
3. **D-3 5중 격리 JS REPL**: 인메모리 전용 `RequestContext`, dead proxy, 네트워크 차단, 엄격 CSP를 적용합니다.
4. **D-4 Job Object 자식 격리**: 모든 보조 실행 파일(`naru-browser-mcp`, `naru-pdf-text`, 외부 MCP 서버)을 `KILL_ON_JOB_CLOSE`와 화이트리스트 환경변수로 격리합니다.
5. **D-5 읽기전용 외부 DB 검사**: 타 브라우저 프로필 읽기는 `SQLITE_OPEN_READONLY` + `TRUSTED_SCHEMA = 0`으로 제한합니다.
6. **D-6 메모리·DOM·NTFS 보안 위생**: DPAPI 평문 zeroize, 확장 내 금지 DOM 싱크 0건, Windows NTFS `SE_DACL_PROTECTED` (`SYSTEM` 및 현재 사용자 SID 전용 ACE) 적용.

---

## 다운로드 및 설치 (Windows x64)

[GitHub Releases (`v1.0.0`)](https://github.com/donggen122-create/NaruBrowser/releases/tag/v1.0.0)에서 받을 수 있습니다.

- **`NaruBrowser-1.0.0-win-x64.msi`**: Windows x64 사용자별 설치기 (`%LOCALAPPDATA%\Programs\NaruBrowser` 설치, 기본 앱 후보 등록, 프로필 `%LOCALAPPDATA%\NaruBrowser\Profile` 유지)
- **`NaruBrowser-1.0.0-win-x64.zip`**: 무설치 포터블 압축판 (`naru-cef.exe` 실행)
- **`SHA256SUMS.txt` / `naru-release-manifest-1.0.0.json`**: 무결성 검증용 해시 및 릴리스 매니페스트

> **Windows SmartScreen 안내 (미서명 빌드)**  
> 이 오픈소스 공개 빌드에는 상용 Authenticode 코드 서명이 적용되어 있지 않습니다. 처음 실행할 때 Windows SmartScreen에서 *"Windows의 PC 보호"* 경고가 뜰 수 있으므로, 실행 전 아래 명령으로 `SHA256SUMS.txt`의 해시값과 일치하는지 확인한 뒤 **추가 정보 → 실행**으로 진행하세요.
>
> ```powershell
> Get-FileHash .\NaruBrowser-1.0.0-win-x64.msi -Algorithm SHA256
> Get-FileHash .\NaruBrowser-1.0.0-win-x64.zip -Algorithm SHA256
> ```

---

## 소스에서 빌드 및 테스트 (Windows x64)

사전 요구사항: Rust(MSVC toolchain), Node.js 22+, Ninja, CMake 4.5+, CEF 156.0.26 Windows x64 minimal 바이너리(`.tools\cef`).

```powershell
# 1. CEF 호스트 DLL 및 보조 바이너리 릴리스 빌드
.\cef-host\tools\build.ps1 -Release

# 2. 실행 번들 생성
.\cef-host\bundle.ps1 -Profile release -ProductVersion 1.0.0 -Output .\target\cef\bundle\naru-cef-1.0.0

# 3. 정적 계약, Clippy 및 테스트 검증
node scripts/Verify-ExtensionTypes.cjs
node --test tests/cef-shell/extension-hygiene.test.cjs
node --test tests/cef-shell/*.test.cjs
cargo clippy --manifest-path cef-host/Cargo.toml --locked --lib --bins -- -D warnings
cargo test --manifest-path cef-host/Cargo.toml --locked
```

---

## 문서, 라이선스 및 서드파티 고지

- **라이선스**: [MIT License](LICENSE)
- **개인정보 안내**: [PRIVACY.md](PRIVACY.md)
- **보안 정책 및 취약점 제보**: [SECURITY.md](SECURITY.md)
- **기여 가이드**: [CONTRIBUTING.md](CONTRIBUTING.md)
- **릴리스 노트**: [docs/RELEASE_NOTES_1.0.0.md](docs/RELEASE_NOTES_1.0.0.md)
- **영상/DRM 재생 안내**: [docs/MEDIA_PLAYBACK.md](docs/MEDIA_PLAYBACK.md)
- **서드파티 라이선스 고지**: [THIRD_PARTY_NOTICES.txt](THIRD_PARTY_NOTICES.txt) (Chromium/CEF BSD-3-Clause, Microsoft Edge WebView2 SDK, Pretendard OFL, 로컬 임베딩 모델, Rust 의존 크레이트)
- **광고 차단 필터 목록**: 기본 구독 필터(`EasyList`, `EasyPrivacy`, `List-KR`, `uBlock Filters`)는 런타임에 각 공식 필터 프로젝트 원격 소스에서 내려받아 적용하며 원저작자의 라이선스를 따릅니다.
