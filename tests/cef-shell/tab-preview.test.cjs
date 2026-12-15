'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const D = require('./fake-dom.cjs');
const P = require('../../cef-host/extension/tab-preview.js');

const settled = () => new Promise((resolve) => setImmediate(resolve));

function track(kind, surface) {
  const listeners = new Set();
  return {
    kind, stopped: 0,
    getSettings: () => (surface === undefined ? {} : { displaySurface: surface }),
    stop() { this.stopped += 1; },
    addEventListener(name, fn) { if (name === 'ended') listeners.add(fn); },
    removeEventListener(name, fn) { listeners.delete(fn); },
    end() { for (const fn of [...listeners]) fn(); },
    listeners,
  };
}
function streamOf(...tracks) {
  const active = new Set(tracks);
  return { tracks, getTracks: () => [...active], removeTrack: t => active.delete(t),
    getAudioTracks: () => [...active].filter(t => t.kind === 'audio'),
    getVideoTracks: () => [...active].filter(t => t.kind === 'video') };
}

function mount({ pending = false } = {}) {
  const doc = D.makeDoc();
  const winListeners = {};
  const win = {
    addEventListener(name, fn) { (winListeners[name] ||= new Set()).add(fn); },
    removeEventListener(name, fn) { winListeners[name]?.delete(fn); },
    emit(name) { for (const fn of [...(winListeners[name] || [])]) fn(); },
  };
  const calls = [];
  let release;
  const media = {
    getDisplayMedia(constraints) {
      calls.push(constraints);
      return media.next();
    },
    next: () => Promise.resolve(streamOf(track('video', 'browser'))),
  };
  if (pending) media.next = () => new Promise((resolve, reject) => { release = { resolve, reject }; });
  const preview = P.create(doc, { mediaDevices: media, window: win });
  preview.start();
  return { doc, win, winListeners, media, calls, preview, release: () => release, button: D.one(preview.el, 'tab-preview-toggle'), status: D.one(preview.el, 'tab-preview-status'), frame: D.one(preview.el, 'tab-preview-frame') };
}

test('no getDisplayMedia: no preview section, nothing else is affected', () => {
  assert.equal(P.create(D.makeDoc(), { mediaDevices: {} }), null);
});

test('nothing is requested before the click; the click asks for browser tabs only, muted, no self or monitors', async () => {
  const m = mount();
  await settled();
  assert.equal(m.calls.length, 0);
  await m.button.fire('click');
  await settled();
  assert.equal(m.calls.length, 1);
  assert.deepEqual(m.calls[0], P.CONSTRAINTS);
  assert.equal(m.calls[0].audio, false);
  assert.equal(m.calls[0].video.displaySurface, 'browser');
  assert.equal(m.calls[0].monitorTypeSurfaces, 'exclude');
  assert.equal(m.calls[0].selfBrowserSurface, 'exclude');
  assert.equal(m.calls[0].surfaceSwitching, 'exclude');
});

test('a chosen tab is shown in a muted read-only video and ends cleanly on request', async () => {
  const m = mount();
  const stream = streamOf(track('video', 'browser'));
  m.media.next = () => Promise.resolve(stream);
  await m.button.fire('click');
  await settled();
  const video = m.frame.children[0];
  assert.equal(video.tagName, 'VIDEO');
  assert.equal(video.srcObject, stream);
  assert.equal(video.muted, true);
  assert.equal(video.autoplay, true);
  assert.equal(video.controls, false);
  assert.equal(m.frame.hidden, false);
  assert.equal(m.button.textContent, '미리보기 끝내기');
  assert.ok(m.winListeners.pagehide.size === 1);
  await m.button.fire('click');
  assert.equal(stream.tracks[0].stopped, 1);
  assert.equal(video.srcObject, null);
  assert.equal(m.frame.children.length, 0);
  assert.equal(m.frame.hidden, true);
  assert.equal(m.winListeners.pagehide.size, 0);
  assert.equal(stream.tracks[0].listeners.size, 0);
});

