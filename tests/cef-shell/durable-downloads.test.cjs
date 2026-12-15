"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const dd = require("../../cef-host/extension/durable-downloads.js");

const EXT = path.join(__dirname, "..", "..", "cef-host", "extension");
const flush = async () => { for (let i = 0; i < 6; i += 1) await new Promise((resolve) => setImmediate(resolve)); };
const item = (id, state, over = {}) => ({ id, name: id + ".zip", state, received: 10, total: 100, ...over });

// In-memory host: no network, no files. Records every request body.
function makeHost(handler) {
  const calls = [];
  const request = async (body, kind) => { calls.push(JSON.parse(JSON.stringify(body))); return handler(body, kind); };
  return { calls, request, actions: () => calls.map((c) => c.action) };
}

function open(host) {
  const timers = [];
  const cleared = [];
  const ctrl = dd.createController({
    request: host.request,
    setInterval: (fn) => { timers.push(fn); return timers.length; },
    clearInterval: (id) => cleared.push(id),
  });
  ctrl.setVisible(true);
  return { ctrl, timers, cleared };
}

test("address validation accepts direct HTTPS (and loopback HTTP for development) and rejects everything else", () => {
  for (const good of ["https://example.com/a.zip", "https://example.com:8443/a?b=1", "http://localhost:8080/x", "http://127.0.0.1/x", "http://[::1]:9/x"]) {
    assert.equal(dd.checkUrl(good), null, good);
  }
  const bad = {
    "https://user:pw@example.com/a": "userinfo",
    "https://@example.com/a": "userinfo",
    "https://example.com/a#frag": "fragment",
    "https://example.com/a#": "fragment",
    "http://example.com/a": "scheme",
    "ftp://example.com/a": "scheme",
    "file:///C:/a": "scheme",
    "javascript:alert(1)": "scheme",
    "data:text/plain,hi": "scheme",
    "https://exa mple.com/a": "space",
    "https://example.com/a\n": null, // trailing whitespace is trimmed, not rejected
    "https:\\\\example.com\\a": "invalid",
    "example.com/a": "invalid",
    "": "empty",
    "   ": "empty",
  };
  for (const [value, expected] of Object.entries(bad)) assert.equal(dd.checkUrl(value), expected, JSON.stringify(value));
  assert.equal(dd.checkUrl("https://example.com/" + "a".repeat(3000)), "long");
  assert.equal(dd.checkUrl(null), "empty");
});

test("filename validation allows only a plain Windows-safe basename", () => {
  for (const good of ["a.zip", "한글 파일.pdf", "archive.tar.gz", "a b.txt", "x".repeat(120)]) assert.equal(dd.checkName(good), null, good);
  const bad = {
    "": "empty", "../a.zip": "path", "a/b.zip": "path", "a\\b.zip": "path", "C:evil.exe": "path", "a:stream": "path",
    "a*.zip": "path", "a?.zip": "path", "a|b": "path", ".": "path", "..": "path",
    " a.zip": "edge", "a.zip ": "edge", "a.zip.": "edge", ".hidden": "edge",
    "CON": "reserved", "nul.txt": "reserved", "Com1.log": "reserved", "lpt9": "reserved",
    "a\u0000b": "control", "a\nb": "control", "a\u202eb.exe": "control",
  };
  for (const [value, expected] of Object.entries(bad)) assert.equal(dd.checkName(value), expected, JSON.stringify(value));
  assert.equal(dd.checkName("x".repeat(121)), "long");
});

test("suggested name comes from the last path segment and is empty when unsafe", () => {
  assert.equal(dd.suggestName("https://example.com/files/report%20final.pdf?x=1"), "report final.pdf");
  assert.equal(dd.suggestName("https://example.com/"), "");
  assert.equal(dd.suggestName("https://example.com/a%2Fb"), ""); // decodes to a path
  assert.equal(dd.suggestName("https://example.com/%E0%A4%A"), ""); // broken escape
  assert.equal(dd.suggestName("https://u:p@example.com/a.zip"), ""); // rejected address
  assert.equal(dd.suggestName("https://example.com/a.zip#x"), "");
});

