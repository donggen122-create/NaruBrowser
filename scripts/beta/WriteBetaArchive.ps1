# Developer-side archive writer shared by the standalone application package and the Windows kit.
function Get-BetaBundleSource([string]$Source, [string]$Version, [string]$OutputPath, [switch]$RequireSignedNaruBinaries) {
    Assert-BetaVersion $Version
    $root = Get-LocalBetaPath $Source
    if (!(Test-Path -LiteralPath $root -PathType Container)) { throw 'The release bundle directory is missing.' }
    if ($OutputPath.StartsWith($root.TrimEnd('\') + '\', [StringComparison]::OrdinalIgnoreCase)) { throw 'Write the package outside the bundle directory.' }
    if ($RequireSignedNaruBinaries) { Assert-BetaNaruBinariesSigned $root }
    return $root
}

function Write-BetaApplicationArchive([IO.Compression.ZipArchive]$Archive, [string]$SourcePath, [string]$Version) {
    $sourcePrefix = $SourcePath.TrimEnd('\') + '\'
    $files = @(Get-BetaFiles $sourcePath | Where-Object { $_.Extension -ine '.pdb' } | Sort-Object -Property FullName)
    $manifest = [ordered]@{ schema = 1; channel = 'beta'; version = $Version; files = @(
        foreach ($file in $files) {
            $relative = $file.FullName.Substring($sourcePrefix.Length).Replace('\', '/')
            Assert-BetaRelativePath $relative
            [ordered]@{ path = $relative; bytes = $file.Length; sha256 = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash.ToLowerInvariant() }
        }
    ) }
    $null = Read-BetaManifest (ConvertFrom-Json -InputObject (ConvertTo-Json -InputObject $manifest -Depth 8))
    $manifestWriter = [IO.StreamWriter]::new($archive.CreateEntry('manifest.json').Open(), [Text.UTF8Encoding]::new($false))
    try { $manifestWriter.Write((ConvertTo-Json -InputObject $manifest -Depth 8)) } finally { $manifestWriter.Dispose() }
    for ($index = 0; $index -lt $files.Count; $index++) {
        $file = $manifest.files[$index]
        $stream = [IO.File]::Open($files[$index].FullName, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
        try {
            if ($stream.Length -ne $file.bytes -or (Get-FileHash -InputStream $stream -Algorithm SHA256).Hash -ine $file.sha256) {
                throw "The source bundle changed while packaging: $($file.path)"
            }
            $stream.Position = 0
            $entry = $archive.CreateEntry("app/$($file.path)", [IO.Compression.CompressionLevel]::Optimal).Open()
            try { $stream.CopyTo($entry) } finally { $entry.Dispose() }
        } finally { $stream.Dispose() }
    }
}

# Hash exactly the nested ZIP bytes, including its central directory, as they reach the kit.
function Write-BetaApplicationStream([IO.Stream]$Destination, [string]$SourcePath, [string]$Version) {
    # The .NET Framework ZIP writer reads Position even on a forward-only stream.
    if (!('Naru.BetaArchiveHashStream' -as [type])) {
        Add-Type -TypeDefinition @'
using System;
using System.IO;
using System.Security.Cryptography;
namespace Naru {
    public sealed class BetaArchiveHashStream : CryptoStream {
        private long position;
        public BetaArchiveHashStream(Stream output, ICryptoTransform hash)
            : base(output, hash, CryptoStreamMode.Write) {}
        public override long Position {
            get { return position; }
            set { throw new NotSupportedException(); }
        }
        public override void Write(byte[] buffer, int offset, int count) {
            base.Write(buffer, offset, count);
            position += count;
        }
        public override void WriteByte(byte value) {
            Write(new byte[] { value }, 0, 1);
        }
    }
}
'@
    }
    $sha = [Security.Cryptography.SHA256]::Create()
    try {
        $hashed = [Naru.BetaArchiveHashStream]::new($Destination, $sha)
        try {
            $inner = [IO.Compression.ZipArchive]::new($hashed, [IO.Compression.ZipArchiveMode]::Create, $true)
            try { Write-BetaApplicationArchive $inner $SourcePath $Version } finally { $inner.Dispose() }
            $hashed.FlushFinalBlock()
            return [BitConverter]::ToString($sha.Hash).Replace('-', '').ToLowerInvariant()
        } finally { $hashed.Dispose() }
    } finally { $sha.Dispose() }
}
