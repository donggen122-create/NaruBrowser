"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const { create, mergePlan } = require("../../cef-host/extension/bookmark-follow-store.js");

const target = { endpoint: "https://sync.example.test", account_id: "my-account", object_id: "reading" };
const base = { title: "Reading", url: "https://reading.example.test/" };
const serverEdit = { title: "Updated on server", url: "https://reading.example.test/new" };
const localEdit = { title: "Edited on this device", url: "https://reading.example.test/local" };
const live = (version, bookmark = base) => ({ version, deleted: false, bookmark });
const tombstone = (version) => ({ version, deleted: true, bookmark: null });
const response = (value) => async () => value;

function fixture() {
  const data = {}, writes = [], mutations = [], queue = new Map();
  const nodes = new Map(["5", "7", "9"].map((id) => [id, { id, parentId: "2", index: 1, ...base }]));
  const fake = { failSave: false, readError: null, afterUpdate: null, afterRemove: null };
  const locks = {
    request(key, work) {
      const run = (queue.get(key) || Promise.resolve()).then(work);
      queue.set(key, run.catch(() => {}));
      return run;
    },
  };
  const area = {
    get: async (key) => ({ [key]: structuredClone(data[key]) }),
    set: async (patch) => {
      if (fake.failSave) throw Error("disk");
      writes.push(structuredClone(patch));
      Object.assign(data, structuredClone(patch));
    },
  };
  const bookmarks = {
    get: async (id) => {
      if (fake.readError) throw fake.readError;
      if (!nodes.has(id)) throw Error("Can't find bookmark for id.");
      return [structuredClone(nodes.get(id))];
    },
    update: async (id, next) => {
      const node = nodes.get(id);
      Object.assign(node, next);
      mutations.push(["update", id, next]);
      fake.afterUpdate?.();
      return structuredClone(node);
    },
    remove: async (id) => {
      nodes.delete(id);
      mutations.push(["delete", id]);
      fake.afterRemove?.();
    },
  };
  const newStore = () => create({ area, locks, bookmarks });
  const store = newStore();
  const bind = () => store.bind(target, "5", live(1), response(live(1)));
  return { store, newStore, bind, nodes, mutations, writes, fake };
}

test("a missing bookmark can rebind once to an unlinked local match at the reviewed version", async () => {
  const { store, bind, nodes, mutations, fake } = fixture();
  const original = await bind();
  const other = await store.bind({...target, object_id:"other"}, "9", live(1), response(live(1)));
  nodes.delete("5");
  Object.assign(nodes.get("7"), serverEdit);
  const reviewed = live(2, serverEdit);
  const replace = (read = response(reviewed)) => store.bind(target, "7", reviewed, read, undefined, original);
  assert.deepEqual(await store.unbound([{id:"9"}, {id:"7"}]), [{id:"7"}]);
  await assert.rejects(replace(response(live(3))), /다시 확인/);
  await assert.rejects(store.bind(target, "9", reviewed, response(reviewed), undefined, original), /이미 다른/);
  nodes.set("5", {id:"5", ...base});
  await assert.rejects(replace(), /다시 확인/);
  nodes.delete("5");
  fake.failSave = true;
  await assert.rejects(replace(), /저장하지 못/);
  assert.deepEqual(await store.list(target), [original, other]);
  fake.failSave = false;
  const next = await replace();
  assert.deepEqual(next, {...original, version:2, base:serverEdit, localId:"7"});
  await assert.rejects(replace(), /다시 확인/);
  assert.deepEqual(await store.list(target), [next, other]);
  assert.deepEqual(mutations, []);
});

test("binding uses exact bookmark bytes and the selected editable ID", async () => {
  const { store, nodes, mutations, writes } = fixture();
  nodes.get("5").title = " Reading ";
  nodes.get("9").unmodifiable = "managed";
  await assert.rejects(store.bind(target, "5", live(1), response(live(1))), /제목과 주소/);
  await assert.rejects(store.bind(target, "9", live(1), response(live(1))), /읽거나 수정/);
  await assert.rejects(store.bind(target, "7", live(1), response(live(2))), /다시 확인/);
  await assert.rejects(store.bind(target, "7", live(1), response(live(1, { ...base, title: "Reading " }))), /다시 확인/);
  await assert.rejects(store.bind({ ...target, endpoint: "https://user:secret@sync.example.test" }, "7", live(1), response(live(1))));

  const link = await store.bind({ ...target, token: "never-stored" }, "7", live(1), async (address) => {
    assert.deepEqual(address, target);
    return live(1, { ...base, secret: "also-not-stored" });
  });
  assert.deepEqual(await store.list(target), [link]);
  assert.deepEqual(link.base, base);
  assert.equal(link.localId, "7");
  assert.ok(link.linkId);
  assert.deepEqual(mutations, []);
  assert.equal(writes.length, 1);
  assert.doesNotMatch(JSON.stringify(writes), /never-stored|also-not-stored/);
});

