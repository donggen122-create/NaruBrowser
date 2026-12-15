# 나루 Windows 설치 프로그램 (MSI, 사용자별)

`New-NaruInstaller.ps1`은 CEF 번들 폴더로 Windows x64용 사용자별 설치 프로그램(`.msi`)을 만듭니다. 사용자는 `.msi`를 더블클릭하기만 하면 됩니다. 설치에는 Windows Installer(`msiexec`)만 사용하며 PowerShell, 관리자 권한, 실행 정책 변경, 네트워크가 필요하지 않습니다. 사용자 정의 동작(Custom Action)이 없습니다.

## 만들기

릴리스 번들을 준비한 뒤 저장소 루트에서 실행합니다(개발자 PC 전용, Windows PowerShell 5.1 또는 PowerShell 7).

```powershell
.\scripts\windows-installer\New-NaruInstaller.ps1 -Source <번들 폴더> -Version 0.8.0-beta.4 -Output <출력 폴더>\NaruBrowser-0.8.0-beta.4-x64.msi
```

- 번들의 `.pdb`는 제외하고, 경로 규칙과 필수 파일 검사는 베타 ZIP(`scripts/beta/BetaPackage.ps1`)과 같습니다. 로컬 드라이브 경로만 받으며 링크·정션, 대소문자만 다른 중복 경로, 160자를 넘는 상대 경로는 거부합니다.
- 파일은 해시를 확인한 뒤 ASCII 키 이름으로 임시 폴더에 복사하고 Windows 기본 `makecab.exe`로 압축해 MSI 안에 넣습니다. 데이터베이스 코드 페이지는 65001이라 한글 등 유니코드 파일 이름을 그대로 보존합니다. 임시 폴더는 끝나면 지웁니다.
- 버전 정보가 없는 파일은 Windows Installer 형식의 해시를 저장해 복구 시 내용이 같은 파일을 다시 쓰지 않도록 합니다. [MsiFileHash 테이블](https://learn.microsoft.com/en-us/windows/win32/msi/msifilehash-table)
- 출력 `.msi`와 `.msi.sha256`이 이미 있으면 멈춥니다. `-Icon <파일.ico>`로 앱 및 기능 아이콘을 바꿀 수 있습니다. `-ProductName`과 `-Manufacturer`도 ASCII 값으로 지정할 수 있습니다.
- WiX, msitools 등 외부 도구를 내려받지 않습니다. Windows의 `msi.dll`을 직접 호출합니다.

## 설치 결과

- 설치 위치: `%LOCALAPPDATA%\Programs\NaruBrowser` (버전 번호 없는 고정 폴더). 64비트 패키지(`x64;1042`), 압축 미디어, 권한 상승 없음.
- 시작 메뉴(현재 사용자)에 바로 가기 하나: `naru-cef.exe "--profile=%LOCALAPPDATA%\NaruBrowser\Profile"`, 작업 폴더는 설치 폴더입니다. 프로필은 설치 폴더 밖에 있고 설치 프로그램이 만들거나 소유하지 않으므로 업그레이드와 제거 후에도 남습니다. 앱이 첫 실행에서 만듭니다.
- 앱 및 기능(프로그램 추가/제거)에 등록되며 제거·복구가 가능합니다(변경은 없음). `HKCU\Software\NaruBrowser\Installer`에 설치 위치를 기록합니다.
- 표준 CEF 번들이 포함하는 `naru.ico`를 앱 및 기능, 시작 메뉴 바로 가기, 기본 앱 및 파일 연결에 사용합니다. 이 파일이 없는 이전 번들에서는 바로 가기와 기본 앱 등록이 실행 파일의 아이콘을 사용합니다.
- 화면은 Windows Installer 기본 진행 창입니다(`LIMITUI=1`, 별도 대화 상자 없음). 설치 후 앱을 자동으로 실행하지 않습니다.

시작 메뉴에는 베타용 이름과 정식판 이름이 각각 등록됩니다. 새 제작기는 두 바로 가기를 별도 구성 요소로 관리합니다. 베타 83까지 설치된 기존 바로 가기는 정식판으로 업그레이드할 때 기존 베타 이름과 버전 범위를 확인해 정리합니다.

## Windows 기본 앱 등록 (선택형)

MSI는 나루를 Windows 기본 앱의 **후보**로만 등록합니다. 기본 브라우저를 바꾸지 않으며 `UserChoice`, 정책, 공용 `.htm`/`.html`/`.pdf`/`.mht`/`.mhtml`/`http`/`https` 키를 쓰지 않습니다. 사용자가 직접 **설정 > 앱 > 기본 앱 > Naru Browser**(또는 `ms-settings:defaultapps?registeredAppUser=NaruBrowser`)에서 http, https, .htm, .html, .pdf, .mht, .mhtml을 나루로 고를 때만 적용됩니다.

- 별도 기능 `DefaultApps`(`Main`의 하위, 기본 설치)의 구성 요소 `c_defaultapps`가 `Registry` 테이블로 현재 사용자(HKCU)에만 씁니다. ProgId·Extension 테이블은 공용 확장자 키를 건드리므로 쓰지 않습니다. 등록 없이 설치하려면 `msiexec /i <msi> REMOVE=DefaultApps`.
  - `Software\Clients\StartMenuInternet\NaruBrowser`: 이름, 아이콘, `shell\open\command` = `naru-cef.exe "--profile=%LOCALAPPDATA%\NaruBrowser\Profile"`, `Capabilities`(ApplicationName·Description·Icon, `StartMenu`, `URLAssociations` http·https → `NaruBrowser.URL`, `FileAssociations` .htm·.html → `NaruBrowser.HTML`, .pdf → `NaruBrowser.PDF`, .mht·.mhtml → `NaruBrowser.WebArchive`).
  - `Software\RegisteredApplications`의 값 하나: `NaruBrowser` = 위 `Capabilities` 경로.
  - ProgID `Software\Classes\NaruBrowser.URL`, `Software\Classes\NaruBrowser.HTML`, `Software\Classes\NaruBrowser.PDF`, `Software\Classes\NaruBrowser.WebArchive`: 이름, 아이콘, `Application`, `shell\open\command` = `"<설치 폴더>\naru-open.exe" "%1"`.
- 제거·업그레이드는 위 나루 소유 키 세 개(`-` 행으로 하위 키까지)와 `RegisteredApplications`의 `NaruBrowser` 값만 지웁니다. 사용자가 고른 기본값(`UserChoice`)은 Windows가 관리합니다.
- `naru-open.exe`(`src/bin/naru-open.rs`, GUI 서브시스템)는 인수를 정확히 하나만 받습니다. 절대 `http(s)://` 주소이거나 드라이브 문자로 시작하는 기존 로컬 `.htm`/`.html`/`.pdf`/`.mht`/`.mhtml` 파일(UNC·`\\?\`·`..`·대체 데이터 스트림 제외)만 통과하고 나머지는 경고 창을 띄우고 거부합니다. 주소는 `url` 크레이트로 다시 직렬화(파일은 `file:///`)한 뒤 같은 폴더의 `naru-cef.exe`만, 명령 셸 없이 `"--profile=<알려진 폴더 LocalAppData>\NaruBrowser\Profile" "--url=<주소>"`로 시작합니다. 외부 링크는 처음에는 기본 프로필로 열립니다.
- MSI 번들에는 베타 ZIP 필수 파일 외에 `naru-open.exe`가 꼭 있어야 합니다(`cef-host\tools\build.ps1`이 빌드, `cef-host\bundle.ps1`이 복사). ZIP 베타 도구는 이 파일 없이도 그대로 동작하며, 서명 도구는 있으면 함께 서명합니다.
- ZIP 베타(`Manage-NaruBeta.ps1`, `%LOCALAPPDATA%\NaruBrowser\Beta`)와는 별개로 설치되며 서로 건드리지 않습니다.

## 버전과 업그레이드

베타 83부터 새 파일과 바로 가기를 설치하고 새 제품 등록을 확정한 뒤 이전 제품을 제거합니다. 파일 설치 중 실패하면 Windows Installer가 교체한 파일을 되돌리며 이전 제품 등록은 유지됩니다. 업그레이드할 때 설치 관리자는 파일별 구성 요소 GUID로 이전 설치 위치를 조회하고 그 폴더의 해당 파일만 교체 대상으로 지정합니다. Windows 파일 버전이 같은 DLL도 교체할 수 있습니다. [Windows Installer 작업 순서](https://learn.microsoft.com/en-us/windows/win32/msi/removeexistingproducts-action)

모든 빌드는 같은 UpgradeCode를 쓰고 빌드마다 새 ProductCode·PackageCode를 받습니다. 릴리스 버전은 한 곳(`ConvertTo-NaruMsiVersion`)에서 MSI 버전으로 바뀝니다.

| 릴리스 | MSI ProductVersion |
| --- | --- |
| `MAJOR.MINOR.PATCH-alpha.N` | `MAJOR.MINOR.(PATCH×1000 + 100 + N)` |
| `MAJOR.MINOR.PATCH-beta.N` | `MAJOR.MINOR.(PATCH×1000 + 400 + N)` |
| `MAJOR.MINOR.PATCH-rc.N` | `MAJOR.MINOR.(PATCH×1000 + 700 + N)` |
| `MAJOR.MINOR.PATCH` | `MAJOR.MINOR.(PATCH×1000 + 999)` |

예: `0.8.0-beta.4` → `0.8.404`, `0.8.0` → `0.8.999`. 범위는 MAJOR·MINOR 255, PATCH 64, N 298까지입니다. 따라서 같은 기준 버전의 베타 → 정식, 낮은 버전 → 높은 버전, 같은 버전의 재빌드는 메이저 업그레이드로 처리하고, 더 새 버전이 설치되어 있으면 낮은 버전 설치를 거부합니다. 베타 빌드의 제품 이름에는 ` Beta`가 붙습니다. 구성 요소 GUID는 상대 경로에서 계산한 이름 기반 GUID라 빌드 간에 바뀌지 않습니다.

## 시험

```powershell
.\scripts\windows-installer\Test-NaruInstaller.ps1
```

작업 트리의 `.tools\temp` 아래(한글·공백이 든 경로)에 작은 가짜 번들 두 개로 베타·정식 MSI를 만들어 테이블(속성, 요약 정보, 파일, 구성 요소 GUID 안정성, 바로 가기, 업그레이드, 시퀀스, 금지 테이블, 기본 앱 등록 행과 나루 소유 키 허용 목록)을 검사하고, `msiexec /a` 관리 추출로 같은 임시 폴더에 풀어 원본과 바이트 단위로 비교합니다. 이어서 설치 없이 Windows Installer 세션을 열어 비용 계산만 수행해 설치 위치·시작 메뉴·프로필 인수·`naru-open.exe` 열기 명령과 실행 조건을 확인합니다. 실제 설치·제거·등록과 번들 실행 파일 실행은 하지 않습니다. 통과하면 임시 폴더를 지웁니다.

```powershell
.\scripts\windows-installer\Test-NaruInstallerUpgrade.ps1
```

실제 Windows Installer로 가짜 베타 설치, 정식 업그레이드, 복구, 제거를 차례로 실행합니다. 테스트 전용 GUID와 HKCU 하위 키를 쓰고 설치 위치와 바로 가기를 `.tools\temp` 아래로 지정합니다. 공통 파일의 내용 교체, 폐기한 파일과 폴더 제거, 사용자가 만든 테스트 프로필의 보존, 누락된 파일·바로 가기·설치 경로 값의 복구를 검사합니다. 실패해도 남은 테스트 제품을 제거하며, 로그는 임시 폴더에 남깁니다. Windows Installer를 사용하는 다른 설치나 추출과 순차로 실행합니다.

```powershell
.\scripts\windows-installer\Test-NaruInstallerUpgrade.ps1 -CheckRollback
```

별도 정식 시험 사본에서 실제 배포 순서의 `InstallExecute`가 새 파일을 설치한 뒤, 제품 등록과 `InstallFinalize` 전에 외부 실행 파일 없이 Type 19 오류를 발생시킵니다. 설치 로그의 작업 순서와 베타 등록, 파일 및 바로 가기의 SHA-256, 테스트 프로필, 설치 경로 값, 새 전용 파일의 제거 여부를 확인합니다. 수동으로 이전 버전을 복원한 뒤 나머지 시험이 통과해도 자동 롤백 검사가 실패하면 명령은 실패로 종료합니다. [InstallExecute](https://learn.microsoft.com/en-us/windows/win32/msi/installexecute-action), [Type 19](https://learn.microsoft.com/en-us/windows/win32/msi/custom-action-type-19)

베타 80 시점의 Windows 빌드 26300 격리 시험에서는 이전 파일과 프로필이 복원됐지만 MSI 제품 등록은 `Advertised` 상태로 남았습니다. 이 상태에서 원래 베타 MSI를 무인 모드로 다시 실행하면 `1602`로 종료됐습니다. 같은 시험에서 남은 베타 등록을 Windows Installer로 제거한 뒤 원래 베타 MSI를 실행하자 제품 등록, 파일, 바로 가기, 설치 경로 값이 복구되고 프로필은 유지됐습니다. 업그레이드 실패 후 기존 설치가 정상으로 돌아오지 않았다면 남은 등록을 `msiexec /x "<이전 MSI 경로>"`로 제거한 뒤 같은 MSI를 다시 실행합니다. `%LOCALAPPDATA%\NaruBrowser\Profile`은 그대로 둡니다. [베타 80 격리 시험 기록](../../evidence/cef-msi-upgrade-isolated-2026-11-22.json)

베타 83에서는 같은 Windows PC에서 베타 82 제작기로 만든 이전 시험판을 설치하고, 새 파일을 쓴 뒤 실패시켜 이전 제품 등록과 파일이 자동으로 복원되는지 확인했습니다. `-PreviousBuilder <이전 New-NaruInstaller.ps1 경로>`로 이전 제작기를 지정할 수 있습니다.

`-CheckRemovalFailure`는 새 버전의 설치가 확정된 직후 이전 제품만 제거를 거부하는 경우를 시험합니다. 이때 Windows는 오류 1603을 반환할 수 있습니다. 설치된 앱에 두 버전이 모두 있고 새 버전이 정상적으로 열리면, Windows의 설치된 앱에서 버전을 확인해 **이전 버전**을 제거합니다. 같은 버전 번호로 다시 만든 패키지라 화면에서 구분하기 어려우면 원래 이전 MSI 파일을 지정해 `msiexec /x "<이전 MSI 경로>"`를 실행합니다. 격리 시험에서 이전 항목을 지운 후 새 버전의 파일·바로 가기·등록과 사용자 프로필이 유지됐습니다. [베타 83 시험 기록](../../evidence/windows-installer-beta83-recovery-2026-11-22.json)
