'use strict';
// "대화 파일" in the "…" menu of the conversation header (cef-host/extension/shell-frame.js): one folder of
// artifacts/ of a saved conversation of the new runtime, read only, read again only on a click of the user.
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const ext = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const P = require(path.join(ext, 'pages.js'));
const SV = require(path.join(ext, 'session-view.js'));
const { createNaruApi, NARU_API } = require(path.join(ext, 'naru-api.js'));

const flush = async () => { for (let i = 0; i < 6; i += 1) await new Promise((resolve) => setImmediate(resolve)); };

function v1Ai(active = 'c1') {
  const ai = D.sampleAi({ messages: [], agent_settings: { default_permission_mode: 'guard' } });
  for (const c of ai.workspace.conversations) c.runtime = 'v1';
  ai.workspace.active_id = active;
  ai.session = { id: active, status: 'idle', permission_mode: 'guard', final_confirm: false, run_id: null, last_row_id: 10, live: null, running_tools: [], todos: [], queued: [], steering: [], retry: null, error: null };
  return ai;
}

// listings: path -> the answer of ai_session_artifacts (or a function of the command that returns one, maybe a promise).
function mount(ai, listings = {}, fetch, artifactFetch) {
  const doc = D.makeDoc();
  const win = D.fakeWin();
  win.fetch = fetch;
  const hooks = {}; // rename / add: a function of the command that answers ai_session_artifact_rename / _add
  const api = D.fakeApi((cmd) => {
    if (cmd.type === 'ai_session_rows') return { ok: true, revision: 1, rows: [], more: false };
    if (cmd.type === 'ai_session_artifact_rename') return hooks.rename ? hooks.rename(cmd) : { ok: true, revision: 1, renamed: { path: cmd.path, name: cmd.name } };
    if (cmd.type === 'ai_session_artifact_move') return hooks.move(cmd);
    if (cmd.type === 'ai_session_artifact_add') return hooks.add ? hooks.add(cmd) : { ok: true, revision: 1, added: { path: `${cmd.path}/${cmd.name}`, name: cmd.name, size: 0 } };
    if (cmd.type === 'ai_session_artifact_create_folder') return hooks.make ? hooks.make(cmd) : { ok: true, revision: 1, created: { path: `${cmd.path}/${cmd.name}`, name: cmd.name } };
    if (cmd.type === 'ai_session_artifact_trash_list' && hooks.trashList) return hooks.trashList(cmd);
    if (cmd.type === 'ai_session_artifact_restore' && hooks.restore) return hooks.restore(cmd);
    if (cmd.type !== 'ai_session_artifacts') return { ok: true, revision: 1 };
    const found = listings[cmd.path];
    return typeof found === 'function' ? found(cmd) : found || { ok: false, revision: 1, error: '이 대화의 폴더를 열 수 없습니다.' };
  });
  if (artifactFetch) api.addSessionArtifact = createNaruApi({ fetch: artifactFetch }).addSessionArtifact;
  P.PAGES.conversation({ doc, win, chrome: D.fakeChrome(), api });
  api.push(ai);
  const m = { api, doc, hooks, one: (role) => D.one(doc.app, role), all: (role) => D.byRole(doc.app, role) };
  m.asked = () => api.commands.filter((c) => c.type === 'ai_session_artifacts');
  m.push = async (next) => { api.push(next); await flush(); };
  m.open = async () => { await m.one('conversation-menu-button').click(); await m.one('conversation-files-open').click(); await flush(); };
  return m;
}

const listing = (p, entries, more = false) => ({ ok: true, revision: 1, listing: { path: p, entries, more } });

test('대화 파일 본문 미리보기: 직접 누르면 지원 형식만 세션 경로에서 일반 텍스트로 읽는다', async () => {
  const paths = ['보고서 #1.txt', 'b.MD', 'c.csv', 'd.json', 'e.html', 'f.bmp', 'g.txt.exe'];
  const calls = [];
  const m = mount(v1Ai(), {
    artifacts: listing('artifacts', paths.map((name) => ({ name, kind: 'file' }))),
  }, async (url, options) => {
    calls.push({ url, options });
    return new Response('<img src=x onerror=alert(1)>\n둘째 줄');
  });
  await m.open();
  assert.equal(m.all('file-row').length, 0);
  assert.deepEqual(m.all('conversation-file-preview-open').map((button) => button.attributes['data-path']),
    paths.slice(0, 4).map((name) => `artifacts/${name}`));
  assert.deepEqual(calls, []);
  const path = `artifacts/${paths[0]}`;
  const button = m.all('conversation-file-preview-open')[0];
  const link = m.all('conversation-file-download')[0];
  assert.equal(link.attributes.href, SV.fileUrl('c1', path));
  assert.equal(link.attributes.download, paths[0]);
  await button.click();
  await flush();
  assert.equal(calls.length, 1);
  assert.equal(calls[0].url, `${SV.fileUrl('c1', path)}&format=text-preview`);
  assert.equal(calls[0].options.method, 'GET');
  assert.equal(calls[0].options.redirect, 'error');
  assert.equal(calls[0].options.cache, 'no-store');
  assert.equal(button.attributes['aria-expanded'], 'true');
  const text = m.one('conversation-file-preview-text');
  assert.equal(text.tagName, 'PRE');
  assert.equal(text.textContent, '<img src=x onerror=alert(1)>\n둘째 줄');
  assert.equal(m.one('conversation-file-preview-note').hidden, true);
  assert.equal(m.one('conversation-file-preview').parentNode, link.parentNode);
  await m.one('conversation-file-preview-close').click();
  assert.equal(button.attributes['aria-expanded'], 'false');
  assert.equal(m.all('conversation-file-preview').length, 0);
});

test('대화 파일 본문 미리보기: 64KiB 제한과 바이너리, UTF-8 오류, 읽기 실패를 표시한다', async () => {
  let response;
  const m = mount(v1Ai(), {
    artifacts: listing('artifacts', [{ name: 'a.txt', kind: 'file' }]),
  }, async () => response);
  await m.open();
  for (const [makeResponse, expected, note] of [
    [() => new Response('a'.repeat(65533) + '한b'), 'a'.repeat(65533) + '한', /64KiB/],
    [() => new Response(Uint8Array.of(65, 0, 66)), '', /바이너리/],
    [() => new Response(Uint8Array.of(0xff)), '', /UTF-8/],
    [() => new Response('', { status: 404 }), '', /불러오지 못/],
  ]) {
    response = makeResponse();
    await m.one('conversation-file-preview-open').click();
    await flush();
    assert.equal(m.one('conversation-file-preview-text').textContent, expected);
    const status = m.one('conversation-file-preview-note');
    assert.equal(status.hidden, false);
    assert.match(status.textContent, note);
    await m.one('conversation-file-preview-close').click();
  }
});

test('대화 파일 본문 미리보기: 닫기와 이름 변경, 새로 고침, 폴더 및 대화 이동 시 요청을 취소한다', async () => {
  for (const exit of [
    (m) => m.one('conversation-file-preview-close').click(),
    (m) => m.one('conversation-files-close').click(),
    (m) => m.one('conversation-file-rename').click(),
    (m) => m.one('conversation-files-refresh').click(),
    (m) => m.one('conversation-folder-open').click(),
    async (m) => { await m.push(v1Ai('c2')); await m.open(); },
  ]) {
    let pending;
    const m = mount(v1Ai(), {
      artifacts: listing('artifacts', [{ name: 'folder', kind: 'folder' }, { name: 'same.txt', kind: 'file' }]),
      'artifacts/folder': listing('artifacts/folder', [{ name: 'same.txt', kind: 'file' }]),
    }, (_, { signal }) => new Promise((resolve) => { pending = { signal, resolve }; }));
    await m.open();
    await m.one('conversation-file-preview-open').click();
    assert.match(m.one('conversation-file-preview-note').textContent, /불러오는 중/);
    assert.equal(pending.signal.aborted, false);
    await exit(m);
    assert.equal(pending.signal.aborted, true);
    pending.resolve(new Response('이전 파일의 늦은 본문'));
    await flush();
    assert.equal(m.all('conversation-file-preview').length, 0);
  }
});

test('대화 파일 PDF 본문 미리보기: 카드 없이 열고 읽은 쪽과 생략 정보를 표시한다', async () => {
  const path = 'artifacts/자료/보고서 #1.PDF';
  const calls = [];
  const m = mount(v1Ai(), {
    artifacts: listing('artifacts', [{ name: '자료', kind: 'folder' }]),
    'artifacts/자료': listing('artifacts/자료', [{ name: '보고서 #1.PDF', kind: 'file' }, { name: 'a.pdf.exe', kind: 'file' }]),
  }, async (url, options) => {
    calls.push([url, options.method]);
    return Response.json({ ok: true, text: '<b>추출한 본문</b>', pages: 12, pagesRead: 8, pagesFailed: 2, cut: true });
  });
  await m.open();
  await m.one('conversation-folder-open').click();
  await flush();
  assert.deepEqual(calls, []);
  assert.equal(m.all('file-row').length, 0);
  const button = m.one('conversation-file-preview-open');
  assert.equal(button.attributes['data-path'], path);
  assert.equal(button.textContent, 'PDF 본문 미리보기');
  const download = m.all('conversation-file-download')[0];
  assert.equal(download.attributes.href, SV.fileUrl('c1', path));
  assert.equal(download.attributes.download, '보고서 #1.PDF');

  await button.click();
  await flush();
  assert.deepEqual(calls, [[`${SV.fileUrl('c1', path)}&format=pdf-text`, 'GET']]);
  const panel = m.one('conversation-file-preview');
  assert.equal(panel.attributes['data-kind'], 'pdf');
  assert.equal(panel.parentNode, download.parentNode);
  const text = m.one('conversation-file-preview-text');
  assert.equal(text.tagName, 'PRE');
  assert.equal(text.textContent, '<b>추출한 본문</b>');
  const note = m.one('conversation-file-preview-note');
  assert.equal(note.hidden, false);
  assert.match(note.textContent, /64KiB.*전체 12쪽 중 앞 8쪽만.*2쪽은 읽지 못했습니다/);
});

