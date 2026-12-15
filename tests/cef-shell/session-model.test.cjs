'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');

const M = require(path.join(__dirname, '..', '..', 'cef-host', 'extension', 'session-model.js'));

// ---- fixtures: rows in the contract's shape (docs/CEF_R2_AGENT_RUNTIME.md 2.2) -----------------

function log() {
  let id = 0;
  let ts = 1000;
  const make = (role, extra = {}, stamp) => {
    const at = stamp !== undefined ? stamp : (ts += 100);
    ts = Math.max(ts, at);
    return { id: (id += 10), role, timestamp: at, ...extra };
  };
  return {
    rows: [],
    add(role, extra, stamp) { const r = make(role, extra, stamp); this.rows.push(r); return r; },
    start(turnId = 't1') { return this.add('turn-lifecycle', { event: 'start', turnId, runId: 'r1' }); },
    ev(event, turnId = 't1') { return this.add('turn-lifecycle', { event, turnId, runId: 'r1' }); },
    user(text, extra = {}) { return this.add('user', { content: [{ type: 'text', text }], ...extra }); },
    asst(content, stopReason = 'stop', extra = {}) { return this.add('assistant', { content, stopReason, provider: 'p', model: 'm', ...extra }); },
    result(toolCallId, toolName, text, extra = {}) { return this.add('toolResult', { toolCallId, toolName, content: [{ type: 'text', text }], details: {}, isError: false, ...extra }); },
    steer(id, text, after) { return this.add('steering', { id, content: text, after }); },
  };
}
const call = (id, name, args) => ({ type: 'toolCall', id, name, arguments: args });
const text = (t, phase) => ({ type: 'text', text: t, ...(phase ? { phase } : {}) });
const think = (t) => ({ type: 'thinking', thinking: t });
const build = (rows, session = { status: 'idle' }, now = 100000) => M.buildSessionModel({ rows, session, now });

test('turn usage counts persisted assistant responses within the completed turn', () => {
  const l = log();
  l.start();
  l.user('도구를 사용해 줘');
  l.asst([call('a', 'read_file', {}), call('b', 'read_file', {})], 'toolUse', {
    usage: { input: 100, output: 10, cacheRead: 200, cacheWrite: 30, totalTokens: 341 },
  });
  l.result('a', 'read_file', '결과', { usage: { input: 999, totalTokens: 999 } });
  l.result('b', 'read_file', '결과');
  l.asst([call('c', 'read_file', {})], 'toolUse', { usage: {} });
  l.result('c', 'read_file', '결과');
  const answer = l.asst([text('완료')], 'stop', { usage: { input: 30, output: 0 } });
  assert.equal(build(l.rows).turns[0].usage, undefined);
  l.ev('end');
  l.start('t2');
  l.user('다음 질문');
  l.asst([call('d', 'read_file', {})], 'toolUse', { usage: { input: 999, totalTokens: 999 } });
  const { turns } = build(l.rows, { status: 'running', live: { parts: [text('작성 중')], usage: { input: 999 } } });
  assert.deepEqual(turns[0].usage, {
    requests: 3,
    unreported: 1,
    tokens: {
      input: { sum: '130', reported: 2 },
      output: { sum: '10', reported: 2 },
      cacheRead: { sum: '200', reported: 1 },
      cacheWrite: { sum: '30', reported: 1 },
      totalTokens: { sum: '341', reported: 1 },
    },
  });
  assert.equal(turns[0].feedbackRowId, answer.id);
  assert.equal(turns[1].usage, undefined);
});

test('a legacy completed turn keeps missing token data distinct from zero', () => {
  const l = log();
  l.user('이전 기록');
  l.asst([text('응답')], 'stop', { usage: { input: '5', output: 0, totalTokens: -1 } });
  const { usage } = build(l.rows).turns[0];
  assert.equal(usage.requests, 1);
  assert.equal(usage.unreported, 0);
  assert.deepEqual(usage.tokens.input, { sum: null, reported: 0 });
  assert.deepEqual(usage.tokens.output, { sum: '0', reported: 1 });
  assert.deepEqual(usage.tokens.totalTokens, { sum: null, reported: 0 });
});

const lineOf = (turn, key) => {
  for (const entry of turn.body) {
    if (entry.type !== 'steps') continue;
    for (const line of entry.lines) {
      if (line.type === 'line' && line.key === key) return line;
      if (line.type === 'group') { const hit = line.calls.find((c) => c.key === key); if (hit) return hit; }
    }
  }
  // While a turn runs, its trailing calls are drawn by the running line.
  if (turn.tailGroup) { const hit = turn.tailGroup.calls.find((c) => c.key === key); if (hit) return hit; }
  return null;
};
const stepsItems = (turn) => turn.body.filter((e) => e.type === 'steps');

// ---- helpers ------------------------------------------------------------------------------------

test('formatDuration: seconds, minutes, hours, days', () => {
  assert.equal(M.formatDuration(0), '0초');
  assert.equal(M.formatDuration(999), '0초');
  assert.equal(M.formatDuration(12000), '12초');
  assert.equal(M.formatDuration(185000), '3분 5초');
  assert.equal(M.formatDuration(3720000), '1시간 2분');
  assert.equal(M.formatDuration(((24 + 2) * 3600 + 3 * 60) * 1000), '1일 2시간 3분');
  assert.equal(M.formatDuration(-5), '0초');
});

test('parseToolArgs: objects, complete JSON, and partial JSON while streaming', () => {
  assert.deepEqual(M.parseToolArgs({ path: 'a' }), { path: 'a' });
  assert.deepEqual(M.parseToolArgs('{"path":"a.txt","limit":3}'), { path: 'a.txt', limit: 3 });
  assert.deepEqual(M.parseToolArgs(''), {});
  assert.deepEqual(M.parseToolArgs(undefined), {});
  assert.deepEqual(M.parseToolArgs('[1,2]'), {});
  assert.deepEqual(M.parseToolArgs('{"path":"D:\\\\work\\\\a.tx'), { path: 'D:\\work\\a.tx' });
  assert.deepEqual(M.parseToolArgs('{"file_path":"n.txt","content":"half of a long te'), { file_path: 'n.txt' });
  assert.deepEqual(M.parseToolArgs('{"path":"ends with slash\\'), { path: 'ends with slash' });
  assert.deepEqual(M.parseToolArgs('{"path":"\\uc548\\ub155'), { path: '안녕' });
  assert.deepEqual(M.parseToolArgs('{"path":"\\uc5'), { path: '' });
  assert.deepEqual(M.parseToolArgs('{"conte'), {});
  // an escaped quote inside another string must not look like a key
  assert.deepEqual(M.parseToolArgs('{"content":"say \\"path\\":\\"x\\"","path":"real.txt"'), { path: 'real.txt' });
});

test('lastBoldPhrase: last **bold** phrase or null', () => {
  assert.equal(M.lastBoldPhrase('**첫째**\n본문\n**둘째 구절**\n끝'), '둘째 구절');
  assert.equal(M.lastBoldPhrase('굵은 글씨 없음'), null);
  assert.equal(M.lastBoldPhrase('**줄\n바꿈**'), null);
  assert.equal(M.lastBoldPhrase(''), null);
});

// ---- rule 1-5: results, merging, splitting, dropping, steps status -----------------------------------

test('a tool result is attached to its call and gets no row of its own', () => {
  const l = log();
  l.start(); l.user('읽어 줘');
  l.asst([call('a', 'read_file', { path: 'D:\\w\\a.txt' })], 'toolUse');
  l.result('a', 'read_file', '내용');
  l.asst([text('읽었습니다')]);
  const turn = build(l.rows).turns[0];
  const line = lineOf(turn, 'a');
  assert.equal(line.hasResult, true);
  assert.equal(line.title, 'a.txt 읽음');
  assert.equal(turn.answer.text, '읽었습니다');
  assert.equal(turn.body.length, 1); // one steps item; the result is not a body entry
});

test('consecutive assistant messages become one activity row: text -> content, calls and thinking -> steps', () => {
  const l = log();
  l.start(); l.user('x');
  l.asst([think('**계획**'), text('먼저 파일을 봅니다'), call('a', 'read_file', { path: 'a.txt' })], 'toolUse');
  l.result('a', 'read_file', 'x');
  l.asst([think('다음'), call('b', 'edit_file', { path: 'a.txt' })], 'toolUse');
  l.result('b', 'edit_file', 'ok', { details: { diff: { path: 'a.txt', added: 2, removed: 1, patch: '@@\n-a\n+b\n+c' } } });
  l.asst([text('끝')]);
  const turn = build(l.rows).turns[0];
  assert.deepEqual(turn.body.map((e) => e.type), ['steps', 'content', 'steps']);
  assert.equal(turn.body[1].text, '먼저 파일을 봅니다');
  assert.deepEqual(stepsItems(turn)[0].thinking, ['**계획**']);
  // the two calls (and the thinking between messages) merged into one steps item and one group
  assert.equal(stepsItems(turn)[1].lines.length, 1);
  assert.equal(stepsItems(turn)[1].lines[0].type, 'group');
  assert.equal(stepsItems(turn)[1].lines[0].calls.length, 2);
  assert.deepEqual(stepsItems(turn)[1].thinking, ['다음']);
  assert.equal(turn.answer.text, '끝');
});

test('blank text, blank thinking, function-call markers and system-message blocks are dropped', () => {
  const l = log();
  l.start(); l.user('x');
  l.asst([text('   \n'), think('  '), text('<has_function_call>'), text('<system-message>숨김</system-message>'), text('앞 <has_function_call>뒤')]);
  const turn = build(l.rows).turns[0];
  assert.equal(turn.fold.exists, false);
  assert.equal(turn.answer.text, '앞 뒤');
  assert.equal(turn.body.length, 0);
  // blank thinking makes no steps item and does not split text either
  const l2 = log();
  l2.start(); l2.user('x');
  l2.asst([text('앞'), think('   '), text('뒤')]);
  assert.equal(stepsItems(build(l2.rows).turns[0]).length, 0);
});

test('an empty aborted message produces no content, but the last one keeps its error item', () => {
  const l = log();
  l.start(); l.user('x');
  l.asst([text('앞 답')], 'toolUse');
  l.asst([], 'aborted', { errorMessage: 'Request was aborted' });
  const turn = build(l.rows).turns[0];
  assert.equal(turn.answer.text, '앞 답');
  assert.deepEqual(turn.error, { kind: 'aborted', message: 'Request was aborted', retry: false });
});

test('steps status: streaming while live, done before text or after stop/toolUse, stopped after error/aborted', () => {
  const live = (parts) => ({ status: 'running', live: { timestamp: 9000, parts }, last_row_id: 0 });
  const l = log();
  l.start(); l.user('x');
  l.asst([call('a', 'read_file', { path: 'a' })], 'toolUse');
  l.result('a', 'read_file', 'x');
  let m = build(l.rows, live([call('b', 'read_file', '{"path":"b')]));
  assert.equal(stepsItems(m.turns[0])[0].status, 'streaming'); // merged with the live message's steps
  m = build(l.rows, live([text('답 시작')]));
  assert.equal(stepsItems(m.turns[0])[0].status, 'done'); // not streaming once the live message is only text

  const l2 = log();
  l2.start(); l2.user('x');
  l2.asst([call('a', 'read_file', { path: 'a' })], 'error', { errorMessage: 'x' });
  assert.equal(stepsItems(build(l2.rows).turns[0])[0].status, 'stopped');
  const l3 = log();
  l3.start(); l3.user('x');
  l3.asst([call('a', 'read_file', { path: 'a' })], 'aborted');
  assert.equal(stepsItems(build(l3.rows).turns[0])[0].status, 'stopped');
  const l4 = log();
  l4.start(); l4.user('x');
  l4.asst([call('a', 'read_file', { path: 'a' })], 'length');
  assert.equal(stepsItems(build(l4.rows).turns[0])[0].status, 'done');
  const l5 = log();
  l5.start(); l5.user('x');
  l5.asst([call('a', 'read_file', { path: 'a' }), text('이후 글')], 'error', { errorMessage: 'x' });
  assert.equal(stepsItems(build(l5.rows).turns[0])[0].status, 'done'); // text follows
});

test('final answer = text after the last steps item; earlier text stays inside the fold', () => {
  const l = log();
  l.start(); l.user('x');
  l.asst([text('중간 글'), call('a', 'read_file', { path: 'a' })], 'toolUse');
  l.result('a', 'read_file', 'x');
  l.asst([text('마지막 글')]);
  const turn = build(l.rows).turns[0];
  assert.equal(turn.answer.text, '마지막 글');
  assert.equal(turn.body.some((e) => e.type === 'content' && e.text === '중간 글'), true);
  assert.equal(turn.body.some((e) => e.type === 'content' && e.text === '마지막 글'), false);
});

