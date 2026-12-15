'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { createRequest, explicitAction, validName, rowModel, MAX_NAME_CHARS } = require('../../cef-host/extension/profiles.js');

const EXT = path.join(__dirname, '../../cef-host/extension');
const LIST = [
  { id: 'default', name: '기본 프로필', default: true, current: true },
  { id: 'p0123456789abcd', name: '업무', default: false, current: false },
];

test('profile requests send only fixed fields to the dedicated route and keep only known answer fields', async () => {
  const requests = [];
  const send = createRequest(async (...args) => {
    requests.push(args);
    return { json: { ok: true, profiles: LIST.map((p) => ({ ...p, path: 'C:\\secret' })), created: 'p0123456789abcd', ignored: 'x' } };
  });
  const reply = await send({ action: 'create', name: '업무', path: '..\\other' });
  assert.deepEqual(reply.profiles, LIST, 'no path or extra field survives');
  assert.equal(reply.created, 'p0123456789abcd');
  assert.equal(reply.opened, null);
  assert.equal(reply.alreadyCurrent, false);
  await send({ action: 'open', id: 'default', exe: 'cmd.exe' });
  await send({ action: 'list' });
  await send({ action: 'delete', id: 'default' });
  assert.deepEqual(requests, [
    ['POST', '/v1/profiles', { action: 'create', name: '업무' }],
    ['POST', '/v1/profiles', { action: 'open', id: 'default' }],
    ['POST', '/v1/profiles', { action: 'list' }],
    ['POST', '/v1/profiles', { action: 'list' }],
  ]);
});

test('profile request failures become readable errors', async () => {
  await assert.rejects(createRequest(async () => ({ json: { ok: false, error: '같은 이름의 프로필이 이미 있습니다.' } }))({ action: 'list' }), /같은 이름/);
  await assert.rejects(createRequest(async () => ({ json: null, status: 403 }))({ action: 'list' }), /연결하지 못했습니다/);
  await assert.rejects(createRequest(async () => { throw new Error('offline'); })({ action: 'list' }), /나루 호스트/);
  await assert.rejects(createRequest(async () => ({ json: { ok: true, profiles: [{ id: 1 }] } }))({ action: 'list' }), /읽지 못했습니다/);
  await assert.rejects(createRequest(async () => ({ json: { ok: true, profiles: [{ ...LIST[1], id: 'C:\\secret' }] } }))({ action: 'list' }), /읽지 못했습니다/);
  await assert.rejects(createRequest(async () => ({ json: { ok: true } }))({ action: 'list' }), /읽지 못했습니다/);
});

test('names follow the host rule and rows mark the default and the current profile', () => {
  assert.equal(validName('  업무 '), '업무');
  assert.equal(validName(''), null);
  assert.equal(validName('a\nb'), null);
  assert.equal(validName('evil\u202egnp'), null);
  assert.equal(validName('가'.repeat(MAX_NAME_CHARS)), '가'.repeat(MAX_NAME_CHARS));
  assert.equal(validName('가'.repeat(MAX_NAME_CHARS + 1)), null);
  assert.deepEqual(rowModel(LIST[0]), { name: '기본 프로필', marks: ['기본', '지금 창'], action: '사용 중', disabled: true, renamable: false });
  assert.deepEqual(rowModel(LIST[1]), { name: '업무', marks: [], action: '새 창에서 열기', disabled: false, renamable: true });
  assert.equal(rowModel({ ...LIST[1], current: true }).renamable, true, 'the active named profile can be renamed');
});

test('rename sends only id and name, and keeps the renamed id from the answer', async () => {
  const requests = [];
  const send = createRequest(async (...args) => {
    requests.push(args);
    return { json: { ok: true, profiles: LIST, renamed: 'p0123456789abcd' } };
  });
  const reply = await send({ action: 'rename', id: 'p0123456789abcd', name: '회사', path: 'C:\\x', exe: 'cmd' });
  assert.equal(reply.renamed, 'p0123456789abcd');
  assert.equal(reply.created, null);
  assert.deepEqual(requests, [['POST', '/v1/profiles', { action: 'rename', id: 'p0123456789abcd', name: '회사' }]]);
  await assert.rejects(
    createRequest(async () => ({ json: { ok: false, error: '같은 이름의 프로필이 이미 있습니다.' } }))({ action: 'rename', id: 'p0123456789abcd', name: '업무' }),
    /같은 이름/,
  );
});

