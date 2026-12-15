'use strict';

const path = require('node:path');
const fixture = require('./cef-service-fixture.cjs');
const {check, until} = require('./cef-cdp.cjs');

module.exports = async function bookmarkFollow(openPage, restart, project, profile, report, {publish = false, repair = false} = {}) {
  const fixtureName = repair ? 'bookmark-repair' : publish ? 'bookmark-publish' : 'bookmark-follow';
  const service = await fixture.start(project, path.join(profile, fixtureName + '-service'));
  const account = service.origin + '/v1/accounts/' + service.account;
  const request = (token, method, suffix, data) => fetch(account + suffix, {
    method, headers:fixture.auth(token), body:JSON.stringify(data),
  });
  async function register(id) {
    const secret = fixture.secret();
    const response = await request(service.token, 'PUT', '/devices/' + id, {label:id, device_secret:secret});
    check(response.status === 201, 'Follow fixture device registration failed');
    return id + '.' + secret;
  }

  const objectId = 'follow-bookmark';
  const objectPath = '/objects/' + objectId;
  const url = publish ? 'https://bookmark-publish.example.test/' : 'https://follow.example.test/';
  const initial = {title:'처음 따라가는 북마크', url:url + 'initial'};
  const updated = {title:'서버의 첫 수정', url:url + 'updated'};
  const localEdit = {title:'이 기기의 수정', url:url + 'local-edit'};
  const remoteEdit = {title:'다른 기기의 수정', url:url + 'remote-edit'};
  const unrelated = {...initial, title:'같은 주소의 다른 북마크'};
  const row = '#sync-follow-list [data-follow-id="' + objectId + '"]';
  const review = row + ' [data-follow-review="' + objectId + '"]';
  const fetchButton = '#sync-changes-fetch';
  let page;
  const enabled = selector => page.evaluate('!!document.querySelector(' + JSON.stringify(selector + ':enabled') + ')?.getClientRects().length');
  const state = () => page.evaluate('document.querySelector(' + JSON.stringify(row) + ')?.dataset.followState');
  const version = () => page.evaluate('document.querySelector(' + JSON.stringify(row) + ')?.dataset.followVersion');
  async function connect(token) {
    await until('Follow form initialized', async () => await page.evaluate("document.readyState === 'complete'") &&
      await enabled('#sync-group-refresh') && await enabled('#sync-outbox-refresh') && await enabled('#sync-endpoint'));
    await page.typeInto('#sync-endpoint', service.origin);
    await page.typeInto('#sync-account', service.account);
    await page.typeInto('#sync-object', objectId);
    await page.typeInto('#sync-token', token);
  }
  async function fetchChanges(expected) {
    await until('Change fetch available', () => enabled(fetchButton));
    await page.click(fetchButton);
    await until('Follow reaches ' + expected, async () => await enabled(fetchButton) && await state() === expected);
  }
  async function compare(local, remote) {
    await until('Bookmark review available', () => enabled(review));
    await page.click(review);
    await until('Comparison includes both bookmark versions', () => page.evaluate(`(() => {
      const localCopy = document.querySelector('#sync-follow-local-copy').textContent;
      const remoteCopy = document.querySelector('#sync-follow-remote-copy').textContent;
      return !document.querySelector('#sync-follow-comparison').hidden &&
        ${JSON.stringify([local.title, local.url])}.every(value => localCopy.includes(value)) &&
        ${JSON.stringify([remote.title, remote.url])}.every(value => remoteCopy.includes(value));
    })()`));
  }

  try {
    const reader = await register('follow-reader');
    const peer = await register('follow-peer');
    async function write(version, bookmark) {
      const response = await request(peer, 'PUT', objectPath, {
        expected_version:version, value:{kind:'naru_bookmark_v1', ...bookmark},
      });
      check(response.status === 200, 'Could not write fixture bookmark');
      check((await response.json()).version === version + 1, 'Unexpected fixture bookmark version');
    }
    const read = async () => {
      const response = await request(peer, 'GET', objectPath);
      check(response.status === 200, 'Could not read fixture bookmark');
      return response.json();
    };
    await write(0, initial);
    const settings = await openPage('settings');
    const {other, followed} = await settings.evaluate(`(async () => {
      const folder = await chrome.bookmarks.create({title:'북마크 따라가기 테스트 폴더'});
      const other = await chrome.bookmarks.create({parentId:folder.id, ...${JSON.stringify(unrelated)}});
      const followed = await chrome.bookmarks.create({parentId:folder.id, ...${JSON.stringify(initial)}});
      return {other, followed};
    })()`);
    const editLocal = bookmark => page.evaluate('chrome.bookmarks.update(' + JSON.stringify(followed.id) + ', ' + JSON.stringify(bookmark) + ')');
    async function checkLocal(expected, added = []) {
      const actual = await page.evaluate(`chrome.bookmarks.getTree().then(tree => {
        const result = [];
        const visit = node => {
          if (node.url?.startsWith(${JSON.stringify(url)})) {
            const {id, parentId, index, title, url} = node;
            result.push({id, parentId, index, title, url});
          }
          node.children?.forEach(visit);
        };
        tree.forEach(visit);
        return result;
      })`);
      const expectedNodes = [other, {...followed, ...expected}, ...added];
      check(actual.length === expectedNodes.length && expectedNodes.every(original =>
        actual.some(item => item.id === original.id && item.parentId === original.parentId && item.index === original.index &&
          item.title === original.title && item.url === original.url)), 'Follow changed local identity, position, value, or bookmark count');
    }

    page = await openPage('cloud-sync');
    await connect(reader);
    const prepare = '#sync-follow-prepare';
    const select = '#sync-follow-select';
    const confirm = '#sync-follow-confirm';
    await until('Follow preparation available', () => enabled(prepare));
    await page.click(prepare);
    await until('The exact local bookmark is a follow candidate', () => page.evaluate(`
      Array.from(document.querySelector(${JSON.stringify(select)}).options).some(option => option.value === ${JSON.stringify(followed.id)})`));
    await page.evaluate(`(() => {
      const field = document.querySelector(${JSON.stringify(select)});
      field.value = ${JSON.stringify(followed.id)};
      field.dispatchEvent(new Event('change', {bubbles:true}));
    })()`);
    await until('Follow confirmation available', () => enabled(confirm));
    await page.click(confirm);
    await until('Follow binding is listed', () => state());

    if (repair) {
      const recover = '#sync-follow-recover';
      await page.evaluate(`chrome.bookmarks.remove(${JSON.stringify(followed.id)})`);
      await restart(() => write(1, updated));
      page = await openPage('cloud-sync');
      await connect(reader);
      await fetchChanges('local-missing');
      async function openRecovery() {
        await page.click(review);
        await until('Missing local bookmark can be recovered', () => enabled(recover));
        await page.click(recover);
      }
      await openRecovery();
      const add = '#sync-follow-add';
      await until('Bookmark bar restoration is offered', () => enabled(add));
      await page.click(add);
      await until('Restored bookmark available for confirmation', () => enabled(confirm));
      const getSelected = () => page.evaluate("document.querySelector('#sync-follow-select').value");
      const replacement = await getSelected();
      await write(2, remoteEdit);
      await page.click(confirm);
      await until('New peer version invalidates stale recovery', () => page.evaluate(
        "document.querySelector('#sync-follow-status').textContent.includes('다시 확인')"));
      check(await version() === '1', 'Stale recovery advanced the link');
      await page.click('#sync-follow-cancel');
      const existing = await page.evaluate(`chrome.bookmarks.create({parentId:${JSON.stringify(other.parentId)}, ...${JSON.stringify(remoteEdit)}})`);
      await openRecovery();
      await until('Exact existing bookmark selectable', async () => await enabled(confirm) && await getSelected() === existing.id);
      await page.click(confirm);
      await until('Recovered link follows current peer version', async () => await version() === '3');
      await write(3, localEdit);
      await fetchChanges('updated');
      const ids = [existing.id, replacement, other.id];
      const copies = await page.evaluate(`chrome.bookmarks.get(${JSON.stringify(ids)})`);
      const kept = (id, value) => copies.some(node => node.id === id && node.title === value.title && node.url === value.url);
      check(kept(existing.id,localEdit) && kept(replacement,updated) && kept(other.id,unrelated),
        'Recovery changed an unrelated bookmark or failed to use the selected ID');
      const final = await read();
      check(final.version === 4 && final.value.url === localEdit.url,'Recovery changed the server object');
      async function clickReady(selector) {
        await until('Available recovery control ' + selector, () => enabled(selector));
        await page.click(selector);
      }
      for (const selector of ['#sync-credential-check','#sync-credential-save','#sync-credential-use','#sync-auto-check','#sync-auto-enable']) {
        await clickReady(selector);
      }
      const receive = '#sync-auto-receive';
      await until('Auto receive enabled', () => enabled(receive));
      await page.evaluate(`chrome.bookmarks.remove(${JSON.stringify(existing.id)})`);
      await clickReady(receive);
      const autoReview = '[data-auto-review="' + objectId + '"]';
      await clickReady(autoReview);
      await clickReady(recover);
      await clickReady(add);
      await clickReady(confirm);
      await until('Current server version is linked again', () => page.evaluate(
        "document.querySelector('#sync-follow-status').textContent.includes('복구했습니다')"));
      await clickReady(receive);
      await until('Recovered bookmark leaves automatic review', () => page.evaluate(
        "!document.querySelector('[data-auto-review]') && document.querySelector('#sync-auto-result').textContent.includes('검토 필요 0개')"));
      const after = await read();
      check(after.version === final.version && after.value.url === localEdit.url, 'Local-only recovery changed server state');
      report.bookmarkRepair = {readerRestarted:true, missingLocalDetected:true, restoredBookmarkBarCandidate:true,
        staleVersionRefused:true, reusedExistingBookmark:true, nextRemoteEditApplied:true, unselectedBookmarksPreserved:true,
        localOnlyDeletionInAutomaticReview:true, restoredToBarAtSameVersion:true, automaticReviewCleared:true};
      return;
    }

    if (publish) {
      const publishButton = '#sync-follow-publish';
      const publishConfirm = '#sync-follow-publish-confirm';
      const publishCancel = '#sync-follow-publish-cancel';
      async function reviewPublication(local, remote) {
        await compare(local, remote);
        await until('Publish from bookmark comparison available', () => enabled(publishButton));
        await page.click(publishButton);
        await until('Explicit publication confirmation available', () => enabled(publishConfirm));
      }
      async function checkRemote(expectedVersion, expected) {
        const remote = await read();
        check(remote.id === objectId && remote.version === expectedVersion && !remote.deleted &&
          remote.value.title === expected.title && remote.value.url === expected.url,
          'Incorrect fixture bookmark at server version ' + expectedVersion);
      }

      await editLocal(localEdit);
      await reviewPublication(localEdit, initial);
      await checkRemote(1, initial);
      await page.click(publishCancel);
      await until('Publication confirmation closed after cancel', async () => !await enabled(publishConfirm));
      await checkRemote(1, initial);
      await checkLocal(localEdit);

      await reviewPublication(localEdit, initial);
      await page.click(publishConfirm);
      await until('Published local edit accepted as version 2', async () => await version() === '2');
      await checkRemote(2, localEdit);
      await checkLocal(localEdit);

      const localLatest = {title:'이 기기의 다음 수정', url:url + 'local-latest'};
      const peerLatest = {title:'검토 중 다른 기기의 수정', url:url + 'peer-latest'};
      await editLocal(localLatest);
      await write(2, remoteEdit);
      await reviewPublication(localLatest, remoteEdit);
      await write(3, peerLatest);
      await page.click(publishConfirm);
      await until('Stale publication confirmation refused', () => page.evaluate("!!document.querySelector('#sync-follow-status[data-error]')"));
      check(await version() === '2', 'Stale publication changed the accepted baseline version');
      await checkRemote(4, peerLatest);
      await checkLocal(localLatest);

      await reviewPublication(localLatest, peerLatest);
      await page.click(publishConfirm);
      await until('Reviewed publication accepted as version 5', async () => await version() === '5');
      await checkRemote(5, localLatest);
      await checkLocal(localLatest);

      const mine = {...localLatest,title:'기기에 붙인 제목'};
      const theirs = {...localLatest,url:url + 'reader-guide'};
      const merged = {title:mine.title,url:theirs.url};
      const merge = '#sync-follow-merge', pickTitle = '#sync-follow-merge-title';
      await editLocal(mine);
      await write(5,theirs);
      await fetchChanges('conflict');
      await compare(mine,theirs);
      await page.click(merge);
      await until('Independent changes appear in merged preview', async () =>
        await enabled(publishConfirm) && await page.evaluate(`document.querySelector('#sync-follow-publish-note').textContent.includes(${JSON.stringify(merged.title + ' · ' + merged.url)})`));
      await page.click(publishCancel);
      await checkLocal(mine);
      await checkRemote(6,theirs);
      await page.click(merge);
      await page.click(publishConfirm);
      await until('Original bookmark and server agree after merge',async () => await version() === '7' && await state() === 'merged');
      await checkLocal(merged);
      await checkRemote(7,merged);

      const nextLocal = {...merged,title:'내 최종 제목'};
      const nextPeer = {title:'서버 최종 제목',url:url + 'next-edition'};
      await editLocal(nextLocal);
      await write(7,nextPeer);
      const reviewedChoice = async peer => {
        await compare(nextLocal,peer);
        await page.click(merge);
        await until('Conflicting title requires a selection',async () => await enabled(pickTitle) && !await enabled(publishConfirm));
        await page.evaluate("(() => {const field=document.querySelector('#sync-follow-merge-title');field.value='local';field.dispatchEvent(new Event('change',{bubbles:true}));})()");
        await until('Chosen title available to save',()=>enabled(publishConfirm));
      };
      await reviewedChoice(nextPeer);
      const peerLatestUrl = {...nextPeer,url:url + 'peer-during-review'};
      await write(8,peerLatestUrl);
      await page.click(publishConfirm);
      await until('Stale bookmark merge refused',()=>page.evaluate("!!document.querySelector('#sync-follow-status[data-error]')"));
      await checkLocal(nextLocal);
      await checkRemote(9,peerLatestUrl);
      await reviewedChoice(peerLatestUrl);
      await page.click(publishConfirm);
      await until('Explicit conflict resolution saved to both sides',async () => await version() === '10');
      const chosen = {title:nextLocal.title,url:peerLatestUrl.url};
      await checkLocal(chosen);
      await checkRemote(10,chosen);
      const followup = {...chosen,title:'합친 뒤 받은 다음 제목'};
      await write(10,followup);
      await fetchChanges('updated');
      await checkLocal(followup);
      report.bookmarkPublish = {cancelPreservedBoth:true, localEditPublishedVersion:2, stalePublishPreservedPeerVersion:4,
        reviewedPublishVersion:5, preservedLocalIdAndPosition:true, unrelatedBookmarkPreserved:true,
        cancelledMergePreservedBoth:true, independentChangesMergedVersion:7, conflictingTitleRequiredChoice:true,
        staleMergePreservedPeerVersion:9, acceptedMergeVersion:10, nextPeerEditReceived:11};
      return;
    }

    await restart(() => write(1, updated));
    page = await openPage('cloud-sync');
    await connect(reader);
    await fetchChanges('updated');
    check(await version() === '2', 'Automatic update did not accept server version 2');
    await checkLocal(updated);

    await editLocal(localEdit);
    await write(2, remoteEdit);
    await fetchChanges('conflict');
    check(await version() === '2', 'A conflict advanced the accepted server version');
    await checkLocal(localEdit);
    const conflict = await read();
    check(conflict.version === 3 && !conflict.deleted && conflict.value.title === remoteEdit.title && conflict.value.url === remoteEdit.url,
      'A local edit changed the peer bookmark');

    await compare(localEdit, remoteEdit);
    const useServer = '#sync-follow-use-server';
    await until('Reviewed server version can be selected', () => enabled(useServer));
    await page.click(useServer);
    await until('Reviewed server version accepted', async () => await version() === '3' && await state() !== 'conflict');
    await checkLocal(remoteEdit);
    const applied = await read();
    check(applied.version === 3 && applied.value.title === remoteEdit.title && applied.value.url === remoteEdit.url,
      'Using the reviewed version changed the server bookmark');

    const deleted = await request(peer, 'DELETE', objectPath, {expected_version:3});
    check(deleted.status === 200, 'Fixture server deletion failed');
    await fetchChanges('remote-deleted');
    await checkLocal(remoteEdit);
    await page.click(review);
    const keepLocal = '#sync-follow-keep-local';
    await until('Local bookmark can be kept after server deletion', () => enabled(keepLocal));
    await page.click(keepLocal);
    await until('Detached bookmark is absent from followed list', async () => !await state());
    await checkLocal(remoteEdit);
    const tombstone = await read();
    check(tombstone.version === 4 && tombstone.deleted === true, 'Keeping the local bookmark changed the server tombstone');

    const revived = {title:'북마크바에서 새로 연결할 항목', url:url + 'new-candidate'};
    await write(4, revived);
    await until('Follow preparation available again', () => enabled(prepare));
    await page.click(prepare);
    const add = '#sync-follow-add';
    await until('Missing local match can be added to bookmark bar', () => enabled(add));
    check(!await enabled(confirm), 'A missing bookmark could be bound before adding it');
    await checkLocal(remoteEdit);
    await page.click(add);
    await until('New bookmark candidate can be explicitly bound', () => enabled(confirm));
    const created = await page.evaluate(`chrome.bookmarks.getTree().then(tree => {
      const folders = tree[0].children;
      const bar = folders.find(folder => folder.folderType === 'bookmarks-bar') ||
        folders.find(folder => !folder.url && !folder.unmodifiable);
      const id = document.querySelector(${JSON.stringify(select)}).value;
      return bar?.children?.find(bookmark => bookmark.id === id);
    })`);
    check(created?.title === revived.title && created.url === revived.url && !await state(),
      'Adding the new bookmark did not leave an unbound bookmark bar candidate');
    await page.click(confirm);
    await until('New bookmark binding accepts version 5', async () => await version() === '5');

    const removed = await request(peer, 'DELETE', objectPath, {expected_version:5});
    check(removed.status === 200, 'Second fixture server deletion failed');
    await fetchChanges('remote-deleted');
    await checkLocal(remoteEdit, [created]);
    await page.click(review);
    const deleteLocal = '#sync-follow-delete-local';
    await until('Reviewed local bookmark can be deleted', () => enabled(deleteLocal));
    await page.click(deleteLocal);
    await until('Deleted bookmark is absent from followed list', async () => !await state());
    check(await page.evaluate(`chrome.bookmarks.get(${JSON.stringify(created.id)}).then(matches => matches.length === 0, () => true)`),
      'The selected local bookmark still exists after explicit deletion');
    await checkLocal(remoteEdit);
    const removedTombstone = await read();
    check(removedTombstone.version === 6 && removedTombstone.deleted === true, 'Local deletion changed the server tombstone');

    report.bookmarkFollow = {browserRestarted:true, updatedVersion:2, preservedLocalIdAndPosition:true,
      noDuplicate:true, conflictPreservedBoth:true, reviewedVersionApplied:3, detachedAfterRemoteDeletion:4,
      localBookmarkRetained:true, addedBookmarkBarCandidate:true, explicitlyDeletedOnlyBoundLocalBookmark:true};
  } finally {
    await service.close();
  }
};
