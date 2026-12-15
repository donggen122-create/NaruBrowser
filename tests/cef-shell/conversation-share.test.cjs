"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const share = require("../../cef-host/extension/conversation-share.js");
const sync = require("../../cef-host/extension/cloud-sync.js");
const D = require("./fake-dom.cjs");

const token = "test-device." + "A".repeat(43);
const target = { endpoint: "https://sync.example.test", account_id: "account" };
const draft = { title: "제목", messages: [{ role: "user", text: "안녕" }, { role: "assistant", text: "<b>반가워요</b>" }] };
const reply = (status, body) => ({ ok: true, status, body });
const nonce = "0123456789abcdef0123456789abcdef";
const DAY = 86400;

function counter() {
  let seed = 0;
  return (size) => new Uint8Array(size).fill(++seed);
}
const meta = (id, over = {}) => ({
  id, generation: 3, title: "제목", owner_device: "d", message_count: 2, created_at: 10,
  expires_at: 1000, status: "active", ...over,
});

test("title and message boundaries are exact in UTF-8 bytes", () => {
  assert.equal(share.titleOf("가".repeat(40)), "가".repeat(40));
  assert.throws(() => share.titleOf("가".repeat(40) + "a"), /120/);
  assert.equal(share.titleOf("a".repeat(120)).length, 120);
  for (const bad of ["", "   ", "a\nb", "a\u0000", "a\u007f"]) assert.throws(() => share.titleOf(bad));

  const message = (text, role = "user") => ({ role, text });
  assert.equal(share.messagesOf(Array.from({ length: 100 }, () => message("a"))).length, 100);
  assert.throws(() => share.messagesOf(Array.from({ length: 101 }, () => message("a"))));
  assert.throws(() => share.messagesOf([]));
  assert.equal(share.messagesOf([message("a".repeat(8192))]).length, 1);
  assert.throws(() => share.messagesOf([message("a".repeat(8193))]));
  assert.throws(() => share.messagesOf([message("가".repeat(2731))]), "8193 bytes");
  const full = Array.from({ length: 4 }, () => message("a".repeat(8192)));
  assert.equal(share.messagesOf(full).length, 4);
  assert.throws(() => share.messagesOf([...full, message("a")]));
  assert.equal(share.messagesOf([message("줄\n바꿈\t탭\r")]).length, 1);
  for (const bad of [message("a\u0000"), message("a\u001b"), message("a", "system"), message("  "), { role: "user" }]) {
    assert.throws(() => share.messagesOf([bad]));
  }
  assert.throws(() => share.snapshotOf({ title: 5, messages: [message("a")] }));
  assert.equal(share.snapshotOf({ title: "a".repeat(500), messages: [message("a")] }).title.length, 500);
});

test("endpoint rules match the bookmark screen's parser", () => {
  for (const endpoint of [
    "http://localhost:48730", "http://127.0.0.1:48730", "http://[::1]:48730", "https://sync.example.test",
    "http://sync.example.test", "http://localhost.example.test", "https://a:b@example.test",
    "https://example.test/path", "https://example.test/?key=data", "https://example.test#token",
    "https://example.test/?", "file:///C:/", "",
  ]) {
    const input = { endpoint, account_id: "account", object_id: "x" };
    let expected = null;
    try { expected = sync.targetOf(input).endpoint; } catch {}
    if (expected) assert.equal(share.targetOf(input).endpoint, expected);
    else assert.throws(() => share.targetOf(input), endpoint);
  }
  assert.throws(() => share.targetOf({ ...target, account_id: "a/b" }));
});

