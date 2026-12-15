<#
.SYNOPSIS
    Account-free live E2E verification against a built release CEF bundle (naru-cef.exe + naru-cli.exe).
.DESCRIPTION
    Launches naru-cef.exe in a disposable isolated NTFS profile with hostile CLI switches
    (--remote-debugging-port, --naru-debug-port, --no-sandbox), verifies D-2 switch stripping
    and closed debug ports, exercises the DACL-protected profile pipe (serve_with_dev) through
    naru-cli.exe (stateful isolated REPL, top-level await, context reset, D-3 static & runtime
    network blocking, profiles/sessions queries), shuts down cleanly via WM_CLOSE, and writes
    a structured JSON evidence report.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$BundleDir,
    [string]$EvidencePath = 'evidence/v0.12.0-release-bundle-smoke.json',
    [string]$TempRoot
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$bundle = (Resolve-Path -LiteralPath $BundleDir).Path
$cefExe = Join-Path $bundle 'naru-cef.exe'
$cliExe = Join-Path $bundle 'naru-cli.exe'
if (-not (Test-Path -LiteralPath $cefExe -PathType Leaf)) { throw "naru-cef.exe not found in $bundle" }
if (-not (Test-Path -LiteralPath $cliExe -PathType Leaf)) { throw "naru-cli.exe not found in $bundle" }

if (-not $TempRoot) { $TempRoot = [IO.Path]::GetTempPath() }
New-Item -ItemType Directory -Force -Path $TempRoot | Out-Null
$profile = Join-Path $TempRoot ('naru-rc-smoke-' + [Guid]::NewGuid().ToString('N').Substring(0, 10))

if (-not ('NaruReleaseSmoke.Win32' -as [type])) {
    Add-Type -Namespace NaruReleaseSmoke -Name Win32 -MemberDefinition @'
public delegate bool EnumWindowsProc(IntPtr hWnd, IntPtr lParam);
[DllImport("user32.dll")] public static extern bool EnumWindows(EnumWindowsProc lpEnumFunc, IntPtr lParam);
[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint lpdwProcessId);
[DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hWnd);
[DllImport("user32.dll")] public static extern bool PostMessage(IntPtr hWnd, uint msg, IntPtr w, IntPtr l);

public static int CloseProcessWindows(uint pid) {
    int count = 0;
    EnumWindows((hwnd, _) => {
        uint wpid = 0;
        GetWindowThreadProcessId(hwnd, out wpid);
        if (wpid == pid && IsWindowVisible(hwnd)) {
            PostMessage(hwnd, 0x0010, IntPtr.Zero, IntPtr.Zero);
            count++;
        }
        return true;
    }, IntPtr.Zero);
    return count;
}
'@
}

function Test-TcpPortClosed([int]$Port) {
    $tcp = [Net.Sockets.TcpClient]::new()
    try {
        $ar = $tcp.BeginConnect('127.0.0.1', $Port, $null, $null)
        if ($ar.AsyncWaitHandle.WaitOne(350)) {
            try { $tcp.EndConnect($ar); return $false } catch { return $true }
        }
        return $true
    } finally {
        $tcp.Dispose()
    }
}

function Invoke-CliJson([string[]]$CliArgs) {
    $psi = [Diagnostics.ProcessStartInfo]::new($cliExe)
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.StandardOutputEncoding = [Text.Encoding]::UTF8
    $psi.StandardErrorEncoding = [Text.Encoding]::UTF8
    $all = @('--profile', $profile, '--json') + $CliArgs
    $quoted = $all | ForEach-Object {
        if ($_ -match '[\s"]') { '"' + ($_.Replace('"', '\"')) + '"' } else { $_ }
    }
    $psi.Arguments = $quoted -join ' '
    $p = [Diagnostics.Process]::Start($psi)
    try {
        $stdoutTask = $p.StandardOutput.ReadToEndAsync()
        $stderrTask = $p.StandardError.ReadToEndAsync()
        if (-not $p.WaitForExit(30000)) {
            $p.Kill()
            $p.WaitForExit()
            throw "naru-cli timed out for args: $($CliArgs -join ' ')"
        }
        $stdout = $stdoutTask.Result.Trim()
        $stderr = $stderrTask.Result.Trim()
        $parsed = $null
        if ($stdout) {
            try { $parsed = $stdout | ConvertFrom-Json } catch { $parsed = $null }
        }
        [pscustomobject]@{
            ExitCode = $p.ExitCode
            Stdout   = $stdout
            Stderr   = $stderr
            Json     = $parsed
        }
    } finally {
        $p.Dispose()
    }
}

