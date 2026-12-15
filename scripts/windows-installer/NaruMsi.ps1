# Shared helpers for building and inspecting the per-user Naru Browser MSI.
# Talks to the Windows Installer engine (msi.dll) directly through its Unicode API, so no WiX,
# msitools or other downloaded tooling is needed. Developer-side only; end users run msiexec.
$ErrorActionPreference = 'Stop'

# Fixed for the product's lifetime: every beta and stable build shares it so they upgrade each other.
$script:NaruUpgradeCode = '{6F19719F-BEF4-4D2A-B16B-EEE0B12D0A11}'
$script:NaruInstallFolderName = 'NaruBrowser'
# Stable per-user profile, outside the install folder; the installer never creates, owns or removes it.
$script:NaruProfileArgument = '"--profile=[LocalAppDataFolder]NaruBrowser\Profile"'
# MSI-only payload on top of the beta ZIP's required files: the shell handoff of the Default Apps registration.
$script:NaruMsiRequiredFiles = @('naru-open.exe')

# Windows Default Apps registration (per-user, HKCU). Naru only offers itself as a candidate: it writes its own
# client key, Capabilities, ProgIDs and one RegisteredApplications value, and never writes UserChoice, the
# shared .htm/.html/.pdf/.mht/.mhtml/http/https keys or any policy. The user picks Naru in Settings > Apps > Default apps.
$script:NaruRegisteredAppName = 'NaruBrowser'
$script:NaruClientKey = 'Software\Clients\StartMenuInternet\NaruBrowser'
$script:NaruCapabilitiesKey = "$script:NaruClientKey\Capabilities"
$script:NaruUrlProgId = 'NaruBrowser.URL'
$script:NaruHtmlProgId = 'NaruBrowser.HTML'
$script:NaruPdfProgId = 'NaruBrowser.PDF'
$script:NaruWebArchiveProgId = 'NaruBrowser.WebArchive'
# Keys that belong to Naru alone, so uninstall may delete them as a whole.
$script:NaruOwnedRegistryKeys = @('Software\NaruBrowser\Installer', $script:NaruClientKey,
    "Software\Classes\$script:NaruUrlProgId", "Software\Classes\$script:NaruHtmlProgId", "Software\Classes\$script:NaruPdfProgId", "Software\Classes\$script:NaruWebArchiveProgId")

