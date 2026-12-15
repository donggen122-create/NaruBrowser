'use strict';

const {attach, check, delay, listTargets, until} = require('./cef-cdp.cjs');
const {commandOf, stateOf, SELECT} = require('../cef-page-actions-live.cjs');

const FIRST = '일정표에서 주 시작일은 늘 월요일로 설정해요. EPISODE-LIVE-PREFERENCE';
const SECOND = '업무 달력은 월요일부터 표시해요. DREAM-LIVE-CALENDAR';
const TOPIC = '일정표';
const SUMMARY = '사용자는 달력과 일정표에서 한 주를 월요일부터 본다.';
const AUTO_TOPIC = '문서 형식';
const AUTO_SUMMARY = '사용자는 회의록을 Markdown으로 작성한다.';
const role = name => `[data-role="${name}"]`;
const topicRow = title => `${role('dream-topic')}[data-id=${JSON.stringify(title)}]`;
const sourceLink = (title, id) => `${topicRow(title)} ${role('dream-source-link')}[data-id=${JSON.stringify(id)}]`;
const episodeEnable = role('episode-enable');
const automatic = role('dream-auto');
const runDream = role('dream-run');
const aiOf = async tab => (await stateOf(tab)).ai;

const ready = (tab, selector) => tab.evaluate(`(() => {
  const element = document.querySelector(${JSON.stringify(selector)});
  return Boolean(element?.getClientRects().length && !element.disabled);
})()`);
const checked = (tab, selector) => tab.evaluate(`document.querySelector(${JSON.stringify(selector)})?.checked`);

function waitForMemory(settings) {
  return until('Dream memory settings loaded', async () => {
    const ai = await aiOf(settings);
    return ai?.dream && Array.isArray(ai.episodes?.items) && await ready(settings, episodeEnable) && ai;
  });
}

async function setAutomatic(settings, enabled) {
  await settings.send('Page.bringToFront');
  await until('Automatic Dream control enabled', () => ready(settings, automatic));
  await settings.click(automatic);
  await until(`Automatic Dream setting is ${enabled}`, async () =>
    (await aiOf(settings)).dream.automatic === enabled && await checked(settings, automatic) === enabled);
}

function waitForSummary(settings, label, title, text, episodes, automaticRun) {
  const rowSelector = topicRow(title);
  const sources = episodes.map(source => ({selector: sourceLink(title, source.id), text: source.text}));
  return until(label, async () => {
    const dream = (await aiOf(settings)).dream;
    const summary = dream?.topics.find(item => item.topic === title);
    const latest = dream?.history.find(item => item.can_revert);
    if (dream?.running || dream?.topics.length !== 1 || !latest?.id || latest.reverted ||
      latest.automatic !== automaticRun || summary?.text !== text || summary.source_ids.length !== sources.length ||
      !episodes.every(source => summary.source_ids.includes(source.id))) return false;
    const rendered = await settings.evaluate(`(() => {
      const row = document.querySelector(${JSON.stringify(rowSelector)});
      return row?.querySelector(${JSON.stringify(role('dream-topic-title'))})?.textContent === ${JSON.stringify(title)} &&
        row.querySelector(${JSON.stringify(role('dream-topic-text'))})?.textContent === ${JSON.stringify(text)} &&
        ${JSON.stringify(sources)}.every(({selector, text}) => {
          const link = document.querySelector(selector);
          return link?.textContent === text && !link.hidden;
        });
    })()`);
    return rendered && latest.id;
  }, 30_000);
}

async function openMemory(page) {
  const settings = await page('settings');
  await settings.send('Page.bringToFront');
  const url = await settings.evaluate("chrome.runtime.getURL('settings.html#memory')");
  await settings.send('Page.navigate', {url});
  await waitForMemory(settings);
  return settings;
}

