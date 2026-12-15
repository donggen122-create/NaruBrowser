// Prints one run as a merged timeline: CLI stdout events and the MCP test
// server's log, both in milliseconds since the CLI process was spawned.
//   node tests/claude-measure/summary.mjs <run-file-prefix>   (e.g. 01-baseline)
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { OUT, readJsonl } from './lib.mjs';

const clip = (value, max = 160) => {
  const text = typeof value === 'string' ? value : (JSON.stringify(value) ?? String(value));
  return text.length > max ? `${text.slice(0, max)}…(${text.length})` : text;
};

function block(part) {
  if (part.type === 'text') return `text(${clip(part.text, 120)})`;
  if (part.type === 'thinking')
    return `thinking(${clip(part.thinking, 60)} sig=${(part.signature || '').length})`;
  if (part.type === 'tool_use')
    return `tool_use(${part.id} ${part.name} ${clip(part.input, 100)})`;
  if (part.type === 'tool_result')
    return `tool_result(${part.tool_use_id} is_error=${part.is_error ?? '-'} ${clip(part.content, 220)})`;
  if (part.type === 'image') return `image(${part.source?.media_type})`;
  return clip(part, 120);
}

function describe(event) {
  const kind = event.subtype ? `${event.type}/${event.subtype}` : event.type;
  if (event.type === 'system' && event.subtype === 'init') {
    return `${kind} model=${event.model} tools=${JSON.stringify(event.tools)} mcp=${JSON.stringify(
      event.mcp_servers,
    )} permissionMode=${event.permissionMode}`;
  }
  if (event.type === 'stream_event') {
    const inner = event.event;
    let detail = '';
    if (inner.type === 'message_start')
      detail = ` id=${inner.message?.id} usage=${clip(inner.message?.usage, 200)}`;
    if (inner.type === 'content_block_start')
      detail = `[${inner.index}] ${clip(inner.content_block, 140)}`;
    if (inner.type === 'content_block_delta')
      detail = `[${inner.index}] ${inner.delta?.type}`;
    if (inner.type === 'content_block_stop') detail = `[${inner.index}]`;
    if (inner.type === 'message_delta')
      detail = ` delta=${clip(inner.delta, 120)} usage=${clip(inner.usage, 220)}`;
    return `stream ${inner.type}${detail}`;
  }
  if (event.type === 'assistant' || event.type === 'user') {
    const message = event.message || {};
    const content = Array.isArray(message.content)
      ? message.content.map(block).join(' | ')
      : clip(message.content, 200);
    const extra =
      event.type === 'assistant'
        ? ` id=${message.id} stop_reason=${message.stop_reason} usage=${clip(message.usage, 120)}`
        : '';
    return `${kind}${extra} ${content}`;
  }
  if (event.type === 'result') {
    const { type, result, usage, modelUsage, ...rest } = event;
    return `${kind} ${clip(rest, 700)} result=${clip(result, 200)}`;
  }
  const { type, subtype, uuid, session_id, ...rest } = event;
  return `${kind} ${clip(rest, 300)}`;
}

export function summarize(prefix) {
  const meta = JSON.parse(fs.readFileSync(path.join(OUT, `${prefix}.meta.json`), 'utf8'));
  const stream = readJsonl(path.join(OUT, `${prefix}.stream.jsonl`));
  const mcp = readJsonl(path.join(OUT, `${prefix}.mcp.jsonl`));
  const rows = [];
  for (const entry of stream) {
    if (entry.source === 'err') {
      rows.push({ t: entry.t, who: 'ERR', text: clip(entry.text, 300) });
      continue;
    }
    if (entry.source === 'in') {
      rows.push({ t: entry.t, who: 'IN ', text: clip(entry.text, 300) });
      continue;
    }
    let event;
    try {
      event = JSON.parse(entry.text);
    } catch {
      rows.push({ t: entry.t, who: 'CLI', text: `(not JSON) ${clip(entry.text, 200)}` });
      continue;
    }
    rows.push({ t: entry.t, who: 'CLI', text: describe(event), event });
  }
  for (const entry of mcp) {
    const t = entry.epoch - meta.started;
    const msg = entry.msg;
    let text;
    if (entry.dir === 'note') text = `note ${clip(msg, 200)}`;
    else if (msg.method)
      text = `${entry.dir === 'in' ? '<-' : '->'} ${msg.method}${
        msg.id !== undefined ? ` id=${msg.id}` : ''
      } ${clip(msg.params ?? '', 420)}`;
    else
      text = `${entry.dir === 'in' ? '<-' : '->'} response id=${msg.id} ${clip(
        msg.result ?? msg.error,
        260,
      )}`;
    rows.push({ t, who: 'MCP', text });
  }
  rows.sort((a, b) => a.t - b.t);
  const lines = [];
  let run = null;
  const flush = () => {
    if (!run) return;
    lines.push(
      `${run.first.toFixed(0).padStart(7)}  ${run.who}  ${run.text}${
        run.count > 1 ? `  x${run.count} (until ${run.last.toFixed(0)})` : ''
      }`,
    );
    run = null;
  };
  for (const row of rows) {
    const collapsible = row.text.startsWith('stream content_block_delta');
    if (run && collapsible && run.text === row.text) {
      run.count += 1;
      run.last = row.t;
      continue;
    }
    flush();
    run = { first: row.t, last: row.t, count: 1, who: row.who, text: row.text };
  }
  flush();
  const first = (test) => rows.find((row) => row.event && test(row.event))?.t;
  const marks = {
    init: first((e) => e.type === 'system' && e.subtype === 'init'),
    message_start: first((e) => e.type === 'stream_event' && e.event.type === 'message_start'),
    first_delta: first((e) => e.type === 'stream_event' && e.event.type === 'content_block_delta'),
    result: first((e) => e.type === 'result'),
  };
  return { meta, lines, marks };
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const { meta, lines, marks } = summarize(process.argv[2]);
  console.log(`# ${meta.name}  model=${meta.model}  exit=${meta.code} signal=${meta.signal} wall=${meta.wall.toFixed(0)} ms`);
  console.log(lines.join('\n'));
  console.log('# marks (ms since spawn):', JSON.stringify(marks));
}
