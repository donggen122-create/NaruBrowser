'use strict';

const assert = require('node:assert/strict');
const test = require('node:test');
const D = require('./fake-dom.cjs');
const delay = () => new Promise((resolve) => setImmediate(resolve));
const ready = D.sampleAi;
const at = Date.UTC(2026, 10, 20);
const entry = { id: 'm-1', text: '<img src=x>', enabled: true, source: { kind: 'user' }, updated_at_ms: at };
const fact = { id: 'fact-1', text: '회의 시간을 옮겼다.', conversation_id: 'c-1', row_id: 11, row_at: at, at_ms: at };
const topic = { topic: '업무', text: '회의 시간 변경', source_ids: [fact.id] };
const run = { id: 'run-1', at_ms: at, changed: 0, can_revert: true };

function fixture(hash, state = ready(), reply = () => ({ ok: true })) {
  const api = D.fakeApi((command) => command.type === 'ai_status' ? { ok: true } : reply(command));
  const mounted = D.mountSettings({ hash, api });
  const { doc, root } = mounted;
  if (state) api.push(state);
  return {
    ...mounted,
    get commands() { return api.commands.filter(({ type }) => type !== 'ai_status'); },
    push: api.push,
    one: (role) => D.one(root, role),
    byId: (id) => doc.getElementById(id),
  };
}

async function enter(node, value) {
  node.value = value;
  await node.fire('input');
}

test('plugin tabs mount only their own view and release listeners on navigation', async () => {
  const ai = ready({ agent_settings: {}, mcp: { servers: [] } });
  const f = fixture('#skills', ai, (cmd) => (
    cmd.type === 'ai_skills_list' ? { ok: true, skills: [] } : { ok: false, error: 'unexpected' }
  ));
  await delay();
  assert.equal(f.win.location.hash, '#plugins/skills');
  assert.deepEqual(f.api.commands, [{ type: 'ai_status' }, { type: 'ai_skills_list' }]);
  assert.ok(f.byId('settings-row-personal-skills'));
  const selected = () => D.all(f.root, (node) => node.className === 'settings-tab' && node.getAttribute('aria-current') === 'page');
  assert.deepEqual(selected().map((node) => node.textContent), ['스킬']);
  const [skillsSubscription] = f.api.subscribers;
  const mcpTab = D.all(f.root, (node) => node.className === 'settings-tab' && node.textContent === 'MCP 서버')[0];
  await mcpTab.click();
  f.push(ai);
  await delay();
  assert.deepEqual(selected().map((node) => node.textContent), ['MCP 서버']);
  assert.ok(f.byId('settings-row-mcp-servers'));
  assert.equal(f.byId('settings-row-personal-skills'), null);
  assert.deepEqual(f.commands, [{ type: 'ai_skills_list' }]);
  assert.equal(f.api.subscribers.size, 1);
  assert.equal(f.api.subscribers.has(skillsSubscription), false);
  f.page.dispose();
  assert.equal(f.api.subscribers.size, 0);
});

test('overview uses actual memory sources and issues only requested memory commands', async () => {
  const state = ready({
    memory: { items: [entry], trash: [{ id: 't-1', text: '예전 메모', deleted_at_ms: at }] },
    episodes: { items: [fact] }, dream: { topics: [topic] },
  });
  const f = fixture('#memory', state);
  await delay();
  assert.deepEqual(f.commands, []);
  assert.equal(f.one('memory-item-text').textContent, entry.text);
  assert.equal(f.one('memory-source').textContent, '직접 입력');
  assert.equal(f.one('episode-text').textContent, fact.text);
  assert.equal(f.one('dream-topic-text').textContent, topic.text);
  assert.equal(D.byRole(f.root, 'dream-run').length, 0);
  assert.equal(D.byRole(f.root, 'episode-enable').length, 0);

  await f.one('memory-add-open').click();
  assert.equal(f.doc.activeElement, f.one('memory-add-text'));
  await enter(f.one('memory-add-text'), '새 기억');
  await f.one('memory-add-save').click();
  assert.equal(f.doc.activeElement, f.one('memory-add-open'));
  const toggle = f.one('memory-item-enable');
  toggle.checked = false;
  await toggle.fire('change');
  await f.one('memory-edit').click();
  await enter(f.one('memory-edit-text'), '고친 기억');
  await f.one('memory-edit-save').click();
  await f.one('memory-delete').click();
  await f.one('memory-trash-toggle').click();
  await f.one('memory-restore').click();
  await f.one('memory-purge').click();
  assert.equal(f.doc.activeElement.textContent, '취소');
  assert.equal(f.commands.some(({ type }) => type === 'ai_memory_purge'), false);
  await f.one('memory-purge-confirm').click();
  await f.one('memory-import-open').click();
  await enter(f.one('memory-import-text'), '- 가져온 기억');
  await f.one('memory-import-send').click();
  assert.deepEqual(f.commands, [
    { type: 'ai_memory_add', text: '새 기억' },
    { type: 'ai_memory_update', id: entry.id, enabled: false },
    { type: 'ai_memory_update', id: entry.id, text: '고친 기억' },
    { type: 'ai_memory_delete', id: entry.id },
    { type: 'ai_memory_restore', id: 't-1' },
    { type: 'ai_memory_purge' },
    { type: 'ai_memory_import', markdown: '- 가져온 기억' },
  ]);
  await f.one('episode-source-link').click();
  assert.deepEqual(f.commands.at(-1), { type: 'ai_select_conversation', id: fact.conversation_id });
  assert.deepEqual(f.chrome.log.updated, [[7, {
    url: `chrome-extension://naru/conversation.html#naru-memory-source=${fact.row_id}.${fact.row_at}.${fact.conversation_id}`,
  }]]);
  f.page.dispose();
});