test('a text-only finished turn has no fold; a turn with no text has no answer', () => {
  const l = log();
  l.start(); l.user('안녕'); l.asst([text('안녕하세요')]); l.ev('end');
  const turn = build(l.rows).turns[0];
  assert.equal(turn.fold.exists, false);
  assert.equal(turn.fold.headerVisible, false);
  assert.equal(turn.answer.text, '안녕하세요');
  const l2 = log();
  l2.start(); l2.user('x'); l2.asst([call('a', 'read_file', { path: 'a' })], 'toolUse'); l2.result('a', 'read_file', 'x');
  assert.equal(build(l2.rows).turns[0].answer, null);
});

// ---- error item ---------------------------------------------------------------------------------------

test('error item: only on the last assistant message with an error text, never while streaming', () => {
  const l = log();
  l.start(); l.user('x');
  l.asst([text('부분 답')], 'error', { errorMessage: '503 overloaded' });
  const turn = build(l.rows, { status: 'errored', error: '503 overloaded' }).turns[0];
  assert.deepEqual(turn.error, { kind: 'error', message: '503 overloaded', retry: true });
  // no error text -> no error item
  const l2 = log();
  l2.start(); l2.user('x'); l2.asst([text('부분')], 'error');
  assert.equal(build(l2.rows).turns[0].error, null);
  // not the last message of the turn
  const l3 = log();
  l3.start(); l3.user('x'); l3.asst([text('a')], 'error', { errorMessage: 'old' }); l3.asst([text('b')]);
  assert.equal(build(l3.rows).turns[0].error, null);
  // streaming run: dropped
  const l4 = log();
  l4.start(); l4.user('x'); l4.asst([text('a')], 'error', { errorMessage: 'e' });
  assert.equal(build(l4.rows, { status: 'running', live: null, last_row_id: 0 }).turns[0].error, null);
  // the disk-full tool result text wins
  const l5 = log();
  l5.start(); l5.user('x');
  l5.asst([call('a', 'write_file', { file_path: 'a' })], 'toolUse');
  l5.result('a', 'write_file', 'database or disk is full', { isError: true });
  l5.asst([], 'error', { errorMessage: '일반 오류' });
  assert.equal(build(l5.rows, { status: 'errored' }).turns[0].error.message, 'database or disk is full');
});

test('interruption: the interrupted line replaces the aborted box; errored state without a row error falls back to the session error', () => {
  const l = log();
  l.start(); l.user('x'); l.asst([text('...')], 'aborted', { errorMessage: 'aborted' });
  const m = build(l.rows, { status: 'interrupted' });
  assert.equal(m.interrupted, true);
  assert.equal(m.turns[0].error, null);
  assert.equal(m.sessionError, null);
  const l2 = log();
  l2.start(); l2.user('x');
  const m2 = build(l2.rows, { status: 'errored', error: '인증이 필요합니다' });
  assert.deepEqual(m2.sessionError, { message: '인증이 필요합니다', retry: true });
  assert.equal(m2.interrupted, false);
  // an error row shown in the turn suppresses the duplicate bottom box
  const l3 = log();
  l3.start(); l3.user('x'); l3.asst([], 'error', { errorMessage: '연결 끊김' });
  const m3 = build(l3.rows, { status: 'errored', error: '연결 끊김' });
  assert.equal(m3.sessionError, null);
  assert.equal(m3.turns[0].error.retry, true);
  // an idle conversation shows the error box without a retry button
  assert.equal(build(l3.rows, { status: 'idle' }).turns[0].error.retry, false);
});

// ---- fold open/close -------------------------------------------------------------------------------------

function runningLog() {
  const l = log();
  l.start(); l.user('x');
  l.asst([call('a', 'read_file', { path: 'a' })], 'toolUse');
  l.result('a', 'read_file', 'x');
  return l;
}
const RUNNING = { status: 'running', live: null, last_row_id: 100 };

test('fold is open only while running and before the final answer starts', () => {
  const l = runningLog();
  let fold = build(l.rows, RUNNING).turns[0].fold;
  assert.equal(fold.running, true);
  assert.equal(fold.defaultOpen, true);
  l.ev('final-started');
  fold = build(l.rows, RUNNING).turns[0].fold;
  assert.equal(fold.defaultOpen, false); // closes when the final answer starts
  l.ev('resumed');
  fold = build(l.rows, RUNNING).turns[0].fold;
  assert.equal(fold.defaultOpen, true); // tool calls came back
  l.ev('end');
  fold = build(l.rows, { status: 'idle' }).turns[0].fold;
  assert.equal(fold.running, false);
  assert.equal(fold.defaultOpen, false);
});

test('a running turn with an error result stays open even after final-started; finished turns close', () => {
  const l = log();
  l.start(); l.user('x');
  l.asst([call('a', 'read_file', { path: 'a' })], 'toolUse');
  l.result('a', 'read_file', 'nope', { isError: true });
  l.ev('final-started');
  const fold = build(l.rows, RUNNING).turns[0].fold;
  assert.equal(fold.hasErrorResult, true);
  assert.equal(fold.defaultOpen, true);
  l.ev('end');
  assert.equal(build(l.rows, { status: 'idle' }).turns[0].fold.defaultOpen, false);
});

test('fold header: shown while running, hidden under a second or for text-only turns; time freezes at the final answer', () => {
  const l = log();
  l.add('turn-lifecycle', { event: 'start', turnId: 't1', runId: 'r' }, 1000);
  l.add('user', { content: [{ type: 'text', text: 'x' }] }, 1001);
  l.add('assistant', { content: [call('a', 'read_file', { path: 'a' })], stopReason: 'toolUse' }, 1200);
  l.add('toolResult', { toolCallId: 'a', toolName: 'read_file', content: [{ type: 'text', text: 'x' }], details: {}, isError: false }, 1300);
  l.add('turn-lifecycle', { event: 'end', turnId: 't1', runId: 'r' }, 1500);
  let fold = build(l.rows).turns[0].fold;
  assert.equal(fold.headerVisible, false); // 500 ms
  const r = log();
  r.add('turn-lifecycle', { event: 'start', turnId: 't1', runId: 'r' }, 1000);
  r.add('user', { content: [{ type: 'text', text: 'x' }] }, 1001);
  r.add('assistant', { content: [call('a', 'read_file', { path: 'a' })], stopReason: 'toolUse' }, 2000);
  r.add('toolResult', { toolCallId: 'a', toolName: 'read_file', content: [{ type: 'text', text: 'x' }], details: {}, isError: false }, 2100);
  fold = build(r.rows, RUNNING, 13000).turns[0].fold;
  assert.equal(fold.headerVisible, true);
  assert.equal(M.foldHeader(fold, 13000), '12초째 작업 중');
  assert.equal(M.foldHeader(fold, 16000), '15초째 작업 중');
  r.add('turn-lifecycle', { event: 'final-started', turnId: 't1', runId: 'r' }, 20000);
  fold = build(r.rows, RUNNING, 50000).turns[0].fold;
  assert.equal(M.foldHeader(fold, 50000), '19초째 작업 중'); // frozen at the final answer's start
  assert.equal(fold.endTs, 20000);
  r.add('turn-lifecycle', { event: 'end', turnId: 't1', runId: 'r' }, 31000);
  fold = build(r.rows, { status: 'idle' }, 99999).turns[0].fold;
  assert.equal(M.foldHeader(fold, 99999), '19초 동안 작업함');
  assert.equal(M.foldHeader({ running: false, startTs: 0, endTs: 185000 }, 0), '3분 5초 동안 작업함');
  assert.equal(M.foldHeader({ running: true, startTs: null, endTs: null }, 5), '작업 중');
  assert.equal(M.foldHeader({ running: false, startTs: null, endTs: null }, 5), '잠시 동안 작업함');
});

test('a just-sent message shows the process header and "생각 중" before any answer arrives', () => {
  const l = log();
  l.user('방금 보냄');
  const m = build(l.rows, { status: 'running', live: null, last_row_id: 10 });
  assert.equal(m.turns.length, 1);
  assert.equal(m.turns[0].fold.exists, true);
  assert.equal(m.turns[0].fold.headerVisible, true);
  assert.deepEqual({ kind: m.indicator.kind, title: m.indicator.title }, { kind: 'thinking', title: '생각 중' });
  // a new run whose user row has not been fetched yet: placeholder turn after the finished one
  const l2 = log();
  l2.start(); l2.user('앞'); l2.asst([text('답')]); l2.ev('end');
  const m2 = build(l2.rows, { status: 'running', live: null, last_row_id: 999 });
  assert.equal(m2.turns.length, 2);
  assert.equal(m2.turns[1].key, 'pending');
  assert.equal(m2.turns[1].running, true);
  assert.equal(m2.turns[0].running, false);
});

// ---- tool titles and lines -----------------------------------------------------------------------------------

test('tool titles come in three forms plus a failure title', () => {
  const mk = (name, args, opts = {}) => {
    const l = log();
    l.start(); l.user('x');
    l.asst([call('a', name, args)], 'toolUse');
    if (opts.result) l.result('a', name, opts.result.text || 'x', { isError: !!opts.result.isError, details: opts.result.details || {} });
    return lineOf(build(l.rows, opts.session || { status: 'idle' }).turns[0], 'a');
  };
  for (const [name, present, past, base, failed] of [
    ['read_file', 'a.txt 읽는 중', 'a.txt 읽음', 'a.txt 읽기', '읽기 실패'],
    ['write_file', 'a.txt 쓰는 중', 'a.txt 씀', 'a.txt 쓰기', '쓰기 실패'],
    ['edit_file', 'a.txt 고치는 중', 'a.txt 고침', 'a.txt 고치기', '고치기 실패'],
  ]) {
    const args = name === 'write_file' ? { file_path: 'D:\\x\\a.txt' } : { path: 'D:/x/a.txt' };
    const running = mk(name, args, { session: RUNNING });
    assert.equal(running.title, present, name);
    assert.equal(running.phase, 'present');
    assert.equal(mk(name, args, { result: {} }).title, past, name);
    const stopped = mk(name, args, {});
    assert.equal(stopped.title, base, name);
    assert.equal(stopped.phase, 'base');
    const bad = mk(name, args, { result: { isError: true, text: '실패 이유' } });
    assert.equal(bad.title, failed, name);
    assert.equal(bad.error, true);
  }
  assert.equal(mk('read_file', {}).title, '파일 읽기'); // no path known
  assert.equal(mk('read_file', '{"path":"D:\\\\x\\\\partial.t', { session: RUNNING }).title, 'partial.t 읽는 중'); // streaming JSON
  assert.equal(mk('some_tool', { q: 1 }).title, 'some_tool');
  assert.equal(mk('some_tool', { q: 1 }, { session: RUNNING }).title, 'some_tool');
});

test('write/edit lines carry +N / +N -M and a diff panel; failures carry the error text; read has no expansion', () => {
  const l = log();
  l.start(); l.user('x');
  l.asst([
    call('w', 'write_file', { file_path: 'n.txt' }), call('e', 'edit_file', { path: 'n.txt' }),
    call('bad', 'edit_file', { path: 'n.txt' }), call('r', 'read_file', { path: 'n.txt' }),
  ], 'toolUse');
  l.result('w', 'write_file', 'ok', { details: { diff: { path: 'n.txt', added: 3, removed: 0, patch: '@@ -0,0 +1,3 @@\n+a\n+b\n+c' } } });
  l.result('e', 'edit_file', 'ok', { details: { diff: { path: 'n.txt', added: 1, removed: 2, patch: '@@\n-a\n-b\n+c', truncated: true } } });
  l.result('bad', 'edit_file', 'old_text not found', { isError: true });
  l.result('r', 'read_file', 'x');
  const turn = build(l.rows).turns[0];
  const w = lineOf(turn, 'w');
  const e = lineOf(turn, 'e');
  assert.deepEqual(w.stats, { added: 3, removed: null });
  assert.deepEqual(e.stats, { added: 1, removed: 2 });
  assert.equal(w.panel.type, 'diff');
  assert.equal(w.panel.path, 'n.txt');
  assert.equal(e.panel.truncated, true);
  const bad = lineOf(turn, 'bad');
  assert.deepEqual(bad.panel, { type: 'error', text: 'old_text not found' });
  assert.equal(bad.stats, null);
  assert.equal(lineOf(turn, 'r').expand, 'none');
  assert.equal(lineOf(turn, 'r').panel, null);
});

