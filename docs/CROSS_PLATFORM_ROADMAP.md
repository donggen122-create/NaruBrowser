# NaruBrowser 크로스 플랫폼 보안·아키텍처 이행 로드맵 (Windows → Linux / macOS)

> 본 문서는 `docs/CODE_REVIEW.md` 제3장의 Windows 보안 불변식(DPAPI/Vault DEK, Low IL + Restricted Token + Job Object + Mitigation Policy, `FILE_FLAG_OPEN_REPARSE_POINT` + DACL 원자적 저장, CEF Views 호스트 격리)을 **Linux 및 macOS로 이식할 때 보안 강도를 절대 약화시키지 않기 위한 1:1 동등성 설계 명세**이다.

---

## 1. 플랫폼 추상화 계층 (`naru_platform` 경계)

현재 Windows 전용으로 구현된 4개 핵심 보안 서브시스템을 플랫폼 독립 트레이트로 분리한다.

| 서브시스템 | 현재 Windows 구현 | 추상 트레이트 (예정) | 핵심 보안 불변식 |
| :--- | :--- | :--- | :--- |
| **Vault / 키 보관함** | DPAPI + AES-256-GCM DEK + Windows Hello CNG | `PlatformSecretStore` | DEK/평문 비밀 디스크 미저장, 체크아웃 시 `ZeroizingBytes` 반환 및 Drop 즉시 휘발 소거 |
| **격리 채널 플러그인** | `CreateRestrictedToken` (Low IL `S-1-16-4096`) + `JobObject` + `PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY` + `CreateFileW` 핀닝 | `PlatformIsolatedPlugin` | 파일 해시·경로 검증과 실행 사이 TOCTOU 차단, 부모 환경변수·비밀 파일 접근 물리적 거부 |
| **프로필 파일 보안** | `PROTECTED_DACL` + `FILE_FLAG_OPEN_REPARSE_POINT` + `GetFileInformationByHandle` (`nNumberOfLinks == 1`) + `MoveFileExW` | `PlatformPrivateFs` | 심볼릭 링크/정션/하드링크 선점 차단, `0700`/`0600` 소유자 전용 접근, 크래시 안전 원자 교체 |
| **CEF 프레임 호스트** | Win32 HWND + CEF Alloy Views + 로컬 HTTP 루프백 토큰 게이트 | `PlatformCefHost` | 비공개(OTR) 창 상태 디스크 0바이트 격리, 확장 페이지별 `RestrictedPage` 최소 권한 |

---

## 2. Linux 이행 설계 (Kernel 6.2+ 기준 및 Ubuntu 24.04+ 호환)

### 2.1 격리 플러그인 실행 (`PlatformIsolatedPlugin`)
- **바이너리 핀닝 + FD 기반 실행 (TOCTOU 제거)**:
  - `openat2(AT_FDCWD, path, RESOLVE_NO_SYMLINKS | RESOLVE_NO_MAGICLINKS | RESOLVE_BENEATH)` 로 정규화·비심볼릭 링크 핸들 확보 및 `statx`/`fstat`로 `nlink == 1`과 소유자/권한(`mode & 0o022 == 0`) 검증 후, 잠긴 FD로부터 직접 SHA-256을 계산·대조한다.
  - 실행은 구형 glibc에서 `/proc` 마운트를 요구하는 `fexecve(fd)` 대신 **`execveat(fd, "", argv, envp, AT_EMPTY_PATH)`** 를 1순위로 사용한다(컨테이너·최소 chroot 환경 호환).
