'use strict';

const path = require('node:path');
const fixture = require('./cef-service-fixture.cjs');
const H = require('./cef-cdp.cjs');
const {check,until} = H;
const {reservePort} = require('../cef-page-actions-live.cjs');

module.exports = async function groupTransfer(editor, project, profile, report, {exe,env,pageUrl,shortcutTransfer=false}) {
  const sender=editor;
  let peer, peerPort, peerPage, peerExit;
  const service = await fixture.start(project,path.join(profile,shortcutTransfer?'shortcut-service':'group-service'));
  const request = (token,method,suffix,body) => fetch(service.origin+'/v1/accounts/'+service.account+suffix,{
    method,headers:fixture.auth(token),body:body===undefined ? undefined : JSON.stringify(body),
  });
  const register = async id => {
    const secret=fixture.secret();
    const r=await request(service.token,'PUT','/devices/'+id,{label:id,device_secret:secret});
    check(r.status===201,'Fixture device registration failed');
    return id+'.'+secret;
  };
  async function openPeer() {
    peerPort = await reservePort();
    const receiver = path.join(path.dirname(profile), shortcutTransfer ? 'shortcut-receiver' : 'receiver-profile');
    peer = H.spawnApp(exe, ['--profile='+receiver,'--naru-debug-port='+peerPort,'--url='+pageUrl,'--disable-background-networking'], {cwd:path.dirname(exe),stdio:'ignore',env});
    peer.once('exit', code => { peerExit = {code}; });
    peer.once('error', () => { peerExit = {code:null}; });
    peerPage = (await H.attach(peerPort, t => t.url === pageUrl, 'Recipient profile')).cdp;
    return peerPage;
  }
  const urls=['https://reading.example.test/b','https://reading.example.test/a'];
  const src={v:1,id:'fixture-source',name:'여행 자료',title:'일정',color:'purple',savedAt:1234,tabs:urls.map(url=>({url}))};
  const key='naru.savedTabGroups.v1.'+src.id;
  const obj='/objects/naru-tabgroup-weekend';
  const enabled=selector=>editor.evaluate('!!document.querySelector('+JSON.stringify(selector+':enabled')+')');
  const preview=()=>editor.evaluate("document.querySelector('#sync-group-preview-urls').textContent");
  const read=token=>request(token,'GET',obj);
  try {
    const a=await register('first'), b=await register('second');
    if (shortcutTransfer) {
      await openPeer();
      return await require('./cef-shortcut-sync.cjs')({sender, receiver:peerPage, peerPort, pageUrl, service, request, a, b, report});
    }
    await until('Group transfer ready',()=>enabled('#sync-group-refresh'));
    await editor.evaluate('chrome.storage.local.set('+JSON.stringify({[key]:src})+')');
    await editor.click('#sync-group-refresh');
    await until('Local saved group listed',()=>editor.evaluate("Array.from(document.querySelector('#sync-group-select').options).some(x=>x.textContent.includes('여행 자료'))"));
    await editor.evaluate("(()=>{const s=document.querySelector('#sync-group-select');s.value=Array.from(s.options).find(o=>o.textContent.includes('여행 자료')).value;s.dispatchEvent(new Event('change',{bubbles:true}));})()");
    await editor.typeInto('#sync-endpoint',service.origin);
    await editor.typeInto('#sync-account',service.account);
    await editor.typeInto('#sync-token',a);
    await editor.typeInto('#sync-group-id','weekend');
    await editor.click('#sync-group-upload-preview');
    await until('Upload preview ready',()=>enabled('#sync-group-confirm'));
    const displayed=await preview();
    check(urls.every(u=>displayed.includes(u)) && displayed.indexOf(urls[0])<displayed.indexOf(urls[1]),'Preview lost an address or reordered the group');
    check((await read(a)).status===404,'Preview wrote to the server');
    const rival={kind:'naru_saved_tab_group_v1',name:'다른 기기 자료',title:'원본',color:'red',tabs:[{url:'https://reading.example.test/original'}]};
    check((await request(b,'PUT',obj,{expected_version:0,value:rival})).status===200,'Concurrent edit setup failed');
    await editor.click('#sync-group-confirm');
    await until('Stale transfer rejected',()=>editor.evaluate("document.querySelector('#sync-group-status').textContent.includes('바뀌') && !document.querySelector('#sync-group-upload-preview').disabled"));
    check((await (await read(b)).json()).value.name===rival.name,'Stale upload destroyed the other edit');
    await editor.click('#sync-group-upload-preview');
    await until('Refreshed upload preview ready',()=>enabled('#sync-group-confirm'));
    await editor.click('#sync-group-confirm');
    await until('Chosen group uploaded with a new version',async()=>{
      const saved=await (await read(b)).json();
      return saved.version===2 && saved.value.name===src.name && saved.value.color===src.color &&
        JSON.stringify(saved.value.tabs)===JSON.stringify(src.tabs);
    });
    editor=await openPeer();
    await until('Recipient sync ready',()=>enabled('#sync-group-refresh'));
    check(!await editor.evaluate('chrome.storage.local.get('+JSON.stringify(key)+').then(o=>Object.keys(o).length)'),'Recipient already had sender storage');
    await editor.typeInto('#sync-endpoint',service.origin);
    await editor.typeInto('#sync-account',service.account);
    await editor.typeInto('#sync-token',b);
    await editor.click('#sync-group-refresh');
    const hidden='/objects/naru-tabgroup-hidden';
    check((await request(b,'PUT',hidden,{expected_version:0,value:rival})).ok,'Fixture hidden group write failed');
    check((await request(b,'DELETE',hidden,{expected_version:1})).ok,'Fixture hidden group deletion failed');
    check((await request(b,'PUT','/objects/naru-tabgroup-bookmark',{expected_version:0,value:{kind:'naru_bookmark_v1',title:'북마크',url:urls[0]}})).ok,'Fixture bookmark write failed');
    await editor.evaluate("(()=>{const i=document.querySelector('#sync-group-id');i.value='';i.dispatchEvent(new Event('input',{bubbles:true}));})()");
    await editor.click('#sync-group-find');
    const button='#sync-group-found button[data-transfer-id="weekend"]';
    await until('Saved group found by name',()=>editor.evaluate("document.querySelector("+JSON.stringify(button)+")?.textContent.includes('여행 자료')"));
    const found=await editor.evaluate("({count:document.querySelectorAll('#sync-group-found button').length,text:document.querySelector('#sync-group-found').textContent})");
    check(found.count===1 && found.text.includes('탭 2개') && !found.text.includes(urls[0]),'Discovery exposed a URL, unrelated item or tombstone');
    await editor.click(button);
    check(await editor.evaluate("document.querySelector('#sync-group-id').value==='weekend' && document.querySelector('#sync-group-preview').hidden"),'Picking a group fetched its contents');
    await until('Receive action ready',()=>enabled('#sync-group-read'));
    const tabIds=()=>editor.evaluate('chrome.tabs.query({}).then(t=>t.map(x=>x.id).sort().join(","))');
    const before=await tabIds();
    const local=()=>editor.evaluate("chrome.storage.local.get(null).then(s=>Object.entries(s).filter(([k,v])=>k.startsWith('naru.savedTabGroups.v1.') && v.name==='여행 자료').map(([,v])=>v))");
    await editor.click('#sync-group-read');
    await until('Remote group preview ready',()=>enabled('#sync-group-confirm'));
    check((await local()).length===0,'Preview saved a local group');
    await editor.click('#sync-group-confirm');
    const imported=await until('Recipient saved local group',async()=>(await local())[0]);
    check(imported.title===src.title && imported.color===src.color && JSON.stringify(imported.tabs)===JSON.stringify(src.tabs),'Local group differs from the preview');
    await until('Read ready after receive',()=>enabled('#sync-group-read'));
    await editor.click('#sync-group-read');
    await until('Already saved group recognized',()=>editor.evaluate("!document.querySelector('#sync-group-preview').hidden && document.querySelector('#sync-group-confirm').disabled"));
    check((await local()).length===1 && await tabIds()===before,'Receiving duplicated the group or opened tabs');
    await editor.click('#sync-group-delete');
    await until('Exact group deletion review',()=>editor.evaluate("document.querySelector('#sync-group-delete-note').textContent.includes('weekend') && document.querySelector('#sync-group-delete-note').textContent.includes('여행 자료')"));
    await editor.click('#sync-group-delete-no');
    check(!(await (await read(a)).json()).deleted,'Cancelling removed the server copy');
    await editor.click('#sync-group-delete');
    check((await request(a,'PUT',obj,{expected_version:2,value:{...rival,name:'바뀐 여행 자료'}})).ok,'Unable to advance fixture server version');
    await editor.click('#sync-group-delete-yes');
    await until('Stale delete reported',()=>editor.evaluate("document.querySelector('#sync-group-status').textContent.includes('다시') && !document.querySelector('#sync-group-read').disabled"));
    const kept=await (await read(a)).json();
    check(kept.version===3 && !kept.deleted,'Stale confirmation removed a newer group');
    await editor.click('#sync-group-read');
    await until('Updated group preview ready',()=>enabled('#sync-group-delete'));
    await editor.click('#sync-group-delete');
    await editor.click('#sync-group-delete-yes');
    await until('Remote copy removed',async()=>(await (await read(a)).json()).deleted);
    check((await local()).length===1 && await tabIds()===before,'Server-only deletion changed recipient storage or its tabs');
    check(await sender.evaluate('chrome.storage.local.get('+JSON.stringify(key)+').then(o=>!!o['+JSON.stringify(key)+'])'),'Receiving changed the sender profile');
    report.savedGroupTransfer={logicalDevices:2,isolatedBrowserProfiles:2,senderCopyPreserved:true,previewedOrderedUrls:2,staleUploadPreservedOtherEdit:true,confirmedVersion:2,foundByGroupName:true,tombstoneAndBookmarkExcluded:true,metadataBeforeExplicitRead:true,cancelledDeletePreservedCopy:true,staleDeleteRefused:true,removedOnlyServerCopy:true,savedLocallyOnce:true,openedTabs:0};
  } finally {
    if(peerPage) peerPage.close();
    try {
      if(peer && !peerExit) {
        try { await H.browserClose(peerPort); await until('Recipient closed',()=>peerExit,20000); }
        catch(error) { peer.kill(); throw error; }
        check(peerExit.code===0,'Recipient exited abnormally');
      }
    } finally { await service.close(); }
  }
};