test("profile-wide locks enforce one local association while lists and targets stay account and server scoped", async () => {
  const { store, newStore, mutations } = fixture();
  const otherTab = newStore();
  const otherAccount = { ...target, account_id: "other-account" };
  const otherServer = { ...target, endpoint: "https://backup.example.test" };
  const results = await Promise.allSettled([
    store.bind(target, "5", live(1), response(live(1))),
    otherTab.bind(otherAccount, "5", live(1), response(live(1))),
  ]);
  assert.deepEqual(results.map(({ status }) => status), ["fulfilled", "rejected"]);
  const first = results[0].value;
  await assert.rejects(otherTab.bind(target, "7", live(1), response(live(1))), /이미 연결/);
  const accountLink = await otherTab.bind(otherAccount, "7", live(1), response(live(1)));
  const serverLink = await otherTab.bind(otherServer, "9", live(1), response(live(1)));
  assert.deepEqual(await store.list(target), [first]);
  assert.deepEqual(await store.list(otherAccount), [accountLink]);
  assert.deepEqual(await store.list(otherServer), [serverLink]);
  await store.unlink(first);
  const rebound = await store.bind(target, "5", live(1), response(live(1)));
  assert.notEqual(rebound.linkId, first.linkId);
  await assert.rejects(otherTab.unlink(first), /다시 확인/);
  assert.deepEqual(await store.list(target), [rebound]);
  assert.deepEqual(await create({
    area: { get: async () => ({}) }, locks: { request: (_key, work) => work() }, bookmarks: {},
  }).list(target), []);
  assert.deepEqual(mutations, []);
});

test("a remote-only change keeps identity and position while a local-only edit stays in place", async () => {
  const { store, bind, nodes, mutations } = fixture();
  const link = await bind();
  assert.equal((await store.reconcile(link, response(live(1)))).state, "current");
  const changed = await store.reconcile(link, response(live(2, serverEdit)));
  assert.equal(changed.state, "updated");
  assert.equal(changed.link.version, 2);
  assert.deepEqual(nodes.get("5"), { id: "5", parentId: "2", index: 1, ...serverEdit });
  Object.assign(nodes.get("5"), localEdit);
  const local = await store.reconcile(changed.link, response(live(3, serverEdit)));
  assert.equal(local.state, "local-edited");
  assert.deepEqual(local.local, localEdit);
  assert.equal(local.link.version, 3);
  assert.deepEqual(mutations, [["update", "5", serverEdit]]);
});

test("invalid and regressed server results are unavailable and cannot overwrite the local bookmark", async () => {
  const { store, bind, mutations } = fixture();
  const link = await bind();
  const changed = (await store.reconcile(link, response(live(2, serverEdit)))).link;
  for (const value of [live(1), live(2), tombstone(2), live(3, null), { ...live(3), folder: {} },
    live(3, { ...base, url: "javascript:alert(1)" })]) {
    assert.equal((await store.reconcile(changed, response(value))).state, "unavailable");
  }
  assert.equal((await store.reconcile(changed, async () => { throw Error("offline"); })).state, "unavailable");
  assert.equal(mutations.length, 1);
  assert.deepEqual(await store.list(target), [changed]);
});

test("a conflict preserves both copies and rejecting stale choices compares full local and remote bytes", async () => {
  const { store, bind, nodes, mutations } = fixture();
  const link = await bind();
  Object.assign(nodes.get("5"), localEdit);
  const remote = live(2, serverEdit);
  const view = await store.reconcile(link, response(remote));
  assert.equal(view.state, "conflict");
  assert.deepEqual(view.local, localEdit);
  assert.deepEqual(view.remote, remote);
  assert.deepEqual(mutations, []);

  Object.assign(nodes.get("5"), { title: "Edited again" });
  await assert.rejects(store.resolve(view, "server", response(remote)), /다시 확인/);
  Object.assign(nodes.get("5"), localEdit);
  await assert.rejects(store.resolve(view, "server", response(live(2, { ...serverEdit, url: base.url }))), /다시 확인/);
  assert.deepEqual(mutations, []);
  const resolved = await store.resolve(view, "server", response(remote));
  assert.equal(resolved.state, "updated");
  assert.equal(resolved.link.version, 2);
  assert.deepEqual(mutations, [["update", "5", serverEdit]]);
  await assert.rejects(store.resolve(view, "server", response(remote)), /다시 확인/);
});

