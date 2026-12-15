# Synthetic test only. Never launches Naru or touches a beta, preview or stable profile.
param([switch]$RecoveryOnly, [switch]$KitOnly)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'BetaPackage.ps1')
$repo = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$tempRoot = Get-LocalBetaPath (Join-Path $repo '.tools\temp')
[IO.Directory]::CreateDirectory($tempRoot) | Out-Null
$root = Join-Path $tempRoot "beta-fixture-$([guid]::NewGuid().ToString('N'))"
[IO.Directory]::CreateDirectory($root) | Out-Null
$statePath = Join-Path $root 'install\state.json'
$install = Join-Path $root 'install'
$manager = Join-Path $PSScriptRoot 'Manage-NaruBeta.ps1'
$builder = Join-Path $PSScriptRoot 'New-NaruBetaPackage.ps1'
$guardProcess = $null
$passed = $false

function Assert-BetaTest([bool]$Condition, [string]$Message) {
    if (!$Condition) { throw $Message }
}
function Expect-BetaFailure([scriptblock]$Call, [string]$Message) {
    try { & $Call | Out-Null }
    catch {
        Assert-BetaTest ($_.Exception.Message -like "*$Message*") "Unexpected failure: $_"
        return
    }
    throw "Expected failure: $Message"
}
function Read-InstalledBeta([string]$InstallPath = $install) {
    $state = Get-Content -LiteralPath (Join-Path $InstallPath 'state.json') -Raw -Encoding utf8 | ConvertFrom-Json
    $activePath = Join-Path $InstallPath "versions\$($state.active)"
    $manifest = Get-Content -LiteralPath (Join-Path $activePath 'manifest.json') -Raw -Encoding utf8 | ConvertFrom-Json
    return @{ state = $state; version = $manifest.version; app = Join-Path $activePath 'app' }
}

function Test-BetaKit([string]$Source) {
    $kitBuilder = Join-Path $PSScriptRoot 'New-NaruBetaKit.ps1'
    $server = Join-Path $root 'fixture-server.exe'
    [IO.File]::WriteAllText($server, 'fixture server')
    [IO.File]::WriteAllText((Join-Path $Source 'fixture.pdb'), 'debug symbols')
    $packageName = 'NaruBeta-1.0-beta.zip'
    foreach ($mode in 'direct', 'existing') {
        $dir = Join-Path $root $mode
        $kit = Join-Path $dir 'kit.zip'
        if ($mode -eq 'direct') {
            & $kitBuilder -Source $Source -Version '1.0-beta' -Server $server -Output $kit | Out-Null
        } else {
            $standalone = Join-Path $root $packageName
            & $builder -Source $Source -Version '1.0-beta' -Output $standalone | Out-Null
            & $kitBuilder -Package $standalone -Server $server -Output $kit | Out-Null
        }
        Assert-BetaTest (@(Get-ChildItem -LiteralPath $dir -Force).Count -eq 2) 'Unexpected working file in kit output.'
        Assert-BetaTest ((Get-FileHash -LiteralPath $kit).Hash -ieq [IO.File]::ReadAllText("$kit.sha256").Trim()) 'Kit checksum mismatch.'
        $unpacked = Join-Path $dir 'unpacked'
        [IO.Compression.ZipFile]::ExtractToDirectory($kit, $unpacked)
        $application = Join-Path $unpacked $packageName
        $hash = [IO.File]::ReadAllText("$application.sha256").Trim()
        $installed = Join-Path $dir 'test-install'
        & (Join-Path $unpacked 'Manage-NaruBeta.ps1') -Action Install -Package $application -ExpectedSha256 $hash -InstallRoot $installed | Out-Null
        $state = [IO.File]::ReadAllText((Join-Path $installed 'state.json')) | ConvertFrom-Json
        $app = Join-Path $installed "versions\$($state.active)\app"
        Assert-BetaTest ([IO.File]::ReadAllText((Join-Path $app 'extension\manifest.json')) -ceq $Source) 'Installed payload differs.'
        Assert-BetaTest (!(Test-Path -LiteralPath (Join-Path $app 'fixture.pdb'))) 'Installed debug symbols.'
    }
    $invalid = Join-Path $root 'invalid'
    $badKit = Join-Path $invalid 'kit.zip'
    [IO.Directory]::CreateDirectory($invalid) | Out-Null
    Expect-BetaFailure { & $kitBuilder -Source $invalid -Version '1.0-beta' -Server $server -Output $badKit } 'outside the bundle'
    $badKit = Join-Path $root 'invalid-output\kit.zip'
    Expect-BetaFailure { & $kitBuilder -Source $invalid -Version '1.0-beta' -Server $server -Output $badKit } 'missing'
    Assert-BetaTest (@(Get-ChildItem -LiteralPath (Split-Path $badKit) -Force).Count -eq 0) 'Failed build left partial output.'
}

