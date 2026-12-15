'use strict';

const fs = require('node:fs');
const path = require('node:path');
const H = require('./cef-cdp.cjs');
const { reservePort } = require('../cef-page-actions-live.cjs');
const serviceFixture = require('./cef-service-fixture.cjs');
const { check, until } = H;

module.exports = async function deviceSharedLink({ sender, exe, env, project, fixtureRoot, senderPort, fill, tasksUrl, link, report }) {
  const service = await serviceFixture.start(project, path.join(fixtureRoot, 'link-service'));
  const device = 'link-receiver';
  const secret = serviceFixture.secret();
  const peerPort = await reservePort();
  let child, receiver, exited;
  const tabs = async (port, url) => (await H.listTargets(port)).filter(target => target.type === 'page' && target.url === url);
  async function expect(page, message, expression) {
    await until(message, () => page.evaluate(expression));
  }
  async function connect(page, role, token) {
    await expect(page, 'Task page initialized', "Boolean(document.querySelector('#disconnect:disabled'))");
    await fill(page, { endpoint:service.origin, account:service.account, role, token });
    await page.click('#connect');
    await expect(page, role + ' connected', "!document.getElementById(" + JSON.stringify(role) + ").hidden");
  }
  try {
    const registered = await fetch(service.origin + '/v1/accounts/' + service.account + '/devices/' + device, {
      method:'PUT', headers:serviceFixture.auth(service.token), body:JSON.stringify({ label:device, device_secret:secret }),
      signal:AbortSignal.timeout(5000),
    });
    check(registered.status === 201, 'Could not register link recipient');
    const profile = path.join(fixtureRoot, 'receiving-profile');
    const temp = path.join(profile, 'temp');
    fs.mkdirSync(temp, { recursive:true });
    child = H.spawnApp(exe, ['--profile=' + profile, '--naru-debug-port=' + peerPort, '--url=' + tasksUrl, '--disable-background-networking'],
      { cwd:path.dirname(exe), stdio:'ignore', env:{ ...env, TEMP:temp, TMP:temp } });
    child.once('exit', code => { exited = { code }; });
    child.once('error', () => { exited = { code:null }; });
    ({ cdp:receiver } = await H.attach(peerPort, target => target.url === tasksUrl, 'Separate receiving browser'));
    await connect(receiver, 'receiver', device + '.' + secret);
    await connect(sender, 'sender', service.token);
    await fill(sender, { target:device, kind:'share_link', 'input-url':link });
    let previousId = '';
    for (const decision of ['reject', 'allow']) {
      await sender.click('#send');
      await expect(sender, 'Distinct queued request', "document.querySelector('#sent-id').value && document.querySelector('#sent-id').value !== " +
        JSON.stringify(previousId) + " && document.querySelector('#sent').textContent.includes('대기 중')");
      previousId = await sender.evaluate("document.querySelector('#sent-id').value");
      await receiver.click('#receive');
      await expect(receiver, 'Exact web address visible before decision', "!document.querySelector('#decision').hidden && document.querySelector('#task-text').textContent === " + JSON.stringify(link));
      check(!(await tabs(peerPort, link)).length, 'Link opened before review');
      await receiver.click('#' + decision);
      const receipt = decision === 'reject' ? '사용자가 거절함' : '대상 기기에서 링크를 받음';
      await expect(receiver, 'Local decision received', "document.querySelector('#received').textContent.includes(" + JSON.stringify(receipt) + ")");
      await sender.click('#read');
      await expect(sender, 'Sender sees recipient decision', "document.querySelector('#sent').textContent.includes(" + JSON.stringify(receipt) + ")");
      check(!(await tabs(peerPort, link)).length, 'Decision navigated the recipient');
      if (decision === 'reject') check(await receiver.evaluate("document.querySelector('#received-link').hidden"), 'Rejected link still offered for opening');
    }
    await expect(receiver, 'Received address ready to open', "!document.querySelector('#received-link').hidden && document.querySelector('#received-url').textContent === " + JSON.stringify(link));
    await receiver.click('#open-link');
    await until('Exactly one recipient tab opened', async () => (await tabs(peerPort, link)).length === 1);
    await expect(receiver, 'Link opening confirmed', "document.querySelector('#link-opened').textContent.includes('새 탭을 열었습니다')");
    check((await tabs(peerPort, tasksUrl)).length === 1 && !(await tabs(senderPort, link)).length, 'Original receiving page or sender tabs changed');
    report.deviceSharedLink = { isolatedBrowsers:2, realLoopbackService:true, fullAddressReviewed:true, rejectedWithoutOpening:true,
      acceptanceWithoutNavigation:true, senderReceivedDecision:true, separateClickOpenedOneRecipientTab:true, originalPagePreserved:true };
  } finally {
    receiver?.close();
    try {
      if (child && !exited) {
        await H.browserClose(peerPort).catch(() => {});
        try { await until('Receiving browser exited', () => exited, 10000); }
        catch (error) { child.kill(); throw error; }
      }
      if (exited) check(exited.code === 0, 'Receiving browser exited abnormally');
    } finally { await service.close(); }
  }
};
