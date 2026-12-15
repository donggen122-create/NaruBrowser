// Routine Webhooks & Channel Bridge UI Panel (NaruBrowser v1.1.0, Track 2).
// Pure DOM builder (createElement + textContent + replaceChildren), zero raw API paths,
// trusted user activation gates on all mutating actions, and client-side public HTTPS SSRF pre-check.
// Works in browser pages via globalThis.NaruChannelsPanel and in Node tests via CommonJS.
/**
 * @typedef {object} ChannelConfig
 * @property {string} id
 * @property {string} kind
 * @property {string} label
 * @property {string | null} [outbound_url]
 * @property {string[]} [sender_allowlist]
 * @property {string | null} [plugin_exe_path]
 * @property {string | null} [plugin_sha256]
 * @property {string | null} [project_id]
 * @property {string | null} [session_id]
 * @property {string | null} [vault_secret_name]
 */
/** @typedef {ChannelConfig & { enabled: boolean }} ChannelConnector */

/** @param {typeof globalThis} root */
(function (root) {
  "use strict";

  const CHANNEL_KINDS = Object.freeze([
    { value: "slack", label: "Slack" },
    { value: "telegram", label: "Telegram" },
    { value: "discord", label: "Discord" },
    { value: "generic_webhook", label: "일반 웹훅" },
  ]);

  const WEBHOOK_EXECUTION_CEILING_TEXT = "읽기 전용 · 자동 승인 차단 상한 적용";

  const WEBHOOK_SOURCE_PRESETS = Object.freeze({
    slack: Object.freeze({
      value: "slack",
      label: "Slack",
      hookIdPlaceholder: "웹훅 ID (예: hook_slack_ops)",
      labelPlaceholder: "웹훅 이름 (예: Slack 알림)",
      hint: "Slack: X-Slack-Signature(v0=HMAC-SHA256) 및 X-Slack-Request-Timestamp 서명을 검증하며, 이벤트·슬래시 JSON 본문이 읽기 전용 루틴 트리거로 전달됩니다.",
    }),
    telegram: Object.freeze({
      value: "telegram",
      label: "Telegram",
      hookIdPlaceholder: "웹훅 ID (예: hook_telegram_bot)",
      labelPlaceholder: "웹훅 이름 (예: Telegram 봇)",
      hint: "Telegram: X-Telegram-Bot-Api-Secret-Token 헤더의 비밀 토큰을 검증하며, Bot Update JSON 페이로드가 읽기 전용 루틴 트리거로 전달됩니다.",
    }),
    discord: Object.freeze({
      value: "discord",
      label: "Discord",
      hookIdPlaceholder: "웹훅 ID (예: hook_discord_ops)",
      labelPlaceholder: "웹훅 이름 (예: Discord 알림)",
      hint: "Discord: X-Signature-Ed25519·X-Signature-Timestamp 서명 또는 공유 시크릿 검증을 사용하며, Interaction·Webhook JSON이 읽기 전용 루틴으로 전달됩니다.",
    }),
    generic_webhook: Object.freeze({
      value: "generic_webhook",
      label: "일반 웹훅",
      hookIdPlaceholder: "웹훅 ID (예: hook_ci)",
      labelPlaceholder: "웹훅 이름",
      hint: "일반 웹훅: X-Naru-Signature(HMAC-SHA256) 서명과 X-Naru-Delivery-Id 중복 방지 키를 권장하며, JSON 페이로드가 읽기 전용 루틴 트리거로 전달됩니다.",
    }),
  });

  const MAX_URL_BYTES = 2048;
  const MAX_PLUGIN_EXE_PATH_BYTES = 1024;
  const BIDI_OR_CONTROL_RE =
    /[\u{0000}-\u{001F}\u{007F}-\u{009F}\u{00AD}\u{061C}\u{180E}\u{200B}-\u{200F}\u{202A}-\u{202E}\u{2060}-\u{206F}\u{FEFF}\u{E0000}-\u{E007F}]/u;

  /**
   * Strips ASCII control characters (except newline and tab) and BiDi/format/tag characters
   * for safe UI text display.
   * @param {unknown} value
   * @returns {string}
   */
  function sanitizeDisplayText(value) {
    const raw = typeof value === "string" ? value : String(value ?? "");
    return raw.replace(
      /[\u{0000}-\u{0008}\u{000B}\u{000C}\u{000E}-\u{001F}\u{007F}-\u{009F}\u{00AD}\u{061C}\u{180E}\u{200B}-\u{200F}\u{202A}-\u{202E}\u{2060}-\u{206F}\u{FEFF}\u{E0000}-\u{E007F}]/gu,
      ""
    );
  }

  /**
   * Verifies that a user-initiated DOM event is trusted and has active user activation.
   * @param {Event | { isTrusted?: boolean } | null | undefined} event
   * @param {{ navigator?: { userActivation?: { isActive?: boolean } } } | null | undefined} win
   * @returns {boolean}
   */
  function isTrustedActivation(event, win) {
    if (!event || event.isTrusted !== true) {
      return false;
    }
    return win?.navigator?.userActivation?.isActive === true;
  }

  /**
   * Parses a dotted-quad IPv4 literal, returning 4 octets or null.
   * @param {string} host
   * @returns {[number, number, number, number] | null}
   */
  function parseIpv4(host) {
    const parts = host.split(".");
    if (parts.length !== 4) return null;
    /** @type {number[]} */
    const octets = [];
    for (const part of parts) {
      if (!/^\d{1,3}$/.test(part)) return null;
      const num = Number(part);
      if (!Number.isInteger(num) || num < 0 || num > 255) return null;
      octets.push(num);
    }
    return [octets[0], octets[1], octets[2], octets[3]];
  }

  /**
   * Checks whether an IPv4 address is publicly routable.
   * @param {[number, number, number, number]} octets
   * @returns {boolean}
   */
  function isPublicIpv4(octets) {
    const [a, b, c] = octets;
    if (a === 0 || a === 10 || a === 127 || a >= 224) return false;
    if (a === 100 && b >= 64 && b <= 127) return false;
    if (a === 169 && b === 254) return false;
    if (a === 172 && b >= 16 && b <= 31) return false;
    if (a === 192 && b === 168) return false;
    if (a === 192 && b === 0 && (c === 0 || c === 2)) return false;
    if (a === 192 && b === 88 && c === 99) return false;
    if (a === 198 && (b === 18 || b === 19)) return false;
    if (a === 198 && b === 51 && c === 100) return false;
    if (a === 203 && b === 0 && c === 113) return false;
    return true;
  }

  /**
   * Expands an IPv6 literal (without brackets) into 8 16-bit segments, or returns null.
   * @param {string} host
   * @returns {number[] | null}
   */
  function parseIpv6(host) {
    let input = host.toLowerCase();
    // Handle embedded IPv4 suffix (e.g. ::ffff:127.0.0.1)
    const lastColon = input.lastIndexOf(":");
    if (lastColon !== -1 && input.slice(lastColon + 1).includes(".")) {
      const v4 = parseIpv4(input.slice(lastColon + 1));
      if (!v4) return null;
      const hi = ((v4[0] << 8) | v4[1]).toString(16);
      const lo = ((v4[2] << 8) | v4[3]).toString(16);
      input = input.slice(0, lastColon + 1) + hi + ":" + lo;
    }

    const halves = input.split("::");
    if (halves.length > 2) return null;
    const left = halves[0] ? halves[0].split(":") : [];
    const right = halves.length === 2 && halves[1] ? halves[1].split(":") : [];
    const missing = 8 - (left.length + right.length);
    if (halves.length === 1 && left.length !== 8) return null;
    if (halves.length === 2 && missing < 0) return null;

    /** @type {number[]} */
    const segs = [];
    for (const part of left) {
      if (!/^[0-9a-f]{1,4}$/.test(part)) return null;
      segs.push(parseInt(part, 16));
    }
    if (halves.length === 2) {
      for (let i = 0; i < missing; i += 1) segs.push(0);
    }
    for (const part of right) {
      if (!/^[0-9a-f]{1,4}$/.test(part)) return null;
      segs.push(parseInt(part, 16));
    }
    return segs.length === 8 ? segs : null;
  }

  /**
   * Checks whether an IPv6 address (8 16-bit segments) is publicly routable.
   * @param {number[]} s
   * @returns {boolean}
   */
  function isPublicIpv6(s) {
    // Unspecified, loopback, IPv4-compatible (::/96)
    if (s[0] === 0 && s[1] === 0 && s[2] === 0 && s[3] === 0 && s[4] === 0 && s[5] === 0) {
      return false;
    }
    // IPv4-mapped (::ffff:0:0/96) and IPv4-translated (::ffff:0:0:0/96)
    if (s[0] === 0 && s[1] === 0 && s[2] === 0 && s[3] === 0 && s[4] === 0 && s[5] === 0xffff) {
      return false;
    }
    if (s[0] === 0 && s[1] === 0 && s[2] === 0 && s[3] === 0 && s[4] === 0xffff && s[5] === 0) {
      return false;
    }
    // NAT64 (64:ff9b::/96 and 64:ff9b:1::/48)
    if (s[0] === 0x0064 && s[1] === 0xff9b && s[2] === 0 && s[3] === 0 && s[4] === 0 && s[5] === 0) {
      return false;
    }
    if (s[0] === 0x0064 && s[1] === 0xff9b && s[2] === 0x0001) {
      return false;
    }
    // Discard (100::/64)
    if (s[0] === 0x0100 && s[1] === 0 && s[2] === 0 && s[3] === 0) {
      return false;
    }
    // ULA (fc00::/7), link-local (fe80::/10), site-local (fec0::/10), multicast (ff00::/8)
    if ((s[0] & 0xfe00) === 0xfc00) return false;
    if ((s[0] & 0xffc0) === 0xfe80 || (s[0] & 0xffc0) === 0xfec0) return false;
    if ((s[0] & 0xff00) === 0xff00) return false;
    // Teredo (2001::/32), IETF special-purpose (2001:1::/32, 2001:3::/32, 2001:4:112::/48),
    // benchmark (2001:2::/48), ORCHID (2001:10::/28, 2001:20::/28), doc (2001:db8::/32), 6to4 (2002::/16), RFC 9637 doc (3fff::/20)
    if (s[0] === 0x2001 && s[1] === 0x0000) return false;
    if (s[0] === 0x2001 && (s[1] === 0x0001 || s[1] === 0x0003)) return false;
    if (s[0] === 0x2001 && s[1] === 0x0004 && s[2] === 0x0112) return false;
    if (s[0] === 0x2001 && s[1] === 0x0002 && s[2] === 0x0000) return false;
    if (s[0] === 0x2001 && ((s[1] & 0xfff0) === 0x0010 || (s[1] & 0xfff0) === 0x0020)) return false;
    if (s[0] === 0x2001 && s[1] === 0x0db8) return false;
    if (s[0] === 0x2002) return false;
    if (s[0] === 0x3fff && (s[1] & 0xf000) === 0x0000) return false;
    // Global unicast 2000::/3 only
    return (s[0] & 0xe000) === 0x2000;
  }

  /**
   * Client-side public HTTPS SSRF pre-validation (mirrors server/Rust guard).
   * @param {string} raw
   * @returns {{ ok: true, url: string } | { ok: false, error: string }}
   */
  function validatePublicHttpsUrl(raw) {
    if (typeof raw !== "string") {
      return { ok: false, error: "URL 문자열이 필요합니다." };
    }
    const trimmed = raw.trim();
    const urlByteLen =
      typeof TextEncoder === "function" ? new TextEncoder().encode(trimmed).length : trimmed.length;
    if (!trimmed || urlByteLen > MAX_URL_BYTES) {
      return { ok: false, error: "URL 길이가 허용 범위(1..=2048바이트)를 벗어났습니다." };
    }
    if (BIDI_OR_CONTROL_RE.test(trimmed)) {
      return { ok: false, error: "URL에 허용되지 않는 제어 문자 또는 방향 문자가 있습니다." };
    }
    /** @type {URL} */
    let parsed;
    try {
      parsed = new URL(trimmed);
    } catch {
      return { ok: false, error: "올바른 URL 형식이 아닙니다." };
    }
    if (parsed.protocol !== "https:") {
      return { ok: false, error: "공개 HTTPS 주소(https://)만 등록할 수 있습니다." };
    }
    if (parsed.username || parsed.password) {
      return { ok: false, error: "URL에 사용자 자격 증명(userinfo)을 포함할 수 없습니다." };
    }
    if (parsed.port === "0") {
      return { ok: false, error: "유효하지 않은 포트 번호입니다." };
    }
    const hostname = parsed.hostname.toLowerCase();
    if (!hostname || hostname.endsWith(".")) {
      return { ok: false, error: "유효하지 않은 호스트명입니다." };
    }

    // IPv6 literal
    if (hostname.startsWith("[") && hostname.endsWith("]")) {
      const inner = hostname.slice(1, -1);
      const segs = parseIpv6(inner);
      if (!segs || !isPublicIpv6(segs)) {
        return { ok: false, error: "사설·루프백·예약 IPv6 주소는 차단됩니다." };
      }
      return { ok: true, url: parsed.toString() };
    }

    // IPv4 literal
    const v4 = parseIpv4(hostname);
    if (v4) {
      if (!isPublicIpv4(v4)) {
        return { ok: false, error: "사설·루프백·예약 IPv4 주소는 차단됩니다." };
      }
      return { ok: true, url: parsed.toString() };
    }

    // Domain checks
    if (
      !hostname.includes(".") ||
      hostname === "localhost" ||
      hostname.endsWith(".localhost") ||
      hostname.endsWith(".local") ||
      hostname.endsWith(".internal") ||
      hostname.endsWith(".home.arpa") ||
      hostname.endsWith(".localdomain") ||
      hostname.endsWith(".lan")
    ) {
      return { ok: false, error: "로컬 또는 내부 도메인은 등록할 수 없습니다." };
    }

    return { ok: true, url: parsed.toString() };
  }

  /**
   * Client-side pre-validation for local isolated plugin `.exe` paths (mirrors Rust guard).
   * @param {string} raw
   * @returns {{ ok: true, path: string | null } | { ok: false, error: string }}
   */
  function validatePluginExePath(raw) {
    if (raw == null) {
      return { ok: true, path: null };
    }
    if (typeof raw !== "string") {
      return { ok: false, error: "플러그인 실행 파일 경로 문자열이 필요합니다." };
    }
    const trimmed = raw.trim();
    if (!trimmed) {
      return { ok: true, path: null };
    }
    const utf8ByteLen =
      typeof TextEncoder === "function" ? new TextEncoder().encode(trimmed).length : trimmed.length;
    if (utf8ByteLen > MAX_PLUGIN_EXE_PATH_BYTES) {
      return { ok: false, error: "플러그인 실행 파일 경로가 너무 깁니다(최대 1024바이트)." };
    }
    if (BIDI_OR_CONTROL_RE.test(trimmed)) {
      return { ok: false, error: "플러그인 경로에 허용되지 않는 제어 또는 방향 문자가 있습니다." };
    }
    if (trimmed.startsWith("\\\\") || trimmed.startsWith("/")) {
      return { ok: false, error: "UNC/네트워크 및 루트 상대 경로는 허용되지 않습니다." };
    }
    if (!/^[A-Za-z]:[\\/]/.test(trimmed)) {
      return { ok: false, error: "로컬 디스크 절대 경로(예: C:\\...\\plugin.exe)만 허용됩니다." };
    }
    const tail = trimmed.slice(2);
    if (tail.includes(":")) {
      return { ok: false, error: "NTFS 대체 데이터 스트림(:) 경로는 허용되지 않습니다." };
    }
    const segments = tail.split(/[\\/]+/);
    if (segments.some((seg) => seg === "..")) {
      return { ok: false, error: "플러그인 경로에 상위 디렉터리 참조(..)는 허용되지 않습니다." };
    }
    const baseName = segments[segments.length - 1] || "";
    if (baseName.toLowerCase() === ".exe" || !/\.exe$/i.test(baseName)) {
      return { ok: false, error: "플러그인 실행 파일은 유효한 파일명의 .exe 확장자여야 합니다." };
    }
    return { ok: true, path: trimmed };
  }

  /**
   * @param {unknown} raw
   * @returns {{ ok: true, id: string | null } | { ok: false, error: string }}
   */
  function validateOptionalRoutingId(raw) {
    if (raw == null) {
      return { ok: true, id: null };
    }
    if (typeof raw !== "string") {
      return { ok: false, error: "연결 대상 ID 문자열이 필요합니다." };
    }
    const trimmed = raw.trim();
    if (!trimmed) {
      return { ok: true, id: null };
    }
    if (trimmed.length > 64 || trimmed.includes("..") || !/^[A-Za-z0-9._:-]+$/.test(trimmed)) {
      return {
        ok: false,
        error: "연결 프로젝트/세션 ID는 1..=64자의 영문·숫자·-·_·.·:만 허용됩니다.",
      };
    }
    return { ok: true, id: trimmed };
  }

  /**
   * Validates a Vault entry reference name (rejects path traversal, control chars, and raw token prefixes).
   * @param {unknown} raw
   * @returns {{ ok: true, name: string | null } | { ok: false, error: string }}
   */
  function validateVaultSecretName(raw) {
    if (raw == null) {
      return { ok: true, name: null };
    }
    if (typeof raw !== "string") {
      return { ok: false, error: "Vault 비밀 참조 이름 문자열이 필요합니다." };
    }
    const trimmed = raw.trim();
    if (!trimmed) {
      return { ok: true, name: null };
    }
    if (
      trimmed.length > 64 ||
      BIDI_OR_CONTROL_RE.test(raw) ||
      trimmed.includes("/") ||
      trimmed.includes("\\") ||
      trimmed.includes("..")
    ) {
      return { ok: false, error: "유효하지 않은 Vault 비밀 참조 이름입니다." };
    }
    const lower = trimmed.toLowerCase();
    if (
      lower.startsWith("xoxb-") ||
      lower.startsWith("xoxp-") ||
      lower.startsWith("ghp_") ||
      lower.startsWith("sk-") ||
      lower.startsWith("bearer ")
    ) {
      return {
        ok: false,
        error: "비밀 원문이 아닌 Vault 항목 이름만 입력해 주세요.",
      };
    }
    return { ok: true, name: trimmed };
  }

  /**
   * Masks webhook/bot bearer tokens in URL paths and queries for safe UI display.
   * @param {string} raw
   * @returns {string}
   */
  function maskOutboundUrl(raw) {
    try {
      const parsed = new URL(String(raw || "").trim());
      return `${sanitizeDisplayText(parsed.origin)}/•••`;
    } catch {
      return "설정됨 (마스킹됨)";
    }
  }

  /**
   * Helper to build an element with optional className and textContent.
   * @template {keyof HTMLElementTagNameMap} Tag
   * @param {Document} doc
   * @param {Tag} tag
   * @param {{ className?: string, text?: string, attrs?: Record<string, string> }} [opts]
   * @returns {HTMLElementTagNameMap[Tag]}
   */
  function el(doc, tag, opts = {}) {
    const node = doc.createElement(tag);
    if (opts.className) {
      node.className = opts.className;
    }
    if (opts.text !== undefined) {
      node.textContent = opts.text;
    }
    if (opts.attrs) {
      for (const [k, v] of Object.entries(opts.attrs)) {
        node.setAttribute(k, v);
      }
    }
    return node;
  }

  /**
   * Renders the webhook triggers list (never displays signing secrets).
   * @param {Document} doc
   * @param {Array<{ hook_id: string, label: string, routine_id: string, enabled: boolean }>} webhooks
   * @param {{ onToggle: (event: Event, hook: any) => void, onDelete: (event: Event, hookId: string) => void }} handlers
   * @returns {HTMLElement}
   */
  function renderWebhooksList(doc, webhooks, handlers) {
    const list = el(doc, "ul", { className: "naru-webhooks-list" });
    if (!Array.isArray(webhooks) || webhooks.length === 0) {
      list.append(
        el(doc, "li", {
          className: "naru-empty-row",
          text: "등록된 웹훅 트리거가 없습니다.",
        })
      );
      return list;
    }
    for (const hook of webhooks) {
      const item = el(doc, "li", {
        className: "naru-webhook-item",
        attrs: { "data-hook-id": sanitizeDisplayText(hook.hook_id) },
      });
      const title = el(doc, "strong", {
        className: "naru-webhook-label",
        text: sanitizeDisplayText(hook.label),
      });
      const meta = el(doc, "span", {
        className: "naru-webhook-meta",
        text: `ID: ${sanitizeDisplayText(hook.hook_id)} · 루틴: ${sanitizeDisplayText(
          hook.routine_id
        )} · ${hook.enabled ? "활성" : "비활성"}`,
      });
      const ceilingBadge = el(doc, "span", {
        className: "naru-webhook-ceiling-badge",
        text: WEBHOOK_EXECUTION_CEILING_TEXT,
        attrs: { "data-role": "webhook-ceiling-badge" },
      });
      const toggleBtn = el(doc, "button", {
        className: "naru-btn-toggle-webhook",
        text: hook.enabled ? "일시 중지" : "활성화",
        attrs: { type: "button", "data-action": "toggle-webhook" },
      });
      toggleBtn.addEventListener("click", (event) => handlers.onToggle(event, hook));

      const deleteBtn = el(doc, "button", {
        className: "naru-btn-delete-webhook",
        text: "삭제",
        attrs: { type: "button", "data-action": "delete-webhook" },
      });
      deleteBtn.addEventListener("click", (event) => handlers.onDelete(event, hook.hook_id));

      item.append(title, meta, ceilingBadge, toggleBtn, deleteBtn);
      list.append(item);
    }
    return list;
  }

  /**
   * Renders configured channel connectors with sender allowlist badges and isolated plugin controls.
   * @param {Document} doc
   * @param {ChannelConnector[]} channels
   * @param {{ onDelete: (event: Event, channelId: string) => void, onPluginHealth?: (event: Event, channelId: string) => void }} handlers
   * @returns {HTMLElement}
   */
  function renderChannelsList(doc, channels, handlers) {
    const list = el(doc, "ul", { className: "naru-channels-list" });
    if (!Array.isArray(channels) || channels.length === 0) {
      list.append(
        el(doc, "li", {
          className: "naru-empty-row",
          text: "연결된 채널 커넥터가 없습니다.",
        })
      );
      return list;
    }
    for (const ch of channels) {
      const item = el(doc, "li", {
        className: "naru-channel-item",
        attrs: { "data-channel-id": sanitizeDisplayText(ch.id) },
      });
      const title = el(doc, "strong", {
        className: "naru-channel-label",
        text: `${sanitizeDisplayText(ch.label)} (${sanitizeDisplayText(ch.kind)})`,
      });
      const urlNode = el(doc, "div", {
        className: "naru-channel-url",
        text: ch.outbound_url
          ? `대상 URL: ${maskOutboundUrl(ch.outbound_url)}`
          : "대상 URL: 미지정",
      });
      const allowlist = Array.isArray(ch.sender_allowlist) ? ch.sender_allowlist : [];
      const allowNode = el(doc, "div", {
        className: "naru-channel-allowlist",
        text:
          allowlist.length > 0
            ? `허용 발신자: ${allowlist.map(sanitizeDisplayText).join(", ")}`
            : "허용 발신자: 미설정 (수신 차단)",
      });
      const pluginPath =
        typeof ch.plugin_exe_path === "string" && ch.plugin_exe_path.trim().length > 0
          ? ch.plugin_exe_path.trim()
          : null;
      const pluginNode = el(doc, "div", {
        className: "naru-channel-plugin",
        text: pluginPath
          ? `격리 플러그인: ${sanitizeDisplayText(pluginPath)}`
          : "격리 플러그인: 기본 내장 전송",
      });
      const routeParts = [];
      if (typeof ch.project_id === "string" && ch.project_id.trim()) {
        routeParts.push(`프로젝트=${sanitizeDisplayText(ch.project_id.trim())}`);
      }
      if (typeof ch.session_id === "string" && ch.session_id.trim()) {
        routeParts.push(`세션=${sanitizeDisplayText(ch.session_id.trim())}`);
      }
      const routeNode = el(doc, "div", {
        className: "naru-channel-routing",
        text:
          routeParts.length > 0
            ? `자동 라우팅: ${routeParts.join(" · ")}`
            : "자동 라우팅: 미지정",
      });
      const vaultSecretName =
        typeof ch.vault_secret_name === "string" && ch.vault_secret_name.trim().length > 0
          ? ch.vault_secret_name.trim()
          : null;
      const pluginSha =
        typeof ch.plugin_sha256 === "string" && ch.plugin_sha256.trim().length > 0
          ? ch.plugin_sha256.trim().toLowerCase()
          : null;
      const pluginShaNode = pluginSha
        ? el(doc, "div", {
            className: "naru-channel-sha",
            text: `고정 SHA-256: ${pluginSha}`,
          })
        : null;
      const vaultNode = vaultSecretName
        ? el(doc, "div", {
            className: "naru-channel-vault",
            text: `Vault 비밀 참조: ${sanitizeDisplayText(vaultSecretName)}`,
          })
        : null;
      const deleteBtn = el(doc, "button", {
        className: "naru-btn-delete-channel",
        text: "삭제",
        attrs: { type: "button", "data-action": "delete-channel", "aria-label": `${sanitizeDisplayText(ch.label)} 채널 삭제` },
      });
      deleteBtn.addEventListener("click", (event) => handlers.onDelete(event, ch.id));

      const tailNodes = [routeNode];
      if (pluginShaNode) tailNodes.push(pluginShaNode);
      if (vaultNode) tailNodes.push(vaultNode);
      if (pluginPath) {
        const isDisabled = ch.enabled === false;
        const healthBtn = /** @type {HTMLButtonElement} */ (
          el(doc, "button", {
            className: "naru-btn-plugin-health",
            text: "플러그인 상태 점검",
            attrs: { type: "button", "data-action": "plugin-health" },
          })
        );
        if (isDisabled) {
          healthBtn.disabled = true;
          healthBtn.setAttribute("disabled", "disabled");
          healthBtn.setAttribute("aria-disabled", "true");
        }
        healthBtn.addEventListener("click", (event) => {
          if (ch.enabled === false) return;
          if (typeof handlers.onPluginHealth === "function") {
            return handlers.onPluginHealth(event, ch.id);
          }
        });
        item.append(title, urlNode, allowNode, pluginNode, ...tailNodes, healthBtn, deleteBtn);
      } else {
        item.append(title, urlNode, allowNode, pluginNode, ...tailNodes, deleteBtn);
      }
      list.append(item);
    }
    return list;
  }

  /**
   * Renders the approval-gated outbound reply queue using textContent only.
   * @param {Document} doc
   * @param {Array<{
   *   id: string,
   *   channel_id: string,
   *   recipient_id: string,
   *   text: string,
   *   approved_at_unix?: number | null,
   *   dispatched_at_unix?: number | null,
   *   in_flight_since_unix?: number | null,
   *   attempt_count?: number,
   *   last_error_redacted?: string | null,
   *   routed_project_id?: string | null,
   *   routed_session_id?: string | null
   * }>} replies
   * @param {{
   *   onApprove: (event: Event, replyId: string) => void,
   *   onCancel: (event: Event, replyId: string) => void,
   *   onDispatch?: (event: Event, replyId: string) => void,
   *   onAbandonStale?: (event: Event, replyId: string, button: HTMLButtonElement) => void,
   *   isAbandonArmed?: (replyId: string) => boolean,
   *   onAbandonBlur?: (replyId: string, button: HTMLButtonElement) => void,
   *   pendingDispatchReviewId?: string | null,
   *   onDispatchReviewCancel?: (event: Event, replyId: string) => void,
   *   onDispatchReviewConfirm?: (event: Event, replyId: string) => void,
   *   settingsChannel?: { label: string, enabled: boolean }
   * }} handlers
   * @returns {HTMLElement}
   */
  function renderRepliesQueue(doc, replies, handlers) {
    const settings = handlers.settingsChannel;
    const list = el(doc, "ul", { className: settings ? "naru-replies-list conversation-list" : "naru-replies-list" });
    if (!Array.isArray(replies) || replies.length === 0) {
      list.append(
        el(doc, "li", {
          className: settings ? "naru-empty-row ui-settings-row" : "naru-empty-row",
          text: settings ? "답장이 없습니다." : "승인 대기 중인 외부 응답이 없습니다.",
        })
      );
      return list;
    }
    for (const reply of replies) {
      const hasFailedError =
        reply.dispatched_at_unix == null &&
        reply.in_flight_since_unix == null &&
        typeof reply.last_error_redacted === "string" &&
        reply.last_error_redacted.trim().length > 0;
      let deliveryState = "pending";
      let statusLabel = "승인 대기";
      let shortBadgeText = "대기 중";
      if (reply.dispatched_at_unix != null) {
        deliveryState = "dispatched";
        statusLabel = "전송 완료";
        shortBadgeText = "완료";
      } else if (reply.in_flight_since_unix != null) {
        deliveryState = "in_flight";
        statusLabel = "전송 중";
        shortBadgeText = "전송 중";
      } else if (reply.approved_at_unix != null) {
        deliveryState = "approved";
        statusLabel = "승인됨";
        shortBadgeText = hasFailedError ? "실패" : "승인됨";
      } else if (hasFailedError) {
        shortBadgeText = "실패";
      }
      const badgeState = hasFailedError ? "failed" : deliveryState;

      const attemptSuffix =
        typeof reply.attempt_count === "number" &&
        Number.isFinite(reply.attempt_count) &&
        reply.attempt_count > 0
          ? ` · 시도: ${Math.floor(reply.attempt_count)}회`
          : "";

      const item = el(doc, "li", {
        className: settings ? "naru-reply-item ui-settings-row" : "naru-reply-item",
        attrs: {
          "data-reply-id": sanitizeDisplayText(reply.id),
          "data-delivery-state": deliveryState,
        },
      });
      const safeChan = sanitizeDisplayText(settings?.label ?? reply.channel_id);
      const safeRecip = sanitizeDisplayText(reply.recipient_id);
      const statusBadge = el(doc, "span", {
        className: `naru-reply-status-badge naru-reply-status-badge--${badgeState}`,
        text: shortBadgeText,
        attrs: {
          "data-role": "reply-status-badge",
          "data-state": badgeState,
        },
      });
      const header = el(doc, "div", {
        className: settings ? "naru-reply-meta ui-settings-row-desc" : "naru-reply-meta",
        text: settings
          ? `수신자: ${safeRecip} · ${reply.approved_at_unix == null ? "승인 대기" : "승인됨"}${attemptSuffix}`
          : `수신자: ${safeRecip} · 채널: ${safeChan} · 상태: ${statusLabel}${attemptSuffix}`,
      });
      const body = el(doc, "p", {
        className: settings ? "naru-reply-text message-text" : "naru-reply-text",
        text: sanitizeDisplayText(reply.text),
      });

      const routingParts = [];
      if (typeof reply.routed_project_id === "string" && reply.routed_project_id.trim()) {
        routingParts.push(`프로젝트=${sanitizeDisplayText(reply.routed_project_id.trim())}`);
      }
      if (typeof reply.routed_session_id === "string" && reply.routed_session_id.trim()) {
        routingParts.push(`세션=${sanitizeDisplayText(reply.routed_session_id.trim())}`);
      }
      const routingBadge =
        !settings && routingParts.length > 0
          ? el(doc, "div", {
              className: "naru-reply-routing",
              text: `대상 라우팅: ${routingParts.join(" · ")}`,
            })
          : null;

      const actions = el(doc, "div", { className: settings ? "naru-reply-actions row-actions" : "naru-reply-actions" });

      if (reply.approved_at_unix == null && (!settings || settings.enabled && deliveryState === "pending")) {
        const approveBtn = el(doc, "button", {
          className: settings ? "ui-button naru-btn-approve-reply" : "naru-btn-approve-reply",
          text: settings ? "답장 승인" : "전송 승인",
          attrs: { type: "button", "data-action": "approve-reply", "aria-label": `${safeRecip} (${safeChan}) 외부 응답 승인` },
        });
        approveBtn.addEventListener("click", (event) => handlers.onApprove(event, reply.id));
        actions.append(approveBtn);
      }

      if (
        reply.approved_at_unix != null &&
        reply.dispatched_at_unix == null &&
        reply.in_flight_since_unix == null &&
        (!settings || settings.enabled)
      ) {
        const dispatchBtn = el(doc, "button", {
          className: settings ? "ui-button naru-btn-dispatch-reply" : "naru-btn-dispatch-reply",
          text: settings ? (hasFailedError ? "다시 시도" : "보내기") : "승인된 응답 전송",
          attrs: { type: "button", "data-action": "dispatch-reply", "aria-label": `${safeRecip} (${safeChan}) 승인된 응답 전송` },
        });
        dispatchBtn.addEventListener("click", (event) => {
          if (typeof handlers.onDispatch === "function") {
            return handlers.onDispatch(event, reply.id);
          }
        });
        actions.append(dispatchBtn);
      }

      const isInFlight = reply.in_flight_since_unix != null;
      const cancelBtn = /** @type {HTMLButtonElement} */ (
        el(doc, "button", {
          className: settings ? "ui-button naru-btn-cancel-reply" : "naru-btn-cancel-reply",
          text: "취소",
          attrs: { type: "button", "data-action": "cancel-reply", "aria-label": `${safeRecip} (${safeChan}) 외부 응답 취소` },
        })
      );
      if (isInFlight) {
        cancelBtn.disabled = true;
        cancelBtn.setAttribute("disabled", "disabled");
        cancelBtn.setAttribute("aria-disabled", "true");
      }
      cancelBtn.addEventListener("click", (event) => {
        if (reply.in_flight_since_unix != null) return;
        return handlers.onCancel(event, reply.id);
      });
      if (!settings || deliveryState !== "dispatched") actions.append(cancelBtn);

      if (isInFlight && typeof handlers.onAbandonStale === "function") {
        const isArmed = handlers.isAbandonArmed?.(reply.id) === true;
        const abandonBtn = el(doc, "button", {
          className: settings ? "ui-button naru-btn-abandon-stale-reply" : "naru-btn-abandon-stale-reply",
          text: isArmed ? "중단 재확인" : "전송 중단 정리",
          attrs: {
            type: "button",
            "data-action": "abandon-stale-reply",
            "data-armed": isArmed ? "true" : "false",
            "aria-label": `${safeRecip} (${safeChan}) 전송 결과 불확실 기록 정리`,
          },
        });
        abandonBtn.addEventListener("click", (event) =>
          /** @type {NonNullable<typeof handlers.onAbandonStale>} */
          (handlers.onAbandonStale)(event, reply.id, abandonBtn)
        );
        abandonBtn.addEventListener("blur", () => {
          if (typeof handlers.onAbandonBlur === "function") {
            handlers.onAbandonBlur(reply.id, abandonBtn);
          }
        });
        actions.append(abandonBtn);
      }

      const itemParts = routingBadge ? [statusBadge, header, body, routingBadge] : [statusBadge, header, body];
      if (typeof reply.last_error_redacted === "string" && reply.last_error_redacted.trim().length > 0) {
        const errorNode = el(doc, "div", {
          className: settings ? "naru-reply-error settings-row-error" : "naru-reply-error",
          text: `최근 오류: ${sanitizeDisplayText(reply.last_error_redacted)}`,
        });
        itemParts.push(errorNode, actions);
      } else {
        itemParts.push(actions);
      }
      if (
        handlers.pendingDispatchReviewId === reply.id &&
        reply.approved_at_unix != null &&
        reply.dispatched_at_unix == null &&
        reply.in_flight_since_unix == null
      ) {
        const reviewBox = el(doc, "div", {
          className: "naru-reply-review",
          attrs: {
            role: "region",
            "aria-label": `${safeRecip} 외부 응답 실제 발송 확인`,
            "data-role": "dispatch-review",
            "data-reply-id": sanitizeDisplayText(reply.id),
          },
        });
        const reviewDesc = el(doc, "p", {
          className: "naru-reply-review-desc",
          text: `수신자 ${safeRecip} (${safeChan})에게 메시지를 실제로 발송합니다. 발송 후에는 취소할 수 없습니다.`,
        });
        const reviewCancelBtn = el(doc, "button", {
          className: "ui-button ui-button--outline naru-btn-dispatch-review-cancel",
          text: settings ? "취소" : "취소 / 돌아가기",
          attrs: { type: "button", "data-action": "dispatch-review-cancel" },
        });
        reviewCancelBtn.addEventListener("click", (event) => {
          if (typeof handlers.onDispatchReviewCancel === "function") {
            return handlers.onDispatchReviewCancel(event, reply.id);
          }
        });
        const reviewConfirmBtn = el(doc, "button", {
          className: "ui-button ui-button--brand naru-btn-dispatch-review-confirm",
          text: settings ? "보내기" : "실제 발송 확인",
          attrs: { type: "button", "data-action": "dispatch-review-confirm" },
        });
        reviewConfirmBtn.addEventListener("click", (event) => {
          if (typeof handlers.onDispatchReviewConfirm === "function") {
            return handlers.onDispatchReviewConfirm(event, reply.id);
          }
        });
        const reviewActions = el(doc, "div", { className: settings ? "naru-reply-actions row-actions" : "naru-reply-actions" });
        reviewActions.append(reviewCancelBtn, reviewConfirmBtn);
        reviewBox.append(reviewDesc, reviewActions);
        itemParts.push(reviewBox);
      }
      if (settings) {
        const content = el(doc, "div", { className: "ui-settings-row-info" });
        content.append(...itemParts);
        item.append(content);
      } else {
        item.append(...itemParts);
      }
      list.append(item);
    }
    return list;
  }

  /**
   * Renders routed inbound notifications with trusted-click navigation into the linked conversation.
   * @param {Document} doc
   * @param {Array<{
   *   channel_id: string,
   *   reply_id: string,
   *   project_id?: string | null,
   *   session_id?: string | null,
   *   routed_at_unix?: number
   * }>} notices
   * @param {{ onOpenSession?: (event: Event, notice: any) => void }} [handlers]
   * @returns {HTMLElement}
   */
  function renderRoutedNotices(doc, notices, handlers = {}) {
    const list = el(doc, "ul", { className: "naru-routed-notices-list" });
    if (!Array.isArray(notices) || notices.length === 0) {
      list.append(
        el(doc, "li", {
          className: "naru-empty-row",
          text: "최근 라우팅된 인바운드 대화가 없습니다.",
        })
      );
      return list;
    }
    for (const notice of notices) {
      const chan = sanitizeDisplayText(notice.channel_id);
      const rep = sanitizeDisplayText(notice.reply_id);
      const proj = notice.project_id ? sanitizeDisplayText(notice.project_id) : "";
      const sess = notice.session_id ? sanitizeDisplayText(notice.session_id) : "";
      const item = el(doc, "li", {
        className: "naru-routed-notice-item",
        attrs: {
          "data-role": "routed-notice-item",
          "data-reply-id": rep,
        },
      });
      const desc = el(doc, "div", {
        className: "naru-routed-notice-meta",
        text: `채널: ${chan} · 응답 ID: ${rep}${proj ? ` · 프로젝트: ${proj}` : ""}${sess ? ` · 세션: ${sess}` : ""}`,
      });
      const openBtn = el(doc, "button", {
        className: "ui-button ui-button--outline naru-btn-open-routed-session",
        text: "연결 대화 열기",
        attrs: {
          type: "button",
          "data-action": "open-routed-session",
        },
      });
      openBtn.addEventListener("click", (event) => {
        if (typeof handlers.onOpenSession === "function") {
          return handlers.onOpenSession(event, notice);
        }
      });
      item.append(desc, openBtn);
      list.append(item);
    }
    return list;
  }

  /**
   * Normalizes a worker status object into a safe snapshot shape.
   * @param {any} raw
   */
  function normalizeWorkerStatus(raw) {
    const src = raw && typeof raw === "object" ? raw : {};
    const state =
      src.state === "running" || src.state === "backing_off" || src.state === "stopped"
        ? src.state
        : "stopped";
    return {
      state,
      consecutive_errors:
        typeof src.consecutive_errors === "number" && Number.isFinite(src.consecutive_errors)
          ? Math.max(0, Math.floor(src.consecutive_errors))
          : 0,
      last_poll_unix:
        typeof src.last_poll_unix === "number" && Number.isFinite(src.last_poll_unix)
          ? Math.floor(src.last_poll_unix)
          : null,
      last_success_unix:
        typeof src.last_success_unix === "number" && Number.isFinite(src.last_success_unix)
          ? Math.floor(src.last_success_unix)
          : null,
      total_triggers_dispatched:
        typeof src.total_triggers_dispatched === "number" &&
        Number.isFinite(src.total_triggers_dispatched)
          ? Math.max(0, Math.floor(src.total_triggers_dispatched))
          : 0,
      total_inbound_queued:
        typeof src.total_inbound_queued === "number" && Number.isFinite(src.total_inbound_queued)
          ? Math.max(0, Math.floor(src.total_inbound_queued))
          : 0,
      last_error_redacted:
        typeof src.last_error_redacted === "string" && src.last_error_redacted.trim().length > 0
          ? src.last_error_redacted
          : null,
    };
  }

  /**
   * Formats a Unix timestamp (seconds) for worker telemetry display.
   * @param {number | null | undefined} unixSeconds
   * @returns {string}
   */
  function formatWorkerTimestamp(unixSeconds) {
    if (typeof unixSeconds !== "number" || !Number.isFinite(unixSeconds) || unixSeconds < 0) {
      return "-";
    }
    const d = new Date(unixSeconds * 1000);
    if (!Number.isFinite(d.getTime())) {
      return "-";
    }
    return `${d.toISOString().slice(0, 19).replace("T", " ")} UTC`;
  }

  /**
   * Renders the pure-DOM background channels worker status banner and control buttons.
   * @param {Document} doc
   * @param {{
   *   state?: string,
   *   consecutive_errors?: number,
   *   last_poll_unix?: number | null,
   *   last_success_unix?: number | null,
   *   total_triggers_dispatched?: number,
   *   total_inbound_queued?: number,
   *   last_error_redacted?: string | null
   * } | null | undefined} workerStatus
   * @param {{
   *   onStart?: (event: Event) => void,
   *   onStop?: (event: Event) => void,
   *   onPollNow?: (event: Event) => void
   * }} [handlers]
   * @returns {HTMLElement}
   */
  function renderWorkerStatus(doc, workerStatus, handlers = {}) {
    const snap = normalizeWorkerStatus(workerStatus);
    const stateLabel =
      snap.state === "running"
        ? "실행 중"
        : snap.state === "backing_off"
          ? "백오프 대기"
          : "중지됨";

    const banner = el(doc, "div", {
      className: "naru-worker-status",
      attrs: { "data-worker-state": snap.state },
    });

    const badge = el(doc, "strong", {
      className: "naru-worker-state-label",
      text: `워커 상태: ${stateLabel}`,
    });

    const lastPollLabel = snap.last_poll_unix != null ? formatWorkerTimestamp(snap.last_poll_unix) : "없음";
    const meta = el(doc, "div", {
      className: "naru-worker-meta",
      text: `마지막 확인: ${lastPollLabel} · 실행된 트리거: ${snap.total_triggers_dispatched}회 · 연속 오류: ${snap.consecutive_errors}회`,
    });

    const lastSuccessLabel = formatWorkerTimestamp(snap.last_success_unix);
    const telemetry = el(doc, "div", {
      className: "naru-worker-telemetry",
      text: `실행 트리거 ${snap.total_triggers_dispatched}건 · 수신 대기열 ${snap.total_inbound_queued}건 · 마지막 성공 시각: ${lastSuccessLabel}`,
      attrs: { "data-role": "worker-telemetry" },
    });

    const controls = el(doc, "div", { className: "naru-worker-controls" });
    const startBtn = el(doc, "button", {
      className: "naru-btn-worker-start",
      text: "워커 시작",
      attrs: { type: "button", "data-action": "worker-start" },
    });
    startBtn.addEventListener("click", (event) => {
      if (typeof handlers.onStart === "function") {
        return handlers.onStart(event);
      }
    });

    const stopBtn = el(doc, "button", {
      className: "naru-btn-worker-stop",
      text: "워커 중지",
      attrs: { type: "button", "data-action": "worker-stop" },
    });
    stopBtn.addEventListener("click", (event) => {
      if (typeof handlers.onStop === "function") {
        return handlers.onStop(event);
      }
    });

    const pollNowBtn = el(doc, "button", {
      className: "naru-btn-worker-poll-now",
      text: "지금 폴링",
      attrs: { type: "button", "data-action": "worker-poll-now" },
    });
    pollNowBtn.addEventListener("click", (event) => {
      if (typeof handlers.onPollNow === "function") {
        return handlers.onPollNow(event);
      }
    });

    controls.append(startBtn, stopBtn, pollNowBtn);

    if (snap.last_error_redacted) {
      const errNode = el(doc, "div", {
        className: "naru-worker-error",
        text: `최근 워커 오류: ${sanitizeDisplayText(snap.last_error_redacted)}`,
      });
      banner.append(badge, meta, telemetry, errNode, controls);
    } else {
      banner.append(badge, meta, telemetry, controls);
    }
    return banner;
  }

  /**
   * Mounts and controls the Webhooks & Channels management panel.
   * All host calls go exclusively through the injected `api(payload)` callback
   * or `window.naruApi.channels(payload)` — zero raw transport URLs.
   *
   * @param {{
   *   document: Document,
   *   window?: any,
   *   container: HTMLElement,
   *   api?: (payload: Record<string, unknown>) => Promise<any>,
   *   openPage?: (page: string, notice: any) => Promise<unknown>,
   *   onStatus?: (message: string, isError: boolean) => void,
   *   onRender?: () => void,
   *   signal?: AbortSignal
   * }} options
   */
  function createChannelsPanel(options) {
    const doc = options.document;
    const win = options.window || root;
    const container = options.container;
    /** @type {(payload: Record<string, unknown>) => Promise<any>} */
    const request =
      typeof options.api === "function"
        ? options.api
        : async (payload) => {
            if (win?.naruApi && typeof win.naruApi.channels === "function") {
              return win.naruApi.channels(payload);
            }
            return { ok: false, error: "채널 API 브리지를 사용할 수 없습니다." };
          };
    async function callApi(payload) {
      if (options.signal?.aborted) return null;
      try {
        const result = await request(payload);
        return options.signal?.aborted ? null : result;
      } catch {
        return null;
      }
    }
    const canAct = (event) =>
      !options.signal?.aborted && !busy && isTrustedActivation(event, win);

    /** @type {{ webhooks: any[], channels: ChannelConnector[], pendingReplies: any[], routedNotices: any[], seenDeliveryCount: number, workerStatus: ReturnType<typeof normalizeWorkerStatus> }} */
    let state = {
      webhooks: [],
      channels: [],
      pendingReplies: [],
      routedNotices: [],
      seenDeliveryCount: 0,
      workerStatus: normalizeWorkerStatus(null),
    };
    let busy = false;
    /** @type {string | null} */
    let pendingDispatchReviewId = null;
    // Undefined keeps the legacy queue. Null is the settings page without a selection.
    /** @type {string | null | undefined} */
    let replyChannelId;
    /** @type {Map<string, any>} */
    const pendingAbandonIds = new Map();
    /** @type {Map<string, HTMLButtonElement>} */
    const pendingAbandonButtons = new Map();
    const scheduleTimer = typeof win.setTimeout === "function" ? win.setTimeout.bind(win) : setTimeout;
    const cancelTimer = typeof win.clearTimeout === "function" ? win.clearTimeout.bind(win) : clearTimeout;

    /**
     * @param {string} replyId
     * @param {HTMLButtonElement | null} [btnNode]
     */
    function disarmAbandon(replyId, btnNode = null) {
      const existingTimer = pendingAbandonIds.get(replyId);
      if (existingTimer !== undefined) {
        cancelTimer(existingTimer);
        pendingAbandonIds.delete(replyId);
      }
      const targetBtn = btnNode || pendingAbandonButtons.get(replyId) || null;
      pendingAbandonButtons.delete(replyId);
      if (targetBtn) {
        targetBtn.textContent = "전송 중단 정리";
        targetBtn.setAttribute("data-armed", "false");
      }
    }

    function disarmAllAbandon() {
      for (const timerId of pendingAbandonIds.values()) {
        cancelTimer(timerId);
      }
      pendingAbandonIds.clear();
      for (const btn of pendingAbandonButtons.values()) {
        btn.textContent = "전송 중단 정리";
        btn.setAttribute("data-armed", "false");
      }
      pendingAbandonButtons.clear();
    }
    options.signal?.addEventListener("abort", disarmAllAbandon, { once: true });

    const statusBar = el(doc, "div", {
      className: "naru-channels-status",
      attrs: { role: "status", "aria-live": "polite" },
    });
    const workerSlot = el(doc, "div", { className: "naru-worker-slot" });
    const webhooksSlot = el(doc, "div", { className: "naru-webhooks-slot" });
    const channelsSlot = el(doc, "div", { className: "naru-channels-slot" });
    const repliesSlot = el(doc, "div", { className: "naru-replies-slot" });
    const noticesSlot = el(doc, "div", { className: "naru-notices-slot" });

    async function openRoutedConversation(event, notice) {
      if (!canAct(event)) return;
      const rawSid = typeof notice?.session_id === "string" ? notice.session_id.trim() : "";
      const validUuid = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(rawSid);
      const page = validUuid ? `conversation.html?session=${rawSid}` : "conversation.html";
      if (typeof options.openPage === "function") {
        await options.openPage(page, notice);
        setStatus("연결된 대화를 열었습니다.", false);
        return;
      }
      if (win && win.naruApi && typeof win.naruApi.frame === "function") {
        await win.naruApi.frame({ action: "open_naru_page", page });
        setStatus("연결된 대화를 열었습니다.", false);
      }
    }

    /** @param {string} msg @param {boolean} [isError] */
    function setStatus(msg, isError = false) {
      if (options.signal?.aborted) return;
      statusBar.textContent = sanitizeDisplayText(msg);
      statusBar.setAttribute("data-error", isError ? "true" : "false");
      if (typeof options.onStatus === "function") {
        options.onStatus(msg, isError);
      }
    }

    /**
     * Runs a trusted-activation-gated worker action (`worker_start`, `worker_stop`, `worker_poll_now`).
     * @param {Event | { isTrusted?: boolean }} event
     * @param {"worker_start" | "worker_stop" | "worker_poll_now"} action
     * @param {string} successMessage
     * @param {string} errorMessage
     */
    async function runWorkerAction(event, action, successMessage, errorMessage) {
      if (!canAct(event)) return;
      busy = true;
      try {
        const res = await callApi({ action });
        if (!res || res.ok !== true) {
          setStatus(res?.error || errorMessage, true);
          return;
        }
        const rawStatus = res.workerStatus ?? res.worker_status ?? res.status ?? res;
        state.workerStatus = normalizeWorkerStatus(rawStatus);
        setStatus(successMessage, false);
        render();
      } finally {
        busy = false;
      }
    }

    async function refreshWorkerStatus() {
      if (busy || options.signal?.aborted) return false;
      busy = true;
      try {
        const res = await callApi({ action: "worker_status" });
        if (res?.ok !== true) {
          setStatus(res?.error || "워커 상태를 불러오지 못했습니다.", true);
          return false;
        }
        const rawStatus = res.workerStatus ?? res.worker_status ?? res.status ?? res;
        state.workerStatus = normalizeWorkerStatus(rawStatus);
        render();
        return true;
      } finally {
        busy = false;
      }
    }

    function visibleReplies() {
      return replyChannelId === undefined
        ? state.pendingReplies
        : state.pendingReplies.filter((reply) => reply.channel_id === replyChannelId);
    }

    function setReplyChannel(id) {
      if (replyChannelId === id || options.signal?.aborted) return;
      replyChannelId = id;
      pendingDispatchReviewId = null;
      render();
    }

    function findInNode(rootNode, pred) {
      if (!rootNode) return null;
      if (pred(rootNode)) return rootNode;
      for (const child of Array.from(rootNode.children || [])) {
        const hit = findInNode(child, pred);
        if (hit) return hit;
      }
      return null;
    }

    function focusReplyTarget(targetReplyId, preferredAction) {
      const items = Array.from(repliesSlot.children?.[0]?.children || []);
      const sameRow = items.find((li) => li.getAttribute?.("data-reply-id") === targetReplyId) || null;
      const focusableIn = (row) => findInNode(row, (n) => {
        if (!n || n.tagName !== "BUTTON" || n.disabled) return false;
        if (preferredAction && n.getAttribute?.("data-action") === preferredAction) return true;
        return false;
      }) || findInNode(row, (n) => n && n.tagName === "BUTTON" && !n.disabled);
      const targetBtn = (sameRow && focusableIn(sameRow)) ||
        (items.length > 0 ? items.map((li) => findInNode(li, (n) => n && n.tagName === "BUTTON" && !n.disabled)).find(Boolean) : null);
      if (targetBtn && typeof targetBtn.focus === "function") {
        targetBtn.focus();
      } else {
        const fallback = replyChannelId === undefined ? statusBar : repliesSlot;
        fallback.setAttribute("tabindex", "-1");
        fallback.focus?.();
      }
    }

    /** @param {{ replyId: string, action: string | null } | null} [focusHint] */
    function render(focusHint = null) {
      if (options.signal?.aborted) return;
      disarmAllAbandon();
      const settingsChannel = state.channels.find((channel) => channel.id === replyChannelId);
      const visible = visibleReplies();
      if (
        pendingDispatchReviewId &&
        (settingsChannel?.enabled === false || !visible.some(
          (r) => r.id === pendingDispatchReviewId && r.approved_at_unix != null && r.dispatched_at_unix == null && r.in_flight_since_unix == null
        ))
      ) {
        pendingDispatchReviewId = null;
      }
      const workerBanner = renderWorkerStatus(doc, state.workerStatus, {
        onStart: (event) =>
          runWorkerAction(
            event,
            "worker_start",
            "백그라운드 채널 워커를 시작했습니다.",
            "백그라운드 채널 워커를 시작하지 못했습니다."
          ),
        onStop: (event) =>
          runWorkerAction(
            event,
            "worker_stop",
            "백그라운드 채널 워커를 중지했습니다.",
            "백그라운드 채널 워커를 중지하지 못했습니다."
          ),
        onPollNow: (event) =>
          runWorkerAction(
            event,
            "worker_poll_now",
            "채널 즉시 폴링을 요청했습니다.",
            "채널 즉시 폴링을 요청하지 못했습니다."
          ),
      });
      workerSlot.replaceChildren(workerBanner);

      const webhooksList = renderWebhooksList(doc, state.webhooks, {
        onToggle: async (event, hook) => {
          if (!canAct(event)) return;
          busy = true;
          try {
            const res = await callApi({
              action: "upsert_webhook",
              hook_id: hook.hook_id,
              label: hook.label,
              routine_id: hook.routine_id,
              enabled: !hook.enabled,
            });
            if (!res || res.ok !== true) {
              setStatus(res?.error || "웹훅 상태를 변경하지 못했습니다.", true);
              return;
            }
            state.webhooks = Array.isArray(res.webhooks) ? res.webhooks : state.webhooks;
            setStatus("웹훅 상태를 업데이트했습니다.", false);
            render();
          } finally {
            busy = false;
          }
        },
        onDelete: async (event, hookId) => {
          if (!canAct(event)) return;
          busy = true;
          try {
            const res = await callApi({ action: "delete_webhook", hook_id: hookId });
            if (!res || res.ok !== true) {
              setStatus(res?.error || "웹훅을 삭제하지 못했습니다.", true);
              return;
            }
            state.webhooks = Array.isArray(res.webhooks) ? res.webhooks : state.webhooks;
            setStatus("웹훅을 삭제했습니다.", false);
            render();
          } finally {
            busy = false;
          }
        },
      });
      webhooksSlot.replaceChildren(webhooksList);

      const channelsList = renderChannelsList(doc, state.channels, {
        onPluginHealth: async (event, channelId) => {
          if (!canAct(event)) return;
          busy = true;
          try {
            const res = await callApi({ action: "plugin_health", id: channelId });
            if (!res || res.ok !== true) {
              setStatus(res?.error || "플러그인 상태 점검에 실패했습니다.", true);
              return;
            }
            const verSuffix =
              typeof res.pluginVersion === "string" && res.pluginVersion.trim().length > 0
                ? ` (${sanitizeDisplayText(res.pluginVersion.trim())})`
                : "";
            setStatus(
              res.ready === true
                ? `격리 플러그인 정상 준비됨${verSuffix}`
                : `격리 플러그인 비준비 상태${verSuffix}`,
              res.ready !== true
            );
          } finally {
            busy = false;
          }
        },
        onDelete: deleteChannel,
      });
      channelsSlot.replaceChildren(channelsList);

      const canManageReply = (event, id, needsConnection = false) => {
        if (!canAct(event)) return false;
        if (replyChannelId === undefined) return true;
        const selected = state.channels.find((channel) => channel.id === replyChannelId);
        return Boolean(selected && (!needsConnection || selected.enabled) &&
          visibleReplies().some((reply) => reply.id === id));
      };
      /**
       * @param {string} replyId
       * @param {string | null} [action]
       */
      const renderReply = (replyId, action = null) =>
        render(replyChannelId === undefined || replyChannelId === settingsChannel?.id ? { replyId, action } : null);
      const repliesList = renderRepliesQueue(doc, visible, {
        settingsChannel,
        pendingDispatchReviewId,
        onApprove: async (event, replyId) => {
          if (!canManageReply(event, replyId, true)) return;
          busy = true;
          try {
            const res = await callApi({ action: "approve_reply", id: replyId });
            if (!res || res.ok !== true) {
              setStatus(res?.error || "응답을 승인하지 못했습니다.", true);
              return;
            }
            state.pendingReplies = Array.isArray(res.pendingReplies)
              ? res.pendingReplies
              : state.pendingReplies;
            setStatus(settingsChannel ? "" : "외부 응답을 승인했습니다. 실제 발송하려면 '승인된 응답 전송'을 누르세요.", false);
            renderReply(replyId, "dispatch-reply");
          } finally {
            busy = false;
          }
        },
        onDispatch: (event, replyId) => {
          if (!canManageReply(event, replyId, true)) return;
          pendingDispatchReviewId = replyId;
          renderReply(replyId, "dispatch-review-cancel");
        },
        onDispatchReviewCancel: (event, replyId) => {
          if (pendingDispatchReviewId !== replyId || !canManageReply(event, replyId)) return;
          pendingDispatchReviewId = null;
          setStatus(settingsChannel ? "" : "외부 응답 발송을 취소했습니다.", false);
          renderReply(replyId, "dispatch-reply");
        },
        onDispatchReviewConfirm: async (event, replyId) => {
          if (pendingDispatchReviewId !== replyId || !canManageReply(event, replyId, true)) return;
          busy = true;
          try {
            const res = await callApi({ action: "dispatch_reply", id: replyId });
            if (options.signal?.aborted) return;
            if (!res || res.ok !== true) {
              pendingDispatchReviewId = null;
              if (Array.isArray(res?.pendingReplies)) {
                state.pendingReplies = res.pendingReplies;
              } else {
                const refreshed = await callApi({ action: "list" });
                if (refreshed?.ok === true) {
                  state.webhooks = Array.isArray(refreshed.webhooks) ? refreshed.webhooks : state.webhooks;
                  state.channels = Array.isArray(refreshed.channels) ? refreshed.channels : state.channels;
                  state.pendingReplies = Array.isArray(refreshed.pendingReplies)
                    ? refreshed.pendingReplies
                    : state.pendingReplies;
                }
              }
              setStatus(res?.error || "승인된 응답을 전송하지 못했습니다.", true);
              renderReply(replyId, "dispatch-reply");
              return;
            }
            pendingDispatchReviewId = null;
            state.pendingReplies = Array.isArray(res.pendingReplies)
              ? res.pendingReplies
              : state.pendingReplies;
            setStatus(settingsChannel ? "" : "승인된 응답을 전송했습니다.", false);
            renderReply(replyId);
          } finally {
            busy = false;
          }
        },
        onCancel: async (event, replyId) => {
          const targetReply = state.pendingReplies.find((r) => r.id === replyId);
          if (targetReply && targetReply.in_flight_since_unix != null) return;
          if (!canManageReply(event, replyId)) return;
          busy = true;
          try {
            const res = await callApi({ action: "cancel_reply", id: replyId });
            if (!res || res.ok !== true) {
              setStatus(res?.error || "응답을 취소하지 못했습니다.", true);
              return;
            }
            if (pendingDispatchReviewId === replyId) pendingDispatchReviewId = null;
            state.pendingReplies = Array.isArray(res.pendingReplies)
              ? res.pendingReplies
              : state.pendingReplies;
            setStatus(settingsChannel ? "" : "외부 응답을 취소했습니다.", false);
            renderReply(replyId);
          } finally {
            busy = false;
          }
        },
        isAbandonArmed: (replyId) => pendingAbandonIds.has(replyId),
        onAbandonBlur: (replyId, btnNode) => {
          disarmAbandon(replyId, btnNode);
        },
        onAbandonStale: async (event, replyId, btnNode) => {
          if (!canManageReply(event, replyId)) return;
          if (!pendingAbandonIds.has(replyId)) {
            disarmAllAbandon();
            const timerId = scheduleTimer(() => {
              disarmAbandon(replyId, btnNode);
            }, 10_000);
            pendingAbandonIds.set(replyId, timerId);
            if (btnNode) {
              pendingAbandonButtons.set(replyId, btnNode);
              btnNode.textContent = "중단 재확인";
              btnNode.setAttribute("data-armed", "true");
            }
            setStatus("전송 결과가 불확실한 기록을 정리하려면 10초 내에 '중단 재확인'을 한 번 더 누르세요. (이미 전송된 메시지는 회수되지 않습니다)", false);
            return;
          }
          disarmAbandon(replyId, btnNode);
          busy = true;
          try {
            const res = await callApi({ action: "abandon_stale_reply", id: replyId });
            if (!res || res.ok !== true) {
              setStatus(res?.error || "비정상 중단된 응답을 정리하지 못했습니다.", true);
              return;
            }
            state.pendingReplies = Array.isArray(res.pendingReplies)
              ? res.pendingReplies
              : state.pendingReplies;
            setStatus("전송 결과가 불확실한 in-flight 기록을 정리했습니다. (이미 전송된 메시지는 회수되지 않습니다)", false);
            renderReply(replyId);
          } finally {
            busy = false;
          }
        },
      });
      repliesSlot.replaceChildren(repliesList);
      const noticesList = renderRoutedNotices(doc, state.routedNotices, {
        onOpenSession: (event, notice) => {
          void openRoutedConversation(event, notice);
        },
      });
      noticesSlot.replaceChildren(noticesList);
      if (focusHint && focusHint.replyId) {
        focusReplyTarget(focusHint.replyId, focusHint.action || null);
      }
      if (typeof updateRepinPreview === "function") {
        updateRepinPreview(false);
      }
      options.onRender?.();
    }

    async function deleteChannel(event, channelId) {
      if (!canAct(event)) return { ok: false };
      busy = true;
      try {
        const res = await callApi({ action: "delete_channel", id: channelId });
        if (res?.ok !== true) {
          const error = res?.error || "채널을 삭제하지 못했습니다.";
          setStatus(error, true);
          return { ok: false, error };
        }
        state.channels = Array.isArray(res.channels) ? res.channels : state.channels;
        state.pendingReplies = Array.isArray(res.pendingReplies) ? res.pendingReplies : state.pendingReplies;
        setStatus("채널을 삭제했습니다.", false);
        render();
        return { ok: true };
      } finally {
        busy = false;
      }
    }

    /**
     * Submits a channel upsert after validating trusted activation and public HTTPS SSRF guard.
     * @param {Event | { isTrusted?: boolean }} event
     * @param {ChannelConfig & { enabled?: boolean, confirm_repin?: boolean }} input
     */
    async function submitChannel(event, input) {
      if (busy) {
        return { ok: false, blocked: "busy" };
      }
      if (!canAct(event)) {
        return { ok: false, blocked: "untrusted" };
      }
      /** @type {string | null} */
      let outboundUrl = null;
      if (typeof input.outbound_url === "string" && input.outbound_url.trim().length > 0) {
        const checked = validatePublicHttpsUrl(input.outbound_url);
        if (!checked.ok) {
          const reason = "error" in checked ? checked.error : "허용되지 않은 URL입니다.";
          setStatus(reason, true);
          return { ok: false, error: reason };
        }
        outboundUrl = "url" in checked ? checked.url : null;
      }
      /** @type {string | null} */
      let pluginExePath = null;
      if (input.plugin_exe_path !== undefined && input.plugin_exe_path !== null) {
        const checkedPlugin = validatePluginExePath(input.plugin_exe_path);
        if (!checkedPlugin.ok) {
          const reason =
            "error" in checkedPlugin ? checkedPlugin.error : "유효하지 않은 플러그인 경로입니다.";
          setStatus(reason, true);
          return { ok: false, error: reason };
        }
        pluginExePath = "path" in checkedPlugin ? checkedPlugin.path : null;
      }
      /** @type {string | null} */
      let projectId = null;
      if (input.project_id !== undefined && input.project_id !== null) {
        const checkedProject = validateOptionalRoutingId(input.project_id);
        if (!checkedProject.ok) {
          const reason =
            "error" in checkedProject ? checkedProject.error : "유효하지 않은 프로젝트 ID입니다.";
          setStatus(reason, true);
          return { ok: false, error: reason };
        }
        projectId = "id" in checkedProject ? checkedProject.id : null;
      }
      /** @type {string | null} */
      let sessionId = null;
      if (input.session_id !== undefined && input.session_id !== null) {
        const checkedSession = validateOptionalRoutingId(input.session_id);
        if (!checkedSession.ok) {
          const reason =
            "error" in checkedSession ? checkedSession.error : "유효하지 않은 세션 ID입니다.";
          setStatus(reason, true);
          return { ok: false, error: reason };
        }
        sessionId = "id" in checkedSession ? checkedSession.id : null;
      }
      /** @type {string | null} */
      let pluginSha256 = null;
      if (typeof input.plugin_sha256 === "string" && input.plugin_sha256.trim().length > 0) {
        const cleanSha = input.plugin_sha256.trim().toLowerCase();
        if (!/^[0-9a-f]{64}$/.test(cleanSha)) {
          const reason = "유효하지 않은 플러그인 SHA-256 해시 형식입니다.";
          setStatus(reason, true);
          return { ok: false, error: reason };
        }
        if (input.confirm_repin !== true) {
          const reason = "플러그인 SHA-256 등록 또는 재핀 시 확인 체크(confirm_repin)가 필요합니다.";
          setStatus(reason, true);
          return { ok: false, error: reason };
        }
        pluginSha256 = cleanSha;
      }
      const checkedVaultSecret = validateVaultSecretName(input.vault_secret_name);
      if (!checkedVaultSecret.ok) {
        const reason =
          "error" in checkedVaultSecret
            ? checkedVaultSecret.error
            : "유효하지 않은 Vault 비밀 참조 이름입니다.";
        setStatus(reason, true);
        return { ok: false, error: reason };
      }
      const vaultSecretName = "name" in checkedVaultSecret ? checkedVaultSecret.name : null;
      if (vaultSecretName && !pluginExePath) {
        const reason = "Vault 비밀 참조(vault_secret_name)는 격리 플러그인 실행 파일 경로와 함께만 지정할 수 있습니다.";
        setStatus(reason, true);
        return { ok: false, error: reason };
      }
      busy = true;
      try {
        const res = await callApi({
          action: "upsert_channel",
          id: input.id,
          kind: input.kind,
          label: input.label,
          outbound_url: outboundUrl,
          sender_allowlist: Array.isArray(input.sender_allowlist) ? input.sender_allowlist : [],
          enabled: input.enabled !== false,
          plugin_exe_path: pluginExePath,
          plugin_sha256: pluginSha256,
          confirm_repin: input.confirm_repin === true,
          project_id: projectId,
          session_id: sessionId,
          vault_secret_name: vaultSecretName,
        });
        if (!res || res.ok !== true) {
          setStatus(res?.error || "채널을 저장하지 못했습니다.", true);
          return { ok: false, error: res?.error || "채널을 저장하지 못했습니다." };
        }
        state.channels = Array.isArray(res.channels) ? res.channels : state.channels;
        if (replyChannelId === input.id) pendingDispatchReviewId = null;
        if (typeof chConfirmRepinCheckbox !== "undefined" && chConfirmRepinCheckbox) {
          chConfirmRepinCheckbox.checked = false;
        }
        setStatus("채널 커넥터를 저장했습니다.", false);
        render();
        return { ok: true };
      } finally {
        busy = false;
      }
    }

    /**
     * Submits a webhook upsert after verifying trusted user activation.
     * @param {Event | { isTrusted?: boolean }} event
     * @param {{ hook_id: string, label: string, routine_id: string, enabled?: boolean }} input
     */
    async function submitWebhook(event, input) {
      if (busy) {
        return { ok: false, blocked: "busy" };
      }
      if (!canAct(event)) {
        return { ok: false, blocked: "untrusted" };
      }
      busy = true;
      try {
        const res = await callApi({
          action: "upsert_webhook",
          hook_id: input.hook_id,
          label: input.label,
          routine_id: input.routine_id,
          enabled: input.enabled !== false,
        });
        if (!res || res.ok !== true) {
          setStatus(res?.error || "웹훅을 저장하지 못했습니다.", true);
          return { ok: false, error: res?.error || "웹훅을 저장하지 못했습니다." };
        }
        state.webhooks = Array.isArray(res.webhooks) ? res.webhooks : state.webhooks;
        setStatus("웹훅 트리거를 저장했습니다.", false);
        render();
        return { ok: true };
      } finally {
        busy = false;
      }
    }

    async function refresh() {
      if (busy || options.signal?.aborted) {
        return false;
      }
      busy = true;
      try {
        const res = await callApi({ action: "list" });
        if (!res || res.ok !== true) {
          setStatus(res?.error || "채널 및 웹훅 목록을 불러오지 못했습니다.", true);
          return false;
        }
        pendingDispatchReviewId = null;
        state = {
          webhooks: Array.isArray(res.webhooks) ? res.webhooks : [],
          channels: Array.isArray(res.channels) ? res.channels : [],
          pendingReplies: Array.isArray(res.pendingReplies) ? res.pendingReplies : [],
          routedNotices: Array.isArray(res.routedNotices) ? res.routedNotices : [],
          seenDeliveryCount: typeof res.seenDeliveryCount === "number" ? res.seenDeliveryCount : 0,
          workerStatus:
            res.workerStatus || res.worker_status
              ? normalizeWorkerStatus(res.workerStatus ?? res.worker_status)
              : state.workerStatus,
        };
        render();
        return true;
      } finally {
        busy = false;
      }
    }

    /** @param {string} placeholder @param {string} role */
    function textInput(placeholder, role) {
      const input = /** @type {HTMLInputElement} */ (
        el(doc, "input", {
          className: "ui-input",
          attrs: { type: "text", placeholder, "data-role": role },
        })
      );
      input.value = "";
      return input;
    }

    const hookPresetSelect = /** @type {HTMLSelectElement} */ (
      el(doc, "select", {
        className: "ui-input",
        attrs: { "data-role": "webhook-preset-select", "aria-label": "웹훅 소스 프리셋" },
      })
    );
    for (const presetKey of ["generic_webhook", "slack", "telegram", "discord"]) {
      const preset = WEBHOOK_SOURCE_PRESETS[presetKey];
      const opt = /** @type {HTMLOptionElement} */ (
        el(doc, "option", { text: preset.label, attrs: { value: preset.value } })
      );
      opt.value = preset.value;
      hookPresetSelect.append(opt);
    }
    hookPresetSelect.value = "generic_webhook";
    const hookPresetHint = el(doc, "div", {
      className: "naru-webhook-preset-hint",
      attrs: { "data-role": "webhook-preset-hint", role: "note" },
    });
    const hookIdInput = textInput("웹훅 ID (예: hook_ci)", "channel-hook-id");
    const hookLabelInput = textInput("웹훅 이름", "channel-hook-label");
    const hookRoutineInput = textInput("대상 루틴 ID (예: r_daily)", "channel-hook-routine");
    function applyWebhookPreset(presetKey) {
      const key = typeof presetKey === "string" ? presetKey : "";
      const preset = Object.prototype.hasOwnProperty.call(WEBHOOK_SOURCE_PRESETS, key)
        ? WEBHOOK_SOURCE_PRESETS[key]
        : WEBHOOK_SOURCE_PRESETS.generic_webhook;
      hookPresetHint.textContent = preset.hint;
      hookIdInput.setAttribute("placeholder", preset.hookIdPlaceholder);
      hookIdInput.placeholder = preset.hookIdPlaceholder;
      hookLabelInput.setAttribute("placeholder", preset.labelPlaceholder);
      hookLabelInput.placeholder = preset.labelPlaceholder;
    }
    applyWebhookPreset(hookPresetSelect.value);
    hookPresetSelect.addEventListener("change", () => {
      applyWebhookPreset(hookPresetSelect.value);
    });
    const addWebhookBtn = el(doc, "button", {
      className: "ui-button ui-button--outline",
      text: "웹훅 추가",
      attrs: { type: "button", "data-action": "create-webhook" },
    });
    addWebhookBtn.addEventListener("click", (event) => {
      return submitWebhook(event, {
        hook_id: String(hookIdInput.value || "").trim(),
        label: String(hookLabelInput.value || "").trim(),
        routine_id: String(hookRoutineInput.value || "").trim(),
        enabled: true,
      });
    });
    const refreshBtn = el(doc, "button", {
      className: "ui-button ui-button--outline",
      text: "새로고침",
      attrs: { type: "button", "data-action": "refresh-channels" },
    });
    refreshBtn.addEventListener("click", (event) => {
      if (!canAct(event)) return;
      return refresh();
    });
    const webhookControls = el(doc, "div", { className: "naru-channels-form" });
    webhookControls.append(
      hookPresetSelect,
      hookIdInput,
      hookLabelInput,
      hookRoutineInput,
      addWebhookBtn,
      refreshBtn,
      hookPresetHint
    );

    const chIdInput = textInput("채널 ID (예: ch_ops)", "channel-id-input");
    const chKindSelect = /** @type {HTMLSelectElement} */ (
      el(doc, "select", {
        className: "ui-input",
        attrs: { "data-role": "channel-kind-select" },
      })
    );
    for (const kindOpt of CHANNEL_KINDS) {
      const opt = /** @type {HTMLOptionElement} */ (
        el(doc, "option", { text: kindOpt.label, attrs: { value: kindOpt.value } })
      );
      opt.value = kindOpt.value;
      chKindSelect.append(opt);
    }
    chKindSelect.value = CHANNEL_KINDS[0].value;
    const chLabelInput = textInput("채널 이름", "channel-label-input");
    const chUrlInput = textInput("공개 HTTPS 발신 URL (선택)", "channel-url-input");
    const chAllowInput = textInput("허용 발신자 ID (쉼표 구분)", "channel-allowlist-input");
    const chPluginInput = textInput("격리 플러그인 .exe 경로 (선택)", "channel-plugin-exe-input");
    const chPluginShaInput = textInput("격리 플러그인 SHA-256 (선택, 64자 hex)", "channel-plugin-sha256-input");
    const chConfirmRepinCheckbox = /** @type {HTMLInputElement} */ (
      el(doc, "input", {
        className: "ui-checkbox",
        attrs: { type: "checkbox", "data-role": "channel-confirm-repin-checkbox" },
      })
    );
    chConfirmRepinCheckbox.checked = false;
    const chConfirmRepinLabel = el(doc, "label", { className: "naru-repin-confirm-label" });
    chConfirmRepinLabel.append(
      chConfirmRepinCheckbox,
      el(doc, "span", { text: "플러그인 해시(SHA-256) 등록/재핀 확인" })
    );
    const chVaultSecretInput = textInput("Vault 비밀 참조명 (선택)", "channel-vault-secret-input");
    const chProjectInput = textInput("연결 프로젝트 ID (선택)", "channel-project-id-input");
    const chSessionInput = textInput("연결 세션 ID (선택)", "channel-session-id-input");
    const chRepinCompareTitle = el(doc, "strong", { attrs: { "data-role": "channel-repin-title" } });
    const chRepinComparePrev = el(doc, "div", { className: "naru-repin-hash", attrs: { "data-role": "channel-repin-prev" } });
    const chRepinCompareNext = el(doc, "div", { className: "naru-repin-hash", attrs: { "data-role": "channel-repin-next" } });
    const chRepinCompareNote = el(doc, "div", {
      text: "이전 고정 지문은 호스트 저장값, 새 후보 지문은 입력값이며 최종 실행 파일 일치 검증은 호스트가 수행합니다.",
    });
    const chRepinCompareBox = el(doc, "div", {
      className: "naru-repin-compare",
      attrs: { "data-role": "channel-repin-compare" },
    });
    chRepinCompareBox.hidden = true;
    chRepinCompareBox.append(chRepinCompareTitle, chRepinComparePrev, chRepinCompareNext, chRepinCompareNote);
    const addChannelBtn = el(doc, "button", {
      className: "ui-button ui-button--outline",
      text: "채널 추가",
      attrs: { type: "button", "data-action": "create-channel" },
    });
    const channelAdvancedBody = el(doc, "div", { className: "ui-disclosure-body" });
    channelAdvancedBody.append(
      chPluginInput,
      chPluginShaInput,
      chRepinCompareBox,
      chConfirmRepinLabel,
      chVaultSecretInput,
      chProjectInput,
      chSessionInput
    );
    const channelAdvancedDisclosure = el(doc, "details", {
      className: "ui-disclosure",
      attrs: { "data-role": "channel-advanced-disclosure" },
    });
    channelAdvancedDisclosure.append(
      el(doc, "summary", { text: "고급 · 플러그인 검증 및 프로젝트 연결" }),
      channelAdvancedBody
    );
    let repinBaselineKey = "";
    function updateRepinPreview(clearConfirm = false) {
      const idVal = String(chIdInput.value || "").trim();
      const exeVal = String(chPluginInput.value || "").trim();
      const shaVal = String(chPluginShaInput.value || "").trim().toLowerCase();
      const existing = idVal ? state.channels.find((c) => c.id === idVal) : null;
      const nextBaselineKey = existing
        ? `${idVal}\u0000${String(existing.plugin_exe_path || "")}\u0000${String(existing.plugin_sha256 || "")}`
        : `${idVal}\u0000\u0000`;
      if (clearConfirm || (repinBaselineKey !== "" && nextBaselineKey !== repinBaselineKey)) {
        chConfirmRepinCheckbox.checked = false;
      }
      repinBaselineKey = nextBaselineKey;
      const hadPlugin = Boolean(existing && (existing.plugin_exe_path || existing.plugin_sha256));
      addChannelBtn.textContent = existing ? "채널 변경 저장" : "채널 추가";
      if (!hadPlugin && !shaVal && !exeVal) {
        chRepinCompareBox.hidden = true;
        return;
      }
      /** @type {any} */ (channelAdvancedDisclosure).open = true;
      chRepinCompareBox.hidden = false;
      const prevPath = existing && existing.plugin_exe_path ? String(existing.plugin_exe_path) : "";
      const prevHash = existing && existing.plugin_sha256
        ? sanitizeDisplayText(String(existing.plugin_sha256))
        : "미고정 (최초 등록 시 호스트가 계산 또는 입력값 사용)";
      const isDetach = hadPlugin && exeVal.length === 0;
      const samePath = Boolean(prevPath && exeVal && prevPath.toLowerCase() === exeVal.toLowerCase());
      if (isDetach) {
        chRepinCompareTitle.textContent = `플러그인 분리 (${sanitizeDisplayText(idVal)})`;
        chRepinComparePrev.textContent = `이전 고정 지문 (호스트 저장값): ${prevHash} · 경로: ${sanitizeDisplayText(prevPath || "없음")}`;
        chRepinCompareNext.textContent = "새 제출 동작: 플러그인 실행 파일 연결 해제 (경로 비어 있음)";
        return;
      }
      if (!hadPlugin) {
        chRepinCompareTitle.textContent = "플러그인 최초 등록";
      } else if (samePath) {
        chRepinCompareTitle.textContent = `플러그인 변경 재핀 (${sanitizeDisplayText(idVal)})`;
      } else {
        chRepinCompareTitle.textContent = `플러그인 실행 파일 교체 · 재핀 (${sanitizeDisplayText(idVal)})`;
      }
      chRepinComparePrev.textContent = `이전 고정 지문 (호스트 저장값): ${prevHash}${prevPath ? ` · 경로: ${sanitizeDisplayText(prevPath)}` : ""}`;
      chRepinCompareNext.textContent = `새 후보 지문 (사용자 입력값): ${shaVal ? sanitizeDisplayText(shaVal) : "미입력 (실행 파일 경로로 호스트가 검증)"} · 경로: ${sanitizeDisplayText(exeVal)}`;
    }
    for (const watched of [chIdInput, chPluginInput, chPluginShaInput]) {
      watched.addEventListener("input", () => updateRepinPreview(true));
    }
    addChannelBtn.addEventListener("click", (event) => {
      const allowlist = String(chAllowInput.value || "")
        .split(",")
        .map((s) => s.trim())
        .filter(Boolean);
      void submitChannel(event, {
        id: String(chIdInput.value || "").trim(),
        kind: String(chKindSelect.value || CHANNEL_KINDS[0].value),
        label: String(chLabelInput.value || "").trim(),
        outbound_url: String(chUrlInput.value || "").trim(),
        sender_allowlist: allowlist,
        enabled: true,
        plugin_exe_path: String(chPluginInput.value || "").trim(),
        plugin_sha256: String(chPluginShaInput.value || "").trim(),
        confirm_repin: Boolean(chConfirmRepinCheckbox.checked),
        vault_secret_name: String(chVaultSecretInput.value || "").trim(),
        project_id: String(chProjectInput.value || "").trim(),
        session_id: String(chSessionInput.value || "").trim(),
      });
    });
    const channelControls = el(doc, "div", { className: "naru-channels-form" });
    channelControls.append(
      chIdInput,
      chKindSelect,
      chLabelInput,
      chUrlInput,
      chAllowInput,
      channelAdvancedDisclosure,
      addChannelBtn
    );

    const rootSection = el(doc, "section", { className: "naru-channels-panel" });
    const workerSection = el(doc, "div", { className: "naru-section-worker" });
    workerSection.append(el(doc, "h3", { text: "채널 처리 상태" }), workerSlot);

    const webhooksSection = el(doc, "div", { className: "naru-section-webhooks" });
    const webhookCeilingNote = el(doc, "div", {
      className: "naru-webhook-ceiling-note",
      text: `실행 권한 상한: ${WEBHOOK_EXECUTION_CEILING_TEXT}`,
      attrs: { "data-role": "webhook-section-ceiling" },
    });
    webhooksSection.append(
      el(doc, "h3", { text: "외부 알림으로 루틴 시작" }),
      webhookCeilingNote,
      webhookControls,
      webhooksSlot
    );

    const channelsSection = el(doc, "div", { className: "naru-section-channels" });
    channelsSection.append(el(doc, "h3", { text: "연결된 채널" }), channelControls, channelsSlot);

    const repliesSection = el(doc, "div", { className: "naru-section-replies" });
    repliesSection.append(el(doc, "h3", { text: "승인을 기다리는 답장" }), repliesSlot);

    const noticesSection = el(doc, "div", { className: "naru-section-routed-notices" });
    noticesSection.append(el(doc, "h3", { text: "수신 알림" }), noticesSlot);

    rootSection.append(statusBar, workerSection, webhooksSection, channelsSection, repliesSection, noticesSection);
    container.replaceChildren(rootSection);
    render();

    return {
      refresh,
      refreshWorkerStatus,
      submitWebhook,
      submitChannel,
      deleteChannel,
      setReplyChannel,
      getState: () => ({ ...state }),
      elements: { statusBar, workerSlot, webhooksSlot, channelsSlot, repliesSlot, noticesSlot },
    };
  }

  const exported = {
    CHANNEL_KINDS,
    WEBHOOK_EXECUTION_CEILING_TEXT,
    WEBHOOK_SOURCE_PRESETS,
    sanitizeDisplayText,
    maskOutboundUrl,
    formatWorkerTimestamp,
    isTrustedActivation,
    validatePublicHttpsUrl,
    validatePluginExePath,
    validateOptionalRoutingId,
    validateVaultSecretName,
    renderWebhooksList,
    renderChannelsList,
    renderRepliesQueue,
    renderRoutedNotices,
    renderWorkerStatus,
    createChannelsPanel,
  };

  /** @type {any} */ (root).NaruChannelsPanel = exported;
  if (typeof module === "object" && module && module.exports) {
    module.exports = exported;
  }
})(typeof globalThis !== "undefined" ? globalThis : this);