test('unregistered tools show an output panel with state and the 8,000 character cut', () => {
  const l = log();
  l.start(); l.user('x');
  l.asst([call('a', 'lookup_tool', { url: 'x' }), call('b', 'other', {})], 'toolUse');
  l.result('a', 'lookup_tool', 'x'.repeat(9000), { id: 'row-a', truncated: false });
  l.result('b', 'other', '앞부분', { isError: true, truncated: true });
  const turn = build(l.rows).turns[0];
  const a = lineOf(turn, 'a');
  assert.equal(a.panel.type, 'output');
  assert.equal(a.panel.text.length, M.OUTPUT_LIMIT);
  assert.equal(a.panel.truncated, true);
  assert.equal(a.panel.state, 'done');
  assert.equal(a.expand, 'default');
  const b = lineOf(turn, 'b');
  assert.equal(b.panel.state, 'error');
  assert.equal(b.panel.truncated, true); // the host cut it
  // running state while the call has no result
  const l2 = log();
  l2.start(); l2.user('x'); l2.asst([call('a', 'lookup_tool', {})], 'toolUse');
  assert.equal(lineOf(build(l2.rows, RUNNING).turns[0], 'a').panel.state, 'running');
  assert.equal(lineOf(build(l2.rows).turns[0], 'a').panel.state, 'stopped');
});

test('hidden tools make no lines', () => {
  const l = log();
  l.start(); l.user('x');
  l.asst([call('t', 'get_time', {}), call('d', 'write_todos', { todos: [] }), call('r', 'read_file', { path: 'a' })], 'toolUse');
  l.result('t', 'get_time', 'now'); l.result('d', 'write_todos', 'ok'); l.result('r', 'read_file', 'x');
  const turn = build(l.rows).turns[0];
  assert.equal(stepsItems(turn)[0].lines.length, 1);
  assert.equal(stepsItems(turn)[0].lines[0].key, 'r');
});

test('result images give previews and keep the call out of groups', () => {
  const l = log();
  l.start(); l.user('x');
  l.asst([call('a', 'read_file', { path: 'a.txt' }), call('b', 'read_file', { path: 'p.png' }), call('c', 'read_file', { path: 'c.txt' }), call('d', 'read_file', { path: 'd.txt' })], 'toolUse');
  l.result('a', 'read_file', 'x');
  l.add('toolResult', { toolCallId: 'b', toolName: 'read_file', content: [{ type: 'image', path: 'tmp/read-file-1.png', mimeType: 'image/png' }], details: {}, isError: false });
  l.result('c', 'read_file', 'x'); l.result('d', 'read_file', 'x');
  const lines = stepsItems(build(l.rows).turns[0])[0].lines;
  assert.deepEqual(lines.map((x) => x.type), ['line', 'line', 'group']);
  assert.deepEqual(lines[1].images, [{ path: 'tmp/read-file-1.png', mimeType: 'image/png' }]);
  assert.equal(lines[2].calls.length, 2);
});

// ---- groups -----------------------------------------------------------------------------------------------------

test('groups need two or more consecutive calls; one call stays a line; text breaks, thinking and hidden tools do not', () => {
  const l = log();
  l.start(); l.user('x');
  l.asst([call('a', 'read_file', { path: 'a' })], 'toolUse'); l.result('a', 'read_file', 'x');
  l.asst([text('사이 글'), call('b', 'read_file', { path: 'b' })], 'toolUse'); l.result('b', 'read_file', 'x');
  l.asst([think('생각'), call('t', 'get_time', {}), call('c', 'read_file', { path: 'c' }), call('d', 'read_file', { path: 'd' })], 'toolUse');
  l.result('t', 'get_time', 'x'); l.result('c', 'read_file', 'x'); l.result('d', 'read_file', 'x');
  const turn = build(l.rows).turns[0];
  const items = turn.body.filter((e) => e.type === 'steps');
  assert.equal(items[0].lines.length, 1);
  assert.equal(items[0].lines[0].type, 'line'); // alone before the text
  // b, [thinking], [hidden t], c, d are one run after the text
  assert.equal(items[1].lines.length, 1);
  assert.equal(items[1].lines[0].type, 'group');
  assert.deepEqual(items[1].lines[0].calls.map((c) => c.key), ['b', 'c', 'd']);
});

test('group summary counts successes only, by priority, with "도구 활동" as the empty case', () => {
  const l = log();
  l.start(); l.user('x');
  l.asst([
    call('r1', 'read_file', { path: 'a' }), call('r2', 'read_file', { path: 'b' }),
    call('e1', 'edit_file', { path: 'c' }), call('w1', 'write_file', { file_path: 'd' }),
    call('x1', 'lookup_tool', {}), call('bad', 'edit_file', { path: 'z' }),
  ], 'toolUse');
  l.result('r1', 'read_file', 'x'); l.result('r2', 'read_file', 'x');
  l.result('e1', 'edit_file', 'ok', { details: { diff: { path: 'c', added: 4, removed: 1, patch: '' } } });
  l.result('w1', 'write_file', 'ok', { details: { diff: { path: 'd', added: 6, removed: 0, patch: '' } } });
  l.result('x1', 'lookup_tool', 'x');
  l.result('bad', 'edit_file', 'fail', { isError: true });
  const group = stepsItems(build(l.rows).turns[0])[0].lines[0];
  assert.equal(group.type, 'group');
  assert.equal(group.title, '파일 2개 고침 +10 -1, 파일 2개 읽음, 도구 1개 사용'); // the failed edit is not counted
  assert.equal(group.error, true);
  // nothing succeeded -> generic title
  const l2 = log();
  l2.start(); l2.user('x');
  l2.asst([call('a', 'read_file', { path: 'a' }), call('b', 'read_file', { path: 'b' })], 'toolUse');
  l2.result('a', 'read_file', 'x', { isError: true }); l2.result('b', 'read_file', 'x', { isError: true });
  assert.equal(stepsItems(build(l2.rows).turns[0])[0].lines[0].title, '도구 활동');
  // calls without results are not counted either
  const l3 = log();
  l3.start(); l3.user('x');
  l3.asst([call('a', 'read_file', { path: 'a' }), call('b', 'read_file', { path: 'b' })], 'toolUse');
  l3.result('a', 'read_file', 'x');
  assert.equal(stepsItems(build(l3.rows).turns[0])[0].lines[0].title, '파일 1개 읽음');
  // single-kind summaries
  const l4 = log();
  l4.start(); l4.user('x');
  l4.asst([call('a', 'read_file', { path: 'a' }), call('b', 'read_file', { path: 'b' })], 'toolUse');
  l4.result('a', 'read_file', 'x'); l4.result('b', 'read_file', 'x');
  const g4 = stepsItems(build(l4.rows).turns[0])[0].lines[0];
  assert.equal(g4.title, '파일 2개 읽음');
  assert.equal(g4.icon, M.summarizeGroup(g4.calls).icon);
});

test('buildSummary: priority order, three parts at most, "+N개 더" for the rest', () => {
  assert.equal(M.buildSummary([]), '도구 활동');
  assert.equal(M.buildSummary([{ prio: 5, text: 'e' }, { prio: 1, text: 'a' }, { prio: 3, text: 'c' }, { prio: 2, text: 'b' }, { prio: 4, text: 'd' }]), 'a, b, c, +2개 더');
  assert.equal(M.buildSummary([{ prio: 4, text: 'x' }, { prio: 4, text: 'y' }]), 'x, y');
  assert.equal(M.buildSummary([{ prio: 1, text: 'a' }, { prio: 2, text: 'b' }, { prio: 3, text: 'c' }]), 'a, b, c');
});

test('a group is capped at 200 calls', () => {
  const lines = Array.from({ length: 450 }, (_, i) => ({ type: 'line', key: `k${i}`, kind: 'read', phase: 'past', error: false, success: true, images: [], stats: null }));
  const out = M.groupLines(lines);
  assert.deepEqual(out.map((x) => x.calls.length), [200, 200, 50]);
});

// ---- steering ------------------------------------------------------------------------------------------------------

function steerLog() {
  const l = log();
  l.start(); l.user('x');
  const first = l.asst([text('가'), call('a', 'read_file', { path: 'a' }), call('b', 'read_file', { path: 'b' })], 'toolUse'); // idx 0,1,2
  l.result('a', 'read_file', 'x'); l.result('b', 'read_file', 'x');
  const second = l.asst([text('마지막')]);
  return { l, first, second };
}

test('steering splits the activity row at `after` (same message, at or below the content index)', () => {
  const { l, first } = steerLog();
  l.steer('s1', '방향 바꿔', { timestamp: first.timestamp, contentIndex: 1 });
  const turn = build(l.rows).turns[0];
  assert.deepEqual(turn.body.map((e) => e.type), ['content', 'steps', 'steering', 'steps']);
  assert.equal(turn.body[2].text, '방향 바꿔');
  assert.deepEqual(turn.body[1].lines.map((x) => x.key), ['a']); // up to the position
  assert.deepEqual(turn.body[3].lines.map((x) => x.key), ['b']); // the rest moved behind the bubble
  assert.equal(turn.answer.text, '마지막');
});

test('steering after a later message goes behind it; a position before everything puts the bubble first', () => {
  const { l, first, second } = steerLog();
  l.steer('late', '뒤', { timestamp: second.timestamp, contentIndex: 0 });
  l.steer('early', '앞', { timestamp: first.timestamp, contentIndex: -1 });
  const turn = build(l.rows).turns[0];
  const order = turn.body.map((e) => (e.type === 'steering' ? `S:${e.text}` : e.type));
  // "early": nothing is at/below index -1 -> falls back to its own timestamp (after everything). Both end up last.
  assert.equal(order.includes('S:앞'), true);
  assert.equal(order.includes('S:뒤'), true);
  // the late bubble follows the second message's text, which is the answer; so it sits after the folded part
  assert.equal(turn.answer.text, '마지막');
});

test('steering without `after`, or with one that cannot be found, uses record order', () => {
  const l = log();
  l.start(); l.user('x');
  l.asst([call('a', 'read_file', { path: 'a' })], 'toolUse');
  l.result('a', 'read_file', 'x');
  const s = l.steer('s1', '추가 지시', undefined);
  l.asst([call('b', 'read_file', { path: 'b' })], 'toolUse'); // newer than the steering row
  l.result('b', 'read_file', 'x');
  l.asst([text('답')]);
  const turn = build(l.rows).turns[0];
  assert.equal(s.timestamp < l.rows.find((r) => r.role === 'assistant' && r.content[0].id === 'b').timestamp, true);
  assert.deepEqual(turn.body.map((e) => e.type), ['steps', 'steering', 'steps']);
  // `after` that points at a message that does not exist: placed before the first later row, else at the end
  const l2 = log();
  l2.start(); l2.user('x'); l2.asst([text('a')], 'toolUse');
  l2.steer('s2', '없는 위치', { timestamp: 424242, contentIndex: 0 });
  assert.equal(build(l2.rows).turns[0].body.at(-1).type, 'steering');
});

test('a confirmed steer user row does not duplicate its steering bubble and never starts a turn', () => {
  const { l, first } = steerLog();
  l.steer('s1', '끼어들기', { timestamp: first.timestamp, contentIndex: 0 });
  l.user('끼어들기', { metadata: { steer: true, steeringMessageId: 's1' } });
  const m = build(l.rows);
  assert.equal(m.turns.length, 1);
  assert.equal(m.turns[0].body.filter((e) => e.type === 'steering').length, 1);
  // when the steering row's id was replaced by the row offset, the same text still matches
  const { l: l2, first: f2 } = steerLog();
  l2.add('steering', { id: 99999, content: '같은 글', after: { timestamp: f2.timestamp, contentIndex: 0 } });
  l2.user('같은 글', { metadata: { steer: true, steeringMessageId: 'uuid-1' } });
  assert.equal(build(l2.rows).turns[0].body.filter((e) => e.type === 'steering').length, 1);
  // a steer user row with no steering row shows as a bubble
  const l3 = log();
  l3.start(); l3.user('x'); l3.asst([text('a')], 'toolUse');
  l3.user('혼자 온 것', { metadata: { steer: true, steeringMessageId: 'zz' } });
  const m3 = build(l3.rows);
  assert.equal(m3.turns.length, 1);
  assert.equal(m3.turns[0].body.some((e) => e.type === 'steering' && e.text === '혼자 온 것'), true);
});

test('pending steering from the state appears as a bubble with its state; consumed ones from rows win', () => {
  const { l, first } = steerLog();
  const session = {
    status: 'running', live: null, last_row_id: 100,
    steering: [{ timestamp: 5000, id: 'p1', text: '대기 중 지시', after: { timestamp: first.timestamp, contentIndex: 1 }, state: 'pending' }],
  };
  const turn = build(l.rows, session).turns[0];
  const bubble = turn.body.find((e) => e.type === 'steering');
  assert.deepEqual({ text: bubble.text, state: bubble.state }, { text: '대기 중 지시', state: 'pending' });
  assert.equal(turn.body.indexOf(bubble) > turn.body.findIndex((e) => e.type === 'steps'), true);
  // once the row exists the state entry is ignored
  l.steer('p1', '대기 중 지시', { timestamp: first.timestamp, contentIndex: 1 });
  const again = build(l.rows, session).turns[0];
  assert.equal(again.body.filter((e) => e.type === 'steering').length, 1);
  assert.equal(again.body.find((e) => e.type === 'steering').state, 'consumed');
});