test("tombstones require a fresh explicit delete and missing bookmarks are distinguished from API failures", async () => {
  const { store, bind, nodes, mutations, fake } = fixture();
  const link = await bind();
  const remote = tombstone(2);
  const view = await store.reconcile(link, response(remote));
  assert.equal(view.state, "remote-deleted");
  assert.deepEqual(mutations, []);
  await assert.rejects(store.resolve(view, "delete", response(tombstone(3))), /다시 확인/);
  let stale = false;
  const guard = () => { if (stale) throw Error("connection changed"); };
  fake.afterRemove = () => { stale = true; };
  assert.equal((await store.resolve(view, "delete", response(remote), guard)).state, "deleted");
  assert.deepEqual(await store.list(target), []);
  assert.deepEqual(mutations, [["delete", "5"]]);

  const other = await store.bind(target, "7", live(1), response(live(1)));
  fake.readError = Error("Bookmark service unavailable");
  assert.equal((await store.reconcile(other, response(remote))).state, "unavailable");
  fake.readError = null;
  nodes.delete("7");
  assert.equal((await store.reconcile(other, response(remote))).state, "local-missing");
  assert.deepEqual(await store.list(target), [other]);
  assert.deepEqual(mutations, [["delete", "5"]]);
});

test("checkpoint recovery adopts the already-applied bytes without a duplicate write in another tab", async () => {
  const { store, newStore, bind, nodes, fake, mutations } = fixture();
  const link = await bind(), remote = live(2, serverEdit);
  fake.failSave = true;
  assert.equal((await store.reconcile(link, response(remote))).state, "unavailable");
  assert.equal(nodes.get("5").url, serverEdit.url);
  assert.deepEqual(await store.list(target), [link]);
  fake.failSave = false;
  const results = await Promise.all([
    store.reconcile(link, response(remote)),
    newStore().reconcile(link, response(remote)),
  ]);
  assert.deepEqual(results.map(({ state }) => state), ["updated", "current"]);
  assert.equal((await store.list(target))[0].version, 2);
  assert.deepEqual(mutations, [["update", "5", serverEdit]]);
});

test("changing connection during review aborts the write, while changing it during Chrome's write lets the checkpoint finish", async () => {
  const { store, bind, fake, mutations } = fixture();
  const link = await bind(), remote = live(2, serverEdit);
  let stale = false;
  const guard = () => { if (stale) throw Error("connection changed"); };
  await assert.rejects(store.reconcile(link, async () => { stale = true; return remote; }, guard), /connection changed/);
  assert.deepEqual(mutations, []);
  assert.deepEqual(await store.list(target), [link]);

  stale = false;
  fake.afterUpdate = () => { stale = true; };
  assert.equal((await store.reconcile(link, response(remote), guard)).state, "updated");
  assert.equal((await store.list(target))[0].version, 2);
  assert.deepEqual(mutations, [["update", "5", serverEdit]]);
});

async function reviewEdit(fixture, remote) {
  const link = await fixture.bind();
  Object.assign(fixture.nodes.get("5"), localEdit);
  return fixture.store.reconcile(link, response(remote));
}

test("explicitly publishing a conflict compares and swaps the reviewed server version", async () => {
  const f = fixture();
  const remote = live(2, serverEdit);
  const view = await reviewEdit(f, remote);
  assert.equal(view.state, "conflict");
  const calls = [];
  const write = async (...args) => {
    calls.push(args);
    return live(3, localEdit);
  };
  const published = await f.store.publish(view, response(remote), write);
  assert.equal(published.state, "published");
  assert.deepEqual(calls, [[target, 2, localEdit]]);
  assert.deepEqual(published, {
    state: "published",
    link: { ...view.link, version: 3, base: localEdit },
    remote: live(3, localEdit),
    local: localEdit,
  });
  assert.deepEqual(await f.store.list(target), [published.link]);
  await assert.rejects(f.store.publish(view, response(remote), write), /다시 확인/);
  assert.equal(calls.length, 1);
  assert.deepEqual(f.mutations, []);
});

