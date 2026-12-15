# Compact view of the naru-cef native UI through agent-desktop (accessibility tree).
#   ui.ps1 windows
#   ui.ps1 tree  <window-id> [-Filter <regex>] [-All]    one line per named element
#   ui.ps1 click <ref>
#   ui.ps1 clickname <window-id> <exact accessible name>   (find + click)
#   ui.ps1 shot  <window-id> <png>
param(
  [Parameter(Mandatory, Position = 0)][ValidateSet('windows', 'tree', 'click', 'clickname', 'shot')][string]$Command,
  [Parameter(Position = 1)][string]$Target,
  [Parameter(Position = 2)][string]$Path,
  [string]$Filter,
  [switch]$All,
  [string]$Surface = 'window'
)
# No non-ASCII literals here: Windows PowerShell 5.1 reads BOM-less scripts as ANSI.
$agent = Join-Path $env:APPDATA 'npm\node_modules\agent-desktop\bin\agent-desktop-win32-x64.exe'
$env:AGENT_DESKTOP_HOME = Join-Path $env:USERPROFILE '.codex\naru-desktop-state'
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8

function Walk($node, [int]$depth) {
  $name = $node.name; $role = $node.role
  if ($node.ref_id -or $name) {
    $states = if ($node.states) { " [$($node.states -join ',')]" } else { '' }
    $desc = if ($node.description) { " -- $($node.description)" } else { '' }
    $value = if ($node.value) { " = $($node.value)" } else { '' }
    $line = "$($node.ref_id)`t$role`t$name$value$desc$states"
    if ((-not $Filter) -or ($line -match $Filter)) { $line }
  }
  foreach ($child in @($node.children)) { if ($child) { Walk $child ($depth + 1) } }
}

switch ($Command) {
  'windows' {
    $reply = (& $agent list-windows --app naru-cef) | ConvertFrom-Json
    foreach ($w in $reply.data) { "$($w.id)`tpid=$($w.pid)`t$($w.title)`t$($w.bounds.width)x$($w.bounds.height)" }
  }
  'tree' {
    $arguments = @('snapshot', '--window-id', $Target, '--compact', '--timeout-ms', '25000', '--max-depth', '40', '--surface', $Surface)
    if (-not $All) { $arguments += '-i' }
    $raw = & $agent @arguments
    $reply = ($raw -join "`n") | ConvertFrom-Json
    if (-not $reply.ok) { "ERROR $($reply.error.code): $($reply.error.message)"; exit 1 }
    "snapshot $($reply.data.snapshot_id) refs=$($reply.data.ref_count)"
    Walk $reply.data.tree 0
  }
  'click' {
    $reply = ((& $agent click $Target) -join "`n") | ConvertFrom-Json
    if ($reply.ok) { "clicked $Target" } else { "ERROR $($reply.error.code): $($reply.error.message)"; exit 1 }
  }
  'clickname' {
    $found = ((& $agent find --window-id $Target --name $Path --exact --first --timeout-ms 25000) -join "`n") | ConvertFrom-Json
    $ref = $found.data.match.ref_id
    if (-not $ref) { "ERROR not found: $Path"; exit 1 }
    $reply = ((& $agent click $ref --timeout-ms 15000) -join "`n") | ConvertFrom-Json
    if ($reply.ok) { "clicked '$Path' ($ref)" } else { "ERROR $($reply.error.code): $($reply.error.message)"; exit 1 }
  }
  'shot' {
    & $agent screenshot --window-id $Target $Path | Out-Null
    if (Test-Path -LiteralPath $Path) { "saved $Path" } else { "ERROR screenshot failed"; exit 1 }
  }
}
