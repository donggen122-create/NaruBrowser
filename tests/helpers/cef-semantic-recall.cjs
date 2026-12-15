'use strict';

const {attach, check, listTargets, until} = require('./cef-cdp.cjs');
const {commandOf, stateOf, SELECT, CONVERSATION} = require('../cef-page-actions-live.cjs');

const FACT = '회의록 1번에 Markdown 양식을 쓴다.';
const SOURCE = `${FACT} DREAM-AUTO-1`;
const DISTRACTOR = '사용자는 일정표의 주 시작일로 월요일을 선호한다.';
const QUERY = '회의 기록에는 어떤 마크다운 서식을 쓰나요?';
const ASK = '회의록 1번에 어떤 Markdown 양식을 써야 하나요?';
const NO_RECALL = '회상 시험 결과 없음';
const role = name => `[data-role="${name}"]`;
const result = `${role('recall-results')} ${role('recall-result')}`;
const firstResult = `${result}:first-child`;
const aiOf = async tab => (await stateOf(tab)).ai;

const ready = (tab, selector) => tab.evaluate(`(() => {
  const el = document.querySelector(${JSON.stringify(selector)});
  return Boolean(el?.getClientRects().length && !el.disabled);
})()`);

async function openMemory(page) {
  const settings = await page('settings');
  await settings.send('Page.bringToFront');
  const url = new URL('settings.html#memory', CONVERSATION).href;
  await settings.send('Page.navigate', {url});
  await until('Semantic recall controls loaded', async () =>
    (await aiOf(settings))?.recall && await ready(settings, role('recall-search')));
  return settings;
}

async function setToggle(settings, selector, read, enabled) {
  await settings.send('Page.bringToFront');
  const checked = () => settings.evaluate(`document.querySelector(${JSON.stringify(selector)})?.checked`);
  await until(`${selector} reflects the current setting`, async () =>
    await ready(settings, selector) && await checked() === read(await aiOf(settings)));
  if (await checked() !== enabled) await settings.click(selector);
  await until(`${selector} is ${enabled}`, async () =>
    await checked() === enabled && read(await aiOf(settings)) === enabled);
}

async function newChat(chat) {
  await chat.send('Page.bringToFront');
  const initial = await until('V1 fixture model ready', async () => {
    const ai = await aiOf(chat);
    return ai?.workspace?.ready && ai.agent_settings && ai.model === 'fixture-echo' && ai.workspace;
  });
  check((await commandOf(chat, {type: 'ai_new_conversation', project_id: null})).ok,
    'Could not create an ordinary fixture conversation');
  return until('New ordinary V1 chat ready', async () => {
    const ai = await aiOf(chat);
    const id = ai?.workspace?.active_id;
    return id && id !== initial.active_id && ai.session?.id === id && ai.session.status === 'idle' &&
      await ready(chat, SELECT.prompt) && id;
  });
}

async function send(chat, id, prompt) {
  await chat.typeInto(SELECT.prompt, prompt);
  await until('Fixture question can be sent', () => ready(chat, SELECT.send));
  await chat.click(SELECT.send);
  return until('Ordinary fixture turn completed', async () => {
    const transcript = await commandOf(chat, {type: 'ai_session_rows', conversation_id: id, after: null, limit: 20});
    if (!transcript.ok || !Array.isArray(transcript.rows)) return false;
    const user = transcript.rows.find(row => row.role === 'user' &&
      row.content.some(part => part.type === 'text' && part.text === prompt));
    if (!user) return false;
    const turn = transcript.rows.filter(row => row.id > user.id);
    const answer = turn.filter(row => row.role === 'assistant')
      .flatMap(row => row.content.filter(part => part.type === 'text').map(part => part.text)).join('');
    const completed = turn.some(row => row.role === 'turn-lifecycle' && row.event === 'end' && row.status === 'idle');
    return user && answer && completed && {user, answer};
  }, 30_000);
}

async function seedEpisode(chat, settings, prompt, fact) {
  const id = await newChat(chat);
  const {user} = await send(chat, id, prompt);
  return until('Extracted fact retained the original user message', async () =>
    (await aiOf(settings)).episodes.items.find(item => item.text === fact &&
      item.conversation_id === id && item.row_id === user.id && item.row_at === user.timestamp), 30_000);
}

async function manualSearch(settings) {
  await settings.send('Page.bringToFront');
  await settings.typeInto(role('recall-search'), QUERY);
  await settings.click(role('recall-submit'));
  return until('Manual recall search completed', () => settings.evaluate(`(() => {
    const status = document.querySelector(${JSON.stringify(role('recall-status'))})?.textContent;
    if (!status || !/(개를 찾았습니다|기억을 찾지 못했습니다)/.test(status)) return false;
    return Array.from(document.querySelectorAll(${JSON.stringify(result)}), row => row.textContent);
  })()`), 45_000);
}

async function hostSearch(settings) {
  const reply = await commandOf(settings, {type: 'ai_recall_search', query: QUERY});
  check(reply.ok && Array.isArray(reply.hits), 'Host semantic search failed: ' + JSON.stringify(reply));
  return reply.hits;
}

