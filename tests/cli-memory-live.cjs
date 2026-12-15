'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { spawnSync } = require('node:child_process');
const { test } = require('node:test');

test('bundled CLI reads visible profile memories, episodes and topics with the local model', () => {
  const exe = process.env.NARU_MEMORY_TEST_CLI || path.resolve(__dirname, '../target/cef/bundle/naru-cef/naru-cli.exe');
  const temp = fs.realpathSync(os.tmpdir());
  const root = fs.mkdtempSync(path.join(temp, 'naru-memory-cli-'));
  const profile = path.join(root, '시험 프로필');
  function run(args, status = 0, json = true) {
    const result = spawnSync(exe, ['--profile', profile, ...(json ? ['--json'] : []), ...args],
      { encoding:'utf8', windowsHide:true, timeout:15000 });
    assert.ifError(result.error);
    assert.equal(result.status, status, result.stderr || result.stdout);
    return status === 0 && json ? JSON.parse(result.stdout) : result.stdout;
  }
  const id = n => 'm_' + String(n).repeat(32);
  const item = (n, text, enabled = true) => ({ id:id(n), text, enabled, created_at_ms:1, updated_at_ms:n, source:{kind:'user'} });
  const save = (dir, name, data) => fs.writeFileSync(path.join(dir, name), JSON.stringify(data));
  try {
    assert.equal(run(['memory', 'list']).total, 0);
    assert.equal(fs.existsSync(profile), false);
    const named = run(['profiles','create','연구']).created;
    const ai = path.join(profile, 'naru', 'ai');
    const other = path.join(profile + '.profiles', named, 'naru', 'ai');
    for (const dir of [ai, other]) fs.mkdirSync(dir, {recursive:true});
    const body = '백업한 데이터를 복원하는 절차\n두 번째 줄';
    const data = { version:1, enabled:true, items:[item(1,body),item(2,'표시 중단',false)], trash:[] };
    save(ai, 'memory.json', data);
    save(other, 'memory.json', {...data, items:[item(3,'휴대전화 액정이 깨졌을 때 화면 수리하는 방법')]});
    const episode = { conversation_id:'chat',run_id:'run',row_id:1,row_at:1,at_ms:Date.now(),
      facts:[{id:'a',text:'산책할 때 물을 마신다'},{id:'b',text:'오후에는 보리차를 마신다'}] };
    save(ai, 'episodic-memory.json', {version:1,enabled:false,retention_days:30,runs:[episode]});
    save(ai, 'dreams.json', {version:1,automatic:false,last_run_ms:0,last_input:'',history:[],
      topics:{'음료':{topic:'음료',text:'오후에는 물이나 보리차를 마신다',source_ids:['a','b']}}});
    const rows = run(['memory','list']);
    assert.equal(rows.total, 4);
    assert.deepEqual(rows.items.map(row => row.kind), ['memory','episode','episode','topic']);
    assert.deepEqual(run(['memory','list','--offset','1','--limit','2']).items, rows.items.slice(1, 3));
    for (const row of rows.items) {
      assert.deepEqual(run(['memory','show',row.kind,row.id]).item, row);
    }
    assert.equal(run(['memory','show','memory',id(1)], 0, false).trimEnd(), body);
    const hit = run(['memory','search','백업 데이터는 어떻게 복구해?', '--limit','1']);
    assert.equal(hit.hits[0].id, id(1));
    assert.ok(hit.hits[0].score > 0);
    const messages = [
      {id:1,method:'initialize',params:{protocolVersion:'2025-06-18',capabilities:{},clientInfo:{name:'fixture',version:'1'}}},
      {method:'notifications/initialized'},
      {id:2,method:'tools/call',params:{name:'memory_search',arguments:{query:'백업 데이터는 어떻게 복구해?',limit:1}}},
    ].map(msg => JSON.stringify({jsonrpc:'2.0',...msg})).join('\n') + '\n';
    const mcp = spawnSync(exe, ['--profile',profile,'mcp'], {input:messages,encoding:'utf8',windowsHide:true,timeout:15000});
    assert.ifError(mcp.error);
    assert.equal(mcp.status, 0);
    const reply = mcp.stdout.trim().split(/\r?\n/).map(line => JSON.parse(line)).find(line => line.id === 2);
    assert.equal(reply.result.isError, false);
    assert.deepEqual(JSON.parse(reply.result.content[0].text).hits, hit.hits);
    const cross = run(['memory','--profile-id',named,'search','핸드폰 액정이 부서졌을 때 고치는 방법','--limit','1']);
    assert.equal(cross.profile_id, named);
    assert.equal(cross.hits[0].id, id(3));
    for (const [kind, file] of [['memory','memory.json'],['episode','episodic-memory.json'],['topic','dreams.json']]) {
      assert.equal(fs.realpathSync(run(['memory','path',kind]).path), fs.realpathSync(path.join(ai, file)));
    }
    run(['memory','show','memory',id(2)], 1);
    run(['memory','--profile-id',named,'show','memory',id(1)], 1);
    run(['memory','search','검색','--limit','11'], 2);
    run(['memory','--profile-id','../other','list'], 2);
    assert.deepEqual(JSON.parse(fs.readFileSync(path.join(ai,'memory.json'))), data);
    save(ai, 'memory.json', {...data, enabled:false});
    assert.deepEqual(run(['memory','list']).items, []);
    run(['memory','show','topic','음료'], 1);
    fs.writeFileSync(path.join(ai,'memory.json'), '{');
    run(['memory','list'], 1);
    assert.equal(fs.readFileSync(path.join(ai,'memory.json'), 'utf8'), '{');
  } finally {
    assert.equal(path.dirname(fs.realpathSync(root)), temp);
    assert.ok(path.basename(root).startsWith('naru-memory-cli-'));
    fs.rmSync(root, {recursive:true, force:true});
  }
});
