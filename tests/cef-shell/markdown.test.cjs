'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const { renderMarkdown } = require(path.join(__dirname, '..', '..', 'cef-host', 'extension', 'markdown.js'));

const doc = D.makeDoc();
const render = (text, options) => renderMarkdown(doc, text, options);
const KEEP = ['href', 'src', 'alt', 'start', 'data-align', 'type', 'checked', 'disabled', 'target', 'rel', 'title', 'loading'];
// Compact pseudo-HTML of the result: tags, a few attributes, text.
function ser(el) {
  if (el.tagName === '#TEXT') return el.textContent;
  const tag = el.tagName.toLowerCase();
  const attrs = Object.entries(el.attributes).filter(([k]) => KEEP.includes(k)).map(([k, v]) => ` ${k}="${v}"`).join('');
  const inner = el.children.length ? el.children.map(ser).join('') : el.textContent;
  return `<${tag}${attrs}>${inner}</${tag}>`;
}
const html = (text, options) => ser(render(text, options)).replace(/^<div>|<\/div>$/g, '');
const els = (text, tag, options) => D.all(render(text, options), (e) => e.tagName === tag.toUpperCase());
const plain = (text, options) => D.all(render(text, options), (e) => e.tagName === '#TEXT').map((e) => e.textContent).join('');
const LINK = 'target="_blank" rel="noopener noreferrer"';

test('paragraphs, soft and hard breaks, escapes', () => {
  assert.equal(html('a\n\nb'), '<p>a</p><p>b</p>');
  assert.equal(html('a\nb'), '<p>a\nb</p>');
  assert.equal(html('a  \nb'), '<p>a<br></br>b</p>');
  assert.equal(html('a\\\nb'), '<p>a<br></br>b</p>');
  assert.equal(html('\\*no\\* \\# \\\\'), '<p>*no* # \\</p>');
  assert.equal(html('a &amp; b &lt;i&gt;'), '<p>a & b <i></p>');
});

test('headings', () => {
  for (let n = 1; n <= 6; n++) assert.equal(html(`${'#'.repeat(n)} 제목 ${n}`), `<h${n}>제목 ${n}</h${n}>`);
  assert.equal(html('####### seven'), '<p>####### seven</p>');
  assert.equal(html('#no space'), '<p>#no space</p>');
  assert.equal(html('## 닫힘 ##'), '<h2>닫힘</h2>');
  assert.equal(html('제목\n===\n'), '<h1>제목</h1>');
  assert.equal(html('제목\n---\n'), '<h2>제목</h2>');
});

test('emphasis, strong, strikethrough, code span', () => {
  assert.equal(html('*a* _b_ **c** __d__ ~~e~~'), '<p><em>a</em> <em>b</em> <strong>c</strong> <strong>d</strong> <del>e</del></p>');
  assert.equal(html('***both***'), '<p><em><strong>both</strong></em></p>');
  assert.equal(html('snake_case_name and 2*3*4'), '<p>snake_case_name and 2<em>3</em>4</p>');
  assert.equal(html('약 3~5개, 5~10분'), '<p>약 3~5개, 5~10분</p>');
  assert.equal(html('`a *b*` and ``x ` y``'), '<p><code>a *b*</code> and <code>x ` y</code></p>');
  assert.equal(html('**bold *nested* bold**'), '<p><strong>bold <em>nested</em> bold</strong></p>');
});

test('code blocks: backticks, tildes, language, copy button', async () => {
  const calls = [];
  const root = render('```js\nlet a = 1;\n\n  b();\n```\n\n~~~\nplain\n~~~', { copy: (t) => calls.push(t) });
  const blocks = D.byRole(root, 'md-code');
  assert.equal(blocks.length, 2);
  assert.equal(D.all(blocks[0], (e) => e.tagName === 'CODE')[0].textContent, 'let a = 1;\n\n  b();');
  assert.equal(D.all(blocks[0], (e) => e.className === 'md-code-lang')[0].textContent, 'js');
  assert.equal(D.byRole(root, 'md-copy').length, 2);
  await D.byRole(root, 'md-copy')[0].click();
  assert.deepEqual(calls, ['let a = 1;\n\n  b();']);
  assert.equal(D.byRole(root, 'md-copy')[0].textContent, '복사됨');
});

