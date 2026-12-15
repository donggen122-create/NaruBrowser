'use strict';

/**
 * 10-Tab + Auto Tab Sleep Memory Regression Benchmark
 *
 * Usage:
 *   node scripts/bench-memory-sleep.cjs [options]
 *
 * Options:
 *   --bundle=<dir>             Naru bundle directory (default: target/cef/bundle/naru-cef)
 *   --naru-only                Run Naru scenarios only (default: true unless --compare-browsers)
 *   --compare-browsers         Also benchmark Chrome and Edge if installed
 *   --max-sleep-ws-mb=<num>    Max allowed working set MB after sleep (default: 700)
 *   --min-reduction-pct=<num>  Min required WS reduction % active->sleep (default: 40)
 *   --out=<path>               Optional JSON output file path
 */

const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const http = require('node:http');
const { spawnSync } = require('node:child_process');
const { setTimeout: delay } = require('node:timers/promises');
const H = require(path.join(__dirname, '..', 'tests', 'helpers', 'cef-cdp.cjs'));

const TOTAL_SITES = 10;
const DEFAULT_BUNDLE_DIR = path.join(__dirname, '..', 'target', 'cef', 'bundle', 'naru-cef');
const CHROME_EXE = 'C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe';
const EDGE_EXE = 'C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe';

function parseArgs(argv) {
  const opts = {
    bundleDir: DEFAULT_BUNDLE_DIR,
    compareBrowsers: false,
    naruOnly: true,
    explicitNaruOnly: false,
    maxSleepWsMb: 700,
    minReductionPct: 40,
    outPath: null,
  };

  for (const arg of argv) {
    if (arg.startsWith('--bundle=')) {
      opts.bundleDir = path.resolve(arg.slice('--bundle='.length));
    } else if (arg === '--compare-browsers') {
      opts.compareBrowsers = true;
      if (!opts.explicitNaruOnly) opts.naruOnly = false;
    } else if (arg === '--naru-only') {
      opts.naruOnly = true;
      opts.explicitNaruOnly = true;
    } else if (arg.startsWith('--max-sleep-ws-mb=')) {
      const val = Number(arg.slice('--max-sleep-ws-mb='.length));
      if (!Number.isFinite(val) || val <= 0) {
        throw new Error(`Invalid --max-sleep-ws-mb value: ${arg}`);
      }
      opts.maxSleepWsMb = val;
    } else if (arg.startsWith('--min-reduction-pct=')) {
      const val = Number(arg.slice('--min-reduction-pct='.length));
      if (!Number.isFinite(val) || val < 0 || val > 100) {
        throw new Error(`Invalid --min-reduction-pct value: ${arg}`);
      }
      opts.minReductionPct = val;
    } else if (arg.startsWith('--out=')) {
      opts.outPath = path.resolve(arg.slice('--out='.length));
    } else {
      throw new Error(`Unknown option: ${arg}`);
    }
  }

  return opts;
}

function makeTempProfile(tag) {
  const base = process.env.LOCALAPPDATA ? path.join(process.env.LOCALAPPDATA, 'Temp') : os.tmpdir();
  const dir = path.join(
    base,
    `naru-mem-bench-${tag}-${Date.now()}-${Math.random().toString(16).slice(2, 8)}`
  );
  fs.mkdirSync(dir, { recursive: true });
  return dir;
}

