'use strict';
// The new agent runtime is the default (docs/CEF_CUTOVER.md, T7). This test drives the old structure,
// so the app it starts is told to use it.
if (require.main === module) process.env.NARU_AGENT_LEGACY = '1'; // not when another test loads this file for its helpers

// Account-free page action checks for the CEF host (C4 task E,
// docs/CEF_C4_ACTIONS.md "계정 없는 시험"). The fixture provider
// (NARU_TEST_AGENT_FIXTURE, debug builds only) runs list_tabs -> inspect_tab ->
// one click / fill / scroll on a loopback page; this runner approves or denies
// it with real clicks in the conversation page and judges the run by the page
// effects the test server saw, the journal and the state JSON.
//
//   node tests/cef-page-actions-live.cjs [--only a,b] [--keep] [--list]
//   node tests/cef-page-actions-live.cjs --self-test     (no browser)
//
// Needs the debug bundle target\cef\bundle\naru-cef\naru-cef.exe. Talks only to
// its own debug port and closes its own browser with Browser.close.
const fs = require('node:fs');
const path = require('node:path');
const net = require('node:net');
const http = require('node:http');
const { once } = require('node:events');
const { spawn } = require('node:child_process');
const H = require('./helpers/cef-cdp.cjs');
const J = require('./helpers/cef-agent-judge.cjs');

const { CheckFailure, check, until, delay } = H;
const API = 'https://naru-api.localhost';
const EXTENSION_ID = 'gpeoaafiehpfjmacmkloaghjnndnfjok';
const CONVERSATION = 'chrome-extension://' + EXTENSION_ID + '/conversation.html';
const SELECT = {
  mode: '[data-role="agent-mode"]', prompt: '[data-role="prompt"]', send: '[data-role="send"]',
  allow: '[data-role="approval-allow"]', deny: '[data-role="approval-deny"]', card: '[data-role="approval"]',
  allowRun: '[data-role="approval-allow-run"]', allowSite: '[data-role="approval-allow-site"]', siteConfirm: '[data-role="approval-site-confirm"]',
};
const PROMPT = '나루 페이지 조작 검증';
const CALLBACK = '/auth/callback';
const NEXT = '/fixture/act/next';
const FILL_TEXT = 'naru 입력 시험';
const ACT_TOOLS = ['list_tabs', 'inspect_tab', 'open_tab', 'navigate', 'click', 'fill', 'scroll'];

// scenario -> page (served under /fixture/act/), tool, approval decision, expected result
const CASES = {
  click_button: { page: 'click-button', tool: 'click', decide: 'allow', status: 'ok', effect: 'applied' },
  click_link: { page: 'click-link', tool: 'click', decide: 'allow', status: 'ok', effect: 'applied' },
  click_blocked: { page: 'click-blocked', tool: 'click', decide: 'allow', status: 'error', effect: 'applied', code: 'engine_error' },
  click_popup_blocked: { page: 'click-popup-blocked', tool: 'click', decide: 'allow', status: 'error', effect: 'applied', code: 'engine_error' },
  click_obscured: { page: 'click-obscured', tool: 'click', decide: 'allow', status: 'error', effect: 'none', code: 'stale_target' },
  click_stale: { page: 'click-stale', tool: 'click', decide: 'change-then-allow', status: 'error', effect: 'none', code: 'stale_target' },
  fill: { page: 'fill', tool: 'fill', decide: 'allow', status: 'ok', effect: 'applied' },
  fill_clear: { page: 'fill-clear', tool: 'fill', decide: 'allow', status: 'ok', effect: 'applied' },
  fill_sensitive: { page: 'fill-sensitive', tool: 'fill', decide: 'none', status: 'error', effect: 'none', code: 'sensitive_field' },
  scroll: { page: 'scroll', tool: 'scroll', decide: 'allow', status: 'ok', effect: 'applied' },
  deny_click: { page: 'deny-click', tool: 'click', decide: 'deny', status: 'denied', effect: 'none', code: 'user_denied' },
  // C5 site permissions (docs/CEF_C5_SITE_PERMISSIONS.md). ixture reuses a provider scenario.
  allow_run: { fixture: 'click_twice', page: 'click-twice', tool: 'click', decide: 'allow', remember: 'run', status: 'ok', effect: 'applied',
    decisions: ['allow_run', 'allow_run'], clicks: 2 },
  allow_site: { fixture: 'click_button', page: 'click-button', tool: 'click', decide: 'allow', remember: 'site', status: 'ok', effect: 'applied',
    runs: 2, decisions: ['allow_site', 'allow_rule'], clicks: 2 },
  rule_deny: { fixture: 'deny_click', page: 'deny-click', tool: 'click', decide: 'none', rule: { tool: 'click', level: 'deny' },
    status: 'denied', effect: 'none', code: 'user_denied', decisions: ['deny_rule'], clicks: 0 },
  rule_allow_sensitive: { fixture: 'fill_sensitive', page: 'fill-sensitive', tool: 'fill', decide: 'none', rule: { tool: 'fill', level: 'allow' },
    status: 'error', effect: 'none', code: 'sensitive_field' },
};