test('code blocks: no copy function means no button; no language means no header', () => {
  const root = render('```py\nx\n```');
  assert.equal(D.byRole(root, 'md-copy').length, 0);
  assert.equal(D.all(root, (e) => e.className === 'md-code-lang').length, 1);
  const bare = render('```\nx\n```');
  assert.equal(D.all(bare, (e) => e.className === 'md-code-head').length, 0);
  assert.equal(plain('```\n# not heading\n**not bold**\n```'), '');
  assert.equal(els('```\n# not heading\n**not bold**\n```', 'code')[0].textContent, '# not heading\n**not bold**');
});

test('a longer fence is closed only by an equal or longer fence', () => {
  const code = els('````\n```\ninner\n```\n````\nafter', 'code')[0];
  assert.equal(code.textContent, '```\ninner\n```');
});

test('blockquotes, nested, lazy continuation', () => {
  assert.equal(html('> a\n> b'), '<blockquote><p>a\nb</p></blockquote>');
  assert.equal(html('> a\n>> b'), '<blockquote><p>a</p><blockquote><p>b</p></blockquote></blockquote>');
  assert.equal(html('> a\nlazy'), '<blockquote><p>a\nlazy</p></blockquote>');
  assert.equal(html('> # h\n> - x'), '<blockquote><h1>h</h1><ul><li>x</li></ul></blockquote>');
});

test('lists: bullets, ordered, start number, nesting, tight and loose', () => {
  assert.equal(html('- a\n- b'), '<ul><li>a</li><li>b</li></ul>');
  assert.equal(html('1. a\n2. b'), '<ol><li>a</li><li>b</li></ol>');
  assert.equal(html('3) a\n4) b'), '<ol start="3"><li>a</li><li>b</li></ol>');
  assert.equal(html('- a\n  - b\n    - c\n- d'), '<ul><li>a<ul><li>b<ul><li>c</li></ul></li></ul></li><li>d</li></ul>');
  assert.equal(html('- a\n\n- b'), '<ul><li><p>a</p></li><li><p>b</p></li></ul>');
  assert.equal(html('- a\n- b\n\ntext'), '<ul><li>a</li><li>b</li></ul><p>text</p>');
  assert.equal(html('1. a\n   ```\n   code\n   ```\n2. b'), '<ol><li>a<div><pre><code>code</code></pre></div></li><li>b</li></ol>');
  assert.equal(html('- a\ncontinued'), '<ul><li>a\ncontinued</li></ul>');
});

test('task list items are disabled checkboxes', () => {
  const root = render('- [ ] todo\n- [x] done\n- [X] Done too\n- [ ]nospace');
  const boxes = D.all(root, (e) => e.tagName === 'INPUT');
  assert.equal(boxes.length, 3);
  assert.deepEqual(boxes.map((b) => b.attributes.checked !== undefined), [false, true, true]);
  assert.ok(boxes.every((b) => b.attributes.type === 'checkbox' && b.disabled === true && b.attributes.disabled === ''));
  assert.equal(plain('- [ ] todo'), 'todo');
});

test('horizontal rules', () => {
  assert.equal(html('a\n\n---\n\nb'), '<p>a</p><hr></hr><p>b</p>');
  assert.equal(html('***'), '<hr></hr>');
  assert.equal(html('* * *'), '<hr></hr>');
  assert.equal(html('___'), '<hr></hr>');
});

test('links: inline, title, autolinks, bare URLs, rel and target', () => {
  assert.equal(html('[글](https://a.com/x "제목")'), `<p><a href="https://a.com/x" ${LINK} title="제목">글</a></p>`);
  assert.equal(html('<https://a.com>'), `<p><a href="https://a.com" ${LINK}>https://a.com</a></p>`);
  assert.equal(html('<me@a.com>'), `<p><a href="mailto:me@a.com" ${LINK}>me@a.com</a></p>`);
  assert.equal(html('[m](mailto:me@a.com)'), `<p><a href="mailto:me@a.com" ${LINK}>m</a></p>`);
  assert.equal(html('보세요 https://a.com/b?c=1, 그리고 (http://x.org/y).'), `<p>보세요 <a href="https://a.com/b?c=1" ${LINK}>https://a.com/b?c=1</a>, 그리고 (<a href="http://x.org/y" ${LINK}>http://x.org/y</a>).</p>`);
  assert.equal(html('[**굵게** 링크](http://a.com/(x))'), `<p><a href="http://a.com/(x)" ${LINK}><strong>굵게</strong> 링크</a></p>`);
  // no nested anchors for a URL used as link text
  assert.equal(els('[https://a.com](https://a.com)', 'a').length, 1);
  const anchors = els('[a](https://a.com) <https://b.com> https://c.com', 'a');
  assert.equal(anchors.length, 3);
  for (const a of anchors) {
    assert.equal(a.attributes.target, '_blank');
    assert.equal(a.attributes.rel, 'noopener noreferrer');
  }
});

