// Hand-written MCP test server for the Claude CLI measurement.
// JSON-RPC 2.0 over stdio, one message per line. No dependencies.
//
//   node mcp-server.mjs --log <file> --tools echo,sleep,... [--delay <ms>]
//                       [--digit <0-9>] [--color red|green|blue] [--readonly]
//
// Every message received and sent is appended to the log with a wall clock
// time, so the order and overlap of the CLI's requests can be read afterwards.
import fs from 'node:fs';
import zlib from 'node:zlib';

const argv = process.argv.slice(2);
const option = (name, fallback) => {
  const index = argv.indexOf(`--${name}`);
  return index >= 0 && index + 1 < argv.length ? argv[index + 1] : fallback;
};
const logFile = option('log', null);
const enabled = option('tools', 'echo').split(',').filter(Boolean);
const delay = Number(option('delay', '0'));
const digit = Number(option('digit', '7'));
const color = option('color', 'red');
const startedAt = Date.now();

function log(dir, msg) {
  if (!logFile) return;
  const shown = JSON.parse(
    JSON.stringify(msg, (key, value) =>
      key === 'data' && typeof value === 'string' && value.length > 80
        ? `<base64 ${value.length} chars>`
        : value,
    ),
  );
  const now = Date.now();
  fs.appendFileSync(
    logFile,
    JSON.stringify({ epoch: now, ms: now - startedAt, dir, msg: shown }) + '\n',
  );
}

function send(msg) {
  log('out', msg);
  process.stdout.write(JSON.stringify(msg) + '\n');
}

let listsServed = 0;
const text = (value) => ({ content: [{ type: 'text', text: value }] });
const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

// --- a small PNG with one large digit, built by hand -----------------------
const FONT = {
  0: ['01110', '10001', '10011', '10101', '11001', '10001', '01110'],
  1: ['00100', '01100', '00100', '00100', '00100', '00100', '01110'],
  2: ['01110', '10001', '00001', '00010', '00100', '01000', '11111'],
  3: ['11110', '00001', '00001', '01110', '00001', '00001', '11110'],
  4: ['00010', '00110', '01010', '10010', '11111', '00010', '00010'],
  5: ['11111', '10000', '11110', '00001', '00001', '10001', '01110'],
  6: ['00110', '01000', '10000', '11110', '10001', '10001', '01110'],
  7: ['11111', '00001', '00010', '00100', '01000', '01000', '01000'],
  8: ['01110', '10001', '10001', '01110', '10001', '10001', '01110'],
  9: ['01110', '10001', '10001', '01111', '00001', '00010', '01100'],
};
const COLORS = { red: [220, 20, 20], green: [0, 150, 0], blue: [20, 40, 220] };

function chunk(type, data) {
  const body = Buffer.concat([Buffer.from(type, 'latin1'), data]);
  const out = Buffer.alloc(body.length + 8);
  out.writeUInt32BE(data.length, 0);
  body.copy(out, 4);
  out.writeUInt32BE(zlib.crc32(body) >>> 0, body.length + 4);
  return out;
}

function digitPng() {
  const scale = 20;
  const margin = 30;
  const width = 5 * scale + 2 * margin;
  const height = 7 * scale + 2 * margin;
  const ink = COLORS[color] || COLORS.red;
  const rows = FONT[digit] || FONT[7];
  const raw = Buffer.alloc(height * (1 + width * 3), 255);
  for (let y = 0; y < height; y += 1) {
    const line = y * (1 + width * 3);
    raw[line] = 0;
    for (let x = 0; x < width; x += 1) {
      const col = Math.floor((x - margin) / scale);
      const row = Math.floor((y - margin) / scale);
      const on = x >= margin && y >= margin && rows[row]?.[col] === '1';
      if (on) raw.set(ink, line + 1 + x * 3);
    }
  }
  const header = Buffer.alloc(13);
  header.writeUInt32BE(width, 0);
  header.writeUInt32BE(height, 4);
  header.set([8, 2, 0, 0, 0], 8);
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk('IHDR', header),
    chunk('IDAT', zlib.deflateSync(raw)),
    chunk('IEND', Buffer.alloc(0)),
  ]);
}

// --- tools ------------------------------------------------------------------
const stringArg = (name) => ({
  type: 'object',
  properties: { [name]: { type: 'string' } },
  required: [name],
  additionalProperties: false,
});
const noArgs = { type: 'object', properties: {}, additionalProperties: false };

