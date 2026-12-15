'use strict';
// The floating menu of the Naru UI (cef-host/extension/ui-menu.js): roles, keyboard, submenu,
// search filter, checked state, dismissal and focus return. Runs on the fake DOM, where
// showPopover is missing, so this is the "plain show and hide" path; one test adds a popover stub.
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const M = require(path.join(__dirname, '..', '..', 'cef-host', 'extension', 'ui-menu.js'));

test('select listbox skips disabled options, preserves composition, and restores trigger focus', async () => {
  const { menu, doc, trigger, outside, byLabel, press, chosen } = setup({ listbox: true, items: [
    { id: 'a', label: '시스템', checked: true }, { id: 'b', label: '밝게', disabled: true }, { id: 'c', label: '어둡게' },
  ] });
  assert.equal(menu.panel.attributes.role, 'listbox');
  assert.equal(trigger.attributes['aria-controls'], menu.panel.attributes.id);
  assert.equal(trigger.attributes['aria-haspopup'], 'listbox');
  await press('End', trigger);
  assert.equal(doc.activeElement, byLabel('어둡게'));
  await press('ArrowDown');
  assert.equal(doc.activeElement, byLabel('시스템'));
  await press('ArrowDown');
  assert.equal(doc.activeElement, byLabel('어둡게'));
  await press('Home');
  assert.equal(doc.activeElement, byLabel('시스템'));
  assert.equal((await doc.activeElement.fire('keydown', { key: 'Enter', isComposing: true })).prevented, undefined);
  await press('End');
  await press('Enter');
  assert.deepEqual(chosen, [['c', true]]);
  assert.equal(byLabel('어둡게').attributes['aria-selected'], 'true');
  assert.equal(byLabel('시스템').attributes['aria-selected'], 'false');
  assert.equal(doc.activeElement, trigger);
  menu.open();
  await doc.fire('pointerdown', { target: outside });
  assert.equal(doc.activeElement, trigger);
  menu.open();
  assert.equal((await press('Tab')).prevented, undefined);
  assert.equal(doc.activeElement, trigger);
  menu.open();
  menu.dispose();
  assert.equal(M.anyOpen(doc), false);
  assert.equal(menu.panel.parentNode, null);
});

const items = () => [
  { id: 'perm', label: '권한', meta: '가드', icon: 'shield', submenu: [
    { id: 'ro', label: '읽기 전용', checked: false },
    { id: 'guard', label: '가드', checked: true },
    { id: 'full', label: '전체 접근', checked: false },
    { type: 'separator' },
    { id: 'global', label: '전역 설정', external: true },
  ] },
  { type: 'separator' },
  { type: 'heading', label: '올리기' },
  { id: 'upload', label: '사진·파일 올리기', icon: 'paperclip', hint: 'Ctrl+U' },
  { id: 'off', label: '쓸 수 없음', disabled: true },
  { id: 'bye', label: '삭제', danger: true },
];

function setup(over = {}) {
  const doc = D.makeDoc();
  const trigger = doc.createElement('button');
  const outside = doc.createElement('div');
  doc.app.appendChild(trigger);
  doc.app.appendChild(outside);
  const chosen = [];
  const menu = M.create(doc, { trigger, items: items(), onSelect: (item, checked) => chosen.push([item.id, checked]), ...over });
  menu.mount(doc.app);
  const entries = (panel = menu.panel) => D.all(panel, (el) => el.attributes['data-role'] === 'menu-item');
  const byLabel = (label) => entries().find((el) => D.text(el).split('\n')[0] === label);
  const press = async (key, el = doc.activeElement) => el.fire('keydown', { key });
  return { doc, trigger, outside, menu, chosen, entries, byLabel, press };
}

