# Lays out a runnable naru-cef folder: CEF runtime files next to the exe, like
# cef-rs `bundle-cef-app` does on Windows (top-level non-exe files + locales\),
# the sandbox bootstrap as naru-cef.exe, the host as naru-cef.dll and the
# built-in extension and the helper programs (browser MCP, PDF text, shell
# open handoff).
#   bundle.ps1 [-Profile debug|release] [-CefPath <sdk directory>] [-Output <dir>]
#              [-ProductVersion <release name>] [-TargetDir <cargo target>] [-PreserveBootstrap]
param(
  [string]$Profile = 'debug',
  [string]$CefPath,
  [string]$Output,
  [ValidatePattern('^[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z]+(?:[.-][0-9A-Za-z]+)*)?$')]
  [string]$ProductVersion,
  [string]$TargetDir,
  [switch]$PreserveBootstrap,
  [switch]$AllLocales,
  [switch]$IncludePdb
)
$ErrorActionPreference = 'Stop'
$worktree = Split-Path -Parent $PSScriptRoot
. (Join-Path $worktree 'scripts/CargoPaths.ps1')
if ($TargetDir) { $targetDir = (Resolve-Path -LiteralPath $TargetDir).Path }
else {
  $targetDir = Get-NaruConfiguredCargoTarget $worktree
  if (!$targetDir) { $targetDir = Join-Path $worktree 'target\cef' }
}
if (-not $Output) {
  if ($PSBoundParameters.ContainsKey('TargetDir')) { $Output = Join-Path $targetDir 'bundle\naru-cef' }
  else { $Output = Join-Path $worktree 'target\cef\bundle\naru-cef' }
}
$dll = Join-Path $targetDir "$Profile\naru_cef.dll"
if (-not (Test-Path -LiteralPath $dll)) { throw "naru_cef.dll not built (run tools\build.ps1): $dll" }
$helper = Join-Path $targetDir "$Profile\naru-browser-mcp.exe"
if (-not (Test-Path -LiteralPath $helper)) { throw "naru-browser-mcp.exe not built (run tools\build.ps1): $helper" }
$pdfHelper = Join-Path $targetDir "$Profile\naru-pdf-text.exe"
if (-not (Test-Path -LiteralPath $pdfHelper)) { throw "naru-pdf-text.exe not built (run tools\build.ps1): $pdfHelper" }
$openHelper = Join-Path $targetDir "$Profile\naru-open.exe"
if (-not (Test-Path -LiteralPath $openHelper)) { throw "naru-open.exe not built (run tools\build.ps1): $openHelper" }
$cli = Join-Path $targetDir "$Profile\naru-cli.exe"
if (!(Test-Path -LiteralPath $cli -PathType Leaf)) { throw "naru-cli.exe not built (run tools\build.ps1): $cli" }
if (-not $CefPath) {
  . (Join-Path $PSScriptRoot 'tools\paths.ps1')
  $CefPath = Join-Path (Get-NaruCefToolsDir $worktree) 'cef'
}
$bootstrap = Join-Path $CefPath 'bootstrap.exe'
if (-not (Test-Path -LiteralPath $bootstrap)) { throw "CEF bootstrap.exe missing: $bootstrap" }

New-Item -ItemType Directory -Force -Path $Output | Out-Null

# Runtime files only: no import libraries, debug symbols, or build files; exe files are handled below.
$skipNames = @('libcef.lib', 'cef_sandbox.lib', 'CMakeLists.txt', 'archive.json')
Get-ChildItem -LiteralPath $CefPath -File |
  Where-Object { $_.Extension -ne '.exe' -and $_.Extension -ne '.pdb' -and $skipNames -notcontains $_.Name } |
  ForEach-Object {
    $dest = Join-Path $Output $_.Name
    $source = $_
    $existing = Get-Item -LiteralPath $dest -ErrorAction SilentlyContinue
    if ($existing -and $existing.Length -eq $source.Length -and
        (Get-FileHash -LiteralPath $source.FullName).Hash -eq (Get-FileHash -LiteralPath $dest).Hash) {
      return
    }
    Copy-Item -LiteralPath $source.FullName -Destination $dest -Force
  }

$locales = Join-Path $Output 'locales'
if (Test-Path -LiteralPath $locales) { Remove-Item -LiteralPath $locales -Recurse -Force }
New-Item -ItemType Directory -Force -Path $locales | Out-Null
$srcLocales = Join-Path $CefPath 'locales'
if ($AllLocales) {
  Copy-Item -Path (Join-Path $srcLocales '*') -Destination $locales -Force
} else {
  foreach ($locPak in @('ko.pak', 'en-US.pak')) {
    $srcPak = Join-Path $srcLocales $locPak
    if (-not (Test-Path -LiteralPath $srcPak -PathType Leaf)) {
      throw "Required CEF locale pak missing: $srcPak"
    }
    Copy-Item -LiteralPath $srcPak -Destination (Join-Path $locales $locPak) -Force
  }
}

