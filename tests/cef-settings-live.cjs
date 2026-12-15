'use strict';

// Wave 4B / W4-Q and Astra E10/E11. Run on Windows with Node 24.
// node tests/cef-settings-live.cjs --bundle=<debug> --release-bundle=<release> --out=<evidence> [--keep]
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const http = require('node:http');
const https = require('node:https');
const net = require('node:net');
const { createHash, generateKeyPairSync, randomUUID } = require('node:crypto');
const { inflateSync } = require('node:zlib');
const { execFile, spawn } = require('node:child_process');
const { promisify } = require('node:util');
const H = require('./helpers/cef-cdp.cjs');
const A = require('./cef-page-actions-live.cjs');
const OAuth = require('./helpers/fake-oauth-mcp.cjs');
const { check, delay, until } = H;
const exec = promisify(execFile);

const projectRoot = path.dirname(__dirname);
const defaultBundle = path.join(projectRoot, 'target', 'cef', 'bundle', 'naru-cef');
const defaultOutput = path.join(projectRoot, 'evidence', 'settings-live');
const extension = new URL('.', A.CONVERSATION).href;
const apiOrigin = 'https://naru-api.localhost';
const oauthPort = 21421;
const q = JSON.stringify;
const role = id => `[data-role=${q(id)}]`;
const row = id => `#settings-row-${id}`;
const toggle = id => `${row(id)} .settings-toggle`;
const rail = id => `.settings-rail-link[data-page=${q(id)}]:not([inert] *)`;
const wide = { width: 1280, height: 860 };
const narrow = { width: 720, height: 860 };
const legacyDraftKey = 'naru_pending_durable_url';
const handoffInput = role('durable-download-url');
const help = 'node tests/cef-settings-live.cjs [--bundle=<dir>] [--release-bundle=<dir>] [--out=<dir>] [--keep]';
const locked = ['Cargo.toml', 'Cargo.lock', 'cef-host/Cargo.toml', 'cef-host/Cargo.lock',
  'server/Cargo.toml', 'server/Cargo.lock', 'cef-host/extension/manifest.json'];

function options(args) {
  const parsed = { bundle: defaultBundle, 'release-bundle': defaultBundle, out: defaultOutput, keep: false };
  const seen = new Set();
  for (const arg of args) {
    const match = /^--(bundle|release-bundle|out)=(.+)$/.exec(arg);
    const key = arg === '--keep' ? 'keep' : match?.[1];
    check(key && !seen.has(key), 'Unknown or repeated argument: ' + arg);
    seen.add(key);
    parsed[key] = match ? path.resolve(match[2]) : true;
  }
  return parsed;
}

function hash(file) {
  return hashBytes(fs.readFileSync(file));
}

const hashBytes = bytes => createHash('sha256').update(bytes).digest('hex');

const lockHashes = () => Object.fromEntries(locked.map(file => [file, hash(path.join(projectRoot, file))]));
const systemRoot = process.env.SystemRoot || 'C:\\Windows';
const system32 = path.join(systemRoot, 'System32');
const psExe = path.join(system32, 'WindowsPowerShell', 'v1.0', 'powershell.exe');

function runFile(file, args, opts = {}) {
  return exec(file, args, { windowsHide: true, timeout: 15_000, maxBuffer: 2 * 1024 * 1024, ...opts });
}

function powershell(script, env = process.env, timeout = 15_000) {
  const encoded = Buffer.from("$ErrorActionPreference='Stop'; " + script, 'utf16le').toString('base64');
  return runFile(psExe, ['-NoProfile', '-NonInteractive', '-EncodedCommand', encoded], { env, timeout });
}

function outsidePersistentProfiles(file) {
  check(!/(?:^|[\\/])(?:workspace-data|profiles?(?:[.][^\\/]*)?|BetaServer)(?:[\\/]|$)/i.test(file),
    'Bundle or output path must be outside persistent profiles');
  if (process.env.LOCALAPPDATA) {
    const local = path.relative(path.resolve(process.env.LOCALAPPDATA), path.resolve(file));
    check(!/^NaruBrowser/i.test(local), 'Path points into a persistent NaruBrowser app-data directory');
  }
}

function bundleFile(dir, name) {
  const resolved = fs.realpathSync(dir);
  outsidePersistentProfiles(resolved);
  const file = fs.realpathSync(path.join(resolved, name));
  check(path.dirname(file).toLowerCase() === resolved.toLowerCase() && fs.statSync(file).isFile(),
    'Bundle executable or DLL must be inside its bundle: ' + name);
  return file;
}

async function listen(server) {
  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', resolve);
  });
  return server.address().port;
}

function closeServer(server) {
  if (!server?.listening) return Promise.resolve();
  server.closeAllConnections?.();
  return new Promise((resolve, reject) => server.close(error => error ? reject(error) : resolve()));
}

async function isListening(port) {
  return new Promise(resolve => {
    const socket = net.createConnection({ host: '127.0.0.1', port });
    const end = connected => { socket.destroy(); resolve(connected); };
    socket.once('connect', () => end(true));
    socket.once('error', () => end(false));
    socket.setTimeout(750, () => end(false));
  });
}

function isolatedEnv(root, proxyPort, debug, includeChatFixture = true) {
  const env = {};
  for (const name of ['SystemRoot', 'WINDIR', 'SystemDrive', 'COMSPEC', 'OS',
    'PROCESSOR_ARCHITECTURE', 'NUMBER_OF_PROCESSORS', 'PATHEXT', 'ProgramFiles', 'ProgramFiles(x86)']) {
    if (process.env[name]) env[name] = process.env[name];
  }
  for (const [key, name] of Object.entries({ LOCALAPPDATA: 'local', APPDATA: 'roaming', USERPROFILE: 'home',
    HOME: 'home', TEMP: 'tmp', TMP: 'tmp', ProgramData: 'program-data' })) {
    env[key] = path.join(root, name);
    fs.mkdirSync(env[key], { recursive: true });
  }
  env.PSModuleAnalysisCachePath = path.join(root, 'local', 'ModuleAnalysisCache');
  env.PATH = [system32, systemRoot, path.dirname(psExe)].join(path.delimiter);
  env.HTTP_PROXY = env.HTTPS_PROXY = env.ALL_PROXY = 'http://127.0.0.1:' + proxyPort;
  env.NO_PROXY = 'localhost,127.0.0.1,::1,naru-api.localhost';
  if (debug) {
    Object.assign(env, { NARU_AGENT_RT: '1', NARU_TEST_RT_FIXTURE: 'echo' });
    if (includeChatFixture) env.NARU_TEST_CHAT_FIXTURE = 'echo';
  }
  return env;
}

function startApp(context, exe, name, port, debug, includeChatFixture = true,
  { profile = path.join(context.root, name), prepare, startUrl = 'about:blank', enableFixtureTls = false } = {}) {
  check(!enableFixtureTls || debug, 'The fixture certificate is only for isolated Debug QA');
  if (!fs.existsSync(profile)) fs.mkdirSync(profile);
  prepare?.(profile);
  const desktop = 'NaruQa' + name + process.pid;
  const env = isolatedEnv(path.join(context.root, name + '-env'), context.proxyPort, debug, includeChatFixture);
  const args = [
    '--profile=' + profile, '--naru-debug-port=' + port, ...(startUrl ? ['--url=' + startUrl] : []),
    '--proxy-server=http://127.0.0.1:' + context.proxyPort, '--disable-background-networking',
    '--disable-component-update', '--disable-sync', '--no-first-run',
    '--disable-features=NativeNotifications,SystemNotifications',
    ...(debug ? ['--use-fake-device-for-media-stream'] : []),
    ...(enableFixtureTls ? ['--user-data-dir=' + profile, '--ignore-certificate-errors-spki-list=' + fixtureSpki] : []),
  ];
  const child = spawn(psExe, ['-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass',
    '-File', path.join(__dirname, 'helpers', 'hidden-desktop.ps1'), '-Exe', exe,
    '-ArgumentsBase64', Buffer.from(q(args), 'utf8').toString('base64'),
    '-Desktop', desktop, '-WorkingDirectory', path.dirname(exe)], {
    cwd: context.root, env, windowsHide: true, stdio: ['ignore', 'ignore', 'pipe'],
  });
  const record = { child, profile, desktop, env, port, debug, name };
  context.apps.push(record);
  let stderr = '';
  child.stderr.setEncoding('utf8');
  child.stderr.on('data', text => { stderr = (stderr + text).slice(-2000); });
  child.once('error', error => { record.exit = { error: error.message }; });
  child.once('exit', (code, signal) => { record.exit = { code, signal, ...(code ? { stderr } : {}) }; });
  return record;
}

// Read only the process table. Match the unique marker and track descendants while the root is alive.
async function appProcesses(record) {
  if (!record.child.pid) return [];
  const { stdout } = await powershell(`
    $all = @(Get-CimInstance Win32_Process -Filter "Name = 'naru-cef.exe'")
    $launcher = [uint32]$env:NARU_QA_LAUNCHER
    $marker = '--profile=' + $env:NARU_QA_PROFILE
    $owned = @( $all | Where-Object {
      $_.ParentProcessId -eq $launcher -or
      ($_.CommandLine -and ($_.CommandLine.IndexOf($marker, [StringComparison]::OrdinalIgnoreCase) -ge 0 -or
        $_.CommandLine.IndexOf($env:NARU_QA_PROFILE + '\\', [StringComparison]::OrdinalIgnoreCase) -ge 0))
    })
    do {
      $ids = @($owned | ForEach-Object { $_.ProcessId })
      $new = @($all | Where-Object { $_.ParentProcessId -in $ids -and $_.ProcessId -notin $ids })
      $owned += $new
    } while ($new.Count -gt 0)
    ConvertTo-Json -Compress -InputObject @($owned | ForEach-Object { $_.ProcessId })`, {
    ...process.env, NARU_QA_LAUNCHER: String(record.child.pid), NARU_QA_PROFILE: record.profile,
  });
  return JSON.parse(stdout);
}

async function sendWindowKey(app, { vk, ctrl = false, alt = false, shift = false }) {
  const pids = await appProcesses(app);
  check(pids.length, 'Cannot identify the isolated CEF accelerator window owner');
  await powershell(`
    Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

public static class NaruQaWindowKey {
  delegate bool EnumWindow(IntPtr hwnd, IntPtr arg);
  [StructLayout(LayoutKind.Sequential)] struct Rect { public int Left, Top, Right, Bottom; }
  [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
  static extern IntPtr OpenDesktop(string name, uint flags, bool inherit, uint access);
  [DllImport("user32.dll")] static extern bool CloseDesktop(IntPtr desk);
  [DllImport("user32.dll", SetLastError = true)] static extern bool SetThreadDesktop(IntPtr desk);
  [DllImport("user32.dll")] static extern bool EnumDesktopWindows(IntPtr desk, EnumWindow callback, IntPtr arg);
  [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr hwnd);
  [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)]
  static extern int GetClassName(IntPtr hwnd, StringBuilder name, int capacity);
  [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr hwnd, out Rect rect);
  [DllImport("kernel32.dll")] static extern uint GetCurrentThreadId();
  [DllImport("user32.dll", SetLastError = true)]
  static extern bool AttachThreadInput(uint currentTid, uint targetTid, bool attach);
  [DllImport("user32.dll")] static extern bool SetForegroundWindow(IntPtr hwnd);
  [DllImport("user32.dll", ExactSpelling = true)]
  static extern IntPtr SendMessageW(IntPtr hwnd, uint message, IntPtr wParam, IntPtr lParam);
  [DllImport("user32.dll")] static extern IntPtr SetFocus(IntPtr hwnd);
  [DllImport("user32.dll", SetLastError = true)] static extern bool GetKeyboardState([Out] byte[] state);
  [DllImport("user32.dll", SetLastError = true)] static extern bool SetKeyboardState(byte[] state);
  [DllImport("user32.dll", ExactSpelling = true)] static extern uint MapVirtualKeyW(uint code, uint type);
  [DllImport("user32.dll", ExactSpelling = true, SetLastError = true)]
  static extern bool PostMessageW(IntPtr hwnd, uint message, IntPtr wParam, IntPtr lParam);

  static Win32Exception Failure(string operation) {
    int error = Marshal.GetLastWin32Error();
    return new Win32Exception(error, operation + " failed (Win32 " + error + ")");
  }

  static void Dispatch(IntPtr desk, uint[] pids, int vk, bool ctrl, bool alt, bool shift) {
    if (!SetThreadDesktop(desk)) throw Failure("SetThreadDesktop");
    IntPtr top = IntPtr.Zero;
    uint targetTid = 0;
    long bestArea = 0;
    EnumDesktopWindows(desk, delegate(IntPtr hwnd, IntPtr arg) {
      uint pid;
      uint tid = GetWindowThreadProcessId(hwnd, out pid);
      if (Array.IndexOf(pids, pid) < 0 || !IsWindowVisible(hwnd)) return true;
      var name = new StringBuilder(256);
      Rect rect;
      if (GetClassName(hwnd, name, name.Capacity) == 0 || name.ToString() != "Chrome_WidgetWin_1" ||
          !GetWindowRect(hwnd, out rect)) return true;
      long width = (long)rect.Right - rect.Left;
      long height = (long)rect.Bottom - rect.Top;
      long area = width * height;
      if (width > 0 && height > 0 && area > bestArea) {
        bestArea = area;
        top = hwnd;
        targetTid = tid;
      }
      return true;
    }, IntPtr.Zero);
    if (top == IntPtr.Zero) throw new InvalidOperationException("no_top: no visible CEF window for the test process");

    uint currentTid = GetCurrentThreadId();
    if (!AttachThreadInput(currentTid, targetTid, true)) throw Failure("AttachThreadInput");
    try {
      SetForegroundWindow(top);
      SendMessageW(top, 0x0006, new IntPtr(1), IntPtr.Zero); // WM_ACTIVATE
      SetFocus(top);

      var oldState = new byte[256];
      if (!GetKeyboardState(oldState)) throw Failure("GetKeyboardState");
      var newState = (byte[])oldState.Clone();
      if (ctrl) { newState[0x11] |= 0x80; newState[0xA2] |= 0x80; } else { newState[0x11] &= 0x7F; newState[0xA2] &= 0x7F; newState[0xA3] &= 0x7F; }
      if (alt) { newState[0x12] |= 0x80; newState[0xA4] |= 0x80; } else { newState[0x12] &= 0x7F; newState[0xA4] &= 0x7F; newState[0xA5] &= 0x7F; }
      if (shift) { newState[0x10] |= 0x80; newState[0xA0] |= 0x80; } else { newState[0x10] &= 0x7F; newState[0xA0] &= 0x7F; newState[0xA1] &= 0x7F; }
      newState[0x5B] &= 0x7F;
      newState[0x5C] &= 0x7F;
      try {
        if (!SetKeyboardState(newState)) throw Failure("SetKeyboardState");
        uint scan = MapVirtualKeyW((uint)vk, 0);
        bool systemKey = alt && !ctrl;
        uint msgDown = systemKey ? 0x0104u : 0x0100u;
        uint msgUp = systemKey ? 0x0105u : 0x0101u;
        long lpDown = 1L | ((long)scan << 16) | (systemKey ? 1L << 29 : 0L);
        long lpUp = lpDown | (1L << 30) | (1L << 31);
        if (!PostMessageW(top, msgDown, (IntPtr)vk, (IntPtr)lpDown)) throw Failure("PostMessageW key down");
        Thread.Sleep(150);
        if (!PostMessageW(top, msgUp, (IntPtr)vk, (IntPtr)lpUp)) throw Failure("PostMessageW key up");
        Thread.Sleep(250);
        SendMessageW(top, 0x0000, IntPtr.Zero, IntPtr.Zero);
      } finally {
        if (!SetKeyboardState(oldState)) throw Failure("Restore keyboard state");
      }
    } finally {
      AttachThreadInput(currentTid, targetTid, false);
    }
  }

  public static void Send(string desktop, uint[] pids, int vk, bool ctrl, bool alt, bool shift) {
    IntPtr desk = IntPtr.Zero;
    Exception failure = null;
    // PowerShell's STA thread can already own windows, which prevents SetThreadDesktop.
    var worker = new Thread(() => {
      try {
        desk = OpenDesktop(desktop, 0, false, 0x10000000);
        if (desk == IntPtr.Zero) throw Failure("OpenDesktop " + desktop);
        Dispatch(desk, pids, vk, ctrl, alt, shift);
      } catch (Exception error) {
        failure = error;
      }
    });
    worker.Start();
    worker.Join();
    if (desk != IntPtr.Zero) CloseDesktop(desk);
    if (failure != null) throw failure;
  }
}
'@
    [NaruQaWindowKey]::Send($env:NARU_QA_DESKTOP, [uint32[]]($env:NARU_QA_PIDS -split ','),
      [int]$env:NARU_QA_VK, $env:NARU_QA_CTRL -eq '1', $env:NARU_QA_ALT -eq '1', $env:NARU_QA_SHIFT -eq '1')`, {
    ...process.env, NARU_QA_DESKTOP: app.desktop, NARU_QA_PIDS: pids.join(','), NARU_QA_VK: String(vk),
    NARU_QA_CTRL: ctrl ? '1' : '0', NARU_QA_ALT: alt ? '1' : '0', NARU_QA_SHIFT: shift ? '1' : '0',
  });
}

async function tasklistPids() {
  const { stdout } = await runFile(path.join(system32, 'tasklist.exe'),
    ['/FI', 'IMAGENAME eq naru-cef.exe', '/FO', 'CSV', '/NH']);
  return [...stdout.matchAll(/^"naru-cef\.exe","(\d+)"/gim)].map(match => Number(match[1]));
}

// Release has no CDP. Send WM_CLOSE only to windows on this launch's named desktop
// with the PID of its own browser process. The launcher waits for normal CEF shutdown.
async function closeWindows(record) {
  const ids = await appProcesses(record);
  check(ids.length, 'Cannot identify the test CEF process for WM_CLOSE');
  const { stdout } = await powershell(`
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Text;
public static class NaruQaClose {
  delegate bool EnumWindow(IntPtr hwnd, IntPtr arg);
  [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
  static extern IntPtr OpenDesktop(string name, uint flags, bool inherit, uint access);
  [DllImport("user32.dll")] static extern bool CloseDesktop(IntPtr desk);
  [DllImport("user32.dll")] static extern bool EnumDesktopWindows(IntPtr desk, EnumWindow action, IntPtr arg);
  [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
  [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr hwnd);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)]
  static extern int GetClassName(IntPtr hwnd, StringBuilder name, int capacity);
  [DllImport("user32.dll")] static extern bool PostMessage(IntPtr hwnd, uint message, IntPtr w, IntPtr l);
  public static int Close(string desktop, uint[] ids) {
    IntPtr desk = OpenDesktop(desktop, 0, false, 0x0041);
    if (desk == IntPtr.Zero) throw new System.ComponentModel.Win32Exception();
    int count = 0;
    try {
      EnumDesktopWindows(desk, delegate(IntPtr hwnd, IntPtr arg) {
        uint pid;
        GetWindowThreadProcessId(hwnd, out pid);
        if (Array.IndexOf(ids, pid) < 0 || !IsWindowVisible(hwnd)) return true;
        var name = new StringBuilder(256);
        if (GetClassName(hwnd, name, name.Capacity) > 0 &&
            name.ToString().StartsWith("Chrome_WidgetWin_", StringComparison.Ordinal) &&
            PostMessage(hwnd, 0x0010, IntPtr.Zero, IntPtr.Zero)) count++;
        return true;
      }, IntPtr.Zero);
      return count;
    } finally { CloseDesktop(desk); }
  }
}
'@
    [NaruQaClose]::Close($env:NARU_QA_DESKTOP, [uint32[]]($env:NARU_QA_PIDS -split ','))`, {
    ...process.env, NARU_QA_DESKTOP: record.desktop, NARU_QA_PIDS: ids.join(','),
  });
  return Number(stdout.trim());
}

async function stopApp(record, details, { ownerCloseRequested = false } = {}) {
  const before = [...new Set([...(record.observedPids || []), ...await appProcesses(record)])];
  details.observedPids = before;
  if (ownerCloseRequested) {
    await until('normal CEF exit after closing the popup owner', () => record.exit, 25_000);
  } else if (!record.exit) {
    let closeError;
    if (record.debug) {
      try { await H.browserClose(record.port); } catch (error) { closeError = error.message; }
      await until('clean CDP browser close', () => record.exit, 10_000).catch(() => {});
    }
    if (!record.exit) {
      try {
        details.windowsSentClose = await until('owned window accepted WM_CLOSE', () => closeWindows(record), 10_000, 500);
      }
      catch (error) { closeError = error.message; }
    }
    if (closeError) details.closeDiagnostic = closeError;
    await until('normal CEF process exit', () => record.exit, 25_000);
  }
  details.exit = record.exit;
  await until('test CEF process and descendants gone', async () => {
    const [listed, owned] = await Promise.all([tasklistPids(), appProcesses(record)]);
    details.remainingPids = [...new Set([...owned, ...listed.filter(pid => before.includes(pid))])];
    return details.remainingPids.length === 0;
  }, 12_000, 400);
  check(record.exit.code === 0, 'CEF did not exit cleanly: ' + q(record.exit));
}

async function cleanupApp(record, detail) {
  try {
    await stopApp(record, detail);
  } catch (error) {
    // The clean-close gate stays failed. Remove only processes that belong to
    // this launch so an unsuccessful test cannot leave an isolated browser alive.
    const owned = await appProcesses(record);
    const launcher = !record.exit && record.child.pid;
    const roots = launcher ? [launcher] : owned;
    detail.forcedPids = roots;
    try {
      for (const pid of roots) {
        await runFile(path.join(system32, 'taskkill.exe'), ['/PID', String(pid), '/T', '/F']);
      }
      await until('forced cleanup left no owned processes', async () => {
        const listed = await tasklistPids();
        detail.remainingPids = [...new Set([...(await appProcesses(record)), ...owned.filter(pid => listed.includes(pid))])];
        return record.exit && detail.remainingPids.length === 0;
      }, 10_000);
    } catch (cleanupError) {
      throw new AggregateError([error, cleanupError], error.message + ' / cleanup: ' + cleanupError.message);
    }
    throw error;
  }
}

async function removeProfile(context) {
  const root = fs.realpathSync(context.root);
  check(path.dirname(root).toLowerCase() === context.temp.toLowerCase() &&
    /^naru-settings-qa-[0-9]+-[a-z0-9]+$/i.test(path.basename(root)) &&
    path.relative(root, context.root) === '', 'Unsafe test directory for cleanup');
  // Do not descend through any Windows reparse point (including non-symlink junction types).
  await powershell(`
    $pending = New-Object 'System.Collections.Generic.Stack[string]'
    $pending.Push($env:NARU_QA_REMOVE)
    while ($pending.Count) {
      $item = Get-Item -Force -LiteralPath ($pending.Pop())
      if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Reparse point in test directory" }
      if ($item.PSIsContainer) {
        Get-ChildItem -Force -LiteralPath $item.FullName | ForEach-Object { $pending.Push($_.FullName) }
      }
    }
    Remove-Item -Recurse -Force -LiteralPath $env:NARU_QA_REMOVE`, {
    ...process.env, NARU_QA_REMOVE: root,
  }, 55_000);
  check(!fs.existsSync(root), 'Test directory is still present after removal');
}

const pages = [
  ['general', '일반', row('new-tab-mode')],
  ['appearance', '모양', row('theme')],
  ['privacy', '보안 및 개인정보', toggle('ad-tracker-blocking')],
  ['agents', '에이전트', row('follow-up-behavior')],
  ['agent-controls', 'AI 사이트 권한', role('perm-empty')],
  ['projects', '프로젝트', '.settings-content-section'],
  ['models', '모델', '.settings-content-section'],
  ['plugins/skills', '플러그인 및 MCP', role('skills-page')],
  ['plugins/mcp', '플러그인 및 MCP', role('mcp-list')],
  ['memory', '개요', role('memory-list')],
  ['memory-history', '기록', '.settings-content-section'],
  ['memory-configure', '메모리 설정', toggle('memory-enabled')],
  ['memory-tools', '의미로 기억 찾기', role('recall-search')],
  ['passwords', '비밀번호', '.settings-content-section', 'vault.html#settings-passwords'],
  ['context-awareness', '상황 인식', '.settings-content-section', 'context-activity.html#settings-context'],
  ['routines', '루틴', role('routines-list')],
  ['channels', '채널', '.settings-content-section'],
  ['developers', '개발자', toggle('save-cli-sessions')],
  ['mini-popup', '미니 팝업', toggle('mini-popup-enabled')],
  ['archived-chats', '보관된 대화', '.settings-content-section'],
  ['devices', '기기 관리', '#devices'],
];

const darkPages = new Set(['general', 'appearance', 'privacy', 'agents', 'plugins/mcp',
  'memory-configure', 'passwords', 'context-awareness', 'routines', 'developers', 'mini-popup']);

function ready(page, selector) {
  return page.evaluate(`(() => {
    const el = document.querySelector(${q(selector)});
    return !!el && el.getClientRects().length > 0 && !el.disabled && !el.closest('[hidden],[inert]');
  })()`);
}

async function click(page, selector) {
  if (selector.startsWith('.settings-rail-link') || selector === '.settings-rail-extension') {
    const directory = '.settings-directory-toggle';
    await until('settings navigation mounted', () => ready(page, directory));
    if (!await ready(page, selector) && await attr(page, directory, 'aria-expanded') === 'false') {
      await page.click(directory);
    }
  }
  await until('clickable ' + selector, () => ready(page, selector), 10_000);
  await page.click(selector);
}

const attr = (page, selector, attribute) =>
  page.evaluate(`document.querySelector(${q(selector)})?.getAttribute(${q(attribute)})`);
const value = (page, selector) => page.evaluate(`document.querySelector(${q(selector)})?.value`);
const count = (page, selector) => page.evaluate(`document.querySelectorAll(${q(selector)}).length`);
const label = (page, selector) => page.evaluate(`document.querySelector(${q(selector)})?.textContent.trim()`);

async function textClick(page, selector, text) {
  const temporary = '[data-qa-click]';
  const found = await page.evaluate(`(() => {
    const matches = [...document.querySelectorAll(${q(selector)})].filter(e =>
      e.textContent.trim() === ${q(text)} && e.getClientRects().length && !e.disabled && !e.closest('[hidden],[inert]'));
    if (matches.length === 1) matches[0].setAttribute('data-qa-click', '');
    return matches.length;
  })()`);
  check(found === 1, 'Expected one clickable ' + q(text) + ', found ' + found);
  try { await page.click(temporary); }
  finally { await page.evaluate(`document.querySelector('${temporary}')?.removeAttribute('data-qa-click')`); }
}

async function choose(page, id, item, parent = row(id)) {
  await click(page, `${parent} .settings-select > button`);
  await click(page, `[role="listbox"] [role="option"][data-id=${q(item)}]`);
}

async function setSwitch(page, selector, enabled) {
  await until(selector + ' loaded', () => ready(page, selector));
  if (await attr(page, selector, 'aria-checked') !== String(enabled)) await click(page, selector);
  await until(selector + ' saved as ' + enabled, async () =>
    await ready(page, selector) && await attr(page, selector, 'aria-checked') === String(enabled));
}

function routeUrl(route) {
  return extension + (route.includes('.html') ? route : 'settings.html' + (route ? '#' + route : ''));
}

async function locationIs(page, url) {
  await until('loaded ' + url, () => page.evaluate(`document.readyState === 'complete' && location.href === ${q(url)}`));
}

async function go(page, route) {
  const url = routeUrl(route);
  const result = await page.send('Page.navigate', { url });
  check(!result.errorText, 'Navigation failed: ' + result.errorText);
  await locationIs(page, url);
}

async function reload(page) {
  const old = await page.evaluate('performance.timeOrigin');
  await page.send('Page.reload', { ignoreCache: true });
  await until('new document after reload', () => page.evaluate(
    `performance.timeOrigin !== ${q(old)} && document.readyState === 'complete'`));
}

const ai = async page => (await A.stateOf(page)).ai;

async function seed(page, body) {
  const reply = await A.commandOf(page, body);
  check(reply?.ok === true, 'Fixture command failed: ' + body.type + ' (' + (reply?.error || 'missing reply') + ')');
  return reply;
}

async function host(page, endpoint, body) {
  return page.evaluate(`fetch(${q(apiOrigin + endpoint)}, ${q(body === undefined ? { cache: 'no-store' } : {
    method: 'POST', headers: { 'Content-Type': 'application/json' }, body: q(body),
  })}).then(async r => ({ status: r.status, body: await r.json() }))`);
}

function trace(page, name, log) {
  const requests = [];
  const byId = new Map();
  const network = new Map();
  page.listeners.push(({ method, params }) => {
    if (method === 'Runtime.exceptionThrown' || method === 'Runtime.consoleAPICalled' && ['error', 'assert'].includes(params.type) ||
        method === 'Log.entryAdded' && params.entry.level === 'error') {
      const error = params.exceptionDetails;
      const message = error?.exception?.description || error?.text || params.entry?.text ||
        params.args?.map(arg => arg.description || arg.value).join(' ');
      const requestId = params.entry?.networkRequestId;
      log.push({ name, targetId: page.targetId, method, message, source: params.entry?.source, requestId,
        url: params.entry?.url || network.get(requestId)?.url });
    }
    if (method === 'Network.requestWillBeSent') {
      network.set(params.requestId, { url: params.request.url, resourceType: params.type });
      const url = new URL(params.request.url);
      if (url.origin !== apiOrigin) return;
      let payload;
      try { payload = JSON.parse(params.request.postData); } catch { /* GET has no body. */ }
      const entry = { id: params.requestId, targetId: page.targetId, path: url.pathname,
        method: params.request.method, document: params.documentURL,
        operation: payload?.type || payload?.op || payload?.action };
      if (url.pathname === navigatePath) {
        entry.text = payload?.input;
        entry.disposition = payload?.disposition;
      }
      if (url.pathname === '/v1/settings-controls' && payload?.op === 'set_default_font_size') entry.px = payload.px;
      if (payload?.op === 'open_page') entry.destination = payload.target;
      if (payload?.type === 'ai_select_conversation') entry.conversationId = payload.id;
      if (page.expectedRejection === url.pathname) entry.expectedRejection = true;
      if (url.pathname === '/v1/newtab-search') entry.text = payload?.text;
      if (url.pathname === '/v1/shortcuts') {
        entry.recording = payload?.active;
        entry.expectedConflict = Boolean(page.expectedShortcutConflict) &&
          entry.operation === 'set' && payload?.command === page.expectedShortcutConflict;
      }
      requests.push(entry);
      byId.set(entry.id, entry);
    }
    if (method === 'Network.responseReceived' && byId.has(params.requestId)) {
      byId.get(params.requestId).status = params.response.status;
    }
    if (method === 'Network.responseReceivedExtraInfo' && byId.has(params.requestId)) {
      byId.get(params.requestId).status ??= params.statusCode;
    }
    if (method === 'Network.loadingFinished') {
      const event = byId.get(params.requestId);
      if (event?.path === navigatePath && event.method === 'POST' && event.disposition !== 'current') {
        void page.send('Network.getResponseBody', { requestId: params.requestId }).then(({ body, base64Encoded }) => {
          event.response = JSON.parse(base64Encoded ? Buffer.from(body, 'base64').toString('utf8') : body);
        }).catch(error => { event.responseError = error.message; });
      }
    }
    if (method === 'Network.loadingFailed' && byId.has(params.requestId)) {
      const event = byId.get(params.requestId);
      event.failure = params.errorText;
    }
    if (method === 'Network.loadingFailed' && page.traceNetworkFailures &&
        (!params.canceled || params.errorText !== 'net::ERR_ABORTED')) {
      const info = network.get(params.requestId);
      log.push({ name, targetId: page.targetId, method, message: params.errorText, source: 'network',
        requestId: params.requestId, url: info?.url, resourceType: info?.resourceType || params.type });
    }
  });
  return requests;
}

async function watchTarget(context, target, cdp, name, port = context.debug.port) {
  context.clients.push(cdp);
  cdp.targetId = target.id;
  cdp.commits = [];
  cdp.listeners.push(({ method, params }) => {
    if (method === 'Page.frameNavigated' && !params.frame.parentId) {
      cdp.commits.push({ url: params.frame.url, at: performance.now() });
    }
  });
  cdp.requests = trace(cdp, name, context.report.errors);
  cdp.closeTarget = async () => {
    try {
      const result = await fetch('http://127.0.0.1:' + port + '/json/close/' + encodeURIComponent(target.id),
        { signal: AbortSignal.timeout(3000) });
      check(result.ok, 'Could not close test tab ' + name);
      await until('test tab closed: ' + name, async () => !(await H.listTargets(port)).some(item => item.id === target.id));
    } finally { cdp.close(); }
  };
  try {
    await Promise.all(['Page.enable', 'Runtime.enable', 'Log.enable', 'Network.enable'].map(method => cdp.send(method)));
    await cdp.send('Emulation.setFocusEmulationEnabled', { enabled: true });
  } catch (error) {
    await cdp.closeTarget();
    throw error;
  }
  return cdp;
}

const settingsPath = '/v1/settings-controls';
const navigatePath = '/v1/newtab-navigate';
const newtabUrl = routeUrl('newtab.html');
const topbarUrl = id => extension + 'frame-shell.html?pane=topbar&win=' + id;
const hasTarget = item => item.webSocketDebuggerUrl && ['page', 'other'].includes(item.type);
const tabIds = win => win.tabs.map(tab => tab.id);
const baseUrl = url => url.split('#')[0];
const zoomLevel = Math.log(1.25) / Math.log(1.2);
const liveHistoryUrl = 'http://history-qa.example/real-alloy-visit';
const olderHistoryUrl = 'http://history-qa.example/older-visit';
const fontUrl = 'http://font-qa.example/plain';
const overrideUrl = 'http://zoom-override.example/plain';
const permOrigin = 'https://perm-qa.example';
const cookieFirst = 'https://cookie-first.example';
const cookieThird = 'https://cookie-third.example';
const webHosts = new Set(['history-qa.example', 'font-qa.example', 'zoom-override.example', 'nav-qa.example']);
const tlsHosts = new Set([permOrigin, cookieFirst, cookieThird].map(origin => new URL(origin).hostname));
// Public test-only key, pinned only by the isolated Debug launch. The proxy routes
// only the three matching .example hosts to the loopback TLS listener.
const fixtureSpki = 'F3eGGqWHV0klfqQQOnaCh8G5VMkKt7tdBkSAYhD4LKU=';
const fixtureTls = {
  key: `-----BEGIN PRIVATE KEY-----
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgDGgxK6nGoQ0T4oOf
IC9X52oceq1YSqLb52GgWPpHvomhRANCAAT/jfeJJQehgR8hjvU95+nZmm26BYQY
9MV5MAro1NcMRztzz9hTldGfLyqfSakEJ59sihnz5o0hB7F1nW8co6ET
-----END PRIVATE KEY-----`,
  cert: `-----BEGIN CERTIFICATE-----
MIIBmDCCAT2gAwIBAgIUCZyxbZwc6Ei0lEwyz+jXlgsA4KcwCgYIKoZIzj0EAwIw
GzEZMBcGA1UEAwwQTmFydSBpc29sYXRlZCBRQTAeFw0yMDAxMDEwMDAwMDBaFw00
MDAxMDEwMDAwMDBaMBsxGTAXBgNVBAMMEE5hcnUgaXNvbGF0ZWQgUUEwWTATBgcq
hkjOPQIBBggqhkjOPQMBBwNCAAT/jfeJJQehgR8hjvU95+nZmm26BYQY9MV5MAro
1NcMRztzz9hTldGfLyqfSakEJ59sihnz5o0hB7F1nW8co6ETo18wXTBGBgNVHREE
PzA9gg9wZXJtLXFhLmV4YW1wbGWCFGNvb2tpZS1maXJzdC5leGFtcGxlghRjb29r
aWUtdGhpcmQuZXhhbXBsZTATBgNVHSUEDDAKBggrBgEFBQcDATAKBggqhkjOPQQD
AgNJADBGAiEA5oGTACEQGVKo1IjXk5Y8mXwRrnzBAeAS00bQvxoGIsMCIQCiBoLy
3OKFZfQYAE+ijMEauggcBx/RCWUSU7/V/oWwxg==
-----END CERTIFICATE-----`,
};
const html = content => '<!doctype html><meta charset="utf-8"><link rel="icon" href="data:,">' + content;

function serveTlsFixture(context, req, res) {
  const host = req.headers.host || '';
  if (!tlsHosts.has(host) || req.method !== 'GET' || !req.url.startsWith('/')) return res.writeHead(400).end();
  const url = new URL(req.url, 'https://' + host);
  if (url.hostname !== host) return res.writeHead(400).end();
  const hadCookie = (req.headers.cookie || '').split('; ').includes('qa_third=seed');
  context.tlsRequests.push({ url: url.href, hadCookie });
  const headers = { 'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-store' };
  let body;
  if (url.origin === permOrigin) {
    if (url.pathname !== '/request') return res.writeHead(404).end();
    body = `<title>Permission QA</title>
      <button id="btn-notifications">Notifications</button>
      <button id="btn-camera">Camera</button>
      <button id="btn-microphone">Microphone</button>
      <button id="btn-geolocation">Geolocation</button>
      <button id="btn-clipboard">Clipboard</button>
      <output id="result"></output>
      <script>
        const out = document.querySelector('#result');
        const run = (name, request) => {
          document.querySelector('#btn-' + name).onclick = async () => {
            out.textContent = 'pending';
            try { out.textContent = await request(); }
            catch (error) { out.textContent = error.name; }
          };
        };
        const media = async constraints => {
          const stream = await navigator.mediaDevices.getUserMedia(constraints);
          stream.getTracks().forEach(track => track.stop());
          return 'granted';
        };
        run('notifications', () => Notification.requestPermission());
        run('camera', () => media({ video: true }));
        run('microphone', () => media({ audio: true }));
        run('geolocation', () => new Promise(resolve => navigator.geolocation.getCurrentPosition(
          position => resolve('granted:' + position.coords.latitude),
          error => resolve('err:' + error.code), { timeout: 5000 })));
        run('clipboard', async () => 'granted:' + typeof await navigator.clipboard.readText());
      </script>`;
  } else if (url.origin === cookieFirst) {
    const mode = url.searchParams.get('mode') === 'allow' ? 'allow' : 'block_all';
    body = '<title>First site</title><output id="cookie-result">pending</output><script>' +
      'addEventListener("message", e => { if (e.origin === ' + q(cookieThird) +
      ' && e.source === document.querySelector("iframe").contentWindow) document.querySelector("output").textContent = e.data; });' +
      '</script><iframe src="' + cookieThird + '/read?mode=' + mode + '"></iframe>';
  } else if (url.pathname === '/seed') {
    headers['Set-Cookie'] = 'qa_third=seed; Secure; SameSite=None; Path=/';
    body = '<title>Third site</title><output id="first-party"></output><script>' +
      'document.querySelector("output").textContent = String(document.cookie.includes("qa_third=seed"));</script>';
  } else {
    body = '<title>Third-party frame</title><script>parent.postMessage(String(document.cookie.includes("qa_third=seed")), ' +
      q(cookieFirst) + ');</script>';
  }
  res.writeHead(200, headers).end(html(body));
}

async function connectTarget(context, target, port) {
  context.connected ??= new Map();
  const key = port + '/' + target.id;
  if (!context.connected.has(key)) {
    const client = await H.Cdp.connect(target.webSocketDebuggerUrl, port);
    context.connected.set(key, await watchTarget(context, target, client, target.url, port));
  }
  return context.connected.get(key);
}

async function targetJournal(context, port) {
  context.targetJournals ??= new Map();
  if (!context.targetJournals.has(port)) {
    const response = await fetch('http://127.0.0.1:' + port + '/json/version', { signal: AbortSignal.timeout(2000) });
    check(response.ok, 'Browser target discovery endpoint is unavailable');
    const browser = await H.Cdp.connect((await response.json()).webSocketDebuggerUrl, port);
    context.clients.push(browser);
    const created = [];
    browser.listeners.push(({ method, params }) => {
      if (method === 'Target.targetCreated' && ['page', 'other'].includes(params.targetInfo.type)) {
        created.push(params.targetInfo.targetId);
      }
    });
    await browser.send('Target.setDiscoverTargets', { discover: true });
    context.targetJournals.set(port, created);
  }
  return context.targetJournals.get(port);
}

async function windowFrame(context, id, { privateWindow = false, port = context.debug.port } = {}) {
  const list = () => H.listTargets(port);
  const target = await until('topbar of Window ' + id, async () => (await list()).find(item =>
    hasTarget(item) && baseUrl(item.url).split('&private=')[0] === topbarUrl(id)));
  const page = await connectTarget(context, target, port);
  const born = await targetJournal(context, port);
  await until('frame IPC is ready', () => page.evaluate('typeof window.naruApi === "function"'));
  const snapshot = async () => {
    const reply = await host(page, '/v1/frame?pane=sidebar');
    assert.equal(reply.status, 200);
    const win = reply.body.window;
    assert.equal(win?.window_id, id);
    assert.equal(win.is_private, privateWindow);
    assert.equal(win.is_app_window, false);
    assert.ok(Array.isArray(win.tabs));
    return win;
  };
  const action = async payload => {
    const reply = await host(page, '/v1/frame', { ...payload, window_id: id });
    assert.equal(reply.status, 200, q(payload));
    assert.equal(reply.body.ok, true, q(reply.body));
  };
  const targets = async () => (await list()).filter(hasTarget);
  const inventory = async () => ({
    at: performance.now(), eventIndex: born.length,
    win: await snapshot(),
    targets: await targets(),
  });
  const createdSince = before => [...new Set(born.slice(before.eventIndex))]
    .filter(id => !before.targets.some(target => target.id === id));
  const unchanged = async (before, { expectedCreated = [] } = {}) => {
    const after = await inventory();
    assert.deepEqual(tabIds(after.win), tabIds(before.win), 'Unexpected host tabs');
    assert.deepEqual(after.targets.map(t => t.id).sort(), before.targets.map(t => t.id).sort(),
      'Unexpected CDP targets or windows');
    assert.deepEqual(after.win.tabs.map(t => t.url), before.win.tabs.map(t => t.url), 'Unexpected tab navigation');
    assert.equal(after.win.active_tab_id, before.win.active_tab_id, 'Unexpected tab activation');
    assert.ok(createdSince(before).every(id => expectedCreated.includes(id)), 'Unexpected transient tab or window');
  };
  async function active(url, before, existing) {
    const matchesUrl = typeof url === 'function' ? url : value => value === url;
    const selected = await until('active tab in Window ' + id + ' at ' + String(url), async () => {
      const win = await snapshot();
      const tab = win.tabs.find(t => t.id === win.active_tab_id && !t.sleeping);
      if (!tab || !matchesUrl(tab.url)) return false;
      const matches = (await targets()).filter(t => t.url === tab.url && (existing
        ? t.id === existing.page.targetId : !before.targets.some(previous => previous.id === t.id)));
      return matches.length === 1 && { win, tab, target: matches[0] };
    });
    check(Number.isSafeInteger(selected.tab.id) && selected.tab.browser_id > 0, 'Missing real host browser ID');
    check(selected.tab.url !== 'about:blank', 'Unexpected blank destination');
    const expectedTabs = existing ? tabIds(before.win) : [...tabIds(before.win), selected.tab.id];
    assert.deepEqual(tabIds(selected.win).slice().sort((a, b) => a - b), expectedTabs.sort((a, b) => a - b));
    const expectedTargets = before.targets.map(t => t.id);
    if (!existing) expectedTargets.push(selected.target.id);
    assert.deepEqual((await targets()).map(t => t.id).sort(), expectedTargets.sort(), 'Unexpected CDP tabs or windows');
    assert.ok(createdSince(before).every(id => !existing && id === selected.target.id), 'Unexpected transient tab or window');
    if (existing) assert.equal(selected.tab.id, existing.id, 'Host did not reuse the tab');
    const client = existing?.page ?? await connectTarget(context, selected.target, port);
    await locationIs(client, selected.tab.url);
    assert.ok(!client.commits.some(commit => commit.at >= before.at && commit.url === 'about:blank'), 'Committed blank destination');
    return { id: selected.tab.id, page: client, url: selected.tab.url, win: selected.win };
  }
  async function create(url = newtabUrl) {
    const before = await inventory();
    await action({ action: 'create_tab', url, activate: true });
    return active(url, before);
  }
  async function open(route) {
    const before = await inventory();
    const url = routeUrl(route);
    check(!before.win.tabs.some(t => baseUrl(t.url) === baseUrl(url)), 'Test setup already has ' + url);
    await action({ action: 'open_naru_page', page: route });
    return active(url, before);
  }
  async function close(tab) {
    await action({ action: 'close_tab', tab_id: tab.id });
    await until('host and CDP tab closed', async () =>
      !(await snapshot()).tabs.some(t => t.id === tab.id) && !(await targets()).some(t => t.id === tab.page.targetId));
    tab.page.close();
  }
  async function closeWindow() {
    try { await action({ action: 'close_window' }); }
    catch (error) { if (error.message !== 'debugger closed') throw error; }
    await until('Window ' + id + ' closed', async () => !(await targets()).some(item => item.id === page.targetId));
  }
  await snapshot();
  return { id, page, action, snapshot, targets, inventory, unchanged, createdSince, active, create, open, close, closeWindow };
}

async function assertQuiet(page, ignored = '') {
  const errors = await page.evaluate(`[...document.querySelectorAll('.settings-row-error,.is-error,[data-state="error"]')]
    .filter(el => el.getClientRects().length && el.textContent.trim() && !el.matches(${q(ignored || ':not(*)')}))
    .map(el => el.textContent.trim())`);
  assert.deepEqual(errors, [], 'Visible inline errors');
}

async function inputText(page, selector, text) {
  const expected = text ? String(text) : '';
  let actual;
  for (let attempt = 0; attempt < 2; attempt += 1) {
    await click(page, selector);
    await chord(page, { ctrl: true, key: 'a', code: 'KeyA', vk: 65 });
    if (expected) await page.send('Input.insertText', { text: expected });
    else await page.key('Backspace', 'Backspace', 8);
    actual = await value(page, selector);
    if (actual === expected) break;
  }
  assert.equal(actual, expected, 'Input value for ' + selector);
}

async function selectNative(page, selector, wanted) {
  await until('native select ' + selector, () => ready(page, selector));
  const state = await page.evaluate(`(() => {
    const el = document.querySelector(${q(selector)});
    return { index: el.selectedIndex, options: [...el.options].map(o => o.value) };
  })()`);
  const index = state.options.indexOf(String(wanted));
  check(index >= 0, 'Missing option ' + wanted + ' for ' + selector);
  if (index === state.index) return;
  await click(page, selector);
  const down = index > state.index;
  for (let n = 0; n < Math.abs(index - state.index); n++) {
    await page.key(down ? 'ArrowDown' : 'ArrowUp', down ? 'ArrowDown' : 'ArrowUp', down ? 40 : 38);
  }
  await page.key('Enter', 'Enter', 13);
  await until('native selection committed: ' + wanted, async () =>
    await ready(page, selector) && await value(page, selector) === String(wanted));
}

async function controls(page, op, fields = {}) {
  const reply = await host(page, settingsPath, { op, ...fields });
  assert.equal(reply.status, 200, q(reply.body));
  assert.equal(reply.body.ok, true, q(reply.body));
  return reply.body;
}

async function posted(page, mark, endpoint, operation, status = 200) {
  const matching = () => page.requests.slice(mark).filter(event =>
    event.path === endpoint && event.method === 'POST' && (!operation || event.operation === operation));
  await until('reply to ' + (operation || endpoint), () => matching().some(event => event.status !== undefined));
  assert.deepEqual(matching().map(event => event.status), [status], 'Unexpected writes to ' + endpoint);
  return matching()[0];
}

async function offlineHttps(context, page, fixture, { continuePatterns = [], beforeRelease } = {}) {
  const hits = [];
  page.listeners.push(({ method, params }) => {
    if (method !== 'Fetch.requestPaused') return;
    const url = new URL(params.request.url);
    const isBing = url.origin === 'https://www.bing.com';
    void (async () => {
      if (beforeRelease && params.resourceType === 'Document') await beforeRelease(url);
      if (!isBing) {
        await page.send('Fetch.continueRequest', { requestId: params.requestId });
        return;
      }
      const result = fixture(url);
      const record = { url: url.href, resourceType: params.resourceType };
      hits.push(record);
      const body = result ?? '';
      await page.send('Fetch.fulfillRequest', {
        requestId: params.requestId, responseCode: body ? 200 : 204,
        responseHeaders: [{ name: 'Content-Type', value: 'text/html; charset=utf-8' },
          { name: 'Cache-Control', value: 'no-store' }],
        body: Buffer.from(body).toString('base64'),
      });
      record.fulfilled = true;
    })().catch(error => {
      context.report.errors.push({ targetId: page.targetId,
        method: isBing ? 'Fetch.fulfillRequest' : 'Fetch.continueRequest', url: url.href, message: error.message });
    });
  });
  const patterns = [
    { urlPattern: 'https://www.bing.com/*', requestStage: 'Request' },
    ...continuePatterns.map(urlPattern => ({ urlPattern, requestStage: 'Request' })),
  ];
  await page.send('Fetch.enable', { patterns });
  return hits;
}

async function e10Shot(context, page, name) {
  await assertQuiet(page);
  await metrics(page, wide);
  return shot(context, page, name, wide);
}

function metrics(page, size, color = 'light') {
  return Promise.all([
    page.send('Emulation.setDeviceMetricsOverride', { ...size, deviceScaleFactor: 1.5, mobile: false }),
    page.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: color }] }),
  ]);
}

async function shot(context, page, name, size) {
  const capture = () => page.send('Page.captureScreenshot',
    { format: 'png', captureBeyondViewport: false, fromSurface: true }, 15_000);
  let image;
  try { image = await capture(); } catch (error) {
    if (!error.message.includes('CDP timeout')) throw error;
    image = await capture();
  }
  const png = Buffer.from(image.data, 'base64');
  const geometry = [png.readUInt32BE(16), png.readUInt32BE(20)];
  assert.deepEqual(geometry, [size.width * 1.5, size.height * 1.5], 'Screenshot dimensions');
  const file = writeArtifact(context, name + '.png', png);
  context.report.screenshots.push({ file, width: geometry[0], height: geometry[1], capture: 'viewport' });
  return file;
}

function measure(page, scope = '.settings-content', inView = false) {
  return page.evaluate(`(async () => {
    await document.fonts.ready;
    await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
    const identity = e => ({ tag: e.localName, class: e.getAttribute('class') || '', id: e.id || '',
      row: e.closest('[data-settings-row]')?.dataset.settingsRow || null });
    const box = e => {
      if (!e) return null;
      const r = e.getBoundingClientRect(), css = getComputedStyle(e);
      return { ...identity(e), x: r.x, y: r.y, width: r.width, height: r.height, maxWidth: css.maxWidth,
        radius: css.borderRadius, cornerShape: css.getPropertyValue('corner-shape').trim(),
        scrollWidth: e.scrollWidth, clientWidth: e.clientWidth };
    };
    const one = selector => document.querySelector(selector);
    const visible = e => {
      if (!e.getClientRects().length || getComputedStyle(e).visibility !== 'visible' ||
          e.closest('[hidden],[inert],[aria-hidden="true"],.ui-sr-only')) return false;
      for (let p = e; p; p = p.parentElement) {
        if (p.matches('details:not([open])') && !p.querySelector(':scope > summary')?.contains(e)) return false;
      }
      return true;
    };
    const clientBounds = e => {
      const r = e.getBoundingClientRect();
      return { left: r.left + e.clientLeft, top: r.top + e.clientTop,
        right: r.left + e.clientLeft + e.clientWidth, bottom: r.top + e.clientTop + e.clientHeight };
    };
    const over = (rects, bounds, axis) => {
      const [start, end] = axis === 'x' ? ['left', 'right'] : ['top', 'bottom'];
      return Math.max(0, ...rects.map(r => Math.max(bounds[start] - r[start], r[end] - bounds[end])));
    };
    // A scrollport can hide rows until they are scrolled into view. Only a focused
    // sample is required to fit its scrollport on both axes at the time of capture.
    const clips = (e, style, axis) => {
      const overflow = axis === 'x' ? style.overflowX : style.overflowY;
      return /^(hidden|clip)$/.test(overflow) || ${inView} && /^(auto|scroll)$/.test(overflow);
    };
    const main = one('.settings-content'), nav = one('.settings-rail-nav');
    const scroller = one('.settings-scroller');
    const viewport = { left: 0, right: innerWidth, top: 0, bottom: innerHeight };
    const root = one(${q(scope)});
    const nodes = root ? [root, ...root.querySelectorAll('*')].filter(visible) : [];
    const clipped = [], observations = [], controls = [];
    let measuredRadios = 0;
    for (const e of nodes) {
      for (const node of e.childNodes) {
        if (node.nodeType !== Node.TEXT_NODE || !node.data.trim()) continue;
        const range = document.createRange();
        range.setStart(node, node.data.length - node.data.trimStart().length);
        range.setEnd(node, node.data.trimEnd().length);
        const rects = [...range.getClientRects()].filter(r => r.width && r.height);
        if (!rects.length) continue;
        let ellipsisElement, visibleX;
        for (let parent = e; parent; parent = parent.parentElement) {
          const style = getComputedStyle(parent);
          if (!parent.clientWidth || !parent.clientHeight) continue;
          const bounds = clientBounds(parent);
          for (const axis of ['x', 'y']) {
            if (!clips(parent, style, axis)) continue;
            const outsideEllipsis = axis === 'x' && ellipsisElement && parent !== ellipsisElement;
            const pixels = over(outsideEllipsis ? [visibleX] : rects, bounds, axis);
            if (!pixels) continue;
            const ellipsis = style.textOverflow === 'ellipsis';
            const intended = axis === 'x' && !ellipsisElement && parent.matches('.skills-desc') && ellipsis &&
              style.whiteSpace === 'nowrap' && location.hash === '#plugins/skills';
            if (intended) {
              ellipsisElement = parent;
              const rect = e.getBoundingClientRect();
              visibleX = { left: Math.max(rect.left, bounds.left), right: Math.min(rect.right, bounds.right) };
            }
            // Range reports font extents and fractional positions. Client sizes
            // are rounded integers, and a button's line box can be taller than its ink.
            const shortButtonLine = axis === 'y' && parent === e &&
              e.matches('.settings-select > button > span') && style.whiteSpace === 'nowrap';
            const tolerance = shortButtonLine ? 2 : 1;
            const issue = { text: node.data, element: identity(e), clippingAncestor: identity(parent),
              axis, pixels, ellipsis };
            if (intended || pixels <= tolerance) {
              observations.push({ ...issue, reason: intended ? 'skills-list-ellipsis' : 'range-rounding' });
            } else {
              clipped.push(issue);
            }
          }
        }
      }
      const radioSample = ${inView} && e.matches('[role="radiogroup"] > [role="radio"]');
      if (!radioSample && !e.matches('.settings-select > button, .settings-select [role="option"]:focus')) continue;
      const rect = e.getBoundingClientRect();
      if (radioSample && rect.width > 0 && rect.height > 0) measuredRadios++;
      for (let parent = e.parentElement; parent; parent = parent.parentElement) {
        const style = getComputedStyle(parent);
        const bounds = clientBounds(parent);
        for (const axis of ['x', 'y']) {
          const pixels = over([rect], bounds, axis);
          if (clips(parent, style, axis) && pixels > 1) {
            controls.push({ text: e.textContent, element: identity(e), clippingAncestor: identity(parent),
              axis, pixels, ellipsis: style.textOverflow === 'ellipsis' });
          }
        }
      }
      const onScreen = scroller && ['x', 'y'].every(axis =>
        over([rect], viewport, axis) <= 1 && over([rect], clientBounds(scroller), axis) <= 1);
      if (${inView} || onScreen) {
        const hit = document.elementFromPoint(rect.x + rect.width / 2, rect.y + rect.height / 2);
        if (!e.contains(hit)) {
          const cover = hit?.getBoundingClientRect();
          controls.push({ text: e.textContent, element: identity(e), coveredBy: hit ? identity(hit) : null,
            axes: ['x', 'y'], overlapPixels: cover ? [
              Math.min(cover.right, rect.right) - Math.max(cover.left, rect.left),
              Math.min(cover.bottom, rect.bottom) - Math.max(cover.top, rect.top),
            ] : null, ellipsis: getComputedStyle(e).textOverflow === 'ellipsis' });
        }
      }
    }
    const rowEdges = (card, style) => {
      const children = [...card.children].filter(child => !child.hidden);
      return [['first', children[0], ['borderTopLeftRadius', 'borderTopRightRadius']],
        ['last', children.at(-1), ['borderBottomLeftRadius', 'borderBottomRightRadius']]]
        .filter(([, child]) => child?.matches('.ui-settings-row,.ui-settings-row-btn') && visible(child))
        .map(([edge, child, corners]) => {
          const css = getComputedStyle(child);
          return { edge, ...identity(child), radii: corners.map(corner => css[corner]),
            cardRadii: corners.map(corner => style[corner]), backgroundClip: css.backgroundClip,
            cornerShape: css.getPropertyValue('corner-shape').trim() };
        });
    };
    const notes = nodes.filter(e => e.matches('.ui-settings-row-desc,.settings-note,.skills-desc'));
    const palette = one('link[data-dark-palette]');
    return {
      viewport: [innerWidth, innerHeight], dpr: devicePixelRatio,
      dark: matchMedia('(prefers-color-scheme: dark)').matches,
      darkPaletteApplied: palette ? matchMedia(palette.media).matches : null,
      titleText: (one('.settings-content-title') || main?.querySelector('h1,h2,h3'))?.textContent.trim(),
      documentWidth: document.documentElement.scrollWidth,
      rail: box(one('.settings-rail')), frame: box(one('.settings-frame')), main: box(main),
      topic: one('.settings-topic[aria-current="location"]')?.dataset.topic,
      groups: [...document.querySelectorAll('.settings-rail-group:not([hidden])')].map(e => e.dataset.group),
      directory: box(one('.settings-directory-toggle')),
      contentWidth: scroller && scroller.clientWidth - parseFloat(getComputedStyle(scroller).paddingInlineEnd),
      wide: main?.classList.contains('settings-content-wide'),
      scroller: box(scroller), nav: box(nav),
      navUnscrolled: !!nav && nav.scrollTop === 0 && nav.scrollHeight <= nav.clientHeight + 1,
      extensionLink: box(one('.settings-rail-extension')),
      title: box(one('.settings-content-title')),
      cards: [...document.querySelectorAll('.settings-content .ui-settings-card, .settings-content-section > .settings-control-row')]
        .filter(visible).map(e => ({ ...box(e), edges: rowEdges(e, getComputedStyle(e)) })),
      row: box(one('.settings-content .settings-control-row')), control: box(one('.settings-content .ui-settings-row-ctrl')),
      track: box(one('.settings-content .settings-toggle')), thumb: box(one('.settings-content .settings-toggle-thumb')),
      scopeFound: !!root, clipped, observations, controls, measuredRadios, emptyDescriptions: notes.filter(e => !e.textContent.trim()).map(e =>
        ({ cls: e.className, row: e.closest('[data-settings-row]')?.dataset.settingsRow || null, visible: !!visible(e) })),
      rowErrors: [...document.querySelectorAll('.settings-row-error,.notice.is-error,[role="alert"]')]
        .filter(e => visible(e) && e.textContent.trim()).map(e => e.textContent.trim().slice(0, 150)),
    };
  })()`);
}

const closeTo = (actual, wanted, tolerance = 1) => Number.isFinite(actual) && Math.abs(actual - wanted) <= tolerance;
const isCardCurve = shape => /^(?:superellipse\(\s*1\.4\s*\)|1\.4)$/.test(shape);

function recordLayout(detail, result) {
  detail.layout = result;
  detail.cardRadius = result.cards.map(({ tag, id, row, radius }) => ({ tag, id, row, radius }));
  detail.cardCurve = result.cards.map(({ tag, id, row, cornerShape, edges }) => ({ tag, id, row, cornerShape, edges }));
}

function layoutFailures(m, size, color, id) {
  const issues = [];
  if (m.viewport[0] !== size.width || m.viewport[1] !== size.height || m.dpr !== 1.5) issues.push('viewport / DPR');
  if (m.dark !== (color === 'dark') ||
      m.darkPaletteApplied !== null && m.darkPaletteApplied !== m.dark) issues.push('color scheme / palette');
  if (!m.rail || !closeTo(m.rail.width, size.width) || !closeTo(m.rail.x, 0) || !closeTo(m.rail.y, 0) ||
      !m.nav || m.rail.scrollWidth > m.rail.clientWidth || !m.directory?.width ||
      m.groups.length !== 1 || m.groups[0] !== m.topic) issues.push('settings topic bar and active group');
  if (id === 'developers' && (!m.navUnscrolled || !m.extensionLink ||
      m.extensionLink.y + m.extensionLink.height > size.height)) issues.push('developers rail clipped');
  if (!m.frame || !closeTo(parseFloat(m.frame.radius), 0) || !closeTo(m.frame.x, 0) ||
      !closeTo(m.frame.y, m.rail?.height) || !closeTo(m.frame.width, size.width) ||
      !closeTo(m.frame.height + m.frame.y, size.height)) issues.push('outer frame geometry');
  if (!m.main || !m.wide && (!closeTo(parseFloat(m.main.maxWidth), 864) ||
      !closeTo(m.main.width, Math.min(864, m.contentWidth)))) issues.push('content width');
  if (m.cards.some(card => !closeTo(parseFloat(card.radius), 10, 0.05))) issues.push('card radius');
  if (m.cards.some(card => !isCardCurve(card.cornerShape))) issues.push('card corner-shape');
  if (m.cards.some(card => card.edges.some(edge => !isCardCurve(edge.cornerShape) ||
      edge.backgroundClip !== 'padding-box' || edge.radii.some((radius, i) => radius !== edge.cardRadii[i])))) {
    issues.push('card edge radius / background clipping');
  }
  if (['general', 'appearance', 'privacy', 'agents', 'developers', 'passwords'].includes(id) && !m.cards.length) {
    issues.push('missing card');
  }
  if (id === 'passwords' && size.width === 1280 &&
      (!closeTo(m.rail?.width, size.width, 0.05) || !closeTo(m.main?.width, 864, 0.05) || m.topic !== 'shield')) {
    issues.push('password settings topic / content width');
  }
  if (m.track && (!closeTo(m.track.width, 38) || !closeTo(m.track.height, 22) ||
      !closeTo(m.thumb?.width, 16) || !closeTo(m.thumb?.height, 16))) issues.push('switch track / thumb geometry');
  if (m.documentWidth > size.width || [m.frame, m.scroller, m.main].some(b => b && b.scrollWidth > b.clientWidth)) {
    issues.push('horizontal overflow');
  }
  if (m.clipped.length) issues.push('clipped text');
  if (m.controls.length) issues.push('clipped or covered control');
  if (m.emptyDescriptions.length) issues.push('empty descriptions');
  if (m.rowErrors.length) issues.push('visible errors');
  return issues;
}

async function capture(context, page, id, name, size, color, detail) {
  await metrics(page, size, color);
  const result = await measure(page);
  const issues = layoutFailures(result, size, color, id);
  recordLayout(detail, result);
  detail.issues = issues;
  detail.screenshot = await shot(context, page, name, size);
  check(issues.length === 0, issues.join(', '));
}

async function scrollTo(page, selector, block = 'center') {
  await until('rendered ' + selector, () => ready(page, selector));
  await page.evaluate(`document.querySelector(${q(selector)}).scrollIntoView({ block: ${q(block)}, inline: 'nearest' })`);
}

function assertReadable(m, name) {
  check(m.scopeFound && !m.clipped.length && !m.controls.length, 'Clipped or covered text/control: ' + name);
}

async function test(context, [id, basis, wording, route, effect, recovery], run) {
  const item = { id, basis, wording, route, effect, recovery, status: 'failed', detail: {} };
  context.report.checks.push(item);
  try {
    await run(item.detail);
    item.status = 'passed';
    console.log('PASS ' + id);
  } catch (error) {
    item.reason = error.message;
    console.error('FAIL ' + id + ' ' + item.reason);
  }
  return item.status === 'passed';
}

function checkCase(context, id, wording, route, effect, recovery, run, basis = 'Astra E2/E3 · 판결 #6 §4') {
  return test(context, [id, basis, wording, route, effect, recovery], run);
}

async function narrowAgentChecks(context, page, fixture, detail) {
  const tabRow = '[data-settings-row="tab-change-chat"]';
  const modeRow = '[data-settings-row="default-permission-mode"]';
  const dialog = 'dialog.settings-dialog[open]';
  const tabKey = 'naru.panel.tabChange';
  const tabLabels = { keep: '현재 대화 유지', new: '탭마다 새 대화' };
  const modeLabels = { 'read-only': '읽기 전용', guard: '가드', 'full-access': '전체 접근' };
  const tabSetting = () => fixture.evaluate(`chrome.storage.local.get(${q(tabKey)})`);
  const modeSetting = async () =>
    (await seed(fixture, { type: 'ai_permission_settings_get' })).settings.default_permission_mode;
  const selected = selector => selector + ' [role="radiogroup"] > [role="radio"][aria-checked="true"]';
  const expectRadio = (selector, wanted) => until('selected and tabbable radio ' + wanted, async () => {
    const radio = selected(selector);
    return await ready(page, radio) && await count(page, radio) === 1 &&
      await attr(page, radio, 'tabindex') === '0' && await label(page, radio) === wanted;
  });
  const arrow = async (selector, from, key) => {
    await expectRadio(selector, from);
    check(await page.evaluate(`(() => {
      const radio = document.querySelector(${q(selected(selector))});
      radio.focus();
      return document.activeElement === radio;
    })()`), 'Could not focus the selected radio: ' + from);
    await page.key(key, key, key === 'ArrowRight' ? 39 : 37);
  };
  await go(page, 'agents');
  const originalTab = await tabSetting();
  const originalMode = await modeSetting();
  const tabBefore = originalTab[tabKey] === 'new' ? 'new' : 'keep';
  const tabAfter = tabBefore === 'keep' ? 'new' : 'keep';
  assert.ok(Object.hasOwn(modeLabels, originalMode), 'Unexpected initial permission mode');
  const modeAfter = originalMode === 'read-only' ? 'guard' : 'read-only';
  const modeKey = originalMode === 'guard' ? 'ArrowLeft' : 'ArrowRight';
  const tabDetail = detail.tabChangeChat = { before: tabBefore };
  const modeDetail = detail.defaultPermissionMode = { before: originalMode };
  const samples = [[tabRow, tabDetail, 2], [modeRow, modeDetail, 3]];
  try {
    await expectRadio(tabRow, tabLabels[tabBefore]);
    await expectRadio(modeRow, modeLabels[originalMode]);
    await scrollTo(page, tabRow, 'start');
    for (const [selector, evidence] of samples) {
      await scrollTo(page, selector, 'nearest');
      evidence.layout = await measure(page, selector, true);
    }
    detail.agentsScreenshot = await shot(context, page, 'agents-narrow', narrow);
    for (const [selector, { layout }, options] of samples) {
      assertReadable(layout, selector);
      assert.equal(layout.measuredRadios, options, 'Missing visible radio controls: ' + selector);
      assert.deepEqual(layout.viewport, [narrow.width, narrow.height]);
      assert.equal(layout.documentWidth, 720, 'Narrow document has horizontal overflow');
      assert.equal(layout.scroller.scrollWidth, layout.scroller.clientWidth, 'Settings scroller has horizontal overflow');
    }

    await arrow(tabRow, tabLabels[tabBefore], 'ArrowRight');
    await expectRadio(tabRow, tabLabels[tabAfter]);
    tabDetail.saved = (await tabSetting())[tabKey];
    assert.equal(tabDetail.saved, tabAfter);
    await arrow(tabRow, tabLabels[tabAfter], 'ArrowLeft');
    await expectRadio(tabRow, tabLabels[tabBefore]);
    assert.equal((await tabSetting())[tabKey], tabBefore);

    await arrow(modeRow, modeLabels[originalMode], modeKey);
    await expectRadio(modeRow, modeLabels[modeAfter]);
    modeDetail.saved = await modeSetting();
    assert.equal(modeDetail.saved, modeAfter);
    await arrow(modeRow, modeLabels[modeAfter], modeAfter === 'guard' ? 'ArrowRight' : 'ArrowLeft');
    await until('full access confirmation', () => ready(page, dialog));
    modeDetail.confirmation = await label(page, dialog + ' h2');
    assert.equal(modeDetail.confirmation, '전체 접근을 켤까요?');
    await page.key('Escape', 'Escape', 27);
    await until('full access confirmation dismissed', async () => !await ready(page, dialog));
    await expectRadio(modeRow, modeLabels[modeAfter]);
    modeDetail.afterCancel = await modeSetting();
    assert.equal(modeDetail.afterCancel, modeAfter, 'Cancelling full access changed the permission mode');
    if (originalMode !== 'full-access') {
      await arrow(modeRow, modeLabels[modeAfter], modeKey === 'ArrowRight' ? 'ArrowLeft' : 'ArrowRight');
      await expectRadio(modeRow, modeLabels[originalMode]);
      assert.equal(await modeSetting(), originalMode);
    }
  } finally {
    try {
      if (Object.hasOwn(originalTab, tabKey)) {
        if ((await tabSetting())[tabKey] !== originalTab[tabKey]) {
          await fixture.evaluate(`chrome.storage.local.set(${q(originalTab)})`);
        }
      } else {
        await fixture.evaluate(`chrome.storage.local.remove(${q(tabKey)})`);
      }
      assert.deepEqual(await tabSetting(), originalTab, 'Original tab-change setting was not restored');
      tabDetail.restored = true;
    } finally {
      if (await modeSetting() !== originalMode) {
        await seed(fixture, { type: 'ai_permission_settings_set', default_permission_mode: originalMode });
        await reload(page);
      } else if (await ready(page, dialog)) {
        await page.key('Escape', 'Escape', 27);
      }
      assert.equal(await modeSetting(), originalMode, 'Original permission mode was not restored');
      modeDetail.restored = true;
    }
  }
}

async function visualChecks(context, page, fixture) {
  for (const [id, title, marker, url] of pages) {
    const name = id.replaceAll('/', '-');
    for (const theme of darkPages.has(id) ? ['light', 'dark'] : ['light']) {
      await checkCase(context, 'visual-' + name + '-' + theme, title, url || '#' + id,
        '실제 렌더링과 CSS 실측', '가로 넘침·잘림·빈 설명·오류 검사', async detail => {
          if (url) {
            await page.send('Page.navigate', { url: routeUrl(id) });
            await locationIs(page, routeUrl(url));
          } else {
            await go(page, id);
          }
          await until('page marker ' + marker, () => count(page, marker));
          await until('view left loading state', () => page.evaluate(
            `![...document.querySelectorAll('.settings-content [role="status"]')].some(e =>
              !e.hidden && e.getClientRects().length && e.textContent.trim() === '불러오는 중입니다.')`));
          const heading = await page.evaluate(
            `[...document.querySelectorAll('.settings-content :is(h1,h2,h3)')].some(e => e.textContent.trim().includes(${q(title)}))`);
          detail.expectedHeading = title;
          detail.headingFound = heading;
          await page.evaluate(`document.querySelector('.settings-scroller').scrollTop = 0;
            document.querySelector('.settings-rail-nav').scrollTop = 0`);
          await capture(context, page, id, name + '-' + theme, wide, theme, detail);
          check(heading, 'Expected product heading not found: ' + title);
        }, 'Astra B1–B3 · E2 · 판결 #8 §1–3');
    }
  }

  await checkCase(context, 'visual-narrow', '개발자 / 에이전트', '#developers · #agents', '720×860에서 레일 유지 및 라디오 키보드 조작',
    '가로 넘침과 잘림 0건, 설정 변경 및 복원', async detail => {
      try {
        await go(page, 'developers');
        await capture(context, page, 'developers', 'settings-narrow', narrow, 'light', detail);
        await narrowAgentChecks(context, page, fixture, detail);
      } finally { await metrics(page, wide); }
    }, 'Astra B1 · E2 · 최종 판정 #3');

  await checkCase(context, 'visual-select-values', '도구 권한 / MCP 설정 안내', '#agents · #developers',
    '스크롤 후 도구 권한과 펼친 MCP 설정 안내 읽기', '라이트·다크에서 글자 잘림과 컨트롤 가림 0건', async detail => {
      const failures = [];
      const verify = async (name, probe) => {
        try { await probe(); }
        catch (error) { failures.push(name + ': ' + error.message); }
      };
      for (const theme of ['light', 'dark']) {
        const sample = detail[theme] = {};
        await verify(theme + ' tool-permissions', async () => {
          await metrics(page, wide, theme);
          await go(page, 'agents');
          const tools = row('tool-permissions') + ' .settings-select > button';
          await scrollTo(page, tools);
          sample.tools = await measure(page, tools, true);
          sample.toolValue = await label(page, tools + ' > span');
          sample.toolScreenshot = await shot(context, page, 'agents-tool-permissions-' + theme, wide);
          assert.equal(sample.toolValue, '확인');
          assertReadable(sample.tools, 'tool-permissions');
        });
        await verify(theme + ' external-mcp-config', async () => {
          await metrics(page, wide, theme);
          await go(page, 'developers');
          const summary = row('external-mcp-config');
          const disclosure = `details:has(> ${summary})`;
          const client = disclosure + ' .settings-select > button';
          check(await attr(page, disclosure, 'open') === null, 'MCP disclosure must start closed');
          await click(page, summary);
          try {
            await scrollTo(page, client);
            sample.mcp = await measure(page, disclosure, true);
            sample.mcpValue = await label(page, client + ' > span');
            sample.mcpScreenshot = await shot(context, page, 'developers-mcp-open-' + theme, wide);
            assert.equal(sample.mcpValue, '일반');
            assertReadable(sample.mcp, 'open MCP disclosure');
          } finally { await click(page, summary); }
        });
      }
      check(!failures.length, failures.join(', '));
    }, 'Astra 판결 #9 §A');

  await checkCase(context, 'settings-rail', '메모리 / 상황 인식 / 스킬 / MCP 서버', '#general → #memory → #plugins',
    '설정 주제와 전체 항목, 메모리 및 플러그인 탐색', '뒤로 가기와 삭제된 항목 검색 결과 0회', async detail => {
      await go(page, 'general');
      check(await attr(page, rail('memory'), 'aria-expanded') === 'false', 'Memory was expanded outside its routes');
      await click(page, '.settings-directory-toggle');
      const names = await page.evaluate(`[...document.querySelectorAll('.settings-rail-group > .settings-rail-link')]
        .filter(e => e.getClientRects().length).map(e => e.textContent.trim())`);
      assert.deepEqual(names, ['기본 및 시작', '화면 및 모양', '미니 팝업', '방패 및 개인정보', '비밀번호 금고',
        'AI 모델', '에이전트 및 권한', '보관된 대화', '프로젝트', '루틴', '기억 및 컨텍스트',
        '스킬 및 MCP', '채널', 'CLI 및 개발자', '확장 프로그램']);
      await click(page, rail('memory'));
      await locationIs(page, routeUrl('memory'));
      assert.equal(await attr(page, '.settings-directory-toggle', 'aria-expanded'), 'false');
      assert.equal(await attr(page, '.settings-topic[aria-current]', 'data-topic'), 'workspace');
      const tree = '.settings-memory-tree';
      const children = await page.evaluate(`[...document.querySelectorAll('${tree} .settings-rail-link')]
        .map(e => e.textContent.trim())`);
      assert.deepEqual(children, ['개요', '기록', '상황 인식', '설정']);
      check(await attr(page, tree, 'aria-hidden') === 'false' &&
        await attr(page, '.settings-memory-promoted', 'aria-hidden') === 'true', 'Expanded memory tree has duplicate context entry');
      await click(page, rail('plugins'));
      await locationIs(page, routeUrl('plugins/skills'));
      await textClick(page, '.settings-tabs a', 'MCP 서버');
      await locationIs(page, routeUrl('plugins/mcp'));
      await page.evaluate('history.back()');
      await locationIs(page, routeUrl('plugins/skills'));
      const dropped = ['Lasso', 'Experimental', '크레딧'];
      for (const query of dropped) {
        await page.typeInto('input[aria-label="설정 검색"]', query);
        await until('no result for removed item ' + query, () => ready(page, '.settings-search-empty'));
        check(await count(page, '.settings-search-option') === 0, 'Removed item appears in settings search');
      }
      await page.key('Escape', 'Escape', 27);
      Object.assign(detail, { names, memoryChildren: children, pluginTabs: ['스킬', 'MCP 서버'], dropped });
    }, 'Astra B1–B3 · E2');

  await checkCase(context, 'settings-search', '설정 검색 / 완료 소리', '#general → #agents/chat',
    '키보드 선택 후 행 포커스·강조', '빈 결과·Escape·뒤로·앞으로', async detail => {
      await go(page, 'general');
      await metrics(page, wide);
      const search = 'input[aria-label="설정 검색"]';
      await page.typeInto(search, 'zz-naru-qa-unknown');
      await until('empty search result', async () => await ready(page, '.settings-search-empty') &&
        await label(page, '.settings-search-empty') === '설정을 찾을 수 없습니다');
      await page.key('Escape', 'Escape', 27);
      check(!await ready(page, '.settings-search-panel'), 'Escape left the search panel open');
      await click(page, search);
      await page.send('Input.imeSetComposition', { text: '완료 소리', selectionStart: 5, selectionEnd: 5 });
      await page.key('Enter', 'Enter', 13);
      check(await page.evaluate('location.hash') === '#general', 'IME confirmation selected a search result');
      await page.send('Input.imeSetComposition', { text: '', selectionStart: 0, selectionEnd: 0 });
      await page.typeInto(search, '완료 소리'.normalize('NFD'));
      await until('matching folded Hangul search result', async () =>
        await attr(page, search, 'aria-activedescendant') && await label(page, '.settings-search-label') === '완료 소리');
      check(await page.evaluate(`document.activeElement.matches(${q(search)})`), 'Search input lost keyboard focus');
      await page.key('Enter', 'Enter', 13);
      const focused = () => page.evaluate(`document.activeElement.id === 'settings-row-completion-sound' &&
        document.activeElement.getAttribute('data-highlighted') === 'true'`);
      await until('focused and highlighted settings row', focused);
      detail.screenshot = await shot(context, page, 'settings-search-highlight', wide);
      detail.highlighted = 'completion-sound';
      detail.imeCommitGuard = true;
      detail.selectedUrl = await page.evaluate('location.href');
      await page.evaluate('history.back()');
      await locationIs(page, routeUrl('general'));
      await page.evaluate('history.forward()');
      await locationIs(page, detail.selectedUrl);
      await until('forward restored search row', focused);

      // P1-7: state-backed availability keeps mini-popup search synchronized from #general.
      const initialMini = Boolean((await controls(page, 'get_mini_popup')).mini_popup_enabled);
      try {
        await controls(page, 'set_mini_popup_enabled', { value: true });
        await go(page, 'general');
        await reload(page);
        await until('General mounted for search check', () => ready(page, search));
        await page.typeInto(search, '기본값으로 복원');
        await until('mini-popup shortcut reset visible in search from #general', () => page.evaluate(
          `[...document.querySelectorAll('.settings-search-option')].some(el => el.textContent.includes('미니 팝업'))`));
        await controls(page, 'set_mini_popup_enabled', { value: false });
        await reload(page);
        await until('General remounted with mini-popup OFF', () => ready(page, search));
        await page.typeInto(search, '기본값으로 복원');
        await until('shape reset remains while mini-popup reset is excluded', () => page.evaluate(
          `(() => {
            const opts = [...document.querySelectorAll('.settings-search-option')].map(el => el.textContent);
            return opts.some(text => text.includes('모양')) && !opts.some(text => text.includes('미니 팝업'));
          })()`));
        await page.key('Escape', 'Escape', 27);
        detail.miniPopupSearchSync = true;
      } finally {
        await controls(page, 'set_mini_popup_enabled', { value: initialMini });
      }
    }, 'Astra B2 · E2');
}

async function generalChecks(context, page) {
  await checkCase(context, 'general-idle', '일반', 'settings.html · settings.html#qa-unknown-route',
    '기본 화면과 AI 상태 구독 0회', '새 문서와 잘못된 해시 복구', async detail => {
      for (const entry of ['settings.html', 'settings.html#qa-unknown-route']) {
        await go(page, 'newtab.html');
        const mark = page.requests.length;
        const errors = context.report.errors.length;
        await go(page, entry);
        const newTabMode = row('new-tab-mode') + ' [role="radio"][aria-checked="true"]';
        const searchEngine = row('default-search-engine') + ' .settings-select > button';
        await until('actual General controls', async () => await ready(page, newTabMode) && await ready(page, searchEngine));
        await delay(1250);
        const result = detail[entry] = {
          url: await page.evaluate('location.href'), title: await label(page, '.settings-content-title'),
          selectedRail: await attr(page, rail('general') + '.is-selected', 'aria-current'),
          newTabMode: await label(page, newTabMode), searchEngine: await label(page, searchEngine),
          subscriptions: page.requests.slice(mark).filter(event => event.path === '/v1/state' &&
            event.document?.startsWith(routeUrl('settings.html'))).length,
          errors: context.report.errors.slice(errors).filter(error => error.targetId === page.targetId).length,
        };
        assert.equal(result.url, routeUrl(entry));
        assert.equal(result.title, '일반');
        assert.equal(result.selectedRail, 'page');
        check(['검색', '질문'].includes(result.newTabMode) && result.searchEngine, 'General controls were not populated');
        assert.equal(result.subscriptions, 0, 'General mounted AI state');
        assert.equal(result.errors, 0, 'General emitted an error');
      }
    }, 'Astra 판결 #8 §4');

  await checkCase(context, 'general-update-unconfigured', '업데이트 확인', '#general',
    '업데이트 주소 미설정 시 업데이트 확인 버튼 숨김 및 비활성화', '상태 조회 응답과 버튼 상태 대조', async detail => {
      await go(page, 'general');
      const reply = await host(page, '/v1/update-check', { action: 'status' });
      assert.equal(reply.status, 200);
      assert.equal(reply.body.ok, true);
      assert.equal(reply.body.status, 'unconfigured');
      const updateRow = row('check-for-updates');
      const checkBtn = updateRow + ' button';
      await until('unconfigured update description settled', async () =>
        (await label(page, updateRow + ' .ui-settings-row-desc'))?.includes('설정되어 있지 않습니다'));
      assert.equal(await attr(page, checkBtn, 'hidden'), '');
      assert.equal(await attr(page, checkBtn, 'disabled'), '');
      assert.equal(await ready(page, checkBtn), false);
      detail.status = reply.body.status;
      detail.buttonHiddenAndDisabled = true;
    }, 'Astra P1-8');

  await checkCase(context, 'new-tab-mode', '새 탭 모드', '#general → newtab.html', '검색·질문 저장 및 새 탭 반영',
    '매 변경 후 설정 새 로드', async detail => {
      for (const [text, mode] of [['질문', 'ask'], ['검색', 'search']]) {
        await go(page, 'general');
        const selector = row('new-tab-mode') + ' [role="radio"]';
        await until('mode controls loaded', () => ready(page, selector));
        await textClick(page, selector, text);
        const stored = () => page.evaluate(`chrome.storage.local.get('naru.newtab.defaultMode')
          .then(v => v['naru.newtab.defaultMode'] || 'search')`);
        await until('committed new-tab preference', async () => await stored() === mode);
        await reload(page);
        await until('selected mode after reload', async () => await label(page, selector + '[aria-checked="true"]') === text);
        await go(page, 'newtab.html');
        await until('new tab consumes saved mode', async () => await attr(page, role('mode-' + mode), 'aria-pressed') === 'true');
        detail[mode] = { setting: text, activeOnNewTab: true };
      }
    });


}

async function chord(page, binding) {
  const modifiers = (binding.alt ? 1 : 0) | (binding.ctrl ? 2 : 0) | (binding.shift ? 8 : 0);
  const { vk, key, code } = binding;
  for (const type of ['rawKeyDown', 'keyUp']) {
    await page.send('Input.dispatchKeyEvent', { type, key, code, modifiers, windowsVirtualKeyCode: vk });
  }
}

const binding = (page, command) => host(page, '/v1/shortcuts').then(reply =>
  reply.body.shortcuts.find(item => item.command === command)?.chord);

async function recordShortcut(page, command, keys, expected, status = 200) {
  const selector = role('shortcut-edit') + '[data-command=' + q(command) + ']';
  const mark = page.requests.length;
  await click(page, selector);
  await until('host entered shortcut recording', async () =>
    await attr(page, selector, 'aria-pressed') === 'true' &&
    page.requests.slice(mark).some(event => event.path === '/v1/shortcuts' &&
      event.operation === 'recording' && event.recording === true && event.status === 200));
  if (status === 409) page.expectedShortcutConflict = command;
  try {
    await chord(page, keys);
    await until('shortcut recorder POST resolved', () => page.requests.slice(mark).find(event =>
      event.path === '/v1/shortcuts' && event.operation === 'set' && event.status !== undefined));
  } finally {
    delete page.expectedShortcutConflict;
  }
  await until('shortcut recorder closed', async () => await attr(page, selector, 'aria-pressed') === 'false');
  const posted = page.requests.slice(mark).filter(event => event.path === '/v1/shortcuts' && event.operation === 'set');
  assert.deepEqual(posted.map(event => event.status), [status], 'Shortcut record returned the wrong status');
  assert.deepEqual(await binding(page, command), expected, 'Committed shortcut chord differs');
}

async function holdGlobalHotkey() {
  const script = `
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Threading;
public static class NaruQaHotkeyHold {
  [DllImport("user32.dll", SetLastError = true)] static extern bool RegisterHotKey(IntPtr hWnd, int id, uint fsModifiers, uint vk);
  [DllImport("user32.dll", SetLastError = true)] static extern bool UnregisterHotKey(IntPtr hWnd, int id);
  public static string Reserve() {
    uint mods = 0x4007; // MOD_NOREPEAT | MOD_ALT | MOD_CONTROL | MOD_SHIFT
    int[] vks = { 0x78, 0x79, 0x7A, 0x7B };
    for (int i = 0; i < vks.Length; i++) {
      if (RegisterHotKey(IntPtr.Zero, 1, mods, (uint)vks[i])) {
        return "F" + (9 + i);
      }
    }
    throw new InvalidOperationException("No F9-F12 hotkey available to reserve");
  }
  public static void Release() { UnregisterHotKey(IntPtr.Zero, 1); }
}
'@
    $code = [NaruQaHotkeyHold]::Reserve()
    Write-Output ("READY:" + $code)
    [Console]::Out.Flush()
    [Console]::In.ReadLine() | Out-Null
    [NaruQaHotkeyHold]::Release()
  `;
  const encoded = Buffer.from("$ErrorActionPreference='Stop'; " + script, 'utf16le').toString('base64');
  const child = spawn(psExe, ['-NoProfile', '-NonInteractive', '-EncodedCommand', encoded], {
    windowsHide: true, stdio: ['pipe', 'pipe', 'pipe'],
  });
  let out = '';
  let err = '';
  child.stdout.setEncoding('utf8');
  child.stderr.setEncoding('utf8');
  child.stderr.on('data', chunk => { err += chunk; });
  const code = await new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      child.kill();
      reject(new Error('Hotkey holder timed out: ' + err));
    }, 10_000);
    child.stdout.on('data', chunk => {
      out += chunk;
      const match = /READY:(F\d+)/.exec(out);
      if (match) {
        clearTimeout(timer);
        resolve(match[1]);
      }
    });
    child.once('exit', exitCode => {
      clearTimeout(timer);
      reject(new Error('Hotkey holder exited early (' + exitCode + '): ' + err));
    });
  });
  return {
    code,
    async release() {
      if (child.exitCode !== null) return;
      try { child.stdin.end('stop\n'); } catch {}
      await new Promise(resolve => {
        const timer = setTimeout(() => { try { child.kill(); } catch {} resolve(); }, 3000);
        child.once('exit', () => { clearTimeout(timer); resolve(); });
      });
    },
  };
}

async function appearanceChecks(context, frame, settings) {
  const page = settings.page;
  await checkCase(context, 'theme', '테마', '#appearance', '선택된 팔레트와 다른 설정 탭에 실제 반영',
    '다시 로드한 뒤 원래 테마 복원', async detail => {
      await go(page, 'appearance');
      const observer = await frame.create(routeUrl('general'));
      const other = observer.page;
      const palette = 'document.querySelector("link[data-dark-palette]")?.media';
      try {
        await activate(frame, settings);
        for (const [theme, media] of [['dark', 'all'], ['light', 'not all']]) {
          await choose(page, 'theme', theme);
          await until('both documents use ' + theme, async () => await page.evaluate(palette) === media &&
            await other.evaluate(palette) === media);
          await reload(page);
          check(await page.evaluate(palette) === media, 'Theme lost after reload');
          detail[theme] = { palette: media, secondTab: true, reloaded: true };
        }
        await choose(page, 'theme', 'system');
        await until('system palette restored', async () => await page.evaluate(palette) === '(prefers-color-scheme: dark)');
      } finally {
        await frame.close(observer);
        detail.observerClosed = true;
        await activate(frame, settings);
      }
    });

  await checkCase(context, 'sidebar-customization', '사이드바 맞춤설정', '#appearance',
    '드롭다운 메뉴로 채팅 고정 및 북마크 토글 저장·재로드', '원래 설정 복원', async detail => {
      await go(page, 'appearance');
      const trigger = row('sidebar-bookmarks') + ' .settings-sidebar-menu > button[aria-haspopup="menu"]';
      await until('sidebar customization menu ready', () => ready(page, trigger));
      const initial = (await controls(page, 'get_all')).settings.sidebar_bookmarks;
      assert.equal(typeof initial, 'boolean');
      const textFor = flag => flag ? '채팅, 북마크' : '채팅';
      assert.equal(await label(page, trigger), textFor(initial));
      try {
        for (const next of [!initial, initial]) {
          await click(page, trigger);
          const chatsItem = '[role="menu"] [role="menuitemcheckbox"][data-id="chats"]';
          const bookmarksItem = '[role="menu"] [role="menuitemcheckbox"][data-id="bookmarks"]';
          await until('sidebar menu items rendered', () => ready(page, bookmarksItem));
          assert.equal(await attr(page, chatsItem, 'aria-checked'), 'true');
          assert.equal(await attr(page, chatsItem, 'aria-disabled'), 'true');
          const mark = page.requests.length;
          await click(page, bookmarksItem);
          await posted(page, mark, settingsPath, 'set_sidebar_bookmarks');
          await page.key('Escape', 'Escape', 27);
          await until('sidebar summary updated', async () => await label(page, trigger) === textFor(next));
          await reload(page);
          await until('sidebar summary persisted', async () => await ready(page, trigger) &&
            await label(page, trigger) === textFor(next));
          assert.equal((await controls(page, 'get_all')).settings.sidebar_bookmarks, next);
        }
        detail.initial = initial;
        detail.toggledAndRestored = true;
      } finally {
        if ((await controls(page, 'get_all')).settings.sidebar_bookmarks !== initial) {
          await controls(page, 'set_sidebar_bookmarks', { value: initial });
        }
      }
    }, 'Astra P1-2');

  await checkCase(context, 'shortcuts', '직전 탭 / 미니 팝업 사용 / 키보드 단축키',
    '#appearance/keyboard-shortcuts ↔ #mini-popup', '실제 녹음과 호스트 바인딩 공유',
    '충돌 시 기존 키 보존, OFF 숨김·ON 같은 키, 빈 단축키 안내', async detail => {
      const previous = 'switch_previous_tab', mini = 'open_mini_popup';
      await go(page, 'appearance/keyboard-shortcuts');
      await until('shortcut controls loaded', () => ready(page, role('shortcut-edit') + '[data-command=' + q(previous) + ']'));
      const original = await binding(page, previous);
      const all = (await host(page, '/v1/shortcuts')).body.shortcuts;
      const modifiers = { ctrl: true, alt: true, shift: true };
      const [fresh, freshMini] = [120, 121, 122, 123].map(vk => ({ ...modifiers, vk, code: 'F' + (vk - 111) }))
        .filter(keys => !all.some(item => item.chord?.code === keys.code &&
          Object.keys(modifiers).every(key => item.chord[key])));
      check(fresh && freshMini, 'Fewer than two QA shortcut candidates are available');
      const letter = fresh.code;
      const expected = { ...modifiers, code: letter };
      await recordShortcut(page, previous, { ...fresh, code: letter, key: letter }, expected);
      await reload(page);
      const previousSelector = role('shortcut-edit') + '[data-command=' + q(previous) + ']';
      await until('saved chord displayed after reload', async () => (await label(page, previousSelector))?.includes(letter));
      await go(page, 'mini-popup');
      await setSwitch(page, toggle('mini-popup-enabled'), true);
      const miniSelector = role('shortcut-edit') + '[data-command=' + q(mini) + ']';
      await until('mini popup chord is available', () => ready(page, miniSelector));
      const miniBefore = await binding(page, mini);
      // P1-4: empty chord guidance while mini-popup is ON (`open_mini_popup` defaults to `null`).
      if (miniBefore !== null) {
        await click(page, row('reset-mini-popup-shortcut') + ' ' + role('shortcut-reset'));
      }
      await until('empty-chord guidance surfaced', async () =>
        await ready(page, role('mini-popup-shortcut-status')) &&
        await label(page, role('mini-popup-shortcut-status')) === '단축키를 지정하면 어디서든 미니 팝업을 열 수 있습니다.');
      detail.emptyChordNotice = await label(page, role('mini-popup-shortcut-status'));

      await recordShortcut(page, mini, { ...fresh, key: letter }, null, 409);
      await until('conflict surfaced', () => ready(page, row('mini-popup-shortcut') + ' .settings-row-error'));
      const conflict = await label(page, row('mini-popup-shortcut') + ' .settings-row-error');
      const miniBinding = { ...modifiers, code: freshMini.code };
      await recordShortcut(page, mini, { ...freshMini, key: freshMini.code }, miniBinding);
      await until('empty-chord guidance hidden once chord set', async () => !await ready(page, role('mini-popup-shortcut-status')));
      await reload(page);
      const recorded = await until('new mini popup chord persisted', async () => {
        const text = await label(page, miniSelector);
        return text?.includes(freshMini.code) && text;
      });
      await setSwitch(page, toggle('mini-popup-enabled'), false);
      check(await count(page, miniSelector) === 0, 'Disabled mini popup still exposes its shortcut');
      await reload(page);
      check(await count(page, miniSelector) === 0, 'Mini popup OFF lost after reload');
      await setSwitch(page, toggle('mini-popup-enabled'), true);
      await until('shared mini popup chord restored', async () => await label(page, miniSelector) === recorded);
      await go(page, 'appearance/keyboard-shortcuts');
      await until('same mini popup chord on appearance', async () => await label(page, miniSelector) === recorded);
      await go(page, 'mini-popup');
      await until('reset-mini-popup-shortcut visible once chord set', () => ready(page, row('reset-mini-popup-shortcut') + ' ' + role('shortcut-reset')));
      await click(page, row('reset-mini-popup-shortcut') + ' ' + role('shortcut-reset'));
      await until('empty-chord guidance returns after shortcut reset', async () =>
        await ready(page, role('mini-popup-shortcut-status')) &&
        await label(page, role('mini-popup-shortcut-status')) === '단축키를 지정하면 어디서든 미니 팝업을 열 수 있습니다.');
      assert.deepEqual(await binding(page, previous), expected, 'Conflicting edit overwrote assigned chord');
      for (const [command, chord] of [[previous, original], [mini, miniBefore]]) {
        const reply = await host(page, '/v1/shortcuts', { action: 'set', command, chord });
        check(reply.body.ok, 'Failed restoring original chord for ' + command);
      }
      Object.assign(detail, { original, assigned: expected, miniBefore, miniBinding, conflict, shared: recorded });
    });

  await checkCase(context, 'mini-popup-hotkey-failure', '미니 팝업 전역 단축키 실패 안내', '#mini-popup',
    'Windows 전역 단축키 등록 실패 시 오류 안내 표시', '격리 프로세스 종료 및 단축키 해제', async detail => {
      const exe = bundleFile(context.bundle, 'naru-cef.exe');
      const holder = await holdGlobalHotkey();
      let isoApp;
      const shutdown = detail.shutdown = {};
      try {
        isoApp = startApp(context, exe, 'dbgmini', await A.reservePort(), true, false, {
          startUrl: newtabUrl,
          prepare(profile) {
            fs.mkdirSync(path.join(profile, 'naru'), { recursive: true });
            fs.writeFileSync(path.join(profile, 'naru', 'settings-controls.json'), q({ mini_popup_enabled: true }), { flag: 'wx' });
            fs.writeFileSync(path.join(profile, 'naru', 'shortcuts.json'), q({
              version: 1,
              bindings: {
                open_mini_popup: { modifiers: { ctrl: true, alt: true, shift: true }, code: holder.code },
              },
            }), { flag: 'wx' });
          },
        });
        const { settings } = await debugWindow(context, isoApp, detail);
        const isoPage = settings.page;
        await go(isoPage, 'mini-popup');
        await until('global hotkey failure notice displayed', async () =>
          await ready(isoPage, role('mini-popup-shortcut-status')) &&
          (await label(isoPage, role('mini-popup-shortcut-status'))) ===
            'Windows 전역 단축키 등록에 실패했습니다. 다른 키 조합을 선택해 주세요.');
        await assertQuiet(isoPage, role('mini-popup-shortcut-status'));
        const reply = await controls(isoPage, 'get_mini_popup');
        assert.equal(reply.mini_popup_enabled, true);
        assert.equal(reply.global_hotkey_registered, false);
        assert.equal(reply.chord?.code, holder.code);
        detail.reservedCode = holder.code;
        detail.failureNotice = await label(isoPage, role('mini-popup-shortcut-status'));
      } finally {
        try {
          if (isoApp) await stopApp(isoApp, shutdown);
        } finally {
          await holder.release();
        }
      }
      assert.equal(shutdown.exit.code, 0);
      assert.equal(shutdown.remainingPids.length, 0);
    }, 'Astra P1-4');
}

async function dragSwitch(page, selector, enabled, detail) {
  await until('switch loaded', () => ready(page, selector));
  const point = await page.evaluate(`(() => {
    const el = document.querySelector(${q(selector)});
    el.scrollIntoView({ block: 'center' });
    const r = el.getBoundingClientRect();
    return { x: r.x + r.width / 2, y: r.y + r.height / 2 };
  })()`);
  const end = { x: point.x + (enabled ? 12 : -12), y: point.y };
  const send = (type, at, buttons, button) =>
    page.send('Input.dispatchMouseEvent', { type, ...at, buttons, button, clickCount: 1 });
  await send('mouseMoved', point, 0, 'none');
  await send('mousePressed', point, 1, 'left');
  try {
    await send('mouseMoved', end, 1, 'left');
    await until('drag state', async () => await attr(page, selector, 'data-dragging') === 'true');
    detail.dragThumb = await page.evaluate(`(() => {
      const r = document.querySelector(${q(selector + ' .settings-toggle-thumb')}).getBoundingClientRect();
      return [r.width, r.height];
    })()`);
  } finally { await send('mouseReleased', end, 0, 'left'); }
  assert.deepEqual(detail.dragThumb, [36, 24], 'Dragged switch thumb dimensions');
  await until('drag committed', async () => await ready(page, selector) &&
    await attr(page, selector, 'aria-checked') === String(enabled));
}

async function privacyChecks(context, page) {
  await checkCase(context, 'adblock', '광고 및 추적기 차단 / 방문 기록 삭제', '#privacy',
    '스위치 드래그 후 저장된 광고 차단 값 반영', '로드 시 삭제 탭 0, 재로드와 원래 값 복원', async detail => {
      const port = context.debug.port, selector = toggle('ad-tracker-blocking');
      const before = new Set((await H.listTargets(port)).map(item => item.id));
      await go(page, 'privacy');
      await until('ad blocker loaded', () => ready(page, selector));
      const original = await attr(page, selector, 'aria-checked') === 'true';
      const mark = page.requests.length;
      await dragSwitch(page, selector, !original, detail);
      const writes = page.requests.slice(mark).filter(event => event.operation === 'set_enabled' && event.path === '/v1/adblock');
      await reload(page);
      await until('dragged value persisted', async () => await ready(page, selector) &&
        await attr(page, selector, 'aria-checked') === String(!original));
      const automatic = (await H.listTargets(port)).filter(item => !before.has(item.id) &&
        /chrome:\/\/settings\/clearBrowserData/i.test(item.url)).length;
      Object.assign(detail, { original, reloaded: !original, automaticClearTabs: automatic, writes: writes.length });
      check(writes.length === 1 && automatic === 0, 'One write and zero automatically opened clear-data tabs expected');
      await setSwitch(page, selector, original);
    });
}

const extensionKeys = ['Alt+Shift+K', 'Alt+Shift+J', 'Alt+Shift+Q'];

function prepareExtensions(context, profile) {
  const fixtures = ['Pinned popup', 'Unpinned popup', 'Legacy action'].map((name, i) => {
    const dir = path.join(context.root, `${path.basename(profile)}-mv3-${i}`);
    fs.mkdirSync(dir);
    const { publicKey } = generateKeyPairSync('rsa', { modulusLength: 2048, publicKeyEncoding: {
      type: 'spki', format: 'der',
    }, privateKeyEncoding: { type: 'pkcs8', format: 'der' } });
    const id = hashBytes(publicKey).slice(0, 32).replace(/[0-9a-f]/g, digit => 'abcdefghijklmnop'[parseInt(digit, 16)]);
    const popup = i < 2;
    fs.writeFileSync(path.join(dir, 'manifest.json'), q({
      manifest_version: 3, name, version: '1.0', key: publicKey.toString('base64'),
      action: popup ? { default_popup: 'popup.html' } : { default_title: name },
      ...(popup ? {} : { background: { service_worker: 'worker.js' } }),
    }));
    if (popup) fs.writeFileSync(path.join(dir, 'popup.html'), html('<title>' + name + '</title><p>' + name + '</p>'));
    else fs.writeFileSync(path.join(dir, 'worker.js'), 'chrome.action.onClicked.addListener(() => {});');
    const realPath = fs.realpathSync(dir);
    return { id, path: realPath, name, version: '1.0', description: '', enabled: true, pinned: i === 0,
      ...(popup ? { popup_path: 'popup.html' } : {}), action_title: name, user_shortcut: popup ? '' : extensionKeys[i],
      commands: [], host_permissions: [], added_at_ms: Date.now(), source: 'unpacked' };
  });
  fs.mkdirSync(path.join(profile, 'naru'), { recursive: true });
  fs.writeFileSync(path.join(profile, 'naru', 'extensions.json'), q({ version: 1, extensions: fixtures }), { flag: 'wx' });
  return fixtures;
}

function buildTinyBdic(words) {
  assert.ok(words.length > 0 && words.every((word, i) => /^[a-z]+$/.test(word) &&
    (i === 0 || word[0] > words[i - 1][0])), 'BDic fixture words must have sorted, distinct ASCII initials');
  const header = Buffer.alloc(32);
  const affixHeader = Buffer.alloc(16);
  const affixData = Buffer.from('\n\nAF 1\0\0\0\0TRY esianrtolcdugmphbyfvkwz\0\0', 'ascii');
  const dictOffset = header.length + affixHeader.length + affixData.length;
  [50, 56, 57, 58].forEach((offset, index) => affixHeader.writeUInt32LE(offset, index * 4));

  const firstChar = words[0].charCodeAt(0);
  const numChars = words.at(-1).charCodeAt(0) - firstChar + 1;
  const root = Buffer.alloc(3 + 4 * numChars);
  root.set([0xc2, firstChar, numChars]); // 32-bit LOOKUP_NODE with absolute child offsets.
  let offset = dictOffset + root.length;
  const leaves = words.map(word => {
    root.writeUInt32LE(offset, 3 + 4 * (word.charCodeAt(0) - firstChar));
    const leaf = Buffer.from('\x40\0' + word.slice(1) + '\0', 'ascii');
    offset += leaf.length;
    return leaf;
  });
  const body = Buffer.concat([affixHeader, affixData, root, ...leaves]);
  header.write('BDic', 'ascii');
  header.writeUInt32LE(2, 4);
  header.writeUInt32LE(header.length, 8);
  header.writeUInt32LE(dictOffset, 12);
  createHash('md5').update(body).digest().copy(header, 16);
  return Buffer.concat([header, body]);
}

function preparePrimaryProfile(context, profile) {
  context.extensionFixtures = prepareExtensions(context, profile);
  fs.mkdirSync(path.join(profile, 'Default'));
  fs.writeFileSync(path.join(profile, 'Default', 'Preferences'), q({
    spellcheck: { dictionaries: ['en-US'] },
  }), { flag: 'wx' });
  const tinyBdic = buildTinyBdic(['hello', 'spelling', 'test', 'world']);
  for (const dir of [profile, path.join(profile, 'Dictionaries'), path.join(profile, 'Default', 'Dictionaries')]) {
    fs.mkdirSync(dir, { recursive: true });
    for (const version of [1, 2]) {
      fs.writeFileSync(path.join(dir, `en-US-10-${version}.bdic`), tinyBdic, { flag: 'wx' });
    }
  }
}

async function activate(frame, tab) {
  await frame.action({ action: 'activate_tab', tab_id: tab.id });
  await until('active host tab ' + tab.id, async () => (await frame.snapshot()).active_tab_id === tab.id);
}

async function clickRoute(frame, source, selector, route) {
  await activate(frame, source);
  const before = await frame.inventory();
  await click(source.page, selector);
  const result = await frame.active(routeUrl(route), before, source);
  await assertQuiet(result.page);
  return result;
}

async function openFromSettings(frame, source, selector, route, reuse) {
  await activate(frame, source);
  const before = await frame.inventory();
  const mark = source.page.requests.length;
  await click(source.page, selector);
  await posted(source.page, mark, settingsPath, 'open_page');
  const tab = await frame.active(routeUrl(route), before, reuse);
  await assertQuiet(source.page);
  await assertQuiet(tab.page);
  return tab;
}

const tabZoom = async (frame, tab, percent) => until('host tab ' + tab.id + ' zoom is ' + percent,
  async () => (await frame.snapshot()).tabs.find(t => t.id === tab.id)?.zoom_percent === percent);
const renderedZoom = async (frame, tab, percent) => {
  await tabZoom(frame, tab, percent);
  // The offline documents have no CSS or viewport emulation. The host zoom changes their device pixel ratio.
  return tab.page.evaluate('devicePixelRatio');
};

function seedOlderHistory(profile) {
  // CEF is fully stopped. Copy only a fixture visit in Chromium's isolated History DB.
  const { DatabaseSync } = require('node:sqlite');
  const file = path.join(profile, 'Default', 'History');
  check(fs.existsSync(file), 'Chromium History DB is missing after clean shutdown');
  const db = new DatabaseSync(file);
  try {
    const live = db.prepare('SELECT id FROM urls WHERE url = ?').get(liveHistoryUrl);
    check(live, 'The real Alloy history visit was never persisted');
    const latest = db.prepare('SELECT * FROM visits WHERE url = ? ORDER BY visit_time DESC LIMIT 1');
    latest.setReadBigInts(true);
    const visit = latest.get(live.id);
    check(visit, 'Chromium visit timestamp is missing');
    const epoch = 11644473600000000n;
    const realMs = Number(visit.visit_time - epoch) / 1000;
    const yesterday = new Date(realMs);
    yesterday.setDate(yesterday.getDate() - 1);
    yesterday.setHours(12, 0, 0, 0);
    const oldTime = BigInt(yesterday.getTime()) * 1000n + epoch;
    db.exec('BEGIN IMMEDIATE');
    try {
      const result = db.prepare('INSERT INTO urls(url,title,visit_count,typed_count,last_visit_time,hidden) VALUES(?,?,1,0,?,0)')
        .run(olderHistoryUrl, 'Older history fixture', oldTime);
      const older = { ...visit, url: result.lastInsertRowid, visit_time: oldTime, from_visit: 0 };
      delete older.id;
      for (const column of ['opener_visit', 'segment_id', 'visited_link_id']) {
        if (Object.hasOwn(older, column)) older[column] = 0;
      }
      const columns = Object.keys(older);
      check(columns.every(column => /^[a-z_]+$/.test(column)), 'Unrecognized Chromium History schema');
      db.prepare('INSERT INTO visits(' + columns.join(',') + ') VALUES(' + columns.map(() => '?').join(',') + ')')
        .run(...Object.values(older));
      db.exec('COMMIT');
    } catch (error) {
      db.exec('ROLLBACK');
      throw error;
    }
    return { realMs, olderMs: yesterday.getTime() };
  } finally { db.close(); }
}

async function zoomBeforeRestart(context, frame, settings) {
  return checkCase(context, 'e11-appearance-before-restart', '확대 비율 · 기본 글꼴 크기', '#appearance',
    '확대 비율 저장·되돌리기·호스트별 150%와 즉시 적용 글꼴 22px', '열린 탭과 새 탭 100% 유지', async detail => {
      const page = settings.page;
      await clickRoute(frame, settings, rail('appearance'), 'appearance');
      const zoom = row('default-zoom') + ' select';
      const notice = '#settings-default-zoom-notice';
      const setZoom = async (percent, expectedNotice) => {
        const mark = page.requests.length;
        await selectNative(page, zoom, percent);
        await posted(page, mark, settingsPath, 'set_default_zoom');
        assert.equal(await label(page, notice), expectedNotice);
        assert.equal(await ready(page, notice), Boolean(expectedNotice));
        const state = await controls(page, 'get_default_zoom');
        assert.equal(state.percent, percent);
        assert.equal(state.host_percent, 100);
        await assertQuiet(page);
      };
      await until('default zoom is 100%', async () => await ready(page, zoom) && await value(page, zoom) === '100');
      const open = await frame.create(fontUrl);
      const dpr = await renderedZoom(frame, open, 100);
      detail.baseDpr = context.baseDpr = dpr;
      await activate(frame, settings);
      const pending = '125%로 저장했습니다. 나루를 완전히 종료한 뒤 다시 열면 적용됩니다.';
      await setZoom(125, pending);
      assert.equal(await renderedZoom(frame, open, 100), dpr);
      const fresh = await frame.create(fontUrl + '?fresh');
      assert.equal(await renderedZoom(frame, fresh, 100), dpr);
      await activate(frame, settings);
      await setZoom(100, '');
      await setZoom(125, pending);
      const override = await frame.create(overrideUrl);
      await activate(frame, override);
      await click(override.page, '#plain');
      await tabZoom(frame, override, 100);
      for (const percent of [110, 125, 150]) {
        await sendWindowKey(context.debug, { ctrl: true, vk: 0xBB });
        await tabZoom(frame, override, percent);
      }
      check(closeTo(await renderedZoom(frame, override, 150), dpr * 1.5, 0.02), '150% rendered DPR mismatch');
      await activate(frame, settings);
      const font = row('default-font-size') + ' input[type="number"]';
      const mark = page.requests.length;
      await inputText(page, font, '22');
      await page.key('Tab', 'Tab', 9);
      assert.equal((await posted(page, mark, settingsPath, 'set_default_font_size')).px, 22);
      await until('open unstyled document updates to 22px', async () =>
        await open.page.evaluate('getComputedStyle(document.body).fontSize') === '22px');
      await assertQuiet(page);
      detail.screenshot = await e10Shot(context, page, 'appearance');
      Object.assign(detail, { before: 100, pending: 125, reverted: 100, override: 150, font: 22 });
    }, 'Astra E11 §A');
}

function persistedAppearance(profile) {
  const prefs = JSON.parse(fs.readFileSync(path.join(profile, 'Default', 'Preferences'), 'utf8'));
  const level = prefs.partition?.default_zoom_level?.x;
  check(closeTo(level, zoomLevel, 1e-8), 'Wrong disk default zoom: ' + level);
  const hosts = prefs.partition?.per_host_zoom_levels?.x;
  assert.deepEqual(Object.keys(hosts || {}), ['zoom-override.example']);
  assert.equal(prefs.webkit?.webprefs?.default_font_size, 22);
  const dictionaries = prefs.spellcheck?.dictionaries;
  assert.ok(dictionaries?.includes('en-US'), 'Spellcheck dictionary fixture was not retained');
  return { level, hosts, fontSize: 22, dictionaries };
}

async function zoomAfterRestart(context, frame, settings) {
  await checkCase(context, 'e11-appearance-restart', '확대 비율 · 기본 글꼴 크기', 'Default/Preferences → Window 1',
    '저장된 기본값 125%, 호스트별 150%, 글꼴 22px', 'Ctrl+0으로 기본 확대 비율 복원', async detail => {
      const state = await controls(settings.page, 'get_default_zoom');
      assert.equal(state.host_percent, 125);
      check(closeTo(state.host_level, zoomLevel, 1e-8), "CEF host default_zoom_level() doesn't match disk");
      const plain = await frame.create(fontUrl + '?restart');
      const override = await frame.create(overrideUrl + '?restart');
      const dpr = context.baseDpr;
      check(closeTo(await renderedZoom(frame, plain, 125), dpr * 1.25, 0.02), '125% rendered DPR mismatch');
      check(closeTo(await renderedZoom(frame, override, 150), dpr * 1.5, 0.02), '150% override lost after restart');
      assert.equal(await plain.page.evaluate('getComputedStyle(document.body).fontSize'), '22px');
      await activate(frame, override);
      await click(override.page, '#plain');
      await sendWindowKey(context.debug, { ctrl: true, vk: 0x30 });
      check(closeTo(await renderedZoom(frame, override, 125), dpr * 1.25, 0.02), 'Ctrl+0 did not restore 125%');
      await clickRoute(frame, settings, rail('appearance'), 'appearance');
      await until('running appearance preferences mounted', async () =>
        await value(settings.page, row('default-zoom') + ' select') === '125' &&
        await value(settings.page, row('default-font-size') + ' input') === '22');
      assert.equal(await label(settings.page, '#settings-default-zoom-notice'), '');
      detail.screenshot = await e10Shot(context, settings.page, 'appearance-restarted');
      detail.state = state;
    }, 'Astra E11 §A');
}

async function searchHasNoHits(page, terms) {
  const input = '.settings-search-field input';
  for (const term of terms) {
    await inputText(page, input, term);
    assert.equal(await value(page, input), term);
    await until('zero Settings results for ' + term, () => ready(page, '.settings-search-empty'));
    assert.equal(await count(page, '.settings-search-list [role="option"]'), 0, term);
  }
  await page.key('Escape', 'Escape', 27);
}

async function permissionChecks(context, frame, settings) {
  await checkCase(context, 'e10-privacy-site-permissions', '사이트 설정 · 고급 보안', '#privacy → #site-permissions',
    '제품 권한 5종과 Window 1 권한 콜백', '검색 제외, allow/block 재현, ask로 저장 규칙 삭제', async detail => {
      const page = settings.page;
      await clickRoute(frame, settings, rail('privacy'), 'privacy');
      assert.equal(await count(page, row('advanced-security')), 0);
      await searchHasNoHits(page, ['DNS', '인증서', '세이프 브라우징', '고급 보안', 'popups', '팝업 차단', 'autoplay', '자동 재생']);
      detail.privacy = await e10Shot(context, page, 'privacy');
      await clickRoute(frame, settings, row('site-settings') + ' button', 'site-permissions');
      const form = '.settings-site-permission-form';
      const origin = form + ' input[type="url"]';
      const permission = form + ' select[aria-label="권한"]';
      const decision = form + ' select[aria-label="권한 설정"]';
      const save = form + ' button[type="submit"]';
      detail.permissions = await page.evaluate(`[...document.querySelector(${q(permission)}).options].map(o => o.value)`);
      assert.deepEqual(detail.permissions, ['notifications', 'camera', 'microphone', 'geolocation', 'clipboard']);
      assert.doesNotMatch(await label(page, '.settings-content'), /popups|autoplay|팝업 차단|자동 재생/i);
      const web = await frame.create();
      const url = permOrigin + '/request';
      const banner = role('frame-permission-bar');
      const deny = `${banner} ${role('frame-perm-deny')}`;
      const pending = async () => (await frame.snapshot()).pending_permission;
      const probe = async (name, next, expected) => {
        await activate(frame, web);
        const before = await frame.inventory();
        const mark = context.tlsRequests.length;
        if (await web.page.evaluate('location.href') === url) await reload(web.page);
        else {
          const result = await web.page.send('Page.navigate', { url });
          check(!result.errorText, 'Permission fixture navigation failed: ' + result.errorText);
          await locationIs(web.page, url);
        }
        check(await web.page.evaluate('isSecureContext'), 'Permission fixture is not a secure context');
        if (next === 'ask' && name === 'notifications') {
          assert.equal(await web.page.evaluate('Notification.permission'), 'default');
        }
        await click(web.page, '#btn-' + name);
        if (next === 'ask') {
          await until(name + ' prompt visible in Window 1', async () =>
            (await pending())?.permissions.includes(name) && await ready(frame.page, deny) &&
            await label(frame.page, deny) === '차단');
          assert.equal(await label(web.page, '#result'), 'pending');
          await click(frame.page, deny);
        }
        const actual = await until(`${name} ${next} callback returns ${expected}`, async () => {
          const result = await label(web.page, '#result');
          return result === expected && result;
        });
        await until(name + ' prompt cleared', async () => !(await pending()) && !await ready(frame.page, banner));
        const after = await frame.inventory();
        assert.deepEqual(tabIds(after.win), tabIds(before.win));
        assert.deepEqual(after.targets.map(t => t.id).sort(), before.targets.map(t => t.id).sort());
        assert.equal(after.win.active_tab_id, web.id);
        assert.ok(context.tlsRequests.slice(mark).some(hit => hit.url === url), 'Missing loopback permission request');
        return actual;
      };
      const saveRule = async (name, next) => {
        await activate(frame, settings);
        const before = await frame.inventory();
        await inputText(page, origin, permOrigin);
        await selectNative(page, permission, name);
        await selectNative(page, decision, next);
        const mark = page.requests.length;
        await click(page, save);
        await posted(page, mark, settingsPath, 'set_site_permission');
        await assertQuiet(page);
        await frame.unchanged(before);
      };
      const rules = async name => (await controls(page, 'list_site_permissions')).rules.filter(rule =>
        rule.origin === permOrigin && rule.permission === name);
      detail.callbackResults = {};
      detail.askPersistedRules = {};
      try {
        await web.page.send('Emulation.setGeolocationOverride', { latitude: 37.5665, longitude: 126.978, accuracy: 10 });
        for (const [name, allow, block, ask] of [
          ['notifications', 'granted', 'denied', 'denied'],
          ['camera', 'granted', 'NotAllowedError', 'NotAllowedError'],
          ['microphone', 'granted', 'NotAllowedError', 'NotAllowedError'],
          ['geolocation', 'granted:37.5665', 'err:1', 'err:1'],
          ['clipboard', 'granted:string', 'NotAllowedError', 'NotAllowedError'],
        ]) {
          const results = detail.callbackResults[name] = {};
          for (const [next, expected] of [['allow', allow], ['block', block], ['ask', ask]]) {
            await saveRule(name, next);
            if (next === 'ask') {
              await reload(page);
              await until(name + ' saved exception gone after reload', async () =>
                await ready(page, save) && await ready(page, '.settings-site-permission-list + .settings-note') &&
                await count(page, '.settings-site-permission-list li') === 0);
              assert.deepEqual(await rules(name), []);
            } else {
              const matched = await rules(name);
              for (const rule of matched) {
                assert.ok(Number.isInteger(rule.updated_at_ms) && rule.updated_at_ms > 0, q(rule));
              }
              assert.deepEqual(matched.map(({ origin, permission, decision }) => ({ origin, permission, decision })),
                [{ origin: permOrigin, permission: name, decision: next }]);
            }
            results[next] = await probe(name, next, expected);
          }
          const persisted = await rules(name);
          for (const rule of persisted) {
            assert.ok(Number.isInteger(rule.updated_at_ms) && rule.updated_at_ms > 0, q(rule));
          }
          assert.deepEqual(persisted.map(({ origin, permission, decision }) => ({ origin, permission, decision })),
            [{ origin: permOrigin, permission: name, decision: 'block' }]);
          detail.askPersistedRules[name] = 'block';
          await saveRule(name, 'ask');
          assert.deepEqual(await rules(name), []);
        }
      } finally {
        await frame.close(web);
        await activate(frame, settings);
      }
      await reload(page);
      await until('saved permission list empty after reload', async () =>
        await ready(page, save) && await ready(page, '.settings-site-permission-list + .settings-note') &&
        await count(page, '.settings-site-permission-list li') === 0);
      detail.screenshot = await e10Shot(context, page, 'site-permissions');
      assert.deepEqual(detail.askPersistedRules, {
        notifications: 'block',
        camera: 'block',
        microphone: 'block',
        geolocation: 'block',
        clipboard: 'block',
      });
    }, 'Astra E10 §4 #3–4');
}

async function cookieChecks(context, frame, settings) {
  await checkCase(context, 'e10-third-party-cookies', '서드 파티 쿠키', '#privacy',
    '두 HTTPS 사이트 사이의 실제 쿠키 접근 허용·차단', '설정 다시 읽기, Chromium 설정 링크 0건', async detail => {
      const page = settings.page;
      await clickRoute(frame, settings, rail('privacy'), 'privacy');
      const policyRow = row('third-party-cookies');
      assert.equal(await count(page, '[href^="chrome://settings/cookies"]'), 0);
      const getPolicy = async () => (await controls(page, 'get_cookie_policy')).third_party_cookies;
      const state = detail.initial = await getPolicy();
      assert.equal(state?.supported, true, 'The isolated normal profile must support cookie policy');
      assert.ok(['allow', 'block_all'].includes(state.value));
      const web = await frame.create();
      const probe = mode => cookieFirst + '/embed?mode=' + mode;
      detail.results = {};
      for (const mode of state.value === 'allow' ? ['block_all', 'allow'] : ['allow', 'block_all']) {
        await activate(frame, settings);
        const before = await frame.inventory();
        const mark = page.requests.length;
        await choose(page, 'third-party-cookies', mode, policyRow);
        await posted(page, mark, settingsPath, 'set_third_party_cookies');
        assert.equal((await getPolicy()).value, mode);
        await reload(page);
        await until('cookie choice rendered', async () => await label(page, policyRow + ' .settings-select > button') ===
          (mode === 'allow' ? '허용' : '모두 차단'));
        await assertQuiet(page);
        await frame.unchanged(before);
        await activate(frame, web);
        const tlsMark = context.tlsRequests.length;
        const destination = await frame.inventory();
        for (const [url, selector, expected] of [[cookieThird + '/seed?mode=' + mode, '#first-party', 'true'],
          [probe(mode), '#cookie-result', String(mode === 'allow')]]) {
          const result = await web.page.send('Page.navigate', { url });
          check(!result.errorText, 'Offline cookie navigation failed: ' + result.errorText);
          await frame.active(url, destination, web);
          await until('cookie observation from ' + url, async () => {
            const shown = await label(web.page, selector);
            return shown && shown !== 'pending' && shown;
          });
          assert.equal(await label(web.page, selector), expected, url);
        }
        const iframe = context.tlsRequests.slice(tlsMark).filter(hit => hit.url === cookieThird + '/read?mode=' + mode);
        assert.equal(iframe.length, 1, 'Expected one real third-party HTTP request');
        assert.equal(iframe[0].hadCookie, mode === 'allow');
        detail.results[mode] = { scriptCookie: await label(web.page, '#cookie-result') === 'true', requestCookie: iframe[0].hadCookie };
      }
      await activate(frame, settings);
      assert.equal((await getPolicy()).value, state.value);
      await assertQuiet(page);
      await frame.close(web);
    }, 'Astra E10 §4 #5');
}

async function historyChecks(context, frame, settings) {
  await checkCase(context, 'e10-history-range', '방문 기록 보기 · 방문 기록 삭제', '#privacy → history-visits.html',
    '실제로 방문한 주소와 시각을 표시하고 선택 기간만 삭제', '열기·취소 무변경, 다른 날짜·쿠키·캐시·비밀번호 보존', async detail => {
      const page = settings.page;
      await clickRoute(frame, settings, rail('privacy'), 'privacy');
      const web = await frame.create('http://history-qa.example/data-probe');
      const cookie = 'qa_history=kept';
      // Seed web data as page data, independently of the Settings actions under test.
      await web.page.evaluate(`document.cookie = ${q(cookie + '; Path=/')}; undefined`);
      const cache = () => web.page.evaluate('fetch("/cache-probe").then(r => { if (!r.ok) throw Error(r.status); return r.text(); })');
      const requestCount = () => context.localFixtureRequests.filter(url => url === 'http://history-qa.example/cache-probe').length;
      const cached = await cache();
      const hits = requestCount();
      check(hits > 0, 'Cache fixture was not served');
      assert.equal(await cache(), cached);
      assert.equal(requestCount(), hits, 'Cache probe was not cached before deletion');
      const vault = await frame.open('vault.html#passwords');
      const passwords = () => vaultNames(vault.page);
      const originalVault = await passwords();
      assert.equal(originalVault.length, 1, 'CSV password fixture missing');
      await activate(frame, settings);
      assert.equal(await label(page, row('clear-browsing-data') + ' .ui-settings-row-desc'),
        '이 프로필에서 삭제할 방문 기간을 선택합니다');
      const view = await openFromSettings(frame, settings, row('view-browsing-history') + ' button', 'history-visits.html');
      const visits = (target, url) => target.evaluate(`chrome.history.getVisits({ url: ${q(url)} }).then(items =>
        items.map(item => item.visitTime).sort((a, b) => a - b))`);
      const day = ms => new Date(ms).toLocaleDateString('sv-SE');
      const visitDate = context.historySeed?.realMs;
      const now = new Date(), yesterday = new Date(now);
      yesterday.setDate(now.getDate() - 1);
      check(Number.isFinite(visitDate) && [day(now), day(yesterday)].includes(day(visitDate)), 'Real fixture visit is outside recent presets');
      const range = day(visitDate) === day(now) ? '#hv-today' : '#hv-yesterday';
      detail.realVisits = await visits(view.page, liveHistoryUrl);
      check(detail.realVisits.some(ms => Math.abs(ms - visitDate) < 1), 'Real Alloy visit timestamp missing in chrome.history');
      await click(view.page, range);
      await inputText(view.page, '#hv-query', 'real-alloy-visit');
      await view.page.key('Enter', 'Enter', 13);
      await until('filtered history results settled', async () => {
        const status = await label(view.page, '#hv-status');
        return status && !status.includes('찾는 중') && await ready(view.page, '#hv-results button[data-url=' + q(liveHistoryUrl) + ']');
      });
      await click(view.page, '#hv-results button[data-url=' + q(liveHistoryUrl) + ']');
      await until('real visit time rendered', () => ready(view.page, '#hv-detail-list .hv-time'));
      const times = await view.page.evaluate('[...document.querySelectorAll("#hv-detail-list .hv-time")].map(e => e.textContent)');
      assert.ok(times.includes(new Date(visitDate).toLocaleTimeString('en-GB', { hour12: false })), q(times));
      detail.screenshot = await e10Shot(context, view.page, 'history-visits');
      const historyOrigin = new URL(liveHistoryUrl).origin;
      const siteRoute = 'site-permissions?origin=' + encodeURIComponent(historyOrigin);
      await clickRoute(frame, view, '#hv-site-data', siteRoute);
      assert.equal(await value(view.page, '.settings-site-permission-form input'), historyOrigin);
      await assertQuiet(view.page);
      await frame.close(view);
      const removalCount = () => page.evaluate('window.qaHistoryRemovals.length');
      await page.evaluate(`(() => {
        window.qaHistoryRemovals = [];
        chrome.history.onVisitRemoved.addListener(event => window.qaHistoryRemovals.push(event));
      })()`);
      const clear = await openFromSettings(frame, settings, row('clear-browsing-data') + ' button',
        'history-visits.html#hv-range-delete-title');
      const history = clear.page;
      await until('range heading is scrolled into view and focused', () => history.evaluate(`(() => {
        const heading = document.querySelector('#hv-range-delete-title');
        const rect = heading.getBoundingClientRect();
        return document.activeElement === heading && rect.top >= 0 && rect.bottom <= innerHeight && scrollY > 0;
      })()`));
      const older = await visits(history, olderHistoryUrl);
      assert.deepEqual(older, [context.historySeed.olderMs]);
      assert.deepEqual(await visits(history, liveHistoryUrl), detail.realVisits, 'Opening the clear page deleted history');
      assert.equal(await removalCount(), 0);
      await click(history, range);
      await click(history, '#hv-range-delete');
      await until('range confirmation shown', () => ready(history, '#hv-range-confirm-yes'));
      assert.deepEqual(await visits(history, liveHistoryUrl), detail.realVisits);
      assert.equal(await removalCount(), 0);
      await click(history, '#hv-range-confirm-cancel');
      assert.deepEqual(await visits(history, liveHistoryUrl), detail.realVisits);
      assert.deepEqual(await visits(history, olderHistoryUrl), older);
      assert.equal(await removalCount(), 0);
      await click(history, '#hv-range-delete');
      const beforeConfirm = await frame.inventory();
      await click(history, '#hv-range-confirm-yes');
      await until('selected visits removed', async () => (await visits(history, liveHistoryUrl)).length === 0);
      await until('explicit deletion succeeded', async () =>
        (await label(history, '#hv-range-delete-status'))?.endsWith('방문 기록을 삭제했습니다.'));
      assert.deepEqual(await visits(history, olderHistoryUrl), older, 'Out-of-range visit was deleted');
      assert.ok((await web.page.evaluate('document.cookie')).split('; ').includes(cookie), 'History deletion cleared a cookie');
      assert.equal(await cache(), cached);
      assert.equal(requestCount(), hits, 'History deletion evicted the cached resource');
      assert.deepEqual(await passwords(), originalVault, 'History deletion changed the vault');
      await frame.unchanged(beforeConfirm);
      await assertQuiet(history);
      detail.range = { preset: range, preserved: older, removed: detail.realVisits, cookies: true, cache: true, passwords: true };
      await frame.close(clear);
      await frame.close(vault);
      await frame.close(web);
    }, 'Astra E10 §4 #1–2');
}

async function assertReadOnlyPreference(page, id, state) {
  const rowSelector = row(id);
  if (['managed', 'no_dictionaries'].includes(state.reason)) {
    const reason = state.reason === 'managed' ? '관리 정책에 따라 변경할 수 없습니다.' : '사용 가능한 맞춤법 사전이 없습니다.';
    await until(id + ' blocked state', async () => await label(page, rowSelector + ' .settings-row-reason') === reason);
    assert.equal(await attr(page, rowSelector + ' .ui-settings-row-ctrl', 'inert'), '');
  } else {
    check(['unsupported', 'unregistered', 'type_mismatch', 'unsupported_value'].includes(state.reason),
      'Unexpected preference failure: ' + q(state));
    await until(id + ' unsupported row is hidden', async () => await attr(page, rowSelector, 'hidden') !== null);
    assert.equal(await count(page, rowSelector + ' button'), 0);
  }
}

function countRedPixelsPng(png) {
  assert.equal(png.subarray(0, 8).toString('hex'), '89504e470d0a1a0a', 'Screenshot PNG signature');
  assert.equal(png.readUInt32BE(8), 13, 'PNG IHDR size');
  assert.equal(png.toString('ascii', 12, 16), 'IHDR');
  const width = png.readUInt32BE(16), height = png.readUInt32BE(20);
  assert.ok(width > 0 && height > 0 && png[24] === 8 && [2, 6].includes(png[25]) &&
    png[26] === 0 && png[27] === 0 && png[28] === 0, 'Expected non-interlaced RGB or RGBA screenshot');
  const channels = png[25] === 2 ? 3 : 4;
  const chunks = [];
  let endFound = false;
  for (let offset = 8; offset + 12 <= png.length;) {
    const length = png.readUInt32BE(offset);
    const type = png.toString('ascii', offset + 4, offset + 8);
    const end = offset + 8 + length;
    assert.ok(end + 4 <= png.length, 'Truncated PNG chunk: ' + type);
    if (type === 'IDAT') chunks.push(png.subarray(offset + 8, end));
    if (type === 'IEND') {
      endFound = true;
      break;
    }
    offset = end + 4;
  }
  assert.ok(endFound && chunks.length, 'PNG is missing image data or IEND');
  const stride = width * channels + 1;
  const scanlines = inflateSync(Buffer.concat(chunks), { maxOutputLength: height * stride });
  assert.equal(scanlines.length, height * stride, 'Unexpected PNG scanline length');

  let red = 0;
  for (let row = 0; row < scanlines.length; row += stride) {
    const filter = scanlines[row];
    assert.ok(filter <= 4, 'Unknown PNG filter: ' + filter);
    for (let x = 0; filter && x < stride - 1; x++) {
      const i = row + 1 + x;
      const left = x >= channels ? scanlines[i - channels] : 0;
      const above = row ? scanlines[i - stride] : 0;
      let predictor;
      switch (filter) {
        case 1: predictor = left; break;
        case 2: predictor = above; break;
        case 3: predictor = Math.floor((left + above) / 2); break;
        case 4: {
          const corner = row && x >= channels ? scanlines[i - stride - channels] : 0;
          const estimate = left + above - corner;
          const a = Math.abs(estimate - left), b = Math.abs(estimate - above), c = Math.abs(estimate - corner);
          predictor = a <= b && a <= c ? left : (b <= c ? above : corner);
          break;
        }
      }
      scanlines[i] = (scanlines[i] + predictor) & 0xff;
    }
    for (let i = row + 1; i < row + stride; i += channels) {
      if (scanlines[i] > 200 && scanlines[i + 1] < 50 && scanlines[i + 2] < 50) red++;
    }
  }
  return red;
}

async function languageChecks(context, frame, settings) {
  await checkCase(context, 'e10-languages', '기본 언어 · 맞춤법 검사', '#general',
    '언어 순서 저장·재개방과 맞춤법 검사 전환', '강제 언어·정책·사전 없는 상태 반영', async detail => {
      const page = settings.page;
      await clickRoute(frame, settings, rail('general'), 'general');
      assert.equal(await count(page, '[href^="chrome://settings/languages"]'), 0);
      const get = () => controls(page, 'get_language_settings');
      const { preferred_languages: lang, spellcheck_enabled: spell } = await get();
      assert.equal(lang.supported, true, 'Language ordering must be writable in the primary fixture');
      assert.equal(spell.supported, true, 'Spellcheck must be writable with the fixture dictionary');
      const before = await frame.inventory();
      const saveLanguages = async () => {
        const dialog = 'dialog.settings-dialog[open]';
        const ordered = dialog + ' select[aria-label="기본 언어"]';
        const open = () => click(page, row('preferred-languages') + ' button');
        const optionsOf = () => page.evaluate(`[...document.querySelector(${q(ordered)}).options].map(option => option.value)`);
        await open();
        assert.deepEqual(await optionsOf(), lang.value.selected);
        const draft = [...lang.value.selected];
        if (draft.length < 2) {
          const extra = lang.value.choices.find(tag => !draft.some(current => current.toLowerCase() === tag.toLowerCase()));
          await selectNative(page, dialog + ' select[aria-label="추가할 언어"]', extra);
          await textClick(page, dialog + ' button', '추가');
          draft.push(extra);
          await textClick(page, dialog + ' button', '위로');
        } else {
          await textClick(page, dialog + ' button', '아래로');
        }
        [draft[0], draft[1]] = [draft[1], draft[0]];
        assert.deepEqual(await optionsOf(), draft);
        const mark = page.requests.length;
        await textClick(page, dialog + ' button', '저장');
        await posted(page, mark, settingsPath, 'set_preferred_languages');
        await until('language dialog closes after save', async () => await count(page, dialog) === 0);
        const saved = (await get()).preferred_languages.value;
        assert.deepEqual(saved.selected, draft);
        assert.deepEqual(saved.forced, lang.value.forced);
        assert.ok(saved.forced.every(tag => saved.effective.includes(tag)));
        await reload(page);
        await open();
        assert.deepEqual(await optionsOf(), draft);
        await textClick(page, dialog + ' button', '취소');
        return saved;
      };
      const saved = detail.languages = await saveLanguages();
      detail.spellcheck = spell;
      assert.equal(typeof spell.value, 'boolean');
      const selector = toggle('spellcheck');
      const setSpellcheck = async enabled => {
        await activate(frame, settings);
        if (await attr(page, selector, 'aria-checked') !== String(enabled)) {
          const mark = page.requests.length;
          await setSwitch(page, selector, enabled);
          await posted(page, mark, settingsPath, 'set_spellcheck_enabled');
        }
        assert.equal((await get()).spellcheck_enabled.value, enabled);
      };
      const web = await frame.create(context.fixtureOrigin + '/spell-probe');
      const editor = '#ed';
      const typeWords = async text => {
        for (const key of text) {
          const space = key === ' ';
          const code = space ? 'Space' : 'Key' + key.toUpperCase();
          const event = { key, code, windowsVirtualKeyCode: space ? 32 : key.toUpperCase().charCodeAt(0) };
          await web.page.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', ...event });
          await web.page.send('Input.dispatchKeyEvent', { type: 'char', ...event, text: key, unmodifiedText: key });
          await web.page.send('Input.dispatchKeyEvent', { type: 'keyUp', ...event });
        }
        assert.equal(await web.page.evaluate('document.querySelector("#ed").textContent.replace(/\\u00a0/g, " ")'), text);
      };
      const measureSpell = async text => {
        await activate(frame, web);
        await web.page.evaluate('document.querySelector("#ed").replaceChildren()');
        await click(web.page, editor);
        await typeWords(text);
        await delay(700);
        const clip = await web.page.evaluate(`(() => {
          const { x, y, width, height } = document.querySelector(${q(editor)}).getBoundingClientRect();
          return { x, y, width, height, scale: 1 };
        })()`);
        const capture = () => web.page.send('Page.captureScreenshot',
          { format: 'png', clip, captureBeyondViewport: false, fromSurface: true }, 15_000);
        let image;
        try { image = await capture(); }
        catch (error) {
          if (!error.message.includes('CDP timeout')) throw error;
          image = await capture();
        }
        return countRedPixelsPng(Buffer.from(image.data, 'base64'));
      };
      try {
        const acceptLanguage = await web.page.evaluate(`fetch('/lang-probe', { cache: 'no-store' }).then(r => r.text())`);
        const actualTags = acceptLanguage.split(',').map(part => part.split(';')[0].trim().toLowerCase());
        const expectedTags = saved.effective.map(tag => tag.toLowerCase());
        // Chromium can insert base-language fallbacks and q values in the actual header.
        assert.equal(actualTags[0], expectedTags[0], acceptLanguage);
        assert.deepEqual(actualTags.filter(tag => expectedTags.includes(tag)), expectedTags, acceptLanguage);
        await setSpellcheck(true);
        await activate(frame, web);
        await click(web.page, editor);
        await typeWords('init ');
        await delay(2500);
        const onMisspelled = await measureSpell('speling ');
        const onValid = await measureSpell('spelling ');
        const onHello = await measureSpell('hello ');
        await setSpellcheck(false);
        const offMisspelled = await measureSpell('speling ');
        await setSpellcheck(true);
        const onAgainMisspelled = await measureSpell('speling ');
        detail.spellcheckEffect = { onMisspelled, onValid, onHello, offMisspelled, onAgainMisspelled, acceptLanguage };
        assert.ok(onMisspelled > 500, q(detail.spellcheckEffect));
        assert.equal(onValid, 0, q(detail.spellcheckEffect));
        assert.equal(onHello, 0, q(detail.spellcheckEffect));
        assert.equal(offMisspelled, 0, q(detail.spellcheckEffect));
        assert.ok(onAgainMisspelled > 500, q(detail.spellcheckEffect));
      } finally {
        try { await setSpellcheck(spell.value); }
        finally { await frame.close(web); }
      }
      await assertQuiet(page);
      await frame.unchanged(before, { expectedCreated: [web.page.targetId] });
      detail.screenshot = await e10Shot(context, page, 'general');
    }, 'Astra E10 §4 #9');
}

async function expectedPost(page, endpoint, operation, action, status) {
  const mark = page.requests.length;
  page.expectedRejection = endpoint;
  try {
    const result = await action();
    await posted(page, mark, endpoint, operation, status);
    return result;
  } finally { delete page.expectedRejection; }
}

async function extensionChecks(context, frame, settings) {
  await checkCase(context, 'e11-extension-shortcuts', '확장 실행 단축키 · 확장 프로그램', '#appearance · 설정 레일 → #extensions',
    '고정·미고정 MV3 팝업을 Window 1 실제 키로 한 번씩 실행', '미지원·충돌 409, 기존 키 보존, 해제된 키 재할당', async detail => {
      const page = settings.page;
      const marker = role('extensions-panel');
      const endpoint = '/v1/extensions';
      const extRail = '.settings-rail-extension';
      const from = async selector => {
        await clickRoute(frame, settings, selector, 'extensions');
        await until('extension management mounted', () => ready(page, marker));
        assert.equal(await label(page, '.settings-content h2'), '확장 프로그램');
        assert.equal(await count(page, '#devices, a[href="device-management.html"], a[href="vault.html"], a[href="terminal.html"]'), 0);
        await assertQuiet(page);
      };
      await clickRoute(frame, settings, rail('appearance'), 'appearance');
      await from(row('extension-shortcuts') + ' button');
      await clickRoute(frame, settings, rail('general'), 'general');
      await from(extRail);
      for (const [railId, route] of [['passwords', 'vault.html#settings-passwords'],
        ['context-awareness', 'context-activity.html#settings-context']]) {
        await clickRoute(frame, settings, rail(railId), route);
        await from(extRail);
      }
      const [pinned, unpinned, legacy] = context.extensionFixtures;
      const get = async () => {
        const reply = await host(page, endpoint, { action: 'list' });
        assert.equal(reply.status, 200);
        assert.equal(reply.body.ok, true);
        return reply.body.extensions;
      };
      const find = async item => (await get()).find(ext => ext.id === item.id);
      const listed = await get();
      assert.equal(listed.length, 3);
      for (const [expected, pinnedState, support] of [[pinned, true, true], [unpinned, false, true], [legacy, false, false]]) {
        const item = listed.find(ext => ext.id === expected.id);
        assert.equal(item?.enabled, true);
        assert.equal(item.pinned, pinnedState);
        assert.equal(item.supports_action_shortcut, support);
      }
      const field = (id, name) => role('ext-' + name) + '[data-ext-id=' + q(id) + ']';
      const card = item => '.ext-list .ui-card[data-ext-id=' + q(item.id) + ']';
      await until('popup-less extension is listed', () => ready(page, card(legacy)));
      assert.ok((await label(page, card(legacy))).includes('이 확장은 기본 팝업이 없어 나루에서 실행 단축키를 지원하지 않습니다.'));
      for (const name of ['shortcut-input', 'save-shortcut']) assert.equal(await attr(page, field(legacy.id, name), 'disabled'), '');
      const legacyBefore = await find(legacy);
      assert.equal(legacyBefore.user_shortcut, extensionKeys[2]);
      const beforeRejected = await frame.inventory();
      const rejection = await expectedPost(page, endpoint, 'set_shortcut', () =>
        host(page, endpoint, { action: 'set_shortcut', id: legacy.id, shortcut: extensionKeys[1] }), 409);
      assert.equal(rejection.body.error, 'unsupported_action');
      assert.deepEqual(await find(legacy), legacyBefore);
      await frame.unchanged(beforeRejected);

      const key = async shortcut => {
        const letter = shortcut.split('+').at(-1);
        await sendWindowKey(context.debug, { alt: true, shift: true, vk: letter.charCodeAt(0) });
      };
      const save = async (item, shortcut, conflict = false) => {
        const before = await frame.inventory();
        await inputText(page, field(item.id, 'shortcut-input'), shortcut);
        const press = () => click(page, field(item.id, 'save-shortcut'));
        if (conflict) {
          await expectedPost(page, endpoint, 'set_shortcut', press, 409);
          await until('UI reports conflicting extension chord', () => ready(page, card(item) + ' ' + role('ext-shortcut-error')));
          assert.ok(await label(page, card(item) + ' ' + role('ext-shortcut-error')));
        } else {
          const mark = page.requests.length;
          await press();
          await posted(page, mark, endpoint, 'set_shortcut');
          await until('extension shortcut input repainted', async () =>
            await ready(page, field(item.id, 'shortcut-input')) && await value(page, field(item.id, 'shortcut-input')) === shortcut);
          await assertQuiet(page);
        }
        await frame.unchanged(before);
        await delay(150);
      };
      const launch = async (item, shortcut) => {
        await activate(frame, settings);
        await click(page, '.settings-content h2');
        const before = await frame.inventory();
        await key(shortcut);
        const popupUrl = 'chrome-extension://' + item.id + '/popup.html';
        const added = async () => (await frame.targets()).filter(t => !before.targets.some(old => old.id === t.id));
        const target = await until('one extension popup from ' + shortcut, async () =>
          (await added()).find(t => t.url === popupUrl));
        const popup = await connectTarget(context, target, context.debug.port);
        try {
          await locationIs(popup, popupUrl);
          assert.equal(await popup.evaluate('document.title'), item.name);
          assert.deepEqual((await added()).map(t => t.id), [target.id], 'One chord must open exactly one popup');
          assert.deepEqual(tabIds(await frame.snapshot()), tabIds(before.win), 'Popup chord created a browser tab');
          assert.equal((await frame.snapshot()).active_tab_id, settings.id);
        } finally { await popup.closeTarget(); }
        await frame.unchanged(before, { expectedCreated: [target.id] });
        return target.id;
      };
      const noLaunch = async shortcut => {
        await activate(frame, settings);
        await click(page, '.settings-content h2');
        const before = await frame.inventory();
        await key(shortcut);
        await delay(400);
        await frame.unchanged(before);
      };
      await save(pinned, extensionKeys[0]);
      await save(unpinned, extensionKeys[1]);
      detail.initialPopups = [await launch(pinned, extensionKeys[0]), await launch(unpinned, extensionKeys[1])];
      await noLaunch(extensionKeys[2]);
      await save(unpinned, extensionKeys[2]);
      detail.legacyReassignedPopup = await launch(unpinned, extensionKeys[2]);
      assert.equal((await find(legacy)).user_shortcut, extensionKeys[2]);
      await save(unpinned, extensionKeys[0], true);
      assert.equal((await find(unpinned)).user_shortcut, extensionKeys[2]);
      assert.equal(await value(page, field(unpinned.id, 'shortcut-input')), extensionKeys[2]);
      detail.conflictPreservedPopup = await launch(unpinned, extensionKeys[2]);
      await reload(page);
      await until('extension cards remounted after deliberate conflict', () => ready(page, card(pinned)));
      await assertQuiet(page);
      detail.screenshot = await e10Shot(context, page, 'extensions');
      const mutate = async (item, name, action) => {
        const before = await frame.inventory();
        const mark = page.requests.length;
        await click(page, field(item.id, name));
        await posted(page, mark, endpoint, action);
        await frame.unchanged(before);
        await assertQuiet(page);
        await delay(150);
      };
      await mutate(pinned, 'toggle-enable', 'set_enabled');
      assert.equal((await find(pinned)).enabled, false);
      await noLaunch(extensionKeys[0]);
      await save(unpinned, extensionKeys[0]);
      detail.afterDisablePopup = await launch(unpinned, extensionKeys[0]);
      await mutate(unpinned, 'remove', 'remove');
      assert.equal(await find(unpinned), undefined);
      await noLaunch(extensionKeys[0]);
      await mutate(pinned, 'toggle-enable', 'set_enabled');
      detail.afterRemovePopup = await launch(pinned, extensionKeys[0]);
    }, 'Astra E11 §B · E10 §4 #8/#10');
}

async function extensionPopupOwnerCloseChecks(context, exe) {
  await checkCase(context, 'e11-extension-popup-owner-close', '확장 팝업 소유 창 종료', '격리 Debug Window 1',
    '고정 확장 팝업이 열린 상태에서 마지막 일반 창 종료', '종료 코드 0과 잔존 시험 PID 0개', async detail => {
      let pinned;
      const isoApp = startApp(context, exe, 'extowner', await A.reservePort(), true, true, {
        startUrl: newtabUrl,
        prepare(profile) { [pinned] = prepareExtensions(context, profile); },
      });
      const clients = () => context.clients.filter(client => Number(new URL(client.socket.url).port) === isoApp.port);
      const shutdown = isoApp.stopDetails = detail.shutdown = {};
      try {
        const { frame, settings } = await debugWindow(context, isoApp, detail);
        const page = settings.page;
        const panel = role('extensions-panel');
        const field = name => role('ext-' + name) + '[data-ext-id=' + q(pinned.id) + ']';
        await clickRoute(frame, settings, '.settings-rail-extension', 'extensions');
        await inputText(page, field('shortcut-input'), extensionKeys[0]);
        const mark = page.requests.length;
        await click(page, field('save-shortcut'));
        await posted(page, mark, '/v1/extensions', 'set_shortcut');
        const { body } = await host(page, '/v1/extensions', { action: 'list' });
        assert.equal(body.extensions.find(item => item.id === pinned.id)?.user_shortcut, extensionKeys[0]);
        await click(page, '.settings-content h2');
        const before = await frame.inventory();
        assert.deepEqual(before.targets.map(target => target.url).filter(url =>
          url.startsWith(extension + 'frame-shell.html?pane=topbar&win=')), [topbarUrl(1)]);

        await sendWindowKey(isoApp, { alt: true, shift: true, vk: 'K'.charCodeAt(0) });
        const popupUrl = 'chrome-extension://' + pinned.id + '/popup.html';
        const target = await until('pinned extension popup in isolated Window 1', async () =>
          (await frame.targets()).find(item => item.url === popupUrl && !before.targets.some(old => old.id === item.id)));
        const popup = await connectTarget(context, target, isoApp.port);
        await locationIs(popup, popupUrl);
        assert.equal(await popup.evaluate('document.title'), pinned.name);
        assert.deepEqual(tabIds(await frame.snapshot()), tabIds(before.win));
        detail.popup = { url: popupUrl, targetId: target.id, ownerWindowId: frame.id };

        isoApp.observedPids = [...new Set([...isoApp.observedPids, ...await appProcesses(isoApp)])];
        // Arm the real frame action in its renderer so it survives closing the debugger sockets.
        await frame.page.evaluate(`void setTimeout(() => window.naruApi('POST', '/v1/frame', ${q({
          action: 'close_window', window_id: frame.id,
        })}), 5000)`);
        const isolatedClients = clients();
        for (const client of isolatedClients) client.close();
        await until('isolated debugger sockets disconnected', () =>
          isolatedClients.every(client => client.socket.readyState === WebSocket.CLOSED), 2000);
        assert.ok((await frame.targets()).some(item => item.id === target.id && item.url === popupUrl),
          'The popup must remain open after detaching its debugger');
        detail.popup.openAfterDebuggerDetach = true;
        await stopApp(isoApp, shutdown, { ownerCloseRequested: true });
        assert.equal(detail.shutdown.exit.code, 0);
        assert.equal(detail.shutdown.remainingPids.length, 0);
      } finally {
        for (const client of clients()) client.close();
        if (!isoApp.exit) {
          const cleanup = detail.cleanup = {};
          await cleanupApp(isoApp, cleanup).catch(error => { cleanup.error = error.message; });
        }
      }
    }, 'Astra E11 §B');
}

async function ownershipChecks(context, frame, settings) {
  await checkCase(context, 'e10-ownership', '북마크 가져오기 · 브라우저 가져오기 · 나루 CLI', 'Window 1 및 Window 2',
    '각 페이지를 소유 창에서 한 번만 만들고 두 번째 클릭에서 재사용', '다른 창과 탭 상태 보존', async detail => {
      const page = settings.page;
      const transfer = row('import-bookmarks') + ' button';
      for (const [section, selector, route] of [
        ['general', transfer, 'bookmark-transfer.html'],
        ['general', row('import-browser') + ' button', 'browser-import.html'],
        ['developers', row('naru-cli') + ' button.ui-button--solid', 'profile-cli.html'],
      ]) {
        await clickRoute(frame, settings, rail(section), section);
        if (route === 'profile-cli.html') assert.equal(await label(page, selector), '사용법 열기');
        const open = reuse => openFromSettings(frame, settings, selector, route, reuse);
        const first = await open();
        const second = await open(first);
        assert.equal(second.id, first.id);
        assert.equal(second.page.targetId, first.page.targetId);
        detail[route] = { hostTabId: first.id, cdpTargetId: first.page.targetId, reused: true };
      }
      const firstWindow = await frame.snapshot();
      const before = await frame.targets();
      await frame.action({ action: 'new_window' });
      const second = await windowFrame(context, 2);
      try {
        await until('Window 2 starts with one normal tab', async () => (await second.snapshot()).tabs.length === 1);
        const known = new Set(before.map(t => t.id));
        const additions = (await second.targets()).filter(t => !known.has(t.id));
        assert.ok(additions.every(t => t.url === newtabUrl || /[?&]win=2(?:&|$)/.test(t.url)), q(additions));
        const secondSettings = await second.open('settings.html#general');
        const destination = await openFromSettings(second, secondSettings, transfer, 'bookmark-transfer.html');
        assert.notEqual(destination.page.targetId, detail['bookmark-transfer.html'].cdpTargetId);
        const current = await frame.snapshot();
        assert.deepEqual(tabIds(current), tabIds(firstWindow));
        assert.equal(current.tabs.filter(t => t.url === routeUrl('bookmark-transfer.html')).length, 1);
        detail.window2 = { hostTabId: destination.id, cdpTargetId: destination.page.targetId };
      } finally {
        await second.closeWindow();
      }
    }, 'Astra E10 §1');
}

// Windows owns the Vault picker and enrolment dialogs. Scope keyboard/button input
// to the exact dialog titles, our hidden desktop and the PID of this launch.
async function vaultDialogs(app, steps) {
  const pids = await appProcesses(app);
  check(pids.length, 'Cannot identify the isolated Vault dialog owner');
  await powershell(`
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
public static class NaruQaVaultDialog {
  delegate bool EnumWindow(IntPtr hwnd, IntPtr arg);
  [StructLayout(LayoutKind.Sequential)] struct Rect { public int Left, Top, Right, Bottom; }
  [DllImport("user32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
  static extern IntPtr OpenDesktop(string name, uint flags, bool inherit, uint access);
  [DllImport("user32.dll")] static extern bool CloseDesktop(IntPtr desk);
  [DllImport("user32.dll")] static extern bool EnumDesktopWindows(IntPtr desk, EnumWindow fn, IntPtr arg);
  [DllImport("user32.dll")] static extern bool EnumChildWindows(IntPtr hwnd, EnumWindow fn, IntPtr arg);
  [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
  [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr hwnd);
  [DllImport("user32.dll")] static extern bool IsWindowEnabled(IntPtr hwnd);
  [DllImport("user32.dll")] static extern bool GetClientRect(IntPtr hwnd, out Rect bounds);
  [DllImport("user32.dll")] static extern IntPtr GetDlgItem(IntPtr hwnd, int id);
  [DllImport("user32.dll")] static extern int GetDlgCtrlID(IntPtr hwnd);
  [DllImport("user32.dll")] static extern IntPtr SendMessage(IntPtr hwnd, uint msg, IntPtr w, IntPtr l);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetWindowText(IntPtr hwnd, StringBuilder text, int size);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetClassName(IntPtr hwnd, StringBuilder text, int size);
  [DllImport("user32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
  static extern IntPtr SendMessageTimeout(IntPtr hwnd, uint msg, IntPtr w, string text, uint mode, uint ms, out IntPtr result);
  [DllImport("user32.dll")] static extern bool PostMessage(IntPtr hwnd, uint msg, IntPtr w, IntPtr l);
  public static void Submit(string desktop, uint[] pids, string title, string value, int editId, int buttonId) {
    IntPtr desk = OpenDesktop(desktop, 0, false, 0x0041);
    if (desk == IntPtr.Zero) throw new System.ComponentModel.Win32Exception();
    try {
      for (int i = 0; i < 100; i++) {
        IntPtr dialog = IntPtr.Zero;
        EnumDesktopWindows(desk, delegate(IntPtr hwnd, IntPtr arg) {
          uint pid;
          GetWindowThreadProcessId(hwnd, out pid);
          var text = new StringBuilder(256);
          GetWindowText(hwnd, text, text.Capacity);
          if (IsWindowVisible(hwnd) && Array.IndexOf(pids, pid) >= 0 && text.ToString() == title) {
            dialog = hwnd;
            return false;
          }
          return true;
        }, IntPtr.Zero);
        if (dialog != IntPtr.Zero) {
          IntPtr ok = GetDlgItem(dialog, buttonId > 0 ? buttonId : 1);
          IntPtr input = editId > 0 ? GetDlgItem(dialog, editId) : IntPtr.Zero;
          if (editId == -1) {
            // Explorer IFileDialog contains an edit in the File name combo (ctrl id 1001).
            IntPtr combo = GetDlgItem(dialog, 1148);
            IntPtr fallbackEdit = IntPtr.Zero;
            EnumChildWindows(combo == IntPtr.Zero ? dialog : combo, delegate(IntPtr hwnd, IntPtr arg) {
              var cls = new StringBuilder(64);
              GetClassName(hwnd, cls, cls.Capacity);
              if (cls.ToString() == "Edit" && IsWindowVisible(hwnd) && IsWindowEnabled(hwnd)) {
                if (GetDlgCtrlID(hwnd) == 1001) {
                  input = hwnd;
                  return false;
                }
                if (fallbackEdit == IntPtr.Zero) fallbackEdit = hwnd;
              }
              return true;
            }, IntPtr.Zero);
            if (input == IntPtr.Zero) input = fallbackEdit;
          }
          Rect bounds;
          if (ok != IntPtr.Zero && IsWindowVisible(ok) && IsWindowEnabled(ok) && GetClientRect(ok, out bounds) &&
              bounds.Right > 0 && bounds.Bottom > 0 && (editId == 0 || input != IntPtr.Zero)) {
            if (editId == -1) {
              SendMessage(input, 0x00B1, IntPtr.Zero, new IntPtr(-1));
              IntPtr result;
              if (SendMessageTimeout(input, 0x00C2, new IntPtr(1), value, 2, 2000, out result) == IntPtr.Zero)
                throw new InvalidOperationException("Could not enter fixture text");
              var entered = new StringBuilder(Math.Max(256, value.Length + 16));
              GetWindowText(input, entered, entered.Capacity);
              if (entered.ToString() != value) {
                if (SendMessageTimeout(input, 0x000c, IntPtr.Zero, value, 2, 2000, out result) == IntPtr.Zero ||
                    result == IntPtr.Zero) throw new InvalidOperationException("Could not enter fixture text");
              }
              Thread.Sleep(100);
            } else if (editId > 0) {
              IntPtr result;
              if (SendMessageTimeout(input, 0x000c, IntPtr.Zero, value, 2, 2000, out result) == IntPtr.Zero ||
                  result == IntPtr.Zero) throw new InvalidOperationException("Could not enter fixture text");
            }
            IntPtr point = new IntPtr((bounds.Bottom / 2 << 16) | (bounds.Right / 2));
            if (!PostMessage(ok, 0x0200, IntPtr.Zero, point) ||
                !PostMessage(ok, 0x0201, new IntPtr(1), point) || !PostMessage(ok, 0x0202, IntPtr.Zero, point))
              throw new InvalidOperationException("Could not click the visible Vault dialog button");
            return;
          }
        }
        Thread.Sleep(100);
      }
      throw new TimeoutException("Owned Vault dialog not found: " + title);
    } finally { CloseDesktop(desk); }
  }
}
'@
    $steps = ConvertFrom-Json $env:NARU_QA_DIALOG_STEPS
    foreach ($step in $steps) {
      $btn = if ($null -ne $step.button) { [int]$step.button } else { 1 }
      [NaruQaVaultDialog]::Submit($env:NARU_QA_DESKTOP, [uint32[]]($env:NARU_QA_PIDS -split ','), $step.title, $step.value, $step.edit, $btn)
    }`, {
    ...app.env, NARU_QA_DESKTOP: app.desktop, NARU_QA_PIDS: pids.join(','), NARU_QA_DIALOG_STEPS: q(steps),
  }, 42_000);
}

async function vaultNames(page) {
  const reply = await host(page, '/v1/vault', { action: 'list' });
  assert.equal(reply.status, 200);
  assert.equal(reply.body.ok, true, q(reply.body));
  return reply.body.names;
}

async function vaultImportChecks(context, frame, settings) {
  await checkCase(context, 'e10-vault-csv', '금고 · 브라우저 CSV', 'vault.html → #settings-passwords',
    '실제 파일 선택 → 미리보기 → 명시적 가져오기', 'Chromium 안내 제거, 미리보기 전후 저장 건수 확인', async detail => {
      const page = settings.page;
      async function absent() {
        assert.equal(await count(page, '#vault-login-import'), 0);
        assert.equal(await count(page, '[href^="chrome://password-manager"],[href^="chrome://settings/passwords"]'), 0);
        check(!/Chromium.{0,50}(?:CSV|비밀번호 관리자)|(?:CSV|비밀번호 관리자).{0,50}Chromium/i.test(
          await page.evaluate('document.body.innerText')), 'Stale Chromium password-manager CSV notice');
      }
      await clickRoute(frame, settings, rail('passwords'), 'vault.html#settings-passwords');
      await absent();
      const topology = await frame.inventory();
      const enroll = row('enroll-vault') + ' button';
      const secret = 'isolated-qa-fixture-' + randomUUID();
      const enrollSteps = [
        { title: '나루 Vault 마스터 잠금 설정', value: secret, edit: 100 },
        { title: '나루 Vault 마스터 잠금 확인', value: secret, edit: 100 },
        { title: '나루 Vault 복구 키 보관', value: '', edit: 0 },
      ];
      const enrollment = page.requests.length;
      await click(page, enroll);
      await vaultDialogs(context.debug, enrollSteps);
      await posted(page, enrollment, '/v1/vault', 'enroll_lock');
      assert.deepEqual(await vaultNames(page), []);
      await assertQuiet(page);
      const standalone = await frame.inventory();
      await click(page, row('open-vault') + ' a');
      await frame.active(routeUrl('vault.html#passwords'), standalone, settings);
      await absent();
      await page.evaluate('history.back()');
      await locationIs(page, routeUrl('vault.html#settings-passwords'));
      const file = path.join(context.root, 'qa-browser-passwords.csv');
      fs.writeFileSync(file, 'name,url,username,password\r\nQA fixture,https://vault-qa.example/,qa,qa-synthetic-password\r\n',
        { flag: 'wx' });
      await click(page, row('import-passwords') + ' button');
      const dialog = 'dialog.settings-dialog[open]';
      await click(page, dialog + ' .settings-select > button');
      await click(page, '[role="listbox"] [data-id="browser_csv"]');
      const mark = page.requests.length;
      await textClick(page, dialog + ' button', '파일 선택');
      await vaultDialogs(context.debug, [{ title: '나루 Vault 가져오기 파일 선택', value: file, edit: -1 }]);
      await posted(page, mark, '/v1/vault', 'preview_import');
      await until('one valid CSV password in preview', async () =>
        (await label(page, dialog + ' .vault-settings-status'))?.includes('가져오기 가능 1개 · 중복 0개 · 오류 0개'));
      assert.deepEqual(await vaultNames(page), []);
      assert.equal(page.requests.slice(mark).filter(r => r.operation === 'commit_import').length, 0);
      await textClick(page, dialog + ' button', '가져오기');
      await posted(page, mark, '/v1/vault', 'commit_import');
      await until('one imported password reported', async () =>
        (await label(page, dialog + ' .vault-settings-status'))?.includes('항목 1개를 가져왔습니다.'));
      const names = await vaultNames(page);
      assert.equal(names.length, 1);
      await textClick(page, dialog + ' button', '닫기');
      await frame.unchanged(topology);
      detail.screenshot = await e10Shot(context, page, 'vault');
      detail.imported = names.length;
    }, 'Astra E10 §4 #11');
}

async function newtabNavigationChecks(context, frame, settings) {
  await checkCase(context, 'e10-newtab-navigation', '새 탭 검색 · 옆에 열기 · Alt+Enter', 'Window 1 / newtab.html',
    '검색·주소·바로가기의 현재 탭과 출발 탭 바로 뒤 삽입', '한글 조합 중과 열 수 없는 로컬 경로는 이동 0회', async detail => {
      await clickRoute(frame, settings, rail('general'), 'general');
      const prefs = settings.page;
      if (!/Bing/i.test(await label(prefs, row('default-search-engine') + ' .settings-select > button') || '')) {
        await choose(prefs, 'default-search-engine', 'bing');
      }
      await until('Bing is the default search engine', async () =>
        /Bing/i.test(await label(prefs, row('default-search-engine') + ' .settings-select > button') || ''));
      await clickRoute(frame, settings, rail('appearance'), 'appearance');
      if ((await controls(prefs, 'get_all')).settings.new_tab_position !== 'bottom') {
        const mark = prefs.requests.length;
        await choose(prefs, 'new-tab-position', 'bottom');
        await posted(prefs, mark, settingsPath, 'set_new_tab_position');
      }
      assert.equal((await controls(prefs, 'get_all')).settings.new_tab_position, 'bottom');
      const source = await frame.create();
      const trailing = await frame.create('http://nav-qa.example/trailing');
      await activate(frame, source);
      const page = source.page;
      const navReplies = [];
      let awaitingCurrent = null;
      let resolveCurrent = null;
      page.listeners.push(({ method, params }) => {
        if (method !== 'Runtime.bindingCalled' || params.name !== '__qaNavReply') return;
        const entry = JSON.parse(params.payload);
        navReplies.push(entry);
        if (entry?.req?.disposition === 'current' && resolveCurrent) {
          resolveCurrent();
          resolveCurrent = null;
        }
      });
      await page.send('Runtime.addBinding', { name: '__qaNavReply' });
      const installNavTapScript = `(() => {
        if (location.href !== ${q(newtabUrl)} || window.__qaNavTapInstalled) return;
        window.__qaNavTapInstalled = true;
        const orig = window.fetch.bind(window);
        window.fetch = async (input, init) => {
          const res = await orig(input, init);
          const url = typeof input === 'string' ? input : input?.url || '';
          if (url === ${q(apiOrigin + navigatePath)} && String(init?.method || 'GET').toUpperCase() === 'POST') {
            try {
              const text = await res.clone().text();
              let req = null;
              try { req = JSON.parse(String(init?.body || '')); } catch {}
              window.__qaNavReply(JSON.stringify({ status: res.status, body: JSON.parse(text), req }));
            } catch (err) {
              window.__qaNavReply(JSON.stringify({ status: res.status, error: String(err?.message || err) }));
            }
          }
          return res;
        };
      })()`;
      await page.send('Page.addScriptToEvaluateOnNewDocument', { source: installNavTapScript });
      await page.evaluate(installNavTapScript);
      const input = role('start-input');
      const submit = role('start-submit');
      const searchOrigin = 'https://www.bing.com';
      const title = 'Naru QA offline result';
      const hits = await offlineHttps(context, page, url =>
        url.origin === searchOrigin && url.pathname === '/search' ? html('<title>' + title + '</title><p>' + title + '</p>') : '',
      {
        continuePatterns: ['http://nav-qa.example/*'],
        beforeRelease: async () => {
          if (awaitingCurrent) await Promise.race([awaitingCurrent, delay(2000)]);
        },
      });
      const searchMatches = text => href => {
        const url = new URL(href);
        return url.origin === searchOrigin && url.pathname === '/search' && url.searchParams.get('q') === text;
      };
      async function backToNewtab() {
        if (await page.evaluate('location.href') !== newtabUrl) await go(page, 'newtab.html');
        await page.evaluate(installNavTapScript);
        await activate(frame, source);
        await until('search mode active in Window 1', async () => await attr(page, role('mode-search'), 'aria-pressed') === 'true');
        await until('newtab search controls ready', async () => await ready(page, input) && await ready(page, submit));
        if (await ready(page, role('start-message'))) await click(page, role('mode-search'));
        await assertQuiet(page);
      }
      const assertNavigationReply = async (request, result) => {
        await until('newtab navigation response body', () => {
          check(!request.responseError, request.responseError);
          return request.response !== undefined;
        }, 5000);
        assert.equal(request.response?.ok, true, q(request));
        assert.equal(request.response.window_id, frame.id, q(request));
        assert.equal(request.response.tab_id, result.id, q(request));
        assert.equal(request.response.url, result.url, q(request));
      };
      async function current(text, expected, trigger = () => click(page, submit)) {
        const before = await frame.inventory();
        const mark = page.requests.length, hitMark = hits.length;
        const proxy = context.proxyEvents.length;
        const replyMark = navReplies.length;
        awaitingCurrent = new Promise(resolve => { resolveCurrent = resolve; });
        try {
          await trigger();
          const result = await frame.active(expected, before, source);
          const request = await posted(page, mark, navigatePath);
          assert.equal(request.disposition, 'current');
          assert.equal(request.text, text);
          await until('current newtab navigation reply', () => navReplies.slice(replyMark).length >= 1);
          assert.equal(navReplies.slice(replyMark).length, 1);
          const captured = navReplies[replyMark];
          assert.ok(!captured.error, q(captured));
          assert.equal(captured.status, 200, q(captured));
          assert.equal(captured.body?.ok, true, q(captured));
          assert.equal(captured.body.window_id, frame.id, q(captured));
          assert.equal(captured.body.tab_id, result.id, q(captured));
          assert.equal(captured.body.url, result.url, q(captured));
          assert.equal(page.requests.slice(mark).filter(r => r.path === '/v1/newtab-search').length, 0);
          if (typeof expected === 'function') {
            assert.equal(await page.evaluate('document.title'), title);
            const docs = hits.slice(hitMark).filter(hit => hit.resourceType === 'Document');
            assert.deepEqual(docs.map(hit => hit.url), [result.url]);
            assert.ok(docs.every(hit => hit.fulfilled));
            assert.ok(!context.proxyEvents.slice(proxy).some(event => event.host?.includes('bing.com') && !event.blocked));
          }
          await assertQuiet(page);
          return { input: text, url: result.url, hostTabId: result.id, cdpTargetId: page.targetId, reply: captured.body };
        } finally {
          awaitingCurrent = null;
          resolveCurrent = null;
        }
      }
      detail.current = [];
      for (const text of ['고래', 'me@example.com', 'inventory/readme.txt', 'about:blank 뜻', 'chrome://settings 사용법']) {
        await backToNewtab();
        await inputText(page, input, text);
        const result = await current(text, searchMatches(text));
        if (text === 'inventory/readme.txt') assert.equal(result.url, searchOrigin + '/search?q=inventory%2Freadme%2Etxt');
        detail.current.push(result);
      }
      await backToNewtab();
      const direct = 'http://nav-qa.example/direct';
      await inputText(page, input, direct);
      detail.current.push(await current(direct, direct));
      await backToNewtab();
      const shortcutUrl = 'http://nav-qa.example/shortcut';
      await until('shortcut form opened', async () => {
        if (await ready(page, '#shortcut-name')) return true;
        if (await ready(page, role('shortcut-add'))) await click(page, role('shortcut-add'));
        return await ready(page, '#shortcut-name');
      });
      await inputText(page, '#shortcut-name', 'QA shortcut');
      await inputText(page, '#shortcut-url', shortcutUrl);
      await click(page, role('shortcut-save'));
      await until('saved shortcut button', () => ready(page, role('shortcut-open')));
      detail.current.push(await current(shortcutUrl, shortcutUrl, () => textClick(page, role('shortcut-open'), 'QA shortcut')));
      detail.beside = [];
      for (const [kind, trigger] of [['button', () => click(page, role('start-open-beside'))],
        ['Alt+Enter', () => chord(page, { alt: true, key: 'Enter', code: 'Enter', vk: 13 })]]) {
        await backToNewtab();
        const destination = 'http://nav-qa.example/beside-' + (kind === 'button' ? 'button' : 'keyboard');
        await inputText(page, input, destination);
        const before = await frame.inventory();
        const expectedOrder = tabIds(before.win);
        const index = expectedOrder.indexOf(source.id);
        assert.ok(index >= 0 && index + 1 < expectedOrder.length, 'Source cannot be last when default placement is bottom');
        const mark = page.requests.length;
        const replyMark = navReplies.length;
        await trigger();
        const opened = await frame.active(destination, before);
        expectedOrder.splice(index + 1, 0, opened.id);
        assert.deepEqual(tabIds(opened.win), expectedOrder);
        assert.equal(await page.evaluate('location.href'), newtabUrl);
        assert.equal(await value(page, input), destination);
        const request = await posted(page, mark, navigatePath);
        assert.equal(request.disposition, 'beside');
        assert.equal(request.text, destination);
        await assertNavigationReply(request, opened);
        assert.equal(navReplies.slice(replyMark).length, 1);
        assert.deepEqual(navReplies[replyMark].body, request.response);
        await assertQuiet(page);
        await assertQuiet(opened.page);
        detail.beside.push({ kind, sourceIndex: index, destinationIndex: index + 1, hostTabId: opened.id,
          cdpTargetId: opened.page.targetId, reply: request.response });
        await frame.close(opened);
      }
      await backToNewtab();
      await inputText(page, input, '');
      const composed = '한글 조합 검색';
      await page.evaluate(`(() => {
        window.qaImeEvents = [];
        for (const type of ['compositionstart', 'compositionend', 'keydown']) {
          document.querySelector(${q(input)}).addEventListener(type, event => {
            window.qaImeEvents.push({ type, key: event.key, data: event.data, isComposing: event.isComposing, trusted: event.isTrusted });
          }, { capture: true });
        }
      })()`);
      const composing = await frame.inventory();
      const compositionMark = page.requests.length;
      await page.send('Input.imeSetComposition', { text: composed, selectionStart: composed.length, selectionEnd: composed.length });
      await page.key('Enter', 'Enter', 229);
      await delay(400);
      const events = await page.evaluate('window.qaImeEvents');
      assert.ok(events.some(e => e.type === 'compositionstart' && e.trusted), q(events));
      assert.ok(events.some(e => e.type === 'keydown' && e.isComposing && e.trusted), q(events));
      assert.equal(page.requests.slice(compositionMark).filter(r => r.path === navigatePath || r.path === '/v1/newtab-search').length, 0);
      await frame.unchanged(composing);
      await page.send('Input.insertText', { text: composed });
      // Blink emits compositionend with isTrusted=false for CDP Input.insertText. pages.js clears composing on that event, and real Enter below verifies submission.
      await until('composition committed', () => page.evaluate(`window.qaImeEvents.some(e => e.type === "compositionend" && e.data === ${q(composed)})`));
      assert.equal(await value(page, input), composed);
      detail.ime = await current(composed, searchMatches(composed), async () => {
        await page.send('Input.dispatchKeyEvent', {
          type: 'rawKeyDown', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13, text: '\r', unmodifiedText: '\r',
        });
        await page.send('Input.dispatchKeyEvent', {
          type: 'char', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13, text: '\r', unmodifiedText: '\r',
        });
        await page.send('Input.dispatchKeyEvent', {
          type: 'keyUp', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13,
        });
      });
      const invalidPaths = [path.join(context.root, 'cannot-open.txt'), '.\\cannot-open.txt', './cannot-open.txt',
        '../cannot-open.txt', '..\\cannot-open.txt', '\\cannot-open.txt', 'C:cannot-open.txt'];
      const message = role('start-message');
      const rejected = [];
      for (const invalid of invalidPaths) {
        for (const [disposition, button] of [['current', submit], ['beside', role('start-open-beside')]]) {
          await backToNewtab();
          const before = await frame.inventory();
          const mark = page.requests.length, networkMark = hits.length, proxyMark = context.proxyEvents.length;
          const description = q([invalid, disposition]);
          await inputText(page, input, invalid);
          await click(page, button);
          await until('unopenable local path error ' + description, () => ready(page, message));
          assert.match(await label(page, message), /로컬 HTML·PDF·웹 보관 파일/, description);
          await assertQuiet(page, message);
          await delay(400);
          await frame.unchanged(before);
          assert.equal(await value(page, input), invalid);
          assert.equal(page.requests.slice(mark).filter(r => [navigatePath, '/v1/newtab-search'].includes(r.path)).length,
            0, description);
          assert.equal(hits.length, networkMark, description);
          assert.deepEqual(context.proxyEvents.slice(proxyMark), [], 'Unexpected proxy requests for ' + description);

          const apiBefore = await frame.inventory();
          const reply = await expectedPost(page, navigatePath, undefined, () =>
            host(page, navigatePath, { input: invalid, disposition }), 400);
          assert.equal(reply.status, 400, description);
          assert.equal(reply.body.ok, false, description);
          assert.equal(reply.body.error, 'local_path_not_supported', description);
          await frame.unchanged(apiBefore);
          rejected.push({ input: invalid, disposition, status: reply.status, error: reply.body.error });
        }
      }
      assert.equal((await frame.snapshot()).tabs.filter(tab => tab.url === 'about:blank').length, 0);
      detail.invalidLocalPath = { preserved: source.id, leaked: false, rejected };
      await frame.close(source);
      await frame.close(trailing);
    }, 'Astra E10 §4 #5 · 판결 #9 §C');
}

async function omniboxChecks(context, frame) {
  await checkCase(context, 'e10-omnibox', '주소 및 검색창', 'Window 1 topbar',
    '공백 포함 로컬 URL과 Bing 검색의 동일 탭 네비게이션', '새 탭 검색 IPC 및 외부 전송 0건', async detail => {
      const source = await frame.create();
      const page = source.page;
      const title = 'Naru QA offline result';
      const hits = await offlineHttps(context, page, url => url.hostname === 'www.bing.com' && url.pathname === '/search'
        ? html('<title>' + title + '</title>') : '');
      const start = context.fixtureOrigin + '/reports/Q4';
      detail.destinations = [];
      for (const [text, predicate, expectedTitle] of [
        [start + ' plan#review', start + '%20plan#review', 'Local Q4 Report'],
        ...['about:blank 뜻', 'chrome://settings 사용법'].map(term => [term, href => {
          const url = new URL(href);
          return url.origin === 'https://www.bing.com' && url.pathname === '/search' && url.searchParams.get('q') === term;
        }, title]),
      ]) {
        const before = await frame.inventory();
        const mark = frame.page.requests.length, sourceMark = page.requests.length, intercepts = hits.length;
        await inputText(frame.page, role('frame-omnibox'), text);
        const enter = { key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13 };
        await frame.page.send('Input.dispatchKeyEvent', { type: 'keyDown', ...enter, text: '\r', unmodifiedText: '\r' });
        await frame.page.send('Input.dispatchKeyEvent', { type: 'keyUp', ...enter });
        const result = await frame.active(predicate, before, source);
        await posted(frame.page, mark, '/v1/frame', 'navigate');
        assert.equal(await page.evaluate('document.title'), expectedTitle);
        assert.equal([...frame.page.requests.slice(mark), ...page.requests.slice(sourceMark)]
          .filter(event => [navigatePath, '/v1/newtab-search'].includes(event.path)).length, 0);
        assert.deepEqual(hits.slice(intercepts).filter(hit => hit.resourceType === 'Document').map(hit => hit.url),
          expectedTitle === title ? [result.url] : []);
        detail.destinations.push(result.url);
      }
      await frame.close(source);
    }, 'Astra 판결 #9 §C');
}

async function securityChecks(context, frame, settings) {
  await checkCase(context, 'e10-settings-boundaries', '설정 IPC 거부', 'Window 1 · 비공개 창 · iframe · 오프라인 외부 사이트',
    '인증된 최상위 문서와 엄격한 요청 스키마', '거부 뒤 같은 탭·창·프로필 상태', async detail => {
      await clickRoute(frame, settings, rail('general'), 'general');
      const page = settings.page;
      const change = { op: 'set_default_font_size', px: 48 };
      const open = { op: 'open_page', target: 'bookmark_transfer' };
      const mutationState = async () => ({
        font: await controls(page, 'get_default_font_size'),
        zoom: await controls(page, 'get_default_zoom'),
        rules: (await controls(page, 'list_site_permissions')).rules,
        cookie: await controls(page, 'get_cookie_policy'),
        settings: await controls(page, 'get_all'),
        files: Object.fromEntries(['site-permissions.json', 'settings-controls.json', 'extensions.json'].map(name => {
          const file = path.join(context.debug.profile, 'naru', name);
          return [name, fs.existsSync(file) ? hash(file) : null];
        })),
      });
      const contents = await mutationState();
      detail.rejections = {};
      const failBody = (windowExpression, endpoint, body, crossOrigin = false) => `
        ${windowExpression}.fetch(${q(apiOrigin + endpoint)}, ${q({
          method: 'POST', ...(crossOrigin ? { mode: 'no-cors' } : { headers: { 'Content-Type': 'application/json' } }), body,
        })}).then(async response => ({ status: response.status, type: response.type,
          body: response.type === 'opaque' ? null : await response.json() }))`;
      const deny = async (name, caller, expression, endpoint, status) => {
        const before = await frame.inventory();
        const reply = await expectedPost(caller, endpoint, null, () => caller.evaluate(expression), status);
        assert.ok(reply.status === status || (reply.status === 0 && reply.type === 'opaque'), name + ': ' + q(reply));
        if (reply.body) assert.notEqual(reply.body.ok, true, name);
        await frame.unchanged(before);
        assert.deepEqual(await mutationState(), contents, name + ' changed the profile');
        detail.rejections[name] = { status, error: reply.body?.error ?? null };
      };
      for (const [name, body] of [
        ['forgedWindow', q({ ...open, window_id: 2 })],
        ['unsupportedPermission', q({ op: 'set_site_permission', origin: permOrigin, permission: 'popups', decision: 'allow' })],
        ['fontSizeInsteadOfPx', q({ op: 'set_default_font_size', font_size: 48 })],
        ['duplicateKey', '{"op":"set_default_font_size","px":22,"px":48}'],
        ['unknownKey', q({ ...change, extra: true })],
      ]) await deny(name, page, failBody('window', settingsPath, body), settingsPath, 400);

      const caller = await frame.create();
      try {
        for (const [name, body] of [
          ['forgedNewtabWindow', q({ input: 'http://nav-qa.example/forged', disposition: 'beside', window_id: 2 })],
          ['duplicateDisposition', '{"input":"http://nav-qa.example/forged","disposition":"current","disposition":"beside"}'],
          ['unknownNewtabKey', q({ input: 'http://nav-qa.example/forged', disposition: 'beside', url: 'http://nav-qa.example/other' })],
        ]) await deny(name, caller.page, failBody('window', navigatePath, body), navigatePath, 400);
      } finally { await frame.close(caller); }

      await page.evaluate(`new Promise(resolve => {
        const frame = document.createElement('iframe');
        frame.id = 'qa-denied-iframe';
        frame.hidden = true;
        frame.addEventListener('load', resolve, { once: true });
        frame.srcdoc = '<title>Nested QA caller</title>';
        document.body.append(frame);
      })`);
      try {
        await deny('iframe', page, failBody('document.querySelector("#qa-denied-iframe").contentWindow',
          settingsPath, q(open)), settingsPath, 403);
      } finally { await page.evaluate('document.querySelector("#qa-denied-iframe").remove()'); }

      const outside = await frame.create('http://nav-qa.example/external-origin');
      try {
        await deny('externalOrigin', outside.page, failBody('window', settingsPath, q(change), true), settingsPath, 403);
      } finally { await frame.close(outside); }

      await activate(frame, settings);
      const beforePrivate = await frame.inventory();
      await frame.action({ action: 'new_private_window' });
      const privateId = await until('private host topbar', async () => {
        const top = (await frame.targets()).find(t => t.url.includes('frame-shell.html?pane=topbar&win=') &&
          new URL(t.url).searchParams.get('private') === '1');
        return top && Number(new URL(top.url).searchParams.get('win'));
      });
      const otr = await windowFrame(context, privateId, { privateWindow: true });
      let privateTargets;
      try {
        const initialPrivate = await otr.snapshot();
        assert.equal(initialPrivate.tabs.length, 1);
        // The real private window starts on about:blank. Use its existing tab so
        // the boundary attempt has an active HTTP document and no spare blank tab.
        const initial = await until('initial private CDP tab', async () => {
          const added = (await otr.targets()).filter(t => !beforePrivate.targets.some(old => old.id === t.id));
          return added.find(t => t.url === 'about:blank');
        });
        const privateTab = { id: initialPrivate.active_tab_id, page: await connectTarget(context, initial, context.debug.port) };
        const url = 'http://nav-qa.example/private-origin';
        const beforeNavigate = await otr.inventory();
        await otr.action({ action: 'navigate', url });
        await otr.active(url, beforeNavigate, privateTab);
        const privateTopology = await otr.inventory();
        privateTargets = privateTopology.targets.filter(target => !beforePrivate.targets.some(old => old.id === target.id))
          .map(target => target.id);
        await deny('privateWindow', privateTab.page, failBody('window', settingsPath, q(open), true), settingsPath, 403);
        await deny('privateNavigation', privateTab.page, failBody('window', navigatePath,
          q({ input: 'http://nav-qa.example/private-forged', disposition: 'beside' }), true), navigatePath, 403);
        await otr.unchanged(privateTopology);
      } finally {
        await otr.closeWindow();
      }
      await activate(frame, settings);
      await frame.unchanged(beforePrivate, { expectedCreated: privateTargets });

      // A pagehide keepalive POST exercises the settings boundary during tab closure.
      const beforeClosed = await frame.inventory();
      const closed = await frame.create();
      closed.page.expectedRejection = navigatePath;
      try {
        await closed.page.evaluate(`window.addEventListener('pagehide', () => {
          fetch(${q(apiOrigin + navigatePath)}, {
            method: 'POST',
            keepalive: true,
            headers: { 'Content-Type': 'application/json' },
            body: ${q(q({ input: 'http://nav-qa.example/closed-forged', disposition: 'beside' }))},
          }).catch(() => {});
        }, { once: true })`);
      } finally { await frame.close(closed); }
      await delay(400);
      await activate(frame, settings);
      await frame.unchanged(beforeClosed, { expectedCreated: [closed.page.targetId] });
      assert.deepEqual(await mutationState(), contents);
      await assertQuiet(page);
      detail.closedCaller = { pagehideKeepaliveDispatched: true, createdTabs: 0, profileUnchanged: true };
    }, 'Astra E10 §4 · CODE_REVIEW.md §3.1–3.2');
}

function buildMinimalPcmWav(filePath) {
  const buf = Buffer.alloc(46);
  buf.write('RIFF', 0, 'ascii');
  buf.writeUInt32LE(38, 4);
  buf.write('WAVE', 8, 'ascii');
  buf.write('fmt ', 12, 'ascii');
  buf.writeUInt32LE(16, 16);
  buf.writeUInt16LE(1, 20); // PCM
  buf.writeUInt16LE(1, 22); // mono
  buf.writeUInt32LE(8000, 24);
  buf.writeUInt32LE(8000, 28);
  buf.writeUInt16LE(1, 32);
  buf.writeUInt16LE(8, 34);
  buf.write('data', 36, 'ascii');
  buf.writeUInt32LE(2, 40);
  buf.writeUInt16LE(0x8080, 44);
  fs.writeFileSync(filePath, buf, { flag: 'wx' });
  return filePath;
}

async function setFileInput(page, selector, files) {
  const { root: { nodeId } } = await page.send('DOM.getDocument');
  const { nodeId: inputId } = await page.send('DOM.querySelector', { nodeId, selector });
  check(inputId > 0, 'Missing file input for ' + selector);
  await page.send('DOM.setFileInputFiles', { nodeId: inputId, files });
}

async function agentChecks(context, page, fixture) {
  await checkCase(context, 'models-verification-and-multi-provider', '로컬 모델 검증 / 다중 공급자 기본 모델', '#models',
    'HTTP 200 HTML·data 누락 JSON 거절 및 다중 공급자 전환 시 기본 모델 목록 유지',
    '미확인·실패·확인 상태 구분과 격리 프로세스 종료', async detail => {
      const localProvider = 'local-openai';
      const openaiProvider = 'openai-api';
      const localModel = 'qa-local-a';
      const discoveredModel = 'qa-discovered-model';
      const customOpenaiModel = 'qa-openai-custom';
      const trigger = row('default-model') + ' .settings-select > button';
      const list = row('default-model') + ' [role="listbox"]';
      const option = (prov, mdl) => list + ' [role="option"][data-id=' + q(JSON.stringify([prov, mdl])) + ']';
      let isoApp, isoPage, isoFixture, bodyError = null;
      const statusOf = async provider => (await ai(isoFixture))?.providers?.find(p => p.provider === provider);
      const waitTested = async provider => until(provider + ' test settled', async () => {
        const info = await statusOf(provider);
        return info && !info.testing && info.detail !== '연결 테스트 중...' && !info.detail.startsWith('설정 저장됨') && info;
      }, 25_000);
      try {
        const port = await A.reservePort();
        isoApp = startApp(context, bundleFile(context.bundle, 'naru-cef.exe'), 'dbgmdl2', port, true, false, { startUrl: newtabUrl });
        detail.isolatedProcess = { name: isoApp.name, port, profile: isoApp.profile, desktop: isoApp.desktop };
        await until('isolated model verification debug endpoint', async () => {
          check(!isoApp.exit, 'Model verification launcher exited: ' + q(isoApp.exit));
          return (await H.listTargets(port)).some(target => hasTarget(target) && target.url === topbarUrl(1));
        }, 35_000);
        isoApp.observedPids = await appProcesses(isoApp);
        const isoFrame = await windowFrame(context, 1, { port });
        const isoSettings = await isoFrame.open('settings.html');
        const isoConv = await isoFrame.open('conversation.html');
        isoPage = isoSettings.page;
        isoFixture = isoConv.page;
        await activate(isoFrame, isoSettings);
        await go(isoPage, 'models');
        await seed(isoFixture, { type: 'ai_status' });
        await until('unconfigured providers settled', async () => {
          const info = await statusOf(localProvider);
          return info && !info.testing && info.detail !== '연결 상태 확인 전입니다.';
        });

        // P0-5: Saved (unverified) state before connection test.
        await seed(isoFixture, { type: 'ai_byok_save', provider: localProvider,
          base_url: context.fixtureOrigin + '/local-html-200', models: [localModel] });
        await until('local saved unverified status rendered', async () => {
          const info = await statusOf(localProvider);
          return info?.connected && !info.verified &&
            (await label(isoPage, role('status-local-openai'))) === '설정 저장됨 (미확인)';
        });
        detail.savedUnverifiedText = await label(isoPage, role('status-local-openai'));

        // P0-5: HTTP 200 HTML response must fail test and remain unverified.
        await click(isoPage, role('byok-test-local-openai'));
        const htmlResult = await waitTested(localProvider);
        assert.equal(Boolean(htmlResult.verified), false);
        assert.equal(htmlResult.connected, true);
        assert.ok(!htmlResult.detail.includes('연결 테스트 성공'), 'HTML HTTP 200 reported false success: ' + htmlResult.detail);
        await until('UI shows failure status for HTML 200', async () =>
          (await label(isoPage, role('status-local-openai'))) === '연결 테스트에 실패했습니다.');
        detail.html200Detail = htmlResult.detail;

        // P0-5: HTTP 200 JSON missing `data` array must fail test and remain unverified.
        await seed(isoFixture, { type: 'ai_byok_save', provider: localProvider,
          base_url: context.fixtureOrigin + '/local-no-data', models: [localModel] });
        await until('updated local URL saved unverified', async () => {
          const info = await statusOf(localProvider);
          return info?.connected && info.account?.endsWith('/local-no-data') && !info.verified;
        });
        await click(isoPage, role('byok-test-local-openai'));
        const noDataResult = await waitTested(localProvider);
        assert.equal(Boolean(noDataResult.verified), false);
        assert.ok(!noDataResult.detail.includes('연결 테스트 성공'), 'JSON without data reported false success: ' + noDataResult.detail);
        detail.noDataJsonDetail = noDataResult.detail;

        // P0-5 / E13: HTTP 200 JSON with empty `data: []` array must fail test and remain unverified.
        await seed(isoFixture, { type: 'ai_byok_save', provider: localProvider,
          base_url: context.fixtureOrigin + '/local-empty-data', models: [localModel] });
        await until('empty-data local URL saved unverified', async () => {
          const info = await statusOf(localProvider);
          return info?.connected && info.account?.endsWith('/local-empty-data') && !info.verified;
        });
        await click(isoPage, role('byok-test-local-openai'));
        const emptyDataResult = await waitTested(localProvider);
        assert.equal(Boolean(emptyDataResult.verified), false);
        assert.ok(!emptyDataResult.detail.includes('연결 테스트 성공'), 'Empty data array reported false success: ' + emptyDataResult.detail);
        await until('UI shows failure status for empty data array', async () =>
          (await label(isoPage, role('status-local-openai'))) === '연결 테스트에 실패했습니다.');
        detail.emptyDataJsonDetail = emptyDataResult.detail;

        // P0-5: Valid HTTP 200 OpenAI models JSON verifies and discovers models.
        await seed(isoFixture, { type: 'ai_byok_save', provider: localProvider,
          base_url: context.fixtureOrigin + '/local-ok', models: [localModel] });
        await until('valid local URL saved unverified', async () => {
          const info = await statusOf(localProvider);
          return info?.connected && info.account?.endsWith('/local-ok') && !info.verified;
        });
        await click(isoPage, role('byok-test-local-openai'));
        const verifiedResult = await until('local model verified and discovered', async () => {
          const info = await statusOf(localProvider);
          return info && !info.testing && info.verified === true &&
            info.custom_models?.includes(discoveredModel) && info;
        }, 25_000);
        await until('UI shows verified status', async () =>
          (await label(isoPage, role('status-local-openai')))?.startsWith('연결 확인됨'));
        detail.verifiedDetail = verifiedResult.detail;

        // P0-4: Connect second provider (`openai-api`) and verify default-model dropdown preserves all connected providers across switches.
        await seed(isoFixture, { type: 'ai_byok_save', provider: openaiProvider,
          api_key: 'sk-qa-dummy-key-12345678', models: [customOpenaiModel] });
        await until('both providers expose cached models', async () => {
          const st = await ai(isoFixture);
          const loc = st.providers.find(p => p.provider === localProvider);
          const oai = st.providers.find(p => p.provider === openaiProvider);
          return loc?.connected && loc.models?.some(m => m.id === localModel) &&
            oai?.connected && oai.models?.some(m => m.id === customOpenaiModel);
        });
        for (const [activeProv, activeModel] of [[localProvider, localModel], [openaiProvider, customOpenaiModel]]) {
          await seed(isoFixture, { type: 'ai_select', provider: activeProv, model: activeModel });
          await until('active provider switched to ' + activeProv, async () =>
            (await ai(isoFixture)).provider === activeProv);
          await until('default model dropdown lists both connected providers', async () =>
            await count(isoPage, option(localProvider, localModel)) === 1 &&
            await count(isoPage, option(localProvider, discoveredModel)) === 1 &&
            await count(isoPage, option(openaiProvider, customOpenaiModel)) === 1 &&
            await count(isoPage, option(openaiProvider, 'gpt-5.4')) === 1);
        }
        detail.multiProviderPreservedAcrossSwitches = true;
      } catch (error) {
        bodyError = error;
      } finally {
        const cleanupErrors = [];
        const cleanup = async op => { try { await op(); } catch (err) { cleanupErrors.push(err); } };
        if (isoFixture) {
          for (const prov of [openaiProvider, localProvider]) {
            await cleanup(() => seed(isoFixture, { type: 'ai_disconnect', provider: prov }));
          }
          await cleanup(() => isoFixture.closeTarget());
        }
        if (isoPage) await cleanup(() => isoPage.closeTarget());
        if (isoApp) await cleanup(async () => {
          isoApp.stopDetails = detail.isolatedProcess;
          await stopApp(isoApp, isoApp.stopDetails);
          assert.equal(isoApp.stopDetails.exit.code, 0);
          assert.equal(isoApp.stopDetails.remainingPids.length, 0);
        });
        if (cleanupErrors.length && !bodyError) bodyError = cleanupErrors[0];
      }
      if (bodyError) throw bodyError;
    }, 'Astra P0-4 · P0-5');

  await checkCase(context, 'default-model', '기본 모델', '#models',
    '1280×860·720×860에서 자동과 직접 지정, 열린 목록의 긴 모델 ID 확인',
    '키보드 탐색·선택 및 원래 모델 설정 복원', async detail => {
      const shortModel = 'wave4b-qa-short';
      const model = 'wave4b-qa-' + 'multilingualreasoningmodel'.repeat(3) + '-final';
      const provider = 'local-openai';
      const pair = q([provider, model]);
      const modelLabel = '로컬 모델 · ' + model;
      const automaticIdentity = '로컬 모델 · ' + shortModel;
      const trigger = row('default-model') + ' .settings-select > button';
      const list = row('default-model') + ' [role="listbox"]';
      const option = id => list + ' [role="option"][data-id=' + q(id) + ']';
      let isoApp, isoPage, isoFixture, restore;
      let providerSetupAttempted = false, bodyError = null;
      const getModel = () => seed(isoFixture, { type: 'ai_default_model_get' });
      const setModel = settings => seed(isoFixture, { type: 'ai_default_model_set', ...settings });
      const localStatus = state => state?.providers?.find(info => info.provider === provider);
      const resolvesAuto = automatic => automatic.mode === 'auto' && automatic.effective_provider === provider &&
        automatic.effective_model === shortModel && !automatic.unavailable;

      const closed = async (sample, name, size, mode, identity) => {
        await scrollTo(isoPage, trigger);
        sample.text = await label(isoPage, trigger + ' > span');
        sample.accessibleLabel = await attr(isoPage, trigger, 'aria-label');
        sample.layout = await measure(isoPage, trigger, true);
        sample.screenshot = await shot(context, isoPage, name, size);
        assert.equal(await attr(isoPage, trigger, 'aria-expanded'), 'false');
        assert.equal(sample.text, mode + '\n' + identity);
        check(sample.accessibleLabel?.includes(mode + ' · ' + identity), 'Closed model identity missing from accessible label');
        assertReadable(sample.layout, name);
      };
      const activeOption = () => isoPage.evaluate(`document.activeElement.matches(${q(list + ' [role="option"]')})
        ? document.activeElement.dataset.id : null`);
      const openWithKeyboard = async () => {
        await isoPage.evaluate(`document.querySelector(${q(trigger)}).focus()`);
        await isoPage.key('ArrowDown', 'ArrowDown', 40);
        await until('keyboard opened model list at Auto', async () => await activeOption() === 'auto');
      };
      const inspectSize = async (size, suffix) => {
        const sample = detail[size.width] = { closed: {}, open: {}, fixed: {} };
        // A fresh route subscribes to the saved provider and default-model snapshots.
        await go(isoPage, 'models');
        await reload(isoPage);
        await metrics(isoPage, size);
        await isoPage.send('Page.bringToFront');
        await until('model picker ready', () => ready(isoPage, trigger));
        const groups = '#settings-section-providers > .settings-provider-group';
        sample.providerHeadings = await isoPage.evaluate(`Array.from(document.querySelectorAll(${q(groups)}), group => {
          const heading = group.querySelector(':scope > h3[data-settings-row]');
          return [heading?.dataset.settingsRow, heading?.textContent.trim(),
            Boolean(heading && group.getAttribute('aria-labelledby') === heading.id && group.children.length > 1)];
        })`);
        assert.deepEqual(sample.providerHeadings, [
          ['subscription-providers', '구독', true], ['api-providers', 'API', true], ['local-provider', '로컬', true],
        ]);
        sample.automatic = await getModel();
        check(resolvesAuto(sample.automatic), 'Auto did not resolve the short local model');
        await until('short automatic model displayed', async () =>
          await label(isoPage, trigger + ' > span') === '자동\n' + automaticIdentity);
        await closed(sample.closed, 'models-default-closed' + suffix, size, '자동', automaticIdentity);

        await openWithKeyboard();
        const enabled = await count(isoPage, list + ' [role="option"]:not([aria-disabled="true"])');
        for (let step = 0; step < enabled && await activeOption() !== pair; step++) {
          await isoPage.key('ArrowDown', 'ArrowDown', 40);
        }
        assert.equal(await activeOption(), pair, 'Long model is unreachable by keyboard');
        await scrollTo(isoPage, option(pair), 'nearest');
        sample.open.text = await label(isoPage, option(pair) + ' .ui-menu-label');
        const { root: { nodeId } } = await isoPage.send('DOM.getDocument');
        const target = await isoPage.send('DOM.querySelector', { nodeId, selector: option(pair) });
        const ax = await isoPage.send('Accessibility.getPartialAXTree', { nodeId: target.nodeId, fetchRelatives: false });
        sample.open.accessibleName = ax.nodes[0]?.name?.value;
        sample.open.layout = await measure(isoPage, option(pair), true);
        sample.open.screenshot = await shot(context, isoPage, 'models-default-open' + suffix, size);
        assert.equal(sample.open.text, modelLabel);
        assert.equal(sample.open.accessibleName, modelLabel);
        assertReadable(sample.open.layout, 'focused long model option');
        await isoPage.key('Enter', 'Enter', 13);
        await until('fixed model displayed', async () => await label(isoPage, trigger + ' > span') === '직접 지정\n' + modelLabel);
        await closed(sample.fixed, 'models-default-fixed' + suffix, size, '직접 지정', modelLabel);
        const selected = await getModel();
        sample.selected = { mode: selected.mode, provider: selected.provider, model: selected.model };
        assert.deepEqual(sample.selected, { mode: 'fixed', provider, model });

        await openWithKeyboard();
        await isoPage.key('Enter', 'Enter', 13);
        await until('automatic mode restored via keyboard', async () => resolvesAuto(await getModel()) &&
          await label(isoPage, trigger + ' > span') === '자동\n' + automaticIdentity);
      };
      try {
        assert.equal(model.length, 94);
        const port = await A.reservePort();
        check(port !== context.debug.port, 'Model CDP port overlaps the echo instance');
        isoApp = startApp(context, bundleFile(context.bundle, 'naru-cef.exe'), 'dbgmdl', port, true, false, { startUrl: newtabUrl });
        detail.isolatedProcess = { name: isoApp.name, port, profile: isoApp.profile, desktop: isoApp.desktop };
        assert.equal(isoApp.env.NARU_TEST_CHAT_FIXTURE, undefined);
        await until('isolated model debug endpoint', async () => {
          check(!isoApp.exit, 'Model Debug launcher exited: ' + q(isoApp.exit));
          return (await H.listTargets(port)).some(target => hasTarget(target) && target.url === topbarUrl(1));
        }, 35_000);
        isoApp.observedPids = await appProcesses(isoApp);
        check(isoApp.observedPids.length, 'Cannot identify the isolated model Debug process');
        const frame = await windowFrame(context, 1, { port });
        isoPage = (await frame.open('settings.html#models')).page;
        isoFixture = (await frame.open('conversation.html')).page;
        await seed(isoFixture, { type: 'ai_status' });
        const initialState = await until('unconfigured local provider status settled', async () => {
          const state = await ai(isoFixture);
          const info = localStatus(state);
          return info && info.detail !== '연결 상태 확인 전입니다.' && !info.testing && state.workspace?.ready && state;
        });
        check(!localStatus(initialState).connected && !initialState.workspace.active_id && !initialState.messages.length,
          'Expected a disconnected local provider and an empty conversation');
        const initial = await getModel();
        restore = initial.mode === 'fixed'
          ? { mode: 'fixed', provider: initial.provider, model: initial.model } : { mode: 'auto' };
        detail.original = restore;
        providerSetupAttempted = true;
        await seed(isoFixture, { type: 'ai_byok_save', provider, base_url: context.fixtureOrigin,
          models: [shortModel, model] });
        await until('both loopback models configured', async () => {
          const state = await ai(isoFixture);
          const info = localStatus(state);
          return info?.connected && [shortModel, model].every(id => info.custom_models?.includes(id));
        });
        await until('short loopback model selectable', () =>
          seed(isoFixture, { type: 'ai_select', provider, model: shortModel }));
        const failures = [];
        for (const [size, suffix] of [[wide, ''], [narrow, '-narrow']]) {
          try {
            await setModel({ mode: 'auto' });
            await inspectSize(size, suffix);
          }
          catch (error) { failures.push(size.width + 'px: ' + error.message); }
        }
        check(!failures.length, failures.join(', '));
      } catch (error) {
        bodyError = error;
      } finally {
        const cleanupErrors = [];
        const cleanup = async operation => {
          try { await operation(); }
          catch (error) { cleanupErrors.push(error); }
        };
        if (restore) await cleanup(async () => {
          await setModel(restore);
          const current = await getModel();
          assert.equal(current.mode, restore.mode);
          if (restore.mode === 'fixed') {
            assert.equal(current.provider, restore.provider);
            assert.equal(current.model, restore.model);
          }
        });
        if (providerSetupAttempted) await cleanup(async () => {
          await seed(isoFixture, { type: 'ai_disconnect', provider });
          await until('local provider disconnected and models cleared', async () => {
            const info = localStatus(await ai(isoFixture));
            return info && !info.connected && (!info.custom_models || info.custom_models.length === 0);
          });
          detail.localProviderRestored = true;
        });
        if (isoFixture) await cleanup(() => isoFixture.closeTarget());
        if (isoPage) await cleanup(() => isoPage.closeTarget());
        if (isoApp) await cleanup(async () => {
          isoApp.stopDetails = detail.isolatedProcess;
          await stopApp(isoApp, isoApp.stopDetails);
          assert.equal(isoApp.stopDetails.exit.code, 0);
          assert.equal(isoApp.stopDetails.remainingPids.length, 0);
        });
        if (cleanupErrors.length) {
          detail.cleanupErrors = cleanupErrors.map(error => error.message);
          if (!bodyError) throw cleanupErrors[0];
        }
      }
      if (bodyError) throw bodyError;
    }, 'Astra 판결 #9 §D');

  await checkCase(context, 'agent-preferences', '후속 메시지 / 작업 알림 / 완료 소리', '#agents',
    'UI 저장과 호스트 필드 일치', '각 입력 변경 후 새 문서에서 표시 확인', async detail => {
      await go(page, 'agents');
      const radios = row('follow-up-behavior') + ' [role="radio"]';
      await until('agent choices ready', () => ready(page, radios));
      const before = await label(page, radios + '[aria-checked="true"]');
      const after = before === '대기열' ? '바로 전달' : '대기열';
      await textClick(page, radios, after);
      await until('follow-up saved', async () => await label(page, radios + '[aria-checked="true"]') === after);
      const values = {};
      for (const [id, name, field] of [
        ['task-notifications', '확인 요청', 'notify_needs_attention'],
        ['task-notifications', '작업 완료', 'notify_task_completions'],
        ['task-notifications', '루틴 완료', 'notify_routine_completions'],
        ['completion-sound', '완료 소리', 'completion_sound'],
      ]) {
        const selector = toggle(id) + '[aria-label=' + q(name) + ']';
        const current = await attr(page, selector, 'aria-checked') === 'true';
        values[field] = [selector, !current];
        await setSwitch(page, selector, !current);
      }
      await reload(page);
      await until('follow-up mode persisted', async () => await label(page, radios + '[aria-checked="true"]') === after);
      const saved = (await seed(fixture, { type: 'ai_permission_settings_get' })).settings;
      assert.equal(saved.follow_up_behavior, after === '대기열' ? 'queue' : 'steer');
      for (const [field, [selector, wanted]] of Object.entries(values)) {
        await until(field + ' rendered after reload', async () => await ready(page, selector) &&
          await attr(page, selector, 'aria-checked') === String(wanted));
        assert.equal(saved[field], wanted);
        detail[field] = wanted;
      }
      detail.followUp = saved.follow_up_behavior;

      // P1-1: completion-sound 2-line layout and default vs custom sound restore button visibility.
      const soundRow = row('completion-sound');
      const soundSwitch = soundRow + ' > .ui-settings-row-ctrl > [role="switch"]';
      const soundActions = soundRow + ' > [data-role="completion-sound-actions"].settings-sound-actions';
      await until('completion-sound actions mounted', () => ready(page, soundActions));
      assert.equal(await count(page, soundRow + ' > .ui-settings-row-ctrl > *'), 1);
      assert.equal(await count(page, soundSwitch), 1);
      const soundGeom = await page.evaluate(`(() => {
        const sw = document.querySelector(${q(soundSwitch)}).getBoundingClientRect();
        const act = document.querySelector(${q(soundActions)}).getBoundingClientRect();
        return { switchBottom: sw.bottom, actionsTop: act.top };
      })()`);
      assert.ok(soundGeom.actionsTop >= soundGeom.switchBottom - 1, 'Sound actions must sit on line 2 below switch: ' + q(soundGeom));
      assert.equal(await count(page, soundActions + ' button'), 2, 'Restore button must be omitted on default sound');
      assert.equal(
        await page.evaluate(`Array.from(document.querySelectorAll(${q(soundRow + ' button')})).some(b => b.textContent.trim() === '기본값으로 복원')`),
        false, 'Restore button text must not exist on default sound');
      assert.equal(await ready(page, role('completion-sound-name')), false);
      const wavFile = buildMinimalPcmWav(path.join(context.root, 'qa-ding.wav'));
      await setFileInput(page, role('completion-sound-file'), [wavFile]);
      await until('custom sound filename and restore button shown', async () =>
        await ready(page, role('completion-sound-name')) &&
        (await label(page, role('completion-sound-name'))) === 'qa-ding.wav' &&
        await count(page, soundActions + ' button') === 3);
      assert.equal((await seed(fixture, { type: 'ai_permission_settings_get' })).completion_sound_file, 'qa-ding.wav');
      await textClick(page, soundRow + ' button', '기본값으로 복원');
      await until('restore button removed after resetting to default sound', async () =>
        await count(page, soundActions + ' button') === 2 && !await ready(page, role('completion-sound-name')));
      assert.equal((await seed(fixture, { type: 'ai_permission_settings_get' })).completion_sound_file ?? null, null);
      detail.completionSoundLayoutAndReset = true;
    });

  await checkCase(context, 'site-permission-revoke', '고급 에이전트 설정 → AI 사이트 권한 → 지우기',
    '#agents/access → #agent-controls', '격리 origin의 저장된 규칙 철회',
    '재진입·재로드 후 철회 유지', async detail => {
      const origin = context.fixtureOrigin;
      await seed(fixture, { type: 'ai_site_permission_set', origin, tool: 'click', level: 'allow' });
      const table = role('perm-row'), remove = role('perm-delete');
      const enter = async () => {
        await go(page, 'agents/access');
        const link = '.settings-content a[href="#agent-controls"]';
        await until('advanced agent link', () => ready(page, link));
        await until('agent access settings painted', () => ready(page, row('default-permission-mode') + ' [role="radio"][aria-checked="true"]'));
        assert.equal(await label(page, link), '고급 에이전트 설정');
        await page.evaluate(`document.querySelector(${q(link)})?.scrollIntoView({ block: 'center', inline: 'center' })`);
        await until('advanced agent link scroll settled', () => page.evaluate(`(async () => {
          const scroller = document.querySelector('.settings-scroller');
          const anchor = document.querySelector(${q(link)});
          if (!scroller || !anchor?.getClientRects().length) return false;
          const scrollTop = scroller.scrollTop;
          const anchorTop = anchor.getBoundingClientRect().top;
          const isSettled = () => scroller.isConnected && anchor.isConnected &&
            scroller.scrollTop === scrollTop && anchor.getBoundingClientRect().top === anchorTop;
          for (let interval = 0; interval < 3; interval++) {
            await new Promise(resolve => setTimeout(resolve, 120));
            if (!isSettled()) return false;
          }
          await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
          return isSettled();
        })()`));
        await click(page, link);
        await locationIs(page, routeUrl('agent-controls'));
      };
      await enter();
      await until('saved AI site permission', () => ready(page, table + ' ' + remove));
      assert.equal(await label(page, role('perm-origin')), origin);
      assert.equal(await attr(page, role('perm-origin'), 'dir'), 'ltr');
      assert.equal(await value(page, role('perm-level')), 'allow');
      const mark = page.requests.length;
      await click(page, table + ' ' + remove);
      await until('permission row removed', () => ready(page, role('perm-empty')));
      await enter();
      await reload(page);
      await until('permissions snapshot received', () => page.requests.slice(mark).some(event => event.path === '/v1/state' && event.status === 200));
      check(await count(page, table) === 0 && await ready(page, role('perm-empty')), 'Rule reappeared');
      const state = (await ai(fixture)).permissions.rules;
      check(!state.some(rule => rule.origin === origin && rule.tool === 'click'), 'Host still contains revoked rule');
      const writes = page.requests.slice(mark).filter(event => event.operation === 'ai_site_permission_set');
      check(writes.length === 1 && writes[0].status === 200, 'Expected one successful revoke command');
      Object.assign(detail, { origin, before: 'allow', revokeWrites: writes.length, after: 'ask', reopened: true });
    });
}

async function deviceChecks(context, page) {
  await checkCase(context, 'devices-recovery', '비밀번호 생성기 / 사이트 요청 차단 / 대화 옮기기', '#devices → #migration',
    '두 도구와 이관 관리 화면 진입', '이동만으로 이관 재시도 0회', async detail => {
      for (const [file, text] of [['password-generator.html', '비밀번호 생성기'], ['privacy-filter.html', '사이트 요청 차단']]) {
        await go(page, 'devices');
        const selector = `a[href=${q(file)}]`;
        assert.equal(await label(page, selector), text);
        await click(page, selector);
        await locationIs(page, routeUrl(file));
        detail[file] = await page.evaluate('top === self');
        check(detail[file], 'Tool was framed');
      }
      await go(page, 'devices');
      assert.equal(await ready(page, role('extensions-panel')), true);
      assert.equal(await count(page, 'a[href="device-management.html"]'), 1);
      const mark = page.requests.length;
      await textClick(page, '#devices a', '대화 옮기기');
      await locationIs(page, routeUrl('migration'));
      await until('migration counts', () => ready(page, role('migration-counts')));
      detail.migrationWrites = page.requests.slice(mark).filter(event => event.operation === 'ai_migration_retry').length;
      check(detail.migrationWrites === 0, 'Opening migration triggered a retry');
    });

}

async function watchHandoff(page) {
  const eventName = '__naruQaHandoffEvent';
  const events = [];
  page.listeners.push(({ method, params }) => {
    if (method === 'Runtime.bindingCalled' && params.name === eventName) events.push(JSON.parse(params.payload));
  });
  await page.send('Runtime.addBinding', { name: eventName });
  const source = `(() => {
    if (location.origin !== ${q(extension.slice(0, -1))} || !location.pathname.endsWith('/settings.html') ||
        !chrome.storage?.session || window.__naruQaHandoffInstalled) return;
    const storage = chrome.storage.session;
    const record = (op, fields) => window[${q(eventName)}](JSON.stringify({ op, hash: location.hash, ...fields }));
    const isDraft = key => typeof key === 'string' && (key === ${q(legacyDraftKey)} ||
      key.startsWith(${q(legacyDraftKey + ':')}));
    for (const op of ['get', 'remove']) {
      const original = storage[op];
      const observed = function(key, ...args) {
        if (isDraft(key)) record(op, { key });
        const result = original.call(this, key, ...args);
        const held = window.__naruQaHeldDraft;
        if (op !== 'get' || !held || held.key !== key || held.started) return result;
        held.started = true;
        return result.then(async values => {
          record('held-read', { key, empty: !Object.hasOwn(values, key) });
          await new Promise(resolve => { held.release = resolve; });
          return values;
        });
      };
      storage[op] = observed;
      if (storage[op] !== observed) return;
    }
    const value = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value');
    Object.defineProperty(HTMLInputElement.prototype, 'value', { ...value, set(next) {
      value.set.call(this, next);
      if (this.id === 'dq-url' && next) record('display', { url: value.get.call(this) });
    } });
    chrome.storage.onChanged.addListener((changes, area) => {
      if (area !== 'session') return;
      for (const [key, change] of Object.entries(changes)) {
        if (isDraft(key)) record(change.newValue === undefined ? 'deleted' : 'written', { key });
      }
    });
    window.__naruQaHandoffInstalled = true;
  })()`;
  await page.send('Page.addScriptToEvaluateOnNewDocument', { source });
  await page.evaluate(source);
  return events;
}

function handoffCounts(events, key) {
  const count = op => events.filter(event => event.key === key && event.op === op).length;
  return { reads: count('get'), deleteCalls: count('remove'), deletionNotifications: count('deleted'),
    writeNotifications: count('written'), displayedUrls: events.filter(event => event.op === 'display').map(event => event.url) };
}

async function handoffSideEffects(context, fixture, pages, requestCount) {
  const events = pages.flatMap(([page, mark]) => page.requests.slice(mark));
  const downloads = await fixture.evaluate(`chrome.downloads?.search
    ? chrome.downloads.search({}).then(items => items.length) : null`);
  return { durableRequests: events.filter(event => event.path === '/v1/durable-downloads').length,
    stateRequests: events.filter(event => event.path === '/v1/state').length,
    chromiumDownloadEntries: downloads, fixtureRequests: context.handoffRequests - requestCount };
}

function assertNoHandoffSideEffects(effects) {
  check(Object.values(effects).every(count => count === 0 || count === null),
    'Download, BITS dispatch, or AI subscription before explicit click: ' + q(effects));
}

async function downloadChecks(context, page, fixture, owner) {
  const clean = context.fixtureOrigin + '/download-handoff';
  const dirty = clean.replace('://', '://qa-user:qa-pass@');
  const draftGone = key => fixture.evaluate(
    `chrome.storage.session.get(${q(key)}).then(v => !Object.hasOwn(v, ${q(key)}))`);

  await checkCase(context, 'download-handoff-legacy', '중단된 다운로드 다시 받기', '#general · #downloads',
    '세션 초안 1회 소비 및 인증정보 제거', '클릭 전 다운로드·BITS 요청 0회', async detail => {
      // Keep the shared settings target off General so only the legacy test tab can consume.
      await go(page, 'appearance');
      const port = context.debug.port;
      const topbarUrl = extension + 'frame-shell.html?pane=topbar&win=';
      const frameTarget = await until('normal Window 1 topbar', async () => (await H.listTargets(port)).find(item =>
        item.webSocketDebuggerUrl && item.url.startsWith(topbarUrl) && !/[?&](?:private|app)=/.test(item.url) &&
        new URL(item.url).searchParams.get('win') === '1'));
      const frame = await H.Cdp.connect(frameTarget.webSocketDebuggerUrl, port);
      let consumer, consumerTab;
      try {
        consumerTab = await owner.create(routeUrl('appearance'));
        consumer = consumerTab.page;
        const events = await watchHandoff(consumer);
        const tabs = new Set((await H.listTargets(context.debug.port)).filter(item => item.type === 'page').map(item => item.id));
        for (const route of ['general', 'downloads']) {
          const seen = context.handoffRequests;
          const eventMark = events.length, requestMark = consumer.requests.length;
          await go(consumer, 'appearance');
          await fixture.evaluate(`chrome.storage.session.set(${q({ [legacyDraftKey]: dirty })})`);
          await go(consumer, route);
          await until('sanitized legacy draft', async () => await ready(consumer, handoffInput) &&
            await value(consumer, handoffInput) === clean);
          await until('legacy key removed', () => draftGone(legacyDraftKey));
          const focused = await consumer.evaluate(`document.activeElement?.matches(${q(handoffInput)})`);
          if (route === 'downloads') check(focused, '#downloads did not focus the draft input');
          await reload(consumer);
          if (route === 'downloads') {
            await until('empty and focused direct downloads input', () => consumer.evaluate(
              `document.activeElement?.matches(${q(handoffInput)}) && document.activeElement.value === ''`));
          } else {
            await until('General remounted', () => ready(consumer, row('new-tab-mode')));
          }
          await delay(350);
          const counts = handoffCounts(events.slice(eventMark), legacyDraftKey);
          const effects = await handoffSideEffects(context, fixture, [[consumer, requestMark]], seen);
          const reply = await frame.evaluate(`window.naruApi('GET', '/v1/frame?pane=sidebar')`);
          const downloads = reply?.json?.window?.downloads;
          const hostDownloadEntries = downloads?.length;
          const newTabs = (await H.listTargets(context.debug.port)).filter(item => item.type === 'page' && !tabs.has(item.id));
          detail[route] = { targetId: consumer.targetId, focused, counts, effects, hostDownloadEntries,
            newTabs: newTabs.map(item => item.id) };
          assert.equal(reply?.status, 200);
          assert.equal(reply?.json?.window?.window_id, 1);
          assert.ok(typeof downloads === 'object' && Array.isArray(downloads), 'Missing host downloads array');
          assert.ok(Number.isInteger(hostDownloadEntries), 'Invalid host download count');
          assert.equal(detail[route].hostDownloadEntries, 0, 'Unexpected host download entry before explicit click');
          assert.deepEqual(counts.displayedUrls, [clean]);
          assert.equal(counts.deleteCalls, 1);
          assert.equal(counts.deletionNotifications, 1);
          assert.equal(newTabs.length, 0);
          assert.equal(await value(consumer, handoffInput) || '', '');
          assertNoHandoffSideEffects(effects);
        }
      } finally {
        frame.close();
        try { await fixture.evaluate(`chrome.storage.session.remove(${q(legacyDraftKey)})`); }
        finally { if (consumerTab) await owner.close(consumerTab); }
      }
    }, 'Astra 판결 #8 §5 · W2-F-E8 레거시 계약');

  await checkCase(context, 'download-handoff-race', '중단된 다운로드 다시 받기', '#general&download-handoff=<UUIDv4>',
    '열린 일반 탭과 대상 탭의 실제 세션 저장소 경쟁', '대상 신설·재사용, 재로드, 명시 클릭 전 부작용 확인', async detail => {
      const port = context.debug.port;
      const observerTab = await owner.create(routeUrl('appearance'));
      const observer = observerTab.page;
      const topbar = item => item.url.startsWith(extension + 'frame-shell.html?pane=topbar&win=') &&
        !/[?&](?:private|app)=/.test(item.url) && item.webSocketDebuggerUrl;
      const isTabTarget = item => item.type === 'page' || item.type === 'other';
      let frame, frameTarget, target, key, windowId, existingTopbarIds;
      let bodyError = null;
      try {
        const observerEvents = await watchHandoff(observer);
        await go(observer, 'general');
        await until('unmarked General observer ready', () => ready(observer, row('new-tab-mode')));
        check(await observer.evaluate('window.__naruQaHandoffInstalled'), 'Observer probe is missing');
        const preOpenTargets = await H.listTargets(port);
        const existing = preOpenTargets.filter(topbar);
        check(existing.length > 0, 'Missing normal host window for the race');
        existingTopbarIds = new Set(existing.map(item => item.id));
        const previousIds = new Set(preOpenTargets.map(item => item.id));
        const launcher = await H.Cdp.connect(existing[0].webSocketDebuggerUrl, port);
        try {
          const reply = await launcher.evaluate('window.naruApi("POST", "/v1/frame", { action: "new_window" })');
          check(reply?.status === 200 && reply.json?.ok === true, 'Host did not schedule the race window');
        } finally { launcher.close(); }
        frameTarget = await until('new host window topbar', async () =>
          (await H.listTargets(port)).find(item => topbar(item) && !previousIds.has(item.id)));
        windowId = Number(new URL(frameTarget.url).searchParams.get('win'));
        check(Number.isSafeInteger(windowId) && windowId > 0, 'Missing race host window ID');
        frame = await H.Cdp.connect(frameTarget.webSocketDebuggerUrl, port);
        const frameApi = (method, endpoint, body) => frame.evaluate(
          `window.naruApi(${q(method)}, ${q(endpoint)}${body === undefined ? '' : ', ' + q(body)})`);
        const snapshot = async () => {
          const reply = await frameApi('GET', '/v1/frame?pane=sidebar');
          const current = reply?.json?.window;
          check(reply?.status === 200 && current?.window_id === windowId && !current.is_private &&
            !current.is_app_window && Array.isArray(current.tabs), 'Wrong host snapshot for the race window');
          return current;
        };
        const chromeUrls = [extension + 'frame-shell.html?pane=topbar&win=' + windowId,
          extension + 'frame-shell.html?pane=sidebar&win=' + windowId,
          extension + 'sidepanel.html?framed=1&win=' + windowId];
        const baseline = await until('race chrome and initial New Tab targets listed', async () => {
          const targets = (await H.listTargets(port)).filter(item => isTabTarget(item) && !previousIds.has(item.id));
          const byUrl = url => targets.filter(item => item.url === url);
          const chrome = chromeUrls.map(byUrl);
          const newtab = byUrl(routeUrl('newtab.html'));
          return chrome.every(matches => matches.length === 1) && newtab.length === 1 &&
            { chrome: chrome.flat().map(item => item.id), initialTabId: newtab[0].id };
        });
        const chromeIds = new Set(baseline.chrome);
        check(chromeIds.has(frameTarget.id), 'Race window topbar changed before handoff');
        detail.windowChromeIds = baseline.chrome;
        detail.initialCdpTabId = baseline.initialTabId;
        previousIds.add(baseline.initialTabId);
        let targetEvents;
        const settingsTabs = current => current.tabs.filter(tab => tab.url.split(/[?#]/)[0] === routeUrl(''));
        for (const [scenario, reuseRoute] of [['new', null], ['reuse-appearance', 'appearance'], ['reuse-general', 'general']]) {
          if (reuseRoute) await go(target, reuseRoute);
          const before = await until('host reflects the pre-handoff tab state', async () => {
            const current = await snapshot();
            const settings = settingsTabs(current);
            return (reuseRoute ? settings.length === 1 && settings[0].url === routeUrl(reuseRoute) : !settings.length) && current;
          });
          const uuid = randomUUID();
          key = legacyDraftKey + ':' + uuid;
          const route = 'general&download-handoff=' + uuid;
          const destination = routeUrl(route);
          const oldHostTabId = settingsTabs(before)[0]?.id;
          const oldDocument = reuseRoute ? await target.evaluate('performance.timeOrigin') : null;
          const beforeTabIds = before.tabs.map(tab => tab.id);
          const observerMark = observerEvents.length, observerRequests = observer.requests.length;
          const targetMark = targetEvents?.length || 0, targetRequests = target?.requests.length || 0;
          const seen = context.handoffRequests;
          const result = detail[scenario] = { uuid, key, windowId, observerCdpTargetId: observer.targetId };
          const holdInitialRead = reuseRoute === 'general';
          if (holdInitialRead) {
            await target.evaluate(`window.__naruQaHeldDraft = { key: ${q(key)} }; undefined`);
          }

          const opened = await frameApi('POST', '/v1/frame',
            { action: 'open_naru_page', window_id: windowId, page: 'settings.html#' + route });
          check(opened?.status === 200 && opened.json?.ok === true, 'Host did not schedule the marked destination');
          const marked = await until('unique active host tab with the exact marker', async () => {
            const current = await snapshot();
            const matches = current.tabs.filter(tab => tab.url === destination);
            const [tab] = matches;
            return matches.length === 1 && !tab.sleeping && tab.id === current.active_tab_id && tab;
          }, 5000, 50);
          result.targetTabId = marked.id;
          check(Number.isSafeInteger(marked.id) && marked.id > 0, 'Invalid host tab ID');
          if (reuseRoute) {
            assert.equal(marked.id, oldHostTabId, 'Host did not reuse the original settings tab');
            await locationIs(target, destination);
            await until('same marked CDP target', async () => (await H.listTargets(port))
              .some(item => item.id === target.targetId && item.url === destination));
            result.sameDocument = await target.evaluate('performance.timeOrigin') === oldDocument;
            if (reuseRoute === 'general') check(result.sameDocument, 'General hash did not reuse the existing document');
          } else {
            check(!beforeTabIds.includes(marked.id), 'New handoff reused a pre-existing host tab ID');
            const attached = await until('unique marked CDP target for host tab ' + marked.id, async () => {
              const matches = (await H.listTargets(port)).filter(item => isTabTarget(item) && item.webSocketDebuggerUrl &&
                !previousIds.has(item.id) && !chromeIds.has(item.id) && item.url === destination);
              if (matches.length !== 1) return false;
              const current = await snapshot();
              const markedTabs = current.tabs.filter(tab => tab.url === matches[0].url);
              check(markedTabs.length === 1 && markedTabs[0].id === marked.id && current.active_tab_id === marked.id,
                'Marked CDP target URL does not match the active host tab ID');
              return { target: matches[0], cdp: await H.Cdp.connect(matches[0].webSocketDebuggerUrl, port) };
            });
            target = await watchTarget(context, attached.target, attached.cdp, 'download-handoff-target', port);
            targetEvents = await watchHandoff(target);
          }
          result.targetCdpTargetId = target.targetId;
          check(target.targetId !== observer.targetId, 'Observer and consumer were the same CDP target');
          await until('marked settings mounted', () => ready(target, row('new-tab-mode')));
          check(await target.evaluate('window.__naruQaHandoffInstalled'), 'Consumer probe is missing');
          if (holdInitialRead) {
            await until('initial read captured an empty session snapshot', () => targetEvents.slice(targetMark)
              .some(event => event.op === 'held-read' && event.key === key && event.empty));
          }
          const draft = { url: dirty, targetTabId: marked.id, windowId };
          await frame.evaluate(`chrome.storage.session.set(${q({ [key]: draft })})`);
          if (holdInitialRead) {
            // Let both real storage notifications run before releasing the stale
            // initial read. The recipient must then read the written draft again.
            await until('write reached both tabs during the initial read', () => [
              observerEvents.slice(observerMark), targetEvents.slice(targetMark),
            ].every(events => events.some(event => event.op === 'written' && event.key === key)));
            await target.evaluate('window.__naruQaHeldDraft.release(); delete window.__naruQaHeldDraft');
            result.notificationBeforeInitialReadCompleted = true;
          }
          await until('target displays the sanitized draft', async () =>
            await ready(target, handoffInput) && await value(target, handoffInput) === clean);
          await until('UUID session key deleted', () => draftGone(key));
          await locationIs(target, routeUrl('general'));
          await until('both tabs observed the session write and delete', () =>
            [handoffCounts(observerEvents.slice(observerMark), key), handoffCounts(targetEvents.slice(targetMark), key)]
              .every(counts => counts.writeNotifications >= 1 && counts.deletionNotifications >= 1));

          const reloadMark = targetEvents.length;
          await reload(target);
          await locationIs(target, routeUrl('general'));
          await until('target General remounted', () => ready(target, row('new-tab-mode')));
          check(await target.evaluate('window.__naruQaHandoffInstalled'), 'Reload probe is missing');
          await delay(500);
          await locationIs(observer, routeUrl('general'));
          result.target = handoffCounts(targetEvents.slice(targetMark), key);
          result.observer = handoffCounts(observerEvents.slice(observerMark), key);
          result.reloaded = handoffCounts(targetEvents.slice(reloadMark), key);
          result.fragment = await target.evaluate('location.hash');
          const after = await snapshot();
          result.hostDownloadEntries = after.downloads?.length;
          result.beforeHostTabIds = beforeTabIds;
          result.afterHostTabIds = after.tabs.map(tab => tab.id);
          result.effects = await handoffSideEffects(context, fixture,
            [[target, targetRequests], [observer, observerRequests]], seen);
          const unexpectedTabs = (await H.listTargets(port)).filter(item => isTabTarget(item) &&
            item.id !== target.targetId && !previousIds.has(item.id) && !chromeIds.has(item.id));
          result.unexpectedTargets = unexpectedTabs.map(item => item.id);
          const expectedHostTabIds = reuseRoute ? beforeTabIds : [...beforeTabIds, marked.id];
          assert.deepEqual([...result.afterHostTabIds].sort((a, b) => a - b),
            [...expectedHostTabIds].sort((a, b) => a - b), 'Unexpected host tab IDs after handoff');
          assert.deepEqual(result.target.displayedUrls, [clean]);
          assert.equal(result.target.deleteCalls, 1);
          assert.equal(result.target.deletionNotifications, 1);
          assert.equal(result.target.writeNotifications, 1);
          if (holdInitialRead) check(result.target.reads >= 2, 'Target did not retry its stale initial read');
          result.consumerCdpTargetId = target.targetId;
          assert.deepEqual(result.observer, {
            reads: 0, deleteCalls: 0, deletionNotifications: 1, writeNotifications: 1, displayedUrls: [],
          });
          assert.deepEqual(result.reloaded, {
            reads: 0, deleteCalls: 0, deletionNotifications: 0, writeNotifications: 0, displayedUrls: [],
          });
          assert.equal(await count(observer, handoffInput), 0);
          assert.equal(await count(target, handoffInput), 0);
          assert.equal(result.fragment, '#general');
          assert.equal(result.hostDownloadEntries, 0);
          assert.equal(result.unexpectedTargets.length, 0);
          assertNoHandoffSideEffects(result.effects);
          key = undefined;
        }
      } catch (error) {
        bodyError = error;
      } finally {
        const cleanupErrors = [];
        const cleanup = async operation => {
          try { await operation(); }
          catch (error) { cleanupErrors.push(error); }
        };
        if (key) await cleanup(() => fixture.evaluate(`chrome.storage.session.remove(${q(key)})`));
        if (frameTarget && windowId) await cleanup(async () => {
          frame ??= await H.Cdp.connect(frameTarget.webSocketDebuggerUrl, port);
          let reply, debuggerClosed = false;
          try {
            reply = await frame.evaluate(`window.naruApi("POST", "/v1/frame", { action: "close_window", window_id: ${q(windowId)} })`);
          } catch (error) {
            if (error.message !== 'debugger closed') throw error;
            debuggerClosed = true;
          }
          await until('race topbar gone & window 1 survived', async () => {
            const ts = await H.listTargets(port);
            return !ts.some(t => t.id === frameTarget.id) && ts.some(t => existingTopbarIds.has(t.id));
          });
          if (!debuggerClosed) check(reply?.status === 200 && reply.json?.ok === true,
            'Race topbar did not acknowledge close_window');
          detail.raceWindowClosed = true;
        });
        frame?.close();
        target?.close();
        await cleanup(() => owner.close(observerTab));
        if (cleanupErrors.length) {
          detail.cleanupError = cleanupErrors.map(error => error.message).join('; ');
          if (!bodyError) throw cleanupErrors[0];
        }
      }
      if (bodyError) throw bodyError;
    }, 'Astra 판결 #9 §E · W2-F-E8 대상 탭 계약');

  await checkCase(context, 'download-handoff-queue', '다운로드 관리', 'durable-downloads.html',
    '두 인계 시험 후 BITS 작업 0개', '격리 큐의 실제 목록 검증', async detail => {
      await go(page, 'durable-downloads.html');
      const reply = await host(page, '/v1/durable-downloads', { action: 'list' });
      check(reply.body.ok === true && Array.isArray(reply.body.items), 'The isolated durable download queue was unreadable');
      detail.jobs = reply.body.items.length;
      assert.equal(detail.jobs, 0);
    }, 'Astra 판결 #8 §5');
}

async function routineChecks(context, frame, settings, conversation) {
  const page = settings.page, fixture = conversation.page;
  await checkCase(context, 'routine-run', '내 루틴 / 지금 실행 / 일시 정지', '#routines',
    'fixture 대화 1개와 완료 실행 기록 1개', '일시정지·재개 후 호스트와 다시 열린 UI 일치', async detail => {
      const name = 'W4-Q 일과';
      // Select a distant wall-clock time so the scheduled tick cannot race the manual run.
      const hour = String((new Date().getHours() + 12) % 24).padStart(2, '0');
      await seed(fixture, { type: 'ai_routine_create', name, prompt: 'W4-Q 루틴 응답',
        schedule: { kind: 'daily', time: hour + ':00' }, conversation: 'new', tool_mode: 'off' });
      const routine = async () => (await ai(fixture)).routines.items.find(item => item.name === name);
      const { id, history: initial } = await until('seeded routine', routine);
      check(initial.length === 0, 'Fixture routine already has a run');
      const card = `[data-routine-id=${q(id)}]`;
      await go(page, 'routines');
      const mark = page.requests.length;
      await click(page, card + ' ' + role('routine-run'));
      const completed = await until('one finished routine', async () => {
        const item = await routine();
        return item?.history.some(run => run.status === 'completed' && run.conversation_id) && item;
      }, 45_000);
      check(completed.history.length === 1, 'Unexpected routine run count');
      const run = completed.history[0];
      const transcript = await seed(fixture, { type: 'ai_session_rows', conversation_id: run.conversation_id, after: null, limit: 40 });
      const reply = transcript.rows.filter(item => item.role === 'assistant').flatMap(item => item.content || [])
        .find(part => part.type === 'text' && part.text)?.text;
      check(reply?.trim(), 'Routine did not produce an assistant reply');
      const replyLines = reply.split(/\r?\n/)
        .map(line => line.replace(/^\s*(?:[-*+]|\d+\.)\s+/, '').trim())
        .filter(Boolean);
      check(replyLines.length > 0, 'Routine did not produce non-empty transcript lines');
      const writes = page.requests.slice(mark).filter(event => event.operation === 'ai_routine_run_now');
      check(writes.length === 1 && writes[0].status === 200, 'Expected one completed manual run request');
      for (const enabled of [false, true]) {
        await setSwitch(page, card + ' [role="switch"]', enabled);
        await until('routine pause persisted', async () => (await routine()).paused === !enabled);
        await reload(page);
        await until('reopened routine switch', async () =>
          await attr(page, card + ' [role="switch"]', 'aria-checked') === String(enabled));
      }
      Object.assign(detail, { id, runCount: writes.length, historyRows: (await routine()).history.length,
        status: run.status, fixtureReply: true, resumed: true });
      check(detail.historyRows === 1, 'Pause or resume created an extra run');
      await activate(frame, settings);
      await click(page, card + ' ' + role('routine-edit'));
      const before = await frame.inventory();
      const open = page.requests.length;
      await click(page, role('routine-history-open'));
      const selected = await posted(page, open, '/v1/command', 'ai_select_conversation');
      assert.equal(selected.conversationId, run.conversation_id);
      await posted(page, open, settingsPath, 'open_page');
      const opened = await frame.active(routeUrl('conversation.html'), before, conversation);
      await until('conversation state and rendered transcript match the routine run', async () => {
        if ((await ai(opened.page))?.workspace?.active_id !== run.conversation_id) return false;
        const text = await opened.page.evaluate(`[...document.querySelectorAll('[data-role="session-turns"],[data-role="messages"]')]
          .filter(e => !e.hidden && e.getClientRects().length).map(e => e.textContent).join('\\n')`);
        return replyLines.every(line => text.includes(line));
      });
      await assertQuiet(page);
      await assertQuiet(opened.page);
      detail.conversation = { activeId: run.conversation_id, commandStatus: selected.status, targetId: opened.page.targetId,
        hostTabId: opened.id, renderedBody: true };
    });

  await checkCase(context, 'routine-timezone-shared', '시간대 바꾸기 / 루틴 취소', '#routines',
    '루틴 폼 밖의 공유 시간대 제어 및 편집 취소 시 시간대 보존', '원래 시스템 시간대 복원', async detail => {
      await activate(frame, settings);
      await go(page, 'routines');
      const tzText = role('routines-timezone');
      const tzChange = role('routines-timezone-change');
      const tzSelect = role('routines-timezone-select');
      await until('shared timezone controls mounted outside form', async () =>
        await ready(page, tzText) && await ready(page, tzChange));
      assert.equal(await page.evaluate(`(() => {
        const form = document.querySelector(${q(role('routine-form'))});
        const tz = document.querySelector(${q(tzText)});
        return Boolean(form && tz && !form.contains(tz));
      })()`), true, 'Timezone control must sit outside individual routine form');
      try {
        await click(page, tzChange);
        await until('timezone options loaded', () => ready(page, tzSelect));
        const zoneState = await page.evaluate(`(() => {
          const el = document.querySelector(${q(tzSelect)});
          const opts = [...el.options];
          const target = opts.find(opt => opt.value && !opt.disabled && !opt.selected);
          return { index: el.selectedIndex, targetIndex: target ? opts.indexOf(target) : -1, targetValue: target?.value || '' };
        })()`);
        const targetZone = zoneState.targetValue;
        check(targetZone && zoneState.targetIndex >= 0, 'Expected at least one selectable non-current Windows timezone');
        await click(page, tzSelect);
        const down = zoneState.targetIndex > zoneState.index;
        for (let n = 0; n < Math.abs(zoneState.targetIndex - zoneState.index); n++) {
          await page.key(down ? 'ArrowDown' : 'ArrowUp', down ? 'ArrowDown' : 'ArrowUp', down ? 40 : 38);
        }
        await page.key('Enter', 'Enter', 13);
        await until('shared timezone persisted and selector closed', async () =>
          (await ai(fixture)).routines.timezone_key === targetZone && !(await ready(page, tzSelect)));
        await click(page, role('routine-edit'));
        await until('routine edit form opened', () => ready(page, role('routine-name')));
        assert.equal(await page.evaluate(`document.querySelector(${q(role('routine-form'))})
          .querySelectorAll(${q(tzSelect + ',' + tzChange)}).length`), 0);
        await inputText(page, role('routine-name'), '취소할 루틴 이름');
        await click(page, role('routine-cancel'));
        await until('routine edit form closed', async () => !await ready(page, role('routine-name')));
        assert.equal((await ai(fixture)).routines.timezone_key, targetZone);
        detail.selectedZone = targetZone;
        detail.preservedAfterCancel = true;
      } finally {
        await seed(fixture, { type: 'ai_permission_settings_set', routine_timezone: null });
      }
    }, 'Astra P1-5');
}

async function memoryChecks(context, page, fixture) {
  const saved = 'W4-Q Markdown 회의록 양식 사용';
  const omitted = 'W4-Q 내보내지 않을 항목';
  await checkCase(context, 'memory-consent', '메모리 사용 / 일화 기억 사용', '#memory-configure',
    '동의 후 켜기·철회·전역 OFF', '취소는 쓰기 0회, 재진입과 새 로드에서 OFF', async detail => {
      await go(page, 'memory-configure');
      await until('memory-enabled row mounted', () => ready(page, toggle('memory-enabled')));
      assert.equal(await label(page, row('memory-enabled') + ' .ui-settings-row-desc'), '대화에서 기억을 생성하고 사용합니다.');
      const episode = toggle('episodic-memory-enabled');
      await setSwitch(page, toggle('memory-enabled'), true);
      await setSwitch(page, episode, false);
      const mark = page.requests.length;
      await click(page, episode);
      const dialog = 'dialog[open]';
      await until('episodic consent dialog appeared', () => ready(page, dialog));
      check((await label(page, dialog)).includes('같은 모델에 한 번 더 보냅니다'), 'Model-transmission disclosure is missing');
      await textClick(page, dialog + ' button', '취소');
      check(await attr(page, episode, 'aria-checked') === 'false' &&
        page.requests.slice(mark).filter(event => event.operation === 'ai_episode_enable').length === 0,
      'Cancelling consent enabled episodes');
      await click(page, episode);
      await until('consent dialog reopened', () => ready(page, dialog));
      await textClick(page, dialog + ' button', '사용');
      await until('episodes enabled', async () => (await ai(fixture)).episodes.enabled === true);
      await setSwitch(page, episode, false);
      await until('episode consent revoked', async () => (await ai(fixture)).episodes.enabled === false);
      await setSwitch(page, toggle('memory-enabled'), false);
      await go(page, 'memory');
      await go(page, 'memory-configure');
      await reload(page);
      await until('reloaded policy is OFF', async () =>
        await ready(page, toggle('memory-enabled')) &&
        await attr(page, toggle('memory-enabled'), 'aria-checked') === 'false' &&
        await attr(page, episode, 'aria-checked') === 'false');
      const state = await ai(fixture);
      check(state.memory.enabled === false && state.episodes.enabled === false, 'Host consent or global memory was re-enabled');
      check(page.requests.slice(mark).filter(event => event.operation === 'ai_episode_enable').length === 2,
        'Consent enable and revoke should each write once');
      Object.assign(detail, { cancelledWrites: 0, episodeWrites: 2, episodic: false, globalMemory: false });
    });

  await checkCase(context, 'memory-tools-off', '고급 메모리 관리 / 의미로 검색 / 내보내기', '#memory → #memory-configure → #memory-tools',
    '전역 OFF에서 저장 기억 검색·활성 항목 Markdown 생성',
    '사용이 꺼진 항목을 내보내기에서 제외', async detail => {
      for (const text of [saved, omitted]) await seed(fixture, { type: 'ai_memory_add', text });
      const items = (await ai(fixture)).memory.items;
      const off = items.find(item => item.text === omitted);
      check(off, 'Second fixture memory was not created');
      await seed(fixture, { type: 'ai_memory_update', id: off.id, enabled: false });
      await go(page, 'memory');
      await until('stored memory displayed', async () => (await label(page, role('memory-list')) || '').includes(saved));
      await go(page, 'memory-configure');
      await setSwitch(page, toggle('memory-enabled'), false);
      await textClick(page, '.settings-content a[href="#memory-tools"]', '고급 메모리 관리');
      await locationIs(page, routeUrl('memory-tools'));
      await until('manual recall control enabled', () => ready(page, role('recall-search')));
      await page.typeInto(role('recall-search'), saved);
      await click(page, role('recall-submit'));
      await until('manual recall returned or displayed an error', async () =>
        await ready(page, role('recall-result')) || await ready(page, role('recall-error')) ||
        await label(page, role('recall-status')) === '관련 기억을 찾지 못했습니다.', 60_000);
      const results = await label(page, role('recall-results'));
      check(results?.includes(saved), 'Manual semantic search missed the saved fixture: ' +
        (await label(page, role('recall-error')) || await label(page, role('recall-status'))));
      detail.manualSearchFound = true;
      // Read the real file payload at the anchor boundary. Do not interact with the OS Save As picker.
      await page.evaluate(`(() => {
        const click = HTMLAnchorElement.prototype.click;
        HTMLAnchorElement.prototype.click = function () {
          if (this.download !== 'naru-memory.md' || !this.href.startsWith('blob:')) return click.call(this);
          HTMLAnchorElement.prototype.click = click;
          window.__qaExport = fetch(this.href).then(r => r.text()).then(text => ({ text, file: this.download }));
        };
      })()`);
      await click(page, role('memory-export'));
      const file = await until('exported Markdown blob', () => page.evaluate('window.__qaExport'));
      assert.deepEqual(file, { file: 'naru-memory.md', text: '- ' + saved + '\n' }, 'Unexpected Markdown export');
      check((await ai(fixture)).memory.enabled === false, 'Manual actions enabled global memory');
      Object.assign(detail, { file: file.file, exportBytes: Buffer.byteLength(file.text),
        exported: 'blob before native Save As', omittedDisabledItem: true, globalMemory: false });
    });
}

async function skillsChecks(context, page, fixture) {
  await checkCase(context, 'project-skills-readonly', '프로젝트 스킬', '#plugins/skills',
    '선택한 프로젝트의 fixture 문서를 읽음',
    '다른 프로젝트 미노출, 목록·상세 수정 컨트롤·쓰기 요청 0', async detail => {
      const projectName = 'W4-Q 프로젝트 스킬', otherProjectName = 'W4-Q 별도 스킬';
      const description = '프로젝트의 격리된 시험 문서를 확인하고 목록에서 생략된 설명이 상세 화면에서 끝까지 읽히는지 확인합니다. '
        .repeat(4).trim() + ' 원문 설명의 마지막 문장입니다.';
      for (const name of [projectName, otherProjectName]) {
        await seed(fixture, { type: 'ai_create_project', name, instructions: '' });
      }
      const projects = (await ai(fixture)).workspace.projects;
      const sources = {};
      for (const [name, skill] of [[projectName, 'qa-project-skill'], [otherProjectName, 'qa-other-skill']]) {
        const id = projects.find(project => project.name === name)?.id;
        check(typeof id === 'string' && /^[a-zA-Z0-9_-]+$/.test(id), 'Missing or unsafe project ID');
        const file = path.join(context.debug.profile, 'naru', 'ai', 'projects', id, '.agents', 'skills', skill, 'SKILL.md');
        fs.mkdirSync(path.dirname(file), { recursive: true });
        fs.writeFileSync(file, `---\nname: ${skill}\ndescription: ${description}\n---\n# ${skill}\n프로젝트 범위 읽기 전용\n`);
        sources[name] = { id, file, hash: hash(file) };
      }
      await go(page, 'plugins/skills');
      const scope = role('skills-scope-select');
      await until('project scope option ready', () => count(page, scope + ' option[value=' + q(sources[projectName].id) + ']'));
      const mark = page.requests.length;
      await page.evaluate(`(() => {
        const el = document.querySelector(${q(scope)});
        el.value = ${q(sources[projectName].id)};
        el.dispatchEvent(new Event('change', { bubbles: true }));
      })()`);
      const group = role('skills-group') + '[data-group="project"]';
      const skill = group + ' ' + role('skills-row') + '[data-name="qa-project-skill"]';
      await until('project skill visible', () => ready(page, skill));
      check(await count(page, group + ' ' + role('skills-row')) === 1, 'Another scope leaked into the project');
      const writes = ['skills-new-menu-button', 'skills-new', 'skills-import', 'skills-edit', 'skills-delete',
        'skills-save', 'skills-switch', 'skills-copy', 'skills-clone', 'skills-make-copy', 'skills-duplicate'].map(role).join(',');
      check(await count(page, writes) === 0, 'Writable project skill list control');
      const listDescription = skill + ' ' + role('skills-desc');
      await scrollTo(page, listDescription);
      detail.listDescription = await measure(page, listDescription, true);
      assert.equal(await label(page, listDescription), description);
      assertReadable(detail.listDescription, 'skill list description');
      check(detail.listDescription.observations.some(issue => issue.reason === 'skills-list-ellipsis' &&
        issue.text === description), 'Long list description did not use its one-line ellipsis');
      const opener = skill + ' ' + role('skills-open');
      const originalStyles = await page.evaluate(`[${q(skill)}, ${q(opener)}].map(selector =>
        document.querySelector(selector).getAttribute('style'))`);
      try {
        await page.evaluate(`(() => {
          const row = document.querySelector(${q(skill)});
          const button = document.querySelector(${q(opener)});
          const description = document.querySelector(${q(listDescription)});
          const { left, width } = description.getBoundingClientRect();
          // Hold the description's layout while narrowing its outer clipping boundary.
          button.style.minWidth = button.getBoundingClientRect().width + 'px';
          row.style.maxWidth = Math.floor(left - row.getBoundingClientRect().left + width / 2) + 'px';
          row.style.overflowX = 'clip';
        })()`);
        const constrained = await measure(page, listDescription, true);
        check(constrained.clipped.some(issue => issue.axis === 'x' &&
          issue.clippingAncestor.class.split(/\s+/).includes('skills-row')),
        'Narrowing the outer skill row did not report visible description clipping');
        detail.outerBoundaryClipDetected = true;
      } finally {
        const restored = await page.evaluate(`[${q(skill)}, ${q(opener)}].map((selector, index) => {
          const element = document.querySelector(selector);
          const style = ${q(originalStyles)}[index];
          if (style === null) {
            element.style.cssText = '';
            element.removeAttribute('style');
          } else {
            element.setAttribute('style', style);
          }
          return {
            attr: element.getAttribute('style') || null,
            maxWidth: element.style.maxWidth,
            overflowX: element.style.overflowX,
            minWidth: element.style.minWidth,
          };
        })`);
        assert.deepEqual(restored, originalStyles.map(style => ({
          attr: style || null,
          maxWidth: '',
          overflowX: '',
          minWidth: '',
        })), 'Inline skill row styles were not restored');
        assertReadable(await measure(page, listDescription, true), 'restored skill list description');
      }
      await click(page, skill + ' ' + role('skills-open'));
      await until('actual project skill text', async () => (await label(page, role('skills-body')) || '').includes('프로젝트 범위 읽기 전용'));
      const fullDescription = role('skills-fact-description-value');
      await scrollTo(page, fullDescription);
      detail.fullDescription = await label(page, fullDescription);
      detail.descriptionLayout = await measure(page, fullDescription, true);
      detail.descriptionScreenshot = await shot(context, page, 'skill-description-detail', wide);
      assert.equal(detail.fullDescription, description);
      assertReadable(detail.descriptionLayout, 'full skill description');
      check(await count(page, writes) === 0, 'Writable project skill detail control');
      const operations = page.requests.slice(mark).filter(event => /^ai_skills?_/.test(event.operation || ''))
        .map(event => event.operation);
      check(operations.includes('ai_skills_list') && operations.includes('ai_skills_read') &&
        operations.every(op => ['ai_skills_list', 'ai_skills_read'].includes(op)), 'Expected only project list/read requests');
      for (const source of Object.values(sources)) assert.equal(hash(source.file), source.hash, 'Fixture changed on disk');
      Object.assign(detail, { beforeAfterHashesMatch: true, operations, projectItems: 1, writeControls: 0 });
    }, 'Astra 판결 #9 §B');
}

async function mcpChecks(context, page, fixture) {
  await checkCase(context, 'mcp-oauth', 'MCP 서버 / 연결 / 도구 보기 / 취소', '#plugins/mcp',
    '루프백 OAuth 승인·도구 조회, 대기 중 취소',
    '자동 인증 0회, 팝업·콜백 리스너 정리 및 코드·토큰 미노출', async detail => {
      check(!await isListening(oauthPort), 'MCP callback port is already occupied: ' + oauthPort);
      const fake = await OAuth.start();
      try {
        const server = async name => (await ai(fixture)).mcp.servers.find(item => item.name === name);
        const add = (name, url) => seed(fixture, { type: 'ai_mcp_save', name,
          server: { enabled: true, transport: { kind: 'streamable-http', url, auth: { type: 'auto' } } } });
        const line = name => role('mcp-list') + ' li[data-name=' + q(name) + ']';
        const action = async (name, id) => {
          await page.send('Page.bringToFront');
          await click(page, line(name) + ' ' + role('mcp-menu-button'));
          await click(page, line(name) + ' [data-action=' + q(id) + ']');
        };
        const noPopup = async () => !(await H.listTargets(context.debug.port)).some(target =>
          target.type === 'page' && (target.url.startsWith(fake.origin + '/') ||
            target.url.startsWith('http://127.0.0.1:' + oauthPort + '/')));
        const approved = 'qa-oauth-approved', waiting = 'qa-oauth-waiting';
        await add(approved, fake.mcpUrl);
        check(!fake.kinds().includes('authorize') && !await isListening(oauthPort), 'Saving started OAuth');
        await go(page, 'plugins/mcp');
        await action(approved, 'connect');
        await until('OAuth connected with actual tools', async () => {
          const found = await server(approved);
          return found?.connection.status === 'connected' && found.connection.auth_status === 'authorized' &&
            found.tools_cached === OAuth.TOOLS.length &&
            await attr(page, line(approved), 'data-status') === 'connected';
        }, 30_000);
        await until('approved popup and callback closed', async () => await noPopup() && !await isListening(oauthPort));
        await action(approved, 'tools');
        const tools = role('mcp-tools-dialog');
        await until('tool names rendered', async () => {
          const text = await label(page, tools);
          return Boolean(text?.includes('echo') && text?.includes('add'));
        });
        await click(page, role('mcp-tools-close'));
        const tokenCount = fake.kinds().filter(kind => kind === 'token').length;
        check(tokenCount === 1, 'Expected a single loopback token exchange');
        detail.authorized = { exchanges: tokenCount, tools: ['echo', 'add'] };

        fake.setMode('wait');
        await add(waiting, fake.mcpUrl + '?wait=1');
        await action(waiting, 'connect');
        await until('waiting OAuth popup and callback', async () => {
          const found = await server(waiting);
          return found?.connection.status === 'connecting' &&
            found.connection.authorization_url?.startsWith(fake.origin + '/authorize?') &&
            fake.kinds().filter(kind => kind === 'authorize').length === 2 &&
            await isListening(oauthPort) && !await noPopup();
        }, 30_000);
        await action(waiting, 'cancel');
        await until('cancelled popup, callback and host flow', async () => {
          const found = await server(waiting);
          return found?.connection.status === 'connect' && !found.connection.authorization_url &&
            await noPopup() && !await isListening(oauthPort);
        });
        check(fake.kinds().filter(kind => kind === 'token').length === tokenCount, 'Cancelled authorization exchanged a code');
        const plain = (await page.evaluate('document.documentElement.outerHTML')) + q(await ai(fixture));
        const secret = /\b(?:at|rt|code)-[A-Za-z0-9_-]{20,}/;
        check(!secret.test(plain), 'Loopback token or code leaked to DOM/state');
        const credentialFile = path.join(context.debug.profile, 'naru', 'ai', 'mcp-credentials.dpapi');
        check(fs.existsSync(credentialFile) && !secret.test(fs.readFileSync(credentialFile, 'latin1')),
          'MCP credentials are absent or unsealed');
        detail.cancelled = { status: 'connect', popupCount: 0, listeners: 0, tokenExchanges: 0, plaintextLeaks: 0 };
      } finally {
        await fake.close();
      }
    }, 'Astra 판결 #6 §2, §4 · CODE_REVIEW.md §3.4, §3.6');
}

async function protectedChecks(context, frame, settings) {
  const page = settings.page;
  await checkCase(context, 'protected-navigation', '비밀번호 / 상황 인식', '#passwords · #context-awareness',
    '별도 최상위 문서가 보호 IPC 조회를 직접 수행',
    '레일에서 일반으로 복귀 및 Back/Forward', async detail => {
      for (const [id, target, endpoint] of [
        ['passwords', 'vault.html#settings-passwords', '/v1/vault'],
        ['context-awareness', 'context-activity.html#settings-context', '/v1/context-activity'],
      ]) {
        await go(page, 'general');
        const mark = page.requests.length;
        await click(page, rail(id));
        await locationIs(page, routeUrl(target));
        check(await page.evaluate('self === top'), 'Protected document was not top-level');
        await until(target + ' protected API replied', () => page.requests.slice(mark).some(event =>
          event.path === endpoint && event.status === 200 && event.document?.startsWith(routeUrl(target.split('#')[0]))));
        const returning = page.requests.length;
        await click(page, rail('general'));
        await locationIs(page, routeUrl('general'));
        await until('General after protected document', () => ready(page, row('new-tab-mode') + ' [aria-checked="true"]'));
        check(!page.requests.slice(returning).some(event => event.path === endpoint &&
          event.document?.startsWith(routeUrl('settings.html'))), 'General issued a protected request');
        await page.evaluate('history.back()');
        await locationIs(page, routeUrl(target));
        await page.evaluate('history.forward()');
        await locationIs(page, routeUrl('general'));
        detail[id] = { document: target, endpoint, topLevel: true, status: 200, backForward: true };
      }
    }, 'Astra E2 · CODE_REVIEW.md §3.1');

  await checkCase(context, 'protected-search-availability', '보호 문서 설정 검색 가용성', 'vault.html · context-activity.html',
    '설정 탭에서 미니 팝업을 끄고 즉시 다른 경로로 이동해도 열린 보호 문서 탭이 재로드 없이 cross-tab storage 동기화로 mini-popup-shortcut을 제외',
    '열린 보호 탭 닫기 및 원래 mini_popup_enabled 상태 복원', async detail => {
      await activate(frame, settings);
      await go(page, 'general');
      const initialMini = Boolean((await controls(page, 'get_mini_popup')).mini_popup_enabled);
      const searchInput = '.settings-search-field input';
      const searchSettled = tabPage => tabPage.evaluate(
        "Boolean(document.querySelector('.settings-search-panel:not([hidden])') && (document.querySelector('.settings-search-empty') || document.querySelector('.settings-search-option')))");
      let vaultTab = null;
      let ctxTab = null;
      try {
        if (!initialMini) {
          await go(page, 'mini-popup');
          await until('mini-popup toggle ready to enable', () => ready(page, toggle('mini-popup-enabled')));
          await setSwitch(page, toggle('mini-popup-enabled'), true);
        } else {
          await go(page, 'mini-popup');
        }
        await until('miniPopupEnabled mirrored to localStorage as 1', () =>
          page.evaluate("localStorage.getItem('naru.settings.miniPopupEnabled') === '1'"));

        vaultTab = await frame.create(routeUrl('vault.html#settings-passwords'));
        ctxTab = await frame.create(routeUrl('context-activity.html#settings-context'));

        for (const [id, tab, endpoint] of [
          ['passwords', vaultTab, '/v1/vault'],
          ['context-awareness', ctxTab, '/v1/context-activity'],
        ]) {
          await activate(frame, tab);
          await until(id + ' protected API ready while mini-popup ON', () =>
            tab.page.requests.some(event => event.path === endpoint && event.status === 200));
          await until(id + ' search input ready', () => ready(tab.page, searchInput));
          await tab.page.typeInto(searchInput, '키보드 단축키');
          await until(id + ' search settled with mini-popup ON', () => searchSettled(tab.page));
          const hasMiniShortcut = await tab.page.evaluate(
            `[...document.querySelectorAll('.settings-search-option')].some(el => el.textContent.includes('미니 팝업'))`);
          assert.equal(hasMiniShortcut, true, `${id} should include mini-popup-shortcut while miniPopupEnabled is true`);
          await tab.page.key('Escape', 'Escape', 27);
        }

        // Toggle Mini Popup OFF via real UI click and immediately navigate to #general mid-save (no reload).
        await activate(frame, settings);
        await go(page, 'mini-popup');
        await until('mini-popup toggle is ON before real UI click', async () =>
          await ready(page, toggle('mini-popup-enabled')) &&
          (await attr(page, toggle('mini-popup-enabled'), 'aria-checked')) === 'true');
        await click(page, toggle('mini-popup-enabled'));
        await click(page, rail('general'));
        await locationIs(page, routeUrl('general'));
        await until('miniPopupEnabled committed OFF and mirrored to localStorage', async () =>
          await page.evaluate("localStorage.getItem('naru.settings.miniPopupEnabled') === '0'") &&
          (await controls(page, 'get_mini_popup')).mini_popup_enabled === false);

        // Switch to already-open protected tabs with ZERO reload on either tab.
        for (const [id, tab] of [
          ['passwords', vaultTab],
          ['context-awareness', ctxTab],
        ]) {
          await activate(frame, tab);
          await until(id + ' search input ready after cross-tab sync', () => ready(tab.page, searchInput));

          await tab.page.typeInto(searchInput, '미니 팝업');
          await until(id + ' search settled for 미니 팝업', () => searchSettled(tab.page));
          const leakedMiniControls = await tab.page.evaluate(
            `[...document.querySelectorAll('.settings-search-option')].some(el => el.textContent.includes('키보드 단축키') || el.textContent.includes('기본값으로 복원'))`);
          assert.equal(leakedMiniControls, false, `${id} leaked mini-popup-shortcut/reset without reload for "미니 팝업"`);

          await tab.page.typeInto(searchInput, '키보드 단축키');
          await until(id + ' search settled for 키보드 단축키', () => searchSettled(tab.page));
          const leakedMiniSection = await tab.page.evaluate(
            `[...document.querySelectorAll('.settings-search-option')].some(el => el.textContent.includes('미니 팝업'))`);
          assert.equal(leakedMiniSection, false, `${id} leaked mini-popup-shortcut without reload for "키보드 단축키"`);

          await tab.page.key('Escape', 'Escape', 27);
          detail[id] = { crossTabSyncWithoutReload: true };
        }
      } finally {
        if (ctxTab) await frame.close(ctxTab).catch(() => {});
        if (vaultTab) await frame.close(vaultTab).catch(() => {});
        await activate(frame, settings).catch(() => {});
        await controls(page, 'set_mini_popup_enabled', { value: initialMini }).catch(() => {});
        await go(page, 'general').catch(() => {});
        await reload(page).catch(() => {});
        await until('miniPopupEnabled localStorage restored', () =>
          page.evaluate(`localStorage.getItem('naru.settings.miniPopupEnabled') === ${q(initialMini ? '1' : '0')}`), 5_000).catch(() => {});
        await go(page, 'general').catch(() => {});
      }
    }, 'Astra E13 · P1-7 · P2-1');

  await checkCase(context, 'vault-settings-geometry', '비밀번호 / 나루 금고', 'vault.html ↔ vault.html#settings-passwords',
    '좁은 창의 레일과 독립 금고 6개 화면', '보호 문서 안에서 전환 후 각각의 루트 크기 복원', async detail => {
      const size = { width: 600, height: 860 };
      const modes = () => page.evaluate(`({
        standalone: Boolean(document.querySelector('#vault-management:not([hidden])')),
        settings: Boolean(document.querySelector('#vault-settings:not([hidden])')),
        rootFont: getComputedStyle(document.documentElement).fontSize,
        rail: document.querySelector('.settings-rail')?.getBoundingClientRect().width ?? null,
      })`);
      try {
        await metrics(page, size);
        await go(page, 'vault.html');
        await until('fixture vault ready', async () => await attr(page, '#vault-lock-badge', 'data-lock-state') === 'uninitialized');
        detail.standalone = await modes();
        assert.deepEqual(detail.standalone, { standalone: true, settings: false, rootFont: '15px', rail: null });
        detail.views = [];
        for (const id of ['passwords', 'passkeys', 'cards', 'sync', 'backup', 'security']) {
          const link = `#vault-rail-sections [data-vault-view=${q(id)}]`;
          await click(page, link);
          await until('standalone vault view ' + id, async () =>
            await ready(page, '#vault-view-' + id) && await attr(page, link, 'aria-current') === 'location');
          assert.equal(await count(page, '.vault-view:not([hidden])'), 1);
          detail.views.push(id);
        }
        await go(page, 'vault.html#settings-passwords');
        await until('password settings replaces standalone management', async () =>
          await ready(page, '#vault-settings .settings-content') && await count(page, '#vault-management') === 0);
        detail.settings = await modes();
        assert.deepEqual(detail.settings, {
          standalone: false, settings: true, rootFont: '16px', rail: size.width,
        });
        await go(page, 'vault.html');
        await until('standalone management restored', async () => (await modes()).standalone);
        detail.restored = await modes();
        assert.deepEqual(detail.restored, detail.standalone);
      } finally { await metrics(page, wide); }
    }, 'Astra 판결 #8 §2 · CODE_REVIEW.md §3.1');
}

async function workspaceAndChannelChecks(context, frame, settings, conversation) {
  const page = settings.page;
  const fixture = conversation.page;
  let testProjectId = null;
  let archivedConvId = null;
  let originalConvId = null;
  let openedArchived = null;

  const origState = await ai(fixture);
  originalConvId = origState?.workspace?.active_id || null;

  await checkCase(context, 'channels-project-selector', '채널 프로젝트 선택 / 프로젝트 연결 폴더', '#channels',
    '실제 프로젝트 목록으로 채널 프로젝트 지정·저장·재열람 및 #projects 연결 폴더 문구 확인',
    '테스트 채널과 임시 프로젝트 정리', async detail => {
      const projName = 'QA 채널 프로젝트';
      const created = await host(page, '/v1/command', {
        type: 'ai_create_project', name: projName, instructions: '',
      });
      assert.equal(created.status, 200);
      assert.equal(created.body?.ok, true, 'Create project failed: ' + q(created.body));
      const proj = await until('QA project appears in workspace snapshot', async () => {
        const st = await ai(page);
        return st?.workspace?.projects?.find(p => p.name === projName && !p.archived);
      });
      testProjectId = proj.id;
      detail.projectId = testProjectId;

      // P1-6: #projects uses "연결 폴더" wording
      await go(page, 'projects');
      const projOpenBtn = `[data-project-id=${q(testProjectId)}] [data-role="settings-project-open"]`;
      await until('QA project appears in #projects list', () => ready(page, projOpenBtn));
      await click(page, projOpenBtn);
      await until('project-folder row uses 연결 폴더 copy', async () =>
        (await label(page, row('project-folder') + ' .settings-content-heading')) === '연결 폴더');
      assert.equal(
        await label(page, row('project-folder') + ' .ui-settings-row-desc'),
        '이 프로젝트의 연결 폴더입니다.',
      );
      detail.projectFolderLabel = '연결 폴더';

      // P0-2: #channels project selector populates real ai.workspace.projects and persists across reload + reopen
      await go(page, 'channels');
      await until('add-channel button enabled', () => ready(page, '[data-action="add-channel"]'));
      await click(page, '[data-action="add-channel"]');
      await until('channel editor opened', () => ready(page, role('messenger-name')));
      const channelName = 'QA 채널 프로젝트 테스트';
      await inputText(page, role('messenger-name'), channelName);
      const options = await page.evaluate(`Array.from(document.querySelectorAll(${q(role('messenger-project') + ' option')})).map(o => ({ value: o.value, label: o.textContent.trim() }))`);
      assert.ok(options.some(o => o.value === '' && o.label === '미지정'), 'Missing unassigned option: ' + q(options));
      assert.ok(options.some(o => o.value === testProjectId && o.label === projName), 'Missing real workspace project option: ' + q(options));
      detail.projectOptionsCount = options.length;
      await selectNative(page, role('messenger-project'), testProjectId);
      await click(page, '[data-action="save-messenger"]');
      await until('channel saved with assigned project displayed', async () =>
        (await count(page, 'dialog.settings-dialog[open]')) === 0 &&
        (await label(page, '[data-settings-row="channel-project"] .ui-settings-row-ctrl')) === projName);
      await click(page, '[data-action="edit-channel"]');
      await until('channel edit dialog reopened', () => ready(page, role('messenger-project')));
      assert.equal(await page.evaluate(`document.querySelector(${q(role('messenger-project'))}).value`), testProjectId);
      await textClick(page, 'dialog.settings-dialog[open] .settings-dialog-actions button', '취소');
      await until('edit dialog closed', async () => (await count(page, 'dialog.settings-dialog[open]')) === 0);

      await reload(page);
      const openChannelBtn = `button[data-action="open-channel"][aria-label=${q(channelName + ' 열기')}]`;
      await until('reloaded channel appears in list', () => ready(page, openChannelBtn));
      await click(page, openChannelBtn);
      await until('reloaded channel shows assigned project', async () =>
        (await label(page, '[data-settings-row="channel-project"] .ui-settings-row-ctrl')) === projName);
      await click(page, '[data-action="edit-channel"]');
      await until('reloaded edit dialog preserves project', () => ready(page, role('messenger-project')));
      assert.equal(await page.evaluate(`document.querySelector(${q(role('messenger-project'))}).value`), testProjectId);
      detail.persistedAfterReload = true;
      await textClick(page, 'dialog.settings-dialog[open] .settings-dialog-actions button', '취소');
      await until('reopened edit dialog closed', async () => (await count(page, 'dialog.settings-dialog[open]')) === 0);

      // Clean up test channel
      await click(page, '[data-action="remove-channel"]');
      await until('delete channel dialog opened', () => ready(page, '[data-action="confirm-delete-messenger"]'));
      await click(page, '[data-action="confirm-delete-messenger"]');
      await until('test channel deleted', async () => (await count(page, 'dialog.settings-dialog[open]')) === 0);
    }, 'Astra 감사 P0-2 · P1-6');

  await checkCase(context, 'archived-conversation-open', '보관된 대화 읽기 전용 열기', '#archived-chats',
    '보관된 대화 제목 클릭 시 메시지가 로드되고 archived 상태가 유지되어 ai_send가 차단됨',
    '테스트 보관 대화·프로젝트 정리 및 원래 대화 복구', async detail => {
      try {
        check(testProjectId, 'Missing QA project from channels-project-selector');
        const readyAi = await until('AI provider and model ready for archived test', async () => {
          const st = await ai(fixture);
          return st && st.provider && st.model && !st.running && !st.agent?.running && st;
        });
        const createdConv = await host(fixture, '/v1/command', {
          type: 'ai_new_conversation', project_id: testProjectId, return_conversation_id: true,
        });
        assert.equal(createdConv.status, 200);
        assert.equal(createdConv.body?.ok, true, 'New conversation failed: ' + q(createdConv.body));
        archivedConvId = createdConv.body.conversation_id;
        check(archivedConvId, 'Missing returned conversation_id');

        const promptText = 'QA archive read-only probe';
        const sendRes = await host(fixture, '/v1/command', {
          type: 'ai_send', provider: readyAi.provider, model: readyAi.model, prompt: promptText, expected_active_id: archivedConvId,
        });
        assert.equal(sendRes.status, 200);
        assert.equal(sendRes.body?.ok, true, 'Initial send to conversation failed: ' + q(sendRes.body));
        await until('initial archived conversation reply settled', async () => {
          const st = await ai(fixture);
          if (!st || st.workspace?.active_id !== archivedConvId || st.running || st.agent?.running || st.session?.running) return false;
          const bodyText = await fixture.evaluate('document.body.innerText || ""');
          return bodyText.includes(promptText) || (Array.isArray(st.messages) && st.messages.length >= 2);
        }, 25_000);

        const beforeArchiveState = await ai(fixture);
        const archivedModelBefore = beforeArchiveState?.model || readyAi.model;

        const archRes = await host(fixture, '/v1/command', {
          type: 'ai_archive_conversation', id: archivedConvId, archived: true,
        });
        assert.equal(archRes.status, 200);
        assert.equal(archRes.body?.ok, true, 'Archive conversation failed: ' + q(archRes.body));

        await go(page, 'archived-chats');
        await until('archived conversation appears in #archived-chats', async () =>
          (await count(page, `li[data-id=${q(archivedConvId)}] ${role('archive-open')}`)) === 1);
        const before = await frame.inventory();
        await click(page, `li[data-id=${q(archivedConvId)}] ${role('archive-open')}`);
        openedArchived = await frame.active(routeUrl('conversation.html'), before, conversation);

        const loaded = await until('archived conversation opened with messages loaded', async () => {
          const st = await ai(openedArchived.page);
          if (!st || st.workspace?.active_id !== archivedConvId) return false;
          const bodyText = await openedArchived.page.evaluate('document.body.innerText || ""');
          const hasMsg = bodyText.includes(promptText) ||
            (Array.isArray(st.messages) && st.messages.some(m => String(m.text || m.content || '').includes(promptText)));
          return hasMsg && st;
        });
        const convEntry = loaded.workspace?.conversations?.find(c => c.id === archivedConvId);
        const isArchived = Boolean(loaded.workspace?.archived_conversations?.some(c => c.id === archivedConvId)) &&
          (!convEntry || convEntry.archived === true);
        check(isArchived, 'Opened archived conversation must remain archived: ' + q({
          activeId: loaded.workspace?.active_id,
          archivedCount: loaded.workspace?.archived_conversations?.length,
          activeCount: loaded.workspace?.conversations?.length,
        }));
        detail.loadedWithPrompt = true;

        const blockedSelect = await host(openedArchived.page, '/v1/command', {
          type: 'ai_select', provider: readyAi.provider, model: readyAi.model,
        });
        assert.equal(blockedSelect.status, 200);
        assert.equal(blockedSelect.body?.ok, false, 'ai_select must remain blocked while archived');
        check(String(blockedSelect.body?.error || '').includes('보관을 해제'),
          'Unexpected error when selecting model on archived chat: ' + q(blockedSelect.body));
        const afterSelectState = await ai(openedArchived.page);
        const afterConvEntry = afterSelectState.workspace?.conversations?.find(c => c.id === archivedConvId);
        check(Boolean(afterSelectState.workspace?.archived_conversations?.some(c => c.id === archivedConvId)) &&
          (!afterConvEntry || afterConvEntry.archived === true) &&
          afterSelectState.model === archivedModelBefore,
        'Blocked ai_select mutated archived state or model');
        detail.blockedSelectError = blockedSelect.body.error;

        const blocked = await host(openedArchived.page, '/v1/command', {
          type: 'ai_send', provider: readyAi.provider, model: readyAi.model, prompt: 'blocked-while-archived', expected_active_id: archivedConvId,
        });
        assert.equal(blocked.status, 200);
        assert.equal(blocked.body?.ok, false, 'ai_send must remain blocked while archived');
        check(String(blocked.body?.error || '').includes('보관을 해제'),
          'Unexpected error when sending to archived chat: ' + q(blocked.body));
        detail.blockedSendError = blocked.body.error;
      } finally {
        if (openedArchived && openedArchived.page !== fixture) {
          await frame.close(openedArchived).catch(() => {});
        }
        if (archivedConvId) {
          await host(fixture, '/v1/command', { type: 'ai_delete_conversation', id: archivedConvId }).catch(() => {});
        }
        if (originalConvId) {
          await host(fixture, '/v1/command', { type: 'ai_select_conversation', id: originalConvId }).catch(() => {});
        }
        if (testProjectId) {
          await host(fixture, '/v1/command', { type: 'ai_delete_project', id: testProjectId }).catch(() => {});
        }
      }
    }, 'Astra 감사 P0-3');
}

async function developerChecks(context, page) {
  await checkCase(context, 'developer-config', '나루 CLI / MCP 서버 설정 방법 / 구성 복사', '#developers',
    '도움말 명령과 클라이언트 4종의 복사 값이 실행 중 프로필 모음과 실제 번들에 일치',
    '두 FAQ 동시 펼침과 복사 완료 상태 확인', async detail => {
      const cli = bundleFile(context.bundle, 'naru-cli.exe');
      await go(page, 'developers');
      // The desktop clipboard is shared. Capture only the product clipboard call's argument.
      await page.evaluate(`Object.defineProperty(navigator.clipboard, 'writeText', {
        configurable: true, value: async text => { window.__qaClipboard = text; },
      })`);
      const copied = async () => until('copy delivered', () => page.evaluate('window.__qaClipboard'));
      const clearClipboard = () => page.evaluate('window.__qaClipboard = null');
      try {
        await click(page, row('naru-cli') + ' button[aria-label="나루 CLI 메뉴"]');
        await click(page, '[role="menu"] [data-id="copy"]');
        const psLiteral = cli.replace(/['‘’‚‛]/g, ch => ch + ch);
        assert.equal(await copied(), "& '" + psLiteral + "' --help", 'CLI help path differs');
        const helpOutput = await runFile(cli, ['--help'],
          { env: context.debug.env, cwd: path.dirname(cli) });
        check(helpOutput.stdout.includes('naru-cli'), 'Debug naru-cli help is missing');
        detail.cliPath = cli;
        await click(page, row('external-mcp-config'));
        detail.clients = {};
        for (const client of ['generic', 'claude', 'codex', 'cursor']) {
          const disclosure = `details:has(> ${row('external-mcp-config')})`;
          await choose(page, 'external-mcp-config', client, disclosure);
          await clearClipboard();
          await click(page, disclosure + ' .settings-copy button');
          const ui = await copied();
          const parsed = JSON.parse(ui);
          const entry = (parsed.mcp_servers || parsed.mcpServers)?.naru;
          check(entry && entry.command.toLowerCase() === cli.toLowerCase(), 'Wrong executable in ' + client + ' config');
          const [profileFlag, configFamily, mode] = entry.args;
          check(entry.args.length === 3 && profileFlag === '--profile-family' && mode === 'mcp',
            'Config should bind --profile-family <dir> mcp: ' + q(entry.args));
          check(path.relative(context.debug.profile, configFamily) === '',
            'Config referenced an unexpected profile family: ' + configFamily);
          const output = await runFile(cli, ['--profile-family', context.debug.profile, 'mcp', 'config', '--client', client],
            { env: context.debug.env, cwd: path.dirname(cli) });
          assert.equal(ui, output.stdout, 'Clipboard config differs from CLI stdout for ' + client);
          detail.clients[client] = { match: true, familyBound: true, bytes: Buffer.byteLength(ui) };
          await until('configuration copy feedback', async () =>
            await label(page, disclosure + ' .settings-copy-feedback') === '복사했습니다');
        }
      } finally {
        await page.evaluate('delete navigator.clipboard.writeText; delete window.__qaClipboard');
      }
      await click(page, row('cli-faq'));
      await click(page, row('cli-mcp-faq'));
      detail.openFaqs = await count(page, '.settings-content details[open]:has(> [data-settings-row$="-faq"])');
      check(detail.openFaqs === 2, 'The two FAQ entries should stay independently expanded');
    }, 'Astra E2/E3 · P0-6');

  await checkCase(context, 'developer-mcp-family-isolation', '프로필 모음별 MCP 격리 실행', '#developers',
    '복사한 --profile-family 인수로 서로 다른 두 임시 프로필 모음의 활성화 여부와 default_cli_profile을 각각 따름',
    '임시 격리 폴더에서 naru-cli 직접 실행 후 정리', async detail => {
      const cli = bundleFile(context.bundle, 'naru-cli.exe');
      const isoRoot = path.join(context.root, 'mcp-family-isolation');
      const envRoot = path.join(isoRoot, 'env');
      const env = isolatedEnv(envRoot, context.proxyPort, false);

      // Seed a decoy MSI default profile inside isolated LOCALAPPDATA to verify `--profile-family` never leaks to it.
      const decoyBase = path.join(env.LOCALAPPDATA, 'NaruBrowser', 'BetaServer', 'default');
      const decoyFam = decoyBase + '.profiles';
      fs.mkdirSync(path.join(decoyBase, 'naru', 'ai'), { recursive: true });
      fs.mkdirSync(decoyFam, { recursive: true });
      fs.writeFileSync(path.join(decoyFam, 'profiles.lock'), '');
      fs.writeFileSync(path.join(decoyFam, 'profiles.json'), q({ version: 1, profiles: [] }));
      fs.writeFileSync(path.join(decoyFam, 'developer-settings.json'), q({
        default_cli_profile: 'default', external_mcp_enabled: true,
      }));
      fs.writeFileSync(path.join(decoyBase, 'naru', 'ai', 'workspace.json'), q({
        version: 2, active_id: null,
        projects: [{ id: '99999999-9999-4999-8999-999999999999', name: 'MSI Decoy Project', instructions: '' }],
        conversations: [],
      }));

      // Family A (external_mcp_enabled: false)
      const famOff = path.join(isoRoot, 'family-off');
      const famOffMeta = famOff + '.profiles';
      fs.mkdirSync(famOff, { recursive: true });
      fs.mkdirSync(famOffMeta, { recursive: true });
      fs.writeFileSync(path.join(famOffMeta, 'profiles.lock'), '');
      fs.writeFileSync(path.join(famOffMeta, 'profiles.json'), q({ version: 1, profiles: [] }));
      fs.writeFileSync(path.join(famOffMeta, 'developer-settings.json'), q({
        default_cli_profile: 'default', external_mcp_enabled: false,
      }));

      // Family B (external_mcp_enabled: true, default_cli_profile -> named member p0123456789abcd)
      const famOn = path.join(isoRoot, 'family-on');
      const famOnMeta = famOn + '.profiles';
      const namedId = 'p0123456789abcd';
      const namedDir = path.join(famOnMeta, namedId);
      const defaultProjId = '11111111-1111-4111-8111-111111111111';
      const namedProjId = '22222222-2222-4222-8222-222222222222';
      fs.mkdirSync(path.join(famOn, 'naru', 'ai'), { recursive: true });
      fs.mkdirSync(path.join(namedDir, 'naru', 'ai'), { recursive: true });
      fs.writeFileSync(path.join(famOnMeta, 'profiles.lock'), '');
      fs.writeFileSync(path.join(famOnMeta, 'profiles.json'), q({
        version: 1, profiles: [{ id: namedId, name: 'QA Named Profile', created_ms: 1_700_000_000_000 }],
      }));
      fs.writeFileSync(path.join(famOnMeta, 'developer-settings.json'), q({
        default_cli_profile: namedId, external_mcp_enabled: true,
      }));
      fs.writeFileSync(path.join(famOn, 'naru', 'ai', 'workspace.json'), q({
        version: 2, active_id: null,
        projects: [{ id: defaultProjId, name: 'QA Family Default Project', instructions: '' }],
        conversations: [],
      }));
      fs.writeFileSync(path.join(namedDir, 'naru', 'ai', 'workspace.json'), q({
        version: 2, active_id: null,
        projects: [{ id: namedProjId, name: 'QA Family Named Project', instructions: '' }],
        conversations: [],
      }));

      const copiedArgs = async famDir => {
        const out = await runFile(cli, ['--profile-family', famDir, 'mcp', 'config', '--client', 'claude'],
          { env, cwd: path.dirname(cli) });
        const parsed = JSON.parse(out.stdout);
        const args = parsed.mcpServers?.naru?.args;
        assert.deepEqual(args, ['--profile-family', famDir, 'mcp']);
        return args;
      };

      const runMcpWire = (args, requests) => new Promise((resolve, reject) => {
        const child = spawn(cli, args, { env, cwd: path.dirname(cli), windowsHide: true, stdio: ['pipe', 'pipe', 'pipe'] });
        let stdout = '';
        let stderr = '';
        const timer = setTimeout(() => {
          child.kill();
          reject(new Error('naru-cli mcp timed out: ' + q(args)));
        }, 15_000);
        child.stdout.setEncoding('utf8');
        child.stderr.setEncoding('utf8');
        child.stdout.on('data', chunk => { stdout += chunk; });
        child.stderr.on('data', chunk => { stderr += chunk; });
        child.once('error', error => { clearTimeout(timer); reject(error); });
        child.once('exit', code => { clearTimeout(timer); resolve({ code, stdout, stderr }); });
        child.stdin.end(requests.map(r => q(r)).join('\n') + '\n');
      });

      const offArgs = await copiedArgs(famOff);
      const offRes = await runMcpWire(offArgs, []);
      check(offRes.code !== 0, 'Disabled external_mcp_enabled family must fail: ' + q(offRes));
      check(offRes.stderr.includes('외부 MCP 서버가 꺼져 있습니다'), 'Unexpected refusal message: ' + offRes.stderr);
      detail.disabledFamilyRefused = true;

      const onArgs = await copiedArgs(famOn);
      const onRes = await runMcpWire(onArgs, [
        {
          jsonrpc: '2.0', id: 1, method: 'initialize',
          params: { protocolVersion: '2025-11-25', capabilities: {}, clientInfo: { name: 'qa', version: '1' } },
        },
        { jsonrpc: '2.0', method: 'notifications/initialized' },
        { jsonrpc: '2.0', id: 2, method: 'tools/call', params: { name: 'projects_list', arguments: {} } },
      ]);
      assert.equal(onRes.code, 0, 'Enabled family MCP failed: ' + onRes.stderr);
      const frames = onRes.stdout.trim().split(/\r?\n/).filter(Boolean).map(line => JSON.parse(line));
      const projectsReply = frames.find(f => f.id === 2);
      check(projectsReply && projectsReply.result && projectsReply.result.isError === false,
        'projects_list call failed: ' + q(projectsReply));
      const payload = JSON.parse(projectsReply.result.content[0].text);
      assert.equal(payload.profile_id, namedId, 'Resolved wrong default_cli_profile: ' + q(payload));
      assert.equal(payload.projects?.[0]?.id, namedProjId, 'Resolved wrong workspace projects: ' + q(payload));
      detail.enabledFamilyProfileId = payload.profile_id;
      detail.enabledFamilyProjectId = payload.projects[0].id;

      // E13 / P0-6: Custom default profile folder named `Work.profiles` (with sibling `Work.profiles.profiles`)
      // must succeed, while passing a `.profiles` metadata directory directly (`famOffMeta`) must fail.
      const workDotProfiles = path.join(isoRoot, 'Work.profiles');
      const workMeta = workDotProfiles + '.profiles';
      const workProjId = '44444444-4444-4444-8444-444444444444';
      fs.mkdirSync(path.join(workDotProfiles, 'naru', 'ai'), { recursive: true });
      fs.mkdirSync(workMeta, { recursive: true });
      fs.writeFileSync(path.join(workMeta, 'profiles.lock'), '');
      fs.writeFileSync(path.join(workMeta, 'profiles.json'), q({ version: 1, profiles: [] }));
      fs.writeFileSync(path.join(workMeta, 'developer-settings.json'), q({
        default_cli_profile: 'default', external_mcp_enabled: true,
      }));
      fs.writeFileSync(path.join(workDotProfiles, 'naru', 'ai', 'workspace.json'), q({
        version: 2, active_id: null,
        projects: [{ id: workProjId, name: 'Work Dot Profiles Project', instructions: '' }],
        conversations: [],
      }));
      const workArgs = await copiedArgs(workDotProfiles);
      const workRes = await runMcpWire(workArgs, [
        {
          jsonrpc: '2.0', id: 1, method: 'initialize',
          params: { protocolVersion: '2025-11-25', capabilities: {}, clientInfo: { name: 'qa', version: '1' } },
        },
        { jsonrpc: '2.0', method: 'notifications/initialized' },
        { jsonrpc: '2.0', id: 2, method: 'tools/call', params: { name: 'projects_list', arguments: {} } },
      ]);
      assert.equal(workRes.code, 0, 'Work.profiles MCP failed: ' + workRes.stderr);
      const workFrames = workRes.stdout.trim().split(/\r?\n/).filter(Boolean).map(line => JSON.parse(line));
      const workReply = workFrames.find(f => f.id === 2);
      check(workReply && workReply.result && workReply.result.isError === false,
        'Work.profiles projects_list failed: ' + q(workReply));
      const workPayload = JSON.parse(workReply.result.content[0].text);
      assert.equal(workPayload.profile_id, 'default');
      assert.equal(workPayload.projects?.[0]?.id, workProjId);
      detail.workDotProfilesProjectId = workPayload.projects[0].id;

      const metaDirectRes = await runMcpWire(['--profile-family', famOffMeta, 'mcp'], []);
      check(metaDirectRes.code !== 0, 'Direct .profiles metadata folder must fail: ' + q(metaDirectRes));
      detail.metaDirRejected = true;
    }, 'Astra 감사 P0-6');

  await checkCase(context, 'developer-toggles', '세션 저장 / 나루 MCP 서버 사용', '#developers',
    '세션 저장·외부 MCP 토글 각각 호스트에 반영',
    '꺼짐과 켜짐 재로드 유지, 원래 값 복원', async detail => {
      const endpoint = '/v1/settings-controls';
      await go(page, 'developers');
      const initial = (await host(page, endpoint, { op: 'get_developer_settings' })).body;
      for (const [id, field] of [['save-cli-sessions', 'save_sessions'], ['external-mcp-enabled', 'external_mcp_enabled']]) {
        check(typeof initial[field] === 'boolean', 'Developer state missing ' + field);
        const states = [];
        for (const value of [!initial[field], initial[field]]) {
          await setSwitch(page, toggle(id), value);
          await reload(page);
          await until(id + ' after reload', async () => await ready(page, toggle(id)) &&
            await attr(page, toggle(id), 'aria-checked') === String(value));
          const actual = (await host(page, endpoint, { op: 'get_developer_settings' })).body;
          assert.equal(actual[field], value, 'Unexpected host developer setting');
          states.push(value);
        }
        detail[field] = states;
      }
    });
}

function bundleEvidence(dir, debug = false) {
  const binaries = Object.fromEntries(['naru-cef.exe', 'naru-cef.dll', 'naru-cli.exe'].map(name => {
    const file = bundleFile(dir, name);
    return [name, { file, sha256: hash(file) }];
  }));
  const assets = ['manifest.json', 'settings.html', 'settings-catalog.js', 'settings-ui.js', 'settings.css', 'ui.css', 'ui-dark.css'];
  if (debug) assets.push('settings-agents.js', 'settings-personal.js', 'settings-work.js', 'extensions-settings.js',
    'vault.css', 'vault.html', 'history-visits.js', 'frame-shell.js', 'pages.js', 'naru-api.js');
  binaries.extension = Object.fromEntries(assets.map(name => {
    const dir = path.dirname(binaries['naru-cef.exe'].file);
    const file = bundleFile(path.join(dir, 'extension'), name);
    check(path.relative(dir, path.dirname(file)) === 'extension', 'Bundle extension escapes the bundle');
    return [name, hash(file)];
  }));
  return binaries;
}

async function debugWindow(context, app, detail) {
  await until('isolated debug endpoint', async () => {
    check(!app.exit, 'Debug launcher exited: ' + q(app.exit));
    return (await H.listTargets(app.port)).some(target => target.url === topbarUrl(1));
  }, 25_000);
  app.observedPids = await appProcesses(app);
  check(app.observedPids.length, 'Cannot identify the isolated Debug process');
  const frame = await windowFrame(context, 1, { port: app.port });
  // These topbar/sidebar surfaces are created only by the frameless Alloy Views host.
  const log = path.join(app.profile, 'naru-host.log');
  await until('native Alloy Views Window 1 creation', () => fs.existsSync(log) &&
    /frame: created CEF Views frameless window id=1 tab=\d+ private=false/.test(fs.readFileSync(log, 'utf8')));
  const settings = await frame.open('settings.html#privacy');
  await until('Privacy mounted in Window 1', () => ready(settings.page, row('clear-browsing-data') + ' button'));
  await metrics(settings.page, wide);
  Object.assign(detail, { profile: app.profile, port: app.port, windowId: frame.id, runtimeStyle: 'ALLOY',
    settingsTabId: settings.id, settingsCdpTargetId: settings.page.targetId });
  return { frame, settings };
}

async function readOnlyPreferenceChecks(context, exe) {
  await checkCase(context, 'e10-read-only-preferences', '쿠키 · 기본 언어 · 맞춤법 검사', '별도 격리 프로필',
    '사용할 수 없는 값과 정책 상태 표시', 'Windows 정책 변경 없이 CEF 실측값에 따라 검증', async detail => {
      const isolated = async (name, evidence, prepare, verify) => {
        const app = startApp(context, exe, name, await A.reservePort(), true, true, { startUrl: newtabUrl, prepare });
        let bodyError;
        try {
          await verify(await debugWindow(context, app, evidence));
        } catch (error) {
          bodyError = error;
          throw error;
        } finally {
          app.stopDetails = evidence.shutdown = {};
          try {
            await stopApp(app, evidence.shutdown);
          } catch (cleanupError) {
            if (bodyError) {
              throw new AggregateError([bodyError, cleanupError], bodyError.message + ' / cleanup: ' + cleanupError.message);
            }
            throw cleanupError;
          }
        }
      };
      const failures = [];
      await isolated('dbgpolicy', detail, profile => {
        fs.mkdirSync(path.join(profile, 'Default'));
        fs.writeFileSync(path.join(profile, 'Default', 'Preferences'), q({
          profile: { cookie_controls_mode: 'invalid' },
          browser: { enable_spellchecking: true },
          spellcheck: { dictionaries: [] },
        }), { flag: 'wx' });
      }, async ({ frame, settings }) => {
        const page = settings.page;
        const cookie = detail.cookie = (await controls(page, 'get_cookie_policy')).third_party_cookies;
        if (!cookie.supported) {
          await assertReadOnlyPreference(page, 'third-party-cookies', cookie);
          check(await searchHasNoHits(page, ['서드 파티 쿠키', 'third-party cookies']),
            'Unsupported third-party-cookies should be excluded from settings search');
          detail.cookieSearchExcluded = true;
        } else detail.cookieFixtureNormalized = true;
        await clickRoute(frame, settings, rail('general'), 'general');
        const values = await controls(page, 'get_language_settings');
        const spell = detail.spellcheck = values.spellcheck_enabled;
        const langs = detail.languages = values.preferred_languages;
        if (!spell.supported) await assertReadOnlyPreference(page, 'spellcheck', spell);
        else detail.dictionaryFixtureNormalized = true;
        if (!langs.supported) await assertReadOnlyPreference(page, 'preferred-languages', langs);
        assert.equal(await count(page, '[href^="chrome://settings/languages"]'), 0);
        await assertQuiet(page);
      }).catch(error => failures.push(error));

      const managed = detail.managed = {};
      detail.managedStateObserved = false;
      await isolated('dbgmanaged', managed, profile => {
        const policies = [['BlockThirdPartyCookies', true], ['SpellcheckEnabled', false], ['ForcedLanguages', ['fr']]];
        fs.writeFileSync(path.join(profile, 'Local State'), q({
          local_test_policies_for_next_startup: q(policies.map(([name, value]) =>
            ({ name, value, level: 1, scope: 0, source: 5 }))),
        }), { flag: 'wx' });
      }, async ({ frame, settings }) => {
        const page = settings.page;
        const mCookie = managed.cookie = (await controls(page, 'get_cookie_policy')).third_party_cookies;
        assert.deepEqual(mCookie, { supported: false, reason: 'managed', value: 'block_all' });
        await assertReadOnlyPreference(page, 'third-party-cookies', mCookie);
        const refusesChange = async (op, fields) => {
          const reply = await expectedPost(page, settingsPath, op, () => host(page, settingsPath, { op, ...fields }), 409);
          assert.equal(reply.status, 409);
          assert.equal(reply.body.ok, false);
          assert.equal(reply.body.error, 'managed');
        };
        await refusesChange('set_third_party_cookies', { value: 'allow' });
        await clickRoute(frame, settings, rail('general'), 'general');
        const { spellcheck_enabled: mSpell, preferred_languages: mLangs } = await controls(page, 'get_language_settings');
        Object.assign(managed, { spellcheck: mSpell, languages: mLangs });
        assert.deepEqual(mSpell, { supported: false, reason: 'managed', value: false });
        await assertReadOnlyPreference(page, 'spellcheck', mSpell);
        await refusesChange('set_spellcheck_enabled', { value: true });
        assert.ok(mLangs.value.forced.includes('fr') && mLangs.value.effective.includes('fr'), q(mLangs));
        detail.managedStateObserved = true;
        await assertQuiet(page);
      }).catch(error => failures.push(error));
      if (failures.length) {
        throw new AggregateError(failures, failures.map(error => error.message).join(' / '));
      }
    }, 'Astra E10 §4 #5/#9');
}

async function legacyDebugChecks(context, frame, settings) {
  const conversation = await frame.open('conversation.html');
  const page = settings.page, fixture = conversation.page;
  await activate(frame, settings);
  await visualChecks(context, page, fixture);
  await generalChecks(context, page);
  await activate(frame, settings);
  await appearanceChecks(context, frame, settings);
  await privacyChecks(context, page);
  await downloadChecks(context, page, fixture, frame);
  await checkCase(context, 'agent-fixture', 'echo fixture', 'conversation.html', '격리 런타임 준비',
    '공급자·프로젝트 상태 확인', async detail => {
      detail.model = await until('echo fixture and new agent runtime ready', async () => {
        const state = await ai(fixture);
        return state?.workspace?.ready && state.agent_settings && state.model === 'fixture-echo' && state.model;
      }, 22_000);
    });
  await agentChecks(context, page, fixture);
  await deviceChecks(context, page);
  await workspaceAndChannelChecks(context, frame, settings, conversation);
  await routineChecks(context, frame, settings, conversation);
  await memoryChecks(context, page, fixture);
  await skillsChecks(context, page, fixture);
  await mcpChecks(context, page, fixture);
  await protectedChecks(context, frame, settings);
  await developerChecks(context, page);
}

async function runDebug(context) {
  let frame, settings, exe;
  const available = await checkCase(context, 'debug-start', 'CEF debug QA', '--bundle',
    '격리된 Alloy Window 1에서 Settings 시작', '호스트 창·탭과 CDP 대상을 대조', async detail => {
      const binaries = bundleEvidence(context.bundle, true);
      detail.binaries = binaries;
      exe = binaries['naru-cef.exe'].file;
      context.debug = startApp(context, exe, 'debug', await A.reservePort(), true, true, {
        startUrl: newtabUrl, prepare: profile => preparePrimaryProfile(context, profile),
      });
      ({ frame, settings } = await debugWindow(context, context.debug, detail));
    });
  if (!available) {
    context.report.missing.push('Debug CEF 초기화 이후의 시각·기능 검사가 실행되지 않았습니다.');
    return;
  }

  await legacyDebugChecks(context, frame, settings);
  await checkCase(context, 'e10-real-visit', '실제 방문 기록', liveHistoryUrl, 'Window 1 웹 페이지 방문', '시각을 기록한 뒤 정상 종료', async detail => {
    const web = await frame.create(liveHistoryUrl);
    assert.equal((await frame.snapshot()).active_tab_id, web.id);
    assert.equal(await web.page.evaluate('document.title'), 'Real Alloy visit');
    await until('visit reaches Chromium history', () => settings.page.evaluate(`chrome.history.getVisits({ url: ${q(liveHistoryUrl)} })
      .then(items => items.some(item => Number.isFinite(item.visitTime)))`));
    Object.assign(detail, { hostTabId: web.id, cdpTargetId: web.page.targetId });
  }, 'Astra E10 §4 #1–2');
  await zoomBeforeRestart(context, frame, settings);
  const firstApp = context.debug;
  const stopped = await checkCase(context, 'e11-clean-shutdown', '같은 프로필 재시작', firstApp.profile,
    '정상 종료와 시험 PID 0개', '종료 이후에만 Preferences 및 History 접근', async detail => {
      firstApp.stopDetails = detail;
      await stopApp(firstApp, detail);
    }, 'Astra E11 §A');
  if (!stopped) {
    context.report.missing.push('초기 프로필의 정상 종료를 확인하지 못해 같은 프로필 재시작과 후속 QA가 실행되지 않았습니다.');
    return;
  }
  await checkCase(context, 'e11-disk-appearance', '확대 비율 · 글꼴 크기', 'Default/Preferences',
    '125% 기본 확대, 단일 호스트 예외, 22px', '정상 종료 후 디스크 검사', async detail => {
      Object.assign(detail, persistedAppearance(firstApp.profile));
    }, 'Astra E11 §A');
  await checkCase(context, 'e10-older-visit-fixture', '삭제 기간 밖의 방문 기록', 'Default/History',
    '어제 기록 한 건과 실제 방문 시각', '종료한 격리 프로필에만 쓰기', async detail => {
      context.historySeed = seedOlderHistory(firstApp.profile);
      Object.assign(detail, context.historySeed);
    }, 'Astra E10 §4 #1–2');
  const restarted = await checkCase(context, 'e11-relaunch', 'CEF 재시작', firstApp.profile, '같은 프로필의 Alloy Window 1',
    '새 디버그 포트와 동작 확인', async detail => {
      context.debug = startApp(context, exe, 'debug2', await A.reservePort(), true, true,
        { profile: firstApp.profile, startUrl: newtabUrl, enableFixtureTls: true });
      ({ frame, settings } = await debugWindow(context, context.debug, detail));
      assert.equal(context.debug.profile, firstApp.profile);
      await activate(frame, settings);
    }, 'Astra E11 §A');
  if (!restarted) {
    context.report.missing.push('CEF 프로필 재시작에 실패해 후속 라이브 QA가 실행되지 않았습니다.');
    return;
  }

  await zoomAfterRestart(context, frame, settings);
  await ownershipChecks(context, frame, settings);
  await permissionChecks(context, frame, settings);
  await cookieChecks(context, frame, settings);
  await languageChecks(context, frame, settings);
  await extensionChecks(context, frame, settings);
  await extensionPopupOwnerCloseChecks(context, exe);
  await vaultImportChecks(context, frame, settings);
  await historyChecks(context, frame, settings);
  await newtabNavigationChecks(context, frame, settings);
  await omniboxChecks(context, frame);
  await securityChecks(context, frame, settings);
  await readOnlyPreferenceChecks(context, exe);
}

async function releaseVaultUi(app, steps) {
  const pids = await appProcesses(app);
  check(pids.length, 'Cannot locate isolated Release CEF window owner');
  const script = `
    Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
    Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
using System.Windows;
using System.Windows.Automation;

public static class NaruQaReleaseUia {
  delegate bool EnumWindow(IntPtr hwnd, IntPtr arg);
  [StructLayout(LayoutKind.Sequential)] struct POINT { public int X, Y; }
  [StructLayout(LayoutKind.Sequential)] struct RECT { public int Left, Top, Right, Bottom; }
  [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
  static extern IntPtr OpenDesktop(string name, uint flags, bool inherit, uint access);
  [DllImport("user32.dll")] static extern bool CloseDesktop(IntPtr desk);
  [DllImport("user32.dll", SetLastError = true)] static extern bool SetThreadDesktop(IntPtr desk);
  [DllImport("user32.dll")] static extern bool EnumDesktopWindows(IntPtr desk, EnumWindow callback, IntPtr arg);
  [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr hwnd);
  [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)]
  static extern int GetClassName(IntPtr hwnd, StringBuilder name, int capacity);
  [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr hwnd, out RECT rect);
  [DllImport("user32.dll")] static extern bool SetForegroundWindow(IntPtr hwnd);
  [DllImport("user32.dll")] static extern IntPtr ChildWindowFromPointEx(IntPtr parent, POINT pt, uint flags);
  [DllImport("user32.dll")] static extern bool ScreenToClient(IntPtr hwnd, ref POINT pt);
  [DllImport("user32.dll", ExactSpelling = true, SetLastError = true)]
  static extern bool PostMessageW(IntPtr hwnd, uint message, IntPtr wParam, IntPtr lParam);

  static IntPtr FindBrowserWindow(IntPtr desk, uint[] pids) {
    IntPtr top = IntPtr.Zero;
    long bestArea = 0;
    EnumDesktopWindows(desk, delegate(IntPtr hwnd, IntPtr arg) {
      uint pid;
      GetWindowThreadProcessId(hwnd, out pid);
      if (Array.IndexOf(pids, pid) < 0 || !IsWindowVisible(hwnd)) return true;
      var cls = new StringBuilder(64);
      GetClassName(hwnd, cls, cls.Capacity);
      if (!cls.ToString().StartsWith("Chrome_WidgetWin_", StringComparison.Ordinal)) return true;
      RECT r;
      if (!GetWindowRect(hwnd, out r)) return true;
      long area = (long)(r.Right - r.Left) * (long)(r.Bottom - r.Top);
      if (area > bestArea) { bestArea = area; top = hwnd; }
      return true;
    }, IntPtr.Zero);
    return top;
  }

  static IntPtr DeepChildAtPoint(IntPtr root, int sx, int sy) {
    IntPtr cur = root;
    for (int depth = 0; depth < 10; depth++) {
      var pt = new POINT { X = sx, Y = sy };
      ScreenToClient(cur, ref pt);
      IntPtr next = ChildWindowFromPointEx(cur, pt, 0x0001);
      if (next == IntPtr.Zero || next == cur) break;
      cur = next;
    }
    return cur;
  }

  static AutomationElement WaitElement(AutomationElement root, string id, string name, int timeoutMs) {
    var deadline = Environment.TickCount + timeoutMs;
    Condition cond = !string.IsNullOrEmpty(id)
      ? (Condition)new PropertyCondition(AutomationElement.AutomationIdProperty, id)
      : (Condition)new PropertyCondition(AutomationElement.NameProperty, name);
    while (Environment.TickCount < deadline) {
      var found = root.FindFirst(TreeScope.Descendants, cond);
      if (found != null) {
        object pattern;
        if (found.TryGetCurrentPattern(ScrollItemPattern.Pattern, out pattern)) {
          try { ((ScrollItemPattern)pattern).ScrollIntoView(); } catch {}
        }
        var rect = found.Current.BoundingRectangle;
        if (!rect.IsEmpty && rect.Width > 1 && rect.Height > 1) return found;
      }
      Thread.Sleep(150);
    }
    throw new Exception("Release UIA element not ready: id=" + id + " name=" + name);
  }

  static void ClickElement(IntPtr top, AutomationElement el) {
    object pattern;
    if (el.TryGetCurrentPattern(ExpandCollapsePattern.Pattern, out pattern)) {
      var ec = (ExpandCollapsePattern)pattern;
      if (ec.Current.ExpandCollapseState == ExpandCollapseState.Collapsed) {
        ec.Expand();
        return;
      }
    }
    if (el.TryGetCurrentPattern(InvokePattern.Pattern, out pattern)) {
      try {
        ((InvokePattern)pattern).Invoke();
        return;
      } catch {}
    }
    var r = el.Current.BoundingRectangle;
    int sx = (int)(r.Left + r.Width / 2.0);
    int sy = (int)(r.Top + r.Height / 2.0);
    IntPtr target = DeepChildAtPoint(top, sx, sy);
    var pt = new POINT { X = sx, Y = sy };
    ScreenToClient(target, ref pt);
    IntPtr lParam = new IntPtr(((pt.Y & 0xFFFF) << 16) | (pt.X & 0xFFFF));
    SetForegroundWindow(top);
    PostMessageW(target, 0x0200, IntPtr.Zero, lParam);
    PostMessageW(target, 0x0201, new IntPtr(1), lParam);
    Thread.Sleep(45);
    PostMessageW(target, 0x0202, IntPtr.Zero, lParam);
  }

  public static void Run(string desktop, uint[] pids, string[] actions, string[] ids, string[] names, string[] texts, int[] timeouts) {
    Exception failure = null;
    var worker = new Thread(() => {
      IntPtr desk = OpenDesktop(desktop, 0, false, 0x01FF);
      if (desk == IntPtr.Zero) { failure = new Win32Exception(Marshal.GetLastWin32Error(), "OpenDesktop failed"); return; }
      try {
        if (!SetThreadDesktop(desk)) { failure = new Win32Exception(Marshal.GetLastWin32Error(), "SetThreadDesktop failed"); return; }
        IntPtr top = IntPtr.Zero;
        var winDeadline = Environment.TickCount + 20000;
        while (Environment.TickCount < winDeadline) {
          top = FindBrowserWindow(desk, pids);
          if (top != IntPtr.Zero) break;
          Thread.Sleep(150);
        }
        if (top == IntPtr.Zero) throw new Exception("Release CEF window did not appear");
        var root = AutomationElement.FromHandle(top);
        for (int i = 0; i < actions.Length; i++) {
          string act = actions[i];
          string id = ids[i];
          string name = names[i];
          string text = texts[i];
          int ms = timeouts[i];
          if (act == "click") {
            var el = WaitElement(root, id, name, ms);
            ClickElement(top, el);
            Thread.Sleep(180);
          } else if (act == "ensureOpen") {
            var deadline = Environment.TickCount + ms;
            var toggleDeadline = Environment.TickCount + 2500;
            bool opened = false;
            bool clickedToggle = false;
            Condition idCond = new PropertyCondition(AutomationElement.AutomationIdProperty, id);
            Condition toggleCond = new PropertyCondition(AutomationElement.NameProperty, name);
            while (Environment.TickCount < deadline) {
              var found = root.FindFirst(TreeScope.Descendants, idCond);
              if (found != null) {
                var rect = found.Current.BoundingRectangle;
                if (!rect.IsEmpty && rect.Width > 1 && rect.Height > 1) { opened = true; break; }
              }
              if (!clickedToggle && Environment.TickCount >= toggleDeadline) {
                var toggle = root.FindFirst(TreeScope.Descendants, toggleCond);
                if (toggle != null) {
                  ClickElement(top, toggle);
                  clickedToggle = true;
                }
              }
              Thread.Sleep(150);
            }
            if (!opened) throw new Exception("Timed out waiting for ensureOpen target id=" + id);
            Thread.Sleep(150);
          } else if (act == "type") {
            var el = WaitElement(root, id, name, ms);
            bool typedViaValuePattern = false;
            object vp;
            if (el.TryGetCurrentPattern(ValuePattern.Pattern, out vp)) {
              try {
                try { el.SetFocus(); } catch {}
                ((ValuePattern)vp).SetValue(text);
                typedViaValuePattern = ((ValuePattern)vp).Current.Value == text;
              } catch {}
            }
            if (!typedViaValuePattern) {
              ClickElement(top, el);
              Thread.Sleep(120);
              try { el.SetFocus(); } catch {}
              var r = el.Current.BoundingRectangle;
              IntPtr target = DeepChildAtPoint(top, (int)(r.Left + r.Width / 2.0), (int)(r.Top + r.Height / 2.0));
              foreach (char ch in text) {
                PostMessageW(target, 0x0102, new IntPtr((int)ch), new IntPtr(1));
                Thread.Sleep(12);
              }
              if (el.TryGetCurrentPattern(ValuePattern.Pattern, out vp) && ((ValuePattern)vp).Current.Value != text) {
                ((ValuePattern)vp).SetValue(text);
              }
            }
            Thread.Sleep(120);
          } else if (act == "waitText") {
            var deadline = Environment.TickCount + ms;
            bool ok = false;
            Condition cond = !string.IsNullOrEmpty(id)
              ? (Condition)new PropertyCondition(AutomationElement.AutomationIdProperty, id)
              : (Condition)new PropertyCondition(AutomationElement.NameProperty, name);
            while (Environment.TickCount < deadline) {
              var found = root.FindFirst(TreeScope.Descendants, cond);
              if (found != null) {
                var sb = new StringBuilder();
                if (!string.IsNullOrEmpty(found.Current.Name)) sb.Append(found.Current.Name);
                object valPat;
                if (found.TryGetCurrentPattern(ValuePattern.Pattern, out valPat)) {
                  var v = ((ValuePattern)valPat).Current.Value;
                  if (!string.IsNullOrEmpty(v)) { sb.Append(' '); sb.Append(v); }
                }
                object txtPat;
                if (found.TryGetCurrentPattern(TextPattern.Pattern, out txtPat)) {
                  try { sb.Append(' '); sb.Append(((TextPattern)txtPat).DocumentRange.GetText(-1)); } catch {}
                }
                foreach (AutomationElement child in found.FindAll(TreeScope.Descendants, Condition.TrueCondition)) {
                  if (!string.IsNullOrEmpty(child.Current.Name)) { sb.Append(' '); sb.Append(child.Current.Name); }
                }
                if (sb.ToString().Contains(text)) { ok = true; break; }
              }
              Thread.Sleep(200);
            }
            if (!ok) throw new Exception("Timed out waiting for text '" + text + "' inside id=" + id);
          } else {
            throw new Exception("Unknown UIA action: " + act);
          }
        }
      } catch (Exception ex) {
        failure = ex;
      } finally {
        CloseDesktop(desk);
      }
    });
    worker.SetApartmentState(ApartmentState.STA);
    worker.Start();
    worker.Join();
    if (failure != null) throw failure;
  }
}
'@ -ReferencedAssemblies UIAutomationClient, UIAutomationTypes, WindowsBase
    $steps = ConvertFrom-Json $env:NARU_QA_UIA_STEPS
    $pids = @($env:NARU_QA_PIDS.Split(',') | Where-Object { $_ } | ForEach-Object { [uint32]$_ })
    $actions = @($steps | ForEach-Object { [string]$_.action })
    $ids = @($steps | ForEach-Object { if ($null -ne $_.id) { [string]$_.id } else { '' } })
    $names = @($steps | ForEach-Object { if ($null -ne $_.name) { [string]$_.name } else { '' } })
    $texts = @($steps | ForEach-Object { if ($null -ne $_.text) { [string]$_.text } else { '' } })
    $timeouts = @($steps | ForEach-Object { if ($null -ne $_.timeout) { [int]$_.timeout } else { 15000 } })
    [NaruQaReleaseUia]::Run($env:NARU_QA_DESKTOP, $pids, $actions, $ids, $names, $texts, $timeouts)
  `;
  await powershell(script, {
    ...process.env,
    NARU_QA_DESKTOP: app.desktop,
    NARU_QA_PIDS: pids.join(','),
    NARU_QA_UIA_STEPS: q(steps),
  }, 60_000);
}

async function releaseChecks(context) {
  let release;
  await checkCase(context, 'release-debug-port', '릴리스의 디버그 스위치 차단', '--release-bundle',
    'ignored 로그와 TCP LISTEN 0', '별도 격리 프로필, 정상 창 닫기는 release-cleanup에서 검증', async detail => {
      detail.binaries = bundleEvidence(context.releaseBundle);
      const port = await A.reservePort();
      check(!await isListening(port), 'Release probe port is occupied before launch');
      release = startApp(context, detail.binaries['naru-cef.exe'].file, 'release', port, false);
      Object.assign(detail, { profile: release.profile, port });
      const log = path.join(release.profile, 'naru-host.log');
      const expected = 'ignored --naru-debug-port: debug builds only';
      const listening = [];
      const controller = new AbortController();
      const probe = (async () => {
        while (!controller.signal.aborted) {
          if (await isListening(port)) listening.push(Date.now());
          await delay(75);
        }
      })();
      try {
        await until('Release ignored switch in naru-host.log', () =>
          fs.existsSync(log) && fs.readFileSync(log, 'utf8').includes(expected), 18_000);
        release.observedPids = await until('owned Release PID', async () => {
          const ids = await appProcesses(release);
          return ids.length && ids;
        });
        // Probe across startup, including the window initialization timeout.
        await delay(6200);
        check(!release.exit, 'Release exited before the listening probe completed');
        const { stdout } = await runFile(path.join(system32, 'netstat.exe'), ['-ano', '-p', 'TCP']);
        const listeners = stdout.split(/\r?\n/).filter(line => {
          const [type, local, , state] = line.trim().split(/\s+/);
          return type === 'TCP' && local?.endsWith(':' + port) && state === 'LISTENING';
        });
        detail.listeners = listeners.length;
        check(listeners.length === 0, 'Probe port has a TCP listener');
      } finally {
        controller.abort();
        await probe;
        detail.loopbackConnections = listening.length;
      }
      detail.logMatch = expected;
      check(listening.length === 0, 'Release opened the prohibited debug port');
    }, 'CODE_REVIEW.md §3.1–3.2 · Astra E2');

  await checkCase(context, 'release-cli', 'naru-cli --help', '--release-bundle',
    '릴리스 CLI 실행 코드 0과 도움말', '설정 조회·외부 서비스 호출 없는 명령', async detail => {
      const cli = bundleFile(context.releaseBundle, 'naru-cli.exe');
      const env = release?.env || isolatedEnv(path.join(context.root, 'release-cli-env'), context.proxyPort, false);
      const result = await runFile(cli, ['--help'], { env, cwd: path.dirname(cli) });
      check(result.stdout.includes('naru-cli') && result.stdout.includes('mcp config'), 'Release CLI help is incomplete');
      Object.assign(detail, { path: cli, sha256: hash(cli), exitCode: 0, helpContainsMcpConfig: true });
    }, 'Astra E2 · 릴리스 실행 확인');

  await checkCase(context, 'release-session-restore', '릴리스 세션 저장·재시작 복원', '--release-bundle',
    '격리된 임시 릴리스 프로필에서 열린 탭 URL이 frame-session.json에 저장되고 --url 없이 재시작 시 자동 복원됨',
    '격리 임시 프로필 종료 및 정리', async detail => {
      const exe = bundleFile(context.releaseBundle, 'naru-cef.exe');
      const sessionProfile = path.join(context.root, 'relsess');
      const sessionUrl = 'http://history-qa.example/release-session';
      const sessFile = path.join(sessionProfile, 'naru', 'frame-session.json');
      const reqCount = () => context.localFixtureRequests.filter(u => u === sessionUrl).length;
      const beforeFirst = reqCount();
      const port1 = await A.reservePort();
      const rel1 = startApp(context, exe, 'relsess1', port1, false, false, {
        profile: sessionProfile, startUrl: sessionUrl,
      });
      await until('Release session initial URL hit', () => reqCount() > beforeFirst, 25_000);
      rel1.observedPids = await until('relsess1 PID', async () => {
        const ids = await appProcesses(rel1);
        return ids.length && ids;
      });
      await until('Release frame-session.json records session URL', () => {
        if (!fs.existsSync(sessFile)) return false;
        try {
          const saved = JSON.parse(fs.readFileSync(sessFile, 'utf8'));
          return saved?.tabs?.some(t => t.url === sessionUrl) && saved;
        } catch { return false; }
      }, 20_000);
      await stopApp(rel1, detail.firstRun = {});
      assert.equal(detail.firstRun.remainingPids?.length, 0);

      const savedBeforeRestart = JSON.parse(fs.readFileSync(sessFile, 'utf8'));
      check(savedBeforeRestart?.tabs?.some(t => t.url === sessionUrl),
        'frame-session.json lost releaseSessionUrl after stop: ' + q(savedBeforeRestart));

      const beforeSecond = reqCount();
      const port2 = await A.reservePort();
      const rel2 = startApp(context, exe, 'relsess2', port2, false, false, {
        profile: sessionProfile, startUrl: null,
      });
      rel2.observedPids = await until('relsess2 PID', async () => {
        const ids = await appProcesses(rel2);
        return ids.length && ids;
      });
      await until('Release session URL restored automatically on restart', () => reqCount() > beforeSecond, 25_000);
      detail.restoredRequests = reqCount() - beforeSecond;
      await stopApp(rel2, detail.secondRun = {});
      assert.equal(detail.secondRun.remainingPids?.length, 0);
    }, 'Astra 감사 P1-9');

  await checkCase(context, 'release-vault-backup-roundtrip', '릴리스 금고 암호화 백업·복원 왕복', '--release-bundle',
    '격리된 임시 릴리스 프로필에서 금고 항목 생성·암호화 백업 내보내기·inspect-backup·새 릴리스 프로필 복원 및 vault status 확인',
    '격리 임시 프로필에서만 실행·종료 후 정리', async detail => {
      const exe = bundleFile(context.releaseBundle, 'naru-cef.exe');
      const cli = bundleFile(context.releaseBundle, 'naru-cli.exe');
      const backupFile = path.join(context.root, 'release-qa-vault-backup.naruvault');
      const backupPass = 'qa-release-vault-pass-91';
      const secretName = 'release-qa-secret';

      const port1 = await A.reservePort();
      const relVault1 = startApp(context, exe, 'relvault1', port1, false, false, {
        startUrl: extension + 'vault.html#passwords',
      });
      relVault1.observedPids = await until('relvault1 PID', async () => {
        const ids = await appProcesses(relVault1);
        return ids.length && ids;
      });
      await releaseVaultUi(relVault1, [
        { action: 'ensureOpen', id: 'vault-name', name: '+ 새 항목 추가', timeout: 20_000 },
        { action: 'type', id: 'vault-name', text: secretName },
        { action: 'click', id: 'vault-generate' },
        { action: 'waitText', id: 'vault-items', text: secretName, timeout: 15_000 },
        { action: 'click', name: '백업 · 가져오기' },
        { action: 'click', id: 'vault-export' },
        { action: 'click', id: 'vault-backup-confirm' },
      ]);
      await vaultDialogs(relVault1, [
        { title: '나루 Vault 백업 저장', value: backupFile, edit: -1 },
        { title: '나루 Vault 백업 암호', value: backupPass, edit: 100 },
        { title: '나루 Vault 백업 암호 확인', value: backupPass, edit: 100 },
      ]);
      await releaseVaultUi(relVault1, [
        { action: 'waitText', id: 'vault-status', text: '암호화해 백업했습니다.', timeout: 20_000 },
      ]);
      check(fs.existsSync(backupFile) && fs.statSync(backupFile).size > 0, 'Release Vault backup file not created');
      detail.backupBytes = fs.statSync(backupFile).size;
      await stopApp(relVault1, detail.exportStop = {});
      assert.equal(detail.exportStop.remainingPids?.length, 0);

      const inspectOut = await runFile(cli, ['--json', 'vault', 'inspect-backup', backupFile],
        { env: relVault1.env, cwd: path.dirname(cli) });
      const inspected = JSON.parse(inspectOut.stdout);
      assert.equal(inspected.ok, true, 'inspect-backup failed: ' + inspectOut.stdout);
      detail.inspectVersion = inspected.format_version;

      const port2 = await A.reservePort();
      const relVault2 = startApp(context, exe, 'relvault2', port2, false, false, {
        startUrl: extension + 'vault.html#backup',
      });
      relVault2.observedPids = await until('relvault2 PID', async () => {
        const ids = await appProcesses(relVault2);
        return ids.length && ids;
      });
      await releaseVaultUi(relVault2, [
        { action: 'click', name: '백업 · 가져오기', timeout: 20_000 },
        { action: 'click', id: 'vault-restore' },
        { action: 'click', id: 'vault-backup-confirm' },
      ]);
      await vaultDialogs(relVault2, [
        { title: '나루 Vault 백업 열기', value: backupFile, edit: -1 },
        { title: '나루 Vault 복원 암호', value: backupPass, edit: 100 },
        { title: '나루 Vault 복원 확인', value: '', edit: 0, button: 6 },
      ]);
      await releaseVaultUi(relVault2, [
        { action: 'waitText', id: 'vault-status', text: '복원했습니다.', timeout: 20_000 },
        { action: 'click', name: '비밀번호 · 로그인' },
        { action: 'waitText', id: 'vault-items', text: secretName, timeout: 15_000 },
      ]);
      detail.restoredSecretVisible = true;
      await stopApp(relVault2, detail.restoreStop = {});
      assert.equal(detail.restoreStop.remainingPids?.length, 0);

      const statusOut = await runFile(cli, ['--profile', relVault2.profile, '--json', 'vault', 'status'],
        { env: relVault2.env, cwd: path.dirname(cli) });
      const vaultStatus = JSON.parse(statusOut.stdout);
      assert.equal(vaultStatus.vault_file_present, true, 'Restored profile vault file missing: ' + statusOut.stdout);
      check(vaultStatus.vault_file_bytes > 0, 'Restored vault file is empty: ' + statusOut.stdout);
      detail.restoredVaultBytes = vaultStatus.vault_file_bytes;
    }, 'Astra 감사 P1-9');
}

function mdCell(value) {
  return String(value ?? '—').replaceAll('|', '\\|').replace(/[\r\n]+/g, ' ');
}

function writeArtifact(context, name, content) {
  const directory = name.endsWith('.png') ? context.screenshotDir : context.out;
  const file = path.join(directory, name);
  // Creating exclusively first also rejects a destination link that has no target.
  let fd;
  try {
    fd = fs.openSync(file, 'wx');
  } catch (error) {
    if (error.code !== 'EEXIST') throw error;
    const info = fs.lstatSync(file);
    check(info.isFile() && !info.isSymbolicLink() && info.nlink === 1, 'Unsafe evidence destination: ' + name);
    fd = fs.openSync(file, 'w');
  }
  try { fs.writeFileSync(fd, content); }
  finally { fs.closeSync(fd); }
  return file;
}

function writeEvidence(context) {
  const report = context.report;
  report.finishedAt = new Date().toISOString();
  report.status = report.checks.length && report.checks.every(item => item.status === 'passed') &&
    report.missing.length === 0 ? 'passed' : 'failed';
  const content = [
    '# Astra E10/E11 및 Wave 4B 설정 실창 QA',
    '',
    `판정 **${report.status}** · 오류 ${report.errors.length}건 · 스크린샷 ${report.screenshots.length}장`,
    '',
    `시험 프로필 \`${report.profileRoot || '미생성'}\``,
    '',
    '## 시나리오별 검증 결과',
    '',
    '| 행 ID | 원본 근거 | 제품 문구 | 실행 경로 | 저장 또는 동작 | 실창 증거 | 실패·복구 시험 | 판정 |',
    '|---|---|---|---|---|---|---|---|',
    ...report.checks.map(item => {
      const evidence = item.detail.screenshot
        ? `[${path.basename(item.detail.screenshot)}](${path.relative(context.out, item.detail.screenshot).split(path.sep)
          .map(encodeURIComponent).join('/')})`
        : Object.keys(item.detail).length ? `JSON의 \`${item.id}\` 상세` : '—';
      return '| ' + [item.id, item.basis, item.wording, item.route, item.effect, evidence, item.recovery,
        item.status === 'passed' ? '통과' : '실패 · ' + item.reason].map(mdCell).join(' | ') + ' |';
    }),
    '',
    '## 실행 범위',
    '',
    ...report.scopeNotes.map(note => '- ' + note),
    ...report.missing.map(note => '- 미실행 · ' + note),
    '',
  ].join('\n');
  writeArtifact(context, 'report.json', q(report, null, 2) + '\n');
  writeArtifact(context, 'qa-summary.md', content);
  return report.status === 'passed' ? 0 : 1;
}

async function main(args) {
  if (args.length === 1 && args[0] === '--help') { console.log(help); return 0; }
  const opts = options(args);
  const context = {
    bundle: opts.bundle, releaseBundle: opts['release-bundle'], out: opts.out,
    apps: [], clients: [], handoffRequests: 0, proxyRequests: 0, proxyEvents: [],
    tlsRequests: [], localFixtureRequests: [],
    report: {
      startedAt: new Date().toISOString(), phase: 'W-E10-LIVE-QA / Wave 4B', checks: [], errors: [], screenshots: [], missing: [],
      scopeNotes: [
        'B1–B3와 판결 #6·#8의 지정 시나리오를 150% CDP 뷰포트에서 검증합니다. 사진은 문서의 설정 레일을 포함합니다. E2의 OS 창 프레임·100%/125% DPI 증거는 별도 실창 검수 대상입니다.',
        'AB-2는 실제 프레임에서 대상 설정 탭을 열고 호스트 창·탭 ID를 대조한 뒤 세션 초안을 공급합니다.',
        '권한과 쿠키 픽스처는 루프백 HTTPS를 사용합니다. 디버그 세션 한 곳에만 테스트 인증서 공개키 핀을 전달합니다.',
        '닫힌 호출자는 렌더러와 함께 요청이 취소되므로 HTTP 상태 대신 취소와 부작용 0건을 기록합니다. 관리 정책은 호스트가 제공하는 경우 검증합니다.',
        'E2의 전체 표에는 금고 잠금·백업 왕복, 모델과 열린 대화 분리, 채널 승인·전송, 보관 페이지네이션, Release 세션 복원 등 추가 실창 시나리오가 남아 있습니다.',
      ],
    },
  };
  check(process.platform === 'win32', 'The Naru CEF bundle QA runner requires Windows');
  for (const loc of [context.out, context.bundle, context.releaseBundle]) outsidePersistentProfiles(loc);
  let outParent = context.out;
  while (!fs.existsSync(outParent) && path.dirname(outParent) !== outParent) outParent = path.dirname(outParent);
  outsidePersistentProfiles(fs.realpathSync(outParent));
  fs.mkdirSync(context.out, { recursive: true });
  context.out = fs.realpathSync(context.out);
  outsidePersistentProfiles(context.out);
  const screenshotDir = path.join(context.out, 'screenshots');
  fs.mkdirSync(screenshotDir, { recursive: true });
  context.screenshotDir = fs.realpathSync(screenshotDir);
  assert.equal(path.relative(context.out, context.screenshotDir), 'screenshots', 'Screenshot folder escapes output');
  let block, fixture, secureFixture, locksBefore;
  const proxySockets = new Set();
  try {
    locksBefore = lockHashes();
    context.temp = fs.realpathSync(process.env.LOCALAPPDATA ? path.join(process.env.LOCALAPPDATA, 'Temp') : require('node:os').tmpdir());
    outsidePersistentProfiles(context.temp);
    context.root = fs.mkdtempSync(path.join(context.temp, 'naru-settings-qa-' + Date.now() + '-'));
    context.report.profileRoot = context.root;
    const recordProxyArrival = (kind, req, status = 502) => {
      context.proxyEvents.push({ seq: ++context.proxyRequests, kind, method: req.method,
        url: req.url, host: req.headers.host ?? null, status, blocked: status === 502, ts: Date.now() });
    };
    secureFixture = https.createServer(fixtureTls, (req, res) => serveTlsFixture(context, req, res));
    secureFixture.on('clientError', (_err, socket) => socket.destroy());
    const tlsPort = await listen(secureFixture);
    block = http.createServer((req, res) => {
      const url = URL.canParse(req.url) ? new URL(req.url) : null;
      if (req.method === 'GET' && url?.protocol === 'http:' && webHosts.has(url.host) && !url.username && !url.password) {
        recordProxyArrival('HTTP', req, 200);
        context.localFixtureRequests.push(url.href);
        if (url.pathname === '/cache-probe') {
          return res.writeHead(200, { 'Content-Type': 'text/plain', 'Cache-Control': 'public, max-age=3600' })
            .end('Cached QA body');
        }
        const title = url.href === liveHistoryUrl ? 'Real Alloy visit' : 'Unstyled QA tab';
        return res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-store' })
          .end(html('<title>' + title + '</title><p id="plain">Unstyled QA document</p>'));
      }
      recordProxyArrival('HTTP', req);
      res.writeHead(502).end('QA proxy: outbound network disabled');
    });
    block.on('clientError', (_err, socket) => socket.destroy());
    block.on('connect', (req, socket, head) => {
      if (req.url?.endsWith(':443') && tlsHosts.has(req.url.slice(0, -4))) {
        recordProxyArrival('CONNECT', req, 200);
        const upstream = net.connect(tlsPort, '127.0.0.1');
        for (const socketToTrack of [socket, upstream]) {
          proxySockets.add(socketToTrack);
          socketToTrack.once('close', () => proxySockets.delete(socketToTrack));
        }
        upstream.once('connect', () => {
          socket.write('HTTP/1.1 200 Connection Established\r\n\r\n');
          if (head.length) upstream.write(head);
          socket.pipe(upstream).pipe(socket);
        });
        upstream.on('error', () => socket.destroy());
        socket.on('error', () => upstream.destroy());
        upstream.on('close', () => socket.destroy());
        socket.on('close', () => upstream.destroy());
        return;
      }
      recordProxyArrival('CONNECT', req);
      socket.on('error', () => {});
      socket.end('HTTP/1.1 502 Blocked\r\nConnection: close\r\n\r\n');
    });
    context.proxyPort = await listen(block);
    fixture = http.createServer((req, res) => {
      if (req.url === '/download-handoff') context.handoffRequests++;
      if (req.url === '/lang-probe') {
        return res.writeHead(200, { 'Content-Type': 'text/plain; charset=utf-8', 'Cache-Control': 'no-store' })
          .end(req.headers['accept-language'] || '');
      }
      if (req.url === '/spell-probe') {
        return res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-store' })
          .end(html(`<style>::spelling-error {
            background-color: #ff0000 !important; color: #ff0000 !important; text-decoration: none !important;
          }</style><body style="background:#fff;margin:20px;">
          <div id="ed" contenteditable="true" lang="en-US" spellcheck="true"
            style="width:420px;height:120px;font-size:32px;color:#000;background:#fff;border:1px solid #000;"></div></body>`));
      }
      if (req.url === '/reports/Q4%20plan') {
        return res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' })
          .end(html('<title>Local Q4 Report</title><p id="review">Q4 plan direct</p>'));
      }
      if (req.url === '/local-html-200/v1/models') {
        return res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-store' })
          .end('<!doctype html><html><body>Not an API</body></html>');
      }
      if (req.url === '/local-no-data/v1/models') {
        return res.writeHead(200, { 'Content-Type': 'application/json', 'Cache-Control': 'no-store' })
          .end(q({ object: 'list', items: [] }));
      }
      if (req.url === '/local-empty-data/v1/models') {
        return res.writeHead(200, { 'Content-Type': 'application/json', 'Cache-Control': 'no-store' })
          .end(q({ object: 'list', data: [] }));
      }
      if (req.url === '/local-ok/v1/models') {
        return res.writeHead(200, { 'Content-Type': 'application/json', 'Cache-Control': 'no-store' })
          .end(q({ object: 'list', data: [{ id: 'qa-discovered-model' }] }));
      }
      res.writeHead(200, { 'Content-Type': 'text/plain; charset=utf-8' }).end('Wave 4B loopback fixture');
    });
    fixture.on('clientError', (_err, socket) => socket.destroy());
    context.fixtureOrigin = 'http://127.0.0.1:' + await listen(fixture);
    try { await runDebug(context); }
    catch (error) {
      await checkCase(context, 'debug-unexpected', 'CEF QA 실행', '--bundle', '시나리오 진행',
        '예기치 않은 실행 오류', async () => { throw error; });
    }
    await releaseChecks(context);
  } catch (error) {
    await checkCase(context, 'startup', '시험 격리', '별도 시험 작업 디렉터리', '격리 런타임 준비',
      '초기화 실패', async () => { throw error; });
  } finally {
    try {
      for (const client of context.clients) client.close();
      let processesGone = true;
      for (const app of context.apps.slice().reverse()) {
        if (app.stopDetails && app.exit && app.stopDetails.remainingPids?.length === 0) {
          processesGone &&= Boolean(app.exit && app.stopDetails.remainingPids?.length === 0);
        } else {
          await checkCase(context, app.name + '-cleanup', 'CEF 정상 종료', app.profile,
            '정상 종료 코드와 tasklist 잔존 테스트 PID 0', '실패 시 격리 폴더 보존', async detail => {
              try { await cleanupApp(app, detail); }
              finally { processesGone &&= Boolean(app.exit && detail.remainingPids?.length === 0); }
            });
        }
        if (!app.exit) {
          // A failed close must not keep the report writer alive. Leave the exact profile and PID in evidence.
          app.child.stderr.destroy();
          app.child.unref();
        }
      }
      await checkCase(context, 'profile-cleanup', '임시 프로필 및 fixture', context.root || '별도 시험 작업 디렉터리',
        opts.keep ? '--keep으로 보존' : '시험 루트 제거', '경로·reparse point·프로세스 확인', async detail => {
          detail.profileRoot = context.root;
          detail.kept = opts.keep;
          if (!context.root) return;
          check(processesGone, 'Isolated CEF may still be using the temporary directories');
          if (!opts.keep) await removeProfile(context);
          detail.removed = !fs.existsSync(context.root);
        });
      for (const socket of proxySockets) socket.destroy();
      const closed = await Promise.allSettled([closeServer(block), closeServer(fixture), closeServer(secureFixture)]);
      for (const result of closed) if (result.status === 'rejected') context.report.missing.push(result.reason.message);
    } finally {
      await checkCase(context, 'locked-inputs', '잠금 파일 7종', '저장소 루트',
        '시작·종료 SHA-256 일치', '잠금 파일 변경 검출', async detail => {
          detail.before = locksBefore;
          detail.after = lockHashes();
          assert.deepEqual(detail.before, detail.after, 'Locked files changed during QA');
        });
      await checkCase(context, 'console-errors', 'CEF 콘솔 및 문서 오류', '관측한 CDP 대상',
        '콘솔·예외·페이지 로그 오류 0', '개별 오류 JSON에 기록', async detail => {
          const deliberate = new Set(context.clients.flatMap(client => (client.requests || [])
            .filter(event => event.expectedConflict && event.status === 409 ||
              event.expectedRejection && [400, 403, 409].includes(event.status))
            .map(event => q([event.targetId, event.id]))));
          const expected = error => error.method === 'Log.entryAdded' && error.source === 'network' &&
            deliberate.has(q([error.targetId, error.requestId]));
          context.report.expectedNetworkErrors = context.report.errors.filter(expected);
          context.report.errors = context.report.errors.filter(error => !expected(error));
          detail.count = context.report.errors.length;
          detail.expectedRejectionLogs = context.report.expectedNetworkErrors.length;
          check(detail.count === 0, detail.count + ' console/page errors');
        });
      context.exitCode = writeEvidence(context);
    }
  }
  return context.exitCode;
}

// Reuse the same checks for focused navigation runs without starting the full fixture suite.
module.exports = { metrics, measure, layoutFailures };

if (require.main === module) {
  main(process.argv.slice(2)).then(code => { process.exitCode = code; }, error => {
    console.error('FAIL ' + error.message);
    process.exitCode = 1;
  });
}
