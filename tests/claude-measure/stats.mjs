// Per-run timing table over every recorded run:
//   node tests/claude-measure/stats.mjs
// Columns (ms since the CLI process was spawned): MCP server start, system/init,
// first message_start, first content delta, first result, process exit; then
// for each MCP tools/call the delay after the stream's `assistant` event that
// carried the same tool_use id (negative: the request came first).
import fs from 'node:fs';
import path from 'node:path';
import { OUT, readJsonl } from './lib.mjs';

const prefixes = fs
  .readdirSync(OUT)
  .filter((name) => name.endsWith('.meta.json'))
  .map((name) => name.replace('.meta.json', ''))
  .sort();
const fmt = (value) => (value === undefined || value === null ? '-' : value.toFixed(0)).padStart(6);

console.log('run                    model   mcp  init  msg1 delta1 result   exit  stderr cwd  assistant->tools/call gaps');
for (const prefix of prefixes) {
  const meta = JSON.parse(fs.readFileSync(path.join(OUT, `${prefix}.meta.json`), 'utf8'));
  const stream = readJsonl(path.join(OUT, `${prefix}.stream.jsonl`));
  const mcp = readJsonl(path.join(OUT, `${prefix}.mcp.jsonl`));
  const events = [];
  let stderr = 0;
  for (const entry of stream) {
    if (entry.source === 'err') stderr += 1;
    if (entry.source !== 'out') continue;
    try {
      events.push({ t: entry.t, event: JSON.parse(entry.text) });
    } catch {
      // not JSON
    }
  }
  const first = (test) => events.find(({ event }) => test(event))?.t;
  const mcpStart = mcp.find((entry) => entry.dir === 'note' && entry.msg.event === 'start');
  const seen = new Map();
  for (const { t, event } of events) {
    if (event.type !== 'assistant') continue;
    for (const part of event.message?.content || []) {
      if (part.type === 'tool_use' && !seen.has(part.id)) seen.set(part.id, t);
    }
  }
  const gaps = mcp
    .filter((entry) => entry.dir === 'in' && entry.msg.method === 'tools/call')
    .map((entry) => {
      const id = entry.msg.params?._meta?.['claudecode/toolUseId'];
      const at = seen.get(id);
      return at === undefined ? '?' : (entry.epoch - meta.started - at).toFixed(0);
    });
  console.log(
    [
      prefix.padEnd(22),
      meta.model.padEnd(6),
      fmt(mcpStart ? mcpStart.epoch - meta.started : null),
      fmt(first((e) => e.type === 'system' && e.subtype === 'init')),
      fmt(first((e) => e.type === 'stream_event' && e.event.type === 'message_start')),
      fmt(first((e) => e.type === 'stream_event' && e.event.type === 'content_block_delta')),
      fmt(first((e) => e.type === 'result')),
      fmt(meta.wall),
      String(stderr).padStart(6),
      String((meta.cwdEntriesAfter || []).length).padStart(3),
      ' ' + gaps.join(','),
    ].join(' '),
  );
}
