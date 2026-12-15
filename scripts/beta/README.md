# 나루 Windows 베타

관리자 권한 없이 사용자별로 설치합니다. 기본 설치 위치는 `%LOCALAPPDATA%\NaruBrowser\Beta`입니다. `-InstallRoot`에 새 폴더나 비어 있는 전용 폴더를 지정할 수 있습니다. 설치 후에는 해당 루트를 모든 명령에 동일하게 지정합니다.

## 베타를 처음 사용할 때

로컬 베타를 실행하는 데 서명 인증서를 구매하거나 설정할 필요가 없습니다. Windows x64 베타 키트 ZIP의 압축을 모두 풉니다. 이 안내 파일과 같은 폴더에서 PowerShell을 열고 아래의 설치와 시작 명령을 실행합니다. 새 탭의 **모델 계정 연결**에서 대화에 쓸 모델 계정을 연결하거나 나중에 연결할 수 있습니다. **설정 → 기기와 도구**에서는 북마크 동기화, 원격 작업, 로컬 Vault와 프로젝트 터미널을 엽니다.

두 기기 사이에서 북마크·탭 그룹·새 탭 바로가기·저장한 기억을 전송하거나 원격 작업을 주고받으려면 사용자 소유의 나루 서버와 기기 토큰이 필요합니다. 선택 구성 요소인 `server/naru-server.exe`와 [기기 연결 안내](DEVICE_SETUP.md)를 함께 제공합니다. 대화의 마이크를 누르면 로컬 음성 인식 가능 여부를 확인합니다. 언어 팩이 필요한 PC에서는 **언어 팩 설치**를 누른 뒤, 설치가 끝나면 **음성 입력**을 눌러 초안에 받아쓸 수 있습니다.

## 사이트 로그인 CSV와 Vault 백업

다른 브라우저에서 내보낸 사이트 로그인을 옮기려면 **설정 → 브라우저 데이터 → 사이트 비밀번호 CSV 가져오기**에서 **파일 선택**을 누릅니다. 나루에서 확인한 CSV의 첫 줄은 `name,url,username,password`입니다. 가져온 항목은 **저장된 사이트 비밀번호**에서 확인합니다. 내보낸 CSV에는 비밀번호가 평문으로 들어 있으므로 보관 위치에 주의하세요.

나루 Vault의 이름과 값은 **설정 → 기기와 도구 → Vault → 암호화 백업 저장**에서 `.naruvault` 파일로 옮깁니다. 다른 프로필에서 **백업에서 복원**을 누르고 백업 암호를 입력하면 새 이름만 추가됩니다.

## 더블클릭 설치 프로그램 (MSI)

PowerShell 없이 설치하려면 별도로 제공하는 `NaruBrowser-<버전>-x64.msi`를 더블클릭합니다. 관리자 권한과 실행 정책 변경이 필요 없고, 현재 사용자의 `%LOCALAPPDATA%\Programs\NaruBrowser`에 설치하며 시작 메뉴 바로 가기와 앱 및 기능의 제거 항목을 만듭니다. 이 ZIP 베타 설치와는 별개입니다. 만드는 방법과 업그레이드 규칙은 [Windows 설치 프로그램 안내](../windows-installer/README.md)를 따릅니다.

## 설치, 시작, 업데이트, 복구

```powershell
$appZip = (Get-Item .\NaruBeta-*.zip -Exclude '*-Windows-x64.zip').FullName
.\Manage-NaruBeta.ps1 -Action Install -Package $appZip
.\Manage-NaruBeta.ps1 -Action Start
.\Manage-NaruBeta.ps1 -Action Update -Package $appZip
.\Manage-NaruBeta.ps1 -Action Recover
```