test('roles and aria state of the menu, its items and the trigger', () => {
  const { menu, trigger, entries, byLabel } = setup();
  assert.equal(menu.panel.attributes.role, 'menu');
  assert.equal(trigger.attributes['aria-haspopup'], 'menu');
  assert.equal(trigger.attributes['aria-expanded'], 'false');
  assert.equal(menu.panel.hidden, true, 'closed in the plain mode');
  const perm = byLabel('권한');
  assert.equal(perm.attributes.role, 'menuitem');
  assert.equal(perm.attributes['aria-haspopup'], 'menu');
  assert.equal(perm.attributes['aria-expanded'], 'false');
  assert.equal(byLabel('사진·파일 올리기').attributes.role, 'menuitem');
  assert.equal(byLabel('쓸 수 없음').attributes['aria-disabled'], 'true');
  assert.ok(byLabel('삭제').className.includes('is-danger'));
  const sub = D.byRole(menu.panel, 'menu-sub')[0];
  assert.equal(sub.attributes.role, 'menu');
  assert.equal(sub.hidden, true);
  assert.equal(D.all(sub, (el) => el.attributes.role === 'menuitemradio').length, 3);
  assert.ok(entries().length >= 5);
  assert.equal(D.all(menu.panel, (el) => el.attributes.role === 'separator').length, 2);
});

test('open focuses the first item, marks the trigger expanded, and toggles', () => {
  const { menu, trigger, doc, entries } = setup();
  menu.open();
  assert.equal(menu.isOpen(), true);
  assert.equal(menu.panel.hidden, false);
  assert.equal(trigger.attributes['aria-expanded'], 'true');
  assert.equal(doc.activeElement, entries()[0]);
  menu.toggle();
  assert.equal(menu.isOpen(), false);
  assert.equal(trigger.attributes['aria-expanded'], 'false');
  assert.equal(doc.activeElement, trigger, 'focus returns to the opening button');
});

test('arrow keys move through the items, wrap, skip disabled items; Home and End jump', async () => {
  const { menu, doc, byLabel, press } = setup();
  menu.open();
  assert.equal(doc.activeElement, byLabel('권한'));
  await press('ArrowDown');
  assert.equal(doc.activeElement, byLabel('사진·파일 올리기'));
  await press('ArrowDown');
  assert.equal(doc.activeElement, byLabel('삭제'), 'the disabled item is skipped');
  await press('ArrowDown');
  assert.equal(doc.activeElement, byLabel('권한'), 'wraps to the top');
  await press('ArrowUp');
  assert.equal(doc.activeElement, byLabel('삭제'), 'wraps to the bottom');
  await press('Home');
  assert.equal(doc.activeElement, byLabel('권한'));
  await press('End');
  assert.equal(doc.activeElement, byLabel('삭제'));
});

test('Enter and Space choose an item, report it, close the menu and return focus', async () => {
  const { menu, doc, trigger, byLabel, press, chosen } = setup();
  menu.open();
  byLabel('사진·파일 올리기').focus();
  const event = await press('Enter');
  assert.equal(event.prevented, true);
  assert.deepEqual(chosen, [['upload', undefined]]);
  assert.equal(menu.isOpen(), false);
  assert.equal(doc.activeElement, trigger);
  menu.open();
  byLabel('삭제').focus();
  await press(' ');
  assert.deepEqual(chosen.map((c) => c[0]), ['upload', 'bye']);
  assert.equal(menu.isOpen(), false);
});

test('a click on an item chooses it; a disabled item does nothing', async () => {
  const { menu, byLabel, chosen } = setup();
  menu.open();
  await byLabel('쓸 수 없음').click();
  assert.deepEqual(chosen, []);
  assert.equal(menu.isOpen(), true);
  await byLabel('사진·파일 올리기').click();
  assert.equal(chosen.length, 1);
  assert.equal(menu.isOpen(), false);
});

