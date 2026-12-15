'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const { setTimeout: delay } = require('node:timers/promises');
const D = require('./fake-dom.cjs');
const V = require('../../cef-host/extension/ai-view.js');

const recallState = (recall = {}, over = {}) => D.sampleAi({ recall: { ready: true, revision: 1, ...recall }, ...over });
const hit = (text, over = {}) => ({ kind: 'episode', id: 'episode-1', title: '일화 기억', text, score: 0.9, ...over });
const success = (...hits) => ({ ok: true, hits });
const input = (el, value) => { el.value = value; return el.fire('input'); };

async function waitForMount(elements) {
  const deadline = Date.now() + 2000;
  while (elements().length === 0 && Date.now() < deadline) {
    await delay(5);
  }
}

const recallInputs = (root) => D.byRole(root, 'recall-search');
const advancedLinks = (root) => D.all(root, (node) => node.tagName === 'A' && node.getAttribute('href') === '#memory-tools');

async function mount(t, ai, reply) {
  const fixture = D.mountSettings({ hash: '#memory-tools', api: D.fakeApi(reply) });
  t.after(() => fixture.page.dispose());
  const { root, api, win } = fixture;
  await waitForMount(() => recallInputs(root));
  const search = D.one(root, 'recall-search');
  assert.equal(win.location.hash, '#memory-tools');
  assert.equal(api.subscribers.size, 1);
  api.push(ai);
  assert.deepEqual(api.commands.splice(0), [{ type: 'ai_status' }]);
  return { ...fixture, search, form: D.one(root, 'recall-submit').parent };
}

test('memory policy links to advanced tools outside the settings rail and search', async (t) => {
  const { root, win, api, page } = D.mountSettings({ hash: '#memory-configure' });
  t.after(() => page.dispose());
  await waitForMount(() => advancedLinks(root));
  api.push(recallState());
  const railPages = D.all(root, (node) => node.getAttribute('data-page') !== null);
  assert.ok(railPages.some((node) => node.getAttribute('data-page') === 'memory'));
  assert.ok(railPages.every((node) => node.getAttribute('data-page') !== 'memory-tools'));
  assert.equal(D.byRole(root, 'recall-search').length, 0);

  const [settingsSearch] = D.all(root, (node) => node.getAttribute('role') === 'combobox');
  const [results] = D.all(root, (node) => node.getAttribute('role') === 'listbox');
  await input(settingsSearch, '메모리');
  assert.ok(results.children.length > 0);
  assert.doesNotMatch(D.text(results), /고급 메모리 관리/);
  await input(settingsSearch, '고급 메모리 관리');
  assert.equal(results.children.length, 0);

  const links = advancedLinks(root);
  assert.equal(links.length, 1);
  const [link] = links;
  assert.equal(D.text(link), '고급 메모리 관리');
  assert.equal(link.parent.parent.children.at(-1), link.parent);
  const event = await link.click();
  // Fake DOM does not perform the native anchor navigation.
  if (!event.prevented) await win.setHash(link.getAttribute('href').slice(1));
  assert.equal(win.location.hash, '#memory-tools');
  await waitForMount(() => recallInputs(root));
  assert.equal(recallInputs(root).length, 1);
  assert.equal(advancedLinks(root).length, 0);
  assert.equal(D.all(root, (node) => node.getAttribute('data-page') === 'memory-tools').length, 0);
  assert.equal(api.subscribers.size, 1);
  assert.deepEqual(api.commands, [{ type: 'ai_status' }, { type: 'ai_status' }]);
});

test('automatic recall is an explicit opt-in and follows the host setting', async (t) => {
  const defaults = { enabled: false, ready: false, loading: false, error: '', revision: null };
  assert.deepEqual(V.normalizeAi({}).recall, defaults);
  assert.deepEqual(V.normalizeAi({ recall: { enabled: 'true', ready: 1, loading: 'yes', error: true, revision: -1 } }).recall, defaults);
  const { root, api } = await mount(t, recallState());
  const auto = D.one(root, 'recall-enable');
  assert.match(D.text(auto.parent), /질문에 관련 기억 자동 반영/);
  assert.equal(auto.checked, false);
  assert.match(D.text(root), /최대 4개까지 일반 대화 모델에 보냅니다/);
  assert.match(D.text(root), /전체 기억 사용이나 이 대화의 기억 사용이 꺼져 있으면/);
  auto.checked = true;
  await auto.fire('change');
  assert.equal(auto.checked, false);
  api.push(recallState({ enabled: true }), 2);
  assert.equal(auto.checked, true);
  assert.deepEqual(api.commands, [{ type: 'ai_recall_enable', enabled: true }]);
});

test('automatic consolidation shows the saved value and only changes on explicit input', async (t) => {
  const { root, api } = await mount(t, recallState({}, { dream: { automatic: true } }));
  const auto = D.one(root, 'dream-auto');
  assert.match(D.text(auto.parent), /일화 자동 정리/);
  assert.match(D.text(root), /새 대화가 5개.*하루가 지나면.*최근 일화 사실이 2개 이상/);
  assert.equal(auto.checked, true);
  assert.deepEqual(api.commands, []);
  auto.checked = false;
  await auto.fire('change');
  assert.equal(auto.checked, true);
  api.push(recallState({}, { dream: { automatic: false } }), 2);
  assert.equal(auto.checked, false);
  assert.deepEqual(api.commands, [{ type: 'ai_dream_auto', enabled: false }]);
});

