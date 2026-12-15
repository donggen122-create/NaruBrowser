'use strict';
// R9-3b: what was added to the message queue and to steering, on the page side (docs/CEF_R9_SESSIONS.md 3):
// the setting "후속 입력 방식", Enter / Ctrl+Enter while a run goes on, "지금 보내기", moving a waiting message
// (drag and keyboard), the paused line with "이어서", and the dialog for a new message while the queue is paused.
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const ext = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const P = require(path.join(ext, 'pages.js'));

const flush = async () => { for (let i = 0; i < 4; i += 1) await new Promise((resolve) => setImmediate(resolve)); };
const QUEUE_CMDS = ['ai_session_queue_send_now', 'ai_session_queue_move', 'ai_session_queue_update', 'ai_session_queue_remove', 'ai_session_continue'];

function v1Ai(over = {}, followUp = 'queue') {
  const ai = D.sampleAi({ messages: [], agent_settings: { default_permission_mode: 'guard', follow_up_behavior: followUp } });
  ai.workspace.conversations[0].runtime = 'v1';
  ai.session = { id: 'c1', status: 'idle', permission_mode: 'guard', final_confirm: false, run_id: null, last_row_id: null, live: null, running_tools: [], todos: [], queued: [], steering: [], open_turn_id: null, queue_paused: false, retry: null, error: null, ...over };
  return ai;
}
const items = (...stamps) => stamps.map((timestamp) => ({ timestamp, text: `글 ${timestamp}` }));

function mount(name = 'conversation', reply = () => undefined) {
  const doc = D.makeDoc();
  const win = D.fakeWin();
  let ai;
  const api = D.fakeApi((cmd) => {
    const custom = reply(cmd);
    if (custom !== undefined) return custom;
    if (cmd.type === 'ai_side_chat_state') {
      return { ok: true, provider: ai.provider, model: ai.model, side_chats: [], session: ai.session };
    }
    return cmd.type === 'ai_session_rows' ? { ok: true, revision: 1, rows: [], more: false } : { ok: true, revision: 1 };
  });
  P.PAGES[name]({ doc, win, chrome: D.fakeChrome(), api });
  api.commands.length = 0;
  const m = { api, doc, root: doc.app };
  m.push = async (over, followUp) => {
    ai = v1Ai(over, followUp);
    api.push(ai);
    await flush();
  };
  m.one = (role) => D.one(m.root, role);
  m.role = (role) => D.byRole(m.root, role);
  m.sent = () => api.commands.filter((c) => !['ai_session_rows', 'ai_context_tabs', 'ai_context_selection', 'ai_side_chat_state'].includes(c.type));
  m.queueSent = () => api.commands.filter((c) => QUEUE_CMDS.includes(c.type));
  m.type = async (value) => { const prompt = m.one('prompt'); prompt.value = value; await prompt.fire('input'); };
  m.key = async (init) => { await m.one('prompt').fire('keydown', init); await flush(); };
  m.item = (index) => m.role('queued-item')[index];
  return m;
}

// ---- Enter and Ctrl+Enter while a run goes on ---------------------------------------------------------------

for (const name of ['conversation', 'sidepanel']) {
  test(`${name}: Enter follows the setting (no steer key), Ctrl+Enter and Cmd+Enter steer and name the open turn`, async () => {
    for (const followUp of ['queue', 'steer']) {
      const m = mount(name);
      const commandType = name === 'sidepanel' ? 'ai_side_chat_send' : 'ai_send';
      await m.push({ status: 'running', open_turn_id: 'turn-7' }, followUp);
      await m.type('이어서 해 줘');
      await m.key({ key: 'Enter' });
      assert.deepEqual(m.sent().map((c) => [c.type, c.prompt, c.steer, c.expected_turn_id, c.clear_queue]), [[commandType, '이어서 해 줘', undefined, undefined, undefined]], followUp);
      assert.equal(Object.prototype.hasOwnProperty.call(m.sent()[0], 'steer'), false);
      await m.type('끼워 넣기');
      await m.key({ key: 'Enter', ctrlKey: true });
      await m.type('메타로');
      await m.key({ key: 'Enter', metaKey: true });
      assert.deepEqual(m.sent().slice(1).map((c) => [c.type, c.prompt, c.steer, c.expected_turn_id]),
        [[commandType, '끼워 넣기', true, 'turn-7'], [commandType, '메타로', true, 'turn-7']], followUp);
      if (name === 'sidepanel') {
        for (const command of m.sent()) {
          assert.equal(command.parent_id, 'c1');
          assert.equal(command.conversation_id, 'c1');
        }
      }
    }
  });
}

