'use strict';

const H = require('./cef-cdp.cjs');
const {check, until} = H;

module.exports = async function shortcutTransfer({sender, receiver, peerPort, pageUrl, service, request, a, b, report}) {
  const storage = 'naru.newtab.shortcuts.v1';
  const shared = 'https://example.test/shared';
  const links = [
    {id:'shared-src', title:'보낸 쪽 이름', url:shared},
    {id:'route-src', title:'일정표', url:'https://example.test/plan#서울'},
    {id:'info-src', title:'자료', url:'https://example.test/info?a=1'},
  ].map(item => ({...item, url:new URL(item.url).href}));
  const existing = [{id:'keep',title:'내 이름',url:shared}, {id:'local',title:'기기 전용',url:'https://example.test/local'}];
  const wire = links.map(({title,url}) => ({title,url}));
  const suffix = '/newtab-shortcuts';
  const status = '#sync-shortcuts-status';
  const confirm = '#sync-shortcuts-confirm';
  const q = JSON.stringify;
  const enabled = (page, selector) => page.evaluate('!!document.querySelector(' + q(selector + ':enabled') + ')?.getClientRects().length');
  const entries = page => page.evaluate('chrome.storage.local.get(' + q(storage) + ').then(r => r[' + q(storage) + '])');
  async function configure(page, token, items) {
    await page.evaluate('chrome.storage.local.set(' + q({[storage]:items}) + ')');
    await page.typeInto('#sync-endpoint', service.origin);
    await page.typeInto('#sync-account', service.account);
    await page.typeInto('#sync-token', token);
  }
  const readRemote = () => request(b, 'GET', suffix);
  const prepare = async (page, action) => {
    const selector = '#sync-shortcuts-' + action;
    await until(action + ' available', () => enabled(page, selector));
    await page.click(selector);
    await until(action + ' preview available', () => enabled(page, confirm));
  };
  await configure(sender, a, links);
  await configure(receiver, b, existing);
  await prepare(sender, 'upload');
  const preview = await sender.evaluate("document.querySelector('#sync-shortcuts-preview').textContent");
  check(wire.every(item => preview.includes(item.title)), 'Upload preview omitted a shortcut');
  const empty = await (await readRemote()).json();
  check(empty.version === 0 && empty.value === null, 'Upload preview wrote to the server');
  const rival = {kind:'naru_newtab_shortcuts_v1',links:[{title:'다른 기기',url:'https://example.test/other'}]};
  check((await request(b, 'PUT', suffix, {expected_version:0,value:rival})).ok, 'Could not seed a concurrent update');
  await sender.click(confirm);
  await until('Stale shortcut upload reported', () => sender.evaluate('(/바뀌|변경|충돌|다시/).test(document.querySelector(' + q(status) + ').textContent) && !document.querySelector("#sync-shortcuts-upload").disabled'));
  check((await (await readRemote()).json()).value.links[0].title === '다른 기기', 'Stale upload overwrote the competing change');
  await prepare(sender, 'upload');
  await sender.click(confirm);
  await until('Confirmed shared shortcut copy', async () => {
    const copy = await (await readRemote()).json();
    return copy.version === 2 && copy.value.kind === rival.kind && copy.value.links.length === wire.length &&
      copy.value.links.every((item,i) => item.title === wire[i].title && item.url === wire[i].url && !('id' in item));
  });
  await prepare(receiver, 'read');
  const beforeSave = await entries(receiver);
  check(beforeSave.length === existing.length && existing.every((item,i) => item.id === beforeSave[i].id && item.url === beforeSave[i].url && item.title === beforeSave[i].title), 'Read preview changed local shortcuts');
  await receiver.click(confirm);
  const merged = await until('Recipient has all missing shortcuts', async () => {
    const saved = await entries(receiver);
    return saved?.length === 4 && saved;
  });
  check(existing.every((item,i) => merged[i].title === item.title && merged[i].url === item.url && merged[i].id === item.id), 'Merge changed existing local shortcuts');
  check(links.slice(1).every((item,i) => merged[i+2].url === item.url && merged[i+2].title === item.title && merged[i+2].id !== item.id), 'Merge changed incoming order, names, URLs or reused a sender id');
  const newTabUrl = pageUrl.replace('cloud-sync.html','newtab.html');
  await H.openTab(peerPort, newTabUrl);
  const start = (await H.attach(peerPort, t => t.url === newTabUrl, 'Recipient new tab')).cdp;
  try {
    await until('Merged shortcuts on the recipient new tab', () => start.evaluate('JSON.stringify(Array.from(document.querySelectorAll("[data-role=shortcut-open]"),e=>e.textContent))===' + q(q(merged.map(item=>item.title)))));
  } finally { start.close(); }
  await receiver.send('Page.bringToFront');
  await prepare(receiver, 'delete');
  await receiver.click(confirm);
  await until('Server copy deleted', async () => (await (await readRemote()).json()).deleted === true);
  const after = await entries(receiver), original = await entries(sender);
  check(q(after) === q(merged) && original.length === links.length && original.every((item,i) => item.id === links[i].id && item.title === links[i].title && item.url === links[i].url), 'Server deletion changed local shortcuts');
  report.shortcutTransfer = {isolatedProfiles:2, devices:2, uploaded:3, addedToRecipient:2, preservedLocalTitlesAndOrder:true, renderedOnNewTab:true, staleUploadRejected:true, deletionPreservedBothProfiles:true};
};
