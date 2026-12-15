# Smoke check of an installed preview (or any release bundle) without a debug port:
# starts it with the new agent runtime and a throw-away profile, opens the conversation page,
# looks for its window, closes it the way a user would and checks that the host log ends with
# "clean shutdown".
#
#   powershell -File tests\preview-smoke.ps1 [-App <dir with naru-cef.exe>] [-Out <png>] [-Keep] [-Visible]
#
# The profile is made under .tools\smoke\preview-smoke-* of this checkout and removed after a
# pass. Nothing of a real profile is read.
# The app runs on a Windows desktop of its own (tests\helpers\hidden-desktop.ps1): its window never
# reaches the screen the user works on and cannot take the focus. No picture is taken there.
# -Visible starts it on the user's desktop instead and saves a screenshot of its window: only when
# the user asks to watch, because a window that is started there comes to the front.
param(
  [string]$App = '',
  [string]$Out = '',
  [switch]$Keep,
  [switch]$Visible,
  [switch]$CheckSessionStop,
  [switch]$CheckSessionDelete,
  [switch]$CheckSessionQueue,
  [switch]$CheckSessionSend,
  [int]$WaitSeconds = 12
)
$ErrorActionPreference = 'Stop'
$project = Split-Path -Parent $PSScriptRoot
if (-not $App) { $App = Join-Path $project 'app\naru-preview' }
$exe = Join-Path $App 'naru-cef.exe'
if (-not (Test-Path -LiteralPath $exe)) { "FAILED: no naru-cef.exe in $App"; exit 1 }
# The helper programs the host starts from its own folder. Without the PDF one
# read_file answers every PDF with an error (src/agent_rt/pdf/child.rs).
foreach ($helper in @('naru-browser-mcp.exe', 'naru-pdf-text.exe')) {
  if (-not (Test-Path -LiteralPath (Join-Path $App $helper))) { "FAILED: no $helper in $App"; exit 1 }
}
$smoke = Join-Path $project '.tools\smoke'
New-Item -ItemType Directory -Force $smoke | Out-Null
$profile = Join-Path $smoke ('preview-smoke-' + [Guid]::NewGuid().ToString('N').Substring(0, 8))
$temp = Join-Path $project '.tools\temp'
New-Item -ItemType Directory -Force $temp | Out-Null
if (-not $Out) {
  $evidence = Join-Path $project 'cef-host\preview-evidence'
  New-Item -ItemType Directory -Force $evidence | Out-Null
  $Out = Join-Path $evidence ('smoke-' + (Get-Date -Format 'yyyyMMdd-HHmmss') + '.png')
}

# The new agent runtime is the default (docs/CEF_CUTOVER.md, T7): nothing asks for the old one here.
Remove-Item Env:NARU_AGENT_LEGACY -ErrorAction SilentlyContinue
$env:TEMP = $temp
$env:TMP = $temp
foreach ($name in @('NARU_TEST_CHAT_FIXTURE', 'NARU_TEST_RT_FIXTURE', 'NARU_TEST_AGENT_FIXTURE')) { Remove-Item "Env:$name" -ErrorAction SilentlyContinue }
$page = 'chrome-extension://gpeoaafiehpfjmacmkloaghjnndnfjok/conversation.html'
$helpers = Join-Path $PSScriptRoot 'helpers'
$powershell = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
# The arguments of a program for hidden-desktop.ps1: a JSON array in base64.
function ConvertTo-ArgumentText([string[]]$list) {
  [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes((ConvertTo-Json -Compress -InputObject @($list))))
}
if ($CheckSessionDelete -or $CheckSessionQueue -or $CheckSessionSend) {
  $deleteId = [guid]::NewGuid().ToString()
  $keepId = [guid]::NewGuid().ToString()
  $chats = @(foreach ($id in @($deleteId,$keepId)) {
    @{id=$id; title='Preview fixture'; project_id=$null; provider='openai-codex'; model=''; messages=@(); archived=$false; created_at=1; updated_at=1}
  })
  $ai = New-Item -ItemType Directory -Path (Join-Path $profile 'naru\ai') -Force
  if ($CheckSessionQueue -or $CheckSessionSend) {
    $folder = '2026-11-21_' + $deleteId
    $chats[0].runtime = 'v1'
    $chats[0].session_dir = $folder
    $chats[0].archived = $true
    $sessionDir = New-Item -ItemType Directory -Path (Join-Path $ai.FullName "sessions\$folder") -Force
    $record = @{version=1; id=$deleteId; status='interrupted'; permission_mode='guard'; cwd=$profile
      final_confirm=$false; model=@{provider='openai-codex'; id='fixture'}; created_at_ms=10; updated_at_ms=30
      queued_messages=@(@{timestamp=15; content=@(@{type='text'; text='first'})},@{timestamp=20; content=@(@{type='text'; text='fixture'})})}
    [IO.File]::WriteAllText((Join-Path $sessionDir.FullName 'session.json'), ($record | ConvertTo-Json -Depth 8), [Text.UTF8Encoding]::new($false))
    [IO.File]::WriteAllText((Join-Path $sessionDir.FullName 'messages.jsonl'), '')
  }
  $workspace = @{version=2; projects=@(); conversations=$chats; active_id=$keepId}
  [IO.File]::WriteAllText((Join-Path $ai.FullName 'workspace.json'), ($workspace | ConvertTo-Json -Depth 5), [Text.UTF8Encoding]::new($false))
}
$appArguments = @("--profile=$profile", "--url=$page")
if ($Visible) {
  $process = Start-Process -FilePath $exe -ArgumentList $appArguments -WorkingDirectory $App -PassThru
  $startedId = $process.Id
} else {
  $started = & $powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $helpers 'hidden-desktop.ps1') -Exe $exe -ArgumentsBase64 (ConvertTo-ArgumentText $appArguments) -WorkingDirectory $App -NoWait
  if ($LASTEXITCODE -ne 0 -or "$started" -notmatch 'pid=(\d+)') { "FAILED: the app was not started on its own desktop: $started"; exit 1 }
  $startedId = [int]$Matches[1]
}
"started pid $startedId profile $profile$(if (-not $Visible) { ' (on its own desktop)' })"
if ($Visible) { Start-Sleep -Seconds $WaitSeconds }

