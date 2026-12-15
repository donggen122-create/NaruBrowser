// Settings panel for checking NaruBrowser Public GA updates (Track G2).
// Works both as a classic extension script (globalThis.NaruUpdateCheck) and CommonJS module.
/** @param {typeof globalThis} root */
(function (root) {
  "use strict";

  const MAX_URL_LEN = 512;
  const CONTROL_OR_BIDI_RE =
    /[\u0000-\u001f\u007f-\u009f\u061c\u180e\u200b-\u200f\u202a-\u202e\u2060-\u206f\ufeff\ufff9-\ufffb]/;

  /**
   * @typedef {{
   *   ok?: boolean,
   *   status?: string,
   *   currentVersion?: string,
   *   latestVersion?: string,
   *   channel?: string,
   *   publishedAt?: string,
   *   msiBytes?: number,
   *   releaseNotesUrl?: string | null,
   *   configured?: boolean,
   *   updateAvailable?: boolean,
   *   error?: string
   * }} UpdateReply
   */

  /**
   * @typedef {{
   *   doc?: Document,
   *   win?: typeof globalThis,
   *   chrome?: { tabs?: { create?: (props: { url: string }) => Promise<unknown> | unknown } },
   *   api?: { updateCheck?: (payload: { action: "status" | "check" }) => Promise<unknown> }
   * }} UpdatePanelEnv
   */

  /**
   * Checks whether 4 IPv4 octets fall in any loopback, private, link-local,
   * CGNAT, unspecified, multicast, or reserved range.
   * @param {number} a
   * @param {number} b
   * @param {number} c
   * @param {number} d
   * @returns {boolean}
   */
  function isBlockedIpv4Octets(a, b, c, d) {
    if (
      !Number.isInteger(a) || !Number.isInteger(b) || !Number.isInteger(c) || !Number.isInteger(d) ||
      a < 0 || a > 255 || b < 0 || b > 255 || c < 0 || c > 255 || d < 0 || d > 255
    ) {
      return true;
    }
    if (a === 0 || a === 10 || a === 127) return true;
    if (a === 100 && b >= 64 && b <= 127) return true; // 100.64.0.0/10 CGNAT
    if (a === 169 && b === 254) return true; // 169.254.0.0/16 link-local
    if (a === 172 && b >= 16 && b <= 31) return true; // 172.16.0.0/12 private
    if (a === 192 && b === 0 && c === 0) return true; // 192.0.0.0/24 IETF protocol assignments
    if (a === 192 && b === 0 && c === 2) return true; // 192.0.2.0/24 TEST-NET-1
    if (a === 192 && b === 168) return true; // 192.168.0.0/16 private
    if (a === 198 && (b === 18 || b === 19)) return true; // 198.18.0.0/15 benchmarking
    if (a === 198 && b === 51 && c === 100) return true; // 198.51.100.0/24 TEST-NET-2
    if (a === 203 && b === 0 && c === 113) return true; // 203.0.113.0/24 TEST-NET-3
    if (a >= 224) return true; // 224.0.0.0/4 multicast + 240.0.0.0/4 reserved/broadcast
    return false;
  }

  /**
   * Parses a dotted IPv4 literal into 4 octets, or returns null.
   * @param {string} host
   * @returns {[number, number, number, number] | null}
   */
  function parseIpv4Literal(host) {
    const parts = host.split(".");
    if (parts.length !== 4) return null;
    /** @type {number[]} */
    const nums = [];
    for (const part of parts) {
      if (!/^\d{1,3}$/.test(part)) return null;
      const value = Number(part);
      if (value < 0 || value > 255) return null;
      nums.push(value);
    }
    return [nums[0], nums[1], nums[2], nums[3]];
  }

  /**
   * Parses an IPv6 literal (without brackets) into 8 16-bit groups, or returns null.
   * @param {string} raw
   * @returns {number[] | null}
   */
  function parseIpv6Groups(raw) {
    if (!raw || raw.includes("%")) return null;
    const lower = raw.toLowerCase();
    const dbl = lower.split("::");
    if (dbl.length > 2) return null;

    /** @param {string} side */
    function parseSide(side) {
      if (!side) return [];
      const tokens = side.split(":");
      /** @type {number[]} */
      const out = [];
      for (let i = 0; i < tokens.length; i += 1) {
        const tok = tokens[i];
        if (!tok) return null;
        if (tok.includes(".")) {
          if (i !== tokens.length - 1) return null;
          const v4 = parseIpv4Literal(tok);
          if (!v4) return null;
          out.push((v4[0] << 8) | v4[1], (v4[2] << 8) | v4[3]);
        } else {
          if (!/^[0-9a-f]{1,4}$/.test(tok)) return null;
          out.push(parseInt(tok, 16));
        }
      }
      return out;
    }

    const left = parseSide(dbl[0]);
    if (!left) return null;
    if (dbl.length === 1) {
      return left.length === 8 ? left : null;
    }
    const right = parseSide(dbl[1]);
    if (!right) return null;
    const missing = 8 - (left.length + right.length);
    if (missing < 1) return null;
    const zeros = new Array(missing).fill(0);
    return [...left, ...zeros, ...right];
  }

  /**
   * Checks whether an IPv6 literal (without brackets) is loopback, unspecified,
   * unique-local, link-local, site-local, multicast, or maps to a blocked IPv4.
   * @param {string} raw
   * @returns {boolean}
   */
  function isBlockedIpv6Literal(raw) {
    const g = parseIpv6Groups(raw);
    if (!g) return true; // Fail closed on unparseable IPv6
    const allZeroPrefix6 = g[0] === 0 && g[1] === 0 && g[2] === 0 && g[3] === 0 && g[4] === 0 && g[5] === 0;
    if (allZeroPrefix6 && g[6] === 0 && (g[7] === 0 || g[7] === 1)) return true; // :: or ::1
    if ((g[0] & 0xfe00) === 0xfc00) return true; // fc00::/7
    if ((g[0] & 0xffc0) === 0xfe80) return true; // fe80::/10
    if ((g[0] & 0xffc0) === 0xfec0) return true; // fec0::/10
    if ((g[0] & 0xff00) === 0xff00) return true; // ff00::/8 multicast
    if (g[0] === 0x0064 && g[1] === 0xff9b && g[2] === 0 && g[3] === 0 && g[4] === 0 && g[5] === 0) return true; // 64:ff9b::/96 NAT64
    if (g[0] === 0x0064 && g[1] === 0xff9b && g[2] === 0x0001) return true; // 64:ff9b:1::/48 NAT64 local-use
    if (g[0] === 0x2001 && g[1] === 0x0000) return true; // 2001::/32 Teredo
    if (g[0] === 0x2001 && g[1] === 0x0db8) return true; // 2001:db8::/32 Documentation
    if (g[0] === 0x2002) return true; // 2002::/16 6to4

    const isV4Mapped =
      g[0] === 0 && g[1] === 0 && g[2] === 0 && g[3] === 0 && g[4] === 0 && g[5] === 0xffff;
    if (isV4Mapped || allZeroPrefix6) {
      return isBlockedIpv4Octets((g[6] >> 8) & 0xff, g[6] & 0xff, (g[7] >> 8) & 0xff, g[7] & 0xff);
    }
    return false;
  }

  /**
   * Validates that a release notes URL is a public HTTPS URL without userinfo,
   * control/BiDi characters, local/internal hostnames, or non-public IP literals.
   * @param {unknown} raw
   * @returns {boolean}
   */
  function isSafeReleaseNotesUrl(raw) {
    if (typeof raw !== "string" || raw.length === 0 || raw.length > MAX_URL_LEN) {
      return false;
    }
    if (raw !== raw.trim() || CONTROL_OR_BIDI_RE.test(raw)) {
      return false;
    }
    /** @type {URL} */
    let parsed;
    try {
      parsed = new URL(raw);
    } catch {
      return false;
    }
    if (parsed.protocol !== "https:") return false;
    if (parsed.username !== "" || parsed.password !== "") return false;

    const rawHost = parsed.hostname;
    if (!rawHost) return false;
    if (rawHost.startsWith("[") && rawHost.endsWith("]")) {
      return !isBlockedIpv6Literal(rawHost.slice(1, -1));
    }

    const host = rawHost.replace(/\.+$/, "").toLowerCase();
    if (!host) return false;
    if (
      host === "localhost" ||
      host.endsWith(".localhost") ||
      host.endsWith(".local") ||
      host.endsWith(".internal")
    ) {
      return false;
    }
    const ipv4 = parseIpv4Literal(host);
    if (ipv4) {
      return !isBlockedIpv4Octets(ipv4[0], ipv4[1], ipv4[2], ipv4[3]);
    }
    if (host.includes(":")) {
      return !isBlockedIpv6Literal(host);
    }
    if (!host.includes(".")) {
      return false;
    }
    return true;
  }

  /**
   * Formats byte counts into readable Korean/SI-binary labels.
   * @param {unknown} bytes
   * @returns {string}
   */
  function formatBytes(bytes) {
    if (typeof bytes !== "number" || !Number.isFinite(bytes) || bytes < 0) return "";
    if (bytes >= 1024 * 1024) {
      return `${(bytes / (1024 * 1024)).toFixed(1)} MiB`;
    }
    if (bytes >= 1024) {
      return `${(bytes / 1024).toFixed(1)} KiB`;
    }
    return `${Math.round(bytes)} B`;
  }

  /**
   * Normalizes a host bridge response object.
   * @param {unknown} raw
   * @returns {UpdateReply | null}
   */
  function unwrapReply(raw) {
    if (!raw || typeof raw !== "object") return null;
    const obj = /** @type {Record<string, unknown>} */ (raw);
    if (typeof obj.ok === "boolean") {
      return /** @type {UpdateReply} */ (obj);
    }
    if (obj.json && typeof obj.json === "object" && typeof (/** @type {Record<string, unknown>} */ (obj.json)).ok === "boolean") {
      return /** @type {UpdateReply} */ (obj.json);
    }
    return null;
  }

  /**
   * @typedef {"loading" | "checking" | "configured" | "unconfigured" | "up_to_date" | "update_available" | "error"} UpdateStatus
   * @typedef {{currentVersion: string, status: UpdateStatus, message: string, busy: boolean, buttonLabel: string}} UpdateView
   */

  /**
   * Reads the installed version on mount and checks for releases on demand.
   * The host bridge owns the request. The signal ends updates to the view.
   * @param {{api?: UpdatePanelEnv["api"], signal?: AbortSignal, onChange: (view: UpdateView, reply: UpdateReply | null) => void}} options
   */
  function createController({ api, signal, onChange }) {
    let disposed = false;
    let busy = false;
    let currentVersion = "";

    /** @param {UpdateStatus} status @param {string} message @param {UpdateReply | null} [reply] */
    function publish(status, message, reply = null) {
      onChange({
        currentVersion,
        status,
        message,
        busy,
        buttonLabel: status === "checking" ? "확인 중…" : status === "error" ? "다시 시도" : "업데이트 확인",
      }, reply);
    }

    /** @param {"status" | "check"} action */
    async function runAction(action) {
      if (disposed || signal?.aborted || busy) return null;
      if (typeof api?.updateCheck !== "function") {
        publish("error", "업데이트 확인 기능을 사용할 수 없습니다.");
        return null;
      }
      busy = true;
      if (action === "status") publish("loading", "업데이트 상태를 확인하는 중입니다.");
      else publish("checking", "업데이트를 확인하는 중입니다.");

      /** @type {UpdateReply | null} */
      let reply;
      try {
        reply = unwrapReply(await api.updateCheck({ action }));
      } catch {
        if (!disposed && !signal?.aborted) {
          busy = false;
          publish("error", "업데이트 서버 또는 호스트에 연결하지 못했습니다.");
        }
        return null;
      }
      if (disposed || signal?.aborted) return null;
      busy = false;
      if (!reply) {
        publish("error", "업데이트 응답 형식이 올바르지 않습니다.");
        return null;
      }
      if (reply.ok !== true) {
        const message = typeof reply.error === "string" ? reply.error.trim() : "";
        publish("error", message || "업데이트를 확인하지 못했습니다.");
        return reply;
      }
      const reportedVersion = typeof reply.currentVersion === "string" ? reply.currentVersion.trim() : "";
      const latestVersion = typeof reply.latestVersion === "string" ? reply.latestVersion.trim() : "";
      if (reportedVersion) currentVersion = reportedVersion;
      switch (reply.status) {
        case "unconfigured":
          publish("unconfigured", "이 빌드에는 업데이트 매니페스트 주소가 설정되어 있지 않습니다.");
          break;
        case "configured":
          if (action === "status") {
            publish("configured", "업데이트 확인을 눌러 최신 버전을 확인할 수 있습니다.");
            break;
          }
          publish("error", "업데이트 확인 결과를 받지 못했습니다.");
          break;
        case "up_to_date":
          if (action === "check" && reportedVersion && latestVersion && reply.updateAvailable !== true) {
            publish("up_to_date", `최신 버전입니다 (v${currentVersion}).`);
            break;
          }
          publish("error", "업데이트 확인 결과를 받지 못했습니다.");
          break;
        case "update_available":
          if (action === "check" && reportedVersion && latestVersion && reply.updateAvailable !== false) {
            publish("update_available", `새 버전 v${latestVersion}을 사용할 수 있습니다.`, reply);
            break;
          }
          publish("error", "업데이트 확인 결과를 받지 못했습니다.");
          break;
        default:
          publish("error", "업데이트 상태를 확인하지 못했습니다.");
      }
      return reply;
    }

    return {
      ready: runAction("status"),
      refreshStatus: () => runAction("status"),
      checkNow: () => runAction("check"),
      destroy() {
        disposed = true;
      },
    };
  }

  /**
   * Builds the update-check panel for the Settings -> About section.
   * Uses only document.createElement and textContent.
   * @param {UpdatePanelEnv} [env]
   */
  function createPanel(env) {
    const ctx = env || {};
    const win = ctx.win || root;
    const doc = ctx.doc || (/** @type {any} */ (win)).document;
    const chromeApi = ctx.chrome || (/** @type {any} */ (win)).chrome;
    const hostApi = ctx.api || (/** @type {any} */ (win)).naruApi;

    const el = doc.createElement("div");
    el.className = "update-check-panel";
    el.setAttribute("data-role", "update-check-panel");

    const versionLine = doc.createElement("p");
    versionLine.className = "update-check-version";
    versionLine.setAttribute("data-role", "update-check-version");
    versionLine.textContent = "업데이트 상태를 확인하는 중입니다.";

    const statusLine = doc.createElement("p");
    statusLine.className = "update-check-status muted";
    statusLine.setAttribute("data-role", "update-check-status");
    statusLine.setAttribute("aria-live", "polite");
    statusLine.textContent = "";

    const detailLine = doc.createElement("p");
    detailLine.className = "update-check-detail muted";
    detailLine.setAttribute("data-role", "update-check-detail");
    detailLine.hidden = true;

    const errorLine = doc.createElement("p");
    errorLine.className = "update-check-error";
    errorLine.setAttribute("data-role", "update-check-error");
    errorLine.hidden = true;

    const actions = doc.createElement("div");
    actions.className = "update-check-actions";

    const checkBtn = doc.createElement("button");
    checkBtn.type = "button";
    checkBtn.className = "ui-button ui-button--outline";
    checkBtn.setAttribute("data-role", "update-check-button");
    checkBtn.textContent = "업데이트 확인";

    const notesBtn = doc.createElement("button");
    notesBtn.type = "button";
    notesBtn.className = "ui-button ui-button--outline";
    notesBtn.setAttribute("data-role", "update-release-notes");
    notesBtn.textContent = "릴리스 노트 열기";
    notesBtn.hidden = true;

    actions.appendChild(checkBtn);
    actions.appendChild(notesBtn);
    el.appendChild(versionLine);
    el.appendChild(statusLine);
    el.appendChild(detailLine);
    el.appendChild(errorLine);
    el.appendChild(actions);

    let busy = false;
    let disposed = false;
    /** @type {string | null} */
    let safeReleaseNotesUrl = null;

    /** @param {string} msg */
    function showError(msg) {
      errorLine.textContent = msg;
      errorLine.hidden = !msg;
    }

    /** @param {string} msg */
    function setDetail(msg) {
      detailLine.textContent = msg;
      detailLine.hidden = !msg;
    }

    /** @param {unknown} candidate */
    function setReleaseNotesUrl(candidate) {
      if (isSafeReleaseNotesUrl(candidate)) {
        safeReleaseNotesUrl = /** @type {string} */ (candidate);
        notesBtn.hidden = false;
      } else {
        safeReleaseNotesUrl = null;
        notesBtn.hidden = true;
      }
    }

    function updateControls() {
      checkBtn.disabled = busy || disposed;
      notesBtn.disabled = busy || disposed || !safeReleaseNotesUrl;
    }

    /** @param {UpdateView} view @param {UpdateReply | null} reply */
    function applyView(view, reply) {
      busy = view.busy;
      checkBtn.textContent = view.buttonLabel;
      if (view.currentVersion) versionLine.textContent = `현재 버전: v${view.currentVersion}`;
      else if (!view.busy) versionLine.textContent = "현재 버전을 확인할 수 없습니다.";
      statusLine.textContent = view.status === "error" ? "업데이트 확인에 실패했습니다." : view.message;
      showError(view.status === "error" ? view.message : "");
      setDetail("");
      setReleaseNotesUrl(null);

      if (reply) {
        /** @type {string[]} */
        const parts = [];
        if (typeof reply.channel === "string" && reply.channel) {
          parts.push(reply.channel === "stable" ? "정식 채널" : reply.channel === "beta" ? "베타 채널" : reply.channel);
        }
        if (typeof reply.publishedAt === "string" && reply.publishedAt) {
          parts.push(`배포일: ${reply.publishedAt}`);
        }
        const sizeLabel = formatBytes(reply.msiBytes);
        if (sizeLabel) {
          parts.push(`설치 파일 크기: ${sizeLabel}`);
        }
        if (parts.length > 0) {
          setDetail(parts.join(" · "));
        }
        setReleaseNotesUrl(reply.releaseNotesUrl);
      }
      updateControls();
    }

    const controller = createController({ api: hostApi, onChange: applyView });
    checkBtn.addEventListener("click", /** @param {Event} event */ (event) => {
      if (!event || event.isTrusted !== true) return;
      return controller.checkNow();
    });

    notesBtn.addEventListener("click", /** @param {Event} event */ async (event) => {
      if (!event || event.isTrusted !== true) return;
      if (!safeReleaseNotesUrl || !isSafeReleaseNotesUrl(safeReleaseNotesUrl)) {
        showError("릴리스 노트 주소가 보안 정책에 맞지 않아 열 수 없습니다.");
        return;
      }
      try {
        if (!chromeApi || !chromeApi.tabs || typeof chromeApi.tabs.create !== "function") {
          showError("새 탭에서 릴리스 노트를 열 수 없습니다.");
          return;
        }
        await chromeApi.tabs.create({ url: safeReleaseNotesUrl });
      } catch {
        if (!disposed) {
          showError("릴리스 노트를 열지 못했습니다.");
        }
      }
    });

    return {
      el,
      ready: controller.ready,
      refreshStatus: controller.refreshStatus,
      checkNow: controller.checkNow,
      destroy() {
        controller.destroy();
        disposed = true;
        safeReleaseNotesUrl = null;
        updateControls();
      },
    };
  }

  const exported = {
    createController,
    createPanel,
    create: createPanel,
    isSafeReleaseNotesUrl,
    formatBytes,
  };

  (/** @type {any} */ (root)).NaruUpdateCheck = exported;
  if (typeof module === "object" && module.exports) {
    module.exports = exported;
  }
})(/** @type {typeof globalThis} */ (typeof globalThis !== "undefined" ? globalThis : this));
