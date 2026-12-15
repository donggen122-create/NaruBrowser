'use strict';
// Actual OS shortcut QA. Run sequentially, with permission to use the real mouse
// and keyboard: node tests/native-shortcuts.cjs --run
// CDP observes UI and performs setup clicks only. Shortcut keys always use the
// installed agent-desktop CLI; no CDP key events or synthetic IPC are used.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const http = require('node:http');
const net = require('node:net');
const { spawn } = require('node:child_process');
const { Cdp } = require('./native-smoke.cjs');
const project = path.resolve(__dirname, '..');
const agentExecutable = process.env.AGENT_DESKTOP_BIN || path.join(process.env.APPDATA || '', 'npm', 'node_modules', 'agent-desktop', 'bin', 'agent-desktop-win32-x64.exe');
const delay = ms => new Promise(resolve => setTimeout(resolve, ms));

// This helper mutates only the process/window identified by our spawned PID,
// exact executable, creation time, and HWND. It never changes system settings.
const nativeScript = String.raw`
$ErrorActionPreference='Stop'
$ProgressPreference='SilentlyContinue'
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class ShortcutNative {
 [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
 [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X,Y; public POINT(int x,int y){X=x;Y=y;} }
 [StructLayout(LayoutKind.Sequential)] public struct GUITHREADINFO {
  public uint Size, Flags;
  public IntPtr Active, Focus, Capture, MenuOwner, MoveSize, Caret;
  public RECT CaretRect;
 }
 [DllImport("user32.dll")] public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);
 [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h,out RECT r);
 [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h,out RECT r);
 [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h,ref POINT p);
 [DllImport("user32.dll")] public static extern IntPtr WindowFromPoint(POINT p);
 [DllImport("user32.dll")] public static extern IntPtr GetAncestor(IntPtr h,uint flags);
 [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h,out uint pid);
 [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
 [DllImport("user32.dll")] public static extern bool GetGUIThreadInfo(uint thread,ref GUITHREADINFO info);
 [DllImport("user32.dll")] public static extern bool IsWindow(IntPtr h);
 [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr h);
 [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h,IntPtr after,int x,int y,int cx,int cy,uint flags);
 [DllImport("user32.dll")] public static extern IntPtr MonitorFromPoint(POINT p,uint flags);
 [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr h);
 [DllImport("user32.dll")] private static extern int GetWindowLongW(IntPtr h,int index);
 public static bool IsTopmost(IntPtr h){return h!=IntPtr.Zero && (GetWindowLongW(h,-20)&0x8)!=0;}
}
'@
$dpiContextApplied=[ShortcutNative]::SetThreadDpiAwarenessContext([IntPtr]::new(-4)) -ne [IntPtr]::Zero
$ownedPid=[int]$env:NARU_SHORTCUT_PID
$p=Get-Process -Id $ownedPid -ErrorAction SilentlyContinue
if(!$p){throw 'Owned app process is absent'}
if($p.Path -ine $env:NARU_SHORTCUT_EXE){throw 'Owned executable path changed'}
$ticks=$p.StartTime.ToUniversalTime().Ticks.ToString()
if($env:NARU_SHORTCUT_TICKS -and $ticks -ne $env:NARU_SHORTCUT_TICKS){throw 'Owned process creation time changed'}
$p.Refresh(); $hwnd=$p.MainWindowHandle
if($hwnd -eq [IntPtr]::Zero -or ![ShortcutNative]::IsWindow($hwnd)){throw 'Owned main window is not ready'}
if($env:NARU_SHORTCUT_HWND -and $hwnd.ToInt64().ToString() -ne $env:NARU_SHORTCUT_HWND){throw 'Owned HWND changed'}
$owner=[uint32]0; $null=[ShortcutNative]::GetWindowThreadProcessId($hwnd,[ref]$owner)
if($owner -ne $ownedPid){throw 'Owned HWND has another owner'}
$mode=$env:NARU_SHORTCUT_MODE
if($mode -eq 'close'){
 if(!$p.CloseMainWindow()){throw 'Owned CloseMainWindow returned false'}
 [pscustomobject]@{pid=$ownedPid;hwnd=$hwnd.ToInt64().ToString();accepted=$true}|ConvertTo-Json -Compress
 exit 0
}
if([ShortcutNative]::IsIconic($hwnd)){throw 'Owned app is minimized; no input was sent'}
if($mode -in @('raise','raise-topmost','restore-z-order')){
 # Change only the verified QA window's z-order. Activation is left to
 # a real click. SWP_NOOWNERZORDER also keeps any owner window in place.
 $insertAfter=switch($mode){'raise'{0};'raise-topmost'{-1};'restore-z-order'{-2}}
 if(![ShortcutNative]::SetWindowPos($hwnd,[IntPtr]::new($insertAfter),0,0,0,0,0x213)){throw "Owned SetWindowPos failed ($mode)"}
}
$rect=New-Object ShortcutNative+RECT; $client=New-Object ShortcutNative+RECT
if(![ShortcutNative]::GetWindowRect($hwnd,[ref]$rect)){throw 'GetWindowRect failed'}
if(![ShortcutNative]::GetClientRect($hwnd,[ref]$client)){throw 'GetClientRect failed'}
$origin=[ShortcutNative+POINT]::new(0,0)
if(![ShortcutNative]::ClientToScreen($hwnd,[ref]$origin)){throw 'ClientToScreen failed'}
$fg=[ShortcutNative]::GetForegroundWindow(); $fgPid=[uint32]0
$null=[ShortcutNative]::GetWindowThreadProcessId($fg,[ref]$fgPid)
$keyboardFocus=$null
if($mode -in @('key-before','key-after')){
 $gui=New-Object ShortcutNative+GUITHREADINFO
 $gui.Size=[uint32][Runtime.InteropServices.Marshal]::SizeOf($gui)
 $read=[ShortcutNative]::GetGUIThreadInfo(0,[ref]$gui)
 $focus=$gui.Focus; $focusRoot=[IntPtr]::Zero; $focusPid=[uint32]0
 if($read -and $focus -ne [IntPtr]::Zero){
  $focusRoot=[ShortcutNative]::GetAncestor($focus,2)
  $null=[ShortcutNative]::GetWindowThreadProcessId($focus,[ref]$focusPid)
 }
 $keyboardFocus=[pscustomobject]@{read=$read;hwnd=$focus.ToInt64().ToString();rootHwnd=$focusRoot.ToInt64().ToString();pid=$focusPid}
}
$ownedTopmost=[ShortcutNative]::IsTopmost($hwnd)
$foregroundTopmost=[ShortcutNative]::IsTopmost($fg)
$caption=$origin.Y-$rect.Top
$point=$null
$probes=@()
$coordinates=@()
if($mode -in @('raise','raise-topmost') -and $caption -ge 8){
 $width=$rect.Right-$rect.Left
 $y=$rect.Top+[Math]::Max(4,[int]($caption/2))
 foreach($x in @(($rect.Left+[Math]::Min(120,[int]($width/3))),($rect.Left+[int]($width/3)),($rect.Left+[int]($width/2))) | Select-Object -Unique){
  $coordinates+=[ShortcutNative+POINT]::new($x,$y)
 }
}elseif($mode -eq 'point'){
 $coordinates+=[ShortcutNative+POINT]::new([int]$env:NARU_SHORTCUT_X,[int]$env:NARU_SHORTCUT_Y)
}
foreach($candidate in $coordinates){
 $inWindow=$candidate.X -gt $rect.Left -and $candidate.X -lt $rect.Right -and $candidate.Y -gt $rect.Top -and $candidate.Y -lt $rect.Bottom
 $onMonitor=[ShortcutNative]::MonitorFromPoint($candidate,0) -ne [IntPtr]::Zero
 $hit=[IntPtr]::Zero; $root=[IntPtr]::Zero; $hitOwner=[uint32]0
 if($inWindow -and $onMonitor){
  $hit=[ShortcutNative]::WindowFromPoint($candidate)
  $root=[ShortcutNative]::GetAncestor($hit,2)
  $null=[ShortcutNative]::GetWindowThreadProcessId($root,[ref]$hitOwner)
 }
 $isOwned=$root -eq $hwnd -and $hitOwner -eq $ownedPid
 $probe=[pscustomobject]@{x=$candidate.X;y=$candidate.Y;inWindow=$inWindow;onMonitor=$onMonitor;hitHwnd=$hit.ToInt64().ToString();rootHwnd=$root.ToInt64().ToString();ownerPid=$hitOwner;rootTopmost=[ShortcutNative]::IsTopmost($root);isOwned=$isOwned}
 $probes+=$probe
 if(!$point -and $isOwned){$point=$probe}
}
[pscustomobject]@{mode=$mode;pid=$ownedPid;hwnd=$hwnd.ToInt64().ToString();ticks=$ticks;foregroundPid=$fgPid;foregroundHwnd=$fg.ToInt64().ToString();keyboardFocus=$keyboardFocus;foregroundTopmost=$foregroundTopmost;ownedTopmost=$ownedTopmost;dpiContextApplied=$dpiContextApplied;dpi=[ShortcutNative]::GetDpiForWindow($hwnd);captionHeight=$caption;rect=$rect;client=[pscustomobject]@{x=$origin.X;y=$origin.Y;width=$client.Right;height=$client.Bottom};point=$point;probes=$probes}|ConvertTo-Json -Depth 5 -Compress
`;

