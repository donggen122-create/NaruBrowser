// Vault Health Audit, Origin Binding, Multi-Manager Portability Import, and Active Host Autofill UI helpers.
// Uses strictly safe DOM construction (createElement, textContent, setAttribute, append, replaceChildren)
// and delegates all host calls through an injected transport callback (zero hardcoded API route strings).
(() => {
  "use strict";

  const V =
    (typeof globalThis !== "undefined" && /** @type {any} */ (globalThis).NaruVaultPortabilityValidators) ||
    (typeof require === "function" ? require("./vault_portability_validators.js") : null);
  if (!V) {
    throw new Error("vault_portability_validators.js가 먼저 로드되어야 합니다.");
  }

  const {
    CONTROL_OR_BIDI_RE,
    CONTROL_OR_BIDI_GLOBAL_RE,
    MAX_ENTRY_NAME_CHARS,
    MAX_ORIGIN_BYTES,
    MAX_USERNAME_LABEL_CHARS,
    MAX_PASSKEY_DISPLAY_NAME_CHARS,
    MIN_CREDENTIAL_ID_CHARS,
    MAX_CREDENTIAL_ID_CHARS,
    CREDENTIAL_ID_B64URL_RE,
    SYNC_ID_RE,
    MAX_SYNC_ENVELOPE_JSON_CHARS,
    MAX_DEK_TRANSFER_JSON_CHARS,
    DEFAULT_SYNC_OBJECT_ID,
    MIN_AUTO_LOCK_IDLE_SECS,
    MAX_AUTO_LOCK_IDLE_SECS,
    DEFAULT_AUTO_LOCK_IDLE_SECS,
    AUTO_LOCK_IDLE_PRESETS,
    MIN_PASSPHRASE_WORDS,
    MAX_PASSPHRASE_WORDS,
    DEFAULT_PASSPHRASE_WORDS,
    PASSPHRASE_SEPARATORS,
    MIN_BACKUP_FILE_BYTES,
    IMPORT_FORMATS,
    IMPORT_FORMAT_IDS,
    HEALTH_FLAG_LABELS,
    LENGTH_BUCKET_LABELS,
    IMPORT_STATUS_LABELS,
    IMPORT_REASON_LABELS,
    FILL_FIELD_TYPES,
    FILL_FIELD_TYPE_IDS,
    FILL_REJECT_MESSAGES,
    isTrustedActivation,
    sanitizeDisplayText,
    validateOriginInput,
    validateEntryName,
    validateUsernameLabel,
    validateHealthReport,
    validateImportPreview,
    validateImportCommitOutcome,
    validatePassphraseOptions,
    validateIdleTimeoutSecs,
    validateBackupHeaderInfo,
    validateFillOutcome,
    validateRpId,
    validatePasskeyOrigin,
    validateCredentialIdB64Url,
    validatePasskeyDisplayName,
    validatePasskeyMetadata,
    formatCredentialFingerprint,
    validateSyncId,
    validateSyncEnvelope,
    validateSyncImportOutcome,
    validateBase64UrlToken,
    validateIdentitySummary,
    validateSasCode6,
    validateDekTransferEnvelope,
    validateWorkspaceSyncResult,
  } = V;

  /**
   * Helper to build an element with optional className and textContent using safe DOM APIs only.
   * @param {Document} doc
   * @param {string} tag
   * @param {string} [className]
   * @param {string} [text]
   */
  function el(doc, tag, className, text) {
    const node = doc.createElement(tag);
    if (className) node.setAttribute("class", className);
    if (text !== undefined) node.textContent = text;
    return node;
  }

  /**
   * Renders a zero-plaintext VaultHealthReport into `container`.
   * @param {Document} doc
   * @param {HTMLElement} container
   * @param {ReturnType<typeof validateHealthReport>} report
   */
  function renderHealthReport(doc, container, report) {
    const summaryBox = el(doc, "div", "vault-health-summary");
    const scoreBadge = el(doc, "strong", "vault-health-score", `보안 점수: ${report.score} / 100`);
    const statsText =
      `전체 ${report.totalEntries}개 (비밀번호 ${report.passwordEntries}개 · TOTP ${report.totpEntries}개) · ` +
      `취약 ${report.weakCount}개 · 짧음 ${report.shortCount}개 · 중복 ${report.reusedCount}개 · 2FA 미설정 ${report.missingTotpCount}개`;
    const stats = el(doc, "p", "vault-health-stats", statsText);
    summaryBox.append(scoreBadge, stats);

    const list = el(doc, "ul", "vault-health-list");
    for (const item of report.items) {
      const li = el(doc, "li", "vault-health-item");
      const title = el(doc, "span", "vault-health-item-name", item.name || "(이름 없음)");
      const bucketLabel = LENGTH_BUCKET_LABELS[item.charLengthBucket] || item.charLengthBucket;
      const bucket = el(doc, "span", "vault-health-bucket", bucketLabel);
      li.append(title, bucket);

      if (item.hasOriginBinding) {
        li.append(el(doc, "span", "vault-badge vault-badge-origin", "오리진 연결됨"));
      }
      if (item.reuseGroupId !== null) {
        li.append(el(doc, "span", "vault-badge vault-badge-reuse", `중복 그룹 #${item.reuseGroupId}`));
      }
      if (item.flags.length === 0) {
        li.append(el(doc, "span", "vault-badge vault-badge-ok", item.isTotp ? "TOTP 항목" : "양호"));
      } else {
        for (const flag of item.flags) {
          const label = HEALTH_FLAG_LABELS[flag] || flag;
          li.append(el(doc, "span", `vault-badge vault-badge-${flag}`, label));
        }
      }
      list.append(li);
    }

    replaceChildrenCompat(container, summaryBox, list);
  }

  /**
   * Clears `parent` and appends replacement nodes safely without relying on multi-arg `replaceChildren(...)`.
   * @param {HTMLElement | null | undefined} parent
   * @param {...any} nodes
   */
  function replaceChildrenCompat(parent, ...nodes) {
    if (!parent) return;
    if (typeof parent.replaceChildren === "function") {
      parent.replaceChildren();
    }
    if (typeof parent.append === "function") {
      parent.append(...nodes);
    } else if (typeof parent.appendChild === "function") {
      for (const node of nodes) {
        parent.appendChild(node);
      }
    }
  }

  /**
   * Renders a zero-plaintext Phase-1 ImportPreviewResponse into `container`.
   * @param {Document} doc
   * @param {HTMLElement} container
   * @param {ReturnType<typeof validateImportPreview>} preview
   */
  function renderImportPreview(doc, container, preview) {
    const summaryText =
      `총 ${preview.summary.total}개 · 가져오기 가능 ${preview.summary.ready}개 · ` +
      `중복 ${preview.summary.duplicate}개 · 오류 ${preview.summary.invalid}개 · 한도 초과 ${preview.summary.overLimit}개`;
    const summaryEl = el(doc, "p", "vault-import-summary", summaryText);

    const table = el(doc, "table", "vault-import-table");
    const thead = el(doc, "thead");
    const headerRow = el(doc, "tr");
    for (const col of ["항목 이름", "오리진", "사용자 이름", "2FA", "상태", "사유"]) {
      headerRow.append(el(doc, "th", "", col));
    }
    thead.append(headerRow);

    const tbody = el(doc, "tbody");
    for (const row of preview.rows) {
      const tr = el(doc, "tr", `vault-import-row-${row.status}`);
      tr.append(
        el(doc, "td", "vault-import-name", row.name || "(이름 없음)"),
        el(doc, "td", "vault-import-origin", row.origin || "-"),
        el(doc, "td", "vault-import-user", row.usernameLabel || "-"),
        el(doc, "td", "vault-import-totp", row.hasTotp ? "TOTP 포함" : "-"),
        el(doc, "td", "vault-import-status", IMPORT_STATUS_LABELS[row.status] || row.status),
        el(
          doc,
          "td",
          "vault-import-reason",
          row.reasonCode ? IMPORT_REASON_LABELS[row.reasonCode] || row.reasonCode : "-"
        )
      );
      tbody.append(tr);
    }
    table.append(thead, tbody);
    replaceChildrenCompat(container, summaryEl, table);
  }

  /**
   * Renders non-secret OriginBinding entries into `container` with optional trusted unbind/fill buttons.
   * @param {Document} doc
   * @param {HTMLElement} container
   * @param {Record<string, { origin: string, username_label?: string | null, usernameLabel?: string | null }>} bindings
   * @param {{ onUnbind?: (name: string, event: any) => void, onFill?: (name: string, origin: string, fieldType: string, event: any) => void }} [handlers]
   */
  function renderOriginBindings(doc, container, bindings, handlers = {}) {
    const entries = Object.entries(bindings || {});
    if (entries.length === 0) {
      replaceChildrenCompat(container, el(doc, "p", "vault-origins-empty", "자동완성에 연결된 웹사이트가 없습니다."));
      return;
    }

    const list = el(doc, "ul", "vault-origins-list");
    for (const [rawName, binding] of entries) {
      const name = sanitizeDisplayText(rawName, MAX_ENTRY_NAME_CHARS);
      const origin = sanitizeDisplayText(binding?.origin, MAX_ORIGIN_BYTES);
      const userLabel = sanitizeDisplayText(
        binding?.usernameLabel ?? binding?.username_label ?? "",
        MAX_USERNAME_LABEL_CHARS
      );

      const li = el(doc, "li", "vault-origin-item");
      li.append(
        el(doc, "strong", "vault-origin-name", name),
        el(doc, "span", "vault-origin-url", origin)
      );
      if (userLabel) {
        li.append(el(doc, "span", "vault-origin-user", userLabel));
      }

      if (typeof handlers.onFill === "function") {
        const fillUserBtn = el(doc, "button", "vault-origin-fill-user-btn ui-button ui-button--outline ui-button--sm", "아이디 채우기");
        fillUserBtn.setAttribute("type", "button");
        fillUserBtn.addEventListener("click", (event) => {
          handlers.onFill?.(name, origin, "username", event);
        });
        const fillBtn = el(doc, "button", "vault-origin-fill-btn ui-button ui-button--outline ui-button--sm", "현재 탭 입력란에 안전하게 채우기");
        fillBtn.setAttribute("type", "button");
        fillBtn.addEventListener("click", (event) => {
          handlers.onFill?.(name, origin, "password", event);
        });
        const fillTotpBtn = el(doc, "button", "vault-origin-fill-totp-btn ui-button ui-button--outline ui-button--sm", "인증 코드 채우기");
        fillTotpBtn.setAttribute("type", "button");
        fillTotpBtn.setAttribute("data-action", "fill-focused-totp");
        fillTotpBtn.setAttribute("data-entry-name", name);
        fillTotpBtn.setAttribute("data-saved-origin", origin);
        fillTotpBtn.addEventListener("click", (event) => {
          handlers.onFill?.(name, origin, "totp_code", event);
        });
        li.append(fillUserBtn, fillBtn, fillTotpBtn);
      }
      if (typeof handlers.onUnbind === "function") {
        const unbindBtn = el(doc, "button", "vault-origin-unbind-btn ui-button ui-button--outline ui-button--sm", "연결 해제");
        unbindBtn.setAttribute("type", "button");
        unbindBtn.addEventListener("click", (event) => {
          handlers.onUnbind?.(name, event);
        });
        li.append(unbindBtn);
      }
      list.append(li);
    }

    replaceChildrenCompat(container, list);
  }

  /**
   * Renders non-secret BackupHeaderInfo metadata into `container` using pure safe DOM APIs.
   * @param {Document} doc
   * @param {HTMLElement} container
   * @param {ReturnType<typeof validateBackupHeaderInfo>} header
   */
  function renderBackupHeaderInfo(doc, container, header) {
    const card = el(doc, "div", "vault-backup-header-card");
    const title = el(doc, "strong", "vault-backup-header-version", `백업 포맷 v${header.formatVersion}`);
    const sizeText = el(
      doc,
      "span",
      "vault-backup-header-size",
      `파일 크기: ${header.fileBytes}바이트`
    );
    const totpBadge = el(
      doc,
      "span",
      header.supportsTotp ? "vault-badge vault-badge-ok" : "vault-badge vault-badge-muted",
      header.supportsTotp ? "TOTP 지원" : "TOTP 미지원"
    );
    const originBadge = el(
      doc,
      "span",
      header.includesOrigins ? "vault-badge vault-badge-origin" : "vault-badge vault-badge-muted",
      header.includesOrigins ? "오리진 연결 포함" : "오리진 연결 미포함"
    );
    card.append(title, sizeText, totpBadge, originBadge);
    replaceChildrenCompat(container, card);
  }

  /**
   * Renders the Windows Hello status indicator and trusted toggle button into `container`.
   * @param {Document} doc
   * @param {HTMLElement} container
   * @param {{ state: string, hasWindowsHello: boolean, windowsHelloAvailable: boolean }} helloState
   * @param {{ onToggle?: (enabled: boolean, event: any) => void, onUnlock?: (event: any) => void }} [handlers]
   */
  function renderWindowsHelloPanel(doc, container, helloState, handlers = {}) {
    const wrap = el(doc, "div", "vault-hello-panel");
    wrap.append(el(doc, "h3", "vault-hello-heading", "Windows Hello 로그인"));

    const unlocked = helloState.state === "unlocked";
    const locked = helloState.state === "locked";
    const available = helloState.windowsHelloAvailable === true;
    const enabled = helloState.hasWindowsHello === true;

    const statusText = !available
      ? "이 PC에서는 Windows Hello를 사용할 수 없습니다."
      : enabled
        ? "Windows Hello 지문·PIN 잠금 해제가 켜져 있습니다."
        : "Windows Hello 잠금 해제가 꺼져 있습니다.";
    const badge = el(
      doc,
      "p",
      "vault-hello-status",
      statusText
    );
    badge.setAttribute("data-hello-enabled", String(enabled));
    badge.setAttribute("data-hello-available", String(available));
    wrap.append(badge);

    if (unlocked && available) {
      const toggleBtn = el(
        doc,
        "button",
        "ui-button ui-button--outline",
        enabled ? "Windows Hello 끄기" : "Windows Hello 켜기"
      );
      toggleBtn.setAttribute("id", "vault-toggle-windows-hello");
      toggleBtn.setAttribute("type", "button");
      toggleBtn.setAttribute("data-action", "configure-windows-hello");
      toggleBtn.addEventListener("click", (ev) => {
        handlers.onToggle?.(!enabled, ev);
      });
      wrap.append(toggleBtn);
    } else if (locked && enabled) {
      const unlockBtn = el(doc, "button", "ui-button ui-button--solid", "Windows Hello로 열기");
      unlockBtn.setAttribute("type", "button");
      unlockBtn.setAttribute("data-action", "unlock-windows-hello");
      unlockBtn.addEventListener("click", (ev) => {
        handlers.onUnlock?.(ev);
      });
      wrap.append(unlockBtn);
    }

    replaceChildrenCompat(container, wrap);
  }

  /** @typedef {{ supported: boolean, origin: string, rpId: string }} TabPasskeyContext */

  /**
   * @typedef {{
   *   onRegister?: (input: { rp_id: string, origin: string, credential_id_b64url: string, user_display_name: string }, event: any) => void,
   *   onDelete?: (id: string, event: any) => void,
   *   webAuthnState?: { loaded: boolean, available: boolean, apiVersion: number },
   *   onWebAuthnMake?: (input: {
   *     rp_id: string,
   *     rp_name: string,
   *     origin: string,
   *     challenge_b64url: string,
   *     user_id_b64url: string,
   *     user_name: string,
   *     user_display_name: string,
   *   }, event: any) => void,
   *   onWebAuthnAssert?: (input: {
   *     rp_id: string,
   *     origin: string,
   *     challenge_b64url: string,
   *   }, event: any) => void,
   *   relayOutcome?: {
   *     operation: "create" | "get",
   *     verified_origin: string,
   *     verified_rp_id: string,
   *     credential_id_b64url: string,
   *   } | null,
   *   onRelayWebAuthnCreate?: (input: {
   *     rp_id?: string,
   *     rp_name?: string,
   *     challenge_b64url: string,
   *     user_id_b64url: string,
   *     user_name: string,
   *     user_display_name?: string,
   *   }, event: any) => void,
   *   onRelayWebAuthnGet?: (input: {
   *     rp_id?: string,
   *     challenge_b64url: string,
   *   }, event: any) => void,
   *   onFillActiveTabContext?: (event: Event) => TabPasskeyContext | null | Promise<TabPasskeyContext | null>,
   * }} PasskeyPanelHandlers
   */

  /**
   * Renders Passkey metadata entries (zero private keys), registration form, and Windows WebAuthn controls.
   * @param {Document} doc
   * @param {HTMLElement} container
   * @param {Array<ReturnType<typeof validatePasskeyMetadata>>} entries
   * @param {PasskeyPanelHandlers} [handlers]
   */
  function renderPasskeyPanel(doc, container, entries, handlers = {}) {
    const wrap = el(doc, "div", "vault-passkey-panel");
    wrap.append(
      el(doc, "h3", "vault-passkey-heading", "패스키"),
      el(doc, "p", "vault-webauthn-status", "비밀번호 없이 지문·PIN으로 사이트에 로그인하는 정보입니다.")
    );

    const ws = handlers.webAuthnState;
    if (handlers.webAuthnState) {
      const statusMsg = !ws || !ws.loaded
        ? "Windows Hello 패스키 상태를 확인하는 중입니다."
        : ws.available
          ? "이 PC에서 Windows Hello 패스키를 사용할 수 있습니다."
          : "이 PC에서는 Windows Hello 패스키를 사용할 수 없습니다.";
      const wsStatusEl = el(doc, "p", "vault-webauthn-status", statusMsg);
      wsStatusEl.setAttribute("data-role", "webauthn-status");
      wrap.append(wsStatusEl);
    }

    const safeEntries = Array.isArray(entries) ? entries : [];
    if (safeEntries.length === 0) {
      wrap.append(el(doc, "p", "vault-passkey-empty", "저장된 패스키가 없습니다."));
    } else {
      const list = el(doc, "ul", "vault-passkey-list");
      for (const entry of safeEntries) {
        const li = el(doc, "li", "vault-passkey-item");
        li.setAttribute("data-passkey-id", entry.id);
        const fingerprint = formatCredentialFingerprint(entry.credential_id_b64url);
        li.append(
          el(doc, "strong", "vault-passkey-rpid", entry.rp_id),
          el(doc, "span", "vault-passkey-origin", entry.origin),
          el(doc, "span", "vault-passkey-user", entry.user_display_name),
          el(doc, "code", "vault-passkey-fingerprint", `ID: ${fingerprint}`)
        );
        if (typeof handlers.onDelete === "function") {
          const delBtn = el(doc, "button", "ui-button ui-button--outline ui-button--sm", "삭제");
          delBtn.setAttribute("type", "button");
          delBtn.setAttribute("data-action", "delete-passkey-meta");
          delBtn.setAttribute("data-passkey-id", entry.id);
          delBtn.addEventListener("click", (ev) => {
            handlers.onDelete?.(entry.id, ev);
          });
          li.append(delBtn);
        }
        list.append(li);
      }
      wrap.append(list);
    }

    const hasAdvanced =
      typeof handlers.onWebAuthnMake === "function" ||
      typeof handlers.onWebAuthnAssert === "function" ||
      typeof handlers.onRelayWebAuthnCreate === "function" ||
      typeof handlers.onRelayWebAuthnGet === "function" ||
      typeof handlers.onRegister === "function" ||
      Boolean(handlers.relayOutcome);

    if (hasAdvanced) {
      const advDetails = el(doc, "details", "ui-disclosure vault-passkey-advanced");
      advDetails.setAttribute("data-role", "passkey-advanced-disclosure");
      if (handlers.relayOutcome) {
        advDetails.setAttribute("open", "open");
      }
      advDetails.append(el(doc, "summary", "", "고급 · 패스키 직접 등록 및 테스트"));
      const advBody = el(doc, "div", "ui-disclosure-body");

      if (
        typeof handlers.onWebAuthnMake === "function" ||
        typeof handlers.onWebAuthnAssert === "function" ||
        typeof handlers.onRelayWebAuthnCreate === "function" ||
        typeof handlers.onRelayWebAuthnGet === "function" ||
        handlers.relayOutcome
      ) {
        const webAuthnBox = el(doc, "div", "vault-webauthn-controls");
        webAuthnBox.setAttribute("data-role", "webauthn-controls");
        if (
          typeof handlers.onWebAuthnMake === "function" ||
          typeof handlers.onWebAuthnAssert === "function" ||
          typeof handlers.onRelayWebAuthnCreate === "function" ||
          typeof handlers.onRelayWebAuthnGet === "function"
        ) {
          /** @param {string} ph @param {string} id */
          const mkWebAuthnInput = (ph, id) => {
            const inp = /** @type {HTMLInputElement} */ (el(doc, "input", "ui-input"));
            inp.setAttribute("type", "text");
            inp.setAttribute("id", id);
            inp.setAttribute("placeholder", ph);
            inp.value = "";
            return inp;
          };
          const waRpIn = mkWebAuthnInput("사이트 도메인 (예: example.com)", "vault-webauthn-rp-id");
          const waOriginIn = mkWebAuthnInput("로그인 주소 (예: https://login.example.com)", "vault-webauthn-origin");
          const waRpNameIn = mkWebAuthnInput("서비스 이름", "vault-webauthn-rp-name");
          const waChallengeIn = mkWebAuthnInput("챌린지 값 (Base64URL)", "vault-webauthn-challenge");
          const waUserIdIn = mkWebAuthnInput("사용자 ID 값 (Base64URL)", "vault-webauthn-user-id");
          const waUserNameIn = mkWebAuthnInput("계정 이름 (예: user@example.com)", "vault-webauthn-user-name");
          const waDisplayNameIn = mkWebAuthnInput("표시 이름", "vault-webauthn-display-name");
          const waForm = el(doc, "div", "vault-webauthn-form");
          if (typeof handlers.onFillActiveTabContext === "function") {
            const fillTabBtn = el(doc, "button", "ui-button ui-button--outline", "현재 탭의 사이트 정보 가져오기");
            fillTabBtn.setAttribute("id", "vault-webauthn-autofill-tab");
            fillTabBtn.setAttribute("type", "button");
            fillTabBtn.setAttribute("data-role", "passkey-autofill-tab");
            fillTabBtn.setAttribute("data-action", "inspect-tab-passkey-context");
            fillTabBtn.addEventListener("click", (ev) => {
              void Promise.resolve(handlers.onFillActiveTabContext?.(ev)).then((ctx) => {
                if (!ctx || !ctx.supported) return;
                waRpIn.value = String(ctx.rpId || "");
                waOriginIn.value = String(ctx.origin || "");
                if (!waRpNameIn.value.trim()) waRpNameIn.value = String(ctx.rpId || "");
                const metaRp = doc.getElementById?.("vault-passkey-rp-id");
                const metaOrigin = doc.getElementById?.("vault-passkey-origin");
                if (metaRp && "value" in metaRp) /** @type {any} */ (metaRp).value = String(ctx.rpId || "");
                if (metaOrigin && "value" in metaOrigin) /** @type {any} */ (metaOrigin).value = String(ctx.origin || "");
              });
            });
            waForm.append(fillTabBtn);
          }
          waForm.append(waRpIn, waOriginIn, waRpNameIn, waChallengeIn, waUserIdIn, waUserNameIn, waDisplayNameIn);

          if (typeof handlers.onWebAuthnMake === "function") {
            const makeBtn = el(doc, "button", "ui-button ui-button--outline", "Windows Hello 패스키 생성");
            makeBtn.setAttribute("id", "vault-webauthn-make");
            makeBtn.setAttribute("type", "button");
            makeBtn.setAttribute("data-action", "webauthn-make-credential");
            makeBtn.addEventListener("click", (ev) => {
              handlers.onWebAuthnMake?.(
                {
                  rp_id: String(waRpIn.value || ""),
                  rp_name: String(waRpNameIn.value || waRpIn.value || ""),
                  origin: String(waOriginIn.value || ""),
                  challenge_b64url: String(waChallengeIn.value || ""),
                  user_id_b64url: String(waUserIdIn.value || ""),
                  user_name: String(waUserNameIn.value || ""),
                  user_display_name: String(waDisplayNameIn.value || waUserNameIn.value || ""),
                },
                ev
              );
            });
            waForm.append(makeBtn);
          }
          if (typeof handlers.onWebAuthnAssert === "function") {
            const assertBtn = el(doc, "button", "ui-button ui-button--outline", "Windows Hello 패스키 인증");
            assertBtn.setAttribute("id", "vault-webauthn-assert");
            assertBtn.setAttribute("type", "button");
            assertBtn.setAttribute("data-action", "webauthn-get-assertion");
            assertBtn.addEventListener("click", (ev) => {
              handlers.onWebAuthnAssert?.(
                {
                  rp_id: String(waRpIn.value || ""),
                  origin: String(waOriginIn.value || ""),
                  challenge_b64url: String(waChallengeIn.value || ""),
                },
                ev
              );
            });
            waForm.append(assertBtn);
          }
          if (typeof handlers.onRelayWebAuthnCreate === "function") {
            const relayCreateBtn = el(doc, "button", "ui-button ui-button--outline", "현재 탭 패스키 등록 테스트");
            relayCreateBtn.setAttribute("id", "vault-webauthn-relay-create");
            relayCreateBtn.setAttribute("type", "button");
            relayCreateBtn.setAttribute("data-role", "vault-webauthn-relay-create");
            relayCreateBtn.setAttribute("data-action", "relay-tab-webauthn-create");
            relayCreateBtn.addEventListener("click", (ev) => {
              handlers.onRelayWebAuthnCreate?.(
                {
                  rp_id: String(waRpIn.value || ""),
                  rp_name: String(waRpNameIn.value || ""),
                  challenge_b64url: String(waChallengeIn.value || ""),
                  user_id_b64url: String(waUserIdIn.value || ""),
                  user_name: String(waUserNameIn.value || ""),
                  user_display_name: String(waDisplayNameIn.value || waUserNameIn.value || ""),
                },
                ev
              );
            });
            waForm.append(relayCreateBtn);
          }
          if (typeof handlers.onRelayWebAuthnGet === "function") {
            const relayGetBtn = el(doc, "button", "ui-button ui-button--outline", "현재 탭 패스키 로그인 테스트");
            relayGetBtn.setAttribute("id", "vault-webauthn-relay-get");
            relayGetBtn.setAttribute("type", "button");
            relayGetBtn.setAttribute("data-role", "vault-webauthn-relay-get");
            relayGetBtn.setAttribute("data-action", "relay-tab-webauthn-get");
            relayGetBtn.addEventListener("click", (ev) => {
              handlers.onRelayWebAuthnGet?.(
                {
                  rp_id: String(waRpIn.value || ""),
                  challenge_b64url: String(waChallengeIn.value || ""),
                },
                ev
              );
            });
            waForm.append(relayGetBtn);
          }
          webAuthnBox.append(waForm);
        }
        if (handlers.relayOutcome && typeof handlers.relayOutcome === "object") {
          const ro = handlers.relayOutcome;
          const verifiedOrigin = sanitizeDisplayText(ro.verified_origin || "", MAX_ORIGIN_BYTES);
          const verifiedRpId = sanitizeDisplayText(ro.verified_rp_id || "", 253);
          const fingerprint = formatCredentialFingerprint(ro.credential_id_b64url || "");
          const opLabel = ro.operation === "create" ? "등록" : "인증";
          const relayOut = el(doc, "div", "vault-webauthn-relay-result");
          relayOut.setAttribute("data-role", "vault-webauthn-relay-result");
          relayOut.append(
            el(
              doc,
              "p",
              "vault-webauthn-relay-summary",
              `현재 탭 패스키 ${opLabel} · 검증된 주소: ${verifiedOrigin} · 도메인: ${verifiedRpId} · ID: ${fingerprint}`
            )
          );
          webAuthnBox.append(relayOut);
        }
        advBody.append(webAuthnBox);
      }

      if (typeof handlers.onRegister === "function") {
        /** @param {string} ph @param {string} id */
        const mkField = (ph, id) => {
          const inp = /** @type {HTMLInputElement} */ (el(doc, "input", "ui-input"));
          inp.setAttribute("type", "text");
          inp.setAttribute("id", id);
          inp.setAttribute("placeholder", ph);
          inp.value = "";
          return inp;
        };
        const rpIn = mkField("패스키 도메인 (예: example.com)", "vault-passkey-rp-id");
        const originIn = mkField("로그인 주소 (예: https://login.example.com)", "vault-passkey-origin");
        const credIn = mkField("패스키 식별자 (Base64URL, 16~256자)", "vault-passkey-cred-id");
        const userIn = mkField("사용자 표시 이름", "vault-passkey-user-name");
        const addBtn = el(doc, "button", "ui-button ui-button--outline", "패스키 정보 직접 등록");
        addBtn.setAttribute("id", "vault-register-passkey-meta");
        addBtn.setAttribute("type", "button");
        addBtn.setAttribute("data-action", "register-passkey-meta");
        addBtn.addEventListener("click", (ev) => {
          handlers.onRegister?.(
            {
              rp_id: String(rpIn.value || ""),
              origin: String(originIn.value || ""),
              credential_id_b64url: String(credIn.value || ""),
              user_display_name: String(userIn.value || ""),
            },
            ev
          );
        });
        const formBar = el(doc, "div", "vault-passkey-form");
        formBar.append(rpIn, originIn, credIn, userIn, addBtn);
        advBody.append(formBar);
      }

      advDetails.append(advBody);
      wrap.append(advDetails);
    }

    replaceChildrenCompat(container, wrap);
  }

  /**
   * @typedef {object} VaultServerSyncState
   * @property {boolean} loaded
   * @property {boolean} enrolled
   * @property {boolean} masterLockEnabled
   * @property {string} objectId
   * @property {string} accountId
   * @property {string} endpoint
   * @property {number} lastVersion
   * @property {string} [keyGenerationId]
   * @property {string} [workspaceObjectId]
   * @property {number} [workspaceLastVersion]
   * @property {boolean} [requiresSharedDek]
   * @property {string} [dekRecoveryGuidance]
   */

  /**
   * @typedef {object} VaultDekTransferState
   * @property {string} keyGenerationId
   * @property {string} sasCode
   * @property {string} envelopeJson
   * @property {number} expiresAtUnix
   * @property {string} summary
   */

  /**
   * @typedef {object} SyncPanelHandlers
   * @property {(params: { accountId: string, objectId: string }, event: Event) => void} [onExport]
   * @property {(params: { accountId: string, objectId: string, envelopeJson: string }, event: Event) => void} [onImport]
   * @property {VaultServerSyncState} [serverSyncState]
   * @property {Partial<VaultDekTransferState>} [dekTransferState]
   * @property {string} [workspaceSyncSummary]
   * @property {(objectId: string, event: Event) => void} [onServerSyncNow]
   * @property {(objectId: string, event: Event) => void} [onServerSyncPull]
   * @property {(event: Event) => void} [onExportDekTransfer]
   * @property {(params: { envelopeJson: string, expectedSas: string }, event: Event) => void} [onImportDekTransfer]
   * @property {(objectId: string, event: Event) => void} [onSyncWorkspaceNow]
   * @property {(objectId: string, event: Event) => void} [onSyncWorkspacePull]
   */

  /**
   * Renders the Zero-Knowledge E2EE Vault Sync section into `container`.
   * Displays only opaque encrypted envelope JSON, server sync status, and merge counts (zero plaintext).
   * @param {Document} doc
   * @param {HTMLElement} container
   * @param {{
   *   accountId: string,
   *   objectId: string,
   *   lastVersion: number | null,
   *   lastConflictCount: number,
   *   lastEnvelopeJson: string,
   *   lastImportSummary: string,
   * }} syncState
   * @param {SyncPanelHandlers} [handlers]
   */
  function renderSyncPanel(doc, container, syncState, handlers = {}) {
    const wrap = el(doc, "div", "vault-sync-panel");
    wrap.append(el(doc, "h3", "vault-sync-heading", "기기 동기화"));

    if (handlers.serverSyncState || handlers.onServerSyncNow || handlers.onServerSyncPull) {
      const ss = handlers.serverSyncState;
      const serverMsg = !ss || !ss.loaded
        ? "클라우드 동기화 상태를 확인하는 중입니다."
        : ss.enrolled && ss.masterLockEnabled
          ? `클라우드 동기화 켜짐 (${ss.accountId} · v${ss.lastVersion})`
          : ss.enrolled
            ? "동기화를 사용하려면 먼저 '잠금 · 보안'에서 금고 암호를 설정해 주세요."
            : "연결된 동기화 계정이 없습니다.";
      const serverEl = el(doc, "p", "vault-sync-server-status", serverMsg);
      serverEl.setAttribute("data-role", "sync-server-status");
      wrap.append(serverEl);
      if (ss && (ss.requiresSharedDek === true || (typeof ss.dekRecoveryGuidance === "string" && ss.dekRecoveryGuidance.trim()))) {
        const guidanceMsg =
          typeof ss.dekRecoveryGuidance === "string" && ss.dekRecoveryGuidance.trim()
            ? sanitizeDisplayText(ss.dekRecoveryGuidance.trim(), 300)
            : "다른 기기에서 동기화된 항목을 열려면 같은 금고 암호나 복구 키가 필요합니다.";
        const recoveryBanner = el(doc, "p", "vault-sync-recovery-note", guidanceMsg);
        recoveryBanner.setAttribute("data-role", "vault-sync-recovery-note");
        recoveryBanner.setAttribute("role", "note");
        wrap.append(recoveryBanner);
      }
    }

    const versionLabel = syncState.lastVersion !== null ? `v${syncState.lastVersion}` : "없음";
    const meta = el(
      doc,
      "p",
      "vault-sync-status",
      `계정: ${syncState.accountId} · 대상: ${syncState.objectId} · 최근 버전: ${versionLabel} · 충돌: ${syncState.lastConflictCount}건`
    );
    meta.setAttribute("data-role", "sync-status");
    wrap.append(meta);

    if (syncState.lastImportSummary) {
      const summaryEl = el(doc, "p", "vault-sync-import-summary", syncState.lastImportSummary);
      summaryEl.setAttribute("data-role", "sync-import-summary");
      wrap.append(summaryEl);
    }

    const objIn = /** @type {HTMLInputElement} */ (el(doc, "input", "ui-input"));
    objIn.setAttribute("type", "text");
    objIn.setAttribute("id", "vault-sync-object-id");
    objIn.setAttribute("placeholder", "동기화 이름 (기본: vault-primary)");
    objIn.value = syncState.objectId;

    const primaryBar = el(doc, "div", "vault-lock-actions");
    if (typeof handlers.onServerSyncNow === "function") {
      const serverNowBtn = el(doc, "button", "ui-button ui-button--solid", "지금 동기화");
      serverNowBtn.setAttribute("id", "vault-sync-server-now");
      serverNowBtn.setAttribute("type", "button");
      serverNowBtn.setAttribute("data-action", "sync-vault-now");
      serverNowBtn.addEventListener("click", (ev) => {
        handlers.onServerSyncNow?.(String(objIn.value || DEFAULT_SYNC_OBJECT_ID), ev);
      });
      primaryBar.append(serverNowBtn);
    }
    if (typeof handlers.onServerSyncPull === "function") {
      const serverPullBtn = el(doc, "button", "ui-button ui-button--outline", "서버에서 가져오기");
      serverPullBtn.setAttribute("id", "vault-sync-server-pull");
      serverPullBtn.setAttribute("type", "button");
      serverPullBtn.setAttribute("data-action", "sync-vault-pull");
      serverPullBtn.addEventListener("click", (ev) => {
        handlers.onServerSyncPull?.(String(objIn.value || DEFAULT_SYNC_OBJECT_ID), ev);
      });
      primaryBar.append(serverPullBtn);
    }
    if (primaryBar.children && primaryBar.children.length > 0) {
      wrap.append(primaryBar);
    }

    const advSync = el(doc, "details", "ui-disclosure vault-sync-advanced");
    advSync.setAttribute("data-role", "sync-advanced-disclosure");
    if (
      syncState.lastEnvelopeJson ||
      handlers.dekTransferState?.sasCode ||
      handlers.dekTransferState?.envelopeJson
    ) {
      advSync.setAttribute("open", "open");
    }
    advSync.append(el(doc, "summary", "", "고급 · 다른 기기 키 이전 및 수동 동기화"));
    const advBody = el(doc, "div", "ui-disclosure-body");

    const accIn = /** @type {HTMLInputElement} */ (el(doc, "input", "ui-input"));
    accIn.setAttribute("type", "text");
    accIn.setAttribute("id", "vault-sync-account-id");
    accIn.setAttribute("placeholder", "계정 ID (기본: default)");
    accIn.value = syncState.accountId;

    const exportBtn = el(doc, "button", "ui-button ui-button--outline", "암호화된 동기화 데이터 내보내기");
    exportBtn.setAttribute("id", "vault-export-sync-envelope");
    exportBtn.setAttribute("type", "button");
    exportBtn.setAttribute("data-action", "export-sync-envelope");
    exportBtn.addEventListener("click", (ev) => {
      handlers.onExport?.(
        {
          accountId: String(accIn.value || "default"),
          objectId: String(objIn.value || DEFAULT_SYNC_OBJECT_ID),
        },
        ev
      );
    });

    const envIn = /** @type {HTMLInputElement} */ (el(doc, "input", "ui-input"));
    envIn.setAttribute("type", "text");
    envIn.setAttribute("id", "vault-sync-envelope-input");
    envIn.setAttribute("placeholder", "복사한 동기화 데이터(JSON) 붙여넣기");
    envIn.value = "";

    const importBtn = el(doc, "button", "ui-button ui-button--solid", "동기화 데이터 가져오기");
    importBtn.setAttribute("id", "vault-import-sync-envelope");
    importBtn.setAttribute("type", "button");
    importBtn.setAttribute("data-action", "import-sync-envelope");
    importBtn.addEventListener("click", (ev) => {
      handlers.onImport?.(
        {
          accountId: String(accIn.value || "default"),
          objectId: String(objIn.value || DEFAULT_SYNC_OBJECT_ID),
          envelopeJson: String(envIn.value || ""),
        },
        ev
      );
    });

    const controls = el(doc, "div", "vault-sync-controls");
    controls.append(accIn, objIn, exportBtn, envIn, importBtn);
    advBody.append(controls);

    if (handlers.dekTransferState || handlers.onExportDekTransfer || handlers.onImportDekTransfer) {
      const dt = handlers.dekTransferState || {};
      const genId = handlers.serverSyncState?.keyGenerationId || dt.keyGenerationId || "";
      const dekSection = el(doc, "div", "vault-dek-transfer-section");
      dekSection.setAttribute("data-role", "vault-dek-transfer-section");
      const dekHead = el(doc, "h4", "vault-dek-heading", "다른 기기로 금고 키 옮기기");
      const dekTech = el(doc, "details", "vault-tech-details");
      dekTech.append(el(doc, "summary", undefined, "기술 정보 보기"));
      const genBadge = el(
        doc,
        "span",
        "ui-badge ui-badge--mono vault-dek-gen-badge",
        genId ? `키 세대: ${genId}` : "키 세대: 미확인"
      );
      genBadge.setAttribute("data-role", "vault-dek-generation");
      dekTech.append(genBadge);
      dekSection.append(dekHead, dekTech);

      if (dt.summary) {
        const dtSummaryEl = el(doc, "p", "vault-sync-status", dt.summary);
        dtSummaryEl.setAttribute("data-role", "vault-dek-summary");
        dekSection.append(dtSummaryEl);
      }

      const dekExportActions = el(doc, "div", "vault-sync-controls");
      if (typeof handlers.onExportDekTransfer === "function") {
        const exportDekBtn = el(doc, "button", "ui-button ui-button--outline", "새 기기 연결 키 만들기");
        exportDekBtn.setAttribute("id", "vault-dek-export");
        exportDekBtn.setAttribute("type", "button");
        exportDekBtn.setAttribute("data-role", "vault-dek-export");
        exportDekBtn.addEventListener("click", (ev) => {
          handlers.onExportDekTransfer?.(ev);
        });
        dekExportActions.append(exportDekBtn);
      }
      dekSection.append(dekExportActions);

      if (dt.sasCode) {
        const sasBox = el(
          doc,
          "p",
          "vault-dek-sas-box",
          `두 기기에서 확인할 6자리 코드 (15분 유효): ${dt.sasCode}`
        );
        sasBox.setAttribute("data-role", "vault-dek-sas-output");
        dekSection.append(sasBox);
      }
      if (dt.envelopeJson) {
        const dekOutTa = /** @type {HTMLTextAreaElement} */ (el(doc, "textarea", "ui-input"));
        dekOutTa.setAttribute("readonly", "readonly");
        dekOutTa.setAttribute("rows", "3");
        dekOutTa.setAttribute("data-role", "vault-dek-envelope-output");
        dekOutTa.value = dt.envelopeJson;
        dekSection.append(dekOutTa);
      }

      if (typeof handlers.onImportDekTransfer === "function") {
        const dekImportTa = /** @type {HTMLTextAreaElement} */ (el(doc, "textarea", "ui-input"));
        dekImportTa.setAttribute("rows", "3");
        dekImportTa.setAttribute("placeholder", "다른 기기에서 받은 연결 데이터(JSON) 붙여넣기");
        dekImportTa.setAttribute("data-role", "vault-dek-envelope-input");
        dekImportTa.value = "";
        const sasIn = /** @type {HTMLInputElement} */ (el(doc, "input", "ui-input"));
        sasIn.setAttribute("type", "text");
        sasIn.setAttribute("maxlength", "8");
        sasIn.setAttribute("placeholder", "6자리 확인 코드");
        sasIn.setAttribute("data-role", "vault-dek-sas-input");
        sasIn.value = "";
        const importDekBtn = el(doc, "button", "ui-button ui-button--solid", "금고 키 가져오기 적용");
        importDekBtn.setAttribute("id", "vault-dek-import");
        importDekBtn.setAttribute("type", "button");
        importDekBtn.setAttribute("data-role", "vault-dek-import");
        importDekBtn.addEventListener("click", (ev) => {
          handlers.onImportDekTransfer?.(
            {
              envelopeJson: String(dekImportTa.value || ""),
              expectedSas: String(sasIn.value || ""),
            },
            ev
          );
        });
        const dekImportBar = el(doc, "div", "vault-sync-controls");
        dekImportBar.append(dekImportTa, sasIn, importDekBtn);
        dekSection.append(dekImportBar);
      }
      advBody.append(dekSection);
    }

    if (typeof handlers.onSyncWorkspaceNow === "function" || typeof handlers.onSyncWorkspacePull === "function") {
      /** @type {Partial<VaultServerSyncState>} */
      const ss = handlers.serverSyncState || {};
      const wsSection = el(doc, "div", "vault-workspace-sync-section");
      wsSection.setAttribute("data-role", "vault-workspace-sync-section");
      const wsHeading = el(doc, "h4", "vault-dek-heading", "열린 탭·작업 세션 동기화");
      const wsTech = el(doc, "details", "vault-tech-details");
      wsTech.append(el(doc, "summary", undefined, "동기화 버전 정보"));
      const wsVerBadge = el(
        doc,
        "span",
        "ui-badge vault-ws-version-badge",
        `버전: v${Number(ss.workspaceLastVersion || 0)}`
      );
      wsVerBadge.setAttribute("data-role", "vault-ws-sync-version");
      wsTech.append(wsVerBadge);
      wsSection.append(wsHeading, wsTech);

      if (handlers.workspaceSyncSummary) {
        const wsSummaryEl = el(doc, "p", "vault-sync-status", handlers.workspaceSyncSummary);
        wsSummaryEl.setAttribute("data-role", "vault-ws-sync-summary");
        wsSection.append(wsSummaryEl);
      }

      const wsControls = el(doc, "div", "vault-sync-controls");
      if (typeof handlers.onSyncWorkspaceNow === "function") {
        const wsNowBtn = el(doc, "button", "ui-button ui-button--solid", "세션 지금 동기화");
        wsNowBtn.setAttribute("id", "vault-ws-sync-now");
        wsNowBtn.setAttribute("type", "button");
        wsNowBtn.setAttribute("data-role", "vault-ws-sync-now");
        wsNowBtn.addEventListener("click", (ev) => {
          handlers.onSyncWorkspaceNow?.(String(ss.workspaceObjectId || "workspace-sessions"), ev);
        });
        wsControls.append(wsNowBtn);
      }
      if (typeof handlers.onSyncWorkspacePull === "function") {
        const wsPullBtn = el(doc, "button", "ui-button ui-button--outline", "세션 가져오기");
        wsPullBtn.setAttribute("id", "vault-ws-sync-pull");
        wsPullBtn.setAttribute("type", "button");
        wsPullBtn.setAttribute("data-role", "vault-ws-sync-pull");
        wsPullBtn.addEventListener("click", (ev) => {
          handlers.onSyncWorkspacePull?.(String(ss.workspaceObjectId || "workspace-sessions"), ev);
        });
        wsControls.append(wsPullBtn);
      }
      wsSection.append(wsControls);
      advBody.append(wsSection);
    }

    if (syncState.lastEnvelopeJson) {
      const pre = el(doc, "pre", "vault-sync-envelope-output", syncState.lastEnvelopeJson);
      pre.setAttribute("data-role", "sync-envelope-output");
      advBody.append(pre);
    }

    advSync.append(advBody);
    wrap.append(advSync);

    replaceChildrenCompat(container, wrap);
  }

  /**
   * Renders encrypted Identity profile masked summaries (zero plaintext PII in DOM) and autofill triggers.
   * @param {Document} doc
   * @param {HTMLElement} container
   * @param {Array<ReturnType<typeof validateIdentitySummary>>} entries
   * @param {{
   *   onUpsert?: (profile: {
   *     label: string,
   *     full_name: string,
   *     email: string,
   *     phone: string,
   *     address_line1: string,
   *     postal_code: string,
   *     country: string,
   *   }, event: any) => Promise<any> | any,
   *   onDelete?: (id: string, event: any) => void,
   *   onAutofill?: (params: { entryName: string, savedOrigin: string, fieldType: string }, event: any) => void,
   * }} [handlers]
   */
  function renderIdentityPanel(doc, container, entries, handlers = {}) {
    const wrap = el(doc, "div", "vault-identity-panel");
    wrap.append(
      el(doc, "h3", "vault-identity-heading", "주소 · 연락처"),
      el(doc, "p", "vault-identity-empty", "이름·연락처·주소를 안전하게 가려 표시하고 자동완성에 사용합니다.")
    );

    const safeEntries = Array.isArray(entries) ? entries : [];
    if (safeEntries.length === 0) {
      wrap.append(el(doc, "p", "vault-identity-empty", "저장된 주소·연락처가 없습니다."));
    } else {
      const list = el(doc, "ul", "vault-identity-list");
      for (const entry of safeEntries) {
        const li = el(doc, "li", "vault-identity-item");
        li.setAttribute("data-identity-id", entry.id);
        li.append(
          el(doc, "strong", "vault-identity-label", entry.label),
          el(
            doc,
            "span",
            "vault-identity-masked",
            `${entry.maskedName || "-"} · ${entry.maskedEmail || "-"} · ${entry.maskedPhone || "-"}`
          ),
          el(
            doc,
            "span",
            "vault-identity-flags",
            `주소 ${entry.hasAddress ? "등록됨" : "미등록"} · 우편번호 ${entry.hasPostalCode ? "등록됨" : "미등록"}`
          )
        );
        if (typeof handlers.onAutofill === "function") {
          const originIn = /** @type {HTMLInputElement} */ (el(doc, "input", "ui-input"));
          originIn.setAttribute("type", "text");
          originIn.setAttribute("data-role", "identity-autofill-origin");
          originIn.setAttribute("data-identity-id", entry.id);
          originIn.setAttribute("placeholder", "자동완성할 https:// 사이트 주소");
          originIn.value = "";
          li.append(originIn);

          const fillSpecs = [
            ["identity_full_name", "이름 채우기"],
            ["identity_email", "이메일 채우기"],
            ["identity_phone", "전화번호 채우기"],
            ["identity_address", "주소 채우기"],
            ["identity_postal_code", "우편번호 채우기"],
          ];
          const fillBar = el(doc, "div", "vault-identity-fill-actions");
          for (const [fieldType, label] of fillSpecs) {
            const btn = el(doc, "button", "ui-button ui-button--outline ui-button--sm", label);
            btn.setAttribute("type", "button");
            btn.setAttribute("data-action", "identity-autofill");
            btn.setAttribute("data-identity-id", entry.id);
            btn.setAttribute("data-field-type", fieldType);
            btn.addEventListener("click", (ev) => {
              handlers.onAutofill?.(
                {
                  entryName: entry.id,
                  savedOrigin: String(originIn.value || "").trim(),
                  fieldType,
                },
                ev
              );
            });
            fillBar.append(btn);
          }
          li.append(fillBar);
        }
        if (typeof handlers.onDelete === "function") {
          const delBtn = el(doc, "button", "ui-button ui-button--outline ui-button--sm", "삭제");
          delBtn.setAttribute("type", "button");
          delBtn.setAttribute("data-action", "identity-delete");
          delBtn.setAttribute("data-identity-id", entry.id);
          delBtn.addEventListener("click", (ev) => {
            handlers.onDelete?.(entry.id, ev);
          });
          li.append(delBtn);
        }
        list.append(li);
      }
      wrap.append(list);
    }

    if (typeof handlers.onUpsert === "function") {
      const addDetails = el(doc, "details", "ui-disclosure");
      if (safeEntries.length === 0) addDetails.setAttribute("open", "open");
      addDetails.append(el(doc, "summary", "", "+ 새 주소 · 연락처 추가"));
      const addBody = el(doc, "div", "ui-disclosure-body");
      /** @param {string} ph @param {string} id @param {string} [val] */
      const mkText = (ph, id, val = "") => {
        const inp = /** @type {HTMLInputElement} */ (el(doc, "input", "ui-input"));
        inp.setAttribute("type", "text");
        inp.setAttribute("id", id);
        inp.setAttribute("placeholder", ph);
        inp.value = val;
        return inp;
      };
      const labelIn = mkText("프로필 이름 (예: 집, 회사)", "vault-identity-label");
      const nameIn = mkText("성명", "vault-identity-fullname");
      const emailIn = mkText("이메일", "vault-identity-email");
      const phoneIn = mkText("전화번호", "vault-identity-phone");
      const addrIn = mkText("주소", "vault-identity-address1");
      const postalIn = mkText("우편번호", "vault-identity-postal");
      const countryIn = mkText("국가 코드 (예: KR)", "vault-identity-country", "KR");
      const saveBtn = el(doc, "button", "ui-button ui-button--solid", "주소·연락처 저장");
      saveBtn.setAttribute("id", "vault-identity-save");
      saveBtn.setAttribute("type", "button");
      saveBtn.setAttribute("data-action", "identity-upsert");
      saveBtn.addEventListener("click", (ev) => {
        void Promise.resolve(
          handlers.onUpsert?.(
            {
              label: String(labelIn.value || ""),
              full_name: String(nameIn.value || ""),
              email: String(emailIn.value || ""),
              phone: String(phoneIn.value || ""),
              address_line1: String(addrIn.value || ""),
              postal_code: String(postalIn.value || ""),
              country: String(countryIn.value || "KR"),
            },
            ev
          )
        ).then((saved) => {
          if (saved) {
            labelIn.value = "";
            nameIn.value = "";
            emailIn.value = "";
            phoneIn.value = "";
            addrIn.value = "";
            postalIn.value = "";
          }
        });
      });
      const form = el(doc, "div", "vault-identity-form");
      form.append(labelIn, nameIn, emailIn, phoneIn, addrIn, postalIn, countryIn, saveBtn);
      addBody.append(form);
      addDetails.append(addBody);
      wrap.append(addDetails);
    }

    replaceChildrenCompat(container, wrap);
  }

  /**
   * Resolves the host Vault transport callback from explicit injection or `win.naruApi.vault`.
   * @param {any} options
   * @returns {(payload: Record<string, unknown>) => Promise<any>}
   */
  function resolveVaultTransport(options) {
    if (typeof options?.vaultRequest === "function") {
      return options.vaultRequest;
    }
    const winVault = options?.win?.naruApi?.vault;
    if (typeof winVault === "function") {
      return (payload) => winVault(payload);
    }
    throw new Error("Vault API 전송 함수를 찾을 수 없습니다.");
  }

  /**
   * Unwraps a standard host response `{ ok, ... }` or `{ json: { ok, ... } }`.
   * @param {any} raw
   */
  function unwrapHostReply(raw) {
    const body = raw && typeof raw === "object" && raw.json && typeof raw.json === "object" ? raw.json : raw;
    if (!body || typeof body !== "object") {
      throw new Error("Vault 응답을 읽지 못했습니다.");
    }
    if (body.ok === false) {
      const msg = typeof body.error === "string" && body.error.trim()
        ? sanitizeDisplayText(body.error, 200)
        : "Vault 요청을 처리하지 못했습니다.";
      throw new Error(msg);
    }
    return body;
  }

  /**
   * @typedef {{
   *   win: any,
   *   doc: Document,
   *   vaultRequest?: (payload: Record<string, unknown>) => Promise<any>,
   *   paymentPolicyRequest?: (payload: Record<string, unknown>) => Promise<any>,
   *   controlsContainer?: HTMLElement | null,
   *   helloContainer?: HTMLElement | null,
   *   healthContainer?: HTMLElement | null,
   *   importPreviewContainer?: HTMLElement | null,
   *   originsContainer?: HTMLElement | null,
   *   passkeysContainer?: HTMLElement | null,
   *   syncContainer?: HTMLElement | null,
   *   identityContainer?: HTMLElement | null,
   *   paymentPolicyContainer?: HTMLElement | null,
   *   backupHeaderContainer?: HTMLElement | null,
   *   healthToolsContainer?: HTMLElement | null,
   *   originsToolsContainer?: HTMLElement | null,
   *   importToolsContainer?: HTMLElement | null,
   *   passphraseToolsContainer?: HTMLElement | null,
   *   securityToolsContainer?: HTMLElement | null,
   *   backupInspectToolsContainer?: HTMLElement | null,
   *   statusElement?: HTMLElement | null,
   *   initialIdleTimeoutSecs?: number | null,
   *   onLockSnapshot?: (snapshot: any) => void,
   *   onVaultChanged?: () => void,
   * }} VaultPortabilityOptions
   */

  /**
   * Creates a stateful controller coordinating Health Audit, Origin Bindings, Two-Phase Import,
   * Active Host Autofill, and non-secret 1-Card Payment Policy with strict trusted user activation gating.
   * @param {VaultPortabilityOptions} options
   */
  function createVaultPortabilityController(options) {
    const { win, doc } = options;
    const transport = resolveVaultTransport(options);
    /** @type {((payload: Record<string, unknown>) => Promise<any>) | null} */
    const paymentTransport =
      typeof options.paymentPolicyRequest === "function"
        ? options.paymentPolicyRequest
        : typeof win?.naruApi?.paymentPolicy === "function"
          ? (payload) => win.naruApi.paymentPolicy(payload)
          : null;

    /** @type {ReturnType<typeof validateImportPreview> | null} */
    let stagedPreview = null;
    let importGeneration = 0;
    let busy = false;
    /** @type {HTMLSelectElement | null} */
    let idleSelectEl = null;
    /** @type {number | null} */
    let pendingIdleTimeoutSecs =
      typeof options.initialIdleTimeoutSecs === "number" ? options.initialIdleTimeoutSecs : null;
    /** @type {Record<string, { origin: string, username_label?: string | null, usernameLabel?: string | null }>} */
    let cachedBindings = {};
    /** @type {{ state: string, hasWindowsHello: boolean, windowsHelloAvailable: boolean }} */
    let helloState = {
      state: "uninitialized",
      hasWindowsHello: false,
      windowsHelloAvailable: false,
    };
    /** @type {Array<ReturnType<typeof validatePasskeyMetadata>>} */
    let passkeys = [];
    /** @type {Array<ReturnType<typeof validateIdentitySummary>>} */
    let identities = [];
    /** @type {any} */
    let lastPaymentPolicyData = null;
    const cardSecretState = {
      loaded: false,
      hasCardSecret: false,
      /** @type {string | null} */
      cardId: null,
      /** @type {string | null} */
      last4: null,
    };
    const webAuthnState = {
      loaded: false,
      available: false,
      apiVersion: 0,
    };
    /** @type {{ operation: "create" | "get", verified_origin: string, verified_rp_id: string, credential_id_b64url: string, client_data_json_b64url: string } | null} */
    let webAuthnRelayOutcome = null;
    const serverSyncState = {
      loaded: false,
      enrolled: false,
      masterLockEnabled: false,
      objectId: DEFAULT_SYNC_OBJECT_ID,
      accountId: "default",
      endpoint: "",
      lastVersion: 0,
      keyGenerationId: "",
      workspaceObjectId: "workspace-sessions",
      workspaceLastVersion: 0,
      requiresSharedDek: false,
      dekRecoveryGuidance: "",
    };
    const syncState = {
      accountId: "default",
      objectId: DEFAULT_SYNC_OBJECT_ID,
      /** @type {number | null} */
      lastVersion: null,
      lastConflictCount: 0,
      lastEnvelopeJson: "",
      lastImportSummary: "",
    };
    /** @type {VaultDekTransferState} */
    const dekTransferState = {
      keyGenerationId: "",
      sasCode: "",
      envelopeJson: "",
      expiresAtUnix: 0,
      summary: "",
    };
    let workspaceSyncSummary = "";

    /** @param {number | null | undefined} idleTimeoutSecs */
    function syncIdleTimeoutValue(idleTimeoutSecs) {
      if (
        typeof idleTimeoutSecs !== "number" ||
        !Number.isSafeInteger(idleTimeoutSecs) ||
        idleTimeoutSecs < MIN_AUTO_LOCK_IDLE_SECS ||
        idleTimeoutSecs > MAX_AUTO_LOCK_IDLE_SECS
      ) {
        return;
      }
      pendingIdleTimeoutSecs = idleTimeoutSecs;
      if (!idleSelectEl) return;
      const target = String(idleTimeoutSecs);
      const hasOption = Array.from(idleSelectEl.children || []).some(
        (opt) => opt.getAttribute?.("value") === target || /** @type {HTMLOptionElement} */ (opt).value === target
      );
      if (!hasOption) {
        const customOpt = /** @type {HTMLOptionElement} */ (
          el(doc, "option", "", `${Math.round(idleTimeoutSecs / 60)}분 (${idleTimeoutSecs}초)`)
        );
        customOpt.setAttribute("value", target);
        customOpt.value = target;
        idleSelectEl.append(customOpt);
      }
      idleSelectEl.value = target;
    }

    /** @type {{ onUnbind: (name: string, event: any) => Promise<any>, onFill: (name: string, origin: string, fieldType: string, event: any) => Promise<any> }} */
    const originHandlers = {
      onUnbind: (name, ev) => unbindOrigin(name, ev),
      onFill: (name, origin, fieldType, ev) =>
        fillFocusedField(
          {
            entryName: name,
            savedOrigin: origin,
            fieldType: FILL_FIELD_TYPE_IDS.has(fieldType) ? fieldType : "password",
          },
          ev
        ),
    };

    /** @param {string} message @param {boolean} [isError] */
    function announce(message, isError = false) {
      if (!options.statusElement) return;
      options.statusElement.textContent = message;
      options.statusElement.setAttribute("data-state", isError ? "error" : "info");
    }

    function clearImportPreview() {
      importGeneration += 1;
      stagedPreview = null;
      if (options.importPreviewContainer) replaceChildrenCompat(options.importPreviewContainer);
    }

    function clearView() {
      clearImportPreview();
      cachedBindings = {};
      passkeys = [];
      identities = [];
      lastPaymentPolicyData = null;
      cardSecretState.loaded = false;
      cardSecretState.hasCardSecret = false;
      cardSecretState.cardId = null;
      cardSecretState.last4 = null;
      webAuthnState.loaded = false;
      webAuthnState.available = false;
      webAuthnState.apiVersion = 0;
      webAuthnRelayOutcome = null;
      serverSyncState.loaded = false;
      serverSyncState.enrolled = false;
      serverSyncState.masterLockEnabled = false;
      serverSyncState.lastVersion = 0;
      serverSyncState.keyGenerationId = "";
      serverSyncState.workspaceLastVersion = 0;
      dekTransferState.keyGenerationId = "";
      dekTransferState.sasCode = "";
      dekTransferState.envelopeJson = "";
      dekTransferState.expiresAtUnix = 0;
      dekTransferState.summary = "";
      workspaceSyncSummary = "";
      syncState.lastVersion = null;
      syncState.lastConflictCount = 0;
      syncState.lastEnvelopeJson = "";
      syncState.lastImportSummary = "";
      if (options.helloContainer) replaceChildrenCompat(options.helloContainer);
      if (options.healthContainer) replaceChildrenCompat(options.healthContainer);
      if (options.originsContainer) replaceChildrenCompat(options.originsContainer);
      if (options.passkeysContainer) replaceChildrenCompat(options.passkeysContainer);
      if (options.syncContainer) replaceChildrenCompat(options.syncContainer);
      if (options.identityContainer) replaceChildrenCompat(options.identityContainer);
      if (options.paymentPolicyContainer) replaceChildrenCompat(options.paymentPolicyContainer);
      if (options.backupHeaderContainer) replaceChildrenCompat(options.backupHeaderContainer);
    }

    async function refreshOrigins() {
      if (!options.originsContainer) return null;
      try {
        const reply = unwrapHostReply(await transport({ action: "list_origins" }));
        const bindings = reply.bindings && typeof reply.bindings === "object" ? reply.bindings : {};
        cachedBindings = bindings;
        renderOriginBindings(doc, options.originsContainer, bindings, originHandlers);
        return bindings;
      } catch {
        return null;
      }
    }

    /** @param {any} event */
    async function runHealthAudit(event) {
      if (busy || !isTrustedActivation(event, win)) return null;
      busy = true;
      try {
        const reply = unwrapHostReply(await transport({ action: "audit_health" }));
        const report = validateHealthReport(reply.report ?? reply);
        if (options.healthContainer) {
          renderHealthReport(doc, options.healthContainer, report);
        }
        announce(`보안 점검 완료: 점수 ${report.score}점 (취약 ${report.weakCount}개, 중복 ${report.reusedCount}개)`);
        return report;
      } catch (err) {
        const msg = err instanceof Error ? err.message : "보안 점검에 실패했습니다.";
        announce(msg, true);
        return null;
      } finally {
        busy = false;
      }
    }

    /**
     * @param {string} entryName
     * @param {string} rawOrigin
     * @param {string | null | undefined} usernameLabel
     * @param {any} event
     */
    async function bindOrigin(entryName, rawOrigin, usernameLabel, event) {
      if (busy || !isTrustedActivation(event, win)) return null;
      const validName = validateEntryName(entryName);
      if (!validName) {
        announce("항목 이름은 제어 문자 없이 1~80자로 적어 주세요.", true);
        return null;
      }
      const checkedOrigin = validateOriginInput(rawOrigin);
      if (!checkedOrigin.ok) {
        announce("error" in checkedOrigin ? checkedOrigin.error : "오리진 형식이 올바르지 않습니다.", true);
        return null;
      }
      const checkedUser = validateUsernameLabel(usernameLabel);
      if (!checkedUser.ok) {
        announce("error" in checkedUser ? checkedUser.error : "사용자 이름 형식이 올바르지 않습니다.", true);
        return null;
      }
      busy = true;
      try {
        const boundOrigin = "origin" in checkedOrigin ? checkedOrigin.origin : "";
        /** @type {Record<string, unknown>} */
        const payload = {
          action: "bind_origin",
          name: validName,
          origin: boundOrigin,
        };
        if ("label" in checkedUser && checkedUser.label !== null) {
          payload.username_label = checkedUser.label;
        }
        const reply = unwrapHostReply(await transport(payload));
        const bindings = reply.bindings && typeof reply.bindings === "object" ? reply.bindings : {};
        cachedBindings = bindings;
        if (options.originsContainer) {
          renderOriginBindings(doc, options.originsContainer, bindings, originHandlers);
        }
        announce(`"${validName}" 항목을 ${boundOrigin}에 연결했습니다.`);
        return bindings;
      } catch (err) {
        const msg = err instanceof Error ? err.message : "오리진 연결에 실패했습니다.";
        announce(msg, true);
        return null;
      } finally {
        busy = false;
      }
    }

    /**
     * @param {string} entryName
     * @param {any} event
     */
    async function unbindOrigin(entryName, event) {
      if (busy || !isTrustedActivation(event, win)) return null;
      const validName = validateEntryName(entryName);
      if (!validName) {
        announce("해제할 항목 이름이 올바르지 않습니다.", true);
        return null;
      }
      busy = true;
      try {
        const reply = unwrapHostReply(await transport({ action: "unbind_origin", name: validName }));
        const bindings = reply.bindings && typeof reply.bindings === "object" ? reply.bindings : {};
        cachedBindings = bindings;
        if (options.originsContainer) {
          renderOriginBindings(doc, options.originsContainer, bindings, originHandlers);
        }
        announce(`"${validName}" 항목의 오리진 연결을 해제했습니다.`);
        return bindings;
      } catch (err) {
        const msg = err instanceof Error ? err.message : "오리진 연결 해제에 실패했습니다.";
        announce(msg, true);
        return null;
      } finally {
        busy = false;
      }
    }

    /**
     * Phase 1 of two-phase import: host reads file natively and returns zero-plaintext preview + token.
     * @param {string} format
     * @param {any} event
     */
    async function previewImport(format, event) {
      if (busy || !isTrustedActivation(event, win)) return null;
      if (typeof format !== "string" || !IMPORT_FORMAT_IDS.has(format)) {
        announce("지원하지 않는 비밀번호 관리자 내보내기 형식입니다.", true);
        return null;
      }
      clearImportPreview();
      const generation = importGeneration;
      busy = true;
      try {
        const reply = unwrapHostReply(await transport({ action: "preview_import", format }));
        if (generation !== importGeneration) return null;
        if (reply.cancelled === true) {
          announce("가져오기 파일 선택을 취소했습니다.");
          return null;
        }
        const preview = validateImportPreview(reply.preview ?? reply);
        stagedPreview = preview;
        if (options.importPreviewContainer) {
          renderImportPreview(doc, options.importPreviewContainer, preview);
        }
        announce(
          `미리보기 준비 완료: ${preview.summary.ready}개 가져오기 가능 (중복 ${preview.summary.duplicate}개, 오류 ${preview.summary.invalid}개)`
        );
        return preview;
      } catch (err) {
        if (generation !== importGeneration) return null;
        const msg = err instanceof Error ? err.message : "가져오기 미리보기에 실패했습니다.";
        announce(msg, true);
        return null;
      } finally {
        busy = false;
      }
    }

    /**
     * Phase 2 of two-phase import: commits staged preview token on explicit trusted confirmation.
     * @param {any} event
     */
    async function commitImport(event) {
      if (busy || !isTrustedActivation(event, win)) return null;
      if (!stagedPreview || !stagedPreview.importToken) {
        announce("먼저 가져올 파일을 선택해 미리보기를 확인해 주세요.", true);
        return null;
      }
      const token = stagedPreview.importToken;
      const generation = importGeneration;
      busy = true;
      try {
        const reply = unwrapHostReply(
          await transport({ action: "commit_import", import_token: token })
        );
        if (generation !== importGeneration) return null;
        const outcome = validateImportCommitOutcome(reply.outcome ?? reply);
        clearImportPreview();
        announce(
          `항목 ${outcome.imported}개(TOTP ${outcome.totpImported}개 포함)를 가져왔습니다. 중복 ${outcome.skippedDuplicates}개는 건너뛰었습니다. 가져오기가 완료되었습니다. 보안상 디스크에 남은 평문 내보내기 파일(.csv/.json)을 즉시 영구 삭제하시기 바랍니다.`
        );
        return outcome;
      } catch (err) {
        if (generation !== importGeneration) return null;
        const msg = err instanceof Error ? err.message : "가져오기 적용에 실패했습니다.";
        announce(msg, true);
        return null;
      } finally {
        busy = false;
      }
    }

    /**
     * Clears staged import preview state without calling the host.
     * @param {any} event
     */
    function cancelImportPreview(event) {
      if (busy || !isTrustedActivation(event, win)) return false;
      clearImportPreview();
      announce("가져오기 미리보기를 취소했습니다.");
      return true;
    }

    /**
     * Active Host Autofill: sends explicit trusted fill request to the browser host.
     * @param {{ entryName: string, savedOrigin: string, fieldType: string, tabId?: number }} params
     * @param {any} event
     */
    async function fillFocusedField(params, event) {
      if (busy || !isTrustedActivation(event, win)) return null;
      const validName = validateEntryName(params?.entryName);
      if (!validName) {
        announce("자동완성할 Vault 항목 이름이 올바르지 않습니다.", true);
        return null;
      }
      const checkedOrigin = validateOriginInput(params?.savedOrigin);
      if (!checkedOrigin.ok) {
        announce("error" in checkedOrigin ? checkedOrigin.error : "오리진 형식이 올바르지 않습니다.", true);
        return null;
      }
      const fieldType = params?.fieldType;
      if (typeof fieldType !== "string" || !FILL_FIELD_TYPE_IDS.has(fieldType)) {
        announce("자동완성 입력란 종류가 올바르지 않습니다.", true);
        return null;
      }
      const boundOrigin = "origin" in checkedOrigin ? checkedOrigin.origin : "";
      /** @type {Record<string, unknown>} */
      const payload = {
        action: "fill_focused_field",
        entry_name: validName,
        saved_origin: boundOrigin,
        field_type: fieldType,
      };
      if (params?.tabId !== undefined) {
        if (!Number.isSafeInteger(params.tabId) || params.tabId <= 0) {
          announce("대상 탭 ID가 올바르지 않습니다.", true);
          return null;
        }
        payload.tab_id = params.tabId;
      }

      busy = true;
      try {
        const reply = unwrapHostReply(await transport(payload));
        const outcome = validateFillOutcome(reply);
        announce(outcome.message, !outcome.filled);
        return outcome;
      } catch (err) {
        const msg = err instanceof Error ? err.message : "자동완성 실행에 실패했습니다.";
        announce(msg, true);
        return null;
      } finally {
        busy = false;
      }
    }

    /** @param {any} policyData */
    function renderPaymentPolicy(policyData) {
      lastPaymentPolicyData = policyData;
      const container = options.paymentPolicyContainer;
      if (!container) return;
      const wrap = el(doc, "div", "vault-payment-policy");
      wrap.append(el(doc, "h3", "vault-payment-heading", "결제 카드와 사용 한도"));
      const cards = Array.isArray(policyData?.cards) ? policyData.cards : [];
      const ledgerCount = typeof policyData?.ledgerCount === "number" ? policyData.ledgerCount : 0;
      const maxLedger = typeof policyData?.maxLedgerEntries === "number" ? policyData.maxLedgerEntries : 512;

      const summary = el(
        doc,
        "p",
        "vault-payment-summary",
        `등록된 카드 ${cards.length} / 1개 (카드 1장 · 1회 및 월 한도 설정)`
      );
      wrap.append(summary);

      const advPayment = el(doc, "details", "ui-disclosure");
      advPayment.append(el(doc, "summary", "", "고급 · 결제 기록 점검"));
      const advPayBody = el(doc, "div", "ui-disclosure-body");
      advPayBody.append(
        el(doc, "p", "vault-payment-summary", `결제 승인 기록: ${ledgerCount} / ${maxLedger}건`)
      );
      const actionBar = el(doc, "div", "vault-payment-actions");
      const verifyBtn = el(doc, "button", "ui-button ui-button--outline ui-button--sm", "결제 기록 이상 확인");
      verifyBtn.setAttribute("type", "button");
      verifyBtn.addEventListener("click", (ev) => {
        void verifyPaymentLedger(ev);
      });
      const resetBtn = el(doc, "button", "ui-button ui-button--outline ui-button--sm", "결제 기록 기준점 새로고침");
      resetBtn.setAttribute("type", "button");
      resetBtn.addEventListener("click", (ev) => {
        void resetPaymentLedger(ev);
      });
      actionBar.append(verifyBtn, resetBtn);
      advPayBody.append(actionBar);
      advPayment.append(advPayBody);

      if (cards.length > 0) {
        const list = el(doc, "ul", "vault-payment-cards");
        for (const card of cards) {
          const item = el(doc, "li", "vault-payment-card-item");
          const cardLabel = sanitizeDisplayText(card?.label, 64);
          const cardId = sanitizeDisplayText(card?.card_id, 64);
          const last4 = sanitizeDisplayText(card?.last4, 4);
          const cur = sanitizeDisplayText(card?.currency, 3);
          item.append(
            el(
              doc,
              "span",
              "vault-payment-card-meta",
              `${cardLabel} (**** ${last4}) · 1회 한도 ${card?.per_tx_limit_minor ?? 0} ${cur} / 월 한도 ${card?.monthly_limit_minor ?? 0} ${cur}`
            )
          );
          const delBtn = el(doc, "button", "ui-button ui-button--outline ui-button--sm", "카드 삭제");
          delBtn.setAttribute("type", "button");
          delBtn.addEventListener("click", (ev) => {
            void deletePaymentCard(cardId, ev);
          });
          item.append(delBtn);
          list.append(item);
        }
        wrap.append(list);

        const primaryCard = cards[0];
        const primaryCardId = sanitizeDisplayText(primaryCard?.card_id, 64);
        const primaryLast4 = sanitizeDisplayText(primaryCard?.last4, 4);
        const hasSecret = Boolean(
          cardSecretState.hasCardSecret &&
            (!cardSecretState.cardId || cardSecretState.cardId === primaryCardId)
        );
        const secretBox = el(doc, "div", "vault-card-secret-box");
        secretBox.setAttribute("data-role", "card-secret-box");
        const secretMsg = hasSecret
          ? `카드 번호가 안전하게 등록됨 (끝자리 ${cardSecretState.last4 || primaryLast4})`
          : cardSecretState.loaded
            ? "카드 번호가 아직 등록되지 않았습니다."
            : "카드 번호 등록 상태를 확인하는 중입니다.";
        const secretStatusEl = el(doc, "p", "vault-card-secret-status", secretMsg);
        secretStatusEl.setAttribute("data-role", "card-secret-status");
        secretBox.append(secretStatusEl);

        const secretActions = el(doc, "div", "vault-payment-actions");
        const enrollBtn = el(
          doc,
          "button",
          "ui-button ui-button--outline",
          "Windows 창에서 카드 번호 등록"
        );
        enrollBtn.setAttribute("id", "vault-card-secret-enroll");
        enrollBtn.setAttribute("type", "button");
        enrollBtn.setAttribute("data-action", "card-secret-enroll-prompt");
        enrollBtn.addEventListener("click", (ev) => {
          void enrollCardSecretPrompt(primaryCardId, ev);
        });
        secretActions.append(enrollBtn);

        if (hasSecret) {
          const delSecretBtn = el(doc, "button", "ui-button ui-button--outline", "저장한 카드 번호 삭제");
          delSecretBtn.setAttribute("id", "vault-card-secret-delete");
          delSecretBtn.setAttribute("type", "button");
          delSecretBtn.setAttribute("data-action", "card-secret-delete");
          delSecretBtn.addEventListener("click", (ev) => {
            void deleteCardSecret(primaryCardId, ev);
          });
          secretActions.append(delSecretBtn);
        }
        secretBox.append(secretActions);

        if (hasSecret) {
          const defaultMerchant =
            Array.isArray(primaryCard?.allowed_merchants) && typeof primaryCard.allowed_merchants[0] === "string"
              ? sanitizeDisplayText(primaryCard.allowed_merchants[0], MAX_ORIGIN_BYTES)
              : "";
          const merchantIn = /** @type {HTMLInputElement} */ (el(doc, "input", "ui-input"));
          merchantIn.setAttribute("type", "text");
          merchantIn.setAttribute("data-role", "card-autofill-origin");
          merchantIn.setAttribute("placeholder", "결제 사이트 주소 (https://...)");
          merchantIn.value = defaultMerchant;

          const cardFillBar = el(doc, "div", "vault-card-autofill-actions");
          const cardFields = [
            ["card_number", "카드 번호 입력"],
            ["card_holder", "소유자명 입력"],
            ["card_expiry_mm_yy", "유효기간(MM/YY) 입력"],
            ["card_expiry_month", "만료 월 입력"],
            ["card_expiry_year", "만료 연도 입력"],
          ];
          for (const [fieldType, label] of cardFields) {
            const fillBtn = el(doc, "button", "ui-button ui-button--outline ui-button--sm", label);
            fillBtn.setAttribute("type", "button");
            fillBtn.setAttribute("data-action", "card-autofill");
            fillBtn.setAttribute("data-field-type", fieldType);
            fillBtn.addEventListener("click", (ev) => {
              void fillFocusedField(
                {
                  entryName: primaryCardId,
                  savedOrigin: String(merchantIn.value || "").trim(),
                  fieldType,
                },
                ev
              );
            });
            cardFillBar.append(fillBtn);
          }
          const autofillDetails = el(doc, "details", "ui-disclosure");
          autofillDetails.append(el(doc, "summary", "", "현재 탭 결제창에 항목별 입력"));
          const autofillBody = el(doc, "div", "ui-disclosure-body");
          autofillBody.append(merchantIn, cardFillBar);
          autofillDetails.append(autofillBody);
          secretBox.append(autofillDetails);
        }
        wrap.append(secretBox);
      } else {
        /** @param {string} ph @param {string} val */
        const mkInput = (ph, val = "") => {
          const inp = /** @type {HTMLInputElement} */ (el(doc, "input", "ui-input"));
          inp.setAttribute("type", "text");
          inp.setAttribute("placeholder", ph);
          inp.value = val;
          return inp;
        };
        const cidIn = mkInput("카드 식별자 (기본: primary)", "primary");
        const labelIn = mkInput("카드 별명 (예: 생활비 카드 · 번호 입력 금지)");
        const last4In = mkInput("카드 끝 4자리 (예: 4242)");
        const brandSel = /** @type {HTMLSelectElement} */ (el(doc, "select", "ui-input"));
        for (const b of ["visa", "mastercard", "amex", "domestic", "other"]) {
          const opt = /** @type {HTMLOptionElement} */ (el(doc, "option", "", b));
          opt.setAttribute("value", b);
          opt.value = b;
          brandSel.append(opt);
        }
        brandSel.value = "visa";
        const expMonthIn = mkInput("만료 월 (1~12)", "12");
        const expYearIn = mkInput("만료 연도 (예: 2028)", "2028");
        const curIn = mkInput("통화 (KRW/USD)", "KRW");
        const perTxIn = mkInput("1회 결제 한도", "100000");
        const monthlyIn = mkInput("월간 결제 한도", "500000");
        const originsIn = mkInput("허용 https:// 결제 사이트 (쉼표 구분)");
        const saveBtn = el(doc, "button", "ui-button ui-button--solid", "결제 카드 한도 등록");
        saveBtn.setAttribute("type", "button");
        saveBtn.addEventListener("click", (ev) => {
          const merchants = String(originsIn.value || "")
            .split(",")
            .map((s) => s.trim())
            .filter(Boolean);
          void upsertPaymentCard(
            {
              card_id: String(cidIn.value || "").trim(),
              label: String(labelIn.value || "").trim(),
              last4: String(last4In.value || "").trim(),
              brand: String(brandSel.value || "visa"),
              exp_month: Number(expMonthIn.value || 12),
              exp_year: Number(expYearIn.value || 2028),
              currency: String(curIn.value || "KRW").trim().toUpperCase(),
              per_tx_limit_minor: Number(perTxIn.value || 0),
              monthly_limit_minor: Number(monthlyIn.value || 0),
              allowed_merchants: merchants,
              enabled: true,
            },
            ev
          );
        });
        const cardForm = el(doc, "div", "vault-payment-card-form");
        cardForm.append(
          cidIn,
          labelIn,
          last4In,
          brandSel,
          expMonthIn,
          expYearIn,
          curIn,
          perTxIn,
          monthlyIn,
          originsIn,
          saveBtn
        );
        wrap.append(cardForm);
      }

      wrap.append(advPayment);
      replaceChildrenCompat(container, wrap);
    }

    async function refreshPaymentPolicy() {
      if (!paymentTransport || !options.paymentPolicyContainer) return null;
      try {
        const reply = unwrapHostReply(await paymentTransport({ action: "list" }));
        renderPaymentPolicy(reply);
        return reply;
      } catch {
        return null;
      }
    }

    /** @param {any} event */
    async function verifyPaymentLedger(event) {
      if (!paymentTransport || busy || !isTrustedActivation(event, win)) return null;
      busy = true;
      try {
        const reply = unwrapHostReply(await paymentTransport({ action: "verify_ledger" }));
        const valid = reply.chainValid === true;
        announce(
          valid
            ? `결제 원장 검증 통과 (${reply.ledgerEntries ?? 0}건)`
            : "결제 원장 무결성 검증 실패가 감지되었습니다.",
          !valid
        );
        return reply;
      } catch (err) {
        const msg = err instanceof Error ? err.message : "결제 원장 검증에 실패했습니다.";
        announce(msg, true);
        return null;
      } finally {
        busy = false;
      }
    }

    /** @param {any} event */
    async function resetPaymentLedger(event) {
      if (!paymentTransport || busy || !isTrustedActivation(event, win)) return null;
      busy = true;
      try {
        const reply = unwrapHostReply(await paymentTransport({ action: "reset_ledger" }));
        announce(`결제 원장 체크포인트 회전 완료 (누적 seq ${reply.checkpointSeq ?? 0})`);
        const listed = unwrapHostReply(await paymentTransport({ action: "list" }));
        renderPaymentPolicy(listed);
        return reply;
      } catch (err) {
        const msg = err instanceof Error ? err.message : "결제 원장 회전에 실패했습니다.";
        announce(msg, true);
        return null;
      } finally {
        busy = false;
      }
    }

    /** @param {Record<string, unknown>} card @param {any} event */
    async function upsertPaymentCard(card, event) {
      if (!paymentTransport || busy || !isTrustedActivation(event, win)) return null;
      busy = true;
      try {
        const reply = unwrapHostReply(await paymentTransport({ action: "upsert_card", card }));
        const listed = unwrapHostReply(await paymentTransport({ action: "list" }));
        renderPaymentPolicy(listed);
        announce("결제 카드 정책을 저장했습니다.");
        return reply;
      } catch (err) {
        const msg = err instanceof Error ? err.message : "결제 카드 정책 저장에 실패했습니다.";
        announce(msg, true);
        return null;
      } finally {
        busy = false;
      }
    }

    /** @param {string} cardId @param {any} event */
    async function deletePaymentCard(cardId, event) {
      if (!paymentTransport || busy || !isTrustedActivation(event, win)) return null;
      busy = true;
      try {
        const reply = unwrapHostReply(await paymentTransport({ action: "delete_card", card_id: cardId }));
        cardSecretState.loaded = true;
        cardSecretState.hasCardSecret = false;
        cardSecretState.cardId = null;
        cardSecretState.last4 = null;
        const listed = unwrapHostReply(await paymentTransport({ action: "list" }));
        renderPaymentPolicy(listed);
        announce("등록된 결제 카드 정책을 삭제했습니다.");
        return reply;
      } catch (err) {
        const msg = err instanceof Error ? err.message : "결제 카드 삭제에 실패했습니다.";
        announce(msg, true);
        return null;
      } finally {
        busy = false;
      }
    }

    /**
     * Generates and seals a CSPRNG passphrase inside the native host (Zero-Plaintext-JS).
     * @param {string} entryName
     * @param {Record<string, unknown> | null | undefined} rawOptions
     * @param {any} event
     */
    async function generatePassphrase(entryName, rawOptions, event) {
      if (busy || !isTrustedActivation(event, win)) return null;
      const validName = validateEntryName(entryName);
      if (!validName) {
        announce("항목 이름은 제어 문자 없이 1~80자로 적어 주세요.", true);
        return null;
      }
      const checkedOpts = validatePassphraseOptions(rawOptions);
      if (!checkedOpts.ok) {
        announce("error" in checkedOpts ? checkedOpts.error : "암호구 생성 옵션이 올바르지 않습니다.", true);
        return null;
      }
      busy = true;
      try {
        const opts = "options" in checkedOpts ? checkedOpts.options : null;
        const reply = unwrapHostReply(
          await transport({
            action: "generate_passphrase",
            name: validName,
            options: opts,
          })
        );
        const wordCount = Number.isSafeInteger(reply.wordCount)
          ? reply.wordCount
          : opts?.word_count ?? DEFAULT_PASSPHRASE_WORDS;
        const entropyBits = Number.isSafeInteger(reply.entropyBits) && reply.entropyBits >= 0
          ? reply.entropyBits
          : 0;
        announce(
          `"${validName}" 항목의 암호구를 생성해 안전하게 저장했습니다 (${wordCount}단어, 약 ${entropyBits}비트).`
        );
        return { name: validName, wordCount, entropyBits };
      } catch (err) {
        const msg = err instanceof Error ? err.message : "암호구 생성에 실패했습니다.";
        announce(msg, true);
        return null;
      } finally {
        busy = false;
      }
    }

    /**
     * Updates the Vault inactivity auto-lock timeout (`300..=3600` seconds) via the native host.
     * @param {number} idleSecs
     * @param {any} event
     */
    async function setAutoLockTimeout(idleSecs, event) {
      if (busy || !isTrustedActivation(event, win)) return null;
      const checked = validateIdleTimeoutSecs(idleSecs);
      if (!checked.ok) {
        announce("error" in checked ? checked.error : "자동 잠금 시간 값이 올바르지 않습니다.", true);
        return null;
      }
      busy = true;
      try {
        const targetSecs = "idleSecs" in checked ? checked.idleSecs : DEFAULT_AUTO_LOCK_IDLE_SECS;
        const reply = unwrapHostReply(
          await transport({
            action: "set_auto_lock_timeout",
            idle_secs: targetSecs,
          })
        );
        const applied =
          Number.isSafeInteger(reply?.lock?.idleTimeoutSecs) &&
          reply.lock.idleTimeoutSecs >= MIN_AUTO_LOCK_IDLE_SECS &&
          reply.lock.idleTimeoutSecs <= MAX_AUTO_LOCK_IDLE_SECS
            ? reply.lock.idleTimeoutSecs
            : targetSecs;
        syncIdleTimeoutValue(applied);
        announce(`Vault 자동 잠금 시간을 ${Math.round(applied / 60)}분(${applied}초)으로 설정했습니다.`);
        return { idleTimeoutSecs: applied, lock: reply.lock ?? null };
      } catch (err) {
        const msg = err instanceof Error ? err.message : "자동 잠금 시간 변경에 실패했습니다.";
        announce(msg, true);
        return null;
      } finally {
        busy = false;
      }
    }

    /**
     * Inspects a `.naruvault` backup file header natively without decrypting or exposing secrets.
     * @param {any} event
     */
    async function inspectBackupHeader(event) {
      if (busy || !isTrustedActivation(event, win)) return null;
      busy = true;
      try {
        const reply = unwrapHostReply(await transport({ action: "inspect_backup_header" }));
        if (reply.cancelled === true) {
          announce("백업 파일 헤더 검사를 취소했습니다.");
          return null;
        }
        const header = validateBackupHeaderInfo(reply.header ?? reply);
        if (options.backupHeaderContainer) {
          renderBackupHeaderInfo(doc, options.backupHeaderContainer, header);
        }
        announce(
          `백업 파일 확인 완료: v${header.formatVersion} (${header.fileBytes}바이트, 오리진 ${header.includesOrigins ? "포함" : "미포함"})`
        );
        return header;
      } catch (err) {
        const msg = err instanceof Error ? err.message : "백업 파일 헤더를 확인하지 못했습니다.";
        announce(msg, true);
        return null;
      } finally {
        busy = false;
      }
    }

    function mountControls() {
      const container = options.controlsContainer;
      const hasSplitSlots = Boolean(
        options.healthToolsContainer ||
        options.originsToolsContainer ||
        options.importToolsContainer ||
        options.passphraseToolsContainer ||
        options.securityToolsContainer ||
        options.backupInspectToolsContainer
      );
      if (!container && !hasSplitSlots) return;

      const auditBtn = el(doc, "button", "ui-button ui-button--outline", "비밀번호 보안 점검 실행");
      auditBtn.setAttribute("id", "vault-run-audit");
      auditBtn.setAttribute("type", "button");
      auditBtn.addEventListener("click", (ev) => {
        void runHealthAudit(ev);
      });

      const refreshOriginsBtn = el(doc, "button", "ui-button ui-button--outline", "연결 목록 새로고침");
      refreshOriginsBtn.setAttribute("type", "button");
      refreshOriginsBtn.addEventListener("click", (ev) => {
        if (busy || !isTrustedActivation(ev, win)) return;
        void refreshOrigins();
      });

      /** @param {string} ph */
      const mkText = (ph) => {
        const inp = /** @type {HTMLInputElement} */ (el(doc, "input", "ui-input"));
        inp.setAttribute("type", "text");
        inp.setAttribute("placeholder", ph);
        inp.value = "";
        return inp;
      };
      const entryIn = mkText("저장된 항목 이름");
      const originIn = mkText("웹사이트 주소 (예: https://example.com)");
      const userIn = mkText("아이디/이메일 라벨 (선택)");
      const bindBtn = el(doc, "button", "ui-button ui-button--outline", "웹사이트 연결");
      bindBtn.setAttribute("type", "button");
      bindBtn.addEventListener("click", (ev) => {
        void bindOrigin(
          String(entryIn.value || ""),
          String(originIn.value || ""),
          String(userIn.value || "").trim() || null,
          ev
        );
      });

      const formatSelect = /** @type {HTMLSelectElement} */ (el(doc, "select", "ui-input"));
      formatSelect.setAttribute("id", "vault-import-format");
      for (const fmt of IMPORT_FORMATS) {
        const opt = /** @type {HTMLOptionElement} */ (el(doc, "option", "", fmt.label));
        opt.setAttribute("value", fmt.id);
        opt.value = fmt.id;
        formatSelect.append(opt);
      }
      formatSelect.value = IMPORT_FORMATS[0].id;

      const previewBtn = el(doc, "button", "ui-button ui-button--outline", "가져오기 파일 미리보기");
      previewBtn.setAttribute("type", "button");
      previewBtn.addEventListener("click", (ev) => {
        void previewImport(String(formatSelect.value || IMPORT_FORMATS[0].id), ev);
      });
      const commitBtn = el(doc, "button", "ui-button ui-button--solid", "미리보기 적용(가져오기)");
      commitBtn.setAttribute("type", "button");
      commitBtn.addEventListener("click", (ev) => {
        void commitImport(ev);
      });
      const cancelBtn = el(doc, "button", "ui-button ui-button--outline", "미리보기 취소");
      cancelBtn.setAttribute("type", "button");
      cancelBtn.addEventListener("click", (ev) => {
        cancelImportPreview(ev);
      });

      const auditBar = el(doc, "div", "vault-portability-bar");
      auditBar.append(auditBtn, refreshOriginsBtn);
      const bindBar = el(doc, "div", "vault-portability-bind-bar");
      bindBar.append(entryIn, originIn, userIn, bindBtn);
      const importBar = el(doc, "div", "vault-portability-import-bar");
      importBar.append(formatSelect, previewBtn, commitBtn, cancelBtn);

      const passNameIn = mkText("암호구 저장 항목 이름");
      const wordCountSel = /** @type {HTMLSelectElement} */ (el(doc, "select", "ui-input"));
      wordCountSel.setAttribute("id", "vault-passphrase-words");
      for (let count = MIN_PASSPHRASE_WORDS; count <= MAX_PASSPHRASE_WORDS; count += 1) {
        const opt = /** @type {HTMLOptionElement} */ (el(doc, "option", "", `${count}단어`));
        opt.setAttribute("value", String(count));
        opt.value = String(count);
        wordCountSel.append(opt);
      }
      wordCountSel.value = String(DEFAULT_PASSPHRASE_WORDS);

      const sepSel = /** @type {HTMLSelectElement} */ (el(doc, "select", "ui-input"));
      sepSel.setAttribute("id", "vault-passphrase-separator");
      for (const sep of PASSPHRASE_SEPARATORS) {
        const label = sep === " " ? "공백" : sep;
        const opt = /** @type {HTMLOptionElement} */ (el(doc, "option", "", label));
        opt.setAttribute("value", sep);
        opt.value = sep;
        sepSel.append(opt);
      }
      sepSel.value = "-";

      const capInput = /** @type {HTMLInputElement} */ (el(doc, "input", "vault-passphrase-cap"));
      capInput.setAttribute("id", "vault-passphrase-cap");
      capInput.setAttribute("type", "checkbox");
      capInput.setAttribute("aria-label", "첫 글자 대문자 포함");
      capInput.setAttribute("title", "첫 글자 대문자 포함");
      capInput.checked = false;
      const capLabel = el(doc, "label", "vault-portability-check");
      capLabel.setAttribute("for", "vault-passphrase-cap");
      capLabel.append(capInput, el(doc, "span", "", "대문자"));

      const numInput = /** @type {HTMLInputElement} */ (el(doc, "input", "vault-passphrase-num"));
      numInput.setAttribute("id", "vault-passphrase-num");
      numInput.setAttribute("type", "checkbox");
      numInput.setAttribute("aria-label", "숫자 포함");
      numInput.setAttribute("title", "숫자 포함");
      numInput.checked = true;
      const numLabel = el(doc, "label", "vault-portability-check");
      numLabel.setAttribute("for", "vault-passphrase-num");
      numLabel.append(numInput, el(doc, "span", "", "숫자 포함"));

      const genPassBtn = el(doc, "button", "ui-button ui-button--outline", "암호구 생성 및 저장");
      genPassBtn.setAttribute("id", "vault-generate-passphrase");
      genPassBtn.setAttribute("type", "button");
      genPassBtn.addEventListener("click", (ev) => {
        void generatePassphrase(
          String(passNameIn.value || ""),
          {
            word_count: Number(wordCountSel.value || DEFAULT_PASSPHRASE_WORDS),
            separator: String(sepSel.value || "-"),
            capitalize: Boolean(capInput.checked),
            include_number: Boolean(numInput.checked),
          },
          ev
        );
      });
      const passphraseBar = el(doc, "div", "vault-portability-passphrase-bar");
      passphraseBar.append(passNameIn, wordCountSel, sepSel, capLabel, numLabel, genPassBtn);

      const idleSel = /** @type {HTMLSelectElement} */ (el(doc, "select", "ui-input"));
      idleSel.setAttribute("id", "vault-auto-lock-timeout");
      idleSel.setAttribute("aria-label", "자동 잠금 시간");
      idleSel.setAttribute("title", "자동 잠금 시간");
      for (const preset of AUTO_LOCK_IDLE_PRESETS) {
        const opt = /** @type {HTMLOptionElement} */ (el(doc, "option", "", preset.label));
        opt.setAttribute("value", String(preset.secs));
        opt.value = String(preset.secs);
        idleSel.append(opt);
      }
      idleSel.value = String(DEFAULT_AUTO_LOCK_IDLE_SECS);
      idleSelectEl = idleSel;
      syncIdleTimeoutValue(pendingIdleTimeoutSecs);
      const saveIdleBtn = el(doc, "button", "ui-button ui-button--outline", "자동 잠금 시간 적용");
      saveIdleBtn.setAttribute("id", "vault-save-auto-lock");
      saveIdleBtn.setAttribute("type", "button");
      saveIdleBtn.addEventListener("click", (ev) => {
        void setAutoLockTimeout(Number(idleSel.value || DEFAULT_AUTO_LOCK_IDLE_SECS), ev);
      });

      const inspectBtn = el(doc, "button", "ui-button ui-button--outline", "백업 파일 정보 확인");
      inspectBtn.setAttribute("id", "vault-inspect-backup");
      inspectBtn.setAttribute("type", "button");
      inspectBtn.addEventListener("click", (ev) => {
        void inspectBackupHeader(ev);
      });
      const securityBar = el(doc, "div", "vault-portability-security-bar");

      if (hasSplitSlots) {
        if (options.healthToolsContainer) {
          replaceChildrenCompat(
            options.healthToolsContainer,
            el(doc, "h4", "vault-tool-block-title", "비밀번호 안전 점검"),
            auditBar
          );
        }
        if (options.originsToolsContainer) {
          replaceChildrenCompat(
            options.originsToolsContainer,
            el(doc, "h4", "vault-tool-block-title", "자동완성 웹사이트 연결"),
            el(doc, "p", "vault-tool-block-desc", "저장된 항목과 웹사이트 주소를 연결해 두면 해당 사이트에서 바로 입력할 수 있습니다."),
            bindBar
          );
        }
        if (options.importToolsContainer) {
          replaceChildrenCompat(
            options.importToolsContainer,
            el(doc, "h4", "vault-tool-block-title", "다른 비밀번호 관리자에서 가져오기"),
            importBar
          );
        }
        if (options.passphraseToolsContainer) {
          replaceChildrenCompat(
            options.passphraseToolsContainer,
            el(doc, "h4", "vault-tool-block-title", "단어 조합 암호구 만들기"),
            el(doc, "p", "vault-tool-block-desc", "기억하기 쉬운 단어 조합으로 안전한 비밀번호를 만들어 저장합니다."),
            passphraseBar
          );
        }
        if (options.securityToolsContainer) {
          securityBar.append(idleSel, saveIdleBtn);
          replaceChildrenCompat(options.securityToolsContainer, securityBar);
        }
        if (options.backupInspectToolsContainer) {
          replaceChildrenCompat(options.backupInspectToolsContainer, inspectBtn);
        }
        if (container) {
          replaceChildrenCompat(container);
        }
        return;
      }

      securityBar.append(idleSel, saveIdleBtn, inspectBtn);
      replaceChildrenCompat(container, auditBar, bindBar, importBar, passphraseBar, securityBar);
    }

    function renderHelloSection() {
      if (!options.helloContainer) return;
      renderWindowsHelloPanel(doc, options.helloContainer, helloState, {
        onToggle: (enabled, ev) => {
          void configureWindowsHello(enabled, ev);
        },
        onUnlock: (ev) => {
          void unlockWindowsHello(ev);
        },
      });
    }

    function renderPasskeySection() {
      if (!options.passkeysContainer) return;
      renderPasskeyPanel(doc, options.passkeysContainer, passkeys, {
        onRegister: (input, ev) => {
          void registerPasskeyMeta(input, ev);
        },
        onDelete: (id, ev) => {
          void deletePasskeyMeta(id, ev);
        },
        webAuthnState,
        relayOutcome: webAuthnRelayOutcome,
        onFillActiveTabContext: (ev) => inspectTabPasskeyContext(ev),
        onWebAuthnMake: (input, ev) => {
          void webauthnMakeCredential(input, ev);
        },
        onWebAuthnAssert: (input, ev) => {
          void webauthnGetAssertion(input, ev);
        },
        onRelayWebAuthnCreate: (input, ev) => {
          void relayTabWebAuthnCreate(input, ev);
        },
        onRelayWebAuthnGet: (input, ev) => {
          void relayTabWebAuthnGet(input, ev);
        },
      });
    }

    function renderSyncSection() {
      if (!options.syncContainer) return;
      renderSyncPanel(doc, options.syncContainer, syncState, {
        onExport: (params, ev) => {
          void exportSyncEnvelope(params, ev);
        },
        onImport: (params, ev) => {
          void importSyncEnvelope(params, ev);
        },
        serverSyncState,
        dekTransferState,
        workspaceSyncSummary,
        onServerSyncNow: (objectId, ev) => {
          void syncVaultNow(objectId, ev);
        },
        onServerSyncPull: (objectId, ev) => {
          void syncVaultPull(objectId, ev);
        },
        onExportDekTransfer: (ev) => {
          void exportDekTransfer(ev);
        },
        onImportDekTransfer: (params, ev) => {
          void importDekTransfer(params, ev);
        },
        onSyncWorkspaceNow: (objectId, ev) => {
          void syncWorkspaceNow(objectId, ev);
        },
        onSyncWorkspacePull: (objectId, ev) => {
          void syncWorkspacePull(objectId, ev);
        },
      });
    }

    function renderIdentitySection() {
      if (!options.identityContainer) return;
      renderIdentityPanel(doc, options.identityContainer, identities, {
        onUpsert: (profile, ev) => upsertIdentity(profile, ev),
        onDelete: (id, ev) => {
          void deleteIdentity(id, ev);
        },
        onAutofill: (params, ev) => {
          void fillFocusedField(params, ev);
        },
      });
    }

    /**
     * Synchronizes lock snapshot fields (`idleTimeoutSecs`, `state`, `hasWindowsHello`, `windowsHelloAvailable`).
     * @param {{
     *   state?: string,
     *   hasWindowsHello?: boolean,
     *   has_windows_hello?: boolean,
     *   windowsHelloAvailable?: boolean,
     *   windows_hello_available?: boolean,
     *   idleTimeoutSecs?: number | null,
     * } | null | undefined} snapshot
     */
    function syncLockState(snapshot) {
      syncIdleTimeoutValue(snapshot?.idleTimeoutSecs);
      if (!snapshot || typeof snapshot !== "object") return;
      if (typeof snapshot.state === "string") {
        helloState.state = snapshot.state;
      }
      if (typeof snapshot.hasWindowsHello === "boolean") {
        helloState.hasWindowsHello = snapshot.hasWindowsHello;
      } else if (typeof snapshot.has_windows_hello === "boolean") {
        helloState.hasWindowsHello = snapshot.has_windows_hello;
      }
      if (typeof snapshot.windowsHelloAvailable === "boolean") {
        helloState.windowsHelloAvailable = snapshot.windowsHelloAvailable;
      } else if (typeof snapshot.windows_hello_available === "boolean") {
        helloState.windowsHelloAvailable = snapshot.windows_hello_available;
      }
      renderHelloSection();
    }

    /**
     * Enables or disables Windows Hello Vault unlock while unlocked (trusted activation gated).
     * @param {boolean} enabled
     * @param {any} event
     */
    async function configureWindowsHello(enabled, event) {
      if (busy || !isTrustedActivation(event, win)) return null;
      const flag = Boolean(enabled);
      busy = true;
      try {
        const reply = unwrapHostReply(
          await transport({
            action: "configure_windows_hello",
            enabled: flag,
          })
        );
        const nextLock = reply.lock && typeof reply.lock === "object" ? reply.lock : null;
        if (nextLock) {
          syncLockState(nextLock);
          options.onLockSnapshot?.(nextLock);
        } else {
          helloState.hasWindowsHello = flag;
          renderHelloSection();
        }
        announce(
          helloState.hasWindowsHello
            ? "Windows Hello 잠금 해제를 활성화했습니다."
            : "Windows Hello 잠금 해제를 해제했습니다."
        );
        return {
          hasWindowsHello: helloState.hasWindowsHello,
          windowsHelloAvailable: helloState.windowsHelloAvailable,
          lock: nextLock,
        };
      } catch (err) {
        const msg = err instanceof Error ? err.message : "Windows Hello 설정 변경에 실패했습니다.";
        announce(msg, true);
        return null;
      } finally {
        busy = false;
      }
    }

    /**
     * Triggers native Windows Hello unlock on a locked Vault (trusted activation gated).
     * @param {any} event
     */
    async function unlockWindowsHello(event) {
      if (busy || !isTrustedActivation(event, win)) return null;
      busy = true;
      try {
        const reply = unwrapHostReply(await transport({ action: "unlock_windows_hello" }));
        const nextLock = reply.lock && typeof reply.lock === "object" ? reply.lock : null;
        if (nextLock) {
          syncLockState(nextLock);
          options.onLockSnapshot?.(nextLock);
        }
        const cancelled = reply.cancelled === true;
        announce(cancelled ? "Windows Hello 잠금 해제를 취소했습니다." : "Windows Hello로 Vault 잠금을 해제했습니다.");
        return { lock: nextLock, cancelled };
      } catch (err) {
        const msg = err instanceof Error ? err.message : "Windows Hello 잠금 해제에 실패했습니다.";
        announce(msg, true);
        return null;
      } finally {
        busy = false;
      }
    }

    /**
     * Direct live TOTP autofill into the focused field (Zero-Plaintext-JS; no TOTP digits ever enter JS).
     * @param {string} entryName
     * @param {string} savedOrigin
     * @param {any} event
     * @param {number} [tabId]
     */
    async function fillFocusedTotp(entryName, savedOrigin, event, tabId) {
      return fillFocusedField(
        {
          entryName,
          savedOrigin,
          fieldType: "totp_code",
          ...(tabId !== undefined ? { tabId } : {}),
        },
        event
      );
    }

    /**
     * Direct live TOTP autofill looking up the entry's cached bound origin.
     * @param {string} entryName
     * @param {any} event
     */
    async function fillFocusedTotpByName(entryName, event) {
      if (busy || !isTrustedActivation(event, win)) return null;
      const validName = validateEntryName(entryName);
      if (!validName) {
        announce("자동완성할 TOTP 항목 이름이 올바르지 않습니다.", true);
        return null;
      }
      const bound = cachedBindings[validName];
      const savedOrigin = bound && typeof bound.origin === "string" ? bound.origin : "";
      if (!savedOrigin) {
        announce("먼저 오리진 연결에서 이 TOTP 항목의 사이트 오리진을 연결해 주세요.", true);
        return null;
      }
      return fillFocusedTotp(validName, savedOrigin, event);
    }

    /**
     * Loads Passkey metadata entries from the host (zero private keys).
     */
    async function refreshPasskeys() {
      try {
        const reply = unwrapHostReply(await transport({ action: "list_passkeys" }));
        const rawList = Array.isArray(reply.entries)
          ? reply.entries
          : Array.isArray(reply.passkeys)
            ? reply.passkeys
            : [];
        passkeys = rawList.map((item) => validatePasskeyMetadata(item));
        renderPasskeySection();
        return passkeys.slice();
      } catch {
        return null;
      }
    }

    /**
     * Registers non-secret Passkey metadata with strict HTTPS + RP ID pre-validation (zero private keys).
     * @param {{ rp_id?: string, rpId?: string, origin?: string, credential_id_b64url?: string, credentialIdB64Url?: string, user_display_name?: string, userDisplayName?: string }} input
     * @param {any} event
     */
    async function registerPasskeyMeta(input, event) {
      if (busy || !isTrustedActivation(event, win)) return null;
      const checkedRp = validateRpId(input?.rp_id ?? input?.rpId);
      if (!checkedRp.ok) {
        announce("error" in checkedRp ? checkedRp.error : "RP ID 형식이 올바르지 않습니다.", true);
        return null;
      }
      const checkedOrigin = validatePasskeyOrigin(input?.origin, checkedRp.rpId);
      if (!checkedOrigin.ok) {
        announce("error" in checkedOrigin ? checkedOrigin.error : "Passkey 오리진 형식이 올바르지 않습니다.", true);
        return null;
      }
      const checkedCred = validateCredentialIdB64Url(
        input?.credential_id_b64url ?? input?.credentialIdB64Url
      );
      if (!checkedCred.ok) {
        announce("error" in checkedCred ? checkedCred.error : "Credential ID 형식이 올바르지 않습니다.", true);
        return null;
      }
      const checkedUser = validatePasskeyDisplayName(
        input?.user_display_name ?? input?.userDisplayName
      );
      if (!checkedUser.ok) {
        announce("error" in checkedUser ? checkedUser.error : "사용자 표시 이름 형식이 올바르지 않습니다.", true);
        return null;
      }

      busy = true;
      try {
        // Strictly whitelist metadata fields only (NEVER accept or transmit private keys).
        const reply = unwrapHostReply(
          await transport({
            action: "register_passkey_meta",
            rp_id: checkedRp.rpId,
            origin: checkedOrigin.origin,
            credential_id_b64url: checkedCred.credentialId,
            user_display_name: checkedUser.displayName,
          })
        );
        const nextPasskeys = Array.isArray(reply.passkeys)
          ? reply.passkeys
          : Array.isArray(reply.entries)
            ? reply.entries
            : null;
        if (nextPasskeys) {
          passkeys = nextPasskeys.map((item) => validatePasskeyMetadata(item));
        } else {
          const singlePasskey =
            (reply.passkey && typeof reply.passkey === "object" && reply.passkey) ||
            (reply.entry && typeof reply.entry === "object" && reply.entry) ||
            null;
          if (singlePasskey) {
            const added = validatePasskeyMetadata(singlePasskey);
            passkeys = [...passkeys.filter((p) => p.id !== added.id), added];
          }
        }
        renderPasskeySection();
        announce(`Passkey 메타데이터(${checkedRp.rpId})를 등록했습니다.`);
        return passkeys.slice();
      } catch (err) {
        const msg = err instanceof Error ? err.message : "Passkey 메타데이터 등록에 실패했습니다.";
        announce(msg, true);
        return null;
      } finally {
        busy = false;
      }
    }

    /**
     * Deletes a Passkey metadata record by ID (trusted activation gated).
     * @param {string} id
     * @param {any} event
     */
    async function deletePasskeyMeta(id, event) {
      if (busy || !isTrustedActivation(event, win)) return null;
      if (typeof id !== "string" || CONTROL_OR_BIDI_RE.test(id) || !id.trim()) {
        announce("삭제할 Passkey ID가 올바르지 않습니다.", true);
        return null;
      }
      const cleanId = id.trim();
      busy = true;
      try {
        const reply = unwrapHostReply(await transport({ action: "delete_passkey_meta", id: cleanId }));
        const nextPasskeys = Array.isArray(reply.passkeys)
          ? reply.passkeys
          : Array.isArray(reply.entries)
            ? reply.entries
            : null;
        if (nextPasskeys) {
          passkeys = nextPasskeys.map((item) => validatePasskeyMetadata(item));
        } else {
          passkeys = passkeys.filter((p) => p.id !== cleanId);
        }
        renderPasskeySection();
        announce("Passkey 메타데이터를 삭제했습니다.");
        return passkeys.slice();
      } catch (err) {
        const msg = err instanceof Error ? err.message : "Passkey 메타데이터 삭제에 실패했습니다.";
        announce(msg, true);
        return null;
      } finally {
        busy = false;
      }
    }

    /**
     * Exports an opaque E2EE VaultSyncEnvelope JSON (zero plaintext entries ever enter JS).
     * @param {{ accountId?: string, account_id?: string, objectId?: string, object_id?: string, version?: number } | null | undefined} params
     * @param {any} event
     */
    async function exportSyncEnvelope(params, event) {
      if (busy || !isTrustedActivation(event, win)) return null;
      const checkedAcc = validateSyncId(params?.accountId ?? params?.account_id ?? syncState.accountId, "계정 ID");
      if (!checkedAcc.ok) {
        announce("error" in checkedAcc ? checkedAcc.error : "계정 ID 형식이 올바르지 않습니다.", true);
        return null;
      }
      const checkedObj = validateSyncId(params?.objectId ?? params?.object_id ?? syncState.objectId, "대상 ID");
      if (!checkedObj.ok) {
        announce("error" in checkedObj ? checkedObj.error : "대상 ID 형식이 올바르지 않습니다.", true);
        return null;
      }
      /** @type {Record<string, unknown>} */
      const payload = {
        action: "export_sync_envelope",
        account_id: checkedAcc.id,
        object_id: checkedObj.id,
      };
      if (params?.version !== undefined) {
        if (!Number.isSafeInteger(params.version) || params.version < 1) {
          announce("동기화 버전은 1 이상의 정수여야 합니다.", true);
          return null;
        }
        payload.version = params.version;
      }

      busy = true;
      try {
        const reply = unwrapHostReply(await transport(payload));
        const envelope = validateSyncEnvelope(reply.envelope ?? reply);
        const json = JSON.stringify(envelope, null, 2);
        syncState.accountId = envelope.account_id;
        syncState.objectId = envelope.object_id;
        syncState.lastVersion = envelope.version;
        syncState.lastEnvelopeJson = json;
        renderSyncSection();
        if (typeof win?.navigator?.clipboard?.writeText === "function") {
          try {
            await win.navigator.clipboard.writeText(json);
          } catch {
            // Clipboard permission failure must not fail opaque export rendering.
          }
        }
        announce(`암호화 동기화 봉투(v${envelope.version})를 내보냈습니다.`);
        return { envelope, json };
      } catch (err) {
        const msg = err instanceof Error ? err.message : "동기화 봉투 내보내기에 실패했습니다.";
        announce(msg, true);
        return null;
      } finally {
        busy = false;
      }
    }

    /**
     * Submits an opaque E2EE VaultSyncEnvelope to the host for decryption & conflict-preserving merge.
     * @param {{ accountId?: string, account_id?: string, objectId?: string, object_id?: string, minVersion?: number, min_version?: number, envelope?: any, envelopeJson?: string }} params
     * @param {any} event
     */
    async function importSyncEnvelope(params, event) {
      if (busy || !isTrustedActivation(event, win)) return null;
      const checkedAcc = validateSyncId(params?.accountId ?? params?.account_id ?? syncState.accountId, "계정 ID");
      if (!checkedAcc.ok) {
        announce("error" in checkedAcc ? checkedAcc.error : "계정 ID 형식이 올바르지 않습니다.", true);
        return null;
      }
      const checkedObj = validateSyncId(params?.objectId ?? params?.object_id ?? syncState.objectId, "대상 ID");
      if (!checkedObj.ok) {
        announce("error" in checkedObj ? checkedObj.error : "대상 ID 형식이 올바르지 않습니다.", true);
        return null;
      }
      const rawMin = params?.minVersion ?? params?.min_version ?? 0;
      if (!Number.isSafeInteger(rawMin) || rawMin < 0) {
        announce("최소 동기화 버전 값이 올바르지 않습니다.", true);
        return null;
      }

      let rawEnv = params?.envelope;
      if (rawEnv === undefined && typeof params?.envelopeJson === "string") {
        if (params.envelopeJson.length > MAX_SYNC_ENVELOPE_JSON_CHARS) {
          announce("동기화 봉투 JSON 크기가 허용 한도를 초과했습니다.", true);
          return null;
        }
        try {
          rawEnv = JSON.parse(params.envelopeJson);
        } catch {
          announce("동기화 봉투 JSON 형식이 올바르지 않습니다.", true);
          return null;
        }
      }
      let envelope;
      try {
        envelope = validateSyncEnvelope(rawEnv);
      } catch (err) {
        const msg = err instanceof Error ? err.message : "동기화 봉투 형식이 올바르지 않습니다.";
        announce(msg, true);
        return null;
      }

      busy = true;
      try {
        const reply = unwrapHostReply(
          await transport({
            action: "import_sync_envelope",
            account_id: checkedAcc.id,
            object_id: checkedObj.id,
            min_version: rawMin,
            envelope,
          })
        );
        const outcome = validateSyncImportOutcome(reply.outcome ?? reply);
        syncState.accountId = checkedAcc.id;
        syncState.objectId = checkedObj.id;
        syncState.lastVersion = outcome.version ?? envelope.version;
        syncState.lastConflictCount = outcome.conflictsPreserved;
        syncState.lastImportSummary =
          `동기화 병합 완료: 추가 ${outcome.added}건 · 갱신 ${outcome.updated}건 · ` +
          `충돌 보존 ${outcome.conflictsPreserved}건 · 삭제 반영 ${outcome.tombstonesApplied}건`;
        renderSyncSection();
        void refreshOrigins();
        void refreshPasskeys();
        if (typeof options.onVaultChanged === "function") {
          options.onVaultChanged();
        }
        announce(syncState.lastImportSummary);
        return outcome;
      } catch (err) {
        const msg = err instanceof Error ? err.message : "동기화 봉투 가져오기에 실패했습니다.";
        announce(msg, true);
        return null;
      } finally {
        busy = false;
      }
    }

    /**
     * Queries native Windows Hello WebAuthn availability (`webauthn_status`).
     */
    async function refreshWebAuthnStatus() {
      try {
        const reply = unwrapHostReply(await transport({ action: "webauthn_status" }));
        webAuthnState.loaded = true;
        webAuthnState.available = reply.available === true;
        webAuthnState.apiVersion =
          typeof reply.apiVersion === "number" && Number.isSafeInteger(reply.apiVersion) && reply.apiVersion >= 0
            ? reply.apiVersion
            : 0;
        renderPasskeySection();
        return { ...webAuthnState };
      } catch {
        return null;
      }
    }

    /**
     * Invokes native Windows Hello `webauthn.dll` credential creation (`webauthn_make_credential`).
     * Private keys stay strictly in Windows WebAuthn / TPM; only metadata & attestation return.
     * @param {{
     *   rp_id?: string,
     *   rpId?: string,
     *   rp_name?: string,
     *   rpName?: string,
     *   origin?: string,
     *   challenge_b64url?: string,
     *   challengeB64Url?: string,
     *   user_id_b64url?: string,
     *   userIdB64Url?: string,
     *   user_name?: string,
     *   userName?: string,
     *   user_display_name?: string,
     *   userDisplayName?: string,
     * }} input
     * @param {any} event
     */
    async function webauthnMakeCredential(input, event) {
      if (busy || !isTrustedActivation(event, win)) return null;
      const checkedRp = validateRpId(input?.rp_id ?? input?.rpId);
      if (!checkedRp.ok) {
        announce("error" in checkedRp ? checkedRp.error : "RP ID 형식이 올바르지 않습니다.", true);
        return null;
      }
      const checkedOrigin = validatePasskeyOrigin(input?.origin, checkedRp.rpId);
      if (!checkedOrigin.ok) {
        announce("error" in checkedOrigin ? checkedOrigin.error : "WebAuthn 오리진 형식이 올바르지 않습니다.", true);
        return null;
      }
      const checkedChallenge = validateBase64UrlToken(
        input?.challenge_b64url ?? input?.challengeB64Url,
        "챌린지"
      );
      if (!checkedChallenge.ok) {
        announce("error" in checkedChallenge ? checkedChallenge.error : "챌린지 형식이 올바르지 않습니다.", true);
        return null;
      }
      const checkedUserId = validateBase64UrlToken(
        input?.user_id_b64url ?? input?.userIdB64Url,
        "사용자 ID"
      );
      if (!checkedUserId.ok) {
        announce("error" in checkedUserId ? checkedUserId.error : "사용자 ID 형식이 올바르지 않습니다.", true);
        return null;
      }
      const rpNameRaw = sanitizeDisplayText(input?.rp_name ?? input?.rpName ?? checkedRp.rpId, 80).trim();
      const userNameRaw = sanitizeDisplayText(input?.user_name ?? input?.userName, 120).trim();
      if (!rpNameRaw || !userNameRaw) {
        announce("RP 표시 이름과 계정 이름을 입력해 주세요.", true);
        return null;
      }
      const checkedDisplay = validatePasskeyDisplayName(
        input?.user_display_name ?? input?.userDisplayName ?? userNameRaw
      );
      if (!checkedDisplay.ok) {
        announce("error" in checkedDisplay ? checkedDisplay.error : "표시 이름 형식이 올바르지 않습니다.", true);
        return null;
      }

      busy = true;
      try {
        const reply = unwrapHostReply(
          await transport({
            action: "webauthn_make_credential",
            rp_id: checkedRp.rpId,
            rp_name: rpNameRaw,
            origin: checkedOrigin.origin,
            challenge_b64url: checkedChallenge.token,
            user_id_b64url: checkedUserId.token,
            user_name: userNameRaw,
            user_display_name: checkedDisplay.displayName,
          })
        );
        const nextPasskeys = Array.isArray(reply.passkeys)
          ? reply.passkeys
          : Array.isArray(reply.entries)
            ? reply.entries
            : null;
        if (nextPasskeys) {
          passkeys = nextPasskeys.map((item) => validatePasskeyMetadata(item));
        } else if (reply.passkey && typeof reply.passkey === "object") {
          const added = validatePasskeyMetadata(reply.passkey);
          passkeys = [...passkeys.filter((p) => p.id !== added.id), added];
        }
        renderPasskeySection();
        announce(`Windows Hello 패스키(${checkedRp.rpId})를 생성하고 등록했습니다.`);
        return { result: reply.result ?? null, passkeys: passkeys.slice() };
      } catch (err) {
        const msg = err instanceof Error ? err.message : "Windows Hello 패스키 생성에 실패했습니다.";
        announce(msg, true);
        return null;
      } finally {
        busy = false;
      }
    }

    /**
     * Invokes native Windows Hello `webauthn.dll` assertion (`webauthn_get_assertion`).
     * @param {{
     *   rp_id?: string,
     *   rpId?: string,
     *   origin?: string,
     *   challenge_b64url?: string,
     *   challengeB64Url?: string,
     *   allow_credential_ids_b64url?: string[],
     * }} input
     * @param {any} event
     */
    async function webauthnGetAssertion(input, event) {
      if (busy || !isTrustedActivation(event, win)) return null;
      const checkedRp = validateRpId(input?.rp_id ?? input?.rpId);
      if (!checkedRp.ok) {
        announce("error" in checkedRp ? checkedRp.error : "RP ID 형식이 올바르지 않습니다.", true);
        return null;
      }
      const checkedOrigin = validatePasskeyOrigin(input?.origin, checkedRp.rpId);
      if (!checkedOrigin.ok) {
        announce("error" in checkedOrigin ? checkedOrigin.error : "WebAuthn 오리진 형식이 올바르지 않습니다.", true);
        return null;
      }
      const checkedChallenge = validateBase64UrlToken(
        input?.challenge_b64url ?? input?.challengeB64Url,
        "챌린지"
      );
      if (!checkedChallenge.ok) {
        announce("error" in checkedChallenge ? checkedChallenge.error : "챌린지 형식이 올바르지 않습니다.", true);
        return null;
      }
      /** @type {Record<string, unknown>} */
      const payload = {
        action: "webauthn_get_assertion",
        rp_id: checkedRp.rpId,
        origin: checkedOrigin.origin,
        challenge_b64url: checkedChallenge.token,
      };
      if (Array.isArray(input?.allow_credential_ids_b64url)) {
        const allowList = [];
        for (const rawId of input.allow_credential_ids_b64url) {
          const checkedId = validateBase64UrlToken(rawId, "허용 자격 증명 ID");
          if (!checkedId.ok) {
            announce("error" in checkedId ? checkedId.error : "허용 자격 증명 ID 형식이 올바르지 않습니다.", true);
            return null;
          }
          allowList.push(checkedId.token);
        }
        if (allowList.length > 0) {
          payload.allow_credential_ids_b64url = allowList;
        }
      }

      busy = true;
      try {
        const reply = unwrapHostReply(await transport(payload));
        announce(`Windows Hello 패스키(${checkedRp.rpId}) 인증이 완료되었습니다.`);
        return { result: reply.result ?? null };
      } catch (err) {
        const msg = err instanceof Error ? err.message : "Windows Hello 패스키 인증에 실패했습니다.";
        announce(msg, true);
        return null;
      } finally {
        busy = false;
      }
    }

    /**
     * Executes active-tab WebAuthn registration through host frame origin verification (`relay_tab_webauthn_create`).
     * Never sends a client-supplied `origin` field; host derives `origin` from the active tab.
     * @param {{
     *   rp_id?: string,
     *   rpId?: string,
     *   rp_name?: string,
     *   rpName?: string,
     *   challenge_b64url?: string,
     *   challengeB64Url?: string,
     *   user_id_b64url?: string,
     *   userIdB64Url?: string,
     *   user_name?: string,
     *   userName?: string,
     *   user_display_name?: string,
     *   userDisplayName?: string,
     *   exclude_credential_ids_b64url?: string[],
     *   require_resident_key?: boolean,
     *   authenticator_attachment?: string,
     *   timeout_ms?: number,
     *   tab_id?: number,
     *   tabId?: number,
     * }} input
     * @param {any} event
     */
    async function relayTabWebAuthnCreate(input, event) {
      if (busy || !isTrustedActivation(event, win)) return null;
      const rawRp = input?.rp_id ?? input?.rpId;
      let optionalRpId = null;
      if (typeof rawRp === "string" && rawRp.trim() !== "") {
        const checkedRp = validateRpId(rawRp);
        if (!checkedRp.ok) {
          announce("error" in checkedRp ? checkedRp.error : "RP ID 형식이 올바르지 않습니다.", true);
          return null;
        }
        optionalRpId = checkedRp.rpId;
      }
      const checkedChallenge = validateBase64UrlToken(
        input?.challenge_b64url ?? input?.challengeB64Url,
        "챌린지"
      );
      if (!checkedChallenge.ok) {
        announce("error" in checkedChallenge ? checkedChallenge.error : "챌린지 형식이 올바르지 않습니다.", true);
        return null;
      }
      const checkedUserId = validateBase64UrlToken(
        input?.user_id_b64url ?? input?.userIdB64Url,
        "사용자 ID"
      );
      if (!checkedUserId.ok) {
        announce("error" in checkedUserId ? checkedUserId.error : "사용자 ID 형식이 올바르지 않습니다.", true);
        return null;
      }
      const userNameRaw = sanitizeDisplayText(input?.user_name ?? input?.userName, 120).trim();
      if (!userNameRaw) {
        announce("계정 이름을 입력해 주세요.", true);
        return null;
      }
      const checkedDisplay = validatePasskeyDisplayName(
        input?.user_display_name ?? input?.userDisplayName ?? userNameRaw
      );
      if (!checkedDisplay.ok) {
        announce("error" in checkedDisplay ? checkedDisplay.error : "표시 이름 형식이 올바르지 않습니다.", true);
        return null;
      }

      /** @type {Record<string, unknown>} */
      const payload = {
        action: "relay_tab_webauthn_create",
        challenge_b64url: checkedChallenge.token,
        user_id_b64url: checkedUserId.token,
        user_name: userNameRaw,
        user_display_name: checkedDisplay.displayName,
      };
      if (optionalRpId) {
        payload.rp_id = optionalRpId;
      }
      const rpNameRaw = sanitizeDisplayText(input?.rp_name ?? input?.rpName ?? "", 120).trim();
      if (rpNameRaw) {
        payload.rp_name = rpNameRaw;
      }
      if (Array.isArray(input?.exclude_credential_ids_b64url)) {
        const excludeList = [];
        for (const rawId of input.exclude_credential_ids_b64url) {
          const checkedId = validateBase64UrlToken(rawId, "제외 자격 증명 ID");
          if (!checkedId.ok) {
            announce("error" in checkedId ? checkedId.error : "제외 자격 증명 ID 형식이 올바르지 않습니다.", true);
            return null;
          }
          excludeList.push(checkedId.token);
        }
        if (excludeList.length > 0) {
          payload.exclude_credential_ids_b64url = excludeList;
        }
      }
      if (typeof input?.require_resident_key === "boolean") {
        payload.require_resident_key = input.require_resident_key;
      }
      if (
        typeof input?.authenticator_attachment === "string" &&
        ["any", "platform", "cross_platform"].includes(input.authenticator_attachment)
      ) {
        payload.authenticator_attachment = input.authenticator_attachment;
      }
      const rawTabId = input?.tab_id ?? input?.tabId;
      if (typeof rawTabId === "number" && Number.isSafeInteger(rawTabId) && rawTabId > 0) {
        payload.tab_id = rawTabId;
      }

      busy = true;
      try {
        const reply = unwrapHostReply(await transport(payload));
        const nextPasskeys = Array.isArray(reply.passkeys)
          ? reply.passkeys
          : Array.isArray(reply.entries)
            ? reply.entries
            : null;
        if (nextPasskeys) {
          passkeys = nextPasskeys.map((item) => validatePasskeyMetadata(item));
        } else if (reply.passkey && typeof reply.passkey === "object") {
          const added = validatePasskeyMetadata(reply.passkey);
          passkeys = [...passkeys.filter((p) => p.id !== added.id), added];
        }
        webAuthnRelayOutcome = {
          operation: "create",
          verified_origin: sanitizeDisplayText(reply.verified_origin || "", MAX_ORIGIN_BYTES),
          verified_rp_id: sanitizeDisplayText(reply.verified_rp_id || "", 253),
          credential_id_b64url: sanitizeDisplayText(reply.credential_id_b64url || "", MAX_CREDENTIAL_ID_CHARS),
          client_data_json_b64url: sanitizeDisplayText(reply.client_data_json_b64url || "", 1024),
        };
        renderPasskeySection();
        announce(`활성 탭 패스키(${webAuthnRelayOutcome.verified_rp_id}) 브리지 등록이 완료되었습니다.`);
        return { ...webAuthnRelayOutcome, passkeys: passkeys.slice() };
      } catch (err) {
        const msg = err instanceof Error ? err.message : "활성 탭 패스키 브리지 등록에 실패했습니다.";
        announce(msg, true);
        return null;
      } finally {
        busy = false;
      }
    }

    /**
     * Executes active-tab WebAuthn assertion through host frame origin verification (`relay_tab_webauthn_get`).
     * Never sends a client-supplied `origin` field; host derives `origin` from the active tab.
     * @param {{
     *   rp_id?: string,
     *   rpId?: string,
     *   challenge_b64url?: string,
     *   challengeB64Url?: string,
     *   allow_credential_ids_b64url?: string[],
     *   authenticator_attachment?: string,
     *   timeout_ms?: number,
     *   tab_id?: number,
     *   tabId?: number,
     * }} input
     * @param {any} event
     */
    async function relayTabWebAuthnGet(input, event) {
      if (busy || !isTrustedActivation(event, win)) return null;
      const rawRp = input?.rp_id ?? input?.rpId;
      let optionalRpId = null;
      if (typeof rawRp === "string" && rawRp.trim() !== "") {
        const checkedRp = validateRpId(rawRp);
        if (!checkedRp.ok) {
          announce("error" in checkedRp ? checkedRp.error : "RP ID 형식이 올바르지 않습니다.", true);
          return null;
        }
        optionalRpId = checkedRp.rpId;
      }
      const checkedChallenge = validateBase64UrlToken(
        input?.challenge_b64url ?? input?.challengeB64Url,
        "챌린지"
      );
      if (!checkedChallenge.ok) {
        announce("error" in checkedChallenge ? checkedChallenge.error : "챌린지 형식이 올바르지 않습니다.", true);
        return null;
      }
      /** @type {Record<string, unknown>} */
      const payload = {
        action: "relay_tab_webauthn_get",
        challenge_b64url: checkedChallenge.token,
      };
      if (optionalRpId) {
        payload.rp_id = optionalRpId;
      }
      if (Array.isArray(input?.allow_credential_ids_b64url)) {
        const allowList = [];
        for (const rawId of input.allow_credential_ids_b64url) {
          const checkedId = validateBase64UrlToken(rawId, "허용 자격 증명 ID");
          if (!checkedId.ok) {
            announce("error" in checkedId ? checkedId.error : "허용 자격 증명 ID 형식이 올바르지 않습니다.", true);
            return null;
          }
          allowList.push(checkedId.token);
        }
        if (allowList.length > 0) {
          payload.allow_credential_ids_b64url = allowList;
        }
      }
      if (
        typeof input?.authenticator_attachment === "string" &&
        ["any", "platform", "cross_platform"].includes(input.authenticator_attachment)
      ) {
        payload.authenticator_attachment = input.authenticator_attachment;
      }
      const rawTabId = input?.tab_id ?? input?.tabId;
      if (typeof rawTabId === "number" && Number.isSafeInteger(rawTabId) && rawTabId > 0) {
        payload.tab_id = rawTabId;
      }

      busy = true;
      try {
        const reply = unwrapHostReply(await transport(payload));
        webAuthnRelayOutcome = {
          operation: "get",
          verified_origin: sanitizeDisplayText(reply.verified_origin || "", MAX_ORIGIN_BYTES),
          verified_rp_id: sanitizeDisplayText(reply.verified_rp_id || "", 253),
          credential_id_b64url: sanitizeDisplayText(reply.credential_id_b64url || "", MAX_CREDENTIAL_ID_CHARS),
          client_data_json_b64url: sanitizeDisplayText(reply.client_data_json_b64url || "", 1024),
        };
        renderPasskeySection();
        announce(`활성 탭 패스키(${webAuthnRelayOutcome.verified_rp_id}) 브리지 인증이 완료되었습니다.`);
        return { ...webAuthnRelayOutcome };
      } catch (err) {
        const msg = err instanceof Error ? err.message : "활성 탭 패스키 브리지 인증에 실패했습니다.";
        announce(msg, true);
        return null;
      } finally {
        busy = false;
      }
    }

    async function refreshAfterSync() {
      await refreshOrigins();
      await refreshPasskeys();
      await refreshIdentities();
      await refreshCardSecretStatus();
    }

    /**
     * Queries host E2EE Vault Server Sync enrollment and last synced version (`sync_vault_status`).
     * @param {string} [objectId]
     */
    async function refreshServerSyncStatus(objectId) {
      try {
        const checkedObj = validateSyncId(objectId ?? syncState.objectId ?? DEFAULT_SYNC_OBJECT_ID, "대상 ID");
        if (!checkedObj.ok) return null;
        /** @type {Record<string, unknown>} */
        const payload = { action: "sync_vault_status", object_id: checkedObj.id };
        const reply = unwrapHostReply(await transport(payload));
        serverSyncState.loaded = true;
        serverSyncState.enrolled = reply.enrolled === true;
        serverSyncState.masterLockEnabled = reply.masterLockEnabled === true;
        serverSyncState.objectId = sanitizeDisplayText(reply.objectId || syncState.objectId || DEFAULT_SYNC_OBJECT_ID, 64);
        serverSyncState.accountId = sanitizeDisplayText(reply.accountId || syncState.accountId || "default", 64);
        serverSyncState.endpoint = sanitizeDisplayText(reply.endpoint || "", 200);
        serverSyncState.lastVersion =
          typeof reply.lastVersion === "number" && Number.isSafeInteger(reply.lastVersion) && reply.lastVersion >= 0
            ? reply.lastVersion
            : 0;
        serverSyncState.keyGenerationId = sanitizeDisplayText(reply.keyGenerationId || "", 64);
        serverSyncState.workspaceObjectId =
          sanitizeDisplayText(reply.workspaceObjectId || serverSyncState.workspaceObjectId || "workspace-sessions", 64) ||
          "workspace-sessions";
        serverSyncState.workspaceLastVersion =
          typeof reply.workspaceLastVersion === "number" &&
          Number.isSafeInteger(reply.workspaceLastVersion) &&
          reply.workspaceLastVersion >= 0
            ? reply.workspaceLastVersion
            : 0;
        if (serverSyncState.keyGenerationId) {
          dekTransferState.keyGenerationId = serverSyncState.keyGenerationId;
        }
        serverSyncState.requiresSharedDek = reply.requiresSharedDek === true;
        serverSyncState.dekRecoveryGuidance =
          typeof reply.dekRecoveryGuidance === "string"
            ? sanitizeDisplayText(reply.dekRecoveryGuidance, 300)
            : "";
        if (serverSyncState.objectId) {
          syncState.objectId = serverSyncState.objectId;
        }
        if (reply.enrolled === true && serverSyncState.accountId) {
          syncState.accountId = serverSyncState.accountId;
        }
        if (syncState.lastVersion === null && serverSyncState.lastVersion > 0) {
          syncState.lastVersion = serverSyncState.lastVersion;
        }
        renderSyncSection();
        return { ...serverSyncState };
      } catch {
        return null;
      }
    }

    /**
     * Triggers lock-free host CAS push/merge E2EE sync with `naru-server` (`sync_vault_now`).
     * @param {string | any} [objectIdOrEvent]
     * @param {any} [maybeEvent]
     */
    async function syncVaultNow(objectIdOrEvent, maybeEvent) {
      const isEventFirst =
        objectIdOrEvent && typeof objectIdOrEvent === "object" && "isTrusted" in objectIdOrEvent && maybeEvent === undefined;
      const event = isEventFirst ? objectIdOrEvent : maybeEvent;
      const rawObjId = isEventFirst ? syncState.objectId : objectIdOrEvent;
      if (busy || !isTrustedActivation(event, win)) return null;
      const checkedObj = validateSyncId(rawObjId ?? syncState.objectId ?? DEFAULT_SYNC_OBJECT_ID, "대상 ID");
      if (!checkedObj.ok) {
        announce("error" in checkedObj ? checkedObj.error : "대상 ID 형식이 올바르지 않습니다.", true);
        return null;
      }

      busy = true;
      try {
        const reply = unwrapHostReply(await transport({ action: "sync_vault_now", object_id: checkedObj.id }));
        const outcome = validateSyncImportOutcome(reply);
        syncState.objectId = sanitizeDisplayText(reply.objectId || checkedObj.id, 64) || checkedObj.id;
        syncState.lastVersion = outcome.version ?? syncState.lastVersion;
        syncState.lastConflictCount += outcome.conflictsPreserved;
        serverSyncState.loaded = true;
        serverSyncState.enrolled = true;
        serverSyncState.objectId = syncState.objectId;
        if (outcome.version !== null) {
          serverSyncState.lastVersion = outcome.version;
        }
        syncState.lastImportSummary =
          `서버 동기화(v${syncState.lastVersion ?? 0}): 추가 ${outcome.added}개 · 갱신 ${outcome.updated}개 · 충돌 보존 ${outcome.conflictsPreserved}개 · 삭제 반영 ${outcome.tombstonesApplied}개`;
        renderSyncSection();
        announce(syncState.lastImportSummary);
        await refreshAfterSync();
        options.onVaultChanged?.();
        return outcome;
      } catch (err) {
        const msg = err instanceof Error ? err.message : "서버 E2EE Vault 동기화에 실패했습니다.";
        announce(msg, true);
        return null;
      } finally {
        busy = false;
      }
    }

    /**
     * Pulls the latest encrypted E2EE Vault envelope from `naru-server` (`sync_vault_pull`).
     * @param {string | any} [objectIdOrEvent]
     * @param {any} [maybeEvent]
     */
    async function syncVaultPull(objectIdOrEvent, maybeEvent) {
      const isEventFirst =
        objectIdOrEvent && typeof objectIdOrEvent === "object" && "isTrusted" in objectIdOrEvent && maybeEvent === undefined;
      const event = isEventFirst ? objectIdOrEvent : maybeEvent;
      const rawObjId = isEventFirst ? syncState.objectId : objectIdOrEvent;
      if (busy || !isTrustedActivation(event, win)) return null;
      const checkedObj = validateSyncId(rawObjId ?? syncState.objectId ?? DEFAULT_SYNC_OBJECT_ID, "대상 ID");
      if (!checkedObj.ok) {
        announce("error" in checkedObj ? checkedObj.error : "대상 ID 형식이 올바르지 않습니다.", true);
        return null;
      }

      busy = true;
      try {
        const reply = unwrapHostReply(await transport({ action: "sync_vault_pull", object_id: checkedObj.id }));
        if (reply.exists === false) {
          syncState.lastImportSummary = "서버에 아직 저장된 E2EE Vault 봉투가 없습니다.";
          renderSyncSection();
          announce(syncState.lastImportSummary);
          return { exists: false, changed: false, version: typeof reply.version === "number" ? reply.version : 0 };
        }
        const outcome = validateSyncImportOutcome(reply);
        syncState.objectId = sanitizeDisplayText(reply.objectId || checkedObj.id, 64) || checkedObj.id;
        syncState.lastVersion = outcome.version ?? syncState.lastVersion;
        syncState.lastConflictCount += outcome.conflictsPreserved;
        serverSyncState.loaded = true;
        serverSyncState.enrolled = true;
        serverSyncState.objectId = syncState.objectId;
        if (outcome.version !== null) {
          serverSyncState.lastVersion = outcome.version;
        }
        syncState.lastImportSummary =
          `서버에서 가져오기(v${syncState.lastVersion ?? 0}): 추가 ${outcome.added}개 · 갱신 ${outcome.updated}개 · 충돌 보존 ${outcome.conflictsPreserved}개 · 삭제 반영 ${outcome.tombstonesApplied}개`;
        renderSyncSection();
        announce(syncState.lastImportSummary);
        await refreshAfterSync();
        options.onVaultChanged?.();
        return outcome;
      } catch (err) {
        const msg = err instanceof Error ? err.message : "서버 E2EE Vault 가져오기에 실패했습니다.";
        announce(msg, true);
        return null;
      } finally {
        busy = false;
      }
    }

    /**
     * Queries the active browser tab's derived Passkey origin & RP ID (`inspect_tab_passkey_context`).
     * @param {any} event
     */
    async function inspectTabPasskeyContext(event) {
      if (busy || !isTrustedActivation(event, win)) return null;
      busy = true;
      try {
        const reply = unwrapHostReply(await transport({ action: "inspect_tab_passkey_context" }));
        const supported = reply.supported === true;
        const origin = sanitizeDisplayText(reply.origin || "", 260);
        const rpId = sanitizeDisplayText(reply.rpId || "", 253);
        const reason = sanitizeDisplayText(reply.reason || "", 240);
        if (!supported) {
          announce(reason || "현재 활성 탭의 패스키 RP ID/출처를 자동으로 가져올 수 없습니다.", true);
          return { supported: false, origin: "", rpId: "", reason };
        }
        announce(`현재 활성 탭 기준(${rpId})으로 패스키 출처와 RP ID를 채웠습니다.`);
        return { supported: true, origin, rpId, reason: "" };
      } catch (err) {
        const msg = err instanceof Error ? err.message : "현재 활성 탭 패스키 정보 조회에 실패했습니다.";
        announce(msg, true);
        return null;
      } finally {
        busy = false;
      }
    }

    /**
     * Exports a short-lived NARUDEK1 multi-device DEK transfer package with 6-digit SAS (`export_dek_transfer`).
     * @param {any} event
     */
    async function exportDekTransfer(event) {
      if (busy || !isTrustedActivation(event, win)) return null;
      busy = true;
      try {
        const reply = unwrapHostReply(await transport({ action: "export_dek_transfer" }));
        if (reply.cancelled === true) {
          announce("Windows Hello 본인 확인이 취소되어 DEK 이전 패키지를 생성하지 않았습니다.");
          return { cancelled: true };
        }
        const checkedEnv = validateDekTransferEnvelope(reply.envelope);
        if (!checkedEnv.ok) {
          announce("error" in checkedEnv ? checkedEnv.error : "DEK 이전 패키지 형식이 올바르지 않습니다.", true);
          return null;
        }
        const checkedSas = validateSasCode6(reply.sasCode);
        if (!checkedSas.ok) {
          announce("error" in checkedSas ? checkedSas.error : "6자리 SAS 코드 형식이 올바르지 않습니다.", true);
          return null;
        }
        const keyGenId = sanitizeDisplayText(
          reply.keyGenerationId || checkedEnv.envelope.key_generation_id || "",
          64
        );
        dekTransferState.keyGenerationId = keyGenId;
        dekTransferState.sasCode = checkedSas.code;
        dekTransferState.envelopeJson = JSON.stringify(checkedEnv.envelope, null, 2);
        dekTransferState.expiresAtUnix = checkedEnv.envelope.expires_at_unix;
        dekTransferState.summary = `기기 이전 패키지(SAS ${checkedSas.code}) 생성 완료`;
        if (keyGenId) {
          serverSyncState.keyGenerationId = keyGenId;
        }
        renderSyncSection();
        announce("6자리 확인 코드(SAS)와 함께 DEK 이전 패키지를 생성했습니다. 15분 내에 대상 기기로 옮기세요.");
        return {
          cancelled: false,
          keyGenerationId: keyGenId,
          sasCode: checkedSas.code,
          envelope: checkedEnv.envelope,
        };
      } catch (err) {
        const msg = err instanceof Error ? err.message : "DEK 기기 이전 패키지 내보내기에 실패했습니다.";
        announce(msg, true);
        return null;
      } finally {
        busy = false;
      }
    }

    /**
     * Imports a NARUDEK1 DEK transfer package verified by 6-digit SAS (`import_dek_transfer`).
     * @param {{ envelope?: any, envelopeJson?: string, expectedSas?: string, expected_sas?: string }} params
     * @param {any} event
     */
    async function importDekTransfer(params, event) {
      if (busy || !isTrustedActivation(event, win)) return null;
      const checkedSas = validateSasCode6(params?.expectedSas ?? params?.expected_sas);
      if (!checkedSas.ok) {
        announce("error" in checkedSas ? checkedSas.error : "6자리 확인 코드(SAS)를 입력하세요.", true);
        return null;
      }
      const checkedEnv = validateDekTransferEnvelope(params?.envelope ?? params?.envelopeJson);
      if (!checkedEnv.ok) {
        announce("error" in checkedEnv ? checkedEnv.error : "NARUDEK1 이전 패키지 형식이 올바르지 않습니다.", true);
        return null;
      }
      busy = true;
      try {
        const reply = unwrapHostReply(
          await transport({
            action: "import_dek_transfer",
            envelope: checkedEnv.envelope,
            expected_sas: checkedSas.code,
          })
        );
        if (reply.cancelled === true) {
          announce("Windows Hello 본인 확인이 취소되어 DEK 이전을 중단했습니다.");
          return { cancelled: true, imported: false };
        }
        const keyGenId = sanitizeDisplayText(
          reply.keyGenerationId || checkedEnv.envelope.key_generation_id || "",
          64
        );
        dekTransferState.keyGenerationId = keyGenId;
        dekTransferState.sasCode = "";
        dekTransferState.envelopeJson = "";
        dekTransferState.expiresAtUnix = 0;
        dekTransferState.summary = `키 세대 ${keyGenId || "-"} 가져오기 완료`;
        if (keyGenId) {
          serverSyncState.keyGenerationId = keyGenId;
        }
        serverSyncState.requiresSharedDek = false;
        if (reply.lock && typeof options.onLockSnapshot === "function") {
          options.onLockSnapshot(reply.lock);
        }
        renderSyncSection();
        announce("공유 Vault DEK를 가져왔습니다. 서버 동기화를 다시 실행할 수 있습니다.");
        await refreshAfterSync();
        await refreshServerSyncStatus();
        options.onVaultChanged?.();
        return {
          cancelled: false,
          imported: reply.imported === true,
          keyGenerationId: keyGenId,
        };
      } catch (err) {
        const msg = err instanceof Error ? err.message : "DEK 기기 이전 패키지 가져오기에 실패했습니다.";
        announce(msg, true);
        return null;
      } finally {
        busy = false;
      }
    }

    /**
     * Synchronizes encrypted workspace sessions with `naru-server` (`sync_workspace_now`).
     * @param {string | any} [objectIdOrEvent]
     * @param {any} [maybeEvent]
     */
    async function syncWorkspaceNow(objectIdOrEvent, maybeEvent) {
      const isEventFirst =
        objectIdOrEvent && typeof objectIdOrEvent === "object" && "isTrusted" in objectIdOrEvent && maybeEvent === undefined;
      const event = isEventFirst ? objectIdOrEvent : maybeEvent;
      const rawObjId = isEventFirst ? serverSyncState.workspaceObjectId : objectIdOrEvent;
      if (busy || !isTrustedActivation(event, win)) return null;
      const checkedObj = validateSyncId(
        rawObjId || serverSyncState.workspaceObjectId || "workspace-sessions",
        "워크스페이스 동기화 대상 ID"
      );
      if (!checkedObj.ok) {
        announce("error" in checkedObj ? checkedObj.error : "워크스페이스 대상 ID 형식이 올바르지 않습니다.", true);
        return null;
      }
      busy = true;
      try {
        const reply = unwrapHostReply(await transport({ action: "sync_workspace_now", object_id: checkedObj.id }));
        const outcome = validateWorkspaceSyncResult(reply);
        serverSyncState.loaded = true;
        serverSyncState.workspaceObjectId =
          sanitizeDisplayText(reply.objectId || checkedObj.id, 64) || checkedObj.id;
        if (outcome.version !== null) {
          serverSyncState.workspaceLastVersion = outcome.version;
        }
        workspaceSyncSummary =
          `워크스페이스 동기화(v${serverSyncState.workspaceLastVersion}): 추가 ${outcome.added}개 · 갱신 ${outcome.updated}개 · 충돌 보존 ${outcome.conflictCount}개`;
        renderSyncSection();
        announce(workspaceSyncSummary);
        return outcome;
      } catch (err) {
        const msg = err instanceof Error ? err.message : "워크스페이스 세션 E2EE 동기화에 실패했습니다.";
        announce(msg, true);
        return null;
      } finally {
        busy = false;
      }
    }

    /**
     * Pulls encrypted workspace sessions from `naru-server` (`sync_workspace_pull`).
     * @param {string | any} [objectIdOrEvent]
     * @param {any} [maybeEvent]
     */
    async function syncWorkspacePull(objectIdOrEvent, maybeEvent) {
      const isEventFirst =
        objectIdOrEvent && typeof objectIdOrEvent === "object" && "isTrusted" in objectIdOrEvent && maybeEvent === undefined;
      const event = isEventFirst ? objectIdOrEvent : maybeEvent;
      const rawObjId = isEventFirst ? serverSyncState.workspaceObjectId : objectIdOrEvent;
      if (busy || !isTrustedActivation(event, win)) return null;
      const checkedObj = validateSyncId(
        rawObjId || serverSyncState.workspaceObjectId || "workspace-sessions",
        "워크스페이스 동기화 대상 ID"
      );
      if (!checkedObj.ok) {
        announce("error" in checkedObj ? checkedObj.error : "워크스페이스 대상 ID 형식이 올바르지 않습니다.", true);
        return null;
      }
      busy = true;
      try {
        const reply = unwrapHostReply(await transport({ action: "sync_workspace_pull", object_id: checkedObj.id }));
        if (reply.exists === false) {
          workspaceSyncSummary = "서버에 아직 저장된 워크스페이스 세션 봉투가 없습니다.";
          renderSyncSection();
          announce(workspaceSyncSummary);
          return { exists: false, changed: false, version: typeof reply.version === "number" ? reply.version : 0 };
        }
        const outcome = validateWorkspaceSyncResult(reply);
        serverSyncState.loaded = true;
        serverSyncState.workspaceObjectId =
          sanitizeDisplayText(reply.objectId || checkedObj.id, 64) || checkedObj.id;
        if (outcome.version !== null) {
          serverSyncState.workspaceLastVersion = outcome.version;
        }
        workspaceSyncSummary =
          `워크스페이스 가져오기(v${serverSyncState.workspaceLastVersion}): 추가 ${outcome.added}개 · 갱신 ${outcome.updated}개 · 충돌 보존 ${outcome.conflictCount}개`;
        renderSyncSection();
        announce(workspaceSyncSummary);
        return outcome;
      } catch (err) {
        const msg = err instanceof Error ? err.message : "워크스페이스 세션 E2EE 가져오기에 실패했습니다.";
        announce(msg, true);
        return null;
      } finally {
        busy = false;
      }
    }

    /**
     * Loads masked Identity profile summaries from host encrypted `vault.identities.enc`.
     */
    async function refreshIdentities() {
      if (!options.identityContainer) return null;
      try {
        const reply = unwrapHostReply(await transport({ action: "identity_list" }));
        const rawList = Array.isArray(reply.profiles) ? reply.profiles : [];
        identities = rawList.map((item) => validateIdentitySummary(item));
        renderIdentitySection();
        return identities.slice();
      } catch {
        return null;
      }
    }

    /**
     * Encrypts and stores an Identity profile in the native host (`identity_upsert`); never retains plaintext PII in JS.
     * @param {{
     *   id?: string,
     *   label?: string,
     *   full_name?: string,
     *   fullName?: string,
     *   email?: string,
     *   phone?: string,
     *   address_line1?: string,
     *   addressLine1?: string,
     *   address_line2?: string,
     *   addressLine2?: string,
     *   city?: string,
     *   postal_code?: string,
     *   postalCode?: string,
     *   country?: string,
     * }} input
     * @param {any} event
     */
    async function upsertIdentity(input, event) {
      if (busy || !isTrustedActivation(event, win)) return null;
      if (!input || typeof input !== "object") {
        announce("저장할 신원 프로필 정보가 올바르지 않습니다.", true);
        return null;
      }
      /** @param {unknown} v */
      const cleanStr = (v) => (typeof v === "string" && !CONTROL_OR_BIDI_RE.test(v) ? v.trim() : null);
      const label = cleanStr(input.label);
      const fullName = cleanStr(input.full_name ?? input.fullName);
      const email = cleanStr(input.email ?? "");
      const phone = cleanStr(input.phone ?? "");
      const addressLine1 = cleanStr(input.address_line1 ?? input.addressLine1 ?? "");
      const addressLine2 = cleanStr(input.address_line2 ?? input.addressLine2 ?? "");
      const city = cleanStr(input.city ?? "");
      const postalCode = cleanStr(input.postal_code ?? input.postalCode ?? "");
      const country = cleanStr(input.country ?? "KR");

      if (
        !label ||
        !fullName ||
        email === null ||
        phone === null ||
        addressLine1 === null ||
        addressLine2 === null ||
        city === null ||
        postalCode === null ||
        country === null
      ) {
        announce("프로필 이름과 성명을 올바르게 입력해 주세요 (제어 문자 불가).", true);
        return null;
      }
      /** @type {Record<string, unknown>} */
      const profilePayload = {
        label,
        full_name: fullName,
        email,
        phone,
        address_line1: addressLine1,
        address_line2: addressLine2,
        city,
        postal_code: postalCode,
        country: country || "KR",
      };
      if (typeof input.id === "string" && input.id.trim() && !CONTROL_OR_BIDI_RE.test(input.id)) {
        profilePayload.id = input.id.trim();
      }

      busy = true;
      try {
        const reply = unwrapHostReply(
          await transport({
            action: "identity_upsert",
            profile: profilePayload,
          })
        );
        if (Array.isArray(reply.profiles)) {
          identities = reply.profiles.map((item) => validateIdentitySummary(item));
        } else if (reply.profile && typeof reply.profile === "object") {
          const saved = validateIdentitySummary(reply.profile);
          identities = [...identities.filter((p) => p.id !== saved.id), saved];
        }
        renderIdentitySection();
        announce(`신원 프로필(${label})을 암호화해 저장했습니다.`);
        return identities.slice();
      } catch (err) {
        const msg = err instanceof Error ? err.message : "신원 프로필 저장에 실패했습니다.";
        announce(msg, true);
        return null;
      } finally {
        busy = false;
      }
    }

    /**
     * Deletes an encrypted Identity profile by ID (`identity_delete`).
     * @param {string} id
     * @param {any} event
     */
    async function deleteIdentity(id, event) {
      if (busy || !isTrustedActivation(event, win)) return null;
      if (typeof id !== "string" || CONTROL_OR_BIDI_RE.test(id) || !id.trim()) {
        announce("삭제할 신원 프로필 ID가 올바르지 않습니다.", true);
        return null;
      }
      const cleanId = id.trim();
      busy = true;
      try {
        const reply = unwrapHostReply(await transport({ action: "identity_delete", id: cleanId }));
        if (Array.isArray(reply.profiles)) {
          identities = reply.profiles.map((item) => validateIdentitySummary(item));
        } else {
          identities = identities.filter((p) => p.id !== cleanId);
        }
        renderIdentitySection();
        announce("신원 프로필을 삭제했습니다.");
        return identities.slice();
      } catch (err) {
        const msg = err instanceof Error ? err.message : "신원 프로필 삭제에 실패했습니다.";
        announce(msg, true);
        return null;
      } finally {
        busy = false;
      }
    }

    /**
     * Queries non-secret 1-Card secret enrollment status (`card_secret_status`).
     */
    async function refreshCardSecretStatus() {
      try {
        const reply = unwrapHostReply(await transport({ action: "card_secret_status" }));
        cardSecretState.loaded = true;
        cardSecretState.hasCardSecret = reply.hasCardSecret === true;
        cardSecretState.cardId =
          typeof reply.cardId === "string" && reply.cardId ? sanitizeDisplayText(reply.cardId, 64) : null;
        cardSecretState.last4 =
          typeof reply.last4 === "string" && reply.last4 ? sanitizeDisplayText(reply.last4, 4) : null;
        if (lastPaymentPolicyData) {
          renderPaymentPolicy(lastPaymentPolicyData);
        }
        return { ...cardSecretState };
      } catch {
        return null;
      }
    }

    /**
     * Launches the OS-protected Win32 modal (`WDA_EXCLUDEFROMCAPTURE`) to enroll 1 card's PAN & holder (`card_secret_enroll_prompt`).
     * Never accepts or transmits PAN/CVV/CVC in JS.
     * @param {string} cardId
     * @param {any} event
     */
    async function enrollCardSecretPrompt(cardId, event) {
      if (busy || !isTrustedActivation(event, win)) return null;
      const validId = validateEntryName(cardId);
      if (!validId) {
        announce("카드 시크릿을 등록할 카드 ID가 올바르지 않습니다.", true);
        return null;
      }
      busy = true;
      try {
        const reply = unwrapHostReply(
          await transport({
            action: "card_secret_enroll_prompt",
            card_id: validId,
          })
        );
        if (reply.cancelled === true) {
          announce("네이티브 보안 창에서 카드 번호 등록을 취소했습니다.");
          return { cancelled: true, ...cardSecretState };
        }
        cardSecretState.loaded = true;
        cardSecretState.hasCardSecret = reply.hasCardSecret === true;
        cardSecretState.cardId =
          typeof reply.cardId === "string" && reply.cardId ? sanitizeDisplayText(reply.cardId, 64) : validId;
        cardSecretState.last4 =
          typeof reply.last4 === "string" && reply.last4 ? sanitizeDisplayText(reply.last4, 4) : null;
        if (lastPaymentPolicyData) {
          renderPaymentPolicy(lastPaymentPolicyData);
        }
        announce(`네이티브 암호화 카드 시크릿(**** ${cardSecretState.last4 || "****"})을 안전하게 저장했습니다.`);
        return { cancelled: false, ...cardSecretState };
      } catch (err) {
        const msg = err instanceof Error ? err.message : "카드 시크릿 등록에 실패했습니다.";
        announce(msg, true);
        return null;
      } finally {
        busy = false;
      }
    }

    /**
     * Deletes sealed `vault.card_secret.enc` (`card_secret_delete`).
     * @param {string | any} [cardIdOrEvent]
     * @param {any} [maybeEvent]
     */
    async function deleteCardSecret(cardIdOrEvent, maybeEvent) {
      const isEventFirst =
        cardIdOrEvent && typeof cardIdOrEvent === "object" && "isTrusted" in cardIdOrEvent && maybeEvent === undefined;
      const event = isEventFirst ? cardIdOrEvent : maybeEvent;
      const rawCardId = isEventFirst ? undefined : cardIdOrEvent;
      if (busy || !isTrustedActivation(event, win)) return null;
      /** @type {Record<string, unknown>} */
      const payload = { action: "card_secret_delete" };
      if (typeof rawCardId === "string" && rawCardId.trim()) {
        const validId = validateEntryName(rawCardId);
        if (!validId) {
          announce("삭제할 카드 ID가 올바르지 않습니다.", true);
          return null;
        }
        payload.card_id = validId;
      }
      busy = true;
      try {
        const reply = unwrapHostReply(await transport(payload));
        cardSecretState.loaded = true;
        cardSecretState.hasCardSecret = false;
        cardSecretState.cardId = null;
        cardSecretState.last4 = null;
        if (lastPaymentPolicyData) {
          renderPaymentPolicy(lastPaymentPolicyData);
        }
        announce(reply.deleted === true ? "네이티브 카드 시크릿을 삭제했습니다." : "삭제할 카드 시크릿이 없습니다.");
        return { deleted: reply.deleted === true };
      } catch (err) {
        const msg = err instanceof Error ? err.message : "카드 시크릿 삭제에 실패했습니다.";
        announce(msg, true);
        return null;
      } finally {
        busy = false;
      }
    }

    mountControls();
    renderHelloSection();
    renderPasskeySection();
    renderSyncSection();
    renderIdentitySection();

    return {
      getStagedPreview: () => stagedPreview,
      refreshOrigins,
      refreshPaymentPolicy,
      refreshPasskeys,
      refreshWebAuthnStatus,
      refreshServerSyncStatus,
      refreshIdentities,
      refreshCardSecretStatus,
      clearView,
      clearImportPreview,
      runHealthAudit,
      bindOrigin,
      unbindOrigin,
      previewImport,
      commitImport,
      cancelImportPreview,
      fillFocusedField,
      fillFocusedTotp,
      fillFocusedTotpByName,
      generatePassphrase,
      setAutoLockTimeout,
      syncLockState,
      configureWindowsHello,
      unlockWindowsHello,
      registerPasskeyMeta,
      deletePasskeyMeta,
      inspectTabPasskeyContext,
      webauthnMakeCredential,
      webauthnGetAssertion,
      relayTabWebAuthnCreate,
      relayTabWebAuthnGet,
      exportSyncEnvelope,
      importSyncEnvelope,
      syncVaultNow,
      syncVaultPull,
      exportDekTransfer,
      importDekTransfer,
      syncWorkspaceNow,
      syncWorkspacePull,
      upsertIdentity,
      deleteIdentity,
      enrollCardSecretPrompt,
      deleteCardSecret,
      inspectBackupHeader,
      verifyPaymentLedger,
      resetPaymentLedger,
      upsertPaymentCard,
      deletePaymentCard,
    };
  }

  const exported = Object.freeze({
    IMPORT_FORMATS,
    HEALTH_FLAG_LABELS,
    LENGTH_BUCKET_LABELS,
    IMPORT_STATUS_LABELS,
    IMPORT_REASON_LABELS,
    FILL_FIELD_TYPES,
    FILL_REJECT_MESSAGES,
    MIN_AUTO_LOCK_IDLE_SECS,
    MAX_AUTO_LOCK_IDLE_SECS,
    DEFAULT_AUTO_LOCK_IDLE_SECS,
    AUTO_LOCK_IDLE_PRESETS,
    MIN_PASSPHRASE_WORDS,
    MAX_PASSPHRASE_WORDS,
    DEFAULT_PASSPHRASE_WORDS,
    PASSPHRASE_SEPARATORS,
    isTrustedActivation,
    sanitizeDisplayText,
    validateOriginInput,
    validateEntryName,
    validateUsernameLabel,
    validatePassphraseOptions,
    validateIdleTimeoutSecs,
    validateBackupHeaderInfo,
    validateHealthReport,
    validateImportPreview,
    validateImportCommitOutcome,
    validateFillOutcome,
    validateRpId,
    validatePasskeyOrigin,
    validateCredentialIdB64Url,
    validatePasskeyDisplayName,
    validatePasskeyMetadata,
    formatCredentialFingerprint,
    validateSyncId,
    validateSyncEnvelope,
    validateSyncImportOutcome,
    validateSasCode6,
    validateDekTransferEnvelope,
    validateWorkspaceSyncResult,
    validateIdentitySummary,
    renderHealthReport,
    renderImportPreview,
    renderOriginBindings,
    renderBackupHeaderInfo,
    renderWindowsHelloPanel,
    renderPasskeyPanel,
    renderSyncPanel,
    renderIdentityPanel,
    createVaultPortabilityController,
  });

  if (typeof globalThis !== "undefined") {
    /** @type {any} */ (globalThis).NaruVaultPortability = exported;
  }
  if (typeof module !== "undefined" && module.exports) {
    module.exports = exported;
  }
})();
