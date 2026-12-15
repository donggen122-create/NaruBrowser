'use strict';

// path, pwd and Buffer of cef-host/repl/prelude.js (standalone utilities, no host calls).
//   node --test tests/cef-repl/prelude-file-utils.test.cjs
const test = require('node:test');
const assert = require('node:assert/strict');
const nodePath = require('node:path').posix;
const { createRepl } = require('./fake-host.cjs');

async function evalJson(code) {
  const host = createRepl({});
  const run = await host.exec('console.log(JSON.stringify(await (async () => { ' + code + ' })()));');
  assert.equal(run.error, null, run.error && run.error.message);
  return JSON.parse(run.out[0]);
}

test('pwd is the virtual session folder and path never shows an OS path', async () => {
  const out = await evalJson("return [pwd(), path.resolve(), path.resolve('a/../b'), path.sep, path.delimiter, path.relative(pwd(), 'tmp/x.png')];");
  assert.deepEqual(out, ['.', '.', 'b', '/', ':', 'tmp/x.png']);
});

test('path functions match Node posix on lexical cases', async () => {
  const inputs = ['', '.', '..', 'a', 'a/b', 'a/b/', './a/./b/..', '../a', 'a/../../b', '/', '/a/b', '/a/../..', 'dir/file.tar.gz', '.bashrc', 'a.', 'a/.hidden.txt', 'tmp/', 'attachments/report.pdf'];
  const got = await evalJson(`
    const inputs = ${JSON.stringify(inputs)};
    return inputs.map(p => [path.normalize(p), path.dirname(p), path.basename(p), path.basename(p, '.gz'), path.extname(p), path.isAbsolute(p), path.parse(p)]);
  `);
  inputs.forEach((p, i) => {
    assert.deepEqual(got[i], [nodePath.normalize(p), nodePath.dirname(p), nodePath.basename(p), nodePath.basename(p, '.gz'), nodePath.extname(p), nodePath.isAbsolute(p), nodePath.parse(p)], JSON.stringify(p));
  });
  const joins = [[], ['a'], ['a', 'b'], ['a/', '/b'], ['', 'a'], ['a', '..', '..', 'b'], ['/a', 'b', '../c'], ['..', 'x']];
  const joined = await evalJson(`return ${JSON.stringify(joins)}.map(args => path.join(...args));`);
  joins.forEach((args, i) => assert.equal(joined[i], nodePath.join(...args), JSON.stringify(args)));
});

test('resolve is relative to the session folder; relative and format behave like Node', async () => {
  const out = await evalJson(`return [
    path.resolve('a', 'b', '../c'), path.resolve('a', '/x', 'y'), path.resolve('..', 'z'),
    path.relative('a/b', 'a/c/d'), path.relative('a', 'a'), path.relative('a/b', 'a'), path.relative('.', 'x/y'),
    path.format({ dir: 'a/b', name: 'f', ext: 'txt' }), path.format({ root: '/', base: 'x' }), path.format({ base: 'only' }),
    path.format(path.parse('tmp/shot.png')),
  ];`);
  assert.deepEqual(out, ['a/c', '/x/y', '../z', '../c/d', '', '..', 'x/y', 'a/b/f.txt', '/x', 'only', 'tmp/shot.png']);
  const bad = await evalJson("const e = []; for (const f of [() => path.join(1), () => path.relative('..', 'a'), () => path.format(null)]) { try { f(); } catch (x) { e.push(x.name); } } return e;");
  assert.deepEqual(bad, ['TypeError', 'RangeError', 'TypeError']);
});

test('Buffer.from and toString round-trip utf8, base64, hex and latin1', async () => {
  const out = await evalJson(`
    const text = 'h\\u00e9llo \\u4e16\\u754c';
    const b = Buffer.from(text);
    return [
      b instanceof Uint8Array, Buffer.isBuffer(b), Buffer.isBuffer(new Uint8Array(1)), b.toString(), b.toString('utf8'),
      b.toString('base64'), b.toString('hex'), b.toString('base64url'),
      Buffer.from(b.toString('base64'), 'base64').toString(), Buffer.from(b.toString('hex'), 'hex').toString(),
      Buffer.from('aGk', 'base64').toString(), Buffer.from('aGk=\\n', 'base64').toString(), Buffer.from('_-8', 'base64').toString('hex'),
      Buffer.from('4a4B zz', 'hex').toString('hex'), Buffer.from('abc', 'hex').length,
      Buffer.from([1, 256, -1, 3.9]).toString('hex'), Buffer.from('\\u00ff', 'latin1').toString('hex'),
      Buffer.byteLength(text), Buffer.byteLength('aGk=', 'base64'), Buffer.byteLength(new Uint16Array(3)),
      Buffer.from(b).toString() === text, Buffer.from({ type: 'Buffer', data: [104, 105] }).toString(), JSON.stringify(Buffer.from('hi')),
    ];
  `);
  const text = 'héllo 世界';
  const ref = Buffer.from(text);
  assert.deepEqual(out, [
    true, true, false, text, text, ref.toString('base64'), ref.toString('hex'), ref.toString('base64url'),
    text, text, 'hi', 'hi', Buffer.from('_-8', 'base64').toString('hex'),
    '4a4b', 1, '01 00 ff 03'.replace(/ /g, ''), 'ff', ref.length, 2, 6, true, 'hi', '{"type":"Buffer","data":[104,105]}',
  ]);
});

