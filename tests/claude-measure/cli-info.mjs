// Version, help text and login state of the installed CLI. None of these
// reach the model. The login state is reduced to non-identifying fields.
//   node tests/claude-measure/cli-info.mjs [help-subcommand ...]
import fs from 'node:fs';
import path from 'node:path';
import { CLI, OUT, SETTINGS, childEnv, ensureDirs, freshCwd, spawnTimed } from './lib.mjs';

ensureDirs();
const cwd = freshCwd('info');
const env = childEnv();

async function run(args) {
  const { child, done } = spawnTimed(CLI, args, { cwd, env });
  child.stdin.end();
  const timer = setTimeout(() => child.kill(), 30000);
  const record = await done;
  clearTimeout(timer);
  return record;
}

const text = (record, source = 'out') =>
  record.lines
    .filter((line) => line.source === source)
    .map((line) => line.text)
    .join('\n');

const version = await run(['--version']);
console.log('version:', text(version), `(exit ${version.code}, ${version.wall.toFixed(0)} ms)`);

const help = await run(['--help']);
fs.writeFileSync(path.join(OUT, 'help.txt'), text(help));
console.log('help: ', path.join(OUT, 'help.txt'), `(exit ${help.code})`);

for (const sub of process.argv.slice(2)) {
  const record = await run([...sub.split(' '), '--help']);
  const file = path.join(OUT, `help-${sub.replace(/\s+/g, '-')}.txt`);
  fs.writeFileSync(file, text(record) + '\n' + text(record, 'err'));
  console.log('help: ', file, `(exit ${record.code})`);
}

const auth = await run([
  '--safe-mode',
  '--setting-sources',
  '',
  '--settings',
  SETTINGS,
  'auth',
  'status',
  '--json',
]);
try {
  const value = JSON.parse(text(auth));
  const expected = path.join(process.env.USERPROFILE, '.claude');
  console.log('auth:', {
    exit: auth.code,
    keys: Object.keys(value),
    loggedIn: value.loggedIn,
    authMethod: value.authMethod,
    apiProvider: value.apiProvider,
    subscriptionType: value.subscriptionType,
    configDirectoryIsDefault:
      typeof value.configDirectory === 'string' &&
      path.resolve(value.configDirectory).toLowerCase() === expected.toLowerCase(),
  });
} catch {
  console.log('auth: unparsable output, exit', auth.code);
}
