"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const bt = require("../../cef-host/extension/bookmark-transfer.js");
const D = require("./fake-dom.cjs");

const HTML = `<!DOCTYPE NETSCAPE-Bookmark-file-1>
<META HTTP-EQUIV="Content-Type" CONTENT="text/html; charset=UTF-8">
<TITLE>Bookmarks</TITLE><H1>Bookmarks</H1>
<DL><p>
  <DT><H3 PERSONAL_TOOLBAR_FOLDER="true">북마크바 &amp; 도구</H3>
  <DL><p>
    <DT><A HREF="https://example.test/a?x=1&amp;y=2" ADD_DATE="1">한글 &lt;제목&gt; &#38; 끝</A>
    <DD>description is ignored
    <DT><A HREF="https://example.test/a?x=1&amp;y=2">same url again</A>
    <DT><H3>하위</H3>
    <DL><p>
      <DT><A HREF='http://example.test/deep'>Deep</A>
      <DT><H3>빈 폴더</H3>
      <DL><p></DL><p>
    </DL><p>
    <DT><A HREF="javascript:alert(1)">bad</A>
    <DT><A HREF="https://user:pw@example.test/">creds</A>
    <DT><A>no href</A>
    <DT><A HREF="file:///C:/secret.txt">local</A>
  </DL><p>
  <script>document.write("<A HREF='https://evil.test/'>x</A>")</script>
  <!-- <A HREF="https://comment.test/">c</A> -->
  <DT><A HREF="https://example.test/top">최상위</A>
</DL><p>`;

const sample = (urls = {}) => [{ id: "0", children: [
  { id: "1", folderType: "bookmarks-bar", title: "북마크바", children: urls.bar || [] },
  { id: "2", folderType: "other", title: "기타", children: [] },
  { id: "9", unmodifiable: true, title: "managed", children: [] },
] }];

test("HTML parsing keeps nesting, order, UTF-8 and entities and reports skipped rows", () => {
  const { items, stats } = bt.parseFile(HTML);
  assert.deepEqual(items.map((i) => i.title), ["북마크바 & 도구", "최상위"]);
  const bar = items[0].children;
  assert.equal(bar[0].title, "한글 <제목> & 끝");
  assert.equal(bar[0].url, "https://example.test/a?x=1&y=2");
  assert.deepEqual(bar.map((i) => i.title), ["한글 <제목> & 끝", "하위"]);
  assert.deepEqual(bar[1].children.map((i) => i.title), ["Deep", "빈 폴더"]);
  assert.equal(bar[1].children[1].children.length, 0);
  assert.equal(stats.bookmarks, 3);
  assert.equal(stats.folders, 3);
  assert.equal(stats.skipped.unsupported, 3); // javascript:, credentials, file:
  assert.equal(stats.skipped.malformed, 1);
  assert.equal(stats.skipped.duplicate, 1);
  const dump = JSON.stringify(items);
  assert.ok(!dump.includes("evil.test") && !dump.includes("comment.test"));
});

test("Chromium JSON roots, localized names and unknown node types", () => {
  const json = JSON.stringify({ roots: {
    bookmark_bar: { name: "북마크바", type: "folder", children: [
      { type: "url", name: "A", url: "https://a.test/" },
      { type: "folder", name: "F", children: [{ type: "url", name: "", url: "https://b.test/x" }] },
      { type: "weird", name: "?" },
      { type: "url", name: "js", url: "javascript:1" },
    ] },
    other: { type: "folder", children: [] },
    synced: { type: "folder", children: [{ type: "url", name: "M", url: "http://m.test/" }] },
  } });
  const { items, stats, kind } = bt.parseFile("\uFEFF" + json);
  assert.equal(kind, "chromium");
  assert.deepEqual(items.map((i) => i.title), ["북마크바", "모바일 북마크"]);
  assert.equal(items[0].children[1].children[0].title, "b.test");
  assert.equal(stats.skipped.unsupported, 2);
  assert.throws(() => bt.parseFile('{"roots":5}'), /형식/);
  assert.throws(() => bt.parseFile("{broken"), /읽을 수 없습니다/);
  assert.throws(() => bt.parseFile("just text"), /지원하지 않는/);
});

test("depth and count caps are enforced and reported", () => {
  let html = "<DL>";
  for (let i = 0; i < bt.MAX_DEPTH + 3; i += 1) html += `<DT><H3>d${i}</H3><DL>`;
  html += '<DT><A HREF="https://deep.test/">deep</A>' + "</DL>".repeat(bt.MAX_DEPTH + 4);
  const deep = bt.parseFile(html);
  assert.equal(deep.stats.folders, bt.MAX_DEPTH);
  assert.ok(deep.stats.skipped.tooDeep >= 1);
  let many = "<DL>";
  for (let i = 0; i < bt.MAX_NODES + 50; i += 1) many += `<DT><A HREF="https://e.test/${i}">${i}</A>`;
  const capped = bt.parseFile(many + "</DL>");
  assert.equal(capped.stats.bookmarks, bt.MAX_NODES);
  assert.equal(capped.stats.skipped.overLimit, 50);
});

test("plan uses the profile's own bar id, names a fresh folder and skips existing addresses", () => {
  const parsed = bt.parseFile(HTML);
  const tree = [{ id: "r", children: [
    { id: "bar-77", folderType: "bookmarks-bar", children: [
      { id: "x", title: "가져온 북마크", children: [] },
      { id: "y", title: "Deep", url: "http://example.test/deep" },
    ] },
    { id: "o", folderType: "other", children: [] },
  ] }];
  const made = bt.plan(tree, parsed, { name: "가져온 북마크", skipExisting: true });
  assert.equal(made.parentId, "bar-77");
  assert.equal(made.name, "가져온 북마크 (2)");
  assert.equal(made.renamed, true);
  assert.equal(made.existing, 1);
  assert.equal(made.counts.bookmarks, 2);
  assert.equal(bt.plan(tree, parsed, { name: "새", skipExisting: false }).counts.bookmarks, 3);
  assert.throws(() => bt.plan([{ id: "r", children: [] }], parsed, { name: "x" }), /북마크바/);
});

test("duplicate skipping is scoped to the destination subtree, first repeat wins, and leaves no filter-made empty folders", () => {
  const html = '<DL><DT><H3>A</H3><DL><DT><A HREF="https://d.test/x">x</A></DL>' +
    '<DT><H3>B</H3><DL><DT><A HREF="https://d.test/x">x3</A><DT><A HREF="https://d.test/x#f">frag</A></DL>' +
    '<DT><H3>Empty</H3><DL></DL><DT><H3>OnlyDup</H3><DL><DT><A HREF="https://d.test/in-dest">y</A></DL></DL>';
  const parsed = bt.parseFile(html);
  const before = JSON.stringify(parsed.items);
  const tree = [{ id: "r", children: [
    { id: "bar", folderType: "bookmarks-bar", children: [{ id: "dest", title: "D", children: [
      { id: "sub", title: "S", children: [{ id: "u", title: "u", url: "https://d.test/in-dest" }] }] }] },
    { id: "o", folderType: "other", children: [{ id: "elsewhere", title: "e", url: "https://d.test/x" }] },
  ] }];
  const made = bt.plan(tree, parsed, { name: "n", skipExisting: true, parentId: "dest", duplicateScope: "destination" });
  assert.equal(made.existing, 1);                 // in-dest under a descendant
  assert.equal(made.repeated, 1);                 // x3 in folder B: the first x (folder A) wins
  assert.deepEqual(made.items.map((i) => i.title), ["A", "B", "Empty"], "OnlyDup emptied by filtering is dropped, Empty stays");
  assert.deepEqual(made.items[1].children.map((c) => c.url), ["https://d.test/x#f"], "a fragment stays distinct");
  assert.equal(JSON.stringify(parsed.items), before, "source tree is intact");
  // A bookmark elsewhere in the profile does not count, and the option off keeps everything.
  assert.ok(bt.plan(tree, parsed, { name: "n", skipExisting: true, parentId: "dest" }).existing > made.existing, "default still matches other folders in the profile");
  assert.equal(bt.plan(tree, parsed, { name: "n", skipExisting: false, parentId: "dest" }).counts.bookmarks, parsed.stats.bookmarks);
});

test("changing duplicate scope previews against the chosen folder and confirms against the latest tree", async () => {
  const url = "https://project.test/address";
  const dest = { id: "22", title: "프로젝트", children: [] };
  const p = page([{ id: "0", children: [{ id: "1", folderType: "bookmarks-bar", children: [
    dest, {id:"11", url, title:"기존 주소"},
  ] }] }]);
  await pick(p, '<DL><DT><A HREF="' + url + '">참고</A></DL>');
  p.nodes.dest.value = dest.id;
  await p.nodes.dest.fire("change");
  assert.equal(p.nodes.confirm.disabled, true);
  p.nodes["duplicate-scope"].value = "destination";
  await p.nodes["duplicate-scope"].fire("change");
  assert.equal(p.nodes.confirm.disabled, false);
  assert.deepEqual(p.created, []);
  dest.children.push({id:"33", url, title:"새로 저장한 주소"});
  await p.nodes.confirm.click();
  assert.deepEqual(p.created, []);
  assert.match(p.nodes.status.textContent, /가져올 새 북마크가 없습니다/);
});

test("when every bookmark is a duplicate the preview is blocked and no empty folder is created", async () => {
  const p = page([{ id: "0", children: [{ id: "1", folderType: "bookmarks-bar", children: [{ id: "2", title: "E", url: "https://e.test/" }] }] }]);
  await pick(p, '<DL><DT><H3>F</H3><DL><DT><A HREF="https://e.test/">a</A></DL></DL>');
  assert.equal(p.nodes.confirm.disabled, true);
  assert.match(p.nodes.summary.textContent, /중복된 주소 1개/);
  assert.deepEqual(p.created, []);
});