test('overview distinguishes a failed lookup, loading and an empty store', async () => {
  const f = fixture('#memory', null);
  f.api.onConn(false);
  await delay();
  const content = f.byId('settings-section-memory-overview');
  assert.match(D.text(content.children[0]), /불러오지 못했습니다/);
  assert.equal(content.children[1].hidden, true);
  f.api.onConn(true);
  assert.match(D.text(content.children[0]), /불러오는 중/);
  f.push(ready({ memory: { error: '기억 파일을 읽지 못했습니다.' } }));
  assert.equal(f.one('memory-error').hidden, false);
  assert.equal(f.one('memory-empty').hidden, true);
  assert.equal(f.one('memory-add-open').disabled, true);
  f.push(ready());
  assert.equal(f.one('memory-error').hidden, true);
  assert.equal(f.one('memory-empty').hidden, false);
  assert.deepEqual(f.commands, []);
  f.page.dispose();
});

test('history shows actual run IDs and counts and never runs cleanup on mount', async () => {
  const f = fixture('#memory-history', ready({
    episodes: { items: [fact] },
    dream: { available: true, topics: [topic], history: [run, { id: 'run-2' }] },
  }));
  await delay();
  const [first, second] = D.byRole(f.root, 'dream-history-meta');
  assert.match(first.textContent, /^run-1 · .+ · 변경 0개$/);
  assert.equal(second.textContent, 'run-2');
  assert.equal(D.byRole(f.root, 'dream-topic').length, 0);
  assert.deepEqual(f.commands, []);
  await f.one('dream-run').click();
  await D.byRole(f.root, 'dream-revert')[0].click();
  assert.deepEqual(f.commands, [{ type: 'ai_dream_run' }, { type: 'ai_dream_revert', id: run.id }]);
  f.page.dispose();
});

test('memory policy writes the separate consent and the exact retention values', async () => {
  const ai = { agent_settings: {}, memory: { enabled: true }, episodes: { enabled: false, retention_days: 30 } };
  const f = fixture('#memory-configure', ready(ai), (command) => {
    if (command.type === 'ai_episode_retention') ai.episodes.retention_days = command.days;
    else if (command.type === 'ai_episode_enable') ai.episodes.enabled = command.enabled;
    else if (command.type === 'ai_memory_enable') ai.memory.enabled = command.enabled;
    f.push(ready(ai));
    return { ok: true };
  });
  await delay();
  const row = (id) => f.byId(`settings-row-${id}`);
  const find = (root, name, value) => D.all(root, (node) => node.getAttribute(name) === value)[0];
  const memory = find(row('memory-enabled'), 'role', 'switch');
  const episodic = find(row('episodic-memory-enabled'), 'role', 'switch');
  const retention = find(row('episodic-retention'), 'aria-haspopup', 'listbox');
  assert.match(D.text(row('memory-enabled')), /대화에서 기억을 생성하고 사용합니다\./);
  assert.match(D.text(row('episodic-retention')), /일별 관찰 기록을 보관할 기간입니다\./);
  assert.deepEqual(f.commands, []);
  await episodic.click();
  const dialog = find(f.root, 'role', 'dialog');
  assert.equal(dialog.hidden, false);
  assert.match(D.text(dialog), /질문과 답변 텍스트를 같은 모델에 한 번 더 보냅니다/);
  assert.deepEqual(f.commands, []);
  const buttons = D.all(dialog, (node) => node.tagName === 'BUTTON');
  await buttons[0].click();
  assert.deepEqual(f.commands, []);
  await episodic.click();
  await buttons[1].click();
  assert.equal(episodic.getAttribute('aria-checked'), 'true');
  async function select(id) {
    await retention.click();
    await D.all(row('episodic-retention'), (node) => node.getAttribute('role') === 'option' && node.getAttribute('data-id') === id)[0].click();
    await delay();
  }
  await select('0');
  await select('90');
  await select('30');
  await memory.click();
  assert.equal(memory.getAttribute('aria-checked'), 'false');
  assert.deepEqual(f.commands, [
    { type: 'ai_episode_enable', enabled: true },
    { type: 'ai_episode_retention', days: 0 },
    { type: 'ai_episode_retention', days: 90 },
    { type: 'ai_episode_retention', days: 30 },
    { type: 'ai_memory_enable', enabled: false },
  ]);
  f.page.dispose();
});

test('opening context awareness delegates to the protected document without reading any data', async () => {
  const f = fixture('#memory-history');
  await delay();
  const link = D.all(f.root, (node) => node.getAttribute('href') === 'context-activity.html#settings-context')[0];
  await link.click();
  assert.deepEqual(f.assigned, [['assign', 'context-activity.html#settings-context']]);
  assert.deepEqual(f.commands, []);
  f.page.dispose();

  const direct = D.mountSettings({ hash: '#context-awareness' });
  assert.deepEqual(direct.assigned, [['replace', 'context-activity.html#settings-context']]);
  assert.equal(direct.api.subscribers.size, 0);
  assert.deepEqual(direct.api.commands, []);
  direct.page.dispose();
});
