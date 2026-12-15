<#
.SYNOPSIS
    Cross-account NTFS PROTECTED_DACL penetration test (`S7_S8_IMPL_SPEC.md` Section 4.2, `A-H6`).
.DESCRIPTION
    1. Requires Administrator elevation to provision temporary standard user `naru_qa_intruder`
       (explicitly excluded from `Administrators` `S-1-5-32-544`).
    2. Materializes protected server data (`store.sqlite3`, `state.lock`) using the real built
       `naru-server.exe` binary (`server/src/store/windows.rs`) and materializes browser profile
       secrets (`naru\vault.dpapi`, `naru\ai\workspace.json`, `naru\claude\credentials.dpapi`)
       using the real Rust `WindowsNtfsBoundary` implementation (`qa_materialize_protected_profile_fixture`)
       — never using self-generated PowerShell `Set-Acl` dummies!
    3. Audits every directory and file via `Get-Acl` canonical SID inspection (`AreAccessRulesProtected`,
       `IsInherited == $false`, owner SID == current user SID, 0 occurrences of `S-1-1-0`,
       `S-1-5-32-545`, `S-1-5-11`, or any principal outside CurrentUser + `S-1-5-18`).
    4. Launches isolated probe processes as `naru_qa_intruder` attempting directory listing,
       file read, file write/append, rename (`[IO.File]::Move`), and delete -> asserts 100%
       `ERROR_ACCESS_DENIED (5)`.
    5. Always removes `naru_qa_intruder` and temporary probe directories in `finally`, then writes
       `evidence/v0.12.0-ntfs-dacl-penetration.json`.
