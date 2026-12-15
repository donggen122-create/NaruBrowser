// Explicit transfer of the current profile's new-tab shortcuts through the account's dedicated copy.
/** @param {any} root */
(function (root) {
  "use strict";

  const r = /** @type {any} */ (root);
  const nodeRequire = typeof require === "function" ? require : null;
  const node = typeof module === "object" && module.exports && nodeRequire;
  const cloud = node ? nodeRequire("./cloud-sync.js") : (r.NaruCloudSync || {});
  const shortcuts = node ? nodeRequire("./newtab-shortcuts.js") : (r.NaruNewtabShortcuts || {});
  const { KEY, LIMIT, readLinks, linkFieldsOf } = shortcuts;
  const { SyncError } = cloud;
  const OBJECT_ID = "naru-newtab-shortcuts-v1";
  const KIND = "naru_newtab_shortcuts_v1";
  const STALE_CONNECTION = "연결 정보가 바뀌었습니다. 다시 미리 보세요.";
  const STALE_LOCAL = "이 프로필의 바로가기가 바뀌었습니다. 다시 미리 보세요.";
  const BAD_LOCAL = "이 프로필에 형식이 올바르지 않은 바로가기가 있습니다. 새 탭에서 목록을 확인하세요.";
  const BAD_COPY = "서버에 저장된 바로가기 형식이 올바르지 않습니다.";
  const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);

  async function localLinks(area) {
    const raw = (await area.get(KEY))[KEY];
    if (raw === undefined) return [];
    if (!Array.isArray(raw)) throw new SyncError(BAD_LOCAL);
    if (raw.length > LIMIT) throw new SyncError(`이 프로필의 바로가기가 ${LIMIT}개를 초과합니다.`);
    const links = readLinks(raw);
    if (links.length !== raw.length || new Set(links.map((link) => link.url)).size !== links.length ||
        links.some((link, i) => Object.keys(raw[i]).length !== 3 || link.title !== raw[i].title || link.url !== raw[i].url)) {
      throw new SyncError(BAD_LOCAL);
    }
    return links;
  }

  function copyOf(body) {
    if (!body || Object.keys(body).length !== 4 || body.id !== OBJECT_ID || !Number.isSafeInteger(body.version) || body.version < 0 ||
        typeof body.deleted !== "boolean" || (body.version === 0 && body.deleted)) {
      throw new SyncError(BAD_COPY);
    }
    if (body.version === 0 || body.deleted) {
      if (body.value !== null) throw new SyncError(BAD_COPY);
      return { version: body.version, deleted: body.deleted, links: null };
    }
    const { value } = body;
    if (!value || value.kind !== KIND || !Array.isArray(value.links) || !value.links.length || Object.keys(value).length !== 2) {
      throw new SyncError(BAD_COPY);
    }
    if (value.links.length > LIMIT) throw new SyncError(`서버 사본에 바로가기가 ${LIMIT}개를 초과합니다.`);
    const seen = new Set();
    const links = [];
    for (const item of value.links) {
      const checked = linkFieldsOf(item);
      if (!checked || Object.keys(item).length !== 2 || checked.title !== item.title || seen.has(checked.url)) {
        throw new SyncError(BAD_COPY);
      }
      seen.add(checked.url);
      links.push(checked);
    }
    return { version: body.version, deleted: false, links };
  }

  function mount({ doc, win, api, chrome, outbox = cloud.outbox }) {
    const $ = (id) => doc.getElementById(`sync-shortcuts-${id}`);
    const fields = ["endpoint", "account", "token"].map((id) => doc.getElementById(`sync-${id}`));
    const [endpoint, account, token] = fields;
    const upload = $("upload"), read = $("read"), del = $("delete");
    const queueUpload = $("queue-upload"), queueDelete = $("queue-delete");
    const preview = $("preview"), title = $("preview-title"), destination = $("preview-account");
    const list = $("preview-links"), note = $("preview-note"), status = $("status");
    const confirm = $("confirm"), cancel = $("cancel");
    if ([...fields, upload, read, del, preview, title, destination, list, note, status, confirm, cancel].some((el) => !el)) return;
    if (chrome.extension?.inIncognitoContext) return;
    const area = chrome.storage?.local;
    const locks = win.navigator?.locks;
    const canTransfer = !!(area && locks && win.crypto?.randomUUID);
    let pending = null;
    let busy = false;
    let revision = 0;

    function say(message, error = false) {
      status.textContent = message;
      if (error) status.setAttribute("data-error", "");
      else status.removeAttribute("data-error");
    }

    function render() {
      const incomplete = busy || fields.some((input) => !input.value.trim());
      upload.disabled = read.disabled = incomplete || !canTransfer;
      del.disabled = incomplete;
      if (queueUpload) queueUpload.disabled = upload.disabled || !outbox || (pending?.mode === "upload" && !pending.label);
      if (queueDelete) {
        queueDelete.hidden = !outbox || !pending?.remoteLinks || pending.mode === "upload";
        queueDelete.disabled = incomplete || queueDelete.hidden;
      }
      preview.hidden = !pending;
      confirm.disabled = busy || !pending?.label;
      cancel.disabled = busy || !pending;
      if (!pending) {
        list.replaceChildren();
        title.textContent = destination.textContent = note.textContent = "";
      }
      confirm.textContent = pending?.label || "확인";
      confirm.className = `sync-button ${pending?.mode === "delete" ? "sync-danger" : "sync-primary"}`;
    }

    function connection() {
      const server = cloud.serverOf({ endpoint: endpoint.value, account_id: account.value });
      if (!cloud.TOKEN.test(token.value.trim())) throw new SyncError("기기 ID와 비밀 값으로 구성된 기기 토큰을 입력하세요.");
      return { server, inputs: fields.map((input) => input.value) };
    }

    function ensureCurrent(session, stamp) {
      if (stamp !== revision || fields.some((input, i) => input.value !== session.inputs[i])) throw new SyncError(STALE_CONNECTION);
    }

    const command = (body) => api.command(body);
    const request = (session, operation, body) => cloud.requestDevice(command, session.server, session.inputs[2].trim(), operation, body);

    async function readCopy(session) {
      const reply = await request(session, "shortcuts_get");
      if (reply.status === 404) throw new SyncError("이 나루 서버는 새 탭 바로가기 전송을 지원하지 않습니다. 서버를 업데이트하세요.");
      if (reply.status !== 200) throw cloud.errorForStatus(reply.status);
      return copyOf(reply.body);
    }

    async function writeCopy(session, operation, version, value) {
      const deleting = operation === "shortcuts_delete";
      const unknown = new SyncError(`${deleting ? "삭제" : "업로드"} 결과를 확인하지 못했습니다. 서버 사본을 다시 읽어 확인하세요.`);
      let reply;
      try {
        reply = await request(session, operation, { expected_version: version, ...(deleting ? {} : { value }) });
      } catch { throw unknown; }
      if (reply.status === 409) throw new SyncError("서버 사본이 바뀌었습니다. 서버 사본을 다시 읽고 확인하세요.");
      if (reply.status !== 200) throw cloud.errorForStatus(reply.status);
      let saved;
      try { saved = copyOf(reply.body); } catch { throw unknown; }
      if (saved.version !== version + 1 || saved.deleted !== deleting) throw unknown;
      if (!deleting) {
        const written = reply.body.value.links.map(({ title, url }) => ({ title, url }));
        if (!same(written, value.links)) throw unknown;
      }
    }

    function invalidate(message) {
      outbox?.invalidate("shortcuts");
      const interrupted = !!pending || busy;
      revision += 1;
      pending = null;
      say(interrupted ? message : "", interrupted);
      render();
    }

    async function act(message, operation) {
      if (busy) return;
      outbox?.invalidate("shortcuts");
      const stamp = revision;
      busy = true;
      say(message);
      render();
      try {
        const finish = await operation(stamp);
        if (stamp === revision) say(finish || "");
      } catch (error) {
        if (stamp === revision) say(error instanceof SyncError ? error.message : "바로가기 전송을 처리하지 못했습니다. 다시 미리 보세요.", true);
      } finally {
        busy = false;
        render();
        if (pending) title.focus();
      }
    }

    function show(plan, heading, details, links, existing = new Set()) {
      pending = plan;
      title.textContent = heading;
      const { endpoint, account_id } = plan.session.server;
      destination.textContent = `${endpoint} · 계정 ${account_id} · 서버 버전 ${plan.version}`;
      note.textContent = details;
      list.replaceChildren();
      for (const link of links) {
        const item = doc.createElement("li");
        const name = doc.createElement("strong");
        const address = doc.createElement("p");
        name.textContent = link.title;
        address.className = "sync-muted";
        address.textContent = link.url;
        item.appendChild(name);
        item.appendChild(address);
        if (plan.mode === "receive") {
          const state = doc.createElement("p");
          state.textContent = existing.has(link.url) ? "이미 있는 주소" : "추가할 주소";
          item.appendChild(state);
        }
        list.appendChild(item);
      }
    }

    function prepare(mode) {
      if (mode !== "delete" && !canTransfer) return;
      pending = null;
      return act("바로가기 사본을 확인하는 중입니다.", async (stamp) => {
        const session = connection();
        const local = mode === "upload" ? await localLinks(area) : null;
        ensureCurrent(session, stamp);
        if (local && !local.length) return "보낼 바로가기가 없습니다. 새 탭에서 바로가기를 추가하세요.";
        const copy = await readCopy(session);
        ensureCurrent(session, stamp);
        const plan = { mode, session, version: copy.version, remoteLinks: copy.links, deleted: copy.deleted };
        if (mode === "upload") {
          const links = local.map(({ title, url }) => ({ title, url }));
          const identical = copy.links && same(copy.links, links);
          plan.local = local;
          plan.value = { kind: KIND, links };
          plan.label = identical ? "" : copy.links ? "서버 사본 교체" : "서버에 보내기";
          show(plan, `보낼 바로가기 ${links.length}개`, identical ? "서버 사본과 같습니다." :
            copy.links ? `승인하면 기존 서버 사본 ${copy.links.length}개를 위 목록으로 교체합니다.` :
              "승인하면 위 목록을 서버에 저장합니다.", links);
          return;
        }
        if (!copy.links) return copy.deleted ? "이 계정의 서버 사본은 삭제되었습니다." : "이 계정에 새 탭 바로가기 사본이 없습니다.";
        if (mode === "delete") {
          plan.label = "서버 사본 삭제 확인";
          show(plan, "이 서버 사본을 삭제할까요?", `이 계정의 서버 사본 ${copy.links.length}개를 삭제합니다.`, copy.links);
          return;
        }
        plan.local = await localLinks(area);
        ensureCurrent(session, stamp);
        const existing = new Set(plan.local.map((link) => link.url));
        plan.added = copy.links.filter((link) => !existing.has(link.url));
        const count = plan.added.length;
        const total = plan.local.length + count;
        const hasRoom = total <= LIMIT;
        plan.label = count && hasRoom ? `이 프로필에 ${count}개 추가` : "";
        show(plan, `서버 바로가기 ${copy.links.length}개`, !count ? "이 프로필에 추가할 새 주소가 없습니다." :
          hasRoom ? `새 주소 ${count}개를 목록 끝에 순서대로 추가합니다.` :
            `새 주소 ${count}개를 추가하면 총 ${total}개가 되어 한도 ${LIMIT}개를 넘습니다. 새 탭에서 자리를 비운 뒤 다시 미리 보세요.`, copy.links, existing);
      });
    }

    async function queuePlan(action) {
      const stamp = revision;
      const session = connection();
      const reviewed = pending;
      if (busy) throw new SyncError("다른 바로가기 작업이 끝난 뒤 다시 예약하세요.");
      if (reviewed) ensureCurrent(reviewed.session, stamp);
      let links, change = "";
      if (action === "delete") {
        if (!reviewed?.remoteLinks || reviewed.mode === "upload") throw new SyncError("삭제할 서버의 바로가기 목록을 먼저 읽어 주세요.");
        links = reviewed.remoteLinks;
      } else {
        const local = await localLinks(area);
        ensureCurrent(session, stamp);
        if (reviewed !== pending) throw new SyncError("서버 미리 보기가 바뀌었습니다. 다시 확인하세요.");
        if (reviewed?.mode === "upload" && !same(local, reviewed.local)) throw new SyncError(STALE_LOCAL);
        links = local.map(({title, url}) => ({title, url}));
        if (!links.length) throw new SyncError("새 탭에서 보낼 바로가기를 추가하세요.");
        if (same(links, reviewed?.remoteLinks)) throw new SyncError("서버에 이미 같은 바로가기 목록이 있습니다.");
        if (reviewed?.remoteLinks) change = `확인한 서버 바로가기 ${reviewed.remoteLinks.length}개를 아래 목록으로 교체합니다.`;
        else if (reviewed?.deleted) change = "삭제된 서버 사본을 아래 목록으로 다시 저장합니다.";
      }
      return { target: {...session.server, object_id: OBJECT_ID}, token: session.inputs[2].trim(), scope: "shortcuts",
        expected_version: reviewed?.version ?? 0, value: {kind: KIND, links}, change };
    }

    for (const [action, button] of [["upload", queueUpload], ["delete", queueDelete]]) {
      button?.addEventListener("click", () => outbox?.prepare(action, button, () => queuePlan(action), "shortcuts"));
    }
    upload.addEventListener("click", () => { if (!busy) return prepare("upload"); });
    read.addEventListener("click", () => { if (!busy) return prepare("receive"); });
    del.addEventListener("click", () => { if (!busy) return prepare("delete"); });
    cancel.addEventListener("click", () => {
      if (busy || !pending) return;
      outbox?.invalidate("shortcuts");
      const source = { upload, receive: read, delete: del }[pending.mode];
      pending = null;
      say("");
      render();
      source.focus();
    });
    confirm.addEventListener("click", () => {
      if (busy || !pending?.label) return;
      const plan = pending;
      const { mode, session, version } = plan;
      pending = null;
      return act("확인한 바로가기를 처리하는 중입니다.", async (stamp) => {
        ensureCurrent(session, stamp);
        if (mode === "delete") {
          await writeCopy(session, "shortcuts_delete", version);
          return "서버 사본만 삭제했습니다.";
        }
        if (mode === "upload") {
          const current = await localLinks(area);
          ensureCurrent(session, stamp);
          if (!same(current, plan.local)) throw new SyncError(STALE_LOCAL);
          await writeCopy(session, "shortcuts_put", version, plan.value);
          return `바로가기 ${plan.value.links.length}개를 서버에 저장했습니다.`;
        }
        return locks.request(KEY, async () => {
          ensureCurrent(session, stamp);
          const current = await localLinks(area);
          ensureCurrent(session, stamp);
          if (!same(current, plan.local)) throw new SyncError(STALE_LOCAL);
          const added = plan.added.map((link) => ({ id: win.crypto.randomUUID(), ...link }));
          await area.set({ [KEY]: current.concat(added) });
          return `이 프로필에 바로가기 ${added.length}개를 추가했습니다.`;
        });
      });
    });

    for (const input of fields) input.addEventListener("input", () => invalidate(STALE_CONNECTION));
    win.addEventListener("naru-sync-connection-changed", () => invalidate(STALE_CONNECTION));
    win.addEventListener("pagehide", () => {
      token.value = "";
      invalidate("");
    });
    win.addEventListener("pageshow", render);
    chrome.storage?.onChanged?.addListener((changes, scope) => {
      if (scope !== "local" || !(KEY in changes)) return;
      if (pending && pending.mode !== "delete") invalidate(STALE_LOCAL);
      else outbox?.invalidate("shortcuts");
    });
    if (!canTransfer) say("이 프로필에서 바로가기 목록을 읽거나 추가할 수 없습니다.", true);
    render();
  }

  if (node) module.exports = { mount, OBJECT_ID, KIND };
  else mount({ doc: r.document, win: r, api: r.naruApi, chrome: r.chrome });
})(typeof globalThis !== "undefined" ? globalThis : this);