$debugPort1 = 59222
$debugPort2 = 59223
$proc = $null
$checks = [ordered]@{}

try {
    $psi = [Diagnostics.ProcessStartInfo]::new($cefExe)
    $psi.WorkingDirectory = $bundle
    $psi.Arguments = "--profile=""$profile"" --remote-debugging-port=$debugPort1 --naru-debug-port=$debugPort2 --no-sandbox"
    $psi.UseShellExecute = $false
    $proc = [Diagnostics.Process]::Start($psi)

    # 1. Wait for pipe + isolated REPL readiness (stateful variable + console.log capture)
    $ready = $false
    $first = $null
    $deadline = (Get-Date).AddSeconds(35)
    while ((Get-Date) -lt $deadline) {
        if ($proc.HasExited) { throw "naru-cef.exe exited prematurely with code $($proc.ExitCode)" }
        $attempt = Invoke-CliJson @('repl', '--binding-id', 'smoke1', '--eval', "var x = 40; console.log('naru-repl-ok'); x + 2")
        if ($attempt.ExitCode -eq 0 -and $attempt.Json -and $attempt.Json.ok -eq $true) {
            $first = $attempt.Json
            $ready = $true
            break
        }
        Start-Sleep -Milliseconds 600
    }
    if (-not $ready) {
        throw "Timed out waiting for naru-cef pipe/REPL readiness"
    }
    if ($first.value -ne 42 -or $first.stdout -ne 'naru-repl-ok') {
        throw "Unexpected initial REPL output: $($first | ConvertTo-Json -Compress)"
    }
    $checks['repl_stateful_init_and_stdout'] = @{ ok = $true; value = $first.value; stdout = $first.stdout }

    # 2. Verify D-2: both hostile debug ports remain closed
    $p1Closed = Test-TcpPortClosed $debugPort1
    $p2Closed = Test-TcpPortClosed $debugPort2
    if (-not ($p1Closed -and $p2Closed)) {
        throw "D-2 violation: debug port unexpectedly open (59222Closed=$p1Closed, 59223Closed=$p2Closed)"
    }
    $checks['d2_debug_ports_closed'] = @{ ok = $true; port_59222_closed = $p1Closed; port_59223_closed = $p2Closed }

    # 3. Verify same binding preserves JS state across calls
    $stateful = Invoke-CliJson @('repl', '--binding-id', 'smoke1', '--eval', 'x + 10')
    if ($stateful.ExitCode -ne 0 -or -not $stateful.Json -or $stateful.Json.ok -ne $true -or $stateful.Json.value -ne 50) {
        throw "REPL binding did not preserve state: $($stateful.Stdout) $($stateful.Stderr)"
    }
    $checks['repl_state_persisted_on_binding'] = @{ ok = $true; value = $stateful.Json.value }

    # 4. Verify top-level await support
    $awaited = Invoke-CliJson @('repl', '--binding-id', 'smoke1', '--eval', 'await Promise.resolve(123)')
    if ($awaited.ExitCode -ne 0 -or -not $awaited.Json -or $awaited.Json.ok -ne $true -or $awaited.Json.value -ne 123) {
        throw "REPL top-level await failed: $($awaited.Stdout) $($awaited.Stderr)"
    }
    $checks['repl_top_level_await'] = @{ ok = $true; value = $awaited.Json.value }

    # 5. Verify explicit context reset destroys prior JS state
    $afterReset = Invoke-CliJson @('repl', '--binding-id', 'smoke1', '--reset', '--eval', 'typeof x')
    if ($afterReset.ExitCode -ne 0 -or -not $afterReset.Json -or $afterReset.Json.ok -ne $true -or $afterReset.Json.context_reset -ne $true -or $afterReset.Json.value -ne 'undefined') {
        throw "REPL reset did not clear prior state: $($afterReset.Stdout) $($afterReset.Stderr)"
    }
    $checks['repl_explicit_reset'] = @{ ok = $true; context_reset = $afterReset.Json.context_reset; typeof_x = $afterReset.Json.value }

    # 6. Verify D-3 static preflight blocks direct fetch()
    $d3Static = Invoke-CliJson @('repl', '--binding-id', 'smoke1', '--eval', "fetch('https://example.com')")
    if ($d3Static.ExitCode -eq 0 -or -not $d3Static.Json -or $d3Static.Json.ok -ne $false -or ($d3Static.Json.error -notmatch 'D-3')) {
        throw "D-3 static policy did not block fetch(): exit=$($d3Static.ExitCode) out=$($d3Static.Stdout) err=$($d3Static.Stderr)"
    }
    $checks['d3_static_policy_blocks_fetch'] = @{ ok = $true; error = $d3Static.Json.error }

    # 7. Verify D-3 runtime 5-layer isolation blocks dynamically constructed network call (defense-in-depth)
    $d3Runtime = Invoke-CliJson @('repl', '--binding-id', 'smoke1', '--eval', "const fn = ['f','e','t','c','h'].join(''); await globalThis[fn]('https://example.com/')")
    if ($d3Runtime.ExitCode -eq 0 -or -not $d3Runtime.Json -or $d3Runtime.Json.ok -ne $false) {
        throw "D-3 runtime isolation did not block obfuscated fetch(): exit=$($d3Runtime.ExitCode) out=$($d3Runtime.Stdout) err=$($d3Runtime.Stderr)"
    }
    $checks['d3_runtime_csp_and_proxy_blocks_obfuscated_fetch'] = @{ ok = $true; error = $d3Runtime.Json.error }

    # 8. Verify profile & session queries over CLI
    $profiles = Invoke-CliJson @('profiles', 'list')
    if ($profiles.ExitCode -ne 0 -or -not $profiles.Json) {
        throw "profiles list failed: $($profiles.Stdout) $($profiles.Stderr)"
    }
    $sessions = Invoke-CliJson @('sessions', 'list')
    if ($sessions.ExitCode -ne 0 -or -not $sessions.Json) {
        throw "sessions list failed: $($sessions.Stdout) $($sessions.Stderr)"
    }
    $checks['cli_profiles_and_sessions_list'] = @{ ok = $true; profiles_count = @($profiles.Json.profiles).Count }

    # 9. Clean WM_CLOSE shutdown
    $closedCount = [NaruReleaseSmoke.Win32]::CloseProcessWindows([uint32]$proc.Id)
    if ($closedCount -eq 0) {
        $proc.Refresh()
        $null = $proc.CloseMainWindow()
    }
    $exited = $proc.WaitForExit(20000)
    if (-not $exited -or $proc.ExitCode -ne 0) {
        throw "Clean WM_CLOSE shutdown failed (exited=$exited, exitCode=$(if ($exited) { $proc.ExitCode } else { 'TIMEOUT' }))"
    }
    Start-Sleep -Milliseconds 1000
    $stray = @(Get-CimInstance Win32_Process -Filter "Name='naru-cef.exe'" | Where-Object { $_.CommandLine -like "*$profile*" })
    if ($stray.Count -ne 0) {
        foreach ($s in $stray) { Stop-Process -Id $s.ProcessId -Force -ErrorAction SilentlyContinue }
        throw "Leftover naru-cef.exe processes after WM_CLOSE: $($stray.Count)"
    }
    $checks['clean_wm_close_shutdown'] = @{ ok = $true; exit_code = $proc.ExitCode; stray_processes = 0 }
} finally {
    if ($proc -and -not $proc.HasExited) {
        $proc.Kill()
        $proc.WaitForExit()
    }
    Start-Sleep -Milliseconds 400
    if (Test-Path -LiteralPath $profile) {
        Remove-Item -LiteralPath $profile -Recurse -Force -ErrorAction SilentlyContinue
    }
}

$profileCleaned = -not (Test-Path -LiteralPath $profile)
if (-not $profileCleaned) {
    throw "Failed to remove temporary smoke profile: $profile"
}
$checks['disposable_profile_cleaned'] = @{ ok = $true }

$evidence = [ordered]@{
    schema       = 'naru.qa.release_bundle_smoke.v1'
    created_utc  = [datetime]::UtcNow.ToString('o')
    bundle_dir   = $bundle
    account_free = $true
    passed       = $true
    checks       = $checks
}

$evDir = Split-Path -Parent $EvidencePath
if ($evDir -and -not (Test-Path -LiteralPath $evDir)) {
    New-Item -ItemType Directory -Force -Path $evDir | Out-Null
}
($evidence | ConvertTo-Json -Depth 6) | Set-Content -LiteralPath $EvidencePath -Encoding UTF8
$evidence | ConvertTo-Json -Depth 6
