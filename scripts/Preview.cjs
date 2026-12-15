'use strict';
// Static UI only: no native IPC, WebView, network server, or mock bridge.
const fs = require('node:fs');
const path = require('node:path');
const project = path.resolve(__dirname, '..');
const read = file => fs.readFileSync(path.join(project, 'ui', file), 'utf8');
let html = read('shell.html');
for (const [marker, file] of [
  ['/* NARU_STYLE */', 'shell.css'],
  ['/* NARU_SCRIPT */', 'shell.js'],
  ['/* NARU_FEATURE_STYLE */', 'features.css'],
  ['/* NARU_FEATURE_SCRIPT */', 'features.js']
]) {
  if (html.split(marker).length !== 2) throw new Error(`Expected exactly one ${marker} in shell.html`);
  html = html.replace(marker, () => read(file));
}
html = '<!-- STATIC PREVIEW ONLY: native IPC and real web navigation are unavailable. -->\n' + html;
html = html.replace('<title>', '<title>정적 미리보기 · ');
const output = path.join(project, 'artifacts', 'preview.html');
fs.mkdirSync(path.dirname(output), { recursive: true });
fs.writeFileSync(output, html, 'utf8');
console.log(`정적 UI 미리보기 생성: ${output}`);
console.log('IPC 연결과 실제 웹 탐색이 없는 화면 미리보기입니다. 서버나 브라우저를 실행하지 않았습니다.');
