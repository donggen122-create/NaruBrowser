'use strict';

const { attach, check, listTargets, until } = require('./cef-cdp.cjs');
const { stateOf, commandOf, SELECT, CONVERSATION } = require('../cef-page-actions-live.cjs');

const ready = (tab, selector) => tab.evaluate(`(() => {
  const el = document.querySelector(${JSON.stringify(selector)});
  return !!el?.getClientRects().length && !el.disabled;
})()`);
const value = (tab, selector) => tab.evaluate(`document.querySelector(${JSON.stringify(selector)})?.value`);

module.exports = async function checkActivityReview({ page, activity, getPort, clients, returnedCount }) {
  const chat = await page('conversation');
  await chat.send('Page.bringToFront');
  await until('Fixture model ready for review', async () => (await stateOf(chat)).ai?.model === 'fixture-echo');
  const created = await commandOf(chat, { type: 'ai_new_conversation', project_id: null, return_conversation_id: true });
  check(created.ok && created.conversation_id, 'Could not create the original fixture conversation');
  const priorId = created.conversation_id;
  const originalDraft = '기존 대화에 남겨 둔 초안';
  await until('Original composer ready', async () => (await stateOf(chat)).ai?.session?.id === priorId && await ready(chat, SELECT.prompt));
  await chat.typeInto(SELECT.prompt, originalDraft);

  await activity.send('Page.bringToFront');
  await until('Activity review button enabled', () => ready(activity, '#activity-review'));
  await activity.click('#activity-review');
  await until('Selected aggregate can be reviewed', () => ready(activity, '#activity-review-open'));
  const preview = await value(activity, '#activity-review-prompt');
  check(preview.includes('127.0.0.1  ' + returnedCount + '회') && !preview.includes('localhost') &&
    !preview.includes('activity-path-marker'), 'Unexpected sources or counts in the reviewed text');
  const previous = new Set((await listTargets(getPort())).map(t => t.id));
  await activity.click('#activity-review-open');
  const { cdp: draft } = await attach(getPort(), t => !previous.has(t.id) &&
    t.url.split(/[?#]/)[0] === CONVERSATION, 'Full conversation with the activity draft');
  clients.push(draft);
  await until('Reviewed text arrived at the new composer', async () => await value(draft, SELECT.prompt) === preview);
  const id = (await stateOf(draft)).ai?.workspace?.active_id;
  check(id && id !== priorId, 'Activity review reused the existing conversation');
  const rows = async () => {
    const reply = await commandOf(draft, { type: 'ai_session_rows', conversation_id: id, after: null, limit: 30 });
    check(reply.ok && Array.isArray(reply.rows), 'Could not inspect the fixture conversation');
    return reply.rows;
  };
  check(!(await rows()).some(row => row.role === 'user' || row.role === 'assistant'),
    'Opening the draft submitted a message before the user sent it');
  const edited = preview + '\n가장 자주 활성화한 사이트부터 알려 주세요.';
  await draft.send('Page.bringToFront');
  await draft.typeInto(SELECT.prompt, edited);
  await until('Edited activity question ready', () => ready(draft, SELECT.send));
  await draft.click(SELECT.send);
  await until('One edited question and a completed local fixture answer', async () => {
    const transcript = await rows();
    const user = transcript.filter(row => row.role === 'user');
    return user.length === 1 && user[0].content.some(part => part.type === 'text' && part.text === edited) &&
      transcript.some(row => row.role === 'assistant' && row.content?.some(part => part.type === 'text' && part.text)) &&
      transcript.some(row => row.role === 'turn-lifecycle' && row.event === 'end' && row.status === 'idle');
  });
  check((await commandOf(chat, { type: 'ai_select_conversation', id: priorId })).ok, 'Could not return to the original chat');
  await until('Existing unsent draft survived activity review', async () => await value(chat, SELECT.prompt) === originalDraft);
  return { selectedDomainCount: returnedCount, separateConversation: true, existingDraftPreserved: true,
    userOrAssistantRowsBeforeSend: 0, editedQuestionSentOnce: true, completedLocalFixtureAnswer: true };
};
