[CmdletBinding()]
param(
    [ValidatePattern('^v[0-9]{2}$')][string]$EvidenceVersion = 'v03'
)
$ErrorActionPreference = 'Stop'
$projectRoot = Split-Path -Parent $PSScriptRoot
$exePath = Join-Path $projectRoot 'target/release/naru-browser.exe'
$profilePath = Join-Path $projectRoot 'profile'
$recordPath = Join-Path $projectRoot "evidence/release-$EvidenceVersion-live.json"
if (Get-Process -Name 'naru-browser' -ErrorAction SilentlyContinue) { throw 'Close the existing Naru app before the release check.' }
foreach ($port in @(49230,49231)) {
    if (Get-NetTCPConnection -LocalPort $port -State Listen -ErrorAction SilentlyContinue) { throw "Probe port $port is already in use." }
}
$env:NARU_TEST_CDP_PORT = '49230'
$env:TEMP = Join-Path $projectRoot '.tools/temp'
$env:TMP = $env:TEMP
$launcher = Join-Path $projectRoot 'Start-Naru.cmd'
$startedAt = [DateTime]::UtcNow
$launcherProcess = Start-Process -FilePath 'cmd.exe' -ArgumentList @('/d','/c',"`"$launcher`"") -WorkingDirectory $projectRoot -WindowStyle Hidden -PassThru
$naru = $null
$deadline = [DateTime]::UtcNow.AddSeconds(20)
while ([DateTime]::UtcNow -lt $deadline) {
    $naru = Get-Process -Name 'naru-browser' -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $exePath -and $_.StartTime.ToUniversalTime() -ge $startedAt.AddSeconds(-1) }
    if ($naru -and $naru.MainWindowHandle -ne 0) { break }
    Start-Sleep -Milliseconds 100
}
if (@($naru).Count -ne 1 -or $naru.MainWindowHandle -eq 0) { throw 'One owned release window was not observed.' }
$record = [ordered]@{
    startedAt=$startedAt.ToString('o'); launcher=$launcher; pid=$naru.Id; executable=$exePath;
    profile=$profilePath; hwnd=$naru.MainWindowHandle.ToString(); sha256=(Get-FileHash -LiteralPath $exePath -Algorithm SHA256).Hash;
    bytes=(Get-Item -LiteralPath $exePath).Length; probePorts=@(49230,49231); windowObserved=$true;
    httpsVerified=$false; accountRestoreVerified=$false
}
$record | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $recordPath -Encoding utf8
$record | ConvertTo-Json -Depth 6
$naru.WaitForExit()
Write-Output "Owned release process exited: $($naru.ExitCode)"
