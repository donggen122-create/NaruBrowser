'use strict';

const { createHmac } = require('node:crypto');
const fs = require('node:fs');
const path = require('node:path');
const { check, delay, until } = require('./cef-cdp.cjs');

const NAME = '나루 테스트 인증 코드';
const INVALID_ERROR = '올바른 TOTP 설정 키 또는 otpauth://totp 주소를 입력해 주세요.';
const ROW = '.vault-row[data-vault-kind="totp"]';
const CODE = ROW + ' .vault-totp-code';
const ADD = '#vault-add-totp';
const action = name => ROW + ' [data-vault-action="' + name + '"]';
const PERIOD = 30;
// These public fixture strings are typed only by the isolated native dialog helper.
const FIXTURE_SEEDS = [
  'GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ',
  'GA4TQNZWGU2DGMRRGA4TQNZWGU2DGMRR',
  'INVALID0TESTSEED',
];
const KEYS = ['12345678901234567890', '09876543210987654321'];

function referenceTotp(key, expiresAt) {
  const counter = Buffer.alloc(8);
  counter.writeBigUInt64BE(BigInt(expiresAt / PERIOD - 1));
  const digest = createHmac('sha1', key).update(counter).digest();
  const offset = digest.at(-1) & 15;
  return String((digest.readUInt32BE(offset) & 0x7fffffff) % 1_000_000).padStart(6, '0');
}

module.exports = async function vaultTotp({ page, restart, nativeMenuAction, profile, report }) {
  const realProfile = fs.realpathSync(profile);
  check(/^cef-beta-surfaces-[a-z0-9]+$/i.test(path.basename(realProfile)) &&
    !fs.lstatSync(profile).isSymbolicLink(), 'Expected an isolated TOTP fixture profile');

  let vault = await page('vault');
  const evaluate = expression => vault.evaluate(expression);
  const enabled = selector => evaluate('Boolean(document.querySelector(' + JSON.stringify(selector + ':enabled') + ')?.getClientRects().length)');
  const namedRow = () => evaluate(`(() => {
    const rows = document.querySelectorAll(${JSON.stringify(ROW)});
    return rows.length === 1 && rows[0].querySelector('strong')?.textContent === ${JSON.stringify(NAME)};
  })()`);
  const hiddenCode = () => evaluate(`(() => {
    const code = document.querySelector(${JSON.stringify(CODE)});
    return !!code && !code.getClientRects().length && !code.hasAttribute('data-expires-at') && code.textContent === '';
  })()`);
  const status = text => evaluate(`document.querySelector('#vault-status')?.textContent === ${JSON.stringify(text)}`);
  const verifyRenderer = async () => {
    const snapshot = await evaluate(`document.documentElement.outerHTML +
      [...document.querySelectorAll('input, textarea')].map(field => field.value).join('\\n')`);
    check([...FIXTURE_SEEDS, ...KEYS].every(seed => !snapshot.toUpperCase().includes(seed)),
      'A fixture setup key appeared in Vault renderer markup or fields');
  };

  const native = async (button, fixtureAction) => {
    await until('Native TOTP action available', () => enabled(button));
    await vault.click(button);
    check(await nativeMenuAction(vault, fixtureAction) === 'invoked', 'Expected the isolated masked TOTP dialog');
  };
  const reveal = async key => {
    const button = action('show_totp');
    await until('TOTP reveal available in the foreground Vault', async () =>
      await evaluate('!document.hidden') && await enabled(button));
    // Give the click and the native reply time to land in the same 30-second window.
    const remaining = PERIOD * 1000 - Date.now() % (PERIOD * 1000);
    if (remaining < 2000) await delay(remaining + 100);
    const before = Math.floor(Date.now() / 1000);
    await vault.click(button);
    const shown = await until('TOTP code revealed', () => evaluate(`(() => {
      const code = document.querySelector(${JSON.stringify(CODE)});
      return code?.getClientRects().length ? { code: code.textContent, expiresAt: Number(code.dataset.expiresAt) } : null;
    })()`));
    check(Number.isSafeInteger(shown.expiresAt) && shown.expiresAt % PERIOD === 0 &&
      shown.expiresAt > before && shown.expiresAt <= Math.floor(Date.now() / 1000) + PERIOD,
    'TOTP expiry did not describe the current interval');
    check(shown.code === referenceTotp(key, shown.expiresAt), 'TOTP code did not match the independent reference');
    await verifyRenderer();
    return shown.expiresAt;
  };
  const waitForHiddenRow = () => until('TOTP row loaded with the code hidden', async () => await namedRow() && await hiddenCode());

  await until('Vault loaded', () => evaluate("Boolean(document.querySelector('#vault-empty')?.getClientRects().length)"));
  await vault.typeInto('#vault-name', NAME);
  await native(ADD, 'InvalidVaultTotpFixture');
  await until('Invalid TOTP setup rejected with a fixed error', () => status(INVALID_ERROR));
  check(await evaluate('!document.querySelector(' + JSON.stringify(ROW) + ')'), 'Invalid TOTP setup created a row');
  await verifyRenderer();

  await vault.typeInto('#vault-name', NAME);
  await native(ADD, 'AddVaultTotpFixture');
  await waitForHiddenRow();
  check(await enabled(action('copy_totp')), 'TOTP did not offer a code-copy control');
  await reveal(KEYS[0]);
  await vault.click(action('hide_totp'));
  await until('Explicit hide removed the TOTP code', hiddenCode);
  await reveal(KEYS[0]);
  const settings = await page('settings');
  await settings.send('Page.bringToFront');
  await until('Backgrounding Vault removed the TOTP code', async () => await evaluate('document.hidden') && await hiddenCode());
  await vault.send('Page.bringToFront');
  const expiresAt = await reveal(KEYS[0]);
  await until('Expired TOTP removed the code and offered reveal again',
    async () => Date.now() >= expiresAt * 1000 && await hiddenCode() && await enabled(action('show_totp')),
    Math.max(1000, expiresAt * 1000 - Date.now() + 4000));

  await native(action('replace_totp'), 'CancelVaultTotpFixture');
  await until('Native TOTP replacement cancellation reached Vault', () => status('입력을 취소했습니다.'));
  await reveal(KEYS[0]);
  await native(action('replace_totp'), 'ReplaceVaultTotpFixture');
  await waitForHiddenRow();
  await reveal(KEYS[1]);

  const timeOrigin = await evaluate('performance.timeOrigin');
  await vault.send('Page.reload');
  await until('New Vault document loaded', async () => await evaluate('performance.timeOrigin') !== timeOrigin);
  await waitForHiddenRow();
  await reveal(KEYS[1]);
  await restart();
  vault = await page('vault');
  await waitForHiddenRow();
  await reveal(KEYS[1]);

  await vault.click(action('delete'));
  await until('TOTP delete needs confirmation', async () => await namedRow() && await enabled(action('confirm_delete')));
  await vault.click(action('confirm_delete'));
  await until('Confirmed TOTP delete removed the fixture', () => evaluate("Boolean(document.querySelector('#vault-empty')?.getClientRects().length)"));
  await verifyRenderer();
  report.vaultTotp = {
    nativeMaskedEnrollment: true, fixedInvalidInputError: true, setupKeyAbsentFromDom: true,
    independentCodeAndExpiry: true, explicitHideAndReopen: true, hiddenWhenBackgrounded: true, expiredCodeRemoved: true,
    cancelledReplacementPreservedCode: true, nativeReplacement: true, persistedAfterReload: true,
    persistedAfterRestart: true, confirmedDeletion: true,
  };
};
