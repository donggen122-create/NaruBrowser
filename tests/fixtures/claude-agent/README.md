# Claude Windows 브리지 fixture

0.5 통합의 Windows I/O 시험 7개가 모두 통과했다. `CreateFileW`로 접속할 때 최초 DACL에서 발생한 Win32 오류 5는 동일 로그온 SID에 `FILE_READ_ATTRIBUTES`를 추가해 해결했다. [재시험 로그](../../../evidence/v05-windows-fixtures-retry.log)

`fake_cli.rs`는 계정·구독·WebView·실제 Claude CLI·네트워크를 사용하지 않는 Windows 콘솔 프로그램이다. helper와 가짜 CLI의 stdin/stdout을 실제 OS pipe로 연결하고, 제한된 JSON 메시지만 사용한다. `bridge_tests.rs`는 브리지의 private API를 검사하는 `cfg(test)` include 파일이며 7개 실제 I/O 시험을 모두 `#[ignore]`로 지정했다. 일반 단위 시험이 프로세스를 임의로 실행하지 않는다.

## 다시 실행하기

새 런타임의 채팅 시험도 같은 `fake_cli.rs` 실행 파일을 사용한다. 빌드한 파일의 절대 경로를 `NARU_TEST_FAKE_CLI_EXE`에 지정한 뒤 `cargo test --lib claude_chat_native_job_reads_private_inputs_and_releases_pipes_on_cancel -- --ignored`로 실행한다. 합성 프로필에서 지침 파일·표준 입력 읽기, 한글 응답, 취소 뒤 Windows 파일 잠금 해제를 확인한다. 설치된 Claude의 서명만 확인하려면 `cargo test --lib installed_claude_signature_preflight -- --ignored`를 쓴다. 두 시험 모두 구독을 사용하지 않는다.

1. 순수 MCP 모듈과 Windows 브리지 모듈을 등록하고 `serde_json`의 `raw_value` feature를 켠다.
2. 기존 `Win32_Foundation`, `Win32_Security_Cryptography`에 다음 Windows feature를 추가한다.

   ```text
   Win32_Globalization
   Win32_Security
   Win32_Security_Authorization
   Win32_Storage_FileSystem
   Win32_System_Console
   Win32_System_IO
   Win32_System_JobObjects
   Win32_System_Pipes
   Win32_System_Threading
   ```

   `Win32_Globalization`은 env key 정렬·중복 제거와 실행 파일 경로 대조에 `CompareStringOrdinal`을 사용하기 위해 필요하다. 드라이버는 관리 정책을 확인할 때 registry feature를 사용한다.

3. `src/ai/claude_agent_main.rs`를 명시적인 `naru-browser-mcp` console binary로 등록하고 `naru_browser::ai::run_browser_mcp_helper`를 공개한다. GUI/profile 초기화 경로를 호출하지 않는다.
4. `fake_cli.rs`를 테스트 전용 binary로 빌드한다. 기존 `serde_json` 외 추가 의존성은 필요 없다. 배포 대상에 자동 포함하지 말고, 별도 fixture package 또는 명시적인 시험용 target/feature를 사용한다. release GUI와 공유 빌드는 순서대로 수행한다.
5. 출력·캐시·TEMP/TMP와 실행 경로는 D 프로젝트 아래에 둔다. 두 `.exe`의 절대 경로를 다음 환경 변수에 지정한 뒤 단일 테스트 프로세스에서 명시적으로 실행한다.

   ```powershell
   $env:NARU_TEST_FAKE_CLI_EXE = '<D 아래 테스트용 fake CLI 절대 경로>'
   $env:NARU_TEST_MCP_HELPER_EXE = '<D 아래 naru-browser-mcp.exe 절대 경로>'
   cargo test --lib ai::claude_agent::windows_fixtures -- --ignored --test-threads=1
   ```

   환경 변수가 없거나 exe가 없으면 시험은 실패한다. 건너뛴 시험을 성공으로 보고하지 않는다. 가짜 CLI에 전달하는 env는 `SystemRoot`, `WINDIR`, `TEMP`, `TMP`와 브리지가 추가하는 run capability뿐이다. 실제 인증 파일이나 API 자격 증명을 전달하지 않는다.

