'use strict';

const fs = require('node:fs');
const http = require('node:http');
const path = require('node:path');
const { once } = require('node:events');
const H = require('./cef-cdp.cjs');
const { reservePort } = require('../cef-page-actions-live.cjs');
const fixture = require('./cef-service-fixture.cjs');
const { check, until } = H;

const control = name => '#sync-memories-' + name;
const role = name => '[data-role="' + name + '"]';
const readText = (page, selector) => page.evaluate(
  'document.querySelector(' + JSON.stringify(selector) + ')?.textContent');
const ready = (page, selector) => page.evaluate(`(() => {
  const element = document.querySelector(${JSON.stringify(selector)});
  const rect = element?.getBoundingClientRect();
  return Boolean(rect?.width && rect.height && !element.disabled);
})()`);

async function click(page, selector) {
  await until('Memory control ready ' + selector, () => ready(page, selector));
  await page.click(selector);
}

async function localItems(page) {
  const reply = await page.evaluate("window.naruApi.command({type:'ai_memory_copy_list'})");
  check(reply.ok && Array.isArray(reply.items) && Array.isArray(reply.trash_ids),
    'Could not inspect local memory copies');
  return reply.items;
}

async function configure(page, endpoint, account, token) {
  await page.send('Page.bringToFront');
  await until('Cloud sync form initialized', async () => await page.evaluate("document.readyState === 'complete'") &&
    await ready(page, '#sync-group-refresh') && await ready(page, '#sync-outbox-refresh'));
  for (const [selector, value] of [
    ['#sync-endpoint', endpoint], ['#sync-account', account], ['#sync-token', token],
  ]) {
    await until('Sync form ready ' + selector, () => ready(page, selector));
    await page.typeInto(selector, value);
  }
}

async function compare(page, id) {
  await page.send('Page.bringToFront');
  await click(page, control('reload'));
  const selector = '[data-memory-id="' + id + '"] [data-memory-action="compare"]';
  await click(page, selector);
  await until('Memory comparison visible', () => ready(page, control('review')));
}

async function reviewAction(page, action) {
  await click(page, control(action));
  await until('Memory action awaits confirmation', () => ready(page, control('confirm')));
}

async function confirm(page, notice) {
  await click(page, control('confirm'));
  await until('Memory sync status: ' + notice, async () =>
    (await readText(page, control('status')))?.includes(notice));
}

