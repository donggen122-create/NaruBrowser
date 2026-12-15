"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const { randomUUID } = require("node:crypto");
const D = require("./fake-dom.cjs");
const { mount, OBJECT_ID, KIND } = require("../../cef-host/extension/shortcut-sync.js");
const { KEY, changeLink } = require("../../cef-host/extension/newtab-shortcuts.js");

const endpoint = "https://sync.example.test";
const token = "laptop." + "A".repeat(43);
const anotherToken = "desktop." + "B".repeat(43);
const a = { title: "첫째", url: "https://example.test/start?q=2#top" };
const b = { title: "<b>둘째</b>", url: "http://example.test/end" };
const stored = (id, link) => ({ id, ...link });
const wire = (links) => ({ kind: KIND, links });
const copy = (links, version = 1) => ({ id: OBJECT_ID, version, deleted: false, value: wire(links) });
const reply = (status, body) => ({ ok: true, status, body });

function server(initial = { id: OBJECT_ID, version: 0, deleted: false, value: null }) {
  const source = { current: initial, requests: [], override: null };
  source.command = async (cmd) => {
    source.requests.push(cmd);
    if (source.override) return source.override(cmd);
    if (cmd.operation === "shortcuts_get") return reply(200, source.current);
    if (cmd.body.expected_version !== source.current.version) return reply(409, { current_version: source.current.version });
    assert.match(cmd.operation, /^shortcuts_(put|delete)$/);
    source.current = {
      id: OBJECT_ID, version: source.current.version + 1,
      deleted: cmd.operation === "shortcuts_delete", value: cmd.body.value ?? null,
    };
    return reply(200, source.current);
  };
  return source;
}

function page(source, initial, deviceToken = token, outbox) {
  const doc = D.makeDoc();
  const win = D.fakeWin();
  const ids = ["queue-upload", "queue-delete", "upload", "read", "delete", "preview", "preview-title", "preview-account", "preview-links", "preview-note", "status", "confirm", "cancel"];
  const ui = Object.fromEntries(ids.map((id) => [id, doc.createElement("div")]));
  for (const id of ["endpoint", "account", "token"]) ui[id] = doc.createElement("input");
  doc.getElementById = (id) => ui[id.replace(/^sync-(shortcuts-)?/, "")];
  const list = ui["preview-links"];
  list.replaceChildren = () => { while (list.children.length) list.removeChild(list.children[0]); };
  let links = initial;
  let lockQueue = Promise.resolve();
  let locked = false;
  const listeners = [];
  const writes = [];
  const setLocal = (value) => {
    const oldValue = links;
    links = structuredClone(value);
    for (const listener of listeners) listener({ [KEY]: { oldValue, newValue: links } }, "local");
  };
  const area = {
    async get(key) { assert.equal(key, KEY); return { [KEY]: structuredClone(links) }; },
    async set(value) {
      assert.equal(locked, true, "profile storage writes share the new-tab lock");
      assert.deepEqual(Object.keys(value), [KEY]);
      writes.push(structuredClone(value));
      setLocal(value[KEY]);
    },
  };
  const locks = {
    request(key, run) {
      assert.equal(key, KEY);
      const job = lockQueue.then(async () => {
        locked = true;
        try { return await run(); } finally { locked = false; }
      });
      lockQueue = job.catch(() => {});
      return job;
    },
  };
  win.crypto = { randomUUID };
  win.navigator = { locks };
  const chrome = { storage: { local: area, onChanged: { addListener(fn) { listeners.push(fn); } } } };
  mount({ doc, win, api: { command: source.command }, chrome, outbox });
  ui.endpoint.value = endpoint;
  ui.account.value = "account";
  ui.token.value = deviceToken;
  return { doc, win, ui, writes, area, locks, local: () => links, setLocal, silentlySetLocal: (value) => { links = value; } };
}

const operations = (s) => s.requests.map((cmd) => cmd.operation);

