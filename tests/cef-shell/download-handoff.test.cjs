"use strict";

const assert = require("node:assert/strict");
const test = require("node:test");
const handoff = require("../../cef-host/extension/download-handoff.js");
const durable = require("../../cef-host/extension/durable-downloads.js");

const id = "fixture-extension";
const page = "chrome-extension://" + id + "/durable-downloads.html";
const nonce = "12345678-1234-4234-abcd-123456789abc";
const fragment = "#prepare-" + nonce;
const address = "https://example.com/files/my%20archive.zip?token=fixture";
const message = { type: "naru:prepare-background-download", nonce };
const sender = { id, url: page, frameId: 0, tab: { id: 42 } };
const flush = () => new Promise((resolve) => setImmediate(resolve));

class FakeElement {
  listeners = new Map();
  children = [];
  value = "";
  disabled = false;
  textContent = "";
  setAttribute() {}
  removeAttribute() {}
  focus() { this.focused = true; }
  addEventListener(name, listener) { this.listeners.set(name, listener); }
  fire(name, event = {}) {
    return this.listeners.get(name)?.({ preventDefault() {}, ...event });
  }
}

function fakeDoc(ids) {
  const doc = new FakeElement();
  const elements = new Map(ids.map((name) => [name, new FakeElement()]));
  doc.visibilityState = "visible";
  doc.getElementById = (name) => elements.get(name);
  return doc;
}

function source(create = async () => ({ id: 42 })) {
  const win = new FakeElement();
  win.crypto = { randomUUID: () => nonce };
  let expire;
  win.setTimeout = (callback) => { expire = callback; return 1; };
  win.clearTimeout = () => { expire = undefined; };
  const doc = fakeDoc(["dq-url", "dq-prepare-background", "dq-prepare-status"]);
  const opened = [];
  let listener;
  const runtime = { id, getURL: () => page, onMessage: { addListener: (fn) => { listener = fn; } } };
  const tabs = { create: async (options) => { opened.push(options); return create(options); } };
  handoff.mountSource({ doc, win, runtime, tabs });
  const input = doc.getElementById("dq-url");
  const button = doc.getElementById("dq-prepare-background");
  const status = doc.getElementById("dq-prepare-status");
  return { win, input, button, status, opened, expire: () => expire?.(), listener };
}

function destination(reply) {
  const win = new FakeElement();
  const messages = [], replaced = [], requests = [];
  win.location = { hash: fragment };
  win.history = { replaceState: (state, title, url) => { replaced.push(url); win.location.hash = ""; } };
  win.chrome = { runtime: { getURL: () => page, sendMessage: async (body) => { messages.push(body); return reply; } } };
  const doc = fakeDoc(["dd-url", "dd-name", "dd-start", "dd-form", "dd-url-error", "dd-name-error", "dd-list", "dd-summary", "dd-status", "dd-refresh"]);
  const request = async (body) => { requests.push(body); return { ok: true, items: [] }; };
  const ctrl = durable.mount({ doc, win, request });
  return { win, doc, ctrl, messages, replaced, requests };
}

test("a trusted prepare click opens the fixed extension page with only an opaque nonce", async () => {
  const draft = source();
  draft.input.value = "  " + address + "  ";
  await draft.button.fire("click", { isTrusted: false });
  assert.deepEqual(draft.opened, []);
  await draft.button.fire("click", { isTrusted: true });
  assert.deepEqual(draft.opened, [{ url: page + fragment }]);
  for (const denied of [
    { ...sender, id: "foreign" }, { ...sender, url: "https://example.com/" },
    { ...sender, url: page + "?elsewhere" }, { ...sender, frameId: 2 },
    { ...sender, tab: { id: 43 } }, { ...sender, tab: undefined },
  ]) {
    draft.listener(message, denied, () => assert.fail("a different sender was answered"));
  }
  const replies = [];
  draft.listener({ ...message, nonce: "12345678-1234-4234-abcd-123456789abd" }, sender, () => assert.fail("a different nonce was answered"));
  draft.listener(message, sender, (reply) => replies.push(reply));
  draft.listener(message, sender, () => assert.fail("replayed claim was answered"));
  assert.deepEqual(replies, [{ url: address }]);
});

