[CmdletBinding()]
param(
    [ValidateSet('profile-cef','profile-preview')][string]$Launch,
    [switch]$ResolveProtectedRoot
)
. (Join-Path $PSScriptRoot 'StoragePermissions.ps1')

$naruProfileUser = [Security.Principal.WindowsIdentity]::GetCurrent().User
$naruProfileSystem = [Security.Principal.SecurityIdentifier]::new('S-1-5-18')
$naruProfileOwners = @($naruProfileUser.Value,$naruProfileSystem.Value)
$naruStorageAncestors = $naruProfileOwners + @('S-1-5-32-544')
$naruProtectedProfileMarker = 'programdata-v1'

function Get-NaruDevelopmentDataRoot {
    $local = [Environment]::GetFolderPath('LocalApplicationData')
    if (!$local -or ![IO.Path]::IsPathRooted($local)) { throw 'Local Application Data is unavailable.' }
    Join-Path $local 'NaruBrowserDevelopment\workspace-data'
}

function Get-NaruProtectedDevelopmentDataRoot {
    $common = [Environment]::GetFolderPath('CommonApplicationData')
    if ($common -notmatch '^[A-Za-z]:\\') { throw 'A local ProgramData directory is required.' }
    $key = Get-NaruStorageKey $naruProfileUser.Value
    Join-Path $common "NaruBrowserDevelopment-$key\workspace-data"
}

function Assert-NaruPrivateDevelopmentEntry([string]$Path,[bool]$Directory,[switch]$Root) {
    $acl = Get-NaruStorageAcl $Path -Directory:$Directory
    if ($acl.GetOwner([Security.Principal.SecurityIdentifier]).Value -ne $naruProfileUser.Value) { throw 'Unexpected NTFS profile owner.' }
    if ($Root -and !$acl.AreAccessRulesProtected) { throw 'The NTFS profile root inherits permissions.' }
    $rules = @($acl.GetAccessRules($true,$true,[Security.Principal.SecurityIdentifier]))
    $rights = [Security.AccessControl.FileSystemRights]::FullControl
    $inherit = [Security.AccessControl.InheritanceFlags]::ContainerInherit -bor [Security.AccessControl.InheritanceFlags]::ObjectInherit
    $valid = @($rules | Where-Object {
        $_.IdentityReference.Value -in $naruProfileOwners -and $_.AccessControlType -eq 'Allow' -and
        ($_.FileSystemRights -band $rights) -eq $rights -and $_.PropagationFlags -eq 'None' -and
        (!$Directory -or ($_.InheritanceFlags -band $inherit) -eq $inherit)
    })
    if ($rules.Count -ne $valid.Count -or @($valid | Select-Object -ExpandProperty IdentityReference -Unique).Count -ne $naruProfileOwners.Count) {
        throw 'The NTFS profile permissions must grant only the current user and SYSTEM full access.'
    }
}

function Assert-NaruProtectedDevelopmentRoot([string]$Path) {
    $appFolder = [IO.Path]::GetDirectoryName($Path)
    Assert-SafeNaruStorageAncestors ([IO.Path]::GetDirectoryName($appFolder)) $naruStorageAncestors
    Assert-NaruPrivateDevelopmentEntry $appFolder $true -Root
    Assert-NaruPrivateDevelopmentEntry $Path $true -Root
}

function Get-NaruDevelopmentSelection([string]$Path) {
    try { $attributes = [IO.File]::GetAttributes($Path) }
    catch [IO.FileNotFoundException] { return 'Checkout' }
    catch [IO.DirectoryNotFoundException] { return 'Checkout' }
    if ($attributes -band ([IO.FileAttributes]::Directory -bor [IO.FileAttributes]::ReparsePoint)) {
        throw 'Unexpected profile selection marker.'
    }
    $length = ([IO.FileInfo]::new($Path)).Length
    if ($length -eq 0) { return 'Local' }
    if ($length -eq $naruProtectedProfileMarker.Length -and [IO.File]::ReadAllText($Path) -ceq $naruProtectedProfileMarker) {
        return 'Protected'
    }
    throw 'Unknown profile selection marker.'
}

