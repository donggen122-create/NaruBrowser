// Prints raw recorded lines of one run, filtered.
//   node tests/claude-measure/show.mjs <prefix> <what> [max-chars-per-line]
// what: "type" or "type/subtype" of CLI events (e.g. system/init, result,
//       assistant, user, stream_event), "mcp" for the server log, "in" for
//       what the runner wrote to stdin, "err" for stderr, "all".
import path from 'node:path';
import { OUT, readJsonl } from './lib.mjs';

const [prefix, what = 'all', max = '4000'] = process.argv.slice(2);
const limit = Number(max);
const meta = JSON.parse((await import('node:fs')).readFileSync(path.join(OUT, `${prefix}.meta.json`), 'utf8'));
const cut = (text) => (text.length > limit ? `${text.slice(0, limit)}…(${text.length})` : text);

if (what === 'mcp') {
  for (const entry of readJsonl(path.join(OUT, `${prefix}.mcp.jsonl`))) {
    console.log(`${String(entry.epoch - meta.started).padStart(7)} ${entry.dir.padEnd(4)} ${cut(JSON.stringify(entry.msg))}`);
  }
} else {
  for (const entry of readJsonl(path.join(OUT, `${prefix}.stream.jsonl`))) {
    const stamp = entry.t.toFixed(0).padStart(7);
    if (entry.source !== 'out') {
      if (what === 'all' || what === entry.source) console.log(`${stamp} ${entry.source.padEnd(4)} ${cut(entry.text)}`);
      continue;
    }
    let kind = '(not JSON)';
    try {
      const event = JSON.parse(entry.text);
      kind = event.subtype ? `${event.type}/${event.subtype}` : event.type;
    } catch {
      // keep the marker
    }
    if (what === 'all' || kind === what || kind.split('/')[0] === what) {
      console.log(`${stamp} out  ${cut(entry.text)}`);
    }
  }
}
