// Manages this profile's downloads through chrome.downloads. A submitted URL goes directly to
// Chromium's download manager with the native Save As prompt. The optional "downloads" permission is
// requested only from a click. Listeners and the refresh timer exist only while the page is visible
// and the permission is held.
/** @param {any} root */
(function (root) {
  "use strict";

  const r = /** @type {any} */ (root);

  const PERMISSION = { permissions: ["downloads"] };
  const POLL_MS = 2000;
  // Read recent history at open, with older pages loaded only on request.
  const HISTORY_LIMIT = 50;
  const VERIFY_TRIES = 5, VERIFY_MS = 200;

  const MESSAGES = {
    stopped: "이 다운로드는 더 이상 이어받을 수 있는 상태가 아니어서 아무것도 하지 않았습니다.",
    renamedResume: "다운로드 이름이 바뀌어 이어받지 않았습니다. 목록을 확인한 뒤 다시 시도하세요.",
    historyFail: "중단된 다운로드 목록을 읽지 못했습니다.",
    olderHistoryFail: "이전 다운로드 기록을 읽지 못했습니다. 다시 시도할 수 있습니다.",
    gone: "이 다운로드는 이미 끝났거나 사라져서 아무것도 하지 않았습니다.",
    renamed: "다운로드 이름이 바뀌어 취소하지 않았습니다. 목록을 확인한 뒤 다시 시도하세요.",
    notAllowed: "지금 상태에서는 이 동작을 할 수 없어 아무것도 하지 않았습니다.",
    pause: { ok: "일시중지했습니다.", fail: "일시중지하지 못했습니다.", unverified: "일시중지를 요청했지만 멈춘 것을 확인하지 못했습니다." },
    resume: { ok: "이어받기를 시작했습니다.", fail: "이어받지 못했습니다.", unverified: "이어받기를 요청했지만 다시 받는 것을 확인하지 못했습니다." },
    cancel: { ok: "다운로드를 취소했습니다.", fail: "다운로드를 취소하지 못했습니다.", unverified: "취소를 요청했지만 아직 목록에 남아 있습니다." },
    listFail: "다운로드 목록을 읽지 못했습니다.",
    invalidUrl: "http:// 또는 https://로 시작하는 파일 주소를 입력하세요. 주소에 사용자 이름이나 비밀번호를 넣을 수 없습니다.",
    saveAsRequested: "다운로드를 요청했습니다.",
    saveAsNotStarted: "저장 위치 선택이 취소되었거나 다운로드를 시작하지 못했습니다.",
  };

  function downloadUrl(value) {
    const url = typeof value === "string" ? value.trim() : "";
    const authority = /^https?:\/\/([^/?#]+)/i.exec(url)?.[1];
    if (!authority || authority.includes("@") || /[\\\x00-\x1f\x7f]/.test(url)) return null;
    try { return new URL(url).hostname ? url : null; }
    catch (_) { return null; }
  }

  // Only the last path segment is ever shown.
  function leafName(path) {
    const parts = String(path || "").split(/[\\/]+/).filter(Boolean);
    return parts.length ? parts[parts.length - 1] : "";
  }

  const RESTART_ERRORS = new Set([
    "USER_CANCELED", "USER_SHUTDOWN", "CRASH", "NETWORK_FAILED", "NETWORK_TIMEOUT",
    "NETWORK_DISCONNECTED", "NETWORK_SERVER_DOWN", "SERVER_FAILED", "SERVER_NO_RANGE",
    "SERVER_CONTENT_LENGTH_MISMATCH", "FILE_FAILED", "FILE_NO_SPACE", "FILE_TRANSIENT_ERROR", "FILE_TOO_SHORT",
  ]);

  function normalize(item) {
    if (!item || !Number.isInteger(item.id)) return null;
    const total = Number(item.totalBytes);
    // Only a yes/no about the address is kept; the address itself never leaves this function.
    const urls = [item.url, item.finalUrl].filter((u) => typeof u === "string" && u);
    return {
      restartable: item.state === "interrupted" && !item.canResume && !item.incognito &&
        RESTART_ERRORS.has(item.error) && (item.danger === "safe" || item.danger === undefined) &&
        !!downloadUrl(item.url) && (!item.finalUrl || !!downloadUrl(item.finalUrl)),
      http: urls.length > 0 && urls.every((u) => /^https?:\/\//i.test(u)),
      id: item.id,
      name: leafName(item.filename),
      received: Number.isFinite(item.bytesReceived) && item.bytesReceived >= 0 ? item.bytesReceived : 0,
      total: Number.isFinite(total) && total > 0 ? total : null,
      started: typeof item.startTime === "string" ? item.startTime : "",
      paused: item.paused === true,
      canResume: item.canResume === true,
      state: item.state,
      error: item.error,
      incognito: item.incognito === true,
    };
  }

  const isActive = (n) => !!n && n.state === "in_progress" && !n.incognito;
  // Chromium marks it resumable, it is a web transfer, and the user did not cancel it.
  const isResumable = (n) => !!n && n.state === "interrupted" && n.canResume && n.http && !n.incognito && n.error !== "USER_CANCELED";

  function nextHistoryPage(raw, page) {
    if (raw.length < page.limit) return null;
    const boundary = raw[raw.length - 1]?.startTime;
    const exclusive = new Date(Date.parse(boundary) + 1);
    if (!Number.isFinite(exclusive.getTime())) return { ...page, limit: page.limit + HISTORY_LIMIT };
    // Chromium's cutoff is exclusive and it breaks ties by ID. Include the boundary millisecond
    // with enough room for its previously returned entries and another page.
    const overlap = raw.filter((item) => item?.startTime === boundary).length;
    return { startedBefore: exclusive.toISOString(), limit: overlap + HISTORY_LIMIT };
  }

  function stopReason(item) {
    if (item.restartable) return item.error === "USER_CANCELED" ? "취소됨 · 처음부터 다시 받기 가능" : "중단됨 · 처음부터 다시 받기 가능";
    return typeof item.error === "string" && item.error.startsWith("NETWORK_")
      ? "네트워크 연결이 끊겨 중단됨 · 이어받을 수 있음"
      : "받기가 중단됨 · 이어받을 수 있음";
  }

  function formatBytes(bytes) {
    if (!Number.isFinite(bytes) || bytes < 0) return "";
    const units = ["B", "KB", "MB", "GB", "TB"];
    let value = bytes, unit = 0;
    while (value >= 1024 && unit < units.length - 1) { value /= 1024; unit += 1; }
    return (unit === 0 || value >= 100 ? Math.round(value) : Math.round(value * 10) / 10) + " " + units[unit];
  }

  function progressText(item) {
    const got = formatBytes(item.received);
    return item.total === null ? got + " 받음 (전체 크기 알 수 없음)" : got + " / " + formatBytes(item.total);
  }

  const displayName = (item) => item.name || "이름을 아직 알 수 없는 파일";

  function createController(opts) {
    const chrome = opts.chrome;
    const onChange = opts.onChange || (() => {});
    const setTimer = opts.setInterval || ((fn, ms) => setInterval(fn, ms));
    const clearTimer = opts.clearInterval || ((id) => clearInterval(id));
    const wait = opts.wait || ((ms) => new Promise((r) => setTimeout(r, ms)));
    /** @type {{
     *    permission: string,
     *    items: any[],
     *    notice: { text: string, error: boolean } | null,
     *    busy: Set<number>,
     *    confirm: { id: number, action?: string, name: string } | null,
     *    requesting: boolean,
     *    loaded: boolean,
     *    interrupted: any[],
     *    includeRestartable: boolean,
     *    historyLoaded: boolean,
     *    historyCapped: boolean,
     *    historyFailed: boolean,
     *    historyLoadingMore: boolean,
     *    historyMoreFailed: boolean,
     *    savingAs: boolean,
     *    saveAsNotice: any,
     * }} */
    const state = {
      permission: "unknown", items: [], notice: null, busy: new Set(), confirm: null, requesting: false, loaded: false,
      interrupted: [], includeRestartable: false, historyLoaded: false, historyCapped: false, historyFailed: false,
      historyLoadingMore: false, historyMoreFailed: false,
      savingAs: false, saveAsNotice: null,
    };

    let visible = false, watching = false, disposed = false;
    let listSeq = 0, permSeq = 0, histSeq = 0, timer = null;
    let historyCursor = null, pagedHistory = false, recentRead = null;
    const stoppedItems = new Map();
    const historyReads = new Set();
    const interruptionChecks = new Map();
    let saveAsRevision = 0;

    const emit = () => { if (!disposed) onChange(state); };
    const say = (text, error) => { state.notice = text ? { text, error: !!error } : null; };
    const hasApi = () => !!(chrome && chrome.downloads && typeof chrome.downloads.search === "function");
    const hasPermApi = () => !!(chrome && chrome.permissions && typeof chrome.permissions.contains === "function" && typeof chrome.permissions.request === "function");

    async function findRaw(id) {
      const found = await chrome.downloads.search({ id });
      return Array.isArray(found) ? found.find((item) => item?.id === id && !item.incognito) : null;
    }

    async function findDownload(id) {
      return normalize(await findRaw(id));
    }

    function pollSync() {
      const want = watching && state.items.length > 0;
      if (want && timer === null) timer = setTimer(() => { refresh(); }, POLL_MS);
      if (!want && timer !== null) { clearTimer(timer); timer = null; }
    }

    // The newest answer wins; one that left before a newer request or before the page was hidden is dropped.
    async function refresh(opts2) {
      const ok = await refreshActive();
      if (opts2 && opts2.history) await refreshHistory();
      return ok;
    }

    function updateStoppedList() {
      const list = [...stoppedItems.values()].filter((item) => state.includeRestartable || isResumable(item));
      state.interrupted = list.sort((a, b) => {
        if (a.started !== b.started) return a.started > b.started ? -1 : 1;
        return a.id - b.id;
      });
    }

    function mergeInterrupted(checked) {
      const running = new Set(state.items.map((item) => item.id));
      for (const [id, item] of checked) {
        if ((isResumable(item) || item?.restartable) && !running.has(id)) stoppedItems.set(id, item);
        else stoppedItems.delete(id);
      }
      updateStoppedList();
    }

    function setIncludeRestartable(on) {
      if (!watching || state.includeRestartable === on) return;
      if (!on) resetSaveAsNotice();
      state.includeRestartable = on;
      updateStoppedList();
      emit();
    }

    // Download events and exact-ID checks have newer information than a page already in flight.
    function applyInterruption(id, item) {
      interruptionChecks.delete(id);
      for (const read of historyReads) read.skip.add(id);
      mergeInterrupted(new Map([[id, item]]));
    }

    async function checkInterruption(id) {
      const token = {};
      interruptionChecks.set(id, token);
      let item = null;
      try { item = await findDownload(id); } catch (_) {}
      if (!watching || interruptionChecks.get(id) !== token) return;
      applyInterruption(id, item);
      emit();
    }

    // Filter locally because Chromium can omit resumable interruptions from search({state:"interrupted"}).
    async function loadHistory(page, older) {
      const read = { skip: new Set(interruptionChecks.keys()), revision: histSeq };
      historyReads.add(read);
      const current = () => watching && read.revision === histSeq;
      try {
        const found = await chrome.downloads.search({ urlRegex: "^https?://.*", orderBy: ["-startTime"], ...page });
        if (!current()) return false;
        const raw = (Array.isArray(found) ? found : []).slice(0, page.limit);
        const checked = new Map();
        for (const candidate of raw) {
          const item = normalize(candidate);
          if (item && !read.skip.has(item.id) && !checked.has(item.id)) checked.set(item.id, item);
        }
        mergeInterrupted(checked);
        if (older || !pagedHistory) historyCursor = nextHistoryPage(raw, page);
        state.historyCapped = !!historyCursor;
        if (!older) state.historyFailed = false;
        return true;
      } catch (_) {
        if (!current()) return false;
        if (older) state.historyMoreFailed = true;
        else state.historyFailed = true;
        return false;
      } finally {
        historyReads.delete(read);
        if (current()) {
          if (older) state.historyLoadingMore = false;
          else state.historyLoaded = true;
          emit();
        }
      }
    }

    async function refreshHistory() {
      if (!watching) return false;
      if (recentRead) return recentRead;
      const pending = loadHistory({ limit: HISTORY_LIMIT }, false);
      recentRead = pending;
      try { return await pending; }
      finally { if (recentRead === pending) recentRead = null; }
    }

    async function moreHistory() {
      if (!watching || !state.historyLoaded || state.historyLoadingMore) return;
      if (!historyCursor) {
        if (state.historyFailed) await refreshHistory();
        return;
      }
      const page = historyCursor;
      pagedHistory = true;
      state.historyLoadingMore = true;
      state.historyMoreFailed = false;
      emit();
      await loadHistory(page, true);
    }

    function clearHistory() {
      state.interrupted = [];
      state.includeRestartable = false;
      stoppedItems.clear();
      state.historyLoaded = false; state.historyCapped = false; state.historyFailed = false;
      state.historyLoadingMore = false; state.historyMoreFailed = false;
      historyCursor = null; pagedHistory = false; recentRead = null;
      historyReads.clear(); interruptionChecks.clear();
    }

    async function refreshActive() {
      if (!watching) return false;
      const mine = ++listSeq;
      let list;
      try {
        const found = await chrome.downloads.search({ state: "in_progress" });
        list = (Array.isArray(found) ? found : []).map(normalize).filter(isActive);
      } catch (_) {
        if (!watching || mine !== listSeq) return false;
        state.items = []; state.confirm = null; state.loaded = true;
        say(MESSAGES.listFail, true);
        pollSync(); emit();
        refreshPermission();
        return false;
      }
      if (!watching || mine !== listSeq) return false;
      const running = new Set(list.filter((item) => item && Number.isInteger(item.id)).map((item) => (item ? item.id : -1)));
      const leftQueue = state.items.filter((old) => !running.has(old.id));
      state.items = list;
      state.loaded = true;
      for (const id of running) {
        if (stoppedItems.has(id)) applyInterruption(id, null);
      }
      const pending = state.confirm;
      const shown = pending && list.find((x) => x && x.id === pending.id);
      if (!shown || !pending || displayName(shown) !== pending.name) state.confirm = null;
      pollSync(); emit();
      await Promise.all(leftQueue.filter((item) => !interruptionChecks.has(item.id)).map((item) => checkInterruption(item.id)));
      return true;
    }

    const onCreated = (item) => { if (watching && !(item && item.incognito)) refresh(); };
    const onChanged = (delta) => {
      if (!watching) return;
      refresh();
      if (!Number.isInteger(delta?.id)) return;
      if (delta.state || delta.canResume || delta.error || delta.filename || delta.danger || delta.url || delta.finalUrl) {
        const known = stoppedItems.has(delta.id) || interruptionChecks.has(delta.id);
        const mayAffectPage = historyReads.size && !delta.state;
        if (known || mayAffectPage || delta.state?.current === "interrupted" || delta.canResume?.current === true) {
          applyInterruption(delta.id, null);
          checkInterruption(delta.id);
          emit();
        } else {
          for (const read of historyReads) read.skip.add(delta.id);
        }
      }
    };
    const onErased = (id) => {
      if (!watching) return;
      applyInterruption(id, null);
      emit();
      refresh();
    };

    function sync() {
      const want = visible && !disposed && state.permission === "granted" && hasApi();
      if (want && !watching) {
        watching = true;
        chrome.downloads.onCreated?.addListener?.(onCreated);
        chrome.downloads.onChanged?.addListener?.(onChanged);
        chrome.downloads.onErased?.addListener?.(onErased);
        refresh({ history: true });
      } else if (!want && watching) {
        watching = false;
        listSeq += 1; histSeq += 1; // an answer still in flight is stale now
        clearHistory();
        chrome.downloads?.onCreated?.removeListener?.(onCreated);
        chrome.downloads?.onChanged?.removeListener?.(onChanged);
        chrome.downloads?.onErased?.removeListener?.(onErased);
        pollSync();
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
      setPermission(next);
    }

    function setPermission(next) {
      if (state.permission === "granted" && next !== "granted") resetSaveAsNotice();
      if (next !== "granted") { state.items = []; state.confirm = null; state.loaded = false; clearHistory(); }
      state.permission = next;
      sync(); emit();
    }

    function onPermissionRemoved(removed) {
      if (!visible || disposed) return;
      if (removed?.permissions?.includes("downloads")) {
        permSeq += 1;
        setPermission("missing");
      } else {
        refreshPermission();
      }
    }
    let permWatching = false;
    function watchPermission(on) {
      if (on === permWatching || !hasPermApi()) return;
      permWatching = on;
      const events = /** @type {any} */ (chrome.permissions);
      const listeners = /** @type {[string, any][]} */ ([["onAdded", refreshPermission], ["onRemoved", onPermissionRemoved]]);
      for (const [name, listener] of listeners) {
        if (on) events[name]?.addListener?.(listener);
        else events[name]?.removeListener?.(listener);
      }
    }

    function setVisible(next) {
      next = !!next && !disposed;
      if (next === visible) return;
      visible = next;
      if (visible) { watchPermission(true); refreshPermission(); }
      else { permSeq += 1; resetSaveAsNotice(); watchPermission(false); sync(); emit(); }
    }

    // request() must be the first call in the click handler so it keeps the user gesture.
    async function request() {
      if (state.requesting || !hasPermApi()) return;
      state.requesting = true;
      let granted = false;
      try { granted = (await chrome.permissions.request(PERMISSION)) === true; } catch (_) { granted = false; }
      state.requesting = false;
      say(granted ? "" : "허용하지 않아 진행 중인 다운로드를 보여 드리지 못합니다.", !granted);
      emit();
      await refreshPermission();
    }

    function resetSaveAsNotice() {
      saveAsRevision += 1;
      state.saveAsNotice = null;
    }

    function editSaveAsUrl() {
      resetSaveAsNotice();
      emit();
    }

    async function saveAs(value) {
      if (!watching || state.savingAs || typeof chrome.downloads?.download !== "function") return;
      const url = downloadUrl(value);
      if (!url) {
        state.saveAsNotice = { text: MESSAGES.invalidUrl, error: true, invalid: true };
        emit();
        return;
      }
      const revision = ++saveAsRevision;
      state.savingAs = true;
      state.saveAsNotice = null;
      emit();
      let started = false;
      try {
        const id = await chrome.downloads.download({ url, saveAs: true });
        started = Number.isInteger(id) && id >= 0;
      } catch (_) {
        // The API can reject on cancellation and does not guarantee stable error strings.
      } finally {
        state.savingAs = false;
        if (watching && revision === saveAsRevision) {
          state.saveAsNotice = { text: started ? MESSAGES.saveAsRequested : MESSAGES.saveAsNotStarted, error: false };
        }
        if (visible) emit();
      }
    }

    function askCancel(id) {
      const item = state.items.find((x) => x.id === id);
      if (!item || state.busy.has(id)) return;
      state.confirm = { id, name: displayName(item) };
      emit();
    }

    function dismissCancel() {
      if (!state.confirm) return;
      state.confirm = null;
      emit();
    }

    // Native state is read again right before the call; success is claimed only after it is read again after.
    async function act(kind, id, expectedName) {
      if (!watching || state.busy.has(id)) return;
      state.busy.add(id);
      say("");
      emit();
      const text = MESSAGES[kind];
      try {
        let before;
        try { before = await findDownload(id); }
        catch (_) { say(text.fail, true); return; }
        if (!watching) return;
        if (!isActive(before) || !before) say(MESSAGES.gone, true);
        else if (expectedName !== undefined && displayName(before) !== expectedName) say(MESSAGES.renamed, true);
        else if ((kind === "pause" && before.paused) || (kind === "resume" && !(before.paused && before.canResume))) say(MESSAGES.notAllowed, true);
        else {
          let failed = false;
          try { await chrome.downloads[kind](id); } catch (_) { failed = true; }
          let after = null, readable = true;
          try { after = await findDownload(id); } catch (_) { readable = false; }
          if (failed) say(text.fail, true);
          else if (!readable) say(text.unverified, true);
          else if (kind === "cancel" ? after?.state === "interrupted" && after.error === "USER_CANCELED" : (after && isActive(after) && after.paused === (kind === "pause"))) say(text.ok, false);
          else say(text.unverified, true);
        }
      } finally {
        state.busy.delete(id);
        if (watching) await refresh();
        emit();
      }
    }

    // Manual continuation of an interrupted transfer. Exact id and fresh state are read at click time;
    // success is claimed only when the native item is seen running again.
    async function resumeStopped(id) {
      if (!watching || state.busy.has(id)) return;
      const shown = state.interrupted.find((x) => x.id === id);
      if (!isResumable(shown)) return;
      const revision = histSeq;
      const current = () => watching && revision === histSeq;
      const expectedName = displayName(shown);
      state.busy.add(id);
      say("");
      emit();
      const text = MESSAGES.resume;
      try {
        let before;
        try { before = await findDownload(id); }
        catch (_) { if (current()) say(text.fail, true); return; }
        if (!current()) return;
        applyInterruption(id, before);
        if (!before) say(MESSAGES.gone, true);
        else if (!isResumable(before)) say(MESSAGES.stopped, true);
        else if (displayName(before) !== expectedName) say(MESSAGES.renamedResume, true);
        else {
          let failed = false;
          try { await chrome.downloads.resume(id); } catch (_) { failed = true; }
          let after = null, readable = true;
          for (let i = 0; i < VERIFY_TRIES && !failed && current(); i += 1) {
            try { after = await findDownload(id); readable = true; } catch (_) { readable = false; break; }
            if (!after || after.state !== "interrupted") break;
            if (i < VERIFY_TRIES - 1) await wait(VERIFY_MS);
          }
          if (!current()) return;
          if (readable && !failed) applyInterruption(id, after);
          if (failed) say(text.fail, true);
          else if (!readable) say(text.unverified, true);
          else if (after && ((after.state === "in_progress" && !after.paused) || after.state === "complete")) say(text.ok, false);
          else say(text.unverified, true);
        }
      } finally {
        state.busy.delete(id);
        if (current()) await refresh();
        emit();
      }
    }

    async function prepareRestart(id) {
      const shown = stoppedItems.get(id);
      if (!watching || !state.includeRestartable || !shown?.restartable || state.savingAs) return;
      const revision = ++saveAsRevision;
      const current = () => watching && state.includeRestartable && saveAsRevision === revision && stoppedItems.get(id) === shown;
      let raw;
      try { raw = await findRaw(id); }
      catch (_) { if (current()) { say(MESSAGES.historyFail, true); emit(); } return; }
      if (!current()) return;
      const fresh = normalize(raw);
      applyInterruption(id, fresh);
      if (!fresh?.restartable || fresh.started !== shown.started || fresh.name !== shown.name) {
        say("다운로드 기록이 바뀌었습니다. 목록에서 다시 선택하세요.", true);
      } else {
        say("");
        state.saveAsNotice = { text: "‘" + displayName(fresh) + "’ 파일을 처음부터 다시 받습니다. 주소를 확인하고 저장 방법을 선택하세요." };
        opts.onRestartUrl?.(downloadUrl(raw.url));
      }
      emit();
    }

    const pause = (id) => act("pause", id);
    const resume = (id) => act("resume", id);
    function confirmCancel(id) {
      const pending = state.confirm;
      if (!pending || pending.id !== id || state.busy.has(id)) return Promise.resolve();
      state.confirm = null; // a second click finds nothing to confirm
      return act("cancel", id, pending.name);
    }

    function dispose() {
      setVisible(false);
      disposed = true;
    }

    return { state, setVisible, request, refresh, moreHistory, setIncludeRestartable, prepareRestart, refreshPermission, editSaveAsUrl, saveAs, askCancel, dismissCancel, pause, resume, resumeStopped, confirmCancel, dispose };
  }

  function mount({ doc, chrome, win }) {
    const $ = (id) => doc.getElementById(id);
    const status = $("dq-status"), summary = $("dq-summary"), list = $("dq-list"), grant = $("dq-grant");
    const grantBox = $("dq-permission"), grantNote = $("dq-permission-note"), listBox = $("dq-active");
    const saveForm = $("dq-form"), saveUrl = $("dq-url"), saveButton = $("dq-save-as"), saveStatus = $("dq-save-status");
    const nativeLink = $("dq-native");
    const stoppedBox = $("dq-stopped"), stoppedSummary = $("dq-stopped-summary"), stoppedScope = $("dq-stopped-scope"), stoppedList = $("dq-stopped-list");
    const stoppedMore = $("dq-stopped-more"), includeRestartable = $("dq-show-restartable");
    let preparedUrl = false;
    const rows = new Map(), stoppedRows = new Map();

    const el = (tag, cls, text) => { const x = doc.createElement(tag); if (cls) x.className = cls; if (text !== undefined) x.textContent = text; return x; };
    const button = (cls, text, onClick) => { const b = el("button", "sync-button " + cls, text); b.type = "button"; b.addEventListener("click", onClick); return b; };

    function makeRow(id) {
      const li = el("li", "dq-item");
      const name = el("p", "dq-name");
      const info = el("p", "dq-info sync-muted");
      const bar = doc.createElement("progress");
      bar.className = "dq-bar"; bar.max = 1;
      const actions = el("div", "sync-actions");
      const pauseBtn = button("", "일시중지", () => ctrl.pause(id));
      const resumeBtn = button("", "이어받기", () => ctrl.resume(id));
      const cancelBtn = button("", "취소…", () => ctrl.askCancel(id));
      actions.appendChild(pauseBtn); actions.appendChild(resumeBtn); actions.appendChild(cancelBtn);
      const confirm = el("div", "dq-confirm");
      confirm.setAttribute("role", "alertdialog"); confirm.tabIndex = -1;
      const question = el("p", "dq-question");
      const confirmActions = el("div", "sync-actions");
      const keepBtn = button("", "계속 받기", () => { ctrl.dismissCancel(); cancelBtn.focus?.(); });
      const yesBtn = button("dq-danger", "", () => ctrl.confirmCancel(id));
      confirmActions.appendChild(keepBtn); confirmActions.appendChild(yesBtn);
      confirm.appendChild(question); confirm.appendChild(confirmActions);
      li.appendChild(name); li.appendChild(info); li.appendChild(bar); li.appendChild(actions); li.appendChild(confirm);
      return { li, name, info, bar, pauseBtn, resumeBtn, cancelBtn, confirm, question, yesBtn, confirmShown: false };
    }

    function makeStoppedRow(id) {
      const li = el("li", "dq-item");
      const name = el("p", "dq-name");
      const info = el("p", "dq-info sync-muted");
      const actions = el("div", "sync-actions");
      const action = button("", "", () => {
        if (action.dataset.action === "restart") ctrl.prepareRestart(id);
        else ctrl.resumeStopped(id);
      });
      actions.appendChild(action);
      li.appendChild(name); li.appendChild(info); li.appendChild(actions);
      return { li, name, info, action };
    }

    function paintStoppedRow(row, item, st) {
      const shown = displayName(item);
      row.name.textContent = shown;
      row.info.textContent = stopReason(item) + " · " + progressText(item);
      row.action.dataset.action = item.restartable ? "restart" : "resume";
      row.action.textContent = item.restartable ? "처음부터 다시 받기…" : "이어받기";
      row.action.disabled = st.busy.has(item.id) || (item.restartable && st.savingAs);
      row.action.setAttribute("aria-label", "‘" + shown + "’ " + row.action.textContent);
    }

    function syncRows(map, container, items, make, paint, st) {
      const wanted = new Set(items.map((x) => x.id));
      for (const [id, row] of map) if (!wanted.has(id)) { if (row.li.parentNode) row.li.parentNode.removeChild(row.li); map.delete(id); }
      items.forEach((item, index) => {
        let row = map.get(item.id);
        if (!row) { row = make(item.id); map.set(item.id, row); }
        paint(row, item, st);
        if (container.children[index] !== row.li) container.insertBefore(row.li, container.children[index] || null);
      });
    }

    function paintRow(row, item, st) {
      const shown = displayName(item);
      const busy = st.busy.has(item.id);
      row.name.textContent = shown;
      row.info.textContent = (item.paused ? "일시중지됨 · " : "받는 중 · ") + progressText(item);
      row.bar.hidden = item.total === null;
      if (item.total !== null) row.bar.value = Math.min(1, item.received / item.total);
      row.bar.setAttribute("aria-label", shown + " 진행률");
      row.pauseBtn.hidden = item.paused;
      row.resumeBtn.hidden = !item.paused || !item.canResume;
      row.pauseBtn.disabled = busy; row.resumeBtn.disabled = busy; row.cancelBtn.disabled = busy;
      row.pauseBtn.setAttribute("aria-label", "‘" + shown + "’ 일시중지");
      row.resumeBtn.setAttribute("aria-label", "‘" + shown + "’ 이어받기");
      row.cancelBtn.setAttribute("aria-label", "‘" + shown + "’ 다운로드 취소…");
      const asking = !!st.confirm && st.confirm.id === item.id;
      row.confirm.hidden = !asking;
      if (asking) {
        row.question.textContent = "‘" + st.confirm.name + "’ 다운로드를 취소할까요? 취소하면 이어받지 못할 수 있습니다.";
        row.yesBtn.textContent = "‘" + st.confirm.name + "’ 취소하기";
        if (!row.confirmShown) row.confirm.focus?.();
      }
      row.confirmShown = asking;
    }

    function render(st) {
      const granted = st.permission === "granted";
      includeRestartable.checked = st.includeRestartable;
      if (!st.includeRestartable && preparedUrl) { saveUrl.value = ""; preparedUrl = false; }
      grantBox.hidden = granted;
      saveButton.disabled = !granted || typeof chrome?.downloads?.download !== "function" || st.savingAs;
      const saveNotice = st.saveAsNotice;
      saveStatus.textContent = st.savingAs ? "다운로드를 요청하는 중입니다." : saveNotice?.text || "";
      saveUrl.setAttribute("aria-invalid", String(!!saveNotice?.invalid));
      if (saveNotice?.error) saveStatus.setAttribute("data-error", ""); else saveStatus.removeAttribute("data-error");
      listBox.hidden = !granted;
      stoppedBox.hidden = !granted;
      if (st.permission === "unavailable") {
        grantNote.textContent = "이 환경에서는 다운로드 목록을 쓸 수 없습니다. 아래 Chromium 다운로드 목록에서 확인하세요.";
      } else if (st.permission === "missing") {
        grantNote.textContent = "파일 주소에서 다운로드를 시작하거나 진행 중인 다운로드를 관리하려면 ‘다운로드’ 권한이 필요합니다.";
      } else {
        grantNote.textContent = "권한을 확인하는 중입니다.";
      }
      grant.hidden = st.permission !== "missing";
      grant.disabled = st.requesting;
      if (granted) {
        syncRows(rows, list, st.items, makeRow, paintRow, st);
        syncRows(stoppedRows, stoppedList, st.interrupted, makeStoppedRow, paintStoppedRow, st);
        stoppedSummary.textContent = !st.historyLoaded ? "중단된 다운로드를 확인하는 중입니다."
          : st.interrupted.length ? (st.includeRestartable ? "다시 받을 수 있는 다운로드 " : "이어받을 수 있는 중단된 다운로드 ") + st.interrupted.length + "개"
          : st.historyFailed ? MESSAGES.historyFail
          : st.includeRestartable ? "확인한 기록에 다시 받을 수 있는 다운로드가 없습니다."
          : st.historyCapped ? "지금까지 확인한 기록에 이어받을 수 있는 다운로드가 없습니다."
          : "이어받을 수 있는 중단된 다운로드가 없습니다.";
        stoppedScope.textContent = st.historyLoadingMore ? "이전 다운로드 기록을 확인하는 중입니다."
          : st.historyMoreFailed ? MESSAGES.olderHistoryFail
          : st.historyFailed && st.interrupted.length ? MESSAGES.historyFail
          : st.historyCapped ? "이전 다운로드 기록을 더 확인할 수 있습니다." : "";
        const showMore = st.historyCapped || st.historyFailed;
        if (!showMore && !stoppedMore.hidden && doc.activeElement === stoppedMore) stoppedSummary.focus();
        stoppedMore.hidden = !showMore;
        stoppedMore.textContent = st.historyCapped ? "이전 기록 더 보기" : "다시 확인";
        stoppedMore.setAttribute("aria-disabled", String(st.historyLoadingMore));
        summary.textContent = !st.loaded ? "목록을 불러오는 중입니다."
          : st.items.length ? "진행 중인 다운로드 " + st.items.length + "개" : "지금 받고 있는 파일이 없습니다.";
      } else {
        for (const [, row] of rows) if (row.li.parentNode) row.li.parentNode.removeChild(row.li);
        rows.clear();
        for (const [, row] of stoppedRows) if (row.li.parentNode) row.li.parentNode.removeChild(row.li);
        stoppedRows.clear();
        stoppedMore.hidden = true;
        summary.textContent = ""; stoppedSummary.textContent = ""; stoppedScope.textContent = "";
      }
      const notice = st.notice;
      status.textContent = notice ? notice.text : "";
      if (notice && notice.error) status.setAttribute("data-error", ""); else status.removeAttribute("data-error");
    }

    const ctrl = createController({ chrome, onChange: render, onRestartUrl(url) {
      saveUrl.value = url;
      preparedUrl = true;
      $("dq-prepare-status").textContent = "";
      saveUrl.focus();
    } });
    grant.addEventListener("click", () => { ctrl.request(); });
    saveUrl.addEventListener("input", () => { preparedUrl = false; ctrl.editSaveAsUrl(); });
    includeRestartable.addEventListener("change", () => ctrl.setIncludeRestartable(includeRestartable.checked));
    stoppedMore.addEventListener("click", ctrl.moreHistory);
    saveForm.addEventListener("submit", (event) => {
      event.preventDefault();
      ctrl.saveAs(saveUrl.value);
      if (ctrl.state.saveAsNotice?.invalid) saveUrl.focus();
    });
    nativeLink.addEventListener("click", () => { chrome.tabs.create({ url: "chrome://downloads/" }); });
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
    module.exports = { createController, leafName, normalize, formatBytes, progressText, isResumable, PERMISSION };
  } else {
    r.NaruDownloadFormat = Object.freeze({ leafName, formatBytes });
    mount({ doc: r.document, chrome: r.chrome, win: r });
  }
})(typeof globalThis !== "undefined" ? globalThis : this);
