// Saved tab groups: the user explicitly picks one live group of the current normal window and saves a
// local, named snapshot of its http(s) tab URLs (chrome.storage.local, nothing else). Opening a snapshot
// creates NEW tabs in a NEW native group of the current normal window; existing tabs are never moved,
// closed or navigated. No network of our own (only the tabs the user explicitly opens), no telemetry.
// Each snapshot has its own storage key. Editing and removing an existing key recheck the reviewed snapshot.
/** @param {any} root */
(function (root) {
  "use strict";

  const r = /** @type {any} */ (root);

  const PREFIX = "naru.savedTabGroups.v1.";
  const MUTATION_LOCK = "naru.savedTabGroups.mutation.v1";
  const MAX_NAME = 80;
  const MAX_URL = 8192;
  const COLORS = ["grey", "blue", "red", "yellow", "green", "pink", "purple", "cyan", "orange"];
  const COLOR_NAMES = ["회색", "파랑", "빨강", "노랑", "초록", "분홍", "보라", "청록", "주황"];
  const ID_RE = /^[a-z0-9-]{8,64}$/;

  const fn = (o, n) => !!o && typeof o[n] === "function";
  const supported = (c) => !!(c && c.storage && c.storage.local && fn(c.storage.local, "get") && fn(c.storage.local, "set") &&
    fn(c.storage.local, "remove") && fn(c.tabs, "query") && fn(c.tabs, "create") && fn(c.tabs, "group") &&
    fn(c.tabGroups, "query") && fn(c.tabGroups, "get") && fn(c.tabGroups, "update") && fn(c.windows, "getCurrent"));

  // http(s) only, no credentials in the URL, bounded length. Returns the normalized href or null.
  function safeUrl(raw) {
    if (typeof raw !== "string" || !raw || raw.length > MAX_URL) return null;
    let u;
    try { u = new URL(raw); } catch (_) { return null; }
    if (u.protocol !== "http:" && u.protocol !== "https:") return null;
    if (u.username || u.password || !u.hostname) return null;
    return u.href.length > MAX_URL ? null : u.href;
  }

  function newId() {
    const c = r.crypto;
    if (c && typeof c.randomUUID === "function") return c.randomUUID();
    const b = new Uint8Array(16);
    if (c && typeof c.getRandomValues === "function") c.getRandomValues(b);
    else for (let i = 0; i < b.length; i++) b[i] = Math.floor(Math.random() * 256);
    return Array.from(b, (x) => x.toString(16).padStart(2, "0")).join("") + "-" + Date.now().toString(36);
  }

  // Strict validation of stored data: anything off makes the entry "invalid" (never opened, only deletable).
  function validEntry(key, e) {
    if (typeof key !== "string" || !key.startsWith(PREFIX) || !e || typeof e !== "object" || Array.isArray(e)) return null;
    if (e.v !== 1 || typeof e.id !== "string" || !ID_RE.test(e.id) || key !== PREFIX + e.id) return null;
    if (typeof e.name !== "string" || !e.name.trim() || e.name.length > MAX_NAME) return null;
    if (typeof e.title !== "string" || !COLORS.includes(e.color)) return null;
    if (!Number.isFinite(e.savedAt) || !Array.isArray(e.tabs) || !e.tabs.length) return null;
    const tabs = [];
    for (const t of e.tabs) {
      const url = t && typeof t === "object" ? safeUrl(t.url) : null;
      if (!url || url !== t.url) return null;
      tabs.push({ url });
    }
    return { key, id: e.id, name: e.name, title: e.title, color: e.color, savedAt: e.savedAt, tabs };
  }

  async function currentWindow(chrome) {
    let w;
    try { w = await chrome.windows.getCurrent(); } catch (_) { return null; }
    const ok = w && Number.isInteger(w.id) && !w.incognito && (w.type === undefined || w.type === "normal");
    return ok ? w : null;
  }

  // Live groups of the current normal window (tab ids/counts only; no URLs are kept before an explicit save).
  async function listLive(chrome) {
    if (!supported(chrome)) return { ok: false, reason: "unsupported" };
    const win = await currentWindow(chrome);
    if (!win) return { ok: false, reason: "window" };
    let tabs, groups;
    try {
      tabs = await chrome.tabs.query({ windowId: win.id });
      groups = await chrome.tabGroups.query({ windowId: win.id });
    } catch (_) { return { ok: false, reason: "query" }; }
    const out = [];
    for (const g of groups || []) {
      if (!g || !Number.isInteger(g.id) || g.id < 0) continue;
      const mine = (tabs || []).filter((t) => t && t.groupId === g.id && t.windowId === win.id && !t.incognito)
        .sort((a, b) => (a.index || 0) - (b.index || 0));
      if (!mine.length) continue;
      out.push({
        groupId: g.id, title: typeof g.title === "string" ? g.title : "", color: COLORS.includes(g.color) ? g.color : "grey",
        tabIds: mine.map((t) => t.id), total: mine.length, savable: mine.filter((t) => safeUrl(t.url)).length,
      });
    }
    return { ok: true, windowId: win.id, groups: out };
  }

  // Save the chosen group. expectedTabIds are the tabs the user saw; a different set means "changed".
  async function save(chrome, { groupId, expectedTabIds, name }) {
    if (!supported(chrome)) return { ok: false, reason: "unsupported" };
    const clean = typeof name === "string" ? name.trim() : "";
    if (!clean) return { ok: false, reason: "name-empty" };
    if (clean.length > MAX_NAME) return { ok: false, reason: "name-long" };
    if (!Number.isInteger(groupId) || groupId < 0) return { ok: false, reason: "group" };
    const win = await currentWindow(chrome);
    if (!win) return { ok: false, reason: "window" };
    let group, tabs;
    try {
      group = await chrome.tabGroups.get(groupId);
      tabs = await chrome.tabs.query({ windowId: win.id });
    } catch (_) { return { ok: false, reason: "gone" }; }
    if (!group || group.windowId !== win.id) return { ok: false, reason: "gone" };
    const mine = (tabs || []).filter((t) => t && t.groupId === groupId && t.windowId === win.id && !t.incognito)
      .sort((a, b) => (a.index || 0) - (b.index || 0));
    if (Array.isArray(expectedTabIds) && (mine.length !== expectedTabIds.length || mine.some((t, i) => t.id !== expectedTabIds[i]))) {
      return { ok: false, reason: "changed" };
    }
    const urls = [];
    for (const t of mine) { const u = safeUrl(t.url); if (u) urls.push(u); }
    if (!urls.length) return { ok: false, reason: "empty" };
    const id = newId();
    const entry = {
      v: 1, id, name: clean, title: typeof group.title === "string" ? group.title : "",
      color: COLORS.includes(group.color) ? group.color : "grey", savedAt: Date.now(), tabs: urls.map((url) => ({ url })),
    };
    try { await chrome.storage.local.set({ [PREFIX + id]: entry }); } catch (_) { return { ok: false, reason: "storage" }; }
    return { ok: true, key: PREFIX + id, saved: urls.length, excluded: mine.length - urls.length };
  }

  // ---- Transfer helpers (used by group-sync.js on the cloud-sync page; storage only, never tabs) ----
  const WIRE_KIND = "naru_saved_tab_group_v1";
  const MAX_TITLE = 200;
  const MAX_TABS = 100;
  const MAX_WIRE_BYTES = 40000; // below the device service's 48 KiB value cap (bounded_value)
  const storageSupported = (c) => !!(c && c.storage && c.storage.local && fn(c.storage.local, "get") &&
    fn(c.storage.local, "set") && fn(c.storage.local, "remove"));
  const bytesOf = (text) => new TextEncoder().encode(text).length;

  // Strict check of a transfer value (local or from a server). Returns a normalized copy or null.
  // Exact keys only, order of tabs kept, every URL already in normalized safe form.
  function wireValueOf(raw) {
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
    const keys = Object.keys(raw).sort().join(",");
    if (keys !== "color,kind,name,tabs,title" || raw.kind !== WIRE_KIND) return null;
    if (typeof raw.name !== "string" || !raw.name.trim() || raw.name.trim() !== raw.name || raw.name.length > MAX_NAME) return null;
    if (typeof raw.title !== "string" || raw.title.length > MAX_TITLE || !COLORS.includes(raw.color)) return null;
    if (!Array.isArray(raw.tabs) || !raw.tabs.length || raw.tabs.length > MAX_TABS) return null;
    const tabs = [];
    for (const t of raw.tabs) {
      if (!t || typeof t !== "object" || Array.isArray(t) || Object.keys(t).join(",") !== "url") return null;
      const url = safeUrl(t.url);
      if (!url || url !== t.url) return null;
      tabs.push({ url });
    }
    const value = { kind: WIRE_KIND, name: raw.name, title: raw.title, color: raw.color, tabs };
    return bytesOf(JSON.stringify(value)) > MAX_WIRE_BYTES ? null : value;
  }

  // Why a stored entry cannot be sent (null when it can be).
  function wireProblem(entry) {
    if (entry.title.length > MAX_TITLE) return "title";
    if (entry.tabs.length > MAX_TABS) return "tabs";
    return wireValueOf(wireFrom(entry)) ? null : "size";
  }
  const wireFrom = (e) => ({ kind: WIRE_KIND, name: e.name.trim(), title: e.title, color: e.color, tabs: e.tabs.map((t) => ({ url: t.url })) });
  // The transfer value of a validated stored entry, or null when it exceeds a transfer bound.
  const wireOf = (entry) => wireValueOf(wireFrom(entry));
  // Content identity: same name, group title, color and ordered URLs.
  const contentKey = (v) => JSON.stringify([v.name, v.title, v.color, v.tabs.map((t) => t.url)]);

  function revisedTabs(previous, incoming) {
    const retained = new Map();
    // Match repeated URLs in their original order using one stack per URL.
    for (let i = previous.length - 1; i >= 0; i -= 1) {
      const tab = previous[i];
      if (!retained.has(tab.url)) retained.set(tab.url, []);
      retained.get(tab.url).push(tab);
    }
    return incoming.map((tab) => retained.get(tab.url)?.pop() ?? tab);
  }

  async function listStored(chrome) {
    if (!storageSupported(chrome)) return { ok: false, reason: "unsupported" };
    return readStored(chrome);
  }

  // Saves a received value as a NEW local group (never overwrites, never opens tabs). Duplicate by content:
  // returns { ok: false, reason: "duplicate" } and writes nothing.
  async function saveImported(chrome, raw, stillCurrent = () => true) {
    if (!storageSupported(chrome)) return { ok: false, reason: "unsupported" };
    const value = wireValueOf(raw);
    if (!value) return { ok: false, reason: "invalid" };
    const stored = await readStored(chrome);
    if (!stored.ok) return stored;
    const wanted = contentKey(value);
    if (stored.entries && stored.entries.some((e) => contentKey(e) === wanted)) return { ok: false, reason: "duplicate" };
    let id = null;
    const subtle = r.crypto && r.crypto.subtle;
    if (subtle && typeof subtle.digest === "function") {
      try {
        const sum = new Uint8Array(await subtle.digest("SHA-256", new TextEncoder().encode(wanted)));
        id = "sync-" + Array.from(sum.slice(0, 16), (x) => x.toString(16).padStart(2, "0")).join("");
      } catch (_) { id = null; }
    }
    if (!id) id = newId();
    // A content-derived key makes two pages saving the same group at once land on one key.
    try {
      if ((await chrome.storage.local.get(PREFIX + id))?.[PREFIX + id] !== undefined) return { ok: false, reason: "duplicate" };
    } catch (_) { return { ok: false, reason: "storage" }; }
    const entry = { v: 1, id, name: value.name, title: value.title, color: value.color, savedAt: Date.now(), tabs: value.tabs };
    if (!validEntry(PREFIX + id, entry)) return { ok: false, reason: "invalid" };
    if (!stillCurrent()) return { ok: false, reason: "stale" };
    try { await chrome.storage.local.set({ [PREFIX + id]: entry }); } catch (_) { return { ok: false, reason: "storage" }; }
    return { ok: true, key: PREFIX + id, saved: value.tabs.length };
  }

  async function list(chrome) {
    if (!supported(chrome)) return { ok: false, reason: "unsupported" };
    return readStored(chrome);
  }

  async function readStored(chrome, reviews) {
    let all;
    try {
      const storage = chrome.storage.local;
      const keys = typeof storage.getKeys === "function" ? (await storage.getKeys()).filter(key => key.startsWith(PREFIX)) : null;
      all = await storage.get(keys);
    } catch (_) { return { ok: false, reason: "storage" }; }
    const entries = [], invalid = [];
    if (all && typeof all === "object") {
      for (const key of Object.keys(all)) {
        if (!key.startsWith(PREFIX)) continue;
        if (reviews) reviews.set(key, reviewOf(all[key]));
        const e = validEntry(key, all[key]);
        if (e) entries.push(e); else invalid.push(key);
      }
    }
    entries.sort((a, b) => b.savedAt - a.savedAt || (a.key < b.key ? -1 : 1));
    return { ok: true, entries, invalid };
  }

  // Compare storage values by contents, including unknown metadata and invalid snapshots.
  const reviewOf = (value) => JSON.stringify(value, (_key, part) =>
    part && typeof part === "object" && !Array.isArray(part)
      ? Object.fromEntries(Object.keys(part).sort().map((key) => [key, part[key]])) : part);

  async function mutate(chrome, key, review, action, locks) {
    if (!supported(chrome)) return { ok: false, reason: "unsupported" };
    if (typeof key !== "string" || !key.startsWith(PREFIX)) return { ok: false, reason: "key" };
    const work = async () => {
      const area = chrome.storage.local;
      let current;
      if (review !== undefined) {
        current = (await area.get(key))?.[key];
        if (current === undefined) return { ok: false, reason: "missing" };
        if (review !== reviewOf(current)) return { ok: false, reason: "saved-changed" };
      }
      return action(area, current);
    };
    try {
      if (fn(locks, "request")) return await locks.request(MUTATION_LOCK, work);
      if (r.document) return { ok: false, reason: "lock" };
      return await work();
    } catch (_) { return { ok: false, reason: "storage" }; }
  }

  async function edit(chrome, key, review, patch, locks = r.navigator?.locks) {
    if (typeof review !== "string" || !patch || typeof patch !== "object") return { ok: false, reason: "saved-changed" };
    const fields = {};
    if (Object.hasOwn(patch, "name")) {
      const name = typeof patch.name === "string" ? patch.name.trim() : "";
      if (!name) return { ok: false, reason: "name-empty" };
      if (name.length > MAX_NAME) return { ok: false, reason: "name-long" };
      fields.name = name;
    }
    if (Object.hasOwn(patch, "title")) {
      if (typeof patch.title !== "string") return { ok: false, reason: "invalid" };
      fields.title = patch.title;
    }
    if (Object.hasOwn(patch, "color")) {
      if (!COLORS.includes(patch.color)) return { ok: false, reason: "invalid" };
      fields.color = patch.color;
    }
    const tabs = [];
    if (Object.hasOwn(patch, "urls")) {
      if (typeof patch.urls !== "string") return { ok: false, reason: "empty" };
      const lines = patch.urls.split(/\r\n?|\n/);
      for (const [index, line] of lines.entries()) {
        const text = line.trim();
        if (!text) continue;
        const url = safeUrl(text);
        if (!url) return { ok: false, reason: "url", line: index + 1 };
        tabs.push({ url });
      }
      if (!tabs.length) return { ok: false, reason: "empty" };
    }
    return mutate(chrome, key, review, async (area, current) => {
      const entry = validEntry(key, current);
      if (!entry) return { ok: false, reason: "invalid" };
      const next = { ...current, ...fields };
      if (tabs.length && (tabs.length !== current.tabs.length || tabs.some((tab, i) => tab.url !== current.tabs[i].url))) {
        next.tabs = revisedTabs(current.tabs, tabs);
      }
      const changed = reviewOf(next) !== review;
      if (changed) await area.set({ [key]: next });
      return { ok: true, changed };
    }, locks);
  }

  // The manager supplies a storage review captured when it rendered the row.
  async function remove(chrome, key, review, locks = r.navigator?.locks) {
    return mutate(chrome, key, review, async (area) => {
      await area.remove(key);
      return { ok: true };
    }, locks);
  }

  // Open as a new group in the current normal window. Only tabs created here are ever grouped or closed.
  async function open(chrome, key) {
    if (!supported(chrome)) return { ok: false, reason: "unsupported" };
    if (typeof key !== "string" || !key.startsWith(PREFIX)) return { ok: false, reason: "key" };
    let raw;
    try { raw = (await chrome.storage.local.get(key))?.[key]; } catch (_) { return { ok: false, reason: "storage" }; }
    if (raw === undefined) return { ok: false, reason: "missing" };
    const entry = validEntry(key, raw);
    if (!entry) return { ok: false, reason: "invalid" };
    const win = await currentWindow(chrome);
    if (!win) return { ok: false, reason: "window" };
    const tabIds = [];
    let failed = 0;
    for (const t of entry.tabs) {
      try {
        const created = await chrome.tabs.create({ windowId: win.id, url: t.url, active: false });
        if (created && Number.isInteger(created.id)) tabIds.push(created.id); else failed += 1;
      } catch (_) { failed += 1; }
    }
    const result = { ok: false, opened: tabIds.length, failed, total: entry.tabs.length };
    if (!tabIds.length) return { ...result, reason: "none" };
    let groupId;
    try { groupId = await chrome.tabs.group({ tabIds, createProperties: { windowId: win.id } }); } catch (_) {
      let closed = true;
      if (fn(chrome.tabs, "remove")) { try { await chrome.tabs.remove(tabIds); } catch (_e) { closed = false; } } else closed = false;
      return { ...result, reason: "group", closed };
    }
    let styled = true;
    try { await chrome.tabGroups.update(groupId, { title: entry.title, color: entry.color }); } catch (_) { styled = false; }
    return { ...result, ok: true, groupId, styled };
  }

  const REASONS = {
    unsupported: "이 환경에서는 탭 그룹 저장 기능을 쓸 수 없습니다.",
    window: "현재 창이 일반 창이 아니어서 쓸 수 없습니다. 일반 창에서 다시 열어 주세요.",
    query: "탭 그룹을 읽지 못했습니다. 잠시 뒤 다시 시도하세요.",
    storage: "저장소를 읽거나 쓰지 못했습니다. 저장 공간이 부족할 수 있습니다.",
    "name-empty": "저장할 이름을 입력하세요.",
    "name-long": "이름은 " + MAX_NAME + "자 이하로 입력하세요.",
    group: "그룹을 고르세요.",
    gone: "고른 그룹이 사라졌습니다. 목록을 새로 본 뒤 다시 고르세요.",
    changed: "그룹의 탭이 바뀌었습니다. 목록을 새로 본 뒤 다시 저장하세요.",
    empty: "저장할 수 있는 웹 페이지(http/https) 탭이 없습니다.",
    missing: "저장된 항목이 이미 삭제되었습니다.",
    invalid: "저장된 내용이 올바르지 않아 열지 않았습니다. 삭제할 수 있습니다.",
    "saved-changed": "저장 항목이 바뀌었습니다. 새로 표시된 내용을 확인하세요.",
    lock: "이 환경에서는 저장한 그룹을 수정하거나 삭제할 수 없습니다.",
    key: "올바르지 않은 항목입니다.",
  };

  function mount({ doc, chrome, confirm, locks = r.navigator?.locks }) {
    const $ = (id) => doc.getElementById(id);
    const liveList = $("stg-live"), savedList = $("stg-saved"), nameInput = $("stg-name");
    const saveBtn = $("stg-save"), refreshBtn = $("stg-refresh"), status = $("stg-status"), summary = $("stg-summary");
    if (!liveList || !savedList || !nameInput || !saveBtn || !refreshBtn || !status) return Promise.resolve();
    const ask = typeof confirm === "function" ? confirm : () => false;
    /** @type {any[]} */
    let live = [];
    let busy = false;

    const say = (text, error) => { status.textContent = text; if (error) status.setAttribute("data-error", ""); else status.removeAttribute("data-error"); };
    const chosen = () => live.find((g) => g.input && g.input.checked);
    const sync = () => {
      const ok = supported(chrome);
      refreshBtn.disabled = busy || !ok;
      nameInput.disabled = busy || !ok;
      saveBtn.disabled = busy || !ok || !chosen();
      for (const b of savedList.querySelectorAll("button")) b.disabled = busy;
      for (const tag of ["input", "select", "textarea"]) {
        for (const field of savedList.querySelectorAll(tag)) field.disabled = busy;
      }
      for (const g of live) if (g.input) g.input.disabled = busy;
    };
    const guarded = async (f) => {
      if (busy) return;
      busy = true;
      sync();
      let focus;
      try { focus = await f(); } finally { busy = false; sync(); }
      focus?.focus?.();
    };
    const el = (tag, cls, text) => { const x = doc.createElement(tag); if (cls) x.className = cls; if (text !== undefined) x.textContent = text; return x; };
    const hostOf = (url) => { try { return new URL(url).hostname.replace(/^www\./, ""); } catch (_) { return url; } };

    function renderLive() {
      while (liveList.firstChild) liveList.removeChild(liveList.firstChild);
      for (const g of live) {
        const li = el("li", "tt-item stg-live-item");
        li.setAttribute("data-group-id", String(g.groupId));
        const label = el("label");
        const input = doc.createElement("input");
        input.type = "radio"; input.name = "stg-group"; input.value = String(g.groupId);
        input.addEventListener("change", () => {
          if (!nameInput.value.trim() && g.title) nameInput.value = g.title;
          sync();
        });
        g.input = input;
        const dot = el("span", "stg-dot"); dot.setAttribute("data-color", g.color); dot.setAttribute("aria-hidden", "true");
        label.appendChild(input); label.appendChild(dot);
        label.appendChild(el("span", "", g.title || "(이름 없는 그룹)"));
        label.appendChild(el("span", "tt-count", " 탭 " + g.total + "개" + (g.savable < g.total ? " · 저장 가능 " + g.savable + "개" : "")));
        li.appendChild(label);
        liveList.appendChild(li);
      }
      if (summary) summary.textContent = live.length ? "저장할 그룹을 고르고 이름을 정한 뒤 저장하세요." : "현재 창에 저장할 그룹이 없습니다.";
      sync();
    }

    function renderSaved(res, reviews, focusKey) {
      while (savedList.firstChild) savedList.removeChild(savedList.firstChild);
      if (!res.ok) { say(REASONS[res.reason] || REASONS.storage, true); sync(); return refreshBtn; }
      let focus = refreshBtn;
      for (const e of res.entries) {
        const li = el("li", "tt-item stg-saved-item");
        li.setAttribute("data-key", e.key);
        const head = el("div", "stg-saved-head");
        const dot = el("span", "stg-dot"); dot.setAttribute("data-color", e.color); dot.setAttribute("aria-hidden", "true");
        head.appendChild(dot);
        head.appendChild(el("strong", "", e.name));
        head.appendChild(el("span", "tt-count", " 탭 " + e.tabs.length + "개 · " + new Date(e.savedAt).toLocaleString("ko-KR")));
        li.appendChild(head);
        const hosts = [];
        for (const t of e.tabs) { const h = hostOf(t.url); if (!hosts.includes(h)) hosts.push(h); }
        li.appendChild(el("p", "tt-tabs stg-hosts", hosts.join(", ")));
        const actions = el("div", "sync-actions");
        const openBtn = el("button", "sync-button sync-primary stg-open", "새 그룹으로 열기");
        openBtn.type = "button";
        openBtn.addEventListener("click", () => guarded(() => doOpen(e)));
        const editBtn = el("button", "sync-button stg-edit", "수정");
        editBtn.type = "button";
        editBtn.setAttribute("aria-label", e.name + " 수정");
        editBtn.setAttribute("aria-expanded", "false");
        const review = reviews.get(e.key);
        editBtn.addEventListener("click", () => guarded(async () => {
          if (editBtn.getAttribute("aria-expanded") === "true") return;
          let raw;
          try { raw = (await chrome.storage.local.get(e.key))[e.key]; }
          catch { say(REASONS.storage, true); return editBtn; }
          const latest = validEntry(e.key, raw);
          if (!latest) {
            say(raw === undefined ? REASONS.missing : REASONS.invalid, true);
            return refreshSaved(e.key);
          }
          const currentReview = reviewOf(raw);
          if (review !== currentReview) say("다른 곳에서 변경한 최신 저장 그룹을 불러왔습니다.");
          editBtn.setAttribute("aria-expanded", "true");
          return renderEditor(li, editBtn, latest, currentReview);
        }));
        if (focusKey === e.key) focus = editBtn;
        const delBtn = el("button", "sync-button stg-delete", "삭제");
        delBtn.type = "button";
        delBtn.addEventListener("click", () => guarded(() => doDelete(e.key, e.name, review)));
        actions.appendChild(openBtn); actions.appendChild(editBtn); actions.appendChild(delBtn);
        li.appendChild(actions);
        savedList.appendChild(li);
      }
      for (const key of res.invalid) {
        const li = el("li", "tt-item stg-saved-item stg-invalid");
        li.setAttribute("data-key", key);
        li.appendChild(el("p", "", "읽을 수 없는 저장 항목입니다. 열 수 없고 삭제만 할 수 있습니다."));
        const actions = el("div", "sync-actions");
        const delBtn = el("button", "sync-button stg-delete", "삭제");
        delBtn.type = "button";
        delBtn.addEventListener("click", () => guarded(() => doDelete(key, "읽을 수 없는 항목", reviews.get(key))));
        actions.appendChild(delBtn);
        li.appendChild(actions);
        savedList.appendChild(li);
      }
      sync();
      return focus;
    }

    function renderEditor(row, toggle, entry, review) {
      const form = el("form", "sync-confirm stg-edit-form");
      form.setAttribute("aria-label", entry.name + " 편집");
      form.noValidate = true;
      const details = el("div", "sync-fields");
      const name = el("input", "stg-edit-name");
      name.type = "text";
      name.maxLength = MAX_NAME;
      const title = el("input", "stg-edit-title");
      title.type = "text";
      const color = el("select", "stg-edit-color");
      for (const [index, value] of COLORS.entries()) {
        const option = el("option", "", COLOR_NAMES[index]);
        option.value = value;
        color.appendChild(option);
      }
      const urls = el("textarea", "stg-edit-urls");
      urls.rows = 5;
      urls.spellcheck = false;
      const labelled = (parent, text, control) => {
        const label = el("label", "", text);
        label.appendChild(control);
        parent.appendChild(label);
      };
      labelled(details, "저장 이름", name);
      labelled(details, "그룹 제목", title);
      labelled(details, "그룹 색상", color);
      form.appendChild(details);
      labelled(form, "탭 주소 (한 줄에 하나)", urls);
      name.value = entry.name;
      title.value = entry.title;
      color.value = entry.color;
      urls.value = entry.tabs.map((tab) => tab.url).join("\n");
      const controls = { name, title, color, urls };
      // Single-line browser fields may display legacy values with line breaks removed.
      const initial = Object.fromEntries(Object.entries(controls).map(([field, input]) => [field, input.value]));
      const actions = el("div", "sync-actions");
      const saveEdit = el("button", "sync-button sync-primary stg-edit-save", "변경 사항 저장");
      saveEdit.type = "submit";
      const cancel = el("button", "sync-button stg-edit-cancel", "취소");
      cancel.type = "button";
      cancel.addEventListener("click", () => {
        if (busy) return;
        row.removeChild(form);
        toggle.setAttribute("aria-expanded", "false");
        toggle.focus?.();
      });
      form.addEventListener("submit", (event) => {
        event.preventDefault();
        const patch = {};
        for (const [field, input] of Object.entries(controls)) {
          if (input.value !== initial[field]) patch[field] = input.value;
        }
        return guarded(() => doEdit(entry, review, patch));
      });
      actions.appendChild(saveEdit); actions.appendChild(cancel);
      form.appendChild(actions);
      row.appendChild(form);
      return name;
    }

    async function refreshSaved(focusKey) {
      const reviews = new Map();
      return renderSaved(await readStored(chrome, reviews), reviews, focusKey);
    }

    async function refresh() {
      const lr = await listLive(chrome);
      live = lr.ok && lr.groups ? lr.groups : [];
      if (!lr.ok) say(REASONS[lr.reason], true);
      renderLive();
      await refreshSaved();
    }

    async function doOpen(e) {
      say("");
      const r = /** @type {any} */ (await open(chrome, e.key));
      if (r.ok) {
        const parts = ["‘" + e.name + "’ 그룹을 현재 창에 새로 열었습니다. (탭 " + r.opened + "/" + r.total + "개)"];
        if (r.failed) parts.push("열지 못한 탭 " + r.failed + "개는 건너뛰었습니다. 다시 누르면 이미 열린 탭이 중복되므로 빠진 탭만 직접 여세요.");
        if (!r.styled) parts.push("그룹 이름·색을 적용하지 못했습니다.");
        say(parts.join(" "), !!r.failed || !r.styled);
      } else if (r.reason === "group") {
        say("그룹을 만들지 못했습니다. " + (r.closed ? "방금 연 탭 " + r.opened + "개는 닫았습니다." : "방금 연 탭 " + r.opened + "개는 닫지 못해 그대로 남아 있습니다."), true);
      } else if (r.reason === "none") {
        say("탭을 열지 못했습니다. 현재 창 상태를 확인한 뒤 다시 시도하세요.", true);
      } else say(REASONS[r.reason] || REASONS.invalid, true);
      if (r.reason === "missing") await refreshSaved();
    }

    async function doEdit(entry, review, patch) {
      const r = await edit(chrome, entry.key, review, patch, locks);
      if (r.ok) {
        say(r.changed ? "저장한 그룹을 수정했습니다." : "바뀐 내용이 없습니다.");
        return refreshSaved(entry.key);
      }
      const addressError = r.reason === "url" ? r.line + "번째 줄에 올바른 HTTP 또는 HTTPS 주소를 입력하세요." : null;
      say(addressError || REASONS[r.reason] || REASONS.storage, true);
      if (r.reason === "saved-changed" || r.reason === "missing") return refreshSaved(entry.key);
    }

    async function doDelete(key, name, review) {
      if (!ask("‘" + name + "’ 저장 항목을 삭제할까요? 이 작업은 되돌릴 수 없습니다.")) { say("삭제하지 않았습니다."); return; }
      const r = await remove(chrome, key, review, locks);
      say(r.ok ? "삭제했습니다." : REASONS[r.reason] || REASONS.storage, !r.ok);
      return refreshSaved(key);
    }

    saveBtn.addEventListener("click", () => guarded(async () => {
      const g = chosen();
      if (!g) { say(REASONS.group, true); return; }
      const r = await save(chrome, { groupId: g.groupId, expectedTabIds: g.tabIds, name: nameInput.value });
      if (r.ok) {
        nameInput.value = "";
        say("저장했습니다. 웹 페이지 탭 " + r.saved + "개" + (r.excluded ? " (개인 정보·내부 주소 등 " + r.excluded + "개는 제외)" : "") + ".");
      } else say(REASONS[r.reason] || REASONS.storage, true);
      const keep = r.ok ? null : g.groupId;
      const lr = await listLive(chrome);
      live = lr.ok && lr.groups ? lr.groups : [];
      renderLive();
      if (keep !== null) { const again = /** @type {any} */ (live.find((x) => x.groupId === keep)); if (again && again.input) again.input.checked = true; sync(); }
      await refreshSaved();
    }));
    refreshBtn.addEventListener("click", () => guarded(async () => { say(""); await refresh(); }));

    if (!supported(chrome)) { say(REASONS.unsupported, true); sync(); return Promise.resolve(); }
    return guarded(refresh);
  }

  const api = {
    PREFIX, MAX_NAME, safeUrl, validEntry, supported, listLive, save, list, remove, open, mount,
    WIRE_KIND, MAX_TITLE, MAX_TABS, MAX_WIRE_BYTES, storageSupported, wireValueOf, wireOf, wireProblem, contentKey,
    listStored, saveImported, revisedTabs,
  };
  if (typeof module === "object" && module.exports) {
    module.exports = api;
  } else {
    r.NaruSavedTabGroups = api;
    // Only the tab-tidy page has the manager DOM; other pages (cloud-sync) just use the helpers.
    if (r.document?.getElementById("stg-live")) mount({ doc: r.document, chrome: r.chrome, confirm: r.confirm ? r.confirm.bind(r) : undefined });
  }
})(typeof globalThis !== "undefined" ? globalThis : this);
