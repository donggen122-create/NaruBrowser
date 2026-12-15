// Owner screen for sharing a conversation the user chose, through the native Naru server client.
// Nothing is created, listed or sent until the owner presses a button; no auth or draft is persisted.
(function (root) {
  "use strict";

  const r = /** @type {any} */ (root);
  const ID = /^[A-Za-z0-9_-]{1,64}$/;
  const DEVICE_TOKEN = /^[A-Za-z0-9_-]{1,64}\.[A-Za-z0-9_-]{43}$/;
  const ADMIN_TOKEN = /^[A-Za-z0-9_-]{43}$/;
  const NONCE = /^#[0-9a-f]{32}$/;
  const TTLS = [86400, 604800, 2592000]; // 1, 7 and 30 days
  const STATES = ["active", "expired", "revoked"];
  const STATE_TEXT = { active: "공유 중", expired: "만료됨", revoked: "폐기됨" };
  const MAX_TITLE = 120;
  const MAX_MESSAGES = 100;
  const MAX_TEXT = 8192;
  const MAX_TOTAL = 32768;
  const DRAFT_WAIT_MS = 60000;
  const CONTROL = /[\u0000-\u001f\u007f-\u009f]/;
  const BODY_CONTROL = /[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f-\u009f]/;

  class ShareError extends Error {}
  /** @param {string} message @returns {never} */
  const fail = (message) => { throw new ShareError(message); };
  const bytes = (text) => new TextEncoder().encode(text).length;
  const hex = (random, size) => Array.from(random(size), (byte) => byte.toString(16).padStart(2, "0")).join("");
  const cryptoRandom = (size) => (r.crypto || (typeof globalThis !== "undefined" ? globalThis.crypto : null)).getRandomValues(new Uint8Array(size));

  // Same rules as the bookmark screen's parser (cloud-sync.js targetOf), without an object ID.
  function targetOf(input) {
    let endpoint = null;
    try { endpoint = new URL(input.endpoint.trim()); } catch {
      return fail("나루 서버 주소를 입력하세요.");
    }
    if (!endpoint) return fail("나루 서버 주소를 입력하세요.");
    const loopback = endpoint.hostname === "localhost" || endpoint.hostname === "[::1]" ||
      /^127\.(?:\d{1,3}\.){2}\d{1,3}$/.test(endpoint.hostname);
    if ((endpoint.protocol !== "https:" && !(endpoint.protocol === "http:" && loopback)) ||
        endpoint.username || endpoint.password || endpoint.pathname !== "/" ||
        endpoint.search || endpoint.hash || endpoint.origin !== endpoint.href.slice(0, -1)) {
      fail("경로가 없는 HTTPS 서버 주소를 입력하세요. 개발 서버에는 로컬 HTTP 주소를 쓸 수 있습니다.");
    }
    const account_id = input.account_id.trim();
    if (!ID.test(account_id)) fail("계정 ID는 영문, 숫자, 밑줄, 붙임표 1~64자로 입력하세요.");
    return { endpoint: endpoint.origin, account_id };
  }

  function titleOf(value) {
    const title = typeof value === "string" ? value.trim() : "";
    if (!title) fail("공유 제목을 입력하세요.");
    if (CONTROL.test(title)) fail("제목에는 줄바꿈이나 제어 문자를 쓸 수 없습니다.");
    if (bytes(title) > MAX_TITLE) fail(`제목은 UTF-8 ${MAX_TITLE}바이트 이하여야 합니다. 제목을 줄여 주세요.`);
    return title;
  }

  function messagesOf(list) {
    if (!Array.isArray(list) || list.length < 1 || list.length > MAX_MESSAGES) {
      fail(`공유할 메시지는 1~${MAX_MESSAGES}개여야 합니다.`);
    }
    let total = 0;
    const messages = list.map((item) => {
      if (!item || !["user", "assistant"].includes(item.role) || typeof item.text !== "string" ||
          !item.text.trim() || BODY_CONTROL.test(item.text)) fail("공유할 수 없는 메시지가 있습니다.");
      const size = bytes(item.text);
      if (size > MAX_TEXT) fail(`메시지 하나는 ${MAX_TEXT}바이트 이하여야 합니다.`);
      total += size;
      return { role: item.role, text: item.text };
    });
    if (total > MAX_TOTAL) fail(`메시지 전체는 ${MAX_TOTAL}바이트 이하여야 합니다.`);
    return messages;
  }

  // A received draft: messages are checked now; the title stays editable and is checked on upload.
  function snapshotOf(raw) {
    if (!raw || typeof raw.title !== "string" || raw.title.length > 2048) fail("받은 대화 초안이 올바르지 않습니다.");
    return { title: raw.title, messages: messagesOf(raw.messages) };
  }

  function metaOf(body) {
    if (!body || typeof body.id !== "string" || !ID.test(body.id) || typeof body.title !== "string" ||
        !STATES.includes(body.status) || !Number.isSafeInteger(body.expires_at) || body.expires_at < 0) {
      fail("서버 응답을 확인할 수 없습니다.");
    }
    return body;
  }

  function errorForStatus(status) {
    if ([401, 403].includes(status)) return new ShareError("이 계정의 관리자 또는 기기 토큰인지 확인하세요.");
    if (status === 413) return new ShareError("공유 내용이 서버의 크기 한도를 초과합니다.");
    if (status === 507) return new ShareError("활성 공유가 한도에 도달했습니다. 기존 공유를 폐기한 뒤 다시 시도하세요.");
    if (status === 409) return new ShareError("서버에 같은 ID의 다른 공유가 있습니다. 다시 시도하면 새 ID를 만듭니다.");
    return new ShareError("나루 서버가 요청을 처리하지 못했습니다.");
  }

  const AMBIGUOUS = " 같은 내용과 설정으로 다시 시도하면 같은 링크 ID를 다시 사용합니다.";

  function createShares(command, random = cryptoRandom) {
    let pending = null; // the random ID and secret of an upload whose outcome is unknown

    const checkToken = (token) => {
      if (!DEVICE_TOKEN.test(token) && !ADMIN_TOKEN.test(token)) fail("관리자 토큰 또는 기기 토큰을 입력하세요.");
    };

    async function request(target, token, operation, extra) {
      checkToken(token);
      const reply = await command({ type: "naru_device_request", ...target, token, operation, ...extra });
      if (!reply || reply.ok !== true || !Number.isInteger(reply.status)) {
        fail("나루 서버에 연결하지 못했습니다. 서버 주소와 연결 상태를 확인하세요.");
      }
      return reply;
    }

    async function create(target, token, draft, ttl) {
      const title = titleOf(draft.title);
      const messages = messagesOf(draft.messages);
      if (!TTLS.includes(ttl)) fail("공유 기간을 선택하세요.");
      checkToken(token);
      const key = JSON.stringify([target.endpoint, target.account_id, ttl, title, messages]);
      if (pending?.key !== key) pending = { key, id: hex(random, 16), secret: hex(random, 32) };
      const mine = pending;
      let reply;
      try {
        reply = await request(target, token, "share_create", {
          body: { id: mine.id, share_secret: mine.secret, ttl_seconds: ttl, title, messages },
        });
      } catch (error) {
        throw new ShareError(error.message + AMBIGUOUS);
      }
      if (![200, 201].includes(reply.status)) {
        const error = errorForStatus(reply.status);
        if (reply.status >= 500 || [408, 429].includes(reply.status)) throw new ShareError(error.message + AMBIGUOUS);
        pending = null; // a definite rejection: the next attempt starts over
        throw error;
      }
      const share = reply.body;
      if (!share || share.id !== mine.id || !Number.isSafeInteger(share.generation) || share.generation < 1 ||
          share.status !== "active" || share.title !== title || !Number.isSafeInteger(share.expires_at)) {
        fail("서버 응답을 확인할 수 없습니다." + AMBIGUOUS);
      }
      pending = null;
      return {
        share,
        link: `${target.endpoint}/share#${target.account_id}/${share.id}/${share.generation}/${mine.secret}`,
      };
    }

    async function list(target, token) {
      const reply = await request(target, token, "share_list");
      if (reply.status !== 200) throw errorForStatus(reply.status);
      if (!Array.isArray(reply.body?.shares)) fail("서버 응답을 확인할 수 없습니다.");
      return reply.body.shares.map(metaOf);
    }

    async function revoke(target, token, id) {
      if (!ID.test(id)) fail("폐기할 공유를 선택하세요.");
      const reply = await request(target, token, "share_revoke", { object_id: id });
      if (reply.status === 404) fail("이미 없거나 이 토큰으로 관리할 수 없는 공유입니다.");
      if (reply.status !== 200) throw errorForStatus(reply.status);
      const share = metaOf(reply.body);
      if (share.id !== id || share.status !== "revoked") fail("서버 응답을 확인할 수 없습니다.");
      return share;
    }

    return { create, list, revoke, reset() { pending = null; } };
  }

  const when = (seconds) => new Date(seconds * 1000).toLocaleString("ko-KR");

  function mount({ doc, win, api, Channel, random }) {
    const field = (name) => doc.getElementById("share-" + name);
    const names = ["endpoint", "account", "token", "list", "items", "revoke-box", "revoke-note",
      "revoke-confirm", "revoke-cancel", "draft", "title", "title-note", "messages", "ttl", "confirm",
      "create", "result", "link", "copy", "status"];
    const el = Object.fromEntries(names.map((name) => [name, field(name)]));
    const shares = createShares((body) => api.command(body), random);
    const credentials = [el.endpoint, el.account, el.token];
    let epoch = 0;
    let busy = false;
    let draft = null;
    let items = null;
    let link = "";
    let linkedId = "";
    let revoking = null;
    let channel = null;
    let timer = null;

    const target = () => targetOf({ endpoint: el.endpoint.value, account_id: el.account.value });
    const live = (mine) => mine === epoch;
    const clear = (node) => { while (node.firstChild) node.removeChild(node.firstChild); };
    const make = (tag, text, parent) => {
      const node = doc.createElement(tag);
      node.textContent = text;
      parent.appendChild(node);
      return node;
    };

    function showStatus(text, isError = false) {
      el.status.textContent = text;
      if (isError) el.status.setAttribute("data-error", "");
      else el.status.removeAttribute("data-error");
    }

    function titleProblem() {
      try { titleOf(el.title.value); return ""; } catch (error) { return error.message; }
    }

    function render() {
      const ready = credentials.every((input) => input.value.trim());
      const problem = draft ? titleProblem() : "";
      for (const input of credentials) input.disabled = busy;
      el.list.disabled = busy || !ready;
      el.draft.hidden = !draft;
      el.title.disabled = el.ttl.disabled = el.confirm.disabled = busy || !draft;
      el["title-note"].textContent = problem;
      el.create.disabled = busy || !ready || !draft || !!problem || !el.confirm.checked;
      el.result.hidden = !link;
      el.link.textContent = link;
      el.copy.disabled = !link;
      el["revoke-box"].hidden = !revoking;
      el["revoke-confirm"].disabled = el["revoke-cancel"].disabled = busy;
      if (revoking) el["revoke-note"].textContent = `"${revoking.title}" 공유를 폐기합니다. 이 링크는 즉시 열 수 없게 되며 되돌릴 수 없습니다.`;
    }

    function renderItems() {
      clear(el.items);
      if (!items) return;
      if (!items.length) make("li", "공유가 없습니다.", el.items);
      for (const share of items) {
        const row = doc.createElement("li");
        make("strong", share.title, row);
        make("span", ` · ${STATE_TEXT[share.status]} · ${when(share.expires_at)}까지` +
          (Number.isInteger(share.message_count) ? ` · 메시지 ${share.message_count}개` : ""), row);
        if (share.status === "active") {
          const button = make("button", "폐기", row);
          button.className = "sync-button";
          button.setAttribute("type", "button");
          button.addEventListener("click", () => {
            if (busy) return;
            revoking = share;
            showStatus("");
            render();
          });
        }
        el.items.appendChild(row);
      }
    }

    function renderDraft() {
      clear(el.messages);
      el.title.value = draft?.title || "";
      for (const message of draft?.messages || []) {
        const item = doc.createElement("div");
        make("p", message.role === "user" ? "사용자" : "나루", item).className = "sync-muted";
        make("pre", message.text, item);
        el.messages.appendChild(item);
      }
    }

    // Credentials changed, or the page is leaving: nothing shown or in flight may outlive them.
    function invalidate() {
      epoch += 1;
      items = null;
      shares.reset();
      link = "";
      linkedId = "";
      revoking = null;
      el.confirm.checked = false;
      renderItems();
    }

    function closeChannel() {
      win.clearTimeout(timer);
      timer = null;
      if (channel) channel.close();
      channel = null;
    }

    async function action(pending, operation) {
      if (busy) return;
      busy = true;
      const mine = epoch;
      showStatus(pending);
      render();
      try {
        const text = await operation(mine);
        if (live(mine)) showStatus(text);
      } catch (error) {
        if (live(mine)) showStatus(error instanceof ShareError ? error.message : "작업을 완료하지 못했습니다.", true);
      } finally {
        busy = false;
        if (live(mine)) el.confirm.checked = false;
        render();
      }
    }

    for (const input of credentials) {
      input.addEventListener("input", () => {
        if (input !== el.token) el.token.value = "";
        invalidate();
        showStatus("");
        render();
      });
    }
    for (const input of [el.title, el.ttl]) {
      input.addEventListener("input", () => { el.confirm.checked = false; render(); });
    }
    el.ttl.addEventListener("change", () => { el.confirm.checked = false; render(); });
    el.confirm.addEventListener("change", render);
    el.list.addEventListener("click", () => action("공유 목록을 불러오는 중입니다.", async (mine) => {
      const found = await shares.list(target(), el.token.value.trim());
      if (!live(mine)) return "";
      items = found;
      revoking = null;
      renderItems();
      return `공유 ${found.length}개를 불러왔습니다.`;
    }));
    el.create.addEventListener("click", () => action("대화를 서버에 올리는 중입니다.", async (mine) => {
      if (!draft || !el.confirm.checked) fail("올릴 내용을 확인하고 동의 칸을 선택하세요.");
      const done = await shares.create(target(), el.token.value.trim(),
        { title: el.title.value, messages: draft.messages }, Number(el.ttl.value));
      if (!live(mine)) return "";
      link = done.link;
      linkedId = done.share.id;
      return `공유를 만들었습니다. ${when(done.share.expires_at)}까지 열 수 있습니다. 링크는 직접 복사하세요.`;
    }));
    el["revoke-cancel"].addEventListener("click", () => { revoking = null; render(); });
    el["revoke-confirm"].addEventListener("click", () => action("공유를 폐기하는 중입니다.", async (mine) => {
      const id = revoking?.id;
      const revoked = await shares.revoke(target(), el.token.value.trim(), id);
      if (!live(mine)) return "";
      items = items.map((item) => item.id === id ? revoked : item);
      if (linkedId === id) { linkedId = ""; link = ""; }
      revoking = null;
      renderItems();
      return "공유를 폐기했습니다.";
    }));
    el.copy.addEventListener("click", async () => {
      const mine = epoch;
      const text = link;
      try {
        await win.navigator.clipboard.writeText(text);
        if (live(mine)) showStatus("링크를 복사했습니다.");
      } catch {
        if (live(mine)) showStatus("복사하지 못했습니다. 링크를 직접 선택해 복사하세요.", true);
      }
    });
    win.addEventListener("pagehide", () => {
      closeChannel();
      draft = null;
      renderDraft();
      invalidate();
      el.token.value = "";
      render();
    });

    // Optional draft handoff: only the fixed 32-hex nonce in the address opens the channel.
    if (NONCE.test(win.location.hash) && Channel) {
      channel = new Channel("naru-share-draft-" + win.location.hash.slice(1));
      channel.addEventListener("message", (event) => {
        const data = event.data;
        if (!channel || data?.type !== "draft") return;
        closeChannel();
        try {
          draft = snapshotOf(data.snapshot);
          showStatus("받은 대화를 확인하세요. 내용을 읽고 동의해야 올릴 수 있습니다.");
        } catch (error) {
          showStatus(error.message, true);
        }
        renderDraft();
        render();
      });
      timer = win.setTimeout(() => {
        closeChannel();
        showStatus("대화 초안을 받지 못했습니다. 공유 목록은 계속 관리할 수 있습니다.", true);
      }, DRAFT_WAIT_MS);
      channel.postMessage({ type: "ready" });
    }
    render();
  }

  if (typeof module === "object" && module.exports) {
    module.exports = { targetOf, titleOf, messagesOf, snapshotOf, createShares, mount };
  } else {
    mount({
      doc: r.document, win: r, api: r.naruApi, Channel: r.BroadcastChannel,
      random: cryptoRandom,
    });
  }
})(typeof globalThis !== "undefined" ? globalThis : this);
