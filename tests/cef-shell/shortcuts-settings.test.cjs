'use strict';
// Unit tests for shortcuts-settings.js (Option C keyboard shortcut editor).
const test = require('node:test');
const assert = require('node:assert/strict');
const D = require('./fake-dom.cjs');

const SC = require('../../cef-host/extension/shortcuts-settings.js');
const { ROWS } = require('../../cef-host/extension/settings-catalog.js');
const APPEARANCE_ROWS = ROWS.filter((row) => row.sectionId === 'keyboard-shortcuts' && row.shortcutCommand);

const SAMPLE_LIST = [
  {
    command: 'new_tab',
    label: '새 탭',
    chord: { ctrl: true, alt: false, shift: false, code: 'KeyT' },
    default_chord: { ctrl: true, alt: false, shift: false, code: 'KeyT' },
  },
  {
    command: 'close_tab',
    label: '현재 탭 닫기',
    chord: { ctrl: true, alt: false, shift: false, code: 'KeyW' },
    default_chord: { ctrl: true, alt: false, shift: false, code: 'KeyW' },
  },
];

test('formatChord and eventToChord normalize browser key chords cleanly', () => {
  assert.equal(SC.formatChord({ ctrl: true, alt: false, shift: true, code: 'KeyS' }), 'Ctrl + Shift + S');
  assert.equal(SC.formatChord(null), '지정 안 됨');
  assert.equal(SC.eventToChord({ ctrlKey: true, altKey: false, shiftKey: false, code: 'ControlLeft' }), null);
  assert.deepEqual(
    SC.eventToChord({ ctrlKey: true, altKey: false, shiftKey: true, code: 'KeyK' }),
    { ctrl: true, alt: false, shift: true, code: 'KeyK' }
  );
});

function compactHost() {
  const snapshots = APPEARANCE_ROWS.map(({ shortcutCommand }) => ({
    command: shortcutCommand, label: '호스트의 예전 라벨', chord: null, default_chord: null,
  })).reverse();
  const calls = [];
  const host = {
    calls,
    snapshots,
    async api(method, path, body) {
      assert.equal(path, '/v1/shortcuts');
      calls.push({ method, body });
      if (method === 'POST') {
        if (body.action === 'recording') {
          await host.beforeRecording?.(body.active);
          return { status: 200, json: { ok: true, recording: body.active } };
        }
        if (body.action === 'set' && body.chord?.code === 'KeyW') {
          return { status: 409, json: { ok: false, error: '단축키가 이미 지정되어 있습니다.' } };
        }
        for (const item of snapshots) {
          if (body.action === 'reset_all' || (body.action === 'reset_one' && body.command === item.command)) {
            item.chord = item.default_chord;
          } else if (body.action === 'set' && body.command === item.command) {
            item.chord = body.chord;
          }
        }
      }
      return { status: 200, json: { ok: true, shortcuts: structuredClone(snapshots) } };
    },
  };
  return host;
}

function captureKey(button, code, key = code) {
  return button.fire('keydown', { ctrlKey: true, code, key, stopPropagation() {} });
}

test('compact appearance uses frozen labels and row IDs and shares the committed mini popup binding', async () => {
  const doc = D.makeDoc();
  const win = D.fakeWin();
  const host = compactHost();
  const env = { win, api: host.api };
  const all = SC.create(doc, env, { compact: true });
  const extensionRow = doc.createElement('div');
  all.card.appendChild(extensionRow);
  await all.load();
  const rows = D.byRole(all.el, 'shortcut-row');
  assert.equal(rows.length, 17);
  assert.deepEqual(rows.map((row) => row.getAttribute('id')), APPEARANCE_ROWS.map((row) => row.mountTarget));
  assert.deepEqual(rows.map((row) => row.getAttribute('data-testid')), APPEARANCE_ROWS.map((row) => row.testId));
  assert.deepEqual(rows.map((row) => D.text(row.children[0])), APPEARANCE_ROWS.map((row) => row.label));
  assert.equal(all.card.children.at(-1), extensionRow);
  const miniRow = rows.find((row) => row.getAttribute('data-command') === 'open_mini_popup');
  const allButton = D.one(miniRow, 'shortcut-edit');
  await allButton.fire('focus');
  await captureKey(allButton, 'KeyK');
  assert.equal(D.text(allButton), 'Ctrl + K');
  assert.deepEqual(host.calls.slice(-3).map(({ body }) => [body.action, body.active]), [
    ['recording', true], ['set', undefined], ['recording', false],
  ]);
  all.dispose();

  const mini = SC.create(doc, env, { compact: true, command: 'open_mini_popup' });
  await mini.load();
  const miniButton = D.one(mini.el, 'shortcut-edit');
  assert.equal(D.one(mini.el, 'shortcut-row').getAttribute('id'), 'settings-row-mini-popup-shortcut');
  assert.equal(D.text(miniButton), 'Ctrl + K');
  await miniButton.fire('focus');
  await captureKey(miniButton, 'KeyW');
  assert.match(D.text(mini.el), /단축키가 이미 지정되어 있습니다/);
  assert.equal(D.text(miniButton), 'Ctrl + K');
  assert.equal(miniButton.getAttribute('aria-pressed'), 'false');
  assert.deepEqual(host.calls.at(-1).body, { action: 'recording', active: false });
  await D.one(mini.el, 'shortcut-reset').click();
  assert.deepEqual(host.calls.at(-1).body, { action: 'reset_one', command: 'open_mini_popup' });
  assert.equal(D.text(miniButton), '지정 안 됨');
  mini.dispose();
});