test('a steered message has no expected_turn_id without an open turn; Ctrl+Enter in an idle session steers nothing', async () => {
  const m = mount();
  await m.push({ status: 'running', open_turn_id: null });
  await m.type('a');
  await m.key({ key: 'Enter', ctrlKey: true });
  assert.deepEqual(m.sent().map((c) => [c.steer, 'expected_turn_id' in c]), [[true, false]]);
  const idle = mount();
  await idle.push({ status: 'idle', open_turn_id: 'turn-1' });
  await idle.type('b');
  await idle.key({ key: 'Enter', ctrlKey: true });
  assert.deepEqual(idle.sent().map((c) => ['steer' in c, 'expected_turn_id' in c]), [[false, false]]);
});

test('the send button says what Enter does now: queue or steer', async () => {
  const look = (m) => ({ title: m.one('send').attributes.title, name: m.one('send').attributes['aria-label'], mode: m.one('send').getAttribute('data-mode') });
  const queue = mount();
  await queue.push({ status: 'running' }, 'queue');
  await queue.type('다음');
  assert.deepEqual(look(queue), { title: 'Enter: 대기열에 추가, Ctrl+Enter: 바로 끼워 넣기', name: '대기열에 추가', mode: 'queue' });
  const steer = mount();
  await steer.push({ status: 'running' }, 'steer');
  await steer.type('다음');
  assert.deepEqual(look(steer), { title: 'Enter와 Ctrl+Enter: 진행 중인 실행에 끼워 넣기', name: '끼워 넣기', mode: 'queue' });
  // the stop square and an idle session are not changed by the setting
  await steer.type('');
  assert.equal(look(steer).name, '중지');
  await steer.push({ status: 'idle' }, 'steer');
  await steer.type('다음');
  assert.equal(look(steer).name, '보내기');
});

// ---- the paused line -----------------------------------------------------------------------------------------

test('queue_paused shows "중단해서 대기열이 멈췄습니다" with 이어서 above the list; 이어서 sends ai_session_continue', async () => {
  const m = mount();
  await m.push({ status: 'interrupted', queued: items(1, 2), queue_paused: true });
  const line = m.one('queued-paused');
  assert.equal(line.hidden, false);
  assert.equal(line.attributes.role, 'status');
  assert.equal(m.one('queued-paused-text').textContent, '중단해서 대기열이 멈췄습니다');
  assert.equal(m.one('queued-resume').textContent, '이어서');
  assert.equal(m.one('queued-resume').tagName, 'BUTTON');
  const order = D.all(m.one('queued'), (e) => ['queued-paused', 'queued-list'].includes(e.attributes['data-role'])).map((e) => e.attributes['data-role']);
  assert.deepEqual(order, ['queued-paused', 'queued-list']);
  await m.one('queued-resume').click();
  await flush();
  assert.deepEqual(m.queueSent(), [{ type: 'ai_session_continue', conversation_id: 'c1' }]);
  await m.push({ status: 'running', queued: items(1, 2), queue_paused: false });
  assert.equal(m.one('queued-paused').hidden, true);
});

test('이어서: a refusal is shown in the list error line as it is', async () => {
  const m = mount('conversation', (cmd) => (cmd.type === 'ai_session_continue' ? { ok: false, error: '이어서 보낼 수 없습니다.', revision: 1 } : undefined));
  await m.push({ status: 'interrupted', queued: items(1), queue_paused: true });
  await m.one('queued-resume').click();
  await flush();
  assert.equal(m.one('queued-error').hidden, false);
  assert.equal(m.one('queued-error').textContent, '이어서 보낼 수 없습니다.');
});

// ---- 지금 보내기, the handle, the disabled state --------------------------------------------------------------

