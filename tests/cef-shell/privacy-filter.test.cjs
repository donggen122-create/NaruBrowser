"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const pf = require("../../cef-host/extension/privacy-filter-worker.js");
const D = require("./fake-dom.cjs");

const ext = path.join(__dirname, "../../cef-host/extension");
const PAGE_URL = "chrome-extension://abc/privacy-filter.html";
// The digest the page would hold from reviewing `text` against the worker's current list.
const reviewOf = async (w, text) => (await w.handle({ op: "import-preview", text })).preview?.reviewDigest;
const commitReviewed = async (w, text, expectNew) => w.handle({ op: "import-commit", text, expectNew, reviewDigest: await reviewOf(w, text) });

function fakeChrome({ stored } = {}) {
  const data = stored === undefined ? {} : { [pf.STORE_KEY]: stored };
  const rules = new Map([[42, { id: 42, action: { type: "allow" }, condition: {} }]]); // another feature's rule
  const c = { dnrCalls: [], listeners: [], rules, data, failDnr: 0, failSet: 0 };
  c.chrome = {
    runtime: { id: "abc", getURL: (p) => "chrome-extension://abc/" + p, onMessage: { addListener: (f) => c.listeners.push(f) } },
    storage: { local: {
      get: async (k) => ({ [k]: data[k] }),
      set: async (o) => { await null; if (c.failSet-- > 0) throw new Error("quota"); Object.assign(data, JSON.parse(JSON.stringify(o))); },
    } },
    declarativeNetRequest: { getDynamicRules: async ({ ruleIds }) => ruleIds.map(id=>rules.get(id)).filter(Boolean), updateDynamicRules: async ({ removeRuleIds = [], addRules = [] }) => {
      await null; c.dnrCalls.push({ removeRuleIds, addRules });
      if (c.failDnr-- > 0) throw new Error("dnr");
      for (const id of removeRuleIds) rules.delete(id);
      for (const r of addRules) rules.set(r.id, r);
    } },
  };
  return c;
}
const add = (w, kind, value) => w.handle({ op: "add", kind, value });
const PAGE_IDS = ["status", "state", "pause", "domain-input", "domain-add", "domain-form", "domain-list", "domain-search", "domain-count",
  "domain-more", "exception-input", "exception-add", "exception-form", "exception-list", "import-file", "import-preview", "import-source",
  "import-counts", "import-samples", "import-rejected", "import-rejected-title", "import-plan", "import-confirm", "import-cancel", "export"];
const SUB_IDS = ["sub-form", "sub-url", "sub-preview", "sub-current", "sub-refresh", "sub-disconnect", "sub-panel", "sub-source", "sub-counts",
  "sub-added", "sub-removed", "sub-plan", "sub-confirm", "sub-cancel", "sub-disconnect-panel", "sub-disconnect-text", "sub-disconnect-confirm",
  "sub-disconnect-cancel"];
async function mountPage(send, { ids = [], ...extra } = {}) {
  const doc = D.makeDoc();
  const els = {};
  for (const id of PAGE_IDS.concat(ids)) { els[id] = doc.createElement("div"); els[id].id = "pf-" + id; doc.body.appendChild(els[id]); }
  doc.getElementById = (id) => els[id.slice(3)];
  await require("../../cef-host/extension/privacy-filter.js").mount({ doc, send, ...extra });
  return { els, doc };
}
const pick = (els, name, text, size) => { els["import-file"].files = [{ name, size: size ?? text.length, text: async () => text }]; return els["import-file"].fire("change"); };
const hosts = (n, prefix = "d") => Array.from({ length: n }, (_, i) => `${prefix}${i}.example`);

test("normalization: punycode, canonical form, and unscoped/invalid input is rejected", () => {
  assert.equal(pf.normalizeHost("  Tracker.Example. ").host, "tracker.example");
  assert.equal(pf.normalizeHost("한글.example").host, "xn--bj0bj06e.example");
  assert.equal(pf.normalizeHost("192.168.0.1").host, "192.168.0.1");
  for (const bad of ["*.example.com", "*", "example.com/path", "https://example.com", "user@example.com", "example.com:8080",
    "com", "1.2.3", "999.1.1.1", "0x7f.0.0.1", "127.1", "::1", "[::1]", "a b.example", "-a.example", "a..example", "", "  ", 5, null]) {
    assert.ok(pf.normalizeHost(bad).error, `should reject ${JSON.stringify(bad)}`);
  }
});

test("rule shape: reserved id, third-party, no main_frame, initiator exceptions; none when empty or paused", () => {
  assert.equal(pf.buildRule({ paused: false, domains: [], exceptions: [] }), null);
  assert.equal(pf.buildRule({ paused: true, domains: ["a.example"], exceptions: [] }), null);
  const rule = pf.buildRule({ paused: false, domains: ["a.example"], exceptions: ["site.example"] });
  assert.deepEqual(rule, { id: pf.RULE_ID, priority: 1, action: { type: "block" }, condition: {
    requestDomains: ["a.example"], domainType: "thirdParty", excludedResourceTypes: ["main_frame"], excludedInitiatorDomains: ["site.example"] } });
  assert.ok(!("excludedInitiatorDomains" in pf.buildRule({ paused: false, domains: ["a.example"], exceptions: [] }).condition));
});

test("worker wakeups and settings reads do not rewrite matching native rules", async () => {
  const c = fakeChrome();
  const w = pf.create(c.chrome);
  await w.repair();
  assert.equal(c.dnrCalls.length, 0);
  await add(w, "domain", "a.example");
  await w.handle({ op: "get" });
  assert.equal(c.dnrCalls.length, 1);
});

test("add/remove/pause mutate one reserved rule and never touch other dynamic rules", async () => {
  const c = fakeChrome();
  const w = pf.create(c.chrome);
  assert.equal((await add(w, "domain", "Ads.Example")).ok, true);
  assert.equal((await add(w, "exception", "news.example")).ok, true);
  assert.equal((await add(w, "domain", "ads.example")).state.domains.length, 1); // duplicate
  assert.deepEqual(c.rules.get(pf.RULE_ID).condition.excludedInitiatorDomains, ["news.example"]);
  assert.ok(c.rules.has(42));
  assert.ok(c.dnrCalls.every((x) => x.removeRuleIds.length === 1 && x.removeRuleIds[0] === pf.RULE_ID));
  assert.equal((await w.handle({ op: "set-paused", paused: true })).state.paused, true);
  assert.ok(!c.rules.has(pf.RULE_ID) && c.rules.has(42));
  await w.handle({ op: "set-paused", paused: false });
  assert.ok(c.rules.has(pf.RULE_ID));
  await w.handle({ op: "remove", kind: "domain", value: "ads.example" });
  assert.ok(!c.rules.has(pf.RULE_ID) && c.rules.has(42));
  assert.equal(c.data[pf.STORE_KEY].domains.length, 0);
});