test('compact capture stops on cancellation, blur, page hide, hash changes and disposal', async () => {
  const doc = D.makeDoc();
  const win = D.fakeWin();
  const host = compactHost();
  const editor = SC.create(doc, { win, api: host.api }, { command: 'open_mini_popup' });
  await editor.load();
  const button = D.one(editor.el, 'shortcut-edit');
  const finish = [
    () => captureKey(button, 'Escape', 'Escape'),
    () => captureKey(button, 'Tab', 'Tab'),
    () => button.fire('blur'),
    () => win.listeners.pagehide[0](),
    () => win.setHash('general'),
    () => { doc.hidden = true; return doc.fire('visibilitychange'); },
  ];
  for (const end of finish) {
    await button.fire('focus');
    assert.equal(button.getAttribute('aria-pressed'), 'true');
    await end();
    assert.equal(button.getAttribute('aria-pressed'), 'false');
    assert.deepEqual(host.calls.at(-1).body, { action: 'recording', active: false });
  }
  doc.hidden = false;
  let release;
  host.beforeRecording = (active) => active ? new Promise((resolve) => { release = resolve; }) : undefined;
  const starting = button.fire('focus');
  await Promise.resolve();
  editor.dispose();
  release();
  await starting;
  await editor.stopRecording();
  assert.deepEqual(host.calls.slice(-2).map(({ body }) => body.active), [true, false]);
  assert.equal(host.calls.some(({ body }) => body?.action === 'set'), false);
});

test('compact controls expose failed reads and never store a key after activation fails', async () => {
  const doc = D.makeDoc();
  const win = D.fakeWin();
  const host = compactHost();
  let offline = true;
  const editor = SC.create(doc, { win, async api(method, path, body) {
    if (offline) return { status: 403, json: { ok: false } };
    return host.api(method, path, body);
  } }, { compact: true });
  await editor.load();
  assert.equal(D.one(editor.el, 'shortcuts-error').hidden, false);
  assert.equal(D.one(editor.el, 'shortcuts-reset-all').disabled, true);
  assert.ok(D.byRole(editor.el, 'shortcut-edit').every((button) => button.disabled));
  offline = false;
  await editor.load();
  assert.equal(D.one(editor.el, 'shortcuts-error').hidden, true);
  host.beforeRecording = (active) => { if (active) throw new Error('입력 전환에 실패했습니다.'); };
  const button = D.byRole(editor.el, 'shortcut-edit')[0];
  await button.fire('focus');
  await captureKey(button, 'KeyK');
  assert.match(D.text(editor.el), /입력 전환에 실패했습니다/);
  assert.equal(button.getAttribute('aria-pressed'), 'false');
  assert.equal(host.calls.some(({ body }) => body?.action === 'set'), false);
  await D.one(editor.el, 'shortcuts-reset-all').click();
  assert.deepEqual(host.calls.at(-1).body, { action: 'reset_all' });
  editor.dispose();
});