test('steering can point into the streaming message (after.timestamp = live.timestamp)', () => {
  const l = log();
  l.start(); l.user('x');
  const session = {
    status: 'running', last_row_id: 50,
    live: { timestamp: 7000, parts: [{ type: 'text', text: '쓰는 중' }, { type: 'toolCall', id: 'a', name: 'read_file', arguments: '{"path":"a' }] },
    steering: [{ timestamp: 7500, id: 'p1', text: '잠깐', after: { timestamp: 7000, contentIndex: 0 }, state: 'pending' }],
  };
  const turn = build(l.rows, session).turns[0];
  assert.deepEqual(turn.body.map((e) => e.type), ['content', 'steering', 'steps']);
});

// ---- turns, live message, running line -----------------------------------------------------------------------------

test('turns split at user messages; start-before-user and user-before-start both attach the turn id', () => {
  const l = log();
  l.start('t1'); l.user('하나'); l.asst([text('답1')]); l.ev('end', 't1');
  l.user('둘'); l.start('t2'); l.asst([text('답2')]); l.ev('end', 't2');
  const m = build(l.rows);
  assert.deepEqual(m.turns.map((t) => [t.key, t.user.text, t.answer.text]), [['t1', '하나', '답1'], ['t2', '둘', '답2']]);
  // a follow-up user row inside one run starts its own turn without a lifecycle start
  const l2 = log();
  l2.start('t1'); l2.user('하나'); l2.asst([text('답1')]);
  l2.user('후속'); l2.asst([text('답2')]); l2.ev('end', 't1');
  const m2 = build(l2.rows);
  assert.equal(m2.turns.length, 2);
  assert.equal(m2.turns[1].user.text, '후속');
  assert.equal(m2.turns[0].key, 't1');
});

test('date divider: first turn, and after more than an hour of silence', () => {
  const l = log();
  l.add('turn-lifecycle', { event: 'start', turnId: 't1', runId: 'r' }, 1000);
  l.add('user', { content: [{ type: 'text', text: 'a' }] }, 1001);
  l.add('assistant', { content: [text('1')], stopReason: 'stop' }, 2000);
  l.add('turn-lifecycle', { event: 'start', turnId: 't2', runId: 'r' }, 1000 + 1800000);
  l.add('user', { content: [{ type: 'text', text: 'b' }] }, 1001 + 1800000);
  l.add('assistant', { content: [text('2')], stopReason: 'stop' }, 1802000);
  l.add('turn-lifecycle', { event: 'start', turnId: 't3', runId: 'r' }, 1802000 + 3600001);
  l.add('user', { content: [{ type: 'text', text: 'c' }] }, 1802001 + 3600001);
  l.add('assistant', { content: [text('3')], stopReason: 'stop' }, 6000000);
  const m = build(l.rows);
  assert.deepEqual(m.turns.map((t) => t.divider !== null), [true, false, true]);
});

test('the streaming message joins the last turn; a row with the same timestamp wins over a stale live copy', () => {
  const l = runningLog();
  const live = { timestamp: 9000, parts: [{ type: 'text', text: '쓰는 중인 답' }] };
  const m = build(l.rows, { status: 'running', live, last_row_id: 100 });
  assert.equal(m.turns.length, 1);
  assert.equal(m.turns[0].answer.text, '쓰는 중인 답');
  // the same message is already a row
  const l2 = runningLog();
  const written = l2.asst([text('다 쓴 답')]);
  const m2 = build(l2.rows, { status: 'running', live: { timestamp: written.timestamp, parts: [{ type: 'text', text: '다 쓴 답(옛)' }] }, last_row_id: 100 });
  assert.equal(m2.turns[0].answer.text, '다 쓴 답');
  // live is ignored when the session is not running
  assert.equal(build(l.rows, { status: 'idle', live, last_row_id: 100 }).turns[0].answer, null);
});

test('running line: tool title, thinking title from the last bold phrase, "생각 중", gone when text is last', () => {
  const l = log();
  l.start(); l.user('x');
  const withLive = (parts) => build(l.rows, { status: 'running', live: { timestamp: 9000, parts }, last_row_id: 100 });
  let m = withLive([{ type: 'thinking', text: '**첫 계획**\n...\n**파일 살펴보기**\n뒤' }]);
  assert.deepEqual({ kind: m.indicator.kind, title: m.indicator.title }, { kind: 'thinking', title: '파일 살펴보기' });
  m = withLive([{ type: 'thinking', text: '굵은 글씨 없음' }]);
  assert.equal(m.indicator.title, '생각 중');
  m = withLive([{ type: 'toolCall', id: 'a', name: 'read_file', arguments: '{"path":"D:\\\\w\\\\notes.md' }]);
  assert.deepEqual({ kind: m.indicator.kind, title: m.indicator.title }, { kind: 'tool', title: 'notes.md 읽는 중' });
  m = withLive([{ type: 'toolCall', id: 'a', name: 'read_file', arguments: '{"path":"n.md"}' }, { type: 'thinking', text: '**마무리**' }]);
  assert.equal(m.indicator.kind, 'tool'); // a call without a result wins over the thinking title
  m = withLive([{ type: 'thinking', text: '**생각**' }, { type: 'text', text: '답이 시작됨' }]);
  assert.equal(m.indicator, null);
  // idle -> never
  assert.equal(build(l.rows, { status: 'idle' }).indicator, null);
  // a finished tool call and nothing streaming: back to the thinking title
  const l2 = runningLog();
  assert.equal(build(l2.rows, RUNNING).indicator.title, '생각 중');
});

test('the trailing group of a running turn moves into the running line', () => {
  const l = log();
  l.start(); l.user('x');
  l.asst([call('a', 'read_file', { path: 'a' }), call('b', 'read_file', { path: 'b' })], 'toolUse');
  l.result('a', 'read_file', 'x');
  const m = build(l.rows, RUNNING);
  assert.equal(m.turns[0].tailGroup.calls.length, 2);
  assert.equal(stepsItems(m.turns[0])[0].lines.length, 0); // removed from the body
  assert.equal(m.indicator.kind, 'tool');
  assert.equal(m.indicator.title, 'b 읽는 중');
  assert.equal(m.indicator.tail.calls.length, 2);
  // finished turn: stays a normal group in the body
  const done = build(l.rows, { status: 'idle' });
  assert.equal(done.turns[0].tailGroup, null);
  assert.equal(stepsItems(done.turns[0])[0].lines[0].type, 'group');
  // a single trailing call moves too (docs/ASIDE_CHAT_VIEW.md 1.4 and 9, rule 11)
  const l2 = log();
  l2.start(); l2.user('x'); l2.asst([call('a', 'read_file', { path: 'a' })], 'toolUse');
  const m2 = build(l2.rows, RUNNING);
  assert.equal(m2.turns[0].tailGroup.calls.length, 1);
  assert.equal(stepsItems(m2.turns[0])[0].lines.length, 0);
  assert.equal(m2.indicator.title, 'a 읽는 중');
  // once the turn is over the call is an ordinary line again
  const done2 = build(l2.rows, { status: 'idle' });
  assert.equal(done2.turns[0].tailGroup, null);
  assert.equal(stepsItems(done2.turns[0])[0].lines.length, 1);
});

test('an error box is kept only on the last answer row of the conversation', () => {
  const l = log();
  l.start(); l.user('first');
  l.asst([text('partial')], 'error', { errorMessage: 'provider failed' });
  const only = build(l.rows, { status: 'errored' });
  assert.equal(only.turns[0].error.message, 'provider failed');
  l.start(); l.user('second');
  l.asst([text('fine')], 'stop');
  const later = build(l.rows, { status: 'idle' });
  assert.equal(later.turns[0].error, null);
  assert.equal(later.turns[1].error, null);
});

test('holdIndicator keeps a value for at least a second', () => {
  const a = { kind: 'thinking', title: '생각 중', icon: '…' };
  const b = { kind: 'tool', title: 'a 읽는 중', icon: '≡' };
  let held = M.holdIndicator(null, a, 1000);
  assert.deepEqual([held.value, held.since, held.waitMs], [a, 1000, 0]);
  held = M.holdIndicator(held, b, 1400);
  assert.equal(held.value, a);
  assert.equal(held.waitMs, 600);
  held = M.holdIndicator(held, b, 2000);
  assert.equal(held.value, b);
  assert.equal(held.since, 2000);
  assert.equal(held.waitMs, 0);
  // same value: the clock keeps running
  const same = M.holdIndicator(held, { ...b }, 2500);
  assert.equal(same.since, 2000);
  // gone -> gone at once
  assert.equal(M.holdIndicator(held, null, 2100).value, null);
});

// ---- retry, todo pill, queue ----------------------------------------------------------------------------------------

test('retry line, todo pill conditions and read-only queue', () => {
  const l = runningLog();
  const todos = [{ id: '1', content: '읽기', status: 'completed' }, { id: '2', content: '쓰기', status: 'in_progress' }, { id: '3', content: '확인', status: 'cancelled' }, { id: '4', content: '정리', status: 'weird' }];
  let m = build(l.rows, { ...RUNNING, retry: { attempt: 2, max_attempts: 3, delay_ms: 4000 }, todos, queued: [{ timestamp: 5, text: '다음 질문' }] });
  assert.deepEqual(m.retry, { attempt: 2, max: 3 });
  assert.equal(m.indicator, null); // the retry line replaces the running line
  assert.equal(m.todo.done, 1);
  assert.equal(m.todo.total, 4);
  assert.equal(m.todo.items[3].status, 'pending');
  assert.deepEqual(m.queued, [{ timestamp: 5, text: '다음 질문' }]);
  assert.equal(build(l.rows, { status: 'suspended', todos }).todo.total, 4);
  for (const status of ['idle', 'errored', 'interrupted', 'aborted']) assert.equal(build(l.rows, { status, todos }).todo, null, status);
  assert.equal(build(l.rows, { ...RUNNING, todos: [] }).todo, null);
  assert.equal(M.todoPill(null), null);
});

test('rows of unknown roles are skipped and an empty log is empty', () => {
  const l = log();
  l.add('compaction', { content: 'x' });
  l.add('system-message', { kind: 'agent_message', content: 'x' });
  l.add('user-message-metadata', {});
  assert.equal(build(l.rows).turns.length, 0);
  assert.equal(build([]).empty, true);
  assert.equal(build(undefined).empty, true);
  assert.equal(M.buildSessionModel().empty, true);
});

// ---- incremental rows ------------------------------------------------------------------------------------------------

function storeHarness(replies) {
  const calls = [];
  const timers = [];
  let changes = 0;
  const pending = [];
  const send = (cmd) => new Promise((resolve) => { calls.push(cmd); pending.push(() => resolve(replies(cmd))); });
  const store = M.createRowStore({ send, schedule: (fn, ms) => timers.push({ fn, ms }), onChange: () => { changes += 1; }, limit: 500 });
  const settle = async () => { while (pending.length) { pending.shift()(); await new Promise((r) => setImmediate(r)); } };
  return { store, calls, timers, settle, changes: () => changes };
}
const rowsOf = (...ids) => ids.map((id) => ({ id, role: 'user', timestamp: id, content: [] }));

test('row store: first fetch uses after:null, follows `more`, and then stays quiet until last_row_id grows', async () => {
  const pages = [{ ok: true, rows: rowsOf(10, 20), more: true }, { ok: true, rows: rowsOf(30), more: false }];
  const h = storeHarness(() => pages.shift());
  h.store.sync('c1', 30);
  await h.settle();
  assert.deepEqual(h.calls.map((c) => [c.type, c.conversation_id, c.after, c.limit]), [['ai_session_rows', 'c1', null, 500], ['ai_session_rows', 'c1', 20, 500]]);
  assert.deepEqual(h.store.rows().map((r) => r.id), [10, 20, 30]);
  assert.equal(h.store.lastId(), 30);
  assert.equal(h.store.behind(), false);
  h.store.sync('c1', 30);
  await h.settle();
  assert.equal(h.calls.length, 2); // nothing new
  // growth: incremental from the last id
  const next = [{ ok: true, rows: rowsOf(10), more: false }, { ok: true, rows: rowsOf(40), more: false }];
  const h2 = storeHarness(() => next.shift());
  h2.store.sync('c1', 10);
  await h2.settle();
  h2.store.sync('c1', 40);
  assert.equal(h2.store.behind(), true);
  await h2.settle();
  assert.equal(h2.calls[1].after, 10);
  assert.deepEqual(h2.store.rows().map((r) => r.id), [10, 40]);
});

