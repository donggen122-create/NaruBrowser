'use strict';

const http = require('node:http');
const path = require('node:path');
const fs = require('node:fs/promises');
const {once} = require('node:events');
const fixture = require('./cef-service-fixture.cjs');
const {check, until} = require('./cef-cdp.cjs');

// Only the sending profile uses this loopback relay. The second device can still edit its own account.
async function linkTo(service) {
  const link = {online:true, refused:0};
  const relay = http.createServer((request, response) => {
    if (!link.online) { link.refused++; request.destroy(); return; }
    const upstream = http.request(service.origin + request.url, {
      method:request.method, headers:{...request.headers, host:new URL(service.origin).host},
    }, incoming => { response.writeHead(incoming.statusCode, incoming.headers); incoming.pipe(response); });
    upstream.on('error', () => response.destroy());
    request.pipe(upstream);
  });
  relay.listen(0, '127.0.0.1');
  await once(relay, 'listening');
  link.origin = 'http://127.0.0.1:' + relay.address().port;
  link.close = () => { relay.closeAllConnections(); return new Promise(resolve => relay.close(resolve)); };
  return link;
}

module.exports = async function bookmarkOutbox(openPage, restart, project, profile, report, collection = "bookmarks") {
  const service = await fixture.start(project, path.join(profile, collection + '-outbox-service'));
  let link;
  const account = service.origin + '/v1/accounts/' + service.account;
  const httpCall = (token, method, tail, body) => fetch(account + tail, {
    method, headers:fixture.auth(token), body:body === undefined ? undefined : JSON.stringify(body),
  });
  async function register(id) {
    const token = fixture.secret();
    check((await httpCall(service.token, 'PUT', '/devices/' + id, {label:id,device_secret:token})).status === 201, 'Device setup failed');
    return id + '.' + token;
  }
  const q = JSON.stringify;
  const enabled = (page, id) => page.evaluate('!!document.querySelector(' + q(id + ':enabled') + ')?.getClientRects().length');
  try {
    link = await linkTo(service);
    const sender = await register('sender'), peer = await register('peer');
    const scenario = {groups: require('./cef-group-outbox.cjs'), shortcuts: require('./cef-shortcut-outbox.cjs')}[collection];
    if (scenario) return await scenario({openPage, restart, service, sender, peer, link, httpCall, enabled, report});
    const original = {kind:'naru_bookmark_v1',title:'이전 이름',url:'https://example.test/existing'};
    const newer = {...original,title:'다른 기기에서 수정'};
    const target = '/objects/existing';
    check((await httpCall(peer,'PUT',target,{expected_version:0,value:original})).status === 200, 'Could not seed the server copy');
    const settings = await openPage('settings');
    const denied = await settings.evaluate("fetch('https://naru-api.localhost/v1/bookmark-outbox',{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify({type:'naru_bookmark_outbox',operation:'list'})}).then(r=>r.status)");
    check(denied === 403, 'A different settings surface read the outbox');
    await settings.evaluate("chrome.bookmarks.create({title:'여행 서류'}).then(f=>chrome.bookmarks.create({parentId:f.id,title:'준비물',url:'https://example.test/checklist'}))");
    let page = await openPage('cloud-sync');
    await until('Bookmark sync form ready', () => enabled(page,'#sync-endpoint'));
    await page.typeInto('#sync-endpoint', link.origin);
    await page.typeInto('#sync-account', service.account);
    await page.typeInto('#sync-token', sender);
    await page.typeInto('#sync-object', 'existing');
    await page.click('#sync-read');
    await until('Versioned server bookmark ready for deletion', () => enabled(page,'#sync-outbox-delete'));
    link.online = false;
    await page.click('#sync-outbox-delete');
    await until('Deletion preview', () => enabled(page,'#sync-outbox-confirm'));
    await page.click('#sync-outbox-confirm');
    const row = object => '[data-outbox-job][data-outbox-object=' + q(object) + ']';
    await until('Queued conditional delete listed', () => page.evaluate('!!document.querySelector(' + q(row('existing')) + ')'));
    await page.typeInto('#sync-object','new-folder');
    await page.evaluate("(()=>{const s=document.querySelector('#sync-folders');const opt=[...s.options].find(o=>o.textContent.includes('여행 서류'));if(!opt)throw Error('Missing local folder');s.value=opt.value;s.dispatchEvent(new Event('change',{bubbles:true}));})()");
    await page.click('#sync-outbox-folder');
    await until('Folder queue preview', () => enabled(page,'#sync-outbox-confirm'));
    check((await page.evaluate("document.querySelector('#sync-outbox-preview').textContent")).includes('https://example.test/checklist'),
      'Folder preview omitted the address that would be uploaded');
    await page.click('#sync-outbox-confirm');
    await until('New folder queued', () => page.evaluate('!!document.querySelector(' + q(row('new-folder')) + ')'));
    await until('Sender offline delivery attempt', () => link.refused > 0, 20_000);
    check((await httpCall(peer,'GET','/objects/new-folder')).status === 404, 'An offline folder reached the server');
    await restart(async () => {
      const bytes = await fs.readFile(path.join(profile,'naru','bookmark-outbox.dpapi'));
      check(bytes.length > 0 && !bytes.includes(Buffer.from(sender)) && !bytes.includes(Buffer.from('https://example.test/checklist')),
        'The pending queue stored the fixture token or bookmark in plaintext');
      check((await httpCall(peer,'PUT',target,{expected_version:1,value:newer})).status === 200, 'The peer could not edit the saved bookmark');
      link.online = true;
    });
    await until('Background delivery after restart with settings closed', async () => {
      const r = await httpCall(peer,'GET','/objects/new-folder');
      if (r.status !== 200) return false;
      const copy = await r.json();
      return copy.version === 1 && copy.value.title === '여행 서류' && copy.value.children.some(c => c.url === 'https://example.test/checklist');
    }, 65_000);
    page = await openPage('cloud-sync');
    await until('Terminal states visible', async () => {
      if (!await enabled(page,'#sync-outbox-refresh')) return false;
      await page.click('#sync-outbox-refresh');
      return page.evaluate('Boolean(document.querySelector(' + q(row('existing') + '[data-outbox-state=conflict]') + ') && document.querySelector(' + q(row('new-folder') + '[data-outbox-state=sent]') + '))');
    }, 20_000);
    const preserved = await (await httpCall(peer,'GET',target)).json();
    check(!preserved.deleted && preserved.version === 2 && preserved.value.title === newer.title,
      'Stale queued deletion affected the peer edit');
    report.bookmarkOutbox = {queuedOffline:2, browserRestarted:true, remoteDevices:2, queuedFileSealed:true,
      backgroundFolderDelivered:true, staleDeleteMarkedConflict:true, peerEditPreserved:true, unrelatedSurfaceDenied:true};
  } finally {
    if (link) await link.close();
    await service.close();
  }
};
