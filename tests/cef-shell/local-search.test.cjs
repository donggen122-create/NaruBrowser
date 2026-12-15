"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const D = require("./fake-dom.cjs");
const LS = require("../../cef-host/extension/local-search.js");

const flush = () => new Promise((resolve) => setImmediate(resolve));

function setup(over = {}) {
  const doc = D.makeDoc();
  const win = D.fakeWin();
  const calls = { tabs: [], bookmarks: [], history: [], updated: [], windows: [], created: [] };
  const chrome = {
    tabs: {
      query: async (q) => { calls.tabs.push(q); return over.tabs ?? []; },
      update: async (id, props) => { calls.updated.push([id, props]); },
      create: async (props) => { calls.created.push(props); return { ...props, id: 101 }; },
      getCurrent: async () => ({ id: 99 }),
    },
    windows: { update: async (id, props) => { calls.windows.push([id, props]); } },
    bookmarks: { search: async (q) => { calls.bookmarks.push(q); if (over.bookmarksFail) throw new Error("x"); return over.bookmarks ?? []; }, ...over.bookmarkAPI },
    history: { search: async (q) => { calls.history.push(q); if (over.historyFail) throw new Error("x"); return over.history ?? []; } },
  };
  if (over.closed) {
    calls.restored = [];
    chrome.sessions = {
      getRecentlyClosed: async (o) => { calls.closedAsked = o; if (over.closedFail) throw new Error("x"); const l = over.closed; return typeof l === "function" ? l() : l; },
      restore: async (id) => { calls.restored.push(id); return over.restoreResult ?? { tab: { id: 1 } }; },
    };
  }
  if (over.noCurrent) delete chrome.tabs.getCurrent;
  const ui = LS.mount({ doc, win, chrome, container: doc.app, ...over.options });
  const role = (name) => D.one(ui.el, name);
  const type = async (value) => { const input = role("local-search-input"); input.value = value; await input.fire("input"); };
  const run = async () => { win.runTimers(); await flush(); };
  const key = (name) => role("local-search-input").fire("keydown", { key: name });
  const items = () => D.byRole(ui.el, "local-search-item");
  return { doc, win, chrome, calls, ui, role, type, run, key, items };
}

const TAB = (id, title, url, extra) => ({ id, windowId: 5, title, url, incognito: false, ...extra });
const batch = (count, make) => Array.from({ length: count }, (_, index) => make(index + 1));
const sourceRows = (t, source) => t.items().filter(row => row.attributes["data-source"] === source);
const sourceMore = (t, source) => D.byRole(t.ui.el, "local-search-source-more").find(row => row.attributes["data-source"] === source);
const selectedRow = t => D.all(t.ui.el, row => row.attributes["aria-selected"] === "true")[0];

function channel() {
  const listeners = new Set();
  return { addListener: f => listeners.add(f), removeListener: f => listeners.delete(f),
    fire(...args) { for (const f of listeners) f(...args); }, listeners };
}

test("Korean composition leaves Enter, Escape and arrows to the IME and searches the committed text once", async () => {
  const t = setup({ tabs: [TAB(3, "한글 문서", "https://a.example/")] });
  t.ui.open();
  await t.type("한"); // Superseded before debounce.
  const input = t.role("local-search-input");
  await input.fire("compositionstart");
  input.value = "한ㄱ";
  await input.fire("input", { isComposing: true });
  for (const key of ["Enter", "ArrowDown", "Escape"]) assert.equal((await t.key(key)).prevented, undefined);
  await t.run();
  assert.deepEqual(t.calls.tabs, []);
  assert.equal(t.role("local-search-panel").hidden, false);
  input.value = "한글";
  await input.fire("compositionend");
  await input.fire("input");
  await t.run();
  assert.equal(t.calls.tabs.length, 1);
  assert.match(D.text(t.items()[0]), /한글 문서/);
  await input.fire("keydown", { key: "Enter", keyCode: 229 });
  await input.fire("keydown", { key: "Enter", isComposing: true });
  assert.deepEqual(t.calls.updated, []);
  await t.key("Enter");
  assert.deepEqual(t.calls.updated, [[3, { active: true }]]);
});

test("it starts collapsed and does nothing until asked", async () => {
  const t = setup();
  assert.equal(t.role("local-search-panel").hidden, true);
  assert.equal(t.role("local-search-toggle").getAttribute("aria-expanded"), "false");
  await t.role("local-search-toggle").click();
  assert.equal(t.role("local-search-panel").hidden, false);
  assert.equal(t.doc.activeElement, t.role("local-search-input"));
  assert.ok(D.all(t.ui.el, (e) => e.tagName === "LABEL" && e.attributes.for === "local-search-input").length === 1);
  assert.deepEqual([t.calls.tabs, t.calls.bookmarks, t.calls.history].map((c) => c.length), [0, 0, 0]);
});

test("blank input never searches; text is trimmed and debounced", async () => {
  const t = setup({ tabs: [TAB(1, "나루 소개", "https://naru.example/a")] });
  await t.role("local-search-toggle").click();
  await t.type("   ");
  assert.equal(t.win.timers.length, 0);
  await t.type(" 나루 ");
  await t.type(" 나루 소");
  assert.equal(t.win.timers.length, 1, "earlier timer cancelled");
  assert.equal(t.calls.bookmarks.length, 0, "nothing before the delay");
  await t.run();
  assert.deepEqual(t.calls.bookmarks, ["나루 소"]);
  assert.equal(t.calls.history[0].text, "나루 소");
});

test("results are bounded per source, grouped, and never go through innerHTML", async () => {
  const many = (n, make) => Array.from({ length: n }, (_, i) => make(i));
  const t = setup({
    tabs: many(9, (i) => TAB(i + 1, `<b>탭 ${i}</b>`, `https://a.example/${i}`)),
    bookmarks: many(9, (i) => ({ id: `b${i}`, title: `북마크 ${i}`, url: `https://b.example/${i}` })),
    history: many(9, (i) => ({ id: `h${i}`, title: `기록 ${i}`, url: `https://h.example/${i}` })),
  });
  await t.role("local-search-toggle").click();
  await t.type("a");
  await t.run();
  const by = (s) => t.items().filter((i) => i.attributes["data-source"] === s);
  assert.deepEqual(["tabs", "bookmarks", "history"].map((s) => by(s).length), [5, 5, 5]);
  assert.equal(D.text(by("tabs")[0]).split("\n")[0], "<b>탭 0</b>", "title is plain text");
  const headings = D.all(t.ui.el, (e) => e.tagName === "H3").map((e) => e.textContent);
  assert.deepEqual(headings, ["열린 탭", "북마크", "방문 기록"]);
  assert.equal(t.role("local-search-status").textContent, "15개 결과");
});

test("source more is an arrow/Enter option and only reads that source in five-result batches", async () => {
  const t = setup({
    tabs: batch(12, id => TAB(id, `found tab ${id}`, `https://tabs.example/${id}`)),
    bookmarks: batch(7, id => ({ id: `b${id}`, title: `found bookmark ${id}`, url: `https://bookmarks.example/${id}` })),
    history: batch(9, id => ({ id: `h${id}`, title: `found history ${id}`, url: `https://history.example/${id}` })),
  });
  const tabUpdated = t.chrome.tabs.onUpdated = channel();
  const visited = t.chrome.history.onVisited = channel();
  const counts = () => ["tabs", "bookmarks", "history"].map(source => sourceRows(t, source).length);
  t.ui.open();
  await t.type("found"); await t.run();
  assert.deepEqual(counts(), [5, 5, 5]);
  assert.deepEqual(t.calls.history.map(call => call.maxResults), [24]);
  assert.equal(sourceMore(t, "tabs").attributes.role, "option");
  for (let i = 0; i < 5; i += 1) await t.key("ArrowDown");
  assert.equal(selectedRow(t), sourceMore(t, "tabs"));
  await t.key("Enter");
  assert.deepEqual(counts(), [10, 5, 5]);
  assert.deepEqual([t.calls.tabs.length, t.calls.bookmarks.length, t.calls.history.length], [2, 1, 1]);
  assert.equal(selectedRow(t), sourceRows(t, "tabs")[5]);
  assert.equal(t.doc.activeElement, t.role("local-search-input"));
  assert.deepEqual(t.calls.updated, []);

  await sourceMore(t, "history").click();
  assert.deepEqual(counts(), [10, 5, 9]);
  assert.deepEqual(t.calls.history.map(call => call.maxResults), [24, 44]);
  assert.equal(selectedRow(t), sourceRows(t, "history")[5]);
  assert.equal(sourceMore(t, "history"), undefined);
  tabUpdated.fire(2, { title: "changed tab" }); await flush();
  assert.deepEqual(counts(), [10, 5, 9]);
  assert.equal(selectedRow(t), sourceRows(t, "history")[5]);
  visited.fire({ url: "https://history.example/9" }); await t.run();
  assert.equal(t.calls.history.at(-1).maxResults, 44, "refresh retains the expanded history budget");
  assert.deepEqual(counts(), [10, 5, 9]);
  await sourceMore(t, "tabs").click();
  assert.deepEqual(counts(), [12, 5, 9]);
  assert.equal(selectedRow(t), sourceRows(t, "tabs")[10]);
  assert.equal(sourceMore(t, "tabs"), undefined);

  await sourceMore(t, "bookmarks").click();
  assert.deepEqual(counts(), [12, 7, 9]);
  assert.equal(selectedRow(t), sourceRows(t, "bookmarks")[5]);
  await t.type("different"); await t.run();
  assert.deepEqual(counts(), [0, 5, 5]);
  await sourceMore(t, "bookmarks").click();
  t.ui.close(); t.ui.open();
  await t.type("different"); await t.run();
  assert.deepEqual(counts(), [0, 5, 5]);
});

