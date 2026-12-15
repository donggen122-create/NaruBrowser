[CmdletBinding()]
param([switch]$AsJson, [switch]$WebView2)
$ErrorActionPreference = 'Stop'
$project = Split-Path -Parent $PSScriptRoot
$checks = @()
$rustcPath = ''
function Add-Check($Name, $Found, $Detail, $Required = $true) {
    $script:checks += [pscustomobject]@{ Name=$Name; Found=[bool]$Found; Required=$Required; Detail=[string]$Detail }
}
foreach ($name in @('cargo','rustc','rustup')) {
    $command = Get-Command $name -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    $candidate = Join-Path $env:USERPROFILE ".cargo/bin/$name.exe"
    $path = if ($command) { $command.Source } elseif (Test-Path -LiteralPath $candidate) { $candidate } else { '' }
    # A proxy executable alone does not prove that its toolchain is installed.
    $version = ''
    $usable = $false
    if ($path) {
        $previousAutoInstall = $env:RUSTUP_AUTO_INSTALL
        try {
            $env:RUSTUP_AUTO_INSTALL = '0'
            $versionOutput = @(& $path --version 2>&1)
            $usable = $LASTEXITCODE -eq 0
            $version = ($versionOutput | Select-Object -First 1).ToString()
        } catch { $version = $_.Exception.Message } finally { $env:RUSTUP_AUTO_INSTALL = $previousAutoInstall }
    }
    Add-Check $name $usable $(if ($path) { "$path; $version" } else { 'PATH 및 기본 ~/.cargo/bin에서 찾지 못함' }) ($name -ne 'rustup')
    if ($name -eq 'rustc' -and $usable) { $rustcPath = $path }
}
$msvcHost = $false
$hostDetail = '사용 가능한 rustc가 없어 호스트를 확인하지 못함'
if ($rustcPath) {
    $previousAutoInstall = $env:RUSTUP_AUTO_INSTALL
    try {
        $env:RUSTUP_AUTO_INSTALL = '0'
        $verbose = @(& $rustcPath --version --verbose 2>&1)
        $hostLine = $verbose | Where-Object { $_ -match '^host: ' } | Select-Object -First 1
        $msvcHost = $LASTEXITCODE -eq 0 -and $hostLine -eq 'host: x86_64-pc-windows-msvc'
        $hostDetail = if ($hostLine) { [string]$hostLine } else { $verbose -join '; ' }
    } catch { $hostDetail = $_.Exception.Message } finally { $env:RUSTUP_AUTO_INSTALL = $previousAutoInstall }
}
Add-Check 'Rust x64 MSVC host' $msvcHost $hostDetail
$vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio/Installer/vswhere.exe'
$msvc = @()
if (Test-Path -LiteralPath $vswhere) {
    $msvc = @(& $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath)
}
$compilers = @($msvc | ForEach-Object {
    Get-ChildItem -Path (Join-Path $_ 'VC/Tools/MSVC/*/bin/Hostx64/x64/cl.exe') -File -ErrorAction SilentlyContinue |
        Where-Object { Test-Path -LiteralPath (Join-Path $_.DirectoryName 'link.exe') } |
        ForEach-Object { $_.FullName }
})
Add-Check 'MSVC C++ x64 tools and linker' ($compilers.Count -gt 0) $(if ($compilers.Count) { $compilers -join '; ' } else { 'vswhere C++ 구성 요소 및 cl.exe/link.exe를 찾지 못함' })
$sdkRoots = @(
    (Join-Path ${env:ProgramFiles(x86)} 'Windows Kits/10'),
    (Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows Kits\Installed Roots' -ErrorAction SilentlyContinue).KitsRoot10
) | Where-Object { $_ } | Select-Object -Unique
$sdks = @($sdkRoots | ForEach-Object {
    $sdkRoot = $_
    Get-ChildItem -LiteralPath (Join-Path $sdkRoot 'Include') -Directory -ErrorAction SilentlyContinue | Where-Object {
        (Test-Path -LiteralPath (Join-Path $_.FullName 'um/Windows.h')) -and
        (Test-Path -LiteralPath (Join-Path $_.FullName 'ucrt/stdio.h')) -and
        (Test-Path -LiteralPath (Join-Path $sdkRoot "Lib/$($_.Name)/um/x64/kernel32.lib")) -and
        (Test-Path -LiteralPath (Join-Path $sdkRoot "Lib/$($_.Name)/ucrt/x64/ucrt.lib"))
    } | ForEach-Object { $_.FullName }
})
Add-Check 'Windows SDK + UCRT headers/libs (x64)' ($sdks.Count -gt 0) $(if ($sdks.Count) { $sdks -join '; ' } else { 'Windows.h/stdio.h 및 x64 kernel32.lib/ucrt.lib 조합을 찾지 못함' })
$runtime = @()
$client = '{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}'
foreach ($key in @("HKLM:\SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\$client", "HKLM:\SOFTWARE\Microsoft\EdgeUpdate\Clients\$client", "HKCU:\Software\Microsoft\EdgeUpdate\Clients\$client")) {
    $version = (Get-ItemProperty -LiteralPath $key -ErrorAction SilentlyContinue).pv
    if ($version -and $version -ne '0.0.0.0') { $runtime += "$version ($key)" }
}
Add-Check 'WebView2 Runtime' ($runtime.Count -gt 0) $(if ($runtime.Count) { $runtime -join '; ' } else { 'EdgeUpdate 등록 정보에서 찾지 못함; 사용자 지정 설치는 별도 확인 필요' }) ([bool]$WebView2)
$node = Get-Command node -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
Add-Check 'Node.js (static preview/UI tests)' ([bool]$node) $(if ($node) { $node.Source } else { '선택 항목: node를 찾지 못함' }) $false
$result = [pscustomobject]@{
    Project=$project; Profile=(Join-Path $project 'profile'); CargoHome=(Join-Path $project '.tools/cargo'); Target=(Join-Path $project 'target')
    Checks=$checks; Ready=(@($checks | Where-Object { $_.Required -and -not $_.Found }).Count -eq 0)
    Note='읽기 전용 환경 조사입니다. 컴파일·설치·다운로드·프로필 변경을 수행하지 않습니다. Ready는 실제 빌드 성공을 보장하지 않습니다.'
}
if ($AsJson) { $result | ConvertTo-Json -Depth 5 } else {
    Write-Output "Project: $($result.Project)`nProfile: $($result.Profile)`nCargo cache: $($result.CargoHome)`nTarget: $($result.Target)"
    $checks | Format-Table Name,Found,Required,Detail -Wrap
    Write-Output $result.Note
    Write-Output "빌드/실행 필수 항목 확인: $($result.Ready)"
}
if (-not $result.Ready) { exit 1 }
