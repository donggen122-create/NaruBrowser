<#
.SYNOPSIS
  Measures NaruBrowser release bundle size breakdown, isolated cold-start latency,
  and working-set RAM usage without leaving stray processes or test profiles behind.
#>
param(
  [string]$BundleDir = '',
  [int]$WarmupSeconds = 4,
  [switch]$IncludeSleepBench
)
$ErrorActionPreference = 'Stop'
$worktree = Split-Path -Parent $PSScriptRoot
if (-not $BundleDir) {
  $BundleDir = Join-Path $worktree 'target\cef\bundle\naru-cef'
}
$BundleDir = (Resolve-Path -LiteralPath $BundleDir).Path
$exe = Join-Path $BundleDir 'naru-cef.exe'
if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) {
  throw "naru-cef.exe not found in bundle: $exe"
}

function Get-DirSizeBytes([string]$dirPath) {
  if (-not (Test-Path -LiteralPath $dirPath)) { return [int64]0 }
  $sum = (Get-ChildItem -LiteralPath $dirPath -Recurse -File | Measure-Object -Property Length -Sum).Sum
  if ($null -eq $sum) { return [int64]0 }
  return [int64]$sum
}

$totalBytes = Get-DirSizeBytes $BundleDir
$localesDir = Join-Path $BundleDir 'locales'
$localeFiles = @(Get-ChildItem -LiteralPath $localesDir -File -ErrorAction SilentlyContinue)
$localesBytes = Get-DirSizeBytes $localesDir
$libcefPath = Join-Path $BundleDir 'libcef.dll'
$naruCefDllPath = Join-Path $BundleDir 'naru-cef.dll'
$libcefBytes = if (Test-Path -LiteralPath $libcefPath) { [int64](Get-Item -LiteralPath $libcefPath).Length } else { [int64]0 }
$naruDllBytes = if (Test-Path -LiteralPath $naruCefDllPath) { [int64](Get-Item -LiteralPath $naruCefDllPath).Length } else { [int64]0 }
$pdbFiles = @(Get-ChildItem -LiteralPath $BundleDir -Filter '*.pdb' -File -ErrorAction SilentlyContinue)
$pdbBytes = [int64](($pdbFiles | Measure-Object -Property Length -Sum).Sum)
if ($null -eq $pdbBytes) { $pdbBytes = [int64]0 }

