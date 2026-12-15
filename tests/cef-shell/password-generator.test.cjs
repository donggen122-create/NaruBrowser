"use strict";
// The local password generator: pure generation with deterministic crypto stubs, and the page's DOM behaviour.
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const D = require("./fake-dom.cjs");

const EXT = path.join(__dirname, "..", "..", "cef-host", "extension");
const pg = require(path.join(EXT, "password-generator.js"));
const { MIN_LENGTH, MAX_LENGTH, MAX_ATTEMPTS } = pg.limits;

// A crypto stand-in: each getRandomValues call takes the next scripted word (or `fallback` once the script is used up).
function stub(words = [], fallback = 0) {
  const state = { calls: 0, queue: [...words] };
  state.getRandomValues = (arr) => { state.calls += 1; arr[0] = state.queue.length ? state.queue.shift() : fallback; return arr; };
  return state;
}
const ALL = { length: 20, upper: true, lower: true, digits: true, symbols: true, noAmbiguous: false };
// A mulberry32-driven crypto so large runs are deterministic without Math.random.
function seeded(seed) {
  let a = seed >>> 0;
  return {
    getRandomValues(arr) {
      a = (a + 0x6D2B79F5) | 0;
      let t = Math.imul(a ^ (a >>> 15), 1 | a);
      t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
      arr[0] = (t ^ (t >>> 14)) >>> 0;
      return arr;
    },
  };
}

test("randomBelow: words in the uneven tail are rejected, so no value is favoured", () => {
  // n = 10: limit = 4294967290; 4294967290 and 4294967295 are rejected, 4294967289 -> 9.
  const c = stub([4294967290, 4294967295, 4294967289]);
  assert.equal(pg.randomBelow(10, c), 9);
  assert.equal(c.calls, 3);
  assert.equal(pg.randomBelow(1, stub([123456])), 0);
  assert.equal(pg.randomBelow(0x100000000, stub([4294967295])), 4294967295);
  assert.equal(pg.randomBelow(8, stub([13])), 5);
  for (const bad of [0, -1, 1.5, NaN, 0x100000001]) assert.throws(() => pg.randomBelow(bad, stub()), /range/);
  // n = 3: 4294967295 is the only tail word; a source that gives only it is cut off after a bounded number of draws.
  const stuck = stub([], 4294967295);
  assert.throws(() => pg.randomBelow(3, stuck), /draws/);
  assert.equal(stuck.calls, pg.limits.MAX_DRAWS);
});

test("generate: length 12-128 whole numbers only, at least one class, in that order of checks", () => {
  const c = stub();
  for (const length of [11, 129, 0, -20, 20.5, NaN, Infinity, "20", null, undefined]) {
    const r = pg.generate({ ...ALL, length }, c);
    assert.deepEqual([r.ok, r.code], [false, "length"], String(length));
    assert.match(r.error, /12/);
  }
  const none = pg.generate({ length: 20, upper: false, lower: false, digits: false, symbols: false }, c);
  assert.deepEqual([none.ok, none.code], [false, "classes"]);
  assert.equal(pg.generate(undefined, c).code, "length");
  assert.equal(c.calls, 0, "invalid input draws nothing");
  assert.equal(pg.generate({ ...ALL, length: MIN_LENGTH }, seeded(1)).value.length, 12);
  assert.equal(pg.generate({ ...ALL, length: MAX_LENGTH }, seeded(1)).value.length, 128);
});

test("generate: fails closed without a usable getRandomValues, and never puts the password in an error", () => {
  for (const missing of [undefined, null, {}, { getRandomValues: "no" }]) {
    const r = pg.generate(ALL, missing);
    assert.deepEqual([r.ok, r.code], [false, "unavailable"]);
    assert.equal(r.value, undefined);
  }
  const boom = pg.generate(ALL, { getRandomValues() { throw new Error("SECRET-PASSWORD"); } });
  assert.deepEqual([boom.ok, boom.code], [false, "failed"]);
  assert.ok(!JSON.stringify(boom).includes("SECRET"));
});