test('a stream that is not a browser tab is stopped on all tracks and never shown', async () => {
  for (const surface of ['monitor', 'window', undefined]) {
    const m = mount();
    const tracks = [track('video', surface), track('audio')];
    m.media.next = () => Promise.resolve(streamOf(...tracks));
    await m.button.fire('click');
    await settled();
    assert.deepEqual(tracks.map((t) => t.stopped), [1, 1], String(surface));
    assert.equal(m.frame.children.length, 0);
    assert.equal(m.frame.hidden, true);
    assert.match(m.status.textContent, /브라우저 탭이 아니어서/);
    assert.equal(m.button.disabled, false);
  }
});

test('a stream without any video track is stopped', async () => {
  const m = mount();
  const a = track('audio');
  m.media.next = () => Promise.resolve(streamOf(a));
  await m.button.fire('click');
  await settled();
  assert.equal(a.stopped, 1);
  assert.equal(m.frame.children.length, 0);
});

test('cancelling the picker or an unsupported call leaves the button usable', async () => {
  const m = mount();
  m.media.next = () => Promise.reject(Object.assign(new Error('x'), { name: 'NotAllowedError' }));
  await m.button.fire('click');
  await settled();
  assert.match(m.status.textContent, /취소/);
  assert.equal(m.button.disabled, false);
  m.media.next = () => Promise.reject(new Error('boom'));
  await m.button.fire('click');
  await settled();
  assert.match(m.status.textContent, /시작하지 못했습니다/);
  assert.equal(m.button.disabled, false);
  assert.equal(m.calls.length, 2);
});

test('while the picker is open the button is disabled so a second request cannot start', async () => {
  const m = mount({ pending: true });
  await m.button.fire('click');
  assert.equal(m.button.disabled, true);
  await m.button.fire('click');
  assert.equal(m.calls.length, 1);
});

test('a stream that arrives after stop() is stopped immediately and not shown', async () => {
  const m = mount({ pending: true });
  await m.button.fire('click');
  m.preview.stop();
  const late = streamOf(track('video', 'browser'), track('audio'));
  m.release().resolve(late);
  await settled();
  assert.deepEqual(late.tracks.map((t) => t.stopped), [1, 1]);
  assert.equal(m.frame.children.length, 0);
  assert.equal(m.button.disabled, true); // stopped controller: no new start until start() again
});

test('track ended, pagehide and controller stop all release every track', async () => {
  for (const how of ['ended', 'pagehide', 'stop']) {
    const m = mount();
    const tracks = [track('video', 'browser'), track('audio')];
    m.media.next = () => Promise.resolve(streamOf(...tracks));
    await m.button.fire('click');
    await settled();
    assert.equal(m.frame.children.length, 1, how);
    if (how === 'ended') tracks[0].end();
    else if (how === 'pagehide') m.win.emit('pagehide');
    else m.preview.stop();
    assert.deepEqual(tracks.map((t) => t.stopped), [1, 1], how);
    assert.equal(m.frame.children.length, 0, how);
    assert.equal(m.winListeners.pagehide?.size || 0, 0, how);
  }
});

test('leaving the page while its picker is open stops the arriving stream', async () => {
  const m = mount({pending:true});
  await m.button.fire('click');
  m.win.emit('pagehide');
  const incoming = streamOf(track('video','browser'));
  m.release().resolve(incoming);
  await settled();
  assert.equal(incoming.tracks[0].stopped,1);
  assert.equal(m.frame.children.length,0);
});

test('stop then start again during a pending request: the old stream is dropped, a new click works', async () => {
  const m = mount({ pending: true });
  await m.button.fire('click');
  m.preview.stop();
  m.preview.start();
  const first = streamOf(track('video', 'browser'));
  m.release().resolve(first);
  await settled();
  assert.equal(first.tracks[0].stopped, 1);
  assert.equal(m.frame.children.length, 0);
  m.media.next = () => Promise.resolve(streamOf(track('video', 'browser')));
  await m.button.fire('click');
  await settled();
  assert.equal(m.frame.children.length, 1);
});

