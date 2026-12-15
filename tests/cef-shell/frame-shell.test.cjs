'use strict';
// Unit tests for the custom CEF Views frame chrome (frame-shell.js, frame-shell.html, frame-shell.css).
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const F = require(path.join(__dirname, '..', '..', 'cef-host', 'extension', 'frame-shell.js'));
const O = require(path.join(__dirname, '..', '..', 'cef-host', 'extension', 'frame-shell-overlays.js'));
const S = require(path.join(__dirname, '..', '..', 'cef-host', 'extension', 'shell-frame.js'));
const EXT = path.join(__dirname, '..', '..', 'cef-host', 'extension');

function stubApi(handler) {
  const calls = [];
  globalThis.naruApi = async (method, urlPath, body) => {
    calls.push({ method, path: urlPath, body });
    return handler ? handler(method, urlPath, body) : { ok: true, status: 200, json: { ok: true } };
  };
  return {
    calls,
    restore() {
      delete globalThis.naruApi;
    },
  };
}

test('displayAddress and securityKind format URLs and schemes safely', () => {
  assert.equal(F.displayAddress('', ''), '나루 · 새 탭 / 워크스페이스');
  assert.equal(F.displayAddress('about:blank', '비공개 새 탭'), '비공개 새 탭');
  assert.equal(
    F.displayAddress('chrome-extension://gpeoaafiehpfjmacmkloaghjnndnfjok/newtab.html', '새 탭'),
    '나루 · 새 탭 / 워크스페이스'
  );
  assert.equal(
    F.displayAddress('chrome-extension://gpeoaafiehpfjmacmkloaghjnndnfjok/vault.html#passkeys', '나루 Vault'),
    '나루 · Vault 보안 센터'
  );
  assert.equal(
    F.displayAddress('chrome-extension://gpeoaafiehpfjmacmkloaghjnndnfjok/settings.html', '나루 설정'),
    '나루 · 설정 › 기본 및 시작'
  );
  assert.equal(
    F.displayAddress('chrome-extension://gpeoaafiehpfjmacmkloaghjnndnfjok/settings.html#appearance', '나루 설정'),
    '나루 · 설정 › 화면 및 모양'
  );
  assert.equal(
    F.displayAddress('chrome-extension://gpeoaafiehpfjmacmkloaghjnndnfjok/settings.html#devices', '나루 설정'),
    '나루 · 설정 › 기기와 도구'
  );
  assert.equal(
    F.displayAddress('https://github.com/naru-browser', 'GitHub'),
    'github.com/naru-browser'
  );
  assert.equal(
    F.activeNaruPage('chrome-extension://gpeoaafiehpfjmacmkloaghjnndnfjok/settings.html#channels'),
    'settings.html'
  );
  assert.equal(F.activeNaruPage('https://example.com'), '');

  assert.equal(F.securityKind('https://github.com'), 'https');
  assert.equal(F.securityKind('http://localhost:3000'), 'http');
  assert.equal(F.securityKind('chrome-extension://gpeoaafiehpfjmacmkloaghjnndnfjok/vault.html'), 'naru');
  assert.equal(F.securityKind('about:blank'), 'naru');
});

test('settings breadcrumbs use canonical labels, protect the extension origin and preserve old management routes', () => {
  const origin = 'chrome-extension://gpeoaafiehpfjmacmkloaghjnndnfjok/';
  for (const [page, label] of [
    ['settings.html#unsupported', '기본 및 시작'],
    ['settings.html#channels', '채널'],
    ['settings.html?beta-welcome=1#accounts', 'AI 모델 › 공급자'],
    ['settings.html#access', '에이전트 및 권한 › 접근 권한'],
    ['settings.html#permissions', '방패 및 개인정보'],
    ['settings.html#skills', '스킬 및 MCP › 스킬'],
    ['settings.html#plugins/mcp', '스킬 및 MCP › MCP 서버'],
    ['settings.html#memory', '기억 및 컨텍스트 › 개요'],
    ['settings.html#memory-history', '기억 및 컨텍스트 › 기록'],
    ['settings.html#memory-configure', '기억 및 컨텍스트 › 설정'],
    ['settings.html#conversations', '대화 목록'],
    ['settings.html#devices-extensions', '기기와 도구'],
    ['vault.html#settings-passwords', '비밀번호 금고'],
    ['context-activity.html#settings-context', '상황 인식'],
  ]) {
    assert.equal(F.displayAddress(origin + page, ''), '나루 · 설정 › ' + label, page);
  }
  assert.equal(F.displayAddress(origin + 'context-activity.html', ''), '나루 · 상황 인식 · OCR');
  const other = 'chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/settings.html#channels';
  assert.equal(F.displayAddress(other, '설정'), other);
  assert.equal(F.activeNaruPage(other), '');
});

test('frame-shell.html follows MV3 CSP without inline scripts or styles', () => {
  const html = fs.readFileSync(path.join(EXT, 'frame-shell.html'), 'utf8');
  assert.ok(!/<script\b[^>]*>[^<]+<\/script>/.test(html), 'no inline script');
  assert.ok(!/<style\b/i.test(html), 'no inline style element');
  assert.ok(!/\sstyle\s*=/i.test(html), 'no inline style attribute');
  assert.match(html, /href="ui\.css"/);
  assert.match(html, /href="ui-dark\.css"/);
  assert.match(html, /href="frame-shell\.css"/);
  assert.match(html, /src="frame-shell\.js"/);
});

test('createTopbar renders navigation, omnibox, Vault badge, Ask Naru pill, zoom, split, downloads, and private mode', async () => {
  const stub = stubApi();
  try {
    const doc = D.makeDoc();
    const win = { addEventListener() {}, setTimeout() { return 1; } };
    const topbar = F.createTopbar(doc, win, 1);
    assert.equal(topbar.el.getAttribute('data-role'), 'frame-topbar');

    topbar.render({
      vault: { enrolled: true, locked: false },
      window: {
        is_private: false,
        sidebar_collapsed: false,
        sidepanel_open: true,
        maximized: false,
        active_tab_id: 2,
        split_tab_id: 3,
        omnibox_focus_seq: 0,
        command_palette_seq: 0,
        downloads: [{ id: 1, file_name: 'release.zip', received_bytes: 50, total_bytes: 100, state: 'in_progress' }],
        tabs: [
          { id: 2, url: 'chrome-extension://gpeoaafiehpfjmacmkloaghjnndnfjok/vault.html', title: '나루 Vault', can_go_back: true, can_go_forward: false, loading: true, zoom_percent: 125 },
          { id: 3, url: 'https://github.com', title: 'GitHub', can_go_back: false, can_go_forward: false, loading: false, zoom_percent: 100 },
        ],
      },
    });

    assert.equal(D.text(D.one(topbar.el, 'frame-vault-status')), 'Vault 잠금 해제');
    assert.equal(D.one(topbar.el, 'frame-ask-naru').getAttribute('aria-pressed'), 'true');
    assert.equal(D.one(topbar.el, 'frame-back').disabled, false);
    assert.equal(D.one(topbar.el, 'frame-forward').disabled, true);
    assert.equal(D.one(topbar.el, 'frame-split-toggle').getAttribute('aria-pressed'), 'true');
    assert.equal(D.one(topbar.el, 'frame-split-controls').hidden, false);
    assert.equal(D.one(topbar.el, 'frame-zoom').hidden, false);
    assert.equal(D.text(D.one(topbar.el, 'frame-zoom-reset')), '125%');
    assert.equal(D.one(topbar.el, 'frame-download-toast').hidden, false);
    assert.match(D.text(D.one(topbar.el, 'frame-download-toast')), /release\.zip · 50%/);
    assert.ok(D.one(topbar.el, 'frame-load-bar').className.includes('is-loading'));
    assert.equal(D.one(topbar.el, 'frame-private-badge').hidden, true);

    await D.one(topbar.el, 'frame-download-dismiss').click();
    assert.equal(stub.calls.at(-1).body.action, 'dismiss_downloads');

    // Switch to private window mode: Vault & Ask Naru hidden, private badge visible.
    topbar.render({
      vault: { enrolled: true, locked: false },
      window: {
        is_private: true,
        active_tab_id: 9,
        tabs: [{ id: 9, url: 'https://example.com', title: 'Example', zoom_percent: 100 }],
      },
    });
    assert.equal(D.one(topbar.el, 'frame-private-badge').hidden, false);
    assert.equal(D.one(topbar.el, 'frame-vault-status').hidden, true);
    assert.equal(D.one(topbar.el, 'frame-ask-naru').hidden, true);
  } finally {
    stub.restore();
  }
});

test('Command Palette searches tabs, chats, bookmarks, closed tabs, screens, and dispatches selected action', async () => {
  const stub = stubApi();
  try {
    const doc = D.makeDoc();
    const win = { addEventListener() {}, setTimeout() { return 1; } };
    const topbar = F.createTopbar(doc, win, 1);

    const frameSnap = {
      vault: { enrolled: false, locked: false },
      window: {
        is_private: false,
        active_tab_id: 10,
        command_palette_seq: 1,
        bookmarks: [{ id: 'bm-1', label: 'Rust Docs', url: 'https://docs.rs' }],
        closed_tabs: [{ title: '이전 GitHub 탭', url: 'https://github.com/rust-lang' }],
        tabs: [{ id: 10, url: 'https://example.com', title: 'Example', zoom_percent: 100 }],
      },
    };
    topbar.renderAiState({
      ai: { workspace: { active_id: 'c1', conversations: [{ id: 'c1', title: '아키텍처 검토', archived: false }] } },
    });
    topbar.render(frameSnap);

    const palette = D.one(topbar.el, 'command-palette');
    const cmdInput = D.one(topbar.el, 'command-palette-input');
    assert.equal(palette.hidden, false);

    cmdInput.value = '아키텍처';
    await cmdInput.fire('input');
    const list = D.one(topbar.el, 'command-palette-list');
    assert.equal(list.children.length, 1);
    assert.match(list.children[0].textContent, /아키텍처 검토/);

    await cmdInput.fire('keydown', { key: 'Enter', preventDefault() {} });
    await new Promise((r) => setTimeout(r, 0));
    assert.equal(palette.hidden, true);
    assert.deepEqual(stub.calls.map((c) => c.path), ['/v1/state?since=0', '/v1/command', '/v1/frame']);
    assert.equal(stub.calls[1].body.id, 'c1');
    assert.equal(stub.calls[2].body.page, 'conversation.html');
  } finally {
    await new Promise((r) => setTimeout(r, 0));
    stub.restore();
  }
});

test('settings palette commands open canonical pages with legacy management still reachable', async () => {
  const stub = stubApi();
  try {
    const frame = { window: { tabs: [] } };
    const settings = F.buildCommandPaletteItems(frame, null, '설정').filter((item) => item.group === '설정');
    assert.deepEqual(settings.map(({ title, payload }) => [title, payload.page]), [
      ['기본 및 시작', 'settings.html#general'],
      ['화면 및 모양', 'settings.html#appearance'],
      ['미니 팝업', 'settings.html#mini-popup'],
      ['방패 및 개인정보', 'settings.html#privacy'],
      ['비밀번호 금고', 'vault.html#settings-passwords'],
      ['AI 모델', 'settings.html#models'],
      ['에이전트 및 권한', 'settings.html#agents'],
      ['보관된 대화', 'settings.html#archived-chats'],
      ['프로젝트', 'settings.html#projects'],
      ['루틴', 'settings.html#routines'],
      ['기억 및 컨텍스트', 'settings.html#memory'],
      ['스킬 및 MCP', 'settings.html#plugins'],
      ['채널', 'settings.html#channels'],
      ['CLI 및 개발자', 'settings.html#developers'],
    ]);
    assert.deepEqual(F.buildCommandPaletteItems(frame, null, '확장 프로그램 관리').map((item) => item.payload.page),
      ['settings.html#devices-extensions']);
    for (const w of [{ is_private: true }, { is_app_window: true }]) {
      assert.deepEqual(F.buildCommandPaletteItems({ window: w }, null, '채널'), []);
    }
    const doc = D.makeDoc();
    const topbar = F.createTopbar(doc, { addEventListener() {}, setTimeout: () => 1 }, 7);
    topbar.render(frame);
    topbar.openPalette();
    const input = D.one(topbar.el, 'command-palette-input');
    input.value = '채널';
    await input.fire('input');
    await input.fire('keydown', { key: 'Enter', preventDefault() {} });
    assert.deepEqual(stub.calls.at(-1).body, { window_id: 7, action: 'open_naru_page', page: 'settings.html#channels' });

    topbar.openPalette();
    input.value = '작업 목록';
    await input.fire('input');
    await input.fire('keydown', { key: 'Enter', preventDefault() {} });
    assert.deepEqual(stub.calls.at(-1).body, { window_id: 7, action: 'open_naru_page', page: 'tasks.html' });
    const sidebar = F.createSidebar(doc, { addEventListener() {} }, 7);
    const [tasks] = D.all(D.one(sidebar.el, 'frame-foot'), (node) => node.getAttribute('data-page') === 'tasks.html');
    assert.equal(D.text(tasks), '작업');
    await tasks.click();
    assert.deepEqual(stub.calls.slice(-2).map(({ body }) => body), [
      { window_id: 7, action: 'open_naru_page', page: 'tasks.html' },
      { window_id: 7, action: 'open_naru_page', page: 'tasks.html' },
    ]);
  } finally {
    stub.restore();
  }
});

test('media window uses the current tab identity and stays out of private, app and internal pages', async () => {
  const stub = stubApi();
  try {
    const doc = D.makeDoc();
    doc.documentElement = doc.createElement('html');
    const win = { addEventListener() {}, setTimeout: () => 1 };
    const topbar = F.createTopbar(doc, win, 7, false);
    const sidebar = F.createSidebar(doc, win, 7);
    const frame = { window_id: 7, mediaWindowSupported: true, active_tab_id: 12,
      tabs: [{ id: 12, title: 'Video', url: 'https://example.org/watch?v=17' }], bookmarks: [], downloads: [] };
    const render = (changes) => topbar.render({ window: { ...frame, ...changes } });
    const btn = D.one(topbar.el, 'frame-open-media');
    for (const flags of [{ is_private: true }, { is_app_window: true }, { mediaWindowSupported: false }]) {
      render(flags);
      assert.equal(btn.hidden, true);
    }
    render({ tabs: [{ id: 12, url: 'chrome://settings/' }] });
    assert.equal(btn.disabled, true);
    render({ readerActive: true });
    assert.equal(btn.disabled, true);
    render({});
    await D.one(topbar.el, 'frame-overflow-btn').click();
    assert.equal(btn.hidden, false);
    assert.equal(btn.disabled, false);
    await btn.click();
    const expected = { window_id: 7, action: 'open_media_window', tab_id: 12 };
    assert.deepEqual(stub.calls.at(-1).body, expected);
    assert.equal(D.one(topbar.el, 'frame-overflow-bar').hidden, true);
    sidebar.renderFrame({ revision: 1, window: frame });
    await D.one(sidebar.el, 'frame-tab-menu-btn').click();
    await D.one(sidebar.el, 'tab-op-media').click();
    assert.deepEqual(stub.calls.at(-1).body, expected);
  } finally {
    stub.restore();
  }
});