function measureTreeSync(rootPid, profileDir) {
  const escapedProfile = profileDir.replace(/'/g, "''");
  const psScript = `
$rootPid = ${Number(rootPid)}
$esc = [regex]::Escape('${escapedProfile}')
$all = @(Get-CimInstance Win32_Process -ErrorAction SilentlyContinue)
$ids = [Collections.Generic.HashSet[int]]::new()
if ($rootPid -gt 0) { [void]$ids.Add($rootPid) }
$added = $true
while ($added) {
  $added = $false
  foreach ($p in $all) {
    if ($ids.Contains([int]$p.ParentProcessId) -and $ids.Add([int]$p.ProcessId)) { $added = $true }
  }
}
$procs = @($all | Where-Object {
  ($ids.Contains([int]$_.ProcessId) -or ($_.CommandLine -and $_.CommandLine -match $esc)) -and
  $_.Name -notmatch '^powershell(\\.exe)?$' -and
  $_.Name -notmatch '^conhost(\\.exe)?$'
})
$ws = [int64]0
$priv = [int64]0
$count = 0
foreach ($p in $procs) {
  $gp = Get-Process -Id $p.ProcessId -ErrorAction SilentlyContinue
  if ($gp) {
    $ws += [int64]$gp.WorkingSet64
    $priv += [int64]$gp.PrivateMemorySize64
    $count++
  }
}
[pscustomobject]@{
  processCount = $count
  workingSetMb = [math]::Round($ws / 1MB, 2)
  privateMb = [math]::Round($priv / 1MB, 2)
  pids = @($procs | ForEach-Object { [int]$_.ProcessId })
} | ConvertTo-Json -Compress
`;

  const res = spawnSync('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', psScript], {
    encoding: 'utf8',
    windowsHide: true,
  });
  if (res.status !== 0) {
    throw new Error('measureTreeSync failed: ' + (res.stderr || res.stdout));
  }
  return JSON.parse(
    (res.stdout || '{}').trim() || '{"processCount":0,"workingSetMb":0,"privateMb":0,"pids":[]}'
  );
}

function killAndVerifyCleanup(child, rootPid, profileDir) {
  try {
    child.kill();
  } catch {}
  const pre = measureTreeSync(rootPid, profileDir);
  for (const pid of pre.pids || []) {
    spawnSync('taskkill.exe', ['/PID', String(pid), '/T', '/F'], {
      windowsHide: true,
      stdio: 'ignore',
    });
  }
  spawnSync('powershell.exe', ['-NoProfile', '-Command', 'Start-Sleep -Milliseconds 800'], {
    windowsHide: true,
  });
  const post = measureTreeSync(rootPid, profileDir);
  for (const pid of post.pids || []) {
    spawnSync('taskkill.exe', ['/PID', String(pid), '/T', '/F'], {
      windowsHide: true,
      stdio: 'ignore',
    });
  }
  try {
    fs.rmSync(profileDir, { recursive: true, force: true });
  } catch {}
  return post.processCount;
}

function startLocalTestServer() {
  const loadedSites = new Set();
  const pageHtml = (siteId) => `<!doctype html>
<html>
<head><meta charset="utf-8"><title>Bench Site ${siteId}</title></head>
<body>
<main id="root"><h1>Bench Site ${siteId}</h1></main>
<canvas id="c" width="1024" height="1024"></canvas>
<script>
(function () {
  const root = document.getElementById('root');
  const frag = document.createDocumentFragment();
  for (let i = 0; i < 1500; i++) {
    const div = document.createElement('div');
    div.className = 'card';
    div.textContent = 'Site ${siteId} item #' + i + ' payload data block';
    frag.appendChild(div);
  }
  root.appendChild(frag);
  // Allocate and touch 24 MiB buffer so OS pages commit realistically per renderer.
  const buf = new Uint8Array(24 * 1024 * 1024);
  for (let i = 0; i < buf.length; i += 4096) {
    buf[i] = (i + ${siteId}) & 0xff;
  }
  window.__benchBuf = buf;
  const ctx = document.getElementById('c').getContext('2d');
  if (ctx) {
    ctx.fillStyle = '#2563eb';
    ctx.fillRect(0, 0, 1024, 1024);
  }
  fetch('/loaded?site=${siteId}', { keepalive: true }).catch(() => {});
})();
</script>
</body>
</html>`;

  const server = http.createServer((req, res) => {
    const u = new URL(req.url, 'http://127.0.0.1');
    if (u.pathname === '/loaded') {
      const site = u.searchParams.get('site');
      if (site) loadedSites.add(site);
      res.writeHead(204);
      res.end();
      return;
    }
    if (u.pathname === '/app') {
      const host = String(req.headers.host || '');
      const m = /site(\d+)\./i.exec(host);
      const siteId = m ? Number(m[1]) : 1;
      res.writeHead(200, {
        'Content-Type': 'text/html; charset=utf-8',
        'Cache-Control': 'no-store',
      });
      res.end(pageHtml(siteId));
      return;
    }
    res.writeHead(404);
    res.end('not found');
  });

  return new Promise((resolve, reject) => {
    server.on('error', reject);
    server.listen(0, '127.0.0.1', () => {
      const addr = server.address();
      const port = addr.port;
      const urls = [];
      for (let i = 1; i <= TOTAL_SITES; i++) {
        urls.push(`http://site${i}.localhost:${port}/app`);
      }
      resolve({
        port,
        urls,
        loadedSites,
        reset: () => loadedSites.clear(),
        close: () => new Promise((r) => server.close(() => r())),
      });
    });
  });
}

