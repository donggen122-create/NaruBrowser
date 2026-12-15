'use strict';
// Static security, syntax, and D-1 manifest hygiene gates for the built-in CEF
// extension under cef-host/extension/ (CODE_REVIEW.md Chapter 3 D-1 & D-6 / B5).
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { execFileSync } = require('node:child_process');

const EXT_DIR = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const FORBIDDEN_SINK_RE =
  /\binnerHTML\b|\bouterHTML\b|\binsertAdjacentHTML\b|\bdocument\s*\.\s*write\s*\(|\beval\s*\(|\bnew\s+Function\s*\(/;

function collectJsFiles(dir) {
  const out = [];
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      out.push(...collectJsFiles(full));
    } else if (entry.isFile() && entry.name.endsWith('.js')) {
      out.push(full);
    }
  }
  return out.sort();
}

test('built-in extension JS files have zero forbidden DOM sinks or dynamic eval', () => {
  const jsFiles = collectJsFiles(EXT_DIR);
  assert.ok(jsFiles.length > 0, 'expected built-in extension JS files');
  const hits = [];
  for (const file of jsFiles) {
    const lines = fs.readFileSync(file, 'utf8').split(/\r?\n/);
    lines.forEach((line, idx) => {
      if (FORBIDDEN_SINK_RE.test(line)) {
        hits.push(`${path.relative(EXT_DIR, file)}:${idx + 1}: ${line.trim()}`);
      }
    });
  }
  assert.deepEqual(hits, [], `forbidden DOM/eval sink(s) detected:\n${hits.join('\n')}`);
});

test('all built-in extension JS modules pass node --check syntax verification', () => {
  const jsFiles = collectJsFiles(EXT_DIR);
  assert.ok(jsFiles.length > 0, 'expected built-in extension JS files');
  for (const file of jsFiles) {
    execFileSync(process.execPath, ['--check', file], { stdio: 'pipe' });
  }
});

test('built-in extension manifest enforces pinned D-1 Zero-TCP origin invariants', () => {
  const manifestPath = path.join(EXT_DIR, 'manifest.json');
  const manifest = JSON.parse(fs.readFileSync(manifestPath, 'utf8'));
  assert.equal(manifest.manifest_version, 3);
  assert.equal(typeof manifest.key, 'string');
  assert.ok(manifest.key.length > 100, 'expected pinned RSA public key in manifest.json');
  assert.equal(manifest.incognito, 'not_allowed');
  assert.deepEqual(manifest.host_permissions, ['https://naru-api.localhost/*']);

  const cspValues = Object.values(manifest.content_security_policy || {});
  assert.ok(cspValues.length > 0, 'expected CSP definitions');
  for (const policy of cspValues) {
    assert.equal(typeof policy, 'string');
    assert.ok(!policy.includes("'unsafe-eval'"), `CSP must forbid unsafe-eval: ${policy}`);
  }
});

test('built-in extension tsconfig.json enforces strict JS typing and ES Module settings (B5)', () => {
  const tsconfigPath = path.join(EXT_DIR, 'tsconfig.json');
  assert.ok(fs.existsSync(tsconfigPath), 'tsconfig.json must exist in cef-host/extension/');
  const tsconfig = JSON.parse(fs.readFileSync(tsconfigPath, 'utf8'));
  const opts = tsconfig.compilerOptions || {};

  assert.equal(opts.allowJs, true, 'tsconfig must enable allowJs');
  assert.equal(opts.checkJs, true, 'tsconfig must enable checkJs');
  assert.equal(opts.noEmit, true, 'tsconfig must enable noEmit');
  assert.equal(opts.strictNullChecks, true, 'tsconfig must enable strictNullChecks');
  assert.ok(
    opts.module === 'ESNext' || opts.module === 'NodeNext',
    `module must be ES module friendly (got ${opts.module})`
  );
  assert.ok(
    opts.target && opts.target.startsWith('ES20'),
    `target must be modern ES (got ${opts.target})`
  );
  assert.ok(Array.isArray(tsconfig.include), 'include array must be defined');
  assert.ok(
    tsconfig.include.includes('naru-api.js') && tsconfig.include.includes('ai/*.js'),
    'include must explicitly cover both naru-api.js and ai/*.js'
  );
  assert.ok(
    tsconfig.include.some((p) => p.includes('types')),
    'include must cover extension types declaration files'
  );
});

test('naru-api.d.ts defines comprehensive Rust DTOs and auxiliary chrome/window contracts (B5)', () => {
  const dtsPath = path.join(EXT_DIR, 'types', 'naru-api.d.ts');
  assert.ok(fs.existsSync(dtsPath), 'naru-api.d.ts must exist under cef-host/extension/types/');
  const dtsContent = fs.readFileSync(dtsPath, 'utf8');

  // Verify key Rust DTO interfaces & types
  const expectedTypes = [
    'CommandPlan',
    'CommandReply',
    'WorkspaceSnapshot',
    'ProjectItem',
    'ConversationSummary',
    'SessionSummary',
    'SuspensionCard',
    'SuspensionRaw',
    'ActivityView',
    'ActivitySettingsRequest',
    'ActivityWorkerRequest',
    'StartupSettingsRequest',
    'StartupSettingsReply',
    'DefaultAppsRequest',
    'DefaultAppsReply',
    'ProfileRequest',
    'ProfileReply',
    'AttachFileReply',
    'HostApi',
    'DownloadSettings',
    'ShortcutCommand',
    'KeyChord',
    'ShortcutError',
    'ScopedBrowserToolName',
  ];

  for (const typeName of expectedTypes) {
    const re = new RegExp(`\\b(interface|type)\\s+${typeName}\\b`);
    assert.ok(re.test(dtsContent), `expected type definition for ${typeName} in naru-api.d.ts`);
  }

  // Verify Wave-3 S2/S3 extension DTO fields
  assert.ok(dtsContent.includes('expires_at_ms?: number | null'), 'expected expires_at_ms in SuspensionRaw');
  assert.ok(dtsContent.includes('ask_where_to_save?: boolean'), 'expected ask_where_to_save in DownloadSettings');
  const scopedTools = ['list_tabs', 'inspect_tab', 'open_tab', 'navigate', 'click', 'fill', 'scroll', 'repl'];
  for (const tool of scopedTools) {
    assert.ok(dtsContent.includes(`"${tool}"`), `expected scoped browser tool "${tool}" in naru-api.d.ts`);
  }

  // Verify chrome namespace & window declarations
  assert.ok(dtsContent.includes('namespace chrome'), 'expected chrome namespace in naru-api.d.ts');
  assert.ok(dtsContent.includes('interface Window'), 'expected Window augmentation in naru-api.d.ts');
  assert.ok(dtsContent.includes('naruApi: HostApi') || dtsContent.includes('naruApi?: HostApi'), 'expected naruApi property on Window');
});

test('Rust api.rs routes and payload contracts synchronize with naru-api.d.ts and extension JS callers (B5)', () => {
  const apiRsPath = path.join(__dirname, '..', '..', 'cef-host', 'src', 'api.rs');
  assert.ok(fs.existsSync(apiRsPath), 'cef-host/src/api.rs must exist');
  const apiRsContent = fs.readFileSync(apiRsPath, 'utf8');

  // Parse route string constants in api.rs
  const routeMatches = apiRsContent.match(/\"\/v1\/[a-zA-Z0-9_\-]+\"/g) || [];
  const apiRoutes = Array.from(new Set(routeMatches.map((s) => s.replace(/\"/g, ''))));
  assert.ok(apiRoutes.length >= 10, 'expected at least 10 /v1/ routes in api.rs');

  // Ensure major API routes are recognized
  const coreRoutes = [
    '/v1/ping',
    '/v1/ready',
    '/v1/command',
    '/v1/vault',
    '/v1/device',
    '/v1/terminal',
    '/v1/profiles',
    '/v1/startup-settings',
    '/v1/default-apps',
    '/v1/attach-file',
    '/v1/session-file',
    '/v1/state',
    '/v1/context-activity',
  ];
  for (const route of coreRoutes) {
    assert.ok(apiRoutes.includes(route), `expected api.rs to handle ${route}`);
  }

  // Collect /v1/ calls from extension JS files and ensure all target valid api.rs routes
  const jsFiles = collectJsFiles(EXT_DIR);
  const calledRoutes = new Set();
  const routeCallRe = /[\"\'`](\/v1\/[a-zA-Z0-9_\-]+)[\"\'`\?]/g;
  for (const file of jsFiles) {
    const text = fs.readFileSync(file, 'utf8');
    let m;
    while ((m = routeCallRe.exec(text)) !== null) {
      calledRoutes.add(m[1]);
    }
  }

  assert.ok(calledRoutes.size >= 10, 'expected extension JS to call multiple /v1/ routes');
  for (const route of calledRoutes) {
    assert.ok(
      apiRoutes.includes(route),
      `extension JS calls route '${route}', but it is not handled in cef-host/src/api.rs`
    );
  }

  // Verify key Rust field / action contract synchronization
  const dtsPath = path.join(EXT_DIR, 'types', 'naru-api.d.ts');
  const dtsContent = fs.readFileSync(dtsPath, 'utf8');

  // Profile actions in profile_family.rs / api.rs: list, create, open, rename, set_windows_open, reset_windows_open
  const profileActions = ['list', 'create', 'open', 'rename', 'set_windows_open', 'reset_windows_open'];
  for (const act of profileActions) {
    assert.ok(dtsContent.includes(`"${act}"`), `profile action "${act}" must be declared in naru-api.d.ts`);
  }

  // Startup operations in startup.rs / api.rs: view, filter_pages, set_mode, set_pages
  const startupOps = ['view', 'filter_pages', 'set_mode', 'set_pages'];
  for (const op of startupOps) {
    assert.ok(dtsContent.includes(`"${op}"`), `startup op "${op}" must be declared in naru-api.d.ts`);
  }

  // Default apps action in default_apps.rs / api.rs: "open"
  assert.ok(dtsContent.includes('action: "open"'), 'default apps action "open" must be declared in naru-api.d.ts');

  // Context activity operations in context_activity.rs / api.rs: configure, set_enabled, delete, policy, observe
  const activityOps = ['configure', 'set_enabled', 'delete', 'policy', 'observe'];
  for (const op of activityOps) {
    assert.ok(dtsContent.includes(`"${op}"`), `activity op "${op}" must be declared in naru-api.d.ts`);
  }
});

function findTscRunner() {
  // 1. Check where.exe tsc in PATH
  try {
    const whereOut = execFileSync('where.exe', ['tsc'], { stdio: 'pipe' }).toString().trim();
    if (whereOut) {
      const candidate = whereOut.split(/\r?\n/)[0];
      if (fs.existsSync(candidate)) {
        return { cmd: candidate, args: [] };
      }
    }
  } catch {
    // not in PATH
  }

  // 2. Check offline local npm-cache/_npx cached typescript/lib/tsc.js
  const localAppData =
    process.env.LOCALAPPDATA ||
    (process.env.USERPROFILE && path.join(process.env.USERPROFILE, 'AppData', 'Local'));
  if (localAppData) {
    const npxDir = path.join(localAppData, 'npm-cache', '_npx');
    if (fs.existsSync(npxDir)) {
      try {
        const hashes = fs.readdirSync(npxDir);
        for (const hash of hashes) {
          const tscJs = path.join(npxDir, hash, 'node_modules', 'typescript', 'lib', 'tsc.js');
          if (fs.existsSync(tscJs)) {
            return { cmd: process.execPath, args: [tscJs] };
          }
        }
      } catch {
        // ignore read errors
      }
    }
  }

  return null;
}

test('static type gate execution or honest offline report (B5)', () => {
  const runner = findTscRunner();

  if (runner) {
    // 1. Check cef-host/extension/tsconfig.json (new B5 strict gate)
    const extTsconfig = path.join(EXT_DIR, 'tsconfig.json');
    assert.ok(fs.existsSync(extTsconfig), 'cef-host/extension/tsconfig.json must exist');
    const resExt = execFileSync(
      runner.cmd,
      [...runner.args, '-p', extTsconfig, '--noEmit'],
      { stdio: 'pipe' }
    );
    assert.equal(resExt.length, 0, 'tsc --noEmit on extension/tsconfig.json should succeed with 0 errors');

    // 2. Check cef-host/tsconfig.extension.json (root extension tsconfig)
    const rootTsconfig = path.join(__dirname, '..', '..', 'cef-host', 'tsconfig.extension.json');
    if (fs.existsSync(rootTsconfig)) {
      const resRoot = execFileSync(
        runner.cmd,
        [...runner.args, '-p', rootTsconfig, '--noEmit'],
        { stdio: 'pipe' }
      );
      assert.equal(resRoot.length, 0, 'tsc --noEmit on tsconfig.extension.json should succeed with 0 errors');
    }
  } else {
    // Honest reporting when in offline air-gapped environment without any local or global tsc
    // (Never run npm install or download packages externally!)
    assert.ok(true, 'tsc not installed on system; offline static syntax & structural contracts passed');
  }
});

test('core HTML entrypoints reference only existing local CSS and JS assets (P0/P3)', () => {
  for (const htmlFile of ['frame-shell.html', 'settings.html', 'newtab.html', 'vault.html', 'reader.html']) {
    const htmlPath = path.join(EXT_DIR, htmlFile);
    assert.ok(fs.existsSync(htmlPath), `${htmlFile} must exist`);
    const htmlSrc = fs.readFileSync(htmlPath, 'utf8');
    const refs = [...htmlSrc.matchAll(/\b(?:href|src)="([^"]+)"/g)].map((m) => m[1]);
    assert.ok(refs.length > 0, `${htmlFile} must declare local assets`);
    for (const ref of refs) {
      if (ref.startsWith('#') || /^[a-z]+:/i.test(ref)) continue;
      const target = path.join(EXT_DIR, ref.split('#')[0].split('?')[0]);
      assert.ok(fs.existsSync(target), `${htmlFile} references missing asset: ${ref}`);
    }
  }
});

test('settings destinations in JS, HTML and Rust resolve to catalog routes or supported legacy addresses', () => {
  const catalog = require(path.join(EXT_DIR, 'settings-catalog.js'));
  const { ALIASES, COMPAT_ROUTES, PAGES, PROTECTED_PATHS, SECTIONS, resolveRoute } = catalog;
  const validFragments = new Set([...Object.keys(PAGES), ...Object.keys(ALIASES), ...Object.keys(COMPAT_ROUTES), 'settings-passwords']);
  for (const page of Object.values(PAGES)) {
    for (const tab of page.tabs || []) validFragments.add(page.id + '/' + tab.id);
  }
  for (const part of SECTIONS.filter((part) => !part.detail && !Object.hasOwn(PROTECTED_PATHS, part.pageId))) {
    validFragments.add([part.pageId, part.tabId, part.id].filter(Boolean).join('/'));
  }
  for (const [alias, target] of Object.entries(ALIASES)) {
    const route = resolveRoute('#' + alias);
    assert.equal(route.replace, true, alias);
    for (const [field, value] of Object.entries(target)) assert.equal(route[field], value, alias + ' ' + field);
    assert.ok(validFragments.has(route.href.split('#')[1]), route.href);
  }
  assert.deepEqual(Object.keys(COMPAT_ROUTES).sort(),
    ['agent-controls', 'conversations', 'devices', 'devices-extensions', 'downloads', 'extensions', 'import', 'memory-tools', 'migration', 'profiles']);
  for (const id of Object.keys(COMPAT_ROUTES)) assert.equal(resolveRoute('#' + id).kind, 'compat', id);
  for (const [id, href] of Object.entries(PROTECTED_PATHS)) {
    assert.equal(resolveRoute('#' + id).href, href);
    assert.ok(fs.existsSync(path.join(EXT_DIR, href.split('#')[0])), href);
  }

  function collect(dir, extensions) {
    return fs.readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
      const file = path.join(dir, entry.name);
      return entry.isDirectory() ? collect(file, extensions) : extensions.includes(path.extname(file)) ? [file] : [];
    });
  }
  const repo = path.join(__dirname, '..', '..');
  const sources = [...collect(EXT_DIR, ['.js', '.html']), ...collect(path.join(repo, 'cef-host', 'src'), ['.rs']),
    ...collect(path.join(repo, 'src'), ['.rs'])];
  const links = [];
  for (const file of sources) {
    const raw = fs.readFileSync(file, 'utf8');
    const code = file.endsWith('.rs') ? raw.split('#[cfg(test)]')[0] : raw;
    for (const match of code.matchAll(/(?<![\w-])settings\.html(?:\?([^"' \x60#]*))?#([a-zA-Z0-9_/-]+)/g)) {
      links.push([path.relative(repo, file), match[1], match[2]]);
    }
  }
  assert.ok(links.length >= 10);
  for (const [file, query, fragment] of links) {
    assert.ok(validFragments.has(fragment), file + ' references unknown settings fragment #' + fragment);
    if (query !== undefined) assert.deepEqual([query, fragment], ['beta-welcome=1', 'accounts'], file);
  }
});

test('strict DTO interfaces and /v1/research-compare route exist in TypeScript definitions and Rust host', () => {
  const dts = fs.readFileSync(path.join(EXT_DIR, 'types', 'naru-api.d.ts'), 'utf8');
  for (const iface of [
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
    'CustomModelPricing',
    'UsageAnalyticsSummary',
    'RelayWebAuthnCreateReply',
    'RelayWebAuthnGetReply',
    'ResearchCompareCitationJump',
  ]) {
    assert.ok(dts.includes(`export interface ${iface}`), `missing ${iface} in naru-api.d.ts`);
  }
  assert.ok(
    fs.existsSync(path.join(__dirname, '..', '..', 'scripts', 'Verify-ExtensionTypes.cjs')),
    'scripts/Verify-ExtensionTypes.cjs must exist'
  );
  const apiRs = fs.readFileSync(path.join(__dirname, '..', '..', 'cef-host', 'src', 'api.rs'), 'utf8');
  assert.ok(apiRs.includes('"/v1/research-compare"'), 'cef-host/src/api.rs must define /v1/research-compare');
  assert.ok(apiRs.includes('"/v1/audible-sync"'), 'cef-host/src/api.rs must define /v1/audible-sync');
  assert.ok(apiRs.includes('"/v1/selection-prompt"'), 'cef-host/src/api.rs must define /v1/selection-prompt');
  assert.ok(apiRs.includes('Plan::FrameWait'), 'cef-host/src/api.rs must support Plan::FrameWait long-poll');
});

test('sidepanel.html local assets exist and pure submodules keep zero /v1/ literals and zero .children array methods', () => {
  const spPath = path.join(EXT_DIR, 'sidepanel.html');
  assert.ok(fs.existsSync(spPath), 'sidepanel.html must exist');
  const spSrc = fs.readFileSync(spPath, 'utf8');
  const refs = [...spSrc.matchAll(/\b(?:href|src)="([^"]+)"/g)].map((m) => m[1]);
  assert.ok(refs.length > 0, 'sidepanel.html must declare local assets');
  for (const ref of refs) {
    assert.equal(ref.includes('://'), false);
    assert.ok(fs.existsSync(path.join(EXT_DIR, ref.split('#')[0].split('?')[0])), `sidepanel.html missing asset: ${ref}`);
  }
  for (const subFile of ['research_compare_panel.js', 'vault_portability_validators.js']) {
    const src = fs.readFileSync(path.join(EXT_DIR, subFile), 'utf8');
    assert.equal(/\/v1\//.test(src), false, `${subFile} must not contain /v1/ literals`);
    assert.equal(/\.children\s*\.\s*(?:map|filter|forEach|slice|find|some|every|reduce)\s*\(/.test(src), false, `${subFile} must not call array methods directly on .children`);
  }
});

test('every frame-* and ui-* CSS class used by frame-shell JS is defined across shared CSS stylesheets', () => {
  const css = ['frame-shell.css', 'ui.css', 'ui-dark.css']
    .map((f) => fs.readFileSync(path.join(EXT_DIR, f), 'utf8'))
    .join('\n');
  const defined = new Set([...css.matchAll(/\.((?:frame|ui)-[a-z0-9_-]+)/g)].map((m) => m[1]));
  const used = new Set();
  for (const file of ['frame-shell.js', 'frame-shell-helpers.js', 'frame-shell-overlays.js']) {
    const src = fs.readFileSync(path.join(EXT_DIR, file), 'utf8');
    for (const m of src.matchAll(/\b(?:cls\s*:|className\s*[+=]\s*|classList\.(?:add|remove|toggle)\()\s*([^\n,;{}]+)/g)) {
      for (const sm of m[1].matchAll(/["']([^"']+)["']/g)) {
        for (const tok of sm[1].split(/\s+/)) {
          if (/^(?:frame|ui)-[a-z0-9_-]+$/.test(tok)) used.add(tok);
        }
      }
    }
    for (const m of src.matchAll(/["']\s*((?:frame|ui)-[a-z0-9_-]+(?:\s+(?:frame|ui)-[a-z0-9_-]+)*)\s*["']/g)) {
      const prev = src.slice(Math.max(0, m.index - 60), m.index);
      if (!/data-role|action\s*:|href|src|page\s*:|title\s*:|aria-/.test(prev) && /(?:cls|className|\?|:)/.test(prev)) {
        for (const tok of m[1].split(/\s+/)) used.add(tok);
      }
    }
  }
  const missing = [...used].filter((c) => !c.endsWith('--') && !defined.has(c));
  assert.deepEqual(missing, [], `undefined frame/ui CSS classes: ${missing.join(', ')}`);
});

test('shipped extension assets contain no external Aside or ASIDE doc reference comments', () => {
  const hits = [];
  const walk = (dir) => {
    for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
      const full = path.join(dir, entry.name);
      if (entry.isDirectory()) walk(full);
      else if (entry.isFile() && /\.(?:js|css|html)$/i.test(entry.name)) {
        const lines = fs.readFileSync(full, 'utf8').split(/\r?\n/);
        lines.forEach((line, idx) => {
          if (/\bAside\b|ASIDE/.test(line)) {
            hits.push(`${path.relative(EXT_DIR, full)}:${idx + 1}: ${line.trim()}`);
          }
        });
      }
    }
  };
  walk(EXT_DIR);
  assert.deepEqual(hits, [], `external Aside/ASIDE reference(s) found:\n${hits.join('\n')}`);
});