test('unsafe link schemes stay text', () => {
  const bad = ['javascript:alert(1)', 'JaVaScRiPt:alert(1)', 'data:text/html,x', 'file:///C:/x', 'chrome://settings', 'chrome-extension://abc/a.html', 'vbscript:x', '//evil.com/x', '/relative', '#frag', 'ftp://a.com'];
  for (const url of bad) {
    const root = render(`[click](${url}) and <${url}> and ![i](${url})`, { resolveImage: () => null });
    assert.equal(D.all(root, (e) => e.tagName === 'A' || e.tagName === 'IMG').length, 0, url);
  }
  assert.match(plain('[click](javascript:alert(1))'), /click/);
  assert.equal(els('[x](  javascript:alert(1) )', 'a').length, 0);
  assert.equal(els('[x](java\tscript:alert(1))', 'a').length, 0);
});

test('images: only through resolveImage, otherwise alt and source as text', () => {
  assert.equal(els('![고양이](cat.png)', 'img').length, 0);
  assert.equal(D.text(render('![고양이](cat.png)')), '고양이 (cat.png)');
  const resolveImage = (src) => (src === 'cat.png' ? 'https://naru-api.localhost/v1/session-file?path=cat.png' : null);
  const img = els('![고양이](cat.png "제목")', 'img', { resolveImage })[0];
  assert.equal(img.attributes.src, 'https://naru-api.localhost/v1/session-file?path=cat.png');
  assert.equal(img.attributes.alt, '고양이');
  assert.equal(img.attributes.loading, 'lazy');
  assert.equal(els('![x](other.png)', 'img', { resolveImage }).length, 0);
  assert.equal(els('![x](cat.png)', 'img', { resolveImage: () => { throw new Error('boom'); } }).length, 0);
});

test('tables with alignment, ragged rows, escaped pipes, and a scroll wrapper', () => {
  const root = render('| 이름 | 값 | 비고 |\n| :-- | --: | :-: |\n| a | 1 | x |\n| b \\| c | 2 |\n');
  assert.equal(D.all(root, (e) => e.className === 'md-table-wrap').length, 1);
  assert.deepEqual(D.all(root, (e) => e.tagName === 'TH').map((e) => e.attributes['data-align']), ['left', 'right', 'center']);
  const rows = D.all(root, (e) => e.tagName === 'TR');
  assert.equal(rows.length, 3);
  const last = D.all(rows[2], (e) => e.tagName === 'TD');
  assert.equal(last.length, 3);
  assert.equal(D.text(last[0]), 'b | c');
  assert.equal(els('| a |\n| - |\n| 1 |', 'table').length, 1);
  assert.equal(els('a | b\n\nplain', 'table').length, 0);
});

test('table cells render inline Markdown', () => {
  const root = render('| a | b |\n|---|---|\n| **x** | [l](https://a.com) |');
  assert.equal(D.all(root, (e) => e.tagName === 'STRONG').length, 1);
  assert.equal(D.all(root, (e) => e.tagName === 'A').length, 1);
});

test('raw HTML is text, never elements or attributes', () => {
  const evil = '<img src=x onerror=alert(1)> <script>alert(1)</script> <b>x</b> <a href="javascript:1">y</a>';
  const root = render(evil);
  assert.deepEqual(D.tags(root).filter((t) => t !== '#TEXT'), ['DIV', 'P']);
  assert.equal(plain(evil), evil);
  assert.equal(D.all(root, (e) => 'onerror' in e.attributes || 'onclick' in e.attributes).length, 0);
  const inCode = render('`<img onerror=x>`\n\n```html\n<script>x</script>\n```');
  assert.equal(D.tags(inCode).includes('IMG'), false);
  assert.equal(D.tags(inCode).includes('SCRIPT'), false);
  assert.equal(render('<div onclick="x">hi</div>').children.every((c) => c.tagName === 'P'), true);
});

