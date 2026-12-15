# Prints the token integrity level of every naru-cef.exe process
# (Untrusted = sandboxed renderer/utility, Low = GPU, Medium = browser).
Add-Type @"
using System; using System.Runtime.InteropServices;
public static class NaruTok {
  [DllImport("kernel32.dll", SetLastError=true)] public static extern IntPtr OpenProcess(uint a, bool b, int pid);
  [DllImport("advapi32.dll", SetLastError=true)] public static extern bool OpenProcessToken(IntPtr p, uint a, out IntPtr t);
  [DllImport("advapi32.dll", SetLastError=true)] public static extern bool GetTokenInformation(IntPtr t, int cls, IntPtr buf, int len, out int ret);
  [DllImport("advapi32.dll")] public static extern IntPtr GetSidSubAuthority(IntPtr sid, int n);
  [DllImport("advapi32.dll")] public static extern IntPtr GetSidSubAuthorityCount(IntPtr sid);
  [DllImport("kernel32.dll")] public static extern bool CloseHandle(IntPtr h);
  public static int Level(int pid) {
    IntPtr p = OpenProcess(0x1000, false, pid); if (p == IntPtr.Zero) return -1;
    IntPtr t; if (!OpenProcessToken(p, 8, out t)) { CloseHandle(p); return -2; }
    int n; GetTokenInformation(t, 25, IntPtr.Zero, 0, out n);
    IntPtr buf = Marshal.AllocHGlobal(n); int rid = -3;
    if (GetTokenInformation(t, 25, buf, n, out n)) {
      IntPtr sid = Marshal.ReadIntPtr(buf);
      int count = Marshal.ReadByte(GetSidSubAuthorityCount(sid));
      rid = Marshal.ReadInt32(GetSidSubAuthority(sid, count - 1));
    }
    Marshal.FreeHGlobal(buf); CloseHandle(t); CloseHandle(p); return rid;
  }
}
"@
Get-CimInstance Win32_Process -Filter "Name='naru-cef.exe'" | ForEach-Object {
  $c = $_.CommandLine
  $type = if ($c -match '--type=([a-z-]+)') { $Matches[1] } else { 'browser' }
  $sub = if ($c -match '--utility-sub-type=([\w.]+)') { $Matches[1] } else { '' }
  $rid = [NaruTok]::Level($_.ProcessId)
  $name = switch ($rid) { 0 { 'Untrusted' } 4096 { 'Low' } 8192 { 'Medium' } 12288 { 'High' } default { "rid=$rid" } }
  '{0,-6} {1,-12} {2,-34} integrity={3} child-has-no-sandbox-switch={4}' -f $_.ProcessId, $type, $sub, $name, ($type -ne 'browser' -and $c -match '--no-sandbox')
}
