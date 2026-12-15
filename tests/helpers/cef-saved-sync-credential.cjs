'use strict';

const http = require('node:http');
const {once} = require('node:events');
const fs = require('node:fs/promises');
const path = require('node:path');
const fixture = require('./cef-service-fixture.cjs');
const {check, until} = require('./cef-cdp.cjs');

module.exports = async function savedSyncCredential(openPage, restart, project, profile, report) {
  const service = await fixture.start(project, path.join(profile, 'saved-sync-credential-service'));
  const accountPath = '/v1/accounts/' + service.account;
  const request = (token, method, suffix, body) => fetch(service.origin + accountPath + suffix, {
    method, headers:fixture.auth(token), body:JSON.stringify(body),
  });
  async function register(id) {
    const secret = fixture.secret();
    const response = await request(service.token, 'PUT', '/devices/' + id, {label:id, device_secret:secret});
    check(response.status === 201, 'Saved credential fixture device registration failed');
    return id + '.' + secret;
  }

  const requests = [];
  const relay = http.createServer((incoming, reply) => {
    requests.push({method:incoming.method, path:incoming.url});
    const upstream = http.request(service.origin + incoming.url, {
      method:incoming.method, headers:{...incoming.headers, host:new URL(service.origin).host},
    }, response => {
      reply.writeHead(response.statusCode, response.headers);
      response.pipe(reply);
    });
    upstream.on('error', () => reply.destroy());
    incoming.pipe(upstream);
  });

  const tokenField = '#sync-token';
  const accountField = '#sync-account';
  const statusCheck = '#sync-credential-check';
  const use = '#sync-credential-use';
  const forget = '#sync-credential-forget';
  const confirm = '#sync-credential-confirm';
  const fetchButton = '#sync-changes-fetch';
  let endpoint, page;
  const enabled = selector => page.evaluate('!!document.querySelector(' + JSON.stringify(selector + ':enabled') + ')?.getClientRects().length');
  async function click(selector) {
    await until('Saved credential control ready ' + selector, () => enabled(selector));
    await page.click(selector);
  }
  const value = () => page.evaluate("document.querySelector('#sync-token').value");
  async function connect() {
    page = await openPage('cloud-sync');
    await until('Cloud sync form initialized', async () => await page.evaluate("document.readyState === 'complete'") &&
      await enabled('#sync-group-refresh') && await enabled('#sync-outbox-refresh') && await enabled('#sync-endpoint'));
    await page.typeInto('#sync-endpoint', endpoint);
    await page.typeInto(accountField, service.account);
  }
  async function fetchChange(id, title) {
    const before = requests.length;
    await click(fetchButton);
    const row = '#sync-changes-list [data-change-id="' + id + '"]';
    await until('Authorized request reads fixture change ' + id, async () => await enabled(fetchButton) &&
      await page.evaluate(`document.querySelector(${JSON.stringify(row)})?.textContent.includes(${JSON.stringify(title)})`));
    check(requests.slice(before).some(entry => entry.method === 'GET' && entry.path.startsWith(accountPath + '/changes')),
      'Changes were not fetched from the fixture account');
  }
  async function expectNativeDenial(accountId, reference) {
    const before = requests.length;
    const command = {type:'naru_device_request', endpoint, account_id:accountId, token:reference,
      operation:'object_changes', body:{after:0}};
    const denied = await page.evaluate(`window.naruApi.command(${JSON.stringify(command)}).then(reply =>
      reply.ok === false || reply.status === 401 || reply.status === 403)`);
    check(denied && requests.length === before, 'Invalid saved credential reached the remote fixture');
  }

  try {
    relay.listen(0, '127.0.0.1');
    await once(relay, 'listening');
    endpoint = 'http://127.0.0.1:' + relay.address().port;
    const reader = await register('credential-reader');
    const peer = await register('credential-peer');
    const readerSecret = reader.split('.')[1];
    async function seed(id, title) {
      const reply = await request(peer, 'PUT', '/objects/' + id, {expected_version:0,
        value:{kind:'naru_bookmark_v1', title, url:'https://saved-credential.example.test/' + id}});
      check(reply.status === 200, 'Could not seed a saved credential change');
    }
    await seed('credential-before', '기기 토큰으로 볼 변경');

    await connect();
    await page.typeInto(tokenField, reader);
    await click(statusCheck);
    await click('#sync-credential-save');
    await until('Saved credential available for local use', () => enabled(use));
    await page.evaluate("chrome.bookmarks.create({title:'예약 전송 예시',url:'https://saved-credential.example.test/queue'})");
    const credentialFile = path.join(profile, 'naru', 'sync-credentials.dpapi');
    await restart(async () => {
      const bytes = await fs.readFile(credentialFile);
      check(bytes.length > 0 && ['utf8','utf16le'].every(encoding =>
        !bytes.includes(Buffer.from(reader, encoding)) && !bytes.includes(Buffer.from(readerSecret, encoding))),
      'The fixture credential appeared in plaintext in the protected file');
    });

    await connect();
    check(await value() === '', 'The sync form loaded a credential without explicit activation');
    await click(statusCheck);
    await click(use);
    const reference = await until('Sync form activates an opaque credential reference', async () => {
      const current = await value();
      return /^saved:[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}$/i.test(current) && current;
    });
    const cleanSurfaces = await page.evaluate(`chrome.storage.local.get(null).then(items => {
      const surfaces = JSON.stringify([items, localStorage, sessionStorage, document.documentElement.outerHTML,
        Array.from(document.querySelectorAll('input, textarea'), field => field.value)]);
      return !surfaces.includes(${JSON.stringify(readerSecret)});
    })`);
    check(cleanSurfaces, 'The fixture credential appeared in page state or extension storage');
    check(requests.length === 0, 'Local save, check, or activation contacted the remote fixture');
    await fetchChange('credential-before', '기기 토큰으로 볼 변경');

    await page.typeInto('#sync-object', 'credential-queued');
    await page.evaluate(`(() => {
      const select = document.querySelector('#sync-bookmarks');
      const choice = [...select.options].find(option => option.textContent.includes('예약 전송 예시'));
      if (!choice) throw new Error('Missing fixture bookmark');
      select.value = choice.value;
      select.dispatchEvent(new Event('change', {bubbles:true}));
    })()`);
    await click('#sync-outbox-bookmark');
    await click('#sync-outbox-confirm');
    await until('Outbox delivered using the active saved credential', async () => {
      const response = await request(peer, 'GET', '/objects/credential-queued');
      if (response.status !== 200) return false;
      const copy = await response.json();
      return copy.version === 1 && copy.value.title === '예약 전송 예시';
    }, 20_000);
    const afterFirstFetch = requests.length;
    const wrongAccount = 'credential-wrong-account';
    await page.typeInto(accountField, wrongAccount);
    await click(statusCheck);
    await until('No saved credential is usable for the other account', async () => await enabled(statusCheck) && !await enabled(use));
    await expectNativeDenial(wrongAccount, reference);
    await page.typeInto(accountField, service.account);
    await click(statusCheck);
    await click(use);
    const lastReference = await until('Original account credential is usable', async () => {
      const current = await value();
      return current.startsWith('saved:') && current;
    });

    await click(forget);
    await click('#sync-credential-cancel');
    await until('Cancel keeps the local credential', async () => await enabled(forget) && !await enabled(confirm));
    await click(forget);
    await click(confirm);
    await until('Forgotten credential cannot be activated', async () => await enabled(statusCheck) &&
      !await enabled(use) && !await enabled(confirm));
    await expectNativeDenial(service.account, lastReference);
    check(requests.length === afterFirstFetch, 'Local check, cancel, forget, or refusal contacted the remote fixture');

    await seed('credential-after', '직접 입력한 기기 토큰으로 볼 변경');
    await page.typeInto(tokenField, reader);
    await fetchChange('credential-after', '직접 입력한 기기 토큰으로 볼 변경');
    report.savedSyncCredential = {browserRestarted:true, protectedFileHasNoPlaintext:true, opaqueReferenceActivated:true,
      tokenAbsentFromPageAndStorage:true, wrongAccountDenied:true, staleReferenceDenied:true,
      outboxDeliveredUsingSavedCredential:true, cancelKeptCredential:true, localControlsSentNoRequests:true, manualTokenStillWorks:true};
  } finally {
    try {
      if (relay.listening) {
        relay.closeAllConnections();
        await new Promise(resolve => relay.close(resolve));
      }
    } finally {
      await service.close();
    }
  }
};