test('queued item: 지금 보내기 with its tooltip sends ai_session_queue_send_now; the refusal is shown as it is', async () => {
  let refuse = false;
  const m = mount('conversation', (cmd) => (cmd.type === 'ai_session_queue_send_now' && refuse ? { ok: false, error: '이 대기 메시지는 이미 보냈거나 지워졌거나 바뀌었습니다.', revision: 1 } : undefined));
  await m.push({ status: 'running', queued: items(11, 12) });
  const button = D.one(m.item(1), 'queued-send-now');
  assert.equal(button.tagName, 'BUTTON');
  assert.equal(button.attributes.type, 'button');
  assert.equal(button.textContent, '지금 보내기');
  assert.equal(button.attributes.title, '차례를 기다리지 않고 다음 기회에 보냅니다');
  assert.equal(button.attributes['aria-label'], '대기 중인 메시지 지금 보내기: 글 12');
  // tab order inside the line: text, 지금 보내기, 고치기, 빼기
  const order = D.all(m.item(0), (e) => e.tagName === 'BUTTON' && e.attributes['data-role'] !== 'queued-handle').map((e) => e.attributes['data-role']);
  assert.deepEqual(order.slice(0, 3), ['queued-send-now', 'queued-edit', 'queued-remove']);
  await button.click();
  await flush();
  assert.deepEqual(m.queueSent(), [{ type: 'ai_session_queue_send_now', timestamp: 12, conversation_id: 'c1' }]);
  assert.equal(m.one('queued-error').hidden, true);
  refuse = true;
  await button.click();
  await flush();
  assert.equal(m.one('queued-error').textContent, '이 대기 메시지는 이미 보냈거나 지워졌거나 바뀌었습니다.');
  assert.equal(m.one('queued-error').attributes.role, 'alert');
});

test('queued item: the handle shows only with two or more waiting and names the message', async () => {
  const m = mount();
  await m.push({ status: 'running', queued: items(1) });
  assert.equal(D.one(m.item(0), 'queued-handle').hidden, true);
  await m.push({ status: 'running', queued: [{ timestamp: 1, text: '첫째' }, { timestamp: 2, text: '둘째' }] });
  const handles = m.role('queued-handle');
  assert.deepEqual(handles.map((h) => h.hidden), [false, false]);
  assert.deepEqual(handles.map((h) => h.attributes['aria-label']), ['대기 메시지 순서 바꾸기: 첫째', '대기 메시지 순서 바꾸기: 둘째']);
  assert.equal(handles[0].tagName, 'BUTTON');
  assert.equal(handles[0].attributes.draggable, 'true');
  await m.push({ status: 'running', queued: [{ timestamp: 3, text: '', attachments: [{ type: 'file', name: 'a' }] }, { timestamp: 4, text: 'x' }] });
  assert.equal(m.role('queued-handle')[0].attributes['aria-label'], '대기 메시지 순서 바꾸기: 첨부가 있는 메시지');
  assert.equal(D.one(m.item(0), 'queued-text').textContent, '첨부가 있는 메시지');
});

test('keyboard: ArrowDown / ArrowUp on the focused handle move the item one place; the ends do nothing', async () => {
  const m = mount();
  await m.push({ status: 'running', queued: items(1, 2, 3) });
  const handle = (index) => D.one(m.item(index), 'queued-handle');
  const press = async (index, key) => { await handle(index).fire('keydown', { key }); await flush(); };
  const moves = () => m.queueSent().map((c) => [c.type, c.timestamp, c.before_timestamp, c.conversation_id]);
  await press(0, 'ArrowDown'); // first -> after the second = before the third
  await press(1, 'ArrowDown'); // second -> to the end
  await press(2, 'ArrowUp'); // third -> before the second
  await press(1, 'ArrowUp'); // second -> before the first
  assert.deepEqual(moves(), [
    ['ai_session_queue_move', 1, 3, 'c1'],
    ['ai_session_queue_move', 2, null, 'c1'],
    ['ai_session_queue_move', 3, 2, 'c1'],
    ['ai_session_queue_move', 2, 1, 'c1'],
  ]);
  const before = m.queueSent().length;
  await press(0, 'ArrowUp'); // already first
  await press(2, 'ArrowDown'); // already last
  await press(0, 'Home');
  assert.equal(m.queueSent().length, before);
  const event = await handle(1).fire('keydown', { key: 'ArrowDown' });
  assert.equal(event.prevented, true, 'the page does not scroll');
});

