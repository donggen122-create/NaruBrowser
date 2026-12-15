'use strict';

const {check, delay, until} = require('./cef-cdp.cjs');
const {commandOf, stateOf, SELECT} = require('../cef-page-actions-live.cjs');

const FACT = '사용자는 일정표의 주 시작일로 월요일을 선호한다.';
const FIRST = '일정표에서 주 시작일은 늘 월요일로 설정해요. EPISODE-LIVE-PREFERENCE';
const SECOND = '일정표에서 주 시작일은 이제 일요일로 설정해요. EPISODE-LIVE-PREFERENCE-DISABLED';
const role = name => `[data-role="${name}"]`;
const enable = role('episode-enable');
const retention = role('episode-retention');
const list = role('episode-list');

const aiOf = async tab => (await stateOf(tab)).ai;
const episodeOf = async tab => (await aiOf(tab)).episodes;
const ready = (tab, selector) => tab.evaluate(`(() => {
  const el = document.querySelector(${JSON.stringify(selector)});
  return Boolean(el?.getClientRects().length && !el.disabled);
})()`);

async function openMemory(page) {
  const settings = await page('settings');
  await settings.send('Page.bringToFront');
  const url = await settings.evaluate("chrome.runtime.getURL('settings.html#memory')");
  await settings.send('Page.navigate', {url});
  await until('Episodic memory settings loaded', async () => {
    const episodes = await episodeOf(settings);
    return Array.isArray(episodes?.items) && await ready(settings, enable) && episodes;
  }).catch(async error => {
    const ai = await aiOf(settings);
    const ui = await settings.evaluate(`({hash: location.hash, toggle: document.querySelector('[data-role="episode-enable"]')?.outerHTML || '', hint: document.querySelector('[data-role="episode-availability"]')?.textContent || '', memory: !!document.querySelector('[data-role="memory-enable"]')})`);
    throw new Error(error.message + ' ' + JSON.stringify({hasEpisodes: !!ai?.episodes, hasRuntime: !!ai?.agent_settings, model: ai?.model, ui}));
  });
  return settings;
}

async function newChat(chat) {
  await until('v1 fixture model ready', async () => {
    const ai = await aiOf(chat);
    return ai?.workspace?.ready && ai.agent_settings && ai.model === 'fixture-echo';
  }, 30_000);
  const reply = await commandOf(chat, {type: 'ai_new_conversation', project_id: null});
  check(reply.ok, 'Could not create an ordinary fixture conversation');
  const id = (await aiOf(chat)).workspace.active_id;
  await until('New ordinary v1 chat is ready to send', async () => {
    const ai = await aiOf(chat);
    return ai?.session?.id === id && ai.session.status === 'idle' && await ready(chat, SELECT.prompt);
  });
  return id;
}

async function send(chat, id, prompt) {
  await chat.send('Page.bringToFront');
  await chat.typeInto(SELECT.prompt, prompt);
  await until('Fixture question can be sent', () => ready(chat, SELECT.send));
  await chat.click(SELECT.send);
  return until('Ordinary fixture turn completed', async () => {
    const transcript = await commandOf(chat, {type: 'ai_session_rows', conversation_id: id, after: null, limit: 20});
    if (!transcript.ok || !Array.isArray(transcript.rows)) return false;
    const index = transcript.rows.findIndex(row => row.role === 'user' &&
      row.content.some(part => part.type === 'text' && part.text === prompt));
    if (index < 0) return false;
    const turn = transcript.rows.slice(index + 1);
    const answered = turn.some(row => row.role === 'assistant' && row.content.some(part => part.type === 'text' && part.text));
    const completed = turn.some(row => row.role === 'turn-lifecycle' && row.event === 'end' && row.status === 'idle');
    return answered && completed && transcript.rows[index];
  }, 30_000);
}

