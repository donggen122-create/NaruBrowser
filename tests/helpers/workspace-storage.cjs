'use strict';

const assert = require('node:assert/strict');
const { createHash } = require('node:crypto');
const fs = require('node:fs');
const path = require('node:path');

const MAX_BYTES = 32 * 1024 * 1024;
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;

function readBounded(file, root, maxBytes) {
  const resolved = fs.realpathSync(file);
  const relative = path.relative(root, resolved);
  assert(relative !== '..' && !relative.startsWith(`..${path.sep}`) && !path.isAbsolute(relative),
    'A saved workspace file resolves outside the AI directory');
  const info = fs.lstatSync(file);
  assert(info.isFile() && info.size > 0 && info.size <= maxBytes, 'Unsafe or oversized saved workspace file');
  const bytes = fs.readFileSync(resolved);
  assert.equal(bytes.length, info.size, 'Saved workspace file changed while reading');
  return bytes;
}

function readWorkspace(file) {
  const directory = path.dirname(file);
  const root = fs.realpathSync(directory);
  for (let attempt = 0; ; attempt += 1) {
    const bytes = readBounded(file, root, MAX_BYTES);
    const catalog = JSON.parse(bytes);
    if (catalog.version !== 3) return catalog;
    assert(Array.isArray(catalog.entries) && catalog.entries.length <= 5_000);
    let remaining = MAX_BYTES;
    try {
      const conversations = catalog.entries.map(entry => {
        assert(UUID.test(entry.id) && UUID.test(entry.revision), 'Invalid saved conversation identity');
        assert(Number.isSafeInteger(entry.bytes) && entry.bytes > 0 && entry.bytes <= remaining);
        remaining -= entry.bytes;
        const record = readBounded(path.join(directory, 'workspace-conversations', `${entry.id}-${entry.revision}.json`), root, entry.bytes);
        assert.equal(record.length, entry.bytes);
        assert.equal(createHash('sha256').update(record).digest('hex'), entry.sha256);
        const conversation = JSON.parse(record);
        assert.equal(conversation.id, entry.id);
        return conversation;
      });
      return { version: catalog.version, projects: catalog.projects, conversations, active_id: catalog.active_id };
    } catch (error) {
      // Native readers hold the workspace lock. This test reader can race with
      // a new catalog commit and the removal of the old conversation file.
      if (attempt >= 3 || error.code !== 'ENOENT' || bytes.equals(readBounded(file, root, MAX_BYTES))) throw error;
    }
  }
}

module.exports = { readWorkspace };
