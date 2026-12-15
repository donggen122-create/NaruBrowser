param([Parameter(Mandatory=$true)][int]$BrowserProcess, [Parameter(Mandatory=$true)][string]$OutputPath, [switch]$AllowFixtureExtension, [ValidateSet('Split','ReadingListAdd','ReadingListShow','Fullscreen','PwaMenu','OpenPwa','ConfirmPwa','UninstallPwa','PwaDialog','CancelPwa','TranslationMenu','PdfMenu','PdfSave','CancelPdf','PdfFeedback','FindMenu','FindBar','PrintMenu','PngMenu','PngSave','CancelPng','ArchiveMenu','ArchiveSave','CancelArchive','ArchiveFeedback','CancelFolderPicker','DownloadSave','RestartDownloadSave','CancelDownload','CancelVaultExport','CancelVaultRestore','RestoreVaultFixture','ImportLoginCsvFixture','AddVaultTotpFixture','InvalidVaultTotpFixture','ReplaceVaultTotpFixture','CancelVaultTotpFixture','OmniboxSearchFixture')][string]$Action = 'Split')
$ErrorActionPreference = 'Stop'
trap {
  if ($Action -in @('DownloadSave','RestartDownloadSave','CancelDownload','OmniboxSearchFixture')) { [IO.File]::WriteAllText($OutputPath,$_.Exception.Message) }
  break
}
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
public static class NaruFixtureMenus {
  public delegate bool Callback(IntPtr window, IntPtr arg);
  [DllImport("user32.dll")] static extern IntPtr GetThreadDesktop(uint thread);
  [DllImport("kernel32.dll")] static extern uint GetCurrentThreadId();
  [DllImport("user32.dll")] static extern bool EnumDesktopWindows(IntPtr desktop, Callback callback, IntPtr arg);
  [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr window, out uint process);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr window);
  [DllImport("user32.dll")] static extern IntPtr GetDlgItem(IntPtr window, int id);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetWindowText(IntPtr window, System.Text.StringBuilder text, int capacity);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetClassName(IntPtr window, System.Text.StringBuilder text, int capacity);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern bool PostMessage(IntPtr window, uint msg, IntPtr wparam, IntPtr lparam);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern bool GetUserObjectInformation(IntPtr handle, int index, System.Text.StringBuilder name, int bytes, out int needed);
  public static bool IsFixtureDesktop() {
    var name = new System.Text.StringBuilder(32);
    int needed;
    return GetUserObjectInformation(GetThreadDesktop(GetCurrentThreadId()),2,name,name.Capacity * sizeof(char),out needed)
      && name.ToString() == "NaruTest";
  }
  public static bool IsFixtureBrowserWindow(IntPtr window, int target) {
    uint process;
    GetWindowThreadProcessId(window,out process);
    var cls = new System.Text.StringBuilder(80);
    GetClassName(window,cls,cls.Capacity);
    return process == target && IsWindowVisible(window) && cls.ToString() == "Chrome_WidgetWin_1";
  }
  public static bool PostOmniboxEnter(IntPtr window, int target) {
    if (!IsFixtureBrowserWindow(window,target)) return false;
    // WM_KEYDOWN and WM_KEYUP for VK_RETURN with its usual scan code.
    return PostMessage(window,0x0100,(IntPtr)0x0D,(IntPtr)0x001C0001)
      && PostMessage(window,0x0101,(IntPtr)0x0D,(IntPtr)unchecked((int)0xC01C0001));
  }
  public static string Dialog(IntPtr window, string expectedTitle, bool saving) {
    var title = new System.Text.StringBuilder(120);
    var cls = new System.Text.StringBuilder(80);
    GetClassName(window,cls,cls.Capacity);
    if (cls.ToString() != "#32770") return "";
    GetWindowText(window,title,title.Capacity);
    if (title.ToString() != expectedTitle) return "dialog=" + title;
    int id = saving ? 1 : 2;
    IntPtr button = GetDlgItem(window,id);
    if (button == IntPtr.Zero) return "missing file dialog button " + id;
    // The isolated browser pre-fills its disposable destination and checks it again in its callback.
    return PostMessage(button,0x00F5,IntPtr.Zero,IntPtr.Zero) ? "invoked" : "dialog action failed";
  }
  [DllImport("user32.dll")] static extern bool EnumChildWindows(IntPtr window, Callback callback, IntPtr arg);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern IntPtr SendMessageTimeout(IntPtr window, uint msg, IntPtr wparam, System.Text.StringBuilder text, uint flags, uint timeout, out IntPtr result);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern IntPtr SendMessageTimeout(IntPtr window, uint msg, IntPtr wparam, IntPtr lparam, uint flags, uint timeout, out IntPtr result);
  public static bool SetFixtureFilename(IntPtr dialog, string path, bool restartDownload) {
    bool found = false;
    EnumChildWindows(dialog, (w,unused) => {
      var cls = new System.Text.StringBuilder(80);
      GetClassName(w,cls,cls.Capacity);
      if (cls.ToString() != "Edit" || !IsWindowVisible(w)) return true;
      var text = new System.Text.StringBuilder(512);
      IntPtr result;
      if (SendMessageTimeout(w,0x000D,(IntPtr)text.Capacity,text,2,300,out result) == IntPtr.Zero) return true;
      string expected = restartDownload ? @"^recover(?: \(\d+\))?(?:\.bin)?$" : @"^naru-saveas-fixture(?: \(\d+\))?(?:\.txt)?$";
      if (!System.Text.RegularExpressions.Regex.IsMatch(text.ToString(), expected)) return true;
      if (String.IsNullOrEmpty(path)) found = true;
      else {
        // Common Item Dialog tracks edit notifications from typed input, not WM_SETTEXT.
        if (SendMessageTimeout(w,0x00B1,IntPtr.Zero,new IntPtr(-1),2,300,out result) == IntPtr.Zero) return true;
        foreach (char c in path) {
          if (SendMessageTimeout(w,0x0102,(IntPtr)(int)c,(IntPtr)1,2,300,out result) == IntPtr.Zero) return true;
        }
        text.Clear();
        SendMessageTimeout(w,0x000D,(IntPtr)text.Capacity,text,2,300,out result);
        found = text.ToString() == path;
      }
      return !found;
    },IntPtr.Zero);
    return found;
  }
  [DllImport("user32.dll")] static extern int GetDlgCtrlID(IntPtr window);
  [DllImport("user32.dll")] static extern IntPtr GetParent(IntPtr window);
  // The shell filename edit lives inside the Common Item Dialog's filename control.
  static IntPtr FileNameEdit(IntPtr dialog) {
    IntPtr edit = IntPtr.Zero;
    EnumChildWindows(dialog, (w, unused) => {
      var cls = new System.Text.StringBuilder(80);
      GetClassName(w,cls,cls.Capacity);
      if (cls.ToString() != "Edit" || !IsWindowVisible(w)) return true;
      for (var parent = w; parent != IntPtr.Zero && parent != dialog; parent = GetParent(parent)) {
        if (GetDlgCtrlID(parent) == 1148) { edit = w; return false; }
      }
      return true;
    }, IntPtr.Zero);
    return edit;
  }
  static bool TypeFixtureText(IntPtr edit, string text) {
    IntPtr result;
    if (edit == IntPtr.Zero || SendMessageTimeout(edit,0x00B1,IntPtr.Zero,(IntPtr)(-1),2,300,out result) == IntPtr.Zero) return false;
    foreach (char c in text) {
      if (SendMessageTimeout(edit,0x0102,(IntPtr)(int)c,(IntPtr)1,2,300,out result) == IntPtr.Zero) return false;
    }
    return true;
  }
  public static bool SelectLoginFixture(IntPtr dialog, string path) {
    return IsFilePicker(dialog) && TypeFixtureText(FileNameEdit(dialog),path)
      && PostMessage(GetDlgItem(dialog,1),0x00F5,IntPtr.Zero,IntPtr.Zero);
  }
  public static bool RestoreFixtureStep(IntPtr dialog, int step, string archive) {
    string[] names = {"나루 Vault 백업 열기", "나루 Vault 복원 암호", "나루 Vault 복원 확인"};
    var title = new System.Text.StringBuilder(100);
    GetWindowText(dialog,title,title.Capacity);
    if (title.ToString() != names[step]) return false;
    if (step < 2) {
      var edit = step == 0 ? FileNameEdit(dialog) : GetDlgItem(dialog, 100);
      if (!TypeFixtureText(edit,step == 0 ? archive : "naru-fixture-restore-only")) return false;
    }
    var accept = GetDlgItem(dialog, step == 2 ? 6 : 1);
    return accept != IntPtr.Zero && PostMessage(accept,0x00F5,IntPtr.Zero,IntPtr.Zero);
  }
  [DllImport("user32.dll", EntryPoint="GetWindowLongW", ExactSpelling=true)] static extern int GetWindowStyle(IntPtr window, int index);
  [DllImport("shell32.dll", CharSet=CharSet.Unicode, ExactSpelling=true)] static extern IntPtr CommandLineToArgvW(string commandLine, out int count);
  [DllImport("kernel32.dll")] static extern IntPtr LocalFree(IntPtr memory);
  public static bool HasFixtureProfile(string commandLine, string profile) {
    if (String.IsNullOrEmpty(commandLine)) return false;
    int count;
    var args = CommandLineToArgvW(commandLine,out count);
    if (args == IntPtr.Zero) return false;
    try {
      bool found = false;
      for (int i = 1; i < count; i++) {
        var arg = Marshal.PtrToStringUni(Marshal.ReadIntPtr(args,i * IntPtr.Size));
        if (!arg.StartsWith("--profile=",StringComparison.OrdinalIgnoreCase)) continue;
        if (found || !String.Equals(arg,"--profile=" + profile,StringComparison.OrdinalIgnoreCase)) return false;
        found = true;
      }
      return found;
    } finally { LocalFree(args); }
  }
  static string ReadCaption(IntPtr window) {
    var text = new System.Text.StringBuilder(160);
    IntPtr result;
    return window != IntPtr.Zero
      && SendMessageTimeout(window,0x000D,(IntPtr)text.Capacity,text,2,300,out result) != IntPtr.Zero
      ? text.ToString() : "";
  }
  public static bool SubmitTotpFixture(IntPtr dialog, string action) {
    bool replacing = action == "ReplaceVaultTotpFixture" || action == "CancelVaultTotpFixture";
    var title = new System.Text.StringBuilder(100);
    GetWindowText(dialog,title,title.Capacity);
    if (title.ToString() != (replacing ? "나루 Vault 인증키 교체" : "나루 Vault 인증키 등록")
        || !IsFilePicker(dialog)
        || ReadCaption(GetDlgItem(dialog,101)) != "나루 테스트 인증 코드\nBase32 인증키 또는 otpauth://totp 주소") return false;
    var edit = GetDlgItem(dialog,100);
    // GWL_STYLE / ES_PASSWORD. Send characters only to the masked edit in this dialog.
    if (edit == IntPtr.Zero || !IsWindowVisible(edit) || (GetWindowStyle(edit,-16) & 0x20) == 0) return false;
    if (action == "CancelVaultTotpFixture") return CancelFilePicker(dialog);
    var accept = GetDlgItem(dialog,1);
    if (ReadCaption(accept) != "저장") return false;
    // Public fixtures, with the original secret from the RFC test vectors.
    string seed = action == "InvalidVaultTotpFixture" ? "INVALID0TESTSEED"
      : replacing ? "GA4TQNZWGU2DGMRRGA4TQNZWGU2DGMRR" : "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
    return TypeFixtureText(edit,seed) && PostMessage(accept,0x00F5,IntPtr.Zero,IntPtr.Zero);
  }
  public static bool IsFilePicker(IntPtr window) {
    var cls = new System.Text.StringBuilder(80);
    GetClassName(window,cls,cls.Capacity);
    return cls.ToString() == "#32770" && GetDlgItem(window,1) != IntPtr.Zero && GetDlgItem(window,2) != IntPtr.Zero;
  }
  public static bool CancelFilePicker(IntPtr window) {
    return IsFilePicker(window) && PostMessage(GetDlgItem(window,2),0x00F5,IntPtr.Zero,IntPtr.Zero);
  }
  public static IntPtr[] Windows(int target) {
    var handles = new List<IntPtr>();
    EnumDesktopWindows(GetThreadDesktop(GetCurrentThreadId()), (w,a) => {
      uint pid; GetWindowThreadProcessId(w,out pid);
      if (pid == target && IsWindowVisible(w)) handles.Add(w);
      return true;
    },IntPtr.Zero);
    return handles.ToArray();
  }
}
'@
$scope = [System.Windows.Automation.TreeScope]
$element = [System.Windows.Automation.AutomationElement]
$control = if ($AllowFixtureExtension -or $Action -in @('PwaDialog','ConfirmPwa','UninstallPwa','CancelPwa','PdfSave','CancelPdf','PngSave','CancelPng','ArchiveSave','CancelArchive')) { [System.Windows.Automation.ControlType]::Button } else { [System.Windows.Automation.ControlType]::MenuItem }
$menuType = New-Object System.Windows.Automation.PropertyCondition($element::ControlTypeProperty, $control)
$fixtureProcesses = @($BrowserProcess)
if ($Action -in @('CancelFolderPicker','DownloadSave','RestartDownloadSave','CancelDownload','ImportLoginCsvFixture')) {
  # Chromium can host the Windows shell picker in a utility process in the same test browser.
  $exe = (Get-Process -Id $BrowserProcess).Path
  $children = @(Get-CimInstance Win32_Process -Filter "Name='naru-cef.exe'" -Property ProcessId,ParentProcessId,ExecutablePath | Where-Object ExecutablePath -eq $exe)
  do {
    $known = $fixtureProcesses.Count
    $fixtureProcesses += @($children | Where-Object { $_.ParentProcessId -in $fixtureProcesses -and $_.ProcessId -notin $fixtureProcesses } | ForEach-Object { [int]$_.ProcessId })
  } while ($fixtureProcesses.Count -gt $known)
}
$restoreStep = 0
$totpFixture = $Action -in @('AddVaultTotpFixture','InvalidVaultTotpFixture','ReplaceVaultTotpFixture','CancelVaultTotpFixture')
if ($Action -eq 'OmniboxSearchFixture') {
  $fixtureDir = Get-Item -LiteralPath ([IO.Path]::GetDirectoryName($OutputPath))
  $smokeRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..\.tools\smoke'))
  $process = Get-CimInstance Win32_Process -Filter "ProcessId=$BrowserProcess"
  if (!$fixtureDir.PSIsContainer -or $fixtureDir.Name -notmatch '^cef-beta-surfaces-[a-z0-9]+$' -or
      $fixtureDir.Parent.FullName -ne $smokeRoot -or ($fixtureDir.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
      $process.Name -ne 'naru-cef.exe' -or [IO.Path]::GetFileName($process.ExecutablePath) -ne 'naru-cef.exe' -or
      ![NaruFixtureMenus]::IsFixtureDesktop()) {
    throw 'Expected a Naru browser on the isolated fixture desktop.'
  }
  if (![NaruFixtureMenus]::HasFixtureProfile($process.CommandLine,$fixtureDir.FullName)) {
    $baseProfile = Get-Item -LiteralPath (Join-Path $fixtureDir.FullName 'base-profile') -ErrorAction SilentlyContinue
    if (!$baseProfile.PSIsContainer -or ($baseProfile.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
        ![NaruFixtureMenus]::HasFixtureProfile($process.CommandLine,$baseProfile.FullName)) {
      throw 'Expected an isolated omnibox fixture profile.'
    }
  }
  $omniboxType = [System.Windows.Automation.OrCondition]::new(
    [System.Windows.Automation.PropertyCondition]::new($element::NameProperty,'주소창 및 검색창'),
    [System.Windows.Automation.PropertyCondition]::new($element::NameProperty,'Address and search bar'))
}
if ($totpFixture) {
  $fixtureDir = Get-Item -LiteralPath ([IO.Path]::GetDirectoryName($OutputPath))
  $process = Get-CimInstance Win32_Process -Filter "ProcessId=$BrowserProcess"
  if (!$fixtureDir.PSIsContainer -or $fixtureDir.Name -notmatch '^cef-beta-surfaces-[a-z0-9]+$' -or
      ($fixtureDir.Attributes -band [IO.FileAttributes]::ReparsePoint) -or $process.Name -ne 'naru-cef.exe' -or
      ![NaruFixtureMenus]::HasFixtureProfile($process.CommandLine,$fixtureDir.FullName)) {
    throw 'Expected an isolated TOTP fixture profile.'
  }
}
if ($Action -in @('RestoreVaultFixture','ImportLoginCsvFixture')) {
  $fixtureDir = [IO.Path]::GetFullPath([IO.Path]::GetDirectoryName($OutputPath))
  $filename = if ($Action -eq 'ImportLoginCsvFixture') { 'fixture-site-logins.csv' } else { 'fixture-restore.naruvault' }
  $archive = Join-Path $fixtureDir $filename
  $process = Get-CimInstance Win32_Process -Filter "ProcessId=$BrowserProcess"
  if ((Split-Path $fixtureDir -Leaf) -notmatch '^cef-beta-surfaces-[a-z0-9]+$' -or
      $process.Name -ne 'naru-cef.exe' -or $process.CommandLine -notmatch ([regex]::Escape('--profile=' + $fixtureDir) + '(?=["\s]|$)') -or
      !(Test-Path -LiteralPath $archive -PathType Leaf)) { throw 'Expected an isolated browser profile and its fixture file.' }
}
$observed = @{}
$names = if ($AllowFixtureExtension) { @('허용','Allow','승인','권한 추가','Add permissions') } elseif ($Action -eq 'PwaMenu') { @('웹 앱 설치…') } elseif ($Action -eq 'OpenPwa') { @('설치한 웹 앱으로 열기') }
elseif ($Action -eq 'Fullscreen') { @('전체 화면 전환','전체 화면 종료','전체 화면','Exit full screen','Full screen') }
elseif ($Action -eq 'ReadingListAdd') { @('읽기 목록에 추가','Add to reading list','Add to Reading List') }
elseif ($Action -eq 'ReadingListShow') { @('읽기 목록 열기','Show reading list','Show Reading List') }
elseif ($Action -eq 'ArchiveMenu') { @('오프라인 웹페이지로 저장…') }
elseif ($Action -eq 'PngMenu') { @('현재 화면을 PNG로 저장…') }
elseif ($Action -eq 'FindMenu') { @('페이지에서 찾기…') }
elseif ($Action -eq 'PdfMenu') { @('PDF로 저장…') } elseif ($Action -in @('PwaDialog','ConfirmPwa')) { @('설치','Install') } elseif ($Action -eq 'UninstallPwa') { @('제거','삭제','Uninstall','Remove') } elseif ($Action -eq 'CancelPwa') { @('취소','Cancel') } else { @('분할 보기 열기') }
$deadline = [DateTime]::UtcNow.AddSeconds(12)
while ([DateTime]::UtcNow -lt $deadline) {
  $handles = foreach ($processId in $fixtureProcesses) { [NaruFixtureMenus]::Windows($processId) }
  foreach ($handle in $handles) {
    try {
      if ($Action -eq 'OmniboxSearchFixture') {
        if (![NaruFixtureMenus]::IsFixtureBrowserWindow($handle,$BrowserProcess)) { continue }
        $window = $element::FromHandle($handle)
        $fields = @($window.FindAll($scope::Descendants,$omniboxType) | Where-Object {
          $_.Current.ProcessId -eq $BrowserProcess -and $_.Current.IsEnabled -and $_.Current.IsKeyboardFocusable -and
            $_.Current.ControlType -in @([System.Windows.Automation.ControlType]::Edit,[System.Windows.Automation.ControlType]::ComboBox)
        })
        if ($fields.Count -ne 1) {
          $observed[[string]$handle] = "Native omnibox matches: $($fields.Count)"
          continue
        }
        $field = $fields[0]
        $field.SetFocus()
        $value = $field.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern)
        $value.SetValue('naru omnibox fixture')
        if ($value.Current.Value -cne 'naru omnibox fixture') { throw 'Native omnibox did not receive the fixture text.' }
        if (![NaruFixtureMenus]::PostOmniboxEnter($handle,$BrowserProcess)) { throw 'Could not submit the fixture omnibox.' }
        [IO.File]::WriteAllText($OutputPath,'invoked')
        exit 0
      }
      if ($Action -in @('DownloadSave','RestartDownloadSave','CancelDownload')) {
        if (![NaruFixtureMenus]::IsFilePicker($handle)) { continue }
        $dialog = $element::FromHandle($handle)
        $title = $dialog.Current.Name
        if ($title -notin @('다른 이름으로 저장','Save As','저장','Save')) {
          $observed[[string]$handle] = "unexpected picker title $title"
          continue
        }
        $target = $null
        if ($Action -ne 'CancelDownload') {
          $dir = Get-Item -LiteralPath ([IO.Path]::GetDirectoryName($OutputPath))
          $choice = Get-Item -LiteralPath (Join-Path $dir.FullName 'save-as-choice')
          $fileName = if ($Action -eq 'RestartDownloadSave') { 'fresh-download.bin' } else { 'naru-renamed.txt' }
          $target = Join-Path $choice.FullName $fileName
          if ($dir.Name -notlike 'cef-beta-surfaces-*' -or $choice.Parent.FullName -ne $dir.FullName -or
              (($dir.Attributes -bor $choice.Attributes) -band [IO.FileAttributes]::ReparsePoint) -or (Test-Path -LiteralPath $target)) { throw 'Unexpected Save As fixture location' }
        }
        if (![NaruFixtureMenus]::SetFixtureFilename($handle,$target,($Action -eq 'RestartDownloadSave'))) {
          $observed[[string]$handle] = 'Fixture filename field unavailable'
          continue
        }
        $result = [NaruFixtureMenus]::Dialog($handle,$title,($Action -ne 'CancelDownload'))
        if ($result -ne 'invoked') { $observed[[string]$handle] = $result; continue }
        $closeBy = [DateTime]::UtcNow.AddSeconds(4)
        while ([NaruFixtureMenus]::IsWindowVisible($handle) -and [DateTime]::UtcNow -lt $closeBy) { Start-Sleep -Milliseconds 80 }
        [IO.File]::WriteAllText($OutputPath,$(if ([NaruFixtureMenus]::IsWindowVisible($handle)) { 'Download dialog remained open' } else { 'invoked' }))
        exit 0
      }
      if ($Action -eq 'ImportLoginCsvFixture') {
        if (![NaruFixtureMenus]::SelectLoginFixture($handle,$archive)) { continue }
        [IO.File]::WriteAllText($OutputPath,'invoked')
        exit 0
      }
      if ($Action -eq 'RestoreVaultFixture') {
        if ([NaruFixtureMenus]::RestoreFixtureStep($handle,$restoreStep,$archive)) {
          $restoreStep++
          if ($restoreStep -eq 3) { [IO.File]::WriteAllText($OutputPath,'invoked'); exit 0 }
        }
        continue
      }
      if ($totpFixture) {
        if (![NaruFixtureMenus]::SubmitTotpFixture($handle,$Action)) { continue }
        [IO.File]::WriteAllText($OutputPath,'invoked')
        exit 0
      }
      if ($Action -in @('CancelVaultExport','CancelVaultRestore')) {
        $title = if ($Action -eq 'CancelVaultExport') { '나루 Vault 백업 저장' } else { '나루 Vault 백업 열기' }
        if ([NaruFixtureMenus]::Dialog($handle,$title,$false) -ne 'invoked') { continue }
        [IO.File]::WriteAllText($OutputPath,'invoked')
        exit 0
      }
      if ($Action -eq 'CancelFolderPicker') {
        if (![NaruFixtureMenus]::CancelFilePicker($handle)) { continue }
        [IO.File]::WriteAllText($OutputPath,'invoked')
        exit 0
      }
      if ($Action -in @('PdfFeedback','ArchiveFeedback')) {
        $window = $element::FromHandle($handle)
        $expectedTitle = if ($Action -eq 'ArchiveFeedback') { '오프라인 웹페이지 저장 실패' } else { 'PDF 저장 실패' }
        if ($window.Current.Name -ne $expectedTitle) { continue }
        $texts = New-Object System.Windows.Automation.PropertyCondition($element::ControlTypeProperty,[System.Windows.Automation.ControlType]::Text)
        $feedback = @($window.FindAll($scope::Subtree,$texts) | ForEach-Object { $_.Current.Name }) -join ' '
        [IO.File]::WriteAllText($OutputPath,$feedback)
        exit 0
      }
      if ($Action -eq 'FindBar') {
        $window = $element::FromHandle($handle)
        $editType = New-Object System.Windows.Automation.PropertyCondition($element::ControlTypeProperty,[System.Windows.Automation.ControlType]::Edit)
        $field = @($window.FindAll($scope::Subtree,$editType)) | Where-Object {
          $_.Current.Name -in @('찾기','Find','Find in page')
        } | Select-Object -First 1
        if (!$field) { continue }
        $group = [System.Windows.Automation.TreeWalker]::ControlViewWalker.GetParent($field)
        $buttonType = New-Object System.Windows.Automation.PropertyCondition($element::ControlTypeProperty,[System.Windows.Automation.ControlType]::Button)
        $buttons = @($group.FindAll($scope::Subtree,$buttonType) | ForEach-Object { $_.Current.Name })
        if (($buttons -contains '이전' -or $buttons -contains 'Previous') -and ($buttons -contains '다음' -or $buttons -contains 'Next')) {
          [IO.File]::WriteAllText($OutputPath,'native find bar')
          exit 0
        }
        continue
      }
      if ($Action -in @('PdfSave','CancelPdf','PngSave','CancelPng','ArchiveSave','CancelArchive')) {
        $dir = Get-Item -LiteralPath ([IO.Path]::GetDirectoryName($OutputPath))
        if ($dir.Name -notlike 'cef-beta-surfaces-*' -or ($dir.Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw 'Unexpected fixture folder' }
        $title = if ($Action -in @('ArchiveSave','CancelArchive')) { '오프라인 웹페이지로 저장' }
        elseif ($Action -in @('PngSave','CancelPng')) { 'PNG로 저장' } else { 'PDF로 저장' }
        $result = [NaruFixtureMenus]::Dialog($handle,$title,($Action -in @('PngSave','PdfSave','ArchiveSave')))
        if ($result -eq 'invoked') {
          $closeBy = [DateTime]::UtcNow.AddSeconds(4)
          while ([NaruFixtureMenus]::IsWindowVisible($handle) -and [DateTime]::UtcNow -lt $closeBy) { Start-Sleep -Milliseconds 80 }
          $closed = ![NaruFixtureMenus]::IsWindowVisible($handle)
          [IO.File]::WriteAllText($OutputPath,$(if ($closed) { 'invoked' } else { 'Fixture Save dialog remained open' }))
          exit 0
        }
        if ($result) { $observed[[string]$handle] = $result }
        continue
      }
      $window = $element::FromHandle($handle)
      $controls = @($window.FindAll($scope::Subtree, $menuType))
      $observed[[string]$handle] = @($controls | ForEach-Object { $_.Current.Name }) -join '|'
      $item = $controls | Where-Object { $names -contains $_.Current.Name -and $_.Current.IsEnabled } | Select-Object -First 1
      if ($Action -eq 'PrintMenu') {
        $items = @($controls | Where-Object { $_.Current.IsEnabled -and $_.Current.Name -match '^(?:페이지 인쇄|인쇄|Print(?: page)?)(?:\(P\))?(?:\.{3}|…)?(?:\s+Ctrl\+P)?$' })
        if (!$items.Count) { continue }
        if ($items.Count -ne 1) { [IO.File]::WriteAllText($OutputPath, "Duplicate print commands: $($items.Count)"); exit 4 }
        $item = $items[0]
        $label = $item.Current.Name
        $item.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke()
        [IO.File]::WriteAllText($OutputPath, "invoked $label")
        exit 0
      }
      if ($Action -eq 'TranslationMenu') {
        $eligible = @($controls | Where-Object { $_.Current.IsEnabled -and $_.Current.Name -match '번역|Translate' })
        if (!$eligible.Count -and !($controls | Where-Object { $_.Current.Name -eq '분할 보기 열기' })) { continue }
        $label = if ($eligible.Count) { $eligible[0].Current.Name } else { $null }
        $answer = @{ count = $eligible.Count; label = $label }
        [IO.File]::WriteAllText($OutputPath,($answer | ConvertTo-Json -Compress))
        exit 0
      }
      if (!$item) { continue }
      if ($Action -eq 'UninstallPwa') {
        $fixtureText = $window.FindAll($scope::Subtree, [System.Windows.Automation.Condition]::TrueCondition) | Where-Object { $_.Current.Name -like '*Naru fixture app*' } | Select-Object -First 1
        if (!$fixtureText) { continue }
      }
      if ($Action -eq 'PwaDialog') {
        [IO.File]::WriteAllText($OutputPath,'found')
        exit 0
      }
      $pattern = $item.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern)
      $pattern.Invoke()
      [IO.File]::WriteAllText($OutputPath,'invoked')
      exit 0
    } catch [System.Windows.Automation.ElementNotAvailableException] { continue }
  }
  Start-Sleep -Milliseconds 150
}
if ($Action -eq 'RestoreVaultFixture') { [IO.File]::WriteAllText($OutputPath,"Restore fixture stopped at step $restoreStep"); exit 4 }
if ($totpFixture) { [IO.File]::WriteAllText($OutputPath,'TOTP fixture dialog unavailable'); exit 4 }
[IO.File]::WriteAllText($OutputPath,('Native menu items in fixture windows ' + ($observed | ConvertTo-Json -Compress)))
exit 4
