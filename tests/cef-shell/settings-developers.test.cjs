'use strict';

const assert = require('node:assert/strict');
const { readFileSync } = require('node:fs');
const test = require('node:test');
const vm = require('node:vm');
const D = require('./fake-dom.cjs');
const UI = require('../../cef-host/extension/settings-ui.js');
const Catalog = require('../../cef-host/extension/settings-catalog.js');
const Developers = require('../../cef-host/extension/settings-developers.js');

const path = "C:\\Program Files\\Naru's ‘Preview’\\naru-cli.exe";
const configs = {
  generic: ' { "mcpServers": {"naru": {"command": "generic"}} }\n',
  claude: '{ "mcpServers": {"naru": {"command": "claude"}} }\r\n',
  codex: '[mcp_servers.naru]\ncommand = "codex"\n',
  cursor: '{ "mcpServers": {"naru": {"command": "cursor"}} }\n',
};
const command = 'open_mini_popup';
const profile = { id: 'work', name: '작업 <프로필>', default: false, current: true };
const tick = () => new Promise((resolve) => setImmediate(resolve));
const click = (control) => control.fire('click', { detail: 0, isTrusted: true, stopPropagation() {} });
const find = (parent, attr, value) => D.all(parent, (node) => node.getAttribute(attr) === value)[0];
const byText = (parent, tag, text) => D.all(parent, (node) => node.tagName === tag && D.text(node) === text)[0];

function fixture(pageId, options = {}) {
  const doc = D.makeDoc();
  const createElement = doc.createElement;
  doc.createElement = (tag) => {
    const el = createElement(tag);
    el.getBoundingClientRect = () => ({ top: 0, bottom: 20, left: 0, right: 40, width: 40 });
    return el;
  };
  const win = D.fakeWin();
  const chrome = D.fakeChrome();
  const writes = [];
  win.top = win;
  win.location = { pathname: '/settings.html', hash: '#' + pageId };
  win.navigator = { clipboard: { async writeText(text) { writes.push(text); } } };
  const calls = [];
  const developer = {
    ok: true, save_sessions: false, external_mcp_enabled: false, default_profile_available: true,
    default_cli_profile: 'last_used', profiles: [profile], cli_path: path, mcp_configs: configs, ...options.developer,
  };
  let enabled = options.enabled ?? true;
  let chord = null;
  const api = Object.assign(async (method, endpoint, body) => {
    calls.push({ method, endpoint, body });
    assert.equal(endpoint, '/v1/shortcuts');
    const override = options.shortcutRespond?.(body);
    if (override !== undefined) return override;
    if (body?.action === 'recording') return { status: 200, json: { ok: true, recording: body.active } };
    if (body?.action === 'set') {
      assert.equal(body.command, command);
      if (body.chord.code === 'KeyW') return { status: 409, json: { ok: false, error: '단축키가 이미 지정되어 있습니다.' } };
      chord = body.chord;
    }
    if (body?.action === 'reset_one') {
      assert.equal(body.command, command);
      chord = null;
    }
    return { status: 200, json: { ok: true, shortcuts: [{ command, chord, default_chord: null }] } };
  }, {
    async settingsControls(req) {
      calls.push(req);
      const override = options.respond?.(req);
      if (override !== undefined) return override;
      switch (req.op) {
        case 'open_page': return { ok: true };
        case 'get_developer_settings': return { ...developer };
        case 'set_save_sessions':
          developer.save_sessions = req.value;
          return { ok: true, settings: { save_sessions: req.value } };
        case 'set_default_cli_profile':
          developer.default_cli_profile = req.value;
          developer.default_profile_available = true;
          return { ...developer };
        case 'set_external_mcp_enabled':
          developer.external_mcp_enabled = req.value;
          return { ...developer };
        case 'get_mini_popup': return { ok: true, mini_popup_enabled: enabled, chord };
        case 'set_mini_popup_enabled':
          enabled = req.value;
          return { ok: true, mini_popup_enabled: enabled, chord };
        default: throw new Error('Unexpected op ' + req.op);
      }
    },
  });
  let ready;
  const env = { doc, win, chrome, api, setAvailable: options.setAvailable,
    openPage: (target) => api.settingsControls({ op: 'open_page', target }) };
  const shell = UI.mount(doc.app, { ...env, mountPage(route, context) {
    ready = Developers.mountPage(route, context, env);
    return ready;
  } });
  const row = (id) => find(doc.app, 'id', Catalog.ROW_BY_ID[id].mountTarget);
  const section = (id) => find(doc.app, 'id', 'settings-section-' + id);
  return { doc, win, chrome, writes, shell, calls, ready, row, section };
}

