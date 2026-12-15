"use strict";

const { test } = require("node:test");
const assert = require("node:assert/strict");
const path = require("node:path");
const D = require("./fake-dom.cjs");

const extSettings = require(path.join(__dirname, "../../cef-host/extension/extensions-settings.js"));
const { createNaruApi } = require("../../cef-host/extension/naru-api.js");

const flush = () => new Promise((r) => setTimeout(r, 0));

test("extensions-settings: CWS install, local .crx/unpacked routing, CWS update check, and pin/remove", async () => {
  const doc = D.makeDoc();
  const sent = [];
  const sampleId = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
  const localId = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

  const state = {
    extensions: [
      {
        id: sampleId,
        name: "Store Helper",
        version: "1.0.0",
        description: "CWS extension",
        enabled: true,
        pinned: false,
        popup_path: "popup.html",
        user_shortcut: "",
        source: "cws",
      },
    ],
  };

  const api = {
    extensions: async (payload) => {
      sent.push(payload);
      if (payload.action === "install_cws") {
        return { ok: true, cws_url: "https://chromewebstore.google.com/", extensions: state.extensions };
      }
      if (payload.action === "install_crx_file" || payload.action === "add_unpacked") {
        state.extensions.push({
          id: localId,
          name: "Local Ext",
          version: "2.0.0",
          description: "",
          enabled: true,
          pinned: false,
          user_shortcut: "",
          source: payload.action === "install_crx_file" ? "crx_file" : "unpacked",
        });
        return { ok: true, extensions: state.extensions };
      }
      if (payload.action === "update_cws") {
        return {
          ok: true,
          up_to_date: true,
          restart_required_note: "이미 최신 버전입니다.",
          extensions: state.extensions,
        };
      }
      if (payload.action === "remove") {
        state.extensions = state.extensions.filter((e) => e.id !== payload.id);
        return { ok: true, extensions: state.extensions };
      }
      return { ok: true, cws_url: "http://insecure.example/", extensions: state.extensions };
    },
  };

  const chrome = D.fakeChrome();
  const win = D.fakeWin();
  const panel = extSettings.create(doc, { api, chrome, win });
  doc.app.appendChild(panel.el);
  panel.load();
  await flush();

  assert.equal(sent[0].action, "list");
  assert.equal(D.byRole(doc.app, "ext-update-cws").length, 1);

  // Rejects insecure cws_url override from non-https response
  await D.one(doc.app, "ext-open-cws").click();
  assert.deepEqual(win.opened, [{ url: "https://chromewebstore.google.com/", target: "_blank", features: "noopener" }]);
  assert.deepEqual(chrome.log.created, []);

  // CWS install
  const cwsInput = D.one(doc.app, "ext-cws-input");
  cwsInput.value = `https://chromewebstore.google.com/detail/helper/${sampleId}`;
  await D.one(doc.app, "ext-install-cws").click();
  await flush();
  assert.deepEqual(sent.at(-1), {
    action: "install_cws",
    id_or_url: `https://chromewebstore.google.com/detail/helper/${sampleId}`,
  });
  assert.equal(cwsInput.value, "");

  // Local .crx file auto-routing
  const pathInput = D.one(doc.app, "ext-unpacked-path");
  pathInput.value = "C:\\Extensions\\plugin.crx";
  await D.one(doc.app, "ext-add-unpacked").click();
  await flush();
  assert.deepEqual(sent.at(-1), { action: "install_crx_file", path: "C:\\Extensions\\plugin.crx" });
  assert.equal(pathInput.value, "");

  // Update CWS check (only CWS card has update button, not crx_file)
  assert.equal(D.byRole(doc.app, "ext-update-cws").length, 1);
  await D.one(doc.app, "ext-update-cws").click();
  await flush();
  assert.deepEqual(sent.at(-1), { action: "update_cws", id: sampleId });
  assert.ok(D.one(doc.app, "extensions-status").textContent.includes("최신 버전"));

  // Remove
  await D.byRole(doc.app, "ext-remove")[0].click();
  await flush();
  assert.deepEqual(sent.at(-1), { action: "remove", id: sampleId });

  // Transport rejection displays error rather than sticking in busy state
  const origExt = api.extensions;
  api.extensions = async () => { throw new Error("통신 실패"); };
  await D.one(doc.app, "ext-remove").click();
  await flush();
  assert.equal(D.one(doc.app, "extensions-status").textContent, "확장 프로그램 작업 중 통신 오류가 발생했습니다.");
  api.extensions = origExt;
});