// ---- "다른 탭 선택" (switch) ----
async function activeMount(first) {
  const m = mount();
  m.media.next = () => Promise.resolve(first);
  await m.button.fire('click');
  await settled();
  m.sw = D.one(m.preview.el, 'tab-preview-switch');
  return m;
}

test('switch button exists only while a preview is active', async () => {
  const m = mount();
  const sw = D.one(m.preview.el, 'tab-preview-switch');
  assert.equal(sw.hidden, true);
  m.media.next = () => Promise.resolve(streamOf(track('video', 'browser')));
  await m.button.fire('click');
  await settled();
  assert.equal(sw.hidden, false);
  assert.equal(sw.textContent, '다른 탭 선택');
  await m.button.fire('click');
  assert.equal(sw.hidden, true);
});

test('switch: first stays live while pending, cancel keeps it, nothing auto-selected', async () => {
  const first = streamOf(track('video', 'browser'));
  const m = await activeMount(first);
  let pend;
  m.media.next = () => new Promise((resolve, reject) => { pend = { resolve, reject }; });
  await m.sw.fire('click');
  assert.equal(m.calls.length, 2);
  assert.deepEqual(m.calls[1], P.CONSTRAINTS);
  assert.equal(m.sw.disabled, true);
  await m.sw.fire('click');
  assert.equal(m.calls.length, 2);
  assert.equal(first.tracks[0].stopped, 0);
  assert.equal(m.frame.children.length, 1);
  pend.reject(Object.assign(new Error('x'), { name: 'NotAllowedError' }));
  await settled();
  assert.match(m.status.textContent, /취소/);
  assert.equal(first.tracks[0].stopped, 0);
  assert.equal(m.frame.children.length, 1);
  assert.equal(m.sw.disabled, false);
  assert.equal(m.button.textContent, '미리보기 끝내기');
});

test('switch: invalid (monitor) selection is stopped, first kept', async () => {
  const first = streamOf(track('video', 'browser'));
  const m = await activeMount(first);
  const bad = streamOf(track('video', 'monitor'), track('audio'));
  m.media.next = () => Promise.resolve(bad);
  await m.sw.fire('click');
  await settled();
  assert.deepEqual(bad.tracks.map((t) => t.stopped), [1, 1]);
  assert.equal(first.tracks[0].stopped, 0);
  assert.equal(m.frame.children.length, 1);
  assert.match(m.status.textContent, /브라우저 탭이 아니어서/);
});

test('switch: browser-only silent track replaces the first, old tracks and listeners released', async () => {
  const t1 = track('video', 'browser');
  const first = streamOf(t1, track('audio'));
  const m = await activeMount(first);
  assert.equal(first.tracks[1].stopped, 1);
  assert.equal(first.getAudioTracks().length, 0);
  const second = streamOf(track('video', 'browser'));
  m.media.next = () => Promise.resolve(second);
  await m.sw.fire('click');
  await settled();
  assert.deepEqual(first.tracks.map((t) => t.stopped), [1, 1]);
  assert.equal(t1.listeners.size, 0);
  assert.equal(second.tracks[0].stopped, 0);
  assert.equal(m.frame.children.length, 1);
  assert.equal(m.frame.children[0].srcObject, second);
  assert.equal(m.frame.children[0].muted, true);
  assert.equal(m.winListeners.pagehide.size, 1);
  m.preview.stop();
  assert.equal(second.tracks[0].stopped, 1);
  assert.equal(m.winListeners.pagehide.size, 0);
});

test('switch: new stream play() failure keeps the first and stops the new one', async () => {
  const first = streamOf(track('video', 'browser'));
  const m = await activeMount(first);
  const second = streamOf(track('video', 'browser'));
  const realCreate = m.doc.createElement.bind(m.doc);
  m.doc.createElement = (tag) => { const e = realCreate(tag); if (tag === 'video') e.play = () => Promise.reject(new Error('x')); return e; };
  m.media.next = () => Promise.resolve(second);
  await m.sw.fire('click');
  await settled();
  assert.equal(second.tracks[0].stopped, 1);
  assert.equal(first.tracks[0].stopped, 0);
  assert.equal(m.frame.children.length, 1);
  assert.equal(m.frame.children[0].srcObject, first);
});