module.exports = async function semanticRecall({page, restart, report, portOf, clients}) {
  let settings = await openMemory(page);
  const initial = await aiOf(settings);
  const episodeEnabled = ai => ai.episodes.enabled;
  const recallEnabled = ai => ai.recall.enabled;
  const episodeEnable = role('episode-enable');
  const recallEnable = role('recall-enable');
  check(initial.recall.enabled === false, 'Semantic injection should start opted out');
  await until('Settings show the semantic recall opt-out', () =>
    settings.evaluate(`document.querySelector(${JSON.stringify(recallEnable)})?.checked === false`));

  await setToggle(settings, episodeEnable, episodeEnabled, true);
  const chat = await page('conversation');
  const source = initial.episodes.items.find(item => item.text === FACT) || await seedEpisode(chat, settings, SOURCE, FACT);
  const distractor = initial.episodes.items.find(item => item.text === DISTRACTOR) || await seedEpisode(chat, settings,
    '일정표에서 주 시작일은 늘 월요일로 설정해요. EPISODE-LIVE-PREFERENCE', DISTRACTOR);
  check(source.id !== distractor.id, 'Recall fixtures need distinct relevant and unrelated episodes');
  await setToggle(settings, episodeEnable, episodeEnabled, false);

  const optedOut = await newChat(chat);
  check((await send(chat, optedOut, ASK)).answer === NO_RECALL, 'Opted-out recall reached the model');

  check(!FACT.toLowerCase().includes(QUERY.toLowerCase()), 'Manual search should paraphrase the source');
  const rows = await manualSearch(settings);
  check(rows[0]?.includes(FACT), 'Settings did not rank the paraphrased fact first: ' + JSON.stringify(rows));
  const [hit] = await hostSearch(settings);
  check(hit?.kind === 'episode' && hit.id === source.id && hit.text === FACT && Number.isFinite(hit.score) &&
    hit.source?.conversation_id === source.conversation_id && hit.source?.row_id === source.row_id && hit.source?.row_at === source.row_at,
  'The first host search result did not retain its exact source: ' + JSON.stringify(hit));
  check((await aiOf(settings)).recall.ready, 'Completed manual search did not report a ready index');

  await settings.send('Page.bringToFront');
  const sourceButton = `${firstResult} ${role('recall-source')}`;
  await until('Recall source action ready', () => ready(settings, sourceButton));
  await settings.click(sourceButton);
  await until('Recall opened the cited conversation', async () => (await aiOf(settings)).workspace.active_id === source.conversation_id);
  const targets = (await listTargets(portOf())).filter(target => target.url.split(/[?#]/, 1)[0].endsWith('/conversation.html'));
  const destinations = [];
  for (const target of targets) {
    const {cdp} = await attach(portOf(), candidate => candidate.id === target.id, 'Recall source destination');
    clients.push(cdp);
    destinations.push(cdp);
  }
  await until('Recall focused the exact original user row', async () => (await Promise.all(destinations.map(destination =>
    destination.evaluate(`(async () => {
    const tab = await chrome.tabs.getCurrent();
    const row = document.querySelector('[data-role="session-user"][data-memory-source="true"]');
    return tab?.active && row === document.activeElement && row?.textContent.includes(${JSON.stringify(SOURCE)});
  })()`)))).some(Boolean));

  await setToggle(settings, recallEnable, recallEnabled, true);
  const enabled = await newChat(chat);
  const recalled = (await send(chat, enabled, ASK)).answer;
  check(/^회상 시험 결과 <recalled_memories>[\s\S]*<\/recalled_memories>$/.test(recalled) &&
    recalled.includes(FACT) && !recalled.includes(DISTRACTOR), 'Model did not receive the intended relevant episode: ' + recalled);

  const excluded = await newChat(chat);
  // The conversation header appears after its first message.
  await send(chat, excluded, '대화별 기억 설정을 확인합니다.');
  const menu = role('conversation-menu-button');
  const conversationToggle = role('conversation-memory-toggle');
  await until('Conversation menu ready', () => ready(chat, menu));
  await chat.click(menu);
  await until('Conversation memory opt-out ready', () => ready(chat, conversationToggle));
  await chat.click(conversationToggle);
  await until('Selected conversation opted out', async () =>
    (await aiOf(chat)).workspace.conversations.find(item => item.id === excluded)?.memory_off === true);
  check((await send(chat, excluded, ASK)).answer === NO_RECALL, 'Conversation opt-out still sent semantic recall');

  await restart();
  settings = await openMemory(page);
  check((await aiOf(settings)).recall.enabled === true, 'Restart lost the semantic-recall opt-in');
  check((await manualSearch(settings))[0]?.includes(FACT) && (await hostSearch(settings))[0]?.id === source.id,
    'Restart changed the first semantic search result');
  const revision = (await aiOf(settings)).recall.revision;
  const remove = `${role('episode-list')} li[data-id=${JSON.stringify(source.id)}] ${role('episode-delete')}`;
  await until('Original episode can be deleted', () => ready(settings, remove));
  await settings.click(remove);
  await until('Deleted episode invalidated the rendered search results', async () => {
    const ai = await aiOf(settings);
    return ai.recall.revision !== revision && !ai.episodes.items.some(item => item.id === source.id) &&
      await settings.evaluate(`!document.querySelector(${JSON.stringify(result)})`);
  });
  check(!(await manualSearch(settings)).some(row => row.includes(FACT)) &&
    !(await hostSearch(settings)).some(item => item.id === source.id || item.text === FACT),
  'Deleted episode returned from a stale semantic index');

  report.semanticRecall = {
    paraphraseRankedFirst: true,
    sourceFocusedOriginalUserRow: true,
    injectionInitiallyOff: true,
    enabledInjectionReachedModel: true,
    conversationOptOut: true,
    sameProfileRestart: true,
    deletionInvalidatedSearch: true,
  };
};
