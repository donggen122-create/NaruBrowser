# Exercise the real execute sequence with disposable per-user identities and directories.
[CmdletBinding()]
param([switch]$CheckRollback, [switch]$CheckRemovalFailure, [string]$PreviousBuilder)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot '..\beta\BetaPackage.ps1')
. (Join-Path $PSScriptRoot 'NaruMsi.ps1')

if (!('NaruMsiProductState' -as [type])) {
    Add-Type @'
using System.Runtime.InteropServices;
public static class NaruMsiProductState {
    [DllImport("msi.dll", CharSet = CharSet.Unicode, ExactSpelling = true)]
    public static extern int MsiQueryProductStateW(string productCode);
}
'@
}

$repo = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$tempRoot = Get-LocalBetaPath (Join-Path $repo '.tools\temp')
$identity = [guid]::NewGuid()
$upgradeCode = $identity.ToString('B').ToUpperInvariant()
$name = 'NaruMsiFixture-' + $identity.ToString('N')
$root = Get-LocalBetaPath (Join-Path $tempRoot $name)
$target = Join-Path $root 'target'
$profile = Join-Path $target 'Profile'
$installDir = Join-Path $target 'Fixture'
$menuDir = Join-Path $target 'TestMenu'
$registryKey = "Software\$name"
$registryPath = "HKCU:\$registryKey"
$msiexec = Join-Path ([Environment]::SystemDirectory) 'msiexec.exe'
$previousTemp = $env:TEMP
$previousTmp = $env:TMP
$products = [Collections.Generic.List[string]]::new()
$passed = $false

function Assert-UpgradeTest([bool]$Condition, [string]$Message) {
    if (!$Condition) { throw $Message }
}

