'use strict';

const {check, until} = require('./cef-cdp.cjs');

module.exports = async function shortcutOutbox({openPage, restart, service, sender, peer, link, httpCall, enabled, report}) {
  const key = 'naru.newtab.shortcuts.v1';
  const objectId = 'naru-newtab-shortcuts-v1';
  const legacyPath = '/objects/' + objectId, path = '/newtab-shortcuts';
  const local = [
    {id:'trip', title:'일정표', url:'https://plan.example.test/'},
    {id:'train', title:'열차 🚆', url:'https://train.example.test/time#evening'},
  ];
  const value = {kind:'naru_newtab_shortcuts_v1', links:local.map(({title,url})=>({title,url}))};
  const legacy = {kind:'naru_bookmark_v1', title:'보존할 북마크', url:'https://legacy.example.test/'};
  const copy = async (resource=path) => {
    const reply = await httpCall(peer,'GET',resource);
    check(reply.status === 200, 'Cannot read fixture copy');
    return reply.json();
  };
  check((await httpCall(peer,'PUT',legacyPath,{expected_version:0,value:legacy})).status === 200, 'Cannot seed legacy object');
  let page;
  const ready = selector => until('Shortcut control ready: ' + selector, () => enabled(page, selector));
  async function connect() {
    page = await openPage('cloud-sync');
    await until('Sync initialized', async () => await page.evaluate("document.readyState === 'complete'") &&
      await enabled(page, '#sync-outbox-refresh') && await enabled(page, '#sync-group-refresh'));
    await ready('#sync-endpoint');
    await page.typeInto('#sync-endpoint',link.origin);
    await page.typeInto('#sync-account',service.account);
    await page.typeInto('#sync-token',sender);
  }
  async function approve(action) {
    const selector = '#sync-shortcuts-queue-' + action;
    await ready(selector);
    await page.click(selector);
    await ready('#sync-outbox-confirm');
    const shown = await page.evaluate("document.querySelector('#sync-outbox-preview-content').innerText");
    check(shown.includes(local[0].title) && shown.includes(local[1].title) && shown.includes(local[0].url) &&
      shown.indexOf(local[0].url) < shown.indexOf(local[1].url), 'Shortcut review omitted or reordered links');
    await page.click('#sync-outbox-confirm');
    await until('Shortcut reservation accepted', () => page.evaluate("document.querySelector('#sync-outbox-preview').hidden && document.querySelector('#sync-outbox-status').textContent.includes('예약했습니다')"));
  }
  await connect();
  await page.evaluate('chrome.storage.local.set(' + JSON.stringify({[key]:local}) + ')');
  link.online = false;
  await approve('upload');
  await until('Delivery attempted on disconnected link', () => link.refused > 0, 20_000);
  check((await copy()).version === 0, 'Unconfirmed or offline upload modified the server');
  link.online = true;
  await until('Shortcut upload resumed on reconnect', async () => {
    const current = await copy();
    return current.version === 1 && current.value?.kind === value.kind && JSON.stringify(current.value.links) === JSON.stringify(value.links);
  }, 65_000);
  await ready('#sync-shortcuts-read');
  await page.click('#sync-shortcuts-read');
  await ready('#sync-shortcuts-queue-delete');
  link.online = false;
  await approve('delete');
  const replacement = {...value,links:[{title:'다른 기기',url:'https://peer.example.test/'}]};
  await restart(async () => {
    check((await httpCall(peer,'PUT',path,{expected_version:1,value:replacement})).status === 200, 'Cannot update peer shortcuts');
    link.online = true;
  });
  await connect();
  const conflict = '[data-outbox-object="' + objectId + '"][data-outbox-state="conflict"]';
  await until('Old shortcut deletion marked conflicted', async () => {
    await page.click('#sync-outbox-refresh');
    return page.evaluate('!!document.querySelector(' + JSON.stringify(conflict) + ')');
  }, 20_000);
  const latest = await copy(), independent = await copy(legacyPath);
  check(!latest.deleted && latest.version === 2 && latest.value.links[0].url === replacement.links[0].url, 'Peer edit lost');
  check(independent.version === 1 && independent.value.title === legacy.title, 'Legacy object changed');
  const remaining = await page.evaluate('chrome.storage.local.get(' + JSON.stringify(key) + ').then(x=>x[' + JSON.stringify(key) + '])');
  check(remaining.length === local.length && remaining.every((item,i)=>item.id === local[i].id && item.url === local[i].url), 'Local shortcuts changed');
  report.shortcutOutbox = {queuedOffline:2,uploadedOnReconnect:true,orderAndTitlesPreserved:true,browserRestarted:true,
    staleDeleteMarkedConflict:true,peerEditPreserved:true,localShortcutsPreserved:true,sameNamedLegacyObjectPreserved:true};
};
