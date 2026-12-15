# Builds the per-user, double-click Windows x64 installer (MSI) for Naru Browser from a CEF bundle folder.
# Developer-side tool. The resulting .msi needs only msiexec on the end user's PC: no PowerShell, no
# administrator rights, no custom actions, no network. Payload is compressed with the built-in makecab.exe
# and embedded in the MSI.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Source,
    [Parameter(Mandatory)][string]$Version,
    [Parameter(Mandatory)][string]$Output,
    [ValidatePattern('^[A-Za-z0-9][A-Za-z0-9 ._-]{0,59}$')][string]$ProductName = 'Naru Browser',
    [ValidatePattern('^[A-Za-z0-9][A-Za-z0-9 ._-]{0,59}$')][string]$Manufacturer = 'Naru',
    [string]$Icon
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot '..\beta\BetaPackage.ps1')
. (Join-Path $PSScriptRoot 'NaruMsi.ps1')

$sourcePath = (Get-LocalBetaPath $Source).TrimEnd('\')
$msiPath = Get-LocalBetaPath $Output
$release = ConvertTo-NaruMsiVersion $Version
if (!(Test-Path -LiteralPath $sourcePath -PathType Container)) { throw 'The release bundle directory is missing.' }
if ([IO.Path]::GetExtension($msiPath) -ine '.msi') { throw 'The installer output must have a .msi extension.' }
$sourcePrefix = $sourcePath + '\'
if ($msiPath.StartsWith($sourcePrefix, [StringComparison]::OrdinalIgnoreCase)) { throw 'Write the installer outside the bundle directory.' }
if ((Test-Path -LiteralPath $msiPath) -or (Test-Path -LiteralPath "$msiPath.sha256")) { throw 'The installer output already exists.' }
$arpIconOverride = $null
if ($Icon) {
    $arpIconOverride = Get-LocalBetaPath $Icon
    if ([IO.Path]::GetExtension($arpIconOverride) -ine '.ico' -or !(Test-Path -LiteralPath $arpIconOverride -PathType Leaf) -or (Get-Item -LiteralPath $arpIconOverride).Length -gt 1MB) {
        throw 'The -Icon file must be an existing .ico file of at most 1 MB.'
    }
}

# Collect and validate the payload. Same exclusions and path rules as the beta ZIP package.
$payload = [Collections.Generic.List[object]]::new()
$seen = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
foreach ($file in Get-BetaFiles $sourcePath | Where-Object { $_.Extension -ine '.pdb' }) {
    $relative = $file.FullName.Substring($sourcePrefix.Length).Replace('\', '/')
    Assert-BetaRelativePath $relative
    if ($relative.Length -gt 160) { throw "Bundle path is too long for a per-user install: $relative" }
    if (!$seen.Add($relative)) { throw "Duplicate bundle path (case-insensitive): $relative" }
    if ($file.Length -gt [int]::MaxValue) { throw "Bundle file is too large for an MSI: $relative" }
    $payload.Add([pscustomobject]@{
        Relative = $relative
        Path     = $file.FullName
        Bytes    = [int]$file.Length
        Sha256   = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash
        Key      = 'f_' + (Get-NaruKeyHash "file:$relative")
    })
}
foreach ($name in @($script:BetaRequiredFiles) + $script:NaruMsiRequiredFiles) {
    if (!$seen.Contains($name)) { throw "The bundle is missing $name" }
}
$payload = @($payload | Sort-Object -Property @{ Expression = { $_.Relative.ToLowerInvariant() } })
$launcher = $payload | Where-Object { $_.Relative -ieq 'naru-cef.exe' }
$opener = $payload | Where-Object { $_.Relative -ieq 'naru-open.exe' }
$productIcon = $payload | Where-Object { $_.Relative -ieq 'naru.ico' }
$arpIcon = if ($arpIconOverride -or $productIcon) { 'NaruIcon.ico' }
$shortcutIcon = if ($productIcon) {
    if ($arpIconOverride) { 'NaruShortcut.ico' } else { $arpIcon }
}
$shortcutIconIndex = if ($shortcutIcon) { 0 }

$outputDir = [IO.Path]::GetDirectoryName($msiPath)
[IO.Directory]::CreateDirectory($outputDir) | Out-Null
$work = Join-Path $outputDir ".naru-msi-$([guid]::NewGuid().ToString('N'))"
$pending = "$msiPath.$([guid]::NewGuid().ToString('N')).tmp"
$pendingHash = "$pending.sha256"
[IO.Directory]::CreateDirectory((Join-Path $work 'files')) | Out-Null
try {
    # Stage every file under its ASCII File key, verifying it did not change since it was hashed.
    $ddf = [Text.StringBuilder]::new()
    foreach ($line in '.OPTION EXPLICIT', '.Set CabinetNameTemplate=naru.cab', '.Set DiskDirectoryTemplate=.',
        '.Set MaxDiskSize=0', '.Set CabinetFileCountThreshold=0', '.Set FolderFileCountThreshold=0',
        '.Set FolderSizeThreshold=0', '.Set MaxCabinetSize=0', '.Set Cabinet=on', '.Set Compress=on',
        '.Set CompressionType=LZX', '.Set CompressionMemory=21', '.Set UniqueFiles=on',
        '.Set RptFileName=nul', '.Set InfFileName=nul', '.Set SourceDir=files') {
        [void]$ddf.AppendLine($line)
    }
    foreach ($item in $payload) {
        $staged = Join-Path $work "files\$($item.Key)"
        [IO.File]::Copy($item.Path, $staged, $false)
        if ((Get-FileHash -LiteralPath $staged -Algorithm SHA256).Hash -ne $item.Sha256) { throw "The bundle changed while packaging: $($item.Relative)" }
        $item | Add-Member -NotePropertyName Staged -NotePropertyValue $staged
        [void]$ddf.AppendLine("$($item.Key) $($item.Key)")
    }
    [IO.File]::WriteAllText((Join-Path $work 'naru.ddf'), $ddf.ToString(), [Text.Encoding]::ASCII)
    $makecab = [Diagnostics.ProcessStartInfo]::new((Join-Path ([Environment]::SystemDirectory) 'makecab.exe'), '/F naru.ddf')
    $makecab.WorkingDirectory = $work
    $makecab.UseShellExecute = $false
    $makecab.CreateNoWindow = $true
    $makecab.RedirectStandardOutput = $true
    $process = [Diagnostics.Process]::Start($makecab)
    $makecabLog = $process.StandardOutput.ReadToEnd()
    $process.WaitForExit()
    $cab = Join-Path $work 'naru.cab'
    if ($process.ExitCode -ne 0 -or !(Test-Path -LiteralPath $cab -PathType Leaf)) { throw "makecab failed ($($process.ExitCode)): $makecabLog" }

    # Windows Installer database. Code page 65001 keeps Unicode bundle names intact.
    [IO.File]::WriteAllText((Join-Path $work 'codepage.idt'), "`r`n`r`n65001`t_ForceCodepage`r`n", [Text.Encoding]::ASCII)
    $productCode = [guid]::NewGuid().ToString('B').ToUpperInvariant()
    $packageCode = [guid]::NewGuid().ToString('B').ToUpperInvariant()
    $productTitle = if ($release.Channel -eq 'beta') { "$ProductName Beta" } else { $ProductName }
    $db = [NaruMsiDatabase]::Create($pending)
    try {
        $db.Import($work, 'codepage.idt')
        foreach ($table in $script:NaruMsiSchema.Keys) {
            if ($table -eq 'Icon' -and !$arpIcon) { continue }
            New-NaruMsiTable $db $table
        }
        $properties = [ordered]@{
            ProductCode            = $productCode
            ProductName            = $productTitle
            ProductVersion         = $release.ProductVersion
            ProductLanguage        = '1042'
            Manufacturer           = $Manufacturer
            UpgradeCode            = $script:NaruUpgradeCode
            ARPCOMMENTS            = "$productTitle $($release.Release) (Windows x64)"
            ARPNOMODIFY            = '1'
            LIMITUI                = '1'
            DISABLEADVTSHORTCUTS   = '1'
            SecureCustomProperties = 'NEWERFOUND;OLDERFOUND'
            NARURELEASE            = $release.Release
        }
        if ($release.Channel -eq 'stable') { $properties.SecureCustomProperties += ';LEGACYBETASHORTCUT' }
        if ($arpIcon) { $properties['ARPPRODUCTICON'] = $arpIcon }
        foreach ($entry in $properties.GetEnumerator()) { Add-NaruMsiRow $db 'Property' @($entry.Key, $entry.Value) }

        # Directories: %LOCALAPPDATA%\Programs\NaruBrowser\... and the user's Start menu.
        Add-NaruMsiRow $db 'Directory' @('TARGETDIR', $null, 'SourceDir')
        Add-NaruMsiRow $db 'Directory' @('LocalAppDataFolder', 'TARGETDIR', 'LocalApp')
        Add-NaruMsiRow $db 'Directory' @('NaruProgramsDir', 'LocalAppDataFolder', 'Programs')
        Add-NaruMsiRow $db 'Directory' @('INSTALLDIR', 'NaruProgramsDir', "NARUBR~1|$script:NaruInstallFolderName")
        Add-NaruMsiRow $db 'Directory' @('ProgramMenuFolder', 'TARGETDIR', 'PMenu')
        $dirKeys = @{ '' = 'INSTALLDIR' }
        $shortNames = @{}
        function Get-ShortName([string]$Parent, [string]$Prefix) {
            $shortNames[$Parent] = 1 + [int]$shortNames[$Parent]
            return $Prefix + $shortNames[$Parent].ToString('D7')
        }
        function Get-DirectoryKey([string]$Relative) {
            if ($dirKeys.ContainsKey($Relative)) { return $dirKeys[$Relative] }
            $slash = $Relative.LastIndexOf('/')
            $parentRelative = if ($slash -lt 0) { '' } else { $Relative.Substring(0, $slash) }
            $parent = Get-DirectoryKey $parentRelative
            $key = 'd_' + (Get-NaruKeyHash "dir:$Relative")
            Add-NaruMsiRow $db 'Directory' @($key, $parent, "$(Get-ShortName $parent 'D')|$($Relative.Substring($slash + 1))")
            $dirKeys[$Relative] = $key
            return $key
        }

        Add-NaruMsiRow $db 'Feature' @('Main', $null, $productTitle, $null, 0, 1, 'INSTALLDIR', 24)
        # This unregistered component runs only while replacing an installed product.
        Add-NaruMsiRow $db 'Component' @('c_replace', $null, 'INSTALLDIR', 256, 'OLDERFOUND AND NOT Installed', $null)
        Add-NaruMsiRow $db 'FeatureComponents' @('Main', 'c_replace')
        $sequence = 0
        foreach ($item in $payload) {
            $slash = $item.Relative.LastIndexOf('/')
            $directory = Get-DirectoryKey $(if ($slash -lt 0) { '' } else { $item.Relative.Substring(0, $slash) })
            $component = 'c_' + $item.Key.Substring(2)
            $sequence++
            $fileVersion = [NaruMsiDatabase]::GetFileVersion($item.Staged)
            if (!$fileVersion) {
                $fileVersion = @($null, $null)
                $msiHash = [NaruMsiDatabase]::GetFileHash($item.Staged)
                # MSI reserves INT_MIN for NULL. Leave the optional hash out in that rare case.
                if ([int]::MinValue -notin $msiHash) {
                    Add-NaruMsiRow $db 'MsiFileHash' (@($item.Key, 0) + $msiHash)
                }
            }
            $componentGuid = Get-NaruStableGuid "component:file:$($item.Relative.ToLowerInvariant())"
            Add-NaruMsiRow $db 'Component' @($component, $componentGuid, $directory, 256, $null, $item.Key)
            Add-NaruMsiRow $db 'FeatureComponents' @('Main', $component)
            $filename = "$(Get-ShortName $directory 'F')|$($item.Relative.Substring($slash + 1))"
            # Vacate only names owned by the installed generation, while rollback and its product registration remain active.
            $oldProperty = 'NARUPREV_' + $item.Key.Substring(2).ToUpperInvariant()
            Add-NaruMsiRow $db 'AppSearch' @($oldProperty, $item.Key)
            Add-NaruMsiRow $db 'CompLocator' @($item.Key, $componentGuid, 1)
            # AppSearch supplies the old key file's parent when Signature has no matching row.
            Add-NaruMsiRow $db 'LaunchCondition' @("NOT $oldProperty", 'Installer file lookup properties cannot be supplied on the command line.')
            Add-NaruMsiRow $db 'RemoveFile' @(('replace_' + $item.Key), 'c_replace', $filename, $oldProperty, 1)
            Add-NaruMsiRow $db 'File' @($item.Key, $component, $filename,
                $item.Bytes, $fileVersion[0], $fileVersion[1], 512, $sequence)
        }

        # Per-user anchor component: HKCU key path, Start menu shortcut and folder cleanup on uninstall.
        Add-NaruMsiRow $db 'Component' @('c_main', (Get-NaruStableGuid 'component:main'), 'INSTALLDIR', 260, $null, 'r_installdir')
        Add-NaruMsiRow $db 'FeatureComponents' @('Main', 'c_main')
        Add-NaruMsiRow $db 'Registry' @('r_key', 1, 'Software\NaruBrowser\Installer', '-', $null, 'c_main')
        Add-NaruMsiRow $db 'Registry' @('r_installdir', 1, 'Software\NaruBrowser\Installer', 'InstallDir', '[INSTALLDIR]', 'c_main')
        $shortcutComponent = 'c_shortcut_' + $release.Channel
        Add-NaruMsiRow $db 'Component' @($shortcutComponent, (Get-NaruStableGuid "component:shortcut:$($productTitle.ToLowerInvariant())"), 'ProgramMenuFolder', 260, $null, 'r_shortcut')
        Add-NaruMsiRow $db 'FeatureComponents' @('Main', $shortcutComponent)
        Add-NaruMsiRow $db 'Registry' @('r_shortcut', 1, 'Software\NaruBrowser\Installer\Shortcuts', $productTitle, '1', $shortcutComponent)
        Add-NaruMsiRow $db 'Shortcut' @('s_naru', 'ProgramMenuFolder', "NARUBR~1|$productTitle", $shortcutComponent, "[#$($launcher.Key)]",
            $script:NaruProfileArgument, $productTitle, $null, $shortcutIcon, $shortcutIconIndex, $null, 'INSTALLDIR')
        foreach ($key in $dirKeys.Values) { Add-NaruMsiRow $db 'RemoveFile' @("rf_$key", 'c_main', $null, $key, 2) }

        # Windows Default Apps candidate registration (per-user). Plain Registry rows on purpose: the ProgId and
        # Extension tables would also write the shared HKCU\Software\Classes\.htm/.html/.pdf/.mht/.mhtml keys. Nothing here writes
        # UserChoice or a policy, so Naru only becomes the default when the user picks it in Settings. External
        # links reach naru-open.exe, which hands one checked http(s) address or local .htm/.html/.pdf/.mht/.mhtml file to
        # naru-cef.exe with the default profile. Uninstall removes the Naru-owned keys and the one value.
        Add-NaruMsiRow $db 'Feature' @('DefaultApps', 'Main', 'Windows Default Apps registration', $null, 0, 1, 'INSTALLDIR', 8)
        Add-NaruMsiRow $db 'Component' @('c_defaultapps', (Get-NaruStableGuid 'component:defaultapps'), 'INSTALLDIR', 260, $null, 'r_da_registered')
        Add-NaruMsiRow $db 'FeatureComponents' @('DefaultApps', 'c_defaultapps')
        $iconFile = if ($productIcon) { $productIcon } else { $launcher }
        $registeredIcon = "[#$($iconFile.Key)],0"
        $openCommand = "`"[#$($opener.Key)]`" `"%1`""
        $client = $script:NaruClientKey
        $capabilities = $script:NaruCapabilitiesKey
        $defaultApps = [Collections.Generic.List[object]]::new()
        $defaultApps.Add(@('r_da_client_key', $client, '-', $null))
        $defaultApps.Add(@('r_da_client', $client, $null, $productTitle))
        $defaultApps.Add(@('r_da_client_icon', "$client\DefaultIcon", $null, $registeredIcon))
        $defaultApps.Add(@('r_da_client_open', "$client\shell\open\command", $null, "`"[#$($launcher.Key)]`" $script:NaruProfileArgument"))
        $defaultApps.Add(@('r_da_cap_name', $capabilities, 'ApplicationName', $productTitle))
        $defaultApps.Add(@('r_da_cap_desc', $capabilities, 'ApplicationDescription', "$productTitle web browser"))
        $defaultApps.Add(@('r_da_cap_icon', $capabilities, 'ApplicationIcon', $registeredIcon))
        $defaultApps.Add(@('r_da_cap_start', "$capabilities\StartMenu", 'StartMenuInternet', $script:NaruRegisteredAppName))
        $defaultApps.Add(@('r_da_url_http', "$capabilities\URLAssociations", 'http', $script:NaruUrlProgId))
        $defaultApps.Add(@('r_da_url_https', "$capabilities\URLAssociations", 'https', $script:NaruUrlProgId))
        $defaultApps.Add(@('r_da_file_htm', "$capabilities\FileAssociations", '.htm', $script:NaruHtmlProgId))
        $defaultApps.Add(@('r_da_file_html', "$capabilities\FileAssociations", '.html', $script:NaruHtmlProgId))
        $defaultApps.Add(@('r_da_file_pdf', "$capabilities\FileAssociations", '.pdf', $script:NaruPdfProgId))
        $defaultApps.Add(@('r_da_file_mht', "$capabilities\FileAssociations", '.mht', $script:NaruWebArchiveProgId))
        $defaultApps.Add(@('r_da_file_mhtml', "$capabilities\FileAssociations", '.mhtml', $script:NaruWebArchiveProgId))
        $defaultApps.Add(@('r_da_registered', 'Software\RegisteredApplications', $script:NaruRegisteredAppName, $capabilities))
        foreach ($progId in @(@('url', $script:NaruUrlProgId, "$productTitle URL"), @('html', $script:NaruHtmlProgId, "$productTitle HTML Document"), @('pdf', $script:NaruPdfProgId, "$productTitle PDF Document"), @('webarchive', $script:NaruWebArchiveProgId, "$productTitle Web Archive"))) {
            $id = $progId[0]; $key = "Software\Classes\$($progId[1])"
            $defaultApps.Add(@("r_da_${id}_key", $key, '-', $null))
            $defaultApps.Add(@("r_da_$id", $key, $null, $progId[2]))
            $defaultApps.Add(@("r_da_${id}_icon", "$key\DefaultIcon", $null, $registeredIcon))
            $defaultApps.Add(@("r_da_${id}_appname", "$key\Application", 'ApplicationName', $productTitle))
            $defaultApps.Add(@("r_da_${id}_appicon", "$key\Application", 'ApplicationIcon', $registeredIcon))
            $defaultApps.Add(@("r_da_${id}_open", "$key\shell\open\command", $null, $openCommand))
        }
        foreach ($row in $defaultApps) { Add-NaruMsiRow $db 'Registry' @($row[0], 1, $row[1], $row[2], $row[3], 'c_defaultapps') }
        if ($arpIconOverride) {
            Add-NaruMsiRow $db 'Icon' @($arpIcon, [NaruMsiStreamFile]::new($arpIconOverride))
        }
        if ($productIcon) {
            Add-NaruMsiRow $db 'Icon' @($shortcutIcon, [NaruMsiStreamFile]::new($productIcon.Staged))
        }

        Add-NaruMsiRow $db 'Media' @(1, $sequence, $null, '#naru.cab', $null, $null)
        $db.Execute('INSERT INTO `_Streams` (`Name`,`Data`) VALUES (?,?)', @('naru.cab', [NaruMsiStreamFile]::new($cab)))

        # Major upgrades: remove any older or same-version build, refuse to downgrade.
        Add-NaruMsiRow $db 'Upgrade' @($script:NaruUpgradeCode, $null, $release.ProductVersion, $null, 512, $null, 'OLDERFOUND')
        Add-NaruMsiRow $db 'Upgrade' @($script:NaruUpgradeCode, $release.ProductVersion, $null, $null, 2, $null, 'NEWERFOUND')
        if ($release.Channel -eq 'stable') {
            # Beta packages through 83 shared their shortcut component with the InstallDir value.
            Add-NaruMsiRow $db 'Upgrade' @($script:NaruUpgradeCode, '0.8.400', '0.8.483', $null, 770, $null, 'LEGACYBETASHORTCUT')
            Add-NaruMsiRow $db 'Component' @('c_legacy_beta_link', $null, 'ProgramMenuFolder', 256, 'LEGACYBETASHORTCUT AND OLDERFOUND AND NOT Installed', $null)
            Add-NaruMsiRow $db 'FeatureComponents' @('Main', 'c_legacy_beta_link')
            Add-NaruMsiRow $db 'RemoveFile' @('rf_legacy_beta_link', 'c_legacy_beta_link', "NARUBR~1.LNK|$ProductName Beta.lnk", 'ProgramMenuFolder', 1)
        }
        Add-NaruMsiRow $db 'LaunchCondition' @('NOT NEWERFOUND OR Installed', 'A newer version of [ProductName] is already installed.')
        Add-NaruMsiRow $db 'LaunchCondition' @('NOT ALLUSERS', '[ProductName] installs for the current user only.')
        Add-NaruMsiRow $db 'LaunchCondition' @('VersionNT64', '[ProductName] requires 64-bit Windows.')

        $execute = [ordered]@{ FindRelatedProducts = 25; LaunchConditions = 100; AppSearch = 125; ValidateProductID = 700; CostInitialize = 800
            FileCost = 900; CostFinalize = 1000; MigrateFeatureStates = 1200; InstallValidate = 1400
            InstallInitialize = 1500; ProcessComponents = 1600; UnpublishFeatures = 1800; RemoveRegistryValues = 2600
            RemoveShortcuts = 3200; RemoveFiles = 3500; RemoveFolders = 3600; CreateFolders = 3700; InstallFiles = 4000
            CreateShortcuts = 4500; WriteRegistryValues = 5000; InstallExecute = 5800; RegisterUser = 6000; RegisterProduct = 6100
            PublishFeatures = 6300; PublishProduct = 6400; InstallFinalize = 6600; RemoveExistingProducts = 6700 }
        $ui = [ordered]@{ FindRelatedProducts = 25; LaunchConditions = 100; ValidateProductID = 700; CostInitialize = 800
            FileCost = 900; CostFinalize = 1000; MigrateFeatureStates = 1200; ExecuteAction = 1300 }
        $adminExecute = [ordered]@{ CostInitialize = 800; FileCost = 900; CostFinalize = 1000; InstallValidate = 1400
            InstallInitialize = 1500; InstallAdminPackage = 3900; InstallFiles = 4000; InstallFinalize = 6600 }
        $adminUi = [ordered]@{ CostInitialize = 800; FileCost = 900; CostFinalize = 1000; ExecuteAction = 1300 }
        foreach ($pair in @(@('InstallExecuteSequence', $execute), @('InstallUISequence', $ui), @('AdminExecuteSequence', $adminExecute), @('AdminUISequence', $adminUi))) {
            foreach ($action in $pair[1].GetEnumerator()) {
                $condition = if ($action.Key -eq 'AppSearch') { 'OLDERFOUND AND NOT Installed' } else { $null }
                Add-NaruMsiRow $db $pair[0] @($action.Key, $condition, $action.Value)
            }
        }

        $now = [DateTime]::UtcNow
        $db.WriteSummary(@(2, 'Installation Database', 3, $productTitle, 4, $Manufacturer, 5, 'Installer',
            6, "$productTitle $($release.Release) per-user installer", 7, 'x64;1042', 9, $packageCode,
            12, $now, 13, $now, 14, 200, 15, 10, 18, 'Naru MSI builder', 19, 2))
        $db.Commit()
    } finally { $db.Dispose() }

    # Re-open read-only and confirm the payload is complete before publishing.
    $check = [NaruMsiDatabase]::OpenReadOnly($pending)
    try {
        $files = @(Get-NaruMsiRows $check 'SELECT `File`, `FileSize` FROM `File`')
        $stream = @(Get-NaruMsiRows $check "SELECT ``Name``, ``Data`` FROM ``_Streams`` WHERE ``Name`` = 'naru.cab'")
        if ($files.Count -ne $payload.Count -or $stream.Count -ne 1 -or $stream[0].Data -ne (Get-Item -LiteralPath $cab).Length) {
            throw 'The written installer does not match the bundle.'
        }
    } finally { $check.Dispose() }

    [IO.File]::WriteAllText($pendingHash, (Get-FileHash -LiteralPath $pending -Algorithm SHA256).Hash.ToLowerInvariant() + [Environment]::NewLine)
    [IO.File]::Move($pendingHash, "$msiPath.sha256")
    try { [IO.File]::Move($pending, $msiPath) } catch {
        Remove-Item -LiteralPath "$msiPath.sha256" -Force
        throw
    }
} finally {
    foreach ($file in $pending, $pendingHash) {
        if ([IO.File]::Exists($file)) { [IO.File]::Delete($file) }
    }
    if (Test-Path -LiteralPath $work) {
        $null = @(Get-BetaFiles $work)
        Remove-Item -LiteralPath $work -Recurse -Force
    }
}
"Installer: $msiPath"
"Product: $productTitle $($release.Release) (MSI $($release.ProductVersion), $($payload.Count) files)"
"SHA-256: $msiPath.sha256"