test('only safe attribute names are ever set', () => {
  const root = render('# h\n\n[a](https://a.com "t") ![i](x.png)\n\n- [x] t\n\n```js\nc\n```\n\n| a |\n|:-:|\n| b |', { resolveImage: () => 'https://x/y.png', copy() {} });
  const allowed = new Set(['class', 'data-role', 'href', 'target', 'rel', 'title', 'src', 'alt', 'loading', 'type', 'disabled', 'checked', 'data-align', 'data-lang', 'tabindex', 'aria-label', 'start']);
  for (const el of D.all(root, () => true)) for (const name of Object.keys(el.attributes)) assert.ok(allowed.has(name), name);
});

test('streaming: unfinished fence is a code block, unfinished marks stay literal', () => {
  const s = { streaming: true };
  assert.equal(els('앞 글\n\n```js\nlet a =', 'code', s)[0].textContent, 'let a =');
  assert.equal(html('**굵게', s), '<p>**굵게</p>');
  assert.equal(html('[링크](주소', s), '<p>[링크](주소</p>');
  assert.equal(html('[링크 `코드', s), '<p>[링크 `코드</p>');
  assert.equal(html('`코드', s), '<p>`코드</p>');
  assert.equal(html('~~취소', s), '<p>~~취소</p>');
  // pure: the same text rendered twice gives the same result
  const text = '# 제목\n\n- a\n- **b\n\n```js\nx';
  assert.equal(ser(render(text, s)), ser(render(text, s)));
  assert.equal(ser(render(text, s)), ser(render(text, { streaming: false })));
});

test('Aside markup: tool-call marker and system messages are dropped, citations keep their sentence', () => {
  assert.equal(html('앞<has_function_call>뒤'), '<p>앞뒤</p>');
  assert.equal(html('앞 <system-message>숨김\n\n여러 줄</system-message>뒤'), '<p>앞 뒤</p>');
  assert.equal(html('앞\n\n<system-message>끝나지 않음'), '<p>앞</p>');
  assert.equal(html('<citation refs="1,2">인용된 문장</citation> 이어서'), '<p>인용된 문장 이어서</p>');
  assert.equal(html('앞 <citation refs="1"', { streaming: true }), '<p>앞</p>');
  assert.equal(html('앞 <citat', { streaming: true }), '<p>앞</p>');
  assert.equal(html('앞 <citation refs="1">문장</cita', { streaming: true }), '<p>앞 문장</p>');
  assert.equal(html('앞 <citation refs="1"').includes('citation'), true); // finished text keeps what it cannot parse
  assert.equal(html('a < b and c > d', { streaming: true }), '<p>a < b and c > d</p>');
});

test('visual code blocks render as ordinary code blocks for now', () => {
  const root = render('```visual\n{"a":1}\n```');
  assert.equal(D.byRole(root, 'md-code').length, 1);
  assert.equal(els('```visual\n{"a":1}\n```', 'code')[0].textContent, '{"a":1}');
});

test('limits: oversized input is plain text, deep nesting stops being parsed', () => {
  const big = '# 제목\n' + 'x'.repeat(256 * 1024);
  const root = render(big);
  assert.equal(root.className, 'md is-plain');
  assert.equal(root.textContent, big);
  assert.equal(root.children.length, 0);
  assert.equal(render('# 제목\n' + 'x'.repeat(256 * 1024 - 5)).className, 'md');

  const quotes = render(`${'> '.repeat(40)}깊다`);
  let depth = 0;
  let cur = quotes;
  while ((cur = cur.children.find((c) => c.tagName === 'BLOCKQUOTE'))) depth++;
  assert.equal(depth, 16);
  assert.equal(D.all(quotes, (e) => e.className === 'md-raw').length, 1);
  assert.equal(D.text(quotes).includes('깊다'), true);

  const lists = render(`${'- '.repeat(40)}깊다`);
  assert.equal(D.all(lists, (e) => e.tagName === 'UL').length, 16);
  assert.equal(D.text(lists).includes('깊다'), true);
});