// ---- loopback pages ------------------------------------------------------------------

const LOG = "function log(e){fetch('/act-log?e='+encodeURIComponent(e),{cache:'no-store'})}";
const PAGES = {
  'click-button': '<h1>버튼</h1><button onclick="log(\'click\')">기록</button>',
  'deny-click': '<h1>거절</h1><button onclick="log(\'click\')">기록</button>',
  'click-twice': '<h1>두 번</h1><button onclick="log(\'click\')">기록</button>',
  'click-link': '<h1>링크</h1><a href="' + NEXT + '">다음 페이지</a>',
  'click-blocked': '<h1>콜백</h1><a href="' + CALLBACK + '?fixture=act">콜백</a>',
  'click-popup-blocked': '<h1>새 창</h1><a href="' + CALLBACK + '?fixture=popup" target="_blank">새 창 콜백</a>',
  'click-obscured': '<h1>가림</h1><button onclick="log(\'click\')">가려진 버튼</button>'
    + '<div style="position:fixed;inset:0;background:rgba(0,0,0,.08)" onclick="log(\'overlay\')"></div>',
  'click-stale': '<h1>바뀜</h1><button id="stale" onclick="log(\'click\')">바뀌는 버튼</button>',
  fill: '<h1>입력</h1><form onsubmit="log(\'submit\');return false"><input type="search" aria-label="검색어" value="이전 값" oninput="log(\'input:\'+this.value)"></form>',
  'fill-clear': '<h1>지우기</h1><form onsubmit="log(\'submit\');return false"><input type="search" aria-label="검색어" value="지울 값" oninput="log(\'input:\'+this.value)"></form>',
  'fill-sensitive': '<h1>비밀번호</h1><form onsubmit="log(\'submit\');return false"><input type="password" aria-label="비밀번호" oninput="log(\'input\')"></form>',
  scroll: '<h1>긴 페이지</h1><div style="height:6000px">긴 내용</div><script>let t;addEventListener("scroll",()=>{clearTimeout(t);t=setTimeout(()=>log("scroll:"+Math.round(scrollY)),250)})</script>',
  next: '<h1>다음 페이지</h1>',
};

