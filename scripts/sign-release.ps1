<#
.SYNOPSIS
    Signs all 6 Naru release deliverables with Authenticode SHA-256 + RFC 3161 timestamp
    and verifies every signature with `signtool.exe verify /pa /v` and `Get-AuthenticodeSignature`.
.DESCRIPTION
    Sprint S8 Phase 8D release signing pipeline (`S7_S8_IMPL_SPEC.md` Section 2.2.D).
    Targets:
      1. bootstrap.exe (or naru-cef.exe bootstrap host)
      2. naru-cef.dll
      3. naru-cli.exe
      4. naru-pdf-text.exe
      5. naru-server.exe
      6. NaruBrowser-<ver>.msi (when -MsiPath is supplied or found in -BundleDir)
    Aborts immediately (`exit 1`) if any target is missing, unsigned, untrusted, or lacks a timestamp.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$BundleDir,

    [Parameter(Mandatory = $true)]
    [ValidatePattern('^[0-9A-Fa-f]{40}$')]
    [string]$CertThumbprint,

    [string]$TimestampUrl = 'http://timestamp.digicert.com',

    [string]$MsiPath = '',

    [string]$ServerPath = '',

    [string]$SignTool = '',

    [switch]$MachineStore,

    [switch]$DryRun,

    [string]$EvidencePath = ''
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$CodeSigningEku = '1.3.6.1.5.5.7.3.3'
$RequiredBinaries = @(
    'bootstrap.exe',
    'naru-cef.dll',
    'naru-cli.exe',
    'naru-pdf-text.exe',
    'naru-server.exe',
    'naru-open.exe'
)
$OptionalCompanionBinaries = @(
    'naru-browser-mcp.exe'
)

function Assert-TimestampEndpoint([string]$Url) {
    $parsed = $null
    if (-not [Uri]::TryCreate($Url, [UriKind]::Absolute, [ref]$parsed) -or ($parsed.Scheme -notin @('http', 'https'))) {
        throw "Invalid RFC 3161 timestamp server URL: $Url"
    }
}

function Resolve-SigningCertificate([string]$Thumbprint, [switch]$UseMachineStore) {
    $storePath = if ($UseMachineStore) { 'Cert:\LocalMachine\My' } else { 'Cert:\CurrentUser\My' }
    $cert = Get-ChildItem -LiteralPath $storePath -ErrorAction SilentlyContinue |
        Where-Object { $_.Thumbprint -ieq $Thumbprint } |
        Select-Object -First 1
    if (-not $cert) {
        throw "Code-signing certificate $Thumbprint was not found in $storePath."
    }
    $nowUtc = [datetime]::UtcNow
    if (-not $cert.HasPrivateKey) {
        throw "Code-signing certificate $Thumbprint has no private key."
    }
    if ($nowUtc -lt $cert.NotBefore.ToUniversalTime() -or $nowUtc -ge $cert.NotAfter.ToUniversalTime()) {
        throw "Code-signing certificate $Thumbprint is outside its validity window."
    }
    $ekus = @(
        $cert.Extensions |
            Where-Object { $_ -is [Security.Cryptography.X509Certificates.X509EnhancedKeyUsageExtension] } |
            ForEach-Object { $_.EnhancedKeyUsages | ForEach-Object { $_.Value } }
    )
    if ($ekus -notcontains $CodeSigningEku) {
        throw "Certificate $Thumbprint does not carry the Code Signing EKU ($CodeSigningEku)."
    }
    return $cert
}

function Find-SignToolExecutable([string]$ExplicitPath) {
    if ($ExplicitPath) {
        if (-not (Test-Path -LiteralPath $ExplicitPath -PathType Leaf)) {
            throw "Specified signtool.exe does not exist: $ExplicitPath"
        }
        return (Resolve-Path -LiteralPath $ExplicitPath).Path
    }
    $cmd = Get-Command signtool.exe -ErrorAction SilentlyContinue
    if ($cmd) {
        return $cmd.Source
    }
    $kitsRoot = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\bin'
    if (Test-Path -LiteralPath $kitsRoot) {
        $candidate = Get-ChildItem -LiteralPath $kitsRoot -Recurse -Filter signtool.exe -ErrorAction SilentlyContinue |
            Where-Object { $_.FullName -match '\\x64\\' } |
            Sort-Object FullName -Descending |
            Select-Object -First 1
        if ($candidate) {
            return $candidate.FullName
        }
    }
    throw 'signtool.exe was not found. Install the Windows 10/11 SDK or supply -SignTool.'
}

