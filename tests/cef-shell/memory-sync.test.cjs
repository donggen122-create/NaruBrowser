'use strict';

const assert = require('node:assert/strict');
const { readFileSync } = require('node:fs');
const path = require('node:path');
const test = require('node:test');
const { all, makeDoc, fakeApi, fakeWin } = require('./fake-dom.cjs');
const { mount } = require('../../cef-host/extension/memory-sync.js');

const html = readFileSync(path.join(__dirname, '../../cef-host/extension/cloud-sync.html'), 'utf8');
const id = (n) => `m_${n.toString(16).padStart(32, '0')}`;
const saved = 'saved:5be8518b-ef71-4cf4-8f2d-45dbd1b46201';
const raw = `device.${'a'.repeat(43)}`;
const server = 'https://example.test';
const localNote = (n, text, enabled = true) => ({ id: id(n), text, enabled });
const remoteNote = (id, version, text, deleted = false) => ({ id, version, text, deleted });
const reply = (status, body) => ({ ok: true, status, body });

function page({ local = [], remote = [], trash = [], before = () => undefined, pageSize = 50 } = {}) {
  const doc = makeDoc();
  const win = fakeWin();
  const nodes = new Map();
  for (const [, tag, id] of html.matchAll(/<(\w+)\b[^<>]*?\bid="(sync-[^" ]+)"/g)) {
    nodes.set(id, doc.createElement(tag));
  }
  doc.getElementById = (id) => nodes.get(id);
  const list = nodes.get('sync-memories-list');
  list.replaceChildren = () => { while (list.children.length) list.removeChild(list.children[0]); };
  const state = { local: new Map(local.map((item) => [item.id, item])), remote: new Map(remote.map((item) => [item.id, item])), trash: new Set(trash) };
  const api = fakeApi(async (cmd) => {
    const custom = await before(cmd, state);
    if (custom !== undefined) return custom;
    const key = cmd.object_id ?? cmd.id;
    switch (cmd.type) {
      case 'ai_memory_copy_list': return { ok: true, items: [...state.local.values()], trash_ids: [...state.trash] };
      case 'ai_memory_copy_apply': {
        const old = state.local.get(key);
        if (state.trash.has(key) || (old?.text ?? null) !== cmd.expected_text) return { ok: false };
        state.local.set(key, { id: key, text: cmd.text, enabled: old?.enabled ?? false });
        return { ok: true };
      }
      case 'naru_device_request': {
        assert.equal(cmd.endpoint, server);
        assert.equal(cmd.account_id, 'account');
        assert.ok([raw, saved].includes(cmd.token));
        const copy = state.remote.get(key) ?? remoteNote(key, 0, null);
        switch (cmd.operation) {
          case 'memory_copies_list': {
            assert.equal('body' in cmd, false);
            const remaining = [...state.remote.values()].sort((a, b) => a.id.localeCompare(b.id)).filter((item) => !key || item.id > key);
            const items = remaining.slice(0, pageSize);
            return reply(200, { items, next_after: remaining.length > pageSize ? items.at(-1).id : null });
          }
          case 'memory_copy_get': {
            assert.equal('body' in cmd, false);
            return reply(200, copy);
          }
          case 'memory_copy_put':
          case 'memory_copy_delete': {
            if (cmd.body.expected_version !== copy.version) return reply(409, {});
            const deleted = cmd.operation === 'memory_copy_delete';
            const updated = remoteNote(key, copy.version + 1, deleted ? null : cmd.body.text, deleted);
            state.remote.set(key, updated);
            return reply(200, updated);
          }
          default: assert.fail(`Unexpected device operation ${cmd.operation}`);
        }
      }
      default: assert.fail(`Unexpected command type ${cmd.type}`);
    }
  });
  mount({ doc, win, api });
  const get = (id) => nodes.get(`sync-memories-${id}`);
  const btn = (n) => all(get('list'), (el) => el.getAttribute('data-memory-id') === id(n))[0]?.children[0];
  const mutations = () => api.commands.filter((cmd) => cmd.type === 'ai_memory_copy_apply' || ['memory_copy_put', 'memory_copy_delete'].includes(cmd.operation));
  const connect = async (token = saved) => {
    for (const [field, value] of [['endpoint', server], ['account', 'account'], ['token', token]]) {
      const input = nodes.get(`sync-${field}`);
      input.value = value;
      await input.fire('input');
    }
  };
  const choose = async (mode, n) => {
    await btn(n).click();
    assert.equal(get('review').hidden, false);
    assert.equal(get(mode).disabled, false);
    await get(mode).click();
    assert.equal(get('confirm').disabled, false);
  };
  return { api, connect, state, get, btn, nodes, mutations, choose };
}