test("stale settings, local bytes, server bytes or server kind cannot publish", async () => {
  const f = fixture();
  const original = live(1);
  const view = await reviewEdit(f, original);
  assert.equal(view.state, "local-edited");
  let writes = 0;
  const write = async () => { writes += 1; };
  for (const remote of [live(2), live(1, serverEdit), tombstone(2), live(2, null),
    live(1, { ...base, kind: "naru_bookmark_folder_v1" })]) {
    await assert.rejects(f.store.publish(view, response(remote), write), /다시 확인/);
  }
  await assert.rejects(f.store.publish(view, async () => {
    f.nodes.get("5").title = "Changed during GET";
    return original;
  }, write), /다시 확인/);
  Object.assign(f.nodes.get("5"), localEdit);
  let stale = false;
  const guard = () => { if (stale) throw Error("connection changed"); };
  await assert.rejects(f.store.publish(view, async () => { stale = true; return original; }, write, guard), /connection changed/);

  for (const title of ["", " Trailing title ", "\uFEFF"]) {
    f.nodes.get("5").title = title;
    const titleView = await f.store.reconcile(view.link, response(original));
    assert.equal(titleView.state, "local-edited");
    await assert.rejects(f.store.publish(titleView, response(original), write), /공백/);
  }
  assert.equal(writes, 0);
  assert.deepEqual(await f.store.list(target), [view.link]);
  assert.deepEqual(f.mutations, []);
});

test("a rejected or ambiguous server write leaves the checkpoint and can be recovered without resending", async () => {
  const f = fixture();
  const original = live(1);
  const view = await reviewEdit(f, original);
  let writes = 0;
  await assert.rejects(f.store.publish(view, response(original), async () => {
    writes += 1;
    throw Object.assign(Error("conflict"), { status: 409 });
  }), /서버 사본이 바뀌었습니다/);
  assert.deepEqual(await f.store.list(target), [view.link]);
  for (const reply of [live(3, localEdit), live(2, serverEdit), tombstone(2)]) {
    await assert.rejects(f.store.publish(view, response(original), async () => { writes += 1; return reply; }), /전송됐는지/);
    assert.deepEqual(await f.store.list(target), [view.link]);
  }

  let remote = original;
  await assert.rejects(f.store.publish(view, async () => remote, async (_target, version, bookmark) => {
    writes += 1;
    remote = live(version + 1, bookmark);
    throw Error("connection closed after commit");
  }), /전송됐는지/);
  assert.equal(writes, 5);
  assert.deepEqual(await f.store.list(target), [view.link]);
  const recovered = await f.store.reconcile(view.link, async () => remote);
  assert.equal(recovered.state, "updated");
  assert.deepEqual(recovered.link.base, localEdit);
  assert.equal(recovered.link.version, 2);
  assert.equal(writes, 5);
  assert.deepEqual(f.mutations, []);
});

test("publish saves the sent bytes if the local bookmark or connection changes during the PUT", async () => {
  const f = fixture();
  const original = live(1);
  const view = await reviewEdit(f, original);
  const later = { ...localEdit, title: "Edited during PUT" };
  let stale = false;
  const guard = () => { if (stale) throw Error("connection changed"); };
  const result = await f.store.publish(view, response(original), async (_target, version, bookmark) => {
    Object.assign(f.nodes.get("5"), later);
    stale = true;
    return live(version + 1, bookmark);
  }, guard);
  assert.equal(result.state, "local-edited");
  assert.equal(result.link.version, 2);
  assert.deepEqual(result.link.base, localEdit);
  assert.deepEqual(result.local, later);
  assert.deepEqual(await f.store.list(target), [result.link]);
  assert.deepEqual(f.mutations, []);
});

test("merge preserves independent title and URL edits on the original native bookmark", async () => {
  const f = fixture(), link = await f.bind();
  const mine = {...base,title:"기기 제목"}, theirs = {...base,url:serverEdit.url};
  const combined = {title:mine.title,url:theirs.url};
  Object.assign(f.nodes.get("5"),mine);
  const view = await f.store.reconcile(link,response(live(2,theirs)));
  assert.deepEqual(mergePlan(base,mine,theirs),{conflicts:[],bookmark:combined});
  const save = async (aim, version, mark) => {
    assert.deepEqual([aim,version,mark],[target,2,combined]);
    return live(3,mark);
  };
  const result = await f.store.publish(view,response(live(2,theirs)),save,undefined,{});
  assert.equal(result.state,"merged");
  assert.deepEqual(result.link,{...link,version:3,base:combined});
  assert.deepEqual(f.mutations,[["update","5",{url:theirs.url}]]);
  assert.deepEqual(f.nodes.get("5"),{id:"5",parentId:"2",index:1,...combined});
  await assert.rejects(f.store.publish(view,response(live(3,combined)),save,undefined,{}), /다시 확인/);
});