$result = [ordered]@{ started = $true; window = $false; screenshot = $false; newRuntimeFolder = $false; cleanShutdown = $false }
$env:AGENT_DESKTOP_HOME = 'C:\Users\' + [Environment]::UserName + '\.codex\naru-desktop-state'
try {
  $ids = @($startedId) + @(Get-CimInstance Win32_Process -Filter "Name='naru-cef.exe'" | Where-Object { $_.CommandLine -like "*$profile*" } | ForEach-Object { $_.ProcessId })
  if ($Visible) {
    $windows = (agent-desktop list-windows | ConvertFrom-Json).data | Where-Object { $_.app_name -eq 'naru-cef.exe' -and ($ids -contains $_.pid -or $_.title -match 'Naru|나루') }
    $window = $windows | Select-Object -First 1
    if ($window) {
      $result.window = $true
      "window: $($window.title)"
      $shot = agent-desktop screenshot --window-id $window.id $Out | ConvertFrom-Json
      $result.screenshot = [bool]$shot.ok
    }
  } else {
    # The windows of the other desktop: the one of this run of the app is a browser window of one of its
    # processes that has a title. (No Korean text is compared here: Windows PowerShell reads this file in the
    # code page of the system.)
    $listed = & $powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $helpers 'desktop-windows.ps1') -BrowserPid $startedId -WaitSeconds ([Math]::Max(30,$WaitSeconds))
    $window = @($listed | ForEach-Object { $_ | ConvertFrom-Json } | Where-Object { $_.visible -and $_.class -like 'Chrome_WidgetWin_*' -and $ids -contains $_.pid -and $_.title -ne '' -and $_.width -ge 400 }) | Select-Object -First 1
    if ($window) {
      $result.window = $true
      "window: $($window.title) ($($window.width)x$($window.height))"
    }
    # No picture can be taken of a desktop that is not shown.
    $result.screenshot = 'skipped'
  }
} catch { "window step failed: $($_.Exception.Message)" }

# The data folder of the new runtime exists once the shell core has started with the switch on.
$result.newRuntimeFolder = (Test-Path -LiteralPath (Join-Path $profile 'naru\ai'))

