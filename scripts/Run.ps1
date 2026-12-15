[CmdletBinding()]
param([ValidateSet('Release','Debug')][string]$Configuration = 'Release',[switch]$Detached)
$ErrorActionPreference = 'Stop'
$project = Split-Path -Parent $PSScriptRoot
. (Join-Path $PSScriptRoot 'DevelopmentProfile.ps1')
$binary = Join-Path $project "target/$($Configuration.ToLowerInvariant())/naru-browser.exe"
. (Join-Path $PSScriptRoot 'CargoPaths.ps1')
$configured = Get-NaruConfiguredCargoTarget $project
if ($configured) {
    $candidate = Join-Path $configured "$($Configuration.ToLowerInvariant())/naru-browser.exe"
    if (Test-Path -LiteralPath $candidate -PathType Leaf) { $binary = $candidate }
}
$previousTemp = $env:TEMP
$previousTmp = $env:TMP
$tempDir = Join-Path $project '.tools/temp'
$selection = Select-NaruDevelopmentProfile $project 'profile'
$profile = $selection.Profile
try {
    New-Item -ItemType Directory -Path $tempDir -Force | Out-Null
    $env:TEMP = $tempDir
    $env:TMP = $tempDir
    Write-Host "Project: $project`nExecutable: $binary`nProfile: $profile"
    if (-not (Test-Path -LiteralPath $binary -PathType Leaf)) {
        throw "WebView2 실행 파일이 없습니다: $binary. Release는 .\scripts\Build.ps1 -Mode All로 먼저 빌드하세요. Debug는 cargo build --features webview2 --target-dir `"$(Join-Path $project 'target')`" --manifest-path `"$(Join-Path $project 'Cargo.toml')`"가 필요합니다. 자동 빌드/설치하지 않습니다."
    }
    if ($Detached) {
        Start-Process -FilePath $binary -ArgumentList ('--profile "' + $profile + '"')
        return
    }
    & $binary --profile $profile
    if ($LASTEXITCODE -ne 0) { throw "나루 브라우저가 exit $LASTEXITCODE 코드로 종료되었습니다." }
} finally {
    Close-NaruDevelopmentProfileSelection $selection
    $env:TEMP = $previousTemp
    $env:TMP = $previousTmp
}