test("shortcut reservations review local links and only allow deleting the reviewed dedicated server copy", async () => {
  let plan, readAgain;
  const outbox = {invalidate() {}, async prepare(_action, _source, readPlan) {
    readAgain = readPlan; plan = await readPlan();
  }};
  const remote = server(copy([b], 3));
  const p = page(remote, [stored("one", a)], token, outbox);
  await p.ui.token.fire("input");
  await p.ui["queue-upload"].click();
  assert.equal(plan.expected_version, 0);
  assert.deepEqual(plan.value, wire([a]));
  assert.equal(plan.scope, "shortcuts");
  assert.equal(plan.target.object_id, OBJECT_ID);
  assert.equal(p.ui["queue-delete"].hidden, true);
  assert.deepEqual(remote.requests, []);
  await p.ui.upload.click();
  await p.ui["queue-upload"].click();
  assert.equal(plan.expected_version, 3);
  assert.match(plan.change, /1개.*교체/);
  p.silentlySetLocal([stored("two", b)]);
  await assert.rejects(readAgain(), /바뀌었습니다/);
  await p.ui.read.click();
  await p.ui["queue-delete"].click();
  assert.equal(plan.expected_version, 3);
  assert.deepEqual(plan.value.links, [b]);
  await p.ui.cancel.click();
  await assert.rejects(readAgain(), /먼저/);
  assert.deepEqual(operations(remote), ["shortcuts_get", "shortcuts_get"]);
});

test("upload previews the whole ordered payload and only confirmation sends it with the observed version", async () => {
  const remote = server(copy([b, a], 4));
  const p = page(remote, [stored("a", a), stored("b", b)]);
  assert.deepEqual(remote.requests, []);
  await p.ui.upload.click();
  assert.equal(p.ui.preview.hidden, false);
  assert.equal(p.ui.confirm.textContent, "서버 사본 교체");
  assert.equal(p.doc.activeElement, p.ui["preview-title"]);
  assert.match(p.ui["preview-account"].textContent, /서버 버전 4/);
  assert.deepEqual(p.ui["preview-links"].children.map(D.text), [`${a.title}\n${a.url}`, `${b.title}\n${b.url}`]);
  assert.deepEqual(remote.requests, [{ type: "naru_device_request", endpoint, account_id: "account", token, operation: "shortcuts_get" }]);
  await p.ui.confirm.click();
  assert.deepEqual(remote.requests[1], {
    type: "naru_device_request", endpoint, account_id: "account", token, operation: "shortcuts_put",
    body: { expected_version: 4, value: wire([a, b]) },
  });
  assert.match(p.ui.status.textContent, /2개를 서버에 저장/);
  assert.deepEqual(p.writes, []);
  assert.equal(p.ui.preview.hidden, true);
  assert.deepEqual(p.ui["preview-links"].children, []);
  await p.ui.upload.click();
  assert.match(p.ui["preview-note"].textContent, /서버 사본과 같습니다/);
  assert.equal(p.ui.confirm.disabled, true);
  await p.ui.confirm.click();
  assert.deepEqual(operations(remote), ["shortcuts_get", "shortcuts_put", "shortcuts_get"]);
});

test("another profile appends only missing addresses in server order with new UUIDs", async () => {
  const c = { title: "셋째", url: "https://example.test/third" };
  const d = { title: "넷째", url: "https://example.test/fourth" };
  const remote = server();
  const sender = page(remote, [stored("source-b", b), stored("source-a", a), stored("source-d", d)]);
  const local = [stored("a", { ...a, title: "내 제목" }), stored("c", c)];
  const receiver = page(remote, local, anotherToken);
  await sender.ui.upload.click();
  await sender.ui.confirm.click();
  await receiver.ui.read.click();
  assert.deepEqual(receiver.writes, []);
  assert.equal(receiver.ui.confirm.textContent, "이 프로필에 2개 추가");
  assert.match(D.text(receiver.ui["preview-links"]), /이미 있는 주소/);
  assert.equal(remote.requests.at(-1).token, anotherToken);
  await receiver.ui.confirm.click();
  assert.equal(receiver.writes.length, 1);
  assert.deepEqual(receiver.local().slice(0, 2), local);
  assert.deepEqual(receiver.local().slice(2).map(({ title, url }) => ({ title, url })), [b, d]);
  for (const { id } of receiver.local().slice(2)) assert.match(id, /^[a-f0-9-]{36}$/);
  assert.equal(new Set(receiver.local().map((link) => link.id)).size, 4);
  await receiver.ui.read.click();
  assert.match(receiver.ui["preview-note"].textContent, /추가할 새 주소가 없습니다/);
  assert.equal(receiver.ui.confirm.disabled, true);
  await receiver.ui.confirm.click();
  assert.equal(receiver.writes.length, 1);
  assert.deepEqual(operations(remote), ["shortcuts_get", "shortcuts_put", "shortcuts_get", "shortcuts_get"]);
});