# Sandbox layout (same as cef-rs bundle-cef-app with the `sandbox` feature):
# CEF's bootstrap.exe under the product name + the host DLL with the same base
# name. bootstrap.exe loads "<its own name>.dll" and calls RunWinMain.
$productIcon = Join-Path $PSScriptRoot 'naru.ico'
if (!('NaruBootstrapResources' -as [type])) {
  Add-Type -Path (Join-Path $PSScriptRoot 'tools\BootstrapResources.cs')
}
$outputPath = (Get-Item -LiteralPath $Output).FullName
$launcher = Join-Path $outputPath 'naru-cef.exe'
$stagedLauncher = Join-Path $outputPath ".naru-cef-$([guid]::NewGuid().ToString('N')).exe"
try {
  Copy-Item -LiteralPath $bootstrap -Destination $stagedLauncher
  if ($PreserveBootstrap -or [NaruBootstrapResources]::HasEmbeddedSignature($stagedLauncher)) {
    Write-Warning 'Using the CEF bootstrap byte-for-byte. Its original executable resources are retained.'
  } else {
    $exeVersion = $ProductVersion
    if (!$exeVersion) {
      $cargoManifest = Get-Content -LiteralPath (Join-Path $worktree 'Cargo.toml') -Raw
      $baseVersion = [regex]::Match($cargoManifest, '(?m)^version\s*=\s*"([0-9]+\.[0-9]+\.[0-9]+)"\s*$')
      if (!$baseVersion.Success) { throw 'Could not read the Naru package version from Cargo.toml.' }
      $exeVersion = $baseVersion.Groups[1].Value + '-dev'
    }
    [NaruBootstrapResources]::Brand($stagedLauncher, $productIcon, $exeVersion)
  }
  [NaruBootstrapResources]::Publish($stagedLauncher, $launcher)
} finally {
  if ([IO.File]::Exists($stagedLauncher)) { [IO.File]::Delete($stagedLauncher) }
}
Copy-Item -LiteralPath $dll -Destination (Join-Path $Output 'naru-cef.dll') -Force
# Browser MCP helper of the Claude provider agent: looked up next to the
# running exe (src/ai.rs browser_mcp_helper_path), i.e. next to naru-cef.exe.
Copy-Item -LiteralPath $helper -Destination (Join-Path $Output 'naru-browser-mcp.exe') -Force
# PDF text helper of read_file: looked up next to the running exe
# (src/agent_rt/pdf/child.rs helper_exe), i.e. next to naru-cef.exe. Without
# it read_file answers every PDF with an error.
Copy-Item -LiteralPath $pdfHelper -Destination (Join-Path $Output 'naru-pdf-text.exe') -Force
# Shell handoff of the MSI's Default Apps registration (src/bin/naru-open.rs):
# starts the naru-cef.exe in its own folder, so it must sit next to it.
Copy-Item -LiteralPath $openHelper -Destination (Join-Path $Output 'naru-open.exe') -Force
Copy-Item -LiteralPath $cli -Destination (Join-Path $Output 'naru-cli.exe') -Force
# Windows product icon: an ICO containing the same PNG as extension\notification-icon.png.
Copy-Item -LiteralPath $productIcon -Destination $Output -Force
# The Windows host statically links the WebView2 SDK loader. The runtime stays on the PC.
Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'notices\WebView2.txt') -Destination (Join-Path $Output 'WebView2-NOTICES.txt') -Force
$pdb = Join-Path $targetDir "$Profile\naru_cef.pdb"
$destPdb = Join-Path $Output 'naru_cef.pdb'
if (($Profile -ne 'release' -or $IncludePdb) -and (Test-Path -LiteralPath $pdb)) {
  Copy-Item -LiteralPath $pdb -Destination $destPdb -Force
} else {
  Get-ChildItem -LiteralPath $Output -Filter '*.pdb' -File -ErrorAction SilentlyContinue | Remove-Item -Force -ErrorAction SilentlyContinue
}

$extension = Join-Path $Output 'extension'
if (Test-Path -LiteralPath $extension) { Remove-Item -LiteralPath $extension -Recurse -Force }
Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'extension') -Destination $extension -Recurse
if ($ProductVersion) {
  # version_name is Chromium's display version. Keep the extension's numeric version and ID.
  $manifestFile = Join-Path $extension 'manifest.json'
  $manifest = Get-Content -LiteralPath $manifestFile -Raw -Encoding utf8 | ConvertFrom-Json
  $manifest | Add-Member -NotePropertyName version_name -NotePropertyValue $ProductVersion -Force
  [IO.File]::WriteAllText($manifestFile, (($manifest | ConvertTo-Json -Depth 20) + [Environment]::NewLine), [Text.UTF8Encoding]::new($false))
}

# The offline embedding weights and upstream license ship together beside the host.
$modelDir = Join-Path $Output 'memory-model'
[void][IO.Directory]::CreateDirectory($modelDir)
foreach ($name in @('naru-static-multilingual.nrm', 'LICENSE', 'NOTICE')) {
  Copy-Item -LiteralPath (Join-Path $PSScriptRoot "memory-model/$name") -Destination (Join-Path $modelDir $name) -Force
}

# Built-in skills: looked up next to the running exe (skills\builtin) and
# copied into the account's skill folder at start (skill_store::sync_builtin).
# Only this folder of the bundle is replaced; the user's skills live in the
# profile, never here.
$skillsSource = Join-Path $PSScriptRoot 'skills'
$skills = Join-Path $Output 'skills'
if (Test-Path -LiteralPath $skills) { Remove-Item -LiteralPath $skills -Recurse -Force }
if (Test-Path -LiteralPath $skillsSource) { Copy-Item -LiteralPath $skillsSource -Destination $skills -Recurse }

# Same compatibility/common-controls manifest CEF sample apps ship with.
$manifestSource = Join-Path $PSScriptRoot 'naru-cef.exe.manifest'
if (-not (Test-Path -LiteralPath $manifestSource)) {
  throw "naru-cef.exe.manifest not found: $manifestSource"
}
Copy-Item -LiteralPath $manifestSource -Destination (Join-Path $Output 'naru-cef.exe.manifest') -Force

$files = Get-ChildItem -LiteralPath $Output -Recurse -File
$size = ($files | Measure-Object Length -Sum).Sum
"bundle: $Output"
"files: $($files.Count), size: {0:N1} MB" -f ($size / 1MB)