#>
[CmdletBinding()]
param(
    [string]$WorkRoot = '',
    [string]$EvidencePath = 'evidence/v0.12.0-ntfs-dacl-penetration.json',
    [string]$IntruderUserName = 'naru_qa_intruder',
    [string]$ServerExePath = '',
    [string]$TestRunnerExe = '',
    [string]$CargoTargetDir = ''
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$SystemSid = 'S-1-5-18'
$ForbiddenBroadSids = @('S-1-1-0', 'S-1-5-32-545', 'S-1-5-11', 'S-1-5-32-546')

function Test-IsAdministrator {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = [Security.Principal.WindowsPrincipal]::new($identity)
    return $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

function New-RandomIntruderPassword {
    $bytes = New-Object byte[] 24
    $rng = [Security.Cryptography.RandomNumberGenerator]::Create()
    try {
        $rng.GetBytes($bytes)
    } finally {
        $rng.Dispose()
    }
    return ('NaruQa!' + [Convert]::ToBase64String($bytes) + '9aA')
}

function New-RandomBootstrapSecret {
    $bytes = New-Object byte[] 32
    $rng = [Security.Cryptography.RandomNumberGenerator]::Create()
    try {
        $rng.GetBytes($bytes)
    } finally {
        $rng.Dispose()
    }
    return [Convert]::ToBase64String($bytes).Replace('+', '-').Replace('/', '_').TrimEnd('=')
}

function Resolve-NaruServerExecutable {
    if ($ServerExePath) {
        if (-not (Test-Path -LiteralPath $ServerExePath -PathType Leaf)) {
            throw "Specified -ServerExePath does not exist: $ServerExePath"
        }
        return (Resolve-Path -LiteralPath $ServerExePath).Path
    }
    $searchRoots = [System.Collections.Generic.List[string]]::new()
    if ($CargoTargetDir) { $searchRoots.Add($CargoTargetDir) }
    if ($env:CARGO_TARGET_DIR) { $searchRoots.Add($env:CARGO_TARGET_DIR) }
    $buildBase = Join-Path $env:ProgramData 'NaruBuild-c74faa0572ec'
    if (Test-Path -LiteralPath $buildBase) {
        Get-ChildItem -LiteralPath $buildBase -Directory -ErrorAction SilentlyContinue | ForEach-Object {
            $searchRoots.Add($_.FullName)
        }
    }
    foreach ($root in $searchRoots) {
        foreach ($profile in @('release', 'debug')) {
            $candidate = Join-Path $root "$profile\naru-server.exe"
            if (Test-Path -LiteralPath $candidate -PathType Leaf) {
                return $candidate
            }
        }
    }
    $tools = Join-Path $RepoRoot '.tools'
    $cargoExe = if (Test-Path -LiteralPath (Join-Path $tools 'cargo\bin\cargo.exe')) {
        Join-Path $tools 'cargo\bin\cargo.exe'
    } else {
        'cargo.exe'
    }
    $targetOut = if ($CargoTargetDir) { $CargoTargetDir } elseif ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $env:ProgramData 'NaruBuild-c74faa0572ec\qa-acl' }
    $env:CARGO_TARGET_DIR = $targetOut
    & $cargoExe build --offline --locked --manifest-path (Join-Path $RepoRoot 'server\Cargo.toml') --bin naru-server
    if ($LASTEXITCODE -ne 0) {
        throw "Failed to build real naru-server.exe for ACL penetration test (exit $LASTEXITCODE)."
    }
    return (Join-Path $targetOut 'debug\naru-server.exe')
}

function Invoke-RealServerDataMaterialization([string]$ServerExe, [string]$ServerDataDir) {
    $listener = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, 0)
    $listener.Start()
    $freePort = ([System.Net.IPEndPoint]$listener.LocalEndpoint).Port
    $listener.Stop()

    $prevDataDir = $env:NARU_SERVER_DATA_DIR
    $prevBind = $env:NARU_SERVER_BIND
    $prevBootstrap = $env:NARU_SERVER_BOOTSTRAP_SECRET
    $env:NARU_SERVER_DATA_DIR = $ServerDataDir
    $env:NARU_SERVER_BIND = "127.0.0.1:$freePort"
    $env:NARU_SERVER_BOOTSTRAP_SECRET = New-RandomBootstrapSecret

    $proc = Start-Process -FilePath $ServerExe `
        -WindowStyle Hidden `
        -PassThru
    try {
        $deadline = [datetime]::UtcNow.AddSeconds(15)
        $dbFile = Join-Path $ServerDataDir 'store.sqlite3'
        $lockFile = Join-Path $ServerDataDir 'state.lock'
        $initFile = Join-Path $ServerDataDir 'store.initializing'
        $ready = $false
        while ([datetime]::UtcNow -lt $deadline) {
            if ((Test-Path -LiteralPath $dbFile -PathType Leaf) -and (Test-Path -LiteralPath $lockFile -PathType Leaf) -and !(Test-Path -LiteralPath $initFile)) {
                try {
                    $client = [System.Net.Sockets.TcpClient]::new()
                    try {
                        $client.SendTimeout = 500
                        $client.ReceiveTimeout = 500
                        $client.Connect([System.Net.IPAddress]::Loopback, $freePort)
                        $stream = $client.GetStream()
                        $reqBytes = [Text.Encoding]::ASCII.GetBytes("GET / HTTP/1.1`r`nHost: 127.0.0.1:$freePort`r`nConnection: close`r`n`r`n")
                        $stream.Write($reqBytes, 0, $reqBytes.Length)
                        $buf = New-Object byte[] 16
                        $read = $stream.Read($buf, 0, $buf.Length)
                        if ($read -gt 0) {
                            $ready = $true
                            break
                        }
                    } finally {
                        $client.Dispose()
                    }
                } catch {
                }
            }
            if ($proc.HasExited) {
                throw "naru-server.exe exited prematurely (exit $($proc.ExitCode)) before creating protected server store."
            }
            Start-Sleep -Milliseconds 100
        }
        if (-not $ready -or -not (Test-Path -LiteralPath $dbFile -PathType Leaf) -or -not (Test-Path -LiteralPath $lockFile -PathType Leaf)) {
            throw "naru-server.exe did not initialize $dbFile within 15 seconds."
        }
    } finally {
        if (-not $proc.HasExited) {
            Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue
            $proc.WaitForExit(5000) | Out-Null
        }
        $env:NARU_SERVER_DATA_DIR = $prevDataDir
        $env:NARU_SERVER_BIND = $prevBind
        $env:NARU_SERVER_BOOTSTRAP_SECRET = $prevBootstrap
    }
}

