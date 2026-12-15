import { str } from "./shared.js";
import { normalizeAi } from "./state.js";

/** @typedef {{ type: string, [field: string]: unknown }} HostCommand */
/** @typedef {{ ok: boolean, error?: string, revision?: number | null, [field: string]: unknown }} CommandReply */
/** @typedef {{ ai?: unknown, [field: string]: unknown }} HostState */
/** @typedef {{ ok: boolean, error?: string, attachment?: object }} UploadReply */
/** @typedef {{ ok: boolean, error?: string, text?: string }} DocumentPreviewReply */
/**
 * @typedef {Object} HostApi
 * @property {(command: HostCommand) => Promise<CommandReply>} command
 * @property {(onState: (state: HostState) => void, onConnection: (connected: boolean) => void) => () => void} subscribe
 * @property {(file: File, name?: string, extra?: { pasted?: boolean }) => Promise<UploadReply>} [upload]
 * @property {(file: File, name?: string) => Promise<DocumentPreviewReply>} [previewProjectDocument]
 */
/** @typedef {{ ai: ReturnType<typeof normalizeAi>, connection: "connecting" | "online" | "offline", commandError: string, loaded: boolean }} Snapshot */
/** @typedef {(snapshot: Snapshot) => void} StateListener */

// `onState(json)` also gets every raw state of the host (the history bridge answers the searches of a run from it).
/** @param {{ api: HostApi, onState?: ((state: HostState) => void) | null }} options */
function createController({ api, onState = null }) {
  let ai = normalizeAi(null);
  /** @type {Snapshot["connection"]} */
  let connection = "connecting";
  let commandError = "";
  let loaded = false;
  let stop = null;
  let discovered = false;
  /** @type {Set<StateListener>} */
  const listeners = new Set();

  /** @returns {Snapshot} */
  const snapshot = () => ({ ai, connection, commandError, loaded });
  const notify = () => { for (const listener of [...listeners]) listener(snapshot()); };

  /** @param {HostCommand} command @returns {Promise<CommandReply>} */
  async function send(command) {
    /** @type {CommandReply} */
    let reply;
    try {
      reply = await api.command(command);
    } catch (error) {
      reply = { ok: false, error: String((error && error.message) || error), revision: null };
    }
    commandError = reply && reply.ok ? "" : str(reply && reply.error, "명령을 처리하지 못했습니다.");
    notify();
    return reply;
  }

  // A command whose failure raises no error banner and no re-render: background context lookups
  // (the active tab, a selection) and cleanups. Never rejects.
  /** @param {HostCommand} command @returns {Promise<CommandReply>} */
  async function query(command) {
    try {
      const reply = await api.command(command);
      return reply && typeof reply === "object" ? reply : { ok: false, error: "", revision: null };
    } catch (error) {
      return { ok: false, error: String((error && error.message) || error), revision: null };
    }
  }

  // Raw file upload (docs/CEF_C11_FILES.md, docs/CEF_R5_CONTEXT.md 9.1). Never rejects: {ok, error, attachment?}.
  /** @param {File} file @param {string} [name] @param {{ pasted?: boolean }} [extra] */
  async function upload(file, name, extra) {
    if (!api || typeof api.upload !== "function") return { ok: false, error: "파일 올리기를 지금은 사용할 수 없습니다." };
    try {
      const reply = await api.upload(file, name, extra);
      return reply && typeof reply.ok === "boolean" ? { ok: reply.ok, error: reply.ok ? "" : str(reply.error, "파일을 올리지 못했습니다."), ...(reply.ok && reply.attachment && typeof reply.attachment === "object" ? { attachment: reply.attachment } : {}) } : { ok: false, error: "파일을 올리지 못했습니다." };
    } catch (error) {
      return { ok: false, error: String((error && error.message) || error) };
    }
  }

  return {
    snapshot,
    send,
    query,
    upload,
    previewProjectDocument: (file, name) => api?.previewProjectDocument?.(file, name),
    /** @param {StateListener} listener */
    onChange(listener) { listeners.add(listener); return () => listeners.delete(listener); },
    start() {
      if (stop) return;
      stop = api.subscribe(
        (json) => {
          ai = normalizeAi(json && json.ai);
          loaded = true;
          if (typeof onState === "function") { try { onState(json); } catch { /* a failing tap never stops the view */ } }
          notify();
        },
        (ok) => { connection = ok ? "online" : "offline"; notify(); },
      );
      // The host starts with providers unchecked and no models; ask once per controller (a stop/start
      // cycle, e.g. a hidden new tab shown again, does not ask again).
      if (discovered) return;
      discovered = true;
      if (typeof api.command === "function") {
        Promise.resolve(api.command({ type: "ai_status" })).catch(() => {});
      }
    },
    stop() { if (stop) { stop(); stop = null; } },
  };
}

// ---- composition ---------------------------------------------------------------------

// Registers components so one controller change re-renders all of them.
/**
 * @param {Pick<ReturnType<typeof createController>, "snapshot" | "onChange">} ctrl
 * @param {{ render: StateListener }[]} components
 */
function bind(ctrl, components) {
  const run = (snap) => { for (const component of components) component.render(snap); };
  run(ctrl.snapshot());
  return ctrl.onChange(run);
}

export { bind, createController };