test("blank input opens a normal page and validation gives field feedback without opening", async () => {
  const draft = source();
  draft.input.value = "https://username:password@example.com/a";
  await draft.button.fire("click", { isTrusted: true });
  assert.deepEqual(draft.opened, []);
  assert.equal(draft.status.textContent, handoff.URL_ERRORS.userinfo);
  assert.equal(draft.input.focused, true);
  draft.input.value = "";
  draft.input.fire("input");
  assert.equal(draft.status.textContent, "");
  await draft.button.fire("click", { isTrusted: true });
  assert.deepEqual(draft.opened, [{ url: page }]);
});

test("early requests wait for the created tab, while stale and closed source drafts are dropped", async () => {
  for (const outcome of ["arrives", "expires", "closes"]) {
    let finishCreate;
    const draft = source(() => new Promise((resolve) => { finishCreate = resolve; }));
    draft.input.value = address;
    const prepare = draft.button.fire("click", { isTrusted: true });
    await draft.button.fire("click", { isTrusted: true });
    assert.equal(draft.opened.length, 1);
    const allowed = [], wrongTab = [];
    draft.listener(message, { ...sender, tab: { id: 43 } }, (reply) => wrongTab.push(reply));
    assert.equal(draft.listener(message, { ...sender, url: page + fragment }, (reply) => allowed.push(reply)), true);
    if (outcome === "expires") draft.expire();
    if (outcome === "closes") draft.win.fire("pagehide");
    finishCreate({ id: 42 });
    await prepare;
    assert.deepEqual(wrongTab.filter(Boolean), []);
    assert.deepEqual(allowed.filter(Boolean), outcome === "arrives" ? [{ url: address }] : []);
    draft.listener(message, sender, () => assert.fail("a completed or expired claim was answered"));
  }
});

test("the destination clears the nonce, suggests a filename and starts only on a trusted confirmation", async () => {
  const { win, doc, ctrl, messages, replaced, requests } = destination({ url: address });
  await flush();
  const input = doc.getElementById("dd-url"), name = doc.getElementById("dd-name");
  assert.equal(input.value, address);
  assert.equal(name.value, "my archive.zip");
  assert.equal(win.location.hash, "");
  assert.deepEqual(replaced, [page]);
  assert.deepEqual(messages, [message]);
  await doc.getElementById("dd-form").fire("submit");
  await doc.getElementById("dd-start").fire("click", { isTrusted: false });
  assert.deepEqual(requests, [{ action: "list" }]);
  name.value = "confirmed.zip";
  name.fire("input");
  await doc.getElementById("dd-start").fire("click", { isTrusted: true });
  assert.deepEqual(requests.filter(({ action }) => action === "start"), [
    { action: "start", url: address, name: "confirmed.zip" },
  ]);
  ctrl.dispose();
});

test("a delayed, absent or invalid reply leaves the user's destination draft alone", async () => {
  for (const outcome of ["edit address", "edit filename", "clear address", "leave page", "no draft", "invalid draft"]) {
    let reply;
    const { win, doc, ctrl, requests } = destination(new Promise((resolve) => { reply = resolve; }));
    const input = doc.getElementById("dd-url"), name = doc.getElementById("dd-name");
    if (outcome === "edit address") { input.value = "https://example.com/other.zip"; input.fire("input"); }
    if (outcome === "edit filename") { name.value = "own.zip"; name.fire("input"); }
    if (outcome === "clear address") input.fire("input");
    if (outcome === "leave page") win.fire("pagehide");
    const values = [input.value, name.value];
    reply(outcome === "no draft" ? undefined : { url: outcome === "invalid draft" ? "file:///C:/no" : address });
    await flush();
    assert.deepEqual([input.value, name.value], values, outcome);
    assert.deepEqual(requests, [{ action: "list" }]);
    ctrl.dispose();
  }
});