async function select(parent, label) {
  await click(find(parent, 'aria-haspopup', 'listbox'));
  const option = D.all(parent, (node) => node.getAttribute('role') === 'option' && D.text(node) === label)[0];
  assert.ok(option, label);
  await click(option);
  await tick();
}

test('the renderer exposes the settings shell entry in classic scripts and CommonJS', () => {
  const globals = {};
  vm.runInNewContext(readFileSync(require.resolve('../../cef-host/extension/settings-developers.js'), 'utf8'), globals);
  assert.equal(typeof globals.NaruSettingsDevelopers.mountPage, 'function');
  assert.equal(typeof Developers.mountPage, 'function');
});

test('the CLI opens the local help and copies a literal PowerShell command without launching it', async (t) => {
  const f = fixture('developers');
  t.after(f.shell.dispose);
  await f.ready;
  const row = f.row('naru-cli');
  assert.match(D.text(row), /Codex와 Claude Code에서 나루 브라우저 작업을 실행합니다\./);
  const terminal = byText(row, 'PRE', 'PS> naru-cli --help');
  assert.equal(terminal.getAttribute('aria-hidden'), 'true');
  await click(byText(row, 'BUTTON', '사용법 열기'));
  await click(find(row, 'aria-label', '나루 CLI 메뉴'));
  await click(byText(row, 'BUTTON', '명령 복사'));
  assert.deepEqual(f.writes, ["& 'C:\\Program Files\\Naru''s ‘‘Preview’’\\naru-cli.exe' --help"]);
  assert.deepEqual(f.chrome.log.created, []);
  assert.deepEqual(f.calls, [{ op: 'get_developer_settings' }, { op: 'open_page', target: 'profile_cli' }]);
  assert.equal(find(row, 'role', 'status').textContent, '복사했습니다');
  f.win.runTimers();
  assert.equal(find(row, 'role', 'status').textContent, '');
});

test('settings use their own committed replies, and a removed CLI profile can be reselected', async (t) => {
  let refuseMcp = true;
  const f = fixture('developers', {
    developer: { default_cli_profile: 'missing', default_profile_available: false,
      profiles: [profile, { id: 'missing', name: '삭제된 프로필' }] },
    respond(req) {
      if (req.op === 'set_save_sessions') return { ok: true, save_sessions: false, settings: { save_sessions: true } };
      if (req.op === 'set_external_mcp_enabled' && refuseMcp) return { ok: false, error: 'MCP 설정을 저장할 수 없습니다.' };
    },
  });
  t.after(f.shell.dispose);
  await f.ready;
  const profileRow = f.row('default-cli-profile');
  assert.match(D.text(profileRow), /프로필을 다시 선택하세요/);
  assert.equal(D.text(profileRow).includes('missing'), false);
  assert.equal(D.text(profileRow).includes('삭제된 프로필'), false);
  await select(profileRow, '마지막 사용');
  assert.equal(find(profileRow, 'role', 'alert'), undefined);
  await select(profileRow, profile.name);
  assert.match(D.text(find(profileRow, 'aria-haspopup', 'listbox')), /작업 <프로필>/);
  const save = find(f.row('save-cli-sessions'), 'role', 'switch');
  const external = find(f.row('external-mcp-enabled'), 'role', 'switch');
  await click(save);
  await click(external);
  assert.equal(save.getAttribute('aria-checked'), 'true');
  assert.equal(external.getAttribute('aria-checked'), 'false');
  assert.equal(find(f.row('external-mcp-enabled'), 'role', 'alert').textContent, 'MCP 설정을 저장할 수 없습니다.');
  refuseMcp = false;
  await click(external);
  assert.equal(external.getAttribute('aria-checked'), 'true');
  assert.equal(find(f.row('external-mcp-enabled'), 'role', 'alert'), undefined);
  assert.deepEqual(f.calls, [
    { op: 'get_developer_settings' },
    { op: 'set_default_cli_profile', value: 'last_used' }, { op: 'set_default_cli_profile', value: 'work' },
    { op: 'set_save_sessions', value: true }, { op: 'set_external_mcp_enabled', value: true },
    { op: 'set_external_mcp_enabled', value: true },
  ]);
});