## 포함한 실제 I/O 시험

| 시험 | 검증할 관찰 |
| --- | --- |
| `windows_fixture_exact_tools_utf8_stdio_and_gated_roundtrip` | CLI stdin의 한글, helper의 분할 UTF-8 NDJSON, initialize→initialized→tools/list, 공통 정의와 동일한 두 schema, CLI gate 전 dispatch 0회, list_tabs/inspect_tab 왕복, CLI exit 0, 종료 후 job 프로세스 0개 |
| `windows_fixture_cancel_pending_host_read_reaps_cli_and_helper` | 호스트가 reply를 보류한 상태에서 취소. fixed Cancelled, CLI/helper 종료, job 0개 |
| `windows_fixture_terminal_and_exit_zero_with_pending_call_never_complete` | 호스트 reply가 남았는데 CLI가 성공 terminal과 exit 0을 내는 상황. helper stdin을 손자에 보유시켜 EOF가 먼저 오지 않게 하고, 브리지는 Ready/PeerClosed를 게시하지 않고 PeerClosedEarly로 거절 |
| `windows_fixture_cancel_mid_frame_reaps_owned_job` | 인증된 같은 job/image peer가 length와 JSON 일부만 전송. 취소 후 pending overlapped read 완료를 회수하고 job 정리 |
| `windows_fixture_wrong_token_never_dispatches` | job/image를 통과하는 peer의 32바이트 capability 한 비트 변조. Handshake 실패, dispatch 0회, job 정리 |
| `windows_fixture_same_image_outside_job_is_rejected_and_not_killed` | 같은 exe와 정확한 capability를 가진 외부 프로세스라도 job 검증에서 거절. bridge shutdown 뒤 외부 프로세스는 계속 살아 있고 시험 자체 guard만 종료 |
| `windows_fixture_shutdown_reaps_whole_owned_tree` | stdin에 막힌 helper와 가짜 CLI가 생성한 손자를 포함해 run job 전체 종료. 보유한 각 process handle signaled 및 job 0개 |

raw peer 시험은 프로세스 identity 검증을 의도적으로 통과하도록 `helper_exe`를 가짜 CLI 자신으로 지정한다. 실제 helper의 routing·stdout 검증은 첫 번째와 두 번째 시험에서 별도로 거친다. 모든 실패와 frame 검증은 고정된 오류만 사용하며 capability를 argv나 진단에 출력하지 않는다.

## 추가로 남은 순차 실연

다른 로그온 SID/원격 접근 거절, helper의 server PID 불일치 거절, 같은 run 두 번째 접속, 5초 frame 정체와 stdout 역압력, handshake 2초/시작 30초/host 90초/run 180초 기한, nested job 충돌, 다른 상속 가능 handle 배제, 공식 CLI의 stdio launcher·토큰 env 확장·첫 system/init 형식·무창 release 실행은 이 fixture 7개만으로 검증되지 않는다. 별도 D 시험 환경에서 진행해야 한다.

`shutdown() == Ok(())`는 worker join과 `ActiveProcesses == 0`, CLI process signaled를 모두 확인한다. `Cleanup`은 회수 확인에 실패한 상태이며 인증 원본을 새 값으로 덮어쓰기 위한 성공 근거로 사용하면 안 된다. `Worker`가 shutdown에서 반환되는 경우는 job drain은 확인했으나 worker join이 실패한 경우다. caller는 정리가 끝난 뒤 credential lease를 종료하며, 불확실한 cleanup은 기존 DPAPI 원본 보존 정책으로 처리한다.

최종 성공은 과거의 `Ready` 관찰만으로 판정하지 않는다. CLI의 valid terminal·exit 0·stdio EOF와 **현재 `PeerClosed`**를 함께 요구한다. CLI exit를 관찰했지만 worker가 아직 실제 helper pipe EOF와 pending/write 정리를 확인하지 못한 구간에서는 `check()`가 `Starting`을 반환한다. exit부터 최대 5초 동안 drain하며, pending 호출이 발견되면 정상 완료를 거절한다.
