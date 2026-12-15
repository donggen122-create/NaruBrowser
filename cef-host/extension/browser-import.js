(() => {
  "use strict";
  const el = (/** @type {string} */ id) => /** @type {any} */ (document.getElementById(id));
  const actions = window.NaruBrowserImportActions;
  const profiles = new Map();
  const current = () => profiles.get(el("profile").value);
  const source = () => current()?.bookmarks.find(item => item.id === el("backup").value);
  let busy = "", review = null, stopRequested = false;

  function say(message, error = false) {
    const status = el("status");
    status.textContent = message;
    status.toggleAttribute("data-error", error);
  }

  async function request(body) {
    const reply = await window.naruApi("POST", "/v1/browser-import", body);
    if (!reply.json?.ok) throw new Error(reply.json?.error || "원본 브라우저 자료를 읽지 못했습니다.");
    return reply.json;
  }

  function controls() {
    const profile = current();
    const books = el("want-bookmarks"), visits = el("want-history"), perms = el("want-permissions");
    el("scan").disabled = !!busy;
    el("profile-field").hidden = !profiles.size;
    el("profile").disabled = !!busy;
    el("kinds").hidden = !profile;
    books.disabled = !!busy || !profile?.bookmarks.length;
    visits.disabled = !!busy || !profile?.history;
    perms.disabled = !!busy || !profile?.permissions;
    el("backup-field").hidden = !books.checked || !profile?.bookmarks.some(item => item.kind === "firefox");
    el("backup").disabled = !!busy;
    el("prepare").disabled = !!busy || !profile || (!books.checked && !visits.checked && !perms.checked) || (books.checked && !source());
    el("review").hidden = !review;
    const pending = review && (review.bookmarks || review.history || review.permissions);
    const selected = review ? Object.values(review.pickers).reduce((count, picker) => count + picker.keys.size, 0) : 0;
    el("apply").disabled = !!busy || !pending || !selected;
    if (review) for (const picker of Object.values(review.pickers)) picker.setLocked(!!busy || !!review.attempted);
    el("apply").hidden = !pending;
    el("apply").textContent = review?.attempted ? "남은 자료 다시 가져오기" : "선택한 " + selected + "개 가져오기";
    el("discard").disabled = !!busy;
    el("stop").hidden = busy !== "history";
    el("stop").disabled = stopRequested;
  }

  function clearReview() {
    review = null;
    for (const kind of ["bookmarks", "history", "permissions"]) {
      el("list-" + kind).replaceChildren();
      el("review-" + kind).hidden = true;
      el("result-" + kind).textContent = "";
    }
    const encNotice = el("encrypted-notice");
    encNotice.textContent = "";
    encNotice.hidden = true;
    controls();
  }

  function selectProfile() {
    const profile = current();
    const backup = el("backup");
    backup.replaceChildren();
    if (profile) {
      if (profile.bookmarks.length > 1) backup.add(new Option("날짜를 선택하세요", ""));
      for (const item of profile.bookmarks) backup.add(new Option(item.label, item.id));
    }
    el("want-bookmarks").checked = !!profile?.bookmarks.length;
    el("want-history").checked = !!profile?.history;
    el("want-permissions").checked = !!profile?.permissions;
    say("");
    clearReview();
  }

  el("scan").onclick = async () => {
    if (busy) return;
    busy = "scan";
    profiles.clear();
    const select = el("profile");
    select.replaceChildren(new Option("프로필을 선택하세요", ""));
    selectProfile();
    say("프로필을 찾고 있습니다.");
    try {
      const data = await request({op:"list"});
      for (const profile of data.profiles) {
        profiles.set(profile.id, profile);
        select.add(new Option(profile.label, profile.id));
      }
      say((profiles.size ? "프로필 " + profiles.size + "개를 찾았습니다." : "기본 설치 위치에 가져올 자료가 없습니다.")
        + (data.truncated ? " 탐색 한도에 닿았습니다. 목록에 없는 자료는 파일로 선택할 수 있습니다." : ""));
    } catch (error) { say(error.message, true); }
    finally {
      busy = "";
      controls();
      if (profiles.size) select.focus();
    }
  };
  el("profile").onchange = selectProfile;
  for (const id of ["want-bookmarks", "want-history", "want-permissions", "backup"]) {
    el(id).onchange = () => { clearReview(); say(""); };
  }

  function showRows(kind, rows) {
    const area = el("list-" + kind);
    area.replaceChildren(el("item-picker").content.cloneNode(true));
    const find = selector => area.querySelector(selector);
    const search = find("[data-search]"), list = find("ul"), range = find("[data-range]");
    const all = find("[data-select]"), none = find("[data-deselect]");
    const prev = find("[data-prev]"), next = find("[data-next]");
    const keys = new Set(rows.map(row => row.key));
    let matches = rows, start = 0, locked = false;
    find("[data-search-label]").textContent =
      kind === "history" ? "방문 제목·주소 검색" :
      kind === "permissions" ? "사이트 주소·권한 검색" :
      "북마크 제목·주소·폴더 검색";
    area.closest("details").hidden = !rows.length;

    function counts() {
      el("selected-" + kind).textContent = "전체 " + rows.length + "개 중 " + keys.size + "개 선택";
      all.disabled = locked || matches.every(row => keys.has(row.key));
      none.disabled = locked || !matches.some(row => keys.has(row.key));
    }

    function draw() {
      list.replaceChildren();
      const end = Math.min(start + 50, matches.length);
      for (const entry of matches.slice(start, end)) {
        const row = document.createElement("li"), label = document.createElement("label");
        const box = document.createElement("input"), name = document.createElement("strong");
        label.className = "sync-check";
        box.type = "checkbox";
        box.checked = keys.has(entry.key);
        box.disabled = locked;
        name.textContent = entry.url ? (entry.title || entry.url) : "빈 폴더 · " + entry.title;
        box.onchange = () => {
          if (box.checked) keys.add(entry.key); else keys.delete(entry.key);
          counts();
          controls();
        };
        label.append(box, name);
        row.appendChild(label);
        const notes = [entry.path, entry.title && entry.url, kind === "history" && new Date(entry.ms).toLocaleString("ko-KR")];
        for (const note of notes.filter(Boolean)) {
          const text = document.createElement("span");
          text.className = "sync-muted";
          text.textContent = note;
          row.appendChild(text);
        }
        list.appendChild(row);
      }
      range.textContent = matches.length ? (start + 1) + "–" + end + " / " + matches.length : "검색 결과가 없습니다.";
      prev.disabled = start === 0;
      next.disabled = end === matches.length;
      find("[data-nav]").hidden = matches.length <= 50;
      counts();
    }

    search.oninput = () => {
      const query = search.value.trim().toLowerCase();
      matches = query ? rows.filter(row => [row.title, row.url, row.path].some(text => text?.toLowerCase().includes(query))) : rows;
      start = 0;
      draw();
    };
    function selectMatches(select) {
      for (const row of matches) {
        if (select) keys.add(row.key); else keys.delete(row.key);
      }
      draw();
      controls();
    }
    all.onclick = () => selectMatches(true);
    none.onclick = () => selectMatches(false);
    prev.onclick = () => { start -= 50; draw(); };
    next.onclick = () => { start += 50; draw(); };
    draw();
    return {
      keys,
      setLocked(value) {
        if (locked === value) return;
        locked = value;
        for (const box of list.querySelectorAll("input")) box.disabled = value;
        counts();
      },
    };
  }

  el("prepare").onclick = async () => {
    const profile = current(), bookmark = source();
    if (busy || el("prepare").disabled) return;
    busy = "prepare";
    clearReview();
    say("선택한 자료를 읽고 있습니다.");
    try {
      const draft = {profileId: profile.id, pickers:{}};
      if (el("want-bookmarks").checked) {
        const data = await request({op:"read_bookmarks", profile:profile.id, id:bookmark.id});
        draft.bookmarks = await actions.prepareBookmarks(data, chrome.bookmarks, bookmark.label);
      }
      if (el("want-history").checked) {
        const data = await request({op:"read_history", profile:profile.id});
        draft.history = actions.prepareHistory(data);
      }
      if (el("want-permissions").checked) {
        const data = await request({op:"read_permissions", profile:profile.id});
        draft.permissions = actions.preparePermissions(data);
      }
      el("review-source").textContent = profile.label;
      if (draft.bookmarks) {
        const b = draft.bookmarks;
        el("review-bookmarks").hidden = false;
        const skipped = b.parsed.stats.skipped;
        const excluded = skipped.unsupported + skipped.malformed + skipped.tooDeep + skipped.overLimit;
        el("summary-bookmarks").textContent = "새 북마크 " + b.bookmarks + "개 · 새 폴더 " + b.folders + "개 · 중복 주소 " + b.skipped + "개"
          + (excluded ? " · 형식 또는 읽기 한도로 제외한 항목 " + excluded + "개" : "");
        draft.pickers.bookmarks = showRows("bookmarks", b.choices);
        if (!b.folders && !b.bookmarks) draft.bookmarks = null;
      }
      if (draft.history) {
        const h = draft.history;
        el("review-history").hidden = false;
        el("summary-history").textContent = "확인할 주소 " + h.entries.length + "개. 나루에 이미 방문한 주소는 건너뜁니다."
          + (h.skipped ? " 원본에서 중복되거나 가져올 수 없는 항목 " + h.skipped + "개를 제외했습니다." : "")
          + (h.truncated ? " 읽기 한도로 인해 원본의 일부만 표시합니다." : "");
        draft.pickers.history = showRows("history", h.choices);
        if (!h.entries.length) draft.history = null;
      }
      if (draft.permissions) {
        const p = draft.permissions;
        const enc = p.encryptedSkipped;
        if (enc?.notice) {
          const parts = [];
          if (enc.v20_count) parts.push("v20 보호 항목 " + enc.v20_count + "개");
          if (enc.other_encrypted_count) parts.push("기타 암호화 항목 " + enc.other_encrypted_count + "개");
          if (enc.locked_stores) parts.push("잠긴 저장소 " + enc.locked_stores + "개");
          const prefix = parts.length ? "[" + parts.join(" · ") + " 건너뜀] " : "";
          const noticeEl = el("encrypted-notice");
          noticeEl.textContent = prefix + enc.notice;
          noticeEl.hidden = false;
        }
        el("review-permissions").hidden = false;
        const st = p.stats;
        const filteredOut =
          st.skipped_invalid_origin +
          st.skipped_unsupported_setting +
          st.skipped_non_whitelisted_types +
          st.skipped_scoped_or_expired +
          st.skipped_over_limit;
        const newCount = Math.max(0, p.entries.length - p.alreadyExistsCount);
        el("summary-permissions").textContent =
          "허용·차단 사이트 권한 " + p.entries.length + "개 (신규 " + newCount + "개 · 기존 유지 " + p.alreadyExistsCount + "개)"
          + (filteredOut ? " · 보안 기준 또는 형식 제한으로 제외한 항목 " + filteredOut + "개" : "")
          + (p.truncated ? " · 최대 규칙 수 한도로 일부만 표시합니다." : "");
        draft.pickers.permissions = showRows("permissions", p.choices);
        if (!p.entries.length) draft.permissions = null;
      }
      review = draft;
      say(draft.bookmarks || draft.history || draft.permissions ? "자료를 확인한 뒤 가져오기를 누르세요." : "선택한 자료에 추가할 항목이 없습니다.");
    } catch (error) {
      clearReview();
      say(error.message || "미리보기를 준비하지 못했습니다.", true);
    } finally {
      busy = "";
      controls();
      if (!el("apply").disabled) el("apply").focus();
    }
  };
  el("discard").onclick = () => { clearReview(); say("미리보기를 닫았습니다."); el("prepare").focus(); };
  el("stop").onclick = () => { stopRequested = true; controls(); say("처리 중인 주소 다음에 멈춥니다."); };

  el("apply").onclick = async () => {
    if (busy || !review || el("apply").disabled) return;
    if (!review.attempted) {
      for (const kind of ["bookmarks", "history", "permissions"]) {
        if (!review[kind]) continue;
        const keys = review.pickers[kind].keys;
        review[kind] = keys.size ? actions.selectForImport(review[kind], keys) : null;
        if (!keys.size) el("result-" + kind).textContent = "선택한 항목이 없습니다.";
      }
      review.attempted = true;
    }
    busy = "apply";
    stopRequested = false;
    controls();
    say("선택한 자료를 가져오고 있습니다.");
    if (review.bookmarks) {
      try {
        const result = await actions.applyBookmarks(review.bookmarks, chrome.bookmarks, navigator.locks);
        el("result-bookmarks").textContent = "북마크 " + result.added + "개 추가 · 폴더 " + result.folders + "개 생성 · 건너뜀 " + result.skipped + "개";
        review.bookmarks = null;
      } catch (error) {
        const count = error.progress;
        el("result-bookmarks").textContent = (count ? "북마크 " + count.added + "개와 폴더 " + count.folders + "개를 추가한 뒤 멈췄습니다. " : "")
          + (error.message || "북마크를 가져오지 못했습니다.");
      }
    }
    if (review.history) {
      busy = "history";
      controls();
      const output = el("result-history");
      try {
        const result = await actions.applyHistory(review.history, chrome.history, navigator.locks,
          (done, total) => { if (done % 25 === 0 || done === total) output.textContent = "방문 주소 " + done + " / " + total + "개 처리"; },
          () => stopRequested);
        output.textContent = "이번 시도에서 방문 주소 " + result.added + "개 추가 · 기존 주소 " + result.skipped + "개 · 실패 " + result.failed + "개"
          + (result.remaining ? " · 미처리 " + result.remaining + "개" : "");
        if (!result.failed && !result.remaining) review.history = null;
      } catch (error) { output.textContent = error.message || "방문 기록을 가져오지 못했습니다."; }
    }
    if (review.permissions) {
      const output = el("result-permissions");
      try {
        const result = await actions.applyPermissions(review.permissions, review.profileId, request, navigator.locks);
        output.textContent = "사이트 권한 " + result.added + "개 적용 · 기존 규칙 유지 " + result.skippedExisting + "개";
        review.permissions = null;
      } catch (error) { output.textContent = error.message || "사이트 권한을 적용하지 못했습니다."; }
    }
    busy = "";
    controls();
    say(review.bookmarks || review.history || review.permissions ? "일부 자료가 남았습니다. 결과를 확인한 뒤 다시 시도할 수 있습니다." : "가져오기를 마쳤습니다.");
  };
  controls();
})();