test('ArrowRight opens a submenu, ArrowLeft and Escape close one level, then Escape closes the menu', async () => {
  const { menu, doc, trigger, byLabel, press } = setup();
  menu.open();
  const perm = byLabel('권한');
  const sub = D.byRole(menu.panel, 'menu-sub')[0];
  await press('ArrowRight');
  assert.equal(sub.hidden, false);
  assert.equal(perm.attributes['aria-expanded'], 'true');
  assert.equal(doc.activeElement, byLabel('가드'), 'focus moves into the submenu, onto the entry that is chosen');
  await press('ArrowUp');
  assert.equal(doc.activeElement, byLabel('읽기 전용'));
  await press('ArrowLeft');
  assert.equal(sub.hidden, true);
  assert.equal(perm.attributes['aria-expanded'], 'false');
  assert.equal(doc.activeElement, perm);
  assert.equal(menu.isOpen(), true, 'Left closes only the submenu');
  await press('ArrowRight');
  await press('Escape');
  assert.equal(sub.hidden, true);
  assert.equal(doc.activeElement, perm);
  assert.equal(menu.isOpen(), true, 'Escape inside a submenu closes one level');
  await press('Escape');
  assert.equal(menu.isOpen(), false);
  assert.equal(doc.activeElement, trigger);
});

test('Enter on a submenu item opens the submenu instead of choosing', async () => {
  const { menu, byLabel, press, chosen, doc } = setup();
  menu.open();
  await press('Enter');
  assert.deepEqual(chosen, []);
  assert.equal(doc.activeElement, byLabel('가드'));
  assert.equal(menu.isOpen(), true);
});

test('choosing a radio item moves the checked mark within its menu', async () => {
  const { menu, byLabel, chosen, press } = setup();
  menu.open();
  await press('ArrowRight');
  assert.equal(byLabel('가드').attributes['aria-checked'], 'true');
  assert.equal(byLabel('읽기 전용').attributes['aria-checked'], 'false');
  await byLabel('읽기 전용').click();
  assert.equal(byLabel('읽기 전용').attributes['aria-checked'], 'true');
  assert.equal(byLabel('가드').attributes['aria-checked'], 'false');
  assert.deepEqual(chosen[0], ['ro', true]);
  assert.equal(menu.isOpen(), false);
});

test('the search field filters, hides separators and headings, and shows an empty note', async () => {
  const doc = D.makeDoc();
  const trigger = doc.createElement('button');
  doc.app.appendChild(trigger);
  const models = ['GPT-5.5', 'GPT-5.4', 'GPT-5.4 mini', 'o4 mini'].map((name, i) => ({ id: 'm' + i, label: name, checked: i === 0 }));
  const menu = M.create(doc, { trigger, placement: 'bottom-start', items: [{ type: 'search', placeholder: '모델 검색' }, ...models, { type: 'separator' }, { id: 's', label: '설정', external: true }] });
  menu.mount(doc.app);
  menu.open();
  const input = D.all(menu.panel, (el) => el.tagName === 'INPUT')[0];
  assert.equal(input.attributes.type, 'search');
  assert.ok(input.attributes['aria-label']);
  assert.equal(doc.activeElement, input, 'the search field takes the focus first');
  const visible = () => D.all(menu.panel, (el) => el.attributes['data-role'] === 'menu-item').filter((el) => !el.parent.hidden).map((el) => D.text(el));
  assert.equal(visible().length, 5);
  input.value = 'mini';
  await input.fire('input');
  assert.deepEqual(visible(), ['GPT-5.4 mini', 'o4 mini', '설정'], 'the footer after the last separator is never filtered');
  assert.equal(D.all(menu.panel, (el) => el.attributes.role === 'separator')[0].hidden, false, 'the footer separator stays');
  await input.fire('keydown', { key: 'ArrowDown' });
  assert.equal(D.text(doc.activeElement), 'GPT-5.4 mini', 'down from the field goes to the first match');
  input.value = 'zzz';
  await input.fire('input');
  assert.deepEqual(visible(), ['설정']);
  assert.equal(D.all(menu.panel, (el) => el.className === 'ui-menu-empty')[0].hidden, false);
  input.value = '';
  await input.fire('input');
  assert.equal(visible().length, 5);
  // Enter in the field chooses the first match.
  input.value = 'o4';
  await input.fire('input');
  input.focus();
  await input.fire('keydown', { key: 'Enter' });
  assert.equal(menu.isOpen(), false);
  // Reopening clears the filter.
  menu.open();
  assert.equal(input.value, '');
  assert.equal(visible().length, 5);
});