test('row store: no overlapping requests; a state that moves on while fetching is picked up by the same loop', async () => {
  const pages = [{ ok: true, rows: rowsOf(10), more: false }, { ok: true, rows: rowsOf(20), more: false }];
  const h = storeHarness(() => pages.shift());
  h.store.sync('c1', 10);
  h.store.sync('c1', 10);
  h.store.sync('c1', 20); // arrives while the first request is open
  assert.equal(h.calls.length, 1);
  await h.settle();
  assert.equal(h.calls.length, 2);
  assert.equal(h.calls[1].after, 10);
  assert.deepEqual(h.store.rows().map((r) => r.id), [10, 20]);
  assert.equal(h.store.busy(), false);
});

test('row store: switching conversations starts over and drops the late reply of the old one', async () => {
  const h = storeHarness((cmd) => ({ ok: true, rows: cmd.conversation_id === 'c1' ? rowsOf(10) : rowsOf(77), more: false }));
  h.store.sync('c1', 10);
  h.store.sync('c2', 77); // c1's request is still open
  await h.settle();
  assert.deepEqual(h.calls.map((c) => [c.conversation_id, c.after]), [['c1', null], ['c2', null]]);
  assert.deepEqual(h.store.rows().map((r) => r.id), [77]);
  h.store.sync(null, null);
  assert.deepEqual(h.store.rows(), []);
});

test('row store: a smaller last_row_id (cleared conversation) refetches from the start', async () => {
  const pages = [{ ok: true, rows: rowsOf(10, 20), more: false }, { ok: true, rows: rowsOf(5), more: false }];
  const h = storeHarness(() => pages.shift());
  h.store.sync('c1', 20);
  await h.settle();
  h.store.sync('c1', 5);
  await h.settle();
  assert.deepEqual(h.calls.map((c) => c.after), [null, null]);
  assert.deepEqual(h.store.rows().map((r) => r.id), [5]);
});

test('row store: a failed fetch backs off instead of looping, then tries again', async () => {
  let ok = false;
  const h = storeHarness(() => (ok ? { ok: true, rows: rowsOf(10), more: false } : { ok: false, error: 'x' }));
  h.store.sync('c1', 10);
  await h.settle();
  assert.equal(h.calls.length, 1);
  assert.equal(h.timers.length, 1);
  assert.equal(h.timers[0].ms, 2000);
  h.store.sync('c1', 10); // every render calls sync: still no request during the back-off
  h.store.sync('c1', 10);
  assert.equal(h.calls.length, 1);
  ok = true;
  h.timers[0].fn();
  h.store.sync('c1', 10);
  await h.settle();
  assert.equal(h.calls.length, 2);
  assert.deepEqual(h.store.rows().map((r) => r.id), [10]);
  // an empty reply while behind is a stall, not a busy loop
  const h2 = storeHarness(() => ({ ok: true, rows: [], more: false }));
  h2.store.sync('c1', 99);
  await h2.settle();
  assert.equal(h2.calls.length, 1);
  assert.equal(h2.timers.length, 1);
});

test('row store: duplicate rows are not added twice', async () => {
  const pages = [{ ok: true, rows: rowsOf(10, 20), more: false }, { ok: true, rows: rowsOf(20, 30), more: false }];
  const h = storeHarness(() => pages.shift());
  h.store.sync('c1', 20);
  await h.settle();
  h.store.sync('c1', 30);
  await h.settle();
  assert.deepEqual(h.store.rows().map((r) => r.id), [10, 20, 30]);
});

// ---- R4: question / confirmation tools and waiting turns ------------------------------------------------

const ASK_ARGS = { questions: [
  { question: '어느 색?', header: '색', options: [{ label: '빨강', description: '' }, { label: '파랑', description: '' }] },
  { question: '무엇을 더?', header: '추가', multiple: true, options: [{ label: 'A', description: '' }, { label: 'B', description: '' }] },
] };
const ASK_RESULT = 'Asked user 2 question(s). Received response.\nUser responses to asked questions:\n- 색: 파랑\n- 추가: custom: 땅콩, 잼';

function askLog(withResult) {
  const l = log();
  l.start(); l.user('질문해 줘');
  l.asst([call('q1', 'ask_user_question', ASK_ARGS)], 'toolUse');
  if (withResult) l.result('q1', 'ask_user_question', ASK_RESULT);
  return l;
}
const firstLine = (turn) => turn.body.find((item) => item.type === 'steps').lines[0];

test('ask_user_question: waiting line, then "질문 N개 함" with the answers matched by header and "custom: " removed', () => {
  const waiting = M.buildSessionModel({ rows: askLog(false).rows, session: { status: 'suspended', suspension: { id: 's1', kind: 'ask-user-question', tool_call_id: 'q1', questions: [] } } });
  const w = firstLine(waiting.turns[0]);
  assert.equal(w.title, '질문 준비 중');
  assert.equal(w.waiting, true);
  assert.equal(w.phase, 'present');
  assert.equal(w.panel, null);
  assert.equal(w.standalone, true);

  const done = M.buildSessionModel({ rows: askLog(true).rows, session: { status: 'idle' } });
  const line = firstLine(done.turns[0]);
  assert.equal(line.title, '질문 2개 함');
  assert.equal(line.expand, 'open');
  assert.equal(line.waiting, false);
  assert.deepEqual(line.panel, { type: 'questions', items: [{ question: '어느 색?', answer: '파랑' }, { question: '무엇을 더?', answer: '땅콩, 잼' }] });
});

test('ask_user_question: one question says "질문 1개 함"; the line never joins a group', () => {
  const l = log();
  l.start(); l.user('x');
  l.asst([call('r', 'read_file', { path: 'a' }), call('q', 'ask_user_question', { questions: [ASK_ARGS.questions[0]] }), call('r2', 'read_file', { path: 'b' })], 'toolUse');
  l.result('r', 'read_file', 'x'); l.result('q', 'ask_user_question', 'Asked user 1 question(s). Received response.\nUser responses to asked questions:\n- 색: 빨강'); l.result('r2', 'read_file', 'y');
  const turn = M.buildSessionModel({ rows: l.rows, session: { status: 'idle' } }).turns[0];
  const lines = turn.body.find((item) => item.type === 'steps').lines;
  assert.deepEqual(lines.map((x) => x.type), ['line', 'line', 'line']);
  assert.equal(lines[1].title, '질문 1개 함');
  assert.equal(lines[1].panel.items[0].answer, '빨강');
});

test('request_action_confirmation: "행동 검토 중" -> confirmed / not confirmed, manual expand with the message', () => {
  const args = { title: '메일 보내기', message: '김 과장에게 보냅니다' };
  const make = (resultText) => {
    const l = log();
    l.start(); l.user('x');
    l.asst([call('c1', 'request_action_confirmation', args)], 'toolUse');
    if (resultText !== null) l.result('c1', 'request_action_confirmation', resultText);
    return l.rows;
  };
  const pending = firstLine(M.buildSessionModel({ rows: make(null), session: { status: 'suspended', suspension: { id: 's', kind: 'action-confirmation', title: 't', message: 'm' } } }).turns[0]);
  assert.equal(pending.title, '행동 검토 중');
  assert.equal(pending.waiting, true); // no tool_call_id: the last call without a result
  assert.equal(pending.expand, 'manual');
  assert.deepEqual(pending.panel, { type: 'confirm', title: '메일 보내기', message: '김 과장에게 보냅니다' });
  assert.equal(firstLine(M.buildSessionModel({ rows: make('User confirmed the action: 메일'), session: { status: 'idle' } }).turns[0]).title, '행동 확인됨');
  assert.equal(firstLine(M.buildSessionModel({ rows: make('User did not confirm. Do not perform the proposed action.'), session: { status: 'idle' } }).turns[0]).title, '행동 확인 안 됨');
  assert.equal(firstLine(M.buildSessionModel({ rows: make('User did not confirm and replied with instructions instead. Follow them: x'), session: { status: 'idle' } }).turns[0]).title, '행동 확인 안 됨');
});

test('a waiting turn: fold open, clock stops at the wait start, no running line, header says "동안 작업함"', () => {
  const l = log();
  l.add('turn-lifecycle', { event: 'start', turnId: 't1', runId: 'r' }, 1000);
  l.add('user', { content: [{ type: 'text', text: 'x' }] }, 1001);
  l.add('assistant', { content: [call('q1', 'ask_user_question', ASK_ARGS)], stopReason: 'toolUse' }, 4000);
  const session = (extra) => ({ status: 'suspended', suspension: { id: 's1', kind: 'ask-user-question', tool_call_id: 'q1', ...extra } });
  const model = M.buildSessionModel({ rows: l.rows, session: session({ created_at_ms: 9000 }), now: 99999 });
  const turn = model.turns[0];
  assert.equal(turn.fold.running, false);
  assert.equal(turn.fold.waiting, true);
  assert.equal(turn.fold.defaultOpen, true);
  assert.equal(turn.fold.headerVisible, true);
  assert.equal(turn.fold.endTs, 9000);
  assert.equal(M.foldHeader(turn.fold, 99999), '8초 동안 작업함');
  assert.equal(model.indicator, null);
  assert.deepEqual(model.suspension, { id: 's1', kind: 'ask-user-question' });
  // without created_at_ms the last row time is used
  assert.equal(M.buildSessionModel({ rows: l.rows, session: session({}), now: 99999 }).turns[0].fold.endTs, 4000);
  // a resolved suspension is gone
  assert.equal(M.buildSessionModel({ rows: l.rows, session: session({ resolved_at_ms: 9500 }), now: 1 }).suspension, null);
  assert.equal(M.activeSuspension({ suspension: { id: 'x', kind: 'weird' } }), null);
});

test('a waiting approval marks only the pending call; other lines keep their phase', () => {
  const l = log();
  l.start(); l.user('x');
  l.asst([call('a', 'read_file', { path: 'a.txt' }), call('w', 'write_file', { path: 'b.txt', content: 'z' })], 'toolUse');
  l.result('a', 'read_file', 'ok');
  const turn = M.buildSessionModel({ rows: l.rows, session: { status: 'suspended', suspension: { id: 'ap', kind: 'approval', tool_call_id: 'w', can_remember: true, request: { type: 'file', op: 'write', path: 'b.txt' } } } }).turns[0];
  const group = turn.body.find((item) => item.type === 'steps').lines[0];
  const calls = group.type === 'group' ? group.calls : [group];
  assert.equal(calls.find((c) => c.id === 'a').waiting, false);
  assert.equal(calls.find((c) => c.id === 'w').waiting, true);
  assert.equal(calls.find((c) => c.id === 'w').phase, 'present');
  assert.equal(calls.find((c) => c.id === 'a').phase, 'past');
});

// ---- repl line ------------------------------------------------------------------------------------

function replTurn(calls, session = { status: 'idle' }) {
  const l = log();
  l.start(); l.user('해줘');
  calls.forEach((c, i) => {
    l.asst([call(c.id || `r${i}`, 'repl', c.args)], 'toolUse');
    if (c.result !== false) l.result(c.id || `r${i}`, 'repl', c.text === undefined ? 'ok' : c.text, { isError: !!c.isError, details: c.details || {} });
  });
  l.asst([text('끝')]); l.ev('end');
  return build(l.rows, session).turns[0];
}
const replLine = (args, extra = {}) => lineOf(replTurn([{ id: 'r', args, ...extra }]), 'r');

test('repl title: argument title, "코드 실행" when missing, partial JSON while streaming, same text in every phase', () => {
  assert.equal(replLine({ title: '검색창 열기', code: '1' }).title, '검색창 열기');
  assert.equal(replLine({ code: '1' }).title, '코드 실행');
  assert.equal(replLine({ title: '   ', code: '1' }).title, '코드 실행');
  const l = log();
  l.start(); l.user('x');
  const live = (args) => ({ status: 'running', live: { timestamp: 9000, parts: [call('s', 'repl', args)] }, last_row_id: 0 });
  const partial = build(l.rows, live('{"title":"페이지 읽는 중","code":"await page.cl')).turns[0];
  assert.equal(lineOf(partial, 's').title, '페이지 읽는 중');
  assert.equal(lineOf(partial, 's').phase, 'present');
  const noTitle = build(l.rows, live('{"code":"await pa')).turns[0];
  assert.equal(lineOf(noTitle, 's').title, '코드 실행');
  const done = replLine({ title: '검색창 열기', code: '1' });
  assert.equal(done.phase, 'past');
  assert.equal(done.title, '검색창 열기');
  assert.equal(done.expand, 'manual');
});

test('repl error: error flag (badge) and an error panel state', () => {
  const line = replLine({ code: 'throw 1' }, { isError: true, text: 'boom' });
  assert.equal(line.error, true);
  assert.equal(line.panel.state, 'error');
  assert.equal(line.panel.text, 'boom');
});