test('Netflix watch shortcut stays available during notification requests without changing permission', async () => {
  const stub = stubApi();
  try {
    const doc = D.makeDoc();
    const win = { addEventListener() {}, setTimeout: () => 1 };
    const bar = F.createTopbar(doc, win, 7, false);
    const player = 'https://www.netflix.com/watch/123?trackId=42#time';
    const frame = { window_id: 7, mediaWindowSupported: true, inlineMediaActive: false, active_tab_id: 17,
      pending_permission: { id: 12, display_origin: 'www.netflix.com', labels: ['알림'], can_persist: true },
      tabs: [{ id: 17, url: player }], downloads: [], bookmarks: [] };
    const render = (changes = {}) => bar.render({ window: { ...frame, ...changes } });
    const watch = D.one(bar.el, 'frame-watch-media');
    const prompt = D.one(bar.el, 'frame-permission-bar');
    render();
    assert.equal(prompt.hidden, false);
    assert.equal(D.one(bar.el, 'frame-overflow-bar').hidden, true);
    assert.equal(watch.hidden, false);
    assert.equal(stub.calls.length, 0);
    await watch.click();
    assert.deepEqual(stub.calls.map(c => c.body), [{ window_id: 7, action: 'use_tab_media', tab_id: 17 }]);
    assert.equal(prompt.hidden, false);
    render({ inlineMediaActive: true });
    assert.equal(D.one(bar.el, 'frame-inline-badge').hidden, false);
    assert.equal(D.one(bar.el, 'frame-inline-media').hidden, true);
    assert.equal(D.one(bar.el, 'frame-open-media').hidden, true);
    assert.equal(watch.hidden, true);
    await watch.click();
    assert.equal(stub.calls.length, 1);
    for (const url of [
      'http://www.netflix.com/watch/123', 'https://netflix.com.example.org/watch/123',
      'https://www.netflix.com@elsewhere.example/watch/123', 'https://www.netflix.com/browse',
      'https://www.netflix.com/login?continue=/watch/123', 'https://netflix.com/watch/123other',
      'https://example.org/?url=' + player,
    ]) {
      render({ tabs: [{ id: 17, title: 'Netflix', url }] });
      assert.equal(watch.hidden, true, url);
    }
    for (const flags of [
      { is_private: true }, { is_app_window: true }, { readerActive: true }, { mediaWindowSupported: false },
      { active_tab_id: 99 }, { tabs: [{ id: 17, url: player, sleeping: true }] },
    ]) {
      render(flags);
      assert.equal(watch.hidden, true);
      await watch.click();
    }
    assert.equal(stub.calls.length, 1);
    render({ active_tab_id: 21, pending_permission: null, tabs: [{ id: 21, url: 'https://netflix.com/kr/watch/42' }] });
    assert.equal(watch.hidden, false);
    await watch.click();
    assert.deepEqual(stub.calls.at(-1).body, { window_id: 7, action: 'use_tab_media', tab_id: 21 });
    render({ pending_permission: null, tabs: [{ id: 17, url: 'https://example.org/video' }] });
    assert.equal(D.one(bar.el, 'frame-inline-badge').hidden, true);
    await D.one(bar.el, 'frame-overflow-btn').click();
    await D.one(bar.el, 'frame-inline-media').click();
    assert.deepEqual(stub.calls.at(-1).body, { window_id: 7, action: 'use_tab_media', tab_id: 17 });
  } finally { stub.restore(); }
});

test('topbar displays measured content zoom and waits for the host reset result', async () => {
  const stub = stubApi();
  try {
    const topbar = F.createTopbar(D.makeDoc(), { addEventListener() {}, setTimeout: () => 1 }, 1);
    const renderZoom = (zoom_percent) => topbar.render({ window: {
      active_tab_id: 1,
      tabs: [{ id: 1, url: 'https://example.com', zoom_percent }],
    } });
    const zoom = D.one(topbar.el, 'frame-zoom');
    const reset = D.one(topbar.el, 'frame-zoom-reset');
    renderZoom(null);
    assert.equal(zoom.hidden, true);
    assert.equal(reset.textContent, '');
    renderZoom(150);
    assert.equal(zoom.hidden, false);
    await reset.click();
    assert.equal(stub.calls.at(-1).body.action, 'zoom_reset');
    assert.equal(reset.textContent, '150%');
    renderZoom(125);
    assert.equal(reset.textContent, '125%');
    renderZoom(200 / 3);
    assert.equal(reset.textContent, '67%');
  } finally {
    stub.restore();
  }
});

test('sidebar tab count and keyboard mode switching share the existing chat demand path', async () => {
  const stub = stubApi();
  try {
    const doc = D.makeDoc();
    const sidebar = F.createSidebar(doc, { addEventListener() {} }, 5);
    sidebar.renderFrame({ window: { tabs: [{ id: 7, title: '나루' }], active_tab_id: 7, bookmarks: [] } });
    const tabs = D.one(sidebar.el, 'frame-side-mode-tabs');
    const chats = D.one(sidebar.el, 'frame-side-mode-chats');
    assert.equal(D.one(tabs, 'frame-tab-count').textContent, '1');
    assert.equal(D.one(sidebar.el, 'frame-bookmark-edit').hidden, true);
    assert.equal(tabs.getAttribute('aria-controls'), D.one(sidebar.el, 'frame-tabs-section').getAttribute('id'));
    assert.equal(chats.getAttribute('aria-controls'), D.one(sidebar.el, 'frame-chats-section').getAttribute('id'));
    assert.equal(tabs.getAttribute('tabindex'), '0');
    assert.equal(chats.getAttribute('tabindex'), '-1');
    for (const flags of [{ ctrlKey: true }, { isComposing: true }, { keyCode: 229 }]) {
      await tabs.fire('keydown', { key: 'ArrowRight', ...flags });
      assert.equal(tabs.getAttribute('aria-selected'), 'true');
    }
    await tabs.fire('keydown', { key: 'ArrowRight' });
    assert.equal(doc.activeElement, chats);
    assert.equal(chats.getAttribute('tabindex'), '0');
    assert.equal(D.one(sidebar.el, 'frame-tabs-section').hidden, true);
    await chats.fire('keydown', { key: 'Home' });
    assert.equal(doc.activeElement, tabs);
    assert.equal(D.one(sidebar.el, 'frame-chats-section').hidden, true);
  } finally { stub.restore(); }
});

test('sidebar profile snapshots hide only bookmark tiles and cap recent chats without changing the workspace', async () => {
  const stub = stubApi();
  try {
    const sidebar = F.createSidebar(D.makeDoc(), { addEventListener() {} }, 5);
    const bookmarks = D.one(sidebar.el, 'frame-bookmarks-section');
    const grid = D.one(sidebar.el, 'frame-bookmarks');
    const chats = D.one(sidebar.el, 'frame-chats-section');
    const list = D.one(sidebar.el, 'frame-chats');
    const modeBar = D.one(sidebar.el, 'frame-side-mode');
    const modeTabs = D.one(sidebar.el, 'frame-side-mode-tabs');
    const modeChats = D.one(sidebar.el, 'frame-side-mode-chats');
    assert.equal(bookmarks.hidden, true);
    const conversations = Object.freeze(Array.from({ length: 13 }, (_, n) => Object.freeze({
      id: 'c' + n, title: '대화 ' + n, archived: n === 0,
    })));
    sidebar.renderAiState({ ai: { workspace: { active_id: 'c1', conversations } } });
    const tiles = [{ id: 'b', label: '저장한 북마크', url: 'https://example.com' }];
    const render = (settings) => sidebar.renderFrame({ window: { tabs: [], bookmarks: tiles, ...settings } });
    for (const [sidebar_recent_chats, sidebar_bookmarks, count] of [[3, false, 3], [10, true, 10], [5, false, 5], [undefined, true, 5]]) {
      await modeTabs.click();
      render({ sidebar_recent_chats, sidebar_bookmarks });
      assert.equal(modeBar.hidden, false);
      assert.equal(bookmarks.hidden, !sidebar_bookmarks);
      assert.equal(grid.children.length, sidebar_bookmarks ? 1 : 0);
      assert.equal(chats.hidden, true);
      await modeChats.click();
      assert.equal(bookmarks.hidden, true);
      assert.equal(chats.hidden, false);
      assert.equal(list.children.length, count);
      assert.equal(D.text(list.children[0]), '대화 1');
    }
    await modeTabs.click();
    await D.one(sidebar.el, 'frame-side-search-toggle').click();
    const search = D.one(sidebar.el, 'frame-side-search');
    search.value = '대화 12';
    await search.fire('input');
    assert.equal(chats.hidden, false);
    assert.equal(D.text(list.children[0]), '대화 12');
    await D.one(sidebar.el, 'frame-open-all-chats').click();
    assert.deepEqual(stub.calls.at(-1).body, { window_id: 5, action: 'open_naru_page', page: 'settings.html#conversations' });
    assert.equal(conversations.length, 13);
    render({ is_private: true, sidebar_bookmarks: true, sidebar_recent_chats: 10 });
    assert.equal(modeBar.hidden, true);
    assert.equal(bookmarks.hidden, true);
    assert.equal(chats.hidden, true);
    assert.equal(list.children.length, 0);
  } finally {
    stub.restore();
  }
});

test('sidebar shows new tabs in the host order around pinned and grouped tabs', async () => {
  const stub = stubApi();
  try {
    const doc = D.makeDoc();
    const sidebar = F.createSidebar(doc, { addEventListener() {} }, 5);
    const pinned = { id: 1, pinned: true, title: '고정 탭' };
    const grouped = { id: 2, group_id: 'g', title: '그룹 탭' };
    const added = { id: 3, title: '새 탭' };
    const group = { id: 'g', title: '그룹', color: 'blue', collapsed: false };
    const render = (new_tab_position, tabs, groups = [group]) => sidebar.renderFrame({
      window: { new_tab_position, active_tab_id: 3, split_tab_id: 1, tabs, tab_groups: groups },
    });
    const pinnedTiles = () => D.one(sidebar.el, 'frame-pinned-tabs').children.filter((node) => node.getAttribute('data-tab-id'));
    const rows = () => D.one(sidebar.el, 'frame-tabs').children.filter((node) => node.getAttribute('data-tab-id'));
    const ids = () => rows().map((node) => node.getAttribute('data-tab-id'));
    render('top', [pinned, grouped]);
    await D.one(sidebar.el, 'frame-new-tab').click();
    assert.deepEqual(stub.calls.at(-1).body, { window_id: 5, action: 'create_tab', url: '', activate: true });
    render('top', [pinned, added, grouped]);
    assert.deepEqual(pinnedTiles().map((node) => node.getAttribute('data-tab-id')), ['1']);
    assert.deepEqual(ids(), ['3', '2']);
    assert.match(D.text(pinnedTiles()[0]), /분할/);
    render('top', [{ ...pinned, group_id: 'g' }, added, grouped]);
    assert.deepEqual(ids(), ['3', '2']);
    assert.equal(D.byRole(sidebar.el, 'frame-tab-group').length, 1);
    render('bottom', [pinned, grouped, added]);
    assert.deepEqual(ids(), ['2', '3']);
    const neighbor = { id: 4, title: '마지막 탭' };
    const collapsed = [{ ...group, collapsed: true }];
    render('bottom', [pinned, grouped, added, neighbor], collapsed);
    await D.one(rows()[0], 'frame-tab-close').click();
    assert.equal(stub.calls.at(-1).body.tab_id, 3);
    render('bottom', [pinned, grouped, neighbor], collapsed);
    assert.equal(doc.activeElement, rows()[0].children[0]);
  } finally {
    stub.restore();
  }
});

test('Find bar opens, updates counts, steps next/prev, and stops finding on Esc', async () => {
  const stub = stubApi();
  try {
    const doc = D.makeDoc();
    const win = { addEventListener() {}, setTimeout() { return 1; } };
    const topbar = F.createTopbar(doc, win, 1);
    topbar.render({
      window: {
        active_tab_id: 1,
        tabs: [{ id: 1, url: 'https://example.com', title: 'Example', zoom_percent: 100 }],
        find: { open: true, query: 'naru', count: 12, active_ordinal: 3, focus_seq: 1 },
      },
    });
    const findBar = D.one(topbar.el, 'find-bar');
    assert.equal(findBar.hidden, false);
    assert.equal(D.text(D.one(topbar.el, 'find-count')), '3/12');
    await D.one(topbar.el, 'find-next').click();
    assert.equal(stub.calls.at(-1).body.action, 'find');
    assert.equal(stub.calls.at(-1).body.forward, true);
    await D.one(topbar.el, 'find-prev').click();
    assert.equal(stub.calls.at(-1).body.forward, false);
    await D.one(topbar.el, 'find-close').click();
    assert.equal(stub.calls.at(-1).body.action, 'stop_find');
  } finally {
    stub.restore();
  }
});

test('createSidebar renders bookmarks editor, tab actions menu, recently closed tabs, and isolates private mode', async () => {
  const stub = stubApi();
  try {
    const doc = D.makeDoc();
    const win = { addEventListener() {}, setTimeout() { return 1; } };
    const sidebar = F.createSidebar(doc, win, 1);

    sidebar.renderAiState({
      ai: {
        workspace: {
          active_id: 'c1',
          conversations: [{ id: 'c1', title: 'v1.5.0 리뷰', archived: false }],
        },
      },
    });
    sidebar.renderFrame({
      window: {
        is_private: false,
        active_tab_id: 10,
        split_tab_id: 11,
        bookmarks: [{ id: 'bm-1', label: 'GitHub', url: 'https://github.com' }],
        closed_tabs: [{ title: '닫힌 문서', url: 'https://docs.rs' }],
        tabs: [
          { id: 10, title: '나루 Vault', url: 'chrome-extension://gpeoaafiehpfjmacmkloaghjnndnfjok/vault.html', loading: false, is_naru: true, pinned: true, muted: false },
          { id: 11, title: 'GitHub', url: 'https://github.com/naru-browser', loading: false, is_naru: false, pinned: false, muted: true },
        ],
      },
    });

    assert.equal(D.one(sidebar.el, 'frame-bookmarks').children.length, 1);
    assert.equal(D.one(sidebar.el, 'frame-chats-section').hidden, true);
    assert.equal(D.one(sidebar.el, 'frame-pinned-tabs').children.length, 1);
    assert.equal(D.one(sidebar.el, 'frame-tabs').children.length, 1);
    assert.equal(D.one(sidebar.el, 'frame-closed-section').hidden, false);
    await D.one(sidebar.el, 'frame-side-mode-chats').click();
    assert.equal(D.one(sidebar.el, 'frame-chats-section').hidden, false);
    assert.equal(D.one(sidebar.el, 'frame-chats').children.length, 1);
    await D.one(sidebar.el, 'frame-side-mode-tabs').click();

    // Add bookmark from active tab
    await D.one(sidebar.el, 'frame-bookmark-add').click();
    assert.equal(stub.calls.at(-1).body.action, 'add_bookmark');

    // Open tab actions menu on unpinned tab -> Duplicate
    const menuBtns = D.byRole(sidebar.el, 'frame-tab-menu-btn');
    await menuBtns[0].click();
    await D.one(sidebar.el, 'tab-op-duplicate').click();
    assert.deepEqual(stub.calls.at(-1).body, { window_id: 1, action: 'duplicate_tab', tab_id: 11 });

    // Reopen closed tab
    await D.one(sidebar.el, 'frame-reopen-closed').click();
    assert.deepEqual(stub.calls.at(-1).body, { window_id: 1, action: 'reopen_closed_index', index: 0 });

    // Switch to Private mode: bookmarks, chats, foot hidden, private notice shown.
    sidebar.renderFrame({
      window: {
        is_private: true,
        active_tab_id: 20,
        tabs: [{ id: 20, title: '비공개 새 탭', url: 'about:blank' }],
      },
    });
    assert.equal(D.one(sidebar.el, 'frame-private-notice').hidden, false);
    assert.equal(D.one(sidebar.el, 'frame-bookmarks-section').hidden, true);
    assert.equal(D.one(sidebar.el, 'frame-chats-section').hidden, true);
    assert.equal(D.one(sidebar.el, 'frame-foot').hidden, true);
  } finally {
    stub.restore();
  }
});

