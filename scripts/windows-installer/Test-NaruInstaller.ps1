# Synthetic test of the MSI builder. Builds two installers from small mock bundles under .tools/temp,
# inspects their tables, and unpacks one with an administrative extraction (msiexec /a) into the same
# disposable folder. Never installs, uninstalls or registers anything for the current user and never
# runs a bundle executable.
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot '..\beta\BetaPackage.ps1')
. (Join-Path $PSScriptRoot 'NaruMsi.ps1')
$repo = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$tempRoot = Get-LocalBetaPath (Join-Path $repo '.tools\temp')
$korean = [string]::Concat([char]0xB098, [char]0xB8E8, ' ', [char]0xC2DC, [char]0xD5D8)   # "나루 시험"
$root = Join-Path $tempRoot "msi-fixture-$([guid]::NewGuid().ToString('N'))\$korean"
[IO.Directory]::CreateDirectory($root) | Out-Null
$builder = Join-Path $PSScriptRoot 'New-NaruInstaller.ps1'
$passed = $false

function Assert-MsiTest([bool]$Condition, [string]$Message) { if (!$Condition) { throw $Message } }
function Expect-MsiFailure([scriptblock]$Call, [string]$Message) {
    try { & $Call | Out-Null }
    catch {
        Assert-MsiTest ($_.Exception.Message -like "*$Message*") "Unexpected failure: $_"
        return
    }
    throw "Expected failure: $Message"
}
function New-MockBundle([string]$Folder, [hashtable]$Files) {
    foreach ($entry in $Files.GetEnumerator()) {
        $path = Join-Path $Folder ($entry.Key.Replace('/', '\'))
        [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($path)) | Out-Null
        [IO.File]::WriteAllText($path, $entry.Value, [Text.UTF8Encoding]::new($false))
    }
}
function Read-Msi([string]$Path) {
    $db = [NaruMsiDatabase]::OpenReadOnly($Path)
    try {
        $tables = @(Get-NaruMsiRows $db 'SELECT `Name` FROM `_Tables`' | ForEach-Object Name)
        $result = @{ Tables = $tables; Summary = @{} }
        foreach ($table in $tables) { $result[$table] = @(Get-NaruMsiRows $db "SELECT * FROM ``$table``") }
        $result['_Streams'] = @(Get-NaruMsiRows $db 'SELECT `Name`, `Data` FROM `_Streams`')
        foreach ($id in 7, 9, 14, 15) { $result.Summary[$id] = $db.ReadSummary($id) }
        $properties = @{}
        foreach ($row in $result['Property']) { $properties[$row.Property] = $row.Value }
        $result['Properties'] = $properties
        return $result
    } finally { $db.Dispose() }
}

try {
    # 1. Version mapping: ordering across prerelease stages and bases, and range checks.
    $ordered = '0.8.0-alpha.1', '0.8.0-beta', '0.8.0-beta.1', '0.8.0-beta.2', '0.8.0-rc.1', '0.8.0', '0.8.1-beta.1', '0.8.1', '0.9.0-beta.1', '1.0.0', '255.255.64'
    $mapped = @($ordered | ForEach-Object { [version](ConvertTo-NaruMsiVersion $_).ProductVersion })
    for ($i = 1; $i -lt $mapped.Count; $i++) { Assert-MsiTest ($mapped[$i] -gt $mapped[$i - 1]) "Version order broken at $($ordered[$i])" }
    Assert-MsiTest ((ConvertTo-NaruMsiVersion '0.8.0-beta.2').ProductVersion -eq '0.8.402') 'beta mapping'
    Assert-MsiTest ((ConvertTo-NaruMsiVersion '0.8.0').ProductVersion -eq '0.8.999') 'stable mapping'
    Assert-MsiTest ((ConvertTo-NaruMsiVersion '0.8.0').Channel -eq 'stable' -and (ConvertTo-NaruMsiVersion '0.8.0-rc.2').Channel -eq 'beta') 'channel mapping'
    foreach ($bad in '0.8', '0.8.0.1', '256.0.0', '0.8.65', '0.8.0-beta.299', '0.8.0-dev.1', '0.8.0-Beta.1', '01.8.0', 'v0.8.0') {
        Expect-MsiFailure { ConvertTo-NaruMsiVersion $bad } 'version'
    }
    Assert-MsiTest ((Get-NaruStableGuid 'component:main') -eq (Get-NaruStableGuid 'component:main')) 'stable GUID'
    Assert-MsiTest ((Get-NaruStableGuid 'component:main') -cmatch '^\{[0-9A-F]{8}-[0-9A-F]{4}-5[0-9A-F]{3}-[89AB][0-9A-F]{3}-[0-9A-F]{12}\}$') 'GUID v5 format'

    # 2. Mock bundles. The beta includes the product icon; the stable fixture models an older bundle.
    $unicodeFile = "extension/$([string]::Concat([char]0xD55C, [char]0xAE00)) file.txt"   # "한글 file.txt"
    $common = @{
        'naru-cef.exe' = 'mock launcher'; 'naru-cef.dll' = 'mock host'; 'libcef.dll' = 'mock cef'
        'naru-browser-mcp.exe' = 'mock mcp'; 'naru-pdf-text.exe' = 'mock pdf'; 'naru-open.exe' = 'mock open'; 'extension/manifest.json' = '{"name":"mock"}'
        'locales/ko.pak' = 'ko'; 'locales/en-US.pak' = 'en'; 'skills/a/README.md' = 'skill a'; 'skills/b/README.md' = 'skill b'
        'Space Dir/file with space.txt' = 'spaces'; 'empty.bin' = ''; 'naru_cef.pdb' = 'excluded'
    }
    $common[$unicodeFile] = 'unicode name'
    $v1Source = Join-Path $root 'bundle-v1'; $v2Source = Join-Path $root 'bundle-v2'
    New-MockBundle $v1Source ($common + @{ 'old-only.txt' = 'removed in v2' })
    $v2Files = $common.Clone(); $v2Files['naru-cef.dll'] = 'mock host v2'; $v2Files['new-only.txt'] = 'added in v2'
    New-MockBundle $v2Source $v2Files
    $productIconPath = Join-Path $repo 'cef-host\naru.ico'
    Copy-Item -LiteralPath $productIconPath -Destination $v1Source
    $out = Join-Path $root 'out'
    $msi1 = Join-Path $out 'NaruBrowser-0.8.0-beta.2-x64.msi'
    $msi2 = Join-Path $out 'NaruBrowser-0.8.0-x64.msi'

    # 3. Input validation.
    Expect-MsiFailure { & $builder -Source $v1Source -Version '0.8.0-dev.1' -Output $msi1 } 'Unsupported release version'
    Expect-MsiFailure { & $builder -Source $v1Source -Version '0.8.0' -Output (Join-Path $v1Source 'x.msi') } 'outside the bundle'
    Expect-MsiFailure { & $builder -Source $v1Source -Version '0.8.0' -Output (Join-Path $out 'x.zip') } '.msi extension'
    $missing = Join-Path $root 'bundle-missing'
    New-MockBundle $missing @{ 'naru-cef.exe' = 'x' }
    Expect-MsiFailure { & $builder -Source $missing -Version '0.8.0' -Output (Join-Path $out 'missing.msi') } 'missing'
    # A bundle that satisfies the beta ZIP but predates the shell handoff cannot become an MSI.
    $noOpener = Join-Path $root 'bundle-no-opener'
    $noOpenerFiles = $common.Clone(); $noOpenerFiles.Remove('naru-open.exe')
    New-MockBundle $noOpener $noOpenerFiles
    Expect-MsiFailure { & $builder -Source $noOpener -Version '0.8.0' -Output (Join-Path $out 'no-opener.msi') } 'missing naru-open.exe'
    $linked = Join-Path $root 'bundle-linked'
    New-MockBundle $linked $common
    $junctionMade = $false
    try { $null = New-Item -ItemType Junction -Path (Join-Path $linked 'junction') -Target $v2Source; $junctionMade = $true }
    catch { Write-Host 'Skipped the junction check: this volume does not support junctions (exFAT).' }
    if ($junctionMade) { Expect-MsiFailure { & $builder -Source $linked -Version '0.8.0' -Output (Join-Path $out 'linked.msi') } 'Links and junctions' }
    Assert-MsiTest (!(Test-Path -LiteralPath $out) -or @(Get-ChildItem -LiteralPath $out -Force).Count -eq 0) 'Rejected builds left output behind'

    # 4. Build beta.2 and the same-base stable release.
    $null = & $builder -Source $v1Source -Version '0.8.0-beta.2' -Output $msi1
    $null = & $builder -Source $v2Source -Version '0.8.0' -Output $msi2
    Expect-MsiFailure { & $builder -Source $v2Source -Version '0.8.0' -Output $msi2 } 'already exists'
    foreach ($msi in $msi1, $msi2) {
        Assert-MsiTest ((Get-Content -LiteralPath "$msi.sha256" -Raw).Trim() -eq (Get-FileHash -LiteralPath $msi -Algorithm SHA256).Hash.ToLowerInvariant()) 'checksum sidecar'
    }
    Assert-MsiTest (@(Get-ChildItem -LiteralPath $out -Force).Count -eq 4) 'Work folders or pending files were left in the output folder'
    $a = Read-Msi $msi1
    $b = Read-Msi $msi2

    # 5. Package-level properties: per-user x64, compressed, no elevation, no custom actions.
    Assert-MsiTest ($a.Summary[7] -eq 'x64;1042' -and $a.Summary[14] -eq 200 -and $a.Summary[15] -eq 10) "Summary info: $($a.Summary[7]) $($a.Summary[14]) $($a.Summary[15])"
    Assert-MsiTest ($a.Summary[9] -ne $b.Summary[9] -and $a.Properties.ProductCode -ne $b.Properties.ProductCode) 'Package/product codes must be unique per build'
    Assert-MsiTest ($a.Properties.UpgradeCode -eq $script:NaruUpgradeCode -and $b.Properties.UpgradeCode -eq $script:NaruUpgradeCode) 'UpgradeCode'
    Assert-MsiTest ($a.Properties.ProductVersion -eq '0.8.402' -and $b.Properties.ProductVersion -eq '0.8.999') 'ProductVersion'
    Assert-MsiTest ($a.Properties.ProductName -eq 'Naru Browser Beta' -and $b.Properties.ProductName -eq 'Naru Browser') 'ProductName'
    Assert-MsiTest (!$a.Properties.ContainsKey('ALLUSERS') -and !$a.Properties.ContainsKey('MSIINSTALLPERUSER')) 'Must not be per-machine'
    Assert-MsiTest ($a.Properties.ARPNOMODIFY -eq '1' -and $a.Properties.LIMITUI -eq '1') 'ARP/UI properties'
    Assert-MsiTest ($a.Properties.ARPPRODUCTICON -ceq 'NaruIcon.ico' -and $a.Icon.Count -eq 1 -and
        $a.Icon[0].Name -ceq 'NaruIcon.ico' -and $a.Icon[0].Data -eq (Get-Item -LiteralPath $productIconPath).Length) 'Bundled Apps & Features icon'
    Assert-MsiTest (!$b.Properties.ContainsKey('ARPPRODUCTICON') -and 'Icon' -notin $b.Tables) 'An older bundle has no Apps & Features icon override'
    foreach ($forbidden in 'CustomAction', 'Binary', 'ServiceInstall', 'Environment', 'IniFile', 'Dialog') {
        Assert-MsiTest ($forbidden -notin $a.Tables) "Unexpected table: $forbidden"
    }
    $sequence = @{}; foreach ($row in $a.InstallExecuteSequence) { $sequence[$row.Action] = $row.Sequence }
    Assert-MsiTest ($sequence.InstallFiles -lt $sequence.InstallExecute -and $sequence.InstallExecute -lt $sequence.RegisterProduct -and
        $sequence.PublishProduct -lt $sequence.InstallFinalize -and $sequence.InstallFinalize -lt $sequence.RemoveExistingProducts) 'Previous product must survive until the replacement is installed'
    Assert-MsiTest ($sequence.LaunchConditions -lt $sequence.AppSearch -and $sequence.AppSearch -lt $sequence.CostInitialize) 'Validate lookup properties before searching registered files'
    Assert-MsiTest ($sequence.FindRelatedProducts -lt $sequence.LaunchConditions) 'FindRelatedProducts before LaunchConditions'
    Assert-MsiTest (@($a.AdminExecuteSequence | Where-Object Action -eq 'InstallAdminPackage').Count -eq 1) 'Admin sequence'

    # 6. Files, components and directories.
    $expected = @($common.Keys | Where-Object { $_ -notlike '*.pdb' }) + 'old-only.txt', 'naru.ico'
    Assert-MsiTest ($a.File.Count -eq $expected.Count) "File count $($a.File.Count) <> $($expected.Count)"
    $msiHashes = @{}
    foreach ($row in $a.MsiFileHash) { $msiHashes[$row.File_] = $row }
    Assert-MsiTest ($msiHashes.Count -eq $a.File.Count) 'Each unversioned mock file must have a Windows Installer hash'
    foreach ($relative in $expected) {
        $key = 'f_' + (Get-NaruKeyHash "file:$relative")
        $row = $msiHashes[$key]
        $parts = [NaruMsiDatabase]::GetFileHash((Join-Path $v1Source ($relative.Replace('/', '\'))))
        Assert-MsiTest ($row -and $row.Options -eq 0 -and
            $row.HashPart1 -eq $parts[0] -and $row.HashPart2 -eq $parts[1] -and
            $row.HashPart3 -eq $parts[2] -and $row.HashPart4 -eq $parts[3]) "Incorrect Windows Installer hash: $relative"
    }
    Assert-MsiTest (@($a.Media).Count -eq 1 -and $a.Media[0].Cabinet -eq '#naru.cab' -and $a.Media[0].LastSequence -eq $a.File.Count) 'Media'
    Assert-MsiTest (@($a._Streams | Where-Object Name -eq 'naru.cab').Count -eq 1) 'Embedded cabinet'
    Assert-MsiTest (@($a.File | Where-Object { $_.FileName.Split('|')[-1] -ceq ([IO.Path]::GetFileName($unicodeFile)) }).Count -eq 1) 'Unicode file name stored intact'
    Assert-MsiTest (@($a.File | Where-Object { $_.FileName.Split('|')[-1] -eq 'README.md' }).Count -eq 2) 'Duplicate names in different folders'
    $directoryNames = @($a.Directory | ForEach-Object { $_.DefaultDir.Split('|')[-1] })
    foreach ($name in 'Space Dir', 'locales', 'skills', 'a', 'b', 'extension', 'NaruBrowser') { Assert-MsiTest ($name -cin $directoryNames) "Missing directory $name" }
    Assert-MsiTest (@($a.Directory | Where-Object { $_.DefaultDir -match 'Profile' }).Count -eq 0) 'The profile must not be an installer directory'
    foreach ($component in $a.Component) {
        Assert-MsiTest (($component.Attributes -band 256) -eq 256) "Component $($component.Component) is not 64-bit"
        if ($component.Component -ceq 'c_replace') {
            Assert-MsiTest (!$component.ComponentId -and $component.Condition -ceq 'OLDERFOUND AND NOT Installed') 'Upgrade-only cleanup component'
            continue
        }
        Assert-MsiTest ($component.ComponentId -cmatch '^\{[0-9A-F-]{36}\}$') "Component GUID $($component.Component)"
    }
    $registered = @($a.Component | Where-Object ComponentId)
    Assert-MsiTest (@($registered.ComponentId | Sort-Object -Unique).Count -eq $registered.Count) 'Registered component GUIDs must be unique'
    $guidsA = @{}; foreach ($c in $a.Component) { $guidsA[$c.Component] = $c.ComponentId }
    $shared = 0
    foreach ($c in $b.Component) { if ($guidsA.ContainsKey($c.Component)) { Assert-MsiTest ($guidsA[$c.Component] -eq $c.ComponentId) "Component GUID changed: $($c.Component)"; $shared++ } }
    Assert-MsiTest ($shared -eq $a.Component.Count - 3) "Expected stable GUIDs for every shared file and the main component ($shared)"
    Assert-MsiTest ($a.Shortcut[0].Component_ -ceq 'c_shortcut_beta' -and $b.Shortcut[0].Component_ -ceq 'c_shortcut_stable') 'Each Start menu name must have its own component'
    $legacyLink = $b.RemoveFile | Where-Object FileKey -ceq 'rf_legacy_beta_link'
    $legacyRange = $b.Upgrade | Where-Object ActionProperty -ceq 'LEGACYBETASHORTCUT'
    Assert-MsiTest ($legacyLink.DirProperty -ceq 'ProgramMenuFolder' -and $legacyLink.FileName.Split('|')[-1] -ceq 'Naru Browser Beta.lnk' -and
        $legacyRange.VersionMin -ceq '0.8.400' -and $legacyRange.VersionMax -ceq '0.8.483' -and $legacyRange.Attributes -eq 770) 'Legacy beta shortcut migration must target the historical versions and exact shortcut'
    $main = $a.Component | Where-Object Component -eq 'c_main'
    Assert-MsiTest ($main.KeyPath -eq 'r_installdir' -and ($main.Attributes -band 4) -eq 4) 'Main component key path'
    Assert-MsiTest (@($a.Registry | Where-Object { $_.Root -ne 1 }).Count -eq 0) 'Registry must stay in HKCU'

    # 7. Start menu shortcut, upgrade rules and profile preservation.
    $launcherKey = ($a.File | Where-Object { $_.FileName.Split('|')[-1] -eq 'naru-cef.exe' }).File
    $shortcut = $a.Shortcut[0]
    Assert-MsiTest (@($a.Shortcut).Count -eq 1 -and $shortcut.Directory_ -eq 'ProgramMenuFolder' -and $shortcut.Target -eq "[#$launcherKey]") 'Shortcut target'
    Assert-MsiTest ($shortcut.Arguments -ceq '"--profile=[LocalAppDataFolder]NaruBrowser\Profile"' -and $shortcut.WkDir -eq 'INSTALLDIR') "Shortcut arguments: $($shortcut.Arguments)"
    Assert-MsiTest ($shortcut.Icon_ -ceq 'NaruIcon.ico' -and $shortcut.IconIndex -eq 0) 'Branded Start menu shortcut'
    Assert-MsiTest (!$b.Shortcut[0].Icon_) 'An older bundle uses the launcher icon for its shortcut'
    $replacements = @($a.RemoveFile | Where-Object FileName)
    Assert-MsiTest ($replacements.Count -eq $a.File.Count -and $a.Signature.Count -eq 0) 'One registered-directory lookup per file'
    foreach ($remove in $replacements) {
        $lookup = $a.AppSearch | Where-Object Property -ceq $remove.DirProperty
        $file = $a.File | Where-Object File -ceq $lookup.Signature_
        $locator = $a.CompLocator | Where-Object Signature_ -ceq $file.File
        Assert-MsiTest ($file -and $locator.Type -eq 1 -and $locator.ComponentId -ceq $guidsA[$file.Component_] -and
            $remove.FileName -ceq $file.FileName -and $remove.InstallMode -eq 1 -and $remove.Component_ -ceq 'c_replace' -and
            $a.LaunchCondition.Condition -ccontains ('NOT ' + $lookup.Property)) 'Old file replacement must be limited to its registered component and exact file name'
    }
    $installDirs = @($a.Directory | ForEach-Object Directory) | Where-Object { $_ -notin 'TARGETDIR', 'LocalAppDataFolder', 'NaruProgramsDir', 'ProgramMenuFolder' }
    Assert-MsiTest (@($a.RemoveFile | Where-Object { !$_.FileName -and ($_.DirProperty -notin $installDirs -or $_.InstallMode -ne 2) }).Count -eq 0) 'RemoveFile outside the install folder'
    $older = $b.Upgrade | Where-Object ActionProperty -eq 'OLDERFOUND'
    $newer = $b.Upgrade | Where-Object ActionProperty -eq 'NEWERFOUND'
    Assert-MsiTest (!$older.VersionMin -and $older.VersionMax -eq '0.8.999' -and $older.Attributes -eq 512) 'Older/same-version upgrade row'
    Assert-MsiTest ([version]$a.Properties.ProductVersion -le [version]$older.VersionMax) 'Stable must upgrade the beta of the same base'
    Assert-MsiTest ($newer.VersionMin -eq '0.8.999' -and !$newer.VersionMax -and $newer.Attributes -eq 2) 'Downgrade detection row'
    Assert-MsiTest (@($b.LaunchCondition | Where-Object Condition -eq 'NOT NEWERFOUND OR Installed').Count -eq 1) 'Downgrade launch condition'

    # 7b. Windows Default Apps candidate registration: exact rows, Naru-owned keys only, no UserChoice.
    $openerKey = ($a.File | Where-Object { $_.FileName.Split('|')[-1] -eq 'naru-open.exe' }).File
    Assert-MsiTest ([bool]$openerKey) 'naru-open.exe payload'
    $feature = $a.Feature | Where-Object Feature -eq 'DefaultApps'
    Assert-MsiTest ($feature.Feature_Parent -eq 'Main' -and $feature.Level -eq 1 -and ($feature.Attributes -band 8) -eq 8) 'DefaultApps feature'
    Assert-MsiTest (@($a.FeatureComponents | Where-Object Feature_ -eq 'DefaultApps').Component_ -ceq 'c_defaultapps') 'DefaultApps feature components'
    $daComponent = $a.Component | Where-Object Component -eq 'c_defaultapps'
    Assert-MsiTest ($daComponent.KeyPath -eq 'r_da_registered' -and ($daComponent.Attributes -band 4) -eq 4 -and !$daComponent.Condition) 'DefaultApps component'
    Assert-MsiTest ($daComponent.ComponentId -eq (Get-NaruStableGuid 'component:defaultapps')) 'DefaultApps component GUID'
    $da = @($a.Registry | Where-Object Component_ -eq 'c_defaultapps')
    $client = 'Software\Clients\StartMenuInternet\NaruBrowser'
    $cap = "$client\Capabilities"
    $iconKey = ($a.File | Where-Object { $_.FileName.Split('|')[-1] -ceq 'naru.ico' }).File
    Assert-MsiTest ([bool]$iconKey) 'naru.ico payload'
    $icon = "[#$iconKey],0"
    $legacyLauncherKey = ($b.File | Where-Object { $_.FileName.Split('|')[-1] -eq 'naru-cef.exe' }).File
    $legacyIconRows = @($b.Registry | Where-Object { $_.Name -ceq 'ApplicationIcon' -or $_.Key -like '*\DefaultIcon' })
    Assert-MsiTest ($legacyIconRows.Count -eq 10 -and
        @($legacyIconRows | Where-Object Value -cne "[#$legacyLauncherKey],0").Count -eq 0) 'An older bundle uses the launcher icon for associations'
    $open = "`"[#$openerKey]`" `"%1`""
    $expectedRows = @(
        @($client, '-', $null), @($client, $null, 'Naru Browser Beta'), @("$client\DefaultIcon", $null, $icon),
        @("$client\shell\open\command", $null, "`"[#$launcherKey]`" `"--profile=[LocalAppDataFolder]NaruBrowser\Profile`""),
        @($cap, 'ApplicationName', 'Naru Browser Beta'), @($cap, 'ApplicationDescription', 'Naru Browser Beta web browser'), @($cap, 'ApplicationIcon', $icon),
        @("$cap\StartMenu", 'StartMenuInternet', 'NaruBrowser'),
        @("$cap\URLAssociations", 'http', 'NaruBrowser.URL'), @("$cap\URLAssociations", 'https', 'NaruBrowser.URL'),
        @("$cap\FileAssociations", '.htm', 'NaruBrowser.HTML'), @("$cap\FileAssociations", '.html', 'NaruBrowser.HTML'), @("$cap\FileAssociations", '.pdf', 'NaruBrowser.PDF'),
        @("$cap\FileAssociations", '.mht', 'NaruBrowser.WebArchive'), @("$cap\FileAssociations", '.mhtml', 'NaruBrowser.WebArchive'),
        @('Software\RegisteredApplications', 'NaruBrowser', $cap))
    foreach ($progId in @(@('NaruBrowser.URL', 'Naru Browser Beta URL'), @('NaruBrowser.HTML', 'Naru Browser Beta HTML Document'), @('NaruBrowser.PDF', 'Naru Browser Beta PDF Document'), @('NaruBrowser.WebArchive', 'Naru Browser Beta Web Archive'))) {
        $key = "Software\Classes\$($progId[0])"
        $expectedRows += , @($key, '-', $null)
        $expectedRows += , @($key, $null, $progId[1])
        $expectedRows += , @("$key\DefaultIcon", $null, $icon)
        $expectedRows += , @("$key\Application", 'ApplicationName', 'Naru Browser Beta')
        $expectedRows += , @("$key\Application", 'ApplicationIcon', $icon)
        $expectedRows += , @("$key\shell\open\command", $null, $open)
    }
    Assert-MsiTest ($da.Count -eq $expectedRows.Count) "Default Apps row count $($da.Count) <> $($expectedRows.Count)"
    foreach ($row in $expectedRows) {
        $match = @($da | Where-Object { $_.Key -ceq $row[0] -and $_.Name -ceq $row[1] -and $_.Value -ceq $row[2] -and $_.Root -eq 1 })
        Assert-MsiTest ($match.Count -eq 1) "Missing Default Apps row: $($row -join ' | ')"
    }
    # Every registry row of the package: a Naru-owned key, or the one RegisteredApplications value.
    $owned = @('Software\NaruBrowser\Installer', $client, 'Software\Classes\NaruBrowser.URL', 'Software\Classes\NaruBrowser.HTML', 'Software\Classes\NaruBrowser.PDF', 'Software\Classes\NaruBrowser.WebArchive')
    foreach ($row in $a.Registry) {
        $isOwned = @($owned | Where-Object { $row.Key -ceq $_ -or $row.Key.StartsWith("$_\", [StringComparison]::Ordinal) }).Count -gt 0
        $isRegistered = $row.Key -ceq 'Software\RegisteredApplications' -and $row.Name -ceq 'NaruBrowser' -and $row.Value
        Assert-MsiTest ($isOwned -or $isRegistered) "Registry row outside Naru-owned keys: $($row.Key) $($row.Name)"
        Assert-MsiTest ($row.Key -notmatch 'UserChoice|Policies|\\Associations|FileExts|Classes\\(\.(html?|pdf|mhtml?)|https?)(\\|$)') "Forbidden registry key: $($row.Key)"
        if ($row.Name -in '-', '+', '*') { Assert-MsiTest ($isOwned -and $row.Name -eq '-' -and $row.Key -cin $owned) "Key removal outside a Naru-owned root: $($row.Key)" }
    }
    Assert-MsiTest (@($a.Registry | Where-Object { $_.Value -match '%[2-9*~]|cmd(\.exe)?\b|powershell' }).Count -eq 0) 'No shell or extra arguments in commands'
    Assert-MsiTest (@($a.Registry | Where-Object { $_.Key -like '*\shell\open\command' -and $_.Value -notmatch '^"\[#f_[0-9a-f]{32}\]" ' }).Count -eq 0) 'Open commands start a packaged file'
    foreach ($forbidden in 'ProgId', 'Extension', 'Verb', 'Class', 'TypeLib', 'MIME', 'AppId') { Assert-MsiTest ($forbidden -notin $a.Tables) "Unexpected table: $forbidden" }

    # 8. Administrative extraction into the disposable folder and byte-for-byte comparison.
    $adminRoot = Join-Path $root 'admin image'
    $log = Join-Path $root 'admin.log'
    $msiexec = Join-Path ([Environment]::SystemDirectory) 'msiexec.exe'
    $process = Start-Process -FilePath $msiexec -ArgumentList "/a `"$msi1`" /qn TARGETDIR=`"$adminRoot`" /l*v `"$log`"" -Wait -PassThru -WindowStyle Hidden
    Assert-MsiTest ($process.ExitCode -eq 0) "Administrative extraction failed ($($process.ExitCode)); see $log"
    $appRoot = Join-Path $adminRoot 'LocalApp\Programs\NaruBrowser'
    $extracted = @(Get-BetaFiles $appRoot | ForEach-Object { $_.FullName.Substring($appRoot.Length + 1).Replace('\', '/') })
    Assert-MsiTest ($extracted.Count -eq $expected.Count) "Extracted $($extracted.Count) files, expected $($expected.Count)"
    foreach ($relative in $expected) {
        $source = Join-Path $v1Source ($relative.Replace('/', '\'))
        $copy = Join-Path $appRoot ($relative.Replace('/', '\'))
        Assert-MsiTest (Test-Path -LiteralPath $copy -PathType Leaf) "Missing extracted file $relative"
        Assert-MsiTest ((Get-FileHash -LiteralPath $copy -Algorithm SHA256).Hash -eq (Get-FileHash -LiteralPath $source -Algorithm SHA256).Hash) "Content differs: $relative"
    }
    # 9. Engine session without installing (UI level none, costing only): per-user folders, shortcut
    #    argument with the real LOCALAPPDATA path, and launch conditions.
    if (!('NaruMsiProbe' -as [type])) {
        Add-Type @'
using System; using System.Text; using System.Runtime.InteropServices;
public static class NaruMsiProbe {
    [DllImport("msi.dll")] public static extern int MsiSetInternalUI(int level, IntPtr window);
    [DllImport("msi.dll", CharSet = CharSet.Unicode)] public static extern uint MsiOpenPackageExW(string path, uint options, out uint session);
    [DllImport("msi.dll", CharSet = CharSet.Unicode)] public static extern uint MsiDoActionW(uint session, string action);
    [DllImport("msi.dll", CharSet = CharSet.Unicode)] public static extern int MsiEvaluateConditionW(uint session, string condition);
    [DllImport("msi.dll", CharSet = CharSet.Unicode)] static extern uint MsiGetTargetPathW(uint session, string folder, StringBuilder value, ref uint length);
    [DllImport("msi.dll", CharSet = CharSet.Unicode)] static extern uint MsiGetPropertyW(uint session, string name, StringBuilder value, ref uint length);
    [DllImport("msi.dll")] static extern uint MsiCreateRecord(uint fields);
    [DllImport("msi.dll", CharSet = CharSet.Unicode)] static extern uint MsiRecordSetStringW(uint record, uint field, string value);
    [DllImport("msi.dll", CharSet = CharSet.Unicode)] static extern uint MsiFormatRecordW(uint session, uint record, StringBuilder value, ref uint length);
    [DllImport("msi.dll")] public static extern uint MsiCloseHandle(uint handle);
    public static string Target(uint session, string folder) { uint n = 2048; StringBuilder b = new StringBuilder(2048); return MsiGetTargetPathW(session, folder, b, ref n) == 0 ? b.ToString() : null; }
    public static string Property(uint session, string name) { uint n = 2048; StringBuilder b = new StringBuilder(2048); MsiGetPropertyW(session, name, b, ref n); return b.ToString(); }
    public static string Format(uint session, string text) {
        uint record = MsiCreateRecord(0); MsiRecordSetStringW(record, 0, text);
        uint n = 2048; StringBuilder b = new StringBuilder(2048); MsiFormatRecordW(session, record, b, ref n); MsiCloseHandle(record); return b.ToString();
    }
}
'@
    }
    $previousUi = [NaruMsiProbe]::MsiSetInternalUI(2, [IntPtr]::Zero)
    $session = 0
    try {
        Assert-MsiTest ([NaruMsiProbe]::MsiOpenPackageExW($msi1, 1, [ref]$session) -eq 0) 'MsiOpenPackageEx'
        foreach ($action in 'CostInitialize', 'FileCost', 'CostFinalize') { Assert-MsiTest ([NaruMsiProbe]::MsiDoActionW($session, $action) -eq 0) "Engine action $action" }
        $localAppData = [Environment]::GetFolderPath([Environment+SpecialFolder]::LocalApplicationData)
        $startMenu = [Environment]::GetFolderPath([Environment+SpecialFolder]::Programs)
        Assert-MsiTest ([NaruMsiProbe]::Target($session, 'INSTALLDIR') -eq "$localAppData\Programs\NaruBrowser\") "INSTALLDIR: $([NaruMsiProbe]::Target($session, 'INSTALLDIR'))"
        Assert-MsiTest ([NaruMsiProbe]::Target($session, 'ProgramMenuFolder') -eq "$startMenu\") 'Per-user Start menu'
        Assert-MsiTest ([NaruMsiProbe]::Property($session, 'ALLUSERS') -eq '') 'ALLUSERS must stay empty'
        Assert-MsiTest ([NaruMsiProbe]::Format($session, $shortcut.Arguments) -ceq "`"--profile=$localAppData\NaruBrowser\Profile`"") 'Resolved profile argument'
        $installDir = "$localAppData\Programs\NaruBrowser"
        $resolvedOpen = [NaruMsiProbe]::Format($session, $open)
        Assert-MsiTest ($resolvedOpen -ceq "`"$installDir\naru-open.exe`" `"%1`"") "Resolved open command: $resolvedOpen"
        Assert-MsiTest ([NaruMsiProbe]::Format($session, $icon) -ceq "$installDir\naru.ico,0") 'Resolved application icon'
        foreach ($condition in $a.LaunchCondition.Condition) { Assert-MsiTest ([NaruMsiProbe]::MsiEvaluateConditionW($session, $condition) -eq 1) "Launch condition: $condition" }
    } finally {
        if ($session) { [void][NaruMsiProbe]::MsiCloseHandle($session) }
        [void][NaruMsiProbe]::MsiSetInternalUI($previousUi, [IntPtr]::Zero)
    }

    $passed = $true
    'Windows installer tests passed.'
} finally {
    $fixture = Split-Path -Parent $root
    if ($passed -and (Test-Path -LiteralPath $fixture)) {
        $junction = Join-Path $root 'bundle-linked\junction'
        if (Test-Path -LiteralPath $junction) { [IO.Directory]::Delete($junction) }
        Remove-Item -LiteralPath $fixture -Recurse -Force
    } elseif (!$passed) { Write-Warning "Fixture kept for inspection: $fixture" }
}
