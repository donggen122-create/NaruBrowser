import {
  CONTEXT_LIMIT_CHARS,
  LEVELS,
  TOOL_NAMES,
  TOOL_STATES,
  hostOf,
  staleNote,
  urlHost,
} from "./agent-state.js";
import { button, h, option, reconcile, setText } from "./dom.js";
import { FILE_ACCEPT, checkAttachFile, fileKind, uploadName } from "./files.js";
import { chars, formatCount, providerName, str } from "./shared.js";
import { isConnected, v1Draft, v1Session } from "./state.js";

// ---- agent: tool-use mode, activity + approval, page context ------------------------

const modeValue = (agent) => (agent.enabled ? (agent.mode === "navigate" || agent.mode === "act" ? agent.mode : "read") : "off");
const MODE_HINTS = {
  off: "끔: 질문만 보냅니다. 도구가 탭을 읽거나 열지 않습니다.",
  read: "읽기: 질문을 보낼 때 AI가 열린 탭의 내용을 도구로 읽고 답합니다.",
  navigate: "탭 작업: 읽기에 더해, 승인할 때마다 새 탭을 열거나 기존 탭을 이동합니다.",
  act: "페이지 조작: 탭 작업에 더해, 승인할 때마다 페이지의 요소를 클릭하거나 글자를 입력하거나 스크롤합니다.",
};

const PREVIEW_CHARS = 600;
const KIND_LABELS = { page: "본문", selection: "선택한 글자", file: "파일", image: "이미지" };
const KIND_ICONS = { page: "\u{1F4C4}", selection: "\u2702", file: "\u{1F4CE}", image: "\u{1F5BC}" };
const fmtBytes = (n) => (n >= 1048576 ? `${(n / 1048576).toFixed(1)}MB` : `${Math.max(1, Math.round(n / 1024))}KB`);