test("invalid input is rejected without changing anything; cap is enforced", async () => {
  const c = fakeChrome();
  const w = pf.create(c.chrome);
  const r = await add(w, "domain", "*.example.com");
  assert.equal(r.ok, false);
  assert.equal(c.dnrCalls.length, 0);
  const fill = Array.from({ length: pf.MAX_DOMAINS }, (_, i) => `d${i}.example`).join("\n");
  assert.equal((await commitReviewed(w, fill, pf.MAX_DOMAINS)).ok, true);
  assert.equal(c.rules.get(pf.RULE_ID).condition.requestDomains.length, pf.MAX_DOMAINS); // nothing silently truncated
  const over = await add(w, "domain", "over.example");
  assert.equal(over.ok, false);
  assert.equal(c.data[pf.STORE_KEY].domains.length, pf.MAX_DOMAINS);
});

test("failures report errors and keep the last coherent state (rule and storage agree)", async () => {
  const c = fakeChrome();
  const w = pf.create(c.chrome);
  await add(w, "domain", "a.example");
  c.failDnr = 1;
  const r1 = await add(w, "domain", "b.example");
  assert.equal(r1.ok, false);
  assert.deepEqual(c.data[pf.STORE_KEY].domains, ["a.example"]);
  assert.deepEqual(c.rules.get(pf.RULE_ID).condition.requestDomains, ["a.example"]);
  c.failSet = 1; // storage fails after the rule was applied: rule is rolled back
  const r2 = await add(w, "domain", "b.example");
  assert.equal(r2.ok, false);
  assert.deepEqual(c.rules.get(pf.RULE_ID).condition.requestDomains, ["a.example"]);
  assert.deepEqual(c.data[pf.STORE_KEY].domains, ["a.example"]);
});

test("concurrent mutations from several windows are serialized over the latest state", async () => {
  const c = fakeChrome();
  const w = pf.create(c.chrome);
  const results = await Promise.all(["a", "b", "c", "d"].map((n) => add(w, "domain", `${n}.example`)));
  assert.ok(results.every((r) => r.ok));
  assert.deepEqual(c.data[pf.STORE_KEY].domains, ["a.example", "b.example", "c.example", "d.example"]);
  assert.deepEqual(c.rules.get(pf.RULE_ID).condition.requestDomains, c.data[pf.STORE_KEY].domains);
});

test("repair re-applies the stored state after a partial persist; corrupt storage degrades to empty", async () => {
  const stored = { version: 1, paused: false, domains: ["a.example", "*.bad", "a.example"], exceptions: ["x.example"] };
  const c = fakeChrome({ stored });
  c.rules.set(pf.RULE_ID, { id: pf.RULE_ID, action: { type: "block" }, condition: { requestDomains: ["stale.example"] } });
  const w = pf.create(c.chrome);
  const state = await w.repair();
  assert.deepEqual(state.domains, ["a.example"]);
  assert.deepEqual(c.rules.get(pf.RULE_ID).condition.requestDomains, ["a.example"]);
  assert.ok(c.rules.has(42));
  const c2 = fakeChrome({ stored: "garbage" });
  c2.rules.set(pf.RULE_ID, { id: pf.RULE_ID });
  await pf.create(c2.chrome).repair();
  assert.ok(!c2.rules.has(pf.RULE_ID));
});

test("only the exact settings page URL of this extension may configure it", async () => {
  const c = fakeChrome();
  const w = pf.create(c.chrome);
  w.install();
  assert.equal(c.listeners.length, 1);
  const call = (msg, sender) => new Promise((resolve) => { const r = w.onMessage(msg, sender, resolve); if (r === false) resolve("sync"); });
  const msg = { type: pf.MESSAGE_TYPE, op: "add", kind: "domain", value: "a.example" };
  for (const sender of [{ id: "abc", url: "https://evil.example/privacy-filter.html" }, { id: "abc", url: PAGE_URL + "?x=1" },
    { id: "abc", url: "chrome-extension://abc/settings.html" }, { id: "other", url: PAGE_URL }, {}, undefined]) {
    const reply = await call(msg, sender);
    assert.equal(reply.ok, false, JSON.stringify(sender));
  }
  assert.equal(c.data[pf.STORE_KEY], undefined);
  assert.equal((await call(msg, { id: "abc", url: PAGE_URL, frameId: 0 })).ok, true);
  assert.equal(w.onMessage({ type: "other" }, {}, () => {}), false);
});

test("parser: plain, hosts and ||domain^ lines are accepted; modifiers, paths, IPs and local aliases are counted unsupported", () => {
  const text = ["﻿# comment", "! bang", "", "Ads.Example", "0.0.0.0 a.example b.example # trailing", "127.0.0.1\tlocalhost",
    "127.0.0.1 localhost.localdomain", ":: ip6-localhost", "0.0.0.0 0.0.0.0", "||cdn.example^", "||bad.example^$third-party",
    "||x.example/path^", "@@||ok.example^", "example.com/path", "*.wild.example", "10.0.0.1 c.example", "ADS.example.", "0.0.0.0 a.example",
    "0.0.0.0 printer.local", "127.0.0.1"].join("\r\n");
  const { counts, accepted, unsupportedSamples } = pf.parseFilterList(text);
  assert.deepEqual(accepted, ["ads.example", "a.example", "b.example", "cdn.example"]);
  assert.deepEqual(counts, { lines: 20, blank: 1, comments: 2, entries: 18, accepted: 4, duplicates: 2, unsupported: 12 });
  assert.equal(unsupportedSamples.length, 5);
  assert.equal(counts.entries, counts.accepted + counts.duplicates + counts.unsupported);
  assert.deepEqual(pf.parseFilterList("한글.example\n  \n\n").accepted, ["xn--bj0bj06e.example"]);
  assert.equal(pf.parseFilterList("").counts.accepted, 0);
});

