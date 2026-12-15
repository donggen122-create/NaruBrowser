'use strict';
// A draft code block of a finished assistant answer is drawn as a read-only preview (docs/ASIDE_PERMISSIONS_CONTEXT.md 3.4).
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const ext = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const { renderMarkdown } = require(path.join(ext, 'markdown.js'));
const DP = require(path.join(ext, 'draft-preview.js'));

const fence = (lang, body, close = true) => '```' + lang + '\n' + body + (close ? '\n```' : '');
const draft = (doc, lang, text, closed) => DP.fromFence(doc, lang, text, closed);
const render = (md, on = true) => {
  const doc = D.makeDoc();
  return { doc, el: renderMarkdown(doc, md, { draft: on ? (l, c, closed) => DP.fromFence(doc, l, c, closed) : undefined }) };
};
const fields = (el) => D.byRole(el, 'confirm-field').map((f) => [f.children[0].textContent, f.children[1].textContent]);

test('a closed gmail-draft fence becomes labelled text fields with the raw JSON behind a toggle', () => {
  const json = JSON.stringify({ to: 'kim@example.test', subject: '회의', body: '<script>x</script>\n본문' });
  const { el } = render('앞\n\n' + fence('gmail-draft', json));
  assert.deepEqual(fields(el), [['수신자', 'kim@example.test'], ['제목', '회의'], ['본문', '<script>x</script>\n본문']]);
  assert.equal(D.byRole(el, 'md-code').length, 0);
  assert.equal(D.one(el, 'confirm-raw-json').textContent, json);
  assert.equal(D.one(el, 'confirm-draft-kind').textContent, '메일 초안 · 읽기 전용 미리보기');
});

test('post drafts are labelled 게시글 초안 with a 텍스트 field', () => {
  for (const lang of ['linkedin-post-draft', 'x-tweet-draft']) {
    const { el } = render(fence(lang, '{"text":"안녕"}'));
    assert.deepEqual(fields(el), [['텍스트', '안녕']]);
    assert.equal(D.one(el, 'confirm-draft-kind').textContent, '게시글 초안 · 읽기 전용 미리보기');
  }
});

test('text body export is available only for a completed message or post with a visible body', () => {
  for (const lang of ['imessage-draft', 'linkedin-message-draft', 'slack-message-draft', 'linkedin-post-draft', 'x-tweet-draft']) {
    const data = { text: '기록할 본문\n둘째 줄', to: '받는 사람', extra: '원자료' };
    assert.equal(D.byRole(render(fence(lang, JSON.stringify(data))).el, 'body-download').length, 1);
    assert.equal(D.byRole(DP.create(D.makeDoc(), { type: lang, data, raw: '{}' }), 'body-download').length, 0);
    assert.equal(D.byRole(render(fence(lang, JSON.stringify(data), false)).el, 'body-download').length, 0);
  }
  assert.equal(D.byRole(render(fence('slack-message-draft', '{"channel":"general"}')).el, 'body-download').length, 0);
});

test('unclosed, streaming, bad JSON, wrong shape, unregistered and oversized stay code blocks', () => {
  const big = JSON.stringify({ body: 'x'.repeat(DP.MAX_BYTES) });
  for (const [md, on] of [
    [fence('gmail-draft', '{"to":"a"}', false), true],
    [fence('gmail-draft', '{"to":"a"}'), false],
    [fence('gmail-draft', '{not json}'), true],
    [fence('gmail-draft', '["a"]'), true],
    [fence('gmail-draft', '{"to":{"x":1}}'), true],
    [fence('gmail-draft', '{"unrelated":"x"}'), true],
    [fence('constructor', '{"body":"x"}'), true],
    [fence('json', '{"body":"x"}'), true],
    [fence('gmail-draft', big), true],
  ]) {
    const { el } = render(md, on);
    assert.equal(D.byRole(el, 'confirm-field').length, 0, md.slice(0, 40));
    assert.equal(D.byRole(el, 'md-code').length, 1, md.slice(0, 40));
  }
});

