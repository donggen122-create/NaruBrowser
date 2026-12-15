# Starts a program on a Windows desktop of its own, so that none of its windows can reach the screen the user works
# on: a window lives on the desktop its process was started on, and only the desktop that receives input is shown.
# Nothing is started when the desktop cannot be made (it never falls back to the user's desktop).
#
#   powershell -File tests\helpers\hidden-desktop.ps1 -Exe <program> [-ArgumentsBase64 <text>] [-Desktop NaruTest] [-NoWait]
#
# The arguments of the program are a JSON array of strings, UTF-8, in base64 (arguments that begin with a dash would
# otherwise be taken for parameters of this script).
# Without -NoWait the script waits for the program and exits with its exit code. With -NoWait it prints the process
# id and returns; the desktop lives as long as a process runs on it.
param(
  [Parameter(Mandatory = $true)][string]$Exe,
  [string]$ArgumentsBase64 = '',
  [string]$Desktop = 'NaruTest',
  [string]$WorkingDirectory = '',
  [switch]$NoWait
)
$ErrorActionPreference = 'Stop'
$Arguments = @()
if ($ArgumentsBase64) {
  # Windows PowerShell 5.1 hands a JSON array on as one object: it is taken apart here.
  $parsed = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($ArgumentsBase64)) | ConvertFrom-Json
  $Arguments = @($parsed | ForEach-Object { [string]$_ })
}

Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Text;

public static class NaruHiddenDesktop {
  [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
  public struct STARTUPINFO {
    public int cb; public string lpReserved; public string lpDesktop; public string lpTitle;
    public int dwX, dwY, dwXSize, dwYSize, dwXCountChars, dwYCountChars, dwFillAttribute, dwFlags;
    public short wShowWindow, cbReserved2; public IntPtr lpReserved2, hStdInput, hStdOutput, hStdError;
  }
  [StructLayout(LayoutKind.Sequential)]
  public struct PROCESS_INFORMATION { public IntPtr hProcess, hThread; public int dwProcessId, dwThreadId; }

  [DllImport("user32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
  public static extern IntPtr CreateDesktopW(string name, IntPtr device, IntPtr devmode, int flags, uint access, IntPtr security);
  [DllImport("user32.dll", SetLastError = true)]
  public static extern bool CloseDesktop(IntPtr desktop);
  [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
  public static extern bool CreateProcessW(string application, StringBuilder commandLine, IntPtr processAttributes, IntPtr threadAttributes,
    bool inheritHandles, uint flags, IntPtr environment, string directory, ref STARTUPINFO startup, out PROCESS_INFORMATION process);
  [DllImport("kernel32.dll", SetLastError = true)]
  public static extern uint WaitForSingleObject(IntPtr handle, uint milliseconds);
  [DllImport("kernel32.dll", SetLastError = true)]
  public static extern bool GetExitCodeProcess(IntPtr handle, out uint code);
  [DllImport("kernel32.dll")]
  public static extern bool CloseHandle(IntPtr handle);
  [DllImport("user32.dll", SetLastError = true)]
  public static extern uint WaitForInputIdle(IntPtr process, uint milliseconds);
}
'@

if ($Desktop -notmatch '^[A-Za-z][A-Za-z0-9]{2,30}$') { Write-Error "bad desktop name: $Desktop"; exit 2 }
if ($Desktop -ieq 'Default' -or $Desktop -ieq 'Winlogon') { Write-Error 'that is a desktop of Windows itself'; exit 2 }
$exePath = (Resolve-Path -LiteralPath $Exe).Path

# One argument of a Windows command line (the rules of CommandLineToArgvW).
function Format-Argument([string]$text) {
  if ($text -ne '' -and $text -notmatch '[\s"]') { return $text }
  $escaped = [regex]::Replace($text, '(\\*)"', { param($m) ($m.Groups[1].Value * 2) + '\"' })
  $escaped = [regex]::Replace($escaped, '(\\+)$', { param($m) $m.Groups[1].Value * 2 })
  return '"' + $escaped + '"'
}
$line = (@(Format-Argument $exePath) + @($Arguments | ForEach-Object { Format-Argument $_ })) -join ' '

$GENERIC_ALL = [uint32]0x10000000
$handle = [NaruHiddenDesktop]::CreateDesktopW($Desktop, [IntPtr]::Zero, [IntPtr]::Zero, 0, $GENERIC_ALL, [IntPtr]::Zero)
if ($handle -eq [IntPtr]::Zero) {
  Write-Error "the desktop could not be made (error $([Runtime.InteropServices.Marshal]::GetLastWin32Error())): nothing was started"
  exit 3
}
try {
  $startup = New-Object NaruHiddenDesktop+STARTUPINFO
  $startup.cb = [Runtime.InteropServices.Marshal]::SizeOf($startup)
  $startup.lpDesktop = 'WinSta0\' + $Desktop
  $process = New-Object NaruHiddenDesktop+PROCESS_INFORMATION
  $directory = if ($WorkingDirectory) { (Resolve-Path -LiteralPath $WorkingDirectory).Path } else { Split-Path -Parent $exePath }
  $ok = [NaruHiddenDesktop]::CreateProcessW($exePath, (New-Object Text.StringBuilder $line), [IntPtr]::Zero, [IntPtr]::Zero, $false, 0, [IntPtr]::Zero, $directory, [ref]$startup, [ref]$process)
  if (-not $ok) {
    Write-Error "the program could not be started (error $([Runtime.InteropServices.Marshal]::GetLastWin32Error()))"
    exit 4
  }
  [void][NaruHiddenDesktop]::CloseHandle($process.hThread)
  if ($NoWait) {
    # A desktop is gone when nothing holds it. The program holds it once it has attached to it, which is when it
    # first waits for input: this script keeps its own hold until then, or the program would start on a desktop
    # that no longer exists and end at once.
    [void][NaruHiddenDesktop]::WaitForInputIdle($process.hProcess, 20000)
    Start-Sleep -Milliseconds 500
    $ended = [NaruHiddenDesktop]::WaitForSingleObject($process.hProcess, 0) -eq 0
    [void][NaruHiddenDesktop]::CloseHandle($process.hProcess)
    if ($ended) { Write-Error 'the program ended right after it was started'; exit 5 }
    Write-Output "pid=$($process.dwProcessId)"
    exit 0
  }
  [void][NaruHiddenDesktop]::WaitForSingleObject($process.hProcess, [uint32]::MaxValue)
  $code = [uint32]0
  [void][NaruHiddenDesktop]::GetExitCodeProcess($process.hProcess, [ref]$code)
  [void][NaruHiddenDesktop]::CloseHandle($process.hProcess)
  exit ([int]$code)
} finally {
  [void][NaruHiddenDesktop]::CloseDesktop($handle)
}
