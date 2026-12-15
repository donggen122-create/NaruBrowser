'use strict';

const {isDeepStrictEqual} = require('node:util');
const path = require('node:path');
const fixture = require('./cef-service-fixture.cjs');
const {check, until} = require('./cef-cdp.cjs');

module.exports = async function groupFollow(openPage, restart, project, profile, report) {
  const service = await fixture.start(project, path.join(profile, 'group-follow-service'));
  const api = service.origin + '/v1/accounts/' + service.account;
  const request = (token, method, suffix, body) => fetch(api + suffix, {
    method, headers:fixture.auth(token), body:JSON.stringify(body),
  });
  async function register(id) {
    const secret = fixture.secret();
    const response = await request(service.token, 'PUT', '/devices/' + id, {label:id, device_secret:secret});
    check(response.status === 201, 'Group follow fixture device registration failed');
    return id + '.' + secret;
  }

  const transfer = 'follow-reading';
  const objectId = 'naru-tabgroup-' + transfer;
  const objectPath = '/objects/' + objectId;
  const prefix = 'naru.savedTabGroups.v1.';
  const id = 'group-follow-primary';
  const otherId = 'group-follow-neighbor';
  const key = prefix + id;
  const otherKey = prefix + otherId;
  const row = '[data-group-follow-id="' + objectId + '"]';
  const review = row + ' [data-group-follow-review]';
  const groupKind = 'naru_saved_tab_group_v1';
  const site = 'https://group-follow.example.test/';
  const tabs = (...paths) => paths.map(part => ({url:site + part}));
  const initial = {name:'함께 읽을 자료', title:'읽기', color:'purple', tabs:tabs('one', 'two')};
  const updated = {...initial, title:'서버에서 순서 바꿈', color:'cyan', tabs:tabs('two', 'one', 'three')};
  const localEdit = {name:'기기에서 편집한 이름', title:'기기의 탭 모음', color:'orange', tabs:tabs('three', 'one')};
  const remoteEdit = {...updated, name:'다른 기기가 편집한 이름', color:'green'};
  const remoteLatest = {...remoteEdit, title:'검토 중 추가된 수정', tabs:tabs('one', 'three', 'two')};
  const neighbor = {v:1, id:otherId, savedAt:2345, ...initial};
  let page;
  const enabled = (editor, selector) => editor.evaluate('!!document.querySelector(' + JSON.stringify(selector + ':enabled') + ')?.getClientRects().length');
  const ready = (editor, selector) => until('Group follow control ready ' + selector, () => enabled(editor, selector));
  async function click(editor, selector) {
    await ready(editor, selector);
    await editor.click(selector);
  }
  const link = () => page.evaluate(`document.querySelector(${JSON.stringify(row)}) ?
    {state:document.querySelector(${JSON.stringify(row)}).dataset.groupFollowState,
     version:Number(document.querySelector(${JSON.stringify(row)}).dataset.groupFollowVersion)} : null`);
  const groups = () => page.evaluate(`chrome.storage.local.get(null).then(items =>
    Object.fromEntries(Object.entries(items).filter(([key]) => key.startsWith(${JSON.stringify(prefix)}))))`);
  const liveTabs = () => page.evaluate(`chrome.tabs.query({}).then(tabs => tabs.map(({id,windowId,index,groupId,url}) =>
    ({id,windowId,index,groupId,url})).sort((a,b) => a.id - b.id))`);
  const content = ({name,title,color,tabs}) => ({name,title,color,tabs});
  async function connect(token) {
    await until('Group follow form initialized', async () => await page.evaluate("document.readyState === 'complete'") &&
      await enabled(page,'#sync-group-refresh') && await enabled(page,'#sync-outbox-refresh') && await enabled(page,'#sync-endpoint'));
    await page.typeInto('#sync-endpoint', service.origin);
    await page.typeInto('#sync-account', service.account);
    await page.typeInto('#sync-group-id', transfer);
    await page.typeInto('#sync-token', token);
  }
  async function fetchChanges(state, version) {
    const fetchButton = '#sync-changes-fetch';
    await click(page, fetchButton);
    await until('Group follow reaches ' + state, async () => await enabled(page, fetchButton) &&
      isDeepStrictEqual(await link(), {state, version}));
  }
  async function compare(local, remote) {
    await click(page, review);
    await until('Comparison includes both groups and their ordered URLs', async () => {
      const comparison = await page.evaluate(`(() => {
        if (document.querySelector('#sync-group-follow-panel').hidden) return null;
        return Object.fromEntries(['local','remote'].map(side => {
          const field = '#sync-group-follow-' + side;
          return [side, {text:document.querySelector(field).textContent,
            urls:Array.from(document.querySelector(field + '-urls').children, item => item.textContent.trim())}];
        }));
      })()`);
      return comparison && [['local', local], ['remote', remote]].every(([side, group]) =>
        comparison[side].text.includes(group.name) && isDeepStrictEqual(comparison[side].urls, group.tabs.map(tab => tab.url)));
    });
  }

  try {
    const reader = await register('group-reader');
    const peer = await register('group-peer');
    async function write(version, group) {
      const response = await request(peer, 'PUT', objectPath, {expected_version:version, value:{kind:groupKind, ...group}});
      check(response.status === 200 && (await response.json()).version === version + 1, 'Could not write fixture group');
    }
    async function read() {
      const response = await request(peer, 'GET', objectPath);
      check(response.status === 200, 'Could not read fixture group');
      return response.json();
    }
    async function checkRemote(version, group) {
      const copy = await read();
      check(copy.id === objectId && copy.version === version && !copy.deleted &&
        isDeepStrictEqual(copy.value, {kind:groupKind, ...group}), 'Incorrect fixture group at server version ' + version);
    }
    await write(0, initial);
    page = await openPage('cloud-sync');
    await connect(reader);
    await page.evaluate('chrome.storage.local.set(' + JSON.stringify({
      [key]:{v:1, id, savedAt:1234, ...initial}, [otherKey]:neighbor,
    }) + ')');
    const originalKeys = Object.keys(await groups()).sort();
    async function checkLocal(expected) {
      const entries = await groups();
      check(entries[key]?.id === id && entries[key].v === 1 && isDeepStrictEqual(content(entries[key]), expected) &&
        isDeepStrictEqual(entries[otherKey], neighbor) && isDeepStrictEqual(Object.keys(entries).sort(), originalKeys),
        'Group follow changed local identity, content, same-content neighbor, or saved group count');
    }
    const beforeBind = await liveTabs();
    const select = '#sync-group-select';
    await click(page, '#sync-group-refresh');
    await until('Specific saved group is selectable', () => page.evaluate(`Array.from(document.querySelector(${JSON.stringify(select)}).options)
      .some(option => option.value === ${JSON.stringify(key)})`));
    await page.evaluate(`(() => {
      const field = document.querySelector(${JSON.stringify(select)});
      field.value = ${JSON.stringify(key)};
      field.dispatchEvent(new Event('change', {bubbles:true}));
    })()`);
    await click(page, '#sync-group-follow-prepare');
    await click(page, '#sync-group-follow-bind');
    await until('Group binding accepts version 1', async () => (await link())?.version === 1);
    await checkLocal(initial);
    check(isDeepStrictEqual(await liveTabs(), beforeBind), 'Creating a group link changed live tabs');

    await restart(() => write(1, updated));
    page = await openPage('cloud-sync');
    await connect(reader);
    const beforeReceive = await liveTabs();
    await click(page, '#sync-group-follow-show');
    await until('Group link survives restart', async () => (await link())?.version === 1);
    await fetchChanges('updated', 2);
    await checkLocal(updated);
    check(isDeepStrictEqual(await liveTabs(), beforeReceive), 'Receiving a saved group changed live tabs');

    const manager = await openPage('tab-tidy');
    await manager.send('Page.bringToFront');
    const saved = '#stg-saved .stg-saved-item[data-key="' + key + '"]';
    await click(manager, saved + ' .stg-edit');
    await ready(manager, saved + ' .stg-edit-name');
    await manager.typeInto(saved + ' .stg-edit-name', localEdit.name);
    await manager.typeInto(saved + ' .stg-edit-title', localEdit.title);
    await manager.typeInto(saved + ' .stg-edit-urls', localEdit.tabs.map(tab => tab.url).join('\n'));
    await manager.evaluate(`(() => {
      const color = document.querySelector(${JSON.stringify(saved + ' .stg-edit-color')});
      color.value = ${JSON.stringify(localEdit.color)};
      color.dispatchEvent(new Event('change', {bubbles:true}));
    })()`);
    await click(manager, saved + ' .stg-edit-save');
    await until('Manager saves edits to the selected local key', async () => isDeepStrictEqual(content((await groups())[key]), localEdit));
    await page.send('Page.bringToFront');
    const beforeConflict = await liveTabs();

    await write(2, remoteEdit);
    await fetchChanges('conflict', 2);
    await checkLocal(localEdit);
    await checkRemote(3, remoteEdit);
    const publish = '#sync-group-follow-publish';
    const confirm = '#sync-group-follow-confirm';
    await compare(localEdit, remoteEdit);
    await click(page, publish);
    await ready(page, confirm);
    await write(3, remoteLatest);
    await page.click(confirm);
    await until('Stale group confirmation refused', () => page.evaluate("!!document.querySelector('#sync-group-follow-status[data-error]')"));
    await checkLocal(localEdit);
    await checkRemote(4, remoteLatest);
    check((await link())?.version === 2, 'Stale group publication advanced the accepted baseline');

    await compare(localEdit, remoteLatest);
    await click(page, publish);
    await click(page, confirm);
    await until('Reviewed group publication accepted as version 5', async () => (await link())?.version === 5);
    await checkRemote(5, localEdit);
    await checkLocal(localEdit);

    const mine = {...localEdit, name:'기기 이름 유지', title:'내가 붙인 제목', tabs:tabs('local-prefix','three','one')};
    const theirs = {...localEdit, title:'공유한 제목', color:'yellow', tabs:tabs('three','one','remote-tail')};
    await manager.send('Page.bringToFront');
    await click(manager, saved + ' .stg-edit');
    await ready(manager, saved + ' .stg-edit-name');
    await manager.typeInto(saved + ' .stg-edit-name', mine.name);
    await manager.typeInto(saved + ' .stg-edit-title', mine.title);
    await manager.typeInto(saved + ' .stg-edit-urls', mine.tabs.map(tab => tab.url).join('\n'));
    await click(manager, saved + ' .stg-edit-save');
    await until('Second set of local edits saved',async () => isDeepStrictEqual(content((await groups())[key]),mine));
    await page.send('Page.bringToFront');
    await write(5, theirs);
    await fetchChanges('conflict',5);
    const merge = '#sync-group-follow-merge', saveMerge = merge + '-save';
    const peerNext = {...theirs,color:'red'};
    const combined = remote => ({...mine,title:remote.title,color:remote.color,tabs:tabs('local-prefix','three','one','remote-tail')});
    async function prepareMerge(remote) {
      await compare(mine,remote);
      await click(page,merge);
      const selectTitle = '#sync-group-follow-merge-fields select[data-field="title"]';
      await ready(page,selectTitle);
      check(!await enabled(page,saveMerge),'An unresolved title could be published');
      await page.evaluate(`(() => {
        const field = document.querySelector(${JSON.stringify(selectTitle)});
        field.value = 'remote'; field.dispatchEvent(new Event('change',{bubbles:true}));
      })()`);
      await ready(page,saveMerge);
      const ordered = await page.evaluate("Array.from(document.querySelectorAll('#sync-group-follow-merge-urls li'),item=>item.textContent)");
      check(isDeepStrictEqual(ordered,combined(remote).tabs.map(tab=>tab.url)),'Wrong merged tab preview');
    }
    await prepareMerge(theirs);
    await write(6,peerNext);
    await click(page,saveMerge);
    await until('Stale merge refused',()=>page.evaluate("!!document.querySelector('#sync-group-follow-status[data-error]')"));
    await checkLocal(mine);
    await checkRemote(7,peerNext);
    await prepareMerge(peerNext);
    await click(page,saveMerge);
    await until('Merged baseline confirmed',async () => (await link())?.version === 8);
    await checkLocal(combined(peerNext));
    await checkRemote(8,combined(peerNext));
    const next = {...combined(peerNext),title:'합친 후 받은 다음 제목'};
    await write(8,next);
    await fetchChanges('updated',9);
    await checkLocal(next);
    const deleted = await request(peer, 'DELETE', objectPath, {expected_version:9});
    check(deleted.status === 200, 'Fixture group deletion failed');
    await fetchChanges('remote-deleted', 9);
    await checkLocal(next);
    await click(page, review);
    await click(page, '#sync-group-follow-keep');
    await until('Detached group disappears from follow list', async () => !(await link()));
    await checkLocal(next);
    const tombstone = await read();
    check(tombstone.version === 10 && tombstone.deleted === true, 'Keeping the local group changed the server tombstone');
    check(isDeepStrictEqual(await liveTabs(), beforeConflict), 'Reviewing, publishing, or detaching a group changed live tabs');

    report.groupFollow = {browserRestarted:true, acceptedRemoteVersion:2, keptLocalKeyAndOrderedTabs:true,
      editedInSavedGroupManager:true, stalePublishPreservedPeerVersion:4, reviewedPublishVersion:5,
      unresolvedChoiceDisabled:true, disjointTabChangesMerged:true, staleMergePreservedPeerVersion:7, mergedServerAndLocalVersion:8, nextPeerEditReceived:9,
      detachedAfterRemoteDeletion:10, sameContentNeighborPreserved:true, liveTabsPreserved:true};
  } finally {
    await service.close();
  }
};