module.exports = async function memorySync({ page, exe, env, project, fixtureRoot, syncUrl, settingsUrl, report }) {
  const first = '작업 메모는 날짜순으로 정리한다.\n제목에는 프로젝트 이름을 쓴다.';
  const second = '작업 메모는 주제별로 정리한다.';
  const localEdit = '작업 메모를 보낼 때는 요약을 맨 앞에 둔다.';
  const concurrent = '작업 메모는 주간 단위로 묶는다.';
  const service = await fixture.start(project, path.join(fixtureRoot, 'memory-sync-service'));
  const accountPath = '/v1/accounts/' + service.account;
  const request = (token, method, suffix, body) => fetch(service.origin + accountPath + suffix, {
    method, headers: fixture.auth(token), body: JSON.stringify(body), signal: AbortSignal.timeout(5000),
  });
  async function register(id) {
    const secret = fixture.secret();
    const response = await request(service.token, 'PUT', '/devices/' + id, { label: id, device_secret: secret });
    check(response.status === 201, 'Memory sync fixture device registration failed');
    return id + '.' + secret;
  }

  let relay, peer, peerExit, peerPort;
  const peerClients = [];
  async function peerPage(url, existing = false) {
    const target = existing ? null : await H.openTab(peerPort, url);
    const { cdp } = await H.attach(peerPort,
      candidate => candidate.url === url && (!target || candidate.id === target.id), 'Memory recipient: ' + url);
    peerClients.push(cdp);
    return cdp;
  }
  async function assertLocal(sync, id, text, enabled) {
    const items = await localItems(sync);
    check(items.filter(item => item.id === id).length === 1 &&
      items.some(item => item.id === id && item.text === text && item.enabled === enabled),
    'Unexpected local memory text, enabled state, or duplicate ID');
  }
  async function editLocal(settings, id, text) {
    await settings.send('Page.bringToFront');
    const row = '[data-id="' + id + '"] ';
    await click(settings, row + role('memory-edit'));
    await until('Memory text editor opened', () => ready(settings, row + role('memory-edit-text')));
    await settings.typeInto(row + role('memory-edit-text'), text);
    await click(settings, row + role('memory-edit-save'));
    await until('Edited memory visible in Settings', async () => await readText(settings, row + role('memory-item-text')) === text);
  }

  try {
    const a = await register('memory-first');
    const b = await register('memory-second');
    let race;
    relay = http.createServer(async (incoming, reply) => {
      const concurrentUpload = race && incoming.method === 'PUT' && incoming.url === race.path &&
        incoming.headers.authorization === fixture.auth(a).Authorization ? race : null;
      if (concurrentUpload) {
        try {
          // The device finished its final read already. Advance the actual server before forwarding its PUT.
          race = null;
          concurrentUpload.competitorStatus = await concurrentUpload.advance();
        } catch {
          reply.writeHead(502).end();
          return;
        }
      }
      const upstream = http.request(service.origin + incoming.url, {
        method: incoming.method, headers: { ...incoming.headers, host: new URL(service.origin).host },
      }, response => {
        if (concurrentUpload) concurrentUpload.staleStatus = response.statusCode;
        reply.writeHead(response.statusCode, response.headers);
        response.pipe(reply);
      });
      upstream.on('error', () => reply.destroy());
      incoming.pipe(upstream);
    });
    relay.listen(0, '127.0.0.1');
    await once(relay, 'listening');
    const relayEndpoint = 'http://127.0.0.1:' + relay.address().port;

    const senderSettings = await page('settings');
    await senderSettings.send('Page.navigate', {url: settingsUrl});
    await until('New memory editor ready', () => ready(senderSettings, role('memory-add-text')));
    await senderSettings.typeInto(role('memory-add-text'), first);
    await click(senderSettings, role('memory-add-save'));
    await until('First memory saved in Settings', () => senderSettings.evaluate(`Array.from(
      document.querySelectorAll(${JSON.stringify(role('memory-item-text'))})).some(row => row.textContent === ${JSON.stringify(first)})`));

    const sender = await page('cloud-sync');
    // Settings opens the memory section of this page with a fragment.
    await sender.send('Page.navigate', {url: syncUrl + '#sync-memories'});
    await configure(sender, relayEndpoint, service.account, a);
    const original = (await localItems(sender)).find(item => item.text === first);
    check(/^m_[a-f0-9]{32}$/.test(original?.id) && original.enabled === true, 'First device did not save an enabled memory');
    const { id } = original;
    const endpoint = '/memory-copies/' + id;
    async function assertRemote(version, text, deleted = false) {
      const response = await request(b, 'GET', endpoint);
      check(response.status === 200, 'Could not inspect the server memory copy');
      const remote = await response.json();
      check(Object.keys(remote).sort().join(',') === 'deleted,id,text,version' &&
        remote.id === id && remote.version === version && remote.text === text && remote.deleted === deleted,
      'Unexpected server copy version, text, deletion state, or payload fields');
    }
    await assertRemote(0, null);
    await compare(sender, id);
    check(await readText(sender, control('local-text')) === first, 'Sender did not review its saved multiline text');
    await reviewAction(sender, 'upload');
    await assertRemote(0, null);
    await confirm(sender, '서버에 메모를 저장했습니다.');
    await assertRemote(1, first);

    const profile = path.join(fixtureRoot, 'memory-sync-peer');
    const temp = path.join(profile, 'temp');
    fs.mkdirSync(temp, { recursive: true });
    peerPort = await reservePort();
    peer = H.spawnApp(exe, ['--profile=' + profile, '--naru-debug-port=' + peerPort,
      '--url=' + syncUrl, '--disable-background-networking'], {
      cwd: path.dirname(exe), stdio: 'ignore', env: { ...env, TEMP: temp, TMP: temp },
    });
    peer.once('exit', code => { peerExit = { code }; });
    peer.once('error', () => { peerExit = { code: null }; });
    const receiver = await peerPage(syncUrl, true);
    await configure(receiver, relayEndpoint, service.account, b);
    check((await localItems(receiver)).length === 0, 'Recipient profile already had memories');
    await compare(receiver, id);
    check(await readText(receiver, control('remote-text')) === first, 'Recipient did not review the uploaded text');
    await reviewAction(receiver, 'receive');
    check((await localItems(receiver)).length === 0, 'Review added a memory before confirmation');
    await confirm(receiver, '이 기기에 메모를 가져왔습니다.');
    await assertLocal(receiver, id, first, false);

    const receiverSettings = await peerPage(settingsUrl);
    await editLocal(receiverSettings, id, second);
    await assertLocal(receiver, id, second, false);
    await compare(receiver, id);
    check(await readText(receiver, control('local-text')) === second &&
      await readText(receiver, control('remote-text')) === first, 'Recipient did not see both versions of its edit');
    await reviewAction(receiver, 'upload');
    await confirm(receiver, '서버에 메모를 저장했습니다.');
    await assertRemote(2, second);

    await compare(sender, id);
    check(await readText(sender, control('local-text')) === first &&
      await readText(sender, control('remote-text')) === second, 'Sender did not see both versions of the recipient edit');
    await reviewAction(sender, 'receive');
    await assertLocal(sender, id, first, true);
    await confirm(sender, '이 기기에 메모를 가져왔습니다.');
    await assertLocal(sender, id, second, true);

    await editLocal(senderSettings, id, localEdit);
    await compare(sender, id);
    check(await readText(sender, control('local-text')) === localEdit &&
      await readText(sender, control('remote-text')) === second, 'Sender did not review the version used for upload');
    await reviewAction(sender, 'upload');
    const observedRace = {
      path: accountPath + endpoint,
      advance: async () => (await request(b, 'PUT', endpoint, { expected_version: 2, text: concurrent })).status,
    };
    race = observedRace;
    await confirm(sender, '서버 사본이 바뀌었습니다.');
    check(observedRace.competitorStatus === 200 && observedRace.staleStatus === 409,
      'The real server did not reject the upload after the competing write');
    await assertRemote(3, concurrent);
    await assertLocal(sender, id, localEdit, true);

    await compare(receiver, id);
    check(await readText(receiver, control('remote-text')) === concurrent, 'Deletion review omitted the current server text');
    await reviewAction(receiver, 'delete');
    await click(receiver, control('cancel'));
    await until('Memory deletion confirmation dismissed', async () => !await ready(receiver, control('confirm')));
    await assertRemote(3, concurrent);
    await reviewAction(receiver, 'delete');
    await confirm(receiver, '서버 사본을 삭제했습니다.');
    await assertRemote(4, null, true);
    await assertLocal(sender, id, localEdit, true);
    await assertLocal(receiver, id, second, false);

    report.memorySync = { isolatedBrowserProfiles: 2, devices: 2, multilineTextPreserved: true,
      confirmedUploadAndImport: true, newImportDisabled: true, existingEnabledStatePreserved: true,
      staleUploadPreservedServerAndLocal: true, cancelKeptServerCopy: true, deletionPreservedBothProfiles: true };
  } finally {
    for (const client of peerClients) client.close();
    try {
      if (peer) {
        if (!peerExit) await H.browserClose(peerPort).catch(() => {});
        try {
          await until('Memory recipient browser closed', () => peerExit, 20_000);
        } catch (error) {
          peer.kill();
          throw error;
        }
        check(peerExit.code === 0, 'Memory recipient exited abnormally');
      }
    } finally {
      try {
        if (relay?.listening) {
          relay.closeAllConnections();
          await new Promise(resolve => relay.close(resolve));
        }
      } finally {
        await service.close();
      }
    }
  }
};