// ---- Firefox Places backups ----
function literalBlock(bytes) {
  const prefix = [Math.min(bytes.length, 15) << 4];
  if (bytes.length >= 15) {
    let remaining = bytes.length - 15;
    while (remaining >= 255) { prefix.push(255); remaining -= 255; }
    prefix.push(remaining);
  }
  return Buffer.concat([Buffer.from(prefix), bytes]);
}
const MAGIC = Buffer.from("mozLz40\0", "latin1");
function mozlz4(json) {
  const raw = Buffer.from(json, "utf8");
  const head = Buffer.alloc(12);
  MAGIC.copy(head);
  head.writeUInt32LE(raw.length, 8);
  return Buffer.concat([head, literalBlock(raw)]);
}
const U8 = (buffer) => new Uint8Array(buffer);

const FIREFOX = {
  guid: "root________", title: "", index: 0, root: "placesRoot", type: "text/x-moz-place-container",
  children: [
    { title: "menu", root: "bookmarksMenuFolder", type: "text/x-moz-place-container", children: [
      { title: "Mozilla", type: "text/x-moz-place", uri: "https://www.mozilla.org/" },
      { type: "text/x-moz-place-separator" },
      { title: "깊은 폴더", type: "text/x-moz-place-container", children: [
        { title: "x".repeat(300), type: "text/x-moz-place", uri: "https://example.test/" + "a".repeat(400) },
        { title: "place query", type: "text/x-moz-place", uri: "place:sort=8" },
      ] },
    ] },
    { title: "toolbar", root: "toolbarFolder", type: "text/x-moz-place-container", children: [
      { title: "T", type: "text/x-moz-place", uri: "http://t.test/" },
      { title: "T2", type: "text/x-moz-place", uri: "http://t.test/" },
    ] },
    { title: "unfiled", root: "unfiledBookmarksFolder", type: "text/x-moz-place-container", children: [] },
    { title: "", root: "tagsFolder", type: "text/x-moz-place-container", children: [
      { title: "tag", type: "text/x-moz-place-container", children: [{ title: "t", type: "text/x-moz-place", uri: "https://tag.test/" }] },
    ] },
  ],
};
const FIREFOX_JSON = JSON.stringify(FIREFOX);

function checkFirefox(result) {
  assert.equal(result.kind, "firefox");
  assert.deepEqual(result.items.map((i) => i.title), ["북마크 메뉴", "북마크 도구 모음"]);
  const menu = result.items[0].children;
  assert.deepEqual(menu.map((i) => i.title), ["Mozilla", "깊은 폴더"]);
  assert.equal(menu[1].children.length, 1);
  assert.equal(menu[1].children[0].url, "https://example.test/" + "a".repeat(400));
  assert.equal(result.items[1].children.length, 1);
  assert.equal(result.stats.skipped.duplicate, 1);
  assert.equal(result.stats.skipped.unsupported, 1);
  assert.ok(!JSON.stringify(result.items).includes("tag.test"), "tagsFolder is ignored");
}

test("Firefox plain JSON keeps nested folders and order, ignores separators and tags", () => {
  checkFirefox(bt.parseFile(FIREFOX_JSON));
  const literal = bt.parseFile(JSON.stringify({ type: "text/x-moz-place", title: "A &amp; B", uri: "https://example.invalid/" }));
  assert.equal(literal.items[0].title, "A &amp; B");
  checkFirefox(bt.parseBytes(U8(Buffer.from(FIREFOX_JSON))));
});

test("Firefox .jsonlz4 decodes overlap copies and extended lengths", () => {
  const sample = fs.readFileSync(path.join(__dirname, "../fixtures/firefox-bookmarks-sample.jsonlz4"));
  assert.ok(sample.length < sample.readUInt32LE(8));
  assert.equal(bt.parseBytes(U8(sample)).items[0].children[0].children[0].title, "Firefox 읽을 자료");
  // One literal 'a', 594 bytes copied at distance one, then five final literals.
  const head = Buffer.alloc(12); MAGIC.copy(head); head.writeUInt32LE(600, 8);
  const repeated = Buffer.from([0x1f, 97, 1, 0, 255, 255, 65, 0x50, 97, 97, 97, 97, 97]);
  assert.equal(bt.mozLz4Decode(U8(Buffer.concat([head, repeated]))), "a".repeat(600));
});

test("malformed mozLz4 blobs and formats are rejected", () => {
  const good = mozlz4(FIREFOX_JSON);
  const withLength = (n) => { const c = Buffer.from(good); c.writeUInt32LE(n, 8); return c; };
  const bad = [
    good.subarray(0, 11),
    good.subarray(0, good.length - 3),
    withLength(good.readUInt32LE(8) + 1),
    withLength(good.readUInt32LE(8) - 1),
    withLength(6 * 1024 * 1024),
    withLength(0xffffffff),
    Buffer.concat([MAGIC, Buffer.from([4, 0, 0, 0, 0x10, 0x61, 0, 0])]),
    Buffer.concat([MAGIC, Buffer.from([8, 0, 0, 0, 0x14, 0x61, 9, 0])]),
  ];
  for (const blob of bad) assert.throws(() => bt.parseBytes(U8(blob)), /손상|넘는/);
  const invalidUtf8 = Buffer.concat([MAGIC, Buffer.from([2, 0, 0, 0, 0x20, 0xff, 0xfe])]);
  assert.throws(() => bt.parseBytes(U8(invalidUtf8)), /손상/);
  assert.throws(() => bt.parseBytes(U8(mozlz4("<DL><DT><A HREF='https://a.test/'>a</A></DL>"))), /Firefox 북마크 백업/);
  assert.throws(() => bt.parseBytes(U8(mozlz4('{"x":1}'))), /지원하지 않는/);
  assert.throws(() => bt.parseFile('{"type":"text/x-moz-place-separator"}'), /Firefox/);
  assert.throws(() => bt.parseFile("{broken"), /Firefox/);
});

test("a Firefox .jsonlz4 previews with Firefox labels and applies into a fresh folder only on confirm", async () => {
  const p = page(sample());
  const blob = mozlz4(FIREFOX_JSON);
  p.nodes.file.files = [{ size: blob.length, arrayBuffer: async () => blob.buffer.slice(blob.byteOffset, blob.byteOffset + blob.length) }];
  await p.nodes.file.fire("change");
  assert.deepEqual(p.created, []);
  assert.match(p.nodes.summary.textContent, /Firefox 북마크 백업 파일: 폴더 3개, 북마크 3개/);
  await p.nodes.confirm.click();
  assert.equal(p.created[0].parentId, "1");
  assert.equal(p.created[0].title, "가져온 북마크 (2026-11-20)");
  assert.equal(p.created.length, 1 + 3 + 3);
  assert.deepEqual(p.created.slice(1, 3).map((c) => c.title), ["북마크 메뉴", "Mozilla"]);
});

// ---- Safari bookmark files (fixtures serialized by Python's plistlib) ----
const safariFixture = (name = "sample") => fs.readFileSync(path.join(__dirname, `../fixtures/safari-bookmarks-${name}.plist`));
const safariUrl = "https://safari-fixture.test/reference?x=1&y=2";
const safariTitle = "Safari 읽을 자료 & 링크 🍎";
const pickBytes = async (p, bytes) => {
  p.nodes.file.files = [{
    size: bytes.length,
    arrayBuffer: async () => bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.length),
  }];
  await p.nodes.file.fire("change");
};

test("Safari binary and XML plist files preserve the same bookmark hierarchy and safe links", () => {
  const parsed = bt.parseBytes(safariFixture());
  const xml = safariFixture("sample-xml").toString("utf8");
  const utf16 = Buffer.from("\uFEFF" + xml.replace("UTF-8", "UTF-16"), "utf16le");
  assert.deepEqual(bt.parseFile(xml), parsed);
  assert.deepEqual(bt.parseBytes(safariFixture("sample-xml")), parsed);
  assert.deepEqual(bt.parseBytes(utf16), parsed);
  assert.deepEqual(bt.parseBytes(Buffer.from(utf16).swap16()), parsed);
  assert.equal(parsed.kind, "safari");
  assert.deepEqual(parsed.items.map((item) => item.title), ["즐겨찾기", "북마크 메뉴", "최상위"]);
  const favorites = parsed.items[0].children;
  assert.equal(favorites[0].title, "참고 문서");
  assert.deepEqual(favorites[0].children, [
    { type: "bookmark", title: safariTitle, url: safariUrl },
    { type: "folder", title: "빈 폴더", children: [] },
  ]);
  assert.equal(favorites[1].title, "safari-loose.test");
  assert.equal(parsed.items[1].children[0].url, "https://safari-menu.test/");
  assert.equal(parsed.items[2].url, "http://safari-top.test/");
  assert.deepEqual(parsed.stats.skipped, { unsupported: 2, malformed: 1, tooDeep: 0, overLimit: 0, duplicate: 1 });
  assert.equal(parsed.stats.bookmarks, 4);
});

test("invalid Safari files reject broken bounds, cyclic references, unrelated plists and unsafe XML entities", async () => {
  const good = safariFixture();
  const trailer = good.length - 32;
  const offsetWidth = good[trailer + 6];
  const refWidth = good[trailer + 7];
  const rootIndex = Number(good.readBigUInt64BE(trailer + 16));
  const table = Number(good.readBigUInt64BE(trailer + 24));
  const rootOffset = good.readUIntBE(table + rootIndex * offsetWidth, offsetWidth);
  const firstValueRef = rootOffset + 1 + (good[rootOffset] & 15) * refWidth;
  const cycle = Buffer.from(good);
  cycle.writeUIntBE(rootIndex, firstValueRef, refWidth);
  const badOffset = Buffer.from(good);
  badOffset.writeUIntBE(table, table + rootIndex * offsetWidth, offsetWidth);
  const badIndex = Buffer.from(good);
  badIndex.fill(255, firstValueRef, firstValueRef + refWidth);
  const badVersion = Buffer.from(good);
  badVersion[7] = 0x31;
  const xml = safariFixture("sample-xml").toString("utf8");
  const unrelated = "<plist><dict><key>Children</key><array><dict><key>URLString</key>" +
    "<string>https://unrelated.test/</string></dict></array></dict></plist>";
  const internalDtd = '<!DOCTYPE plist [<!ENTITY leaked SYSTEM "file:///C:/example.txt">]>';
  const badEntity = xml.replace("&amp; 링크", "&leaked; 링크");
  const markup = xml.replace("&amp; 링크", '<a href="https://other.test/">foreign</a>');
  for (const corrupt of [cycle, badOffset, badIndex, badVersion, good.subarray(0, -1), safariFixture("shared"),
    Buffer.from(unrelated), Buffer.from(xml.replace(/<!DOCTYPE[^>]+>/, internalDtd)), Buffer.from(badEntity), Buffer.from(markup)]) {
    assert.throws(() => bt.parseBytes(corrupt), /Safari 북마크 파일/);
  }

  const p = page(sample());
  await pickBytes(p, good);
  await pickBytes(p, cycle);
  assert.equal(p.nodes.preview.hidden, true);
  assert.equal(p.nodes.confirm.disabled, true);
  assert.match(p.nodes.status.textContent, /Safari 북마크 파일/);
  await p.nodes.confirm.click();
  assert.deepEqual(p.created, []);
});