test('keyboard: a refused move is shown as the core words it; an IME key moves nothing', async () => {
  const m = mount('conversation', (cmd) => (cmd.type === 'ai_session_queue_move' ? { ok: false, error: '대기열이 바뀌었습니다. 다시 옮겨 주세요.', revision: 1 } : undefined));
  await m.push({ status: 'running', queued: items(1, 2) });
  await D.one(m.item(0), 'queued-handle').fire('keydown', { key: 'ArrowDown', isComposing: true });
  assert.equal(m.queueSent().length, 0);
  await D.one(m.item(0), 'queued-handle').fire('keydown', { key: 'ArrowDown' });
  await flush();
  assert.equal(m.queueSent().length, 1);
  assert.equal(m.one('queued-error').textContent, '대기열이 바뀌었습니다. 다시 옮겨 주세요.');
  assert.equal(D.one(m.item(0), 'queued-handle').disabled, false);
});

test('drag and drop: dropping on the upper half puts the item before, on the lower half after; the same place sends nothing', async () => {
  const m = mount();
  await m.push({ status: 'running', queued: items(1, 2, 3) });
  m.role('queued-item').forEach((row) => { row.getBoundingClientRect = () => ({ top: 100, height: 20 }); });
  const transfer = () => ({ data: {}, setData(k, v) { this.data[k] = v; } });
  const drag = async (from, onto, clientY) => {
    const t = transfer();
    await D.one(m.item(from), 'queued-handle').fire('dragstart', { dataTransfer: t });
    const over = await m.item(onto).fire('dragover', { dataTransfer: t, clientY });
    const marked = m.item(onto).attributes['data-drop'];
    await m.item(onto).fire('drop', { dataTransfer: t, clientY });
    await D.one(m.item(from), 'queued-handle').fire('dragend', {});
    await flush();
    return { over, marked, t };
  };
  const first = await drag(0, 2, 118); // lower half of the third: to the end
  assert.equal(first.over.prevented, true);
  assert.equal(first.marked, 'after');
  assert.equal(first.t.data['text/plain'], '1');
  await drag(2, 0, 101); // upper half of the first: before the first
  await drag(0, 1, 101); // before the second: where it already is
  await drag(0, 0, 101); // onto itself
  await drag(0, 1, 119); // lower half of the second = before the third
  assert.deepEqual(m.queueSent().map((c) => [c.timestamp, c.before_timestamp]), [[1, null], [3, 1], [1, 3]]);
  assert.equal(m.item(0).attributes['data-drop'], undefined);
  // a drop that did not start at a handle is ignored
  await m.item(1).fire('drop', { clientY: 101 });
  assert.equal(m.queueSent().length, 3);
});

test('while one command is in flight the other controls of the list are disabled; they come back after the reply', async () => {
  let release;
  const gate = new Promise((resolve) => { release = resolve; });
  const m = mount('conversation', (cmd) => (cmd.type === 'ai_session_queue_send_now' ? gate.then(() => ({ ok: true, revision: 1 })) : undefined));
  await m.push({ status: 'running', queued: items(1, 2), queue_paused: true });
  const controls = () => ['queued-send-now', 'queued-edit', 'queued-remove', 'queued-handle'].flatMap((role) => m.role(role)).concat([m.one('queued-resume')]);
  assert.ok(controls().every((c) => c.disabled === false));
  const pending = D.one(m.item(0), 'queued-send-now').click();
  await flush();
  assert.ok(controls().length === 9);
  assert.ok(controls().every((c) => c.disabled === true), 'all disabled');
  // nothing else goes out meanwhile
  await D.one(m.item(1), 'queued-remove').click();
  await D.one(m.item(0), 'queued-handle').fire('keydown', { key: 'ArrowDown' });
  assert.deepEqual(m.queueSent().map((c) => c.type), ['ai_session_queue_send_now']);
  release();
  await pending;
  await flush();
  assert.ok(controls().every((c) => c.disabled === false), 'enabled again');
});