test("choices: default off symbols, chosen classes only, ambiguous characters removed on request", () => {
  const set = (opts) => new Set(pg.pools(opts).flat());
  const only = pg.generate({ length: 40, upper: false, lower: false, digits: true, symbols: false }, seeded(7));
  assert.match(only.value, /^[0-9]{40}$/);
  const letters = pg.generate({ length: 40, upper: true, lower: true, digits: false, symbols: false }, seeded(8));
  assert.match(letters.value, /^[A-Za-z]{40}$/);
  const sym = pg.generate({ ...ALL, symbols: false, length: 60 }, seeded(9));
  assert.match(sym.value, /^[A-Za-z0-9]{60}$/);
  const clean = set({ ...ALL, noAmbiguous: true });
  for (const ch of pg.AMBIGUOUS) assert.ok(!clean.has(ch), ch);
  assert.ok(clean.has("A") && clean.has("a") && clean.has("2") && clean.has("!"));
  const dirty = set(ALL);
  for (const ch of pg.AMBIGUOUS) assert.ok(dirty.has(ch), ch);
  assert.equal(pg.pools({ ...ALL, noAmbiguous: true }).length, 4);
  for (let seed = 1; seed <= 20; seed += 1) {
    const r = pg.generate({ ...ALL, noAmbiguous: true, length: 128 }, seeded(seed));
    assert.ok(![...r.value].some((ch) => pg.AMBIGUOUS.includes(ch)));
  }
});

test("category compliance: every chosen class is present in every result", () => {
  const classes = { upper: /[A-Z]/, lower: /[a-z]/, digits: /[0-9]/, symbols: /[^A-Za-z0-9]/ };
  for (let seed = 1; seed <= 150; seed += 1) {
    const r = pg.generate({ ...ALL, length: MIN_LENGTH, noAmbiguous: seed % 2 === 0 }, seeded(seed));
    assert.ok(r.ok, `seed ${seed}`);
    for (const re of Object.values(classes)) assert.match(r.value, re, `seed ${seed}`);
  }
  const two = pg.generate({ length: 12, upper: true, lower: false, digits: true, symbols: false }, seeded(3));
  assert.match(two.value, /[A-Z]/);
  assert.match(two.value, /[0-9]/);
  assert.match(two.value, /^[A-Z0-9]{12}$/);
});

test("rejection boundary: a candidate missing a class is dropped whole and redrawn, not patched", () => {
  // alphabet = A-Z (index 0-25) then 0-9 (index 26-35). First candidate is twelve 'A' (no digit): rejected whole.
  const opts = { length: 12, upper: true, lower: false, digits: true, symbols: false, noAmbiguous: false };
  const words = [...Array(12).fill(0), ...Array(11).fill(0), 26];
  const c = stub(words);
  const r = pg.generate(opts, c);
  assert.equal(r.value, "AAAAAAAAAAA0");
  assert.equal(c.calls, 24, "exactly two whole candidates were drawn");
  // A candidate that already holds every class is returned as drawn, without a second candidate.
  const ok = stub([...Array(11).fill(0), 35]);
  assert.equal(pg.generate(opts, ok).value, "AAAAAAAAAAA9");
  assert.equal(ok.calls, 12);
});

test("bounded work: a source that never satisfies the classes ends in a failure after MAX_ATTEMPTS candidates", () => {
  const c = stub([], 0);
  const r = pg.generate({ length: 12, upper: true, lower: false, digits: true, symbols: false }, c);
  assert.deepEqual([r.ok, r.code], [false, "failed"]);
  assert.equal(c.calls, MAX_ATTEMPTS * 12);
  assert.ok(!("value" in r));
});

test("characters are spread over the alphabet (deterministic sweep, no entropy claim)", () => {
  const seen = new Set();
  for (let seed = 1; seed <= 60; seed += 1) for (const ch of pg.generate({ ...ALL, length: 128 }, seeded(seed)).value) seen.add(ch);
  assert.equal(seen.size, new Set(pg.pools(ALL).flat()).size);
});

test("parseLength: whole decimal numbers only", () => {
  assert.equal(pg.parseLength(" 20 "), 20);
  for (const bad of ["", "abc", "1e2", "20.5", "-20", "0x14", "+20", "12345", undefined, null]) assert.ok(Number.isNaN(pg.parseLength(bad)), String(bad));
});

// --- the page ---
const NAMES = ["length", "upper", "lower", "digits", "symbols", "ambiguous", "generate", "result", "reveal", "copy", "clear", "status"];
function page({ crypto = seeded(42), clipboard, win } = {}) {
  const doc = D.makeDoc();
  const nodes = Object.fromEntries(NAMES.map((n) => [n, doc.createElement(n === "length" || n === "result" ? "input" : n === "status" ? "p" : /^(upper|lower|digits|symbols|ambiguous)$/.test(n) ? "input" : "button")]));
  doc.getElementById = (id) => nodes[id.slice(3)];
  nodes.length.value = "20";
  for (const n of ["upper", "lower", "digits"]) nodes[n].checked = true;
  nodes.symbols.checked = false; nodes.ambiguous.checked = false;
  const w = win || D.fakeWin();
  const writes = [];
  const clip = clipboard === undefined ? { writeText: async (t) => { writes.push(t); }, readText: async () => { writes.push("READ"); return ""; } } : clipboard;
  pg.mount({ doc, win: w, crypto, clipboard: clip });
  return { nodes, win: w, writes };
}
const type = (p) => p.nodes.result.attributes.type;

