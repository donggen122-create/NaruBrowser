'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const D = require('./fake-dom.cjs');
const { createTerminalPage } = require('../../cef-host/extension/terminal.js');

function mount(reply) {
  const doc = D.makeDoc();
  const api = D.fakeApi(reply);
  let active = false;
  createTerminalPage(doc, api, () => active);
  return {
    api,
    project: D.one(doc.app, 'terminal-project'),
    open: D.one(doc.app, 'terminal-open'),
    status: D.one(doc.app, 'terminal-status'),
    activate: () => { active = true; },
    projects: (items, projectId) => api.push({ workspace: { ready: true, projects: items, project_id: projectId } }),
  };
}

test('only a trusted activation sends the selected project ID as a terminal request', async () => {
  const page = mount();
  page.projects([{ id: 'p1', name: '첫 프로젝트' }, { id: 'p2', name: '<b>둘째</b>' }], 'p2');
  assert.equal(page.project.value, 'p2');
  assert.equal(page.project.children[1].textContent, '<b>둘째</b>');
  await page.open.fire('click', { isTrusted: true });
  page.activate();
  await page.open.click();
  assert.deepEqual(page.api.commands, []);
  await page.open.fire('click', { isTrusted: true });
  assert.deepEqual(page.api.commands, [{ type: 'terminal_open', project_id: 'p2' }]);
  assert.match(page.status.textContent, /PowerShell 창을 열었습니다/);
});

test('connection and project availability gate the action, and launch failures are shown inline', async () => {
  const page = mount(() => ({ ok: false, error: '프로젝트 작업 폴더를 열 수 없습니다.' }));
  assert.equal(page.open.disabled, true);
  page.projects([]);
  assert.equal(page.open.disabled, true);
  assert.match(page.status.textContent, /프로젝트를 만든 뒤/);
  page.projects([{ id: 'p1', name: '자료' }]);
  page.activate();
  await page.open.fire('click', { isTrusted: true });
  assert.match(page.status.textContent, /작업 폴더를 열 수 없습니다/);
  page.api.onConn(false);
  await page.open.fire('click', { isTrusted: true });
  assert.equal(page.open.disabled, true);
  assert.equal(page.api.commands.length, 1);
});
