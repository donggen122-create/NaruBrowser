'use strict';
// Prints the plan by default. --run starts disposable loopback server processes.
const fs = require('node:fs');
const path = require('node:path');
const http = require('node:http');
const net = require('node:net');
const os = require('node:os');
const { execFileSync, spawn } = require('node:child_process');
const { randomBytes, randomUUID } = require('node:crypto');

const TIMEOUT_MS = 10_000;
const COMMAND = 'node server/tests/http-smoke.cjs --run';
const CHECKS = [
  'Loopback health responds and rejects browser Origin, preflight, and unexpected Host',
  'Bootstrap creates two accounts and admins register three independent device credentials',
  'Two devices exchange object revisions and a stale write receives the current version',
  'Deletion advances the cursor, reaches the other device, and rejects a stale resurrection',
  'Admin and device credentials are scoped to one account',
  'Only the target device can claim and submit a result; claim and result retries are idempotent',
  'Admin cancellation prevents a claimed command from accepting a result',
  'Device revocation rejects its token, cancels queued work, and preserves the other device',
  'A competing process cannot open the locked state and the first listener remains available',
  'After owned-process termination and restart, tombstone, cursor, results, cancellation, and revocation persist',
  'The SQLite database and WAL contain no plaintext test credentials',
  '32 incomplete requests leave the accept loop responsive with HTTP 503',
];
const LIMITS = [
  'Both logical clients connect to one local Windows server through HTTP.',
  'The server has no graceful shutdown handler. The test terminates only ChildProcess handles it spawned and awaits exit before restarting.',
  'The test covers the relay protocol. It does not execute remote work or exercise Naru UI, another PC, or TLS.',
];

function ensure(condition, message) {
  if (!condition) throw new Error(message);
}

function deadline(promise, label) {
  let timer;
  return Promise.race([
    promise,
    new Promise((_, reject) => {
      timer = setTimeout(() => reject(new Error(label + ' exceeded 10 seconds')), TIMEOUT_MS);
    }),
  ]).finally(() => clearTimeout(timer));
}

function request(port, signal, method, pathname, token, expected, body, extraHeaders) {
  const payload = body === undefined ? undefined : Buffer.from(JSON.stringify(body));
  const headers = { ...extraHeaders };
  if (token) headers.Authorization = 'Bearer ' + token;
  if (payload) {
    headers['Content-Type'] = 'application/json';
    headers['Content-Length'] = payload.length;
  }
  const label = method + ' ' + pathname;
  return new Promise((resolve, reject) => {
    const req = http.request({
      hostname: '127.0.0.1',
      port,
      method,
      path: pathname,
      headers,
      agent: false,
      signal: AbortSignal.any([signal, AbortSignal.timeout(TIMEOUT_MS)]),
    }, res => {
      const chunks = [];
      let length = 0;
      res.once('error', reject);
      res.on('data', chunk => {
        length += chunk.length;
        if (length > 300 * 1024) {
          req.destroy(new Error(label + ' exceeded the response size limit'));
          return;
        }
        chunks.push(chunk);
      });
      res.once('end', () => {
        try {
          ensure(res.statusCode === expected, label + ' expected HTTP ' + expected + ', got ' + res.statusCode);
          ensure(res.headers['cache-control'] === 'private, no-store', label + ' omitted Cache-Control: private, no-store');
          ensure(res.headers['referrer-policy'] === 'no-referrer', label + ' omitted Referrer-Policy: no-referrer');
          ensure(res.headers['access-control-allow-origin'] === undefined, label + ' returned a CORS grant');
          if (expected === 204) {
            ensure(length === 0, label + ' returned a body for HTTP 204');
            resolve(null);
          } else {
            ensure(res.headers['content-type'] === 'application/json', label + ' did not return JSON');
            let value;
            try {
              value = JSON.parse(Buffer.concat(chunks).toString('utf8'));
            } catch {
              throw new Error(label + ' returned invalid JSON');
            }
            resolve(value);
          }
        } catch (error) {
          reject(error);
        }
      });
    });
    req.once('error', reject);
    req.end(payload);
  });
}

