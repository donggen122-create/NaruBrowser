# 나루 일반 탭에서 보호된 영상 재생

## 넷플릭스

Windows의 나루 일반 탭에서 [넷플릭스](https://www.netflix.com/kr/)에 접속합니다. 넷플릭스 홈, 로그인, 둘러보기, 작품과 재생 주소에서는 영상 모드가 자동으로 켜집니다. 주소창 오른쪽에 **영상 모드** 표시가 나타납니다. 창이 좁은 경우 비디오 아이콘으로 표시됩니다.

- 현재 탭에서 로그인하고 작품을 선택합니다. 별도 창을 열거나 알림 권한을 허용할 필요가 없습니다.
- 이전에 CEF에서만 로그인했다면 이 탭에서 한 번 더 로그인해야 할 수 있습니다. 이전 나루 영상 창에서 유지된 로그인은 같은 나루 프로필의 영상 모드에서도 사용할 수 있습니다.
- 기존 버전에서 업데이트했다면 나루를 완전히 종료한 뒤 다시 실행합니다. 오류가 남은 탭에서는 주소창에 넷플릭스 홈 주소를 입력합니다.
- **영상 모드** 표시가 없으면 Windows의 [Microsoft Edge WebView2 런타임](https://developer.microsoft.com/microsoft-edge/webview2/) 설치와 나루 프로필 폴더의 쓰기 권한을 확인합니다. 일반 창에서 확인하세요. 시크릿 창과 앱 창에는 이 모드를 적용하지 않습니다.

## 다른 사이트

주소창 오른쪽 **도구 더보기(⋯) → 탭 영상 모드**를 선택합니다. 사이드바에서 현재 탭을 우클릭한 뒤 **이 탭에서 영상 모드 켜기**를 선택해도 됩니다. 주소창에 권한 요청이 표시되는 중에도 탭 메뉴를 사용할 수 있습니다.

- 현재 페이지를 같은 탭에서 다시 엽니다. 재생 위치가 달라질 수 있습니다. 다른 출처로 이동하는 로그인이나 팝업은 제한됩니다.
- 주소창에서 다른 사이트로 이동하면 CEF로 돌아갑니다. 탭을 바꾸면 그 탭에 해당하는 화면만 표시되며 탭을 닫으면 해당 재생 엔진의 컨트롤러도 닫힙니다.
- 기존 **영상 창** 명령은 별도 창으로 보려는 경우에 사용할 수 있습니다. 넷플릭스 자동 전환은 이 명령을 호출하지 않습니다.

## 개인정보와 동작 범위

일반 사이트는 기존 CEF로 표시합니다. 영상 모드에서는 해당 탭의 웹 콘텐츠 영역을 Windows의 WebView2가 담당합니다. 나루가 Widevine 파일이나 코덱을 별도로 설치하지 않습니다. 영상 모드가 필요한 탭이 없으면 나루가 이 기능용 브라우저를 미리 시작하지 않습니다. 실제로 사용 중에는 추가 프로세스가 메모리를 사용합니다.

방문 주소와 재생 요청은 해당 사이트 및 미디어 서비스로 전송됩니다. 나루가 CEF 쿠키, 비밀번호 또는 AI 대화를 WebView2로 복사하지 않습니다. 영상 모드에는 나루 AI 도구, 호스트 객체, 비밀번호 저장, 확장 프로그램과 나루 광고 차단이 연결되지 않습니다. 자동화 중인 탭은 자동 전환에서 제외합니다.

영상 모드와 기존 영상 창은 같은 나루 프로필의 별도 사이트 데이터 폴더를 사용합니다. 위치는 프로필 아래 naru/media-webview2입니다. 창을 닫아도 로그인 상태가 유지될 수 있습니다. 공용 PC에서는 사이트에서 직접 로그아웃합니다. CEF 기록만 지워도 이 저장소는 남습니다.

## 재생 확인 범위

2026년 12월 14일 Windows x64의 격리된 시험 프로필에서 확인한 결과입니다.

| 확인한 항목 | 결과 |
|---|---|
| 일반 탭에서 H.264, HEVC, AAC, VP9, Opus | 로컬 샘플 및 `MediaSource.isTypeSupported` 5종(H.264/HEVC/AAC/VP9/AV1) 지원·재생 성공 |
| 일반 탭에서 Widevine | [Shaka Player의 공개 Angel One 시험 영상](https://github.com/shaka-project/shaka-player/blob/main/demo/common/assets.js) 실제 재생 + WebView2 내 `com.widevine.alpha` 라이선스 요청 확인 |
| 일반 탭에서 PlayReady (SL2000 / SL3000) | `com.microsoft.playready.recommendation` (`2000`) 및 `.3000` (`3000`) 실 라이선스 취득 및 CENC 스트림 복호화·프레임 디코딩(`currentTime > 2.1s`, `53 frames`, 오류 0건) 확인 |
| 넷플릭스 한국어 공개 페이지 | `ContentHost` 좌표/Z-order 정렬 시각 렌더링, 자동 전환(`pushState` 포함), 기존 탭 ID 유지, 새로고침, 종료 후 복원 확인 |
| 일반 사이트와 이동 | 다른 탭으로 전환·복귀, 뒤로·앞으로, 다른 사이트에서 CEF로 복귀 확인 |
| 넷플릭스 유료 작품 | 계정 로그인 후의 유료 작품 재생·화질 미확인 (기기·계정·HDCP 출력 장치에 따름) |

[넷플릭스 M7701-1003 안내](https://help.netflix.com/ko/node/27451)의 보호 콘텐츠 설정은 Chrome용입니다. 나루와 WebView2는 [넷플릭스가 명시한 공식 지원 브라우저](https://help.netflix.com/ko/node/30081)에 포함되지 않습니다. 각 서비스의 브라우저 인증, 계정, 하드웨어, 출력 장치에 따라 재생과 해상도가 달라질 수 있습니다.

## 변경 경로만 다시 확인하기

일회용 프로필로 실행합니다. 영상 샘플은 시험 중에만 로컬 FFmpeg에서 생성됩니다. 온라인 시험 옵션을 사용하면 공개 Shaka Player, 영상과 Widevine 시험 서버에 연결합니다. 배포용 ZIP이나 MSI에는 디버그 포트가 없습니다. 아래 실창 시험에는 디버그 번들의 실행 파일 경로를 입력합니다.

```powershell
cargo test --locked --offline --lib media_compat::tests
cargo test --locked --offline --manifest-path cef-host/Cargo.toml --lib media_
node --test --test-name-pattern "Netflix watch shortcut|media window uses|topbar overflow toolbar" tests/cef-shell/frame-shell.test.cjs
$debugExe = Read-Host "디버그 번들의 naru-cef.exe 절대 경로"
node tests/cef-media-window-live.cjs "$debugExe" --inline --widevine-demo --netflix-entry
node tests/cef-inline-netflix-live.cjs "$debugExe"
```

온라인 시험을 생략하려면 첫 번째 실창 시험에서 `--widevine-demo`를 뺍니다. 넷플릭스 접속을 생략하려면 --netflix-entry와 다음 줄의 넷플릭스 시작 시험을 제외합니다. HEVC는 기기에 따라 다르므로 실행 결과에서 개별 성공 여부를 확인합니다.