async function waitForLoaded(srv, expectedCount, timeoutMs = 45_000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (srv.loadedSites.size >= expectedCount) return true;
    await delay(200);
  }
  return false;
}

async function runIdleCase(name, exe, buildArgs, tag) {
  const profileDir = makeTempProfile(tag);
  const child = H.spawnApp(exe, buildArgs(profileDir), { cwd: path.dirname(exe), stdio: 'ignore' });
  try {
    await delay(6000);
    const snap = measureTreeSync(child.pid, profileDir);
    const strayCount = killAndVerifyCleanup(child, child.pid, profileDir);
    return {
      name,
      scenario: 'idle',
      processCount: snap.processCount,
      workingSetMb: snap.workingSetMb,
      privateMb: snap.privateMb,
      strayCount,
    };
  } catch (err) {
    killAndVerifyCleanup(child, child.pid, profileDir);
    throw err;
  }
}

async function runChromeOrEdge10Tabs(name, exe, srv, tag) {
  srv.reset();
  const profileDir = makeTempProfile(tag);
  const args = [
    `--user-data-dir=${profileDir}`,
    '--no-first-run',
    '--no-default-browser-check',
    '--disable-background-networking',
    '--window-size=1280,840',
    ...srv.urls,
  ];
  const child = H.spawnApp(exe, args, { cwd: path.dirname(exe), stdio: 'ignore' });
  try {
    const ok = await waitForLoaded(srv, TOTAL_SITES, 45_000);
    const loadedCount = srv.loadedSites.size;
    await delay(8000);
    const snap = measureTreeSync(child.pid, profileDir);
    const strayCount = killAndVerifyCleanup(child, child.pid, profileDir);
    return {
      name,
      scenario: '10_tabs_active',
      loadedCount,
      expectedCount: TOTAL_SITES,
      allLoaded: ok,
      processCount: snap.processCount,
      workingSetMb: snap.workingSetMb,
      privateMb: snap.privateMb,
      strayCount,
    };
  } catch (err) {
    killAndVerifyCleanup(child, child.pid, profileDir);
    throw err;
  }
}

function readNaruSleepingTabs(profileDir) {
  const sessPath = path.join(profileDir, 'naru', 'frame-session.json');
  if (!fs.existsSync(sessPath)) return { total: 0, sleeping: 0 };
  try {
    const parsed = JSON.parse(fs.readFileSync(sessPath, 'utf8'));
    const tabs = Array.isArray(parsed.tabs) ? parsed.tabs : [];
    const sleeping = tabs.filter((t) => t && t.sleeping === true).length;
    return { total: tabs.length, sleeping };
  } catch {
    return { total: 0, sleeping: 0 };
  }
}

