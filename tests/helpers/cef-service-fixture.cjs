'use strict';

const path = require('node:path');
const {spawn} = require('node:child_process');
const {once} = require('node:events');
const {randomBytes} = require('node:crypto');
const {check, until} = require('./cef-cdp.cjs');

const secret = () => randomBytes(32).toString('base64url');
const auth = token => ({Authorization:'Bearer ' + token, 'Content-Type':'application/json'});

async function startEmpty(project, directory) {
  const bootstrap = secret();
  const env = Object.fromEntries(Object.entries(process.env).filter(([name]) => !/^NARU_SERVER_/i.test(name)));
  const binary = path.join(project, 'target', 'release', 'naru-server.exe');
  const child = spawn(binary, [], {cwd:project, windowsHide:true, stdio:['ignore','pipe','pipe'], env:{
    ...env, NARU_SERVER_BIND:'127.0.0.1:0', NARU_SERVER_DATA_DIR:directory, NARU_SERVER_BOOTSTRAP_SECRET:bootstrap,
  }});
  const stopped = once(child, 'close').catch(() => {});
  let log = '', failed = false;
  child.once('error', () => {failed = true;});
  for (const stream of [child.stdout, child.stderr]) stream.on('data', b => { log = (log + b).slice(-2048); });
  async function close() {
    if (child.exitCode === null && child.signalCode === null) child.kill();
    await stopped;
  }
  try {
    const port = await until('Owned local Naru service', () => {
      check(!failed && child.exitCode === null, 'Fixture service failed to start');
      return /naru-server listening on 127\.0\.0\.1:(\d+)/.exec(log)?.[1];
    });
    const origin = 'http://127.0.0.1:' + port;
    return {origin, bootstrap, close};
  } catch (error) {
    await close();
    throw error;
  }
}

async function start(project, directory) {
  const {origin, bootstrap, close} = await startEmpty(project, directory);
  const token = secret(), account = 'fixture';
  try {
    const setup = await fetch(origin + '/v1/accounts', {method:'POST',headers:auth(bootstrap),
      body:JSON.stringify({account_id:account, admin_secret:token})});
    check(setup.status === 201, 'Fixture account setup failed');
    return {origin, account, token, close};
  } catch (error) {
    await close();
    throw error;
  }
}
module.exports = {start, startEmpty, auth, secret};