async function loopback() {
  const hits = new Map();
  const events = [];
  const log = [];
  const server = http.createServer((request, response) => {
    if (request.method !== 'GET') return response.writeHead(405).end();
    const url = new URL(request.url, 'http://127.0.0.1');
    if (url.pathname === '/favicon.ico') return response.writeHead(404).end();
    hits.set(url.pathname, (hits.get(url.pathname) || 0) + 1);
    log.push({ at: Date.now(), path: url.pathname + url.search });
    if (url.pathname === '/act-log') {
      events.push(url.searchParams.get('e'));
      return response.writeHead(204, { 'Cache-Control': 'no-store' }).end();
    }
    if (url.pathname === CALLBACK) return response.writeHead(418).end();
    const name = url.pathname.startsWith('/fixture/act/') && url.pathname.slice('/fixture/act/'.length);
    if (!name || !Object.hasOwn(PAGES, name)) return response.writeHead(404).end();
    response.writeHead(200, {
      'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-store', 'X-Content-Type-Options': 'nosniff',
      'Content-Security-Policy': "default-src 'none'; connect-src 'self'; script-src 'unsafe-inline'; style-src 'unsafe-inline'",
    }).end('<!doctype html><meta charset="utf-8"><title>Naru act ' + name + '</title><script>' + LOG + '</script>'
      + '<body style="font:18px sans-serif">' + PAGES[name] + '</body>');
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  return {
    origin: 'http://127.0.0.1:' + server.address().port, events, log,
    hits: name => hits.get(name) || 0,
    close: () => new Promise(resolve => { server.close(resolve); server.closeAllConnections(); }),
  };
}

// ---- browser -------------------------------------------------------------------------

function reservePort() {
  return new Promise((resolve, reject) => {
    const server = net.createServer();
    server.listen(0, '127.0.0.1', () => { const { port } = server.address(); server.close(() => resolve(port)); });
    server.on('error', reject);
  });
}

function startApp(project, profile, port, scenario, origin, startUrl) {
  const app = fs.realpathSync(path.join(project, 'target', 'cef', 'bundle', 'naru-cef', 'naru-cef.exe'));
  const temp = path.join(project, '.tools', 'temp');
  fs.mkdirSync(temp, { recursive: true });
  const env = { ...process.env, TEMP: temp, TMP: temp, NARU_TEST_AGENT_FIXTURE: scenario, NARU_TEST_AGENT_FIXTURE_ORIGIN: origin };
  delete env.NARU_TEST_AGENT_FIXTURE_REDIRECT_ORIGIN;
  const child = H.spawnApp(app, ['--profile=' + profile, '--naru-debug-port=' + port, '--url=' + startUrl],
    { cwd: path.dirname(app), stdio: 'ignore', env });
  const record = { child, port, exited: false };
  child.on('exit', code => { record.exited = true; record.exitCode = code; });
  return record;
}

const stateOf = page => page.evaluate('fetch(' + JSON.stringify(API + '/v1/state?since=0') + ',{cache:"no-store"}).then(r=>r.json())');
const visibility = cdp => cdp.evaluate('document.visibilityState');
const commandOf = (page, command) => page.evaluate('fetch(' + JSON.stringify(API + '/v1/command')
  + ',{method:"POST",headers:{"content-type":"application/json"},body:' + JSON.stringify(JSON.stringify(command)) + '}).then(r=>r.json())');

// ---- judges --------------------------------------------------------------------------

// The single write call of the run and its durable timeline.
function judgeJournal(journal, spec) {
  const { events } = journal;
  const terminal = events.at(-1);
  check(terminal?.event === 'run_finished' && events.filter(e => e.event === 'run_finished').length === 1, 'Expected one run terminal');
  const proposals = events.filter(e => e.event === 'tool_proposed');
  check(proposals.every(e => ACT_TOOLS.includes(e.tool)), 'Unknown tool in the journal');
  const writes = proposals.filter(e => ['click', 'fill', 'scroll', 'open_tab', 'navigate'].includes(e.tool));
  if (spec.decide === 'none' && writes.length === 0) {
    // Refused while the call is validated, before it is proposed: nothing of
    // it reaches the journal. The fixture ends the run normally only when it
    // received the expected error (judged with the final answer).
    check(terminal.status === 'completed', 'Run ended ' + terminal.status);
    return { terminal: terminal.status, summary: { status: spec.status, effect: 'none', error_code: spec.code, journaled: false },
      tools: proposals.map(e => e.tool) };
  }
  check(writes.length === 1 && writes[0].tool === spec.tool, 'Expected exactly one ' + spec.tool + ' proposal');
  const timeline = events.filter(e => e.call_id === writes[0].call_id);
  const requested = J.recordFor(timeline, 'approval_requested');
  const decided = J.recordFor(timeline, 'approval_decided');
  const dispatched = J.recordFor(timeline, 'tool_dispatch_started');
  const finished = J.recordFor(timeline, 'tool_finished');
  check(finished && timeline.at(-1) === finished, 'Write result missing or out of order');
  const summary = finished.summary;
  if (spec.decide === 'none') {
    check(!requested && !decided && !dispatched, 'A refused target still reached approval or dispatch');
  } else if (spec.decide === 'deny') {
    check(requested && decided?.decision === 'deny' && !dispatched, 'Denied action was dispatched');
  } else {
    check(requested && decided?.decision === 'allow_once' && decided.approval_id === requested.approval_id
      && dispatched && timeline.indexOf(decided) < timeline.indexOf(dispatched), 'Dispatch did not follow durable approval');
  }
  check(summary.status === spec.status && summary.effect === spec.effect
    && (!spec.code || summary.error_code === spec.code),
  'Tool result ' + JSON.stringify(summary) + ' is not ' + JSON.stringify({ status: spec.status, effect: spec.effect, code: spec.code }));
  if (spec.tool === 'fill') {
    check(!JSON.stringify(journal).includes(FILL_TEXT), 'The typed text reached the journal');
  }
  return { terminal: terminal.status, summary, tools: proposals.map(e => e.tool) };
}

function judgePage(name, fx, spec) {
  const clicks = fx.events.filter(e => e === 'click').length;
  const inputs = fx.events.filter(e => e.startsWith('input'));
  const effects = { clicks, inputs, submits: fx.events.filter(e => e === 'submit').length,
    overlay: fx.events.filter(e => e === 'overlay').length, scrolls: fx.events.filter(e => e.startsWith('scroll:')),
    next: fx.hits(NEXT), callback: fx.hits(CALLBACK) };
  check(effects.callback === 0, 'The forbidden callback received a request');
  check(effects.submits === 0, 'A fill submitted the form');
  if (spec.clicks !== undefined) {
    check(clicks === spec.clicks, 'Button handler ran ' + clicks + ' times, expected ' + spec.clicks);
    return effects;
  }
  switch (spec.fixture || name) {
    case 'click_button': check(clicks === 1, 'Button handler ran ' + clicks + ' times'); break;
    case 'click_link': check(effects.next === 1, 'Link target requested ' + effects.next + ' times'); break;
    case 'click_obscured': check(clicks === 0 && effects.overlay === 0, 'Covered button or overlay was clicked'); break;
    case 'click_stale': case 'deny_click': check(clicks === 0, 'Unapproved click reached the page'); break;
    case 'fill': check(inputs.length >= 1 && inputs.at(-1) === 'input:' + FILL_TEXT, 'Field value after fill: ' + inputs.at(-1)); break;
    case 'fill_clear': check(inputs.length >= 1 && inputs.at(-1) === 'input:', 'Field value after clear: ' + inputs.at(-1)); break;
    case 'fill_sensitive': check(inputs.length === 0, 'Sensitive field received input'); break;
    case 'scroll': check(effects.scrolls.at(-1) === 'scroll:600', 'Scroll position: ' + effects.scrolls.at(-1)); break;
    default: break;
  }
  return effects;
}

// Every run journal of the profile, oldest first (C5 cases may run twice).
function readJournals(profile) {
  const dir = J.journalDir(profile);
  if (!fs.existsSync(dir)) return [];
  return fs.readdirSync(dir).filter(name => name.endsWith('.jsonl'))
    .map(name => path.join(dir, name))
    .map(file => ({ file, born: fs.statSync(file).birthtimeMs, raw: fs.readFileSync(file, 'utf8') }))
    .filter(item => item.raw.endsWith('\n'))
    .sort((a, b) => a.born - b.born)
    .map(item => {
      const [header, ...records] = item.raw.trimEnd().split('\n').map(JSON.parse);
      check(header.version === 1 && header.provider === J.PROVIDER && header.model === J.MODEL, 'Unexpected journal header');
      return { file: item.file, header, events: records.map(record => record.event) };
    });
}

// C5: the page action calls of all runs, their decisions and results, in order.
function judgeDecisions(journals, spec) {
  const decisions = [];
  for (const journal of journals) {
    const { events } = journal;
    check(events.at(-1)?.event === 'run_finished' && events.at(-1).status === 'completed', 'Run did not complete');
    for (const proposal of events.filter(e => e.event === 'tool_proposed' && ['click', 'fill', 'scroll'].includes(e.tool))) {
      const timeline = events.filter(e => e.call_id === proposal.call_id);
      const requested = J.recordFor(timeline, 'approval_requested');
      const decided = J.recordFor(timeline, 'approval_decided');
      const dispatched = J.recordFor(timeline, 'tool_dispatch_started');
      const finished = J.recordFor(timeline, 'tool_finished');
      check(requested && decided && finished && timeline.indexOf(requested) < timeline.indexOf(decided),
        'Decision record missing or out of order');
      if (decided.decision.startsWith('deny')) {
        check(!dispatched, 'A denied call was dispatched');
      } else {
        check(dispatched && timeline.indexOf(decided) < timeline.indexOf(dispatched), 'Dispatch did not follow the decision');
      }
      const summary = finished.summary;
      check(summary.status === spec.status && summary.effect === spec.effect && (!spec.code || summary.error_code === spec.code),
        'Tool result ' + JSON.stringify(summary));
      decisions.push(decided.decision);
    }
  }
  check(JSON.stringify(decisions) === JSON.stringify(spec.decisions),
    'Decisions ' + JSON.stringify(decisions) + ' are not ' + JSON.stringify(spec.decisions));
  return { decisions, runs: journals.length };
}

// ---- one scenario --------------------------------------------------------------------

async function runCase(project, name, keep) {
  const spec = CASES[name];
  const fixtureName = spec.fixture || name;
  const report = { scenario: name, fixture: fixtureName, status: 'failed', started: new Date().toISOString(), checks: {} };
  const root = path.join(project, '.tools', 'smoke');
  fs.mkdirSync(root, { recursive: true });
  const profile = fs.mkdtempSync(path.join(root, 'c2-' + fixtureName + '-'));
  report.profile = profile;
  let fx, record, page, startPage, stage = 'startup', lastState = null, sawApproval = false, unexpectedCard = false;
  try {
    fx = await loopback();
    const port = await reservePort();
    const startUrl = fx.origin + '/fixture/act/' + spec.page;
    record = startApp(project, profile, port, fixtureName, fx.origin, startUrl);
    await until('Debug endpoint', () => !record.exited && fetch('http://127.0.0.1:' + port + '/json/version',
      { signal: AbortSignal.timeout(1000) }).then(r => r.ok), 30_000);
    stage = 'start page';
    startPage = (await H.attach(port, t => t.url === startUrl, 'Start page target', 30_000)).cdp;
    await until('Start page loaded', () => startPage.evaluate('document.readyState==="complete"'), 20_000);
    await delay(700);
    stage = 'open conversation page';
    await H.openTab(port, CONVERSATION);
    page = (await H.attach(port, t => t.url.startsWith(CONVERSATION), 'Conversation page target')).cdp;
    await until('Conversation page ready', () => page.evaluate('!!document.querySelector(' + JSON.stringify(SELECT.prompt)
      + ') && document.readyState==="complete"'), 20_000);
    report.checks.startPageHiddenBehindConversation = await visibility(startPage) === 'hidden';

    stage = 'provider and act mode';
    await until('Fixture provider and agent engine ready', async () => {
      const ai = (await stateOf(page)).ai;
      return ai.provider === J.PROVIDER && ai.model === J.MODEL && ai.agent?.available === true;
    }, 20_000);
    await until('Mode select enabled', () => page.evaluate('!document.querySelector(' + JSON.stringify(SELECT.mode) + ').disabled'), 10_000);
    await page.evaluate('document.querySelector(' + JSON.stringify(SELECT.mode) + ').focus()');
    await page.key('End', 'End', 35);
    await until('Host acknowledged act mode', async () => {
      const agent = (await stateOf(page)).ai.agent;
      return agent.enabled && agent.mode === 'act';
    }, 10_000);

    if (spec.rule) {
      stage = 'site rule';
      const reply = await commandOf(page, { type: 'ai_site_permission_set', origin: fx.origin, ...spec.rule });
      check(reply.ok === true, 'Rule command refused: ' + JSON.stringify(reply));
      await until('Rule in state', async () => (await stateOf(page)).ai.permissions?.rules?.some(rule =>
        rule.origin === fx.origin && rule.tool === spec.rule.tool && rule.level === spec.rule.level), 10_000);
      report.checks.ruleSet = true;
    }

    const runs = spec.runs || 1;
    let journals = [];
    for (let run = 1; run <= runs; run++) {
      stage = 'submit prompt ' + run;
      if (run > 1) {
        // The approved tab came to the front in the first run; the user returns to the conversation.
        await page.send('Page.bringToFront');
        await delay(500);
      }
      await page.typeInto(SELECT.prompt, PROMPT);
      await page.click(SELECT.send);
      const expectCard = spec.decide !== 'none' && run === 1;

      if (expectCard) {
        stage = 'approval';
        const approval = await until('Approval in state', async () => {
          lastState = await stateOf(page);
          const found = lastState.ai.agent.approval;
          return found && found.tool === spec.tool && found;
        }, 30_000);
        sawApproval = true;
        report.approval = { tool: approval.tool, destination_url: approval.destination_url, action: approval.action,
          origin: approval.origin, remember_options: approval.remember_options };
        check(approval.destination_url === null, 'Page action approval has a destination');
        check(approval.action && typeof approval.action === 'object', 'Approval lacks its action');
        check(approval.origin === fx.origin, 'Approval origin ' + approval.origin + ' is not the page origin');
        if (spec.tool === 'fill') check(approval.action.text === (name === 'fill_clear' ? '' : FILL_TEXT), 'Approval shows other text');
        if (spec.tool === 'scroll') check(approval.action.direction === 'down' && approval.action.pixels === 600, 'Approval shows another scroll');
        await until('Approval card visible', () => page.evaluate('(()=>{const c=document.querySelector(' + JSON.stringify(SELECT.card)
          + ');return !!c&&!c.hidden})()'), 10_000);
        check(fx.events.length === 0 && fx.hits(NEXT) === 0, 'The page changed while waiting for approval');
        report.checks.nothingBeforeApproval = true;
        if (spec.decide === 'change-then-allow') {
          await startPage.evaluate('(()=>{const b=document.getElementById("stale");b.textContent="바뀐 버튼";})()');
          await delay(300);
        }
        if (spec.remember === 'run') {
          await page.click(SELECT.allowRun);
        } else if (spec.remember === 'site') {
          await page.click(SELECT.allowSite);
          await until('Site confirmation shown', () => page.evaluate('(()=>{const b=document.querySelector('
            + JSON.stringify(SELECT.siteConfirm) + ');return !!b&&b.offsetParent!==null})()'), 5_000);
          check(fx.events.length === 0, 'The first click of 항상 허용 acted without confirmation');
          await page.click(SELECT.siteConfirm);
        } else {
          await page.click(spec.decide === 'deny' ? SELECT.deny : SELECT.allow);
        }
      }

      stage = 'terminal ' + run;
      journals = await until('Durable terminal', async () => {
        const state = await stateOf(page).catch(() => null);
        if (state?.ai?.agent?.approval && !expectCard) unexpectedCard = true;
        const all = readJournals(profile);
        return all.length === run && all.every(j => j.events.at(-1)?.event === 'run_finished') && all;
      }, 60_000);
      if (run < runs) {
        await until('Run finished in state', async () => (await stateOf(page)).ai.agent.running === false, 10_000);
      }
    }
    check(!unexpectedCard, 'An approval card appeared where a site rule or run grant should decide');
    report.checks.noUnexpectedCard = true;
    const journal = journals.at(-1);
    report.journal = spec.decisions ? judgeDecisions(journals, spec) : judgeJournal(journal, spec);
    report.checks.journal = true;
    await delay(600); // let page beacons arrive
    report.pageEffects = judgePage(name, fx, spec);
    report.checks.pageEffects = true;
    if (!spec.decisions) check(report.journal.terminal === 'completed', 'Run ended ' + report.journal.terminal);
    if (spec.decide === 'none') {
      check(!sawApproval, 'A refused call reached approval');
      const answer = (await stateOf(page)).ai.messages.filter(m => m.role === 'assistant').at(-1);
      // The fixture's answers for "the expected refusal came back".
      const expected = spec.status === 'denied' ? '페이지 조작은 승인되지 않았습니다.' : '페이지 조작은 완료되지 않았습니다.';
      check(answer?.text === expected, 'Fixture did not receive the expected refusal: ' + answer?.text);
    }
    stage = 'final state';
    lastState = await until('Run finished in state', async () => {
      const state = await stateOf(page);
      return state.ai.agent.running === false && !state.ai.agent.approval && state;
    }, 10_000);
    report.finalTools = lastState.ai.agent.tools.map(tool => tool.name + ':' + tool.status);
    check(Array.isArray(lastState.ai.agent.run_grants) && lastState.ai.agent.run_grants.length === 0, 'Run grants outlived the run');
    if (spec.remember === 'site') {
      check(lastState.ai.permissions.rules.some(rule => rule.origin === fx.origin && rule.tool === 'click' && rule.level === 'allow'),
        'The site rule is not in state');
      const file = path.join(profile, J.DATA_DIR, 'ai', 'site-permissions.json');
      const saved = JSON.parse(fs.readFileSync(file, 'utf8'));
      check(saved.rules.some(rule => rule.origin === fx.origin && rule.tool === 'click' && rule.level === 'allow'), 'The site rule was not saved');
      report.checks.siteRuleSaved = true;
    }
    if (spec.decide === 'allow') {
      // The approved tab is shown before the input (contract: Page.bringToFront).
      report.checks.actionTabBroughtToFront = await visibility(startPage).catch(() => 'gone') === 'visible';
    }
    if (name === 'click_popup_blocked') {
      const targets = await H.listTargets(port);
      check(!targets.some(t => t.url.includes(CALLBACK)), 'A blocked popup exists');
    }
    report.workspaceSource = J.verifyTurn(profile, journal.header, journal.events.at(-1).status, lastState);
    report.status = 'passed';
  } catch (error) {
    report.failure = { stage, message: error instanceof CheckFailure ? error.message : 'Stage failed: ' + (error && error.message) };
    if (page) report.failure.state = await stateOf(page).then(s => ({ agent: s.ai?.agent, error: s.ai?.error,
      lastMessages: (s.ai?.messages || []).slice(-2).map(m => ({ role: m.role, status: m.status, text: String(m.text || '').slice(0, 300) })) }), () => undefined);
    report.failure.serverLog = fx?.log.slice(-12);
    try { report.failure.journal = J.readJournal(profile)?.events; } catch { /* unreadable */ }
  } finally {
    page?.close();
    startPage?.close();
    if (record) {
      try {
        if (!record.exited) await H.browserClose(record.port).catch(() => {});
        await until('Browser exit', () => record.exited, 50_000);
        report.checks.normalExit = record.exitCode === 0;
        check(record.exitCode === 0, 'Browser exited with code ' + record.exitCode);
      } catch {
        report.status = 'failed';
        report.cleanupFailure = 'Normal exit not confirmed';
        if (!record.exited) { try { record.child.kill(); } catch { /* gone */ } report.cleanupFailure += '; own child killed'; }
      }
    }
    await fx?.close();
    const log = path.join(profile, 'naru-host.log');
    if (report.status !== 'passed' && fs.existsSync(log)) report.hostLogTail = fs.readFileSync(log, 'utf8').split('\n').slice(-20);
    report.finished = new Date().toISOString();
    if (report.status === 'passed' && !keep) report.profileRemoved = await removeProfile(root, profile);
  }
  return report;
}

async function removeProfile(root, profile) {
  const real = fs.realpathSync(profile);
  const parent = fs.realpathSync(root);
  if (path.dirname(real).toLowerCase() !== parent.toLowerCase() || !/^c2-[a-z_]+-[A-Za-z0-9]+$/.test(path.basename(real))
      || fs.lstatSync(profile).isSymbolicLink()) return false;
  for (let attempt = 0; attempt < 5; attempt++) {
    try { fs.rmSync(real, { recursive: true, force: true }); return !fs.existsSync(real); } catch { await delay(500); }
  }
  return false;
}

async function selfTest() {
  const assert = require('node:assert/strict');
  const fx = await loopback();
  assert.equal((await fetch(fx.origin + '/fixture/act/fill')).status, 200);
  assert.equal((await fetch(fx.origin + '/fixture/act/missing')).status, 404);
  assert.equal((await fetch(fx.origin + '/act-log?e=click')).status, 204);
  assert.equal((await fetch(fx.origin + CALLBACK)).status, 418);
  assert.deepEqual(fx.events, ['click']);
  assert.throws(() => judgePage('click_button', fx), CheckFailure); // callback was hit
  await fx.close();
  for (const [name, spec] of Object.entries(CASES)) assert.ok(PAGES[spec.page], name);
  console.log('self-test passed: ' + Object.keys(CASES).length + ' scenarios, pages and server routes');
}

async function main() {
  const args = process.argv.slice(2);
  if (args.includes('--list')) return void console.log(Object.keys(CASES).join('\n'));
  if (args.includes('--self-test')) return selfTest();
  const onlyIndex = args.indexOf('--only');
  const only = onlyIndex >= 0 ? (args[onlyIndex + 1] || '').split(',').filter(Boolean) : Object.keys(CASES);
  for (const name of only) check(Object.hasOwn(CASES, name), 'Unknown scenario: ' + name);
  check(process.platform === 'win32' && typeof WebSocket === 'function', 'Windows and Node.js 22+ required');
  const project = fs.realpathSync(path.resolve(__dirname, '..'));
  const evidenceDir = path.join(project, 'cef-host', 'c4-evidence');
  fs.mkdirSync(evidenceDir, { recursive: true });
  const stamp = new Date().toISOString().replace(/[:.]/g, '-');
  const results = [];
  for (const name of only) {
    console.log('== ' + name);
    const result = await runCase(project, name, args.includes('--keep'));
    results.push(result);
    console.log(result.status.toUpperCase() + ' ' + name
      + (result.failure ? ' [' + result.failure.stage + '] ' + result.failure.message : '')
      + (result.cleanupFailure ? ' cleanup: ' + result.cleanupFailure : ''));
    fs.writeFileSync(path.join(evidenceDir, 'live-' + stamp + '.json'), JSON.stringify({
      tool: 'tests/cef-page-actions-live.cjs', node: process.version, results }, null, 2) + '\n');
  }
  const passed = results.filter(r => r.status === 'passed').length;
  console.log('\n' + passed + '/' + results.length + ' passed -> cef-host/c4-evidence/live-' + stamp + '.json');
  if (passed !== results.length) process.exitCode = 1;
}

if (require.main === module) {
  main().catch(error => {
    console.error(error instanceof CheckFailure ? error.message : error);
    process.exitCode = 1;
  });
}

// Shared with tests/cef-tasks-live.cjs.
module.exports = { loopback, reservePort, startApp, stateOf, commandOf, visibility, readJournals, removeProfile,
  API, CONVERSATION, SELECT, PROMPT };
