// Offline bookmark import/export: a user-chosen bookmark file is parsed without the DOM and previewed.
// A confirmation writes the preview into a fresh folder. Export builds Netscape HTML on click.
// A Chromium profile folder may also be picked (read-only directory handle, user click only); its
// "Bookmarks" file is listed as a candidate and read only after the user chooses it and clicks preview.
// No network, no scanning of known directories, no new permission (chrome.bookmarks only).
(function (root) {
  "use strict";

  const r = /** @type {any} */ (root);
  const nodeRequire = typeof require === "function" ? require : null;
  const safariPlist = r.NaruSafariBookmarkPlist || (nodeRequire ? nodeRequire("./safari-bookmark-plist.js") : null);
  const MAX_BYTES = 5 * 1024 * 1024;
  const FILE_TOO_BIG = `파일이 너무 큽니다. ${MAX_BYTES / 1024 / 1024}MB 이하의 파일을 선택하세요.`;
  const MAX_NODES = 5000;      // folders + bookmarks per import
  const MAX_DEPTH = 12;        // folder nesting below the import folder
  const MAX_TITLE = 512;
  const MAX_URL = 8192;
  const MAX_SAMPLES = 8;
  const MAX_PREVIEW_ROWS = 40;
  const MAX_EXPORT_NODES = 50000;
  const SOURCE_PAGE = 50;          // source choices rendered at once; the selection itself spans all pages
  const DEFAULT_ROOT_NAMES = { bookmark_bar: "북마크바", other: "기타 북마크", synced: "모바일 북마크" };
  const LOCK_NAME = "naru-bookmark-import";

  class TransferError extends Error {}
  class DestinationError extends TransferError {}
  const fail = (message) => { throw new TransferError(message); };
  const DEST_GONE = "선택한 가져올 위치를 쓸 수 없습니다. 삭제·이동되었거나 수정할 수 없는 폴더가 되었습니다. 아무것도 만들지 않았으니 위치를 다시 선택하세요.";
  const DEST_NEED = "!"; // select value while the user must pick a destination again

  const REASONS = {
    unsupported: "지원하지 않는 주소(HTTP/HTTPS가 아님)",
    malformed: "주소가 없거나 형식이 올바르지 않은 항목",
    tooDeep: `폴더가 ${MAX_DEPTH}단계보다 깊은 항목`,
    overLimit: `항목이 ${MAX_NODES}개를 넘어 건너뛴 항목`,
    duplicate: "같은 폴더 안의 중복 주소",
  };

  function newStats() {
    return { folders: 0, bookmarks: 0, skipped: { unsupported: 0, malformed: 0, tooDeep: 0, overLimit: 0, duplicate: 0 }, samples: [] };
  }

  function skip(stats, reason, label) {
    stats.skipped[reason] += 1;
    if (stats.samples.length < MAX_SAMPLES) stats.samples.push({ reason, label: clip(label || "", 60) });
  }

  const clip = (text, max) => (text.length > max ? text.slice(0, max - 1) + "…" : text);

  // A safe, credential-free HTTP(S) address, or the reason it was refused.
  function safeUrl(raw) {
    if (typeof raw !== "string" || !raw.trim()) return { reason: "malformed" };
    const text = raw.trim();
    if (text.length > MAX_URL) return { reason: "malformed" };
    let address;
    try { address = new URL(text); } catch { return { reason: "malformed" }; }
    if (address.protocol !== "http:" && address.protocol !== "https:") return { reason: "unsupported" };
    if (address.username || address.password || address.href.length > MAX_URL) return { reason: "unsupported" };
    return { url: address.href };
  }

  const NAMED = { amp: "&", lt: "<", gt: ">", quot: '"', apos: "'", nbsp: " " };
  function decode(text) {
    return text.replace(/&(?:#(\d{1,7})|#[xX]([0-9a-fA-F]{1,6})|([A-Za-z]{2,6}));/g, (whole, dec, hex, name) => {
      if (name) return Object.prototype.hasOwnProperty.call(NAMED, name.toLowerCase()) ? NAMED[name.toLowerCase()] : whole;
      const code = dec ? Number(dec) : parseInt(hex, 16);
      if (!code || code > 0x10ffff || (code >= 0xd800 && code <= 0xdfff)) return whole;
      return String.fromCodePoint(code);
    });
  }

  function titleText(raw) {
    return clip(raw.replace(/[\u0000-\u001f\u007f]+/g, " ").replace(/\s+/g, " ").trim(), MAX_TITLE);
  }

  function finalTitle(title, url) {
    if (title) return title;
    try { return new URL(url).hostname || url; } catch { return url; }
  }

  // Shared builder so all file formats produce the same model:
  // { items: [{type:"folder",title,children} | {type:"bookmark",title,url}] }
  function newBuilder(checkUrl = safeUrl) {
    const stats = newStats();
    const seen = new Map(); // children array -> Set of urls
    let nodes = 0;
    return {
      stats,
      folder(parentList, title) {
        if (nodes >= MAX_NODES) { skip(stats, "overLimit", title); return null; }
        nodes += 1;
        stats.folders += 1;
        const folder = { type: "folder", title: title || "이름 없는 폴더", children: [] };
        parentList.push(folder);
        return folder;
      },
      bookmark(parentList, title, rawUrl) {
        const checked = checkUrl(rawUrl);
        if (!checked.url) { skip(stats, checked.reason, title || rawUrl); return; }
        if (nodes >= MAX_NODES) { skip(stats, "overLimit", title); return; }
        let urls = seen.get(parentList);
        if (!urls) { urls = new Set(); seen.set(parentList, urls); }
        if (urls.has(checked.url)) { skip(stats, "duplicate", title || checked.url); return; }
        urls.add(checked.url);
        nodes += 1;
        stats.bookmarks += 1;
        parentList.push({ type: "bookmark", title: finalTitle(title, checked.url), url: checked.url });
      },
    };
  }

  // ---- Netscape HTML: a bounded tokenizer; the text is never put into a document ----
  const TOKEN = /<!--[\s\S]*?-->|<[!?][^>]*>|<(\/?)([A-Za-z][A-Za-z0-9]*)((?:[^>"']|"[^"]*"|'[^']*')*)>|([^<]+|<)/g;
  const ATTR = /([^\s=\/"'>]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'>]+)))?/g;

  function hrefOf(attrs) {
    ATTR.lastIndex = 0;
    let match;
    while ((match = ATTR.exec(attrs))) {
      if (match[1].toLowerCase() === "href") {
        const value = match[2] ?? match[3] ?? match[4];
        return value === undefined ? null : decode(value);
      }
    }
    return null;
  }

  function parseHtml(text) {
    const build = newBuilder();
    const items = [];
    const stack = [{ target: items, folderDepth: 0, skipping: false }];
    let pending = null;      // a closed <H3> waiting for its <DL>
    let capture = null;      // { kind, href, raw }
    let rawDepth = 0;        // <script>/<style> nesting; their text is ignored
    const top = () => stack[stack.length - 1];

    function flushPending() {
      if (!pending) return;
      const cur = top();
      if (!cur.skipping) build.folder(cur.target, pending);
      pending = null;
    }

    TOKEN.lastIndex = 0;
    let match;
    while ((match = TOKEN.exec(text))) {
      const [, closing, rawName, attrs, plain] = match;
      if (plain !== undefined) {
        if (capture && !rawDepth && capture.raw.length < 4 * MAX_TITLE) capture.raw += plain;
        continue;
      }
      if (!rawName) continue;
      const name = rawName.toLowerCase();
      if (name === "script" || name === "style") {
        rawDepth = closing ? Math.max(0, rawDepth - 1) : rawDepth + 1;
        continue;
      }
      if (rawDepth) continue;
      if (!closing) {
        if (name === "dt" || name === "h3") flushPending();
        if (name === "h3") {
          capture = { kind: "h3", raw: "" };
        } else if (name === "a") {
          flushPending();
          capture = { kind: "a", href: hrefOf(attrs), raw: "" };
        } else if (name === "dl") {
          const cur = top();
          if (pending !== null) {
            const title = pending;
            pending = null;
            if (cur.skipping || cur.folderDepth + 1 > MAX_DEPTH) {
              if (!cur.skipping) skip(build.stats, "tooDeep", title);
              stack.push({ target: cur.target, folderDepth: cur.folderDepth + 1, skipping: true });
            } else {
              const folder = build.folder(cur.target, title);
              stack.push(folder
                ? { target: folder.children, folderDepth: cur.folderDepth + 1, skipping: false }
                : { target: cur.target, folderDepth: cur.folderDepth + 1, skipping: true });
            }
          } else {
            stack.push({ ...cur });
          }
        }
      } else if (name === "h3" && capture && capture.kind === "h3") {
        pending = titleText(decode(capture.raw)) || "이름 없는 폴더";
        capture = null;
      } else if (name === "a" && capture && capture.kind === "a") {
        const cur = top();
        const title = titleText(decode(capture.raw));
        if (cur.skipping) skip(build.stats, "tooDeep", title);
        else if (capture.href === null) skip(build.stats, "malformed", title);
        else build.bookmark(cur.target, title, capture.href);
        capture = null;
      } else if (name === "dl") {
        flushPending();
        if (stack.length > 1) stack.pop();
      }
    }
    flushPending();
    return { items, stats: build.stats };
  }

  // ---- Chromium "Bookmarks" JSON ----
  const READ_FAIL = "북마크 파일을 읽을 수 없습니다. Chrome·Edge·Chromium의 'Bookmarks' 파일이나 Firefox 백업(.json, .jsonlz4)이 맞는지 확인하세요.";
  function parseJson(text) {
    try { return JSON.parse(text); } catch { return fail(READ_FAIL); }
  }

  function parseChromium(text) { return parseChromiumData(parseJson(text)); }

  function parseChromiumData(data) {
    const roots = data && typeof data === "object" ? data.roots : null;
    if (!roots || typeof roots !== "object" || Array.isArray(roots)) {
      fail("Chromium 계열 북마크 파일 형식이 아닙니다. 'roots' 항목이 없습니다.");
    }
    const build = newBuilder();
    const items = [];

    function fill(list, children, depth) {
      if (!Array.isArray(children)) return;
      for (const raw of children) {
        if (!raw || typeof raw !== "object") { skip(build.stats, "malformed", ""); continue; }
        const title = typeof raw.name === "string" ? titleText(raw.name) : "";
        if (raw.type === "folder") {
          if (depth + 1 > MAX_DEPTH) { skip(build.stats, "tooDeep", title); continue; }
          const folder = build.folder(list, title);
          if (folder) fill(folder.children, raw.children, depth + 1);
        } else if (raw.type === "url") {
          build.bookmark(list, title, raw.url);
        } else {
          skip(build.stats, "unsupported", title);
        }
      }
    }

    let found = false;
    for (const key of ["bookmark_bar", "other", "synced"]) {
      const rootNode = roots[key];
      if (!rootNode || typeof rootNode !== "object") continue;
      found = true;
      if (!Array.isArray(rootNode.children) || !rootNode.children.length) continue;
      const name = (typeof rootNode.name === "string" && titleText(rootNode.name)) || DEFAULT_ROOT_NAMES[key];
      const folder = build.folder(items, name);
      if (folder) { folder.platformRoot = true; fill(folder.children, rootNode.children, 1); }
    }
    if (!found) fail("Chromium 계열 북마크 파일 형식이 아닙니다. 북마크바·기타 북마크 항목이 없습니다.");
    return { items, stats: build.stats };
  }

  // ---- Firefox Places JSON backup (plain .json or mozLz4 .jsonlz4) ----
  const MOZ_CONTAINER = "text/x-moz-place-container";
  const MOZ_PLACE = "text/x-moz-place";
  const MOZ_SEPARATOR = "text/x-moz-place-separator";
  const FIREFOX_ROOT_NAMES = {
    bookmarksMenuFolder: "북마크 메뉴",
    toolbarFolder: "북마크 도구 모음",
    unfiledBookmarksFolder: "기타 북마크",
    mobileFolder: "모바일 북마크",
  };

  const isFirefoxData = (data) => !!data && typeof data === "object" && !Array.isArray(data) &&
    (data.root === "placesRoot" || (typeof data.type === "string" && data.type.startsWith(MOZ_PLACE)));

  function parseFirefoxData(data) {
    const build = newBuilder();
    const items = [];

    function fill(list, children, depth) {
      if (!Array.isArray(children)) return;
      for (const raw of children) {
        if (!raw || typeof raw !== "object") { skip(build.stats, "malformed", ""); continue; }
        if (raw.root === "tagsFolder" || raw.type === MOZ_SEPARATOR) continue; // obsolete tags / separators
        const title = typeof raw.title === "string" ? titleText(raw.title) : "";
        if (raw.type === MOZ_CONTAINER) {
          if (depth + 1 > MAX_DEPTH) { skip(build.stats, "tooDeep", title); continue; }
          const folder = build.folder(list, title);
          if (folder) fill(folder.children, raw.children, depth + 1);
        } else if (raw.type === MOZ_PLACE) {
          build.bookmark(list, title, raw.uri);
        } else {
          skip(build.stats, "unsupported", title);
        }
      }
    }

    if (data.type !== undefined && data.type !== MOZ_CONTAINER && data.type !== MOZ_PLACE) {
      fail("Firefox 북마크 백업 형식이 아닙니다.");
    }
    if (data.root === "placesRoot" || data.guid === "root________") {
      // The Places root: each well-known child is one import folder, like Chromium's roots.
      for (const child of Array.isArray(data.children) ? data.children : []) {
        if (!child || typeof child !== "object" || child.type !== MOZ_CONTAINER || child.root === "tagsFolder") continue;
        const known = Object.prototype.hasOwnProperty.call(FIREFOX_ROOT_NAMES, child.root) ? FIREFOX_ROOT_NAMES[child.root] : "";
        if (!Array.isArray(child.children) || (known && !child.children.length)) continue;
        const name = known || (typeof child.title === "string" && titleText(child.title)) || "이름 없는 폴더";
        const folder = build.folder(items, name);
        if (folder) {
          if (known) folder.platformRoot = true;
          fill(folder.children, child.children, 1);
        }
      }
    } else {
      fill(items, [data], 0); // a single exported folder or bookmark
    }
    return { items, stats: build.stats };
  }

  // ---- mozLz4: "mozLz40\0" + uint32le decoded length + one raw LZ4 block ----
  const MOZ_MAGIC = [0x6d, 0x6f, 0x7a, 0x4c, 0x7a, 0x34, 0x30, 0x00];
  const BAD_BLOB = "Firefox 압축 북마크 파일(.jsonlz4)이 손상되었거나 올바르지 않습니다.";

  const hasMozMagic = (bytes) => bytes.length >= MOZ_MAGIC.length && MOZ_MAGIC.every((b, i) => bytes[i] === b);

  function mozLz4Decode(bytes) {
    if (bytes.length < 12) fail(BAD_BLOB);
    const declared = (bytes[8] | (bytes[9] << 8) | (bytes[10] << 16) | (bytes[11] << 24)) >>> 0;
    if (declared > MAX_BYTES) fail(`압축을 풀면 ${MAX_BYTES / 1024 / 1024}MB를 넘는 파일입니다. 더 작은 백업을 선택하세요.`);
    const out = new Uint8Array(declared);
    const end = bytes.length;
    let ip = 12;
    let op = 0;
    const length = (base) => {
      let total = base;
      if (base === 15) {
        let b;
        do {
          if (ip >= end) fail(BAD_BLOB);
          b = bytes[ip++];
          total += b;
        } while (b === 255);
      }
      return total;
    };
    while (ip < end) {
      const token = bytes[ip++];
      const literals = length(token >> 4);
      if (literals > end - ip || literals > declared - op) fail(BAD_BLOB);
      out.set(bytes.subarray(ip, ip + literals), op);
      ip += literals;
      op += literals;
      if (ip === end) break; // the last sequence carries literals only
      if (end - ip < 2) fail(BAD_BLOB);
      const offset = bytes[ip] | (bytes[ip + 1] << 8);
      ip += 2;
      if (offset === 0 || offset > op) fail(BAD_BLOB);
      const match = length(token & 15) + 4;
      if (match > declared - op) fail(BAD_BLOB);
      for (let i = 0; i < match; i += 1) { out[op] = out[op - offset]; op += 1; } // overlap-safe copy
    }
    if (op !== declared) fail(BAD_BLOB);
    try { return new TextDecoder("utf-8", { fatal: true }).decode(out); } catch { return fail(BAD_BLOB); }
  }

  // ---- Safari Bookmarks.plist (XML or bplist00) ----
  const SAFARI_LIST = "WebBookmarkTypeList";
  const SAFARI_LEAF = "WebBookmarkTypeLeaf";
  const SAFARI_ROOT_NAMES = { BookmarksBar: "즐겨찾기", BookmarksMenu: "북마크 메뉴" };

  function parseSafariFile(decodePlist, input) {
    let data;
    try { data = decodePlist(input); } catch { fail(safariPlist.BAD_PLIST); }
    const isDict = (value) => value && typeof value === "object" && !Array.isArray(value);
    const hasVersion = isDict(data) && Object.hasOwn(data, "WebBookmarkFileVersion");
    if (!isDict(data) || (data.WebBookmarkType !== SAFARI_LIST && !(hasVersion && data.WebBookmarkType === undefined)) ||
        (!Array.isArray(data.Children) && !(hasVersion && data.Children === undefined))) {
      fail(safariPlist.BAD_PLIST);
    }
    // Several binary plist references can point to the same long title or address.
    function cached(transform) {
      const values = new Map();
      return (value) => {
        if (!values.has(value)) values.set(value, transform(value));
        return values.get(value);
      };
    }
    const cleanTitle = cached(titleText);
    const build = newBuilder(cached(safeUrl));
    const items = [];
    let visited = 0;

    function fill(list, children, depth) {
      for (const raw of children) {
        // Binary plist references can share subtrees. Also bound the expanded walk.
        if (++visited > MAX_NODES * 10) fail(safariPlist.BAD_PLIST);
        if (!isDict(raw)) { skip(build.stats, "malformed", ""); continue; }
        const title = typeof raw.Title === "string" ? cleanTitle(raw.Title) : "";
        if (raw.WebBookmarkType === SAFARI_LIST) {
          if (depth === 0 && raw.Title === "com.apple.ReadingList") continue;
          if (raw.Children !== undefined && !Array.isArray(raw.Children)) { skip(build.stats, "malformed", title); continue; }
          if (depth + 1 > MAX_DEPTH) { skip(build.stats, "tooDeep", title); continue; }
          const platformName = depth === 0 && typeof raw.Title === "string" && Object.hasOwn(SAFARI_ROOT_NAMES, raw.Title)
            ? SAFARI_ROOT_NAMES[raw.Title] : "";
          if (platformName && !raw.Children?.length) continue;
          const folder = build.folder(list, platformName || title);
          if (folder) {
            if (platformName) folder.platformRoot = true;
            if (raw.Children) fill(folder.children, raw.Children, depth + 1);
          }
        } else if (raw.WebBookmarkType === SAFARI_LEAF) {
          const uriTitle = raw.URIDictionary?.title;
          const url = typeof raw.URLString === "string" ? raw.URLString : "";
          build.bookmark(list, (typeof uriTitle === "string" && cleanTitle(uriTitle)) || title, url);
        } else if (raw.WebBookmarkType !== "WebBookmarkTypeProxy") {
          skip(build.stats, "malformed", title);
        }
      }
    }

    if (data.Children) fill(items, data.Children, 0);
    return { kind: "safari", items, stats: build.stats };
  }

  // Identify the format by its contents so copied files can keep their original name.
  function parseFile(text) {
    if (typeof text !== "string") fail("파일을 읽을 수 없습니다.");
    const body = text.replace(/^﻿/, "");
    if (/^\s*\{/.test(body)) {
      const data = parseJson(body);
      if (data && typeof data === "object" && "roots" in data) return { kind: "chromium", ...parseChromiumData(data) };
      if (isFirefoxData(data)) return { kind: "firefox", ...parseFirefoxData(data) };
      return fail("지원하지 않는 JSON 북마크 형식입니다. Chrome·Edge·Chromium의 'Bookmarks' 파일이나 Firefox 백업을 선택하세요.");
    }
    if (safariPlist.looksLikeXml(body)) {
      if (body.length > MAX_BYTES) fail(FILE_TOO_BIG);
      return parseSafariFile(safariPlist.decodeXml, body);
    }
    if (/<\s*(dl|a)[\s>]/i.test(body)) return { kind: "html", ...parseHtml(body) };
    return fail("지원하지 않는 파일입니다. 북마크 HTML 파일, Chrome·Edge·Chromium의 'Bookmarks' 파일, Firefox 백업(.json, .jsonlz4) 또는 Safari의 Bookmarks.plist를 선택하세요.");
  }

  // Raw file bytes: mozLz4 is decompressed (strict UTF-8) and must hold a Firefox backup.
  function parseBytes(bytes) {
    if (!(bytes instanceof Uint8Array)) fail("파일을 읽을 수 없습니다.");
    if (bytes.length > MAX_BYTES) fail(FILE_TOO_BIG);
    if (safariPlist.hasBinaryHeader(bytes)) return parseSafariFile(safariPlist.decodeBinary, bytes);
    if (hasMozMagic(bytes)) {
      const result = parseFile(mozLz4Decode(bytes));
      if (result.kind !== "firefox") fail("압축 파일에서 Firefox 북마크 백업을 찾지 못했습니다.");
      return result;
    }
    const encoding = bytes[0] === 0xff && bytes[1] === 0xfe ? "utf-16le"
      : bytes[0] === 0xfe && bytes[1] === 0xff ? "utf-16be" : "utf-8";
    const text = new TextDecoder(encoding).decode(bytes);
    if (encoding !== "utf-8" || safariPlist.looksLikeXml(text)) {
      let xml;
      try { xml = new TextDecoder(encoding, { fatal: true }).decode(bytes); } catch { fail(safariPlist.BAD_PLIST); }
      return parseSafariFile(safariPlist.decodeXml, xml);
    }
    return parseFile(text);
  }

  const PROFILE_TOO_BIG = `파일이 너무 큽니다. ${MAX_BYTES / 1024 / 1024}MB 이하의 북마크 파일만 읽습니다.`;

  function parseProfileBytes(bytes, kind) {
    if (bytes.byteLength > MAX_BYTES) fail(PROFILE_TOO_BIG);
    const parsed = parseBytes(bytes);
    if (parsed.kind !== kind) fail(kind === "firefox" ? "Firefox 북마크 백업 형식이 아닙니다."
      : "프로필의 'Bookmarks' 파일이 Chromium 계열 북마크 형식이 아닙니다.");
    return parsed;
  }

  function parseInstalledProfile(reply, kind, label) {
    if (!reply || reply.kind !== kind || reply.label !== label || typeof reply.base64 !== "string" ||
        (kind !== "chromium" && kind !== "firefox")) fail("북마크 위치가 바뀌었습니다. 다시 찾아 주세요.");
    if (reply.base64.length > 4 * Math.ceil(MAX_BYTES / 3)) fail(PROFILE_TOO_BIG);
    let bytes;
    try {
      bytes = typeof /** @type {any} */ (Uint8Array).fromBase64 === "function" ? /** @type {any} */ (Uint8Array).fromBase64(reply.base64)
        : Uint8Array.from(atob(reply.base64), ch => ch.charCodeAt(0));
    } catch { fail("북마크 파일을 읽을 수 없습니다."); }
    return parseProfileBytes(bytes, kind);
  }

  // ---- Profile tree helpers ----
  function barOf(tree) {
    const folders = tree && tree[0] && Array.isArray(tree[0].children) ? tree[0].children : [];
    const bar = folders.find((f) => !f.url && f.folderType === "bookmarks-bar") ||
      folders.find((f) => !f.url && !f.unmodifiable);
    if (!bar || typeof bar.id !== "string") fail("이 프로필의 북마크바를 찾지 못했습니다.");
    return bar;
  }

  // A folder of the current tree that can receive a new subfolder: never the root, a managed
  // (unmodifiable) node, or anything below one. Permanent buckets such as the bar stay eligible.
  function writableFolder(tree, id) {
    const rootChildren = tree?.[0]?.children;
    const pending = Array.isArray(rootChildren) ? rootChildren.slice() : [];
    while (pending.length) {
      const node = pending.pop();
      if (!node || typeof node.url === "string" || node.unmodifiable || !Array.isArray(node.children)) continue;
      if (node.id === id) return node;
      for (const child of node.children) pending.push(child);
    }
    return null;
  }

  function existingUrls(tree) {
    const urls = new Set();
    const pending = Array.isArray(tree) ? tree.slice() : [];
    while (pending.length) {
      const node = pending.pop();
      if (!node) continue;
      if (typeof node.url === "string") {
        const checked = safeUrl(node.url);
        if (checked.url) urls.add(checked.url);
      }
      if (Array.isArray(node.children)) for (const child of node.children) pending.push(child);
    }
    return urls;
  }

  function uniqueName(parent, wanted) {
    const taken = new Set((Array.isArray(parent.children) ? parent.children : []).filter((c) => !c.url).map((c) => c.title));
    if (!taken.has(wanted)) return wanted;
    for (let n = 2; n < 1000; n += 1) {
      const candidate = `${wanted} (${n})`;
      if (!taken.has(candidate)) return candidate;
    }
    return fail("같은 이름의 폴더가 너무 많습니다. 다른 폴더 이름을 입력하세요.");
  }

  function count(items) {
    const out = { folders: 0, bookmarks: 0 };
    const pending = items.slice();
    while (pending.length) {
      const node = pending.pop();
      if (node.type === "folder") { out.folders += 1; pending.push(...node.children); } else out.bookmarks += 1;
    }
    return out;
  }

  // ---- Optional source choice: top-level folders of the parsed tree plus the loose bookmarks at its root ----
  const LOOSE = "loose";
  const sourceKey = (item, index) => (item.type === "folder" ? `f${index}` : LOOSE);

  // A recognized platform root (like Chromium's bookmark bar or Safari Favorites) is a wrapper,
  // not a user folder: its immediate user folders and its own loose links are the choices, labelled with the root.
  const rootChildKey = (index, child) => `r${index}:${child}`;
  const rootLooseKey = (index) => `r${index}:${LOOSE}`;

  // [{key, title, bookmarks}] in document order; all root-level bookmarks form one "loose" entry.
  function sourceEntries(items) {
    const entries = [];
    let loose = 0;
    items.forEach((item, index) => {
      const { children } = item;
      if (item.type === "folder" && item.platformRoot && children.length) {
        let rootLoose = 0;
        children.forEach((child, j) => {
          if (child.type === "folder") {
            entries.push({ key: rootChildKey(index, j), title: `${item.title} / ${child.title}`, bookmarks: count(child.children).bookmarks });
          } else rootLoose += 1;
        });
        if (rootLoose) entries.push({ key: rootLooseKey(index), title: item.title, bookmarks: rootLoose, loose: true });
      } else if (item.type === "folder") {
        entries.push({ key: sourceKey(item, index), title: item.title, bookmarks: count(children).bookmarks });
      } else loose += 1;
    });
    if (loose) entries.push({ key: LOOSE, title: "", bookmarks: loose, loose: true, top: true });
    return entries;
  }

  // Only the chosen entries, order and complete subtrees untouched; the parsed tree is never mutated.
  // A platform root is kept as the wrapper of whatever was chosen inside it, and dropped when nothing was.
  function selectSource(items, keys) {
    const chosen = new Set(keys);
    const out = [];
    items.forEach((item, index) => {
      const { children: sourceChildren } = item;
      if (item.type === "folder" && item.platformRoot && sourceChildren.length) {
        const children = sourceChildren.filter((child, j) =>
          child.type === "folder" ? chosen.has(rootChildKey(index, j)) : chosen.has(rootLooseKey(index)));
        if (children.length) out.push({ ...item, children });
      } else if (chosen.has(sourceKey(item, index))) out.push(item);
    });
    return out;
  }

  // Empty user folders are matched by their full relative title paths within wrappers for this source.
  // Counts distinguish multiple source folders with identical names in the same location.
  function importedEmptyFolders(parent, name, top, writtenEmptyFolders, resumedEmptyFolders) {
    const counts = new Map();
    function collect(children, path, ownWrapper) {
      if (path.length >= MAX_DEPTH) return;
      for (const folder of children) {
        if (folder.url || folder.unmodifiable || !Array.isArray(folder.children)) continue;
        const source = ownWrapper && writtenEmptyFolders?.get(folder.id);
        if (source) resumedEmptyFolders.add(source);
        const next = [...path, folder.title];
        if (folder.children.length) collect(folder.children, next, ownWrapper);
        else if (!source) {
          const key = JSON.stringify(next);
          counts.set(key, (counts.get(key) || 0) + 1);
        }
      }
    }
    for (const folder of parent.children || []) {
      if (folder.url || folder.unmodifiable || !Array.isArray(folder.children)) continue;
      const title = folder.title;
      const ownWrapper = folder === top;
      if (!ownWrapper && title !== name && !(typeof title === "string" && title.startsWith(name) &&
          /^ \((?:[2-9]|[1-9]\d{1,2})\)$/.test(title.slice(name.length)))) continue;
      collect(folder.children, [], ownWrapper);
    }
    return counts;
  }

  // Document order, first wins. Drop folders emptied by filtering and keep user-created empty folders
  // unless this import has already created them. The parsed source tree is never mutated.
  function prune(items, state, parentPath = []) {
    const { urls, seen, tally, folderOrigins, emptyFolders, matchedEmptyFolders, resumedEmptyFolders } = state;
    const kept = [];
    for (const item of items) {
      if (resumedEmptyFolders?.has(item)) continue;
      if (item.type === "bookmark") {
        if (urls.has(item.url)) tally.existing += 1;
        else if (seen?.has(item.url)) tally.repeated += 1;
        else { seen?.add(item.url); kept.push(item); }
      } else {
        const path = emptyFolders ? [...parentPath, item.title] : parentPath;
        const children = prune(item.children, state, path);
        let keepEmpty = !item.children.length;
        if (keepEmpty && emptyFolders) {
          const key = JSON.stringify(path);
          const matches = item.platformRoot ? 0 : (emptyFolders.get(key) || 0);
          if (matches) {
            emptyFolders.set(key, matches - 1);
            matchedEmptyFolders.set(key, (matchedEmptyFolders.get(key) || 0) + 1);
          }
          keepEmpty = !item.platformRoot && !matches;
        }
        if (children.length || keepEmpty) {
          const folder = { ...item, children };
          folderOrigins?.set(folder, item);
          kept.push(folder);
        }
      }
    }
    return kept;
  }

  // Everything that decides what a confirm would write, computed from a fresh tree.
  function plan(tree, parsed, options) {
    const parent = options.parentId ? writableFolder(tree, options.parentId) : barOf(tree);
    if (!parent) throw new DestinationError(DEST_GONE);
    const requested = titleText(String(options.name || "")) || "가져온 북마크";
    const { resume } = options;
    const prior = resume?.top;
    const writtenEmptyFolders = resume?.writtenEmptyFolders;
    const top = prior && parent.children?.find((node) => node.id === prior.id &&
      (writtenEmptyFolders || node.title === prior.title) && !node.url && !node.unmodifiable && Array.isArray(node.children));
    const tally = { existing: 0, repeated: 0 };
    const withinFolder = options.duplicateScope === "destination";
    const source = options.sourceKeys ? selectSource(parsed.items, options.sourceKeys) : parsed.items;
    const folderOrigins = resume && new WeakMap();
    const resumedEmptyFolders = writtenEmptyFolders && new Set();
    const emptyFolders = options.skipImportedEmptyFolders
      ? importedEmptyFolders(parent, requested, top, writtenEmptyFolders, resumedEmptyFolders) : null;
    const matchedEmptyFolders = emptyFolders && new Map();
    if (emptyFolders && options.reservedEmptyFolders) {
      for (const [path, reserved] of options.reservedEmptyFolders) {
        emptyFolders.set(path, Math.max(0, (emptyFolders.get(path) || 0) - reserved));
      }
    }
    const items = options.skipExisting
      ? prune(source, {
        urls: existingUrls(withinFolder ? parent.children || [] : tree),
        seen: withinFolder || options.skipRepeated ? new Set() : null,
        tally, folderOrigins, emptyFolders, matchedEmptyFolders, resumedEmptyFolders,
      })
      : source;
    if (prior && writtenEmptyFolders && !top && items.length) {
      fail("이전에 만든 가져오기 폴더를 확인할 수 없습니다. 북마크를 다시 미리본 뒤 가져오세요.");
    }
    const name = top?.title || (!items.length && options.skipImportedEmptyFolders ? requested : uniqueName(parent, requested));
    return { parentId: parent.id, name, renamed: name !== requested, items, existing: tally.existing, repeated: tally.repeated,
      counts: count(items), top, folderOrigins, matchedEmptyFolders };
  }

  async function applyPlan(bookmarksApi, made, resume) {
    const progress = { folders: 0, bookmarks: 0 };
    let top = made.top;
    if (!top) {
      top = await bookmarksApi.create({ parentId: made.parentId, title: made.name });
      if (typeof top?.id !== "string") fail("가져올 폴더를 만들지 못했습니다.");
      progress.folders += 1;
      if (resume) {
        resume.top = { id: top.id, title: made.name };
        resume.folders = new WeakMap();
      }
    }
    async function write(parent, items) {
      for (const item of items) {
        if (item.type === "folder") {
          const source = made.folderOrigins?.get(item) || item;
          const priorId = resume?.folders.get(source);
          let folder = priorId && parent.children?.find((node) => node.id === priorId && node.title === item.title &&
            !node.url && !node.unmodifiable && Array.isArray(node.children));
          if (!folder) {
            folder = await bookmarksApi.create({ parentId: parent.id, title: item.title });
            if (typeof folder?.id !== "string") fail("가져올 폴더를 만들지 못했습니다.");
            progress.folders += 1;
            resume?.folders.set(source, folder.id);
            if (!item.children.length) resume?.writtenEmptyFolders?.set(folder.id, source);
          }
          await write(folder, item.children);
        } else {
          await bookmarksApi.create({ parentId: parent.id, title: item.title, url: item.url });
          progress.bookmarks += 1;
        }
      }
    }
    try { await write(top, made.items); } catch (cause) {
      const error = /** @type {any} */ (cause instanceof Error ? cause : new TransferError("북마크를 가져오지 못했습니다."));
      error.progress = progress;
      error.partial = true;
      throw error;
    }
    return progress;
  }

  async function withImportLock(locks, operation) {
    if (typeof locks?.request !== "function") return operation();
    return locks.request(LOCK_NAME, { ifAvailable: true }, (lock) => {
      if (!lock) fail("다른 북마크 가져오기가 진행 중입니다. 끝난 뒤 다시 시도해 주세요.");
      return operation();
    });
  }

  // ---- Current-window tabs -> one fresh folder ----
  const TAB_DEST_GONE = "선택한 저장 위치를 쓸 수 없습니다. 삭제·이동되었거나 수정할 수 없는 폴더가 되었습니다. 아무것도 만들지 않았으니 위치를 다시 선택하세요.";

  // Ordinary http(s) tabs of the queried window in tab order. Private and non-web tabs are only counted.
  function collectTabs(tabs) {
    const skipped = { private: 0, other: 0, overLimit: 0 };
    const items = [];
    const list = (Array.isArray(tabs) ? tabs : []).filter((t) => t && typeof t === "object");
    list.sort((a, b) => (Number.isFinite(a.index) && Number.isFinite(b.index) ? a.index - b.index : 0));
    for (const tab of list) {
      if (tab.incognito === true) { skipped.private += 1; continue; }
      const checked = safeUrl(tab.url);
      if (!checked.url) { skipped.other += 1; continue; }
      if (items.length >= MAX_NODES) { skipped.overLimit += 1; continue; }
      items.push({ title: finalTitle(typeof tab.title === "string" ? titleText(tab.title) : "", checked.url), url: checked.url });
    }
    return { items, skipped };
  }

  function planTabs(tree, items, options) {
    const parent = options.parentId ? writableFolder(tree, options.parentId) : barOf(tree);
    if (!parent) throw new DestinationError(TAB_DEST_GONE);
    const requested = titleText(String(options.name || "")) || "이 창의 탭";
    const name = uniqueName(parent, requested);
    return { parentId: parent.id, name, renamed: name !== requested, items };
  }

  // Only creates inside the new folder, in order, by parent id: nothing is deleted, moved or retried, and
  // bookmarks other parties add meanwhile are left alone.
  async function applyTabs(bookmarksApi, made) {
    let top;
    try { top = await bookmarksApi.create({ parentId: made.parentId, title: made.name }); } catch {
      return fail("저장할 폴더를 만들지 못했습니다. 탭은 저장되지 않았습니다. 다시 시도하려면 '이 창의 탭 확인'을 누르세요.");
    }
    if (!top || typeof top.id !== "string") fail("저장할 폴더를 만들지 못했습니다. 탭은 저장되지 않았습니다.");
    const progress = { bookmarks: 0 };
    try {
      for (const item of made.items) {
        await bookmarksApi.create({ parentId: top.id, title: item.title, url: item.url });
        progress.bookmarks += 1;
      }
    } catch (error) {
      const wrapped = /** @type {any} */ (new TransferError("tab save stopped"));
      wrapped.partial = true;
      wrapped.progress = progress;
      throw wrapped;
    }
    return progress;
  }

  // ---- Export: Netscape bookmark HTML ----
  const escapeHtml = (text) => String(text)
    .replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;").replace(/'/g, "&#39;");

  function exportHtml(tree) {
    const stats = { folders: 0, bookmarks: 0, skipped: 0 };
    let budget = MAX_EXPORT_NODES;
    const rootChildren = tree && tree[0] && Array.isArray(tree[0].children) ? tree[0].children : [];

    function render(node, depth, pad) {
      if (budget-- <= 0) { stats.skipped += 1; return ""; }
      if (typeof node.url === "string") {
        const checked = safeUrl(node.url);
        if (!checked.url) { stats.skipped += 1; return ""; }
        stats.bookmarks += 1;
        const title = finalTitle(typeof node.title === "string" ? titleText(node.title) : "", checked.url);
        return `${pad}<DT><A HREF="${escapeHtml(checked.url)}">${escapeHtml(title)}</A>\n`;
      }
      if (!Array.isArray(node.children)) return "";
      if (depth > MAX_DEPTH) { stats.skipped += countAll(node); return ""; }
      const title = (typeof node.title === "string" && titleText(node.title)) || "이름 없는 폴더";
      let inner = "";
      for (const child of node.children) inner += render(child, depth + 1, pad + "    ");
      stats.folders += 1;
      return `${pad}<DT><H3>${escapeHtml(title)}</H3>\n${pad}<DL><p>\n${inner}${pad}</DL><p>\n`;
    }

    function countAll(node) {
      let total = 0;
      const pending = [node];
      while (pending.length) {
        const cur = pending.pop();
        if (typeof cur.url === "string") total += 1;
        else if (Array.isArray(cur.children)) pending.push(...cur.children);
      }
      return total;
    }

    let body = "";
    for (const rootFolder of rootChildren) {
      if (!rootFolder || typeof rootFolder.url === "string") continue;
      const snapshot = stats.folders;
      const bookmarksBefore = stats.bookmarks;
      const out = render(rootFolder, 1, "    ");
      // A root folder with no exportable bookmark (e.g. an unused mobile root) adds only noise.
      if (stats.bookmarks > bookmarksBefore) body += out; else stats.folders = snapshot;
    }
    const html = "<!DOCTYPE NETSCAPE-Bookmark-file-1>\n" +
      "<!-- Netscape bookmark file exported by Naru. -->\n" +
      '<META HTTP-EQUIV="Content-Type" CONTENT="text/html; charset=UTF-8">\n' +
      "<TITLE>Bookmarks</TITLE>\n<H1>Bookmarks</H1>\n<DL><p>\n" + body + "</DL><p>\n";
    return { html, folders: stats.folders, bookmarks: stats.bookmarks, skipped: stats.skipped };
  }

  // One chosen folder: its own title plus nested descendants, nothing from its siblings or parents.
  function exportFolderHtml(subtree) {
    const node = Array.isArray(subtree) ? subtree[0] : subtree;
    if (!node || typeof node !== "object" || typeof node.url === "string" || !Array.isArray(node.children)) {
      fail("선택한 폴더를 찾을 수 없습니다.");
    }
    return exportHtml([{ id: "0", children: [node] }]);
  }

  // Readable full paths ("북마크바 / 연구 / 자료") so equal folder names stay distinguishable.
  function folderChoices(tree, writableOnly) {
    const choices = [];
    const stack = [];
    const top = tree && tree[0] && Array.isArray(tree[0].children) ? tree[0].children : [];
    for (let i = top.length - 1; i >= 0; i -= 1) stack.push({ node: top[i], path: [] });
    while (stack.length) {
      const topItem = stack.pop();
      if (!topItem) continue;
      const { node, path } = topItem;
      if (!node || typeof node.url === "string" || typeof node.id !== "string" || !Array.isArray(node.children)) continue;
      if (writableOnly && node.unmodifiable) continue;
      const here = path.concat((typeof node.title === "string" && titleText(node.title)) || "이름 없는 폴더");
      choices.push({ id: node.id, label: here.join(" / ") });
      for (let i = node.children.length - 1; i >= 0; i -= 1) {
        if (Array.isArray(node.children[i]?.children)) stack.push({ node: node.children[i], path: here });
      }
    }
    return choices;
  }

  const pad2 = (n) => String(n).padStart(2, "0");
  const dateStamp = (date) => `${date.getFullYear()}-${pad2(date.getMonth() + 1)}-${pad2(date.getDate())}`;

  function browserDownload(win, doc, html, filename) {
    const blob = new win.Blob([html], { type: "text/html;charset=utf-8" });
    const href = win.URL.createObjectURL(blob);
    const link = doc.createElement("a");
    link.href = href;
    link.download = filename;
    link.rel = "noopener";
    doc.body.appendChild(link);
    link.click();
    doc.body.removeChild(link);
    win.setTimeout(() => win.URL.revokeObjectURL(href), 30000);
  }

  // ---- Profile-folder discovery: names and kinds only, never file contents ----
  const MAX_SCAN_ENTRIES = 300;   // directory entries inspected in the picked folder
  const MAX_PROFILES = 24;        // candidate profiles listed
  const PROFILE_DIR = /^(?:Default|Profile \d{1,3})$/;
  const BOOKMARKS_NAME = "Bookmarks";
  const isDenied = (error) => !!error && (error.name === "NotAllowedError" || error.name === "SecurityError");

  // The "Bookmarks" file handle of one directory, or null. Looked up by exact name; never opened here.
  async function bookmarksHandle(dir) {
    try {
      const handle = await dir.getFileHandle(BOOKMARKS_NAME);
      return handle && handle.kind === "file" ? handle : null;
    } catch (error) {
      if (error && (error.name === "NotFoundError" || error.name === "TypeMismatchError")) return null;
      throw error;
    }
  }

  // Candidates [{label, handle}] from a user-picked directory: itself (a profile folder) or its
  // Default / "Profile N" children (a user-data folder). One level only, bounded, no other file touched.
  async function findProfiles(dir) {
    if (!dir || dir.kind !== "directory") fail("폴더를 선택하지 못했습니다.");
    const dirName = clip(typeof dir.name === "string" ? dir.name : "", 60) || "선택한 폴더";
    const own = await bookmarksHandle(dir);
    if (own) return [{ label: dirName, handle: own }];
    const ownBackups = await firefoxCandidates(dir, dirName);
    if (ownBackups.length) return ownBackups;
    const names = [];
    const others = [];
    let seen = 0;
    for await (const entry of dir.entries()) {
      seen += 1;
      if (seen > MAX_SCAN_ENTRIES) break;
      const name = entry && entry[0];
      const child = entry && entry[1];
      if (typeof name === "string" && child && child.kind === "directory") {
        if (PROFILE_DIR.test(name)) { if (names.length < MAX_PROFILES) names.push({ name, child }); }
        else if (others.length < MAX_PROFILES) others.push({ name, child });
        if (names.length >= MAX_PROFILES && others.length >= MAX_PROFILES) break;
      }
    }
    names.sort((a, b) => (a.name === "Default" ? -1 : b.name === "Default" ? 1 : a.name.length - b.name.length || (a.name < b.name ? -1 : 1)));
    others.sort((a, b) => (a.name.toLowerCase() < b.name.toLowerCase() ? -1 : a.name.toLowerCase() > b.name.toLowerCase() ? 1 : 0));
    const found = [];
    for (const { name, child } of names) {
      const handle = await bookmarksHandle(child);
      if (handle) found.push({ label: `${dirName} / ${name}`, handle });
    }
    // Firefox Profiles folder: named child profiles, each probed only for its "bookmarkbackups" directory.
    for (const { name, child } of names.concat(others)) {
      for (const cand of await firefoxCandidates(child, clip(name, 60))) found.push(cand);
    }
    return found;
  }

  // ---- Firefox profile: <profile>/bookmarkbackups/bookmarks-YYYY-MM-DD[_count[_hash]].json|.jsonlz4 ----
  const BACKUP_DIR = "bookmarkbackups";
  const MAX_BACKUPS_PER_PROFILE = 5;   // newest dated backups offered per profile
  const BACKUP_FILE = /^bookmarks-(\d{4})-(\d{2})-(\d{2})(?:_(\d{1,9}))?(?:_([A-Za-z0-9+_=-]{1,64}))?\.(?:json|jsonlz4)$/i;

  // Date and bookmark count of a real dated Firefox backup name, or null (latest links, temp files, other names).
  function backupInfo(name) {
    const match = BACKUP_FILE.exec(name);
    if (!match) return null;
    const [year, month, day] = [Number(match[1]), Number(match[2]), Number(match[3])];
    const probe = new Date(Date.UTC(year, month - 1, day));
    if (year < 1990 || probe.getUTCFullYear() !== year || probe.getUTCMonth() !== month - 1 || probe.getUTCDate() !== day) return null;
    return { date: `${match[1]}-${match[2]}-${match[3]}`, count: match[4] === undefined ? -1 : Number(match[4]), name };
  }

  // Candidates [{label, handle, kind:"firefox", when}] newest first for one directory's "bookmarkbackups"; names only.
  async function firefoxCandidates(profileDir, profileName) {
    if (!profileDir || typeof profileDir.getDirectoryHandle !== "function") return [];
    let backups;
    try {
      backups = await profileDir.getDirectoryHandle(BACKUP_DIR);
    } catch (error) {
      if (error && (error.name === "NotFoundError" || error.name === "TypeMismatchError")) return [];
      throw error;
    }
    if (!backups || backups.kind !== "directory") return [];
    const files = [];
    let seen = 0;
    for await (const entry of backups.entries()) {
      seen += 1;
      if (seen > MAX_SCAN_ENTRIES) break;
      const name = entry && entry[0];
      const handle = entry && entry[1];
      const info = typeof name === "string" && handle && handle.kind === "file" ? backupInfo(name) : null;
      if (info) files.push({ ...info, handle });
    }
    files.sort((a, b) => (a.date !== b.date ? (a.date < b.date ? 1 : -1) : a.count !== b.count ? b.count - a.count : a.name < b.name ? 1 : a.name > b.name ? -1 : 0));
    return files.slice(0, MAX_BACKUPS_PER_PROFILE).map((file, index) => ({
      label: `Firefox / ${profileName} / ${file.date}${file.count >= 0 ? ` (항목 ${file.count}개)` : ""}${index === 0 ? (seen > MAX_SCAN_ENTRIES ? " · 확인한 백업 중 최신" : " · 최신") : ""}`,
      when: file.date,
      kind: "firefox",
      handle: file.handle,
    }));
  }

  // ---- Page ----
  function mount(env) {
    const { doc, win, bookmarksApi } = env;
    const now = env.now || (() => new Date());
    const download = env.download || ((html, filename) => browserDownload(win, doc, html, filename));
    const el = (name) => doc.getElementById(`bt-${name}`);
    const file = el("file"), preview = el("preview"), summary = el("summary"), skippedBox = el("skipped"),
      skippedList = el("skipped-list"), rows = el("rows"), nameInput = el("name"), skipExisting = el("skip-existing"), duplicateScope = el("duplicate-scope"),
      confirm = el("confirm"), cancel = el("cancel"), exportButton = el("export"), status = el("status"),
      notice = el("notice"), dest = el("dest");
    const installedFind = el("installed-find");
    const installedApi = env.installedApi || win.naruApi;
    const pfind = el("profile-find"), plist = el("profile-list"), ppreview = el("profile-preview");
    let candidates = [];         // in-memory only; dropped on pagehide, never persisted
    let candGen = 0;             // bumps when the list is replaced or dropped
    let findSeq = 0;             // bumps per picker use so a late scan is dropped
    let finding = false;
    let parsed = null;
    let previewSeq = 0;          // bumps on reset/new file so a late tree is dropped
    let previewTree = null;
    let canConfirm = false;
    let busy = false;
    const scope = el("export-scope"), folderSelect = el("export-folder");
    const MISSING_FOLDER = "선택한 폴더를 찾을 수 없습니다. 삭제되었거나 이동되었을 수 있습니다. 목록을 다시 불러왔으니 폴더를 다시 선택하세요.";
    const folderTabs = el("folder-tabs"), windowPanel = el("window-panel"), windowList = el("window-list");
    const windowOpen = el("window-open"), windowMore = el("window-more");
    let windowPlan = null, windowRevision = 0;
    let folderSeq = 0;           // bumps on every scope change so a late folder list is dropped
    let loadingFolders = false;
    const folderMode = () => !!scope && scope.value === "folder";
    const selectedFolderId = () => (folderSelect && typeof folderSelect.value === "string" ? folderSelect.value : "");

    // Optional source-folder choice. Everything here belongs to the current `parsed` and is rebuilt per preview.
    const pickSource = el("pick-source"), sourceBox = el("source-box"), sourceList = el("source-list"),
      sourceCount = el("source-count"), sourceAll = el("source-all"), sourceNone = el("source-none"),
      sourcePrev = el("source-prev"), sourceNext = el("source-next"), sourcePage = el("source-page");
    let sourceItems = [];        // entries of the current preview
    let pickOn = false;
    let kept = new Set();        // keys over ALL entries, not just the rendered page
    let sourceStart = 0;         // index of the first rendered entry

    const destNeeded = () => !!dest && dest.value === DEST_NEED;
    const options = () => ({
      name: nameInput.value, skipExisting: skipExisting.checked, duplicateScope: duplicateScope.value, parentId: destParent(),
      sourceKeys: pickOn ? Array.from(kept) : undefined,
    });
    const scopeLabel = () => duplicateScope.value === "destination" ? "선택한 폴더와 하위 폴더" : "프로필";
    const destParent = () => (dest && dest.value && dest.value !== DEST_NEED ? dest.value : undefined);
    const destLabel = () => {
      const picked = dest && destParent() ? Array.from(dest.children).find((o) => o.value === dest.value) : null;
      return picked ? picked.textContent : "";
    };

    // Reuse the profile tree already read for the preview or confirmation.
    function fillDest(tree, mustPick, target = dest) {
      if (!target) return;
      clear(target);
      let barId = "";
      try { barId = barOf(tree).id; } catch { barId = ""; }
      if (mustPick) add(target, "option", "위치를 다시 선택하세요").value = DEST_NEED;
      add(target, "option", "북마크바 (기본)").value = "";
      for (const choice of folderChoices(tree, true)) {
        if (choice.id === barId) continue;
        add(target, "option", choice.label).value = choice.id;
      }
      target.value = mustPick ? DEST_NEED : "";
    }

    function showStatus(message, isError) {
      status.textContent = message;
      if (isError) { status.setAttribute("data-error", ""); status.setAttribute("role", "alert"); } else {
        status.removeAttribute("data-error");
        status.setAttribute("role", "status");
      }
    }

    function clear(node) { while (node.children.length) node.removeChild(node.children[0]); }
    function add(parent, tag, text) {
      const node = doc.createElement(tag);
      node.textContent = text;
      parent.appendChild(node);
      return node;
    }

    function render() {
      renderTabControls();
      preview.hidden = !parsed;
      confirm.disabled = busy || !parsed || !canConfirm || destNeeded();
      if (dest) dest.disabled = busy || !parsed || dest.children.length < 2;
      cancel.disabled = busy || !parsed;
      if (pickSource) pickSource.disabled = busy || !parsed;
      if (sourceAll) sourceAll.disabled = busy || !pickOn;
      if (sourceNone) sourceNone.disabled = busy || !pickOn;
      if (sourcePrev) sourcePrev.disabled = busy || !pickOn || sourceStart <= 0;
      if (sourceNext) sourceNext.disabled = busy || !pickOn || sourceStart + SOURCE_PAGE >= sourceItems.length;
      if (sourceList) for (const li of sourceList.children) for (const box of li.children[0]?.children || []) if (box.tagName === "INPUT") box.disabled = busy;
      file.disabled = busy;
      exportButton.disabled = busy;
      if (pfind) pfind.disabled = busy || finding;
      if (installedFind) installedFind.disabled = busy || finding || typeof installedApi !== "function";
      if (plist) plist.disabled = busy || finding || candidates.length === 0;
      if (ppreview) ppreview.disabled = busy || finding || !plist || !plist.value;
      if (!scope || !folderSelect) return;
      const ready = folderMode() && !loadingFolders && !!selectedFolderId();
      scope.disabled = busy;
      folderSelect.disabled = busy || !folderMode() || loadingFolders || folderSelect.children.length < 2;
      exportButton.disabled = busy || (folderMode() && !ready);
      if (folderTabs) {
        folderTabs.disabled = busy || !ready || !env.windowsApi?.create || !env.windowsApi?.getCurrent;
        windowPanel.disabled = busy;
        windowOpen.disabled = busy || !windowPlan?.selected.size;
      }
      folderSelect.setAttribute("aria-label", "사용할 폴더");
      scope.setAttribute("aria-label", "북마크 범위");
    }

    function renderPreview(tree) {
      const { stats } = parsed;
      const sourceName = {
        chromium: "Chromium 계열 북마크 파일",
        firefox: "Firefox 북마크 백업 파일",
        safari: "Safari 북마크 파일",
        html: "북마크 HTML 파일",
      }[parsed.kind];
      const source = sourceName + (parsed.origin ? ` [${parsed.origin}]` : "");
      if (destNeeded()) {
        canConfirm = false;
        summary.textContent = "가져올 위치를 다시 선택하세요.";
        notice.textContent = "";
        clear(rows);
        clear(skippedList);
        skippedBox.hidden = true;
        render();
        return;
      }
      const made = plan(tree, parsed, options());
      canConfirm = made.items.length > 0;
      const where = destLabel();
      const nothingPicked = pickOn && kept.size === 0;
      const partial = pickOn && kept.size < sourceItems.length;
      summary.textContent = nothingPicked
        ? `${source}에서 가져올 폴더를 하나도 선택하지 않았습니다. 폴더를 선택하세요.`
        : !canConfirm
        ? (made.existing + made.repeated
          ? `${source}에서 가져올 새 북마크가 없습니다. 중복된 주소 ${made.existing + made.repeated}개를 제외했습니다.`
          : `${source}에서 가져올 수 있는 북마크가 없습니다.`)
        : where
          ? `${source}: 폴더 ${made.counts.folders}개, 북마크 ${made.counts.bookmarks}개를 "${where}" 안의 새 폴더 "${made.name}"에 가져옵니다.`
          : `${source}: 폴더 ${made.counts.folders}개, 북마크 ${made.counts.bookmarks}개를 새 폴더 "${made.name}"에 가져옵니다.`;
      notice.textContent = [
        partial && !nothingPicked ? `원본 항목 ${sourceItems.length}개 중 ${kept.size}개만 가져옵니다. 아래 '가져오지 않는 항목'은 파일 전체 기준입니다.` : "",
        made.renamed ? `같은 이름의 폴더가 이미 있어 "${made.name}"(으)로 만듭니다. 기존 폴더는 건드리지 않습니다.` : "",
        made.existing ? `${scopeLabel()}에 이미 있는 주소 ${made.existing}개는 건너뜁니다.` : "",
        made.repeated ? `이번 파일에서 반복된 주소 ${made.repeated}개는 처음 하나만 가져옵니다.` : "",
        !skipExisting.checked ? "다른 폴더에 이미 있는 주소도 가져옵니다." : "",
      ].filter(Boolean).join(" ");
      clear(rows);
      let shown = 0;
      (function list(items, depth) {
        for (const item of items) {
          if (item.type !== "folder") continue;
          if (shown >= MAX_PREVIEW_ROWS) return;
          shown += 1;
          const c = count(item.children);
          const row = add(rows, "li", `${"· ".repeat(depth)}${item.title} (북마크 ${c.bookmarks}개)`);
          row.setAttribute("data-depth", String(depth));
          list(item.children, depth + 1);
        }
      })(made.items, 0);
      if (shown >= MAX_PREVIEW_ROWS) add(rows, "li", `…폴더 목록은 처음 ${MAX_PREVIEW_ROWS}개만 표시합니다.`);

      clear(skippedList);
      const total = Object.values(stats.skipped).reduce((a, b) => a + b, 0);
      skippedBox.hidden = total === 0;
      for (const key of Object.keys(REASONS)) {
        if (stats.skipped[key]) add(skippedList, "li", `${REASONS[key]}: ${stats.skipped[key]}개`);
      }
      for (const sample of stats.samples) add(skippedList, "li", `예) ${REASONS[sample.reason]} — ${sample.label || "(이름 없음)"}`);
      render();
    }

    function updatePreviewOptions() {
      if (!parsed || !previewTree || busy) return;
      renderPreview(previewTree);
      showStatus("");
    }

    async function guarded(pending, operation) {
      if (busy) return;
      busy = true;
      showStatus(pending);
      render();
      try { await operation(); } catch (error) {
        showStatus(error instanceof TransferError ? error.message : "작업을 완료하지 못했습니다. 북마크는 바뀌지 않았거나 일부만 바뀌었을 수 있습니다.", true);
      } finally {
        busy = false;
        render();
      }
    }

    // A fresh preview starts with every source folder imported: no choice, nothing carried over.
    function resetSources() {
      sourceItems = parsed ? sourceEntries(parsed.items) : [];
      pickOn = false;
      kept = new Set();
      if (pickSource) pickSource.checked = false;
      if (sourceBox) sourceBox.hidden = true;
      if (sourceList) clear(sourceList);
      if (sourceCount) sourceCount.textContent = "";
      if (sourcePage) sourcePage.textContent = "";
      sourceStart = 0;
    }

    function updateSourceCount() {
      if (sourceCount) sourceCount.textContent = `${sourceItems.length}개 중 ${kept.size}개 선택`;
      if (sourcePage) {
        const last = Math.min(sourceStart + SOURCE_PAGE, sourceItems.length);
        sourcePage.textContent = sourceItems.length > SOURCE_PAGE ? `${sourceItems.length}개 중 ${sourceStart + 1}–${last}번째 표시` : "";
      }
    }

    // Only one bounded page of checkboxes exists at a time; `kept` carries the choice across pages.
    function renderSources() {
      if (!sourceList) return;
      clear(sourceList);
      sourceStart = Math.max(0, Math.min(sourceStart, Math.floor(Math.max(0, sourceItems.length - 1) / SOURCE_PAGE) * SOURCE_PAGE));
      sourceItems.slice(sourceStart, sourceStart + SOURCE_PAGE).forEach((entry) => {
        const li = doc.createElement("li");
        const label = doc.createElement("label");
        label.className = "bt-check";
        const box = doc.createElement("input");
        box.type = "checkbox";
        box.setAttribute("type", "checkbox");
        box.checked = kept.has(entry.key);
        box.addEventListener("change", () => {
          if (busy || !pickOn) return;
          if (box.checked) kept.add(entry.key); else kept.delete(entry.key);
          updateSourceCount();
          updatePreviewOptions();
        });
        label.appendChild(box);
        label.appendChild(doc.createTextNode(entry.loose
          ? `${entry.title ? `${entry.title} / ` : ""}폴더에 들어 있지 않은 북마크 (${entry.bookmarks}개)`
          : `${entry.title} (북마크 ${entry.bookmarks}개)`));
        li.appendChild(label);
        sourceList.appendChild(li);
      });
      updateSourceCount();
    }

    function setAllSources(on) {
      if (busy || !pickOn) return;
      kept = on ? new Set(sourceItems.map((entry) => entry.key)) : new Set();
      renderSources();
      updatePreviewOptions();
      render();
    }

    if (pickSource) pickSource.addEventListener("change", () => {
      if (busy || !parsed) { pickSource.checked = pickOn; return; }
      pickOn = !!pickSource.checked;
      sourceStart = 0;
      kept = new Set(sourceItems.map((entry) => entry.key));
      if (sourceBox) sourceBox.hidden = !pickOn;
      renderSources();
      updatePreviewOptions();
      render();
    });
    if (sourceAll) sourceAll.addEventListener("click", () => setAllSources(true));
    if (sourceNone) sourceNone.addEventListener("click", () => setAllSources(false));
    const turnSourcePage = (delta) => {
      if (busy || !pickOn) return;
      sourceStart += delta * SOURCE_PAGE;
      renderSources();
      render();
    };
    if (sourcePrev) sourcePrev.addEventListener("click", () => turnSourcePage(-1));
    if (sourceNext) sourceNext.addEventListener("click", () => turnSourcePage(1));

    function reset() {
      previewSeq += 1;
      if (dest) clear(dest);
      parsed = null;
      resetSources();
      previewTree = null;
      canConfirm = false;
      file.value = "";
      clear(rows);
      clear(skippedList);
      render();
    }

    file.addEventListener("change", () => guarded("파일을 읽는 중입니다.", async () => {
      const chosen = file.files && file.files[0];
      if (!chosen) { reset(); showStatus(""); return; }
      previewSeq += 1;
      const seq = previewSeq;
      if (dest) clear(dest);
      parsed = null;
      resetSources();
      previewTree = null;
      canConfirm = false;
      if (chosen.size > MAX_BYTES) fail(FILE_TOO_BIG);
      let result;
      if (typeof chosen.arrayBuffer === "function") {
        let buffer;
        try { buffer = await chosen.arrayBuffer(); } catch { fail("파일을 읽을 수 없습니다."); }
        if (buffer.byteLength > MAX_BYTES) fail(FILE_TOO_BIG);
        result = parseBytes(new Uint8Array(buffer));
      } else {
        let text;
        try { text = await chosen.text(); } catch { fail("파일을 읽을 수 없습니다."); }
        if (text.length > MAX_BYTES) fail(FILE_TOO_BIG);
        result = parseFile(text);
      }
      if (seq !== previewSeq) return;
      const fresh = await bookmarksApi.getTree();
      if (seq !== previewSeq) return;
      commitPreview(result, fresh);
    }));

    function commitPreview(result, fresh) {
      parsed = result;
      resetSources();
      nameInput.value = `가져온 북마크 (${dateStamp(now())})`;
      previewTree = fresh;
      fillDest(previewTree, false);
      renderPreview(previewTree);
      showStatus(!canConfirm
        ? "가져올 수 있는 북마크가 없습니다. 아무것도 바뀌지 않았습니다."
        : "미리보기를 확인한 뒤 '가져오기'를 누르세요. 확인 전에는 북마크가 바뀌지 않습니다.");
    }

    // ---- Profile folder: a read-only directory pick lists candidates; only a chosen Bookmarks file is read ----
    function setCandidates(list) {
      candidates = list;
      candGen += 1;
      clear(plist);
      const placeholder = add(plist, "option", list.length ? "프로필을 선택하세요" : "찾은 프로필이 없습니다");
      placeholder.value = "";
      list.forEach((item, index) => { add(plist, "option", item.label).value = String(index); });
      plist.value = "";
    }

    async function scanPicked(pending, seq) {
      try {
        const dirHandle = await pending;
        if (seq !== findSeq) return;
        const found = await findProfiles(dirHandle);
        if (seq !== findSeq) return;
        setCandidates(found);
        showStatus(found.length
          ? `북마크가 있는 프로필·백업 ${found.length}개를 찾았습니다. 하나를 선택하고 '선택한 프로필 미리보기'를 누르세요. Firefox는 날짜별 백업이 따로 표시되며 선택한 것만 읽습니다. 그전에는 어떤 파일도 읽지 않았습니다.`
          : "선택한 폴더에서 'Bookmarks' 파일이 있는 프로필(Default, Profile 1 …)이나 Firefox의 bookmarkbackups 폴더 속 날짜별 백업을 찾지 못했습니다.");
      } catch (error) {
        if (seq !== findSeq) return;
        if (error && error.name === "AbortError") showStatus("폴더 선택을 취소했습니다. 기존 미리보기는 그대로입니다.");
        else if (isDenied(error)) showStatus("이 폴더는 브라우저나 운영체제가 읽기를 허용하지 않습니다. 다른 폴더를 선택하거나 파일로 가져오세요.", true);
        else showStatus(error instanceof TransferError ? error.message : "폴더를 확인하지 못했습니다. Bookmarks 파일을 직접 선택할 수 있습니다.", true);
      } finally {
        if (seq === findSeq) { finding = false; render(); }
      }
    }

    async function installedRequest(body) {
      const reply = await installedApi("POST", "/v1/bookmark-sources", body);
      if (reply.status !== 200 || !reply.json || reply.json.ok === false)
        fail(reply.json?.error || "설치된 브라우저의 북마크를 읽지 못했습니다.");
      return reply.json;
    }
    if (installedFind) installedFind.addEventListener("click", async () => {
      if (busy || finding || typeof installedApi !== "function") return;
      const seq = ++findSeq;
      reset();
      setCandidates([]);
      finding = true;
      render();
      showStatus("이 PC에서 Chrome(Beta·Dev·Canary 포함)·Edge·Chromium·Firefox 북마크를 찾는 중입니다.");
      try {
        const data = await installedRequest({op:"list"});
        if (seq !== findSeq) return;
        if (!Array.isArray(data.sources)) fail("북마크 위치 목록을 읽지 못했습니다.");
        const found = data.sources.filter(s => typeof s.id === "string" && typeof s.label === "string"
          && (s.kind === "chromium" || s.kind === "firefox"))
          .map(s => ({installedId:s.id, label:s.label, kind:s.kind}));
        setCandidates(found);
        let note = found.length ? "북마크 위치 " + found.length + "개를 찾았습니다. 선택한 위치의 파일만 미리 읽습니다."
          : "기본 설치 위치에서 북마크를 찾지 못했습니다. 프로필 폴더나 파일을 직접 선택할 수 있습니다.";
        if (data.truncated) note += " 탐색 한도에 닿았습니다. 다른 위치는 폴더에서 찾으세요.";
        showStatus(note);
      } catch (error) {
        if (seq === findSeq) showStatus(error instanceof TransferError ? error.message : "북마크 위치를 찾지 못했습니다.", true);
      } finally {
        if (seq === findSeq) { finding = false; render(); }
      }
    });

    if (pfind && plist && ppreview) {
      pfind.addEventListener("click", () => {
        if (busy || finding) return undefined;
        const picker = typeof env.showDirectoryPicker === "function" ? env.showDirectoryPicker
          : typeof win.showDirectoryPicker === "function" ? (options) => win.showDirectoryPicker(options) : null;
        if (!picker) {
          showStatus("이 환경에서는 폴더 선택을 지원하지 않습니다. 위의 파일 선택을 사용하세요.", true);
          return undefined;
        }
        findSeq += 1;
        const seq = findSeq;
        finding = true;
        showStatus("폴더 선택 창을 여는 중입니다.");
        render();
        let pending;
        try { pending = Promise.resolve(picker({ mode: "read" })); } catch (error) { pending = Promise.reject(error); }
        return scanPicked(pending, seq);
      });
      plist.addEventListener("change", () => { if (!busy && !finding) render(); });
      ppreview.addEventListener("click", () => guarded("선택한 프로필의 북마크 파일을 읽는 중입니다.", async () => {
        if (finding) return;
        const index = plist.value === "" ? -1 : Number(plist.value);
        const cand = candidates[index];
        if (!cand) fail("먼저 프로필을 선택하세요.");
        const gen = candGen;
        const seq = previewSeq;
        const stale = () => seq !== previewSeq || gen !== candGen || candidates[index] !== cand;
        const firefox = cand.kind === "firefox";
        // A failed Firefox backup is reported with its date and never replaced by another one silently.
        const bad = (message) => fail(firefox
          ? `${cand.label} 백업을 가져오지 못했습니다. ${message} 아무것도 가져오지 않았습니다. 목록에서 다른 날짜의 백업을 직접 선택하세요.`
          : message);
        let result;
        const data = cand.installedId ? await installedRequest({op:"read", id:cand.installedId}) : null;
        if (stale()) return;
        try {
          if (cand.installedId) {
            result = parseInstalledProfile(data, cand.kind, cand.label);
          } else {
            let chosen;
            try { chosen = await cand.handle.getFile(); } catch { fail("프로필의 북마크 파일을 열 수 없습니다. 권한이 없거나 파일이 사라졌을 수 있습니다."); }
            if (!chosen || chosen.size > MAX_BYTES) fail(PROFILE_TOO_BIG);
            let buffer;
            try { buffer = await chosen.arrayBuffer(); } catch { fail("프로필의 북마크 파일을 읽을 수 없습니다."); }
            result = parseProfileBytes(new Uint8Array(buffer), cand.kind || "chromium");
          }
        } catch (error) {
          if (error instanceof TransferError) bad(error.message);
          throw error;
        }
        if (stale()) return;
        const fresh = await bookmarksApi.getTree();
        if (stale()) return;
        previewSeq += 1;
        file.value = "";
        commitPreview(firefox || cand.installedId ? { ...result, origin: cand.label } : result, fresh);
      }));
    }

    // Local edits reuse the preview. Confirmation still reads the latest native tree.
    nameInput.addEventListener("input", updatePreviewOptions);
    skipExisting.addEventListener("change", () => {
      duplicateScope.disabled = !skipExisting.checked;
      updatePreviewOptions();
    });
    duplicateScope.addEventListener("change", updatePreviewOptions);
    if (dest) dest.addEventListener("change", updatePreviewOptions);

    cancel.addEventListener("click", () => {
      if (busy) return;
      reset();
      showStatus("가져오기를 취소했습니다. 북마크는 바뀌지 않았습니다.");
    });

    async function confirmImport() {
      const current = parsed;
      if (!current) return;
      // Consume the parsed file first so a second click can never import it again.
      parsed = null;
      const seq = previewSeq;
      let made;
      try {
        const latest = await bookmarksApi.getTree();
        if (seq !== previewSeq) return; // the page was left meanwhile: write nothing
        try {
          made = plan(latest, current, options());
        } catch (error) {
          if (error instanceof DestinationError) {
            // Refresh the choices; never fall back to the bar. The user must pick again.
            parsed = current;
            previewTree = latest;
            fillDest(latest, true);
            renderPreview(latest);
          }
          throw error;
        }
        if (made.counts.folders + made.counts.bookmarks === 0) {
          fail(pickOn && kept.size === 0 ? "가져올 폴더를 선택하지 않았습니다. 아무것도 바뀌지 않았습니다."
            : made.existing + made.repeated
            ? "중복 주소를 제외하면 가져올 새 북마크가 없습니다."
            : "가져올 새 북마크가 없습니다. 아무것도 바뀌지 않았습니다.");
        }
        const done = await applyPlan(bookmarksApi, made);
        file.value = "";
        showStatus(`"${made.name}" 폴더에 폴더 ${done.folders - 1}개와 북마크 ${done.bookmarks}개를 가져왔습니다.` +
          (destLabel() ? ` 위치: "${destLabel()}".` : "") +
          (made.existing ? ` ${scopeLabel()}에 이미 있던 주소 ${made.existing}개는 건너뛰었습니다.` : "") +
          (made.repeated ? ` 파일 안에서 반복된 주소 ${made.repeated}개는 처음 하나만 가져왔습니다.` : ""));
      } catch (error) {
        if (error && error.partial) {
          file.value = "";
          showStatus(`가져오기가 중간에 멈췄습니다. 폴더 ${error.progress.folders}개와 북마크 ${error.progress.bookmarks}개가 "${made?.name || ""}" 폴더에 만들어졌고, 지우지 않고 그대로 두었습니다. ` +
            "다시 시도하려면 같은 파일을 다시 선택하세요. 이미 가져온 주소는 건너뛰기 옵션으로 중복을 피할 수 있습니다.", true);
          return;
        }
        parsed = current;
        throw error;
      }
    }
    confirm.addEventListener("click", () => !parsed ? undefined : guarded("북마크를 가져오는 중입니다.", () =>
      withImportLock(env.locks, confirmImport)));

    // ---- Single-folder export scope (optional controls; folder list is read only when chosen) ----
    function setFolderOptions(choices) {
      dropWindowPlan();
      clear(folderSelect);
      const placeholder = add(folderSelect, "option", choices.length ? "폴더를 선택하세요" : "선택할 폴더가 없습니다");
      placeholder.value = "";
      for (const choice of choices) add(folderSelect, "option", choice.label).value = choice.id;
      folderSelect.value = "";
    }

    async function loadFolders() {
      const seq = ++folderSeq;
      loadingFolders = true;
      setFolderOptions([]);
      showStatus("폴더 목록을 불러오는 중입니다.");
      render();
      let choices;
      try { choices = folderChoices(await bookmarksApi.getTree()); } catch {
        if (seq !== folderSeq) return;
        loadingFolders = false;
        showStatus("폴더 목록을 불러오지 못했습니다. 범위를 다시 선택해 보세요.", true);
        render();
        return;
      }
      if (seq !== folderSeq) return; // the scope changed or the page was reopened meanwhile
      loadingFolders = false;
      setFolderOptions(choices);
      showStatus(choices.length ? "사용할 폴더를 선택하세요." : "선택할 폴더가 없습니다.");
      render();
    }

    function resetScope() {
      folderSeq += 1;
      loadingFolders = false;
      scope.value = "all";
      clear(folderSelect);
    }

    if (scope && folderSelect) {
      scope.addEventListener("change", () => {
        if (busy) return;
        dropWindowPlan();
        if (folderMode()) return loadFolders();
        folderSeq += 1;
        loadingFolders = false;
        clear(folderSelect);
        showStatus("");
        render();
      });
      folderSelect.addEventListener("change", () => { if (!busy) { dropWindowPlan(); showStatus(""); render(); } });
    }

    async function folderSubtree(id) {
      let found = null;
      if (typeof bookmarksApi.getSubTree === "function") {
        try { found = await bookmarksApi.getSubTree(id); } catch { found = null; }
      } else {
        const pending = (await bookmarksApi.getTree()).slice();
        while (pending.length && !found) {
          const node = pending.pop();
          if (node && node.id === id) found = [node];
          else if (Array.isArray(node?.children)) {
            for (const child of node.children) {
              if (Array.isArray(child?.children)) pending.push(child);
            }
          }
        }
      }
      return found;
    }

    function dropWindowPlan() {
      windowRevision++;
      windowPlan = null;
      if (windowPanel) { windowPanel.hidden = true; clear(windowList); }
    }

    async function readWindowItems(id) {
      const folder = (await folderSubtree(id))?.[0];
      if (folder?.id !== id || !Array.isArray(folder.children)) return null;
      const items = [];
      for (const node of folder.children) {
        if (!node || typeof node.id !== "string" || typeof node.url !== "string") continue;
        const { url } = safeUrl(node.url);
        if (url) items.push({ id: node.id, url, title: titleText(typeof node.title === "string" ? node.title : "") || url });
      }
      return items;
    }

    function updateWindowCount() {
      const count = windowPlan.selected.size;
      windowOpen.textContent = "탭 " + count + "개를 새 창에서 열기";
      windowOpen.disabled = busy || !count;
    }

    function showWindowItems(plan, end) {
      for (const item of plan.items.slice(plan.shown, end)) {
        const row = add(windowList, "li", "");
        const label = add(row, "label", "");
        label.className = "bt-check";
        const box = add(label, "input", "");
        box.type = "checkbox"; box.value = item.id; box.checked = plan.selected.has(item.id);
        add(label, "span", item.title === item.url ? item.url : item.title + " · " + item.url);
        box.addEventListener("change", () => {
          if (windowPlan !== plan || busy) return;
          if (box.checked) plan.selected.add(item.id); else plan.selected.delete(item.id);
          updateWindowCount();
        });
      }
      plan.shown = Math.min(end, plan.items.length);
      windowMore.hidden = plan.shown >= plan.items.length;
      updateWindowCount();
    }

    function presentWindowPlan(id, items, selected) {
      windowPlan = {id, items, selected, shown: 0};
      windowPanel.hidden = false;
      clear(windowList);
      showWindowItems(windowPlan, MAX_PREVIEW_ROWS);
    }

    if (folderTabs) {
      folderTabs.addEventListener("click", () => guarded("폴더의 북마크를 확인하는 중입니다.", async () => {
        const id = selectedFolderId();
        dropWindowPlan();
        const revision = windowRevision;
        const items = await readWindowItems(id);
        if (revision !== windowRevision || selectedFolderId() !== id) return;
        if (!items) { await loadFolders(); showStatus(MISSING_FOLDER, true); return; }
        if (!items.length) { showStatus("이 폴더 바로 안에 열 수 있는 웹 북마크가 없습니다."); return; }
        presentWindowPlan(id, items, new Set(items.map(item => item.id)));
        showStatus("");
      }));
      for (const selectAll of [true, false]) {
        el(selectAll ? "window-all" : "window-none").addEventListener("click", () => {
          if (!windowPlan || busy) return;
          windowPlan.selected = new Set(selectAll ? windowPlan.items.map(item => item.id) : []);
          for (const row of windowList.children) row.children[0].children[0].checked = selectAll;
          updateWindowCount();
        });
      }
      windowMore.addEventListener("click", () => {
        if (windowPlan && !busy) showWindowItems(windowPlan, windowPlan.shown + MAX_PREVIEW_ROWS);
      });
      el("window-cancel").addEventListener("click", () => {
        if (!busy) { dropWindowPlan(); showStatus(""); render(); }
      });
      windowOpen.addEventListener("click", () => guarded("열 북마크를 확인하는 중입니다.", async () => {
        const plan = windowPlan;
        if (!plan?.selected.size) return;
        const [items, source] = await Promise.all([readWindowItems(plan.id), env.windowsApi.getCurrent().catch(() => null)]);
        if (windowPlan !== plan || selectedFolderId() !== plan.id) return;
        if (!items) { await loadFolders(); showStatus(MISSING_FOLDER, true); return; }
        const wanted = plan.items.filter(item => plan.selected.has(item.id));
        const current = items.filter(item => plan.selected.has(item.id));
        if (current.length !== wanted.length || current.some((v, i) => v.id !== wanted[i].id || v.url !== wanted[i].url || v.title !== wanted[i].title)) {
          const seen = new Map(wanted.map(item => [item.id, item.url]));
          presentWindowPlan(plan.id, items, new Set(current.filter(item => seen.get(item.id) === item.url).map(item => item.id)));
          showStatus("선택한 북마크가 바뀌었습니다. 목록을 다시 확인하세요.");
          return;
        }
        if (typeof source?.incognito !== "boolean") throw new TransferError("현재 창의 프로필을 확인하지 못했습니다.");
        dropWindowPlan();
        try { await env.windowsApi.create({type: "normal", incognito: source.incognito, url: current.map(item => item.url)}); }
        catch { throw new TransferError("창을 열지 못했습니다. 창 목록을 확인한 뒤 다시 선택하세요."); }
        showStatus("새 창에 북마크 " + current.length + "개를 열었습니다.");
      }));
    }

    exportButton.addEventListener("click", () => guarded("내보내는 중입니다.", async () => {
      let result;
      let filename = `naru-bookmarks-${dateStamp(now())}.html`;
      let scopeNote = "";
      if (folderMode()) {
        const id = selectedFolderId();
        if (!id) { showStatus("내보낼 폴더를 먼저 선택하세요.", true); return; }
        const picked = Array.from(folderSelect.children).find(option => option.value === id)?.textContent || "";
        const subtree = await folderSubtree(id);
        try { result = exportFolderHtml(subtree); } catch (error) {
          if (!(error instanceof TransferError)) throw error;
          await loadFolders();
          showStatus(MISSING_FOLDER, true);
          return;
        }
        filename = `naru-bookmarks-folder-${dateStamp(now())}.html`;
        scopeNote = picked ? ` "${picked}" 폴더만` : " 선택한 폴더만";
      } else {
        result = exportHtml(await bookmarksApi.getTree());
      }
      if (result.bookmarks === 0) { showStatus(scopeNote ? "선택한 폴더에 내보낼 북마크가 없습니다." : "내보낼 북마크가 없습니다."); return; }
      download(result.html, filename);
      showStatus(`${scopeNote ? scopeNote.trim() + " " : ""}북마크 ${result.bookmarks}개와 폴더 ${result.folders}개를 HTML 파일로 저장하도록 요청했습니다. 다운로드 목록에서 확인하세요.` +
        (result.skipped ? ` HTTP/HTTPS 주소가 아니거나 한도를 넘은 항목 ${result.skipped}개는 포함하지 않았습니다.` : ""));
    }));

    // ---- Current-window tabs -> one new bookmark folder (tabs are read only on click) ----
    const tabsApi = env.tabsApi || null;
    const tl = el("tabs-load"), tPanel = el("tabs-panel"), tSummary = el("tabs-summary"), tNotice = el("tabs-notice"),
      tDest = el("tabs-dest"), tName = el("tabs-name"), tRows = el("tabs-rows"), tConfirm = el("tabs-confirm"),
      tCancel = el("tabs-cancel");
    const hasTabs = !!(tl && tPanel && tSummary && tNotice && tDest && tName && tRows && tConfirm && tCancel);
    let tabSnap = null;          // { items, skipped } the user is looking at; consumed by the save click
    let tabTree = null;
    let tabSeq = 0;              // bumps on new check/cancel/pagehide so late results are dropped
    const tabDestNeeded = () => hasTabs && tDest.value === DEST_NEED;
    const tabParent = () => (hasTabs && tDest.value && tDest.value !== DEST_NEED ? tDest.value : undefined);
    const tabWhere = () => {
      const picked = tabParent() ? Array.from(tDest.children).find((o) => o.value === tDest.value) : null;
      return picked ? picked.textContent : "";
    };

    function renderTabControls() {
      if (!hasTabs) return;
      tPanel.hidden = !tabSnap;
      tl.disabled = busy;
      tName.disabled = busy;
      tDest.disabled = busy || !tabSnap || tDest.children.length < 2;
      tConfirm.disabled = busy || !tabSnap || !tabSnap.items.length || tabDestNeeded();
      tCancel.disabled = busy || !tabSnap;
    }

    function renderTabPreview(tree) {
      clear(tRows);
      if (!tabSnap) { render(); return; }
      if (tabDestNeeded()) {
        tSummary.textContent = "저장할 위치를 다시 선택하세요.";
        tNotice.textContent = "";
        render();
        return;
      }
      const made = planTabs(tree, tabSnap.items, { name: tName.value, parentId: tabParent() });
      const where = tabWhere();
      const { skipped } = tabSnap;
      tSummary.textContent = `이 창의 일반 탭 ${made.items.length}개를 ${where ? `"${where}" 안의 ` : ""}새 폴더 "${made.name}"에 저장합니다.`;
      const left = [];
      if (skipped.private) left.push(`시크릿 탭 ${skipped.private}개`);
      if (skipped.other) left.push(`HTTP/HTTPS가 아니거나 주소를 읽을 수 없는 탭 ${skipped.other}개`);
      if (skipped.overLimit) left.push(`한도(${MAX_NODES}개)를 넘은 탭 ${skipped.overLimit}개`);
      tNotice.textContent = [
        made.renamed ? `같은 이름의 폴더가 이미 있어 "${made.name}"(으)로 만듭니다. 기존 폴더는 건드리지 않습니다.` : "",
        left.length ? `포함하지 않는 탭: ${left.join(", ")}.` : "",
      ].filter(Boolean).join(" ");
      made.items.slice(0, MAX_PREVIEW_ROWS).forEach((item, i) => add(tRows, "li", `${i + 1}. ${item.title}`));
      if (made.items.length > MAX_PREVIEW_ROWS) add(tRows, "li", `…목록은 처음 ${MAX_PREVIEW_ROWS}개만 표시합니다. 모든 탭이 저장됩니다.`);
      render();
    }

    function dropTabs() {
      tabSeq += 1;
      tabSnap = null;
      tabTree = null;
      if (!hasTabs) return;
      clear(tDest);
      clear(tRows);
      render();
    }

    if (hasTabs) {
      tl.addEventListener("click", () => guarded("이 창의 탭을 확인하는 중입니다.", async () => {
        if (!tabsApi || typeof tabsApi.query !== "function") fail("이 환경에서는 탭 목록을 읽을 수 없습니다. 아무것도 바뀌지 않았습니다.");
        tabSeq += 1;
        const seq = tabSeq;
        tabSnap = null;
        let list;
        try { list = await tabsApi.query({ currentWindow: true }); } catch { fail("현재 창의 탭을 읽지 못했습니다. 아무것도 바뀌지 않았습니다."); }
        const snap = collectTabs(list);
        const fresh = await bookmarksApi.getTree();
        if (seq !== tabSeq) return;
        if (!snap.items.length) {
          dropTabs();
          showStatus("저장할 수 있는 일반 웹 탭(HTTP/HTTPS)이 이 창에 없습니다. 아무것도 바뀌지 않았습니다.");
          return;
        }
        tabSnap = snap;
        tabTree = fresh;
        tName.value = `탭 모음 (${dateStamp(now())})`;
        fillDest(fresh, false, tDest);
        renderTabPreview(fresh);
        showStatus(`탭 ${snap.items.length}개를 저장할 수 있습니다. 폴더 이름과 위치를 확인한 뒤 '폴더로 저장'을 누르세요. 그전에는 북마크가 바뀌지 않습니다.`);
      }));
      const refreshTabs = () => { if (tabSnap && tabTree && !busy) { renderTabPreview(tabTree); showStatus(""); } };
      tName.addEventListener("input", refreshTabs);
      tDest.addEventListener("change", refreshTabs);
      tCancel.addEventListener("click", () => {
        if (busy) return;
        dropTabs();
        showStatus("탭 저장을 취소했습니다. 북마크는 바뀌지 않았습니다.");
      });
      tConfirm.addEventListener("click", () => !tabSnap ? undefined : guarded("탭을 북마크 폴더로 저장하는 중입니다.", async () => {
        const current = tabSnap;
        // Consume the snapshot first: a second click can never save it again, and nothing retries by itself.
        tabSnap = null;
        const seq = tabSeq;
        let made;
        try {
          const latest = await bookmarksApi.getTree();
          if (seq !== tabSeq) return; // the page was left meanwhile: write nothing
          try {
            made = planTabs(latest, current.items, { name: tName.value, parentId: tabParent() });
          } catch (error) {
            if (error instanceof DestinationError) {
              tabSnap = current;
              tabTree = latest;
              fillDest(latest, true, tDest);
              renderTabPreview(latest);
            }
            throw error;
          }
          const where = tabWhere();
          const done = await applyTabs(bookmarksApi, made);
          dropTabs();
          showStatus(`"${made.name}" 폴더에 탭 ${done.bookmarks}개를 저장했습니다.` + (where ? ` 위치: "${where}".` : ""));
        } catch (error) {
          if (error && error.partial) {
            dropTabs();
            showStatus(`탭 저장이 중간에 멈췄습니다. 탭 ${error.progress.bookmarks}개가 "${made?.name || ""}" 폴더에 만들어졌고, 지우지 않고 그대로 두었습니다. ` +
              "자동으로 다시 시도하지 않습니다. 필요하면 '이 창의 탭 확인'을 다시 눌러 새 폴더로 저장하세요. 이미 만들어진 폴더와 주소가 겹칠 수 있으니 직접 확인하세요.", true);
            return;
          }
          if (!tabSnap && seq === tabSeq && error instanceof TransferError) dropTabs();
          throw error;
        }
      }));
    }

    win.addEventListener("pagehide", () => {
      dropWindowPlan();
      dropTabs();
      if (scope && folderSelect) resetScope();
      findSeq += 1;
      finding = false;
      candidates = [];
      candGen += 1;
      if (plist) clear(plist);
      reset();
    });
    render();
    return Promise.resolve();
  }

  const api = { parseFile, parseBytes, parseInstalledProfile, mozLz4Decode, parseHtml, parseChromium, plan, sourceEntries,
    applyPlan, withImportLock, findProfiles, exportHtml, exportFolderHtml, folderChoices, escapeHtml, safeUrl,
    collectTabs, planTabs, mount, LOCK_NAME, MAX_NODES, MAX_DEPTH };
  if (typeof module === "object" && module.exports) {
    module.exports = api;
  } else {
    r.NaruBookmarkTransfer = api;
    if (r.document?.getElementById("bt-file") && r.chrome?.bookmarks) {
      mount({ doc: r.document, win: r, bookmarksApi: r.chrome.bookmarks, tabsApi: r.chrome.tabs,
        windowsApi: r.chrome.windows, locks: r.navigator?.locks });
    }
  }
})(typeof globalThis !== "undefined" ? globalThis : this);