test('alloc, concat, copy, fill and compare', async () => {
  const out = await evalJson(`
    const a = Buffer.alloc(4, 'ab'), c = Buffer.concat([Buffer.from('ab'), new Uint8Array([99]), Buffer.from('d')]);
    const t = Buffer.alloc(3);
    return [
      a.toString(), Buffer.alloc(2).toString('hex'), Buffer.alloc(3, 7).toString('hex'), c.toString(), Buffer.concat([c], 2).toString(),
      Buffer.concat([]).length, Buffer.concat([Buffer.from('ab')], 4).toString('hex'),
      c.copy(t, 1), t.toString('hex'), Buffer.compare(Buffer.from('a'), Buffer.from('b')), Buffer.from('a').equals(Buffer.from('a')),
      Buffer.alloc(5).fill('xy', 1, 4).toString('hex'), Buffer.isEncoding('UTF-8'), Buffer.isEncoding('utf-16'),
    ];
  `);
  assert.deepEqual(out, ['abab', '0000', '070707', 'abcd', 'ab', 0, '61620000', 2, '006162', -1, true, '0078797800'.slice(0, 10), true, false]);
});

test('views keep their offsets: subarray, slice, ArrayBuffer ranges and typed-array sources', async () => {
  const out = await evalJson(`
    const base = new Uint8Array([0, 104, 105, 33, 255]);
    const shared = Buffer.from(base.buffer, 1, 2);
    const copy = Buffer.from(base.subarray(1, 3));
    const sub = Buffer.from('hello world').subarray(6);
    const sliced = Buffer.from('hello').slice(1, 3);
    base[1] = 72;
    sliced[0] = 69;
    return [
      shared.toString(), shared.byteOffset, copy.toString(), sub.toString(), sub instanceof Buffer, sub.toString('utf8', 1, 3),
      Buffer.from('abcdef').toString('hex', 2, 4), sliced.toString(), Buffer.from(new Uint16Array([258, 3])).toString('hex'),
      Buffer.from(new DataView(base.buffer, 3, 2)).toString('hex'),
    ];
  `);
  assert.deepEqual(out, ['Hi', 1, 'hi', 'world', true, 'or', '6364', 'El', '0203', '21ff']);
});

test('Buffer is bounded by the session file size and rejects bad input', async () => {
  const out = await evalJson(`
    const errors = [];
    for (const f of [
      () => Buffer.alloc(1024 * 1024 + 1), () => Buffer.alloc(-1), () => Buffer.from(5), () => Buffer.from('x', 'utf-16'),
      () => Buffer.concat('x'), () => Buffer.concat([1]), () => Buffer.from('a'.repeat(1024 * 1024 + 1), 'latin1'),
      () => Buffer.from(new ArrayBuffer(4), 2, 9),
    ]) { try { f(); errors.push('none'); } catch (e) { errors.push(e.name); } }
    return [errors, Buffer.alloc(1024 * 1024).length];
  `);
  assert.deepEqual(out, [['RangeError', 'TypeError', 'TypeError', 'TypeError', 'TypeError', 'TypeError', 'RangeError', 'RangeError'], 1048576]);
});

test('Buffer content reaches fs.writeFile with the right byte range', async () => {
  let saved;
  const host = createRepl({ handlers: { 'fs.writeFile': a => { saved = a; return null; } } });
  const run = await host.exec("await fs.writeFile('tmp/b.bin', Buffer.from('xhiy').subarray(1, 3)); console.log(Buffer.from('hi'));");
  assert.equal(run.error, null);
  assert.deepEqual(saved, { path: 'tmp/b.bin', data: Buffer.from('hi').toString('base64') });
  assert.deepEqual(run.out, ['<Buffer 68 69>']);
});