async function reservePorts() {
  for (let attempt = 0; attempt < 40; attempt++) {
    const base = 20000 + Math.floor(Math.random() * 30000), servers = [];
    try {
      for (const port of [base, base + 1]) {
        const server = net.createServer(); servers.push(server);
        await new Promise((resolve, reject) => { server.once('error', reject); server.listen(port, '127.0.0.1', resolve); });
      }
      return [base, base + 1];
    } catch { /* Try another free pair; never adopt an existing endpoint. */ }
    finally { await Promise.all(servers.map(server => new Promise(resolve => server.close(() => resolve())))); }
  }
  throw new Error('No free loopback CDP port pair');
}

async function targets(port) {
  try {
    const response = await fetch(`http://127.0.0.1:${port}/json/list`, { signal: AbortSignal.timeout(1000) });
    if (!response.ok) return [];
    const value = await response.json();
    return Array.isArray(value) ? value.filter(item => item.type === 'page' && item.webSocketDebuggerUrl) : [];
  } catch { return []; }
}

function fixtureServer(onRequest) {
  return http.createServer((request, response) => {
    let pathname;
    try { pathname = new URL(request.url, 'http://127.0.0.1').pathname; }
    catch { response.writeHead(400).end(); return; }
    if (!['GET', 'HEAD'].includes(request.method) || !['/page-a.html', '/page-b.html'].includes(pathname)) {
      response.writeHead(404).end(); return;
    }
    onRequest({ at: new Date().toISOString(), method: request.method, pathname, url: request.url });
    const label = pathname === '/page-a.html' ? 'A' : 'B';
    const next = label === 'A' ? 'b' : 'a';
    const body = `<!doctype html><html><head><meta charset="utf-8"><title>Naru Native Keys ${label}</title><style>body{font:18px system-ui;padding:40px}button,a{display:block;margin:20px 0;padding:16px}</style></head><body><h1>Naru native shortcut fixture ${label}</h1><button id="native-focus" type="button">Harmless keyboard focus target ${label}</button><a id="next-page" href="/page-${next}.html">Open page ${next.toUpperCase()}</a><output id="focus-result"></output><script>document.getElementById('native-focus').addEventListener('click',()=>{document.getElementById('focus-result').textContent='fixture focus clicked';});</script></body></html>`;
    response.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-store', 'X-Content-Type-Options': 'nosniff' });
    response.end(request.method === 'HEAD' ? undefined : body);
  });
}

