# Build the single archive a Windows beta tester extracts before installation.
[CmdletBinding(DefaultParameterSetName = 'Package')]
param(
    [Parameter(Mandatory, Position = 0, ParameterSetName = 'Package')][string]$Package,
    [Parameter(Mandatory, ParameterSetName = 'Bundle')][string]$Source,
    [Parameter(Mandatory, ParameterSetName = 'Bundle')][string]$Version,
    [Parameter(ParameterSetName = 'Bundle')][switch]$RequireSignedNaruBinaries,
    [Parameter(Mandatory, Position = 1)][string]$Server,
    [Parameter(Mandatory, Position = 2)][string]$Output,
    [switch]$RequireSignedServer
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'BetaPackage.ps1')
. (Join-Path $PSScriptRoot 'SignBeta.ps1')
. (Join-Path $PSScriptRoot 'WriteBetaArchive.ps1')
$zipPath = Get-LocalBetaPath $Output
if ([IO.Path]::GetExtension($zipPath) -ine '.zip' -or (Test-Path -LiteralPath $zipPath) -or (Test-Path -LiteralPath "$zipPath.sha256")) {
    throw 'Supply a new ZIP output path.'
}
$entries = [ordered]@{}
$fromBundle = $PSCmdlet.ParameterSetName -eq 'Bundle'
if ($fromBundle) {
    $sourcePath = Get-BetaBundleSource $Source $Version $zipPath -RequireSignedNaruBinaries:$RequireSignedNaruBinaries
    $packageName = "NaruBeta-$Version.zip"
} else {
    $packagePath = Get-LocalBetaPath $Package
    $packageName = [IO.Path]::GetFileName($packagePath)
    if ($packageName -notmatch '^NaruBeta-[A-Za-z0-9._-]+\.zip$') { throw 'Supply the versioned NaruBeta application package.' }
    $packageHash = (Get-Content -LiteralPath "$packagePath.sha256" -Raw).Trim()
    if ($packageHash -notmatch '^[0-9A-Fa-f]{64}$') { throw 'The application package checksum file is invalid.' }
    $entries[$packageName] = $packagePath
    $entries["$packageName.sha256"] = "$packagePath.sha256"
}
foreach ($name in 'Manage-NaruBeta.ps1','BetaPackage.ps1','README.md','Connect-NaruBetaDevice.ps1','DEVICE_SETUP.md') {
    $entries[$name] = Join-Path $PSScriptRoot $name
}
$entries['server/naru-server.exe'] = Get-LocalBetaPath $Server
if ($RequireSignedServer) { $null = Assert-BetaSigned $entries['server/naru-server.exe'] $null }
$entries['server/README.md'] = Join-Path $PSScriptRoot '..\..\server\README.md'
[IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($zipPath)) | Out-Null
$pendingPath = "$zipPath.$([guid]::NewGuid().ToString('N')).tmp"
try {
    $archive = [IO.Compression.ZipFile]::Open($pendingPath, [IO.Compression.ZipArchiveMode]::Create)
    try {
        if ($fromBundle) {
            $entryStream = $archive.CreateEntry($packageName, [IO.Compression.CompressionLevel]::NoCompression).Open()
            try { $packageHash = Write-BetaApplicationStream $entryStream $sourcePath $Version } finally { $entryStream.Dispose() }
            $writer = [IO.StreamWriter]::new($archive.CreateEntry("$packageName.sha256").Open(), [Text.UTF8Encoding]::new($false))
            try { $writer.WriteLine($packageHash) } finally { $writer.Dispose() }
        }
        foreach ($entry in $entries.GetEnumerator()) {
            $stream = [IO.File]::OpenRead($entry.Value)
            try {
                $compression = [IO.Compression.CompressionLevel]::Optimal
                if ($entry.Key -eq $packageName) {
                    if ((Get-FileHash -InputStream $stream -Algorithm SHA256).Hash -ine $packageHash) { throw 'The application package checksum differs.' }
                    $stream.Position = 0
                    $compression = [IO.Compression.CompressionLevel]::NoCompression
                }
                $outputStream = $archive.CreateEntry($entry.Key, $compression).Open()
                try { $stream.CopyTo($outputStream) } finally { $outputStream.Dispose() }
            } finally { $stream.Dispose() }
        }
    } finally { $archive.Dispose() }
    $kitHash = (Get-FileHash -LiteralPath $pendingPath -Algorithm SHA256).Hash.ToLowerInvariant()
    [IO.File]::WriteAllText("$pendingPath.sha256", $kitHash + [Environment]::NewLine)
    [IO.File]::Move("$pendingPath.sha256", "$zipPath.sha256")
    try { [IO.File]::Move($pendingPath, $zipPath) } catch {
        [IO.File]::Delete("$zipPath.sha256")
        throw
    }
    "Windows x64 beta kit: $zipPath"
    "SHA-256: $kitHash"
} finally {
    foreach ($file in $pendingPath, "$pendingPath.sha256") {
        if ([IO.File]::Exists($file)) { [IO.File]::Delete($file) }
    }
}