$localTmp = if ($env:LOCALAPPDATA) { Join-Path $env:LOCALAPPDATA 'Temp' } else { [IO.Path]::GetTempPath() }
$tempProfile = Join-Path $localTmp ("naru-bench-" + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force -Path $tempProfile | Out-Null

function Get-DescendantIds([int]$RootPid, $AllProcs) {
  $ids = [Collections.Generic.HashSet[int]]::new()
  [void]$ids.Add($RootPid)
  $added = $true
  while ($added) {
    $added = $false
    foreach ($p in $AllProcs) {
      if ($ids.Contains([int]$p.ParentProcessId) -and $ids.Add([int]$p.ProcessId)) {
        $added = $true
      }
    }
  }
  return ,$ids
}

$coldStartMs = 0
$totalWorkingSetMb = 0.0
$processCount = 0
$strayCount = 0
$proc = $null
$trackedPids = [Collections.Generic.HashSet[int]]::new()
try {
  $sw = [Diagnostics.Stopwatch]::StartNew()
  $proc = Start-Process -FilePath $exe -ArgumentList @("--profile=$tempProfile", '--url=about:blank') -PassThru -WindowStyle Hidden
  [void]$trackedPids.Add([int]$proc.Id)
  $ready = $false
  $deadline = $sw.ElapsedMilliseconds + 10000
  while ($sw.ElapsedMilliseconds -lt $deadline) {
    Start-Sleep -Milliseconds 120
    $children = @(Get-CimInstance Win32_Process -Filter "ParentProcessId = $($proc.Id)" -ErrorAction SilentlyContinue)
    $mainAlive = Get-Process -Id $proc.Id -ErrorAction SilentlyContinue
    if ($mainAlive -and $children.Count -ge 1) {
      $ready = $true
      break
    }
    if (-not $mainAlive) { break }
  }
  $coldStartMs = [int][Math]::Round($sw.Elapsed.TotalMilliseconds)
  if (-not $ready) {
    throw "Naru benchmark startup failed before spawning child processes (elapsed=${coldStartMs}ms)"
  }
  $remainingWaitMs = [Math]::Max(500, ($WarmupSeconds * 1000) - $coldStartMs)
  Start-Sleep -Milliseconds $remainingWaitMs

  $escapedProf = [regex]::Escape($tempProfile)
  $allProcs = @(Get-CimInstance Win32_Process -ErrorAction SilentlyContinue)
  $treeIds = Get-DescendantIds ([int]$proc.Id) $allProcs
  foreach ($id in $treeIds) { [void]$trackedPids.Add($id) }
  $naruProcs = @($allProcs | Where-Object {
    $treeIds.Contains([int]$_.ProcessId) -or
    ($_.CommandLine -and $_.CommandLine -match $escapedProf)
  })
  foreach ($p in $naruProcs) { [void]$trackedPids.Add([int]$p.ProcessId) }
  $processCount = $naruProcs.Count
  $wsBytes = [int64]0
  foreach ($p in $naruProcs) {
    $gp = Get-Process -Id $p.ProcessId -ErrorAction SilentlyContinue
    if ($gp) { $wsBytes += $gp.WorkingSet64 }
  }
  $totalWorkingSetMb = [Math]::Round($wsBytes / 1MB, 2)

  # Terminate strictly this benchmark's process tree (descendants first, then root)
  foreach ($p in ($naruProcs | Where-Object { [int]$_.ProcessId -ne [int]$proc.Id })) {
    Stop-Process -Id $p.ProcessId -Force -ErrorAction SilentlyContinue
  }
  Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue
  Start-Sleep -Milliseconds 900

  $postProcs = @(Get-CimInstance Win32_Process -ErrorAction SilentlyContinue)
  $strays = @($postProcs | Where-Object {
    $trackedPids.Contains([int]$_.ProcessId) -or
    ($_.CommandLine -and $_.CommandLine -match $escapedProf)
  })
  $strayCount = $strays.Count
  foreach ($s in $strays) { Stop-Process -Id $s.ProcessId -Force -ErrorAction SilentlyContinue }
} finally {
  foreach ($pidItem in $trackedPids) {
    Stop-Process -Id $pidItem -Force -ErrorAction SilentlyContinue
  }
  if (Test-Path -LiteralPath $tempProfile) {
    Remove-Item -LiteralPath $tempProfile -Recurse -Force -ErrorAction SilentlyContinue
  }
}

$summary = [ordered]@{
  bundle_dir = $BundleDir
  bundle_total_mb = [Math]::Round($totalBytes / 1MB, 2)
  locales_count = $localeFiles.Count
  locales_mb = [Math]::Round($localesBytes / 1MB, 2)
  libcef_mb = [Math]::Round($libcefBytes / 1MB, 2)
  naru_cef_dll_mb = [Math]::Round($naruDllBytes / 1MB, 2)
  pdb_count = $pdbFiles.Count
  pdb_mb = [Math]::Round($pdbBytes / 1MB, 2)
  cold_start_ms = $coldStartMs
  warmup_processes = $processCount
  working_set_total_mb = $totalWorkingSetMb
  stray_process_count = $strayCount
}

if ($IncludeSleepBench) {
  if ($strayCount -ne 0) {
    throw "STRAY_PROCESS_COUNT=$strayCount (expected 0 before sleep benchmark)"
  }
  $nodeCmd = Get-Command node -ErrorAction SilentlyContinue
  if (-not $nodeCmd) {
    throw 'node executable is required when -IncludeSleepBench is specified'
  }
  $sleepBenchScript = Join-Path $worktree 'scripts\bench-memory-sleep.cjs'
  if (-not (Test-Path -LiteralPath $sleepBenchScript -PathType Leaf)) {
    throw "Sleep regression script not found: $sleepBenchScript"
  }
  $sleepRaw = (& node $sleepBenchScript --naru-only "--bundle=$BundleDir" | Out-String).Trim()
  $sleepExit = $LASTEXITCODE
  if ($sleepExit -ne 0) {
    throw "bench-memory-sleep.cjs failed (exit=$sleepExit): $sleepRaw"
  }
  $sleepJson = $sleepRaw | ConvertFrom-Json
  if ([int]$sleepJson.strayCount -ne 0) {
    throw "SLEEP_BENCH_STRAY_COUNT=$($sleepJson.strayCount) (expected 0)"
  }
  if ($sleepJson.passed -ne $true) {
    throw "bench-memory-sleep.cjs did not pass regression thresholds"
  }
  $summary['sleep_regression'] = $sleepJson
}

$summary | ConvertTo-Json -Depth 6
if ($strayCount -ne 0) {
  throw "STRAY_PROCESS_COUNT=$strayCount (expected 0)"
}