test("repeated source more starts one request and a response for an older query never changes results or focus", async () => {
  const t = setup({ tabs: batch(12, id => TAB(id, `old ${id}`, `https://example.test/${id}`)) });
  const query = t.chrome.tabs.query;
  let release;
  t.ui.open();
  await t.type("old"); await t.run();
  let reads = 0;
  t.chrome.tabs.query = () => {
    reads += 1;
    return new Promise(resolve => { release = resolve; });
  };
  const more = sourceMore(t, "tabs");
  const expanding = more.click();
  await more.click();
  await t.key("Enter");
  assert.equal(reads, 1);
  assert.equal(sourceRows(t, "tabs").length, 5);
  t.chrome.tabs.query = query;
  await t.type("new"); await t.run();
  release(batch(12, id => TAB(id, `old ${id}`, `https://example.test/${id}`)));
  await expanding;
  assert.equal(sourceRows(t, "tabs").length, 0);
  assert.equal(t.role("local-search-input").getAttribute("aria-activedescendant"), null);
});

test("private tabs and non-web URLs are filtered out of every source", async () => {
  const t = setup({
    tabs: [TAB(1, "비공개 a", "https://a.example/", { incognito: true }), TAB(2, "설정 a", "chrome://settings/"), TAB(3, "확장 a", "chrome-extension://x/newtab.html"), TAB(4, "열린 a", "https://a.example/ok")],
    bookmarks: [{ id: "1", title: "a js", url: "javascript:alert(1)" }, { id: "2", title: "a 폴더" }, { id: "3", title: "a ok", url: "http://a.example/" }],
    history: [{ id: "h", title: "a file", url: "file:///c:/a.txt" }, { id: "i", title: "a data", url: "data:text/html,a" }],
  });
  await t.role("local-search-toggle").click();
  await t.type("a");
  await t.run();
  const shown = t.items().map((i) => i.attributes["data-source"] + ":" + D.text(i).split("\n")[0]);
  assert.deepEqual(shown, ["tabs:열린 a", "bookmarks:a ok"]);
  assert.match(D.text(t.ui.el), /결과 없음/, "history shows its empty state");
});

test("a stale search cannot overwrite a newer one, and Escape cancels a pending one", async () => {
  let release;
  const gate = new Promise((resolve) => { release = resolve; });
  const t = setup({ tabs: [] });
  let first = true;
  t.chrome.bookmarks.search = async (q) => {
    if (first) { first = false; await gate; return [{ id: "old", title: "옛 결과", url: "https://old.example/" }]; }
    return [{ id: "new", title: "새 결과", url: "https://new.example/" }];
  };
  await t.role("local-search-toggle").click();
  await t.type("old");
  await t.run();                       // first search is now waiting on the gate
  await t.type("new");
  await t.run();
  assert.match(D.text(t.ui.el), /새 결과/);
  release(); await flush();
  assert.doesNotMatch(D.text(t.ui.el), /옛 결과/);

  await t.type("zzz");
  await t.key("Escape");
  assert.equal(t.win.timers.length, 0);
  assert.equal(t.role("local-search-panel").hidden, true);
  assert.equal(t.role("local-search-input").value, "");
  assert.equal(t.doc.activeElement, t.role("local-search-toggle"));
});

test("empty and error states are shown in words", async () => {
  const t = setup({ bookmarksFail: true });
  await t.role("local-search-toggle").click();
  await t.type("none");
  await t.run();
  const status = t.role("local-search-status").textContent;
  assert.match(status, /맞는 결과가 없습니다/);
  assert.equal(D.byRole(t.ui.el, "local-search-error").length, 1, "only the failing source reports an error");

  const bad = setup({ bookmarksFail: true, historyFail: true });
  bad.chrome.tabs.query = async () => { throw new Error("x"); };
  await bad.role("local-search-toggle").click();
  await bad.type("x");
  await bad.run();
  assert.match(bad.role("local-search-status").textContent, /검색하지 못했습니다/);
  assert.equal(bad.items().length, 0);
});

test("arrow keys move, Enter on a tab focuses its window and activates it", async () => {
  const t = setup({ tabs: [TAB(11, "a 하나", "https://a.example/1"), TAB(12, "a 둘", "https://a.example/2", { windowId: 8 })] });
  await t.role("local-search-toggle").click();
  await t.type("a");
  await t.run();
  assert.equal(t.items()[0].attributes["aria-selected"], "true");
  await t.key("ArrowDown");
  assert.equal(t.items()[1].attributes["aria-selected"], "true");
  assert.equal(t.role("local-search-input").getAttribute("aria-activedescendant"), t.items()[1].attributes.id);
  await t.key("ArrowDown");
  assert.equal(t.items()[0].attributes["aria-selected"], "true", "wraps");
  await t.key("ArrowUp");
  await t.key("Enter");
  assert.deepEqual(t.calls.updated, [[12, { active: true }]]);
  assert.deepEqual(t.calls.windows, [[8, { focused: true }]]);
  assert.equal(t.calls.created.length, 0);
});

test("a bookmark or history entry opens only on click or Enter, in the current tab", async () => {
  const t = setup({ bookmarks: [{ id: "b", title: "북마크", url: "https://b.example/" }], history: [{ id: "h", title: "기록", url: "http://h.example/p" }] });
  await t.role("local-search-toggle").click();
  await t.type("x");
  await t.run();
  assert.equal(t.calls.updated.length, 0, "results alone open nothing");
  await t.items()[1].click();
  assert.deepEqual(t.calls.updated, [[99, { url: "http://h.example/p" }]]);
  await t.key("ArrowUp");
  await t.key("Enter");
  assert.deepEqual(t.calls.updated[1], [99, { url: "https://b.example/" }]);
});

test("without a current tab the URL opens in a new one; Enter before results are ready searches first", async () => {
  const t = setup({ noCurrent: true, bookmarks: [{ id: "b", title: "북마크", url: "https://b.example/" }] });
  await t.role("local-search-toggle").click();
  await t.type("b");
  await t.key("Enter");
  assert.equal(t.calls.created.length, 0, "first Enter only runs the search");
  assert.equal(t.items().length, 1);
  await t.key("Enter");
  assert.deepEqual(t.calls.created, [{ url: "https://b.example/" }]);
});

test("a tab that vanished reports a failure instead of throwing", async () => {
  const t = setup({ tabs: [TAB(1, "a", "https://a.example/")] });
  t.chrome.tabs.update = async () => { throw new Error("No tab"); };
  await t.role("local-search-toggle").click();
  await t.type("a");
  await t.run();
  await t.key("Enter");
  assert.match(t.role("local-search-status").textContent, /열지 못했습니다/);
});

function chatSetup(chats, over = {}) {
  const opened = [];
  const state = { chats };
  const t = setup({ ...over, options: { listChats: () => state.chats, openChat: async (id) => { opened.push(id); if (over.openFail) throw new Error("x"); } } });
  return { ...t, opened, state };
}
const CHAT = (id, title, extra) => ({ id, title, ...extra });

test("the chat source exists only with both callbacks", async () => {
  for (const options of [{}, { listChats: () => [] }, { openChat: () => {} }]) {
    const t = setup({ options });
    assert.equal(t.role("local-search-toggle").textContent, "내 탭·북마크·기록 검색");
    await t.role("local-search-toggle").click(); await t.type("a"); await t.run();
    assert.deepEqual(D.all(t.ui.el, (e) => e.tagName === "H3").map((e) => e.textContent), ["열린 탭", "북마크", "방문 기록"]);
  }
  const c = chatSetup([]);
  assert.equal(c.role("local-search-toggle").textContent, "내 탭·북마크·기록·대화 검색");
});

test("chat titles are searched locally: case-insensitive, no archived or id-less, newest first, bounded", async () => {
  const many = Array.from({ length: 8 }, (_, i) => CHAT(`c${i}`, `Plan ${i}`, { updatedAt: i }));
  const t = chatSetup([CHAT("old", "plan old", { updatedAt: 1 }), CHAT("arch", "PLAN archived", { archived: true }), CHAT("", "plan noid"), CHAT("x", "other"), ...many, CHAT("t1", "plan tie"), CHAT("t2", "plan tie2")]);
  await t.role("local-search-toggle").click(); await t.type("PLAN"); await t.run();
  const chats = t.items().filter((i) => i.attributes["data-source"] === "chats");
  assert.equal(chats.length, 5);
  assert.deepEqual(chats.map((i) => D.text(i).split("\n")[0]), ["Plan 7", "Plan 6", "Plan 5", "Plan 4", "Plan 3"]);
  assert.match(D.text(chats[0]), /이 기기의 대화 · 열기/);
  assert.doesNotMatch(D.text(chats[0]), /https?:/);
  assert.ok(D.all(t.ui.el, (e) => e.tagName === "H3").some((e) => e.textContent === "대화"));
  assert.equal(t.opened.length, 0, "results alone open nothing");
  assert.deepEqual([t.calls.created.length, t.calls.updated.length], [0, 0]);
});

test("a chat opens by click or Enter only, via openChat(id); tab keyboard behaviour is unchanged", async () => {
  const t = chatSetup([CHAT("c1", "회의 메모")], { tabs: [TAB(3, "회의 탭", "https://m.example/")] });
  await t.role("local-search-toggle").click(); await t.type("회의"); await t.run();
  await t.key("Enter");
  assert.deepEqual(t.calls.updated, [[3, { active: true }]]);
  assert.equal(t.opened.length, 0);
  await t.key("ArrowDown");
  assert.equal(t.items()[1].attributes["data-source"], "chats");
  await t.key("Enter");
  assert.deepEqual(t.opened, ["c1"]);
  await t.items()[1].click();
  assert.deepEqual(t.opened, ["c1", "c1"]);
  assert.deepEqual(t.calls.created, []);
});