test("ambiguous and invalid bookmark fields require a valid reviewed selection", async () => {
  const f = fixture(), remote = live(2,serverEdit), view = await reviewEdit(f,remote);
  assert.deepEqual(mergePlan(base,localEdit,serverEdit),{conflicts:["title","url"],bookmark:null});
  const noPut = () => { throw Error("unexpected PUT"); };
  await assert.rejects(f.store.publish(view,response(remote),noPut,undefined,{title:"local"}), /선택|확인/);
  assert.deepEqual(f.mutations,[]);
  assert.deepEqual(await f.store.list(target),[view.link]);
  const accepted = await f.store.publish(view,response(remote),noPut,undefined,{title:"remote",url:"remote"});
  assert.equal(accepted.state,"merged");
  assert.deepEqual(accepted.link.base,serverEdit);
  assert.equal(accepted.link.version,2);
  const unsafeLocal = {url:"file:///C:/private",title:"  "};
  assert.equal(mergePlan(base,unsafeLocal,base,{title:"local",url:"local"}).bookmark,null);
  assert.deepEqual(mergePlan(base,unsafeLocal,base,{title:"remote",url:"remote"}).bookmark,base);
});

test("stale merge cannot change either copy and a rejected PUT preserves the native draft", async () => {
  const f = fixture(), remote = live(2,serverEdit), view = await reviewEdit(f,remote);
  const choices = {title:"local",url:"remote"}, combined = {title:localEdit.title,url:serverEdit.url};
  let writes = 0;
  const reject = async () => { writes++; throw Object.assign(Error("conflict"),{status:409}); };
  await assert.rejects(f.store.publish(view,response(live(3,serverEdit)),reject,undefined,choices), /다시 확인/);
  assert.equal(writes,0); assert.deepEqual(f.mutations,[]);
  await assert.rejects(f.store.publish(view,response(remote),reject,undefined,choices), /기기에 저장/);
  assert.equal(writes,1);
  assert.deepEqual(f.nodes.get("5"),{id:"5",parentId:"2",index:1,...combined});
  const [saved] = await f.store.list(target);
  assert.equal(saved.version,2); assert.deepEqual(saved.base,serverEdit);
  const accepted = await f.newStore().reconcile(saved,response(live(3,combined)));
  assert.equal(accepted.link.version,3);
  assert.deepEqual(f.mutations,[["update","5",{url:serverEdit.url}]]);
});

test("a native change during merge publication survives the server acknowledgement", async () => {
  const f = fixture(), remote = live(2,serverEdit), view = await reviewEdit(f,remote);
  const laterUrl = "https://reading.example.test/later";
  const outcome = await f.store.publish(view,response(remote),async (_, version, combined) => {
    f.nodes.get("5").url = laterUrl;
    return live(version+1,combined);
  }, undefined, {title:"local",url:"remote"});
  assert.equal(outcome.state,"local-edited"); assert.equal(outcome.local.url,laterUrl);
  assert.deepEqual(outcome.link.base,{title:localEdit.title,url:serverEdit.url});
});

test("local status uses the latest link baseline and distinguishes local edit, deletion and unavailability", async () => {
  const { store, bind, fake, nodes } = fixture();
  const link = await bind();
  const advanced = (await store.reconcile(link, response(live(2, serverEdit)))).link;
  assert.deepEqual(await store.localStatus(link), { state: "current", link: advanced, local: serverEdit, remote: null });
  Object.assign(nodes.get("5"), localEdit);
  assert.deepEqual(await store.localStatus(link), { state: "local-edited", link: advanced, local: localEdit, remote: null });
  fake.readError = Error("Bookmark service unavailable");
  assert.equal((await store.localStatus(link)).state, "unavailable");
  fake.readError = null;
  nodes.delete("5");
  assert.equal((await store.localStatus(link)).state, "local-missing");
  await store.unlink(link);
  assert.equal((await store.localStatus(link)).state, "unavailable");
});
