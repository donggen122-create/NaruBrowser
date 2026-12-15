# Shared package parsing for the Windows beta tools.
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem

$script:BetaRequiredFiles = @('naru-cef.exe', 'naru-cef.dll', 'libcef.dll', 'naru-browser-mcp.exe', 'naru-pdf-text.exe', 'extension/manifest.json')

function Get-LocalBetaPath([string]$Path) {
    $full = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Path)
    if ($full -notmatch '^[A-Z]:\\' -or $full.Substring(3).Contains(':')) { throw "A local drive path is required: $Path" }
    $full = [IO.Path]::GetFullPath($full)
    for ($parent = $full; $parent; $parent = [IO.Path]::GetDirectoryName($parent)) {
        $item = Get-Item -LiteralPath $parent -Force -ErrorAction SilentlyContinue
        if ($item -and ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            throw "Links and junctions are not allowed: $parent"
        }
    }
    return $full
}

function Assert-BetaRelativePath([string]$Path) {
    if (!$Path -or $Path.Length -gt 512 -or $Path -match '[\\<>:"|?*\x00-\x1f]') { throw "Invalid package path: $Path" }
    foreach ($segment in $Path.Split('/')) {
        if (!$segment -or $segment -match '[ .]$' -or $segment -match '^(CON|PRN|AUX|NUL|CONIN\$|CONOUT\$|COM[1-9\u00b9\u00b2\u00b3]|LPT[1-9\u00b9\u00b2\u00b3])(?:\.|$)') {
            throw "Invalid package path: $Path"
        }
    }
}

function Assert-BetaVersion([string]$Version) {
    if ($Version -cnotmatch '^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$') { throw 'Invalid beta version.' }
}

function Get-BetaFiles([string]$Root) {
    foreach ($item in Get-ChildItem -LiteralPath $Root -Force) {
        if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Links and junctions are not allowed: $($item.FullName)" }
        if ($item.PSIsContainer) { Get-BetaFiles $item.FullName } else { $item }
    }
}

function Read-BetaManifest($Manifest) {
    if ($null -eq $Manifest -or $Manifest.schema -ne 1 -or $Manifest.channel -cne 'beta' -or $Manifest.files -isnot [array]) {
        throw 'Invalid beta package manifest.'
    }
    Assert-BetaVersion $Manifest.version
    $files = [Collections.Generic.Dictionary[string,object]]::new([StringComparer]::OrdinalIgnoreCase)
    foreach ($file in $Manifest.files) {
        Assert-BetaRelativePath $file.path
        if (($file.bytes -isnot [int] -and $file.bytes -isnot [long]) -or $file.bytes -lt 0 -or $file.sha256 -notmatch '^[0-9A-Fa-f]{64}$') {
            throw "Invalid file metadata: $($file.path)"
        }
        $files.Add($file.path, $file)
    }
    foreach ($name in $script:BetaRequiredFiles) {
        if (!$files.ContainsKey($name)) { throw "Package is missing $name" }
    }
    return ,$files
}

function Assert-BetaFile($File, $Expected) {
    if ($File.Length -ne $Expected.bytes -or (Get-FileHash -LiteralPath $File.FullName -Algorithm SHA256).Hash -ine $Expected.sha256) {
        throw "Package file checksum mismatch: $($Expected.path)"
    }
}

function Write-BetaJson([string]$Path, $Value) {
    $text = ConvertTo-Json -InputObject $Value -Depth 8
    [IO.File]::WriteAllText($Path, $text, [Text.UTF8Encoding]::new($false))
}
