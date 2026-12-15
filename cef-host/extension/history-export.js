// Local export of displayed addresses or every address matching the applied search, as the Chrome-style JSON that
// history-transfer.js previews: {"Browser History":[{url,title,time_usec}]}.
// Only visits inside the applied interval are kept. Building and previewing read history and write nothing; the file is created
// only by the separate explicit download click. No network, nothing persisted, no new permission.
(function (root) {
  "use strict";

  const r = /** @type {any} */ (root);

  const MAX_URLS = 5000;          // addresses one export may cover
  const MAX_ROWS = 200000;        // rows in the file (what history-transfer.js reads)
  const MAX_BYTES = 64 * 1024 * 1024;
  const MAX_TITLE = 300;
  const CONCURRENCY = 4;
  const pad = (n) => String(n).padStart(2, "0");
  const stamp = (ms) => {
    const d = new Date(ms);
    return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
  };
  const dayOf = (d) => `${d.y}-${pad(d.mo)}-${pad(d.d)}`;

  // Ordinary http(s) address without credentials (normalised), or null.
  function plainUrl(raw) {
    if (typeof raw !== "string" || !raw || raw.length > 8192) return null;
    try {
      const u = new URL(raw);
      if (u.protocol !== "http:" && u.protocol !== "https:") return null;
      if (u.username || u.password) return null;
      return u.href.length <= 8192 ? u.href : null;
    } catch { return null; }
  }

  // Deterministic: oldest visit first, then address, then title.
  function sortRows(rows) {
    const c = (a, b) => (a < b ? -1 : a > b ? 1 : 0);
    return rows.sort((a, b) => a.time_usec - b.time_usec || c(a.url, b.url) || c(a.title, b.title));
  }

  function defaultDownload(text, filename, win) {
    const blob = new win.Blob([text], { type: "application/json" });
    const href = win.URL.createObjectURL(blob);
    const a = win.document.createElement("a");
    a.setAttribute("href", href);
    a.setAttribute("download", filename);
    a.click();
    win.setTimeout(() => win.URL.revokeObjectURL(href), 0);
  }

  function attach(env, view) {
    const { doc, win, historyApi } = env;
    const el = (name) => doc.getElementById(`he-${name}`);
    const build = el("build"), buildAll = el("build-all"), cancel = el("cancel"), status = el("status"), preview = el("preview"),
      summary = el("summary"), download = el("download"), discard = el("discard");
    if (!build || !historyApi || typeof historyApi.getVisits !== "function") return;
    const save = env.download || ((text, name) => defaultDownload(text, name, win));
    const byteLength = env.byteLength || ((t) => (typeof TextEncoder === "function" ? new TextEncoder().encode(t).length : t.length * 3));

    let seq = 0;          // bumps on cancel / any change: older work is stale
    let building = false;
    let ready = null;     // { gen, text, filename } of the open preview

    const say = (m, isError) => {
      status.textContent = m;
      if (isError) { status.setAttribute("data-error", ""); status.setAttribute("role", "alert"); } else {
        status.removeAttribute("data-error");
        status.setAttribute("role", "status");
      }
    };
    function sync() {
      const snap = view.snapshot();
      build.disabled = building || !snap || !snap.items.length;
      if (buildAll) buildAll.disabled = building || !snap || typeof historyApi.search !== "function";
      cancel.hidden = !building;
      preview.hidden = !ready;
      download.disabled = !ready || building;
    }
    function drop() { // forget any built text; nothing was written
      ready = null;
      summary.textContent = "";
    }

    // Any change of the displayed list (query, dates, more results, new search) makes work and preview stale.
    view.subscribe(() => {
      const had = building || ready;
      seq += 1;
      building = false;
      drop();
      if (had) say("표시된 목록이 바뀌어 내보내기를 취소했습니다. 아무 파일도 만들지 않았습니다.");
      sync();
    });

    async function run(entireRange) {
      if (building) return;
      const snap = view.snapshot();
      drop();
      if (!snap) { say("목록이 아직 준비되지 않았습니다. 검색이 끝난 뒤 다시 시도하세요.", true); sync(); return; }
      const mine = ++seq;
      building = true;
      const stale = () => mine !== seq;
      say(entireRange ? "기간과 검색어에 맞는 주소를 찾는 중입니다." : "표시된 주소의 방문 시각을 읽는 중입니다. 파일은 아직 만들지 않습니다.");
      sync();

      let items = snap.items;
      if (entireRange) {
        try {
          items = await historyApi.search({
            text: snap.query, startTime: snap.start, endTime: snap.end, maxResults: MAX_URLS + 1,
          });
          if (!Array.isArray(items)) throw new Error("Invalid history search results");
        } catch {
          if (stale()) return;
          building = false;
          say("기간과 검색어에 맞는 주소를 읽지 못했습니다. 다시 시도해 주세요.", true);
          sync();
          return;
        }
        if (stale()) return;
      }
      if (items.length > MAX_URLS) {
        building = false;
        const scope = entireRange ? "기간과 검색어에 맞는 주소 수가" : `표시된 주소 수(${items.length}개)가`;
        say(`${scope} 한 번에 내보낼 수 있는 ${MAX_URLS}개를 넘습니다. 기간이나 검색어로 좁혀 주세요.`, true);
        sync();
        return;
      }
      if (entireRange) say("기간과 검색어에 맞는 주소의 방문 시각을 읽는 중입니다.");

      const seen = new Set(), targets = [];
      let credentials = 0, nonWeb = 0;
      for (const it of items) {
        const raw = it?.url;
        const url = plainUrl(raw);
        if (!url) { if (typeof raw === "string" && /^https?:/i.test(raw)) credentials += 1; else nonWeb += 1; continue; }
        if (seen.has(url)) continue;
        seen.add(url);
        targets.push({ url, title: typeof it.title === "string" ? it.title.trim().slice(0, MAX_TITLE) : "" });
      }
      const rows = [];
      let unreadable = 0, next = 0, limitError = "";
      let totalBytes = byteLength('{"Browser History":[]}');
      async function worker() {
        while (!stale() && !limitError && next < targets.length) {
          const t = targets[next++];
          let visits;
          try {
            visits = await historyApi.getVisits({ url: t.url });
            if (!Array.isArray(visits)) throw new Error("bad");
          } catch { if (!stale()) unreadable += 1; continue; }
          if (stale() || limitError) return;
          // The URL and title repeat for every visit. Charge their escaped UTF-8 size once per row.
          const rowBytes = byteLength(JSON.stringify({ url: t.url, title: t.title, time_usec: 0 })) - 1;
          for (const v of visits) {
            const ms = v && v.visitTime;
            if (!Number.isFinite(ms) || ms < snap.start || ms >= snap.end) continue;
            const usec = Math.round(ms * 1000);
            if (!(usec > 0)) continue;
            if (rows.length >= MAX_ROWS) { limitError = `방문이 ${MAX_ROWS}건을 넘어 내보낼 수 없습니다.`; return; }
            totalBytes += rowBytes + String(usec).length + (rows.length ? 1 : 0);
            if (totalBytes > MAX_BYTES) { limitError = `파일이 ${MAX_BYTES / 1048576} MiB를 넘어 내보낼 수 없습니다.`; return; }
            rows.push({ url: t.url, title: t.title, time_usec: usec });
          }
        }
      }
      await Promise.all(Array.from({ length: Math.min(CONCURRENCY, targets.length) }, worker));
      if (stale()) return;
      building = false;
      if (limitError) { say(`${limitError} 기간이나 검색어로 좁혀 주세요.`, true); sync(); return; }
      if (!rows.length) {
        say(unreadable ? `내보낼 방문을 찾지 못했습니다. 읽지 못한 주소 ${unreadable}개가 있습니다.` : "이 기간·검색 결과에는 내보낼 방문이 없습니다.", !!unreadable);
        sync();
        return;
      }
      sortRows(rows);
      const text = JSON.stringify({ "Browser History": rows });
      const distinct = new Set(rows.map((r) => r.url)).size;
      const same = dayOf(snap.first) === dayOf(snap.last);
      ready = { gen: snap.gen, text, filename: `naru-history-${dayOf(snap.first)}${same ? "" : `_${dayOf(snap.last)}`}.json` };
      summary.textContent = (entireRange ? "기간·검색 결과 전체" : "화면에 표시된 주소") +
        ` · 주소 ${distinct}개 · 방문 ${rows.length}회 · 기간 ${stamp(snap.start)}부터 ${stamp(snap.end - 1)}까지 (이 기기의 현지 시간)` +
        (snap.query ? ` · 검색어 "${snap.query}"` : "") +
        (unreadable ? ` · 읽지 못해 빠진 주소 ${unreadable}개` : "") +
        (credentials ? ` · 로그인 정보가 들어 있어 제외한 주소 ${credentials}개` : "") +
        (nonWeb ? ` · http·https가 아니어서 제외한 주소 ${nonWeb}개` : "") +
        ` · 한도 주소 ${MAX_URLS}개, 방문 ${MAX_ROWS}건, ${Math.floor(MAX_BYTES / 1048576)}MB`;
      say("미리보기가 준비되었습니다. 파일은 '파일로 저장'을 누를 때만 만들어집니다.");
      sync();
    }

    function saveNow() {
      if (!ready || building) return;
      const snap = view.snapshot();
      if (!snap || snap.gen !== ready.gen) {
        drop();
        say("표시된 목록이 바뀌어 저장하지 않았습니다. 다시 만들어 주세요.", true);
        sync();
        return;
      }
      const job = ready;
      try { save(job.text, job.filename); } catch {
        say("파일을 저장하지 못했습니다. 다시 시도해 주세요.", true);
        return;
      }
      drop();
      say(`${job.filename} 파일로 저장을 요청했습니다.`);
      sync();
    }

    build.addEventListener("click", () => run(false));
    buildAll?.addEventListener("click", () => run(true));
    cancel.addEventListener("click", () => {
      if (!building) return;
      seq += 1;
      building = false;
      drop();
      say("내보내기를 취소했습니다. 아무 파일도 만들지 않았습니다.");
      sync();
    });
    discard.addEventListener("click", () => {
      seq += 1;
      drop();
      say("미리보기를 닫았습니다. 아무 파일도 만들지 않았습니다.");
      sync();
    });
    download.addEventListener("click", saveNow);
    sync();
  }

  if (typeof module === "object" && module.exports) {
    module.exports = { attach, plainUrl, sortRows, limits: { MAX_URLS, MAX_ROWS, MAX_BYTES } };
  } else {
    r.NaruHistoryExport = { attach };
  }
})(typeof globalThis !== "undefined" ? globalThis : this);