test("Safari uses the existing file size, folder depth and item count limits", () => {
  const leaf = (i) => `<dict><key>WebBookmarkType</key><string>WebBookmarkTypeLeaf</string>
    <key>URLString</key><string>https://example.test/${i}</string></dict>`;
  const list = "<dict><key>WebBookmarkType</key><string>WebBookmarkTypeList</string><key>Children</key><array>";
  const end = "</array></dict>";
  const deep = bt.parseFile("<plist>" + list.repeat(bt.MAX_DEPTH + 3) + leaf("deep") +
    end.repeat(bt.MAX_DEPTH + 3) + "</plist>");
  assert.equal(deep.stats.folders, bt.MAX_DEPTH);
  assert.equal(deep.stats.bookmarks, 0);
  assert.equal(deep.stats.skipped.tooDeep, 1);
  const many = Array.from({ length: bt.MAX_NODES + 10 }, (_, i) => leaf(i)).join("");
  const capped = bt.parseFile("<plist>" + list + many + end + "</plist>");
  assert.equal(capped.stats.bookmarks, bt.MAX_NODES);
  assert.equal(capped.stats.skipped.overLimit, 10);
  const oversized = Buffer.alloc(5 * 1024 * 1024 + 1);
  safariFixture().copy(oversized);
  assert.throws(() => bt.parseBytes(oversized), /5MB/);
});

test("Safari previews before any writes and confirms only the chosen folder under the selected destination", async () => {
  const p = page(sample());
  await pickBytes(p, safariFixture());
  assert.deepEqual(p.created, []);
  assert.match(p.nodes.summary.textContent, /Safari 북마크 파일: 폴더 4개, 북마크 4개/);
  p.nodes["pick-source"].checked = true;
  await p.nodes["pick-source"].fire("change");
  assert.equal(boxes(p).length, 4);
  for (const box of boxes(p).slice(1)) await toggle(box, false);
  p.nodes.dest.value = "2";
  await p.nodes.dest.fire("change");
  assert.match(p.nodes.summary.textContent, /Safari 북마크 파일: 폴더 3개, 북마크 1개/);
  assert.deepEqual(p.created, []);
  await p.nodes.confirm.click();
  assert.deepEqual(p.created, [
    { parentId: "2", title: "가져온 북마크 (2026-11-20)" },
    { parentId: "100", title: "즐겨찾기" },
    { parentId: "101", title: "참고 문서" },
    { parentId: "102", title: safariTitle, url: safariUrl },
    { parentId: "102", title: "빈 폴더" },
  ]);
});

test("export is valid, escaped Netscape HTML and round-trips through the parser", () => {
  const tree = [{ id: "0", children: [
    { id: "1", title: "Bar <&>", children: [
      { id: "3", title: 'Q "t" & <b>', url: "https://example.test/?a=1&b=2" },
      { id: "4", title: "Sub", children: [{ id: "5", title: "한글", url: "http://k.test/" }] },
      { id: "6", title: "internal", url: "chrome://settings" },
    ] },
    { id: "2", title: "Other", children: [] },
  ] }];
  const out = bt.exportHtml(tree);
  assert.match(out.html, /^<!DOCTYPE NETSCAPE-Bookmark-file-1>/);
  assert.ok(out.html.includes("<H3>Bar &lt;&amp;&gt;</H3>"));
  assert.ok(out.html.includes('HREF="https://example.test/?a=1&amp;b=2"'));
  assert.ok(out.html.includes("Q &quot;t&quot; &amp; &lt;b&gt;"));
  assert.ok(!out.html.includes("chrome://") && !out.html.includes("<b>"));
  assert.deepEqual([out.bookmarks, out.folders, out.skipped], [2, 2, 1]);
  const back = bt.parseFile(out.html);
  assert.equal(back.items.length, 1, "a root without bookmarks is not exported");
  assert.equal(back.items[0].title, "Bar <&>");
  assert.equal(back.items[0].children[0].title, 'Q "t" & <b>');
  assert.equal(back.items[0].children[1].children[0].url, "http://k.test/");
  assert.equal(bt.exportHtml([{ id: "0", children: [] }]).bookmarks, 0);
});

function page(tree, extra = {}) {
  const doc = D.makeDoc();
  const names = ["file", "preview", "summary", "skipped", "skipped-list", "rows", "name", "skip-existing", "duplicate-scope",
    "confirm", "cancel", "export", "status", "notice", "export-scope", "export-folder", "dest",
    "profile-find", "profile-list", "profile-preview",
    "pick-source", "source-box", "source-list", "source-count", "source-all", "source-none", "source-prev", "source-next", "source-page",
    "folder-tabs", "window-panel", "window-list", "window-more", "window-open", "window-cancel", "window-all", "window-none",
    "tabs-load", "tabs-panel", "tabs-summary", "tabs-notice", "tabs-dest", "tabs-name", "tabs-rows", "tabs-confirm", "tabs-cancel"];
  const nodes = Object.fromEntries(names.map((n) => [n, doc.createElement("div")]));
  nodes["skip-existing"].checked = true;
  nodes["export-scope"].value = "all";
  doc.getElementById = (id) => nodes[id.slice(3)];
  const win = D.fakeWin();
  const created = [];
  let nextId = 100;
  let reads = 0;
  const subtreeCalls = [];
  const api = {
    getTree: async () => { reads += 1; if (extra.gate) await extra.gate; return tree; },
    getSubTree: async (id) => {
      subtreeCalls.push(id);
      const pending = [...tree];
      while (pending.length) {
        const node = pending.pop();
        if (node.id === id) return [node];
        pending.push(...(node.children || []));
      }
      throw new Error("Can't find bookmark for id.");
    },
    create: async (details) => {
      if (extra.failAt !== undefined && created.length === extra.failAt) throw new Error("boom");
      created.push(details);
      return { id: String(nextId++), ...details };
    },
  };
  const downloads = [];
  const ready = bt.mount({
    doc, win, bookmarksApi: api, tabsApi: extra.tabs, windowsApi: extra.windows, now: () => new Date(2026, 10, 20), showDirectoryPicker: extra.picker,
    download: (html, name) => downloads.push({ html, name }),
  });
  return { nodes, win, created, downloads, ready, subtreeCalls, reads: () => reads };
}
const pick = async (p, text, size) => {
  p.nodes.file.files = [{ size: size ?? text.length, text: async () => text }];
  await p.nodes.file.fire("change");
};

test("nothing is read or written until the user acts; confirm imports once into a fresh folder", async () => {
  const p = page(sample());
  await p.ready;
  assert.equal(p.reads(), 0);
  assert.equal(p.nodes.preview.hidden, true);
  assert.equal(p.nodes.confirm.disabled, true);
  await pick(p, HTML);
  assert.deepEqual(p.created, [], "preview does not mutate");
  assert.equal(p.nodes.preview.hidden, false);
  assert.match(p.nodes.summary.textContent, /폴더 3개, 북마크 3개/);
  assert.equal(p.nodes.name.value, "가져온 북마크 (2026-11-20)");
  assert.equal(p.nodes.skipped.hidden, false);
  await p.nodes.confirm.click();
  await p.nodes.confirm.click();
  assert.equal(p.created[0].parentId, "1");
  assert.equal(p.created[0].title, "가져온 북마크 (2026-11-20)");
  assert.equal(p.created.length, 1 + 3 + 3);
  assert.match(p.nodes.status.textContent, /폴더 3개와 북마크 3개를 가져왔습니다/);
  assert.equal(p.nodes.status.getAttribute("data-error"), null);
  assert.equal(p.nodes.preview.hidden, true);
});

test("cancel leaves bookmarks untouched; oversized or wrong files give clear errors", async () => {
  const p = page(sample());
  await pick(p, HTML);
  await p.nodes.cancel.click();
  assert.deepEqual(p.created, []);
  assert.match(p.nodes.status.textContent, /취소/);
  assert.equal(p.nodes.preview.hidden, true);
  await pick(p, "x", 6 * 1024 * 1024);
  assert.match(p.nodes.status.textContent, /너무 큽니다/);
  assert.notEqual(p.nodes.status.getAttribute("data-error"), null);
  await pick(p, "plain text");
  assert.match(p.nodes.status.textContent, /지원하지 않는/);
  assert.equal(p.nodes.preview.hidden, true);
  await pick(p, "<DL><DT><H3>x</H3><DL></DL></DL>");
  assert.equal(p.nodes.confirm.disabled, false, "an empty folder alone is still importable");
});

test("an all-duplicate preview stays disabled and local options do not reread the browser tree", async () => {
  const url = "https://existing.test/";
  const p = page([{id:"0", children:[{id:"1", folderType:"bookmarks-bar", children:[{id:"2", title:"Existing", url}]}]}]);
  await pick(p, '<DL><DT><A HREF="https://existing.test/">Same</A></DL>');
  const reads = p.reads();
  assert.equal(p.nodes.confirm.disabled, true);
  p.nodes.name.value = "New folder";
  await p.nodes.name.fire("input");
  p.nodes["skip-existing"].checked = false;
  await p.nodes["skip-existing"].fire("change");
  assert.equal(p.nodes.confirm.disabled, false);
  assert.equal(p.reads(), reads);
});