test("replies are normalized and a malformed reply is a failure, never a success", () => {
  const parsed = dd.parseReply({ ok: true, items: [item("a", "ready"), item("a", "ready"), { id: {}, state: "ready" }, item("b", "bogus", { total: null }), null, item("c", "receiving", { received: -5, total: 0 })] });
  assert.deepEqual(parsed.items.map((x) => [x.id, x.state, x.received, x.total]), [["a", "ready", 10, 100], ["b", "unavailable", 10, null], ["c", "receiving", 0, null]]);
  for (const bad of [null, "x", {}, { ok: "yes" }, []]) {
    const r = dd.parseReply(bad);
    assert.equal(r.ok, false);
    assert.equal(r.hostReplied, false);
  }
  assert.equal(dd.parseReply({ ok: false, error: "no" }).text, "no");
  assert.equal(dd.parseReply({ ok: true, message: "<b>x</b>" }).text, "<b>x</b>"); // shown as text only
});

test("opening the page only lists; it never starts, saves or removes anything", async () => {
  const host = makeHost(() => ({ ok: true, items: [item("a", "receiving"), item("b", "ready", { total: null })] }));
  const { ctrl } = open(host);
  await flush();
  assert.deepEqual(host.calls, [{ action: "list" }]);
  assert.deepEqual(ctrl.state.items.map((x) => x.id), ["a", "b"]);
  assert.equal(ctrl.state.items[1].total, null);
  assert.equal(dd.progressText(ctrl.state.items[0]), "10 B / 100 B");
  assert.match(dd.progressText({ state: "receiving", received: 10, total: null }), /크기 알 수 없음/);
});

test("every change needs a trusted activation; untrusted calls do nothing", async () => {
  const host = makeHost(() => ({ ok: true, items: [item("a", "receiving"), item("b", "ready"), item("c", "paused")] }));
  const { ctrl } = open(host);
  await flush();
  const before = host.calls.length;
  for (const trusted of [false, undefined, "true", 1]) {
    assert.deepEqual(await ctrl.start({ url: "https://example.com/a.zip", name: "a.zip" }, trusted), { ok: false });
    await ctrl.pause("a", trusted); await ctrl.resume("c", trusted); await ctrl.save("b", trusted);
    ctrl.askRemove("a");
    await ctrl.confirmRemove("a", trusted);
  }
  assert.equal(host.calls.length, before);
});

test("start validates first, sends one exact body, and a second click while busy does nothing", async () => {
  let release;
  const gate = new Promise((r) => { release = r; });
  const host = makeHost(async (body) => {
    if (body.action === "start") { await gate; return { ok: true, items: [item("n", "queued")] }; }
    return { ok: true, items: [] };
  });
  const { ctrl } = open(host);
  await flush();
  const invalid = await ctrl.start({ url: "https://user:pw@example.com/a", name: "../x" }, true);
  assert.equal(invalid.ok, false);
  assert.ok(ctrl.state.fieldErrors.url && ctrl.state.fieldErrors.name);
  assert.ok(!host.actions().includes("start"));

  const first = ctrl.start({ url: " https://example.com/a.zip ", name: "a.zip" }, true);
  const second = ctrl.start({ url: "https://example.com/b.zip", name: "b.zip" }, true);
  assert.equal(ctrl.state.formBusy, true);
  assert.deepEqual(await second, { ok: false });
  release();
  assert.deepEqual(await first, { ok: true });
  const starts = host.calls.filter((c) => c.action === "start");
  assert.deepEqual(starts, [{ action: "start", url: "https://example.com/a.zip", name: "a.zip" }]);
  assert.equal(ctrl.state.formBusy, false);
  assert.deepEqual(ctrl.state.items.map((x) => x.id), ["n"]);
  assert.equal(ctrl.state.notice.error, false);
  assert.ok(!JSON.stringify(ctrl.state).includes("example.com")); // the address is not kept
});

test("per-item operations send the named action with the id once, and are exclusive per item", async () => {
  let release;
  const gate = new Promise((r) => { release = r; });
  let items = [item("a", "receiving"), item("b", "paused"), item("c", "ready")];
  const host = makeHost(async (body) => {
    if (body.action === "pause") { await gate; items[0] = item("a", "paused"); return { ok: true, items }; }
    if (body.action === "resume") { items[1] = item("b", "receiving"); return { ok: true, items }; }
    if (body.action === "save") return { ok: true, message: "저장했습니다: D:\\x", items };
    return { ok: true, items };
  });
  const { ctrl } = open(host);
  await flush();
  const p1 = ctrl.pause("a", true), p2 = ctrl.pause("a", true);
  assert.equal(ctrl.state.busy.has("a"), true);
  assert.equal(await p2, false);
  await ctrl.resume("b", true); // another item is not blocked
  release();
  assert.equal(await p1, true);
  await ctrl.save("c", true);
  assert.equal(host.calls.filter((c) => c.action === "pause").length, 1);
  assert.deepEqual(host.calls.filter((c) => c.action !== "list"), [{ action: "pause", id: "a" }, { action: "resume", id: "b" }, { action: "save", id: "c" }]);
  assert.equal(ctrl.state.items[0].state, "paused");
  assert.equal(ctrl.state.notice.text, "저장했습니다: D:\\x");
  // actions the state does not allow are refused locally
  const n = host.calls.length;
  await ctrl.save("a", true); await ctrl.resume("c", true); await ctrl.pause("c", true);
  assert.equal(host.calls.length, n);
  assert.equal(ctrl.state.notice.error, true);
});

