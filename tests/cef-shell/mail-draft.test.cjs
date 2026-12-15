'use strict';
// A finished answer's gmail-draft card can be saved as a local, unsent .eml file, only on a click.
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const DP = require(path.join(__dirname, '..', '..', 'cef-host', 'extension', 'draft-preview.js'));

const mail = (data) => DP.mailDraft(data);
const eml = (data) => { const r = mail(data); assert.equal(r.ok, true, r.reason); return DP.toEml(r.draft); };
const split = (text) => { const i = text.indexOf('\r\n\r\n'); return { head: text.slice(0, i), body: text.slice(i + 4) }; };
const unfold = (head) => head.replace(/\r\n(?=[ \t])/g, '');
const card = (data, doc = D.makeDoc()) => DP.fromFence(doc, 'gmail-draft', JSON.stringify(data), true);
const decodeWords = (s) => s.replace(/=\?UTF-8\?B\?([^?]*)\?=\s*/g, (_, b) => Buffer.from(b, 'base64').toString('utf8'));

function saveWin() {
  const saved = { urls: [], revoked: [], timers: [] };
  return {
    saved,
    win: {
      Blob,
      URL: { createObjectURL: (b) => { saved.urls.push(b); return 'blob:naru/2'; }, revokeObjectURL: (u) => saved.revoked.push(u) },
      setTimeout: (fn, ms) => { saved.timers.push([fn, ms]); },
    },
  };
}

test('the action exists only for a closed gmail-draft fence; confirmation previews and other drafts stay inert', () => {
  const data = { to: 'a@example.test', body: 'x' };
  assert.equal(D.byRole(card(data), 'mail-download').length, 1);
  assert.equal(D.byRole(DP.create(D.makeDoc(), { type: 'gmail-draft', data, raw: '{}' }), 'mail-actions').length, 0);
  assert.equal(D.byRole(DP.create(D.makeDoc(), { type: 'gmail-draft', data, raw: '{}', closed: true, actions: true }), 'mail-actions').length, 0);
  assert.equal(DP.fromFence(D.makeDoc(), 'gmail-draft', JSON.stringify(data), false), null);
  for (const type of ['imessage-draft', 'slack-message-draft', 'x-tweet-draft', 'calendar-event-draft']) {
    const other = DP.fromFence(D.makeDoc(), type, JSON.stringify({ to: 'a@example.test', text: 'x', body: 'x', title: 't', start: '2026-11-21' }), true);
    assert.equal(D.byRole(other, 'mail-actions').length, 0, type);
  }
});

test('nothing is downloaded until the click; the click saves one message/rfc822 blob through a temporary link', async () => {
  const doc = D.makeDoc();
  const { win, saved } = saveWin();
  doc.defaultView = win;
  const root = card({ to: '팀 <team@example.test>', subject: '회의 시간 확인', body: '안녕하세요' }, doc);
  assert.equal(saved.urls.length, 0);
  assert.equal(doc.body.children.length, 0);
  const links = [];
  const append = doc.body.appendChild.bind(doc.body);
  doc.body.appendChild = (n) => { links.push(n); return append(n); };
  let clicked = 0;
  const create = doc.createElement;
  doc.createElement = (tag) => { const n = create(tag); if (tag === 'a') n.click = () => { clicked += 1; }; return n; };
  const btn = D.one(root, 'mail-download');
  assert.equal(btn.textContent, '메일 초안 파일(.eml) 저장');
  await btn.click();
  assert.equal(saved.urls.length, 1);
  assert.equal(saved.urls[0].type, 'message/rfc822');
  assert.equal(links.length, 1);
  assert.equal(links[0].download, '회의 시간 확인.eml');
  assert.equal(links[0].href, 'blob:naru/2');
  assert.equal(clicked, 1);
  assert.equal(doc.body.children.length, 0);
  assert.equal(saved.timers[0][1], 30000);
  saved.timers[0][0]();
  assert.deepEqual(saved.revoked, ['blob:naru/2']);
  assert.ok((await saved.urls[0].text()).startsWith('X-Unsent: 1\r\n'));
  assert.match(D.one(root, 'mail-download-status').textContent, /다운로드를 요청했습니다/);
});

test('a missing save API is reported, not thrown', async () => {
  const doc = D.makeDoc();
  doc.defaultView = {};
  const root = card({ body: 'x' }, doc);
  await D.one(root, 'mail-download').click();
  assert.match(D.one(root, 'mail-download-status').textContent, /저장할 수 없습니다/);
});

