'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const { setTimeout: delay } = require('node:timers/promises');
const D = require('./fake-dom.cjs');
const V = require('../../cef-host/extension/ai-view.js');

const topic = { topic: '취향', text: '<b>아침에는 차를 마신다.</b>', source_ids: ['fact-1', 'expired', 'no-row'] };
const fact = { id: 'fact-1', text: '사용자는 아침에 차를 마신다.', conversation_id: 'c 2/x', row_id: 20, row_at: 1300 };
const olderFact = { id: 'no-row', text: '사용자는 커피도 마신다.', conversation_id: 'c 2/x' };
const latest = { id: 'run-2', at_ms: 1794470000000, model: 'gpt-x', automatic: true, changed: 1, reverted: false, can_revert: true };
const prior = { ...latest, id: 'run-1', automatic: false, changed: 0, can_revert: false };
const state = (dream, over = {}) => D.sampleAi({ dream, agent_settings: {}, episodes: { items: [fact, olderFact] }, ...over });

async function mount(t, hash, role, ai, reply) {
  const f = D.mountSettings({ hash, api: D.fakeApi(reply) });
  const { api, root, page, win } = f;
  t.after(() => page.dispose());
  // Memory surfaces load through a dynamic import, and tools subscribes after that import.
  const deadline = Date.now() + 2000;
  while (!D.byRole(root, role).length && Date.now() < deadline) await delay(5);
  D.one(root, role);
  assert.equal(win.location.hash, hash);
  assert.equal(api.subscribers.size, 1);
  api.push(ai);
  assert.deepEqual(api.commands.splice(0), [{ type: 'ai_status' }], `${hash} only reads state on entry`);
  return f;
}

test('consolidation defaults to off and normalizes malformed and duplicate setting records', () => {
  const defaults = { automatic: false, running: false, available: false, topics: [], history: [], error: '', notice: '' };
  for (const dream of [undefined, null, [], 'invalid']) assert.deepEqual(V.normalizeAi({ dream }).dream, defaults);
  const actual = V.normalizeAi({ dream: {
    automatic: 'true', running: 1, available: true, error: true, notice: true,
    topics: [null, { topic: ' ', text: '기억' }, { ...topic, source_ids: ['fact-1', 'fact-1', '', 7] }, topic],
    history: [null, latest, { ...latest, at_ms: 0 }, { ...prior, at_ms: Number.MAX_SAFE_INTEGER, changed: -1 }],
  } }).dream;
  assert.deepEqual(actual, { ...defaults, available: true, topics: [{ ...topic, source_ids: ['fact-1'] }], history: [latest, { ...prior, at_ms: null, changed: null }] });
});

test('#memory-history discloses the model-bound data before an explicit run', async (t) => {
  const { root, api } = await mount(t, '#memory-history', 'dream-run', state({ available: true }));
  const start = D.one(root, 'dream-run');
  assert.equal(start.textContent, '지금 정리');
  assert.equal(start.disabled, false);
  const disclosure = D.one(root, 'dream-disclosure');
  assert.equal(disclosure.hidden, false);
  assert.ok(start.getAttribute('aria-describedby').split(' ').includes(disclosure.getAttribute('id')));
  assert.match(disclosure.textContent, /최근 14일.*최신 80개까지 현재 선택한 모델에 보내/);
  assert.match(disclosure.textContent, /입력 한도가 더 작으면 최근 일화부터 사용/);
  assert.equal(D.byRole(root, 'dream-auto').length, 0);
  api.push(state(undefined), 2);
  assert.equal(start.disabled, true);
  await start.click();
  assert.deepEqual(api.commands, []);

  api.push(state({ automatic: true, available: true }), 3);
  assert.equal(start.disabled, false);
  assert.deepEqual(api.commands, []);
  await start.click();
  const notice = '새로 정리할 내용이 없습니다.';
  api.push(state({ automatic: true, running: true, available: true, notice }), 4);
  assert.match(D.one(root, 'dream-status').textContent, /정리하고 있습니다/);
  assert.equal(start.disabled, true);
  await start.click();
  assert.deepEqual(api.commands, [{ type: 'ai_dream_run' }]);
  api.push(state({ available: true, notice }), 5);
  assert.equal(D.one(root, 'dream-status').textContent, notice);
  assert.equal(D.byRole(root, 'dream-history-row').length, 0);
  api.push(state({ available: true, notice, error: '정리를 완료하지 못했습니다.' }), 6);
  assert.equal(D.one(root, 'dream-status').hidden, true);
  assert.equal(D.one(root, 'dream-error').textContent, '정리를 완료하지 못했습니다.');
});

