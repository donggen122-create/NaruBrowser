'use strict';
const fs = require('node:fs');
const path = require('node:path');
const {createHash} = require('node:crypto');
const {DatabaseSync} = require('node:sqlite');
const {check, until} = require('./cef-cdp.cjs');

module.exports = async function(page,env) {
  const base='https://combined-import.example.test/';
  const profile='chromium/chrome/Profile 19';
  const dir=(root,name) => path.join(root,'Google','Chrome','User Data',name);
  const mark=path.join(dir(path.join(env.NARU_TEST_BOOKMARK_ROOTS,'Local'),'Profile 19'),'Bookmarks');
  const history=path.join(dir(env.NARU_HISTORY_TEST_LOCAL_APP_DATA,'Profile 19'),'History');
  const second=path.join(dir(env.NARU_HISTORY_TEST_LOCAL_APP_DATA,'Profile 20'),'History');
  for (const name of [mark,history,second]) fs.mkdirSync(path.dirname(name),{recursive:true});
  fs.writeFileSync(mark,JSON.stringify({roots:{bookmark_bar:{type:'folder',name:'북마크바',children:[
    {type:'folder',name:'이전 시험 자료',children:[
      {type:'url',name:'새 북마크',url:base+'bookmark'},
      {type:'url',name:'기존 북마크',url:base+'existing-mark'},
    ]},
    {type:'folder',name:'참고 자료',children:Array.from({length:50},(_,i)=>({type:'url',name:'참고 '+(i+1),url:base+'bulk-bookmark-'+i}))},
    {type:'folder',name:'작업 빈 폴더',children:[]},
    {type:'folder',name:'제외 빈 폴더',children:[]},
  ]}}}),{flag:'wx'});
  for (const file of [history,second]) {
    const db=new DatabaseSync(file);
    try {
      db.exec('CREATE TABLE urls(id INTEGER PRIMARY KEY, url TEXT, title TEXT); CREATE TABLE visits(id INTEGER PRIMARY KEY, url INTEGER, visit_time INTEGER);');
      for (const [i,end] of (file===history?['visit','existing-visit','skip-history']:['other']).entries()) {
        db.prepare('INSERT INTO urls VALUES(?,?,?)').run(i+1,base+end,'원본 방문 '+end);
        db.prepare('INSERT INTO visits VALUES(?,?,?)').run(i+1,i+1,13244473600000000n+BigInt(i));
      }
    } finally {db.close();}
  }
  const backupDir=path.join(env.NARU_TEST_BOOKMARK_ROOTS,'Roaming','Mozilla','Firefox','Profiles','import-profile','bookmarkbackups');
  fs.mkdirSync(backupDir,{recursive:true});
  const backups=['2026-11-18','2026-11-19'].map(date=>{
    const file=path.join(backupDir,'bookmarks-'+date+'.json');
    fs.writeFileSync(file,JSON.stringify({type:'text/x-moz-place-container',root:'placesRoot',children:[
      {type:'text/x-moz-place-container',root:'toolbarFolder',children:[{type:'text/x-moz-place',title:'백업 '+date,uri:base+date}]}
    ]}),{flag:'wx'});
    return file;
  });
  const digest = () => [mark,history,second,...backups].map(f=>createHash('sha256').update(fs.readFileSync(f)).digest('hex')).join('/');
  const original=digest();
  const settings=await page('settings');
  await until('Data navigation available',()=>settings.evaluate(`!!document.querySelector('a[href="#browser-data"]')`));
  await settings.evaluate(`document.querySelector('a[href="#browser-data"]').focus()`);
  await settings.key('Enter','Enter',13);
  await until('Browser data tools visible',()=>settings.evaluate(`location.hash==='#browser-data' && !!document.querySelector('[data-role="open-browser-import"]')?.getClientRects().length`));
  await settings.click('[data-role="open-browser-import"]');
  const editor=await page('browser-import',false);
  await until('Migration source search ready',()=>editor.evaluate("typeof document.getElementById('scan')?.onclick==='function'"));
  await editor.evaluate(`Promise.all([chrome.bookmarks.create({title:'그대로 둘 이름',url:'${base}existing-mark'}),chrome.history.addUrl({url:'${base}existing-visit'})])`);
  const state=()=>editor.evaluate(`(async()=>{
    const mark = end=>chrome.bookmarks.search({url:'${base}'+end});
    const hist = end=>chrome.history.getVisits({url:'${base}'+end});
    return {added:(await mark('bookmark')).length,old:(await mark('existing-mark')).map(x=>x.title),
      visits:(await hist('visit')).length,priorVisits:(await hist('existing-visit')).length,other:(await hist('other')).length,
      hiddenVisits:(await hist('skip-history')).length,otherMarks:(await chrome.bookmarks.search({query:'bulk-bookmark-'})).length,
      keptFolder:(await chrome.bookmarks.search({title:'작업 빈 폴더'})).length,
      excludedFolder:(await chrome.bookmarks.search({title:'제외 빈 폴더'})).length};
  })()`);
  const before=await state();
  await editor.click('#scan');
  await until('Fixture source discovered',()=>editor.evaluate(`[...document.querySelector('#profile').options].some(o=>o.value===${JSON.stringify(profile)})`));
  const choose=id=>editor.evaluate(`Object.assign(document.querySelector('#profile'),{value:${JSON.stringify(id)}}).dispatchEvent(new Event('change'))`);
  await choose('chromium/chrome/Profile 20');
  check(await editor.evaluate("document.querySelector('#want-bookmarks').disabled && document.querySelector('#want-history').checked"),'History-only profile exposed unrelated bookmarks');
  await choose('firefox/import-profile');
  check(await editor.evaluate("document.querySelector('#prepare').disabled && !document.querySelector('#backup').value"),'Firefox backup date was chosen automatically');
  await editor.evaluate(`(()=>{const s=document.querySelector('#backup');s.value=[...s.options].find(o=>o.value.includes('2026-11-18')).value;s.dispatchEvent(new Event('change'));})()`);
  await editor.click('#prepare');
  await until('Selected older Firefox backup shown',()=>editor.evaluate("!document.querySelector('#review').hidden && document.querySelector('#list-bookmarks').textContent.includes('백업 2026-11-18') && !document.querySelector('#list-bookmarks').textContent.includes('백업 2026-11-19')"));
  await editor.click('#discard');
  await choose(profile);
  await editor.click('#want-history');
  await editor.click('#prepare');
  await until('Bookmarks-only preview',()=>editor.evaluate("!document.querySelector('#review').hidden && document.querySelector('#review-history').hidden"));
  await editor.click('#discard');
  await editor.click('#want-history');
  await editor.click('#prepare');
  await until('Both previews ready',()=>editor.evaluate("!document.querySelector('#review').hidden && !document.querySelector('#review-history').hidden && !document.querySelector('#apply').disabled"));
  check(await editor.evaluate(`document.querySelector('#list-bookmarks').textContent.includes('${base}bookmark') && document.querySelector('#list-history').textContent.includes('원본 방문 visit')`),'Preview did not show the selected source content');
  const details = kind => editor.evaluate(`document.querySelector('#review-${kind} details').open=true`);
  const filter = (kind,value) => editor.evaluate(`Object.assign(document.querySelector('#list-${kind} [data-search]'),{value:${JSON.stringify(value)}}).dispatchEvent(new Event('input'))`);
  const checkRow = async (kind,caption) => {
    const selector='#list-'+kind+' li';
    const index=await editor.evaluate(`[...document.querySelectorAll(${JSON.stringify(selector)})].findIndex(row=>row.querySelector('strong').textContent===${JSON.stringify(caption)})`);
    check(index>=0,'Missing review row '+caption);
    await editor.click(selector+':nth-child('+(index+1)+') input');
  };
  await details('bookmarks');
  await editor.click('#list-bookmarks [data-deselect]');
  await details('history');
  await editor.click('#list-history [data-deselect]');
  check(await editor.evaluate("document.querySelector('#apply').disabled"),'Empty selection allowed confirmation');
  await checkRow('bookmarks','새 북마크');
  await editor.click('#list-bookmarks [data-next]');
  await checkRow('bookmarks','빈 폴더 · 작업 빈 폴더');
  await filter('bookmarks','참고 자료');
  check(await editor.evaluate("document.querySelector('#list-bookmarks [data-range]').textContent.endsWith('/ 50') && document.querySelector('#selected-bookmarks').textContent.includes('2개 선택')"),'Folder search or selection across pages was lost');
  await filter('history',base+'visit');
  await editor.click('#list-history [data-select]');
  check(await editor.evaluate("document.querySelector('#selected-history').textContent.includes('1개 선택')"),'Filtered history selection was not limited to the matches');
  check(JSON.stringify(await state())===JSON.stringify(before),'Preview changed the active profile');
  await editor.click('#apply');
  await until('Combined import completed',()=>editor.evaluate("document.querySelector('#status').textContent.includes('가져오기를 마쳤습니다')"));
  const after=await state();
  check(after.added===1 && after.visits===1 && after.priorVisits===before.priorVisits && after.other===0 &&
    after.otherMarks===0 && after.hiddenVisits===0 && after.keptFolder===1 && after.excludedFolder===0 &&
    JSON.stringify(after.old)===JSON.stringify(['그대로 둘 이름']), 'Wrong import or duplicate '+JSON.stringify(after));
  const nested = await editor.evaluate(`(async()=>{const [row]=await chrome.bookmarks.search({url:'${base}bookmark'}); return (await chrome.bookmarks.get(row.parentId))[0].title;})()`);
  check(nested==='이전 시험 자료','Lost source folder');
  await editor.click('#want-bookmarks');
  await editor.click('#prepare');
  await until('Second preview ready',()=>editor.evaluate("!document.querySelector('#apply').disabled && !document.querySelector('#apply').hidden"));
  await details('history');
  await filter('history','skip-history');
  await editor.click('#list-history [data-deselect]');
  await editor.click('#apply');
  await until('Repeated import finished',()=>editor.evaluate("document.querySelector('#status').textContent.includes('가져오기를 마쳤습니다')"));
  check(JSON.stringify(await state())===JSON.stringify(after),'Repeated import added duplicates');
  check(digest()===original,'Source files changed');
  return {previewOnlyUntilConfirmed:true,historyOnlyProfile:true,bookmarksOnlyPreview:true,explicitOlderFirefoxBackup:true,selectedProfile:profile,
    importedBookmarks:after.added,importedHistory:after.visits,bookmarkFolder:nested,selectedEmptyFolder:after.keptFolder,
    unselectedBookmarksNotAdded:50,unselectedHistoryNotAdded:true,selectionKeptAcrossPagesAndFilters:true,emptySelectionPrevented:true,existingBookmarkAndVisitPreserved:true,repeatWithoutDuplicates:true,sourceFilesUnchanged:true};
};