test('pathological input finishes fast and keeps its text', () => {
  const N = 50000;
  const cases = {
    stars: '*'.repeat(N),
    starsWords: '*a '.repeat(N / 3),
    closers: 'a* '.repeat(N / 3),
    mixedRuns: '_a '.repeat(N / 6) + 'b* '.repeat(N / 6),
    brackets: '['.repeat(N),
    bracketLinks: '[a]((' .repeat(N / 5),
    bracketsClose: '['.repeat(N / 2) + ']('.repeat(N / 4),
    quotes: '>'.repeat(N),
    quoteLines: '>\n'.repeat(N / 2),
    lists: '- '.repeat(N / 2),
    parens: '['.repeat(100) + 'a](' + '('.repeat(N),
    backticks: '`a '.repeat(N / 3),
    tickRuns: Array.from({ length: 300 }, (_, i) => '`'.repeat(i + 1) + 'x').join(' ').repeat(4),
    lessThan: '<'.repeat(N),
    citations: '<citation '.repeat(N / 10),
    underscores: '_a_'.repeat(N / 3),
    nestedEm: '*a '.repeat(8000) + 'a* '.repeat(8000),
    tildes: '~~a '.repeat(N / 4),
    urls: 'http://'.repeat(N / 7),
    pipes: '|'.repeat(N) + '\n' + '|-'.repeat(N / 2),
    spaces: 'a' + ' '.repeat(N) + 'b\n' + ' '.repeat(N) + 'c  \nd',
    tableRows: '| a | b |\n|---|---|\n' + '| x | y |\n'.repeat(N / 10),
  };
  for (const [name, text] of Object.entries(cases)) {
    for (const streaming of [false, true]) {
      const t0 = process.hrtime.bigint();
      const root = render(text, { streaming });
      const ms = Number(process.hrtime.bigint() - t0) / 1e6;
      assert.ok(ms < 1000, `${name} (streaming=${streaming}) took ${ms.toFixed(0)} ms`);
      if (!(name === 'citations' && streaming)) assert.ok(root.children.length > 0 || root.textContent !== '', name);
    }
  }
});

test('non-string input renders an empty container', () => {
  assert.equal(render(undefined).children.length, 0);
  assert.equal(render(null).children.length, 0);
  assert.equal(render('').children.length, 0);
});

test('CRLF text and a realistic answer', () => {
  const answer = '## 결과\r\n\r\n다음 **세 가지**를 했어요:\r\n\r\n1. `a.rs` 수정\r\n2. [문서](https://example.com/doc) 갱신\r\n3. 시험 실행\r\n\r\n> 참고: 빌드는 아직이에요.\r\n\r\n```rust\r\nfn main() {}\r\n```\r\n';
  const root = render(answer);
  assert.deepEqual(root.children.map((c) => c.tagName), ['H2', 'P', 'OL', 'BLOCKQUOTE', 'DIV']);
  assert.equal(D.all(root, (e) => e.tagName === 'LI').length, 3);
  assert.equal(els(answer, 'code').pop().textContent, 'fn main() {}');
});

test('emphasis closes next to Korean particles and opens after Korean text', () => {
  assert.equal(html('**"말"**이 맞다'), '<p><strong>"말"</strong>이 맞다</p>');
  assert.equal(html('**중요(important)**합니다'), '<p><strong>중요(important)</strong>합니다</p>');
  assert.equal(html('이것은**(예시)**다'), '<p>이것은<strong>(예시)</strong>다</p>');
  assert.equal(html('값은 *"x"*입니다'), '<p>값은 <em>"x"</em>입니다</p>');
  assert.equal(html('~~(지움)~~했다'), '<p><del>(지움)</del>했다</p>');
  // ordinary cases keep working, and a lone star between spaces stays a star
  assert.equal(html('**굵게**는 된다'), '<p><strong>굵게</strong>는 된다</p>');
  assert.equal(html('2 * 3 * 4'), '<p>2 * 3 * 4</p>');
  assert.equal(html('가 * 나'), '<p>가 * 나</p>');
  // underscores keep the strict rule (snake_case words in Korean text)
  assert.equal(html('변수_이름_은'), '<p>변수_이름_은</p>');
});

// ---- R5B: files of the session and citations (docs/CEF_R5B_OUTPUTS.md) -------------------------------

const resolveImage = (src) => (/^artifacts\/[^/]+\.png$/.test(src) ? `https://f/${src}` : null);
const resolveLink = (dest) => (/^artifacts\/[^/]+$/.test(dest) ? { url: `https://f/${dest}`, image: /\.png$/.test(dest), name: dest.split('/').pop() } : null);