test("removal asks first, names the file, applies once and keeps the item until then", async () => {
  let items = [item("a", "ready", { name: "보고서.pdf" }), item("b", "ready")];
  const host = makeHost((body) => {
    if (body.action === "remove") items = items.filter((x) => x.id !== body.id);
    return { ok: true, items };
  });
  const { ctrl } = open(host);
  await flush();
  await ctrl.confirmRemove("a", true); // nothing to confirm yet
  assert.ok(!host.actions().includes("remove"));
  ctrl.askRemove("a");
  assert.equal(ctrl.state.confirm.name, "보고서.pdf");
  ctrl.dismissRemove();
  assert.equal(ctrl.state.confirm, null);
  assert.ok(!host.actions().includes("remove"));
  ctrl.askRemove("a");
  await Promise.all([ctrl.confirmRemove("a", true), ctrl.confirmRemove("a", true)]);
  assert.equal(host.calls.filter((c) => c.action === "remove").length, 1);
  assert.deepEqual(ctrl.state.items.map((x) => x.id), ["b"]);
});

test("a confirmation is dropped when the item disappears or is renamed", async () => {
  let items = [item("a", "ready")];
  const host = makeHost(() => ({ ok: true, items }));
  const { ctrl } = open(host);
  await flush();
  ctrl.askRemove("a");
  items = [item("a", "ready", { name: "other.zip" })];
  await ctrl.refresh();
  assert.equal(ctrl.state.confirm, null);
});

test("failures are shown, are not retried, and a refused change is followed by one list read", async () => {
  const net = makeHost((body) => { if (body.action === "pause") throw new Error("down"); return { ok: true, items: [item("a", "receiving")] }; });
  const a = open(net);
  await flush();
  await a.ctrl.pause("a", true);
  assert.equal(a.ctrl.state.notice.error, true);
  assert.equal(net.calls.filter((c) => c.action === "pause").length, 1);
  assert.equal(net.calls.filter((c) => c.action === "list").length, 1); // no resync after a transport failure
  assert.equal(a.ctrl.state.busy.size, 0);

  let nativeState = "receiving";
  const refused = makeHost((body) => {
    if (body.action === "pause") {
      nativeState = "ready";
      return { ok: false, error: "이미 끝났습니다." };
    }
    return { ok: true, items: [item("a", nativeState)] };
  });
  const b = open(refused);
  await flush();
  await b.ctrl.pause("a", true);
  assert.equal(b.ctrl.state.notice.text, "이미 끝났습니다.");
  assert.equal(b.ctrl.state.notice.error, true);
  assert.equal(refused.calls.filter((c) => c.action === "list").length, 2);
  assert.equal(b.ctrl.state.items[0].state, "ready");
});

test("initial list failure and a malformed list reply show an error state, not an empty success", async () => {
  for (const handler of [() => { throw new Error("down"); }, () => ({ ok: false, error: "준비 중입니다." }), () => ({ nope: 1 }), () => ({ ok: true })]) {
    const { ctrl } = open(makeHost(handler));
    await flush();
    assert.equal(ctrl.state.failed, true);
    assert.equal(ctrl.state.notice.error, true);
    assert.deepEqual(ctrl.state.items, []);
  }
});

test("a reply that arrives after the page was left is dropped", async () => {
  let release;
  const gate = new Promise((r) => { release = r; });
  const host = makeHost(async () => { await gate; return { ok: true, items: [item("a", "receiving")] }; });
  const { ctrl, timers } = open(host);
  ctrl.setVisible(false);
  release();
  await flush();
  assert.equal(ctrl.state.loaded, false);
  assert.deepEqual(ctrl.state.items, []);
  assert.equal(timers.length, 0);

  const mut = makeHost(async (body) => { if (body.action === "pause") await gate; return { ok: true, items: [item("a", "receiving")] }; });
  const open2 = open(mut);
  await flush();
  const pending = open2.ctrl.pause("a", true);
  open2.ctrl.setVisible(false);
  await pending;
  assert.equal(open2.ctrl.state.notice, null);
  assert.equal(open2.ctrl.state.busy.size, 0);
});

