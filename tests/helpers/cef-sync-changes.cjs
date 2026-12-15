'use strict';

const path = require('node:path');
const {isDeepStrictEqual} = require('node:util');
const fixture = require('./cef-service-fixture.cjs');
const {check, until} = require('./cef-cdp.cjs');

module.exports = async function syncChanges(openPage, restart, project, profile, report) {
  const service = await fixture.start(project, path.join(profile, 'sync-changes-service'));
  const account = service.origin + '/v1/accounts/' + service.account;
  const request = (token, method, suffix, data) => fetch(account + suffix, {
    method, headers:fixture.auth(token), body:JSON.stringify(data),
  });
  async function register(id) {
    const secret = fixture.secret();
    const reply = await request(service.token, 'PUT', '/devices/' + id, {label:id, device_secret:secret});
    check(reply.status === 201, 'Change feed device registration failed');
    return id + '.' + secret;
  }

  const shortcutId = 'naru-newtab-shortcuts-v1';
  const shortcutKey = 'naru.newtab.shortcuts.v1';
  const link = {title:'공유 바로가기',url:'https://changes.example.test/shortcut'};
  const shortcuts = {kind:'naru_newtab_shortcuts_v1',links:[link]};
  const localLink = {id:'keep',title:'이 기기의 바로가기',url:'https://changes.example.test/local'};
  const bookmarkId = 'change-bookmark';
  const bookmark = {kind:'naru_bookmark_v1', title:'변경 목록 북마크', url:'https://changes.example.test/bookmark'};
  const folder = {kind:'naru_bookmark_folder_v1', title:'변경 목록 폴더', children:[{type:'bookmark', title:'기차',url:'https://changes.example.test/train'}]};
  const transfer = 'change-group';
  const groupId = 'naru-tabgroup-' + transfer;
  const group = {kind:'naru_saved_tab_group_v1', name:'첫 번째 읽을거리', title:'', color:'purple',
    tabs:[{url:'https://changes.example.test/group'}]};
  const groupEdit = {...group, name:'다른 기기의 새 읽을거리'};
  const list = '#sync-changes-list [data-change-id]';
  const fetchButton = '#sync-changes-fetch';
  const seenButton = '#sync-changes-seen';
  let page;
  const enabled = selector => page.evaluate('!!document.querySelector(' + JSON.stringify(selector + ':enabled') + ')?.getClientRects().length');
  const rows = () => page.evaluate(`Array.from(document.querySelectorAll(${JSON.stringify(list)}), row => ({
    id:row.dataset.changeId, kind:row.dataset.changeKind, deleted:row.dataset.changeDeleted,
    text:row.textContent, review:row.querySelector('[data-change-review]')?.dataset.changeReview ?? null,
  }))`);
  function checkRow(entries, id, kind, title, deleted = false) {
    const row = entries.find(entry => entry.id === id && entry.kind === kind);
    check(row?.kind === kind && row.deleted === String(deleted) && row.text.includes(title) &&
      row.review === (deleted ? null : id), 'Incorrect change row for ' + id);
  }
  async function connect(token) {
    await until('Change feed form initialized', async () => await page.evaluate("document.readyState === 'complete'") &&
      await enabled('#sync-group-refresh') && await enabled('#sync-outbox-refresh') && await enabled('#sync-endpoint'));
    await page.typeInto('#sync-endpoint', service.origin);
    await page.typeInto('#sync-account', service.account);
    await page.typeInto('#sync-token', token);
    await until('Change feed fetch ready', () => enabled(fetchButton));
  }
  async function fetchChanges(expectedCount) {
    await page.click(fetchButton);
    return until('Completed change feed contains ' + expectedCount + ' rows', async () => {
      if (!await enabled(fetchButton) || !await enabled(seenButton)) return false;
      const entries = await rows();
      return entries.length === expectedCount && entries;
    });
  }
  const localGroupCount = () => page.evaluate(`chrome.storage.local.get(null).then(items =>
    Object.entries(items).filter(([key, value]) => key.startsWith('naru.savedTabGroups.v1.') &&
      ${JSON.stringify([group.name, groupEdit.name])}.includes(value?.name)).length)`);

  try {
    const reader = await register('change-reader');
    const peer = await register('change-peer');
    async function put(id, value, version = 0) {
      const reply = await request(peer, 'PUT', '/objects/' + id, {expected_version:version, value});
      check(reply.status === 200, 'Could not write fixture change ' + id);
    }
    await put(bookmarkId, bookmark);
    await put(shortcutId, {...bookmark, title:'참고 북마크', url:'https://changes.example.test/reference'});
    await put('change-folder', folder);
    for (let i = 0; i < 29; i++) await put('change-opaque-' + i, {kind:'fixture_opaque_v1', title:'표시하지 않을 값'});
    await put(groupId, group);
    await put('change-latest', {...bookmark, title:'최근 북마크', url:'https://changes.example.test/latest'});

    const setShortcuts = (version) => request(peer,'PUT','/newtab-shortcuts',{expected_version:version,value:shortcuts});
    check((await setShortcuts(0)).ok,'Could not create the dedicated shortcut copy');
    const settings = await openPage('settings');
    await settings.evaluate('chrome.storage.local.set(' + JSON.stringify({[shortcutKey]:[localLink]}) + ')');
    const local = await settings.evaluate('chrome.bookmarks.create(' + JSON.stringify({title:bookmark.title, url:bookmark.url}) + ')');
    page = await openPage('cloud-sync');
    await connect(reader);
    const first = await fetchChanges(6);
    checkRow(first, bookmarkId, 'bookmark', bookmark.title);
    checkRow(first, shortcutId, 'bookmark', '참고 북마크');
    checkRow(first, shortcutId, 'shortcuts', '새 탭 바로가기');
    const inboxKey = 'naru.syncChanges.v1.' + JSON.stringify([service.origin,service.account]);
    const load = key => page.evaluate('chrome.storage.local.get(' + JSON.stringify(key) + ').then(r=>r[' + JSON.stringify(key) + '])');
    const metadata = JSON.stringify(await load(inboxKey));
    check(!metadata.includes(link.title) && !metadata.includes(link.url),'Shortcut feed stored the links themselves');
    await page.click('[data-change-kind="shortcuts"] [data-change-review]');
    await until('Shortcut change opens the real versioned preview', () => page.evaluate(
      `!document.querySelector('#sync-shortcuts-preview').hidden && document.querySelector('#sync-shortcuts-preview-links').textContent.includes(${JSON.stringify(link.title)})`));
    check(isDeepStrictEqual(await load(shortcutKey), [localLink]),'The shortcut preview changed local shortcuts');
    await page.click('#sync-shortcuts-cancel');
    checkRow(first, 'change-folder', 'folder', folder.title);
    checkRow(first, groupId, 'group', group.name);
    checkRow(first, 'change-latest', 'bookmark', '최근 북마크');

    await page.click(list + '[data-change-id="' + groupId + '"] [data-change-review="' + groupId + '"]');
    await until('Change feed opens the existing group preview', () => page.evaluate(`
      document.querySelector('#sync-group-id').value === ${JSON.stringify(transfer)} &&
      !document.querySelector('#sync-group-preview').hidden &&
      document.querySelector('#sync-group-preview-meta').textContent.includes(${JSON.stringify(group.name)})`));
    check(await localGroupCount() === 0, 'Opening a change review imported a local group');

    await page.click(seenButton);
    await until('Displayed checkpoint marked as read', async () => !await enabled(seenButton) && (await rows()).length === 0);
    await restart(async () => {
      const deleted = await request(peer, 'DELETE', '/objects/' + bookmarkId, {expected_version:1});
      check(deleted.status === 200, 'Peer bookmark deletion failed');
      await put(groupId, groupEdit, 1);
      check((await request(peer,'DELETE','/newtab-shortcuts',{expected_version:1})).ok,'Peer shortcut deletion failed');
    });

    page = await openPage('cloud-sync');
    await connect(reader);
    const updates = await fetchChanges(3);
    checkRow(updates, shortcutId, "shortcuts", "새 탭 바로가기", true);
    checkRow(updates, bookmarkId, 'bookmark', bookmark.title, true);
    checkRow(updates, groupId, 'group', groupEdit.name);
    const kept = await page.evaluate('chrome.bookmarks.get(' + JSON.stringify(local.id) + ').then(matches => matches[0])');
    check(kept?.title === bookmark.title && kept.url === bookmark.url, 'A remote deletion changed the local bookmark');
    check(await localGroupCount() === 0, 'Fetching changes imported a local group');

    await page.click(seenButton);
    await until('Shortcut deletion marked read', async () => (await load(inboxKey)).shortcuts?.seen === 2);
    const previousCursor = (await load(inboxKey)).cursor;
    async function clickReady(selector) {
      await until('Ready ' + selector, () => enabled(selector));
      await page.click(selector);
    }
    await clickReady('#sync-credential-check');
    await clickReady('#sync-credential-save');
    await clickReady('#sync-credential-use');
    await clickReady('#sync-auto-check');
    await clickReady('#sync-auto-enable');
    await clickReady('#sync-auto-receive');
    await until('Initial automatic receive finished', () => enabled('#sync-auto-receive'));
    check((await setShortcuts(2)).ok,'Could not recreate shortcuts with the generic cursor unchanged');
    await clickReady('#sync-auto-receive');
    await until('Background receiver recorded shortcut recreation', async () => {
      const inbox = await load(inboxKey);
      return inbox.cursor === previousCursor && inbox.shortcuts?.version === 3 && inbox.shortcuts.seen === 2 && !inbox.shortcuts.deleted;
    });
    await clickReady('#sync-changes-local');
    await until('Only the new shortcut copy is unread', async () => {
      const entries = await rows(); return entries.length === 1 && entries[0].kind === 'shortcuts';
    });
    await clickReady('[data-change-kind="shortcuts"] [data-change-review]');
    await clickReady('#sync-shortcuts-confirm');
    await until('Confirmed import keeps local shortcuts', async () => {
      const links=await load(shortcutKey);
      return links.length === 2 && links.some(x => x.id === localLink.id && x.url === localLink.url) && links.some(x => x.url === link.url);
    });
    await clickReady('#sync-auto-disable');
    report.syncChanges = {rawObjectChanges:34, recognizedObjectCopies:5, reviewedGroup:true, browserRestarted:true,
      unreadChangesAfterRestart:3, tombstoneTitlePreserved:true, localBookmarkPreserved:true, groupImportRequired:true,
      sameIdBookmarkAndShortcuts:true, metadataExcludedLinkContents:true, shortcutPreviewBeforeImport:true,
      shortcutDeletionMarkedRead:true, backgroundReceivedRecreationWithUnchangedObjectCursor:true, confirmedShortcutMerge:true};
  } finally {
    await service.close();
  }
};
