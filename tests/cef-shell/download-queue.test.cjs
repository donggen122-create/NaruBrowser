"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const dq = require("../../cef-host/extension/download-queue.js");

const flush = () => new Promise((resolve) => setImmediate(resolve));
const dl = (id, over = {}) => ({
  id, url: "https://example.com/f" + id + ".zip", filename: "C:\\Users\\x\\Downloads\\f" + id + ".zip",
  state: "in_progress", paused: false, canResume: false, bytesReceived: 10, totalBytes: 100, incognito: false,
  startTime: new Date(Date.UTC(2026, 10, 20, 9) - id).toISOString(), ...over,
});

// Entirely in-memory: no real download is ever created, read or touched.
function fakeChrome(items, opts = {}) {
  const calls = [];
  const listeners = { onCreated: new Set(), onChanged: new Set(), onErased: new Set(), onAdded: new Set(), onRemoved: new Set() };
  const api = (set) => ({ addListener: (f) => set.add(f), removeListener: (f) => set.delete(f) });
  const chrome = {
    calls, listeners, granted: opts.granted !== false,
    permissions: {
      contains: async () => chrome.granted,
      request: async () => { calls.push("request"); return opts.allow !== false; },
      onAdded: api(listeners.onAdded), onRemoved: api(listeners.onRemoved),
    },
    downloads: {
      search: async (q) => {
        calls.push(["search", q]);
        if (opts.searchFail) throw new Error("denied");
        let found = items.filter((x) => (q.id === undefined || x.id === q.id)
          && (q.state === undefined || x.state === q.state)
          && (q.state !== "interrupted" || !x.canResume)); // Chromium can omit resumable items under this filter.
        if (q.urlRegex) found = found.filter((x) => new RegExp(q.urlRegex).test(x.url));
        if (q.startedBefore) found = found.filter((x) => x.startTime < q.startedBefore);
        if (q.orderBy?.[0] === "-startTime") {
          found.sort((a, b) => Date.parse(b.startTime) - Date.parse(a.startTime) || a.id - b.id);
        }
        return found.slice(0, q.limit === undefined ? undefined : q.limit).map((x) => ({ ...x }));
      },
      pause: async (id) => { calls.push(["pause", id]); if (opts.opFail) throw new Error("no"); if (!opts.noEffect) items.find((x) => x.id === id).paused = true; },
      resume: async (id) => {
        calls.push(["resume", id]);
        const item = items.find((x) => x.id === id);
        if (opts.resumeFail) throw new Error("no");
        if (item.state === "interrupted") { if (!opts.noEffect) { item.state = "in_progress"; item.error = undefined; } return; }
        if (!opts.noEffect) item.paused = false;
      },
      cancel: async (id) => { calls.push(["cancel", id]); if (!opts.noEffect) Object.assign(items.find((x) => x.id === id), opts.racedCompletion ? {state: "complete"} : {state: "interrupted", error: "USER_CANCELED"}); },
      onCreated: api(listeners.onCreated), onChanged: api(listeners.onChanged), onErased: api(listeners.onErased),
    },
  };
  return chrome;
}

async function open(items, opts) {
  const chrome = fakeChrome(items, opts);
  const timers = [];
  const ctrl = dq.createController({ chrome, onRestartUrl: opts?.onRestartUrl, wait: async () => {}, setInterval: (fn) => { timers.push(fn); return timers.length; }, clearInterval: () => {} });
  ctrl.setVisible(true);
  await flush(); await flush();
  return { chrome, ctrl, timers };
}

const stopped = (id, over = {}) => dl(id, { state: "interrupted", canResume: true, error: "NETWORK_FAILED", ...over });
const searches = (chrome) => chrome.calls.filter((c) => c[0] === "search").map((c) => c[1]);

