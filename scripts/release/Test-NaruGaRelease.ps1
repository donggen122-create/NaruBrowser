# Verifies Naru Browser Public GA (stable) release artifacts (ZIP, MSI, ReleaseManifest, SHA256SUMS.txt),
# and optionally cross-checks them against naru-cli update verify. When -ReleaseDir is omitted, builds
# and verifies a self-contained disposable GA fixture under .tools/temp (and exercises negative guards).
[CmdletBinding()]
param(
    [string]$ReleaseDir,
    [ValidatePattern('^(0|[1-9][0-9]{0,2})\.(0|[1-9][0-9]{0,2})\.(0|[1-9][0-9]?)$')]
    [string]$Version = '1.0.0',
    [string]$CliPath,
    [switch]$RequireSigned
)

$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
. (Join-Path $repoRoot 'scripts\beta\BetaPackage.ps1')
. (Join-Path $repoRoot 'scripts\beta\SignBeta.ps1')
. (Join-Path $repoRoot 'scripts\windows-installer\NaruMsi.ps1')

function Assert-GaTest([bool]$Condition, [string]$Message) {
    if (!$Condition) { throw $Message }
}

function Expect-GaFailure([scriptblock]$Call, [string]$ExpectedPattern) {
    try {
        & $Call | Out-Null
    } catch {
        Assert-GaTest ($_.Exception.Message -like "*$ExpectedPattern*") "Unexpected failure: $_"
        return
    }
    throw "Expected failure matching '$ExpectedPattern', but call succeeded."
}

function Assert-GaManifestPublishedAt([string]$RawJson, $ManifestObj) {
    $published = $ManifestObj.published_at
    $utcMatch = [regex]::Match($RawJson, '"published_at"\s*:\s*"(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z)"')
    Assert-GaTest $utcMatch.Success 'Manifest published_at must be RFC3339 UTC ending in Z.'
    $rawUtcText = $utcMatch.Groups[1].Value
    $rawDto = [DateTimeOffset]::MinValue
    Assert-GaTest ([DateTimeOffset]::TryParse(
        $rawUtcText,
        [System.Globalization.CultureInfo]::InvariantCulture,
        [System.Globalization.DateTimeStyles]::AssumeUniversal -bor [System.Globalization.DateTimeStyles]::AdjustToUniversal,
        [ref]$rawDto
    )) 'Manifest published_at is not a valid RFC3339 UTC timestamp.'

    if ($published -is [string]) {
        Assert-GaTest ($published -cmatch '^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(\.\d+)?Z$') 'Manifest published_at must be RFC3339 UTC.'
        Assert-GaTest ($published -ceq $rawUtcText) 'Manifest published_at string mismatch against raw JSON.'
        return
    }
    if ($published -is [DateTime]) {
        Assert-GaTest ($published.Kind -ne [DateTimeKind]::Unspecified) 'Manifest published_at DateTime kind must not be Unspecified.'
        $utcVal = $published.ToUniversalTime()
        Assert-GaTest ($utcVal -eq $rawDto.UtcDateTime) 'Manifest published_at DateTime value mismatch.'
        return
    }
    if ($published -is [DateTimeOffset]) {
        Assert-GaTest ($published.Offset -eq [TimeSpan]::Zero) 'Manifest published_at DateTimeOffset must have zero offset.'
        Assert-GaTest ($published.UtcDateTime -eq $rawDto.UtcDateTime) 'Manifest published_at DateTimeOffset mismatch.'
        return
    }
    throw "Unsupported manifest published_at type: $($published.GetType().FullName)"
}

function Get-CertSha256Hex($Certificate) {
    $sha256Alg = [Security.Cryptography.SHA256]::Create()
    try {
        return [BitConverter]::ToString($sha256Alg.ComputeHash($Certificate.RawData)).Replace('-', '').ToLowerInvariant()
    } finally {
        $sha256Alg.Dispose()
    }
}