module.exports = async function episodicMemory({page, restart, report}) {
  let settings = await openMemory(page);
  const initial = await episodeOf(settings);
  check(initial.enabled === false && initial.items.length === 0, 'Episodic memory was already enabled or populated');
  check(await settings.evaluate(`document.querySelector(${JSON.stringify(enable)}).checked`) === false,
    'The settings checkbox does not show the initial opt-out');

  await settings.click(enable);
  await until('Settings enabled episodic memory', async () => (await episodeOf(settings)).enabled === true);
  await settings.evaluate(`(() => {
    const select = document.querySelector(${JSON.stringify(retention)});
    select.value = '90';
    select.dispatchEvent(new Event('change', {bubbles: true}));
  })()`);
  await until('Settings applied 90-day retention', async () => (await episodeOf(settings)).retention_days === 90);

  let chat = await page('conversation');
  const conversationId = await newChat(chat);
  const user = await send(chat, conversationId, FIRST);
  const item = await until('The ordinary exchange produced the expected episodic fact', async () => {
    const {items} = await episodeOf(settings);
    return items.find(episode => episode.text === FACT);
  }, 30_000);
  check(item.id && item.conversation_id === conversationId && item.row_id === user.id && item.row_at === user.timestamp,
    'Episodic fact points to the wrong transcript row');
  const row = `${list} li[data-id=${JSON.stringify(item.id)}]`;
  const text = `${row} ${role('episode-text')}`;
  const source = `${row} ${role('episode-source-link')}`;
  const remember = `${row} ${role('episode-remember')}`;
  const remove = `${row} ${role('episode-delete')}`;
  const rendersFact = () => settings.evaluate(`document.querySelector(${JSON.stringify(text)})?.textContent === ${JSON.stringify(FACT)}`);
  await until('Settings listed the extracted fact', rendersFact);

  const otherId = await newChat(chat);
  check(otherId !== conversationId, 'Could not switch away from the source conversation');
  await settings.send('Page.bringToFront');
  await settings.click(source);
  await until('Source link focused the original user message', async () => {
    const active = (await aiOf(chat)).workspace.active_id;
    return active === conversationId && await chat.evaluate(`(() => {
      const source = document.querySelector('[data-role="session-user"][data-memory-source="true"]');
      return source === document.activeElement && source?.textContent.includes(${JSON.stringify(FIRST)});
    })()`);
  });

  await restart();
  settings = await openMemory(page);
  const persisted = await episodeOf(settings);
  check(persisted.enabled === true && persisted.retention_days === 90 && persisted.items.length === 1 &&
    persisted.items.some(saved => saved.id === item.id && saved.text === FACT && saved.conversation_id === conversationId &&
      saved.row_id === item.row_id && saved.row_at === item.row_at), 'Restart did not retain the episode and its settings');
  await until('Saved episode is visible after restart', rendersFact);
  await settings.click(remember);
  await until('Remember copied the fact and its v1 source into saved memory', async () => {
    const memories = (await aiOf(settings)).memory.items;
    return memories.some(memory => memory.text === FACT && memory.source?.kind === 'message' &&
      memory.source.conversation_id === conversationId && memory.source.message_id === `v1:${item.row_id}:${item.row_at}`);
  });

  await settings.click(enable);
  await until('Settings disabled episodic memory', async () => (await episodeOf(settings)).enabled === false);
  chat = await page('conversation');
  const disabledId = await newChat(chat);
  await send(chat, disabledId, SECOND);
  const episodeIds = async () => (await episodeOf(settings)).items.map(saved => saved.id);
  // Extraction, when enabled, runs after the normal transcript finishes.
  const deadline = Date.now() + 2500;
  do {
    const ids = await episodeIds();
    check(ids.length === 1 && ids[0] === item.id, 'Opted-out turn changed the episodic memory list');
    await delay(100);
  } while (Date.now() < deadline);

  await settings.send('Page.bringToFront');
  await settings.click(remove);
  await until('Deleted episode left both API state and settings list', async () => {
    return (await episodeIds()).length === 0 && !await rendersFact();
  });
  check((await aiOf(settings)).memory.items.some(memory => memory.text === FACT), 'Deleting an episode removed the saved memory copy');

  report.episodicMemory = {
    initiallyOff: true,
    optInAndRetentionInSettings: true,
    extractedFromOrdinaryV1Turn: true,
    sourceFocusedOriginalUserRow: true,
    settingsAndSourcePersistedAcrossRestart: true,
    rememberedWithSource: true,
    disabledTurnCompletedWithoutNewEpisode: true,
    deletedEpisodeKeptSavedMemory: true,
  };
};
