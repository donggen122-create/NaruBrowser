'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const dom = require('./fake-dom.cjs');
const cloud = require('../../cef-host/extension/cloud-sync.js');
const {mount} = require('../../cef-host/extension/auto-sync-settings.js');
const ref = 'saved:01234567-89ab-4cde-8f01-23456789abcd';
const grant = '00001111-89ab-4cde-8f01-23456789abcd';

function fixture() {
  const doc = dom.makeDoc(), win = dom.fakeWin(), controls = {};
  for (const id of ['endpoint','account','token','auto','auto-check','auto-receive','auto-enable','auto-disable','auto-result','auto-status','auto-reviews']) controls[id] = doc.createElement('div');
  controls['auto-reviews'].replaceChildren = () => { controls['auto-reviews'].children.length = 0; };
  doc.getElementById = id => controls[id.slice(5)];
  controls.endpoint.value = 'https://sync.example.test'; controls.account.value = 'user';
  let active = null, alarm = false;
  const calls = [], messages = [], hooks = {};
  const state = {beforeLock:null, result:null, receive:null};
  win.navigator = {locks:{request:async (key, work) => { assert.equal(key, 'naru.autoSync.["https://sync.example.test","user"]'); state.beforeLock?.(); return work(); }}};
  const chrome = {alarms:{
    get:async () => alarm ? {} : undefined, create:async () => { alarm = true; },
  }, runtime:{sendMessage:async msg => { messages.push(msg.type); return state.receive?.(msg); }},
  storage:{local:{get:async key => ({[key]:state.result})}, onChanged:{addListener:listener => {hooks.changed = listener;}}}};
  const api = {command:async cmd => {
    calls.push(cmd);
    assert.equal(cmd.type,'naru_sync_credential');
    if (cmd.operation === 'status') return {ok:true,reference:ref};
    if (cmd.operation === 'auto_enable') { assert.equal(cmd.expected_ref,ref); assert(alarm); active = grant; }
    if (cmd.operation === 'auto_disable') { assert.equal(cmd.expected_ref,ref); active = null; }
    return {ok:true,saved:true,enabled:!!active,device_id:'desk',grant_id:active};
  }};
  mount({doc,win,chrome,api,cloud});
  const press = id => controls['auto-'+id].listeners.click[0]();
  return {controls, state, calls, hooks, messages, press, rotate:() => { active = 'other-grant'; }};
}

test('automatic receive requires a saved credential, can be stopped without activating any token, and ignores a previous grant result', async () => {
  const f = fixture();
  await f.press('check');
  assert(f.controls['auto-enable'].disabled);
  f.controls.token.value = ref; f.controls.token.fire('input');
  await f.press('enable');
  assert.deepEqual(f.messages,['naru:auto-sync-changed']);
  const key = 'naru.autoSync.result.["https://sync.example.test","user"]';
  const publish = (id) => f.hooks.changed({[key]:{newValue:{grant_id:id,checkedAt:1000,updated:2,review:1}}},'local');
  publish('older'); assert.equal(f.controls['auto-result'].textContent,'');
  publish(grant); assert.match(f.controls['auto-result'].textContent,/갱신 2개/);
  f.controls.token.value = ''; f.controls.token.fire('input');
  assert.equal(f.controls['auto-disable'].disabled,false);
  await f.press('disable');
  assert.equal(f.controls['auto-result'].textContent,'');
  assert.deepEqual(f.calls.filter(c => c.operation === 'auto_disable').map(c => c.expected_ref),[ref]);
  assert.equal(f.messages.length,2);
});

test('manual receive scopes the request to the current grant and retains its failure and last successful check', async () => {
  const f = fixture();
  await f.press('check');
  assert.equal(f.controls['auto-receive'].disabled, true);
  f.controls.token.value = ref;
  await f.press('enable');
  f.controls.token.value = '';
  await f.controls.token.fire('input');
  assert.equal(f.controls['auto-receive'].disabled, false);
  f.state.receive = async msg => {
    assert.deepEqual(msg, {type:'naru:auto-sync-check-now', endpoint:'https://sync.example.test', account_id:'user', grant_id:grant});
    assert.equal(f.controls['auto-receive'].disabled, true);
    f.state.result = {grant_id:grant, checkedAt:2000, lastSuccessAt:1000, updated:0, review:1,
      reviewItems:[{kind:'bookmark',id:'local-id',title:'검토할 북마크'}], error:'network'};
    return {ok:true};
  };
  await f.press('receive');
  assert.match(f.controls['auto-result'].textContent,/확인 실패.*마지막 성공.*검토 필요 1개/);
  assert.equal(f.controls['auto-reviews'].children.length, 1);
  f.state.receive = async () => { throw new Error('worker closed'); };
  await f.press('receive');
  assert.match(f.controls['auto-status'].textContent,/다시 시도/);
  assert.equal(f.controls['auto-receive'].disabled, false);
});

test('changing the account during a manual receive discards its late reply', async () => {
  const f = fixture();
  f.controls.token.value = ref;
  await f.press('check');
  await f.press('enable');
  f.state.receive = async () => {
    f.controls.account.value = 'another';
    await f.controls.account.fire('input');
    return {ok:true};
  };
  await f.press('receive');
  assert.equal(f.controls['auto-result'].textContent, '');
  assert.equal(f.controls['auto-receive'].disabled, true);
});

test('activating a stored credential during a status lookup still displays the current account setting', async () => {
  const f = fixture();
  f.rotate();
  f.state.beforeLock = () => { f.controls.token.value = ref; f.controls.token.fire('input'); };
  await f.press('check');
  assert.equal(f.controls['auto-disable'].disabled,false);
});

test('changing accounts while waiting for the receive lock cancels the old enable', async () => {
  const f = fixture(); f.controls.token.value = ref; await f.press('check');
  f.state.beforeLock = () => { f.controls.account.value = 'another'; f.controls.account.fire('input'); };
  await f.press('enable');
  assert.deepEqual(f.calls.map(c => c.operation),['auto_status']);
  assert.deepEqual(f.messages,[]);
});

test('a previously reviewed grant cannot disable a newly enabled grant', async () => {
  const f = fixture(); f.controls.token.value = ref; await f.press('check'); await f.press('enable');
  f.rotate(); await f.press('disable');
  assert(!f.calls.some(c => c.operation === 'auto_disable'));
  assert.match(f.controls['auto-status'].textContent,/상태를 다시 확인/);
});