function Test-MissingActiveRecovery {
    $available = Read-InstalledBeta
    $missingId = [guid]::NewGuid().ToString('N')
    Assert-BetaTest (!(Test-Path -LiteralPath (Join-Path $install "versions\$missingId"))) 'Expected an absent fixture generation.'
    Write-BetaJson $statePath ([ordered]@{ schema = 1; channel = 'beta'; active = $missingId; previous = $available.state.active })
    $before = [IO.File]::ReadAllText($statePath)
    $marker = Join-Path $install 'profile\recovery-marker.txt'
    [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($marker)) | Out-Null
    [IO.File]::WriteAllText($marker, 'profile stays')
    $file = Join-Path $available.app 'naru-cef.dll'
    $original = [IO.File]::ReadAllBytes($file)
    [IO.File]::WriteAllText($file, 'invalid fixture content')
    Expect-BetaFailure { & $manager -Action Recover -InstallRoot $install } 'file checksum mismatch'
    Assert-BetaTest ([IO.File]::ReadAllText($statePath) -ceq $before) 'Failed recovery changed the version pointers.'
    [IO.File]::WriteAllBytes($file, $original)
    & $manager -Action Recover -InstallRoot $install | Out-Null
    $after = Read-InstalledBeta
    Assert-BetaTest ($after.state.active -ceq $available.state.active -and !$after.state.previous) 'Recovery retained a missing generation.'
    Assert-BetaTest ([IO.File]::ReadAllText($marker) -ceq 'profile stays') 'Recovery changed the profile.'
}