test('repl icon kind: no browser global -> code; each action; the last action in the code wins', () => {
  const kind = (code, title) => replLine({ title, code }).iconKind;
  assert.equal(kind('const x = 1 + 1; return x;'), 'code');
  assert.equal(kind('await foo.click("a")'), 'code'); // click without a browser global
  assert.equal(kind('await page.goto("https://a.b")'), 'browser');
  assert.equal(kind('await page.fill("#a", "b")'), 'type');
  assert.equal(kind('await page.keyboard.press("Enter")'), 'type');
  assert.equal(kind('await page.locator("a").pressSequentially("b")'), 'type');
  assert.equal(kind('await page.locator("a").insertText("b")'), 'type');
  assert.equal(kind('const t = await openTab("https://a.b")'), 'tab');
  assert.equal(kind('await closeTab(t)'), 'tab');
  assert.equal(kind('await tabs[1].activate()'), 'tab');
  assert.equal(kind('await page.click("#a")'), 'click');
  assert.equal(kind('await page.dblclick("#a")'), 'click');
  assert.equal(kind('await page.tap("#a")'), 'click');
  assert.equal(kind('await page.check("#a")'), 'click');
  assert.equal(kind('await page.locator("a").scrollIntoView()'), 'scroll');
  assert.equal(kind('await page.mouse.wheel(0, 300)'), 'scroll');
  assert.equal(kind('await page.screenshot()'), 'screenshot');
  assert.equal(kind('await annotatedScreenshot(page)'), 'screenshot');
  // the last one in the code wins, whatever the order of the kinds
  assert.equal(kind('await page.click("#a"); await page.fill("#b", "c"); await page.screenshot();'), 'screenshot');
  assert.equal(kind('await page.screenshot(); await page.click("#a");'), 'click');
  assert.equal(kind('await page.fill("#b", "c"); await openTab("u");'), 'tab');
  assert.equal(kind('await openTab("u"); await page.fill("#b", "c");'), 'type');
  // each kind has its own glyph
  assert.equal(new Set(Object.values(M.REPL_ICONS)).size, Object.keys(M.REPL_ICONS).length);
  assert.equal(replLine({ code: 'await page.click("#a")' }).icon, M.REPL_ICONS.click);
});

test('redactCode: string argument of fill/type/pressSequentially/insertText, three quote kinds, two arguments, variables stay', () => {
  const R = M.redactCode;
  assert.equal(R("await page.fill('#id', 'secret')"), "await page.fill('#id', [redacted])");
  assert.equal(R('await page.type("#id", "secret")'), 'await page.type("#id", [redacted])');
  assert.equal(R('await page.locator(x).pressSequentially(`secret`)'), 'await page.locator(x).pressSequentially([redacted])');
  assert.equal(R("await el.insertText('비밀 값')"), 'await el.insertText([redacted])');
  assert.equal(R("await el.fill('a,b)c', { force: true })"), 'await el.fill([redacted], { force: true })');
  assert.equal(R("await el.fill('x', 'it\\'s a (test), ok')"), "await el.fill('x', [redacted])");
  assert.equal(R('await el.fill(`pw ${a + b} ${"}"}`)'), 'await el.fill([redacted])');
  // variables and expressions stay as they are
  assert.equal(R("await page.fill('#id', password)"), "await page.fill('#id', password)");
  assert.equal(R('await el.fill(password)'), 'await el.fill(password)');
  assert.equal(R("await el.fill('a' + b)"), "await el.fill('a' + b)");
  // several calls, other calls untouched
  assert.equal(R("await a.fill('1');\nawait page.click('#ok');\nawait b.type('#x', \"2\");\nawait c.fill(v);"), "await a.fill([redacted]);\nawait page.click('#ok');\nawait b.type('#x', [redacted]);\nawait c.fill(v);");
  // unfinished code while streaming: an open string is cut off too
  assert.equal(R("await el.fill('#a', 'half typed pass"), "await el.fill('#a', [redacted]");
  assert.equal(R('await el.fill("abc"'), 'await el.fill([redacted]');
  assert.equal(R('no calls here'), 'no calls here');
});

test('repl panel: redacted code, output text, 8,000-char cut with row id, elapsed time and token estimate', () => {
  const code = "await page.fill('#pw', 'hunter2');\n" + 'x'.repeat(5);
  const line = replLine({ code }, { details: { elapsedMs: 1234.4 }, text: 'y'.repeat(8100) });
  assert.equal(line.panel.type, 'repl');
  assert.equal(line.panel.code.includes('hunter2'), false);
  assert.equal(line.panel.code.includes('[redacted]'), true);
  assert.equal(line.panel.meta, `1234ms ⋅ ${Math.ceil(code.length / 4)} tokens`);
  assert.equal(line.panel.text.length, M.OUTPUT_LIMIT);
  assert.equal(line.panel.truncated, true);
  assert.equal(typeof line.panel.rowId, 'number');
  assert.equal(JSON.stringify(line).includes('hunter2'), false);
  assert.equal(replLine({ code: '1+1' }).panel.meta, ''); // no elapsedMs, no tooltip
  assert.equal(replLine({ code: '12345' }, { details: { elapsedMs: 5 } }).panel.meta, '5ms ⋅ 2 tokens');
});

test('summaries: "웹 탐색" (priority 3) for browser code, "동작 실행" (priority 5) for plain code, failures are not counted', () => {
  const group = (calls) => replTurn(calls).body.find((e) => e.type === 'steps').lines[0];
  const web = group([{ args: { code: 'await page.goto("u")' } }, { args: { code: '1+1' } }]);
  assert.equal(web.type, 'group');
  assert.equal(web.title, '웹 탐색');
  assert.equal(web.icon, M.REPL_ICONS.browser);
  assert.equal(group([{ args: { code: '1+1' } }, { args: { code: 'return 2' } }]).title, '동작 실행');
  assert.equal(group([{ args: { code: 'const s = await snapshot()' } }, { args: { code: '1' } }]).title, '웹 탐색');
  assert.equal(group([{ args: { code: 'await page.goto("u")' }, isError: true }, { args: { code: '1' } }]).title, '동작 실행');
  assert.equal(group([{ args: { code: 'await page.goto("u")' }, isError: true }, { args: { code: '1' }, isError: true }]).title, '도구 활동');
  // priority: edit (1) < web (3) < read (4) < tool/actions (5)
  const l = log();
  l.start(); l.user('x');
  l.asst([call('a', 'repl', { code: '1' }), call('b', 'read_file', { path: 'a.txt' }), call('c', 'repl', { code: 'await page.goto("u")' }), call('d', 'bash', {})], 'toolUse');
  l.result('a', 'repl', 'ok'); l.result('b', 'read_file', 'ok'); l.result('c', 'repl', 'ok'); l.result('d', 'bash', 'ok');
  l.asst([text('끝')]); l.ev('end');
  const mixed = stepsItems(build(l.rows).turns[0])[0].lines[0];
  assert.equal(mixed.title, '웹 탐색, 파일 1개 읽음, 도구 1개 사용');
  assert.equal(mixed.icon, M.REPL_ICONS.browser);
  const l2 = log();
  l2.start(); l2.user('x');
  l2.asst([call('a', 'repl', { code: '1' }), call('d', 'bash', {}), call('b', 'read_file', { path: 'a.txt' })], 'toolUse');
  l2.result('a', 'repl', 'ok'); l2.result('d', 'bash', 'ok'); l2.result('b', 'read_file', 'ok');
  l2.asst([text('끝')]); l2.ev('end');
  assert.equal(stepsItems(build(l2.rows).turns[0])[0].lines[0].title, '파일 1개 읽음, 도구 1개 사용, 동작 실행');
});

test('a repl call with an image result stays out of the group and keeps its own line', () => {
  const l = log();
  l.start(); l.user('x');
  l.asst([call('a', 'repl', { code: '1' }), call('b', 'repl', { code: 'await page.screenshot()' }), call('c', 'repl', { code: '2' }), call('d', 'repl', { code: '3' })], 'toolUse');
  l.result('a', 'repl', 'ok');
  l.add('toolResult', { toolCallId: 'b', toolName: 'repl', content: [{ type: 'text', text: 'shot' }, { type: 'image', path: 'tmp/s.png', mimeType: 'image/png' }], details: {}, isError: false });
  l.result('c', 'repl', 'ok'); l.result('d', 'repl', 'ok');
  l.asst([text('끝')]); l.ev('end');
  const lines = stepsItems(build(l.rows).turns[0])[0].lines;
  assert.deepEqual(lines.map((x) => x.type), ['line', 'line', 'group']); // a alone, b with image, c+d grouped
  assert.equal(lines[1].images.length, 1);
  assert.equal(lines[2].calls.length, 2);
});

// ---- R5: user-message-metadata rows (docs/CEF_R5_CONTEXT.md 1.2, 6.3) ---------------------------

test('a user-message-metadata row belongs to the user row that follows it and is no row of its own', () => {
  const l = log();
  l.start();
  l.add('user-message-metadata', { attachments: [
    { id: 'a1', type: 'file', name: '보고서.txt', mimeType: 'text/plain', path: './attachments/보고서.txt', size: 12 },
    { id: 'a2', type: 'file', name: '붙여넣은-글.txt', mimeType: 'text/plain', path: './attachments/x.txt', pastedText: { characterCount: 5120, preview: '앞부분' } },
    { id: 'a3', type: 'directory', name: '자료', path: 'D:\\자료' },
    { id: 'a4', type: 'tab', name: '탭', url: 'https://example.com/a', targetId: 'T1', current: true },
    { id: 'a5', type: 'selection', selectionKind: 'text', sourceKind: 'document', text: '고른 글', truncated: false },
    { id: 'a6', type: 'future-kind', name: '모름' },
  ] });
  l.user('읽어 줘');
  l.asst([text('네', 'final_answer')]);
  const m = build(l.rows);
  assert.equal(m.turns.length, 1);
  const user = m.turns[0].user;
  assert.equal(user.text, '읽어 줘');
  assert.deepEqual(user.attachments.map((a) => a.type), ['file', 'file', 'directory', 'tab', 'selection'], 'an unknown type is skipped');
  assert.equal(user.attachments[0].path, './attachments/보고서.txt');
  assert.deepEqual(user.attachments[1].pastedText, { characterCount: 5120, preview: '앞부분' });
  assert.equal(user.attachments[3].targetId, 'T1');
  assert.equal(user.attachments[3].current, true);
  assert.equal(user.attachments[4].sourceKind, 'document');
});

test('a user row without a metadata row has no attachments field; the metadata of one message does not leak into the next', () => {
  const l = log();
  l.start('t1');
  l.add('user-message-metadata', { attachments: [{ id: 'a', type: 'file', name: 'a.txt', path: './attachments/a.txt' }] });
  l.user('첫째');
  l.asst([text('답', 'final_answer')]);
  l.ev('end');
  l.start('t2');
  l.user('둘째');
  const m = build(l.rows);
  assert.equal(m.turns[0].user.attachments.length, 1);
  assert.equal('attachments' in m.turns[1].user, false);
});

test('a metadata row does not move the turn clock (it is written 1 ms before the user row)', () => {
  const l = log();
  l.add('user-message-metadata', { attachments: [{ id: 'a', type: 'tab', name: 't', url: 'https://x.test/', targetId: 'T' }] }, 5000 - 1);
  l.add('user', { content: [{ type: 'text', text: '질문' }] }, 5000);
  const m = build(l.rows);
  assert.equal(m.turns.length, 1);
  assert.equal(m.turns[0].user.timestamp, 5000);
});

test('steering rows carry their attachments into the steering bubble; pending steering and queued items carry the summary', () => {
  const l = log();
  l.start();
  l.user('시작');
  l.add('steering', { id: 's1', content: '이것도', after: null, attachments: [{ id: 'f', type: 'file', name: 'b.png', mimeType: 'image/png', path: './attachments/b.png' }] });
  const m = build(l.rows, { status: 'running', steering: [{ id: 's2', text: '대기', state: 'pending', timestamp: 9000, attachments: [{ type: 'tab', name: '탭' }] }], queued: [{ timestamp: 9100, text: '', attachments: [{ type: 'file', name: 'c.txt' }] }, { timestamp: 9200, text: '글만' }] });
  const steers = m.turns[0].body.filter((e) => e.type === 'steering');
  assert.equal(steers.length, 2);
  assert.equal(steers[0].attachments[0].name, 'b.png');
  assert.deepEqual(steers[1].attachments.map((a) => [a.type, a.name]), [['tab', '탭']]);
  assert.equal(m.queued[0].attachments[0].name, 'c.txt');
  assert.equal('attachments' in m.queued[1], false);
});

// ---- what the first run of the two halves together showed (docs/CEF_R5_CONTEXT.md 14.2) ----------------------------