function spawnServer(binary, project, stateDir, bootstrap, owned, launches, label) {
  const env = Object.fromEntries(
    Object.entries(process.env).filter(([key]) => !/^NARU_SERVER_/i.test(key)),
  );
  env.NARU_SERVER_BIND = '127.0.0.1:0';
  env.NARU_SERVER_DATA_DIR = stateDir;
  if (bootstrap !== undefined) env.NARU_SERVER_BOOTSTRAP_SECRET = bootstrap;
  const child = spawn(binary, [], {
    cwd: project, env, windowsHide: true, stdio: ['ignore', 'pipe', 'pipe'],
  });
  const record = { label, port: null, exitCode: null, signal: null, closed: false };
  launches.push(record);
  owned.add(child);
  let processError;
  child.once('error', error => { processError = error; });

  let stdout = '';
  let stderr = '';
  const listening = new Promise(resolve => {
    function capture(stream, read, write) {
      stream.setEncoding('utf8');
      stream.on('data', chunk => {
        const tail = (read() + chunk).slice(-8192);
        write(tail);
        if (record.port !== null) return;
        const match = /^naru-server listening on 127\.0\.0\.1:(\d+)\r?\n/m.exec(tail);
        const port = Number(match?.[1]);
        if (Number.isInteger(port) && port > 0 && port <= 65535) {
          record.port = port;
          resolve({ port });
        }
      });
    }
    capture(child.stdout, () => stdout, value => { stdout = value; });
    capture(child.stderr, () => stderr, value => { stderr = value; });
  });
  const closed = new Promise(resolve => {
    child.once('close', (code, signal) => {
      record.closed = true;
      record.exitCode = code;
      record.signal = signal;
      owned.delete(child);
      resolve({
        code, processError, lockDiagnostic: /cannot lock the server data directory/.test(stderr),
      });
    });
  });
  return { child, closed, record, first: Promise.race([listening, closed]) };
}

async function stop(launch) {
  const signalOwnedProcess = signal => {
    if (!launch.record.closed && launch.child.pid !== undefined) launch.child.kill(signal);
  };
  try {
    signalOwnedProcess('SIGTERM');
    return await deadline(launch.closed, 'Owned server exit');
  } catch {
    signalOwnedProcess('SIGKILL');
    return deadline(launch.closed, 'Owned server forced exit');
  }
}

function requireTombstone(value) {
  ensure(value?.id === 'note' && value.version === 3 && value.cursor === 3
    && value.deleted === true && !Object.hasOwn(value, 'value'), 'Expected revision 3 tombstone');
}

