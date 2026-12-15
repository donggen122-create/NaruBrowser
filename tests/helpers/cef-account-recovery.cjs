'use strict';

const path = require('node:path');
const fixture = require('./cef-service-fixture.cjs');
const {check, until} = require('./cef-cdp.cjs');

module.exports = async function accountRecovery(page, project, profile, report) {
  const service = await fixture.start(project, path.join(profile, 'account-recovery-service'));
  const base = service.origin + '/v1/accounts/' + service.account;
  const secret = fixture.secret();
  const device = 'linked-pc.' + secret;
  const bookmark = {kind:'naru_bookmark_v1', title:'복구 전 북마크', url:'https://example.test/kept'};
  const api = (method, suffix, token, body) => fetch(base + suffix, {
    method, headers:fixture.auth(token), body:body === undefined ? undefined : JSON.stringify(body),
  });
  const visible = (selector) => page.evaluate('!!document.querySelector(' + JSON.stringify(selector) + ')?.getClientRects().length');
  async function recoveryReview(key) {
    await page.typeInto('#endpoint', service.origin);
    await page.typeInto('#account', service.account);
    await page.click('#account-recover-start');
    await page.typeInto('#account-create-bootstrap', key);
    await page.click('#account-create-review');
    await until('Account recovery review', () => visible('#account-create-confirm:enabled'));
    check(await page.evaluate("document.querySelector('#account-create-review-account').textContent") === service.account
      && await page.evaluate("document.querySelector('#account-create-review-server').textContent") === service.origin,
      'Recovery review named a different account or server');
  }
  try {
    check((await api('PUT','/devices/linked-pc',service.token,{device_secret:secret,label:'연결된 PC'})).status === 201,
      'Could not register the existing device');
    check((await api('PUT','/objects/saved-link',device,{expected_version:0,value:bookmark})).status === 200,
      'Could not save the pre-recovery bookmark');

    await until('Owner page ready', () => visible('#connect:enabled'));
    await page.typeInto('#endpoint', service.origin);
    await page.typeInto('#account', service.account);
    await page.typeInto('#secret', service.token);
    await page.click('#connect');
    await until('Recovery key management', () => visible('#recovery-key-manage:enabled'));
    await page.click('#recovery-key-manage');
    await until('Recovery key setup', () => visible('#recovery-key-review:enabled'));
    await page.click('#recovery-key-review');
    await page.click('#recovery-key-confirm');
    await until('Recovery key ready', () => visible('#recovery-key-reveal:enabled'));
    await page.click('#recovery-key-reveal');
    const key = await page.evaluate("document.querySelector('#recovery-key-secret').value");
    check(/^[A-Za-z0-9_-]{43}$/.test(key) && key !== service.token, 'Invalid issued recovery key');
    await page.click('#recovery-key-clear');
    await page.click('#disconnect');

    await recoveryReview(key);
    await page.click('#account-create-cancel');
    check((await api('GET','/devices',service.token)).status === 200, 'Cancelling recovery replaced the account credential');
    await recoveryReview(key);
    await page.click('#account-create-confirm');
    await until('Recovered administrator credential', () => visible('#account-create-reveal:enabled'));
    check(await page.evaluate("!document.querySelector('#account-create-secret').value && document.querySelector('#account-create-connect').disabled"),
      'Administrator credential was exposed or dismissed before explicit access');
    await page.click('#account-create-reveal');
    const newAdmin = await page.evaluate("document.querySelector('#account-create-secret').value");
    check(/^[A-Za-z0-9_-]{43}$/.test(newAdmin) && newAdmin !== service.token && newAdmin !== key, 'Invalid replacement credential');
    await page.click('#account-create-connect');
    await until('Previously registered device listed', () => visible('[data-device-id="linked-pc"]'));
    check((await api('GET','/devices',service.token)).status === 401, 'Previous administrator still authenticated');
    check((await api('POST','/recover',key,{admin_secret:fixture.secret()})).status === 401, 'Spent recovery key issued a second credential');
    const status = await api('GET','/recovery-key',newAdmin);
    const keyState = await status.json();
    check(status.status === 200 && keyState.enabled === false && keyState.version === 2, 'Wrong post-recovery key state');
    const stored = await api('GET','/objects/saved-link',device);
    const data = await stored.json();
    check(stored.status === 200 && data.version === 1 && data.value.title === bookmark.title && data.value.url === bookmark.url,
      'Recovery changed the existing device access or bookmark');
    await page.click('#disconnect');
    report.accountRecovery = {issuedFromOwnerPage:true, cancelKeptOldAdmin:true, recoveredFromDisconnectedPage:true,
      oldAdminRejected:true, consumedKeyRejectedForNewCredential:true, existingDeviceAndBookmarkPreserved:true,
      replacementAdminAuthenticated:true, postRecoveryKeyVersion:keyState.version};
  } finally {
    await service.close();
  }
};