test('대화 파일 PDF 본문 미리보기: 추출할 글자가 없거나 실패한 이유를 표시한다', async () => {
  const replies = [
    [Response.json({ ok: true, noText: true }), /추출할 수 있는 글자가 없습니다/],
    [Response.json({ ok: false, error: 'pdf_encrypted' }, { status: 422 }), /암호로 보호된 PDF/],
    [new Response('not JSON', { status: 500 }), /불러오지 못했습니다/],
  ];
  const m = mount(v1Ai(), {
    artifacts: listing('artifacts', [{ name: 'a.pdf', kind: 'file' }]),
  }, async () => replies.shift()[0]);
  await m.open();
  while (replies.length) {
    const [, expected] = replies[0];
    await m.one('conversation-file-preview-open').click();
    await flush();
    assert.equal(m.one('conversation-file-preview-text').textContent, '');
    assert.match(m.one('conversation-file-preview-note').textContent, expected);
    await m.one('conversation-file-preview-close').click();
  }
});

test('대화 파일 PDF 본문 미리보기: 다른 파일을 고르거나 대화를 바꾸면 늦은 추출 결과를 버린다', async () => {
  const pending = [];
  const m = mount(v1Ai(), {
    artifacts: listing('artifacts', [{ name: 'a.pdf', kind: 'file' }, { name: 'b.pdf', kind: 'file' }]),
  }, (_, { signal }) => new Promise((resolve) => pending.push({ signal, resolve })));
  await m.open();
  const [first, second] = m.all('conversation-file-preview-open');
  await first.click();
  assert.match(m.one('conversation-file-preview-note').textContent, /PDF 본문을 읽는 중/);
  await second.click();
  assert.equal(pending[0].signal.aborted, true);
  pending[0].resolve(Response.json({ ok: true, text: '이전 파일' }));
  await flush();
  assert.equal(m.one('conversation-file-preview-text').textContent, '');
  await m.push(v1Ai('c2'));
  await m.open();
  assert.equal(pending[1].signal.aborted, true);
  pending[1].resolve(Response.json({ ok: true, text: '이전 대화' }));
  await flush();
  assert.equal(m.all('conversation-file-preview').length, 0);
});

test('대화 파일 문서 미리보기: 지원 형식을 직접 누르면 추출 텍스트와 생략 안내를 표시한다', async () => {
  const names = ['보고서 #1.DOCX', 'b.hwpx', 'c.pptx', '표.xlsx', 'e.hwp', 'f.docm', 'g.xlsx.exe'];
  const calls = [];
  const m = mount(v1Ai(), {
    artifacts: listing('artifacts', names.map((name) => ({ name, kind: 'file' }))),
  }, async (url, { method }) => {
    calls.push([url, method]);
    return Response.json({ ok: true, text: '<b>한글 문서 본문</b>', cut: true });
  });
  await m.open();
  assert.equal(m.all('file-row').length, 0);
  assert.deepEqual(calls, []);
  const buttons = m.all('conversation-file-preview-open');
  assert.deepEqual(buttons.map((button) => button.attributes['data-path']), names.slice(0, 4).map((name) => `artifacts/${name}`));
  assert.equal(buttons[3].textContent, '문서 본문 미리보기');
  const link = m.all('conversation-file-download')[3];
  const url = SV.fileUrl('c1', `artifacts/${names[3]}`);
  assert.equal(link.attributes.href, url);
  assert.equal(link.attributes.download, names[3]);
  await buttons[3].click();
  await flush();
  assert.deepEqual(calls, [[`${url}&format=document-text`, 'GET']]);
  assert.equal(m.one('conversation-file-preview').attributes['data-kind'], 'document');
  const text = m.one('conversation-file-preview-text');
  assert.equal(text.tagName, 'PRE');
  assert.equal(text.textContent, '<b>한글 문서 본문</b>');
  assert.match(m.one('conversation-file-preview-note').textContent, /64KiB.*저장된 셀 값.*숨긴 행·열/);
});

test('대화 파일 문서 미리보기: 추출 실패를 표시하고 대화를 바꾸면 늦은 응답을 폐기한다', async () => {
  const pending = [];
  const m = mount(v1Ai(), {
    artifacts: listing('artifacts', [{ name: 'a.hwpx', kind: 'file' }]),
  }, (_, { signal }) => new Promise((resolve) => pending.push({ signal, resolve })));
  await m.open();
  const button = m.one('conversation-file-preview-open');
  await button.click();
  assert.match(m.one('conversation-file-preview-note').textContent, /문서 본문을 읽는 중/);
  pending[0].resolve(Response.json({ ok: false, error: 'document_invalid' }));
  await flush();
  assert.equal(m.one('conversation-file-preview-text').textContent, '');
  assert.match(m.one('conversation-file-preview-note').textContent, /한글 문서.*손상/);
  await m.one('conversation-file-preview-close').click();

  await button.click();
  await m.push(v1Ai('c2'));
  await m.open();
  assert.equal(pending[1].signal.aborted, true);
  pending[1].resolve(Response.json({ ok: true, text: '이전 대화의 한글 문서' }));
  await flush();
  assert.equal(m.all('conversation-file-preview').length, 0);
});

test('대화 파일 이미지 미리보기: 지원 형식만 눌러서 열고 세션 이미지와 다운로드를 구분한다', async () => {
  const images = ['그림 #1.PNG', 'b.jpeg', 'c.jpg', 'd.WebP', 'e.gif'];
  const entries = [...images, 'f.svg', 'g.html', 'h.png.exe', '../i.gif'].map((name) => ({ name, kind: 'file' }));
  const m = mount(v1Ai(), { artifacts: listing('artifacts', entries) });
  await m.open();
  assert.equal(m.all('file-row').length, 0);
  assert.equal(m.all('conversation-file-preview-img').length, 0);
  const buttons = m.all('conversation-file-preview-open');
  assert.deepEqual(buttons.map((button) => button.attributes['data-path']), images.map((name) => `artifacts/${name}`));
  assert.equal(buttons[0].textContent, '이미지 미리보기');
  await buttons[0].click();
  const panel = m.one('conversation-file-preview');
  assert.equal(panel.attributes['data-kind'], 'image');
  const img = m.one('conversation-file-preview-img');
  const link = m.all('conversation-file-download')[0];
  const url = SV.fileUrl('c1', `artifacts/${images[0]}`);
  assert.equal(img.tagName, 'IMG');
  assert.equal(img.getAttribute('src'), url);
  assert.equal(img.getAttribute('alt'), images[0]);
  assert.equal(link.attributes.href, url);
  assert.equal(link.attributes.download, images[0]);
  assert.equal(img.hidden, true);
  assert.match(m.one('conversation-file-preview-note').textContent, /불러오는 중/);
  await img.fire('load');
  assert.equal(img.hidden, false);
  assert.equal(m.one('conversation-file-preview-note').hidden, true);

  await buttons[1].click();
  assert.equal(img.getAttribute('src'), null);
  const next = m.one('conversation-file-preview-img');
  await img.fire('error');
  assert.match(m.one('conversation-file-preview-note').textContent, /불러오는 중/);
  await next.fire('error');
  assert.equal(next.hidden, true);
  assert.equal(next.getAttribute('src'), null);
  assert.match(m.one('conversation-file-preview-note').textContent, /이미지를 불러오지 못했습니다/);
});

test('대화 파일 이미지 미리보기: 패널이나 파일을 떠나면 이전 이미지의 로딩과 오류 응답을 버린다', async () => {
  const exits = [
    ['미리보기 닫기', (m) => m.one('conversation-file-preview-close').click()],
    ['패널 닫기', (m) => m.one('conversation-files-close').click()],
    ['이름 변경', (m) => m.one('conversation-file-rename').click()],
    ['휴지통으로 옮기기', (m) => m.one('conversation-file-trash').click()],
    ['휴지통 열기', (m) => m.one('conversation-files-trash-open').click()],
    ['새로 고침', (m) => m.one('conversation-files-refresh').click()],
    ['폴더 이동', (m) => m.one('conversation-folder-open').click()],
    ['대화 이동', async (m) => { await m.push(v1Ai('c2')); await m.open(); }],
  ];
  for (const [action, leave] of exits) {
    const m = mount(v1Ai(), {
      artifacts: listing('artifacts', [{ name: 'folder', kind: 'folder' }, { name: 'same.png', kind: 'file' }]),
      'artifacts/folder': listing('artifacts/folder', [{ name: 'same.png', kind: 'file' }]),
    });
    m.hooks.trashList = () => ({ ok: true, trash: { items: [] } });
    await m.open();
    await m.one('conversation-file-preview-open').click();
    const img = m.one('conversation-file-preview-img');
    const note = m.one('conversation-file-preview-note');
    await leave(m);
    await flush();
    assert.equal(img.getAttribute('src'), null, action);
    await img.fire('load');
    await img.fire('error');
    assert.equal(img.hidden, true, action);
    assert.match(note.textContent, /불러오는 중/, action);
    assert.equal(m.all('conversation-file-preview').length, 0, action);
  }
});

