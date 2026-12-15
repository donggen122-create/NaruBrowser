'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const D = require('./fake-dom.cjs');
const V = require('../../cef-host/extension/ai-view.js');

const episode = (over = {}) => ({
  id: 'fact-1', conversation_id: 'c 2/x', row_id: 20, row_at: 1300,
  text: '사용자는 아침에 차를 마신다.', at_ms: 1794470000000, ...over,
});
const state = (episodes, over = {}) => D.sampleAi({ agent_settings: {}, episodes, ...over });

const flush = () => new Promise((resolve) => setImmediate(resolve));
const byAttr = (root, name, value) => D.all(root, (node) => node.getAttribute(name) === value);
const row = (root, id) => byAttr(root, 'data-settings-row', id)[0];
const policySwitch = (root, id) => byAttr(row(root, id), 'role', 'switch')[0];
async function mount(ai, reply, hash = '#memory') {
  const f = D.mountSettings({ hash, api: D.fakeApi(reply) });
  assert.equal(f.api.subscribers.size, 1);
  f.api.push(ai);
  await flush();
  assert.deepEqual(f.api.commands.splice(0), [{ type: 'ai_status' }]);
  return f;
}

test('episode state is opt-in and ignores malformed facts or unsafe source row numbers', () => {
  const defaults = { enabled: false, retention_days: 30, items: [], error: '' };
  for (const episodes of [undefined, null, [], 'invalid']) {
    assert.deepEqual(V.normalizeAi({ episodes }).episodes, defaults);
  }
  const valid = episode();
  const incomplete = episode({ id: 'fact-2', row_id: -1, row_at: '1300', at_ms: Number.MAX_SAFE_INTEGER });
  const actual = V.normalizeAi({ episodes: {
    enabled: 'true', retention_days: 12, error: true,
    items: [null, episode({ id: '' }), episode({ text: '  ' }), valid, episode({ text: '중복' }), incomplete],
  } }).episodes;
  assert.deepEqual(actual, { ...defaults, items: [valid, { ...incomplete, row_id: null, row_at: null, at_ms: null }] });
});

test('#memory-configure requires separate episode consent, discloses model use and offers 0/30/90 days', async () => {
  const { root, api } = await mount(state(undefined), undefined, '#memory-configure');
  const toggle = policySwitch(root, 'episodic-memory-enabled');
  const global = policySwitch(root, 'memory-enabled');
  const retentionRow = row(root, 'episodic-retention');
  const [retention] = byAttr(retentionRow, 'aria-haspopup', 'listbox');
  assert.equal(global.getAttribute('aria-checked'), 'true');
  assert.equal(toggle.getAttribute('aria-checked'), 'false');
  assert.equal(toggle.disabled, false);
  assert.match(retention.getAttribute('aria-label'), /30일$/);
  const [consent] = byAttr(root, 'role', 'dialog');
  const consentButton = (label) => D.all(consent, (el) => el.tagName === 'BUTTON' && el.textContent === label)[0];
  assert.equal(consent.hidden, true);
  await toggle.click();
  assert.equal(consent.hidden, false);
  assert.match(D.text(consent), /질문과 답변 텍스트를 같은 모델에 한 번 더 보냅니다/);
  assert.deepEqual(api.commands, []);
  await consentButton('취소').click();
  assert.equal(consent.hidden, true);
  assert.deepEqual(api.commands, []);
  await toggle.click();
  await consentButton('사용').click();
  assert.equal(toggle.getAttribute('aria-checked'), 'false');
  api.push(state({ enabled: true }), 2);
  assert.equal(toggle.getAttribute('aria-checked'), 'true');
  const periods = [[90, '90일'], [0, '기간 제한 없음'], [30, '30일']];
  for (const [index, [days, label]] of periods.entries()) {
    await retention.click();
    const options = byAttr(retentionRow, 'role', 'option');
    assert.deepEqual(options.map((el) => el.getAttribute('data-id')), ['0', '30', '90']);
    await options.find((el) => el.getAttribute('data-id') === String(days)).click();
    await flush();
    api.push(state({ enabled: true, retention_days: days }), index + 3);
    assert.ok(retention.getAttribute('aria-label').endsWith(label));
  }
  assert.deepEqual(api.commands, [
    { type: 'ai_episode_enable', enabled: true },
    ...[90, 0, 30].map((days) => ({ type: 'ai_episode_retention', days })),
  ]);
});

test('global memory and v1 runtime gate extraction while keeping previously saved facts visible', async () => {
  const episodes = { enabled: true, items: [episode()] };
  const { root, api, win } = await mount(state(episodes, { memory: { enabled: false } }), undefined, '#memory-configure');
  const toggle = policySwitch(root, 'episodic-memory-enabled');
  assert.equal(policySwitch(root, 'memory-enabled').getAttribute('aria-checked'), 'false');
  assert.equal(toggle.getAttribute('aria-checked'), 'true');
  assert.equal(toggle.disabled, false, 'stored consent can still be revoked');
  await toggle.click();
  assert.deepEqual(api.commands, [{ type: 'ai_episode_enable', enabled: false }]);
  const existing = { ...episodes, enabled: false };
  api.push(state(existing, { memory: { enabled: false } }), 2);
  assert.equal(toggle.getAttribute('aria-checked'), 'false');
  assert.equal(toggle.disabled, true);
  api.push(state(existing, { agent_settings: undefined }), 3);
  assert.equal(toggle.disabled, true);
  assert.equal(byAttr(row(root, 'episodic-retention'), 'aria-haspopup', 'listbox')[0].disabled, false);
  api.push(state(existing), 4);
  assert.equal(toggle.disabled, false);

  await win.setHash('memory');
  assert.equal(api.subscribers.size, 1);
  api.push(state(existing, { memory: { enabled: false } }), 5);
  await flush();
  assert.equal(D.one(root, 'episode-text').textContent, episodes.items[0].text);
  assert.equal(D.one(root, 'episode-source-link').hidden, false);
  assert.equal(D.one(root, 'episode-remember').textContent, '기억에 추가');
  assert.equal(D.one(root, 'episode-delete').textContent, '영구 삭제');
});