test("a file with no importable bookmark cannot be confirmed", async () => {
  const p = page(sample());
  await pick(p, '<DL><DT><A HREF="javascript:1">x</A></DL>');
  assert.match(p.nodes.status.textContent, /가져올 수 있는 북마크가 없습니다/);
  assert.equal(p.nodes.confirm.disabled, true);
});

test("a failure partway keeps what was created, reports it, and a retry does not duplicate it", async () => {
  const tree = sample();
  const p = page(tree, { failAt: 4 });
  await pick(p, HTML);
  await p.nodes.confirm.click();
  assert.equal(p.created.length, 4);
  assert.notEqual(p.nodes.status.getAttribute("data-error"), null);
  assert.match(p.nodes.status.textContent, /지우지 않고 그대로/);
  // The profile now holds what was created; retry with skip-existing.
  const done = p.created.filter((c) => c.url).map((c, i) => ({ id: `u${i}`, title: c.title, url: c.url }));
  tree[0].children[0].children.push({ id: "f", title: p.created[0].title, children: done });
  const retry = page(tree);
  await pick(retry, HTML);
  assert.match(retry.nodes.notice.textContent, /건너뜁니다/);
  assert.match(retry.nodes.notice.textContent, /\(2\)/);
  await retry.nodes.confirm.click();
  assert.equal(retry.created.filter((c) => c.url).length, 3 - done.length);
});

test("export downloads only after the click, and reports the empty state", async () => {
  const empty = page(sample());
  await empty.nodes.export.click();
  assert.deepEqual(empty.downloads, []);
  assert.match(empty.nodes.status.textContent, /내보낼 북마크가 없습니다/);
  const full = page(sample({ bar: [{ id: "a", title: "A & B", url: "https://a.test/?q=1&r=2" }] }));
  assert.equal(full.reads(), 0);
  await full.nodes.export.click();
  assert.equal(full.downloads.length, 1);
  assert.equal(full.downloads[0].name, "naru-bookmarks-2026-11-20.html");
  assert.ok(full.downloads[0].html.includes("A &amp; B"));
  assert.match(full.nodes.status.textContent, /북마크 1개/);
  assert.ok(!/[A-Za-z]:\\/.test(full.downloads[0].html));
});

const folderTree = () => [{ id: "0", children: [
  { id: "1", title: "북마크바", children: [
    { id: "10", title: "자료", children: [
      { id: "11", title: "A & B", url: "https://a.test/?q=1&r=2" },
      { id: "12", title: "javascript", url: "javascript:1" },
      { id: "13", title: "하위", children: [{ id: "14", title: "깊은", url: "https://deep.test/" }] },
    ] },
    { id: "15", title: "형제", children: [{ id: "16", title: "sibling", url: "https://sibling.test/" }] },
    { id: "17", title: "루트 북마크", url: "https://top.test/" },
  ] },
  { id: "2", title: "기타", children: [{ id: "20", title: "자료", children: [] }] },
] }];

async function chooseFolder(p, id) {
  p.nodes["export-scope"].value = "folder";
  await p.nodes["export-scope"].fire("change");
  p.nodes["export-folder"].value = id;
  await p.nodes["export-folder"].fire("change");
}

test("export scope: folder list is read only on demand, with full paths for equal names", async () => {
  const p = page(folderTree());
  assert.equal(p.reads(), 0);
  await p.nodes["export-scope"].fire("change"); // still "all": no read
  assert.equal(p.reads(), 0);
  p.nodes["export-scope"].value = "folder";
  await p.nodes["export-scope"].fire("change");
  assert.equal(p.reads(), 1);
  const labels = p.nodes["export-folder"].children.map((o) => o.textContent);
  assert.deepEqual(labels.slice(1), ["북마크바", "북마크바 / 자료", "북마크바 / 자료 / 하위", "북마크바 / 형제", "기타", "기타 / 자료"]);
  assert.equal(p.nodes.export.disabled, true, "no folder chosen yet");
  p.nodes["export-folder"].value = "10";
  await p.nodes["export-folder"].fire("change");
  assert.equal(p.nodes.export.disabled, false);
  // Back to the whole tree: default export is unchanged and not disabled.
  p.nodes["export-scope"].value = "all";
  await p.nodes["export-scope"].fire("change");
  assert.equal(p.nodes.export.disabled, false);
  assert.equal(p.nodes["export-folder"].disabled, true);
});

test("folder window preserves the picked order, duplicate URLs and private context", async () => {
  const tree = folderTree(), children = tree[0].children[0].children[0].children;
  children.push({id:"18",title:"다른 이름",url:children[0].url}, {id:"19",title:"건너뛸 주소",url:"https://skip.test/"});
  const opened = [];
  const p = page(tree,{windows:{getCurrent:async () => ({incognito:true}),create:async spec => {opened.push(spec);}}});
  await chooseFolder(p,"10");
  await p.nodes["folder-tabs"].click();
  assert.equal(p.nodes["window-list"].children.length,3);
  await p.nodes["window-none"].click();
  assert.equal(p.nodes["window-open"].disabled,true);
  await p.nodes["window-all"].click();
  const box = p.nodes["window-list"].children[2].children[0].children[0];
  box.checked=false; await box.fire("change");
  assert.deepEqual(opened,[]);
  await p.nodes["window-open"].click();
  assert.deepEqual(opened,[{type:"normal",incognito:true,url:[children[0].url,children[0].url]}]);
  assert.equal(p.nodes["window-panel"].hidden,true);
});

test("folder window refreshes changed choices and ignores a late confirmation after pagehide", async () => {
  const tree = folderTree(), children = tree[0].children[0].children[0].children;
  let resolveContext;
  const opened=[];
  const p=page(tree,{windows:{getCurrent:async () => ({incognito:false}),create:async spec => {opened.push(spec);}}});
  await chooseFolder(p,"10"); await p.nodes["folder-tabs"].click();
  children[0].url="https://changed.test/";
  await p.nodes["window-open"].click();
  assert.deepEqual(opened,[]);
  assert.equal(p.nodes["window-open"].disabled,true);
  assert.match(p.nodes.status.textContent,/다시 확인/);
  const late=page(tree,{windows:{getCurrent:() => new Promise(resolve => {resolveContext=resolve;}),create:async spec => {opened.push(spec);}}});
  await chooseFolder(late,"10"); await late.nodes["folder-tabs"].click();
  const opening=late.nodes["window-open"].click();
  for (const handler of late.win.listeners.pagehide) handler({});
  resolveContext({incognito:false}); await opening;
  assert.deepEqual(opened,[]);
});

test("export scope: a chosen folder exports itself and descendants, never siblings", async () => {
  const p = page(folderTree());
  await chooseFolder(p, "10");
  await p.nodes.export.click();
  assert.deepEqual(p.subtreeCalls, ["10"]);
  assert.equal(p.downloads.length, 1);
  assert.equal(p.downloads[0].name, "naru-bookmarks-folder-2026-11-20.html");
  const html = p.downloads[0].html;
  assert.ok(html.includes("<H3>자료</H3>") && html.includes("<H3>하위</H3>"));
  assert.ok(html.includes("A &amp; B") && html.includes("deep.test"));
  assert.ok(!html.includes("sibling.test") && !html.includes("top.test") && !html.includes("북마크바") && !html.includes("javascript"));
  assert.ok(html.indexOf("a.test") < html.indexOf("deep.test"), "order kept");
  assert.match(p.nodes.status.textContent, /북마크 2개와 폴더 2개/);
});

test("export scope: a removed folder reports an error and never falls back to the whole library", async () => {
  const tree = folderTree();
  const p = page(tree);
  await chooseFolder(p, "10");
  tree[0].children[0].children.splice(0, 1); // the folder disappears before the click
  await p.nodes.export.click();
  assert.deepEqual(p.downloads, []);
  assert.match(p.nodes.status.textContent, /찾을 수 없습니다/);
  assert.notEqual(p.nodes.status.getAttribute("data-error"), null);
  assert.equal(p.nodes["export-folder"].value, "");
  assert.equal(p.nodes.export.disabled, true);
});

test("export scope: a stale folder list is dropped when the scope changes meanwhile", async () => {
  let release;
  const gate = new Promise((resolve) => { release = resolve; });
  const p = page(folderTree(), { gate });
  p.nodes["export-scope"].value = "folder";
  const pendingLoad = p.nodes["export-scope"].fire("change");
  p.nodes["export-scope"].value = "all";
  await p.nodes["export-scope"].fire("change");
  release();
  await pendingLoad;
  assert.equal(p.nodes["export-folder"].children.length, 0, "late list is not applied");
  assert.equal(p.nodes["export-folder"].disabled, true);
});

const destTree = () => [{ id: "0", children: [
  { id: "1", folderType: "bookmarks-bar", title: "북마크바", children: [
    { id: "10", title: "자료", children: [{ id: "11", title: "가져온 북마크 (2026-11-20)", children: [] }] },
    { id: "12", title: "관리됨", unmodifiable: "managed", children: [{ id: "13", title: "안쪽", children: [] }] },
  ] },
  { id: "2", folderType: "other", title: "기타", children: [{ id: "20", title: "자료", children: [] }] },
] }];
const pickDest = async (p, id) => { p.nodes.dest.value = id; await p.nodes.dest.fire("change"); };

test("import destination: default stays the bar and the list reuses the preview tree", async () => {
  const p = page(destTree());
  assert.equal(p.reads(), 0);
  assert.equal(p.nodes.dest.children.length, 0, "nothing is listed before a file is chosen");
  await pick(p, HTML);
  assert.equal(p.reads(), 1, "no extra tree read for the destination list");
  assert.equal(p.nodes.dest.value, "");
  const labels = p.nodes.dest.children.map((o) => o.textContent);
  assert.deepEqual(labels, ["북마크바 (기본)", "북마크바 / 자료", "북마크바 / 자료 / 가져온 북마크 (2026-11-20)", "기타", "기타 / 자료"]);
  await p.nodes.confirm.click();
  assert.equal(p.created[0].parentId, "1");
  assert.equal(p.reads(), 2);
});

