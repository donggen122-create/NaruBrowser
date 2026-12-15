'use strict';

// Configure real Chromium startup preferences in a throwaway Naru profile, then
// restart it normally and through an explicit URL. Only loopback pages are used.
const fs = require('node:fs');
const path = require('node:path');
const http = require('node:http');
const H = require('./helpers/cef-cdp.cjs');
const { reservePort } = require('./cef-page-actions-live.cjs');
const { check, until } = H;
const shellOrigin = 'chrome-extension://gpeoaafiehpfjmacmkloaghjnndnfjok';

async function inspectTabs(port) {
  const worker = (await H.listTargets(port)).find(t => t.type === 'service_worker' && t.url === shellOrigin + '/background.js');
  if (!worker) return null;
  const cdp = await H.Cdp.connect(worker.webSocketDebuggerUrl,port);
  try {
    return await cdp.evaluate("chrome.tabs.query({windowType:'normal'}).then(tabs => tabs.sort((a,b) => a.index-b.index).map(({windowId,url,active})=>({windowId,url,active})))");
  } finally { cdp.close(); }
}

async function main() {
  check(process.platform === 'win32' && process.env.NARU_TEST_VISIBLE !== '1','Requires the hidden Windows desktop');
  const project = path.resolve(__dirname,'..'), root = fs.realpathSync(path.join(project,'.tools','smoke'));
  const exe = fs.realpathSync(path.join(project,'target','cef','bundle','naru-cef','naru-cef.exe'));
  const profile = fs.mkdtempSync(path.join(root,'startup-pages-live-'));
  const temp = path.join(profile,'temp');
  fs.mkdirSync(temp);
  const env = {...process.env,TEMP:temp,TMP:temp};
  for (const key of Object.keys(env)) if (/^NARU_|^(OPENAI|ANTHROPIC|GEMINI|CODEX|CLAUDE)_API_KEY$/i.test(key)) delete env[key];
  const report = {startedAt:new Date().toISOString(),checks:{},status:'failed'};
  const server = http.createServer((_req,res) => { res.setHeader('content-type','text/html'); res.end('<title>Startup fixture</title>'); });
  let clean = true;
  async function launch(args, run) {
    const port = await reservePort();
    const child = H.spawnApp(exe,['--profile='+profile,'--naru-debug-port='+port,'--disable-background-networking',...args],{cwd:path.dirname(exe),stdio:'ignore',env});
    let exit;
    child.once('exit',code => {exit = {code};});
    try {
      await until('CEF started',() => !exit && H.listTargets(port).then(t => t.length),20000);
      await run(port);
    } finally {
      if (!exit) await H.browserClose(port).catch(() => {});
      try { await until('Hidden CEF closed',() => exit,15000); check(exit.code===0,'Abnormal browser exit'); }
      catch (e) { clean=false; if (!exit) child.kill(); throw e; }
    }
  }
  try {
    await new Promise((resolve,reject) => {server.once('error',reject);server.listen(0,'127.0.0.1',resolve);});
    const origin = 'http://127.0.0.1:'+server.address().port;
    const pages = [origin+'/one',origin+'/two'];
    const startupPages = [shellOrigin+'/conversation.html', pages[0], shellOrigin+'/settings.html#devices', origin+'/three', origin+'/picked-a', origin+'/picked-b'];
    const explicit = origin+'/requested';
    const settings = shellOrigin + '/settings.html#general';
    await launch(['--url='+explicit],async port => {
      const {cdp}=await H.attach(port,t=>t.url===explicit,'Fresh external page');
      try {
        await until('External page rendered',()=>cdp.evaluate("document.title==='Startup fixture' && document.readyState==='complete'"));
        const trace=fs.readFileSync(path.join(profile,'naru-host.log'),'utf8');
        check(trace.includes('first window (external page) explicit_url=true'),'Fresh explicit URL waited for the built-in shell');
        report.checks.freshExternalPage=true;
      } finally { cdp.close(); }
    });
    await launch(['--url='+settings],async port => {
      const {cdp:shell}=await H.attach(port,t=>t.url===settings,'Naru settings');
      try {
        const selector = '[data-role="open-native-startup-pages"]';
        await until('Startup link visible',() => shell.evaluate('!!document.querySelector('+JSON.stringify(selector)+')?.getClientRects().length'));
        await shell.click(selector);
        const {cdp:editor}=await H.attach(port,t=>t.url===shellOrigin+'/startup-settings.html','Naru startup editor');
        try {
          await until('Naru preferences loaded',()=>editor.evaluate('!document.getElementById("mode").disabled'));
          await editor.click('#chromium');
        } finally { editor.close(); }
        const {cdp:native}=await H.attach(port,t=>t.url==='chrome://settings/onStartup','Chromium startup settings');
        try {
          await until('Settings loaded',()=>native.evaluate('!!document.querySelector("settings-ui")'));
          report.checks.settingsLink=true;
          const prefs = await native.evaluate(`(async () => {
            const set = (key,value) => new Promise(resolve => chrome.settingsPrivate.setPref(key,value,'',ok => resolve({ok,error:chrome.runtime.lastError?.message})));
            const mode = await set('session.restore_on_startup',4);
            const urls = await set('session.startup_urls',${JSON.stringify(pages)});
            const get = key => new Promise(resolve => chrome.settingsPrivate.getPref(key,pref=>resolve(pref?.value)));
            return {mode,urls,readMode:await get('session.restore_on_startup'),readPages:await get('session.startup_urls')};
          })()`);
          check(prefs.mode.ok && prefs.urls.ok && prefs.readMode===4 && JSON.stringify(prefs.readPages)===JSON.stringify(pages),'Could not set Chromium startup preferences '+JSON.stringify(prefs));
          report.checks.preferencesAccepted=true;
        } finally { native.close(); }
        const {cdp:edit}=await H.attach(port,t=>t.url===shellOrigin+'/startup-settings.html','Edit Naru pages');
        try {
          await edit.send('Page.bringToFront');
          await until('Editor foreground and ready',()=>edit.evaluate("document.visibilityState==='visible' && !document.querySelector('#reload').disabled"));
          await edit.click('#reload');
          await until('Existing Chromium pages',()=>edit.evaluate('document.querySelectorAll("#pages li").length===2 && !document.getElementById("preset").disabled'));
          await edit.click('#pages li:nth-child(2) button:last-child');
          await edit.click('#add-preset');
          await edit.click('#pages li:nth-child(2) button:first-child');
          await edit.evaluate("document.querySelector('#preset').value='settings.html#devices'");
          await edit.click('#add-preset');
          await edit.evaluate("document.querySelector('#address').value="+JSON.stringify(origin+'/three'));
          await edit.click('#add-address');
          const own=await edit.evaluate('chrome.tabs.getCurrent()');
          for (const url of [origin+'/picked-a', shellOrigin+'/newtab.html#local-search', origin+'/picked-b']) {
            await edit.evaluate("chrome.tabs.create({windowId:"+own.windowId+",active:false,url:"+JSON.stringify(url)+"}).then(t=>t.id)");
          }
          const separate=await edit.evaluate("chrome.windows.create({url:"+JSON.stringify(origin+'/other-window')+",focused:false}).then(w=>w.id)");
          const picked = suffix => '#tab-options input[value="'+origin+suffix+'"]';
          try {
            await until('Candidate tabs loaded',()=>edit.evaluate("chrome.tabs.query({windowId:"+own.windowId+"}).then(tabs=>tabs.filter(t=>t.status==='complete' && ["
              +[origin+'/picked-a',shellOrigin+'/newtab.html#local-search',origin+'/picked-b'].map(value=>JSON.stringify(value)).join(',')+"].includes(t.url)).length===3)"));
            await edit.send('Page.bringToFront');
            await until('Picker ready',()=>edit.evaluate("!document.querySelector('#pick-tabs').disabled"));
            await edit.click('#pick-tabs');
            await until('Own tabs ready',()=>edit.evaluate("!document.querySelector('#tab-picker').hidden"));
            const candidates=await edit.evaluate("[...document.querySelectorAll('#tab-options input')].map(input=>input.value)");
            check(candidates.includes(origin+'/picked-a') && candidates.includes(origin+'/picked-b') &&
              !candidates.includes(origin+'/other-window') && !candidates.includes(shellOrigin+'/startup-settings.html') &&
              !candidates.includes(shellOrigin+'/newtab.html#local-search'), 'Unexpected candidate list '+JSON.stringify(candidates));
            await edit.click('#pick-all');
            await edit.click('#cancel-tabs');
            check(await edit.evaluate("document.querySelectorAll('#pages li').length===4"),'Closing picker changed draft');
            await edit.click('#pick-tabs');
            await until('Picker reopened',()=>edit.evaluate("!document.querySelector('#tab-picker').hidden"));
            await edit.click(picked('/picked-b'));
            await edit.click(picked('/picked-a'));
            await edit.click('#add-tabs');
            check(await edit.evaluate("document.querySelectorAll('#pages li').length===6"),'Selected tabs missing from draft');
            report.checks.tabPicker={excludedOtherWindow:true, omittedTransientAndEditor:true, cancelKeptDraft:true, picked:2};
          } finally {
            await edit.evaluate("chrome.windows.remove("+separate+")");
          }
          const setMode = value => edit.evaluate("Object.assign(document.querySelector('#mode'),{value:"+JSON.stringify(value)+"}).dispatchEvent(new Event('change'))");
          await setMode('1');
          await until('Mode saved independently',()=>edit.evaluate("!document.querySelector('#mode').disabled && document.querySelector('#mode').value==='1' && !document.querySelector('#save').disabled"));
          await setMode('4');
          await until('Startup list ready to save',()=>edit.evaluate("!document.querySelector('#save').disabled && document.querySelector('#mode').value==='4'"));
          await edit.click('#save');
          await until('Mixed list saved',()=>edit.evaluate("document.querySelector('#status').textContent.includes('목록을 저장') && document.querySelector('#save').disabled"));
          report.checks.editedInNaru=true;
          await edit.click('#add-preset');
          const {cdp:other}=await H.attach(port,t=>t.url==='chrome://settings/onStartup','Second settings tab');
          try {
            const changed = await other.evaluate("new Promise(resolve=>chrome.settingsPrivate.setPref('session.startup_urls',"+JSON.stringify([...startupPages,pages[1]])+",'',resolve))");
            check(changed,'Chromium did not accept the independent edit');
          } finally { other.close(); }
          await edit.click('#save');
          await until('Stale edits kept for review',()=>edit.evaluate("document.querySelector('#save').disabled && !document.querySelector('#reload').disabled && document.querySelector('#status').textContent.includes('다시 불러') && document.querySelector('#pages li:last-child span').textContent.includes('기기와 도구')"));
          await edit.click('#reload');
          await until('Other tab edit loaded',()=>edit.evaluate("document.querySelector('#pages li:last-child span').textContent.endsWith('/two') && !document.querySelector('#preset').disabled"));
          await edit.click('#pages li:last-child button:last-child');
          await edit.click('#save');
          await until('Final list saved',()=>edit.evaluate("document.querySelector('#status').textContent.includes('목록을 저장') && !document.querySelector('#reload').disabled"));
          report.checks.concurrentEditPreserved=true;
        } finally { edit.close(); }
      } finally { shell.close(); }
    });
    for (const [name,args,expected] of [['normal',[],startupPages],['explicit',['--url='+explicit],[explicit]]]) {
      await launch(args,async port => {
        let state;
        try {
          await until('Expected tabs at '+name+' launch',async () => {
            state = await inspectTabs(port);
            return state && state.length===expected.length && state.every((t,i)=>t.url===expected[i] && t.windowId===state[0].windowId && t.active===(i===0));
          },15000);
        } catch (e) {
          const target = (await H.listTargets(port)).find(t=>t.type==='page' && t.url==='chrome://settings/onStartup');
          if (target) {
            const cdp=await H.Cdp.connect(target.webSocketDebuggerUrl,port);
            try {
              report.effectiveAfterRestart=await cdp.evaluate("Promise.all(['session.restore_on_startup','session.startup_urls'].map(k=>new Promise(resolve=>chrome.settingsPrivate.getPref(k,p=>resolve({key:k,value:p?.value,control:p?.controlledBy})))) )");
            } finally { cdp.close(); }
          }
          throw new Error(e.message+' actual='+JSON.stringify(state)+' log='+fs.readFileSync(path.join(profile,'naru-host.log'),'utf8').split(/\r?\n/).filter(l=>l.includes('restore_on_startup')||l.includes('/v1/startup-pages')).slice(-4).join(' | '));
        }
        report.checks[name]=state.map(t=>({url:t.url,active:t.active}));
        if (name === 'explicit') {
          const nativeUrl='chrome://settings/onStartup';
          await H.openTab(port,nativeUrl);
          const {cdp}=await H.attach(port,t=>t.url===nativeUrl,'Startup settings for new tab mode');
          try {
            await until('Startup setting ready',()=>cdp.evaluate('typeof chrome.settingsPrivate?.setPref === "function"'));
            check(await cdp.evaluate("new Promise(resolve=>chrome.settingsPrivate.setPref('session.restore_on_startup',5,'',resolve))"),'New tab setting rejected');
          } finally { cdp.close(); }
        }
      });
    }
    await launch([],async port => {
      await until('Only one new tab after changing the setting',async () => {
        const tabs=await inspectTabs(port);
        return tabs?.length===1 && tabs[0].active && ['chrome://newtab/',shellOrigin+'/newtab.html'].includes(tabs[0].url);
      },15000);
      report.checks.newTab=true;
    });
    report.status='passed';
  } catch (e) { report.failure=e.message; }
  finally {
    await new Promise(resolve=>{server.close(resolve); server.closeAllConnections?.();});
    const actual=fs.realpathSync(profile);
    if (clean && actual===profile && path.dirname(actual)===root && /^startup-pages-live-[a-z0-9]+$/i.test(path.basename(actual)) && !fs.lstatSync(actual).isSymbolicLink()) fs.rmSync(actual,{recursive:true});
  }
  const reportFile=path.join(root,'startup-pages-live-'+report.startedAt.replace(/[:.]/g,'-')+'.json');
  fs.writeFileSync(reportFile,JSON.stringify(report,null,2)+'\n');
  console.log(report.status.toUpperCase(),path.relative(project,reportFile),report.failure||'');
  if (report.status!=='passed') process.exitCode=1;
}
main().catch(error=>{console.error(error.message);process.exitCode=1;});
