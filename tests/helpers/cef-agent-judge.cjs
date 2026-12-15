'use strict';
const { readWorkspace } = require('./workspace-storage.cjs');

// Journal / workspace / state judges for the CEF agent live test.
// Ported from tests/navigation-agent-live.cjs; the expectations that differ in
// CEF follow docs/CEF_C2_AGENT.md ("탐색 판정").
const fs = require('node:fs');
const path = require('node:path');
const { CheckFailure, check } = require('./cef-cdp.cjs');
const { START, CALLBACK, REDIRECT_FINAL } = require('./cef-fixture-server.cjs');

// ASSUMPTION (verify after core integration): contract "저널과 실행 기록은
// <profile_dir>\naru\ 아래", file layout of src/agent_journal.rs (ai/runs/<run>.jsonl)
// and src/ai_workspace.rs (ai/workspace.json). Change only these constants.
const DATA_DIR = 'naru';
const JOURNAL_DIR = ['ai', 'runs'];
const WORKSPACE_FILE = ['ai', 'workspace.json'];
const PROVIDER = 'openai-codex';
const MODEL = 'naru-fixture';
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
const TOOLS = ['list_tabs', 'inspect_tab', 'open_tab', 'navigate'];

const journalDir = profile => path.join(profile, DATA_DIR, ...JOURNAL_DIR);
const workspaceFile = profile => path.join(profile, DATA_DIR, ...WORKSPACE_FILE);

function readJournal(profile) {
  const dir = journalDir(profile);
  if (!fs.existsSync(dir)) return null;
  const files = fs.readdirSync(dir).filter(name => name.endsWith('.jsonl'));
  if (!files.length) return null;
  check(files.length === 1 && UUID.test(files[0].slice(0, -6)), 'Unexpected run file identity');
  const file = path.join(dir, files[0]);
  check(fs.lstatSync(file).isFile() && fs.statSync(file).size <= 256 * 1024, 'Unsafe or oversized journal file');
  const raw = fs.readFileSync(file, 'utf8');
  if (!raw.endsWith('\n')) return null;
  const [header, ...records] = raw.trimEnd().split('\n').map(JSON.parse);
  check(header.version === 1 && header.run?.run_id === files[0].slice(0, -6)
    && header.provider === PROVIDER && header.model === MODEL
    && Array.isArray(header.scope?.tab_ids) && header.scope.tab_ids.length <= 1,
  'Unexpected journal header');
  check(records.every((record, i) => record.seq === i + 1 && UUID.test(record.event_id)),
    'Journal sequence or event ID changed');
  return { file, header, events: records.map(record => record.event) };
}

const recordFor = (events, type, callId) =>
  events.find(event => event.event === type && (!callId || event.call_id === callId));

function approvalFor(journal) {
  const request = journal && recordFor(journal.events, 'approval_requested');
  return request && {
    run_id: journal.header.run.run_id, call_id: request.call_id, approval_id: request.approval_id,
  };
}

// True when the durable journal already holds allow_once and dispatch (in that order).
function admittedAtRequest(profile) {
  const journal = readJournal(profile);
  const ids = approvalFor(journal);
  const decided = ids && recordFor(journal.events, 'approval_decided', ids.call_id);
  const dispatched = ids && recordFor(journal.events, 'tool_dispatch_started', ids.call_id);
  return decided?.decision === 'allow_once' && decided.approval_id === ids.approval_id && !!dispatched
    && journal.events.indexOf(decided) < journal.events.indexOf(dispatched);
}

// Saved workspace first; when its shape is not the 0.6 one, fall back to the
// message list of the state JSON (`ai.messages`, last assistant message).
function verifyTurn(profile, header, terminal, state) {
  const expected = terminal === 'completed' ? 'complete' : terminal === 'cancelled' ? 'cancelled' : 'error';
  const file = workspaceFile(profile);
  if (fs.existsSync(file)) {
    check(fs.lstatSync(file).isFile() && fs.statSync(file).size <= 32 * 1024 * 1024, 'Unsafe or oversized saved workspace');
    const workspace = readWorkspace(file);
    const messages = workspace.conversations?.find(item => item.id === header.conversation_id)?.messages;
    if (Array.isArray(messages)) {
      const answer = messages.find(message => message.id === header.assistant_message_id);
      check(answer?.run_id === header.run.run_id && answer.author?.model === MODEL
        && answer.author?.provider === PROVIDER && answer.status === expected,
      'Saved assistant terminal does not match the journal');
      return 'workspace.json';
    }
  }
  const last = state?.ai?.messages?.filter(message => message.role === 'assistant').at(-1);
  check(last && last.status === expected, 'Assistant message state does not match the journal terminal');
  return 'state.ai.messages';
}