test("import destination: a chosen nested folder gets the fresh folder, preview and option changes never write", async () => {
  const p = page(destTree());
  await pick(p, HTML);
  await pickDest(p, "20"); // same title "자료" also exists under the bar: the id decides
  assert.deepEqual(p.created, []);
  assert.match(p.nodes.summary.textContent, /"기타 \/ 자료" 안의 새 폴더/);
  const reads = p.reads();
  p.nodes.name.value = "새 폴더";
  await p.nodes.name.fire("input");
  assert.equal(p.reads(), reads);
  await pickDest(p, "");
  assert.equal(p.nodes.dest.value, "");
  await pickDest(p, "20");
  await p.nodes.confirm.click();
  assert.equal(p.created[0].parentId, "20");
  assert.equal(p.created[0].title, "새 폴더");
  assert.ok(p.created.slice(1).every((c) => c.parentId !== "1" && c.parentId !== "10"));
  assert.match(p.nodes.status.textContent, /위치: "기타 \/ 자료"/);
});

test("import destination: the folder name is resolved against the chosen parent only", async () => {
  const p = page(destTree());
  await pick(p, HTML);
  await pickDest(p, "10");
  assert.match(p.nodes.notice.textContent, /\(2\)/);
  await p.nodes.confirm.click();
  assert.equal(p.created[0].parentId, "10");
  assert.equal(p.created[0].title, "가져온 북마크 (2026-11-20) (2)");
  const other = page(destTree());
  await pick(other, HTML);
  await pickDest(other, "20");
  assert.doesNotMatch(other.nodes.notice.textContent, /같은 이름/);
});

test("import destination: managed folders and the root are not offered nor accepted", async () => {
  const tree = destTree();
  const labels = bt.folderChoices(tree, true).map((c) => c.id);
  assert.ok(!labels.includes("12") && !labels.includes("13") && !labels.includes("0"));
  assert.ok(labels.includes("1") && labels.includes("2"), "normal permanent buckets stay writable");
  assert.equal(bt.folderChoices(tree).length, 7, "export list is unchanged");
  const parsed = bt.parseFile(HTML);
  for (const id of ["0", "12", "13", "nope"]) assert.throws(() => bt.plan(tree, parsed, { name: "x", parentId: id }), /쓸 수 없습니다/);
  assert.equal(bt.plan(tree, parsed, { name: "x", parentId: "2" }).parentId, "2");
});

test("import destination: a removed or now-managed choice reports an error, creates nothing and does not fall back to the bar", async () => {
  for (const mutate of [(t) => t[0].children[1].children.splice(0, 1), (t) => { t[0].children[1].children[0].unmodifiable = "managed"; }]) {
    const tree = destTree();
    const p = page(tree);
    await pick(p, HTML);
    await pickDest(p, "20");
    mutate(tree);
    await p.nodes.confirm.click();
    assert.deepEqual(p.created, []);
    assert.match(p.nodes.status.textContent, /쓸 수 없습니다/);
    assert.notEqual(p.nodes.status.getAttribute("data-error"), null);
    assert.equal(p.nodes.dest.value, "!");
    assert.equal(p.nodes.confirm.disabled, true, "must choose again; the bar is not used silently");
    assert.ok(!p.nodes.dest.children.some((o) => o.value === "20"));
    await pickDest(p, "");
    assert.equal(p.nodes.confirm.disabled, false);
    await p.nodes.confirm.click();
    assert.equal(p.created[0].parentId, "1");
  }
});

test("import destination: a tree that arrives after the page is left is dropped", async () => {
  let release;
  const gate = new Promise((resolve) => { release = resolve; });
  const p = page(destTree(), { gate });
  const pending = pick(p, HTML);
  await new Promise((resolve) => setImmediate(resolve));
  for (const fn of p.win.listeners.pagehide) fn({});
  release();
  await pending;
  assert.equal(p.nodes.dest.children.length, 0);
  assert.equal(p.nodes.preview.hidden, true);
  assert.deepEqual(p.created, []);
});

// ---- Profile-folder discovery (fake directory handles; no real filesystem) ----
const CHROMIUM = JSON.stringify({ roots: { bookmark_bar: { type: "folder", name: "북마크바", children: [
  { type: "url", name: "P", url: "https://profile.test/" }] } } });
function fakeFile(text, size) {
  const log = { opened: 0 };
  return { log, kind: "file", name: "Bookmarks", getFile: async () => ({
    size: size ?? text.length,
    arrayBuffer: async () => { log.opened += 1; const b = Buffer.from(text); return b.buffer.slice(b.byteOffset, b.byteOffset + b.length); },
  }) };
}
function fakeDir(name, { bookmarks, children = {}, extraEntries = 0, subdirs = {} } = {}) {
  const looked = [];
  const dir = { kind: "directory", name, looked,
    getDirectoryHandle: async (n) => {
      looked.push(n);
      if (Object.prototype.hasOwnProperty.call(subdirs, n)) return subdirs[n];
      const error = new Error("nf"); error.name = "NotFoundError"; throw error;
    },
    getFileHandle: async (n) => {
      looked.push(n);
      if (n === "Bookmarks" && bookmarks) return bookmarks;
      const error = new Error("nf"); error.name = "NotFoundError"; throw error;
    },
    entries: async function* () {
      for (const [n, h] of Object.entries(children)) yield [n, h];
      for (let i = 0; i < extraEntries; i += 1) yield [`junk${i}`, { kind: "file", name: `junk${i}` }];
    } };
  return dir;
}

test("profile folder: user-data folder lists only Default/Profile N with a Bookmarks entry and reads nothing", async () => {
  const f1 = fakeFile(CHROMIUM), f2 = fakeFile(CHROMIUM);
  const root = fakeDir("User Data", { children: {
    "Local State": { kind: "file", name: "Local State" },
    Default: fakeDir("Default", { bookmarks: f1 }),
    "Profile 2": fakeDir("Profile 2", { bookmarks: f2 }),
    "Profile 3": fakeDir("Profile 3"),
    Cache: fakeDir("Cache", { bookmarks: fakeFile(CHROMIUM) }),
  } });
  let options;
  const p = page(sample(), { picker: async (o) => { options = o; return root; } });
  await p.nodes["profile-find"].click();
  assert.deepEqual(options, { mode: "read" });
  assert.deepEqual(p.nodes["profile-list"].children.slice(1).map((o) => o.textContent), ["User Data / Default", "User Data / Profile 2"]);
  assert.equal(f1.log.opened + f2.log.opened, 0, "no file content before preview");
  assert.equal(p.reads(), 0);
  assert.equal(p.nodes.preview.hidden, true);
  assert.equal(p.nodes["profile-preview"].disabled, true);
  p.nodes["profile-list"].value = "1";
  await p.nodes["profile-list"].fire("change");
  assert.equal(p.nodes["profile-preview"].disabled, false);
  await p.nodes["profile-preview"].click();
  assert.equal(f1.log.opened, 0);
  assert.equal(f2.log.opened, 1);
  assert.deepEqual(p.created, [], "preview does not mutate");
  assert.match(p.nodes.summary.textContent, /Chromium 계열 북마크 파일: 폴더 1개, 북마크 1개/);
  await p.nodes.confirm.click();
  assert.equal(p.created.length, 1 + 1 + 1);
});

test("profile folder: a copied profile folder itself is accepted, enumeration is bounded", async () => {
  const own = fakeFile(CHROMIUM);
  const found = await bt.findProfiles(fakeDir("Copy", { bookmarks: own, extraEntries: 5000 }));
  assert.deepEqual(found.map((c) => c.label), ["Copy"]);
  let consumed = 0;
  const big = { kind: "directory", name: "Big", getFileHandle: fakeDir("x").getFileHandle,
    entries: async function* () { for (let i = 0; i < 100000; i += 1) { consumed += 1; yield [`d${i}`, { kind: "file" }]; } } };
  assert.deepEqual(await bt.findProfiles(big), []);
  assert.ok(consumed <= 302);
});

test("profile folder: cancel, denial and a missing picker keep an existing preview", async () => {
  const modes = [
    [() => { const e = new Error("x"); e.name = "AbortError"; return Promise.reject(e); }, /취소/],
    [() => { const e = new Error("x"); e.name = "SecurityError"; return Promise.reject(e); }, /허용하지 않/],
  ];
  for (const [picker, message] of modes) {
    const p = page(sample(), { picker });
    await pick(p, HTML);
    await p.nodes["profile-find"].click();
    assert.match(p.nodes.status.textContent, message);
    assert.equal(p.nodes.preview.hidden, false, "existing preview stays");
    assert.equal(p.nodes["profile-find"].disabled, false, "retry allowed");
  }
  const none = page(sample());
  await none.nodes["profile-find"].click();
  assert.match(none.nodes.status.textContent, /지원하지 않습니다/);
  const single = page(sample());
  await pick(single, HTML);
  assert.equal(single.nodes.preview.hidden, false, "single-file picker still works");
});

test("profile folder: oversized, wrong-format and failed reads keep the earlier preview; late picks are dropped", async () => {
  const p = page(sample(), { picker: async () => fakeDir("Copy", { bookmarks: fakeFile(CHROMIUM, 6 * 1024 * 1024) }) });
  await pick(p, HTML);
  const summary = p.nodes.summary.textContent;
  await p.nodes["profile-find"].click();
  p.nodes["profile-list"].value = "0";
  await p.nodes["profile-preview"].click();
  assert.match(p.nodes.status.textContent, /너무 큽니다/);
  assert.equal(p.nodes.summary.textContent, summary);
  assert.equal(p.nodes.preview.hidden, false);
  const wrong = page(sample(), { picker: async () => fakeDir("Copy", { bookmarks: fakeFile(HTML) }) });
  await wrong.nodes["profile-find"].click();
  wrong.nodes["profile-list"].value = "0";
  await wrong.nodes["profile-preview"].click();
  assert.match(wrong.nodes.status.textContent, /형식이 아닙니다/);
  assert.equal(wrong.nodes.preview.hidden, true);
  let release;
  const gate = new Promise((resolve) => { release = resolve; });
  const late = page(sample(), { picker: async () => { await gate; return fakeDir("Copy", { bookmarks: fakeFile(CHROMIUM) }); } });
  const pending = late.nodes["profile-find"].click();
  for (const fn of late.win.listeners.pagehide) fn({});
  release();
  await pending;
  assert.equal(late.nodes["profile-list"].children.length, 0, "late response is not applied");
});