test('only confirmed notes are uploaded, brought into the local profile, or removed from the server', async () => {
  const p = page({
    local: [localNote(1, '<img src=x>\n로컬 메모'), localNote(2, '기존 본문')],
    remote: [remoteNote(id(2), 3, '바뀐 본문'), remoteNote(id(3), 1, '다른 기기의 저장 메모')],
    pageSize: 1,
  });
  assert.deepEqual(p.api.commands, []);
  assert.equal(p.get('reload').disabled, true);
  await p.connect();
  assert.deepEqual(p.api.commands, []);
  await p.get('reload').click();
  const listed = p.api.commands.filter((cmd) => cmd.operation === 'memory_copies_list');
  assert.equal(listed.length, 2);
  assert.equal('object_id' in listed[0], false);
  assert.equal(listed[1].object_id, id(2));
  assert.equal(listed[0].token, saved);
  await p.choose('upload', 1);
  assert.equal(p.get('local-text').textContent, '<img src=x>\n로컬 메모');
  assert.equal(p.get('remote-text').textContent, '서버에 사본이 없습니다.');
  assert.equal(p.get('target').textContent, 'https://example.test · 계정 account');
  assert.deepEqual(p.mutations(), []);
  await p.get('cancel').click();
  await p.get('confirm').click();
  assert.deepEqual(p.mutations(), []);
  await p.get('upload').click();
  await p.get('confirm').click();
  assert.deepEqual(p.mutations()[0].body, { expected_version: 0, text: '<img src=x>\n로컬 메모' });
  assert.equal(p.state.remote.size, 3);
  await p.btn(1).click();
  assert.ok(p.get('upload').disabled && p.get('receive').disabled);
  await p.get('close').click();

  await p.choose('receive', 2);
  assert.equal(p.get('local-text').textContent, '기존 본문');
  assert.equal(p.get('remote-text').textContent, '바뀐 본문');
  await p.get('confirm').click();
  assert.deepEqual(p.mutations()[1], { type: 'ai_memory_copy_apply', id: id(2), expected_text: '기존 본문', text: '바뀐 본문' });
  assert.deepEqual(p.state.local.get(id(2)), localNote(2, '바뀐 본문'));

  await p.choose('receive', 3);
  await p.get('confirm').click();
  assert.deepEqual(p.mutations()[2], { type: 'ai_memory_copy_apply', id: id(3), expected_text: null, text: '다른 기기의 저장 메모' });
  assert.deepEqual(p.state.local.get(id(3)), localNote(3, '다른 기기의 저장 메모', false));
  await p.btn(3).click();
  assert.ok(p.get('receive').disabled);
  await p.get('delete').click();
  await p.get('confirm').click();
  assert.deepEqual(p.mutations()[3].body, { expected_version: 1 });
  assert.deepEqual(p.state.remote.get(id(3)), remoteNote(id(3), 2, null, true));
  assert.deepEqual(p.state.local.get(id(3)), localNote(3, '다른 기기의 저장 메모', false));
  assert.equal(p.get('status').textContent, '서버 사본을 삭제했습니다.');
});

test('review is invalidated by local edits, server edits, trash, and a changed device connection', async () => {
  const p = page({ local: [localNote(1, '로컬 메모')], remote: [remoteNote(id(1), 1, '서버 메모'), remoteNote(id(2), 1, '휴지통에 있는 사본')], trash: [id(2)] });
  await p.connect(raw);
  await p.get('reload').click();
  await p.btn(2).click();
  assert.equal(p.get('receive').disabled, true);
  await p.get('receive').click();
  assert.equal(p.get('confirmation').hidden, true);
  await p.choose('upload', 1);
  p.state.local.set(id(1), localNote(1, '미리 본 뒤 수정'));
  await p.get('confirm').click();
  assert.match(p.get('status').textContent, /이 기기의 메모가 바뀌었습니다/);
  assert.deepEqual(p.mutations(), []);

  await p.get('reload').click();
  await p.choose('receive', 1);
  p.state.remote.set(id(1), remoteNote(id(1), 2, '미리 본 뒤 서버 수정'));
  await p.get('confirm').click();
  assert.match(p.get('status').textContent, /서버 사본이 바뀌었습니다/);
  assert.deepEqual(p.mutations(), []);

  await p.get('reload').click();
  await p.choose('delete', 1);
  const account = p.nodes.get('sync-account');
  account.value = 'other-account';
  await account.fire('input');
  assert.equal(p.get('review').hidden, true);
  assert.equal(p.get('remote-text').textContent, '');
  assert.equal(p.get('list').children.length, 0);
  await p.get('confirm').click();
  assert.deepEqual(p.mutations(), []);
});

test('an account change during the confirmation refresh cannot apply a server copy on this device', async () => {
  let deliver, started;
  const reading = new Promise((resolve) => { started = resolve; });
  let reads = 0;
  const p = page({ remote: [remoteNote(id(1), 1, '서버 메모')], before(cmd) {
    if (cmd.operation === 'memory_copy_get' && ++reads === 2) {
      return new Promise((resolve) => { deliver = resolve; started(); });
    }
  } });
  await p.connect();
  await p.get('reload').click();
  await p.choose('receive', 1);
  const pending = p.get('confirm').click();
  await reading;
  const account = p.nodes.get('sync-account');
  account.value = 'other-account';
  await account.fire('input');
  deliver(reply(200, remoteNote(id(1), 1, '서버 메모')));
  await pending;
  assert.equal(p.get('list').children.length, 0);
  assert.equal(p.get('review').hidden, true);
  assert.deepEqual(p.mutations(), []);
});

test('conditional server conflicts or unreadable mutation replies are not retried', async () => {
  for (const [mutationReply, status] of [[reply(409, {}), /서버 사본이 바뀌었습니다/], [{ ok: false, error: saved }, /변경 결과를 확인하지 못했습니다/]]) {
    const p = page({ local: [localNote(1, '로컬 메모')], before: (cmd) => cmd.operation === 'memory_copy_put' ? mutationReply : undefined });
    await p.connect();
    await p.get('reload').click();
    await p.choose('upload', 1);
    await p.get('confirm').click();
    await p.get('confirm').click();
    assert.equal(p.mutations().length, 1);
    assert.match(p.get('status').textContent, status);
    assert.equal(p.get('status').textContent.includes(saved), false);
    assert.equal(p.get('list').children.length, 0);
  }
});