test("import preview changes nothing; commit merges into the latest list and keeps exceptions, pause and other rules", async () => {
  const stored = { version: 1, paused: true, domains: ["manual.example"], exceptions: ["site.example"] };
  const c = fakeChrome({ stored });
  const w = pf.create(c.chrome);
  const text = "manual.example\nnew1.example\n0.0.0.0 new2.example new1.example\nlocalhost\n";
  const pre = await w.handle({ op: "import-preview", text });
  assert.equal(pre.ok, true);
  assert.deepEqual(pre.preview.counts, { lines: 5, blank: 1, comments: 0, entries: 5, accepted: 3, duplicates: 1, unsupported: 1, alreadyListed: 1, newCount: 2 });
  assert.deepEqual(pre.preview.sample, ["new1.example", "new2.example"]);
  assert.equal(pre.preview.total, 3);
  assert.equal(pre.preview.canImport, true);
  assert.equal(c.dnrCalls.length, 0);
  assert.deepEqual(c.data[pf.STORE_KEY], stored);
  // another window adds a name between preview and confirm: the confirmed count is stale, nothing is applied
  await add(w, "domain", "new1.example");
  const stale = await w.handle({ op: "import-commit", text, expectNew: 2, reviewDigest: pre.preview.reviewDigest });
  assert.equal(stale.ok, false);
  assert.equal(stale.stale, true);
  assert.deepEqual(c.data[pf.STORE_KEY].domains, ["manual.example", "new1.example"]);
  const done = await commitReviewed(w, text, 1);
  assert.equal(done.ok, true);
  assert.deepEqual(c.data[pf.STORE_KEY], { version: 1, paused: true, domains: ["manual.example", "new1.example", "new2.example"], exceptions: ["site.example"] });
  assert.ok(!c.rules.has(pf.RULE_ID) && c.rules.has(42)); // still paused
  await w.handle({ op: "set-paused", paused: false });
  assert.deepEqual(c.rules.get(pf.RULE_ID).condition.requestDomains, c.data[pf.STORE_KEY].domains);
  assert.deepEqual(c.rules.get(pf.RULE_ID).condition.excludedInitiatorDomains, ["site.example"]);
});

test("import is all-or-nothing: oversized file, too many names, nothing new, DNR failure and storage failure keep the list", async () => {
  const c = fakeChrome();
  const w = pf.create(c.chrome);
  await add(w, "domain", "keep.example");
  const before = JSON.parse(JSON.stringify(c.data[pf.STORE_KEY]));
  const calls = c.dnrCalls.length;
  const unchanged = () => { assert.deepEqual(c.data[pf.STORE_KEY], before); assert.deepEqual(c.rules.get(pf.RULE_ID).condition.requestDomains, ["keep.example"]); };

  const big = "a".repeat(pf.MAX_IMPORT_BYTES + 1);
  assert.equal((await w.handle({ op: "import-preview", text: big })).ok, false);
  assert.equal((await commitReviewed(w, big, 0)).ok, false);
  assert.equal((await w.handle({ op: "import-preview", text: "한".repeat(400000) })).ok, false); // bytes, not characters
  assert.equal((await w.handle({ op: "import-preview", text: 5 })).ok, false);

  const many = hosts(pf.MAX_DOMAINS).join("\n"); // plus keep.example = one over the cap
  const tooMany = await w.handle({ op: "import-preview", text: many });
  assert.equal(tooMany.ok, true);
  assert.equal(tooMany.preview.canImport, false);
  assert.match(tooMany.preview.problem, /최대/);
  assert.equal((await commitReviewed(w, many, pf.MAX_DOMAINS)).ok, false);

  const dup = await w.handle({ op: "import-preview", text: "keep.example\nlocalhost" });
  assert.equal(dup.preview.canImport, false);
  assert.equal((await commitReviewed(w, "keep.example", 0)).ok, false);
  assert.equal(c.dnrCalls.length, calls);
  unchanged();

  c.failDnr = 1;
  const text = "x1.example\nx2.example";
  assert.equal((await commitReviewed(w, text, 2)).ok, false);
  unchanged();
  c.failSet = 1; // quota error after the rule was applied: rule rolls back
  const quota = await commitReviewed(w, text, 2);
  assert.equal(quota.ok, false);
  assert.match(quota.error, /저장/);
  unchanged();
  assert.equal((await commitReviewed(w, text, 2)).ok, true); // and the retry works
});

test("import confirm is tied to the reviewed domains: an equal-count swap or a missing digest is refused", async () => {
  const c = fakeChrome({ stored: { version: 1, paused: false, domains: ["a.example"], exceptions: [] } });
  const w = pf.create(c.chrome);
  const text = "a.example\nb.example";
  const pre = await w.handle({ op: "import-preview", text });
  assert.equal(pre.preview.counts.newCount, 1);          // only b.example is proposed
  assert.match(pre.preview.reviewDigest, /^[0-9a-f]{64}$/);
  // another tab removes a.example and adds b.example: the fresh count is still 1, but the fresh name is now a.example
  await w.handle({ op: "remove", kind: "domain", value: "a.example" });
  await add(w, "domain", "b.example");
  const calls = c.dnrCalls.length;
  const swapped = await w.handle({ op: "import-commit", text, expectNew: 1, reviewDigest: pre.preview.reviewDigest });
  assert.equal(swapped.ok, false);
  assert.equal(swapped.stale, true);
  assert.match(swapped.error, /다시 확인/);
  assert.deepEqual(c.data[pf.STORE_KEY].domains, ["b.example"]);
  assert.equal(c.dnrCalls.length, calls);
  // no review info at all is refused the same way
  const missing = await w.handle({ op: "import-commit", text, expectNew: 1 });
  assert.equal(missing.ok, false);
  assert.equal(missing.stale, true);
  assert.deepEqual(c.data[pf.STORE_KEY].domains, ["b.example"]);
  // re-importing after a fresh review works
  const done = await commitReviewed(w, text, 1);
  assert.equal(done.ok, true);
  assert.deepEqual(c.data[pf.STORE_KEY].domains, ["b.example", "a.example"]);
});

test("a full 10,000-name list is stored and applied without truncation; exports stay under 1 MiB and round-trip", async () => {
  const c = fakeChrome();
  const w = pf.create(c.chrome);
  const long = (i) => `${"a".repeat(55)}${i}.${"b".repeat(60)}.${"c".repeat(60)}.example.com`;
  const names = Array.from({ length: pf.MAX_DOMAINS }, (_, i) => long(i));
  const r = await commitReviewed(w, names.slice(0, 5000).join("\n"), 5000);
  assert.equal(r.ok, true);
  const over = await w.handle({ op: "import-preview", text: names.slice(5000).join("\n") });
  assert.equal(over.ok, true); // ~1 MiB of long names: the byte budget, not the count, decides
  assert.equal(over.preview.canImport, false);
  assert.match(over.preview.problem, /크기/);
  const exported = await w.handle({ op: "export" });
  assert.equal(exported.ok, true);
  assert.ok(Buffer.byteLength(exported.text) <= pf.MAX_IMPORT_BYTES);
  assert.equal(exported.filename, pf.EXPORT_FILENAME);
  assert.deepEqual(pf.parseFilterList(exported.text).accepted, c.data[pf.STORE_KEY].domains);
  const c2 = fakeChrome();
  const full = await commitReviewed(pf.create(c2.chrome), hosts(pf.MAX_DOMAINS).join("\n"), pf.MAX_DOMAINS);
  assert.equal(full.state.domains.length, pf.MAX_DOMAINS);
  assert.equal(c2.data[pf.STORE_KEY].domains.length, pf.MAX_DOMAINS);
});

