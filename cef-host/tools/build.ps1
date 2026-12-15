# Offline build of the naru-cef host DLL (naru_cef.dll) and of the helper
# programs (naru-browser-mcp.exe, naru-pdf-text.exe, naru-open.exe and naru-cli.exe: bins of
# the root crate, built without the WebView2 host) with the project-local
# toolchain paths.
# Final artifacts: the configured Cargo target or <worktree>\target\cef\<profile>.
# Intermediates go to a short path because cl.exe cannot open
# libcef_dll_wrapper object files past MAX_PATH when the build directory sits
# under the long worktree path.
# The exe of the product is CEF's bootstrap.exe; bundle.ps1 puts both together.
param([switch]$Release, [switch]$Check)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'paths.ps1')
$worktree = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$tools = Get-NaruCefToolsDir $worktree
$env:CARGO_HOME = Join-Path $tools 'cargo'
$env:CEF_PATH = Join-Path $tools 'cef'
. (Join-Path $worktree 'scripts/CargoPaths.ps1')
$configuredTarget = Get-NaruConfiguredCargoTarget $worktree
if ($configuredTarget) {
  $env:CARGO_TARGET_DIR = $configuredTarget
  if (!$env:CARGO_BUILD_BUILD_DIR) { $env:CARGO_BUILD_BUILD_DIR = $configuredTarget }
} else {
  $env:CARGO_TARGET_DIR = "$worktree\target\cef"
  $env:CARGO_BUILD_BUILD_DIR = "$tools\smoke\cef-poc-build"
}
# The CMake crate launches CMake from the Cargo intermediate directory. 3.31.6
# can crash there on Windows paths with non-ASCII characters. 4.5.1 handles those paths.
if (!$env:CMAKE) {
  $modern = Join-Path $tools 'cmake-4.5.1-windows-x86_64/bin/cmake.exe'
  $installed = Get-Command cmake.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
  $legacy = Join-Path $tools 'cmake-3.31.6-windows-x86_64/bin/cmake.exe'
  if (Test-Path -LiteralPath $modern -PathType Leaf) {
    $env:CMAKE = $modern
  } elseif ($installed) {
    $env:CMAKE = $installed.Source
  } elseif ($env:CARGO_BUILD_BUILD_DIR -cnotmatch '[^\x00-\x7f]' -and (Test-Path -LiteralPath $legacy -PathType Leaf)) {
    $env:CMAKE = $legacy
  } else {
    throw 'Install CMake 4.5.1 with https://cmake.org/download/ or set CMAKE to a compatible cmake.exe.'
  }
}
$env:PATH = "$tools\ninja;$env:CEF_PATH;$env:PATH"
$env:TEMP = "$worktree\.tools\temp"; $env:TMP = $env:TEMP
New-Item -ItemType Directory -Force -Path $env:TEMP | Out-Null
$cargoAction = if ($Check) { 'check' } else { 'build' }
$cargoArgs = @($cargoAction, '--offline', '--locked', '--lib', '--manifest-path', "$worktree\cef-host\Cargo.toml")
if ($Release) { $cargoArgs += '--release' }
& cargo @cargoArgs
if ($Check -or $LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
# The helper and console programs shipped beside the browser;
# bundle.ps1 puts them there. naru-browser-mcp: the Claude provider agent
# (src/ai.rs browser_mcp_helper_path). naru-pdf-text: read_file reads a PDF in
# it, inside a job object (src/agent_rt/pdf/child.rs helper_exe). naru-open:
# the shell open command of the MSI's Default Apps registration
# (src/bin/naru-open.rs); it starts the naru-cef.exe next to it.
$helperArgs = @('build', '--offline', '--locked', '--no-default-features', '--bin', 'naru-browser-mcp', '--bin', 'naru-pdf-text', '--bin', 'naru-open', '--bin', 'naru-cli', '--manifest-path', "$worktree\Cargo.toml")
if ($Release) { $helperArgs += '--release' }
& cargo @helperArgs
exit $LASTEXITCODE
