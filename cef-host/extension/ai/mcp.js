import { button, h, option, reconcile, setText } from "./dom.js";
import {
  MCP,
  MCP_PRESETS,
  MCP_SHAPE,
  MCP_TEXT,
  MCP_WARNING,
  filterMcpName,
  isSafeAuthUrl,
  mcpMenuItems,
  mcpNameProblem,
  mcpPresetMatches,
  mcpStatusDot,
  mcpUrlProblem,
  parseCommandLine,
  parseNameValueLines,
  relativeTime,
  uniqueMcpName,
} from "./mcp-state.js";
import { arr, str } from "./shared.js";

function mcpView(doc, ctrl, opts = {}) {
  const win = opts.win || globalThis;
  const settings = opts.settings === true;
  const ui = opts.ui;
  const now = typeof opts.now === "function" ? opts.now : () => Date.now();
  const flows = new Map(); // name -> OAuth popup flow
  const entries = new Map(); // name -> row
  const presetPrep = new Set(); // preset ids being saved/enabled before their flow starts
  const busy = new Map(); // name -> running command count (enable, test, refresh, connect)
  const toastTimers = new Set();
  let disposed = false;
  let openMenu = null;
  let latest = ctrl.snapshot().ai.mcp;

  const show = (target, text) => { setText(target, text || ""); target.hidden = !text; };
  const el = (tag, cls, role, text) => h(doc, tag, { cls, text, attrs: role ? { "data-role": role } : {} });
  const servers = () => latest.servers;
  const find = (name) => servers().find((s) => s.name === name) || null;
  async function call(command, cleanup = false) {
    if (disposed && !cleanup) return { ok: false };
    let reply;
    try { reply = await ctrl.send(command); } catch { reply = null; }
    return reply && typeof reply === "object" ? reply : { ok: false };
  }
  const connectionOf = (reply) => {
    const c = reply && reply.connection && typeof reply.connection === "object" ? reply.connection : null;
    if (!c) return null;
    return { status: c.status, auth_status: c.auth_status, message: nullableString(c.message), authorization_url: nullableString(reply.authorization_url || c.authorization_url) };
  };
  const nullableString = (value) => (typeof value === "string" && value !== "" ? value : null);
  const bump = (name, by) => { const next = (busy.get(name) || 0) + by; if (next <= 0) busy.delete(name); else busy.set(name, next); };
  async function withBusy(name, task) {
    bump(name, 1); paint();
    try { return await task(); } finally { bump(name, -1); paint(); }
  }
  const paint = () => render(ctrl.snapshot());

  // ---- toasts ----
  const toasts = h(doc, "ul", { cls: "mcp-toasts", attrs: { role: "status", "aria-live": "polite", "data-role": "mcp-toasts" } });
  function toast(text, tone = "info") {
    if (disposed) return;
    const message = text || MCP_TEXT.saveOrConnect;
    const item = h(doc, "li", { cls: `mcp-toast is-${tone}`, attrs: { "data-role": "mcp-toast", "data-tone": tone } });
    const body = el("span", "mcp-toast-text", "mcp-toast-text", message);
    const attached = () => item.parentNode === toasts || item.parent === toasts;
    const dismiss = () => { if (attached()) toasts.removeChild(item); };
    const close = button(doc, "닫기", dismiss, "text-button", "mcp-toast-close");
    item.appendChild(body); item.appendChild(close);
    toasts.appendChild(item);
    while (toasts.children.length > 4) toasts.removeChild(toasts.children[0]);
    if (typeof win.setTimeout === "function") {
      const timer = win.setTimeout(() => { toastTimers.delete(timer); dismiss(); }, 8000);
      toastTimers.add(timer);
    }
  }

  // ---- OAuth popup flow ----
  function closePopup(flow) {
    try { if (flow.popup && !flow.popup.closed && typeof flow.popup.close === "function") flow.popup.close(); } catch { /* the window may already be gone */ }
  }
  function stopFlow(flow) {
    flow.done = true;
    if (flow.timer !== null && typeof win.clearTimeout === "function") win.clearTimeout(flow.timer);
    flow.timer = null;
    if (flows.get(flow.name) === flow) flows.delete(flow.name);
  }
  function succeed(flow) { closePopup(flow); stopFlow(flow); paint(); }
  const errorText = (reply, fallback) => (!settings && reply.error) || fallback;
  // A flow that did not reach "connected": cancel the core's flow (unless it already ended), delete a server this flow
  // just created, tell the user.
  async function fail(flow, text, { cancel = true } = {}) {
    closePopup(flow); stopFlow(flow);
    const name = flow.name;
    if (cancel && !(await call({ type: "ai_mcp_cancel", name })).ok) toast(MCP_TEXT.cancelFail(name), "error");
    if (flow.created) {
      const reply = await call({ type: "ai_mcp_delete", name });
      if (!reply.ok) toast(MCP_TEXT.presetClean(name), "error");
      else if (reply.credential_error) toast(reply.credential_error, "error");
    }
    toast(text, "error");
    paint();
  }
  function schedule(flow) {
    if (typeof win.setTimeout !== "function" || flow.done) return;
    flow.timer = win.setTimeout(() => { flow.timer = null; tick(flow); }, 1000);
  }
  function tick(flow) {
    if (flow.done) return;
    let closed = false;
    try { closed = !flow.popup || flow.popup.closed === true; } catch { closed = true; }
    if (closed) { onPopupClosed(flow); return; }
    schedule(flow);
  }
  async function onPopupClosed(flow) {
    const name = flow.name;
    const known = find(name);
    if (known && known.connection.status === "connected") { succeed(flow); return; }
    stopFlow(flow);
    const reply = await call({ type: "ai_mcp_cancel", name }, true);
    const after = connectionOf(reply);
    const status = after ? after.status : (find(name) || { connection: {} }).connection.status;
    if (status === "connected") { paint(); return; }
    if (!reply.ok) toast(MCP_TEXT.cancelFail(name), "error");
    if (flow.created && (!disposed || reply.ok)) {
      const gone = await call({ type: "ai_mcp_delete", name }, true);
      if (!gone.ok) toast(MCP_TEXT.presetClean(name), "error");
      else if (gone.credential_error) toast(gone.credential_error, "error");
    }
    paint();
  }
  function openPopup(flow, url) {
    if (!isSafeAuthUrl(url)) { fail(flow, MCP_TEXT.unsafeAuthUrl); return; }
    let popup = null;
    try { popup = typeof win.open === "function" ? win.open(url, "_blank", "popup,width=720,height=800") : null; } catch { popup = null; }
    if (!popup) { fail(flow, MCP_TEXT.authStart); return; }
    flow.popup = popup;
    flow.waitingUrl = false;
    schedule(flow);
    paint();
  }
  // Decide what a connection result means for a flow that has its connect reply.
  function settle(flow, conn) {
    if (flow.done || flow.popup) return;
    if (!conn) { flow.waitingUrl = true; return; }
    if (conn.status === "connected") { succeed(flow); return; }
    if (conn.status === "connecting") {
      if (conn.authorization_url) openPopup(flow, conn.authorization_url); else flow.waitingUrl = true;
      return;
    }
    fail(flow, MCP_TEXT.connectFail(flow.name, !settings && conn.message), { cancel: false });
  }
  // State pushes (render) move a replied flow along: late authorization_url, success, or an ended flow.
  function watchFlows() {
    for (const flow of [...flows.values()]) {
      if (flow.done || !flow.replied) continue;
      const server = find(flow.name);
      if (!server) { if (flow.seen && flow.popup) { closePopup(flow); stopFlow(flow); } continue; }
      flow.seen = true;
      const c = server.connection;
      if (!flow.popup) { if (flow.waitingUrl) settle(flow, c); continue; }
      if (c.status === "connected") { succeed(flow); continue; }
      if (c.status === "connecting") { flow.seenConnecting = true; continue; }
      if (flow.seenConnecting) fail(flow, MCP_TEXT.connectFail(flow.name, !settings && c.message), { cancel: false });
    }
  }
  async function connectFlow(name, { created = false, presetId = null } = {}) {
    if (disposed) return;
    const old = flows.get(name);
    if (old) { closePopup(old); stopFlow(old); }
    const flow = { name, created, preset: presetId !== null, presetId, popup: null, timer: null, done: false, replied: false, waitingUrl: false, seenConnecting: false };
    flows.set(name, flow);
    paint();
    const reply = await call({ type: "ai_mcp_connect", name });
    if (disposed) {
      if (reply.ok && connectionOf(reply)?.status !== "connected") await onPopupClosed(flow);
      return;
    }
    if (flow.done) return;
    flow.replied = true;
    if (!reply.ok) { await fail(flow, flow.preset ? MCP_TEXT.connectFail(name, !settings && reply.error) : errorText(reply, MCP_TEXT.authStart), { cancel: false }); return; }
    const known = find(name);
    settle(flow, connectionOf(reply) || (known ? known.connection : null));
    paint();
  }
  const flowBusy = (name) => { const f = flows.get(name); return !!f && !f.done; };

  // ---- rows ----
  const info = el("div", "notice mcp-info-box", "mcp-info-box");
  info.appendChild(el("strong", "mcp-info-title", "mcp-info-title", "MCP가 필요 없을 수도 있습니다"));
  info.appendChild(el("p", "mcp-info-text", "mcp-info-text", "나루는 MCP 없이도 웹사이트를 다룰 수 있습니다. 데스크톱 앱을 다루거나 작업을 더 빠르게 하고 싶을 때만 연결하세요."));
  const stateError = h(doc, "p", { cls: "notice is-error", attrs: { role: "alert", "data-role": "mcp-error" } });
  stateError.hidden = true;
  const listClass = settings ? "mcp-server-list ui-settings-card" : "mcp-server-list";
  const rowClass = settings ? "mcp-server-row ui-settings-row" : "mcp-server-row";
  const list = h(doc, "ul", { cls: listClass, attrs: { "data-role": "mcp-list" } });

  function closeMenu() { if (openMenu !== null) { openMenu = null; paint(); } }
  function makeEntry(name) {
    const entry = { name, menuItems: [] };
    entry.icon = el("span", "mcp-icon", "mcp-icon");
    entry.icon.setAttribute("aria-hidden", "true");
    entry.title = el("strong", "mcp-name", "mcp-name");
    entry.dot = el("span", "mcp-dot", "mcp-status-dot");
    entry.desc = settings ? null : el("p", "mcp-desc", "mcp-desc");
    entry.progress = h(doc, "span", { cls: "mcp-progress", attrs: { role: "progressbar", "aria-label": "처리 중", "data-role": "mcp-progress" } });
    if (settings && ui?.createSwitch) entry.switch = ui.createSwitch(doc, {
      label: `${name} 사용`,
      onChange: async (enabled) => {
        const reply = await withBusy(name, () => call({ type: "ai_mcp_enable", name, enabled }));
        if (!reply.ok) throw new Error(errorText(reply, MCP_TEXT.enable));
        return typeof reply.enabled === "boolean" ? reply.enabled : (find(name)?.enabled ?? enabled);
      },
      onError: (error) => { if (error) toast(error.message, "error"); },
    });
    entry.toggle = entry.switch?.el || h(doc, "input", { attrs: { type: "checkbox", role: "switch" } });
    entry.toggle.setAttribute("data-role", "mcp-enable");
    if (!entry.switch) entry.toggle.addEventListener("change", () => onToggle(entry));
    entry.menuButton = h(doc, "button", { cls: "mcp-menu-button", text: "⋮", attrs: { type: "button", "aria-haspopup": "menu", "aria-expanded": "false", "data-role": "mcp-menu-button" } });
    entry.menuButton.addEventListener("click", (event) => { event.mcpKeep = true; openMenu = openMenu === name ? null : name; paint(); });
    entry.menu = h(doc, "div", { cls: "mcp-menu", attrs: { role: "menu", "data-role": "mcp-menu" } });
    entry.menu.addEventListener("click", (event) => { event.mcpKeep = true; });
    entry.menu.hidden = true;
    const titleLine = h(doc, "div", { cls: "mcp-title-line" }, [entry.title, entry.dot]);
    const main = h(doc, "div", { cls: "mcp-main" }, entry.desc ? [titleLine, entry.desc] : [titleLine]);
    const tail = h(doc, "div", { cls: "mcp-tail" }, [entry.progress, h(doc, "label", { cls: "mcp-switch" }, [entry.toggle]), entry.menuButton, entry.menu]);
    entry.row = h(doc, "li", { cls: rowClass }, [entry.icon, main, tail]);
    return entry;
  }
  function paintEntry(entry, server) {
    const name = server.name;
    const t = server.transport;
    const http = t.kind === "streamable-http";
    if (entry.switch) {
      if (entry.server?.enabled !== server.enabled) entry.switch.setValue(server.enabled);
    } else entry.toggle.checked = server.enabled;
    entry.server = server;
    entry.row.setAttribute("data-name", name);
    entry.row.setAttribute("data-status", server.connection.status);
    entry.row.setAttribute("data-enabled", String(server.enabled));
    setText(entry.icon, name.slice(0, 1).toUpperCase());
    setText(entry.title, name);
    entry.toggle.setAttribute("aria-label", `${name} 사용`);
    const dot = mcpStatusDot(server);
    entry.dot.hidden = !dot;
    if (dot) {
      entry.dot.className = `mcp-dot is-${dot.tone}`;
      entry.dot.setAttribute("title", dot.label);
      entry.dot.setAttribute("aria-label", dot.label);
      entry.dot.setAttribute("data-tone", dot.tone);
    }
    const c = server.connection;
    const endpoint = http ? t.url : t.command_line;
    const requiredNote = c.status === "connected" && c.auth_status === "required" ? (c.message || "도구를 실행하려면 인증이 필요합니다.") : c.message;
    if (entry.desc) setText(entry.desc, `도구 ${server.tools_cached}개 저장됨 · ${requiredNote || endpoint.trim() || "엔드포인트가 설정되지 않았습니다"}`);
    entry.progress.hidden = !(c.status === "connecting" || busy.has(name) || flowBusy(name));
    const open = openMenu === name;
    entry.menuButton.setAttribute("aria-expanded", String(open));
    entry.menuButton.setAttribute("aria-label", `${name} 메뉴`);
    entry.menu.hidden = !open;
    if (open) {
      const buttons = mcpMenuItems(server, settings).map((item) => {
        const b = h(doc, "button", { cls: `mcp-menu-item${item.danger ? " is-danger" : ""}`, text: item.label, attrs: { type: "button", role: "menuitem", "data-role": "mcp-menu-item", "data-action": item.action } });
        b.disabled = item.disabled === true;
        b.addEventListener("click", async (event) => {
          event.mcpKeep = true; openMenu = null; paint();
          if (settings) entry.menuButton.focus();
          await runAction(server.name, item.action);
        });
        return b;
      });
      reconcile(entry.menu, buttons);
    } else reconcile(entry.menu, []);
  }

  async function onToggle(entry) {
    const name = entry.name;
    const enabled = entry.toggle.checked;
    const reply = await withBusy(name, () => call({ type: "ai_mcp_enable", name, enabled }));
    if (!reply.ok) toast(errorText(reply, MCP_TEXT.enable), "error");
    paint();
  }

  async function runAction(name, action) {
    if (disposed) return;
    const server = find(name);
    if (!server) return;
    if (action === "connect" || action === "reconnect" || action === "retry" || action === "authorize") { await connectFlow(name); return; }
    if (action === "cancel") {
      const flow = flows.get(name);
      if (flow) { closePopup(flow); stopFlow(flow); }
      const reply = await withBusy(name, () => call({ type: "ai_mcp_cancel", name }));
      if (!reply.ok) toast(MCP_TEXT.cancelFail(name), "error");
      return;
    }
    if (action === "edit") { await openForm({ kind: "edit", name }); return; }
    if (action === "tools") { await openTools(name); return; }
    if (action === "refresh") {
      const reply = await withBusy(name, () => call({ type: "ai_mcp_refresh", name }));
      if (!reply.ok) toast(errorText(reply, MCP_TEXT.refreshFail(name)), "error");
      return;
    }
    if (action === "test") { await testConnection(name); return; }
    if (action === "disconnect" || action === "delete") openConfirm(name, action);
  }

  async function testConnection(name) {
    await withBusy(name, async () => {
      const got = await call({ type: "ai_mcp_server_get", name });
      if (!got.ok || !got.server) { toast(errorText(got, MCP_TEXT.load), "error"); return; }
      const reply = await call({ type: "ai_mcp_test", name, server: got.server });
      toast(reply.ok ? MCP_TEXT.testOk(name) : MCP_TEXT.connectFail(name, !settings && reply.error), reply.ok ? "info" : "error");
    });
  }

  // ---- dialogs ----
  const backdrop = (role) => {
    const native = settings && typeof win.HTMLDialogElement?.prototype.showModal === "function";
    const b = h(doc, native ? "dialog" : "div", { cls: native ? "mcp-dialog settings-dialog" : "mcp-dialog-backdrop", attrs: { "data-role": role } });
    b.hidden = true;
    return b;
  };
  function dialogContents(target, labelRole, children) {
    const dialog = typeof target.showModal === "function" ? target : target.appendChild(h(doc, "div", { cls: "mcp-dialog" }));
    dialog.setAttribute("role", "dialog");
    dialog.setAttribute("aria-modal", "true");
    dialog.setAttribute("aria-labelledby", labelRole);
    for (const child of children) dialog.appendChild(child);
  }
  const shownDialog = new Map();
  function showDialog(target, focus) {
    target.hidden = false;
    if (!settings) return;
    shownDialog.set(target, doc.activeElement);
    target.showModal?.();
    focus.focus();
  }
  function hideDialog(target) {
    if (target.open) target.close();
    target.hidden = true;
    const trigger = shownDialog.get(target);
    shownDialog.delete(target);
    if (!disposed && trigger?.isConnected !== false) trigger?.focus();
  }
  function bindDialog(target, title, close) {
    title.setAttribute("id", title.getAttribute("data-role"));
    target.addEventListener("cancel", (event) => { event.preventDefault(); close(); });
  }

  // -- confirm (disconnect / delete) --
  const confirmBackdrop = backdrop("mcp-confirm");
  const confirmTitle = el("h3", "mcp-dialog-title", "mcp-confirm-title");
  const confirmText = el("p", "muted", "mcp-confirm-text");
  let confirming = null;
  const confirmNo = button(doc, "취소", () => closeConfirm(), "small-button", "mcp-confirm-cancel");
  const confirmYes = button(doc, "", () => doConfirm(), "small-button is-danger", "mcp-confirm-yes");
  dialogContents(confirmBackdrop, "mcp-confirm-title", [confirmTitle, confirmText, h(doc, "div", { cls: "row-actions mcp-dialog-actions" }, [confirmNo, confirmYes])]);
  bindDialog(confirmBackdrop, confirmTitle, closeConfirm);
  function openConfirm(name, action) {
    confirming = { name, action };
    const word = action === "disconnect" ? (settings ? "연결 해제" : "연결 끊기") : (settings ? "삭제" : "지우기");
    setText(confirmTitle, settings ? `${name} · ${word}` : action === "disconnect" ? `${name}의 연결을 끊을까요?` : `${name}을(를) 지울까요?`);
    setText(confirmText, "새 브라우저 세션부터 이 MCP 서버의 연결을 끊고 목록에서 제거합니다.");
    setText(confirmYes, word);
    showDialog(confirmBackdrop, confirmNo);
  }
  function closeConfirm() { confirming = null; hideDialog(confirmBackdrop); }
  async function doConfirm() {
    if (!confirming) return;
    const { name } = confirming;
    closeConfirm();
    const flow = flows.get(name);
    if (flow) { closePopup(flow); stopFlow(flow); }
    const reply = await withBusy(name, () => call({ type: "ai_mcp_delete", name }));
    if (!reply.ok) toast(errorText(reply, MCP_TEXT.delete), "error");
    else if (reply.credential_error) toast(reply.credential_error, "error");
  }

  // -- tools --
  const toolsBackdrop = backdrop("mcp-tools-dialog");
  const toolsTitle = el("h3", "mcp-dialog-title", "mcp-tools-title");
  const toolsSub = el("p", "muted", "mcp-tools-sub");
  const toolsEmpty = el("p", "muted", "mcp-tools-empty");
  const toolsList = h(doc, "ul", { cls: "mcp-tool-list", attrs: { "data-role": "mcp-tool-list" } });
  const toolsClose = button(doc, "닫기", () => hideDialog(toolsBackdrop), "small-button", "mcp-tools-close");
  dialogContents(toolsBackdrop, "mcp-tools-title", [toolsTitle, toolsSub, toolsEmpty, toolsList, h(doc, "div", { cls: "row-actions mcp-dialog-actions" }, [toolsClose])]);
  bindDialog(toolsBackdrop, toolsTitle, () => hideDialog(toolsBackdrop));
  async function openTools(name) {
    const reply = await withBusy(name, () => call({ type: "ai_mcp_tools", name }));
    if (disposed) return;
    if (!reply.ok) { toast(errorText(reply, MCP_TEXT.tools), "error"); return; }
    const tools = arr(reply.tools).filter((tool) => tool && typeof tool === "object" && typeof tool.name === "string" && tool.name !== "");
    const refreshed = typeof reply.refreshed_at_ms === "number" ? reply.refreshed_at_ms : null;
    setText(toolsTitle, `${name} 도구`);
    setText(toolsSub, `저장된 도구 ${tools.length}개 · 마지막 업데이트 ${relativeTime(refreshed, now())}`);
    setText(toolsEmpty, refreshed === null ? "저장된 도구가 없습니다. 이 서버를 켜거나 연결한 뒤 도구를 새로 고치세요." : "도구가 0개입니다.");
    toolsEmpty.hidden = tools.length > 0;
    reconcile(toolsList, tools.map((tool) => toolItem(tool)));
    showDialog(toolsBackdrop, toolsClose);
  }
  function toolItem(tool) {
    const description = str(tool.description).trim();
    const text = el("p", "mcp-tool-description muted", "mcp-tool-description", description || "설명이 없습니다.");
    text.hidden = true;
    const toggle = button(doc, "설명 보기", () => { text.hidden = !text.hidden; setText(toggle, text.hidden ? "설명 보기" : "설명 접기"); toggle.setAttribute("aria-expanded", String(!text.hidden)); }, "text-button", "mcp-tool-toggle");
    toggle.setAttribute("aria-expanded", "false");
    const nameEl = el("code", "mcp-tool-name", "mcp-tool-name", tool.name);
    nameEl.setAttribute("dir", "auto");
    return h(doc, "li", { cls: "mcp-tool", attrs: { "data-role": "mcp-tool" } }, [h(doc, "div", { cls: "mcp-tool-head" }, [nameEl, toggle]), text]);
  }

  // -- create / edit --
  const formBackdrop = backdrop("mcp-form-dialog");
  const formTitle = el("h3", "mcp-dialog-title", "mcp-form-title");
  const input = (role, label, placeholder, max, type = "text") => h(doc, "input", { attrs: { type, "aria-label": label, "data-role": role, autocomplete: "off", spellcheck: "false", ...(max ? { maxlength: String(max) } : {}), ...(placeholder ? { placeholder } : {}) } });
  const area = (role, label, placeholder) => h(doc, "textarea", { cls: "memory-input", attrs: {
    rows: "3", "aria-label": label, "data-role": role, autocomplete: "off", spellcheck: "false", placeholder,
  } });
  const field = (label, control, hint) => h(doc, "label", { cls: "skill-field" }, [h(doc, "span", { text: label }), control, ...(hint ? [hint] : [])]);
  // Both secret maps use the same settings flag as their callers.
  /** @typedef {Extract<ReturnType<typeof secretMap>, { setLegacyValue: (value: string) => void }>} LegacySecretMap */
  /** @typedef {Extract<ReturnType<typeof secretMap>, { clearValues: () => void }>} SettingsSecretMap */
  function secretMap(role, label, placeholder, format, hint) {
    if (!settings) {
      const control = area(role, label, placeholder);
      control.addEventListener("input", () => touched());
      return {
        el: field(label, control, hint), reset() { control.value = ""; },
        setLegacyValue(value) { control.value = value; },
        setDisabled(disabled) { control.disabled = disabled; },
        read() { return parseNameValueLines(control.value, format); },
      };
    }
    const rows = [];
    const list = el("div", "mcp-panel");
    const add = button(doc, "+", () => { appendRow().key.focus(); touched(); }, "small-button");
    add.setAttribute("aria-label", `${label} 추가`);
    const group = h(doc, "div", { cls: "skill-field", attrs: { role: "group", "aria-label": label, "data-role": role } },
      [el("span", "", "", label), list, add, ...(hint ? [hint] : [])]);
    function appendRow(name = "") {
      const key = input(`${role}-name`, `${label} 이름`, "", 0);
      const value = input(`${role}-value`, `${label} 값`, "", 0, "password");
      value.setAttribute("autocomplete", "new-password");
      const remove = button(doc, "삭제", () => {
        value.value = "";
        rows.splice(rows.indexOf(row), 1);
        list.removeChild(row.el);
        add.focus();
        touched();
      }, "small-button");
      remove.setAttribute("aria-label", `${label} 삭제`);
      key.value = name;
      for (const control of [key, value]) control.addEventListener("input", () => touched());
      const row = { key, value, remove, el: h(doc, "div", { cls: "row-actions" }, [key, value, remove]) };
      rows.push(row);
      list.appendChild(row.el);
      return row;
    }
    return {
      el: group,
      reset(values = {}) {
        for (const row of rows.splice(0)) { row.value.value = ""; list.removeChild(row.el); }
        const names = Object.keys(values || {});
        for (const name of names.length ? names : [""]) appendRow(name);
      },
      clearValues() { for (const row of rows) row.value.value = ""; },
      setDisabled(disabled) {
        add.disabled = disabled;
        for (const row of rows) row.key.disabled = row.value.disabled = row.remove.disabled = disabled;
      },
      read(existing = {}) {
        if (rows.some(({ key }) => key.value.includes("="))) return { error: "이름에 =을 넣을 수 없습니다.", values: {} };
        const lines = rows.filter(({ key, value }) => key.value.trim() || value.value).map(({ key, value }) => `${key.value}=${value.value}`);
        const result = parseNameValueLines(lines.join("\n"), format);
        if (!result.error) {
          for (const name of Object.keys(result.values)) {
            if (result.values[name] === "" && Object.hasOwn(existing, name)) result.values[name] = existing[name];
          }
        }
        return result;
      },
    };
  }
  const fKind = h(doc, "select", { attrs: { "aria-label": "전송 방식", "data-role": "mcp-form-kind" } }, [option(doc, "streamable-http", "Streamable HTTP"), option(doc, "stdio", "로컬 stdio")]);
  fKind.value = "streamable-http";
  const fName = input("mcp-form-name", "이름", "예: Granola", MCP.name);
  const fCommand = input("mcp-form-command", "명령", "npx -y @example/mcp-server");
  const envLabel = settings ? "환경 변수" : "Env";
  const fEnv = secretMap("mcp-form-env", envLabel, "TOKEN=value", "env", el("span", "muted mcp-hint", "mcp-form-stdio-warning", MCP_WARNING));
  const fUrl = input("mcp-form-url", "URL", "https://mcp.example.com/mcp");
  const fAuth = h(doc, "select", { attrs: { "aria-label": "인증", "data-role": "mcp-form-auth" } }, [option(doc, "auto", "자동 (기본)"), option(doc, "none", "인증 없음"), option(doc, "headers", "요청 헤더")]);
  fAuth.value = "auto";
  const headersLabel = settings ? "요청 헤더" : "Headers";
  const clientIdLabel = settings ? "클라이언트 ID" : "Client ID";
  const clientSecretLabel = settings ? "클라이언트 시크릿" : "Client Secret";
  const fHeaders = secretMap("mcp-form-headers", headersLabel, "Authorization=Bearer token", "header");
  const fClientId = input("mcp-form-client-id", clientIdLabel, "");
  const fClientSecret = input("mcp-form-client-secret", clientSecretLabel, "", 0, "password");
  fClientSecret.setAttribute("autocomplete", "new-password");
  const advancedToggle = button(doc, "고급 설정", () => { advancedOpen = !advancedOpen; syncForm(); }, "text-button", "mcp-form-advanced-toggle");
  const advancedBox = h(doc, "div", { cls: "mcp-advanced", attrs: { "data-role": "mcp-form-advanced" } }, [field(clientIdLabel, fClientId), field(clientSecretLabel, fClientSecret)]);
  const stdioPanel = h(doc, "div", { cls: "mcp-panel", attrs: { "data-role": "mcp-form-stdio" } }, [
    field("명령", fCommand), fEnv.el,
  ]);
  const httpPanel = h(doc, "div", { cls: "mcp-panel", attrs: { "data-role": "mcp-form-http" } }, [
    field("URL", fUrl), field("인증", fAuth), h(doc, "div", { attrs: { "data-role": "mcp-form-headers-field" } }, [fHeaders.el]),
    h(doc, "div", { attrs: { "data-role": "mcp-form-advanced-field" } }, [advancedToggle, advancedBox]),
  ]);
  const formLoading = el("p", "muted", "mcp-form-loading", "불러오는 중…");
  const formProblem = h(doc, "p", { cls: "muted", attrs: { role: "status", "data-role": "mcp-form-problem" } });
  const formError = h(doc, "p", { cls: "notice is-error", attrs: { role: "alert", "data-role": "mcp-form-error" } });
  const formCancel = button(doc, "취소", () => closeForm(), "small-button", "mcp-form-cancel");
  const formSave = button(doc, "추가", () => submit(), "small-button", "mcp-form-save");
  dialogContents(formBackdrop, "mcp-form-title", [formTitle, formLoading, field("전송 방식", fKind), field("이름", fName), stdioPanel, httpPanel, formProblem, formError, h(doc, "div", { cls: "row-actions mcp-dialog-actions" }, [formCancel, formSave])]);
  bindDialog(formBackdrop, formTitle, closeForm);

  let formMode = null; // { kind: "create" } | { kind: "edit", name, enabled }
  let storedTransport = null; // Existing map values are never copied into the settings form's DOM.
  let advancedOpen = false;
  let saving = false;
  let loading = false;
  let dirty = false;
  const transportKind = () => (fKind.value === "stdio" ? "stdio" : "streamable-http");

  function storedValues(kind) {
    if (storedTransport?.kind !== kind) return null;
    if (kind === "stdio") return storedTransport.command_line === fCommand.value.trim() ? storedTransport.env : null;
    if (storedTransport.auth?.type !== "headers" || storedTransport.url !== fUrl.value.trim()) return null;
    return storedTransport.auth.headers;
  }

  /** @returns {{ kind: string, command: string, env: Record<string, string> | null, url: string, auth: string, headers: Record<string, string> | null, clientId: string, clientSecret: string }} */
  function formValues() {
    return { kind: transportKind(), command: fCommand.value, env: null, url: fUrl.value, auth: fAuth.value, headers: null, clientId: fClientId.value, clientSecret: fClientSecret.value };
  }
  // The first thing wrong with the form, or "".
  function problem() {
    const name = mcpNameProblem(fName.value);
    if (name) return name;
    if (transportKind() === "stdio") {
      const command = parseCommandLine(fCommand.value);
      if (command.error) return command.error;
      return fEnv.read().error;
    }
    const url = mcpUrlProblem(fUrl.value);
    if (url) return url;
    if (fAuth.value === "headers") { const headers = fHeaders.read().error; if (headers) return headers; }
    if (fAuth.value === "auto" && fClientSecret.value.length > MCP.secret) return `${clientSecretLabel} 입력은 ${MCP.secret}자까지 쓸 수 있습니다.`;
    return "";
  }
  function syncForm() {
    const stdio = transportKind() === "stdio";
    const auto = fAuth.value === "auto";
    stdioPanel.hidden = !stdio;
    httpPanel.hidden = stdio;
    byRoleIn(httpPanel, "mcp-form-headers-field").hidden = stdio || fAuth.value !== "headers";
    byRoleIn(httpPanel, "mcp-form-advanced-field").hidden = stdio || !auto;
    advancedBox.hidden = !advancedOpen;
    advancedToggle.setAttribute("aria-expanded", String(advancedOpen));
    const editing = formMode?.kind === "edit";
    const sameOAuth = editing && storedTransport?.kind === "streamable-http" && storedTransport.auth?.type === "auto" &&
      formMode.name === fName.value && storedTransport.url === fUrl.value.trim() &&
      str(storedTransport.auth.client_id) === fClientId.value.trim() &&
      find(formMode.name)?.transport.auth?.has_client_secret === true;
    fClientSecret.setAttribute("placeholder", (settings ? sameOAuth : editing) ? "비워 두면 기존 값을 유지합니다" : "");
    formLoading.hidden = !loading;
    for (const control of [fKind, fName, fCommand, fUrl, fAuth, fClientId, fClientSecret]) control.disabled = loading || (settings && saving);
    fEnv.setDisabled(loading || (settings && saving));
    fHeaders.setDisabled(loading || (settings && saving));
    const bad = problem();
    show(formProblem, dirty ? bad : "");
    formSave.disabled = saving || loading || bad !== "";
  }
  // `children` of a real element is an HTMLCollection (no array methods) and its attributes are not plain values.
  const byRoleIn = (parent, role) => Array.prototype.find.call(parent.children, (child) => child.getAttribute("data-role") === role);
  const touched = () => { dirty = true; show(formError, ""); syncForm(); };
  fName.addEventListener("input", () => { const clean = filterMcpName(fName.value); if (clean !== fName.value) fName.value = clean; touched(); });
  for (const control of [fCommand, fUrl, fClientId, fClientSecret]) control.addEventListener("input", touched);
  fAuth.addEventListener("change", touched);
  // Switching the transport clears everything except the name (6.3).
  fKind.addEventListener("change", () => {
    for (const control of [fCommand, fUrl, fClientId, fClientSecret]) control.value = "";
    fEnv.reset();
    fHeaders.reset();
    fAuth.value = "auto";
    advancedOpen = false;
    touched();
  });
  function clearForm() {
    storedTransport = null;
    for (const control of [fName, fCommand, fUrl, fClientId, fClientSecret]) control.value = "";
    fEnv.reset();
    fHeaders.reset();
    fKind.value = "streamable-http";
    fAuth.value = "auto";
    advancedOpen = false;
  }
  function closeForm() {
    formMode = null; saving = false; loading = false; dirty = false;
    clearForm();
    show(formError, "");
    hideDialog(formBackdrop);
  }
  async function openForm(next) {
    if (disposed) return;
    formMode = next;
    clearForm();
    dirty = false; saving = false; loading = false;
    show(formError, "");
    setText(formTitle, next.kind === "create" ? "MCP 서버 추가" : (settings ? "MCP 서버 편집" : "MCP 서버 고치기"));
    setText(formSave, next.kind === "create" && !settings ? "추가" : "저장");
    showDialog(formBackdrop, next.kind === "edit" ? formCancel : fName);
    if (next.kind === "edit") {
      loading = true; syncForm();
      const reply = await call({ type: "ai_mcp_server_get", name: next.name });
      if (formMode !== next) return; // closed meanwhile
      const values = reply.ok ? MCP_SHAPE.read(reply.server, !settings) : null;
      if (!values) { closeForm(); toast(errorText(reply, MCP_TEXT.load), "error"); return; }
      if (settings) storedTransport = reply.server.transport;
      const current = find(next.name);
      next.enabled = reply.server && typeof reply.server.enabled === "boolean" ? reply.server.enabled : !!(current && current.enabled);
      fName.value = next.name;
      fKind.value = values.kind;
      if (values.kind === "stdio") {
        fCommand.value = values.command;
        if (settings) fEnv.reset(storedTransport.env);
        else /** @type {LegacySecretMap} */ (fEnv).setLegacyValue(values.env);
      } else {
        fUrl.value = values.url;
        fAuth.value = values.auth;
        if (settings) fHeaders.reset(storedTransport.auth?.headers);
        else /** @type {LegacySecretMap} */ (fHeaders).setLegacyValue(values.headers);
        fClientId.value = values.clientId;
        advancedOpen = values.clientId !== "";
      }
      loading = false;
    }
    syncForm();
    fName.focus();
  }
  async function submit() {
    if (disposed || saving || loading || !formMode) return;
    const bad = problem();
    if (bad) { dirty = true; show(formError, bad); syncForm(); return; }
    const mode = formMode;
    const taken = new Set(servers().map((s) => s.name));
    if (mode.kind === "edit") taken.delete(mode.name);
    const name = uniqueMcpName(fName.value, taken);
    const values = formValues();
    if (values.kind === "stdio") values.env = fEnv.read(storedValues("stdio") || undefined).values;
    else if (values.auth === "headers" || !settings) values.headers = fHeaders.read(storedValues("streamable-http") || undefined).values;
    const enabled = mode.kind === "edit" ? mode.enabled !== false : true;
    const built = MCP_SHAPE.build(values, enabled);
    const command = { type: "ai_mcp_save", name, ...(mode.kind === "edit" ? { previous_name: mode.name } : {}), server: built.server, ...(built.client_secret !== undefined ? { client_secret: built.client_secret } : {}) };
    saving = true; syncForm();
    const pending = call(command);
    fClientSecret.value = ""; // never kept after it was sent
    if (settings) {
      /** @type {SettingsSecretMap} */ (fEnv).clearValues();
      /** @type {SettingsSecretMap} */ (fHeaders).clearValues();
    }
    const reply = await pending;
    if (formMode !== mode) return;
    saving = false;
    if (!reply.ok) { show(formError, errorText(reply, MCP_TEXT.saveOrConnect)); syncForm(); return; }
    closeForm();
    if (reply.credential_error) toast(settings ? MCP_TEXT.saveOrConnect : reply.credential_error, "error");
    const t = built.server.transport;
    if (!settings && enabled && t.kind === "streamable-http" && t.auth.type === "auto") await connectFlow(name);
  }

  // ---- add row and presets ----
  const addButton = settings
    ? h(doc, "button", { cls: "ui-button ui-button--outline", text: "연결", attrs: { type: "button", "data-role": "mcp-add" } })
    : h(doc, "button", { cls: "mcp-add-row", attrs: { type: "button", "data-role": "mcp-add" } }, [el("span", "mcp-add-icon", "", "+"), el("span", "", "", "연결")]);
  addButton.addEventListener("click", () => openForm({ kind: "create" }));
  const presetList = h(doc, "ul", { cls: listClass, attrs: { "data-role": "mcp-preset-list" } });
  const presetEntries = new Map();
  const presetBusy = (preset) => presetPrep.has(preset.id) || [...flows.values()].some((flow) => flow.presetId === preset.id && !flow.done);

  function makePresetEntry(preset) {
    const entry = { preset };
    entry.icon = el("span", "mcp-icon", "mcp-icon", preset.name.slice(0, 1).toUpperCase());
    entry.icon.setAttribute("aria-hidden", "true");
    entry.title = el("strong", "mcp-name", "mcp-preset-name", preset.name);
    const description = settings ? [] : [el("p", "mcp-desc", "mcp-preset-desc", preset.description)];
    entry.progress = h(doc, "span", { cls: "mcp-progress", attrs: { role: "progressbar", "aria-label": "처리 중", "data-role": "mcp-preset-progress" } });
    entry.connect = h(doc, "button", { cls: "mcp-preset-button", text: "+", attrs: { type: "button", "data-role": "mcp-preset-connect" } });
    entry.connect.addEventListener("click", () => usePreset(preset));
    entry.row = h(doc, "li", { cls: rowClass, attrs: { "data-preset": preset.id } }, [entry.icon, h(doc, "div", { cls: "mcp-main" }, [entry.title, ...description]), h(doc, "div", { cls: "mcp-tail" }, [entry.progress, entry.connect])]);
    return entry;
  }
  async function usePreset(preset) {
    if (disposed || presetBusy(preset)) return;
    presetPrep.add(preset.id); paint();
    let name = null;
    let created = false;
    try {
      const existing = servers().find((s) => mcpPresetMatches(preset, s));
      if (existing) {
        name = existing.name;
        if (!existing.enabled) {
          const reply = await call({ type: "ai_mcp_enable", name, enabled: true });
          if (!reply.ok) { toast(MCP_TEXT.presetPrepare(preset.name), "error"); return; }
        }
      } else {
        name = uniqueMcpName(preset.name, new Set(servers().map((s) => s.name)));
        const reply = await call({ type: "ai_mcp_save", name, server: preset.server });
        if (!reply.ok) { toast(MCP_TEXT.presetPrepare(preset.name), "error"); return; }
        created = true;
        if (reply.credential_error) toast(reply.credential_error, "error");
      }
    } finally { presetPrep.delete(preset.id); paint(); }
    await connectFlow(name, { created, presetId: preset.id });
  }

  // ---- assembly ----
  const heading = (label) => el(settings ? "h2" : "h3", settings ? "settings-content-heading" : "mcp-section-title", "", label);
  const mountAttrs = (row) => settings ? { id: `settings-row-mcp-${row}`, tabindex: "-1" } : {};
  const serversSection = settings
    ? [h(doc, "section", { cls: "settings-content-section", attrs: mountAttrs("servers") }, [heading("서버"), list, addButton])]
    : [heading("서버"), info, list, addButton];
  const presetsSection = h(doc, "section", { cls: settings ? "settings-content-section mcp-presets" : "mcp-presets",
    attrs: { "data-role": "mcp-presets", ...mountAttrs("presets") } }, [heading("프리셋"), presetList]);
  const root_ = h(doc, "div", { cls: "skills-section mcp-section" }, [stateError, toasts, ...serversSection, presetsSection, confirmBackdrop, toolsBackdrop, formBackdrop]);

  // Menus close on an outside click or Escape.
  const dismissMenu = (event) => { if (!disposed && !event?.mcpKeep) closeMenu(); };
  const dismissDialog = (event) => {
    if (disposed || event?.key !== "Escape" || event.isComposing) return;
    if (!formBackdrop.hidden) closeForm(); else if (!toolsBackdrop.hidden) hideDialog(toolsBackdrop); else if (!confirmBackdrop.hidden) closeConfirm(); else closeMenu();
  };
  doc.addEventListener?.("click", dismissMenu);
  doc.addEventListener?.("keydown", dismissDialog);

  function render(snap) {
    if (disposed) return;
    latest = snap.ai.mcp;
    show(stateError, settings && latest.error ? MCP_TEXT.load : latest.error);
    watchFlows();
    const names = new Set(servers().map((s) => s.name));
    for (const [name, entry] of entries) {
      if (names.has(name)) continue;
      entry.switch?.dispose();
      entries.delete(name);
    }
    if (openMenu !== null && !names.has(openMenu)) openMenu = null;
    // An http server that is connecting for a preset address is shown by the preset row instead (2절).
    const hiddenByPreset = (s) => s.connection.status === "connecting" && s.transport.kind === "streamable-http"
      && MCP_PRESETS.some((p) => p.server.transport.kind === "streamable-http" && mcpPresetMatches(p, s));
    const rows = servers().filter((s) => !hiddenByPreset(s)).map((server) => {
      let entry = entries.get(server.name);
      if (!entry) { entry = makeEntry(server.name); entries.set(server.name, entry); }
      paintEntry(entry, server);
      return entry.row;
    });
    reconcile(list, rows);
    const presetRows = MCP_PRESETS.filter((preset) => {
      const match = servers().find((s) => mcpPresetMatches(preset, s));
      return !(match && match.connection.status === "connected");
    }).map((preset) => {
      let entry = presetEntries.get(preset.id);
      if (!entry) { entry = makePresetEntry(preset); presetEntries.set(preset.id, entry); }
      const running = presetBusy(preset);
      entry.progress.hidden = !running;
      entry.connect.disabled = running;
      entry.connect.setAttribute("aria-label", `${running ? "연결 중" : "연결"} ${preset.name}`);
      return entry.row;
    });
    reconcile(presetList, presetRows);
    presetsSection.hidden = !settings && presetRows.length === 0;
    if (formMode) syncForm();
  }

  function dispose() {
    if (disposed) return;
    disposed = true;
    doc.removeEventListener?.("click", dismissMenu);
    doc.removeEventListener?.("keydown", dismissDialog);
    opts.signal?.removeEventListener("abort", dispose);
    closeForm();
    closeConfirm();
    hideDialog(toolsBackdrop);
    for (const entry of entries.values()) entry.switch?.dispose();
    for (const timer of toastTimers) win.clearTimeout?.(timer);
    toastTimers.clear();
    for (const flow of flows.values()) {
      closePopup(flow);
      stopFlow(flow);
      if (flow.replied) void onPopupClosed(flow);
    }
  }
  if (opts.signal?.aborted) dispose();
  else opts.signal?.addEventListener("abort", dispose, { once: true });
  opts.own?.(dispose);
  return { el: root_, render, dispose };
}

export { mcpView };