test("page: nothing is generated, read or copied until an explicit 생성; the result is masked and readonly-safe", async () => {
  let draws = 0;
  const base = seeded(5);
  const p = page({ crypto: { getRandomValues(a) { draws += 1; return base.getRandomValues(a); } } });
  assert.equal(draws, 0);
  assert.equal(p.nodes.result.value, "");
  assert.equal(type(p), "password");
  for (const n of ["reveal", "copy", "clear"]) assert.equal(p.nodes[n].disabled, true, n);
  await p.nodes.generate.click();
  assert.ok(draws >= 20);
  const value = p.nodes.result.value;
  assert.equal(value.length, 20);
  assert.match(value, /[A-Z]/); assert.match(value, /[a-z]/); assert.match(value, /[0-9]/);
  assert.equal(type(p), "password");
  assert.ok(!p.nodes.status.textContent.includes(value));
  assert.equal(p.nodes.status.getAttribute("data-error"), null);
  for (const n of ["reveal", "copy", "clear"]) assert.equal(p.nodes[n].disabled, false, n);
  assert.deepEqual(p.writes, [], "no clipboard use without 복사");
});

test("page: reveal and hide are intentional and reflected for assistive tech", async () => {
  const p = page();
  await p.nodes.generate.click();
  await p.nodes.reveal.click();
  assert.equal(type(p), "text");
  assert.equal(p.nodes.reveal.textContent, "숨기기");
  assert.equal(p.nodes.reveal.getAttribute("aria-pressed"), "true");
  await p.nodes.reveal.click();
  assert.equal(type(p), "password");
  assert.equal(p.nodes.reveal.textContent, "보기");
  assert.equal(p.nodes.reveal.getAttribute("aria-pressed"), "false");
  await p.nodes.reveal.click();
  await p.nodes.generate.click();
  assert.equal(type(p), "password", "a new result starts masked");
});

test("page: 복사 writes the shown result through the existing clipboard only on click; never reads it", async () => {
  const p = page();
  await p.nodes.generate.click();
  const value = p.nodes.result.value;
  await p.nodes.copy.click();
  assert.deepEqual(p.writes, [value]);
  assert.match(p.nodes.status.textContent, /복사했습니다/);
  assert.ok(!p.nodes.status.textContent.includes(value));
  assert.ok(!p.writes.includes("READ"));
});

test("page: clipboard missing or refusing gives a Korean error without the password", async () => {
  const none = page({ clipboard: null });
  await none.nodes.generate.click();
  const v1 = none.nodes.result.value;
  await none.nodes.copy.click();
  assert.equal(none.nodes.status.getAttribute("data-error"), "");
  assert.ok(/복사/.test(none.nodes.status.textContent) && !none.nodes.status.textContent.includes(v1));
  const denied = page({ clipboard: { writeText: async () => { throw new Error("NotAllowedError SECRET"); } } });
  await denied.nodes.generate.click();
  const v2 = denied.nodes.result.value;
  await denied.nodes.copy.click();
  assert.equal(denied.nodes.status.getAttribute("role"), "alert");
  assert.ok(!denied.nodes.status.textContent.includes(v2) && !denied.nodes.status.textContent.includes("SECRET"));
  assert.equal(denied.nodes.result.value, v2, "the result stays so the user can copy by hand");
});

test("page: 지우기, a changed setting and pagehide each drop the result", async () => {
  const p = page();
  const made = async () => { await p.nodes.generate.click(); assert.equal(p.nodes.result.value.length, Number(p.nodes.length.value)); };
  await made(); await p.nodes.reveal.click();
  await p.nodes.clear.click();
  assert.equal(p.nodes.result.value, ""); assert.equal(type(p), "password"); assert.equal(p.nodes.copy.disabled, true);
  await made();
  p.nodes.length.value = "24"; await p.nodes.length.fire("input");
  assert.equal(p.nodes.result.value, "");
  assert.match(p.nodes.status.textContent, /설정이 바뀌어/);
  for (const n of ["upper", "lower", "digits", "symbols", "ambiguous"]) {
    await made();
    p.nodes[n].checked = !p.nodes[n].checked; await p.nodes[n].fire("change");
    assert.equal(p.nodes.result.value, "", n);
    p.nodes[n].checked = !p.nodes[n].checked;
  }
  await made(); await p.nodes.reveal.click();
  for (const fn of p.win.listeners.pagehide) fn({});
  assert.equal(p.nodes.result.value, ""); assert.equal(type(p), "password");
  assert.equal(p.nodes.copy.disabled, true); assert.equal(p.nodes.status.textContent, "");
  await p.nodes.copy.click();
  assert.deepEqual(p.writes, [], "nothing left to copy");
});

