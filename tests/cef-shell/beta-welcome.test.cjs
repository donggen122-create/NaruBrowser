"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const D = require("./fake-dom.cjs");
const welcome = require("../../cef-host/extension/beta-welcome.js");

function browser({ fresh = true, values = new Map(), search = "" } = {}) {
  const doc = D.makeDoc();
  const win = D.fakeWin();
  win.location.search = search;
  win.localStorage = {
    getItem: (key) => values.get(key) ?? null,
    setItem: (key, value) => values.set(key, value),
  };
  const requests = [];
  const api = async (...args) => {
    requests.push(args);
    return { status: 200, json: { ok: true, fresh_profile: fresh } };
  };
  return { doc, win, api, values, requests };
}

const provider = (connected) => ({ provider: "openai-codex", available: true, connected });
function state({ connected = false, busy = false, loaded = true } = {}) {
  return { loaded, ai: { providers: [provider(connected)], login_busy: busy } };
}

test("a fresh, visible profile is offered the guide once and can continue searching", async () => {
  const env = browser();
  env.doc.visibilityState = "hidden";
  const start = welcome.start(env);
  await start.ready;
  await start.render(state());
  assert.equal(start.el.hidden, true);
  assert.equal(env.values.has(welcome.KEY), false);

  env.doc.visibilityState = "visible";
  await env.doc.fire("visibilitychange");
  assert.equal(start.el.hidden, false);
  assert.equal(env.values.get(welcome.KEY), "shown");
  const anotherTab = welcome.start(browser({ values: env.values }));
  await anotherTab.ready;
  await anotherTab.render(state());
  assert.equal(anotherTab.el.hidden, true);

  await D.one(start.el, "beta-welcome-later").click();
  assert.equal(start.el.hidden, true);
  assert.equal(env.values.get(welcome.KEY), "dismissed");
  assert.deepEqual(env.requests, [["GET", "/v1/ping"]]);
  assert.equal(env.win.location.href, "");
  assert.deepEqual(env.win.opened, []);
});

test("existing profiles and already connected model accounts get no first-run offer", async () => {
  const upgraded = browser({ fresh: false });
  const previous = welcome.start(upgraded);
  await previous.ready;
  await previous.render(state());
  assert.equal(previous.el.hidden, true);
  assert.equal(upgraded.values.size, 0);

  const env = browser();
  const start = welcome.start(env);
  await start.ready;
  await start.render(state({ loaded: false }));
  assert.equal(start.el.hidden, true);
  await start.render(state({ connected: true }));
  await start.render(state());
  assert.equal(start.el.hidden, true);
  assert.equal(env.values.get(welcome.KEY), "connected");
});

test("the connection action leads to real settings and success offers an explicit next step", async () => {
  const env = browser();
  const start = welcome.start(env);
  await start.ready;
  await start.render(state());
  const connect = D.one(start.el, "beta-welcome-connect");
  const next = new URL(connect.getAttribute("href"), "https://naru.test/newtab.html");
  assert.equal(next.pathname, "/settings.html");
  assert.equal(next.hash, "#accounts");
  assert.equal(env.values.get(welcome.KEY), "shown");
  await connect.click();
  assert.equal(env.values.get(welcome.KEY), "connecting");
  assert.equal(start.el.hidden, true);

  const settings = browser({ values: env.values, search: next.search });
  const guide = welcome.accounts(settings);
  const flow = D.one(guide.el, "beta-account-flow");
  const message = D.one(guide.el, "beta-account-status");
  const chat = D.one(guide.el, "beta-account-chat");
  guide.render(state());
  assert.equal(flow.hidden, false);
  assert.equal(chat.hidden, true);
  guide.render(state({ busy: true }));
  assert.match(message.textContent, /인증을 마치면/);
  guide.render(state());
  assert.match(message.textContent, /연결 버튼/);
  assert.equal(env.values.get(welcome.KEY), "connecting");
  guide.render(state({ connected: true }));
  assert.equal(chat.hidden, false);
  assert.match(message.textContent, /모델 계정이 연결되었습니다/);
  assert.equal(chat.getAttribute("href"), "conversation.html");
  assert.equal(env.values.get(welcome.KEY), "connected");
  assert.deepEqual(settings.requests, []);
  assert.equal(settings.win.location.href, "");
  assert.deepEqual(settings.win.opened, []);

  const ordinarySettings = welcome.accounts(browser({ values: env.values }));
  ordinarySettings.render(state({ connected: true }));
  assert.equal(D.one(ordinarySettings.el, "beta-account-flow").hidden, true);
  const note = D.one(ordinarySettings.el, "beta-account-note");
  assert.match(D.text(note), /나루 서버 계정/);
  assert.equal(note.children[0].getAttribute("href"), "#devices");
});


