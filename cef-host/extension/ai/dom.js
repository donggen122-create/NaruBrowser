// Dynamic strings use textContent and setAttribute to avoid HTML parsing sinks.

function h(doc, tag, spec = {}, kids = []) {
  const el = doc.createElement(tag);
  if (spec.cls) el.className = spec.cls;
  if (spec.text !== undefined) el.textContent = spec.text;
  for (const [name, value] of Object.entries(spec.attrs || {})) el.setAttribute(name, value);
  for (const [name, value] of Object.entries(spec.props || {})) el[name] = value;
  for (const [name, fn] of Object.entries(spec.on || {})) el.addEventListener(name, fn);
  for (const kid of kids) el.appendChild(kid);
  return el;
}

function setText(el, text) { if (el.textContent !== text) el.textContent = text; }

// Makes `parent.children` equal `nodes` while moving as few nodes as possible (keeps focus).
function reconcile(parent, nodes) {
  nodes.forEach((node, index) => {
    if (parent.children[index] !== node) parent.insertBefore(node, parent.children[index] || null);
  });
  while (parent.children.length > nodes.length) parent.removeChild(parent.children[parent.children.length - 1]);
}

function option(doc, value, label) {
  const item = h(doc, "option", { text: label });
  item.value = value;
  return item;
}

function button(doc, label, onClick, cls = "small-button", role = "") {
  return h(doc, "button", { cls, text: label, attrs: { type: "button", ...(role ? { "data-role": role } : {}) }, on: { click: onClick } });
}

export { button, h, option, reconcile, setText };
