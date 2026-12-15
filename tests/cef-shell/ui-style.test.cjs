'use strict';
// Style check of the UI overhaul (docs/CEF_UI_OVERHAUL.md 5.4): ui.css holds the tokens, and the
// style files of the screens that have been moved onto it use tokens only.
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

const ext = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const read = (file) => fs.readFileSync(path.join(ext, file), 'utf8');

// Files (relative to cef-host/extension) that are checked for literal colours, font sizes and
// radii. Every stage of the overhaul adds the style files of the screens it has moved.
const CHECKED_FILES = ['ui.css', 'ui-dark.css', 'frame-shell.css', 'vault.css', 'composer.css', 'session-attach.css', 'session-cards.css', 'shell-frame.css', 'panel.css', 'newtab.css', 'local-search.css', 'session-view.css', 'markdown.css', 'page-controls.css', 'settings.css', 'tasks.css', 'profiles.css'];
// Markup of the kit: no inline script, style attribute or style element (MV3 policy).
const KIT_PAGES = ['ui-kit.html'];

function stripComments(css) { return css.replace(/\/\*[\s\S]*?\*\//g, ''); }

// Includes declarations inside grouping rules and keyframes in the token checks.
function rules(css) {
  const out = [];
  const walk = (text, media) => {
    let i = 0;
    while (i < text.length) {
      const open = text.indexOf('{', i);
      if (open < 0) break;
      const head = text.slice(i, open).trim();
      let depth = 1; let j = open + 1;
      while (j < text.length && depth > 0) { if (text[j] === '{') depth += 1; else if (text[j] === '}') depth -= 1; j += 1; }
      const body = text.slice(open + 1, j - 1);
      if (/^@(?:media|container|supports|layer|scope|(?:-webkit-)?keyframes)\b/.test(head)) walk(body, head);
      else out.push({ selector: head, body, media });
      i = j;
    }
  };
  walk(stripComments(css), '');
  return out;
}
const tokensOf = (body) => Object.fromEntries([...body.matchAll(/(--[a-z0-9-]+)\s*:\s*([^;]+);/g)].map((m) => [m[1], m[2].trim()]));
const isRoot = (rule) => rule.selector === ':root';
const isPaletteRoot = (rule, file) => !rule.media && (
  (file === 'ui.css' && isRoot(rule)) ||
  (file === 'ui-dark.css' && (isRoot(rule) || rule.selector === ':root[data-theme="dark"]'))
);
const palette = (file) => rules(read(file)).find((rule) => isPaletteRoot(rule, file));
const colourLiteral = /#[0-9a-f]{3,8}\b|\b(?:rgba?|hsla?|oklch)\(/i;

test('settings cards and standalone rows use the B1 curve and clip the edge row backgrounds', () => {
  const settings = new Map(rules(read('settings.css')).map(({ selector, body }) => [selector, body]));
  const scope = ':is(.settings-main, .settings-content)';
  const rows = ':is(.ui-settings-row, .ui-settings-row-btn)';
  const card = settings.get(`${scope} .ui-settings-card,\n.settings-content-section > .settings-control-row`);
  assert.match(card, /\bborder-radius:\s*var\(--settings-card-radius\)\s*;/);
  assert.match(card, /\bcorner-shape:\s*superellipse\(1\.4\)\s*;/);
  assert.match(settings.get(`${scope} ${rows}`), /\bbackground-clip:\s*padding-box\s*;/);

  for (const [edge, position] of [['start', 'nth-child'], ['end', 'nth-last-child']]) {
    const body = settings.get(`${scope} .ui-settings-card > ${rows}:${position}(1 of :not([hidden]))`);
    assert.match(body, /\bcorner-shape:\s*inherit\s*;/);
    for (const side of ['start', 'end']) {
      assert.match(body, new RegExp(`\\bborder-${edge}-${side}-radius:\\s*inherit\\s*;`));
    }
  }
});

test('settings scroller reserves stable scrollbar gutter and styles sound actions with tokens', () => {
  const settings = new Map(rules(read('settings.css')).map(({ selector, body }) => [selector, body]));
  const scroller = settings.get('.settings-scroller');
  assert.match(scroller, /\bscrollbar-gutter:\s*stable\s*;/);
  assert.match(scroller, /\bscrollbar-width:\s*thin\s*;/);
  assert.match(settings.get('.settings-scroller::-webkit-scrollbar'), /\bwidth:\s*var\(--scrollbar-width\)\s*;/);
  assert.match(settings.get('.settings-sound-actions'), /\bflex:\s*1 0 100%\s*;/);
  assert.match(settings.get('.settings-sound-name'), /\btext-overflow:\s*ellipsis\s*;/);
});

test('the default model row can fit long values while ordinary selects keep compact padding', () => {
  const settings = new Map(rules(read('settings.css')).map(({ selector, body }) => [selector, body]));
  const model = '.settings-content [data-settings-row="default-model"]';
  assert.match(settings.get(':is(.settings-main, .settings-content) .ui-settings-row-ctrl'),
    /\bmax-width:\s*min\(var\(--size-thumb-card\),\s*100%\)\s*;/);
  assert.match(settings.get('.settings-select > .ui-button'), /\bpadding-inline:\s*var\(--space-2\)\s*;/);
  assert.match(settings.get(`${model} > .ui-settings-row-ctrl`), /\bmax-width:\s*100%\s*;/);
  assert.match(settings.get(`${model} .settings-select > .ui-menu`), /\bmax-width:\s*100%\s*;/);
  const labels = settings.get(`${model} .settings-select :is(.ui-button > span, .ui-menu-label)`);
  assert.match(labels, /\bwhite-space:\s*normal\s*;/);
  assert.match(labels, /\boverflow-wrap:\s*anywhere\s*;/);
});

test('ui.css has a light :root block, a dark one, and keeps the twelve names of shell.css', () => {
  const light = palette('ui.css');
  const dark = palette('ui-dark.css');
  assert.ok(light && dark, 'light and dark :root blocks');
  const names = Object.keys(tokensOf(light.body));
  for (const name of ['--canvas', '--sidebar', '--surface', '--ink', '--muted', '--line', '--hover', '--focus', '--danger', '--danger-bg', '--accent', '--accent-ink']) {
    assert.ok(names.includes(name), 'missing ' + name);
  }
  for (const name of ['--sunken', '--faint', '--selected', '--link', '--ok', '--ok-bg', '--warn', '--warn-bg', '--text-xs', '--text-sm', '--text-md', '--text-lg', '--text-xl',
    '--space-1', '--space-7', '--radius-sm', '--radius-md', '--radius-lg', '--radius-xl', '--radius-full', '--shadow-1', '--shadow-2', '--size-control', '--size-sidebar', '--dur-fast', '--dur-menu',
    '--surface-app', '--surface-panel', '--surface-inset', '--text-primary', '--text-secondary', '--border-subtle', '--border-control', '--status-success', '--status-warning', '--status-danger',
    '--focus-ring-color', '--focus-ring-width', '--focus-ring-offset', '--focus-ring-offset-inset', '--z-suggestion', '--z-menu', '--z-scrim', '--z-overlay', '--scrollbar-width']) {
    assert.ok(names.includes(name), 'missing ' + name);
  }
});

test('every colour and shadow token of the light block has a dark value', () => {
  const light = tokensOf(palette('ui.css').body);
  const dark = tokensOf(palette('ui-dark.css').body);
  const themed = Object.entries(light).filter(([name, value]) => colourLiteral.test(value) || name.startsWith('--shadow-'));
  assert.ok(themed.length >= 20, 'found ' + themed.length);
  for (const [name] of themed) assert.ok(name in dark, name + ' is missing from the dark block');
  for (const name of Object.keys(dark)) assert.ok(name in light, name + ' is only in the dark block');
});

test('settings palettes define Harbor row colours and dividers', () => {
  const expected = {
    'ui.css': {
      '--settings-row-surface': '#ffffff',
      '--settings-muted': '#4b5563',
      '--settings-line': '#e2e7ee',
      '--settings-switch-on': '#0f6b73',
      '--settings-card-border': 'var(--settings-line)',
      '--settings-row-divider': 'var(--settings-line)',
    },
    'ui-dark.css': {
      '--settings-row-surface': '#1b232e',
      '--settings-muted': '#94a3b8',
      '--settings-line': '#232f3e',
      '--settings-switch-on': '#14b8a6',
      '--settings-card-border': 'var(--settings-line)',
      '--settings-row-divider': 'var(--settings-line)',
    },
  };
  for (const [file, values] of Object.entries(expected)) {
    const actual = tokensOf(palette(file).body);
    for (const [name, value] of Object.entries(values)) assert.equal(actual[name], value, `${file}: ${name}`);
  }
});

test('settings geometry has dedicated tokens without changing the shared row and switch sizes', () => {
  const light = tokensOf(palette('ui.css').body);
  const expected = {
    '--space-8': '32px',
    '--space-16': '64px',
    '--space-40': '160px',
    '--settings-rail-min': '11rem',
    '--settings-rail-fluid': '24vw',
    '--settings-rail-max': '14rem',
    '--settings-rail-padding': '12px 10px',
    '--settings-frame-margin': '0',
    '--settings-frame-radius': '0px',
    '--settings-main-max': '44rem',
    '--settings-card-bleed': '0px',
    '--settings-card-radius': '10px',
    '--settings-title-size': '24px',
    '--settings-section-title-size': '14px',
    '--settings-row-height': '52px',
    '--settings-row-padding': '12px',
    '--settings-toggle-width': '38px',
    '--settings-toggle-height': '22px',
    '--settings-switch-thumb-w': '16px',
    '--settings-switch-thumb-h': '16px',
    '--settings-switch-thumb-drag-w': '20px',
    '--settings-switch-thumb-drag-h': '16px',
    '--settings-switch-inset': '3px',
    '--settings-jump-w': '12px',
    '--settings-jump-w-hover': '16px',
    '--settings-jump-h': '2px',
    '--settings-cli-terminal-width': '288px',
    '--size-row-min': '44px',
    '--size-switch-knob': '16px',
  };
  for (const [name, value] of Object.entries(expected)) assert.equal(light[name], value, name);
  for (const rule of rules(read('ui.css')).filter(({ selector }) => /\.ui-(?:switch|settings-row)\b/.test(selector))) {
    assert.doesNotMatch(rule.body, /var\(--settings-/, rule.selector);
  }
});

for (const file of CHECKED_FILES) {
  test(`${file}: component rules use tokens only (no colour literal, no px font-size or radius)`, () => {
    const bad = [];
    for (const rule of rules(read(file))) {
      if (isPaletteRoot(rule, file)) continue;
      for (const decl of rule.body.split(';').map((d) => d.trim()).filter(Boolean)) {
        const at = decl.indexOf(':');
        const prop = decl.slice(0, at).trim();
        const value = decl.slice(at + 1).trim();
        if (colourLiteral.test(value)) bad.push(`${rule.selector} { ${decl} }: colour literal`);
        if (prop.startsWith('--settings-')) bad.push(`${rule.selector} { ${decl} }: settings token outside a palette root`);
        if (/^font-size$/.test(prop) && /\d(px|pt|em|rem)\b/.test(value)) bad.push(`${rule.selector} { ${decl} }: literal font size`);
        if (/^font$/.test(prop) && /\d+(px|pt)\b/.test(value)) bad.push(`${rule.selector} { ${decl} }: literal font size`);
        if (/radius$/.test(prop) && /\d(px|em|rem|%)/.test(value)) bad.push(`${rule.selector} { ${decl} }: literal radius`);
        if (/^(color|background(-color)?|border(-[a-z]+)?-color|fill|stroke)$/.test(prop) && /\b(white|black)\b/i.test(value)) bad.push(`${rule.selector} { ${decl} }: named colour`);
      }
    }
    assert.deepEqual(bad, []);
  });
}

test('the checked files exist', () => {
  for (const file of [...CHECKED_FILES, ...KIT_PAGES]) assert.ok(fs.existsSync(path.join(ext, file)), file);
});

test('every var(--x) used by ui.css is defined in its :root block', () => {
  const css = read('ui.css');
  const defined = new Set(Object.keys(tokensOf(palette('ui.css').body)));
  const used = new Set([...stripComments(css).matchAll(/var\((--[a-z0-9-]+)/g)].map((m) => m[1]));
  for (const name of used) assert.ok(defined.has(name), name + ' is used but not defined');
});

test('the kit page loads the shared theme and its own local assets without inline script or style', () => {
  for (const page of KIT_PAGES) {
    const html = read(page);
    const scripts = [...html.matchAll(/<script\b([^>]*)>/g)].map((m) => m[1]);
    assert.deepEqual(scripts.map((s) => /src="([^"]+)"/.exec(s)[1]), ['appearance.js', 'ui-icons.js', 'ui-menu.js', 'ui-kit.js']);
    assert.ok(!/<script\b[^>]*>[^<]+<\/script>/.test(html), 'inline script');
    assert.ok(!/<style\b/i.test(html), 'style element');
    assert.ok(!/\sstyle\s*=/i.test(html), 'style attribute');
    assert.deepEqual([...html.matchAll(/<link\b[^>]*href="([^"]+)"/g)].map((m) => m[1]), ['ui.css', 'ui-dark.css']);
  }
  const kit = read('ui-kit.js');
  assert.ok(!/innerHTML|outerHTML|insertAdjacentHTML|document\.write/.test(kit), 'HTML sinks in ui-kit.js');
  for (const file of ['ui-menu.js', 'ui-icons.js']) assert.ok(!/innerHTML|outerHTML|insertAdjacentHTML/.test(read(file)), file);
});

test('every non-fallback var(--x) and every settings variable resolve to ui.css :root', () => {
  const defined = new Set(Object.keys(tokensOf(palette('ui.css').body)));
  const missing = [];
  for (const file of CHECKED_FILES) {
    const clean = stripComments(read(file));
    for (const m of clean.matchAll(/var\(\s*(--[a-z0-9-]+)\s*(\)|,)/g)) {
      if (m[2] === ',' && !m[1].startsWith('--settings-')) continue;
      if (!defined.has(m[1])) missing.push(`${file}: ${m[1]}`);
    }
  }
  assert.deepEqual(missing, []);
});

test('frame-shell.css has no position:fixed topbar popover positioned at or below 40px', () => {
  const bad = [];
  for (const rule of rules(read('frame-shell.css'))) {
    if (/position\s*:\s*fixed/.test(rule.body) && /\btop\s*:\s*(4\d|[5-9]\d|\d{3,})px\b/.test(rule.body)) {
      bad.push(`${rule.selector} { ${rule.body.trim()} }`);
    }
  }
  assert.deepEqual(bad, []);
});