async function main() {
  const args = process.argv.slice(2);
  if (!args.includes('--run')) {
    console.log('Runs actual mouse/keyboard input in a new isolated debug profile. Use: node tests/native-shortcuts.cjs --run [--app PATH] [--timeout-ms 30000]');
    if (args.length) process.exitCode = 1;
    return;
  }
  assert.equal(process.platform, 'win32', 'Windows is required');
  assert(Number(process.versions.node.split('.')[0]) >= 24 && typeof WebSocket === 'function', 'Node.js 24+ is required');
  let app = path.join(project, 'target', 'debug', 'naru-browser.exe'), timeout = 30000;
  for (let i = 0; i < args.length; i++) {
    if (args[i] === '--run') continue;
    if (args[i] === '--app' && args[i + 1]) app = path.resolve(args[++i]);
    else if (args[i] === '--timeout-ms' && args[i + 1]) timeout = Number(args[++i]);
    else throw new Error(`Unknown/incomplete argument: ${args[i]}`);
  }
  app = fs.realpathSync(app);
  assert.equal(path.basename(path.dirname(app)).toLowerCase(), 'debug', 'A debug executable is required');
  assert.equal(path.basename(app).toLowerCase(), 'naru-browser.exe');
  assert(fs.statSync(app).isFile() && fs.statSync(agentExecutable).isFile(), 'Executable is missing');
  assert(Number.isInteger(timeout) && timeout >= 5000 && timeout <= 120000, 'timeout-ms must be 5000..120000');
  fs.mkdirSync(path.join(project, 'artifacts'), { recursive: true });
  const artifacts = fs.mkdtempSync(path.join(project, 'artifacts', 'native-shortcuts-'));
  const profile = path.join(artifacts, 'profile'); fs.mkdirSync(profile);
  const agentHome = process.env.AGENT_DESKTOP_HOME || path.join(project, '.tools', 'agent-desktop-shortcuts'); fs.mkdirSync(agentHome, { recursive: true });
  const report = { started: new Date().toISOString(), app, profile, artifacts, agentExecutable, agentHome, checks: [], commands: [], requests: [], nativeKeys: [], passed: false, limitations: ['Requires exclusive desktop interaction while running. Coordinates are verified immediately before a click; desktop changes by another user/process can still race that verification. No CDP keyboard substitute is used.'] };
  const log = (message, error = false) => {
    const line = `${new Date().toISOString()} ${message}`;
    (error ? console.error : console.log)(line);
    fs.appendFileSync(path.join(artifacts, error ? 'runner.stderr.log' : 'runner.stdout.log'), line + '\n');
  };
  fs.writeFileSync(path.join(artifacts, 'runner.stdout.log'), ''); fs.writeFileSync(path.join(artifacts, 'runner.stderr.log'), '');
  const processes = [], connections = new Set();
  let appProcess, shell, ports, identity, cancelled = false, closing = false, restoreTopmost = false;
  let serial = 0;
  const server = fixtureServer(event => { report.requests.push(event); fs.appendFileSync(path.join(artifacts, 'requests.jsonl'), JSON.stringify(event) + '\n'); });
  const interrupt = () => { cancelled = true; log('Interrupt requested; closing only the owned app and fixture server', true); };
  process.once('SIGINT', interrupt); process.once('SIGTERM', interrupt);
  function check() {
    if (cancelled) throw Object.assign(new Error('Native shortcuts interrupted'), { fatal: true });
    if (appProcess && appProcess.result) throw Object.assign(new Error('Owned app exited before shortcut QA completed'), { fatal: true });
  }
  async function until(label, predicate, limit = timeout) {
    const deadline = Date.now() + limit; let last;
    while (Date.now() < deadline) {
      check();
      try { const value = await predicate(); if (value) return value; }
      catch (error) { if (error.fatal) throw error; last = error; }
      await delay(100);
    }
    throw new Error(`${label}: timeout after ${limit}ms${last ? `; ${last.message}` : ''}`);
  }
  function launch(executable, argv, name, env = process.env) {
    const prefix = `${String(++serial).padStart(3, '0')}-${name}`;
    const stdout = path.join(artifacts, prefix + '.stdout.log'), stderr = path.join(artifacts, prefix + '.stderr.log');
    const out = fs.openSync(stdout, 'wx'), err = fs.openSync(stderr, 'wx'); let child;
    try { child = spawn(executable, argv, { cwd: project, env, windowsHide: true, stdio: ['ignore', out, err] }); }
    finally { fs.closeSync(out); fs.closeSync(err); }
    const entry = { name, pid: child.pid ?? null, executable, argv: executable === 'powershell.exe' ? ['-EncodedCommand', '(fixed owned-window helper)'] : argv, stdout, stderr };
    const record = { child, entry, result: null }; processes.push(record); report.commands.push(entry);
    child.once('exit', (code, signal) => { record.result = { code, signal }; Object.assign(entry, { exitCode: code, signal }); });
    child.once('error', error => { record.result = { error: error.message }; entry.spawnError = error.message; });
    return record;
  }
  async function waitExit(record, limit = timeout, cleanup = false) {
    const deadline = Date.now() + limit;
    while (!record.result && Date.now() < deadline) { if (!cleanup && cancelled) throw new Error('Interrupted'); await delay(50); }
    if (!record.result) { record.child.unref(); throw new Error(`${record.entry.name} timed out; owned pid=${record.child.pid} preserved`); }
    if (record.result.error) throw new Error(record.result.error);
    return record.result;
  }
  async function command(executable, argv, name, env, cleanup = false, allowFailure = false) {
    const record = launch(executable, argv, name, env);
    const result = await waitExit(record, timeout + 5000, cleanup);
    const output = fs.readFileSync(record.entry.stdout, 'utf8').replace(/^\uFEFF/, '').trim();
    assert.equal(result.signal, null, `${name} ended by signal`);
    if (!allowFailure) assert.equal(result.code, 0, `${name} failed: ${fs.readFileSync(record.entry.stderr, 'utf8').slice(-4000)}; stdout=${record.entry.stdout}`);
    return { output, entry: record.entry, result };
  }
  async function agent(argv, name) {
    const result = await command(agentExecutable, argv, name, { ...process.env, AGENT_DESKTOP_HOME: agentHome }, false, true);
    let envelope;
    try { envelope = JSON.parse(result.output); } catch { throw new Error(`${name}: CLI did not emit a JSON envelope; see ${result.entry.stdout}`); }
    result.entry.cliOk = envelope.ok;
    result.entry.cliError = envelope.error;
    result.entry.disposition = envelope.data?.disposition ?? envelope.error?.disposition;
    assert.equal(envelope.ok, true, `${name}: ${JSON.stringify(envelope.error)}; no automatic retry/substitute is allowed`);
    assert.equal(result.result.code, 0, `${name}: CLI returned a nonzero exit code`);
    if (argv[0] === 'press' || argv[0] === 'mouse-click') {
      assert.match(result.entry.disposition?.delivery || '', /^delivered_(?:unverified|verified)$/, `${name}: CLI did not report physical action delivery`);
    }
    return { ...result, envelope };
  }
  async function native(mode, point, cleanup = false) {
    const result = await command('powershell.exe', ['-NoProfile', '-NonInteractive', '-EncodedCommand', Buffer.from(nativeScript, 'utf16le').toString('base64')], `native-${mode}`, {
      ...process.env, NARU_SHORTCUT_PID: String(appProcess.child.pid), NARU_SHORTCUT_EXE: app,
      NARU_SHORTCUT_TICKS: identity?.ticks || '', NARU_SHORTCUT_HWND: identity?.hwnd || '',
      NARU_SHORTCUT_MODE: mode, NARU_SHORTCUT_X: String(point?.x ?? ''), NARU_SHORTCUT_Y: String(point?.y ?? '')
    }, cleanup);
    const value = JSON.parse(result.output);
    assert.equal(value.pid, appProcess.child.pid);
    if (mode !== 'observe' && mode !== 'close') (report.windowChecks ||= []).push(value);
    return value;
  }
  async function attach(target) { const connection = await Cdp.connect(target, ports); connections.add(connection); return connection; }
  async function page(url) {
    return until(`content page ${url}`, async () => {
      const target = (await targets(ports[1])).find(item => item.url === url);
      if (!target) return false;
      const connection = await attach(target);
      try { if (await connection.evaluate(`location.href === ${JSON.stringify(url)} && document.readyState === 'complete' && !!document.getElementById('native-focus')`)) return connection; }
      catch { /* New document is still loading. */ }
      connection.close(); connections.delete(connection); return false;
    });
  }
  async function state() {
    return shell.evaluate(`({address:document.getElementById('address').value,focused:document.activeElement?.id,hasFocus:document.hasFocus(),selectionStart:document.getElementById('address').selectionStart,selectionEnd:document.getElementById('address').selectionEnd,count:document.querySelectorAll('#tabs .tab-row').length,bookmarks:document.querySelectorAll('#bookmarks .bookmark-item').length,bookmarked:document.getElementById('bookmark').getAttribute('aria-pressed')==='true',canBack:!document.getElementById('back').disabled,canForward:!document.getElementById('forward').disabled,loading:document.querySelector('.toolbar').getAttribute('data-loading')})`);
  }
  async function waitAddress(url) { return until(`shell URL ${url}`, async () => { const value = await state(); return value.address === url && value; }); }
  async function navigate(url) {
    // Setup-only form edit and a real form-button mouse event. No keyboard
    // shortcut, fake IPC message or direct host command is injected through CDP.
    assert(await shell.evaluate(`(() => {const e=document.getElementById('address');if(!e||e.disabled)return false;e.focus();e.value=${JSON.stringify(url)};e.dispatchEvent(new Event('input',{bubbles:true}));return true;})()`));
    await shell.click('#go'); await waitAddress(url); return page(url);
  }
  async function clickOwnedPoint(point, name) {
    const verified = await native('point', point);
    assert(verified.point, `Click hit test failed: ${JSON.stringify(verified)}`);
    assert.equal(verified.point.ownerPid, appProcess.child.pid);
    assert.equal(verified.point.rootHwnd, identity.hwnd);
    const result = await agent(['mouse-click', `--xy=${verified.point.x},${verified.point.y}`, '--headed'], name);
    const foreground = await native('observe');
    assert(ownsForeground(foreground), 'Owned HWND/PID did not become foreground after the real click');
    return { point: verified.point, cli: result.entry, disposition: result.envelope.data?.disposition };
  }
  function ownsForeground(window) { return window.foregroundPid === appProcess.child.pid && window.foregroundHwnd === identity.hwnd; }
  async function restoreOwnedZOrder(cleanup = false) {
    if (!restoreTopmost || appProcess.result) return;
    const restored = await native('restore-z-order', undefined, cleanup);
    assert.equal(restored.ownedTopmost, false, 'QA window is still topmost after restoration');
    restoreTopmost = false;
  }
  async function exposeWindow() {
    const current = await native('observe');
    if (!current.ownedTopmost) {
      // Keep the owned QA window exposed through the mouse/keyboard sequence.
      // stop() restores its original z-order before requesting normal close.
      restoreTopmost = true;
      const exposed = await native('raise-topmost');
      assert(exposed.ownedTopmost, 'Could not expose the owned QA window');
    }
  }
  async function focusContent(url) {
    const content = await page(url);
    const [shellViewport, contentViewport, frame] = await Promise.all([
      shell.evaluate('({width:innerWidth,height:innerHeight})'),
      content.evaluate(`(() => {const e=document.getElementById('native-focus');const r=e.getBoundingClientRect();return {width:innerWidth,height:innerHeight,x:r.x+r.width/2,y:r.y+r.height/2};})()`),
      native('observe')
    ]);
    // In a fresh profile no feature panel is open: the content view occupies
    // the shell's bottom-right area. Derive offsets and DPI scale from live
    // viewport/client sizes instead of assuming sidebar pixels or monitor DPI.
    const offsetX = shellViewport.width - contentViewport.width, offsetY = shellViewport.height - contentViewport.height;
    assert(offsetX >= 0 && offsetY >= 0 && shellViewport.width > 0 && shellViewport.height > 0);
    const point = { x: Math.round(frame.client.x + (offsetX + contentViewport.x) * frame.client.width / shellViewport.width), y: Math.round(frame.client.y + (offsetY + contentViewport.y) * frame.client.height / shellViewport.height) };
    const click = await clickOwnedPoint(point, 'focus-owned-content');
    await until('fixture owns real keyboard focus', () => content.evaluate(`document.hasFocus() && document.activeElement?.id === 'native-focus'`));
    return { content, click };
  }
  async function key(combo) {
    check();
    const verify = (window, stage) => {
      assert(ownsForeground(window), `${stage}: exact QA HWND/PID must be foreground`);
      const focus = window.keyboardFocus;
      assert(focus?.read && focus.hwnd !== '0' && focus.pid > 0 && focus.rootHwnd === identity.hwnd,
        `${stage}: Win32 keyboard focus must belong to the QA window tree: ${JSON.stringify(focus)}`);
    };
    const before = await native('key-before');
    verify(before, 'Before shortcut');
    check();
    // The CLI's documented foreground mode supports focus hosted by WebView2
    // child processes. The Win32 checks bracket each foreground delivery.
    const sent = await agent(['press', combo, '--headed'], `key-${combo.replace(/[^a-z]/gi, '-')}`);
    const after = await native('key-after');
    verify(after, 'After shortcut');
    const evidence = { combo, deliveryMode: 'foreground', targetPid: appProcess.child.pid, targetWindow: `w-${identity.hwnd}`, cli: sent.entry, disposition: sent.envelope.data?.disposition, foregroundPidAfter: after.foregroundPid, keyboardFocusBefore: before.keyboardFocus, keyboardFocusAfter: after.keyboardFocus };
    report.nativeKeys.push(evidence);
    return evidence;
  }
  async function step(name, action) {
    check(); log(`START ${name}`); const started = Date.now();
    try {
      const detail = await action(); check();
      const entry = { name, passed: true, durationMs: Date.now() - started, detail }; report.checks.push(entry);
      if (shell) {
        try { const screenshot = await shell.send('Page.captureScreenshot', { format: 'png' }); const filename = `check-${report.checks.length}.png`; fs.writeFileSync(path.join(artifacts, filename), Buffer.from(screenshot.data, 'base64')); entry.screenshot = filename; }
        catch (error) { entry.screenshotNote = error.message; }
      }
      log(`PASS ${name}`);
    } catch (error) { report.checks.push({ name, passed: false, durationMs: Date.now() - started, error: error.stack }); log(`FAIL ${name}: ${error.message}`, true); throw error; }
  }
  async function stop() {
    for (const connection of connections) connection.close(); connections.clear();
    if (!appProcess || appProcess.result || closing) return;
    closing = true;
    let restoreError;
    try { await restoreOwnedZOrder(true); }
    catch (error) { restoreError = error; report.zOrderRestoreError = error.stack; }
    const closed = await native('close', undefined, true);
    assert.equal(closed.accepted, true);
    const result = await waitExit(appProcess, timeout, true);
    assert.equal(result.signal, null); assert.equal(result.code, 0, 'Owned app did not close normally');
    report.gracefulClose = { pid: appProcess.child.pid, exitCode: result.code, accepted: true };
    if (restoreError) throw restoreError;
  }
  try {
    await agent(['status'], 'cli-status');
    await new Promise((resolve, reject) => { server.once('error', reject); server.listen(0, '127.0.0.1', resolve); });
    const origin = `http://127.0.0.1:${server.address().port}`, a = `${origin}/page-a.html`, b = `${origin}/page-b.html`;
    report.fixtureOrigin = origin;
    await step('isolated debug app and owned CDP targets', async () => {
      ports = await reservePorts(); report.ports = ports;
      assert.equal((await targets(ports[0])).length + (await targets(ports[1])).length, 0, 'Reserved endpoints must initially be empty');
      appProcess = launch(app, ['--profile', profile], 'app', { ...process.env, NARU_TEST_CDP_PORT: String(ports[0]) });
      report.pid = appProcess.child.pid;
      shell = await until('owned shell ready', async () => {
        for (const target of await targets(ports[0])) {
          const candidate = await attach(target);
          try { if (await candidate.evaluate(`!!document.getElementById('address-form') && !document.getElementById('new-tab').disabled`)) return candidate; }
          catch { /* Shell still initializing. */ }
          candidate.close(); connections.delete(candidate);
        }
        return false;
      });
      identity = await until('owned main window ready', () => native('observe')); report.identity = identity;
      assert.equal(identity.pid, appProcess.child.pid); assert.match(identity.hwnd, /^\d+$/); assert.match(identity.ticks, /^\d+$/);
      await exposeWindow(); await navigate(a);
      assert.equal((await state()).count, 1);
      return { pid: appProcess.child.pid, hwnd: identity.hwnd, profile, ports };
    });
    await step('Ctrl+L from content focuses and selects the shell address', async () => {
      await focusContent(a); const before = await state(), sent = await key('ctrl+l');
      const after = await until('address focused and full URL selected', async () => { const value = await state(); return value.focused === 'address' && value.hasFocus && value.selectionStart === 0 && value.selectionEnd === value.address.length && value.address === a && value; });
      return { before, sent, after };
    });
    await step('Ctrl+T from content adds exactly one tab', async () => {
      await focusContent(a); const before = await state(), sent = await key('ctrl+t');
      const after = await until('one added tab', async () => { const value = await state(); return value.count === before.count + 1 && value; });
      assert.equal(after.count, 2); await navigate(b);
      return { before, sent, after };
    });
    await step('Ctrl+W from content closes exactly the active tab', async () => {
      await focusContent(b); const before = await state(), sent = await key('ctrl+w');
      const after = await until('active tab removed and original A restored', async () => { const value = await state(); return value.count === before.count - 1 && value.address === a && value; });
      assert.equal(after.count, 1); return { before, sent, after };
    });
    await step('Ctrl+D from content adds the active URL bookmark', async () => {
      await focusContent(a); const before = await state(); assert.equal(before.bookmarked, false);
      const sent = await key('ctrl+d');
      const after = await until('bookmark added once', async () => { const value = await state(); return value.bookmarked && value.bookmarks === before.bookmarks + 1 && value; });
      return { before, sent, after };
    });
    await step('Ctrl+R from content produces a new real HTTP GET', async () => {
      await focusContent(a); const before = await state();
      const beforeHits = report.requests.filter(item => item.method === 'GET' && item.pathname === '/page-a.html').length;
      const sent = await key('ctrl+r');
      const afterHits = await until('server receives reload request', () => { const count = report.requests.filter(item => item.method === 'GET' && item.pathname === '/page-a.html').length; return count > beforeHits && count; });
      const content = await page(a); assert.equal(await content.evaluate('typeof window.ipc'), 'undefined');
      return { before, beforeHits, sent, afterHits, after: await state() };
    });
    await step('Alt+Left from content returns to the previous URL', async () => {
      const content = await page(a); await content.click('#next-page'); await waitAddress(b); await page(b);
      await focusContent(b); const before = await state(); assert(before.canBack);
      const sent = await key('alt+left'); await page(a); const after = await waitAddress(a);
      assert(after.canForward); return { before, sent, after };
    });
    await step('Alt+Right from content restores the forward URL', async () => {
      await focusContent(a); const before = await state(); assert(before.canForward);
      const sent = await key('alt+right'); await page(b); const after = await waitAddress(b);
      return { before, sent, after };
    });
    assert.equal(report.nativeKeys.length, 7, 'All seven keys must have real CLI delivery evidence');
    await stop();
    assert.equal(report.gracefulClose?.accepted, true, 'A successful CloseMainWindow must be observed before passing');
    const saved = JSON.parse(fs.readFileSync(path.join(profile, 'session.json'), 'utf8'));
    assert.equal(saved.tabs.length, 1); assert.equal(saved.tabs[0].url, b); assert(saved.bookmarks.some(item => item.url === a));
    report.savedSession = { tabs: saved.tabs.length, bookmarks: saved.bookmarks.length, activeId: saved.active_id };
    report.passed = true;
  } catch (error) { report.error = error.stack; process.exitCode = 1; log(`RUN FAILED: ${error.message}`, true); }
  finally {
    try { await stop(); } catch (error) { report.cleanupError = error.stack; report.passed = false; process.exitCode = 1; log(`Graceful cleanup failed: ${error.message}`, true); }
    if (server.listening) await new Promise(resolve => { server.closeAllConnections(); server.close(resolve); });
    report.remainingOwnedProcesses = processes.filter(record => record.child.pid && !record.result).map(record => {
      record.child.unref(); log(`Preserved live owned pid=${record.child.pid} (${record.entry.name}); no forced termination used`, true);
      return { pid: record.child.pid, name: record.entry.name, executable: record.entry.executable, profile: record === appProcess ? profile : undefined };
    });
    if (report.remainingOwnedProcesses.length) { report.passed = false; process.exitCode = 1; }
    if (cancelled) { report.interrupted = true; report.passed = false; process.exitCode = 130; }
    report.finished = new Date().toISOString();
    const filename = path.join(artifacts, 'report.json'); fs.writeFileSync(filename, JSON.stringify(report, null, 2) + '\n');
    log(`RESULT ${report.passed ? 'PASS' : 'FAIL'} report=${filename}`);
    process.removeListener('SIGINT', interrupt); process.removeListener('SIGTERM', interrupt);
  }
}

if (require.main === module) main().catch(error => { console.error(error.stack); process.exitCode = 1; });