test("page: invalid input shows a Korean alert and leaves no earlier result", async () => {
  const p = page();
  await p.nodes.generate.click();
  assert.notEqual(p.nodes.result.value, "");
  for (const bad of ["11", "129", "", "abc", "20.5", "-1"]) {
    await p.nodes.generate.click(); // (re)make one from the default so each case starts with a result
    p.nodes.result.value = "x"; // simulates a visible leftover; the failed attempt must clear it
    p.nodes.length.value = bad;
    await p.nodes.generate.click();
    assert.equal(p.nodes.result.value, "", bad);
    assert.equal(p.nodes.status.getAttribute("role"), "alert", bad);
    assert.match(p.nodes.status.textContent, /12/);
    p.nodes.length.value = "20";
  }
  for (const n of ["upper", "lower", "digits"]) p.nodes[n].checked = false;
  await p.nodes.generate.click();
  assert.match(p.nodes.status.textContent, /문자 종류/);
  assert.equal(p.nodes.result.value, "");
});

test("page: without Web Crypto it fails closed and offers nothing", async () => {
  for (const crypto of [null, {}]) {
    const p = page({ crypto });
    await p.nodes.generate.click();
    assert.equal(p.nodes.result.value, "");
    assert.equal(p.nodes.status.getAttribute("role"), "alert");
    assert.match(p.nodes.status.textContent, /난수/);
    assert.equal(p.nodes.copy.disabled, true);
  }
  // not even Math.random is a fallback
  const real = Math.random; Math.random = () => { throw new Error("Math.random used"); };
  try { const p = page({ crypto: null }); await p.nodes.generate.click(); assert.equal(p.nodes.result.value, ""); } finally { Math.random = real; }
});

test("page: a failing source is reported without logging or leaking the result", async () => {
  const logged = [];
  const saved = {};
  for (const k of ["log", "error", "warn", "info", "debug"]) { saved[k] = console[k]; console[k] = (...a) => logged.push(a.join(" ")); }
  try {
    const p = page({ crypto: { getRandomValues() { throw new Error("SECRET"); } } });
    await p.nodes.generate.click();
    assert.equal(p.nodes.result.value, "");
    assert.ok(!p.nodes.status.textContent.includes("SECRET"));
    const q = page(); await q.nodes.generate.click(); await q.nodes.copy.click(); await q.nodes.reveal.click(); await q.nodes.clear.click();
  } finally { Object.assign(console, saved); }
  assert.deepEqual(logged, []);
});