test("a chat removed, archived or failing opens nothing else", async () => {
  const t = chatSetup([CHAT("c1", "삭제 대화"), CHAT("c2", "보관 대화")]);
  await t.role("local-search-toggle").click(); await t.type("대화"); await t.run();
  t.state.chats = [CHAT("c2", "보관 대화", { archived: true })];
  await t.items()[0].click();
  assert.match(t.role("local-search-status").textContent, /찾을 수 없습니다/);
  await t.items()[1].click();
  assert.match(t.role("local-search-status").textContent, /찾을 수 없습니다/);
  assert.deepEqual([t.opened, t.calls.updated, t.calls.created], [[], [], []]);

  const f = chatSetup([CHAT("c1", "실패 대화")], { openFail: true });
  await f.role("local-search-toggle").click(); await f.type("실패"); await f.run();
  await f.key("Enter");
  assert.deepEqual(f.opened, ["c1"]);
  assert.match(f.role("local-search-status").textContent, /대화를 열지 못했습니다/);
  assert.deepEqual([f.calls.updated, f.calls.created], [[], []]);

  const g = chatSetup(null); // listChats returning garbage shows only that source's error
  g.state.chats = () => { throw new Error("x"); };
  await g.role("local-search-toggle").click(); await g.type("a"); await g.run();
  assert.equal(D.byRole(g.ui.el, "local-search-error").length, 0, "non-array is just empty");
});

const CT = (sid, title, url, extra) => ({ tab: { sessionId: sid, title, url, ...extra } });

test("recently closed tabs: matching regular tabs, incomplete windows omitted, no reads before a search", async () => {
  const t = setup({ closed: [CT("s1", "나루 문서", "https://n.example/d"), { window: { sessionId: "w1", tabs: [{ title: "나루 창", url: "https://n.example/w" }] } },
    CT("s2", "나루 비공개", "https://n.example/p", { incognito: true }), CT("s3", "나루 설정", "chrome://settings/"), CT("", "나루 id없음", "https://n.example/x"), CT("s4", "기타", "https://z.example/naru"), CT("s5", "무관", "https://z.example/")] });
  await t.role("local-search-toggle").click();
  assert.equal(t.calls.closedAsked, undefined);
  await t.type("   "); await t.run();
  assert.equal(t.calls.closedAsked, undefined, "blank input reads nothing");
  await t.type("나루"); await t.run();
  const closed = t.items().filter((i) => i.attributes["data-source"] === "closed");
  assert.deepEqual(closed.map((i) => D.text(i).split("\n")[0]), ["나루 문서", "닫힌 창 · 탭 1개"]);
  assert.match(D.text(closed[0]), /n\.example · 복원/);
  assert.ok(D.all(t.ui.el, (e) => e.tagName === "H3").some((e) => e.textContent === "최근 닫힘"));
  await t.type("naru"); await t.run();
  assert.deepEqual(t.items().filter((i) => i.attributes["data-source"] === "closed").map((i) => D.text(i).split("\n")[0]), ["기타"], "URL match");
  assert.deepEqual(t.calls.restored, [], "results alone restore nothing");
});

test("choosing a closed tab restores exactly its sessionId; an expired one only says so", async () => {
  const state = { list: [CT("a1", "a 첫째", "https://a.example/1"), CT("a2", "a 둘째", "https://a.example/2")] };
  const t = setup({ closed: () => state.list });
  await t.role("local-search-toggle").click(); await t.type("a"); await t.run();
  await t.key("ArrowDown"); await t.key("Enter");
  assert.deepEqual(t.calls.restored, ["a2"]);
  assert.match(t.role("local-search-status").textContent, /복원했습니다/);
  state.list = [CT("a2", "a 둘째", "https://a.example/2")];
  await t.items()[0].click();
  assert.deepEqual(t.calls.restored, ["a2"], "expired ID is not restored, nor is another tab");
  assert.match(t.role("local-search-status").textContent, /복원할 수 없습니다/);
  assert.deepEqual([t.calls.updated, t.calls.created], [[], []]);
  t.chrome.sessions.restore = async () => { throw new Error("x"); };
  await t.items()[1].click();
  assert.match(t.role("local-search-status").textContent, /복원하지 못했습니다/);
});

const CW = (sid, tabs, extra) => ({ window: { sessionId: sid, tabs, ...extra } });

test("a custom source batch applies to chats and closed items independently of a window's page batch", async () => {
  let closedReads = 0, chatReads = 0;
  const pages = batch(5, id => ({ title: `matched page ${id}`, url: `https://closed.test/page/${id}` }));
  const closed = [CW("window", pages), ...batch(4, id => CT(`closed${id}`, `matched tab ${id}`, `https://closed.test/tab/${id}`))];
  const chats = batch(5, id => CHAT(`chat${id}`, `matched chat ${id}`));
  const t = setup({
    closed: () => { closedReads += 1; return closed; },
    options: { limit: 2, listChats: () => { chatReads += 1; return chats; }, openChat() {} },
  });
  t.ui.open();
  await t.type("matched"); await t.run();
  assert.deepEqual([sourceRows(t, "closed").length, sourceRows(t, "chats").length], [2, 2]);
  assert.equal(t.calls.history[0].maxResults, 12);
  assert.equal(D.byRole(t.ui.el, "local-search-window-page").length, 3);
  await t.role("local-search-window-more").click();
  assert.equal(D.byRole(t.ui.el, "local-search-window-page").length, 5);
  assert.deepEqual([closedReads, chatReads], [1, 1]);
  await sourceMore(t, "closed").click();
  assert.equal(sourceRows(t, "closed").length, 4);
  assert.equal(selectedRow(t), sourceRows(t, "closed")[2]);
  assert.equal(D.byRole(t.ui.el, "local-search-window-page").length, 5);
  assert.deepEqual([closedReads, chatReads], [2, 1]);
  await sourceMore(t, "chats").click();
  assert.equal(sourceRows(t, "chats").length, 4);
  assert.equal(selectedRow(t), sourceRows(t, "chats")[2]);
  assert.deepEqual([closedReads, chatReads], [2, 2]);
  assert.deepEqual(t.calls.restored, []);
});
const WT = (title, url, extra) => ({ title, url, ...extra });

test("a closed window with only ordinary web tabs is one labeled result, matched by any tab title or URL", async () => {
  const t = setup({ closed: [CW("w1", [WT("첫 문서", "https://a.example/1"), WT("둘째 글", "http://b.example/two"), WT("셋째", "https://c.example/")])] });
  await t.role("local-search-toggle").click();
  await t.type("둘째"); await t.run();
  const rows = t.items().filter((i) => i.attributes["data-source"] === "closed");
  assert.equal(rows.length, 1);
  assert.match(D.text(rows[0]), /닫힌 창 · 탭 3개/);
  assert.match(D.text(rows[0]), /복원/);
  await t.type("c.example"); await t.run();
  assert.equal(t.items().filter((i) => i.attributes["data-source"] === "closed").length, 1, "URL match");
  assert.deepEqual(t.calls.restored, [], "results alone restore nothing");
});

test("mixed, private, popup, empty or id-less windows are omitted entirely", async () => {
  const ok = WT("나루 정상", "https://a.example/");
  const t = setup({ closed: [
    CW("m1", [ok, WT("나루 설정", "chrome://settings/")]),
    CW("m2", [ok, WT("나루 확장", "chrome-extension://x/p.html")]),
    CW("m3", [ok, WT("나루 비공개", "https://a.example/p", { incognito: true })]),
    CW("m4", [ok], { incognito: true }),
    CW("m5", [ok], { type: "popup" }),
    CW("m6", []),
    CW("", [ok]),
    { window: { sessionId: "m7" } },
    CW("m8", [ok, null]),
    CW("m9", [ok, WT("나루 로그인", "https://user:secret@a.example/")]),
  ] });
  await t.role("local-search-toggle").click();
  await t.type("나루"); await t.run();
  assert.equal(t.items().filter((i) => i.attributes["data-source"] === "closed").length, 0);
  assert.doesNotMatch(D.text(t.ui.el), /설정|확장|비공개|로그인|secret/);
});

test("choosing a closed window restores its exact ID once; stale or no-longer-eligible says so", async () => {
  const state = { list: [CW("w9", [WT("창 a", "https://a.example/1"), WT("창 b", "https://a.example/2")])] };
  const t = setup({ closed: () => state.list, restoreResult: { window: { id: 4 } } });
  await t.role("local-search-toggle").click(); await t.type("창"); await t.run();
  await Promise.all([t.key("Enter"), t.items()[0].click()]);
  assert.deepEqual(t.calls.restored, ["w9"]);
  assert.match(t.role("local-search-status").textContent, /창을 복원했습니다/);
  state.list = [CW("w9", [WT("창 a", "https://a.example/1"), WT("창 b", "chrome://settings/")])]; // became ineligible
  await t.items()[0].click();
  assert.deepEqual(t.calls.restored, ["w9"], "not restored again");
  assert.match(t.role("local-search-status").textContent, /복원할 수 없습니다/);
  state.list = [];
  await t.items()[0].click();
  assert.deepEqual(t.calls.restored, ["w9"]);
  assert.deepEqual([t.calls.updated, t.calls.created, t.calls.windows], [[], [], []]);
});

const pageRows = (t) => D.byRole(t.ui.el, "local-search-window-page");
const pageRestoreRows = (t) => D.byRole(t.ui.el, "local-search-window-page-restore");
const restoreMemberIds = (t) => pageRestoreRows(t).map(row => row.getAttribute("data-member-id"));