test('MCP copies the exact client outputs, and the FAQ contains the two catalog answers', async (t) => {
  const f = fixture('developers', { developer: { default_profile_available: false } });
  t.after(f.shell.dispose);
  await f.ready;
  assert.equal(find(f.row('default-cli-profile'), 'role', 'alert'), undefined);
  const mcp = f.row('external-mcp-config').parentNode;
  const copy = byText(mcp, 'BUTTON', '구성 복사');
  await click(copy);
  for (const name of ['Claude', 'Codex', 'Cursor']) {
    await select(mcp, name);
    await click(copy);
  }
  assert.deepEqual(f.writes, Object.values(configs));
  assert.equal(find(mcp, 'role', 'status').textContent, '복사했습니다');
  const faq = f.section('developer-faq');
  assert.deepEqual(D.all(faq, (node) => node.tagName === 'DETAILS').map(D.text), [
    '나루 CLI는 어떻게 사용하나요?\nnaru-cli exec로 작업을 시작하고 naru-cli sessions list로 대화를 확인합니다.',
    'CLI와 MCP는 어떻게 다른가요?\nCLI는 터미널에서 사용합니다. MCP는 연결한 앱에서 나루 도구를 호출합니다.',
  ]);
});

test('the current host response without copy data leaves settings usable and copy unavailable', async (t) => {
  const f = fixture('developers', { developer: { cli_path: undefined, mcp_configs: undefined } });
  t.after(f.shell.dispose);
  await f.ready;
  assert.equal(find(f.row('naru-cli'), 'aria-label', '나루 CLI 메뉴').disabled, true);
  assert.equal(byText(f.row('external-mcp-config').parentNode, 'BUTTON', '구성 복사').disabled, true);
  assert.equal(find(f.row('external-mcp-enabled'), 'role', 'switch').disabled, false);
  assert.deepEqual(f.writes, []);
});

test('the mini popup only mounts its shared shortcut editor while enabled, with single-command reset', async (t) => {
  let failToggle = true;
  const f = fixture('mini-popup', { enabled: false, respond(req) {
    if (req.op === 'set_mini_popup_enabled' && !req.value && failToggle) return { ok: false, error: '저장 실패' };
  } });
  t.after(f.shell.dispose);
  await f.ready;
  const toggle = find(f.row('mini-popup-enabled'), 'role', 'switch');
  assert.match(D.text(f.section('mini-popup-options')), /단축키로 나루를 열어 대화를 시작합니다\./);
  assert.equal(f.row('mini-popup-shortcut'), undefined);
  assert.deepEqual(f.calls, [{ op: 'get_mini_popup' }]);
  await click(toggle);
  const capture = D.one(f.row('mini-popup-shortcut'), 'shortcut-edit');
  assert.equal(capture.textContent, '지정 안 됨');
  await capture.fire('focus');
  const press = (code) => capture.fire('keydown', { ctrlKey: true, code, stopPropagation() {} });
  await press('KeyK');
  assert.equal(capture.textContent, 'Ctrl + K');
  await capture.fire('focus');
  await press('KeyW');
  assert.equal(capture.textContent, 'Ctrl + K');
  assert.match(D.text(f.row('mini-popup-shortcut')), /이미 지정/);
  await click(D.one(f.row('reset-mini-popup-shortcut'), 'shortcut-reset'));
  assert.deepEqual(f.calls.at(-1).body, { action: 'reset_one', command });
  assert.equal(capture.textContent, '지정 안 됨');
  await capture.fire('focus');
  await click(toggle);
  assert.deepEqual(f.calls.slice(-2).map((call) => call.body || call), [
    { action: 'recording', active: false }, { op: 'set_mini_popup_enabled', value: false },
  ]);
  assert.equal(toggle.getAttribute('aria-checked'), 'true');
  assert.ok(f.row('mini-popup-shortcut'));
  failToggle = false;
  await click(toggle);
  assert.equal(toggle.getAttribute('aria-checked'), 'false');
  assert.equal(f.row('mini-popup-shortcut'), undefined);
  assert.equal(f.row('reset-mini-popup-shortcut'), undefined);
});

test('leaving the mini popup releases recording and ignores stale settings reads', async () => {
  const mounted = fixture('mini-popup');
  await mounted.ready;
  await D.one(mounted.row('mini-popup-shortcut'), 'shortcut-edit').fire('focus');
  mounted.shell.dispose();
  await tick();
  assert.deepEqual(mounted.calls.at(-1).body, { action: 'recording', active: false });

  let reply;
  const pending = fixture('mini-popup', { respond: () => new Promise((resolve) => { reply = resolve; }) });
  pending.shell.setRoute('general');
  reply({ ok: true, mini_popup_enabled: true });
  await pending.ready;
  assert.deepEqual(pending.calls, [{ op: 'get_mini_popup' }]);
  assert.equal(pending.row('mini-popup-shortcut'), undefined);
  pending.shell.dispose();
});

