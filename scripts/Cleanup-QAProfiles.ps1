[CmdletBinding(SupportsShouldProcess)]
param([switch]$Execute)
$ErrorActionPreference = 'Stop'
$projectRoot = Split-Path -Parent $PSScriptRoot
$artifactRoot = Join-Path $projectRoot 'artifacts'
# Fixed list requested by the user; never discover additional deletion targets.
$relativeTargets = @(
    'claude-cli-contract\config', 'claude-cli-contract\work',
    'native-shortcuts-LLvwfX\profile', 'native-shortcuts-TwtaFI\profile',
    'native-shortcuts-uBYZid\profile', 'native-shortcuts-VcDge7\profile',
    'profile-smoke-3v6lV2\malformed-profile', 'profile-smoke-3v6lV2\over-limit-profile',
    'profile-smoke-AYPU9Q\duplicate-profile', 'profile-smoke-AYPU9Q\malformed-profile',
    'profile-smoke-AYPU9Q\over-limit-profile',
    'qa-advanced-profile-2026-11-11T01-48-23-955Z-44620',
    'qa-advanced-profile-2026-11-11T02-05-49-464Z-30004',
    'qa-advanced-profile-2026-11-11T02-07-10-802Z-10552',
    'qa-advanced-profile-2026-11-11T02-09-57-664Z-22168',
    'qa-profile-2026-11-11T01-50-48-773Z-13556'
)
$processes = Get-CimInstance Win32_Process
$checked = @()
foreach ($relative in $relativeTargets) {
    $target = [IO.Path]::GetFullPath((Join-Path $artifactRoot $relative))
    if (-not $target.StartsWith($artifactRoot + '\', [StringComparison]::OrdinalIgnoreCase)) { throw 'Target leaves artifacts.' }
    if (-not (Test-Path -LiteralPath $target)) { continue }
    $resolved = (Resolve-Path -LiteralPath $target).ProviderPath
    if ($resolved -ine $target) { throw "Unexpected resolved path: $target" }
    $ancestor = Get-Item -LiteralPath $target -Force
    while ($null -ne $ancestor) {
        if (($ancestor.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) { throw 'A target ancestor is a link.' }
        $ancestor = $ancestor.Parent
    }
    $entries = @(Get-ChildItem -LiteralPath $target -Recurse -Force)
    if ($entries | Where-Object { ($_.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0 }) { throw 'A target contains a link.' }
    if ($processes | Where-Object { $_.CommandLine -and $_.CommandLine.IndexOf($target, [StringComparison]::OrdinalIgnoreCase) -ge 0 }) { throw "Target is in use: $target" }
    $checked += [pscustomobject]@{ path=$target; bytes=($entries | Where-Object {-not $_.PSIsContainer} | Measure-Object Length -Sum).Sum }
}
$checked | Format-Table -AutoSize
if (-not $Execute) { Write-Host 'Preview only. To remove these exact QA folders, run this script with -Execute.'; return }
$removed = @()
foreach ($item in $checked) {
    if ($PSCmdlet.ShouldProcess($item.path, 'Delete completed QA profile')) {
        Remove-Item -LiteralPath $item.path -Recurse -Force -ErrorAction Stop
        if (Test-Path -LiteralPath $item.path) { throw "Removal incomplete: $($item.path)" }
        $removed += $item
    }
}
$remaining = @($relativeTargets | Where-Object { Test-Path -LiteralPath (Join-Path $artifactRoot $_) })
[ordered]@{
    checkedAt=[DateTime]::UtcNow.ToString('o'); completed=($remaining.Count -eq 0);
    deletedCount=$removed.Count; logicalBytes=($removed | Measure-Object bytes -Sum).Sum;
    remaining=$remaining; userProfilePreserved=(Test-Path -LiteralPath (Join-Path $projectRoot 'profile/session.json'));
    reportsRetained=$true; executedBy='Explicit local script invocation'
} | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath (Join-Path $projectRoot 'evidence/cleanup-manual-result-v02.json') -Encoding utf8