test("capacity blocks the complete receive and concurrent new-tab edits invalidate a queued receive", async () => {
  const remote = server(copy([a, b]));
  const initial = Array.from({ length: 11 }, (_, n) => stored(`link-${n}`, { title: `링크 ${n}`, url: `https://example.test/local/${n}` }));
  const p = page(remote, initial);
  await p.ui.read.click();
  assert.match(p.ui["preview-note"].textContent, /총 13개.*한도 12개/);
  assert.equal(p.ui.confirm.disabled, true);
  await p.ui.confirm.click();
  assert.deepEqual(p.writes, []);

  p.setLocal(initial.slice(0, 10));
  await p.ui.read.click();
  assert.equal(p.ui.confirm.disabled, false, "exactly twelve is allowed");
  const edit = changeLink(p.area, p.locks, null, initial.at(-1));
  await p.ui.confirm.click();
  await edit;
  assert.deepEqual(p.local(), initial);
  assert.equal(p.writes.length, 1, "only the preceding new-tab edit wrote storage");
  assert.match(p.ui.status.textContent, /바로가기가 바뀌었습니다/);
  assert.equal(p.ui.preview.hidden, true);
  await p.ui.confirm.click();
  assert.equal(p.writes.length, 1);
});

test("the server's valid noncanonical addresses are normalized before preview and deduplication", async () => {
  const home = { title: "홈", url: "https://example.test/" };
  const s = server(copy([a, { ...home, url: "HTTPS://EXAMPLE.TEST:443" }]));
  const p = page(s, [stored("home", { ...home, title: "내 홈" })]);
  await p.ui.read.click();
  assert.equal(p.ui.confirm.textContent, "이 프로필에 1개 추가");
  assert.match(D.text(p.ui["preview-links"].children[1]), /https:\/\/example\.test\/\n이미 있는 주소/);
  await p.ui.confirm.click();
  assert.equal(p.local()[0].title, "내 홈");
  assert.equal(p.local()[1].url, a.url);
});

test("unsafe, malformed, and oversized data is refused without a partial plan", async () => {
  const duplicate = { ...a, title: "또 같은 주소" };
  const guests = [
    [],
    [a, { ...b, url: "https://name:password@example.test/" }],
    [a, { ...b, url: "file:///etc/example" }],
    [a, { ...b, url: "/relative" }],
    [a, { ...b, url: "https://example.test/" + "p".repeat(2048) }],
    [a, { ...b, url: "https://example.test/" + "가".repeat(300) }],
    [a, { ...b, title: " " }], [a, { ...b, title: " 홈 " }], [a, { ...b, title: "x".repeat(81) }],
    [a, { ...b, extra: "secret" }], [a, duplicate], [b, { ...b, url: "HTTP://EXAMPLE.TEST:80/end" }], Array(13).fill(a),
  ];
  for (const links of guests) {
    const s = server(copy(links));
    const p = page(s, []);
    await p.ui.read.click();
    assert.equal(p.ui.preview.hidden, true);
    assert.equal(p.ui.status.getAttribute("data-error"), "");
    await p.ui.confirm.click();
    assert.deepEqual(p.writes, []);
    assert.deepEqual(operations(s), ["shortcuts_get"]);
  }
  for (const links of [[null, stored("a", a)], [stored("a", a), stored("b", duplicate)], Array(13).fill(stored("a", a))]) {
    const s = server();
    const p = page(s, links);
    await p.ui.upload.click();
    assert.equal(p.ui.preview.hidden, true);
    assert.equal(p.ui.status.getAttribute("data-error"), "");
    assert.deepEqual(s.requests, []);
  }
});

test("an empty local profile cannot prepare an empty upload", async () => {
  const s = server(copy([a]));
  const p = page(s, undefined);
  await p.ui.upload.click();
  assert.equal(p.ui.preview.hidden, true);
  assert.match(p.ui.status.textContent, /보낼 바로가기가 없습니다/);
  await p.ui.confirm.click();
  assert.deepEqual(s.requests, []);
});