test('mini popup surfaces Windows registration failure from /v1/shortcuts without optimistic success', async () => {
  const f = fixture('mini-popup', {
    shortcutRespond: (body) => {
      if (body?.action === 'set') {
        return {
          status: 200,
          json: {
            ok: true,
            shortcuts: [{ command, chord: body.chord, default_chord: null }],
            global_hotkey_registered: false,
          },
        };
      }
      return undefined;
    },
  });
  await f.ready;
  const capture = D.one(f.row('mini-popup-shortcut'), 'shortcut-edit');
  await capture.fire('focus');
  await capture.fire('keydown', { key: 'k', code: 'KeyK', ctrlKey: true, preventDefault() {}, stopPropagation() {} });
  await tick();
  assert.equal(capture.textContent, 'Ctrl + K');
  assert.equal(D.one(f.row('mini-popup-shortcut'), 'mini-popup-shortcut-status').textContent, 'Windows 전역 단축키 등록에 실패했습니다. 다른 키 조합을 선택해 주세요.');
  assert.equal(f.calls.filter((call) => call.op === 'get_mini_popup').length, 1);

  let savedChord = null;
  const fallback = fixture('mini-popup', {
    shortcutRespond: (body) => {
      if (body?.action === 'set') {
        savedChord = body.chord;
        return {
          status: 200,
          json: { ok: true, shortcuts: [{ command, chord: body.chord, default_chord: null }] },
        };
      }
      return undefined;
    },
    respond: (req) => {
      if (req.op === 'get_mini_popup') {
        return {
          ok: true,
          mini_popup_enabled: true,
          command,
          chord: savedChord,
          global_hotkey_registered: false,
        };
      }
      return undefined;
    },
  });
  await fallback.ready;
  const fbCapture = D.one(fallback.row('mini-popup-shortcut'), 'shortcut-edit');
  await fbCapture.fire('focus');
  await fbCapture.fire('keydown', { key: 'k', code: 'KeyK', ctrlKey: true, preventDefault() {}, stopPropagation() {} });
  await tick();
  assert.equal(D.one(fallback.row('mini-popup-shortcut'), 'mini-popup-shortcut-status').textContent, 'Windows 전역 단축키 등록에 실패했습니다. 다른 키 조합을 선택해 주세요.');
  assert.equal(fallback.calls.filter((call) => call.op === 'get_mini_popup').length, 2);
});

test('mid-save route abort still updates miniPopupEnabled availability', async () => {
  const availability = [];
  let resolveSave;
  const f = fixture('mini-popup', {
    enabled: true,
    setAvailable: (condition, value) => availability.push([condition, value]),
    respond: (req) => {
      if (req.op === 'set_mini_popup_enabled') {
        return new Promise((resolve) => { resolveSave = resolve; });
      }
      return undefined;
    },
  });
  await f.ready;
  availability.length = 0;
  const toggle = find(f.row('mini-popup-enabled'), 'role', 'switch');
  const pendingClick = click(toggle);
  await tick();
  assert.ok(resolveSave, 'set_mini_popup_enabled should be in flight');
  f.shell.setRoute('general');
  resolveSave({ ok: true, mini_popup_enabled: false, chord: null });
  await pendingClick;
  assert.deepEqual(availability, [['miniPopupEnabled', false]]);
  f.shell.dispose();
});

test('out-of-order stale GET /v1/shortcuts does not override newer POST set registration status', async () => {
  let resolveStaleGet;
  let getCount = 0;
  const f = fixture('mini-popup', {
    enabled: true,
    shortcutRespond: (body, method) => {
      if (body == null) {
        getCount += 1;
        if (getCount === 1) {
          return new Promise((resolve) => { resolveStaleGet = resolve; });
        }
      }
      if (body?.action === 'set') {
        return {
          status: 200,
          json: {
            ok: true,
            shortcuts: [{ command, chord: body.chord, default_chord: null }],
            global_hotkey_registered: true,
          },
        };
      }
      return undefined;
    },
  });
  await f.ready;
  await tick();
  assert.ok(resolveStaleGet, 'initial GET /v1/shortcuts should be pending');

  const capture = D.one(f.row('mini-popup-shortcut'), 'shortcut-edit');
  await capture.fire('focus');
  await capture.fire('keydown', { key: 'k', code: 'KeyK', ctrlKey: true, preventDefault() {}, stopPropagation() {} });
  await tick();
  const statusEl = D.one(f.row('mini-popup-shortcut'), 'mini-popup-shortcut-status');
  assert.equal(statusEl.hidden, true);
  assert.equal(statusEl.textContent, '');

  resolveStaleGet({
    status: 200,
    json: {
      ok: true,
      shortcuts: [{ command, chord: { ctrl: true, alt: false, shift: false, meta: false, code: 'KeyK', label: 'Ctrl + K' }, default_chord: null }],
      global_hotkey_registered: false,
    },
  });
  await tick();
  assert.equal(statusEl.hidden, true);
  assert.equal(statusEl.textContent, '');
  f.shell.dispose();
});
