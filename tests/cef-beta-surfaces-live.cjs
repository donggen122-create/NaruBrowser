'use strict';

// node tests/cef-beta-surfaces-live.cjs [--bundle <debug bundle dir>] [--only=welcome,remote]
// Hidden CEF with fresh profiles. Device fixtures listen only on loopback.
const fs = require('node:fs');
const http = require('node:http');
const path = require('node:path');
const H = require('./helpers/cef-cdp.cjs');
const A = require('./cef-page-actions-live.cjs');

const { check, until } = H;
const PAGE = (name) => new URL(name + '.html', A.CONVERSATION).href;
const DEVICE_TOKEN = 'smoke-device.' + 'A'.repeat(43);
const ACCOUNT = 'smoke-account';
const BOOKMARK = 'smoke-bookmark';
const BOOKMARK_TITLE = 'CEF beta fixture bookmark';
const ROUTE_ROOT = '/v1/accounts/' + ACCOUNT;
const ROLE = (name) => '[data-role="' + name + '"]';
const NEW_TAB_TARGETS = new Set([PAGE('newtab'), 'chrome://newtab/', 'chrome://new-tab-page/', 'chrome://new-tab-page-third-party/']);
const STEPS = {
  bookmarkrepair: 'bookmarkRepair', browserimport: 'combinedBrowserImport', tabbookmark: 'sidebarBookmark', installedhistory: 'installedHistory', historyimportpages: 'historyImportPages', askhandoff: 'newtabAskHandoff', pageprint: 'nativePagePrint', draftreload: 'conversationDraftReload', panelreceipt: 'panelDraftReceipt', draftswitch: 'conversationDraftSwitch', routinecli: 'developerRoutineCli', monthend: 'monthEndRoutine', safariimport: 'safariBookmarkImport', restoremember: 'restoreClosedWindowMember', memorysaver: 'memorySaver', autosync: 'autoSync', savedcredential: 'savedSyncCredential', groupfollow: 'groupFollow', bookmarkpublish: 'bookmarkPublish', bookmarkfollow: 'bookmarkFollow', syncchanges: 'syncChanges', shortcutoutbox: 'shortcutOutbox', groupoutbox: 'groupOutbox', bookmarkoutbox: 'bookmarkOutbox', accountrecovery: 'accountRecovery', accountsetup: 'firstAccountSetup', deviceowner: 'deviceOwnerManagement', sitepasswords: 'sitePasswords', vaultbackup: 'vaultBackup', vaultgen: 'vaultGeneratedEntry', vaulttotp: 'vaultTotp', sitedata: 'siteData', sitedataonexit: 'siteDataOnExit', enginechoice: 'searchEngineChoice', passwordgen: 'passwordGenerator', startlinks: 'newtabShortcuts', groupsync: 'savedGroupTransfer', shortcutsync: 'shortcutTransfer', historyfile: 'historyFileImport', savedgroups: 'savedTabGroups', savedconnection: 'savedBookmarkConnection', toolbarpin: 'toolbarPin', settingssearch: 'settingsSearch', profilecli: 'developerProfileCli', sessioncli: 'developerSessionCli', downloadold: 'olderDownloadRecords', downloadsave: 'saveAsDownload', downloadrecords: 'completedDownloadRecords', folderrecord: 'downloadFolderLink', linkprofile: 'windowsLinkProfile', cloudcopies: 'cloudBookmarkCopies', installedmarks: 'installedBookmarks', filterfile: 'privacyFilterFile', filtersub: 'filterSubscription', usagereport: 'localTokenUsage', startsuggest: 'startAddressSuggestions', removedsuggest: 'removedStartSuggestions', bookmarksuggest: 'changedStartBookmarks', backgrounddownload: 'backgroundDownload', resumequeue: 'resumableDownloadQueue', resumequeuerestart: 'resumableDownloadRestart', queue: 'activeDownloadQueue', historymore: 'historyNextPage', previewpip: 'tabPreviewPip', autopip: 'automaticPipPermission', bookmarkwindow: 'bookmarkWindowTabs', pagepng: 'pageScreenshot', memoryfile: 'memoryFileImport', restorechat: 'archivedChatRestore', paneltabs: 'panelTabChange', folderdialog: 'bookmarkFolderDialog', folderprofile: 'bookmarkProfileFolder', firefoxprofile: 'firefoxProfileFolder', fileinput: 'newTabLocalDocument', clearrange: 'deleteHistoryRange', projectlook: 'projectAppearance', tabchanges: 'liveTabSearch', minichat: 'miniChat', projectarchive: 'projectArchive', webarchive: 'localWebArchive', pagefind: 'nativePageFind', readinglist: 'readingList', sitepermissions: 'sitePermissions', bookmarkchanges: 'liveBookmarkSearch', bookmarkedit: 'editSearchBookmark', importparent: 'bookmarkImportParent', startuplog: 'startupLog', fullscreen: 'windowFullscreen', lastkey: 'previousTabCommand', localpdf: 'localPdfViewer', deletehistory: 'deleteHistoryUrl', groupselection: 'groupSelectedTabs', lasttab: 'lastTab', memoryfind: 'memorySearch', folderexport: 'folderExport', folderwindow: 'openBookmarkFolderWindow', pagepdf: 'pagePdf', firefoximport: 'firefoxImport', audio: 'tabAudio', newtabidle: 'newtabIdle', webapps: 'webAppManager', translationmenu: 'translationMenu', selectiontranslate: 'selectionTranslation', appinstall: 'installableSite', applaunch: 'installedWebApp', streampreview: 'pickedTabPreview', extfind: 'extensionSearch', websearch: 'defaultWebSearch', draft: 'draftPreview', closedwindow: 'findClosedWindow', closedfind: 'findClosedTab', skillmention: 'skillMention', about: 'buildInfo', drag: 'dragTabs', privacyfilter: 'privacyFilter', projectskills: 'projectSkills', split: 'splitView', extensions: 'extensionManager', topsites: 'topSites', historyremoval: 'historyRemovalAcrossViews', movewindow: 'moveWindow', keyfind: 'searchShortcut', discard: 'discardTab', chats: 'findChatTitle', rename: 'renameProfile', visits: 'historyVisits', nativeprefs: 'nativeSettings', zoom: 'tabZoom', prefs: 'newtabPreferences', find: 'localSearch', findmore: 'localSearchExpansion', tidy: 'tidyTabs', restore: 'restoreClosed', transfer: 'bookmarkTransfer', profiles: 'profileManager', groups: 'tabGroups', private: 'privateWindow', appearance: 'appearance', tabactions: 'tabActions', shortcut: 'sidebarShortcut', welcome: 'welcome', sidebar: 'sidebarAndDictation', bookmark: 'bookmarkDeviceBridge',
  remote: 'remoteTaskDeviceBridge', vault: 'vaultList', terminal: 'terminalUi', guards: 'restrictedRoutesRejectOtherPage',
  episodicmemory: 'episodicMemory', memoryconsolidation: 'memoryConsolidation', semanticrecall: 'semanticRecall',
  frequentsites: 'newtabFrequentSites', devicelink: 'deviceSharedLink', memorysync: 'memorySync', contextactivity: 'contextActivity',
};

async function startFixture(withDownloadRecovery, withBackgroundDownload, withFrequentSites) {
  const background = {bytes:Buffer.alloc(withBackgroundDownload ? 4 * 1024 * 1024 : 0), sent:0, ranges:[]};
  for (let i=0; i<background.bytes.length; i++) background.bytes[i] = (i*17 + Math.floor(i/887)) % 251;
  const recover = {ready:false, lastRequestAt:0, offsets:[], bytes:Buffer.alloc(withDownloadRecovery ? 1024*1024 : 0)};
  for(let i=0;i<recover.bytes.length;i++) recover.bytes[i]=(i*13+Math.floor(i/997))%251;
  const calls = { bookmarkRead: 0, taskClaim: 0, unexpected: 0 };
  const server = http.createServer((request, response) => {
    request.resume();
    if (withFrequentSites && request.url === '/') {
      response.writeHead(200, {'content-type':'text/html; charset=utf-8'}).end('<title>Frequent site fixture</title>');
      return;
    }
    if (withBackgroundDownload && request.url === '/background/sample.dat') {
      const size=background.bytes.length;
      const range=request.headers.range && /^bytes=(\d+)-(\d*)$/.exec(request.headers.range);
      let start=range ? Number(range[1]) : 0;
      const last=range && range[2] ? Math.min(size-1,Number(range[2])) : size-1;
      if (start >= size || last < start) { response.writeHead(416,{'Content-Range':'bytes */'+size}).end(); return; }
      const headers={'Content-Length':last-start+1,'Accept-Ranges':'bytes','Content-Type':'application/octet-stream',
        'ETag':'"naru-background-test"','Last-Modified':'Tue, 17 Nov 2026 10:00:00 GMT'};
      if (range) headers['Content-Range']='bytes '+start+'-'+last+'/'+size;
      response.writeHead(range ? 206 : 200,headers);
      if (request.method === 'HEAD') { response.end(); return; }
      background.ranges.push(start);
      const timer=setInterval(() => {
        const end=Math.min(last+1,start+32768);
        response.write(background.bytes.subarray(start,end)); background.sent+=end-start; start=end;
        if (start>last) { clearInterval(timer); response.end(); }
      },100);
      response.on('close',()=>clearInterval(timer));
      return;
    }
    if (withDownloadRecovery && request.url?.split('?')[0] === '/queue-fixture/recover.bin') {
      const sample = recover.bytes;
      const match = /^bytes=(\d+)-$/.exec(request.headers.range || '');
      const offset = match ? Number(match[1]) : 0;
      recover.offsets.push(offset);
      recover.lastRequestAt = Date.now();
      if (!Number.isSafeInteger(offset) || offset >= sample.length) { response.writeHead(416).end(); return; }
      const headers = {'Content-Type':'application/octet-stream','Content-Disposition':'attachment; filename="recover.bin"',
        'Content-Length':sample.length-offset,'Accept-Ranges':'bytes', ETag:'"recover-24"','Last-Modified':'Mon, 16 Nov 2026 12:00:00 GMT'};
      if (offset) headers['Content-Range'] = 'bytes ' + offset + '-' + (sample.length-1) + '/' + sample.length;
      response.writeHead(offset ? 206 : 200,headers);
      if (recover.ready) { response.end(sample.subarray(offset)); return; }
      if (!offset) response.write(sample.subarray(0,512*1024));
      response.flushHeaders();
      const interrupt = setTimeout(() => response.destroy(),550);
      response.on('close', () => clearTimeout(interrupt));
      return;
    }
    if (request.url === '/queue-fixture/slow.bin') {
      const total = 8 * 1024 * 1024;
      const start = Number(/^bytes=(\d+)-$/.exec(request.headers.range || '')?.[1] || 0);
      if (!Number.isSafeInteger(start) || start >= total) { response.writeHead(416).end(); return; }
      const headers = {'Content-Type':'application/octet-stream','Accept-Ranges':'bytes',
        'Content-Length':total-start,'Content-Disposition':'attachment; filename="queue-sample.bin"', ETag:'"naru-download-fixture"'};
      if (start) headers['Content-Range'] = 'bytes ' + start + '-' + (total-1) + '/' + total;
      response.writeHead(start ? 206 : 200,headers);
      const block = Buffer.alloc(32*1024,90);
      let sent = start;
      const part = () => {
        const count = Math.min(block.length,total-sent);
        response.write(block.subarray(0,count)); sent += count;
        if (sent === total) response.end();
      };
      const timer = setInterval(part,140);
      response.on('close', () => clearInterval(timer));
      part();
      return;
    }
    if (request.url === '/download-session/start') {
      response.writeHead(200, {'Content-Type':'text/html', 'Set-Cookie':'naru_download_fixture=member; HttpOnly; SameSite=Lax; Path=/download-session/'});
      response.end('<!doctype html><title>Fixture member area</title>');
      return;
    }
    if (request.url?.split('?')[0] === '/download-session/report.txt') {
      if (!(request.headers.cookie || '').split(/;\s*/).includes('naru_download_fixture=member')) {
        calls.downloadDenied = (calls.downloadDenied || 0) + 1;
        response.writeHead(403).end(); return;
      }
      calls.downloadAuthorized = (calls.downloadAuthorized || 0) + 1;
      response.writeHead(200, {'Content-Type':'text/plain','Cache-Control':'no-store','Content-Disposition':'attachment; filename="naru-saveas-fixture.txt"'});
      response.end('Naru member download fixture\n');
      return;
    }
    if (request.url === '/finished-downloads/naru-receipt-2026.html' || request.url === '/finished-downloads/naru-keep-2026.html' || request.url === '/finished-downloads/archive-note.txt') {
      const name = request.url.split('/').pop();
      response.writeHead(200, {'Content-Type':'application/octet-stream','Content-Disposition':'attachment; filename="'+name+'"'});
      response.end('Naru fixture '+name);
      return;
    }
    if (request.url === '/language-sample') {
      response.writeHead(200,{'content-type':'text/html; charset=utf-8','content-language':'fr'});
      response.end('<!doctype html><html lang="fr"><title>Lecture</title><h1>Le jardin botanique</h1><p>' +
        'Au printemps, les visiteurs parcourent le jardin pour observer les fleurs et les oiseaux. Les jardiniers ouvrent les portes le matin. '.repeat(8) +
        '</p></html>');
      return;
    }
    if (request.url === '/archive-sample' || request.url === '/archive-style.css') {
      if (request.url.endsWith('.css')) {
        calls.archiveStyles=(calls.archiveStyles||0)+1;
        response.writeHead(200,{'content-type':'text/css','cache-control':'no-store'});
        response.end('h1{color:rgb(51,153,102)}');
      } else {
        response.writeHead(200,{'content-type':'text/html; charset=utf-8','cache-control':'no-store'});
        response.end('<!doctype html><title>Web archive</title><link rel="stylesheet" href="/archive-style.css"><h1>나루 웹 보관 문서</h1>');
      }
      return;
    }
    if (request.url === '/native-find') {
      response.writeHead(200,{'content-type':'text/html; charset=utf-8'});
      response.end('<!doctype html><title>문서 찾기</title><p>NaruFindToken 첫 번째 문단</p><p>NaruFindToken 두 번째 문단</p>');
      return;
    }
    if (request.url === '/selected-text') {
      response.writeHead(200,{'content-type':'text/html; charset=utf-8'});
      response.end('<!doctype html><title>Selection fixture</title><p id="original">Original paragraph for translation.</p><p id="second">Unrelated paragraph.</p>');
      return;
    }
    if (request.url === '/screenshot-sample') {
      response.writeHead(200,{'content-type':'text/html; charset=utf-8'});
      response.end('<!doctype html><title>PNG sample</title><style>body{margin:0;height:220vh;background:linear-gradient(to bottom,rgb(38,127,102) 0 100vh,orange 100vh)}</style>');
      return;
    }
    if (request.url === '/pdf-view-fixture') {
      response.writeHead(200,{'content-type':'text/html; charset=utf-8'});
      response.end('<!doctype html><title>Fixture PDF</title><style>@page{size:6in 8in;margin:0}html,body{background:rgb(51,153,102);print-color-adjust:exact;margin:0;height:100%}</style><h1>Naru local PDF</h1>');
      return;
    }
    if (request.url === '/pdf-sample' || request.url === '/pdf-sample?cancel') {
      response.writeHead(200,{'content-type':'text/html; charset=utf-8'});
      response.end('<!doctype html><title>Sample report</title><h1>Naru PDF fixture</h1>');
      return;
    }
    if (request.url === '/preview/second') {
      response.writeHead(200,{'content-type':'text/html; charset=utf-8'});
      response.end('<!doctype html><title>Naru restore-b</title><body style="background:#def">Second preview source');
      return;
    }
    if (request.url === '/pwa/') {
      response.writeHead(200,{'content-type':'text/html; charset=utf-8'});
      response.end('<!doctype html><html lang="en"><head><link rel="manifest" href="/pwa/manifest.json"><title>Naru fixture app</title></head><body><h1>Naru fixture app</h1><p>Offline installation dialog fixture.</p><script>navigator.serviceWorker.register("/pwa/sw.js")</script></body></html>');
      return;
    }
    if (request.url === '/pwa/manifest.json') {
      response.writeHead(200,{'content-type':'application/manifest+json'});
      response.end(JSON.stringify({id:'/pwa/',name:'Naru fixture app',short_name:'Naru fixture',start_url:'/pwa/',scope:'/pwa/',display:'standalone',icons:[{src:'/pwa/icon.png',sizes:'192x192',type:'image/png'}]}));
      return;
    }
    if (request.url === '/pwa/icon.png') {
      response.writeHead(200,{'content-type':'image/png'});
      response.end(fs.readFileSync(path.join(__dirname,'fixtures','naru-pwa-192.png')));
      return;
    }
    if (request.url === '/pwa/sw.js') {
      response.writeHead(200,{'content-type':'application/javascript'});
      response.end("self.addEventListener('install',()=>self.skipWaiting());self.addEventListener('activate',e=>e.waitUntil(self.clients.claim()));self.addEventListener('fetch',e=>e.respondWith(fetch(e.request)))");
      return;
    }
    if (request.url.startsWith('/search-engine-result?')) {
      response.writeHead(200, {'content-type':'text/html; charset=utf-8','cache-control':'no-store'});
      response.end('<!doctype html><title>Naru search engine fixture</title>');
      return;
    }
    if (request.url === '/privacy-origin') {
      response.writeHead(200, {'content-type':'text/html; charset=utf-8','cache-control':'no-store'});
      response.end('<!doctype html><title>Naru privacy origin</title>');
      return;
    }
    if (request.url.startsWith('/privacy-pixel?')) {
      calls.privacyPixel = (calls.privacyPixel || 0) + 1;
      response.writeHead(200,{'content-type':'image/gif','cache-control':'no-store'});
      response.end(Buffer.from('R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw==','base64'));
      return;
    }
    if (request.url.startsWith('/private-window-fixture?')) {
      response.writeHead(200, { 'content-type': 'text/html; charset=utf-8', 'cache-control': 'no-store' });
      response.end('<!doctype html><title>Naru local window test</title>');
      return;
    }
    if (request.url.startsWith('/context-activity-fixture/')) {
      response.writeHead(200, { 'content-type': 'text/html; charset=utf-8', 'cache-control': 'no-store' });
      response.end('<!doctype html><title>Naru activity fixture</title><p>Loopback activity fixture</p>');
      return;
    }
    const sample = /^\/native-tabs\/(split-view|discard|audio|history-day|zoom|find-local|find-local-saved|tidy-a|tidy-b|restore-tab|restore-a|restore-b|freshnote48)$/.exec(request.url);
    if (sample) {
      response.writeHead(200, { 'content-type': 'text/html; charset=utf-8', 'cache-control': 'no-store' });
      const next = sample[1] === 'restore-b' ? 'restore-tab#picked' : sample[1] === 'restore-tab' ? 'restore-b#after' : '';
      const link = next ? '<a id="restore-next" href="/native-tabs/' + next + '">다음 페이지</a>' : '';
      response.end('<!doctype html><title>Naru ' + sample[1] + '</title>' + link);
      return;
    }
    if (request.url === '/favicon.ico') { response.writeHead(204).end(); return; }
    if (request.headers.authorization === 'Bearer ' + DEVICE_TOKEN) {
      if (request.method === 'GET' && request.url === ROUTE_ROOT + '/objects/' + BOOKMARK) {
        calls.bookmarkRead += 1;
        response.writeHead(200, { 'content-type': 'application/json' });
        response.end(JSON.stringify({
          id: BOOKMARK, version: 1, deleted: false,
          value: { kind: 'naru_bookmark_v1', title: BOOKMARK_TITLE, url: 'http://127.0.0.1/fixture-bookmark' },
        }));
        return;
      }
      if (request.method === 'POST' && request.url === ROUTE_ROOT + '/commands/claim') {
        calls.taskClaim += 1;
        response.writeHead(204).end();
        return;
      }
    }
    calls.unexpected += 1;
    response.writeHead(400).end();
  });
  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', resolve);
  });
  return {
    calls, recover, background,
    endpoint: 'http://127.0.0.1:' + server.address().port,
    stop: () => new Promise((resolve) => { server.close(resolve); server.closeAllConnections(); }),
  };
}

async function visible(page, selector) {
  return page.evaluate(`Boolean(document.querySelector(${JSON.stringify(selector)})?.getClientRects().length)`);
}

async function fill(page, values) {
  await page.evaluate(`(() => {
    for (const [id, value] of Object.entries(${JSON.stringify(values)})) {
      const field = document.getElementById(id);
      if (!field) throw new Error('Missing fixture form field: ' + id);
      field.value = value;
      field.dispatchEvent(new Event(field.tagName === 'SELECT' ? 'change' : 'input', { bubbles: true }));
    }
  })()`);
}

function safeText(value) {
  return String(value ?? '').replace(/(?:smoke-device\.)?A{43}/g, '[fixture token]').slice(0, 300);
}

function failure(error) {
  return safeText(String(error?.message ?? error).split(/[\r\n]/, 1)[0]);
}

async function cleanupProfile(root, profile) {
  const real = fs.realpathSync(profile);
  const parent = fs.realpathSync(root);
  if (!/^cef-beta-surfaces-[a-z0-9]+$/i.test(path.basename(real)) ||
      path.dirname(real).toLowerCase() !== parent.toLowerCase() || fs.lstatSync(profile).isSymbolicLink()) return false;
  fs.rmSync(real, { recursive: true, force: true, maxRetries: 4, retryDelay: 200 });
  return !fs.existsSync(real);
}

async function run(bundle, root, report, selected) {
  let child;
  let port;
  let profile;
  let fixtureRoot;
  let backgroundClean = true;
  let pdfOutput, verifiedPdf, pngOutput, verifiedPng, archiveOutput;
  let fixture;
  let exit;
  const clients = [];
  const attachedPages = new Map();
  const page = async (name, open = true) => {
    const opened = open ? await H.openTab(port, PAGE(name)) : null;
    const matches = (target) => (!opened || opened.id === target.id) &&
      (name === 'newtab' ? NEW_TAB_TARGETS.has(target.url) : target.url.split(/[?#]/,1)[0] === PAGE(name));
    const attached = await H.attach(port, matches, name + ' page');
    clients.push(attached.cdp);
    attachedPages.set(name, attached.cdp);
    return attached.cdp;
  };
  let historySourceSnapshot;
  let fixtureBrowserPid;
  const nativeMenuAction = async (web, action, rightClick = false) => {
    if (!fixtureBrowserPid) {
      const metadata = await (await fetch('http://127.0.0.1:' + port + '/json/version')).json();
      const browser = await H.Cdp.connect(metadata.webSocketDebuggerUrl, port);
      clients.push(browser);
      fixtureBrowserPid = (await browser.send('SystemInfo.getProcessInfo')).processInfo.find(p => p.type.toLowerCase() === 'browser')?.id;
      check(Number.isInteger(fixtureBrowserPid),'Fixture browser PID missing');
    }
    if (rightClick) {
      for (const type of ['mousePressed','mouseReleased']) {
        await web.send('Input.dispatchMouseEvent',{type,x:35,y:145,button:'right',buttons:type === 'mousePressed' ? 2 : 0,clickCount:1});
      }
    }
    const out = path.join(fixtureRoot,'native-'+action+'.txt');
    if (fs.existsSync(out)) fs.unlinkSync(out);
    const ps = path.join(process.env.SystemRoot,'System32','WindowsPowerShell','v1.0','powershell.exe');
    const choice = action === 'ExtensionPermission' ? ['-AllowFixtureExtension'] : ['-Action',action];
    const args = ['-NoProfile','-NonInteractive','-ExecutionPolicy','Bypass','-File',path.join(__dirname,'helpers','invoke-split-menu.ps1'),
      '-BrowserProcess',String(fixtureBrowserPid),'-OutputPath',out,...choice];
    const launch = require('node:util').promisify(require('node:child_process').execFile);
    await launch(ps,['-NoProfile','-NonInteractive','-ExecutionPolicy','Bypass','-File',path.join(__dirname,'helpers','hidden-desktop.ps1'),
      '-Exe',ps,'-ArgumentsBase64',Buffer.from(JSON.stringify(args)).toString('base64')],{windowsHide:true,timeout:25000}).catch(() => {});
    return fs.existsSync(out) ? fs.readFileSync(out,'utf8') : 'No fixture UI result';
  };
  const describe = async (name) => {
    const result = {};
    try {
      result.targets = (await H.listTargets(port)).filter((target) => target.type === 'page').map((target) =>
        safeText(name === 'contextActivity' ? new URL(target.url).origin : target.url));
    } catch { /* The debug endpoint may have closed. */ }
    const pageName = ['welcome','localSearch','localSearchExpansion','findChatTitle','editSearchBookmark'].includes(name) ? 'newtab' : ['renameProfile','developerProfileCli'].includes(name) ? 'profiles' : name === 'remoteTaskDeviceBridge' ? 'remote-tasks' : null;
    const cdp = attachedPages.get(pageName);
    if (!cdp) return result;
    try {
      const state = await cdp.evaluate(`(() => {
        const portrait = (selector) => {
          const item = document.querySelector(selector);
          return item ? { text: item.textContent.trim(), visible: !!item.getBoundingClientRect().width && !!item.getBoundingClientRect().height, disabled: !!item.disabled } : null;
        };
        return {
          url: location.href, title: document.title, ready: document.readyState, visibility: document.visibilityState,
          heading: portrait('h1')?.text,
          controls: Object.fromEntries(${JSON.stringify(pageName === 'newtab' ? [
            ROLE('beta-welcome-connect'), ROLE('beta-account-status'), ROLE('local-search-toggle'), ROLE('local-search-status'), ROLE('local-search-error'), ROLE('local-search-panel'), ROLE('local-search-input'), ROLE('local-search-item'),
          ] : pageName === 'profiles' ? ['#profiles-items','#profiles-status','.profiles-rename-form','#profiles-add button'] : ['#connect', '#connected', '#received', '#error', '#token-label'])}.map(selector => [selector, portrait(selector)])),
        };
      })()`);
      result.page = JSON.parse(safeJson(state));
    } catch (error) {
      result.diagnosticFailure = failure(error);
    }
    return result;
  };
  const safeJson = (value) => JSON.stringify(value, (_key, entry) => typeof entry === 'string' ? safeText(entry) : entry);
  const step = async (name, fn, always = false) => {
    if (!always && !selected.has(name)) return;
    try {
      await fn();
      report.checks[name] = { ok: true };
    } catch (error) {
      report.checks[name] = { ok: false, failure: failure(error), ...(await describe(name)) };
    }
  };

  try {
    check(process.platform === 'win32', 'The hidden CEF test requires Windows');
    check(process.env.NARU_TEST_VISIBLE !== '1', 'This test requires the hidden desktop');
    const expectedRoot = path.resolve(__dirname,'..','.tools','smoke');
    check(fs.realpathSync(root).toLowerCase() === expectedRoot.toLowerCase(), 'Expected an isolated workspace smoke directory');
    const exe = fs.realpathSync(path.join(bundle, 'naru-cef.exe'));
    fixtureRoot = fs.mkdtempSync(path.join(root, 'cef-beta-surfaces-'));
    // Keep the named profile family (a sibling of the default profile) in the disposable fixture.
    profile = selected.has('developerProfileCli') || selected.has('profileManager') || selected.has('renameProfile') || selected.has('windowsLinkProfile') ||
      selected.has('deviceSharedLink') || selected.has('savedGroupTransfer') || selected.has('shortcutTransfer') || selected.has('memorySync') ? path.join(fixtureRoot, 'base-profile') : fixtureRoot;
    fs.mkdirSync(profile, {recursive:true});
    const recovering = selected.has('resumableDownloadQueue') || selected.has('resumableDownloadRestart');
    if (selected.has('activeDownloadQueue') || selected.has('completedDownloadRecords') || selected.has('downloadFolderLink') || selected.has('saveAsDownload') || selected.has('olderDownloadRecords') || recovering) {
      const folder = path.join(profile,'queue-test-downloads');
      fs.mkdirSync(folder);
      fs.mkdirSync(path.join(profile,'Default'));
      fs.writeFileSync(path.join(profile,'Default','Preferences'),JSON.stringify({download:{default_directory:folder,prompt_for_download:false},savefile:{default_directory:folder}}),{flag:'wx'});
    }
    const temp = path.join(profile, 'temp');
    fs.mkdirSync(temp);
    const env = { ...process.env, TEMP: temp, TMP: temp };
    for (const name of Object.keys(env)) {
      if (/^NARU_|^(OPENAI|ANTHROPIC|GEMINI|CODEX|CLAUDE)_API_KEY$/i.test(name)) delete env[name];
    }
    if (selected.has('windowsLinkProfile')) {
      const debug = path.resolve(__dirname,'..','target','cef','bundle','naru-cef');
      check(fs.realpathSync(debug) === path.dirname(exe),'Windows link preference test requires a disposable debug family');
      env.NARU_TEST_WINDOWS_LINK_FAMILY='current-profile';
    }
    if (selected.has('installedHistory')) {
      const debug = path.resolve(__dirname,'..','target','cef','bundle','naru-cef');
      check(fs.realpathSync(debug) === path.dirname(exe),'Installed history fixture requires the debug bundle');
      historySourceSnapshot = require('./helpers/cef-installed-history.cjs').setup(env, profile);
    }
    if (selected.has('installedBookmarks')) {
      const debug = path.resolve(__dirname,'..','target','cef','bundle','naru-cef');
      check(fs.realpathSync(debug) === path.dirname(exe),'Installed bookmarks fixture requires the debug bundle');
      env.NARU_TEST_BOOKMARK_ROOTS = path.join(profile,'synthetic-browser-roots');
      for (const [brand, profileName, title, url] of [
        [['Google','Chrome'],'Profile 2','안정 채널 자료','https://example.test/naru-stable'],
        [['Google','Chrome SxS'],'Profile 2','카나리아 채널 자료','https://example.test/naru-canary'],
        [['Chromium'],'Profile 2','Chromium의 한글 북마크','https://example.test/naru-imported'],
        [['Microsoft','Edge'],'Default','다른 프로필의 북마크','https://example.test/naru-skipped'],
      ]) {
        const p = path.join(env.NARU_TEST_BOOKMARK_ROOTS,'Local',...brand,'User Data',profileName);
        fs.mkdirSync(p,{recursive:true});
        const bookmark = {type:'url',name:title,url};
        const children = profileName === 'Default' ? [bookmark] : [
          {type:'folder',name:'가져올 자료',children:[bookmark]},
          {type:'folder',name:'보류할 자료',children:[{type:'url',name:'보류할 기사',url:'https://example.test/naru-later'}]},
          {type:'url',name:'분류 전 자료',url:'https://example.test/naru-loose'},
        ];
        fs.writeFileSync(path.join(p,'Bookmarks'),JSON.stringify({version:1,roots:{bookmark_bar:{type:'folder',name:'북마크',children}}}));
      }
    }
    if (selected.has('combinedBrowserImport')) {
      const debug = path.resolve(__dirname,'..','target','cef','bundle','naru-cef');
      check(fs.realpathSync(debug) === path.dirname(exe),'Browser import fixture requires the debug bundle');
      env.NARU_TEST_BOOKMARK_ROOTS ||= path.join(profile,'import-roots');
      env.NARU_HISTORY_TEST_LOCAL_APP_DATA ||= path.join(env.NARU_TEST_BOOKMARK_ROOTS,'Local');
      env.NARU_HISTORY_TEST_ROAMING_APP_DATA ||= path.join(env.NARU_TEST_BOOKMARK_ROOTS,'Roaming');
    }
    if (selected.has('backgroundDownload')) {
      const debug = path.resolve(__dirname,'..','target','cef','bundle','naru-cef');
      check(fs.realpathSync(debug) === path.dirname(exe), 'Background download fixture requires the debug bundle');
      env.NARU_TEST_PICK_FOLDER = path.join(profile,'export-destination');
      fs.mkdirSync(env.NARU_TEST_PICK_FOLDER);
    }
    if (selected.has('privateWindow')) env.NARU_C2_ADAPTER_TEST = '1';
    if (selected.has('pageScreenshot')) {
      const debug = path.resolve(__dirname,'..','target','cef','bundle','naru-cef');
      check(fs.realpathSync(debug) === path.dirname(exe),'Screenshot fixture requires the debug bundle');
      pngOutput = path.join(path.dirname(exe),path.basename(fixtureRoot) + '.png');
      check(!fs.existsSync(pngOutput),'Unexpected existing screenshot fixture');
      env.NARU_TEST_PNG_TARGET = pngOutput;
    }
    if (selected.has('localWebArchive')) {
      const debug = path.resolve(__dirname,'..','target','cef','bundle','naru-cef');
      check(fs.realpathSync(debug) === path.dirname(exe),'Web archive fixture requires the debug bundle');
      archiveOutput = path.join(debug,path.basename(fixtureRoot)+'-한글.mhtml');
      check(!fs.existsSync(archiveOutput),'Existing test archive');
      env.NARU_TEST_MHTML_TARGET = archiveOutput;
    }
    if (selected.has('pagePdf')) {
      const debug = path.resolve(__dirname,'..','target','cef','bundle','naru-cef');
      check(fs.realpathSync(debug) === path.dirname(exe),'PDF fixture requires the local debug bundle');
      pdfOutput = path.join(path.dirname(exe),path.basename(fixtureRoot) + '.pdf');
      check(!fs.existsSync(pdfOutput),'Unexpected existing PDF fixture');
      env.NARU_TEST_PDF_TARGET = pdfOutput;
    }
    if (selected.has('skillMention') || selected.has('selectionTranslation') || selected.has('miniChat')) {
      env.NARU_AGENT_RT = '1';
      env.NARU_TEST_CHAT_FIXTURE = 'echo';
    }
    if (selected.has('conversationDraftReload') || selected.has('panelDraftReceipt') || selected.has('panelTabChange') || selected.has('developerSessionCli') || selected.has('conversationDraftSwitch') || selected.has('monthEndRoutine') || selected.has('developerRoutineCli') || selected.has('episodicMemory') || selected.has('memoryConsolidation') || selected.has('semanticRecall') || selected.has('contextActivity')) {
      env.NARU_TEST_RT_FIXTURE = 'echo';
      env.NARU_TEST_CHAT_FIXTURE = 'echo';
    }
    if (selected.has('newtabAskHandoff')) {
      env.NARU_AGENT_LEGACY = '1';
      env.NARU_TEST_CHAT_FIXTURE = 'echo';
    }
    let fixtureExtension;
    if (selected.has('extensionSearch')) {
      fixtureExtension = path.join(fixtureRoot,'search-extension');
      fs.mkdirSync(fixtureExtension);
      fs.writeFileSync(path.join(fixtureExtension,'manifest.json'), JSON.stringify({manifest_version:3, name:'Naru fixture extension', description:'테스트 설명', version:'1.0'}));
    }
    fixture = await startFixture(recovering, selected.has('backgroundDownload'), selected.has('newtabFrequentSites'));
    port = await A.reservePort();
    const focusedUI = [...selected].every(name => ['privacyFilter','dragTabs','skillMention','buildInfo','draftPreview','pickedTabPreview','tabPreviewPip','installableSite','installedWebApp','selectionTranslation','translationMenu','webAppManager','pagePdf','pageScreenshot','localWebArchive','windowFullscreen','startupLog','nativePageFind','nativePagePrint','filterSubscription','readingList','sitePermissions','projectArchive','projectAppearance','resumableDownloadQueue','resumableDownloadRestart','backgroundDownload','activeDownloadQueue','historyNextPage','deleteHistoryRange','memoryFileImport','archivedChatRestore','panelDraftReceipt','panelTabChange','miniChat','splitView','episodicMemory','memoryConsolidation','semanticRecall'].includes(name));
    const initialPage = !focusedUI ? 'newtab' : selected.has('skillMention') || selected.has('dragTabs') || selected.has('draftPreview') || selected.has('pickedTabPreview') || selected.has('tabPreviewPip') || selected.has('selectionTranslation') ? 'conversation' : 'settings';
    const resolverRules = [];
    if (selected.has('privacyFilter') || selected.has('privacyFilterFile')) resolverRules.push('MAP source.naru-site.test 127.0.0.1','MAP pixel.naru-target.test 127.0.0.1');
    if (selected.has('siteData') || selected.has('siteDataOnExit')) resolverRules.push('MAP alpha.naru-data-one.test 127.0.0.1', 'MAP beta.naru-data-two.test 127.0.0.1');
    if (selected.has('translationMenu')) resolverRules.push('MAP read.naru-doc.test 127.0.0.1');
    if (selected.has('defaultWebSearch') || selected.has('searchEngineChoice') || selected.has('translationMenu') || selected.has('newTabLocalDocument')) resolverRules.push('MAP * ~NOTFOUND','EXCLUDE localhost');
    if (selected.has('searchEngineChoice')) resolverRules.push('EXCLUDE 127.0.0.1');
    const launch = async () => {
      child = H.spawnApp(exe, [
        ...(resolverRules.length ? ['--host-resolver-rules=' + resolverRules.join(', '),'--no-proxy-server'] : []),
        ...(recovering || selected.has('activeDownloadQueue') || selected.has('splitView') || selected.has('windowFullscreen') || selected.has('nativePageFind') || selected.has('readingList') || selected.has('extensionSearch') || selected.has('installableSite') || selected.has('installedWebApp') || selected.has('searchEngineChoice') || selected.has('translationMenu') || selected.has('pagePdf') || selected.has('pageScreenshot') ? ['--force-renderer-accessibility'] : []),
        ...(fixtureExtension ? ['--naru-extra-extensions=' + fixtureExtension] : []),
        ...(selected.has('pickedTabPreview') || selected.has('tabPreviewPip') ? ['--auto-select-tab-capture-source-by-title=Naru restore-b'] : []),
        '--profile=' + profile, '--naru-debug-port=' + port, '--url=' + (initialPage === 'newtab' ? 'chrome://newtab/' : PAGE(initialPage)), '--disable-background-networking',
      ], { cwd: path.dirname(exe), stdio: 'ignore', env });
      child.once('exit', (code) => { exit = { code }; });
      child.once('error', () => { exit = { code: null }; });
      await until('Debug endpoint', async () => {
        check(!exit, 'The hidden app exited during startup');
        const response = await fetch('http://127.0.0.1:' + port + '/json/version', { signal: AbortSignal.timeout(1000) });
        return response.ok;
      }, 30_000);
    };
    await launch();

    const restart = async (whileClosed) => {
      await H.browserClose(port);
      await until('Disposable browser closed before restart', () => exit, 20_000);
      check(exit.code === 0, 'Unexpected browser exit');
      for (const client of clients.splice(0)) client.close();
      attachedPages.clear();
      fixtureBrowserPid = undefined;
      if (whileClosed) await whileClosed();
      exit = undefined;
      port = await A.reservePort();
      await launch();
      return port;
    };

    await step('welcome', async () => {
      const start = await page('newtab', false);
      const cta = ROLE('beta-welcome-connect');
      await until('Fresh profile welcome CTA', () => visible(start, cta));
      await start.click(cta);
      await until('Welcome account setup', async () => {
        return (await start.evaluate('location.search + location.hash')) === '?beta-welcome=1#accounts' &&
          await visible(start, ROLE('beta-account-flow'));
      });
    });

    await step('sidebarShortcut', async () => {
      const settings = await page('settings');
      const selector = ROLE('open-panel-shortcut');
      await until('Sidebar shortcut control', () => visible(settings, selector));
      const commands = await settings.evaluate('(async () => (await chrome.commands.getAll()).map(({name,shortcut}) => ({name,shortcut})))()');
      const binding = commands.find(command => command.name === '_execute_action')?.shortcut;
      check(binding?.split('+').sort().join('+') === 'Alt+Shift+Y', 'Shortcut assignments: ' + JSON.stringify(commands));
      await until('Assigned shortcut label', () => settings.evaluate(
        `document.querySelector('${selector}')?.textContent.includes(${JSON.stringify(binding)})`));
      await settings.click(selector);
      await until('Native shortcuts editor', async () => (await H.listTargets(port))
        .some(target => target.type === 'page' && target.url === 'chrome://extensions/shortcuts'));
    });

    await step('privateWindow', async () => {
      const start = await page('newtab');
      const selector = ROLE('open-private-window');
      await until('Private window button', () => visible(start, selector));
      const fixturePage = fixture.endpoint + '/private-window-fixture?';
      await H.openTab(port, fixturePage + 'normal');
      const {cdp: regular} = await H.attach(port, target => target.url === fixturePage + 'normal', 'normal fixture');
      clients.push(regular);
      await regular.evaluate("localStorage.setItem('window-fixture', 'normal')");

      const open = async suffix => {
        const known = new Set((await H.listTargets(port)).map(t => t.id));
        await start.click(selector);
        const {cdp} = await H.attach(port, t => !known.has(t.id), 'new private window');
        clients.push(cdp);
        const url = fixturePage + suffix;
        await cdp.send('Page.navigate', {url});
        await until('Private fixture ready', () => cdp.evaluate(`location.href === ${JSON.stringify(url)} && document.readyState === 'complete'`));
        return cdp;
      };
      const first = await open('private1');
      check(await first.evaluate("localStorage.getItem('window-fixture')") === null, 'New private context shared normal storage');
      await first.evaluate("localStorage.setItem('window-fixture', 'private')");
      check(await regular.evaluate("localStorage.getItem('window-fixture')") === 'normal', 'Private write reached normal context');
      const regularTabs = await start.evaluate('(async () => (await chrome.tabs.query({})).map(t => t.url))()');
      check(regularTabs.includes(fixturePage + 'normal') && !regularTabs.includes(fixturePage + 'private1'), 'Private tab visible to regular extension');
      // Ask the native tab adapter for its ordinary user-tab list on the throwaway profile.
      // Its explicit result must include our normal fixture and exclude the private URL.
      const probePath = path.join(profile, 'c2-adapter.jsonl');
      await until('Native tab adapter ready', () => fs.existsSync(probePath));
      await regular.send('Page.bringToFront');
      fs.appendFileSync(path.join(profile, 'c2-adapter-cmd.txt'), 'refresh\n');
      const snapshot = await until('Native tab snapshot', () => {
        const lines = fs.readFileSync(probePath, 'utf8').trimEnd().split('\n');
        for (const line of lines.reverse()) {
          if (!line.endsWith('}')) continue;
          const event = JSON.parse(line);
          if (event.ev === 'Tabs' && event.request != null && event.tabs.some(tab => tab.url === fixturePage + 'normal')) return event;
        }
        return null;
      });
      check(!snapshot.tabs.some(tab => tab.url === fixturePage + 'private1'), 'Private tab in native assistant list');
      await first.send('Page.close');
      await until('Private window closed', async () => !(await H.listTargets(port)).some(t => t.url === fixturePage + 'private1'));
      const second = await open('private2');
      check(await second.evaluate("localStorage.getItem('window-fixture')") === null, 'Private storage survived all private windows closing');
      const history = await start.evaluate("(async () => (await chrome.history.search({text:'private-window-fixture',startTime:0})).map(item=>item.url))()");
      check(history.includes(fixturePage + 'normal') && !history.some(url => url.startsWith(fixturePage + 'private')), 'Unexpected visit records');
      await second.send('Page.close');
    });

    await step('developerSessionCli', async () => {
      const chat = await page('conversation');
      const workspace = async () => (await A.stateOf(chat)).ai.workspace;
      const command = message => A.commandOf(chat, message);
      const cli = path.join(bundle, 'naru-cli.exe');
      const execFile = require('node:util').promisify(require('node:child_process').execFile);
      const options = {env, windowsHide:true, encoding:'utf8', timeout:20000};
      const args = ['--profile', profile, '--json', 'sessions'];
      const run = async (...words) => JSON.parse((await execFile(cli, args.concat(words), options)).stdout);
      await until('Session workspace ready', async () => (await workspace()).ready);
      check((await command({type:'ai_new_conversation', project_id:null})).ok, 'Could not create CLI conversation');
      const id = (await workspace()).active_id;
      const text = '터미널에서 확인할 메시지';
      await until('Conversation composer ready', () => visible(chat, ROLE('prompt')));
      await chat.typeInto(ROLE('prompt'), text);
      await chat.click(ROLE('send'));
      const transcript = await until('Local transcript readable by CLI', async () => {
        const reply = await run('inspect', id);
        return reply.messages.some(m => m.role === 'user' && m.text === text) &&
          reply.messages.some(m => m.role === 'assistant' && m.text) && reply;
      });
      const latest = await until('Latest saved answer and status readable by CLI', async () => {
        const reply = await run('inspect', id, '--latest');
        return reply.session.saved_status === 'idle' && reply.latest_answer?.text === transcript.messages.at(-1).text && reply;
      });
      check(latest.session.queued_messages === 0, 'Unexpected queued message count');
      const title = '터미널에서 다시 열 대화';
      check((await command({type:'ai_rename_conversation', id, title})).ok, 'Could not name CLI conversation');
      check((await command({type:'ai_new_conversation', project_id:null})).ok, 'Could not create other active conversation');
      const other = (await workspace()).active_id;
      check(other && other !== id, 'Missing other active conversation');
      check((await run('list')).sessions.some(s => s.id === id && s.title === title), 'Session list lost title or ID');
      const known = new Set((await H.listTargets(port)).map(t => t.id));
      await execFile('pwsh', ['-NoProfile','-File',path.join(__dirname,'helpers','hidden-desktop.ps1'),
        '-Exe', cli, '-ArgumentsBase64', Buffer.from(JSON.stringify(args.concat('open',id)),'utf8').toString('base64')], options);
      const {cdp:opened} = await H.attach(port, t => !known.has(t.id) && t.url.split(/[?#]/,1)[0] === PAGE('conversation'), 'CLI conversation');
      clients.push(opened);
      await until('CLI conversation selected', () => visible(opened, '[data-role="cli-session-status"][data-result="opened"]'));
      check((await A.stateOf(opened)).ai.workspace.active_id === id, 'CLI opened another conversation');
      await until('Selected transcript rendered', () => opened.evaluate('document.body.innerText.includes('+JSON.stringify(text)+')'));
      check((await run('inspect',id)).total === transcript.total, 'Opening a chat added a message');
      check((await command({type:'ai_archive_conversation', id:other, archived:true})).ok, 'Could not archive other chat');
      const rejected = await command({type:'ai_select_conversation', id:other, ordinary_only:true});
      check(!rejected.ok && (await workspace()).active_id === id, 'Archived selection changed the active chat');
      check((await run('list','--archived')).sessions.some(s => s.id === other), 'Archived chat missing');
      report.developerSessionCli = {listed:true, visibleMessages:transcript.total, openedViaCli:true, displayedSavedTranscript:true,
        additionalMessages:0, archivedSelectionRejected:true, latestCompletedAnswer:true, savedStatus:latest.session.saved_status, queueSize:latest.session.queued_messages};
    });

    await step('developerProfileCli', async () => {
      const cli = path.join(bundle,'naru-cli.exe');
      const execFile = require('node:util').promisify(require('node:child_process').execFile);
      const run = async (...args) => JSON.parse((await execFile(cli,['--profile',profile,'--json','profiles',...args],{env,windowsHide:true,encoding:'utf8',timeout:20000})).stdout);
      const initial = await run('list');
      check(initial.profiles.length === 1 && initial.profiles[0].id === 'default' && !initial.windows_open.applies,'Unexpected isolated profile family');
      const created = await run('create','개발자 시험');
      const id = created.created;
      check(/^p[0-9a-f]{14}$/.test(id),'New profile missing');
      const settings = await page('settings');
      await until('Profile settings ready',() => visible(settings,'a[href="#profiles"]'));
      await settings.click('a[href="#profiles"]');
      await settings.click(ROLE('open-profile-cli'));
      const guide = await page('profile-cli',false);
      await until('CLI guide lists real commands',() => guide.evaluate("document.body.innerText.includes('profiles list') && document.body.innerText.includes('windows-open')"));
      await guide.click('a[href="profiles.html"]');
      const manager = await page('profiles',false);
      const row = '#profiles-items .profiles-rename[data-profile-id="' + id + '"]';
      await until('CLI profile in manager',() => visible(manager,row));
      const copyId = await manager.evaluate('document.querySelector('+JSON.stringify(row)+').closest("li").querySelector(".profiles-copy-value")?.value');
      check(copyId === id,'Profile copy control holds another ID');
      await manager.click(row);
      await manager.typeInto('.profiles-rename-input','수정한 개발 프로필');
      await manager.click('.profiles-rename-form button[type=submit]');
      await until('Manager rename visible in CLI',async()=>(await run('list')).profiles.some(p=>p.id===id && p.name==='수정한 개발 프로필'));
      const renamed = await run('rename',id,'CLI 변경');
      check(renamed.renamed === id, 'CLI rename lost the profile ID');
      await manager.send('Page.reload');
      await until('CLI rename visible in browser',() => manager.evaluate("document.querySelector('#profiles-items')?.innerText.includes('CLI 변경')"));
      const launchHidden = (exe,args) => execFile('pwsh',['-NoProfile','-File',path.join(__dirname,'helpers','hidden-desktop.ps1'),
        '-Exe',exe,'-ArgumentsBase64',Buffer.from(JSON.stringify(args),'utf8').toString('base64')],{env,windowsHide:true,timeout:30000});
      const folder = path.join(profile+'.profiles',id);
      const log = path.join(folder,'naru-host.log');
      const hostLog = () => fs.existsSync(log) ? fs.readFileSync(log,'utf8') : '';
      await launchHidden(cli,['--profile',profile,'profiles','open',id]);
      const pid = await until('CLI opened the named profile',()=>Number(/start pid=(\d+)/.exec(hostLog())?.[1])||null,30000);
      try {
        await until('Named browser window created',()=>hostLog().includes('browser created id=') && fs.existsSync(path.join(folder,'Default')),40000);
        check(hostLog().includes(folder),'CLI opened another profile');
      } finally {
        const ps = path.join(process.env.SystemRoot,'System32','WindowsPowerShell','v1.0','powershell.exe');
        await launchHidden(ps,['-NoProfile','-ExecutionPolicy','Bypass','-File',path.join(__dirname,'helpers','desktop-windows.ps1'),
          '-BrowserPid',String(pid),'-CloseBrowser','-WaitSeconds','12']);
        await until('CLI-opened profile closed normally',()=>hostLog().includes('clean shutdown'),30000);
      }
      report.developerProfileCli = {createdFromCli:true,copyControlMatchesId:true,renamedInBothDirections:true,openedNamedWindow:true,cleanNamedShutdown:true,helpFromSettings:true};
    });

    await step('windowsLinkProfile', async () => {
      const manager=await page('profiles');
      const name='링크 전용 시험';
      await until('Disposable profile preference ready',()=>visible(manager,'#profiles-windows-select:enabled'));
      await fill(manager,{'profiles-name':name});
      await manager.click('#profiles-add button[type=submit]');
      const id=await until('Named profile created',()=>manager.evaluate("Array.from(document.querySelector('#profiles-windows-select').options).find(o=>o.textContent.includes("+JSON.stringify(name)+"))?.value || null"));
      await manager.evaluate("(()=>{const e=document.querySelector('#profiles-windows-select');e.value="+JSON.stringify(id)+"; e.dispatchEvent(new Event('change',{bubbles:true}));})()");
      await manager.click('#profiles-windows-apply');
      await until('Windows link destination stored',()=>manager.evaluate("document.querySelector('#profiles-windows-state').textContent.includes("+JSON.stringify(name)+")"));
      await manager.send('Page.reload',{ignoreCache:true});
      await until('Destination survives reopening',()=>manager.evaluate("document.querySelector('#profiles-windows-select')?.value === "+JSON.stringify(id)));
      await manager.click('#profiles-windows-reset');
      await until('MSI default restored',()=>manager.evaluate("document.querySelector('#profiles-windows-reset').disabled && document.querySelector('#profiles-windows-select').value==='default'"));
      report.windowsLinkProfile={isolatedFamily:true,savedNamedProfile:true,persistedAfterReload:true,resetToDefault:true};
    });

    await step('renameProfile', async () => {
      const manager = await page('profiles');
      await until('Profile list ready', () => manager.evaluate("document.querySelector('#profiles-items button:disabled')?.textContent === '사용 중' && !document.querySelector('#profiles-name').disabled"));
      const original = '이름 변경 시험';
      const renamed = '작업 프로필';
      await fill(manager,{'profiles-name':original});
      await manager.click('#profiles-add button[type=submit]');
      const button = label => '.profiles-rename[aria-label=' + JSON.stringify(label + ' 이름 바꾸기') + ']';
      await until('Profile created', () => visible(manager,button(original)));
      const id = await manager.evaluate(`document.querySelector(${JSON.stringify(button(original))}).dataset.profileId`);
      await manager.click(button(original));
      const input = '.profiles-rename-input';
      await until('Rename editor', () => visible(manager,input));
      await manager.evaluate(`(() => { const field = document.querySelector('${input}'); field.value = ${JSON.stringify(renamed)}; field.dispatchEvent(new Event('input',{bubbles:true})); })()`);
      await manager.click('.profiles-rename-form button[type=submit]');
      await until('New label shown', () => visible(manager,button(renamed)));
      await manager.send('Page.reload');
      await until('Same profile id after reload', () => manager.evaluate(`document.querySelector(${JSON.stringify(button(renamed))})?.dataset.profileId === ${JSON.stringify(id)} && !document.querySelector(${JSON.stringify(button(original))})`));
    });

    await step('profileManager', async () => {
      const settings = await page('settings');
      const nav = 'a[href="#profiles"]';
      await until('Profiles settings link', () => visible(settings, nav));
      await settings.click(nav);
      await settings.click(ROLE('open-profiles'));
      const picker = await page('profiles', false);
      await until('Default profile listed', () => picker.evaluate("document.querySelector('#profiles-items button:disabled')?.textContent === '사용 중'"));
      const chosenName = '시험 프로필';
      await fill(picker, { 'profiles-name': chosenName });
      await picker.click('#profiles-add button[type=submit]');
      const button = '#profiles-items button[aria-label="' + chosenName + ' 새 창에서 열기"]';
      await until('Named profile created', () => visible(picker, button));
      const family = profile + '.profiles';
      const entry = JSON.parse(fs.readFileSync(path.join(family, 'profiles.json'), 'utf8')).profiles.find(p => p.name === chosenName);
      check(/^p[0-9a-f]{14}$/.test(entry?.id), 'Unexpected profile identifier');
      const named = path.join(family, entry.id);
      const log = path.join(named, 'naru-host.log');
      const hostLog = () => fs.existsSync(log) ? fs.readFileSync(log, 'utf8') : '';
      await picker.click(button);
      const pid = await until('New profile process started', () => Number(/start pid=(\d+)/.exec(hostLog())?.[1]) || null, 30_000);
      try {
        await until('Named profile window and cache', () => hostLog().includes('browser created id=') &&
          fs.existsSync(path.join(named, 'Default')), 40_000);
        check(hostLog().includes(named), 'New process did not use the listed profile');
        const regular = await picker.evaluate("(async () => (await chrome.tabs.getCurrent()).windowId)()");
        check(Number.isInteger(regular), 'Default profile window was lost');
      } finally {
        // Close only the child of this disposable profile, from its own test desktop.
        const ps = path.join(process.env.SystemRoot, 'System32', 'WindowsPowerShell', 'v1.0', 'powershell.exe');
        const command = "[void](Get-Process -Id " + pid + " -ErrorAction Stop).CloseMainWindow()";
        const args = Buffer.from(JSON.stringify(['-NoProfile','-NonInteractive','-Command',command])).toString('base64');
        require('node:child_process').execFileSync('pwsh', ['-NoProfile','-File',path.join(__dirname,'helpers','hidden-desktop.ps1'),
          '-Exe',ps,'-ArgumentsBase64',args], {windowsHide:true,timeout:20_000});
        await until('Named profile shut down', () => hostLog().includes('clean shutdown'), 30_000);
      }
    });

    await step('openBookmarkFolderWindow', async () => {
      const transfer = await page('bookmark-transfer');
      const urls = ['restore-a','tidy-a','restore-b'].map(k => fixture.endpoint + '/native-tabs/' + k + '#open-bookmarks');
      const seed = await transfer.evaluate(`(async () => {
        const [tree] = await chrome.bookmarks.getTree();
        const bar = tree.children.find(n => n.folderType === 'bookmarks-bar') || tree.children[0];
        const folder = await chrome.bookmarks.create({parentId:bar.id,title:'저장한 작업'});
        for (const [index,url] of ${JSON.stringify(urls)}.entries()) await chrome.bookmarks.create({parentId:folder.id,title:'작업 '+index,url});
        const child = await chrome.bookmarks.create({parentId:folder.id,title:'다른 폴더'});
        await chrome.bookmarks.create({parentId:child.id,title:'하위 페이지',url:${JSON.stringify(urls[1])}});
        return {folder:folder.id,win:(await chrome.windows.getCurrent()).id};
      })()`);
      const windows=()=>transfer.evaluate("chrome.windows.getAll({populate:true}).then(ws=>ws.map(w=>({id:w.id,urls:w.tabs.map(t=>t.pendingUrl||t.url),titles:w.tabs.map(t=>t.title)})))");
      const before=await windows();
      await until('Folder controls mounted',()=>transfer.evaluate("document.querySelector('#bt-export-scope')?.getAttribute('aria-label') === '북마크 범위'"));
      await transfer.evaluate("const scope=document.querySelector('#bt-export-scope');scope.value='folder';scope.dispatchEvent(new Event('change'))");
      await until('Folder listed',()=>transfer.evaluate(`[...document.querySelector('#bt-export-folder').options].some(o=>o.value===${JSON.stringify(seed.folder)})`));
      await transfer.evaluate(`const select=document.querySelector('#bt-export-folder');select.value=${JSON.stringify(seed.folder)};select.dispatchEvent(new Event('change'))`);
      await transfer.click('#bt-folder-tabs');
      await until('Direct bookmarks offered',()=>transfer.evaluate("document.querySelectorAll('#bt-window-list input').length===3"));
      await transfer.click('#bt-window-list li:nth-child(2) input');
      check((await windows()).length===before.length,'A window opened during selection');
      await transfer.click('#bt-window-open');
      const snapshot=await until('Selected bookmarks opened in order',async()=>{
        const ws=await windows(), fresh=ws.filter(w=>!before.some(prior=>prior.id===w.id));
        return fresh.length===1 && JSON.stringify(fresh[0].urls)===JSON.stringify([urls[0],urls[2]]) && fresh[0].titles.join() === 'Naru restore-a,Naru restore-b' && ws;
      });
      check(JSON.stringify(snapshot.find(w=>w.id===seed.win).urls)===JSON.stringify(before.find(w=>w.id===seed.win).urls),'Source window tabs changed');
      const fresh=snapshot.find(w=>!before.some(prior=>prior.id===w.id));
      await transfer.evaluate(`chrome.windows.remove(${JSON.stringify(fresh.id)})`);
      report.openBookmarkFolderWindow={directBookmarks:3,openedInOrder:2,sourceWindowPreserved:true,nestedExcluded:true};
    });

    await step('folderExport', async () => {
      const transfer = await page('bookmark-transfer');
      const output = path.join(profile,'folder-export');
      fs.mkdirSync(output);
      await transfer.send('Browser.setDownloadBehavior',{behavior:'allow',downloadPath:output});
      const folder = await transfer.evaluate(`(async () => {
        const bar = (await chrome.bookmarks.getTree())[0].children.find(n => n.folderType === 'bookmarks-bar') || (await chrome.bookmarks.getTree())[0].children[0];
        const selected = await chrome.bookmarks.create({parentId:bar.id,title:'보낼 폴더'});
        const nested = await chrome.bookmarks.create({parentId:selected.id,title:'참고 자료'});
        await chrome.bookmarks.create({parentId:nested.id,title:'보낼 문서',url:'https://included.invalid/item'});
        await chrome.bookmarks.create({parentId:bar.id,title:'다른 자료',url:'https://excluded.invalid/item'});
        return selected.id;
      })()`);
      await until('Export scope selector', () => visible(transfer,'#bt-export-scope'));
      await transfer.evaluate("const scope=document.querySelector('#bt-export-scope');scope.value='folder';scope.dispatchEvent(new Event('change',{bubbles:true}))");
      await until('Chosen folder listed', () => transfer.evaluate(`Array.from(document.querySelector('#bt-export-folder')?.options || []).some(option => option.value === ${JSON.stringify(folder)})`));
      await transfer.evaluate(`const select=document.querySelector('#bt-export-folder');select.value=${JSON.stringify(folder)};select.dispatchEvent(new Event('change',{bubbles:true}))`);
      await transfer.click('#bt-export');
      const name = await until('Folder HTML downloaded', () => fs.readdirSync(output).find(name => name.endsWith('.html')));
      const html = fs.readFileSync(path.join(output,name),'utf8');
      check(html.includes('보낼 폴더') && html.includes('참고 자료') && html.includes('https://included.invalid/item'),'Selected subtree lost on export');
      check(!html.includes('excluded.invalid') && !html.includes('다른 자료'),'Sibling leaked into folder export');
      report.folderExport = {nestedFolderPreserved:true,includedBookmarks:1,siblingExcluded:true};
    });

    await step('bookmarkImportParent', async () => {
      const transfer = await page('bookmark-transfer');
      await until('Bookmark destination file input', () => visible(transfer,'#bt-file'));
      const folders = await transfer.evaluate(`(async () => {
        const [root] = await chrome.bookmarks.getTree();
        const bar = root.children.find(node => node.folderType === 'bookmarks-bar') || root.children[0];
        const make = (parentId,title) => chrome.bookmarks.create({parentId,title});
        const left = await make(bar.id,'업무'), right = await make(bar.id,'개인');
        return [(await make(left.id,'자료')).id,(await make(right.id,'자료')).id];
      })()`);
      const file = path.join(fixtureRoot,'bookmark-import-parent.html');
      fs.writeFileSync(file,'<!DOCTYPE NETSCAPE-Bookmark-file-1><DL><p><DT><A HREF="https://example.invalid/chosen-import-parent">문서</A></DL><p>');
      const {root} = await transfer.send('DOM.getDocument');
      const {nodeId} = await transfer.send('DOM.querySelector',{nodeId:root.nodeId,selector:'#bt-file'});
      await transfer.send('DOM.setFileInputFiles',{nodeId,files:[file]});
      await until('Writable destinations listed', () => transfer.evaluate(`Array.from(document.querySelector('#bt-dest').options).some(o => o.value === ${JSON.stringify(folders[0])})`));
      const selected = await transfer.evaluate(`(() => {
        const dest = document.querySelector('#bt-dest');
        dest.value = ${JSON.stringify(folders[0])};
        dest.dispatchEvent(new Event('change',{bubbles:true}));
        return dest.selectedOptions[0].textContent;
      })()`);
      check(selected.includes('업무 / 자료'),'Ambiguous nested folder label');
      const children = id => transfer.evaluate(`chrome.bookmarks.getChildren(${JSON.stringify(id)})`);
      check((await children(folders[0])).length === 0,'Preview changed the selected folder');
      await transfer.click('#bt-confirm');
      const created = await until('Import created in the chosen destination',async () => (await children(folders[0]))[0]);
      const items = await until('Imported URL in the chosen folder',async () => {
        const rows = await children(created.id);
        return rows.some(row => row.url === 'https://example.invalid/chosen-import-parent') && rows;
      });
      check((await children(folders[1])).length === 0,'Import wrote to a same-name sibling folder');
      report.bookmarkImportParent = {selectedPath:selected,importedBookmarks:items.length,siblingUntouched:true,previewBeforeWrite:true};
    });

    await step('monthEndRoutine', async () => {
      let editor = await page('routines');
      const items = async () => (await A.stateOf(editor)).ai?.routines?.items || [];
      await until('Routine editor ready',async()=>{const ai=(await A.stateOf(editor)).ai;return ai?.workspace?.ready && ai.model && await visible(editor,ROLE('routine-new'));});
      const savedZone = await A.commandOf(editor,{type:'ai_permission_settings_set',routine_timezone:'UTC'});
      check(savedZone.ok,'Could not set fixture timezone to UTC');
      await editor.click(ROLE('routine-new'));
      const setFields = values => editor.evaluate(`(() => {
        for (const [role,value] of Object.entries(${JSON.stringify(values)})) {
          const field=document.querySelector('[data-role="'+role+'"]');
          field.value=value;
          field.dispatchEvent(new Event(field.tagName==='SELECT'?'change':'input',{bubbles:true}));
        }
      })()`);
      await setFields({'routine-name':'월말 정리','routine-prompt':'이번 달의 메모를 정리해 주세요.','routine-kind':'monthly'});
      await until('Month-end choice is available',()=>editor.evaluate("Array.from(document.querySelector('[data-role=routine-day]').options).some(o=>o.value==='-1')"));
      await setFields({'routine-day':'-1','routine-time':'09:17'});
      await editor.click(ROLE('routine-save'));
      const saved=await until('Month-end routine saved',async()=>(await items()).find(r=>r.name==='월말 정리')).catch(async error=>{
        const state=await editor.evaluate("Array.from(document.querySelectorAll('[role=alert],form :invalid')).filter(el=>el.getClientRects().length).map(el=>el.textContent.trim() || el.validationMessage).filter(Boolean)");
        throw new Error(error.message+' '+JSON.stringify(state));
      });
      const next=new Date(saved.next_run_at_ms), created=new Date(saved.created_at_ms || Date.now());
      let expected=Date.UTC(created.getUTCFullYear(),created.getUTCMonth()+1,0,9,17);
      if(expected<=created.getTime()) expected=Date.UTC(created.getUTCFullYear(),created.getUTCMonth()+2,0,9,17);
      check(saved.schedule.day===-1 && saved.rule.includes('BYMONTHDAY=-1') && next.getTime()===expected,'Wrong next month-end occurrence: '+JSON.stringify(saved.schedule)+' '+next.toISOString());
      const row='[data-routine-id='+JSON.stringify(saved.id)+']';
      await until('Month-end summary shown',()=>editor.evaluate(`document.querySelector('${row} [data-role=routine-schedule]')?.textContent.includes('매월 마지막 날')`));
      // The same picker must retain the distinction between "last" and an explicitly chosen day 31.
      await editor.click(row+' '+ROLE('routine-edit'));
      check(await editor.evaluate("document.querySelector('[data-role=routine-day]').value")==='-1','Editor did not reopen on the last day');
      await setFields({'routine-day':'31'});
      await editor.click(ROLE('routine-save'));
      await until('Fixed day 31 saved',async()=>(await items()).some(r=>r.id===saved.id && r.schedule.day===31 && r.rule.includes('BYMONTHDAY=31') && new Date(r.next_run_at_ms).getUTCDate()===31));
      await editor.click(row+' '+ROLE('routine-edit'));
      await setFields({'routine-day':'-1'});
      await editor.click(ROLE('routine-save'));
      await until('Last day saved again',async()=>(await items()).some(r=>r.id===saved.id && r.schedule.day===-1));
      let leap=next.getUTCFullYear()+1;
      while(new Date(Date.UTC(leap,2,0)).getUTCDate()!==29) leap++;
      const custom = await A.commandOf(editor,{type:'ai_routine_create',name:'윤년 월말',prompt:'달력 확인',
        schedule:{kind:'custom',rule:'DTSTART:'+leap+'0201T093000\nRRULE:FREQ=MONTHLY;BYMONTHDAY=-1;COUNT=1'},conversation:'new',tool_mode:'off'});
      check(custom.ok,'Dated month-end rule rejected');
      const expectedLeap = Date.UTC(leap,1,29,9,30);
      await until('Last day in a future leap February',async()=>(await items()).some(r=>r.name==='윤년 월말' && r.next_run_at_ms===expectedLeap));
      const restart = async () => {
        await H.browserClose(port); await until('Browser closed with saved schedules',()=>exit,20000);
        check(exit.code===0,'Unexpected browser exit');
        for (const client of clients.splice(0)) client.close();
        attachedPages.clear(); fixtureBrowserPid=undefined; exit=undefined; port=await A.reservePort();
        await launch(); editor=await page('routines');
      };
      // Only the disposable debug process sees this clock. The Windows system clock is untouched.
      const originalOffset = env.NARU_TEST_CLOCK_OFFSET_MS;
      env.NARU_TEST_CLOCK_OFFSET_MS=String(saved.next_run_at_ms+60000-Date.now());
      try {
        await restart();
      } finally {
        if(originalOffset===undefined) delete env.NARU_TEST_CLOCK_OFFSET_MS;
        else env.NARU_TEST_CLOCK_OFFSET_MS=originalOffset;
      }
      const completed = await until('Restart caught up the month-end using the local provider',async()=>{
        const row=(await items()).find(r=>r.id===saved.id);
        return row?.history?.[0]?.status==='completed' && row;
      },30000);
      const following = Date.UTC(next.getUTCFullYear(),next.getUTCMonth()+2,0,9,17);
      check(completed.schedule.day===-1 && completed.history.length===1 && completed.next_run_at_ms===following,
        'Catch-up count or following month-end was wrong');
      check((await items()).some(r=>r.name==='윤년 월말' && r.next_run_at_ms===expectedLeap),'Leap February changed on restart');
      report.monthEndRoutine={createdFromPicker:true,fixedDayAndMonthEndEdited:true,restarted:true,
        completedCatchUpRuns:completed.history.length,nextUTC:next.toISOString(),followingUTC:new Date(following).toISOString(),
        leapFebruaryUTC:new Date(expectedLeap).toISOString()};
      if(selected.size>1) await restart();
    });

    await step('safariBookmarkImport', async () => {
      const transfer = await page('bookmark-transfer');
      await until('Bookmark picker ready', () => visible(transfer, '#bt-file'));
      const {root} = await transfer.send('DOM.getDocument');
      const {nodeId} = await transfer.send('DOM.querySelector', {nodeId:root.nodeId,selector:'#bt-file'});
      const selectFile = file => transfer.send('DOM.setFileInputFiles',{nodeId,files:[file]});
      const snapshot = () => transfer.evaluate('chrome.bookmarks.getTree().then(JSON.stringify)');
      const preview = async file => {
        await selectFile(file);
        await until('Safari preview ready', () => transfer.evaluate("!document.querySelector('#bt-preview').hidden && !document.querySelector('#bt-confirm').disabled && document.querySelector('#bt-summary').textContent.includes('Safari')"));
      };
      const binary = path.join(__dirname,'fixtures','safari-bookmarks-sample.plist');
      const broken = path.join(fixtureRoot,'truncated.plist');
      fs.writeFileSync(broken,fs.readFileSync(binary).subarray(0,12));
      const before = await snapshot();
      await preview(binary);
      await selectFile(broken);
      await until('Invalid replacement cleared pending import',()=>transfer.evaluate("document.querySelector('#bt-preview').hidden && !!document.querySelector('#bt-status').textContent.trim()"));
      check(await snapshot()===before,'Choosing files changed existing bookmarks before confirmation');
      await preview(binary);
      await transfer.click('#bt-confirm');
      const find = url => transfer.evaluate(`chrome.bookmarks.search({url:${JSON.stringify(url)}})`);
      const item = await until('Binary bookmark imported',async()=>(await find('https://safari-fixture.test/reference?x=1&y=2'))[0]);
      const parents = await transfer.evaluate(`(async()=>{const [folder]=await chrome.bookmarks.get(${JSON.stringify(item.parentId)});const [grandparent]=await chrome.bookmarks.get(folder.parentId);return [grandparent.title,folder.title]})()`);
      check(item.title==='Safari 읽을 자료 & 링크 🍎' && parents[1]==='참고 문서' && parents[0]==='즐겨찾기','Safari title or nested folder lost: '+JSON.stringify(parents));
      const xml = path.join(fixtureRoot,'bookmarks-xml.plist');
      const xmlURL = 'https://safari-fixture.test/xml?one=1&two=2';
      fs.writeFileSync(xml,'<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict><key>WebBookmarkFileVersion</key><integer>1</integer><key>WebBookmarkType</key><string>WebBookmarkTypeList</string><key>Children</key><array><dict><key>WebBookmarkType</key><string>WebBookmarkTypeLeaf</string><key>URLString</key><string>https://safari-fixture.test/xml?one=1&amp;two=2</string><key>URIDictionary</key><dict><key>title</key><string>메모 &amp; 링크</string></dict></dict></array></dict></plist>');
      await preview(xml);
      check((await find(xmlURL)).length===0,'XML preview wrote a bookmark');
      await transfer.click('#bt-confirm');
      const xmlItem = await until('XML bookmark imported', async()=>(await find(xmlURL))[0]);
      check(xmlItem.title==='메모 & 링크','XML entity or title was lost');
      report.safariBookmarkImport={binaryPlist:true,xmlPlist:true,previewBeforeWrite:true,invalidReplacementClearsPreview:true,nestedPath:parents,unicodeTitle:true};
    });

    await step('firefoxImport', async () => {
      const transfer = await page('bookmark-transfer');
      await until('Firefox file input', () => visible(transfer,'#bt-file'));
      const {root} = await transfer.send('DOM.getDocument');
      const {nodeId} = await transfer.send('DOM.querySelector',{nodeId:root.nodeId,selector:'#bt-file'});
      // A synthetic Firefox Places tree compressed by the upstream LZ4 library.
      const sample = path.join(__dirname,'fixtures','firefox-bookmarks-sample.jsonlz4');
      await transfer.send('DOM.setFileInputFiles',{nodeId,files:[sample]});
      await until('Firefox backup recognized', () => transfer.evaluate("!document.querySelector('#bt-preview').hidden && document.querySelector('#bt-summary').textContent.includes('Firefox')"));
      const find = () => transfer.evaluate("chrome.bookmarks.search({url:'https://example.invalid/firefox-bookmark-source'})");
      check((await find()).length === 0,'Firefox import changed the tree before confirmation');
      await until('Firefox confirmation enabled', () => transfer.evaluate("!document.querySelector('#bt-confirm').disabled"));
      await transfer.click('#bt-confirm');
      const item = await until('Firefox bookmark imported', async () => (await find())[0]);
      const folder = await transfer.evaluate(`chrome.bookmarks.get(${JSON.stringify(item.parentId)}).then(items => items[0].title)`);
      check(item.title === 'Firefox 읽을 자료' && folder === '참고 문서','Firefox bookmark or parent lost');
      report.firefoxImport = {format:'jsonlz4',compressor:'liblz4',previewBeforeWrite:true,title:item.title,parent:folder};
    });

    await step('bookmarkTransfer', async () => {
      const settings = await page('settings');
      const nav = 'a[href="#browser-data"]';
      await until('Browser data link', () => visible(settings, nav));
      await settings.click(nav);
      await settings.click(ROLE('open-bookmark-transfer'));
      const transfer = await page('bookmark-transfer', false);
      const output = path.join(profile, 'test-downloads');
      fs.mkdirSync(output, { recursive:true });
      await transfer.send('Browser.setDownloadBehavior', {behavior:'allow', downloadPath:output});
      const input = path.join(profile, 'Bookmarks');
      fs.writeFileSync(input, JSON.stringify({roots:{bookmark_bar:{type:'folder',name:'북마크바',children:[
        {type:'folder',name:'읽을 자료',children:[{type:'url',name:'A & B',url:'https://example.invalid/fixture?a=1&b=2'}]},
      ]}}}));
      await until('Bookmark file picker', () => visible(transfer, '#bt-file'));
      const doc = await transfer.send('DOM.getDocument');
      const {nodeId} = await transfer.send('DOM.querySelector', {nodeId:doc.root.nodeId, selector:'#bt-file'});
      await transfer.send('DOM.setFileInputFiles', {nodeId, files:[input]});
      await until('Preview before import', () => visible(transfer, '#bt-preview'));
      const find = () => transfer.evaluate("(async () => (await chrome.bookmarks.search({url:'https://example.invalid/fixture?a=1&b=2'})))()");
      check((await find()).length === 0, 'Bookmarks changed before confirmation');
      await until('Import enabled', () => transfer.evaluate("!document.querySelector('#bt-confirm').disabled"));
      await transfer.click('#bt-confirm');
      const bookmark = await until('Imported native bookmark', async () => (await find())[0]);
      const parent = await transfer.evaluate(`(async () => (await chrome.bookmarks.get(${JSON.stringify(bookmark.parentId)}))[0].title)()`);
      check(bookmark.title === 'A & B' && parent === '읽을 자료', 'Imported folder or title changed');
      await transfer.click('#bt-export');
      const file = await until('Local HTML bookmark export', () => fs.readdirSync(output).find(name => name.endsWith('.html')));
      const html = fs.readFileSync(path.join(output, file), 'utf8');
      check(html.includes('NETSCAPE-Bookmark-file-1') && html.includes('읽을 자료') && html.includes('A &amp; B') && html.includes('a=1&amp;b=2'), 'HTML export did not preserve the bookmark');
    });

    await step('appearance', async () => {
      const settings = await page('settings');
      const nav = 'a[href="#appearance"]';
      await until('Appearance link', () => visible(settings, nav));
      await settings.click(nav);
      const selector = ROLE('naru-theme');
      await until('Theme selector', () => visible(settings, selector));
      const other = await page('cloud-sync');
      const setTheme = mode => settings.evaluate(`(() => {
        const select = document.querySelector('${selector}');
        select.value = ${JSON.stringify(mode)};
        select.dispatchEvent(new Event('change'));
      })()`);
      const scheme = tab => tab.evaluate("getComputedStyle(document.documentElement).colorScheme");
      await setTheme('dark');
      await until('Dark theme in both screens', async () => await scheme(settings) === 'dark' && await scheme(other) === 'dark');
      await other.send('Page.reload');
      await until('Dark theme after reload', async () => await scheme(other) === 'dark');
      await setTheme('light');
      await until('Light theme in both screens', async () => await scheme(settings) === 'light' && await scheme(other) === 'light');
      await setTheme('system');
      await other.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: 'dark' }] });
      await until('System mode follows the OS', async () => await scheme(other) === 'dark');
    });

    await step('liveTabSearch', async () => {
      const start = await page('newtab',initialPage !== 'newtab');
      const url = fixture.endpoint + '/native-tabs/restore-a';
      await until('Search ready', () => visible(start,ROLE('local-search-toggle')));
      const id = await start.evaluate(`chrome.tabs.create({url:${JSON.stringify(url)},active:false}).then(t=>t.id)`);
      const {cdp:web} = await H.attach(port,t=>t.url===url,'Background page for tab search');
      clients.push(web);
      const title = '연속탭 시험 문서';
      await start.click(ROLE('local-search-toggle'));
      await fill(start,{'local-search-input':'연속탭'});
      await until('Initial search completed',()=>start.evaluate("document.querySelector('[data-role=local-search-status]').textContent.includes('없습니다')"));
      const titles = source => start.evaluate(`Array.from(document.querySelectorAll('[data-role="local-search-item"][data-source="${source}"] .local-search-title'),e=>e.textContent)`);
      await web.evaluate(`document.title=${JSON.stringify(title)}`);
      await until('Renamed open tab shown',async ()=>(await titles('tabs')).includes(title));
      await start.evaluate(`chrome.tabs.remove(${id})`);
      await until('Closed tab moved from open to restorable results',async ()=>!(await titles('tabs')).length && (await titles('closed')).includes(title));
      report.liveTabSearch = {renamedTabFound:true,closedTabRemoved:true,restorableResult:true};
    });

    await step('bookmarkFolderDialog', async () => {
      const editor = await page('bookmark-transfer');
      await editor.send('Page.bringToFront');
      await until('Native folder picker control ready',()=>visible(editor,'#bt-profile-find'));
      await editor.click('#bt-profile-find');
      const result = await nativeMenuAction(editor,'CancelFolderPicker');
      if (result!=='invoked') throw new Error('Native folder picker: '+await editor.evaluate("document.querySelector('#bt-status').textContent")+' ('+result+')');
      await until('Native folder chooser cancelled',()=>editor.evaluate("document.querySelector('#bt-status').textContent.includes('취소') && document.querySelector('#bt-confirm').disabled"));
      report.bookmarkFolderDialog = {nativePickerOpened:true,cancelled:true,importEnabled:false};
    });

    await step('bookmarkWindowTabs', async () => {
      const editor = await page('bookmark-transfer');
      await until('Bookmark tools ready', () => editor.evaluate("typeof chrome.tabs?.create === 'function' && typeof chrome.windows?.create === 'function' && !!document.querySelector('#bt-tabs-load')"));
      const urls = ['restore-b', 'restore-a'].map(name => fixture.endpoint + '/native-tabs/' + name + '#window-bookmarks');
      const excluded = fixture.endpoint + '/native-tabs/tidy-a#other-bookmark-window';
      const windowId = await editor.evaluate("chrome.tabs.getCurrent().then(tab => tab.windowId)");
      const other = await editor.evaluate('chrome.windows.create({focused:false,url:' + JSON.stringify(excluded) + '}).then(w => w.id)');
      const added = [];
      try {
        for (const url of urls) {
          added.push(await editor.evaluate('chrome.tabs.create({active:false,windowId:' + windowId + ',url:' + JSON.stringify(url) + '}).then(t => t.id)'));
        }
        const title = '이 창의 자료 탭';
        const folders = () => editor.evaluate('chrome.bookmarks.search({title:' + JSON.stringify(title) + '}).then(matches => matches.filter(b => !b.url).map(b => b.id))');
        await until('Both tabs loaded in the bookmark window', () => editor.evaluate('chrome.tabs.query({currentWindow:true}).then(t => t.filter(item => item.status === "complete" && ' + JSON.stringify(urls) + '.includes(item.url)).length === 2)'));
        const expected = await editor.evaluate("chrome.tabs.query({currentWindow:true}).then(tabs => tabs.sort((a,b) => a.index-b.index).filter(t => !t.incognito && /^https?:/.test(t.url)).map(t => t.url))");
        check(expected.includes(urls[0]) && expected.includes(urls[1]) && !expected.includes(excluded), 'Wrong window fixture');
        await editor.click('#bt-tabs-load');
        await until('Window bookmark preview', () => editor.evaluate("document.querySelectorAll('#bt-tabs-rows li').length === " + expected.length));
        await editor.typeInto('#bt-tabs-name', title);
        await editor.click('#bt-tabs-cancel');
        check((await folders()).length === 0, 'Cancel created a bookmark folder');
        await editor.click('#bt-tabs-load');
        await until('Tab folder name enabled', () => visible(editor, '#bt-tabs-name:not(:disabled)'));
        await editor.typeInto('#bt-tabs-name', title);
        await editor.click('#bt-tabs-confirm');
        const saved = await until('Both selected bookmarks created', async () => {
          const [id] = await folders();
          if (!id) return null;
          const items = await editor.evaluate('chrome.bookmarks.getChildren(' + JSON.stringify(id) + ').then(items => items.map(item => item.url))');
          return items.length === expected.length && items;
        });
        check(JSON.stringify(saved) === JSON.stringify(expected), 'Saved links differ from window order');
        report.bookmarkWindowTabs = {cancelKeptStore:true, savedInTabOrder:2, excludedOtherWindow:true, excludedInternalTab:true};
      } finally {
        await editor.evaluate('chrome.windows.remove(' + JSON.stringify(other) + ')');
        if (added.length) await editor.evaluate('chrome.tabs.remove(' + JSON.stringify(added) + ')');
      }
    });

    await step('autoSync', async () => {
      await require('./helpers/cef-auto-sync.cjs')(page, restart, path.resolve(__dirname, '..'), profile, report);
    });

    await step('savedSyncCredential', async () => {
      await require('./helpers/cef-saved-sync-credential.cjs')(page, restart, path.resolve(__dirname, '..'), profile, report);
    });

    await step('memorySync', async () => {
      await require('./helpers/cef-memory-sync.cjs')({
        page, exe, env, project: path.resolve(__dirname, '..'), fixtureRoot,
        syncUrl: PAGE('cloud-sync'), settingsUrl: PAGE('settings') + '#memory', report,
      });
    });

    await step('contextActivity', async () => {
      report.contextActivity = await require('./helpers/cef-context-activity.cjs')({
        page, getPort: () => port, restart, fixtureEndpoint: fixture.endpoint, fixtureRoot,
        activityUrl: PAGE('context-activity'), clients,
      });
    });

    await step('groupFollow', async () => {
      await require('./helpers/cef-group-follow.cjs')(page, restart, path.resolve(__dirname, '..'), profile, report);
    });

    await step('bookmarkPublish', async () => {
      await require('./helpers/cef-bookmark-follow.cjs')(page, restart, path.resolve(__dirname, '..'), profile, report, {publish:true});
    });

    await step('bookmarkRepair', async () => {
      await require('./helpers/cef-bookmark-follow.cjs')(page, restart, path.resolve(__dirname, '..'), profile, report, {repair:true});
    });

    await step('bookmarkFollow', async () => {
      await require('./helpers/cef-bookmark-follow.cjs')(page, restart, path.resolve(__dirname, '..'), profile, report);
    });

    await step('syncChanges', async () => {
      await require('./helpers/cef-sync-changes.cjs')(page, restart, path.resolve(__dirname, '..'), profile, report);
    });

    await step('shortcutOutbox', async () => {
      await require('./helpers/cef-bookmark-outbox.cjs')(page, restart, path.resolve(__dirname, '..'), profile, report, 'shortcuts');
    });

    await step('groupOutbox', async () => {
      await require('./helpers/cef-bookmark-outbox.cjs')(page, restart, path.resolve(__dirname, '..'), profile, report, 'groups');
    });

    await step('bookmarkOutbox', async () => {
      await require('./helpers/cef-bookmark-outbox.cjs')(page, restart, path.resolve(__dirname, '..'), profile, report);
    });

    await step('accountRecovery', async () => {
      const owner = await page('device-management');
      await require('./helpers/cef-account-recovery.cjs')(owner, path.resolve(__dirname, '..'), profile, report);
    });

    await step('firstAccountSetup', async () => {
      const owner = await page('device-management');
      await require('./helpers/cef-first-account.cjs')(owner, path.resolve(__dirname, '..'), profile, report);
    });

    await step('deviceOwnerManagement', async () => {
      const owner=await page('device-management');
      await require('./helpers/cef-device-management.cjs')(owner,path.resolve(__dirname,'..'),profile,report);
    });

    await step('deviceSharedLink', async () => {
      await require('./helpers/cef-device-link.cjs')({
        sender: await page('remote-tasks'), exe, env, project: path.resolve(__dirname, '..'), fixtureRoot,
        senderPort: port, fill, tasksUrl: PAGE('remote-tasks'), link: fixture.endpoint + '/native-tabs/restore-a#shared', report,
      });
    });

    await step('shortcutTransfer', async () => {
      const editor = await page('cloud-sync');
      await require('./helpers/cef-group-sync.cjs')(editor, path.resolve(__dirname,'..'), profile, report, {
        exe, env, pageUrl:PAGE('cloud-sync'), shortcutTransfer:true,
      });
    });

    await step('savedGroupTransfer', async () => {
      const editor = await page('cloud-sync');
      await require('./helpers/cef-group-sync.cjs')(editor,path.resolve(__dirname,'..'),profile,report,{exe,env,pageUrl:PAGE('cloud-sync')});
    });

    await step('cloudBookmarkCopies', async () => {
      const editor=await page('cloud-sync');
      await require('./helpers/cef-cloud-copies.cjs')(editor,path.resolve(__dirname,'..'),profile,report);
    });

    await step('installedHistory', async () => {
      report.installedHistory = await require('./helpers/cef-installed-history.cjs').run(page, env, historySourceSnapshot);
    });

    await step('historyImportPages', async () => {
      const editor=await page('history-visits');
      await until('Import input ready',()=>visible(editor,'#ht-file'));
      const base='https://history-pages.example.test/';
      const rows=Array.from({length:1203},(_,i)=>({url:base+i,title:'방문 '+i,time_usec:(1600000000000+i)*1000}));
      const file=path.join(profile,'large-history.json');
      fs.writeFileSync(file,JSON.stringify({'Browser History':rows}));
      const {root:doc}=await editor.send('DOM.getDocument');
      const {nodeId}=await editor.send('DOM.querySelector',{nodeId:doc.nodeId,selector:'#ht-file'});
      await editor.send('DOM.setFileInputFiles',{nodeId,files:[file]});
      const rowCount=()=>editor.evaluate("document.querySelectorAll('#ht-list input').length");
      const firstUrl=()=>editor.evaluate("document.querySelector('#ht-list .hv-url')?.textContent");
      await until('First page has 100 addresses',async()=>await rowCount()===100 && await firstUrl()===base+'1202');
      await editor.click('#ht-list input');
      const go=async n=>{await editor.evaluate(`document.querySelector('#ht-page').value='${n}'`);await editor.click('#ht-go');};
      await go(13);
      await until('Final partial page',async()=>await rowCount()===3 && await firstUrl()===base+'2');
      await editor.click('#ht-list input');
      await editor.click('#ht-previous');await until('Previous page starts at correct address',async()=>await firstUrl()===base+'102');
      await editor.click('#ht-next');await until('Last-page selection returned',()=>editor.evaluate("document.querySelector('#ht-list input')?.checked===true"));
      await go(1);
      check(await editor.evaluate("document.querySelector('#ht-list input').checked && document.querySelector('#ht-count').textContent.includes('2개')"),'Selection lost across pages');
      const saved=()=>editor.evaluate(`chrome.history.search({text:'history-pages.example.test',startTime:0,maxResults:20}).then(rs=>rs.map(r=>r.url).filter(u=>u.startsWith(${JSON.stringify(base)})).sort())`);
      const counts = await editor.evaluate(`(() => {
        const filter = document.querySelector('#ht-filter');
        filter.value = '방문 11';
        filter.dispatchEvent(new Event('input', { bubbles: true }));
        document.querySelector('#ht-select-all').click();
        const all = document.querySelector('#ht-count').textContent;
        document.querySelector('#ht-deselect-matches').click();
        return [all, document.querySelector('#ht-count').textContent];
      })()`);
      check(counts[0].includes('113개') && counts[1].includes('선택한 주소 2개'), 'Filtered selection must cover all 111 matches and keep the two earlier selections');
      const note = await editor.evaluate(`(() => {
        const filter = document.querySelector('#ht-filter');
        filter.value = '방문 1202';
        filter.dispatchEvent(new Event('input', { bubbles: true }));
        document.querySelector('#ht-import').click();
        return document.querySelector('#ht-confirm-text').textContent;
      })()`);
      check(note.includes('현재 검색 조건 밖의 주소 1개'), 'Confirmation did not account for the hidden selection');
      check((await saved()).length===0,'Preview wrote browsing history');
      await editor.click('#ht-confirm-yes');
      await until('Only two selected records imported',async()=>JSON.stringify(await saved())===JSON.stringify([base+'1202',base+'2'].sort()));
      report.historyImportPages={inputRows:rows.length,rowsPerPage:100,lastPageRows:3,selectionAcrossPages:true,filteredBulkCount:111,hiddenSelectionsAtConfirm:1,writtenAfterConfirm:2};
    });

    await step('historyFileImport', async () => {
      const editor = await page('history-visits');
      const urls = ['imported','existing','unselected'].map(key => 'https://history-transfer.example.test/'+key);
      const visits = url => editor.evaluate('chrome.history.getVisits({url:'+JSON.stringify(url)+'})');
      await until('History import input ready',()=>visible(editor,'#ht-file'));
      await editor.evaluate('chrome.history.addUrl({url:'+JSON.stringify(urls[1])+'})');
      const existing = (await visits(urls[1])).map(v=>v.visitId);
      const file = path.join(fixtureRoot,'chrome-history-export.json');
      const original = Date.UTC(2019,6,12,10,30) * 1000;
      const row = (url,title,delta) => ({url,title,time_usec:original+delta});
      fs.writeFileSync(file,JSON.stringify({'Browser History':[
        row(urls[0],'가져올 여행 일정',1),row(urls[1],'가져올 기존 주소',2),
        row(urls[2],'남겨둘 서점',3),row(urls[0],'가져올 여행 일정',4),row('file:///omitted','지원하지 않는 주소',5),
      ]}));
      const {root} = await editor.send('DOM.getDocument');
      const {nodeId} = await editor.send('DOM.querySelector',{nodeId:root.nodeId,selector:'#ht-file'});
      await editor.send('DOM.setFileInputFiles',{nodeId,files:[file]});
      await until('Three distinct web addresses in preview',()=>editor.evaluate("document.querySelectorAll('#ht-list input').length===3"));
      check(await editor.evaluate("document.querySelector('#ht-import').disabled && document.querySelector('#ht-list').textContent.includes('2019')"),'Missing source date or unexpected initial selection');
      await editor.typeInto('#ht-filter','가져올');
      await until('Two matching addresses',()=>editor.evaluate("document.querySelectorAll('#ht-list input').length===2"));
      await editor.click('#ht-select-all');
      await editor.click('#ht-import');
      check((await visits(urls[0])).length===0 && (await visits(urls[2])).length===0,'Selection changed browsing history before confirmation');
      const started=Date.now();
      await editor.click('#ht-confirm-yes');
      const fresh=await until('Selected missing address imported',async()=>(await visits(urls[0]))[0]);
      check(fresh.visitTime >= started-1000, 'Visit timestamp differs from the import time shown to the user');
      check(JSON.stringify((await visits(urls[1])).map(v=>v.visitId))===JSON.stringify(existing),'Existing address acquired another visit');
      check((await visits(urls[2])).length===0,'Unselected address imported');
      await until('Imported address in normal history results',()=>editor.evaluate("document.querySelector('#hv-results').textContent.includes('history-transfer.example.test/imported')"));
      report.historyFileImport={sourceDateVisible:true,uniqueWebAddresses:3,previewBeforeWrite:true,addedMissingAddress:true,existingVisitUnchanged:true,unselectedExcluded:true,usesImportTime:true,normalListUpdated:true};
      const output = path.join(profile,'visit-export');
      fs.mkdirSync(output);
      await editor.send('Browser.setDownloadBehavior',{behavior:'allow',downloadPath:output});
      await editor.typeInto('#hv-query','history-transfer.example.test/existing');
      await until('History narrowed to one address',()=>editor.evaluate("document.querySelectorAll('#hv-results .hv-url').length===1 && document.querySelector('#hv-results .hv-url').textContent.endsWith('/existing') && !document.querySelector('#he-build').disabled"));
      await editor.click('#he-build');
      await until('Local history export preview ready',()=>visible(editor,'#he-download:enabled'));
      check(fs.readdirSync(output).length===0,'History preview started a download');
      await editor.click('#he-download');
      const filename=await until('Selected history JSON downloaded',()=>fs.readdirSync(output).find(f=>f.endsWith('.json')));
      const exported=JSON.parse(fs.readFileSync(path.join(output,filename),'utf8'))['Browser History'];
      const originalVisit=(await visits(urls[1]))[0];
      check(exported.length===1 && exported[0].url===urls[1] && Math.abs(exported[0].time_usec/1000-originalVisit.visitTime)<0.001,'Export included another address or changed the visit time');
      await editor.send('DOM.setFileInputFiles',{nodeId,files:[path.join(output,filename)]});
      await until('Exported history can be previewed for import',()=>editor.evaluate("document.querySelectorAll('#ht-list input').length===1 && document.querySelector('#ht-list').textContent.includes('history-transfer.example.test/existing') && document.querySelector('#ht-import').disabled"));
      report.historyFileExport={filteredAddresses:1,originalVisitTime:true,noDownloadUntilConfirmed:true,acceptedByImporter:true};
    });

    await step('savedBookmarkConnection', async () => {
      let requests = 0;
      const server = require('node:http').createServer((req, res) => {
        requests++;
        res.writeHead(404).end();
      });
      await new Promise((resolve,reject) => server.once('error',reject).listen(0,'127.0.0.1',resolve));
      try {
        const origin = 'http://127.0.0.1:' + server.address().port;
        const editor = await page('cloud-sync');
        const value = id => editor.evaluate('document.querySelector('+JSON.stringify('#sync-'+id)+').value');
        await until('Local connection controls ready', () => visible(editor,'#sync-remember-consent:enabled'));
        await editor.typeInto('#sync-endpoint',origin);
        await editor.typeInto('#sync-account','fixture-owner');
        await editor.typeInto('#sync-token','fixture-device-secret');
        check(await editor.evaluate("document.querySelector('#sync-remember-save').disabled"),'Connection saved without consent');
        await editor.click('#sync-remember-consent');
        await editor.click('#sync-remember-save');
        await until('Saved connection available', () => visible(editor,'#sync-remember-use:enabled'));
        const record = await editor.evaluate(`(async () => {
          const storage = await chrome.storage.local.get(null);
          return Object.entries(storage).find(([,v]) => v?.endpoint === ${JSON.stringify(origin)});
        })()`);
        check(record && JSON.stringify(Object.keys(record[1]).sort()) === '["account_id","endpoint"]' &&
          record[1].account_id === 'fixture-owner','Saved connection contains unexpected fields');
        await editor.send('Page.reload',{ignoreCache:true});
        await until('Connection available after reload', () => visible(editor,'#sync-remember-use:enabled'));
        check(await value('token') === '', 'Token persisted across reload');
        await editor.typeInto('#sync-token','different-device-secret');
        await editor.click('#sync-remember-use');
        await until('Saved fields applied with empty token', async () => (await value('account')) === 'fixture-owner' && (await value('token')) === '');
        check(await value('endpoint') === origin, 'Restored wrong origin');
        await editor.click('#sync-remember-forget');
        await until('Remembered fields removed', () => editor.evaluate('chrome.storage.local.get('+JSON.stringify(record[0])+').then(row => !Object.keys(row).length)'));
        check(requests === 0,'Remembering or applying the connection made a request');
        report.savedBookmarkConnection={profileReload:true,storedFields:['account_id','endpoint'],useClearsToken:true,forgetRemovedRecord:true,serverRequests:requests};
      } finally { await new Promise(resolve=>server.close(resolve)); }
    });

    await step('installedBookmarks', async () => {
      const editor=await page('bookmark-transfer');
      await until('Installed bookmark finder ready',()=>editor.evaluate("!!document.querySelector('#bt-installed-find:enabled')"));
      const tree=()=>editor.evaluate('chrome.bookmarks.getTree().then(JSON.stringify)');
      const before=await tree();
      await editor.click('#bt-installed-find');
      const labels = await until('Independent Chromium and Chrome channels', () => editor.evaluate(`(() => {
        const options = [...document.querySelector('#bt-profile-list').options].map(o => o.textContent);
        return options.length === 5 && options.some(t => t.includes('Chrome Canary') && t.includes('Profile 2'))
          && options.some(t => t.includes('Chromium') && t.includes('Profile 2')) ? options : null;
      })()`));
      await editor.evaluate("(()=>{const e=document.querySelector('#bt-profile-list');const o=[...e.options].find(o=>o.textContent.includes('Chromium') && o.textContent.includes('Profile 2'));e.value=o.value;e.dispatchEvent(new Event('change',{bubbles:true}));})()");
      await editor.click('#bt-profile-preview');
      await until('Selected installed profile preview',()=>visible(editor,'#bt-confirm:enabled'));
      await editor.click('#bt-pick-source');
      await until('Source folder and loose links available',()=>editor.evaluate("document.querySelectorAll('#bt-source-list input:checked').length === 3"));
      await editor.click('#bt-source-none');
      check(await editor.evaluate("document.querySelector('#bt-confirm').disabled"),'Empty folder selection enabled confirmation');
      await editor.evaluate("Array.from(document.querySelectorAll('#bt-source-list label')).find(label => label.textContent.includes('가져올 자료')).querySelector('input').click()");
      check((await tree())===before,'Choosing the source folder wrote bookmarks early');
      await editor.click('#bt-confirm');
      await until('Selected source path imported',async()=>{const t=await tree();return t.includes('Chromium의 한글 북마크');});
      const result=await tree();
      check(!['안정 채널 자료','카나리아 채널 자료','다른 프로필의 북마크','보류할 기사','분류 전 자료'].some(title=>result.includes(title)),'Unselected bookmarks were imported');
      const parentPath=await editor.evaluate(`(async () => {
        const [item]=await chrome.bookmarks.search({url:'https://example.test/naru-imported'});
        const [folder]=await chrome.bookmarks.get(item.parentId);
        const [bar]=await chrome.bookmarks.get(folder.parentId);
        return [bar.title,folder.title];
      })()`);
      check(parentPath.join('/')==='북마크/가져올 자료','Source folder path lost');
      report.installedBookmarks={fixtureKnownFolders:true,sources:labels.length-1,sameProfileNamesInSeparateChannels:true,unchangedBeforeConfirm:true,importedChosenProfileOnly:true,excludedSiblingAndLooseLink:true,sourcePath:parentPath};
    });

    await step('bookmarkProfileFolder', async () => {
      const editor = await page('bookmark-transfer');
      await until('Profile folder control ready',()=>visible(editor,'#bt-profile-find'));
      const available = await editor.evaluate("typeof window.showDirectoryPicker === 'function' && typeof navigator.storage.getDirectory === 'function'");
      check(available,'CEF file-system directory APIs unavailable');
      // Stand in for the OS selection only. The returned handle, file bytes and bookmark store are real in this disposable profile.
      await editor.evaluate(`(async () => {
        const temp = await (await navigator.storage.getDirectory()).getDirectoryHandle('import-fixture',{create:true});
        for (const [folder,site] of [['Default','one'],['Profile 2','two'],['Cache','ignored']]) {
          const sub = await temp.getDirectoryHandle(folder,{create:true});
          const file = await sub.getFileHandle('Bookmarks',{create:true});
          const writer = await file.createWritable();
          await writer.write(JSON.stringify({version:1,roots:{bookmark_bar:{type:'folder',name:'Bookmarks bar',children:[{type:'url',name:'자료 '+site,url:'https://'+site+'.example.invalid/folder-test'}]}}}));
          await writer.close();
        }
        window.showDirectoryPicker = async opts => {
          if (opts?.mode !== 'read') throw new Error('Expected read-only picker');
          return temp;
        };
      })()`);
      await editor.click('#bt-profile-find');
      await until('Only supported folders with bookmarks offered',()=>editor.evaluate("Array.from(document.querySelector('#bt-profile-list').options,o=>o.textContent).filter(x=>/Default|Profile 2|Cache/.test(x)).length===2 && !document.querySelector('#bt-profile-list').textContent.includes('Cache')"));
      await editor.evaluate("(() => {const list=document.querySelector('#bt-profile-list'); const pick=Array.from(list.options).find(o=>o.textContent.includes('Profile 2'));list.value=pick.value;list.dispatchEvent(new Event('change',{bubbles:true}));})()");
      await editor.click('#bt-profile-preview');
      await until('Copied profile preview ready',async ()=>await visible(editor,'#bt-preview') && await editor.evaluate("!document.querySelector('#bt-confirm').disabled"));
      const count = site => editor.evaluate(`chrome.bookmarks.search({url:${JSON.stringify('https://'+site+'.example.invalid/folder-test')}}).then(r=>r.length)`);
      check(await count('two')===0,'Preview wrote bookmarks before confirmation');
      await editor.click('#bt-confirm');
      await until('Selected copied profile imported',async ()=>await count('two')===1);
      check(await count('one')===0 && await count('ignored')===0,'Another folder was imported');
      report.bookmarkProfileFolder = {browserDirectoryHandle:true,osPickerSimulated:true,matchingFolders:2,onlySelectedImported:true,previewWrites:0};
    });

    await step('firefoxProfileFolder', async () => {
      const transfer = await page('bookmark-transfer');
      await until('Firefox folder control', () => visible(transfer,'#bt-profile-find'));
      const url = 'https://example.invalid/firefox-profile-recovery';
      await transfer.evaluate(`(async () => {
        const root = await (await navigator.storage.getDirectory()).getDirectoryHandle('Profiles',{create:true});
        const profile = await root.getDirectoryHandle('test.default-release',{create:true});
        const dir = await profile.getDirectoryHandle('bookmarkbackups',{create:true});
        const tree = {root:'placesRoot', guid:'root________', type:'text/x-moz-place-container', children:[
          {title:'menu',root:'bookmarksMenuFolder',type:'text/x-moz-place-container',children:[
            {title:'이전 백업의 자료',type:'text/x-moz-place',uri:${JSON.stringify(url)}}
          ]}]};
        for (const [name,bytes] of [['bookmarks-2026-11-20_1.json','broken'],['bookmarks-2026-11-19_1.json',JSON.stringify(tree)]]) {
          const dest=await (await dir.getFileHandle(name,{create:true})).createWritable();
          await dest.write(bytes); await dest.close();
        }
        window.showDirectoryPicker = async options => {
          if (options.mode !== 'read') throw new Error('Unexpected directory access');
          return root;
        };
      })()`);
      await transfer.click('#bt-profile-find');
      await until('Two dated backups offered', () => transfer.evaluate("Array.from(document.querySelector('#bt-profile-list').options).filter(o=>o.value!=='').length === 2"));
      const dates = await transfer.evaluate("Array.from(document.querySelector('#bt-profile-list').options).filter(o=>o.value!=='').map(o=>o.textContent)");
      check(dates[0].includes('2026-11-20') && dates[1].includes('2026-11-19'), 'Firefox backup dates out of order');
      const choose = date => transfer.evaluate(`(() => {const list=document.querySelector('#bt-profile-list');const option=Array.from(list.options).find(o=>o.textContent.includes(${JSON.stringify(date)}));list.value=option.value;list.dispatchEvent(new Event('change',{bubbles:true}));})()`);
      await choose('2026-11-20');
      await transfer.click('#bt-profile-preview');
      await until('Unreadable newest backup reported', () => transfer.evaluate("document.querySelector('#bt-status').textContent.includes('2026-11-20') && !document.querySelector('#bt-profile-list').disabled"));
      await choose('2026-11-19');
      await transfer.click('#bt-profile-preview');
      await until('Older chosen backup ready', () => transfer.evaluate("document.querySelector('#bt-summary').textContent.includes('2026-11-19') && !document.querySelector('#bt-confirm').disabled"));
      const find = () => transfer.evaluate(`chrome.bookmarks.search({url:${JSON.stringify(url)}})`);
      check((await find()).length === 0,'Preview changed bookmarks');
      await transfer.click('#bt-confirm');
      const saved = await until('Chosen dated bookmark imported',async () => (await find())[0]);
      check(saved.title === '이전 백업의 자료', 'Wrong backup imported');
      report.firefoxProfileFolder = {realDirectoryHandle:true, pickerSubstituted:true, candidates:dates,
        damagedNewestReported:true, olderImportedByChoice:true, storedTitle:saved.title};
    });

    await step('editSearchBookmark', async () => {
      const start=await page('newtab',initialPage !== 'newtab');
      await start.send('Page.bringToFront');
      await until('New tab bookmark API ready',()=>start.evaluate("typeof chrome.bookmarks?.getTree === 'function'"));
      const data=await start.evaluate(`(async()=>{
        const [tree]=await chrome.bookmarks.getTree();
        const bar=tree.children.find(n=>n.folderType==='bookmarks-bar')||tree.children[0];
        const folder=await chrome.bookmarks.create({parentId:bar.id,title:'자료 위치'});
        const url=${JSON.stringify(fixture.endpoint + '/native-tabs/find-local-saved#edit')};
        const bookmark=await chrome.bookmarks.create({parentId:bar.id,title:'인계자료 초안',url});
        return {folder:folder.id,id:bookmark.id,url};
      })()`);
      const record=()=>start.evaluate(`chrome.bookmarks.get(${JSON.stringify(data.id)}).then(([v])=>({id:v.id,url:v.url,title:v.title,parentId:v.parentId}))`);
      await until('Search control ready',()=>visible(start,ROLE('local-search-toggle')));
      await until('Found editable bookmark',async()=>{
        if (!await visible(start, ROLE('local-search-input'))) await start.click(ROLE('local-search-toggle'));
        if (await start.evaluate("document.querySelector('#local-search-input')?.value !== '인계자료'")) {
          await fill(start,{'local-search-input':'인계자료'});
        }
        return visible(start,ROLE('local-search-bookmark-edit'));
      });
      await start.click(ROLE('local-search-bookmark-edit'));
      await until('Existing bookmark title loaded',()=>start.evaluate("document.querySelector('[data-role=local-search-bookmark-title]').value==='인계자료 초안'"));
      await fill(start,{'local-search-bookmark-title':'정리한 자료'});
      await start.click(ROLE('local-search-bookmark-rename'));
      await until('Renamed by ID',async()=>(await record()).title==='정리한 자료');
      await until('Folder controls ready after rename',()=>start.evaluate("!document.querySelector('[data-role=local-search-bookmark-folder]').disabled"));
      await start.evaluate(`const folder=document.querySelector('[data-role=local-search-bookmark-folder]');folder.value=${JSON.stringify(data.folder)};folder.dispatchEvent(new Event('change',{bubbles:true}))`);
      await start.click(ROLE('local-search-bookmark-move'));
      const after=await until('Moved original bookmark',async()=>{const item=await record();return item.parentId===data.folder && item;});
      check(after.id===data.id && after.title==='정리한 자료' && after.url===data.url,'Existing bookmark changed identity or address');
      check(await start.evaluate("document.querySelector('[data-role=local-search-input]').value==='인계자료'"),'Search query was lost');
      await until('Address editable after move',()=>start.evaluate("!document.querySelector('[data-role=local-search-bookmark-url]').disabled"));
      const revisedUrl = fixture.endpoint + '/native-tabs/bookmark-address-corrected-52';
      await fill(start,{'local-search-bookmark-url':revisedUrl});
      await start.click(ROLE('local-search-bookmark-save-url'));
      const revised = await until('Updated bookmark address',async()=>{
        const item = await record();
        return item.url === revisedUrl && item;
      });
      check(revised.id===data.id && revised.title===after.title && revised.parentId===after.parentId,'Address edit changed the bookmark identity, title or folder');
      await start.click(ROLE('local-search-bookmark-close'));
      await fill(start,{'local-search-input':'bookmark-address-corrected-52'});
      await until('Saved address searchable',()=>start.evaluate("Array.from(document.querySelectorAll('[data-role=local-search-item][data-source=bookmarks]')).some(row => row.querySelector('.local-search-title')?.textContent === '정리한 자료' && row.querySelector('.local-search-meta')?.textContent.includes('/native-tabs/bookmark-address-corrected-52'))"));
      report.editSearchBookmark={renamed:true,movedAfterResultLeftQuery:true,movePreservedIdAndUrl:true,queryPreserved:true,addressUpdated:true,addressEditPreservedIdTitleAndFolder:true,revisedAddressFound:true};
    });

    await step('liveBookmarkSearch', async () => {
      const edits = await page('bookmark-transfer');
      await until('Bookmark editor ready', () => edits.evaluate("typeof chrome.bookmarks?.getTree === 'function' && !!document.querySelector('#bt-file')"));
      const ids = await edits.evaluate(`(async () => {
        const [root] = await chrome.bookmarks.getTree();
        const bar = root.children.find(n => n.folderType === 'bookmarks-bar') || root.children[0];
        const folder = await chrome.bookmarks.create({parentId:bar.id,title:'임시 폴더'});
        await chrome.bookmarks.create({parentId:folder.id,title:'묶음검색 하나',url:'https://example.invalid/a'});
        const other = await chrome.bookmarks.create({parentId:bar.id,title:'다른 제목',url:'https://example.invalid/b'});
        return {folder:folder.id,other:other.id};
      })()`);
      const start = await page('newtab');
      await until('Local search opens',() => visible(start,ROLE('local-search-toggle')));
      await start.click(ROLE('local-search-toggle'));
      await fill(start,{'local-search-input':'묶음검색'});
      const titles = () => start.evaluate(`Array.from(document.querySelectorAll('[data-role="local-search-item"][data-source="bookmarks"] .local-search-title'),e=>e.textContent)`);
      await until('One matching saved bookmark',async () => (await titles()).join() === '묶음검색 하나');
      await edits.evaluate(`chrome.bookmarks.update(${JSON.stringify(ids.other)}, {title:'묶음검색 둘'})`);
      await until('Renamed bookmark joins the open results',async () => (await titles()).length === 2);
      await edits.evaluate(`chrome.bookmarks.removeTree(${JSON.stringify(ids.folder)})`);
      await until('Folder deletion removes only its matching descendants',async () => (await titles()).join() === '묶음검색 둘');
      report.liveBookmarkSearch = {renameEnteredResults:true,deletedSubtreeRemoved:true,otherBookmarkKept:true};
    });

    await step('passwordGenerator', async () => {
      const settings=await page('settings');
      const nav='a[href="#browser-data"]';
      await until('Settings navigation ready',()=>visible(settings,nav));
      await settings.click(nav);
      await until('Generator entry available',()=>visible(settings,ROLE('open-password-generator')));
      await settings.click(ROLE('open-password-generator'));
      const generator=await page('password-generator',false);
      const result=()=>generator.evaluate("(()=>{const e=document.querySelector('#pg-result');return {length:e.value.length,masked:e.type==='password',classes:/[a-z]/.test(e.value)&&/[A-Z]/.test(e.value)&&/[0-9]/.test(e.value)}})()");
      await until('Password generator ready',()=>visible(generator,'#pg-generate'));
      check((await result()).length===0,'Page generated without a click');
      await generator.click('#pg-generate');
      const made=await result();
      check(made.length===20 && made.masked && made.classes,'Default result did not match visible settings');
      await generator.click('#pg-reveal');
      check(!(await result()).masked,'Could not reveal result');
      await generator.click('#pg-symbols');
      check((await result()).length===0,'Option change kept the previous result');
      await generator.click('#pg-generate');
      await generator.send('Page.reload');
      await until('Reloaded generator empty',async()=>(await result()).length===0);
      report.passwordGenerator={generatedOnClick:true,defaultLength:20,selectedCharacterClasses:true,startsMasked:true,clearedOnChangeAndReload:true};
    });

    await step('settingsSearch', async () => {
      const settings = await page('settings');
      const box = ROLE('settings-search-input');
      const row = ROLE('settings-search-result');
      await until('Settings search ready',()=>visible(settings,box));
      const original = await settings.evaluate('chrome.tabs.getCurrent().then(t=>t.id)');
      await settings.typeInto(box,'북마크 동기화');
      await until('Bookmark sync setting found',()=>settings.evaluate(`document.querySelector('${row}')?.textContent.includes('북마크 동기화')`));
      for(const type of ['keyDown','keyUp']) await settings.send('Input.dispatchKeyEvent',{type,key:'Enter',code:'Enter',windowsVirtualKeyCode:13});
      await until('Selected control focused within Devices',()=>settings.evaluate("location.hash==='#devices' && document.activeElement?.getAttribute('href')==='cloud-sync.html'"));
      check(await settings.evaluate("chrome.tabs.query({currentWindow:true}).then(ts=>!ts.some(t=>t.url?.endsWith('/cloud-sync.html')))"),'Search alone opened a device page');
      await settings.typeInto(box,'다운로드 관리');
      await until('Download Manager result available',()=>settings.evaluate(`document.querySelector('${row}')?.textContent.includes('다운로드 관리')`));
      await settings.click(row);
      await until('Settings section and focus moved without opening it',()=>settings.evaluate("location.hash==='#browser-data' && document.activeElement?.dataset.role==='open-download-queue'"));
      check(await settings.evaluate('chrome.tabs.getCurrent().then(t=>t.id)')===original,'Search created a different settings tab');
      report.settingsSearch={koreanText:true,keyboardAndClick:true,correctSectionAndControl:true,sameTab:true,noAutomaticOpen:true};
    });

    async function openFixtureDownloadRecords() {
      const queue = await page('download-queue');
      const folder = path.join(profile, 'queue-test-downloads');
      const permission = () => queue.evaluate("chrome.permissions.contains({permissions:['downloads']})");
      await until('Download manager ready', () => queue.evaluate('!!chrome.permissions?.contains && !!document.querySelector("#dq-grant")'));
      const alreadyAllowed = await permission();
      if (!alreadyAllowed) {
        await until('Permission button ready', () => visible(queue, '#dq-grant'));
        await queue.evaluate("document.querySelector('#dq-grant').click()", {gesture:true});
        if (!await permission()) await nativeMenuAction(queue, 'ExtensionPermission');
        await until('Downloads permission active', permission);
      }
      const setting = await H.openTab(port, 'chrome://settings/downloads');
      const {cdp:prefs} = await H.attach(port,t=>t.id === setting.id,'Isolated download preferences');
      clients.push(prefs);
      const target = await until('Fixture destination configured',()=>prefs.evaluate("new Promise(r=>chrome.settingsPrivate.getPref('download.default_directory',p=>r(p?.value)))"));
      check(path.resolve(target).toLowerCase() === path.resolve(folder).toLowerCase(), 'Fixture destination was not selected');
      await queue.send('Page.bringToFront');
      return {queue, folder, prefs, alreadyAllowed};
    }

    await step('olderDownloadRecords', async () => {
      const {queue, folder, prefs, alreadyAllowed} = await openFixtureDownloadRecords();
      const marker = 'naru-archive-index-';
      const names = Array.from({length:201},(_,i)=>marker + String(i).padStart(3,'0') + '.txt');
      const url = fixture.endpoint + '/finished-downloads/archive-note.txt';
      const download = file => queue.evaluate('chrome.downloads.download(' + JSON.stringify({url,filename:file,saveAs:false}) + ')');
      try {
        const oldest = await download(names[0]);
        const file = await until('First archive download complete',() => queue.evaluate('chrome.downloads.search({id:' + oldest + '}).then(r=>r[0]?.state==="complete" && r[0].filename)'));
        check(path.resolve(file).toLowerCase()===path.join(folder,names[0]).toLowerCase(),'Unexpected archive fixture path');
        for (let i=1;i<names.length;i+=8) await Promise.all(names.slice(i,i+8).map(download));
        await until('201 small fixture downloads complete',() => queue.evaluate('chrome.downloads.search({url:' + JSON.stringify(url) + ',state:"complete",limit:202}).then(r=>r.length===201)'),60000);
        await queue.typeInto('#dr-query',marker);
        await queue.click('#dr-submit');
        const shown = () => queue.evaluate("Array.from(document.querySelectorAll('#dr-list .dq-name'), el => el.textContent)");
        for (let count=20;count<=200;count+=20) {
          await until('Show '+count+' records',async()=>(await shown()).length===count);
          if (count===200) check(!(await shown()).includes(names[0]),'Oldest download already in newest 200');
          await queue.click('#dr-more');
        }
        await until('Oldest file visible after the second browser lookup',async()=>(await shown()).length===201);
        const list = await shown();
        check(list.at(-1)===names[0] && new Set(list).size===201,'Wrong order or repeated file');
        await queue.typeInto('#dr-query',names[0]);
        await queue.click('#dr-submit');
        await until('Filename search narrowed to older file',async()=>{ const matches=await shown();return matches.length===1 && matches[0]===names[0]; });
        report.olderDownloadRecords={downloadCount:201,initiallyVisible:20,previousLimitPassed:200,oldestFound:true,noDuplicateRows:true,narrowedToOldestFile:true};
      } finally {
        if(!alreadyAllowed) await queue.evaluate("chrome.permissions.remove({permissions:['downloads']})");
        await prefs.send('Page.close').catch(()=>{});
      }
    });

    await step('saveAsDownload', async () => {
      const {queue, folder, prefs, alreadyAllowed} = await openFixtureDownloadRecords();
      const initialFiles = fs.readdirSync(folder).sort();
      const destination = path.join(fixtureRoot,'save-as-choice');
      fs.mkdirSync(destination);
      const cookiePage = await H.openTab(port,fixture.endpoint + '/download-session/start');
      const chosen = path.join(destination,'naru-renamed.txt');
      const url = fixture.endpoint + '/download-session/report.txt';
      try {
        const account = (await H.attach(port, t => t.id === cookiePage.id,'Disposable download session')).cdp;
        try { await until('Fixture member page loaded', () => account.evaluate("document.title === 'Fixture member area'")); }
        finally { account.close(); }
        await queue.send('Page.bringToFront');
        await until('Save As form available', () => visible(queue,'#dq-save-as'));
        await queue.typeInto('#dq-url',url);
        await queue.click('#dq-save-as');
        const accepted = await nativeMenuAction(queue,'DownloadSave');
        check(accepted === 'invoked','Save As dialog: ' + accepted + '; authorized=' + (fixture.calls.downloadAuthorized || 0) + ', denied=' + (fixture.calls.downloadDenied || 0));
        const record = await until('Completed download at the chosen location',() => queue.evaluate(
          'chrome.downloads.search({url:' + JSON.stringify(url) + '}).then(r=>r.find(x=>x.state==="complete")?.filename)'));
        const relative = path.relative(fixtureRoot,path.resolve(record));
        check(path.resolve(record).toLowerCase() === chosen.toLowerCase(),'Unexpected download destination: ' + (relative.startsWith('..') ? path.basename(record) : relative));
        check(fs.readFileSync(chosen,'utf8') === 'Naru member download fixture\n','Saved payload differs from member fixture');
        await queue.typeInto('#dq-url',url+'?cancel');
        await queue.click('#dq-save-as');
        const cancelled = await nativeMenuAction(queue,'CancelDownload');
        check(cancelled === 'invoked','Cancel Save As dialog: ' + cancelled);
        await until('Save As usable again after cancel',() => visible(queue,'#dq-save-as:enabled'));
        check(JSON.stringify(fs.readdirSync(folder).sort()) === JSON.stringify(initialFiles) && fs.readdirSync(destination).length === 1,'Cancel created a file');
        report.saveAsDownload={nativeDialog:true,customFolder:true,renamedFile:true,matchedSessionProtectedContent:true,cancelLeftNoFile:true};
      } finally {
        if (!alreadyAllowed) await queue.evaluate("chrome.permissions.remove({permissions:['downloads']})");
        await prefs.send('Page.close').catch(()=>{});
      }
    });

    await step('downloadFolderLink', async () => {
      const { queue, folder, prefs, alreadyAllowed } = await openFixtureDownloadRecords();
      prefs.close();
      const name = 'naru-folder-link.txt';
      const options = {url:fixture.endpoint + '/finished-downloads/naru-keep-2026.html',filename:name,saveAs:false};
      const id = await queue.evaluate('chrome.downloads.download(' + JSON.stringify(options) + ')');
      const saved = await until('Folder action fixture completed', () => queue.evaluate(
        'chrome.downloads.search({id:' + id + '}).then(r => r[0]?.state === "complete" && r[0].filename)'));
      check(path.resolve(saved).toLowerCase() === path.join(folder,name).toLowerCase(), 'Unexpected fixture destination');
      const action = '#dr-list button[aria-label*="저장 폴더 열기"]';
      await queue.typeInto('#dr-query',name);
      await queue.click('#dr-submit');
      await until('Available folder action',() => visible(queue,action + ':not(:disabled)'));
      // Remove only the isolated fixture file via its Chromium download ID.
      await queue.evaluate('chrome.downloads.removeFile(' + id + ')');
      await until('File absence reported',() => queue.evaluate('chrome.downloads.search({id:'+id+'}).then(r=>r[0]?.exists === false)'));
      await queue.click('#dr-submit');
      await until('Folder action disabled for a missing file',() => visible(queue,action + ':disabled'));
      await queue.evaluate('chrome.downloads.erase({id:'+id+'})');
      if (!alreadyAllowed) await queue.evaluate("chrome.permissions.remove({permissions:['downloads']})");
      report.downloadFolderLink = {nativeApiAvailable:true,existingFileActionVisible:true,missingFileActionDisabled:true};
    });

    await step('completedDownloadRecords', async () => {
      const {queue, folder, prefs} = await openFixtureDownloadRecords();
      try {
        const names = ['naru-receipt-2026.html','naru-keep-2026.html'];
        const ids = [];
        const saved = [];
        for (const name of names) {
          const url = fixture.endpoint + '/finished-downloads/' + name;
          const id = await queue.evaluate('chrome.downloads.download('+JSON.stringify({url, filename:name, saveAs:false})+')');
          const file = await until('Completed fixture in isolated directory', () => queue.evaluate(
            'chrome.downloads.search({id:'+id+'}).then(r=>r[0]?.state==="complete" && r[0].filename)'));
          check(path.resolve(file).toLowerCase() === path.join(folder,name).toLowerCase(), 'Unexpected fixture output location');
          ids.push(id);
          saved.push(fs.readFileSync(file));
        }
        await queue.typeInto('#dr-query', 'ReCeIpT');
        await queue.click('#dr-submit');
        await until('Filename search returned just the chosen row',()=>queue.evaluate("document.querySelectorAll('#dr-list li').length===1 && document.querySelector('#dr-list .dq-name')?.textContent==='naru-receipt-2026.html'"));
        const remove = '#dr-list button[aria-label]';
        const dialog = '#dr-list [role=alertdialog]:not([hidden])';
        await queue.click(remove);
        await queue.click(dialog + ' button:first-child');
        check(await queue.evaluate('chrome.downloads.search({id:'+ids[0]+'}).then(r=>r.length===1)'), 'Cancel removed the record');
        await queue.click(remove);
        await queue.click(dialog + ' .dq-danger');
        await until('Selected history row removed',()=>queue.evaluate("document.querySelectorAll('#dr-list li').length===0 && document.querySelector('#dr-status').textContent.includes('지웠습니다')"));
        check(await queue.evaluate('chrome.downloads.search({id:'+ids[0]+'}).then(r=>r.length===0)'),'Selected record still exists');
        check(await queue.evaluate('chrome.downloads.search({id:'+ids[1]+'}).then(r=>r[0]?.state==="complete")'),'Other download record lost');
        for (const [i,name] of names.entries()) check(fs.readFileSync(path.join(folder,name)).equals(saved[i]),'File content changed');
        const pageNames = Array.from({length:21}, (_, i) => 'naru-page-record-' + String(i + 1).padStart(2,'0') + '.txt');
        for (const name of pageNames) {
          const options = {url:fixture.endpoint + '/finished-downloads/naru-keep-2026.html',filename:name,saveAs:false};
          await queue.evaluate('chrome.downloads.download(' + JSON.stringify(options) + ')');
        }
        await until('21 short fixture downloads finished', () => queue.evaluate("chrome.downloads.search({state:'complete',filenameRegex:'naru-page-record-'}).then(rows=>rows.length===21)"));
        await queue.typeInto('#dr-query', 'naru-page-record');
        await queue.click('#dr-submit');
        const listed = () => queue.evaluate("Array.from(document.querySelectorAll('#dr-list .dq-name'), el=>el.textContent)");
        await until('First 20 matching downloads visible', async () => (await listed()).length===20 && await visible(queue,'#dr-more'));
        const firstPage = await listed();
        await queue.click('#dr-more');
        const all = await listed();
        check(all.length===21 && new Set(all).size===21 && firstPage.every((name,i)=>all[i]===name)
          && pageNames.every(name=>all.includes(name)) && !(await visible(queue,'#dr-more')), 'Paging lost, reordered or repeated a record');
        await queue.typeInto('#dr-query','naru-page-record-21');
        await queue.click('#dr-submit');
        await until('A narrowed search resets the visible page',async () => (await listed()).join('')===pageNames[20]);
        report.completedDownloadRecords = {matchedByName:true,cancelPreservedRecord:true,removedSelectedRecord:true,otherRecordPreserved:true,filesPreserved:2,pages:[20,1],distinctDownloads:21,narrowedSearchReset:true};
      } finally { prefs.close(); }
    });

    await step('activeDownloadQueue', async () => {
      const queue = await page('download-queue');
      await until('Permission button ready', () => visible(queue,'#dq-grant'));
      const allowed = () => queue.evaluate("chrome.permissions.contains({permissions:['downloads']})");
      check(!await allowed(), 'Downloads permission unexpectedly pre-granted');
      await queue.evaluate("document.querySelector('#dq-grant').click()", {gesture:true});
      if (!await allowed()) await nativeMenuAction(queue, 'ExtensionPermission');
      await until('Downloads permission active', allowed);
      const folder = path.join(profile,'queue-test-downloads');
      await queue.send('Browser.setDownloadBehavior',{behavior:'allow',downloadPath:folder});
      const id = await queue.evaluate(`chrome.downloads.download({url:${JSON.stringify(fixture.endpoint + '/queue-fixture/slow.bin')},saveAs:false})`);
      const state = () => queue.evaluate(`chrome.downloads.search({id:${id}}).then(hits => hits[0] && ({paused:hits[0].paused,state:hits[0].state,bytes:hits[0].bytesReceived,error:hits[0].error,local:hits[0].filename}))`);
      const button = word => queue.evaluate(`(() => {const el=[...document.querySelectorAll('#dq-list button')].find(b => b.textContent.trim().endsWith(${JSON.stringify(word)}) && !b.disabled && b.getClientRects().length); if(el) el.click(); return !!el;})()`,{gesture:true});
      await until('Bytes received in isolated download folder', async () => {const d=await state(); return d?.bytes>0 && path.resolve(d.local).startsWith(path.resolve(folder)+path.sep);});
      await until('Pause action', () => button('일시중지'));
      await until('Native transfer paused', async () => (await state())?.paused);
      const paused = (await state()).bytes;
      await until('Resume action', () => button('이어받기'));
      await until('More bytes arrived after resume', async () => {const d=await state();return d && !d.paused && d.bytes>paused;});
      await until('Cancel action', () => button('취소…'));
      await until('Named inline confirmation', () => queue.evaluate("document.querySelector('#dq-list [role=alertdialog]')?.textContent.includes('queue-sample.bin') || [...document.querySelectorAll('#dq-list button')].some(b=>b.getClientRects().length && b.textContent.includes('queue-sample.bin') && b.textContent.endsWith('취소하기'))"));
      check((await state()).state==='in_progress','Download stopped before confirmation');
      await until('Confirm cancellation', () => button('취소하기'));
      await until('Native download cancelled', async () => {const d=await state();return d?.state==='interrupted' && d.error==='USER_CANCELED';});
      await until('Finished item left the queue', () => queue.evaluate("document.querySelectorAll('#dq-list li').length===0"));
      report.activeDownloadQueue={optionalPermission:true, paused:true, resumedAndReceivedMoreBytes:true, confirmationBeforeCancel:true, nativeResult:'USER_CANCELED'};
    });

    await step('historyNextPage', async () => {
      const visits = await page('history-visits');
      await until('History API ready', () => visits.evaluate("typeof chrome.history?.addUrl === 'function' && !!document.querySelector('#hv-more')"));
      const urls = Array.from({length: 104}, (_, i) => fixture.endpoint + '/naru-history-pages/entry-' + i);
      await visits.evaluate(`(async () => { for (const url of ${JSON.stringify(urls)}) await chrome.history.addUrl({url}); })()`);
      const query = async text => visits.evaluate(`(() => {
        const box = document.getElementById('hv-query');
        box.value = ${JSON.stringify(text)};
        box.dispatchEvent(new KeyboardEvent('keydown', {key:'Enter', bubbles:true}));
      })()`);
      const resultCount = () => visits.evaluate("document.querySelectorAll('#hv-results [data-url]').length");
      await query('naru-history-pages');
      await until('First hundred matching URLs', async () => await resultCount() === 100 && await visible(visits, '#hv-more'));
      const downloads = path.join(profile, 'history-range-export');
      fs.mkdirSync(downloads);
      await visits.send('Browser.setDownloadBehavior', {behavior:'allow', downloadPath:downloads});
      try {
        await visits.click('#he-build-all');
        await until('Full filtered range ready to export', () => visible(visits, '#he-download:enabled'));
        check(await resultCount() === 100 && fs.readdirSync(downloads).length === 0, 'Preview changed the page or started a download');
        await visits.click('#he-download');
        const saved = await until('Filtered history downloaded', () => fs.readdirSync(downloads).find(name => name.endsWith('.json')));
        const rows = JSON.parse(fs.readFileSync(path.join(downloads, saved), 'utf8'))['Browser History'];
        const exported = new Set(rows.map(row => row.url));
        check(exported.size === urls.length && urls.every(url => exported.has(url)), 'Full filter export missed an address or included an unrelated page');
        const original = await visits.evaluate('chrome.history.getVisits({url:' + JSON.stringify(urls[0]) + '})');
        check(rows.some(row => row.url === urls[0] && original.some(visit => Math.round(visit.visitTime * 1000) === row.time_usec)), 'Original visit time changed');
        report.historyRangeExport = {visibleBeforeSave:100, exportedAddresses:exported.size, matchedOriginalVisitTime:true, previewWroteNothing:true};
      } finally {
        await visits.send('Browser.setDownloadBehavior', {behavior:'default'});
      }
      await visits.click('#hv-more');
      await until('Older matching visits included', async () => await resultCount() === urls.length);
      const listed = await visits.evaluate("Array.from(document.querySelectorAll('#hv-results [data-url]'), b => b.dataset.url)");
      check(new Set(listed).size === urls.length && urls.every(url => listed.includes(url)), 'Missing or duplicate addresses in expanded view');
      check(!await visible(visits, '#hv-more'), 'Unexpected extra history page');
      await query('entry-103');
      await until('New query starts fresh', async () => await resultCount() === 1 && !await visible(visits, '#hv-more'));
      report.historyNextPage = {firstPage:100, afterMore:listed.length, distinct:new Set(listed).size, filtered:1};
    });

    await step('deleteHistoryRange', async () => {
      const visits = await page('history-visits');
      await until('History range controls ready',()=>visits.evaluate("typeof chrome.history?.deleteRange === 'function' && !!document.querySelector('#hv-range-delete')"));
      const urls = [fixture.endpoint + '/naru-range-fixture/a', fixture.endpoint + '/naru-range-fixture/b'];
      await visits.evaluate(`(async()=>{for(const url of ${JSON.stringify(urls)}) await chrome.history.addUrl({url});})()`);
      const found = () => visits.evaluate(`Promise.all(${JSON.stringify(urls)}.map(url=>chrome.history.getVisits({url}))).then(r=>r.filter(visits=>visits.length).length)`);
      const enabled = selector => visits.evaluate(`(() => {const e=document.querySelector(${JSON.stringify(selector)});return e && !e.disabled && e.getClientRects().length>0;})()`);
      const deletion = '#hv-range-delete', yes = '#hv-range-confirm-yes';
      async function request() {
        await until('Period deletion enabled',()=>enabled(deletion));
        await visits.click(deletion);
        await until('Confirm exact range',()=>enabled(yes));
      }
      await visits.click('#hv-month');
      await until('Month preset selected',()=>visits.evaluate("document.querySelector('#hv-month').getAttribute('aria-pressed')==='true'"));
      const yesterday = await visits.evaluate("(() => {const d=new Date(); d.setDate(d.getDate()-1); return [d.getFullYear(), d.getMonth()+1, d.getDate()].map(n=>String(n).padStart(2,'0')).join('-');})()");
      await visits.click('#hv-yesterday');
      await until('Yesterday displayed',()=>visits.evaluate(`document.querySelector('#hv-range-label').textContent.includes(${JSON.stringify(yesterday)})`));
      await request(); await visits.click(yes);
      await until('Yesterday deletion completed',()=>enabled(deletion));
      check(await found()===2,'Clearing yesterday removed visits made today');
      await visits.click('#hv-today');
      await request(); await visits.click('#hv-range-confirm-cancel');
      check(await found()===2,'Cancelling changed history');
      await request(); await visits.click(yes);
      await until('Today removed both fixture visits',async ()=>await found()===0);
      report.deleteHistoryRange = {localCalendarDays:true,outsideRangePreserved:2,cancelPreserved:2,confirmedRemoved:2};
    });

    await step('deleteHistoryUrl', async () => {
      const visits = await page('history-visits');
      await until('History detail page initialized',() => visits.evaluate("typeof chrome.history?.addUrl === 'function' && !!document.querySelector('#hv-today')"));
      const target = fixture.endpoint + '/native-tabs/history-day?item=a';
      const sibling = fixture.endpoint + '/native-tabs/history-day?item=b';
      await visits.evaluate(`(async () => {for (const url of ${JSON.stringify([target,sibling])}) await chrome.history.addUrl({url});})()`);
      const start = await page('newtab');
      await until('Local search ready',() => visible(start,ROLE('local-search-toggle')));
      await start.click(ROLE('local-search-toggle'));
      await fill(start,{'local-search-input':'history-day?item='});
      const matches = () => start.evaluate(`Array.from(document.querySelectorAll('[data-role="local-search-item"][data-source="history"]'), row => row.textContent)`);
      await until('Both fixture URLs in search',async () => (await matches()).length === 2);
      await visits.send('Page.bringToFront');
      await visits.click('#hv-today');
      const row = '#hv-results button[data-url=' + JSON.stringify(target) + ']';
      await until('Selected fixture URL listed',() => visible(visits,row));
      await visits.click(row);
      await visits.click('#hv-delete');
      await until('Exact URL shown in confirmation',() => visits.evaluate('document.querySelector("#hv-confirm-url").textContent === ' + JSON.stringify(target)));
      await visits.click('#hv-confirm-cancel');
      const counts = () => visits.evaluate(`Promise.all(${JSON.stringify([target,sibling])}.map(url=>chrome.history.getVisits({url}).then(visits=>visits.length)))`);
      const before = await counts();
      check(before.every(n=>n>0),'Cancelling unexpectedly removed history');
      await visits.click('#hv-delete');
      await visits.click('#hv-confirm-yes');
      await until('Selected URL removed and sibling intact',async () => {
        const [removed,kept] = await counts();
        return removed===0 && kept===before[1] && !await visible(visits,row);
      });
      await start.send('Page.bringToFront');
      await until('Local search drops the deleted history row without retyping',async () => {
        const entries = await matches(); return entries.length === 1 && entries[0].includes('item=b');
      });
      report.deleteHistoryUrl = {cancelKeptBoth:true,confirmedRemovedExactUrl:true,sameOriginSiblingKept:true,openSearchRefreshed:true};
    });

    await step('historyVisits', async () => {
      const settings = await page('settings');
      const url = fixture.endpoint + '/native-tabs/history-day';
      const nav = 'a[href="#browser-data"]';
      await until('Settings navigation loaded', () => visible(settings,'[data-role="settings-nav"] a[aria-current="page"]'));
      await settings.click(nav);
      await until('History entry available', () => visible(settings, ROLE('open-history-visits')));
      await settings.evaluate(`chrome.history.addUrl({url:${JSON.stringify(url)}})`);
      await settings.click(ROLE('open-history-visits'));
      const visits = await page('history-visits',false);
      await until('History page ready', () => visible(visits,'#hv-today'));
      await visits.click('#hv-today');
      await fill(visits, {'hv-query':'history-day'});
      const row = '#hv-results button[data-url=' + JSON.stringify(url) + ']';
      await until('Visited address found today', () => visible(visits,row));
      await visits.click(row);
      await until('Visit times and destination match', () => visits.evaluate(`document.querySelectorAll('#hv-detail-list li').length > 0 && document.querySelector('#hv-open').href === ${JSON.stringify(url)}`));
      const sibling = url + '-second';
      const links = () => visits.evaluate("Array.from(document.querySelectorAll('#hv-timeline-list a'), a => a.href)");
      const addVisit = target => settings.evaluate(`chrome.history.addUrl({url:${JSON.stringify(target)}})`);
      await visits.click('#hv-timeline > summary');
      await until('Timeline shows the first visit', async () => (await links()).includes(url));
      await addVisit(sibling);
      await until('Timeline receives a second address', async () => (await links())[0] === sibling);
      await addVisit(url);
      await until('A return visit stays separate and chronological', async () => {
        const rows = await links();
        return rows.length === 3 && rows[0] === url && rows[1] === sibling && rows[2] === url;
      });
      await fill(visits, {'hv-query':'history-day-second'});
      await until('Timeline follows the text filter', async () => {
        const rows = await links(); return rows.length === 1 && rows[0] === sibling;
      });
      await settings.evaluate(`chrome.history.deleteUrl({url:${JSON.stringify(sibling)}})`);
      await until('External deletion removes timeline entry', () => visits.evaluate("!document.querySelector('#hv-timeline-list a') && document.querySelector('#hv-timeline-status').textContent.includes('없습니다')"));
      await fill(visits, {'hv-query':'history-day'});
      await until('Other visits remain intact', async () => (await links()).length === 2);
      await visits.click('#hv-custom');
      await fill(visits, {'hv-from':'2000-01-01','hv-to':'2000-01-02'});
      await visits.click('#hv-apply');
      await until('Older dates exclude today', () => visits.evaluate("document.querySelector('#hv-status')?.textContent.includes('없습니다') && !document.querySelector('#hv-results button') && !document.querySelector('#hv-timeline-list a') && document.querySelector('#hv-timeline-status').textContent.includes('없습니다')"));
      report.historyTimeline = { distinctPages: 2, interleavedVisits: 3, liveAdd: true, liveDelete: true, textAndDateFilters: true };
    });

    await step('memoryFileImport', async () => {
      const settings = await page('settings', initialPage !== 'settings');
      await until('Memory settings link ready', () => visible(settings, 'a[href="#memory"]'));
      await settings.click('a[href="#memory"]');
      await settings.click(ROLE('memory-import-open'));
      const markdown = '- 파일에서 읽은 기억\n- 가져오기 전에 고칠 기억';
      const source = path.join(fixtureRoot, '기억 가져오기.md');
      fs.writeFileSync(source, markdown);
      const { root } = await settings.send('DOM.getDocument');
      const { nodeId } = await settings.send('DOM.querySelector', { nodeId: root.nodeId, selector: ROLE('memory-import-file') });
      await settings.send('DOM.setFileInputFiles', { nodeId, files: [source] });
      await until('Markdown ready to review', () => settings.evaluate(`document.querySelector('[data-role="memory-import-text"]').value === ${JSON.stringify(markdown)}`));
      const saved = async () => (await A.stateOf(settings)).ai.memory.items.map(item => item.text);
      check(!(await saved()).includes('파일에서 읽은 기억'), 'Selecting a memory file wrote a memory');
      await settings.evaluate(`(() => { const box = document.querySelector('[data-role="memory-import-text"]'); box.value = box.value.replace('가져오기 전에 고칠 기억','고친 뒤 저장한 기억'); box.dispatchEvent(new Event('input',{bubbles:true})); })()`);
      await settings.click(ROLE('memory-import-send'));
      await until('Edited memories saved', async () => { const rows = await saved(); return rows.includes('파일에서 읽은 기억') && rows.includes('고친 뒤 저장한 기억') && !rows.includes('가져오기 전에 고칠 기억'); });
      report.memoryFileImport = { selectedDiskFile:true, reviewedBeforeSaving:true, savedEditedText:true };
    });

    await step('archivedChatRestore', async () => {
      const chat = await page('conversation');
      const state = async () => (await A.stateOf(chat)).ai.workspace;
      const command = msg => A.commandOf(chat,msg);
      await until('Conversation workspace ready', async () => (await state()).ready);
      check((await command({type:'ai_new_conversation',project_id:null})).ok, 'Could not create archive fixture');
      const id = (await state()).active_id;
      check(id && (await command({type:'ai_rename_conversation',id,title:'보관함에서 복원할 대화'})).ok, 'Could not name the archive fixture');
      check((await command({type:'ai_archive_conversation',id,archived:true})).ok, 'Could not archive fixture');
      check((await command({type:'ai_new_conversation',project_id:null})).ok,'Could not open a separate chat');
      const current = (await state()).active_id;
      check(current && current !== id,'Missing second conversation');
      await chat.click(ROLE('list-filter'));
      await chat.click('[data-role="list-view-option"][data-value="archived"]');
      const row = `li[data-id="${id}"]`;
      await until('Archived conversation title visible', () => visible(chat, row + ' ' + ROLE('archived-title')));
      await chat.click(row + ' ' + ROLE('restore-archived-chat'));
      await until('Restored in place', async () => {
        const w = await state();
        return w.active_id === current && w.conversations.some(c => c.id === id && !c.archived)
          && !await visible(chat, row + ' ' + ROLE('restore-archived-chat'));
      });
      await chat.click(ROLE('list-filter'));
      await chat.click('[data-role="list-view-option"][data-value="normal"]');
      await until('Restored conversation in normal list', () => visible(chat,row + ' ' + ROLE('select')));
      report.archivedChatRestore = {restoredInSidebar:true,activeChatPreserved:true,listedWithActiveConversations:true};
    });

    await step('memorySearch', async () => {
      const settings = await page('settings');
      await until('Memory settings',() => visible(settings,'a[href="#memory"]'));
      await settings.click('a[href="#memory"]');
      const input = ROLE('memory-add-text'), query = ROLE('memory-search'), list = ROLE('memory-list');
      await until('Memory editor ready',() => visible(settings,input));
      await settings.typeInto(input,'한글   편집 메모');
      await settings.click(ROLE('memory-add-save'));
      const matches = () => settings.evaluate('document.querySelector(' + JSON.stringify(list) + ').children.length');
      await until('Saved memory appears',async () => (await matches()) === 1);
      await settings.typeInto(input,'작성 중인 메모');
      await settings.typeInto(query,'일치하지 않음');
      await until('Empty search results',async () => (await matches()) === 0 && await visible(settings,ROLE('memory-empty')));
      await settings.typeInto(query,'한글 편집'.normalize('NFD'));
      await until('Korean result found',async () => (await matches()) === 1);
      check(await settings.evaluate('document.querySelector(' + JSON.stringify(input) + ').value') === '작성 중인 메모','Searching discarded the unfinished memory');
      report.memorySearch = {decomposedHangul:true,foldedWhitespace:true,draftPreserved:true};
    });

    await step('automaticPipPermission', async () => {
      const settings = await page('settings');
      await until('Browser settings loaded', () => visible(settings, '[data-role="settings-nav"] a[aria-current="page"]'));
      await settings.click('a[href="#permissions"]');
      await until('PiP settings visible', () => visible(settings, ROLE('open-native-auto-pip')));
      await settings.click(ROLE('open-native-auto-pip'));
      const url = 'chrome://settings/content/autoPictureInPicture';
      const native = (await H.attach(port, target => target.url === url, 'Native automatic PiP settings')).cdp;
      clients.push(native);
      const controls = () => native.evaluate(`(() => {
        const roots = [document], found = [];
        for (const root of roots) for (const el of root.querySelectorAll('*')) {
          if (el.shadowRoot) roots.push(el.shadowRoot);
          if (el.matches('cr-radio-button,settings-collapse-radio-button,controlled-radio-button') && el.getBoundingClientRect().width) {
            found.push({ tag:el.localName, id:el.id, name:String(el.name || ''), checked:el.checked === true });
          }
        }
        return found;
      })()`);
      const before = await until('Native allow and block options', async () => {
        const items = await controls();
        return items.length >= 2 && items.some(item => item.checked) && items;
      }, 12000);
      const chosen = before.find(option => !option.checked);
      check(chosen && chosen.id, 'No selectable alternative permission');
      await native.evaluate(`(() => {
        const roots = [document];
        for (const root of roots) for (const el of root.querySelectorAll('*')) {
          if (el.shadowRoot) roots.push(el.shadowRoot);
          if (el.localName === ${JSON.stringify(chosen.tag)} && el.id === ${JSON.stringify(chosen.id)} && el.getBoundingClientRect().width) { el.click(); return true; }
        }
        return false;
      })()`);
      const selected = () => controls().then(items => items.some(e => e.id === chosen.id && e.checked));
      await until('Native PiP permission changed', selected);
      await native.send('Page.reload');
      await until('Native PiP permission retained after reload', selected);
      report.automaticPipPermission = {nativeRoute:url, changedControl:chosen.id, retainedAfterReload:true};
    });

    await step('memorySaver',async () => {
      const settings=await page('settings');
      await until('General settings loaded',()=>visible(settings,'a[href="#general"]'));
      await settings.click('a[href="#general"]');
      await settings.click(ROLE('open-native-performance'));
      const url='chrome://settings/performance';
      const {cdp}=await H.attach(port,t=>t.url===url,'Native performance settings');
      clients.push(cdp);
      const key='performance_tuning.high_efficiency_mode.state';
      const pref=()=>cdp.evaluate('new Promise(resolve=>chrome.settingsPrivate.getPref('+JSON.stringify(key)+',p=>resolve(p.value)))');
      const findControl = (click=false) => cdp.evaluate(`(() => {
        const roots=[document];
        for (const root of roots) for (const el of root.querySelectorAll('*')) {
          if (el.shadowRoot) roots.push(el.shadowRoot);
          if (el.localName==='settings-toggle-button' && el.pref?.key===${JSON.stringify(key)} && el.getClientRects().length) {
            if (${click}) el.click();
            return true;
          }
        }
        return false;
      })()`);
      await until('Memory Saver control available',()=>findControl());
      const original=await pref();
      check(Number.isInteger(original), 'Native Memory Saver preference missing');
      check(await findControl(true), 'Could not select the Memory Saver control');
      const changed=await until('Native preference changed', async()=>{
        const value=await pref(); return value!==original ? {value} : null;
      });
      await cdp.send('Page.reload');
      await until('Performance settings reloaded',()=>findControl());
      check(await pref()===changed.value,'Memory Saver choice did not survive reopening settings');
      const exceptions = await cdp.evaluate(`(() => {
        const roots=[document], tags=new Set();
        for(const root of roots) for(const el of root.querySelectorAll('*')){
          if(el.shadowRoot) roots.push(el.shadowRoot);
          if(el.getClientRects().length && /discarding|exception|exclusion|always.?active/i.test(el.localName+' '+el.id)) tags.add(el.localName+':'+el.id);
        }
        return [...tags];
      })()`);
      check(exceptions.length>0,'Always-active site exceptions missing from the performance page');
      report.memorySaver={openedFromSettings:true,nativeControlChanged:true,persistedOnReload:true,exceptions};
    });

    await step('nativeSettings', async () => {
      const settings = await page('settings');
      await until('General settings link', () => visible(settings, 'a[href="#general"]'));
      await settings.click('a[href="#general"]');
      for (const [role, path] of [['search-engines','searchEngines'],['languages','languages'],['download-location','downloads']]) {
        await settings.click(ROLE('open-native-' + role));
        const {cdp} = await H.attach(port, t => t.url === 'chrome://settings/' + path, 'Native ' + path);
        clients.push(cdp);
        await until('Settings document ready ' + path, () => cdp.evaluate("document.readyState === 'complete' && !!document.querySelector('settings-ui')"));
        if (path !== 'downloads') continue;
        const pref = () => cdp.evaluate(`new Promise(resolve => chrome.settingsPrivate.getPref('download.prompt_for_download', p => resolve(p.value)))`);
        const initial = await pref();
        check(typeof initial === 'boolean', 'Download location prompt missing');
        const changed = await cdp.evaluate(`(() => {
          const roots = [document];
          for (const root of roots) {
            for (const el of root.querySelectorAll('*')) {
              if (el.pref?.key === 'download.prompt_for_download' && el.tagName.includes('TOGGLE')) { el.click(); return true; }
              if (el.shadowRoot) roots.push(el.shadowRoot);
            }
          }
          return false;
        })()`);
        check(changed, 'Download prompt control missing');
        await until('Download prompt saved in disposable profile', async () => (await pref()) === !initial);
      }
    });

    await step(selected.has('pickedTabPreview') ? 'pickedTabPreview' : 'tabPreviewPip', async () => {
      const shell = await page('conversation',initialPage !== 'conversation');
      const toggle = ROLE('tab-preview-toggle');
      await until('Tabs sidebar ready', async () => await visible(shell,toggle) || await visible(shell,ROLE('sidebar-open')));
      if (!await visible(shell,toggle)) await shell.click(ROLE('sidebar-open'));
      const url = fixture.endpoint + '/native-tabs/restore-b';
      const id = await shell.evaluate(`(async () => (await chrome.tabs.create({url:${JSON.stringify(url)},active:false})).id)()`);
      await until('Fixture tab loaded', () => shell.evaluate(`(async () => (await chrome.tabs.get(${id})).title === 'Naru restore-b')()`));
      await shell.evaluate("document.querySelector('[data-role=tab-preview-toggle]').click()",{gesture:true});
      const status = () => shell.evaluate("document.querySelector('[data-role=tab-preview-status]')?.textContent");
      const video = '[data-role=tab-preview-frame] video';
      try {
        await until('Live video track and decoded frames', () => shell.evaluate(`(() => {
          const video = document.querySelector('${video}');
          if (!video || !video.videoWidth || !video.videoHeight) return false;
          const stream = video.srcObject;
          window.__naruPreviewFixtureTrack = stream?.getVideoTracks()[0];
          return stream?.getAudioTracks().length === 0 && window.__naruPreviewFixtureTrack?.getSettings().displaySurface === 'browser';
        })()`),15000);
      } catch (e) {throw new Error(e.message + ' (' + await status() + ')');}
      if (selected.has('tabPreviewPip')) {
        const pip = ROLE('tab-preview-pip');
        await until('Floating preview action available', () => visible(shell, pip + ':not(:disabled)'));
        const floating = () => shell.evaluate(`document.pictureInPictureElement === document.querySelector('${video}')`);
        await shell.click(pip);
        await until('Native PiP displays the selected tab stream', floating);
        await until('PiP control indicates active', () => shell.evaluate("document.querySelector('[data-role=tab-preview-pip]').getAttribute('aria-pressed') === 'true'"));
        await shell.click(pip);
        await until('Video returns inline', () => shell.evaluate("!document.pictureInPictureElement && document.querySelector('[data-role=tab-preview-pip]').getAttribute('aria-pressed') === 'false'"));
        check(await shell.evaluate("window.__naruPreviewFixtureTrack.readyState === 'live'"), 'Returning inline stopped the preview');
        report.tabPreviewPip = {selectedBrowserTrack:true, nativeFloatingVideo:true, toggleReturnedInline:true, trackStillLive:true};
        if (!selected.has('pickedTabPreview')) {
          await shell.click(pip);
          await until('Floated video available to stop', floating);
          await shell.click(toggle);
          await until('Stopping preview exits PiP and ends capture', () => shell.evaluate("!document.pictureInPictureElement && window.__naruPreviewFixtureTrack.readyState === 'ended'"));
          report.tabPreviewPip.stopClosedNativeWindow = true;
          return;
        }
        report.checks.tabPreviewPip = {ok:true};
      }
      // The test picker selects tabs by title. Give that title to the second fixture tab for the next user gesture.
      const original = await H.attach(port,target => target.url === url,'original preview fixture');
      clients.push(original.cdp);
      await original.cdp.evaluate("document.title = 'Naru previous preview'");
      await until('First tab renamed', () => shell.evaluate(`chrome.tabs.get(${id}).then(tab => tab.title === 'Naru previous preview')`));
      const nextUrl = fixture.endpoint + '/preview/second';
      const nextId = await shell.evaluate(`chrome.tabs.create({url:${JSON.stringify(nextUrl)},active:false}).then(tab => tab.id)`);
      await until('Second preview source ready', () => shell.evaluate(`chrome.tabs.get(${nextId}).then(tab => tab.title === 'Naru restore-b')`));
      await shell.evaluate("document.querySelector('[data-role=tab-preview-switch]').click()",{gesture:true});
      await until('Second preview replaced first track', () => shell.evaluate(`(() => {
        const video = document.querySelector('${video}');
        const next = video?.srcObject?.getVideoTracks()[0];
        if (!video?.videoWidth || next?.readyState !== 'live' || window.__naruPreviewFixtureTrack.readyState !== 'ended') return false;
        window.__naruSecondPreviewTrack = next;
        return next.getSettings().displaySurface === 'browser' && video.srcObject.getAudioTracks().length === 0;
      })()`),15000);
      const folder = path.join(profile,'frame-download');
      fs.mkdirSync(folder);
      await shell.send('Browser.setDownloadBehavior',{behavior:'allow',downloadPath:folder});
      await shell.evaluate(`document.querySelector('[data-role=tab-preview-save]').addEventListener('click',() => {
        const v=document.querySelector('${video}'); window.__naruFrameSize=[v.videoWidth,v.videoHeight];
      },{capture:true,once:true})`);
      await shell.click(ROLE('tab-preview-save'));
      const pngName = await until('PNG downloaded on click', () => fs.readdirSync(folder).find(name => name.endsWith('.png')));
      const png = fs.readFileSync(path.join(folder,pngName));
      check(png.subarray(0,8).equals(Buffer.from('89504e470d0a1a0a','hex')),'Invalid PNG signature');
      const width = png.readUInt32BE(16), height = png.readUInt32BE(20);
      const frameSize = await shell.evaluate('window.__naruFrameSize');
      check(width === frameSize[0] && height === frameSize[1],`PNG ${width}x${height}, video at click ${frameSize.join('x')}`);
      const pixel = await shell.evaluate(`(async () => {
        const raw = Uint8Array.from(atob(${JSON.stringify(png.toString('base64'))}),c => c.charCodeAt(0));
        const img = await createImageBitmap(new Blob([raw],{type:'image/png'}));
        const canvas = new OffscreenCanvas(1,1), ctx = canvas.getContext('2d');
        ctx.drawImage(img,Math.floor(img.width/2),Math.floor(img.height/2),1,1,0,0,1,1);
        img.close(); return Array.from(ctx.getImageData(0,0,1,1).data);
      })()`);
      check([221,238,255].every((wanted,i) => Math.abs(pixel[i]-wanted)<12),'PNG missed the second fixture tab background: '+pixel);
      report.previewPng = {width,height,centerPixel:pixel,bytes:png.length};
      await shell.evaluate("document.querySelector('[data-role=tab-preview-toggle]').click()");
      check(await shell.evaluate(`!document.querySelector('${video}') && window.__naruSecondPreviewTrack.readyState === 'ended'`),'Shared track still running');
      report.pickedTabPreview = {surface:'browser',audioTracks:0,decodedFrame:true,switched:true,firstTrackStopped:true,stopped:true,pickerSelection:'fixture-title'};
    });

    await step('selectionTranslation', async () => {
      const chat = await page('conversation',initialPage !== 'conversation');
      await until('Conversation ready',async () => (await A.stateOf(chat)).ai?.workspace?.ready);
      const fresh = await A.commandOf(chat,{type:'ai_new_conversation',project_id:null});
      check(fresh.ok,'Could not create a disposable chat');
      const id = await until('Conversation id',async () => (await A.stateOf(chat)).ai?.workspace?.active_id);
      const url = fixture.endpoint + '/selected-text';
      await chat.evaluate(`chrome.tabs.create({url:${JSON.stringify(url)},active:true})`);
      const {cdp:web} = await H.attach(port,t=>t.url === url,'Selection text fixture');
      clients.push(web);
      const select = name => web.evaluate(`(() => {
        const range = document.createRange(); range.selectNodeContents(document.getElementById(${JSON.stringify(name)}));
        getSelection().removeAllRanges(); getSelection().addRange(range);
      })()`);
      await until('Selection source ready',() => web.evaluate("!!document.getElementById('original')"));
      await select('original');
      const prompt = '[data-role=prompt]';
      await until('Current web tab found', () => chat.evaluate("!!document.querySelector('[data-kind=current-tab]')"));
      await chat.evaluate(`(() => {const el=document.querySelector('${prompt}');el.value='앞 뒤';el.dispatchEvent(new Event('input',{bubbles:true}));el.setSelectionRange(2,2);el.dispatchEvent(new Event('focus'));})()`);
      await until('Translation request action',() => visible(chat,ROLE('attach-translate')));
      await chat.evaluate("(() => { const select = document.querySelector('[data-role=attach-translate-language]'); select.value = 'ja'; select.dispatchEvent(new Event('change',{bubbles:true})); document.querySelector('[data-role=attach-translate]').click(); })()");
      await select('second');
      await chat.evaluate(`document.querySelector('${prompt}').dispatchEvent(new Event('focus'))`);
      const state = await chat.evaluate(`(() => {const root=document.querySelector('[data-kind=pinned]');return {source:root?.title,draft:document.querySelector('${prompt}').value,other:!!document.querySelector('[data-kind=selection]')};})()`);
      check(state.source === 'Original paragraph for translation.' && !state.other,'The pinned source changed after selecting unrelated content');
      check(state.draft.startsWith('앞 ') && state.draft.includes('일본어로 번역') && state.draft.endsWith(' 뒤'),'Draft boundaries lost');
      const rows = await A.commandOf(chat,{type:'ai_session_rows',conversation_id:id,after:null,limit:20});
      check(rows.ok && !rows.rows.some(r=>r.role === 'user'),'Translation request was sent without a submit');
      report.selectionTranslation = {sourcePreserved:true,draftPreserved:true,chosenTargetLanguage:'ja',automaticMessages:0};
    });

    await step('draftPreview', async () => {
      const chat = await page('conversation', initialPage !== 'conversation');
      await until('Conversation renderer loaded', () => chat.evaluate('!!window.NaruSessionView && !!window.NaruDraft'));
      const skill = await A.commandOf(chat, {type:'ai_skills_list'});
      check(skill.ok && skill.skills.some(s => s.name === 'draft-preview' && s.enabled && s.source === 'builtin'), 'Draft skill missing from installed skills');
      const data = {to:['test@example.test'],subject:'회의 시간',body:'목요일 오후 세 시',extra:'원문 확인'};
      const event = {title:'한글 회의',start:'2026-11-21T14:30:00+09:00',end:'2026-11-21T15:00:00+09:00',location:'서울',attendees:['동료']};
      const message = {channel:'#팀',message:'작업 공유\n둘째 줄 🙂',extra:'본문에서 빼는 메타데이터'};
      const block = ['```gmail-draft',JSON.stringify(data),'```','','```calendar-event-draft',JSON.stringify(event),'```','','```slack-message-draft',JSON.stringify(message),'```'].join('\n');
      const rows = [
        {id:1,role:'turn-lifecycle',event:'start',turnId:'draft',runId:'run',timestamp:1000},
        {id:2,role:'user',content:[{type:'text',text:block}],timestamp:1001},
        {id:3,role:'assistant',content:[{type:'text',text:block}],stopReason:'stop',timestamp:1002},
        {id:4,role:'turn-lifecycle',event:'end',turnId:'draft',runId:'run',timestamp:1003},
      ];
      await chat.evaluate(`(() => {
        const rows = ${JSON.stringify(rows)};
        const view = NaruSessionView.createSessionView(document,{send:async command => {
          if(command.type !== 'ai_session_rows') throw Error('Unexpected fixture command');
          return {ok:true,revision:1,rows,more:false};
        }});
        view.el.id = 'transcript-fixture';
        document.body.appendChild(view.el);
        view.render({ai:{workspace:{active_id:'draft',conversations:[]},session:{id:'draft',status:'idle',last_row_id:4}}});
      })()`);
      const selector = '#transcript-fixture [data-role=session-answer-text] [data-type=gmail-draft]';
      await until('Draft rendered in assistant answer', () => visible(chat,selector));
      const shown = await chat.evaluate(`(() => {
        const card = document.querySelector(${JSON.stringify(selector)});
        const details = card.querySelector('details');
        details.querySelector('summary').click();
        const fields = [...card.querySelectorAll('dd')].map(el => el.textContent);
        return {fields,raw:details.open && JSON.parse(details.querySelector('pre').textContent),
          cards: document.querySelectorAll('#transcript-fixture [data-type=gmail-draft]').length};
      })()`);
      check(JSON.stringify(shown.fields) === JSON.stringify([data.to[0],data.subject,data.body]), 'Email fields differ from the fixture');
      check(shown.raw.extra === data.extra && shown.cards === 1, 'Raw data or user/assistant separation failed');
      const calendar = '#transcript-fixture [data-role=session-answer-text] [data-role=calendar-download]';
      check(await chat.evaluate("document.querySelectorAll('#transcript-fixture [data-role=calendar-download]').length===1"),'Calendar action appeared in a user message');
      const output=path.join(profile,'calendar-export');
      fs.mkdirSync(output);
      await chat.send('Browser.setDownloadBehavior',{behavior:'allow',downloadPath:output});
      await chat.click(calendar);
      const file=await until('Calendar event downloaded',()=>fs.readdirSync(output).find(name=>name.endsWith('.ics')));
      const ics=fs.readFileSync(path.join(output,file),'utf8').replace(/\r\n /g,'');
      check(ics.includes('DTSTART:20261121T053000Z') && ics.includes('DTEND:20261121T060000Z') &&
        ics.includes('SUMMARY:한글 회의') && ics.includes('LOCATION:서울'),'Calendar file lost time or Korean text');
      check(!/^(METHOD|ATTENDEE|ORGANIZER)[:;]/m.test(ics),'Calendar file sends an invitation');
      const mail = '#transcript-fixture [data-role=session-answer-text] [data-role=mail-download]';
      check(await chat.evaluate("document.querySelectorAll('#transcript-fixture [data-role=mail-download]').length===1"),'Mail action appeared outside a completed answer');
      await chat.click(mail);
      const emlName=await until('Mail draft downloaded',()=>fs.readdirSync(output).find(name=>name.endsWith('.eml')));
      const eml=fs.readFileSync(path.join(output,emlName),'utf8');
      const [headers,body]=eml.split('\r\n\r\n');
      const subject=/^Subject: =\?UTF-8\?B\?([^?]+)\?=/im.exec(headers);
      check(/^X-Unsent: 1$/im.test(headers) && /^To: test@example\.test$/im.test(headers),'Mail draft lost its recipient or unsent marker');
      check(subject && Buffer.from(subject[1],'base64').toString('utf8')===data.subject && Buffer.from(body,'base64').toString('utf8')===data.body,'Korean mail subject or body changed');
      const textButton = '#transcript-fixture [data-role=session-answer-text] [data-role=body-download]';
      check(await chat.evaluate("document.querySelectorAll('#transcript-fixture [data-role=body-download]').length === 1"), 'Body action appeared outside a completed answer');
      await chat.click(textButton);
      const txtName = await until('Message body downloaded', () => fs.readdirSync(output).find(name => name.endsWith('.txt')));
      check(fs.readFileSync(path.join(output,txtName),'utf8') === message.message, 'Saved body differs from the visible message');
      report.draftPreview = {syntheticTranscript:true,assistantCards:3,plainMessageFile:true,bodyOnly:true,rawPreserved:true,builtinSkill:true,calendarFile:true,offsetPreserved:true,noInvites:true,mailFile:true,mailUnsent:true,mailRecipientAndKoreanText:true};
    });

    await step('skillMention', async () => {
      const chat = await page('conversation', initialPage !== 'conversation');
      await until('Conversation workspace', async () => (await A.stateOf(chat)).ai?.workspace?.ready);
      const created = await A.commandOf(chat, {type:'ai_new_conversation', project_id:null});
      check(created.ok, 'Could not create fixture conversation');
      const id = await until('Active conversation', async () => (await A.stateOf(chat)).ai?.workspace?.active_id);
      const rowCount = async () => {
        const reply = await A.commandOf(chat, {type:'ai_session_rows',conversation_id:id,after:null,limit:30});
        check(reply.ok && Array.isArray(reply.rows), 'Unable to read fixture conversation');
        return reply.rows.filter(row => row.role === 'user').length;
      };
      const before = await rowCount();
      await until('Attachment menu available', () => visible(chat, ROLE('attach-add')));
      await chat.evaluate(`(() => {
        const el = document.querySelector('[data-role=prompt]');
        el.focus(); el.value = '앞 선택 뒤'; el.dispatchEvent(new Event('input',{bubbles:true})); el.setSelectionRange(2,4);
        document.querySelector('[data-role=attach-add]').click();
      })()`);
      await until('Skill menu action', () => visible(chat,ROLE('attach-add-skill')));
      await chat.click(ROLE('attach-add-skill'));
      const option = '[data-role=mention-option][data-skill="visualize"]';
      await until('Built-in skill in menu', () => visible(chat,option));
      await chat.click(option);
      const draft = await chat.evaluate(`(() => {
        const el = document.querySelector('[data-role=prompt]');
        return { value:el.value, caret:el.selectionStart, end:el.selectionEnd, focused:document.activeElement === el };
      })()`);
      const expectedFile = path.join(profile,'naru','ai','skills','builtin','visualize','SKILL.md');
      const link = '[$visualize](<' + expectedFile + '>)';
      check(draft.value === '앞 ' + link + ' 뒤', 'Draft or selected skill path changed unexpectedly');
      check(draft.focused && draft.caret === 2 + link.length && draft.caret === draft.end, 'Caret was not restored');
      check(await rowCount() === before, 'Picking a skill submitted a message');
      report.skillMention = {skill:'visualize', selectedTextReplaced:true, caretRestored:true, userRowsAdded:0};
    });

    await step('buildInfo', async () => {
      const settings = await page('settings', initialPage !== 'settings');
      await until('Mounted settings navigation', () => visible(settings,'[data-role="settings-nav"] a[aria-current="page"]'));
      await settings.evaluate("document.querySelector('a[href=\"#about\"]').click()");
      const label = ROLE('naru-build-version');
      await until('Product version visible', () => visible(settings,label));
      const manifest = await settings.evaluate('chrome.runtime.getManifest()');
      const displayed = await settings.evaluate('document.querySelector(' + JSON.stringify(label) + ').textContent');
      check(displayed === '나루 브라우저 ' + (manifest.version_name || '개발 미리보기'), 'Product version disagrees with the bundle manifest');
      await settings.click(ROLE('open-native-engine-version'));
      const {cdp} = await H.attach(port, target => target.url === 'chrome://version/', 'Chromium version');
      clients.push(cdp);
      const engine = await until('Native engine version number', () => cdp.evaluate("document.getElementById('version')?.textContent.match(/[0-9]+(?:[.][0-9]+){3}/)?.[0]"));
      report.buildInfo = {product:displayed, engine};
    });

    await step('dragTabs', async () => {
      const shell = await page('conversation', initialPage !== 'conversation');
      const list = ROLE('browser-tab-list');
      await until('Tab sidebar initialized', async () => await visible(shell,list) || await visible(shell,ROLE('sidebar-open')));
      if (!await visible(shell,list)) await shell.click(ROLE('sidebar-open'));
      const fixtureUrls = ['tidy-a','tidy-b','restore-a'].map(s => fixture.endpoint + '/native-tabs/' + s);
      const ids = await shell.evaluate(`(async () => {
        const wid = (await chrome.tabs.getCurrent()).windowId, ids = [];
        for (const url of ${JSON.stringify(fixtureUrls)}) ids.push((await chrome.tabs.create({windowId:wid,active:false,url})).id);
        return ids;
      })()`);
      const row = id => list + ' li[data-tab-id="' + id + '"]';
      const grip = row(ids[0]) + ' ' + ROLE('browser-tab-drag');
      await until('Drag grip mounted', () => visible(shell,grip));
      const coords = (selector,edge) => shell.evaluate(`(() => {
        const node = document.querySelector(${JSON.stringify(selector)}); node.scrollIntoView({block:'nearest'});
        const r = node.getBoundingClientRect();
        return {x:Math.floor(r.left + r.width / 2), y: Math.floor(r.top + r.height * ${edge})};
      })()`);
      await until('Fixture tabs loaded', () => shell.evaluate(`(async () => (await Promise.all(${JSON.stringify(ids)}.map(id=>chrome.tabs.get(id)))).every(t=>t.status === 'complete' && t.title.startsWith('Naru ')))()`));
      const start = await coords(grip,0.5);
      let end = start;
      let data;
      shell.listeners.push(m => { if (m.method === 'Input.dragIntercepted') data = m.params.data; });
      await shell.send('Input.setInterceptDrags',{enabled:true});
      try {
        await shell.send('Input.dispatchMouseEvent',{type:'mouseMoved',...start});
        await shell.send('Input.dispatchMouseEvent',{type:'mousePressed',...start,button:'left',buttons:1,clickCount:1});
        await shell.send('Input.dispatchMouseEvent',{type:'mouseMoved',x:start.x+14,y:start.y+5,button:'left',buttons:1});
        await until('Browser started an internal tab drag', () => data,5000);
        end = await until('Third row under pointer', async () => {
          const point = await coords(row(ids[2]),0.82);
          const hit = await shell.evaluate(`document.elementFromPoint(${point.x},${point.y})?.closest('li[data-tab-id]')?.dataset.tabId`);
          return hit === String(ids[2]) && point;
        });
        for (const type of ['dragEnter','dragOver']) await shell.send('Input.dispatchDragEvent',{type,...end,data});
        report.dragCue = await shell.evaluate(`(() => {
          const hit = document.elementFromPoint(${end.x},${end.y})?.closest('li[data-tab-id]');
          return {target:hit?.dataset.tabId, position:hit?.dataset.drop};
        })()`);
        check(report.dragCue?.target === String(ids[2]) && report.dragCue.position === 'after','Insertion cue did not match the intended tab');
        await shell.send('Input.dispatchDragEvent',{type:'drop',...end,data});
      } finally {
        await shell.send('Input.dispatchMouseEvent',{type:'mouseReleased',...end,button:'left',buttons:0,clickCount:1});
        await shell.send('Input.setInterceptDrags',{enabled:false});
      }
      await until('Native order follows drag', () => shell.evaluate(`(async () => {
        const current=await chrome.tabs.getCurrent();
        const sequence=(await chrome.tabs.query({windowId:current.windowId})).sort((a,b)=>a.index-b.index).map(t=>t.id);
        return current.active && sequence.indexOf(${ids[0]}) === sequence.indexOf(${ids[2]}) + 1;
      })()`));
    });

    await step('filterSubscription', async () => {
      const filter = await page('privacy-filter');
      const url = 'https://filters.naru-fixture.invalid/sites.txt';
      const manual = 'keep.naru-fixture.test';
      const domains = () => filter.evaluate("chrome.declarativeNetRequest.getDynamicRules().then(rules => rules.flatMap(rule => rule.condition.requestDomains || []).sort())");
      const match = async expected => JSON.stringify(await domains()) === JSON.stringify(expected.slice().sort());
      await until('Manual filter ready',() => visible(filter,'#pf-domain-add:enabled'));
      await fill(filter,{'pf-domain-input':manual});
      await filter.click('#pf-domain-add');
      await until('Manual domain active',() => match([manual]));
      let fetched = 0;
      let body = manual + '\none.naru-fixture.test\n';
      const listener = event => {
        if (event.method !== 'Fetch.requestPaused' || event.params.request.url !== url) return;
        fetched++;
        filter.send('Fetch.fulfillRequest',{requestId:event.params.requestId,responseCode:200,responseHeaders:[
          {name:'Content-Type',value:'text/plain; charset=utf-8'},{name:'Access-Control-Allow-Origin',value:'*'}],
          body:Buffer.from(body).toString('base64')}).catch(() => {});
      };
      filter.listeners.push(listener);
      await filter.send('Fetch.enable',{patterns:[{urlPattern:url,requestStage:'Request'}]});
      try {
        await fill(filter,{'pf-sub-url':url});
        await filter.click('#pf-sub-preview');
        await until('Reviewed first subscription',() => visible(filter,'#pf-sub-confirm:enabled'));
        check(fetched === 1 && await match([manual]),'Preview changed the active rule');
        await filter.click('#pf-sub-confirm');
        await until('Subscription rule applied',() => match([manual,'one.naru-fixture.test']));
        body = 'two.naru-fixture.test\n';
        await filter.click('#pf-sub-refresh');
        await until('Reviewed subscription update',() => visible(filter,'#pf-sub-confirm:enabled'));
        check(fetched === 2 && await match([manual,'one.naru-fixture.test']),'Refresh applied before confirmation');
        await filter.click('#pf-sub-confirm');
        await until('Refreshed subscription rule',() => match([manual,'two.naru-fixture.test']));
        await filter.click('#pf-sub-disconnect');
        await until('Disconnect confirmation',() => visible(filter,'#pf-sub-disconnect-confirm:enabled'));
        check(await match([manual,'two.naru-fixture.test']),'Opened disconnect confirmation changed rules');
        await filter.click('#pf-sub-disconnect-confirm');
        await until('Only manual domain remains',() => match([manual]));
        check(fetched === 2,'Subscription made an extra request');
        report.filterSubscription={syntheticHttpsResponse:true,explicitFetches:fetched,previewBeforeApply:true,remoteOnlyDomainReplaced:true,manualOverlapPreserved:true,disconnectConfirmed:true};
      } finally {
        filter.listeners.splice(filter.listeners.indexOf(listener),1);
        await filter.send('Fetch.disable');
      }
    });

    await step('privacyFilterFile', async () => {
      const filter = await page('privacy-filter');
      await until('Filter controls ready', () => filter.evaluate("!!document.querySelector('#pf-domain-add:enabled')"));
      const file = path.join(profile,'import-list.txt');
      fs.writeFileSync(file,'# fixture\n0.0.0.0 pixel.naru-target.test\n||例.example^\npixel.naru-target.test\n@@||ignored.example^\n');
      const root = (await filter.send('DOM.getDocument')).root.nodeId;
      const picker = (await filter.send('DOM.querySelector',{nodeId:root,selector:'#pf-import-file'})).nodeId;
      await filter.send('DOM.setFileInputFiles',{nodeId:picker,files:[file]});
      await until('Preview with actionable list', () => filter.evaluate("!document.getElementById('pf-import-preview').hidden && !document.getElementById('pf-import-confirm').disabled"));
      check(!await filter.evaluate("!!document.querySelector('[data-role=remove-domain]')"),'Preview changed the active list');
      await filter.click('#pf-import-confirm');
      await until('Active domains after confirm', () => filter.evaluate("document.querySelectorAll('[data-role=remove-domain]').length === 2"));
      const fixturePort = new URL(fixture.endpoint).port;
      const origin = 'http://source.naru-site.test:' + fixturePort + '/privacy-origin';
      const pixel = 'http://pixel.naru-target.test:' + fixturePort + '/privacy-pixel?filelist';
      await H.openTab(port,origin);
      const web = (await H.attach(port,t => t.url === origin,'Filter fixture')).cdp;
      clients.push(web);
      const blocked = await web.evaluate("new Promise(resolve=>{const img=new Image();img.onload=()=>resolve(false);img.onerror=()=>resolve(true);img.src="+JSON.stringify(pixel)+"})");
      check(blocked,'Imported domain still loaded a cross-site subresource');
      const folder = path.join(profile,'filter-export');
      fs.mkdirSync(folder);
      await filter.send('Browser.setDownloadBehavior',{behavior:'allow',downloadPath:folder});
      try {
        await filter.click('#pf-export');
        const name = await until('Exported filter list', () => fs.readdirSync(folder).find(n=>n.endsWith('.txt')));
        const content = fs.readFileSync(path.join(folder,name),'utf8').split(/\r?\n/).filter(line=>line && !line.startsWith('#'));
        check(content.length === 2 && content.includes('pixel.naru-target.test') && content.includes(new URL('http://例.example').hostname),'Export did not match active domains');
      } finally { await filter.send('Browser.setDownloadBehavior',{behavior:'default'}); }
      report.privacyFilterFile={previewDidNotApply:true,domains:2,blockedCrossSiteImage:true,exportedDomains:2};
    });

    await step('privacyFilter', async () => {
      const settings = await page('settings', initialPage !== 'settings');
      await until('Mounted settings navigation', () => visible(settings,'[data-role="settings-nav"] a[aria-current="page"]'));
      await settings.evaluate("document.querySelector('a[href=\"#browser-data\"]').click()");
      await until('Privacy controls entry visible', () => visible(settings,ROLE('open-privacy-filter')));
      await settings.click(ROLE('open-privacy-filter'));
      const filter = await page('privacy-filter', false);
      await until('Domain controls mounted', () => filter.evaluate("!!document.querySelector('#pf-domain-add:enabled')"));
      const fixturePort = new URL(fixture.endpoint).port;
      const sourceHost = 'source.naru-site.test';
      const blockedHost = 'pixel.naru-target.test';
      const origin = 'http://' + sourceHost + ':' + fixturePort + '/privacy-origin';
      const pixel = 'http://' + blockedHost + ':' + fixturePort + '/privacy-pixel';
      const open = await filter.evaluate(`chrome.tabs.create({url:${JSON.stringify(origin)},active:false})`);
      const {cdp:web} = await H.attach(port, t => t.url === origin, 'Privacy origin');
      clients.push(web);
      await until('Local test origin loaded', () => web.evaluate("document.title === 'Naru privacy origin'"));
      const pixelLoads = suffix => web.evaluate(`new Promise(resolve => {
        const img = new Image(); img.onload = () => resolve(true); img.onerror = () => resolve(false);
        img.src = ${JSON.stringify(pixel + '?')} + ${JSON.stringify(suffix)};
      })`);
      check(await pixelLoads('baseline') && fixture.calls.privacyPixel === 1, 'Initial synthetic request failed');
      const addHost = async (kind, host) => {
        await fill(filter,{['pf-' + kind + '-input']:host});
        await filter.click('#pf-' + kind + '-add');
        await until('Domain was saved by Chromium', () => filter.evaluate(`document.querySelector('#pf-${kind}-list')?.textContent.includes(${JSON.stringify(host)}) && !!document.querySelector('#pf-${kind}-add:enabled')`));
      };
      await addHost('domain',blockedHost);
      check(!await pixelLoads('blocked') && fixture.calls.privacyPixel === 1, 'Third-party request reached the fixture');
      await addHost('exception',sourceHost);
      check(await pixelLoads('exception') && fixture.calls.privacyPixel === 2, 'Initiator exception failed');
      await filter.click(ROLE('remove-exception'));
      await until('Exception removed', () => filter.evaluate("!document.querySelector('#pf-exception-list button') && !!document.querySelector('#pf-pause:enabled')"));
      await filter.click('#pf-pause');
      await until('Native rule paused', () => filter.evaluate("document.querySelector('#pf-pause')?.textContent.includes('다시')"));
      check(await pixelLoads('paused') && fixture.calls.privacyPixel === 3, 'Paused filter still blocked');
      await filter.click('#pf-pause');
      await until('Filter reactivated', () => filter.evaluate("document.querySelector('#pf-pause')?.textContent === '일시 중지' && !document.querySelector('#pf-pause').disabled"));
      const direct = await filter.evaluate(`chrome.tabs.update(${open.id},{url:${JSON.stringify('http://' + blockedHost + ':' + fixturePort + '/privacy-origin')}})`);
      await until('Direct visit to listed host still opens', () => web.evaluate(`location.hostname === ${JSON.stringify(blockedHost)} && document.title === 'Naru privacy origin'`));
      check(direct.id === open.id, 'Unexpected native tab');
    });

    await step('panelTabChange',async () => {
      const setup = await page('settings',initialPage !== 'settings');
      await until('Settings ready for side panel',()=>visible(setup,'[data-role="settings-nav"] a[aria-current="page"]'));
      await setup.click('a[href="#appearance"]');
      const pref = ROLE('panel-tab-change');
      await until('Tab preference is shown',()=>visible(setup,pref));
      await setup.evaluate(`(() => {const e=document.querySelector('${pref}');e.value='new';e.dispatchEvent(new Event('change',{bubbles:true}));})()`);
      await until('Tab preference saved',()=>setup.evaluate("chrome.storage.local.get('naru.panel.tabChange').then(v=>v['naru.panel.tabChange']==='new')"));
      check((await A.commandOf(setup,{type:'ai_new_conversation',project_id:null})).ok,'Could not create the fixture parent');
      const parent = await until('Local v1 parent ready',async ()=>{const ai=(await A.stateOf(setup)).ai;return ai.session?.id===ai.workspace.active_id && ai.session?.id;});
      const pair = await setup.evaluate(`Promise.all(${JSON.stringify(['restore-a','restore-b'].map(name=>fixture.endpoint+'/native-tabs/'+name))}.map(url=>chrome.tabs.create({url,active:false}).then(t=>t.id)))`);
      await setup.evaluate("chrome.windows.getCurrent().then(w=>chrome.sidePanel.open({windowId:w.id}))",{gesture:true});
      const {cdp:panel}=await H.attach(port,t=>t.url===PAGE('sidepanel'),'Native side panel');
      clients.push(panel);
      await until('Parent panel bound',()=>visible(panel,ROLE('side-chat-menu-button')));
      const activate = id => setup.evaluate(`chrome.tabs.update(${id},{active:true})`);
      const title = ()=>panel.evaluate("document.querySelector('[data-role=side-chat-title]')?.textContent");
      const fresh = '이 탭의 새 곁대화';
      await activate(pair[0]); await until('First tab gets an unsaved draft',async ()=>await title()===fresh);
      const list = id=>A.commandOf(setup,{type:'ai_side_chat_state',parent_id:parent,...(id?{conversation_id:id}:{})});
      check((await list()).side_chats?.length===0,'Switching tabs saved an empty session');
      const text = '첫 번째 탭의 메모';
      await panel.typeInto(ROLE('prompt'),text);
      await activate(pair[1]);
      await until('Unsent draft retained on switch',async ()=>await visible(panel,ROLE('panel-tab-hold')) && await panel.evaluate("document.querySelector('[data-role=prompt]').value")===(text));
      await activate(pair[0]);
      await panel.click(ROLE('send'));
      const saved = await until('Local fixture side conversation created',async ()=>(await list()).side_chats?.[0]?.id);
      await until('Local echo completed',async ()=>(await list(saved)).session?.status==='idle');
      await until('Saved child shown',async ()=>await title()!==fresh && await visible(panel,ROLE('side-chat-back')));
      const savedTitle = await title();
      await activate(pair[1]); await until('Second tab gets a different draft',async ()=>await title()===fresh);
      await activate(pair[0]); await until('Returning restores first tab chat',async ()=>await title()===savedTitle);
      check((await A.stateOf(setup)).ai.workspace.active_id===parent && (await list()).side_chats?.length===1,'Global conversation changed or an extra side chat was saved');
      report.panelTabChange = {nativeSidePanel:true,prefSaved:true,unsentDraftPreserved:true,returnRestoredChat:true,fixtureSideChats:1,fullConversationPreserved:true};
    });

    await step('miniChat',async () => {
      const settings=await page('settings',initialPage !== 'settings');
      await until('Settings ready for mini chat',()=>visible(settings,'[data-role="settings-nav"] a[aria-current="page"]'));
      const origin=await settings.evaluate('chrome.windows.getCurrent().then(w=>w.id)');
      const created=await A.commandOf(settings,{type:'ai_new_conversation',project_id:null});
      check(created.ok,'Could not create a local conversation');
      await settings.click(ROLE('open-mini-chat'));
      const {cdp:popup}=await H.attach(port,t=>t.url===PAGE('minichat'),'Mini chat popup');
      clients.push(popup);
      const prompt=ROLE('prompt');
      await until('Mini chat composer ready',()=>popup.evaluate(`document.querySelector('${prompt}')?.disabled === false && !!document.querySelector('[data-role="mini-chat"]')`));
      const win=await popup.evaluate('chrome.windows.getCurrent()');
      check(win.type==='popup' && !win.incognito && win.id!==origin,'Mini chat did not open in a separate ordinary-profile popup');
      const draft='작은 창에서 쓰던 초안';
      await popup.typeInto(prompt,draft);
      await settings.send('Page.bringToFront');
      await settings.click(ROLE('open-mini-chat'));
      await until('Existing mini chat keeps its draft',async () => {
        const ids=await settings.evaluate(`chrome.tabs.query({url:${JSON.stringify(PAGE('minichat'))}}).then(t=>t.map(x=>x.windowId))`);
        return ids.length===1 && ids[0]===win.id && await popup.evaluate(`document.querySelector('${prompt}').value === ${JSON.stringify(draft)}`);
      });
      await popup.send('Page.bringToFront');
      await until('Full conversation action',()=>visible(popup,ROLE('open-full')));
      await popup.click(ROLE('open-full'));
      const {cdp:full}=await H.attach(port,t=>t.url.split('#')[0]===PAGE('conversation'),'Full chat');
      clients.push(full);
      await until('Only the destination composer received the unsent draft',()=>full.evaluate(`document.querySelector('${prompt}')?.value===${JSON.stringify(draft)}`));
      await until('Handoff completed and small window closed',()=>full.evaluate("chrome.tabs.query({}).then(t => !location.hash && !t.some(x => x.url === chrome.runtime.getURL('minichat.html')))"));
      const normal=await full.evaluate('chrome.windows.getCurrent()');
      check(normal.type==='normal' && normal.id===origin,'Full conversation opened outside the ordinary window');
      const ai=(await A.stateOf(full)).ai;
      check((ai.messages||[]).length===0,'Opening the full chat sent the draft');
      report.miniChat={popupType:win.type,width:win.width,height:win.height,onePopupOnReopen:true,draftInNormalWindow:true,popupClosed:true,sentMessages:0};
    });

    await step('projectAppearance',async () => {
      const settings = await page('settings',initialPage !== 'settings');
      await until('Project settings ready',()=>visible(settings,'[data-role="settings-nav"] a[aria-current="page"]'));
      await settings.click('a[href="#projects"]');
      const name = '자료 정리';
      const made = await A.commandOf(settings,{type:'ai_create_project',name,instructions:''});
      check(made.ok,'Local project creation failed');
      const workspace = async ()=>(await A.stateOf(settings)).ai.workspace;
      const project = await until('Project created',async ()=>(await workspace()).projects.find(p=>p.name===name));
      await until('Project option ready',()=>settings.evaluate(`Array.from(document.querySelector('[data-role=project-select]').options).some(o=>o.value===${JSON.stringify(project.id)})`));
      const setSelect = (role,value) => settings.evaluate(`(() => { const el=document.querySelector(${JSON.stringify(ROLE(role))}); el.value=${JSON.stringify(value)}; el.dispatchEvent(new Event('change',{bubbles:true})); })()`);
      await setSelect('project-select',project.id);
      await until('Appearance controls available',()=>visible(settings,ROLE('project-color')));
      await setSelect('project-icon','folder');
      await setSelect('project-color','teal');
      await until('Both changes saved',async ()=>(await workspace()).projects.some(p=>p.id===project.id && p.icon==='folder' && p.color==='teal'));
      const marker = '[data-role="project-look-mark"]';
      await until('Chosen icon drawn in settings',()=>settings.evaluate(`getComputedStyle(document.querySelector('${marker}')).color==='rgb(15, 118, 110)' && !!document.querySelector('${marker} svg')`));
      check((await A.commandOf(settings,{type:'ai_new_conversation',project_id:project.id})).ok,'Project chat creation failed');
      const chat = await page('conversation');
      const row = '[data-role="row-project-mark"][data-look="folder/teal"]';
      await until('Conversation row shows saved icon',()=>chat.evaluate(`!!document.querySelector('${row} svg')`));
      await settings.send('Page.bringToFront');
      await settings.click(ROLE('project-look-reset'));
      await until('Appearance reset',async ()=>(await workspace()).projects.some(p=>p.id===project.id && !p.color && !p.icon));
      report.projectAppearance = {iconAndColorSaved:true,iconRenderedInSettings:true,conversationRowMarked:true,resetToDefault:true};
    });

    await step('projectArchive',async () => {
      const settings=await page('settings',initialPage !== 'settings');
      await until('Settings navigation initialized',()=>visible(settings,'[data-role="settings-nav"] a[aria-current="page"]'));
      await settings.click('a[href="#projects"]');
      const name='보관 시험 프로젝트', instructions='프로젝트 지침 예시';
      const nameInput=ROLE('project-name'), rules=ROLE('project-instructions'), toggle=ROLE('project-archive');
      await until('Project form ready',()=>settings.evaluate(`document.querySelector('${nameInput}')?.disabled===false && document.querySelector('${nameInput}').getClientRects().length>0`));
      await settings.typeInto(nameInput,name);
      await settings.typeInto(rules,instructions);
      await settings.click(ROLE('project-save'));
      const workspace=async ()=>(await A.stateOf(settings)).ai.workspace;
      const project=await until('Project saved',async ()=>(await workspace()).projects.find(p=>p.name===name));
      const newChat=await A.commandOf(settings,{type:'ai_new_conversation',project_id:project.id});
      check(newChat.ok,'Could not create a project conversation');
      const active=(await workspace()).active_id;
      const select=ROLE('project-select');
      await settings.evaluate(`(() => {const el=document.querySelector('${select}');el.value=${JSON.stringify(project.id)};el.dispatchEvent(new Event('change',{bubbles:true}));})()`);
      await until('Archive action visible',()=>visible(settings,toggle));
      await settings.click(toggle);
      await until('Project archived',async ()=>(await workspace()).projects.some(p=>p.id===project.id && p.archived));
      const stored=await workspace();
      check(stored.conversations.some(c=>c.id===active && c.project_id===project.id),'Archiving detached an existing conversation');
      const stale=await A.commandOf(settings,{type:'ai_new_conversation',project_id:project.id});
      check(!stale.ok && (await workspace()).active_id===active,'Stale selection created a conversation in an archived project');
      await until('Restore action visible',()=>settings.evaluate(`document.querySelector('${toggle}')?.textContent==='다시 꺼내기'`));
      await settings.click(toggle);
      await until('Original project restored with instructions',async () => (await workspace()).projects.some(p=>p.id===project.id && !p.archived && p.instructions===instructions));
      report.projectArchive={existingConversationKept:true,staleSelectionRejected:true,restoredWithInstructions:true};
    });

    await step('projectSkills', async () => {
      const settings = await page('settings');
      await until('Project workspace ready', async () => Array.isArray((await A.stateOf(settings)).ai?.workspace?.projects));
      const name = '미리보기 스킬 프로젝트';
      const created = await A.commandOf(settings, {type:'ai_create_project',name,instructions:''});
      check(created.ok, 'Could not register fixture project');
      const project = await until('Registered project id', async () => (await A.stateOf(settings)).ai?.workspace?.projects?.find(p => p.name === name));
      check(/^[A-Za-z0-9_-]+$/.test(project.id), 'Unexpected fixture project id');
      const folder = path.join(profile,'naru','ai','projects',project.id,'.agents','skills','read-notes');
      fs.mkdirSync(folder,{recursive:true});
      fs.writeFileSync(path.join(folder,'SKILL.md'), '---\nname: read-notes\ndescription: 선택한 프로젝트 노트\n---\n\n프로젝트 전용 본문입니다.\n');
      await until('Skills section ready', () => visible(settings,'a[href="#skills"]'));
      await settings.click('a[href="#skills"]');
      const select = ROLE('skills-scope-select');
      await until('Registered project offered', () => settings.evaluate(`Array.from(document.querySelector('${select}')?.options || []).some(o => o.value === ${JSON.stringify(project.id)})`));
      await settings.evaluate(`(() => {
        const field = document.querySelector('${select}');
        field.value = ${JSON.stringify(project.id)};
        field.dispatchEvent(new Event('change',{bubbles:true}));
      })()`);
      const row = ROLE('skills-row') + '[data-name="read-notes"] ' + ROLE('skills-open');
      await until('Selected project file listed', () => visible(settings,row));
      await settings.click(row);
      await until('Project skill instructions readable', () => settings.evaluate(`document.querySelector('${ROLE('skills-body')}')?.textContent.includes('프로젝트 전용 본문입니다.')`));
      check(!await visible(settings,ROLE('skills-edit')) && !await visible(settings,ROLE('skills-delete')), 'Project skill offered a mutation');
    });

    await step('newTabLocalDocument', async () => {
      const start = await page('newtab');
      await until('New tab input ready',()=>visible(start,ROLE('start-input')));
      const file = path.join(fixtureRoot,'나루 #1 100%.html');
      fs.writeFileSync(file,'<!doctype html><meta charset=utf-8><title>로컬 파일 시험</title><h1>기기에서 연 문서</h1>',{flag:'wx'});
      const target = require('node:url').pathToFileURL(file).href;
      await start.typeInto(ROLE('start-input'),'file:///C:/settings-not-a-document.json');
      await start.evaluate("document.querySelector('[data-role=start-form]').requestSubmit()",{gesture:true});
      await until('Unsupported local input stays in the new tab',()=>start.evaluate("document.querySelector('[data-role=start-message]')?.textContent.includes('Ctrl+O')"));
      await start.typeInto(ROLE('start-input'),'"'+file+'"');
      await start.evaluate("document.querySelector('[data-role=start-form]').requestSubmit()",{gesture:true});
      await until('Pasted document opens in the same tab',()=>start.evaluate(`location.href===${JSON.stringify(target)} && document.querySelector('h1')?.textContent==='기기에서 연 문서'`));
      report.newTabLocalDocument = {unicodeAndReservedFilename:true,currentTab:true,unsupportedPathStaysLocal:true};
    });

    await step('localWebArchive',async () => {
      const url=fixture.endpoint+'/archive-sample';
      await H.openTab(port,url);
      const {cdp:source}=await H.attach(port,t=>t.url===url,'Web archive source');
      clients.push(source);
      const rendered=tab=>tab.evaluate("document.querySelector('h1')?.textContent==='나루 웹 보관 문서' && getComputedStyle(document.querySelector('h1')).color==='rgb(51, 153, 102)'");
      await until('Source stylesheet applied',()=>rendered(source));
      await source.send('Page.bringToFront');
      const file=path.join(fixtureRoot,'한글 보관 문서.mhtml');
      await until('Archive source visible',()=>source.evaluate("document.visibilityState==='visible' && !!document.elementFromPoint(35,145)"));
      const choose = async action => {
        const outcome=await nativeMenuAction(source,action,action==='ArchiveMenu');
        check(outcome==='invoked',action+': '+outcome);
      };
      await choose('ArchiveMenu');
      await choose('CancelArchive');
      check(!fs.existsSync(archiveOutput),'Cancelling created an archive');
      await choose('ArchiveMenu');
      await choose('ArchiveSave');
      try {
        await until('Offline page archive saved',()=>fs.existsSync(archiveOutput) && fs.statSync(archiveOutput).size>0,20000);
        // The debug host accepted exactly this generated path. Keep the archive with this run's profile.
        fs.renameSync(archiveOutput,file);
      } catch (error) {
        const log=fs.readFileSync(path.join(profile,'naru-host.log'),'utf8').split(/\r?\n/).filter(s=>s.includes('MHTML fixture')).slice(-5);
        const feedback=await nativeMenuAction(source,'ArchiveFeedback');
        throw Error(error.message+'; '+JSON.stringify({log,feedback}));
      }
      const fileUrl=require('node:url').pathToFileURL(file).href;
      const blank=await H.openTab(port,'about:blank');
      const {cdp:viewer}=await H.attach(port,t=>t.id===blank.id,'Local archive viewer');
      clients.push(viewer);
      await viewer.send('Network.enable');
      await viewer.send('Network.emulateNetworkConditions',{offline:true,latency:0,downloadThroughput:0,uploadThroughput:0});
      await viewer.send('Page.navigate',{url:fileUrl});
      await until('Offline archived document and linked stylesheet rendered',()=>rendered(viewer));
      check(fixture.calls.archiveStyles===1,'The archive fetched its stylesheet again');
      report.localWebArchive={format:'Chromium MHTML',nativeSaveDialog:true,cancelLeftNoFile:true,unicodeFilename:true,offlineTextAndStyle:true,stylesheetRequests:fixture.calls.archiveStyles};
    });

    await step('localPdfViewer',async () => {
      const shell = await page('settings');
      const url = fixture.endpoint + '/pdf-view-fixture';
      await shell.evaluate(`chrome.tabs.create({url:${JSON.stringify(url)},active:true})`);
      const {cdp:source} = await H.attach(port,t=>t.url===url,'Synthetic PDF source'); clients.push(source);
      await until('Source loaded',() => source.evaluate('document.readyState==="complete" && document.title==="Fixture PDF"'));
      const {data} = await source.send('Page.printToPDF',{printBackground:true,preferCSSPageSize:true});
      const file = path.join(fixtureRoot,'나루 문서.pdf');
      fs.writeFileSync(file,Buffer.from(data,'base64'),{flag:'wx'});
      const fileUrl = require('node:url').pathToFileURL(file).href;
      await H.openTab(port,fileUrl);
      const {cdp:viewer}=await H.attach(port,t=>t.url===fileUrl,'Local PDF tab'); clients.push(viewer);
      await viewer.send('Page.bringToFront');
      await until('Local document MIME type',() => viewer.evaluate('document.contentType==="application/pdf" || !!document.querySelector(\'embed[type="application/pdf"]\')'));
      const colored = await until('PDF page pixels rendered',async () => {
        const shot=await viewer.send('Page.captureScreenshot',{format:'png',captureBeyondViewport:false});
        return await shell.evaluate(`(async () => {
          const image = await createImageBitmap(await (await fetch('data:image/png;base64,'+${JSON.stringify(shot.data)})).blob());
          const canvas=document.createElement('canvas'); canvas.width=100; canvas.height=100;
          const dc=canvas.getContext('2d'); dc.drawImage(image,0,0,100,100); image.close();
          const rgba=dc.getImageData(0,0,100,100).data; let hits=0;
          for(let i=0;i<rgba.length;i+=4) if(Math.abs(rgba[i]-51)<4 && Math.abs(rgba[i+1]-153)<4 && Math.abs(rgba[i+2]-102)<4) hits++;
          return hits>=100 ? hits : 0;
        })()`);
      },15000,250);
      report.localPdfViewer={unicodePath:true,renderedPdfColorSamples:colored,sampleCount:10000};
    });

    await step('pageScreenshot', async () => {
      const shell = await page('settings',initialPage !== 'settings');
      const url = fixture.endpoint + '/screenshot-sample';
      await shell.evaluate(`chrome.tabs.create({url:${JSON.stringify(url)},active:true})`);
      const {cdp:web} = await H.attach(port,target => target.url === url,'Screenshot source');
      clients.push(web);
      await web.send('Page.bringToFront');
      await until('Screenshot source visible', () => web.evaluate("document.readyState === 'complete' && document.visibilityState === 'visible' && document.title === 'PNG sample'"));
      const viewport = await web.evaluate('[innerWidth,innerHeight,devicePixelRatio,document.documentElement.scrollHeight]');
      check(viewport[3] > viewport[1],'Sample must exceed one screen');
      const choose = async (action, menu = false) => {
        const outcome = await nativeMenuAction(web,action,menu);
        check(outcome === 'invoked',action + ': ' + outcome);
      };
      await choose('PngMenu',true);
      await choose('CancelPng');
      check(!fs.existsSync(pngOutput),'A cancelled capture created a file');
      await choose('PngMenu',true);
      await choose('PngSave');
      await until('Completed PNG', () => fs.existsSync(pngOutput) && fs.statSync(pngOutput).size > 64,15000);
      const png = fs.readFileSync(pngOutput);
      check(png.subarray(0,8).equals(Buffer.from([137,80,78,71,13,10,26,10])),'Missing PNG signature');
      verifiedPng = png;
      const width = png.readUInt32BE(16), height = png.readUInt32BE(20);
      check(Math.abs(width - viewport[0]*viewport[2]) < 3 && Math.abs(height - viewport[1]*viewport[2]) < 3,
        'Capture size differs from visible page: '+JSON.stringify({width,height,viewport}));
      const rgb = await shell.evaluate(`(async () => {
        const raw=Uint8Array.from(atob(${JSON.stringify(png.toString('base64'))}),c => c.charCodeAt(0));
        const img=await createImageBitmap(new Blob([raw],{type:'image/png'}));
        const ctx=new OffscreenCanvas(1,1).getContext('2d');
        ctx.drawImage(img,Math.floor(img.width/2),Math.floor(img.height/2),1,1,0,0,1,1);
        img.close();return [...ctx.getImageData(0,0,1,1).data];
      })()`);
      check([38,127,102].every((expected,i) => Math.abs(rgb[i]-expected)<4),'Wrong viewport color '+rgb);
      report.pageScreenshot = {nativeMenuOpened:true,cancelLeftNoFile:true,nativeSaveAccepted:true,viewport:[width,height],centerPixel:rgb};
    });

    await step('pagePdf', async () => {
      const shell = await page('settings',initialPage !== 'settings');
      const url = fixture.endpoint + '/pdf-sample';
      await shell.evaluate(`chrome.tabs.create({url:${JSON.stringify(url)},active:true})`);
      const {cdp:web} = await H.attach(port,target => target.url === url,'PDF source');
      clients.push(web);
      await web.send('Page.bringToFront');
      const output = pdfOutput;
      const perform = async (source,action,context = false) => {
        if (context) {
          await until('Printable page shown',() => source.evaluate("document.readyState === 'complete' && document.visibilityState === 'visible' && document.title === 'Sample report' && !!document.elementFromPoint(35,145)"));
          await source.send('Input.dispatchMouseEvent',{type:'mouseMoved',x:35,y:145});
        }
        const result = await nativeMenuAction(source,action,context);
        check(result === 'invoked',action + ': ' + result);
      };
      await perform(web,'PdfMenu',true);
      report.pagePdf = {nativeMenuOpened:true};
      await perform(web,'PdfSave');
      report.pagePdf.nativeSaveAccepted = true;
      try {
        await until('Completed page PDF', () => fs.existsSync(output) && fs.readFileSync(output).subarray(-64).includes('%%EOF'),10000);
      } catch (error) {
        const feedback = await nativeMenuAction(web,'PdfFeedback');
        const files = fs.readdirSync(fixtureRoot).filter(name => /\.pdf$/i.test(name));
        const log = fs.readFileSync(path.join(profile,'naru-host.log'),'utf8').split(/\r?\n/).filter(line => line.includes('PDF fixture:')).slice(-3);
        throw new Error(error.message + ' (' + log.join(', ') + ', ' + feedback + ', fixture PDFs ' + JSON.stringify(files) + ')');
      }
      const exe = path.join(bundle,'naru-pdf-text.exe');
      const read = require('node:child_process').execFileSync(exe,[output,'2097152','5','16384','5000'],{encoding:'utf8',windowsHide:true,timeout:10000});
      check(read.includes('Naru PDF fixture'),'Saved PDF did not contain the page text');
      const saved = fs.readFileSync(output);
      verifiedPdf = saved;
      report.pagePdf.savedBytes = saved.length;
      report.pagePdf.pageTextVerified = true;
      const nextUrl = url + '?cancel';
      await shell.evaluate(`chrome.tabs.create({url:${JSON.stringify(nextUrl)},active:true})`);
      const {cdp:cancelSource} = await H.attach(port,target => target.url === nextUrl,'PDF cancellation source');
      clients.push(cancelSource);
      await cancelSource.send('Page.bringToFront');
      await perform(cancelSource,'PdfMenu',true);
      await perform(cancelSource,'CancelPdf');
      check(fs.readFileSync(output).equals(saved),'Cancelling another save modified the PDF');
      await until('PDF cancel callback',() => fs.readFileSync(path.join(profile,'naru-host.log'),'utf8').includes('PDF fixture: save dialog cancelled'));
      report.pagePdf.cancelledWithoutChange = true;
    });

    await step('webAppManager',async () => {
      const settings = await page('settings',initialPage !== 'settings');
      await until('Settings navigation mounted',() => visible(settings,'[data-role=settings-nav] a[aria-current=page]'));
      await settings.evaluate("document.querySelector('a[href=\"#general\"]').click()");
      const button = ROLE('open-native-web-apps');
      await until('Installed apps option visible',() => visible(settings,button));
      await settings.click(button);
      const {cdp} = await H.attach(port,t=>t.url==='chrome://apps/','Native app manager');
      clients.push(cdp);
      const title = await until('Native app management document ready',() => cdp.evaluate("document.readyState === 'complete' && !document.querySelector('#main-frame-error') && document.querySelector('app-home-page,app-list,app-list-deprecated,[is=app-list],script[src*=app_home]') && document.title"));
      report.webAppManager = {nativePage:'chrome://apps/',title};
    });

    await step('translationMenu',async () => {
      const shell = await page('settings',initialPage !== 'settings');
      const url = fixture.endpoint.replace('127.0.0.1','read.naru-doc.test') + '/language-sample';
      await shell.evaluate(`chrome.tabs.create({url:${JSON.stringify(url)},active:true})`);
      const {cdp:web} = await H.attach(port,t=>t.url===url,'French fixture');
      clients.push(web);
      await until('French fixture document ready',() => web.evaluate("document.readyState === 'complete' && document.documentElement.lang === 'fr'"));
      await web.send('Page.bringToFront');
      const result = await nativeMenuAction(web,'TranslationMenu',true);
      check(result.startsWith('{'),'Translation command unavailable: ' + result);
      const info = JSON.parse(result);
      check(info.count === 0 || info.count === 1,'Duplicate translation actions');
      report.translationMenu = {offered:info.count === 1,nativeMenuItems:info.count,label:info.label,language:'fr',providerContacted:false};
      await web.send('Input.dispatchKeyEvent',{type:'keyDown',key:'Escape',windowsVirtualKeyCode:27});
      await web.send('Input.dispatchKeyEvent',{type:'keyUp',key:'Escape',windowsVirtualKeyCode:27});
    });

    await step('installableSite', async () => {
      const shell = await page('settings',initialPage !== 'settings');
      const url = fixture.endpoint + '/pwa/';
      await shell.evaluate(`chrome.tabs.create({url:${JSON.stringify(url)},active:true})`);
      const {cdp:web} = await H.attach(port,target => target.url === url,'Installable fixture');
      clients.push(web);
      await until('PWA manifest and service worker ready',() => web.evaluate("navigator.serviceWorker?.controller !== null && document.title === 'Naru fixture app'"));
      const manifest = await web.send('Page.getAppManifest');
      check(JSON.parse(manifest.data).name === 'Naru fixture app','Wrong fixture manifest');
      const errors = await web.send('Page.getInstallabilityErrors');
      await web.send('Page.bringToFront');
      report.installableSite = {installabilityErrors:errors.installabilityErrors.map(e=>e.errorId)};
      for (const [action,expected] of [['PwaMenu','invoked'],['PwaDialog','found'],['CancelPwa','invoked']]) {
        const result = await nativeMenuAction(web,action,action === 'PwaMenu');
        check(result === expected, action + ': ' + result);
      }
      report.installableSite.nativeInstallDialog = true;
      report.installableSite.cancelled = true;
    });

    await step('installedWebApp', async () => {
      await require('./helpers/cef-installed-web-app.cjs')({
        page, restart, getPort: () => port, fixtureUrl: fixture.endpoint + '/pwa/', nativeMenuAction, clients, report,
      });
    });

    await step('startupLog',async () => {
      const log=await until('First browser window',() => {
        const trace=fs.readFileSync(path.join(profile,'naru-host.log'),'utf8');
        return trace.includes('first window (') && trace;
      });
      const detailed=log.split(/\r?\n/).filter(l=>l.startsWith('default pref ['));
      const summaries=[...log.matchAll(/^default prefs \[(\w+)\] applied=(\d+) failed=(\d+)/gm)];
      report.startupLog={
        detailedEntries:detailed.length,
        scopeSummaries:summaries.length,
        applied:summaries.reduce((sum,m)=>sum+Number(m[2]),detailed.filter(l=>l.includes('set=1')).length),
      };
      check(report.startupLog.applied>0,'Configured preferences missing');
      check(summaries.length>0 && summaries.length<=2 && detailed.length===0 && summaries.every(m=>Number(m[3])===0),'Unexpected default preference diagnostics');
    });

    await step('readingList', async () => {
      const observer = await page('settings', initialPage !== 'settings');
      const url = fixture.endpoint + '/native-tabs/restore-b';
      const tab = await observer.evaluate(`chrome.tabs.create({url:${JSON.stringify(url)},active:true})`);
      const {cdp:web} = await H.attach(port, t => t.url === url, 'Reading list fixture');
      clients.push(web);
      await web.send('Page.bringToFront');
      await until('Fixture article loaded', () => web.evaluate("document.title === 'Naru restore-b'"));
      check(await nativeMenuAction(web,'ReadingListAdd',true) === 'invoked','Could not add article to Reading List');
      check(await nativeMenuAction(web,'ReadingListShow',true) === 'invoked','Could not open Reading List');
      const panel = await until('Chromium reading list panel',async () => (await H.listTargets(port)).find(t => t.webSocketDebuggerUrl && /^chrome:\/\/(?:read-later|reading-list)\b/.test(t.url)),12000);
      const view = await H.Cdp.connect(panel.webSocketDebuggerUrl,port);
      clients.push(view);
      await until('Saved article in native Reading List',() => view.evaluate(`(() => {
        const roots = [document];
        for (const root of roots) {
          for (const el of root.querySelectorAll('*')) {
            if (el.shadowRoot) roots.push(el.shadowRoot);
            if (el.getAttribute('title') === 'Naru restore-b' || (el.children.length === 0 && el.textContent.trim() === 'Naru restore-b')) return true;
          }
        }
        return false;
      })()`));
      check(await observer.evaluate(`chrome.tabs.get(${tab.id}).then(t => t.url === ${JSON.stringify(url)})`),'Reading list changed the article tab');
      report.readingList = {addedViaContextMenu:true, nativePanelListedArticle:true, originalTabPreserved:true};
    });

    await step('nativePagePrint', async () => {
      const shell=await page('settings',initialPage !== 'settings');
      const url=fixture.endpoint+'/native-find';
      const tab=await shell.evaluate(`chrome.tabs.create({url:${JSON.stringify(url)},active:true})`);
      const {cdp:web}=await H.attach(port,t=>t.url===url,'Printable fixture page');
      clients.push(web);
      await web.send('Page.bringToFront');
      await until('Printable article loaded',()=>web.evaluate("document.readyState==='complete' && document.querySelectorAll('p').length===2"));
      await web.evaluate("window.naruPrintEvents=[];for(const e of ['beforeprint','afterprint'])addEventListener(e,()=>window.naruPrintEvents.push(e))");
      const menu=await nativeMenuAction(web,'PrintMenu',true);
      check(menu.startsWith('invoked '),'Print menu: '+menu);
      const preview=await until('Chromium print preview',async()=>(await H.listTargets(port)).find(t=>t.webSocketDebuggerUrl && /^chrome:\/\/print(?:\/|$)/.test(t.url)),7000);
      const dialog=await H.Cdp.connect(preview.webSocketDebuggerUrl,port);
      clients.push(dialog);
      const cancelled=await until('Preview cancel control',()=>dialog.evaluate(`(() => {
        function find(root) {
          for (const node of root.querySelectorAll('*')) {
            if (node.matches('cr-button,button') && /^(취소|Cancel)$/i.test(node.textContent.trim()) && !node.disabled && node.getClientRects().length) return node;
            if (node.shadowRoot) {const child=find(node.shadowRoot);if(child)return child;}
          }
        }
        const button=find(document);if(!button)return false;button.click();return true;
      })()`));
      check(cancelled,'Print preview was not cancelled');
      await until('Preview closed',async()=>!(await H.listTargets(port)).some(t=>t.id===preview.id));
      const events=await web.evaluate('window.naruPrintEvents');
      check(events.includes('beforeprint'),'Source page did not receive a print event');
      const same=await shell.evaluate(`chrome.tabs.query({windowId:${tab.windowId},active:true}).then(ts=>ts[0]?.id)`);
      check(same===tab.id,'Print changed the selected tab');
      report.nativePagePrint={menu:menu.slice(8),previewOpened:true,cancelled:true,originalTab:true,beforePrint:true};
    });

    await step('nativePageFind',async () => {
      const shell=await page('settings',initialPage !== 'settings');
      await until('Find fixture can open tabs',()=>shell.evaluate("typeof chrome.tabs?.create === 'function'"));
      const url=fixture.endpoint+'/native-find';
      const tab=await shell.evaluate(`chrome.tabs.create({url:${JSON.stringify(url)},active:true})`);
      const {cdp:web}=await H.attach(port,t=>t.url===url,'Native find source');
      clients.push(web);
      await web.send('Page.bringToFront');
      await until('Two paragraphs rendered',()=>web.evaluate("document.readyState==='complete' && document.querySelectorAll('p').length===2"));
      const menu=await nativeMenuAction(web,'FindMenu',true);
      check(menu==='invoked','Find in page menu: '+menu);
      const result=await nativeMenuAction(web,'FindBar');
      check(result==='native find bar','Native find field and navigation buttons: '+result);
      const active=await shell.evaluate(`chrome.tabs.query({windowId:${tab.windowId},active:true}).then(rows=>rows[0]?.id)`);
      check(active===tab.id,'Find command changed the active tab');
      report.nativePageFind={nativeFindField:true,previousAndNextButtons:true,sameTab:true};
    });

    await step('sidebarBookmark', async () => {
      const shell = await page('conversation');
      const list = ROLE('browser-tab-list');
      await until('Conversation tab list ready', async () => await visible(shell, list) || await visible(shell, ROLE('sidebar-open')));
      if (!await visible(shell, list)) await shell.click(ROLE('sidebar-open'));
      const url = fixture.endpoint + '/native-tabs/zoom#bookmark-me';
      const original = await shell.evaluate('chrome.tabs.getCurrent().then(t => t.id)');
      const target = await shell.evaluate('chrome.tabs.create({active:false,url:' + JSON.stringify(url) + '})');
      const readTab = () => shell.evaluate('chrome.tabs.get(' + target.id + ')');
      const loaded = await until('Background title loaded', async () => {
        const tab = await readTab();
        return tab.status === 'complete' && tab.title && tab.url === url && tab;
      });
      const control = action => list + ' li[data-tab-id="' + target.id + '"] ' + ROLE('browser-tab-' + action);
      const saveFrom = async view => {
        await until('Background row appeared', () => visible(view, control('actions')));
        await view.click(control('actions'));
        await until('Bookmark action available', () => visible(view, control('bookmark') + ':enabled'));
        await view.click(control('bookmark'));
      };
      const entries = () => shell.evaluate('chrome.bookmarks.search({url:' + JSON.stringify(url) + '})');
      await saveFrom(shell);
      const saved = await until('Background tab bookmarked', async () => (await entries())[0]);
      check(saved.title === loaded.title && saved.url === url, 'Stored title or address differs from the background tab');
      await shell.evaluate('chrome.windows.getCurrent().then(w => chrome.sidePanel.open({windowId:w.id}))', {gesture:true});
      const {cdp:panel} = await H.attach(port, t => t.url === PAGE('sidepanel'), 'Native bookmark side panel');
      clients.push(panel);
      await until('Native panel tabs switch', () => visible(panel, ROLE('panel-view-tabs')));
      await panel.click(ROLE('panel-view-tabs'));
      await saveFrom(panel);
      await until('Panel reports the existing bookmark', () => panel.evaluate("document.body.innerText.includes('이미 북마크에 저장되어 있습니다.')"));
      const again = await entries();
      const active = await shell.evaluate('chrome.tabs.query({active:true,currentWindow:true}).then(t => t[0].id)');
      check(again.length === 1 && again[0].id === saved.id && active === original, 'Repeated action duplicated the bookmark or activated its tab');
      report.sidebarBookmark = {fullSidebarSaved:true, nativePanelDetectedDuplicate:true, titleAndUrlMatch:true, backgroundTabStayedInactive:true};
    });

    await step('siteData', async () => {
      await require('./helpers/cef-site-data.cjs')({page, getPort: () => port, restart, fixtureEndpoint: fixture.endpoint, clients, report});
    });

    await step('siteDataOnExit', async () => {
      await require('./helpers/cef-site-data.cjs')({page, getPort: () => port, restart, fixtureEndpoint: fixture.endpoint, clients, report, onExit: true});
    });

    await step('sitePermissions', async () => {
      const shell=await page('conversation');
      const list=ROLE('browser-tab-list');
      await until('Tab sidebar ready',async () => await visible(shell,list) || await visible(shell,ROLE('sidebar-open')));
      if (!await visible(shell,list)) await shell.click(ROLE('sidebar-open'));
      const url=fixture.endpoint+'/native-tabs/zoom#example';
      const tab=await shell.evaluate(`chrome.tabs.create({url:${JSON.stringify(url)},active:false})`);
      const control=key=>list+' li[data-tab-id="'+tab.id+'"] '+ROLE('browser-tab-'+key);
      await until('Site tab menu ready',()=>visible(shell,control('actions')));
      await shell.click(control('actions'));
      await until('Selected site settings available',()=>shell.evaluate(`document.querySelector('${control('site-settings')}')?.disabled === false`));
      await shell.click(control('site-settings'));
      const settingsUrl='chrome://settings/content/siteDetails?site='+encodeURIComponent(new URL(url).origin);
      const {cdp}=await H.attach(port,t=>t.url===settingsUrl,'Selected site permission settings');
      clients.push(cdp);
      await until('Site permission controls are rendered',()=>cdp.evaluate(`(() => {
        const roots=[document];
        for(const root of roots) {
          for(const el of root.querySelectorAll('*')) {
            if(el.tagName.toLowerCase()==='site-details-permission' && el.getClientRects().length) return true;
            if(el.shadowRoot) roots.push(el.shadowRoot);
          }
        }
        return false;
      })()`));
      const [source,selected]=await shell.evaluate(`Promise.all([chrome.tabs.get(${tab.id}),chrome.tabs.query({windowId:${tab.windowId},active:true}).then(tabs=>tabs[0])])`);
      check(source.url===url && selected.url===settingsUrl,'Site permissions did not preserve the source tab');
      report.sitePermissions={originOnly:true,controlsRendered:true,sourceTabPreserved:true,sameWindow:true};
    });

    await step('windowFullscreen',async () => {
      const shell = await page('settings', initialPage !== 'settings');
      const url=fixture.endpoint+'/native-tabs/split-view';
      const tab=await shell.evaluate(`chrome.tabs.create({url:${JSON.stringify(url)},active:true})`);
      const {cdp:web}=await H.attach(port,t=>t.url===url,'Fullscreen source'); clients.push(web);
      const state=()=>shell.evaluate(`chrome.windows.get(${tab.windowId}).then(w=>w.state)`);
      const before=await state();
      check(before==='normal' || before==='maximized','Unexpected initial window state '+before);
      await web.send('Page.bringToFront');
      for(const expected of ['fullscreen',before]){
        await until('Fullscreen source visible',()=>web.evaluate("document.readyState==='complete' && document.visibilityState==='visible' && !!document.elementFromPoint(35,145)"));
        await web.send('Input.dispatchMouseEvent',{type:'mouseMoved',x:35,y:145});
        const result = await nativeMenuAction(web,'Fullscreen',true);
        check(result === 'invoked','Fullscreen selection for '+expected+': '+result);
        await until('Native window state '+expected,async ()=>(await state())===expected);
      }
      report.windowFullscreen={before,entered:true,restored:true};
    });

    await step('splitView', async () => {
      const observer = await page('settings',initialPage !== 'settings');
      await until('Settings ready for split view',()=>visible(observer,'[data-role="settings-nav"] a[aria-current="page"]'));
      const url = fixture.endpoint + '/native-tabs/split-view';
      const original = await observer.evaluate(`chrome.tabs.create({url:${JSON.stringify(url)},active:true})`);
      const {cdp: web} = await H.attach(port, t => t.url === url, 'Split view fixture');
      clients.push(web);
      await web.send('Page.bringToFront');
      const before = await until('Full-width fixture ready', () => web.evaluate("document.readyState === 'complete' && innerWidth"));
      const result = await nativeMenuAction(web,'Split',true);
      check(result === 'invoked','Split menu selection: ' + result);
      const width = await until('Original page visible beside another pane', () => web.evaluate(`document.visibilityState === 'visible' && innerWidth < ${before} * 0.85 && innerWidth`));
      const neighbors = await observer.evaluate(`chrome.tabs.query({windowId:${original.windowId}})`);
      const own = neighbors.find(t=>t.id === original.id);
      const peers = neighbors.filter(t=>t.id !== original.id && own?.splitViewId >= 0 && t.splitViewId === own.splitViewId);
      check(peers.length === 1,'Two original window tabs did not share a native split view');
      const shell = await page('conversation');
      const list = ROLE('browser-tab-list');
      await until('Split sidebar ready',async () => await visible(shell,list) || await visible(shell,ROLE('sidebar-open')));
      if (!await visible(shell,list)) await shell.click(ROLE('sidebar-open'));
      const row = list + ' li[data-tab-id="' + original.id + '"] ';
      await until('Native split entry',()=>visible(shell,row+ROLE('browser-tab-actions')));
      await shell.click(row+ROLE('browser-tab-actions'));
      await until('Other pane action',()=>visible(shell,row+ROLE('browser-tab-split-peer')));
      await shell.click(row+ROLE('browser-tab-split-peer'));
      await until('Existing other pane active in the same split view',()=>observer.evaluate(`chrome.tabs.query({windowId:${original.windowId}}).then(ts=>ts.some(t=>t.id===${peers[0].id} && t.active && t.splitViewId===${own.splitViewId}) && ts.some(t=>t.id===${own.id} && t.splitViewId===${own.splitViewId}))`));
      report.splitView = {widthBefore:before, widthAfter:width, panes:peers.length + 1, activatedOtherPane:true};
    });

    await step('extensionManager', async () => {
      const settings = await page('settings');
      await until('Extensions settings entry', () => visible(settings, ROLE('open-native-extensions')));
      await settings.click(ROLE('open-native-extensions'));
      const { cdp } = await H.attach(port, t => t.url === 'chrome://extensions/', 'Native extension manager');
      clients.push(cdp);
      const extensionId = new URL(PAGE('settings')).hostname;
      await until('Installed Naru extension is listed', () => cdp.evaluate(`(() => {
        const manager = document.querySelector('extensions-manager')?.shadowRoot;
        const list = manager?.querySelector('extensions-item-list')?.shadowRoot;
        return Array.from(list?.querySelectorAll('extensions-item') || []).some(el => el.data?.id === ${JSON.stringify(extensionId)});
      })()`));
    });

    await step('historyRemovalAcrossViews', async () => {
      const edit=await page('history-visits');
      const keep=fixture.endpoint+'/native-tabs/restore-a#history-kept';
      const gone=fixture.endpoint+'/native-tabs/restore-b#history-removed';
      await edit.evaluate(`(async()=>{for(const url of ${JSON.stringify([gone,keep])})await chrome.history.addUrl({url})})()`);
      const view=await page('history-visits');
      const row=(root,url)=>root+' button[data-url='+JSON.stringify(url)+']';
      await until('Both addresses listed',async()=>await visible(view,row('#hv-results',keep)) && await visible(view,row('#hv-results',gone)));
      await view.click('#hv-top-load');
      const summary='#hv-top-list .hv-top-pages summary';
      await until('Ranked site pages available',()=>visible(view,summary));
      await view.click(summary);
      await until('Visited page available',()=>visible(view,row('#hv-top-list',gone)));
      await view.click(row('#hv-top-list',gone));
      await until('Ranked page visit time shown',()=>view.evaluate(`document.querySelector('#hv-detail-url').textContent===${JSON.stringify(gone)} && !!document.querySelector('#hv-detail-list .hv-time')`));
      await view.click('#he-build');
      await until('Export preview ready',()=>view.evaluate("!document.querySelector('#he-download').disabled"));
      await edit.click('#hv-today');
      await until('Second view lists address',()=>visible(edit,row('#hv-results',gone)));
      await edit.click(row('#hv-results',gone));
      await edit.click('#hv-delete'); await edit.click('#hv-confirm-yes');
      await until('Deleted address cleared across open views',()=>view.evaluate(`document.querySelector('#hv-detail').hidden && !document.querySelector('#hv-open').hasAttribute('href') && document.querySelector('#he-download').disabled && !document.querySelector('#hv-top-list li') && !document.querySelector(${JSON.stringify(row('#hv-results',gone))}) && !!document.querySelector(${JSON.stringify(row('#hv-results',keep))})`));
      await view.click('#hv-top-load');
      await until('Surviving site ranked again',()=>visible(view,summary));
      await view.click(summary);
      await until('Remaining address available',()=>visible(view,row('#hv-top-list',keep)));
      check(!await visible(view,row('#hv-top-list',gone)),'Deleted page returned to the ranking');
      report.historyRemovalAcrossViews={rankedPageVisitTime:true,exportPreviewInvalidated:true,deletedPageCleared:true,otherPageKept:true};
    });

    await step('newtabFrequentSites', async () => {
      const manager = await page('history-visits');
      await until('History extension API ready', () => manager.evaluate("typeof chrome.history?.addUrl === 'function'"));
      const urls = ['restore-a', 'restore-b'].map(name => fixture.endpoint + '/native-tabs/' + name);
      const shortcut = {id:'pinned', title:'내 고정 링크', url:urls[0]};
      await manager.evaluate(`(async () => {
        await chrome.storage.local.set({'naru.newtab.shortcuts.v1':[${JSON.stringify(shortcut)}]});
        for (const url of ${JSON.stringify(urls)}) await chrome.history.addUrl({url});
      })()`);
      const toggle = ROLE('start-top-sites-toggle');
      const options = ROLE('start-options-button');
      const entry = ROLE('start-top-site');
      const host = new URL(fixture.endpoint).hostname;
      const selectedSite = entry + '[href="' + fixture.endpoint + '"]';
      const isShown = start => start.evaluate(`document.querySelector(${JSON.stringify(selectedSite)})?.textContent === ${JSON.stringify(host)}`);
      const pinned = start => start.evaluate(`document.querySelector('[data-role="shortcut-open"]')?.textContent === ${JSON.stringify(shortcut.title)}`);
      const start = await page('newtab');
      await start.send('Page.bringToFront');
      await until('Two visited addresses combined into one suggestion', () => isShown(start));
      check(await pinned(start), 'Pinned shortcut missing beside suggestions');
      await start.click(options);
      await start.click(toggle);
      await until('Suggestions hidden', () => start.evaluate(`document.querySelector(${JSON.stringify(toggle)}).getAttribute('aria-pressed') === 'false' && !document.querySelector(${JSON.stringify(entry)})`));
      await start.send('Page.reload');
      await until('Display options reloaded', () => visible(start,options));
      await start.click(options);
      await until('Hidden preference reloaded and shortcut kept', async () => await visible(start,toggle) &&
        await pinned(start) && await start.evaluate(`document.querySelector(${JSON.stringify(toggle)}).getAttribute('aria-pressed') === 'false' && !document.querySelector(${JSON.stringify(entry)})`));
      await start.click(toggle);
      await until('Suggestions restored', () => isShown(start));
      await start.click(options);
      await start.click(selectedSite);
      await until('Opening the host reaches its homepage', () => start.evaluate(`location.href === ${JSON.stringify(fixture.endpoint + '/')} && document.title === 'Frequent site fixture'`));
      const fresh = await page('newtab');
      await fresh.send('Page.bringToFront');
      await until('New tab shows recent site', () => isShown(fresh));
      await manager.evaluate(`(async () => { for (const url of ${JSON.stringify([...urls,fixture.endpoint + '/'])}) await chrome.history.deleteUrl({url}); })()`);
      await until('After deletion suggestions are empty and shortcut remains', async () => await pinned(fresh) &&
        await fresh.evaluate(`!document.querySelector(${JSON.stringify(selectedSite)}) && document.querySelector('[data-role="start-top-sites-status"]')?.textContent.includes('아직 없습니다')`));
      report.newtabFrequentSites = {combinedTwoAddresses:true, hideSurvivedReload:true, deliberateClickOpenedOrigin:true,
        updatedAfterDeletion:true, pinnedShortcutPreserved:true};
    });

    await step('topSites', async () => {
      const history = await page('history-visits');
      await until('History extension API ready', () => history.evaluate("typeof chrome.history?.addUrl === 'function'"));
      const first = fixture.endpoint + '/native-tabs/history-day';
      const second = fixture.endpoint + '/native-tabs/zoom';
      const urls = [first, second];
      await history.evaluate(`(async () => { for (const url of ${JSON.stringify(urls)}) await chrome.history.addUrl({url}); })()`);
      const count = () => history.evaluate(`(async () => {
        const hits = await Promise.all(${JSON.stringify(urls)}.map(url => chrome.history.getVisits({url})));
        return hits.reduce((n, list) => n + list.length, 0);
      })()`);
      const expected = await until('Two local history addresses recorded', async () => { const n = await count(); return n >= 2 && n; });
      await until('History page has a date range', () => history.evaluate("!!document.querySelector('#hv-range-label')?.textContent"));
      const host = new URL(first).hostname;
      async function refreshSites() {
        await history.evaluate("document.querySelector('#hv-top-load').click()");
        await until('Native site counts rendered', () => history.evaluate("document.querySelector('#hv-top-load')?.textContent === '새로 고침' && !document.querySelector('#hv-top-load').disabled"));
        return history.evaluate(`(() => {
          const link = Array.from(document.querySelectorAll('#hv-top-list a')).find(a => a.hostname === ${JSON.stringify(host)});
          return { visits: Number(link?.querySelector('.hv-top-count')?.textContent.match(/[0-9]+/)?.[0] || 0), status: document.querySelector('#hv-top-status').textContent };
        })()`);
      }
      const initial = await refreshSites();
      check(initial.visits >= expected, 'Visits expected ' + expected + ', got ' + JSON.stringify(initial));
      // Include another address at the same host to exercise a refresh without a delay between visits.
      const added = fixture.endpoint + '/native-tabs/find-local';
      await history.evaluate(`chrome.history.addUrl({url:${JSON.stringify(added)}})`);
      const next = await refreshSites();
      check(next.visits > initial.visits, 'Refresh kept old counts ' + JSON.stringify(next));
    });

    await step('moveWindow', async () => {
      const shell = await page('conversation');
      const list = ROLE('browser-tab-list');
      await until('Sidebar mounted for moving tabs', async () => await visible(shell, list) || await visible(shell, ROLE('sidebar-open')));
      if (!await visible(shell, list)) await shell.click(ROLE('sidebar-open'));
      const source = await shell.evaluate('(async () => (await chrome.tabs.getCurrent()).windowId)()');
      const destination = await shell.evaluate("(async () => (await chrome.windows.create({url:'about:blank',focused:false})).id)()");
      const make = () => shell.evaluate(`(async () => (await chrome.tabs.create({windowId:${source},active:false,url:${JSON.stringify(fixture.endpoint + '/native-tabs/restore-a')}})).id)()`);
      const move = async (id, value) => {
        const role = key => list + ' li[data-tab-id="' + id + '"] ' + ROLE('browser-tab-' + key);
        await until('Move actions ready', () => visible(shell, role('actions')));
        await shell.click(role('actions'));
        await shell.click(role('move-window'));
        await until('Requested destination appears', () => shell.evaluate(`Array.from(document.querySelector(${JSON.stringify(role('window-select'))})?.options || []).some(o => o.value === ${JSON.stringify(value)})`));
        await shell.evaluate(`(() => {
          const select = document.querySelector(${JSON.stringify(role('window-select'))});
          select.value = ${JSON.stringify(value)};
          select.dispatchEvent(new Event('change',{bubbles:true}));
        })()`);
        await shell.click(role('window-go'));
        return until('Same tab transferred to destination', async () => {
          const tab = await shell.evaluate(`chrome.tabs.get(${id})`);
          return tab.windowId !== source && (value === 'new' || String(tab.windowId) === value) && tab;
        });
      };
      const existing = await move(await make(), String(destination));
      const fresh = await move(await make(), 'new');
      const win = await shell.evaluate(`chrome.windows.get(${fresh.windowId},{populate:true})`);
      check(existing.windowId === destination && win.id !== destination && win.type === 'normal' && !win.incognito && win.tabs.some(t => t.id === fresh.id), 'Native tab or destination was lost');
    });

    await step('previousTabCommand',async () => {
      const settings = await page('settings');
      const button = ROLE('switch-to-previous-tab-shortcut'), name='switch-to-previous-tab';
      await until('Unassigned shortcut visible',() => settings.evaluate('document.querySelector('+JSON.stringify(button)+')?.textContent.includes("지정 안 됨")'));
      await settings.click(button);
      const {cdp:native}=await H.attach(port,t=>t.url==='chrome://extensions/shortcuts','Chromium shortcut editor'); clients.push(native);
      await until('Shortcut editor available',()=>native.evaluate("typeof chrome.developerPrivate?.updateExtensionCommand === 'function'"));
      const extensionId=new URL(PAGE('settings')).host, shortcut='Alt+Shift+9';
      await native.evaluate(`chrome.developerPrivate.updateExtensionCommand(${JSON.stringify({extensionId,commandName:name,keybinding:shortcut})})`);
      await until('Assigned shortcut read back',()=>settings.evaluate(`chrome.commands.getAll().then(all=>all.find(x=>x.name===${JSON.stringify(name)})?.shortcut===${JSON.stringify(shortcut)})`));
      const ids=await settings.evaluate(`(async () => {
        const a=await chrome.tabs.create({active:true,url:${JSON.stringify(fixture.endpoint+'/native-tabs/restore-a')}});
        const b=await chrome.tabs.create({active:true,url:${JSON.stringify(fixture.endpoint+'/native-tabs/restore-b')}});
        return {a:a.id,b:b.id,window:b.windowId};
      })()`);
      const workerTarget = await until('Own extension worker',async () => (await H.listTargets(port)).find(t=>t.type==='service_worker' && t.url===new URL('background.js',A.CONVERSATION).href));
      const worker=await H.Cdp.connect(workerTarget.webSocketDebuggerUrl,port); clients.push(worker);
      await worker.evaluate(`chrome.tabs.get(${ids.b}).then(tab=>switchToPreviousTab(tab))`);
      await until('Previous tab active in originating window',()=>settings.evaluate(`chrome.tabs.get(${ids.a}).then(t=>t.active && t.windowId===${ids.window})`));
      report.previousTabCommand={nativeBindingSaved:true,installedHandlerSelectedPreviousTab:true};
    });

    await step('searchShortcut', async () => {
      const settings = await page('settings');
      const wid = await settings.evaluate('(async () => (await chrome.tabs.getCurrent()).windowId)()');
      const binding = await settings.evaluate("(async () => (await chrome.commands.getAll()).find(x => x.name === 'open-local-search')?.shortcut)()");
      check(typeof binding === 'string', 'Search command unregistered');
      await until('Actual binding displayed', () => settings.evaluate(`document.querySelector('${ROLE('open-local-search-shortcut')}')?.textContent.includes(${JSON.stringify(binding || '지정 안 됨')})`));
      const target = await until('Own shell worker', async () => (await H.listTargets(port)).find(t =>
        t.type === 'service_worker' && t.url === new URL('background.js', A.CONVERSATION).href));
      const worker = await H.Cdp.connect(target.webSocketDebuggerUrl,port);
      clients.push(worker);
      // Exercise the installed command handler with native tabs and runtime messaging on
      // this hidden desktop. Physical key presses are not sent to the user's desktop.
      const trigger = () => worker.evaluate(`searchFromCommand({windowId:${wid},incognito:false})`);
      await trigger();
      const url = PAGE('newtab') + '#local-search';
      const {cdp:search} = await H.attach(port,t => t.url === url,'Dedicated search tab');
      clients.push(search);
      const focused = () => search.evaluate(`document.activeElement?.matches('${ROLE('local-search-input')}') && !document.querySelector('${ROLE('local-search-panel')}').hidden`);
      await until('Search opened with field focus',focused);
      await search.evaluate(`document.querySelector('${ROLE('local-search-input')}').dispatchEvent(new KeyboardEvent('keydown',{key:'Escape',bubbles:true}))`);
      check(await search.evaluate(`document.querySelector('${ROLE('local-search-panel')}').hidden`),'Could not close search');
      await settings.send('Page.bringToFront');
      await trigger();
      await until('Native worker reopened existing search',focused);
      const matches = await settings.evaluate(`(async () => (await chrome.tabs.query({windowId:${wid}})).filter(t=>t.url === ${JSON.stringify(url)}).length)()`);
      check(matches === 1, 'Duplicate dedicated search tab');
      report.searchBinding = binding;
    });

    await step('discardTab', async () => {
      const shell = await page('conversation');
      const list = ROLE('browser-tab-list');
      await until('Sidebar available', async () => await visible(shell,list) || await visible(shell,ROLE('sidebar-open')));
      if (!await visible(shell,list)) await shell.click(ROLE('sidebar-open'));
      const url = fixture.endpoint + '/native-tabs/discard';
      const id = await shell.evaluate(`(async () => (await chrome.tabs.create({url:${JSON.stringify(url)},active:false})).id)()`);
      const tab = () => shell.evaluate(`(async () => (await chrome.tabs.query({})).find(t=>t.url === ${JSON.stringify(url)}))()`);
      await until('Discard target loaded', async () => {const t=await tab();return t?.title === 'Naru discard' && t.status === 'complete' && !t.active;});
      const row = list + ' li[data-tab-id="' + id + '"] ';
      await until('Actions ready', () => visible(shell,row+ROLE('browser-tab-actions')));
      await shell.click(row+ROLE('browser-tab-actions'));
      await until('Native discard available', () => shell.evaluate(`document.querySelector('${row+ROLE('browser-tab-discard')}')?.disabled === false`));
      await shell.click(row+ROLE('browser-tab-discard'));
      const suspended = await until('Native tab discarded', async () => {const t=await tab();return t?.discarded && t;});
      await shell.evaluate(`chrome.tabs.update(${suspended.id},{active:true})`);
      await until('Tab loaded again', async () => {const t=await tab();return t?.active && !t.discarded && t.status === 'complete' && t.title === 'Naru discard';});
    });

    await step('groupSelectedTabs', async () => {
      const shell = await page('conversation');
      const mode = ROLE('browser-tab-select-mode');
      const expand = ROLE('sidebar-open');
      await until('Tab sidebar', async () => await visible(shell, mode) || await visible(shell, expand));
      if (!await visible(shell, mode)) await shell.click(expand);
      const base = fixture.endpoint + '/native-tabs/';
      const ids = await shell.evaluate(`(async () => {
        const self = await chrome.tabs.getCurrent();
        const first = await chrome.tabs.create({windowId:self.windowId,active:false,url:${JSON.stringify(base+'restore-a')}});
        const second = await chrome.tabs.create({windowId:self.windowId,active:false,url:${JSON.stringify(base+'restore-b')}});
        return {first:first.id,second:second.id,self:self.id,windowId:self.windowId};
      })()`);
      const checkTab = id => 'li[data-tab-id="' + id + '"] ' + ROLE('browser-tab-select-check');
      await shell.click(mode);
      for (const id of [ids.second, ids.first]) {
        await until('Tab available for selection', () => visible(shell, checkTab(id)));
        await shell.click(checkTab(id));
      }
      await shell.typeInto(ROLE('browser-tab-select-name'), '자료 모음');
      await shell.click(ROLE('browser-tab-select-group'));
      await until('Named group in original tab order', () => shell.evaluate(`(async () => {
        const tab = await chrome.tabs.get(${ids.first});
        if (tab.groupId < 0) return false;
        const group = await chrome.tabGroups.get(tab.groupId);
        const members = await chrome.tabs.query({windowId:${ids.windowId}, groupId:group.id});
        return group.title === '자료 모음' && members.map(t=>t.id).join(',') === '${ids.first},${ids.second}'
          && (await chrome.tabs.get(${ids.self})).active;
      })()`));
      report.groupSelectedTabs = { twoTabs: true, originalOrder: true, name: true, activeTabPreserved: true };
    });

    await step('lastTab', async () => {
      const shell = await page('conversation');
      const last = ROLE('browser-tab-last');
      await until('Tabs sidebar available',async () => await visible(shell,last) || await visible(shell,ROLE('sidebar-open')));
      if (!await visible(shell,last)) await shell.click(ROLE('sidebar-open'));
      const base = fixture.endpoint + '/native-tabs/';
      const ids = await shell.evaluate(`(async () => {
        const self = await chrome.tabs.getCurrent();
        const a = await chrome.tabs.create({windowId:self.windowId,active:true,url:${JSON.stringify(base+'restore-a')}});
        const b = await chrome.tabs.create({windowId:self.windowId,active:true,url:${JSON.stringify(base+'restore-b')}});
        await chrome.tabs.update(self.id,{active:true});
        return {a:a.id,b:b.id,window:self.windowId};
      })()`);
      await until('Recent tab action enabled',() => shell.evaluate('document.querySelector(' + JSON.stringify(last) + ')?.disabled === false'));
      await shell.click(last);
      await until('Most recent other tab selected',() => shell.evaluate('chrome.tabs.get(' + ids.b + ').then(t => t.active && t.windowId === ' + ids.window + ')'));
      report.lastTab = {previousTabSelected:true,originalWindow:true};
    });

    await step('tabAudio', async () => {
      const shell = await page('conversation');
      const list = ROLE('browser-tab-list');
      await until('Tab list available', async () => await visible(shell,list) || await visible(shell,ROLE('sidebar-open')));
      if (!await visible(shell,list)) await shell.click(ROLE('sidebar-open'));
      const id = await shell.evaluate(`chrome.tabs.create({url:${JSON.stringify(fixture.endpoint + '/native-tabs/audio')},active:false}).then(tab => tab.id)`);
      const row = list + ' li[data-tab-id="' + id + '"] ';
      const actions = row + ROLE('browser-tab-actions');
      const mute = row + ROLE('browser-tab-mute');
      await until('Background tab actions', () => visible(shell,actions));
      await shell.click(actions);
      const changed = (muted) => shell.evaluate(`(async () => {
        const tab = await chrome.tabs.get(${id});
        return !tab.active && tab.mutedInfo?.muted === ${muted} && document.querySelector('${mute}')?.getAttribute('aria-pressed') === '${muted}';
      })()`);
      await until('Initial native mute state', () => changed(false));
      await shell.click(mute);
      await until('Background tab muted', () => changed(true));
      await shell.click(mute);
      await until('Background tab unmuted', () => changed(false));
      report.tabAudio = {muted:true,restored:true,stayedInBackground:true};
    });

    await step('tabZoom', async () => {
      const shell = await page('conversation');
      const list = ROLE('browser-tab-list');
      await until('Sidebar available', async () => await visible(shell, list) || await visible(shell, ROLE('sidebar-open')));
      if (!await visible(shell,list)) await shell.click(ROLE('sidebar-open'));
      const url = fixture.endpoint + '/native-tabs/zoom';
      const id = await shell.evaluate(`(async () => (await chrome.tabs.create({url:${JSON.stringify(url)},active:false})).id)()`);
      await until('Zoom target loaded', () => shell.evaluate(`(async () => (await chrome.tabs.get(${id})).title === 'Naru zoom')()`));
      const control = key => list + ' li[data-tab-id="' + id + '"] ' + ROLE('browser-tab-' + key);
      const zoom = () => shell.evaluate(`chrome.tabs.getZoom(${id})`);
      const initial = await zoom();
      await until('Zoom menu ready', () => visible(shell,control('actions')));
      await shell.click(control('actions'));
      await until('Zoom available', () => shell.evaluate(`document.querySelector('${control('zoom-in')}')?.disabled === false`));
      await shell.click(control('zoom-in'));
      await until('Native zoom increased', async () => (await zoom()) > initial);
      await shell.click(control('zoom-reset'));
      await until('Default zoom restored', async () => (await zoom()) === initial);
    });

    await step('newtabPreferences', async () => {
      const settings = await page('settings');
      const mode = ROLE('newtab-default-mode');
      const count = ROLE('newtab-recent-count');
      const set = (selector, value) => settings.evaluate(`(() => {
        const select = document.querySelector(${JSON.stringify(selector)});
        select.value = ${JSON.stringify(value)};
        select.dispatchEvent(new Event('change', {bubbles:true}));
      })()`);
      await until('New tab settings ready', () => settings.evaluate(`document.querySelector('${mode}')?.value === 'search'`));
      await set(mode,'ask');
      await set(count,'0');
      await until('Mode and card count stored', () => settings.evaluate(`(async () => {
        const prefs = await chrome.storage.local.get(['naru.newtab.defaultMode','naru.newtab.recentCount']);
        return prefs['naru.newtab.defaultMode'] === 'ask' && prefs['naru.newtab.recentCount'] === 0;
      })()`));
      const start = await page('newtab');
      await until('New tab starts in Ask', () => start.evaluate(`document.querySelector('${ROLE('mode-ask')}')?.getAttribute('aria-pressed') === 'true'`));
      await fill(start,{'start-input':'저장 전 초안'});
      await set(mode,'search');
      await set(count,'2');
      await until('New preference saved', () => settings.evaluate(`(async () => (await chrome.storage.local.get('naru.newtab.recentCount'))['naru.newtab.recentCount'] === 2)()`));
      check(await start.evaluate(`document.querySelector('#start-input').value === '저장 전 초안' && document.querySelector('${ROLE('mode-ask')}').getAttribute('aria-pressed') === 'true'`), 'An open draft or its chosen mode changed');
      await start.send('Page.reload');
      await until('New default after reload', () => start.evaluate(`document.querySelector('${ROLE('mode-search')}')?.getAttribute('aria-pressed') === 'true'`));
    });

    await step('extensionSearch', async () => {
      const start = await page('newtab',initialPage !== 'newtab');
      await until('Local search loaded', () => visible(start,ROLE('local-search-toggle')));
      await start.evaluate("document.querySelector('[data-role=local-search-toggle]').click()");
      const toggle = ROLE('local-search-ext-toggle');
      await until('Extension search option', () => visible(start,toggle));
      const allowed = () => start.evaluate("chrome.permissions.contains({permissions:['management']})");
      check(!await allowed(), 'Management permission already granted on a fresh profile');
      await start.evaluate("document.querySelector('[data-role=local-search-ext-toggle]').click()",{gesture:true});
      if (!await allowed()) {
        const result = await nativeMenuAction(start,'ExtensionPermission');
        check(await allowed(), 'Optional permission prompt: ' + result);
      }
      await fill(start,{'local-search-input':'테스트 설명'});
      const row = ROLE('local-search-item') + '[data-source="extensions"]';
      await until('Extension found by description', () => start.evaluate(`document.querySelector('${row}')?.textContent.includes('Naru fixture extension')`));
      const wanted = await start.evaluate("(async () => (await chrome.management.getAll()).find(x => x.name === 'Naru fixture extension').id)()");
      await start.evaluate(`document.querySelector('${row}').click()`);
      const detail = 'chrome://extensions/?id=' + wanted;
      await until('Browser opened extension details',async () => (await H.listTargets(port)).some(t => t.url === detail));
      const again = await page('newtab');
      await until('Second local search open', () => visible(again,ROLE('local-search-toggle')));
      await again.evaluate("document.querySelector('[data-role=local-search-toggle]').click()");
      await until('Granted control', () => again.evaluate("document.querySelector('[data-role=local-search-ext-toggle]')?.getAttribute('aria-pressed') === 'true'"));
      await again.evaluate("document.querySelector('[data-role=local-search-ext-toggle]').click()",{gesture:true});
      await until('Optional management permission released', async () => !await again.evaluate("chrome.permissions.contains({permissions:['management']})"));
      report.extensionSearch = {initialPermission:false,matchedDescription:true,nativeDetails:true,released:true};
    });

    await step('newtabIdle', async () => {
      const existing = (await H.listTargets(port)).some(target => target.type === 'page' && NEW_TAB_TARGETS.has(target.url));
      const start = await page('newtab', !existing);
      const reads = new Set();
      let requests = 0;
      let cancellations = 0;
      const network = ({method, params}) => {
        if (method === 'Network.requestWillBeSent' &&
            params.request.url.startsWith('https://naru-api.localhost/v1/state?since=')) {
          reads.add(params.requestId);
          requests++;
        }
        if (method === 'Network.loadingFinished' || method === 'Network.loadingFailed') {
          if (reads.delete(params.requestId) && params.canceled) cancellations++;
        }
      };
      start.listeners.push(network);
      try {
        await start.send('Network.enable');
        await start.send('Page.bringToFront');
        await start.send('Page.reload');
        await until('New tab reading visible state', async () => reads.size > 0 && await visible(start,ROLE('start-input')));
        await fill(start,{'start-input':'작성 중인 질문'});
        const home = await start.evaluate('(async () => (await chrome.tabs.getCurrent()).id)()');
        const cancelledBefore = cancellations;
        await start.evaluate("chrome.tabs.create({url:'about:blank', active:true}).then(tab => tab.id)");
        await until('Background new tab cancelled state read', async () => cancellations > cancelledBefore && reads.size === 0 && await start.evaluate('document.hidden'));
        const countWhileHidden = requests;
        await start.evaluate('chrome.tabs.update(' + home + ',{active:true}).then(tab => tab.id)');
        await until('Returned new tab reading again', async () => requests > countWhileHidden && await start.evaluate('!document.hidden'));
        check(await start.evaluate("document.querySelector('[data-role=start-input]').value === '작성 중인 질문'"),'Draft lost on return');
        report.newtabIdle = {hiddenOutstandingReads:0,visibleReadResumed:true,cancellationObserved:true,draftPreserved:true};
      } finally {
        start.listeners.splice(start.listeners.indexOf(network),1);
        await start.send('Network.disable').catch(() => {});
      }
    });

    await step('localTokenUsage', async () => {
      const session = path.join(profile,'naru','ai','sessions','2026-11-20_usage-fixture');
      fs.mkdirSync(session,{recursive:true});
      const timestamp = Date.now();
      const provider='fixture-engine', model='fixture-model';
      const message=(body, usage) => JSON.stringify({role:'assistant',timestamp,provider,model,stopReason:'stop',content:[{type:'text',text:body}], ...(usage ? {usage} : {})});
      const privateText='본문을 밖으로 내보내지 않는 시험';
      fs.writeFileSync(path.join(session,'messages.jsonl'),[message(privateText,{input:9,output:4,cacheRead:5,cacheWrite:2,totalTokens:20}),message('사용량 없음')].join('\n')+'\n');
      const usage=await page('usage-report');
      await until('Report form ready',()=>usage.evaluate("!!document.querySelector('#usage-from')?.value"));
      await usage.click('#usage-read');
      await until('Usage row',()=>usage.evaluate("document.querySelector('#usage-rows')?.innerText.includes('fixture-engine')"));
      const cells=await usage.evaluate("Array.from(document.querySelector('#usage-rows tr').cells, e=>e.textContent)");
      check(JSON.stringify(cells.slice(1))===JSON.stringify([provider,model,'1','1','9','4','5','2','20','1']),'Unexpected measured token counts');
      await usage.click('#usage-month');
      await until('Monthly provider budget ready',()=>usage.evaluate("!document.querySelector('#usage-budget').hidden && !document.querySelector('#usage-limit').disabled"));
      await usage.evaluate("document.querySelector('#usage-provider').value='fixture-engine'; document.querySelector('#usage-provider').dispatchEvent(new Event('change')); document.querySelector('#usage-limit').value='15'; document.querySelector('#usage-budget').requestSubmit()");
      await until('Budget compares known totals',()=>usage.evaluate("document.querySelector('#usage-balance').textContent.includes('최소 5토큰 초과')"));
      await usage.send('Page.reload');
      await until('Usage page reloaded',()=>usage.evaluate("!!document.querySelector('#usage-from')?.value && document.querySelector('#usage-budget').hidden"));
      await usage.click('#usage-month');
      await until('Budget restored',()=>usage.evaluate("document.querySelector('#usage-provider').value==='fixture-engine' && document.querySelector('#usage-limit').value==='15'"));
      await usage.click('#usage-remove');
      await until('Budget cleared',()=>usage.evaluate("document.querySelector('#usage-remove').disabled && document.querySelector('#usage-limit').value===''"));
      const folder=path.join(profile,'usage-export');
      fs.mkdirSync(folder);
      await usage.send('Browser.setDownloadBehavior',{behavior:'allow',downloadPath:folder});
      try {
        await usage.click('#usage-save');
        const file=await until('Usage CSV saved',()=>fs.readdirSync(folder).find(n=>n.endsWith('.csv')));
        const out=fs.readFileSync(path.join(folder,file),'utf8');
        check(out.includes('"fixture-model",1,1,9,4,5,2,20') && !out.includes(privateText),'CSV omitted counts or contained transcript text');
      } finally {await usage.send('Browser.setDownloadBehavior',{behavior:'default'});}
      const settings=await page('settings');
      await until('Settings document ready', () => settings.evaluate("location.pathname === '/settings.html' && document.readyState === 'complete'"));
      const rejected=await settings.evaluate("fetch('https://naru-api.localhost/v1/usage-report',{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify({from_ms:1,until_ms:10})}).then(r=>r.status)");
      check(rejected===403,'Usage data accessible from a different page');
      report.localTokenUsage={providerReported:20,unreportedResponses:1,monthlyBudget:15,knownOverageAtLeast:5,budgetRestoredAndCleared:true,csvContainsOnlyAggregates:true,otherPageDenied:true};
    });

    await step('newtabShortcuts', async () => {
      const first = await page('newtab',initialPage !== 'newtab');
      const dest = fixture.endpoint + '/native-tabs/find-local-saved#shortcut';
      const shown = (tab,role) => visible(tab,ROLE(role));
      const title = tab => tab.evaluate("document.querySelector('[data-role=shortcut-open]')?.textContent");
      await until('Shortcut editor mounted', () => shown(first,'shortcut-add'));
      await first.send('Page.bringToFront');
      await first.click(ROLE('shortcut-add'));
      await until('New shortcut form shown',()=>visible(first,'#shortcut-name'));
      await first.typeInto('#shortcut-name','읽을 자료');
      await first.typeInto('#shortcut-url',dest);
      await first.click(ROLE('shortcut-save'));
      await until('New shortcut saved',async () => await title(first)==='읽을 자료');
      const other = await page('newtab',true);
      await until('Shortcut available in another new tab',async () => await title(other)==='읽을 자료');
      for (const tab of [first,other]) {
        await tab.send('Page.bringToFront');
        await tab.click(ROLE('shortcuts-manage'));
        await tab.click(ROLE('shortcut-edit'));
        await until('Existing shortcut form shown',()=>visible(tab,'#shortcut-name'));
      }
      await other.typeInto('#shortcut-name','나중에 읽기');
      await other.click(ROLE('shortcut-save'));
      await until('Second edit complete',() => shown(other,'shortcuts-manage'));
      await first.send('Page.bringToFront');
      await first.typeInto('#shortcut-name','오래된 수정');
      await first.click(ROLE('shortcut-save'));
      await until('Concurrent edit reported',() => first.evaluate("document.querySelector('[data-role=shortcut-status]').textContent.includes('다른 탭')"));
      await first.click(ROLE('shortcut-cancel'));
      await first.click(ROLE('shortcuts-manage'));
      const id=await first.evaluate('chrome.tabs.getCurrent().then(t=>t.id)');
      await first.click(ROLE('shortcut-open'));
      await until('Shortcut opened in original tab',()=>other.evaluate('chrome.tabs.get('+id+').then(t=>t.url==='+JSON.stringify(dest)+')'));
      await other.send('Page.bringToFront');
      await other.click(ROLE('shortcut-edit'));
      await other.click(ROLE('shortcut-remove'));
      await until('Shortcut removed',()=>shown(other,'shortcut-add'));
      await other.send('Page.reload');
      await until('Empty shortcuts persisted',()=>shown(other,'shortcut-add'));
      check(!await shown(other,'shortcut-open'),'Removed shortcut still shown');
      report.newtabShortcuts={nameAndAddressPersisted:true,otherTabEditPreserved:true,openedInOriginalTab:true,deletedAfterReload:true};
    });

    await step('changedStartBookmarks', async () => {
      const editor = await page('settings', initialPage !== 'settings');
      const start = await page('newtab');
      const query = 'naru-bookmark-live', url = fixture.endpoint + '/' + query;
      const ids = await editor.evaluate(`(async () => {
        const folder = await chrome.bookmarks.create({title:'Local bookmark fixture'});
        await chrome.history.addUrl({url:${JSON.stringify(url + '-shared')}});
        const first = await chrome.bookmarks.create({parentId:folder.id, title:'naru-bookmark-live 이전 이름', url:${JSON.stringify(url + '-shared')}});
        await chrome.bookmarks.create({parentId:folder.id, title:'naru-bookmark-live 폴더 전용', url:${JSON.stringify(url + '-folder')}});
        return {folder:folder.id, first:first.id};
      })()`);
      const input = ROLE('start-input');
      await until('Search box ready', () => visible(start, input));
      await start.typeInto(input, query);
      const entries = () => start.evaluate(`[...document.querySelectorAll('[data-role=start-suggest-option]')].filter(e => e.getClientRects().length).map(e => ({title:e.querySelector('.start-suggest-title').textContent, url:e.querySelector('.start-suggest-url').textContent, source:e.querySelector('.start-suggest-source').textContent}))`);
      await until('Folder bookmarks initially suggested', async () => {
        const rows = await entries();
        return rows.some(r => r.title.endsWith('이전 이름')) && rows.some(r => r.title.endsWith('폴더 전용'));
      });
      await editor.evaluate('chrome.bookmarks.update(' + JSON.stringify(ids.first) + ',' + JSON.stringify({title:query + ' 새 이름',url:url + '-updated'}) + ')');
      await until('Renamed destination and still eligible history both visible', async () => {
        const rows = await entries();
        return rows.some(r => r.title.endsWith('새 이름') && r.url.endsWith('-updated') && r.source === '북마크')
          && rows.some(r => r.url.endsWith('-shared') && r.source === '방문 기록') && !rows.some(r => r.title.endsWith('이전 이름'));
      });
      await editor.evaluate('chrome.bookmarks.removeTree(' + JSON.stringify(ids.folder) + ')');
      await until('Removing a folder clears both bookmarks', async () => {
        const rows = await entries();
        return rows.length === 1 && rows[0].source === '방문 기록' && rows[0].url.endsWith('-shared');
      });
      check(await start.evaluate('document.querySelector(' + JSON.stringify(input) + ').value') === query, 'Bookmark events changed the typed query');
      report.changedStartBookmarks = {externalRenameAndUrl:true, independentHistoryShown:true, folderRemoval:true, queryPreserved:true};
    });

    await step('removedStartSuggestions', async () => {
      const editor = await page('settings', initialPage !== 'settings');
      const start = await page('newtab');
      const query = 'naru-recent-fixture', base = fixture.endpoint + '/' + query;
      const kept = base + '-kept', gone = base + '-gone', saved = base + '-saved';
      await editor.evaluate(`(async () => {
        for (const url of ${JSON.stringify([gone, kept, saved])}) await chrome.history.addUrl({url});
        await chrome.bookmarks.create({url:${JSON.stringify(saved)},title:'naru-recent-fixture saved'});
      })()`);
      const input = ROLE('start-input'), options = '[role="listbox"] [role="option"]';
      await until('Start search ready', () => visible(start, input));
      await start.typeInto(input, query);
      const shown = () => start.evaluate(`[...document.querySelectorAll(${JSON.stringify(options)})].filter(e => e.getClientRects().length).map(e => e.textContent).join(' ')`);
      await until('Three local suggestions visible', async () => {
        const text = await shown();
        return ['-gone', '-kept', '-saved'].every(part => text.includes(part));
      });
      await editor.evaluate('chrome.history.deleteUrl({url:' + JSON.stringify(gone) + '})');
      await until('Deleted suggestion removed without editing the search', async () => {
        const text = await shown();
        return !text.includes('-gone') && text.includes('-kept') && text.includes('-saved');
      });
      await editor.evaluate('chrome.history.deleteAll()');
      await until('Independent bookmark survives clearing history', async () => {
        const text = await shown();
        return !text.includes('-gone') && !text.includes('-kept') && text.includes('-saved');
      });
      check(await start.evaluate('document.querySelector(' + JSON.stringify(input) + ').value') === query, 'Event changed the typed query');
      report.removedStartSuggestions = {singleRemoval:true, remainingHistoryVisible:true, bookmarkSurvivedClear:true, queryPreserved:true};
    });

    await step('startAddressSuggestions', async () => {
      const start = await page('newtab', initialPage !== 'newtab');
      const dest = fixture.endpoint + '/native-tabs/find-local-saved';
      const tabId = await start.evaluate('chrome.tabs.getCurrent().then(t => t.id)');
      const title = '나루 시험 북마크 주소 제안';
      const input = ROLE('start-input');
      await until('New tab search mounted', () => visible(start,input));
      const marker = 'freshnote48';
      const liveUrl = fixture.endpoint + '/native-tabs/' + marker;
      const option = ROLE('start-suggest-option');
      const seed = await start.evaluate(`chrome.bookmarks.create({title:${JSON.stringify(marker)},url:${JSON.stringify(liveUrl + '?initial')}}).then(b => b.id)`);
      await start.typeInto(input, marker);
      await until('Initial bookmark available', () => visible(start, option + '[data-source="bookmarks"]'));
      await start.evaluate(`chrome.bookmarks.remove(${JSON.stringify(seed)})`);
      await until('No matches left for the active query', async () => !await visible(start, option));
      const bookmark = await start.evaluate(`chrome.bookmarks.create({title:${JSON.stringify(marker)}, url:${JSON.stringify(liveUrl + '?saved')}}).then(b => b.id)`);
      await until('First bookmark appears without typing again', () => visible(start, option + '[data-source="bookmarks"]'));
      await start.evaluate(`chrome.bookmarks.remove(${JSON.stringify(bookmark)})`);
      await until('Last bookmark disappears', async () => !await visible(start, option));
      const visitedTab = await start.evaluate(`chrome.tabs.create({active:false,url:${JSON.stringify(liveUrl)}}).then(t => t.id)`);
      await until('Background visit appears for the unchanged search', () => visible(start, option + '[data-source="history"]'));
      check(await start.evaluate(`document.querySelector('${input}').value`) === marker, 'Visit changed the search text');
      await start.evaluate(`chrome.tabs.remove(${visitedTab})`);
      const lateUrl = fixture.endpoint + '/native-tabs/history-day#later';
      const lateQuery = '뒤늦은 페이지 제목';
      const controlId = await start.evaluate(`chrome.bookmarks.create({title:${JSON.stringify(lateQuery)},url:${JSON.stringify(dest + '?control')}}).then(b => b.id)`);
      const lateId = await start.evaluate(`chrome.tabs.create({active:false,url:${JSON.stringify(lateUrl)}}).then(t => t.id)`);
      try {
        await until('Background page finished its initial visit', () => start.evaluate(`chrome.tabs.get(${lateId}).then(t => t.status === 'complete' && !!t.title)`));
        await start.typeInto(input, lateQuery);
        await until('Title-only query has finished the initial local lookup', () => visible(start, option + '[data-source="bookmarks"]'));
        check(!await visible(start, option + '[data-source="history"]'), 'A history title matched before the page set it');
        const background = (await H.attach(port, t => t.url === lateUrl, 'Late page title')).cdp;
        try {
          await background.evaluate(`document.title=${JSON.stringify(lateQuery)}`);
          await until('Late title appears without a new visit or keystroke', () => start.evaluate(`[...document.querySelectorAll('${option}[data-source=history] .start-suggest-title')].some(el => el.textContent === ${JSON.stringify(lateQuery)})`));
        } finally { background.close(); }
      } finally {
        await start.evaluate(`Promise.all([chrome.tabs.remove(${lateId}),chrome.bookmarks.remove(${JSON.stringify(controlId)})])`);
      }
      const alternatives = [
        {title:'시험 북마크 대문자', url:dest.replace('find-local-saved', 'Find-Local-Saved')},
        {title:'시험 북마크 목차', url:dest + '#contents'},
      ];
      await start.evaluate(`(async () => {
        for (const bookmark of ${JSON.stringify([{title,url:dest}, ...alternatives])}) await chrome.bookmarks.create(bookmark);
      })()`);
      await start.typeInto(input,'시험 북마크');
      await until('Case- and fragment-distinct saved destinations available', () => start.evaluate(`(() => {
        const shown = [...document.querySelectorAll(${JSON.stringify(option)})].filter(e => e.getClientRects().length).map(e => e.querySelector('.start-suggest-title').textContent);
        return ${JSON.stringify([title, ...alternatives.map(b => b.title)])}.every(t => shown.includes(t));
      })()`));
      await start.key('ArrowDown','ArrowDown',40);
      await until('Keyboard-selected destination', () => start.evaluate("!!document.querySelector('[data-role=start-input]').getAttribute('aria-activedescendant')"));
      await start.key('Escape','Escape',27);
      check(await start.evaluate("document.querySelector('[data-role=start-input]').value") === '시험 북마크', 'Escape changed the typed query');
      await start.typeInto(input,'시험 북마크 주소');
      await until('Suggestions reopened', () => visible(start,option));
      await start.key('ArrowDown','ArrowDown',40);
      await start.key('Enter','Enter',13);
      const visited = (await H.attach(port,t => t.url === dest,'Selected bookmark destination')).cdp;
      clients.push(visited);
      const observer = await page('settings');
      await until('Selected bookmark opened in the same tab', () => observer.evaluate('chrome.tabs.get(' + tabId + ').then(t => t.url === ' + JSON.stringify(dest) + ')'));
      report.startAddressSuggestions = {source:'bookmark',emptyThenBookmarked:true,backgroundVisitWithoutRetyping:true,lateTitleWithoutRetyping:true,distinctCaseAndAnchor:true,escapePreservedQuery:true,keyboardSelected:true,sameTab:true};
    });

    await step('searchEngineChoice', async () => {
      await require('./helpers/cef-search-engine-choice.cjs')({page, getPort: () => port, restart,
        fixtureEndpoint: fixture.endpoint, clients, report, nativeMenuAction});
    });

    await step('defaultWebSearch', async () => {
      const start = await page('newtab', initialPage !== 'newtab');
      const query = 'naru fixture 가나다';
      await until('New tab search form', () => visible(start,ROLE('start-input')));
      // Observe the provider navigation but serve a local response before any request leaves the browser.
      await start.send('Fetch.enable',{patterns:[{urlPattern:'https://*',resourceType:'Document',requestStage:'Request'},{urlPattern:'http://*',resourceType:'Document',requestStage:'Request'}]});
      let endpoint;
      let failureMessage;
      const listener = event => {
        if (event.method !== 'Fetch.requestPaused') return;
        const p = event.params;
        endpoint = new URL(p.request.url);
        const body = Buffer.from('<!doctype html><title>Naru search fixture</title>').toString('base64');
        start.send('Fetch.fulfillRequest',{requestId:p.requestId,responseCode:200,responseHeaders:[{name:'Content-Type',value:'text/html; charset=utf-8'}],body}).catch(err => { failureMessage = err.message; });
      };
      start.listeners.push(listener);
      try {
        await start.evaluate(`(() => {
          document.querySelector('[data-role=mode-search]').click();
          const field = document.querySelector('[data-role=start-input]');
          field.value = ${JSON.stringify(query)}; field.dispatchEvent(new Event('input',{bubbles:true}));
          document.querySelector('[data-role=start-form]').requestSubmit();
        })()`,{gesture:true});
        await until('Default search provider navigation', () => endpoint);
        check([...endpoint.searchParams.values()].includes(query),'Default engine did not receive the original query');
        await until('Search response opened in the same tab', () => start.evaluate("document.title === 'Naru search fixture'"));
        check(!failureMessage,'Failed to return fixture response');
        report.defaultWebSearch = {providerHost:endpoint.hostname, queryPreserved:true, currentTab:true, servedByFixture:true};
      } finally {
        start.listeners.splice(start.listeners.indexOf(listener),1);
        await start.send('Fetch.disable').catch(() => {});
      }
    });

    await step('findClosedWindow', async () => {
      const start = await page('newtab');
      await until('New tab search control', () => visible(start,ROLE('local-search-toggle')));
      const urls = ['restore-a', 'restore-tab', 'tidy-a', 'tidy-b', 'find-local'].map(name => fixture.endpoint + '/native-tabs/' + name + '#closed-window-sample');
      const prior = fixture.endpoint + '/native-tabs/restore-b#prior-search-page';
      const initialUrls = urls.map((url,i)=>i===1 ? prior : url);
      const id = await start.evaluate(`chrome.windows.create({type:'normal',focused:false,url:${JSON.stringify(initialUrls)}}).then(w => w.id)`);
      const {cdp: memberPage} = await H.attach(port,t=>t.url===prior,'Search restore navigation fixture');
      clients.push(memberPage);
      await until('Fixture link available',()=>memberPage.evaluate("!!document.querySelector('#restore-next')"));
      await memberPage.send('Page.bringToFront');
      await memberPage.evaluate(`document.querySelector('#restore-next').href=${JSON.stringify(urls[1])}`);
      await memberPage.click('#restore-next');
      await until('Five ordinary tabs loaded', () => start.evaluate(`chrome.tabs.query({windowId:${id}}).then(t => t.length === 5 && t.every(x => x.status === 'complete') && t.every((x,i) => x.url === ${JSON.stringify(urls)}[i]))`));
      await start.evaluate(`chrome.windows.remove(${id})`);
      await until('Closed window recorded by Chromium', () => start.evaluate(`chrome.sessions.getRecentlyClosed().then(items => items.some(s => s.window?.tabs?.length === 5 && s.window.tabs[0].url === ${JSON.stringify(urls[0])}))`));
      await start.evaluate("document.querySelector('[data-role=local-search-toggle]').click()");
      await fill(start, {'local-search-input':'closed-window-sample'});
      const row = ROLE('local-search-item') + '[data-source="closed"]';
      const pageRow = ROLE('local-search-window-page');
      await until('First three matching pages and expansion offered', () => start.evaluate(`document.querySelectorAll('${pageRow}').length === 3 && !!document.querySelector('[data-role=local-search-window-more]')`));
      await start.click(ROLE('local-search-window-more'));
      await until('All five matching pages accessible', () => start.evaluate(`document.querySelectorAll('${pageRow}').length === 5 && document.querySelector('${pageRow}[aria-selected=true]') === document.querySelectorAll('${pageRow}')[3]`));
      const source = await start.evaluate('chrome.tabs.getCurrent().then(t => ({id:t.id, window:t.windowId}))');
      const fifth = await start.evaluate(`document.querySelectorAll('${pageRow}')[4].id`);
      await start.click('#'+fifth);
      await until('Only matching page opened in original window', () => start.evaluate(`chrome.tabs.query({windowId:${source.window}}).then(tabs => tabs.some(t=>t.active && t.url === ${JSON.stringify(urls[4])}) && !tabs.some(t=>t.url === ${JSON.stringify(urls[0])}))`));
      check(await start.evaluate(`chrome.sessions.getRecentlyClosed().then(items => items.some(s => s.window?.tabs?.length === 5 && s.window.tabs[4].url === ${JSON.stringify(urls[4])}))`), 'Opening one page consumed the closed window');
      await start.send('Page.bringToFront');
      const memberId = await start.evaluate(`chrome.sessions.getRecentlyClosed().then(items=>items.find(s=>s.window?.tabs?.[0]?.url===${JSON.stringify(urls[0])})?.window.tabs[1].sessionId)`);
      check(typeof memberId==='string' && memberId.length>0,'Missing native tab session ID');
      const restoreMember = ROLE('local-search-window-page-restore') + '[data-member-id=' + JSON.stringify(memberId) + ']';
      await until('Matching tab restore action ready',()=>visible(start,restoreMember));
      await start.click(restoreMember);
      const restoredMember = await until('Selected search result restored as a tab',()=>start.evaluate(`chrome.tabs.query({}).then(tabs=>tabs.find(t=>t.active && t.url===${JSON.stringify(urls[1])} && t.status==='complete')?.id)`));
      await start.evaluate(`chrome.tabs.goBack(${restoredMember})`);
      await until('Restored search result retained the previous page',()=>start.evaluate(`chrome.tabs.get(${restoredMember}).then(t=>t.url===${JSON.stringify(prior)} && t.status==='complete')`));
      const remaining = urls.filter((_,i)=>i!==1);
      await until('Four siblings remain closed',()=>start.evaluate(`chrome.sessions.getRecentlyClosed().then(items=>items.some(s=>s.window?.tabs?.length===4 && s.window.tabs.every((t,i)=>t.url===${JSON.stringify(remaining)}[i])))`));
      await start.send('Page.bringToFront');
      await until('Whole-window restore remains available', () => visible(start,row));
      await start.click(row);
      const restored = await until('Remaining four tabs restored together in original order', () => start.evaluate(`chrome.windows.getAll({populate:true}).then(windows => windows.find(w => w.type === 'normal' && w.tabs?.length === 4 && w.tabs.every((tab,i) => tab.url === ${JSON.stringify(remaining)}[i]))?.id)`));
      check(Number.isInteger(restored), 'Restored window missing');
      report.findClosedWindow = {initialPages:3, matchingPages:5, openedFifthPageAlone:true, sameNormalWindow:true, closedWindowStillAvailable:true, selectedMemberRestoredWithHistory:true, restorableAsOneWindow:true, remainingInOriginalOrder:4};
    });

    await step('findClosedTab', async () => {
      const start = await page('newtab', initialPage !== 'newtab');
      await until('New tab search control', () => visible(start,ROLE('local-search-toggle')));
      const url = fixture.endpoint + '/native-tabs/restore-a';
      const id = await start.evaluate(`(async () => (await chrome.tabs.create({url:${JSON.stringify(url)}, active:false})).id)()`);
      await until('Sample tab title', () => start.evaluate(`(async () => (await chrome.tabs.get(${id})).title === 'Naru restore-a')()`));
      await start.evaluate(`chrome.tabs.remove(${id})`);
      await until('Closed tab in native history', () => start.evaluate(`(async () => (await chrome.sessions.getRecentlyClosed()).some(s => s.tab?.url === ${JSON.stringify(url)}))()`));
      await start.evaluate("document.querySelector('[data-role=local-search-toggle]').click()");
      await fill(start,{'local-search-input':'restore-a'});
      const row = ROLE('local-search-item') + '[data-source="closed"]';
      await until('Closed tab shown with restore action', () => start.evaluate(`document.querySelector('${row}')?.textContent.includes('복원')`));
      await start.evaluate(`document.querySelector('${row}').click()`);
      await until('Selected closed tab restored', () => start.evaluate(`(async () => (await chrome.tabs.query({url:${JSON.stringify(url)}})).filter(t => t.active).length === 1)()`));
      report.findClosedTab = {title:'Naru restore-a',restored:true};
    });

    await step('findChatTitle', async () => {
      const setup = await page('settings');
      await until('Disposable workspace ready', async () => (await A.stateOf(setup)).ai?.workspace?.conversations);
      const fresh = await A.commandOf(setup,{type:'ai_new_conversation',project_id:null});
      check(fresh.ok,'Could not create a sample chat');
      const id = await until('Disposable conversation id', async () => (await A.stateOf(setup)).ai?.workspace?.active_id);
      const title = '제목 찾기 나루봄';
      const reply = await A.commandOf(setup,{type:'ai_rename_conversation', id, title});
      check(reply.ok,'Could not set a sample title');
      const start = await page('newtab');
      await until('Find button ready', () => visible(start,ROLE('local-search-toggle')));
      // Chromium may focus the omnibox when it opens a new tab. Invoke this fixture's
      // DOM controls directly to exercise selecting a chat, independent of host focus.
      const opened = await start.evaluate(`(() => {
        document.querySelector('${ROLE('local-search-toggle')}').click();
        return !document.querySelector('${ROLE('local-search-panel')}').hidden;
      })()`);
      check(opened, 'Chat search panel did not open');
      await fill(start,{'local-search-input':'나루봄'});
      const item = ROLE('local-search-item') + '[data-source="chats"]';
      await until('Local chat title found', () => start.evaluate(`document.querySelector('${item}')?.textContent.includes(${JSON.stringify(title)})`));
      await start.evaluate(`document.querySelector('${item}').click()`);
      await until('Selected conversation opened', () => start.evaluate(`location.href === ${JSON.stringify(PAGE('conversation'))}`));
      check((await A.stateOf(setup)).ai.workspace.active_id === id,'Unexpected conversation selected');
    });

    await step('localSearch', async () => {
      const setup = await page('settings');
      await until('Bookmark and history fixtures ready', () => setup.evaluate("!!chrome.bookmarks?.create && !!chrome.history?.addUrl"));
      const sample = fixture.endpoint + '/native-tabs/find-local';
      const saved = sample + '-saved';
      const id = await setup.evaluate(`(async () => {
        await chrome.bookmarks.create({title:'find-local 북마크',url:${JSON.stringify(saved)}});
        await chrome.history.addUrl({url:${JSON.stringify(saved)}});
        return (await chrome.tabs.create({url:${JSON.stringify(sample)},active:false})).id;
      })()`);
      await until('Local search sample loaded', () => setup.evaluate(`(async () => (await chrome.tabs.get(${id})).title === 'Naru find-local')()`));
      const start = await page('newtab');
      await until('New tab local search available', () => visible(start, ROLE('local-search-toggle')));
      await start.click(ROLE('local-search-toggle'));
      await fill(start, {'local-search-input':'find-local'});
      const option = source => ROLE('local-search-item') + '[data-source="' + source + '"]';
      await until('Results from all three local sources', async () =>
        (await Promise.all(['tabs','bookmarks','history'].map(source => visible(start, option(source))))).every(Boolean));
      await start.click(option('tabs'));
      await until('Selected native tab active', () => start.evaluate(`(async () => (await chrome.tabs.get(${id})).active)()`));
      await start.send('Page.bringToFront');
      await start.click(option('bookmarks'));
      await until('Selected bookmark navigated', () => start.evaluate(`location.href === ${JSON.stringify(saved)}`));
    });

    await step('localSearchExpansion', async () => {
      const start = await page('newtab');
      await until('Local search and browser stores ready', () => start.evaluate("!!chrome.bookmarks?.create && !!chrome.history?.addUrl && !!document.querySelector('[data-role=local-search-toggle]')"));
      const needle = 'naru-results48';
      const dest = fixture.endpoint + '/native-tabs/find-local-saved';
      const visits = Array.from({length:7}, (_, i) => dest + '?' + needle + '=' + (i + 1));
      const bookmarks = Array.from({length:11}, (_, i) => ({ title: needle + ' 문서 ' + (i + 1), url: dest + '#bookmark-' + (i + 1) }));
      bookmarks[0].title += ' 한글';
      await start.evaluate(`(async () => {
        for (const bookmark of ${JSON.stringify(bookmarks)}) await chrome.bookmarks.create(bookmark);
        for (const url of ${JSON.stringify(visits)}) await chrome.history.addUrl({url});
      })()`);
      await start.click(ROLE('local-search-toggle'));
      const input = ROLE('local-search-input');
      await start.click(input);
      await start.evaluate(`(() => {
        const box=document.querySelector('${input}');
        box.addEventListener('keydown', event => { if (event.key === 'ArrowDown') box.dataset.imeArrow = String(event.isComposing && !event.defaultPrevented); }, {once:true});
      })()`);
      await start.send('Input.imeSetComposition',{text:'한그',selectionStart:2,selectionEnd:2});
      await start.key('ArrowDown','ArrowDown',40);
      check(await start.evaluate(`document.querySelector('${input}').dataset.imeArrow === 'true'`),'Result list consumed an IME arrow');
      await start.send('Input.insertText',{text:'한글'});
      await until('Committed Korean search finds its bookmark', () => start.evaluate(`document.querySelector('${input}').value === '한글' && [...document.querySelectorAll('[data-role=local-search-item][data-source=bookmarks]')].some(el=>el.textContent.includes('한글'))`));
      await fill(start, {'local-search-input':needle});
      const row = source => ROLE('local-search-item') + '[data-source="' + source + '"]';
      const more = source => ROLE('local-search-source-more') + '[data-source="' + source + '"]';
      const count = source => start.evaluate('document.querySelectorAll(' + JSON.stringify(row(source)) + ').length');
      const historyHas = text => start.evaluate(`[...document.querySelectorAll(${JSON.stringify(row('history'))})].some(el => el.textContent.includes(${JSON.stringify(text)}))`);
      await until('Five bookmarks and five history rows on the initial search', async () =>
        await count('bookmarks') === 5 && await count('history') === 5 && await visible(start, more('bookmarks')) && await visible(start, more('history')));
      await start.click(more('bookmarks'));
      await until('First additional bookmark selected', () => start.evaluate(`(() => {
        const items=document.querySelectorAll(${JSON.stringify(row('bookmarks'))});
        return items.length === 10 && items[5].getAttribute('aria-selected') === 'true';
      })()`));
      check(await count('history') === 5, 'Expanding bookmarks expanded history');
      await start.click(more('bookmarks'));
      await until('All eleven bookmarks shown', async () => await count('bookmarks') === 11 && !await visible(start, more('bookmarks')));
      await start.click(more('history'));
      await until('Seven history results shown', async () => await count('history') === 7 && !await visible(start, more('history')));

      const fresh = fixture.endpoint + '/native-tabs/freshnote48#' + needle;
      const late = fixture.endpoint + '/native-tabs/history-day#later-title';
      const lateTitle = needle + ' 늦게 붙인 제목';
      const makeTab = url => start.evaluate(`chrome.tabs.create({active:false,url:${JSON.stringify(url)}}).then(t => t.id)`);
      const freshId = await makeTab(fresh);
      const lateId = await makeTab(late);
      try {
        await until('New visit added without changing query', () => historyHas('freshnote48#' + needle));
        await until('Other page loaded with its original title', () => start.evaluate(`chrome.tabs.get(${lateId}).then(t => t.status === 'complete' && t.title === 'Naru history-day')`));
        const background = (await H.attach(port, t => t.url === late, 'Local search title change')).cdp;
        try {
          await background.evaluate(`document.title=${JSON.stringify(lateTitle)}`);
          await until('New title in expanded history results', () => historyHas(lateTitle));
        } finally { background.close(); }
        await start.evaluate(`chrome.history.deleteUrl({url:${JSON.stringify(fresh)}})`);
        await until('Deleted visit removed without collapsing bookmarks or history', async () =>
          !await historyHas('freshnote48#' + needle) && await historyHas(lateTitle) && await count('bookmarks') === 11 && await count('history') === 8);
        const last = await start.evaluate(`[...document.querySelectorAll(${JSON.stringify(row('bookmarks'))})].at(-1).id`);
        const name = await start.evaluate(`document.getElementById(${JSON.stringify(last)}).querySelector('.local-search-title').textContent`);
        const chosen = bookmarks.find(b => b.title === name);
        check(!!chosen, 'Unrecognized last bookmark');
        await start.click('#' + last);
        await until('Later bookmark opened its own address', () => start.evaluate(`location.href === ${JSON.stringify(chosen.url)}`));
      } finally {
        const pages = await page('settings');
        await pages.evaluate(`chrome.tabs.remove(${JSON.stringify([freshId,lateId])})`);
      }
      report.localSearchExpansion = {initialPerSource:5,bookmarksOpenedFrom:11,historyExpandedTo:7,newVisit:true,lateTitle:true,
        deletedVisitRemoved:true,independentGroups:true,selectedFirstNewResult:true,chromiumKoreanComposition:true};
    });

    await step('savedTabGroups', async () => {
      const editor = await page('tab-tidy');
      await until('Saved group manager ready',()=>visible(editor,'#stg-refresh:enabled'));
      const urls = ['restore-b','restore-a'].map(p=>fixture.endpoint+'/native-tabs/'+p+'#saved-group');
      const original = await editor.evaluate(`(async () => {
        const {id:windowId}=await chrome.windows.getCurrent();
        const ids=[];
        for(const url of ${JSON.stringify(urls)}) ids.push((await chrome.tabs.create({windowId,url,active:false})).id);
        const id=await chrome.tabs.group({tabIds:ids,createProperties:{windowId}});
        await chrome.tabGroups.update(id,{title:'보관할 자료',color:'purple'});
        return {id,ids,windowId};
      })()`);
      await until('Original group pages loaded',()=>editor.evaluate(`chrome.tabs.query({groupId:${original.id}}).then(t => t.length===2 && t.every(x=>x.status==='complete'))`));
      await editor.click('#stg-refresh');
      const choice = '#stg-live [data-group-id="'+original.id+'"] input';
      await until('Current group is selectable',()=>visible(editor,choice));
      await editor.click(choice);
      await until('Group can be saved',()=>visible(editor,'#stg-save:enabled'));
      await editor.click('#stg-save');
      await until('Local snapshot saved',()=>visible(editor,'.stg-open:enabled'));
      await editor.evaluate('chrome.tabs.remove('+JSON.stringify(original.ids)+')');
      await editor.send('Page.reload',{ignoreCache:true});
      await until('Saved group survives page reload',()=>visible(editor,'.stg-open:enabled'));
      await editor.click('.stg-open');
      const restored = await until('Native group reopened',()=>editor.evaluate(`(async () => {
        const groups=await chrome.tabGroups.query({windowId:${original.windowId}});
        const group=groups.find(g=>g.id!==${original.id} && g.title==='보관할 자료' && g.color==='purple');
        if(!group) return;
        const tabs=(await chrome.tabs.query({groupId:group.id})).sort((a,b)=>a.index-b.index);
        if(tabs.length===2 && tabs.every(t=>t.status==='complete')) return tabs.map(t=>t.url);
      })()`));
      check(JSON.stringify(restored)===JSON.stringify(urls),'Reopened group lost the tab order or addresses');
      report.savedTabGroups={closedOriginal:true,persistedAfterReload:true,restoredOrderedTabs:restored.length,originalColorAndTitle:true};
    });

    await step('tidyTabs', async () => {
      const settings = await page('settings');
      const entry = ROLE('open-tab-tidy');
      const appearanceLink = '[data-role="settings-nav"] a[href="#appearance"]';
      await until('Settings sections loaded', () => settings.evaluate("!!document.querySelector('[data-role=settings-nav] [aria-current=page]')"));
      await settings.evaluate(`document.querySelector('${appearanceLink}').focus()`);
      for (const type of ['keyDown','keyUp']) await settings.send('Input.dispatchKeyEvent',{type,key:'Enter',code:'Enter',windowsVirtualKeyCode:13});
      await until('Tidy entry visible in Appearance', () => visible(settings,entry));
      await settings.click(entry);
      const tidy = await page('tab-tidy', false);
      const urls = ['tidy-a','tidy-b'].map(name => fixture.endpoint + '/native-tabs/' + name);
      const ids = await tidy.evaluate(`(async () => {
        const result = [];
        for (const url of ${JSON.stringify(urls)}) result.push((await chrome.tabs.create({url,active:false})).id);
        return result;
      })()`);
      const firstWindow = await tidy.evaluate('chrome.tabs.getCurrent().then(t=>t.windowId)');
      const other = await tidy.evaluate(`chrome.windows.create({type:'normal',focused:false,url:${JSON.stringify(urls.map(u=>u+'#second'))}}).then(w=>w.id)`);
      const secondIds = await until('Two ordinary tabs ready in other window',()=>tidy.evaluate(`chrome.tabs.query({windowId:${other}}).then(ts=>ts.length===2 && ts.every(t=>t.status==='complete' && t.url.endsWith('#second')) && ts.map(t=>t.id))`));
      const states = () => tidy.evaluate(`Promise.all(${JSON.stringify([...ids,...secondIds])}.map(id=>chrome.tabs.get(id)))`);
      await until('Sample tabs loaded', async () => (await states()).every(tab => tab.status === 'complete'));
      await tidy.click('#tt-scan');
      await until('Preview available', () => tidy.evaluate("document.querySelectorAll('#tt-list input:checked').length === 1 && !document.querySelector('#tt-apply').disabled"));
      await tidy.click('#tt-scope-all');
      await tidy.click('#tt-scan');
      await until('Two distinct window proposals',()=>tidy.evaluate("document.querySelectorAll('#tt-list input:checked').length===2 && !document.querySelector('#tt-apply').disabled"));
      check((await states()).every(t => t.groupId === -1), 'Preview grouped tabs before confirmation');
      await tidy.click('#tt-apply');
      await until('Selected tabs grouped', async () => {
        const [a,b,c,d] = await states();
        return a.windowId===firstWindow && b.windowId===firstWindow && c.windowId===other && d.windowId===other &&
          a.groupId>=0 && a.groupId===b.groupId && c.groupId>=0 && c.groupId===d.groupId && a.groupId!==c.groupId &&
          await tidy.evaluate(`Promise.all([${a.groupId},${c.groupId}].map(id=>chrome.tabGroups.get(id))).then(groups=>groups.every(g=>g.title==='127.0.0.1'))`);
      });
      await until('Undo available', () => tidy.evaluate("!document.querySelector('#tt-undo').disabled"));
      await tidy.click('#tt-undo');
      await until('Selected tabs ungrouped', async () => (await states()).every(t => t.groupId === -1));
      await tidy.evaluate(`chrome.windows.remove(${other})`);
      await tidy.evaluate(`chrome.tabs.remove(${JSON.stringify(ids)})`);
      report.tidyTabs = {currentWindowDefault:true,normalWindows:2,separateNativeGroups:2,keptOriginalWindows:true,undoUngrouped:4};
    });

    await step('restoreClosed', async () => {
      const shell = await page('conversation');
      const list = ROLE('browser-tab-list');
      await until('Sidebar available', async () => await visible(shell, list) || await visible(shell, ROLE('sidebar-open')));
      if (!await visible(shell, list)) await shell.click(ROLE('sidebar-open'));
      const sample = name => fixture.endpoint + '/native-tabs/restore-' + name;
      const regular = sample('tab');
      const closedId = await shell.evaluate(`(async () => (await chrome.tabs.create({url:${JSON.stringify(regular)},active:false})).id)()`);
      await until('Sample tab ready', () => shell.evaluate(`(async () => (await chrome.tabs.get(${closedId})).title === 'Naru restore-tab')()`));
      await shell.evaluate(`chrome.tabs.remove(${closedId})`);
      const restore = async match => {
        const sessionId = await until('Recoverable ' + match, () => shell.evaluate(`[...document.querySelectorAll('[data-session-id]')].find(row => row.textContent.includes(${JSON.stringify(match)}))?.getAttribute('data-session-id')`));
        await shell.click('[data-session-id=' + JSON.stringify(sessionId) + '] ' + ROLE('closed-restore'));
      };
      await restore('Naru restore-tab');
      await until('Tab restored', () => shell.evaluate(`(async () => (await chrome.tabs.query({url:${JSON.stringify(regular)}})).length === 1)()`));
      const urls = [sample('a'),sample('b')];
      const win = await shell.evaluate(`(async () => (await chrome.windows.create({url:${JSON.stringify(urls)}, focused:false})).id)()`);
      await until('Window tab titles ready', () => shell.evaluate(`(async () => (await chrome.tabs.query({windowId:${win}})).filter(t=>t.title?.startsWith('Naru restore-')).length === 2)()`));
      await shell.evaluate(`chrome.windows.remove(${win})`);
      await restore('창 (2개 탭)');
      await until('Both tabs restored in one window', () => shell.evaluate(`(async () => (await chrome.windows.getAll({populate:true})).some(w => w.id !== ${win} && ${JSON.stringify(urls)}.every(url => w.tabs?.some(t => t.url === url))))()`));
    });

    await step('tabGroups', async () => {
      const shell = await page('conversation');
      const list = ROLE('browser-tab-list');
      await until('Sidebar or expand button', async () => await visible(shell, list) || await visible(shell, ROLE('sidebar-open')));
      if (!await visible(shell, list)) await shell.click(ROLE('sidebar-open'));
      const [a, b] = await shell.evaluate(`(async () => {
        const {windowId} = await chrome.tabs.getCurrent();
        const a = await chrome.tabs.create({windowId, active:false, url:'about:blank#group-a'});
        const b = await chrome.tabs.create({windowId, active:false, url:'about:blank#group-b'});
        return [a.id,b.id];
      })()`);
      const control = (id, role) => list + ' li[data-tab-id="' + id + '"] ' + ROLE('browser-tab-' + role);
      const show = async id => {
        const toggle = control(id, 'actions');
        await until('Group row', () => visible(shell, toggle));
        if (!await visible(shell, control(id, 'group-name'))) await shell.click(toggle);
      };
      const edit = async (selector, value, event) => shell.evaluate(`(() => {
        const input = document.querySelector(${JSON.stringify(selector)});
        input.value = ${JSON.stringify(value)};
        input.dispatchEvent(new Event(${JSON.stringify(event)}, {bubbles: true}));
      })()`);
      const groupOf = id => shell.evaluate(`(async () => (await chrome.tabs.get(${id})).groupId)()`);
      await show(a);
      await edit(control(a,'group-name'), '나루 시험', 'input');
      await shell.click(control(a,'group-create'));
      const gid = await until('Native group created', async () => {
        const id = await groupOf(a);
        return id >= 0 && await shell.evaluate(`(async () => (await chrome.tabGroups.get(${id})).title === '나루 시험')()`) ? id : null;
      });
      await show(b);
      await until('Existing group available', () => shell.evaluate(
        `[...document.querySelector(${JSON.stringify(control(b,'group-select'))}).options].some(o => o.value === '${gid}')`));
      await edit(control(b,'group-select'), String(gid), 'change');
      await shell.click(control(b,'group-join'));
      await until('Second tab joined', async () => await groupOf(b) === gid);
      await show(a);
      await edit(control(a,'group-name'), '읽을 자료', 'input');
      await shell.click(control(a,'group-rename'));
      await until('Native group renamed', () => shell.evaluate(`(async () => (await chrome.tabGroups.get(${gid})).title === '읽을 자료')()`));
      await show(b);
      await shell.click(control(b,'ungroup'));
      await until('Other group member preserved', async () => await groupOf(b) === -1 && await groupOf(a) === gid);
    });

    await step('tabActions', async () => {
      const shell = await page('conversation');
      const list = ROLE('browser-tab-list');
      await until('Sidebar or expand button', async () => await visible(shell, list) || await visible(shell, ROLE('sidebar-open')));
      if (!await visible(shell, list)) await shell.click(ROLE('sidebar-open'));
      const [a,b] = await shell.evaluate(`(async () => {
        const {windowId} = await chrome.tabs.getCurrent();
        const a = await chrome.tabs.create({windowId, active:false, url:'about:blank#naru-first'});
        const b = await chrome.tabs.create({windowId, active:false, url:'about:blank#naru-second'});
        return [a.id,b.id];
      })()`);
      const row = list + ' li[data-tab-id="' + b + '"] ';
      const menu = row + ROLE('browser-tab-actions');
      await until('Second tab row', () => visible(shell, menu));
      await shell.click(menu);
      await shell.click(row + ROLE('browser-tab-move-up'));
      await until('Native order changed', () => shell.evaluate(`(async () =>
        (await chrome.tabs.get(${b})).index + 1 === (await chrome.tabs.get(${a})).index)()`));
      const duplicate = row + ROLE('browser-tab-duplicate');
      if (!await visible(shell, duplicate)) await shell.click(menu);
      await shell.click(duplicate);
      await until('Duplicated tab in original window', () => shell.evaluate(`(async () => {
        const original = await chrome.tabs.get(${b});
        const peers = await chrome.tabs.query({windowId:original.windowId});
        return peers.some(tab => tab.id !== original.id && tab.url === 'about:blank#naru-second');
      })()`));
    });

    let conversation;
    await step('sidebarAndDictation', async () => {
      conversation = await page('conversation');
      const sidebar = ROLE('browser-tabs');
      const unfold = ROLE('sidebar-open');
      await until('Conversation sidebar controls', async () => await visible(conversation, sidebar) || await visible(conversation, unfold));
      if (!await visible(conversation, sidebar)) await conversation.click(unfold);
      await until('Current browser tab in the conversation sidebar', async () => {
        return conversation.evaluate(`(async () => {
          const tab = await chrome.tabs.getCurrent();
          const list = document.querySelector(${JSON.stringify(ROLE('browser-tab-list'))});
          const rows = [...(list?.querySelectorAll('li') ?? [])];
          const row = rows.find(item => item.dataset.tabId === String(tab.id));
          return rows.length >= 2 && list.getClientRects().length &&
            row?.querySelector('button[aria-current="true"]')?.getClientRects().length > 0;
        })()`);
      });
      // The fresh account-free composer may hide its controls until a provider is connected.
      check(await conversation.evaluate(`document.querySelector(${JSON.stringify(ROLE('dictation'))})?.getAttribute('aria-label') === '음성 입력'`),
        'Missing dictation control in the conversation composer');
    });

    await step('bookmarkDeviceBridge', async () => {
      const sync = await page('cloud-sync');
      await fill(sync, { 'sync-endpoint': fixture.endpoint, 'sync-account': ACCOUNT, 'sync-object': BOOKMARK, 'sync-token': DEVICE_TOKEN });
      await until('Server bookmark read control', () => sync.evaluate('document.querySelector("#sync-read:enabled") !== null'));
      await sync.click('#sync-read');
      await until('Server bookmark rendered from HTTP 200', () => sync.evaluate(`
        document.querySelector('#sync-remote-summary').textContent.includes(${JSON.stringify(BOOKMARK_TITLE)}) &&
          document.querySelector('#sync-save:enabled') !== null`));
      check(fixture.calls.bookmarkRead === 1, 'Expected exactly one authenticated bookmark read');
    });

    await step('remoteTaskDeviceBridge', async () => {
      const remote = await page('remote-tasks');
      // The HTML may be available to DevTools while the trailing script is still loading.
      // Mount disables Disconnect before any user action, which certifies the submit handler is bound.
      await until('Remote task page mounted', () => remote.evaluate('document.querySelector("#disconnect:disabled") !== null'));
      await fill(remote, { endpoint: fixture.endpoint, account: ACCOUNT, role: 'receiver', token: DEVICE_TOKEN });
      check(await remote.evaluate(`document.querySelector('#connect-form').checkValidity() &&
        document.querySelector('#role').value === 'receiver' && document.querySelector('#connect:enabled') !== null`),
      'Receiver form did not accept the fixture fields');
      await remote.click('#connect');
      const result = await until('Remote task reply', () => remote.evaluate(`(() => {
        if (document.querySelector('#error')?.textContent.trim()) return 'error';
        if (!document.querySelector('#receiver')?.hidden &&
          document.querySelector('#received')?.textContent.includes('대기 중인 작업이 없습니다')) return 'empty';
        return '';
      })()`));
      check(result === 'empty', 'Receiver showed an error instead of the HTTP 204 empty state');
      check(fixture.calls.taskClaim === 1, 'Expected exactly one authenticated task claim');
    });

    await step('sitePasswords', async () => {
      const settings = await page('settings');
      await require('./helpers/cef-site-passwords.cjs')({settings, port, restart, fixtureRoot, nativeMenuAction, clients, report});
    });

    await step('vaultTotp', async () => {
      await require('./helpers/cef-vault-totp.cjs')({page, restart, nativeMenuAction, profile, report});
    });

    await step('vaultBackup', async () => {
      const vault = await page('vault');
      await until('Empty profile Vault loaded', () => visible(vault,'#vault-empty'));
      check(await vault.evaluate("document.querySelector('#vault-export').disabled"), 'An empty Vault offered export');
      await vault.typeInto('#vault-name','백업 시험 항목');
      await vault.click('#vault-generate');
      await until('Disposable item generated', () => visible(vault,'#vault-export:enabled'));
      for (const [button, cancel] of [['#vault-export','CancelVaultExport'],['#vault-restore','CancelVaultRestore']]) {
        await vault.click(button);
        await until('Backup scope review', () => visible(vault,'#vault-backup-review'));
        await vault.click('#vault-backup-confirm');
        check(await nativeMenuAction(vault,cancel) === 'invoked', 'The expected native Vault file dialog was not available');
        await until('Native cancellation reaches Vault', () => vault.evaluate("document.querySelector('#vault-status').textContent.includes('취소') && !document.querySelector('#vault-restore').disabled"));
      }
      check(await vault.evaluate("document.querySelectorAll('#vault-items .vault-row').length===1 && document.querySelector('#vault-items').textContent.includes('백업 시험 항목')"),
        'Cancelling the native choice changed the Vault');
      require('./helpers/cef-vault-backup.cjs')(fixtureRoot);
      await vault.click('#vault-restore');
      await vault.click('#vault-backup-confirm');
      const restored = await nativeMenuAction(vault, 'RestoreVaultFixture');
      check(restored === 'invoked','Native fixture restore failed: ' + restored);
      await until('Merged Vault with an existing name', () => vault.evaluate("document.querySelector('#vault-status').textContent.includes('1개를 복원') && document.querySelector('#vault-status').textContent.includes('1개는 기존') && document.querySelectorAll('#vault-items .vault-row').length===2"));
      await vault.send('Page.reload');
      await until('Restored entry survives reload', () => vault.evaluate("document.querySelector('#vault-items')?.textContent.includes('이전한 항목') && document.querySelectorAll('#vault-items .vault-row').length===2"));
      report.vaultBackup = {emptyExportDisabled:true, explicitReview:true, nativeSaveDialogCancelled:true,
        nativeOpenDialogCancelled:true, independentArchiveRestored:true, restored:1, skippedExisting:1, persistedAfterReload:true};
    });

    await step('vaultGeneratedEntry', async () => {
      const vault=await page('vault');
      await until('Disposable vault loaded',()=>visible(vault,'#vault-empty'));
      await vault.typeInto('#vault-name','여행 자료');
      await vault.click('#vault-generate');
      await until('Generated entry named in vault',()=>vault.evaluate("document.querySelector('#vault-items .vault-row')?.textContent.includes('여행 자료')"));
      await vault.typeInto('#vault-name','여행 자료');
      await vault.click('#vault-generate');
      await until('Duplicate name refused',()=>vault.evaluate("document.querySelector('#vault-status').textContent.includes('이미')"));
      await vault.send('Page.reload');
      await until('Generated entry persisted',()=>vault.evaluate("document.querySelectorAll('#vault-items .vault-row').length===1"));
      check(await vault.evaluate("Array.from(document.querySelectorAll('#vault-items .vault-row')).every(e=>e.textContent.includes('여행 자료'))") ,'Wrong saved entry');
      report.vaultGeneratedEntry={savedOnExplicitClick:true,duplicateLeftOriginal:true,persistedAfterReload:true};
    });

    await step('vaultList', async () => {
      const vault = await page('vault');
      await until('Fresh Vault list is empty', () => visible(vault, '#vault-empty'));
    });

    await step('terminalUi', async () => {
      const terminal = await page('terminal');
      await until('Terminal project UI', async () => await visible(terminal, ROLE('terminal-project')) &&
        await visible(terminal, ROLE('terminal-open')));
    });

    await step('restrictedRoutesRejectOtherPage', async () => {
      const other = conversation || await page('conversation');
      // A nonexistent project keeps the probe inert even if the page guard regresses.
      const terminal = { type: 'terminal_open', project_id: 'beta-smoke-nonexistent-project' };
      const inputs = [
        ['/v1/device', { type: 'naru_device_request', operation: 'object_get', endpoint: fixture.endpoint,
          account_id: ACCOUNT, object_id: BOOKMARK, token: DEVICE_TOKEN }],
        ['/v1/vault', { action: 'list' }],
        ['/v1/terminal', terminal],
        ['/v1/command', terminal],
      ];
      const statuses = await other.evaluate(`(async () => {
        const statuses = [];
        for (const [route, body] of ${JSON.stringify(inputs)}) {
          statuses.push((await naruApi('POST', route, body)).status);
        }
        return statuses;
      })()`);
      report.deniedStatuses = statuses;
      check(statuses?.length === inputs.length && statuses.every((status) => status === 403),
        'Device, Vault and terminal must all reject the conversation page with HTTP 403');
    });
    await step('backgroundDownload', async () => {
      let tab;
      const endpoint='https://naru-api.localhost/v1/durable-downloads';
      const post=(action,fields={})=>tab.evaluate(`fetch(${JSON.stringify(endpoint)},{method:'POST',headers:{'Content-Type':'application/json'},body:${JSON.stringify(JSON.stringify({action,...fields}))}}).then(r=>r.json())`);
      const file='재시작 #1.dat';
      const dest=path.join(profile,'export-destination',file);
      let id;
      const items=async()=>{const reply=await post('list');check(reply.ok&&Array.isArray(reply.items),'Cannot read fixture jobs');return reply.items;};
      try {
        const settings=await page('settings',false);
        check(await settings.evaluate(`fetch(${JSON.stringify(endpoint)},{method:'POST',headers:{'Content-Type':'application/json'},body:'{"action":"list"}'}).then(r=>r.status)`)===403, 'Download control exposed to another page');
        const source=await page('download-queue');
        await until('Background choice ready',()=>visible(source,'#dq-prepare-background:enabled'));
        const grantBefore=await source.evaluate("chrome.permissions.contains({permissions:['downloads']})");
        const draftUrl=fixture.endpoint+'/background/sample.dat';
        await source.typeInto('#dq-url',draftUrl);
        await source.click('#dq-prepare-background');
        tab=await page('durable-downloads',false);
        await until('Prepared address and suggested name',()=>tab.evaluate(`document.querySelector('#dd-url')?.value === ${JSON.stringify(draftUrl)} && document.querySelector('#dd-name')?.value === 'sample.dat' && !location.hash && !location.search`));
        check((await items()).length===0 && fixture.background.ranges.length===0,'Preparing the form started a file transfer');
        check(await source.evaluate("chrome.permissions.contains({permissions:['downloads']})")===grantBefore,'Preparing a background transfer changed permission');
        check(await tab.evaluate("!document.referrer.includes('sample.dat')"),'File address in referrer');
        await tab.typeInto('#dd-name',file);
        backgroundClean=false;
        await tab.click('#dd-start');
        const first=await until('Background job registered',async()=>{
          const rows=await items(); if(rows.length) return rows.find(x=>x.name===file);
          const message=await tab.evaluate("document.querySelector('#dd-status')?.textContent");
          if(message) report.backgroundStartMessage=message;
          return false;
        },20000);
        id=first.id;
        await until('Bytes served by the fixture',()=>fixture.background.sent>=131072,45000);
        const button = label => '#dd-list button[aria-label="‘'+file+'’ '+label+'"]';
        await until('Pause available',()=>visible(tab,button('일시중지')+':enabled'));
        await tab.click(button('일시중지'));
        await until('Windows transfer paused',async()=>(await items()).some(x=>x.id===id&&x.state==='paused'));
        await until('Resume available',()=>visible(tab,button('이어받기')+':enabled'));
        await tab.click(button('이어받기'));
        const resumedAt = fixture.background.sent;
        await until('Windows transfer sends more bytes after resuming',()=>fixture.background.sent>resumedAt,30000);
        await H.browserClose(port);
        await until('Browser closed while the transfer is active',()=>exit,20000);
        for(const client of clients.splice(0)) client.close();
        attachedPages.clear(); fixtureBrowserPid=undefined; exit=undefined; port=await A.reservePort();
        const closedAt=fixture.background.sent;
        await until('Transfer continues with the browser closed',()=>fixture.background.sent>closedAt,20000);
        const bytesWhileClosed=fixture.background.sent-closedAt;
        await launch(); tab=await page('durable-downloads');
        const ready=await until('Same persisted transfer ready',async()=>(await items()).find(x=>x.id===id && x.state==='ready'),55000);
        await until('Save action visible',()=>tab.evaluate("Array.from(document.querySelectorAll('#dd-list button')).some(b=>!b.disabled&&b.getClientRects().length&&b.textContent.includes('저장'))"));
        await tab.evaluate("Array.from(document.querySelectorAll('#dd-list button')).find(b=>b.getClientRects().length&&b.textContent.includes('저장')).setAttribute('data-fixture-save','1')");
        await tab.click('[data-fixture-save]');
        await until('Native save creates the selected file',()=>fs.existsSync(dest),25000);
        check(fs.readFileSync(dest).equals(fixture.background.bytes),'Background download differs from the fixture');
        report.backgroundDownload={addressAndSuggestedNamePrepared:true,downloadPermissionBeforePreparation:grantBefore,
          preparationStartedNoTransfer:true,permissionUnchanged:true,sourceAddressAbsentFromNavigation:true,
          sameIdAfterRestart:true,pausedAndResumed:true,bytesWhileClosed,
          sourceBytes:fixture.background.bytes.length,received:ready.received,exportMatches:true,unauthorizedPageDenied:true};
      } finally {
        if (!backgroundClean && tab) {
          try {
            for(const row of await items()) {
              check(row.name===file && (!id || row.id===id),'Unexpected item in disposable transfer list');
              const answer=await post('remove',{id:row.id});
              check(answer.ok,'Could not release fixture transfer');
            }
            backgroundClean=(await items()).length===0;
          } catch { /* Retain the isolated profile if native cleanup could not be confirmed. */ }
        }
      }
      check(backgroundClean,'The isolated job was not removed');
    });

    const checkRecovery = async (restart) => {
      const folder = path.join(profile,'queue-test-downloads');
      const url = fixture.endpoint + '/queue-fixture/recover.bin?scenario=' + (restart ? 'restart' : 'session');
      fixture.recover.ready = false;
      fixture.recover.offsets.length = 0;
      let queue = await page('download-queue');
      const permission = () => queue.evaluate("chrome.permissions.contains({permissions:['downloads']})");
      await until('Download permission API loaded', () => queue.evaluate("typeof chrome.permissions?.contains==='function'"));
      if (!await permission()) {
        await until('Grant downloads button ready', () => visible(queue,'#dq-grant'));
        await queue.evaluate("document.querySelector('#dq-grant').click()",{gesture:true});
        if (!await permission()) await nativeMenuAction(queue,'ExtensionPermission');
        await until('Downloads permission granted', permission);
      }
      const settingsTab = await H.openTab(port, 'chrome://settings/downloads');
      const {cdp:settings} = await H.attach(port, t => t.id === settingsTab.id, 'Disposable download preferences');
      clients.push(settings);
      const dest = await until('Native download destination', () => settings.evaluate("new Promise(resolve => chrome.settingsPrivate.getPref('download.default_directory', p => resolve(p?.value)))"));
      check(path.resolve(dest).toLowerCase() === path.resolve(folder).toLowerCase(), 'Download destination is outside the fixture');
      await queue.send('Page.bringToFront');
      await queue.evaluate(`chrome.downloads.download({url:${JSON.stringify(url)},saveAs:false})`);
      const item = () => queue.evaluate(`chrome.downloads.search({url:${JSON.stringify(url)}}).then(rows => rows[0])`);
      const interrupted = await until('Native interrupted download with partial data', async () => {
        const d=await item(); return d?.state==='interrupted' && d.canResume && d.bytesReceived>0 && d;
      },45000);
      // Wait out Chromium's own retry burst before manually resuming or closing the app.
      await until('Interrupted transfer settled', async () => {
        const d = await item();
        return d?.state === 'interrupted' && d.canResume && Date.now() - fixture.recover.lastRequestAt > 2200;
      }, 45000);
      if (!restart) {
        // Reopen the manager after newer completed files have pushed the real partial beyond its first page.
        const newerUrl=fixture.endpoint+'/finished-downloads/archive-note.txt';
        const newer=Array.from({length:51},(_,i)=>'naru-resume-history-'+i+'.txt');
        for (let i=0;i<newer.length;i+=8) {
          await Promise.all(newer.slice(i,i+8).map(filename=>queue.evaluate('chrome.downloads.download('+
            JSON.stringify({url:newerUrl,filename,saveAs:false})+')')));
        }
        await until('Newer fixture files complete',()=>queue.evaluate('chrome.downloads.search({url:'+JSON.stringify(newerUrl)+',state:"complete",limit:60}).then(rows=>rows.filter(x=>x.filename.includes("naru-resume-history-")).length===51)'),60000);
        queue=await page('download-queue');
        await until('Earlier interrupted history available',()=>visible(queue,'#dq-stopped-more:enabled'));
        check(!await visible(queue,'#dq-stopped-list button'),'Old partial unexpectedly present on the first page');
        await queue.click('#dq-stopped-more');
      }
      if (restart) {
        const partialFiles = () => fs.readdirSync(folder).map(name => ({name, bytes:fs.statSync(path.join(folder,name)).size}));
        report.partialAtClose = partialFiles();
        await H.browserClose(port);
        await until('Fixture exits before restart', () => exit,20000);
        report.partialAfterExit = partialFiles();
        for (const client of clients.splice(0)) client.close();
        attachedPages.clear(); fixtureBrowserPid=undefined; exit=undefined; port=await A.reservePort();
        await launch();
        queue=await page('download-queue');
        await queue.send('Page.bringToFront');
        const restored = await until('Chromium restored download history', item);
        if (!restored.canResume && restored.error === 'USER_CANCELED') {
          check(restored.id === interrupted.id && restored.bytesReceived === 0, 'Unexpected restored download');
          await until('Interrupted list has finished loading', () => queue.evaluate("!document.querySelector('#dq-stopped').hidden && /없습니다/.test(document.querySelector('#dq-stopped-summary').textContent)"));
          check(!await visible(queue, '#dq-stopped-list button'), 'A non-resumable download was offered for continuation');
          const partialAfterReload = partialFiles();
          const previousRequests = fixture.recover.offsets.length;
          await queue.click('#dq-show-restartable');
          const restartButton = '#dq-stopped-list button[data-action="restart"]';
          await until('Fresh restart available', () => visible(queue,restartButton));
          await queue.click(restartButton);
          await until('Original address ready to review', () => queue.evaluate("document.querySelector('#dq-url').value").then(value => value === url));
          check(fixture.recover.offsets.length === previousRequests, 'Review triggered a network request');
          const choice = path.join(fixtureRoot,'save-as-choice');
          fs.mkdirSync(choice,{recursive:true});
          fixture.recover.ready = true;
          await queue.click('#dq-save-as');
          const saved = await nativeMenuAction(queue,'RestartDownloadSave');
          check(saved === 'invoked', 'Fresh download Save As: ' + saved + '; new requests=' + (fixture.recover.offsets.length-previousRequests) + '; form=' + await queue.evaluate("document.querySelector('#dq-save-status').textContent"));
          const records = await until('New download complete and old record preserved', async () => {
            const matches = await queue.evaluate('chrome.downloads.search({url:' + JSON.stringify(url) + '})');
            const done = matches.find(x => x.id !== restored.id && x.state === 'complete');
            return done && matches.some(x => x.id === restored.id && x.state === 'interrupted') && done;
          },25000);
          const chosen = path.join(choice,'fresh-download.bin');
          check(path.resolve(records.filename).toLowerCase() === chosen.toLowerCase() && fs.readFileSync(chosen).equals(fixture.recover.bytes), 'Fresh download contents or path differ');
          const offsets = fixture.recover.offsets.slice(previousRequests);
          check(offsets.length && offsets.every(n => n === 0), 'Expected fresh transfer from byte zero');
          report.resumableDownloadRestart = {interruptedBytes:interrupted.bytesReceived,
            sameId:true, nativeState:restored.error, restoredBytes:restored.bytesReceived, offered:false,
            partialAfterReload, reviewedOriginal:true, noRequestOnReview:true, nativeSaveAs:true,
            newDownloadId:true, oldRecordPreserved:true, offsets, exactBytes:fixture.recover.bytes.length};
          return;
        }
      }
      try {
        await until('Previous transfer offered for resumption', () => queue.evaluate("Array.from(document.querySelectorAll('#dq-stopped-list button')).some(b=>b.textContent==='이어받기'&&!b.disabled&&b.getClientRects().length)"),16000);
      } catch (error) {
        const current=await item();
        report.interruptedState={before:{state:interrupted.state,canResume:interrupted.canResume,error:interrupted.error,bytes:interrupted.bytesReceived},
          after:current?{state:current.state,canResume:current.canResume,error:current.error,bytes:current.bytesReceived,paused:current.paused,exists:current.exists}:null,
          page:await queue.evaluate("({visible:document.visibilityState,permission:document.querySelector('#dq-permission-note')?.textContent,history:document.querySelector('#dq-stopped-summary')?.textContent,rows:document.querySelector('#dq-stopped-list')?.textContent})"),
          requestOffsets:fixture.recover.offsets};
        throw error;
      }
      const restored=await item();
      check(restored?.id===interrupted.id && restored.canResume && restored.state==='interrupted','Restored download identity/state changed');
      const requests=fixture.recover.offsets.length;
      fixture.recover.ready=true;
      await queue.evaluate("Array.from(document.querySelectorAll('#dq-stopped-list button')).find(b=>b.textContent==='이어받기'&&!b.disabled&&b.getClientRects().length).click()",{gesture:true});
      const done=await until('Resumed download complete',async()=>{const d=await item();return d?.state==='complete'&&d;},25000);
      check(path.dirname(path.resolve(done.filename)).toLowerCase()===path.resolve(folder).toLowerCase(),'Path outside disposable downloads');
      check(fs.readFileSync(done.filename).equals(fixture.recover.bytes),'Downloaded bytes differ from the source');
      check(fixture.recover.offsets.slice(requests).some(n=>n>0),'Transfer restarted from byte zero');
      report[restart ? 'resumableDownloadRestart' : 'resumableDownloadQueue'] = {
        interruptedBytes:interrupted.bytesReceived, sameId:true, restarted:restart, newerCompletedFiles:restart?0:51,
        rangeOffsets:fixture.recover.offsets.slice(requests), exactBytes:fixture.recover.bytes.length,
      };
    };
    await step('resumableDownloadQueue', () => checkRecovery(false));
    await step('resumableDownloadRestart', () => checkRecovery(true));

    await step('restoreClosedWindowMember', async () => {
      let shell;
      const openSidebar = async () => {
        shell = await page('conversation');
        await shell.send('Page.bringToFront');
        const list = ROLE('browser-tab-list');
        await until('Sidebar ready', async () => await visible(shell, list) || await visible(shell, ROLE('sidebar-open')));
        if (!await visible(shell, list)) await shell.click(ROLE('sidebar-open'));
      };
      await openSidebar();
      const observerWindow = await shell.evaluate('chrome.tabs.getCurrent().then(t=>t.windowId)');
      const pathFor = (name, fragment) => fixture.endpoint + '/native-tabs/restore-' + name + '#' + fragment;
      const before = pathFor('b','before'), picked = pathFor('tab','picked'), after = pathFor('b','after');
      const siblings = [pathFor('a','first'),pathFor('a','last')];
      const ordered = [siblings[0],before,siblings[1]];
      const win = await shell.evaluate(`chrome.windows.create({url:${JSON.stringify(ordered)},focused:false}).then(w=>w.id)`);
      const getTab = (id) => shell.evaluate(`chrome.tabs.get(${id}).then(t=>({url:t.url,status:t.status}))`);
      const at = (id,url) => until('Navigation to '+url,async()=>{const t=await getTab(id);return t.url===url && t.status==='complete';});
      const middle = await until('All three pages loaded',()=>shell.evaluate(`chrome.tabs.query({windowId:${win}}).then(ts=>
        ts.length===3 && ts.every((t,i)=>t.status==='complete' && t.url===${JSON.stringify(ordered)}[i]) && ts[1].id)`));
      await shell.evaluate(`chrome.tabs.update(${middle},{active:true})`);
      const {cdp: web} = await H.attach(port,t=>t.url===before,'Tab with fixture links');
      clients.push(web);
      await web.send('Page.bringToFront');
      for (const url of [picked,after]) {
        await web.click('#restore-next');
        await at(middle,url);
      }
      const history = await web.send('Page.getNavigationHistory');
      const entries = history.entries.map(entry=>entry.url);
      check([before,picked,after].every((url,i)=>entries[entries.length-3+i]===url),'Test did not create a three-page navigation history');
      await shell.evaluate(`chrome.tabs.goBack(${middle})`).catch(e=>{throw new Error('Original tab could not go back: '+e.message)}); await at(middle,picked);
      await shell.evaluate(`chrome.windows.remove(${win})`);
      const closed = () => shell.evaluate(`chrome.sessions.getRecentlyClosed({maxResults:25}).then(items=>{
        const index=items.findIndex(s=>s.window?.tabs?.some(t=>t.url===${JSON.stringify(siblings[0])}));
        if(index<0)return null;
        const w=items[index].window;
        return {index,id:w.sessionId,tabs:w.tabs.map(t=>({id:t.sessionId,url:t.url}))};
      })`);
      await until('Closed window in native list',closed);
      const newer=await shell.evaluate(`Promise.all(Array.from({length:9},(_,i)=>
        chrome.tabs.create({windowId:${observerWindow},url:${JSON.stringify(pathFor('tab','newer-'))}+i,active:false}).then(t=>t.id)))`);
      await until('Newer pages loaded',()=>shell.evaluate(`Promise.all(${JSON.stringify(newer)}.map(id=>chrome.tabs.get(id))).then(ts=>ts.every(t=>t.url?.includes('#newer-') && t.status==='complete'))`));
      await shell.evaluate(`(async()=>{for(const id of ${JSON.stringify(newer)})await chrome.tabs.remove(id)})()`);
      await until('Closed window beyond eight more recent items',async()=>(await closed())?.index>=8);
      await H.browserClose(port); await until('Closed browser before restoring',()=>exit,20000);
      check(exit.code===0,'Unexpected exit before restoring');
      for (const client of clients.splice(0)) client.close();
      attachedPages.clear(); fixtureBrowserPid=undefined; exit=undefined; port=await A.reservePort();
      await launch(); await openSidebar();
      const saved=await until('Closed window available after restart',closed);
      const member=saved.tabs.find(t=>t.url===picked);
      check(saved.index>=8 && member?.id && saved.id!==member.id,'Closed window/member was not retained as expected');
      const row='[data-session-id='+JSON.stringify(saved.id)+']';
      const toggle=row+' '+ROLE('closed-window-toggle');
      await until('First page of closed sessions ready',()=>visible(shell,ROLE('closed-more')));
      check(!await visible(shell,toggle),'Old window should not be on the first page');
      for(let i=0;i<3 && !await visible(shell,toggle);i++) await shell.click(ROLE('closed-more'));
      await until('Old window now listed',()=>visible(shell,toggle));
      await shell.click(toggle);
      const button=row+' '+ROLE('closed-member-restore')+'[data-member-id='+JSON.stringify(member.id)+']';
      await until('Selected member can be restored',()=>visible(shell,button));
      await shell.click(button);
      const restoredId=await until('Recovered just the selected tab',()=>shell.evaluate(`chrome.tabs.query({}).then(ts=>
        ts.find(t=>t.url===${JSON.stringify(picked)} && t.status==='complete')?.id)`));
      const remaining=await until('Only siblings remain in closed window',async()=>{
        const v=await closed(); return v && v.tabs.length===2 && v.tabs.every((t,i)=>t.url===siblings[i]) && v;
      });
      const turnHistory = async (method,url) => {
        try { await shell.evaluate(`chrome.tabs.${method}(${restoredId})`); } catch(e) { throw new Error('Recovered tab '+method+' to '+url+': '+e.message); }
        await at(restoredId,url);
      };
      await turnHistory('goBack',before);
      for (const url of [picked,after]) await turnHistory('goForward',url);
      await shell.send('Page.bringToFront');
      const restore='[data-session-id='+JSON.stringify(remaining.id)+'] '+ROLE('closed-restore');
      await until('Remaining window can be restored',()=>visible(shell,restore)); await shell.click(restore);
      await until('Sibling tabs restored in original order',()=>shell.evaluate(`chrome.windows.getAll({populate:true}).then(ws=>
        ws.some(w=>w.tabs?.length===2 && w.tabs.every((t,i)=>t.url===${JSON.stringify(siblings)}[i])))`));
      report.restoreClosedWindowMember={browserRestarted:true,newerRecords:saved.index,selectedTabRestored:true,
        backEntriesChecked:1,forwardEntriesChecked:2,remainingTabsRestoredInOrder:2};
    });

    await step('toolbarPin', async () => {
      let settings = await page('settings');
      const readPin = () => settings.evaluate('chrome.action.getUserSettings().then(x=>x.isOnToolbar)');
      await until('Shell action API available',()=>settings.evaluate('typeof chrome.action?.getUserSettings==="function"'));
      await until('Fresh profile has Naru on toolbar',readPin,5000);
      check(await settings.evaluate("chrome.action.getTitle({}).then(t=>t==='나루 옆 패널')"),'Side panel toolbar name missing');
      check(await settings.evaluate(`(async()=>{const path=chrome.runtime.getManifest().action.default_icon;
        const icon=new Image(); icon.src=chrome.runtime.getURL(typeof path==='string'?path:Object.values(path)[0]);
        await icon.decode(); return icon.naturalWidth===128 && icon.naturalHeight===128;})()`),'Toolbar image could not be decoded');
      const extId = await settings.evaluate('chrome.runtime.id');
      const item = await H.openTab(port, 'chrome://extensions/?id='+extId);
      const {cdp:details} = await H.attach(port,t=>t.id===item.id,'Disposable extension details');
      clients.push(details);
      const toggle = `(()=>{const roots=[document];for(const root of roots){for(const el of root.querySelectorAll('*')){
        if(el.shadowRoot)roots.push(el.shadowRoot);if(/^(pinToToolbar|pin-to-toolbar)$/i.test(el.id) && el.getClientRects().length)return el;
      }}return null;})()`;
      await until('Pin switch on Chromium extension details',()=>details.evaluate('!!'+toggle));
      const point = await details.evaluate(`(()=>{const row=${toggle};const sw=row.shadowRoot?.querySelector('cr-toggle');
        if(!sw || sw.disabled || !sw.checked)return null;sw.scrollIntoView({block:'center'});
        const rect=sw.getBoundingClientRect();return {x:rect.x+rect.width/2,y:rect.y+rect.height/2};})()`);
      check(point,'Pin switch is unavailable or its state disagrees with the toolbar');
      for(const type of ['mousePressed','mouseReleased']) await details.send('Input.dispatchMouseEvent',{type,...point,button:'left',buttons:type==='mousePressed'?1:0,clickCount:1});
      await until('User choice unpins toolbar',async()=>await readPin()===false);
      await H.browserClose(port);
      await until('Fixture closes with unpinned toolbar',()=>exit,20000);
      for(const client of clients.splice(0)) client.close();
      attachedPages.clear(); fixtureBrowserPid=undefined; exit=undefined; port=await A.reservePort();
      await launch();
      settings=await page('settings');
      await until('Settings available after restart',()=>settings.evaluate('typeof chrome.action?.getUserSettings==="function"'));
      check(await readPin()===false,'User toolbar preference was overwritten at startup');
      report.toolbarPin={freshPinned:true,naruIcon:true,userCanUnpin:true,unpinSurvivesRestart:true};
    });

    await step('panelDraftReceipt', async () => {
      const settings = await page('settings', initialPage !== 'settings');
      await until('Settings ready', () => visible(settings, ROLE('settings-nav')));
      check((await A.commandOf(settings, {type:'ai_new_conversation', project_id:null})).ok, 'Could not create panel parent');
      const parent = await until('Parent ready', async () => {
        const {workspace,session} = (await A.stateOf(settings)).ai;
        return session?.id === workspace?.active_id && session?.id;
      });
      const prompt = ROLE('prompt');
      async function sendAndContinue(client, first, next) {
        await until('Editable composer ready', () => client.evaluate(`!![...document.querySelectorAll('${prompt}')].find(e => e.getClientRects().length && !e.disabled && !e.readOnly)`));
        check(await client.evaluate(`(() => {
          const shown = selector => [...document.querySelectorAll(selector)].find(e => e.getClientRects().length);
          const field = shown('${prompt}');
          field.focus();
          field.value = ${JSON.stringify(first)};
          field.dispatchEvent(new Event('input', {bubbles:true}));
          const send = shown('[data-role="send"]');
          if (!send || send.disabled) return false;
          send.click();
          if (field.disabled || field.readOnly) return false;
          field.value = ${JSON.stringify(next)};
          field.dispatchEvent(new Event('input', {bubbles:true}));
          return true;
        })()`), 'Composer unavailable during delivery');
        await until('Original question answered', () => client.evaluate(`[...document.querySelectorAll('[data-role="session-answer-text"]')].some(e => e.getClientRects().length && e.innerText.includes(${JSON.stringify(first)}))`));
        check(await client.evaluate(`document.querySelector('${prompt}').value === ${JSON.stringify(next)}`), 'Delivery erased the next unsent draft');
      }
      await settings.evaluate('chrome.windows.getCurrent().then(w=>chrome.sidePanel.open({windowId:w.id}))',{gesture:true});
      const {cdp:panel} = await H.attach(port,t=>t.url===PAGE('sidepanel'),'Native side panel');
      clients.push(panel);
      await until('Parent menu ready',()=>visible(panel,ROLE('side-chat-menu-button')));
      await panel.click(ROLE('side-chat-menu-button'));
      await panel.click(ROLE('side-chat-new'));
      await until('Unsaved side chat ready',()=>visible(panel,ROLE('side-chat-back')));
      await sendAndContinue(panel,'곁대화에 보낸 질문','곁대화에서 이어 쓰는 글');
      const children = (await A.commandOf(settings,{type:'ai_side_chat_state',parent_id:parent})).side_chats;
      check(children.length===1,'Expected a single side chat');
      await settings.click(ROLE('open-mini-chat'));
      const {cdp:mini} = await H.attach(port,t=>t.url===PAGE('minichat'),'Mini chat');
      clients.push(mini);
      await until('Mini composer ready',()=>mini.evaluate(`document.querySelector('${prompt}')?.disabled === false`));
      await sendAndContinue(mini,'작은 창에 보낸 질문','작은 창에서 이어 쓰는 글');
      for (const id of [children[0].id,parent]) {
        const result=await A.commandOf(settings,{type:'ai_session_rows',conversation_id:id,after:null,limit:20});
        check(result.ok && result.rows.filter(r=>r.role==='user').length===1,'Unexpected number of user messages');
      }
      report.panelDraftReceipt={sideChatFirstSend:true,miniChatSend:true,unsentDraftsKept:true,sentOncePerConversation:true};
    });

    await step('newtabAskHandoff', async () => {
      const start=await page('newtab',initialPage!=='newtab');
      await until('New tab Ask ready',()=>visible(start,ROLE('mode-ask')));
      const cmd=message=>A.commandOf(start,message);
      check((await cmd({type:'ai_new_conversation',project_id:null})).ok,'Could not create existing fixture chat');
      check((await cmd({type:'ai_agent_mode',enabled:true,mode:'read'})).ok,'Local tool mode unavailable');
      await until('Ask stages a question',async()=>{const ai=(await A.stateOf(start)).ai;return ai.agent?.enabled && ai.agent?.available});
      await start.evaluate("localStorage.setItem('naru.ask-draft','폐기할 구형 질문')");
      const other=await page('conversation');
      const prompt=ROLE('prompt');
      await until('Existing conversation editable',()=>other.evaluate(`document.querySelector('${prompt}')?.disabled===false`));
      check(await other.evaluate(`document.querySelector('${prompt}').value===''`),'An unrelated tab claimed the obsolete prompt');
      const origin=await start.evaluate('chrome.tabs.getCurrent().then(t=>t.id)');
      await start.send('Page.bringToFront');
      await start.click(ROLE('mode-ask'));
      const question='새 탭에서 만든 질문은 이 탭으로만';
      await start.typeInto(ROLE('start-input'),question);
      await start.click(ROLE('start-submit'));
      await until('Question arrived in the same tab',()=>start.evaluate(`location.pathname.endsWith('/conversation.html') && document.querySelector('${prompt}')?.value===${JSON.stringify(question)}`));
      check(await start.evaluate('chrome.tabs.getCurrent().then(t=>t.id)')===origin,'Ask opened a different tab');
      check(await other.evaluate(`document.querySelector('${prompt}').value===''`),'Another conversation tab showed the Ask text');
      check(await start.evaluate("localStorage.getItem('naru.ask-draft')===null"),'The old shared prompt was left on disk');
      const ai=(await A.stateOf(start)).ai;
      check((ai.messages||[]).length===0,'Ask sent a tool-enabled draft without confirmation');
      report.newtabAskHandoff={boundToOrigin:true,noAutoSend:true,obsoleteSlotCleared:true,otherTabEmpty:true};
    });

    await step('episodicMemory', async () => {
      if (selected.has('newtabAskHandoff')) {
        delete env.NARU_AGENT_LEGACY;
        await restart();
      }
      await require('./helpers/cef-episodic-memory.cjs')({page, restart, report});
    });

    await step('memoryConsolidation', async () => {
      if (env.NARU_AGENT_LEGACY === '1') {
        delete env.NARU_AGENT_LEGACY;
        await restart();
      }
      await require('./helpers/cef-memory-consolidation.cjs')({page, restart, report, portOf: () => port, clients});
    });

    await step('semanticRecall', async () => {
      if (env.NARU_AGENT_LEGACY === '1') {
        delete env.NARU_AGENT_LEGACY;
        await restart();
      }
      await require('./helpers/cef-semantic-recall.cjs')({page, restart, report, portOf: () => port, clients});
    });

    await step('conversationDraftReload', async () => {
      const chat=await page('conversation');
      const prompt=ROLE('prompt');
      const cmd=value=>A.commandOf(chat,value);
      const state=async()=>(await A.stateOf(chat)).ai;
      const input=(client)=>client.evaluate(`document.querySelector('${prompt}')?.value`);
      const edit=(client,text)=>client.evaluate(`(() => {const el=document.querySelector('${prompt}');el.value=${JSON.stringify(text)};el.dispatchEvent(new Event('input',{bubbles:true}));})()`);
      const ready=(client)=>until('Editable conversation',()=>client.evaluate(`document.querySelector('${prompt}')?.disabled === false`));
      await ready(chat);
      const create=async()=>{
        check((await cmd({type:'ai_new_conversation',project_id:null})).ok,'Could not create a test conversation');
        return (await state()).workspace.active_id;
      };
      const selected=id=>until('Conversation displayed',()=>chat.evaluate(`!!document.querySelector('${'[data-role="conversation-list"] li[data-id='+JSON.stringify(id)+'] [aria-current="true"]'}')`));
      const reload=async()=>{
        await chat.evaluate('window.__draftReloadMarker=true');
        await chat.send('Page.reload');
        await until('Conversation page replaced',()=>chat.evaluate('!window.__draftReloadMarker && document.readyState === "complete"'));
        await ready(chat);
      };
      const a=await create();
      await selected(a);
      const first='첫 대화의\n작성 중인 글';
      await edit(chat,first);
      const b=await create();
      await selected(b);
      const second='다른 대화에서 나중에 보낼 글';
      await edit(chat,second);
      await reload();
      await selected(b);
      await until('Unsent text restored after reload',async()=>await input(chat)===second,3500);
      const known=new Set((await H.listTargets(port)).map(t=>t.id));
      await chat.evaluate('chrome.tabs.getCurrent().then(t=>chrome.tabs.duplicate(t.id)).then(t=>t.id)');
      const {cdp:copy}=await H.attach(port,t=>!known.has(t.id) && t.url.split('#')[0]===PAGE('conversation'),'Duplicate full conversation tab');
      clients.push(copy);
      await ready(copy);
      check(await input(copy)==='','Duplicated tab inherited another tab’s draft');
      await edit(copy,'복제한 탭의 독립 초안');
      await chat.send('Page.navigate',{url:PAGE('settings')});
      await until('Same tab opened settings',()=>visible(chat,ROLE('settings-nav')));
      await chat.send('Page.navigate',{url:PAGE('conversation')});
      await ready(chat);
      await until('Same-tab conversation restored',async()=>await input(chat)===second,3500);
      check((await cmd({type:'ai_select_conversation',id:a})).ok,'Cannot return to first conversation');
      await selected(a);
      await until('Inactive draft restored independently',async()=>await input(chat)===first,3500);
      await chat.click(ROLE('send'));
      await until('Sent draft cleared',async()=>await input(chat)==='');
      await reload();
      await selected(a);
      check(await input(chat)==='','Delivered text reappeared after reload');
      const saved=await cmd({type:'ai_session_rows',conversation_id:a,after:null,limit:20});
      check(saved.ok && saved.rows.filter(r=>r.role==='user').length===1,'Unexpected transcript after reload');
      check((await cmd({type:'ai_select_conversation',id:b})).ok,'Cannot return to second conversation');
      await selected(b);
      await until('Second draft still present',async()=>await input(chat)===second);
      await edit(chat,'');
      await reload();
      await selected(b);
      check(await input(chat)==='','Erased text reappeared on reload');
      report.conversationDraftReload={reload:true,settingsRoundTrip:true,distinctTab:true,inactiveDraft:true,sentOnce:true,eraseKept:true};
    });

    await step('conversationDraftSwitch', async () => {
      const chat=await page('conversation');
      const prompt=ROLE('prompt');
      const cmd=value=>A.commandOf(chat,value);
      const state=async()=>(await A.stateOf(chat)).ai;
      await until('Conversation ready',async()=>{const ai=await state();return ai.workspace?.ready && ai.model && await visible(chat,prompt)});
      const create=async title=>{
        check((await cmd({type:'ai_new_conversation',project_id:null})).ok,'Could not create fixture conversation');
        const id=(await state()).workspace.active_id;
        check((await cmd({type:'ai_rename_conversation',id,title})).ok,'Could not name fixture conversation');
        return id;
      };
      const a=await create('초안 첫 대화'),b=await create('초안 둘째 대화');
      const select=async id=>{
        if((await state()).workspace.active_id!==id) check((await cmd({type:'ai_select_conversation',id})).ok,'Could not select conversation');
        const current='[data-role="conversation-list"] li[data-id='+JSON.stringify(id)+'] [aria-current="true"]';
        await until('Conversation selection rendered',()=>chat.evaluate(`!!document.querySelector(${JSON.stringify(current)})`));
      };
      const text=()=>chat.evaluate("document.querySelector('[data-role=prompt]').value");
      const edit=async value=>chat.evaluate(`(()=>{const p=document.querySelector('[data-role=prompt]');p.value=${JSON.stringify(value)};p.dispatchEvent(new Event('input',{bubbles:true}));})()`);
      const first='첫 번째 대화에서만 보일 메모\n두 번째 줄',second='두 번째 대화의 별도 초안';
      await select(a); await edit(first);
      await select(b);
      check(await text()==='','First conversation text appeared in the second composer');
      await edit(second); await select(a);
      check(await text()===first,'First conversation multiline text was lost');
      const ai=await state();
      const rejected=await cmd({type:'ai_send',expected_active_id:b,provider:ai.provider,model:ai.model,prompt:'보내면 안 되는 이전 화면 요청'});
      check(!rejected.ok && rejected.error?.includes('선택한 대화가 바뀌었습니다'),'Host did not reject the stale target: '+JSON.stringify(rejected));
      check((await state()).workspace.active_id===a && await text()===first,'Refusal affected the active conversation');
      await chat.click(ROLE('send'));
      await until('Accepted draft cleared',async()=>await text()==='');
      const sentRows=async id=>{
        const reply=await cmd({type:'ai_session_rows',conversation_id:id,after:null,limit:20});
        check(reply.ok && Array.isArray(reply.rows),'Unable to read fixture transcript');
        return reply.rows;
      };
      await until('First conversation has the sent user message',async()=>JSON.stringify(await sentRows(a)).includes('첫 번째 대화에서만 보일 메모'));
      await select(b); check(await text()===second,'Sending in first conversation removed the second draft');
      check(!(await sentRows(b)).some(r=>r.role==='user'),'A user message reached the wrong conversation');
      check(!JSON.stringify(await sentRows(a)).includes('보내면 안 되는 이전 화면 요청'),'Stale request was recorded in the active conversation');
      await edit(''); await select(a); await select(b); check(await text()==='','Explicitly erased draft reappeared');
      report.conversationDraftSwitch={twoConversations:true,multilineKept:true,staleSendRejected:true,sentToOriginal:true,otherDraftKept:true,eraseKept:true};
    });

    await step('developerRoutineCli', async () => {
      const editor=await page('routines');
      await until('Fixture routine workspace ready',async()=>{const ai=(await A.stateOf(editor)).ai;return ai?.workspace?.ready && ai.model;});
      const cmd=(value)=>A.commandOf(editor,value);
      const cli=path.join(bundle,'naru-cli.exe');
      const execFile=require('node:util').promisify(require('node:child_process').execFile);
      const query=async (...args)=>JSON.parse((await execFile(cli,['--profile',profile,'--json','routines',...args],{env,windowsHide:true,encoding:'utf8',timeout:10000})).stdout);
      const name='터미널 달력 조회',prompt='이번 달에 읽은 책을 정리해 주세요.';
      check((await cmd({type:'ai_permission_settings_set',routine_timezone:'UTC'})).ok,'Fixture timezone unavailable');
      check((await cmd({type:'ai_routine_create',name,prompt,schedule:{kind:'monthly',day:-1,time:'10:15'},conversation:'new',tool_mode:'off'})).ok,'Fixture routine creation failed');
      const live=await until('UI has the saved routine',async()=>(await A.stateOf(editor)).ai.routines.items.find(r=>r.name===name));
      const list=await query('list'), summary=list.routines.find(item=>item.id===live.id);
      check(list.ok && summary?.status==='active' && summary.next_run_at_ms===live.next_run_at_ms && !('prompt' in summary),'CLI summary differs from the browser');
      const full=await query('get',live.id);
      check(full.ok && full.routine.prompt===prompt && full.routine.rule===live.rule && full.routine.schedule.day===-1 && full.timezone_key==='UTC',
        'CLI detail did not match the saved question, recurrence or time zone');
      check((await cmd({type:'ai_routine_pause',id:live.id,paused:true})).ok,'Fixture pause failed');
      const paused=await query('get',live.id);
      check(paused.routine.status==='paused' && paused.routine.next_run_at_ms===null,'CLI did not pick up the pause');
      await H.browserClose(port); await until('Closed profile ready for offline inspection',()=>exit,20000);
      check(exit.code===0,'Browser exited abnormally before offline read');
      const saved=path.join(profile,'naru','ai','routines.json');
      const original=fs.readFileSync(saved), stamp=fs.statSync(saved,{bigint:true}).mtimeNs;
      const offline=await query('get',live.id), offlineList=await query('list');
      check(JSON.stringify(offline)===JSON.stringify(paused) && offlineList.routines.some(r=>r.id===live.id && r.status==='paused'),'Closed-profile output changed');
      check(fs.readFileSync(saved).equals(original) && fs.statSync(saved,{bigint:true}).mtimeNs===stamp,'Offline inspection changed the routine store');
      report.developerRoutineCli={activeDefinition:true,monthEndRule:true,pausedDefinition:true,offlineList:true,offlineGet:true,unchangedFile:true};
    });

    await step('combinedBrowserImport', async () => {
      report.combinedBrowserImport = await require('./helpers/cef-browser-import.cjs')(page,env);
    });

    await step('fixtureTraffic', async () => {
      check(fixture.calls.unexpected === 0, 'The fixture received an unexpected request');
      const bookmarkReads = Number(selected.has('bookmarkDeviceBridge'));
      const taskClaims = Number(selected.has('remoteTaskDeviceBridge'));
      check(fixture.calls.bookmarkRead === bookmarkReads && fixture.calls.taskClaim === taskClaims, 'The fixture did not receive the expected requests');
    }, true);
    report.status = Object.values(report.checks).every(({ ok }) => ok) ? 'passed' : 'failed';
  } catch (error) {
    report.failure = failure(error);
  } finally {
    for (const client of clients) client.close();
    if (child) {
      try {
        if (!exit) await H.browserClose(port).catch(() => {});
        await until('Hidden browser shutdown', () => exit, 20_000);
        check(exit.code === 0, 'The hidden browser did not shut down cleanly');
        report.cleanShutdown = true;
      } catch (error) {
        if (!exit) child.kill();
        report.status = 'failed';
        report.shutdownFailure = failure(error);
      }
    }
    if (exit && verifiedPng && fs.existsSync(pngOutput) && fs.readFileSync(pngOutput).equals(verifiedPng)) fs.unlinkSync(pngOutput);
    if (exit && verifiedPdf && fs.existsSync(pdfOutput) && fs.readFileSync(pdfOutput).equals(verifiedPdf)) {
      fs.unlinkSync(pdfOutput);
    }
    if (fixture) {
      report.fixtureCalls = fixture.calls;
      await fixture.stop();
    }
    if (profile) {
      report.profileRemoved = false;
      if ((!child || exit) && backgroundClean) {
        try { report.profileRemoved = await cleanupProfile(root, fixtureRoot); }
        catch { /* Report the retained throwaway profile. */ }
      }
    }
  }
}

async function main() {
  const project = fs.realpathSync(path.resolve(__dirname, '..'));
  const args = process.argv.slice(2);
  const usage = 'Usage: node tests/cef-beta-surfaces-live.cjs [--bundle <debug bundle dir>] [--only=welcome,remote]';
  let bundle = path.join(project, 'target', 'cef', 'bundle', 'naru-cef');
  let stages = Object.keys(STEPS);
  for (let i = 0; i < args.length; i += 1) {
    const arg = args[i];
    if (arg === '--bundle') {
      check(args[i + 1] && !args[i + 1].startsWith('--'), usage);
      bundle = path.resolve(args[++i]);
    } else if (arg.startsWith('--only=')) {
      stages = arg.slice('--only='.length).split(',');
      check(stages.every((stage) => Object.hasOwn(STEPS, stage)), usage);
    } else throw new H.CheckFailure(usage);
  }
  const selected = new Set(stages.map((stage) => STEPS[stage]));
  const root = path.join(project, '.tools', 'smoke');
  fs.mkdirSync(root, { recursive: true });
  const report = { test: 'cef-beta-surfaces-live', startedAt: new Date().toISOString(), status: 'failed', selected: [...selected], checks: {} };
  await run(bundle, root, report, selected);
  report.finishedAt = new Date().toISOString();
  const output = path.join(root, 'cef-beta-surfaces-report-' + report.startedAt.replace(/[:.]/g, '-') + '.json');
  fs.writeFileSync(output, JSON.stringify(report, null, 2) + '\n');
  console.log(report.status.toUpperCase() + ' cef-beta-surfaces-live -> ' + path.relative(project, output));
  if (report.status !== 'passed') process.exitCode = 1;
}

main().catch((error) => { console.error(failure(error)); process.exitCode = 1; });