test('switch: old track ending mid-switch closes it, pending pick still becomes the preview', async () => {
  const first = streamOf(track('video', 'browser'));
  const m = await activeMount(first);
  let pend;
  m.media.next = () => new Promise((resolve, reject) => { pend = { resolve, reject }; });
  await m.sw.fire('click');
  first.tracks[0].end();
  assert.equal(first.tracks[0].stopped, 1);
  assert.equal(m.frame.children.length, 0);
  assert.equal(m.sw.hidden, true);
  const second = streamOf(track('video', 'browser'));
  pend.resolve(second);
  await settled();
  assert.equal(m.frame.children.length, 1);
  assert.equal(m.frame.children[0].srcObject, second);
  assert.equal(m.button.textContent, '미리보기 끝내기');
  assert.equal(m.sw.hidden, false);
});

test('switch: old ends mid-switch then pick is cancelled -> idle, nothing leaked', async () => {
  const first = streamOf(track('video', 'browser'));
  const m = await activeMount(first);
  let pend;
  m.media.next = () => new Promise((resolve, reject) => { pend = { resolve, reject }; });
  await m.sw.fire('click');
  first.tracks[0].end();
  pend.reject(Object.assign(new Error('x'), { name: 'AbortError' }));
  await settled();
  assert.equal(m.button.disabled, false);
  assert.equal(m.button.textContent, '탭 선택해서 미리보기');
  assert.equal(m.winListeners.pagehide.size, 0);
});

test('switch: stop/pagehide/end while the pick is pending release the first and drop the late stream', async () => {
  for (const how of ['stop', 'pagehide', 'end']) {
    const first = streamOf(track('video', 'browser'));
    const m = await activeMount(first);
    let pend;
    m.media.next = () => new Promise((resolve, reject) => { pend = { resolve, reject }; });
    await m.sw.fire('click');
    if (how === 'stop') m.preview.stop();
    else if (how === 'pagehide') m.win.emit('pagehide');
    else await m.button.fire('click');
    assert.equal(first.tracks[0].stopped, 1, how);
    const late = streamOf(track('video', 'browser'));
    pend.resolve(late);
    await settled();
    assert.equal(late.tracks[0].stopped, 1, how);
    assert.equal(m.frame.children.length, 0, how);
    assert.equal(m.winListeners.pagehide?.size || 0, 0, how);
  }
});

test('switch: new tab ending before the swap is dropped, first kept', async () => {
  const first = streamOf(track('video', 'browser'));
  const m = await activeMount(first);
  const second = streamOf(track('video', 'browser'));
  const realCreate = m.doc.createElement.bind(m.doc);
  m.doc.createElement = (tag) => { const e = realCreate(tag); if (tag === 'video') e.play = () => { second.tracks[0].end(); return new Promise(() => {}); }; return e; };
  m.media.next = () => Promise.resolve(second);
  await m.sw.fire('click');
  await settled();
  assert.equal(second.tracks[0].stopped, 1);
  assert.equal(first.tracks[0].stopped, 0);
  assert.equal(m.frame.children[0].srcObject, first);
});