test('shell-frame createFrame auto-collapses duplicate sidebar when framed=true and storage has no override', () => {
  const doc = D.makeDoc();
  const win = D.fakeWin();
  const ai = D.sampleAi({ memory: { enabled: true } });
  const frame = S.createFrame(doc, { snapshot: () => ({ ai, loaded: true }), onChange: () => () => {} }, { win, framed: true });
  assert.equal(frame.el.getAttribute('data-sidebar'), 'collapsed');
});

test('frame-shell audit fixes: ArrowLeft cursor preserved, filtered move index uses full array, empty drag regions cleared, private openPalette skips /v1/state, overlay_close_seq closes palette', async () => {
  const stub = stubApi();
  try {
    const doc = D.makeDoc();
    const win = { addEventListener() {}, setTimeout() { return 1; } };
    const topbar = F.createTopbar(doc, win, 1);

    // Measure spacer boxes collapsing to width 0 -> must still emit regions: []
    for (const elNode of D.all(topbar.el, (n) => n.attributes['data-drag'] === 'true')) {
      elNode.getBoundingClientRect = () => ({ left: 0, top: 0, width: 0, height: 40 });
    }

    topbar.render({
      window: {
        is_private: true,
        active_tab_id: 1,
        command_palette_seq: 1,
        overlay_close_seq: 0,
        tabs: [{ id: 1, url: 'https://example.com', title: 'Private', zoom_percent: 100 }],
      },
    });
    assert.ok(stub.calls.some((c) => c.path === '/v1/frame' && Array.isArray(c.body.regions) && c.body.regions.length === 0));
    assert.equal(stub.calls.some((c) => c.path === '/v1/state?since=0'), false);

    // ArrowLeft in Command Palette must NOT call preventDefault()
    const cmdInput = D.one(topbar.el, 'command-palette-input');
    let leftPrevented = false;
    await cmdInput.fire('keydown', { key: 'ArrowLeft', preventDefault() { leftPrevented = true; } });
    assert.equal(leftPrevented, false);

    // Pre-first-frame private topbar created via isPrivatePane=true still skips /v1/state on openPalette
    const earlyPrivTopbar = F.createTopbar(doc, win, 2, true);
    const callCountBeforeEarly = stub.calls.length;
    earlyPrivTopbar.openPalette();
    assert.equal(stub.calls.slice(callCountBeforeEarly).some((c) => c.path === '/v1/state?since=0'), false);

    // overlay_close_seq increments -> closes Command Palette
    topbar.render({
      window: {
        is_private: true,
        active_tab_id: 1,
        command_palette_seq: 1,
        overlay_close_seq: 1,
        tabs: [{ id: 1, url: 'https://example.com', title: 'Private', zoom_percent: 100 }],
      },
    });
    assert.equal(D.one(topbar.el, 'command-palette').hidden, true);

    // Filtered sidebar tab "Move up" must use full tabs array index (fullIdx - 1), not filtered index
    const sidebar = F.createSidebar(doc, win, 1);
    sidebar.renderFrame({
      window: {
        is_private: false,
        active_tab_id: 10,
        tabs: [
          { id: 10, title: 'Alpha', url: 'https://a.example' },
          { id: 11, title: 'Beta', url: 'https://b.example' },
          { id: 12, title: 'Target Special', url: 'https://c.example' },
        ],
      },
    });
    const searchInput = D.one(sidebar.el, 'frame-side-search');
    searchInput.value = 'Target';
    await searchInput.fire('input');
    await D.byRole(sidebar.el, 'frame-tab-menu-btn')[0].click();
    await D.one(sidebar.el, 'tab-op-up').click();
    assert.deepEqual(stub.calls.at(-1).body, { window_id: 1, action: 'move_tab', tab_id: 12, to_index: 1 });

    // Opening tab menu then pressing Escape dismisses popover and flushes pending render
    await D.byRole(sidebar.el, 'frame-tab-menu-btn')[0].click();
    assert.equal(D.byRole(sidebar.el, 'frame-tab-menu').length, 1);
    await doc.fire('keydown', { key: 'Escape' });
    assert.equal(D.byRole(sidebar.el, 'frame-tab-menu').length, 0);

    // Regression test for NEW-BLOCKER-1: private pane boot + pageshow must NOT loop setAttribute('data-theme', 'dark')
    const bootDoc = D.makeDoc();
    bootDoc.documentElement = bootDoc.createElement('html');
    let themeSetCount = 0;
    const origSetAttr = bootDoc.documentElement.setAttribute.bind(bootDoc.documentElement);
    bootDoc.documentElement.setAttribute = (k, v) => {
      if (k === 'data-theme') themeSetCount += 1;
      origSetAttr(k, v);
    };
    const rootMount = bootDoc.createElement('div');
    rootMount.attributes.id = 'frame-root';
    bootDoc.getElementById = (id) => (id === 'frame-root' ? rootMount : null);
    const darkLinkMock = { media: 'not all' };
    bootDoc.querySelector = (sel) => (sel === 'link[data-dark-palette]' ? darkLinkMock : null);
    const bootWin = {
      location: { search: '?pane=topbar&win=2&private=1' },
      listeners: {},
      addEventListener(name, fn) { (this.listeners[name] ||= []).push(fn); },
      setTimeout() { return 1; },
      setInterval() { return 1; },
      async fire(name, ev = {}) { for (const fn of this.listeners[name] || []) await fn(ev); },
    };
    const prevDoc = globalThis.document;
    const prevWin = globalThis.window;
    globalThis.document = bootDoc;
    globalThis.window = bootWin;
    try {
      F.boot();
      assert.equal(themeSetCount, 1);
      assert.equal(darkLinkMock.media, 'all');
      await bootWin.fire('pageshow');
      await bootWin.fire('storage');
      assert.equal(themeSetCount, 1, 'forcePrivateDark must not re-set data-theme when already dark');
    } finally {
      if (prevDoc === undefined) delete globalThis.document; else globalThis.document = prevDoc;
      if (prevWin === undefined) delete globalThis.window; else globalThis.window = prevWin;
    }
  } finally {
    await new Promise((r) => setTimeout(r, 0));
    stub.restore();
  }
});

test('Milestone 1 UI: permissions, JS dialogs, site perm popover, live omnibox suggestions, search engine, download controls, favicons, tab groups, pane widths', async () => {
  const stub = stubApi((method, urlPath) => {
    if (method === 'GET' && urlPath.startsWith('/v1/frame-suggest?q=')) {
      return {
        ok: true,
        status: 200,
        json: {
          ok: true,
          query: 'rust',
          engine: 'duckduckgo',
          suggestions: [
            { kind: 'Tab', title: 'Rust Docs Tab', url: 'https://doc.rust-lang.org', tab_id: 5 },
            { kind: 'Search', title: 'rust', url: 'https://duckduckgo.com/?q=rust', query: 'rust' },
          ],
        },
      };
    }
    return { ok: true, status: 200, json: { ok: true } };
  });
  try {
    assert.equal(F.safeFaviconSrc('data:image/png;base64,iVBORw0KGgo='), 'data:image/png;base64,iVBORw0KGgo=');
    assert.equal(F.safeFaviconSrc('https://example.com/favicon.ico'), '');
    assert.equal(F.safeFaviconSrc('data:image/svg+xml;base64,PHN2Zy8+'), '');
    assert.equal(F.safeFaviconSrc('javascript:alert(1)'), '');

    const htmlSrc = fs.readFileSync(path.join(EXT, 'frame-shell.html'), 'utf8');
    assert.ok(htmlSrc.includes('Content-Security-Policy'));
    assert.ok(htmlSrc.includes("img-src 'self' data:"));

    const doc = D.makeDoc();
    const win = { addEventListener() {}, setTimeout() { return 1; } };
    const topbar = F.createTopbar(doc, win, 1);

    // 1. Permission banner
    topbar.render({
      search_engine: 'duckduckgo',
      search_engines: [{ id: 'duckduckgo', name: 'DuckDuckGo' }, { id: 'naver', name: '네이버' }],
      window: {
        is_private: false,
        active_tab_id: 1,
        tabs: [{ id: 1, url: 'https://meet.example.com', title: 'Meet', zoom_percent: 100 }],
        pending_permission: {
          id: 41,
          display_origin: 'meet.example.com',
          origin: 'https://meet.example.com',
          labels: ['카메라', '마이크'],
          can_persist: true,
        },
      },
    });
    assert.equal(D.one(topbar.el, 'frame-permission-bar').hidden, false);
    await D.one(topbar.el, 'frame-perm-allow-always').click();
    assert.deepEqual(stub.calls.at(-1).body, {
      window_id: 1,
      action: 'resolve_permission',
      prompt_id: 41,
      allow: true,
      persist: true,
    });

    // 2. JS prompt dialog + Enter submit
    topbar.render({
      search_engine: 'duckduckgo',
      window: {
        is_private: false,
        active_tab_id: 1,
        tabs: [{ id: 1, url: 'https://app.example.com', title: 'App', zoom_percent: 100 }],
        pending_dialog: {
          id: 77,
          dialog_type: 'prompt',
          display_origin: 'app.example.com',
          message: '이름 입력',
          default_prompt: '기본값',
        },
      },
    });
    assert.equal(D.one(topbar.el, 'frame-dialog-bar').hidden, false);
    assert.equal(D.text(D.one(topbar.el, 'frame-dialog-origin')), 'app.example.com');
    const dlgIn = D.one(topbar.el, 'frame-dialog-input');
    assert.equal(dlgIn.value, '기본값');
    dlgIn.value = '홍길동';
    await dlgIn.fire('keydown', { key: 'Enter', preventDefault() {} });
    assert.deepEqual(stub.calls.at(-1).body, {
      window_id: 1,
      action: 'resolve_dialog',
      dialog_id: 77,
      accept: true,
      prompt_text: '홍길동',
    });

    // 3. Site permissions lock popover + Search engine switch + Download controls + Split ratio
    topbar.render({
      search_engine: 'naver',
      search_engines: [{ id: 'duckduckgo', name: 'DuckDuckGo' }, { id: 'naver', name: '네이버' }],
      window: {
        is_private: false,
        active_tab_id: 1,
        split_tab_id: 2,
        split_ratio: 50,
        tabs: [
          { id: 1, url: 'https://docs.rs', title: 'Docs', zoom_percent: 100 },
          { id: 2, url: 'https://github.com', title: 'GH', zoom_percent: 100 },
        ],
        site_permissions: {
          origin: 'https://docs.rs',
          persistable: true,
          rules: { notifications: 'ask', camera: 'allow', microphone: 'block', geolocation: 'ask', clipboard: 'ask' },
        },
        downloads: [
          { id: 9, file_name: 'setup.zip', received_bytes: 50, total_bytes: 100, state: 'paused', paused: true, can_open_folder: false },
        ],
      },
    });
    assert.equal(D.text(D.one(topbar.el, 'frame-engine-btn')), '네이버');
    await D.one(topbar.el, 'frame-security-badge').click();
    assert.equal(D.one(topbar.el, 'frame-siteperm-bar').hidden, false);
    const notifChip = D.byRole(topbar.el, 'frame-siteperm-chip').find((n) => n.getAttribute('data-perm') === 'notifications');
    await notifChip.click();
    assert.deepEqual(stub.calls.at(-1).body, {
      window_id: 1,
      action: 'set_site_permission',
      origin: 'https://docs.rs',
      permission: 'notifications',
      decision: 'allow',
    });
    await D.one(topbar.el, 'frame-siteperm-close').click();

    await D.one(topbar.el, 'frame-engine-btn').click();
    assert.equal(D.one(topbar.el, 'frame-engine-bar').hidden, false);
    const ddgBtn = D.byRole(topbar.el, 'frame-engine-choice').find((n) => n.getAttribute('data-engine') === 'duckduckgo');
    await ddgBtn.click();
    assert.deepEqual(stub.calls.at(-1).body, { window_id: 1, action: 'set_search_engine', engine_id: 'duckduckgo' });

    await D.one(topbar.el, 'frame-download-resume').click();
    assert.deepEqual(stub.calls.at(-1).body, { window_id: 1, action: 'download_control', id: 9, op: 'resume' });
    await D.one(topbar.el, 'frame-split-ratio').click();
    assert.deepEqual(stub.calls.at(-1).body, { window_id: 1, action: 'set_pane_widths', split_ratio: 65 });

    // Live omnibox suggest + Enter picks Tab suggestion; blur clears stale suggestions
    const omni = D.one(topbar.el, 'frame-omnibox');
    omni.value = 'rust';
    await omni.fire('input');
    assert.equal(D.one(topbar.el, 'frame-suggest-preview').hidden, false);
    await omni.fire('keydown', { key: 'ArrowDown', preventDefault() {} });
    await D.one(topbar.el, 'frame-omnibox').parent.fire('submit', { preventDefault() {} });
    assert.deepEqual(stub.calls.at(-1).body, { window_id: 1, action: 'activate_tab', tab_id: 5 });

    omni.focus();
    omni.value = 'rust';
    const pendingSuggest = omni.fire('input');
    await omni.fire('blur');
    await pendingSuggest;
    assert.equal(D.one(topbar.el, 'frame-suggest-preview').hidden, true);

    // Non-persistable permission deny sends persist: false (HIGH-4)
    topbar.render({
      window: {
        is_private: false,
        active_tab_id: 1,
        tabs: [{ id: 1, url: 'https://meet.example.com', title: 'Meet', zoom_percent: 100 }],
        pending_permission: {
          id: 42,
          display_origin: 'meet.example.com',
          origin: 'https://meet.example.com',
          labels: ['화면 공유'],
          can_persist: false,
        },
      },
    });
    await D.one(topbar.el, 'frame-perm-deny').click();
    assert.deepEqual(stub.calls.at(-1).body, {
      window_id: 1,
      action: 'resolve_permission',
      prompt_id: 42,
      allow: false,
      persist: false,
    });

    // 4. Sidebar: favicons (safe data:png + OTR block + fallback), collapsible tab groups, width buttons
    const sidebar = F.createSidebar(doc, win, 1);
    sidebar.renderFrame({
      window: {
        is_private: false,
        active_tab_id: 10,
        sidebar_width: 240,
        tab_groups: [{ id: 'grp-1', title: '개발', color: 'teal', collapsed: false }],
        tabs: [
          { id: 10, title: 'Rust', url: 'https://rust-lang.org', favicon_url: 'data:image/png;base64,iVBORw0KGgo=', group_id: 'grp-1' },
          { id: 11, title: 'BadIcon', url: 'https://bad.example', favicon_url: 'javascript:alert(1)', group_id: null },
        ],
      },
    });
    assert.equal(D.byRole(sidebar.el, 'frame-tab-favicon').length, 1);
    const privSidebar = F.createSidebar(doc, win, 2);
    privSidebar.renderFrame({
      window: {
        is_private: true,
        active_tab_id: 20,
        tabs: [
          { id: 20, title: 'Secret', url: 'https://secret.example', favicon_url: 'data:image/png;base64,iVBORw0KGgo=' },
        ],
      },
    });
    assert.equal(D.byRole(privSidebar.el, 'frame-tab-favicon').length, 0);
    assert.equal(D.one(sidebar.el, 'frame-tab-group').getAttribute('data-group-id'), 'grp-1');
    await D.one(sidebar.el, 'frame-group-collapse').click();
    assert.deepEqual(stub.calls.at(-1).body, { window_id: 1, action: 'update_tab_group', group_id: 'grp-1', collapsed: true });
    await D.one(sidebar.el, 'frame-sidebar-wide').click();
    assert.deepEqual(stub.calls.at(-1).body, { window_id: 1, action: 'set_pane_widths', sidebar_width: 264 });
  } finally {
    await new Promise((r) => setTimeout(r, 0));
    stub.restore();
  }
});