# Close like a user: ask the main window to close, then wait for the process tree of this profile.
$main = Get-CimInstance Win32_Process -Filter "Name='naru-cef.exe'" | Where-Object { $_.CommandLine -like "*$profile*" -and $_.CommandLine -notlike '*--type=*' } | Select-Object -First 1
if ($CheckSessionStop) {
  $result['sessionStopReachedCore'] = $false
  try {
    $startInfo = [Diagnostics.ProcessStartInfo]::new((Join-Path $App 'naru-cli.exe'))
    $startInfo.UseShellExecute = $false
    $startInfo.CreateNoWindow = $true
    $startInfo.RedirectStandardError = $true
    $startInfo.StandardErrorEncoding = [Text.Encoding]::UTF8
    $startInfo.Arguments = '--profile "' + $profile + '" --json sessions stop ' + [guid]::NewGuid().ToString()
    $probe = [Diagnostics.Process]::Start($startInfo)
    try {
      if ($probe.WaitForExit(12000)) {
        $message = $probe.StandardError.ReadToEnd().Trim()
        $result.sessionStopReachedCore = $probe.ExitCode -eq 1 -and $message -eq 'naru-cli: 대화를 찾을 수 없습니다.'
        if (!$result.sessionStopReachedCore) { "session stop: $message" }
      }
    } finally { $probe.Dispose() }
  } catch { "session stop: $_" }
}
if ($CheckSessionSend) {
  $result['archivedSendRejected'] = $false
  $cli = Join-Path $App 'naru-cli.exe'
  $info = [Diagnostics.ProcessStartInfo]::new($cli)
  $info.UseShellExecute = $false
  $info.CreateNoWindow = $true
  $info.RedirectStandardError = $true
  $info.StandardErrorEncoding = [Text.Encoding]::UTF8
  $info.Arguments = '--profile "' + $profile + '" --json sessions send ' + $deleteId + ' fixture'
  $probe = [Diagnostics.Process]::Start($info)
  try {
    if ($probe.WaitForExit(12000)) {
      $message = $probe.StandardError.ReadToEnd().Trim()
      $saved = Get-Content -Encoding UTF8 -Raw -LiteralPath (Join-Path $ai.FullName 'workspace.json') | ConvertFrom-Json
      $result.archivedSendRejected = $probe.ExitCode -eq 1 -and $message -eq 'naru-cli: 메시지를 보내려면 먼저 대화의 보관을 해제하세요.' -and $saved.active_id -eq $keepId -and (Get-Item -LiteralPath (Join-Path $sessionDir.FullName 'messages.jsonl')).Length -eq 0
      if (!$result.archivedSendRejected) { "archived send: $message" }
    }
  } finally { $probe.Dispose() }
}
if ($CheckSessionQueue) {
  $result['sessionQueueChanged'] = $false
  try {
    $cli = Join-Path $App 'naru-cli.exe'
    $moved = & $cli --profile $profile --json sessions queue $deleteId move 20 --before 15 | ConvertFrom-Json
    $list = & $cli --profile $profile --json sessions queue $deleteId | ConvertFrom-Json
    if (!$moved.ok -or $moved.moved_timestamp -ne 20 -or $moved.before_timestamp -ne 15 -or ($list.queued_messages.timestamp -join ',') -ne '20,15') { throw 'Move before did not persist' }
    $moved = & $cli --profile $profile --json sessions queue $deleteId move 20 --end | ConvertFrom-Json
    $list = & $cli --profile $profile --json sessions queue $deleteId | ConvertFrom-Json
    if (!$moved.ok -or $null -ne $moved.before_timestamp -or ($list.queued_messages.timestamp -join ',') -ne '15,20') { throw 'Move to end did not persist' }
    $editedText = "예약 문장 한 줄`n둘째 줄"
    $previousEncoding = $OutputEncoding
    try {
      $OutputEncoding = [Text.UTF8Encoding]::new($false)
      $updated = $editedText | & $cli --profile $profile --json sessions queue $deleteId edit 20 --stdin | ConvertFrom-Json
    } finally { $OutputEncoding = $previousEncoding }
    $listed = & $cli --profile $profile --json sessions queue $deleteId | ConvertFrom-Json
    if ($updated.ok -and $updated.updated_timestamp -eq 20 -and $listed.total -eq 2 -and $listed.queued_messages[1].text -ceq $editedText) {
      $removed = & $cli --profile $profile --json sessions queue $deleteId remove 20 | ConvertFrom-Json
      $listed = & $cli --profile $profile --json sessions queue $deleteId | ConvertFrom-Json
      $result.sessionQueueChanged = $removed.ok -and $removed.removed_timestamp -eq 20 -and $listed.ok -and $listed.total -eq 1 -and $listed.queued_messages[0].timestamp -eq 15
    }
  } catch { "session queue: $_" }
}
if ($CheckSessionDelete) {
  $result['sessionDeleted'] = $false
  try {
    $cli = Join-Path $App 'naru-cli.exe'
    $deleted = & $cli --profile $profile --json sessions delete $deleteId --yes | ConvertFrom-Json
    if ($LASTEXITCODE -eq 0 -and $deleted.ok -and $deleted.deleted -eq $deleteId) {
      $saved = Get-Content -Encoding UTF8 -Raw -LiteralPath (Join-Path $ai.FullName 'workspace.json') | ConvertFrom-Json
      $entries = if ($saved.version -eq 3) { @($saved.entries) } else { @($saved.conversations) }
      $result.sessionDeleted = $saved.active_id -eq $keepId -and @($entries).Count -eq 1 -and $entries[0].id -eq $keepId
    }
  } catch { "session delete: $_" }
}
# Address the visible browser widget on the fixture desktop; an auxiliary window can be the process's MainWindow.
function Request-Close {
  if (-not $main -or -not (Get-Process -Id $main.ProcessId -ErrorAction SilentlyContinue)) { return }
  if ($Visible) { [void](Get-Process -Id $main.ProcessId).CloseMainWindow(); return }
  # A window is asked to close from its own desktop: a message does not cross from one desktop to another.
  $argsForClose = @('-NoProfile','-NonInteractive','-ExecutionPolicy','Bypass','-File',(Join-Path $helpers 'desktop-windows.ps1'),'-BrowserPid',[string]$main.ProcessId,'-CloseBrowser')
  & $powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $helpers 'hidden-desktop.ps1') -Exe $powershell -ArgumentsBase64 (ConvertTo-ArgumentText $argsForClose) | Out-Null
}
Request-Close
$deadline = (Get-Date).AddSeconds(60)
$asked = Get-Date
while ((Get-Date) -lt $deadline) {
  $left = @(Get-CimInstance Win32_Process -Filter "Name='naru-cef.exe'" | Where-Object { $_.CommandLine -like "*$profile*" })
  if ($left.Count -eq 0) { break }
  if (((Get-Date) - $asked).TotalSeconds -ge 8) { Request-Close; $asked = Get-Date }
  Start-Sleep -Milliseconds 500
}
$left = @(Get-CimInstance Win32_Process -Filter "Name='naru-cef.exe'" | Where-Object { $_.CommandLine -like "*$profile*" })
$log = Join-Path $profile 'naru-host.log'
if (Test-Path -LiteralPath $log) {
  $lines = Get-Content -LiteralPath $log
  $result.cleanShutdown = ($left.Count -eq 0) -and ($lines.Count -gt 0) -and ($lines[-1] -match 'clean shutdown')
  "host log tail: " + (($lines | Select-Object -Last 3) -join ' | ')
}
if ($left.Count -gt 0) { "still running: $($left.Count) process(es); not killed" }

