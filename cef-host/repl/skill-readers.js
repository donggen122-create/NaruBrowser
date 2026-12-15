// A host-supplied function in a separate Chromium isolated world of the main frame.
function (mode, script, token, index) {
  'use strict';
  const key = '__naruDeclaredPageReaders';
  if (mode === 'read') {
    const entry = globalThis[key]?.get(script);
    if (!entry || token !== entry.token) throw new Error('The document changed. Install the page script again.');
    return entry.read(index);
  }

  if (!globalThis[key]) Object.defineProperty(globalThis, key, { value: new Map() });
  const readers = globalThis[key];
  if (readers.has(script)) return readers.get(script).token;

  function visible(el) {
    return el.checkVisibility({ visibilityProperty: true, opacityProperty: true });
  }

  function textBudget() {
    let left = 32768;
    return {
      truncated: false,
      get remaining() { return left; },
      text(el) {
        const text = el.innerText.trim();
        const limit = Math.min(1024, left);
        const result = text.slice(0, limit);
        if (result.length < text.length) this.truncated = true;
        left -= result.length;
        return result;
      },
    };
  }

  function tableData(index) {
    const tables = document.getElementsByTagName('table');
    let position = 0;
    let selected;
    for (let i = 0; i < Math.min(tables.length, 1024); i++) {
      if (visible(tables[i]) && position++ === index) { selected = tables[i]; break; }
    }
    if (!selected) throw new Error('No visible table at that index in the first 1024 tables.');
    const budget = textBudget();
    const caption = selected.caption && visible(selected.caption) ? budget.text(selected.caption) : '';
    const rows = [];
    const collection = selected.rows;
    let i = 0;
    for (; i < Math.min(collection.length, 2048) && rows.length < 200 && budget.remaining; i++) {
      const row = collection[i];
      if (!visible(row)) continue;
      const cells = [];
      const columns = row.cells;
      let j = 0;
      for (; j < Math.min(columns.length, 256) && cells.length < 32 && budget.remaining; j++) {
        const cell = columns[j];
        if (visible(cell)) cells.push(budget.text(cell));
      }
      if (j < columns.length) budget.truncated = true;
      rows.push(cells);
    }
    return { caption, rows, truncated: budget.truncated || i < collection.length };
  }

  function documentOutline() {
    const budget = textBudget();
    const items = document.querySelectorAll('h1,h2,h3,h4,h5,h6');
    const headings = [];
    let i = 0;
    for (; i < Math.min(items.length, 2048) && headings.length < 200 && budget.remaining; i++) {
      if (visible(items[i])) headings.push({ level: Number(items[i].localName.slice(1)), text: budget.text(items[i]) });
    }
    return { headings, truncated: budget.truncated || i < items.length };
  }

  const nonce = Array.from(crypto.getRandomValues(new Uint32Array(4)), x => x.toString(16).padStart(8, '0')).join('');
  readers.set(script, { token: nonce, read: script === 'table-data' ? tableData : documentOutline });
  return nonce;
}