async function extractEpisode(chat, settings, prompt, fact) {
  await chat.send('Page.bringToFront');
  const initial = await until('v1 fixture model ready', async () => {
    const ai = await aiOf(chat);
    return ai?.workspace?.ready && ai.agent_settings && ai.model === 'fixture-echo' && ai.workspace;
  });
  check((await commandOf(chat, {type: 'ai_new_conversation', project_id: null})).ok,
    'Could not create an ordinary fixture conversation');
  const id = await until('New ordinary v1 chat is ready to send', async () => {
    const ai = await aiOf(chat);
    const active = ai?.workspace?.active_id;
    return active && active !== initial.active_id && ai.session?.id === active &&
      ai.session.status === 'idle' && await ready(chat, SELECT.prompt) && active;
  });
  await chat.typeInto(SELECT.prompt, prompt);
  await until('Fixture question can be sent', () => ready(chat, SELECT.send));
  await chat.click(SELECT.send);
  const user = await until('Ordinary fixture turn completed', async () => {
    const result = await commandOf(chat, {type: 'ai_session_rows', conversation_id: id, after: null, limit: 20});
    if (!result.ok || !Array.isArray(result.rows)) return false;
    const row = result.rows.find(item => item.role === 'user' &&
      item.content.some(part => part.type === 'text' && part.text === prompt));
    const answered = result.rows.some(item => item.role === 'assistant' &&
      item.content.some(part => part.type === 'text' && part.text));
    const completed = result.rows.some(item => item.role === 'turn-lifecycle' &&
      item.event === 'end' && item.status === 'idle');
    return answered && completed && row;
  }, 30_000);
  return until('The ordinary exchange produced the expected Dream source', async () => {
    const {episodes} = await aiOf(settings);
    return episodes.items.find(item => item.id && item.text === fact && item.conversation_id === id &&
      item.row_id === user.id && item.row_at === user.timestamp);
  }, 30_000);
}

