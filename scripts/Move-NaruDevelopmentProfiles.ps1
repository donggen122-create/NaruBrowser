# Copy the three development profiles and switch their launchers as one unit.
# The checkout copies are retained. No profile data is printed or sent.
[CmdletBinding()]
param([switch]$Restore,[switch]$Protected)
$ErrorActionPreference = 'Stop'
if ($Restore -and $Protected) { throw 'Choose restore or protected migration.' }
$checkout = Split-Path -Parent $PSScriptRoot
. (Join-Path $PSScriptRoot 'DevelopmentProfile.ps1')
$legacyDestination = Get-NaruDevelopmentDataRoot
$protectedDestination = Get-NaruProtectedDevelopmentDataRoot
$toolDir = Join-Path $checkout '.tools'
$flag = Join-Path $toolDir 'ntfs-profiles-v1'
$retained = Join-Path $toolDir 'ntfs-profiles-v1-retained'
$pending = Join-Path $toolDir 'ntfs-profiles-switching'
$profiles = @('profile', 'profile-cef', 'profile-preview')
function Get-OrdinaryAttributes([string]$Path) {
    $attributes = [IO.File]::GetAttributes($Path)
    if (($attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
        throw 'A profile path is a reparse point. The active location was preserved.'
    }
    $attributes
}
function Assert-OrdinaryPath([string]$Path) {
    for ($ancestor = $Path; $ancestor; $ancestor = [IO.Path]::GetDirectoryName($ancestor)) {
        try { [void](Get-OrdinaryAttributes $ancestor) }
        catch [IO.FileNotFoundException] {}
        catch [IO.DirectoryNotFoundException] {}
    }
}
function Assert-Disjoint([string]$Left,[string]$Right) {
    $leftPath = [IO.Path]::GetFullPath($Left).TrimEnd('\','/') + '\'
    $rightPath = [IO.Path]::GetFullPath($Right).TrimEnd('\','/') + '\'
    if ($leftPath.StartsWith($rightPath,[StringComparison]::OrdinalIgnoreCase) -or
        $rightPath.StartsWith($leftPath,[StringComparison]::OrdinalIgnoreCase)) {
        throw 'The checkout and NTFS storage cannot contain one another.'
    }
}
function Assert-BrowsersClosed {
    $running = Get-CimInstance Win32_Process -Filter "Name='naru-cef.exe' OR Name='naru-browser.exe'" | Where-Object {
        ($_.ExecutablePath -and $_.ExecutablePath.StartsWith(($checkout + '\'), [StringComparison]::OrdinalIgnoreCase)) -or
        ($_.CommandLine -and ($_.CommandLine.IndexOf($legacyDestination,[StringComparison]::OrdinalIgnoreCase) -ge 0 -or
           $_.CommandLine.IndexOf($protectedDestination,[StringComparison]::OrdinalIgnoreCase) -ge 0 -or
           $_.CommandLine.IndexOf(($checkout + '\profile'),[StringComparison]::OrdinalIgnoreCase) -ge 0))
    }
    if ($running) { throw 'Close the development browsers before switching their profiles.' }
}
function New-PrivateProfileDirectory([string]$Path) {
    if (![IO.Directory]::Exists($Path)) {
        $acl = [Security.AccessControl.DirectorySecurity]::new()
        $acl.SetOwner($naruProfileUser)
        $acl.SetAccessRuleProtection($true,$false)
        foreach ($identity in @($naruProfileUser,$naruProfileSystem)) {
            $acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new(
                $identity,'FullControl','ContainerInherit,ObjectInherit','None','Allow'))
        }
        if ($PSVersionTable.PSEdition -eq 'Core') {
            [void][IO.FileSystemAclExtensions]::Create([IO.DirectoryInfo]::new($Path),$acl)
        } else { [void][IO.Directory]::CreateDirectory($Path,$acl) }
    }
    Assert-NaruPrivateDevelopmentEntry $Path $true -Root
}

function Open-LegacySourcePins([string]$Path) {
    # Pin every legacy ancestor without write or delete access. Other accounts
    # with DELETE_CHILD cannot swap that path while its copy is verified.
    if (!('NaruProfileDirectoryPin' -as [type])) {
        Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;
public static class NaruProfileDirectoryPin {
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern SafeFileHandle CreateFile(string path, uint access, uint share,
        IntPtr security, uint mode, uint flags, IntPtr template);
    public static SafeFileHandle Open(string path) {
        const uint ListDirectory = 1, ShareReadWrite = 3, OpenExisting = 3;
        const uint OpenDirectoryItself = 0x02200000;
        SafeFileHandle handle = CreateFile(path, ListDirectory, ShareReadWrite, IntPtr.Zero, OpenExisting,
            OpenDirectoryItself, IntPtr.Zero);
        if (!handle.IsInvalid) return handle;
        int error = Marshal.GetLastWin32Error();
        handle.Dispose();
        throw new Win32Exception(error);
    }
}
'@
    }
    $ancestors = [Collections.Generic.Stack[string]]::new()
    for ($next = $Path; $next; $next = [IO.Path]::GetDirectoryName($next)) { $ancestors.Push($next) }
    $pins = [Collections.Generic.List[IDisposable]]::new()
    try {
        while ($ancestors.Count) {
            $next = $ancestors.Pop()
            $pins.Add([NaruProfileDirectoryPin]::Open($next))
            if (!((Get-OrdinaryAttributes $next) -band [IO.FileAttributes]::Directory)) { throw 'Expected a legacy profile directory.' }
        }
        return ,$pins
    } catch {
        foreach ($pin in $pins) { $pin.Dispose() }
        throw
    }
}

function Set-ProfileSelection([string]$Path,[string]$Kind) {
    $temporary = Join-Path $toolDir ('.ntfs-profile-marker-' + [guid]::NewGuid().ToString('N'))
    $marker = [IO.File]::Open($temporary,'CreateNew','Write','None')
    try {
        try {
            if ($Kind -eq 'Protected') {
                $bytes = [Text.Encoding]::ASCII.GetBytes($naruProtectedProfileMarker)
                $marker.Write($bytes,0,$bytes.Length)
            }
            $marker.Flush($true)
        } finally { $marker.Dispose() }
        if ([IO.File]::Exists($Path)) { [IO.File]::Replace($temporary,$Path,[NullString]::Value) }
        else { [IO.File]::Move($temporary,$Path) }
    } finally { [IO.File]::Delete($temporary) }
}
function Get-ProfileEntries([string]$Folder,[switch]$Private) {
    [void](Get-OrdinaryAttributes $Folder)
    if ($Private) { Assert-NaruPrivateDevelopmentEntry $Folder $true }
    $todo = [Collections.Generic.Stack[string]]::new()
    $todo.Push($Folder)
    while ($todo.Count) {
        foreach ($entry in [IO.Directory]::EnumerateFileSystemEntries($todo.Pop())) {
            $isDir = ((Get-OrdinaryAttributes $entry) -band [IO.FileAttributes]::Directory) -ne 0
            if ($Private) { Assert-NaruPrivateDevelopmentEntry $entry $isDir }
            [pscustomobject]@{ Name=$entry.Substring($Folder.Length+1); Directory=$isDir }
            if ($isDir) { $todo.Push($entry) }
        }
    }
}
function Copy-Profile([string]$Source,[string]$Target,[switch]$PrivateSource) {
    $entries = @(Get-ProfileEntries $Source -Private:$PrivateSource)
    if ([IO.Directory]::Exists($Target)) {
        $sourceTypes = [Collections.Generic.Dictionary[string,bool]]::new([StringComparer]::OrdinalIgnoreCase)
        foreach ($entry in $entries) { $sourceTypes.Add($entry.Name,$entry.Directory) }
        foreach ($entry in Get-ProfileEntries $Target -Private) {
            if (!$sourceTypes.ContainsKey($entry.Name) -or $sourceTypes[$entry.Name] -ne $entry.Directory) {
                # Keep a staged copy that no longer matches the source tree.
                [IO.Directory]::Move($Target,($Target + '.retained-' + [guid]::NewGuid().ToString('N')))
                break
            }
        }
    }
    [void][IO.Directory]::CreateDirectory($Target)
    Assert-NaruPrivateDevelopmentEntry $Target $true
    foreach ($entry in $entries) {
        $from = Join-Path $Source $entry.Name
        $to = Join-Path $Target $entry.Name
        if ($entry.Directory) { [void][IO.Directory]::CreateDirectory($to); continue }
        $replace = [IO.File]::Exists($to)
        if ($replace -and (Get-FileHash -LiteralPath $from).Hash -ceq (Get-FileHash -LiteralPath $to).Hash) { continue }
        # Complete and flush each temporary file before publishing it in the staging tree.
        $scratch = Join-Path $destination ('.incoming-file-' + [guid]::NewGuid().ToString('N'))
        $created = $false
        try {
            $reader = [IO.File]::Open($from,'Open','Read','Read')
            try {
                $writer = [IO.File]::Open($scratch,'CreateNew','Write','None')
                $created = $true
                try { $reader.CopyTo($writer); $writer.Flush($true) } finally { $writer.Dispose() }
                [IO.File]::SetLastWriteTimeUtc($scratch,[IO.File]::GetLastWriteTimeUtc($from))
            } finally { $reader.Dispose() }
            if ($replace) { [IO.File]::Replace($scratch,$to,[NullString]::Value) }
            else { [IO.File]::Move($scratch,$to) }
        } finally {
            if ($created) { [IO.File]::Delete($scratch) }
        }
    }
}
function Test-ProfileCopy([string]$Source,[string]$Target,[switch]$PrivateSource) {
    $entries = @(Get-ProfileEntries $Source -Private:$PrivateSource)
    if ($entries.Count -ne @(Get-ProfileEntries $Target -Private).Count) { throw 'Profile entry counts differ.' }
    $count = 0; [long]$size = 0
    foreach ($entry in $entries) {
        $to = Join-Path $Target $entry.Name
        if ($entry.Directory) {
            if (![IO.Directory]::Exists($to)) { throw 'Missing profile directory.' }
            continue
        }
        $from = Join-Path $Source $entry.Name
        if (![IO.File]::Exists($to) -or (Get-FileHash -LiteralPath $from).Hash -cne (Get-FileHash -LiteralPath $to).Hash) {
            throw 'Profile copy hash verification failed. The active location was preserved.'
        }
        $count++; $size += ([IO.FileInfo]::new($to)).Length
    }
    [pscustomobject]@{Profile=[IO.Path]::GetFileName($Source); Files=$count; Bytes=$size}
}
Assert-OrdinaryPath $toolDir
[void][IO.Directory]::CreateDirectory($toolDir)
$switchLock = Open-NaruDevelopmentProfileGate $toolDir -Exclusive
$dataLock = $null
$sourceLock = $null
$sourcePins = @()
try {
    # A previous version left a transient marker behind after interruption.
    if (Test-Path -LiteralPath $pending) {
        [void](Get-OrdinaryAttributes $pending)
        $oldLock = [IO.File]::Open($pending,'Open','ReadWrite','None')
        $oldLock.Dispose()
        [IO.File]::Delete($pending)
    }
    $current = Get-NaruDevelopmentSelection $flag
    $saved = Get-NaruDevelopmentSelection $retained
    if ($current -ne 'Checkout' -and $saved -ne 'Checkout') { throw 'Conflicting profile selection markers.' }
    if (!$Restore -and ($current -eq 'Protected' -or ($current -eq 'Local' -and !$Protected))) {
        'NTFS profiles already active.'
        return
    }
    Assert-BrowsersClosed
    if ($Restore) {
        foreach ($name in $profiles) {
            $source = Join-Path $checkout $name
            if (![IO.Directory]::Exists($source)) { throw 'An expected checkout profile is missing.' }
            [void](Get-OrdinaryAttributes $source)
        }
        if ($current -ne 'Checkout') { [IO.File]::Move($flag,$retained) }
        'Checkout profiles active. NTFS copies retained.'
        return
    }

    $reuseRetained = $saved -ne 'Checkout' -and (!$Protected -or $saved -eq 'Protected')
    $targetKind = 'Local'
    if ($reuseRetained) {
        $targetKind = $saved
    } elseif ($Protected) {
        $targetKind = 'Protected'
    } else {
        $localAppFolder = [IO.Path]::GetDirectoryName($legacyDestination)
        $localParent = [IO.Path]::GetDirectoryName($localAppFolder)
        try {
            Assert-SafeNaruStorageAncestors $localParent $naruStorageAncestors
            if ([IO.Directory]::Exists($localAppFolder)) {
                Assert-SafeNaruStorageAncestors $localAppFolder $naruStorageAncestors
            }
        } catch {
            $targetKind = 'Protected'
            Write-Verbose "Using protected ProgramData because LocalAppData cannot be verified. $_"
        }
    }

    $destination = if ($targetKind -eq 'Protected') { $protectedDestination } else { $legacyDestination }
    $privateSource = $current -eq 'Local'
    $sourceRoot = if ($privateSource) { $legacyDestination } else { $checkout }
    Assert-Disjoint $checkout $destination
    Assert-Disjoint $sourceRoot $destination
    Assert-OrdinaryPath $destination
    $volume = [IO.DriveInfo]::new([IO.Path]::GetPathRoot($destination))
    if ($volume.DriveType -ne 'Fixed' -or $volume.DriveFormat -ne 'NTFS') { throw 'Destination must be on a fixed local NTFS volume.' }

    if ($privateSource) {
        $sourcePins = Open-LegacySourcePins $sourceRoot
        Assert-NaruPrivateDevelopmentEntry $sourceRoot $true -Root
        $legacyGate = Join-Path $sourceRoot 'ntfs-profiles.lock'
        if ([IO.File]::Exists($legacyGate)) {
            [void](Get-OrdinaryAttributes $legacyGate)
            $sourceLock = [IO.File]::Open($legacyGate,'Open','Read','None')
        }
    }
    if (!$reuseRetained) {
        $appFolder = [IO.Path]::GetDirectoryName($destination)
        if ($targetKind -eq 'Protected') {
            Assert-SafeNaruStorageAncestors ([IO.Path]::GetDirectoryName($appFolder)) $naruStorageAncestors
            New-PrivateProfileDirectory $appFolder
        } elseif (![IO.Directory]::Exists($appFolder)) {
            New-PrivateProfileDirectory $appFolder
        }
        New-PrivateProfileDirectory $destination
    }
    if ($targetKind -eq 'Protected') { Assert-NaruProtectedDevelopmentRoot $destination }
    else { Assert-NaruPrivateDevelopmentEntry $destination $true -Root }
    $dataLock = Open-NaruDevelopmentProfileGate $destination -Exclusive
    $promotions = @{}
    foreach ($name in $profiles) {
        $source = Join-Path $sourceRoot $name
        $target = Join-Path $destination $name
        if ($reuseRetained) {
            if (![IO.Directory]::Exists($target)) { throw 'A retained NTFS profile is missing.' }
            $null = Get-ProfileEntries $target -Private
            continue
        }
        if (![IO.Directory]::Exists($source)) { throw 'An expected source profile is missing.' }
        if (![IO.Directory]::Exists($target)) {
            $stage = Join-Path $destination ($name + '.incoming')
            Copy-Profile $source $stage -PrivateSource:$privateSource
            Test-ProfileCopy $source $stage -PrivateSource:$privateSource
            $promotions[$stage] = $target
        } else {
            Test-ProfileCopy $source $target -PrivateSource:$privateSource
        }
    }
    Assert-BrowsersClosed
    if ($reuseRetained) {
        [IO.File]::Move($retained,$flag)
        'Retained NTFS profiles active. Checkout copies retained.'
    } else {
        foreach ($stage in $promotions.Keys) { [IO.Directory]::Move($stage,$promotions[$stage]) }
        if ($saved -ne 'Checkout') {
            Set-ProfileSelection $retained $targetKind
            [IO.File]::Move($retained,$flag)
        } else { Set-ProfileSelection $flag $targetKind }
    }
} finally {
    if ($dataLock) { $dataLock.Dispose() }
    if ($sourceLock) { $sourceLock.Dispose() }
    foreach ($pin in $sourcePins) { $pin.Dispose() }
    $switchLock.Dispose()
}
