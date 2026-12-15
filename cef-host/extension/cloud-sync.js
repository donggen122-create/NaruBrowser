// A user-selected bookmark transferred through the native Naru server client.
/** @param {any} root */
(function (root) {
  "use strict";

  const r = /** @type {any} */ (root);
  const nodeRequire = typeof require === "function" ? require : null;
  const outboxModule = typeof module === "object" && module.exports && nodeRequire
    ? nodeRequire("./bookmark-outbox.js") : (r.NaruBookmarkOutbox || {});
  const ID = /^[A-Za-z0-9_-]{1,64}$/;
  const RAW_TOKEN = /^[A-Za-z0-9_-]{1,64}\.[A-Za-z0-9_-]{43}$/;
  const SAVED_REFERENCE = /^saved:[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
  const TOKEN = new RegExp(`${RAW_TOKEN.source}|${SAVED_REFERENCE.source}`);
  const KIND = "naru_bookmark_v1";
  const FOLDER_KIND = "naru_bookmark_folder_v1";
  const MAX_DEPTH = 5;
  const MAX_NODES = 200;
  const MAX_BYTES = 40000; // below the device service's 48 KiB value cap
  const MAX_FOLDER_CHOICES = 300;
  const MAX_COPY_PAGE = 50;
  class SyncError extends Error {}

  const sameBookmark = (left, right) => !!left && !!right &&
    left.url === right.url && left.title === right.title;

  // The server and account only: enough to list the named copies on a server.
  function serverOf(input) {
    const endpoint = endpointOf(input.endpoint);
    const account_id = input.account_id.trim();
    if (!ID.test(account_id)) throw new SyncError("계정 ID는 영문, 숫자, 밑줄, 붙임표 1~64자로 입력하세요.");
    return { endpoint, account_id };
  }

  function targetOf(input) {
    const endpoint = endpointOf(input.endpoint);
    const account_id = input.account_id.trim();
    const object_id = input.object_id.trim();
    if (!ID.test(account_id) || !ID.test(object_id)) {
      throw new SyncError("계정 ID와 객체 ID는 영문, 숫자, 밑줄, 붙임표 1~64자로 입력하세요.");
    }
    return { endpoint, account_id, object_id };
  }

  function endpointOf(raw) {
    let endpoint;
    try { endpoint = new URL(raw.trim()); } catch {
      throw new SyncError("나루 서버 주소를 입력하세요.");
    }
    const loopback = endpoint.hostname === "localhost" || endpoint.hostname === "[::1]" ||
      /^127\.(?:\d{1,3}\.){2}\d{1,3}$/.test(endpoint.hostname);
    if ((endpoint.protocol !== "https:" && !(endpoint.protocol === "http:" && loopback)) ||
        endpoint.username || endpoint.password || endpoint.pathname !== "/" ||
        endpoint.search || endpoint.hash || endpoint.origin !== endpoint.href.slice(0, -1)) {
      throw new SyncError("경로가 없는 HTTPS 서버 주소를 입력하세요. 개발 서버에는 로컬 HTTP 주소를 쓸 수 있습니다.");
    }
    return endpoint.origin;
  }

  function bookmarkOf(raw) {
    if (!raw || typeof raw.title !== "string" || raw.title.length > 512 ||
        typeof raw.url !== "string" || raw.url.length > 8192) return null;
    let address;
    try { address = new URL(raw.url); } catch { return null; }
    if (!["http:", "https:"].includes(address.protocol) || address.username || address.password ||
        address.href.length > 8192) return null;
    return { kind: KIND, title: raw.title.trim() || address.hostname, url: address.href };
  }

  function bookmarksIn(tree) {
    const bookmarks = [];
    const pending = Array.isArray(tree) ? tree.slice().reverse() : [];
    while (pending.length) {
      const node = pending.pop();
      const bookmark = bookmarkOf(node);
      if (bookmark) bookmarks.push(bookmark);
      if (Array.isArray(node?.children)) {
        for (let index = node.children.length - 1; index >= 0; index -= 1) {
          pending.push(node.children[index]);
        }
      }
    }
    return bookmarks;
  }

  function barOf(tree) {
    const folders = tree[0]?.children || [];
    const bar = folders.find((folder) => folder.folderType === "bookmarks-bar") ||
      folders.find((folder) => !folder.url && !folder.unmodifiable);
    if (!bar || typeof bar.id !== "string") {
      throw new SyncError("이 기기의 북마크바를 찾지 못했습니다.");
    }
    return bar;
  }

  async function saveBookmark(bookmarksApi, value) {
    const bookmark = bookmarkOf(value);
    if (!bookmark) throw new SyncError("저장할 수 있는 북마크가 없습니다.");
    const tree = await bookmarksApi.getTree();
    if (bookmarksIn(tree).some((existing) => sameBookmark(existing, bookmark))) return false;
    const bar = barOf(tree);
    await bookmarksApi.create({ parentId: bar.id, title: bookmark.title, url: bookmark.url });
    return true;
  }

  // ---- Bounded, ordered bookmark folder tree (opt-in, one user-selected folder) ----
  /** @type {(message: string) => never} */
  const fail = (message) => { throw new SyncError(message); };

  function titleOf(value) {
    if (typeof value !== "string" || value.length > 512) fail("폴더 또는 북마크 이름이 올바르지 않습니다. 이름은 512자 이하여야 합니다.");
    const title = value.trim();
    if (!title) fail("이름이 없는 폴더는 동기화할 수 없습니다.");
    return title;
  }

  function childrenOf(list, depth, budget) {
    if (!Array.isArray(list)) fail("폴더 형식이 올바르지 않습니다.");
    if (depth > MAX_DEPTH) fail(`폴더가 너무 깊습니다. 최대 ${MAX_DEPTH}단계까지 동기화할 수 있습니다.`);
    return list.map((item) => {
      if (++budget.nodes > MAX_NODES) fail(`항목이 너무 많습니다. 폴더와 북마크를 합쳐 최대 ${MAX_NODES}개까지 동기화할 수 있습니다.`);
      if (item?.type === "folder") {
        return { type: "folder", title: titleOf(item.title), children: childrenOf(item.children, depth + 1, budget) };
      }
      if (item?.type === "bookmark") {
        const bookmark = bookmarkOf(item);
        if (!bookmark) fail("폴더 안에 올바르지 않은 북마크가 있습니다.");
        budget.bookmarks += 1;
        return { type: "bookmark", title: bookmark.title, url: bookmark.url };
      }
      return fail("폴더 형식이 올바르지 않습니다.");
    });
  }

  // Validates and normalizes a folder value; both local and server data pass through it.
  function folderValueOf(raw) {
    if (!raw || raw.kind !== FOLDER_KIND) fail("폴더 형식이 올바르지 않습니다.");
    const budget = { nodes: 0, bookmarks: 0 };
    const value = { kind: FOLDER_KIND, title: titleOf(raw.title), children: childrenOf(raw.children, 1, budget) };
    if (budget.bookmarks === 0) fail("폴더에 올릴 수 있는 북마크가 없습니다.");
    if (new TextEncoder().encode(JSON.stringify(value)).length > MAX_BYTES) {
      fail(`폴더 내용이 너무 큽니다. 최대 ${MAX_BYTES / 1000}KB까지 동기화할 수 있습니다.`);
    }
    return value;
  }

  function countFolder({ children }) {
    const counts = { folders: 0, bookmarks: 0 };
    const pending = children.slice();
    while (pending.length) {
      const item = pending.pop();
      if (item.type === "folder") { counts.folders += 1; pending.push(...item.children); } else counts.bookmarks += 1;
    }
    return counts;
  }

  const sameFolder = (left, right) => !!left && !!right && JSON.stringify(left) === JSON.stringify(right);

  function describeFolder(value) {
    const { folders, bookmarks } = countFolder(value);
    return `폴더 ${folders}개 · 북마크 ${bookmarks}개`;
  }

  function rawFolder(node, depth, stats) {
    if (depth > MAX_DEPTH) fail(`폴더가 너무 깊습니다. 최대 ${MAX_DEPTH}단계까지 동기화할 수 있습니다.`);
    const children = [];
    for (const child of Array.isArray(node.children) ? node.children : []) {
      if (typeof child?.url === "string") {
        const bookmark = bookmarkOf(child);
        if (bookmark) children.push({ type: "bookmark", title: bookmark.title, url: bookmark.url });
        else stats.skipped += 1;
      } else if (Array.isArray(child?.children)) {
        children.push({
          type: "folder",
          title: typeof child.title === "string" && !child.title.trim() ? "이름 없는 폴더" : child.title,
          children: rawFolder(child, depth + 1, stats).children,
        });
      }
      if (children.length > MAX_NODES) fail(`항목이 너무 많습니다. 폴더와 북마크를 합쳐 최대 ${MAX_NODES}개까지 동기화할 수 있습니다.`);
    }
    return { children };
  }

  // The user's chosen local folder as a sync value. Unsupported addresses are skipped and counted.
  function folderFromNode(node) {
    const stats = { skipped: 0 };
    const raw = rawFolder(node, 1, stats);
    const title = typeof node.title === "string" && !node.title.trim() ? "이름 없는 폴더" : node.title;
    return { value: folderValueOf({ kind: FOLDER_KIND, title, children: raw.children }), skipped: stats.skipped };
  }

  function foldersIn(tree) {
    const list = [];
    const walk = (nodes, path, depth) => {
      for (const node of nodes) {
        if (list.length >= MAX_FOLDER_CHOICES || depth > 12) return;
        if (typeof node?.url === "string" || !Array.isArray(node?.children) || typeof node.id !== "string") continue;
        const label = path ? `${path} / ${node.title || "이름 없는 폴더"}` : (node.title || "이름 없는 폴더");
        list.push({ id: node.id, label, node });
        walk(node.children, label, depth + 1);
      }
    };
    walk(tree[0]?.children || [], "", 0);
    return list;
  }

  // Adds a folder tree under the bookmark bar. Existing folders with the same name are merged,
  // identical bookmarks are skipped, and only items created here are removed if anything fails.
  async function importFolder(bookmarksApi, value) {
    const folder = folderValueOf(value);
    const bar = barOf(await bookmarksApi.getTree());
    const created = [];
    const result = { folders: 0, bookmarks: 0 };
    const make = async (details) => {
      const node = await bookmarksApi.create(details);
      if (!node || typeof node.id !== "string") fail("북마크를 만들었는지 확인하지 못했습니다.");
      created.push(node.id);
      return node;
    };
    const fill = async (parentId, known, items) => {
      for (const item of items) {
        if (item.type === "bookmark") {
          if (known.some((entry) => typeof entry.url === "string" && sameBookmark(bookmarkOf(entry), item))) continue;
          await make({ parentId, title: item.title, url: item.url });
          known.push({ title: item.title, url: item.url });
          result.bookmarks += 1;
          continue;
        }
        let match = known.find((entry) => typeof entry.url !== "string" && Array.isArray(entry.children) &&
          (entry.title || "").trim() === item.title);
        if (!match) {
          const node = await make({ parentId, title: item.title });
          match = { id: node.id, title: item.title, children: [] };
          known.push(match);
          result.folders += 1;
        }
        // A private copy: the tree may be live, and new entries are tracked here only.
        if (!match.private) {
          const { id, title, children } = match;
          const copy = { id, title, children: children.slice(), private: true };
          known[known.indexOf(match)] = copy;
          match = copy;
        }
        await fill(match.id, match.children, item.children);
      }
    };
    try {
      const barChildren = bar.children;
      await fill(bar.id, Array.isArray(barChildren) ? barChildren.slice() : [], [
        { type: "folder", title: folder.title, children: folder.children },
      ]);
    } catch (error) {
      let left = 0;
      for (const id of created.reverse()) {
        try { await bookmarksApi.remove(id); } catch { left += 1; }
      }
      const base = error instanceof SyncError ? error.message : "폴더를 이 기기에 추가하지 못했습니다.";
      throw new SyncError(left
        ? `${base} 새로 만든 항목 중 ${left}개를 되돌리지 못했습니다. 북마크바에서 확인해 직접 삭제하세요.`
        : `${base} 이번에 새로 만든 항목은 모두 되돌렸고 기존 북마크는 그대로입니다.`);
    }
    return result;
  }

  function remoteOf(body, id) {
    if (!body || body.id !== id || !Number.isSafeInteger(body.version) ||
        body.version < 1 || typeof body.deleted !== "boolean") {
      throw new SyncError("서버의 버전 정보를 확인할 수 없습니다.");
    }
    if (body.deleted) return { version: body.version, deleted: true, bookmark: null, folder: null };
    if (body.value?.kind === FOLDER_KIND) {
      return { version: body.version, deleted: false, bookmark: null, folder: folderValueOf(body.value) };
    }
    const bookmark = body.value?.kind === KIND ? bookmarkOf(body.value) : null;
    if (!bookmark) throw new SyncError("이 객체에는 나루 북마크 또는 폴더 형식의 사본이 없습니다.");
    return { version: body.version, deleted: false, bookmark, folder: null };
  }

  function bookmarkSnapshotOf(body, id) {
    if (!body || body.id !== id || !Number.isSafeInteger(body.version) || body.version < 1 ||
        typeof body.deleted !== "boolean" || (body.deleted && body.value != null)) {
      throw new SyncError("서버 사본의 버전과 상태를 확인하지 못했습니다.");
    }
    let bookmark = null;
    if (!body.deleted && body.value?.kind === KIND && Object.keys(body.value).length === 3 &&
        sameBookmark(bookmarkOf(body.value), body.value)) {
      bookmark = { title: body.value.title, url: body.value.url };
    }
    return { version: body.version, deleted: body.deleted, bookmark };
  }

  // A page of named copies: bounded, ascending by id, strictly after `after`, metadata only.
  function copiesOf(body, after) {
    const bad = () => new SyncError("서버의 사본 목록을 확인할 수 없습니다.");
    if (!body || !Array.isArray(body.copies) || body.copies.length > MAX_COPY_PAGE) throw bad();
    let previous = after || "";
    const copies = body.copies.map((copy) => {
      if (!copy || typeof copy.id !== "string" || !ID.test(copy.id) || copy.id <= previous ||
          !Number.isSafeInteger(copy.version) || copy.version < 1 ||
          !["bookmark", "folder"].includes(copy.kind) ||
          typeof copy.title !== "string" || copy.title.length > 512) throw bad();
      previous = copy.id;
      return { id: copy.id, version: copy.version, kind: copy.kind, title: copy.title };
    });
    const next = body.next_after;
    if (next !== undefined && (!copies.length || next !== previous)) throw bad();
    return { copies, next: next === undefined ? null : next };
  }

  function errorForStatus(status) {
    if ([401, 403].includes(status)) return new SyncError("이 계정에 등록된 기기 토큰인지 확인하세요.");
    if (status === 413) return new SyncError("저장 내용이 서버의 크기 한도를 초과합니다.");
    if (status === 507) return new SyncError("나루 서버의 저장 공간이 가득 찼습니다.");
    return new SyncError("나루 서버가 요청을 처리하지 못했습니다.");
  }

  async function requestDevice(command, target, token, operation, body) {
    if (!TOKEN.test(token)) throw new SyncError("기기 ID와 비밀 값으로 구성된 기기 토큰을 입력하세요.");
    const reply = await command({
      type: "naru_device_request", ...target, token, operation,
      ...(body === undefined ? {} : { body }),
    });
    if (!reply || reply.ok !== true || !Number.isInteger(reply.status)) {
      if (SAVED_REFERENCE.test(token)) throw new SyncError("저장 상태 확인에서 기기 토큰을 다시 확인하고 서버 연결을 확인하세요.");
      throw new SyncError("나루 서버에 연결하지 못했습니다. 서버 주소와 연결 상태를 확인하세요.");
    }
    return reply;
  }

  function createSync(command) {
    const records = new Map();
    function recordFor(target) {
      const key = JSON.stringify([target.endpoint, target.account_id, target.object_id]);
      if (!records.has(key)) records.set(key, { remote: null, conflict: null });
      return records.get(key);
    }

    const request = (...args) => requestDevice(command, ...args);

    async function read(target, token) {
      const reply = await request(target, token, "object_get");
      const record = recordFor(target);
      if (reply.status === 404) {
        record.remote = { version: 0, deleted: false, bookmark: null, folder: null };
      } else if (reply.status === 200) {
        record.remote = remoteOf(reply.body, target.object_id);
      } else {
        throw errorForStatus(reply.status);
      }
      return record.remote;
    }

    async function upload(target, token, value) {
      const bookmark = bookmarkOf(value);
      if (!bookmark) throw new SyncError("올릴 북마크를 선택하세요.");
      if (recordFor(target).remote?.folder) {
        throw new SyncError("이 객체에는 폴더 사본이 있습니다. 다른 객체 ID를 사용하세요.");
      }
      return put(target, token, bookmark, (saved) => sameBookmark(saved.bookmark, bookmark));
    }

    async function uploadFolder(target, token, value) {
      const folder = folderValueOf(value);
      if (recordFor(target).remote?.bookmark) {
        throw new SyncError("이 객체에는 북마크 사본이 있습니다. 다른 객체 ID를 사용하세요.");
      }
      return put(target, token, folder, (saved) => sameFolder(saved.folder, folder));
    }

    async function put(target, token, bookmark, matches) {
      const record = recordFor(target);
      if (record.conflict) throw new SyncError("다른 객체 ID를 선택하면 로컬 사본을 올릴 수 있습니다.");
      const expected = record.remote?.version ?? 0;
      const reply = await request(target, token, "object_put", { expected_version: expected, value: bookmark });
      if (reply.status === 409) {
        const current = reply.body?.current_version;
        record.remote = null;
        record.conflict = { current: Number.isSafeInteger(current) && current >= 0 ? current : null };
        return false;
      }
      if (reply.status !== 200) throw errorForStatus(reply.status);
      const saved = remoteOf(reply.body, target.object_id);
      if (saved.version !== expected + 1 || !matches(saved)) {
        throw new SyncError("서버에 저장된 사본을 확인할 수 없습니다.");
      }
      record.remote = saved;
      return true;
    }

    // One explicit page of named copies. Never reads values and never touches records.
    async function listCopies(server, token, after) {
      const reply = await request(
        { ...server, ...(after ? { object_id: after } : {}) }, token, "bookmark_copies_list");
      if (reply.status === 404) throw new SyncError("이 나루 서버는 서버 사본 목록을 지원하지 않습니다.");
      if (reply.status !== 200) throw errorForStatus(reply.status);
      return copiesOf(reply.body, after);
    }

    // Deletes the server copy this device last read, conditionally on that exact version.
    // Nothing is retried: any failure forgets the cached copy so the user must read it again
    // and confirm again.
    async function deleteCopy(target, token) {
      const record = recordFor(target);
      const remote = record.remote;
      if (!remote || remote.deleted || !(remote.bookmark || remote.folder) || remote.version < 1) {
        throw new SyncError("삭제하려면 먼저 서버 사본을 읽으세요.");
      }
      const expected = remote.version;
      let reply;
      try {
        reply = await request(target, token, "object_delete", { expected_version: expected });
      } catch (error) {
        record.remote = null;
        if (error instanceof SyncError && !TOKEN.test(token)) throw error;
        throw new SyncError("삭제 결과를 확인하지 못했습니다. 삭제 요청은 다시 보내지 않았습니다. 서버 버전 읽기로 현재 상태를 확인하세요.");
      }
      record.remote = null;
      if (reply.status === 409) {
        const current = reply.body?.current_version;
        return { deleted: false, current: Number.isSafeInteger(current) && current >= 0 ? current : null };
      }
      if (reply.status !== 200) {
        if ([401, 403].includes(reply.status)) throw errorForStatus(reply.status);
        throw new SyncError("삭제 결과를 확인하지 못했습니다. 삭제 요청은 다시 보내지 않았습니다. 서버 버전 읽기로 현재 상태를 확인하세요.");
      }
      let saved;
      try { saved = remoteOf(reply.body, target.object_id); } catch {
        throw new SyncError("삭제 결과를 확인하지 못했습니다. 서버 버전 읽기로 현재 상태를 확인하세요.");
      }
      if (!saved.deleted || saved.version !== expected + 1) {
        throw new SyncError("삭제 결과를 확인하지 못했습니다. 서버 버전 읽기로 현재 상태를 확인하세요.");
      }
      record.remote = saved;
      return { deleted: true, current: saved.version };
    }

    function merkleRoot(server, token) {
      return request(server, token, "merkle_root");
    }

    function merkleNode(server, token, prefix) {
      return request({ ...server, object_id: prefix }, token, "merkle_node");
    }

    function merkleLeaves(server, token, prefix) {
      return request({ ...server, object_id: prefix }, token, "merkle_leaves");
    }

    return { recordFor, read, upload, uploadFolder, listCopies, deleteCopy, merkleRoot, merkleNode, merkleLeaves };
  }

  // The remembered connection is only a server origin and an account id; never a token,
  // object id, or bookmark data. Anything else found in storage is rejected as invalid.
  const CONNECTION_KEY = "naruCloudSyncConnection";

  function savedConnectionOf(raw) {
    if (!raw || typeof raw !== "object" || Object.keys(raw).length !== 2 ||
        typeof raw.endpoint !== "string" || typeof raw.account_id !== "string") {
      throw new SyncError("저장된 연결 정보가 올바르지 않습니다. 잊은 뒤 다시 기억하세요.");
    }
    let server;
    try { server = serverOf({ endpoint: raw.endpoint, account_id: raw.account_id }); } catch {
      throw new SyncError("저장된 연결 정보가 올바르지 않습니다. 잊은 뒤 다시 기억하세요.");
    }
    if (server.endpoint !== raw.endpoint || server.account_id !== raw.account_id) {
      throw new SyncError("저장된 연결 정보가 올바르지 않습니다. 잊은 뒤 다시 기억하세요.");
    }
    return server;
  }

  function mount({ doc, win, api, bookmarksApi, storageApi, onOutbox }) {
    const field = (name) => doc.getElementById("sync-" + name);
    const endpoint = field("endpoint");
    const account = field("account");
    const object = field("object");
    const token = field("token");
    const picker = field("bookmarks");
    const uploadButton = field("upload");
    const readButton = field("read");
    const saveButton = field("save");
    const localAddress = field("local-address");
    const remoteSummary = field("remote-summary");
    const remoteAddress = field("remote-address");
    const conflictBox = field("conflict");
    const conflictNote = field("conflict-note");
    const status = field("status");
    const folderPicker = field("folders");
    const folderSummary = field("folder-summary");
    const folderUploadButton = field("folder-upload");
    const folderImportButton = field("folder-import");
    const copiesButton = field("copies-list");
    const copiesBox = field("copies");
    const copiesMore = field("copies-more");
    const copiesSummary = field("copies-summary");
    const deleteButton = field("delete");
    const deleteBox = field("delete-confirm");
    const deleteNote = field("delete-note");
    const deleteYes = field("delete-yes");
    const deleteNo = field("delete-no");
    const sync = createSync((body) => api.command(body));
    const fields = [endpoint, account, object, token];
    const target = () => targetOf({ endpoint: endpoint.value, account_id: account.value, object_id: object.value });
    const selected = () => picker.value === "" ? null : localBookmarks[Number(picker.value)];
    const STALE = "입력이 바뀌어 이전 요청의 결과는 화면에 반영하지 않았습니다.";
    const keyOf = (value) => JSON.stringify([value.endpoint, value.account_id, value.object_id ?? null]);
    let localBookmarks = [];
    let localFolders = [];
    let busy = false;
    // Server copy list the user asked for, and the one delete awaiting an explicit confirmation.
    // `epoch` changes whenever either could have become stale.
    let copies = null;
    let shown = null;
    let pendingDelete = null;
    let epoch = 0;
    const outbox = outboxModule?.mount({
      doc, win, api, buildPlan: buildOutboxPlan,
      planError: (error) => error instanceof SyncError ? error.message : "",
    });

    onOutbox?.(outbox);

    function invalidate() {
      epoch += 1;
      copies = null;
      pendingDelete = null;
      outbox?.invalidate();
    }

    // Opt-in remembered connection. Present only when the page offers the controls and a storage area.
    const rememberBox = field("remember");
    const rememberConsent = field("remember-consent");
    const rememberSave = field("remember-save");
    const rememberUse = field("remember-use");
    const rememberForget = field("remember-forget");
    const rememberSummary = field("remember-summary");
    const rememberOn = !!(storageApi && rememberBox && rememberConsent && rememberSave &&
      rememberUse && rememberForget && rememberSummary);
    // state: "loading" | "none" | "valid" | "invalid" | "error". Only one storage operation runs at a time.
    /** @type {{ state: string, server: any }} */
    let remembered = { state: "loading", server: null };
    let storing = false;
    if (rememberBox) rememberBox.hidden = !rememberOn;

    function renderRemember() {
      if (!rememberOn) return;
      const server = serverNow();
      const same = remembered.state === "valid" && !!server && !!remembered.server &&
        server.endpoint === remembered.server.endpoint && server.account_id === remembered.server.account_id;
      const locked = busy || storing;
      rememberConsent.disabled = locked;
      rememberSave.disabled = locked || !rememberConsent.checked || !server || same;
      rememberUse.disabled = locked || remembered.state !== "valid";
      rememberForget.disabled = locked || !["valid", "invalid"].includes(remembered.state);
      rememberSummary.textContent =
        remembered.state === "loading" ? "저장된 연결을 확인하는 중입니다." :
        (remembered.state === "valid" && remembered.server) ? `저장된 연결: ${remembered.server.endpoint} · 계정 ${remembered.server.account_id}` :
        remembered.state === "invalid" ? "저장된 연결 정보가 올바르지 않아 사용하지 않습니다. 잊은 뒤 다시 기억하세요." :
        remembered.state === "error" ? "저장된 연결을 확인하지 못했습니다." :
        "저장된 연결이 없습니다. 기억하면 서버 주소와 계정 ID만 이 프로필에 저장됩니다.";
    }

    async function readRemembered() {
      try {
        const found = (await storageApi.get(CONNECTION_KEY))?.[CONNECTION_KEY];
        if (found === undefined) return { state: "none", server: null };
        try { return { state: "valid", server: savedConnectionOf(found) }; } catch {
          return { state: "invalid", server: null };
        }
      } catch { return { state: "error", server: null }; }
    }

    async function storeAction(operation) {
      if (!rememberOn || storing || busy) return;
      storing = true;
      render();
      try { showStatus(await operation()); } catch (error) {
        showStatus(error instanceof SyncError ? error.message : "저장된 연결을 처리하지 못했습니다.", true);
      } finally {
        storing = false;
        render();
      }
    }

    function serverNow() {
      try { return serverOf({ endpoint: endpoint.value, account_id: account.value }); } catch { return null; }
    }

    const listable = () => !!serverNow() && TOKEN.test(token.value.trim());

    function pendingValid() {
      const remote = activeRecord()?.remote;
      let now = null;
      try { now = keyOf(target()); } catch { /* an invalid target cannot be confirmed */ }
      return !!pendingDelete && !!remote && !remote.deleted && !!(remote.bookmark || remote.folder) &&
        remote.version === pendingDelete.version && now === pendingDelete.key;
    }

    function renderCopies() {
      const server = serverNow();
      const live = copies && server && copies.key === keyOf(server) ? copies : null;
      copiesButton.disabled = busy || !listable();
      copiesMore.hidden = !live?.next;
      copiesMore.disabled = busy;
      if (shown !== live || (live && copiesBox.children.length !== live.items.length)) {
        while (copiesBox.firstChild) copiesBox.removeChild(copiesBox.firstChild);
        for (const copy of live?.items || []) {
          const item = doc.createElement("button");
          item.type = "button";
          item.className = "sync-button sync-copy-item";
          item.setAttribute("data-copy-id", copy.id);
          item.textContent = `${copy.title || "(제목 없음)"} · ${copy.kind === "folder" ? "폴더" : "북마크"} · ID ${copy.id} · 버전 ${copy.version}`;
          item.addEventListener("click", () => {
            if (busy) return;
            object.value = copy.id;
            epoch += 1;
            pendingDelete = null;
            outbox?.invalidate();
            showStatus("객체 ID를 채웠습니다. 서버 버전 읽기로 사본을 확인할 수 있습니다.");
            render();
          });
          copiesBox.appendChild(item);
        }
        shown = live;
      }
      for (const item of copiesBox.children) item.disabled = busy;
      copiesSummary.textContent = !live ? "버튼을 눌러 이 계정의 서버 사본 목록을 불러옵니다. 북마크 주소와 폴더 내용은 목록에 포함되지 않습니다." :
        live.items.length ? `서버 사본 ${live.items.length}개${live.next ? " · 더 있음" : ""}` : "이 계정에 서버 사본이 없습니다.";
    }

    // The folder the user picked, converted for sync; recomputed when the choice or the tree changes.
    function folderChoice() {
      const entry = folderPicker.value === "" ? null : localFolders[Number(folderPicker.value)];
      if (!entry) return { entry: null, value: null, error: "", skipped: 0 };
      try {
        const built = folderFromNode(entry.node);
        return { entry, value: built.value, error: "", skipped: built.skipped };
      } catch (error) {
        return { entry, value: null, error: error instanceof SyncError ? error.message : "폴더를 읽지 못했습니다.", skipped: 0 };
      }
    }

    function activeRecord() {
      try { return sync.recordFor(target()); } catch { return null; }
    }

    async function readFolder(id) {
      const tree = await bookmarksApi.getTree();
      const entry = foldersIn(tree).find((candidate) => candidate.id === id);
      if (!entry) throw new SyncError("선택한 폴더를 찾지 못했습니다. 폴더를 다시 선택하세요.");
      return folderFromNode(entry.node);
    }

    async function buildOutboxPlan(mode) {
      const aim = target();
      const credential = token.value.trim();
      if (!TOKEN.test(credential)) throw new SyncError("기기 ID와 비밀 값으로 구성된 기기 토큰을 입력하세요.");
      const inputs = fields.map((input) => input.value);
      const { remote } = sync.recordFor(aim);
      const expected_version = remote?.version ?? 0;
      const choice = mode === "folder" ? folderPicker : mode === "bookmark" ? picker : null;
      const selection = choice?.value ?? null;
      let value, skipped = 0;
      if (mode === "delete") {
        value = remote?.bookmark || remote?.folder;
        if (!value || remote.deleted || expected_version < 1) throw new SyncError("삭제를 예약하려면 먼저 서버 사본을 읽으세요.");
      } else if (mode === "folder") {
        if (remote?.bookmark) throw new SyncError("이 객체에는 북마크 사본이 있습니다. 다른 객체 ID를 사용하세요.");
        const id = selection === "" ? null : localFolders[Number(selection)]?.id;
        if (!id) throw new SyncError("올릴 폴더를 선택하세요.");
        ({ value, skipped } = await readFolder(id));
      } else {
        if (remote?.folder) throw new SyncError("이 객체에는 폴더 사본이 있습니다. 다른 객체 ID를 사용하세요.");
        value = selected();
        if (!value) throw new SyncError("올릴 북마크를 선택하세요.");
        const tree = await bookmarksApi.getTree();
        if (!bookmarksIn(tree).some((bookmark) => sameBookmark(bookmark, value))) {
          throw new SyncError("선택한 북마크가 바뀌었습니다. 화면을 새로 열어 북마크를 다시 선택하세요.");
        }
      }
      if (fields.some((input, index) => input.value !== inputs[index]) || (choice?.value ?? null) !== selection || sync.recordFor(aim).remote !== remote) {
        throw new SyncError("대상이나 내용이 바뀌었습니다. 다시 미리 보세요.");
      }
      return { target: aim, token: credential, expected_version, value, skipped, inputs, selection };
    }

    function showStatus(text, isError = false) {
      status.textContent = text;
      if (isError) status.setAttribute("data-error", "");
      else status.removeAttribute("data-error");
    }

    function render() {
      const local = selected();
      const record = activeRecord();
      const remote = record?.remote;
      const conflict = record?.conflict;
      const ready = fields.every((input) => input.value.trim());
      const matching = sameBookmark(local, remote?.bookmark);
      for (const input of fields) input.disabled = busy;
      picker.disabled = busy || localBookmarks.length === 0;
      readButton.disabled = busy || !ready;
      uploadButton.disabled = busy || !ready || !local || !!conflict || matching;
      saveButton.disabled = busy || !remote?.bookmark;
      uploadButton.textContent = remote?.deleted ? "삭제된 사본 복구" :
        remote?.bookmark ? "서버 사본 교체" : "서버에 올리기";
      uploadButton.disabled = uploadButton.disabled || !!remote?.folder;
      const choice = folderChoice();
      const folderSame = sameFolder(choice.value, remote?.folder);
      folderPicker.disabled = busy || localFolders.length === 0;
      folderUploadButton.disabled = busy || !ready || !choice.value || !!conflict || folderSame || !!remote?.bookmark;
      folderUploadButton.textContent = remote?.deleted ? "삭제된 폴더 복구" :
        remote?.folder ? "서버 폴더 교체" : "폴더를 서버에 올리기";
      folderImportButton.disabled = busy || !remote?.folder;
      if (choice.error) folderSummary.textContent = choice.error;
      else if (choice.value) {
        folderSummary.textContent = describeFolder(choice.value) +
          (choice.skipped ? ` · 지원하지 않는 주소 ${choice.skipped}개는 제외됩니다` : "") +
          (remote?.folder ? (folderSame ? " · 서버 폴더와 같습니다" : " · 서버 폴더와 다릅니다") : "");
      } else folderSummary.textContent = localFolders.length ? "올릴 폴더를 선택하세요." : "올릴 수 있는 폴더가 없습니다.";
      localAddress.hidden = !local;
      localAddress.textContent = local?.url || "";
      remoteAddress.hidden = !remote?.bookmark;
      remoteAddress.textContent = remote?.bookmark?.url || "";
      if (!remote) remoteSummary.textContent = "서버에서 읽어온 사본이 여기에 표시됩니다.";
      else if (remote.bookmark) remoteSummary.textContent = `버전 ${remote.version} · ${remote.bookmark.title}`;
      else if (remote.folder) remoteSummary.textContent = `버전 ${remote.version} · 폴더 ${remote.folder.title} (${describeFolder(remote.folder)})`;
      else if (remote.deleted) remoteSummary.textContent = `버전 ${remote.version} · 삭제된 사본`;
      else remoteSummary.textContent = "이 객체 ID에 저장된 사본이 없습니다.";
      conflictBox.hidden = !conflict;
      if (conflict) {
        conflictNote.textContent = conflict.current === null
          ? "기기의 북마크는 그대로 유지됩니다."
          : `충돌 당시 서버 버전은 ${conflict.current}입니다. 기기의 북마크는 그대로 유지됩니다.`;
      }
      if (pendingDelete && !pendingValid()) pendingDelete = null;
      deleteButton.disabled = busy || !ready || !(remote && !remote.deleted && (remote.bookmark || remote.folder)) || !!pendingDelete;
      deleteBox.hidden = !pendingDelete;
      deleteYes.disabled = busy || !pendingDelete;
      deleteNo.disabled = busy || !pendingDelete;
      if (pendingDelete && remote) {
        const what = remote.folder ? `폴더 "${remote.folder.title}"` : `북마크 "${remote.bookmark.title}"`;
        deleteNote.textContent = `서버에 있는 ${what} 사본(객체 ${object.value.trim()}, 버전 ${remote.version})만 삭제합니다. 이 기기의 북마크는 바뀌지 않으며, 서버 사본은 이 화면에서 되돌릴 수 없습니다.`;
      }
      renderCopies();
      renderRemember();
      const canSchedule = !busy && !storing && ready;
      outbox?.view({
        bookmark: canSchedule && !!local && !remote?.folder,
        folder: canSchedule && !!choice.value && !remote?.bookmark,
        delete: canSchedule && !!remote && !remote.deleted && !!(remote.bookmark || remote.folder),
      });
    }

    function replaceOptions() {
      const oldValue = picker.value;
      while (picker.firstChild) picker.removeChild(picker.firstChild);
      const placeholder = doc.createElement("option");
      placeholder.value = "";
      placeholder.textContent = localBookmarks.length ? "북마크 선택" : "올릴 수 있는 북마크가 없습니다";
      picker.appendChild(placeholder);
      localBookmarks.forEach((bookmark, index) => {
        const option = doc.createElement("option");
        option.value = String(index);
        option.textContent = `${bookmark.title} (${new URL(bookmark.url).hostname})`;
        picker.appendChild(option);
      });
      picker.value = oldValue;
    }

    function replaceFolderOptions(tree) {
      const oldId = localFolders[Number(folderPicker.value)]?.id;
      localFolders = foldersIn(tree);
      while (folderPicker.firstChild) folderPicker.removeChild(folderPicker.firstChild);
      const placeholder = doc.createElement("option");
      placeholder.value = "";
      placeholder.textContent = localFolders.length ? "폴더 선택" : "올릴 수 있는 폴더가 없습니다";
      folderPicker.appendChild(placeholder);
      localFolders.forEach((entry, index) => {
        const option = doc.createElement("option");
        option.value = String(index);
        option.textContent = entry.label;
        folderPicker.appendChild(option);
      });
      const kept = localFolders.findIndex((entry) => entry.id === oldId);
      folderPicker.value = kept === -1 ? "" : String(kept);
    }

    async function refreshLocal() {
      const tree = await bookmarksApi.getTree();
      localBookmarks = bookmarksIn(tree);
      replaceOptions();
      replaceFolderOptions(tree);
    }

    async function action(pending, operation) {
      if (busy || storing) return;
      busy = true;
      pendingDelete = null;
      outbox?.invalidate();
      showStatus(pending);
      render();
      try { showStatus(await operation()); } catch (error) {
        showStatus(error instanceof SyncError ? error.message : "작업을 완료하지 못했습니다.", true);
      } finally {
        busy = false;
        render();
      }
    }

    for (const input of fields) {
      input.addEventListener("input", () => {
        if (input === endpoint || input === account) token.value = "";
        invalidate();
        showStatus("");
        render();
      });
    }
    function selectionChanged() { outbox?.invalidate(); render(); }
    picker.addEventListener("change", selectionChanged);
    readButton.addEventListener("click", () => action("서버 사본을 확인하는 중입니다.", async () => {
      await sync.read(target(), token.value.trim());
      return "서버 상태를 확인했습니다.";
    }));
    uploadButton.addEventListener("click", () => action("북마크를 올리는 중입니다.", async () => {
      const uploaded = await sync.upload(target(), token.value.trim(), selected());
      return uploaded ? "북마크를 서버에 올렸습니다." : "북마크 업로드가 보류되었습니다.";
    }));
    saveButton.addEventListener("click", () => action("북마크를 추가하는 중입니다.", async () => {
      const remote = activeRecord()?.remote?.bookmark;
      const created = await saveBookmark(bookmarksApi, remote);
      if (created) {
        localBookmarks.push(remote);
        replaceOptions();
      }
      return created ? "이 기기의 북마크바에 추가했습니다." : "같은 제목과 주소의 북마크가 이미 있습니다.";
    }));
    folderPicker.addEventListener("change", selectionChanged);
    folderUploadButton.addEventListener("click", () => action("폴더를 올리는 중입니다.", async () => {
      // Re-read the chosen folder so edits made since the page opened are what gets uploaded.
      const id = localFolders[Number(folderPicker.value)]?.id;
      const built = await readFolder(id);
      const uploaded = await sync.uploadFolder(target(), token.value.trim(), built.value);
      return uploaded ? "폴더를 서버에 올렸습니다." : "폴더 업로드가 보류되었습니다.";
    }));
    folderImportButton.addEventListener("click", () => action("폴더를 추가하는 중입니다.", async () => {
      const remote = activeRecord()?.remote?.folder;
      const result = await importFolder(bookmarksApi, remote);
      if (result.folders === 0 && result.bookmarks === 0) return "서버 폴더의 항목이 이미 모두 있습니다.";
      await refreshLocal();
      return `북마크바에 폴더 ${result.folders}개와 북마크 ${result.bookmarks}개를 추가했습니다.`;
    }));
    copiesButton.addEventListener("click", () => action("서버의 사본 목록을 확인하는 중입니다.", async () => {
      const mine = epoch;
      const server = serverOf({ endpoint: endpoint.value, account_id: account.value });
      const page = await sync.listCopies(server, token.value.trim());
      if (mine !== epoch) return STALE;
      copies = { key: keyOf(server), items: page.copies, next: page.next };
      return page.copies.length ? "서버 사본 목록을 불러왔습니다. 사본을 고르면 객체 ID가 채워집니다." : "이 계정에 서버 사본이 없습니다.";
    }));
    copiesMore.addEventListener("click", () => action("서버 사본 목록을 더 불러오는 중입니다.", async () => {
      const mine = epoch;
      const server = serverOf({ endpoint: endpoint.value, account_id: account.value });
      const current = copies;
      if (!current?.next || current.key !== keyOf(server)) throw new SyncError("목록을 다시 불러오세요.");
      const page = await sync.listCopies(server, token.value.trim(), current.next);
      if (mine !== epoch || copies !== current) return STALE;
      copies = { key: current.key, items: current.items.concat(page.copies), next: page.next };
      return "서버 사본 목록을 더 불러왔습니다.";
    }));
    deleteButton.addEventListener("click", () => {
      if (busy) return;
      const remote = activeRecord()?.remote;
      if (!remote || remote.deleted || !(remote.bookmark || remote.folder)) return;
      outbox?.invalidate();
      pendingDelete = { key: keyOf(target()), version: remote.version };
      showStatus("");
      render();
    });
    deleteNo.addEventListener("click", () => {
      if (busy) return;
      pendingDelete = null;
      showStatus("삭제하지 않았습니다. 서버 사본은 그대로입니다.");
      render();
    });
    deleteYes.addEventListener("click", () => {
      if (busy) return;
      if (!pendingValid()) {
        pendingDelete = null;
        showStatus("서버 사본 정보가 바뀌었습니다. 서버 버전을 다시 읽은 뒤 삭제를 다시 확인하세요.", true);
        render();
        return;
      }
      return action("서버 사본을 삭제하는 중입니다.", async () => {
        const mine = epoch;
        const aim = target();
        try {
          const result = await sync.deleteCopy(aim, token.value.trim());
          copies = null;
          if (mine !== epoch) return STALE;
          if (!result.deleted) {
            throw new SyncError(result.current === null
              ? "서버 사본이 그 사이 바뀌어 삭제하지 않았습니다. 서버 버전을 다시 읽은 뒤 삭제를 다시 확인하세요."
              : `서버 사본이 그 사이 바뀌어(현재 버전 ${result.current}) 삭제하지 않았습니다. 서버 버전을 다시 읽은 뒤 삭제를 다시 확인하세요.`);
          }
          return "서버 사본을 삭제했습니다. 이 기기의 북마크는 바뀌지 않았습니다.";
        } finally {
          copies = null;
        }
      });
    });
    if (rememberOn) {
      rememberConsent.addEventListener("change", render);
      rememberSave.addEventListener("click", () => storeAction(async () => {
        if (!rememberConsent.checked) throw new SyncError("연결을 기억하려면 동의에 체크하세요.");
        const server = serverOf({ endpoint: endpoint.value, account_id: account.value });
        // Exactly these two fields are written; the token and object id never are.
        await storageApi.set({ [CONNECTION_KEY]: { endpoint: server.endpoint, account_id: server.account_id } });
        remembered = { state: "valid", server };
        rememberConsent.checked = false;
        return "서버 주소와 계정 ID를 이 프로필에 기억했습니다. 기기 토큰은 저장하지 않습니다.";
      }));
      rememberUse.addEventListener("click", () => storeAction(async () => {
        const mine = epoch;
        remembered = await readRemembered();
        if (remembered.state === "error") throw new SyncError("저장된 연결을 확인하지 못했습니다.");
        if (remembered.state === "none") throw new SyncError("저장된 연결이 없습니다.");
        if (remembered.state === "invalid") throw new SyncError("저장된 연결 정보가 올바르지 않습니다. 잊은 뒤 다시 기억하세요.");
        if (mine !== epoch) return STALE;
        if (remembered.server) {
          endpoint.value = remembered.server.endpoint;
          account.value = remembered.server.account_id;
        }
        token.value = "";
        invalidate();
        win.dispatchEvent?.(new Event("naru-sync-connection-changed"));
        // Drop any cached server copy for the filled-in target; nothing is requested.
        const record = activeRecord();
        if (record) { record.remote = null; record.conflict = null; }
        return "저장된 연결을 입력란에 채웠습니다. 기기 토큰을 입력하거나 저장 상태를 확인하세요. 서버에는 요청하지 않았습니다.";
      }));
      rememberForget.addEventListener("click", () => storeAction(async () => {
        await storageApi.remove(CONNECTION_KEY);
        remembered = { state: "none", server: null };
        return "저장된 연결을 잊었습니다. 입력란의 값은 그대로입니다.";
      }));
    }
    win.addEventListener("pagehide", () => { token.value = ""; invalidate(); });
    win.addEventListener("pageshow", () => { render(); });

    const loaded = action("북마크를 읽는 중입니다.", async () => {
      await refreshLocal();
      return "";
    });
    if (rememberOn) {
      storing = true;
      render();
      readRemembered().then((result) => { remembered = result; }).finally(() => { storing = false; render(); });
    }
    return outbox ? Promise.all([loaded, outbox.ready]) : loaded;
  }

  if (typeof module === "object" && module.exports) {
    module.exports = {
      targetOf, serverOf, bookmarkOf, bookmarkSnapshotOf, bookmarksIn, barOf, saveBookmark, createSync, mount,
      folderValueOf, folderFromNode, foldersIn, importFolder, describeFolder,
      savedConnectionOf, CONNECTION_KEY, TOKEN, RAW_TOKEN, SAVED_REFERENCE, errorForStatus, requestDevice, SyncError,
    };
  } else {
    r.NaruCloudSync = { serverOf, targetOf, bookmarkOf, bookmarkSnapshotOf, barOf, TOKEN, RAW_TOKEN, SAVED_REFERENCE, errorForStatus, requestDevice, SyncError };
    if (r.document) mount({
      doc: r.document, win: r, api: r.naruApi, bookmarksApi: r.chrome?.bookmarks,
      storageApi: r.chrome?.storage?.local, onOutbox: (controller) => { r.NaruCloudSync.outbox = controller; },
    });
  }
})(typeof globalThis !== "undefined" ? globalThis : this);