test('facts share memory search and preserve the editor draft and focused row across state publishes', async () => {
  const text = '<b>차를</b> 마신다.';
  const episodes = { items: [episode({ text }), episode({ id: 'fact-2', text: '커피를 마신다.', row_id: null, at_ms: null })] };
  const { doc, root, api } = await mount(state(episodes));
  const lookup = D.one(root, 'memory-search');
  const source = D.byRole(root, 'episode-source-link')[0];
  assert.equal(D.byRole(root, 'episode-text')[0].textContent, text);
  assert.match(D.byRole(root, 'episode-time')[0].textContent, /2026/);
  assert.equal(D.byRole(root, 'episode-source-link')[1].hidden, true);
  assert.equal(D.byRole(root, 'episode-time')[1].hidden, true);
  lookup.value = '차를';
  await lookup.fire('input');
  assert.deepEqual(D.byRole(root, 'episode-text').map((el) => el.textContent), [text]);
  source.focus();
  api.push(state({ ...episodes, error: '일화 기억을 읽지 못했습니다.' }), 2);
  assert.equal(D.one(root, 'episode-source-link'), source);
  assert.equal(doc.activeElement, source);
  assert.equal(lookup.value, '차를');
  assert.equal(D.one(root, 'episode-error').textContent, '일화 기억을 읽지 못했습니다.');

  await D.one(root, 'memory-add-open').click();
  const draft = D.one(root, 'memory-add-text');
  draft.value = '작성 중인 기억';
  await draft.fire('input');
  api.push(state(episodes), 3);
  assert.equal(doc.activeElement, draft);
  assert.equal(draft.value, '작성 중인 기억');
  const [dialog] = byAttr(root, 'role', 'dialog').filter((el) => !el.hidden);
  await D.all(dialog, (el) => el.tagName === 'BUTTON' && el.textContent === '취소' && !el.hidden)[0].click();
  lookup.value = '일치하지 않는 검색어';
  await lookup.fire('input');
  assert.match(D.one(root, 'episode-empty').textContent, /검색에 일치하는/);
  assert.deepEqual(api.commands, []);
});

test('source links select the conversation and send the row target to an already open tab', async () => {
  const { root, api, chrome } = await mount(state({ items: [episode()] }));
  chrome.openTabs.push({ id: 3, windowId: 9, url: 'chrome-extension://naru/conversation.html' });
  await D.one(root, 'episode-source-link').click();
  assert.deepEqual(api.commands, [{ type: 'ai_select_conversation', id: 'c 2/x' }]);
  assert.deepEqual(chrome.log.updated, [[3, { active: true }]]);
  assert.deepEqual(chrome.log.messages.filter((item) => item.type === 'naru:memory-source-open'), [
    { type: 'naru:memory-source-open', tab_id: 3, conversation_id: 'c 2/x', row_id: 20, row_at: 1300 },
  ]);
});

test('source and permanent deletion report failure in place and preserve the fact until the host removes it', async () => {
  let fail = true;
  const episodes = { items: [episode(), episode({ id: 'fact-2', text: '다른 일화' })] };
  const { root, api, chrome } = await mount(state(episodes), () => fail ? { ok: false, error: '요청을 처리할 수 없습니다.' } : { ok: true });
  await D.byRole(root, 'episode-source-link')[1].click();
  assert.deepEqual(chrome.log.updated, []);
  assert.match(D.one(root, 'episode-message').textContent, /요청을 처리할 수 없습니다/);

  const remove = D.byRole(root, 'episode-delete')[1];
  assert.equal(remove.textContent, '영구 삭제');
  await remove.click();
  assert.equal(D.one(root, 'episode-message').hidden, false);
  assert.equal(D.byRole(root, 'episode-delete')[1], remove);
  fail = false;
  await remove.click();
  assert.equal(D.one(root, 'episode-message').hidden, true);
  assert.deepEqual(api.commands.slice(1), [{ type: 'ai_episode_delete', id: 'fact-2' }, { type: 'ai_episode_delete', id: 'fact-2' }]);
  api.push(state({ items: [episode()] }), 2);
  assert.equal(D.one(root, 'episode-text').textContent, episode().text);
  api.push(state({ items: [] }), 3);
  assert.equal(D.byRole(root, 'episode-text').length, 0);
  assert.match(D.one(root, 'memory-empty').textContent, /저장된 기억이 없습니다/);
});

test('adding to memory sends the fact ID and displays duplicate errors from the host', async () => {
  let duplicate = false;
  const items = [episode(), episode({ id: 'fact-2', text: '다른 일화' })];
  const { root, api } = await mount(state({ items }), () => duplicate ? { ok: false, error: '이미 같은 기억이 있습니다.' } : { ok: true });
  const remember = D.byRole(root, 'episode-remember')[1];
  assert.equal(remember.textContent, '기억에 추가');
  await remember.click();
  assert.equal(D.one(root, 'episode-status').hidden, false);
  duplicate = true;
  await remember.click();
  assert.equal(D.one(root, 'episode-status').hidden, true);
  assert.equal(D.one(root, 'episode-message').textContent, '이미 같은 기억이 있습니다.');
  assert.equal(D.byRole(root, 'episode-text').length, 2);
  assert.deepEqual(api.commands, [{ type: 'ai_episode_remember', id: 'fact-2' }, { type: 'ai_episode_remember', id: 'fact-2' }]);
});