test('#memory-tools shows the saved automatic setting and conditions and lets users turn it off', async (t) => {
  const { doc, root, api } = await mount(t, '#memory-tools', 'dream-auto', state({
    automatic: true, available: true, history: [latest],
  }, { memory: { enabled: false } }));
  const auto = D.one(root, 'dream-auto');
  assert.equal(auto.checked, true);
  assert.equal(auto.disabled, false);
  assert.match(D.text(auto.parentNode), /일화 자동 정리/);
  const schedule = doc.getElementById('dream-schedule');
  assert.equal(schedule.hidden, false);
  assert.ok(auto.getAttribute('aria-describedby').split(' ').includes('dream-schedule'));
  assert.match(schedule.textContent, /새 대화가 5개.*하루가 지나면/);
  assert.match(schedule.textContent, /기억 사용이 켜져 있고.*선택한 모델을 사용할 수 있으며.*최근 일화 사실이 2개 이상/);
  for (const role of ['dream-run', 'dream-revert', 'dream-history-row']) assert.equal(D.byRole(root, role).length, 0);

  auto.checked = false;
  await auto.fire('change');
  assert.deepEqual(api.commands, [{ type: 'ai_dream_auto', enabled: false }]);
  assert.equal(auto.checked, true, 'checkbox follows the host state');
  api.push(state({ automatic: false }), 2);
  assert.equal(auto.checked, false);

  auto.checked = true;
  await auto.fire('change');
  assert.equal(auto.checked, false);
  api.push(state({ automatic: true }), 3);
  assert.equal(auto.checked, true);
  assert.deepEqual(api.commands, [
    { type: 'ai_dream_auto', enabled: false },
    { type: 'ai_dream_auto', enabled: true },
  ]);
});

