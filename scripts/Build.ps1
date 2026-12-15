[CmdletBinding()]
param(
    [ValidateSet('All','Test','Release')][string]$Mode = 'All',
    [switch]$Offline
)
$ErrorActionPreference = 'Stop'
$project = Split-Path -Parent $PSScriptRoot
$cargo = Get-Command cargo -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $cargo) {
    $candidate = Join-Path $env:USERPROFILE '.cargo/bin/cargo.exe'
    if (Test-Path -LiteralPath $candidate) { $cargo = Get-Item -LiteralPath $candidate }
}
if (-not $cargo) { throw 'cargo.exe를 찾지 못했습니다. 먼저 .\scripts\Doctor.ps1 -WebView2로 환경을 확인하고 Rust MSVC 도구 체인과 C++/Windows SDK를 준비하세요. 자동 설치하지 않습니다.' }
$cargoExe = if ($cargo.Source) { $cargo.Source } else { $cargo.FullName }
$previousCargoHome = $env:CARGO_HOME
$previousTarget = $env:CARGO_TARGET_DIR
$previousPath = $env:PATH
$previousTemp = $env:TEMP
$previousTmp = $env:TMP
try {
    # A freshly installed Rust toolchain may not yet be in this terminal's PATH.
    $env:PATH = "$(Split-Path -Parent $cargoExe);$previousPath"
    $env:CARGO_HOME = Join-Path $project '.tools/cargo'
    . (Join-Path $PSScriptRoot 'CargoPaths.ps1')
    $configured = Get-NaruConfiguredCargoTarget $project
    $env:CARGO_TARGET_DIR = if ($configured) { $configured } else { Join-Path $project 'target' }
    $tempDir = Join-Path $project '.tools/temp'
    New-Item -ItemType Directory -Path $tempDir -Force | Out-Null
    $env:TEMP = $tempDir
    $env:TMP = $tempDir
    Write-Host "Project: $project`nCargo cache: $env:CARGO_HOME`nTarget: $env:CARGO_TARGET_DIR`nMode: $Mode"
    Write-Host '이 스크립트는 WebView2 호스트를 시험하고 빌드합니다. RUSTUP_HOME은 변경하지 않습니다.'
    if (-not $Offline) { Write-Host 'Cargo가 누락된 의존성을 다운로드할 수 있습니다. 네트워크 없이 실행하려면 -Offline을 지정하세요.' }
    $common = @('--locked', '--features', 'webview2', '--manifest-path', (Join-Path $project 'Cargo.toml'))
    if ($Offline) { $common += '--offline' }
    if ($Mode -in @('All','Test')) {
        & $cargoExe test @common
        if ($LASTEXITCODE -ne 0) { throw "cargo test 실패 (exit $LASTEXITCODE). 릴리스 빌드를 진행하지 않습니다." }
    }
    if ($Mode -in @('All','Release')) {
        & $cargoExe build --release @common
        if ($LASTEXITCODE -ne 0) { throw "cargo build --release 실패 (exit $LASTEXITCODE)." }
        Write-Host "Release executable: $(Join-Path $env:CARGO_TARGET_DIR 'release/naru-browser.exe')"
    }
} finally {
    $env:CARGO_HOME = $previousCargoHome
    $env:CARGO_TARGET_DIR = $previousTarget
    $env:PATH = $previousPath
    $env:TEMP = $previousTemp
    $env:TMP = $previousTmp
}