test("an older list answer cannot overwrite a newer change", async () => {
  let release;
  const gate = new Promise((r) => { release = r; });
  let slow = false;
  const host = makeHost(async (body) => {
    if (body.action === "list") { const mine = slow; slow = false; if (mine) { await gate; return { ok: true, items: [item("a", "receiving")] }; } return { ok: true, items: [item("a", "receiving")] }; }
    return { ok: true, items: [item("a", "paused")] };
  });
  const { ctrl } = open(host);
  await flush();
  slow = true;
  const older = ctrl.refresh();
  await ctrl.pause("a", true);
  release();
  await older;
  await flush();
  assert.equal(ctrl.state.items[0].state, "paused");
});

test("automatic refresh runs only while a transfer is active, is bounded, and stops when hidden", async () => {
  const host = makeHost(() => ({ ok: true, items: [item("a", "receiving")] }));
  const { ctrl, timers, cleared } = open(host);
  await flush();
  assert.equal(timers.length, 1);
  for (let i = 0; i < dd.MAX_POLLS + 5; i += 1) { if (cleared.length) break; timers[0](); await flush(); }
  assert.equal(host.calls.filter((c) => c.action === "list").length, 1 + dd.MAX_POLLS);
  assert.equal(ctrl.state.pollStopped, true);
  assert.equal(cleared.length, 1);
  // a manual refresh starts a new bounded series
  await ctrl.refresh();
  assert.equal(ctrl.state.pollStopped, false);
  assert.equal(timers.length, 2);
  ctrl.setVisible(false);
  assert.equal(cleared.length, 2);

  const idle = makeHost(() => ({ ok: true, items: [item("a", "ready"), item("b", "paused"), item("c", "error")] }));
  const quiet = open(idle);
  await flush();
  assert.equal(quiet.timers.length, 0); // nothing active: no timer at all
});

test("the default transport posts JSON to the native route without credentials", async () => {
  const seen = [];
  const request = dd.createRequest(async (url, init) => { seen.push([url, init]); return { json: async () => ({ ok: true, items: [] }) }; });
  const reply = await request({ action: "list" }, "list");
  assert.deepEqual(reply, { ok: true, items: [] });
  const [url, init] = seen[0];
  assert.equal(url, "https://naru-api.localhost/v1/durable-downloads");
  assert.equal(init.method, "POST");
  assert.equal(init.credentials, "omit");
  assert.equal(init.cache, "no-store");
  assert.deepEqual(JSON.parse(init.body), { action: "list" });
  const broken = dd.createRequest(async () => ({ json: async () => { throw new Error("html"); } }));
  assert.equal(await broken({ action: "list" }, "list"), null);
});

// ---- page wiring with a tiny fake DOM ----

class FakeEl {
  constructor(tag) { this.tagName = tag; this.children = []; this.attrs = {}; this.listeners = {}; this.hidden = false; this.disabled = false; this.value = ""; this.textContent = ""; this.className = ""; this.parentNode = null; }
  appendChild(c) { c.parentNode = this; this.children.push(c); return c; }
  removeChild(c) { this.children = this.children.filter((x) => x !== c); c.parentNode = null; return c; }
  insertBefore(c, ref) {
    if (c.parentNode) c.parentNode.removeChild(c);
    c.parentNode = this;
    const at = ref ? this.children.indexOf(ref) : -1;
    if (at < 0) this.children.push(c); else this.children.splice(at, 0, c);
    return c;
  }
  setAttribute(k, v) { this.attrs[k] = String(v); }
  removeAttribute(k) { delete this.attrs[k]; }
  addEventListener(type, fn) { (this.listeners[type] = this.listeners[type] || []).push(fn); }
  focus() {}
  async fire(type, event = {}) { for (const fn of this.listeners[type] || []) await fn({ preventDefault() {}, ...event }); }
}

function fakeDoc() {
  const html = fs.readFileSync(path.join(EXT, "durable-downloads.html"), "utf8");
  const byId = new Map();
  for (const m of html.matchAll(/\bid="([^"]+)"/g)) byId.set(m[1], new FakeEl("x"));
  const doc = new FakeEl("doc");
  doc.visibilityState = "visible";
  doc.getElementById = (id) => byId.get(id) || null;
  doc.createElement = (tag) => new FakeEl(tag);
  return { doc, byId };
}