test('대화 파일: 클릭으로만 읽고, 폴더는 패널에서 열고 파일은 세션 파일 경로로 내려받는다', async () => {
  const m = mount(v1Ai(), {
    artifacts: (cmd) => cmd.after_name
      ? listing('artifacts', [{ name: '표.pdf', kind: 'file', size: 128 }])
      : listing('artifacts', [{ name: 'pics', kind: 'folder' }, { name: '보고서.html', kind: 'file', size: 2048 }], true),
    'artifacts/pics': listing('artifacts/pics', [{ name: 'a.png', kind: 'file', size: 10 }]),
  });
  await flush();
  assert.equal(m.one('conversation-files').hidden, true);
  assert.deepEqual(m.asked(), [], 'nothing is read before the click');
  await m.open();
  assert.deepEqual(m.asked(), [{ type: 'ai_session_artifacts', conversation_id: 'c1', path: 'artifacts' }]);
  assert.equal(m.one('conversation-files').hidden, false);
  assert.equal(m.one('conversation-files-path').textContent, 'artifacts');
  assert.match(D.text(m.one('conversation-folder-open')), /pics/);
  const link = m.one('conversation-file-download');
  assert.equal(link.tagName, 'A');
  assert.equal(link.attributes.href, SV.fileUrl('c1', 'artifacts/보고서.html'));
  assert.equal(link.attributes.download, '보고서.html');
  assert.equal(link.attributes.target, undefined);
  assert.match(D.text(link), /2\.0 KB/);
  assert.match(m.one('conversation-files-status').textContent, /2개.*더 보기/);
  assert.equal(m.one('conversation-files-more').hidden, false);
  // A new state does not read the folder again.
  await m.push(v1Ai());
  assert.equal(m.asked().length, 1);
  // A folder opens in the panel, and "상위 폴더" goes back.
  await m.one('conversation-folder-open').click();
  await flush();
  assert.equal(m.asked()[1].path, 'artifacts/pics');
  assert.equal(m.one('conversation-files-path').textContent, 'artifacts/pics');
  assert.equal(m.one('conversation-file-download').attributes.href, SV.fileUrl('c1', 'artifacts/pics/a.png'));
  assert.equal(m.one('conversation-files-more').hidden, true);
  assert.equal(m.one('conversation-files-up').disabled, false);
  await m.one('conversation-files-up').click();
  await flush();
  assert.equal(m.asked()[2].path, 'artifacts');
  assert.equal(m.one('conversation-files-up').disabled, true);
  await m.one('conversation-files-more').click();
  await flush();
  assert.deepEqual(m.asked()[3], {
    type: 'ai_session_artifacts', conversation_id: 'c1', path: 'artifacts',
    after_kind: 'file', after_name: '보고서.html',
  });
  assert.deepEqual(m.all('conversation-file-download').map((a) => [a.attributes.download, a.attributes.href]), [
    ['보고서.html', SV.fileUrl('c1', 'artifacts/보고서.html')],
    ['표.pdf', SV.fileUrl('c1', 'artifacts/표.pdf')],
  ]);
  assert.equal(m.one('conversation-files-more').hidden, true);
});

test('대화 파일 더 보기: 이전 대화의 늦은 목록은 새 대화에 나타나지 않는다', async () => {
  let release;
  const m = mount(v1Ai(), {
    artifacts: (cmd) => {
      if (cmd.conversation_id === 'c2') return listing('artifacts', [{ name: 'current.txt', kind: 'file', size: 1 }]);
      if (cmd.after_name) {
        return new Promise((resolve) => {
          release = () => resolve(listing('artifacts', [{ name: 'late.txt', kind: 'file', size: 1 }]));
        });
      }
      return listing('artifacts', [{ name: 'first.txt', kind: 'file', size: 1 }], true);
    },
  });
  await m.open();
  const pending = m.one('conversation-files-more').click();
  await flush();
  assert.equal(m.one('conversation-files-more').disabled, true);
  await m.push(v1Ai('c2'));
  assert.equal(m.one('conversation-files').hidden, true);
  await m.open();
  release();
  await pending;
  const current = m.one('conversation-file-download');
  assert.equal(current.attributes.download, 'current.txt');
  assert.equal(current.attributes.href, SV.fileUrl('c2', 'artifacts/current.txt'));
});

test('대화 파일: 대화를 바꾸거나 닫은 뒤 늦게 온 답은 버린다', async () => {
  let release = null;
  const m = mount(v1Ai(), {
    artifacts: () => new Promise((resolve) => { release = () => resolve(listing('artifacts', [{ name: 'late.txt', kind: 'file', size: 1 }])); }),
  });
  await flush();
  await m.open();
  assert.match(m.one('conversation-files-status').textContent, /불러오는 중/);
  // Another conversation is shown before the answer comes.
  await m.push(v1Ai('c2'));
  assert.equal(m.one('conversation-files').hidden, true);
  release();
  await flush();
  assert.equal(m.one('conversation-files').hidden, true);
  assert.equal(m.all('conversation-file-download').length, 0);
  // Closed by the user: the same.
  await m.open();
  await m.one('conversation-files-close').click();
  release();
  await flush();
  assert.equal(m.one('conversation-files').hidden, true);
  assert.equal(m.all('conversation-file-download').length, 0);
});

const RENAME = 'ai_session_artifact_rename';
const sent = (m) => m.api.commands.filter((c) => c.type === RENAME);

test('대화 파일 이름 변경: 저장하면 한 번만 보내고 폴더를 다시 읽어 새 링크를 보인다', async () => {
  let name = 'a.txt';
  const m = mount(v1Ai(), {
    artifacts: () => listing('artifacts', [{ name, kind: 'file', size: 3 }]),
  });
  await flush();
  await m.open();
  assert.equal(m.all('conversation-file-name-input').length, 0);
  assert.equal(m.one('conversation-file-rename').tagName, 'BUTTON');
  await m.one('conversation-file-rename').click();
  const input = m.one('conversation-file-name-input');
  assert.equal(input.value, 'a.txt');
  assert.match(D.text(m.one('conversation-files')), /이전 대화에 적힌 파일 경로는 자동으로 바뀌지 않습니다/);
  // A value that did not change only closes the field and sends nothing.
  await m.one('conversation-file-name-save').click();
  assert.equal(sent(m).length, 0);
  assert.equal(m.all('conversation-file-name-input').length, 0);
  // Escape in the field cancels it and leaves the panel open.
  await m.one('conversation-file-rename').click();
  await m.one('conversation-file-name-input').fire('keydown', { key: 'Escape' });
  assert.equal(m.all('conversation-file-name-input').length, 0);
  assert.equal(m.one('conversation-files').hidden, false);
  // Changed and saved: one command, the field locked while it waits, then the folder is read again.
  await m.one('conversation-file-rename').click();
  m.one('conversation-file-name-input').value = ' b.txt ';
  const before = m.asked().length;
  name = 'b.txt';
  const saving = m.one('conversation-file-name-save').click();
  await m.one('conversation-file-name-save').click();
  await saving;
  await flush();
  assert.deepEqual(sent(m), [{ type: RENAME, conversation_id: 'c1', path: 'artifacts/a.txt', name: 'b.txt' }]);
  assert.equal(m.asked().length, before + 1);
  assert.equal(m.all('conversation-file-name-input').length, 0);
  assert.equal(m.one('conversation-file-download').attributes.href, SV.fileUrl('c1', 'artifacts/b.txt'));
});

test('대화 파일 이름 변경: 같은 이름이 있어 거절되면 입력값과 옛 파일이 그대로다', async () => {
  const m = mount(v1Ai(), {
    artifacts: listing('artifacts', [{ name: 'a.txt', kind: 'file', size: 3 }, { name: 'b.txt', kind: 'file', size: 4 }]),
  });
  m.hooks.rename = () => ({ ok: false, revision: 1, error: '같은 폴더에 같은 이름의 파일이나 폴더가 이미 있습니다.' });
  await flush();
  await m.open();
  await m.all('conversation-file-rename')[0].click();
  m.one('conversation-file-name-input').value = 'b.txt';
  await m.one('conversation-file-name-save').click();
  await flush();
  assert.equal(sent(m).length, 1);
  assert.equal(m.one('conversation-file-name-input').value, 'b.txt');
  assert.equal(m.one('conversation-file-name-input').disabled, false);
  assert.match(m.one('conversation-file-rename-error').textContent, /이미 있습니다/);
  assert.equal(m.asked().length, 1, 'a refusal does not read the folder again');
  await m.one('conversation-file-name-cancel').click();
  assert.deepEqual(m.all('conversation-file-download').map((a) => a.attributes.download), ['a.txt', 'b.txt']);
});

