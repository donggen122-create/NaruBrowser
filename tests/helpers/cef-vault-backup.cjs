'use strict';

// Independent v1 format writer, fixed public fixture data only.
const crypto = require('node:crypto');
const fs = require('node:fs');
const path = require('node:path');

module.exports = function writeVaultFixture(directory) {
  const header = Buffer.concat([Buffer.from('NARUVLT\x01','latin1'),crypto.randomBytes(16),crypto.randomBytes(12)]);
  const plain = [Buffer.from([2])];
  for (const [name, value] of [['백업 시험 항목','fixture-duplicate'],['이전한 항목','fixture-new']]) {
    const key = Buffer.from(name,'utf8'), data = Buffer.from(value,'utf16le');
    const lengths = Buffer.alloc(4);
    lengths.writeUInt16LE(key.length,0);
    lengths.writeUInt16LE(data.length,2);
    plain.push(lengths,key,data);
  }
  const rawKey = crypto.pbkdf2Sync(Buffer.from('naru-fixture-restore-only','utf16le'),header.subarray(8,24),600000,32,'sha256');
  const cipher = crypto.createCipheriv('aes-256-gcm',rawKey,header.subarray(24));
  cipher.setAAD(header);
  const bytes = Buffer.concat([header,cipher.update(Buffer.concat(plain)),cipher.final(),cipher.getAuthTag()]);
  fs.writeFileSync(path.join(directory,'fixture-restore.naruvault'),bytes,{flag:'wx'});
};
