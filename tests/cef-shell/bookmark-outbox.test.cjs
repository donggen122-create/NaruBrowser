"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const { randomUUID } = require("node:crypto");
const D = require("./fake-dom.cjs");
const sync = require("../../cef-host/extension/cloud-sync.js");

const TYPE = "naru_bookmark_outbox";
const endpoint = "https://sync.example.test";
const token = `my-device.${"Q".repeat(43)}`;
const target = { endpoint, account_id: "account", object_id: "notes" };
const link = { id: "lead", title: "내 <북마크>", url: "https://example.test/start?query=1#full" };
const nested = { id: "child", title: "하위 링크", url: "https://example.test/nested?query=2#end" };
const reply = (status, body) => ({ ok: true, status, body });
const job = (state, overrides = {}) => ({ ...target, job_id: randomUUID(), action: "upload", expected_version: 0, state, ...overrides });

function host(initial = []) {
  const jobs = initial.slice();
  const commands = [];
  const source = { jobs, commands, offline: true, uploaded: null, dropEnqueueReply: false };
  source.command = async (cmd) => {
    commands.push(structuredClone(cmd));
    if (cmd.type === TYPE) {
      if (cmd.operation === "enqueue") {
        const { job_id, endpoint, account_id, object_id, action, expected_version, value } = cmd;
        if (!jobs.some((job) => job.job_id === job_id)) {
          jobs.push({ job_id, endpoint, account_id, object_id, action, expected_version, state: "pending", title: value?.title });
        }
        if (source.dropEnqueueReply) return { ok: false, error: `응답 유실 ${cmd.token}` };
      }
      if (cmd.operation === "remove") jobs.splice(jobs.findIndex((job) => job.job_id === cmd.job_id), 1);
      return { ok: true, jobs: structuredClone(jobs) };
    }
    if (source.offline) return { ok: false, error: "offline" };
    if (cmd.operation === "object_get") {
      return source.uploaded ? reply(200, { ...source.uploaded, id: cmd.object_id, deleted: false }) : reply(404, {});
    }
    throw new Error(`unknown operation ${cmd.operation}`);
  };
  return source;
}

async function page(source) {
  const doc = D.makeDoc();
  const win = D.fakeWin();
  win.crypto = { randomUUID };
  const ids = [
    "endpoint", "account", "object", "token", "bookmarks", "upload", "read", "save", "local-address", "remote-summary", "remote-address",
    "conflict", "conflict-note", "status", "folders", "folder-summary", "folder-upload", "folder-import", "copies-list", "copies", "copies-more",
    "copies-summary", "delete", "delete-confirm", "delete-note", "delete-yes", "delete-no", "outbox-bookmark", "outbox-folder", "outbox-delete",
    "outbox-preview", "outbox-preview-title", "outbox-preview-target", "outbox-preview-version", "outbox-preview-content", "outbox-preview-excluded",
    "outbox-confirm", "outbox-cancel", "outbox-refresh", "outbox-status", "outbox-list",
  ];
  const ui = Object.fromEntries(ids.map((id) => [id, doc.createElement("div")]));
  doc.getElementById = (id) => ui[id.slice("sync-".length)];
  for (const name of ["bookmarks", "folders", "copies"]) {
    Object.defineProperty(ui[name], "firstChild", { get: () => ui[name].children[0] });
  }
  const bar = { id: "bar", title: "북마크바", folderType: "bookmarks-bar", children: [structuredClone(link), {
    id: "research", title: "연구", children: [{ id: "sub", title: "하위 폴더", children: [structuredClone(nested)] }, {
      id: "bad", title: "제외 주소", url: "file:///private",
    }],
  }] };
  await sync.mount({ doc, win, api: { command: source.command }, bookmarksApi: { getTree: async () => [{ id: "root", children: [bar] }] } });
  const fill = async (fields = target) => {
    ui.endpoint.value = fields.endpoint;
    ui.account.value = fields.account_id;
    ui.object.value = fields.object_id;
    ui.token.value = token;
    await ui.token.fire("input");
  };
  const bookmark = async () => { ui.bookmarks.value = "0"; await ui.bookmarks.fire("change"); };
  const folder = async () => { ui.folders.value = "1"; await ui.folders.fire("change"); };
  return { ui, doc, win, bar, fill, bookmark, folder };
}

