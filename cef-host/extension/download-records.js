// Finished-download records: an explicit filename search over this profile's completed web downloads and a
// user-confirmed removal of one history row or opening its folder by download id. Uses the same optional
// "downloads" permission as the queue page; nothing is read before a click, there is no polling, and results
// are dropped when the page is hidden or the permission is revoked. Files are never opened, read or deleted
// (erase only forgets the history row), and neither paths nor addresses are shown or sent anywhere.
/** @param {any} root */
(function (root) {
  "use strict";

  const PERMISSION = { permissions: ["downloads"] };
  const SHOW_LIMIT = 20;   // eligible rows added to the list per display step
  const SCAN_LIMIT = 200;  // candidates per read, excluding overlap at the time boundary
  const MAX_QUERY = 100;
  // Appended after the escaped term: the term must sit in the last path segment (either separator, or a bare
  // name), so directory-only matches never take one of the SCAN_LIMIT candidate slots.
  const LEAF_TAIL = "[^\\\\/]*[\\\\/]*$";

  const MESSAGES = {
    searchFail: "다운로드 기록을 검색하지 못했습니다.",
    moreFail: "더 오래된 다운로드 기록을 검색하지 못했습니다. 더 보기로 다시 시도할 수 있습니다.",
    gone: "이 기록은 이미 사라져서 아무것도 하지 않았습니다.",
    notAllowed: "지금 상태에서는 이 기록을 지울 수 없어 아무것도 하지 않았습니다.",
    renamed: "다운로드 이름이 바뀌어 지우지 않았습니다. 다시 검색한 뒤 시도하세요.",
    erase: { ok: "기록에서 지웠습니다. 컴퓨터의 파일은 그대로입니다.", fail: "기록을 지우지 못했습니다.", unverified: "기록 삭제를 확인하지 못했습니다. 다시 검색해 주세요." },
    folder: {
      unsupported: "이 브라우저에서는 저장 폴더 열기를 지원하지 않습니다.",
      missing: "다운로드 파일을 찾을 수 없습니다.",
      changed: "다운로드 기록이 바뀌었습니다. 다시 검색한 뒤 시도하세요.",
      fail: "저장 폴더를 열지 못했습니다.",
    },
  };

  const r = /** @type {any} */ (root);
  const nodeRequire = typeof require === "function" ? require : null;
  const { leafName, formatBytes } = typeof module === "object" && module.exports && nodeRequire
    ? nodeRequire("./download-queue.js") : (r.NaruDownloadFormat || {});

  // Path, address and everything else is dropped here; only a yes/no about the address survives.
  function normalize(item) {
    if (!item || !Number.isInteger(item.id)) return null;
    const urls = [item.url, item.finalUrl].filter((u) => typeof u === "string" && u);
    return {
      id: item.id,
      name: leafName(item.filename),
      http: urls.length > 0 && urls.every((u) => /^https?:\/\//i.test(u)),
      state: item.state,
      incognito: item.incognito === true,
      danger: item.danger,
      exists: item.exists,
      size: Number.isFinite(item.fileSize) && item.fileSize >= 0 ? item.fileSize : null,
      ended: typeof item.endTime === "string" ? item.endTime : "",
    };
  }

  // A normal finished web download of this profile: the only kind that can be searched or forgotten here.
  const isEligible = (n) => !!n && n.state === "complete" && n.http && !n.incognito && !!n.name
    && (n.danger === undefined || n.danger === "safe" || n.danger === "accepted");

  const escapeRegex = (s) => s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const displayName = (item) => item.name || "이름을 알 수 없는 파일";

  // What happens to the file, stated for every row and in the confirmation.
  function fileNote(item) {
    return item.exists === false
      ? "파일은 이미 컴퓨터에서 찾을 수 없습니다. 기록만 지웁니다."
      : "기록만 지웁니다. 컴퓨터에 저장된 파일은 지워지지 않고 그대로 남습니다.";
  }

  function scopeText(st) {
    if (!st.searched) return "";
    if (st.scope === "bounded") {
      return "지금 " + st.results.length + "개를 표시 중입니다. 더 보기로 더 오래된 기록을 검색할 수 있습니다.";
    }
    const progress = st.capped ? " 지금 " + st.results.length + "개를 표시 중이며, 더 보기로 이어서 볼 수 있습니다." : "";
    if (st.scope === "recent") return "최근 완료된 웹 다운로드를 모두 확인했습니다." + progress;
    return "Chromium이 이 프로필의 완료된 웹 다운로드 전체에서 검색했습니다." + progress;
  }

  function nextPage(raw, page) {
    if (raw.length < page.limit) return null;
    const boundary = raw[raw.length - 1]?.startTime;
    const nextMillisecond = new Date(Date.parse(boundary) + 1);
    if (!Number.isFinite(nextMillisecond.getTime())) return { ...page, limit: page.limit + SCAN_LIMIT };
    // startedBefore is strict. Include the boundary millisecond and leave room for the candidates
    // already read at that time. Chromium sorts ties by ID, but has no ID range filter.
    const overlap = raw.filter((item) => item?.startTime === boundary).length;
    return { startedBefore: nextMillisecond.toISOString(), limit: overlap + SCAN_LIMIT };
  }

  function createRecords(opts) {
    const chrome = opts.chrome;
    const onChange = opts.onChange || (() => {});
    /** @type {{
     *    permission: string,
     *    query: string,
     *    results: any[],
     *    searched: boolean,
     *    searching: boolean,
     *    scope: string,
     *    capped: boolean,
     *    failed: boolean,
     *    loadingMore: boolean,
     *    confirm: { id: number, name: string } | null,
     *    busy: Set<number>,
     *    notice: { text: string, error: boolean } | null,
     * }} */
    const state = {
      permission: "unknown", query: "", results: [], searched: false, searching: false, scope: "recent", capped: false,
      failed: false, loadingMore: false, confirm: null, busy: new Set(), notice: null,
    };
    let visible = false, disposed = false, permWatching = false, seq = 0, permSeq = 0;
    /** @type {any[]} */
    let pool = []; // eligible rows of the current search that are read but not shown yet
    let cursor = null;
    const seen = new Set(); // retains dropped IDs so older reads cannot restore their rows

    const emit = () => { if (!disposed) onChange(state); };
    const say = (text, error) => { state.notice = text ? { text, error: !!error } : null; };
    const active = () => visible && !disposed && state.permission === "granted";
    const hasApi = () => !!(chrome && chrome.downloads && typeof chrome.downloads.search === "function");
    const hasPermApi = () => !!(chrome && chrome.permissions && typeof chrome.permissions.contains === "function");
    const canShowFolder = () => typeof chrome?.downloads?.show === "function";

    function clear() {
      seq += 1; // an answer still in flight is stale now
      state.results = []; state.searched = false; state.searching = false; state.capped = false; state.failed = false;
      state.confirm = null; state.notice = null; state.loadingMore = false;
      pool = [];
      cursor = null;
      seen.clear();
    }

    async function find(id) {
      const found = await chrome.downloads.search({ id });
      return Array.isArray(found) ? normalize(found.find((x) => x && x.id === id)) : null;
    }

    async function readCandidates(q, page) {
      const query = { state: "complete", urlRegex: "^https?://.*", orderBy: ["-startTime"], ...page };
      // Chromium's regex sees the path. Anchor to the leaf, then check it again before keeping the row.
      if (q) query.filenameRegex = "(?i)" + escapeRegex(q) + LEAF_TAIL;
      const found = await chrome.downloads.search(query);
      return (Array.isArray(found) ? found : []).slice(0, page.limit);
    }

    function bufferCandidates(raw, page) {
      cursor = nextPage(raw, page);
      const needle = state.query.toLowerCase();
      for (const candidate of raw) {
        if (seen.has(candidate?.id)) continue;
        const item = normalize(candidate);
        if (!item || !isEligible(item) || !item.name.toLowerCase().includes(needle)) continue;
        seen.add(item.id);
        pool.push(item);
      }
      state.scope = cursor ? "bounded" : state.query ? "all" : "recent";
    }

    function showNextRows() {
      state.results = state.results.concat(pool.splice(0, SHOW_LIMIT));
      state.capped = pool.length > 0 || !!cursor;
    }

    async function search(text) {
      if (!active() || !hasApi()) return;
      const q = String(text || "").trim().slice(0, MAX_QUERY);
      const mine = ++seq;
      if (q !== state.query) { state.results = []; state.searched = false; state.capped = false; }
      pool = [];
      cursor = null;
      seen.clear();
      state.query = q; state.searching = true; state.loadingMore = false; state.confirm = null; say("");
      emit();
      const page = { limit: SCAN_LIMIT };
      let raw;
      try {
        raw = await readCandidates(q, page);
      } catch (_) {
        if (!active() || mine !== seq) return;
        state.results = []; state.searched = false; state.searching = false; state.failed = true; state.capped = false;
        say(MESSAGES.searchFail, true);
        emit();
        return;
      }
      if (!active() || mine !== seq) return;
      state.results = [];
      bufferCandidates(raw, page);
      showNextRows();
      state.searched = true; state.searching = false; state.failed = false;
      emit();
    }

    async function more() {
      if (!active() || state.searching || state.loadingMore || !state.searched || !state.capped) return;
      if (pool.length) {
        showNextRows();
        emit();
        return;
      }
      const page = cursor;
      const q = state.query;
      const revision = seq;
      const current = () => active() && seq === revision;
      state.loadingMore = true;
      say("");
      emit();
      let raw;
      try {
        raw = await readCandidates(q, page);
      } catch (_) {
        if (!current()) return;
        state.loadingMore = false;
        say(MESSAGES.moreFail, true);
        emit();
        return;
      }
      if (!current()) return;
      state.loadingMore = false;
      bufferCandidates(raw, page);
      showNextRows();
      emit();
    }

    function askErase(id) {
      const item = state.results.find((x) => x.id === id);
      if (!active() || state.searching || !item || state.busy.has(id)) return;
      state.confirm = { id, name: displayName(item) };
      emit();
    }

    function dismissErase() {
      if (!state.confirm) return;
      state.confirm = null;
      emit();
    }

    const drop = (id) => {
      seen.add(id);
      state.results = state.results.filter((x) => x.id !== id);
      pool = pool.filter((x) => x.id !== id);
      state.capped = pool.length > 0 || !!cursor;
    };

    async function showFolder(id) {
      const item = state.results.find((x) => x.id === id);
      if (!item || !active() || state.searching || !isEligible(item) || state.busy.has(id) || state.confirm?.id === id) return;
      const showSupported = canShowFolder();
      if (!showSupported || item.exists === false) {
        say(showSupported ? MESSAGES.folder.missing : MESSAGES.folder.unsupported, true);
        emit();
        return;
      }
      const revision = seq;
      const current = () => active() && revision === seq;
      state.busy.add(id);
      say("");
      emit();
      try {
        const fresh = await find(id);
        if (!current()) return;
        if (!fresh) { drop(id); say(MESSAGES.gone, true); return; }
        if (!isEligible(fresh) || fresh.name !== item.name || fresh.ended !== item.ended) {
          say(MESSAGES.folder.changed, true);
          return;
        }
        if (fresh.exists === false) {
          item.exists = false;
          say(MESSAGES.folder.missing, true);
          return;
        }
        // Chromium exposes show as a void call and does not confirm the file manager opened.
        await chrome.downloads.show(id);
      } catch (_) {
        if (current()) say(MESSAGES.folder.fail, true);
      } finally {
        state.busy.delete(id);
        emit();
      }
    }

    // Exact id, fresh state and the same name are required right before the call; success is claimed only
    // when the row is read again and is gone. Only erase({id}) is ever called, never a query-wide erase.
    async function confirmErase(id) {
      const pending = state.confirm;
      if (!active() || !pending || pending.id !== id || state.busy.has(id)) return;
      state.confirm = null;
      const revision = seq;
      const current = () => active() && revision === seq;
      state.busy.add(id);
      say("");
      emit();
      try {
        let before;
        try { before = await find(id); } catch (_) { if (current()) say(MESSAGES.erase.fail, true); return; }
        if (!current()) return;
        if (!before) { drop(id); say(MESSAGES.gone, true); return; }
        if (!isEligible(before)) { say(MESSAGES.notAllowed, true); return; }
        if (displayName(before) !== pending.name) { say(MESSAGES.renamed, true); return; }
        let failed = false;
        try { await chrome.downloads.erase({ id }); } catch (_) { failed = true; }
        if (!active()) return;
        let after = null, readable = true;
        try { after = await find(id); } catch (_) { readable = false; }
        if (active() && readable && !after) drop(id);
        if (!current()) return;
        if (!readable) say(failed ? MESSAGES.erase.fail : MESSAGES.erase.unverified, true);
        else if (!after) say(failed ? MESSAGES.gone : MESSAGES.erase.ok, failed);
        else say(failed ? MESSAGES.erase.fail : "아직 다운로드 기록이 남아 있습니다.", true);
      } finally {
        state.busy.delete(id);
        emit();
      }
    }

    async function refreshPermission() {
      if (!visible || disposed) return;
      const mine = ++permSeq;
      let next;
      if (!hasPermApi()) next = "unavailable";
      else {
        try { next = (await chrome.permissions.contains(PERMISSION)) === true ? "granted" : "missing"; }
        catch (_) { next = "unavailable"; }
        if (next === "granted" && !hasApi()) next = "unavailable";
      }
      if (!visible || disposed || mine !== permSeq) return;
      if (next !== "granted") clear();
      state.permission = next;
      emit();
    }

    function onPermissionRemoved(removed) {
      if (!visible || disposed) return;
      if (removed?.permissions?.includes("downloads")) {
        permSeq += 1;
        clear();
        state.permission = "missing";
        emit();
      } else {
        refreshPermission();
      }
    }

    function watchPermission(on) {
      if (on === permWatching || !hasPermApi()) return;
      permWatching = on;
      const events = /** @type {any} */ (chrome.permissions);
      const listeners = /** @type {[string, any][]} */ ([["onAdded", refreshPermission], ["onRemoved", onPermissionRemoved]]);
      for (const [name, handler] of listeners) {
        if (on) events[name]?.addListener?.(handler);
        else events[name]?.removeListener?.(handler);
      }
    }

    function setVisible(next) {
      next = !!next && !disposed;
      if (next === visible) return;
      visible = next;
      if (visible) { watchPermission(true); refreshPermission(); }
      else { permSeq += 1; watchPermission(false); clear(); emit(); }
    }

    function dispose() { setVisible(false); disposed = true; }

    return { state, setVisible, search, more, canShowFolder, showFolder, askErase, dismissErase, confirmErase, refreshPermission, dispose };
  }

  function mount({ doc, chrome, win }) {
    const $ = (id) => doc.getElementById(id);
    const box = $("dr-section"), form = $("dr-form"), input = $("dr-query"), submit = $("dr-submit");
    const summary = $("dr-summary"), scope = $("dr-scope"), list = $("dr-list"), status = $("dr-status");
    if (!box || !form || !input || !list) return null;
    const moreBtn = $("dr-more");
    const rows = new Map();

    const el = (tag, cls, text) => { const x = doc.createElement(tag); if (cls) x.className = cls; if (text !== undefined) x.textContent = text; return x; };
    const button = (cls, text, onClick) => { const b = el("button", "sync-button " + cls, text); b.type = "button"; b.addEventListener("click", onClick); return b; };

    function makeRow(id) {
      const li = el("li", "dq-item");
      const name = el("p", "dq-name");
      const info = el("p", "dq-info sync-muted");
      const note = el("p", "dq-info sync-muted");
      const actions = el("div", "sync-actions");
      const folderBtn = button("", "저장 폴더 열기", () => ctrl.showFolder(id));
      const eraseBtn = button("", "기록에서 지우기…", () => ctrl.askErase(id));
      actions.appendChild(folderBtn); actions.appendChild(eraseBtn);
      const confirm = el("div", "dq-confirm");
      confirm.setAttribute("role", "alertdialog"); confirm.tabIndex = -1;
      const question = el("p", "dq-question");
      const confirmActions = el("div", "sync-actions");
      const keepBtn = button("", "그대로 두기", () => { ctrl.dismissErase(); eraseBtn.focus?.(); });
      const yesBtn = button("dq-danger", "", () => ctrl.confirmErase(id));
      confirm.addEventListener("keydown", (e) => { if (e.key === "Escape") { ctrl.dismissErase(); eraseBtn.focus?.(); } });
      confirmActions.appendChild(keepBtn); confirmActions.appendChild(yesBtn);
      confirm.appendChild(question); confirm.appendChild(confirmActions);
      li.appendChild(name); li.appendChild(info); li.appendChild(note); li.appendChild(actions); li.appendChild(confirm);
      return { li, name, info, note, folderBtn, eraseBtn, confirm, question, yesBtn, confirmShown: false };
    }

    function infoText(item) {
      const parts = [];
      if (item.size !== null) parts.push(formatBytes(item.size));
      const when = item.ended ? new Date(item.ended) : null;
      if (when && !Number.isNaN(when.getTime())) parts.push(when.toLocaleString("ko-KR"));
      return parts.length ? parts.join(" · ") : "완료됨";
    }

    function paintRow(row, item, st) {
      const shown = displayName(item);
      row.name.textContent = shown;
      row.info.textContent = infoText(item);
      row.note.textContent = fileNote(item);
      const asking = !!st.confirm && st.confirm.id === item.id;
      row.folderBtn.hidden = !ctrl.canShowFolder();
      row.folderBtn.disabled = st.searching || st.busy.has(item.id) || item.exists === false || asking;
      row.folderBtn.setAttribute("aria-label", "‘" + shown + "’ 저장 폴더 열기");
      row.eraseBtn.disabled = st.busy.has(item.id);
      row.eraseBtn.setAttribute("aria-label", "‘" + shown + "’ 기록에서 지우기…");
      row.confirm.hidden = !asking;
      if (asking) {
        row.question.textContent = "‘" + st.confirm.name + "’ 기록을 지울까요? " + fileNote(item);
        row.yesBtn.textContent = "‘" + st.confirm.name + "’ 기록 지우기";
        if (!row.confirmShown) row.confirm.focus?.();
      }
      row.confirmShown = asking;
    }

    let hadResult = null;
    function render(st) {
      const granted = st.permission === "granted";
      box.hidden = !granted;
      submit.disabled = st.searching;
      if (granted) {
        const wanted = new Set(st.results.map((x) => x.id));
        for (const [id, row] of rows) if (!wanted.has(id)) {
          if (row.li.contains?.(doc.activeElement)) hadResult = input;
          if (row.li.parentNode) row.li.parentNode.removeChild(row.li);
          rows.delete(id);
        }
        st.results.forEach((item, index) => {
          let row = rows.get(item.id);
          if (!row) { row = makeRow(item.id); rows.set(item.id, row); }
          paintRow(row, item, st);
          if (list.children[index] !== row.li) list.insertBefore(row.li, list.children[index] || null);
        });
        if (hadResult && !doc.activeElement?.closest?.("#dr-list")) { hadResult.focus?.(); }
        hadResult = null;
        summary.textContent = st.searching ? "검색하는 중입니다."
          : st.loadingMore ? "더 오래된 기록을 검색하는 중입니다."
          : st.failed ? MESSAGES.searchFail
          : !st.searched ? "검색어를 입력하고 검색을 누르면 완료된 다운로드를 찾습니다. 검색어 없이 누르면 최근 항목을 보여 줍니다."
          : st.results.length ? (st.query ? "‘" + st.query + "’ 검색 결과 " : "최근 완료된 다운로드 ") + st.results.length + "개"
          : st.scope === "bounded" ? "지금까지 확인한 기록에 일치하는 다운로드가 없습니다."
          : st.query ? "‘" + st.query + "’ 와 일치하는 완료된 다운로드가 없습니다." : "완료된 웹 다운로드가 없습니다.";
        scope.textContent = scopeText(st);
        if (moreBtn) {
          const showMore = st.searched && st.capped && !st.searching;
          if (!showMore && moreBtn.hidden !== true && doc.activeElement === moreBtn) input.focus?.();
          moreBtn.hidden = !showMore;
          moreBtn.disabled = st.searching;
          moreBtn.setAttribute("aria-disabled", String(st.loadingMore || st.searching));
        }
      } else {
        if (moreBtn) moreBtn.hidden = true;
        for (const [, row] of rows) if (row.li.parentNode) row.li.parentNode.removeChild(row.li);
        rows.clear();
        summary.textContent = ""; scope.textContent = "";
      }
      const notice = st.notice;
      status.textContent = notice ? notice.text : "";
      if (notice && notice.error) status.setAttribute("data-error", ""); else status.removeAttribute("data-error");
    }

    const ctrl = createRecords({ chrome, onChange: render });
    form.addEventListener("submit", (e) => { e.preventDefault(); ctrl.search(input.value); });
    if (moreBtn) moreBtn.addEventListener("click", () => ctrl.more());
    const sync = () => ctrl.setVisible(doc.visibilityState !== "hidden");
    doc.addEventListener("visibilitychange", sync);
    if (win && typeof win.addEventListener === "function") {
      win.addEventListener("pagehide", () => ctrl.setVisible(false));
      win.addEventListener("pageshow", sync);
    }
    render(ctrl.state);
    sync();
    return ctrl;
  }

  if (typeof module === "object" && module.exports) {
    module.exports = { createRecords, normalize, isEligible, fileNote, scopeText, escapeRegex, PERMISSION, SHOW_LIMIT, SCAN_LIMIT };
  } else {
    mount({ doc: r.document, chrome: r.chrome, win: r });
  }
})(typeof globalThis !== "undefined" ? globalThis : this);