test('after a keyboard move the focus goes back to the handle of the moved item', async () => {
  const m = mount();
  await m.push({ status: 'running', queued: items(1, 2) });
  await D.one(m.item(0), 'queued-handle').fire('keydown', { key: 'ArrowDown' });
  await flush();
  assert.equal(m.doc.activeElement, D.one(m.item(0), 'queued-handle'));
});

// ---- a new message while the queue is paused -----------------------------------------------------------------

const pausedOver = { status: 'interrupted', queued: items(1, 2, 3), queue_paused: true };

test('paused: a new message asks first; the dialog has the text, three choices, and nothing is sent yet', async () => {
  const m = mount();
  await m.push(pausedOver);
  await m.type('새 메시지');
  await m.key({ key: 'Enter' });
  assert.equal(m.sent().length, 0);
  const backdrop = m.one('queue-dialog-backdrop');
  assert.equal(backdrop.hidden, false);
  assert.equal(m.one('queue-dialog').attributes.role, 'dialog');
  assert.equal(m.one('queue-dialog').attributes['aria-modal'], 'true');
  assert.equal(D.text(m.one('queue-dialog')).split('\n')[0], '메시지를 보낼까요?');
  assert.equal(m.one('queue-dialog-text').textContent, '앞서 대기열에 넣은 메시지 3개를 지울까요?');
  assert.deepEqual(['queue-dialog-clear', 'queue-dialog-keep', 'queue-dialog-cancel'].map((role) => m.one(role).textContent), ['대기열 비우기', '메시지 보내기', '취소']);
  assert.match(m.one('queue-dialog-clear').className, /is-danger/);
  assert.equal(m.doc.activeElement, m.one('queue-dialog-cancel'), 'the focus starts on the harmless choice');
});

test('paused: 대기열 비우기 sends clear_queue true, 메시지 보내기 sends clear_queue false, once each', async () => {
  for (const [role, expected] of [['queue-dialog-clear', true], ['queue-dialog-keep', false]]) {
    const m = mount();
    await m.push(pausedOver);
    await m.type('새 메시지');
    await m.key({ key: 'Enter' });
    await m.one(role).click();
    await flush();
    assert.deepEqual(m.sent().map((c) => [c.type, c.prompt, c.clear_queue, 'steer' in c, c.expected_active_id]), [['ai_send', '새 메시지', expected, false, 'c1']], role);
    assert.equal(m.one('queue-dialog-backdrop').hidden, true);
    assert.equal(m.one('prompt').value, '');
  }
});

test('paused: 취소, Escape and a click outside send nothing and leave the text in the composer', async () => {
  const m = mount();
  await m.push(pausedOver);
  await m.type('남을 글');
  for (const close of [
    () => m.one('queue-dialog-cancel').click(),
    () => m.one('queue-dialog').fire('keydown', { key: 'Escape' }),
    () => { const backdrop = m.one('queue-dialog-backdrop'); return backdrop.fire('click', { target: backdrop }); },
  ]) {
    await m.key({ key: 'Enter' });
    assert.equal(m.one('queue-dialog-backdrop').hidden, false);
    await close();
    await flush();
    assert.equal(m.one('queue-dialog-backdrop').hidden, true);
    assert.equal(m.sent().length, 0);
    assert.equal(m.one('prompt').value, '남을 글');
    assert.equal(m.doc.activeElement, m.one('prompt'), 'the focus returns to the input');
  }
  // a click on the box itself is not "outside"
  await m.key({ key: 'Enter' });
  await m.one('queue-dialog').fire('click', { target: m.one('queue-dialog') });
  assert.equal(m.one('queue-dialog-backdrop').hidden, false);
});

test('paused: a held key presses nothing in the dialog and Tab stays inside it', async () => {
  const m = mount();
  await m.push(pausedOver);
  await m.type('x');
  await m.key({ key: 'Enter' });
  const box = m.one('queue-dialog');
  for (const key of ['Enter', ' ']) {
    const event = await box.fire('keydown', { key, repeat: true });
    assert.equal(event.prevented, true, `a repeated "${key}" is stopped before it clicks`);
  }
  assert.equal((await box.fire('keydown', { key: 'Enter' })).prevented, undefined, 'the first press is the browser\'s');
  await box.fire('keydown', { key: 'Tab' });
  assert.equal(m.doc.activeElement, m.one('queue-dialog-keep'));
  await box.fire('keydown', { key: 'Tab' });
  assert.equal(m.doc.activeElement, m.one('queue-dialog-clear'));
  await box.fire('keydown', { key: 'Tab' });
  assert.equal(m.doc.activeElement, m.one('queue-dialog-cancel'));
  await box.fire('keydown', { key: 'Tab', shiftKey: true });
  assert.equal(m.doc.activeElement, m.one('queue-dialog-clear'));
  assert.equal(m.sent().length, 0);
});