function operations(source) { return source.commands.map((cmd) => cmd.operation); }

test("offline bookmark scheduling loads only local jobs and previews exact destination and content before enqueue", async () => {
  const s = host();
  const p = await page(s);
  const { ui } = p;
  assert.deepEqual(s.commands, [{ type: TYPE, operation: "list" }]);
  assert.equal(ui["outbox-bookmark"].disabled, true);
  await p.fill();
  await p.bookmark();
  assert.equal(ui["outbox-bookmark"].disabled, false);
  await ui["outbox-bookmark"].click();
  assert.equal(ui["outbox-preview"].hidden, false);
  assert.equal(p.doc.activeElement, ui["outbox-preview-title"]);
  assert.match(ui["outbox-preview-target"].textContent, /sync\.example\.test.*계정 account.*객체 notes/);
  assert.match(ui["outbox-preview-version"].textContent, /예상 버전 0.*새 객체로만/);
  assert.equal(D.text(ui["outbox-preview-content"]), `${link.title}\n${link.url}`);
  assert.deepEqual(operations(s), ["list"]);
  await ui["outbox-confirm"].click();
  const job_id = s.commands.at(-1).job_id;
  assert.match(job_id, /^[a-z0-9-]{36}$/);
  assert.deepEqual(s.commands.at(-1), {
    type: TYPE, operation: "enqueue", job_id, ...target, token, action: "upload", expected_version: 0,
    value: { kind: "naru_bookmark_v1", title: link.title, url: link.url },
  });
  assert.equal(ui["outbox-preview"].hidden, true);
  assert.deepEqual(ui["outbox-preview-content"].children, []);
  assert.equal(ui["outbox-list"].children[0].getAttribute("data-outbox-state"), "pending");
  assert.equal(ui["outbox-list"].children[0].getAttribute("data-outbox-object"), "notes");
  assert.equal(D.text(ui["outbox-list"]).includes(token), false);
  assert.deepEqual(operations(s), ["list", "enqueue"]);
});

test("folder preview includes nested order, full addresses, and exclusion count and queues the read version offline", async () => {
  const s = host();
  const p = await page(s);
  const { ui } = p;
  const expected = { kind: "naru_bookmark_folder_v1", title: "연구", children: [{ type: "folder", title: "하위 폴더", children: [{
    type: "bookmark", title: nested.title, url: nested.url,
  }] }] };
  s.offline = false;
  s.uploaded = { version: 5, value: expected };
  await p.fill();
  await p.folder();
  await ui.read.click();
  s.offline = true;
  await ui["outbox-folder"].click();
  assert.equal(D.text(ui["outbox-preview-content"]), `연구\n하위 폴더\n${nested.title}\n${nested.url}`);
  assert.equal(ui["outbox-preview-excluded"].hidden, false);
  assert.match(ui["outbox-preview-excluded"].textContent, /주소 1개/);
  assert.match(ui["outbox-preview-version"].textContent, /예상 버전 5/);
  assert.deepEqual(operations(s), ["list", "object_get"]);
  await ui["outbox-confirm"].click();
  const { value, expected_version, action } = s.commands.at(-1);
  assert.deepEqual({ value, expected_version, action }, { value: expected, expected_version: 5, action: "upload" });
});

test("offline delete requires a read copy and separate confirmation, with a version but no content in the command", async () => {
  const s = host();
  const p = await page(s);
  const { ui } = p;
  await p.fill();
  await ui["outbox-delete"].click();
  assert.deepEqual(operations(s), ["list"]);
  s.offline = false;
  await ui.read.click();
  assert.equal(ui["outbox-delete"].disabled, true, "a confirmed missing copy cannot be deleted");
  s.uploaded = { version: 6, value: { kind: "naru_bookmark_v1", title: link.title, url: link.url } };
  await ui.read.click();
  s.offline = true;
  await ui["outbox-delete"].click();
  assert.match(ui["outbox-preview-title"].textContent, /삭제하도록 예약/);
  assert.match(ui["outbox-preview-version"].textContent, /예상 버전 6/);
  assert.equal(D.text(ui["outbox-preview-content"]), `${link.title}\n${link.url}`);
  assert.deepEqual(operations(s), ["list", "object_get", "object_get"]);
  await ui["outbox-confirm"].click();
  assert.deepEqual(s.commands.at(-1), { type: TYPE, operation: "enqueue", job_id: s.commands.at(-1).job_id,
    ...target, token, action: "delete", expected_version: 6 });
  assert.equal(ui["outbox-list"].children.length, 1);
  assert.equal(ui["outbox-list"].children[0].getAttribute("data-outbox-state"), "pending");
});