// ---- "작은 창으로 보기" (picture-in-picture) ----
// The fake document owns pictureInPictureElement; each fake video's requestPictureInPicture is controllable.
async function pipMount({ support = true } = {}) {
  const doc = D.makeDoc();
  doc.pictureInPictureElement = null;
  const log = { exits: 0, requests: [] };
  let exitResult = () => Promise.resolve();
  if (support) doc.exitPictureInPicture = () => { log.exits += 1; const r = exitResult(); doc.pictureInPictureElement = null; return r; };
  const realCreate = doc.createElement.bind(doc);
  const nextStreams = [];
  doc.createElement = (tag) => {
    const e = realCreate(tag);
    if (tag === 'video' && support) {
      e.readyState = 4; e.videoWidth = 640; e.videoHeight = 360;
      e.requestPictureInPicture = () => {
        const op = { video: e };
        op.promise = new Promise((resolve, reject) => { op.resolve = () => { doc.pictureInPictureElement = e; e.fire('enterpictureinpicture'); resolve({}); }; op.reject = reject; });
        log.requests.push(op);
        return op.promise;
      };
    }
    return e;
  };
  const media = { getDisplayMedia: () => Promise.resolve(nextStreams.shift() || streamOf(track('video', 'browser'))) };
  const preview = P.create(doc, { mediaDevices: media, window: { addEventListener() {}, removeEventListener() {} } });
  preview.start();
  const m = { doc, log, preview, nextStreams, setExit: (fn) => { exitResult = fn; },
    button: D.one(preview.el, 'tab-preview-toggle'), sw: D.one(preview.el, 'tab-preview-switch'),
    pip: D.one(preview.el, 'tab-preview-pip'), status: D.one(preview.el, 'tab-preview-status'), frame: D.one(preview.el, 'tab-preview-frame') };
  assert.equal(m.pip.hidden, true);
  await m.button.fire('click');
  await settled();
  m.video = m.frame.children[0];
  return m;
}

test('pip: hidden until a tab is shown, Korean toggle, nothing requested automatically', async () => {
  const m = await pipMount();
  assert.equal(m.pip.hidden, false);
  assert.equal(m.pip.textContent, '작은 창으로 보기');
  assert.equal(m.pip.getAttribute('aria-pressed'), 'false');
  assert.equal(m.log.requests.length, 0);
  await m.button.fire('click');
  assert.equal(m.pip.hidden, true);
});

test('pip: click enters, busy while pending, repeated clicks make one request, aria-pressed follows the native state', async () => {
  const m = await pipMount();
  const first = m.pip.fire('click');
  assert.equal(m.log.requests.length, 1);
  assert.equal(m.pip.disabled, true);
  assert.equal(m.pip.textContent, '작은 창 여는 중…');
  await m.pip.fire('click');
  assert.equal(m.log.requests.length, 1);
  m.log.requests[0].resolve();
  await first;
  assert.equal(m.pip.getAttribute('aria-pressed'), 'true');
  assert.equal(m.pip.disabled, false);
  assert.equal(m.pip.textContent, '작은 창으로 보기');
  assert.equal(m.frame.children.length, 1); // preview itself is untouched
  // user closes the floating window natively
  m.doc.pictureInPictureElement = null;
  await m.video.fire('leavepictureinpicture');
  assert.equal(m.pip.getAttribute('aria-pressed'), 'false');
  assert.equal(m.log.exits, 0);
  assert.match(m.status.textContent, /작은 창을 닫았습니다/);
});

test('pip: second click while in the floating window exits it', async () => {
  const m = await pipMount();
  const p = m.pip.fire('click');
  m.log.requests[0].resolve();
  await p;
  await m.pip.fire('click');
  assert.equal(m.log.exits, 1);
  assert.equal(m.pip.getAttribute('aria-pressed'), 'false');
  assert.equal(m.pip.disabled, false);
});

test('pip: failure reports honestly, button usable again; unsupported or not-ready are explained without a request', async () => {
  const m = await pipMount();
  const p = m.pip.fire('click');
  m.log.requests[0].reject(Object.assign(new Error('x'), { name: 'NotAllowedError' }));
  await p;
  assert.match(m.status.textContent, /열지 못했습니다/);
  assert.equal(m.pip.getAttribute('aria-pressed'), 'false');
  assert.equal(m.pip.disabled, false);
  m.video.readyState = 0;
  await m.pip.fire('click');
  assert.equal(m.log.requests.length, 1);
  assert.match(m.status.textContent, /준비되지 않았/);
  const u = await pipMount({ support: false });
  assert.equal(u.pip.disabled, true);
  assert.equal(u.pip.textContent, '작은 창 사용 불가');
  assert.equal(u.frame.children.length, 1);
});

