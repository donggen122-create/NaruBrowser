// Shared helpers for the Claude CLI measurement (docs/CEF_CUTOVER_CLAUDE.md).
// Nothing here reads or copies the CLI's credential or configuration files.
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

export const HERE = path.dirname(fileURLToPath(import.meta.url));
export const ROOT = path.resolve(HERE, '..', '..');
export const SMOKE = path.join(ROOT, '.tools', 'smoke');
export const WORK = path.join(SMOKE, 't4-claude');
export const OUT = path.join(WORK, 'out');
export const TMP = path.join(WORK, 'tmp');
export const CLI =
  process.env.CLAUDE_MEASURE_CLI ||
  path.join(process.env.USERPROFILE, '.local', 'bin', 'claude.exe');
export const SERVER = path.join(HERE, 'mcp-server.mjs');
export const SERVER_NAME = 't';

// Same inline settings as src/ai/claude_agent_driver.rs (SETTINGS).
export const SETTINGS = JSON.stringify({
  disableAllHooks: true,
  disableClaudeAiConnectors: true,
  syncClaudeAiPlugins: false,
  syncClaudeAiSkills: false,
  autoMemoryEnabled: false,
  enabledPlugins: {
    'cc-plugin-agents-md@builtin': false,
    'cc-plugin-plugin-authoring@builtin': false,
  },
});

export function ensureDirs() {
  for (const dir of [WORK, OUT, TMP]) fs.mkdirSync(dir, { recursive: true });
}

/// A fresh empty working directory for one run.
export function freshCwd(label) {
  ensureDirs();
  const dir = path.join(WORK, `cwd-${label}`);
  fs.rmSync(dir, { recursive: true, force: true });
  fs.mkdirSync(dir);
  return dir;
}

/// Mirrors `agent_env` in claude_agent_driver.rs: only Windows runtime inputs
/// are inherited; everything about the parent Claude session, providers, keys,
/// proxies and PATH is dropped. The one deliberate difference from Naru is that
/// CLAUDE_CONFIG_DIR is NOT set: the measurement uses the CLI's own login as is.
export function childEnv(extra = {}) {
  const env = {};
  const inherited = Object.entries(process.env);
  for (const name of [
    'SystemRoot',
    'WINDIR',
    'SystemDrive',
    'USERPROFILE',
    'USERNAME',
    'USERDOMAIN',
    'APPDATA',
    'LOCALAPPDATA',
    'PROGRAMDATA',
    'COMPUTERNAME',
    'ProgramFiles',
  ]) {
    const hit = inherited.find(([key]) => key.toLowerCase() === name.toLowerCase());
    if (hit) env[name] = hit[1];
  }
  Object.assign(env, {
    TEMP: TMP,
    TMP: TMP,
    CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: '1',
    DISABLE_AUTOUPDATER: '1',
    NO_COLOR: '1',
    TERM: 'dumb',
    CLAUDE_CODE_DISABLE_TERMINAL_TITLE: '1',
    ENABLE_CLAUDEAI_MCP_SERVERS: 'false',
    MCP_DISCOVERY_CACHE: '0',
    MCP_TIMEOUT: '20000',
    MCP_TOOL_TIMEOUT: '100000',
    // Measurement only (Naru does not set it: its CLAUDE_CONFIG_DIR and working
    // directory hold no memory files). Here the default config directory and
    // the repository above the working directory are the owner's, and nothing
    // of theirs may enter a prompt.
    CLAUDE_CODE_DISABLE_CLAUDE_MDS: '1',
  });
  for (const [key, value] of Object.entries(extra)) {
    if (value === null) delete env[key];
    else env[key] = String(value);
  }
  return env;
}

/// Inline --mcp-config for the hand-written test server.
export function mcpConfig(serverArgs) {
  return JSON.stringify({
    mcpServers: {
      [SERVER_NAME]: {
        type: 'stdio',
        command: process.execPath.replace(/\\/g, '/'),
        args: [SERVER.replace(/\\/g, '/'), ...serverArgs],
      },
    },
  });
}

export function toolName(name) {
  return `mcp__${SERVER_NAME}__${name}`;
}

/// Baseline arguments = `agent_args` of claude_agent_driver.rs. `omit` drops
/// flags (with their value), `extra` is appended.
export function baseArgs({ model, allowed, mcp, system, maxTurns = '12', omit = [], extra = [], settings = null }) {
  const inlineSettings = settings
    ? JSON.stringify({ ...JSON.parse(SETTINGS), ...settings })
    : SETTINGS;
  const pairs = [
    ['--print'],
    ['--output-format', 'stream-json'],
    ['--include-partial-messages'],
    ['--verbose'],
    ['--tools', ''],
    ['--strict-mcp-config'],
    ['--mcp-config', mcp],
    ['--disable-slash-commands'],
    ['--restricted'],
    ['--setting-sources', ''],
    ['--no-chrome'],
    ['--permission-mode', 'dontAsk'],
    ['--permission-prompts', 'none'],
    ['--no-session-persistence'],
    ['--max-turns', maxTurns],
    ['--allowedTools', allowed.join(',')],
    ['--settings', inlineSettings],
    ['--system-prompt', system],
    ['--model', model],
  ];
  const args = [];
  for (const pair of pairs) {
    if (omit.includes(pair[0])) continue;
    args.push(...pair);
  }
  return [...args, ...extra];
}

/// Spawns a process and records every stdout/stderr line with the time since
/// spawn. Returns { child, done } where `done` resolves to the record.
export function spawnTimed(file, args, { cwd, env, onLine } = {}) {
  const started = Date.now();
  const startedHr = process.hrtime.bigint();
  const ms = () => Number((process.hrtime.bigint() - startedHr) / 1000n) / 1000;
  const child = spawn(file, args, {
    cwd,
    env,
    windowsHide: true,
    stdio: ['pipe', 'pipe', 'pipe'],
  });
  const lines = [];
  const pump = (stream, source) => {
    let pending = '';
    stream.setEncoding('utf8');
    stream.on('data', (chunk) => {
      pending += chunk;
      let end;
      while ((end = pending.indexOf('\n')) >= 0) {
        const text = pending.slice(0, end).replace(/\r$/, '');
        pending = pending.slice(end + 1);
        const entry = { t: ms(), source, text };
        lines.push(entry);
        if (onLine) onLine(entry, child);
      }
    });
    stream.on('end', () => {
      if (pending) {
        const entry = { t: ms(), source, text: pending, partial: true };
        lines.push(entry);
        if (onLine) onLine(entry, child);
      }
    });
  };
  pump(child.stdout, 'out');
  pump(child.stderr, 'err');
  const done = new Promise((resolve) => {
    let spawnError = null;
    child.on('error', (error) => {
      spawnError = `${error.code || ''} ${error.message}`.trim();
      resolve({ started, lines, code: null, signal: null, spawnError, wall: ms() });
    });
    child.on('close', (code, signal) => {
      if (spawnError) return;
      resolve({ started, lines, code, signal, spawnError: null, wall: ms() });
    });
  });
  return { child, done, ms, started };
}

export function writeJsonl(file, entries) {
  fs.writeFileSync(file, entries.map((entry) => JSON.stringify(entry)).join('\n') + '\n');
}

export function readJsonl(file) {
  if (!fs.existsSync(file)) return [];
  return fs
    .readFileSync(file, 'utf8')
    .split('\n')
    .filter((line) => line.trim())
    .map((line) => JSON.parse(line));
}
