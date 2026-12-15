# Exercise the Windows VFS on disposable NTFS data, including SQLite-created sidecars.
[CmdletBinding()]
param(
    [string]$Binary,
    [string]$TestRoot = $env:NARU_SERVER_TEST_ROOT,
    [string]$AclLessRoot
)
$ErrorActionPreference = 'Stop'
if (!$Binary) {
    $project = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
    . (Join-Path $project 'scripts/CargoPaths.ps1')
    $target = Get-NaruConfiguredCargoTarget $project
    if (!$target) { $target = Join-Path $PSScriptRoot '../target' }
    $Binary = Join-Path $target 'debug/naru-server.exe'
}
if (!$TestRoot) { $TestRoot = [IO.Path]::GetTempPath() }
$root = Join-Path $TestRoot ('windows-storage-' + [guid]::NewGuid())
$null = New-Item -ItemType Directory -Path $root
$sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$secret = [Convert]::ToBase64String([byte[]]::new(32)).TrimEnd('=')
function Start-TestServer([string]$data) {
    $info = [Diagnostics.ProcessStartInfo]::new((Resolve-Path -LiteralPath $Binary))
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.WorkingDirectory = $root
    $info.RedirectStandardError = $true
    $info.EnvironmentVariables['NARU_SERVER_BIND'] = '127.0.0.1:0'
    $info.EnvironmentVariables['NARU_SERVER_DATA_DIR'] = $data
    $info.EnvironmentVariables['NARU_SERVER_BOOTSTRAP_SECRET'] = $secret
    $info.EnvironmentVariables.Remove('NARU_SERVER_HOST')
    [Diagnostics.Process]::Start($info)
}
function Assert-Rejected([string]$data) {
    $p = Start-TestServer $data
    try {
        if (!$p.WaitForExit(5000) -or $p.ExitCode -eq 0) { throw "Expected startup rejection for $data" }
    } finally {
        if (!$p.HasExited) { $p.Kill(); $p.WaitForExit() }
        $p.Dispose()
    }
}
function Assert-Private([string]$path) {
    $acl = Get-Acl -LiteralPath $path
    $rules = $acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier])
    $actual = @($rules | ForEach-Object {
        if ($_.AccessControlType -ne 'Allow' -or ($_.FileSystemRights -band [Security.AccessControl.FileSystemRights]::FullControl) -ne [Security.AccessControl.FileSystemRights]::FullControl) {
            throw "Unexpected access rule for $path"
        }
        $_.IdentityReference.Value
    } | Sort-Object -Unique)
    $expected = @($sid, 'S-1-5-18' | Sort-Object -Unique)
    if (Compare-Object $expected $actual) { throw "Unexpected trustees for $path" }
}
$data = Join-Path $root 'legacy'
$null = New-Item -ItemType Directory -Path $data
$userSidObj = [Security.Principal.SecurityIdentifier]::new($sid)
$dataAcl = Get-Acl -LiteralPath $data
$dataAcl.SetOwner($userSidObj)
Set-Acl -LiteralPath $data -AclObject $dataAcl
$legacy = Join-Path $data 'state.json'
$hash = [Security.Cryptography.SHA256]::Create()
try { $digest = [int[]]$hash.ComputeHash([byte[]]::new(32)) } finally { $hash.Dispose() }
$content = @{schema_version=1; bootstrap_hash=$digest; accounts=@{}} | ConvertTo-Json -Compress
[IO.File]::WriteAllText($legacy,$content,[Text.UTF8Encoding]::new($false))
$acl=Get-Acl -LiteralPath $legacy
$acl.SetOwner($userSidObj)
$acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new([Security.Principal.SecurityIdentifier]::new('S-1-1-0'),'Read','Allow'))
Set-Acl -LiteralPath $legacy -AclObject $acl
$process=Start-TestServer $data
try {
    $line=$process.StandardError.ReadLineAsync()
    if (!$line.Wait(5000) -or $line.Result -notmatch '^naru-server listening on (127\.0\.0\.1:\d+)$') { throw "Server did not open the fixture: $($line.Result)" }
    $origin = 'http://' + $Matches[1]
    $adminBytes = [byte[]]::new(32)
    $adminBytes[0]=1
    $admin=[Convert]::ToBase64String($adminBytes).TrimEnd('=')
    $null=Invoke-RestMethod -TimeoutSec 5 -Uri "$origin/v1/accounts" -Method Post -Headers @{Authorization="Bearer $secret"} -ContentType 'application/json' -Body (@{account_id='home';admin_secret=$admin}|ConvertTo-Json)
    Assert-Private $data
    foreach ($name in 'state.json','state.lock','store.sqlite3','store.sqlite3-wal','store.sqlite3-shm') {
        Assert-Private (Join-Path $data $name)
    }
    if ([IO.File]::ReadAllText($legacy) -cne $content) { throw 'Legacy source changed' }
} finally {
    if (!$process.HasExited) { $process.Kill(); $process.WaitForExit() }
    $process.Dispose()
}
$outside=Join-Path $root 'ordinary-file'
[IO.File]::WriteAllText($outside, 'fixture')
$original=(Get-Acl -LiteralPath $outside).Sddl
foreach ($name in 'state.lock','state.json','state.pending','store.sqlite3','store.sqlite3-wal') {
    $dir=Join-Path $root ('links-' + $name)
    $null=New-Item -ItemType Directory -Path $dir
    $null=New-Item -ItemType HardLink -Path (Join-Path $dir $name) -Target $outside
    Assert-Rejected $dir
    if ((Get-Acl -LiteralPath $outside).Sddl -cne $original -or [IO.File]::ReadAllText($outside) -cne 'fixture') { throw 'Linked file changed' }
}
$junction=Join-Path $root 'junction'
$null=New-Item -ItemType Junction -Path $junction -Target $data
Assert-Rejected (Join-Path $junction 'child')
if (Test-Path -LiteralPath (Join-Path $data 'child')) { throw 'Data created through a junction' }
# The link itself is a disposable test fixture, scoped to the generated test directory.
[IO.Directory]::Delete($junction)
if ($AclLessRoot) {
    $volume=Get-Volume -DriveLetter ([IO.Path]::GetPathRoot($AclLessRoot).Substring(0,1))
    if ($volume.FileSystem -notin 'exFAT','FAT32','FAT') { throw 'AclLessRoot must identify a FAT-family volume' }
    $candidate=Join-Path $AclLessRoot ('naru-acl-test-' + [guid]::NewGuid())
    Assert-Rejected $candidate
    if (Test-Path -LiteralPath $candidate) { throw 'A file or directory was created on an ACL-less volume' }
}
Write-Output "PASS Windows storage DACL, legacy import, links and volume checks. Test directory $root"