test("an unknown outcome retries with the same ID and secret, a changed request does not", async () => {
  const sent = [];
  const outcomes = [{ ok: false }, reply(503, {})];
  const client = share.createShares(async (command) => {
    sent.push(command);
    return outcomes.shift() || reply(201, meta(command.body.id));
  }, counter());

  await assert.rejects(client.create(target, token, draft, 7 * DAY), /다시 사용/);
  await assert.rejects(client.create(target, token, draft, 7 * DAY), /다시 사용/);
  const done = await client.create(target, token, draft, 7 * DAY);
  assert.equal(new Set(sent.map((c) => c.body.id)).size, 1);
  assert.equal(new Set(sent.map((c) => c.body.share_secret)).size, 1);
  assert.deepEqual(Object.keys(sent[0]).sort(), ["account_id", "body", "endpoint", "operation", "token", "type"]);
  assert.equal(sent[0].operation, "share_create");
  assert.deepEqual(Object.keys(sent[0].body).sort(), ["id", "messages", "share_secret", "title", "ttl_seconds"]);
  assert.match(sent[0].body.share_secret, /^[0-9a-f]{64}$/);
  assert.equal(done.link, `https://sync.example.test/share#account/${sent[0].body.id}/3/${sent[0].body.share_secret}`);

  // Success clears the pending ID.
  const first = sent[0].body.id;
  await client.create(target, token, draft, 7 * DAY);
  assert.notEqual(sent.at(-1).body.id, first);
});

test("changed settings and definite rejections start over; bad replies stay ambiguous", async () => {
  const sent = [];
  let next = () => reply(201, null);
  const client = share.createShares(async (command) => { sent.push(command); return next(command); }, counter());
  const ok = (command) => reply(201, meta(command.body.id));

  next = () => ({ ok: false });
  await assert.rejects(client.create(target, token, draft, DAY));
  await assert.rejects(client.create(target, token, { ...draft, title: "다른 제목" }, DAY));
  await assert.rejects(client.create(target, token, draft, 30 * DAY));
  await assert.rejects(client.create({ ...target, account_id: "other" }, token, draft, DAY));
  assert.equal(new Set(sent.map((c) => c.body.id)).size, 4);

  sent.length = 0;
  next = (command) => reply(201, meta(command.body.id, { generation: 0 }));
  await assert.rejects(client.create(target, token, draft, DAY), /다시 사용/);
  next = (command) => reply(201, meta("another-id"));
  await assert.rejects(client.create(target, token, draft, DAY), /다시 사용/);
  next = (command) => reply(201, meta(command.body.id, { status: "revoked" }));
  await assert.rejects(client.create(target, token, draft, DAY), /다시 사용/);
  assert.equal(new Set(sent.map((c) => c.body.id)).size, 1);

  next = () => reply(409, {});
  await assert.rejects(client.create(target, token, draft, DAY), /새 ID/);
  next = ok;
  await client.create(target, token, draft, DAY);
  assert.equal(new Set(sent.map((c) => c.body.id)).size, 2, "a definite 409 discards the pending ID");

  const before = sent.length;
  await assert.rejects(client.create(target, "bad-token", draft, DAY), /토큰/);
  await assert.rejects(client.create(target, token, { ...draft, title: "가".repeat(41) }, DAY), /120/);
  await assert.rejects(client.create(target, token, draft, 5), /기간/);
  assert.equal(sent.length, before, "invalid input never reaches the bridge");
});

test("list and revoke use the fixed operations; an admin token is accepted", async () => {
  const sent = [];
  const admin = "B".repeat(43);
  const client = share.createShares(async (command) => {
    sent.push(command);
    if (command.operation === "share_list") return reply(200, { shares: [meta("one"), meta("two")] });
    return command.object_id === "one" ? reply(200, meta("one", { status: "revoked" })) : reply(404, {});
  });
  assert.equal((await client.list(target, admin)).length, 2);
  assert.deepEqual(sent[0], { type: "naru_device_request", ...target, token: admin, operation: "share_list" });
  assert.equal((await client.revoke(target, token, "one")).status, "revoked");
  assert.deepEqual(sent[1], { type: "naru_device_request", ...target, token, operation: "share_revoke", object_id: "one" });
  await assert.rejects(client.revoke(target, token, "two"), /이미 없거나/);
  await assert.rejects(client.revoke(target, token, "a/b"));
});

