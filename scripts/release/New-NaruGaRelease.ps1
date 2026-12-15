# Builds the Public GA (stable channel) Windows x64 release artifacts for Naru Browser:
#   - NaruBrowser-<Version>-win-x64.zip (+ .sha256)
#   - NaruBrowser-<Version>-win-x64.msi (+ .sha256)
#   - naru-release-manifest-<Version>.json (+ .sha256, strictly compatible with src/update_check.rs)
#   - SHA256SUMS.txt
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Source,
    [ValidatePattern('^(0|[1-9][0-9]{0,2})\.(0|[1-9][0-9]{0,2})\.(0|[1-9][0-9]?)$')]
    [string]$Version = '1.0.0',
    [Parameter(Mandatory)][string]$OutputDir,
    [string]$BaseDownloadUrl = 'https://releases.narubrowser.org/windows',
    [string]$ReleaseNotesUrl,
    [string]$ThumbprintPin,
    [string]$Icon,
    [switch]$RequireSignedNaruBinaries
)

$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
. (Join-Path $repoRoot 'scripts\beta\BetaPackage.ps1')
. (Join-Path $repoRoot 'scripts\beta\SignBeta.ps1')
. (Join-Path $repoRoot 'scripts\windows-installer\NaruMsi.ps1')

$script:GaRequiredFiles = @(
    'naru-cef.exe',
    'naru-cef.dll',
    'libcef.dll',
    'naru-browser-mcp.exe',
    'naru-pdf-text.exe',
    'naru-open.exe',
    'naru-cli.exe',
    'extension/manifest.json'
)