test("matching pages of a closed window expand by keyboard in batches while retaining the original tab indexes", async () => {
  const tabs = [1, 2, 3, 4, 5, 6, 7].map((n) => WT(`문서 ${n}`, `https://a.example/${n}`));
  tabs.splice(2, 0, WT("다른", "https://b.example/"));
  const t = setup({ closed: [CW("w1", tabs)] });
  await t.role("local-search-toggle").click(); await t.type("문서"); await t.run();
  assert.equal(t.items().filter((i) => i.attributes["data-source"] === "closed").length, 1, "one window row; the primary action is unchanged");
  assert.match(D.text(t.items()[0]), /창 전체 복원/);
  assert.match(D.text(t.items()[0]), /일치 7개/);
  const more = () => D.byRole(t.ui.el, "local-search-window-more");
  assert.match(D.text(more()[0]), /다음 3개 보기/);
  assert.deepEqual(pageRows(t).map((r) => D.text(r).split("\n")[0]), ["문서 1", "문서 2", "문서 3"]);
  assert.ok(pageRows(t).every((r) => r.attributes.role === "option" && /이 페이지만 새 탭으로 열기/.test(r.attributes["aria-label"])));
  assert.equal(D.all(t.ui.el, (e) => e.tagName === "BUTTON" && e !== t.role("local-search-toggle") && !/ext/.test(e.attributes["data-role"] || "")).length, 0, "no nested buttons");
  await t.key("ArrowDown"); await t.key("ArrowDown");
  assert.equal(pageRows(t)[1].attributes["aria-selected"], "true", "arrow keys reach each address");
  await t.key("ArrowDown"); await t.key("ArrowDown"); await t.key("Enter");
  assert.equal(pageRows(t).length, 6);
  assert.equal(pageRows(t)[3].attributes["aria-selected"], "true", "first newly shown page is selected");
  assert.match(D.text(more()[0]), /다음 1개 보기/);
  const stale = more()[0];
  await stale.click();
  assert.equal(pageRows(t).length, 7);
  assert.equal(more().length, 0);
  assert.deepEqual(t.calls.created, []);
  t.chrome.tabs.getCurrent = async () => ({ id: 99, windowId: 7, incognito: false });
  await t.key("Enter");
  assert.deepEqual(t.calls.created, [{ url: "https://a.example/7", windowId: 7, active: true }]);
  assert.deepEqual(t.calls.restored, []);
  await t.type("a.example"); await t.run();
  assert.equal(pageRows(t).length, 3, "a different search starts with a short list");
  await stale.click();
  assert.equal(pageRows(t).length, 3, "a detached option cannot expand another search");
});

test("opening one page creates an active tab in this window only, restores nothing, and rechecks the session", async () => {
  const state = { list: [CW("w1", [WT("문서 하나", "https://a.example/1"), WT("문서 둘", "https://a.example/2")])] };
  const t = setup({ closed: () => state.list });
  t.chrome.tabs.getCurrent = async () => ({ id: 99, windowId: 7, incognito: false });
  await t.role("local-search-toggle").click(); await t.type("문서"); await t.run();
  await pageRows(t)[1].click();
  assert.deepEqual(t.calls.created, [{ url: "https://a.example/2", windowId: 7, active: true }]);
  assert.deepEqual([t.calls.restored, t.calls.updated, t.calls.windows], [[], [], []]);
  assert.match(t.role("local-search-status").textContent, /닫힌 창은 그대로/);
  state.list = [CW("w1", [WT("문서 하나", "https://a.example/1"), WT("바뀜", "https://evil.example/")])]; // replaced content
  await pageRows(t)[1].click();
  assert.equal(t.calls.created.length, 1, "stale address is rejected");
  assert.match(t.role("local-search-status").textContent, /열 수 없습니다/);
  state.list = [CW("w1", [WT("문서 하나", "https://a.example/1"), WT("문서 둘", "chrome://settings/")])]; // now mixed
  await pageRows(t)[0].click();
  state.list = [];
  await pageRows(t)[0].click();
  assert.equal(t.calls.created.length, 1);
  assert.deepEqual(t.calls.restored, []);
});

test("native recovery is a separate keyboard action for the chosen closed tab, with address opening and page batches preserved", async () => {
  const address = "https://a.example/same";
  const first = WT("문서 하나", address, { sessionId: "member-1" });
  const second = WT("문서 둘", address, { sessionId: "member-2" });
  const withoutId = WT("문서 셋", "https://a.example/3");
  const fourth = WT("문서 넷", "https://a.example/4", { sessionId: "member-4" });
  const state = { list: [CW("window", [first, second, withoutId, fourth])] };
  const t = setup({ closed: () => state.list });
  const onChanged = t.chrome.sessions.onChanged = channel();
  t.chrome.tabs.getCurrent = async () => ({ id: 99, windowId: 7, incognito: false });
  t.chrome.sessions.restore = async (id) => {
    t.calls.restored.push(id);
    state.list = [CW("window", state.list[0].window.tabs.filter(tab => tab.sessionId !== id))];
    onChanged.fire();
    return { tab: { id: 200 } };
  };
  t.ui.open();
  await t.type("문서"); await t.run();
  assert.match(D.text(t.items()[0]), /창 전체 복원/);
  assert.equal(pageRows(t).length, 3);
  assert.deepEqual(restoreMemberIds(t), ["member-1", "member-2"]);
  const secondRestore = pageRestoreRows(t)[1];
  assert.equal(secondRestore.getAttribute("role"), "option");
  assert.equal(secondRestore.getAttribute("aria-label"), "닫힌 창의 이 탭 복원: 문서 둘");
  assert.equal(secondRestore.parentNode, pageRows(t)[1].parentNode);
  assert.deepEqual(t.calls.restored, []);

  await D.one(t.ui.el, "local-search-window-more").click();
  assert.equal(pageRows(t).length, 4);
  assert.equal(selectedRow(t), pageRows(t)[3]);
  assert.deepEqual(restoreMemberIds(t), ["member-1", "member-2", "member-4"]);
  await pageRows(t)[1].click();
  assert.deepEqual(t.calls.created, [{ url: address, windowId: 7, active: true }]);
  assert.deepEqual(t.calls.restored, []);

  // Native identity stays valid even when the ordering of identical addresses changes after the search.
  state.list[0].window.tabs = [second, first, withoutId, fourth];
  await t.key("ArrowDown");
  assert.equal(selectedRow(t), pageRestoreRows(t)[1]);
  await t.role("local-search-input").fire("keydown", { key: "Enter", repeat: true });
  assert.deepEqual(t.calls.restored, []);
  await t.key("Enter");
  await flush();
  assert.deepEqual(t.calls.restored, ["member-2"]);
  assert.equal(t.calls.created.length, 1);
  assert.deepEqual(state.list[0], CW("window", [first, withoutId, fourth]));
  assert.deepEqual(restoreMemberIds(t), ["member-1", "member-4"]);
  assert.equal(selectedRow(t), pageRows(t)[0]);
  assert.equal(t.doc.activeElement, t.role("local-search-input"));
});

test("invalid or ambiguous native member IDs leave address options and suppress the affected native actions", async () => {
  const page = (id, n) => WT(`문서 ${n}`, `https://a.example/${n}`, { sessionId: id });
  const t = setup({ closed: [
    CW("window", [page("valid", 1), page("same", 2), page("same", 3), page("other-window", 4), page("hidden", 5), page(6, 6), page(" ", 7)]),
    CW("other-window", [page("otherwise-valid", 8)]),
    CT("hidden", "문서 비공개", "https://a.example/hidden", { incognito: true }),
  ] });
  t.ui.open();
  await t.type("문서"); await t.run();
  while (D.byRole(t.ui.el, "local-search-window-more").length) await D.one(t.ui.el, "local-search-window-more").click();
  assert.equal(sourceRows(t, "closed").length, 1);
  assert.equal(pageRows(t).length, 7);
  assert.deepEqual(restoreMemberIds(t), ["valid"]);
  assert.deepEqual(t.calls.restored, []);
});

test("native recovery checks the exact parent, member and URL and has no fallback for stale or ineligible results", async () => {
  const chosen = WT("문서 하나", "https://a.example/1", { sessionId: "member" });
  const other = WT("문서 둘", "https://a.example/2", { sessionId: "other" });
  for (const changed of [
    [CW("different-window", [chosen, other])],
    [CW("window", [{ ...chosen, sessionId: "different-member" }, other])],
    [CW("window", [{ ...chosen, url: chosen.url + "#different" }, other])],
    [CW("window", [chosen, { ...other, url: "chrome://settings/" }])],
    [CW("window", [chosen, other], { incognito: true })],
    [CW("window", [chosen, other]), CT("member", "중복", "https://a.example/", { incognito: true })],
  ]) {
    const state = { list: [CW("window", [chosen, other])] };
    const t = setup({ closed: () => state.list });
    t.ui.open();
    await t.type("문서"); await t.run();
    state.list = changed;
    await pageRestoreRows(t)[0].click();
    assert.deepEqual([t.calls.restored, t.calls.created], [[], []]);
    assert.match(t.role("local-search-status").textContent, /복원할 수 없습니다/);
  }
});

test("an in-flight native recovery suppresses multiple requests for the same window and drops preflight results from older revisions", async () => {
  const selected = WT("문서 하나", "https://a.example/1", { sessionId: "member" });
  const original = [CW("window", [selected])];
  const state = { list: original };
  const t = setup({ closed: () => state.list });
  const onChanged = t.chrome.sessions.onChanged = channel();
  t.ui.open();
  await t.type("문서"); await t.run();
  const action = pageRestoreRows(t)[0];
  let release;
  state.list = new Promise(resolve => { release = resolve; });
  const pending = action.click();
  await action.click();
  await t.items()[0].click();
  assert.deepEqual(t.calls.restored, []);

  state.list = [CW("window", [{ ...selected, url: "https://changed.example/" }])];
  onChanged.fire();
  await flush();
  release(original);
  await pending;
  assert.deepEqual(t.calls.restored, []);
  assert.match(t.role("local-search-status").textContent, /복원할 수 없습니다/);
  await action.click();
  assert.deepEqual(t.calls.restored, []);
});