test("export: explicit op, domains only (no exceptions), refuses an empty list", async () => {
  const c = fakeChrome({ stored: { version: 1, paused: true, domains: ["a.example", "b.example"], exceptions: ["site.example"] } });
  const w = pf.create(c.chrome);
  const out = await w.handle({ op: "export" });
  assert.equal(out.ok, true);
  assert.equal(out.count, 2);
  const lines = out.text.split("\n");
  assert.ok(lines.slice(0, 2).every((l) => l.startsWith("# ")));
  assert.deepEqual(lines.slice(2), ["a.example", "b.example", ""]);
  assert.ok(!out.text.includes("site.example"));
  assert.equal(c.dnrCalls.length, 0);
  assert.equal((await pf.create(fakeChrome().chrome).handle({ op: "export" })).ok, false);
});

test("import and export ops obey the sender gate", async () => {
  const c = fakeChrome();
  const w = pf.create(c.chrome);
  const call = (msg, sender) => new Promise((resolve) => { const r = w.onMessage({ type: pf.MESSAGE_TYPE, ...msg }, sender, resolve); if (r === false) resolve("sync"); });
  const bad = { id: "abc", url: "chrome-extension://abc/background.html" };
  for (const msg of [{ op: "import-preview", text: "a.example" }, { op: "import-commit", text: "a.example", expectNew: 1 }, { op: "export" }]) {
    assert.equal((await call(msg, bad)).ok, false);
  }
  assert.equal(c.data[pf.STORE_KEY], undefined);
  assert.equal((await call({ op: "import-preview", text: "a.example" }, { id: "abc", url: PAGE_URL })).ok, true);
});

test("settings page: choose file, review preview, confirm or cancel; export downloads; nothing applies before confirm", async () => {
  const c = fakeChrome({ stored: { version: 1, paused: false, domains: ["manual.example"], exceptions: [] } });
  const w = pf.create(c.chrome);
  const downloads = [];
  const { els } = await mountPage((p) => w.handle(p), { download: (text, name) => downloads.push({ text, name }) });
  assert.equal(els["import-preview"].hidden, true);
  const base = c.dnrCalls.length; // the startup repair may have written the stored list once
  await pick(els, "list.txt", "manual.example\nn1.example\n0.0.0.0 n2.example\nlocalhost\n||p.example^$third-party");
  assert.equal(els["import-preview"].hidden, false);
  assert.match(els["import-source"].textContent, /list\.txt/);
  const count = (key) => els["import-counts"].children.find((li) => li.getAttribute("data-count") === key).textContent;
  assert.match(count("newCount"), /2개/);
  assert.match(count("unsupported"), /2개/);
  assert.match(count("alreadyListed"), /1개/);
  assert.match(D.text(els["import-samples"]), /n1\.example[\s\S]*n2\.example/);
  assert.match(els["import-plan"].textContent, /새 도메인 2개.*모두 3개/);
  assert.equal(els["import-confirm"].disabled, false);
  assert.deepEqual(c.data[pf.STORE_KEY].domains, ["manual.example"]); // nothing yet
  await els["import-cancel"].click();
  assert.equal(els["import-preview"].hidden, true);
  assert.deepEqual(c.data[pf.STORE_KEY].domains, ["manual.example"]);
  assert.equal(c.dnrCalls.length, base);

  await pick(els, "list.txt", "n1.example\nn2.example");
  await els["import-confirm"].click();
  assert.equal(els["import-preview"].hidden, true);
  assert.deepEqual(c.data[pf.STORE_KEY].domains, ["manual.example", "n1.example", "n2.example"]);
  assert.match(D.text(els["domain-list"]), /n2\.example/);
  assert.match(els.status.textContent, /2개/);

  assert.equal(els.export.disabled, false);
  await els.export.click();
  assert.equal(downloads.length, 1);
  assert.equal(downloads[0].name, pf.EXPORT_FILENAME);
  assert.match(downloads[0].text, /n1\.example\nn2\.example\n$/);

  // not importable: stays in preview with the confirm button disabled
  await pick(els, "none.txt", "localhost\n# nothing\n");
  assert.equal(els["import-confirm"].disabled, true);
  assert.equal(els["import-plan"].getAttribute("data-can-import"), "false");
  // oversized: refused before reading, no preview
  let read = 0;
  els["import-file"].files = [{ name: "huge.txt", size: pf.MAX_IMPORT_BYTES + 1, text: async () => { read++; return ""; } }];
  await els["import-file"].fire("change");
  assert.equal(read, 0);
  assert.equal(els["import-preview"].hidden, true);
  assert.equal(els.status.getAttribute("data-error"), "");
});

test("settings page: a failed confirm keeps the preview and the list; a stale one asks to choose the file again", async () => {
  const c = fakeChrome();
  const w = pf.create(c.chrome);
  const { els } = await mountPage((p) => w.handle(p));
  await pick(els, "a.txt", "a.example\nb.example");
  c.failDnr = 1;
  await els["import-confirm"].click();
  assert.equal(els["import-preview"].hidden, false);
  assert.equal(c.data[pf.STORE_KEY], undefined);
  assert.equal(els.status.getAttribute("data-error"), "");
  await add(w, "domain", "a.example"); // list changes under the preview
  await els["import-confirm"].click();
  assert.equal(els["import-preview"].hidden, true);
  assert.deepEqual(c.data[pf.STORE_KEY].domains, ["a.example"]);
});

test("settings page: long lists are paged and searchable for display only", async () => {
  const domains = hosts(250);
  const { els } = await mountPage(async () => ({ ok: true, state: { paused: false, domains, exceptions: [] } }));
  const items = () => els["domain-list"].children.length;
  assert.equal(items(), 100);
  assert.match(els["domain-count"].textContent, /전체 250개 중 100개/);
  assert.equal(els["domain-more"].hidden, false);
  await els["domain-more"].click();
  assert.equal(items(), 200);
  await els["domain-more"].click();
  assert.equal(items(), 250);
  assert.equal(els["domain-more"].hidden, true);
  els["domain-search"].value = "d24";
  await els["domain-search"].fire("input");
  assert.equal(items(), 11); // d24, d240..d249
  assert.match(els["domain-count"].textContent, /찾은 11개/);
  els["domain-search"].value = "zzz";
  await els["domain-search"].fire("input");
  assert.match(D.text(els["domain-list"]), /찾는 도메인이 없습니다/);
});