test('images: one line is a single preview, consecutive lines are one labelled strip, other paragraphs stay text', () => {
  const single = render('![차트](artifacts/a.png)', { resolveImage });
  assert.equal(D.byRole(single, 'md-image-single').length, 1);
  assert.equal(D.byRole(single, 'md-image-strip').length, 0);
  const link = D.one(single, 'md-image-link');
  assert.equal(link.attributes.href, 'https://f/artifacts/a.png');
  assert.equal(link.attributes.target, '_blank');
  assert.equal(link.attributes.rel, 'noopener noreferrer');
  assert.equal(D.one(single, 'md-image').attributes.src, 'https://f/artifacts/a.png');

  const strip = render('![하나](artifacts/a.png)\n![둘](artifacts/b.png)\n![셋](artifacts/c.png)', { resolveImage });
  const box = D.one(strip, 'md-image-strip');
  assert.equal(box.attributes['aria-label'], '만든 이미지');
  assert.equal(box.attributes.role, 'group');
  assert.equal(D.byRole(box, 'md-image').length, 3);
  assert.equal(D.byRole(strip, 'md-image-single').length, 0);

  // two paragraphs are two single pictures; a picture inside a sentence is not grouped
  assert.equal(D.byRole(render('![a](artifacts/a.png)\n\n![b](artifacts/b.png)', { resolveImage }), 'md-image-single').length, 2);
  const inline = render('그림 ![a](artifacts/a.png) 입니다', { resolveImage });
  assert.equal(D.byRole(inline, 'md-image-single').length + D.byRole(inline, 'md-image-strip').length, 0);
  assert.equal(D.byRole(inline, 'md-image').length, 1);
  // an address that is not resolved is not loaded: its text stays, and so does a mixed strip
  assert.equal(D.byRole(render('![x](https://evil/x.png)', { resolveImage }), 'md-image').length, 0);
  assert.equal(D.text(render('![x](https://evil/x.png)', { resolveImage })), 'x (https://evil/x.png)');
  assert.equal(D.byRole(render('![a](artifacts/a.png)\n![x](https://evil/x.png)', { resolveImage }), 'md-image').length, 1);
});

test('images: one that cannot be loaded becomes a link with its name', () => {
  const root = render('![차트](artifacts/a.png)', { resolveImage });
  const img = D.one(root, 'md-image');
  img.fire('error');
  assert.equal(D.byRole(root, 'md-image').length, 0);
  const failed = D.one(root, 'md-image-failed');
  assert.equal(failed.tagName, 'A');
  assert.equal(failed.textContent, '차트');
  assert.equal(failed.attributes.href, 'https://f/artifacts/a.png');
  // without a description the file name is used
  const bare = render('![](artifacts/b.png)', { resolveImage });
  D.one(bare, 'md-image').fire('error');
  assert.equal(D.one(bare, 'md-image-failed').textContent, 'b.png');
});

test('links to files of the session: images open in a tab, the rest is downloaded, other relative links stay text', () => {
  const root = render('[보기](artifacts/a.png) [메모](artifacts/notes.md) [밖](other/x.md) [탈출](../x.md)', { resolveLink });
  const links = D.byRole(root, 'md-file-link');
  assert.equal(links.length, 2);
  assert.deepEqual(links.map((l) => l.attributes['data-kind']), ['image', 'download']);
  assert.equal(links[0].attributes.target, '_blank');
  assert.equal(links[1].attributes.download, 'notes.md');
  assert.equal(links[1].attributes.target, undefined);
  assert.equal(links[1].attributes.href, 'https://f/artifacts/notes.md');
  assert.equal(D.all(root, (e) => e.tagName === 'A').length, 2);
  assert.ok(plain('[밖](other/x.md)', { resolveLink }).includes('밖'));
  // without the option a relative link is never an anchor
  assert.equal(els('[메모](artifacts/notes.md)', 'a').length, 0);
  // a real address next to it still works
  assert.equal(els('[a](https://example.com) [b](artifacts/n.md)', 'a', { resolveLink }).length, 2);
});

const citation = (ids) => { const el = doc.createElement('button'); el.setAttribute('data-role', 'badge'); el.textContent = ids.join('+'); return el; };