function screen({ hash = "", send, clipboard } = {}) {
  const doc = D.makeDoc();
  const names = ["endpoint", "account", "token", "list", "items", "revoke-box", "revoke-note",
    "revoke-confirm", "revoke-cancel", "draft", "title", "title-note", "messages", "ttl", "confirm",
    "create", "result", "link", "copy", "status"];
  const nodes = Object.fromEntries(names.map((name) => [name, doc.createElement("div")]));
  for (const name of ["items", "messages"]) {
    Object.defineProperty(nodes[name], "firstChild", { get: () => nodes[name].children[0] });
  }
  nodes.ttl.value = String(7 * DAY);
  doc.getElementById = (id) => nodes[id.slice("share-".length)];
  const win = D.fakeWin();
  win.location.hash = hash;
  win.navigator = { clipboard: { writeText: clipboard || (async () => {}) } };
  const commands = [];
  const channels = [];
  class Channel {
    constructor(name) { this.name = name; this.posted = []; this.closed = false; this.handlers = []; channels.push(this); }
    addEventListener(type, fn) { if (type === "message") this.handlers.push(fn); }
    postMessage(value) { this.posted.push(value); }
    close() { this.closed = true; }
    deliver(data) { for (const fn of this.handlers) fn({ data }); }
  }
  share.mount({
    doc, win, Channel, random: counter(),
    api: { command: async (body) => { commands.push(body); return send(body); } },
  });
  return { nodes, win, commands, channels };
}

async function fill(nodes) {
  nodes.endpoint.value = target.endpoint;
  nodes.account.value = target.account_id;
  nodes.token.value = token;
  await nodes.token.fire("input");
}

