# Opt-in Authenticode helpers for the Windows beta tools. Dot-source after BetaPackage.ps1.
# Certificates come only from the Windows personal certificate store (CurrentUser, or LocalMachine with -MachineStore).
$ErrorActionPreference = 'Stop'

# The only files this tooling signs, at the top level of the bundle (plus the optional targets below). Everything else is copied byte-for-byte:
# naru-cef.exe is the renamed CEF vendor bootstrap, and any other naru-* or nested file is not a Naru release binary.
$script:BetaSigningTargets = @('naru-cef.dll', 'naru-browser-mcp.exe', 'naru-pdf-text.exe')
# The shell handoff and developer CLI ship in newer bundles. Sign each when present.
$script:BetaOptionalSigningTargets = @('naru-open.exe', 'naru-cli.exe')
$script:BetaCodeSigningEku = '1.3.6.1.5.5.7.3.3'

function Test-BetaSigningTarget([string]$RelativePath) {
    return ($script:BetaSigningTargets -contains $RelativePath) -or ($script:BetaOptionalSigningTargets -contains $RelativePath)
}

function Resolve-BetaSigningCertificate([string]$Thumbprint, [switch]$MachineStore) {
    $store = if ($MachineStore) { 'Cert:\LocalMachine\My' } else { 'Cert:\CurrentUser\My' }
    $found = Get-ChildItem -LiteralPath $store -ErrorAction SilentlyContinue | Where-Object { $_.Thumbprint -ieq $Thumbprint } | Select-Object -First 1
    if (!$found) { throw "The signing certificate was not found in $store." }
    return $found
}

function Assert-BetaSigningCertificate($Certificate, [datetime]$Now = [datetime]::UtcNow) {
    if (!$Certificate.HasPrivateKey) { throw 'The signing certificate has no usable private key.' }
    if ($Now -lt $Certificate.NotBefore.ToUniversalTime()) { throw 'The signing certificate is not valid yet.' }
    if ($Now -ge $Certificate.NotAfter.ToUniversalTime()) { throw 'The signing certificate has expired.' }
    $oids = @($Certificate.Extensions | Where-Object { $_ -is [Security.Cryptography.X509Certificates.X509EnhancedKeyUsageExtension] } |
        ForEach-Object { $_.EnhancedKeyUsages | ForEach-Object { $_.Value } })
    if ($oids -notcontains $script:BetaCodeSigningEku) { throw 'The signing certificate is not a code-signing certificate.' }
}

function Assert-BetaTimestampUrl([string]$Url) {
    $uri = $null
    if (![Uri]::TryCreate($Url, [UriKind]::Absolute, [ref]$uri) -or $uri.Scheme -notin 'http', 'https') {
        throw 'An http(s) RFC 3161 timestamp URL is required.'
    }
}

function Find-BetaSignTool([string]$Explicit) {
    if ($Explicit) {
        if (!(Test-Path -LiteralPath $Explicit -PathType Leaf)) { throw 'The signtool.exe path does not exist.' }
        return (Resolve-Path -LiteralPath $Explicit).Path
    }
    $command = Get-Command signtool.exe -ErrorAction SilentlyContinue
    if ($command) { return $command.Source }
    $kits = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\bin'
    $found = if (Test-Path -LiteralPath $kits) {
        Get-ChildItem -LiteralPath $kits -Recurse -Filter signtool.exe -ErrorAction SilentlyContinue |
            Where-Object { $_.FullName -match '\\x64\\' } | Sort-Object FullName -Descending | Select-Object -First 1
    }
    if (!$found) { throw 'signtool.exe was not found. Install the Windows SDK or pass -SignTool.' }
    return $found.FullName
}

function Invoke-BetaSign([string]$SignTool, [string]$Path, [string]$Thumbprint, [string]$TimestampUrl, [switch]$MachineStore) {
    $arguments = @('sign', '/fd', 'SHA256', '/tr', $TimestampUrl, '/td', 'SHA256')
    if ($MachineStore) { $arguments += '/sm' }
    $arguments += @('/s', 'My', '/sha1', $Thumbprint, $Path)
    $null = & $SignTool @arguments 2>&1
    if ($LASTEXITCODE -ne 0) { throw "signtool failed for $([IO.Path]::GetFileName($Path)) (exit $LASTEXITCODE)." }
}

# Succeeds only for a Valid signature (by the expected certificate, when given) that carries a countersignature timestamp.
function Assert-BetaSigned([string]$Path, [string]$ExpectedThumbprint) {
    $name = [IO.Path]::GetFileName($Path)
    $signature = Get-AuthenticodeSignature -LiteralPath $Path
    if ("$($signature.Status)" -ne 'Valid') { throw "Signature is not valid for ${name}: $($signature.Status)" }
    if ($ExpectedThumbprint -and $signature.SignerCertificate.Thumbprint -ine $ExpectedThumbprint) {
        throw "Signature of $name was made by a different certificate."
    }
    if (!$signature.TimeStamperCertificate) { throw "Signature of $name has no timestamp." }
    return $signature
}

# Strict: the named trio must all exist at the top level of the bundle and each must be validly signed and timestamped,
# as must every optional target the bundle contains.
function Assert-BetaNaruBinariesSigned([string]$Root) {
    $prefix = $Root.TrimEnd('\') + '\'
    $top = @(Get-BetaFiles $Root | Where-Object { $_.FullName.Substring($prefix.Length) -notmatch '[\\/]' })
    $targets = foreach ($name in $script:BetaSigningTargets) {
        $file = $top | Where-Object { $_.Name -ieq $name } | Select-Object -First 1
        if (!$file) { throw "The bundle is missing $name" }
        $file
    }
    $targets = @($targets) + @(foreach ($name in $script:BetaOptionalSigningTargets) {
        $top | Where-Object { $_.Name -ieq $name } | Select-Object -First 1
    })
    foreach ($file in $targets) { $null = Assert-BetaSigned $file.FullName $null }
}