test('citations: the sentence stays and the badge comes after it; no badge when the callback gives none', () => {
  const root = render('앞 <citation refs="a,b">인용 문장</citation> 끝', { citation });
  const p = root.children[0];
  assert.deepEqual(p.children.map((e) => e.tagName === '#TEXT' ? e.textContent : e.tagName + ':' + e.textContent), ['앞 인용 문장', 'BUTTON:a+b', ' 끝']);
  // ids are letters, digits, _ and - only
  const bad = render('<citation refs="a, b!,x/y,ok_1-2">문장</citation>', { citation });
  assert.equal(D.one(bad, 'badge').textContent, 'a+ok_1-2');
  assert.equal(D.byRole(render('<citation refs="">문장</citation>', { citation }), 'badge').length, 1); // the callback decides about an empty list
  // none known -> the callback returns null
  const none = render('<citation refs="zz">문장</citation>', { citation: () => null });
  assert.equal(D.byRole(none, 'badge').length, 0);
  assert.equal(D.text(none), '문장');
  // a callback that throws leaves the sentence
  assert.equal(plain('<citation refs="a">문장</citation>', { citation: () => { throw new Error('x'); } }), '문장');
  // without the option nothing changes (tags dropped, sentence kept)
  assert.equal(html('<citation refs="1,2">인용된 문장</citation> 이어서'), '<p>인용된 문장 이어서</p>');
  // streaming: the last opening tag waits for its closing tag, and an unfinished tag is hidden
  assert.equal(D.byRole(render('앞 <citation refs="a">문', { citation, streaming: true }), 'badge').length, 0);
  assert.equal(plain('앞 <citation refs="a">문', { citation, streaming: true }), '앞 문');
  assert.equal(D.byRole(render('앞 <citation refs="a">문장</citation', { citation, streaming: true }), 'badge').length, 0);
  // two citations, one inside emphasis and one in a list item
  const two = render('**<citation refs="a">굵게</citation>**\n\n- <citation refs="b">목록</citation>', { citation });
  assert.deepEqual(D.byRole(two, 'badge').map((e) => e.textContent), ['a', 'b']);
});

// A real model wrote the tag alone after the sentence (docs/CEF_REALUSE_CHECK.md, 4).
test('citations: a tag that wraps nothing is a citation where it stands', () => {
  const shape = (root) => root.children.map((p) => p.children.map((e) => e.tagName === '#TEXT' ? e.textContent : e.tagName + ':' + e.textContent));
  // alone after the sentence, never closed
  assert.deepEqual(shape(render('문장 하나. <citation refs="a">\n\n문장 둘. <citation refs="b,c">', { citation })),
    [['문장 하나. ', 'BUTTON:a'], ['문장 둘. ', 'BUTTON:b+c']]);
  // self-closed, and an empty pair
  assert.deepEqual(shape(render('가. <citation refs="a"/> 나. <citation refs="b"></citation> 끝', { citation })),
    [['가. ', 'BUTTON:a', ' 나. ', 'BUTTON:b', ' 끝']]);
  // alone, then one that wraps its sentence
  assert.deepEqual(shape(render('가. <citation refs="a"> <citation refs="b">나</citation>.', { citation })),
    [['가. ', 'BUTTON:a', ' 나', 'BUTTON:b', '.']]);
  // an opening tag that is never closed stands alone too (the sentence after it stays)
  assert.deepEqual(shape(render('<citation refs="a">열린 문장', { citation })), [['BUTTON:a', '열린 문장']]);
  // streaming: the last opening tag waits; the ones before it are settled
  const live = render('가. <citation refs="a"> 나. <citation refs="b">', { citation, streaming: true });
  assert.deepEqual(D.byRole(live, 'badge').map((e) => e.textContent), ['a']);
  assert.equal(D.text(live).includes('citation'), false);
  // without the option the tags are dropped as before
  assert.equal(html('가. <citation refs="a"> 나.'), '<p>가.  나.</p>');
  // a long row of opening tags stays linear
  const many = render('<citation refs="a">'.repeat(2000), { citation });
  assert.equal(D.byRole(many, 'badge').length, 2000);
});