function Open-NaruDevelopmentProfileGate([string]$Folder,[switch]$Exclusive) {
    $path = Join-Path $Folder 'ntfs-profiles.lock'
    if ($Exclusive) { return [IO.File]::Open($path,'OpenOrCreate','ReadWrite','None') }
    [IO.File]::Open($path,'OpenOrCreate','Read','Read')
}

function Select-NaruDevelopmentProfile([string]$Checkout,[string]$Name) {
    $tools = Join-Path $Checkout '.tools'
    [void][IO.Directory]::CreateDirectory($tools)
    $checkoutGate = Open-NaruDevelopmentProfileGate $tools
    $dataGate = $null
    try {
        if (Test-Path -LiteralPath (Join-Path $tools 'ntfs-profiles-switching')) { throw 'Profile migration is in progress.' }
        $data = $Checkout
        $kind = Get-NaruDevelopmentSelection (Join-Path $tools 'ntfs-profiles-v1')
        if ($kind -ne 'Checkout') {
            if ($kind -eq 'Protected') {
                $data = Get-NaruProtectedDevelopmentDataRoot
                Assert-NaruProtectedDevelopmentRoot $data
            } else { $data = Get-NaruDevelopmentDataRoot }
            $dataGate = Open-NaruDevelopmentProfileGate $data
            foreach ($profile in @('profile','profile-cef','profile-preview')) {
                $profilePath = Join-Path $data $profile
                if (![IO.Directory]::Exists($profilePath)) { throw 'A migrated development profile is missing.' }
                if ($kind -eq 'Protected') { Assert-NaruPrivateDevelopmentEntry $profilePath $true }
            }
        }
        [pscustomobject]@{ Data=$data; Profile=(Join-Path $data $Name); CheckoutGate=$checkoutGate; DataGate=$dataGate }
    } catch {
        if ($dataGate) { $dataGate.Dispose() }
        $checkoutGate.Dispose()
        throw
    }
}

function Close-NaruDevelopmentProfileSelection($Selection) {
    if ($Selection.DataGate) { $Selection.DataGate.Dispose() }
    $Selection.CheckoutGate.Dispose()
}

if ($ResolveProtectedRoot) {
    $ErrorActionPreference = 'Stop'
    $data = Get-NaruProtectedDevelopmentDataRoot
    Assert-NaruProtectedDevelopmentRoot $data
    foreach ($profile in @('profile','profile-cef','profile-preview')) {
        Assert-NaruPrivateDevelopmentEntry (Join-Path $data $profile) $true
    }
    [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
    [Console]::WriteLine($data)
}

if ($Launch) {
    $ErrorActionPreference = 'Stop'
    $checkout = Split-Path -Parent $PSScriptRoot
    $selection = Select-NaruDevelopmentProfile $checkout $Launch
    try {
        $bundleName = if ($Launch -eq 'profile-preview') { 'naru-preview' } else { 'naru' }
        $bundle = Join-Path $checkout "app\$bundleName"
        $binary = Join-Path $bundle 'naru-cef.exe'
        $temp = Join-Path $checkout '.tools\temp'
        [void][IO.Directory]::CreateDirectory($temp)
        $env:TEMP = $temp
        $env:TMP = $temp
        $arguments = '"--profile=' + $selection.Profile + '"'
        $classicProfile = Join-Path $selection.Data 'profile'
        if ($Launch -eq 'profile-cef' -and [IO.File]::Exists((Join-Path $classicProfile 'session.json'))) {
            $arguments += ' "--naru-import-from=' + $classicProfile + '"'
        }
        $workingDirectory = if ($Launch -eq 'profile-cef') { $bundle } else { (Get-Location).ProviderPath }
        Start-Process -FilePath $binary -WorkingDirectory $workingDirectory -ArgumentList $arguments
    } finally {
        Close-NaruDevelopmentProfileSelection $selection
    }
}