function Set-FixtureIdentity([string]$Package) {
    $db = [NaruMsiDatabase]::OpenTransacted($Package)
    try {
        $productCode = $db.Query("SELECT ``Value`` FROM ``Property`` WHERE ``Property`` = 'ProductCode'").Rows[0][0]
        Assert-UpgradeTest ($productCode -match '^\{[0-9A-F-]{36}\}$' -and [NaruMsiProductState]::MsiQueryProductStateW($productCode) -eq -1) 'Synthetic ProductCode is already registered or invalid.'
        $db.Execute("UPDATE ``Property`` SET ``Value`` = ? WHERE ``Property`` = 'UpgradeCode'", @($upgradeCode))
        Add-NaruMsiRow $db 'Property' @('TARGETDIR', "$target\")
        $rules = @(Get-NaruMsiRows $db 'SELECT * FROM `Upgrade`')
        $db.Execute('DELETE FROM `Upgrade`', $null)
        foreach ($rule in $rules) {
            Add-NaruMsiRow $db 'Upgrade' @($upgradeCode, $rule.VersionMin, $rule.VersionMax, $rule.Language,
                $rule.Attributes, $rule.Remove, $rule.ActionProperty)
        }

        # Redirect every possible write destination before msiexec can open the package.
        $db.Execute("UPDATE ``Directory`` SET ``Directory_Parent`` = 'TARGETDIR', ``DefaultDir`` = 'Fixture' WHERE ``Directory`` = 'INSTALLDIR'", $null)
        $db.Execute("DELETE FROM ``Directory`` WHERE ``Directory`` = 'NaruProgramsDir' OR ``Directory`` = 'LocalAppDataFolder' OR ``Directory`` = 'ProgramMenuFolder'", $null)
        Add-NaruMsiRow $db 'Directory' @('FixtureMenuDir', 'TARGETDIR', 'TestMenu')
        $db.Execute("UPDATE ``Shortcut`` SET ``Directory_`` = 'FixtureMenuDir', ``Arguments`` = ?", @("`"--profile=$profile`""))
        $db.Execute("UPDATE ``Component`` SET ``Directory_`` = 'FixtureMenuDir' WHERE ``Directory_`` = 'ProgramMenuFolder'", $null)
        $db.Execute("UPDATE ``RemoveFile`` SET ``DirProperty`` = 'FixtureMenuDir' WHERE ``DirProperty`` = 'ProgramMenuFolder'", $null)
        $tables = @(Get-NaruMsiRows $db 'SELECT `Name` FROM `_Tables`')
        $isolatedIds = @{}
        foreach ($component in Get-NaruMsiRows $db 'SELECT `Component`, `ComponentId` FROM `Component`') {
            if (!$component.ComponentId) { continue }
            $guid = Get-NaruStableGuid $component.ComponentId $upgradeCode
            $isolatedIds[$component.Component] = $guid
            if ('CompLocator' -in $tables.Name) {
                $db.Execute('UPDATE `CompLocator` SET `ComponentId` = ? WHERE `ComponentId` = ?', @($guid, $component.ComponentId))
            }
            $db.Execute('UPDATE `Component` SET `ComponentId` = ? WHERE `Component` = ?', @($guid, $component.Component))
        }
        foreach ($row in Get-NaruMsiRows $db 'SELECT * FROM `Registry`') {
            $key = if ($row.Registry -in 'r_key', 'r_installdir') { $registryKey } else { "$registryKey\$($row.Key)" }
            $value = if ($row.Value) { $row.Value.Replace('[LocalAppDataFolder]NaruBrowser\Profile', $profile) } else { $null }
            $db.Execute('UPDATE `Registry` SET `Key` = ?, `Value` = ? WHERE `Registry` = ?', @($key, $value, $row.Registry))
        }

        # Fail closed if the builder takes on a new table or writable folder/registry scope.
        $allowedTables = 'Property', 'Directory', 'Component', 'Feature', 'FeatureComponents', 'File', 'MsiFileHash',
            'Media', 'Registry', 'RemoveFile', 'AppSearch', 'Signature', 'CompLocator', 'Shortcut', 'Icon', 'Upgrade', 'LaunchCondition',
            'InstallExecuteSequence', 'InstallUISequence', 'AdminExecuteSequence', 'AdminUISequence'
        $unknown = @($tables | Where-Object { $_.Name -notin $allowedTables })
        Assert-UpgradeTest ($unknown.Count -eq 0) 'Fixture contains an unexpected MSI table.'
        $dirs = @(Get-NaruMsiRows $db 'SELECT * FROM `Directory`')
        foreach ($dir in $dirs) {
            if ($dir.Directory -in 'TARGETDIR', 'INSTALLDIR', 'FixtureMenuDir') { continue }
            Assert-UpgradeTest ($dir.Directory -match '^d_[0-9a-f]{32}$' -and $dir.Directory_Parent -match '^(INSTALLDIR|d_[0-9a-f]{32})$') 'Fixture contains a directory outside its payload tree.'
            Assert-BetaRelativePath ($dir.DefaultDir.Split('|')[-1])
        }
        $lookups = @{}
        if ('AppSearch' -in $tables.Name) {
            $files = @{}
            foreach ($file in Get-NaruMsiRows $db 'SELECT * FROM `File`') { $files[$file.File] = $file }
            $locators = @{}
            foreach ($locator in Get-NaruMsiRows $db 'SELECT * FROM `CompLocator`') {
                $file = $files[$locator.Signature_]
                Assert-UpgradeTest ($file -and $locator.Type -eq 1 -and $isolatedIds[$file.Component_] -ceq $locator.ComponentId) 'Lookup refers to a component outside this fixture.'
                $locators[$locator.Signature_] = $file
            }
            foreach ($lookup in Get-NaruMsiRows $db 'SELECT * FROM `AppSearch`') { $lookups[$lookup.Property] = $locators[$lookup.Signature_] }
        }
        foreach ($row in Get-NaruMsiRows $db 'SELECT * FROM `RemoveFile`') {
            if ($row.FileKey -ceq 'rf_legacy_beta_link') {
                Assert-UpgradeTest ($row.DirProperty -ceq 'FixtureMenuDir' -and $row.InstallMode -eq 1 -and $row.FileName.Split('|')[-1] -ceq "$name Beta.lnk") 'Unexpected fixture shortcut cleanup rule.'
            } elseif ($row.FileName) {
                $file = $lookups[$row.DirProperty]
                Assert-UpgradeTest ($row.InstallMode -eq 1 -and $row.Component_ -ceq 'c_replace' -and $file -and
                    $row.FileName -ceq $file.FileName -and $row.FileKey -ceq ('replace_' + $file.File)) 'Unexpected fixture file replacement rule.'
                Assert-BetaRelativePath ($row.FileName.Split('|')[-1])
            } else {
                Assert-UpgradeTest ($row.InstallMode -eq 2 -and $row.DirProperty -match '^(INSTALLDIR|d_[0-9a-f]{32})$') 'Unexpected fixture directory removal rule.'
            }
        }
        foreach ($row in Get-NaruMsiRows $db 'SELECT * FROM `Registry`') {
            Assert-UpgradeTest ($row.Root -eq 1 -and ($row.Key -ceq $registryKey -or $row.Key.StartsWith("$registryKey\", [StringComparison]::Ordinal))) 'Fixture contains a registry row outside its HKCU namespace.'
        }
        $db.Commit()
        return $productCode
    } finally { $db.Dispose() }
}

function Add-FixtureAbort($Database, [string]$Action, [string]$Condition, [int]$Sequence, [string]$Message) {
    $Database.Execute('CREATE TABLE `CustomAction` (`Action` CHAR(72) NOT NULL, `Type` SHORT NOT NULL, `Source` CHAR(72), `Target` CHAR(255) LOCALIZABLE PRIMARY KEY `Action`)', $null)
    $Database.Execute('INSERT INTO `CustomAction` (`Action`, `Type`, `Source`, `Target`) VALUES (?, ?, ?, ?)', @($Action, 19, $null, $Message))
    Add-NaruMsiRow $Database 'InstallExecuteSequence' @($Action, $Condition, $Sequence)
}

function New-FixtureRollbackPackage([string]$StablePackage, [string]$FailurePackage) {
    [IO.File]::Copy($StablePackage, $FailurePackage)
    $db = [NaruMsiDatabase]::OpenTransacted($FailurePackage)
    try {
        $productCode = [guid]::NewGuid().ToString('B').ToUpperInvariant()
        Assert-UpgradeTest ([NaruMsiProductState]::MsiQueryProductStateW($productCode) -eq -1) 'Rollback ProductCode is already registered.'
        $db.Execute("UPDATE ``Property`` SET ``Value`` = ? WHERE ``Property`` = 'ProductCode'", @($productCode))
        $db.WriteSummary(@(9, [guid]::NewGuid().ToString('B').ToUpperInvariant()))

        $actions = @(Get-NaruMsiRows $db 'SELECT `Action`, `Sequence` FROM `InstallExecuteSequence`')
        $finalize = ($actions | Where-Object Action -eq 'InstallFinalize').Sequence
        $execute = ($actions | Where-Object Action -eq 'InstallExecute').Sequence
        $removeExisting = ($actions | Where-Object Action -eq 'RemoveExistingProducts').Sequence
        Assert-UpgradeTest ($execute -gt ($actions | Where-Object Action -eq 'InstallFiles').Sequence -and
            $execute + 1 -lt $finalize -and $finalize -lt $removeExisting -and
            !($actions | Where-Object Sequence -eq ($execute + 1))) 'No place to abort after file installation and before removing the previous product.'

        # InstallExecute applies the queued operations while the transaction is still open.
        # Type 19 fails with the supplied message and has no executable source.
        Add-FixtureAbort $db 'NaruFixtureAbortUpgrade' 'OLDERFOUND' ($execute + 1) 'NARU_FIXTURE_ROLLBACK_AFTER_FILES'
        $db.Commit()
        return $productCode
    } finally { $db.Dispose() }
}

function Invoke-FixtureMsi([string]$Arguments, [string]$Stage, [int]$ExpectedExitCode = 0) {
    $log = Join-Path $root "$Stage.log"
    $process = Start-Process -FilePath $msiexec -ArgumentList "$Arguments /qn /norestart /l*v `"$log`"" -Wait -PassThru -WindowStyle Hidden
    Assert-UpgradeTest ($process.ExitCode -eq $ExpectedExitCode) "$Stage returned $($process.ExitCode), expected $ExpectedExitCode; see $log"
    Write-Host "$Stage msiexec exit code $ExpectedExitCode"
}

function Assert-FixtureFile([string]$Path, [string]$Text) {
    Assert-UpgradeTest ([IO.File]::Exists($Path) -and [IO.File]::ReadAllText($Path) -ceq $Text) "Missing or incorrect fixture bytes: $Path"
}

try {
    Assert-UpgradeTest (!(Test-Path -LiteralPath $root) -and !(Test-Path -LiteralPath $registryPath)) 'Fixture namespace is already in use.'
    [IO.Directory]::CreateDirectory($root) | Out-Null
    $env:TEMP = $env:TMP = $root
    $builder = Join-Path $PSScriptRoot 'New-NaruInstaller.ps1'
    $sharedFile = Join-Path $installDir 'naru-cef.dll'
    $obsoleteFile = Join-Path $installDir 'retired\old.txt'
    $newFile = Join-Path $installDir 'new.txt'
    $profileFile = Join-Path $profile 'user-created.txt'
    $betaShortcut = Join-Path $menuDir "$name Beta.lnk"
    $shortcut = Join-Path $menuDir "$name.lnk"
    $packages = @()
    $betaRelease = if ($PreviousBuilder) { '0.8.0-beta.2' } else { '0.8.0-beta.84' }
    foreach ($release in $betaRelease, '0.8.0') {
        $bundle = Join-Path $root "bundle-$release"
        foreach ($relative in @($script:BetaRequiredFiles) + $script:NaruMsiRequiredFiles) {
            $file = Join-Path $bundle ($relative.Replace('/', '\'))
            [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($file)) | Out-Null
            [IO.File]::WriteAllText($file, $release)
        }
        [IO.File]::WriteAllText((Join-Path $bundle 'unchanged.txt'), 'shared unchanged bytes')
        $versioned = Join-Path $bundle 'equal-version.dll'
        $class = if ($release -eq $betaRelease) { 'BetaMarker' } else { 'StableMarker' }
        Add-Type -TypeDefinition "[assembly: System.Reflection.AssemblyFileVersion(`"1.0.0.0`")] public class $class {}" -OutputAssembly $versioned
        $firstDll = Join-Path $root "bundle-$betaRelease\equal-version.dll"
        [IO.File]::Copy($firstDll, (Join-Path $bundle 'unchanged.dll'))
        if ($release -eq $betaRelease) {
            [IO.Directory]::CreateDirectory((Join-Path $bundle 'retired')) | Out-Null
            [IO.File]::WriteAllText((Join-Path $bundle 'retired\old.txt'), 'v1 only')
        } else { [IO.File]::WriteAllText((Join-Path $bundle 'new.txt'), 'v2 only') }
        $package = Join-Path $root "$release.msi"
        $packageBuilder = if ($PreviousBuilder -and $release -eq $betaRelease) { $PreviousBuilder } else { $builder }
        $null = & $packageBuilder -Source $bundle -Version $release -Output $package -ProductName $name
        [IO.File]::Delete("$package.sha256")
        $products.Add((Set-FixtureIdentity $package))
        $packages += $package
    }

    if ($CheckRemovalFailure) {
        $db = [NaruMsiDatabase]::OpenTransacted($packages[0])
        try {
            Add-FixtureAbort $db 'NaruFixtureBlockOldRemoval' 'UPGRADINGPRODUCTCODE' 1450 'NARU_FIXTURE_OLD_PRODUCT_BUSY'
            $db.Commit()
        } finally { $db.Dispose() }
    }
    Invoke-FixtureMsi "/i `"$($packages[0])`"" 'install-beta'
    Assert-UpgradeTest ([NaruMsiProductState]::MsiQueryProductStateW($products[0]) -eq 5) 'Beta product was not registered.'
    Assert-FixtureFile $sharedFile $betaRelease
    Assert-FixtureFile $obsoleteFile 'v1 only'
    Assert-UpgradeTest ([IO.File]::Exists($betaShortcut) -and (Test-Path -LiteralPath $registryPath)) 'Initial shortcut or key is missing.'
    [IO.Directory]::CreateDirectory($profile) | Out-Null
    [IO.File]::WriteAllText($profileFile, 'synthetic profile data')
    $personalFile = Join-Path $installDir 'user-note.txt'
    [IO.File]::WriteAllText($personalFile, 'user note')

    if ($CheckRollback) {
        $betaHashes = @{}
        foreach ($file in @(Get-BetaFiles $installDir) + (Get-Item -LiteralPath $betaShortcut)) {
            $betaHashes[$file.FullName] = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash
        }
        $failurePackage = Join-Path $root 'rollback-stable.msi'
        $failureProduct = New-FixtureRollbackPackage $packages[1] $failurePackage
        $products.Add($failureProduct)
        Invoke-FixtureMsi "/i `"$failurePackage`"" 'rollback-stable' 1603
        $rollbackLog = Get-Content -LiteralPath (Join-Path $root 'rollback-stable.log') -Raw
        $expectedTrace = 'Doing action: InstallExecute\b', 'Executing op: FileCopy\([^\r\n]*\bDestName=new\.txt,',
            'Doing action: NaruFixtureAbortUpgrade\b', 'NARU_FIXTURE_ROLLBACK_AFTER_FILES'
        Assert-UpgradeTest ($rollbackLog -match ('(?s)' + ($expectedTrace -join '.*?'))) 'The rollback log did not show a new file actually copied before the intended error.'
        Assert-UpgradeTest ($rollbackLog -notmatch 'Doing action: RemoveExistingProducts\b') 'The old registration was touched before the injected failure.'
        $rollbackProblems = [Collections.Generic.List[string]]::new()
        $betaState = [NaruMsiProductState]::MsiQueryProductStateW($products[0])
        $failureState = [NaruMsiProductState]::MsiQueryProductStateW($failureProduct)
        if ($betaState -ne 5) { $rollbackProblems.Add("beta product state $betaState (expected 5)") }
        if ($failureState -ne -1) { $rollbackProblems.Add("failed product state $failureState (expected -1)") }
        foreach ($file in $betaHashes.Keys) {
            if (![IO.File]::Exists($file) -or (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash -ne $betaHashes[$file]) {
                $rollbackProblems.Add('changed or missing bytes in ' + [IO.Path]::GetFileName($file))
            }
        }
        if ([IO.File]::Exists($newFile)) { $rollbackProblems.Add('new file remained') }
        $rollbackInstallDir = [string](Get-ItemPropertyValue -LiteralPath $registryPath -Name InstallDir -ErrorAction SilentlyContinue)
        if ($rollbackInstallDir.TrimEnd('\') -ne $installDir) { $rollbackProblems.Add('missing or incorrect InstallDir value') }
        if (![IO.File]::Exists($profileFile) -or [IO.File]::ReadAllText($profileFile) -cne 'synthetic profile data') {
            $rollbackProblems.Add('profile bytes did not survive')
        }
        if ($rollbackProblems.Count -eq 0) {
            Write-Host 'Rollback restored the beta product registration, payload, shortcut, and InstallDir value and preserved the synthetic profile.'
        } else {
            Write-Warning ('Automatic rollback was incomplete: ' + ($rollbackProblems -join ', '))
            Assert-UpgradeTest ($failureState -eq -1) 'Failed upgrade product remained registered.'
            if ($betaState -eq 1) {
                # Remove the advertised entry before using the original MSI as a fresh install.
                Invoke-FixtureMsi "/x $($products[0])" 'remove-residual-beta'
            }
            Invoke-FixtureMsi "/i `"$($packages[0])`"" 'recover-beta'
            Assert-UpgradeTest ([NaruMsiProductState]::MsiQueryProductStateW($products[0]) -eq 5) 'Running the original beta installer did not restore beta registration.'
            foreach ($file in $betaHashes.Keys | Where-Object { $_ -ne $betaShortcut }) {
                Assert-UpgradeTest ([IO.File]::Exists($file) -and (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash -eq $betaHashes[$file]) "Running the original beta installer did not restore original bytes: $file"
            }
            Assert-UpgradeTest ([IO.File]::Exists($betaShortcut) -and ![IO.File]::Exists($newFile) -and
                (Get-ItemPropertyValue -LiteralPath $registryPath -Name InstallDir).TrimEnd('\') -eq $installDir) 'Running the original beta installer did not restore the expected shortcut, file list or InstallDir value.'
            Assert-FixtureFile $profileFile 'synthetic profile data'
            Write-Host 'Running the original beta installer restored beta registration, payload, shortcut, and InstallDir and preserved the synthetic profile.'
        }
    }

    if ($CheckRemovalFailure) {
        Invoke-FixtureMsi "/i `"$($packages[1])`"" 'upgrade-blocked-removal' 1603
        $retireLog = Get-Content -LiteralPath (Join-Path $root 'upgrade-blocked-removal.log') -Raw
        Assert-UpgradeTest ($retireLog -match '(?s)Doing action: InstallFinalize\b.*?Doing action: RemoveExistingProducts\b.*?NARU_FIXTURE_OLD_PRODUCT_BUSY') 'Previous product did not refuse removal after the new commit.'
        Assert-UpgradeTest ([NaruMsiProductState]::MsiQueryProductStateW($products[0]) -eq 5 -and
            [NaruMsiProductState]::MsiQueryProductStateW($products[1]) -eq 5) 'A blocked retirement lost an installed product registration.'
        Assert-FixtureFile $sharedFile '0.8.0'
        Assert-FixtureFile $profileFile 'synthetic profile data'
        Invoke-FixtureMsi "/x $($products[0])" 'retire-previous-only'
        Assert-UpgradeTest ([IO.File]::Exists($shortcut) -and
            (Get-ItemPropertyValue -LiteralPath $registryPath -Name InstallDir).TrimEnd('\') -eq $installDir) 'Removing the older product damaged the new registration or shortcut.'
    } else {
        Invoke-FixtureMsi "/i `"$($packages[1])`"" 'upgrade-stable'
    }
    Assert-UpgradeTest ([NaruMsiProductState]::MsiQueryProductStateW($products[0]) -eq -1) 'The beta remained registered after upgrade.'
    Assert-UpgradeTest ([NaruMsiProductState]::MsiQueryProductStateW($products[1]) -eq 5) 'Stable product was not registered.'
    Assert-UpgradeTest ([IO.File]::Exists($shortcut) -and ![IO.File]::Exists($betaShortcut)) 'The former beta shortcut was not replaced by the stable shortcut.'
    $capKey = Join-Path $registryPath 'Software\Clients\StartMenuInternet\NaruBrowser\Capabilities'
    Assert-UpgradeTest ((Get-ItemPropertyValue -LiteralPath $capKey -Name ApplicationName) -ceq $name) 'Default Apps still displays the previous product name.'
    Assert-FixtureFile $sharedFile '0.8.0'
    $installedDll = Join-Path $installDir 'equal-version.dll'
    Assert-UpgradeTest ((Get-FileHash -LiteralPath $installedDll).Hash -ceq (Get-FileHash -LiteralPath $versioned).Hash) 'DLL with the same Windows file version was not updated.'
    Assert-FixtureFile (Join-Path $installDir 'unchanged.txt') 'shared unchanged bytes'
    Assert-UpgradeTest ((Get-FileHash -LiteralPath (Join-Path $installDir 'unchanged.dll')).Hash -ceq (Get-FileHash -LiteralPath $firstDll).Hash) 'Unchanged versioned DLL was lost.'
    Assert-FixtureFile $personalFile 'user note'
    Assert-FixtureFile $newFile 'v2 only'
    Assert-UpgradeTest (!(Test-Path -LiteralPath (Split-Path -Parent $obsoleteFile))) 'The retired payload directory survived the upgrade.'
    Assert-FixtureFile $profileFile 'synthetic profile data'

    [IO.File]::Delete($sharedFile)
    [IO.File]::Delete($shortcut)
    Remove-ItemProperty -LiteralPath $registryPath -Name InstallDir
    Invoke-FixtureMsi "/fomus `"$($packages[1])`"" 'repair-stable'
    Assert-FixtureFile $sharedFile '0.8.0'
    Assert-UpgradeTest ([IO.File]::Exists($shortcut) -and (Get-ItemPropertyValue -LiteralPath $registryPath -Name InstallDir).TrimEnd('\') -eq $installDir) 'Repair did not restore the shortcut and InstallDir anchor.'
    Assert-FixtureFile $profileFile 'synthetic profile data'

    Invoke-FixtureMsi "/x $($products[1])" 'uninstall-stable'
    Assert-UpgradeTest ([NaruMsiProductState]::MsiQueryProductStateW($products[1]) -eq -1) 'Stable product remained registered after uninstall.'
    Assert-FixtureFile $personalFile 'user note'
    Assert-UpgradeTest (@(Get-ChildItem -LiteralPath $installDir -Force).Count -eq 1 -and ![IO.File]::Exists($shortcut) -and !(Test-Path -LiteralPath $registryPath)) 'Uninstall left installed files, shortcut or registry keys.'
    Assert-FixtureFile $profileFile 'synthetic profile data'
    if ($CheckRollback) {
        Assert-UpgradeTest ($rollbackProblems.Count -eq 0) ('Automatic rollback was incomplete: ' + ($rollbackProblems -join ', '))
    }
    $passed = $true
} finally {
    try {
        $cleanupFailed = $false
        for ($i = $products.Count - 1; $i -ge 0; $i--) {
            $product = $products[$i]
            if ([NaruMsiProductState]::MsiQueryProductStateW($product) -ne -1) {
                try {
                    Invoke-FixtureMsi "/x $product" "cleanup-$product"
                    Assert-UpgradeTest ([NaruMsiProductState]::MsiQueryProductStateW($product) -eq -1) "Synthetic product remains registered: $product"
                } catch {
                    $cleanupFailed = $true
                    Write-Warning $_
                }
            }
        }
        if ($passed -and !$cleanupFailed) {
            Assert-UpgradeTest ((Get-LocalBetaPath $root) -ceq (Join-Path $tempRoot $name)) 'Fixture cleanup target changed.'
            $null = @(Get-BetaFiles $root)
            Remove-Item -LiteralPath $root -Recurse -Force
        } elseif (Test-Path -LiteralPath $root) { Write-Warning "Fixture logs kept for inspection: $root" }
        if ($passed -and $cleanupFailed) { throw 'Synthetic product cleanup did not complete.' }
    } finally {
        $env:TEMP = $previousTemp
        $env:TMP = $previousTmp
    }
}
'Windows installer upgrade, repair and uninstall checks passed.'