test("a page is not opened from a private or non-normal own window, nor without a window", async () => {
  const mk = async (current, get) => {
    const t = setup({ closed: [CW("w1", [WT("문서", "https://a.example/1")])] });
    t.chrome.tabs.getCurrent = async () => current;
    if (get) t.chrome.windows.get = get;
    await t.role("local-search-toggle").click(); await t.type("문서"); await t.run();
    await pageRows(t)[0].click();
    return t;
  };
  for (const t of [await mk({ id: 1, windowId: 7, incognito: true }), await mk({ id: 1 }), await mk(null),
    await mk({ id: 1, windowId: 7 }, async () => ({ type: "popup" })), await mk({ id: 1, windowId: 7 }, async () => ({ type: "normal", incognito: true }))]) {
    assert.deepEqual([t.calls.created, t.calls.restored], [[], []]);
    assert.match(t.role("local-search-status").textContent, /이 창에서는 열 수 없습니다/);
  }
});

test("a window ID cannot be used to restore a tab result", async () => {
  const state = { list: [CT("x1", "공통 탭", "https://a.example/t")] };
  const t = setup({ closed: () => state.list });
  await t.role("local-search-toggle").click(); await t.type("공통"); await t.run();
  state.list = [CW("x1", [WT("공통 창", "https://a.example/w")])];
  await t.items()[0].click();
  assert.deepEqual(t.calls.restored, []);
  assert.match(t.role("local-search-status").textContent, /복원할 수 없습니다/);
});

test("closed-tab failure stays in its group; without the sessions API nothing changes", async () => {
  const t = setup({ closed: [], closedFail: true, tabs: [TAB(1, "a", "https://a.example/")] });
  await t.role("local-search-toggle").click(); await t.type("a"); await t.run();
  assert.equal(D.byRole(t.ui.el, "local-search-error").length, 1);
  assert.equal(t.items().length, 1);
  const n = setup({ tabs: [TAB(1, "a", "https://a.example/")] });
  n.chrome.sessions = { getRecentlyClosed: async () => [] }; // restore missing
  const m = LS.mount({ doc: n.doc, win: n.win, chrome: n.chrome });
  assert.equal(D.all(m.el, (e) => e.tagName === "H3").length, 0);
  await n.role("local-search-toggle").click(); await n.type("a"); await n.run();
  assert.deepEqual(D.all(n.ui.el, (e) => e.tagName === "H3").map((e) => e.textContent), ["열린 탭", "북마크", "방문 기록"]);
});

const XID = (c) => c.repeat(32);
const XI = (c, name, description, extra) => ({ id: XID(c), name, description, type: "extension", enabled: true, ...extra });

// A permissions API whose grant state the test controls; request() answers with `answer` (or throws).
function extSetup(over = {}) {
  const state = { granted: over.granted ?? false, answer: over.answer ?? true, requests: 0, removes: 0, listeners: { onAdded: [], onRemoved: [] }, list: over.list ?? [] };
  const t = setup({ tabs: over.tabs, bookmarks: over.bookmarks });
  t.chrome.runtime = { id: XID("a") };
  t.chrome.permissions = {
    contains: async () => state.granted,
    request: async () => { state.requests += 1; if (state.answer === "throw") throw new Error("x"); if (state.answer) state.granted = true; return state.answer === true; },
    remove: async () => { state.removes += 1; state.granted = false; return true; },
    onAdded: { addListener: (f) => state.listeners.onAdded.push(f), removeListener: (f) => { state.listeners.onAdded = state.listeners.onAdded.filter((x) => x !== f); } },
    onRemoved: { addListener: (f) => state.listeners.onRemoved.push(f), removeListener: (f) => { state.listeners.onRemoved = state.listeners.onRemoved.filter((x) => x !== f); } },
  };
  t.chrome.management = { getAll: async () => { if (!state.granted) throw new Error("denied"); return state.list; } };
  t.state = state;
  return t;
}
const mountExt = async (over) => {
  const t = extSetup(over);
  t.ui.destroy(); // the shared setup() mounted before the permissions API existed
  const ui = LS.mount({ doc: t.doc, win: t.win, chrome: t.chrome, container: t.doc.app });
  const role = (n) => D.one(ui.el, n);
  const run = async () => { t.win.runTimers(); await flush(); };
  const type = async (v) => { const i = role("local-search-input"); i.value = v; await i.fire("input"); };
  const items = () => D.byRole(ui.el, "local-search-item");
  await flush();
  return { ...t, ui, role, run, type, items, groups: () => D.all(ui.el, (e) => e.tagName === "H3").map((e) => e.textContent) };
};

test("extension search is off by default: no request, no management read, existing search unchanged", async () => {
  const t = await mountExt({ tabs: [TAB(1, "a", "https://a.example/")], list: [XI("b", "a 확장", "")] });
  assert.equal(t.role("local-search-ext-toggle").textContent, "확장 검색 켜기");
  await t.role("local-search-toggle").click(); await t.type("a"); await t.run();
  assert.deepEqual(t.groups(), ["열린 탭", "북마크", "방문 기록"]);
  assert.equal(t.state.requests, 0);
  assert.match(D.text(t.role("local-search-ext-note")), /관리.*권한/);
});

test("the permission is requested only on the user's click; declining keeps normal search", async () => {
  const t = await mountExt({ answer: false, tabs: [TAB(1, "a", "https://a.example/")], list: [XI("b", "a 확장", "")] });
  await t.role("local-search-toggle").click();
  assert.equal(t.state.requests, 0, "opening the panel never asks");
  await t.role("local-search-ext-toggle").click();
  assert.equal(t.state.requests, 1);
  assert.match(t.role("local-search-status").textContent, /허용하지 않아/);
  assert.equal(t.role("local-search-ext-toggle").disabled, false);
  await t.type("a"); await t.run();
  assert.deepEqual(t.groups(), ["열린 탭", "북마크", "방문 기록"]);
  assert.equal(t.items().length, 1);
  t.state.answer = "throw"; // a rejected/failed request is the same as a refusal
  await t.role("local-search-ext-toggle").click();
  assert.match(t.role("local-search-status").textContent, /허용하지 않아/);
});

test("granted: installed ordinary extensions match by name/description; apps, themes and Naru are left out", async () => {
  const t = await mountExt({ answer: true, list: [XI("b", "Dark Reader", "다크 모드"), XI("c", "광고 차단", "dark pages too"), XI("d", "Dark Theme", "", { type: "theme" }),
    XI("e", "Dark App", "", { type: "hosted_app" }), XI("a", "Dark 나루", ""), XI("f", "Dark 불량", "", { id: "../evil" }), XI("g", "무관", "없음")] });
  await t.role("local-search-toggle").click();
  await t.role("local-search-ext-toggle").click(); // user grants
  assert.equal(t.role("local-search-ext-toggle").textContent, "확장 검색 끄기");
  await t.type("DARK"); await t.run();
  const ext = t.items().filter((i) => i.attributes["data-source"] === "extensions");
  assert.deepEqual(ext.map((i) => D.text(i).split("\n")[0]), ["Dark Reader", "광고 차단"]);
  assert.match(D.text(ext[0]), /다크 모드 · 세부 정보/);
  assert.ok(t.groups().includes("설치된 확장"));
});

test("choosing an extension opens only its details page; nothing else", async () => {
  const t = await mountExt({ granted: true, list: [XI("b", "Dark Reader", "x")] });
  await t.role("local-search-toggle").click(); await t.type("dark"); await t.run();
  assert.equal(t.calls.updated.length + t.calls.created.length, 0, "results alone open nothing");
  await t.items()[0].click();
  assert.deepEqual(t.calls.updated, [[99, { url: `chrome://extensions/?id=${XID("b")}` }]]);
  assert.deepEqual([t.calls.created.length, t.calls.windows.length], [0, 0]);
});

test("installed extension results can expand and revocation preserves other expanded groups", async () => {
  const t = await mountExt({
    granted: true,
    tabs: batch(7, id => TAB(id, `dark tab ${id}`, `https://tabs.test/${id}`)),
    list: Array.from("bcdefgh", id => XI(id, `dark ${id}`, "")),
  });
  let reads = 0;
  const getAll = t.chrome.management.getAll;
  t.chrome.management.getAll = async () => { reads += 1; return getAll(); };
  t.ui.open(); await t.type("dark"); await t.run();
  assert.equal(sourceRows(t, "extensions").length, 5);
  await sourceMore(t, "tabs").click();
  await sourceMore(t, "extensions").click();
  assert.equal(sourceRows(t, "extensions").length, 7);
  assert.equal(selectedRow(t), sourceRows(t, "extensions")[5]);
  assert.deepEqual([t.calls.tabs.length, t.calls.bookmarks.length, t.calls.history.length, reads], [2, 1, 1, 2]);
  await t.role("local-search-ext-toggle").click();
  assert.equal(sourceRows(t, "extensions").length, 0);
  assert.equal(sourceRows(t, "tabs").length, 7);
  assert.equal(t.calls.tabs.length, 2);
});

test("turning it off returns the permission and removes extension results; failures stay in their group", async () => {
  const t = await mountExt({ granted: true, tabs: [TAB(1, "dark", "https://a.example/")], list: [XI("b", "Dark Reader", "")] });
  await t.role("local-search-toggle").click(); await t.type("dark"); await t.run();
  assert.equal(t.items().length, 2);
  await t.role("local-search-ext-toggle").click(); await t.run();
  assert.equal(t.state.removes, 1);
  assert.equal(t.state.granted, false);
  assert.equal(t.role("local-search-ext-toggle").textContent, "확장 검색 켜기");
  assert.deepEqual(t.items().map((i) => i.attributes["data-source"]), ["tabs"]);

  const f = await mountExt({ granted: true, tabs: [TAB(1, "dark", "https://a.example/")] });
  f.chrome.management.getAll = async () => { throw new Error("x"); };
  await f.role("local-search-toggle").click(); await f.type("dark"); await f.run();
  assert.equal(D.byRole(f.ui.el, "local-search-error").length, 1);
  assert.equal(f.items().length, 1);
});

