# Opt-in: stage a copy of the beta bundle (and optional naru-server.exe) with the Naru release binaries Authenticode-signed.
# Signed: top-level naru-cef.dll, naru-browser-mcp.exe, naru-pdf-text.exe, plus naru-open.exe and naru-cli.exe if present and naru-server.exe when -Server is given.
# Everything else, including naru-cef.exe (the renamed CEF vendor bootstrap), is copied byte-for-byte.
# Never modifies -Source or -Server. The certificate must already be in the personal store (-MachineStore: LocalMachine, signtool /sm).
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Source,
    [Parameter(Mandatory)][string]$Output,
    [string]$Server,
    [Parameter(Mandatory)][string]$CertificateThumbprint,
    [switch]$MachineStore,
    [Parameter(Mandatory)][string]$TimestampUrl,
    [string]$SignTool
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'BetaPackage.ps1')
. (Join-Path $PSScriptRoot 'SignBeta.ps1')

if ($CertificateThumbprint -notmatch '^[0-9A-Fa-f]{40}$') { throw 'The certificate thumbprint must be 40 hex digits.' }
Assert-BetaTimestampUrl $TimestampUrl
$sourcePath = Get-LocalBetaPath $Source
$outputPath = Get-LocalBetaPath $Output
if (!(Test-Path -LiteralPath $sourcePath -PathType Container)) { throw 'The release bundle directory is missing.' }
$serverPath = $null
if ($Server) {
    $serverPath = Get-LocalBetaPath $Server
    if ((Split-Path -Leaf $serverPath) -ine 'naru-server.exe' -or !(Test-Path -LiteralPath $serverPath -PathType Leaf)) { throw 'Supply the naru-server.exe file.' }
}
$sourcePrefix = $sourcePath.TrimEnd('\') + '\'
$outputPrefix = $outputPath.TrimEnd('\') + '\'
if ($outputPrefix.StartsWith($sourcePrefix, [StringComparison]::OrdinalIgnoreCase) -or $sourcePrefix.StartsWith($outputPrefix, [StringComparison]::OrdinalIgnoreCase)) {
    throw 'The staging directory and the bundle directory must not contain each other.'
}
if (Test-Path -LiteralPath $outputPath) { throw 'The signing output already exists.' }

$sourceFiles = @(Get-BetaFiles $sourcePath | Sort-Object -Property FullName)
$relatives = @($sourceFiles | ForEach-Object { $_.FullName.Substring($sourcePrefix.Length).Replace('\', '/') })
foreach ($name in $script:BetaRequiredFiles) {
    if ($relatives -notcontains $name) { throw "The bundle is missing $name" }
}
foreach ($name in $script:BetaSigningTargets) {
    if ($relatives -notcontains $name) { throw "The bundle is missing $name" }
}

$certificate = Resolve-BetaSigningCertificate $CertificateThumbprint -MachineStore:$MachineStore
Assert-BetaSigningCertificate $certificate
$signTool = Find-BetaSignTool $SignTool

$before = @{}
foreach ($file in $sourceFiles + @(if ($serverPath) { Get-Item -LiteralPath $serverPath })) {
    $before[$file.FullName] = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash
}

$pending = "$outputPath.$([guid]::NewGuid().ToString('N')).tmp"
$report = [Collections.Generic.List[object]]::new()
try {
    $bundleStage = Join-Path $pending 'bundle'
    [IO.Directory]::CreateDirectory($bundleStage) | Out-Null
    foreach ($file in $sourceFiles) {
        $relative = $file.FullName.Substring($sourcePrefix.Length).Replace('\', '/')
        Assert-BetaRelativePath $relative
        $target = Join-Path $bundleStage $relative.Replace('/', '\')
        [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($target)) | Out-Null
        [IO.File]::Copy($file.FullName, $target)
        if (Test-BetaSigningTarget $relative) {
            Invoke-BetaSign $signTool $target $certificate.Thumbprint $TimestampUrl -MachineStore:$MachineStore
            $null = Assert-BetaSigned $target $certificate.Thumbprint
            $report.Add([ordered]@{ path = "bundle/$relative"; action = 'signed' })
        } else {
            if ((Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash -ine $before[$file.FullName]) { throw "Copy of $relative differs from the source." }
            $report.Add([ordered]@{ path = "bundle/$relative"; action = 'preserved' })
        }
    }
    if ($serverPath) {
        $serverStage = Join-Path $pending 'server'
        [IO.Directory]::CreateDirectory($serverStage) | Out-Null
        $target = Join-Path $serverStage 'naru-server.exe'
        [IO.File]::Copy($serverPath, $target)
        Invoke-BetaSign $signTool $target $certificate.Thumbprint $TimestampUrl -MachineStore:$MachineStore
        $null = Assert-BetaSigned $target $certificate.Thumbprint
        $report.Add([ordered]@{ path = 'server/naru-server.exe'; action = 'signed' })
    }
    # The source tree and the original server must be exactly as before.
    foreach ($entry in $before.GetEnumerator()) {
        if ((Get-FileHash -LiteralPath $entry.Key -Algorithm SHA256).Hash -ine $entry.Value) { throw "A source file changed while signing: $($entry.Key)" }
    }
    $summary = [ordered]@{
        schema = 1; signer = $certificate.Subject; thumbprint = $certificate.Thumbprint.ToUpperInvariant()
        store = $(if ($MachineStore) { 'LocalMachine' } else { 'CurrentUser' }); timestampUrl = $TimestampUrl; files = @($report)
    }
    Write-BetaJson (Join-Path $pending 'signing-report.json') $summary
    [IO.Directory]::Move($pending, $outputPath)
} finally {
    if ([IO.Directory]::Exists($pending)) {
        $stage = Get-Item -LiteralPath $pending -Force
        $expectedParent = [IO.Path]::GetDirectoryName($outputPath)
        if ($stage.Parent.FullName -ine $expectedParent -or $stage.FullName -ine $pending -or
            ($stage.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            throw 'Unexpected signing staging path.'
        }
        $null = @(Get-BetaFiles $stage.FullName)
        Remove-Item -LiteralPath $stage.FullName -Recurse -Force
    }
}
"Signed bundle: $(Join-Path $outputPath 'bundle')"
if ($serverPath) { "Signed server: $(Join-Path $outputPath 'server\naru-server.exe')" }
"Signed $(@($report | Where-Object action -eq 'signed').Count) Naru binaries; $(@($report | Where-Object action -eq 'preserved').Count) files preserved unchanged."
