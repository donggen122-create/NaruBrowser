'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const { createDictation } = require('../../cef-host/extension/dictation.js');
const { makeDoc } = require('./fake-dom.cjs');

function setup({ available = async () => 'available', hasLocal = true, value = '' } = {}) {
  const doc = makeDoc();
  const input = doc.createElement('textarea');
  input.value = value;
  input.selectionEnd = value.length;
  input.setAttribute('maxlength', '40');
  const calls = [];
  const recognizers = [];
  let edits = 0;
  class Recognizer {
    static available(options) { calls.push(['available', options]); return available(); }
    constructor() { recognizers.push(this); this.local = false; }
    start() { calls.push(['start', this.processLocally, this.lang]); this.onstart(); }
    stop() { calls.push(['stop']); }
    abort() { calls.push(['abort']); this.onerror({ error: 'aborted' }); this.onend(); }
  }
  if (hasLocal) Object.defineProperty(Recognizer.prototype, 'processLocally', {
    get() { return this.local; },
    set(value) { this.local = value; },
  });
  const win = { SpeechRecognition: Recognizer, navigator: { language: 'ko-KR' } };
  const view = createDictation(doc, { win, input, onInput: () => { edits += 1; } });
  view.render({ key: 'first', enabled: true });
  function result(recognizer, index, ...phrases) {
    const results = [];
    for (const [at, phrase] of phrases.entries()) {
      results[index + at] = Object.assign([{ transcript: phrase }], { isFinal: true });
    }
    recognizer.onresult({ resultIndex: index, results });
  }
  return { view, input, calls, recognizers, result, edits: () => edits, doc };
}

test('explicit local start and stop put only final speech at the cursor without replacing a draft', async () => {
  const m = setup({ value: '앞 뒤' });
  m.input.selectionStart = 0;
  m.input.selectionEnd = 1;
  assert.deepEqual(m.calls, []);
  await m.view.button.click();
  const [recognizer] = m.recognizers;
  assert.deepEqual(m.calls, [
    ['available', { langs: ['ko-KR'], processLocally: true }],
    ['start', true, 'ko-KR'],
  ]);
  assert.equal(m.view.button.getAttribute('aria-pressed'), 'true');
  recognizer.onresult({ resultIndex: 0, results: [[{ transcript: '중간 결과' }]] });
  m.result(recognizer, 0, '로컬');
  m.result(recognizer, 0, '로컬', '받아쓰기');
  assert.equal(m.input.value, '앞 뒤');
  await m.view.button.click();
  assert.equal(m.calls.at(-1)[0], 'stop');
  recognizer.onend();
  assert.equal(m.input.value, '앞 로컬 받아쓰기 뒤');
  assert.equal(m.doc.activeElement, m.input);
  assert.equal(m.edits(), 1);
  assert.equal(m.view.button.getAttribute('aria-pressed'), 'false');
});

test('never opens a microphone for a remote-only API or an uninstalled language', async () => {
  const old = setup({ hasLocal: false });
  await old.view.button.click();
  assert.deepEqual(old.calls, []);
  assert.match(old.view.status.textContent, /로컬 음성 인식/);
  const missing = setup({ available: async () => 'downloadable' });
  await missing.view.button.click();
  assert.equal(missing.recognizers.length, 0);
  assert.equal(missing.calls.length, 1);
  assert.match(missing.view.status.textContent, /언어/);
});

test('conversation changes, Escape and hidden pages discard stale work', async () => {
  let accept;
  const m = setup({ available: () => new Promise((resolve) => { accept = resolve; }), value: '그대로' });
  const waiting = m.view.button.click();
  m.view.render({ key: 'second', enabled: true });
  accept('available');
  await waiting;
  assert.equal(m.recognizers.length, 0);

  const started = m.view.button.click();
  accept('available');
  await started;
  const [first] = m.recognizers;
  m.result(first, 0, '버릴 글');
  let prevented = false;
  await m.doc.fire('keydown', { key: 'Escape', preventDefault() { prevented = true; } });
  assert.equal(prevented, true);
  assert.equal(m.calls.at(-1)[0], 'abort');

  const again = m.view.button.click();
  accept('available');
  await again;
  const second = m.recognizers[1];
  m.doc.visibilityState = 'hidden';
  await m.doc.fire('visibilitychange');
  m.result(second, 0, '오래된 글');
  second.onend();
  assert.equal(m.input.value, '그대로');
  assert.equal(m.edits(), 0);
});

test('a microphone permission failure does not write the draft', async () => {
  const m = setup();
  await m.view.button.click();
  m.recognizers[0].onerror({ error: 'not-allowed' });
  assert.match(m.view.status.textContent, /마이크 권한/);
  assert.equal(m.input.value, '');
  assert.equal(m.edits(), 0);
});

function actionOf(m) { return m.view.status.children.find((c) => c.attributes['data-role'] === 'dictation-action'); }

test('install click uses the local pack, can be cancelled, and retries after failure', async () => {
  const doc = makeDoc();
  const input = doc.createElement('textarea');
  input.value = '초안'; input.selectionEnd = 2;
  const installs = [];
  const gates = [];
  class Recognizer {
    static available() { return Promise.resolve('downloadable'); }
    static install(options) { installs.push(options); return new Promise((resolve) => gates.push(resolve)); }
  }
  Object.defineProperty(Recognizer.prototype, 'processLocally', { get() { return true; }, set() {} });
  const view = createDictation(doc, { win: { SpeechRecognition: Recognizer, navigator: { language: 'ko-KR' } }, input });
  view.render({ key: 'a', enabled: true });
  await view.button.click();
  assert.deepEqual(installs, [], 'checking never installs');
  const offer = view.status.children.find((c) => c.attributes['data-role'] === 'dictation-action');
  assert.equal(offer.textContent, '언어 팩 설치');

  const first = offer.click();
  assert.equal(view.button.getAttribute('aria-label'), '음성 입력 취소');
  await view.button.click();
  assert.equal(view.status.textContent, '');
  gates[0](true);
  await first;
  assert.equal(view.status.textContent, '');

  await view.button.click();
  const second = view.status.children[0].click();
  gates[1](false);
  await second;
  assert.deepEqual(installs, [{ langs: ['ko-KR'], processLocally: true }, { langs: ['ko-KR'], processLocally: true }]);
  assert.match(view.status.textContent, /설치하지 못했/);
  const retry = view.status.children[0];
  assert.equal(retry.textContent, '설치 다시 시도');
  const third = retry.click();
  gates[2](true);
  await third;
  assert.match(view.status.textContent, /설치했습니다/);
  assert.equal(view.status.children.length, 0);
  assert.equal(input.value, '초안');
});

test('failed or empty capture offers a retry that keeps the draft', async () => {
  const m = setup({ value: '초안' });
  await m.view.button.click();
  m.recognizers[0].onerror({ error: 'network' });
  assert.match(m.view.status.textContent, /완료하지 못했/);
  assert.equal(actionOf(m).textContent, '다시 시도');
  await actionOf(m).click();
  assert.equal(m.recognizers.length, 2);
  assert.equal(m.input.value, '초안');
});
