'use strict';

const fs = require('node:fs');
const path = require('node:path');
const serviceFixture = require('./cef-service-fixture.cjs');
const H = require('./cef-cdp.cjs');
const {check, until} = H;
const role = name => '[data-role="' + name + '"]';

async function checkTableDownload(app, saved) {
  const block = '| 구분 | 값 |\n|---|---|\n| **서울**, 코드 | -12.5 |\n| =1+1 | [자료](https://example.test/hidden) |\n\n| 별도 표 |\n|---|\n| 제외할 값 |';
  const rows = [
    {id:1,role:'turn-lifecycle',event:'start',turnId:'table',runId:'run',timestamp:1000},
    {id:2,role:'user',content:[{type:'text',text:block}],timestamp:1001},
    {id:3,role:'assistant',content:[{type:'text',text:block}],stopReason:'stop',timestamp:1002},
    {id:4,role:'turn-lifecycle',event:'end',turnId:'table',runId:'run',timestamp:1003},
  ];
  await app.page.evaluate(`(() => {
    const rows = ${JSON.stringify(rows)};
    const view = NaruSessionView.createSessionView(document,{send:async () => ({ok:true,revision:1,rows,more:false})});
    view.el.id = 'export-table-fixture';
    document.body.appendChild(view.el);
    view.render({ai:{workspace:{active_id:'table',conversations:[]},session:{id:'table',status:'idle',last_row_id:4}}});
  })()`);
  const button = '#export-table-fixture [data-role=md-table-save]';
  await until('Completed answer has two table download buttons', async () => (await app.visible(button)) === 2);
  await app.page.click(button);
  const file = await until('Table downloaded', () => fs.readdirSync(saved).find(n => n.endsWith('.csv')));
  const csv = fs.readFileSync(path.join(saved,file),'utf8');
  check(csv === '\uFEFF구분,값\r\n"서울, 코드",-12.5\r\n\'=1+1,자료\r\n', 'Selected table CSV differs from the visible table');
}

module.exports = async function checkConversationShare(app, project, profile, report, exportOnly = false) {
  const prompt = '공유 시험 <자료> & 메모';
  await app.page.click(role('conversation-menu-button'));
  await app.page.click(role('conversation-snapshot-open'));
  const toggle = role('conversation-snapshot-message-toggle');
  await until('Messages in the preview', async () => await app.visible(toggle) > 1);
  await app.page.click(role('conversation-snapshot-select-none'));
  await app.page.click(toggle);
  const saved = path.join(profile, 'snapshot-output');
  fs.mkdirSync(saved);
  await app.page.send('Browser.setDownloadBehavior', {behavior:'allow', downloadPath:saved});
  try {
    if (exportOnly) {
      const selector = role('conversation-snapshot-format');
      for (const format of ['txt','md']) {
        await app.page.evaluate(`(() => { const select = document.querySelector(${JSON.stringify(selector)}); select.value = ${JSON.stringify(format)}; select.dispatchEvent(new Event('change',{bubbles:true})); })()`);
        await app.page.click(role('conversation-snapshot-save'));
        const name = await until('Reviewed transcript downloaded as '+format, () => fs.readdirSync(saved).find(n => n.endsWith('.'+format)));
        const body = fs.readFileSync(path.join(saved,name),'utf8');
        check(body.includes(prompt) && !body.includes('파일을 만들었습니다.') && !body.includes('notes-1.md'), 'Transcript export included an unselected answer');
        check(format === 'txt' ? body.includes('[사용자]') : body.includes('## 사용자'), 'Missing role in transcript export');
      }
      await app.page.click(role('conversation-snapshot-close'));
      await checkTableDownload(app, saved);
      report.checks.localExports = {reviewedMessages:1, text:true, markdown:true, selectedTableCsv:true, spreadsheetFormulaQuoted:true};
      return;
    }
    await app.page.click(role('conversation-snapshot-save'));
    const file = await until('Saved HTML', () => fs.readdirSync(saved).find(n => n.endsWith('.html')));
    const html = fs.readFileSync(path.join(saved, file), 'utf8');
    check(html.includes('공유 시험 &#60;자료&#62; &#38; 메모') && (html.match(/<li class="/g) || []).length === 1, 'Saved HTML did not contain exactly the reviewed message');
  } finally {
    await app.page.send('Browser.setDownloadBehavior', {behavior:'default'});
  }
  report.checks.offlineSnapshot = {savedHtml:true,selectedMessages:1,escapedText:true};

  const service = await serviceFixture.start(project,path.join(profile,'share-server'));
  const {origin, account, token} = service;
  let owner, reader;
  try {
    await app.page.click(role('conversation-snapshot-share'));
    owner = (await H.attach(app.port, t => t.url.includes('/conversation-share.html#'), 'Share owner screen')).cdp;
    await until('Only the chosen message reached the owner page', () => owner.evaluate("document.querySelector('#share-messages')?.children.length === 1 && document.querySelector('#share-messages').textContent.includes(" + JSON.stringify(prompt) + ")"));
    await owner.typeInto('#share-endpoint', origin);
    await owner.typeInto('#share-account', account);
    await owner.typeInto('#share-token', token);
    await owner.typeInto('#share-title', '링크 시험');
    const shares = origin + '/v1/accounts/' + account + '/shares';
    const listed = await fetch(shares, {headers:serviceFixture.auth(token)});
    check(listed.ok && (await listed.json()).shares.length === 0, 'A share was created before approval');
    await owner.click('#share-confirm');
    await owner.click('#share-create');
    const link = await until('Read-only share link', () => owner.evaluate("document.querySelector('#share-link').textContent || null"));
    check(link.startsWith(origin + '/share#' + account + '/'), 'Unexpected link origin or account');
    await H.openTab(app.port, link);
    reader = (await H.attach(app.port, t => t.url.startsWith(origin + '/share#'), 'Recipient reader')).cdp;
    await until('Recipient read selected text', () => reader.evaluate("document.querySelector('#messages .text')?.textContent === " + JSON.stringify(prompt)));
    check(await reader.evaluate("document.querySelector('#title').textContent === '링크 시험' && document.querySelectorAll('#messages li').length === 1 && !document.querySelector('#messages .text').children.length"), 'Wrong recipient content');

    await owner.click('#share-list');
    await until('Owned share in management list', () => owner.evaluate("!!document.querySelector('#share-items button')"));
    await owner.click('#share-items button');
    await owner.click('#share-revoke-confirm');
    await until('Revocation recorded', () => owner.evaluate("document.querySelector('#share-items')?.textContent.includes('폐기됨')"));
    await reader.send('Page.reload', {ignoreCache:true});
    await until('Revoked share unavailable to the recipient', () => reader.evaluate("document.querySelector('#status')?.textContent.includes('폐기') && document.querySelector('#messages')?.children.length === 0"));
    report.checks.shareLink = {localService:true,explicitCreate:true,recipientReadSelectedOnly:true,revokedLinkRejected:true};
  } finally {
    owner?.close();
    reader?.close();
    await service.close();
  }
};
