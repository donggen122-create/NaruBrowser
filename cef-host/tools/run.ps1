# Starts the bundled naru-cef on an isolated profile under <worktree>\.tools\smoke
# and prints PID + DevTools port. Measurement runs only (debug bundle): the
# DevTools port needs a debug build and listens on 127.0.0.1.
param(
  [Parameter(Mandatory)][string]$ProfileName,          # folder name under .tools\smoke
  [string]$Url,
  [string]$Bundle,                                     # default: target\cef\bundle\naru-cef
  [switch]$Raw,                                        # stock Chromium behaviour (before/after evidence)
  [switch]$NoDebugPort,
  [switch]$WithTestExtension,
  [string[]]$ExtraArgs = @()
)
$ErrorActionPreference = 'Stop'
$worktree = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
if (-not $Bundle) { $Bundle = Join-Path $worktree 'target\cef\bundle\naru-cef' }
$profileDir = Join-Path $worktree ".tools\smoke\$ProfileName"
New-Item -ItemType Directory -Force -Path $profileDir | Out-Null

$arguments = @("--profile=$profileDir") + $ExtraArgs
$port = 0
if (-not $NoDebugPort) {
  $listener = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, 0)
  $listener.Start(); $port = $listener.LocalEndpoint.Port; $listener.Stop()
  $arguments += "--naru-debug-port=$port"
}
if ($Raw) { $arguments += '--naru-debug-raw-chromium' }
if ($Url) { $arguments += "--url=$Url" }
if ($WithTestExtension) {
  $arguments += "--naru-extra-extensions=$(Join-Path $worktree 'cef-host\test-extensions\tab-grouper')"
}
# No stream redirection: Start-Process would then make the browser inherit this
# script's pipes and any caller capturing the output would wait for the browser.
# The host writes its own lines to <profile>/naru-host.log instead.
$process = Start-Process -FilePath (Join-Path $Bundle 'naru-cef.exe') -ArgumentList $arguments -WorkingDirectory $Bundle -PassThru
Set-Content -LiteralPath (Join-Path $profileDir 'run.json') -Encoding utf8 -Value (@{ pid = $process.Id; port = $port } | ConvertTo-Json)
"pid=$($process.Id) port=$port profile=$profileDir"