test('a switch item toggles in place without closing the menu', async () => {
  const chosen = [];
  const { menu, byLabel, press } = setup({
    items: [{ type: 'switch', id: 'fast', label: '빠른 모드', checked: false, onChange: (on) => chosen.push(on) }, { id: 'x', label: '다른 것' }],
  });
  menu.open();
  const row = byLabel('빠른 모드');
  assert.equal(row.attributes.role, 'menuitemcheckbox');
  assert.equal(row.attributes['aria-checked'], 'false');
  await press('Enter');
  assert.equal(row.attributes['aria-checked'], 'true');
  assert.ok(row.children.some((c) => c.className === 'ui-switch is-on'));
  assert.equal(menu.isOpen(), true);
  await row.click();
  assert.equal(row.attributes['aria-checked'], 'false');
  assert.deepEqual(chosen, [true, false]);
});

test('a checkbox item toggles; a keepOpen item stays open', async () => {
  const { menu, byLabel } = setup({
    items: [{ id: 'a', label: '자세히', role: 'checkbox', checked: false }, { id: 'b', label: '그대로', keepOpen: true }],
  });
  menu.open();
  assert.equal(byLabel('자세히').attributes.role, 'menuitemcheckbox');
  await byLabel('그대로').click();
  assert.equal(menu.isOpen(), true);
  await byLabel('자세히').click();
  assert.equal(byLabel('자세히').attributes['aria-checked'], 'true');
  assert.equal(menu.isOpen(), false);
});

test('an outside press closes the menu; a press inside or on the trigger does not', async () => {
  const { menu, doc, outside, trigger, byLabel } = setup();
  menu.open();
  await doc.fire('pointerdown', { target: byLabel('삭제') });
  await doc.fire('pointerdown', { target: trigger });
  assert.equal(menu.isOpen(), true);
  await doc.fire('pointerdown', { target: outside });
  assert.equal(menu.isOpen(), false);
  assert.equal(trigger.attributes['aria-expanded'], 'false');
  await doc.fire('pointerdown', { target: outside }); // closed: nothing happens
});

test('Tab closes the menu and returns the focus to the trigger', async () => {
  const { menu, doc, trigger, press } = setup();
  menu.open();
  await press('Tab');
  assert.equal(menu.isOpen(), false);
  assert.equal(doc.activeElement, trigger);
});

test('onClose runs when the menu closes; setItems rebuilds the entries', async () => {
  let closed = 0;
  const { menu, entries } = setup({ onClose: () => { closed += 1; } });
  menu.open(); menu.close();
  assert.equal(closed, 1);
  menu.setItems([{ id: 'only', label: '하나' }]);
  assert.equal(entries(menu.panel).length, 1);
  menu.open();
  assert.equal(menu.isOpen(), true);
});

test('with the popover API the panel is a manual popover and is shown through it', () => {
  D.Element.prototype.showPopover = function () { this.popoverOpen = true; };
  D.Element.prototype.hidePopover = function () { this.popoverOpen = false; };
  try {
    const { menu, trigger } = setup();
    assert.equal(menu.panel.attributes.popover, 'manual');
    assert.equal(menu.panel.hidden, false, 'the UA stylesheet hides it, not the hidden attribute');
    menu.open();
    assert.equal(menu.panel.popoverOpen, true);
    menu.close();
    assert.equal(menu.panel.popoverOpen, false);
    assert.equal(trigger.attributes['aria-expanded'], 'false');
  } finally {
    delete D.Element.prototype.showPopover;
    delete D.Element.prototype.hidePopover;
  }
});