test("page: only a trusted click starts a download; the name is suggested; the address is cleared", async () => {
  const { doc, byId } = fakeDoc();
  const host = makeHost((body) => (body.action === "start" ? { ok: true, items: [item("n", "queued")] } : { ok: true, items: [] }));
  const ctrl = dd.mount({ doc, request: host.request, trusted: (e) => e.trusted === true });
  try {
  await flush();
  const url = byId.get("dd-url"), name = byId.get("dd-name"), start = byId.get("dd-start");
  assert.match(byId.get("dd-summary").textContent, /없습니다/);

  url.value = "https://example.com/files/a%20b.zip";
  await url.fire("input");
  assert.equal(name.value, "a b.zip");
  name.value = "mine.zip";
  await name.fire("input");
  url.value = "https://example.com/other.zip";
  await url.fire("input");
  assert.equal(name.value, "mine.zip"); // an edited name is not overwritten

  await start.fire("click", { trusted: false });
  await byId.get("dd-form").fire("submit", {});
  assert.ok(!host.actions().includes("start"));
  await start.fire("click", { trusted: true });
  assert.deepEqual(host.calls.filter((c) => c.action === "start"), [{ action: "start", url: "https://example.com/other.zip", name: "mine.zip" }]);
  assert.equal(url.value, "");
  assert.equal(name.value, "");
  assert.equal(byId.get("dd-list").children.length, 1);
  assert.match(byId.get("dd-status").textContent, /브라우저를 닫아도/);

  await start.fire("click", { trusted: true }); // empty form: validation messages, no request
  assert.equal(host.calls.filter((c) => c.action === "start").length, 1);
  assert.ok(byId.get("dd-url-error").textContent);
  assert.equal(url.attrs["aria-invalid"], "true");
  } finally { ctrl.dispose(); } // clears the real refresh timer that the queued item started
});

test("page: ready item offers save, removal names the file, hidden page stops reading", async () => {
  const { doc, byId } = fakeDoc();
  let items = [item("a", "ready", { name: "큰 파일.iso" })];
  const host = makeHost((body) => { if (body.action === "remove") items = []; return { ok: true, items }; });
  const ctrl = dd.mount({ doc, request: host.request, trusted: () => true });
  await flush();
  const row = byId.get("dd-list").children[0];
  const [, , bar, actions, confirm] = row.children;
  const [pauseBtn, resumeBtn, saveBtn, removeBtn] = actions.children;
  assert.equal(pauseBtn.hidden, true);
  assert.equal(resumeBtn.hidden, true);
  assert.equal(saveBtn.hidden, false);
  assert.equal(bar.hidden, true);
  assert.equal(confirm.hidden, true);
  await removeBtn.fire("click");
  assert.equal(confirm.hidden, false);
  assert.match(confirm.children[0].textContent, /큰 파일\.iso/);
  assert.match(confirm.children[1].children[1].textContent, /큰 파일\.iso/);
  assert.ok(!host.actions().includes("remove"));
  await confirm.children[1].children[1].fire("click", {});
  await flush();
  assert.deepEqual(host.calls.filter((c) => c.action === "remove"), [{ action: "remove", id: "a" }]);
  assert.equal(byId.get("dd-list").children.length, 0);

  const before = host.calls.length;
  doc.visibilityState = "hidden";
  await doc.fire("visibilitychange");
  await byId.get("dd-refresh").fire("click");
  assert.equal(host.calls.length, before);
  ctrl.dispose();
});

test("the page and its link are wired with the required wording and no forbidden capabilities", () => {
  const js = fs.readFileSync(path.join(EXT, "durable-downloads.js"), "utf8");
  const html = fs.readFileSync(path.join(EXT, "durable-downloads.html"), "utf8");
  const queue = fs.readFileSync(path.join(EXT, "download-queue.html"), "utf8");
  assert.match(queue, /<a [^>]*href="durable-downloads\.html"[^>]*>브라우저를 닫아도 계속 받기<\/a>/);
  assert.equal((queue.match(/durable-downloads\.html/g) || []).length, 1);
  assert.match(html, /Windows/);
  assert.match(html, /폴더를 직접 고릅니다/);
  assert.match(html, /connect-src https:\/\/naru-api\.localhost/);
  assert.doesNotMatch(html, /\sstyle=|<script>[^<]|onclick=/);
  for (const href of html.matchAll(/(?:href|src)="([^"]+)"/g)) assert.ok(fs.existsSync(path.join(EXT, href[1])), href[1]);
  assert.doesNotMatch(js, /chrome\.|localStorage|sessionStorage|indexedDB|console\.|document\.cookie|window\.open|location\s*[.=]|eval\(|innerHTML|new Function/);
  assert.match(js, /credentials: "omit"/);
});
