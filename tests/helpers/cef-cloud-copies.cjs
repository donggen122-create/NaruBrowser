'use strict';

const path = require('node:path');
const {check,until} = require('./cef-cdp.cjs');
const fixture = require('./cef-service-fixture.cjs');

module.exports = async function verifyCopies(editor, project, profile, report) {
  const service = await fixture.start(project,path.join(profile,'bookmark-service'));
  const base = service.origin + '/v1/accounts/' + service.account;
  const request = (token, method, suffix, data) => fetch(base + suffix, {
    method,headers:fixture.auth(token),body:data === undefined ? undefined : JSON.stringify(data),
  });
  async function device(id) {
    const secret=fixture.secret();
    const reply=await request(service.token,'PUT','/devices/'+id,{label:id,device_secret:secret});
    check(reply.status===201,'Test device registration failed');
    return id+'.'+secret;
  }
  try {
    const sender=await device('first'), owner=await device('second');
    const object='/objects/bookmark-one';
    const write=(version,title)=>request(sender,'PUT',object,{expected_version:version,
      value:{kind:'naru_bookmark_v1',title,url:'https://example.test/bookmark'}});
    check((await write(0,'첫 번째 저장')).status===200,'Synthetic bookmark creation failed');
    check((await request(sender,'PUT','/objects/ignored',{expected_version:0,value:{kind:'unrelated'}})).status===200,'Seed unrelated object');
    await until('Cloud sync ready',()=>editor.evaluate("document.readyState==='complete' && !!document.querySelector('#sync-copies-list')"));
    const local=()=>editor.evaluate('chrome.bookmarks.getTree().then(JSON.stringify)');
    const before=await local();
    await editor.typeInto('#sync-endpoint',service.origin);
    await editor.typeInto('#sync-account',service.account);
    await editor.evaluate("(() => {const field=document.querySelector('#sync-object');field.value='';field.dispatchEvent(new Event('input',{bubbles:true}));})()");
    await editor.typeInto('#sync-token',owner);
    await editor.click('#sync-copies-list');
    const item='#sync-copies button[data-copy-id="bookmark-one"]';
    await until('Discovered copy without knowing the object ID',()=>editor.evaluate("!!document.querySelector("+JSON.stringify(item)+")"));
    check(await editor.evaluate("document.querySelectorAll('#sync-copies button').length===1"),'Non-bookmark object listed');
    await editor.click(item);
    await editor.click('#sync-read');
    await until('Fetched active copy',()=>editor.evaluate("!document.querySelector('#sync-delete').disabled && document.querySelector('#sync-remote-summary').textContent.includes('첫 번째 저장')"));
    await editor.click('#sync-delete');
    check((await (await request(sender,'GET',object)).json()).deleted===false,'Confirmation opened after deletion');
    check((await write(1,'다른 기기에서 수정')).status===200,'Concurrent test edit failed');
    await editor.click('#sync-delete-yes');
    await until('Conflict reported without changing the new copy',()=>editor.evaluate("!document.querySelector('#sync-read').disabled && document.querySelector('#sync-status').textContent.includes('다시')"));
    const conflict = await (await request(sender,'GET',object)).json();
    check(conflict.version===2 && conflict.value.title==='다른 기기에서 수정','Stale deletion removed the remote edit');
    await editor.click('#sync-read');
    await until('Latest version in preview',()=>editor.evaluate("!document.querySelector('#sync-delete').disabled && document.querySelector('#sync-remote-summary').textContent.includes('다른 기기에서 수정')"));
    await editor.click('#sync-delete');
    await editor.click('#sync-delete-yes');
    await until('Device one sees a tombstone',async()=>{const r=await (await request(sender,'GET',object)).json();return r.deleted===true && r.version===3;});
    check((await local())===before,'Server copy deletion changed local bookmarks');
    report.cloudBookmarkCopies={twoLogicalDevices:true,discoveredByTitle:true,unrelatedObjectExcluded:true,staleDeletePreservedEdit:true,tombstoneVersion:3,localBookmarksUnchanged:true};
  } finally { await service.close(); }
};
