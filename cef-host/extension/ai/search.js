// ---- new tab helpers -----------------------------------------------------------------

/** @typedef {{ kind: "url", url: string } | { kind: "search", text: string } | { kind: "invalid", text: string, message: string }} SearchTarget */
/** @typedef {{ id?: number, windowId?: number, index?: number, url?: string, pendingUrl?: string, incognito?: boolean }} BrowserTab */
/** @typedef {{ windowId?: number, openerTabId?: number, active?: boolean, url?: string, index?: number }} TabOptions */
/**
 * @typedef {Object} BrowserSearchApi
 * @property {{
 *   getCurrent?: () => Promise<BrowserTab | null | undefined>,
 *   create: (options: TabOptions) => Promise<BrowserTab>,
 *   get: (id: number) => Promise<BrowserTab>,
 *   update: (id: number, options: { url: string }) => Promise<unknown>,
 *   remove: (id: number) => Promise<void>
 * }} tabs
 */

// Decides whether text typed into the new tab search box is an address or a query.
const BAD_ADDRESS = "주소가 올바르지 않습니다. 호스트와 포트를 확인해 주세요.";
const IDNA_DOTS = /[。．｡]/g;
const DOMAIN_HOST = /^(?:[\p{L}\p{N}](?:[\p{L}\p{N}-]*[\p{L}\p{N}])?\.)+(?:xn--[a-z0-9-]+|\p{L}{2,})$/iu;
/** @param {string} raw */
function parseHttp(raw) {
  try {
    const u = new URL(raw);
    return (u.protocol === "http:" || u.protocol === "https:") && u.hostname ? u : null;
  } catch (_) { return null; }
}
// Explorer's “Copy as path” and file: URLs stay on the device, including when the
// document cannot be opened. Raw filenames can contain # and %, which are not URL syntax here.
/** @param {string} text @returns {SearchTarget | null} */
function localDocumentTarget(text) {
  const quote = text.startsWith('"') || text.startsWith("'") ? text[0] : "";
  const closed = Boolean(quote && text.endsWith(quote));
  const raw = quote ? text.slice(1, closed ? -1 : undefined).trimStart() : text;
  const drive = /^[a-z]:[\\/]/i.test(raw);
  if (!/^(?:[a-z]:(?!\s)|file:|(?:\.{1,2})?[\\/])/i.test(raw)) return null;
  /** @type {SearchTarget} */
  const invalid = { kind: "invalid", text, message: "로컬 HTML·PDF·웹 보관 파일의 전체 경로를 입력하거나 Ctrl+O로 파일을 선택하세요." };
  if (quote && !closed) return invalid;
  try {
    let path = raw, suffix = "";
    if (!drive) {
      const match = /^file:\/\/(?:localhost)?\/([a-z]:\/[^?#]*)([?#].*)?$/i.exec(raw);
      if (!match || /%2f|%5c/i.test(match[1])) return invalid;
      path = decodeURIComponent(match[1]);
      suffix = match[2] || "";
    }
    const parts = path.slice(3).split(/[\\/]/);
    if (parts.some(s => !s || s === "." || s === ".." || /[:<>"|?*\x00-\x1f]/.test(s))) return invalid;
    if (!/\.(?:html?|mhtml?|pdf)$/i.test(parts[parts.length - 1])) return invalid;
    const url = new URL("file:///" + path.slice(0, 2) + "/" + parts.map(encodeURIComponent).join("/") + suffix);
    return { kind: "url", url: url.href };
  } catch { return invalid; }
}
/** @param {unknown} raw @returns {SearchTarget | null} */
function classifyInput(raw) {
  const text = String(raw).trim();
  if (!text) return null;
  const local = localDocumentTarget(text);
  if (local) return local;
  /** @type {SearchTarget} */
  const search = { kind: "search", text };
  /** @type {SearchTarget} */
  const invalid = { kind: "invalid", text, message: BAD_ADDRESS };
  if (/^https?:\/\//i.test(text)) {
    const u = parseHttp(text);
    return u ? { kind: "url", url: u.href } : invalid;
  }
  if (/\s/.test(text)) return search;
  const m = /^([^/?#]*)([/?#].*)?$/s.exec(text);
  if (!m) return search;
  const authority = m[1].replace(IDNA_DOTS, ".").normalize("NFC");
  const rest = m[2] || "";
  if (authority.includes("@")) return search; // a mail address, not a host
  const hostPart = authority.split(":", 1)[0];
  const ipv6 = authority.startsWith("[") && authority.includes(":");
  const localHost = ipv6 || /^localhost$/i.test(hostPart) || /^(\d{1,3}\.){3}\d{1,3}$/.test(hostPart);
  if (!localHost && !DOMAIN_HOST.test(hostPart)) return search;
  const url = parseHttp(`${localHost ? "http" : "https"}://${authority}${rest}`);
  return url ? { kind: "url", url: url.href } : invalid;
}

/**
 * @param {BrowserSearchApi} chromeApi
 * @param {string} text
 * @param {BrowserTab | number} [sourceTab]
 * @param {boolean} [openBeside]
 * @param {Partial<Pick<import('../types/naru-api.d.ts').HostApi, 'newtabSearch' | 'newtabNavigate'>>} [api]
 * @param {() => boolean} [canNavigate]
 * @returns {Promise<SearchTarget | null>}
 */
async function runSearch(chromeApi, text, sourceTab, openBeside = false, api = typeof naruApi === "undefined" ? undefined : naruApi, canNavigate = () => true) {
  const target = classifyInput(text);
  if (!target || target.kind === "invalid") return target;
  const local = target.kind === "url" && target.url.startsWith("file:");
  if (!canNavigate()) return null;
  if (!local && typeof api?.newtabNavigate === "function") {
    const reply = await api.newtabNavigate({ input: text.trim(), disposition: openBeside ? "beside" : "current" });
    if (reply?.ok !== true) {
      switch (reply?.error) {
        case "invalid_navigation_input": throw new Error("주소 또는 검색어를 확인해 주세요.");
        case "unsupported_navigation_scheme": throw new Error("이 주소를 열 수 없습니다.");
        case "forbidden_surface": throw new Error("현재 탭에서 주소를 열지 못했습니다.");
        case "tab_creation_failed": throw new Error("옆에 열 탭을 만들지 못했습니다.");
        default: throw new Error(reply?.error || "주소를 열지 못했습니다.");
      }
    }
    return target;
  }
  const tab = /** @type {BrowserTab | null | undefined} */ (sourceTab ?? await chromeApi.tabs?.getCurrent?.());
  if (!canNavigate()) return null;
  if (tab?.incognito) throw new Error("현재 탭에서 주소를 열지 못했습니다.");
  const rawSourceId = typeof sourceTab === "number" ? sourceTab : tab?.id;
  if (!Number.isInteger(rawSourceId) || (openBeside && !Number.isInteger(tab?.windowId))) {
    throw new Error("검색을 시작한 탭을 찾지 못했습니다.");
  }
  const sourceId = /** @type {number} */ (rawSourceId);
  let destination = sourceId;
  try {
    if (openBeside) {
      /** @type {TabOptions} */
      const options = { windowId: tab?.windowId, openerTabId: sourceId, active: true,
        url: target.kind === "url" ? target.url : "about:blank" };
      if (typeof tab?.index === "number") options.index = tab.index + 1;
      const created = await chromeApi.tabs.create(options);
      if (target.kind === "url") return target;
      if (!Number.isInteger(created?.id)) throw new Error("검색 결과를 열 탭을 찾지 못했습니다.");
      destination = /** @type {number} */ (created.id);
    }
    let url;
    if (target.kind === "url") {
      url = target.url;
    } else {
      const reply = await api?.newtabSearch?.({ text: target.text });
      if (reply?.ok === false && reply.error) throw new Error(reply.error);
      const resolved = reply?.ok === true && typeof reply.url === "string" ? reply.url : "";
      const resolvedUrl = parseHttp(resolved);
      if (!resolvedUrl || resolvedUrl.username || resolvedUrl.password) {
        throw new Error("검색 주소를 확인하지 못했습니다.");
      }
      url = resolved;
    }
    await chromeApi.tabs.update(destination, { url });
  } catch (error) {
    if (destination !== sourceId) {
      try {
        const tab = await chromeApi.tabs.get(destination);
        if (tab.url === "about:blank" && (!tab.pendingUrl || tab.pendingUrl === "about:blank")) {
          await chromeApi.tabs.remove(destination);
        }
      } catch { /* The new tab may already have been closed. */ }
    }
    if (target.kind === "url" && target.url.startsWith("file:")) {
      return { kind: "invalid", text, message: "이 파일을 열려면 Ctrl+O로 파일을 선택하세요." };
    }
    throw error;
  }
  return target;
}

export { classifyInput, runSearch };
