# Local signing checks with dummy files and real local cmdlets. No signtool run, no certificate store write,
# no personal identity, no network, no Naru launch. A genuinely signed kit is not faked: signed-output
# acceptance is exercised only against real signtool runs by the operator.
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'BetaPackage.ps1')
. (Join-Path $PSScriptRoot 'SignBeta.ps1')
$repo = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$tempRoot = Get-LocalBetaPath (Join-Path $repo '.tools\temp')
[IO.Directory]::CreateDirectory($tempRoot) | Out-Null
$root = Join-Path $tempRoot "beta-sign-fixture-$([guid]::NewGuid().ToString('N'))"
[IO.Directory]::CreateDirectory($root) | Out-Null
$signer = Join-Path $PSScriptRoot 'Sign-NaruBeta.ps1'
$builder = Join-Path $PSScriptRoot 'New-NaruBetaPackage.ps1'
$kitBuilder = Join-Path $PSScriptRoot 'New-NaruBetaKit.ps1'
$ts = 'https://timestamp.invalid/rfc3161'
$thumb = 'AB' * 20

function Assert-BetaTest([bool]$Condition, [string]$Message) { if (!$Condition) { throw $Message } }
function Expect-BetaFailure([scriptblock]$Call, [string]$Message) {
    try { & $Call | Out-Null } catch {
        Assert-BetaTest ($_.Exception.Message -like "*$Message*") "Unexpected failure: $_"
        return
    }
    throw "Expected failure: $Message"
}
# In-memory certificate only; never added to any store.
function New-MemoryCertificate([int]$NotBeforeDays = -1, [int]$NotAfterDays = 30, [bool]$CodeSigning = $true) {
    $rsa = [Security.Cryptography.RSA]::Create(2048)
    $request = [Security.Cryptography.X509Certificates.CertificateRequest]::new('CN=Naru Signing Test', $rsa,
        [Security.Cryptography.HashAlgorithmName]::SHA256, [Security.Cryptography.RSASignaturePadding]::Pkcs1)
    $oids = [Security.Cryptography.OidCollection]::new()
    $null = $oids.Add([Security.Cryptography.Oid]::new($(if ($CodeSigning) { $script:BetaCodeSigningEku } else { '1.3.6.1.5.5.7.3.1' })))
    $request.CertificateExtensions.Add([Security.Cryptography.X509Certificates.X509EnhancedKeyUsageExtension]::new($oids, $false))
    $request.CreateSelfSigned([DateTimeOffset]::UtcNow.AddDays($NotBeforeDays), [DateTimeOffset]::UtcNow.AddDays($NotAfterDays))
}
function New-Bundle([string]$Path, [string[]]$Names) {
    foreach ($name in $Names) {
        $file = Join-Path $Path $name.Replace('/', '\')
        [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($file)) | Out-Null
        [IO.File]::WriteAllText($file, "dummy $name")
    }
}
function Get-Hashes([string]$Path) {
    $table = @{}
    foreach ($f in Get-BetaFiles $Path) { $table[$f.FullName] = (Get-FileHash $f.FullName).Hash }
    $table
}

try {
    # Allowlist: exactly the top-level trio plus the optional top-level shell and CLI executables.
    foreach ($name in 'naru-cef.dll', 'naru-browser-mcp.exe', 'naru-pdf-text.exe', 'NARU-CEF.DLL', 'naru-open.exe', 'NARU-OPEN.EXE', 'naru-cli.exe', 'NARU-CLI.EXE') {
        Assert-BetaTest (Test-BetaSigningTarget $name) "$name should be a signing target."
    }
    foreach ($name in 'naru-cef.exe', 'naru-server.exe', 'naru-other.exe', 'naru-extra.dll', 'libcef.dll', 'bootstrap.exe',
        'sub/naru-cef.dll', 'sub/naru-pdf-text.exe', 'naru-cef.dll.bak', 'x-naru-cef.dll', 'sub/naru-open.exe', 'naru-open.exe.bak', 'naru-open.dll', 'sub/naru-cli.exe', 'naru-cli.exe.bak') {
        Assert-BetaTest (!(Test-BetaSigningTarget $name)) "$name must not be a signing target."
    }

    # Certificate and timestamp URL checks with real in-memory certificates.
    Assert-BetaSigningCertificate (New-MemoryCertificate)
    Expect-BetaFailure { Assert-BetaSigningCertificate (New-MemoryCertificate -NotAfterDays -1) } 'expired'
    Expect-BetaFailure { Assert-BetaSigningCertificate (New-MemoryCertificate -NotBeforeDays 2) } 'not valid yet'
    Expect-BetaFailure { Assert-BetaSigningCertificate (New-MemoryCertificate -CodeSigning $false) } 'code-signing'
    Expect-BetaFailure { Assert-BetaTimestampUrl 'ftp://x/ts' } 'timestamp URL'
    Expect-BetaFailure { Resolve-BetaSigningCertificate $thumb } 'not found in Cert:\CurrentUser\My'

    # Dummy bundle with the real required layout plus decoys that must stay untouched.
    $bundle = Join-Path $root 'bundle'
    New-Bundle $bundle (@($script:BetaRequiredFiles) + 'naru-extra.exe', 'nested/naru-pdf-text.exe', 'bootstrap.exe')
    $server = Join-Path $root 'serverbin\naru-server.exe'
    New-Bundle (Join-Path $root 'serverbin') @('naru-server.exe')
    $hashes = Get-Hashes $bundle

    # Strict verification rejects unsigned trio files, incomplete bundles, and nested lookalikes.
    Expect-BetaFailure { Assert-BetaNaruBinariesSigned $bundle } 'Signature is not valid'
    $incomplete = Join-Path $root 'incomplete'
    New-Bundle $incomplete @('naru-cef.dll', 'naru-browser-mcp.exe', 'nested/naru-pdf-text.exe', 'naru-cef.exe')
    Expect-BetaFailure { Assert-BetaNaruBinariesSigned $incomplete } 'The bundle is missing'
    Expect-BetaFailure { Assert-BetaSigned (Join-Path $bundle 'naru-cef.dll') $null } 'Signature is not valid'

    # Signer script: input rejection happens before any output or signtool use.
    Expect-BetaFailure { & $signer -Source $bundle -Output (Join-Path $root 'o1') -CertificateThumbprint 'xyz' -TimestampUrl $ts } '40 hex'
    Expect-BetaFailure { & $signer -Source $bundle -Output (Join-Path $root 'o2') -CertificateThumbprint $thumb -TimestampUrl 'ftp://x' } 'timestamp URL'
    Expect-BetaFailure { & $signer -Source $incomplete -Output (Join-Path $root 'o3') -CertificateThumbprint $thumb -TimestampUrl $ts } 'The bundle is missing'
    Expect-BetaFailure { & $signer -Source $bundle -Output (Join-Path $root 'o4') -CertificateThumbprint $thumb -TimestampUrl $ts } 'not found in Cert:\CurrentUser\My'
    Expect-BetaFailure { & $signer -Source $bundle -Output (Join-Path $root 'o5') -Server $bundle -CertificateThumbprint $thumb -TimestampUrl $ts } 'naru-server.exe'
    Expect-BetaFailure { & $signer -Source $bundle -Output (Join-Path $bundle 'inside') -CertificateThumbprint $thumb -TimestampUrl $ts } 'must not contain'
    Assert-BetaTest (!(Get-ChildItem $root -Filter 'o?*' -Force)) 'A rejected signing run left output.'
    $after = Get-Hashes $bundle
    Assert-BetaTest ($after.Count -eq $hashes.Count) 'Bundle file set changed.'
    foreach ($entry in $hashes.GetEnumerator()) { Assert-BetaTest ($after[$entry.Key] -ceq $entry.Value) "Source changed: $($entry.Key)" }

    # Packager: unsigned path works; strict preflight rejects unsigned/incomplete input and leaves no output.
    $unsignedZip = Join-Path $root 'NaruBeta-1.0-beta-unsigned.zip'
    & $builder -Source $bundle -Version '1.0-beta' -Output $unsignedZip | Out-Null
    Assert-BetaTest ((Test-Path -LiteralPath $unsignedZip) -and (Test-Path -LiteralPath "$unsignedZip.sha256")) 'The unsigned package path broke.'
    $strictZip = Join-Path $root 'strict.zip'
    Expect-BetaFailure { & $builder -Source $bundle -Version '1.0-beta' -Output $strictZip -RequireSignedNaruBinaries } 'Signature is not valid'
    Expect-BetaFailure { & $builder -Source $incomplete -Version '1.0-beta' -Output $strictZip -RequireSignedNaruBinaries } 'The bundle is missing'
    Assert-BetaTest (!(Get-ChildItem $root -Filter 'strict*' -Force)) 'A strict preflight failure left output.'

    # Kit: unsigned server by default; -RequireSignedServer rejects an unsigned one without output.
    $kit = Join-Path $root 'kit-unsigned.zip'
    & $kitBuilder -Package $unsignedZip -Server $server -Output $kit | Out-Null
    Assert-BetaTest (Test-Path -LiteralPath $kit) 'The unsigned kit path broke.'
    Expect-BetaFailure { & $kitBuilder -Package $unsignedZip -Server $server -Output (Join-Path $root 'kit-x.zip') -RequireSignedServer } 'Signature is not valid'
    Assert-BetaTest (!(Get-ChildItem $root -Filter 'kit-x*' -Force)) 'A strict kit failure left output.'
    'Beta signing checks passed.'
} finally {
    if ((Test-Path -LiteralPath $root) -and $root.StartsWith($tempRoot + '\')) { Remove-Item -LiteralPath $root -Recurse -Force }
}