업데이트와 복구 전에 베타 창과 도우미 프로세스를 닫습니다. 업데이트는 새 폴더에 ZIP 전체를 풀고 검증한 뒤 베타 실행 버전을 바꿉니다. 업데이트가 실패하거나 게시 전에 중단되면 기존 실행 버전을 계속 사용합니다. 복구는 직전 버전의 파일을 다시 확인한 뒤 실행 버전을 바꿉니다. 현재 앱이 손상됐거나 사라져도 새 ZIP으로 업데이트할 수 있습니다. 이때 직전 버전이 온전하면 복구용으로 유지합니다. 두 버전 모두 복구할 수 없으면 새 ZIP으로 설치를 복구하고 복구 대상은 비웁니다. 확인에 실패한 기존 폴더는 조사할 수 있도록 남겨 둡니다.

`state.json`이 사라졌거나 손상된 ZIP 설치도 `-Action Recover`로 복구할 수 있습니다. 설치 폴더에 후보가 하나면 파일 크기와 SHA-256을 확인하고 그 버전으로 복구합니다. 여러 개면 표시된 버전과 ID를 보고 `-Action Recover -Generation <ID>`로 선택합니다. 프로필과 기존 앱 파일은 그대로 사용하며 원래 ZIP은 필요하지 않습니다. 상태 파일을 재구성할 때는 직전 버전을 비워 둡니다.

ZIP과 현재 설치의 버전 및 파일 내용이 검증을 거쳐 모두 일치하면 ZIP을 다시 풀지 않고 기존 복구 대상을 유지합니다. 버전 번호가 같아도 파일 내용이 다르면 업데이트하며, 설치가 손상된 경우에는 같은 ZIP으로도 복구할 수 있습니다.

첫 설치가 압축을 푸는 도중 중단되면 같은 명령을 다시 실행합니다. 설치 관리자가 중단된 설치의 임시 파일을 정리하고 새로 검증한 앱으로 설치를 마칩니다. 업데이트가 중단된 경우에도 같은 방식으로 다시 시도할 수 있습니다.

모든 베타 버전의 프로필은 설치 루트 아래 `profile`에 별도로 저장됩니다. 복구는 앱 버전만 바꿉니다. 앱이 프로필 형식을 변경한 릴리스에서 이전 버전으로 돌아갈 계획이라면 업데이트 전에 앱을 닫고 베타 프로필을 별도로 백업합니다.

## 프로필 및 대화 CLI

PowerShell에서 다음 명령을 실행하면 설치된 베타의 CLI가 해당 베타 프로필을 사용합니다. 별도 경로에 설치했다면 각 명령에 `-InstallRoot 'D:\나루 베타'`처럼 설치할 때 지정한 경로를 추가합니다.

```powershell
.\Manage-NaruBeta.ps1 -Action Cli
.\Manage-NaruBeta.ps1 -Action Cli -CliArgs @('--json', 'profiles', 'list') | ConvertFrom-Json
.\Manage-NaruBeta.ps1 -Action Cli -CliArgs @('sessions', 'list', '--limit', '10')
.\Manage-NaruBeta.ps1 -Action Cli -CliArgs @('sessions', 'inspect', '<대화 ID>')
.\Manage-NaruBeta.ps1 -Action Cli -CliArgs @('sessions', 'inspect', '<대화 ID>', '--latest')
.\Manage-NaruBeta.ps1 -Action Cli -CliArgs @('sessions', 'open', '<대화 ID>')
```

`-CliArgs`에는 명령과 값을 배열의 별도 항목으로 입력합니다. `--json`은 `profiles` 또는 `sessions` 앞에 넣습니다. CLI가 반환한 `$LASTEXITCODE`는 성공 시 `0`, 작업 실패 시 `1`, 인수 오류 시 `2`입니다. 설치된 베타에 CLI가 없으면 CLI를 포함한 새 베타로 업데이트합니다. 설정에서 **CLI**를 검색하면 전체 명령을 볼 수 있습니다.

## MCP 클라이언트 연결

키트 폴더에서 `.\Manage-NaruBeta.ps1 -Action McpConfig`를 실행하면 현재 키트와 설치 루트의 절대 경로가 들어간 연결 설정이 출력됩니다. 설치 위치를 지정했으면 같은 `-InstallRoot`를 사용합니다. 이 설정은 업데이트 후에도 사용할 수 있습니다.