test("a permission revoked elsewhere is noticed (event and reopen), and a stale in-flight search is dropped", async () => {
  const t = await mountExt({ granted: true, list: [XI("b", "Dark Reader", "")] });
  await t.role("local-search-toggle").click(); await t.type("dark"); await t.run();
  assert.equal(t.items().length, 1);
  t.state.granted = false;
  for (const f of t.state.listeners.onRemoved) f({ permissions: ["management"] });
  await flush(); await t.run();
  assert.equal(t.role("local-search-ext-toggle").textContent, "확장 검색 켜기");
  assert.equal(t.items().length, 0);
  assert.ok(!t.groups().includes("설치된 확장"));
  await t.role("local-search-toggle").click(); // close
  t.state.granted = true; // granted elsewhere, picked up on the next open
  await t.role("local-search-toggle").click(); await flush();
  assert.equal(t.role("local-search-ext-toggle").textContent, "확장 검색 끄기");

  // an in-flight read that finishes after revocation never shows
  const s = await mountExt({ granted: true, list: [] });
  let release; const gate = new Promise((r) => { release = r; });
  s.chrome.management.getAll = async () => { await gate; return [XI("b", "Dark Late", "")]; };
  await s.role("local-search-toggle").click(); await s.type("dark"); await s.run();
  s.state.granted = false;
  for (const f of s.state.listeners.onRemoved) f({});
  await flush();
  release(); await flush();
  assert.doesNotMatch(D.text(s.ui.el), /Dark Late/);
});

test("keyboard: the control is a real button reachable in the panel; Escape closes; destroy drops the listeners", async () => {
  const t = await mountExt({ granted: false });
  await t.role("local-search-toggle").click();
  const btn = t.role("local-search-ext-toggle");
  assert.equal(btn.tagName, "BUTTON");
  assert.equal(btn.getAttribute("aria-describedby"), "local-search-ext-note");
  await btn.fire("keydown", { key: "Escape" });
  assert.equal(t.role("local-search-panel").hidden, true);
  assert.equal(t.doc.activeElement, t.role("local-search-toggle"));
  assert.equal(t.state.listeners.onRemoved.length, 0, "closing drops the listeners");
  await t.role("local-search-toggle").click();
  assert.equal(t.state.listeners.onRemoved.length, 1);
  t.ui.destroy();
  assert.deepEqual([t.state.listeners.onAdded.length, t.state.listeners.onRemoved.length], [0, 0]);
});

test("a closed search touches no permission API; open registers once, close/destroy unregister, stale answers are dropped", async () => {
  const t = await mountExt({ granted: true, list: [XI("b", "Dark Reader", "")] });
  let contains = 0, release = null;
  const base = t.chrome.permissions.contains;
  t.chrome.permissions.contains = async (...a) => { contains += 1; const answer = await base(...a); if (release) await release.gate; return answer; };
  const counts = () => [contains, t.state.listeners.onAdded.length, t.state.listeners.onRemoved.length];
  await flush();
  assert.deepEqual(counts(), [0, 0, 0], "mounted and closed: no contains, no listeners");
  assert.equal(t.role("local-search-ext-toggle").textContent, "확장 검색 켜기");
  await t.role("local-search-toggle").click(); await flush(); // open
  assert.deepEqual(counts(), [1, 1, 1]);
  assert.equal(t.role("local-search-ext-toggle").textContent, "확장 검색 끄기");
  await t.role("local-search-toggle").click(); // close
  assert.deepEqual(counts(), [1, 0, 0]);
  await t.role("local-search-toggle").click(); await flush(); // reopen
  assert.deepEqual(counts(), [2, 1, 1]);

  // close while an answer is in flight, then revoke and reopen: the old "granted" never wins
  await t.role("local-search-toggle").click(); // close
  let open; release = { gate: new Promise((r) => { open = r; }) };
  await t.role("local-search-toggle").click(); // reopen, contains() pending (will say granted)
  assert.equal(t.role("local-search-ext-toggle").disabled, true);
  await t.role("local-search-toggle").click(); // close again
  t.state.granted = false;
  release = null;
  await t.role("local-search-toggle").click(); await flush(); // reopen, answers "revoked"
  open(); await flush();
  assert.equal(t.role("local-search-ext-toggle").textContent, "확장 검색 켜기");
  assert.deepEqual([t.state.listeners.onAdded.length, t.state.listeners.onRemoved.length], [1, 1], "never registered twice");

  // request still happens directly inside the click, and a destroyed mount stays silent
  await t.role("local-search-ext-toggle").click();
  assert.equal(t.state.requests, 1);
  const before = contains;
  t.ui.destroy(); await flush();
  assert.deepEqual([t.state.listeners.onAdded.length, t.state.listeners.onRemoved.length], [0, 0]);
  assert.equal(contains, before);
});

test("without the permissions API there is no control at all", async () => {
  const t = setup();
  assert.equal(D.byRole(t.ui.el, "local-search-ext-toggle").length, 0);
});