if (!('NaruMsiDatabase' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

public sealed class NaruMsiStreamFile {
    public readonly string Path;
    public NaruMsiStreamFile(string path) { Path = path; }
}

public sealed class NaruMsiResult {
    public string[] Columns;
    public List<object[]> Rows = new List<object[]>();
}

public sealed class NaruMsiDatabase : IDisposable {
    const uint MoreData = 234, NoMoreItems = 259;
    uint handle;

    [StructLayout(LayoutKind.Sequential)]
    struct FileHashInfo {
        public uint Size;
        public int Part1, Part2, Part3, Part4;
    }

    [DllImport("msi.dll", CharSet = CharSet.Unicode, ExactSpelling = true)] static extern uint MsiOpenDatabaseW(string path, IntPtr persist, out uint db);
    [DllImport("msi.dll", CharSet = CharSet.Unicode, ExactSpelling = true)] static extern uint MsiDatabaseOpenViewW(uint db, string query, out uint view);
    [DllImport("msi.dll", CharSet = CharSet.Unicode, ExactSpelling = true)] static extern uint MsiDatabaseImportW(uint db, string folder, string file);
    [DllImport("msi.dll", ExactSpelling = true)] static extern uint MsiDatabaseCommit(uint db);
    [DllImport("msi.dll", ExactSpelling = true)] static extern uint MsiViewExecute(uint view, uint record);
    [DllImport("msi.dll", ExactSpelling = true)] static extern uint MsiViewFetch(uint view, out uint record);
    [DllImport("msi.dll", ExactSpelling = true)] static extern uint MsiViewGetColumnInfo(uint view, int kind, out uint record);
    [DllImport("msi.dll", ExactSpelling = true)] static extern uint MsiViewClose(uint view);
    [DllImport("msi.dll", ExactSpelling = true)] static extern uint MsiCloseHandle(uint handle);
    [DllImport("msi.dll", ExactSpelling = true)] static extern uint MsiCreateRecord(uint fields);
    [DllImport("msi.dll", ExactSpelling = true)] static extern uint MsiRecordGetFieldCount(uint record);
    [DllImport("msi.dll", ExactSpelling = true)] static extern int MsiRecordIsNull(uint record, uint field);
    [DllImport("msi.dll", ExactSpelling = true)] static extern int MsiRecordGetInteger(uint record, uint field);
    [DllImport("msi.dll", ExactSpelling = true)] static extern uint MsiRecordDataSize(uint record, uint field);
    [DllImport("msi.dll", ExactSpelling = true)] static extern uint MsiRecordSetInteger(uint record, uint field, int value);
    [DllImport("msi.dll", CharSet = CharSet.Unicode, ExactSpelling = true)] static extern uint MsiRecordSetStringW(uint record, uint field, string value);
    [DllImport("msi.dll", CharSet = CharSet.Unicode, ExactSpelling = true)] static extern uint MsiRecordSetStreamW(uint record, uint field, string path);
    [DllImport("msi.dll", CharSet = CharSet.Unicode, ExactSpelling = true)] static extern uint MsiRecordGetStringW(uint record, uint field, StringBuilder value, ref uint length);
    [DllImport("msi.dll", ExactSpelling = true)] static extern uint MsiGetLastErrorRecord();
    [DllImport("msi.dll", CharSet = CharSet.Unicode, ExactSpelling = true)] static extern uint MsiFormatRecordW(uint install, uint record, StringBuilder value, ref uint length);
    [DllImport("msi.dll", CharSet = CharSet.Unicode, ExactSpelling = true)] static extern uint MsiGetSummaryInformationW(uint db, string path, uint updateCount, out uint summary);
    [DllImport("msi.dll", CharSet = CharSet.Unicode, ExactSpelling = true)] static extern uint MsiSummaryInfoSetPropertyW(uint summary, uint property, uint type, int value, ref long time, string text);
    [DllImport("msi.dll", CharSet = CharSet.Unicode, ExactSpelling = true)] static extern uint MsiSummaryInfoGetPropertyW(uint summary, uint property, out uint type, out int value, ref long time, StringBuilder text, ref uint length);
    [DllImport("msi.dll", ExactSpelling = true)] static extern uint MsiSummaryInfoPersist(uint summary);
    [DllImport("msi.dll", CharSet = CharSet.Unicode, ExactSpelling = true)] static extern uint MsiGetFileVersionW(string path, StringBuilder version, ref uint versionLength, StringBuilder language, ref uint languageLength);
    [DllImport("msi.dll", CharSet = CharSet.Unicode, ExactSpelling = true)] static extern uint MsiGetFileHashW(string path, uint options, ref FileHashInfo hash);

    NaruMsiDatabase(uint h) { handle = h; }
    public static NaruMsiDatabase Create(string path) { return Open(path, 3); }
    public static NaruMsiDatabase OpenReadOnly(string path) { return Open(path, 0); }
    public static NaruMsiDatabase OpenTransacted(string path) { return Open(path, 1); }
    static NaruMsiDatabase Open(string path, int mode) {
        uint h;
        Check(MsiOpenDatabaseW(path, new IntPtr(mode), out h), "MsiOpenDatabase");
        return new NaruMsiDatabase(h);
    }

    static string LastError() {
        uint record = MsiGetLastErrorRecord();
        if (record == 0) { return ""; }
        try {
            uint length = 1024;
            StringBuilder text = new StringBuilder((int)length);
            return MsiFormatRecordW(0, record, text, ref length) == 0 ? " [" + text.ToString() + "]" : "";
        } finally { MsiCloseHandle(record); }
    }

    static void Check(uint code, string what) {
        if (code != 0) { throw new InvalidOperationException(what + " failed with Windows Installer error " + code + LastError()); }
    }

    static object Unwrap(object value) {
        if (value != null && value.GetType().FullName == "System.Management.Automation.PSObject") {
            value = value.GetType().GetProperty("BaseObject").GetValue(value, null);
        }
        return value;
    }

    static string GetString(uint record, uint field) {
        uint length = 256;
        StringBuilder text = new StringBuilder((int)length);
        uint code = MsiRecordGetStringW(record, field, text, ref length);
        if (code == MoreData) {
            length++;
            text = new StringBuilder((int)length);
            code = MsiRecordGetStringW(record, field, text, ref length);
        }
        Check(code, "MsiRecordGetString");
        return text.ToString();
    }

    static uint MakeRecord(object[] values) {
        uint record = MsiCreateRecord((uint)values.Length);
        if (record == 0) { throw new InvalidOperationException("MsiCreateRecord failed."); }
        try {
            for (int i = 0; i < values.Length; i++) {
                object value = Unwrap(values[i]);
                uint field = (uint)(i + 1);
                if (value == null) { continue; }
                NaruMsiStreamFile stream = value as NaruMsiStreamFile;
                string text = value as string;
                if (stream != null) { Check(MsiRecordSetStreamW(record, field, stream.Path), "MsiRecordSetStream"); }
                else if (text != null) { Check(MsiRecordSetStringW(record, field, text), "MsiRecordSetString"); }
                else if (value is int || value is short || value is long || value is byte) {
                    Check(MsiRecordSetInteger(record, field, checked((int)Convert.ToInt64(value))), "MsiRecordSetInteger");
                } else { throw new ArgumentException("Unsupported MSI field value type: " + value.GetType().FullName); }
            }
            return record;
        } catch { MsiCloseHandle(record); throw; }
    }

    public void Execute(string sql, object[] values) {
        uint view;
        Check(MsiDatabaseOpenViewW(handle, sql, out view), "MsiDatabaseOpenView (" + sql + ")");
        try {
            uint record = values == null || values.Length == 0 ? 0 : MakeRecord(values);
            try { Check(MsiViewExecute(view, record), "MsiViewExecute (" + sql + ")"); }
            finally { if (record != 0) { MsiCloseHandle(record); } }
        } finally { MsiViewClose(view); MsiCloseHandle(view); }
    }

    // Integer columns return int, string columns string, binary columns their byte size (long); NULL is null.
    public NaruMsiResult Query(string sql) {
        NaruMsiResult result = new NaruMsiResult();
        uint view;
        Check(MsiDatabaseOpenViewW(handle, sql, out view), "MsiDatabaseOpenView (" + sql + ")");
        try {
            Check(MsiViewExecute(view, 0), "MsiViewExecute (" + sql + ")");
            uint names, types;
            Check(MsiViewGetColumnInfo(view, 0, out names), "MsiViewGetColumnInfo");
            Check(MsiViewGetColumnInfo(view, 1, out types), "MsiViewGetColumnInfo");
            string[] kinds;
            try {
                uint count = MsiRecordGetFieldCount(names);
                result.Columns = new string[count];
                kinds = new string[count];
                for (uint i = 1; i <= count; i++) {
                    result.Columns[i - 1] = GetString(names, i);
                    kinds[i - 1] = GetString(types, i).ToLowerInvariant();
                }
            } finally { MsiCloseHandle(names); MsiCloseHandle(types); }
            while (true) {
                uint record;
                uint code = MsiViewFetch(view, out record);
                if (code == NoMoreItems) { break; }
                Check(code, "MsiViewFetch");
                try {
                    object[] row = new object[kinds.Length];
                    for (uint i = 1; i <= kinds.Length; i++) {
                        if (MsiRecordIsNull(record, i) != 0) { continue; }
                        char kind = kinds[i - 1][0];
                        if (kind == 'i' || kind == 'j') { row[i - 1] = MsiRecordGetInteger(record, i); }
                        else if (kind == 'v' || kind == 'o') { row[i - 1] = (long)MsiRecordDataSize(record, i); }
                        else { row[i - 1] = GetString(record, i); }
                    }
                    result.Rows.Add(row);
                } finally { MsiCloseHandle(record); }
            }
        } finally { MsiViewClose(view); MsiCloseHandle(view); }
        return result;
    }

    public void Import(string folder, string file) { Check(MsiDatabaseImportW(handle, folder, file), "MsiDatabaseImport (" + file + ")"); }

    // Pairs of (property id, value). Strings become VT_LPSTR, DateTime VT_FILETIME, integers VT_I2 for the
    // code page (1) and VT_I4 otherwise.
    public void WriteSummary(object[] pairs) {
        uint summary;
        Check(MsiGetSummaryInformationW(handle, null, (uint)(pairs.Length / 2 + 1), out summary), "MsiGetSummaryInformation");
        try {
            for (int i = 0; i + 1 < pairs.Length; i += 2) {
                uint id = Convert.ToUInt32(Unwrap(pairs[i]));
                object value = Unwrap(pairs[i + 1]);
                long time = 0;
                if (value is string) { Check(MsiSummaryInfoSetPropertyW(summary, id, 30, 0, ref time, (string)value), "MsiSummaryInfoSetProperty " + id); }
                else if (value is DateTime) {
                    time = ((DateTime)value).ToFileTimeUtc();
                    Check(MsiSummaryInfoSetPropertyW(summary, id, 64, 0, ref time, null), "MsiSummaryInfoSetProperty " + id);
                } else { Check(MsiSummaryInfoSetPropertyW(summary, id, id == 1 ? 2u : 3u, Convert.ToInt32(value), ref time, null), "MsiSummaryInfoSetProperty " + id); }
            }
            Check(MsiSummaryInfoPersist(summary), "MsiSummaryInfoPersist");
        } finally { MsiCloseHandle(summary); }
    }

    public object ReadSummary(uint id) {
        uint summary;
        Check(MsiGetSummaryInformationW(handle, null, 0, out summary), "MsiGetSummaryInformation");
        try {
            uint type; int value; long time = 0; uint length = 512;
            StringBuilder text = new StringBuilder((int)length);
            Check(MsiSummaryInfoGetPropertyW(summary, id, out type, out value, ref time, text, ref length), "MsiSummaryInfoGetProperty " + id);
            if (type == 30) { return text.ToString(); }
            if (type == 2 || type == 3) { return value; }
            if (type == 64) { return DateTime.FromFileTimeUtc(time); }
            return null;
        } finally { MsiCloseHandle(summary); }
    }

    public void Commit() { Check(MsiDatabaseCommit(handle), "MsiDatabaseCommit"); }

    public void Dispose() {
        if (handle != 0) { MsiCloseHandle(handle); handle = 0; }
    }

    // Returns { version, language } for a PE file with a version resource, or null.
    public static string[] GetFileVersion(string path) {
        uint versionLength = 64, languageLength = 64;
        StringBuilder version = new StringBuilder(64), language = new StringBuilder(64);
        uint code = MsiGetFileVersionW(path, version, ref versionLength, language, ref languageLength);
        if (code != 0 || version.Length == 0) { return null; }
        return new string[] { version.ToString(), language.ToString() };
    }

    public static int[] GetFileHash(string path) {
        FileHashInfo hash = new FileHashInfo { Size = (uint)Marshal.SizeOf(typeof(FileHashInfo)) };
        Check(MsiGetFileHashW(path, 0, ref hash), "MsiGetFileHash (" + path + ")");
        return new int[] { hash.Part1, hash.Part2, hash.Part3, hash.Part4 };
    }
}
'@
}

# Table definitions in Windows Installer schema notation: name:type, a trailing * marks primary-key
# columns. Lowercase types are NOT NULL; s/S string, l/L localizable string, i/I integer, v/V stream.
$script:NaruMsiSchema = [ordered]@{
    Property                = 'Property:s72*', 'Value:l0'
    Directory               = 'Directory:s72*', 'Directory_Parent:S72', 'DefaultDir:l255'
    Component               = 'Component:s72*', 'ComponentId:S38', 'Directory_:s72', 'Attributes:i2', 'Condition:S255', 'KeyPath:S72'
    Feature                 = 'Feature:s38*', 'Feature_Parent:S38', 'Title:L64', 'Description:L255', 'Display:I2', 'Level:i2', 'Directory_:S72', 'Attributes:i2'
    AppSearch               = 'Property:s72*', 'Signature_:s72*'
    Signature               = 'Signature:s72*', 'FileName:l255', 'MinVersion:S20', 'MaxVersion:S20', 'MinSize:I4', 'MaxSize:I4', 'MinDate:I4', 'MaxDate:I4', 'Languages:S255'
    CompLocator             = 'Signature_:s72*', 'ComponentId:s38', 'Type:I2'
    FeatureComponents       = 'Feature_:s38*', 'Component_:s72*'
    File                    = 'File:s72*', 'Component_:s72', 'FileName:l255', 'FileSize:i4', 'Version:S72', 'Language:S20', 'Attributes:I2', 'Sequence:i4'
    MsiFileHash             = 'File_:s72*', 'Options:i2', 'HashPart1:i4', 'HashPart2:i4', 'HashPart3:i4', 'HashPart4:i4'
    Media                   = 'DiskId:i2*', 'LastSequence:i4', 'DiskPrompt:L64', 'Cabinet:S255', 'VolumeLabel:S32', 'Source:S72'
    Registry                = 'Registry:s72*', 'Root:i2', 'Key:l255', 'Name:L255', 'Value:L0', 'Component_:s72'
    RemoveFile              = 'FileKey:s72*', 'Component_:s72', 'FileName:L255', 'DirProperty:s72', 'InstallMode:i2'
    Shortcut                = 'Shortcut:s72*', 'Directory_:s72', 'Name:l128', 'Component_:s72', 'Target:s72', 'Arguments:S255', 'Description:L255', 'Hotkey:I2', 'Icon_:S72', 'IconIndex:I2', 'ShowCmd:I2', 'WkDir:S72'
    Icon                    = 'Name:s72*', 'Data:v0'
    Upgrade                 = 'UpgradeCode:s38*', 'VersionMin:S20*', 'VersionMax:S20*', 'Language:S255*', 'Attributes:i4*', 'Remove:S255', 'ActionProperty:s72'
    LaunchCondition         = 'Condition:s255*', 'Description:l255'
    InstallExecuteSequence  = 'Action:s72*', 'Condition:S255', 'Sequence:I2'
    InstallUISequence       = 'Action:s72*', 'Condition:S255', 'Sequence:I2'
    AdminExecuteSequence    = 'Action:s72*', 'Condition:S255', 'Sequence:I2'
    AdminUISequence         = 'Action:s72*', 'Condition:S255', 'Sequence:I2'
}

function New-NaruMsiTable([NaruMsiDatabase]$Database, [string]$Table) {
    $columns = foreach ($spec in $script:NaruMsiSchema[$Table]) {
        $name, $type = $spec.TrimEnd('*').Split(':')
        $width = [int]$type.Substring(1)
        $sql = switch -CaseSensitive ($type[0]) {
            { $_ -in 's', 'S', 'l', 'L' } { if ($width -eq 0) { 'LONGCHAR' } else { "CHAR($width)" } }
            { $_ -in 'i', 'I' } { if ($width -eq 2) { 'SHORT' } else { 'LONG' } }
            { $_ -in 'v', 'V' } { 'OBJECT' }
            default { throw "Unknown MSI column type: $type" }
        }
        if ([char]::IsLower($type[0])) { $sql += ' NOT NULL' }
        if ($type[0] -in 'l', 'L') { $sql += ' LOCALIZABLE' }
        "``$name`` $sql"
    }
    $keys = foreach ($spec in $script:NaruMsiSchema[$Table]) { if ($spec.EndsWith('*')) { '`' + $spec.Split(':')[0] + '`' } }
    $Database.Execute("CREATE TABLE ``$Table`` ($($columns -join ', ') PRIMARY KEY $($keys -join ', '))", $null)
}

function Add-NaruMsiRow([NaruMsiDatabase]$Database, [string]$Table, [object[]]$Values) {
    $names = @($script:NaruMsiSchema[$Table] | ForEach-Object { '`' + $_.TrimEnd('*').Split(':')[0] + '`' })
    if ($Values.Count -ne $names.Count) { throw "Table $Table expects $($names.Count) values." }
    $marks = (@('?') * $names.Count) -join ','
    $Database.Execute("INSERT INTO ``$Table`` ($($names -join ',')) VALUES ($marks)", $Values)
}

function Get-NaruMsiRows([NaruMsiDatabase]$Database, [string]$Sql) {
    $result = $Database.Query($Sql)
    foreach ($row in $result.Rows) {
        $item = [ordered]@{}
        for ($i = 0; $i -lt $result.Columns.Count; $i++) { $item[$result.Columns[$i]] = $row[$i] }
        [pscustomobject]$item
    }
}

# The single mapping from a release version to the three-field MSI ProductVersion.
#   MAJOR.MINOR.PATCH[-(alpha|beta|rc)[.N]] -> MAJOR.MINOR.(PATCH*1000 + stage)
#   stage: alpha 100+N, beta 400+N, rc 700+N (N 0..298), stable 999
# so prereleases sort below the stable release of the same base, and every base above the previous one.
function ConvertTo-NaruMsiVersion([string]$Version) {
    if ($Version -cnotmatch '^(0|[1-9][0-9]{0,2})\.(0|[1-9][0-9]{0,2})\.(0|[1-9][0-9]?)(?:-(alpha|beta|rc)(?:\.(0|[1-9][0-9]{0,2}))?)?$') {
        throw "Unsupported release version '$Version'. Use MAJOR.MINOR.PATCH or MAJOR.MINOR.PATCH-alpha|beta|rc[.N]."
    }
    $major = [int]$Matches[1]; $minor = [int]$Matches[2]; $patch = [int]$Matches[3]
    $stage = $Matches[4]
    $number = if ($Matches[5]) { [int]$Matches[5] } else { 0 }
    if ($major -gt 255 -or $minor -gt 255 -or $patch -gt 64) { throw "Release version '$Version' exceeds the MSI range (255.255.64)." }
    if ($stage -and $number -gt 298) { throw "The prerelease number in release version '$Version' must be 298 or less." }
    $offset = switch ($stage) { 'alpha' { 100 + $number } 'beta' { 400 + $number } 'rc' { 700 + $number } default { 999 } }
    [pscustomobject]@{
        Release        = $Version
        ProductVersion = "$major.$minor.$($patch * 1000 + $offset)"
        Channel        = if ($stage) { 'beta' } else { 'stable' }
    }
}

# RFC 4122 name-based (SHA-1, version 5) GUID, so a component keeps its GUID across builds.
function Get-NaruStableGuid([string]$Name, [string]$Namespace = $script:NaruUpgradeCode) {
    $ns = ([guid]$Namespace).ToByteArray()
    [Array]::Reverse($ns, 0, 4); [Array]::Reverse($ns, 4, 2); [Array]::Reverse($ns, 6, 2)
    $sha = [Security.Cryptography.SHA1]::Create()
    try { $hash = $sha.ComputeHash([byte[]]($ns + [Text.Encoding]::UTF8.GetBytes($Name))) } finally { $sha.Dispose() }
    $bytes = [byte[]]$hash[0..15]
    $bytes[6] = ($bytes[6] -band 0x0F) -bor 0x50
    $bytes[8] = ($bytes[8] -band 0x3F) -bor 0x80
    [Array]::Reverse($bytes, 0, 4); [Array]::Reverse($bytes, 4, 2); [Array]::Reverse($bytes, 6, 2)
    return ([guid]::new($bytes)).ToString('B').ToUpperInvariant()
}

function Get-NaruKeyHash([string]$Text) {
    $sha = [Security.Cryptography.SHA256]::Create()
    try { $hash = $sha.ComputeHash([Text.Encoding]::UTF8.GetBytes($Text.ToLowerInvariant())) } finally { $sha.Dispose() }
    return (-join ($hash[0..15] | ForEach-Object { $_.ToString('x2') }))
}