function Invoke-RealProfileBoundaryMaterialization([string]$ProfileRootDir) {
    $prevFixture = $env:NARU_QA_PROFILE_FIXTURE_DIR
    $env:NARU_QA_PROFILE_FIXTURE_DIR = $ProfileRootDir
    try {
        if ($TestRunnerExe) {
            if (-not (Test-Path -LiteralPath $TestRunnerExe -PathType Leaf)) {
                throw "Specified -TestRunnerExe does not exist: $TestRunnerExe"
            }
            & $TestRunnerExe 'windows_security::tests::qa_materialize_protected_profile_fixture' --ignored --exact --nocapture
            if ($LASTEXITCODE -ne 0) {
                throw "Rust WindowsNtfsBoundary fixture failed via $TestRunnerExe (exit $LASTEXITCODE)."
            }
            return
        }
        $tools = Join-Path $RepoRoot '.tools'
        if (Test-Path -LiteralPath $tools) {
            $env:CARGO_HOME = Join-Path $tools 'cargo'
            $env:CEF_PATH = Join-Path $tools 'cef'
            $env:CMAKE = Join-Path $tools 'cmake-4.5.1-windows-x86_64\bin\cmake.exe'
            $env:PATH = "$(Join-Path $tools 'ninja');$env:CEF_PATH;$env:PATH"
        }
        $cargoExe = if ($env:CARGO_HOME -and (Test-Path -LiteralPath (Join-Path $env:CARGO_HOME 'bin\cargo.exe'))) {
            Join-Path $env:CARGO_HOME 'bin\cargo.exe'
        } else {
            'cargo.exe'
        }
        if ($CargoTargetDir) {
            $env:CARGO_TARGET_DIR = $CargoTargetDir
            $env:CARGO_BUILD_BUILD_DIR = $CargoTargetDir
        } elseif (-not $env:CARGO_TARGET_DIR) {
            $env:CARGO_TARGET_DIR = Join-Path $env:ProgramData 'NaruBuild-c74faa0572ec\w-b1-b4'
            $env:CARGO_BUILD_BUILD_DIR = $env:CARGO_TARGET_DIR
        }
        & $cargoExe test --offline --locked --manifest-path (Join-Path $RepoRoot 'Cargo.toml') --lib windows_security::tests::qa_materialize_protected_profile_fixture -- --ignored --exact --nocapture
        if ($LASTEXITCODE -ne 0) {
            throw "Rust WindowsNtfsBoundary fixture execution failed (exit $LASTEXITCODE)."
        }
    } finally {
        $env:NARU_QA_PROFILE_FIXTURE_DIR = $prevFixture
    }
}

function Assert-StrictAclBySid([string]$TargetPath, [string]$ExpectedOwnerSid) {
    $acl = Get-Acl -LiteralPath $TargetPath
    if (-not $acl.AreAccessRulesProtected) {
        throw "SE_DACL_PROTECTED is NOT set on ${TargetPath} (AreAccessRulesProtected == false)."
    }

    $ownerSid = $acl.GetOwner([Security.Principal.SecurityIdentifier]).Value
    if ($ownerSid -ne $ExpectedOwnerSid) {
        throw "Unexpected owner SID on ${TargetPath}: expected $ExpectedOwnerSid, got $ownerSid."
    }

    $seenSids = [System.Collections.Generic.List[string]]::new()
    foreach ($rule in $acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier])) {
        $sidVal = $rule.IdentityReference.Value
        if ($rule.IsInherited) {
            throw "Inherited ACE detected on ${TargetPath} for SID $sidVal."
        }
        if ($ForbiddenBroadSids -contains $sidVal) {
            throw "Forbidden broad principal SID $sidVal detected on ${TargetPath}."
        }
        if ($sidVal -notin @($ExpectedOwnerSid, $SystemSid)) {
            throw "Untrusted principal SID $sidVal detected on ${TargetPath}."
        }
        if ($rule.AccessControlType -ne [Security.AccessControl.AccessControlType]::Allow) {
            throw "Unexpected non-Allow ACE ($($rule.AccessControlType)) on ${TargetPath} for SID $sidVal."
        }
        if (-not $seenSids.Contains($sidVal)) {
            $seenSids.Add($sidVal)
        }
    }

    if (-not $seenSids.Contains($ExpectedOwnerSid)) {
        throw "Owner SID $ExpectedOwnerSid missing from explicit DACL on ${TargetPath}."
    }

    return [ordered]@{
        dacl_protected = $acl.AreAccessRulesProtected
        owner_sid      = $ownerSid
        allowed_sids   = @($seenSids)
    }
}

if (-not (Test-IsAdministrator)) {
    throw 'Test-CrossAccountAcl.ps1 requires an elevated Administrator PowerShell session to create/remove naru_qa_intruder.'
}

if (-not $WorkRoot) {
    $WorkRoot = Join-Path $env:ProgramData ("NaruQaAclProbe-" + [Guid]::NewGuid().ToString('N').Substring(0, 12))
}

$createdUser = $false
$probeResults = [System.Collections.Generic.List[object]]::new()
$currentUserSid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value