test("account, token, storage changes, and pagehide revoke a pending upload", async () => {
  const s = server();
  const p = page(s, [stored("a", a)]);
  await p.ui.upload.click();
  p.ui.token.value = anotherToken;
  await p.ui.token.fire("input");
  assert.equal(p.ui.preview.hidden, true);
  await p.ui.confirm.click();
  await p.ui.upload.click();
  p.ui.account.value = "different-account";
  await p.ui.confirm.click();
  assert.match(p.ui.status.textContent, /연결 정보가 바뀌었습니다/);
  await p.ui.upload.click();
  p.silentlySetLocal([stored("b", b)]);
  await p.ui.confirm.click();
  assert.match(p.ui.status.textContent, /바로가기가 바뀌었습니다/);
  await p.ui.upload.click();
  p.setLocal([stored("a", a)]);
  assert.equal(p.ui.preview.hidden, true);
  await p.ui.confirm.click();
  await p.ui.upload.click();
  for (const handler of p.win.listeners.pagehide) handler({});
  assert.equal(p.ui.token.value, "");
  assert.equal(p.ui.preview.hidden, true);
  await p.ui.confirm.click();
  assert.deepEqual(operations(s), Array(5).fill("shortcuts_get"));
  assert.deepEqual(p.writes, []);
});

test("upload conflicts and unclear write responses require a fresh preview", async () => {
  const s = server(copy([a], 1));
  const p = page(s, [stored("b", b)]);
  await p.ui.upload.click();
  s.current = copy([a, b], 2);
  await p.ui.confirm.click();
  assert.match(p.ui.status.textContent, /서버 사본이 바뀌었습니다/);
  assert.deepEqual(s.current.value, wire([a, b]));
  await p.ui.confirm.click();
  assert.deepEqual(operations(s), ["shortcuts_get", "shortcuts_put"]);

  await p.ui.upload.click();
  s.override = () => reply(200, copy([a], 3));
  await p.ui.confirm.click();
  assert.match(p.ui.status.textContent, /업로드 결과를 확인하지 못했습니다/);
  await p.ui.confirm.click();
  assert.deepEqual(operations(s), ["shortcuts_get", "shortcuts_put", "shortcuts_get", "shortcuts_put"]);
});

test("delete separately confirms the read version with no local write and supports recreation", async () => {
  const remote = server(copy([a], 8));
  const initial = [stored("b", b)];
  const p = page(remote, initial);
  await p.ui.delete.click();
  assert.match(p.ui["preview-title"].textContent, /삭제할까요/);
  assert.deepEqual(operations(remote), ["shortcuts_get"]);
  await p.ui.cancel.click();
  assert.equal(p.ui.preview.hidden, true);
  await p.ui.confirm.click();
  await p.ui.delete.click();
  remote.current = copy([a, b], 9);
  await p.ui.confirm.click();
  assert.match(p.ui.status.textContent, /서버 사본이 바뀌었습니다/);
  assert.deepEqual(remote.requests.at(-1).body, { expected_version: 8 });
  await p.ui.confirm.click();
  assert.equal(operations(remote).filter((op) => op === "shortcuts_delete").length, 1);
  await p.ui.delete.click();
  await p.ui.confirm.click();
  assert.deepEqual(remote.requests.at(-1).body, { expected_version: 9 });
  assert.match(p.ui.status.textContent, /서버 사본만 삭제/);
  assert.deepEqual(p.local(), initial);
  assert.deepEqual(p.writes, []);
  await p.ui.read.click();
  assert.match(p.ui.status.textContent, /삭제되었습니다/);
  await p.ui.upload.click();
  await p.ui.confirm.click();
  assert.deepEqual(remote.requests.at(-1).body, { expected_version: 10, value: wire([b]) });
});

test("old servers returning 404 never receive a shortcut write", async () => {
  const s = server();
  s.override = () => reply(404, { error: "not_found" });
  const p = page(s, [stored("a", a)]);
  for (const action of ["upload", "read", "delete"]) {
    await p.ui[action].click();
    assert.equal(p.ui.preview.hidden, true);
    assert.match(p.ui.status.textContent, /서버를 업데이트하세요/);
    await p.ui.confirm.click();
  }
  assert.deepEqual(operations(s), Array(3).fill("shortcuts_get"));
  assert.deepEqual(p.writes, []);
});