test('anchor positioning is used when the engine has it, with the placement recorded', () => {
  const win = { CSS: { supports: (name) => name === 'anchor-name' }, innerWidth: 1000, innerHeight: 800 };
  const { menu, trigger } = setup({ win, placement: 'top-end' });
  menu.open();
  assert.equal(menu.panel.attributes['data-anchored'], 'true');
  assert.equal(menu.panel.attributes['data-placement'], 'top-end');
  assert.ok(trigger.style['anchor-name'].startsWith('--ui-menu-'));
  assert.equal(menu.panel.style['position-anchor'], trigger.style['anchor-name']);
});

test('render draws a menu open in place with one submenu shown', () => {
  const doc = D.makeDoc();
  const panel = M.render(doc, items(), { openSubmenu: 'perm' });
  assert.ok(panel.className.includes('ui-menu--static'));
  assert.equal(panel.attributes.role, 'menu');
  assert.equal(panel.hidden, false);
  assert.equal(D.byRole(panel, 'menu-sub')[0].hidden, false);
  const closed = M.render(doc, items());
  assert.equal(D.byRole(closed, 'menu-sub')[0].hidden, true);
});

test('every string goes through textContent: markup in a label stays text', () => {
  const doc = D.makeDoc();
  const panel = M.render(doc, [{ id: 'x', label: '<img src=x onerror=alert(1)>' }]);
  assert.equal(D.text(panel), '<img src=x onerror=alert(1)>');
});

// ---- what the composer needs of the menu (docs/CEF_UI_OVERHAUL.md 6.1) ----------------------------------------

test('entries and panels can carry their own data-role and attributes', () => {
  const doc = D.makeDoc();
  const trigger = doc.createElement('button');
  doc.app.appendChild(trigger);
  const menu = M.create(doc, { trigger, dataRole: 'plus-menu', label: '추가', items: [
    { id: 'perm', label: '권한', dataRole: 'perm-entry', attrs: { 'data-mode': 'guard' }, submenuRole: 'perm-panel', submenu: [
      { id: 'ro', label: '읽기 전용', role: 'radio', checked: false, dataRole: 'perm-mode', attrs: { 'data-mode': 'read-only', title: '설명' } },
    ] },
    { id: 'plain', label: '보통' },
  ] });
  menu.mount(doc.app);
  assert.equal(menu.panel.attributes['data-role'], 'plus-menu');
  const entry = D.one(doc.app, 'perm-entry');
  assert.equal(entry.attributes['data-mode'], 'guard');
  assert.equal(entry.attributes['data-id'], 'perm');
  assert.equal(entry.attributes.role, 'menuitem');
  const sub = D.one(doc.app, 'perm-panel');
  assert.equal(sub.attributes.role, 'menu');
  assert.equal(sub.parent, entry.parent);
  const mode = D.one(doc.app, 'perm-mode');
  assert.equal(mode.attributes.title, '설명');
  assert.equal(mode.attributes['data-mode'], 'read-only');
  assert.equal(mode.attributes.role, 'menuitemradio');
  assert.equal(D.byRole(doc.app, 'menu-item').length, 1, 'entries without a role of their own keep the common one');
  assert.equal(D.byRole(doc.app, 'menu').length, 0);
  assert.equal(D.byRole(doc.app, 'menu-sub').length, 0);
});

test('the menu is closed before the action of an entry runs, so the action can move the focus and keep it', async () => {
  const doc = D.makeDoc();
  const trigger = doc.createElement('button');
  const elsewhere = doc.createElement('button');
  doc.app.appendChild(trigger);
  doc.app.appendChild(elsewhere);
  const seen = [];
  const menu = M.create(doc, { trigger, onSelect: () => seen.push('menu:' + menu.isOpen()), items: [
    { id: 'go', label: '창 열기', onSelect: () => { seen.push('item:' + menu.isOpen()); elsewhere.focus(); } },
    { id: 'stay', label: '열어 둠', keepOpen: true, onSelect: () => seen.push('keep:' + menu.isOpen()) },
  ] });
  menu.mount(doc.app);
  menu.open();
  await D.all(menu.panel, (el) => el.attributes['data-id'] === 'stay')[0].click();
  assert.deepEqual(seen, ['keep:true', 'menu:true']);
  await D.all(menu.panel, (el) => el.attributes['data-id'] === 'go')[0].click();
  assert.deepEqual(seen.slice(2), ['item:false', 'menu:false']);
  assert.equal(doc.activeElement, elsewhere, 'the focus the action set is not taken back by the trigger');
});