test('shortcuts editor loads bindings, records new chord, shows conflict error, and resets defaults', async () => {
  const doc = D.makeDoc();
  const win = D.fakeWin();
  let focusedEl = null;
  const origCreate = doc.createElement.bind(doc);
  doc.createElement = (tag) => {
    const el = origCreate(tag);
    el.focus = () => { focusedEl = el; };
    return el;
  };
  let shortcuts = JSON.parse(JSON.stringify(SAMPLE_LIST));
  const calls = [];
  const env = {
    win,
    api: async (method, urlPath, body) => {
      calls.push({ method, urlPath, body });
      if (method === 'GET') {
        return { ok: true, status: 200, json: { ok: true, corrupt_preserved: false, shortcuts } };
      }
      if (body.action === 'recording') {
        return { ok: true, status: 200, json: { ok: true, recording: Boolean(body.active) } };
      }
      if (body.action === 'set') {
        if (body.chord && body.chord.ctrl && body.chord.code === 'KeyW' && body.command === 'new_tab') {
          return {
            ok: false,
            status: 409,
            json: { ok: false, error: '단축키 Ctrl+W는 이미 CloseTab 명령에 할당되어 있습니다.' },
          };
        }
        shortcuts = shortcuts.map((it) => (it.command === body.command ? { ...it, chord: body.chord } : it));
        return { ok: true, status: 200, json: { ok: true, shortcuts } };
      }
      if (body.action === 'reset_all') {
        shortcuts = JSON.parse(JSON.stringify(SAMPLE_LIST));
        return { ok: true, status: 200, json: { ok: true, shortcuts } };
      }
      return { ok: false, status: 400, json: { ok: false, error: 'bad' } };
    },
  };

  const ctrl = SC.create(doc, env);
  await ctrl.load();
  const rows = D.byRole(ctrl.el, 'shortcut-row');
  assert.equal(rows.length, 2);
  assert.equal(D.text(D.byRole(ctrl.el, 'shortcut-kbd')[0]), 'Ctrl + T');

  // Start recording on new_tab: focus moves to the NEWLY rendered button (not detached old node) and host is notified
  let editButtons = D.byRole(ctrl.el, 'shortcut-edit');
  await editButtons[0].click();
  editButtons = D.byRole(ctrl.el, 'shortcut-edit');
  assert.equal(focusedEl, editButtons[0]);
  assert.deepEqual(calls.at(-1).body, { action: 'recording', active: true });

  // Send conflicting Ctrl+W -> displays error alert
  await editButtons[0].fire('keydown', {
    ctrlKey: true,
    altKey: false,
    shiftKey: false,
    code: 'KeyW',
    key: 'w',
    preventDefault() {},
  });
  const errEl = D.one(ctrl.el, 'shortcuts-error');
  assert.equal(errEl.hidden, false);
  assert.match(errEl.textContent, /CloseTab/);

  // Send valid Ctrl+Shift+T via capture listener on doc -> clears error, updates display, and clears host recording flag
  await doc.fire('keydown', {
    ctrlKey: true,
    altKey: false,
    shiftKey: true,
    code: 'KeyT',
    key: 'T',
    preventDefault() {},
    stopPropagation() {},
  });
  await new Promise((r) => setTimeout(r, 0));
  assert.equal(D.one(ctrl.el, 'shortcuts-error').hidden, true);
  assert.equal(D.text(D.byRole(ctrl.el, 'shortcut-kbd')[0]), 'Ctrl + Shift + T');
  assert.ok(calls.some((c) => c.body && c.body.action === 'recording' && c.body.active === false));

  // Reset all restores defaults
  await D.one(ctrl.el, 'shortcuts-reset-all').click();
  assert.equal(D.text(D.byRole(ctrl.el, 'shortcut-kbd')[0]), 'Ctrl + T');

  // Typing inside a foreign INPUT or changing URL hash cancels active recording without swallowing input
  editButtons = D.byRole(ctrl.el, 'shortcut-edit');
  await editButtons[0].click();
  assert.equal(D.text(D.byRole(ctrl.el, 'shortcut-edit')[0]), '취소');
  let searchKeyPrevented = false;
  await doc.fire('keydown', {
    target: { tagName: 'INPUT' },
    ctrlKey: false,
    altKey: false,
    shiftKey: false,
    code: 'KeyA',
    key: 'a',
    preventDefault() { searchKeyPrevented = true; },
  });
  assert.equal(searchKeyPrevented, false);
  assert.equal(D.text(D.byRole(ctrl.el, 'shortcut-edit')[0]), '변경');

  await D.byRole(ctrl.el, 'shortcut-edit')[0].click();
  assert.equal(D.text(D.byRole(ctrl.el, 'shortcut-edit')[0]), '취소');
  await win.setHash('accounts');
  assert.equal(D.text(D.byRole(ctrl.el, 'shortcut-edit')[0]), '변경');
});
