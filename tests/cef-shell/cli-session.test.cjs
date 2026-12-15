'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const { readFileSync } = require('node:fs');
const { join } = require('node:path');
const D = require('./fake-dom.cjs');
const P = require('../../cef-host/extension/pages.js');

const flush = () => new Promise((resolve) => setImmediate(resolve));
const select = { type: 'ai_select_conversation', id: 'c2', ordinary_only: true };
const draft = '보내지 않은 다른 창의 초안';
const address = 'chrome-extension://naru/conversation.html';

test('the local CLI help documents exec, sessions and each MCP client with a self-only script policy', () => {
  const help = readFileSync(join(__dirname, '../../cef-host/extension/profile-cli.html'), 'utf8');
  assert.match(help, /script-src 'self'; style-src 'self'/);
  assert.doesNotMatch(help, /unsafe-inline|unsafe-eval/);
  assert.ok(help.includes('.\\naru-cli.exe --help'));
  assert.ok(help.includes('.\\naru-cli.exe exec '));
  assert.ok(help.includes('.\\naru-cli.exe sessions list'));
  for (const client of ['generic', 'claude', 'codex', 'cursor']) {
    assert.ok(help.includes('.\\naru-cli.exe mcp config --client ' + client));
  }
});

function mount(fragment, reply, name = 'conversation') {
  const win = D.fakeWin();
  win.location = { href: address + fragment, hash: fragment };
  const replacements = [];
  win.history = { replaceState(_state, _title, url) {
    replacements.push(url);
    win.location = { href: url, hash: '' };
  } };
  const store = new Map([[P.DRAFT_KEY, draft]]);
  win.localStorage = { getItem: (key) => store.get(key), removeItem: (key) => store.delete(key) };
  const doc = D.makeDoc();
  const api = D.fakeApi(reply);
  const page = P.PAGES[name]({ doc, win, chrome: D.fakeChrome(), api });
  return {
    doc, api, page, store, replacements,
    one: (role) => D.one(doc.app, role),
    commands: () => api.commands.filter((cmd) => cmd.type !== 'ai_status'),
  };
}

function state(active = 'c1') {
  const ai = D.sampleAi({
    agent_settings: {},
    tasks: { items: [{ conversation_id: 'c1', status: 'idle', unread: true }] },
    // The history bridge in the service worker still owns queued tool requests.
    history_request: { id: 'history', queries: ['current'], limit: 1 },
  });
  ai.workspace.active_id = active;
  ai.workspace.query = 'filter from another window';
  ai.workspace.conversations = ai.workspace.conversations.filter((item) => item.id === 'c1');
  if (active === 'c2') ai.messages[1].text = 'CLI로 연 대화의 답변';
  return ai;
}

test('CLI open waits for the workspace and confirmed selection, discards the obsolete Ask slot and leaves the filter alone', async () => {
  let settle;
  const m = mount('#naru-session=c2', (cmd) => cmd.type === select.type
    ? new Promise((resolve) => { settle = resolve; }) : { ok: true, revision: 1 });
  const status = m.one('cli-session-status');
  assert.deepEqual(m.replacements, [address]);
  assert.deepEqual(m.commands(), []);
  assert.equal(status.getAttribute('data-result'), 'opening');
  assert.equal(m.one('composer').inert, true);

  const previous = state();
  previous.workspace.conversations[0].runtime = 'v1';
  previous.session = { id: 'c1', status: 'idle', last_row_id: 60, transcript_revision: 5 };
  m.api.push(previous, 3);
  m.api.push(state('c2'), 4);
  assert.deepEqual(m.commands(), [select]);
  settle({ ok: true, revision: 5 });
  await flush();
  assert.equal(status.getAttribute('data-result'), 'opening', 'an older snapshot cannot confirm the selection');
  assert.doesNotMatch(D.text(m.doc.app), /CLI로 연 대화의 답변|반가워요/);

  m.api.push(state('c2'), 5);
  m.api.push(state('c2'), 6);
  assert.equal(status.getAttribute('data-result'), 'opened');
  assert.match(D.text(m.doc.app), /CLI로 연 대화의 답변/);
  assert.equal(m.page.ctrl.snapshot().ai.workspace.query, 'filter from another window');
  assert.equal(m.one('composer').inert, false);
  assert.equal(m.one('prompt').value, '');
  assert.equal(m.store.has(P.DRAFT_KEY), false);
  assert.deepEqual(m.commands(), [select]);
});

test('CLI open reports a stale target and does not change the active conversation or read marker', async () => {
  let settle;
  const m = mount('#naru-session=c2', (cmd) => cmd.type === select.type
    ? new Promise((resolve) => { settle = resolve; }) : { ok: true, revision: 1 });
  m.api.push(state(), 3);
  settle({ ok: false, error: '대화를 찾을 수 없습니다.', revision: 4 });
  await flush();
  m.api.push(state(), 4);
  assert.equal(m.one('cli-session-status').getAttribute('data-result'), 'error');
  assert.match(m.one('cli-session-status').textContent, /찾을 수 없습니다/);
  assert.equal(m.page.ctrl.snapshot().ai.workspace.active_id, 'c1');
  assert.equal(m.store.has(P.DRAFT_KEY), false);
  assert.equal(m.one('prompt').value, '');
  assert.deepEqual(m.commands(), [select]);
});

test('CLI open reports a later active selection even when the guarded selection command succeeded', async () => {
  const m = mount('#naru-session=c2', () => ({ ok: true, revision: 5 }));
  m.api.push(state(), 3);
  await flush();
  m.api.push(state(), 5);
  assert.equal(m.one('cli-session-status').getAttribute('data-result'), 'error');
  assert.match(m.one('cli-session-status').textContent, /다른 창/);
  assert.deepEqual(m.commands(), [select]);
});

test('invalid CLI session fragments are consumed without selecting a conversation or taking a draft', () => {
  for (const id of ['', 'bad%20id', 'c2&archived=true', 'x'.repeat(65)]) {
    const m = mount('#naru-session=' + id);
    m.api.push(state(), 3);
    assert.deepEqual(m.replacements, [address]);
    assert.deepEqual(m.commands(), []);
    assert.equal(m.one('cli-session-status').getAttribute('data-result'), 'error');
    assert.equal(m.store.has(P.DRAFT_KEY), false);
  }
});

test('the side panel and mini chat ignore a CLI session fragment', () => {
  for (const name of ['sidepanel', 'minichat']) {
    const m = mount('#naru-session=c2', undefined, name);
    m.api.push(D.sampleAi(), 3);
    assert.deepEqual(D.byRole(m.doc.app, 'cli-session-status'), []);
    assert.deepEqual(m.replacements, []);
    assert.deepEqual(m.commands(), []);
    assert.equal(m.store.get(P.DRAFT_KEY), draft);
  }
});