test("the module asks for nothing beyond the browser's own stores", () => {
  const source = require("node:fs").readFileSync(require.resolve("../../cef-host/extension/local-search.js"), "utf8");
  assert.doesNotMatch(source, /fetch\(|XMLHttpRequest|sendMessage|localStorage|sessionStorage|chrome\.storage|innerHTML|naruApi|WebSocket/);
});

test("saved addresses distinguish paths on one site and omit URL credentials", async () => {
  const t = setup({ history: [
    { id:"1", title:"Report", url:"https://analyst:test@naru.test/reports?year=1" },
    { id:"2", title:"Report", url:"https://naru.test/reports?year=2" },
  ] });
  t.ui.open(); await t.type("report"); await t.run();
  const labels = t.items().map(row => D.text(row));
  assert.ok(labels[0].includes("naru.test/reports?year=1") && !labels[0].includes("analyst:test"));
  assert.ok(labels[1].includes("naru.test/reports?year=2"));
});

test("regular visits and matching or previously matching titles refresh history from the store", async () => {
  const known = { id: "known", title: "café archive", url: "https://example.test/old" };
  const firstVisit = { id: "visit", title: "café visit", url: "https://example.test/visit" };
  const lateTitle = { id: "late", title: "", url: "https://example.test/late" };
  const t = setup({ bookmarks: [{ id: "b", title: "café bookmark", url: "https://example.test/saved" }] });
  let store = [known];
  t.chrome.history.search = async q => {
    t.calls.history.push(q);
    return store.filter(item => item.title.includes(q.text)).slice(0, q.maxResults);
  };
  const visited = t.chrome.history.onVisited = channel();
  const updated = t.chrome.tabs.onUpdated = channel();
  const history = () => sourceRows(t, "history").map(row => D.text(row).split("\n")[0]);
  assert.equal(visited.listeners.size, 0);
  t.ui.open(); t.ui.open();
  assert.equal(visited.listeners.size, 1);
  visited.fire(firstVisit);
  await t.run();
  assert.equal(t.calls.history.length, 0, "no read before an active query");
  await t.type("café"); await t.run();
  await t.key("ArrowDown");
  assert.deepEqual(history(), ["café archive"]);
  const initial = t.calls.history.length;
  for (const url of ["chrome://history/", "file:///c:/example.html", "data:text/plain,café"]) visited.fire({ url });
  visited.fire({ url: firstVisit.url, incognito: true });
  updated.fire(1, { title: "café private" }, TAB(1, "", firstVisit.url, { incognito: true }));
  updated.fire(2, { title: "unrelated" }, TAB(2, "", "https://example.test/unrelated"));
  await t.run();
  assert.equal(t.calls.history.length, initial);

  store = [firstVisit, lateTitle, known];
  visited.fire({ id: firstVisit.id, url: firstVisit.url, title: "" });
  visited.fire({ id: lateTitle.id, url: lateTitle.url, title: "" });
  await flush();
  assert.equal(t.win.timers.length, 1);
  assert.equal(t.calls.history.length, initial);
  await t.run();
  assert.equal(t.calls.history.length, initial + 1);
  assert.deepEqual(history(), ["café visit", "café archive"]);
  assert.match(D.text(selectedRow(t)), /café archive/);
  assert.equal(t.calls.bookmarks.length, 1);

  lateTitle.title = "café late title";
  updated.fire(3, { title: lateTitle.title }, TAB(3, lateTitle.title, lateTitle.url));
  await t.run();
  assert.deepEqual(history(), ["café visit", "café late title", "café archive"]);
  lateTitle.title = "renamed";
  updated.fire(3, { title: lateTitle.title }, TAB(3, lateTitle.title, lateTitle.url));
  await t.run();
  assert.deepEqual(history(), ["café visit", "café archive"]);
  assert.match(D.text(selectedRow(t)), /café archive/);

  visited.fire(firstVisit);
  const input = t.role("local-search-input");
  await input.fire("compositionstart");
  visited.fire(firstVisit);
  const before = t.calls.history.length;
  await t.run();
  assert.equal(t.calls.history.length, before, "composing clears the pending refresh");
  input.value = "café";
  await input.fire("compositionend"); await t.run();
  visited.fire(firstVisit);
  t.ui.close();
  assert.equal(t.win.timers.length, 0);
  assert.equal(visited.listeners.size, 0);
  t.ui.open(); t.ui.destroy();
  assert.equal(updated.listeners.size + visited.listeners.size, 0);
});

test("a pending visit refresh cannot restore a removed result and queues one fresh lookup", async () => {
  const old = { id: "old", title: "old", url: "https://example.test/old" };
  const newer = { id: "newer", title: "newer", url: "https://example.test/newer" };
  const latest = { id: "latest", title: "latest", url: "https://example.test/latest" };
  const t = setup();
  const visited = t.chrome.history.onVisited = channel();
  const removed = t.chrome.history.onVisitRemoved = channel();
  let store = [old], release;
  t.chrome.history.search = async q => {
    const snap = store.slice();
    t.calls.history.push(q);
    if (t.calls.history.length === 2) await new Promise(resolve => { release = resolve; });
    return snap;
  };
  t.ui.open();
  await t.type("example"); await t.run();
  store = [newer, old]; visited.fire(newer);
  await t.run();
  assert.equal(t.calls.history.length, 2);

  store = [latest, newer];
  removed.fire({ urls: [old.url] });
  visited.fire(latest); visited.fire(newer);
  await t.run();
  assert.equal(t.calls.history.length, 2);
  assert.deepEqual(sourceRows(t, "history"), []);
  release(); await flush();
  assert.deepEqual(sourceRows(t, "history"), []);
  await t.run();
  assert.equal(t.calls.history.length, 3);
  assert.deepEqual(sourceRows(t, "history").map(row => D.text(row).split("\n")[0]), ["latest", "newer"]);
});

test("history removal drops only matching history rows while the panel is open", async () => {
  const url = "https://naru.test/memo", other = "https://naru.test/archive";
  const t = setup({ bookmarks: [{id:"b",title:"naru memo",url}], history: [{id:"1",title:"naru memo",url},{id:"2",title:"naru archive",url:other}] });
  const listeners = new Set();
  t.chrome.history.onVisitRemoved = { addListener: f => listeners.add(f), removeListener: f => listeners.delete(f) };
  const emit = data => listeners.forEach(f => f(data));
  const by = source => t.items().filter(i => i.attributes["data-source"] === source);
  assert.equal(listeners.size,0);
  t.ui.open(); t.ui.open(); assert.equal(listeners.size,1);
  await t.type("naru"); await t.run();
  emit({allHistory:false,urls:[url]});
  assert.equal(by("history").length,1);
  assert.ok(D.text(by("history")[0]).includes("archive"));
  assert.equal(by("bookmarks").length,1);
  emit({allHistory:true,urls:[]});
  assert.equal(by("history").length,0);
  assert.equal(t.calls.history.length,1);
  t.ui.close(); assert.equal(listeners.size,0);
  t.ui.open(); t.ui.destroy(); assert.equal(listeners.size,0);
});

test("history removal during another source's lookup never restores a stale row", async () => {
  let resume;
  const gate = new Promise(resolve => { resume = resolve; });
  const t = setup();
  let notify, reads = 0;
  t.chrome.history.onVisitRemoved = {addListener(f){notify=f;},removeListener(){}};
  t.chrome.history.search = async () => ++reads === 1 ? [{id:"h",title:"removed",url:"https://naru.test/old"}] : [];
  t.chrome.bookmarks.search = async () => { await gate; return []; };
  t.ui.open();
  const lookup = t.ui.search("naru");
  await flush();
  notify({allHistory:true,urls:[]});
  resume(); await lookup;
  assert.equal(reads,2);
  assert.equal(t.items().length,0);
});

test("bookmark removal/rename elsewhere re-reads only bookmarks; stale, in-flight and closed cases", async () => {
  let store = [{id:"a",title:"naru one",url:"https://naru.test/1"},{id:"b",title:"naru two",url:"https://naru.test/2"}];
  const t = setup();
  const ls = {};
  t.chrome.bookmarks.search = async q => { t.calls.bookmarks.push(q); const snap = store.slice(); return snap; };
  for (const name of ["onRemoved","onChanged","onCreated"]) {
    ls[name] = new Set();
    t.chrome.bookmarks[name] = {
      addListener: fn => ls[name].add(fn),
      removeListener: fn => ls[name].delete(fn),
    };
  }
  const emit = n => ls[n].forEach(f => f("x", {}));
  const bm = () => t.items().filter(i => i.attributes["data-source"] === "bookmarks").map(i => D.text(i));
  t.ui.open(); t.ui.open();
  assert.deepEqual(Object.values(ls).map(s=>s.size), [1,1,1]);
  await t.type("naru"); await t.run();
  assert.equal(bm().length, 2);
  const others = [t.calls.tabs.length, t.calls.history.length];
  store = [store[1]]; emit("onRemoved"); emit("onRemoved"); await flush();
  assert.equal(bm().length, 1);
  assert.equal(t.calls.bookmarks.length, 2, "two events in one tick share one read");
  assert.deepEqual([t.calls.tabs.length, t.calls.history.length], others, "other sources are not re-read");
  store = [{id:"b",title:"renamed",url:"https://naru.test/2"}]; emit("onChanged"); await flush();
  assert.ok(bm()[0].includes("renamed"));
  // an in-flight refresh is dropped when a newer event arrives
  let gate; const slow = new Promise(r => { gate = r; });
  t.chrome.bookmarks.search = async () => { const s = store.slice(); if (!gate.used) { gate.used = true; await slow; } return s; };
  store = [{id:"b",title:"old",url:"https://naru.test/2"}]; emit("onChanged"); await flush();
  store = []; emit("onChanged"); await flush();
  gate(); await flush(); await flush();
  assert.equal(bm().length, 0);
  // close: no listeners, no reads; reopen starts clean
  t.ui.close(); assert.deepEqual(Object.values(ls).map(s=>s.size), [0,0,0]);
  t.ui.open(); assert.equal(ls.onRemoved.size, 1); t.ui.destroy(); assert.equal(ls.onChanged.size, 0);
});

test("tab changes refresh only web tabs and recently closed results in the open panel", async () => {
  const url = "https://naru.test/paper";
  const data = { tabs: [TAB(8, "paper", url)], closed: [] };
  const t = setup(data);
  const updated = t.chrome.tabs.onUpdated = channel();
  const removed = t.chrome.tabs.onRemoved = channel();
  const closed = t.chrome.sessions.onChanged = channel();
  const results = key => t.items().filter(el => el.attributes["data-source"] === key).map(D.text);
  t.ui.open();
  await t.type("naru"); await t.run();
  const reads = t.calls.tabs.length;
  updated.fire(8, { audible: true }); await flush();
  assert.equal(t.calls.tabs.length, reads);
  data.tabs[0].title = "renamed paper";
  updated.fire(8, { title: "renamed paper" }); await flush();
  assert.match(results("tabs")[0], /renamed paper/);
  data.tabs = []; data.closed = [CT("restorable", "renamed paper", url)];
  removed.fire(8); closed.fire(); await flush();
  assert.equal(results("tabs").length, 0);
  assert.match(results("closed")[0], /renamed paper/);
  assert.deepEqual([t.calls.bookmarks.length, t.calls.history.length], [1, 1]);
  t.ui.close();
  assert.ok([updated, removed, closed].every(e => e.listeners.size === 0));
});

test("history deletion while a bookmark refresh is pending preserves both changes", async () => {
  const url = "https://naru.test/memo";
  const t = setup({history:[{id:"h",url,title:"naru memo"}]});
  let created, removed, finish;
  t.chrome.bookmarks.onCreated = {addListener(fn){created=fn;},removeListener(){}};
  t.chrome.history.onVisitRemoved = {addListener(fn){removed=fn;},removeListener(){}};
  t.ui.open();
  await t.type("naru");
  await t.run();
  t.chrome.bookmarks.search = () => new Promise(resolve=>{finish=resolve;});
  created();
  await flush();
  removed({urls:[url]});
  finish([{id:"b",url,title:"naru saved"}]);
  await flush();
  assert.deepEqual(t.items().map(row=>row.attributes["data-source"]),["bookmarks"]);
});

function editableBookmarks() {
  const bookmark = { id: "b", parentId: "bar", title: "검색용 이름", url: "https://naru.test/original" };
  const managed = { id: "m", parentId: "locked", title: "검색용 정책", url: "https://naru.test/managed", unmodifiable: "managed" };
  const folder = (id, title, children = []) => ({ id, title, children });
  const first = folder("one", "자료");
  const second = folder("two", "자료");
  const locked = { ...folder("locked", "관리됨", [managed, folder("child", "관리 하위")]), folderType: "managed" };
  const personal = folder("bar", "북마크바", [bookmark, folder("work", "업무", [first]), folder("home", "개인", [second])]);
  const root = folder("0", "", [personal, locked]);
  const writes = [];
  const moved = new Set();
  let treeReads = 0;
  const currentFolder = () => [personal, first, second, locked].find(f => f.id === bookmark.parentId);
  const inTree = () => currentFolder().children.includes(bookmark);
  const bookmarkAPI = {
    search: async (q) => structuredClone([...(inTree() ? [bookmark] : []), managed].filter(node => `${node.title} ${node.url}`.includes(q))),
    getTree: async () => { treeReads++; return structuredClone([root]); },
    update: async (id, change) => { writes.push(["update", id, change]); Object.assign(bookmark, change); return { ...bookmark }; },
    move: async (id, change) => {
      writes.push(["move", id, change]);
      const from = currentFolder();
      from.children.splice(from.children.indexOf(bookmark), 1);
      Object.assign(bookmark, change);
      currentFolder().children.push(bookmark);
      for (const f of moved) f();
      return { ...bookmark };
    },
    onMoved: { addListener: (f) => moved.add(f), removeListener: (f) => moved.delete(f) },
  };
  const t = setup({ bookmarkAPI });
  const lookup = async (query = "검색용") => { t.ui.open(); await t.type(query); await t.run(); };
  const edit = (name) => t.role(`local-search-bookmark-${name}`);
  const field = async (name, value) => {
    const node = edit(name);
    node.value = value;
    await node.fire(name === "folder" ? "change" : "input");
  };
  return { ...t, lookup, edit, field, bookmark, first, second, personal, locked, writes, moved, treeReads: () => treeReads };
}

test("a bookmark can be opened or edited from the combobox, with rename and move updating the same stored node", async () => {
  const t = editableBookmarks();
  await t.lookup();
  assert.equal(t.treeReads(), 0);
  assert.equal(t.role("local-search-status").textContent, "2개 결과");
  assert.equal(t.moved.size, 1);
  const action = t.edit("edit");
  assert.equal(action.parentNode, t.items()[0].parentNode, "open and edit share a visual row");
  assert.equal(action.getAttribute("role"), "option");
  assert.match(action.getAttribute("aria-label"), /검색용 이름/);
  assert.equal(t.items()[0].getAttribute("aria-selected"), "true");
  await t.key("Enter");
  assert.deepEqual(t.calls.updated, [[99, { url: t.bookmark.url }]]);
  await t.key("ArrowDown");
  assert.equal(t.role("local-search-input").getAttribute("aria-activedescendant"), action.getAttribute("id"));
  await t.key("Enter");
  assert.equal(t.doc.activeElement, t.edit("title"));
  assert.ok(!t.role("local-search-results").contains(t.edit("editor")));
  assert.deepEqual(t.writes, []);
  assert.equal(t.calls.updated.length, 1);
  assert.equal(t.edit("title").value, t.bookmark.title);
  const folders = t.edit("folder").children.map(n => [n.getAttribute("value"), n.textContent]);
  assert.deepEqual(folders.filter(([id]) => ["one", "two"].includes(id)), [
    ["one", "북마크바 / 업무 / 자료"], ["two", "북마크바 / 개인 / 자료"],
  ]);
  assert.ok(folders.every(([id]) => !["0", "bar", "locked", "child"].includes(id)));
  await t.field("title", " 새 이름 ");
  await t.edit("title").fire("keydown", { key: "Enter", isComposing: true });
  assert.deepEqual(t.writes, []);
  await t.edit("title").fire("keydown", { key: "Enter" });
  await flush();
  assert.match(t.edit("status").textContent, /이름을 저장했습니다/);
  assert.equal(t.items().length, 1, "renamed result no longer matches the query");
  assert.equal(t.edit("editor").hidden, false, "the edited bookmark remains available to move");
  await t.field("folder", "two");
  await t.edit("move").click();
  await flush();
  assert.match(t.edit("status").textContent, /북마크를 옮겼습니다/);
  assert.deepEqual(t.writes, [["update", "b", { title: "새 이름" }], ["move", "b", { parentId: "two" }]]);
  assert.equal(t.treeReads(), 3, "read the live tree on open and before each write");
  assert.deepEqual(t.second.children, [{ id: "b", parentId: "two", title: "새 이름", url: "https://naru.test/original" }]);
  const event = await t.edit("editor").fire("keydown", { key: "Escape" });
  assert.equal(event.prevented, true);
  assert.equal(t.edit("editor").hidden, true);
  assert.equal(t.role("local-search-panel").hidden, false);
  assert.equal(t.doc.activeElement, t.role("local-search-input"));
  t.ui.close();
  assert.equal(t.moved.size, 0);
});

test("bookmark edit rechecks changed, removed and managed sources and rebuilds stale destination choices", async () => {
  for (const [field, value, button] of [["title", "내가 넣은 이름", "rename"], ["url", "https://naru.test/new-url", "save-url"]]) {
    for (const change of [
      t => { t.bookmark.title = "다른 창에서 바뀐 이름"; },
      t => { t.personal.children.shift(); },
      t => { t.personal.children.shift(); t.bookmark.parentId = "locked"; t.locked.children.push(t.bookmark); },
      t => { t.bookmark.url = "https://naru.test/replaced"; },
    ]) {
      const t = editableBookmarks();
      await t.lookup();
      await t.edit("edit").click();
      await t.field(field, value);
      change(t);
      await t.edit(button).click();
      assert.deepEqual(t.writes, []);
      assert.match(t.edit("status").textContent, /바뀌었거나 편집할 수 없습니다/);
      assert.equal(t.edit(button).disabled, true);
    }
  }
  const t = editableBookmarks();
  await t.lookup();
  await t.edit("edit").click();
  await t.field("folder", "two");
  t.second.unmodifiable = "managed";
  await t.edit("move").click();
  assert.deepEqual(t.writes, []);
  assert.match(t.edit("status").textContent, /폴더를 다시 선택하세요/);
  assert.ok(!t.edit("folder").children.some(node => node.getAttribute("value") === "two"));
  assert.equal(t.edit("move").disabled, true);
  await t.field("folder", "one");
  await t.edit("move").click();
  assert.deepEqual(t.writes, [["move", "b", { parentId: "one" }]]);
});

test("saving a bookmark URL changes the address for search and open while preserving its title, folder and id", async () => {
  const t = editableBookmarks();
  const original = { ...t.bookmark };
  await t.lookup("original");
  await t.edit("edit").click();
  const address = t.edit("url");
  assert.equal(address.value, original.url);
  assert.equal(t.edit("save-url").disabled, true);
  await t.field("url", "https://NARU.test:443/original");
  await t.edit("save-url").click();
  assert.equal(address.value, original.url);
  assert.equal(t.treeReads(), 1, "equivalent addresses require no new read or write");
  await t.field("title", "저장하지 않은 이름");
  await t.field("folder", "two");
  await t.field("url", "  http://naru.test/new-address?x=1#page  ");
  assert.equal(t.edit("save-url").disabled, false);
  assert.equal((await address.fire("keydown", { key: "Enter", isComposing: true })).prevented, undefined);
  assert.equal((await address.fire("keydown", { key: "Enter", keyCode: 229 })).prevented, undefined);
  assert.deepEqual(t.writes, []);
  address.focus();
  assert.equal((await address.fire("keydown", { key: "Enter" })).prevented, true);
  await flush();
  const url = "http://naru.test/new-address?x=1#page";
  assert.deepEqual(t.writes, [["update", original.id, { url }]]);
  assert.deepEqual(t.bookmark, { ...original, url });
  assert.equal(address.value, url);
  assert.equal(t.edit("save-url").disabled, true);
  assert.match(t.edit("status").textContent, /주소를 저장했습니다/);
  assert.equal(t.doc.activeElement, address);
  assert.deepEqual(t.calls.updated, []);
  assert.deepEqual(t.items(), [], "old URL no longer matches the query");
  await t.type("new-address");
  await t.run();
  assert.equal(t.items().length, 1);
  await t.items()[0].click();
  assert.deepEqual(t.calls.updated, [[99, { url }]]);
});

test("invalid or unconfirmed bookmark URLs leave the stored address intact", async () => {
  const t = editableBookmarks();
  const original = t.bookmark.url;
  await t.lookup("original");
  await t.edit("edit").click();
  const address = t.edit("url");
  for (const invalid of ["", "naru.test/path", "//naru.test/path", "https:naru.test", "https:///naru.test",
    "https://bad host/", "https://naru.test/space here", "https://name:secret@naru.test/", "https://@naru.test/",
    "chrome://settings/", "chrome-extension://id/page", "file:///tmp/example", "javascript:alert(1)"]) {
    await t.field("url", invalid);
    await t.edit("save-url").click();
    assert.equal(address.getAttribute("aria-invalid"), "true", invalid);
    assert.match(t.edit("status").textContent, /전체 웹 주소를 입력하세요/);
    assert.equal(t.doc.activeElement, address);
  }
  assert.equal(t.treeReads(), 1, "invalid addresses are caught before trying to update the bookmark");
  await t.field("url", "https://naru.test/unsaved");
  assert.equal(address.getAttribute("aria-invalid"), null);
  assert.equal((await t.edit("editor").fire("keydown", { key: "Escape", keyCode: 229 })).prevented, undefined);
  assert.equal(t.edit("editor").hidden, false);
  assert.equal((await t.edit("editor").fire("keydown", { key: "Escape" })).prevented, true);
  assert.equal(t.edit("editor").hidden, true);
  assert.equal(t.doc.activeElement, t.role("local-search-input"));
  await t.edit("edit").click();
  assert.equal(address.value, original);
  assert.equal(t.edit("save-url").disabled, true);
  assert.deepEqual(t.writes, []);
});

test("an old bookmark with credentials stays editable without displaying its stored credentials", async () => {
  const t = editableBookmarks();
  const legacyUrl = "https://legacy-user:legacy-secret@naru.test/original";
  t.bookmark.url = legacyUrl;
  await t.lookup("original");
  await t.edit("edit").click();
  const address = t.edit("url");
  assert.equal(address.value, "");
  assert.equal(t.edit("save-url").disabled, true);
  assert.match(t.edit("status").textContent, /로그인 정보가 없는 전체 웹 주소/);
  const credentialsVisible = () => D.all(t.ui.el, node =>
    [node.value, node.textContent, ...Object.values(node.attributes)].some(value => /legacy-user|legacy-secret/.test(value)));
  assert.deepEqual(credentialsVisible(), []);
  await address.fire("keydown", { key: "Enter" });
  assert.deepEqual(t.writes, []);
  await t.field("title", "새 이름");
  await t.edit("rename").click();
  await t.field("folder", "two");
  await t.edit("move").click();
  assert.deepEqual(t.bookmark, { id: "b", title: "새 이름", parentId: "two", url: legacyUrl });
  assert.equal(address.value, "");
  assert.equal(t.edit("save-url").disabled, true);
  assert.deepEqual(credentialsVisible(), []);
  const url = "https://naru.test/original";
  await t.field("url", url);
  await t.edit("save-url").click();
  assert.deepEqual(t.writes, [["update", "b", { title: "새 이름" }], ["move", "b", { parentId: "two" }], ["update", "b", { url }]]);
  assert.deepEqual(t.bookmark, { id: "b", title: "새 이름", parentId: "two", url });
  assert.equal(address.value, url);
  assert.equal(t.edit("save-url").disabled, true);
});

test("leaving the bookmark editor while it rechecks the tree cancels the pending write", async () => {
  const t = editableBookmarks();
  await t.lookup("original");
  await t.edit("edit").click();
  await t.field("url", "https://naru.test/new-address");
  let resume;
  t.chrome.bookmarks.getTree = () => new Promise(resolve => { resume = resolve; });
  const pending = t.edit("save-url").click();
  assert.equal(t.edit("save-url").disabled, true);
  await t.edit("close").click();
  resume([{ children: [t.personal] }]);
  await pending;
  assert.deepEqual(t.writes, []);
  assert.equal(t.edit("editor").hidden, true);
  assert.equal(t.role("local-search-input").value, "original");
});