test('citations: markers are not forgeable from the text and never show in code', () => {
  const forged = render('가짜 0 끝', { citation });
  assert.equal(D.byRole(forged, 'badge').length, 0);
  assert.equal(plain('가짜 0 끝', { citation }), '가짜 0 끝');
  const code = render('`<citation refs="a">코드</citation>`\n\n```\n<citation refs="a">블록</citation>\n```', { citation });
  assert.equal(D.byRole(code, 'badge').length, 0);
  assert.ok(!/[]/.test(D.text(code)));
  assert.ok(D.all(code, (e) => e.tagName === 'CODE').every((e) => !/[]/.test(e.textContent)));
});

test('citationsToLinks: a citation becomes [sentence](address of the first known source)', () => {
  const { citationsToLinks } = require(path.join(__dirname, '..', '..', 'cef-host', 'extension', 'markdown.js'));
  const known = (ids) => (ids.includes('a') ? 'https://example.com/a(1)' : null);
  assert.equal(citationsToLinks('앞 <citation refs="a,b">문장 [하나]</citation> 끝', known), '앞 [문장 \\[하나\\]](https://example.com/a%281%29) 끝');
  assert.equal(citationsToLinks('<citation refs="zz">문장</citation>.', known), '문장.');
  // a tag that wraps nothing: the host of the source where the tag stood, nothing for an unknown source
  assert.equal(citationsToLinks('<citation refs="a">열림', known), '[example.com](https://example.com/a%281%29)열림');
  assert.equal(citationsToLinks('문장.<citation refs="a"> 다음', known), '문장. [example.com](https://example.com/a%281%29) 다음');
  assert.equal(citationsToLinks('문장. <citation refs="a"/>', known), '문장. [example.com](https://example.com/a%281%29)');
  assert.equal(citationsToLinks('문장. <citation refs="zz">', known), '문장. ');
  assert.equal(citationsToLinks('가. <citation refs="a"> <citation refs="b">나</citation>', known), '가. [example.com](https://example.com/a%281%29) 나');
  assert.equal(citationsToLinks('가.<citation refs="a"></citation> 나', known), '가. [example.com](https://example.com/a%281%29) 나');
  assert.equal(citationsToLinks('<citation refs="a">1</citation><citation refs="b">2</citation>', known), '[1](https://example.com/a%281%29)2');
  assert.equal(citationsToLinks('인용 없는 글', known), '인용 없는 글');
  assert.equal(citationsToLinks('<citation refs="a">문장</citation>', () => { throw new Error('x'); }), '문장');
});

test('table CSV save: one table per click, quoting and formula guard', async () => {
  const saved = [];
  const md = '| 이름 | 값 |\n|---|---|\n| **굵게**, `코드` | [링크](https://a.test) |\n| 인용 "따옴표" | -12.5 |\n| =SUM(A1) | @x |\n| +cmd | -abc |\n\n| 다른 |\n|---|\n| 표 |';
  const root = render(md, { saveTable: (csv, name) => saved.push([csv, name]) });
  const buttons = D.byRole(root, 'md-table-save');
  assert.equal(buttons.length, 2);
  assert.equal(buttons[0].getAttribute('aria-label'), '이 표를 CSV 파일로 저장');
  await buttons[0].click();
  assert.equal(saved.length, 1);
  assert.equal(saved[0][1], '나루-표.csv');
  assert.equal(saved[0][0], '﻿이름,값\r\n"굵게, 코드",링크\r\n"인용 ""따옴표""",-12.5\r\n\'=SUM(A1),\'@x\r\n\'+cmd,\'-abc\r\n');
  assert.ok(!saved[0][0].includes('다른'));
  await buttons[1].click();
  assert.equal(saved[1][0], '﻿다른\r\n표\r\n');
});

test('table CSV save: no button while streaming or without a handler; failure is reported', async () => {
  const md = '| a |\n|---|\n| 1 |';
  assert.equal(D.byRole(render(md, { saveTable: () => {}, streaming: true }), 'md-table-save').length, 0);
  assert.equal(D.byRole(render(md), 'md-table-save').length, 0);
  const root = render(md, { saveTable: () => { throw new Error('x'); } });
  await D.byRole(root, 'md-table-save')[0].click();
  const note = D.byRole(root, 'md-table-note')[0];
  assert.equal(note.hidden, false);
  assert.equal(note.getAttribute('role'), 'alert');
  assert.match(note.textContent, /저장하지 못했습니다/);
});
