// One explicitly chosen saved tab group moved between the user's own Naru profiles through the native
// Naru server client (object_get / object_put with expected_version). Nothing happens on its own: every
// network request and every local save follows a click, uploads and saves follow a visible preview,
// and a preview is dropped as soon as the server, account, token, transfer ID or selection changes.
// Receiving only writes a NEW local saved group (never overwrites one, never opens tabs).
// "서버의 저장 그룹 찾기" is a separate explicit click that lists metadata only (name, color, tab count,
// transfer ID, version); choosing an item merely fills the transfer ID field.
/** @param {any} root */
(function (root) {
  "use strict";

  const r = /** @type {any} */ (root);
  const nodeRequire = typeof require === "function" ? require : null;
  const node = typeof module === "object" && module.exports && nodeRequire;
  const cloud = node ? nodeRequire("./cloud-sync.js") : (r.NaruCloudSync || {});
  const groups = node ? nodeRequire("./saved-tab-groups.js") : (r.NaruSavedTabGroups || {});

  const OBJECT_PREFIX = "naru-tabgroup-"; // distinct namespace: never collides with bookmark objects
  const TRANSFER_RE = /^[a-z0-9][a-z0-9-]{1,38}[a-z0-9]$/; // 3..40 chars; prefix + 40 stays within 64
  const COLOR_KO = { grey: "회색", blue: "파랑", red: "빨강", yellow: "노랑", green: "초록", pink: "분홍", purple: "보라", cyan: "청록", orange: "주황" };
  const STALE = "입력이나 선택이 바뀌어 이전 미리 보기는 취소했습니다. 다시 미리 보세요.";
  class GroupError extends Error {}

  function describeGroup(group) {
    return `그룹 이름 ${group.name} · 그룹 제목 ${group.title || "(없음)"} · 색 ${COLOR_KO[group.color]} · 탭 ${group.tabs.length}개`;
  }

  function transferIdOf(raw) {
    const id = typeof raw === "string" ? raw.trim().toLowerCase() : "";
    if (!TRANSFER_RE.test(id)) {
      throw new GroupError("전송 ID는 영문 소문자, 숫자, 붙임표로 3~40자여야 하고 붙임표로 시작하거나 끝날 수 없습니다. 예: my-reading-list");
    }
    return id;
  }

  // The device-service target of a transfer ID (server/account validated like the bookmark page).
  function targetOf({ endpoint, account_id, transfer_id }) {
    let server;
    try { server = cloud.serverOf({ endpoint, account_id }); } catch (error) { throw new GroupError(error.message); }
    return { ...server, object_id: OBJECT_PREFIX + transferIdOf(transfer_id) };
  }

  function remoteOf(body, id) {
    if (!body || body.id !== id || !Number.isSafeInteger(body.version) || body.version < 1 || typeof body.deleted !== "boolean") {
      throw new GroupError("서버의 버전 정보를 확인할 수 없습니다.");
    }
    if (body.deleted) return { version: body.version, deleted: true, group: null };
    if (!body.value || body.value.kind !== groups.WIRE_KIND) {
      throw new GroupError("이 전송 ID에는 나루 탭 그룹이 아닌 다른 객체가 있습니다. 건드리지 않았습니다. 다른 전송 ID를 쓰세요.");
    }
    const group = groups.wireValueOf(body.value);
    if (!group) throw new GroupError("서버의 탭 그룹 사본 형식이나 크기, 주소가 올바르지 않아 사용하지 않습니다.");
    return { version: body.version, deleted: false, group };
  }

  const statusError = (status) => new GroupError(cloud.errorForStatus(status).message);

  // One page of the server's saved-group list: metadata only (no web addresses), at most MAX_PAGE
  // entries, strictly ascending by transfer ID and strictly after `after`. Anything else is refused.
  const MAX_PAGE = 50;
  const FOUND_KEYS = "color,id,tab_count,title,version";
  const UNSUPPORTED = "이 나루 서버는 저장 그룹 찾기를 지원하지 않습니다. 전송 ID를 직접 입력해 그대로 보내고 받을 수 있습니다.";
  function copiesOf(body, after) {
    const bad = () => new GroupError("서버의 저장 그룹 목록을 확인할 수 없습니다.");
    if (!body || typeof body !== "object" || Array.isArray(body) || !Array.isArray(body.copies) || body.copies.length > MAX_PAGE) throw bad();
    const top = Object.keys(body).sort().join(",");
    if (top !== "copies" && top !== "copies,next_after") throw bad();
    let previous = after || "";
    const copies = body.copies.map((copy) => {
      if (!copy || typeof copy !== "object" || Array.isArray(copy) || Object.keys(copy).sort().join(",") !== FOUND_KEYS ||
          typeof copy.id !== "string" || !TRANSFER_RE.test(copy.id) || copy.id <= previous ||
          !Number.isSafeInteger(copy.version) || copy.version < 1 ||
          typeof copy.title !== "string" || !copy.title.trim() || copy.title.length > groups.MAX_NAME ||
          typeof copy.color !== "string" || !Object.prototype.hasOwnProperty.call(COLOR_KO, copy.color) ||
          !Number.isSafeInteger(copy.tab_count) || copy.tab_count < 1 || copy.tab_count > groups.MAX_TABS) throw bad();
      previous = copy.id;
      return { id: copy.id, title: copy.title, color: copy.color, tabCount: copy.tab_count, version: copy.version };
    });
    const next = body.next_after;
    if (next !== undefined && (!copies.length || next !== previous)) throw bad();
    return { copies, next: next === undefined ? null : next };
  }

  function createGroupSync(command) {
    async function request(target, token, operation, body) {
      try {
        return await cloud.requestDevice(command, target, token, operation, body);
      } catch (error) {
        throw new GroupError(error instanceof cloud.SyncError ? error.message : "나루 서버에 연결하지 못했습니다. 서버 주소와 연결 상태를 확인하세요.");
      }
    }

    // One object_get. version 0 = nothing there. Anything that is not a Naru tab group throws.
    async function read(target, token) {
      const reply = await request(target, token, "object_get");
      if (reply.status === 404) return { version: 0, deleted: false, group: null };
      if (reply.status !== 200) throw statusError(reply.status);
      return remoteOf(reply.body, target.object_id);
    }

    // What an upload would do, decided from the server state at preview time.
    async function previewUpload(target, token, value) {
      const remote = await read(target, token);
      const mode = remote.group
        ? (groups.contentKey(remote.group) === groups.contentKey(value) ? "same" : "replace")
        : remote.deleted ? "restore" : "create";
      return { mode, version: remote.version, remote: remote.group };
    }

    // One guarded object_put at exactly the previewed version. Never retried, never merged.
    async function commitUpload(target, token, value, plan) {
      if (!plan || plan.mode === "same") throw new GroupError("올릴 변경이 없습니다.");
      const checked = groups.wireValueOf(value);
      if (!checked) throw new GroupError("올릴 수 없는 그룹입니다.");
      const reply = await request(target, token, "object_put", { expected_version: plan.version, value: checked });
      if (reply.status === 409) {
        const current = reply.body?.current_version;
        return { ok: false, current: Number.isSafeInteger(current) && current >= 0 ? current : null };
      }
      if (reply.status !== 200) throw statusError(reply.status);
      let saved;
      try { saved = remoteOf(reply.body, target.object_id); } catch (_) { saved = null; }
      if (!saved || saved.version !== plan.version + 1 || !saved.group || groups.contentKey(saved.group) !== groups.contentKey(checked)) {
        throw new GroupError("서버에 저장된 사본을 확인할 수 없습니다. 서버 버전을 다시 읽어 확인하세요.");
      }
      return { ok: true, version: saved.version };
    }

    // One explicit page of saved groups on the account. Never reads a group value, never writes.
    // An older server without the route answers 404; that only means "no discovery".
    async function listGroups(server, token, after) {
      if (after && !TRANSFER_RE.test(after)) throw new GroupError("목록을 다시 불러오세요.");
      const reply = await request({ ...server, ...(after ? { object_id: after } : {}) }, token, "tab_group_copies_list");
      if (reply.status === 404) throw new GroupError(UNSUPPORTED);
      if (reply.status !== 200) throw statusError(reply.status);
      return copiesOf(reply.body, after);
    }

    // One guarded object_delete at exactly the previewed version of a previewed tab group copy.
    // Never retried, never re-read on its own. Touches only the server; local data is not its business.
    const UNKNOWN = "삭제 결과를 확인하지 못했습니다. 삭제 요청은 다시 보내지 않았습니다. 서버에서 읽어 미리 보기로 현재 상태를 확인하세요.";
    async function deleteCopy(target, token, version) {
      if (!Number.isSafeInteger(version) || version < 1) throw new GroupError("삭제하려면 먼저 서버 사본을 읽어 미리 보세요.");
      if (!cloud.TOKEN.test(token)) throw new GroupError("기기 ID와 비밀 값으로 구성된 기기 토큰을 입력하세요.");
      let reply;
      try { reply = await request(target, token, "object_delete", { expected_version: version }); } catch (_) { throw new GroupError(UNKNOWN); }
      if (reply.status === 409) {
        const current = reply.body?.current_version;
        return { ok: false, current: Number.isSafeInteger(current) && current >= 0 ? current : null };
      }
      if (reply.status !== 200) {
        if ([401, 403].includes(reply.status)) throw statusError(reply.status);
        throw new GroupError(UNKNOWN);
      }
      let saved;
      try { saved = remoteOf(reply.body, target.object_id); } catch (_) { saved = null; }
      if (!saved || !saved.deleted || saved.version !== version + 1) throw new GroupError(UNKNOWN);
      return { ok: true, version: saved.version };
    }

    return { read, previewUpload, commitUpload, listGroups, deleteCopy };
  }

  function mount({ doc, win, api, chrome, outbox = cloud.outbox }) {
    const $ = (name) => doc.getElementById(name);
    const el = {
      endpoint: $("sync-endpoint"), account: $("sync-account"), token: $("sync-token"),
      id: $("sync-group-id"), select: $("sync-group-select"), refresh: $("sync-group-refresh"),
      localNote: $("sync-group-local-summary"), uploadPreview: $("sync-group-upload-preview"), read: $("sync-group-read"),
      box: $("sync-group-preview"), heading: $("sync-group-preview-title"), meta: $("sync-group-preview-meta"),
      urls: $("sync-group-preview-urls"), note: $("sync-group-preview-note"),
      confirm: $("sync-group-confirm"), cancel: $("sync-group-cancel"), status: $("sync-group-status"),
      del: $("sync-group-delete"), delBox: $("sync-group-delete-confirm"), delNote: $("sync-group-delete-note"),
      delYes: $("sync-group-delete-yes"), delNo: $("sync-group-delete-no"),
      find: $("sync-group-find"), found: $("sync-group-found"), foundMore: $("sync-group-found-more"), foundNote: $("sync-group-found-summary"),
    };
    if (!groups || !cloud || Object.values(el).some((x) => !x)) return Promise.resolve();
    const queueUpload = $("sync-group-queue-upload"), queueDelete = $("sync-group-queue-delete");
    const sync = createGroupSync((body) => api.command(body));
    const FOUND_HINT = "버튼을 눌러 이 계정에 올라온 저장 그룹 목록을 불러옵니다. 웹 주소는 목록에 포함되지 않습니다. 전송 ID를 직접 입력해도 됩니다.";
    const FOUND_STALE = "서버나 계정, 기기 토큰이 바뀌어 이전 목록 결과는 반영하지 않았습니다.";
    let entries = [];
    let busy = false;
    let epoch = 0;
    // The server's group list the user asked for. `listEpoch` changes whenever the connection it came
    // from could have changed; it is separate from `epoch` so listing never cancels a pending preview.
    let found = null; // { key, items, next }
    let listEpoch = 0;
    let shown = null;
    let pending = null; // { mode: "upload"|"receive", session, key, content, value, plan, duplicate }
    // The separate delete confirmation. It is only valid while the very preview it was opened from is.
    let del = null; // { preview, name, tabs, id, version }

    const say = (text, isError = false) => {
      el.status.textContent = text;
      if (isError) el.status.setAttribute("data-error", ""); else el.status.removeAttribute("data-error");
    };
    const sayFound = (text, isError = false) => {
      el.foundNote.textContent = text || FOUND_HINT;
      if (isError) el.foundNote.setAttribute("data-error", ""); else el.foundNote.removeAttribute("data-error");
    };
    const make = (tag, text) => { const x = doc.createElement(tag); x.textContent = text; return x; };
    const clear = (parent) => { while (parent.children.length) parent.removeChild(parent.children[0]); };
    const reason = (code) => ({
      unsupported: "이 환경에서는 저장된 탭 그룹을 읽을 수 없습니다.",
      storage: "저장소를 읽거나 쓰지 못했습니다. 저장 공간이 부족할 수 있습니다.",
      invalid: "그룹 내용이 올바르지 않아 저장하지 않았습니다.",
    })[code] || "작업을 완료하지 못했습니다.";

    // Everything a preview depends on. The token is only compared in memory, never stored anywhere.
    function sessionNow(key) {
      try {
        const target = targetOf({ endpoint: el.endpoint.value, account_id: el.account.value, transfer_id: el.id.value });
        const token = el.token.value.trim();
        if (!cloud.TOKEN.test(token)) return null;
        return { target, token, session: JSON.stringify([target.endpoint, target.account_id, target.object_id, token, key]) };
      } catch (_) { return null; }
    }
    // What a server list depends on: server, account and device token (never the transfer ID).
    function listingNow() {
      try {
        const server = cloud.serverOf({ endpoint: el.endpoint.value, account_id: el.account.value });
        const token = el.token.value.trim();
        if (!cloud.TOKEN.test(token)) return null;
        return { server, token, key: JSON.stringify([server.endpoint, server.account_id, token]) };
      } catch (_) { return null; }
    }
    function invalidateFound() {
      listEpoch += 1;
      found = null;
      sayFound("");
      renderFound();
    }

    function renderFound() {
      const now = listingNow();
      const live = found && now && found.key === now.key ? found : null;
      el.find.disabled = busy || !now;
      el.foundMore.hidden = !live?.next;
      el.foundMore.disabled = busy;
      if (shown !== live || (live && el.found.children.length !== live.items.length)) {
        clear(el.found);
        for (const item of live?.items || []) {
          const button = make("button", `${item.title} · ${COLOR_KO[item.color]} · 탭 ${item.tabCount}개 · 전송 ID ${item.id} · 버전 ${item.version}`);
          button.type = "button";
          button.className = "sync-button sync-copy-item";
          button.setAttribute("data-transfer-id", item.id);
          button.addEventListener("click", () => {
            if (busy) return;
            // Only the transfer ID is filled in: nothing is read, saved or opened until the user acts.
            if (el.id.value.trim().toLowerCase() !== item.id) {
              el.id.value = item.id;
              if (typeof win.Event === "function") el.id.dispatchEvent(new win.Event("input", {bubbles:true}));
              else drop("");
            }
            sayFound(`전송 ID를 ${item.id}(으)로 채웠습니다. 받으려면 '서버에서 읽어 미리 보기'를 누르세요.`);
          });
          el.found.appendChild(button);
        }
        shown = live;
      }
      const chosen = el.id.value.trim().toLowerCase();
      for (const button of el.found.children) {
        button.disabled = busy;
        button.setAttribute("aria-pressed", button.getAttribute("data-transfer-id") === chosen ? "true" : "false");
      }
    }

    const selectedEntry = () => entries.find((e) => e.key === el.select.value) || null;
    const valid = () => !!pending && sessionNow(pending.key)?.session === pending.session && (pending.mode !== "upload" || selectedEntry()?.key === pending.key);

    function render() {
      const ready = !!sessionNow(el.select.value || "");
      const chosen = selectedEntry();
      el.select.disabled = busy || !entries.length;
      el.refresh.disabled = busy || !groups.storageSupported(chrome);
      el.id.disabled = busy;
      el.uploadPreview.disabled = busy || !ready || !chosen || !!groups.wireProblem(chosen);
      el.read.disabled = busy || !ready;
      if (pending && !valid()) { pending = null; }
      el.box.hidden = !pending;
      const live = !!pending;
      if (queueUpload) {
        const same = live && (pending.mode === "upload" ? pending.blocked : chosen && groups.contentKey(chosen) === pending.content);
        queueUpload.disabled = !outbox || el.uploadPreview.disabled || !!same;
      }
      el.confirm.disabled = busy || !live || !!pending.blocked;
      el.cancel.disabled = busy || !live;
      if (del && (!live || del.preview !== pending)) del = null;
      const deletable = live && pending.mode === "receive" && Number.isSafeInteger(pending.version) && pending.version >= 1;
      if (queueDelete) {
        queueDelete.hidden = !deletable || !outbox;
        queueDelete.disabled = busy || !deletable || !!del || !outbox;
      }
      el.del.hidden = !deletable;
      el.del.disabled = busy || !deletable || !!del;
      el.delBox.hidden = !del;
      el.delYes.disabled = busy || !del;
      el.delNo.disabled = busy || !del;
      el.delNote.textContent = del
        ? `그룹 이름 ${del.name} · 탭 ${del.tabs}개 · 전송 ID ${del.id} · 버전 ${del.version}. 서버에 올라온 이 사본 하나만 삭제합니다. 이 기기와 다른 기기의 저장된 탭 그룹과 탭은 바뀌지 않으며, 삭제한 사본은 되돌릴 수 없습니다.`
        : "";
      el.confirm.textContent = !live ? "확인" : pending.mode === "receive" ? "이 기기에 저장" :
        pending.plan.mode === "replace" ? "서버 사본 교체" : "서버에 올리기";
      clear(el.urls);
      if (live) {
        const v = pending.value;
        el.heading.textContent = pending.mode === "upload" ? "서버에 올릴 내용" : "서버에서 읽은 내용";
        el.meta.textContent = `${describeGroup(v)} · 전송 ID ${pending.id}`;
        for (const t of v.tabs) el.urls.appendChild(make("li", t.url));
        el.note.textContent = pending.note;
      }
      renderFound();
    }

    function drop(message) {
      outbox?.invalidate("tab_group");
      epoch += 1;
      pending = null;
      say(message || "");
      render();
    }

    async function loadLocal() {
      const result = await groups.listStored(chrome);
      const previous = el.select.value;
      clear(el.select);
      entries = result.ok ? result.entries : [];
      const first = make("option", entries.length ? "저장한 탭 그룹 선택" : "전송할 수 있는 저장된 탭 그룹이 없습니다");
      first.value = "";
      el.select.appendChild(first);
      for (const e of entries) {
        const problem = groups.wireProblem(e);
        const o = make("option", `${e.name} · 탭 ${e.tabs.length}개${problem ? " (크기·길이 한도 때문에 올릴 수 없음)" : ""}`);
        o.value = e.key;
        o.disabled = !!problem;
        el.select.appendChild(o);
      }
      el.select.value = entries.some((e) => e.key === previous) ? previous : "";
      el.localNote.textContent = result.ok
        ? "탭 정리 화면에서 저장한 그룹만 고를 수 있습니다. 열려 있는 탭은 읽지 않습니다."
        : reason(result.reason);
      return result;
    }

    // `report` is where progress and errors go: the main status line, or the list's own note so that
    // listing never overwrites the message of a pending preview.
    async function action(pendingText, run, report = say) {
      if (busy) return;
      outbox?.invalidate("tab_group");
      busy = true;
      report(pendingText);
      render();
      try { await run(); } catch (error) {
        report(error instanceof GroupError ? error.message : "작업을 완료하지 못했습니다.", true);
      } finally { busy = false; render(); }
    }

    el.find.addEventListener("click", () => action("서버의 저장 그룹을 찾는 중입니다.", async () => {
      const mine = listEpoch;
      const now = listingNow();
      if (!now) throw new GroupError("서버 주소, 계정 ID, 기기 토큰을 확인하세요.");
      const page = await sync.listGroups(now.server, now.token);
      if (mine !== listEpoch || listingNow()?.key !== now.key) { sayFound(FOUND_STALE, true); return; }
      found = { key: now.key, items: page.copies, next: page.next };
      sayFound(page.copies.length ? `저장 그룹 ${page.copies.length}개${page.next ? " · 더 있음" : ""}. 하나를 고르면 전송 ID만 채워집니다.` : "이 계정에 올라온 저장 그룹이 없습니다.");
    }, sayFound));

    el.foundMore.addEventListener("click", () => action("서버의 저장 그룹을 더 불러오는 중입니다.", async () => {
      const mine = listEpoch;
      const now = listingNow();
      const current = found;
      if (!now || !current?.next || current.key !== now.key) throw new GroupError("목록을 다시 불러오세요.");
      const page = await sync.listGroups(now.server, now.token, current.next);
      if (mine !== listEpoch || found !== current || listingNow()?.key !== now.key) { sayFound(FOUND_STALE, true); return; }
      found = { key: current.key, items: current.items.concat(page.copies), next: page.next };
      sayFound(`저장 그룹 ${found.items.length}개${page.next ? " · 더 있음" : ""}. 하나를 고르면 전송 ID만 채워집니다.`);
    }, sayFound));

    async function queuePlan(action) {
      const mine = epoch;
      const key = action === "upload" ? el.select.value : "";
      const session = sessionNow(key);
      if (busy || !session) throw new cloud.SyncError(STALE);
      const reviewed = valid() ? pending : null;
      const expected_version = reviewed?.mode === "receive" ? reviewed.version : reviewed?.plan.version ?? 0;
      let value;
      if (action === "delete") {
        if (reviewed?.mode !== "receive" || !expected_version) throw new cloud.SyncError("먼저 삭제할 서버 사본을 읽어 주세요.");
        value = reviewed.value;
      } else {
        const fresh = await groups.listStored(chrome);
        if (!fresh.ok) throw new cloud.SyncError(reason(fresh.reason));
        const entry = fresh.entries.find((item) => item.key === key);
        value = entry && groups.wireOf(entry);
        if (!value) throw new cloud.SyncError("예약할 탭 그룹을 다시 선택하세요.");
        if (reviewed?.mode === "upload" && groups.contentKey(value) !== reviewed.content)
          throw new cloud.SyncError("미리 본 탭 그룹이 바뀌었습니다. 다시 확인하세요.");
      }
      if (mine !== epoch || sessionNow(key)?.session !== session.session ||
          (action === "upload" && el.select.value !== key) || reviewed !== (valid() ? pending : null)) throw new cloud.SyncError(STALE);
      const previous = reviewed?.mode === "receive" ? reviewed.value : reviewed?.plan.remote;
      if (action === "upload" && previous && groups.contentKey(value) === groups.contentKey(previous)) {
        throw new cloud.SyncError("서버에 이미 같은 내용의 사본이 있습니다.");
      }
      const change = action === "upload" && previous
        ? `확인한 서버 사본 ‘${previous.name}’(탭 ${previous.tabs.length}개)을 아래 내용으로 교체합니다.`
        : action === "upload" && reviewed?.plan.mode === "restore" ? "삭제된 서버 사본을 아래 내용으로 다시 저장합니다." : "";
      return { target: session.target, token: session.token, scope: "tab_group", expected_version, value, groupSummary: describeGroup(value), change };
    }

    for (const [action, button] of [["upload", queueUpload], ["delete", queueDelete]]) {
      button?.addEventListener("click", () => outbox?.prepare(action, button, () => queuePlan(action), "tab_group"));
    }

    el.uploadPreview.addEventListener("click", () => action("서버 상태를 확인하는 중입니다.", async () => {
      const mine = epoch;
      pending = null;
      const fresh = await loadLocal();
      if (!fresh.ok) throw new GroupError(reason(fresh.reason));
      const entry = selectedEntry();
      const value = entry && groups.wireOf(entry);
      if (!entry || !value) throw new GroupError("올릴 그룹을 고르세요. 길이나 크기 한도를 넘는 그룹은 올릴 수 없습니다.");
      const s = sessionNow(entry.key);
      if (!s) throw new GroupError("서버 주소, 계정 ID, 전송 ID, 기기 토큰을 확인하세요.");
      const plan = await sync.previewUpload(s.target, s.token, value);
      if (mine !== epoch || sessionNow(entry.key)?.session !== s.session) { say(STALE, true); return; }
      const notes = {
        create: "서버에 이 전송 ID의 사본이 없습니다. 올리면 아래 웹 주소들이 서버에 저장됩니다.",
        restore: "이 전송 ID의 사본은 삭제된 상태입니다. 올리면 아래 웹 주소들이 서버에 새로 저장됩니다.",
        replace: `서버에 내용이 다른 탭 그룹 사본이 이미 있습니다(그룹 이름 ${plan.remote?.name}, 탭 ${plan.remote?.tabs.length}개, 버전 ${plan.version}). 올리면 그 사본이 아래 내용으로 교체되며, 자동으로 합치지 않습니다.`,
        same: "서버에 이미 같은 내용의 사본이 있어 올릴 것이 없습니다.",
      };
      pending = { mode: "upload", id: transferIdOf(el.id.value), session: s.session, key: entry.key, value, plan,
        content: groups.contentKey(value), blocked: plan.mode === "same", note: notes[plan.mode] };
      say("미리 보기입니다. 아직 서버에 올리지 않았습니다.");
    }));

    el.read.addEventListener("click", () => action("서버 사본을 읽는 중입니다.", async () => {
      const mine = epoch;
      pending = null;
      const s = sessionNow("");
      if (!s) throw new GroupError("서버 주소, 계정 ID, 전송 ID, 기기 토큰을 확인하세요.");
      const remote = await sync.read(s.target, s.token);
      if (mine !== epoch || sessionNow("")?.session !== s.session) { say(STALE, true); return; }
      if (remote.deleted) throw new GroupError("이 전송 ID의 사본은 삭제되었습니다.");
      if (!remote.group) throw new GroupError("이 전송 ID로 올라온 탭 그룹이 없습니다. 보내는 쪽의 전송 ID와 서버, 계정을 확인하세요.");
      const stored = await groups.listStored(chrome);
      const duplicate = stored.ok && stored.entries.some((e) => groups.contentKey(e) === groups.contentKey(remote.group));
      pending = { mode: "receive", id: transferIdOf(el.id.value), session: s.session, key: "", value: remote.group, plan: null, version: remote.version,
        content: groups.contentKey(remote.group), blocked: duplicate,
        note: duplicate ? "같은 내용의 그룹이 이 기기에 이미 있어 저장할 것이 없습니다."
          : "저장하면 이 기기의 저장된 탭 그룹 목록에 새 항목으로 추가됩니다. 탭은 열지 않으며 기존 그룹은 바꾸지 않습니다." };
      say("미리 보기입니다. 아직 이 기기에 저장하지 않았습니다.");
    }));

    el.confirm.addEventListener("click", () => action("처리하는 중입니다.", async () => {
      const current = pending;
      if (!current || !valid()) { drop(STALE); return; }
      const s = sessionNow(current.key);
      const confirmedEpoch = epoch;
      const stillCurrent = () => epoch === confirmedEpoch && sessionNow(current.key)?.session === current.session;
      pending = null;
      if (current.mode === "upload") {
        // The chosen group must still say exactly what was previewed.
        const fresh = await loadLocal();
        const entry = fresh.ok ? fresh.entries.find((e) => e.key === current.key) : null;
        const value = entry && groups.wireOf(entry);
        if (!value || groups.contentKey(value) !== current.content) { say("선택한 그룹이 바뀌어 올리지 않았습니다. 다시 미리 보세요.", true); return; }
        if (!s || !stillCurrent() || el.select.value !== current.key) { say(STALE, true); return; }
        const result = await sync.commitUpload(s.target, s.token, value, current.plan);
        epoch += 1;
        say(result.ok
          ? `서버에 올렸습니다. (버전 ${result.version}) 받는 기기에서 같은 전송 ID로 읽을 수 있습니다.`
          : `서버 사본이 그 사이 바뀌어${result.current === null ? "" : `(현재 버전 ${result.current})`} 올리지 않았습니다. 서버 사본은 그대로입니다. 다시 미리 본 뒤 결정하세요.`, !result.ok);
        return;
      }
      const saved = await groups.saveImported(chrome, current.value, stillCurrent);
      if (saved.reason === "stale") { say(STALE, true); return; }
      epoch += 1;
      if (saved.ok) { await loadLocal(); say(`저장했습니다. 웹 주소 ${saved.saved}개를 저장된 탭 그룹 목록에 추가했습니다. 탭은 열지 않았습니다.`); } else if (saved.reason === "duplicate") say("같은 내용의 그룹이 이미 있어 저장하지 않았습니다.");
      else say(reason(saved.reason), true);
    }));

    // Removing the previewed server copy: a second, separate confirmation, then exactly one guarded delete.
    el.del.addEventListener("click", () => {
      if (busy || del || !pending || pending.mode !== "receive" || !valid()) return;
      outbox?.invalidate("tab_group");
      del = { preview: pending, name: pending.value.name, tabs: pending.value.tabs.length, id: pending.id, version: pending.version };
      say("서버 사본 삭제를 확인하세요. 아직 아무것도 삭제하지 않았습니다.");
      render();
    });
    el.delNo.addEventListener("click", () => {
      if (busy || !del) return;
      del = null;
      say("삭제를 취소했습니다. 서버와 이 기기에는 아무것도 바뀌지 않았습니다.");
      render();
    });
    el.delYes.addEventListener("click", () => action("서버 사본을 삭제하는 중입니다.", async () => {
      const current = del;
      if (!current || current.preview !== pending || !valid()) { del = null; drop(STALE); return; }
      const s = sessionNow("");
      if (!s) { del = null; drop(STALE); return; }
      const confirmedEpoch = epoch;
      del = null;
      pending = null; // single use: any outcome needs a fresh explicit read
      let result = null;
      let failure = null;
      try { result = await sync.deleteCopy(s.target, s.token, current.version); } catch (error) { failure = error; }
      // A request may have changed the server: whatever list was shown is no longer trustworthy.
      invalidateFound();
      const unchanged = epoch === confirmedEpoch && sessionNow("")?.session === current.preview.session;
      epoch += 1;
      if (!unchanged) { say("삭제 요청을 보낸 뒤 서버나 계정, 전송 ID가 바뀌어 결과를 반영하지 않았습니다. 서버에서 읽어 미리 보기로 확인하세요.", true); return; }
      if (failure || !result) {
        say(failure instanceof GroupError ? failure.message : "작업을 완료하지 못했습니다.", true);
      } else if (result.ok) {
        say(`서버의 탭 그룹 사본을 삭제했습니다. (버전 ${result.version}) 이 기기의 저장된 탭 그룹과 탭은 바뀌지 않았습니다.`);
      } else {
        say(`서버 사본이 그 사이 바뀌어${result.current === null ? "" : `(현재 버전 ${result.current})`} 삭제하지 않았습니다. 서버 사본은 그대로입니다. 다시 읽어 미리 본 뒤 결정하세요.`, true);
      }
    }));

    el.cancel.addEventListener("click", () => { if (!busy) drop("취소했습니다. 서버와 이 기기에는 아무것도 바뀌지 않았습니다."); });
    el.refresh.addEventListener("click", () => action("저장된 그룹을 읽는 중입니다.", async () => {
      pending = null; epoch += 1;
      const r = await loadLocal();
      say(r.ok ? "" : reason(r.reason), !r.ok);
    }));
    for (const input of [el.endpoint, el.account, el.token, el.id]) input.addEventListener("input", () => { if (!busy) drop(""); else { epoch += 1; pending = null; } });
    // The server list belongs to one server, account and token: any change drops it and any reply in flight.
    for (const input of [el.endpoint, el.account, el.token]) input.addEventListener("input", invalidateFound);
    el.select.addEventListener("change", () => { if (!busy) drop(""); });
    win.addEventListener("naru-sync-connection-changed", () => { invalidateFound(); drop(""); });
    win.addEventListener("pagehide", () => { outbox?.invalidate("tab_group"); listEpoch += 1; found = null; epoch += 1; pending = null; });
    win.addEventListener("pageshow", () => { sayFound(""); render(); });
    sayFound("");

    return action("저장된 탭 그룹을 읽는 중입니다.", async () => {
      const r = await loadLocal();
      say(r.ok ? "" : reason(r.reason), !r.ok);
    });
  }

  const api = { OBJECT_PREFIX, transferIdOf, targetOf, remoteOf, copiesOf, createGroupSync, describeGroup, colorName: color => COLOR_KO[color], mount, GroupError };
  if (node) module.exports = api;
  else {
    r.NaruGroupSync = api;
    if (r.document?.getElementById("sync-group-id")) {
      mount({ doc: r.document, win: r, api: r.naruApi, chrome: r.chrome });
    }
  }
})(typeof globalThis !== "undefined" ? globalThis : this);