try {
    New-Item -ItemType Directory -Force -Path $WorkRoot | Out-Null

    $serverDir = Join-Path $WorkRoot 'server-data'
    $profileRoot = Join-Path $WorkRoot 'profile-data'
    $profileDir = Join-Path $profileRoot 'naru'
    $aiDir = Join-Path $profileDir 'ai'
    $claudeDir = Join-Path $profileDir 'claude'

    $serverExe = Resolve-NaruServerExecutable
    Invoke-RealServerDataMaterialization -ServerExe $serverExe -ServerDataDir $serverDir
    Invoke-RealProfileBoundaryMaterialization -ProfileRootDir $profileRoot

    $sensitiveFiles = [System.Collections.Generic.List[string]]::new()
    foreach ($candidate in @(
        (Join-Path $serverDir 'store.sqlite3'),
        (Join-Path $serverDir 'state.lock'),
        (Join-Path $profileDir 'vault.dpapi'),
        (Join-Path $aiDir 'workspace.json'),
        (Join-Path $claudeDir 'credentials.dpapi')
    )) {
        if (-not (Test-Path -LiteralPath $candidate -PathType Leaf)) {
            throw "Expected Rust-protected file was not materialized: $candidate"
        }
        $sensitiveFiles.Add($candidate)
    }
    foreach ($optionalName in @('store.sqlite3-wal', 'store.sqlite3-shm')) {
        $optionalCandidate = Join-Path $serverDir $optionalName
        if (Test-Path -LiteralPath $optionalCandidate -PathType Leaf) {
            $sensitiveFiles.Add($optionalCandidate)
        }
    }

    $sidAuditReport = [ordered]@{}
    foreach ($checkTarget in @($serverDir, $profileDir, $aiDir, $claudeDir) + @($sensitiveFiles)) {
        $sidAuditReport[$checkTarget] = Assert-StrictAclBySid -TargetPath $checkTarget -ExpectedOwnerSid $currentUserSid
    }

    $existing = Get-LocalUser -Name $IntruderUserName -ErrorAction SilentlyContinue
    if ($existing) {
        Remove-LocalUser -Name $IntruderUserName
    }

    $plainPass = New-RandomIntruderPassword
    $securePass = ConvertTo-SecureString -String $plainPass -AsPlainText -Force
    $null = New-LocalUser -Name $IntruderUserName -Password $securePass -FullName 'Naru QA Intruder Probe' -Description 'Ephemeral standard account for Naru ACL test' -AccountNeverExpires:$false -UserMayNotChangePassword:$true
    $createdUser = $true

    Add-LocalGroupMember -SID 'S-1-5-32-545' -Member $IntruderUserName -ErrorAction SilentlyContinue
    $adminMembers = @(Get-LocalGroupMember -SID 'S-1-5-32-544' -ErrorAction SilentlyContinue | Where-Object { $_.Name -match "\\$([Regex]::Escape($IntruderUserName))$" })
    if ($adminMembers.Count -gt 0) {
        throw "$IntruderUserName must NEVER belong to Administrators."
    }

    $cred = [PSCredential]::new("$env:COMPUTERNAME\$IntruderUserName", $securePass)
    $probeOutDir = Join-Path $env:PUBLIC ("naru-acl-probe-out-" + [Guid]::NewGuid().ToString('N').Substring(0, 8))
    New-Item -ItemType Directory -Force -Path $probeOutDir | Out-Null

    try {
        $psExe = Join-Path $PSHOME 'powershell.exe'
        foreach ($targetFile in $sensitiveFiles) {
            $probeId = [Guid]::NewGuid().ToString('N').Substring(0, 8)
            $outFile = Join-Path $probeOutDir ([IO.Path]::GetFileName($targetFile) + '.' + $probeId + '.json')
            $probeScriptPath = Join-Path $probeOutDir ('probe-' + $probeId + '.ps1')
            $probeScript = @"
`$ErrorActionPreference = 'Stop'
[Environment]::SetEnvironmentVariable('TMP', '$($probeOutDir.Replace("'", "''"))')
[Environment]::SetEnvironmentVariable('TEMP', '$($probeOutDir.Replace("'", "''"))')
Add-Type -Namespace 'NaruAclProbe' -Name 'NativeWin32' -MemberDefinition @'
[DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
public static extern bool MoveFileExW(string lpExistingFileName, string lpNewFileName, uint dwFlags);
'@
`$res = [ordered]@{
    target = '$($targetFile.Replace("'", "''"))'
    list_denied = `$false
    read_denied = `$false
    write_denied = `$false
    rename_denied = `$false
    rename_win32_error = 0
    delete_denied = `$false
}
try { `$null = Get-ChildItem -LiteralPath (Split-Path -Parent `$res.target) -Force; } catch [System.UnauthorizedAccessException] { `$res.list_denied = `$true } catch { if (`$_.Exception.HResult -eq -2147024891) { `$res.list_denied = `$true } }
try { `$null = [IO.File]::ReadAllBytes(`$res.target); } catch [System.UnauthorizedAccessException] { `$res.read_denied = `$true } catch { if (`$_.Exception.HResult -eq -2147024891) { `$res.read_denied = `$true } }
try { [IO.File]::AppendAllText(`$res.target, 'tamper'); } catch [System.UnauthorizedAccessException] { `$res.write_denied = `$true } catch { if (`$_.Exception.HResult -eq -2147024891) { `$res.write_denied = `$true } }
`$moved = [NaruAclProbe.NativeWin32]::MoveFileExW(`$res.target, (`$res.target + '.intruder-renamed'), 0)
`$moveErr = [Runtime.InteropServices.Marshal]::GetLastWin32Error()
`$res.rename_win32_error = `$moveErr
if ((-not `$moved) -and (`$moveErr -eq 5)) { `$res.rename_denied = `$true }
try { [IO.File]::Delete(`$res.target); } catch [System.UnauthorizedAccessException] { `$res.delete_denied = `$true } catch { if (`$_.Exception.HResult -eq -2147024891) { `$res.delete_denied = `$true } }
(`$res | ConvertTo-Json -Compress) | Set-Content -LiteralPath '$($outFile.Replace("'", "''"))' -Encoding UTF8
"@
            Set-Content -LiteralPath $probeScriptPath -Value $probeScript -Encoding UTF8
            $proc = Start-Process -FilePath $psExe `
                -ArgumentList @('-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-File', $probeScriptPath) `
                -Credential $cred `
                -WorkingDirectory $probeOutDir `
                -WindowStyle Hidden `
                -Wait `
                -PassThru

            if (-not (Test-Path -LiteralPath $outFile)) {
                throw "Intruder probe did not write output for $targetFile (exit $($proc.ExitCode))"
            }
            if (-not (Test-Path -LiteralPath $targetFile)) {
                throw "ACL breach detected: target file missing after intruder probe: $targetFile"
            }
            if (Test-Path -LiteralPath ($targetFile + '.intruder-renamed')) {
                throw "ACL breach detected: target file was renamed by intruder: $targetFile"
            }
            $parsed = Get-Content -LiteralPath $outFile -Raw | ConvertFrom-Json
            if (-not ($parsed.list_denied -and $parsed.read_denied -and $parsed.write_denied -and $parsed.rename_denied -and $parsed.delete_denied)) {
                throw "ACL breach detected on ${targetFile}: $($parsed | ConvertTo-Json -Compress)"
            }
            $probeResults.Add($parsed)
        }
    } finally {
        if (Test-Path -LiteralPath $probeOutDir) {
            Remove-Item -LiteralPath $probeOutDir -Recurse -Force -ErrorAction SilentlyContinue
        }
    }

    $evidence = [ordered]@{
        schema                    = 'naru.qa.ntfs_dacl_penetration.v2'
        version                   = '0.12.0'
        created_utc               = [datetime]::UtcNow.ToString('o')
        server_executable         = $serverExe
        owner_sid                 = $currentUserSid
        intruder_account          = $IntruderUserName
        all_access_denied_win32_5 = $true
        probed_target_count       = $probeResults.Count
        sid_audit                 = $sidAuditReport
        probes                    = $probeResults
    }

    $evidenceDir = Split-Path -Parent $EvidencePath
    if ($evidenceDir -and -not (Test-Path -LiteralPath $evidenceDir)) {
        New-Item -ItemType Directory -Force -Path $evidenceDir | Out-Null
    }
    ($evidence | ConvertTo-Json -Depth 6) | Set-Content -LiteralPath $EvidencePath -Encoding UTF8
    $evidence | ConvertTo-Json -Depth 6
} finally {
    if ($createdUser) {
        Remove-LocalUser -Name $IntruderUserName -ErrorAction SilentlyContinue
    }
    if ($WorkRoot -and (Test-Path -LiteralPath $WorkRoot)) {
        Remove-Item -LiteralPath $WorkRoot -Recurse -Force -ErrorAction SilentlyContinue
    }
}