$passed = $result.window -and $result.screenshot -and $result.newRuntimeFolder -and $result.cleanShutdown -and (!$CheckSessionStop -or $result.sessionStopReachedCore) -and (!$CheckSessionDelete -or $result.sessionDeleted) -and (!$CheckSessionQueue -or $result.sessionQueueChanged) -and (!$CheckSessionSend -or $result.archivedSendRejected)
($result.GetEnumerator() | ForEach-Object { "$($_.Key)=$($_.Value)" }) -join ' '
if ($Visible) { "screenshot: $Out" }
if ($passed -and -not $Keep) {
  $item = Get-Item -LiteralPath $profile
  if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -or $item.Parent.FullName -ne (Get-Item -LiteralPath $smoke).FullName -or $item.Name -notmatch '^preview-smoke-[0-9a-f]{8}$') {
    throw "Unexpected smoke profile path: $profile"
  }
  for ($attempt = 1; $attempt -le 5; $attempt++) {
    try {
      Remove-Item -LiteralPath $item.FullName -Recurse -Force -Confirm:$false -ErrorAction Stop
      break
    } catch [IO.IOException] {
      if (!(Test-Path -LiteralPath $item.FullName)) { break }
      if ($attempt -eq 5 -or ($_.Exception.HResult -band 0xffff) -notin @(32,33,145)) { throw }
      Start-Sleep -Milliseconds (150 * $attempt)
    }
  }
  if (Test-Path -LiteralPath $item.FullName) { throw "Smoke profile still present: $profile" }
  'profile: removed'
} else { "profile kept: $profile" }
if ($passed) { 'PASSED preview smoke'; exit 0 } else { 'FAILED preview smoke'; exit 1 }