test("opening the page or receiving a draft sends nothing; upload needs explicit confirmation", async () => {
  const s = screen({ hash: "#" + nonce, send: (body) => reply(201, meta(body.body.id, { title: body.body.title })) });
  assert.equal(s.channels.length, 1);
  assert.equal(s.channels[0].name, "naru-share-draft-" + nonce);
  assert.deepEqual(s.channels[0].posted, [{ type: "ready" }]);
  assert.equal(s.nodes.draft.hidden, true);

  s.channels[0].deliver({ type: "other" });
  assert.equal(s.channels[0].closed, false, "only a draft message ends the wait");
  s.channels[0].deliver({ type: "draft", snapshot: { title: "가".repeat(60), messages: draft.messages } });
  assert.equal(s.channels[0].closed, true);
  s.channels[0].deliver({ type: "draft", snapshot: draft });
  assert.equal(s.nodes.title.value, "가".repeat(60), "a second draft is ignored");
  assert.equal(s.nodes.draft.hidden, false);
  const body = s.nodes.messages.children[1].children[1];
  assert.equal(body.tagName, "PRE");
  assert.equal(body.textContent, "<b>반가워요</b>");

  await fill(s.nodes);
  assert.equal(s.nodes.create.disabled, true, "the title is too long and nothing is confirmed");
  assert.match(s.nodes["title-note"].textContent, /120/);
  s.nodes.title.value = "가".repeat(40);
  await s.nodes.title.fire("input");
  assert.equal(s.nodes.create.disabled, true, "still unconfirmed");
  s.nodes.confirm.checked = true;
  await s.nodes.confirm.fire("change");
  assert.equal(s.nodes.create.disabled, false);
  assert.deepEqual(s.commands, [], "nothing was sent so far");

  await s.nodes.create.click();
  assert.equal(s.commands.length, 1);
  assert.equal(s.commands[0].operation, "share_create");
  assert.equal(s.nodes.confirm.checked, false, "each upload needs a new confirmation");
  assert.match(s.nodes.link.textContent, /^https:\/\/sync\.example\.test\/share#account\/[0-9a-f]{32}\/3\/[0-9a-f]{64}$/);
  assert.equal(s.nodes.result.hidden, false);
  assert.equal(s.win.opened.length, 0, "the link is never opened");
  await s.nodes.create.click();
  assert.equal(s.commands.length, 1, "without confirmation the button does nothing");
});

test("a draft is dropped on timeout, pagehide, or an invalid payload; no hash means plain management", async () => {
  const plain = screen({ send: () => reply(200, { shares: [] }) });
  assert.equal(plain.channels.length, 0);
  for (const hash of ["#" + nonce.toUpperCase(), "#" + nonce + "0", "#" + nonce.slice(1), "#x" + nonce.slice(1)]) {
    assert.equal(screen({ hash, send: () => reply(200, {}) }).channels.length, 0, hash);
  }

  const late = screen({ hash: "#" + nonce, send: () => reply(200, {}) });
  late.win.runTimers();
  assert.equal(late.channels[0].closed, true);
  late.channels[0].deliver({ type: "draft", snapshot: draft });
  assert.equal(late.nodes.draft.hidden, true);

  const bad = screen({ hash: "#" + nonce, send: () => reply(200, {}) });
  bad.channels[0].deliver({ type: "draft", snapshot: { title: "t", messages: [{ role: "system", text: "x" }] } });
  assert.equal(bad.channels[0].closed, true);
  assert.equal(bad.nodes.draft.hidden, true);
  assert.equal(bad.nodes.status.attributes["data-error"], "");

  const left = screen({ hash: "#" + nonce, send: () => reply(200, {}) });
  left.win.listeners.pagehide[0]();
  assert.equal(left.channels[0].closed, true);
});

test("an owner can list and revoke a named share without a draft; credentials clear stale results", async () => {
  const list = [meta("one", { title: "<i>하나</i>" }), meta("two", { status: "expired" })];
  const s = screen({
    send: (body) => body.operation === "share_list" ? reply(200, { shares: list })
      : reply(200, meta(body.object_id, { status: "revoked" })),
  });
  assert.equal(s.nodes.list.disabled, true);
  await fill(s.nodes);
  assert.equal(s.nodes.list.disabled, false);
  assert.deepEqual(s.commands, []);
  await s.nodes.list.click();
  assert.equal(s.nodes.items.children.length, 2);
  const rows = s.nodes.items.children;
  assert.equal(rows[0].children[0].textContent, "<i>하나</i>");
  assert.equal(rows[1].children.length, 2, "an expired share has no revoke button");
  await rows[0].children[2].click();
  assert.equal(s.nodes["revoke-box"].hidden, false);
  assert.match(s.nodes["revoke-note"].textContent, /<i>하나<\/i>/);
  assert.equal(s.commands.length, 1, "choosing a share does not revoke it");
  await s.nodes["revoke-cancel"].click();
  assert.equal(s.commands.length, 1);
  await s.nodes.items.children[0].children[2].click();
  await s.nodes["revoke-confirm"].click();
  assert.deepEqual(s.commands[1], { type: "naru_device_request", ...target, token, operation: "share_revoke", object_id: "one" });
  assert.match(s.nodes.items.children[0].children[1].textContent, /폐기됨/);
  assert.equal(s.nodes.items.children[0].children.length, 2);

  await s.nodes.account.fire("input");
  assert.equal(s.nodes.token.value, "", "an account change clears the token");
  assert.equal(s.nodes.items.children.length, 0);
  assert.equal(s.nodes.list.disabled, true);
  s.nodes.token.value = token;
  await s.nodes.token.fire("input");
  assert.equal(s.nodes.token.value, token, "editing the token keeps it");
  await s.nodes.endpoint.fire("input");
  assert.equal(s.nodes.token.value, "");
});

test("a response arriving after the page was left is ignored, and busy state disables the controls", async () => {
  let release;
  const s = screen({ send: () => new Promise((resolve) => { release = resolve; }) });
  await fill(s.nodes);
  const pending = s.nodes.list.click();
  assert.equal(s.nodes.list.disabled, true);
  assert.equal(s.nodes.token.disabled, true);
  s.win.listeners.pagehide[0]();
  assert.equal(s.nodes.token.value, "");
  release(reply(200, { shares: [meta("one")] }));
  await pending;
  assert.equal(s.nodes.items.children.length, 0);
  assert.equal(s.nodes.list.disabled, true);
  assert.equal(s.nodes.token.disabled, false);
});

test("copy writes only after the owner presses it, and a denied clipboard is reported", async () => {
  const written = [];
  let deny = false;
  const s = screen({
    hash: "#" + nonce,
    send: (body) => reply(201, meta(body.body.id)),
    clipboard: async (text) => { if (deny) throw new Error("denied"); written.push(text); },
  });
  assert.equal(s.nodes.copy.disabled, true);
  s.channels[0].deliver({ type: "draft", snapshot: draft });
  await fill(s.nodes);
  s.nodes.confirm.checked = true;
  await s.nodes.create.click();
  assert.equal(s.nodes.copy.disabled, false);
  assert.deepEqual(written, []);
  await s.nodes.copy.click();
  assert.deepEqual(written, [s.nodes.link.textContent]);
  deny = true;
  await s.nodes.copy.click();
  assert.match(s.nodes.status.textContent, /복사하지 못했습니다/);
  assert.equal(s.nodes.status.attributes["data-error"], "");
});
