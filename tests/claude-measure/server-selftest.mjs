// Checks the MCP test server by itself (no CLI, no model).
//   node tests/claude-measure/server-selftest.mjs
import { spawn } from 'node:child_process';
import { SERVER } from './lib.mjs';

const child = spawn(process.execPath, [SERVER, '--tools', 'echo,typed,picture,add_tool', '--digit', '4', '--color', 'blue'], {
  stdio: ['pipe', 'pipe', 'inherit'],
});
const replies = [];
let pending = '';
child.stdout.setEncoding('utf8');
child.stdout.on('data', (data) => {
  pending += data;
  let end;
  while ((end = pending.indexOf('\n')) >= 0) {
    replies.push(JSON.parse(pending.slice(0, end)));
    pending = pending.slice(end + 1);
  }
});
const send = (msg) => child.stdin.write(JSON.stringify(msg) + '\n');
send({ jsonrpc: '2.0', id: 1, method: 'initialize', params: { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'selftest', version: '0' } } });
send({ jsonrpc: '2.0', method: 'notifications/initialized' });
send({ jsonrpc: '2.0', id: 2, method: 'tools/list' });
send({ jsonrpc: '2.0', id: 3, method: 'tools/call', params: { name: 'echo', arguments: { text: 'a' } } });
send({ jsonrpc: '2.0', id: 4, method: 'tools/call', params: { name: 'picture', arguments: {} } });
send({ jsonrpc: '2.0', id: 5, method: 'tools/call', params: { name: 'add_tool', arguments: {} } });
send({ jsonrpc: '2.0', id: 6, method: 'tools/list' });
send({ jsonrpc: '2.0', id: 7, method: 'tools/call', params: { name: 'late_echo', arguments: { text: 'x' } } });
send({ jsonrpc: '2.0', id: 8, method: 'nope' });
setTimeout(() => child.stdin.end(), 500);
child.on('close', (code) => {
  const byId = (id) => replies.find((reply) => reply.id === id);
  const png = Buffer.from(byId(4).result.content[0].data, 'base64');
  const checks = {
    exit: code === 0,
    initialize: byId(1).result.capabilities.tools.listChanged === true,
    list: byId(2).result.tools.map((tool) => tool.name).join(',') === 'echo,typed,picture,add_tool',
    echo: byId(3).result.content[0].text === 'echo:a',
    pngSignature: png.subarray(1, 4).toString('latin1') === 'PNG',
    pngSize: `${png.readUInt32BE(16)}x${png.readUInt32BE(20)}, ${png.length} bytes`,
    listChanged: replies.some((reply) => reply.method === 'notifications/tools/list_changed'),
    listAfter: byId(6).result.tools.some((tool) => tool.name === 'late_echo'),
    late: byId(7).result.content[0].text === 'late:x',
    unknownMethod: byId(8).error.code === -32601,
  };
  console.log(checks);
  process.exit(Object.values(checks).every(Boolean) ? 0 : 1);
});
