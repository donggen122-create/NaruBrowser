'use strict';

// Chromium's generative-AI settings in chrome://settings ("AI 혁신", chrome://settings/ai and
// pages such as /ai/skills) are switched off in Naru (cef-host/src/defaults.rs,
// DISABLED_FEATURES). Debug bundle, fresh profiles, CDP only (no focus change, no input):
//   naru   the settings page says showAiPage=false, has no /ai menu entry, and
//          chrome://settings/ai and /ai/skills do not open an AI page
//   raw    control run with --naru-debug-raw-chromium: plain Chromium shows the section, so the
//          check above can see it when it is there
// Pictures go to cef-host/preview-evidence/. Words of other Chromium leftovers (Google account,
// sync, Google services) found on the settings start page are listed in the report.
//
//   node tests/cef-chromium-leftovers-live.cjs [--keep]
const fs = require('node:fs');
const path = require('node:path');
const { spawn } = require('node:child_process');
const H = require('./helpers/cef-cdp.cjs');
const A = require('./cef-page-actions-live.cjs');

const { CheckFailure, check, until, delay } = H;

// Visible text of the page including every open shadow root (the settings page is made of them).
const DEEP_TEXT = `(() => {
  const out = [];
  const walk = root => {
    for (const node of root.querySelectorAll('*')) {
      if (node.shadowRoot) walk(node.shadowRoot);
    }
  };
  const texts = root => {
    const walker = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT | NodeFilter.SHOW_TEXT);
    for (let node = walker.currentNode; node; node = walker.nextNode()) {
      if (node.nodeType === Node.TEXT_NODE) {
        const parent = node.parentElement;
        const text = node.textContent.trim();
        if (text && parent && parent.getClientRects().length > 0 && getComputedStyle(parent).visibility !== 'hidden') out.push(text);
      } else if (node.shadowRoot) {
        texts(node.shadowRoot);
      }
    }
  };
  walk(document);
  texts(document.body);
  return out.join('\\n');
})()`;

// Links of the settings menu (left column), across shadow roots.
const MENU_LINKS = `(() => {
  const found = [];
  const walk = root => {
    for (const node of root.querySelectorAll('*')) {
      if (node.tagName === 'A' && node.getAttribute('href') && node.getClientRects().length > 0) found.push(node.getAttribute('href'));
      if (node.shadowRoot) walk(node.shadowRoot);
    }
  };
  walk(document);
  return found;
})()`;

// The page's own loadTimeData module (already filled by strings.m.js).
const FLAGS = `(async () => {
  const { loadTimeData } = await import('chrome://resources/js/load_time_data.js');
  const flag = name => loadTimeData.valueExists(name) ? loadTimeData.getBoolean(name) : null;
  return { showAiPage: flag('showAiPage'), showSkillsSettingPage: flag('showSkillsSettingPage'),
    showGlicSettings: flag('showGlicSettings'), showComposeControl: flag('showComposeControl'),
    showHistorySearchControl: flag('showHistorySearchControl') };
})()`;

function startApp(project, profile, port, extra) {
  const app = fs.realpathSync(path.join(project, 'target', 'cef', 'bundle', 'naru-cef', 'naru-cef.exe'));
  const temp = path.join(project, '.tools', 'temp');
  const env = { ...process.env, TEMP: temp, TMP: temp, NARU_AGENT_RT: '1' };
  for (const name of ['NARU_TEST_CHAT_FIXTURE', 'NARU_TEST_AGENT_FIXTURE', 'NARU_TEST_RT_FIXTURE']) delete env[name];
  const child = H.spawnApp(app, ['--profile=' + profile, '--naru-debug-port=' + port, '--url=chrome://newtab/', ...extra],
    { cwd: path.dirname(app), stdio: 'ignore', env });
  const record = { child, port, exited: false };
  child.on('exit', code => { record.exited = true; record.exitCode = code; });
  return record;
}

async function stopApp(record) {
  if (!record.exited) await H.browserClose(record.port).catch(() => {});
  try { await until('Browser exit', () => record.exited, 50_000); } catch { record.child.kill(); return false; }
  return record.exitCode === 0;
}

async function settingsRun(project, profile, extra, shotPrefix) {
  const port = await A.reservePort();
  const record = startApp(project, profile, port, extra);
  const evidence = path.join(project, 'cef-host', 'preview-evidence');
  fs.mkdirSync(evidence, { recursive: true });
  let page;
  const result = {};
  try {
    await until('Debug endpoint', () => !record.exited && fetch('http://127.0.0.1:' + port + '/json/version',
      { signal: AbortSignal.timeout(1000) }).then(r => r.ok), 30_000);
    await H.openTab(port, 'chrome://settings/');
    page = (await H.attach(port, t => t.url.startsWith('chrome://settings'), 'Settings page')).cdp;
    await page.send('Page.enable');
    const settle = async () => {
      await until('Settings loaded', async () => (await page.evaluate('document.readyState')) === 'complete'
        && (await page.evaluate(MENU_LINKS)).length > 3, 20_000);
      await delay(1500);
    };
    const shot = async name => fs.writeFileSync(path.join(evidence, shotPrefix + '-' + name + '.png'), await H.screenshot(page));
    await settle();
    result.flags = await page.evaluate(FLAGS);
    result.menu = await page.evaluate(MENU_LINKS);
    result.text = await page.evaluate(DEEP_TEXT);
    await shot('settings');
    for (const [name, url] of [['ai', 'chrome://settings/ai'], ['skills', 'chrome://settings/ai/skills']]) {
      await page.send('Page.navigate', { url });
      await delay(500);
      await settle();
      result[name] = { path: await page.evaluate('location.pathname'), text: await page.evaluate(DEEP_TEXT) };
      await shot(name);
    }
    return result;
  } finally {
    page?.close();
    const clean = await stopApp(record);
    if (!clean) throw new CheckFailure('The app did not exit normally');
  }
}