test('the message is an unsent plain-text MIME draft with stable CRLF and no invented headers', () => {
  const text = eml({ to: ['a@example.test', 'b@example.test'], cc: 'c@example.test', bcc: 'd@example.test', subject: 'Hello', body: 'line1\nline2\r\nline3' });
  const { head, body } = split(text);
  assert.deepEqual(head.split('\r\n'), [
    'X-Unsent: 1', 'To: a@example.test,', ' b@example.test', 'Cc: c@example.test', 'Bcc: d@example.test', 'Subject: Hello',
    'MIME-Version: 1.0', 'Content-Type: text/plain; charset=UTF-8', 'Content-Transfer-Encoding: base64',
  ]);
  assert.ok(!/^(From|Sender|Date|Message-ID|Reply-To):/im.test(head));
  assert.equal(Buffer.from(body.replace(/\r\n/g, ''), 'base64').toString('utf8'), 'line1\r\nline2\r\nline3');
  assert.ok(text.endsWith('\r\n') && !/\r(?!\n)/.test(text) && !/(^|[^\r])\n/.test(text));
  assert.equal(text, eml({ to: ['a@example.test', 'b@example.test'], cc: 'c@example.test', bcc: 'd@example.test', subject: 'Hello', body: 'line1\nline2\r\nline3' }));
});

test('Unicode subject, display name and body survive; encoded words and base64 lines are bounded', () => {
  const subject = '가'.repeat(60) + '😀'.repeat(10) + ' 끝';
  const name = '김철수 ' + '나'.repeat(40);
  const body = '한글 본문 😀\n' + '가나다 '.repeat(400);
  const text = eml({ to: `${name} <kim@example.test>`, subject, body });
  const { head, body: b } = split(text);
  assert.ok(/^[\x00-\x7f]*$/.test(head));
  for (const line of head.split('\r\n')) assert.ok(line.length <= 78, line);
  const words = head.match(/=\?UTF-8\?B\?[^?]*\?=/g);
  assert.ok(words.every((w) => w.length <= 75));
  const un = unfold(head);
  assert.equal(decodeWords(un.split('Subject: ')[1].split('\r\n')[0]), subject);
  assert.equal(decodeWords(un.match(/To: (.*) <kim@example\.test>/)[1]), name);
  const lines = b.split('\r\n');
  assert.equal(lines.pop(), '');
  assert.ok(lines.every((l) => l.length <= 76 && /^[A-Za-z0-9+/=]+$/.test(l)));
  assert.equal(Buffer.from(lines.join(''), 'base64').toString('utf8'), body.replace(/\n/g, '\r\n'));
});

test('a plain ASCII display name is quoted; a bare list is split on commas', () => {
  const text = eml({ to: 'Kim Lee <kim@example.test>, plain@example.test' });
  assert.ok(text.includes('To: "Kim Lee" <kim@example.test>,\r\n plain@example.test\r\n'));
});

test('partial drafts: body-only, subject-only, recipients-only; empty ones are refused with a reason', () => {
  const bodyOnly = split(eml({ body: '안녕' }));
  assert.ok(!/^(To|Cc|Bcc|Subject):/m.test(bodyOnly.head));
  assert.equal(Buffer.from(bodyOnly.body.replace(/\r\n/g, ''), 'base64').toString('utf8'), '안녕');
  assert.equal(split(eml({ subject: 'S' })).body, '');
  assert.ok(eml({ to: 'a@example.test' }).includes('To: a@example.test\r\n'));
  assert.equal(eml({ to: 'a@example.test', body: '  ', subject: '' }).includes('Subject'), false);
  for (const data of [{}, { to: [], body: '' }, { body: '   ' }, { description: 'x' }]) {
    const r = mail(data);
    assert.equal(r.ok, false, JSON.stringify(data));
    assert.ok(r.reason);
  }
  const root = card({ body: '   ' });
  assert.equal(root, null);
});

test('aliases already accepted by the preview are used', () => {
  const text = eml({ recipients: ['a@example.test'], title: '제목', text: '본문' });
  assert.ok(text.includes('To: a@example.test\r\n'));
  assert.ok(text.includes('Subject: =?UTF-8?B?'));
  assert.ok(eml({ recipient: 'b@example.test', message: 'x' }).includes('To: b@example.test'));
});