test('not paused, or nothing waiting: the message goes out at once and carries no clear_queue', async () => {
  const running = mount();
  await running.push({ status: 'running', queued: items(1), queue_paused: false });
  await running.type('바로');
  await running.key({ key: 'Enter' });
  assert.equal(running.one('queue-dialog-backdrop').hidden, true);
  assert.deepEqual(running.sent().map((c) => 'clear_queue' in c), [false]);
  const empty = mount();
  await empty.push({ status: 'interrupted', queued: [], queue_paused: true });
  await empty.type('바로');
  await empty.key({ key: 'Enter' });
  assert.deepEqual(empty.sent().map((c) => c.type), ['ai_send']);
  assert.equal('clear_queue' in empty.sent()[0], false);
});

// ---- the setting --------------------------------------------------------------------------------------------


async function mountSettings(t, { hash = '#agents', settings = {}, setReply } = {}) {
  let stored = { default_permission_mode: 'guard', follow_up_behavior: 'queue', ...settings };
  const api = D.fakeApi(({ type, ...patch }) => {
    if (type === 'ai_permission_settings_get') return { ok: true, settings: stored };
    if (type === 'ai_permission_settings_set') {
      if (setReply) return setReply;
      stored = { ...stored, ...patch };
      return { ok: true, settings: stored };
    }
    if (type === 'ai_completion_sound_preview') return { ok: true, enabled: true, requested: true };
    if (type === 'ai_completion_sound_set') return { ok: true, completion_sound_file: patch.name };
    return { ok: true, revision: 1 };
  });
  const m = D.mountSettings({ hash, api });
  t.after(() => m.page.dispose());
  await flush();
  const compatibilityRoute = hash === '#agent-controls';
  assert.equal(api.subscribers.size, compatibilityRoute ? 1 : 0);
  const reads = compatibilityRoute ? [{ type: 'ai_status' }] : [];
  assert.deepEqual(api.commands, [...reads, { type: 'ai_permission_settings_get' }]);
  const commands = (prefix) => api.commands.filter(({ type }) => type.startsWith(prefix));
  const sent = () => commands('ai_permission_settings');
  return { ...m, sent, commands, row: (id) => find(m.root, 'data-settings-row', id) };
}

const refused = { ok: false, error: '저장하지 못했습니다: 디스크' };
const patch = (field, value) => ({ type: 'ai_permission_settings_set', [field]: value });

function find(root, attr, value) {
  const matches = D.all(root, (el) => el.getAttribute(attr) === value);
  assert.equal(matches.length, 1, `expected one [${attr}=${value}]`);
  return matches[0];
}
function followUpRadios(m) {
  const group = find(m.row('follow-up-behavior'), 'role', 'radiogroup');
  assert.equal(group.getAttribute('aria-label'), '후속 메시지');
  return D.all(group, (el) => el.getAttribute('role') === 'radio');
}
const checked = (controls) => controls.map((control) => control.getAttribute('aria-checked'));
const rowError = (row) => find(row, 'role', 'alert').textContent;

test('#agents: 후속 메시지 reads the stored radio choice', async (t) => {
  for (const [setting, selected] of [['queue', ['true', 'false']], ['steer', ['false', 'true']]]) {
    const m = await mountSettings(t, { settings: { follow_up_behavior: setting } });
    const radios = followUpRadios(m);
    assert.deepEqual(radios.map(D.text), ['대기열', '바로 전달']);
    assert.deepEqual(checked(radios), selected);
  }
});