test('대화 파일 폴더 이름 변경: 하위 폴더에서 입력하고, 종류를 보낸 뒤 새 이름의 폴더를 연다', async () => {
  const parent = 'artifacts/project';
  let name = '자료';
  const m = mount(v1Ai(), {
    artifacts: listing('artifacts', [{ name: 'project', kind: 'folder' }]),
    [parent]: () => listing(parent, [{ name, kind: 'folder' }, { name: 'taken', kind: 'file' }]),
    [`${parent}/최종 자료`]: listing(`${parent}/최종 자료`, [{ name: 'kept.txt', kind: 'file' }]),
  });
  await m.open();
  await m.one('conversation-folder-open').click();
  const opener = m.one('conversation-folder-rename');
  assert.equal(opener.attributes['aria-label'], '자료 이름 변경');
  await opener.click();
  const input = m.one('conversation-file-name-input');
  assert.equal(input.value, '자료');
  assert.match(m.one('conversation-file-rename-note').textContent, /폴더와 그 안의 파일 경로/);
  await input.fire('keydown', { key: 'Escape' });
  assert.equal(m.all('conversation-file-name-input').length, 0);
  assert.equal(input.doc.activeElement, m.one('conversation-folder-rename'));
  assert.equal(sent(m).length, 0);

  await m.one('conversation-folder-rename').click();
  const draft = m.one('conversation-file-name-input');
  draft.value = 'taken';
  m.hooks.rename = () => ({ ok: false, error: '같은 폴더에 같은 이름의 파일이나 폴더가 이미 있습니다.' });
  await m.one('conversation-file-name-save').click();
  assert.equal(draft.value, 'taken');
  assert.equal(draft.disabled, false);
  assert.match(m.one('conversation-file-rename-error').textContent, /이미 있습니다/);

  let finish;
  m.hooks.rename = () => new Promise((resolve) => { finish = resolve; });
  draft.value = ' 최종 자료 ';
  const saving = draft.fire('keydown', { key: 'Enter' });
  await m.one('conversation-file-name-save').click();
  assert.equal(draft.disabled, true);
  assert.equal(m.one('conversation-file-rename').disabled, true);
  assert.deepEqual(sent(m), ['taken', '최종 자료'].map((name) => ({
    type: RENAME, conversation_id: 'c1', path: `${parent}/자료`, name, entry_kind: 'folder',
  })));
  name = '최종 자료';
  finish({ ok: true, renamed: { path: `${parent}/${name}`, name } });
  await saving;
  await flush();
  assert.equal(m.asked().at(-1).path, parent);
  assert.equal(m.one('conversation-folder-open').attributes.title, `${parent}/${name}`);
  await opener.click();
  assert.equal(m.all('conversation-file-name-input').length, 0, 'detached old row cannot open the editor');
  await m.one('conversation-folder-open').click();
  assert.equal(m.one('conversation-file-download').attributes.href, SV.fileUrl('c1', `${parent}/${name}/kept.txt`));
});

const MOVE = 'ai_session_artifact_move';
const moveCommands = (m) => m.api.commands.filter((c) => c.type === MOVE);
const listedFile = (name) => ({ name, kind: 'file' });
const listedFolder = (name) => ({ name, kind: 'folder' });
const openListedFolder = (m, path) => m.all('conversation-folder-open').find((row) => row.attributes.title === path).click();

test('대화 파일 이동: 다른 폴더를 다시 고르고 더 보기로 찾은 대상의 새 경로를 확인한다', async () => {
  const source = 'artifacts/origin/memo.txt';
  const destination = 'artifacts/target/deep';
  let moved = false;
  const m = mount(v1Ai(), {
    artifacts: (command) => command.after_name
      ? listing('artifacts', [listedFolder('target')])
      : listing('artifacts', [listedFolder('origin'), listedFolder('same')], true),
    'artifacts/origin': listing('artifacts/origin', [listedFile('memo.txt')]),
    'artifacts/same': listing('artifacts/same', [listedFile('memo.txt')]),
    'artifacts/target': listing('artifacts/target', [listedFolder('deep')]),
    [destination]: () => listing(destination, moved ? [listedFile('memo.txt')] : []),
  });
  m.hooks.move = (command) => {
    if (command.destination === 'artifacts/same') return { ok: false, error: '대상 폴더에 같은 이름의 항목이 이미 있습니다.' };
    moved = true;
    return { ok: true, moved: { path: `${destination}/memo.txt`, name: 'memo.txt' } };
  };
  await m.open();
  await openListedFolder(m, 'artifacts/origin');
  assert.equal(m.one('conversation-file-move').attributes['aria-label'], 'memo.txt 이동');
  await m.one('conversation-file-move').click();
  assert.match(m.one('conversation-files-move-note').textContent, /memo\.txt.*파일을/);
  assert.equal(m.one('conversation-files-move-confirm').disabled, true);
  assert.equal(m.one('conversation-files-new-folder').disabled, true);
  assert.equal(m.one('conversation-files-add').disabled, true);
  assert.equal(m.all('conversation-file-download').length, 0);
  assert.deepEqual(moveCommands(m), []);
  await m.one('conversation-files-up').click();
  await openListedFolder(m, 'artifacts/same');
  await m.one('conversation-files-move-confirm').click();
  assert.match(m.one('conversation-files-move-error').textContent, /같은 이름/);
  assert.equal(m.one('conversation-files-move').hidden, false);
  assert.equal(m.one('conversation-files-path').textContent, 'artifacts/same');

  await m.one('conversation-files-up').click();
  assert.equal(m.one('conversation-files-move-error').hidden, true);
  const folders = () => m.all('conversation-folder-open').map((row) => row.attributes.title);
  assert.deepEqual(folders(), ['artifacts/origin', 'artifacts/same']);
  await m.one('conversation-files-more').click();
  assert.deepEqual(m.asked().at(-1), {
    type: 'ai_session_artifacts', conversation_id: 'c1', path: 'artifacts', after_kind: 'folder', after_name: 'same',
  });
  assert.deepEqual(folders(), ['artifacts/origin', 'artifacts/same', 'artifacts/target']);
  await openListedFolder(m, 'artifacts/target');
  await openListedFolder(m, destination);
  await m.one('conversation-files-move-confirm').click();
  assert.equal(m.one('conversation-files-move').hidden, true);
  assert.equal(m.one('conversation-files-path').textContent, destination);
  assert.equal(m.asked().at(-1).path, destination);
  assert.match(m.one('conversation-files-notice').textContent, /artifacts\/target\/deep\/memo\.txt/);
  assert.equal(m.one('conversation-file-download').attributes.href, SV.fileUrl('c1', `${destination}/memo.txt`));
  assert.deepEqual(moveCommands(m), ['artifacts/same', destination].map((folder) => ({
    type: MOVE, conversation_id: 'c1', path: source, destination: folder, entry_kind: 'file',
  })));
});

test('대화 파일 이동: 폴더 자신은 대상에서 빼고 상위 폴더로 한 번만 이동한다', async () => {
  let moved = false;
  let finish = null;
  const m = mount(v1Ai(), {
    artifacts: () => listing('artifacts', [listedFolder('origin'), ...(moved ? [listedFolder('자료')] : [])]),
    'artifacts/origin': listing('artifacts/origin', [listedFolder('자료')]),
    'artifacts/자료': listing('artifacts/자료', [listedFolder('nested')]),
    'artifacts/자료/nested': listing('artifacts/자료/nested', [listedFile('keep.txt')]),
  });
  m.hooks.move = () => new Promise((resolve) => { finish = resolve; });
  await m.open();
  await openListedFolder(m, 'artifacts/origin');
  await m.one('conversation-folder-move').click();
  assert.equal(m.one('conversation-files-move-confirm').disabled, true);
  assert.equal(m.one('conversation-folder-open').disabled, true);
  await m.one('conversation-folder-open').click();
  assert.equal(m.asked().at(-1).path, 'artifacts/origin');
  await m.one('conversation-files-up').click();
  const pending = m.one('conversation-files-move-confirm').click();
  await m.one('conversation-files-move-confirm').click();
  assert.equal(m.one('conversation-files-move-cancel').disabled, true);
  assert.equal(m.one('conversation-files-refresh').disabled, true);
  assert.deepEqual(moveCommands(m), [{
    type: MOVE, conversation_id: 'c1', path: 'artifacts/origin/자료', destination: 'artifacts', entry_kind: 'folder',
  }]);
  moved = true;
  finish({ ok: true, moved: { path: 'artifacts/자료', name: '자료' } });
  await pending;
  assert.equal(m.one('conversation-files-move').hidden, true);
  await openListedFolder(m, 'artifacts/자료');
  await openListedFolder(m, 'artifacts/자료/nested');
  assert.equal(m.one('conversation-file-download').attributes.href, SV.fileUrl('c1', 'artifacts/자료/nested/keep.txt'));
});

test('대화 파일 이동: 취소하면 이미 읽은 출발 폴더의 페이지를 복원하고 늦은 대상 읽기를 버린다', async () => {
  let finish = null;
  const m = mount(v1Ai(), {
    artifacts: listing('artifacts', [listedFolder('origin'), listedFolder('slow')]),
    'artifacts/origin': (command) => command.after_name
      ? listing('artifacts/origin', [listedFile('second.txt')])
      : listing('artifacts/origin', [listedFile('first.txt')], true),
    'artifacts/slow': () => new Promise((resolve) => { finish = resolve; }),
  });
  await m.open();
  await openListedFolder(m, 'artifacts/origin');
  await m.one('conversation-files-more').click();
  await m.all('conversation-file-move')[1].click();
  await m.one('conversation-files-up').click();
  const opening = openListedFolder(m, 'artifacts/slow');
  await m.one('conversation-files-move-cancel').click();
  assert.equal(m.one('conversation-files-move').hidden, true);
  assert.equal(m.one('conversation-files-path').textContent, 'artifacts/origin');
  assert.deepEqual(m.all('conversation-file-download').map((row) => row.attributes.download), ['first.txt', 'second.txt']);
  finish(listing('artifacts/slow', [listedFile('late.txt')]));
  await opening;
  assert.deepEqual(m.all('conversation-file-download').map((row) => row.attributes.download), ['first.txt', 'second.txt']);
  assert.deepEqual(moveCommands(m), []);
});