async function runNaru10TabsAndSleep(naruExe, srv) {
  srv.reset();
  const profileDir = makeTempProfile('naru-10tabs');
  const naruDir = path.join(profileDir, 'naru');
  fs.mkdirSync(naruDir, { recursive: true });
  // tab_sleep_minutes: 1 -> sleep_after_secs: 60 (minimum supported threshold)
  fs.writeFileSync(
    path.join(naruDir, 'tab-sleep.json'),
    JSON.stringify({ version: 1, enabled: true, sleep_after_secs: 60, exempt_hosts: [] }),
    'utf8'
  );

  const child = H.spawnApp(naruExe, [`--profile=${profileDir}`, `--url=${srv.urls[0]}`], {
    cwd: path.dirname(naruExe),
    stdio: 'ignore',
  });

  try {
    const firstOk = await waitForLoaded(srv, 1, 25_000);
    if (!firstOk) {
      throw new Error('Naru failed to load first URL');
    }

    for (let i = 1; i < srv.urls.length; i++) {
      const h = H.spawnApp(naruExe, [`--profile=${profileDir}`, `--url=${srv.urls[i]}`], {
        cwd: path.dirname(naruExe),
        stdio: 'ignore',
      });
      await delay(600);
      try {
        h.kill();
      } catch {}
    }

    const allOk = await waitForLoaded(srv, TOTAL_SITES, 45_000);
    const loadedActive = srv.loadedSites.size;
    await delay(8000);
    const activeSnap = measureTreeSync(child.pid, profileDir);
    const activeSessionInfo = readNaruSleepingTabs(profileDir);

    // Wait up to 135s for the 60s tab-sleep timer sweep to discard background tabs.
    let sleptInfo = readNaruSleepingTabs(profileDir);
    const deadline = Date.now() + 135_000;
    while (Date.now() < deadline && sleptInfo.sleeping < TOTAL_SITES - 1) {
      await delay(2000);
      sleptInfo = readNaruSleepingTabs(profileDir);
    }
    await delay(5000);
    const sleptSnap = measureTreeSync(child.pid, profileDir);
    const finalSleptInfo = readNaruSleepingTabs(profileDir);

    const strayCount = killAndVerifyCleanup(child, child.pid, profileDir);
    return {
      active: {
        name: 'Naru Browser',
        scenario: '10_tabs_active',
        loadedCount: loadedActive,
        expectedCount: TOTAL_SITES,
        allLoaded: allOk,
        totalTabsInSession: activeSessionInfo.total,
        sleepingTabsCount: activeSessionInfo.sleeping,
        processCount: activeSnap.processCount,
        workingSetMb: activeSnap.workingSetMb,
        privateMb: activeSnap.privateMb,
        strayCount,
      },
      slept: {
        name: 'Naru Browser (Auto Tab Sleep)',
        scenario: '10_tabs_auto_sleep',
        loadedCount: loadedActive,
        totalTabsInSession: finalSleptInfo.total,
        sleepingTabsCount: finalSleptInfo.sleeping,
        processCount: sleptSnap.processCount,
        workingSetMb: sleptSnap.workingSetMb,
        privateMb: sleptSnap.privateMb,
        strayCount,
      },
    };
  } catch (err) {
    killAndVerifyCleanup(child, child.pid, profileDir);
    throw err;
  }
}

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  const naruExe = path.join(opts.bundleDir, 'naru-cef.exe');
  if (!fs.existsSync(naruExe)) {
    throw new Error(`Naru executable missing: ${naruExe}`);
  }

  const srv = await startLocalTestServer();
  const comparisons = [];
  let naruIdle;
  let naru10;

  try {
    naruIdle = await runIdleCase(
      'Naru Browser',
      naruExe,
      (prof) => [`--profile=${prof}`, '--url=about:blank'],
      'naru-idle'
    );

    if (opts.compareBrowsers && !opts.naruOnly) {
      if (fs.existsSync(CHROME_EXE)) {
        comparisons.push(
          await runIdleCase(
            'Google Chrome',
            CHROME_EXE,
            (prof) => [
              `--user-data-dir=${prof}`,
              '--no-first-run',
              '--no-default-browser-check',
              '--disable-background-networking',
              '--window-size=1280,840',
              'about:blank',
            ],
            'chrome-idle'
          )
        );
        comparisons.push(await runChromeOrEdge10Tabs('Google Chrome', CHROME_EXE, srv, 'chrome-10tabs'));
      }
      if (fs.existsSync(EDGE_EXE)) {
        comparisons.push(
          await runIdleCase(
            'Microsoft Edge',
            EDGE_EXE,
            (prof) => [
              `--user-data-dir=${prof}`,
              '--no-first-run',
              '--no-default-browser-check',
              '--disable-background-networking',
              '--window-size=1280,840',
              'about:blank',
            ],
            'edge-idle'
          )
        );
        comparisons.push(await runChromeOrEdge10Tabs('Microsoft Edge', EDGE_EXE, srv, 'edge-10tabs'));
      }
    }

    naru10 = await runNaru10TabsAndSleep(naruExe, srv);
  } finally {
    await srv.close();
  }

  const activeWorkingSetMb = naru10.active.workingSetMb;
  const sleepWorkingSetMb = naru10.slept.workingSetMb;
  const reductionPct =
    activeWorkingSetMb > 0
      ? Number((((activeWorkingSetMb - sleepWorkingSetMb) / activeWorkingSetMb) * 100).toFixed(2))
      : 0;
  const allLoaded = naru10.active.allLoaded === true && naru10.active.loadedCount >= TOTAL_SITES;
  const sleepingTabsCount = naru10.slept.sleepingTabsCount;
  const totalStrayCount =
    (naruIdle.strayCount || 0) +
    (naru10.active.strayCount || 0) +
    (naru10.slept.strayCount || 0) +
    comparisons.reduce((acc, item) => acc + (item.strayCount || 0), 0);

  const failures = [];
  if (!allLoaded) {
    failures.push(`allLoaded=false (loaded=${naru10.active.loadedCount}/${TOTAL_SITES})`);
  }
  if (sleepingTabsCount < 8) {
    failures.push(`sleepingTabsCount=${sleepingTabsCount} < 8`);
  }
  if (sleepWorkingSetMb > opts.maxSleepWsMb) {
    failures.push(`sleepWorkingSetMb=${sleepWorkingSetMb} > maxSleepWsMb=${opts.maxSleepWsMb}`);
  }
  if (reductionPct < opts.minReductionPct) {
    failures.push(`reductionPct=${reductionPct} < minReductionPct=${opts.minReductionPct}`);
  }
  if (totalStrayCount !== 0) {
    failures.push(`strayCount=${totalStrayCount} !== 0`);
  }

  const passed = failures.length === 0;
  const report = {
    measuredAt: new Date().toISOString(),
    bundleDir: opts.bundleDir,
    mode: opts.naruOnly ? 'naru-only' : 'compare-browsers',
    thresholds: {
      expectedSites: TOTAL_SITES,
      minSleepingTabs: 8,
      maxSleepWsMb: opts.maxSleepWsMb,
      minReductionPct: opts.minReductionPct,
    },
    naruIdle,
    naruActive: naru10.active,
    naruSleep: naru10.slept,
    allLoaded,
    loadedCount: naru10.active.loadedCount,
    sleepingTabsCount,
    activeWorkingSetMb,
    sleepWorkingSetMb,
    reductionPct,
    strayCount: totalStrayCount,
    comparisons,
    failures,
    passed,
  };

  if (opts.outPath) {
    fs.mkdirSync(path.dirname(opts.outPath), { recursive: true });
    fs.writeFileSync(opts.outPath, JSON.stringify(report, null, 2), 'utf8');
  }

  console.log(JSON.stringify(report, null, 2));
  process.exit(passed ? 0 : 1);
}

module.exports = { startLocalTestServer };
if (require.main === module) {
  main().catch((err) => {
    console.error('BENCH_ERROR:', err && err.stack ? err.stack : err);
    process.exit(1);
  });
}
