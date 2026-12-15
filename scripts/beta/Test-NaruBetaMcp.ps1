# Synthetic stdio test. Uses only a disposable ZIP installation state and a native fixture.
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'BetaPackage.ps1')
$repo = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$tempRoot = Get-LocalBetaPath (Join-Path $repo '.tools\temp')
$root = Join-Path $tempRoot "beta-mcp-fixture-$([guid]::NewGuid().ToString('N'))"
$install = Join-Path $root "Naru $([char]0xB098)$([char]0xB8E8) Beta"
$active = [guid]::NewGuid().ToString('N')
$app = Join-Path $install "versions\$active\app"
$cli = Join-Path $app 'naru-cli.exe'
$manager = Join-Path $PSScriptRoot 'Manage-NaruBeta.ps1'
$shell = [Diagnostics.Process]::GetCurrentProcess().MainModule.FileName
$utf8 = [Text.UTF8Encoding]::new($false, $true)
$passed = $false

function Test-McpTransport([string]$ActionArguments, [bool]$CheckConcurrentActions, [switch]$KillLauncherInJob) {
    $launch = [Diagnostics.ProcessStartInfo]::new($shell)
    $launch.UseShellExecute = $false
    $launch.CreateNoWindow = $true
    $launch.Arguments = '-NoLogo -NoProfile -NonInteractive -ExecutionPolicy Bypass -File '
    if ($KillLauncherInJob) {
        $gate = Join-Path $root 'fixture-job-ready'
        $gatedLauncher = Join-Path $root 'Start-FixtureInJob.ps1'
        [IO.File]::WriteAllText($gatedLauncher, @'
param($Manager, $Install, $Gate)
$deadline = [DateTime]::UtcNow.AddSeconds(5)
while (![IO.File]::Exists($Gate)) {
    if ([DateTime]::UtcNow -ge $deadline) { throw 'Fixture was not assigned to its client job.' }
    Start-Sleep -Milliseconds 10
}
& $Manager -Action Mcp -InstallRoot $Install
exit $LASTEXITCODE
'@)
        $launch.Arguments += '"' + $gatedLauncher + '" "' + $manager + '" "' + $install + '" "' + $gate + '"'
    } else {
        $launch.Arguments += '"' + $manager + '" -InstallRoot "' + $install + '" ' + $ActionArguments
    }
    $launch.RedirectStandardInput = $true
    $launch.RedirectStandardOutput = $true
    $launch.RedirectStandardError = $true
    $launch.StandardOutputEncoding = $utf8
    $process = [Diagnostics.Process]::Start($launch)
    try {
        if ($KillLauncherInJob) {
            $outerJob = [NaruBetaMcpFixtureJob]::CreateJobObjectW([IntPtr]::Zero, $null)
            if ($outerJob.IsInvalid -or ![NaruBetaMcpFixtureJob]::AssignProcessToJobObject($outerJob, $process.Handle)) {
                throw 'Could not assign the fixture launcher to a client job.'
            }
            [IO.File]::WriteAllBytes($gate, [byte[]]@())
        }
        $errorOutput = $process.StandardError.ReadToEndAsync()
        $inputStream = $process.StandardInput.BaseStream
        $response = $process.StandardOutput.ReadLineAsync()
        if ($response.Wait(100)) { throw 'MCP returned output before receiving a request.' }
        foreach ($id in 1, 2) {
            $request = '{"jsonrpc":"2.0","id":' + $id + ',"method":"test","params":{"text":"' + [char]0xD55C + '"}}'
            $bytes = $utf8.GetBytes($request + "`n")
            $inputStream.Write($bytes, 0, $bytes.Length)
            $inputStream.Flush()
            if (!$response.Wait(5000) -or $response.Result -cne $request) { throw 'MCP did not forward an exact live response.' }
            $response = $process.StandardOutput.ReadLineAsync()
        }
        if ($KillLauncherInJob) {
            $child = Get-Process -Name 'naru-cli' | Where-Object Path -eq $cli
            if (!$child) { throw 'Could not find the running MCP fixture.' }
            try {
                $inOuterJob = $false
                if (![NaruBetaMcpFixtureJob]::IsProcessInJob($child.Handle, $outerJob, [ref]$inOuterJob) -or !$inOuterJob) {
                    throw 'MCP did not retain the client job.'
                }
                $process.Kill()
                if (!$process.WaitForExit(5000) -or !$child.WaitForExit(5000) -or !$inputStream.CanWrite) {
                    throw 'Killing the launcher did not stop MCP with the client input pipe still open.'
                }
                if (!$response.Wait(5000) -or $null -ne $response.Result) { throw 'MCP stdout stayed open after forced shutdown.' }
            } finally { $child.Dispose() }
            return
        }
        if ($CheckConcurrentActions) {
            & $manager -Action Start -InstallRoot $install
            if ((& $manager -Action Cli -InstallRoot $install) -cne 'fixture help' -or $LASTEXITCODE -ne 0) {
                throw 'Ordinary CLI use was affected while the MCP server was running.'
            }
            try { & $manager -Action Recover -InstallRoot $install | Out-Null }
            catch {
                if ($_.Exception.Message -notlike '*Close Naru Beta*') { throw }
                $recoveryBlocked = $true
            }
            if (!$recoveryBlocked) { throw 'Recovery proceeded while the MCP server was running.' }
        }
        # Dispose the underlying pipe to avoid injecting a host-specific text encoding or BOM.
        $inputStream.Dispose()
        if (!$process.WaitForExit(5000)) { throw 'Closing client stdin did not stop MCP.' }
        if ($process.ExitCode -ne 37 -or $response.Result -ne $null -or $errorOutput.Result.Trim() -cne 'fixture EOF') {
            throw "Unexpected MCP termination (exit $($process.ExitCode), stderr: $($errorOutput.Result.Trim()))."
        }
    } finally {
        $process.StandardInput.BaseStream.Dispose()
        if (!$process.HasExited -and !$process.WaitForExit(1000)) { $process.Kill(); $process.WaitForExit() }
        $process.Dispose()
        if ($outerJob) { $outerJob.Dispose() }
    }
}

try {
    [IO.Directory]::CreateDirectory($app) | Out-Null
    $source = Join-Path $root 'Fixture.cs'
    [IO.File]::WriteAllText($source, @'
using System;
using System.IO;
using System.Text;

class Fixture {
    static int Main(string[] args) {
        if (args.Length == 1 && args[0].StartsWith("--profile=")) return 0;
        if (args.Length == 1 && args[0] == "--help") { Console.WriteLine("fixture help"); return 0; }
        string profile = Path.GetFullPath(Path.Combine(Environment.CurrentDirectory, @"..\..\..\profile"));
        if (args.Length != 3 || args[0] != "--profile" || args[1] != profile || args[2] != "mcp") return 99;
        Console.InputEncoding = new UTF8Encoding(false, true);
        Console.OutputEncoding = new UTF8Encoding(false, true);
        string line;
        while ((line = Console.ReadLine()) != null) { Console.WriteLine(line); Console.Out.Flush(); }
        Console.Error.WriteLine("fixture EOF");
        return 37;
    }
}
'@)
    $compiler = Join-Path ([Environment]::GetFolderPath([Environment+SpecialFolder]::Windows)) 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
    $launch = [Diagnostics.ProcessStartInfo]::new($compiler)
    $launch.UseShellExecute = $false
    $launch.CreateNoWindow = $true
    $launch.WorkingDirectory = $root
    $launch.Arguments = '/nologo /out:"' + $cli + '" "' + $source + '"'
    $launch.EnvironmentVariables['TEMP'] = $root
    $launch.EnvironmentVariables['TMP'] = $root
    $compilerProcess = [Diagnostics.Process]::Start($launch)
    try {
        $compilerProcess.WaitForExit()
        if ($compilerProcess.ExitCode -ne 0) { throw 'Could not compile the MCP fixture.' }
    } finally { $compilerProcess.Dispose() }
    [IO.File]::Copy($cli, (Join-Path $app 'naru-cef.exe'))
    Write-BetaJson (Join-Path $install 'state.json') ([ordered]@{ schema = 1; channel = 'beta'; active = $active; previous = $null })
    Test-McpTransport '-Action Mcp' $true
    Test-McpTransport '-Action Cli -CliArgs mcp' $false
    if (!('NaruBetaMcpFixtureJob' -as [type])) {
        Add-Type @'
using System;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;

public static class NaruBetaMcpFixtureJob {
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, ExactSpelling = true)]
    public static extern SafeFileHandle CreateJobObjectW(IntPtr attributes, string name);
    [DllImport("kernel32.dll")]
    public static extern bool AssignProcessToJobObject(SafeFileHandle job, IntPtr process);
    [DllImport("kernel32.dll")]
    public static extern bool IsProcessInJob(IntPtr process, SafeFileHandle job, out bool result);
}
'@
    }
    $definition = (& $manager -Action McpConfig -InstallRoot $install | ConvertFrom-Json).mcpServers.naru
    $aliasDefinition = (& $manager -Action Cli -CliArgs @('--json','mcp','config') -InstallRoot $install | ConvertFrom-Json).mcpServers.naru
    $expected = @('-NoLogo','-NoProfile','-NonInteractive','-ExecutionPolicy','Bypass','-File',$manager,'-Action','Mcp','-InstallRoot',$install)
    if ($definition.command -ine $shell -or ($definition.args -join '|') -cne ($expected -join '|') -or
        ($aliasDefinition.args -join '|') -cne ($expected -join '|')) { throw 'Incorrect persistent MCP configuration.' }
    Test-McpTransport '-Action Mcp' $false -KillLauncherInJob
    $passed = $true
    'PASSED beta MCP stdio, UTF-8, EOF, forced shutdown in a client job, concurrent Start and CLI, and version guard'
} finally {
    foreach ($process in Get-Process -Name 'naru-cli', 'naru-cef' -ErrorAction SilentlyContinue) {
        if ($process.Path -in @($cli, (Join-Path $app 'naru-cef.exe'))) {
            if (!$process.HasExited) { $process.Kill(); $process.WaitForExit() }
            $process.Dispose()
        }
    }
    $resolved = Get-LocalBetaPath $root
    if ($passed -and [IO.Path]::GetDirectoryName($resolved) -ieq $tempRoot -and
        [IO.Path]::GetFileName($resolved) -cmatch '^beta-mcp-fixture-[a-f0-9]{32}$') {
        $null = @(Get-BetaFiles $resolved)
        Remove-Item -LiteralPath $resolved -Recurse -Force
    } else { Write-Warning "Fixture kept: $root" }
}