test('pip: ending, replacing or stopping the preview exits only its own floating window', async () => {
  for (const how of ['end', 'stop', 'switch']) {
    const m = await pipMount();
    const p = m.pip.fire('click');
    m.log.requests[0].resolve();
    await p;
    if (how === 'end') await m.button.fire('click');
    else if (how === 'stop') m.preview.stop();
    else { await m.sw.fire('click'); await settled(); }
    assert.equal(m.log.exits, 1, how);
    assert.equal(m.doc.pictureInPictureElement, null, how);
    if (how === 'switch') { assert.equal(m.pip.getAttribute('aria-pressed'), 'false'); assert.equal(m.pip.hidden, false); }
  }
  // an unrelated video in the floating window is never exited
  const m = await pipMount();
  const other = { tagName: 'VIDEO' };
  m.doc.pictureInPictureElement = other;
  await m.button.fire('click');
  assert.equal(m.log.exits, 0);
  assert.equal(m.doc.pictureInPictureElement, other);
});

test('pip: a request resolving after the preview was replaced closes only that old video and does not touch the new one', async () => {
  const m = await pipMount();
  const oldVideo = m.video;
  const p = m.pip.fire('click');
  await m.sw.fire('click'); // replaced while the request is pending
  await settled();
  assert.notEqual(m.frame.children[0], oldVideo);
  m.log.requests[0].resolve(); // late: opens the old video
  await p;
  assert.equal(m.log.exits, 1);
  assert.equal(m.doc.pictureInPictureElement, null);
  assert.equal(m.pip.getAttribute('aria-pressed'), 'false');
  assert.equal(m.pip.disabled, false);
  assert.equal(m.frame.children.length, 1);
  // late leave/enter events of the old video are ignored
  await oldVideo.fire('leavepictureinpicture');
  assert.doesNotMatch(m.status.textContent, /작은 창을 닫았습니다/);
});

// ---- "현재 화면 PNG로 저장" ----
const SAVE_LABEL = '현재 화면 PNG로 저장';
async function saveMount({ toBlob, ready = true, drawThrows = false } = {}) {
  const timers = [];
  const log = { urls: [], revoked: [], drawn: [], clicks: [], canvases: [], types: [] };
  const url = { createObjectURL: (b) => { log.urls.push(b); return 'blob:naru/1'; }, revokeObjectURL: (u) => log.revoked.push(u) };
  const doc = D.makeDoc();
  let n = 0;
  const media = { getDisplayMedia: () => Promise.resolve(streamOf(track('video', 'browser'))) };
  const preview = P.create(doc, { mediaDevices: media, window: { addEventListener() {}, removeEventListener() {} }, url, setTimeout: (fn, ms) => timers.push({ fn, ms }) });
  preview.start();
  const m = { doc, preview, log, timers, button: D.one(preview.el, 'tab-preview-toggle'), sw: D.one(preview.el, 'tab-preview-switch'), save: D.one(preview.el, 'tab-preview-save'), status: D.one(preview.el, 'tab-preview-status'), frame: D.one(preview.el, 'tab-preview-frame') };
  const realCreate = doc.createElement.bind(doc);
  doc.createElement = (tag) => {
    const e = realCreate(tag);
    if (tag === 'canvas') {
      log.canvases.push(e);
      e.getContext = () => ({ drawImage: (...a) => { if (drawThrows) throw new Error('tainted'); log.drawn.push(a); } });
      e.toBlob = (cb, type) => { log.types.push(type); if (toBlob) toBlob(cb); else cb({ size: 1 }); };
    }
    if (tag === 'a') e.click = () => { log.clicks.push({ href: e.href, download: e.download, attached: !!e.parent }); };
    return e;
  };
  await m.button.fire('click');
  await settled();
  m.video = m.frame.children[0];
  if (ready) { m.video.videoWidth = 640; m.video.videoHeight = 360; m.video.readyState = 4; }
  return m;
}

