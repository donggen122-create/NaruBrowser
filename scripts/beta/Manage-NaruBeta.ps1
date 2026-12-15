[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidateSet('Install', 'Update', 'Recover', 'Start', 'Cli', 'Mcp', 'McpConfig')][string]$Action,
    [string]$Package,
    [string]$InstallRoot,
    [string]$ExpectedSha256,
    [string]$Generation,
    [AllowEmptyCollection()][AllowEmptyString()][string[]]$CliArgs
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'BetaPackage.ps1')

function Assert-BetaStopped([string]$Root) {
    $prefix = $Root.TrimEnd('\') + '\'
    foreach ($process in Get-Process -Name 'naru-cef', 'naru-browser-mcp', 'naru-pdf-text', 'naru-cli' -ErrorAction SilentlyContinue) {
        $processPath = $process.Path
        if ($processPath -and $processPath.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)) {
            throw "Close Naru Beta and its helpers before changing versions (PID $($process.Id))."
        }
        if (!$processPath -and $process.SessionId -eq [Diagnostics.Process]::GetCurrentProcess().SessionId) {
            try { if ($process.HasExited) { continue } } catch { }
            throw "Could not verify the executable location of $($process.ProcessName) (PID $($process.Id))."
        }
    }
}

function Get-BetaGeneration([string]$Versions, [string]$Id) {
    if ($Id -cnotmatch '^[0-9a-f]{32}$') { throw 'Invalid installed generation ID.' }
    $folder = Get-LocalBetaPath (Join-Path $Versions $Id)
    if (!(Test-Path -LiteralPath $folder -PathType Container)) {
        throw "An installed version is missing: $Id"
    }
    return $folder
}

function Join-BetaCliArguments([string[]]$Arguments) {
    $quoted = foreach ($argument in $Arguments) {
        $argument = [string]$argument
        if ($argument.Contains([char]0)) { throw 'CLI arguments cannot contain a NUL character.' }
        # Windows doubles backslashes before a literal quote or the closing delimiter.
        '"' + ($argument -replace '(\\*)"', '$1$1\"' -replace '(\\+)\z', '$1$1') + '"'
    }
    return $quoted -join ' '
}

