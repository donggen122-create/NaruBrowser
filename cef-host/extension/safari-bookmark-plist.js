// The plist values needed by Safari bookmark import are dictionaries, arrays and strings.
// Other plist scalars are checked for framing and discarded as metadata.
(function (root) {
  "use strict";

  const r = /** @type {any} */ (root);

  const MAX_VALUES = 250000;
  const MAX_DEPTH = 64;  // Safari folders take two plist levels per nesting level.
  const BAD_PLIST = "Safari 북마크 파일(Bookmarks.plist)이 손상되었거나 지원하는 형식이 아닙니다.";
  const invalid = () => { throw new Error(BAD_PLIST); };
  const MAGIC = [0x62, 0x70, 0x6c, 0x69, 0x73, 0x74]; // bplist
  const hasBinaryHeader = (bytes) => bytes.length >= MAGIC.length && MAGIC.every((byte, i) => bytes[i] === byte);

  function decodeBinary(bytes) {
    const trailer = bytes.length - 32;
    if (trailer <= 8 || bytes[6] !== 0x30 || bytes[7] !== 0x30) invalid(); // bplist00

    function unsigned(start, width) {
      let value = 0;
      for (let i = start; i < start + width; i += 1) value = value * 256 + bytes[i];
      if (!Number.isSafeInteger(value)) invalid();
      return value;
    }

    const offsetWidth = bytes[trailer + 6];
    const refWidth = bytes[trailer + 7];
    const objectCount = unsigned(trailer + 8, 8);
    const top = unsigned(trailer + 16, 8);
    const table = unsigned(trailer + 24, 8);
    if (offsetWidth < 1 || offsetWidth > 8 || refWidth < 1 || refWidth > 8 ||
        objectCount < 1 || objectCount > MAX_VALUES || top >= objectCount ||
        table <= 8 || trailer - table !== objectCount * offsetWidth) invalid();

    const offsets = new Uint32Array(objectCount);
    for (let i = 0; i < objectCount; i += 1) {
      const offset = unsigned(table + i * offsetWidth, offsetWidth);
      if (offset < 8 || offset >= table) invalid();
      offsets[i] = offset;
    }
    // Index order need not match physical order. Bound reads by the next object.
    const sorted = offsets.slice().sort();
    const ends = new Map();
    for (let i = 0; i < sorted.length; i += 1) {
      const end = sorted[i + 1] ?? table;
      if (end === sorted[i]) invalid();
      ends.set(sorted[i], end);
    }

    const utf8 = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true });
    const utf16 = new TextDecoder("utf-16be", { fatal: true, ignoreBOM: true });
    const active = new Set();
    const cache = new Map();
    let visits = 0;

    function read(index, depth) {
      if (index >= objectCount || depth > MAX_DEPTH || ++visits > MAX_VALUES || active.has(index)) invalid();
      if (cache.has(index)) return cache.get(index);
      active.add(index);
      const value = readObject(offsets[index], depth);
      active.delete(index);
      cache.set(index, value);
      return value;
    }

    function readObject(offset, depth) {
      const end = ends.get(offset);
      const marker = bytes[offset];
      const type = marker >> 4;
      let length = marker & 15;
      let at = offset + 1;
      const fits = (size) => { if (size > end - at) invalid(); };

      if (marker === 0 || marker === 8 || marker === 9) return null;
      if (type === 1 && length <= 4) { fits(2 ** length); return null; } // integer
      if (marker === 0x22 || marker === 0x23) { fits(2 ** length); return null; } // real
      if (marker === 0x33) { fits(8); return null; } // date
      if (type === 8) { fits(length + 1); return null; } // UID
      if (type !== 4 && type !== 5 && type !== 6 && type !== 10 && type !== 13) invalid();

      if (length === 15) {
        fits(1);
        const sizeMarker = bytes[at++];
        if (sizeMarker < 0x10 || sizeMarker > 0x13) invalid();
        const width = 2 ** (sizeMarker & 15);
        fits(width);
        length = unsigned(at, width);
        at += width;
      }
      if (type === 4) { fits(length); return null; } // data
      if (type === 5 || type === 6) {
        const size = length * (type === 6 ? 2 : 1);
        fits(size);
        const data = bytes.subarray(at, at + size);
        if (type === 5 && data.some((byte) => byte > 127)) invalid();
        return (type === 6 ? utf16 : utf8).decode(data);
      }

      const references = length * (type === 13 ? 2 : 1);
      fits(references * refWidth);
      if (references > MAX_VALUES - visits) invalid();
      const child = (i) => read(unsigned(at + i * refWidth, refWidth), depth + 1);
      if (type === 10) return Array.from({ length }, (_, i) => child(i));
      const dict = Object.create(null);
      for (let i = 0; i < length; i += 1) {
        const key = child(i);
        if (typeof key !== "string" || Object.hasOwn(dict, key)) invalid();
        dict[key] = child(length + i);
      }
      return dict;
    }

    return read(top, 0);
  }

  const SPACE = /[\t\n\r ]*/y;
  const XML_HEADER = /<\?xml[\t\n\r ][^?]*\?>/y;
  const XML_START = /(?:<!DOCTYPE[\t\n\r ]+plist(?=[\t\n\r >])|<plist(?=[\t\n\r />]))/y;
  // The conventional external DTD declaration is consumed as text. Internal subsets are rejected.
  const XML_DOCTYPE = /<!DOCTYPE\s+plist(?:\s+(?:PUBLIC\s+(?:"[^"<]*"|'[^'<]*')\s+(?:"[^"<]*"|'[^'<]*')|SYSTEM\s+(?:"[^"<]*"|'[^'<]*')))?\s*>/y;
  const XML_PLIST = /<plist(?:\s+version\s*=\s*(?:"1\.0"|'1\.0'))?\s*>/y;
  const XML_TAG = /<([a-z]+)\s*(\/?)>/y;
  const XML_CLOSE = /<\/([a-z]+)\s*>/y;
  const XML_ENTITIES = { amp: "&", lt: "<", gt: ">", quot: '"', apos: "'" };

  function matchAt(pattern, text, at) {
    pattern.lastIndex = at;
    return pattern.exec(text);
  }

  function commentEnd(text, at) {
    const end = text.indexOf("--", at + 4);
    return end >= 0 && text.startsWith("-->", end) ? end + 3 : at;
  }

  function afterWhitespace(text, at) {
    while (true) {
      matchAt(SPACE, text, at);
      at = SPACE.lastIndex;
      if (!text.startsWith("<!--", at)) return at;
      const end = commentEnd(text, at);
      if (end === at) return at;
      at = end;
    }
  }

  function looksLikeXml(text) {
    let at = afterWhitespace(text, 0);
    if (text.startsWith("<?xml", at)) {
      const header = matchAt(XML_HEADER, text, at);
      if (!header) return true;
      at = afterWhitespace(text, at + header[0].length);
    }
    return !!matchAt(XML_START, text, at);
  }

  function xmlText(text) {
    if (text.includes("]]>")) invalid();
    return text.replace(/&(?:(amp|lt|gt|quot|apos|#\d{1,7}|#x[\da-fA-F]{1,6});)?/g, (_, entity) => {
      if (!entity) invalid();
      if (entity[0] !== "#") return XML_ENTITIES[entity];
      const code = entity[1] === "x" ? parseInt(entity.slice(2), 16) : Number(entity.slice(1));
      if (code === 9 || code === 10 || code === 13 || (code >= 32 && code <= 0xd7ff) ||
          (code >= 0xe000 && code <= 0xfffd) || (code >= 0x10000 && code <= 0x10ffff)) return String.fromCodePoint(code);
      return invalid();
    });
  }

  function decodeXml(text) {
    if (/[\u0000-\u0008\u000b\u000c\u000e-\u001f\ufffe\uffff]/u.test(text)) invalid();
    let at = 0;
    let visits = 0;
    const space = () => { at = afterWhitespace(text, at); };
    function take(pattern) {
      const match = matchAt(pattern, text, at);
      if (match) at += match[0].length;
      return match;
    }
    function close(name) {
      const tag = matchAt(XML_CLOSE, text, at);
      if (tag?.[1] !== name) return false;
      at += tag[0].length;
      return true;
    }
    function scalar(name) {
      let value = "";
      while (!close(name)) {
        if (text.startsWith("<!--", at)) {
          const end = commentEnd(text, at);
          if (end === at) invalid();
          at = end;
        } else if (text.startsWith("<![CDATA[", at)) {
          const end = text.indexOf("]]>", at + 9);
          if (end < 0) invalid();
          value += text.slice(at + 9, end);
          at = end + 3;
        } else {
          const end = text.indexOf("<", at);
          if (end <= at) invalid();
          value += xmlText(text.slice(at, end));
          at = end;
        }
      }
      return value;
    }
    function read(depth, expectedKey = false) {
      if (depth > MAX_DEPTH || ++visits > MAX_VALUES) invalid();
      space();
      const tag = take(XML_TAG);
      if (!tag || (tag[1] === "key") !== expectedKey) invalid();
      const [, name, empty] = tag;
      if (name === "key" || name === "string") return empty ? "" : scalar(name);
      if (name === "dict" || name === "array") {
        const container = name === "dict" ? Object.create(null) : [];
        if (empty) return container;
        space();
        while (!close(name)) {
          if (name === "array") container.push(read(depth + 1));
          else {
            const key = read(depth + 1, true);
            if (Object.hasOwn(container, key)) invalid();
            container[key] = read(depth + 1);
          }
          space();
        }
        return container;
      }
      if (name === "true" || name === "false") {
        if (!empty) { space(); if (!close(name)) invalid(); }
      } else if (name === "integer" || name === "real" || name === "data" || name === "date") {
        if (!empty) scalar(name);
      } else invalid();
      return null;
    }

    space();
    take(XML_HEADER);
    space();
    take(XML_DOCTYPE);
    space();
    if (!take(XML_PLIST)) invalid();
    const body = read(0);
    space();
    if (!close("plist")) invalid();
    space();
    if (at !== text.length) invalid();
    return body;
  }

  const api = { BAD_PLIST, hasBinaryHeader, looksLikeXml, decodeBinary, decodeXml };
  if (typeof module === "object" && module.exports) module.exports = api;
  else r.NaruSafariBookmarkPlist = api;
})(typeof globalThis !== "undefined" ? globalThis : this);