test("extension shortcuts keep unsupported rows visible and restore bindings on host refusal", async () => {
  const doc = D.makeDoc();
  const createElement = doc.createElement;
  doc.createElement = (tag) => {
    const node = createElement(tag);
    const setAttribute = node.setAttribute.bind(node);
    node.setAttribute = (name, value) => {
      setAttribute(name, value);
      if (tag === "input" && name === "value") node.value = String(value);
    };
    return node;
  };
  const enabledId = "a".repeat(32);
  const disabledId = "b".repeat(32);
  const previous = "Alt+Shift+E";
  const unsupported = "이 확장은 기본 팝업이 없어 나루에서 실행 단축키를 지원하지 않습니다.";
  const extensions = [
    { id: enabledId, name: "Popup", source: "unpacked", supports_action_shortcut: true, user_shortcut: previous },
    { id: disabledId, name: "No Popup", source: "unpacked", supports_action_shortcut: false, user_shortcut: previous },
  ];
  const requests = [];
  let error = "shortcut_conflict";
  const api = createNaruApi({ fetch: async (url, init) => {
    const body = JSON.parse(init.body);
    requests.push([url, init.method, body]);
    if (body.action === "list") return Response.json({ ok: true, extensions });
    if (error) return Response.json({ ok: false, error }, { status: 409 });
    return Response.json({ ok: true, extensions: [{ ...extensions[0], user_shortcut: body.shortcut }, extensions[1]] });
  } });
  const panel = extSettings.create(doc, { api, win: D.fakeWin() });
  doc.app.appendChild(panel.el);
  panel.load();
  await flush();
  const control = (role, id) => D.byRole(panel.el, role).find((node) => node.getAttribute("data-ext-id") === id);
  const disabledInput = control("ext-shortcut-input", disabledId);
  const disabledSave = control("ext-save-shortcut", disabledId);
  const disabledCard = D.all(panel.el, (node) => node.className === "ui-card" && node.contains(disabledInput))[0];
  assert.equal(disabledCard.hidden, false);
  assert.match(D.text(disabledCard), /No Popup/);
  assert.ok(D.all(disabledCard, (node) => !node.hidden && node.textContent === unsupported).length);
  assert.equal(disabledInput.disabled, true);
  assert.equal(disabledInput.value, "");
  assert.equal(disabledSave.disabled, true);
  disabledInput.value = "Alt+Shift+N";
  await disabledSave.click();
  assert.deepEqual(requests.map(([, , body]) => body), [{ action: "list" }]);

  const input = control("ext-shortcut-input", enabledId);
  const save = control("ext-save-shortcut", enabledId);
  const card = D.all(panel.el, (node) => node.className === "ui-card" && node.contains(input))[0];
  const alert = D.one(card, "ext-shortcut-error");
  assert.equal(input.value, previous);
  assert.equal(alert.hidden, true);
  assert.equal(alert.getAttribute("role"), "alert");
  const status = D.one(panel.el, "extensions-status");
  const listStatus = status.textContent;
  for (const [code, message] of [["shortcut_conflict", "이미 사용 중인 단축키입니다."], ["unsupported_action", unsupported]]) {
    error = code;
    input.value = "Alt+Shift+N";
    await save.click();
    assert.equal(input.value, previous);
    assert.equal(input.disabled, false);
    assert.equal(save.disabled, false);
    assert.equal(alert.textContent, message);
    assert.equal(alert.hidden, false);
    assert.equal(status.textContent, listStatus);
  }
  error = null;
  input.value = "Alt+Shift+N";
  await save.click();
  const updated = control("ext-shortcut-input", enabledId);
  assert.equal(updated.value, "Alt+Shift+N");
  const updatedCard = D.all(panel.el, (node) => node.className === "ui-card" && node.contains(updated))[0];
  assert.equal(D.one(updatedCard, "ext-shortcut-error").hidden, true);
  assert.deepEqual(requests, [
    ["https://naru-api.localhost/v1/extensions", "POST", { action: "list" }],
    ...Array.from({ length: 3 }, () => [
      "https://naru-api.localhost/v1/extensions", "POST", { action: "set_shortcut", id: enabledId, shortcut: "Alt+Shift+N" },
    ]),
  ]);
});

test("standalone #extensions route renders extensions panel without Devices links", () => {
  const { root, doc, page } = D.mountSettings({ hash: "#extensions" });
  const extPanel = D.one(root, "extensions-panel");
  assert.notEqual(doc.activeElement, extPanel);
  assert.equal(D.all(root, (node) => node.tagName === "H2" && node.textContent === "확장 프로그램").length, 1);
  assert.equal(D.all(extPanel, (node) => node.tagName === "H3").length, 0);
  assert.equal(D.all(root, (node) => node.tagName === "A" && node.getAttribute("href") === "device-management.html").length, 0);
  page.dispose();
});