test("Save As uses existing downloads permission and passes only the trimmed URL and prompt to Chromium", async () => {
  const { chrome, ctrl } = await open([], { granted: false });
  const url = "https://example.com/archive.zip?token=private";
  const downloads = [];
  chrome.downloads.download = async (options) => { downloads.push(options); return 42; };
  await ctrl.saveAs(url);
  assert.deepEqual(downloads, []);
  assert.ok(!chrome.calls.includes("request"));
  chrome.granted = true;
  await ctrl.request();
  assert.deepEqual(downloads, []);
  await ctrl.saveAs("  " + url + "  ");
  assert.deepEqual(downloads, [{ url, saveAs: true }]);
  assert.equal(ctrl.state.saveAsNotice.text, "다운로드를 요청했습니다.");
  assert.ok(!JSON.stringify(ctrl.state).includes("private"));
});

test("Save As rejects invalid and credential-bearing addresses before invoking Chromium", async () => {
  const { chrome, ctrl } = await open([]);
  const attempted = [];
  chrome.downloads.download = (options) => { attempted.push(options); };
  for (const url of [
    "", "example.com/file", "file:///C:/example", "data:text/plain,example", "blob:https://example.com/token",
    "https:///path", "https://[broken", "https://example.com:65536/file", "https://user:password@example.com/file",
    "https://@example.com/file", "https://exa\tmple.com/file", "https://example.com\\file",
  ]) {
    await ctrl.saveAs(url);
    assert.equal(ctrl.state.saveAsNotice.invalid, true, url);
  }
  assert.deepEqual(attempted, []);
  ctrl.editSaveAsUrl();
  assert.equal(ctrl.state.saveAsNotice, null);
});

test("Save As handles native rejection without exposing details or retrying", async () => {
  const { chrome, ctrl } = await open([]);
  let requests = 0;
  chrome.downloads.download = async () => {
    requests += 1;
    throw new Error("USER_CANCELED https://example.com/file?private");
  };
  await ctrl.saveAs("https://example.com/file?private");
  assert.equal(requests, 1);
  assert.equal(ctrl.state.savingAs, false);
  assert.equal(ctrl.state.saveAsNotice.error, false);
  assert.match(ctrl.state.saveAsNotice.text, /취소되었거나/);
  assert.doesNotMatch(ctrl.state.saveAsNotice.text, /private|USER_CANCELED/);
});

test("Save As keeps one request in flight and suppresses results after a draft edit or lifecycle change", async () => {
  for (const change of ["edit", "visibility", "permission", "dispose"]) {
    const { chrome, ctrl } = await open([]);
    let finish;
    let requests = 0;
    chrome.downloads.download = () => {
      requests += 1;
      return new Promise((resolve) => { finish = resolve; });
    };
    const first = ctrl.saveAs("https://example.com/first");
    assert.equal(ctrl.state.savingAs, true);
    if (change === "edit") ctrl.editSaveAsUrl();
    if (change === "visibility") {
      ctrl.setVisible(false);
      ctrl.setVisible(true);
      await flush();
    }
    if (change === "permission") {
      chrome.granted = false;
      for (const fire of chrome.listeners.onRemoved) fire({ permissions: ["downloads"] });
      await flush();
      assert.equal(ctrl.state.permission, "missing");
    }
    if (change === "dispose") ctrl.dispose();
    await ctrl.saveAs("https://example.com/second");
    finish(42);
    await first;
    assert.equal(requests, 1, change);
    assert.equal(ctrl.state.savingAs, false, change);
    assert.equal(ctrl.state.saveAsNotice, null, change);
  }
});

test("shows the filename leaf, sizes and paused state in native order, skipping incognito", async () => {
  const { ctrl } = await open([dl(3, { paused: true, canResume: true }), dl(1, { totalBytes: -1 }), dl(2, { incognito: true })]);
  assert.deepEqual(ctrl.state.items.map((x) => x.id), [3, 1]);
  assert.equal(ctrl.state.items[0].name, "f3.zip");
  assert.equal(ctrl.state.items[0].paused, true);
  assert.equal(ctrl.state.items[1].total, null);
  assert.match(dq.progressText(ctrl.state.items[1]), /크기 알 수 없음/);
  assert.equal(dq.progressText(ctrl.state.items[0]), "10 B / 100 B");
});