test('save button is Korean, hidden until a tab is shared and again after ending', async () => {
  const doc = D.makeDoc();
  const media = { getDisplayMedia: () => Promise.resolve(streamOf(track('video', 'browser'))) };
  const preview = P.create(doc, { mediaDevices: media, window: { addEventListener() {}, removeEventListener() {} } });
  preview.start();
  const save = D.one(preview.el, 'tab-preview-save');
  assert.equal(save.textContent, SAVE_LABEL);
  assert.equal(save.hidden, true);
  const button = D.one(preview.el, 'tab-preview-toggle');
  await button.fire('click');
  await settled();
  assert.equal(save.hidden, false);
  await button.fire('click');
  assert.equal(save.hidden, true);
});

test('save click: intrinsic-size draw, one PNG encode, anchor download, delayed revoke, stream untouched', async () => {
  const m = await saveMount();
  await m.save.fire('click');
  await settled();
  assert.deepEqual(m.log.drawn, [[m.video, 0, 0, 640, 360]]);
  assert.equal(m.log.canvases.length, 1);
  assert.deepEqual(m.log.types, ['image/png']);
  assert.deepEqual(m.log.clicks, [{ href: 'blob:naru/1', download: 'naru-tab-screenshot.png', attached: true }]);
  assert.equal(m.doc.body.children.length, 0);
  assert.deepEqual(m.log.revoked, []);
  assert.equal(m.timers.length, 1);
  m.timers[0].fn();
  assert.deepEqual(m.log.revoked, ['blob:naru/1']);
  assert.match(m.status.textContent, /PNG 다운로드를 시작했습니다/);
  assert.equal(m.frame.children.length, 1);
  assert.notEqual(m.video.srcObject, null);
  assert.equal(m.save.disabled, false);
});

test('save before the frame is ready only explains', async () => {
  const m = await saveMount({ ready: false });
  await m.save.fire('click');
  assert.equal(m.log.canvases.length, 0);
  assert.match(m.status.textContent, /준비되지 않았/);
});

test('save: failed toBlob or draw reports failure, makes no URL, keeps the stream', async () => {
  for (const how of ['toBlob', 'draw']) {
    const m = await saveMount(how === 'toBlob' ? { toBlob: (cb) => cb(null) } : { drawThrows: true });
    await m.save.fire('click');
    await settled();
    assert.equal(m.log.urls.length, 0, how);
    assert.match(m.status.textContent, /저장하지 못했습니다/, how);
    assert.equal(m.frame.children.length, 1, how);
    assert.equal(m.save.disabled, false, how);
  }
});

test('save: duplicate clicks while encoding make one save; ending the preview mid-encode discards it', async () => {
  for (const how of ['duplicate', 'close']) {
    let done;
    const m = await saveMount({ toBlob: (cb) => { done = () => cb({ size: 1 }); } });
    const first = m.save.fire('click');
    assert.equal(m.save.disabled, true);
    await m.save.fire('click');
    assert.equal(m.log.canvases.length, 1, how);
    if (how === 'close') await m.button.fire('click');
    done();
    await first;
    await settled();
    assert.equal(m.log.urls.length, how === 'duplicate' ? 1 : 0, how);
    assert.equal(m.log.clicks.length, how === 'duplicate' ? 1 : 0, how);
  }
});

test('save: switching to another tab mid-encode discards the stale image', async () => {
  let done;
  const m = await saveMount({ toBlob: (cb) => { done = () => cb({ size: 1 }); } });
  const pending = m.save.fire('click');
  await m.sw.fire('click'); // getDisplayMedia resolves a second tab; it replaces the first while encoding
  await settled();
  assert.equal(m.save.disabled, false);
  const finishOld = done;
  Object.assign(m.frame.children[0], { videoWidth: 640, videoHeight: 360, readyState: 4 });
  const next = m.save.fire('click');
  finishOld();
  await pending;
  assert.equal(m.save.disabled, true);
  assert.equal(m.log.urls.length, 0);
  done();
  await next;
  await settled();
  assert.equal(m.log.urls.length, 1);
  assert.equal(m.log.clicks.length, 1);
  assert.equal(m.frame.children.length, 1);
});
