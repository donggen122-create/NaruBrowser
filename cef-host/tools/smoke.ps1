# Read-only smoke check of a bundle: starts it on an isolated profile under
# <worktree>\.tools\smoke, reads the window through the accessibility tree
# (agent-desktop snapshot; no input, the window is not brought to the front),
# closes it and checks the clean shutdown line.
#
#   cef-host\tools\smoke.ps1 [-Bundle <dir>] [-Url chrome://newtab/]
#
# ASCII only: Windows PowerShell 5.1 reads a BOM-less script as ANSI.
param(
  [string]$Bundle,
  [string]$Url = 'chrome://newtab/',
  # The page must be a document of the built-in extension (Naru's new tab).
  [string]$ExpectDocument = 'chrome-extension://gpeoaafiehpfjmacmkloaghjnndnfjok/',
  [int]$WaitSeconds = 8
)
$ErrorActionPreference = 'Stop'
$worktree = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
if (-not $Bundle) { $Bundle = Join-Path $worktree 'target\cef\bundle\naru-cef' }
$profileDir = Join-Path $worktree (".tools\smoke\smoke-" + [Guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Force -Path $profileDir | Out-Null
$env:AGENT_DESKTOP_HOME = Join-Path $env:USERPROFILE '.codex\naru-desktop-state'

$process = Start-Process -FilePath (Join-Path $Bundle 'naru-cef.exe') -ArgumentList @("--profile=$profileDir", "--url=$Url") -WorkingDirectory $Bundle -PassThru
$result = [ordered]@{ bundle = $Bundle; pid = $process.Id; window = $false; document = $false; controls = 0; focused = $null; clean = $false; exit = $null }
try {
  Start-Sleep -Seconds $WaitSeconds
  $script:documents = New-Object System.Collections.Generic.List[string]
  $script:controls = 0
  function Walk($node, [bool]$inside) {
    $here = $inside
    if ($node.role -eq 'document' -and $node.value) { $script:documents.Add([string]$node.value); $here = $true }
    elseif ($inside -and $node.role -in 'textfield', 'button', 'link') { $script:controls++ }
    foreach ($child in @($node.children)) { if ($child) { Walk $child $here } }
  }
  for ($try = 0; $try -lt 3 -and -not $result.document; $try++) {
    $snapshot = agent-desktop snapshot --app naru-cef.exe --compact --timeout-ms 20000 | ConvertFrom-Json
    if ($snapshot.ok) {
      $result.window = $true
      $script:documents.Clear(); $script:controls = 0
      Walk $snapshot.data.tree $false
      $result.document = [bool]($script:documents | Where-Object { $_.StartsWith($ExpectDocument) })
      $result.controls = $script:controls
    } else {
      $result.error = if ($snapshot) { "$($snapshot.error.code): $($snapshot.error.message)" } else { 'no snapshot output' }
    }
    if (-not $result.document) { Start-Sleep -Seconds 3 }
  }
  $windows = (agent-desktop list-windows --app naru-cef.exe | ConvertFrom-Json).data
  $own = @($windows | Where-Object { $_.pid -eq $process.Id })
  if ($own.Count) { $result.focused = [bool]$own[0].is_focused }
} finally {
  if (-not $process.HasExited) { $null = $process.CloseMainWindow(); $null = $process.WaitForExit(20000) }
  if (-not $process.HasExited) { Stop-Process -Id $process.Id -Force }
  $result.exit = $process.ExitCode
  $log = Join-Path $profileDir 'naru-host.log'
  if (Test-Path $log) { $result.clean = [bool](Select-String -Path $log -Pattern 'clean shutdown' -Encoding UTF8) }
  $real = (Resolve-Path $profileDir).Path
  if ($real.StartsWith((Join-Path $worktree '.tools\smoke\smoke-'))) { Remove-Item $real -Recurse -Force }
}
$result | ConvertTo-Json -Compress
if (-not ($result.window -and $result.document -and $result.controls -gt 0 -and $result.clean)) { exit 1 }
