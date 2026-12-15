'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');

const AudibleSync = require(path.join(__dirname, '..', '..', 'cef-host', 'extension', 'tab-audible-sync.js'));

test('collectAudibleUrls filters out incognito, silent, and non-http(s) URLs and sorts unique values', () => {
  const urls = AudibleSync.collectAudibleUrls([
    { id: 1, audible: true, incognito: true, url: 'https://secret.example/video' },
    { id: 2, audible: false, incognito: false, url: 'https://muted.example/song' },
    { id: 3, audible: true, incognito: false, url: 'chrome://settings' },
    { id: 4, audible: true, incognito: false, url: 'https://zeta.example/stream' },
    { id: 5, audible: true, incognito: false, url: 'http://alpha.example/radio' },
    { id: 6, audible: true, incognito: false, url: 'https://zeta.example/stream' },
  ]);
  assert.deepEqual(urls, [
    'http://alpha.example/radio',
    'https://zeta.example/stream',
  ]);
});

test('createTabAudibleSync suppresses duplicate payloads and syncs onUpdated and onRemoved', async () => {
  let activeTabs = [
    { id: 10, audible: true, incognito: false, url: 'https://music.example/live' },
  ];
  const updatedListeners = [];
  const removedListeners = [];
  const apiCalls = [];

  const chrome = {
    tabs: {
      query: async () => activeTabs,
      onUpdated: { addListener: (fn) => updatedListeners.push(fn) },
      onRemoved: { addListener: (fn) => removedListeners.push(fn) },
    },
  };

  const ctrl = AudibleSync.createTabAudibleSync({
    chrome,
    debounceMs: 0,
    api: async (method, urlPath, body) => {
      apiCalls.push({ method, urlPath, body });
      return { ok: true };
    },
  });

  ctrl.install();
  await new Promise((r) => setImmediate(r));
  assert.equal(apiCalls.length, 1);
  assert.deepEqual(apiCalls[0], {
    method: 'POST',
    urlPath: '/v1/audible-sync',
    body: { urls: ['https://music.example/live'] },
  });

  // Duplicate flush with identical URLs should not issue a second request
  const repeat = await ctrl.flush();
  assert.equal(repeat.sent, false);
  assert.equal(apiCalls.length, 1);

  // Removing the tracked audible tab triggers re-sync with empty list
  activeTabs = [];
  assert.equal(removedListeners.length, 1);
  removedListeners[0](10);
  await new Promise((r) => setImmediate(r));
  assert.equal(apiCalls.length, 2);
  assert.deepEqual(apiCalls[1].body, { urls: [] });

  // Updating another tab's audible state re-syncs
  activeTabs = [{ id: 22, audible: true, incognito: false, url: 'https://podcast.example/ep1' }];
  updatedListeners[0](22, { audible: true }, { id: 22, incognito: false });
  await new Promise((r) => setImmediate(r));
  assert.equal(apiCalls.length, 3);
  assert.deepEqual(apiCalls[2].body, { urls: ['https://podcast.example/ep1'] });
});
