[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Source,
    [Parameter(Mandatory)][string]$Version,
    [Parameter(Mandatory)][string]$Output,
    [switch]$RequireSignedNaruBinaries
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'BetaPackage.ps1')
. (Join-Path $PSScriptRoot 'SignBeta.ps1')

. (Join-Path $PSScriptRoot 'WriteBetaArchive.ps1')
$zipPath = Get-LocalBetaPath $Output
if ([IO.Path]::GetExtension($zipPath) -ine '.zip') { throw 'The package output must have a .zip extension.' }
$sourcePath = Get-BetaBundleSource $Source $Version $zipPath -RequireSignedNaruBinaries:$RequireSignedNaruBinaries
$checksumPath = "$zipPath.sha256"
if ((Test-Path -LiteralPath $zipPath) -or (Test-Path -LiteralPath $checksumPath)) { throw 'The package output already exists.' }
[IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($zipPath)) | Out-Null

$pending = "$zipPath.$([guid]::NewGuid().ToString('N')).tmp"
$pendingHash = "$pending.sha256"
try {
    $archive = [IO.Compression.ZipFile]::Open($pending, [IO.Compression.ZipArchiveMode]::Create)
    try {
        Write-BetaApplicationArchive $archive $sourcePath $Version
    } finally { $archive.Dispose() }
    [IO.File]::WriteAllText($pendingHash, (Get-FileHash -LiteralPath $pending -Algorithm SHA256).Hash.ToLowerInvariant() + [Environment]::NewLine)
    [IO.File]::Move($pendingHash, $checksumPath)
    try { [IO.File]::Move($pending, $zipPath) } catch {
        Remove-Item -LiteralPath $checksumPath -Force
        throw
    }
} finally {
    foreach ($file in $pending, $pendingHash) {
        if ([IO.File]::Exists($file)) { [IO.File]::Delete($file) }
    }
}
"Package: $zipPath"
"SHA-256: $checksumPath"
