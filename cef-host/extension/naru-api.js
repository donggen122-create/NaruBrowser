// Bridge from extension pages / the service worker to the Rust host.
// The host answers https://naru-api.localhost/ inside the browser process and
// only accepts requests whose Origin is this extension.
// Works as a classic script (page / importScripts) and as a CommonJS module (tests).
/** @param {typeof globalThis} root */
(function (root) {
  "use strict";
  const NARU_API = "https://naru-api.localhost";
  const BACKOFF_START_MS = 1000;
  const BACKOFF_MAX_MS = 10000;

  const FRIENDLY = {
    bad_command: "명령 형식이 올바르지 않습니다.",
  };

  function defaultSleep(ms) {
    return new Promise((resolve) => setTimeout(resolve, ms));
  }

  // `options.fetch` / `options.sleep` exist so tests can replace the network and the clock.
  /** @param {{ fetch?: typeof fetch, sleep?: (ms: number) => Promise<unknown> }} [options] */
  function createNaruApi(options = {}) {
    const doFetch = options.fetch || ((...args) => root.fetch(...args));
    const sleep = options.sleep || defaultSleep;

    // Generic call used by the service worker (`/v1/ready`, `/v1/ping`).
    // An optional signal cancels a state subscription read.
    /** @param {string} method @param {string} path @param {unknown} [body] @param {AbortSignal} [signal] */
    async function naruApi(method, path, body, signal) {
      /** @type {RequestInit} */
      const init = { method, cache: "no-store" };
      if (signal) init.signal = signal;
      if (body !== undefined) {
        init.body = typeof body === "string" ? body : JSON.stringify(body);
        init.headers = { "content-type": "application/json" };
      }
      const response = await doFetch(NARU_API + path, init);
      const text = await response.text();
      let json = null;
      try { json = JSON.parse(text); } catch { /* keep text */ }
      return { status: response.status, json, text };
    }

    // Sends one command. Never rejects: a failure is {ok:false, error, revision:null}.
    // A reply's other fields (the payload of commands such as ai_mcp_tools or
    // ai_session_rows) are passed through unchanged.
    /** @param {import("./types/naru-api.d.ts").CommandPlan} obj */
    async function command(obj) {
      let reply;
      try {
        const savedSync = obj?.type === "naru_sync_credential" ||
          (obj?.type === "naru_device_request" && typeof obj.token === "string" && obj.token.startsWith("saved:"));
        const path = obj?.type === "naru_auto_sync" ? "/v1/auto-sync"
          : obj?.type === "naru_remote_executor" ? "/v1/remote-executor"
          : savedSync ? "/v1/saved-sync" : obj?.type === "naru_device_request" ? "/v1/device"
          : obj?.type === "naru_bookmark_outbox" ? "/v1/bookmark-outbox"
          : obj?.type === "terminal_open" ? "/v1/terminal" : "/v1/command";
        reply = await naruApi("POST", path, obj);
      } catch (error) {
        return { ok: false, error: `나루 호스트에 연결하지 못했습니다: ${error && error.message ? error.message : error}`, revision: null };
      }
      const json = reply.json;
      if (json && typeof json === "object" && typeof json.ok === "boolean") {
        const raw = typeof json.error === "string" ? json.error : "";
        return {
          ...json,
          ok: json.ok,
          error: json.ok ? "" : (FRIENDLY[raw] || raw || "명령을 처리하지 못했습니다."),
          revision: typeof json.revision === "number" ? json.revision : null,
        };
      }
      if (reply.status === 403) return { ok: false, error: "나루 호스트가 이 화면의 요청을 허용하지 않았습니다.", revision: null };
      if (reply.status === 429) return { ok: false, error: "나루 호스트가 바쁩니다. 잠시 후 다시 시도해 주세요.", revision: null };
      return { ok: false, error: `나루 호스트가 예상하지 못한 응답을 보냈습니다 (${reply.status}).`, revision: null };
    }

    // Uploads one file to POST /v1/attach-file (docs/CEF_C11_FILES.md). The body is the raw
    // bytes; the name travels percent-encoded in a header. `extra.pasted` marks a long pasted text
    // (X-Naru-Pasted-Text, docs/CEF_R5_CONTEXT.md 9.1). Never rejects: {ok, error, attachment?}.
    async function upload(file, name, extra) {
      const fileName = typeof name === "string" && name ? name : String((file && file.name) || "");
      const type = file && typeof file.type === "string" && file.type ? file.type : "application/octet-stream";
      let reply;
      try {
        // Raw bytes, not the File/Blob itself: CEF may hand a file-backed body to the
        // host as a file element instead of bytes, and the host then cannot read it.
        const body = file && typeof file.arrayBuffer === "function" ? await file.arrayBuffer() : file;
        reply = await doFetch(NARU_API + "/v1/attach-file", {
          method: "POST",
          cache: "no-store",
          headers: {
            "content-type": type,
            "x-naru-file-name": encodeURIComponent(fileName),
            ...(extra && extra.pasted === true ? { "x-naru-pasted-text": "1" } : {}),
            ...(extra && typeof extra.uploadOrigin === "string" && extra.uploadOrigin
              ? { "x-naru-upload-origin": extra.uploadOrigin }
              : {}),
          },
          body,
        });
      } catch (error) {
        return { ok: false, error: `나루 호스트에 연결하지 못했습니다: ${error && error.message ? error.message : error}` };
      }
      let json = null;
      try { json = JSON.parse(await reply.text()); } catch { /* not JSON */ }
      if (json && typeof json === "object" && typeof json.ok === "boolean") {
        const raw = typeof json.error === "string" ? json.error : "";
        // A v1 core answers with the stored attachment ({id, name, mime_type, size, kind, ...}); older cores send none.
        const attachment = json.ok && json.attachment && typeof json.attachment === "object" ? json.attachment : null;
        return { ok: json.ok, error: json.ok ? "" : (raw || "파일을 올리지 못했습니다."), ...(attachment ? { attachment } : {}) };
      }
      if (reply.status === 413) return { ok: false, error: "파일이 너무 큽니다. 32MB까지 올릴 수 있습니다." };
      if (reply.status === 403) return { ok: false, error: "나루 호스트가 이 화면의 요청을 허용하지 않았습니다." };
      if (reply.status === 429) return { ok: false, error: "나루 호스트가 바쁩니다. 잠시 후 다시 시도해 주세요." };
      return { ok: false, error: `나루 호스트가 예상하지 못한 응답을 보냈습니다 (${reply.status}).` };
    }

    // The caller has already read the approved file into a byte buffer.
    async function addSessionArtifact(conversationId, path, name, bytes) {
      let reply;
      try {
        reply = await doFetch(NARU_API + "/v1/session-artifact", {
          method: "POST",
          cache: "no-store",
          redirect: "error",
          headers: {
            "content-type": "application/octet-stream",
            "x-naru-conversation-id": conversationId,
            "x-naru-artifact-path": encodeURIComponent(path),
            "x-naru-file-name": encodeURIComponent(name),
          },
          body: bytes,
        });
      } catch (error) {
        return { ok: false, error: `나루 호스트에 연결하지 못했습니다: ${error && error.message ? error.message : error}` };
      }
      let json = null;
      try { json = JSON.parse(await reply.text()); } catch { /* not JSON */ }
      if (json?.ok === true) return json;
      if (json?.ok === false && typeof json.error === "string" && json.error) return json;
      if (reply.status === 413) return { ok: false, error: "파일이 너무 큽니다. 16 MiB(16,777,216바이트) 이하의 파일만 추가할 수 있습니다." };
      if (reply.status === 403) return { ok: false, error: "나루 호스트가 이 화면의 요청을 허용하지 않았습니다." };
      if (reply.status === 429) return { ok: false, error: "나루 호스트가 바쁩니다. 잠시 후 다시 시도해 주세요." };
      return { ok: false, error: `나루 호스트가 예상하지 못한 응답을 보냈습니다 (${reply.status}).` };
    }

    // Reads the text of a docx/pptx/xlsx/hwpx file via POST /v1/project-document-preview
    // (settings page only). Nothing is attached or stored. Never rejects: {ok, error, text?}.
    async function previewProjectDocument(file, name) {
      const fileName = typeof name === "string" && name ? name : String((file && file.name) || "");
      let reply;
      try {
        const body = file && typeof file.arrayBuffer === "function" ? await file.arrayBuffer() : file;
        reply = await doFetch(NARU_API + "/v1/project-document-preview", {
          method: "POST",
          cache: "no-store",
          headers: { "content-type": "application/octet-stream", "x-naru-file-name": encodeURIComponent(fileName) },
          body,
        });
      } catch (error) {
        return { ok: false, error: `나루 호스트에 연결하지 못했습니다: ${error && error.message ? error.message : error}` };
      }
      let json = null;
      try { json = JSON.parse(await reply.text()); } catch { /* not JSON */ }
      if (json && typeof json === "object" && typeof json.ok === "boolean") {
        const raw = typeof json.error === "string" ? json.error : "";
        return json.ok && typeof json.text === "string"
          ? { ok: true, error: "", text: json.text }
          : { ok: false, error: raw || "문서를 읽지 못했습니다." };
      }
      if (reply.status === 413) return { ok: false, error: "파일이 너무 큽니다. 32MB까지 올릴 수 있습니다." };
      if (reply.status === 403) return { ok: false, error: "나루 호스트가 이 화면의 요청을 허용하지 않았습니다." };
      if (reply.status === 429) return { ok: false, error: "나루 호스트가 바쁩니다. 잠시 후 다시 시도해 주세요." };
      return { ok: false, error: `나루 호스트가 예상하지 못한 응답을 보냈습니다 (${reply.status}).` };
    }

    // Long-polls GET /v1/state?since=<revision>. `onState(json)` gets each new state,
    // `onConnection(connected, error?)` reports reachability. Returns an unsubscribe function that
    // also aborts the pending read (the fetch is asked to cancel; whether the native transport really
    // drops the request is not guaranteed, so the loop never trusts a late reply: `active` is checked).
    /**
     * @param {(state: import("./types/naru-api.d.ts").WorkspaceSnapshot) => void} onState
     * @param {(connected: boolean, error?: unknown) => void} [onConnection]
     */
    function subscribe(onState, onConnection) {
      let active = true;
      const controller = new AbortController();
      let since = 0;
      let backoff = BACKOFF_START_MS;
      let connected = null;
      /** @param {boolean} value @param {unknown} [error] */
      const setConnected = (value, error) => {
        if (connected === value) return;
        connected = value;
        if (onConnection) onConnection(value, error);
      };
      (async () => {
        while (active) {
          let reply = null;
          let failure = null;
          try {
            reply = await naruApi("GET", `/v1/state?since=${since}`, undefined, controller.signal);
          } catch (error) {
            failure = error;
          }
          if (!active) return;
          const json = reply && reply.json;
          if (reply && reply.status === 200 && json && json.ok === true && typeof json.revision === "number") {
            backoff = BACKOFF_START_MS;
            setConnected(true);
            // A lower revision means the host restarted; accept it as the new baseline.
            if (json.revision !== since || since === 0) onState(json);
            since = json.revision;
            continue;
          }
          const detail = failure || new Error(reply ? `HTTP ${reply.status}` : "no reply");
          setConnected(false, detail);
          await sleep(backoff);
          backoff = Math.min(backoff * 2, BACKOFF_MAX_MS);
        }
      })();
      return () => {
        active = false;
        controller.abort();
      };
    }

    /**
     * Posts a Settings-restricted local host action JSON payload and normalizes errors.
     * @param {string} path
     * @param {unknown} payload
     * @param {string} fallbackError
     * @param {boolean} [includeStatus]
     */
    async function postRestrictedJson(path, payload, fallbackError, includeStatus = false) {
      let reply;
      try {
        reply = await naruApi("POST", path, payload);
      } catch (error) {
        return { ok: false, error: `나루 호스트에 연결하지 못했습니다: ${error && error.message ? error.message : error}` };
      }
      const json = reply.json;
      if (json && typeof json === "object" && typeof json.ok === "boolean") {
        if (json.ok || Array.isArray(json.checks)) return json;
        const raw = typeof json.error === "string" ? json.error : "";
        return { ...json, ok: false, error: raw || fallbackError, ...(includeStatus ? { status: reply.status } : {}) };
      }
      if (reply.status === 403) return { ok: false, error: "나루 호스트가 이 화면의 요청을 허용하지 않았습니다." };
      if (reply.status === 405) return { ok: false, error: "허용되지 않은 요청 방식입니다." };
      if (reply.status === 429) return { ok: false, error: "이미 작업이 진행 중입니다. 잠시 후 다시 시도해 주세요." };
      return { ok: false, error: `나루 호스트가 예상하지 못한 응답을 보냈습니다 (${reply.status}).` };
    }

    /** @param {import("./types/naru-api.d.ts").UpdateCheckRequest} payload */
    function updateCheck(payload) {
      return postRestrictedJson("/v1/update-check", payload, "업데이트 확인 요청을 처리하지 못했습니다.");
    }

    function runDiagnostics() {
      return postRestrictedJson("/v1/diagnostics", { action: "run" }, "진단 요청을 처리하지 못했습니다.");
    }

    /** @param {Record<string, unknown>} payload */
    function vault(payload) {
      return postRestrictedJson("/v1/vault", payload, "Vault 요청을 처리하지 못했습니다.");
    }

    /** @param {Record<string, unknown>} payload */
    function channels(payload) {
      return postRestrictedJson("/v1/channels", payload, "채널 설정 요청을 처리하지 못했습니다.");
    }

    /** @param {Record<string, unknown>} payload */
    function paymentPolicy(payload) {
      return postRestrictedJson("/v1/payment-policy", payload, "결제 정책 요청을 처리하지 못했습니다.");
    }

    /** @param {Record<string, unknown>} payload */
    function activityDigest(payload) {
      return postRestrictedJson("/v1/activity-digest", payload, "활동 요약 요청을 처리하지 못했습니다.");
    }

    /** @param {Record<string, unknown>} payload */
    function contextActivity(payload) {
      return postRestrictedJson("/v1/context-activity", payload, "상황 인식 요청을 처리하지 못했습니다.");
    }

    /** @param {Record<string, unknown>} payload */
    function pageTranslate(payload) {
      return postRestrictedJson("/v1/page-translate", payload, "페이지 번역 요청을 처리하지 못했습니다.");
    }

    /** @param {Record<string, unknown>} payload */
    function extensions(payload) {
      return postRestrictedJson("/v1/extensions", payload, "확장 프로그램 요청을 처리하지 못했습니다.", true);
    }

    /** @param {Record<string, unknown>} payload */
    function mediaPrefs(payload) {
      return postRestrictedJson("/v1/media-prefs", payload, "미디어 설정 요청을 처리하지 못했습니다.");
    }

    /** @param {Record<string, unknown>} payload */
    function tabSleep(payload) {
      return postRestrictedJson("/v1/tab-sleep", payload, "탭 절전 설정 요청을 처리하지 못했습니다.");
    }

    /** @param {Record<string, unknown>} payload */
    function adblock(payload) {
      return postRestrictedJson("/v1/adblock", payload, "광고 차단 설정 요청을 처리하지 못했습니다.");
    }

    /** @param {Record<string, unknown> | null | undefined} [payload] */
    async function browserSettings(payload) {
      if (!payload || payload.action === "get") {
        let reply;
        try {
          reply = await naruApi("GET", "/v1/browser-settings");
        } catch (error) {
          return { ok: false, error: `나루 호스트에 연결하지 못했습니다: ${error && error.message ? error.message : error}` };
        }
        const json = reply.json;
        if (json && typeof json === "object" && typeof json.ok === "boolean") {
          return json.ok ? json : { ...json, ok: false, error: json.error || "검색 엔진 설정을 불러오지 못했습니다." };
        }
        if (reply.status === 403) return { ok: false, error: "나루 호스트가 이 화면의 요청을 허용하지 않았습니다." };
        return { ok: false, error: `나루 호스트가 예상하지 못한 응답을 보냈습니다 (${reply.status}).` };
      }
      return postRestrictedJson("/v1/browser-settings", payload, "검색 엔진 설정을 저장하지 못했습니다.");
    }

    /** @param {import("./types/naru-api.d.ts").SettingsControlRequest} req */
    function requestSettingsControl(req) {
      return postRestrictedJson("/v1/settings-controls", req, "설정을 적용하지 못했습니다.");
    }

    const settingsControls = Object.assign(requestSettingsControl, {
      /** @param {import("./types/naru-api.d.ts").SettingsPageTarget} target */
      openPage: (target) => requestSettingsControl({ op: "open_page", target }),
      getDefaultZoom: () => requestSettingsControl({ op: "get_default_zoom" }),
      /** @param {number} percent */
      setDefaultZoom: (percent) => requestSettingsControl({ op: "set_default_zoom", percent }),
      getDefaultFontSize: () => requestSettingsControl({ op: "get_default_font_size" }),
      /** @param {number} px */
      setDefaultFontSize: (px) => requestSettingsControl({ op: "set_default_font_size", px }),
      listSitePermissions: () => requestSettingsControl({ op: "list_site_permissions" }),
      /** @param {import("./types/naru-api.d.ts").SitePermissionChange} rule */
      setSitePermission: ({ origin, permission, decision }) => requestSettingsControl({ op: "set_site_permission", origin, permission, decision }),
      getLanguageSettings: () => requestSettingsControl({ op: "get_language_settings" }),
      /** @param {string[]} value */
      setPreferredLanguages: (value) => requestSettingsControl({ op: "set_preferred_languages", value }),
      /** @param {boolean} value */
      setSpellcheckEnabled: (value) => requestSettingsControl({ op: "set_spellcheck_enabled", value }),
      getCookiePolicy: () => requestSettingsControl({ op: "get_cookie_policy" }),
      /** @param {"allow" | "block_all"} value */
      setThirdPartyCookies: (value) => requestSettingsControl({ op: "set_third_party_cookies", value }),
    });

    /** @param {import("./types/naru-api.d.ts").NewtabNavigateRequest} req */
    function newtabNavigate({ input, disposition }) {
      return postRestrictedJson("/v1/newtab-navigate", { input, disposition }, "주소를 열지 못했습니다.");
    }

    /** @param {{text: string}} req */
    function newtabSearch(req) {
      return postRestrictedJson("/v1/newtab-search", req, "검색 주소를 확인하지 못했습니다.");
    }

    /** @param {Record<string, unknown> | null | undefined} [payload] */
    async function workspaceSessions(payload) {
      if (!payload || payload.action === "list") {
        let reply;
        try {
          reply = await naruApi("GET", "/v1/workspace-sessions");
        } catch (error) {
          return { ok: false, error: `나루 호스트에 연결하지 못했습니다: ${error && error.message ? error.message : error}` };
        }
        const json = reply.json;
        if (json && typeof json === "object" && typeof json.ok === "boolean") {
          return json.ok ? json : { ...json, ok: false, error: json.error || "워크스페이스 목록을 불러오지 못했습니다." };
        }
        if (reply.status === 403) return { ok: false, error: "나루 호스트가 이 화면의 요청을 허용하지 않았습니다." };
        return { ok: false, error: `나루 호스트가 예상하지 못한 응답을 보냈습니다 (${reply.status}).` };
      }
      return postRestrictedJson("/v1/workspace-sessions", payload, "워크스페이스 요청을 처리하지 못했습니다.");
    }

    /** @param {Record<string, unknown>} payload */
    function readerMode(payload) {
      return postRestrictedJson("/v1/reader-mode", payload, "리더 모드 요청을 처리하지 못했습니다.");
    }

    /** @param {import("./types/naru-api.d.ts").ResearchCompareRequest} payload */
    function researchCompare(payload) {
      return postRestrictedJson("/v1/research-compare", payload, "리서치 비교 요청을 처리하지 못했습니다.");
    }

    /** @param {{ action?: "peek" | "consume", seq?: number } | null | undefined} [payload] */
    async function selectionPrompt(payload) {
      if (!payload || payload.action === "peek") {
        let reply;
        try {
          reply = await naruApi("GET", "/v1/selection-prompt");
        } catch (error) {
          return { ok: false, error: `나루 호스트에 연결하지 못했습니다: ${error && error.message ? error.message : error}` };
        }
        const json = reply.json;
        if (json && typeof json === "object" && typeof json.ok === "boolean") {
          return json.ok ? json : { ...json, ok: false, error: json.error || "선택 텍스트 프롬프트를 확인하지 못했습니다." };
        }
        if (reply.status === 403) return { ok: false, error: "나루 호스트가 이 화면의 요청을 허용하지 않았습니다." };
        return { ok: false, error: `나루 호스트가 예상하지 못한 응답을 보냈습니다 (${reply.status}).` };
      }
      return postRestrictedJson("/v1/selection-prompt", payload, "선택 텍스트 프롬프트를 처리하지 못했습니다.");
    }

    /** @param {Record<string, unknown>} payload */
    function frameAction(payload) {
      return postRestrictedJson("/v1/frame", payload, "프레임 동작 요청을 처리하지 못했습니다.");
    }

    naruApi.command = command;
    naruApi.subscribe = subscribe;
    naruApi.upload = upload;
    naruApi.addSessionArtifact = addSessionArtifact;
    naruApi.previewProjectDocument = previewProjectDocument;
    naruApi.updateCheck = updateCheck;
    naruApi.runDiagnostics = runDiagnostics;
    naruApi.vault = vault;
    naruApi.channels = channels;
    naruApi.paymentPolicy = paymentPolicy;
    naruApi.activityDigest = activityDigest;
    naruApi.contextActivity = contextActivity;
    naruApi.pageTranslate = pageTranslate;
    naruApi.extensions = extensions;
    naruApi.mediaPrefs = mediaPrefs;
    naruApi.tabSleep = tabSleep;
    naruApi.adblock = adblock;
    naruApi.browserSettings = browserSettings;
    naruApi.settingsControls = settingsControls;
    naruApi.newtabNavigate = newtabNavigate;
    naruApi.newtabSearch = newtabSearch;
    naruApi.workspaceSessions = workspaceSessions;
    naruApi.readerMode = readerMode;
    naruApi.researchCompare = researchCompare;
    naruApi.selectionPrompt = selectionPrompt;
    naruApi.frame = frameAction;
    naruApi.create = createNaruApi;
    // Kept for the service worker and older callers.
    naruApi.ping = () => naruApi("GET", "/v1/ping");
    return naruApi;
  }

  /** @satisfies {import("./types/naru-api.d.ts").HostApi} */
  const naruApi = createNaruApi();
  (/** @type {typeof globalThis & { naruApi?: typeof naruApi }} */ (root)).naruApi = naruApi;
  // The classic background worker imports this bridge after its global
  // functions have been instantiated. Keep its sender/window checks and
  // in-flight promise. Delegate only the final open/focus call to the host.
  const worker = /** @type {typeof globalThis & {openMiniChat?: () => Promise<boolean>, importScripts?: Function}} */ (root);
  if (typeof worker.importScripts === "function" && worker.location?.pathname === "/background.js" &&
      typeof worker.openMiniChat === "function") {
    worker.openMiniChat = async () => {
      const reply = await naruApi("POST", "/v1/mini-popup-open", {});
      return reply.status === 200 && reply.json?.ok === true;
    };
  }
  if (typeof module === "object" && module.exports) module.exports = { createNaruApi, naruApi, NARU_API };
})(/** @type {typeof globalThis} */ (typeof globalThis !== "undefined" ? globalThis : this));