const LEFTOVER_WORDS = ['Google', 'Gemini', '동기화', '로그인', '스킬', 'AI'];

function leftoversOf(text) {
  const lines = [...new Set(text.split('\n').map(line => line.trim()).filter(Boolean))];
  return lines.filter(line => LEFTOVER_WORDS.some(word => line.includes(word))).slice(0, 40);
}

async function removeProfile(root, profile) {
  const real = fs.realpathSync(profile);
  if (path.dirname(real).toLowerCase() !== fs.realpathSync(root).toLowerCase() || !/^polish-leftovers-[A-Za-z0-9]+$/.test(path.basename(real))
      || fs.lstatSync(profile).isSymbolicLink()) return false;
  for (let attempt = 0; attempt < 5; attempt++) {
    try { fs.rmSync(real, { recursive: true, force: true }); return !fs.existsSync(real); } catch { await delay(500); }
  }
  return false;
}

async function run(project, keep) {
  const report = { status: 'failed', started: new Date().toISOString(), checks: {} };
  const root = path.join(project, '.tools', 'smoke');
  fs.mkdirSync(root, { recursive: true });
  const profiles = [];
  let stage = 'naru';
  try {
    const naruProfile = fs.mkdtempSync(path.join(root, 'polish-leftovers-'));
    profiles.push(naruProfile);
    const naru = await settingsRun(project, naruProfile, [], 'leftovers-naru');
    report.naru = { flags: naru.flags, menu: naru.menu, aiPath: naru.ai.path, skillsPath: naru.skills.path, leftovers: leftoversOf(naru.text) };
    check(naru.flags.showAiPage === false, 'showAiPage: ' + JSON.stringify(naru.flags));
    check(naru.flags.showSkillsSettingPage === false, 'showSkillsSettingPage: ' + JSON.stringify(naru.flags));
    check(!naru.menu.some(href => href === '/ai' || href.startsWith('/ai/')), 'AI entry in the menu: ' + naru.menu.join(' '));
    check(!naru.ai.path.startsWith('/ai'), 'chrome://settings/ai stayed on ' + naru.ai.path);
    check(!naru.skills.path.startsWith('/ai'), 'chrome://settings/ai/skills stayed on ' + naru.skills.path);
    check(!/Gemini/.test(naru.text + naru.ai.text + naru.skills.text), 'Gemini named on a settings page');
    report.checks.aiSectionGone = true;

    stage = 'raw';
    const rawProfile = fs.mkdtempSync(path.join(root, 'polish-leftovers-'));
    profiles.push(rawProfile);
    const raw = await settingsRun(project, rawProfile, ['--naru-debug-raw-chromium'], 'leftovers-raw-chromium');
    report.raw = { flags: raw.flags, menu: raw.menu, aiPath: raw.ai.path, skillsPath: raw.skills.path };
    check(raw.flags.showAiPage === true && raw.menu.some(href => href === '/ai'), 'Control run without Naru defaults shows no AI section: '
      + JSON.stringify(raw.flags));
    check(raw.skills.path === '/ai/skills', 'Control run: /ai/skills did not open (' + raw.skills.path + ')');
    report.checks.controlShowsSection = true;
    report.status = 'passed';
  } catch (error) {
    report.failure = { stage, message: error instanceof CheckFailure ? error.message : 'Stage failed: ' + (error && error.stack || error) };
  } finally {
    if (report.status === 'passed' && !keep) {
      report.profilesRemoved = [];
      for (const profile of profiles) report.profilesRemoved.push(await removeProfile(root, profile));
    } else {
      report.profilesKept = profiles;
    }
  }
  return report;
}

(async () => {
  const project = fs.realpathSync(path.resolve(__dirname, '..'));
  const dir = path.join(project, 'cef-host', 'preview-evidence');
  fs.mkdirSync(dir, { recursive: true });
  const report = await run(project, process.argv.includes('--keep'));
  const file = path.join(dir, 'leftovers-' + new Date().toISOString().replace(/[:.]/g, '-') + '.json');
  fs.writeFileSync(file, JSON.stringify(report, null, 2) + '\n');
  console.log(report.status.toUpperCase() + ' chromium leftovers' + (report.failure ? ' [' + report.failure.stage + '] '
    + report.failure.message : '') + ' -> ' + path.relative(project, file));
  if (report.status !== 'passed') process.exitCode = 1;
})().catch(error => { console.error(error); process.exitCode = 1; });
