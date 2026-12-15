'use strict';
// Manual, real-account UI check. No credentials, callbacks or tokens are read.
// Only the explicitly started Naru debug process and its loopback CDP are used.
const fs = require('node:fs');
const path = require('node:path');
const net = require('node:net');
const { spawn, spawnSync } = require('node:child_process');
const { Cdp, until } = require('./native-smoke.cjs');
const project = path.resolve(__dirname, '..');
const recordPath = path.join(project, '.tools', 'ai-live-check.json');
const command = process.argv[2] || 'status';
async function ports() {
  for (let i=0;i<30;i++) {
    const base=20000+Math.floor(Math.random()*30000), opened=[];
    try {
      for (const port of [base,base+1]) { const s=net.createServer(); opened.push(s); await new Promise((ok,no)=>{s.once('error',no);s.listen(port,'127.0.0.1',ok);}); }
      return [base,base+1];
    } catch {} finally { await Promise.all(opened.map(s=>new Promise(ok=>s.close(ok)))); }
  }
  throw Error('No free port pair');
}
function verify(record) {
  const script='$p=Get-Process -Id ([int]$env:NARU_VERIFY_PID) -ErrorAction Stop; if($p.Path -ine $env:NARU_VERIFY_EXE){throw "Unexpected process"}; $p.StartTime.ToUniversalTime().Ticks.ToString()';
  const r=spawnSync('powershell.exe',['-NoProfile','-NonInteractive','-Command',script],{encoding:'utf8',windowsHide:true,timeout:5000,env:{...process.env,NARU_VERIFY_PID:String(record.pid),NARU_VERIFY_EXE:record.app}});
  if(r.status!==0) throw Error('The owned Naru process is no longer running');
  const ticks=r.stdout.trim(); if(record.ticks && ticks!==record.ticks) throw Error('Process identity changed'); return ticks;
}
async function main() {
  let record, ownedExit;
  if(command==='start') {
    if(fs.existsSync(recordPath)) { try { verify(JSON.parse(fs.readFileSync(recordPath))); throw Error('Live check already running'); } catch(e) { if(e.message==='Live check already running') throw e; } }
    const app=path.join(project,'target','debug','naru-browser.exe'), profile=path.join(project,'profile');
    const pair=await ports();
    const child=spawn(app,['--profile',profile],{cwd:project,windowsHide:true,stdio:'ignore',env:{...process.env,NARU_TEST_CDP_PORT:String(pair[0])}});
    ownedExit=new Promise((resolve,reject)=>{child.once('error',reject);child.once('close',(code,signal)=>resolve({code,signal}));});
    record={pid:child.pid,app,profile,ports:pair};
    record.ticks=await until('owned process identity',()=>verify(record),10000);
    fs.writeFileSync(recordPath,JSON.stringify(record,null,2));
  } else { record=JSON.parse(fs.readFileSync(recordPath)); verify(record); }
  if(command==='close') {
    const r=spawnSync('powershell.exe',['-NoProfile','-NonInteractive','-Command',`$p=Get-Process -Id ${record.pid} -ErrorAction Stop; $p.CloseMainWindow()`],{encoding:'utf8',windowsHide:true,timeout:5000});
    if(r.status!==0 || !r.stdout.includes('True')) throw Error('Close was not accepted'); console.log('Normal close requested'); return;
  }
  const shell=await until('owned shell',async()=>{
    const response=await fetch(`http://127.0.0.1:${record.ports[0]}/json/list`,{signal:AbortSignal.timeout(1000)});
    const target=(await response.json()).find(t=>t.type==='page'&&t.url==='https://naru.localhost/shell');
    return target && await Cdp.connect(target,record.ports);
  },15000);
  await until('owned shell document ready', () => shell.evaluate("document.readyState === 'complete' && !!document.getElementById('ai-panel') && !!document.getElementById('ai-error')"), 15000);
  try {
    if(command !== 'start' && await shell.evaluate("document.getElementById('ai-panel').hidden")) await shell.click('#feature-ai');
    if(command==='connect-openai') await shell.click('#ai-connect');
    else if(command==='connect-claude') await shell.click('#ai-connect-claude');
    else if(command==='cancel-login') await shell.click('#ai-cancel-login');
    else if(command==='select-claude' || command==='select-openai') {
      const provider=command==='select-claude'?'claude-code':'openai-codex';
      await shell.evaluate(`(()=>{const select=document.getElementById('ai-provider');if(select.disabled)throw Error('Provider selector is disabled');select.value=${JSON.stringify(provider)};select.dispatchEvent(new Event('change',{bubbles:true}));})()`);
    }
    else if(command==='send') {
      await shell.fill('#ai-prompt','연결 확인용입니다. 다른 작업 없이 한국어로 짧게 “나루 연결 확인”이라고만 답해주세요.');
      await shell.click('#ai-send');
    } else if(!['start','status'].includes(command)) throw Error('Unknown command');
    console.log(JSON.stringify(await shell.evaluate(`({openai:document.getElementById('ai-openai-status').textContent,claude:document.getElementById('ai-claude-status').textContent,provider:document.getElementById('ai-provider').value,models:[...document.getElementById('ai-model').options].map(o=>({id:o.value,name:o.textContent})),loginBusy:!document.getElementById('ai-login').hidden,error:document.getElementById('ai-error').textContent,running:!document.getElementById('ai-cancel').hidden,messages:[...document.querySelectorAll('#ai-messages .message-text')].map(e=>e.textContent)})`),null,2));
  } finally { shell.close(); }
  if(ownedExit) console.log(JSON.stringify({processExit:await ownedExit}));
}
main().catch(error=>{console.error(error.message);process.exitCode=1;});