// A tiny DOM, enough for the page script: elements with children, listeners, focus and attributes.
function fakeDom() {
  class El {
    constructor(tag) {
      this.tag = tag; this.children = []; this.listeners = {}; this.attrs = {}; this.dataset = {};
      this.classList = { toggle() {} }; this.hidden = false; this.disabled = false; this.value = ''; this.textContent = '';
    }
    append(...nodes) { this.children.push(...nodes); }
    replaceChildren(...nodes) { this.children = nodes; }
    setAttribute(k, v) { this.attrs[k] = v; }
    addEventListener(t, fn) { (this.listeners[t] ||= []).push(fn); }
    focus() { if (El.focused !== this) { El.focused = this; this.fire('focus'); } }
    select() { this.setSelectionRange(0, this.value.length); }
    setSelectionRange(start, end, direction) {
      this.selectionStart = start; this.selectionEnd = end; this.selectionDirection = direction;
    }
    querySelectorAll(sel) { return all(this).filter((e) => match(e, sel)); }
    querySelector(sel) { return this.querySelectorAll(sel)[0] || null; }
    fire(type, event = {}) {
      return Promise.all((this.listeners[type] || []).map((fn) => fn({ isTrusted: true, preventDefault() {}, ...event })));
    }
  }
  const all = (el) => el.children.flatMap((c) => [c, ...all(c)]);
  const match = (e, sel) => sel.split(',').some((part) => {
    part = part.trim();
    if (part.startsWith('.')) return (e.className || '').split(' ').includes(part.slice(1));
    if (part.startsWith('[data-focus-me')) return e.dataset.focusMe === '1';
    return e.tag === part;
  });
  const ids = {};
  for (const id of ['profiles-add', 'profiles-name', 'profiles-status', 'profiles-copy-status', 'profiles-items', 'profiles-retry', 'profiles-windows', 'profiles-windows-state',
    'profiles-windows-select', 'profiles-windows-apply', 'profiles-windows-reset']) ids[id] = new El(id);
  ids['profiles-add'].children.push(ids['profiles-name']);
  const doc = { getElementById: (id) => ids[id], createElement: (tag) => new El(tag), get activeElement() { return El.focused; } };
  return { doc, ids, El };
}