// ---- Firefox profile folders: <profile>/bookmarkbackups/bookmarks-YYYY-MM-DD[_count_hash].json|jsonlz4 ----
function fxFile(buffer, name) {
  const log = { opened: 0 };
  return { log, kind: "file", name, getFile: async () => ({
    size: buffer.length,
    arrayBuffer: async () => { log.opened += 1; return buffer.buffer.slice(buffer.byteOffset, buffer.byteOffset + buffer.length); },
  }) };
}
const FX_OTHER = JSON.stringify({ guid: "root________", root: "placesRoot", type: "text/x-moz-place-container", children: [
  { root: "toolbarFolder", type: "text/x-moz-place-container", title: "t", children: [
    { type: "text/x-moz-place", title: "Older", uri: "https://older.test/" }] }] });
function backupDir(files) {
  return { kind: "directory", name: "bookmarkbackups", looked: [], entries: async function* () { for (const [n, h] of Object.entries(files)) yield [n, h]; } };
}
const profileWith = (name, files) => fakeDir(name, { subdirs: { bookmarkbackups: backupDir(files) } });
const labelsOf = (p) => p.nodes["profile-list"].children.slice(1).map((o) => o.textContent);

test("Firefox profile: the newest dated backup is listed first by YYYY-MM-DD, with count/hash names understood and other names ignored", async () => {
  const files = {
    "bookmarks-2026-11-18.json": fxFile(Buffer.from(FX_OTHER), "a"),
    "bookmarks-2026-11-20_7_aBc-_d+e=.jsonlz4": fxFile(mozlz4(FIREFOX_JSON), "b"),
    "bookmarks-2026-11-20_12_zzzz.jsonlz4": fxFile(mozlz4(FIREFOX_JSON), "c"),
    "bookmarks-2025-12-31_3_h.jsonlz4": fxFile(mozlz4(FIREFOX_JSON), "d"),
    "bookmarks-2026-13-01.json": fxFile(Buffer.from(FX_OTHER), "bad month"),
    "bookmarks-2026-02-30.json": fxFile(Buffer.from(FX_OTHER), "bad day"),
    "bookmarks-latest.json": fxFile(Buffer.from(FX_OTHER), "no date"),
    "bookmarks-2026-11-21.json.tmp": fxFile(Buffer.from(FX_OTHER), "tmp"),
    "notes-2026-11-21.json": fxFile(Buffer.from(FX_OTHER), "wrong prefix"),
    "bookmarks-2026-11-22.json": { kind: "directory", name: "dir" },
  };
  const found = await bt.findProfiles(profileWith("copied-profile", files));
  assert.deepEqual(found.map((c) => c.label), [
    "Firefox / copied-profile / 2026-11-20 (항목 12개) · 최신",
    "Firefox / copied-profile / 2026-11-20 (항목 7개)",
    "Firefox / copied-profile / 2026-11-18",
    "Firefox / copied-profile / 2025-12-31 (항목 3개)",
  ]);
  assert.ok(found.every((c) => c.kind === "firefox"));
  assert.equal(Object.values(files).reduce((n, f) => n + (f.log ? f.log.opened : 0), 0), 0, "names only, no content read");
});

test("Firefox profile: at most five backups per profile are offered", async () => {
  const files = {};
  for (let d = 1; d <= 9; d += 1) files[`bookmarks-2026-10-0${d}.json`] = fxFile(Buffer.from(FX_OTHER), "x");
  const found = await bt.findProfiles(profileWith("P", files));
  assert.deepEqual(found.map((c) => c.when), ["2026-10-09", "2026-10-08", "2026-10-07", "2026-10-06", "2026-10-05"]);
});

test("Firefox Profiles folder: each named child profile lists its own backups; others and Chromium rules are untouched", async () => {
  const newest = fxFile(mozlz4(FIREFOX_JSON), "n");
  const older = fxFile(Buffer.from(FX_OTHER), "o");
  const root = fakeDir("Profiles", { children: {
    "x9y8.default-release": profileWith("x9y8.default-release", { "bookmarks-2026-11-20_3_h.jsonlz4": newest }),
    "a1b2.work": profileWith("a1b2.work", { "bookmarks-2026-11-19.json": older, "bookmarks-2026-11-01.json": older }),
    "empty.profile": profileWith("empty.profile", { "bookmarks-latest.json": older }),
    "no-backups": fakeDir("no-backups"),
    "profiles.ini": { kind: "file", name: "profiles.ini" },
  } });
  let options;
  const p = page(sample(), { picker: async (o) => { options = o; return root; } });
  await p.nodes["profile-find"].click();
  assert.deepEqual(options, { mode: "read" });
  assert.deepEqual(labelsOf(p), [
    "Firefox / a1b2.work / 2026-11-19 · 최신",
    "Firefox / a1b2.work / 2026-11-01",
    "Firefox / x9y8.default-release / 2026-11-20 (항목 3개) · 최신",
  ]);
  assert.equal(newest.log.opened + older.log.opened, 0);
  assert.equal(p.reads(), 0);
  assert.equal(p.nodes.preview.hidden, true);
  p.nodes["profile-list"].value = "2";
  await p.nodes["profile-list"].fire("change");
  await p.nodes["profile-preview"].click();
  assert.equal(newest.log.opened, 1);
  assert.equal(older.log.opened, 0, "only the chosen backup is read");
  assert.deepEqual(p.created, []);
  assert.match(p.nodes.summary.textContent, /Firefox 북마크 백업 파일 \[Firefox \/ x9y8\.default-release \/ 2026-11-20 \(항목 3개\) · 최신\]: 폴더 3개, 북마크 3개/);
  await p.nodes.confirm.click();
  assert.equal(p.created[0].parentId, "1");
  assert.equal(p.created.length, 1 + 3 + 3);
});

test("Firefox profile: an unreadable newest backup fails with its date, keeps the earlier preview, and an older one is chosen explicitly", async () => {
  const broken = mozlz4(FIREFOX_JSON); broken.writeUInt32LE(broken.readUInt32LE(8) + 1, 8);
  const brokenFile = fxFile(broken, "broken");
  const goodFile = fxFile(Buffer.from(FX_OTHER), "good");
  const dir = profileWith("Copy", { "bookmarks-2026-11-20_5_h.jsonlz4": brokenFile, "bookmarks-2026-11-10.json": goodFile });
  const p = page(sample(), { picker: async () => dir });
  await pick(p, HTML);
  const summary = p.nodes.summary.textContent;
  await p.nodes["profile-find"].click();
  assert.deepEqual(labelsOf(p), ["Firefox / Copy / 2026-11-20 (항목 5개) · 최신", "Firefox / Copy / 2026-11-10"]);
  p.nodes["profile-list"].value = "0";
  await p.nodes["profile-preview"].click();
  assert.match(p.nodes.status.textContent, /2026-11-20/);
  assert.match(p.nodes.status.textContent, /손상/);
  assert.match(p.nodes.status.textContent, /다른 날짜의 백업을 직접 선택/);
  assert.notEqual(p.nodes.status.getAttribute("data-error"), null);
  assert.equal(p.nodes.summary.textContent, summary, "earlier preview untouched");
  assert.equal(goodFile.log.opened, 0, "no silent fallback to the older backup");
  assert.deepEqual(p.created, []);
  p.nodes["profile-list"].value = "1";
  await p.nodes["profile-preview"].click();
  assert.equal(goodFile.log.opened, 1);
  assert.match(p.nodes.summary.textContent, /\[Firefox \/ Copy \/ 2026-11-10\]: 폴더 1개, 북마크 1개/);
  assert.equal(p.nodes.status.getAttribute("data-error"), null);
  assert.deepEqual(p.created, [], "still nothing written before confirm");
});

test("Firefox profile: wrong-format, oversized and unopenable backups are rejected with the date and never imported", async () => {
  const cases = [
    [fxFile(Buffer.from(CHROMIUM), "chromium json in a backup"), /형식이 아닙니다/],
    [fxFile(Buffer.from("{broken"), "broken json"), /Firefox/],
    [{ kind: "file", name: "big", getFile: async () => ({ size: 6 * 1024 * 1024, arrayBuffer: async () => new ArrayBuffer(0) }) }, /너무 큽니다/],
    [{ kind: "file", name: "gone", getFile: async () => { throw new Error("gone"); } }, /열 수 없습니다/],
  ];
  for (const [handle, message] of cases) {
    const dir = profileWith("Copy", { "bookmarks-2026-11-20.json": handle });
    const p = page(sample(), { picker: async () => dir });
    await p.nodes["profile-find"].click();
    p.nodes["profile-list"].value = "0";
    await p.nodes["profile-preview"].click();
    assert.match(p.nodes.status.textContent, message);
    assert.match(p.nodes.status.textContent, /2026-11-20/);
    assert.equal(p.nodes.preview.hidden, true);
    assert.equal(p.nodes.confirm.disabled, true);
    assert.deepEqual(p.created, []);
  }
  const none = page(sample(), { picker: async () => profileWith("Copy", { "bookmarks-latest.json": fxFile(Buffer.from(FX_OTHER), "x") }) });
  await none.nodes["profile-find"].click();
  assert.match(none.nodes.status.textContent, /bookmarkbackups/);
  assert.equal(none.nodes["profile-list"].children.length, 1);
});