- **파일시스템·네트워크·시스템 콜 샌드박스**:
  - **Landlock ABI v3+ (Linux 6.2 이상 필수 명시)**: 프로필 디렉터리(`vault.dpapi`, `channels.json`, `workspace-sessions.json`) 및 민감 설정 경로에 대한 읽기/쓰기 규칙을 미포함(Allowlist 외 전면 `EACCES`)하여 프로세스 수준 접근을 차단한다.
  - **파일 디스크립터 정리 (Linux 5.9+ 필수 명시)**: `execveat` 직전 자식 프로세스에서 `close_range(3, ~0U, CLOSE_RANGE_UNSHARE)` 를 호출하여 부모의 비밀 FD 누수를 원천 차단한다(커널 5.9 미만 환경은 지원 대상에서 제외하거나 Fail-Closed).
  - **Ubuntu 24.04+ AppArmor 비특권 User Namespace 제한 대응**:
    - `CLONE_NEWUSER` 생성이 `kernel.apparmor_restrict_unprivileged_userns = 1` 정책으로 차단(`EPERM`)된 배포판 환경에서는 `CLONE_NEWUSER` 획득 실패로 전체 기능을 마비시키지 않고, **`PR_SET_NO_NEW_PRIVS(1)` + Landlock v3+ + `seccomp-bpf` 화이트리스트 필터 + `RLIMIT_AS`/`RLIMIT_NPROC`/`RLIMIT_NOFILE`** 조합으로 Fail-Closed 격리 실행하는 폴백 경로를 명시적으로 제공한다.
    - 단, Landlock 또는 `seccomp-bpf` 적용 자체가 실패한 경우에는 **절대 비격리 상태로 실행하지 않고 즉시 Fail-Closed 중단**한다.

### 2.2 비밀 저장소 및 Private FS (Linux)
- **Vault 키 보호**: Linux Secret Service (`libsecret` / KWallet) 또는 TPM2 PKCS#11 기반 KEK 봉인 + 마스터 비밀번호 Argon2id/DEK 2계층 유지. 데스크톱 키링이 잠겨 있거나 미설치 시 마스터 비밀번호 단독 Fail-Closed 모드 지원.
- **프라이빗 파일 원자성**: `O_NOFOLLOW | O_CLOEXEC | O_CREAT | O_EXCL` + `0o600` 임시 파일 생성 후 `fsync(file)` -> `renameat2(..., 0)` (원자적 덮어쓰기; `RENAME_EXCHANGE`는 상호 교환 전용) -> `fsync(dir_fd)`.

---

## 3. macOS 이행 설계 (App Sandbox / XPC / Notarization)

### 3.1 격리 플러그인 실행 아키텍처 (단기 vs 장기 구분)
- **단기 / 비-App-Store 공증(Notarized `.app`) 임시 경로**:
  - `sandbox_init_with_parameters` 는 Apple 공식 **deprecated** API이므로 신규 장기 아키텍처의 종착점으로 삼지 않는다. 단기 공증 `.dmg`/`.app` 배포 전환기에 한해 최소 프로필 검증 용도로만 제한하고, 반드시 Apple Hardened Runtime(`com.apple.security.cs.*` 예외 최소화)과 코드 서명 검증(`SecStaticCodeCheckValidityWithErrors` + SHA-256 핀)을 결합한다.
- **장기 표준 아키텍처 — App-Sandboxed XPC Service**:
  - 외부 채널 플러그인 어댑터를 메인 브라우저 번들 내 독립 **XPC Service**(`NSXPCConnection` + App Sandbox entitlement)로 캡슐화한다.
  - XPC 서비스 엔타이틀먼트에 `com.apple.security.app-sandbox = true` 를 강제하고, 파일시스템 접근 권리(`user-selected`, `home` 등)를 부여하지 않음으로써 커널/Seatbelt 수준에서 `~/Library/Application Support/NaruBrowser/` 내 Vault·세션 파일 접근을 원천 차단한다.
  - 토큰 전달은 XPC 메모리 인자 + `zeroize` 로만 수행하며 argv/환경변수/디스크 사용을 금지한다.