async function main() {
  const [flag, ...rest] = process.argv.slice(2);
  ensure(rest.length === 0 && [undefined, '--list', '--run'].includes(flag),
    'Usage: node server/tests/http-smoke.cjs [--list | --run]');
  if (flag !== '--run') {
    console.log(JSON.stringify({ checks: CHECKS, limitations: LIMITS, run: COMMAND }, null, 2));
    return;
  }
  ensure(process.platform === 'win32', 'This smoke test requires Windows and the debug server executable');
  const project = fs.realpathSync(path.join(__dirname, '..', '..'));
  const server = path.join(project, 'server');
  const target = process.env.CARGO_TARGET_DIR || (fs.existsSync(path.join(project, '.cargo', 'config.toml'))
    ? JSON.parse(execFileSync('cargo', ['metadata', '--no-deps', '--offline', '--format-version', '1'],
      { cwd: server, encoding: 'utf8' })).target_directory
    : path.join(server, 'target'));
  const binary = path.resolve(target, 'debug', 'naru-server.exe');
  ensure(fs.realpathSync(binary) === binary && fs.statSync(binary).isFile(), 'Expected the project debug server binary');
  const artifactParent = path.resolve(process.env.NARU_SERVER_TEST_ROOT || os.tmpdir());
  fs.mkdirSync(artifactParent, { recursive: true });
  ensure(fs.realpathSync(artifactParent) === artifactParent, 'Test parent must be a real directory');
  const artifacts = path.join(artifactParent, 'http-smoke-' + randomUUID());
  fs.mkdirSync(artifacts);
  const stateDir = path.join(artifacts, 'state');
  const reportPath = path.join(artifacts, 'report.json');

  const secrets = Array.from({ length: 6 }, () => randomBytes(32).toString('base64url'));
  const [bootstrap, homeAdmin, workAdmin, deskSecret, laptopSecret, foreignSecret] = secrets;
  const deskToken = 'desk.' + deskSecret;
  const laptopToken = 'laptop.' + laptopSecret;
  const foreignToken = 'desk.' + foreignSecret;
  const report = {
    started: new Date().toISOString(), binary, artifacts, stateDir, limitations: LIMITS,
    checks: CHECKS.map(name => ({ name, status: 'pending' })),
    launches: [], cleanupErrors: [], passed: false,
  };
  const owned = new Set();
  const launches = [];
  const interrupt = new AbortController();
  const cancel = () => interrupt.abort(new Error('Server smoke interrupted'));
  process.on('SIGINT', cancel);
  process.on('SIGTERM', cancel);
  const redact = error => {
    let message = error instanceof Error ? error.message : String(error);
    for (const secret of secrets) message = message.replaceAll(secret, '[redacted]');
    return message;
  };

  let listener;
  let port;
  function launch(label, firstBootstrap) {
    interrupt.signal.throwIfAborted();
    const child = spawnServer(binary, project, stateDir, firstBootstrap, owned, report.launches, label);
    launches.push(child);
    return child;
  }
  async function start(label, firstBootstrap) {
    listener = launch(label, firstBootstrap);
    const result = await deadline(listener.first, 'Server startup');
    ensure(result.port, result.processError ? 'Could not spawn the debug server' : 'Server exited before listening');
    port = result.port;
  }
  const httpRequest = (method, pathname, token, status, body, headers) =>
    request(port, interrupt.signal, method, pathname, token, status, body, headers);
  const account = (id, token) => (method, pathname, status, body) =>
    httpRequest(method, '/v1/accounts/' + id + pathname, token, status, body);
  const admin = account('home', homeAdmin);
  const foreignAdmin = account('work', workAdmin);
  const desk = account('home', deskToken);
  const laptop = account('home', laptopToken);
  const foreign = account('work', foreignToken);
  const health = () => httpRequest('GET', '/healthz', undefined, 200);

  async function step(index, action) {
    interrupt.signal.throwIfAborted();
    const check = report.checks[index];
    const started = Date.now();
    try {
      await action();
      check.status = 'passed';
      console.log('PASS ' + check.name);
    } catch (error) {
      check.status = 'failed';
      check.error = redact(error);
      throw error;
    } finally {
      check.durationMs = Date.now() - started;
    }
  }

  try {
    await step(0, async () => {
      await start('initial', bootstrap);
      const value = await health();
      ensure(value?.status === 'ok' && value.api_version === 1, 'Unexpected health response');
      const origin = await httpRequest('GET', '/healthz', undefined, 403, undefined, { Origin: 'https://example.invalid' });
      ensure(origin?.error === 'browser_request_forbidden', 'Origin should be rejected');
      await httpRequest('OPTIONS', '/healthz', undefined, 403, undefined, {
        Origin: 'https://example.invalid', 'Access-Control-Request-Method': 'GET',
      });
      const host = await httpRequest('GET', '/healthz', undefined, 400, undefined, { Host: 'example.invalid' });
      ensure(host?.error === 'invalid_host', 'Unexpected Host should be rejected');
    });
    await step(1, async () => {
      await httpRequest('POST', '/v1/accounts', bootstrap, 201, { account_id: 'home', admin_secret: homeAdmin });
      await httpRequest('POST', '/v1/accounts', bootstrap, 201, { account_id: 'work', admin_secret: workAdmin });
      await admin('PUT', '/devices/desk', 201, { label: 'Desk', device_secret: deskSecret });
      await admin('PUT', '/devices/laptop', 201, { label: 'Laptop', device_secret: laptopSecret });
      await foreignAdmin('PUT', '/devices/desk', 201, { label: 'Other account desk', device_secret: foreignSecret });
      const devices = await admin('GET', '/devices', 200);
      ensure(devices?.devices?.length === 2 && devices.devices.every(device => device.revoked === false),
        'Expected two active devices in the home account');
    });
    await step(2, async () => {
      const created = await desk('PUT', '/objects/note', 200, { expected_version: 0, value: { text: 'one' } });
      ensure(created?.version === 1 && created.cursor === 1, 'Expected the first revision and cursor');
      const first = await laptop('GET', '/changes?after=0&limit=1', 200);
      ensure(first?.next_cursor === 1 && first.objects?.[0]?.value?.text === 'one', 'Laptop did not pull revision 1');
      const stale = await laptop('PUT', '/objects/note', 409, { expected_version: 0, value: { text: 'stale' } });
      ensure(stale?.error === 'version_conflict' && stale.current_version === 1, 'Conflict omitted the current revision');
      await laptop('PUT', '/objects/note', 200, { expected_version: 1, value: { text: 'two' } });
      const second = await desk('GET', '/changes?after=1', 200);
      ensure(second?.next_cursor === 2 && second.objects?.[0]?.version === 2
        && second.objects[0].value?.text === 'two', 'Desk did not pull revision 2');
    });
    await step(3, async () => {
      requireTombstone(await laptop('DELETE', '/objects/note', 200, { expected_version: 2 }));
      const changes = await desk('GET', '/changes?after=2', 200);
      ensure(changes?.next_cursor === 3 && changes.has_more === false && changes.objects?.length === 1,
        'Expected one deletion after cursor 2');
      requireTombstone(changes.objects[0]);
      const stale = await desk('PUT', '/objects/note', 409, { expected_version: 2, value: { text: 'stale' } });
      ensure(stale?.error === 'version_conflict' && stale.current_version === 3, 'Stale write should not resurrect the deleted object');
    });
    await step(4, async () => {
      await httpRequest('GET', '/v1/accounts/work/changes', deskToken, 401);
      await httpRequest('GET', '/v1/accounts/home/changes', foreignToken, 401);
      await httpRequest('GET', '/v1/accounts/work/devices', homeAdmin, 401);
      await admin('GET', '/changes', 403);
      const changes = await foreign('GET', '/changes', 200);
      ensure(changes?.next_cursor === 0 && changes.objects?.length === 0, 'Work account saw home account data');
    });
    await step(5, async () => {
      const path = '/commands/job';
      const data = { target: 'desk', payload: { kind: 'smoke-test' } };
      await admin('PUT', path, 201, data);
      await admin('PUT', path, 200, data);
      const claim = { claim_id: randomUUID() };
      await laptop('POST', '/commands/claim', 204, claim);
      await laptop('GET', path, 404);
      await admin('POST', '/commands/claim', 403, claim);
      const first = await desk('POST', '/commands/claim', 200, claim);
      ensure(first?.id === 'job' && first.status === 'claimed' && first.lease?.claim_id === claim.claim_id
        && Number.isInteger(first.lease.expires_at), 'Target device did not receive its lease');
      const second = await desk('POST', '/commands/claim', 200, claim);
      ensure(second?.id === 'job' && second.lease?.expires_at === first.lease.expires_at, 'Claim retry changed the lease');
      const result = { ...claim, result: { ok: true } };
      await laptop('POST', path + '/result', 404, result);
      await desk('POST', path + '/result', 409, { ...result, claim_id: randomUUID() });
      const completed = await desk('POST', path + '/result', 200, result);
      const duplicate = await desk('POST', path + '/result', 200, result);
      ensure(completed?.status === 'completed' && completed.result?.ok === true
        && Number.isInteger(completed.finished_at)
        && duplicate?.finished_at === completed.finished_at, 'Result retry did not preserve completion');
      await desk('POST', path + '/result', 409, { ...claim, result: { ok: false } });
    });
    await step(6, async () => {
      const path = '/commands/cancelled';
      const claim = { claim_id: randomUUID() };
      await admin('PUT', path, 201, { target: 'desk', payload: null });
      const claimed = await desk('POST', '/commands/claim', 200, claim);
      ensure(claimed?.id === 'cancelled' && claimed.status === 'claimed', 'Cancellation check did not start from an active lease');
      const cancelled = await admin('POST', path + '/cancel', 200);
      ensure(cancelled?.status === 'cancelled', 'Admin cancellation did not change command state');
      const result = await desk('POST', path + '/result', 409, { ...claim, result: null });
      ensure(result?.error === 'command_finished', 'Cancelled command accepted a result');
    });
    await step(7, async () => {
      await admin('PUT', '/commands/revoked', 201, { target: 'desk', payload: null });
      const revoked = await admin('DELETE', '/devices/desk', 200);
      ensure(revoked?.revoked === true, 'Device revocation did not persist');
      await desk('GET', '/changes', 401);
      await desk('POST', '/commands/claim', 401, { claim_id: randomUUID() });
      const queued = await admin('GET', '/commands/revoked', 200);
      ensure(queued?.status === 'cancelled', 'Revocation did not cancel queued work');
      requireTombstone(await laptop('GET', '/objects/note', 200));
    });
    await step(8, async () => {
      const contender = launch('lock-contender');
      const outcome = await deadline(contender.first, 'Competing server exit');
      ensure(!outcome.port && !outcome.processError && Number.isInteger(outcome.code)
        && outcome.code !== 0 && outcome.lockDiagnostic, 'Competing server did not fail with the state lock diagnostic');
      await health();
    });
    await step(9, async () => {
      await stop(listener);
      await start('restart');
      await health();
      requireTombstone(await laptop('GET', '/objects/note', 200));
      const changes = await laptop('GET', '/changes?after=2', 200);
      ensure(changes?.next_cursor === 3 && changes.objects?.length === 1, 'Changes cursor was not restored');
      requireTombstone(changes.objects[0]);
      const result = await admin('GET', '/commands/job', 200);
      ensure(result?.status === 'completed' && result.result?.ok === true, 'Command result was not restored');
      const cancelled = await admin('GET', '/commands/cancelled', 200);
      ensure(cancelled?.status === 'cancelled', 'Cancellation was not restored');
      const revoked = await admin('GET', '/commands/revoked', 200);
      ensure(revoked?.status === 'cancelled', 'Revocation-induced cancellation was not restored');
      await desk('GET', '/changes', 401);
      await foreign('GET', '/changes', 200);
    });
    await step(10, async () => {
      const snapshot = Buffer.concat(['store.sqlite3', 'store.sqlite3-wal'].filter(name => fs.existsSync(path.join(stateDir, name))).map(name => fs.readFileSync(path.join(stateDir,name))));
      ensure(secrets.every(secret => !snapshot.includes(Buffer.from(secret))),
        'Snapshot contains a plaintext test credential');
    });
    await step(11, async () => {
      const sockets = [];
      try {
        await deadline(Promise.all(Array.from({length: 32}, () => new Promise((resolve, reject) => {
          const socket=net.connect(port, '127.0.0.1');
          sockets.push(socket);
          socket.once('error', reject);
          socket.once('connect', () => socket.write('GET /healthz HTTP/1.1\r\n', resolve));
        }))), 'Fill connection limit');
        const rejected=await Promise.all(Array.from({length: 80}, () => httpRequest('GET', '/healthz', undefined, 503)));
        ensure(rejected.every(reply => reply.error === 'server_overloaded'), 'Missing overload response');
      } finally {
        sockets.forEach(socket => socket.destroy());
      }
    });
  } catch (error) {
    report.error = redact(error);
  } finally {
    try {
      const cleanup = await Promise.allSettled(
        launches.filter(launch => owned.has(launch.child)).map(stop),
      );
      report.cleanupErrors = cleanup.filter(result => result.status === 'rejected').map(result => redact(result.reason));
      report.finished = new Date().toISOString();
      report.passed = report.checks.every(check => check.status === 'passed')
        && report.cleanupErrors.length === 0 && owned.size === 0 && !interrupt.signal.aborted;
      fs.writeFileSync(reportPath, JSON.stringify(report, null, 2) + '\n', { flag: 'wx' });
      console.log('REPORT ' + reportPath);
      if (!report.passed) {
        console.error(report.error || report.cleanupErrors[0] || 'Server smoke did not complete');
        process.exitCode = 1;
      }
    } finally {
      process.removeListener('SIGINT', cancel);
      process.removeListener('SIGTERM', cancel);
    }
  }
}

main().catch(error => {
  console.error(error instanceof Error ? error.message : String(error));
  process.exitCode = 1;
});