test('대화 파일 이동: 대화 전환이나 삭제 뒤에 도착한 이동 응답으로 패널을 다시 열지 않는다', async () => {
  const gone = v1Ai();
  gone.workspace.conversations = gone.workspace.conversations.filter((c) => c.id !== 'c1');
  for (const next of [v1Ai('c2'), gone]) {
    let finish = null;
    const m = mount(v1Ai(), {
      artifacts: listing('artifacts', [listedFolder('target'), listedFile('memo.txt')]),
      'artifacts/target': listing('artifacts/target', []),
    });
    m.hooks.move = () => new Promise((resolve) => { finish = resolve; });
    await m.open();
    await m.one('conversation-file-move').click();
    await openListedFolder(m, 'artifacts/target');
    const pending = m.one('conversation-files-move-confirm').click();
    await m.push(next);
    assert.equal(m.one('conversation-files').hidden, true);
    finish({ ok: true, moved: { path: 'artifacts/target/memo.txt', name: 'memo.txt' } });
    await pending;
    assert.equal(m.one('conversation-files').hidden, true);
    assert.equal(m.one('conversation-files-notice').hidden, true);
    assert.equal(m.asked().length, 2);
  }
});

test('대화 파일 이름 변경: 대화를 바꾸거나 패널을 닫은 뒤 늦게 온 답은 새 화면을 바꾸지 않는다', async () => {
  let release = null;
  const m = mount(v1Ai(), {
    artifacts: listing('artifacts', [{ name: 'a.txt', kind: 'file', size: 3 }]),
  });
  m.hooks.rename = () => new Promise((resolve) => { release = () => resolve({ ok: true, revision: 1, renamed: { path: 'artifacts/z.txt', name: 'z.txt' } }); });
  await flush();
  await m.open();
  await m.one('conversation-file-rename').click();
  m.one('conversation-file-name-input').value = 'z.txt';
  m.one('conversation-file-name-save').click();
  await flush();
  assert.equal(m.one('conversation-file-name-input').disabled, true);
  assert.equal(m.one('conversation-files-refresh').disabled, true);
  // Another conversation comes on the screen before the answer.
  await m.push(v1Ai('c2'));
  assert.equal(m.one('conversation-files').hidden, true);
  release();
  await flush();
  assert.equal(m.one('conversation-files').hidden, true);
  assert.equal(m.asked().length, 1, 'the late answer reads nothing');
  assert.equal(m.all('conversation-file-name-input').length, 0);
  // Back in the first conversation the panel opens fresh, and a closed panel ignores the answer as well.
  await m.push(v1Ai('c1'));
  await m.open();
  await m.one('conversation-file-rename').click();
  m.one('conversation-file-name-input').value = 'y.txt';
  m.one('conversation-file-name-save').click();
  await flush();
  const askedBefore = m.asked().length;
  m.one('conversation-files-close').click();
  release();
  await flush();
  assert.equal(m.one('conversation-files').hidden, true);
  assert.equal(m.asked().length, askedBefore);
});

const ADD = 'ai_session_artifact_add';
const added = (m) => m.api.commands.filter((c) => c.type === ADD);
// A chosen file as the page sees it; `read` may hold the read of its bytes.
const pick = (name, bytes, read) => ({ name, size: bytes.length, arrayBuffer: read || (async () => Uint8Array.from(bytes).buffer) });
const choose = async (m, ...files) => {
  await m.one('conversation-files-add').click();
  const input = m.one('conversation-files-add-input');
  input.files = files;
  await input.fire('change');
  await flush();
};

const binaryLimit = 16 * 1024 * 1024;
const binaryId = 'b690ab3d-39bb-4b78-b115-20213b5e2f47';
const binaryFile = (name, bytes) => ({ name, size: bytes.byteLength, arrayBuffer: async () => bytes });
const binaryReply = (path, name, size) => new Response(JSON.stringify({ ok: true, added: { path, name, size } }));
function binaryAi() {
  const ai = v1Ai(binaryId);
  ai.workspace.conversations.find((conversation) => conversation.id === 'c1').id = binaryId;
  return ai;
}

test('대화 파일 추가: 바이너리 브리지로 16 MiB 원본과 한글 경로를 승인 후에만 전달한다', async () => {
  const requests = [];
  const folder = 'artifacts/사진 #1';
  const name = '보고서 + 100%.bin';
  const bytes = new Uint8Array(binaryLimit);
  bytes[1] = 255;
  bytes[binaryLimit - 1] = 128;
  const m = mount(binaryAi(), {
    artifacts: listing('artifacts', [{ name: '사진 #1', kind: 'folder' }]),
    [folder]: listing(folder, []),
  }, undefined, async (url, init) => {
    requests.push({ url, init });
    return binaryReply(`${folder}/${name}`, name, bytes.length);
  });
  await m.open();
  await m.one('conversation-folder-open').click();
  await flush();
  assert.match(m.one('conversation-files-add').attributes.title, /16 MiB\(16,777,216바이트\)/);
  let reads = 0;
  const file = { name: '원본.bin', size: bytes.length, arrayBuffer: async () => { reads += 1; return bytes.buffer; } };
  await choose(m, { ...file, size: binaryLimit + 1 });
  assert.match(m.one('conversation-file-add-error').textContent, /16 MiB/);
  assert.equal(m.all('conversation-file-add-form').length, 0);
  await choose(m, file);
  assert.match(m.one('conversation-file-add-note').textContent, /16,777,216 B/);
  assert.equal(reads, 0);
  assert.equal(requests.length, 0);
  m.one('conversation-file-add-name').value = name;
  await m.one('conversation-file-add-save').click();
  await flush();
  assert.equal(reads, 1);
  assert.equal(requests.length, 1);
  const [{ url, init }] = requests;
  assert.equal(url, NARU_API + '/v1/session-artifact');
  assert.equal(init.method, 'POST');
  assert.equal(init.redirect, 'error');
  const headers = new Headers(init.headers);
  assert.equal(headers.get('Content-Type'), 'application/octet-stream');
  assert.equal(headers.get('X-Naru-Conversation-Id'), binaryId);
  assert.equal(headers.get('X-Naru-Artifact-Path'), encodeURIComponent(folder));
  assert.equal(headers.get('X-Naru-File-Name'), encodeURIComponent(name));
  assert.equal(init.body, bytes.buffer);
  assert.deepEqual(added(m), []);
  assert.match(m.one('conversation-file-add-done').textContent, /보고서 \+ 100%/);
});

test('여러 대화 파일 추가: 바이너리 한도를 검토하고 실제 크기가 다른 파일은 전송 전에 거절한다', async () => {
  let overReads = 0;
  const bodies = [];
  const limitBytes = new ArrayBuffer(binaryLimit);
  const empty = new ArrayBuffer(0);
  const m = mount(binaryAi(), { artifacts: listing('artifacts', []) }, undefined, async (_url, init) => {
    bodies.push(init.body);
    const name = decodeURIComponent(new Headers(init.headers).get('X-Naru-File-Name'));
    return binaryReply(`artifacts/${name}`, name, init.body.byteLength);
  });
  await m.open();
  await choose(m,
    binaryFile('한도.bin', limitBytes),
    { name: '초과.bin', size: binaryLimit + 1, arrayBuffer: async () => { overReads += 1; return empty; } },
    { ...binaryFile('크기변경.bin', empty), size: 1 },
    binaryFile('빈 파일.txt', empty),
  );
  assert.match(m.one('artifact-add-batch-note').textContent, /16 MiB/);
  assert.deepEqual(m.all('artifact-add-batch-file').map(D.text), [
    '한도.bin\n16,777,216 B', '초과.bin\n16,777,217 B (추가 불가)', '크기변경.bin\n1 B', '빈 파일.txt\n0 B',
  ]);
  assert.deepEqual(bodies, []);
  await m.one('artifact-add-batch-confirm').click();
  assert.equal(bodies.length, 1);
  assert.equal(bodies[0], limitBytes);
  assert.match(m.one('artifact-add-batch-error').textContent, /초과\.bin.*16 MiB/);
  await m.one('artifact-add-batch-skip').click();
  assert.match(m.one('artifact-add-batch-error').textContent, /크기가 다릅니다/);
  assert.equal(bodies.length, 1);
  await m.one('artifact-add-batch-skip').click();
  await flush();
  assert.equal(overReads, 0);
  assert.equal(bodies.length, 2);
  assert.equal(bodies[1], empty);
  assert.deepEqual(added(m), []);
  assert.match(m.one('conversation-files-notice').textContent, /파일 2개를 추가했습니다.*2개를 건너뛰었습니다/);
});

test('대화 파일 추가: 바이너리 응답이 끊겨도 JSON 명령으로 다시 쓰지 않는다', async () => {
  let requests = 0;
  const m = mount(binaryAi(), { artifacts: listing('artifacts', []) }, undefined, async () => {
    requests += 1;
    return { status: 200, text: async () => { throw new Error('response connection closed'); } };
  });
  await m.open();
  await choose(m, binaryFile('a.bin', Uint8Array.of(1).buffer));
  await m.one('conversation-file-add-save').click();
  await flush();
  assert.equal(requests, 1);
  assert.deepEqual(added(m), []);
  assert.match(m.one('conversation-file-add-error').textContent, /예상하지 못한 응답/);
  assert.equal(m.asked().length, 1);
});