test("mounted welcome shares provider state for its history entry and leaves sign-in to the account button", async () => {
  const { PAGES } = require("../../cef-host/extension/pages.js");
  const signIns = (api) => api.commands.filter((command) => command.type === "ai_connect");
  const first = browser();
  const firstApi = Object.assign(first.api, D.fakeApi());
  PAGES.newtab({ ...first, api: firstApi, chrome: D.fakeChrome() });
  firstApi.push(D.sampleAi({ providers: [provider(false)] }));
  await new Promise((resolve) => setImmediate(resolve));
  const offer = D.one(first.doc.app, "beta-welcome");
  assert.equal(offer.hidden, false);
  const link = D.one(offer, "beta-welcome-connect");
  const { search, hash } = new URL(link.getAttribute("href"), "https://naru.test/newtab.html");
  await link.click();
  assert.deepEqual(signIns(firstApi), []);

  const { root, api, chrome, win, page, fire, replaced } = D.mountSettings({ hash, search, storage: first.values });
  assert.deepEqual(replaced, ["settings.html#models/providers"]);
  assert.equal(win.location.search, "");
  assert.equal(win.location.hash, "#models/providers");
  assert.equal(win.history.state.betaWelcome, true);
  assert.equal(api.subscribers.size, 2);
  assert.equal([...api.subscribers].filter(({ onConn }) => typeof onConn === "function").length, 1);
  const accountButton = D.one(root, "connect-openai-codex");
  const guide = D.one(root, "beta-account-flow");
  const message = D.one(guide, "beta-account-status");
  const chat = D.one(guide, "beta-account-chat");
  assert.equal(guide.hidden, false);
  assert.equal(chat.hidden, true);
  assert.match(message.textContent, /확인하는 중/);
  await guide.click();
  assert.deepEqual(signIns(api), []);

  api.push(D.sampleAi({ providers: [provider(false)] }), 2);
  assert.equal(accountButton.disabled, false);
  assert.match(message.textContent, /연결 버튼/);
  await accountButton.click();
  assert.deepEqual(signIns(api), [{ type: "ai_connect", provider: "openai-codex" }]);
  api.push(D.sampleAi({ providers: [provider(false)], login_busy: true }), 3);
  assert.equal(accountButton.disabled, true);
  assert.match(message.textContent, /인증을 마치면/);
  assert.equal(chat.hidden, true);
  api.push(D.sampleAi({ providers: [provider(true)] }), 4);
  assert.equal(accountButton.hidden, true);
  assert.equal(chat.hidden, false);
  assert.equal(chat.getAttribute("href"), "conversation.html");
  assert.equal(first.values.get(welcome.KEY), "connected");
  assert.deepEqual(chrome.log.updated, []);
  assert.deepEqual(chrome.log.created, []);
  assert.equal(win.location.hash, "#models/providers");

  // A new history entry can keep the provider mount while dropping just the guide.
  win.history.pushState(null, "", "#models");
  await fire("hashchange");
  assert.equal(api.subscribers.size, 1);
  assert.equal(D.one(root, "connect-openai-codex"), accountButton);
  assert.equal(D.byRole(root, "beta-account-note").length, 0);
  await win.history.move(-1);
  assert.equal(win.history.state.betaWelcome, true);
  assert.equal(api.subscribers.size, 2);
  assert.notEqual(D.one(root, "beta-account-flow"), guide);
  api.push(D.sampleAi({ providers: [provider(true)] }), 5);
  assert.equal(D.one(root, "beta-account-chat").hidden, false);
  await win.history.move(1);
  assert.equal(api.subscribers.size, 1);
  assert.equal(D.byRole(root, "beta-account-flow").length, 0);

  await win.history.move(-1);
  await win.setHash("general");
  assert.equal(api.subscribers.size, 0);
  assert.equal(D.byRole(root, "beta-account-flow").length, 0);
  assert.deepEqual(signIns(api), [{ type: "ai_connect", provider: "openai-codex" }]);
  page.dispose();
  assert.equal(win.listeners.popstate.length, 0);
  assert.equal(win.listeners.hashchange.length, 0);
});
