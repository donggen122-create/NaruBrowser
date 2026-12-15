'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const groups = require('../../cef-host/extension/saved-tab-groups.js');
const transfer = require('../../cef-host/extension/group-sync.js');
const follows = require('../../cef-host/extension/group-follow-store.js');
const target = transfer.targetOf({endpoint:'http://localhost:9137', account_id:'reader', transfer_id:'trip-list'});
const base = {kind:groups.WIRE_KIND, name:'Plan', title:'Tabs', color:'blue', tabs:[{url:'https://example.test/1'},{url:'https://example.test/1'}]};
const moved = {...base, color:'red', tabs:[{url:'https://example.test/2'}, ...base.tabs]};
const edit = {...base, name:'My list'};
const id = 'snapshot-one', key = groups.PREFIX + id;
const none = () => {};

function fixture() {
  const row = {v:1, id, savedAt:17, custom:23, ...structuredClone(base)};
  delete row.kind;
  const data = {[key]:row};
  const counts = {reads:0,writes:0,uploads:0};
  const area = {
    async get(k) { return structuredClone(k === null ? data : {[k]:data[k]}); },
    async set(items) { counts.writes++; Object.assign(data, structuredClone(items)); },
    async remove(k) { delete data[k]; },
  };
  const remote = {version:1, deleted:false, group:base};
  const sync = {
    async read() { counts.reads++; return structuredClone(remote); },
    async commitUpload(_, token, group, plan) {
      counts.uploads++;
      if (plan.version !== remote.version) return {ok:false};
      remote.group = group; return {ok:true, version:++remote.version};
    },
  };
  const store = follows.create({area, locks:{request:(_, task) => task()}, sync});
  return {data, remote, area, counts, sync, store, async bind() {
    await store.bind(target, key, structuredClone(remote), 'credential', none);
    return (await store.list(target))[0];
  }};
}

test('a group can be linked to only one snapshot or server, without persisting the device token', async () => {
  const f = fixture(); const link = await f.bind();
  const neighbor = groups.PREFIX + 'snapshot-two';
  f.data[neighbor] = {...f.data[key], id:'snapshot-two'}; delete f.data[neighbor].syncLink;
  await assert.rejects(f.store.bind(target, neighbor, f.remote, '', none));
  await assert.rejects(f.store.bind({...target, object_id:'naru-tabgroup-other'}, key, f.remote, '', none));
  assert.deepEqual(await f.store.list({...target,account_id:'other'}), []);
  assert(!JSON.stringify(f.data).includes('credential'));
  f.data[key].name = edit.name;
  const before = f.counts.reads;
  const view = await f.store.inspect(link, '', none, {kind:'group', id:target.object_id, version:1, deleted:false});
  assert.equal(view.state, 'local-edited'); assert.equal(f.counts.reads, before);
});

test('server choice rechecks both revisions and atomically replaces the saved group with the reviewed ordered tabs', async () => {
  const f = fixture(); const link = await f.bind();
  f.data[key].name = edit.name;
  f.data[key].tabs[0].legacyNote = 'first'; f.data[key].tabs[1].legacyNote = 'second';
  Object.assign(f.remote, {version:2,group:moved});
  const view = await f.store.inspect(link, '', none);
  assert.equal(view.state, 'conflict');
  f.data[key].title = 'changed since review';
  await assert.rejects(f.store.choose(view,'server','',none));
  assert.equal(f.data[key].syncLink.version, 1);
  const updatedView = await f.store.inspect(link,'',none);
  const before = f.counts.writes;
  await f.store.choose(updatedView, 'server', '', none);
  const row = f.data[key];
  assert.equal(f.counts.writes, before + 1);
  assert.equal(row.syncLink.version,2); assert.deepEqual(row.tabs.map(tab => tab.url), moved.tabs.map(tab => tab.url));
  assert.deepEqual(row.tabs.map(tab => tab.legacyNote), [undefined, 'first', 'second']);
  assert.equal(row.savedAt,17); assert.equal(row.custom,23); assert.equal(row.id,id);
});

test('a confirmed server publication survives a failed local checkpoint and reconciles without repeating the upload', async () => {
  const f = fixture(); const link = await f.bind();
  f.data[key].name = edit.name;
  const view = await f.store.inspect(link, '', none);
  const save = f.area.set;
  f.area.set = async () => { throw new Error('storage'); };
  await assert.rejects(f.store.choose(view,'publish','',none));
  assert.equal(f.data[key].syncLink.version,1); assert.equal(f.remote.version,2); assert.deepEqual(f.remote.group,edit);
  f.area.set = save;
  const next = await f.store.inspect(link, '', none);
  assert.equal(next.link.version,2); assert.equal(f.counts.uploads,1);
});