### 3.2 비밀 저장소 · 원자적 디스크 · CEF Views (macOS)
- **Keychain & Biometric Auth**: macOS Keychain (`SecAccessControlCreateWithFlags`, `biometryCurrentSet`)을 통해 Windows Hello와 동등한 DEK 하드웨어 봉인 제공.
- **Private FS**: `O_NOFOLLOW` (심볼릭 링크 시 `ELOOP` 거부; `O_SYMLINK` 병용 금지 또는 `O_SYMLINK` + `fstat(S_ISLNK)` 검증으로 명시 구분) + `F_FULLFSYNC` (`fsync` 대신 디스크 컨트롤러 플러시 보장) + `rename(2)`.
- **코드 서명 · 공증(Notarization) 파이프라인**: `codesign --options runtime --timestamp` -> `xcrun notarytool submit --wait` -> `xcrun stapler staple`.

---

## 4. 단계별 이행 마일스톤 및 CI 수용 게이트

| 단계 | 범위 | 검증 게이트 |
| :--- | :--- | :--- |
| **M1 (추상화 분리)** | `PlatformSecretStore`, `PlatformIsolatedPlugin`, `PlatformPrivateFs`, `PlatformCefHost` 트레이트 추출 ([src/platform/mod.rs](../src/platform/mod.rs)) 및 Windows 실행 연결 백엔드 ([src/platform/windows.rs](../src/platform/windows.rs), `runtime_wired: true`, DPAPI `hardware_backed() == false`) | **Windows 단위/정책 테스트 통과** (`platform::tests::windows_m1_parity_secret_fs_and_plugin_policy`, 4대 Clippy `-D warnings` 0건) |
| **M2 (Linux 런타임)** | `PinnedLinuxBinary` FD 핀닝(`execveat(AT_EMPTY_PATH)`·아키텍처별 `O_NOFOLLOW`·가변 인자 `prctl`·`RLIMIT_*`·디렉터리 `fsync` 전파) + Landlock v3+ + `close_range` + Ubuntu 24.04 `no_new_privs` + `seccomp-bpf` 폴백 + `O_NOFOLLOW` + `renameat2(..., 0)` ([src/platform/linux.rs](../src/platform/linux.rs), `runtime_wired: false`) | **정책·계획 단위 테스트 Windows 통과** (`platform::tests::linux_m2_*`, Fail-Closed `unprobed()` 기본값); 실제 Linux 네이티브 컴파일 및 커널 격리는 `.github/workflows/cross-platform-ci.yml` (`ubuntu-24.04`) 실행 대상 |
| **M3 (macOS 런타임)** | Keychain `biometryCurrentSet` + `O_NOFOLLOW` + `F_FULLFSYNC` + `PinnedMacOsBinary` + App-Sandboxed XPC Service 엔타이틀먼트 검증기 ([src/platform/macos.rs](../src/platform/macos.rs), `runtime_wired: false`, `hardware_backed() == false`, `sandbox_init` deprecated API 영구 금지) | **XPC·Keychain 정책 테스트 Windows 통과** (`platform::tests::macos_m3_*`); 실제 macOS 빌드·서명·공증 스모크는 `.github/workflows/cross-platform-ci.yml` (`macos-15`) 실행 대상 |
| **M4 (통합 릴리스)** | Windows / Linux / macOS 3대 OS 매트릭스 CI 워크플로 ([.github/workflows/cross-platform-ci.yml](../.github/workflows/cross-platform-ci.yml)) 및 정적·계약 게이트 ([scripts/Verify-CrossPlatformContract.ps1](../scripts/Verify-CrossPlatformContract.ps1), `-SkipCargo` 시 `STATIC_ONLY_PASS` 분리 출력) | **정적 계약 게이트 통과 (`STATIC_ONLY_PASS`)** 및 Windows 4대 Clippy/단위 테스트 실측; Ubuntu 24.04 / macOS 15 실기 러너 및 `chrome-extension`/전체 바이너리 실기 실행은 CI 실행 대기 |
