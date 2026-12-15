// Mostly read-only: pick a local date range, find the addresses visited in it with
// chrome.history.search (explicit bounds, bounded count), then read one selected address's exact
// visits with chrome.history.getVisits. The only writes are explicit, confirmed:
// chrome.history.deleteUrl for the single selected address (all dates), and chrome.history.deleteRange for the
// exact displayed date interval of this profile (never while an address/title query is entered).
// Opening the range confirmation reads no history.
// No network, no telemetry, no new permission.
(function (root) {
  "use strict";

  const MAX_RESULTS = 100;
  const MAX_VISITS_SHOWN = 300;
  const DEBOUNCE_MS = 250;
  const top = root.NaruHistoryTopSites || (typeof require === "function" ? require("./history-top-sites.js") : null);
  const { safeUrl, topUrl, groupTopSites, readTopEntries, TOP_SAMPLE, TOP_URL_CAP, TOP_CONCURRENCY } = top;
  const TOP_SHOWN = 10;
  const DAY_RE = /^(\d{4})-(\d{2})-(\d{2})$/;

  const pad = (n) => String(n).padStart(2, "0");
  const dayText = (date) => `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;
  const timeText = (date) => `${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
  const dayLabel = (day) => `${day.y}-${pad(day.mo)}-${pad(day.d)}`;

  // A real local calendar date from "YYYY-MM-DD", or null.
  function parseDay(text) {
    const m = DAY_RE.exec(String(text || ""));
    if (!m) return null;
    const y = Number(m[1]), mo = Number(m[2]), d = Number(m[3]);
    const date = new Date(y, mo - 1, d);
    if (date.getFullYear() !== y || date.getMonth() !== mo - 1 || date.getDate() !== d) return null;
    return { y, mo, d };
  }

  // [start, end): local midnight of the first day to the next local midnight after the last day
  // (new Date(y, m, d + 1), so a 23- or 25-hour DST day is still one whole day).
  function rangeFromDays(first, last) {
    const a = parseDay(first), b = parseDay(last);
    if (!a || !b) return { error: "날짜를 올바르게 입력하세요." };
    const start = new Date(a.y, a.mo - 1, a.d);
    const end = new Date(b.y, b.mo - 1, b.d + 1);
    if (end <= start) return { error: "끝 날짜가 시작 날짜보다 앞섭니다." };
    return { start: start.getTime(), end: end.getTime(), first: a, last: b };
  }

  function presetRange(kind, now) {
    const t = new Date(now);
    const y = t.getFullYear(), m = t.getMonth(), d = t.getDate();
    const last = kind === "yesterday" ? d - 1 : d;
    const span = kind === "month" ? 30 : kind === "week" ? 7 : 1;
    return rangeFromDays(dayText(new Date(y, m, last - span + 1)), dayText(new Date(y, m, last)));
  }

  // The interval is exactly local midnight of the first day up to (excluding) local midnight after the last day.
  // Re-derive both ends as local calendar days so a DST shift or a bad range can never widen the deletion.
  function boundsAgree(r) {
    if (!r || !Number.isSafeInteger(r.start) || !Number.isSafeInteger(r.end) || r.end <= r.start) return false;
    const first = new Date(r.start), lastIn = new Date(r.end - 1), after = new Date(r.end);
    const next = new Date(r.last.y, r.last.mo - 1, r.last.d + 1);
    return dayText(first) === dayLabel(r.first) && dayText(lastIn) === dayLabel(r.last) &&
      dayText(after) === dayText(next) && after.getHours() === next.getHours() && after.getMinutes() === 0 &&
      r.start === new Date(r.first.y, r.first.mo - 1, r.first.d).getTime();
  }

  function mount(env) {
    const { doc, win, historyApi } = env;
    const now = env.now || (() => Date.now());
    const delay = env.debounceMs === undefined ? DEBOUNCE_MS : env.debounceMs;
    const el = (name) => doc.getElementById(`hv-${name}`);
    const buttons = { today: el("today"), yesterday: el("yesterday"), week: el("week"), month: el("month"), custom: el("custom") };
    const customBox = el("custom-box"), from = el("from"), to = el("to"), apply = el("apply"),
      rangeLabel = el("range-label"), query = el("query"), status = el("status"), results = el("results"),
      detail = el("detail"), detailUrl = el("detail-url"), detailSummary = el("detail-summary"),
      detailList = el("detail-list"), open = el("open");
    let mode = "today";
    let range = null;
    let timer = null;
    let searchSeq = 0, visitSeq = 0;
    const more = el("more");
    let shownLimit = MAX_RESULTS;
    let selected = null, selectedButton = null;
    let topSeq = 0, topLoaded = false;
    const delBtn = el("delete"), confirmBox = el("confirm"), confirmUrl = el("confirm-url"),
      confirmYes = el("confirm-yes"), confirmNo = el("confirm-cancel"), delStatus = el("delete-status");
    let confirming = null;   // the exact address the open confirmation is about
    let deleting = false;    // a deleteUrl call is in flight
    const canDelete = () => !!historyApi && typeof historyApi.deleteUrl === "function";
    const topLoad = el("top-load"), topStatus = el("top-status"), topList = el("top-list");
    // Selected-period deletion (current profile only).
    const rBtn = el("range-delete"), rNote = el("range-delete-note"), rBox = el("range-confirm"),
      rInterval = el("range-confirm-interval"),
      rYes = el("range-confirm-yes"), rNo = el("range-confirm-cancel"), rStatus = el("range-delete-status");
    let rConfirm = null;     // { start, end } the exact interval the open confirmation is about
    const canRangeDelete = () => !!historyApi && typeof historyApi.deleteRange === "function";
    const filtered = () => !!query && query.value.trim() !== "";

    // The exact result list on screen (interval, query, addresses), or null while a search is pending, running,
    // failed or the date inputs were edited. Read-only view for the local export; every change bumps `displayGen`.
    let display = null, displayGen = 0;
    const displayListeners = [];
    function setDisplay(next) {
      display = next;
      displayGen += 1;
      for (const fn of displayListeners.slice()) fn();
    }
    const snapshot = () => (display ? {
      gen: displayGen, start: display.start, end: display.end, first: display.first, last: display.last,
      query: display.query, items: display.items.map((x) => ({ url: x.url, title: x.title })),
    } : null);

    const clear = (node) => { while (node.children.length) node.removeChild(node.children[0]); };
    function add(parent, tag, text, cls) {
      const node = doc.createElement(tag);
      node.textContent = text;
      if (cls) node.className = cls;
      parent.appendChild(node);
      return node;
    }
    function show(message, isError) {
      status.textContent = message;
      if (isError) { status.setAttribute("data-error", ""); status.setAttribute("role", "alert"); } else {
        status.removeAttribute("data-error");
        status.setAttribute("role", "status");
      }
    }
    const stamp = (ms) => { const d = new Date(ms); return `${dayText(d)} ${timeText(d)}`; };

    const timeline = el("timeline"), timelineStatus = el("timeline-status");
    const timelineList = el("timeline-list"), timelineMore = el("timeline-more");
    let timelineRange = null, timelineQuery = "", cursor = null, liveTimer = null;
    let timelineCount = 0, timelineDay = "";

    function resetTimeline() {
      cursor = null;
      if (liveTimer !== null) win.clearTimeout(liveTimer);
      liveTimer = null;
      timelineCount = 0;
      timelineDay = "";
      if (!timelineList) return;
      clear(timelineList);
      timelineMore.hidden = true;
      timelineMore.disabled = false;
      timelineMore.textContent = "이전 방문 더 보기";
      timelineStatus.textContent = "";
    }
    async function readTimeline(advanceFocus = false) {
      if (!timeline?.open || !timelineRange || timelineMore.disabled) return;
      if (!cursor) {
        const next = win.NaruHistoryTimeline.create({historyApi, range: timelineRange,
          query: timelineQuery, safeUrl: topUrl, isCurrent: () => cursor === next && timeline.open});
        cursor = next;
      }
      const active = cursor;
      timelineMore.disabled = true;
      timelineStatus.textContent = "방문 시각을 읽는 중입니다.";
      try {
        const page = await active.page(timelineCount + 50);
        if (!page || cursor !== active || !timeline.open) return;
        let firstNew;
        for (const row of page.rows.slice(timelineCount)) {
          const date = new Date(row.visitTime), day = dayText(date);
          if (day !== timelineDay) {
            add(timelineList, "li", day, "hv-day");
            timelineDay = day;
          }
          const item = add(timelineList, "li", "");
          const link = add(item, "a", "", "hv-top-row");
          link.href = row.url;
          link.target = "_blank";
          link.rel = "noopener noreferrer";
          const time = add(link, "time", timeText(date), "hv-time");
          time.dateTime = date.toISOString();
          add(link, "span", row.title || row.url, "hv-title");
          if (row.title) add(link, "span", row.url, "hv-url");
          if (!firstNew) firstNew = link;
        }
        timelineCount = page.rows.length;
        timelineMore.hidden = !page.more;
        timelineMore.textContent = "이전 방문 더 보기";
        timelineStatus.textContent = (timelineCount ? `최근 방문부터 ${timelineCount}건을 표시합니다.` : "표시할 방문 기록이 없습니다.") +
          (page.limited ? " 검색 결과 중 최근 주소 5,000개까지 확인합니다." : "") +
          (page.failures ? ` 방문 시각을 읽지 못한 주소가 ${page.failures}개 있습니다.` : "");
        if (advanceFocus && firstNew) firstNew.focus();
      } catch {
        if (cursor !== active || !timeline.open) return;
        timelineStatus.textContent = "방문 기록을 읽지 못했습니다.";
        timelineMore.textContent = "다시 시도";
        timelineMore.hidden = false;
      } finally {
        if (cursor === active) timelineMore.disabled = false;
      }
    }
    function applyTimeline(r, text = "") {
      if (timelineRange?.start === r?.start && timelineRange?.end === r?.end && timelineQuery === text) return;
      resetTimeline();
      timelineRange = r;
      timelineQuery = text;
      if (r) readTimeline();
    }
    if (timeline) {
      timeline.addEventListener("toggle", () => {
        if (timeline.open) readTimeline();
        else resetTimeline();
      });
      timelineMore.addEventListener("click", () => readTimeline(true));
    }

    function setMode(next) {
      mode = next;
      for (const key of Object.keys(buttons)) buttons[key].setAttribute("aria-pressed", String(key === next));
      customBox.hidden = next !== "custom";
    }

    // A pending text query narrows what is shown; it must never be read as the deletion filter.
    const RANGE_NOTE_FILTERED = "주소·제목 검색어가 입력되어 있어 기간 삭제를 쓸 수 없습니다. 검색어를 지우면 선택한 기간 전체를 삭제할 수 있습니다.";
    const RANGE_NOTE_READY = "선택한 기간에 방문한 모든 사이트의 기록을 삭제합니다. 검색어는 삭제 대상을 좁히지 않습니다.";
    function syncRange() {
      if (!rBtn) return;
      const blocked = filtered();
      rBtn.disabled = deleting || !range || blocked || !canRangeDelete();
      if (rNote) {
        rNote.textContent = !canRangeDelete() ? "이 환경에서는 기간 삭제를 사용할 수 없습니다." : blocked ? RANGE_NOTE_FILTERED : RANGE_NOTE_READY;
      }
      if (rYes) rYes.disabled = deleting || !rConfirm;
      if (rNo) rNo.disabled = deleting;
    }
    function syncDelete() {
      syncRange();
      if (!delBtn) return;
      delBtn.disabled = deleting || !selected || !canDelete();
      if (confirmYes) confirmYes.disabled = deleting;
      if (confirmNo) confirmNo.disabled = deleting;
    }
    function cancelUrlConfirm() {
      confirming = null;
      if (confirmBox) confirmBox.hidden = true;
      if (confirmUrl) confirmUrl.textContent = "";
    }
    function cancelRangeConfirm() {
      if (!rBox) return;
      rConfirm = null;
      rBox.hidden = true;
      if (rInterval) rInterval.textContent = "";
      syncRange();
    }
    // Any change of bounds, query, selection or mode drops both open confirmations.
    function cancelConfirm() {
      cancelUrlConfirm();
      cancelRangeConfirm();
    }

    const siteData = el("site-data");
    function selectedOrigin() {
      try {
        const url = new URL(selected || "");
        return url.protocol === "http:" || url.protocol === "https:" ? url.origin : "";
      } catch { return ""; }
    }
    if (siteData) {
      siteData.hidden = true;
      siteData.textContent = "사이트 권한";
      siteData.addEventListener("click", () => {
        const origin = selectedOrigin();
        if (origin && !detail.hidden) win.location.assign("settings.html#site-permissions?origin=" + encodeURIComponent(origin));
      });
    }

    const rangeDeleteTitle = el("range-delete-title");
    function focusRangeDelete() {
      if (!rangeDeleteTitle || win.location?.hash !== "#hv-range-delete-title") return;
      if (rangeDeleteTitle.getAttribute("tabindex") === null) rangeDeleteTitle.setAttribute("tabindex", "-1");
      rangeDeleteTitle.scrollIntoView?.({ block: "start" });
      rangeDeleteTitle.focus?.({ preventScroll: true });
    }
    win.addEventListener("hashchange", focusRangeDelete);

    function closeDetail() {
      cancelConfirm();
      if (delStatus && !deleting) delStatus.textContent = "";
      visitSeq += 1;
      selected = null;
      if (siteData) siteData.hidden = true;
      selectedButton?.removeAttribute("aria-current");
      selectedButton = null;
      detail.hidden = true;
      detailUrl.textContent = "";
      detailSummary.textContent = "";
      open.removeAttribute("href");
      clear(detailList);
      syncDelete();
    }

    const resolveRange = () => (mode === "custom" ? rangeFromDays(from.value, to.value) : presetRange(mode, now()));

    function describe(r) {
      const same = r.first.y === r.last.y && r.first.mo === r.last.mo && r.first.d === r.last.d;
      return same
        ? `${dayLabel(r.first)} 하루 (기기의 현지 시간 기준)`
        : `${dayLabel(r.first)}부터 ${dayLabel(r.last)}까지, 끝 날짜 포함 (기기의 현지 시간 기준)`;
    }

    function resetTop() {
      topSeq += 1; // An in-flight run was for the old date range.
      if (!topList) return;
      clear(topList);
      topStatus.textContent = "";
      topLoad.textContent = "자주 방문한 사이트 보기";
      topLoad.removeAttribute("disabled");
      topLoaded = false;
    }

    async function loadTop() {
      if (!range) { topStatus.textContent = "먼저 올바른 기간을 고르세요."; return; }
      const seq = ++topSeq;
      const bounds = range;
      clear(topList);
      topLoad.setAttribute("disabled", "");
      const stale = () => seq !== topSeq;
      let result;
      topStatus.textContent = "방문 기록을 모으는 중입니다.";
      try {
        result = await readTopEntries(historyApi, bounds, {
          isCurrent: () => !stale(),
          onSample: (total) => { topStatus.textContent = `서로 다른 주소 ${total}개의 방문 횟수를 세는 중입니다.`; },
        });
      } catch {
        if (stale()) return;
        topStatus.textContent = "방문 기록을 읽지 못했습니다. 다시 시도해 주세요.";
        topLoad.removeAttribute("disabled");
        return;
      }
      if (!result || stale()) return;
      const { entries, failed, total, listed } = result;
      topLoad.removeAttribute("disabled");
      topLoad.textContent = "새로 고침";
      topLoaded = true;
      const sites = groupTopSites(entries, TOP_SHOWN);
      if (!sites.length) {
        topStatus.textContent = failed && !entries.length ? "방문 횟수를 읽지 못했습니다. 다시 시도해 주세요." : "이 기간에 방문한 웹사이트가 없습니다.";
        return;
      }
      for (const s of sites) {
        const li = doc.createElement("li");
        const a = add(li, "a", "", "hv-top-row");
        a.setAttribute("href", s.origin);
        a.setAttribute("target", "_blank");
        a.setAttribute("rel", "noopener noreferrer");
        add(a, "span", s.host, "hv-title");
        add(a, "span", `방문 ${s.visits}회 · 주소 ${s.urls}개`, "hv-top-count");
        const detail = add(li, "details", "", "hv-top-pages");
        add(detail, "summary", `방문한 페이지 ${s.urls}개`);
        detail.addEventListener("toggle", () => {
          if (!detail.open || detail.children.length > 1 || stale()) return;
          const pages = add(detail, "ul", "", "hv-list");
          s.pages.sort((a, b) => b.count - a.count || b.last - a.last || a.url.localeCompare(b.url));
          for (const page of s.pages) {
            const row = add(pages, "li", "");
            const button = add(row, "button", "", "hv-item");
            button.setAttribute("type", "button");
            button.setAttribute("data-url", page.url);
            add(button, "span", page.title || page.url, "hv-title");
            if (page.title) add(button, "span", page.url, "hv-url");
            add(button, "span", `방문 ${page.count}회 · 마지막 방문 ${stamp(page.last)}`, "hv-meta");
            button.addEventListener("click", () => { if (!stale()) return select(page.url, button); });
          }
        });
        topList.appendChild(li);
      }
      const bound = listed >= TOP_SAMPLE ? `기간 안 최근 기록 ${TOP_SAMPLE}개` : `기간 안 기록 ${listed}개`;
      topStatus.textContent = `${bound} 중 서로 다른 주소 ${total}개${total >= TOP_URL_CAP ? ` (최대 ${TOP_URL_CAP}개까지만 확인)` : ""}의 방문을 셌습니다. ` +
        `http·https 주소만, 로그인 정보가 들어 있는 주소는 제외했고 ${TOP_SHOWN}곳까지 보여 줍니다.` +
        (failed ? ` 읽지 못한 주소 ${failed}개는 빠졌습니다.` : "") + " 아래 숫자는 선택한 기간 안 방문만 센 것입니다.";
    }

    async function search(keepSelection = false, expand = false) {
      if (timer !== null) { win.clearTimeout(timer); timer = null; }
      const seq = ++searchSeq;
      setDisplay(null);
      const limit = expand ? shownLimit + MAX_RESULTS : keepSelection ? shownLimit : MAX_RESULTS;
      const oldUrls = expand ? new Set(Array.from(results.children, (li) => li.children[0].getAttribute("data-url"))) : null;
      if (!expand) more.hidden = true;
      more.disabled = true;
      cancelRangeConfirm(); // a confirmation belongs to the interval and inputs it was opened for
      if (!keepSelection) closeDetail();
      const r = resolveRange();
      if (r.error || !range || range.start !== r.start || range.end !== r.end) resetTop();
      applyTimeline(r.error ? null : r, query.value.trim());
      if (r.error) { more.hidden = true; range = null; rangeLabel.textContent = ""; clear(results); show(r.error, true); syncRange(); return; }
      range = r;
      syncRange();
      rangeLabel.textContent = describe(r);
      show("방문한 주소를 찾는 중입니다.");
      let items;
      const sentQuery = query.value.trim();
      try {
        items = await historyApi.search({ text: sentQuery, startTime: r.start, endTime: r.end, maxResults: limit + 1 });
      } catch {
        if (seq !== searchSeq) return;
        if (!expand) clear(results);
        more.disabled = false;
        show("방문 기록을 읽지 못했습니다. 다시 시도해 주세요.", true);
        return;
      }
      if (seq !== searchSeq) return; // a newer search replaced this one
      clear(results);
      const list = Array.isArray(items) ? items : [];
      // history.search has no offset. Grow the prefix so same-timestamp visits stay together.
      shownLimit = limit;
      more.hidden = list.length <= limit;
      more.disabled = false;
      const rows = list.slice(0, limit).map((it) => ({ it, url: safeUrl(it && it.url) })).filter((x) => x.url);
      setDisplay({
        start: r.start, end: r.end, first: r.first, last: r.last, query: sentQuery,
        items: rows.map(({ it, url }) => ({ url, title: typeof it.title === "string" ? it.title : "" })),
      });
      if (!rows.length) { show(more.hidden ? "이 기간에 방문한 주소가 없습니다." : "이 목록에 표시할 웹 주소가 없습니다. 다음 기록을 볼 수 있습니다."); return; }
      let firstNew;
      for (const { it, url } of rows) {
        const li = doc.createElement("li");
        const btn = add(li, "button", "", "hv-item");
        btn.setAttribute("type", "button");
        btn.setAttribute("data-url", url);
        add(btn, "span", typeof it.title === "string" && it.title ? it.title : url, "hv-title");
        add(btn, "span", url, "hv-url");
        if (Number.isFinite(it.lastVisitTime)) add(btn, "span", `마지막 방문 ${stamp(it.lastVisitTime)}`, "hv-meta");
        if (keepSelection && url === selected) btn.setAttribute("aria-current", "true");
        if (oldUrls && !firstNew && !oldUrls.has(url)) firstNew = btn;
        btn.addEventListener("click", () => select(url, btn));
        results.appendChild(li);
      }
      if (expand && firstNew) firstNew.focus();
      show(`주소 ${rows.length}개` +
        " · 주소를 선택하면 방문 시각을 보여 줍니다.");
    }

    async function select(url, btn) {
      if (!range) return;
      cancelConfirm();
      if (delStatus && !deleting) delStatus.textContent = "";
      const seq = ++visitSeq;
      const bounds = range;
      selected = url;
      if (siteData) siteData.hidden = !selectedOrigin();
      syncDelete();
      for (const li of results.children) li.children[0].removeAttribute("aria-current");
      selectedButton?.removeAttribute("aria-current");
      selectedButton = btn;
      btn.setAttribute("aria-current", "true");
      detail.hidden = false;
      clear(detailList);
      detailUrl.textContent = url;
      open.setAttribute("href", url);
      detailSummary.textContent = "방문 시각을 읽는 중입니다.";
      let visits;
      try {
        visits = await historyApi.getVisits({ url });
      } catch {
        if (seq !== visitSeq) return;
        detailSummary.textContent = "방문 시각을 읽지 못했습니다.";
        return;
      }
      if (seq !== visitSeq || selected !== url) return;
      const inside = (Array.isArray(visits) ? visits : [])
        .map((v) => v && v.visitTime)
        .filter((t) => Number.isFinite(t) && t >= bounds.start && t < bounds.end)
        .sort((a, b) => b - a);
      if (!inside.length) { detailSummary.textContent = "선택한 기간 안의 방문 시각이 없습니다."; detail.focus(); return; }
      detailSummary.textContent = `선택한 기간 안 방문 ${inside.length}회` +
        (inside.length > MAX_VISITS_SHOWN ? ` (최근 ${MAX_VISITS_SHOWN}회만 표시)` : "") + ". 기간 밖의 방문은 세지 않습니다.";
      let day = "";
      for (const t of inside.slice(0, MAX_VISITS_SHOWN)) {
        const d = new Date(t);
        const label = dayText(d);
        if (label !== day) { day = label; add(detailList, "li", label, "hv-day"); }
        add(detailList, "li", timeText(d), "hv-time");
      }
      detail.focus();
    }

    // The interval a delete may act on: the displayed one, re-checked against the inputs as they are now.
    function currentRange() {
      if (!range || timer !== null) return null; // nothing applied yet, or a search is still pending
      const r = resolveRange();
      if (r.error || r.start !== range.start || r.end !== range.end || !boundsAgree(r)) return null;
      return r;
    }
    const intervalText = (r) => `${stamp(r.start)}부터 ${stamp(r.end - 1)}까지 (이 기기의 현지 시간)`;

    function requestRangeDelete() {
      if (deleting || !rBox) return;
      if (!canRangeDelete()) { rStatus.textContent = "이 환경에서는 기간 삭제를 사용할 수 없습니다."; return; }
      if (filtered()) { rStatus.textContent = RANGE_NOTE_FILTERED; return; }
      const r = currentRange();
      if (!r) { rStatus.textContent = "기간이 바뀌었거나 검색 중입니다. 기간을 적용한 뒤 다시 시도하세요."; return; }
      cancelUrlConfirm();
      cancelRangeConfirm();
      rConfirm = { start: r.start, end: r.end };
      rStatus.textContent = "";
      rInterval.textContent = intervalText(r);
      rBox.hidden = false;
      syncRange();
      rNo.focus(); // the safe choice is focused, so a stray Enter cancels
    }

    async function confirmRangeDelete() {
      if (deleting || !rConfirm) return;
      const snap = { start: rConfirm.start, end: rConfirm.end };
      if (!canRangeDelete()) { cancelRangeConfirm(); rStatus.textContent = "이 환경에서는 기간 삭제를 사용할 수 없습니다."; return; }
      const r = currentRange();
      if (filtered() || !r || r.start !== snap.start || r.end !== snap.end) {
        cancelRangeConfirm();
        rStatus.textContent = "기간이나 검색어가 바뀌어 삭제를 취소했습니다. 아무것도 삭제하지 않았습니다.";
        return;
      }
      deleting = true;
      syncDelete();
      rStatus.textContent = "삭제하는 중입니다.";
      let failed = false;
      const reloadTop = topLoaded;
      try { await historyApi.deleteRange({ startTime: snap.start, endTime: snap.end }); } catch { failed = true; }
      deleting = false;
      cancelRangeConfirm();
      if (failed) {
        syncDelete();
        rStatus.textContent = "방문 기록을 삭제하지 못했습니다. 다시 시도해 주세요.";
        return;
      }
      const label = `${stamp(snap.start)}부터 ${stamp(snap.end - 1)}까지`;
      rStatus.textContent = `${label} 방문한 모든 사이트의 방문 기록을 삭제했습니다.`;
      // Shown results, details and counts may still include deleted visits: rebuild from the history.
      // The refresh reads the inputs as they are now; a newer search simply supersedes it.
      resetTop();
      closeDetail();
      await searchNow();
      syncDelete();
      if (reloadTop && range) await loadTop();
    }

    function requestDelete() {
      if (deleting || !selected) return;
      cancelRangeConfirm();
      if (!canDelete()) { delStatus.textContent = "이 환경에서는 방문 기록 삭제를 사용할 수 없습니다."; return; }
      confirming = selected;
      confirmUrl.textContent = selected;
      delStatus.textContent = "";
      confirmBox.hidden = false;
      confirmNo.focus(); // the safe choice is focused, so a stray Enter cancels
    }

    async function confirmDelete() {
      if (deleting || !confirming || confirming !== selected) return;
      if (!canDelete()) { cancelConfirm(); delStatus.textContent = "이 환경에서는 방문 기록 삭제를 사용할 수 없습니다."; return; }
      const url = confirming;
      deleting = true;
      syncDelete();
      delStatus.textContent = "삭제하는 중입니다.";
      let failed = false;
      const reloadTop = topLoaded;
      try { await historyApi.deleteUrl({ url }); } catch { failed = true; }
      deleting = false;
      cancelConfirm();
      if (failed) {
        syncDelete();
        const msg = "방문 기록을 삭제하지 못했습니다. 다시 시도해 주세요.";
        delStatus.textContent = msg;
        show(msg, true); // the detail card may be closed by now
        return;
      }
      // Results and counts shown so far still include this address: rebuild them from the history.
      resetTop();
      if (selected && selected !== url) await search(true);
      else await searchNow();
      syncDelete();
      delStatus.textContent = "";
      status.textContent = "모든 날짜의 방문 기록을 삭제했습니다. " + url + " · " + status.textContent;
      if (reloadTop && range) await loadTop();
    }

    function schedule() {
      applyTimeline(null);
      cancelConfirm();
      if (timer !== null) win.clearTimeout(timer);
      more.hidden = true;
      searchSeq += 1; // anything already in flight is stale
      setDisplay(null);
      timer = win.setTimeout(() => { timer = null; search(); }, delay);
    }
    function searchNow() {
      cancelConfirm();
      if (timer !== null) { win.clearTimeout(timer); timer = null; }
      return search();
    }

    for (const mode of ["today", "yesterday", "week", "month"]) {
      buttons[mode].addEventListener("click", () => { setMode(mode); return searchNow(); });
    }
    buttons.custom.addEventListener("click", () => {
      setMode("custom");
      if (!from.value) from.value = dayText(new Date(now()));
      if (!to.value) to.value = from.value;
      return searchNow();
    });
    const editDate = () => {
      applyTimeline(null);
      if (timer !== null) { win.clearTimeout(timer); timer = null; }
      cancelConfirm();
      more.hidden = true;
      searchSeq += 1;
      setDisplay(null);
    };
    from.addEventListener("input", editDate);
    to.addEventListener("input", editDate);
    more.addEventListener("click", () => {
      if (!more.disabled && !more.hidden) return search(true, true);
    });
    apply.addEventListener("click", searchNow);
    query.addEventListener("input", schedule);
    query.addEventListener("keydown", (e) => { if (e.key === "Enter") { e.preventDefault(); return searchNow(); } });

    if (topLoad) topLoad.addEventListener("click", loadTop);
    if (delBtn && confirmBox) {
      delBtn.addEventListener("click", requestDelete);
      confirmYes.addEventListener("click", confirmDelete);
      confirmNo.addEventListener("click", () => {
        cancelConfirm();
        delStatus.textContent = "삭제를 취소했습니다.";
        delBtn.focus();
      });
      syncDelete();
    }

    if (rBtn && rBox) {
      rBtn.addEventListener("click", requestRangeDelete);
      rYes.addEventListener("click", confirmRangeDelete);
      rNo.addEventListener("click", () => {
        cancelRangeConfirm();
        rStatus.textContent = "기간 삭제를 취소했습니다. 아무것도 삭제하지 않았습니다.";
        rBtn.focus();
      });
      syncRange();
    }

    // An engine deletion invalidates the displayed export and pending history reads immediately.
    function historyRemoved(event) {
      const all = event?.allHistory === true || !Array.isArray(event?.urls);
      const removed = new Set(all ? [] : event.urls.map(safeUrl).filter(Boolean));
      if (!all && !removed.size) return;
      const applied = mode !== "custom" || currentRange();
      applyTimeline(null);
      searchSeq++;
      setDisplay(null);
      resetTop();
      cancelConfirm();
      if (all || removed.has(selected)) closeDetail();
      for (const row of Array.from(results.children)) {
        if (all || removed.has(row.children[0]?.getAttribute("data-url"))) results.removeChild(row);
      }
      more.hidden = true;
      more.disabled = true;
      show("방문 기록이 변경됐습니다.");
      if (applied && timer === null) {
        timer = win.setTimeout(() => { timer = null; search(true); }, delay);
      }
    }

    const visitsAdded = historyApi?.onVisited;
    function visitAdded(item) {
      if (!timeline?.open || !timelineRange || !topUrl(item?.url)) return;
      if (Number.isFinite(item.lastVisitTime) &&
          (item.lastVisitTime < timelineRange.start || item.lastVisitTime >= timelineRange.end)) return;
      resetTimeline();
      liveTimer = win.setTimeout(() => { liveTimer = null; readTimeline(); }, delay);
    }
    if (timeline && visitsAdded) {
      visitsAdded.addListener(visitAdded);
      win.addEventListener("pagehide", () => { visitsAdded.removeListener(visitAdded); applyTimeline(null); });
      win.addEventListener("pageshow", (event) => { if (event.persisted) visitsAdded.addListener(visitAdded); });
    }
    const removals = historyApi?.onVisitRemoved;
    if (removals?.addListener) {
      removals.addListener(historyRemoved);
      win.addEventListener("pagehide", () => {
        removals.removeListener(historyRemoved);
        if (timer !== null) { win.clearTimeout(timer); timer = null; }
        searchSeq++;
        setDisplay(null);
        resetTop();
        closeDetail();
        clear(results);
      });
      win.addEventListener("pageshow", (event) => {
        if (!event.persisted) return;
        removals.addListener(historyRemoved);
        historyRemoved({allHistory: true});
      });
    }

    doc.addEventListener?.("naru-history-imported", () => {
      applyTimeline(null);
      resetTop();
      search(true);
    });
    setMode("today");
    focusRangeDelete();
    if (typeof env.exporter === "function") {
      env.exporter({ snapshot, subscribe: (fn) => { displayListeners.push(fn); } });
    }
    return search();
  }

  if (typeof module === "object" && module.exports) {
    module.exports = { boundsAgree, parseDay, rangeFromDays, presetRange, safeUrl, topUrl, groupTopSites, mount, loadTopConstants: { TOP_SAMPLE, TOP_URL_CAP, TOP_CONCURRENCY, TOP_SHOWN }, MAX_RESULTS };
  } else {
    const exp = root.NaruHistoryExport;
    mount({ doc: root.document, win: root, historyApi: root.chrome.history,
      exporter: exp ? (view) => exp.attach({ doc: root.document, win: root, historyApi: root.chrome.history }, view) : undefined });
  }
})(typeof globalThis !== "undefined" ? globalThis : this);