function Test-InterruptedInstall([string]$Package) {
    $target = Join-Path $root 'interrupted-install'
    $child = Join-Path $root 'interrupt-install.ps1'
    # Stop a separate installer after extraction and before publication, bypassing its finally blocks.
    $source = @'
param($Manager, $Package, $Target)
function Get-InterruptedBetaFileHash {
    param($LiteralPath, $InputStream, $Algorithm)
    if ($LiteralPath) { [Environment]::Exit(73) }
    Microsoft.PowerShell.Utility\Get-FileHash @PSBoundParameters
}
Set-Alias -Name Get-FileHash -Value Get-InterruptedBetaFileHash
& $Manager -Action Install -Package $Package -InstallRoot $Target
exit 1
'@
    [IO.File]::WriteAllText($child, $source)
    $shell = [Diagnostics.Process]::GetCurrentProcess().MainModule.FileName
    $previousExitCode = $global:LASTEXITCODE
    try {
        & $shell -NoProfile -NonInteractive -File $child $manager $Package $target
        Assert-BetaTest ($LASTEXITCODE -eq 73) 'The fixture did not interrupt extraction before publication.'
    } finally { $global:LASTEXITCODE = $previousExitCode }
    $state = Join-Path $target 'state.json'
    $marker = @(Get-ChildItem -LiteralPath $target -Force -Filter '.naru-pending-*')
    Assert-BetaTest ($marker.Count -eq 1 -and ![IO.File]::Exists($state)) 'Interrupted install did not leave its transaction marker.'
    $id = $marker[0].Name.Substring('.naru-pending-'.Length)
    $candidate = Join-Path $target "versions\$id"
    Assert-BetaTest ([IO.File]::Exists((Join-Path $candidate 'app\naru-cef.exe'))) 'Candidate was not unpacked.'
    $partialState = "$state.$id.tmp"
    [IO.File]::WriteAllText($partialState, '{')
    $unmanaged = Join-Path $target 'my-file.txt'
    [IO.File]::WriteAllText($unmanaged, 'keep')
    Expect-BetaFailure { & $manager -Action Install -Package $Package -InstallRoot $target } 'new or empty'
    Assert-BetaTest ([IO.Directory]::Exists($candidate) -and [IO.File]::Exists($unmanaged)) 'Retry modified a mixed directory.'
    [IO.File]::Delete($unmanaged)
    & $manager -Action Install -Package $Package -InstallRoot $target | Out-Null
    $active = (Get-Content -Raw -Encoding utf8 -LiteralPath $state | ConvertFrom-Json).active
    Assert-BetaTest ($active -cne $id -and ![IO.Directory]::Exists($candidate) -and ![IO.File]::Exists($partialState) -and
        ![IO.File]::Exists($marker[0].FullName)) 'Retry left interrupted installation files.'
    # Simulate a stop just after a successful publication. Cleanup must retain the installed app.
    $published = Join-Path $target ".naru-pending-$active"
    [IO.File]::WriteAllBytes($published, [byte[]]@())
    Expect-BetaFailure { & $manager -Action Update -Package $Package -ExpectedSha256 ('0' * 64) -InstallRoot $target } 'SHA-256 does not match'
    Assert-BetaTest (![IO.File]::Exists($published) -and [IO.File]::Exists((Join-Path $target "versions\$active\app\naru-cef.exe"))) 'Cleanup discarded a published version.'
}

function Test-UpdateRollbackSelection([string]$Package) {
    $good = Read-InstalledBeta
    $marker = Join-Path $install 'profile\recovery-marker.txt'
    & $manager -Action Update -Package $Package -InstallRoot $install | Out-Null
    $damaged = Read-InstalledBeta
    [IO.File]::WriteAllText((Join-Path $damaged.app 'naru-cef.dll'), 'damaged installed file')
    $before = [IO.File]::ReadAllText($statePath)
    Expect-BetaFailure { & $manager -Action Update -Package $Package -ExpectedSha256 ('0' * 64) -InstallRoot $install } 'SHA-256 does not match'
    Assert-BetaTest ([IO.File]::ReadAllText($statePath) -ceq $before) 'Failed repair changed the version pointers.'

    & $manager -Action Update -Package $Package -InstallRoot $install | Out-Null
    $fixed = Read-InstalledBeta
    Assert-BetaTest ($fixed.state.previous -ceq $good.state.active -and $fixed.state.active -cne $damaged.state.active) 'Update discarded the intact rollback version.'
    & $manager -Action Recover -InstallRoot $install | Out-Null
    $restored = Read-InstalledBeta
    Assert-BetaTest ($restored.version -ceq $good.version -and $restored.state.previous -ceq $fixed.state.active) 'Recovery after repair selected the wrong version.'

    # Simulate a lost active directory without deleting any fixture data.
    $missing = [guid]::NewGuid().ToString('N')
    Write-BetaJson $statePath ([ordered]@{ schema = 1; channel = 'beta'; active = $missing; previous = $good.state.active })
    & $manager -Action Update -Package $Package -InstallRoot $install | Out-Null
    Assert-BetaTest ((Read-InstalledBeta).state.previous -ceq $good.state.active) 'Update with a missing active directory lost the backup.'

    Write-BetaJson $statePath ([ordered]@{ schema = 1; channel = 'beta'; active = $damaged.state.active; previous = $good.state.active })
    & $manager -Action Recover -InstallRoot $install | Out-Null
    Assert-BetaTest (!(Read-InstalledBeta).state.previous) 'Recover kept a damaged reverse rollback target.'
    Write-BetaJson $statePath ([ordered]@{ schema = 1; channel = 'beta'; active = $damaged.state.active; previous = $null })
    & $manager -Action Update -Package $Package -InstallRoot $install | Out-Null
    $repaired = Read-InstalledBeta
    Assert-BetaTest ($repaired.version -ceq $fixed.version -and !$repaired.state.previous) 'Repair recorded an unusable rollback.'
    Assert-BetaTest ([IO.File]::ReadAllText($marker) -ceq 'profile stays') 'Repair changed the profile.'
}

