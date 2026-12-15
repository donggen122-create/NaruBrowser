'use strict';

const http = require('node:http');
const {once} = require('node:events');
const path = require('node:path');
const {isDeepStrictEqual} = require('node:util');
const fixture = require('./cef-service-fixture.cjs');
const {check, until} = require('./cef-cdp.cjs');

module.exports = async function autoSync(openPage, restart, project, profile, report) {
  const service = await fixture.start(project, path.join(profile, 'auto-sync-service'));
  const accountPath = '/v1/accounts/' + service.account;
  const request = (token, method, suffix, body) => fetch(service.origin + accountPath + suffix, {
    method, headers:fixture.auth(token), body:JSON.stringify(body),
  });
  async function register(id) {
    const secret = fixture.secret();
    const response = await request(service.token, 'PUT', '/devices/' + id, {label:id, device_secret:secret});
    check(response.status === 201, 'Auto-sync fixture device registration failed');
    return id + '.' + secret;
  }

  const traffic = [];
  let offline = false;
  const relay = http.createServer((incoming, reply) => {
    traffic.push({method:incoming.method, path:incoming.url});
    if (offline) { incoming.destroy(); return; }
    const upstream = http.request(service.origin + incoming.url, {
      method:incoming.method, headers:{...incoming.headers, host:new URL(service.origin).host},
    }, response => {
      reply.writeHead(response.statusCode, response.headers);
      response.pipe(reply);
    });
    upstream.on('error', () => reply.destroy());
    incoming.pipe(upstream);
  });

  const site = 'https://auto-sync.example.test/';
  const bookmarkId = 'auto-sync-bookmark';
  const transfer = 'auto-sync-reading';
  const groupId = 'naru-tabgroup-' + transfer;
  const localGroupId = 'auto-sync-local-group';
  const groupKey = 'naru.savedTabGroups.v1.' + localGroupId;
  const initialBookmark = {title:'자동 동기화 북마크', url:site + 'first'};
  const updatedBookmark = {title:'다른 기기의 북마크 수정', url:site + 'second'};
  const localEdit = {title:'이 기기의 북마크 수정', url:site + 'local'};
  const remoteEdit = {title:'충돌한 서버 북마크', url:site + 'remote'};
  const urls = (...parts) => parts.map(part => ({url:site + part}));
  const initialGroup = {name:'자동 동기화 그룹', title:'읽기', color:'purple', tabs:urls('a','b')};
  const updatedGroup = {...initialGroup, title:'다른 기기의 탭 순서', color:'green', tabs:urls('b','a','c')};
  const revivedGroup = {...updatedGroup, title:'다시 연결한 저장 그룹', color:'orange', tabs:urls('c','b')};
  const groupKind = 'naru_saved_tab_group_v1';
  const bookmarkKind = 'naru_bookmark_v1';
  const groupContent = ({name,title,color,tabs}) => ({name,title,color,tabs:tabs.map(({url}) => ({url}))});
  let endpoint, resultKey, page, settings;
  const enabled = selector => page.evaluate('!!document.querySelector(' + JSON.stringify(selector + ':enabled') + ')?.getClientRects().length');
  async function click(selector) {
    try { await until('Auto-sync control ready ' + selector, () => enabled(selector)); }
    catch (error) {
      const diagnostic = await page.evaluate(`({
        label:document.querySelector('#sync-auto-status')?.textContent,
        credential:document.querySelector('#sync-credential-current')?.textContent,
        check:document.querySelector('#sync-auto-check')?.disabled,
        enable:document.querySelector('#sync-auto-enable')?.disabled,
        disable:document.querySelector('#sync-auto-disable')?.disabled
      })`);
      throw new Error(error.message + ' ' + JSON.stringify(diagnostic));
    }
    await page.click(selector);
  }
  async function connect() {
    page = await openPage('cloud-sync');
    await until('Auto-sync form initialized', async () => await page.evaluate("document.readyState === 'complete'") &&
      await enabled('#sync-group-refresh') && await enabled('#sync-outbox-refresh') && await enabled('#sync-endpoint'));
    await page.typeInto('#sync-endpoint', endpoint);
    await page.typeInto('#sync-account', service.account);
  }
  async function choose(selector, id) {
    await until('Expected local sync candidate is available', () => page.evaluate(`Array.from(document.querySelector(${JSON.stringify(selector)}).options)
      .some(option => option.value === ${JSON.stringify(id)})`));
    await page.evaluate(`(() => {
      const field = document.querySelector(${JSON.stringify(selector)});
      field.value = ${JSON.stringify(id)};
      field.dispatchEvent(new Event('change', {bubbles:true}));
    })()`);
  }
  const status = () => page.evaluate('window.naruApi.command(' + JSON.stringify({type:'naru_sync_credential',
    operation:'auto_status', endpoint, account_id:service.account}) + ')');
  const alarm = () => settings.evaluate("chrome.alarms.get('naru-auto-sync').then(alarm => alarm ?? null)");
  const result = () => settings.evaluate(`chrome.storage.local.get(${JSON.stringify(resultKey)}).then(items => items[${JSON.stringify(resultKey)}] ?? null)`);
  const liveTabs = () => settings.evaluate(`chrome.tabs.query({}).then(tabs => tabs.map(({id,windowId,index,groupId,url}) =>
    ({id,windowId,index,groupId,url})).sort((a,b) => a.id - b.id))`);
  async function closeSyncTabs() {
    await settings.send('Page.bringToFront');
    await settings.evaluate(`chrome.tabs.query({}).then(tabs => {
      const ids = tabs.filter(tab => tab.url?.split(/[?#]/,1)[0] === chrome.runtime.getURL('cloud-sync.html')).map(tab => tab.id);
      return ids.length && chrome.tabs.remove(ids);
    })`);
    page = null;
  }

  try {
    relay.listen(0, '127.0.0.1');
    await once(relay, 'listening');
    endpoint = 'http://127.0.0.1:' + relay.address().port;
    resultKey = 'naru.autoSync.result.' + JSON.stringify([endpoint, service.account]);
    const reader = await register('auto-reader');
    const peer = await register('auto-peer');
    async function write(id, version, kind, contents) {
      const reply = await request(peer, 'PUT', '/objects/' + id, {expected_version:version, value:{kind, ...contents}});
      check(reply.status === 200 && (await reply.json()).version === version + 1, 'Could not write an auto-sync fixture copy');
    }
    async function read(id) {
      const reply = await request(peer, 'GET', '/objects/' + id);
      check(reply.status === 200, 'Could not read an auto-sync fixture copy');
      return reply.json();
    }
    await write(bookmarkId, 0, bookmarkKind, initialBookmark);
    await write(groupId, 0, groupKind, initialGroup);
    settings = await openPage('settings');
    const bookmark = await settings.evaluate('chrome.bookmarks.create(' + JSON.stringify(initialBookmark) + ')');
    await settings.evaluate('chrome.storage.local.set(' + JSON.stringify({
      [groupKey]:{v:1,id:localGroupId,savedAt:1234,...initialGroup},
    }) + ')');
    async function checkLocal(expectedBookmark, expectedGroup) {
      const actual = await settings.evaluate(`Promise.all([chrome.bookmarks.get(${JSON.stringify(bookmark.id)}).then(matches => matches[0]),
        chrome.storage.local.get(${JSON.stringify(groupKey)}).then(items => items[${JSON.stringify(groupKey)}])])`);
      const [localBookmark, group] = actual;
      check(localBookmark?.id === bookmark.id && localBookmark.parentId === bookmark.parentId && localBookmark.index === bookmark.index &&
        localBookmark.title === expectedBookmark.title && localBookmark.url === expectedBookmark.url &&
        group?.id === localGroupId && isDeepStrictEqual(groupContent(group), expectedGroup),
        'Automatic sync changed a fixture identity, location, value, or saved tab order');
    }
    const feedRequests = offset => traffic.slice(offset).filter(entry => entry.method === 'GET' && entry.path.startsWith(accountPath + '/changes'));
    async function rebootWithSyncPageClosed(mutate) {
      await closeSyncTabs();
      let since, offset;
      await restart(async () => {
        await mutate();
        since = Date.now();
        offset = traffic.length;
      });
      settings = await openPage('settings');
      const snapshot = await liveTabs();
      check(snapshot.every(tab => !tab.url?.includes('/cloud-sync.html') && !tab.url?.startsWith(site)),
        'A sync or fixture content tab opened during startup');
      return {since, offset, snapshot};
    }
    async function waitForWorker(phase, grantId, updated, review, timeout = 35_000) {
      await until('Background worker records the expected automatic check', async () => {
        const current = await result();
        return current?.grant_id === grantId && current.checkedAt >= phase.since &&
          current.updated === updated && current.review === review && !current.error;
      }, timeout, timeout > 35_000 ? 1500 : 100);
      check(feedRequests(phase.offset).length > 0, 'Background worker did not read the fixture changes endpoint');
      check(isDeepStrictEqual(await liveTabs(), phase.snapshot), 'Background sync changed existing tabs');
    }

    await connect();
    await page.typeInto('#sync-token', reader);
    await click('#sync-credential-check');
    await click('#sync-credential-save');
    await click('#sync-credential-use');
    await until('Saved device token is activated', () => page.evaluate("document.querySelector('#sync-token').value.startsWith('saved:')"));
    await page.typeInto('#sync-object', bookmarkId);
    await click('#sync-follow-prepare');
    await choose('#sync-follow-select', bookmark.id);
    await click('#sync-follow-confirm');
    await until('Bookmark binding persisted', () => page.evaluate(`!!document.querySelector('[data-follow-id="${bookmarkId}"][data-follow-version="1"]')`));
    await page.typeInto('#sync-group-id', transfer);
    await click('#sync-group-refresh');
    await choose('#sync-group-select', groupKey);
    await click('#sync-group-follow-prepare');
    await click('#sync-group-follow-bind');
    await until('Group binding persisted', () => page.evaluate(`!!document.querySelector('[data-group-follow-id="${groupId}"][data-group-follow-version="1"]')`));
    await page.evaluate("location.hash = 'sync-auto'");
    await click('#sync-auto-check');
    await click('#sync-auto-enable');
    const grant = await until('Automatic sync is enabled', async () => {
      const current = await status();
      return current?.ok && current.saved && current.enabled && current.grant_id && current;
    });

    const first = await rebootWithSyncPageClosed(async () => {
      await write(bookmarkId, 1, bookmarkKind, updatedBookmark);
      await write(groupId, 1, groupKind, updatedGroup);
    });
    await waitForWorker(first, grant.grant_id, 2, 0);
    await checkLocal(updatedBookmark, updatedGroup);
    await until('Periodic automatic check scheduled', () => alarm());

    await settings.evaluate('chrome.bookmarks.update(' + JSON.stringify(bookmark.id) + ', ' + JSON.stringify(localEdit) + ')');
    const conflict = {since:Date.now(), offset:traffic.length, snapshot:await liveTabs()};
    await write(bookmarkId, 2, bookmarkKind, remoteEdit);
    const deleted = await request(peer, 'DELETE', '/objects/' + groupId, {expected_version:2});
    check(deleted.status === 200, 'Could not delete fixture group');
    await waitForWorker(conflict, grant.grant_id, 0, 2, 165_000);
    await checkLocal(localEdit, updatedGroup);
    const kept = await read(bookmarkId);
    const tombstone = await read(groupId);
    check(kept.version === 3 && isDeepStrictEqual(kept.value, {kind:bookmarkKind,...remoteEdit}) &&
      tombstone.version === 3 && tombstone.deleted === true, 'Automatic sync changed a remote conflict or tombstone');

    await connect();
    await click('#sync-auto-check');
    await click('#sync-credential-check');
    await click('#sync-credential-use');
    await until('Saved device active for reviewing results', () => page.evaluate("document.querySelector('#sync-token').value.startsWith('saved:')"));
    await click('[data-auto-review="' + bookmarkId + '"]');
    await until('Automatic bookmark conflict opens both copies', () => page.evaluate(`document.querySelector('#sync-follow-local-copy').textContent.includes(${JSON.stringify(localEdit.title)}) && document.querySelector('#sync-follow-remote-copy').textContent.includes(${JSON.stringify(remoteEdit.title)})`));
    await click('[data-auto-review="' + groupId + '"]');
    await until('Automatic group deletion opens the retained local copy', () => page.evaluate(`document.querySelector('#sync-group-follow-local').textContent.includes(${JSON.stringify(updatedGroup.name)}) && document.querySelector('#sync-group-follow-remote').textContent.includes('삭제')`));
    await page.evaluate("location.hash = 'sync-auto'");
    const beforeLoss = await result();
    const offset = traffic.length;
    offline = true;
    await click('#sync-auto-receive');
    const failed = await until('Disconnected check keeps the last successful check and both comparisons', async () => {
      const row = await result();
      return row?.error && row.checkedAt > beforeLoss.checkedAt && row.lastSuccessAt === beforeLoss.checkedAt &&
        row.review === 2 && row.reviewItems?.length === 2 && row;
    });
    await until('Offline result offers both previous reviews and the last success', () => page.evaluate(
      "document.querySelector('#sync-auto-result').textContent.includes('마지막 성공') && " +
      "document.querySelectorAll('#sync-auto-reviews [data-auto-review]').length === 2"));
    await checkLocal(localEdit, updatedGroup);
    check(feedRequests(offset).length > 0, 'Offline receive did not try the selected server');
    await write(groupId, 3, groupKind, revivedGroup);
    const removedBookmark = await request(peer, 'DELETE', '/objects/' + bookmarkId, {expected_version:3});
    check(removedBookmark.status === 200, 'Peer did not delete the server bookmark while the reader was offline');

    offline = false;
    const restoredOffset = traffic.length;
    await click('#sync-auto-receive');
    await until('Manual receive after reconnect applies the revived group and preserves the deleted bookmark locally', async () => {
      const row = await result();
      return row?.grant_id === grant.grant_id && !row.error && row.checkedAt > failed.checkedAt &&
        row.lastSuccessAt === row.checkedAt && row.updated === 1 && row.review === 1 &&
        row.reviewItems?.length === 1 && row.reviewItems[0].id === bookmarkId;
    });
    await checkLocal(localEdit, revivedGroup);
    await until('Only the deleted bookmark needs review', () => page.evaluate(
      "document.querySelectorAll('#sync-auto-reviews [data-auto-review]').length === 1 && " +
      "document.querySelector('#sync-auto-result').textContent.includes('갱신 1개')"));
    check(feedRequests(restoredOffset).length > 0 && traffic.slice(offset).every(entry => entry.method === 'GET'),
      'Manual receive did not read the server or unexpectedly wrote back');
    await click('[data-auto-review="' + bookmarkId + '"]');
    await until('The remote deletion opens alongside the locally edited bookmark', () => page.evaluate(
      `document.querySelector('#sync-follow-local-copy').textContent.includes(${JSON.stringify(localEdit.title)}) && document.querySelector('#sync-follow-remote-copy').textContent.includes('삭제')`));
    await click('#sync-auto-disable');
    await until('Automatic sync grant is revoked', async () => {
      const current = await status();
      return current?.ok && current.saved && current.enabled === false;
    });
    await until('Periodic automatic check is cleared', async () => !await alarm());
    const disabled = await rebootWithSyncPageClosed(() => write(groupId, 4, groupKind, initialGroup));
    await until('Extension worker finished its startup check with no account enabled', () => settings.evaluate(`
      chrome.storage.session.get('naru.autoSync.started.v1').then(values => !!values['naru.autoSync.started.v1'])`));
    check(!await alarm() && !feedRequests(disabled.offset).length && ((await result())?.checkedAt ?? 0) < disabled.since,
      'Automatic sync still checked the server after disabling it');
    await checkLocal(localEdit, revivedGroup);
    check(isDeepStrictEqual(await liveTabs(), disabled.snapshot), 'Disabling automatic sync changed existing tabs');

    report.autoSync = {backgroundBookmarkAndGroupUpdated:true, identityAndLiveTabsPreserved:true,
      conflictsAndTombstonesPreserved:true, directComparisonFromResults:true, startupCheckedWithoutCloudSyncPage:true, realPeriodicCheckWhileOpen:true, alarmClearedOnDisable:true,
      disablePreventedStartupCheck:true, offlineReviewsPreserved:2, lastSuccessPreservedOnFailure:true,
      manualCheckFromFragment:true, peerDeletedBookmarkPreservedLocally:true, revivedGroupApplied:true,
      remainingReviewsAfterReconnect:1, receivePerformedOnlyReads:true};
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