test('#memory topics preserve disclosure and focus, report source failure and open the precise stored row', async (t) => {
  const dream = { topics: [topic] };
  let fail = true;
  const errorText = '출처 대화를 열지 못했습니다.';
  const { doc, root, api, chrome } = await mount(t, '#memory', 'dream-topics', state(dream), (command) => {
    if (command.type === 'ai_select_conversation' && fail) return { ok: false, error: errorText };
    return { ok: true };
  });
  const disclosure = D.one(root, 'dream-sources');
  const topicRow = D.one(root, 'dream-topic');
  const source = D.byRole(root, 'dream-source-link').find((el) => !el.hidden);
  const unavailable = D.byRole(root, 'dream-source-unavailable').filter((el) => !el.hidden);
  assert.equal(D.one(root, 'dream-topic-title').textContent, topic.topic);
  assert.equal(D.one(root, 'dream-topic-text').textContent, topic.text);
  assert.ok(!D.tags(topicRow).includes('B'));
  assert.equal(source.textContent, fact.text);
  assert.match(unavailable[0].textContent, /만료되었거나 삭제된 일화/);
  assert.match(unavailable[1].textContent, /사용자는 커피도 마신다.*원문을 열 수 없음/);
  assert.equal(D.byRole(root, 'memory-item-text').length, 0);
  for (const role of ['dream-run', 'dream-revert', 'dream-auto']) assert.equal(D.byRole(root, role).length, 0);
  disclosure.open = true;
  source.focus();
  api.push(state({ ...dream, error: '모델 오류' }), 2);
  assert.equal(D.one(root, 'dream-topic'), topicRow);
  assert.equal(D.one(root, 'dream-sources'), disclosure);
  assert.equal(disclosure.open, true);
  assert.equal(doc.activeElement, source);
  assert.equal(D.one(root, 'dream-error').textContent, '모델 오류');

  chrome.openTabs.push({ id: 3, windowId: 9, url: 'chrome-extension://naru/conversation.html' });
  const select = { type: 'ai_select_conversation', id: fact.conversation_id };
  await source.click();
  const message = D.one(root, 'dream-message');
  const [topics] = D.all(root, (el) => el.getAttribute('aria-labelledby') === 'dream-heading');
  assert.equal(topics.hidden, false);
  assert.ok(topics.contains(topicRow) && topics.contains(message));
  assert.equal(message.hidden, false);
  assert.equal(message.getAttribute('role'), 'alert');
  assert.equal(message.textContent, errorText);
  assert.deepEqual(api.commands, [select]);
  assert.deepEqual(chrome.log.updated, []);
  assert.deepEqual(chrome.log.messages, []);

  fail = false;
  await source.click();
  assert.equal(message.hidden, true);
  assert.deepEqual(chrome.log.updated, [[3, { active: true }]]);
  assert.deepEqual(chrome.log.windows, [[9, { focused: true }]]);
  assert.deepEqual(chrome.log.messages.filter((item) => item.type === 'naru:memory-source-open'), [
    { type: 'naru:memory-source-open', tab_id: 3, conversation_id: fact.conversation_id, row_id: fact.row_id, row_at: fact.row_at },
  ]);
  api.push(state(dream, { episodes: { items: [] } }), 3);
  assert.equal(source.hidden, true);
  assert.equal(D.byRole(root, 'dream-source-unavailable').filter((el) => !el.hidden).length, 3);
  await source.click();
  assert.deepEqual(api.commands, [select, select]);
});

test('#memory-history stays available when memory or the runtime is off and reverts only the selected run', async (t) => {
  const dream = { automatic: true, topics: [topic], history: [latest, prior] };
  let fail = true;
  const { root, api } = await mount(t, '#memory-history', 'dream-history', state(dream, { memory: { enabled: false } }),
    () => fail ? { ok: false, error: '다시 시도하세요.' } : { ok: true });
  const rows = D.byRole(root, 'dream-history-row');
  const [undo, oldUndo] = rows.map((row) => D.one(row, 'dream-revert'));
  assert.equal(D.one(root, 'dream-run').disabled, true);
  assert.match(D.one(root, 'dream-status').textContent, /기억 사용을 켜세요/);
  assert.equal(D.byRole(root, 'dream-topic').length, 0);
  assert.deepEqual(rows.map((row) => row.getAttribute('data-id')), [latest.id, prior.id]);
  assert.match(D.one(rows[0], 'dream-history-meta').textContent, /run-2.*2026.*변경 1개/);
  assert.equal(oldUndo.hidden, true);
  assert.equal(undo.disabled, false);
  await oldUndo.click();
  assert.deepEqual(api.commands, []);
  await undo.click();
  assert.equal(D.one(root, 'dream-message').textContent, '다시 시도하세요.');
  const revert = { type: 'ai_dream_revert', id: latest.id };
  assert.deepEqual(api.commands, [revert]);

  fail = false;
  const runtimeOff = { agent_settings: undefined };
  api.push(state(dream, runtimeOff), 2);
  assert.match(D.one(root, 'dream-status').textContent, /v1 대화/);
  assert.equal(D.byRole(root, 'dream-revert')[0], undo);
  await undo.click();
  assert.equal(D.one(root, 'dream-message').hidden, true);
  const notice = '일화 정리를 되돌렸습니다.';
  api.push(state({ ...dream, notice, topics: [], history: [{ ...latest, reverted: true, can_revert: false }, prior] }, runtimeOff), 3);
  assert.equal(D.one(root, 'dream-status').textContent, notice);
  assert.equal(undo.hidden, true);
  assert.match(D.byRole(root, 'dream-history-meta')[0].textContent, /되돌림/);
  await undo.click();
  assert.deepEqual(api.commands, [revert, revert]);
});
