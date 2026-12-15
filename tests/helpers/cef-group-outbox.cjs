'use strict';

const {check, until} = require('./cef-cdp.cjs');

module.exports = async function groupOutbox({openPage, restart, service, sender, peer, link, httpCall, enabled, report}) {
  const group = {
    kind:'naru_saved_tab_group_v1', name:'주말 자료', title:'', color:'purple',
    tabs:[{url:'https://reading.example.test/two'}, {url:'https://reading.example.test/one'}],
  };
  const {kind, ...local} = group;
  const id = 'fixture-weekend';
  const key = 'naru.savedTabGroups.v1.' + id;
  const remote = transfer => '/objects/naru-tabgroup-' + transfer;
  const read = async transfer => {
    const reply = await httpCall(peer, 'GET', remote(transfer));
    return reply.status === 200 ? reply.json() : null;
  };
  check((await httpCall(peer, 'PUT', remote('prior-group'), {expected_version:0, value:group})).status === 200, 'Group seed failed');
  let page = await openPage('cloud-sync');
  const ready = selector => until('Group control ready: ' + selector, () => enabled(page, selector));
  async function connect() {
    await until('Sync page initialized', async () => await page.evaluate("document.readyState === 'complete'") &&
      await enabled(page, '#sync-group-refresh') && await enabled(page, '#sync-outbox-refresh'));
    await ready('#sync-endpoint');
    await page.typeInto('#sync-endpoint', link.origin);
    await page.typeInto('#sync-account', service.account);
    await page.typeInto('#sync-token', sender);
  }
  const row = (transfer, state) => '[data-outbox-object="naru-tabgroup-' + transfer + '"]' + (state ? '[data-outbox-state="' + state + '"]' : '');
  const has = selector => page.evaluate('!!document.querySelector(' + JSON.stringify(selector) + ')');
  async function approve(selector, transfer) {
    await ready(selector);
    await page.click(selector);
    await ready('#sync-outbox-confirm');
    const shown = await page.evaluate("document.querySelector('#sync-outbox-preview').innerText");
    check(shown.includes('주말 자료') && shown.includes(transfer) && shown.includes(group.tabs[0].url) &&
      shown.indexOf(group.tabs[0].url) < shown.indexOf(group.tabs[1].url), 'Queue preview omitted the destination or changed tab order');
    await page.click('#sync-outbox-confirm');
    await until('New group reservation', () => has(row(transfer)));
  }
  await connect();
  await page.evaluate('chrome.storage.local.set(' + JSON.stringify({[key]:{...local,id,v:1,savedAt:1234}}) + ')');
  await page.click('#sync-group-refresh');
  await page.typeInto('#sync-group-id', 'prior-group');
  await ready('#sync-group-read');
  await page.click('#sync-group-read');
  await ready('#sync-group-queue-delete');
  link.online = false;
  await approve('#sync-group-queue-delete', 'prior-group');
  await page.typeInto('#sync-group-id','weekend');
  await page.evaluate("(()=>{const s=document.querySelector('#sync-group-select');s.value=" + JSON.stringify(key) + ";s.dispatchEvent(new Event('change',{bubbles:true}));})()");
  await approve('#sync-group-queue-upload','weekend');
  await until('Sender offline', () => link.refused > 0, 20_000);
  check(!await read('weekend'), 'Offline group was written prematurely');
  const newer = {...group,name:'다른 기기 수정'};
  await restart(async () => {
    check((await httpCall(peer, 'PUT', remote('prior-group'), {expected_version:1, value:newer})).status === 200, 'Peer edit failed');
    link.online = true;
  });
  await until('Unopened sync page delivers saved group after restart', async () => {
    const copy = await read('weekend');
    return copy?.version === 1 && copy.value?.name === group.name && copy.value?.title === '' &&
      copy.value?.color === group.color && copy.value?.kind === kind && JSON.stringify(copy.value?.tabs) === JSON.stringify(group.tabs);
  }, 65_000);
  page = await openPage('cloud-sync');
  await until('Typed job results', async () => {
    if (!await enabled(page, '#sync-outbox-refresh')) return false;
    await page.click('#sync-outbox-refresh');
    return await has(row('weekend','sent')) && await has(row('prior-group','conflict'));
  }, 20_000);
  const preserved = await read('prior-group');
  check(preserved?.version === 2 && preserved.value?.name === newer.name, 'Stale delete affected a peer edit');
  await connect();
  await page.typeInto('#sync-group-id','weekend');
  await page.click('#sync-group-read');
  await ready('#sync-group-queue-delete');
  await approve('#sync-group-queue-delete','weekend');
  await until('Confirmed versioned group deletion', async () => {
    const gone = await read('weekend');
    return gone?.version === 2 && gone.deleted === true;
  });
  check(await page.evaluate('chrome.storage.local.get(' + JSON.stringify(key) + ').then(o=>o[' + JSON.stringify(key) + ']?.name)') === local.name, 'Removing the server copy changed the saved local group');
  report.groupOutbox = {queuedOffline:2,browserRestarted:true,backgroundUpload:true,tabOrderAndColorPreserved:true,
    staleDeleteMarkedConflict:true,peerEditPreserved:true,reviewedDeleteApplied:true,localGroupPreserved:true};
};