MCP 클라이언트에 전송 방식 `stdio`를 선택하고, 명령을 `powershell.exe`로 지정합니다. 아래는 `command`와 `args`를 사용하는 클라이언트의 설정 예입니다. `-File` 뒤에는 압축을 푼 키트의 `Manage-NaruBeta.ps1` 절대 경로를 넣습니다. 별도 위치에 설치했다면 인수 끝에 `"-InstallRoot", "D:\\나루 베타"`를 추가합니다.

```json
{
  "mcpServers": {
    "naru": {
      "command": "powershell.exe",
      "args": [
        "-NoLogo", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass",
        "-File", "D:\\NaruBetaKit\\Manage-NaruBeta.ps1", "-Action", "Mcp"
      ]
    }
  }
}
```

클라이언트가 실행할 때마다 설치 관리자가 현재 활성 버전의 CLI를 찾아 ZIP 베타 프로필로 연결합니다. `-Action Cli -CliArgs mcp`도 같은 방식으로 연결됩니다. MCP 연결 중에도 브라우저를 시작하고 일반 CLI 명령을 실행할 수 있습니다. 업데이트나 복구 전에는 브라우저를 닫고 MCP 클라이언트에서 나루 서버 연결을 종료합니다.

## 패키지 만들기

릴리스 빌드를 준비한 뒤 저장소 루트에서 다음 명령으로 새 CEF 번들과 Windows x64 키트를 만듭니다. 공개 배포는 별도 절차이며, 서명은 아래 선택 절차를 따릅니다.

```powershell
$betaBuild = Join-Path (Get-Location) 'target\beta\0.8.0-beta.4'
$betaBundle = Join-Path $betaBuild 'bundle'
.\cef-host\bundle.ps1 -Profile release -Output $betaBundle -ProductVersion 0.8.0-beta.4
.\scripts\beta\New-NaruBetaKit.ps1 -Source $betaBundle -Version 0.8.0-beta.4 -Server .\target\release\naru-server.exe -Output (Join-Path $betaBuild 'NaruBeta-0.8.0-beta.4-Windows-x64.zip')
```

키트에는 앱 ZIP과 체크섬, 설치 도구, 기기 등록 도구, 나루 서버가 들어갑니다. `-Source`는 앱 ZIP을 키트 안에 직접 기록하므로 디스크에는 키트와 키트 체크섬만 생성합니다. 앱 ZIP만 필요하면 `New-NaruBetaPackage.ps1 -Source $betaBundle -Version <버전> -Output <앱 ZIP 경로>`를 사용합니다. 이미 만든 앱 ZIP과 체크섬으로 키트를 만들 때는 다음 명령을 실행합니다.

```powershell
.\scripts\beta\New-NaruBetaKit.ps1 -Package (Join-Path $betaBuild 'NaruBeta-0.8.0-beta.4.zip') -Server .\target\release\naru-server.exe -Output (Join-Path $betaBuild 'NaruBeta-0.8.0-beta.4-Windows-x64.zip')
```

독립적인 경로로 확인한 앱 ZIP SHA-256 값이 있으면 `-ExpectedSha256`으로 지정할 수 있습니다. 체크섬은 파일의 무결성을 확인합니다. 패키지 게시자를 확인하는 ZIP 서명은 이 절차에 포함되지 않으며, 아래 Authenticode 서명은 실행 파일에만 적용됩니다.

## 선택: Authenticode 서명

