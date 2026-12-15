(function (root) {
  "use strict";

  const SETTINGS = "context-activity.html";
  const CONVERSATION = "conversation.html";
  const OPEN = "naru:activity-draft-open";
  const PREPARE = "naru:activity-draft-prepare";
  const READ = "naru:activity-draft-read";
  const STAGE = "naru:activity-draft-stage";
  const COMPLETE = "naru:activity-draft-complete";
  const NONCE = /^[a-f0-9]{32}$/;
  const FRAGMENT = "#activity-draft=";
  const TIMEOUT = 15000;
  const validText = (text) => typeof text === "string" && text.length <= 16000 &&
    !!text.trim() && Array.from(text).length <= 8000;
  const validTab = (id) => Number.isInteger(id) && id >= 0;
  const pagePath = (url) => typeof url === "string" ? url.split(/[?#]/, 1)[0] : null;

  async function message(runtime, type, nonce, fields) {
    try { return await runtime.sendMessage({ type, nonce, ...fields }); }
    catch { return null; }
  }

  async function open(chrome, text) {
    const runtime = chrome?.runtime;
    if (!runtime?.onMessage || !validText(text)) return false;
    let nonce;
    try {
      nonce = Array.from(root.crypto.getRandomValues(new Uint8Array(16)), (byte) => byte.toString(16).padStart(2, "0")).join("");
    } catch { return false; }
    function read(request, sender, respond) {
      if (request?.type !== READ || request.nonce !== nonce || sender?.id !== runtime.id || sender.tab ||
          (sender.url && sender.url !== runtime.getURL("background.js"))) return false;
      dispose();
      respond({ text: text.replace(/\r\n?/g, "\n") });
      return false;
    }
    function dispose() {
      runtime.onMessage.removeListener(read);
      root.removeEventListener?.("pagehide", dispose);
    }
    runtime.onMessage.addListener(read);
    root.addEventListener?.("pagehide", dispose, { once: true });
    try { return (await message(runtime, OPEN, nonce))?.ok === true; }
    finally { dispose(); }
  }

  function install(chrome, storeDraft) {
    const { runtime, tabs, windows } = chrome;
    const settings = runtime.getURL(SETTINGS);
    const conversationUrl = (nonce) => runtime.getURL(CONVERSATION) + FRAGMENT + nonce;
    const pending = new Map();

    async function normalTab(id, matches) {
      const tab = await tabs.get(id);
      if (!tab || tab.incognito !== false || !matches(tab.pendingUrl || tab.url)) return null;
      const win = await windows.get(tab.windowId);
      return win?.type === "normal" && win.incognito === false ? tab : null;
    }

    function finish(nonce, ok) {
      const entry = pending.get(nonce);
      if (!entry) return;
      pending.delete(nonce);
      root.clearTimeout(entry.timer);
      if (!ok && entry.staging) void entry.staging.then((draft) => {
        if (draft) return storeDraft({ action: "forget", owner: entry.owner, version: draft.version }, entry.tabId);
      }).catch(() => {});
      entry.respond({ ok });
    }

    runtime.onMessage.addListener((request, sender, respond) => {
      const { type, nonce } = request || {};
      if (![OPEN, PREPARE, STAGE, COMPLETE].includes(type) ||
          typeof nonce !== "string" || !NONCE.test(nonce) ||
          sender?.id !== runtime.id || sender.frameId !== 0 || sender.tab?.incognito !== false || !validTab(sender.tab.id)) return false;
      if (type === OPEN) {
        if (pagePath(sender.url) !== settings || pending.has(nonce)) return false;
        const sourceId = sender.tab.id;
        if ([...pending.values()].some((entry) => entry.sourceId === sourceId)) return false;
        const entry = { sourceId, respond, phase: "opening" };
        pending.set(nonce, entry);
        entry.timer = root.setTimeout(() => finish(nonce, false), TIMEOUT);
        entry.opening = (async () => {
          const source = await normalTab(sourceId, (url) => pagePath(url) === settings);
          if (!source || pending.get(nonce) !== entry) throw new Error("Source closed");
          const tab = await tabs.create({ windowId: source.windowId, url: conversationUrl(nonce), active: true });
          if (!validTab(tab?.id) || tab.incognito !== false || tab.windowId !== source.windowId) throw new Error("Invalid destination");
          entry.tabId = tab.id;
          entry.phase = "opened";
        })();
        entry.opening.catch(() => finish(nonce, false));
        return true;
      }
      const entry = pending.get(nonce);
      if (!entry || sender.url !== conversationUrl(nonce)) return false;
      (async () => {
        await entry.opening;
        if (pending.get(nonce) !== entry || sender.tab.id !== entry.tabId ||
            !(await normalTab(entry.tabId, (url) => url === conversationUrl(nonce))) ||
            pending.get(nonce) !== entry) return { ok: false };
        if (type === PREPARE && entry.phase === "opened") {
          if (!(await normalTab(entry.sourceId, (url) => pagePath(url) === settings)) || entry.phase !== "opened" || pending.get(nonce) !== entry) return { ok: false };
          entry.phase = "prepared";
          entry.documentId = sender.documentId;
          return { ok: true };
        }
        if (entry.documentId !== sender.documentId) return { ok: false };
        if (type === STAGE && entry.phase === "prepared" && typeof request.owner === "string" && request.owner.trim() && request.owner.length <= 128) {
          entry.phase = "staging";
          entry.owner = request.owner;
          entry.staging = (async () => {
            if (!(await normalTab(entry.sourceId, (url) => pagePath(url) === settings)) || pending.get(nonce) !== entry) return null;
            // The source replies on this request's response channel. The request itself only carries the nonce.
            const { text } = (await message(runtime, READ, nonce)) || {};
            if (!validText(text) || pending.get(nonce) !== entry ||
                !(await normalTab(entry.tabId, (url) => url === conversationUrl(nonce))) || pending.get(nonce) !== entry) return null;
            const version = `${nonce}:1`;
            const saved = await storeDraft({ action: "stage", owner: entry.owner, text, version }, entry.tabId);
            return saved?.ok === true ? { text, version } : null;
          })();
          const draft = await entry.staging;
          if (!draft || pending.get(nonce) !== entry) return { ok: false };
          entry.phase = "staged";
          return { ok: true, draft };
        }
        if (type === COMPLETE) {
          const accepted = entry.phase === "staged" && request.accepted === true;
          finish(nonce, accepted);
          return { ok: accepted };
        }
        return { ok: false };
      })().then(respond, () => respond({ ok: false }));
      return true;
    });
    tabs.onRemoved?.addListener((id) => {
      for (const [nonce, entry] of pending) if (entry.sourceId === id || entry.tabId === id) finish(nonce, false);
    });
  }

  function request(win) {
    const hash = String(win.location?.hash || "");
    const nonce = hash.startsWith(FRAGMENT) ? hash.slice(FRAGMENT.length) : "";
    return NONCE.test(nonce) ? nonce : null;
  }

  async function receive(chrome, win, nonce, create, accept) {
    const runtime = chrome?.runtime;
    let accepted = false;
    try {
      if ((await message(runtime, PREPARE, nonce))?.ok === true) {
        const owner = await create();
        if (owner && request(win) === nonce) {
          const result = await message(runtime, STAGE, nonce, { owner });
          if (result?.ok === true && request(win) === nonce) accepted = accept(owner, result.draft) === true;
        }
      }
    } catch { /* the source keeps its preview so the user can retry */ }
    finally {
      accepted = (await message(runtime, COMPLETE, nonce, { accepted }))?.ok === true;
      if (request(win) === nonce) {
        try { win.history.replaceState(null, "", win.location.pathname + (win.location.search || "")); } catch { /* the document closed */ }
      }
    }
    return accepted;
  }

  const api = { open, install, request, receive };
  if (typeof module === "object" && module.exports) module.exports = api;
  else root.NaruActivityDraft = api;
})(globalThis);