function Test-UnreadableStateRecovery([string]$FirstPackage, [string]$SecondPackage) {
    $target = Join-Path $root 'state-recovery'
    $path = Join-Path $target 'state.json'
    & $manager -Action Install -Package $FirstPackage -InstallRoot $target | Out-Null
    $first = Read-InstalledBeta $target
    $profile = [IO.Directory]::CreateDirectory((Join-Path $target 'profile'))
    $profileFile = Join-Path $profile.FullName 'bookmarks-fixture.json'
    [IO.File]::WriteAllText($profileFile, 'profile stays')

    # Recover a legacy installation with no state backup or original ZIP.
    [IO.File]::Delete($path)
    Expect-BetaFailure { & $manager -Action Start -InstallRoot $target } 'Run -Action Recover'
    & $manager -Action Recover -InstallRoot $target | Out-Null
    Assert-BetaTest ((Read-InstalledBeta $target).state.active -ceq $first.state.active) 'Did not recover the sole installed version.'
    & $manager -Action Update -Package $SecondPackage -InstallRoot $target | Out-Null
    $second = Read-InstalledBeta $target
    [IO.File]::WriteAllText($path, '{')
    try { & $manager -Action Recover -InstallRoot $target | Out-Null; throw 'No choice offered.' }
    catch {
        foreach ($expected in '-Generation', $first.version, $first.state.active, $second.version, $second.state.active) {
            Assert-BetaTest ($_.Exception.Message.Contains($expected)) "Missing recovery choice: $expected"
        }
    }
    $invalid = '{"schema":1,"channel":"beta","active":[],"previous":null}'
    [IO.File]::WriteAllText($path, $invalid)
    $file = Join-Path $second.app 'naru-cef.dll'
    [IO.File]::WriteAllText($file, 'damaged')
    Expect-BetaFailure { & $manager -Action Recover -InstallRoot $target -Generation $second.state.active } 'checksum mismatch'
    Assert-BetaTest ([IO.File]::ReadAllText($path) -ceq $invalid) 'An ambiguous or damaged version changed state.'
    $pendingMarker = Join-Path $target ".naru-pending-$($second.state.active)"
    [IO.File]::Open($pendingMarker, [IO.FileMode]::CreateNew).Dispose()
    Expect-BetaFailure { & $manager -Action Recover -InstallRoot $target -Generation $second.state.active } 'unpublished'
    Assert-BetaTest ([IO.File]::Exists($file)) 'Recovery removed an unconfirmed generation.'
    [IO.File]::Delete($pendingMarker)
    & $manager -Action Recover -InstallRoot $target -Generation $first.state.active | Out-Null
    $restored = Read-InstalledBeta $target
    Assert-BetaTest ($restored.state.active -ceq $first.state.active -and !$restored.state.previous) 'Reconstructed the wrong state.'
    Assert-BetaTest ([IO.File]::Exists($file) -and [IO.File]::ReadAllText($profileFile) -ceq 'profile stays') 'Recovery changed another generation or the profile.'
}