test('recipient and header injection is refused, never silently dropped', () => {
  const bad = [
    { to: 'a@example.test\r\nBcc: evil@example.test' },
    { to: ['a@example.test', 'b@example.test\nX: y'] },
    { to: 'a@example.test\u2028b@example.test' },
    { cc: 'a@example.test, ' },
    { to: ['a@example.test', ''] },
    { to: 'a@example.test, not-an-address' },
    { to: 'a@b' },
    { to: '@example.test' },
    { to: 'a b@example.test' },
    { to: 'a@exa mple.test' },
    { to: '"a,b"@example.test' },
    { to: 'a@example.test>, <b@example.test' },
    { to: 'Kim "Boss" <a@example.test>' },
    { to: 'Kim (x) <a@example.test>' },
    { to: 'k@x <a@example.test>' },
    { to: 'Kim <a@example.test> trailing' },
    { to: 'a@例え.テスト' },
    { to: 'a@example..test' },
    { to: 'a@-example.test' },
    { to: 123 },
    { to: ['a@example.test', 5] },
    { to: { x: 'a@example.test' } },
    { bcc: 'ok@example.test\rCc: x@example.test' },
    { to: 'a@example.test', subject: 'Hi\r\nBcc: evil@example.test' },
    { to: 'a@example.test', subject: 'Hi\nthere' },
    { to: 'a@example.test', subject: 'bad\u0000' },
    { to: 'a@example.test', subject: 'bidi \u202e' },
    { to: 'a@example.test', subject: ['a'] },
    { to: 'a@example.test', subject: 'x'.repeat(301) },
    { to: Array.from({ length: 101 }, (_, i) => `u${i}@example.test`) },
    { to: 'a@example.test', body: { x: 1 } },
  ];
  for (const data of bad) {
    const r = mail(data);
    assert.equal(r.ok, false, JSON.stringify(data));
    assert.ok(r.reason);
  }
  assert.equal(mail([]).ok, false);
  assert.equal(mail(null).ok, false);
  const root = card({ to: 'a@example.test\r\nBcc: evil@example.test', body: 'x' });
  assert.equal(D.byRole(root, 'mail-download').length, 0);
  assert.match(D.one(root, 'mail-download-unavailable').textContent, /저장할 수 없습니다/);
});

test('an injected-looking body or subject cannot become a header: it is base64 or encoded', () => {
  const text = eml({ to: 'a@example.test', subject: 'RE: =?x?q?y?= tricks', body: 'x\r\nBcc: evil@example.test\r\n\r\nX-Unsent: 0' });
  const { head } = split(text);
  assert.equal(head.split('\r\n').filter((l) => /^Bcc:/i.test(l)).length, 0);
  assert.ok(head.includes('Subject: =?UTF-8?B?'));
  assert.ok(!text.includes('evil@example.test'));
  assert.equal(head.split('\r\n').filter((l) => /^X-Unsent:/i.test(l)).length, 1);
});

test('lone surrogates in the body become U+FFFD; NUL is dropped; an oversized body is refused', () => {
  const text = eml({ body: 'a\ud800b\u0000c' });
  assert.equal(Buffer.from(split(text).body.replace(/\r\n/g, ''), 'base64').toString('utf8'), 'a�bc');
  assert.equal(mail({ body: 'x'.repeat(DP.MAX_BYTES + 1) }).ok, false);
});

test('the file name is the safe subject, or a fixed fallback; a Bcc is announced on the card', () => {
  const name = (subject) => mail({ to: 'a@example.test', subject }).draft.fileName;
  assert.equal(name('점심: 팀/회의?'), '점심 팀 회의.eml');
  assert.equal(name('CON'), '메일 초안.eml');
  assert.equal(name('...'), '메일 초안.eml');
  assert.equal(name(undefined), '메일 초안.eml');
  assert.equal(name('a\\b|c"d<e>'), 'a b c d e.eml');
  assert.ok(Array.from(name('가'.repeat(200))).length <= 60 + '.eml'.length);
  assert.equal(mail({ to: 'a@example.test' }).draft.hasBcc, false);
  const withBcc = card({ to: 'a@example.test', bcc: 'b@example.test' });
  assert.match(D.one(withBcc, 'mail-download-status').textContent, /숨은 참조/);
  assert.doesNotMatch(D.one(card({ to: 'a@example.test' }), 'mail-download-status').textContent, /숨은 참조/);
});