test('#agents: 후속 메시지 saves only follow_up_behavior and skips the current choice', async (t) => {
  const m = await mountSettings(t);
  const [queue, steer] = followUpRadios(m);
  await queue.click();
  assert.equal(m.sent().length, 1);
  await steer.click();
  await flush();
  assert.deepEqual(checked([queue, steer]), ['false', 'true']);
  await steer.click();
  await queue.click();
  await flush();
  assert.deepEqual(checked([queue, steer]), ['true', 'false']);
  assert.deepEqual(m.sent().slice(1), [patch('follow_up_behavior', 'steer'), patch('follow_up_behavior', 'queue')]);
});

test('#agents: a refused 후속 메시지 save keeps the old choice and unknown values read as queue', async (t) => {
  const m = await mountSettings(t, { setReply: refused });
  const radios = followUpRadios(m);
  await radios[1].click();
  await flush();
  assert.deepEqual(m.sent().slice(1), [patch('follow_up_behavior', 'steer')]);
  assert.equal(rowError(m.row('follow-up-behavior')), refused.error);
  assert.deepEqual(checked(radios), ['true', 'false']);

  const fresh = await mountSettings(t, { settings: { follow_up_behavior: 'later' } });
  assert.deepEqual(checked(followUpRadios(fresh)), ['true', 'false']);
});

test('#agent-controls: 다시 시작한 뒤 defaults on and preserves independent 질문당 토큰 예산', async (t) => {
  const m = await mountSettings(t, { hash: '#agent-controls', settings: { turn_token_budget: 1200 } });
  const part = D.one(m.root, 'access-resume-part');
  assert.equal(D.text(part).split('\n')[0], '다시 시작한 뒤');
  assert.equal(D.one(part, 'access-resume-note').textContent, '실행 중에 앱을 닫았다가 하루 안에 다시 열면 그 실행을 스스로 이어 갑니다. 끄면 중단된 채로 남고, 직접 이어서 할 수 있습니다.');
  const box = D.one(part, 'access-resume');
  const budget = D.one(m.root, 'access-turn-budget-input');
  const saveBudget = D.one(m.root, 'access-turn-budget-save');
  assert.equal(D.text(D.one(part, 'access-resume-label')), '앱을 다시 시작하면 하던 실행을 이어 갑니다');
  assert.equal(box.checked, true);
  assert.equal(budget.getAttribute('aria-label'), '질문당 토큰 예산');
  assert.equal(budget.value, '1200');
  await box.fire('change');
  await saveBudget.click();
  assert.equal(m.sent().length, 1);
  box.checked = false;
  await box.fire('change');
  assert.equal(box.checked, false);
  assert.equal(budget.value, '1200');
  box.checked = true;
  await box.fire('change');
  assert.equal(box.checked, true);
  budget.value = '0';
  await saveBudget.click();
  assert.match(D.one(m.root, 'access-error-turn-budget').textContent, /정수를 입력하세요/);
  assert.equal(m.sent().length, 3);
  budget.value = '2500';
  await budget.fire('keydown', { key: 'Enter' });
  assert.equal(budget.value, '2500');
  budget.value = '';
  await saveBudget.click();
  assert.equal(budget.value, '');
  assert.equal(box.checked, true);
  assert.deepEqual(m.sent().slice(1), [
    patch('resume_after_restart', false), patch('resume_after_restart', true),
    patch('turn_token_budget', 2500), patch('turn_token_budget', null),
  ]);

  const fresh = await mountSettings(t, { hash: '#agent-controls', settings: { resume_after_restart: false } });
  assert.equal(D.one(fresh.root, 'access-resume').checked, false);
  assert.equal(D.one(fresh.root, 'access-turn-budget-input').value, '');
});

test('#agent-controls: a refused 다시 시작한 뒤 or 질문당 토큰 예산 save restores the stored value', async (t) => {
  const m = await mountSettings(t, { hash: '#agent-controls', settings: { turn_token_budget: 1200 }, setReply: refused });
  const box = D.one(m.root, 'access-resume');
  box.checked = false;
  await box.fire('change');
  assert.equal(D.one(m.root, 'access-error-resume').textContent, refused.error);
  assert.equal(box.checked, true);
  const budget = D.one(m.root, 'access-turn-budget-input');
  budget.value = '2500';
  await D.one(m.root, 'access-turn-budget-save').click();
  assert.equal(D.one(m.root, 'access-error-turn-budget').textContent, refused.error);
  assert.equal(budget.value, '1200');
  assert.deepEqual(m.sent().slice(1), [patch('resume_after_restart', false), patch('turn_token_budget', 2500)]);
});