const TOOLS = {
  echo: {
    description: 'Returns the given text.',
    inputSchema: stringArg('text'),
    run: async (args) => {
      if (delay) await wait(delay);
      return text(`echo:${args.text}`);
    },
  },
  sleep: {
    description: 'Waits the given number of seconds, then returns.',
    inputSchema: {
      type: 'object',
      properties: { seconds: { type: 'number' } },
      required: ['seconds'],
      additionalProperties: false,
    },
    run: async (args) => {
      await wait(Number(args.seconds) * 1000);
      return text(`slept:${args.seconds}`);
    },
  },
  // Like sleep, but reports progress once a second with the request's
  // progressToken (notifications/progress).
  sleep_progress: {
    description: 'Waits the given number of seconds while reporting progress, then returns.',
    inputSchema: {
      type: 'object',
      properties: { seconds: { type: 'number' } },
      required: ['seconds'],
      additionalProperties: false,
    },
    run: async (args, meta) => {
      const total = Number(args.seconds);
      for (let second = 1; second <= total; second += 1) {
        await wait(1000);
        if (meta?.progressToken !== undefined) {
          send({
            jsonrpc: '2.0',
            method: 'notifications/progress',
            params: { progressToken: meta.progressToken, progress: second, total },
          });
        }
      }
      return text(`slept_with_progress:${args.seconds}`);
    },
  },
  typed: {
    description: 'Takes one whole number n and returns it.',
    inputSchema: {
      type: 'object',
      properties: { n: { type: 'integer' } },
      required: ['n'],
      additionalProperties: false,
    },
    run: async (args) => text(`typed:${JSON.stringify(args)}`),
  },
  // A tool-level failure: a normal result with isError: true.
  fail: {
    description: 'Always fails with a tool error.',
    inputSchema: noArgs,
    run: async () => ({ content: [{ type: 'text', text: 'Operation aborted' }], isError: true }),
  },
  // A protocol-level failure: a JSON-RPC error response.
  rpcfail: {
    description: 'Always fails with a protocol error.',
    inputSchema: noArgs,
    run: async () => {
      throw Object.assign(new Error('host refused this call'), { rpcCode: -32000 });
    },
  },
  secret: {
    description: 'Returns a fixed test word.',
    inputSchema: noArgs,
    run: async () => text('secret:walnut-93'),
  },
  picture: {
    description: 'Returns one test picture.',
    inputSchema: noArgs,
    run: async () => ({
      content: [{ type: 'image', data: digitPng().toString('base64'), mimeType: 'image/png' }],
    }),
  },
  add_tool: {
    description: 'Adds one more tool named late_echo to this server.',
    inputSchema: noArgs,
    run: async () => {
      if (!enabled.includes('late_echo')) enabled.push('late_echo');
      const before = listsServed;
      send({ jsonrpc: '2.0', method: 'notifications/tools/list_changed' });
      // --add-wait: answer only after the client has fetched the new list
      // (and a short pause), so the list is refreshed before the result.
      if (argv.includes('--add-wait')) {
        const deadline = Date.now() + 5000;
        while (listsServed === before && Date.now() < deadline) await wait(20);
        await wait(Number(option('add-wait-ms', '300')));
      }
      return text('added:late_echo');
    },
  },
  late_echo: {
    description: 'Returns the given text with a late: prefix.',
    inputSchema: stringArg('text'),
    run: async (args) => text(`late:${args.text}`),
  },
};

// --readonly marks every tool with the MCP annotation readOnlyHint: true;
// --readonly-only a,b marks only the named tools.
const readOnly = argv.includes('--readonly');
const readOnlyNames = option('readonly-only', '').split(',').filter(Boolean);
const listed = () =>
  enabled
    .filter((name) => TOOLS[name])
    .map((name) => ({
      name,
      description: TOOLS[name].description,
      inputSchema: TOOLS[name].inputSchema,
      ...(readOnly || readOnlyNames.includes(name) ? { annotations: { readOnlyHint: true } } : {}),
    }));

async function handle(msg) {
  const { id, method, params } = msg;
  const reply = (result) => send({ jsonrpc: '2.0', id, result });
  const fail = (code, message) => send({ jsonrpc: '2.0', id, error: { code, message } });
  if (method === 'initialize') {
    return reply({
      protocolVersion: params?.protocolVersion || '2025-06-18',
      capabilities: { tools: { listChanged: true } },
      serverInfo: { name: 'claude-measure', version: '1' },
    });
  }
  if (method === 'ping') return reply({});
  if (method === 'tools/list') {
    reply({ tools: listed() });
    listsServed += 1;
    return undefined;
  }
  if (method === 'tools/call') {
    const tool = enabled.includes(params?.name) ? TOOLS[params.name] : null;
    if (!tool) return fail(-32602, `Unknown tool: ${params?.name}`);
    try {
      return reply(await tool.run(params.arguments || {}, params._meta));
    } catch (error) {
      if (error.rpcCode) return fail(error.rpcCode, error.message);
      return reply({ content: [{ type: 'text', text: String(error) }], isError: true });
    }
  }
  if (id !== undefined) return fail(-32601, `Method not found: ${method}`);
  return undefined;
}

let pending = '';
process.stdin.setEncoding('utf8');
process.stdin.on('data', (data) => {
  pending += data;
  let end;
  while ((end = pending.indexOf('\n')) >= 0) {
    const line = pending.slice(0, end).trim();
    pending = pending.slice(end + 1);
    if (!line) continue;
    let msg;
    try {
      msg = JSON.parse(line);
    } catch {
      log('in', { unparsable: line.slice(0, 200) });
      continue;
    }
    log('in', msg);
    handle(msg);
  }
});
process.stdin.on('end', () => {
  log('note', { event: 'stdin end' });
  process.exit(0);
});
log('note', { event: 'start', pid: process.pid, tools: enabled, delay });
