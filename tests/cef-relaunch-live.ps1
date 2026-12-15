# Start address, second launch and the "Google API keys are missing" infobar, checked on a bundle
# without a debug port (release or debug), so it also runs against the installed preview:
#   1. start with --url=<conversation page> on a fresh profile: the window shows that page
#   2. start again with --url=<tasks page> while it runs: no second window, the page opens as a tab
#      of the running window
#   3. start again without --url: Chromium's behaviour, one new window
#   4. no window ever shows the infobar (read from the window's accessibility tree)
#   5. close, start again with --url=<conversation page>: the restored session and the page
# Windows are captured with agent-desktop (no focus change, no input) into cef-host\preview-evidence.
# Windows are closed with WM_CLOSE, the way a user closes them.
#
#   powershell -File tests\cef-relaunch-live.ps1 [-App <dir with naru-cef.exe>] [-Tag <name>] [-Keep]
#
# The profile is made under .tools\smoke\polish-relaunch-* of this checkout and removed after a pass.
param(
  [string]$App = '',
  [string]$Tag = 'relaunch',
  [switch]$Keep
)
$ErrorActionPreference = 'Stop'
$project = Split-Path -Parent $PSScriptRoot
if (-not $App) { $App = Join-Path $project 'target\cef\bundle\naru-cef' }
$exe = Join-Path $App 'naru-cef.exe'
if (-not (Test-Path -LiteralPath $exe)) { "FAILED: no naru-cef.exe in $App"; exit 1 }
$smoke = Join-Path $project '.tools\smoke'
New-Item -ItemType Directory -Force $smoke | Out-Null
$profile = Join-Path $smoke ('polish-relaunch-' + [Guid]::NewGuid().ToString('N').Substring(0, 8))
$temp = Join-Path $project '.tools\temp'
New-Item -ItemType Directory -Force $temp | Out-Null
$evidence = Join-Path $project 'cef-host\preview-evidence'
New-Item -ItemType Directory -Force $evidence | Out-Null

$env:NARU_AGENT_RT = '1'
$env:TEMP = $temp
$env:TMP = $temp
foreach ($name in @('NARU_TEST_CHAT_FIXTURE', 'NARU_TEST_RT_FIXTURE', 'NARU_TEST_AGENT_FIXTURE')) { Remove-Item "Env:$name" -ErrorAction SilentlyContinue }
$env:AGENT_DESKTOP_HOME = 'C:\Users\' + [Environment]::UserName + '\.codex\naru-desktop-state'

Add-Type -Namespace NaruTest -Name Win -MemberDefinition @'
[DllImport("user32.dll")] public static extern bool PostMessage(IntPtr hWnd, uint msg, IntPtr w, IntPtr l);
'@

$origin = 'chrome-extension://gpeoaafiehpfjmacmkloaghjnndnfjok'
$conversationPage = "$origin/conversation.html"
$tasksPage = "$origin/tasks.html"
$routinesPage = "$origin/routines.html"
# Page titles, built from code points so that the script stays ASCII: conversation, tasks, routines.
$naru = [string]::new([char[]](0xB098, 0xB8E8))
$conversationTitle = $naru + ' ' + [string]::new([char[]](0xB300, 0xD654))
$tasksTitle = $naru + ' ' + [string]::new([char[]](0xC791, 0xC5C5))
$routinesTitle = $naru + ' ' + [string]::new([char[]](0xB8E8, 0xD2F4))

$result = [ordered]@{}
$failures = New-Object System.Collections.ArrayList
function Check($name, $ok, $detail) {
  $result[$name] = [bool]$ok
  if (-not $ok) { [void]$failures.Add("$name ($detail)") }
}

function Main-Process {
  Get-CimInstance Win32_Process -Filter "Name='naru-cef.exe'" |
    Where-Object { $_.CommandLine -like "*$profile*" -and $_.CommandLine -notlike '*--type=*' } | Select-Object -First 1
}
function Windows-Of($processId) {
  @((agent-desktop list-windows | ConvertFrom-Json).data | Where-Object { $_.pid -eq $processId -and $_.app_name -eq 'naru-cef.exe' })
}
function Wait-Windows($processId, $count, $seconds) {
  $deadline = (Get-Date).AddSeconds($seconds)
  do {
    $windows = Windows-Of $processId
    if ($windows.Count -ge $count) { return $windows }
    Start-Sleep -Milliseconds 500
  } while ((Get-Date) -lt $deadline)
  return $windows
}
# All text of a window's accessibility tree (tab titles, infobar, address bar).
function Text-Of($window) {
  $snap = agent-desktop snapshot --window-id $window.id --max-depth 40 --timeout-ms 8000 --compact
  ($snap | Out-String)
}
function Shot($window, $name) {
  $file = Join-Path $evidence ("$Tag-$name.png")
  $shot = agent-desktop screenshot --window-id $window.id $file | ConvertFrom-Json
  if ($shot.ok) { "picture: $file" } else { "picture failed: $name" }
}
function Start-Naru($arguments) {
  Start-Process -FilePath $exe -ArgumentList $arguments -WorkingDirectory $App -PassThru
}
function Close-All {
  $main = Main-Process
  if ($main) {
    foreach ($window in (Windows-Of $main.ProcessId)) {
      $handle = [IntPtr][Int64]($window.id -replace '^w-', '')
      [void][NaruTest.Win]::PostMessage($handle, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero)
      Start-Sleep -Milliseconds 300
    }
  }
  $deadline = (Get-Date).AddSeconds(40)
  while ((Get-Date) -lt $deadline) {
    $left = @(Get-CimInstance Win32_Process -Filter "Name='naru-cef.exe'" | Where-Object { $_.CommandLine -like "*$profile*" })
    if ($left.Count -eq 0) { return $true }
    Start-Sleep -Milliseconds 500
  }
  return $false
}
$infobarPattern = 'Google API'