test("page: storage is untouched and the source has no network, storage, log or extension-API use", async () => {
  const trap = new Proxy({}, { get(_, k) { throw new Error(`storage touched: ${String(k)}`); } });
  const win = D.fakeWin();
  for (const k of ["localStorage", "sessionStorage", "indexedDB", "caches", "chrome"]) Object.defineProperty(win, k, { get() { throw new Error(`${k} touched`); } });
  void trap;
  const p = page({ win });
  await p.nodes.generate.click(); await p.nodes.reveal.click(); await p.nodes.copy.click(); await p.nodes.clear.click();
  const src = fs.readFileSync(path.join(EXT, "password-generator.js"), "utf8");
  assert.doesNotMatch(src, /localStorage|sessionStorage|indexedDB|chrome\.storage|document\.cookie|fetch\(|XMLHttpRequest|sendBeacon|WebSocket|console\.|Math\.random|chrome\.|readText|postMessage|sendMessage/);
  assert.match(src, /getRandomValues/);
});

test("wiring: a dedicated Korean password generator document with no clipboard permission", () => {
  const html = fs.readFileSync(path.join(EXT, "password-generator.html"), "utf8");
  assert.match(html, /<html lang="ko">/);
  assert.match(html, /<title>비밀번호 생성기/);
  assert.match(html, /src="password-generator\.js"/);
  assert.match(html, /<input id="pg-result" type="password" readonly/);
  assert.match(html, /id="pg-length"[^>]*min="12"[^>]*max="128"[^>]*value="20"/);
  for (const n of NAMES) assert.match(html, new RegExp(`id="pg-${n}"`), n);
  assert.doesNotMatch(html, /<script(?![^>]*src=)/);
  const manifest = JSON.parse(fs.readFileSync(path.join(EXT, "manifest.json"), "utf8"));
  assert.ok(!(manifest.permissions || []).includes("clipboardWrite") && !(manifest.permissions || []).includes("clipboardRead"));
  assert.ok(!(manifest.optional_permissions || []).some((x) => /clipboard/.test(x)));
});

test("settings: only #devices has the fixed password generator link among device and extension routes", () => {
  for (const hash of ["#devices", "#extensions", "#devices-extensions"]) {
    const { root, page } = D.mountSettings({ hash });
    try {
      const anchors = D.all(root, (node) => node.tagName === "A");
      assert.equal(anchors.some((link) => link.getAttribute("href") === "device-management.html"), hash !== "#extensions", hash);
      const generatorLinks = anchors.filter((link) =>
        link.textContent === "비밀번호 생성기" || link.getAttribute("href") === "password-generator.html");
      assert.deepEqual(generatorLinks.map((link) => [link.textContent, link.getAttribute("href")]),
        hash === "#devices" ? [["비밀번호 생성기", "password-generator.html"]] : [], hash);
    } finally {
      page.dispose();
    }
  }
});

test("settings: #passwords redirects to vault settings, where unlocking enables the separate vault link", async () => {
  const { root, page, assigned, chrome } = D.mountSettings({ hash: "#passwords" });
  try {
    assert.deepEqual(assigned, [["replace", "vault.html#settings-passwords"]]);
    assert.equal(root.children.length, 0);
  } finally {
    page.dispose();
  }

  const doc = D.makeDoc();
  const createElement = doc.createElement;
  doc.createElement = (tag) => {
    const node = createElement(tag);
    node.classList = { add(name) { node.className += " " + name; } };
    node.append = (...children) => children.forEach((child) => node.appendChild(child));
    node.getBoundingClientRect = () => ({ top: 0 });
    Object.defineProperty(node, "firstChild", { get: () => node.children[0] ?? null });
    return node;
  };
  doc.getElementById = (id) => id === "vault-settings" ? doc.app : null;
  const [, destination] = assigned[0];
  const location = new URL(chrome.runtime.getURL(destination));
  const actions = [];
  const win = Object.assign(D.fakeWin(), {
    document: doc, chrome, location,
    history: { state: null },
    navigator: { userActivation: { isActive: true } },
    NaruSettingsCatalog: require(path.join(EXT, "settings-catalog.js")),
    NaruSettingsUI: require(path.join(EXT, "settings-ui.js")),
    NaruVaultPortability: require(path.join(EXT, "vault_portability.js")),
    async naruApi(method, url, { action }) {
      assert.equal(method, "POST");
      assert.equal(url, "/v1/vault");
      actions.push(action);
      const unlocked = action === "unlock_password";
      return { json: { ok: true, lock: {
        state: unlocked ? "unlocked" : "locked",
        hasMasterPassword: true, hasWindowsHello: false, hasRecoveryKey: true,
        remainingIdleSecs: unlocked ? 300 : null,
        backoffRemainingSecs: 0, failedAttempts: 0,
      } } };
    },
  });
  win.top = win;
  require(path.join(EXT, "vault.js")).start(win);
  await new Promise((resolve) => setImmediate(resolve));

  const [openRow] = D.all(doc.app, (node) => node.getAttribute("data-settings-row") === "open-vault");
  assert.equal(openRow.hidden, true);
  const tap = async (label) => {
    const [button] = D.all(doc.app, (node) => node.tagName === "BUTTON" && node.textContent === label);
    await button.fire("click", { isTrusted: true });
  };
  await tap("잠금 해제");
  assert.deepEqual(actions, ["lock_status"]);
  assert.equal(openRow.hidden, true);
  await tap("금고 암호로 열기");
  assert.deepEqual(actions, ["lock_status", "unlock_password"]);
  assert.equal(openRow.hidden, false);
  const [link] = D.all(openRow, (node) => node.tagName === "A");
  assert.equal(link.textContent, "금고 열기");
  assert.equal(link.getAttribute("href"), chrome.runtime.getURL("vault.html#passwords"));
  assert.equal(win.location.hash, "#settings-passwords");
});