test("permission is only requested from request(), and listeners exist only while visible and granted", async () => {
  const { chrome, ctrl } = await open([dl(1)], { granted: false });
  assert.equal(ctrl.state.permission, "missing");
  assert.ok(!chrome.calls.includes("request"));
  assert.equal(chrome.listeners.onChanged.size, 0);
  assert.ok(!chrome.calls.some((c) => Array.isArray(c) && c[0] === "search"));
  chrome.granted = true;
  await ctrl.request();
  assert.equal(ctrl.state.permission, "granted");
  assert.equal(chrome.listeners.onChanged.size, 1);
  ctrl.setVisible(false);
  assert.equal(chrome.listeners.onChanged.size, 0);
  assert.equal(chrome.listeners.onRemoved.size, 0);
});

test("revoked permission removes listeners and clears the list", async () => {
  const { chrome, ctrl } = await open([dl(1)]);
  assert.equal(ctrl.state.items.length, 1);
  chrome.granted = false;
  for (const f of chrome.listeners.onRemoved) f({ permissions: ["downloads"] });
  await flush(); await flush();
  assert.equal(ctrl.state.permission, "missing");
  assert.equal(ctrl.state.items.length, 0);
  assert.equal(chrome.listeners.onCreated.size + chrome.listeners.onChanged.size + chrome.listeners.onErased.size, 0);
});

test("cancel needs the inline confirmation, applies once and reports the real outcome", async () => {
  const { chrome, ctrl } = await open([dl(1), dl(2)]);
  await ctrl.confirmCancel(1);
  assert.ok(!chrome.calls.some((c) => c[0] === "cancel"));
  ctrl.askCancel(1);
  assert.equal(ctrl.state.confirm.name, "f1.zip");
  const first = ctrl.confirmCancel(1), second = ctrl.confirmCancel(1);
  await Promise.all([first, second]);
  assert.equal(chrome.calls.filter((c) => c[0] === "cancel").length, 1);
  assert.deepEqual(ctrl.state.items.map((x) => x.id), [2]);
  assert.equal(ctrl.state.notice.error, false);
});

test("a download finishing during cancellation is not shown as cancelled", async () => {
  const { ctrl } = await open([dl(1)], { racedCompletion: true });
  ctrl.askCancel(1);
  await ctrl.confirmCancel(1);
  assert.equal(ctrl.state.notice.error, true);
});

test("pause that the native side did not honour is not reported as success; failures are shown", async () => {
  const quiet = await open([dl(1)], { noEffect: true });
  await quiet.ctrl.pause(1);
  assert.equal(quiet.ctrl.state.notice.error, true);
  const broken = await open([dl(1)], { opFail: true });
  await broken.ctrl.pause(1);
  assert.match(broken.ctrl.state.notice.text, /못했습니다/);
  assert.equal(broken.ctrl.state.notice.error, true);
});

test("operations recheck native state: finished item, resume of a running item, and a stale list answer", async () => {
  const items = [dl(1), dl(2)];
  const { chrome, ctrl } = await open(items);
  items[0].state = "complete"; // finished after the list was drawn
  await ctrl.pause(1);
  assert.ok(!chrome.calls.some((c) => c[0] === "pause"));
  await ctrl.resume(2); // not paused: nothing to resume
  assert.ok(!chrome.calls.some((c) => c[0] === "resume"));

  // an older search answer that lands after a newer one must not overwrite it
  let release;
  const slow = new Promise((r) => { release = r; });
  const original = chrome.downloads.search;
  chrome.downloads.search = async (q) => { if (chrome.slowOnce) { chrome.slowOnce = false; await slow; } return original(q); };
  chrome.slowOnce = true;
  const older = ctrl.refresh();
  items[1].paused = true;
  const newer = ctrl.refresh();
  await newer;
  release();
  assert.equal(await older, false);
  assert.equal(ctrl.state.items.find((x) => x.id === 2).paused, true);
});