function Assert-GaPublicHttpsUrl([string]$Raw, [string]$ParamName) {
    if ([string]::IsNullOrWhiteSpace($Raw) -or $Raw -ne $Raw.Trim() -or $Raw.Length -gt 512) {
        throw "Invalid URL for $ParamName."
    }
    for ($i = 0; $i -lt $Raw.Length; $i++) {
        $cat = [System.Globalization.CharUnicodeInfo]::GetUnicodeCategory($Raw, $i)
        if ([char]::IsControl($Raw, $i) -or $cat -eq [System.Globalization.UnicodeCategory]::Format -or $cat -eq [System.Globalization.UnicodeCategory]::Surrogate) {
            throw "$ParamName contains forbidden control or BiDi/format characters."
        }
        if ([char]::IsHighSurrogate($Raw, $i) -and ($i + 1) -lt $Raw.Length -and [char]::IsLowSurrogate($Raw, $i + 1)) {
            $i++
        }
    }
    $uri = $null
    if (![Uri]::TryCreate($Raw, [UriKind]::Absolute, [ref]$uri) -or $null -eq $uri) {
        throw "Could not parse URL for $ParamName."
    }
    if ($uri.Scheme -cne 'https') {
        throw "$ParamName must use https://."
    }
    if ($uri.UserInfo -or $uri.Query -or $uri.Fragment) {
        throw "$ParamName must not include userinfo, query strings, or fragments."
    }
    $hostName = $uri.DnsSafeHost.TrimEnd('.').ToLowerInvariant()
    if (!$hostName) {
        throw "$ParamName must include a valid host."
    }
    if ($hostName -eq 'localhost' -or $hostName.EndsWith('.localhost') -or $hostName.EndsWith('.local') -or $hostName.EndsWith('.internal')) {
        throw "$ParamName must not point to local or internal hosts ($hostName)."
    }
    $ip = $null
    if ([System.Net.IPAddress]::TryParse($hostName.Trim('[', ']'), [ref]$ip)) {
        if ($ip.IsIPv4MappedToIPv6) {
            $ip = $ip.MapToIPv4()
        }
        if ([System.Net.IPAddress]::IsLoopback($ip)) {
            throw "$ParamName must not point to a loopback address."
        }
        $bytes = $ip.GetAddressBytes()
        if ($ip.AddressFamily -eq [System.Net.Sockets.AddressFamily]::InterNetwork) {
            if ($bytes[0] -eq 0 -or $bytes[0] -eq 10 -or $bytes[0] -eq 127 -or
                ($bytes[0] -eq 100 -and $bytes[1] -ge 64 -and $bytes[1] -le 127) -or
                ($bytes[0] -eq 169 -and $bytes[1] -eq 254) -or
                ($bytes[0] -eq 172 -and $bytes[1] -ge 16 -and $bytes[1] -le 31) -or
                ($bytes[0] -eq 192 -and $bytes[1] -eq 0 -and ($bytes[2] -eq 0 -or $bytes[2] -eq 2)) -or
                ($bytes[0] -eq 192 -and $bytes[1] -eq 168) -or
                ($bytes[0] -eq 198 -and ($bytes[1] -eq 18 -or $bytes[1] -eq 19)) -or
                ($bytes[0] -eq 198 -and $bytes[1] -eq 51 -and $bytes[2] -eq 100) -or
                ($bytes[0] -eq 203 -and $bytes[1] -eq 0 -and $bytes[2] -eq 113) -or
                $bytes[0] -ge 224) {
                throw "$ParamName must not point to a private, link-local, or reserved IPv4 address."
            }
        } elseif ($ip.AddressFamily -eq [System.Net.Sockets.AddressFamily]::InterNetworkV6) {
            $isNat64WellKnown = ($bytes[0] -eq 0x00 -and $bytes[1] -eq 0x64 -and $bytes[2] -eq 0xFF -and $bytes[3] -eq 0x9B -and
                $bytes[4] -eq 0 -and $bytes[5] -eq 0 -and $bytes[6] -eq 0 -and $bytes[7] -eq 0 -and
                $bytes[8] -eq 0 -and $bytes[9] -eq 0 -and $bytes[10] -eq 0 -and $bytes[11] -eq 0)
            $isNat64Local = ($bytes[0] -eq 0x00 -and $bytes[1] -eq 0x64 -and $bytes[2] -eq 0xFF -and $bytes[3] -eq 0x9B -and
                $bytes[4] -eq 0x00 -and $bytes[5] -eq 0x01)
            $isTeredo = ($bytes[0] -eq 0x20 -and $bytes[1] -eq 0x01 -and $bytes[2] -eq 0x00 -and $bytes[3] -eq 0x00)
            $isDoc = ($bytes[0] -eq 0x20 -and $bytes[1] -eq 0x01 -and $bytes[2] -eq 0x0D -and $bytes[3] -eq 0xB8)
            $is6to4 = ($bytes[0] -eq 0x20 -and $bytes[1] -eq 0x02)
            $isCompat = ($bytes[0..11] | Where-Object { $_ -ne 0 }).Count -eq 0
            if ($ip.Equals([System.Net.IPAddress]::IPv6Any) -or $ip.IsIPv6LinkLocal -or $ip.IsIPv6Multicast -or $ip.IsIPv6SiteLocal -or
                (($bytes[0] -band 0xfe) -eq 0xfc) -or $isNat64WellKnown -or $isNat64Local -or $isTeredo -or $isDoc -or $is6to4 -or $isCompat) {
                throw "$ParamName must not point to a non-public IPv6 address."
            }
        }
    } elseif (!$hostName.Contains('.')) {
        throw "$ParamName must use a qualified public domain name ($hostName)."
    }
    return $Raw.TrimEnd('/')
}