test('a user message after a steering message does not break the model, with and without attachments', () => {
  const { l, first } = steerLog();
  l.steer('s1', '끼어들기', { timestamp: first.timestamp, contentIndex: 0 });
  l.add('user-message-metadata', { attachments: [{ id: 'f1', type: 'file', name: 'a.txt', mimeType: 'text/plain', path: './attachments/a.txt', size: 3 }] });
  l.user('끼어들기', { metadata: { steer: true, steeringMessageId: 's1' } });
  l.asst([text('답')]);
  l.ev('end');
  // a plain message, a second steer without attachments, and a message with attachments
  l.user('다음 질문');
  l.start('t2');
  l.steer('s2', '또 끼어들기', undefined);
  l.user('또 끼어들기', { metadata: { steer: true, steeringMessageId: 's2' } });
  l.asst([text('답 2')]);
  l.ev('end', 't2');
  l.add('user-message-metadata', { attachments: [{ id: 't1', type: 'tab', name: '탭', url: 'https://example.com/', targetId: 'T1' }] });
  l.user('탭과 함께');
  const m = build(l.rows);
  assert.deepEqual(m.turns.map((t) => (t.user ? t.user.text : null)), ['x', '다음 질문', '탭과 함께']);
  const steers = m.turns.flatMap((t) => t.body.filter((e) => e.type === 'steering'));
  assert.deepEqual(steers.map((s) => [s.text, (s.attachments || []).map((a) => a.name)]), [['끼어들기', ['a.txt']], ['또 끼어들기', []]]);
  assert.equal(m.turns[1].user.attachments, undefined, 'the attachments of the steering message do not leak to the next message');
  assert.deepEqual(m.turns[2].user.attachments.map((a) => a.name), ['탭']);
});

test('a metadata row and its user row on two pages of ai_session_rows are joined once both have arrived', async () => {
  const l = log();
  l.add('user-message-metadata', { attachments: [{ id: 'f1', type: 'file', name: '메모.txt', mimeType: 'text/plain', path: './attachments/메모.txt', size: 9 }] });
  l.user('파일을 봐 주세요');
  l.start();
  l.asst([text('답')]);
  l.ev('end');
  const all = l.rows;
  const gates = [];
  const pages = [];
  // One row on a page: the metadata row is the whole first page.
  const send = (command) => new Promise((resolve) => {
    gates.push(() => {
      const rest = all.filter((row) => command.after === null || row.id > command.after);
      pages.push(rest.slice(0, 1).map((row) => row.role));
      resolve({ ok: true, rows: rest.slice(0, 1), more: rest.length > 1 });
    });
  });
  const seen = [];
  const store = M.createRowStore({ send, schedule: () => {}, onChange: () => { const m = build(store.rows()); seen.push(m.turns.map((t) => (t.user ? [t.user.text, (t.user.attachments || []).map((a) => a.name)] : null))); }, limit: 1 });
  store.sync('c1', all[all.length - 1].id);
  for (let i = 0; i < all.length; i += 1) { gates[i](); for (let k = 0; k < 4; k += 1) await new Promise((resolve) => setImmediate(resolve)); }
  assert.deepEqual(pages.slice(0, 2), [['user-message-metadata'], ['user']]);
  assert.deepEqual(seen[0], [], 'the metadata row alone draws nothing');
  assert.deepEqual(seen[1], [['파일을 봐 주세요', ['메모.txt']]], 'the user row of the next page takes the attachments');
  assert.deepEqual(seen[seen.length - 1], [['파일을 봐 주세요', ['메모.txt']]]);
});

// ---- skills: a read of a skill's SKILL.md (docs/CEF_R7_SKILLS.md 3) ----------------------------------------------

test('a read_file whose result names a skill is titled "<이름> 스킬 사용"; a failed read stays a failed read', () => {
  const mk = (details, opts = {}) => {
    const l = log();
    l.start(); l.user('x');
    l.asst([call('a', 'read_file', { path: 'C:/skills/weekly/SKILL.md' })], 'toolUse');
    if (!opts.noResult) l.result('a', 'read_file', 'x', { details, isError: !!opts.isError });
    return lineOf(build(l.rows, opts.session || { status: 'idle' }).turns[0], 'a');
  };
  const used = mk({ skill: '주간 지표' });
  assert.equal(used.title, '주간 지표 스킬 사용');
  assert.equal(used.skill, '주간 지표');
  assert.equal(used.kind, 'read');
  assert.equal(used.expand, 'none');
  assert.equal(mk({}).title, 'SKILL.md 읽음', 'a read without the mark is a plain read');
  assert.equal(mk({ skill: '' }).title, 'SKILL.md 읽음');
  assert.equal(mk({ skill: 5 }).title, 'SKILL.md 읽음');
  assert.equal(mk({ skill: '주간 지표' }, { isError: true }).title, '읽기 실패');
  // While it runs there is no result yet: the folder of SKILL.md names the skill; stopped without a result it is a plain read.
  const running = mk(null, { noResult: true, session: RUNNING });
  assert.equal(running.title, 'weekly 스킬 읽는 중');
  assert.equal(running.skill, '');
  assert.equal(mk(null, { noResult: true }).title, 'SKILL.md 읽기');
});

test('a folded group counts skills: the name for one, "스킬 N개 사용" for several', () => {
  const grp = (reads) => {
    const l = log();
    l.start(); l.user('x');
    l.asst(reads.map((r, i) => call(`r${i}`, 'read_file', { path: r.path })), 'toolUse');
    reads.forEach((r, i) => l.result(`r${i}`, 'read_file', 'x', { details: r.skill ? { skill: r.skill } : {} }));
    return stepsItems(build(l.rows).turns[0])[0].lines[0];
  };
  assert.equal(grp([{ path: 'a/SKILL.md', skill: '번역' }, { path: 'x.txt' }]).title, '번역 스킬 사용, 파일 1개 읽음');
  assert.equal(grp([{ path: 'a/SKILL.md', skill: '번역' }, { path: 'b/SKILL.md', skill: '요약' }]).title, '스킬 2개 사용');
  assert.equal(grp([{ path: 'a/SKILL.md', skill: '번역' }, { path: 'b/SKILL.md', skill: '요약' }, { path: 'x.txt' }, { path: 'y.txt' }]).title, '스킬 2개 사용, 파일 2개 읽음');
  assert.equal(grp([{ path: 'x.txt' }, { path: 'y.txt' }]).title, '파일 2개 읽음');
});

test('a webfetch line is titled by the page or its host: "… 가져오는 중", "… 가져옴", "가져오기 실패"', () => {
  const mk = (opts = {}) => {
    const l = log();
    l.start(); l.user('x');
    l.asst([call('a', 'webfetch', { url: opts.url === undefined ? 'https://news.example.com/a?b=1' : opts.url })], 'toolUse');
    if (!opts.noResult) l.result('a', 'webfetch', opts.text === undefined ? '# 제목\nSource: https://news.example.com/a' : opts.text, { details: opts.details || {}, isError: !!opts.isError });
    return lineOf(build(l.rows, opts.session || { status: 'idle' }).turns[0], 'a');
  };
  const done = mk({ details: { title: '오늘의 소식', finalUrl: 'https://www.example.com/x' } });
  assert.equal(done.kind, 'fetch');
  assert.equal(done.title, '오늘의 소식 가져옴');
  assert.equal(done.expand, 'manual');
  assert.equal(done.panel.type, 'output');
  assert.equal(done.panel.state, 'done');
  assert.ok(done.panel.text.includes('Source: https://news.example.com/a'));
  // Without a title the host of the final address names the page; without details, the host that was asked for.
  assert.equal(mk({ details: { title: null, finalUrl: 'https://www.example.com/x' } }).title, 'www.example.com 가져옴');
  assert.equal(mk({ details: { title: '  ' } }).title, 'news.example.com 가져옴');
  assert.equal(mk({ url: 'not an address' }).title, '웹 페이지 가져옴');
  // A long title is cut.
  const long = mk({ details: { title: '가'.repeat(200) } }).title;
  assert.equal(long, '가'.repeat(80) + '… 가져옴');
  // Running, stopped without a result, failed.
  assert.equal(mk({ noResult: true, session: RUNNING }).title, 'news.example.com 가져오는 중');
  assert.equal(mk({ noResult: true }).title, 'news.example.com 가져오기');
  const failed = mk({ isError: true, text: 'The server could not be reached.', details: { title: '오늘의 소식' } });
  assert.equal(failed.title, '가져오기 실패');
  assert.equal(failed.panel.state, 'error');
  assert.equal(failed.panel.text, 'The server could not be reached.');
  // A page that gave no text says so.
  assert.equal(mk({ text: '  ' }).panel.text, '가져온 내용이 없습니다');
});

test('a folded group counts fetched pages: the title for one, "웹 페이지 N개 가져옴" for several', () => {
  const grp = (pages, extra = []) => {
    const l = log();
    l.start(); l.user('x');
    l.asst([...pages.map((p, i) => call(`f${i}`, 'webfetch', { url: p.url })), ...extra.map((path, i) => call(`r${i}`, 'read_file', { path }))], 'toolUse');
    pages.forEach((p, i) => l.result(`f${i}`, 'webfetch', 'x', { details: { title: p.title || null, finalUrl: p.url }, isError: !!p.isError }));
    extra.forEach((path, i) => l.result(`r${i}`, 'read_file', 'x', { details: {} }));
    return stepsItems(build(l.rows).turns[0])[0].lines[0];
  };
  assert.equal(grp([{ url: 'https://a.example/1', title: '첫째' }, { url: 'https://b.example/2' }]).title, '웹 페이지 2개 가져옴');
  assert.equal(grp([{ url: 'https://a.example/1', title: '첫째' }], ['x.txt']).title, '첫째 가져옴, 파일 1개 읽음');
  // A failed fetch is not counted.
  assert.equal(grp([{ url: 'https://a.example/1', title: '첫째' }, { url: 'https://b.example/2', isError: true }]).title, '첫째 가져옴');
});

test('a history_search line is titled "방문 기록 검색 중", "방문 기록 검색함", "방문 기록 검색 실패" and has the ordinary output panel', () => {
  const mk = (opts = {}) => {
    const l = log();
    l.start(); l.user('x');
    l.asst([call('a', 'history_search', { queries: ['나루'] })], 'toolUse');
    if (!opts.noResult) l.result('a', 'history_search', opts.text === undefined ? '- 나루 문서 — https://example.com/a (last visit 2026-11-13 15:04, 2 visits)' : opts.text, { details: opts.details || {}, isError: !!opts.isError });
    return lineOf(build(l.rows, opts.session || { status: 'idle' }).turns[0], 'a');
  };
  const done = mk();
  assert.equal(done.kind, 'tool');
  assert.equal(done.title, '방문 기록 검색함');
  assert.equal(done.expand, 'default');
  assert.equal(done.panel.type, 'output');
  assert.equal(done.panel.state, 'done');
  assert.ok(done.panel.text.includes('나루 문서'));
  assert.equal(mk({ text: 'No matching history.' }).title, '방문 기록 검색함');
  assert.equal(mk({ noResult: true, session: RUNNING }).title, '방문 기록 검색 중');
  assert.equal(mk({ noResult: true }).title, '방문 기록 검색');
  const failed = mk({ isError: true, text: 'The browsing history could not be read (no answer from the browser).' });
  assert.equal(failed.title, '방문 기록 검색 실패');
  assert.equal(failed.panel.state, 'error');
  assert.equal(failed.error, true);
  // Another tool keeps its own name.
  const l = log();
  l.start(); l.user('x');
  l.asst([call('b', 'other_tool', {})], 'toolUse');
  l.result('b', 'other_tool', 'now', { details: {} });
  assert.equal(lineOf(build(l.rows).turns[0], 'b').title, 'other_tool');
});

test('a folded group counts a history search as a tool', () => {
  const l = log();
  l.start(); l.user('x');
  l.asst([call('h', 'history_search', { queries: ['a'] }), call('r', 'read_file', { path: 'x.txt' })], 'toolUse');
  l.result('h', 'history_search', 'No matching history.', { details: {} });
  l.result('r', 'read_file', 'x', { details: {} });
  const group = stepsItems(build(l.rows).turns[0])[0].lines[0];
  assert.equal(group.type, 'group');
  assert.equal(group.title, '파일 1개 읽음, 도구 1개 사용');
  assert.equal(group.calls.map((c) => c.title).join('|'), '방문 기록 검색함|x.txt 읽음');
});

// ---- R5B: the files a turn made and the sources of the conversation (docs/CEF_R5B_OUTPUTS.md 2 and 3) ----

const written = (l, id, name, files, extra = {}) => l.result(id, name, 'ok', { details: { filesChanged: files }, ...extra });