function Invoke-GaReleaseVerification([string]$TargetDir, [string]$Ver, [string]$CliExe, [bool]$NeedSigned) {
    if ($NeedSigned) {
        Assert-GaTest (-not [string]::IsNullOrWhiteSpace($CliExe)) '-RequireSigned requires -CliPath pointing to naru-cli.exe.'
        Assert-GaTest ([IO.File]::Exists($CliExe)) "CLI executable required for -RequireSigned not found: $CliExe"
    }

    $expectedMsiVer = ConvertTo-NaruMsiVersion $Ver
    Assert-GaTest ($expectedMsiVer.Channel -ceq 'stable') 'Target version must map to stable channel.'

    $msiName = "NaruBrowser-$Ver-win-x64.msi"
    $zipName = "NaruBrowser-$Ver-win-x64.zip"
    $manifestName = "naru-release-manifest-$Ver.json"

    $msiPath = Join-Path $TargetDir $msiName
    $zipPath = Join-Path $TargetDir $zipName
    $manifestPath = Join-Path $TargetDir $manifestName
    $sumsPath = Join-Path $TargetDir 'SHA256SUMS.txt'

    foreach ($p in $msiPath, "$msiPath.sha256", $zipPath, "$zipPath.sha256", $manifestPath, "$manifestPath.sha256", $sumsPath) {
        Assert-GaTest ([IO.File]::Exists($p)) "Missing release artifact: $p"
    }

    # 1. Verify SHA256SUMS.txt strictly (exact 3 artifacts, valid hex, zero path separators).
    $sumLines = @([IO.File]::ReadAllLines($sumsPath) | Where-Object { $_ -ne '' })
    Assert-GaTest ($sumLines.Count -eq 3) "SHA256SUMS.txt must contain exactly 3 lines (got $($sumLines.Count))."
    $sumMap = @{}
    foreach ($line in $sumLines) {
        Assert-GaTest ($line -match '^([0-9a-f]{64})  ([A-Za-z0-9._-]+)$') "Malformed SHA256SUMS line: $line"
        $sumMap[$Matches[2]] = $Matches[1]
    }
    foreach ($name in $msiName, $zipName, $manifestName) {
        Assert-GaTest ($sumMap.ContainsKey($name)) "SHA256SUMS.txt is missing $name"
        $fileOnDisk = Join-Path $TargetDir $name
        $actual = (Get-FileHash -LiteralPath $fileOnDisk -Algorithm SHA256).Hash.ToLowerInvariant()
        $sidecar = [IO.File]::ReadAllText("$fileOnDisk.sha256").Trim().ToLowerInvariant()
        Assert-GaTest ($actual -ceq $sumMap[$name]) "SHA256SUMS mismatch for $name"
        Assert-GaTest ($actual -ceq $sidecar) "Sidecar .sha256 mismatch for $name"
    }

    # 2. Verify ReleaseManifest JSON strictly (compatible with PS 5.1 strings and PS 7 DateTime coercion).
    $rawManifestText = [IO.File]::ReadAllText($manifestPath, [Text.UTF8Encoding]::new($false))
    $relManifest = $rawManifestText | ConvertFrom-Json
    Assert-GaTest ($relManifest.schema_version -eq 1) 'Manifest schema_version must equal 1.'
    Assert-GaTest ($relManifest.channel -ceq 'stable') 'Manifest channel must equal stable.'
    Assert-GaTest ($relManifest.version -ceq $Ver) 'Manifest version mismatch.'
    Assert-GaManifestPublishedAt $rawManifestText $relManifest
    Assert-GaTest ($relManifest.msi_url -ceq "$($relManifest.msi_url)" -and $relManifest.msi_url.StartsWith('https://')) 'msi_url must use https://'
    Assert-GaTest ($relManifest.zip_url.StartsWith('https://')) 'zip_url must use https://'
    Assert-GaTest ($relManifest.msi_sha256 -ceq $sumMap[$msiName]) 'Manifest msi_sha256 mismatch.'
    Assert-GaTest ($relManifest.zip_sha256 -ceq $sumMap[$zipName]) 'Manifest zip_sha256 mismatch.'
    Assert-GaTest ([int64]$relManifest.msi_bytes -eq (Get-Item -LiteralPath $msiPath).Length) 'Manifest msi_bytes mismatch.'
    Assert-GaTest ([int64]$relManifest.zip_bytes -eq (Get-Item -LiteralPath $zipPath).Length) 'Manifest zip_bytes mismatch.'

    $expectedSignerSha1 = $null
    if ($NeedSigned) {
        $msiSig = Assert-BetaSigned $msiPath $null
        $expectedSignerSha1 = $msiSig.SignerCertificate.Thumbprint
        if ($relManifest.PSObject.Properties['thumbprint_pin'] -and $relManifest.thumbprint_pin) {
            $msiCertSha256 = Get-CertSha256Hex $msiSig.SignerCertificate
            Assert-GaTest ($msiCertSha256 -ceq $relManifest.thumbprint_pin.ToLowerInvariant()) "MSI signer SHA-256 ($msiCertSha256) does not match manifest thumbprint_pin."
        }
        $null = Assert-BetaSigned $CliExe $expectedSignerSha1
    }

    # 3. Verify GA ZIP contents + manifest.json + extension/manifest.json inside isolated temp folder.
    $tempRoot = Get-LocalBetaPath (Join-Path $repoRoot '.tools\temp')
    [IO.Directory]::CreateDirectory($tempRoot) | Out-Null
    $unpack = Join-Path $tempRoot ("ga-unpack-" + [guid]::NewGuid().ToString('N'))
    try {
        $archive = [IO.Compression.ZipFile]::OpenRead($zipPath)
        try {
            $zipRootPrefix = (Get-LocalBetaPath $unpack).TrimEnd('\') + '\'
            foreach ($entry in $archive.Entries) {
                $rel = $entry.FullName.Replace('\', '/')
                if ($rel.EndsWith('/')) { continue }
                Assert-BetaRelativePath $rel
                Assert-GaTest (!$rel.StartsWith('../') -and !$rel.Contains('/../')) "Unsafe ZIP entry: $rel"
                $dest = [IO.Path]::GetFullPath((Join-Path $unpack $rel))
                Assert-GaTest $dest.StartsWith($zipRootPrefix, [StringComparison]::OrdinalIgnoreCase) "ZIP slip blocked: $rel"
                [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($dest)) | Out-Null
                [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $dest, $true)
            }
        } finally {
            $archive.Dispose()
        }
        $zipManifest = [IO.File]::ReadAllText((Join-Path $unpack 'manifest.json'), [Text.UTF8Encoding]::new($false)) | ConvertFrom-Json
        Assert-GaTest ($zipManifest.schema -eq 1 -and $zipManifest.channel -ceq 'stable' -and $zipManifest.version -ceq $Ver) 'ZIP manifest metadata mismatch.'
        $zipFileMap = @{}
        foreach ($entry in $zipManifest.files) {
            Assert-BetaRelativePath $entry.path
            $full = Join-Path $unpack ($entry.path.Replace('/', '\'))
            Assert-GaTest ([IO.File]::Exists($full)) "ZIP missing payload file: $($entry.path)"
            $item = Get-Item -LiteralPath $full
            Assert-GaTest ($item.Length -eq $entry.bytes) "ZIP size mismatch: $($entry.path)"
            Assert-GaTest ((Get-FileHash -LiteralPath $full -Algorithm SHA256).Hash -ieq $entry.sha256) "ZIP hash mismatch: $($entry.path)"
            $zipFileMap[$entry.path] = $true
        }
        foreach ($req in 'naru-cef.exe', 'naru-cef.dll', 'libcef.dll', 'naru-browser-mcp.exe', 'naru-pdf-text.exe', 'naru-open.exe', 'naru-cli.exe', 'extension/manifest.json') {
            Assert-GaTest ($zipFileMap.ContainsKey($req)) "ZIP missing required file: $req"
        }
        if ($NeedSigned) {
            foreach ($signedBin in 'naru-cef.exe', 'naru-cef.dll', 'naru-browser-mcp.exe', 'naru-pdf-text.exe', 'naru-open.exe', 'naru-cli.exe') {
                $binPath = Join-Path $unpack $signedBin
                $binSig = Assert-BetaSigned $binPath $expectedSignerSha1
                if ($relManifest.PSObject.Properties['thumbprint_pin'] -and $relManifest.thumbprint_pin) {
                    $binCertSha256 = Get-CertSha256Hex $binSig.SignerCertificate
                    Assert-GaTest ($binCertSha256 -ceq $relManifest.thumbprint_pin.ToLowerInvariant()) "ZIP $signedBin signer SHA-256 mismatch against manifest thumbprint_pin."
                }
            }
        }
        $extMan = [IO.File]::ReadAllText((Join-Path $unpack 'extension\manifest.json'), [Text.UTF8Encoding]::new($false)) | ConvertFrom-Json
        Assert-GaTest ($extMan.version -ceq $Ver) "ZIP extension/manifest.json version ($($extMan.version)) != $Ver"
    } finally {
        if (Test-Path -LiteralPath $unpack) { Remove-Item -LiteralPath $unpack -Recurse -Force }
    }

    # 4. Verify GA MSI tables strictly via NaruMsiDatabase::OpenReadOnly.
    $db = [NaruMsiDatabase]::OpenReadOnly($msiPath)
    try {
        $props = @{}
        foreach ($row in Get-NaruMsiRows $db 'SELECT `Property`, `Value` FROM `Property`') {
            $props[$row.Property] = $row.Value
        }
        Assert-GaTest ($props['ProductName'] -ceq 'Naru Browser') "MSI ProductName expected 'Naru Browser', got '$($props['ProductName'])'"
        Assert-GaTest ($props['ProductVersion'] -ceq $expectedMsiVer.ProductVersion) "MSI ProductVersion mismatch."
        Assert-GaTest ($props['UpgradeCode'] -ceq $script:NaruUpgradeCode) "MSI UpgradeCode mismatch."
        Assert-GaTest ($props['NARURELEASE'] -ceq $Ver) "MSI NARURELEASE mismatch."

        $upgrades = @(Get-NaruMsiRows $db 'SELECT * FROM `Upgrade`')
        $olderRow = $upgrades | Where-Object { $_.ActionProperty -eq 'OLDERFOUND' } | Select-Object -First 1
        $newerRow = $upgrades | Where-Object { $_.ActionProperty -eq 'NEWERFOUND' } | Select-Object -First 1
        Assert-GaTest ($null -ne $olderRow -and $olderRow.VersionMax -ceq $expectedMsiVer.ProductVersion -and $olderRow.Attributes -eq 512) 'MSI OLDERFOUND rule invalid.'
        Assert-GaTest ($null -ne $newerRow -and $newerRow.VersionMin -ceq $expectedMsiVer.ProductVersion -and ($newerRow.Attributes -band 256) -eq 0 -and ($newerRow.Attributes -band 2) -eq 2) 'MSI NEWERFOUND rule must be MinExclusive.'

        $conds = @(Get-NaruMsiRows $db 'SELECT `Condition` FROM `LaunchCondition`' | ForEach-Object Condition)
        foreach ($requiredCond in 'NOT NEWERFOUND OR Installed', 'NOT ALLUSERS', 'VersionNT64') {
            Assert-GaTest ($requiredCond -in $conds) "MSI missing LaunchCondition: $requiredCond"
        }

        $msiFiles = @(Get-NaruMsiRows $db 'SELECT `FileName` FROM `File`' | ForEach-Object { $_.FileName.Split('|')[-1] })
        foreach ($req in 'naru-cef.exe', 'naru-cef.dll', 'libcef.dll', 'naru-browser-mcp.exe', 'naru-pdf-text.exe', 'naru-open.exe', 'naru-cli.exe', 'manifest.json') {
            Assert-GaTest ($req -in $msiFiles) "MSI File table missing: $req"
        }
    } finally {
        $db.Dispose()
    }

    # 5. Rust naru-cli update verify cross-check (mandatory when -RequireSigned).
    if ($NeedSigned -or $CliExe) {
        Assert-GaTest ([IO.File]::Exists($CliExe)) "CLI executable not found: $CliExe"
        foreach ($artifact in $msiPath, $zipPath) {
            $cliArgs = @('--json', 'update', 'verify', $artifact, '--manifest', $manifestPath)
            if (!$NeedSigned) { $cliArgs += '--allow-unsigned' }
            $rawJson = & $CliExe @cliArgs
            Assert-GaTest ($LASTEXITCODE -eq 0) "naru-cli update verify failed on $artifact (exit=$LASTEXITCODE)"
            $parsed = $rawJson | ConvertFrom-Json
            Assert-GaTest ($parsed.ok -eq $true) "naru-cli update verify JSON ok != true on $artifact"
        }
    }
}

$builder = Join-Path $PSScriptRoot 'New-NaruGaRelease.ps1'

if ($ReleaseDir) {
    $resolvedDir = Get-LocalBetaPath $ReleaseDir
    $resolvedCli = if ($CliPath) { Get-LocalBetaPath $CliPath } else { $null }
    Invoke-GaReleaseVerification $resolvedDir $Version $resolvedCli $RequireSigned.IsPresent
    "Verified Public GA release in $resolvedDir (v$Version)"
    exit 0
}

# Self-contained synthetic test mode.
$tempRoot = Get-LocalBetaPath (Join-Path $repoRoot '.tools\temp')
[IO.Directory]::CreateDirectory($tempRoot) | Out-Null
$fixtureRoot = Join-Path $tempRoot ("ga-fixture-" + [guid]::NewGuid().ToString('N'))
$bundle = Join-Path $fixtureRoot 'bundle'
$outDir = Join-Path $fixtureRoot 'out'
$passed = $false
try {
    [IO.Directory]::CreateDirectory((Join-Path $bundle 'extension')) | Out-Null
    [IO.Directory]::CreateDirectory((Join-Path $bundle 'locales')) | Out-Null
    foreach ($name in 'naru-cef.exe', 'naru-cef.dll', 'libcef.dll', 'naru-browser-mcp.exe', 'naru-pdf-text.exe', 'naru-open.exe', 'naru-cli.exe') {
        [IO.File]::WriteAllText((Join-Path $bundle $name), ("fixture-$name-" + ('X' * 1200)), [Text.UTF8Encoding]::new($false))
    }
    [IO.File]::WriteAllText((Join-Path $bundle 'extension\manifest.json'), "{""manifest_version"":3,""name"":""나루"",""version"":""$Version""}", [Text.UTF8Encoding]::new($false))
    [IO.File]::WriteAllText((Join-Path $bundle 'locales\ko.pak'), 'ko', [Text.UTF8Encoding]::new($false))
    [IO.File]::WriteAllText((Join-Path $bundle 'naru_cef.pdb'), 'excluded debug symbols', [Text.UTF8Encoding]::new($false))
    Copy-Item -LiteralPath (Join-Path $repoRoot 'cef-host\naru.ico') -Destination (Join-Path $bundle 'naru.ico')

    # Negative guards on New-NaruGaRelease.ps1
    Expect-GaFailure { & $builder -Source $bundle -Version '1.0.0-beta.1' -OutputDir $outDir } 'Cannot validate argument'
    Expect-GaFailure { & $builder -Source $bundle -Version '256.0.0' -OutputDir $outDir } 'exceeds the MSI range'
    Expect-GaFailure { & $builder -Source $bundle -Version '1.0.0' -OutputDir $outDir -BaseDownloadUrl 'http://releases.example/win' } 'https://'
    Expect-GaFailure { & $builder -Source $bundle -Version '1.0.0' -OutputDir $outDir -BaseDownloadUrl 'https://naru-api.localhost/win' } 'local or internal'
    Expect-GaFailure { & $builder -Source $bundle -Version '1.0.0' -OutputDir $outDir -BaseDownloadUrl 'https://192.168.1.10/win' } 'private'
    Expect-GaFailure { & $builder -Source $bundle -Version '1.0.0' -OutputDir $outDir -BaseDownloadUrl 'https://[::ffff:127.0.0.1]/win' } 'loopback'
    Expect-GaFailure { & $builder -Source $bundle -Version '1.0.0' -OutputDir $outDir -BaseDownloadUrl 'https://[::ffff:169.254.169.254]/win' } 'private'
    Expect-GaFailure { & $builder -Source $bundle -Version '1.0.0' -OutputDir $outDir -BaseDownloadUrl 'https://[64:ff9b::7f00:1]/win' } 'non-public IPv6'
    Expect-GaFailure { & $builder -Source $bundle -Version '1.0.0' -OutputDir $outDir -BaseDownloadUrl 'https://[2002:7f00:1::1]/win' } 'non-public IPv6'
    Expect-GaFailure { & $builder -Source $bundle -Version '1.0.0' -OutputDir $outDir -BaseDownloadUrl 'https://198.18.0.1/win' } 'private'
    Expect-GaFailure { & $builder -Source $bundle -Version '1.0.0' -OutputDir $outDir -BaseDownloadUrl 'https://intranet/win' } 'qualified public domain'
    Expect-GaFailure { & $builder -Source $bundle -Version '1.0.0' -OutputDir $outDir -BaseDownloadUrl 'https://intranet./win' } 'qualified public domain'
    Expect-GaFailure { & $builder -Source $bundle -Version '1.0.0' -OutputDir $outDir -BaseDownloadUrl ("https://downloads.narubrowser.org/" + [char]0x202E + "win") } 'control or BiDi'
    Expect-GaFailure { & $builder -Source $bundle -Version '1.0.0' -OutputDir $outDir -BaseDownloadUrl ("https://downloads.narubrowser.org/" + [char]::ConvertFromUtf32(0xE0001) + "win") } 'control or BiDi'

    # Positive build + verification
    & $builder -Source $bundle -Version $Version -OutputDir $outDir -BaseDownloadUrl 'https://downloads.narubrowser.org/win/' -ReleaseNotesUrl 'https://downloads.narubrowser.org/notes/1.0.0' | Out-Null
    $resolvedCli = if ($CliPath) { Get-LocalBetaPath $CliPath } else { $null }
    Invoke-GaReleaseVerification $outDir $Version $resolvedCli $false

    # Negative guards for RequireSigned (fail-closed without CliPath, missing CliPath, and unsigned fixture)
    Expect-GaFailure { Invoke-GaReleaseVerification $outDir $Version $null $true } 'requires -CliPath'
    Expect-GaFailure { Invoke-GaReleaseVerification $outDir $Version (Join-Path $fixtureRoot 'missing-naru-cli.exe') $true } 'not found'
    Expect-GaFailure { Invoke-GaReleaseVerification $outDir $Version (Join-Path $bundle 'naru-cli.exe') $true } 'Signature is not valid'

    # Negative & PS 7 DateTime-coercion checks for Assert-GaManifestPublishedAt
    $sampleRawUtc = '{"published_at":"2026-11-24T01:28:57Z"}'
    $dtUtc = [DateTime]::SpecifyKind([DateTime]::new(2026, 11, 24, 1, 28, 57), [DateTimeKind]::Utc)
    Assert-GaManifestPublishedAt $sampleRawUtc ([pscustomobject]@{ published_at = '2026-11-24T01:28:57Z' })
    Assert-GaManifestPublishedAt $sampleRawUtc ([pscustomobject]@{ published_at = $dtUtc })
    Assert-GaManifestPublishedAt $sampleRawUtc ([pscustomobject]@{ published_at = [DateTimeOffset]::new($dtUtc, [TimeSpan]::Zero) })
    Expect-GaFailure { Assert-GaManifestPublishedAt '{"published_at":"2026-11-24T01:28:57+09:00"}' ([pscustomobject]@{ published_at = '2026-11-24T01:28:57+09:00' }) } 'RFC3339 UTC'
    Expect-GaFailure { Assert-GaManifestPublishedAt '{"published_at":"not-a-date"}' ([pscustomobject]@{ published_at = 'not-a-date' }) } 'RFC3339 UTC'

    # Ensure trailing slash was normalized cleanly in manifest URLs.
    $manifest = [IO.File]::ReadAllText((Join-Path $outDir "naru-release-manifest-$Version.json"), [Text.UTF8Encoding]::new($false)) | ConvertFrom-Json
    Assert-GaTest ($manifest.msi_url -ceq "https://downloads.narubrowser.org/win/NaruBrowser-$Version-win-x64.msi") 'BaseDownloadUrl trailing slash normalization failed.'

    # Refuse overwriting existing artifacts.
    Expect-GaFailure { & $builder -Source $bundle -Version $Version -OutputDir $outDir } 'overwrite'

    $passed = $true
    "Test-NaruGaRelease synthetic fixture PASS (v$Version)"
} finally {
    if ($passed -and (Test-Path -LiteralPath $fixtureRoot)) {
        Remove-Item -LiteralPath $fixtureRoot -Recurse -Force
    }
}