function Write-GaTextWithSha256([string]$TargetPath, [string]$Content) {
    $shaPath = "$TargetPath.sha256"
    if ([IO.File]::Exists($TargetPath) -or [IO.File]::Exists($shaPath)) {
        throw "Refusing to overwrite existing release file: $TargetPath"
    }
    $pending = "$TargetPath.$([guid]::NewGuid().ToString('N')).tmp"
    $pendingSha = "$pending.sha256"
    try {
        [IO.File]::WriteAllText($pending, $Content, [Text.UTF8Encoding]::new($false))
        $hash = (Get-FileHash -LiteralPath $pending -Algorithm SHA256).Hash.ToLowerInvariant()
        [IO.File]::WriteAllText($pendingSha, $hash + "`n", [Text.UTF8Encoding]::new($false))
        [IO.File]::Move($pendingSha, $shaPath)
        try {
            [IO.File]::Move($pending, $TargetPath)
        } catch {
            if ([IO.File]::Exists($shaPath)) { [IO.File]::Delete($shaPath) }
            throw
        }
        return $hash
    } finally {
        foreach ($f in $pending, $pendingSha) {
            if ([IO.File]::Exists($f)) { [IO.File]::Delete($f) }
        }
    }
}

# `$Version` [ValidatePattern] already requires stable MAJOR.MINOR.PATCH; validate MSI octet bounds (0..255).
$null = ConvertTo-NaruMsiVersion $Version