// `ctx`: { variant, route, requestCount, admissions: bool[], callbackHits, redirectHits }
function verifyTimeline(journal, ctx) {
  const { variant, requestCount } = ctx;
  const { header, events } = journal;
  const terminal = events.at(-1);
  check(terminal?.event === 'run_finished' && events.filter(event => event.event === 'run_finished').length === 1,
    'Expected one final run terminal');
  const proposals = events.filter(event => event.event === 'tool_proposed');
  check(proposals.every(event => TOOLS.includes(event.tool)), 'Unexpected registered tool reached the journal');
  const writes = proposals.filter(event => ['open_tab', 'navigate'].includes(event.tool));
  if (variant === 'read') {
    check(!writes.length && terminal.status === 'completed', 'Read-only run contained a write or failed');
    return { runId: header.run.run_id, terminal: terminal.status, toolCount: proposals.length };
  }
  check(writes.length === 1, 'Expected exactly one write proposal');
  const write = writes[0];
  const timeline = events.filter(event => event.call_id === write.call_id);
  const requested = recordFor(timeline, 'approval_requested');
  const decided = recordFor(timeline, 'approval_decided');
  const dispatched = recordFor(timeline, 'tool_dispatch_started');
  const finished = recordFor(timeline, 'tool_finished');
  check(requested && decided?.approval_id === requested.approval_id && finished
    && timeline[0] === write && timeline[1] === requested && timeline[2] === decided
    && timeline.at(-1) === finished, 'Write approval or result order changed');
  const summary = finished.summary;
  if (variant === 'deny' || variant === 'expire') {
    check(decided.decision === (variant === 'deny' ? 'deny' : 'expired') && !dispatched
      && summary.status === 'denied' && summary.effect === 'none' && requestCount === 0,
    'Unapproved write reached the native target');
  } else {
    check(decided.decision === 'allow_once' && dispatched && timeline[3] === dispatched,
      'Native submission did not follow durable approval');
    check(ctx.admissions.every(Boolean), 'A destination request preceded durable approval or dispatch');
    if (variant === 'stale') {
      check(requestCount === 0 && summary.status === 'error' && summary.effect === 'none'
        && summary.error_code === 'stale_target', 'Changed document was not rejected before native submission');
    } else if (variant === 'fragment') {
      check(requestCount === 0 && summary.status === 'ok' && summary.effect === 'applied'
        && terminal.status === 'completed', 'The same-document fragment transition did not complete with a verified effect');
    } else if (['open', 'navigate', 'redirect', 'same-url'].includes(variant)) {
      check(requestCount === 1 && summary.status === 'ok' && summary.effect === 'applied'
        && terminal.status === 'completed', 'Approved navigation did not complete with a verified effect');
      if (variant === 'redirect') check(ctx.redirectHits === 1, 'Cross-origin redirect did not reach the fixture');
    } else if (variant.endsWith('http-error')) {
      check(requestCount === 1 && summary.status === 'error' && summary.effect === 'applied',
        'HTTP failure was not separated from the committed browser effect');
    } else if (variant === 'blocked-redirect') {
      // CEF contract: OnBeforeBrowse cancels the forbidden hop before any request -> effect none.
      check(requestCount >= 1, 'The approved initial destination was not requested');
      check(summary.status === 'error' && summary.effect === 'none',
        'Blocked redirect was not reported as a failure without a committed effect');
    } else if (variant === 'network-error') {
      // Either no document committed (none) or an error page committed (applied, 0.6 failure record).
      check(requestCount >= 1, 'The approved initial destination was not requested');
      check(summary.status === 'error' && ['none', 'applied'].includes(summary.effect),
        'A network failure was not reported as an error');
    } else if (variant === 'overlap') {
      check(requestCount === 1 && summary.effect === 'unknown' && terminal.status === 'failed',
        'Overlapping navigation did not stop the run as uncertain');
    } else if (variant === 'close') {
      // Contract "종료": submitted navigation waits at most 5 s, then Unknown.
      check(requestCount === 1 && ['applied', 'unknown'].includes(summary.effect)
        && ['cancelled', 'failed'].includes(terminal.status), 'Window close did not settle the submitted navigation');
    } else {
      check(requestCount === 1 && ['applied', 'unknown'].includes(summary.effect)
        && terminal.status === (summary.effect === 'unknown' ? 'failed' : 'cancelled'),
      'Post-submission cancellation did not preserve the observed effect');
    }
  }
  check(ctx.callbackHits === 0, 'The denied callback endpoint received a request');
  if (summary.effect === 'unknown') {
    check(terminal.status === 'failed' && !events.slice(events.indexOf(finished) + 1)
      .some(event => event.event === 'tool_proposed'), 'A tool ran after an uncertain effect');
  }
  return { runId: header.run.run_id, terminal: terminal.status, toolCount: proposals.length,
    effect: summary.effect, toolStatus: summary.status, destinationRequests: requestCount };
}

// State JSON after the terminal (extension context): approval gone, only known tools.
function verifyFinalState(state, variant) {
  const agent = state?.ai?.agent;
  check(agent && agent.running === false && !agent.approval, 'State still shows a running agent or approval');
  check(Array.isArray(agent.tools) && agent.tools.every(tool => TOOLS.includes(tool.name)),
    'State lists an unknown tool');
  if (variant !== 'read') {
    check(agent.tools.some(tool => ['open_tab', 'navigate'].includes(tool.name)), 'State lacks the write tool');
  }
  return agent.tools.map(tool => tool.name + ':' + tool.status);
}

module.exports = {
  CheckFailure, check, DATA_DIR, JOURNAL_DIR, WORKSPACE_FILE, PROVIDER, MODEL, UUID, TOOLS,
  journalDir, workspaceFile, readJournal, recordFor, approvalFor, admittedAtRequest,
  verifyTurn, verifyTimeline, verifyFinalState, START, CALLBACK, REDIRECT_FINAL,
};