test('three-way merge combines independent ordered edits and requires a choice for ambiguous changes', () => {
  const tabs = (...keys) => keys.map(key => ({url:'https://example.test/' + key}));
  const initial = {...base, tabs:tabs('a','b','c','d')};
  const local = {...initial, name:'기기', title:'내 제목', tabs:tabs('x','a','c','d')};
  const peer = {...initial, title:'상대 제목', color:'green', tabs:tabs('a','b','c','y','d')};
  const plan = choices => follows.mergePlan(initial, local, peer, choices);
  assert.deepEqual(plan(), {conflicts:['title'],group:null});
  assert.deepEqual(plan({title:'remote'}).group, {...local, title:peer.title, color:peer.color, tabs:tabs('x','a','c','y','d')});
  for (const [mine, theirs] of [
    [tabs('a','x','c','d'), tabs('a','y','c','d')],
    [tabs('b','a','c','d'), tabs('a','b','c')],
    [tabs('a','a','b','c','d'), tabs('a','b','c')],
    [tabs('x','a','b','c','d'), tabs('a','b','x','c','d')],
  ]) {
    const choose = selection => follows.mergePlan(initial,{...initial,tabs:mine},{...initial,tabs:theirs},selection);
    assert.deepEqual(choose(), {group:null,conflicts:['tabs']});
    assert.deepEqual(choose({tabs:'local'}).group.tabs,mine);
  }
  const dup = {...base,name:'new name'};
  assert.deepEqual(follows.mergePlan(base,dup,moved).group,{...moved,name:dup.name});
});

test('a merge checkpoints the reviewed peer version locally and can recover an interrupted publication', async () => {
  const f = fixture();
  const link = await f.bind();
  f.data[key].name = edit.name;
  Object.assign(f.remote,{version:2,group:moved});
  const view = await f.store.inspect(link,'',none);
  const expected = {...moved,name:edit.name};
  const write = f.area.set;
  let writes = 0;
  f.area.set = async items => { if (++writes === 2) throw new Error('disk'); return write(items); };
  await assert.rejects(f.store.choose(view,'merge','',none,{}), /기기에 저장/);
  assert.equal(f.data[key].syncLink.version,2);
  assert.deepEqual(f.remote.group,expected);
  assert.equal(f.counts.uploads,1);
  f.area.set = write;
  const result = await f.store.inspect(link,'',none);
  assert.equal(result.link.version,3);
  assert.deepEqual(result.local,expected);
  assert.equal(f.counts.uploads,1);
  await assert.rejects(f.store.choose(view,'merge','',none,{}));
});

test('a rejected versioned upload keeps the merged local draft and the newer peer edit', async () => {
  const f = fixture(), link = await f.bind();
  f.data[key].name = edit.name;
  Object.assign(f.remote,{version:2,group:moved});
  const view = await f.store.inspect(link,'',none);
  const merged = {...moved,name:edit.name};
  const newer = {...moved,title:'Concurrent peer title'};
  f.sync.commitUpload = async (_, token, value, plan) => {
    assert.deepEqual(value, merged); assert.deepEqual(plan,{mode:'replace',version:2});
    Object.assign(f.remote,{version:3,group:newer});
    return {ok:false};
  };
  await assert.rejects(f.store.choose(view,'merge','',none), /기기에 저장/);
  const current = await f.store.inspect(link,'',none);
  assert.equal(current.state,'conflict');
  assert.equal(current.link.version,2);
  assert.deepEqual(current.link.base,moved);
  assert.deepEqual(current.local,merged);
  assert.deepEqual(current.remote.group,newer);
});

test('stale merge, missing choices and a failed initial save leave both copies untouched', async () => {
  const f = fixture();
  const link = await f.bind();
  f.data[key].name = 'Local';
  Object.assign(f.remote,{version:2,group:{...moved,name:'Remote'}});
  const view = await f.store.inspect(link,'',none);
  await assert.rejects(f.store.choose(view,'merge','',none,{}), /선택/);
  f.remote.version++;
  await assert.rejects(f.store.choose(view,'merge','',none,{name:'local'}), /바뀌었습니다/);
  const fresh = await f.store.inspect(link,'',none);
  f.area.set = async () => { throw new Error('disk'); };
  await assert.rejects(f.store.choose(fresh,'merge','',none,{name:'local'}), /disk/);
  assert.equal(f.counts.uploads,0);
  assert.equal(f.data[key].syncLink.version,1);
  assert.equal(f.data[key].name,'Local');
});

test('a reviewed tombstone can remove only the linked local snapshot, after checking the local contents', async () => {
  const f = fixture(); const link = await f.bind();
  Object.assign(f.remote, {version:2,deleted:true,group:null});
  const deleted = await f.store.inspect(link,'',none);
  assert.equal(deleted.state,'remote-deleted');
  f.data[key].name = edit.name;
  await assert.rejects(f.store.choose(deleted,'delete','',none));
  assert.equal(f.data[key].syncLink.version,1);
  const newer = await f.store.inspect(link,'',none);
  await f.store.choose(newer,'delete','',none);
  assert.equal(f.data[key], undefined); assert.equal(f.remote.version,2);
});
