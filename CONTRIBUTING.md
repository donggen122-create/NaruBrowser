# Contributing to Naru Browser

Naru Browser 오픈소스 프로젝트에 기여해 주셔서 감사합니다!

## 기본 원칙

1. **보안 불변식 유지 ([SECURITY.md](SECURITY.md))**: Zero-TCP 스킴 브리지(`D-1`), Chromium 샌드박스(`D-2`), 5중 격리 REPL(`D-3`), Job Object 자식 격리(`D-4`), 읽기전용 외부 SQLite(`D-5`), NTFS `PROTECTED_DACL` 및 DOM 싱크 금지(`D-6`) 원칙을 훼손하는 변경은 허용되지 않습니다.
2. **개인정보·시크릿 커밋 금지**: API 키, 쿠키, 사용자 프로필 데이터, 개인 PC 절대 경로(예: `C:\Users\<이름>\...`)가 코드나 테스트에 포함되지 않아야 합니다.
3. **로컬 스모크/E2E 시 일회용 프로필 사용**: 테스트 실행 시 기본 사용자 프로필(`%LOCALAPPDATA%\NaruBrowser\Profile`)을 건드리지 말고 항상 `%LOCALAPPDATA%\Temp\...`의 일회용 `--profile` 경로를 사용하세요.

## 개발 환경 준비 (Windows x64)

- Rust 안정 버전 툴체인 (`cargo`, `clippy`)
- Node.js 22+
- Chromium Embedded Framework (CEF 156.0.26 minimal binary) 및 Ninja / CMake 4.5+

## PR 전 필수 검증 게이트

```powershell
# 1. 확장 타입 계약 및 정적 위생 검사
node scripts/Verify-ExtensionTypes.cjs
node --test tests/cef-shell/extension-hygiene.test.cjs
node --test tests/cef-shell/*.test.cjs

# 2. 크로스 플랫폼 계약 검증
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/Verify-CrossPlatformContract.ps1 -SkipCargo

# 3. Rust Clippy (경고 0건) 및 단위 테스트
cargo clippy --locked --lib -- -D warnings
cargo clippy --locked --bin naru-cli -- -D warnings
cargo clippy --manifest-path cef-host/Cargo.toml --locked --lib --bins -- -D warnings
cargo clippy --manifest-path server/Cargo.toml --locked -- -D warnings
cargo test --manifest-path cef-host/Cargo.toml --locked
cargo test --manifest-path server/Cargo.toml --locked
```

## 버그 제보

- 일반 버그·기능 제안: GitHub Issues 이용 (로그 첨부 시 개인정보·계정·URL 쿼리 제거 필수)
- 보안 취약점: [SECURITY.md](SECURITY.md)의 비공개 보안 권고 경로 이용