test("Firefox profile: enumeration stays bounded and only bookmarkbackups of the chosen folder is probed", async () => {
  let consumed = 0;
  const flood = { kind: "directory", name: "bookmarkbackups", entries: async function* () {
    for (let i = 0; i < 100000; i += 1) { consumed += 1; yield [i === 0 ? "bookmarks-2026-01-01.json" : `junk${i}`, { kind: "file", name: "f" }]; }
  } };
  const found = await bt.findProfiles(fakeDir("P", { subdirs: { bookmarkbackups: flood } }));
  assert.equal(found.length, 1);
  assert.ok(consumed <= 301);
  // 100 child directories: at most 24 profiles are probed, each only for "bookmarkbackups".
  const children = {};
  const probed = [];
  for (let i = 0; i < 100; i += 1) {
    const child = fakeDir(`p${i}`, { subdirs: { bookmarkbackups: backupDir({ "bookmarks-2026-01-01.json": fxFile(Buffer.from(FX_OTHER), "x") }) } });
    const original = child.getDirectoryHandle;
    child.getDirectoryHandle = async (n) => { probed.push(`${i}:${n}`); return original(n); };
    children[`p${i}`] = child;
  }
  const many = await bt.findProfiles(fakeDir("Profiles", { children }));
  assert.equal(many.length, 24);
  assert.ok(probed.length <= 24 && probed.every((s) => s.endsWith(":bookmarkbackups")));
  let seen = 0;
  const huge = { kind: "directory", name: "Huge", getFileHandle: fakeDir("x").getFileHandle, getDirectoryHandle: fakeDir("x").getDirectoryHandle,
    entries: async function* () { for (let i = 0; i < 100000; i += 1) { seen += 1; yield [`d${i}`, { kind: "file" }]; } } };
  assert.deepEqual(await bt.findProfiles(huge), []);
  assert.ok(seen <= 302);
});

// ---- Current-window tabs -> folder ----
const tabFixture = () => {
  const queries = [];
  const list = [
    { index: 2, title: "셋째", url: "https://c.test/" },
    { index: 0, title: "첫째", url: "https://a.test/?x=1" },
    { index: 1, title: "시크릿", url: "https://private.test/", incognito: true },
    { index: 3, title: "내부", url: "chrome://settings" },
    { index: 4, title: "파일", url: "file:///C:/x.txt" },
    { index: 5, title: "", url: "http://d.test/path" },
  ];
  return { queries, tabs: { query: async (q) => { queries.push(q); return list; } } };
};

test("tab save: nothing is read before the click, the check only previews, cancel changes nothing", async () => {
  const f = tabFixture();
  const p = page(sample(), { tabs: f.tabs });
  assert.equal(f.queries.length, 0);
  assert.equal(p.reads(), 0);
  assert.equal(p.nodes["tabs-panel"].hidden, true);
  assert.equal(p.nodes["tabs-confirm"].disabled, true);
  await p.nodes["tabs-load"].click();
  assert.deepEqual(f.queries, [{ currentWindow: true }]);
  assert.deepEqual(p.created, []);
  assert.equal(p.nodes["tabs-panel"].hidden, false);
  assert.match(p.nodes["tabs-summary"].textContent, /탭 3개를 새 폴더 "탭 모음 \(2026-11-20\)"/);
  assert.match(p.nodes["tabs-notice"].textContent, /시크릿 탭 1개/);
  assert.equal(p.nodes["tabs-confirm"].disabled, false);
  p.nodes["tabs-name"].value = "내 폴더";
  await p.nodes["tabs-name"].fire("input");
  assert.match(p.nodes["tabs-summary"].textContent, /"내 폴더"/);
  await p.nodes["tabs-cancel"].click();
  assert.deepEqual(p.created, []);
  assert.equal(p.nodes["tabs-panel"].hidden, true);
  assert.match(p.nodes.status.textContent, /취소/);
  await p.nodes["tabs-confirm"].click();
  assert.deepEqual(p.created, []);
});

test("tab save: only ordinary web tabs of the current window are saved in tab order, once", async () => {
  const f = tabFixture();
  const p = page(sample(), { tabs: f.tabs });
  await p.nodes["tabs-load"].click();
  p.nodes["tabs-name"].value = "저장";
  await p.nodes["tabs-name"].fire("input");
  await p.nodes["tabs-confirm"].click();
  await p.nodes["tabs-confirm"].click();
  assert.deepEqual(f.queries, [{ currentWindow: true }], "the confirmed snapshot is not re-queried");
  assert.deepEqual(p.created.map((c) => [c.parentId, c.title, c.url]), [
    ["1", "저장", undefined],
    ["100", "첫째", "https://a.test/?x=1"],
    ["100", "셋째", "https://c.test/"],
    ["100", "d.test", "http://d.test/path"],
  ]);
  assert.match(p.nodes.status.textContent, /탭 3개를 저장했습니다/);
  assert.equal(p.nodes.status.getAttribute("data-error"), null);
  assert.equal(p.nodes["tabs-panel"].hidden, true);
});

test("tab save: a mid-way failure keeps what exists, reports it and never retries or duplicates", async () => {
  const f = tabFixture();
  const p = page(sample(), { tabs: f.tabs, failAt: 2 });
  await p.nodes["tabs-load"].click();
  await p.nodes["tabs-confirm"].click();
  assert.equal(p.created.length, 2, "folder plus one bookmark, no retry");
  assert.notEqual(p.nodes.status.getAttribute("data-error"), null);
  assert.match(p.nodes.status.textContent, /탭 1개가 "탭 모음 \(2026-11-20\)" 폴더에 만들어졌고, 지우지 않고/);
  assert.match(p.nodes.status.textContent, /자동으로 다시 시도하지 않습니다/);
  assert.equal(p.nodes["tabs-panel"].hidden, true);
  assert.equal(p.nodes["tabs-confirm"].disabled, true);
  await p.nodes["tabs-confirm"].click();
  assert.equal(p.created.length, 2);
});

// ---- optional source-folder choice ----
const SRC_HTML = `<DL>
  <DT><H3>가</H3><DL><DT><A HREF="https://a.test/1">a1</A><DT><A HREF="https://shared.test/">공유</A></DL>
  <DT><H3>나</H3><DL><DT><A HREF="https://b.test/1">b1</A><DT><A HREF="https://shared.test/">공유2</A><DT><H3>안쪽</H3><DL><DT><A HREF="https://b.test/2">b2</A></DL></DL>
  <DT><A HREF="https://loose.test/">낱개</A>
</DL>`;
const boxes = (p) => p.nodes["source-list"].children.map((li) => li.children[0].children[0]);
const toggle = async (box, on) => { box.checked = on; await box.fire("change"); };
const bookmarksCreated = (p) => p.created.filter((c) => c.url).map((c) => c.url);

test("source choice: entries are top-level folders plus one loose group; selecting is pure and keeps paths", () => {
  const parsed = bt.parseFile(SRC_HTML);
  const entries = bt.sourceEntries(parsed.items);
  assert.deepEqual(entries.map((e) => [e.key, e.title, e.bookmarks]), [["f0", "가", 2], ["f1", "나", 3], ["loose", "", 1]]);
  const all = bt.plan(sample(), parsed, { name: "n", skipExisting: false });
  const same = bt.plan(sample(), parsed, { name: "n", skipExisting: false, sourceKeys: entries.map((e) => e.key) });
  assert.deepEqual(same.items, all.items, "all selected equals no choice");
  const some = bt.plan(sample(), parsed, { name: "n", skipExisting: false, sourceKeys: ["f1"] });
  assert.deepEqual(some.counts, { folders: 2, bookmarks: 3 });
  assert.deepEqual(some.items[0].children.map((c) => c.title), ["b1", "공유2", "안쪽"]);
  assert.equal(some.items[0].children[2].title, "안쪽");
  assert.deepEqual(bt.plan(sample(), parsed, { name: "n", sourceKeys: [] }).counts, { folders: 0, bookmarks: 0 });
  assert.equal(parsed.items.length, 3, "parsed tree untouched");
});

test("source choice: off by default; choosing a subset limits preview, counts, duplicates and the written tree", async () => {
  const p = page(sample());
  await pick(p, SRC_HTML);
  assert.equal(p.nodes["source-box"].hidden, true);
  assert.equal(p.nodes["pick-source"].disabled, false);
  assert.match(p.nodes.summary.textContent, /폴더 3개, 북마크 6개/);
  p.nodes["pick-source"].checked = true;
  await p.nodes["pick-source"].fire("change");
  assert.equal(p.nodes["source-box"].hidden, false);
  assert.equal(boxes(p).length, 3);
  assert.ok(boxes(p).every((b) => b.checked), "everything starts selected");
  assert.match(p.nodes.summary.textContent, /폴더 3개, 북마크 6개/);
  await toggle(boxes(p)[0], false); // drop "가": "나" keeps the shared address
  assert.match(p.nodes.summary.textContent, /폴더 2개, 북마크 4개/);
  assert.deepEqual(p.nodes.rows.children.map((r) => r.textContent), ["나 (북마크 3개)", "· 안쪽 (북마크 1개)"]);
  assert.match(p.nodes["source-count"].textContent, /3개 중 2개/);
  assert.deepEqual(p.created, []);
  await p.nodes.confirm.click();
  assert.deepEqual(bookmarksCreated(p), ["https://b.test/1", "https://shared.test/", "https://b.test/2", "https://loose.test/"]);
  assert.ok(!p.created.some((c) => c.title === "가" || c.url === "https://a.test/1"));
});

test("source choice: selecting nothing cannot confirm and creates no folder", async () => {
  const p = page(sample());
  await pick(p, SRC_HTML);
  p.nodes["pick-source"].checked = true;
  await p.nodes["pick-source"].fire("change");
  await p.nodes["source-none"].click();
  assert.equal(p.nodes.confirm.disabled, true);
  assert.match(p.nodes.summary.textContent, /하나도 선택하지 않았습니다/);
  await p.nodes.confirm.click();
  assert.deepEqual(p.created, []);
  await p.nodes["source-all"].click();
  assert.equal(p.nodes.confirm.disabled, false);
  assert.match(p.nodes.summary.textContent, /폴더 3개, 북마크 6개/);
});

test("source choice: loose root bookmarks can be chosen alone and confirm re-reads the destination", async () => {
  const tree = sample();
  const p = page(tree);
  await pick(p, SRC_HTML);
  p.nodes["pick-source"].checked = true;
  await p.nodes["pick-source"].fire("change");
  await toggle(boxes(p)[0], false);
  await toggle(boxes(p)[1], false);
  assert.match(p.nodes.summary.textContent, /폴더 0개, 북마크 1개/);
  tree[0].children[0].children.push({ id: "x", title: "있음", url: "https://loose.test/" }); // appears before confirm
  await p.nodes.confirm.click();
  assert.deepEqual(p.created, [], "the now-duplicate only choice leaves nothing to write");
  assert.notEqual(p.nodes.status.getAttribute("data-error"), null);
});

