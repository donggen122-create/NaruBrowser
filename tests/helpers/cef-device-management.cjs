'use strict';

const path = require('node:path');
const fixture = require('./cef-service-fixture.cjs');
const {check,until} = require('./cef-cdp.cjs');

module.exports = async function deviceOwnerManagement(page,project,profile,report) {
  const service=await fixture.start(project,path.join(profile,'owner-service'));
  const url=service.origin+'/v1/accounts/'+service.account;
  async function register(id,label) {
    const secret=fixture.secret();
    const res=await fetch(url+'/devices/'+id,{method:'PUT',headers:fixture.auth(service.token),body:JSON.stringify({label,device_secret:secret})});
    check(res.status===201,'Disposable device registration failed');
    return id+'.'+secret;
  }
  const access=async token=>(await fetch(url+'/tab-group-copies',{headers:fixture.auth(token)})).status;
  try {
    const sibling=await register('home-desktop','집 데스크톱');
    await until('Owner settings loaded',()=>page.evaluate("!!document.querySelector('#connect:enabled')"));
    await page.typeInto('#endpoint',service.origin);
    await page.typeInto('#account',service.account);
    await page.typeInto('#secret',service.token);
    await page.click('#connect');
    await until('Home desktop listed',()=>page.evaluate("!!document.querySelector('[data-device-id=home-desktop]')"));
    const onServer = async () => {
      const result = await fetch(url+'/devices',{headers:fixture.auth(service.token)});
      return (await result.json()).devices;
    };
    const reviewRegistration = async () => {
      await page.typeInto('#register-id','old-laptop');
      await page.typeInto('#register-label','이전 노트북');
      await page.click('#register-review');
      await until('Device registration review',()=>page.evaluate("!!document.querySelector('#register-confirm:enabled')?.getClientRects().length && document.querySelector('#register-review-section').textContent.includes('old-laptop')"));
    };
    await reviewRegistration();
    await page.click('#register-cancel');
    check((await onServer()).length===1,'Opening or cancelling a review registered a device');
    await reviewRegistration();
    await page.click('#register-confirm');
    await until('Device credential ready to reveal',()=>page.evaluate("!!document.querySelector('#register-reveal:enabled')?.getClientRects().length"));
    await page.click('#register-reveal');
    const first=await page.evaluate("document.querySelector('#register-token').value");
    check(/^old-laptop\.[A-Za-z0-9_-]{43}$/.test(first) && await access(first)===200,'Registered device credential cannot read account data');
    await page.click('#register-clear');
    check(await page.evaluate("!document.querySelector('#register-token').value"),'Dismissed credential is still present');
    await page.click('#refresh');
    const radio='input[data-device-id="old-laptop"]';
    await until('Both registered devices listed',()=>page.evaluate("document.querySelectorAll('#device-list input').length===2"));
    await page.click(radio);
    await page.click('#review');
    check(await page.evaluate("document.querySelector('#review-id').textContent==='old-laptop' && document.querySelector('#review-label').textContent==='이전 노트북'"),'Review did not identify the selected device');
    await page.click('#cancel');
    check(await access(first)===200,'Cancel revoked a device');
    await page.click('#review');
    await page.click('#confirm');
    await until('Only selected device marked revoked',()=>page.evaluate("document.querySelector('[data-device-id=old-laptop]')?.disabled && !document.querySelector('[data-device-id=home-desktop]')?.disabled && document.querySelector('#device-list').textContent.includes('폐기됨')"));
    check(await access(first)===401 && await access(sibling)===200,'Revocation did not match the selected device');
    await page.click('#disconnect');
    check(await page.evaluate("document.querySelector('#secret').value===''"),'Disconnect kept a credential');
    report.deviceOwnerManagement={registeredDevices:2,registeredThroughOwnerScreen:true,cancelledRegistrationWroteNothing:true,newCredentialAuthenticated:true,dismissedCredentialCleared:true,confirmationTargetShown:true,cancelPreservedAccess:true,revokedSelectedOnly:true,secretFieldCleared:true};
  } finally {await service.close();}
};
