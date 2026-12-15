// Pass a draft between these two extension pages without writing it to storage.
/** @param {any} root */
(function (root) {
  "use strict";

  const r = /** @type {any} */ (root);

  const PAGE = "durable-downloads.html";
  const MESSAGE = "naru:prepare-background-download";
  const HASH_PREFIX = "#prepare-";
  const NONCE = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
  const TTL_MS = 15000;
  const MAX_URL = 2048;
  const LOOPBACK = new Set(["localhost", "127.0.0.1", "[::1]"]);
  const URL_ERRORS = Object.freeze({
    empty: "다운로드 주소를 입력하세요.",
    long: "주소가 너무 깁니다.",
    space: "주소에 공백이나 제어 문자가 있습니다.",
    invalid: "올바른 주소가 아닙니다.",
    scheme: "https:// 로 시작하는 주소만 받을 수 있습니다.",
    userinfo: "로그인 정보(사용자 이름·비밀번호)가 들어간 주소는 받지 않습니다.",
    fragment: "# 이후 부분이 있는 주소는 받지 않습니다. # 를 지우고 다시 입력하세요.",
  });

  // The native background download route also validates the address before starting.
  function checkUrl(raw) {
    if (typeof raw !== "string") return "empty";
    const text = raw.trim();
    if (!text) return "empty";
    if (text.length > MAX_URL) return "long";
    if (/[\u0000- \u007f-\u009f]/.test(text)) return "space";
    if (text.includes("#")) return "fragment";
    if (text.includes("\\")) return "invalid";
    if (!/^https?:\/\//i.test(text)) return /^[a-z][a-z0-9+.-]*:/i.test(text) ? "scheme" : "invalid";
    let parsed;
    try { parsed = new URL(text); } catch (_) { return "invalid"; }
    if (parsed.protocol !== "https:" && parsed.protocol !== "http:") return "scheme";
    if (/^[a-z][a-z0-9+.-]*:\/\/[^/?]*@/i.test(text) || parsed.username || parsed.password) return "userinfo";
    if (!parsed.hostname) return "invalid";
    if (parsed.protocol === "http:" && !LOOPBACK.has(parsed.hostname)) return "scheme";
    return null;
  }

  function mountSource({ doc, win, runtime, tabs }) {
    const input = doc.getElementById("dq-url");
    const button = doc.getElementById("dq-prepare-background");
    const status = doc.getElementById("dq-prepare-status");
    if (!input || !button || !status || !runtime?.onMessage || typeof tabs?.create !== "function") return;

    const pageUrl = runtime.getURL(PAGE);
    const pending = new Map();

    function discard(nonce) {
      const draft = pending.get(nonce);
      if (!draft) return;
      pending.delete(nonce);
      win.clearTimeout(draft.timer);
      draft.resolveTab(null);
    }

    runtime.onMessage.addListener((message, sender, respond) => {
      if (message?.type !== MESSAGE || typeof message.nonce !== "string" || !NONCE.test(message.nonce)) return;
      const nonce = message.nonce;
      const draft = pending.get(nonce);
      if (!draft || sender?.id !== runtime.id || sender.frameId !== 0 || !Number.isInteger(sender.tab?.id) || sender.tab.id < 0) return;
      if (sender.url !== pageUrl && sender.url !== pageUrl + HASH_PREFIX + nonce) return;

      function deliver(tabId) {
        if (pending.get(nonce) !== draft || tabId !== sender.tab.id || Date.now() >= draft.expires) return false;
        discard(nonce);
        respond({ url: draft.url });
        return true;
      }

      if (draft.tabId !== undefined) {
        deliver(draft.tabId);
        return;
      }
      // A fast extension page can send its claim before tabs.create resolves.
      draft.created.then((tabId) => { if (!deliver(tabId)) respond(); });
      return true;
    });

    win.addEventListener("pagehide", () => { for (const nonce of pending.keys()) discard(nonce); });
    input.addEventListener("input", () => { status.textContent = ""; });
    button.addEventListener("click", async (event) => {
      if (event.isTrusted !== true || button.disabled) return;
      status.textContent = "";
      const url = input.value.trim();
      const error = url ? checkUrl(url) : null;
      if (error) {
        status.textContent = URL_ERRORS[error];
        input.focus();
        return;
      }

      button.disabled = true;
      let nonce;
      try {
        if (!url) {
          await tabs.create({ url: pageUrl });
          return;
        }
        nonce = win.crypto.randomUUID();
        const draft = { url, expires: Date.now() + TTL_MS, tabId: undefined };
        draft.created = new Promise((resolve) => { draft.resolveTab = resolve; });
        pending.set(nonce, draft);
        draft.timer = win.setTimeout(() => discard(nonce), TTL_MS);
        const tab = await tabs.create({ url: pageUrl + HASH_PREFIX + nonce });
        if (pending.get(nonce) !== draft) return;
        if (!Number.isInteger(tab?.id) || tab.id < 0) { discard(nonce); return; }
        draft.tabId = tab.id;
        draft.resolveTab(tab.id);
      } catch (_) {
        if (nonce) discard(nonce);
        if (input.value.trim() === url) status.textContent = "백그라운드 다운로드 화면을 열지 못했습니다.";
      } finally {
        button.disabled = false;
      }
    });
  }

  async function receiveDraft(win) {
    const runtime = win?.chrome?.runtime;
    const hash = win?.location?.hash;
    if (!runtime || !hash?.startsWith(HASH_PREFIX)) return null;
    const nonce = hash.slice(HASH_PREFIX.length);
    try {
      win.history.replaceState(null, "", runtime.getURL(PAGE));
      if (!NONCE.test(nonce)) return null;
      const reply = await runtime.sendMessage({ type: MESSAGE, nonce });
      return checkUrl(reply?.url) === null ? reply.url : null;
    } catch (_) {
      return null;
    }
  }

  const api = Object.freeze({ mountSource, receiveDraft, checkUrl, URL_ERRORS });
  if (typeof module === "object" && module.exports) {
    module.exports = api;
  } else {
    r.NaruDownloadHandoff = api;
    mountSource({ doc: r.document, win: r, runtime: r.chrome?.runtime, tabs: r.chrome?.tabs });
  }
})(typeof globalThis !== "undefined" ? globalThis : this);