test("only resumable, non-cancelled, web, non-incognito interruptions are listed, with a bounded query and no URL exposed", async () => {
  const { chrome, ctrl } = await open([
    stopped(1), stopped(2, { canResume: false }), stopped(3, { error: "USER_CANCELED" }),
    stopped(4, { url: "file:///C:/x.zip" }), stopped(5, { incognito: true }), stopped(6, { finalUrl: "ftp://h/x" }), dl(7),
  ]);
  assert.deepEqual(ctrl.state.interrupted.map((x) => x.id), [1]);
  assert.deepEqual(ctrl.state.items.map((x) => x.id), [7]);
  assert.ok(!JSON.stringify(ctrl.state).includes("example.com"));
  const history = searches(chrome).filter((q) => q.urlRegex);
  assert.equal(history[0].state, undefined);
  assert.equal(history.length, 1);
  assert.deepEqual(history[0].orderBy, ["-startTime"]);
  assert.equal(history[0].limit, 50);
  assert.equal(dq.isResumable(ctrl.state.interrupted[0]), true);
});

test("fresh restart selects the original address only after opt-in and a fresh safe lookup", async () => {
  const url = "https://example.com/download?signature=fresh";
  const record = (id, over) => stopped(id, { canResume: false, error: "USER_CANCELED", ...over });
  const items = [record(1, { url, danger: "safe", finalUrl: "https://cdn.example.com/data" }), stopped(2),
    record(3, { danger: "dangerous" }), record(4, { error: "FILE_BLOCKED" }), record(5, { incognito: true }),
    record(6, { url: "https://alice@example.com/file" }), record(7, { finalUrl: "file:///a" }),
    record(8, { state: "complete" }), record(9, { error: "SERVER_CERT_PROBLEM" })];
  const prepared = [];
  const { ctrl, chrome } = await open(items, { onRestartUrl: (value) => prepared.push(value) });
  await ctrl.prepareRestart(1);
  assert.deepEqual(prepared, []);
  const previous = searches(chrome).length;
  ctrl.setIncludeRestartable(true);
  assert.deepEqual(ctrl.state.interrupted.map(x => x.id), [1, 2]);
  assert.equal(searches(chrome).length, previous);
  await ctrl.prepareRestart(1);
  assert.deepEqual(prepared, [url]);
  assert.deepEqual(searches(chrome).at(-1), { id: 1 });
  assert.doesNotMatch(JSON.stringify(ctrl.state), /signature|example\.com|Downloads/);
  items[0].danger = "dangerous";
  await ctrl.prepareRestart(1);
  assert.deepEqual(prepared, [url]);
  assert.deepEqual(ctrl.state.interrupted.map(x => x.id), [2]);
  assert.ok(!chrome.calls.some(c => c[0] === "resume"));
});

test("a late restart lookup preserves edits, permission changes, and newer download events", async () => {
  for (const change of ["edit", "hidden", "revoked", "erased", "toggled"]) {
    const prepared = [];
    const { ctrl, chrome } = await open([stopped(1, { canResume: false })], { onRestartUrl: url => prepared.push(url) });
    ctrl.setIncludeRestartable(true);
    const search = chrome.downloads.search;
    let release;
    chrome.downloads.search = q => q.id ? new Promise(resolve => { release = () => resolve(search(q)); }) : search(q);
    const reading = ctrl.prepareRestart(1);
    if (change === "edit") ctrl.editSaveAsUrl();
    if (change === "hidden") ctrl.setVisible(false);
    if (change === "revoked") for (const notify of chrome.listeners.onRemoved) notify({ permissions: ["downloads"] });
    if (change === "erased") for (const notify of chrome.listeners.onErased) notify(1);
    if (change === "toggled") { ctrl.setIncludeRestartable(false); ctrl.setIncludeRestartable(true); }
    release();
    await reading;
    assert.deepEqual(prepared, [], change);
  }
});