function Test-RepeatedUpdate([string]$FirstPackage, [string]$Package, [string]$Source) {
    $target = Join-Path $root 'repeated-update'
    $state = Join-Path $target 'state.json'
    $versions = Join-Path $target 'versions'
    & $manager -Action Install -Package $FirstPackage -InstallRoot $target | Out-Null
    $first = Read-InstalledBeta $target
    & $manager -Action Update -Package $Package -InstallRoot $target | Out-Null
    $second = Read-InstalledBeta $target
    $before = [IO.File]::ReadAllText($state)

    $hashes = @{ streams = 0 }
    & {
        function Get-RepeatedBetaFileHash {
            param($LiteralPath, $InputStream, $Algorithm)
            Assert-BetaTest (@(Get-ChildItem -LiteralPath $versions -Force).Count -eq 2) 'Repeating an update created a staging directory.'
            if ($InputStream) { $hashes.streams++ }
            Microsoft.PowerShell.Utility\Get-FileHash @PSBoundParameters
        }
        Set-Alias -Name Get-FileHash -Value Get-RepeatedBetaFileHash
        & $manager -Action Update -Package $Package -InstallRoot $target | Out-Null
    }
    Assert-BetaTest ($hashes.streams -gt 1) 'Repeating an update did not stream the package entries.'
    Assert-BetaTest ([IO.File]::ReadAllText($state) -ceq $before) 'Repeating the same update replaced the version pointers.'
    Assert-BetaTest (@(Get-ChildItem -LiteralPath $versions -Force).Count -eq 2 -and
        @(Get-ChildItem -LiteralPath $target -Force -Filter '.naru-pending-*').Count -eq 0) 'Repeating an update left temporary files.'
    Expect-BetaFailure { & $manager -Action Update -Package $Package -ExpectedSha256 ('0' * 64) -InstallRoot $target } 'SHA-256 does not match'

    # Keep the manifest and file size intact, but update the outer hash for the damaged archive.
    $exe = Join-Path $Source 'naru-cef.exe'
    $original = [IO.File]::ReadAllBytes($exe)
    $replacement = 'x' * $original.Length
    $tampered = Join-Path $root 'repeated-tampered.zip'
    [IO.File]::Copy($Package, $tampered)
    $archive = [IO.Compression.ZipFile]::Open($tampered, [IO.Compression.ZipArchiveMode]::Update)
    try {
        $archive.GetEntry('app/naru-cef.exe').Delete()
        $writer = [IO.StreamWriter]::new($archive.CreateEntry('app/naru-cef.exe').Open())
        try { $writer.Write($replacement) } finally { $writer.Dispose() }
    } finally { $archive.Dispose() }
    $hash = (Get-FileHash -LiteralPath $tampered -Algorithm SHA256).Hash
    Expect-BetaFailure { & $manager -Action Update -Package $tampered -ExpectedSha256 $hash -InstallRoot $target } 'file checksum mismatch'
    Assert-BetaTest ([IO.File]::ReadAllText($state) -ceq $before) 'An invalid repeat update changed the version pointers.'

    & $manager -Action Recover -InstallRoot $target | Out-Null
    Assert-BetaTest ((Read-InstalledBeta $target).state.active -ceq $first.state.active) 'Recovery after a repeated update did not restore the prior release.'
    & $manager -Action Recover -InstallRoot $target | Out-Null

    $variant = Join-Path $root 'same-version-different-content.zip'
    try {
        [IO.File]::WriteAllText($exe, $replacement)
        & $builder -Source $Source -Output $variant -Version $second.version | Out-Null
    } finally { [IO.File]::WriteAllBytes($exe, $original) }
    & $manager -Action Update -Package $variant -InstallRoot $target | Out-Null
    $updated = Read-InstalledBeta $target
    Assert-BetaTest ($updated.version -ceq $second.version -and $updated.state.previous -ceq $second.state.active -and
        [IO.File]::ReadAllText((Join-Path $updated.app 'naru-cef.exe')) -ceq $replacement) 'A same-version package with changed files was skipped.'
}

