'use strict';
// Which conversation the page takes to run on the new agent runtime (ai-view.js v1Session).
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const V = require(path.join(__dirname, '..', '..', 'cef-host', 'extension', 'ai-view.js'));

function ai(runtime) {
  const state = D.sampleAi({ messages: [] });
  state.workspace.conversations[0].runtime = runtime;
  state.session = { id: 'c1', status: 'idle', last_row_id: 10 };
  return state;
}

test('v1Session: the session of the conversation shown, when that conversation runs on the new runtime', () => {
  assert.equal(V.v1Session(ai('v1')).id, 'c1');
  assert.equal(V.v1Session(ai(undefined)), null, 'a conversation of the old runtime');
  const none = ai('v1');
  none.session = null;
  assert.equal(V.v1Session(none), null);
});

test('v1Session: a search that leaves the conversation shown out of the list does not make it an old one', () => {
  // The list in the state is what the search left; the conversation shown is not in it.
  const searched = ai('v1');
  searched.workspace.query = '없는 말';
  searched.workspace.conversations = searched.workspace.conversations.filter((item) => item.id !== 'c1');
  assert.equal(V.v1Session(searched).id, 'c1');
  // A session of another conversation is not taken for the one shown.
  const other = ai('v1');
  other.workspace.conversations = [];
  other.session.id = 'c9';
  assert.equal(V.v1Session(other), null);
  // Nothing is shown.
  const nothing = ai('v1');
  nothing.workspace.conversations = [];
  nothing.workspace.active_id = null;
  assert.equal(V.v1Session(nothing), null);
});