const notices = [
  ['확인 요청', 'notify_needs_attention'],
  ['작업 완료', 'notify_task_completions'],
  ['루틴 완료', 'notify_routine_completions'],
];

function noticeSwitches(m) {
  const switches = D.all(m.row('task-notifications'), (el) => el.getAttribute('role') === 'switch');
  assert.deepEqual(switches.map((el) => el.getAttribute('aria-label')), notices.map(([label]) => label));
  return switches;
}

test('#agents: task-notifications and the separate 완료 소리 switch save independently and manage sound', async (t) => {
  const m = await mountSettings(t, { settings: { notify_routine_completions: false } });
  const switches = noticeSwitches(m);
  assert.deepEqual(checked(switches), ['true', 'true', 'false']);
  for (const control of switches) await control.click();
  assert.deepEqual(checked(switches), ['false', 'false', 'true']);

  const sound = m.row('completion-sound');
  const toggle = find(sound, 'role', 'switch');
  assert.equal(toggle.getAttribute('aria-label'), '완료 소리');
  assert.deepEqual(checked([toggle]), ['true']);
  await toggle.click();
  assert.deepEqual(checked([toggle]), ['false']);
  await toggle.click();
  assert.deepEqual(checked([toggle]), ['true']);
  assert.deepEqual(m.sent().slice(1), [
    patch(notices[0][1], false), patch(notices[1][1], false), patch(notices[2][1], true),
    patch('completion_sound', false), patch('completion_sound', true),
  ]);

  const buttons = (label) => D.all(sound, (el) => el.tagName === 'BUTTON' && el.textContent === label);
  const button = (label) => {
    const matches = buttons(label);
    assert.equal(matches.length, 1, label);
    return matches[0];
  };
  const input = D.one(sound, 'completion-sound-file');
  const filename = D.one(sound, 'completion-sound-name');
  assert.equal(buttons('기본값으로 복원').length, 0);
  assert.deepEqual(m.commands('ai_completion_sound'), []);
  await button('미리 듣기').click();
  let filePickerOpened = false;
  input.addEventListener('click', () => { filePickerOpened = true; });
  await button('변경').click();
  assert.equal(filePickerOpened, true);
  assert.deepEqual(m.commands('ai_completion_sound'), [{ type: 'ai_completion_sound_preview' }]);
  input.files = [{ name: '알림.wav', size: 3, arrayBuffer: async () => Uint8Array.of(82, 73, 70).buffer }];
  await input.fire('change');
  assert.equal(filename.textContent, '알림.wav');
  assert.equal(filename.hidden, false);
  const reset = button('기본값으로 복원');
  assert.equal(reset.disabled, false);
  await reset.click();
  assert.equal(filename.hidden, true);
  assert.equal(buttons('기본값으로 복원').length, 0);
  assert.deepEqual(checked([toggle]), ['true']);
  assert.deepEqual(m.commands('ai_completion_sound'), [
    { type: 'ai_completion_sound_preview' },
    { type: 'ai_completion_sound_set', name: '알림.wav', wav_base64: 'UklG' },
    { type: 'ai_completion_sound_reset' },
  ]);
  assert.equal(m.sent().length, 6);
});

test('#agents: refused task-notifications and 완료 소리 writes show the reason and restore their switches', async (t) => {
  const m = await mountSettings(t, { setReply: refused });
  const switches = noticeSwitches(m);
  for (const control of switches) {
    await control.click();
    assert.equal(rowError(m.row('task-notifications')), refused.error);
    assert.deepEqual(checked(switches), ['true', 'true', 'true']);
  }
  const sound = m.row('completion-sound');
  const toggle = find(sound, 'role', 'switch');
  await toggle.click();
  assert.equal(rowError(sound), refused.error);
  assert.deepEqual(checked([toggle]), ['true']);
  assert.deepEqual(m.sent().slice(1), [...notices.map(([, field]) => patch(field, false)), patch('completion_sound', false)]);
});
