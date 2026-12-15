'use strict';

const fs = require('node:fs/promises');
const path = require('node:path');
const fixture = require('./cef-service-fixture.cjs');
const {check, until} = require('./cef-cdp.cjs');

module.exports = async function firstAccountSetup(page, project, profile, report) {
  const directory = path.join(profile, 'first-account-service');
  const service = await fixture.startEmpty(project, directory);
  const account = 'new-owner';
  const url = service.origin + '/v1/accounts/' + account;
  const accountIds = async () => Object.keys(JSON.parse(await fs.readFile(path.join(directory, 'state.json'), 'utf8')).accounts);
  const visible = (selector) => page.evaluate('!!document.querySelector(' + JSON.stringify(selector) + ')?.getClientRects().length');
  async function review() {
    await page.click('#account-create-start');
    await page.typeInto('#account-create-bootstrap', service.bootstrap);
    await page.click('#account-create-review');
    await until('Account creation review', () => visible('#account-create-confirm:enabled'));
    check(await page.evaluate("document.querySelector('#account-create-review-server').textContent") === service.origin
      && await page.evaluate("document.querySelector('#account-create-review-account').textContent") === account,
      'The account review must identify its server and account');
  }
  try {
    await until('Owner settings ready', () => visible('#account-create-start:enabled'));
    await page.typeInto('#endpoint', service.origin);
    await page.typeInto('#account', account);
    await review();
    await page.click('#account-create-cancel');
    check((await accountIds()).length === 0, 'A cancelled account setup wrote to the server');
    await review();
    await page.click('#account-create-confirm');
    await until('New administrator credential ready', () => visible('#account-create-reveal:enabled'));
    check(await page.evaluate("!document.querySelector('#account-create-secret').value && document.querySelector('#account-create-connect').disabled"),
      'The new administrator credential must be accessible before leaving setup');
    await page.click('#account-create-reveal');
    const admin = await page.evaluate("document.querySelector('#account-create-secret').value");
    check(/^[A-Za-z0-9_-]{43}$/.test(admin) && admin !== service.bootstrap, 'Invalid generated administrator credential');
    const list = await fetch(url + '/devices', {headers:fixture.auth(admin)});
    check(list.status === 200 && (await list.json()).devices.length === 0, 'New account cannot list its devices');
    await page.click('#account-create-connect');
    await until('First device enrollment available', () => visible('#register-review:enabled'));
    await page.typeInto('#register-id', 'first-pc');
    await page.typeInto('#register-label', '첫 번째 PC');
    await page.click('#register-review');
    await page.click('#register-confirm');
    await until('First device credential ready', () => visible('#register-reveal:enabled'));
    await page.click('#register-reveal');
    const device = await page.evaluate("document.querySelector('#register-token').value");
    const response = await fetch(url + '/tab-group-copies', {headers:fixture.auth(device)});
    check(response.status === 200 && (await accountIds()).length === 1, 'First device could not open its own account');
    await page.click('#disconnect');
    check(await page.evaluate("['secret','account-create-bootstrap','account-create-secret','register-token'].every(id => !document.getElementById(id).value)"), 'Disconnect retained a credential field');
    report.firstAccountSetup = {cancelLeftServerEmpty:true, reviewNamedAccountAndServer:true,
      createdAccounts:1, adminAuthenticated:true, firstDeviceAuthenticated:true, disconnectClearedCredentials:true};
  } finally {
    await service.close();
  }
};
