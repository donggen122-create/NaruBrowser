'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const { mountNewTab } = require('../../cef-host/extension/newtab-fast.js');
const D = require('./fake-dom.cjs');
const Suggestions = require('../../cef-host/extension/newtab-suggestions.js');
const TopSites = require('../../cef-host/extension/newtab-top-sites.js');

test('fast new tab separates input modes and local search from the submit form', async (t) => {
  const doc = D.makeDoc();
  const win = D.fakeWin();
  const chrome = { storage: { local: { async get() { return { 'naru.newtab.defaultMode': 'ask' }; } } } };
  const page = mountNewTab(doc, win, chrome);
  t.after(() => page.destroy());
  await Promise.resolve();

  const main = D.one(doc.app, 'start-main');
  const form = D.one(main, 'start-form');
  const input = D.one(form, 'start-input');
  const submit = D.one(form, 'start-submit');
  const local = D.one(main, 'open-local-search');
  const [web, ask] = D.all(local.parentNode, (el) => el.getAttribute('data-mode') !== null);

  assert.deepEqual([web.textContent, ask.textContent, D.text(local)], ['웹 검색', 'AI 질문', '내 기록 검색']);
  assert.equal(form.contains(local), false);
  assert.equal(form.contains(web), false);
  assert.equal(form.contains(ask), false);
  assert.equal(form.parentNode, D.one(main, 'start-suggest-list').parentNode);
  assert.equal(web.getAttribute('aria-pressed'), 'false');
  assert.equal(ask.getAttribute('aria-pressed'), 'true');
  assert.equal(submit.textContent, '묻기');

  input.value = '나루';
  await web.click();
  assert.equal(web.getAttribute('aria-pressed'), 'true');
  assert.equal(ask.getAttribute('aria-pressed'), 'false');
  assert.equal(submit.textContent, '이동');
  assert.equal(input.value, '나루');
  assert.equal(doc.activeElement, input);

  await ask.click();
  assert.equal(submit.textContent, '묻기');
  assert.equal(input.value, '나루');
  assert.equal(doc.activeElement, input);
});

test('new tab display settings keep the switches in the popup and leave the site list on the page', async (t) => {
  const doc = D.makeDoc();
  const win = D.fakeWin();
  const writes = [];
  const chrome = {
    tabs: { async getCurrent() { return { incognito: false }; } },
    storage: { local: { async get() { return {}; }, async set(entry) { writes.push(entry); } } },
    history: { async search() { return []; }, async getVisits() { return []; } },
  };
  const page = mountNewTab(doc, win, chrome);
  t.after(() => page.destroy());
  await new Promise(resolve => setImmediate(resolve));
  const trigger = D.one(doc.app, 'start-options-button');
  const [popup] = D.all(doc.app, el => el.getAttribute('id') === trigger.getAttribute('popovertarget'));
  assert.equal(popup.getAttribute('popover'), 'auto');
  assert.equal(popup.contains(D.one(doc.app, 'start-top-sites-list')), false);
  const suggest = D.one(popup, 'start-suggest-toggle');
  const sites = D.one(popup, 'start-top-sites-toggle');
  for (const toggle of [suggest, sites]) {
    assert.equal(toggle.hidden, false);
    assert.equal(toggle.getAttribute('aria-pressed'), 'true');
    toggle.focus();
    await toggle.click();
    assert.equal(toggle.getAttribute('aria-pressed'), 'false');
    assert.equal(doc.activeElement, toggle);
  }
  assert.deepEqual(writes, [{ [Suggestions.PREF_KEY]: false }, { [TopSites.PREF_KEY]: false }]);
  const [ask] = D.all(doc.app, el => el.getAttribute('data-mode') === 'ask');
  await ask.click();
  assert.equal(suggest.hidden, true);
  assert.equal(sites.hidden, false);
});

test('fast new tab gives Alt+Enter to the selected suggestion before searching the typed text', async (t) => {
  const doc = D.makeDoc();
  const win = D.fakeWin();
  const bookmarkedUrl = 'https://naru.example/docs';
  const searchUrl = 'https://search.example/?q=naru';
  const chrome = {
    tabs: { async getCurrent() { return { incognito: false }; } },
    bookmarks: { async search() { return [{ id: '1', title: 'Naru docs', url: bookmarkedUrl }]; } },
  };
  const searched = [];
  const navigated = [];
  const api = {
    async newtabSearch({ text }) {
      searched.push(text);
      return { ok: true, url: searchUrl };
    },
    async newtabNavigate(target) {
      navigated.push(target);
      return { ok: true };
    },
  };
  const page = mountNewTab(doc, win, chrome, api);
  t.after(() => page.destroy());
  const flush = () => new Promise((resolve) => setImmediate(resolve));
  await flush();

  const { input } = page;
  const altEnter = () => input.fire('keydown', {
    key: 'Enter', altKey: true, defaultPrevented: false,
    preventDefault() { this.defaultPrevented = true; },
  });
  input.value = 'naru';
  await input.fire('compositionstart');
  assert.equal((await altEnter()).defaultPrevented, false);
  assert.deepEqual(searched, []);
  assert.deepEqual(navigated, []);
  await input.fire('compositionend');
  win.runTimers();
  await flush();
  await input.fire('keydown', { key: 'ArrowDown' });
  assert.equal(D.one(doc.app, 'start-suggest-option').getAttribute('aria-selected'), 'true');

  assert.equal((await altEnter()).defaultPrevented, true);
  assert.deepEqual(searched, []);
  assert.deepEqual(navigated, [{ input: bookmarkedUrl, disposition: 'beside' }]);

  assert.equal((await altEnter()).defaultPrevented, true);
  await flush();
  assert.deepEqual(searched, ['naru']);
  assert.deepEqual(navigated, [
    { input: bookmarkedUrl, disposition: 'beside' },
    { input: searchUrl, disposition: 'beside' },
  ]);
});