test('other code blocks and the other draft fields are unchanged', () => {
  const { el } = render(fence('js', 'const a = 1;'));
  assert.equal(D.byRole(el, 'md-code').length, 1);
  const m = render(fence('calendar-event-draft', '{"title":"점심","start":"2026-11-21T12:00","attendees":["a","b"]}'));
  assert.deepEqual(fields(m.el), [['제목', '점심'], ['시작', '2026-11-21T12:00'], ['참석자', 'a, b']]);
  assert.equal(D.byRole(m.el, 'calendar-download').length, 0); // no time zone: readable, not exportable
  assert.equal(D.byRole(m.el, 'calendar-download-unavailable').length, 1);
  const ok = render(fence('calendar-event-draft', '{"title":"점심","start":"2026-11-21"}'));
  assert.equal(D.byRole(ok.el, 'calendar-download').length, 1);
  assert.equal(D.byRole(render(fence('gmail-draft', '{"to":"a"}')).el, 'calendar-actions').length, 0);
});

test('fromFence refuses an unclosed fence directly', () => {
  assert.equal(draft(D.makeDoc(), 'gmail-draft', '{"to":"a"}', false), null);
});

test('discord, telegram, whatsapp message drafts render and support body copy only on completed blocks', async () => {
  const cases = [
    ['discord-message-draft', { channel: '#dev', text: '디스코드 공지\n둘째 줄' }, [['채널', '#dev'], ['메시지', '디스코드 공지\n둘째 줄']], 'Discord 메시지 초안'],
    ['telegram-message-draft', { chat: '@team', text: '텔레그램 알림' }, [['채팅', '@team'], ['메시지', '텔레그램 알림']], 'Telegram 메시지 초안'],
    ['whatsapp-message-draft', { to: '김철수', text: 'WhatsApp 확인' }, [['수신자', '김철수'], ['메시지', 'WhatsApp 확인']], 'WhatsApp 메시지 초안'],
  ];
  for (const [lang, data, expectedFields, label] of cases) {
    const doc = D.makeDoc();
    let copied = null;
    doc.defaultView = { navigator: { clipboard: { writeText: async (v) => { copied = v; } } } };
    const block = renderMarkdown(doc, fence(lang, JSON.stringify(data)), { draft: (l, c, closed) => DP.fromFence(doc, l, c, closed) });
    assert.deepEqual(fields(block), expectedFields);
    assert.equal(D.one(block, 'confirm-draft-kind').textContent, `${label} · 읽기 전용 미리보기`);
    assert.equal(D.byRole(block, 'body-download').length, 1);
    const copyBtn = D.one(block, 'body-copy');
    await copyBtn.click();
    await new Promise((r) => setTimeout(r, 0));
    assert.equal(copied, expectedFields[1][1]);
    assert.match(D.text(D.one(block, 'body-download-status')), /클립보드에 복사했습니다/);

    // create() confirmation card & unclosed fence must never expose body-copy
    const confirmCard = DP.create(doc, { type: lang, data, raw: '{}' });
    assert.equal(D.byRole(confirmCard, 'body-copy').length, 0);
    const partial = renderMarkdown(doc, fence(lang, JSON.stringify(data), false), { draft: (l, c, closed) => DP.fromFence(doc, l, c, closed) });
    assert.equal(D.byRole(partial, 'body-copy').length, 0);
  }

  // Missing clipboard fails closed cleanly without throwing
  const docNoClip = D.makeDoc();
  docNoClip.defaultView = {};
  const fallbackBlock = renderMarkdown(docNoClip, fence('slack-message-draft', '{"channel":"#general","text":"안녕"}'), { draft: (l, c, closed) => DP.fromFence(docNoClip, l, c, closed) });
  await D.one(fallbackBlock, 'body-copy').click();
  await new Promise((r) => setTimeout(r, 0));
  assert.match(D.text(D.one(fallbackBlock, 'body-download-status')), /복사할 수 없습니다/);
});

test('fromFence with withActions: false hides body-copy and body-download even for closed message fences', () => {
  const doc = D.makeDoc();
  const block = renderMarkdown(
    doc,
    fence('slack-message-draft', '{"channel":"#general","text":"중간 메모"}'),
    { draft: (l, c, closed) => DP.fromFence(doc, l, c, closed, { withActions: false }) }
  );
  assert.deepEqual(fields(block), [['채널', '#general'], ['메시지', '중간 메모']]);
  assert.equal(D.byRole(block, 'body-copy').length, 0);
  assert.equal(D.byRole(block, 'body-download').length, 0);
});