function loadPage(apiImpl, list) {
  const { doc, ids, El } = fakeDom();
  const calls = [];
  const win = {
    document: doc,
    navigator: { userActivation: { isActive: true } },
    naruApi: async (...args) => { calls.push(args[2]); return apiImpl(args[2]); },
  };
  win.top = win;
  const src = fs.readFileSync(path.join(EXT, 'profiles.js'), 'utf8');
  new Function('window', 'module', src.replace(/if \(typeof module[\s\S]*$/, 'start(window);})();'))(win, undefined);
  return { ids, calls, El, win, list };
}

const tick = () => new Promise((resolve) => setImmediate(resolve));
const rows = (ids) => ids['profiles-items'].children;
const find = (el, cls) => el.querySelectorAll('.' + cls)[0];

test('rename UI: only named rows have 이름 바꾸기, save confirms, cancel and Escape leave nothing changed', async () => {
  let current = JSON.parse(JSON.stringify(LIST));
  const { ids, calls } = loadPage((body) => {
    if (body.action === 'rename') {
      if (body.name === '개인') return { json: { ok: false, error: '같은 이름의 프로필이 이미 있습니다.' } };
      current = current.map((p) => (p.id === body.id ? { ...p, name: body.name } : p));
    }
    return { json: { ok: true, profiles: current, renamed: body.id } };
  });
  await tick(); await tick();
  assert.equal(rows(ids).length, 2);
  assert.equal(find(rows(ids)[0], 'profiles-rename'), undefined, 'the default profile cannot be renamed');
  const button = find(rows(ids)[1], 'profiles-rename');
  assert.equal(button.textContent, '이름 바꾸기');
  assert.match(button.attrs['aria-label'], /업무 이름 바꾸기/);

  // Cancel: no request.
  button.fire('click');
  let form = find(rows(ids)[1], 'profiles-rename-form');
  assert.ok(form, 'inline form shows');
  assert.equal(form.attrs['aria-label'], '업무 이름 바꾸기');
  find(form, 'profiles-rename-cancel').fire('click');
  assert.equal(find(rows(ids)[1], 'profiles-rename-form'), undefined);
  assert.equal(ids['profiles-status'].textContent, '이름 바꾸기를 취소했습니다.');
  assert.equal(calls.length, 1, 'only the initial list');

  // Escape cancels too; an unchanged or invalid name sends nothing.
  find(rows(ids)[1], 'profiles-rename').fire('click');
  form = find(rows(ids)[1], 'profiles-rename-form');
  find(form, 'profiles-rename-input').fire('keydown', { key: 'Escape' });
  assert.equal(find(rows(ids)[1], 'profiles-rename-form'), undefined);
  find(rows(ids)[1], 'profiles-rename').fire('click');
  form = find(rows(ids)[1], 'profiles-rename-form');
  find(form, 'profiles-rename-input').value = '  ';
  form.fire('submit');
  assert.match(ids['profiles-status'].textContent, /1~40자/);
  find(form, 'profiles-rename-input').value = '업무';
  form.fire('submit');
  await tick();
  assert.equal(calls.length, 1);

  // A host refusal is shown and the typed name stays in the field.
  form = find(rows(ids)[1], 'profiles-rename-form') || (find(rows(ids)[1], 'profiles-rename').fire('click'), find(rows(ids)[1], 'profiles-rename-form'));
  find(form, 'profiles-rename-input').value = '개인';
  form.fire('submit');
  await tick(); await tick();
  assert.deepEqual(calls.at(-1), { action: 'rename', id: 'p0123456789abcd', name: '개인' });
  assert.match(ids['profiles-status'].textContent, /같은 이름/);
  form = find(rows(ids)[1], 'profiles-rename-form');
  assert.equal(find(form, 'profiles-rename-input').value, '개인');

  // Save: the list is drawn again with the new name, the form closes.
  find(form, 'profiles-rename-input').value = ' 회사 ';
  form.fire('submit');
  await tick(); await tick();
  assert.deepEqual(calls.at(-1), { action: 'rename', id: 'p0123456789abcd', name: '회사' });
  assert.equal(find(rows(ids)[1], 'profiles-rename-form'), undefined);
  assert.equal(find(rows(ids)[1], 'strong'), undefined);
  assert.match(ids['profiles-status'].textContent, /‘회사’/);
  assert.equal(calls.every((c) => c.action !== 'open' && c.action !== 'delete'), true, 'no open or delete on rename');
});

test('rename UI also works on the active named profile and ignores untrusted clicks', async () => {
  const active = [
    { id: 'default', name: '기본 프로필', default: true, current: false },
    { id: 'p0123456789abcd', name: '업무', default: false, current: true },
  ];
  const { ids, calls } = loadPage(() => ({ json: { ok: true, profiles: active } }));
  await tick(); await tick();
  const button = find(rows(ids)[1], 'profiles-rename');
  assert.ok(button, 'active named row has the action');
  button.fire('click', { isTrusted: false });
  assert.equal(find(rows(ids)[1], 'profiles-rename-form'), undefined, 'script clicks are ignored');
  button.fire('click');
  assert.ok(find(rows(ids)[1], 'profiles-rename-form'));
  assert.equal(calls.length, 1);
});

test('each row copies the stable ID, with an accessible selection if the clipboard is unavailable', async () => {
  const renamed = { ...LIST[1], name: '<새 이름>' };
  const { ids, El, calls, win } = loadPage(() => ({ json: { ok: true, profiles: [LIST[0], renamed] } }));
  const copied = [];
  win.navigator.clipboard = { writeText: async (value) => copied.push(value) };
  await tick();
  const defaultCopy = find(rows(ids)[0], 'profiles-copy-id');
  const namedCopy = find(rows(ids)[1], 'profiles-copy-id');
  assert.equal(namedCopy.attrs['aria-label'], '<새 이름> 프로필 ID 복사');
  await namedCopy.fire('click', { isTrusted: false });
  await defaultCopy.fire('click');
  await namedCopy.fire('click');
  assert.deepEqual(copied, [LIST[0].id, renamed.id]);
  assert.equal(ids['profiles-copy-status'].textContent, '프로필 ID를 복사했습니다.');
  assert.equal(calls.length, 1);

  win.navigator.clipboard.writeText = async () => { throw new Error('denied'); };
  namedCopy.focus();
  await namedCopy.fire('click');
  const field = find(rows(ids)[1], 'profiles-copy-value');
  assert.equal(field.hidden, false);
  assert.equal(field.readOnly, true);
  assert.equal(field.value, renamed.id);
  assert.equal(El.focused, field);
  assert.deepEqual([field.selectionStart, field.selectionEnd], [0, renamed.id.length]);
  assert.match(ids['profiles-copy-status'].textContent, /Ctrl\+C/);
});

test('refreshing rows preserves focus, selection and an unfinished rename and new profile name', async () => {
  const reply = (id, state) => ({ json: { ok: true, profiles: LIST, windows_open: { applies: true, id, state } } });
  let finishWindowsChange;
  const { ids, El } = loadPage((body) => body.action === 'set_windows_open'
    ? new Promise((resolve) => { finishWindowsChange = () => resolve(reply(body.id, 'chosen')); })
    : reply('default', 'default'));
  await tick();
  find(rows(ids)[1], 'profiles-rename').fire('click');
  const form = find(rows(ids)[1], 'profiles-rename-form');
  const draft = find(form, 'profiles-rename-input');
  draft.value = ' 입력 중인 이름 ';
  ids['profiles-name'].value = '새 프로필 초안';
  ids['profiles-windows-select'].value = LIST[1].id;
  await ids['profiles-windows-apply'].fire('click');
  draft.focus();
  draft.setSelectionRange(1, 4, 'backward');
  finishWindowsChange();
  await tick();
  const drawn = find(rows(ids)[1], 'profiles-rename-input');
  assert.equal(drawn.value, draft.value);
  assert.equal(El.focused, drawn);
  assert.deepEqual([drawn.selectionStart, drawn.selectionEnd, drawn.selectionDirection], [1, 4, 'backward']);
  assert.equal(ids['profiles-name'].value, '새 프로필 초안');
});

test('profile actions need a trusted current activation', () => {
  assert.equal(explicitAction({ isTrusted: true }, { isActive: true }), true);
  assert.equal(explicitAction({ isTrusted: false }, { isActive: true }), false);
  assert.equal(explicitAction({ isTrusted: true }, { isActive: false }), false);
  assert.equal(explicitAction({ isTrusted: true }, undefined), false);
});

test('the profile page is a locked-down top-level page in Korean that fits the shell theme', () => {
  const html = fs.readFileSync(path.join(EXT, 'profiles.html'), 'utf8');
  assert.match(html, /<html lang="ko">/);
  assert.match(html, /connect-src https:\/\/naru-api\.localhost;/);
  assert.match(html, /form-action 'none'/);
  assert.match(html, /default-src 'none'/);
  assert.doesNotMatch(html, /<script\b[^>]*>[^<]+<\/script>/, 'no inline script');
  assert.doesNotMatch(html, /\sstyle\s*=/i);
  assert.match(html, /href="ui\.css"/);
  assert.match(html, /href="ui-dark\.css"/);
  assert.match(html, /프로필 만들기/);
  // The page never asks for a folder.
  assert.doesNotMatch(html, /type=["']file|webkitdirectory|경로/i);
  const css = fs.readFileSync(path.join(EXT, 'profiles.css'), 'utf8');
  assert.doesNotMatch(css, /#[0-9a-f]{3,8}\b/i, 'colours come from the theme tokens');
  const js = fs.readFileSync(path.join(EXT, 'profiles.js'), 'utf8');
  assert.doesNotMatch(js, /\/v1\/(command|vault|terminal|device)/, 'only the profile route');
  // The extension never runs in a private window.
  const manifest = JSON.parse(fs.readFileSync(path.join(EXT, 'manifest.json'), 'utf8'));
  assert.equal(manifest.incognito, 'not_allowed');
  assert.ok(!JSON.stringify(manifest.web_accessible_resources || []).includes('profiles'), 'not reachable from web pages');
});

test('the static CLI guide has PowerShell commands and a link back to the profile list', () => {
  const guide = fs.readFileSync(path.join(EXT, 'profile-cli.html'), 'utf8');
  const page = fs.readFileSync(path.join(EXT, 'profiles.html'), 'utf8');
  assert.match(page, /href="profile-cli\.html">프로필·대화·루틴 CLI</);
  assert.match(guide, /href="profiles\.html"/);
  const commands = [
    'routines list',
    '--json routines get &lt;루틴 ID&gt;',
    'routines pause &lt;루틴 ID&gt;',
    'routines resume &lt;루틴 ID&gt;',
    'profiles list',
    '--json profiles list',
    "--profile '&lt;절대 경로&gt;' profiles list",
    "profiles open '&lt;프로필 ID&gt;'",
    'profiles windows-open',
    "profiles windows-open '&lt;프로필 ID&gt;'",
    'profiles windows-open default',
    'projects list',
    'sessions list [--project &lt;프로젝트 ID&gt;] [--archived] [--limit N] [--offset N]',
    'sessions inspect &lt;id&gt; [--limit N] [--offset N]',
    'sessions inspect &lt;id&gt; --latest',
    'sessions wait &lt;id&gt; [--timeout 초]',
    'sessions open &lt;id&gt;',
    "sessions send &lt;id&gt; '새 메시지'",
    'sessions send &lt;id&gt; --stdin',
    'sessions queue &lt;id&gt;',
    "sessions queue &lt;id&gt; edit &lt;timestamp&gt; '새 텍스트'",
    'sessions queue &lt;id&gt; remove &lt;timestamp&gt;',
    'sessions queue &lt;id&gt; move &lt;timestamp&gt; --before &lt;기준 timestamp&gt;',
    'sessions queue &lt;id&gt; move &lt;timestamp&gt; --end',
    'sessions queue &lt;id&gt; send-now &lt;timestamp&gt;',
    'sessions stop &lt;id&gt;',
    'sessions archive &lt;id&gt;',
    'sessions restore &lt;id&gt;',
    'sessions delete &lt;id&gt;',
    'sessions delete &lt;id&gt; --yes',
  ];
  for (const command of commands) assert.ok(guide.includes(`<code>.\\naru-cli.exe ${command}</code>`), command);
  assert.doesNotMatch(guide, /naru-api\.js|profiles\.js|https?:\/\//);
});