test('files of a turn: from successful file writes, edits and REPL artifacts, each path once, made wins over changed', () => {
  const l = log();
  l.start(); l.user('만들어');
  l.asst([call('a', 'write_file', { file_path: 'artifacts/a.md' }), call('b', 'edit_file', { file_path: 'artifacts/b.md' }), call('c', 'edit_file', { file_path: 'artifacts/a.md' })], 'toolUse');
  written(l, 'a', 'write_file', ['artifacts/a.md']);
  written(l, 'b', 'edit_file', ['artifacts/b.md']);
  written(l, 'c', 'edit_file', ['artifacts/a.md']);
  l.asst([call('d', 'write_file', { file_path: 'artifacts/fail.md' }), call('e', 'write_file', { file_path: 'artifacts/none.md' }), call('f', 'read_file', { path: 'artifacts/r.md' })], 'toolUse');
  written(l, 'd', 'write_file', ['artifacts/fail.md'], { isError: true });
  l.add('toolResult', { toolCallId: 'e', toolName: 'write_file', content: [{ type: 'text', text: 'ok' }], details: {}, isError: false }); // outside the session folder: no filesChanged
  written(l, 'f', 'read_file', ['artifacts/r.md']);
  l.asst([call('g', 'repl', {})], 'toolUse');
  written(l, 'g', 'repl', ['artifacts/screenshot.png', 'artifacts/a.md']);
  l.asst([text('끝')]); l.ev('end');
  assert.deepEqual(build(l.rows).turns[0].files, [{ path: 'artifacts/a.md', created: true }, { path: 'artifacts/b.md', created: false }, { path: 'artifacts/screenshot.png', created: false, changeUnknown: true }]);
});

test('files of a turn: disk changes use the finished answer identity and complement older tool reports', () => {
  const l = log();
  l.start(); l.user('하나');
  l.asst([call('a', 'write_file', {}), call('b', 'repl', {})], 'toolUse');
  written(l, 'a', 'write_file', ['artifacts/existing-report.md']);
  written(l, 'b', 'repl', ['artifacts/new-screenshot.png', 'artifacts/sub/download.pdf']);
  const answer = l.asst([text('첫 답')]);
  l.add('turn-artifacts', { answerRowId: answer.id, answerAt: answer.timestamp, files: [
    { path: 'artifacts/new-screenshot.png', created: true },
    { path: 'artifacts/existing-report.md', created: false },
    { path: 'artifacts/changed.md', created: false },
    { path: 'artifacts/new-file.md', created: true },
    { path: 'artifacts/new-file.md', created: true },
    { path: 'tmp/outside.md', created: true },
    { path: 'artifacts/sub/nested.md', created: true },
  ] });
  l.user('둘'); // a queued follow-up stays in the same runtime run
  const second = l.asst([text('둘째 답')], 'stop', { timestamp: answer.timestamp });
  l.add('turn-artifacts', { answerRowId: answer.id, answerAt: second.timestamp, files: [{ path: 'artifacts/first-only.md', created: true }] });
  l.ev('end');
  assert.deepEqual(build(l.rows).turns.map((t) => t.files), [[
    { path: 'artifacts/existing-report.md', created: true },
    { path: 'artifacts/new-screenshot.png', created: true, observed: true },
    { path: 'artifacts/sub/download.pdf', created: false, changeUnknown: true },
    { path: 'artifacts/changed.md', created: false, observed: true },
    { path: 'artifacts/new-file.md', created: true, observed: true },
  ], []]);
});

test('files of a turn: none while the turn runs, none for a call without a result, bad entries ignored, per turn', () => {
  const l = log();
  l.start(); l.user('하나');
  l.asst([call('a', 'write_file', {})], 'toolUse');
  written(l, 'a', 'write_file', ['artifacts/a.md', '', 7, null]);
  l.asst([text('끝')]); l.ev('end');
  l.start('t2'); l.user('둘');
  l.asst([call('b', 'write_file', {})], 'toolUse'); // no result yet
  const rows = l.rows.slice();
  assert.deepEqual(build(rows, { status: 'idle' }).turns.map((t) => t.files), [[{ path: 'artifacts/a.md', created: true }], []]);
  written(l, 'b', 'write_file', ['artifacts/b.md']);
  const running = build(l.rows, { status: 'running', live: null });
  assert.deepEqual(running.turns.map((t) => t.files), [[{ path: 'artifacts/a.md', created: true }], []]);
  l.asst([text('끝')]); l.ev('end', 't2');
  assert.deepEqual(build(l.rows).turns.map((t) => t.files.map((f) => f.path)), [['artifacts/a.md'], ['artifacts/b.md']]);
});

test('sources: every tool result of the conversation, http and https only, safe ids, the first one wins', () => {
  const l = log();
  l.start(); l.user('읽어');
  l.asst([call('a', 'webfetch', {}), call('b', 'webfetch', {}), call('c', 'read_file', {})], 'toolUse');
  l.add('toolResult', { toolCallId: 'a', toolName: 'webfetch', content: [{ type: 'text', text: 'x' }], details: { sources: [{ id: 's1', url: 'https://example.com/a', title: ' 제목 ' }, { id: 'bad id', url: 'https://example.com/b', title: '' }, { id: 's2', url: 'javascript:alert(1)', title: 'x' }, { id: 's3', url: 'ftp://example.com/x', title: 'x' }, { id: 's4', url: 'http://example.com/ok', title: '' }, 'no', null] }, isError: false });
  l.add('toolResult', { toolCallId: 'b', toolName: 'webfetch', content: [{ type: 'text', text: 'x' }], details: { sources: [{ id: 's1', url: 'https://other.example/', title: '다른' }, { id: 'a_b-9', url: 'https://example.org/x y', title: '' }, { id: 's5', url: 'https://example.org/z', title: '' }] }, isError: false });
  l.result('c', 'read_file', 'x');
  l.asst([text('끝')]); l.ev('end');
  assert.deepEqual(build(l.rows).sources, [
    { id: 's1', url: 'https://example.com/a', title: '제목' },
    { id: 's4', url: 'http://example.com/ok', title: '' },
    { id: 's5', url: 'https://example.org/z', title: '' },
  ]);
  assert.deepEqual(build([]).sources, []);
});

test('messages that waited and are sent together show in the order they were sent: a steered one that leads the run is a message', () => {
  const l = log();
  l.start('t1'); l.user('첫 요청'); l.asst([{ type: 'text', text: '끊긴 답' }], 'aborted'); l.ev('end', 't1');
  // The stop left one steered and two queued messages; "이어서" sends them in one run, the steered one first.
  l.start('t2');
  l.user('끼워 넣었던 글', { metadata: { steer: true, steeringMessageId: 's1' } });
  l.user('대기 첫째');
  l.user('대기 둘째');
  l.asst([{ type: 'text', text: '답' }]);
  l.ev('end', 't2');
  const model = build(l.rows);
  const shown = model.turns.filter((turn) => turn.user).map((turn) => turn.user.text);
  assert.deepEqual(shown, ['첫 요청', '끼워 넣었던 글', '대기 첫째', '대기 둘째']);
  assert.ok(model.turns.every((turn) => (turn.steers || []).length === 0), 'no message is drawn as a steer of another');
  // A steered message inside a running turn stays a steer of that turn.
  const m = log();
  m.start('t1'); const first = m.user('요청'); m.asst([{ type: 'text', text: '중간' }], 'toolUse');
  m.steer('s9', '방향 바꿔', { timestamp: first.timestamp, contentIndex: 0 });
  m.user('방향 바꿔', { metadata: { steer: true, steeringMessageId: 's9' } });
  m.asst([{ type: 'text', text: '바꾼 답' }]); m.ev('end', 't1');
  const inside = build(m.rows);
  assert.equal(inside.turns.filter((turn) => turn.user).length, 1);
});

// ---- R9-5: a run that went on after a restart of the app (docs/CEF_R9_SESSIONS.md 5) ----------------------------

test('a turn that was taken up after a restart of the app says how often; other turns say nothing', () => {
  const r = log();
  r.add('turn-lifecycle', { event: 'start', turnId: 't1', runId: 'r1' }, 1000);
  r.add('user', { content: [{ type: 'text', text: 'x' }] }, 1001);
  r.add('turn-lifecycle', { event: 'restarted', turnId: 't1', runId: 'r2' }, 5000);
  r.add('assistant', { content: [{ type: 'text', text: '답' }], stopReason: 'stop' }, 6000);
  r.add('turn-lifecycle', { event: 'end', turnId: 't1', runId: 'r2', status: 'idle' }, 6100);
  r.add('turn-lifecycle', { event: 'start', turnId: 't2', runId: 'r3' }, 7000);
  r.add('user', { content: [{ type: 'text', text: 'y' }] }, 7001);
  let turns = build(r.rows, { status: 'idle' }, 9000).turns;
  assert.equal(turns.length, 2);
  assert.equal(turns[0].restarts, 1);
  assert.equal(turns[0].answer.text, '답');
  assert.equal('restarts' in turns[1], false);
  // twice in one turn
  r.add('turn-lifecycle', { event: 'restarted', turnId: 't2', runId: 'r4' }, 8000);
  r.add('turn-lifecycle', { event: 'restarted', turnId: 't2', runId: 'r5' }, 8500);
  turns = build(r.rows, { status: 'running' }, 9000).turns;
  assert.equal(turns[1].restarts, 2);
});

// ---- R10-4a: the result of a routine that came to its home conversation (docs/CEF_R10_ROUTINES.md 6.2) ----------

test('a turn started by the result of a routine carries the routine, not a message of the user', () => {
  const notice = { kind: 'routine_notification', routine_notification: { routine_id: 'r1', name: '아침 뉴스', run_conversation_id: 'c7' } };
  const r = log();
  r.add('turn-lifecycle', { event: 'start', turnId: 't1', runId: 'r1' }, 1000);
  r.add('user', { content: [{ type: 'text', text: '안녕' }] }, 1001);
  r.add('assistant', { content: [{ type: 'text', text: '네' }], stopReason: 'stop' }, 1500);
  r.add('turn-lifecycle', { event: 'end', turnId: 't1', runId: 'r1', status: 'idle' }, 1600);
  // the notification after the start of its turn
  r.add('turn-lifecycle', { event: 'start', turnId: 't2', runId: 'r2' }, 2000);
  r.add('system-message', notice, 2001);
  r.add('assistant', { content: [{ type: 'text', text: '오늘 뉴스는 이렇습니다.' }], stopReason: 'stop' }, 2500);
  r.add('turn-lifecycle', { event: 'end', turnId: 't2', runId: 'r2', status: 'idle' }, 2600);
  // and before it
  r.add('system-message', { ...notice, routine_notification: { ...notice.routine_notification, run_conversation_id: 'c8' } }, 3000);
  r.add('turn-lifecycle', { event: 'start', turnId: 't3', runId: 'r3' }, 3001);
  r.add('assistant', { content: [{ type: 'text', text: '새 소식은 없습니다.' }], stopReason: 'stop' }, 3500);
  r.add('turn-lifecycle', { event: 'end', turnId: 't3', runId: 'r3', status: 'idle' }, 3600);
  const turns = build(r.rows, { status: 'idle' }, 9000).turns;
  assert.equal(turns.length, 3);
  assert.equal('routineResult' in turns[0], false);
  assert.equal(turns[1].user, null);
  assert.deepEqual([turns[1].routineResult.routineId, turns[1].routineResult.name, turns[1].routineResult.runConversationId], ['r1', '아침 뉴스', 'c7']);
  assert.equal(turns[1].answer.text, '오늘 뉴스는 이렇습니다.');
  assert.equal(turns[2].routineResult.runConversationId, 'c8');
  assert.equal(turns[2].answer.text, '새 소식은 없습니다.');
  // a system message of another kind, or a broken one, starts nothing
  const other = log();
  other.add('system-message', { kind: 'something-else' }, 1000);
  other.add('system-message', { kind: 'routine_notification' }, 1001);
  assert.equal(build(other.rows, { status: 'idle' }, 9000).turns.length, 0);
});

// ---- the lines of Naru's own new tools say what happened in words -----------------------------------------------

test('routine_update, notification and notify_parent have titles of their own; another tool shows its name', () => {
  const titleOf = (name, isError, done = true) => {
    const r = log();
    r.add('turn-lifecycle', { event: 'start', turnId: 't1', runId: 'r1' }, 1000);
    r.add('user', { content: [{ type: 'text', text: 'x' }] }, 1001);
    r.add('assistant', { content: [{ type: 'toolCall', id: 'call1', name, arguments: {} }], stopReason: 'toolUse' }, 1100);
    if (done) r.add('toolResult', { toolCallId: 'call1', toolName: name, isError, content: [{ type: 'text', text: 'ok' }] }, 1200);
    const turn = build(r.rows, { status: done ? 'idle' : 'running' }, 2000).turns[0];
    const lines = turn.body.flatMap((entry) => entry.lines || []).flatMap((line) => (line.type === 'group' ? line.lines : [line]));
    return lines.map((line) => line.title).join('|');
  };
  assert.equal(titleOf('routine_update', false), '루틴 바꿈');
  assert.equal(titleOf('routine_update', true), '루틴을 바꾸지 못함');
  assert.equal(titleOf('notification', false), '알림 요청함');
  assert.equal(titleOf('notify_parent', false), '집 대화에 알림');
  assert.equal(titleOf('some_other_tool', false), 'some_other_tool');
});