function Start-BetaMcp([string]$Exe, [string]$App, [string]$Profile) {
    if (!('NaruBetaMcpProcess' -as [type])) {
        Add-Type @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text;
using Microsoft.Win32.SafeHandles;

public sealed class NaruBetaMcpProcess : IDisposable {
    private readonly SafeFileHandle job;
    private readonly SafeFileHandle process;

    private NaruBetaMcpProcess(SafeFileHandle job, IntPtr process) {
        this.job = job;
        this.process = new SafeFileHandle(process, true);
    }

    public void Dispose() {
        job.Dispose();
        process.Dispose();
    }

    public bool Wait(int milliseconds) {
        uint result = WaitForSingleObject(process, milliseconds);
        if (result == 0) return true;
        if (result == 258) return false;
        throw new Win32Exception();
    }

    public int ExitCode {
        get {
            int code;
            if (!GetExitCodeProcess(process, out code)) throw new Win32Exception();
            return code;
        }
    }

    public static NaruBetaMcpProcess Start(string exe, string arguments, string app) {
        SafeFileHandle job = CreateJobObjectW(IntPtr.Zero, null);
        if (job.IsInvalid) throw new Win32Exception();
        var stdio = new IntPtr[3];
        IntPtr attributes = IntPtr.Zero;
        GCHandle jobList = default(GCHandle), handleList = default(GCHandle);
        bool initialized = false;
        bool started = false;
        try {
            var limits = new JobLimits();
            limits.Basic.LimitFlags = 0x2000; // JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            if (!SetInformationJobObject(job, 9, ref limits, Marshal.SizeOf(typeof(JobLimits)))) throw new Win32Exception();

            IntPtr self = GetCurrentProcess();
            for (int i = 0; i < stdio.Length; i++) {
                IntPtr handle = GetStdHandle(-10 - i); // stdin, stdout, stderr
                if (!DuplicateHandle(self, handle, self, out stdio[i], 0, true, 2)) throw new Win32Exception();
            }

            // Apply the job during creation, even if the launcher is killed before CreateProcess returns.
            IntPtr size = IntPtr.Zero;
            InitializeProcThreadAttributeList(IntPtr.Zero, 2, 0, ref size);
            attributes = Marshal.AllocHGlobal(size);
            if (!InitializeProcThreadAttributeList(attributes, 2, 0, ref size)) throw new Win32Exception();
            initialized = true;
            jobList = GCHandle.Alloc(new[] { job.DangerousGetHandle() }, GCHandleType.Pinned);
            handleList = GCHandle.Alloc(stdio, GCHandleType.Pinned);
            const int PROC_THREAD_ATTRIBUTE_JOB_LIST = 0x2000D;
            const int PROC_THREAD_ATTRIBUTE_HANDLE_LIST = 0x20002;
            if (!UpdateProcThreadAttribute(attributes, 0, (IntPtr)PROC_THREAD_ATTRIBUTE_JOB_LIST, jobList.AddrOfPinnedObject(), (IntPtr)IntPtr.Size, IntPtr.Zero, IntPtr.Zero) ||
                !UpdateProcThreadAttribute(attributes, 0, (IntPtr)PROC_THREAD_ATTRIBUTE_HANDLE_LIST, handleList.AddrOfPinnedObject(), (IntPtr)(IntPtr.Size * stdio.Length), IntPtr.Zero, IntPtr.Zero)) throw new Win32Exception();

            var startup = new StartupInfoEx();
            startup.Size = Marshal.SizeOf(typeof(StartupInfoEx));
            startup.Flags = 0x100; // STARTF_USESTDHANDLES
            startup.Stdin = stdio[0];
            startup.Stdout = stdio[1];
            startup.Stderr = stdio[2];
            startup.Attributes = attributes;
            ProcessInformation child;
            var commandLine = new StringBuilder("\"" + exe + "\" " + arguments);
            const uint EXTENDED_STARTUPINFO_PRESENT = 0x80000;
            if (!CreateProcessW(exe, commandLine, IntPtr.Zero, IntPtr.Zero, true, EXTENDED_STARTUPINFO_PRESENT, IntPtr.Zero, app, ref startup, out child)) throw new Win32Exception();
            CloseHandle(child.Thread);
            var result = new NaruBetaMcpProcess(job, child.Process);
            started = true;
            return result;
        } finally {
            if (initialized) DeleteProcThreadAttributeList(attributes);
            Marshal.FreeHGlobal(attributes);
            if (jobList.IsAllocated) jobList.Free();
            if (handleList.IsAllocated) handleList.Free();
            foreach (IntPtr handle in stdio) if (handle != IntPtr.Zero) CloseHandle(handle);
            if (!started) job.Dispose();
        }
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct BasicJobLimits {
        public long PerProcessTime, PerJobTime;
        public uint LimitFlags;
        public UIntPtr MinimumWorkingSet, MaximumWorkingSet;
        public uint ActiveProcessLimit;
        public UIntPtr Affinity;
        public uint PriorityClass, SchedulingClass;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct JobLimits {
        public BasicJobLimits Basic;
        public ulong ReadOperations, WriteOperations, OtherOperations, ReadBytes, WriteBytes, OtherBytes;
        public UIntPtr ProcessMemory, JobMemory, PeakProcessMemory, PeakJobMemory;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct StartupInfoEx {
        public int Size;
        public IntPtr Reserved, Desktop, Title;
        public int X, Y, Width, Height, CharsX, CharsY, FillAttribute, Flags;
        public short ShowWindow, ReservedSize;
        public IntPtr ReservedBytes, Stdin, Stdout, Stderr, Attributes;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct ProcessInformation {
        public IntPtr Process, Thread;
        public int ProcessId, ThreadId;
    }

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, ExactSpelling = true, SetLastError = true)]
    private static extern SafeFileHandle CreateJobObjectW(IntPtr security, string name);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool SetInformationJobObject(SafeFileHandle job, int infoClass, ref JobLimits limits, int size);
    [DllImport("kernel32.dll")]
    private static extern IntPtr GetCurrentProcess();
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern IntPtr GetStdHandle(int standardHandle);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool DuplicateHandle(IntPtr sourceProcess, IntPtr source, IntPtr targetProcess, out IntPtr target, uint access, bool inherit, uint options);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool InitializeProcThreadAttributeList(IntPtr attributes, int count, int flags, ref IntPtr size);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool UpdateProcThreadAttribute(IntPtr attributes, int flags, IntPtr attribute, IntPtr value, IntPtr size, IntPtr previous, IntPtr returnedSize);
    [DllImport("kernel32.dll")]
    private static extern void DeleteProcThreadAttributeList(IntPtr attributes);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, ExactSpelling = true, SetLastError = true)]
    private static extern bool CreateProcessW(string exe, StringBuilder command, IntPtr processSecurity, IntPtr threadSecurity, bool inherit, uint flags, IntPtr environment, string cwd, ref StartupInfoEx startup, out ProcessInformation process);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern uint WaitForSingleObject(SafeFileHandle process, int milliseconds);
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool GetExitCodeProcess(SafeFileHandle process, out int code);
    [DllImport("kernel32.dll")]
    private static extern bool CloseHandle(IntPtr handle);
}
'@
    }
    [NaruBetaMcpProcess]::Start($Exe, (Join-BetaCliArguments @('--profile', $Profile, 'mcp')), $App)
}