function agentControls(doc, ctrl, opts = {}) {
  const win = opts.win || globalThis;
  const select = h(doc, "select", { attrs: { "aria-label": "도구 사용", "data-role": "agent-mode" } },
    [option(doc, "off", "도구 끔"), option(doc, "read", "읽기"), option(doc, "navigate", "탭 작업"), option(doc, "act", "페이지 조작")]);
  const label = h(doc, "label", { cls: "agent-mode-line" }, [h(doc, "span", { text: "도구 사용" }), select]);
  const hint = h(doc, "p", { cls: "muted agent-hint", attrs: { "data-role": "agent-hint" } });

  const attachCommand = async (command) => {
    readPending = true; render(ctrl.snapshot());
    const reply = await ctrl.send(command);
    readPending = false; render(ctrl.snapshot());
    return reply;
  };
  const readButton = button(doc, "현재 탭", async () => {
    if (readLocked(ctrl.snapshot().ai)) return;
    await attachCommand({ type: "ai_read_page" });
  }, "small-button", "read-page");
  const pickButton = button(doc, "탭 고르기…", async () => {
    if (readLocked(ctrl.snapshot().ai)) return;
    dialogOpen = true; listing = true; render(ctrl.snapshot());
    const reply = await attachCommand({ type: "ai_list_tabs" });
    listing = false;
    if (!reply || !reply.ok) dialogOpen = false;
    render(ctrl.snapshot());
  }, "small-button", "pick-tabs");
  const selectionButton = button(doc, "선택한 글자", async () => {
    if (readLocked(ctrl.snapshot().ai)) return;
    await attachCommand({ type: "ai_attach_selection" });
  }, "small-button", "attach-selection");
  const fileInput = h(doc, "input", { attrs: { type: "file", multiple: "", accept: FILE_ACCEPT, "aria-label": "첨부할 파일", "data-role": "file-input", tabindex: "-1" } });
  fileInput.hidden = true;
  const fileButton = button(doc, "파일", () => {
    if (!canPick(ctrl.snapshot().ai)) return;
    fileInput.click();
  }, "small-button", "attach-file");
  fileInput.addEventListener("change", async () => {
    const picked = Array.from(fileInput.files || []);
    try { fileInput.value = ""; } catch { /* some engines refuse to reset it */ }
    await addFiles(picked);
  });
  const attachGroup = h(doc, "div", { cls: "row-actions attach-group", attrs: { role: "group", "aria-label": "첨부", "data-role": "attach-group" } },
    [h(doc, "span", { cls: "attach-label", text: "첨부" }), readButton, pickButton, selectionButton, fileButton, fileInput]);
  const fileStatus = h(doc, "p", { cls: "muted file-note", attrs: { role: "status", "aria-live": "polite", "data-role": "file-status" } });
  const fileError = h(doc, "p", { cls: "file-note file-error", attrs: { role: "alert", "data-role": "file-error" } });
  fileStatus.hidden = true;
  fileError.hidden = true;

  // tab picker dialog (inline element, not a native dialog)
  const dialogList = h(doc, "ul", { cls: "tab-choice-list", attrs: { "data-role": "tab-choices" } });
  const dialogEmpty = h(doc, "p", { cls: "muted", text: "첨부할 수 있는 탭이 없습니다.", attrs: { "data-role": "tab-choices-empty" } });
  const dialogLoading = h(doc, "p", { cls: "muted", text: "탭 목록을 불러오는 중입니다.", attrs: { "data-role": "tab-choices-loading" } });
  const attachTabs = button(doc, "첨부", async () => {
    if (readLocked(ctrl.snapshot().ai)) return;
    const ids = choiceRows.filter((row) => row.box.checked === true).map((row) => row.tab_id);
    if (!ids.length) return;
    const reply = await attachCommand({ type: "ai_attach_tabs", tab_ids: ids });
    if (reply && reply.ok) dialogOpen = false;
    render(ctrl.snapshot());
  }, "primary-button", "attach-tabs");
  const cancelTabs = button(doc, "취소", () => { dialogOpen = false; render(ctrl.snapshot()); }, "small-button", "cancel-tabs");
  const dialog = h(doc, "section", { cls: "tab-dialog", attrs: { role: "dialog", "aria-label": "첨부할 탭 고르기", "data-role": "tab-dialog" } }, [
    h(doc, "strong", { text: "첨부할 탭 고르기" }), dialogLoading, dialogEmpty, dialogList,
    h(doc, "div", { cls: "row-actions" }, [attachTabs, cancelTabs]),
  ]);
  dialog.hidden = true;

  const clearButton = button(doc, "모두 지우기", async () => {
    if (readLocked(ctrl.snapshot().ai) || !ctrl.snapshot().ai.context.length) return;
    await attachCommand({ type: "ai_clear_context" });
  }, "text-button", "clear-context");
  const readHint = h(doc, "p", { cls: "muted agent-hint", attrs: { "data-role": "read-hint" } });
  const chipList = h(doc, "ul", { cls: "context-chips", attrs: { "data-role": "context-chips" } });
  const totalLine = h(doc, "p", { cls: "muted context-total", attrs: { "data-role": "context-total" } });
  const cardPrivacy = h(doc, "p", { cls: "muted", text: "첨부한 내용은 메시지를 보낼 때 AI 서비스에 함께 전송됩니다." });
  const card = h(doc, "section", { cls: "context-card", attrs: { "data-role": "context-card", "aria-label": "첨부한 내용" } }, [
    h(doc, "div", { cls: "context-heading" }, [totalLine, clearButton]), chipList, cardPrivacy,
  ]);
  const el = h(doc, "div", { cls: "agent-controls" }, [label, hint, attachGroup, fileStatus, fileError, readHint, dialog, card]);

  let dialogOpen = false;
  let listing = false;
  let choiceKey = null;
  let choiceRows = [];
  let chipKey = null;
  const checkedIds = new Set();

  function buildChoices(choices) {
    choiceRows = choices.map((choice) => {
      const host = urlHost(choice.url);
      const name = choice.title || host || "제목 없음";
      const box = h(doc, "input", { attrs: { type: "checkbox", "data-role": "tab-choice-box", "aria-label": name } });
      box.checked = checkedIds.has(choice.tab_id);
      box.addEventListener("change", () => { if (box.checked) checkedIds.add(choice.tab_id); else checkedIds.delete(choice.tab_id); });
      const title = h(doc, "span", { cls: "tab-choice-title", text: name, attrs: { "data-role": "tab-choice-title", dir: "auto" } });
      const hostEl = h(doc, "span", { cls: "tab-choice-host muted", text: host, attrs: { "data-role": "tab-choice-host", dir: "ltr" } });
      const kids = [box, h(doc, "span", { cls: "tab-choice-text" }, [title, hostEl])];
      if (choice.active) kids.push(h(doc, "span", { cls: "badge", text: "현재 탭", attrs: { "data-role": "tab-choice-active" } }));
      return { tab_id: choice.tab_id, box, row: h(doc, "li", {}, [h(doc, "label", { cls: "tab-choice" }, kids)]) };
    });
  }

  function buildChips(items) {
    reconcile(chipList, items.map((item, index) => {
      const host = urlHost(item.url);
      const kind = h(doc, "span", { cls: "chip-kind", text: `${KIND_ICONS[item.kind]} ${KIND_LABELS[item.kind]}`, attrs: { "data-role": "context-kind", "data-kind": item.kind } });
      const title = h(doc, "strong", { cls: "context-title", text: item.title, attrs: { "data-role": "context-title", dir: "auto" } });
      const hostEl = h(doc, "span", { cls: "context-host muted", text: host, attrs: { "data-role": "context-host", dir: "ltr" } });
      hostEl.hidden = !host;
      const isImage = item.kind === "image";
      const count = h(doc, "span", { cls: "muted", text: `${formatCount(item.chars)}자`, attrs: { "data-role": "context-chars" } });
      count.hidden = isImage;
      const dims = h(doc, "span", { cls: "muted", text: item.width > 0 && item.height > 0 ? `${item.width}\u00d7${item.height}` : "", attrs: { "data-role": "context-dims" } });
      dims.hidden = !isImage || !dims.textContent;
      const size = h(doc, "span", { cls: "muted", text: item.bytes > 0 ? fmtBytes(item.bytes) : "", attrs: { "data-role": "context-bytes" } });
      size.hidden = !isImage || !size.textContent;
      const shot = isImage ? previews.get(previewKey(item.title, item.bytes)) : null;
      const thumb = shot ? h(doc, "img", { cls: "chip-preview", attrs: { src: shot.url, alt: `${item.title} 미리보기`, "data-role": "context-preview", loading: "lazy" } }) : null;
      const truncated = h(doc, "span", { cls: "badge", text: "잘림", attrs: { "data-role": "context-truncated", title: "본문 일부만 첨부되었습니다." } });
      truncated.hidden = !item.truncated;
      const stale = h(doc, "span", { cls: "badge is-warn", text: staleNote(item), attrs: { "data-role": "context-stale" } });
      stale.hidden = !item.stale;
      const remove = button(doc, "×", async () => {
        if (readLocked(ctrl.snapshot().ai)) return;
        await attachCommand({ type: "ai_detach_context", index });
      }, "text-button", "detach-context");
      remove.setAttribute("aria-label", `${item.title} 첨부 지우기`);
      const preview = Array.from(item.text).slice(0, PREVIEW_CHARS).join("") + (chars(item.text) > PREVIEW_CHARS ? "…" : "");
      const previewText = h(doc, "pre", { cls: "context-text", text: preview, attrs: { "data-role": "context-text" } });
      const details = h(doc, "details", {}, [h(doc, "summary", { text: "앞부분 미리보기" }), previewText]);
      details.hidden = isImage;
      const head = h(doc, "div", { cls: "chip-head" }, [...(thumb ? [thumb] : []), kind, title, hostEl, count, dims, size, truncated, stale, remove]);
      return h(doc, "li", { cls: "context-chip" + (item.stale ? " is-stale" : ""), attrs: { "data-role": "context-chip", "data-stale": item.stale ? "true" : "false" } }, [head, ...(isImage ? [] : [details])]);
    }));
  }

  let pending = false;
  let readPending = false;
  let uploading = false;
  let uploadNote = "";
  let uploadError = "";
  let awaiting = null;
  let awaitTimer = null;

  const modeLocked = (ai) => !ai.agent.available || ai.agent.running || ai.running || ai.login_busy || !isConnected(ai) || pending;
  const readLocked = (ai) => ai.running || ai.agent.running || ai.agent.enabled || readPending || uploading;
  const canPick = (ai) => !readLocked(ai);
  const lockReason = (ai) => (ai.agent.enabled ? "도구 사용이 켜져 있으면 파일을 첨부할 수 없습니다. 도구 사용을 끈 뒤 다시 시도해 주세요."
    : ai.running || ai.agent.running ? "답변이 끝난 뒤에 첨부할 수 있습니다."
    : uploading ? "파일을 올리는 중입니다. 끝난 뒤에 다시 시도해 주세요."
    : "");

  // ---- file / image upload (docs/CEF_C11_FILES.md) ----
  // Object URLs for image previews live only in this page's memory and are revoked when the
  // matching chip goes away (or never shows up in the host state).
  const urlApi = opts.urlApi || globalThis.URL;
  const previews = new Map();
  const PREVIEW_GRACE_MS = 15000;
  const previewKey = (name, bytes) => `${name}\u0000${bytes}`;
  function dropPreview(key) {
    const entry = previews.get(key);
    if (!entry) return;
    previews.delete(key);
    if (entry.timer !== null) win.clearTimeout(entry.timer);
    try { urlApi.revokeObjectURL(entry.url); } catch { /* already gone */ }
  }
  function addPreview(file, name) {
    const key = previewKey(name, file.size);
    if (previews.has(key) || !urlApi || typeof urlApi.createObjectURL !== "function") return;
    let url;
    try { url = urlApi.createObjectURL(file); } catch { return; }
    if (typeof url !== "string" || !url) return;
    const entry = { url, seen: false, grace: true, timer: null };
    entry.timer = win.setTimeout(() => { entry.timer = null; entry.grace = false; render(ctrl.snapshot()); }, PREVIEW_GRACE_MS);
    previews.set(key, entry);
  }
  function prunePreviews(items) {
    const live = new Set(items.filter((item) => item.kind === "image").map((item) => previewKey(item.title, item.bytes)));
    for (const [key, entry] of [...previews]) {
      if (live.has(key)) entry.seen = true;
      else if (entry.seen || !entry.grace) dropPreview(key);
    }
  }

  async function addFiles(list) {
    const files = Array.from(list || []).filter(Boolean);
    if (!files.length) return;
    const start = ctrl.snapshot().ai;
    const why = lockReason(start) || (readLocked(start) ? "지금은 파일을 첨부할 수 없습니다." : "");
    if (why) { uploadError = why; render(ctrl.snapshot()); return; }
    uploading = true;
    uploadError = "";
    const baseItems = start.context.length;
    const baseImages = start.context.filter((item) => item.kind === "image").length;
    let doneItems = 0;
    let doneImages = 0;
    const problems = [];
    for (let i = 0; i < files.length; i++) {
      const file = files[i];
      const now = ctrl.snapshot().ai;
      const have = {
        items: Math.max(now.context.length, baseItems + doneItems),
        images: Math.max(now.context.filter((item) => item.kind === "image").length, baseImages + doneImages),
      };
      const refusal = checkAttachFile(file, have);
      if (refusal) { problems.push(refusal); continue; }
      const name = uploadName(file);
      uploadNote = `올리는 중: ${name}${files.length > 1 ? ` (${i + 1}/${files.length})` : ""}`;
      render(ctrl.snapshot());
      const reply = await ctrl.upload(file, name);
      if (reply.ok) {
        doneItems++;
        if (fileKind(file) === "image") { doneImages++; addPreview(file, name); }
      } else {
        problems.push(`${name}: ${reply.error}`);
      }
    }
    uploading = false;
    uploadNote = "";
    uploadError = problems.join(" ");
    render(ctrl.snapshot());
  }

  // Drag-and-drop and image paste on the composer all go through addFiles.
  const hasFiles = (event) => !!(event && event.dataTransfer && Array.from(event.dataTransfer.types || []).includes("Files"));
  // In a v1 conversation the composer's own chips (session-attach.js) take drops and pastes.
  const v1Now = () => { const ai = ctrl.snapshot().ai; return !!(v1Session(ai) || v1Draft(ai)); };
  function watchComposer(target) {
    target.addEventListener("dragenter", (event) => { if (!v1Now() && hasFiles(event)) { event.preventDefault(); target.classList && target.classList.add("is-drop"); } });
    target.addEventListener("dragover", (event) => {
      if (v1Now() || !hasFiles(event)) return;
      event.preventDefault();
      if (event.dataTransfer) event.dataTransfer.dropEffect = canPick(ctrl.snapshot().ai) ? "copy" : "none";
    });
    target.addEventListener("dragleave", () => { target.classList && target.classList.remove("is-drop"); });
    target.addEventListener("drop", (event) => {
      target.classList && target.classList.remove("is-drop");
      if (v1Now() || !hasFiles(event)) return;
      event.preventDefault();
      return addFiles(Array.from(event.dataTransfer.files || []));
    });
    target.addEventListener("paste", (event) => {
      if (v1Now()) return;
      const data = event && event.clipboardData;
      const images = data ? Array.from(data.files || []).filter((file) => file && /^image\//i.test(str(file.type))) : [];
      if (!images.length) return;
      event.preventDefault();
      return addFiles(images);
    });
  }

  function clearAwait() {
    awaiting = null;
    if (awaitTimer !== null) { win.clearTimeout(awaitTimer); awaitTimer = null; }
  }

  select.addEventListener("change", async () => {
    const { ai } = ctrl.snapshot();
    const want = select.value;
    if (modeLocked(ai) || awaiting !== null || want === modeValue(ai.agent)) { render(ctrl.snapshot()); return; }
    pending = true;
    render(ctrl.snapshot());
    const reply = await ctrl.send({ type: "ai_agent_mode", enabled: want !== "off", mode: want === "navigate" || want === "act" ? want : "read" });
    pending = false;
    if (reply && reply.ok) {
      // Keep showing the choice until the host state catches up (or a short timeout passes).
      awaiting = want;
      awaitTimer = win.setTimeout(() => { awaitTimer = null; awaiting = null; render(ctrl.snapshot()); }, 3000);
    }
    render(ctrl.snapshot());
  });

  let v1Hidden = false;
  function render(snap) {
    const { ai } = snap;
    // v1 conversations have no tool mode or page attachments yet (docs/CEF_R2_AGENT_RUNTIME.md 8.1).
    if (v1Session(ai) || v1Draft(ai)) { el.hidden = true; v1Hidden = true; return; }
    if (v1Hidden) { v1Hidden = false; el.hidden = false; }
    const current = modeValue(ai.agent);
    if (awaiting !== null && awaiting === current) clearAwait();
    select.value = awaiting !== null ? awaiting : current;
    select.disabled = modeLocked(ai) || awaiting !== null;
    let note = MODE_HINTS[current];
    if (!ai.agent.available) note = "도구 사용을 지금은 사용할 수 없습니다. 브라우저 도구 엔진이 준비되지 않았습니다.";
    else if (!isConnected(ai)) note = `도구 사용은 ${providerName(ai.provider)} 계정을 연결한 뒤 쓸 수 있습니다.`;
    else if (ai.agent.running || ai.running) note = "작업이 끝난 뒤에 도구 사용을 바꿀 수 있습니다.";
    setText(hint, note);
    const locked = readLocked(ai);
    readButton.disabled = locked;
    pickButton.disabled = locked;
    selectionButton.disabled = locked;
    fileButton.disabled = locked;
    setText(fileStatus, uploading ? uploadNote || "올리는 중" : "");
    fileStatus.hidden = !uploading;
    setText(fileError, uploadError);
    fileError.hidden = !uploadError;
    setText(readHint, ai.agent.enabled ? "도구 사용이 켜져 있으면 페이지를 직접 붙이지 않습니다. 필요할 때 AI가 도구로 탭을 읽습니다." : "");
    readHint.hidden = !readHint.textContent;

    const open = dialogOpen && !ai.agent.enabled && !ai.running && !ai.agent.running;
    dialog.hidden = !open;
    if (open) {
      const choicesKey = JSON.stringify(ai.tab_choices);
      if (choicesKey !== choiceKey) {
        choiceKey = choicesKey;
        const valid = new Set(ai.tab_choices.map((choice) => choice.tab_id));
        for (const id of [...checkedIds]) if (!valid.has(id)) checkedIds.delete(id);
        buildChoices(ai.tab_choices);
        reconcile(dialogList, choiceRows.map((row) => row.row));
      }
      dialogLoading.hidden = !listing;
      dialogEmpty.hidden = listing || ai.tab_choices.length > 0;
      dialogList.hidden = ai.tab_choices.length === 0;
      attachTabs.disabled = locked || choiceRows.length === 0;
    } else if (!dialogOpen) {
      choiceKey = null; checkedIds.clear();
    }

    const items = ai.context;
    prunePreviews(items);
    card.hidden = items.length === 0;
    const itemsKey = JSON.stringify(items.map((item) => [item.kind, item.title, item.url, item.chars, item.truncated, item.stale, item.text.length, item.text.slice(0, PREVIEW_CHARS),
      item.bytes, item.width, item.height, item.kind === "image" && previews.has(previewKey(item.title, item.bytes))]));
    if (itemsKey !== chipKey) { chipKey = itemsKey; buildChips(items); }
    const over = ai.context_total_chars > CONTEXT_LIMIT_CHARS;
    setText(totalLine, `합계 ${formatCount(ai.context_total_chars)} / ${formatCount(CONTEXT_LIMIT_CHARS)}자${over ? " · 한도를 넘었습니다" : ""}`);
    clearButton.disabled = locked || items.length === 0;
  }
  return { el, render, addFiles, watchComposer, previewCount: () => previews.size };
}

function agentActivity(doc, ctrl, opts = {}) {
  const win = opts.win || globalThis;
  const now = opts.now || (() => Date.now());
  const TICK_MS = 250;
  const status = h(doc, "p", { cls: "muted agent-status", attrs: { "data-role": "agent-status", role: "status", "aria-live": "polite" } });
  const tools = h(doc, "ul", { cls: "agent-tools", attrs: { "data-role": "agent-tools", "aria-label": "브라우저 도구 사용 내역" } });
  const toolName = h(doc, "p", { cls: "approval-tool", attrs: { "data-role": "approval-tool" } });
  const rows = [];
  const field = (term, role, dir, cls) => {
    const dt = h(doc, "dt", { text: term });
    const dd = h(doc, "dd", { cls: cls || "", attrs: { "data-role": role, dir } });
    return { dt, dd, box: h(doc, "div", {}, [dt, dd]) };
  };
  const title = field("탭 제목", "approval-title", "auto");
  const current = field("현재 주소", "approval-current", "ltr");
  const dest = field("이동할 주소", "approval-destination", "ltr", "approval-strong");
  const origin = field("목적지 출처", "approval-origin", "ltr", "approval-strong");
  const role = field("대상 종류", "approval-role", "auto");
  const name = field("대상 이름", "approval-name", "auto", "approval-strong approval-wrap");
  const text = field("입력할 글자", "approval-text", "auto", "approval-strong approval-wrap approval-text");
  const scrollRow = field("방향", "approval-scroll", "auto", "approval-strong");
  const actionBox = h(doc, "div", { attrs: { "data-role": "approval-action" } }, [role.box, name.box, text.box, scrollRow.box]);
  const targetBox = h(doc, "div", { attrs: { "data-role": "approval-target" } }, [title.box, current.box]);
  const list = h(doc, "dl", { attrs: { "aria-label": "탭 작업 대상 주소" } }, [actionBox, targetBox, dest.box, origin.box]);
  const notice = h(doc, "p", { cls: "approval-notice", attrs: { "data-role": "approval-notice" } });
  const redirect = h(doc, "p", { text: "리디렉션에 따라 최종 주소가 달라질 수 있습니다.", attrs: { "data-role": "approval-redirect" } });
  const expiry = h(doc, "p", { attrs: { "data-role": "approval-expiry" } });
  const pendingNote = h(doc, "p", { attrs: { "data-role": "approval-pending", role: "status" } });
  const deny = button(doc, "거절", () => decide(false), "small-button", "approval-deny");
  const allow = button(doc, "한 번 허용", () => decide(true, "once"), "primary-button", "approval-allow");
  const allowRun = button(doc, "이번 실행 동안 허용", () => decide(true, "run"), "small-button", "approval-allow-run");
  const allowSite = button(doc, "이 사이트에서 항상 허용", () => { if (!locked) { confirming = true; paint(); } }, "small-button", "approval-allow-site");
  const siteLine = h(doc, "p", { cls: "approval-site", attrs: { "data-role": "approval-site-line", dir: "auto" } });
  const confirmText = h(doc, "p", { attrs: { "data-role": "approval-site-confirm-text", dir: "auto" } });
  const confirmNo = button(doc, "취소", () => { confirming = false; paint(); }, "small-button", "approval-site-cancel");
  const confirmYes = button(doc, "확인", () => decide(true, "site"), "primary-button", "approval-site-confirm");
  const confirmBox = h(doc, "div", { cls: "confirm", attrs: { "data-role": "approval-site-box" } }, [confirmText, h(doc, "div", { cls: "row-actions" }, [confirmNo, confirmYes])]);
  confirmBox.hidden = true;
  const buttons = h(doc, "div", { cls: "row-actions" }, [deny, allow, allowRun, allowSite]);
  const card = h(doc, "section", { cls: "approval-card", attrs: { "data-role": "approval", "aria-label": "탭 작업 승인" } }, [
    h(doc, "h3", { text: "탭 작업 승인" }), toolName, list, notice, redirect, siteLine, expiry, pendingNote, buttons, confirmBox,
  ]);
  const grantsText = h(doc, "span", { attrs: { "data-role": "run-grants-text", dir: "auto" } });
  const grantsClear = button(doc, "허락 취소", () => clearGrants(), "small-button", "run-grants-clear");
  const grants = h(doc, "div", { cls: "run-grants", attrs: { "data-role": "run-grants" } }, [grantsText, grantsClear]);
  grants.hidden = true;
  const takeoverText = h(doc, "span", { cls: "agent-takeover-text", attrs: { "data-role": "agent-takeover-text" } });
  const takeoverPause = button(doc, "일시정지 · 직접 조작", async () => {
    takeoverActive = true;
    render(ctrl.snapshot());
    await ctrl.send({ type: "ai_cancel" });
  }, "small-button", "agent-takeover-pause");
  const takeoverResume = button(doc, "AI 재개", async () => {
    const cur = ctrl.snapshot().ai;
    if (cur.running || cur.agent.running || !isConnected(cur)) return;
    takeoverActive = false;
    render(ctrl.snapshot());
    await ctrl.send({
      type: "ai_send",
      provider: cur.provider,
      model: cur.model,
      prompt: "사용자가 브라우저 직접 조작을 마쳤습니다. 현재 탭의 최신 상태를 다시 확인하고 작업을 이어서 진행해 주세요.",
    });
  }, "primary-button", "agent-takeover-resume");
  const takeoverDismiss = button(doc, "직접 조작 종료", () => {
    takeoverActive = false;
    render(ctrl.snapshot());
  }, "small-button", "agent-takeover-dismiss");
  const takeoverBar = h(doc, "div", { cls: "agent-takeover-bar", attrs: { "data-role": "agent-takeover-bar", role: "region", "aria-label": "에이전트 직접 조작 전환" } }, [
    takeoverText, h(doc, "div", { cls: "row-actions" }, [takeoverPause, takeoverResume, takeoverDismiss]),
  ]);
  takeoverBar.hidden = true;
  const el = h(doc, "div", { cls: "agent-activity" }, [status, takeoverBar, tools, grants, card]);
  let grantsBusy = false;
  let confirming = false;
  let takeoverActive = false;
  let wasAgentRunning = false;

  let shown = null;        // approval key currently on screen
  let base = null;         // latest host reading: { src, value, at }
  let floor = Infinity;    // the displayed remaining time never goes back up
  let locked = false;
  let failed = false;
  const sent = new Set();  // approval ids already answered: never sent twice
  const retired = new Set();
  let timer = null;
  let lastApproval = null;

  function remaining() {
    if (!base) return 0;
    floor = Math.min(floor, Math.max(0, base.value - (now() - base.at)));
    return floor;
  }

  async function clearGrants() {
    if (grantsBusy) return;
    grantsBusy = true;
    render(ctrl.snapshot());
    await ctrl.send({ type: "ai_agent_run_grants_clear" });
    grantsBusy = false;
    render(ctrl.snapshot());
  }

  async function decide(allowed, remember) {
    const approval = lastApproval;
    if (!approval || locked || shown !== approval.key || sent.has(approval.approval_id) || remaining() <= 0) return;
    if ((remember === "run" || remember === "site") && !approval.remember_options.includes(remember)) return;
    locked = true;
    confirming = false;
    sent.add(approval.approval_id);
    paint();
    const command = { type: "ai_agent_approval", run_id: approval.run_id, call_id: approval.call_id, approval_id: approval.approval_id, allow: allowed };
    // Tab tools keep the plain payload; page actions say how long the answer is remembered.
    if (allowed && approval.remember_options.length > 1) command.remember = remember || "once";
    const reply = await ctrl.send(command);
    if (!(reply && reply.ok) && shown === approval.key) failed = true;
    paint();
  }

  function paint() {
    const approval = lastApproval;
    card.hidden = !approval;
    if (!approval) return;
    const left = remaining();
    setText(expiry, left > 0 ? `${Math.ceil(left / 1000)}초 남음 · 시간이 지나면 자동으로 거절됩니다.` : "시간이 지났습니다. 자동으로 거절됩니다.");
    deny.disabled = allow.disabled = allowRun.disabled = allowSite.disabled = locked || left <= 0 || confirming;
    confirmYes.disabled = confirmNo.disabled = locked || left <= 0;
    allowRun.hidden = !approval.remember_options.includes("run");
    allowSite.hidden = !approval.remember_options.includes("site");
    confirmBox.hidden = !confirming || allowSite.hidden;
    const toolLabel = TOOL_NAMES[approval.tool];
    const siteText = approval.origin && approval.action ? `${hostOf(approval.origin)}에서 항상 ${toolLabel} 허용` : "";
    setText(siteLine, siteText);
    siteLine.hidden = allowSite.hidden || !siteText;
    setText(confirmText, `이 사이트의 ${toolLabel}을 앞으로 묻지 않습니다. 설정에서 바꿀 수 있습니다.`);
    setText(pendingNote, failed ? "결정을 보내지 못했습니다. 시간이 지나면 자동으로 거절됩니다."
      : locked ? "결정을 기록하는 중입니다." : "");
    pendingNote.hidden = !pendingNote.textContent;
    if (left > 0 && timer === null) timer = win.setTimeout(tick, TICK_MS);
  }
  function tick() { timer = null; paint(); }

  function render({ ai }) {
    const agent = ai.agent;
    if (agent.running && !wasAgentRunning) {
      takeoverActive = false;
    }
    wasAgentRunning = Boolean(agent.running);
    const showTakeover = Boolean(agent.running || takeoverActive);
    takeoverBar.hidden = !showTakeover;
    if (showTakeover) {
      takeoverBar.setAttribute("data-state", takeoverActive ? "takeover" : "running");
      if (takeoverActive) {
        setText(takeoverText, "직접 조작 모드: 로그인·CAPTCHA·결제를 직접 마친 뒤 ‘AI 재개’를 누르세요.");
        takeoverPause.hidden = true;
        takeoverResume.hidden = false;
        takeoverResume.disabled = Boolean(ai.running || agent.running || !isConnected(ai));
        takeoverDismiss.hidden = false;
      } else {
        setText(takeoverText, "AI가 브라우저를 조작하고 있습니다. 필요하면 직접 제어로 전환하세요.");
        takeoverPause.hidden = false;
        takeoverPause.disabled = false;
        takeoverResume.hidden = true;
        takeoverDismiss.hidden = true;
      }
    }
    const label = agent.status || (agent.running ? (agent.mode === "act" ? "페이지를 조작하고 있습니다." : agent.mode === "navigate" ? "탭 작업을 진행하고 있습니다." : "현재 탭을 조사하고 있습니다.") : "");
    setText(status, label);
    status.hidden = !label;
    agent.tools.forEach((tool, index) => {
      if (!rows[index]) rows[index] = h(doc, "li", { attrs: { "data-role": "agent-tool" } });
      setText(rows[index], `${TOOL_NAMES[tool.name]} · ${TOOL_STATES[tool.status]}`);
      rows[index].setAttribute("data-status", tool.status);
    });
    rows.length = agent.tools.length;
    reconcile(tools, rows);
    tools.hidden = rows.length === 0;

    const grantLabels = agent.run_grants.map((grant) => `${hostOf(grant.origin)} ${TOOL_NAMES[grant.tool]}`);
    setText(grantsText, grantLabels.length ? `이번 실행에서 허용: ${grantLabels.join(", ")}` : "");
    grants.hidden = grantLabels.length === 0;
    grantsClear.disabled = grantsBusy;

    let approval = agent.approval;
    if (approval && retired.has(approval.key)) approval = null;
    const key = approval ? approval.key : null;
    if (key !== shown) {
      if (shown) retired.add(shown);
      if (retired.size > 48) retired.delete(retired.values().next().value);
      shown = key;
      locked = !!approval && sent.has(approval.approval_id);
      failed = false;
      confirming = false;
      base = null;
      floor = Infinity;
      if (approval) {
        const act = approval.action;
        const isTab = approval.tool === "open_tab" || approval.tool === "navigate";
        setText(toolName, TOOL_NAMES[approval.tool]);
        actionBox.hidden = !act;
        role.box.hidden = name.box.hidden = !act || approval.tool === "scroll";
        text.box.hidden = approval.tool !== "fill";
        scrollRow.box.hidden = approval.tool !== "scroll";
        if (act) {
          setText(role.dd, act.target_role);
          setText(name.dd, act.target_name || "이름 없음");
          setText(text.dd, act.text === "" ? "(빈 글자: 입력란을 비웁니다)" : act.text);
          setText(scrollRow.dd, act.direction ? `${act.direction === "up" ? "위로" : "아래로"} ${act.pixels}px` : "");
        }
        targetBox.hidden = approval.tool === "open_tab" || !approval.current_url;
        title.box.hidden = approval.tool !== "navigate";
        dest.box.hidden = origin.box.hidden = !isTab;
        redirect.hidden = !isTab;
        const noticeText = approval.tool === "click" ? "클릭하면 페이지가 바뀌거나 양식이 제출될 수 있습니다."
          : approval.tool === "fill" ? "기존 내용을 지우고 이 글자로 바꿉니다. 제출은 하지 않습니다." : "";
        setText(notice, noticeText);
        notice.hidden = !noticeText;
        setText(title.dd, approval.target_title || "제목 없음");
        setText(current.dd, approval.current_url);
        setText(dest.dt, approval.tool === "open_tab" ? "열 주소" : "이동할 주소");
        setText(dest.dd, approval.destination_url || "");
        setText(origin.dd, approval.origin);
        if (opts.scroller) opts.scroller.scrollTop = opts.scroller.scrollHeight;
      }
    }
    // Each new host reading restarts the local countdown from the reported value.
    if (approval && (!base || base.src !== approval)) base = { src: approval, value: approval.expires_in_ms, at: now() };
    lastApproval = approval;
    if (!approval && timer !== null) { win.clearTimeout(timer); timer = null; }
    paint();
  }
  return { el, render, get shown() { return shown; } };
}

// ---- site permissions (settings) ------------------------------------------------------

const LEVEL_LABELS = { ask: "묻기", allow: "허용", deny: "거절" };

/**
 * @param {Document} doc
 * @param {Pick<ReturnType<typeof import("./controller.js").createController>, "send" | "snapshot">} ctrl
 * @param {{signal?: AbortSignal}} [options]
 */
function sitePermissions(doc, ctrl, { signal } = {}) {
  const error = h(doc, "p", { cls: "notice is-error", attrs: { role: "alert", "data-role": "perm-error" } });
  const empty = h(doc, "p", { cls: "muted", text: "저장된 사이트 권한이 없습니다.", attrs: { "data-role": "perm-empty" } });
  const body = h(doc, "tbody", {});
  const head = h(doc, "tr", {}, ["사이트", "도구", "값", ""].map((label) => h(doc, "th", { text: label, attrs: { scope: "col" } })));
  const table = h(doc, "table", { cls: "perm-table", attrs: { "data-role": "perm-table", "aria-label": "사이트 권한" } }, [h(doc, "thead", {}, [head]), body]);
  const wrap = h(doc, "div", { cls: "perm-scroll" }, [table]);
  const clearAll = button(doc, "모두 지우기", () => {
    if (signal?.aborted || pending || !rows.size) return;
    confirming = true;
    render(ctrl.snapshot());
  }, "small-button is-danger", "perm-clear-all");
  const confirmText = h(doc, "p", { text: "저장된 사이트 권한을 모두 지웁니다. 이후 페이지 조작은 다시 승인을 묻습니다." });
  const confirmNo = button(doc, "취소", () => { confirming = false; render(ctrl.snapshot()); }, "small-button", "perm-clear-cancel");
  const confirmYes = button(doc, "모두 지우기 확인", () => {
    if (!confirming) return;
    confirming = false;
    return save({ type: "ai_site_permission_clear" });
  }, "small-button is-danger", "perm-clear-confirm");
  const confirmBox = h(doc, "div", { cls: "confirm", attrs: { "data-role": "perm-clear-box" } }, [confirmText, h(doc, "div", { cls: "row-actions" }, [confirmNo, confirmYes])]);
  const actions = h(doc, "div", { cls: "row-actions" }, [clearAll]);
  const el = h(doc, "div", { cls: "perm-section" }, [error, empty, wrap, actions, confirmBox]);
  const rows = new Map();
  let confirming = false;
  let pending = false;
  let saveError = "";

  async function save(command) {
    if (signal?.aborted || pending) return;
    pending = true;
    saveError = "";
    render(ctrl.snapshot());
    const reply = await ctrl.send(command);
    pending = false;
    if (signal?.aborted) return;
    if (!reply?.ok) saveError = str(reply?.error) || "사이트 권한을 저장하지 못했습니다.";
    render(ctrl.snapshot());
  }

  function rowFor(rule) {
    const key = `${rule.origin}|${rule.tool}`;
    let entry = rows.get(key);
    if (!entry) {
      const select = h(doc, "select", { attrs: { "aria-label": `${hostOf(rule.origin)} ${TOOL_NAMES[rule.tool]} 권한`, "data-role": "perm-level" } },
        LEVELS.map((level) => option(doc, level, LEVEL_LABELS[level])));
      function setLevel(level) {
        if (confirming || rows.get(key)?.select !== select) return;
        return save({ type: "ai_site_permission_set", origin: rule.origin, tool: rule.tool, level });
      }
      select.addEventListener("change", () => {
        const level = select.value;
        if (LEVELS.some((choice) => choice === level)) return setLevel(level);
      });
      const remove = button(doc, "지우기", () => setLevel("ask"), "small-button", "perm-delete");
      const origin = h(doc, "td", { cls: "perm-origin", text: rule.origin, attrs: { "data-role": "perm-origin", dir: "ltr" } });
      const tool = h(doc, "td", { text: TOOL_NAMES[rule.tool], attrs: { "data-role": "perm-tool" } });
      const row = h(doc, "tr", { attrs: { "data-role": "perm-row" } }, [origin, tool, h(doc, "td", {}, [select]), h(doc, "td", {}, [remove])]);
      entry = { row, select, remove };
      rows.set(key, entry);
    }
    return { key, entry };
  }

  function render({ ai }) {
    if (signal?.aborted) return;
    const { rules } = ai.permissions;
    const message = saveError || ai.permissions.error;
    setText(error, message);
    error.hidden = !message;
    const built = rules.map(rowFor);
    for (const key of [...rows.keys()]) if (!built.some((item) => item.key === key)) rows.delete(key);
    if (rules.length === 0) confirming = false;
    built.forEach(({ entry }, index) => {
      entry.select.value = rules[index].level;
      entry.select.disabled = entry.remove.disabled = pending || confirming;
    });
    reconcile(body, built.map((item) => item.entry.row));
    empty.hidden = rules.length > 0;
    wrap.hidden = rules.length === 0;
    clearAll.disabled = pending;
    actions.hidden = rules.length === 0 || confirming;
    confirmBox.hidden = !confirming;
  }
  return { el, render };
}

export { agentActivity, agentControls, sitePermissions };