function Resolve-ReleaseTargets([string]$RootDir, [string]$ExplicitMsi, [string]$ExplicitServer) {
    if (-not (Test-Path -LiteralPath $RootDir -PathType Container)) {
        throw "Release bundle directory does not exist: $RootDir"
    }
    $resolvedRoot = (Resolve-Path -LiteralPath $RootDir).Path
    $targets = [System.Collections.Generic.List[string]]::new()

    foreach ($name in $RequiredBinaries) {
        if ($name -eq 'naru-server.exe' -and $ExplicitServer) {
            if (-not (Test-Path -LiteralPath $ExplicitServer -PathType Leaf)) {
                throw "Specified server executable does not exist: $ExplicitServer"
            }
            $targets.Add((Resolve-Path -LiteralPath $ExplicitServer).Path)
            continue
        }
        $candidate = Join-Path $resolvedRoot $name
        if (-not (Test-Path -LiteralPath $candidate -PathType Leaf)) {
            if ($name -eq 'bootstrap.exe') {
                $alt = Join-Path $resolvedRoot 'naru-cef.exe'
                if (Test-Path -LiteralPath $alt -PathType Leaf) {
                    $targets.Add($alt)
                    continue
                }
            }
            throw "Required release binary is missing from bundle: $candidate"
        }
        $targets.Add($candidate)
    }

    foreach ($optName in $OptionalCompanionBinaries) {
        $optPath = Join-Path $resolvedRoot $optName
        if (Test-Path -LiteralPath $optPath -PathType Leaf) {
            $targets.Add($optPath)
        }
    }

    if ($ExplicitMsi) {
        if (-not (Test-Path -LiteralPath $ExplicitMsi -PathType Leaf)) {
            throw "Specified MSI installer does not exist: $ExplicitMsi"
        }
        $targets.Add((Resolve-Path -LiteralPath $ExplicitMsi).Path)
    } else {
        $msiMatches = @(Get-ChildItem -LiteralPath $resolvedRoot -Filter 'NaruBrowser-*.msi' -File -ErrorAction SilentlyContinue)
        if ($msiMatches.Count -eq 0) {
            throw "Required NaruBrowser-<ver>.msi package was not found in $resolvedRoot (or pass -MsiPath)."
        }
        if ($msiMatches.Count -gt 1) {
            $names = ($msiMatches | ForEach-Object { $_.Name }) -join ', '
            throw "Multiple MSI packages found in $resolvedRoot ($names); keep exactly 1 MSI or specify -MsiPath explicitly."
        }
        $targets.Add($msiMatches[0].FullName)
    }

    return $targets
}

function Invoke-AuthenticodeSignAndVerify(
    [string]$SignToolExe,
    [string]$TargetPath,
    [string]$Thumbprint,
    [string]$TsUrl,
    [switch]$UseMachineStore
) {
    $signArgs = @('sign', '/fd', 'SHA256', '/tr', $TsUrl, '/td', 'SHA256')
    if ($UseMachineStore) {
        $signArgs += '/sm'
    }
    $signArgs += @('/s', 'My', '/sha1', $Thumbprint, $TargetPath)

    $signOut = & $SignToolExe @signArgs 2>&1
    if ($LASTEXITCODE -ne 0) {
        throw "signtool sign failed for $TargetPath (exit $LASTEXITCODE): $signOut"
    }

    $verifyOut = & $SignToolExe @('verify', '/pa', '/v', $TargetPath) 2>&1
    if ($LASTEXITCODE -ne 0) {
        throw "signtool verify /pa /v failed for $TargetPath (exit $LASTEXITCODE): $verifyOut"
    }

    $auth = Get-AuthenticodeSignature -LiteralPath $TargetPath
    if ("$($auth.Status)" -ne 'Valid') {
        throw "Get-AuthenticodeSignature reported $($auth.Status) for $TargetPath"
    }
    if ($auth.SignerCertificate.Thumbprint -ine $Thumbprint) {
        throw "Signer thumbprint mismatch for $TargetPath"
    }
    if (-not $auth.TimeStamperCertificate) {
        throw "RFC 3161 countersignature timestamp is missing on $TargetPath"
    }

    $certDer = $auth.SignerCertificate.RawData
    $sha256 = [System.Security.Cryptography.SHA256]::Create()
    try {
        $certSha256 = ([BitConverter]::ToString($sha256.ComputeHash($certDer))).Replace('-', '').ToLowerInvariant()
    } finally {
        $sha256.Dispose()
    }
    $fileHash = (Get-FileHash -LiteralPath $TargetPath -Algorithm SHA256).Hash.ToLowerInvariant()

    return [ordered]@{
        file                     = [IO.Path]::GetFileName($TargetPath)
        path                     = $TargetPath
        file_sha256              = $fileHash
        signer_sha1_thumbprint   = $auth.SignerCertificate.Thumbprint.ToLowerInvariant()
        signer_cert_sha256       = $certSha256
        timestamper_subject      = $auth.TimeStamperCertificate.Subject
        status                   = "$($auth.Status)"
    }
}

Assert-TimestampEndpoint -Url $TimestampUrl
$targets = Resolve-ReleaseTargets -RootDir $BundleDir -ExplicitMsi $MsiPath -ExplicitServer $ServerPath

if ($DryRun) {
    $summary = [ordered]@{
        mode           = 'dry_run'
        timestamp_url  = $TimestampUrl
        target_count   = $targets.Count
        targets        = @($targets)
    }
    $summary | ConvertTo-Json -Depth 4
    exit 0
}

$null = Resolve-SigningCertificate -Thumbprint $CertThumbprint -UseMachineStore:$MachineStore
$signToolPath = Find-SignToolExecutable -ExplicitPath $SignTool

$results = [System.Collections.Generic.List[object]]::new()
foreach ($target in $targets) {
    $record = Invoke-AuthenticodeSignAndVerify `
        -SignToolExe $signToolPath `
        -TargetPath $target `
        -Thumbprint $CertThumbprint `
        -TsUrl $TimestampUrl `
        -UseMachineStore:$MachineStore
    $results.Add($record)
}

$report = [ordered]@{
    schema      = 'naru.authenticode.sign_report.v1'
    created_utc = [datetime]::UtcNow.ToString('o')
    signtool    = $signToolPath
    timestamp   = $TimestampUrl
    signed      = $results
}

if ($EvidencePath) {
    $parentDir = Split-Path -Parent $EvidencePath
    if ($parentDir -and -not (Test-Path -LiteralPath $parentDir)) {
        New-Item -ItemType Directory -Force -Path $parentDir | Out-Null
    }
    ($report | ConvertTo-Json -Depth 6) | Set-Content -LiteralPath $EvidencePath -Encoding UTF8
}

$report | ConvertTo-Json -Depth 6