test("a full history page is labelled as capped; progress updates and polling never re-read interrupted history", async () => {
  const many = Array.from({ length: 60 }, (_, i) => stopped(100 + i));
  const { chrome, ctrl, timers } = await open([dl(1), ...many]);
  assert.equal(ctrl.state.interrupted.length, 49); // the active web transfer is also in the most recent 50
  assert.equal(ctrl.state.historyCapped, true);
  const before = searches(chrome).filter((q) => q.urlRegex).length;
  timers.forEach((fn) => fn());
  for (const f of chrome.listeners.onChanged) f({ id: 1, bytesReceived: { current: 50 } });
  for (const f of chrome.listeners.onChanged) f({ id: 1, state: { current: "complete" } });
  await flush(); await flush();
  assert.equal(searches(chrome).filter((q) => q.urlRegex).length, before);
});

test("previous history reaches older interruptions across empty results and oversized timestamp ties", async () => {
  const time = "2026-11-20T08:00:00.124Z";
  const recent = Array.from({ length: 50 }, (_, i) => dl(i + 1, { state: "complete" }));
  const tied = Array.from({ length: 104 }, (_, i) => dl(i + 51, { state: "complete", startTime: time }));
  tied.splice(100, 4,
    stopped(151, { startTime: time, incognito: true }),
    stopped(152, { startTime: time, finalUrl: "ftp://example.com/private" }),
    stopped(153, { startTime: time, error: "USER_CANCELED" }),
    stopped(154, { startTime: time, canResume: false }),
  );
  const oldest = stopped(155, { startTime: "2026-11-20T08:00:00.123Z" });
  const nearOldest = stopped(156, { startTime: "2026-11-20T08:00:00.124Z" });
  const { chrome, ctrl } = await open([...recent, ...tied, oldest, nearOldest, { ...nearOldest }]);
  const history = () => searches(chrome).filter((q) => q.urlRegex);
  assert.deepEqual(ctrl.state.interrupted, []);
  assert.equal(ctrl.state.historyCapped, true);
  assert.equal(history().length, 1);
  for (let i = 0; i < 2; i += 1) {
    await ctrl.moreHistory();
    assert.equal(history().length, i + 2);
    assert.deepEqual(ctrl.state.interrupted, []);
    assert.equal(ctrl.state.historyCapped, true);
  }
  await ctrl.moreHistory();
  assert.deepEqual(ctrl.state.interrupted.map((item) => item.id), [156, 155]);
  assert.equal(ctrl.state.historyCapped, false);
  assert.equal(history().length, 4);
  assert.ok(history().every((q) => q.state === undefined));
  assert.equal(history()[0].limit, 50);
  assert.ok(history().slice(1).every((q) => q.startedBefore));
  await ctrl.resumeStopped(155);
  assert.ok(chrome.calls.some((call) => call[0] === "resume" && call[1] === 155));
  assert.deepEqual(ctrl.state.interrupted.map((item) => item.id), [156]);
});

test("event refresh preserves older rows and removes erasures even if a page snapshot is pending", async () => {
  const recent = Array.from({ length: 50 }, (_, i) => dl(i + 1, { state: "complete" }));
  const items = [...recent, ...Array.from({ length: 51 }, (_, i) => stopped(i + 51))];
  const { chrome, ctrl } = await open(items);
  await ctrl.moreHistory();
  assert.equal(ctrl.state.historyCapped, true);
  assert.equal(ctrl.state.interrupted.length, 50);
  const search = chrome.downloads.search;
  let complete;
  chrome.downloads.search = (q) => q.startedBefore
    ? new Promise((resolve) => { complete = resolve; })
    : search(q);
  const more = ctrl.moreHistory();
  await ctrl.moreHistory();
  assert.equal(ctrl.state.historyLoadingMore, true);

  Object.assign(items[1], { state: "interrupted", canResume: true, error: "NETWORK_TIMEOUT" });
  for (const fire of chrome.listeners.onChanged) fire({ id: 2, state: { current: "interrupted" } });
  const oldErased = items.pop();
  for (const fire of chrome.listeners.onErased) fire(oldErased.id);
  const noLongerResumable = items[99];
  noLongerResumable.canResume = false;
  for (const fire of chrome.listeners.onChanged) fire({ id: noLongerResumable.id, canResume: { current: false } });
  await flush();
  complete([{ ...oldErased }, { ...noLongerResumable, canResume: true }]);
  await more;
  assert.deepEqual(ctrl.state.interrupted.map((item) => item.id), [2, ...Array.from({ length: 49 }, (_, i) => i + 51)]);
  assert.equal(ctrl.state.historyCapped, false);
});