try {
  # 1. First launch with --url.
  [void](Start-Naru @("--profile=$profile", "--url=$conversationPage"))
  Start-Sleep -Seconds 4
  $main = $null
  $deadline = (Get-Date).AddSeconds(20)
  while (-not $main -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 500; $main = Main-Process }
  if (-not $main) { throw 'the browser process did not start' }
  $windows = @(Wait-Windows $main.ProcessId 1 20)
  Start-Sleep -Seconds 4
  $windows = @(Windows-Of $main.ProcessId)
  Check 'first.oneWindow' ($windows.Count -eq 1) "windows: $($windows.Count)"
  Check 'first.urlPage' ($windows[0].title -like "*$conversationTitle*") "title: $($windows[0].title)"
  $text = Text-Of $windows[0]
  Check 'first.noInfobar' ($text -notmatch $infobarPattern) 'infobar text found'
  Shot $windows[0] '1-first-launch'

  # 2. Second launch with --url while it runs.
  $second = Start-Naru @("--profile=$profile", "--url=$tasksPage")
  Check 'relaunchUrl.exited' ($second.WaitForExit(20000)) 'second process still running'
  Start-Sleep -Seconds 4
  $windows = @(Windows-Of $main.ProcessId)
  Check 'relaunchUrl.noSecondWindow' ($windows.Count -eq 1) "windows: $($windows.Count)"
  $text = Text-Of $windows[0]
  Check 'relaunchUrl.tabOpened' ($windows[0].title -like "*$tasksTitle*") "title: $($windows[0].title)"
  Check 'relaunchUrl.firstTabKept' ($text -like "*$conversationTitle*") 'conversation tab missing'
  Check 'relaunchUrl.noInfobar' ($text -notmatch $infobarPattern) 'infobar text found'
  Shot $windows[0] '2-relaunch-url'

  # 3. Second launch without --url: a new window.
  $third = Start-Naru @("--profile=$profile")
  Check 'relaunchPlain.exited' ($third.WaitForExit(20000)) 'second process still running'
  $windows = @(Wait-Windows $main.ProcessId 2 15)
  Start-Sleep -Seconds 3
  $windows = @(Windows-Of $main.ProcessId)
  Check 'relaunchPlain.newWindow' ($windows.Count -eq 2) "windows: $($windows.Count)"
  $index = 0
  foreach ($window in $windows) {
    $index++
    $text = Text-Of $window
    Check "relaunchPlain.noInfobar$index" ($text -notmatch $infobarPattern) "infobar text found in $($window.title)"
    Shot $window "3-relaunch-plain-$index"
  }

  Check 'closed1' (Close-All) 'processes left after closing the windows'

  # 5. Start again on the profile that now has a session, with --url of a page it did not have.
  [void](Start-Naru @("--profile=$profile", "--url=$routinesPage"))
  $main = $null
  $deadline = (Get-Date).AddSeconds(20)
  while (-not $main -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 500; $main = Main-Process }
  if (-not $main) { throw 'the browser process did not start again' }
  [void](Wait-Windows $main.ProcessId 1 20)
  Start-Sleep -Seconds 8
  $windows = @(Windows-Of $main.ProcessId)
  $all = ($windows | ForEach-Object { Text-Of $_ }) -join "`n"
  $titles = ($windows | ForEach-Object { $_.title }) -join ' | '
  Check 'restore.urlTabKept' ($all -like "*$routinesTitle*") "titles: $titles"
  $restoreLog = @(Get-Content -LiteralPath (Join-Path $profile 'naru-host.log') -Encoding UTF8 | Select-String -Pattern 'session: previous=true')
  Check 'restore.hadSession' ($restoreLog.Count -gt 0) 'no previous session at the restart'
  Check 'restore.noInfobar' ($all -notmatch $infobarPattern) 'infobar text found'
  $index = 0
  foreach ($window in $windows) { $index++; Shot $window "4-restart-url-$index" }
  "restart windows: $($windows.Count) titles: $titles"
} catch {
  Check 'run' $false $_.Exception.Message
} finally {
  $closed = Close-All
  Check 'closed2' $closed 'processes left after closing the windows'
}

$log = Join-Path $profile 'naru-host.log'
if (Test-Path -LiteralPath $log) {
  $lines = Get-Content -LiteralPath $log -Encoding UTF8
  Check 'cleanShutdown' ($lines[-1] -match 'clean shutdown') $lines[-1]
  ($lines | Select-String -Pattern 'relaunch|session restored|first window|ignored') | ForEach-Object { "log: $($_.Line)" }
}
($result.GetEnumerator() | ForEach-Object { "$($_.Key)=$($_.Value)" }) -join ' '
$passed = $failures.Count -eq 0
if ($passed -and -not $Keep) {
  $item = Get-Item -LiteralPath $profile
  if (-not ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -and $item.Parent.FullName -eq (Get-Item -LiteralPath $smoke).FullName) {
    Remove-Item -LiteralPath $profile -Recurse -Force -Confirm:$false
    'profile: removed'
  }
} else { "profile kept: $profile" }
if ($passed) { 'PASSED relaunch check'; exit 0 }
$failures | ForEach-Object { "failed: $_" }
'FAILED relaunch check'
exit 1