test('anyOpen tells whether a menu of the document is open', () => {
  const a = setup();
  const b = setup();
  assert.equal(M.anyOpen(a.doc), false);
  a.menu.open();
  assert.equal(M.anyOpen(a.doc), true);
  assert.equal(M.anyOpen(b.doc), false, 'another document is not counted');
  a.menu.open();
  a.menu.close();
  assert.equal(M.anyOpen(a.doc), false);
  a.menu.close();
  assert.equal(M.anyOpen(a.doc), false, 'closing twice does not go below zero');
  a.menu.open();
  a.menu.setItems([{ id: 'x', label: '새 항목' }]);
  assert.equal(M.anyOpen(a.doc), false, 'a rebuilt menu is closed');
});

test('a menu that opens puts the focus on the radio entry that is chosen; with a search field, on the field', () => {
  const doc = D.makeDoc();
  const trigger = doc.createElement('button');
  doc.app.appendChild(trigger);
  const models = ['하나', '둘', '셋'].map((label, index) => ({ id: 'm' + index, label, role: 'radio', checked: index === 1 }));
  const menu = M.create(doc, { trigger, items: models });
  menu.mount(doc.app);
  menu.open();
  assert.equal(doc.activeElement.attributes['data-id'], 'm1');
  menu.close();
  menu.setItems([{ type: 'search', placeholder: '찾기' }, ...models]);
  menu.open();
  assert.equal(doc.activeElement.attributes['data-role'], 'menu-search');
  menu.close();
  menu.setItems(models.map((item) => ({ ...item, checked: false })));
  menu.open();
  assert.equal(doc.activeElement.attributes['data-id'], 'm0', 'nothing chosen: the first entry');
});

test('setItems keeps the panel where it was mounted', () => {
  const { menu, doc } = setup();
  const before = menu.panel;
  const at = doc.app.children.indexOf(before);
  menu.setItems([{ id: 'only', label: '하나' }]);
  assert.notEqual(menu.panel, before);
  assert.equal(menu.panel.parent, doc.app);
  assert.equal(doc.app.children.indexOf(menu.panel), at);
  assert.equal(before.parent, null);
  // a DOM that names the parent parentNode (a real one) is served as well
  const realish = D.makeDoc();
  const trigger = realish.createElement('button');
  const home = realish.createElement('div');
  home.appendChild(trigger);
  Object.defineProperty(trigger, 'parentNode', { get() { return this.parent; } });
  const other = M.create(realish, { trigger, items: [{ id: 'a', label: '가' }] });
  other.mount();
  assert.equal(other.panel.parent, home, 'mounted next to its trigger');
});

test('a submenu with no room on either side lies over its parent; with room on the left it flips', async () => {
  const box = (left, width) => () => ({ left, right: left + width, width, top: 0, bottom: 32, height: 32 });
  const run = async (innerWidth, cellLeft) => {
    const s = setup({ win: { innerWidth, innerHeight: 800 } });
    const perm = s.byLabel('권한');
    const sub = D.byRole(s.menu.panel, 'menu-sub')[0];
    perm.parent.getBoundingClientRect = box(cellLeft, 248);
    sub.getBoundingClientRect = box(0, 248);
    s.menu.open();
    await s.press('ArrowRight');
    return sub.className;
  };
  assert.equal((await run(1280, 100)).includes('is-'), false, 'room on the right: beside the parent');
  assert.match(await run(700, 400), /is-flipped/);
  assert.match(await run(400, 20), /is-stacked/);
  assert.doesNotMatch(await run(400, 20), /is-flipped/);
});
