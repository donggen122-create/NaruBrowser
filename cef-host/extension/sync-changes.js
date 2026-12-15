// The local inbox contains metadata from the account's object feed. Opening a live row
// hands off to the existing versioned transfer preview, which reads the current copy.
/** @param {any} root */
(function (root) {
  "use strict";
  const r = /** @type {any} */ (root);
  const nodeRequire = typeof require === "function" ? require : null;
  const node = typeof module === "object" && module.exports && nodeRequire;
  const cloud = node ? nodeRequire("./cloud-sync.js") : (r.NaruCloudSync || {});
  const { SyncError } = cloud;
  const prefix = "naru.syncChanges.v1.";
  const types = { bookmark:"북마크", folder:"북마크 폴더", group:"탭 그룹", unknown:"유형 미확인" };
  const shortcutId = "naru-newtab-shortcuts-v1";
  const groupPrefix = "naru-tabgroup-";
  const maxObjects = 2048, pageSize = 32, pagesPerClick = 8, listSize = 32;
  const invalidPage = "서버의 변경 목록을 확인하지 못했습니다. 마지막으로 저장한 위치에서 다시 확인하세요.";
  const invalidState = "이 계정의 조회 기록을 읽을 수 없습니다. 조회 기록을 지우고 다시 확인하세요.";
  const safe = (n) => Number.isSafeInteger(n) && n >= 0;
  const validId = (id) => typeof id === "string" && /^[a-z0-9_-]{1,64}$/i.test(id);
  const groupId = /^naru-tabgroup-[a-z0-9][a-z0-9-]{1,38}[a-z0-9]$/;
  const validTitle = (s) => typeof s === "string" && s.length <= 512;
  const storageKey = (server) => prefix + JSON.stringify([server.endpoint, server.account_id]);
  const fresh = (generation) => ({ generation, cursor:0, seen:0, rows:[] });

  function stored(raw) {
    if (!raw || typeof raw.generation !== "string" || !/^[a-f0-9-]{36}$/i.test(raw.generation) ||
        !safe(raw.cursor) || !safe(raw.seen) || raw.seen > raw.cursor || !Array.isArray(raw.rows) || raw.rows.length > maxObjects) throw new SyncError(invalidState);
    if (raw.shortcuts !== undefined && (!raw.shortcuts || !safe(raw.shortcuts.version) || !raw.shortcuts.version ||
        typeof raw.shortcuts.deleted !== "boolean" || !safe(raw.shortcuts.seen) || raw.shortcuts.seen > raw.shortcuts.version)) throw new SyncError(invalidState);
    if (raw.hasMore !== undefined && typeof raw.hasMore !== "boolean") throw new SyncError(invalidState);
    const ids = new Set(), cursors = new Set();
    for (const row of raw.rows) {
      if (!row || !validId(row.id) || ids.has(row.id) || !safe(row.cursor) || !safe(row.version) || !row.version ||
          row.version > row.cursor || row.cursor > raw.cursor || cursors.has(row.cursor) || !Object.hasOwn(types,row.kind) ||
          typeof row.deleted !== "boolean" || (!row.deleted && row.kind === "unknown") || (row.kind === "group" && !groupId.test(row.id)) || !validTitle(row.title)) throw new SyncError(invalidState);
      ids.add(row.id); cursors.add(row.cursor);
    }
    return raw;
  }

  // Shortcuts have their own version and may share an ID with an unrelated bookmark.
  function applyShortcutMetadata(state, copy) {
    if (!copy || copy.id !== shortcutId || !safe(copy.version) || typeof copy.deleted !== "boolean" ||
        (!copy.version && copy.deleted)) throw new SyncError(invalidPage);
    const previous = state.shortcuts;
    if (previous && (copy.version < previous.version || (copy.version === previous.version && copy.deleted !== previous.deleted))) {
      throw new SyncError("서버 바로가기 버전이 이 기기의 기록과 맞지 않습니다. 조회 기록을 지운 뒤 다시 확인하세요.");
    }
    if (!copy.version || copy.version === previous?.version) return state;
    return {...state, shortcuts:{version:copy.version, deleted:copy.deleted, seen:previous?.seen ?? 0}};
  }

  function applyPage(state, page) {
    if (!page || !Array.isArray(page.changes) || page.changes.length > pageSize || typeof page.has_more !== "boolean" ||
        !safe(page.next_cursor) || (page.has_more && !page.changes.length)) throw new SyncError(invalidPage);
    let cursor = state.cursor;
    const seenIds = new Set(), rows = new Map(state.rows.map(row => [row.id,row]));
    for (const change of page.changes) {
      if (!change || !validId(change.id) || seenIds.has(change.id) || !safe(change.cursor) || change.cursor <= cursor ||
          !safe(change.version) || !change.version || change.version > change.cursor) throw new SyncError(invalidPage);
      const { id, version, kind } = change;
      const previous = rows.get(id);
      if (previous && previous.version >= version) throw new SyncError(invalidPage);
      cursor = change.cursor;
      seenIds.add(id);
      if (kind === "other") rows.delete(id);
      else if (kind === "deleted") rows.set(id, { id, version, cursor, kind:previous?.kind ?? "unknown", title:previous?.title ?? "", deleted:true });
      else if (Object.hasOwn(types,kind) && kind !== "unknown" && (kind !== "group" || groupId.test(id)) && validTitle(change.title))
        rows.set(id, { id, version, cursor, kind, title:change.title, deleted:false });
      else throw new SyncError(invalidPage);
    }
    if (cursor !== page.next_cursor || rows.size > maxObjects) throw new SyncError(invalidPage);
    const next = { ...state, cursor, rows:[...rows.values()] };
    if (page.has_more) next.hasMore = true;
    else delete next.hasMore;
    return next;
  }

  function mount({doc, win, chrome, api, follows = r.NaruBookmarkFollows, groupFollows = r.NaruGroupFollows, merkle = r.NaruSyncMerkle}) {
    const el = id => doc.getElementById("sync-changes-" + id);
    const fetchButton = el("fetch"), local = el("local"), seen = el("seen"), list = el("list"), more = el("more");
    const filter = el("filter"), history = el("history");
    const status = el("status"), reset = el("reset"), box = el("reset-box"), yes = el("reset-yes"), no = el("reset-no");
    const fields = ["endpoint","account","token"].map(id=>doc.getElementById("sync-" + id));
    const area = chrome.storage?.local, locks = win.navigator?.locks;
    if (!fetchButton || !area || !locks || !win.crypto?.randomUUID || chrome.extension?.inIncognitoContext) return;

    let busy = false, epoch = 0, shown = null, visible = listSize, canReset = false, resetting = false, hasMore = false;
    const server = () => cloud.serverOf({ endpoint:fields[0].value, account_id:fields[1].value });
    function say(text, error = false) {
      status.textContent = text;
      if (error) status.setAttribute("data-error","");
      else status.removeAttribute("data-error");
    }
    function context() {
      const destination = server(), token = fields[2].value.trim();
      return { destination, token, key:storageKey(destination), epoch };
    }
    function current(ctx) {
      try { return ctx.epoch === epoch && storageKey(server()) === ctx.key && fields[2].value.trim() === ctx.token; }
      catch { return false; }
    }
    function ensure(ctx) {
      if (!current(ctx)) throw new SyncError("연결 정보가 바뀌었습니다.");
    }
    function review(row) {
      if (busy || row.deleted || !shown) return;
      if (row.kind === "shortcuts") {
        const read = doc.getElementById("sync-shortcuts-read");
        if (read.disabled) { say("현재 바로가기 전송 작업과 연결 상태를 확인하세요.",true); return; }
        read.focus();
        read.click();
        return;
      }
      const group = row.kind === "group";
      const input = doc.getElementById(group ? "sync-group-id" : "sync-object");
      const read = doc.getElementById(group ? "sync-group-read" : "sync-read");
      if (input.disabled) { say("현재 전송 작업이 끝난 뒤 다시 여세요.",true); return; }
      input.value = group ? row.id.slice(groupPrefix.length) : row.id;
      input.dispatchEvent(new Event("input",{bubbles:true}));
      if (read.disabled) { say("기기 토큰과 연결 정보를 확인한 뒤 서버 사본을 여세요.",true); return; }
      read.focus();
      read.click();
    }
    function render() {
      let ctx;
      try { ctx = context(); } catch { /* incomplete connection inputs */ }
      fetchButton.disabled = busy || !ctx || !cloud.TOKEN.test(ctx.token);
      fetchButton.textContent = hasMore ? "다음 변경 확인" : "새 변경 확인";
      local.disabled = busy || !ctx;
      const all = shown ? [...shown.rows].sort((a,b)=>b.cursor-a.cursor) : [];
      if (shown?.shortcuts) all.unshift({id:shortcutId, kind:"shortcuts", ...shown.shortcuts});
      const isUnread = row => row.kind === "shortcuts" ? row.version > row.seen : row.cursor > shown.seen;
      const unread = all.filter(isUnread);
      const entries = history.checked ? all : unread;
      filter.hidden = !all.length;
      seen.disabled = busy || !unread.length;
      seen.textContent = unread.length ? "목록 " + unread.length + "개 전체 읽음" : "목록 전체 읽음";
      reset.hidden = !canReset || resetting;
      reset.disabled = busy;
      box.hidden = !resetting;
      yes.disabled = no.disabled = busy;
      more.hidden = entries.length <= visible;
      list.replaceChildren();
      for (const row of entries.slice(0,visible)) {
        const item = doc.createElement("li");
        item.setAttribute("data-change-id",row.id);
        item.setAttribute("data-change-kind",row.kind);
        item.setAttribute("data-change-deleted",String(row.deleted));
        const label = doc.createElement("strong");
        label.textContent = (row.deleted ? "삭제됨 · " : "") + (row.kind === "shortcuts" ? "새 탭 바로가기" : types[row.kind]) + (row.title ? " · " + row.title : "");
        const info = doc.createElement("p");
        info.className = "sync-muted";
        info.textContent = "ID " + row.id + " · 버전 " + row.version + (history.checked && !isUnread(row) ? " · 읽음" : "");
        item.appendChild(label); item.appendChild(info);
        if (!row.deleted) {
          const button = doc.createElement("button");
          button.type = "button"; button.className = "sync-button"; button.textContent = "서버 사본 보기";
          button.setAttribute("data-change-review",row.id);
          button.disabled = fetchButton.disabled;
          button.addEventListener("click",()=>review(row));
          item.appendChild(button);
        }
        list.appendChild(item);
      }
    }

    function clearView() {
      epoch++;
      history.checked = false;
      shown = null; visible = listSize; resetting = false; canReset = false; hasMore = false;
      say(""); render();
    }
    async function load(key) {
      const result = await area.get(key);
      return result[key] === undefined ? null : stored(result[key]);
    }
    async function run(action) {
      if (busy) return;
      let ctx;
      try { ctx = context(); } catch (error) { say(error.message,true); return; }
      busy = true; resetting = false; render();
      try { await action(ctx); }
      catch (error) {
        if (current(ctx)) {
          if (error instanceof SyncError && error.message === invalidState) canReset = true;
          const message = error instanceof SyncError ? error.message : "조회 기록을 읽거나 저장하지 못했습니다. 저장 공간과 연결을 확인하세요.";
          say(message,true);
        }
      } finally { busy = false; render(); }
    }
    fetchButton.addEventListener("click", () => run(async ctx => {
      say("서버에서 바뀐 사본을 확인하는 중입니다.");
      let generation;
      let skipChanges = false;
      /** @type {any} */
      let merkleResult = null;
      /** @type {any} */
      let bootstrapRoot = null;
      const merkleTransport = merkle ? {
        root: () => cloud.requestDevice(cmd => api.command(cmd), ctx.destination, ctx.token, "merkle_root"),
        node: (p) => cloud.requestDevice(cmd => api.command(cmd), { ...ctx.destination, object_id: p }, ctx.token, "merkle_node"),
        leaves: (p) => cloud.requestDevice(cmd => api.command(cmd), { ...ctx.destination, object_id: p }, ctx.token, "merkle_leaves"),
      } : null;

      if (merkle && merkleTransport) {
        await locks.request(ctx.key, async () => {
          ensure(ctx);
          const previous = await load(ctx.key);
          ensure(ctx);
          const prevHasMore = !!(previous && (previous.hasMore === true || previous.has_more === true));
          if (previous && !prevHasMore) {
            generation = previous.generation;
            const cached = await merkle.load(area, ctx.destination, previous.generation);
            ensure(ctx);
            merkleResult = await merkle.diff({
              transport: merkleTransport,
              cached,
              generation: previous.generation,
              maxRequests: 32,
            });
            ensure(ctx);
            if (merkleResult.mode === "error") throw cloud.errorForStatus(merkleResult.status);
            if (merkleResult.mode === "unchanged") {
              shown = previous; canReset = true; hasMore = false; skipChanges = true;
            }
          } else if (!previous) {
            const boot = await merkle.bootstrapRoot(merkleTransport);
            ensure(ctx);
            if (boot.status === "error") throw cloud.errorForStatus(boot.code);
            if (boot.status === "ok") bootstrapRoot = boot.root;
          }
        });
      }

      if (!skipChanges) {
        for (let i = 0; i < pagesPerClick; i++) {
          const morePages = await locks.request(ctx.key, async () => {
            ensure(ctx);
            const previous = await load(ctx.key);
            ensure(ctx);
            if (generation && previous?.generation !== generation) throw new SyncError("다른 창에서 조회 기록을 지웠습니다. 다시 확인하세요.");
            const base = previous ?? fresh(win.crypto.randomUUID());
            generation = base.generation;
            const reply = await cloud.requestDevice(cmd=>api.command(cmd),ctx.destination,ctx.token,"object_changes",{after:base.cursor});
            ensure(ctx);
            if (reply.status === 400 && reply.body?.error === "cursor_ahead") {
              canReset = true;
              throw new SyncError("서버의 변경 이력이 이 기기의 확인 위치보다 짧습니다. 조회 기록을 지운 뒤 처음부터 확인하세요.");
            }
            if (reply.status !== 200) throw cloud.errorForStatus(reply.status);
            const updated = applyPage(base,reply.body);
            if (!previous || updated.cursor !== base.cursor || !!updated.hasMore !== !!base.hasMore) await area.set({[ctx.key]:updated});
            ensure(ctx);
            shown = updated; canReset = true; hasMore = reply.body.has_more;
            return hasMore;
          });
          if (!morePages) break;
        }
        if (!hasMore && merkle && merkleTransport && (merkleResult || bootstrapRoot)) {
          await locks.request(ctx.key, async () => {
            ensure(ctx);
            const latest = await load(ctx.key);
            ensure(ctx);
            if (!latest || latest.generation !== generation || latest.hasMore === true) return;
            try {
              if (merkleResult) {
                await merkle.commitAfterSync({
                  area,
                  server: ctx.destination,
                  transport: merkleTransport,
                  generation,
                  diffResult: merkleResult,
                });
              } else if (bootstrapRoot) {
                await merkle.save(area, ctx.destination, merkle.minimalSnapshot(generation, bootstrapRoot));
              }
            } catch {
              // Merkle cache persistence failure must not abort durable changes cursor or followups.
            }
            ensure(ctx);
          });
        }
      }
      ensure(ctx);
      const summaries = [];
      for (const handler of [follows, groupFollows]) {
        if (!handler) continue;
        const summary = await handler.receive(ctx.destination, ctx.token, shown.rows, () => ensure(ctx));
        if (summary) summaries.push(summary);
        ensure(ctx);
      }
      await locks.request(ctx.key, async () => {
        ensure(ctx);
        const latest = await load(ctx.key);
        if (!latest || latest.generation !== generation) throw new SyncError("다른 창에서 조회 기록이 바뀌었습니다. 다시 확인하세요.");
        ensure(ctx);
        const reply = await cloud.requestDevice(cmd=>api.command(cmd),ctx.destination,ctx.token,"shortcut_change_metadata");
        ensure(ctx);
        if (reply.status === 404) { shown = latest; return; }
        if (reply.status !== 200) throw cloud.errorForStatus(reply.status);
        const next = applyShortcutMetadata(latest,reply.body);
        if (next !== latest) await area.set({[ctx.key]:next});
        ensure(ctx);
        shown = next;
      });
      const followStatus = summaries.join(" ");
      const count = shown.rows.filter(row=>row.cursor > shown.seen).length + Number(!!shown.shortcuts && shown.shortcuts.version > shown.shortcuts.seen);
      say((count ? "읽지 않은 변경 " + count + "개." : "읽지 않은 변경이 없습니다.") + (hasMore ? " 서버에 다음 변경이 있습니다." : "") + (followStatus ? " " + followStatus : ""));
    }));
    local.addEventListener("click", () => run(async ctx => {
      const state = await locks.request(ctx.key,()=>load(ctx.key));
      ensure(ctx);
      shown = state; canReset = !!state; hasMore = false; visible = listSize;
      say(state ? "이 프로필에 저장된 목록입니다." : "이 계정의 조회 기록이 없습니다.");
    }));
    seen.addEventListener("click", () => {
      const displayed = shown;
      if (!displayed) return;
      return run(ctx=>locks.request(ctx.key,async () => {
        ensure(ctx);
        const latest = await load(ctx.key);
        ensure(ctx);
        if (!latest || latest.generation !== displayed.generation) throw new SyncError("다른 창에서 조회 기록이 바뀌었습니다. 목록을 다시 여세요.");
        const updated = {...latest, seen:Math.max(latest.seen,displayed.cursor)};
        if (latest.shortcuts && displayed.shortcuts) updated.shortcuts = {...latest.shortcuts,
          seen:Math.max(latest.shortcuts.seen,displayed.shortcuts.version)};
        await area.set({[ctx.key]:updated});
        ensure(ctx);
        shown = updated; visible = listSize;
        say("확인한 목록을 읽음으로 표시했습니다.");
      }));
    });
    history.addEventListener("change",()=>{ visible = listSize; render(); });
    more.addEventListener("click",()=>{ visible += listSize; render(); });
    reset.addEventListener("click",()=>{ resetting = true; render(); no.focus(); });
    no.addEventListener("click",()=>{ resetting = false; render(); reset.focus(); });
    yes.addEventListener("click",()=> {
      if (!resetting) return;
      return run(ctx=>locks.request(ctx.key,async () => {
        ensure(ctx);
        await area.remove(ctx.key);
        if (merkle) await merkle.clear(area, ctx.destination);
        ensure(ctx);
        shown = null; history.checked = false; canReset = false; hasMore = false; visible = listSize;
        say("이 프로필의 조회 기록을 지웠습니다. 다음 확인은 처음부터 시작합니다.");
      }));
    });
    fields.forEach(input=>input.addEventListener("input",clearView));
    win.addEventListener("naru-sync-connection-changed",clearView);
    win.addEventListener("pagehide",clearView);
    win.addEventListener("pageshow",render);
    render();
  }

  const exported = { applyPage, applyShortcutMetadata, fresh, stored, storageKey, mount };
  if (node) module.exports = exported;
  else {
    r.NaruSyncChanges = exported;
    if (r.document) mount({doc:r.document,win:r,chrome:r.chrome,api:r.naruApi});
  }
})(typeof globalThis !== "undefined" ? globalThis : this);
