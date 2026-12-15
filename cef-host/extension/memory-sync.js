// Manual copies of saved AI notes, reviewed one at a time.
/** @param {any} root */
(function (root) {
  "use strict";

  const r = /** @type {any} */ (root);
  const nodeRequire = typeof require === "function" ? require : null;
  const node = typeof module === "object" && module.exports && nodeRequire;
  const cloud = node ? nodeRequire("./cloud-sync.js") : (r.NaruCloudSync || {});
  const { SyncError } = cloud;
  const ID = /^m_[0-9a-f]{32}$/;
  const PAGE_SIZE = 50;
  const SERVER_LIMIT = 2048;
  const STALE_CONNECTION = "연결 정보가 바뀌었습니다. 저장 메모 목록을 다시 읽으세요.";
  const STALE_LOCAL = "이 기기의 메모가 바뀌었습니다. 목록을 다시 읽고 비교하세요.";
  const STALE_REMOTE = "서버 사본이 바뀌었습니다. 목록을 다시 읽고 비교하세요.";
  const BAD_LOCAL = "이 기기의 저장 메모를 읽지 못했습니다. 목록을 다시 읽으세요.";
  const BAD_REMOTE = "서버의 저장 메모를 읽지 못했습니다. 목록을 다시 읽으세요.";
  const MODE = {
    upload: { label: "서버에 메모 저장", success: "서버에 메모를 저장했습니다." },
    receive: { label: "이 기기로 메모 가져오기", success: "이 기기에 메모를 가져왔습니다." },
    delete: { label: "서버 사본 삭제 확인", success: "서버 사본을 삭제했습니다." },
  };

  const idOf = (id) => typeof id === "string" && ID.test(id);
  const textOf = (text) => typeof text === "string" && text.length > 0 && [...text].length <= 500;

  function localOf(reply) {
    if (reply?.ok !== true || !Array.isArray(reply.items) || !Array.isArray(reply.trash_ids)) throw new SyncError(BAD_LOCAL);
    const notes = new Map();
    const trash = new Set(reply.trash_ids);
    if (trash.size !== reply.trash_ids.length || reply.trash_ids.some((id) => !idOf(id))) throw new SyncError(BAD_LOCAL);
    for (const item of reply.items) {
      if (!idOf(item?.id) || !textOf(item.text) || typeof item.enabled !== "boolean" || notes.has(item.id) || trash.has(item.id)) {
        throw new SyncError(BAD_LOCAL);
      }
      notes.set(item.id, { text: item.text, enabled: item.enabled, trashed: false });
    }
    return { notes, trash };
  }

  function copyOf(raw, id) {
    if (!idOf(raw?.id) || raw.id !== id || !Number.isSafeInteger(raw.version) || raw.version < 0 ||
        typeof raw.deleted !== "boolean" || (raw.version === 0 && raw.deleted) ||
        ((raw.version === 0 || raw.deleted) ? raw.text !== null : !textOf(raw.text))) throw new SyncError(BAD_REMOTE);
    return { id, version: raw.version, deleted: raw.deleted, text: raw.text };
  }

  function visible(row) { return row.local.text !== null || row.remote.text !== null; }

  function rowOf(id, local, remote) {
    return {
      id,
      local: local.notes.get(id) ?? { text: null, enabled: null, trashed: local.trash.has(id) },
      remote: remote ?? { id, version: 0, deleted: false, text: null },
    };
  }

  function canAct(mode, { local, remote }) {
    if (mode === "delete") return remote.text !== null;
    if (local.text === remote.text) return false;
    if (mode === "upload") return local.text !== null;
    return remote.text !== null && !local.trashed;
  }

  function confirmationOf(mode, { local, remote }) {
    if (mode === "delete") return "이 계정의 서버 사본을 삭제합니다. 다른 기기에 있는 메모는 보존됩니다.";
    if (mode === "receive") return local.text === null ? "서버 본문을 꺼진 상태의 새 메모로 저장합니다." :
      "이 기기의 메모 본문을 서버 본문으로 바꿉니다. 현재 켜짐 상태는 유지합니다.";
    if (remote.deleted) return "이 기기의 본문으로 삭제된 서버 사본을 다시 만듭니다.";
    return remote.text === null ? "이 기기의 메모 본문을 이 계정에 저장합니다." :
      "이 계정의 서버 사본을 이 기기의 본문으로 바꿉니다.";
  }

  function mount({ doc, win, api }) {
    const $ = (id) => doc.getElementById(`sync-memories-${id}`);
    const reload = $("reload"), list = $("list"), status = $("status");
    if (!reload || !list || !status || typeof api?.command !== "function" || win.chrome?.extension?.inIncognitoContext) return;
    const fields = ["endpoint", "account", "token"].map((id) => doc.getElementById(`sync-${id}`));
    const [endpoint, account, token] = fields;
    const panel = $("review"), title = $("review-title"), target = $("target"), localText = $("local-text");
    const localState = $("local-state"), remoteText = $("remote-text"), directions = $("directions");
    const confirmation = $("confirmation"), note = $("note"), confirm = $("confirm"), cancel = $("cancel"), close = $("close");
    const buttons = Object.fromEntries(Object.keys(MODE).map((mode) => [mode, $(mode)]));
    const rowButtons = new Map();
    let snapshot = null;
    let review = null;
    let revision = 0;
    let busy = false;

    const command = (message) => api.command(message);
    function connection() {
      const server = cloud.serverOf({ endpoint: endpoint.value, account_id: account.value });
      const credential = token.value.trim();
      if (!cloud.TOKEN.test(credential)) throw new SyncError("기기 토큰을 입력하거나 저장된 기기 토큰을 불러오세요.");
      return { server, credential, inputs: fields.map((input) => input.value), revision };
    }

    const isCurrent = (session) => revision === session.revision && fields.every((input, i) => input.value === session.inputs[i]);
    function ensureCurrent(session) {
      if (!isCurrent(session)) throw new SyncError(STALE_CONNECTION);
    }

    async function request(session, operation, id, body, unknown) {
      ensureCurrent(session);
      const target = id === undefined ? session.server : { ...session.server, object_id: id };
      let reply;
      try { reply = await cloud.requestDevice(command, target, session.credential, operation, body); } catch (error) {
        throw unknown ?? error;
      }
      ensureCurrent(session);
      if (reply.status === 404) throw new SyncError("이 나루 서버는 저장 메모 전송을 지원하지 않습니다.");
      if (reply.status === 409) throw new SyncError(STALE_REMOTE);
      if (reply.status !== 200) throw (reply.status === 500 ? unknown : null) ?? cloud.errorForStatus(reply.status);
      return reply.body;
    }

    async function listRemote(session) {
      const rows = new Map();
      let cursor;
      do {
        const page = await request(session, "memory_copies_list", cursor);
        if (!Array.isArray(page?.items) || page.items.length > PAGE_SIZE || rows.size + page.items.length > SERVER_LIMIT) {
          throw new SyncError(BAD_REMOTE);
        }
        let last = cursor;
        for (const item of page.items) {
          const copy = copyOf(item, item?.id);
          if (copy.version === 0 || (last && copy.id <= last)) throw new SyncError(BAD_REMOTE);
          last = copy.id;
          rows.set(copy.id, copy);
        }
        if (page.next_after !== null && (!page.items.length || page.next_after !== last || rows.size === SERVER_LIMIT)) {
          throw new SyncError(BAD_REMOTE);
        }
        cursor = page.next_after;
      } while (cursor !== null);
      return rows;
    }

    async function currentRow(session, id) {
      const remote = copyOf(await request(session, "memory_copy_get", id), id);
      const local = localOf(await command({ type: "ai_memory_copy_list" }));
      ensureCurrent(session);
      return rowOf(id, local, remote);
    }

    function say(text, error = false) {
      status.textContent = text;
      if (error) status.setAttribute("data-error", "");
      else status.removeAttribute("data-error");
    }

    function render() {
      let connected = false;
      try { connected = Boolean(connection()); } catch { /* Connection is not ready. */ }
      const locked = busy || !connected;
      reload.disabled = locked;
      reload.textContent = snapshot ? "저장 메모 목록 다시 읽기" : "저장 메모 목록 읽기";
      for (const button of rowButtons.values()) button.disabled = locked;
      panel.hidden = !review;
      directions.hidden = Boolean(review?.mode);
      confirmation.hidden = !review?.mode;
      confirm.disabled = locked || !review?.mode;
      cancel.disabled = close.disabled = locked;
      for (const [mode, button] of Object.entries(buttons)) {
        button.disabled = locked || !review || !canAct(mode, review.row);
      }
      if (!review) {
        target.textContent = localText.textContent = localState.textContent = remoteText.textContent = note.textContent = "";
        return;
      }
      const { row, mode, session } = review;
      const { endpoint, account_id } = session.server;
      target.textContent = `${endpoint} · 계정 ${account_id}`;
      localText.textContent = row.local.text ?? (row.local.trashed ? "이 기기의 휴지통에 있는 메모입니다." : "이 기기에 사본이 없습니다.");
      localState.textContent = row.local.text === null ? (row.local.trashed ? "휴지통에서 복원하면 가져올 수 있습니다." : "") :
        (row.local.enabled ? "켜짐" : "꺼짐");
      remoteText.textContent = row.remote.text ?? (row.remote.deleted ? "삭제된 서버 사본입니다." : "서버에 사본이 없습니다.");
      note.textContent = mode ? confirmationOf(mode, row) : "";
      confirm.textContent = mode ? MODE[mode].label : "확인";
      confirm.className = `sync-button ${mode === "delete" ? "sync-danger" : "sync-primary"}`;
    }

    function renderRows() {
      list.replaceChildren();
      rowButtons.clear();
      for (const row of snapshot?.rows.values() || []) {
        if (!visible(row)) continue;
        const item = doc.createElement("li");
        const button = doc.createElement("button");
        const state = doc.createElement("span");
        const preview = [...(row.local.text ?? row.remote.text).replace(/\s+/g, " ")];
        const snippet = preview.length <= 64 ? preview.join("") : `${preview.slice(0, 64).join("")}…`;
        item.setAttribute("data-memory-id", row.id);
        button.type = "button";
        button.className = "sync-button sync-copy-item";
        button.setAttribute("data-memory-action", "compare");
        button.setAttribute("aria-label", `저장 메모 비교 · ${snippet}`);
        button.textContent = snippet;
        state.className = "sync-muted";
        if (row.local.text === null) state.textContent = row.local.trashed ? "서버 사본 · 이 기기 휴지통에 있음" : "서버에만 있음";
        else if (row.remote.text === null) state.textContent = row.remote.deleted ? "이 기기에 저장됨 · 서버에서 삭제됨" : "이 기기에만 있음";
        else state.textContent = row.local.text === row.remote.text ? "본문이 같음" : "본문이 다름";
        button.addEventListener("click", () => compare(row.id));
        item.appendChild(button);
        item.appendChild(state);
        list.appendChild(item);
        rowButtons.set(row.id, button);
      }
    }

    function invalidate(message) {
      const interrupted = Boolean(snapshot || review || busy);
      revision += 1;
      snapshot = review = null;
      renderRows();
      say(interrupted ? message : "", interrupted);
      render();
    }

    async function act(message, operation, { clearOnError = false } = {}) {
      if (busy) return;
      const stamp = revision;
      let focus;
      busy = true;
      say(message);
      render();
      try {
        focus = await operation();
      } catch (error) {
        if (stamp === revision) {
          if (clearOnError) {
            snapshot = review = null;
            renderRows();
          }
          say(error instanceof SyncError ? error.message : "저장 메모를 처리하지 못했습니다. 목록을 다시 읽으세요.", true);
          focus = reload;
        }
      } finally {
        busy = false;
        render();
        if (stamp === revision) focus?.focus();
      }
    }

    reload.addEventListener("click", () => act("저장 메모 목록을 읽는 중입니다.", async () => {
      const session = connection();
      snapshot = review = null;
      renderRows();
      render();
      const local = localOf(await command({ type: "ai_memory_copy_list" }));
      const remote = await listRemote(session);
      ensureCurrent(session);
      const ids = new Set([...local.notes.keys(), ...remote.keys()]);
      const rows = new Map();
      for (const id of ids) {
        const row = rowOf(id, local, remote.get(id));
        if (visible(row)) rows.set(id, row);
      }
      snapshot = { session, rows };
      renderRows();
      say(rows.size ? `저장 메모 ${rows.size}개를 불러왔습니다. 항목을 선택해 비교하세요.` : "이 기기와 서버에 전송할 저장 메모가 없습니다.");
      return reload;
    }, { clearOnError: true }));

    function compare(id) {
      if (busy || !snapshot?.rows.has(id)) return;
      const { session } = snapshot;
      review = null;
      return act("선택한 저장 메모를 읽는 중입니다.", async () => {
        const row = await currentRow(session, id);
        ensureCurrent(session);
        if (!visible(row)) throw new SyncError("이 메모의 사본이 사라졌습니다. 목록을 다시 읽으세요.");
        review = { row, session, mode: null };
        say(row.local.text === row.remote.text ? "이 기기와 서버의 메모 본문이 같습니다." : "");
        return title;
      }, { clearOnError: true });
    }

    for (const [mode, button] of Object.entries(buttons)) {
      button.addEventListener("click", () => {
        if (busy || !review || review.mode || !canAct(mode, review.row)) return;
        if (!isCurrent(review.session)) return invalidate(STALE_CONNECTION);
        review.mode = mode;
        render();
        confirm.focus();
      });
    }

    cancel.addEventListener("click", () => {
      if (busy || !review?.mode) return;
      const source = buttons[review.mode];
      review.mode = null;
      render();
      source.focus();
    });
    close.addEventListener("click", () => {
      if (busy || !review) return;
      const source = rowButtons.get(review.row.id);
      review = null;
      say("");
      render();
      source?.focus();
    });

    confirm.addEventListener("click", () => {
      if (busy || !review?.mode) return;
      const { mode, row, session } = review;
      return act("확인한 메모를 처리하는 중입니다.", async () => {
        const current = await currentRow(session, row.id);
        ensureCurrent(session);
        if (current.remote.version !== row.remote.version || current.remote.deleted !== row.remote.deleted ||
            current.remote.text !== row.remote.text) throw new SyncError(STALE_REMOTE);
        if (current.local.text !== row.local.text || current.local.enabled !== row.local.enabled ||
            current.local.trashed !== row.local.trashed || !canAct(mode, current)) throw new SyncError(STALE_LOCAL);

        if (mode === "receive") {
          const reply = await command({ type: "ai_memory_copy_apply", id: row.id, text: row.remote.text, expected_text: row.local.text });
          ensureCurrent(session);
          if (reply?.ok !== true) throw new SyncError("이 기기에 메모를 저장하지 못했습니다. 저장 메모 목록을 확인한 뒤 다시 비교하세요.");
          current.local = { text: row.remote.text, enabled: row.local.enabled ?? false, trashed: false };
        } else {
          const deleting = mode === "delete";
          const text = deleting ? null : row.local.text;
          const body = { expected_version: row.remote.version, ...(deleting ? {} : { text }) };
          const operation = deleting ? "memory_copy_delete" : "memory_copy_put";
          const unknown = new SyncError("서버 사본의 변경 결과를 확인하지 못했습니다. 목록을 다시 읽으세요.");
          const raw = await request(session, operation, row.id, body, unknown);
          ensureCurrent(session);
          try { current.remote = copyOf(raw, row.id); } catch { throw unknown; }
          if (current.remote.version !== row.remote.version + 1 || current.remote.deleted !== deleting || current.remote.text !== text) throw unknown;
        }
        if (visible(current)) snapshot.rows.set(row.id, current);
        else snapshot.rows.delete(row.id);
        review = null;
        renderRows();
        say(MODE[mode].success);
        return rowButtons.get(row.id) ?? reload;
      }, { clearOnError: true });
    });

    for (const field of fields) field.addEventListener("input", () => invalidate(STALE_CONNECTION));
    win.addEventListener("naru-sync-connection-changed", () => invalidate(STALE_CONNECTION));
    win.addEventListener("naru-auto-sync-credential-changed", () => invalidate(STALE_CONNECTION));
    win.addEventListener("pagehide", () => invalidate(""));
    win.addEventListener("pageshow", render);
    render();
  }

  if (node) module.exports = { mount };
  else mount({ doc: r.document, win: r, api: r.naruApi });
})(globalThis);