서명은 명시적으로 실행할 때만 수행합니다. 서명 단계는 원본 번들과 서버 파일을 수정하지 않고, 새 스테이징 폴더에 복사본을 만든 뒤 번들 최상위의 `naru-cef.dll`, `naru-browser-mcp.exe`, `naru-pdf-text.exe` 세 파일을 서명합니다. 새 번들에 포함된 `naru-open.exe`, `naru-cli.exe`와 `-Server`로 지정한 `naru-server.exe`도 함께 서명합니다. 필수 세 파일 중 하나라도 없으면 중단합니다. `naru-cef.exe`는 이름을 바꾼 CEF 벤더 부트스트랩이므로 서명하지 않고, 그 밖의 `naru-*` 파일과 하위 폴더의 같은 이름 파일, `libcef.dll` 등 업스트림 파일도 바이트 그대로 복사합니다. 인증서는 Windows 개인 인증서 저장소(기본 CurrentUser, `-MachineStore`를 주면 LocalMachine과 `signtool /sm`)에 미리 설치되어 있어야 하며(개인 키 포함, 유효 기간 내, 코드 서명 용도), RFC 3161 타임스탬프 URL은 직접 준비해야 합니다. 저장소에는 자격 증명이 없습니다. 서명 후 모든 서명이 `Valid`이고 지정한 인증서로 만들어졌으며 타임스탬프가 있는지 확인하고, 하나라도 실패하면 출력을 만들지 않습니다.

```powershell
.\scripts\beta\Sign-NaruBeta.ps1 -Source $betaBundle -Server .\target\release\naru-server.exe -Output (Join-Path $betaBuild 'signed') -CertificateThumbprint <40자리 지문> [-MachineStore] -TimestampUrl <타임스탬프 URL>
.\scripts\beta\New-NaruBetaKit.ps1 -Source (Join-Path $betaBuild 'signed\bundle') -Version 0.8.0-beta.4 -Server (Join-Path $betaBuild 'signed\server\naru-server.exe') -Output (Join-Path $betaBuild 'NaruBeta-0.8.0-beta.4-Windows-x64.zip') -RequireSignedNaruBinaries -RequireSignedServer
```

`-RequireSignedNaruBinaries`는 필수 세 파일과 번들에 포함된 `naru-open.exe`, `naru-cli.exe`의 타임스탬프 서명을 검사합니다. PFX 파일이나 비밀번호 입력은 지원하지 않습니다. `signtool.exe`가 PATH나 Windows SDK에 없으면 `-SignTool`로 지정합니다. 스테이징 폴더의 `signing-report.json`에 서명한 파일과 그대로 보존한 파일이 기록됩니다. 서명하지 않는 기본 절차와 설치 프로그램의 서명 없는 로컬 설치는 그대로 동작합니다. `Test-NaruBetaSigning.ps1`는 더미 파일과 로컬 cmdlet으로 허용 목록, 불완전·서명 없는 입력 거부, 서명 없는 패키징, 엄격 사전 검사를 확인하며 실제 인증서나 `signtool`을 쓰지 않습니다. 서명된 결과 자체는 실제 인증서로 운영자가 확인해야 합니다.

## 패키지와 설치 구조

- ZIP 루트에는 UTF-8 `manifest.json`과 `app/`으로 시작하는 파일 항목이 있습니다.
- 매니페스트에는 `schema: 1`, `channel: "beta"`, `version`과 `files` 배열이 있습니다. 각 파일은 `path`(앱 기준 상대 경로, 구분자는 `/`), `bytes`, `sha256`으로 기록합니다. 매니페스트와 ZIP의 파일 목록, 종류, 크기, SHA-256을 대조합니다.
- `versions/<id>/app`은 각 버전의 온전한 실행 파일 집합이며 `versions/<id>/manifest.json`은 그 버전의 매니페스트입니다. `state.json`의 `active`와 `previous`는 현재와 직전 버전 ID입니다.

`Test-NaruBeta.ps1`는 작업 트리의 `.tools/temp` 아래 가짜 패키지를 사용해 설치, 업데이트 실패, 실행 중 전환 거부, 같은 ZIP의 재적용, 복구와 프로필 보존을 검사합니다.

`Test-NaruBetaMcp.ps1`는 임시 설치에 시험용 실행 파일을 두고 MCP 양방향 통신, UTF-8, 입력 파이프를 닫았을 때의 종료 코드, 클라이언트 작업 개체 안에서 실행기를 강제 종료했을 때의 정리, 연결 중 브라우저 시작과 버전 전환 차단을 검사합니다.
