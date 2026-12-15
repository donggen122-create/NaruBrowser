'use strict';
// Run sequentially after native GUI QA: node tests/profile-smoke.cjs
// Creates fresh artifacts/profiles only. Never attaches to or terminates another app.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');
const { spawn } = require('node:child_process');
const project = path.resolve(__dirname, '..');
const delay = ms => new Promise(resolve => setTimeout(resolve, ms));
const digest = bytes => crypto.createHash('sha256').update(bytes).digest('hex');

async function main() {
  assert.equal(process.platform, 'win32', 'Windows is required');
  assert(Number(process.versions.node.split('.')[0]) >= 24, 'Node.js 24+ is required');
  let app = path.join(project, 'target', 'debug', 'naru-browser.exe');
  let timeout = 30000;
  for (let i = 2; i < process.argv.length; i++) {
    if (process.argv[i] === '--app' && process.argv[i + 1]) app = path.resolve(process.argv[++i]);
    else if (process.argv[i] === '--timeout-ms' && process.argv[i + 1]) timeout = Number(process.argv[++i]);
    else throw new Error(`Unknown/incomplete argument: ${process.argv[i]}`);
  }
  assert(Number.isInteger(timeout) && timeout >= 5000 && timeout <= 120000, 'timeout-ms must be 5000..120000');
  app = fs.realpathSync(app);
  assert(fs.statSync(app).isFile(), `Missing executable: ${app}`);
  assert.equal(path.basename(path.dirname(app)).toLowerCase(), 'debug', 'Only a debug executable is accepted; release startup errors use modal dialogs');
  assert.equal(path.basename(app).toLowerCase(), 'naru-browser.exe', 'Expected naru-browser.exe');
  const base = path.join(project, 'artifacts');
  fs.mkdirSync(base, { recursive: true });
  // mkdtemp atomically creates a unique directory. No existing profile is reused.
  const artifacts = fs.mkdtempSync(path.join(base, 'profile-smoke-'));
  const report = { started: new Date().toISOString(), app, artifacts, checks: [], processes: [], passed: false };
  const owned = [], helpers = [], fixtures = [];
  let cancelled = false;
  const log = (message, error = false) => {
    const line = `${new Date().toISOString()} ${message}`;
    (error ? console.error : console.log)(line);
    fs.appendFileSync(path.join(artifacts, error ? 'runner.stderr.log' : 'runner.stdout.log'), line + '\n');
  };
  // Always create both logs, including for an entirely successful run.
  fs.writeFileSync(path.join(artifacts, 'runner.stdout.log'), '');
  fs.writeFileSync(path.join(artifacts, 'runner.stderr.log'), '');
  const interrupt = () => { cancelled = true; log('Interrupt requested; gracefully closing owned app processes only', true); };
  process.once('SIGINT', interrupt);
  process.once('SIGTERM', interrupt);
  const environment = { ...process.env };
  // This runner needs no CDP ports and must not inherit another test's debug port.
  delete environment.NARU_TEST_CDP_PORT;

  function launch(executable, args, name, env = environment, isHelper = false) {
    const stdout = path.join(artifacts, `${name}.stdout.log`);
    const stderr = path.join(artifacts, `${name}.stderr.log`);
    const out = fs.openSync(stdout, 'wx'), err = fs.openSync(stderr, 'wx');
    let child;
    try { child = spawn(executable, args, { cwd: project, env, windowsHide: true, stdio: ['ignore', out, err] }); }
    finally { fs.closeSync(out); fs.closeSync(err); }
    const entry = { name, pid: child.pid ?? null, executable, args, stdout, stderr, helper: isHelper };
    const record = { child, entry, result: null, closeAttempted: false };
    (isHelper ? helpers : owned).push(record);
    report.processes.push(entry);
    child.once('exit', (code, signal) => {
      record.result = { code, signal };
      Object.assign(entry, { exitCode: code, signal, exited: new Date().toISOString() });
      log(`${name} pid=${child.pid} exit=${code} signal=${signal}`);
    });
    child.once('error', error => {
      record.result = { error: error.message };
      entry.spawnError = error.message;
      log(`${name} spawn failed: ${error.message}`, true);
    });
    log(`${name} spawned pid=${child.pid}`);
    return record;
  }
  async function until(label, predicate, limit = timeout, allowCancelled = false) {
    const deadline = Date.now() + limit;
    while (Date.now() < deadline) {
      if (cancelled && !allowCancelled) throw new Error('Profile smoke interrupted');
      const value = predicate();
      if (value) return value;
      await delay(100);
    }
    throw new Error(`${label}: timeout after ${limit}ms`);
  }
  async function waitExit(record, limit = timeout, allowCancelled = false) {
    const result = await until(`${record.entry.name} exit (owned pid=${record.child.pid})`, () => record.result, limit, allowCancelled);
    if (result.error) throw new Error(`${record.entry.name}: ${result.error}`);
    return result;
  }
  async function powershell(script, name, extraEnv = {}, allowCancelled = false) {
    const helper = launch('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', script], name, { ...environment, NARU_PROFILE_SMOKE_APP: app, ...extraEnv }, true);
    let result;
    try { result = await waitExit(helper, timeout + 10000, allowCancelled); }
    catch (error) {
      if (!helper.result) helper.child.unref();
      throw error;
    }
    assert.equal(result.signal, null, `${name} ended by signal`);
    assert.equal(result.code, 0, `${name} failed; see ${helper.entry.stderr}`);
    return fs.readFileSync(helper.entry.stdout, 'utf8').replace(/^\uFEFF/, '').trim();
  }
  function newProfile(name, bytes) {
    const profile = path.join(artifacts, name);
    fs.mkdirSync(profile);
    if (bytes) {
      const session = path.join(profile, 'session.json');
      fs.writeFileSync(session, bytes, { flag: 'wx' });
      const fixture = { profile, session, original: bytes, beforeSha256: digest(bytes) };
      fixtures.push(fixture);
      return fixture;
    }
    return { profile, session: path.join(profile, 'session.json') };
  }
  function start(profile, name) { return launch(app, ['--profile', profile], name); }
  async function step(name, action) {
    log(`START ${name}`);
    const started = Date.now();
    try {
      const detail = await action();
      report.checks.push({ name, passed: true, durationMs: Date.now() - started, detail });
      log(`PASS ${name}`);
    } catch (error) {
      report.checks.push({ name, passed: false, durationMs: Date.now() - started, error: error.stack });
      log(`FAIL ${name}: ${error.message}`, true);
      throw error;
    }
  }
  async function closeOwned(record) {
    if (record.result || record.closeAttempted || !record.child.pid) return;
    record.closeAttempted = true;
    // PID, executable path, and (when known) creation time identify the owned app.
    // No taskkill, process-name matching, forced stop, or browser shutdown is used.
    const script = `$ErrorActionPreference='Stop'; $p=Get-Process -Id ${record.child.pid} -ErrorAction SilentlyContinue; if(!$p){exit 0}; if($p.Path -ine $env:NARU_PROFILE_SMOKE_APP){throw 'Owned executable path mismatch'}; if($env:NARU_PROFILE_SMOKE_TICKS -and $p.StartTime.ToUniversalTime().Ticks.ToString() -ne $env:NARU_PROFILE_SMOKE_TICKS){throw 'Owned process start time mismatch'}; $p.Refresh(); if(!$p.CloseMainWindow()){throw 'CloseMainWindow returned false'}; Write-Output 'CloseMainWindow accepted'`;
    const closeOutput = await powershell(script, `close-${record.entry.name}`, { NARU_PROFILE_SMOKE_TICKS: record.entry.startTimeTicks || '' }, true);
    assert.equal(closeOutput, 'CloseMainWindow accepted', 'Owned app exited before CloseMainWindow could be verified');
    const result = await waitExit(record, timeout, true);
    assert.equal(result.signal, null, `${record.entry.name} did not exit normally`);
    assert.equal(result.code, 0, `${record.entry.name} graceful close returned ${result.code}`);
    record.entry.gracefulClosePassed = true;
  }
  async function rejectedSession(fixture, name, expectedError) {
    const child = start(fixture.profile, name);
    const result = await waitExit(child);
    assert.equal(result.signal, null, 'Expected a normal startup rejection');
    assert.equal(result.code, 1, 'Startup must reject the invalid session with exit 1');
    const stderr = fs.readFileSync(child.entry.stderr, 'utf8');
    assert.match(stderr, expectedError, 'Rejection must name the session error');
    const after = fs.readFileSync(fixture.session);
    assert.deepEqual(after, fixture.original, 'Rejected session bytes must remain unchanged');
    return { profile: fixture.profile, pid: child.child.pid, exitCode: result.code, beforeSha256: fixture.beforeSha256, afterSha256: digest(after), unchanged: true };
  }
  try {
    await step('malformed session rejects startup and preserves exact bytes', async () => {
      const bytes = Buffer.from('{ broken session JSON\r\n"tabs": [\r\n', 'utf8');
      return rejectedSession(newProfile('malformed-profile', bytes), 'malformed-app', /세션 파일이 손상/);
    });
    await step('33-tab session rejects startup and preserves exact bytes', async () => {
      const state = { tabs: Array.from({ length: 33 }, (_, index) => ({ id: index + 1, title: `QA ${index + 1}`, url: 'about:blank', pinned: false })), active_id: 1, bookmarks: [], next_id: 34 };
      const bytes = Buffer.from(JSON.stringify(state, null, 2) + '\r\n', 'utf8');
      return rejectedSession(newProfile('over-limit-profile', bytes), 'over-limit-app', /상한 32|탭 수가 32/);
    });
    const fixture = newProfile('duplicate-profile');
    const first = start(fixture.profile, 'first-app');
    await step('first owned app opens a window with its fresh profile', async () => {
      const script = `$ErrorActionPreference='Stop'; $deadline=[DateTime]::UtcNow.AddMilliseconds(${timeout}); while([DateTime]::UtcNow -lt $deadline){$p=Get-Process -Id ${first.child.pid} -ErrorAction SilentlyContinue; if(!$p){throw 'Owned app exited before window readiness'}; if($p.Path -ine $env:NARU_PROFILE_SMOKE_APP){throw 'Owned executable path mismatch'}; $p.Refresh(); if($p.MainWindowHandle -ne [IntPtr]::Zero){Write-Output ($p.StartTime.ToUniversalTime().Ticks.ToString()); exit 0}; Start-Sleep -Milliseconds 100}; throw 'Owned app window readiness timeout'`;
      const ticks = await powershell(script, 'first-window-ready');
      assert.match(ticks, /^\d+$/, 'Expected owned process start time');
      first.entry.startTimeTicks = ticks;
      assert.equal(first.result, null, 'First app must still be running');
      return { pid: first.child.pid, profile: fixture.profile, startTimeTicks: ticks };
    });
    await step('second app rejects the already-open profile with exit 1', async () => {
      const second = start(fixture.profile, 'second-app');
      const result = await waitExit(second);
      assert.equal(result.signal, null);
      assert.equal(result.code, 1, 'Second instance must reject the locked profile');
      assert.match(fs.readFileSync(second.entry.stderr, 'utf8'), /프로필을 열 수 없습니다.*같은 프로필/s);
      assert.equal(first.result, null, 'First app must remain alive after duplicate rejection');
      return { firstPid: first.child.pid, secondPid: second.child.pid, exitCode: result.code };
    });
    await step('CloseMainWindow gracefully closes only the first owned app', async () => {
      assert.equal(first.result, null, 'First app must be alive before the graceful-close request');
      await closeOwned(first);
      assert.equal(first.entry.gracefulClosePassed, true, 'CloseMainWindow must be observed, not inferred from an earlier exit');
      const saved = JSON.parse(fs.readFileSync(fixture.session, 'utf8'));
      assert.equal(saved.tabs.length, 1, 'Normal close must preserve the new profile session');
      assert.equal(saved.tabs[0].url, 'about:blank');
      return { pid: first.child.pid, exitCode: first.result.code, session: fixture.session };
    });
    report.passed = true;
  } catch (error) {
    report.error = error.stack;
    process.exitCode = 1;
    log(`RUN FAILED: ${error.message}`, true);
  } finally {
    // Unexpected GUI startups also receive one graceful-close attempt. Failures
    // retain the owned process and report its PID rather than forcing termination.
    for (const record of owned) {
      try { await closeOwned(record); }
      catch (error) {
        report.cleanupErrors ||= [];
        report.cleanupErrors.push({ pid: record.child.pid, name: record.entry.name, error: error.stack });
        report.passed = false;
        process.exitCode = 1;
      }
    }
    report.preservedSessions = fixtures.map(fixture => {
      try {
        const after = fs.readFileSync(fixture.session);
        const unchanged = after.equals(fixture.original);
        if (!unchanged) { report.passed = false; process.exitCode = 1; }
        return { session: fixture.session, beforeSha256: fixture.beforeSha256, afterSha256: digest(after), unchanged };
      } catch (error) { report.passed = false; process.exitCode = 1; return { session: fixture.session, unchanged: false, error: error.message }; }
    });
    report.remainingOwnedProcesses = [...owned, ...helpers].filter(record => record.child.pid && !record.result).map(record => {
      record.child.unref();
      log(`Preserved live owned ${record.entry.helper ? 'helper' : 'app'} pid=${record.child.pid}; close manually if needed`, true);
      return { pid: record.child.pid, name: record.entry.name, executable: record.entry.executable, profile: record.entry.helper ? undefined : record.entry.args[1] };
    });
    if (report.remainingOwnedProcesses.length) { report.passed = false; process.exitCode = 1; }
    if (cancelled) { report.interrupted = true; report.passed = false; process.exitCode = 130; }
    report.finished = new Date().toISOString();
    const reportFile = path.join(artifacts, 'report.json');
    fs.writeFileSync(reportFile, JSON.stringify(report, null, 2) + '\n');
    log(`RESULT ${report.passed ? 'PASS' : 'FAIL'} report=${reportFile}`);
    process.removeListener('SIGINT', interrupt);
    process.removeListener('SIGTERM', interrupt);
  }
}

if (require.main === module) main().catch(error => { console.error(error.stack); process.exitCode = 1; });