$sourcePath = (Get-LocalBetaPath $Source).TrimEnd('\')
$outDir = Get-LocalBetaPath $OutputDir
if (!(Test-Path -LiteralPath $sourcePath -PathType Container)) {
    throw "The source bundle directory is missing: $sourcePath"
}
$sourcePrefix = $sourcePath + '\'
if ($outDir.Equals($sourcePath, [StringComparison]::OrdinalIgnoreCase) -or $outDir.StartsWith($sourcePrefix, [StringComparison]::OrdinalIgnoreCase)) {
    throw 'Write the GA release artifacts outside the source bundle directory.'
}

$cleanBaseUrl = Assert-GaPublicHttpsUrl $BaseDownloadUrl '-BaseDownloadUrl'
$cleanNotesUrl = if ($ReleaseNotesUrl) { Assert-GaPublicHttpsUrl $ReleaseNotesUrl '-ReleaseNotesUrl' } else { $null }
$cleanThumbprint = $null
if ($ThumbprintPin) {
    if ($ThumbprintPin -notmatch '^[0-9A-Fa-f]{64}$') {
        throw '-ThumbprintPin must be a 64-character hexadecimal SHA-256 thumbprint.'
    }
    $cleanThumbprint = $ThumbprintPin.ToLowerInvariant()
}

$bundleFiles = @(Get-BetaFiles $sourcePath | Where-Object { $_.Extension -ine '.pdb' } | Sort-Object -Property FullName)
$seen = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
$manifestEntries = [Collections.Generic.List[object]]::new()
foreach ($file in $bundleFiles) {
    $relative = $file.FullName.Substring($sourcePrefix.Length).Replace('\', '/')
    Assert-BetaRelativePath $relative
    if ($relative -ieq 'manifest.json') {
        throw 'Source bundle must not contain a top-level manifest.json (reserved for ZIP manifest).'
    }
    if (!$seen.Add($relative)) {
        throw "Duplicate bundle path (case-insensitive): $relative"
    }
    $manifestEntries.Add([ordered]@{
        path   = $relative
        bytes  = [int64]$file.Length
        sha256 = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
    })
}
foreach ($req in $script:GaRequiredFiles) {
    if (!$seen.Contains($req)) {
        throw "The bundle is missing required Public GA file: $req"
    }
}

$extManifestPath = Join-Path $sourcePath 'extension\manifest.json'
$extManifest = Get-Content -LiteralPath $extManifestPath -Raw -Encoding utf8 | ConvertFrom-Json
if ($extManifest.version -cne $Version) {
    throw "extension/manifest.json version ($($extManifest.version)) must equal Public GA -Version ($Version)."
}

if ($RequireSignedNaruBinaries) {
    Assert-BetaNaruBinariesSigned $sourcePath
    $primarySig = Assert-BetaSigned (Join-Path $sourcePath 'naru-cef.exe') $null
    $primarySha1 = $primarySig.SignerCertificate.Thumbprint
    foreach ($extraBin in 'naru-cef.dll', 'naru-browser-mcp.exe', 'naru-pdf-text.exe', 'naru-open.exe', 'naru-cli.exe') {
        $null = Assert-BetaSigned (Join-Path $sourcePath $extraBin) $primarySha1
    }
    if ($cleanThumbprint) {
        $sha256Alg = [Security.Cryptography.SHA256]::Create()
        try {
            $certSha256 = [BitConverter]::ToString($sha256Alg.ComputeHash($primarySig.SignerCertificate.RawData)).Replace('-', '').ToLowerInvariant()
        } finally {
            $sha256Alg.Dispose()
        }
        if ($certSha256 -cne $cleanThumbprint) {
            throw "Signed Naru binary certificate SHA-256 ($certSha256) does not match -ThumbprintPin ($cleanThumbprint)."
        }
    }
}

[IO.Directory]::CreateDirectory($outDir) | Out-Null
$zipName = "NaruBrowser-$Version-win-x64.zip"
$msiName = "NaruBrowser-$Version-win-x64.msi"
$manifestName = "naru-release-manifest-$Version.json"
$sumsName = 'SHA256SUMS.txt'

$zipPath = Join-Path $outDir $zipName
$msiPath = Join-Path $outDir $msiName
$manifestPath = Join-Path $outDir $manifestName
$sumsPath = Join-Path $outDir $sumsName

foreach ($target in $zipPath, "$zipPath.sha256", $msiPath, "$msiPath.sha256", $manifestPath, "$manifestPath.sha256", $sumsPath) {
    if ([IO.File]::Exists($target)) {
        throw "Refusing to overwrite existing output: $target"
    }
}

# 1. Build GA ZIP (standalone portable archive with root manifest.json channel='stable').
$pendingZip = "$zipPath.$([guid]::NewGuid().ToString('N')).tmp"
$pendingZipSha = "$pendingZip.sha256"
try {
    $zipManifest = [ordered]@{
        schema  = 1
        channel = 'stable'
        version = $Version
        files   = @($manifestEntries)
    }
    $archive = [IO.Compression.ZipFile]::Open($pendingZip, [IO.Compression.ZipArchiveMode]::Create)
    try {
        $writer = [IO.StreamWriter]::new($archive.CreateEntry('manifest.json').Open(), [Text.UTF8Encoding]::new($false))
        try {
            $writer.Write((ConvertTo-Json -InputObject $zipManifest -Depth 8))
        } finally {
            $writer.Dispose()
        }
        for ($i = 0; $i -lt $bundleFiles.Count; $i++) {
            $entryMeta = $manifestEntries[$i]
            $stream = [IO.File]::Open($bundleFiles[$i].FullName, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
            try {
                if ($stream.Length -ne $entryMeta.bytes -or (Get-FileHash -InputStream $stream -Algorithm SHA256).Hash -ine $entryMeta.sha256) {
                    throw "The source bundle changed while packaging ZIP: $($entryMeta.path)"
                }
                $stream.Position = 0
                $entry = $archive.CreateEntry($entryMeta.path, [IO.Compression.CompressionLevel]::Optimal).Open()
                try {
                    $stream.CopyTo($entry)
                } finally {
                    $entry.Dispose()
                }
            } finally {
                $stream.Dispose()
            }
        }
    } finally {
        $archive.Dispose()
    }
    $zipSha256 = (Get-FileHash -LiteralPath $pendingZip -Algorithm SHA256).Hash.ToLowerInvariant()
    $zipBytes = [int64](Get-Item -LiteralPath $pendingZip).Length
    [IO.File]::WriteAllText($pendingZipSha, $zipSha256 + "`n", [Text.UTF8Encoding]::new($false))
    [IO.File]::Move($pendingZipSha, "$zipPath.sha256")
    try {
        [IO.File]::Move($pendingZip, $zipPath)
    } catch {
        if ([IO.File]::Exists("$zipPath.sha256")) { [IO.File]::Delete("$zipPath.sha256") }
        throw
    }
} finally {
    foreach ($f in $pendingZip, $pendingZipSha) {
        if ([IO.File]::Exists($f)) { [IO.File]::Delete($f) }
    }
}

# 2. Build GA MSI via New-NaruInstaller.ps1 (ProductName='Naru Browser', stable UpgradeCode preserved).
$msiBuilder = Join-Path $repoRoot 'scripts\windows-installer\New-NaruInstaller.ps1'
$msiParams = @{
    Source      = $sourcePath
    Version     = $Version
    Output      = $msiPath
    ProductName = 'Naru Browser'
}
if ($Icon) { $msiParams['Icon'] = $Icon }
& $msiBuilder @msiParams | Out-Null
$msiSha256 = [IO.File]::ReadAllText("$msiPath.sha256").Trim().ToLowerInvariant()
$msiBytes = [int64](Get-Item -LiteralPath $msiPath).Length
if ((Get-FileHash -LiteralPath $msiPath -Algorithm SHA256).Hash -ine $msiSha256) {
    throw 'MSI checksum verification failed right after build.'
}

# 3. Emit Release Manifest JSON strictly matching src/update_check.rs::ReleaseManifest (#[serde(deny_unknown_fields)]).
# Note: When Authenticode-signing the MSI afterward in CI/release, re-compute the signed MSI's
# SHA-256/byte size and re-emit the manifest and SHA256SUMS.txt before publishing.
$releaseManifest = [ordered]@{
    schema_version = 1
    channel        = 'stable'
    version        = $Version
    published_at   = [DateTime]::UtcNow.ToString('yyyy-MM-ddTHH:mm:ssZ', [System.Globalization.CultureInfo]::InvariantCulture)
    msi_url        = "$cleanBaseUrl/$msiName"
    msi_sha256     = $msiSha256
    msi_bytes      = $msiBytes
    zip_url        = "$cleanBaseUrl/$zipName"
    zip_sha256     = $zipSha256
    zip_bytes      = $zipBytes
}
if ($cleanNotesUrl) {
    $releaseManifest['release_notes_url'] = $cleanNotesUrl
}
if ($cleanThumbprint) {
    $releaseManifest['thumbprint_pin'] = $cleanThumbprint
}
$manifestJson = (ConvertTo-Json -InputObject $releaseManifest -Depth 6) + "`n"
$manifestSha256 = Write-GaTextWithSha256 $manifestPath $manifestJson

# 4. Write sorted SHA256SUMS.txt atomically with LF endings (UTF-8 without BOM).
$sumRows = @(
    [ordered]@{ Name = $msiName; Hash = $msiSha256 }
    [ordered]@{ Name = $zipName; Hash = $zipSha256 }
    [ordered]@{ Name = $manifestName; Hash = $manifestSha256 }
) | Sort-Object -Property Name
$sumsBody = (($sumRows | ForEach-Object { "$($_.Hash)  $($_.Name)" }) -join "`n") + "`n"
$pendingSums = "$sumsPath.$([guid]::NewGuid().ToString('N')).tmp"
try {
    [IO.File]::WriteAllText($pendingSums, $sumsBody, [Text.UTF8Encoding]::new($false))
    [IO.File]::Move($pendingSums, $sumsPath)
} finally {
    if ([IO.File]::Exists($pendingSums)) { [IO.File]::Delete($pendingSums) }
}

"GA ZIP:      $zipPath ($zipBytes bytes, sha256=$zipSha256)"
"GA MSI:      $msiPath ($msiBytes bytes, sha256=$msiSha256)"
"GA Manifest: $manifestPath (sha256=$manifestSha256)"
"SHA256SUMS:  $sumsPath"
