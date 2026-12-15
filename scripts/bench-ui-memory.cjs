'use strict';

// Windows. Compare two Naru releases without changing either install or the user's profile.
// node scripts/bench-ui-memory.cjs <baseline bundle dir> [candidate bundle dir]
const assert = require('node:assert/strict');
const { spawnSync } = require('node:child_process');
const { createHash } = require('node:crypto');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const H = require('../tests/helpers/cef-cdp.cjs');
const { startLocalTestServer } = require('./bench-memory-sleep.cjs');

function sampleProcesses() {
  // The hidden desktop launcher itself is excluded. Query only Naru children
  // and join by PID; adding their full working sets would count shared pages twice.
  const ps = [
    "$ErrorActionPreference = 'Stop'",
    "$apps = @(Get-CimInstance Win32_Process -Filter \"Name LIKE 'naru%'\")",
    '$ram = @{}',
    "Get-CimInstance Win32_PerfRawData_PerfProc_Process -Filter \"Name LIKE 'naru%'\" | ForEach-Object { $ram[[int]$_.IDProcess] = $_.WorkingSetPrivate }",
    '$apps | ForEach-Object {',
    '  $p = Get-Process -Id $_.ProcessId -ErrorAction SilentlyContinue',
    '  if ($p) { [pscustomobject]@{ pid=$p.Id; parent=$_.ParentProcessId; ram=$ram[$p.Id]; commit=$p.PrivateMemorySize64 } }',
    '} | ConvertTo-Json -Compress',
  ].join('\n');
  const read = spawnSync('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', ps],
    { windowsHide: true, encoding: 'utf8', timeout: 30000 });
  assert.equal(read.status, 0, read.stderr || String(read.error));
  return [JSON.parse(read.stdout)].flat();
}

function getMetrics(all, s) {
  const pids = new Set([s.child.pid]);
  let last;
  do {
    last = pids.size;
    for (const row of all) if (pids.has(row.parent)) pids.add(row.pid);
  } while (pids.size > last);
  const rows = all.filter(row => pids.has(row.pid));
  assert.ok(rows.length && rows.every(row => Number.isFinite(row.ram)), 'Incomplete process sample');
  const sum = field => +(rows.reduce((n, row) => n + row[field], 0) / 1048576).toFixed(1);
  const session = JSON.parse(fs.readFileSync(path.join(s.profile, 'naru', 'frame-session.json'), 'utf8'));
  assert.equal(session.window.sidepanel_open, s.name === 'panel');
  const dir = path.join(s.profile, 'naru', 'adblock_lists');
  const lists = fs.existsSync(dir) ? fs.readdirSync(dir).filter(f => f.endsWith('.txt')).sort() : [];
  const fingerprint = createHash('sha256');
  for (const file of lists) fingerprint.update(file).update(fs.readFileSync(path.join(dir, file)));
  return {
    name: s.name, privateRamMiB: sum('ram'), commitMiB: sum('commit'), processes: rows.length,
    tabs: session.tabs.length, sleeping: session.tabs.filter(t => t.sleeping).length,
    loaded: s.site?.loadedSites.size || 0, lists: lists.length, filterDigest: fingerprint.digest('hex').slice(0, 16),
  };
}

async function main() {
  assert.equal(process.platform, 'win32');
  assert.ok(process.argv[2], 'Provide a baseline Naru bundle folder');
  const baseline = path.resolve(process.argv[2]);
  const candidate = path.resolve(process.argv[3] || 'target/cef/bundle/naru-cef');
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'naru-ui-compare-'));
  const children = [];
  const runs = ['baseline', 'candidate', 'panel'].map(name => ({
    name, profile: path.join(root, name), bundle: name === 'baseline' ? baseline : candidate,
  }));
  const env = { ...process.env };
  for (const k of Object.keys(env)) if (k.startsWith('NARU_')) delete env[k];
  const launch = (run, url) => {
    const child = H.spawnApp(path.join(run.bundle, 'naru-cef.exe'),
      ['--profile=' + run.profile, ...(url ? ['--url=' + url] : [])],
      { cwd: run.bundle, stdio: 'ignore', env });
    children.push(child);
    return child;
  };
  const start = Date.now();
  const sample = phase => {
    const all = sampleProcesses();
    const values = runs.map(s => getMetrics(all, s));
    console.log(JSON.stringify({ phase, seconds: Math.round((Date.now() - start) / 1000), values }));
    assert.equal(new Set(values.map(r => r.filterDigest)).size, 1, 'Different filter sets');
    return values;
  };
  try {
    for (const s of runs) {
      fs.mkdirSync(path.join(s.profile, 'naru'), { recursive: true });
      if (s.name === 'panel') {
        const seed = {
          version: 1, active_index: 0, split_index: null, tab_groups: [], bookmarks: [],
          window: { width: 1380, height: 880, maximized: false, sidebar_collapsed: false, sidepanel_open: true,
            sidepanel_width: 420, sidebar_width: 256, dark_theme: false, split_ratio: 50, bookmarks_bar_visible: false },
          tabs: [{ group_id: null, pinned: false, title: 'New Tab', url: 'chrome-extension://gpeoaafiehpfjmacmkloaghjnndnfjok/newtab.html' }],
        };
        fs.writeFileSync(path.join(s.profile, 'naru', 'settings-controls.json'), '{"save_sessions":true}');
        fs.writeFileSync(path.join(s.profile, 'naru', 'frame-session.json'), JSON.stringify(seed));
      }
      s.child = launch(s);
    }
    await H.delay(46000);
    assert.ok(sample('idle').every(r => r.tabs === 1));
    const web = runs.slice(0, 2);
    for (const s of web) s.site = await startLocalTestServer();
    const opened = Date.now();
    for (let i = 0; i < 10; i++) {
      for (const s of web) launch(s, s.site.urls[i]);
      await H.delay(950);
    }
    const waitUntil = millis => H.delay(Math.max(0, opened + millis - Date.now()));
    await waitUntil(40000);
    const awake = sample('active').slice(0, 2);
    assert.ok(awake.every(r => r.loaded === 10 && r.tabs === 11 && r.sleeping === 0));
    await waitUntil(95000);
    const slept = sample('balanced').slice(0, 2);
    assert.ok(slept.every(r => r.loaded === 10 && r.tabs === 11));
    assert.equal(slept[1].sleeping, 6);
    assert.ok(slept[1].privateRamMiB < awake[1].privateRamMiB);
  } finally {
    for (const child of children.reverse()) {
      if (child.exitCode === null && !child.signalCode) child.kill();
    }
    for (const s of runs) if (s.site) await s.site.close();
    await H.delay(1200);
    assert.ok(children.every(child => child.exitCode !== null || child.signalCode), 'Test process still running');
    assert.equal(path.dirname(root), path.resolve(os.tmpdir()));
    assert.ok(/^naru-ui-compare-[a-zA-Z0-9]+$/.test(path.basename(root)) && !fs.lstatSync(root).isSymbolicLink());
    fs.rmSync(root, { recursive: true, force: true, maxRetries: 4 });
  }
}

main().catch(err => { console.error(err); process.exitCode = 1; });
