// Background downloads that keep running with Windows after the browser closes. This page only talks to the
// native host route below with a fixed set of named operations. It never starts a download by itself:
// every change needs a trusted click. Addresses are validated, sent once and never stored or logged here;
// cookies are not read, and no permission is requested. The list is read when the page is shown and
// re-read a bounded number of times while a transfer is active and the page is visible.
/** @param {any} root */
(function (root) {
  "use strict";

  const r = /** @type {any} */ (root);
  const nodeRequire = typeof require === "function" ? require : null;
  const handoff = typeof module === "object" && module.exports && nodeRequire
    ? nodeRequire("./download-handoff.js") : (r.NaruDownloadHandoff || {});
  const { checkUrl, URL_ERRORS } = handoff;
  const ENDPOINT = "https://naru-api.localhost/v1/durable-downloads";
  const POLL_MS = 2000;
  const MAX_POLLS = 90; // three minutes without a change, while the page is visible
  const MAX_ITEMS = 100;
  const MAX_NAME = 120;
  const REQUEST_TIMEOUT_MS = 30000;
  const LIST_TIMEOUT_MS = 10000;

  const STATES = ["queued", "receiving", "retrying", "paused", "ready", "error", "unavailable"];
  const ACTIVE = ["queued", "receiving", "retrying"];
  const STATE_TEXT = {
    queued: "대기 중",
    receiving: "받는 중",
    retrying: "연결이 끊겨 다시 시도하는 중",
    paused: "일시중지됨",
    ready: "다 받음 · 저장할 수 있음",
    error: "받지 못함",
    unavailable: "지금은 확인할 수 없음",
  };

  const MESSAGES = {
    name: {
      empty: "파일 이름을 입력하세요.",
      long: "파일 이름이 너무 깁니다.",
      path: "폴더 경로 없이 파일 이름만 쓸 수 있습니다. / \\ : * ? \" < > | 는 쓸 수 없습니다.",
      control: "파일 이름에 제어 문자나 방향 문자가 있습니다.",
      edge: "파일 이름은 공백이나 마침표로 시작하거나 끝날 수 없습니다.",
      reserved: "Windows가 예약한 이름이라 쓸 수 없습니다.",
    },
    listFail: "목록을 확인하지 못했습니다. 잠시 후 ‘목록 새로 확인’을 눌러 보세요.",
    network: "나루에 연결하지 못했습니다. 아무것도 바뀌지 않았을 수 있으니 목록을 새로 확인하세요.",
    unexpected: "나루가 예상하지 못한 응답을 보냈습니다.",
    refused: "요청을 처리하지 못했습니다.",
    started: "받기를 시작했습니다. 브라우저를 닫아도 Windows에서 계속 받습니다.",
    pause: "일시중지했습니다.",
    resume: "이어받기를 시작했습니다.",
    save: "저장을 마쳤습니다.",
    remove: "목록에서 지웠습니다.",
    gone: "이 항목은 이미 사라져서 아무것도 하지 않았습니다.",
    notAllowed: "지금 상태에서는 이 동작을 할 수 없어 아무것도 하지 않았습니다.",
    pollStopped: "자동 확인을 멈췄습니다. 계속 확인하려면 ‘목록 새로 확인’을 누르세요.",
  };

  // ---- validation (browser side; the native side checks again) ----

  // Returns null when the name is a plain Windows-safe basename, otherwise a key of MESSAGES.name.
  function checkName(raw) {
    if (typeof raw !== "string" || !raw) return "empty";
    if (raw.length > MAX_NAME) return "long";
    if (/[\u0000-\u001f\u007f-\u009f‪-‮⁦-⁩]/.test(raw)) return "control";
    if (/[\\/:*?"<>|]/.test(raw) || raw === "." || raw === "..") return "path";
    if (/^[\s.]|[\s.]$/.test(raw)) return "edge";
    if (/^(con|prn|aux|nul|com[1-9]|lpt[1-9])(\..*)?$/i.test(raw)) return "reserved";
    return null;
  }

  // The last path segment of an acceptable address, or "" when it is not a safe name.
  function suggestName(rawUrl) {
    if (checkUrl(rawUrl) !== null) return "";
    let segment;
    try {
      const parts = new URL(String(rawUrl).trim()).pathname.split("/").filter(Boolean);
      segment = parts.length ? parts[parts.length - 1] : "";
      segment = decodeURIComponent(segment);
    } catch (_) { return ""; }
    return checkName(segment) === null ? segment : "";
  }

  // ---- reply handling ----

  function formatBytes(bytes) {
    if (!Number.isFinite(bytes) || bytes < 0) return "";
    const units = ["B", "KB", "MB", "GB", "TB"];
    let value = bytes, unit = 0;
    while (value >= 1024 && unit < units.length - 1) { value /= 1024; unit += 1; }
    return (unit === 0 || value >= 100 ? Math.round(value) : Math.round(value * 10) / 10) + " " + units[unit];
  }

  function progressText(item) {
    const got = formatBytes(item.received);
    if (item.state === "ready") return item.total === null ? got : formatBytes(item.total);
    return item.total === null ? got + " 받음 (전체 크기 알 수 없음)" : got + " / " + formatBytes(item.total);
  }

  const displayName = (item) => item.name || "이름을 알 수 없는 파일";
  const isActive = (item) => !!item && ACTIVE.includes(item.state);
  const text200 = (v) => (typeof v === "string" && v.trim() ? v.trim().slice(0, 200) : "");

  function normalizeItem(raw) {
    if (!raw || typeof raw !== "object") return null;
    const id = raw.id;
    if (!((typeof id === "string" && id && id.length <= 200) || Number.isSafeInteger(id))) return null;
    const total = typeof raw.total === "number" && Number.isFinite(raw.total) && raw.total > 0 ? raw.total : null;
    const received = typeof raw.received === "number" && Number.isFinite(raw.received) && raw.received >= 0 ? raw.received : 0;
    return {
      id,
      name: typeof raw.name === "string" ? raw.name.slice(0, 260) : "",
      state: STATES.includes(raw.state) ? raw.state : "unavailable",
      detail: text200(raw.detail),
      received,
      total,
    };
  }

  // {ok, items|null, text, hostReplied}. A shape the host should never send is a failure, not a success.
  function parseReply(raw) {
    if (!raw || typeof raw !== "object" || typeof raw.ok !== "boolean") {
      return { ok: false, items: null, text: MESSAGES.unexpected, hostReplied: false };
    }
    let items = null;
    if (Array.isArray(raw.items)) {
      const seen = new Set();
      items = [];
      for (const entry of raw.items.slice(0, MAX_ITEMS)) {
        const item = normalizeItem(entry);
        if (item && !seen.has(item.id)) { seen.add(item.id); items.push(item); }
      }
    }
    const text = raw.ok ? text200(raw.message) : (text200(raw.error) || text200(raw.message) || MESSAGES.refused);
    return { ok: raw.ok, items, text, hostReplied: true };
  }

  // The default transport: one POST to the native route, no cookies, never cached. The JSON body carries
  // only the named operation. Resolves to the parsed JSON reply; rejects when the host cannot be reached.
  function createRequest(doFetch, timeoutMs) {
    return async function request(body, kind) {
      const controller = typeof AbortController === "function" ? new AbortController() : null;
      const limit = kind === "save" ? 0 : (kind === "list" ? LIST_TIMEOUT_MS : timeoutMs || REQUEST_TIMEOUT_MS);
      const timer = controller && limit > 0 ? setTimeout(() => controller.abort(), limit) : null;
      try {
        const response = await doFetch(ENDPOINT, {
          method: "POST",
          cache: "no-store",
          credentials: "omit",
          headers: { "content-type": "application/json" },
          body: JSON.stringify(body),
          ...(controller ? { signal: controller.signal } : {}),
        });
        let json = null;
        try { json = await response.json(); } catch (_) { json = null; }
        return json;
      } finally {
        if (timer !== null) clearTimeout(timer);
      }
    };
  }

  // ---- controller ----

  // `request(body, kind)` is injected so tests (and the page) never touch a real network.
  // Every mutation needs `trusted === true`, which the page passes only for a real user click.
  function createController(opts) {
    const request = opts.request;
    const onChange = opts.onChange || (() => {});
    const setTimer = opts.setInterval || ((fn, ms) => setInterval(fn, ms));
    const clearTimer = opts.clearInterval || ((id) => clearInterval(id));
    /** @type {{
     *    items: any[],
     *    loaded: boolean,
     *    failed: boolean,
     *    notice: { text: string, error: boolean } | null,
     *    busy: Set<number>,
     *    formBusy: boolean,
     *    confirm: { id: number, name: string } | null,
     *    fieldErrors: { url: string, name: string },
     *    pollStopped: boolean,
     *    refreshing: boolean,
     * }} */
    const state = {
      items: [], loaded: false, failed: false, notice: null, busy: new Set(), formBusy: false,
      confirm: null, fieldErrors: { url: "", name: "" }, pollStopped: false, refreshing: false,
    };

    let visible = false, disposed = false;
    let epoch = 0, ticket = 0, applied = 0, listingEpoch = -1;
    let timer = null, polls = 0;

    const emit = () => { if (!disposed) onChange(state); };
    const say = (text, error) => { state.notice = text ? { text, error: !!error } : null; };

    function pollSync() {
      const want = visible && !disposed && state.items.some(isActive) && polls < MAX_POLLS;
      if (want && timer === null) {
        timer = setTimer(() => {
          if (!visible || disposed) return;
          polls += 1;
          if (polls >= MAX_POLLS) state.pollStopped = true; // this is the last automatic check
          refresh({ auto: true });
          if (state.pollStopped) { pollSync(); emit(); }
        }, POLL_MS);
      }
      if (!want && timer !== null) { clearTimer(timer); timer = null; }
    }

    function resetPolls() { polls = 0; state.pollStopped = false; }

    // The newest answer wins: an older snapshot that arrives later is dropped.
    function applyItems(items, mine) {
      if (mine < applied) return;
      applied = mine;
      if (items.some(item => {
        if (!isActive(item)) return false;
        const prior = state.items.find(old => old.id === item.id);
        return !prior || prior.received !== item.received || prior.state !== item.state;
      })) resetPolls();
      state.items = items;
      state.loaded = true;
      state.failed = false;
      if (!items.some(isActive)) state.pollStopped = false;
      const pending = state.confirm;
      const shown = pending && items.find((x) => x.id === pending.id);
      if (!shown || !pending || displayName(shown) !== pending.name) state.confirm = null;
    }

    async function call(body, kind) {
      try {
        return parseReply(await request(body, kind));
      } catch (_) {
        return { ok: false, items: null, text: MESSAGES.network, hostReplied: false };
      }
    }

    async function refresh(options) {
      if (!visible || disposed || listingEpoch === epoch) return false;
      const mineEpoch = epoch, mine = ++ticket;
      listingEpoch = mineEpoch;
      if (!(options && options.auto)) { resetPolls(); state.refreshing = true; emit(); }
      const reply = await call({ action: "list" }, "list");
      if (listingEpoch === mineEpoch) listingEpoch = -1;
      if (mineEpoch !== epoch || !visible || disposed) return false; // the page was left meanwhile
      state.refreshing = false;
      if (mine < applied) { emit(); return false; }
      if (reply.ok && reply.items) {
        applyItems(reply.items, mine);
        if (!(options && (options.auto || options.keepNotice))) say("");
      } else {
        applied = mine;
        state.items = []; state.confirm = null; state.loaded = true; state.failed = true;
        say(reply.hostReplied && !reply.ok && reply.text ? reply.text : MESSAGES.listFail, true);
      }
      pollSync(); emit();
      return reply.ok;
    }

    function setVisible(next) {
      next = !!next && !disposed;
      if (next === visible) return;
      visible = next;
      epoch += 1; // answers still in flight for the previous view are stale now
      listingEpoch = -1;
      if (visible) { resetPolls(); refresh(); }
      else { state.refreshing = false; pollSync(); }
    }

    // After a mutation the host answered: use its list when it sent one, otherwise read the list once.
    // A list read that started before this reply is older than the change and must not overwrite it.
    async function settle(reply, okText, mineEpoch) {
      if (mineEpoch !== epoch || disposed) return;
      say(reply.ok ? (reply.text || okText) : reply.text, !reply.ok);
      const mine = ++ticket;
      if (reply.items) applyItems(reply.items, mine);
      else if (reply.hostReplied) { applied = mine; listingEpoch = -1; }
      if (reply.ok) resetPolls();
      pollSync(); emit();
      if (!reply.items && reply.hostReplied) await refresh({ keepNotice: true });
    }

    // Form: validate, then one start request. Resolves {ok} so the page can clear the fields after success.
    async function start(input, trusted) {
      if (trusted !== true || !visible || disposed || state.formBusy) return { ok: false };
      const urlKey = checkUrl(input && input.url), nameKey = checkName(input && input.name);
      state.fieldErrors = { url: urlKey ? URL_ERRORS[urlKey] : "", name: nameKey ? MESSAGES.name[nameKey] : "" };
      if (urlKey || nameKey) { say(""); emit(); return { ok: false, invalid: true }; }
      const url = new URL(String(input.url).trim()).href, name = input.name;
      state.formBusy = true;
      say("");
      emit();
      const mineEpoch = epoch;
      let reply;
      try { reply = await call({ action: "start", url, name }, "start"); }
      finally { state.formBusy = false; }
      if (mineEpoch !== epoch || disposed) return { ok: false };
      await settle(reply, MESSAGES.started, mineEpoch);
      return { ok: reply.ok };
    }

    const allowed = {
      pause: (item) => isActive(item),
      resume: (item) => item.state === "paused" || item.state === "error",
      save: (item) => item.state === "ready",
      remove: () => true,
    };

    async function act(kind, id, trusted) {
      if (trusted !== true || !visible || disposed || state.busy.has(id) || !allowed[kind]) return false;
      const item = state.items.find((x) => x.id === id);
      if (!item) { say(MESSAGES.gone, true); emit(); return false; }
      if (!allowed[kind](item)) { say(MESSAGES.notAllowed, true); emit(); return false; }
      state.busy.add(id);
      say("");
      emit();
      const mineEpoch = epoch;
      let reply;
      try { reply = await call({ action: kind, id }, kind); }
      finally { state.busy.delete(id); }
      if (mineEpoch !== epoch || disposed) return false;
      await settle(reply, MESSAGES[kind], mineEpoch);
      return reply.ok;
    }

    function askRemove(id) {
      const item = state.items.find((x) => x.id === id);
      if (!item || state.busy.has(id)) return;
      state.confirm = { id, name: displayName(item) };
      emit();
    }

    function dismissRemove() {
      if (!state.confirm) return;
      state.confirm = null;
      emit();
    }

    function confirmRemove(id, trusted) {
      const pending = state.confirm;
      if (!pending || pending.id !== id || state.busy.has(id)) return Promise.resolve(false);
      state.confirm = null; // a second click finds nothing to confirm
      return act("remove", id, trusted);
    }

    function dispose() {
      setVisible(false);
      disposed = true;
    }

    return {
      state, setVisible, refresh,
      start,
      pause: (id, trusted) => act("pause", id, trusted),
      resume: (id, trusted) => act("resume", id, trusted),
      save: (id, trusted) => act("save", id, trusted),
      askRemove, dismissRemove, confirmRemove, dispose,
    };
  }

  // ---- page ----

  // `request` and `trusted` can be injected for tests; the page uses fetch and Event.isTrusted.
  /** @param {{ doc: any, win?: any, request?: any, trusted?: any }} options */
  function mount({ doc, win, request, trusted }) {
    const $ = (id) => doc.getElementById(id);
    const urlInput = $("dd-url"), nameInput = $("dd-name"), startBtn = $("dd-start"), form = $("dd-form");
    const urlError = $("dd-url-error"), nameError = $("dd-name-error");
    const list = $("dd-list"), summary = $("dd-summary"), status = $("dd-status"), refreshBtn = $("dd-refresh");
    const isTrusted = trusted || ((event) => !!event && event.isTrusted === true);
    const send = request || createRequest((...args) => r.fetch(...args));
    const rows = new Map();
    let nameEdited = false, acceptDraft = true;

    const el = (tag, cls, text) => { const x = doc.createElement(tag); if (cls) x.className = cls; if (text !== undefined) x.textContent = text; return x; };
    const button = (cls, text, onClick) => { const b = el("button", "sync-button " + cls, text); b.type = "button"; b.addEventListener("click", onClick); return b; };

    function makeRow(id) {
      const li = el("li", "dq-item");
      const name = el("p", "dq-name");
      const info = el("p", "dq-info sync-muted");
      const bar = doc.createElement("progress");
      bar.className = "dq-bar"; bar.max = 1;
      const actions = el("div", "sync-actions");
      const pauseBtn = button("", "일시중지", (e) => ctrl.pause(id, isTrusted(e)));
      const resumeBtn = button("", "이어받기", (e) => ctrl.resume(id, isTrusted(e)));
      const saveBtn = button("sync-primary", "폴더에 저장…", (e) => ctrl.save(id, isTrusted(e)));
      const removeBtn = button("", "목록에서 지우기…", () => ctrl.askRemove(id));
      for (const b of [pauseBtn, resumeBtn, saveBtn, removeBtn]) actions.appendChild(b);
      const confirm = el("div", "dq-confirm");
      confirm.setAttribute("role", "alertdialog"); confirm.tabIndex = -1;
      const question = el("p", "dq-question");
      const confirmActions = el("div", "sync-actions");
      const keepBtn = button("", "그대로 두기", () => { ctrl.dismissRemove(); if (removeBtn.focus) removeBtn.focus(); });
      const yesBtn = button("dq-danger", "", (e) => ctrl.confirmRemove(id, isTrusted(e)));
      confirmActions.appendChild(keepBtn); confirmActions.appendChild(yesBtn);
      confirm.appendChild(question); confirm.appendChild(confirmActions);
      for (const part of [name, info, bar, actions, confirm]) li.appendChild(part);
      return { li, name, info, bar, pauseBtn, resumeBtn, saveBtn, removeBtn, confirm, question, yesBtn, confirmShown: false };
    }

    function paintRow(row, item, st) {
      const shown = displayName(item);
      const busy = st.busy.has(item.id);
      row.name.textContent = shown;
      row.info.textContent = [STATE_TEXT[item.state], item.detail, item.state === "error" || item.state === "unavailable" ? "" : progressText(item)].filter(Boolean).join(" · ");
      const showBar = isActive(item) || item.state === "paused";
      row.bar.hidden = !showBar || item.total === null;
      if (item.total !== null) row.bar.value = Math.min(1, item.received / item.total);
      row.bar.setAttribute("aria-label", shown + " 진행률");
      row.pauseBtn.hidden = !isActive(item);
      row.resumeBtn.hidden = item.state !== "paused" && item.state !== "error";
      row.resumeBtn.textContent = item.state === "error" ? "다시 시도" : "이어받기";
      row.saveBtn.hidden = item.state !== "ready";
      for (const b of [row.pauseBtn, row.resumeBtn, row.saveBtn, row.removeBtn]) b.disabled = busy;
      row.pauseBtn.setAttribute("aria-label", "‘" + shown + "’ 일시중지");
      row.resumeBtn.setAttribute("aria-label", "‘" + shown + "’ " + row.resumeBtn.textContent);
      row.saveBtn.setAttribute("aria-label", "‘" + shown + "’ 폴더에 저장…");
      row.removeBtn.setAttribute("aria-label", "‘" + shown + "’ 목록에서 지우기…");
      const asking = !!st.confirm && st.confirm.id === item.id;
      row.confirm.hidden = !asking;
      if (asking) {
        row.question.textContent = "‘" + st.confirm.name + "’을(를) 목록에서 지울까요? 나루가 보관 중인 임시 파일이 사라집니다. 이미 폴더에 저장한 복사본은 그대로 남습니다.";
        row.yesBtn.textContent = "‘" + st.confirm.name + "’ 지우기";
        row.yesBtn.disabled = busy;
        if (!row.confirmShown && row.confirm.focus) row.confirm.focus();
      }
      row.confirmShown = asking;
    }

    function setError(node, text) {
      node.textContent = text;
      if (text) node.setAttribute("data-error", ""); else node.removeAttribute("data-error");
    }

    function render(st) {
      const wanted = new Set(st.items.map((x) => x.id));
      for (const [id, row] of rows) if (!wanted.has(id)) { if (row.li.parentNode) row.li.parentNode.removeChild(row.li); rows.delete(id); }
      st.items.forEach((item, index) => {
        let row = rows.get(item.id);
        if (!row) { row = makeRow(item.id); rows.set(item.id, row); }
        paintRow(row, item, st);
        if (list.children[index] !== row.li) list.insertBefore(row.li, list.children[index] || null);
      });
      summary.textContent = st.failed ? "목록을 보여 드리지 못했습니다."
        : !st.loaded ? "목록을 불러오는 중입니다."
        : st.items.length ? "백그라운드 다운로드 " + st.items.length + "개" + (st.items.some(isActive) && !st.pollStopped ? " · 진행 상황을 자동으로 확인합니다." : "")
        : "백그라운드로 받는 파일이 없습니다. 위에서 주소를 넣고 시작해 보세요.";
      startBtn.disabled = st.formBusy;
      urlInput.disabled = st.formBusy; nameInput.disabled = st.formBusy;
      refreshBtn.disabled = st.refreshing;
      setError(urlError, st.fieldErrors.url);
      setError(nameError, st.fieldErrors.name);
      if (urlInput.setAttribute) { if (st.fieldErrors.url) urlInput.setAttribute("aria-invalid", "true"); else urlInput.removeAttribute("aria-invalid"); }
      if (nameInput.setAttribute) { if (st.fieldErrors.name) nameInput.setAttribute("aria-invalid", "true"); else nameInput.removeAttribute("aria-invalid"); }
      const notice = st.notice || (st.pollStopped ? { text: MESSAGES.pollStopped, error: false } : null);
      status.textContent = notice ? notice.text : "";
      if (notice && notice.error) status.setAttribute("data-error", ""); else status.removeAttribute("data-error");
    }

    const ctrl = createController({ request: send, onChange: render });

    urlInput.addEventListener("input", () => {
      acceptDraft = false;
      if (!nameEdited) nameInput.value = suggestName(urlInput.value);
    });
    nameInput.addEventListener("input", () => {
      acceptDraft = false;
      nameEdited = nameInput.value !== "";
    });
    form.addEventListener("submit", (e) => { e.preventDefault(); }); // only the button below can start a transfer
    startBtn.addEventListener("click", async (e) => {
      const trustedClick = isTrusted(e);
      if (trustedClick) acceptDraft = false;
      const result = await ctrl.start({ url: urlInput.value, name: nameInput.value }, trustedClick);
      if (result && result.ok) { // the address is not kept
        urlInput.value = ""; nameInput.value = ""; nameEdited = false;
        if (urlInput.focus) urlInput.focus();
      }
    });
    refreshBtn.addEventListener("click", () => { ctrl.refresh(); });

    const sync = () => ctrl.setVisible(doc.visibilityState !== "hidden");
    doc.addEventListener("visibilitychange", sync);
    if (win && typeof win.addEventListener === "function") {
      win.addEventListener("pagehide", () => { acceptDraft = false; ctrl.setVisible(false); });
      win.addEventListener("pageshow", sync);
    }
    render(ctrl.state);
    sync();
    handoff.receiveDraft(win).then((url) => {
      if (!url || !acceptDraft || urlInput.value || nameInput.value) return;
      urlInput.value = url;
      nameInput.value = suggestName(url);
    });
    return ctrl;
  }

  if (typeof module === "object" && module.exports) {
    module.exports = {
      createController, createRequest, mount, checkUrl, checkName, suggestName, parseReply, normalizeItem,
      formatBytes, progressText, ENDPOINT, MAX_POLLS, POLL_MS,
    };
  } else {
    mount({ doc: r.document, win: r });
  }
})(typeof globalThis !== "undefined" ? globalThis : this);