test("settings page: preserves rejected input, uses minimal permissions, and links from #devices only", async (t) => {
  let reply = { ok: true, state: { paused: false, domains: [], exceptions: [] } };
  const { els } = await mountPage(async () => reply);
  els["domain-input"].value = "*.bad";
  reply = { ok: false, error: "거부" };
  await els["domain-form"].fire("submit", { preventDefault() {} });
  assert.equal(els["domain-input"].value, "*.bad");
  assert.match(els.status.textContent, /거부/);
  reply = { ok: true, state: { paused: false, domains: ["a.example"], exceptions: [] }, message: "추가" };
  await els["domain-form"].fire("submit", { preventDefault() {} });
  assert.equal(els["domain-input"].value, "");
  assert.match(D.text(els["domain-list"]), /a\.example/);

  const manifest = JSON.parse(fs.readFileSync(path.join(ext, "manifest.json"), "utf8"));
  assert.deepEqual(manifest.host_permissions, ["https://naru-api.localhost/*"]);
  assert.ok(manifest.permissions.includes("declarativeNetRequest"));
  assert.ok(!manifest.permissions.includes("declarativeNetRequestFeedback") && !manifest.permissions.includes("declarativeNetRequestWithHostAccess"));
  const [page, worker] = ["privacy-filter.js", "privacy-filter-worker.js"].map((f) => fs.readFileSync(path.join(ext, f), "utf8"));
  assert.ok(!/fetch\(|XMLHttpRequest|WebSocket|sendBeacon|chrome\.cookies/.test(worker)); // the service worker never touches the network
  assert.ok(!/XMLHttpRequest|WebSocket|sendBeacon|chrome\.cookies/.test(page));
  assert.equal((page.match(/\bfetch\(/g) || []).length, 1); // the page's one explicit subscription download
  assert.match(fs.readFileSync(path.join(ext, "background.js"), "utf8"), /privacy-filter-worker\.js/);

  const links = (root) => D.all(root, (el) => el.tagName === "A" &&
    (D.text(el) === "사이트 요청 차단" || el.getAttribute("href") === "privacy-filter.html"));
  const devices = D.mountSettings({ hash: "#devices" });
  t.after(() => devices.page.dispose());
  assert.deepEqual(links(devices.root).map((link) => [D.text(link), link.getAttribute("href")]),
    [["사이트 요청 차단", "privacy-filter.html"]]);

  const api = D.fakeApi();
  const adblockCalls = [];
  api.adblock = async (payload) => {
    adblockCalls.push(payload);
    return { ok: true, enabled: true, subscriptions: [], custom_rules: [] };
  };
  const privacy = D.mountSettings({ hash: "#privacy", api });
  t.after(() => privacy.page.dispose());
  await new Promise((resolve) => setImmediate(resolve));
  assert.deepEqual(links(privacy.root), []);
  assert.deepEqual(adblockCalls, [{ action: "get" }]);
  const [toggle] = D.all(privacy.root, (el) => el.getAttribute("role") === "switch"
    && el.getAttribute("aria-label") === "광고 및 추적기 차단");
  assert.equal(toggle?.getAttribute("aria-checked"), "true");
  const [manage] = D.all(privacy.root, (el) => el.tagName === "BUTTON" && el.getAttribute("aria-label") === "필터 관리");
  assert.equal(manage?.getAttribute("aria-controls"), "settings-filter-editor");
  const editor = privacy.doc.getElementById("settings-filter-editor");
  assert.equal(editor.hidden, true);
  await manage.fire("click", { isTrusted: true, detail: 0 });
  assert.equal(editor.hidden, false);

  for (const hash of ["#extensions", "#devices-extensions"]) {
    const { root, page } = D.mountSettings({ hash });
    t.after(() => page.dispose());
    D.one(root, "extensions-panel");
    assert.deepEqual(links(root), [], hash);
  }
});

// ---- list subscription ----
const SUB = "https://lists.example/block.txt";
const subPreview = (w, text, url = SUB) => w.handle({ op: "subscription-preview", url, text });
const subCommit = async (w, text, url = SUB, base) => {
  const baseRevision = base ?? (await subPreview(w, text, url)).preview.baseRevision;
  return w.handle({ op: "subscription-commit", url, text, baseRevision });
};
const ruleDomains = (c) => c.rules.get(pf.RULE_ID)?.condition.requestDomains;

test("subscription URL: only public https without credentials, IP or local names; fragment dropped", () => {
  assert.equal(pf.normalizeSubscriptionUrl(" https://Lists.Example:443/a.txt?x=1#frag ").url, "https://lists.example/a.txt?x=1");
  assert.equal(pf.normalizeSubscriptionUrl("https://x.example:8443/a").url, "https://x.example:8443/a");
  for (const bad of ["http://x.example/a", "ftp://x.example/a", "https://u:p@x.example/a", "https://u@x.example/a",
    "https://127.0.0.1/a", "https://0x7f.1/a", "https://[::1]/a", "https://localhost/a", "https://printer.local/a", "https://intranet/a",
    "not a url", "", "   ", 5, null, "https://x.example/" + "a".repeat(2100)]) {
    assert.ok(pf.normalizeSubscriptionUrl(bad).error, `should reject ${JSON.stringify(bad).slice(0, 40)}`);
  }
});

test("subscription: older saved states keep working and the new ops are gated like the rest", async () => {
  const c = fakeChrome({ stored: { version: 1, paused: false, domains: ["a.example"], exceptions: ["s.example"] } });
  const w = pf.create(c.chrome);
  const got = await w.handle({ op: "get" });
  assert.deepEqual(got.state, { version: 1, paused: false, domains: ["a.example"], exceptions: ["s.example"] }); // no subscription keys appear
  assert.deepEqual(ruleDomains(c), ["a.example"]);
  const calls = c.dnrCalls.length;
  const none = await w.handle({ op: "subscription-disconnect", baseRevision: 0 });
  assert.equal(none.ok, true);
  assert.equal(c.dnrCalls.length, calls);
  // a corrupt subscription block is dropped, not guessed
  const bad = pf.canonicalState({ version: 1, domains: [], exceptions: [], subscription: { url: "http://x.example/a", domains: ["a.example"] }, subRevision: "x" });
  assert.ok(!("subscription" in bad) && !("subRevision" in bad));
  const call = (msg, sender) => new Promise((resolve) => { const r = w.onMessage({ type: pf.MESSAGE_TYPE, ...msg }, sender, resolve); if (r === false) resolve("sync"); });
  const evil = { id: "abc", url: "chrome-extension://abc/background.html" };
  for (const msg of [{ op: "subscription-url", url: SUB }, { op: "subscription-preview", url: SUB, text: "a.example" },
    { op: "subscription-commit", url: SUB, text: "a.example", baseRevision: 0 }, { op: "subscription-disconnect", baseRevision: 0 }]) {
    assert.equal((await call(msg, evil)).ok, false);
  }
  assert.equal((await call({ op: "subscription-url", url: SUB }, { id: "abc", url: PAGE_URL })).ok, true);
});

test("subscription: first subscribe keeps manual domains, exceptions and one rule; preview changes nothing; export has the union", async () => {
  const stored = { version: 1, paused: false, domains: ["manual.example"], exceptions: ["site.example"] };
  const c = fakeChrome({ stored });
  const w = pf.create(c.chrome);
  const text = "# list\nad1.example\nad2.example\nmanual.example\n0.0.0.0 localhost\n";
  const pre = await subPreview(w, text);
  const p = pre.preview;
  assert.equal(pre.ok, true);
  assert.deepEqual([p.isUpdate, p.remoteCount, p.added, p.removed, p.keptManual, p.effectiveBefore, p.effectiveAfter, p.baseRevision, p.canApply],
    [false, 3, 3, 0, 1, 1, 3, 0, true]);
  assert.equal(p.counts.unsupported, 1);
  assert.deepEqual(p.addedSample, ["ad1.example", "ad2.example", "manual.example"]);
  assert.equal(c.dnrCalls.length, 0);
  assert.deepEqual(c.data[pf.STORE_KEY], stored);

  const done = await w.handle({ op: "subscription-commit", url: SUB, text, baseRevision: 0 });
  assert.equal(done.ok, true);
  const saved = c.data[pf.STORE_KEY];
  assert.deepEqual(saved.domains, ["manual.example"]);                       // manual list stays separate
  assert.deepEqual(saved.subscription.domains, ["ad1.example", "ad2.example", "manual.example"]);
  assert.equal(saved.subscription.url, SUB);
  assert.equal(saved.subRevision, 1);
  assert.deepEqual(ruleDomains(c), ["manual.example", "ad1.example", "ad2.example"]);
  assert.deepEqual(c.rules.get(pf.RULE_ID).condition.excludedInitiatorDomains, ["site.example"]);
  assert.ok(c.rules.has(42) && c.dnrCalls.every((x) => x.removeRuleIds.length === 1 && x.removeRuleIds[0] === pf.RULE_ID));
  const out = await w.handle({ op: "export" });
  assert.equal(out.count, 3);
  assert.deepEqual(out.text.split("\n").slice(2), ["manual.example", "ad1.example", "ad2.example", ""]);
  // removing a manual name that the subscription also lists keeps it blocked
  const rem = await w.handle({ op: "remove", kind: "domain", value: "manual.example" });
  assert.match(rem.message, /계속 차단/);
  assert.deepEqual(ruleDomains(c), ["ad1.example", "ad2.example", "manual.example"]);
});

test("subscription: an update drops remote-only domains but keeps the ones also saved manually", async () => {
  const c = fakeChrome({ stored: { version: 1, paused: false, domains: ["m.example"], exceptions: [] } });
  const w = pf.create(c.chrome);
  assert.equal((await subCommit(w, "a.example\nb.example\nm.example")).ok, true);
  assert.deepEqual(ruleDomains(c), ["m.example", "a.example", "b.example"]);
  const p = (await subPreview(w, "a.example\nc.example")).preview;
  assert.deepEqual([p.isUpdate, p.added, p.removed, p.effectiveBefore, p.effectiveAfter, p.baseRevision], [true, 1, 2, 3, 3, 1]);
  assert.deepEqual(p.addedSample, ["c.example"]);
  assert.deepEqual(p.removedSample, ["b.example", "m.example"]);
  const done = await subCommit(w, "a.example\nc.example");
  assert.match(done.message, /추가 1개, 제거 2개/);
  assert.deepEqual(c.data[pf.STORE_KEY].domains, ["m.example"]);              // the overlap stays because it is manual
  assert.deepEqual(c.data[pf.STORE_KEY].subscription.domains, ["a.example", "c.example"]);
  assert.deepEqual(ruleDomains(c), ["m.example", "a.example", "c.example"]);  // b.example was remote-only: gone
  assert.equal(c.data[pf.STORE_KEY].subRevision, 2);
  const same = (await subPreview(w, "a.example\nc.example")).preview;
  assert.equal(same.canApply, false);
  assert.match(same.problem, /같습니다/);
  assert.equal((await subCommit(w, "a.example\nc.example", SUB, 2)).ok, false);
});

test("subscription: limits count the effective union; oversized or empty lists are refused", async () => {
  const c = fakeChrome({ stored: { version: 1, paused: false, domains: ["m.example"], exceptions: [] } });
  const w = pf.create(c.chrome);
  const over = await subPreview(w, hosts(pf.MAX_DOMAINS, "r").join("\n"));
  assert.equal(over.preview.canApply, false);
  assert.match(over.preview.problem, /최대/);
  assert.equal((await subCommit(w, hosts(pf.MAX_DOMAINS, "r").join("\n"), SUB, 0)).ok, false);
  const fits = hosts(pf.MAX_DOMAINS - 1, "r").concat(["m.example"]).join("\n"); // 9,999 remote-only + the manual overlap
  assert.equal((await subCommit(w, fits, SUB, 0)).ok, true);
  assert.equal(ruleDomains(c).length, pf.MAX_DOMAINS);
  assert.equal((await add(w, "domain", "new.example")).ok, false);              // union is full
  assert.equal((await add(w, "domain", "r0.example")).ok, true);                // already blocked by the subscription: no growth
  assert.deepEqual(c.data[pf.STORE_KEY].domains, ["m.example", "r0.example"]);
  const big = "a".repeat(pf.MAX_IMPORT_BYTES + 1);
  assert.equal((await subPreview(w, big)).ok, false);
  assert.equal((await subCommit(w, big, SUB, 1)).ok, false);
  assert.equal((await subPreview(w, "# nothing\nlocalhost\n")).preview.canApply, false);
  assert.equal((await subPreview(w, "a.example", "http://x.example/a")).ok, false);
});

test("subscription: failed apply changes nothing; a stale commit never replaces a fresher save, an exact retry is fine", async () => {
  const c = fakeChrome({ stored: { version: 1, paused: false, domains: [], exceptions: [] } });
  const w = pf.create(c.chrome);
  assert.equal((await subCommit(w, "a.example\nb.example")).ok, true);          // revision 1
  const X = "c.example\nd.example", Y = "e.example\nf.example";                 // same size, different names
  const pre = (await subPreview(w, X)).preview;
  assert.equal(pre.baseRevision, 1);
  const unchanged = () => {
    assert.deepEqual(c.data[pf.STORE_KEY].subscription.domains, ["a.example", "b.example"]);
    assert.deepEqual(ruleDomains(c), ["a.example", "b.example"]);
  };
  c.failDnr = 1;
  assert.equal((await w.handle({ op: "subscription-commit", url: SUB, text: X, baseRevision: 1 })).ok, false);
  unchanged();
  c.failSet = 1;                                                               // storage fails after the rule was applied: rolled back
  const quota = await w.handle({ op: "subscription-commit", url: SUB, text: X, baseRevision: 1 });
  assert.equal(quota.ok, false);
  assert.match(quota.error, /저장/);
  unchanged();
  // another tab saves Y first
  assert.equal((await w.handle({ op: "subscription-commit", url: SUB, text: Y, baseRevision: 1 })).ok, true);
  const fresh = JSON.stringify(c.data[pf.STORE_KEY]);
  const calls = c.dnrCalls.length;
  const stale = await w.handle({ op: "subscription-commit", url: SUB, text: X, baseRevision: 1 });
  assert.equal(stale.ok, false);
  assert.equal(stale.stale, true);
  assert.equal(JSON.stringify(c.data[pf.STORE_KEY]), fresh);
  assert.deepEqual(ruleDomains(c), ["e.example", "f.example"]);
  // an exact retry of the already saved Y succeeds without writing anything
  const retry = await w.handle({ op: "subscription-commit", url: SUB, text: Y, baseRevision: 1 });
  assert.equal(retry.ok, true);
  assert.match(retry.message, /이미/);
  assert.equal(JSON.stringify(c.data[pf.STORE_KEY]), fresh);
  assert.equal(c.dnrCalls.length, calls);
  assert.equal((await w.handle({ op: "subscription-commit", url: SUB, text: X, baseRevision: 2 })).ok, true); // reviewed against the latest
  assert.deepEqual(ruleDomains(c), ["c.example", "d.example"]);
});

test("subscription: disconnect removes only the subscription; stale or failed disconnects change nothing; retry is fine", async () => {
  const c = fakeChrome({ stored: { version: 1, paused: false, domains: ["m.example"], exceptions: ["site.example"] } });
  const w = pf.create(c.chrome);
  assert.equal((await subCommit(w, "a.example\nm.example")).ok, true);          // revision 1
  await w.handle({ op: "set-paused", paused: true });
  const withSub = JSON.stringify(c.data[pf.STORE_KEY]);
  const stale = await w.handle({ op: "subscription-disconnect", baseRevision: 0 });
  assert.equal(stale.ok, false);
  assert.equal(stale.stale, true);
  assert.equal(JSON.stringify(c.data[pf.STORE_KEY]), withSub);
  await w.handle({ op: "set-paused", paused: false });
  c.failDnr = 1;
  assert.equal((await w.handle({ op: "subscription-disconnect", baseRevision: 1 })).ok, false);
  assert.ok(c.data[pf.STORE_KEY].subscription);
  assert.deepEqual(ruleDomains(c), ["m.example", "a.example"]);
  await w.handle({ op: "set-paused", paused: true });
  const done = await w.handle({ op: "subscription-disconnect", baseRevision: 1 });
  assert.equal(done.ok, true);
  assert.deepEqual(c.data[pf.STORE_KEY], { version: 1, paused: true, domains: ["m.example"], exceptions: ["site.example"], subRevision: 2 });
  assert.ok(!c.rules.has(pf.RULE_ID) && c.rules.has(42));                       // still paused
  await w.handle({ op: "set-paused", paused: false });
  assert.deepEqual(ruleDomains(c), ["m.example"]);
  assert.deepEqual(c.rules.get(pf.RULE_ID).condition.excludedInitiatorDomains, ["site.example"]);
  const calls = c.dnrCalls.length;
  const retry = await w.handle({ op: "subscription-disconnect", baseRevision: 1 });
  assert.equal(retry.ok, true);
  assert.equal(c.dnrCalls.length, calls);
  // disconnected and re-subscribed elsewhere: a disconnect reviewed against the old revision is stale
  assert.equal((await subCommit(w, "z.example")).ok, true);
  assert.equal((await w.handle({ op: "subscription-disconnect", baseRevision: 1 })).stale, true);
  assert.ok(c.data[pf.STORE_KEY].subscription);
});

const encode = (text) => new TextEncoder().encode(text);
// A fetch Response look-alike with a streamed body; `reads` counts chunks handed out.
function streamResponse(chunks, { headers = {}, ok = true, status = 200, redirected = false } = {}) {
  const res = { ok, status, redirected, reads: 0, cancelled: false, headers: { get: (k) => headers[k.toLowerCase()] ?? null } };
  res.body = { getReader: () => { let i = 0; return { read: async () => (i < chunks.length ? (res.reads++, { done: false, value: chunks[i++] }) : { done: true }), cancel: async () => { res.cancelled = true; } }; } };
  return res;
}

test("settings page: subscribe, update and disconnect are explicit, fetch with no cookies/referrer/redirects, and need one confirm each", async () => {
  const c = fakeChrome({ stored: { version: 1, paused: false, domains: ["manual.example"], exceptions: [] } });
  const w = pf.create(c.chrome);
  const calls = [];
  const body = { text: "a.example\nb.example\nmanual.example\n" };
  const { els } = await mountPage((p) => w.handle(p), { ids: SUB_IDS, fetch: async (url, init) => { calls.push({ url, init }); return streamResponse([encode(body.text)]); } });
  assert.equal(calls.length, 0);                                               // never on startup
  assert.equal(els["sub-panel"].hidden, true);
  assert.equal(els["sub-refresh"].hidden, true);
  assert.match(els["sub-current"].textContent, /구독 중인 목록이 없습니다/);
  const base = c.dnrCalls.length;

  els["sub-url"].value = "  https://Lists.Example/block.txt#frag ";
  await els["sub-form"].fire("submit");
  assert.equal(calls.length, 1);
  assert.equal(calls[0].url, SUB);
  assert.deepEqual([calls[0].init.credentials, calls[0].init.redirect, calls[0].init.referrerPolicy, calls[0].init.mode, calls[0].init.method],
    ["omit", "error", "no-referrer", "cors", "GET"]);
  assert.ok(calls[0].init.signal);
  assert.equal(els["sub-panel"].hidden, false);
  assert.match(els["sub-source"].textContent, /lists\.example/);
  const count = (key) => els["sub-counts"].children.find((li) => li.getAttribute("data-count") === key).textContent;
  assert.match(count("remote"), /3개/);
  assert.match(count("added"), /3개/);
  assert.match(count("kept"), /1개/);
  assert.match(count("total"), /1개 → 3개/);
  assert.match(D.text(els["sub-added"]), /a\.example[\s\S]*b\.example/);
  assert.equal(els["sub-confirm"].textContent, "구독");
  assert.equal(els["sub-confirm"].disabled, false);
  assert.equal(c.data[pf.STORE_KEY].subscription, undefined);                  // nothing saved before the confirm
  assert.equal(c.dnrCalls.length, base);
  await els["sub-cancel"].click();
  assert.equal(els["sub-panel"].hidden, true);
  assert.equal(c.data[pf.STORE_KEY].subscription, undefined);

  await els["sub-form"].fire("submit");
  await els["sub-confirm"].click();
  assert.equal(calls.length, 2);                                               // the confirm does not download again
  assert.equal(els["sub-panel"].hidden, true);
  assert.deepEqual(c.data[pf.STORE_KEY].subscription.domains, ["a.example", "b.example", "manual.example"]);
  assert.deepEqual(ruleDomains(c), ["manual.example", "a.example", "b.example"]);
  assert.match(els["sub-current"].textContent, /구독 중: https:\/\/lists\.example\/block\.txt.*3개.*2개/);
  assert.equal(els["sub-refresh"].hidden, false);
  assert.equal(els["sub-disconnect"].hidden, false);
  assert.equal(D.byRole(els["domain-list"], "remove-domain").length, 1);       // only the manual name has a delete control
  assert.match(els.state.textContent, /도메인 3개.*직접 1개 \+ 구독 2개/);

  body.text = "a.example\nc.example\n";
  await els["sub-refresh"].click();
  assert.equal(calls.length, 3);
  assert.equal(calls[2].url, SUB);
  assert.equal(els["sub-confirm"].textContent, "갱신");
  assert.match(count("removed"), /2개/);
  assert.match(D.text(els["sub-removed"]), /b\.example[\s\S]*manual\.example/);
  assert.deepEqual(ruleDomains(c), ["manual.example", "a.example", "b.example"]); // still the old list
  await els["sub-confirm"].click();
  assert.deepEqual(ruleDomains(c), ["manual.example", "a.example", "c.example"]);
  assert.deepEqual(c.data[pf.STORE_KEY].domains, ["manual.example"]);

  await els["sub-disconnect"].click();
  assert.equal(els["sub-disconnect-panel"].hidden, false);
  assert.match(els["sub-disconnect-text"].textContent, /직접 저장하지 않은 2개/);
  assert.ok(c.data[pf.STORE_KEY].subscription);                                // not yet
  await els["sub-disconnect-cancel"].click();
  assert.equal(els["sub-disconnect-panel"].hidden, true);
  assert.ok(c.data[pf.STORE_KEY].subscription);
  await els["sub-disconnect"].click();
  await els["sub-disconnect-confirm"].click();
  assert.equal(c.data[pf.STORE_KEY].subscription, undefined);
  assert.deepEqual(ruleDomains(c), ["manual.example"]);
  assert.equal(els["sub-refresh"].hidden, true);
  assert.match(els["sub-current"].textContent, /구독 중인 목록이 없습니다/);
  assert.equal(calls.length, 3);                                               // disconnecting never fetches
});

test("settings page: oversized, redirected, failing or slow downloads and a failed apply change nothing", async () => {
  const stored = { version: 1, paused: false, domains: ["manual.example"], exceptions: [] };
  const c = fakeChrome({ stored });
  const w = pf.create(c.chrome);
  const sent = [];
  let next;
  const MiB = 1024 * 1024;
  const { els } = await mountPage((p) => { sent.push(p.op); return w.handle(p); },
    { ids: SUB_IDS, subscriptionTimeoutMs: 20, fetch: (url, init) => next(url, init) });
  const base = c.dnrCalls.length;
  const attempt = async () => { sent.length = 0; els["sub-url"].value = SUB; await els["sub-form"].fire("submit"); };
  const refused = (re) => {
    assert.equal(els["sub-panel"].hidden, true);
    assert.equal(els.status.getAttribute("data-error"), "");
    if (re) assert.match(els.status.textContent, re);
    assert.ok(!sent.includes("subscription-preview"));                         // nothing reached the worker
    assert.deepEqual(c.data[pf.STORE_KEY], stored);
    assert.equal(c.dnrCalls.length, base);
  };

  // no Content-Length: the decoded body is counted while it streams and the read stops past 1 MiB
  const big = streamResponse([new Uint8Array(400 * 1024), new Uint8Array(400 * 1024), new Uint8Array(400 * 1024), new Uint8Array(400 * 1024)]);
  next = async () => big;
  await attempt();
  refused(/너무 큽니다/);
  assert.equal(big.reads, 3);
  assert.equal(big.cancelled, true);
  // an honest oversize Content-Length is refused before reading
  const declared = streamResponse([encode("a.example")], { headers: { "content-length": String(MiB + 1) } });
  next = async () => declared;
  await attempt();
  refused(/너무 큽니다/);
  assert.equal(declared.reads, 0);
  // exactly 1 MiB is accepted (whitespace-only is then reported as having no usable domain, not as too big)
  next = async () => streamResponse([new Uint8Array(MiB).fill(32)]);
  await attempt();
  assert.ok(sent.includes("subscription-preview"));
  assert.equal(els["sub-confirm"].disabled, true);
  assert.deepEqual(c.data[pf.STORE_KEY], stored);

  next = async () => streamResponse([encode("a.example")], { redirected: true });
  await attempt();
  refused(/리디렉션/);
  next = async () => streamResponse([encode("a.example")], { ok: false, status: 404 });
  await attempt();
  refused(/404/);
  next = async () => { throw new TypeError("blocked by CORS"); };
  await attempt();
  refused(/CORS/);
  next = (url, init) => new Promise((resolve, reject) => init.signal.addEventListener("abort", () => reject(new Error("aborted"))));
  await attempt();
  refused(/시간/);
  els["sub-url"].value = "http://insecure.example/list.txt";                    // rejected before any request
  let fetched = 0;
  next = async () => { fetched++; return streamResponse([encode("a.example")]); };
  await els["sub-form"].fire("submit");
  assert.equal(fetched, 0);
  assert.equal(els["sub-panel"].hidden, true);
  assert.equal(els.status.getAttribute("data-error"), "");

  // a failed apply keeps the preview; another tab's fresher save makes the preview stale and the page reloads it
  els["sub-url"].value = SUB;
  next = async () => streamResponse([encode("c.example\nd.example")]);
  await els["sub-form"].fire("submit");
  c.failDnr = 1;
  await els["sub-confirm"].click();
  assert.equal(els["sub-panel"].hidden, false);
  assert.equal(els.status.getAttribute("data-error"), "");
  assert.deepEqual(c.data[pf.STORE_KEY], stored);
  assert.equal((await w.handle({ op: "subscription-commit", url: SUB, text: "e.example\nf.example", baseRevision: 0 })).ok, true);
  await els["sub-confirm"].click();
  assert.equal(els["sub-panel"].hidden, true);
  assert.equal(els.status.getAttribute("data-error"), "");
  assert.deepEqual(c.data[pf.STORE_KEY].subscription.domains, ["e.example", "f.example"]);
  await new Promise((resolve) => setTimeout(resolve, 0));
  assert.match(els["sub-current"].textContent, /2개/);
  assert.deepEqual(ruleDomains(c), ["manual.example", "e.example", "f.example"]);
});