test('one submitted query searches locally with global memory off and only links exact sources', async (t) => {
  const literal = '<img src=x onerror=alert(1)>';
  const source = { conversation_id: 'c 2/x', row_id: 20, row_at: 1300 };
  const { root, api, chrome, search, form } = await mount(t, recallState({}, { memory: { enabled: false } }), (command) => {
    if (command.type !== 'ai_recall_search') return { ok: true };
    return success(
      hit(literal, { title: '<b>아침</b>', source }),
      hit('차 마시기', { kind: 'memory', id: 'memory-1', source: { ...source, row_at: '1300' } }),
      hit('아침 루틴', { kind: 'topic', id: 'topic-1' }),
    );
  });
  assert.match(D.text(root), /의미로 기억 찾기/);
  assert.equal(D.one(root, 'recall-submit').getAttribute('type'), 'submit');
  await input(search, '  오전');
  await input(search, '  오전 습관  ');
  assert.deepEqual(api.commands, []);
  const event = await form.fire('submit');
  assert.equal(event.prevented, true);
  assert.deepEqual(api.commands, [{ type: 'ai_recall_search', query: '오전 습관' }]);
  const rows = D.byRole(root, 'recall-result');
  assert.equal(rows.length, 3);
  assert.ok(D.text(rows[0]).includes(literal));
  assert.ok(D.text(rows[0]).includes('<b>아침</b>'));
  assert.ok(!D.tags(rows[0]).includes('IMG') && !D.tags(rows[0]).includes('B'));
  assert.match(D.text(rows[1]), /저장한 기억/);
  assert.match(D.text(rows[2]), /주제 요약/);
  chrome.openTabs.push({ id: 3, windowId: 9, url: 'chrome-extension://naru/conversation.html' });
  await D.one(root, 'recall-source').click();
  assert.deepEqual(api.commands[1], { type: 'ai_select_conversation', id: source.conversation_id });
  assert.deepEqual(chrome.log.updated, [[3, { active: true }]]);
  assert.deepEqual(chrome.log.windows, [[9, { focused: true }]]);
  assert.deepEqual(chrome.log.messages.filter((message) => message.type === 'naru:memory-source-open'), [
    { type: 'naru:memory-source-open', tab_id: 3, ...source },
  ]);
  await input(search, '');
  assert.equal(D.byRole(root, 'recall-result').length, 0);
  await form.fire('submit');
  assert.equal(api.commands.length, 2);
});

test('unrelated updates preserve input and results while a changed corpus clears old and in-flight results', async (t) => {
  const pending = [];
  const { doc, root, api, search, form } = await mount(t, recallState(), (command) => {
    if (command.type === 'ai_recall_search') return new Promise((resolve) => pending.push(resolve));
    return { ok: true };
  });
  await input(search, '처음 질문');
  const first = form.fire('submit');
  assert.match(D.one(root, 'recall-status').textContent, /찾는 중/);
  await input(search, '다음 질문');
  const second = form.fire('submit');
  pending[1](success(hit('두 번째 결과')));
  await second;
  pending[0](success(hit('늦은 첫 번째 결과')));
  await first;
  const row = D.one(root, 'recall-result');
  assert.match(D.text(row), /두 번째 결과/);

  search.focus();
  await input(search, '입력 중인 질문');
  api.push(recallState({ enabled: true }, { running: true }), 2);
  assert.equal(doc.activeElement, search);
  assert.equal(search.value, '입력 중인 질문');
  assert.equal(D.one(root, 'recall-result'), row);
  api.push(recallState({ revision: 2 }), 3);
  assert.equal(D.byRole(root, 'recall-result').length, 0);
  assert.equal(search.value, '입력 중인 질문');

  const stale = form.fire('submit');
  api.push(recallState({ revision: 3 }), 4);
  pending[2](success(hit('삭제된 결과')));
  await stale;
  assert.equal(D.byRole(root, 'recall-result').length, 0);
});

test('model loading and search errors are displayed where the user acts', async (t) => {
  let fail = true;
  const { root, api, search, form } = await mount(t, recallState({ ready: false, loading: true }), (command) => {
    if (command.type !== 'ai_recall_search') return { ok: true };
    return fail ? { ok: false, error: '모델을 불러올 수 없습니다.' } : success();
  });
  const status = D.one(root, 'recall-status');
  assert.match(status.textContent, /모델을 준비하는 중/);
  api.push(recallState({ ready: true, loading: false }), 2);
  assert.equal(status.hidden, true);
  await input(search, '기억 검색');
  await form.fire('submit');
  const error = D.one(root, 'recall-error');
  assert.equal(error.hidden, false);
  assert.equal(error.getAttribute('role'), 'alert');
  assert.equal(error.textContent, '모델을 불러올 수 없습니다.');
  fail = false;
  await form.fire('submit');
  assert.equal(D.one(root, 'recall-error').hidden, true);
  assert.match(status.textContent, /관련 기억을 찾지 못했습니다/);
});