test("a page opened during an exact event check waits for that check to expose the resume action", async () => {
  const items = Array.from({ length: 51 }, (_, i) => stopped(i + 1));
  const { chrome, ctrl } = await open(items);
  const search = chrome.downloads.search;
  let verify;
  chrome.downloads.search = (q) => q.id === 51
    ? new Promise((resolve) => { verify = resolve; })
    : search(q);
  for (const fire of chrome.listeners.onChanged) fire({ id: 51, canResume: { current: true } });
  await ctrl.moreHistory();
  assert.ok(!ctrl.state.interrupted.some((item) => item.id === 51));
  verify([items[50]]);
  await flush();
  assert.ok(ctrl.state.interrupted.some((item) => item.id === 51));
});

test("older page failures preserve visible rows and retry without advancing the cursor", async () => {
  const items = Array.from({ length: 51 }, (_, i) => stopped(i + 1));
  const { chrome, ctrl } = await open(items);
  const search = chrome.downloads.search;
  let fail = true;
  const attempted = [];
  chrome.downloads.search = (q) => {
    if (q.startedBefore) {
      attempted.push(q);
      if (fail) return Promise.reject(new Error("private path"));
    }
    return search(q);
  };
  await ctrl.moreHistory();
  assert.equal(ctrl.state.historyMoreFailed, true);
  assert.equal(ctrl.state.historyCapped, true);
  assert.equal(ctrl.state.interrupted.length, 50);
  fail = false;
  await ctrl.moreHistory();
  assert.deepEqual(attempted[0], attempted[1]);
  assert.equal(ctrl.state.historyMoreFailed, false);
  assert.equal(ctrl.state.interrupted.length, 51);
});

test("page hiding and permission revocation discard older results and reset the cursor", async () => {
  for (const action of ["hide", "revoke"]) {
    const items = Array.from({ length: 51 }, (_, i) => stopped(i + 1));
    const { chrome, ctrl } = await open(items);
    const search = chrome.downloads.search;
    let complete;
    chrome.downloads.search = (q) => q.startedBefore
      ? new Promise((resolve) => { complete = resolve; })
      : search(q);
    const oldRead = ctrl.moreHistory();
    if (action === "hide") ctrl.setVisible(false);
    else {
      chrome.granted = false;
      for (const fire of chrome.listeners.onRemoved) fire({ permissions: ["downloads"] });
    }
    assert.deepEqual(ctrl.state.interrupted, []);
    assert.equal(ctrl.state.historyCapped, false);
    assert.equal(ctrl.state.historyLoadingMore, false);
    if (action === "hide") ctrl.setVisible(true);
    else {
      chrome.granted = true;
      for (const fire of chrome.listeners.onAdded) fire({ permissions: ["downloads"] });
    }
    await flush();
    complete([items[50]]);
    await oldRead;
    assert.equal(ctrl.state.interrupted.length, 50);
    assert.ok(!ctrl.state.interrupted.some((item) => item.id === 51));
    assert.equal(ctrl.state.historyCapped, true);
  }
});

test("a new interruption and an erasure update the stopped list without a manual reload", async () => {
  const items = [dl(1), stopped(2)];
  const { chrome, ctrl } = await open(items);
  items[0].state = "interrupted"; items[0].canResume = true; items[0].error = "NETWORK_TIMEOUT";
  for (const f of chrome.listeners.onChanged) f({ id: 1, state: { current: "interrupted" } });
  await flush(); await flush();
  assert.deepEqual(ctrl.state.interrupted.map((x) => x.id), [1, 2]);
  assert.match(ctrl.state.interrupted[0].error, /NETWORK/);
  items.splice(items.findIndex((x) => x.id === 2), 1);
  for (const f of chrome.listeners.onErased) f(2);
  assert.deepEqual(ctrl.state.interrupted.map((x) => x.id), [1]);
  await flush(); await flush();
});

