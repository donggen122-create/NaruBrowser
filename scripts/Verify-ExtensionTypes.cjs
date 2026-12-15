#!/usr/bin/env node
'use strict';

const fs = require('node:fs');
const path = require('node:path');
const { execFileSync } = require('node:child_process');

const REPO_ROOT = path.resolve(__dirname, '..');
const EXT_DIR = path.join(REPO_ROOT, 'cef-host', 'extension');
const TSCONFIG_PATH = path.join(EXT_DIR, 'tsconfig.json');
const DTS_PATH = path.join(EXT_DIR, 'types', 'naru-api.d.ts');
const NARU_API_JS_PATH = path.join(EXT_DIR, 'naru-api.js');

function fail(msg) {
  console.error(`EXTENSION_TYPE_GATE_ERROR: ${msg}`);
  process.exit(1);
}

function collectFiles(dir, out = []) {
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      collectFiles(full, out);
    } else if (entry.isFile()) {
      out.push(full);
    }
  }
  return out.sort();
}

function globToRegExp(pattern) {
  const norm = pattern.replace(/\\/g, '/').replace(/^\.\//, '');
  let re = '^';
  for (let i = 0; i < norm.length; i += 1) {
    const ch = norm[i];
    if (ch === '*') {
      if (norm[i + 1] === '*') {
        if (norm[i + 2] === '/') {
          re += '(?:.*/)?';
          i += 2;
        } else {
          re += '.*';
          i += 1;
        }
      } else {
        re += '[^/]*';
      }
    } else if (ch === '?') {
      re += '[^/]';
    } else if ('\\^$.|+()[]{}'.includes(ch)) {
      re += '\\' + ch;
    } else {
      re += ch;
    }
  }
  re += '$';
  return new RegExp(re);
}

function checkDelimiterBalance(source, fileLabel) {
  const stack = [];
  const pairs = { '{': '}', '(': ')', '[': ']' };
  const closing = { '}': '{', ')': '(', ']': '[' };
  let line = 1;
  let inLineComment = false;
  let inBlockComment = false;
  let stringQuote = null;
  let escaped = false;

  for (let i = 0; i < source.length; i += 1) {
    const ch = source[i];
    const next = source[i + 1];
    if (ch === '\n') {
      line += 1;
      inLineComment = false;
      escaped = false;
      continue;
    }
    if (inLineComment) continue;
    if (inBlockComment) {
      if (ch === '*' && next === '/') {
        inBlockComment = false;
        i += 1;
      }
      continue;
    }
    if (stringQuote) {
      if (escaped) {
        escaped = false;
      } else if (ch === '\\') {
        escaped = true;
      } else if (ch === stringQuote) {
        stringQuote = null;
      }
      continue;
    }
    if (ch === '/' && next === '/') {
      inLineComment = true;
      i += 1;
      continue;
    }
    if (ch === '/' && next === '*') {
      inBlockComment = true;
      i += 1;
      continue;
    }
    if (ch === '"' || ch === "'" || ch === '`') {
      stringQuote = ch;
      continue;
    }
    if (pairs[ch]) {
      stack.push({ ch, line });
    } else if (closing[ch]) {
      const top = stack.pop();
      if (!top || top.ch !== closing[ch]) {
        fail(`${fileLabel}:${line} unmatched '${ch}'`);
      }
    }
  }
  if (inBlockComment) fail(`${fileLabel}: unterminated block comment`);
  if (stringQuote) fail(`${fileLabel}: unterminated string literal`);
  if (stack.length > 0) {
    const unclosed = stack[stack.length - 1];
    fail(`${fileLabel}:${unclosed.line} unclosed '${unclosed.ch}'`);
  }
}

function checkJsDocBraces(source, fileLabel) {
  const jsdocRe = /\/\*\*([\s\S]*?)\*\//g;
  let match;
  while ((match = jsdocRe.exec(source)) !== null) {
    const block = match[1];
    const startLine = source.slice(0, match.index).split(/\r?\n/).length;
    let depth = 0;
    let quote = null;
    let escaped = false;
    for (let i = 0; i < block.length; i += 1) {
      const ch = block[i];
      if (quote) {
        if (escaped) {
          escaped = false;
        } else if (ch === '\\') {
          escaped = true;
        } else if (ch === quote) {
          quote = null;
        }
        continue;
      }
      if (ch === '"' || ch === "'" || ch === '`') {
        quote = ch;
        continue;
      }
      if (ch === '{') {
        depth += 1;
      } else if (ch === '}') {
        depth -= 1;
        if (depth < 0) {
          fail(`${fileLabel}:${startLine} JSDoc comment has unmatched '}'`);
        }
      }
    }
    if (depth !== 0) {
      fail(`${fileLabel}:${startLine} JSDoc comment has unclosed '{' (depth=${depth})`);
    }
  }
}

function extractHostApiBlock(dtsContent) {
  const startMatch = /export\s+interface\s+HostApi\s*\{/.exec(dtsContent);
  if (!startMatch) {
    fail('export interface HostApi not found in naru-api.d.ts');
  }
  let idx = startMatch.index + startMatch[0].length;
  let depth = 1;
  while (idx < dtsContent.length && depth > 0) {
    const ch = dtsContent[idx];
    if (ch === '{') depth += 1;
    else if (ch === '}') depth -= 1;
    idx += 1;
  }
  if (depth !== 0) {
    fail('unterminated HostApi interface block in naru-api.d.ts');
  }
  return dtsContent.slice(startMatch.index, idx);
}

function findTscBinary() {
  const envBin = process.env.NARU_TSC_BIN;
  if (envBin && envBin.trim()) {
    const trimmed = envBin.trim();
    if (!fs.existsSync(trimmed)) {
      fail(`NARU_TSC_BIN points to non-existent file: ${trimmed}`);
    }
    return { cmd: trimmed, args: [] };
  }

  const locator = process.platform === 'win32' ? 'where.exe' : 'which';
  try {
    const out = execFileSync(locator, ['tsc'], { stdio: 'pipe' }).toString().trim();
    if (out) {
      const first = out.split(/\r?\n/)[0].trim();
      if (first && fs.existsSync(first)) {
        return { cmd: first, args: [] };
      }
    }
  } catch {
    // tsc not installed in PATH
  }
  return null;
}

function main() {
  if (!fs.existsSync(TSCONFIG_PATH)) {
    fail(`missing ${TSCONFIG_PATH}`);
  }
  let tsconfig;
  try {
    tsconfig = JSON.parse(fs.readFileSync(TSCONFIG_PATH, 'utf8'));
  } catch (err) {
    fail(`invalid JSON in tsconfig.json: ${err instanceof Error ? err.message : String(err)}`);
  }

  const opts = tsconfig.compilerOptions || {};
  for (const flag of ['allowJs', 'checkJs', 'noEmit', 'strictNullChecks']) {
    if (opts[flag] !== true) {
      fail(`tsconfig.json compilerOptions.${flag} must be true (got ${String(opts[flag])})`);
    }
  }
  if (!Array.isArray(tsconfig.include) || tsconfig.include.length === 0) {
    fail('tsconfig.json include must be a non-empty array');
  }

  const allExtFiles = collectFiles(EXT_DIR);
  const relExtFiles = allExtFiles.map((f) => path.relative(EXT_DIR, f).replace(/\\/g, '/'));
  const includedJsFiles = new Set();

  for (const pattern of tsconfig.include) {
    if (typeof pattern !== 'string' || !pattern.trim()) {
      fail(`invalid include entry in tsconfig.json: ${String(pattern)}`);
    }
    const re = globToRegExp(pattern);
    const matches = relExtFiles.filter((rel) => re.test(rel));
    if (matches.length === 0) {
      fail(`tsconfig.json include pattern "${pattern}" matched 0 files under cef-host/extension/`);
    }
    for (const rel of matches) {
      if (rel.endsWith('.js')) {
        includedJsFiles.add(path.join(EXT_DIR, rel));
      }
    }
  }

  const allJsFiles = allExtFiles.filter((f) => f.endsWith('.js'));
  if (allJsFiles.length === 0) {
    fail('expected at least one .js file under cef-host/extension/');
  }
  for (const jsFile of allJsFiles) {
    try {
      execFileSync(process.execPath, ['--check', jsFile], { stdio: 'pipe' });
    } catch (err) {
      const rel = path.relative(REPO_ROOT, jsFile);
      fail(`node --check failed for ${rel}: ${err instanceof Error ? err.message : String(err)}`);
    }
  }

  for (const jsFile of [...includedJsFiles].sort()) {
    const src = fs.readFileSync(jsFile, 'utf8');
    checkJsDocBraces(src, path.relative(REPO_ROOT, jsFile));
  }

  if (!fs.existsSync(DTS_PATH)) {
    fail(`missing ${DTS_PATH}`);
  }
  const dtsContent = fs.readFileSync(DTS_PATH, 'utf8');
  checkDelimiterBalance(dtsContent, path.relative(REPO_ROOT, DTS_PATH));

  const requiredInterfaces = [
    'CustomModelPricing',
    'UsageAnalyticsSummary',
    'RelayWebAuthnCreateReply',
    'RelayWebAuthnGetReply',
    'ResearchCompareCitationJump',
    'WorkspaceSessionsReply',
    'ChannelsReply',
    'RoutedInboundNotice',
    'ReaderModeReply',
    'ResearchCompareRequest',
    'ResearchComparePreviewReply',
    'ResearchCompareReply',
    'FillFocusedFieldReply',
    'VaultSyncStatusReply',
    'SelectionPromptItem',
    'SelectionPromptReply',
    'AudibleSyncRequest',
    'LoginSaveHint',
    'DekTransferReply',
    'WorkspaceSyncReply',
    'PasskeyTabContextReply',
  ];
  for (const iface of requiredInterfaces) {
    if (!new RegExp(`export\\s+interface\\s+${iface}\\b`).test(dtsContent)) {
      fail(`missing export interface ${iface} in cef-host/extension/types/naru-api.d.ts`);
    }
  }

  if (!/interface\s+FrameWindowSnapshot\b[\s\S]*?\bmru_tab_ids\?:\s*number\[\]/.test(dtsContent)) {
    fail('FrameWindowSnapshot in naru-api.d.ts must declare mru_tab_ids?: number[]');
  }
  if (!/interface\s+FrameDownloadToast\b[\s\S]*?\burl\?:\s*string\s*\|\s*null/.test(dtsContent)) {
    fail('FrameDownloadToast in naru-api.d.ts must declare url?: string | null');
  }

  if (!fs.existsSync(NARU_API_JS_PATH)) {
    fail(`missing ${NARU_API_JS_PATH}`);
  }
  const naruApiJs = fs.readFileSync(NARU_API_JS_PATH, 'utf8');
  const hostApiBlock = extractHostApiBlock(dtsContent);
  const publicMethods = [...naruApiJs.matchAll(/^\s*naruApi\.([a-zA-Z0-9_]+)\s*=/gm)].map((m) => m[1]);
  if (publicMethods.length === 0) {
    fail('no public methods discovered on naruApi in cef-host/extension/naru-api.js');
  }
  for (const methodName of new Set(publicMethods)) {
    const memberRe = new RegExp(`\\b${methodName}\\s*(?:\\(|:)`);
    if (!memberRe.test(hostApiBlock)) {
      fail(`naruApi.${methodName} from naru-api.js is not typed on HostApi in naru-api.d.ts`);
    }
  }

  const tsc = findTscBinary();
  if (tsc) {
    try {
      execFileSync(tsc.cmd, [...tsc.args, '-p', TSCONFIG_PATH, '--noEmit'], { stdio: 'inherit' });
    } catch (err) {
      fail(`tsc --noEmit failed: ${err instanceof Error ? err.message : String(err)}`);
    }
    console.log(
      `EXTENSION_TYPE_GATE=TSC_PASS (js=${allJsFiles.length}, included_js=${includedJsFiles.size}, methods=${new Set(publicMethods).size})`
    );
  } else {
    console.log(
      `EXTENSION_TYPE_GATE=CONTRACT_PASS (tsc=not_installed, js=${allJsFiles.length}, included_js=${includedJsFiles.size}, methods=${new Set(publicMethods).size})`
    );
  }
}

main();