module.exports = async function memoryConsolidation({page, restart, report, portOf, clients}) {
  let settings = await openMemory(page);
  const initial = await aiOf(settings);
  check(initial.episodes.enabled === false && initial.episodes.items.length === 0, 'Expected empty, opted-out episodes');
  check(initial.dream.automatic === false && initial.dream.topics.length === 0 && initial.dream.history.length === 0 &&
    await checked(settings, automatic) === false, 'Expected Dream to start empty with automatic runs disabled');

  await settings.click(episodeEnable);
  await until('Settings enabled Dream source extraction', async () => (await aiOf(settings)).episodes.enabled === true);
  await setAutomatic(settings, true);
  await setAutomatic(settings, false);

  let chat = await page('conversation');
  const first = await extractEpisode(chat, settings, FIRST, '사용자는 일정표의 주 시작일로 월요일을 선호한다.');
  const second = await extractEpisode(chat, settings, SECOND, '사용자는 업무 달력을 월요일부터 표시한다.');
  check(first.id !== second.id && first.conversation_id !== second.conversation_id,
    'Dream sources need distinct episodes from distinct conversations');
  const topic = topicRow(TOPIC);
  const waitForManual = label => waitForSummary(settings, label, TOPIC, SUMMARY, [first, second], false);

  await settings.send('Page.bringToFront');
  await until('Manual Dream run enabled', () => ready(settings, runDream));
  await settings.click(runDream);
  const runId = await waitForManual('Manual Dream saved and displayed one summary with two source references');

  await settings.evaluate('window.__dreamReloadMarker = true');
  await settings.send('Page.reload');
  await until('Dream settings document reloaded', () =>
    settings.evaluate('!window.__dreamReloadMarker && document.readyState === "complete"'));
  check(await waitForManual('Dream summary and links rendered after reload') === runId, 'Reload changed the Dream run ID');

  await restart();
  settings = await openMemory(page);
  check(await waitForManual('Dream summary and links rendered after restart') === runId, 'Restart changed the Dream run ID');
  check((await aiOf(settings)).dream.automatic === false && await checked(settings, automatic) === false,
    'Restart lost the automatic Dream opt-out');

  chat = await page('conversation');
  check((await commandOf(chat, {type: 'ai_select_conversation', id: second.conversation_id})).ok,
    'Could not reselect the second fixture conversation');
  await until('Second fixture conversation is active', async () => {
    const ai = await aiOf(chat);
    return ai?.session?.id === second.conversation_id && await ready(chat, SELECT.prompt);
  });
  await settings.send('Page.bringToFront');
  await settings.click(`${topic} ${role('dream-sources')} > summary`);
  for (const source of [first, second]) {
    await until('Original Dream source link visible', () => ready(settings, sourceLink(TOPIC, source.id)));
  }
  await settings.click(sourceLink(TOPIC, first.id));
  // After restart more than one conversation tab can exist. Follow the
  // actual destination chosen by the link, the active tab of its window.
  await until('Dream selected the cited conversation', async () => (await aiOf(settings)).workspace.active_id === first.conversation_id);
  const candidates = (await listTargets(portOf())).filter(target => target.url.split(/[?#]/, 1)[0].endsWith('/conversation.html'));
  const restored = [];
  for (const target of candidates) {
    const {cdp} = await attach(portOf(), candidate => candidate.id === target.id, 'Restored conversation tab');
    clients.push(cdp);
    restored.push(cdp);
  }
  const inspectFocus = () => Promise.all(restored.map(cdp => cdp.evaluate(`(async () => {
    const tab = await globalThis.chrome?.tabs?.getCurrent?.();
    const focused = document.activeElement;
    const source = document.querySelector('[data-memory-source="true"]');
    return {tab:tab?.id, active:tab?.active, focused:focused?.getAttribute('data-role'),
      correct:source === focused && source?.textContent.includes(${JSON.stringify(FIRST)}),
      marked:source?.getAttribute('data-role'), userRows:document.querySelectorAll('[data-role="session-user"]').length};
  })()`)));
  await until('Dream link focused the exact original user message', async () =>
    (await inspectFocus()).some(item => item.active && item.correct && item.focused === 'session-user')
  ).catch(async error => { throw new Error(error.message + ' ' + JSON.stringify(await inspectFocus())); });

  const latestRun = `${role('dream-history-row')}[data-id=${JSON.stringify(runId)}]`;
  const revert = `${latestRun} ${role('dream-revert')}`;
  await settings.send('Page.bringToFront');
  await until('Latest Dream run can be undone', () => ready(settings, revert));
  await settings.click(revert);
  await until('Undo cleared the summary and the original episodes remained', async () => {
    const {dream, episodes} = await aiOf(settings);
    const run = dream.history.find(item => item.id === runId);
    return dream.topics.length === 0 && run?.reverted === true && run.can_revert === false &&
      episodes.items.length === 2 && [first, second].every(source => episodes.items.some(item =>
        item.id === source.id && item.text === source.text && item.conversation_id === source.conversation_id &&
        item.row_id === source.row_id && item.row_at === source.row_at)) &&
      await settings.evaluate(`!document.querySelector(${JSON.stringify(topic)})`);
  });

  await setAutomatic(settings, true);
  const beforeAutomatic = (await aiOf(settings)).dream;
  const checkNotRun = async count => {
    const dream = (await aiOf(settings)).dream;
    check(!dream.running && dream.notice === beforeAutomatic.notice && dream.error === beforeAutomatic.error &&
      dream.topics.length === 0 && !dream.history.some(run => run.automatic),
    `Automatic Dream started with only ${count} new conversations`);
  };
  const automaticSources = [];
  for (const number of [1, 2, 3, 4, 5]) {
    const fact = number <= 2
      ? `회의록 ${number}번에 Markdown 양식을 쓴다.`
      : `제${number} 프로젝트의 문서는 한글로 쓴다.`;
    const episode = await extractEpisode(chat, settings, `${fact} DREAM-AUTO-${number}`, fact);
    automaticSources.push(episode);
    if (number < 5) await checkNotRun(number);
    if (number === 4) {
      const deadline = Date.now() + 1000;
      do {
        await delay(100);
        await checkNotRun(number);
      } while (Date.now() < deadline);
    }
  }
  check(new Set(automaticSources.map(source => source.conversation_id)).size === 5,
    'Automatic Dream sources did not come from five distinct conversations');
  const waitForAutomatic = label => waitForSummary(settings, label, AUTO_TOPIC, AUTO_SUMMARY, automaticSources.slice(0, 2), true);
  const automaticRunId = await waitForAutomatic('Automatic Dream consolidated the fifth conversation');
  check(automaticRunId !== runId, 'Automatic Dream reused the manual run ID');

  await restart();
  settings = await openMemory(page);
  check(await waitForAutomatic('Automatic Dream summary rendered after restart') === automaticRunId,
    'Restart changed the automatic Dream run ID');
  const automaticState = (await aiOf(settings)).dream;
  check(automaticState.automatic === true && await checked(settings, automatic) === true &&
    automaticState.history.filter(run => run.automatic).length === 1,
  'Restart lost the automatic Dream setting or changed its history');

  report.memoryConsolidation = {
    automaticInitiallyOffAndConfigurable: true,
    twoSourcesFromOrdinaryV1Turns: true,
    manualDreamDisplayedCitedSummary: true,
    summarySurvivedReloadAndRestart: true,
    sourceFocusedOriginalUserRow: true,
    latestRunUndoRetainedOriginalEpisodes: true,
    automaticRunWaitedForFiveNewConversations: true,
    automaticRunAndSettingSurvivedRestart: true,
  };
};