test("source choice: a new file or cancel drops earlier choices", async () => {
  const p = page(sample());
  await pick(p, SRC_HTML);
  p.nodes["pick-source"].checked = true;
  await p.nodes["pick-source"].fire("change");
  await toggle(boxes(p)[0], false);
  await pick(p, SRC_HTML);
  assert.equal(p.nodes["pick-source"].checked, false);
  assert.equal(p.nodes["source-box"].hidden, true);
  assert.match(p.nodes.summary.textContent, /폴더 3개, 북마크 6개/);
  p.nodes["pick-source"].checked = true;
  await p.nodes["pick-source"].fire("change");
  assert.ok(boxes(p).every((b) => b.checked));
  await toggle(boxes(p)[1], false);
  await p.nodes.cancel.click();
  assert.equal(p.nodes["source-list"].children.length, 0);
  await pick(p, SRC_HTML);
  await p.nodes.confirm.click();
  assert.equal(bookmarksCreated(p).length, 6, "the choice from before cancel did not leak: everything imported");
});

test("source choice: more than one page stays selectable, bounded DOM, and the choice spans pages", async () => {
  const many = "<DL>" + Array.from({ length: 120 }, (_, i) => `<DT><H3>F${i}</H3><DL><DT><A HREF="https://m.test/${i}">m</A></DL>`).join("") + "</DL>";
  const p = page(sample());
  await pick(p, many);
  assert.equal(p.nodes["pick-source"].disabled, false);
  assert.match(p.nodes.summary.textContent, /폴더 120개, 북마크 120개/);
  p.nodes["pick-source"].checked = true;
  await p.nodes["pick-source"].fire("change");
  assert.equal(boxes(p).length, 50, "only one page of checkboxes exists");
  assert.equal(p.nodes["source-prev"].disabled, true);
  assert.equal(p.nodes["source-next"].disabled, false);
  assert.match(p.nodes["source-count"].textContent, /120개 중 120개/);
  await toggle(boxes(p)[0], false);                        // entry 0
  await p.nodes["source-next"].click();
  assert.equal(boxes(p).length, 50);
  assert.ok(boxes(p).every((b) => b.checked), "page 2 starts selected");
  await toggle(boxes(p)[0], false);                        // entry 50
  await p.nodes["source-next"].click();
  assert.equal(boxes(p).length, 20);
  assert.equal(p.nodes["source-next"].disabled, true);
  await toggle(boxes(p)[19], false);                       // entry 119
  assert.match(p.nodes["source-count"].textContent, /120개 중 117개/);
  await p.nodes["source-prev"].click();
  await p.nodes["source-prev"].click();
  assert.equal(boxes(p)[0].checked, false, "page 1 choice kept after paging");
  assert.equal(boxes(p)[1].checked, true);
  assert.match(p.nodes.summary.textContent, /폴더 117개, 북마크 117개/);
  await p.nodes.confirm.click();
  const urls = bookmarksCreated(p);
  assert.equal(urls.length, 117);
  for (const gone of ["https://m.test/0", "https://m.test/50", "https://m.test/119"]) assert.ok(!urls.includes(gone));
  assert.ok(urls.includes("https://m.test/1") && urls.includes("https://m.test/118"));
});

test("source choice: select all / none act on every page", async () => {
  const many = "<DL>" + Array.from({ length: 70 }, (_, i) => `<DT><H3>F${i}</H3><DL><DT><A HREF="https://m.test/${i}">m</A></DL>`).join("") + "</DL>";
  const p = page(sample());
  await pick(p, many);
  p.nodes["pick-source"].checked = true;
  await p.nodes["pick-source"].fire("change");
  await p.nodes["source-none"].click();
  assert.match(p.nodes["source-count"].textContent, /70개 중 0개/);
  assert.equal(p.nodes.confirm.disabled, true);
  await p.nodes["source-next"].click();
  assert.ok(boxes(p).every((b) => !b.checked));
  await toggle(boxes(p)[3], true);
  assert.match(p.nodes.summary.textContent, /폴더 1개, 북마크 1개/);
  await p.nodes["source-all"].click();
  assert.match(p.nodes["source-count"].textContent, /70개 중 70개/);
});

const PLATFORM_CHROMIUM = JSON.stringify({ roots: {
  bookmark_bar: { type: "folder", name: "북마크바", children: [
    { type: "folder", name: "A", children: [{ type: "url", name: "a", url: "https://a.test/" }] },
    { type: "folder", name: "빈", children: [] },
    { type: "url", name: "낱개", url: "https://loose.test/" },
  ] },
  other: { type: "folder", name: "기타 북마크", children: [
    { type: "folder", name: "C", children: [{ type: "url", name: "c", url: "https://c.test/" }] },
  ] },
} });

test("platform roots: Chromium user folders and per-root loose links are the choices, labelled with the root", () => {
  const parsed = bt.parseFile(PLATFORM_CHROMIUM);
  const entries = bt.sourceEntries(parsed.items);
  assert.deepEqual(entries.map((e) => [e.key, e.title, e.bookmarks, !!e.loose]), [
    ["r0:0", "북마크바 / A", 1, false],
    ["r0:1", "북마크바 / 빈", 0, false],
    ["r0:loose", "북마크바", 1, true],
    ["r1:0", "기타 북마크 / C", 1, false],
  ]);
  assert.ok(!entries.some((e) => e.title === "북마크바" && !e.loose), "the wrapper itself is not a choice");
  const all = bt.plan(sample(), parsed, { name: "n", skipExisting: false, sourceKeys: entries.map((e) => e.key) });
  assert.deepEqual(all.items, parsed.items, "choosing everything equals the whole file");
  const some = bt.plan(sample(), parsed, { name: "n", skipExisting: true, sourceKeys: ["r0:1", "r0:loose"] });
  assert.deepEqual(some.items.map((i) => i.title), ["북마크바"], "root kept as wrapper; the unchosen root is dropped");
  assert.deepEqual(some.items[0].children.map((c) => c.title), ["빈", "낱개"], "empty folder kept, A omitted");
  const other = bt.plan(sample(), parsed, { name: "n", sourceKeys: ["r1:0"] });
  assert.deepEqual(other.items.map((i) => [i.title, i.children.map((c) => c.title)]), [["기타 북마크", ["C"]]]);
  assert.equal(parsed.items[0].children.length, 3, "parsed tree untouched");
});

test("platform roots: Firefox backup roots are wrappers too, and an HTML file stays plain top-level folders", () => {
  const fx = JSON.stringify({ guid: "root________", root: "placesRoot", type: "text/x-moz-place-container", children: [
    { root: "bookmarksMenuFolder", type: "text/x-moz-place-container", title: "menu", children: [
      { type: "text/x-moz-place-container", title: "M1", children: [{ type: "text/x-moz-place", title: "m", uri: "https://m.test/" }] },
    ] },
    { root: "toolbarFolder", type: "text/x-moz-place-container", title: "toolbar", children: [
      { type: "text/x-moz-place", title: "t", uri: "https://t.test/" },
      { type: "text/x-moz-place-container", title: "T1", children: [] },
    ] },
  ] });
  const parsed = bt.parseFile(fx);
  const entries = bt.sourceEntries(parsed.items);
  assert.deepEqual(entries.map((e) => [e.key, e.title]), [
    ["r0:0", "북마크 메뉴 / M1"], ["r1:1", "북마크 도구 모음 / T1"], ["r1:loose", "북마크 도구 모음"],
  ]);
  const picked = bt.plan(sample(), parsed, { name: "n", sourceKeys: ["r1:1"] });
  assert.deepEqual(picked.items.map((i) => [i.title, i.children.map((c) => c.title)]), [["북마크 도구 모음", ["T1"]]]);
  assert.deepEqual(bt.sourceEntries(bt.parseFile(SRC_HTML).items).map((e) => e.key), ["f0", "f1", "loose"]);
});

test("platform roots: the UI offers user folders and writes the root wrapper with only what was chosen", async () => {
  const p = page(sample());
  await pick(p, PLATFORM_CHROMIUM);
  p.nodes["pick-source"].checked = true;
  await p.nodes["pick-source"].fire("change");
  assert.equal(boxes(p).length, 4);
  await toggle(boxes(p)[0], false);  // drop 북마크바 / A
  await toggle(boxes(p)[3], false);  // drop 기타 북마크 / C: the whole root disappears
  assert.deepEqual(p.created, []);
  await p.nodes.confirm.click();
  assert.deepEqual(p.created.slice(1).map((c) => c.title), ["북마크바", "빈", "낱개"]);
  assert.equal(p.created[2].parentId, "101","the empty folder sits inside the 북마크바 wrapper");
  assert.deepEqual(bookmarksCreated(p), ["https://loose.test/"]);
});

test("the page has no network, HTML-injection sink or remote content", () => {
  const dir = path.join(__dirname, "../../cef-host/extension");
  const js = ["bookmark-transfer.js", "safari-bookmark-plist.js"]
    .map((name) => fs.readFileSync(path.join(dir, name), "utf8"))
    .join("\n");
  const html = fs.readFileSync(path.join(dir, "bookmark-transfer.html"), "utf8");
  assert.ok(!/\bfetch\s*\(|XMLHttpRequest|WebSocket|sendBeacon|innerHTML|insertAdjacentHTML|DOMParser|eval\s*\(/.test(js));
  assert.ok(!/(?:src|href)="https?:/.test(html));
  assert.ok(!/<script(?![^>]*\bsrc=)/.test(html), "no inline scripts");
  assert.match(html, /<script src="safari-bookmark-plist\.js"><\/script>\s*<script src="bookmark-transfer\.js">/);
  const manifest = JSON.parse(fs.readFileSync(path.join(dir, "manifest.json"), "utf8"));
  assert.ok(manifest.permissions.includes("bookmarks"));
});
