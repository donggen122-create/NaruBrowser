'use strict';

const fs = require('node:fs');
const http = require('node:http');
const path = require('node:path');
const {once} = require('node:events');
const H = require('./cef-cdp.cjs');
const {check, until} = H;

module.exports = async function sitePasswords({settings, port, restart, fixtureRoot, nativeMenuAction, clients, report}) {
  let submissions = 0;
  const server = http.createServer((request,response) => {
    if (request.method === 'POST') { submissions++; response.writeHead(405); response.end(); return; }
    response.setHeader('content-type','text/html; charset=utf-8');
    response.end('<!doctype html><title>Fixture login</title><form method="post"><label>Username<input name="user" autocomplete="username"></label><label>Password<input type="password" name="pass" autocomplete="current-password"></label><button>Sign in</button></form>');
  });
  server.listen(0,'127.0.0.1');
  await once(server,'listening');
  const origin = 'http://127.0.0.1:' + server.address().port;
  const differentHost = 'http://localhost:' + server.address().port;
  const csv = path.join(fixtureRoot,'fixture-site-logins.csv');
  fs.writeFileSync(csv, 'name,url,username,password\r\nFixture,' + origin + '/login,fixture-user,fixture-value\r\n',{flag:'wx'});
  const attach = async (predicate,label) => {
    const page = (await H.attach(port,predicate,label)).cdp;
    clients.push(page);
    return page;
  };
  const login = async url => {
    const opened = await H.openTab(port,url);
    const page = await attach(t=>t.id===opened.id,'Isolated login form');
    await until('Login fields available',()=>page.evaluate("!!document.querySelector('input[autocomplete=current-password]')"));
    return page;
  };
  // Observe only the autofill state on this synthetic form. Password values never leave the page.
  const fillState = page => page.evaluate(`(() => {
    const user = document.querySelector('input[name=user]'), pass = document.querySelector('input[name=pass]');
    return {userMatches:user.value==='fixture-user', userFilled:user.matches(':-webkit-autofill'),
      passFilled:pass.matches(':-webkit-autofill'), empty:user.value==='' && pass.value===''};
  })()`);
  try {
    const nav = 'a[href="#browser-data"]';
    await until('Browser data settings loaded',()=>settings.evaluate('!!document.querySelector('+JSON.stringify(nav)+')'));
    await settings.click(nav);
    await settings.click('#password-csv-import');
    const manager = await attach(t=>t.url==='chrome://password-manager/settings','Password importer');
    const find = selector => `(() => { const roots=[document]; for (const root of roots) {
      for (const el of root.querySelectorAll('*')) { if (el.shadowRoot) roots.push(el.shadowRoot);
        if (el.matches(${JSON.stringify(selector)}) && el.getClientRects().length) return el; }
      } })()`;
    const point = await until('Visible CSV file selector',()=>manager.evaluate(`(() => {
      const el=${find('#selectFileButtonLinkRow')}; if(!el) return false; el.scrollIntoView({block:'center'});
      const r=el.getBoundingClientRect(); return {x:r.x+r.width/2,y:r.y+r.height/2};
    })()`));
    for (const type of ['mousePressed','mouseReleased']) {
      await manager.send('Input.dispatchMouseEvent',{type,...point,button:'left',buttons:type==='mousePressed'?1:0,clickCount:1});
    }
    check(await nativeMenuAction(manager,'ImportLoginCsvFixture') === 'invoked','Could not choose the isolated password CSV');
    await until('Password import result dialog',()=>manager.evaluate(`Boolean(${find('cr-dialog[open], dialog[open]')})`),15_000);
    await settings.send('Page.bringToFront');
    await settings.click('#site-passwords');
    const list = await attach(t=>t.url==='chrome://password-manager/passwords','Site password list');
    await until('Imported loopback site listed',()=>list.evaluate(`(() => {
      const roots=[document]; for(const root of roots) {
        for(const el of root.querySelectorAll('*')) {
          if(el.shadowRoot) roots.push(el.shadowRoot);
          if(el.children.length===0 && el.getClientRects().length && el.textContent.trim().includes('127.0.0.1')) return true;
        }
      } return false;
    })()`),15_000);
    port = await restart();
    const same = await login(origin+'/login');
    await same.click('input[name=user]');
    await until('Matching login filled by the browser',async()=>{
      const filled = await fillState(same);
      return filled.userMatches && filled.passFilled;
    },12_000);
    const other = await login(differentHost+'/login');
    await other.click('input[name=user]');
    const observeUntil = Date.now() + 1500;
    do {
      const untouched = await fillState(other);
      check(untouched.empty && !untouched.passFilled, 'Autofill crossed sites');
      await H.delay(150);
    } while (Date.now() < observeUntil);
    check(submissions === 0,'The browser submitted a fixture login');
    report.sitePasswords={nativeImport:true, importedSites:1, browserRestarted:true, matchingSiteAutofill:true, otherHostLeftEmpty:true, submissions};
  } finally {
    server.closeAllConnections();
    await new Promise(resolve=>server.close(resolve));
  }
};
