// Previews visits from a chosen Chrome export or installed browser profile. The host lists
// profiles after a search click and reads only the profile the user explicitly previews.
// Preview rows stay in memory; only ordinary web URLs without credentials can be imported.
// Only chrome.history.getVisits (recheck) and chrome.history.addUrl (add) are used, after an explicit confirm.
// Chromium records the time of the addUrl call, not the original title, time or visit count.
(function (root) {
  "use strict";

  const r = /** @type {any} */ (root);

  const MAX_BYTES = 64 * 1024 * 1024;  // largest file read at all
  const MAX_ROWS = 200000;             // rows examined; later rows are only counted
  const MAX_URL = 8192;
  const MAX_TITLE = 300;
  const MAX_SELECT = 5000;             // addresses one confirmed run may add
  const PAGE = 100;                    // maximum preview rows in the DOM
  const DEBOUNCE_MS = 250;
  const LOCK_NAME = "naru-history-import";
  const MAX_MS = 8.64e15;

  const pad = (n) => String(n).padStart(2, "0");
  const stamp = (ms) => {
    const d = new Date(ms);
    return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
  };

  // "bad" (unparseable) | "skip" (not an ordinary http(s) address, or it carries user info) | { href }.
  function classifyUrl(raw) {
    if (typeof raw !== "string" || !raw || raw.length > MAX_URL) return "bad";
    let u;
    try { u = new URL(raw); } catch { return "bad"; }
    if (u.protocol !== "http:" && u.protocol !== "https:") return "skip";
    if (u.username || u.password) return "skip";
    return u.href.length <= MAX_URL ? { href: u.href } : "bad";
  }

  // Unix microseconds (number or digit string) to whole milliseconds, or null.
  function usecToMs(raw) {
    let n;
    if (typeof raw === "number") n = raw;
    else if (typeof raw === "string" && /^\d{1,20}$/.test(raw)) n = Number(raw);
    else return null;
    if (!Number.isFinite(n) || n <= 0) return null;
    const ms = Math.floor(n / 1000);
    return ms > 0 && ms <= MAX_MS ? ms : null;
  }

  // text -> { entries (newest first), stats } or { error }. Every field except url, title and time_usec is ignored.
  function parseExport(text, opts = {}) {
    const maxRows = opts.maxRows || MAX_ROWS;
    let data;
    try { data = JSON.parse(text); } catch { return { error: "JSON 파일로 읽지 못했습니다. Chrome 방문 기록 내보내기 파일인지 확인하세요." }; }
    const rows = data && typeof data === "object" && !Array.isArray(data) ? data["Browser History"] : undefined;
    if (!Array.isArray(rows)) return { error: "이 파일에서 \"Browser History\" 목록을 찾지 못했습니다. Google 데이터 이전의 Chrome 방문 기록 JSON을 고르세요." };
    return parseRows(rows, maxRows);
  }

  function parseRows(rows, maxRows = MAX_ROWS) {
    const stats = { total: rows.length, scanned: 0, valid: 0, omitted: 0, invalid: 0, duplicates: 0, overLimit: 0 };
    const map = new Map();
    for (let i = 0; i < rows.length; i += 1) {
      if (i >= maxRows) { stats.overLimit = rows.length - i; break; }
      stats.scanned += 1;
      const row = rows[i];
      if (!row || typeof row !== "object") { stats.invalid += 1; continue; }
      const c = classifyUrl(row.url);
      if (c === "bad") { stats.invalid += 1; continue; }
      if (c === "skip") { stats.omitted += 1; continue; }
      const ms = usecToMs(row.time_usec);
      if (ms === null) { stats.invalid += 1; continue; }
      const title = typeof row.title === "string" ? row.title.trim().slice(0, MAX_TITLE) : "";
      const prev = map.get(c.href);
      if (prev) {
        stats.duplicates += 1;
        if (ms > prev.ms) { prev.ms = ms; if (title) prev.title = title; }
        continue;
      }
      map.set(c.href, { url: c.href, title, ms });
    }
    const entries = [...map.values()].sort((a, b) => b.ms - a.ms);
    stats.valid = entries.length;
    return { entries, stats };
  }

  // One run at a time across extension pages when Web Locks exist; the per-address recheck covers the rest.
  async function withImportLock(locks, operation) {
    if (typeof locks?.request !== "function") return operation();
    return locks.request(LOCK_NAME, { ifAvailable: true }, (lock) => (lock ? operation() : null));
  }

  async function importVisit(historyApi, url) {
    const visits = await historyApi.getVisits({ url });
    if (!Array.isArray(visits)) throw new Error("Invalid visit list");
    if (visits.length) return "exists";
    await historyApi.addUrl({ url });
    return "added";
  }

  function mount(env) {
    const { doc, win, historyApi } = env;
    const locks = env.locks || null;
    const maxBytes = env.maxBytes || MAX_BYTES;
    const delay = env.debounceMs === undefined ? DEBOUNCE_MS : env.debounceMs;
    const el = (name) => doc.getElementById(`ht-${name}`);
    const fileInput = el("file"), status = el("status"), summary = el("summary"), filter = el("filter"),
      list = el("list"), pager = el("pager"), previous = el("previous"), next = el("next"),
      pageNumber = el("page"), go = el("go"), pageRange = el("range"), selAll = el("select-all"),
      deselectMatches = el("deselect-matches"), selNone = el("select-none"),
      count = el("count"), importBtn = el("import"), confirmBox = el("confirm"), confirmText = el("confirm-text"),
      confirmYes = el("confirm-yes"), confirmNo = el("confirm-cancel"), progress = el("progress"),
      progressText = el("progress-text"), stopBtn = el("stop"), retryBtn = el("retry"), clearBtn = el("clear"),
      tools = el("tools");
    if (!fileInput) return;

    const sourceScan = el("source-scan"), sourcePicker = el("source-picker"), sourceSelect = el("source"),
      sourcePreview = el("source-preview"), sourceCancel = el("source-cancel");
    const installedApi = env.installedApi || win.naruApi;
    const hasSourceControls = sourceScan && sourcePicker && sourceSelect && sourcePreview && sourceCancel;
    const canImport = !!historyApi && typeof historyApi.getVisits === "function" && typeof historyApi.addUrl === "function";
    let sources = new Map();
    let sourceOp = "";
    let entries = [];
    let view = [];                 // indices into entries matching the filter
    let page = 1;
    let selected = new Set();
    let finished = new Map();      // index -> "added" | "exists"
    let retryList = [];
    let seq = 0;                   // advances whenever a pending preview or source request becomes stale
    let running = false, stop = false, timer = null;

    const clear = (node) => { while (node.children.length) node.removeChild(node.children[0]); };
    function add(parent, tag, text, cls) {
      const node = doc.createElement(tag);
      node.textContent = text;
      if (cls) node.className = cls;
      parent.appendChild(node);
      return node;
    }
    function say(message, isError) {
      status.textContent = message;
      if (isError) { status.setAttribute("data-error", ""); status.setAttribute("role", "alert"); } else {
        status.removeAttribute("data-error");
        status.setAttribute("role", "status");
      }
    }

    function closeConfirm() {
      confirmBox.hidden = true;
      confirmText.textContent = "";
    }

    function sync() {
      const has = entries.length > 0;
      fileInput.disabled = running;
      filter.disabled = running || !has;
      const hasMatches = timer === null ? view.length > 0 : has;
      selAll.disabled = running || !hasMatches;
      deselectMatches.hidden = !filter.value.trim();
      deselectMatches.disabled = running || !hasMatches || !selected.size;
      selNone.disabled = running || !selected.size;
      importBtn.disabled = running || !selected.size || !canImport;
      confirmYes.disabled = running;
      confirmNo.disabled = running;
      clearBtn.disabled = running || (!has && !retryList.length);
      stopBtn.hidden = !running;
      retryBtn.hidden = running || !retryList.length || !canImport;
      progress.hidden = !running;
      tools.hidden = !has;
      previous.disabled = running || page <= 1;
      next.disabled = running || page * PAGE >= view.length;
      pageNumber.disabled = go.disabled = running;
      count.textContent = has ? `선택한 주소 ${selected.size}개 (한 번에 최대 ${MAX_SELECT}개)` : "";
      if (hasSourceControls) {
        sourceScan.disabled = running || sourceOp === "list" || typeof installedApi !== "function";
        sourceScan.setAttribute("aria-expanded", String(sources.size > 0));
        sourcePicker.hidden = !sources.size;
        sourceSelect.disabled = running;
        sourcePreview.disabled = running || sourceOp === "read" || !sources.has(sourceSelect.value);
        sourceCancel.hidden = !sources.size && !sourceOp;
        sourceCancel.disabled = running;
      }
    }

    function resetPreview() {
      seq += 1;
      sourceOp = "";
      if (timer !== null) { win.clearTimeout(timer); timer = null; }
      entries = []; view = []; page = 1; selected = new Set(); finished = new Map(); retryList = [];
      clear(list);
      pager.hidden = true;
      summary.textContent = "";
      progressText.textContent = "";
      filter.value = "";
      closeConfirm();
    }

    function resetSources() {
      sources.clear();
      if (!hasSourceControls) return;
      clear(sourceSelect);
      sourceSelect.value = "";
    }

    function renderList() {
      clear(list);
      const first = (page - 1) * PAGE;
      const limit = Math.min(first + PAGE, view.length);
      for (let n = first; n < limit; n += 1) {
        const idx = view[n], e = entries[idx];
        const li = doc.createElement("li");
        const label = add(li, "label", "", "ht-row");
        const box = doc.createElement("input");
        box.setAttribute("type", "checkbox");
        box.checked = selected.has(idx);
        const done = finished.get(idx);
        box.disabled = running || !!done;
        label.appendChild(box);
        const body = add(label, "span", "", "ht-body");
        add(body, "span", e.title || e.url, "hv-title");
        add(body, "span", e.url, "hv-url");
        add(body, "span", `원래 방문 ${stamp(e.ms)}` + (done === "added" ? " · 가져옴" : done === "exists" ? " · 이미 있음" : ""), "hv-meta");
        box.addEventListener("change", () => {
          closeConfirm();
          if (box.checked) {
            if (selected.size >= MAX_SELECT) { box.checked = false; say(`한 번에 ${MAX_SELECT}개까지만 선택할 수 있습니다.`, true); return; }
            selected.add(idx);
          } else selected.delete(idx);
          sync();
        });
        list.appendChild(li);
      }
      pager.hidden = view.length <= PAGE;
      pageNumber.max = String(Math.ceil(view.length / PAGE));
      pageNumber.value = String(page);
      pageRange.textContent = view.length ? `${first + 1}–${limit} / ${view.length}개` : "";
    }

    function goToPage(value) {
      if (running || !view.length) return;
      const number = Number(value);
      const pages = Math.ceil(view.length / PAGE);
      if (!Number.isInteger(number) || number < 1 || number > pages) {
        say(`1에서 ${pages} 사이의 페이지 번호를 입력해 주세요.`, true);
        pageNumber.focus();
        return;
      }
      closeConfirm();
      page = number;
      renderList();
      sync();
      say(`${pages}쪽 중 ${page}쪽입니다.`);
    }

    function applyFilter() {
      if (timer !== null) { win.clearTimeout(timer); timer = null; }
      closeConfirm();
      const q = filter.value.trim().normalize("NFC").toLowerCase();
      view = [];
      for (let i = 0; i < entries.length; i += 1) {
        const e = entries[i];
        if (!q || e.url.toLowerCase().includes(q) || e.title.normalize("NFC").toLowerCase().includes(q)) view.push(i);
      }
      page = 1;
      renderList();
      sync();
      if (entries.length) say(`가져올 수 있는 주소 ${view.length}개를 찾았습니다.`);
    }

    async function onFile() {
      const file = fileInput.files && fileInput.files[0];
      fileInput.value = "";
      if (running) return;
      resetPreview();
      resetSources();
      const mine = seq;
      sync();
      if (!file) { say("파일 선택을 취소했습니다. 아무것도 읽지 않았습니다."); return; }
      if (!Number.isFinite(file.size) || file.size > maxBytes) {
        say(`파일이 너무 큽니다. ${Math.floor(maxBytes / 1048576)}MB 이하의 JSON 파일만 읽을 수 있습니다.`, true);
        return;
      }
      say("파일을 읽는 중입니다. 이 기기 밖으로 보내지 않습니다.");
      let text;
      try { text = await file.text(); } catch {
        if (mine !== seq) return;
        say("파일을 읽지 못했습니다. 다시 선택해 주세요.", true);
        return;
      }
      if (mine !== seq) return;
      let parsed;
      try { parsed = parseExport(text); } catch { parsed = { error: "파일을 해석하지 못했습니다." }; }
      text = null;
      if (parsed.error) { say(parsed.error, true); return; }
      showPreview(parsed);
    }

    function showPreview(parsed, sourceLabel = "", truncated = false) {
      entries = parsed.entries;
      const s = parsed.stats;
      summary.textContent = (sourceLabel ? `${sourceLabel} · ` : "") +
        `확인한 항목 ${s.scanned}개 중 가져올 수 있는 주소 ${s.valid}개 · ` +
        `제외 ${s.omitted}개(http·https가 아니거나 로그인 정보가 들어 있음) · 형식 오류 ${s.invalid}개 · 중복 ${s.duplicates}개` +
        (s.overLimit ? ` · 한도(${MAX_ROWS}개) 초과로 확인하지 않음 ${s.overLimit}개` : "") +
        ". 기본으로 선택된 주소는 없습니다." + (truncated ? " 읽기 한도에 도달해 일부 방문 기록만 표시합니다." : "");
      if (!entries.length) {
        say(truncated ? "읽기 한도 내에서 가져올 수 있는 http·https 주소를 찾지 못했습니다."
          : "가져올 수 있는 http·https 주소가 없습니다.", true);
        sync();
        return;
      }
      applyFilter();
    }

    async function requestHistorySources(body, field) {
      const reply = await installedApi("POST", "/v1/history-sources", body);
      const message = reply?.json?.ok === false ? reply.json.error : null;
      // Only native user-facing Korean reasons are eligible. Exclude path separators,
      // drive prefixes, control characters, and other unexpected diagnostic text.
      if (typeof message === "string" && message.length <= 200 && /[가-힣]/.test(message) &&
          !/[^가-힣A-Za-z0-9 .,!()?·…‘’“”'-]/.test(message)) {
        return { error: message };
      }
      if (reply?.status !== 200 || reply.json?.ok === false || !Array.isArray(reply.json?.[field])) {
        throw new Error("Invalid history source response");
      }
      return { data: reply.json };
    }

    async function scanSources() {
      if (sourceScan.disabled) return;
      resetPreview();
      resetSources();
      fileInput.value = "";
      const mine = seq;
      sourceOp = "list";
      sync();
      say("이 PC의 브라우저 프로필을 찾는 중입니다.");
      try {
        const { data, error } = await requestHistorySources({ op: "list" }, "sources");
        if (mine !== seq) return;
        if (error) { say(error, true); return; }
        add(sourceSelect, "option", "프로필을 선택하세요").value = "";
        for (const source of data.sources) {
          if (typeof source?.id !== "string" || !source.id ||
              typeof source.label !== "string" || !source.label || sources.has(source.id)) continue;
          sources.set(source.id, source.label);
          add(sourceSelect, "option", source.label).value = source.id;
        }
        sourceSelect.value = "";
        const note = sources.size ? `프로필 ${sources.size}개를 찾았습니다. 프로필을 고른 뒤 미리보기 버튼을 누르세요.`
          : "기본 설치 위치에서 방문 기록이 있는 프로필을 찾지 못했습니다. JSON 파일을 선택할 수 있습니다.";
        say(note + (data.truncated ? " 검색 한도에 도달해 일부 프로필만 표시합니다." : ""));
      } catch {
        if (mine === seq) say("브라우저 프로필을 찾지 못했습니다. 다시 시도하거나 JSON 파일을 선택하세요.", true);
      } finally {
        if (mine === seq) {
          sourceOp = "";
          sync();
          if (doc.activeElement === sourceScan || doc.activeElement === doc.body) {
            (sources.size ? sourceSelect : sourceScan).focus();
          }
        }
      }
    }

    async function previewSource() {
      const id = sourceSelect.value;
      const label = sources.get(id);
      if (sourcePreview.disabled || !label) return;
      resetPreview();
      const mine = seq;
      sourceOp = "read";
      sync();
      say(`${label}의 방문 기록을 읽는 중입니다.`);
      try {
        const { data, error } = await requestHistorySources({ op: "read", id }, "rows");
        if (mine !== seq) return;
        if (error) { say(error, true); return; }
        showPreview(parseRows(data.rows), label, data.truncated === true);
      } catch {
        if (mine === seq) say("선택한 프로필의 방문 기록을 읽지 못했습니다. 다시 시도하거나 JSON 파일을 선택하세요.", true);
      } finally {
        if (mine === seq) {
          sourceOp = "";
          sync();
          if (doc.activeElement === sourcePreview || doc.activeElement === doc.body) {
            (entries.length ? filter : sourcePreview).focus();
          }
        }
      }
    }

    function settleFilter() {
      if (timer !== null) applyFilter();
    }

    function selectAll() {
      settleFilter();
      if (!view.length) return;
      closeConfirm();
      let capped = false;
      for (const idx of view) {
        if (finished.has(idx) || selected.has(idx)) continue;
        if (selected.size >= MAX_SELECT) { capped = true; break; }
        selected.add(idx);
      }
      renderList();
      sync();
      say(capped ? `한 번에 ${MAX_SELECT}개까지만 선택됩니다.` : `보이는 조건의 주소를 모두 선택했습니다.`);
    }
    function deselectFiltered() {
      settleFilter();
      closeConfirm();
      let removed = 0;
      for (const idx of view) {
        if (selected.delete(idx)) removed += 1;
      }
      renderList();
      sync();
      say(`검색 결과에서 주소 ${removed}개의 선택을 해제했습니다.`);
    }

    function selectNone() {
      closeConfirm();
      selected = new Set();
      renderList();
      sync();
      say("선택을 모두 해제했습니다.");
    }

    function requestImport() {
      if (running || !selected.size || !canImport) return;
      settleFilter();
      const outside = filter.value.trim()
        ? selected.size - view.reduce((count, idx) => count + Number(selected.has(idx)), 0) : 0;
      confirmText.textContent = `선택한 주소 ${selected.size}개를 이 프로필의 방문 기록에 추가합니다. ` +
        (outside ? `현재 검색 조건 밖의 주소 ${outside}개도 포함됩니다. ` : "") +
        "Chromium은 원래 방문 시각·제목·방문 횟수를 남기지 않고, 가져오는 지금 시각을 방문 시각으로 기록합니다(오래된 것부터 추가해 순서만 유지됩니다). " +
        "이미 방문 기록에 있는 주소는 건너뜁니다. 주소를 열거나 인터넷에 접속하지 않습니다.";
      confirmBox.hidden = false;
      confirmNo.focus();
    }

    async function work(order, out) {
      progress.setAttribute("max", String(order.length));
      for (let i = 0; i < order.length; i += 1) {
        if (stop) { out.left = order.slice(i); break; }
        const idx = order[i], url = entries[idx].url;
        try {
          const result = await importVisit(historyApi, url);
          if (result === "exists") out.existed += 1;
          else out.added += 1;
          finished.set(idx, result);
          selected.delete(idx);
        } catch { out.failed.push(idx); }
        progress.setAttribute("value", String(i + 1));
        if ((i + 1) % 10 === 0 || i + 1 === order.length) progressText.textContent = `${i + 1}/${order.length}개 처리 중…`;
      }
      return out;
    }

    async function runImport(indices) {
      if (running || !indices.length) return;
      // Chronological: oldest original visit first; ties keep list order.
      const order = [...indices].sort((a, b) => entries[a].ms - entries[b].ms || a - b);
      running = true; stop = false;
      renderList();
      closeConfirm();
      progress.setAttribute("value", "0");
      progressText.textContent = `0/${order.length}개 처리 중…`;
      say("방문 기록에 추가하는 중입니다. 이 페이지를 닫지 마세요.");
      sync();
      const out = { added: 0, existed: 0, failed: [], left: [] };
      let result;
      try { result = await withImportLock(locks, () => work(order, out)); } catch { result = undefined; }
      running = false;
      if (out.added) env.onAdded?.();
      if (result === null) {
        say("다른 방문 기록 가져오기가 진행 중입니다. 끝난 뒤 다시 시도해 주세요. 아무것도 추가하지 않았습니다.", true);
        retryList = order;
      } else if (result === undefined) {
        say("가져오기를 시작하지 못했습니다. 다시 시도해 주세요.", true);
        retryList = order;
      } else {
        retryList = [...out.failed, ...out.left];
        const parts = [`추가 ${out.added}개`, `이미 있어 건너뜀 ${out.existed}개`, `실패 ${out.failed.length}개`];
        if (out.left.length) parts.push(`중단으로 남은 주소 ${out.left.length}개`);
        say(`${out.left.length ? "중단됨" : "완료"}: ${parts.join(" · ")}.` +
          (retryList.length ? " 남은 주소는 \"다시 시도\"로 이어서 할 수 있고, 이미 추가된 주소는 다시 추가하지 않습니다." : ""), out.failed.length > 0);
      }
      progressText.textContent = "";
      renderList();
      sync();
    }

    fileInput.addEventListener("change", onFile);
    fileInput.addEventListener("cancel", () => {
      if (running) return;
      resetPreview();
      resetSources();
      fileInput.value = "";
      sync();
      say("파일 선택을 취소했습니다.");
    });
    if (hasSourceControls) {
      sourceScan.addEventListener("click", scanSources);
      sourceSelect.addEventListener("change", () => {
        if (running) return;
        resetPreview();
        sync();
        say(sources.has(sourceSelect.value) ? "선택한 프로필을 미리 볼 수 있습니다." : "프로필을 선택하세요.");
      });
      sourcePreview.addEventListener("click", previewSource);
      sourceCancel.addEventListener("click", () => {
        if (running) return;
        resetPreview();
        resetSources();
        sync();
        say("브라우저 프로필 선택을 닫았습니다.");
        sourceScan.focus();
      });
    }
    filter.addEventListener("input", () => {
      closeConfirm();
      if (timer !== null) win.clearTimeout(timer);
      timer = win.setTimeout(() => { timer = null; applyFilter(); }, delay);
      sync();
    });
    filter.addEventListener("keydown", (e) => { if (e.key === "Enter") { e.preventDefault(); applyFilter(); } });
    previous.addEventListener("click", () => goToPage(page - 1));
    next.addEventListener("click", () => goToPage(page + 1));
    go.addEventListener("click", () => goToPage(pageNumber.value));
    pageNumber.addEventListener("keydown", (event) => {
      if (event.key === "Enter" && !event.isComposing) { event.preventDefault(); goToPage(pageNumber.value); }
    });
    selAll.addEventListener("click", selectAll);
    deselectMatches.addEventListener("click", deselectFiltered);
    selNone.addEventListener("click", selectNone);
    importBtn.addEventListener("click", requestImport);
    confirmNo.addEventListener("click", () => { closeConfirm(); say("가져오기를 취소했습니다. 아무것도 추가하지 않았습니다."); importBtn.focus(); });
    confirmYes.addEventListener("click", () => {
      if (running || !confirmText.textContent || !selected.size) return;
      return runImport([...selected]);
    });
    stopBtn.addEventListener("click", () => { stop = true; say("현재 주소까지 처리한 뒤 멈춥니다."); });
    retryBtn.addEventListener("click", () => {
      const again = retryList.filter((idx) => !finished.has(idx));
      return runImport(again);
    });
    clearBtn.addEventListener("click", () => {
      if (running) return;
      resetPreview();
      fileInput.value = "";
      sync();
      say("불러온 목록을 지웠습니다.");
    });
    win.addEventListener("pagehide", () => {
      if (running) { stop = true; return; }
      resetPreview();
      resetSources();
      fileInput.value = "";
      sync();
      say("");
    });

    if (!canImport) say("이 환경에서는 방문 기록 가져오기를 사용할 수 없습니다. 파일을 골라 미리 볼 수만 있습니다.");
    sync();
  }

  const api = { parseExport, parseRows, classifyUrl, usecToMs, importVisit, withImportLock, mount, LOCK_NAME,
    limits: { MAX_BYTES, MAX_ROWS, MAX_SELECT, PAGE } };
  if (typeof module === "object" && module.exports) {
    module.exports = api;
  } else {
    r.NaruHistoryTransfer = api;
    if (r.document?.getElementById("ht-file") && r.chrome?.history) {
      mount({ doc: r.document, win: r, historyApi: r.chrome.history, locks: r.navigator?.locks,
        onAdded: () => r.document.dispatchEvent(new Event("naru-history-imported")) });
    }
  }
})(typeof globalThis !== "undefined" ? globalThis : this);