test("input edits, bookmark changes, cancel, and pagehide invalidate the pending preview", async () => {
  const s = host();
  const p = await page(s);
  const { ui } = p;
  await p.fill();
  await p.bookmark();
  await ui["outbox-bookmark"].click();
  ui.object.value = "different";
  await ui.object.fire("input");
  assert.equal(ui["outbox-preview"].hidden, true);
  await ui["outbox-confirm"].click();
  await ui["outbox-bookmark"].click();
  await ui["outbox-cancel"].click();
  await ui["outbox-confirm"].click();
  await ui["outbox-bookmark"].click();
  p.bar.children[0].title = "편집한 제목";
  await ui["outbox-confirm"].click();
  assert.equal(ui["outbox-preview"].hidden, true);
  assert.match(ui["outbox-status"].textContent, /북마크가 바뀌었습니다/);
  await p.folder();
  await ui["outbox-folder"].click();
  p.win.listeners.pagehide[0]({});
  assert.equal(ui.token.value, "");
  assert.equal(ui["outbox-preview"].hidden, true);
  await ui["outbox-confirm"].click();
  assert.deepEqual(operations(s), ["list"]);
});

test("an uncertain enqueue offers only the same UUID and content and a local list can confirm it", async () => {
  const s = host();
  s.dropEnqueueReply = true;
  const p = await page(s);
  const { ui } = p;
  await p.fill();
  await p.bookmark();
  await ui["outbox-bookmark"].click();
  await ui["outbox-confirm"].click();
  assert.match(ui["outbox-status"].textContent, /예약 결과를 확인하지 못했습니다/);
  assert.equal(ui["outbox-status"].textContent.includes(token), false);
  assert.equal(ui["outbox-preview"].hidden, false);
  assert.match(ui["outbox-confirm"].textContent, /같은 예약/);
  await ui["outbox-bookmark"].click();
  await ui["outbox-confirm"].click();
  assert.deepEqual(s.commands[1], s.commands[2]);
  assert.equal(s.jobs.length, 1);
  await ui["outbox-refresh"].click();
  assert.deepEqual(s.commands[3], { type: TYPE, operation: "list" });
  assert.match(ui["outbox-status"].textContent, /등록된 것을 확인했습니다/);
  assert.equal(ui["outbox-preview"].hidden, true);
  assert.equal(ui["outbox-list"].children.length, 1);
});

test("reopened offline queue distinguishes states and sends only job IDs for retry and removal", async () => {
  const states = ["pending", "sending", "sent", "conflict", "unauthorized", "failed"];
  const jobs = states.map((state) => job(state, { object_id: `id-${state}`, title: `title-${state}` }));
  const s = host(jobs);
  const { ui } = await page(s);
  const rows = ui["outbox-list"].children;
  const find = (row, action) => D.all(row, (el) => el.getAttribute(`data-outbox-${action}`))[0];
  assert.deepEqual(rows.map((row) => row.getAttribute("data-outbox-state")), states);
  assert.match(D.text(rows[2]), /완료/);
  assert.match(D.text(rows[3]), /버전 충돌/);
  assert.match(D.text(rows[3]), /최신 버전을 다시 읽고/);
  assert.equal(find(rows[1], "remove"), undefined);
  assert.equal(find(rows[3], "retry"), undefined);
  assert.equal(ui.token.value, "");
  await find(rows[0], "retry").click();
  await find(rows[0], "remove").click();
  const sent = rows.find((row) => row.getAttribute("data-outbox-state") === "sent");
  assert.equal(find(sent, "remove").textContent, "기록 지우기");
  await find(sent, "remove").click();
  assert.deepEqual(s.commands, [
    { type: TYPE, operation: "list" }, { type: TYPE, operation: "retry", job_id: jobs[0].job_id },
    { type: TYPE, operation: "remove", job_id: jobs[0].job_id }, { type: TYPE, operation: "remove", job_id: jobs[2].job_id },
  ]);
});
