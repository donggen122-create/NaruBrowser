'use strict';

const fs = require('node:fs');
const path = require('node:path');
const { createHash } = require('node:crypto');
const { check, until } = require('./cef-cdp.cjs');

const stamp = 1600000000000000n;
const base = 'https://installed-history.example.test/';
const profiles = [
  ['Chrome', 'local', 'Google/Chrome/User Data/Profile 2/History'],
  ['Chrome Beta', 'local', 'Google/Chrome Beta/User Data/Profile 2/History'],
  ['Edge', 'local', 'Microsoft/Edge/User Data/Default/History'],
  ['Firefox', 'roaming', 'Mozilla/Firefox/Profiles/abcd.default-release/places.sqlite'],
];

function roots(env) {
  return {local: env.NARU_HISTORY_TEST_LOCAL_APP_DATA, roaming: env.NARU_HISTORY_TEST_ROAMING_APP_DATA};
}

function snapshot(env) {
  return profiles.map(([,root,relative]) => {
    const file = path.join(roots(env)[root], relative);
    return {
      entries: fs.readdirSync(path.dirname(file)).sort(),
      modified: fs.statSync(file).mtimeMs,
      digests: [file, file + '-wal'].filter(name => fs.existsSync(name)).map(name =>
        createHash('sha256').update(fs.readFileSync(name)).digest('hex')),
    };
  });
}

function setup(env, profile) {
  const { DatabaseSync } = require('node:sqlite');
  env.NARU_HISTORY_TEST_LOCAL_APP_DATA = path.join(profile,'history-roots','local');
  env.NARU_HISTORY_TEST_ROAMING_APP_DATA = path.join(profile,'history-roots','roaming');
  for (const [brand,root,relative] of profiles) {
    const file = path.join(roots(env)[root], relative);
    fs.mkdirSync(path.dirname(file), {recursive:true});
    // Firefox is a closed copy with committed visits still in its WAL.
    const seed = brand === 'Firefox' ? path.join(profile, 'firefox-history-seed.sqlite') : file;
    const db = new DatabaseSync(seed);
    try {
      const firefox = brand === 'Firefox';
      if (firefox || brand === 'Edge') db.exec('PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;');
      const places = firefox ? 'moz_places' : 'urls';
      const visits = firefox ? 'moz_historyvisits' : 'visits';
      const fk = firefox ? 'place_id' : 'url';
      const time = firefox ? 'visit_date' : 'visit_time';
      db.exec(`CREATE TABLE ${places}(id INTEGER PRIMARY KEY, url TEXT, title TEXT);
          CREATE TABLE ${visits}(id INTEGER PRIMARY KEY, ${fk} INTEGER, ${time} INTEGER);
          CREATE INDEX visit_date_index ON ${visits}(${time});`);
      const page = db.prepare(`INSERT INTO ${places} VALUES (?,?,?)`);
      const visit = db.prepare(`INSERT INTO ${visits} VALUES (?,?,?)`);
      [base + encodeURIComponent(brand) + '/one', base + encodeURIComponent(brand) + '/two', 'about:blank', 'https://user:pass@example.test/', base + encodeURIComponent(brand) + '/unvisited'].forEach((url, i) => {
        page.run(i+1, url, brand + ' 자료 ' + (i+1));
        if (i < 4) visit.run(i+1,i+1,stamp + BigInt(i)*1000000n + (firefox ? 0n : 11644473600000000n));
      });
      if (firefox) {
        fs.copyFileSync(seed, file);
        fs.copyFileSync(seed + '-wal', file + '-wal');
      }
    } finally { db.close(); }
  }
  return snapshot(env);
}

async function run(page, env, initial) {
  const unrelated = await page('bookmark-transfer');
  await until('Bookmark surface bridge ready', () => unrelated.evaluate("typeof window.naruApi === 'function'"));
  const denied = await unrelated.evaluate("window.naruApi('POST','/v1/history-sources',{op:'list'}).then(r=>r.status)");
  check(denied === 403, 'Bookmark surface accessed native history sources');
  const editor = await page('history-visits');
  await until('Source discovery available', () => editor.evaluate("!!document.querySelector('#ht-source-scan:enabled')"));
  const saved = () => editor.evaluate("chrome.history.search({text:'installed-history.example.test',startTime:0,maxResults:20}).then(rows=>rows.map(row=>row.url))");
  for (const [index, [brand]] of profiles.entries()) {
    await editor.click('#ht-source-scan');
    await until('All synthetic profiles listed', () => editor.evaluate(`[...document.querySelector('#ht-source').options].filter(o=>o.value).length===${profiles.length}`));
    await editor.evaluate(`(() => {const el=document.querySelector('#ht-source'); el.value=[...el.options].find(o=>o.textContent.split(' · ')[0]===${JSON.stringify(brand)}).value; el.dispatchEvent(new Event('change',{bubbles:true}));})()`);
    await editor.click('#ht-source-preview');
    const rows = await until('Only visited web addresses from selected profile', () => editor.evaluate(`(() => {const rows=[...document.querySelectorAll('#ht-list li')].map(el=>el.textContent); return rows.length===2 && rows.every(row=>row.includes(${JSON.stringify(base+encodeURIComponent(brand)+'/')})) ? rows : null})()`));
    check(rows[0].includes(brand+' 자료 2') && rows[0].includes('2020-09-13'), 'Title or visit time lost in preview');
    check((await saved()).length === 0, 'Preview imported an address');
    if (index < profiles.length-1) {
      await editor.click('#ht-clear');
    } else {
      await editor.click('#ht-list input');
      await editor.click('#ht-import');
      check((await saved()).length === 0, 'Opening confirmation imported an address');
      await editor.click('#ht-confirm-yes');
    }
  }
  await until('Only the selected address imported',async()=>JSON.stringify(await saved())===JSON.stringify([base+'Firefox/two']));
  check(JSON.stringify(snapshot(env))===JSON.stringify(initial),'Source database or sidecars changed');
  return {profileCount:profiles.length,previewed:profiles.map(([name])=>name),committedFirefoxWalRecovered:true,closedEdgeWalRead:true,unvisitedAndPrivateUrlsExcluded:true,sourceUnchanged:true,wrongSurfaceStatus:denied,addedAfterConfirmation:1};
}

module.exports = { setup, run };
