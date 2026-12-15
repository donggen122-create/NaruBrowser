# Lists the top-level windows of a Windows desktop that is not the one the user works on (see hidden-desktop.ps1):
# one JSON line per window with its title, class, process id, whether it is visible and its rectangle.
# Nothing is listed (exit code 3) when the desktop does not exist.
#
#   powershell -File tests\helpers\desktop-windows.ps1 [-Desktop NaruTest]
param([string]$Desktop = 'NaruTest', [int]$BrowserPid, [int]$WaitSeconds = 0, [switch]$CloseBrowser)
$ErrorActionPreference = 'Stop'

Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

public static class NaruDesktopWindows {
  public delegate bool EnumProc(IntPtr window, IntPtr parameter);
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }

  [DllImport("user32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
  public static extern IntPtr OpenDesktopW(string name, int flags, bool inherit, uint access);
  [DllImport("user32.dll", SetLastError = true)]
  public static extern bool CloseDesktop(IntPtr desktop);
  [DllImport("user32.dll", SetLastError = true)]
  public static extern bool EnumDesktopWindows(IntPtr desktop, EnumProc callback, IntPtr parameter);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)]
  public static extern int GetWindowTextW(IntPtr window, StringBuilder text, int count);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)]
  public static extern int GetClassNameW(IntPtr window, StringBuilder text, int count);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr window);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr window, out RECT rect);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr window, out uint process);

  [DllImport("user32.dll")] static extern bool PostMessageW(IntPtr window, uint message, IntPtr wparam, IntPtr lparam);

  public static List<string> List(string desktop, int browserPid, bool closing) {
    // DESKTOP_READOBJECTS | DESKTOP_ENUMERATE
    IntPtr handle = OpenDesktopW(desktop, 0, false, 0x0001 | 0x0040);
    if (handle == IntPtr.Zero) return null;
    var lines = new List<string>();
    try {
      EnumDesktopWindows(handle, (window, parameter) => {
        var title = new StringBuilder(512); GetWindowTextW(window, title, 512);
        var kind = new StringBuilder(256); GetClassNameW(window, kind, 256);
        RECT rect; GetWindowRect(window, out rect);
        uint process; GetWindowThreadProcessId(window, out process);
        if (browserPid != 0 && (process != browserPid || !IsWindowVisible(window) || title.Length == 0 ||
            rect.Right - rect.Left < 400 || kind.ToString() != "Chrome_WidgetWin_1")) return true;
        if (closing && !PostMessageW(window, 0x0010, IntPtr.Zero, IntPtr.Zero)) return true;
        lines.Add(string.Join("\t", new string[] { title.ToString().Replace("\t", " "), kind.ToString(), process.ToString(),
          IsWindowVisible(window) ? "1" : "0", rect.Left.ToString(), rect.Top.ToString(), (rect.Right - rect.Left).ToString(), (rect.Bottom - rect.Top).ToString() }));
        return !closing;
      }, IntPtr.Zero);
    } finally { CloseDesktop(handle); }
    return lines;
  }
}
'@

if ($Desktop -notmatch '^[A-Za-z][A-Za-z0-9]{2,30}$') { Write-Error "bad desktop name: $Desktop"; exit 2 }
if ($CloseBrowser -and $BrowserPid -le 0) { throw 'Supply the fixture browser PID to close.' }
$until = [DateTime]::UtcNow.AddSeconds($WaitSeconds)
do {
  $lines = [NaruDesktopWindows]::List($Desktop,$BrowserPid,$CloseBrowser.IsPresent)
  if ($null -eq $lines) { exit 3 }
  if ($lines.Count -or !$BrowserPid -or [DateTime]::UtcNow -ge $until) { break }
  Start-Sleep -Milliseconds 200
} while ($true)
foreach ($line in $lines) {
  $f = $line -split "`t"
  [pscustomobject]@{ title = $f[0]; class = $f[1]; pid = [int]$f[2]; visible = ($f[3] -eq '1'); x = [int]$f[4]; y = [int]$f[5]; width = [int]$f[6]; height = [int]$f[7] } | ConvertTo-Json -Compress
}