test('대화 파일 추가: 화면 분리나 대화 변경 중 끝난 바이너리 읽기는 전송하지 않는다', async () => {
  for (const batch of [false, true]) {
    let finishRead;
    let requests = 0;
    const m = mount(binaryAi(), { artifacts: listing('artifacts', []) }, undefined, async () => {
      requests += 1;
      return binaryReply('artifacts/a.bin', 'a.bin', 1);
    });
    await m.open();
    const waiting = { name: 'a.bin', size: 1, arrayBuffer: () => new Promise((resolve) => { finishRead = resolve; }) };
    await choose(m, waiting, ...(batch ? [binaryFile('b.bin', new ArrayBuffer(0))] : []));
    const writing = m.one(batch ? 'artifact-add-batch-confirm' : 'conversation-file-add-save').click();
    await flush();
    if (batch) await m.push(v1Ai('c2'));
    else m.doc.app.removeChild(m.one('shell'));
    finishRead(Uint8Array.of(1).buffer);
    await writing;
    await flush();
    assert.equal(requests, 0);
    assert.deepEqual(added(m), []);
    assert.equal(m.asked().length, 1);
  }
});

test('대화 파일 추가: 고르고 확인해야 한 번만 보내고, 지금 보이는 하위 폴더에 이진 내용 그대로 넣는다', async () => {
  let entries = [];
  const m = mount(v1Ai(), {
    artifacts: listing('artifacts', [{ name: 'pics', kind: 'folder' }]),
    'artifacts/pics': () => listing('artifacts/pics', entries),
  });
  await flush();
  await m.open();
  await m.one('conversation-folder-open').click();
  await flush();
  const button = m.one('conversation-files-add');
  assert.equal(button.disabled, false);
  assert.match(button.attributes.title, /최대 1 MiB\(1,048,576바이트\)/);
  assert.equal(m.one('conversation-files-add-input').attributes.type, 'file');
  const bytes = [0, 255, 35, 10, 0x80];
  await choose(m, pick('보고 서 #1.bin', bytes));
  // Only asked: nothing is read or sent before 추가.
  assert.equal(added(m).length, 0);
  assert.equal(m.one('conversation-file-add-name').value, '보고 서 #1.bin');
  assert.match(m.one('conversation-file-add-note').textContent, /artifacts\/pics 폴더에 추가합니다/);
  assert.match(m.one('conversation-file-add-note').textContent, /최대 1 MiB/);
  assert.match(m.one('conversation-file-add-note').textContent, /모델에 보내지 않습니다/);
  entries = [{ name: '보고 서 #1.bin', kind: 'file', size: bytes.length }];
  const before = m.asked().length;
  const saving = m.one('conversation-file-add-save').click();
  await m.one('conversation-file-add-save').click();
  await saving;
  await flush();
  assert.deepEqual(added(m), [{
    type: ADD, conversation_id: 'c1', path: 'artifacts/pics', name: '보고 서 #1.bin', data_base64: Buffer.from(bytes).toString('base64'),
  }]);
  assert.equal(m.asked().length, before + 1, 'the folder is read again after a success');
  assert.equal(m.all('conversation-file-add-form').length, 0);
  assert.match(m.one('conversation-file-add-done').textContent, /보고 서 #1\.bin/);
  assert.equal(m.one('conversation-file-download').attributes.href, SV.fileUrl('c1', 'artifacts/pics/보고 서 #1.bin'));
  // Nothing went to the composer or to a run.
  assert.equal(m.api.commands.filter((c) => /^ai_(send|attach)/.test(c.type)).length, 0);
});

test('대화 파일 추가: 빈 루트 폴더에 빈 파일도 넣고, 너무 큰 파일은 보내지 않고 한도를 알린다', async () => {
  const m = mount(v1Ai(), { artifacts: listing('artifacts', []) });
  await flush();
  await m.open();
  assert.match(m.one('conversation-files-status').textContent, /파일이 없습니다/);
  assert.equal(m.one('conversation-files-add').disabled, false);
  await choose(m, { name: 'big.bin', size: 1048577, arrayBuffer: async () => { throw new Error('must not be read'); } });
  assert.equal(added(m).length, 0);
  assert.equal(m.all('conversation-file-add-form').length, 0);
  assert.match(m.one('conversation-file-add-error').textContent, /1 MiB\(1,048,576바이트\) 이하/);
  await choose(m, pick('빈 파일.txt', []));
  assert.equal(m.one('conversation-file-add-error').hidden, true);
  await m.one('conversation-file-add-save').click();
  await flush();
  assert.deepEqual(added(m), [{ type: ADD, conversation_id: 'c1', path: 'artifacts', name: '빈 파일.txt', data_base64: '' }]);
});

test('대화 파일 추가: 취소와 Esc는 아무것도 보내지 않고, 이름이 겹치면 고쳐서 다시 추가한다', async () => {
  const m = mount(v1Ai(), { artifacts: listing('artifacts', [{ name: 'a.txt', kind: 'file', size: 1 }]) });
  let refuse = true;
  m.hooks.add = (cmd) => (refuse
    ? { ok: false, revision: 1, error: '같은 폴더에 같은 이름의 파일이나 폴더가 이미 있습니다. 다른 이름으로 추가해 주세요.' }
    : { ok: true, revision: 1, added: { path: `artifacts/${cmd.name}`, name: cmd.name, size: 1 } });
  await flush();
  await m.open();
  await choose(m, pick('a.txt', [1]));
  await m.one('conversation-file-add-cancel').click();
  assert.equal(m.all('conversation-file-add-form').length, 0);
  await choose(m, pick('a.txt', [1]));
  await m.one('conversation-file-add-name').fire('keydown', { key: 'Escape' });
  assert.equal(m.all('conversation-file-add-form').length, 0);
  assert.equal(m.one('conversation-files').hidden, false, 'Escape in the field leaves the panel open');
  assert.equal(added(m).length, 0);
  // A collision: the question stays, with the sentence of the core, and the name can be changed.
  await choose(m, pick('a.txt', [1]));
  await m.one('conversation-file-add-save').click();
  await flush();
  assert.equal(added(m).length, 1);
  assert.match(m.one('conversation-file-add-error').textContent, /이미 있습니다/);
  assert.equal(m.one('conversation-file-add-name').disabled, false);
  assert.equal(m.asked().length, 1, 'a refusal does not read the folder again');
  refuse = false;
  m.one('conversation-file-add-name').value = ' a (2).txt ';
  await m.one('conversation-file-add-name').fire('keydown', { key: 'Enter' });
  await flush();
  assert.equal(added(m)[1].name, 'a (2).txt');
  assert.equal(m.all('conversation-file-add-form').length, 0);
  assert.equal(m.one('conversation-file-add-error').hidden, true);
});

test('대화 파일 추가: 대화를 바꾸거나 패널을 닫은 뒤 늦게 온 읽기와 답은 새 화면을 바꾸지 않는다', async () => {
  let release = null;
  const m = mount(v1Ai(), { artifacts: listing('artifacts', []) });
  m.hooks.add = () => new Promise((resolve) => { release = () => resolve({ ok: true, revision: 1, added: { path: 'artifacts/late.txt', name: 'late.txt', size: 1 } }); });
  await flush();
  await m.open();
  await choose(m, pick('late.txt', [1]));
  m.one('conversation-file-add-save').click();
  await flush();
  assert.equal(added(m).length, 1);
  assert.equal(m.one('conversation-file-add-name').disabled, true);
  assert.equal(m.one('conversation-files-refresh').disabled, true);
  assert.equal(m.one('conversation-files-add').disabled, true);
  await m.push(v1Ai('c2'));
  assert.equal(m.one('conversation-files').hidden, true);
  release();
  await flush();
  assert.equal(m.one('conversation-files').hidden, true);
  assert.equal(m.asked().length, 1, 'the late answer reads nothing');
  // Back in the first conversation: a fresh panel, no question and no note of the late add.
  await m.push(v1Ai('c1'));
  await m.open();
  assert.equal(m.all('conversation-file-add-form').length, 0);
  assert.equal(m.one('conversation-file-add-done').hidden, true);
  await m.one('conversation-files-add').click();
  await m.one('conversation-files-refresh').click();
  await flush();
  const stalePicker = m.one('conversation-files-add-input');
  stalePicker.files = [pick('returned-to-new-folder.txt', [1])];
  await stalePicker.fire('change');
  assert.equal(m.all('conversation-file-add-form').length, 0, 'old picker cannot fill a refreshed panel');
  // A read of the file that ends after the panel closed sends nothing.
  let finishRead = null;
  await choose(m, pick('slow.txt', [1], () => new Promise((resolve) => { finishRead = () => resolve(Uint8Array.of(1).buffer); })));
  m.one('conversation-file-add-save').click();
  await flush();
  await m.one('conversation-files-close').click();
  finishRead();
  await flush();
  assert.equal(added(m).length, 1);
  assert.equal(m.one('conversation-files').hidden, true);
});

test('여러 대화 파일 추가: 승인 전에 이름과 크기 및 대상만 표시하고, 기다렸다가 다음 파일을 읽는다', async () => {
  const contents = [];
  const entries = [];
  let finishWrite;
  const m = mount(v1Ai(), {
    artifacts: listing('artifacts', [{ name: 'pics', kind: 'folder' }]),
    'artifacts/pics': () => listing('artifacts/pics', entries),
  });
  m.hooks.add = (cmd) => {
    const ok = () => {
      entries.push({ kind: 'file', name: cmd.name, size: 1 });
      return { ok: true };
    };
    return cmd.name === 'a.bin' ? new Promise((resolve) => { finishWrite = () => resolve(ok()); }) : ok();
  };
  await m.open();
  await m.one('conversation-folder-open').click();
  await flush();
  assert.ok(Object.hasOwn(m.one('conversation-files-add-input').attributes, 'multiple'));
  await choose(m,
    pick('a.bin', [255], async () => { contents.push('a.bin'); return Uint8Array.of(255).buffer; }),
    pick('빈 문서.txt', [], async () => { contents.push('빈 문서.txt'); return new ArrayBuffer(0); }),
  );
  const confirm = m.one('artifact-add-batch-confirm');
  assert.equal(confirm.textContent, '2개 파일 추가');
  assert.equal(m.all('conversation-file-add-form').length, 0);
  assert.match(m.one('artifact-add-batch-note').textContent, /artifacts\/pics 폴더에 파일 2개.*파일당 최대 1 MiB/);
  assert.deepEqual(m.all('artifact-add-batch-file').map(D.text), ['a.bin\n1 B', '빈 문서.txt\n0 B']);
  assert.deepEqual(contents, []);
  assert.deepEqual(added(m), []);
  assert.equal(m.one('conversation-files-up').disabled, true);
  const finished = confirm.click();
  await flush();
  await confirm.click();
  assert.deepEqual(contents, ['a.bin']);
  assert.deepEqual(added(m), [{ type: ADD, conversation_id: 'c1', path: 'artifacts/pics', name: 'a.bin', data_base64: '/w==' }]);
  finishWrite();
  await finished;
  await flush();
  assert.deepEqual(contents, ['a.bin', '빈 문서.txt']);
  assert.deepEqual(added(m)[1], { type: ADD, conversation_id: 'c1', path: 'artifacts/pics', name: '빈 문서.txt', data_base64: '' });
  assert.deepEqual(m.asked().map((cmd) => cmd.path), ['artifacts', 'artifacts/pics', 'artifacts/pics']);
  assert.equal(m.all('artifact-add-batch').length, 0);
  assert.match(m.one('conversation-files-notice').textContent, /파일 2개를 추가했습니다/);
  assert.equal(m.all('conversation-file-download').length, 2);
});

test('여러 대화 파일 추가: 같은 이름과 잘못된 이름을 고치고 크기 제한 파일은 건너뛴다', async () => {
  const m = mount(v1Ai(), { artifacts: listing('artifacts', []) });
  const saved = new Set();
  let overReads = 0;
  m.hooks.add = (cmd) => {
    if (saved.has(cmd.name)) return { ok: false, error: '이미 있습니다.' };
    if (cmd.name === 'CON') return { ok: false, error: '파일 이름으로 쓸 수 없는 이름입니다.' };
    saved.add(cmd.name);
    return { ok: true };
  };
  await m.open();
  await choose(m, pick('a.txt', [1]), pick('a.txt', [2]), pick('CON', [3]),
    { name: '큰 파일.bin', size: 1048577, arrayBuffer: async () => { overReads += 1; return new ArrayBuffer(0); } },
    { name: '읽은 크기가 다른 파일.bin', size: 1, arrayBuffer: async () => new ArrayBuffer(1048577) },
    pick('마지막.txt', [4]),
  );
  assert.match(D.text(m.all('artifact-add-batch-file')[3]), /추가 불가/);
  const confirm = m.one('artifact-add-batch-confirm');
  await confirm.click();
  assert.match(m.one('artifact-add-batch-error').textContent, /a\.txt.*이미 있습니다/);
  assert.match(m.one('artifact-add-batch-status').textContent, /1개 추가, 0개 건너뜀/);
  const name = m.one('artifact-add-batch-name');
  assert.equal(name.value, 'a.txt');
  name.value = ' a-2.txt ';
  await confirm.click();
  assert.match(m.one('artifact-add-batch-error').textContent, /CON.*쓸 수 없는 이름/);
  name.value = '새 이름.txt';
  await name.fire('keydown', { key: 'Enter' });
  assert.match(m.one('artifact-add-batch-error').textContent, /큰 파일\.bin.*1 MiB/);
  assert.equal(name.hidden, true);
  const skip = m.one('artifact-add-batch-skip');
  await skip.click();
  assert.match(m.one('artifact-add-batch-error').textContent, /읽은 크기가 다른 파일\.bin.*1 MiB/);
  await skip.click();
  await flush();
  assert.equal(overReads, 0);
  assert.deepEqual(added(m).map((cmd) => cmd.name), ['a.txt', 'a.txt', 'a-2.txt', 'CON', '새 이름.txt', '마지막.txt']);
  assert.deepEqual([...saved], ['a.txt', 'a-2.txt', '새 이름.txt', '마지막.txt']);
  assert.match(m.one('conversation-files-notice').textContent, /파일 4개를 추가했습니다.*2개를 건너뛰었습니다/);
  assert.equal(m.all('artifact-add-batch').length, 0);
});

test('여러 대화 파일 추가: 큰 선택도 페이지로 전체를 확인하고 취소하면 읽지 않는다', async () => {
  const m = mount(v1Ai(), { artifacts: listing('artifacts', []) });
  let reads = 0;
  const items = Array.from({ length: 47 }, (_, i) => pick(`file-${i + 1}.txt`, [], async () => { reads += 1; return new ArrayBuffer(0); }));
  await m.open();
  await choose(m, ...items);
  const reviewRows = () => m.all('artifact-add-batch-file');
  assert.equal(reviewRows().length, 20);
  const next = m.one('artifact-add-batch-next');
  await next.click();
  await next.click();
  assert.equal(next.disabled, true);
  assert.equal(reviewRows().length, 7);
  assert.match(D.text(reviewRows()[6]), /file-47\.txt/);
  await m.one('artifact-add-batch-previous').click();
  assert.match(D.text(reviewRows()[0]), /file-21\.txt/);
  await m.one('conversation-files').fire('keydown', { key: 'Escape' });
  assert.equal(m.one('conversation-files').hidden, false);
  assert.equal(m.all('artifact-add-batch').length, 0);
  assert.equal(reads, 0);
  assert.deepEqual(added(m), []);
  assert.equal(m.doc.activeElement, m.one('conversation-files-add'));
});

test('여러 대화 파일 추가: 취소하면 보낸 파일의 결과만 반영하고 남은 파일에는 접근하지 않는다', async () => {
  const m = mount(v1Ai(), { artifacts: listing('artifacts', []) });
  let finishWrite;
  let laterReads = 0;
  m.hooks.add = () => new Promise((resolve) => { finishWrite = () => resolve({ ok: true }); });
  await m.open();
  await choose(m, pick('저장 중.txt', [1]), pick('남은 파일.txt', [2], async () => { laterReads += 1; return Uint8Array.of(2).buffer; }));
  const finished = m.one('artifact-add-batch-confirm').click();
  await flush();
  assert.equal(added(m).length, 1);
  await m.one('artifact-add-batch-cancel').click();
  assert.match(m.one('artifact-add-batch-status').textContent, /현재 저장 중인 파일을 마치면 중단/);
  finishWrite();
  await finished;
  await flush();
  assert.equal(laterReads, 0);
  assert.equal(added(m).length, 1);
  assert.equal(m.asked().length, 2);
  assert.equal(m.all('artifact-add-batch').length, 0);
  assert.match(m.one('conversation-files-notice').textContent, /중단했습니다.*1개 추가.*1개 미처리/);
});

test('여러 대화 파일 추가: 읽는 동안 취소, 닫기, 대화 변경, 화면 분리 시 나머지 파일을 읽거나 저장하지 않는다', async () => {
  for (const leave of [
    (m) => m.one('artifact-add-batch-cancel').click(),
    (m) => m.one('conversation-files-close').click(),
    (m) => m.push(v1Ai('c2')),
    (m) => m.doc.app.removeChild(m.one('shell')),
  ]) {
    const m = mount(v1Ai(), { artifacts: listing('artifacts', []) });
    let finishRead;
    let laterReads = 0;
    await m.open();
    await choose(m,
      pick('읽는 중.txt', [1], () => new Promise((resolve) => { finishRead = () => resolve(Uint8Array.of(1).buffer); })),
      pick('다음.txt', [2], async () => { laterReads += 1; return Uint8Array.of(2).buffer; }),
    );
    const finished = m.one('artifact-add-batch-confirm').click();
    await flush();
    await leave(m);
    finishRead();
    await finished;
    await flush();
    assert.equal(laterReads, 0);
    assert.deepEqual(added(m), []);
    assert.equal(m.asked().length, 1);
    assert.equal(m.all('artifact-add-batch').length, 0);
  }
});

const MAKE = 'ai_session_artifact_create_folder';
const made = (m) => m.api.commands.filter((c) => c.type === MAKE);

test('새 폴더: 이름을 입력해 만들면 한 번만 보내고, 지금 보이는 하위 폴더에 머물며 다시 읽는다', async () => {
  let entries = [];
  const m = mount(v1Ai(), {
    artifacts: listing('artifacts', [{ name: 'pics', kind: 'folder' }]),
    'artifacts/pics': () => listing('artifacts/pics', entries),
  });
  await flush();
  await m.open();
  await m.one('conversation-folder-open').click();
  await flush();
  await m.one('conversation-files-new-folder').click();
  assert.equal(made(m).length, 0, 'nothing is sent before 만들기');
  assert.match(m.one('conversation-folder-new-note').textContent, /artifacts\/pics 폴더 안에/);
  // Cancel and Escape send nothing.
  await m.one('conversation-folder-new-cancel').click();
  assert.equal(m.all('conversation-folder-new-form').length, 0);
  await m.one('conversation-files-new-folder').click();
  await m.one('conversation-folder-new-name').fire('keydown', { key: 'Escape' });
  assert.equal(m.all('conversation-folder-new-form').length, 0);
  assert.equal(m.one('conversation-files').hidden, false);
  // Empty name: asked again, nothing sent.
  await m.one('conversation-files-new-folder').click();
  await m.one('conversation-folder-new-save').click();
  assert.equal(made(m).length, 0);
  assert.match(m.one('conversation-folder-new-error').textContent, /입력해 주세요/);
  m.one('conversation-folder-new-name').value = ' 새 폴더 #1 ';
  entries = [{ name: '새 폴더 #1', kind: 'folder' }];
  const before = m.asked().length;
  const saving = m.one('conversation-folder-new-save').click();
  await m.one('conversation-folder-new-save').click();
  await saving;
  await flush();
  assert.deepEqual(made(m), [{ type: MAKE, conversation_id: 'c1', path: 'artifacts/pics', name: '새 폴더 #1' }]);
  assert.equal(m.asked().length, before + 1);
  assert.equal(m.asked()[m.asked().length - 1].path, 'artifacts/pics', 'stays in the parent');
  assert.equal(m.one('conversation-files-path').textContent, 'artifacts/pics');
  assert.equal(m.all('conversation-folder-new-form').length, 0);
  assert.match(m.one('conversation-file-add-done').textContent, /새 폴더 #1/);
  assert.equal(m.one('conversation-folder-open').attributes.title, 'artifacts/pics/새 폴더 #1');
});

test('새 폴더: 이름이 겹쳐 거절되면 입력값과 기존 항목이 그대로고, 늦은 답은 새 화면을 바꾸지 않는다', async () => {
  const m = mount(v1Ai(), { artifacts: listing('artifacts', [{ name: 'a.txt', kind: 'file', size: 1 }, { name: '자료', kind: 'folder' }]) });
  m.hooks.make = () => ({ ok: false, revision: 1, error: '같은 폴더에 같은 이름의 파일이나 폴더가 이미 있습니다. 다른 이름으로 만들어 주세요.' });
  await flush();
  await m.open();
  await m.one('conversation-files-new-folder').click();
  m.one('conversation-folder-new-name').value = 'a.txt';
  await m.one('conversation-folder-new-save').click();
  await flush();
  assert.equal(made(m).length, 1);
  assert.equal(m.one('conversation-folder-new-name').value, 'a.txt');
  assert.equal(m.one('conversation-folder-new-name').disabled, false);
  assert.match(m.one('conversation-folder-new-error').textContent, /이미 있습니다/);
  assert.equal(m.asked().length, 1, 'a refusal does not read the folder again');
  await m.one('conversation-folder-new-cancel').click();
  assert.equal(m.all('conversation-file-download').length, 1);
  assert.equal(m.all('conversation-folder-open').length, 1);
  // A late answer after the conversation changed does nothing.
  let release = null;
  m.hooks.make = () => new Promise((resolve) => { release = () => resolve({ ok: true, revision: 1, created: { path: 'artifacts/z', name: 'z' } }); });
  await m.one('conversation-files-new-folder').click();
  m.one('conversation-folder-new-name').value = 'z';
  m.one('conversation-folder-new-save').click();
  await flush();
  assert.equal(m.one('conversation-folder-new-name').disabled, true);
  assert.equal(m.one('conversation-files-new-folder').disabled, true);
  await m.push(v1Ai('c2'));
  assert.equal(m.one('conversation-files').hidden, true);
  release();
  await flush();
  assert.equal(m.one('conversation-files').hidden, true);
  assert.equal(m.asked().length, 1, 'the late answer reads nothing');
  assert.equal(m.all('conversation-folder-new-form').length, 0);
});

// ---- 휴지통 더 보기: older items after the last one shown (time + id), newest first ----
const tid = (n) => n.toString(16).padStart(32, '0');
const titem = (n, at) => ({ id: tid(n), path: `artifacts/f${n}.txt`, name: `f${n}.txt`, size: 1, trashed_at: at });
const trashPage = (items, more, extra = {}) => ({ ok: true, revision: 1, trash: { items, more, scan_capped: false, ...extra } });
const page1 = () => Array.from({ length: 200 }, (_, i) => titem(i + 1, 5000 - Math.floor(i / 2)));
const openTrash = async (m) => { await m.open(); await m.one('conversation-files-trash-open').click(); await flush(); };
const trashAsked = (m) => m.api.commands.filter((c) => c.type === 'ai_session_artifact_trash_list');
const trashIds = (m) => m.all('conversation-trash-restore').map((b) => b.attributes['aria-label']);

test('휴지통 더 보기: 마지막 항목의 시각·id 뒤부터 한 번만 묻고, 겹친 행은 한 번만 보이며 끝나면 숨긴다', async () => {
  const m = mount(v1Ai(), { artifacts: listing('artifacts', []) });
  const first = page1();
  const last = first[199];
  let release = null;
  m.hooks.trashList = (cmd) => {
    if (cmd.after_id === undefined) return trashPage(first, true);
    return new Promise((resolve) => { release = () => resolve(trashPage([first[199], titem(201, 4000)], false)); });
  };
  await flush();
  await openTrash(m);
  assert.deepEqual(trashAsked(m), [{ type: 'ai_session_artifact_trash_list', conversation_id: 'c1' }], 'the first page has no cursor');
  assert.equal(m.all('conversation-trash-item').length, 200);
  assert.equal(m.one('conversation-trash-more').hidden, false);
  // Two quick clicks: one request, after the last row shown.
  const click = m.one('conversation-trash-more').click();
  await m.one('conversation-trash-more').click();
  assert.equal(trashAsked(m).length, 2);
  assert.deepEqual(trashAsked(m)[1], { type: 'ai_session_artifact_trash_list', conversation_id: 'c1', after_trashed_at: last.trashed_at, after_id: last.id });
  assert.match(m.one('conversation-trash-status').textContent, /불러오는 중/);
  release();
  await click;
  await flush();
  assert.equal(m.all('conversation-trash-item').length, 201, 'the repeated row is not shown twice');
  assert.equal(new Set(trashIds(m)).size, 201);
  assert.equal(m.one('conversation-trash-more').hidden, true);
});

test('휴지통 더 보기: 실패하면 보이던 행을 두고 다시 시도할 수 있고, 복원하면 첫 쪽부터 다시 읽으며 늦은 답은 버린다', async () => {
  const m = mount(v1Ai(), { artifacts: listing('artifacts', []) });
  const first = page1();
  const waiting = [];
  let fail = true;
  m.hooks.trashList = (cmd) => {
    if (cmd.after_id === undefined) return trashPage(first, true);
    if (fail) { fail = false; return { ok: false, revision: 1, error: '휴지통을 열 수 없습니다.' }; }
    return new Promise((resolve) => waiting.push(() => resolve(trashPage([titem(300, 100)], false))));
  };
  m.hooks.restore = (cmd) => ({ ok: true, revision: 1, restored: { path: `artifacts/${cmd.id}.txt`, name: 'x' } });
  await flush();
  await openTrash(m);
  await m.one('conversation-trash-more').click();
  await flush();
  assert.equal(m.all('conversation-trash-item').length, 200, 'the rows stay after a failed page');
  assert.match(m.one('conversation-trash-more-error').textContent, /휴지통을 열 수 없습니다/);
  assert.equal(m.one('conversation-trash-more').hidden, false);
  // Retry: the answer is still on its way when a restore resets the view.
  const latePage = m.one('conversation-trash-more').click();
  assert.equal(waiting.length, 1);
  await m.all('conversation-trash-restore')[5].click();
  await flush();
  const restores = m.api.commands.filter((c) => c.type === 'ai_session_artifact_restore');
  assert.equal(restores.length, 1);
  assert.equal(restores[0].id, first[5].id);
  const asked = trashAsked(m);
  assert.equal(asked[asked.length - 1].after_id, undefined, 'after a restore the first page is asked again');
  waiting[0]();
  await latePage;
  await flush();
  assert.equal(m.all('conversation-trash-item').length, 200, 'the late page is dropped');
  assert.equal(m.all('conversation-trash-restore').some((b) => b.attributes['aria-label'].includes('f300.txt')), false);
  assert.equal(m.one('conversation-trash-more-error').hidden, true);
});

test('대화 파일: 옛 구조의 대화에는 없고, 거절은 패널에 문장으로 보인다', async () => {
  const old = mount(D.sampleAi());
  await flush();
  await old.one('conversation-menu-button').click();
  assert.equal(old.all('conversation-files-open').length, 0);

  const m = mount(v1Ai(), {});
  await flush();
  await m.open();
  assert.equal(m.one('conversation-files').hidden, false);
  assert.equal(m.one('conversation-files-status').textContent, '이 대화의 폴더를 열 수 없습니다.');
  assert.match(m.one('conversation-files-status').className, /is-error/);
  assert.equal(m.all('conversation-file-download').length, 0);
  assert.equal(m.all('conversation-folder-open').length, 0);
});
