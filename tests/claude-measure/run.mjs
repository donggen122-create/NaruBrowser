// Runs one measurement scenario against the installed Claude CLI.
//   node tests/claude-measure/run.mjs <scenario> [--dry]
//   node tests/claude-measure/run.mjs --list
//
// Every run that is not --dry may reach the model: count them (runs.log).
// The CLI gets no built-in tools, an empty working directory, the cleaned
// environment of lib.mjs and only the hand-written MCP server of this folder.
import fs from 'node:fs';
import path from 'node:path';
import {
  CLI,
  OUT,
  WORK,
  baseArgs,
  childEnv,
  ensureDirs,
  freshCwd,
  mcpConfig,
  spawnTimed,
  toolName,
  writeJsonl,
} from './lib.mjs';
import { scenarios } from './scenarios.mjs';
import { summarize } from './summary.mjs';

const SYSTEM =
  'You are a test assistant. Follow the instructions of the user exactly. Use the provided tools when asked. Keep replies short.';

const name = process.argv[2];
if (!name || name === '--list') {
  console.log(Object.keys(scenarios).join('\n'));
  process.exit(0);
}
const dry = process.argv.includes('--dry');
const scenario = scenarios[name];
if (!scenario) {
  console.error(`unknown scenario: ${name}`);
  process.exit(2);
}

// --dry creates nothing on disk.
if (!dry) ensureDirs();
const runsLog = path.join(WORK, 'runs.log');
const sequence =
  (fs.existsSync(runsLog) ? fs.readFileSync(runsLog, 'utf8').split('\n').filter(Boolean).length : 0) + 1;
const prefix = `${String(sequence).padStart(2, '0')}-${name}`;
const mcpLog = path.join(OUT, `${prefix}.mcp.jsonl`);
const prepared = scenario.prepare ? scenario.prepare({ WORK, OUT, prefix, dry }) : {};
const model = scenario.model || 'haiku';
const serverArgs = [
  '--log',
  mcpLog.replace(/\\/g, '/'),
  '--tools',
  scenario.tools.join(','),
  ...(scenario.serverArgs || []),
  ...(prepared.serverArgs || []),
];
const args = baseArgs({
  model,
  allowed: scenario.allowedRaw || (scenario.allowed || scenario.tools).map(toolName),
  mcp: mcpConfig(serverArgs),
  system: scenario.system || SYSTEM,
  omit: [...(scenario.omit || []), ...(prepared.omit || [])],
  extra: [...(scenario.extra || []), ...(prepared.extra || [])],
  settings: scenario.settings || null,
});
const env = childEnv(scenario.env || {});

if (dry) {
  console.log(JSON.stringify({ cli: CLI, args: args.map((a) => (a.length > 300 ? `${a.slice(0, 300)}…(${a.length})` : a)), env }, null, 2));
  process.exit(0);
}

const cwd = freshCwd(prefix);
const waiters = [];
const seen = [];
let spawned;
try {
  spawned = spawnTimed(CLI, args, { cwd, env, onLine });
} catch (error) {
  // For example ENAMETOOLONG on Windows: no process exists, nothing reached
  // the model, and the run is not counted in runs.log.
  console.log(`# ${prefix} spawn failed: ${error.code || ''} ${error.message}`);
  console.log(`# command line length about ${args.reduce((sum, arg) => sum + arg.length + 3, CLI.length)} characters`);
  process.exit(3);
}
const { child, done, ms, started } = spawned;

function onLine(entry) {
  if (entry.source !== 'out') return;
  let event;
  try {
    event = JSON.parse(entry.text);
  } catch {
    return;
  }
  seen.push(event);
  for (const waiter of [...waiters]) {
    if (waiter.test(event)) {
      waiters.splice(waiters.indexOf(waiter), 1);
      waiter.resolve(event);
    }
  }
}

fs.appendFileSync(
  runsLog,
  JSON.stringify({ sequence, name, model, started: new Date(started).toISOString() }) + '\n',
);

const sent = [];
const ctx = {
  ms,
  /// Writes one line to the CLI's stdin and records when.
  send(value) {
    const text = typeof value === 'string' ? value : JSON.stringify(value);
    sent.push({ t: ms(), source: 'in', text });
    child.stdin.write(text + '\n');
  },
  end() {
    sent.push({ t: ms(), source: 'in', text: '(stdin closed)' });
    child.stdin.end();
  },
  kill() {
    sent.push({ t: ms(), source: 'in', text: '(process killed by the runner)' });
    child.kill();
  },
  sleep: (time) => new Promise((resolve) => setTimeout(resolve, time)),
  /// Resolves with the first stdout event matching `test` (also past ones),
  /// or null after `timeout` ms.
  waitFor(test, timeout = 60000) {
    const past = seen.find(test);
    if (past) return Promise.resolve(past);
    return new Promise((resolve) => {
      const waiter = { test, resolve };
      waiters.push(waiter);
      setTimeout(() => {
        const index = waiters.indexOf(waiter);
        if (index >= 0) {
          waiters.splice(index, 1);
          resolve(null);
        }
      }, timeout);
    });
  },
  userMessage: (text, extra = {}) => ({
    type: 'user',
    message: { role: 'user', content: [{ type: 'text', text }] },
    parent_tool_use_id: null,
    ...extra,
  }),
  toolUse: (tool) => (event) =>
    event.type === 'assistant' &&
    Array.isArray(event.message?.content) &&
    event.message.content.some((part) => part.type === 'tool_use' && part.name === toolName(tool)),
};

child.stdin.on('error', () => {});
const limit = setTimeout(() => {
  sent.push({ t: ms(), source: 'in', text: '(wall limit: killed by the runner)' });
  child.kill();
}, scenario.wallMs || 90000);

if (scenario.drive) {
  scenario.drive(ctx).catch((error) => {
    console.error('drive failed:', error);
    child.kill();
  });
} else {
  ctx.send(scenario.prompt);
  ctx.end();
}

const record = await done;
clearTimeout(limit);
const entries = [...record.lines, ...sent].sort((a, b) => a.t - b.t);
writeJsonl(path.join(OUT, `${prefix}.stream.jsonl`), entries);
fs.writeFileSync(
  path.join(OUT, `${prefix}.meta.json`),
  JSON.stringify(
    {
      name,
      prefix,
      model,
      started,
      code: record.code,
      signal: record.signal,
      spawnError: record.spawnError,
      wall: record.wall,
      cwdEntriesAfter: fs.existsSync(cwd) ? fs.readdirSync(cwd) : null,
      env: Object.fromEntries(
        Object.entries(env).filter(([key]) => !['USERPROFILE', 'USERNAME', 'USERDOMAIN', 'APPDATA', 'LOCALAPPDATA', 'COMPUTERNAME'].includes(key)),
      ),
      args: args.map((a) => (a.length > 400 ? `${a.slice(0, 400)}…(${a.length} chars)` : a)),
    },
    null,
    2,
  ),
);
if (!fs.existsSync(mcpLog)) fs.writeFileSync(mcpLog, '');
const { lines, marks } = summarize(prefix);
console.log(
  `# ${prefix} model=${model} exit=${record.code} signal=${record.signal} spawnError=${record.spawnError} wall=${record.wall.toFixed(0)} ms`,
);
console.log(lines.join('\n'));
console.log('# marks (ms since spawn):', JSON.stringify(marks));