try {
    $v1Source = Join-Path $root 'v1'
    $v2Source = Join-Path $root 'v2'
    $v1 = Join-Path $root 'naru-1.zip'
    $v2 = Join-Path $root 'naru-2.zip'
    foreach ($source in $v1Source, $v2Source) {
        [IO.Directory]::CreateDirectory((Join-Path $source 'extension')) | Out-Null
        foreach ($name in $script:BetaRequiredFiles) { [IO.File]::WriteAllText((Join-Path $source $name), $source) }
    }
    [IO.File]::WriteAllText((Join-Path $v1Source 'removed-in-v2.txt'), 'v1 only')
    if ($KitOnly) {
        Test-BetaKit $v1Source
        $passed = $true
        'PASSED streamed and existing-package kits, checksums, isolated installs, PDB exclusion and failed output cleanup'
        return
    }
    & $builder -Source $v1Source -Output $v1 -Version '1.0-beta' | Out-Null
    & $builder -Source $v2Source -Output $v2 -Version '2.0-beta' | Out-Null
    Test-UnreadableStateRecovery $v1 $v2
    if ($RecoveryOnly) {
        & $manager -Action Install -Package $v1 -InstallRoot $install | Out-Null
        Test-MissingActiveRecovery
        Test-UpdateRollbackSelection $v2
        Test-InterruptedInstall $v1
        Test-RepeatedUpdate $v1 $v2 $v2Source
        $passed = $true
        'PASSED interrupted install retry and cleanup, published version protection, repeated updates, rollback selection, repair and profile preservation'
        return
    }
    $unmanaged = Join-Path $root 'unmanaged'
    [IO.Directory]::CreateDirectory($unmanaged) | Out-Null
    $unmanagedFile = Join-Path $unmanaged 'naru-cef.exe'
    [IO.File]::WriteAllText($unmanagedFile, 'unmanaged marker')
    Expect-BetaFailure { & $manager -Action Install -Package $v1 -InstallRoot $unmanaged } 'new or empty beta installation'
    Assert-BetaTest (([IO.File]::ReadAllText($unmanagedFile) -ceq 'unmanaged marker') -and
        !(Test-Path -LiteralPath (Join-Path $unmanaged 'state.json'))) 'Install modified an unmanaged directory.'
    & $manager -Action Install -Package $v1 -InstallRoot $install | Out-Null
    $first = Read-InstalledBeta
    Assert-BetaTest ($first.version -eq '1.0-beta' -and !$first.state.previous) 'First install state is wrong.'
    $profile = Join-Path $install 'profile'
    [IO.Directory]::CreateDirectory($profile) | Out-Null
    $profileFile = Join-Path $profile 'keep.txt'
    [IO.File]::WriteAllText($profileFile, 'profile stays')

    $before = [IO.File]::ReadAllText($statePath)
    Expect-BetaFailure { & $manager -Action Update -Package $v2 -ExpectedSha256 ('0' * 64) -InstallRoot $install } 'SHA-256 does not match'
    Assert-BetaTest ([IO.File]::ReadAllText($statePath) -ceq $before) 'A bad checksum changed the active installation.'

    $bad = Join-Path $root 'tampered.zip'
    [IO.File]::Copy($v2, $bad)
    $archive = [IO.Compression.ZipFile]::Open($bad, [IO.Compression.ZipArchiveMode]::Update)
    try {
        $archive.GetEntry('app/naru-cef.exe').Delete()
        $writer = [IO.StreamWriter]::new($archive.CreateEntry('app/naru-cef.exe').Open())
        try { $writer.Write(('x' * $v2Source.Length)) } finally { $writer.Dispose() }
    } finally { $archive.Dispose() }
    $outerHash = (Get-FileHash -LiteralPath $bad -Algorithm SHA256).Hash
    Expect-BetaFailure { & $manager -Action Update -Package $bad -ExpectedSha256 $outerHash -InstallRoot $install } 'file checksum mismatch'
    Assert-BetaTest ([IO.File]::ReadAllText($statePath) -ceq $before) 'A corrupt ZIP changed the active installation.'

    $badPath = Join-Path $root 'path.zip'
    [IO.File]::Copy($v2, $badPath)
    $archive = [IO.Compression.ZipFile]::Open($badPath, [IO.Compression.ZipArchiveMode]::Update)
    try {
        $archive.GetEntry('app/naru-cef.exe').Delete()
        $writer = [IO.StreamWriter]::new($archive.CreateEntry('app/../../escape.txt').Open())
        try { $writer.Write('escape') } finally { $writer.Dispose() }
    } finally { $archive.Dispose() }
    $outerHash = (Get-FileHash -LiteralPath $badPath -Algorithm SHA256).Hash
    Expect-BetaFailure { & $manager -Action Update -Package $badPath -ExpectedSha256 $outerHash -InstallRoot $install } 'Invalid package path'
    Assert-BetaTest (!(Test-Path -LiteralPath (Join-Path $install 'versions\escape.txt'))) 'ZIP traversal wrote a file.'

    $runFolder = Join-Path $install 'running-fixture'
    [IO.Directory]::CreateDirectory($runFolder) | Out-Null
    $guardExe = Join-Path $runFolder 'naru-cef.exe'
    [IO.File]::Copy((Join-Path ([Environment]::GetFolderPath([Environment+SpecialFolder]::System)) 'ping.exe'), $guardExe)
    $guardProcess = Start-Process -FilePath $guardExe -ArgumentList @('127.0.0.1', '-n', '31') -PassThru -WindowStyle Hidden
    Expect-BetaFailure { & $manager -Action Update -Package $v2 -InstallRoot $install } 'Close Naru Beta'
    Assert-BetaTest ([IO.File]::ReadAllText($statePath) -ceq $before) 'A running process did not protect the active installation.'
    Stop-Process -Id $guardProcess.Id
    $guardProcess.WaitForExit()

    & $manager -Action Update -Package $v2 -InstallRoot $install | Out-Null
    $second = Read-InstalledBeta
    Assert-BetaTest ($second.version -eq '2.0-beta' -and $second.state.previous -eq $first.state.active) 'Update state is wrong.'
    Assert-BetaTest (!(Test-Path -LiteralPath (Join-Path $second.app 'removed-in-v2.txt'))) 'The updated app inherited a stale file.'
    $firstDll = Join-Path $first.app 'naru-cef.dll'
    [IO.File]::WriteAllText($firstDll, 'corrupt previous file')
    $beforeRecover = [IO.File]::ReadAllText($statePath)
    Expect-BetaFailure { & $manager -Action Recover -InstallRoot $install } 'file checksum mismatch'
    Assert-BetaTest ([IO.File]::ReadAllText($statePath) -ceq $beforeRecover) 'A corrupt previous version changed the active installation.'
    [IO.File]::Copy((Join-Path $v1Source 'naru-cef.dll'), $firstDll, $true)
    & $manager -Action Recover -InstallRoot $install | Out-Null
    $recovered = Read-InstalledBeta
    Assert-BetaTest ($recovered.version -eq '1.0-beta' -and $recovered.state.previous -eq $second.state.active) 'Recovery state is wrong.'
    Assert-BetaTest ((Test-Path -LiteralPath (Join-Path $recovered.app 'removed-in-v2.txt')) -and [IO.File]::ReadAllText($profileFile) -ceq 'profile stays') 'Recovery lost old files or modified the beta profile.'
    Test-MissingActiveRecovery
    Test-UpdateRollbackSelection $v2
    Test-InterruptedInstall $v1
    Test-RepeatedUpdate $v1 $v2 $v2Source
    $passed = $true
    'PASSED beta package, install, failed update, running guard, repeated updates, recovery, repair and profile preservation'
} finally {
    if ($guardProcess) {
        if (!$guardProcess.HasExited) { Stop-Process -Id $guardProcess.Id; $guardProcess.WaitForExit() }
        $guardProcess.Dispose()
    }
    $resolved = Get-LocalBetaPath $root
    if ($passed -and [IO.Path]::GetDirectoryName($resolved) -ieq $tempRoot -and [IO.Path]::GetFileName($resolved) -cmatch '^beta-fixture-[a-f0-9]{32}$') {
        $null = @(Get-BetaFiles $resolved)
        Remove-Item -LiteralPath $resolved -Recurse -Force
    } else { Write-Warning "Fixture kept: $root" }
}