function Get-BetaTreeManifest([string]$Generation) {
    Get-Content -LiteralPath (Get-LocalBetaPath (Join-Path $Generation 'manifest.json')) -Raw -Encoding utf8 | ConvertFrom-Json
}

function Assert-BetaTree([string]$Generation) {
    $manifest = Get-BetaTreeManifest $Generation
    $files = Read-BetaManifest $manifest
    $app = Get-LocalBetaPath (Join-Path $Generation 'app')
    foreach ($file in Get-BetaFiles $app) {
        $relative = $file.FullName.Substring($app.Length + 1).Replace('\', '/')
        if (!$files.ContainsKey($relative)) { throw "Unexpected installed file: $relative" }
        Assert-BetaFile $file $files[$relative]
        $null = $files.Remove($relative)
    }
    if ($files.Count -ne 0) { throw 'An installed version is missing files.' }
    return $manifest
}

# Older ZIP installations have no second copy of state.json. Only offer complete
# manifests from named generations, never an unpublished transaction.
function Find-BetaRecoveryId([string]$Versions, [string]$PendingId) {
    $choices = @(foreach ($dir in Get-ChildItem -LiteralPath $Versions -Directory -Force) {
        if ($dir.Name -cnotmatch '^[0-9a-f]{32}$' -or $dir.Name -ceq $PendingId) { continue }
        try {
            $manifest = Get-BetaTreeManifest (Get-BetaGeneration $Versions $dir.Name)
            $null = Read-BetaManifest $manifest
            [pscustomobject]@{ id = $dir.Name; version = $manifest.version }
        } catch { Write-Warning "Cannot read beta generation $($dir.Name): $_" }
    })
    if (!$choices.Count) { throw 'No installed beta generation is available for recovery.' }
    if ($choices.Count -gt 1) {
        $list = ($choices | ForEach-Object { "$($_.version)  $($_.id)" }) -join [Environment]::NewLine
        throw ("Select a version with -Action Recover -Generation <ID>." + [Environment]::NewLine + $list)
    }
    return $choices[0].id
}

function Get-BetaRollbackGeneration([string]$Versions, [string[]]$Candidates) {
    foreach ($id in $Candidates) {
        if (!$id) { continue }
        try {
            $folder = Get-BetaGeneration $Versions $id
            return @{ id = $id; manifest = Assert-BetaTree $folder }
        } catch { Write-Warning "Cannot use beta generation $id for recovery: $_" }
    }
}

function Test-BetaManifestMatch($Installed, $Incoming) {
    if ($Installed.version -cne $Incoming.version -or $Installed.files.Count -ne $Incoming.files.Count) { return $false }
    $files = Read-BetaManifest $Installed
    foreach ($file in $Incoming.files) {
        $current = $files[$file.path]
        if (!$current -or $current.path -cne $file.path -or $current.bytes -ne $file.bytes -or
            $current.sha256 -ine $file.sha256) { return $false }
    }
    return $true
}

function Expand-BetaPackage([string]$ZipPath, [string]$Hash, [string]$Staging, $ActiveManifest) {
    if (!$Hash) {
        $Hash = (Get-Content -LiteralPath (Get-LocalBetaPath "$ZipPath.sha256") -Raw -Encoding utf8).Trim()
    }
    if ($Hash -notmatch '^[0-9A-Fa-f]{64}$') { throw 'A 64-character package SHA-256 is required.' }
    $inputStream = [IO.File]::Open($ZipPath, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
    try {
        $actual = (Get-FileHash -InputStream $inputStream -Algorithm SHA256).Hash
        if ($actual -ine $Hash) { throw 'Beta package SHA-256 does not match.' }
        $inputStream.Position = 0
        $archive = [IO.Compression.ZipArchive]::new($inputStream, [IO.Compression.ZipArchiveMode]::Read, $true)
        try {
            $manifestEntry = $archive.GetEntry('manifest.json')
            if (!$manifestEntry -or $manifestEntry.Length -gt 8MB -or $archive.Entries.Count -gt 20000) { throw 'Invalid beta package archive.' }
            $reader = [IO.StreamReader]::new($manifestEntry.Open(), [Text.UTF8Encoding]::new($false, $true))
            try { $manifest = ConvertFrom-Json -InputObject $reader.ReadToEnd() } finally { $reader.Dispose() }
            $files = Read-BetaManifest $manifest
            if ($archive.Entries.Count -ne $files.Count + 1) { throw 'The ZIP file list differs from its manifest.' }
            $alreadyActive = $ActiveManifest -and (Test-BetaManifestMatch $ActiveManifest $manifest)
            foreach ($entry in $archive.Entries) {
                if ([object]::ReferenceEquals($entry, $manifestEntry)) { continue }
                if (!$entry.FullName.StartsWith('app/', [StringComparison]::Ordinal)) { throw "Invalid ZIP entry: $($entry.FullName)" }
                $relative = $entry.FullName.Substring(4)
                Assert-BetaRelativePath $relative
                if (!$files.ContainsKey($relative) -or $files[$relative].path -cne $relative -or $files[$relative].bytes -ne $entry.Length) {
                    throw "Unexpected ZIP entry: $($entry.FullName)"
                }
                $entryStream = $entry.Open()
                try {
                    if ($alreadyActive) {
                        if ((Get-FileHash -InputStream $entryStream -Algorithm SHA256).Hash -ine $files[$relative].sha256) {
                            throw "Package file checksum mismatch: $relative"
                        }
                    } else {
                        $filePath = Join-Path (Join-Path $Staging 'app') ($relative.Replace('/', '\'))
                        [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($filePath)) | Out-Null
                        $outputStream = [IO.File]::Open($filePath, [IO.FileMode]::CreateNew)
                        try { $entryStream.CopyTo($outputStream) } finally { $outputStream.Dispose() }
                    }
                } finally { $entryStream.Dispose() }
                $null = $files.Remove($relative)
            }
            if ($files.Count -ne 0) { throw 'The beta package is missing files.' }
            if (!$alreadyActive) {
                Write-BetaJson (Join-Path $Staging 'manifest.json') $manifest
                $null = Assert-BetaTree $Staging
            }
            return @{ version = $manifest.version; alreadyActive = $alreadyActive }
        } finally { $archive.Dispose() }
    } finally { $inputStream.Dispose() }
}

function Read-BetaState([string]$Path) {
    $state = Get-Content -LiteralPath $Path -Raw -Encoding utf8 | ConvertFrom-Json
    if ($state.schema -ne 1 -or $state.channel -cne 'beta' -or $state.active -ceq $state.previous) { throw 'Invalid beta installation state.' }
    if ($null -ne $state.previous -and ($state.previous -isnot [string] -or $state.previous -cnotmatch '^[0-9a-f]{32}$')) { throw 'Invalid previous generation ID.' }
    if ($state.active -isnot [string] -or $state.active -cnotmatch '^[0-9a-f]{32}$') { throw 'Invalid installed generation ID.' }
    return $state
}

function Publish-BetaState([string]$StatePath, $State, [string]$TransactionId = [guid]::NewGuid().ToString('N')) {
    # A replace-existing rename on the same drive publishes both version IDs at once.
    if (!('NaruBetaState' -as [type])) {
        Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class NaruBetaState {
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    public static extern bool MoveFileEx(string existingFile, string newFile, int flags);
}
'@
    }
    $pending = Get-LocalBetaPath "$StatePath.$TransactionId.tmp"
    $file = [IO.File]::Open($pending, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None)
    try {
        try {
            $buffer = [Text.Encoding]::UTF8.GetBytes((ConvertTo-Json -InputObject $State -Depth 8))
            $file.Write($buffer, 0, $buffer.Length)
            $file.Flush($true)
        } finally { $file.Dispose() }
        if (![NaruBetaState]::MoveFileEx($pending, $StatePath, 9)) {
            $lastError = [Runtime.InteropServices.Marshal]::GetLastWin32Error()
            throw [ComponentModel.Win32Exception]::new($lastError)
        }
    } finally {
        if ([IO.File]::Exists($pending)) { [IO.File]::Delete($pending) }
    }
}

function Remove-BetaGeneration([string]$Versions, [string]$Id) {
    $folder = Get-BetaGeneration $Versions $Id
    # Enumerate once with link rejection before deleting the exact managed generation.
    $null = @(Get-BetaFiles $folder)
    Remove-Item -LiteralPath $folder -Recurse -Force
}

# A zero-byte marker is created atomically before the generation directory. Only that
# exact generation and its unpublished state file can be reclaimed after interruption.
function Get-BetaPendingId([string]$Root) {
    $marks = @(Get-ChildItem -LiteralPath $Root -Force -Filter '.naru-pending-*')
    if (!$marks.Count) { return }
    if ($marks.Count -ne 1 -or $marks[0].PSIsContainer -or $marks[0].Length -ne 0 -or
        $marks[0].Name -cnotmatch '^\.naru-pending-([0-9a-f]{32})$') {
        throw 'Invalid pending beta installation marker.'
    }
    $pendingId = $Matches[1]
    $null = Get-LocalBetaPath $marks[0].FullName
    return $pendingId
}

function Clear-BetaPending([string]$Root, [string]$Versions, [string]$Id, $State) {
    if (!$Id) { return }
    if ($Id -cnotmatch '^[0-9a-f]{32}$') { throw 'Invalid pending beta generation ID.' }
    $dir = Get-LocalBetaPath (Join-Path $Versions $Id)
    if ($Id -cnotin @($State.active, $State.previous) -and (Test-Path -LiteralPath $dir)) {
        Remove-BetaGeneration $Versions $Id
    }
    $pending = Get-LocalBetaPath (Join-Path $Root "state.json.$Id.tmp")
    if ([IO.File]::Exists($pending)) { [IO.File]::Delete($pending) }
    [IO.File]::Delete((Get-LocalBetaPath (Join-Path $Root ".naru-pending-$Id")))
}

if (!$InstallRoot) {
    $InstallRoot = Join-Path ([Environment]::GetFolderPath([Environment+SpecialFolder]::LocalApplicationData)) 'NaruBrowser\Beta'
}
$root = (Get-LocalBetaPath $InstallRoot).TrimEnd('\')
if ($root.Length -lt 4) { throw 'A dedicated beta installation directory is required.' }
$statePath = Get-LocalBetaPath (Join-Path $root 'state.json')
$versions = Get-LocalBetaPath (Join-Path $root 'versions')
$profile = Get-LocalBetaPath (Join-Path $root 'profile')
$lockPath = Get-LocalBetaPath (Join-Path $root '.beta.lock')
if ($PSBoundParameters.ContainsKey('Generation') -and ($Action -ne 'Recover' -or $Generation -cnotmatch '^[0-9a-f]{32}$')) {
    throw 'Use -Generation only with Recover and a 32-character lowercase generation ID.'
}
if ($Action -ne 'Cli' -and $PSBoundParameters.ContainsKey('CliArgs')) { throw 'Only Cli accepts -CliArgs.' }
if ($Action -eq 'Cli' -and $CliArgs.Count) {
    $offset = [int]($CliArgs[0] -ceq '--json')
    if ($CliArgs[$offset] -ceq 'mcp') {
        if ($CliArgs.Count -eq $offset + 1) { $Action = 'Mcp' }
        elseif ($CliArgs.Count -eq $offset + 2 -and $CliArgs[$offset + 1] -ceq 'config') { $Action = 'McpConfig' }
    }
}
if ($Action -in @('Install', 'Update')) {
    if (!$Package) { throw 'Supply a beta ZIP with -Package.' }
    $packagePath = Get-LocalBetaPath $Package
    if (!(Test-Path -LiteralPath $packagePath -PathType Leaf)) { throw 'The beta ZIP does not exist.' }
} elseif ($Package -or $ExpectedSha256) { throw 'Only Install and Update accept a package.' }

if ($Action -eq 'McpConfig') {
    $hostExe = if ($PSVersionTable.PSEdition -eq 'Core') { 'pwsh.exe' } else { 'powershell.exe' }
    $arguments = @('-NoLogo', '-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass',
        '-File', $PSCommandPath, '-Action', 'Mcp', '-InstallRoot', $root)
    [ordered]@{ mcpServers = @{ naru = [ordered]@{ command = (Join-Path $PSHOME $hostExe); args = $arguments } } } |
        ConvertTo-Json -Depth 4
    return
}

if ($Action -eq 'Install') {
    if (Test-Path -LiteralPath $root -PathType Container) {
        if (Test-Path -LiteralPath $statePath) { throw 'Naru Beta is already installed. Use Start or Update.' }
        $pendingId = Get-BetaPendingId $root
        $allowed = @('.beta.lock', 'versions')
        if ($pendingId) { $allowed += @(".naru-pending-$pendingId", "state.json.$pendingId.tmp") }
        $unexpected = Get-ChildItem -LiteralPath $root -Force | Where-Object { $_.Name -cnotin $allowed }
        $otherVersions = if (Test-Path -LiteralPath $versions) {
            Get-ChildItem -LiteralPath $versions -Force | Where-Object { $_.Name -cne $pendingId }
        }
        if ($unexpected -or $otherVersions) {
            throw 'Install requires a new or empty beta installation directory.'
        }
    } else {
        [IO.Directory]::CreateDirectory($root) | Out-Null
    }
}

try { $lock = [IO.File]::Open($lockPath, [IO.FileMode]::OpenOrCreate, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None) }
catch { throw 'The beta installation is busy or does not exist.' }
try {
    if ($Action -eq 'Install') {
        if (Test-Path -LiteralPath $statePath) { throw 'Naru Beta is already installed. Use Update.' }
        $state = $null
    } else {
        try {
            if (!(Test-Path -LiteralPath $statePath -PathType Leaf)) { throw 'Naru Beta is not installed here.' }
            $state = Read-BetaState $statePath
        } catch {
            if (!(Test-Path -LiteralPath $versions -PathType Container)) { throw }
            if ($Action -ne 'Recover') { throw 'Cannot read the beta installation state. Run -Action Recover.' }
            Write-Warning 'Cannot read the beta installation state. Checking installed versions.'
            $state = $null
        }
        if ($Action -in @('Start', 'Cli', 'Mcp')) { $active = Get-BetaGeneration $versions $state.active }
    }
    if ($Action -in @('Cli', 'Mcp')) {
        $app = Get-LocalBetaPath (Join-Path $active 'app')
        $cli = Get-LocalBetaPath (Join-Path $app 'naru-cli.exe')
        if (!(Test-Path -LiteralPath $cli -PathType Leaf)) { throw 'The active Naru Beta does not include naru-cli.exe. Update to a beta with CLI support.' }
        if ($Action -eq 'Mcp') {
            $process = Start-BetaMcp $cli $app $profile
            try {
                # Version changes can now detect the running executable under this root.
                $lock.Dispose()
                $lock = $null
                # Allow PowerShell cancellation to reach cleanup between waits.
                while (!$process.Wait(250)) { }
                exit $process.ExitCode
            } finally { $process.Dispose() }
        }
        $launch = [Diagnostics.ProcessStartInfo]::new($cli)
        $launch.WorkingDirectory = $app
        $launch.UseShellExecute = $false
        if (!$CliArgs.Count) { $CliArgs = @('--help') }
        $helpOnly = ($CliArgs.Count -eq 1 -and $CliArgs[0] -ceq '--help') -or
            ($CliArgs.Count -eq 2 -and $CliArgs[0] -ceq '--json' -and $CliArgs[1] -ceq '--help')
        # naru-cli rejects a second global --profile. Positional name values pass through as written.
        $nativeArguments = $CliArgs
        if (!$helpOnly) { $nativeArguments = @('--profile', $profile) + $CliArgs }
        $launch.Arguments = Join-BetaCliArguments $nativeArguments
        # Decode CLI output for PowerShell pipelines while stderr keeps its native handle.
        $launch.RedirectStandardOutput = $true
        $launch.StandardOutputEncoding = [Text.UTF8Encoding]::new($false)
        $process = [Diagnostics.Process]::Start($launch)
        try {
            $output = $process.StandardOutput.ReadToEnd()
            $process.WaitForExit()
            $cliExitCode = $process.ExitCode
        } finally { $process.Dispose() }
        if ($output.Length) { Write-Output ($output -replace '\r?\n\z', '') }
        exit $cliExitCode
    }
    if ($Action -eq 'Start') {
        $app = Get-LocalBetaPath (Join-Path $active 'app')
        $exe = Get-LocalBetaPath (Join-Path $app 'naru-cef.exe')
        if (!(Test-Path -LiteralPath $exe -PathType Leaf)) { throw 'The active Naru Beta executable is missing.' }
        [IO.Directory]::CreateDirectory($profile) | Out-Null
        $launch = [Diagnostics.ProcessStartInfo]::new($exe)
        $launch.WorkingDirectory = $app
        $launch.UseShellExecute = $false
        $launch.Arguments = '"--profile=' + $profile + '"'
        $started = [Diagnostics.Process]::Start($launch)
        $started.Dispose()
        return
    }

    Assert-BetaStopped $root
    $pendingId = Get-BetaPendingId $root
    if ($state -or $Action -eq 'Install') { Clear-BetaPending $root $versions $pendingId $state }
    if ($Action -eq 'Recover') {
        $restoreId = $Generation
        if (!$restoreId) {
            $restoreId = if ($state) { $state.previous } else { Find-BetaRecoveryId $versions $pendingId }
            if (!$restoreId) { throw 'No previous beta version is available.' }
        }
        if (!$state -and $restoreId -ceq $pendingId) { throw 'Cannot recover an unpublished beta generation.' }
        $manifest = Assert-BetaTree (Get-BetaGeneration $versions $restoreId)
        $otherIds = @($state.active, $state.previous | Where-Object { $_ -and $_ -cne $restoreId })
        $newPrevious = (Get-BetaRollbackGeneration $versions $otherIds).id
        Assert-BetaStopped $root
        Publish-BetaState $statePath ([ordered]@{ schema = 1; channel = 'beta'; active = $restoreId; previous = $newPrevious })
        "Recovered Naru Beta $($manifest.version)."
        return
    }

    $id = [guid]::NewGuid().ToString('N')
    $generation = Join-Path $versions $id
    $marker = Get-LocalBetaPath (Join-Path $root ".naru-pending-$id")
    [IO.File]::Open($marker, [IO.FileMode]::CreateNew).Dispose()
    $published = $false
    try {
        $rollback = if ($state) { Get-BetaRollbackGeneration $versions @($state.active, $state.previous) }
        $rollbackId = $rollback.id
        $activeManifest = if ($rollback -and $rollbackId -ceq $state.active) { $rollback.manifest }
        $incoming = Expand-BetaPackage $packagePath $ExpectedSha256 $generation $activeManifest
        Assert-BetaStopped $root
        if ($incoming.alreadyActive) {
            "Naru Beta $($incoming.version) is already active."
            return
        }
        Publish-BetaState $statePath ([ordered]@{ schema = 1; channel = 'beta'; active = $id; previous = $rollbackId }) $id
        $published = $true
    } finally {
        try {
            if ($published) {
                [IO.File]::Delete($marker)
            } else {
                # A cancellation can arrive after publication and before the flag is set.
                $diskState = if ([IO.File]::Exists($statePath)) {
                    Read-BetaState $statePath
                }
                Clear-BetaPending $root $versions $id $diskState
            }
        } catch { Write-Warning "Cleanup of interrupted generation $id will be retried: $_" }
    }
    # Retire the old backup only after the former active generation was verified and retained.
    if ($state.previous -and $rollbackId -ceq $state.active) {
        try { Remove-BetaGeneration $versions $state.previous }
        catch { Write-Warning "The superseded beta generation could not be removed: $($state.previous)" }
    }
    "Active Naru Beta: $($incoming.version)"
} finally { if ($lock) { $lock.Dispose() } }