test('Phase 2 & 3 controls: HTTP auth bar, pinned extensions, adblock shield, DevTools, PWA mode, sleep badge, and trackpad wheel', async () => {
  const stub = stubApi();
  try {
    const doc = D.makeDoc();
    const wheelHandlers = [];
    const win = {
      addEventListener(type, fn) {
        if (type === 'wheel') wheelHandlers.push(fn);
      },
      setTimeout() {
        return 1;
      },
    };
    const topbar = F.createTopbar(doc, win, 7);

    topbar.render({
      pinned_extensions: [
        { id: 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', name: 'SampleExt', title: 'Sample Ext', shortcut: '', popup_url: 'chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/popup.html' },
      ],
      adblock: { enabled: true, blocked_total: 12 },
      window: {
        is_private: false,
        is_app_window: false,
        sidebar_collapsed: false,
        active_tab_id: 10,
        tabs: [{ id: 10, url: 'https://example.org', title: 'Ex', zoom_percent: 100 }],
        pending_auth: {
          id: 99,
          display_origin: 'intranet.example:443',
          origin: 'https://intranet.example',
          host: 'intranet.example',
          port: 443,
          realm: 'Corp SSO',
          scheme: 'basic',
        },
      },
    });

    // HTTP Auth prompt bar renders realm & submits resolve_auth while clearing inputs
    assert.equal(D.one(topbar.el, 'frame-auth-bar').hidden, false);
    assert.equal(D.text(D.one(topbar.el, 'frame-auth-realm')), 'Corp SSO');
    const uIn = D.one(topbar.el, 'frame-auth-user');
    const pIn = D.one(topbar.el, 'frame-auth-pass');
    uIn.value = 'alice';
    pIn.value = 's3cr3t';
    await D.one(topbar.el, 'frame-auth-submit').click();
    assert.deepEqual(stub.calls.at(-1).body, {
      window_id: 7,
      action: 'resolve_auth',
      auth_id: 99,
      submit: true,
      username: 'alice',
      password: 's3cr3t',
    });
    assert.equal(uIn.value, '');
    assert.equal(pIn.value, '');

    // Pinned MV3 extension button, Adblock shield badge, DevTools & profile switcher
    const extBtn = D.one(topbar.el, 'frame-ext-btn');
    await extBtn.click();
    assert.deepEqual(stub.calls.at(-1).body, {
      window_id: 7,
      action: 'open_extension_popup',
      extension_id: 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
    });
    assert.equal(D.text(D.one(topbar.el, 'frame-adblock-badge')), '차단 12');
    await D.one(topbar.el, 'frame-devtools-toggle').click();
    assert.deepEqual(stub.calls.at(-1).body, { window_id: 7, action: 'toggle_devtools' });
    await D.one(topbar.el, 'frame-profile-switcher').click();
    assert.deepEqual(stub.calls.at(-1).body, { window_id: 7, action: 'open_naru_page', page: 'profiles.html' });

    // Precision trackpad zoom & horizontal swipe navigation
    assert.equal(wheelHandlers.length, 1);
    let prevented = false;
    wheelHandlers[0]({ ctrlKey: true, deltaY: -120, deltaX: 0, preventDefault() { prevented = true; } });
    await new Promise((r) => setTimeout(r, 0));
    assert.equal(prevented, true);
    assert.deepEqual(stub.calls.at(-1).body, { window_id: 7, action: 'zoom_in' });

    wheelHandlers[0]({ ctrlKey: false, deltaX: -80, deltaY: 2 });
    await new Promise((r) => setTimeout(r, 0));
    assert.deepEqual(stub.calls.at(-1).body, { window_id: 7, action: 'back' });

    // PWA standalone window hides chrome controls
    topbar.render({
      window: {
        is_private: false,
        is_app_window: true,
        sidebar_collapsed: true,
        active_tab_id: 10,
        tabs: [{ id: 10, url: 'https://app.example', title: 'App', zoom_percent: 100 }],
      },
    });
    assert.equal(topbar.el.getAttribute('data-app-window'), '1');
    assert.equal(D.one(topbar.el, 'frame-vault-status').hidden, true);
    assert.equal(D.one(topbar.el, 'frame-ask-naru').hidden, true);
    assert.equal(D.one(topbar.el, 'frame-profile-switcher').hidden, true);

    // Sidebar: sleeping badge + detach / merge / sleep menu actions
    const sidebar = F.createSidebar(doc, win, 7);
    sidebar.renderFrame({
      window: {
        is_private: false,
        active_tab_id: 10,
        tabs: [
          { id: 10, title: 'Active', url: 'https://a.example' },
          { id: 11, title: 'Idle', url: 'https://b.example', sleeping: true },
        ],
      },
    });
    assert.equal(D.byRole(sidebar.el, 'frame-tab-sleeping').length, 1);
    const menuBtns = D.byRole(sidebar.el, 'frame-tab-menu-btn');
    await menuBtns[1].click();
    await D.one(sidebar.el, 'tab-op-detach').click();
    assert.deepEqual(stub.calls.at(-1).body, { window_id: 7, action: 'detach_tab', tab_id: 11 });
    await menuBtns[1].click();
    await D.one(sidebar.el, 'tab-op-wake').click();
    assert.deepEqual(stub.calls.at(-1).body, { window_id: 7, action: 'wake_tab', tab_id: 11 });
  } finally {
    await new Promise((r) => setTimeout(r, 0));
    stub.restore();
  }
});

test('Phase 7 P7-2: !bang preview badge uses snap.bangEngines with custom override and hides on double-bang/blur', async () => {
  const stub = stubApi();
  try {
    const doc = D.makeDoc();
    const win = { addEventListener() {}, setTimeout() { return 1; } };
    const topbar = F.createTopbar(doc, win, 9);
    topbar.render({
      bangEngines: [
        { keyword: 'g', name: 'My Custom G', custom: true, is_alias: false },
        { keyword: 'yt', name: 'YouTube', custom: false, is_alias: false },
      ],
      window: {
        is_private: false,
        active_tab_id: 1,
        tabs: [{ id: 1, url: 'https://example.org', title: 'Ex', zoom_percent: 100 }],
      },
    });
    const omni = D.one(topbar.el, 'frame-omnibox');
    const badge = D.one(topbar.el, 'frame-bang-badge');
    assert.equal(badge.hidden, true);

    omni.focus();
    omni.value = '!g rust cargo';
    await omni.fire('input');
    assert.equal(badge.hidden, false);
    assert.equal(badge.textContent, 'My Custom G 검색');

    omni.value = '!!g escaped';
    await omni.fire('input');
    assert.equal(badge.hidden, true);

    omni.value = '!yt music';
    await omni.fire('input');
    assert.equal(badge.textContent, 'YouTube 검색');

    await omni.fire('blur');
    assert.equal(badge.hidden, true);
  } finally {
    await new Promise((r) => setTimeout(r, 0));
    stub.restore();
  }
});

test('Phase 7 P7-3: reader mode toggle & workspace sessions sidebar controls', async () => {
  const savedSessions = [
    { id: 'ws_1', name: '업무 세트', created_at_unix: 100, updated_at_unix: 100, tab_count: 3, group_count: 1 },
  ];
  const stub = stubApi((method, urlPath, body) => {
    if (method === 'GET' && urlPath === '/v1/workspace-sessions') {
      return { ok: true, status: 200, json: { ok: true, sessions: savedSessions } };
    }
    if (method === 'POST' && urlPath === '/v1/workspace-sessions') {
      if (body.action === 'save_current') {
        return {
          ok: true,
          status: 200,
          json: {
            ok: true,
            sessions: [
              ...savedSessions,
              { id: 'ws_2', name: body.name, created_at_unix: 200, updated_at_unix: 200, tab_count: 2, group_count: 0 },
            ],
          },
        };
      }
      if (body.action === 'delete') {
        return { ok: true, status: 200, json: { ok: true, sessions: [] } };
      }
      return { ok: true, status: 200, json: { ok: true, mode: body.mode, restoredTabs: 3 } };
    }
    return { ok: true, status: 200, json: { ok: true } };
  });
  try {
    const doc = D.makeDoc();
    const win = { addEventListener() {}, setTimeout() { return 1; } };

    // Topbar reader mode toggle tracks eligibility & active state
    const topbar = F.createTopbar(doc, win, 3);
    const readerBtn = D.one(topbar.el, 'frame-reader-toggle');
    assert.equal(readerBtn.disabled, true);
    assert.equal(readerBtn.getAttribute('aria-pressed'), 'false');

    topbar.render({
      window: {
        is_private: false,
        is_app_window: false,
        active_tab_id: 1,
        readerActive: false,
        readerEligible: true,
        tabs: [{ id: 1, url: 'https://news.example/article', title: 'Article', zoom_percent: 100 }],
      },
    });
    assert.equal(readerBtn.disabled, false);
    assert.equal(readerBtn.getAttribute('aria-pressed'), 'false');
    await readerBtn.click();
    assert.deepEqual(stub.calls.at(-1), { method: 'POST', path: '/v1/reader-mode', body: { action: 'enter' } });

    topbar.render({
      window: {
        is_private: false,
        is_app_window: false,
        active_tab_id: 1,
        readerActive: true,
        readerEligible: true,
        tabs: [{ id: 1, url: 'https://news.example/article', title: 'Article', zoom_percent: 100 }],
      },
    });
    assert.equal(readerBtn.getAttribute('aria-pressed'), 'true');
    await readerBtn.click();
    assert.deepEqual(stub.calls.at(-1), { method: 'POST', path: '/v1/reader-mode', body: { action: 'exit' } });

    // Sidebar workspace sessions: load list, save, restore (replace/append), delete, and hide in private window
    const sidebar = F.createSidebar(doc, win, 3);
    sidebar.renderFrame({
      window: {
        is_private: false,
        is_app_window: false,
        active_tab_id: 1,
        tabs: [{ id: 1, url: 'https://news.example/article', title: 'Article' }],
      },
    });
    const wsSection = D.one(sidebar.el, 'frame-workspaces-section');
    assert.equal(wsSection.hidden, false);

    await D.one(sidebar.el, 'frame-workspaces-toggle').click();
    await new Promise((r) => setTimeout(r, 0));
    assert.equal(D.one(sidebar.el, 'frame-workspaces-list').children.length, 1);

    const nameIn = D.one(sidebar.el, 'frame-workspace-name');
    nameIn.value = '새 세션';
    await D.one(sidebar.el, 'frame-workspace-save').click();
    assert.deepEqual(stub.calls.at(-1), {
      method: 'POST',
      path: '/v1/workspace-sessions',
      body: { action: 'save_current', name: '새 세션' },
    });
    assert.equal(D.one(sidebar.el, 'frame-workspaces-list').children.length, 2);

    await D.byRole(sidebar.el, 'frame-workspace-append')[0].click();
    assert.deepEqual(stub.calls.at(-1), {
      method: 'POST',
      path: '/v1/workspace-sessions',
      body: { action: 'restore', id: 'ws_1', mode: 'append' },
    });

    await D.byRole(sidebar.el, 'frame-workspace-delete')[0].click();
    assert.equal(D.one(sidebar.el, 'frame-workspace-confirm').hidden, false);
    assert.equal(doc.activeElement, D.one(sidebar.el, 'frame-workspace-confirm-cancel'));
    await D.one(sidebar.el, 'frame-workspace-confirm-ok').click();
    assert.deepEqual(stub.calls.at(-1), {
      method: 'POST',
      path: '/v1/workspace-sessions',
      body: { action: 'delete', id: 'ws_1' },
    });

    // Private window hides workspace sessions section
    sidebar.renderFrame({
      window: {
        is_private: true,
        active_tab_id: 2,
        tabs: [{ id: 2, url: 'about:blank', title: '비공개 새 탭' }],
      },
    });
    assert.equal(wsSection.hidden, true);
  } finally {
    await new Promise((r) => setTimeout(r, 0));
    stub.restore();
  }
});

test('P0 IME composing guard prevents premature execution and focuses inline prompt/auth after unhide', async () => {
  const stub = stubApi();
  try {
    const doc = D.makeDoc();
    const win = { addEventListener() {}, setTimeout() { return 1; } };
    const topbar = F.createTopbar(doc, win, 1);

    topbar.render({
      window: {
        active_tab_id: 1,
        command_palette_seq: 1,
        tabs: [{ id: 1, url: 'https://example.com', title: 'Example', zoom_percent: 100 }],
      },
    });
    const palette = D.one(topbar.el, 'command-palette');
    const cmdInput = D.one(topbar.el, 'command-palette-input');
    assert.equal(palette.hidden, false);

    // 1. IME composing Enter (isComposing / keyCode=229) must NOT execute or close palette
    const callsBefore = stub.calls.length;
    await cmdInput.fire('compositionstart', {});
    await cmdInput.fire('keydown', { key: 'Enter', isComposing: true, keyCode: 229, preventDefault() {} });
    assert.equal(palette.hidden, false);
    assert.equal(stub.calls.length, callsBefore);

    // 2. Subsequent intentional Enter after compositionend executes once
    await cmdInput.fire('compositionend', {});
    await cmdInput.fire('keydown', { key: 'Enter', isComposing: false, keyCode: 13, preventDefault() {} });
    await new Promise((r) => setTimeout(r, 0));
    assert.equal(palette.hidden, true);
    assert.ok(stub.calls.length > callsBefore);

    // 3. Inline prompt focuses ONLY after dialogBar becomes visible
    const dialogBar = D.one(topbar.el, 'frame-dialog-bar');
    const promptIn = D.one(topbar.el, 'frame-dialog-input');
    let hiddenAtFocus = null;
    const origPromptFocus = promptIn.focus.bind(promptIn);
    promptIn.focus = () => {
      hiddenAtFocus = dialogBar.hidden;
      return origPromptFocus();
    };
    topbar.render({
      window: {
        active_tab_id: 1,
        tabs: [{ id: 1, url: 'https://example.com', title: 'Example', zoom_percent: 100 }],
        pending_dialog: { id: 42, dialog_type: 'prompt', message: '입력', origin: 'https://example.com' },
      },
    });
    assert.equal(dialogBar.hidden, false);
    assert.equal(hiddenAtFocus, false);

    // IME composing Enter inside prompt must not resolve_dialog
    const callsPreDlg = stub.calls.length;
    await promptIn.fire('keydown', { key: 'Enter', isComposing: true, keyCode: 229, preventDefault() {} });
    assert.equal(stub.calls.length, callsPreDlg);

    // 4. Inline HTTP auth focuses authUserInput after authBar becomes visible
    const authBar = D.one(topbar.el, 'frame-auth-bar');
    const authUser = D.one(topbar.el, 'frame-auth-user');
    let authHiddenAtFocus = null;
    const origAuthFocus = authUser.focus.bind(authUser);
    authUser.focus = () => {
      authHiddenAtFocus = authBar.hidden;
      return origAuthFocus();
    };
    topbar.render({
      window: {
        active_tab_id: 1,
        tabs: [{ id: 1, url: 'https://example.com', title: 'Example', zoom_percent: 100 }],
        pending_auth: { id: 99, host: 'auth.example', realm: 'Protected' },
      },
    });
    assert.equal(authBar.hidden, false);
    assert.equal(authHiddenAtFocus, false);
  } finally {
    await new Promise((r) => setTimeout(r, 0));
    stub.restore();
  }
});

test('P2 frame sidebar: workspace replace cancel-first confirmation, IME save guard, aria-current, and tab close focus restore', async () => {
  const savedSessions = [
    { id: 'ws_9', name: '설계 세트', created_at_unix: 100, updated_at_unix: 100, tab_count: 4, group_count: 2 },
  ];
  const stub = stubApi((method, urlPath, body) => {
    if (method === 'GET' && urlPath === '/v1/workspace-sessions') {
      return { ok: true, status: 200, json: { ok: true, sessions: savedSessions } };
    }
    if (method === 'POST' && urlPath === '/v1/workspace-sessions') {
      return { ok: true, status: 200, json: { ok: true, mode: body.mode, sessions: savedSessions } };
    }
    return { ok: true, status: 200, json: { ok: true } };
  });
  try {
    const doc = D.makeDoc();
    const win = { addEventListener() {}, setTimeout() { return 1; } };
    const sidebar = F.createSidebar(doc, win, 5);
    sidebar.renderFrame({
      window: {
        is_private: false,
        is_app_window: false,
        active_tab_id: 20,
        tabs: [
          { id: 10, title: '첫째', url: 'https://one.example' },
          { id: 20, title: '둘째', url: 'https://two.example' },
          { id: 30, title: '셋째', url: 'https://three.example' },
        ],
      },
    });

    // Current tab carries aria-current="true"
    const tabBtns = D.all(D.one(sidebar.el, 'frame-tabs'), (n) => n.tagName === 'BUTTON' && String(n.className).includes('frame-item-btn'));
    assert.equal(tabBtns[1].getAttribute('aria-current'), 'true');
    assert.equal(tabBtns[0].getAttribute('aria-current'), null);

    // Workspace replace requires explicit 2-step confirmation with cancel focused first
    await D.one(sidebar.el, 'frame-workspaces-toggle').click();
    await new Promise((r) => setTimeout(r, 0));
    const callsBeforeReplace = stub.calls.length;
    const replaceBtn = D.byRole(sidebar.el, 'frame-workspace-replace')[0];
    await replaceBtn.click();
    assert.equal(stub.calls.length, callsBeforeReplace, 'replace must wait for confirmation');
    assert.equal(D.one(sidebar.el, 'frame-workspace-confirm').hidden, false);
    assert.match(D.text(D.one(sidebar.el, 'frame-workspace-confirm-meta')), /4개 탭 · 2개 그룹/);
    assert.equal(doc.activeElement, D.one(sidebar.el, 'frame-workspace-confirm-cancel'));

    await D.one(sidebar.el, 'frame-workspace-confirm-cancel').click();
    assert.equal(stub.calls.length, callsBeforeReplace);
    assert.equal(D.one(sidebar.el, 'frame-workspace-confirm').hidden, true);
    assert.equal(doc.activeElement, replaceBtn);

    await replaceBtn.click();
    await D.one(sidebar.el, 'frame-workspace-confirm-ok').click();
    assert.deepEqual(stub.calls.at(-1).body, { action: 'restore', id: 'ws_9', mode: 'replace' });

    // Closing middle tab restores focus to the next remaining tab row
    const closeBtns = D.byRole(sidebar.el, 'frame-tab-close');
    await closeBtns[1].click();
    sidebar.renderFrame({
      window: {
        is_private: false,
        is_app_window: false,
        active_tab_id: 30,
        tabs: [
          { id: 10, title: '첫째', url: 'https://one.example' },
          { id: 30, title: '셋째', url: 'https://three.example' },
        ],
      },
    });
    const remainingBtns = D.all(D.one(sidebar.el, 'frame-tabs'), (n) => n.tagName === 'BUTTON' && String(n.className).includes('frame-item-btn'));
    assert.equal(doc.activeElement, remainingBtns[1]);
  } finally {
    await new Promise((r) => setTimeout(r, 0));
    stub.restore();
  }
});

test('P3 topbar: security badge state, alertdialog links, palette focus recovery, omnibox preview selection, find live dedup & IME', async () => {
  const stub = stubApi();
  try {
    const doc = D.makeDoc();
    const win = { addEventListener() {}, setTimeout() { return 1; } };
    const topbar = F.createTopbar(doc, win, 4);

    // 1. Security badge accessible name reflects connection state (HTTPS / HTTP / Naru)
    topbar.render({
      window: {
        active_tab_id: 1,
        tabs: [{ id: 1, url: 'https://bank.example', title: 'Bank', zoom_percent: 100 }],
      },
    });
    assert.match(D.one(topbar.el, 'frame-security-badge').getAttribute('aria-label'), /HTTPS/);

    topbar.render({
      window: {
        active_tab_id: 1,
        tabs: [{ id: 1, url: 'http://plain.example', title: 'HTTP', zoom_percent: 100 }],
      },
    });
    assert.match(D.one(topbar.el, 'frame-security-badge').getAttribute('aria-label'), /HTTP/);

    // 2. Permission alertdialog links description and defaults focus to deny button
    topbar.render({
      window: {
        active_tab_id: 1,
        tabs: [{ id: 1, url: 'https://cam.example', title: 'Cam', zoom_percent: 100 }],
        pending_permission: { id: 55, display_origin: 'cam.example', labels: ['카메라'], can_persist: true },
      },
    });
    const permBar = D.one(topbar.el, 'frame-permission-bar');
    assert.equal(permBar.getAttribute('aria-describedby'), 'frame-perm-desc');
    assert.equal(D.one(topbar.el, 'frame-perm-text').getAttribute('tabindex'), '0');
    assert.equal(doc.activeElement, D.one(topbar.el, 'frame-perm-deny'));

    // 3. Command palette Escape focus restoration: trigger button vs host shortcut (focus_content) vs item run
    topbar.render({
      window: {
        active_tab_id: 1,
        tabs: [{ id: 1, url: 'https://cam.example', title: 'Cam', zoom_percent: 100 }],
      },
    });
    const triggerBtn = D.one(topbar.el, 'frame-cmd-trigger');
    await triggerBtn.click();
    assert.equal(doc.activeElement, D.one(topbar.el, 'command-palette-input'));
    assert.equal(D.one(topbar.el, 'command-palette-input').getAttribute('aria-describedby'), 'frame-cmd-preview frame-cmd-counter');
    await D.one(topbar.el, 'command-palette-input').fire('keydown', { key: 'Escape', preventDefault() {} });
    assert.equal(doc.activeElement, triggerBtn);

    topbar.render({
      window: {
        active_tab_id: 1,
        command_palette_seq: 1,
        tabs: [{ id: 1, url: 'https://cam.example', title: 'Cam', zoom_percent: 100 }],
      },
    });
    await D.one(topbar.el, 'command-palette-close').click();
    assert.deepEqual(stub.calls.at(-1).body, { window_id: 4, action: 'focus_content' });

    // 4. Find bar IME composition hold & deduplicated aria-live announcements
    topbar.render({
      window: {
        active_tab_id: 1,
        tabs: [{ id: 1, url: 'https://cam.example', title: 'Cam', zoom_percent: 100 }],
        find: { open: true, query: '나루', active_ordinal: 2, count: 5, focus_seq: 1 },
      },
    });
    assert.equal(D.one(topbar.el, 'find-live').textContent, '5개 중 2번째 일치');
    const findIn = D.one(topbar.el, 'find-input');
    const findCallsBefore = stub.calls.length;
    await findIn.fire('compositionstart');
    findIn.value = '나루 브';
    await findIn.fire('input');
    assert.equal(stub.calls.length, findCallsBefore, 'IME composing input must not dispatch partial find');
    await findIn.fire('compositionend');
    assert.deepEqual(stub.calls.at(-1).body, {
      window_id: 4, action: 'find', query: '나루 브', forward: true, match_case: false, find_next: false,
    });
  } finally {
    await new Promise((r) => setTimeout(r, 0));
    stub.restore();
  }
});

test('v1.6.1 sidebar inline rename for workspace sessions & tab groups + expanded command palette', async () => {
  let currentSessions = [
    { id: 'ws_alpha', name: '업무 세트', created_at_unix: 100, updated_at_unix: 100, tab_count: 2, group_count: 1 },
  ];
  const stub = stubApi((method, urlPath, body) => {
    if (method === 'GET' && urlPath === '/v1/workspace-sessions') {
      return { ok: true, status: 200, json: { ok: true, sessions: currentSessions } };
    }
    if (method === 'POST' && urlPath === '/v1/workspace-sessions') {
      if (body.action === 'rename') {
        currentSessions = currentSessions.map((s) => (s.id === body.id ? { ...s, name: body.name } : s));
        return { ok: true, status: 200, json: { ok: true, sessions: currentSessions } };
      }
      return { ok: true, status: 200, json: { ok: true, sessions: currentSessions } };
    }
    return { ok: true, status: 200, json: { ok: true } };
  });
  try {
    const doc = D.makeDoc();
    const win = { addEventListener() {}, setTimeout() { return 1; } };
    const sidebar = F.createSidebar(doc, win, 9);
    const framePayload = {
      window: {
        is_private: false,
        is_app_window: false,
        active_tab_id: 1,
        tab_groups: [{ id: 'grp-alpha', title: '기존 그룹', color: 'blue', collapsed: false }],
        tabs: [
          { id: 1, title: 'Docs', url: 'https://docs.example', group_id: 'grp-alpha' },
          { id: 2, title: 'News', url: 'https://news.example' },
        ],
      },
    };
    sidebar.renderFrame(framePayload);

    // 1. Workspace session inline rename: IME guard + Escape cancel + Enter submit + focus restore
    await D.one(sidebar.el, 'frame-workspaces-toggle').click();
    await new Promise((r) => setTimeout(r, 0));
    await D.byRole(sidebar.el, 'frame-workspace-rename')[0].click();
    const wsRenameInput = D.one(sidebar.el, 'frame-workspace-rename-input');
    assert.equal(doc.activeElement, wsRenameInput);
    assert.equal(wsRenameInput.value, '업무 세트');

    await wsRenameInput.fire('keydown', { key: 'Escape', preventDefault() {}, stopPropagation() {} });
    assert.equal(D.byRole(sidebar.el, 'frame-workspace-rename-input').length, 0);
    assert.equal(doc.activeElement, D.byRole(sidebar.el, 'frame-workspace-rename')[0]);

    await D.byRole(sidebar.el, 'frame-workspace-rename')[0].click();
    const wsRenameInput2 = D.one(sidebar.el, 'frame-workspace-rename-input');
    wsRenameInput2.value = '개편 업무';
    const callsBeforeWsRename = stub.calls.length;
    await wsRenameInput2.fire('compositionstart', {});
    await wsRenameInput2.fire('keydown', { key: 'Enter', isComposing: true, keyCode: 229, preventDefault() {} });
    assert.equal(stub.calls.length, callsBeforeWsRename, 'IME composing Enter must not submit rename');
    await wsRenameInput2.fire('compositionend', {});
    await wsRenameInput2.fire('keydown', { key: 'Enter', isComposing: false, keyCode: 13, preventDefault() {} });
    await new Promise((r) => setTimeout(r, 0));
    assert.deepEqual(stub.calls.at(-1), {
      method: 'POST',
      path: '/v1/workspace-sessions',
      body: { action: 'rename', id: 'ws_alpha', name: '개편 업무' },
    });
    assert.match(D.text(D.one(sidebar.el, 'frame-workspace-status')), /개편 업무/);
    assert.equal(doc.activeElement, D.byRole(sidebar.el, 'frame-workspace-rename')[0]);

    // 2. Tab group inline rename: survives background poll renderFrame, ignores IME Enter, commits update_tab_group
    await D.one(sidebar.el, 'frame-group-rename').click();
    const grpIn = D.one(sidebar.el, 'frame-group-rename-input');
    assert.equal(doc.activeElement, grpIn);
    grpIn.value = '리팩토링';
    sidebar.renderFrame(framePayload);
    assert.equal(D.one(sidebar.el, 'frame-group-rename-input').value, '리팩토링');

    const callsBeforeGrp = stub.calls.length;
    await grpIn.fire('compositionstart', {});
    await grpIn.fire('keydown', { key: 'Enter', isComposing: true, keyCode: 229, preventDefault() {} });
    assert.equal(stub.calls.length, callsBeforeGrp);
    await grpIn.fire('compositionend', {});
    await grpIn.fire('keydown', { key: 'Enter', isComposing: false, keyCode: 13, preventDefault() {} });
    assert.deepEqual(stub.calls.at(-1).body, {
      window_id: 9,
      action: 'update_tab_group',
      group_id: 'grp-alpha',
      title: '리팩토링',
    });

    // 3. Expanded Command Palette: reader toggle API, extended screens, private hiding
    const readerItems = F.buildCommandPaletteItems(
      { window: { is_private: false, is_app_window: false, active_tab_id: 1, readerEligible: true, readerActive: false, tabs: [{ id: 1, url: 'https://docs.example', title: 'Docs', muted: false, pinned: false }] } },
      null,
      '리더'
    );
    assert.equal(readerItems[0].apiPath, '/v1/reader-mode');
    assert.deepEqual(readerItems[0].apiPayload, { action: 'enter' });

    const extScreenItems = F.buildCommandPaletteItems(
      { window: { is_private: false, is_app_window: false, active_tab_id: 1, tabs: [] } },
      null,
      '확장 프로그램'
    );
    assert.equal(extScreenItems[0].payload.page, 'settings.html#devices-extensions');

    const privSideItems = F.buildCommandPaletteItems(
      { window: { is_private: true, active_tab_id: 1, tabs: [] } },
      null,
      '사이드 패널'
    );
    assert.equal(privSideItems.length, 0);

    const topbar = F.createTopbar(doc, win, 9);
    topbar.render({
      window: {
        is_private: false,
        is_app_window: false,
        active_tab_id: 1,
        readerEligible: true,
        readerActive: false,
        tabs: [{ id: 1, url: 'https://docs.example', title: 'Docs', zoom_percent: 100 }],
      },
    });
    await D.one(topbar.el, 'frame-cmd-trigger').click();
    const cmdIn = D.one(topbar.el, 'command-palette-input');
    cmdIn.value = '리더 모드 켜기';
    await cmdIn.fire('input');
    await cmdIn.fire('keydown', { key: 'Enter', preventDefault() {} });
    await new Promise((r) => setTimeout(r, 0));
    assert.ok(stub.calls.some((c) => c.path === '/v1/reader-mode' && c.body.action === 'enter'));
  } finally {
    await new Promise((r) => setTimeout(r, 0));
    stub.restore();
  }
});

test('Audit M-02/M-04/M-05: group rename error/focus, stale workspace list, palette privacy/app gating, and queued banner focus', async () => {
  // M-04: Before snapshot, private pane, and app window on chrome:// hide sensitive screens/commands
  const noWinItems = F.buildCommandPaletteItems(null, null, 'Vault');
  assert.equal(noWinItems.length, 0);
  const privPaneItems = F.buildCommandPaletteItems(
    { window: { active_tab_id: 1, tabs: [{ id: 1, url: 'https://example.com' }] } },
    { ai: { workspace: { conversations: [{ id: 'c1', title: 'Vault 비밀', archived: false }] } } },
    'Vault',
    { isPrivatePane: true }
  );
  assert.equal(privPaneItems.length, 0);
  const appWinItems = F.buildCommandPaletteItems(
    { window: { is_private: false, is_app_window: true, active_tab_id: 1, readerEligible: true, tabs: [{ id: 1, url: 'chrome://settings' }] } },
    null,
    ''
  );
  assert.equal(appWinItems.some((i) => i.group === '나루 화면' || i.id === 'cmd-split' || i.id === 'cmd-reader' || i.id === 'cmd-devtools'), false);

  // M-05: Overlapping banners keep dialog focus trigger until dialog becomes visible + palette live announcement
  const stub = stubApi(async (method, path, body) => {
    if (path === '/v1/frame' && body?.action === 'zoom_in') {
      return { ok: false, status: 500, json: { ok: false, error: '확대 실패' } };
    }
    return { ok: true, status: 200, json: { ok: true } };
  });
  try {
    const doc = D.makeDoc();
    const topbar = F.createTopbar(doc, { addEventListener() {}, setTimeout() { return 1; } }, 7);
    topbar.render({
      window: {
        is_private: false,
        is_app_window: false,
        active_tab_id: 1,
        tabs: [{ id: 1, url: 'https://example.com', title: 'Ex', zoom_percent: 100 }],
        pending_permission: { id: 'p1', origin: 'https://a.example', labels: ['알림'], can_persist: false },
        pending_dialog: { id: 'd1', origin: 'https://a.example', dialog_type: 'confirm', message: '확인?' },
      },
    });
    assert.equal(doc.activeElement, D.one(topbar.el, 'frame-perm-deny'));
    topbar.render({
      window: {
        is_private: false,
        is_app_window: false,
        active_tab_id: 1,
        tabs: [{ id: 1, url: 'https://example.com', title: 'Ex', zoom_percent: 100 }],
        pending_permission: null,
        pending_dialog: { id: 'd1', origin: 'https://a.example', dialog_type: 'confirm', message: '확인?' },
      },
    });
    assert.equal(doc.activeElement, D.one(topbar.el, 'frame-dialog-cancel'));

    await D.one(topbar.el, 'frame-cmd-trigger').click();
    const cmdIn = D.one(topbar.el, 'command-palette-input');
    const cmdLive = D.one(topbar.el, 'command-palette-live');
    assert.match(cmdLive.textContent, /^1\//);
    cmdIn.value = '화면 확대';
    await cmdIn.fire('input');
    assert.match(cmdLive.textContent, /화면 확대/);
    await cmdIn.fire('keydown', { key: 'Enter', preventDefault() {} });
    await new Promise((r) => setTimeout(r, 0));
    assert.match(cmdLive.textContent, /확대 실패/);
  } finally {
    stub.restore();
  }

  // M-02: Group rename server failure retains draft & shows alert; subsequent success & Escape restore focus; stale workspace list ignored
  let resolveSlowList;
  let allowGroupSave = false;
  const stub2 = stubApi(async (method, path, body) => {
    if (path === '/v1/workspace-sessions' && method === 'GET') {
      return new Promise((r) => { resolveSlowList = r; });
    }
    if (path === '/v1/frame' && body?.action === 'update_tab_group') {
      if (!allowGroupSave) return { ok: false, status: 400, json: { ok: false, error: '그룹 이름 오류' } };
      return { ok: true, status: 200, json: { ok: true, window: { active_tab_id: 1, tabs: [{ id: 1, url: 'https://a.test', title: 'A', group_id: 'grp1' }], tab_groups: [{ id: 'grp1', title: body.title, color: 'blue', collapsed: false }] } } };
    }
    return { ok: true, status: 200, json: { ok: true } };
  });
  try {
    const doc = D.makeDoc();
    const sidebar = F.createSidebar(doc, { addEventListener() {} }, 9);
    sidebar.renderFrame({
      window: {
        active_tab_id: 1,
        tabs: [{ id: 1, url: 'https://a.test', title: 'A', group_id: 'grp1' }],
        tab_groups: [{ id: 'grp1', title: '기존그룹', color: 'blue', collapsed: false }],
      },
    });
    // Start workspace list load, close panel before response arrives -> stale response must stay ignored
    await D.one(sidebar.el, 'frame-workspaces-toggle').click();
    await D.one(sidebar.el, 'frame-workspaces-toggle').click();
    resolveSlowList({ ok: true, status: 200, json: { ok: true, sessions: [{ id: 'ws_stale', name: '늦은세션', tab_count: 1 }] } });
    await new Promise((r) => setTimeout(r, 0));
    assert.equal(D.byRole(sidebar.el, 'frame-workspace-rename').length, 0);

    await D.one(sidebar.el, 'frame-group-rename').click();
    const gIn = D.one(sidebar.el, 'frame-group-rename-input');
    gIn.value = '새그룹명';
    await gIn.fire('keydown', { key: 'Enter', isComposing: false, keyCode: 13, preventDefault() {} });
    await new Promise((r) => setTimeout(r, 0));
    assert.equal(D.one(sidebar.el, 'frame-group-rename-input').value, '새그룹명');
    assert.match(D.one(sidebar.el, 'frame-group-rename-error').textContent, /그룹 이름 오류/);

    allowGroupSave = true;
    await D.one(sidebar.el, 'frame-group-rename-save').click();
    await new Promise((r) => setTimeout(r, 0));
    assert.equal(D.byRole(sidebar.el, 'frame-group-rename-input').length, 0);
    assert.equal(doc.activeElement, D.one(sidebar.el, 'frame-group-rename'));
  } finally {
    stub2.restore();
  }
});

test('Phase C chrome ergonomics: 고정 바로가기 label, bookmark star/popover/bar (Ctrl+Shift+B), download flyout, media hub, pinned ext badge, and Long-Poll since= cleanup', async () => {
  const posted = [];
  const requestedUrls = [];
  let revSeq = 0;
  let scheduledNextPoll = null;
  const stub = stubApi(async (method, urlPath, body) => {
    requestedUrls.push(`${method} ${urlPath}`);
    if (method === 'POST' && urlPath === '/v1/frame') {
      posted.push(body);
      return { ok: true, status: 200, json: { ok: true } };
    }
    if (method === 'GET' && urlPath.startsWith('/v1/frame')) {
      revSeq += 1;
      return {
        ok: true,
        status: 200,
        json: {
          ok: true,
          revision: revSeq === 1 ? 7 : 8,
          window: {
            window_id: 1,
            is_private: false,
            is_app_window: false,
            bookmarks_bar_visible: false,
            active_tab_id: 1,
            tabs: [{ id: 1, url: 'https://naru.test', title: 'Naru', audible: true, muted: false }],
            bookmarks: [{ id: 'bm-1', label: 'Naru', url: 'https://naru.test' }],
            downloads: [{ id: 5, file_name: 'report.pdf', received_bytes: 50, total_bytes: 100, state: 'in_progress', paused: false }],
          },
          pinned_extensions: [{ id: 'ext-1', name: 'Ext', title: 'Ext' }],
          adblock: { enabled: true, blocked_total: 3 },
        },
      };
    }
    return { ok: true, status: 200, json: { ok: true } };
  });

  try {
    const doc = D.makeDoc();
    doc.documentElement = doc.createElement('html');
    const docListeners = {};
    doc.addEventListener = (name, fn) => { (docListeners[name] ||= []).push(fn); };
    const win = { addEventListener() {}, setTimeout: () => 1 };
    const sidebar = F.createSidebar(doc, win, 1);
    assert.ok(D.text(D.one(sidebar.el, 'frame-bookmarks-section')).includes('북마크'));

    const topbar = F.createTopbar(doc, win, 1, false);
    const framePayload = {
      revision: 7,
      search_engine: 'duckduckgo',
      search_engines: [{ id: 'duckduckgo', name: 'DuckDuckGo' }],
      pinned_extensions: [{ id: 'ext-1', name: 'Ext', title: 'Ext' }],
      adblock: { enabled: true, blocked_total: 3 },
      window: {
        window_id: 1,
        is_private: false,
        is_app_window: false,
        bookmarks_bar_visible: true,
        active_tab_id: 1,
        tabs: [{ id: 1, url: 'https://docs.example.org/guide', title: 'Guide', audible: true, muted: false }],
        bookmarks: [{ id: 'bm-2', label: 'Docs', url: 'https://example.org' }],
        downloads: [{ id: 9, file_name: 'notes.pdf', received_bytes: 100, total_bytes: 100, state: 'complete', can_open_folder: true }],
      },
    };
    topbar.render(framePayload);

    assert.equal(D.one(topbar.el, 'frame-bookmark-bar').hidden, false);
    assert.match(D.text(D.one(topbar.el, 'frame-ext-badge')), /확장 1/);
    assert.equal(D.one(topbar.el, 'frame-download-flyout-btn').hidden, false);
    assert.equal(D.one(topbar.el, 'frame-media-hub-btn').hidden, false);

    // Bookmark star opens popover & IME Enter is ignored, regular Enter submits add_bookmark
    await D.one(topbar.el, 'frame-bookmark-star').click();
    assert.equal(D.one(topbar.el, 'frame-bookmark-popover').hidden, false);
    const titleIn = D.one(topbar.el, 'frame-bookmark-popover-title');
    titleIn.value = 'My Guide';
    await titleIn.fire('keydown', { key: 'Enter', isComposing: true, keyCode: 229, preventDefault() {} });
    assert.equal(posted.some((p) => p.action === 'add_bookmark'), false);
    await titleIn.fire('keydown', { key: 'Enter', isComposing: false, keyCode: 13, preventDefault() {} });
    assert.ok(posted.some((p) => p.action === 'add_bookmark' && p.label === 'My Guide'));

    // Media hub toggles mute_tab
    await D.one(topbar.el, 'frame-media-hub-btn').click();
    assert.equal(D.one(topbar.el, 'frame-media-hub').hidden, false);
    await D.one(topbar.el, 'frame-media-mute-btn').click();
    assert.ok(posted.some((p) => p.action === 'mute_tab' && p.tab_id === 1 && p.muted === true));

    // Ctrl+Shift+B toggles bookmarks bar & command palette includes cmd-bookmarks-bar
    const paletteItems = F.buildCommandPaletteItems(framePayload, null, '북마크 바');
    assert.ok(paletteItems.some((item) => item.id === 'cmd-bookmarks-bar'));
    for (const fn of docListeners.keydown || []) {
      await fn({ ctrlKey: true, shiftKey: true, altKey: false, key: 'b', preventDefault() {} });
    }
    assert.ok(posted.some((p) => p.action === 'set_bookmarks_bar_visible' && p.visible === false));

    // Long-Poll boot() checks since= query & pagehide stops cleanly
    const bootDoc = D.makeDoc();
    bootDoc.documentElement = bootDoc.createElement('html');
    const mount = bootDoc.createElement('div');
    mount.attributes.id = 'frame-root';
    bootDoc.getElementById = (id) => (id === 'frame-root' ? mount : null);
    bootDoc.querySelector = () => null;
    const bootWin = {
      location: { search: '?pane=sidebar&win=1' },
      listeners: {},
      addEventListener(n, fn) { (this.listeners[n] ||= []).push(fn); },
      setTimeout(fn) { scheduledNextPoll = fn; return 77; },
      clearTimeout() {},
      setInterval() { return 88; },
      clearInterval() {},
      async fire(n) { for (const fn of this.listeners[n] || []) await fn({}); },
    };
    const prevDoc = globalThis.document;
    const prevWin = globalThis.window;
    globalThis.document = bootDoc;
    globalThis.window = bootWin;
    try {
      F.boot();
      await new Promise((r) => setTimeout(r, 0));
      assert.equal(requestedUrls.some((u) => u === 'GET /v1/frame?pane=sidebar'), true);
      assert.equal(typeof scheduledNextPoll, 'function');
      await scheduledNextPoll();
      await new Promise((r) => setTimeout(r, 0));
      assert.equal(requestedUrls.some((u) => u.includes('/v1/frame?pane=sidebar&since=7&wait_ms=10000')), true);
      await bootWin.fire('pagehide');
    } finally {
      if (prevDoc === undefined) delete globalThis.document; else globalThis.document = prevDoc;
      if (prevWin === undefined) delete globalThis.window; else globalThis.window = prevWin;
    }
  } finally {
    stub.restore();
  }
});

test('Part A topbar login_save_hint bar and sidebar workspace E2EE sync link respect actions and OTR isolation', async () => {
  const posted = [];
  const stub = stubApi(async (method, urlPath, body) => {
    if (method === 'POST' && urlPath === '/v1/frame') {
      posted.push(body);
    }
    return { ok: true, status: 200, json: { ok: true } };
  });

  try {
    const doc = D.makeDoc();
    doc.documentElement = doc.createElement('html');
    const win = { addEventListener() {}, setTimeout: () => 1 };
    const topbar = F.createTopbar(doc, win, 1, false);
    const sidebar = F.createSidebar(doc, win, 1);

    const frameWithHint = {
      revision: 1,
      search_engine: 'duckduckgo',
      search_engines: [{ id: 'duckduckgo', name: 'DuckDuckGo' }],
      pinned_extensions: [],
      window: {
        window_id: 1,
        is_private: false,
        is_app_window: false,
        active_tab_id: 1,
        login_save_hint: {
          origin: 'https://login.example.com',
          username_label: 'alice',
          mode: 'replace',
        },
        tabs: [{ id: 1, url: 'https://login.example.com/auth', title: 'Login', audible: false, muted: false }],
        bookmarks: [],
        downloads: [],
      },
    };
    topbar.render(frameWithHint);
    sidebar.renderFrame(frameWithHint);

    const saveBar = D.one(topbar.el, 'frame-vault-save-bar');
    const saveText = D.one(topbar.el, 'frame-vault-save-text');
    assert.equal(saveBar.hidden, false);
    assert.match(saveText.textContent, /https:\/\/login\.example\.com \(alice\) · 비밀번호 업데이트 제안/);

    await D.one(topbar.el, 'frame-vault-save-open').click();
    assert.ok(posted.some((p) => p.action === 'open_vault_save_prompt'));
    await D.one(topbar.el, 'frame-vault-save-dismiss').click();
    assert.ok(posted.some((p) => p.action === 'dismiss_login_prompt'));

    const wsE2eeBtn = D.one(sidebar.el, 'frame-ws-e2ee-sync');
    await wsE2eeBtn.click();
    assert.ok(posted.some((p) => p.action === 'open_naru_page' && p.page === 'vault.html#vault-sync-container'));

    // Private mode hides both login_save_hint bar and workspace E2EE sync link
    const privateFrame = {
      ...frameWithHint,
      window: {
        ...frameWithHint.window,
        is_private: true,
      },
    };
    topbar.render(privateFrame);
    sidebar.renderFrame(privateFrame);
    assert.equal(saveBar.hidden, true);
    assert.equal(D.one(sidebar.el, 'frame-workspaces-section').hidden, true);
    const beforePrivClick = posted.length;
    await wsE2eeBtn.click();
    assert.equal(posted.length, beforePrivClick);
  } finally {
    stub.restore();
  }
});

test('Aside UI recovery: topbar overflow toolbar and sidebar profile drawer toggle cleanly', async () => {
  const stub = stubApi(async () => ({ ok: true, status: 200, json: { ok: true, sessions: [] } }));
  try {
    const doc = D.makeDoc();
    doc.documentElement = doc.createElement('html');
    const docListeners = {};
    doc.addEventListener = (type, fn) => { (docListeners[type] ||= []).push(fn); };
    const win = { addEventListener() {}, setTimeout: () => 1 };
    const topbar = F.createTopbar(doc, win, 1, false);
    const sidebar = F.createSidebar(doc, win, 1);
    const framePayload = {
      revision: 1,
      search_engine: 'duckduckgo',
      search_engines: [{ id: 'duckduckgo', name: 'DuckDuckGo' }],
      pinned_extensions: [],
      window: {
        window_id: 1,
        is_private: false,
        is_app_window: false,
        active_tab_id: 1,
        tabs: [{ id: 1, url: 'https://example.com', title: 'Example', audible: false, muted: false }],
        bookmarks: [],
        downloads: [],
      },
    };
    topbar.render(framePayload);
    sidebar.renderFrame(framePayload);

    const overflowBtn = D.one(topbar.el, 'frame-overflow-btn');
    const overflowBar = D.one(topbar.el, 'frame-overflow-bar');
    const omniboxForm = D.one(topbar.el, 'frame-omnibox').parentNode;
    assert.equal(overflowBar.hidden, true);
    assert.equal(omniboxForm.hidden, false);

    await overflowBtn.click();
    assert.equal(overflowBar.hidden, false);
    assert.equal(omniboxForm.hidden, true);
    assert.equal(overflowBtn.getAttribute('aria-expanded'), 'true');

    for (const fn of docListeners.keydown || []) {
      await fn({ key: 'Escape', isComposing: false, preventDefault() {} });
    }
    assert.equal(overflowBar.hidden, true);
    assert.equal(omniboxForm.hidden, false);
    assert.equal(overflowBtn.getAttribute('aria-expanded'), 'false');

    const profileBtn = D.one(sidebar.el, 'frame-profile-btn');
    const profileDrawer = D.one(sidebar.el, 'frame-profile-drawer');
    assert.equal(profileDrawer.hidden, true);
    assert.equal(profileBtn.getAttribute('aria-expanded'), 'false');
    assert.ok(D.one(profileDrawer, 'frame-foot'));
    assert.ok(D.one(profileDrawer, 'frame-workspaces-section'));

    await profileBtn.click();
    assert.equal(profileDrawer.hidden, false);
    assert.equal(profileBtn.getAttribute('aria-expanded'), 'true');

    for (const fn of docListeners.keydown || []) {
      await fn({ key: 'Escape', isComposing: false, preventDefault() {} });
    }
    assert.equal(profileDrawer.hidden, true);
    assert.equal(profileBtn.getAttribute('aria-expanded'), 'false');
  } finally {
    stub.restore();
  }
});

test('Track AB-2: MRU tab switcher orders by mru_tab_ids, shows sleeping/active badges, and handles keyboard + click activate_tab', async () => {
  const stub = stubApi();
  try {
    const doc = D.makeDoc();
    const docListeners = {};
    doc.addEventListener = (type, fn) => { (docListeners[type] ||= []).push(fn); };
    const win = { addEventListener() {}, setTimeout: () => 1 };
    const topbar = F.createTopbar(doc, win, 1, false);

    topbar.render({
      window: {
        window_id: 1,
        is_private: false,
        is_app_window: false,
        active_tab_id: 30,
        mru_tab_ids: [30, 10],
        tabs: [
          { id: 10, url: 'https://ten.example', title: 'Ten', sleeping: true, zoom_percent: 100 },
          { id: 20, url: 'https://twenty.example', title: 'Twenty Fallback', sleeping: false, zoom_percent: 100 },
          { id: 30, url: 'https://thirty.example', title: 'Thirty Active', sleeping: false, zoom_percent: 100 },
        ],
      },
    });

    // Open Command Palette and choose "최근 탭 전환 (MRU)"
    await D.one(topbar.el, 'frame-cmd-trigger').click();
    const cmdIn = D.one(topbar.el, 'command-palette-input');
    cmdIn.value = '최근 탭 전환';
    await cmdIn.fire('input');
    const cmdList = D.one(topbar.el, 'command-palette-list');
    assert.ok(cmdList.children.some((li) => /최근 탭 전환 \(MRU\)/.test(li.textContent)));
    await cmdIn.fire('keydown', { key: 'Enter', preventDefault() {} });

    const mruBar = D.one(topbar.el, 'frame-mru-switcher');
    assert.equal(mruBar.hidden, false);
    const items = D.byRole(mruBar, 'frame-mru-item');
    assert.deepEqual(items.map((el) => el.getAttribute('data-tab-id')), ['30', '10', '20']);
    // Default selection starts at index 1 (previous MRU tab: 10)
    assert.equal(items[1].getAttribute('aria-selected'), 'true');
    assert.match(D.text(items[0]), /현재/);
    assert.equal(D.byRole(items[1], 'frame-mru-sleep-badge').length, 1);

    // ArrowDown -> index 2 (tab 20), ArrowUp -> back to index 1 (tab 10), Enter -> activate_tab 10
    await mruBar.fire('keydown', { key: 'ArrowDown', preventDefault() {} });
    assert.equal(D.byRole(mruBar, 'frame-mru-item')[2].getAttribute('aria-selected'), 'true');
    await mruBar.fire('keydown', { key: 'ArrowUp', preventDefault() {} });
    assert.equal(D.byRole(mruBar, 'frame-mru-item')[1].getAttribute('aria-selected'), 'true');
    await mruBar.fire('keydown', { key: 'Enter', preventDefault() {} });
    assert.equal(mruBar.hidden, true);
    assert.deepEqual(stub.calls.at(-1).body, { window_id: 1, action: 'activate_tab', tab_id: 10 });

    // Reopen MRU switcher and Escape closes it
    topbar.openMruSwitcher();
    assert.equal(mruBar.hidden, false);
    await mruBar.fire('keydown', { key: 'Escape', preventDefault() {} });
    assert.equal(mruBar.hidden, true);
  } finally {
    stub.restore();
  }
});

test('the tab switcher follows host tab order and selects the next tab after the active tab', async () => {
  const stub = stubApi();
  try {
    const doc = D.makeDoc();
    const topbar = F.createTopbar(doc, { addEventListener() {}, setTimeout: () => 1 }, 2);
    const render = (tab_switch_order) => topbar.render({ window: {
      tab_switch_order, active_tab_id: 20, mru_tab_ids: [20, 10, 30],
      tabs: [10, 20, 30].map((id) => ({ id, title: '탭 ' + id, url: 'https://example.com' })),
    } });
    render('tab_order');
    topbar.openPalette();
    const input = D.one(topbar.el, 'command-palette-input');
    input.value = '탭 순서로 전환';
    await input.fire('input');
    await input.fire('keydown', { key: 'Enter', preventDefault() {} });
    const switcher = D.one(topbar.el, 'frame-mru-switcher');
    const items = () => D.byRole(switcher, 'frame-mru-item');
    const ids = () => items().map((item) => item.getAttribute('data-tab-id'));
    const selected = () => items().find((item) => item.getAttribute('aria-selected') === 'true').getAttribute('data-tab-id');
    assert.equal(switcher.getAttribute('aria-label'), '탭 순서로 전환');
    assert.deepEqual(ids(), ['10', '20', '30']);
    assert.equal(selected(), '30');
    await switcher.fire('keydown', { key: 'ArrowDown', preventDefault() {} });
    assert.equal(selected(), '10');
    render('mru');
    assert.deepEqual(ids(), ['20', '10', '30']);
    assert.equal(selected(), '10');
    await switcher.fire('keydown', { key: 'Enter', preventDefault() {} });
    assert.deepEqual(stub.calls.at(-1).body, { window_id: 2, action: 'activate_tab', tab_id: 10 });
  } finally {
    stub.restore();
  }
});

const durableDraftKey = 'naru_pending_durable_url';
const durableToken = 'd7fa150e-e0cf-4183-802e-221a41bb4ad2';
const durableSettingsPage = 'settings.html#general&download-handoff=' + durableToken;
const durableExtension = 'chrome-extension://gpeoaafiehpfjmacmkloaghjnndnfjok/';

function durableSession(initial = {}) {
  const values = { ...initial };
  const writes = [];
  const removals = [];
  const storage = { session: {
    set: async (draft) => { writes.push(draft); Object.assign(values, draft); },
    get: async (key) => ({ [key]: values[key] }),
    remove: async (key) => { removals.push(key); delete values[key]; },
  } };
  return { values, writes, removals, storage };
}

async function verifyDurableDraft(hash, { values, removals, storage }, url) {
  const chrome = Object.assign(D.fakeChrome(), { storage });
  chrome.downloads = { download: async () => assert.fail('draft consumption must not start a Chromium download') };
  const requests = [];
  const api = Object.assign(async (...args) => { requests.push(args); }, D.fakeApi());
  const f = D.mountSettings({ hash, chrome, api });
  await new Promise((resolve) => setImmediate(resolve));
  const field = D.one(f.root, 'durable-download-url');
  assert.equal(field.value, url);
  if (hash === '#downloads') assert.equal(f.doc.activeElement, field);
  assert.equal(values[durableDraftKey], undefined);
  assert.deepEqual(removals, [durableDraftKey]);
  assert.equal(f.api.subscribers.size, 0);
  assert.deepEqual(f.api.commands, []);
  assert.deepEqual(requests.filter(([method]) => method === 'POST'), []);
  assert.deepEqual(f.chrome.log.created, []);
  assert.deepEqual(f.chrome.log.updated, []);
  await f.fire('pagehide');
  await f.fire('pageshow', { persisted: true });
  await new Promise((resolve) => setImmediate(resolve));
  assert.deepEqual(removals, [durableDraftKey]);
  if (hash === '#downloads') assert.equal(D.one(f.root, 'durable-download-url').value, '');
  else assert.equal(D.byRole(f.root, 'durable-download-url').length, 0);
  f.page.dispose();
}

const interruptedDownload = {
  id: 2, file_name: 'pkg.zip', received_bytes: 50, total_bytes: 100, state: 'interrupted',
  url: 'https://alice:pw@cdn.example.com/pkg.zip',
};
const durableSourceWindow = {
  window_id: 2, is_private: false, is_app_window: false, active_tab_id: 1,
  tabs: [{ id: 1, url: 'https://example.com', title: 'Ex', zoom_percent: 100 }],
  downloads: [interruptedDownload],
};

function durableTopbar(session, isPrivatePane = false) {
  return F.createTopbar(D.makeDoc(), {
    addEventListener() {},
    setTimeout(callback, delay) {
      if (delay === 50) queueMicrotask(callback);
      return 1;
    },
    crypto: { randomUUID: () => durableToken },
    chrome: { runtime: { getURL: (page) => durableExtension + page }, storage: session.storage },
  }, durableSourceWindow.window_id, isPrivatePane);
}

for (const previousHash of ['', '#general', '#appearance']) {
  test('Track AB-2: binds the sanitized draft to the General tab (' + (previousHash || 'new tab') + ')', async () => {
    const legacy = 'https://legacy.example/a';
    const session = durableSession({ [durableDraftKey]: legacy });
    const observer = { id: 45, url: durableExtension + 'settings.html#general' };
    const target = { id: 51, url: durableExtension + durableSettingsPage };
    const before = { ...durableSourceWindow, tabs: [...durableSourceWindow.tabs] };
    if (previousHash) before.tabs.push({ ...target, url: durableExtension + 'settings.html' + previousHash }, observer);
    const after = {
      ...before,
      active_tab_id: target.id,
      tabs: previousHash ? before.tabs.map((tab) => tab.id === target.id ? target : tab) : [...before.tabs, target],
    };
    let reads = 0;
    const stub = stubApi((method) => {
      assert.deepEqual(session.writes, [], 'no draft before target confirmation');
      if (method === 'POST') return { ok: true, json: { ok: true } };
      return { ok: true, json: { window: reads++ === 0 ? before : after } };
    });
    try {
      const topbar = durableTopbar(session);
      topbar.render({ window: before });
      const toastBtn = D.one(D.one(topbar.el, 'frame-download-toast'), 'frame-download-durable');
      assert.equal(toastBtn.hidden, false);
      const flyoutBtns = D.byRole(D.one(topbar.el, 'frame-download-flyout'), 'frame-download-durable');
      assert.equal(flyoutBtns.length, 1);
      await (previousHash ? flyoutBtns[0] : toastBtn).click();
      await new Promise((resolve) => setImmediate(resolve));
      const expected = {
        [durableDraftKey + ':' + durableToken]: {
          url: 'https://cdn.example.com/pkg.zip', targetTabId: target.id, windowId: before.window_id,
        },
      };
      assert.deepEqual(session.writes, [expected]);
      assert.deepEqual(session.values, { [durableDraftKey]: legacy, ...expected });
      assert.deepEqual(session.removals, []);
      const read = { method: 'GET', path: '/v1/frame?pane=sidebar', body: undefined };
      assert.deepEqual(stub.calls, [
        { method: 'POST', path: '/v1/frame',
          body: { window_id: before.window_id, action: 'open_naru_page', page: durableSettingsPage } },
        read, read,
      ]);
    } finally {
      stub.restore();
    }
  });
}

test('Track AB-2: rejects private and app windows and unsafe download URLs before opening Settings', async () => {
  const stub = stubApi();
  const session = durableSession();
  try {
    const topbar = durableTopbar(session);
    const toastBtn = D.one(D.one(topbar.el, 'frame-download-toast'), 'frame-download-durable');
    const unsafe = ['file:///C:/a.bin', 'javascript:void(0)', 'data:text/plain,unsafe'];
    for (const blocked of [...unsafe.map((url) => ({ downloads: [{ ...interruptedDownload, url }] })),
      { is_private: true }, { is_app_window: true }, { window_id: 3 }]) {
      topbar.render({ window: { ...durableSourceWindow, ...blocked } });
      if (!blocked.is_app_window && !blocked.window_id) assert.equal(toastBtn.hidden, true);
      await toastBtn.click();
    }
    const privatePane = durableTopbar(session, true);
    privatePane.render({ window: durableSourceWindow });
    await D.one(D.one(privatePane.el, 'frame-download-toast'), 'frame-download-durable').click();
    assert.deepEqual(session.writes, []);
    assert.deepEqual(stub.calls, []);
  } finally {
    stub.restore();
  }
});

test('Track AB-2: stages nothing for an unconfirmed, ambiguous or wrong-window destination', async () => {
  const active = { id: 51, url: durableExtension + 'settings.html#general' };
  const marked = { id: 52, url: durableExtension + durableSettingsPage };
  const wrongOrigin = { ...active, url: 'https://example.com/' + durableSettingsPage };
  const window = { ...durableSourceWindow, active_tab_id: active.id };
  for (const snapshot of [
    { ...window, tabs: [active, marked] },
    { ...window, tabs: [{ ...marked, id: active.id }, marked] },
    { ...window, tabs: [wrongOrigin] },
    { ...window, window_id: 3, active_tab_id: marked.id, tabs: [marked] },
    { ...window, is_private: true, active_tab_id: marked.id, tabs: [marked] },
    null,
  ]) {
    const session = durableSession({ [durableDraftKey]: 'https://legacy.example/a' });
    const stub = stubApi((method) => method === 'POST'
      ? { ok: Boolean(snapshot), json: { ok: Boolean(snapshot) } }
      : { ok: true, json: { window: snapshot } });
    try {
      const topbar = durableTopbar(session);
      topbar.render({ window: durableSourceWindow });
      await D.one(D.one(topbar.el, 'frame-download-toast'), 'frame-download-durable').click();
      await new Promise((resolve) => setImmediate(resolve));
      assert.deepEqual(session.writes, []);
      assert.deepEqual(session.removals, []);
      assert.deepEqual(session.values, { [durableDraftKey]: 'https://legacy.example/a' });
      assert.equal(stub.calls.filter((call) => call.method === 'POST').length, 1);
      assert.ok(stub.calls.length <= 21, 'polling is bounded');
      if (snapshot === null) assert.equal(stub.calls.length, 1, 'declined navigation is not polled');
    } finally {
      stub.restore();
    }
  }
});

test('Track AB-2: General still consumes a legacy string draft once', async () => {
  await verifyDurableDraft('#general',
    durableSession({ [durableDraftKey]: 'https://user:password@cdn.example.com/pkg.zip' }),
    'https://cdn.example.com/pkg.zip');
});

test('Track AB-2: opening #downloads directly focuses the URL and consumes a draft once', async () => {
  await verifyDurableDraft('#downloads',
    durableSession({ [durableDraftKey]: 'https://user:password@cdn.example.com/pkg.zip' }),
    'https://cdn.example.com/pkg.zip');
});

test('NaruFrameOverlays builders preserve DOM attributes, OTR sanitization, and action callbacks', async () => {
  const doc = D.makeDoc();
  const ordered = O.orderedMruTabs({
    mru_tab_ids: [3, 1, 999],
    tabs: [
      { id: 1, url: 'https://a.example', title: 'Alpha', sleeping: true },
      { id: 2, url: 'https://b.example', title: 'Beta', sleeping: false },
      { id: 3, url: 'https://c.example', title: 'Gamma', sleeping: false },
    ],
  });
  assert.deepEqual(ordered.map((t) => t.id), [3, 1, 2]);

  let selectedMruId = null;
  const mruNodes = O.buildMruItemNodes(doc, ordered, 1, 3, {
    onSelect: (tab) => { selectedMruId = tab.id; },
  });
  assert.equal(mruNodes.length, 3);
  assert.equal(mruNodes[0].getAttribute('data-tab-id'), '3');
  assert.equal(mruNodes[1].getAttribute('aria-selected'), 'true');
  assert.equal(D.byRole(mruNodes[1], 'frame-mru-sleep-badge').length, 1);
  await D.one(mruNodes[1], 'frame-mru-tab-btn').click();
  assert.equal(selectedMruId, 1);

  assert.equal(O.buildMruItemNodes(doc, [], 0, null)[0].textContent, '열린 탭 없음');

  const dlEvents = [];
  const dlNodes = O.buildDownloadFlyoutNodes(
    doc,
    [
      { id: 10, file_name: 'a.zip', state: 'in_progress', paused: false },
      { id: 11, file_name: 'b.zip', state: 'interrupted', url: 'https://user:pw@cdn.example.com/b.zip' },
      { id: 12, file_name: 'c.zip', state: 'interrupted', url: 'file:///C:/secret.zip' },
    ],
    false,
    {
      onControl: (id, op) => dlEvents.push({ kind: 'ctrl', id, op }),
      onDurable: (url) => dlEvents.push({ kind: 'durable', url }),
    }
  );
  assert.equal(dlNodes.length, 3);
  // Reverse order: idx 0 is id=12 (unsafe file:// -> no durable btn), idx 1 is id=11 (https -> durable btn)
  assert.equal(D.byRole(dlNodes[0], 'frame-download-durable').length, 0);
  const durableBtns = D.byRole(dlNodes[1], 'frame-download-durable');
  assert.equal(durableBtns.length, 1);
  await durableBtns[0].click();
  assert.deepEqual(dlEvents.at(-1), { kind: 'durable', url: 'https://cdn.example.com/b.zip' });

  // Private mode hides durable retry button even for https URL
  const privDlNodes = O.buildDownloadFlyoutNodes(
    doc,
    [{ id: 11, file_name: 'b.zip', state: 'interrupted', url: 'https://cdn.example.com/b.zip' }],
    true,
    {}
  );
  assert.equal(D.byRole(privDlNodes[0], 'frame-download-durable').length, 0);

  let navUrl = null;
  let removedId = null;
  const bmTiles = O.buildBookmarkTileNodes(
    doc,
    [{ id: 'bm-9', label: 'Docs', url: 'https://docs.example.com' }],
    true,
    {
      onNavigate: (u) => { navUrl = u; },
      onRemove: (id) => { removedId = id; },
    }
  );
  assert.equal(bmTiles.length, 1);
  assert.equal(D.one(bmTiles[0], 'frame-bookmark-remove').hidden, false);
  await D.one(bmTiles[0], 'frame-bookmark-remove').click();
  assert.equal(removedId, 'bm-9');
  assert.equal(navUrl, null);

  let mutedTab = null;
  const mediaNodes = O.buildMediaHubNodes(
    doc,
    [{ id: 7, title: 'Video', url: 'https://video.example', audible: true, muted: false }],
    { onToggleMute: (t) => { mutedTab = t.id; } }
  );
  assert.equal(mediaNodes.length, 1);
  await D.one(mediaNodes[0], 'frame-media-mute-btn').click();
  assert.equal(mutedTab, 7);

  const html = fs.readFileSync(path.join(EXT, 'frame-shell.html'), 'utf8');
  assert.match(html, /src="frame-shell-overlays\.js"\s+defer/);
});

test('rapid resize events coalesce into a single trailing set_drag_regions post after 80ms', () => {
  const stub = stubApi();
  try {
    const doc = D.makeDoc();
    const listeners = new Map();
    const timeouts = [];
    const cleared = [];
    let nextTimerId = 10;
    const win = {
      addEventListener(name, fn) {
        if (!listeners.has(name)) listeners.set(name, []);
        listeners.get(name).push(fn);
      },
      setTimeout(fn, delay) {
        const id = nextTimerId++;
        timeouts.push({ id, fn, delay, active: true });
        return id;
      },
      clearTimeout(id) {
        cleared.push(id);
        const entry = timeouts.find((t) => t.id === id);
        if (entry) entry.active = false;
      },
    };
    const topbar = F.createTopbar(doc, win, 1);
    let boxW = 100;
    for (const elNode of D.all(topbar.el, (n) => n.attributes['data-drag'] === 'true')) {
      elNode.getBoundingClientRect = () => ({ left: 0, top: 0, width: boxW, height: 40 });
    }

    const resizeHandlers = listeners.get('resize') || [];
    assert.equal(resizeHandlers.length, 1);

    const callsBeforeResize = stub.calls.length;
    boxW = 120;
    resizeHandlers[0]();
    boxW = 160;
    resizeHandlers[0]();
    boxW = 240;
    resizeHandlers[0]();

    // Debounced: no synchronous set_drag_regions burst during rapid resize
    assert.equal(stub.calls.length, callsBeforeResize);
    const resizeTimers = timeouts.filter((t) => t.delay === 80);
    assert.equal(resizeTimers.length, 3);
    assert.deepEqual(cleared, [resizeTimers[0].id, resizeTimers[1].id]);
    assert.equal(resizeTimers[2].active, true);

    resizeTimers[2].fn();
    const dragPosts = stub.calls
      .slice(callsBeforeResize)
      .filter((c) => c.path === '/v1/frame' && c.body && c.body.action === 'set_drag_regions');
    assert.equal(dragPosts.length, 1);
    assert.equal(dragPosts[0].body.regions[0].width, 240);
  } finally {
    stub.restore();
  }
});

test('sidebar live pinned tabs dock and Aside-style right-click context menu', async () => {
  const stub = stubApi();
  try {
    const doc = D.makeDoc();
    const win = { addEventListener() {}, setTimeout() { return 1; }, innerWidth: 272, innerHeight: 720 };
    const sidebar = F.createSidebar(doc, win, 3);
    sidebar.renderFrame({
      window: {
        is_private: false,
        active_tab_id: 101,
        bookmarks: [{ id: 'bm-1', label: 'YouTube', url: 'https://www.youtube.com' }],
        tab_groups: [{ id: 'g1', title: '업무', color: 'blue', collapsed: false }],
        tabs: [
          { id: 101, title: 'Pinned YT', url: 'https://www.youtube.com', pinned: true, muted: false },
          { id: 102, title: 'Pinned Mail', url: 'https://mail.example', pinned: true, muted: true },
          { id: 103, title: 'Tab A', url: 'https://a.example', pinned: false, muted: false },
          { id: 104, title: 'Tab B', url: 'https://b.example', pinned: false, muted: false },
        ],
      },
    });

    // Pinned tabs keep their names and actions in a collapsible list outside frame-tabs.
    const pinnedGrid = D.one(sidebar.el, 'frame-pinned-tabs');
    assert.equal(D.one(sidebar.el, 'frame-pinned-disclosure').open, true);
    assert.equal(D.one(sidebar.el, 'frame-pinned-count').textContent, '2');
    assert.deepEqual(pinnedGrid.children.map(row => row.children.find(child => child.className === 'frame-item-label').textContent),
      ['Pinned YT', 'Pinned Mail']);
    assert.equal(pinnedGrid.children.length, 2);
    const unpinnedRows = D.one(sidebar.el, 'frame-tabs').children.filter((n) => n.getAttribute('data-tab-id'));
    assert.deepEqual(unpinnedRows.map((n) => n.getAttribute('data-tab-id')), ['103', '104']);

    // Clicking a pinned tile activates that live tab; clicking a bookmark while on a pinned tab opens a new tab
    await pinnedGrid.children[1].click();
    assert.deepEqual(stub.calls.at(-1).body, { window_id: 3, action: 'activate_tab', tab_id: 102 });
    await D.one(sidebar.el, 'frame-bookmarks').children[0].children[0].click();
    assert.deepEqual(stub.calls.at(-1).body, { window_id: 3, action: 'create_tab', url: 'https://www.youtube.com', activate: true });

    // Right-clicking Tab A opens the vertical context menu clamped inside sidebar viewport
    let prevented = false;
    await unpinnedRows[0].fire('contextmenu', { clientX: 250, clientY: 690, preventDefault() { prevented = true; } });
    assert.equal(prevented, true);
    const menu = D.one(sidebar.el, 'frame-tab-menu');
    assert.equal(D.one(menu, 'frame-tab-menu-title').textContent, 'Tab A');
    assert.deepEqual(D.one(menu, 'frame-tab-quick').children.map(button => button.getAttribute('data-role')),
      ['tab-op-duplicate', 'tab-op-copy-url', 'tab-op-pin']);
    assert.equal(D.one(menu, 'tab-op-close-below').disabled, false);

    await D.one(menu, 'tab-op-new-below').click();
    assert.deepEqual(stub.calls.at(-1).body, { window_id: 3, action: 'create_tab', url: '', activate: true, after_tab_id: 103 });

    // Right-click last tab -> close-below is disabled, reload and close-below on earlier tab work
    await unpinnedRows[1].fire('contextmenu', { clientX: 100, clientY: 200, preventDefault() {} });
    assert.equal(D.one(sidebar.el, 'tab-op-close-below').disabled, true);
    await D.one(sidebar.el, 'tab-op-reload').click();
    assert.deepEqual(stub.calls.at(-1).body, { window_id: 3, action: 'reload_tab', tab_id: 104 });

    // Inline group submenu from context menu
    await unpinnedRows[0].fire('contextmenu', { clientX: 80, clientY: 160, preventDefault() {} });
    await D.one(sidebar.el, 'tab-op-group-toggle').click();
    assert.equal(D.one(sidebar.el, 'frame-ctx-group-sub').children.length, 2);
    await D.one(sidebar.el, 'tab-op-group').click();
    assert.deepEqual(stub.calls.at(-1).body, { window_id: 3, action: 'assign_tab_group', tab_id: 103, group_id: 'g1' });

    // Inline rename ignores IME Enter and submits regular Enter
    await pinnedGrid.children[0].fire('contextmenu', { clientX: 40, clientY: 40, preventDefault() {} });
    await D.one(sidebar.el, 'tab-op-rename').click();
    const renameInput = D.one(sidebar.el, 'frame-tab-rename-input');
    renameInput.value = '유튜브 고정';
    const beforeRenameCalls = stub.calls.length;
    await renameInput.fire('keydown', { key: 'Enter', isComposing: true });
    assert.equal(stub.calls.length, beforeRenameCalls);
    await renameInput.fire('keydown', { key: 'Enter', isComposing: false });
    assert.deepEqual(stub.calls.at(-1).body, { window_id: 3, action: 'rename_tab', tab_id: 101, title: '유튜브 고정' });
  } finally {
    stub.restore();
  }
});


test('sidebar bookmark disclosure expands on add/edit, passes final_confirm, blocks failed chat navigation, and shows empty chat state', async () => {
  let failNewChat = true;
  const stub = stubApi((_method, urlPath) => {
    if (urlPath === '/v1/command' && failNewChat) {
      return { ok: false, status: 500, json: { ok: false, error: '대화 시작 오류' } };
    }
    return { ok: true, status: 200, json: { ok: true } };
  });
  try {
    const doc = D.makeDoc();
    const win = {
      addEventListener() {},
      localStorage: { getItem: (k) => (k === 'naru.final-confirm' ? '0' : null) },
    };
    const sidebar = F.createSidebar(doc, win, 5);
    sidebar.renderFrame({
      revision: 1,
      window: {
        window_id: 5,
        is_private: false,
        is_app_window: false,
        active_tab_id: 1,
        tabs: [{ id: 1, title: 'Rust', url: 'https://www.rust-lang.org' }],
      },
    });
    sidebar.renderAiState({ ai: { workspace: { active_id: null, conversations: [] } } });

    const disclosure = D.one(sidebar.el, 'frame-bookmarks-disclosure');
    assert.ok(!disclosure.open);
    await D.one(sidebar.el, 'frame-bookmark-add').click();
    assert.equal(disclosure.open, true);
    assert.equal(stub.calls.at(-1).body.action, 'add_bookmark');

    disclosure.open = false;
    await D.one(sidebar.el, 'frame-bookmark-edit').click();
    assert.equal(disclosure.open, true);

    await D.one(sidebar.el, 'frame-side-mode-chats').click();
    assert.equal(D.one(sidebar.el, 'frame-chats-empty').textContent, '아직 대화가 없습니다.');

    const beforeCount = stub.calls.length;
    await D.one(sidebar.el, 'frame-new-chat').click();
    const failedCalls = stub.calls.slice(beforeCount);
    assert.equal(failedCalls.length, 1);
    assert.deepEqual(failedCalls[0].body, { type: 'ai_new_conversation', project_id: null, final_confirm: false });
    assert.equal(D.one(sidebar.el, 'frame-chat-error').textContent, '대화 시작 오류');
    assert.equal(D.one(sidebar.el, 'frame-chat-error').hidden, false);

    failNewChat = false;
    await D.one(sidebar.el, 'frame-new-chat').click();
    assert.equal(D.one(sidebar.el, 'frame-chat-error').hidden, true);
    assert.deepEqual(stub.calls.at(-1).body, { window_id: 5, action: 'open_naru_page', page: 'conversation.html' });
  } finally {
    stub.restore();
  }
});