test("manual resume of an interrupted item reports success only after native state shows it running", async () => {
  const items = [stopped(1)];
  const { chrome, ctrl } = await open(items);
  assert.ok(!chrome.calls.some((c) => c[0] === "resume")); // never automatic
  await ctrl.resumeStopped(1);
  assert.equal(chrome.calls.filter((c) => c[0] === "resume").length, 1);
  assert.equal(ctrl.state.notice.error, false);
  assert.equal(items[0].state, "in_progress");
  assert.deepEqual(ctrl.state.interrupted, []);
  assert.deepEqual(ctrl.state.items.map((x) => x.id), [1]);
});

test("resume that does not take effect or throws is not reported as success", async () => {
  const quiet = await open([stopped(1)], { noEffect: true });
  await quiet.ctrl.resumeStopped(1);
  assert.equal(quiet.ctrl.state.notice.error, true);
  assert.match(quiet.ctrl.state.notice.text, /확인하지 못했습니다/);
  const broken = await open([stopped(1)], { resumeFail: true });
  await broken.ctrl.resumeStopped(1);
  assert.equal(broken.ctrl.state.notice.error, true);
  assert.match(broken.ctrl.state.notice.text, /못했습니다/);
});

test("resume refuses when the item changed type or state, was erased or renamed since it was listed", async () => {
  for (const [change, expected] of [
    [(x) => { x.error = "USER_CANCELED"; }, /이어받을 수 있는 상태가 아니어서/],
    [(x) => { x.canResume = false; }, /이어받을 수 있는 상태가 아니어서/],
    [(x) => { x.url = "file:///C:/x.zip"; }, /이어받을 수 있는 상태가 아니어서/],
    [(x) => { x.incognito = true; }, /끝났거나 사라져서/],
    [(x) => { x.state = "complete"; }, /이어받을 수 있는 상태가 아니어서/],
    [(x) => { x.filename = "C:\\Users\\x\\Downloads\\other.zip"; }, /이름이 바뀌어/],
  ]) {
    const items = [stopped(1)];
    const { chrome, ctrl } = await open(items);
    change(items[0]);
    await ctrl.resumeStopped(1);
    assert.ok(!chrome.calls.some((c) => c[0] === "resume"));
    assert.equal(ctrl.state.notice.error, true);
    assert.match(ctrl.state.notice.text, expected);
  }
  const items = [stopped(1)];
  const { chrome, ctrl } = await open(items);
  items.length = 0;
  await ctrl.resumeStopped(1);
  assert.ok(!chrome.calls.some((c) => c[0] === "resume"));
  assert.match(ctrl.state.notice.text, /끝났거나 사라져서/);
  assert.deepEqual(ctrl.state.interrupted, []);
});

test("a second click while a resume is in flight does nothing", async () => {
  const { chrome, ctrl } = await open([stopped(1)]);
  await Promise.all([ctrl.resumeStopped(1), ctrl.resumeStopped(1)]);
  assert.equal(chrome.calls.filter((c) => c[0] === "resume").length, 1);
});

test("history refresh failure is shown and preserves the previously checked rows", async () => {
  const { chrome, ctrl } = await open([dl(1), stopped(2)]);
  const original = chrome.downloads.search;
  chrome.downloads.search = async (q) => { if (q.urlRegex) throw new Error("no"); return original(q); };
  await ctrl.refresh({ history: true });
  assert.equal(ctrl.state.historyFailed, true);
  assert.deepEqual(ctrl.state.interrupted.map((x) => x.id), [2]);
  assert.deepEqual(ctrl.state.items.map((x) => x.id), [1]);
});

test("list read failure is shown, not an empty success", async () => {
  const { ctrl } = await open([dl(1)], { searchFail: true });
  assert.equal(ctrl.state.notice.error, true);
  assert.equal(ctrl.state.items.length, 0);
});
