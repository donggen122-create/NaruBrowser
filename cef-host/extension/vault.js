(() => {
  "use strict";

  const BACKUP = {
    export_backup: {
      title: "암호화 백업을 저장할까요?",
      detail: "이 프로필에 저장된 모든 항목의 이름과 값을 암호화해 백업합니다. 확인한 뒤 Windows 창에서 새 백업 파일 이름과 암호를 정하세요. 암호를 잃어버리면 백업을 복원할 수 없습니다.",
      confirm: "백업 저장 확인",
      waiting: "Windows 창에서 새 백업 파일 이름과 암호를 정하세요.",
      cancelled: "백업 저장을 취소했습니다.",
      failure: "백업 저장 결과를 확인하지 못했습니다. Windows 창과 저장할 위치를 확인한 뒤 다시 시도하세요.",
      counts: ["exported"],
      complete: ({ exported }) => `항목 ${exported}개를 암호화해 백업했습니다.`,
    },
    restore_backup: {
      title: "백업에서 항목을 복원할까요?",
      detail: "백업에 담긴 항목을 이 프로필에 추가합니다. 이름이 같은 항목은 기존 값을 유지합니다. 확인한 뒤 Windows 창에서 백업 파일을 선택하고 저장할 때 사용한 암호를 입력하세요. 암호를 잃어버리면 백업을 복원할 수 없습니다.",
      confirm: "복원 확인",
      waiting: "Windows 창에서 백업 파일을 선택하고 암호를 입력하세요.",
      cancelled: "백업 복원을 취소했습니다.",
      failure: "복원 결과를 확인하지 못했습니다. 백업 파일과 암호를 확인한 뒤 다시 시도하세요.",
      counts: ["imported", "skipped"],
      complete: ({ imported, skipped }) => `항목 ${imported}개를 복원했습니다. 같은 이름의 ${skipped}개는 기존 값을 유지했습니다.`,
    },
  };
  const BACKUP_ERRORS = new Set([
    "백업할 Vault 항목이 없습니다.",
    "이미 있는 파일입니다. 새 백업 파일 이름을 선택하세요.",
    "백업 암호는 12자 이상 입력하세요.",
    "두 번 입력한 백업 암호가 일치하지 않습니다.",
    "Vault를 저장하지 못했습니다.",
    "다른 Vault 작업이 끝난 뒤 다시 시도해 주세요.",
    "백업 암호를 확인하거나 손상되지 않은 나루 Vault 백업 파일을 선택하세요.",
    "복원하면 Vault의 최대 항목 수(32개)를 초과합니다.",
    "Vault가 잠겨 있습니다. 먼저 잠금을 해제해 주세요.",
  ]);
  const LOCK_ACTIONS = new Set([
    "lock_status",
    "enroll_lock",
    "unlock_password",
    "unlock_windows_hello",
    "unlock_recovery",
    "reset_master_password",
    "lock_now",
  ]);
  const LOCK_MODAL_ACTIONS = new Set([
    "enroll_lock",
    "unlock_password",
    "unlock_windows_hello",
    "unlock_recovery",
    "reset_master_password",
  ]);
  const LOCK_STATES = new Set(["uninitialized", "locked", "unlocked"]);
  const AUTOFILL_DECISIONS = new Set([
    "allow",
    "deny_cross_origin_ancestor",
    "deny_insecure_scheme",
    "deny_opaque_sandbox",
    "deny_origin_mismatch",
  ]);
  const AUTOFILL_FIELD_TYPES = new Set(["username", "password", "totp_code", "other"]);
  const LOCK_POLL_MS = 30_000;
  const SETTINGS_HASH = "#settings-passwords";
  const SETTINGS_TIMEOUTS = [
    { id: "300", label: "5분" },
    { id: "900", label: "15분" },
    { id: "1800", label: "30분" },
    { id: "3600", label: "1시간" },
  ];

  function validateLockSnapshot(raw) {
    if (!raw || Object.getPrototypeOf(raw) !== Object.prototype) {
      throw new Error("Vault 잠금 상태를 확인하지 못했습니다.");
    }
    const {
      state,
      hasMasterPassword,
      hasWindowsHello,
      hasRecoveryKey,
      remainingIdleSecs,
      backoffRemainingSecs,
      failedAttempts,
      windowsHelloAvailable,
      idleTimeoutSecs,
    } = raw;
    if (
      typeof state !== "string" || !LOCK_STATES.has(state) ||
      typeof hasMasterPassword !== "boolean" ||
      typeof hasWindowsHello !== "boolean" ||
      typeof hasRecoveryKey !== "boolean" ||
      (windowsHelloAvailable !== undefined && typeof windowsHelloAvailable !== "boolean") ||
      (idleTimeoutSecs !== undefined && (!Number.isSafeInteger(idleTimeoutSecs) || idleTimeoutSecs < 0)) ||
      (remainingIdleSecs !== null && (!Number.isSafeInteger(remainingIdleSecs) || remainingIdleSecs < 0)) ||
      (state !== "unlocked" && remainingIdleSecs !== null) ||
      !Number.isSafeInteger(backoffRemainingSecs) || backoffRemainingSecs < 0 ||
      !Number.isSafeInteger(failedAttempts) || failedAttempts < 0
    ) {
      throw new Error("Vault 잠금 상태를 확인하지 못했습니다.");
    }
    /** @type {{ state: string, hasMasterPassword: boolean, hasWindowsHello: boolean, hasRecoveryKey: boolean, remainingIdleSecs: number | null, backoffRemainingSecs: number, failedAttempts: number, windowsHelloAvailable?: boolean, idleTimeoutSecs?: number }} */
    const snapshot = {
      state,
      hasMasterPassword,
      hasWindowsHello,
      hasRecoveryKey,
      remainingIdleSecs,
      backoffRemainingSecs,
      failedAttempts,
    };
    if (windowsHelloAvailable !== undefined) {
      snapshot.windowsHelloAvailable = windowsHelloAvailable;
    }
    if (idleTimeoutSecs !== undefined) {
      snapshot.idleTimeoutSecs = idleTimeoutSecs;
    }
    return snapshot;
  }

  function createRequest(api) {
    return async (payload) => {
      const { action, name } = payload || {};
      const backup = Object.hasOwn(BACKUP, action) ? BACKUP[action] : null;
      const isLock = LOCK_ACTIONS.has(action);
      const isAutofill = action === "verify_autofill_target";
      const isTabAutofill = action === "verify_tab_autofill";
      let body;
      if (isTabAutofill) {
        const { saved_origin, field_type, tab_id } = payload;
        if (
          typeof saved_origin !== "string" ||
          typeof field_type !== "string" || !AUTOFILL_FIELD_TYPES.has(field_type) ||
          (tab_id !== undefined && (!Number.isSafeInteger(tab_id) || tab_id <= 0))
        ) {
          throw new Error("자동완성 오리진 요청 형식이 올바르지 않습니다.");
        }
        body = tab_id === undefined
          ? { action, saved_origin, field_type }
          : { action, saved_origin, field_type, tab_id };
      } else if (isAutofill) {
        // Vault UI diagnostic/verification bridge only; actual site autofill injection
        // must verify the native CEF CefFrame ancestor hierarchy inside the host process.
        const {
          saved_origin,
          ancestors_top_to_target,
          target_is_main,
          target_sandboxed_opaque,
          field_type,
        } = payload;
        if (
          typeof saved_origin !== "string" ||
          !Array.isArray(ancestors_top_to_target) ||
          !ancestors_top_to_target.every((entry) => typeof entry === "string") ||
          typeof target_is_main !== "boolean" ||
          typeof target_sandboxed_opaque !== "boolean" ||
          typeof field_type !== "string" || !AUTOFILL_FIELD_TYPES.has(field_type)
        ) {
          throw new Error("자동완성 오리진 요청 형식이 올바르지 않습니다.");
        }
        body = {
          action,
          saved_origin,
          ancestors_top_to_target,
          target_is_main,
          target_sandboxed_opaque,
          field_type,
        };
      } else if (isLock || backup || name === undefined) {
        body = { action };
      } else {
        body = { action, name };
      }

      try {
        const reply = await api("POST", "/v1/vault", body);
        if (!reply.json || Object.getPrototypeOf(reply.json) !== Object.prototype) {
          throw new Error("Vault에 연결하지 못했습니다.");
        }
        if (reply.json.ok !== true) {
          throw new Error(typeof reply.json.error === "string" ? reply.json.error : "Vault 요청에 실패했습니다.");
        }
        if (isAutofill || isTabAutofill) {
          const { allowed, decision, vaultLocked, verifiedBy } = reply.json;
          if (
            typeof allowed !== "boolean" ||
            typeof vaultLocked !== "boolean" ||
            typeof decision !== "string" || !AUTOFILL_DECISIONS.has(decision) ||
            (vaultLocked && allowed)
          ) {
            throw new Error("자동완성 검증 응답을 확인하지 못했습니다.");
          }
          return typeof verifiedBy === "string"
            ? { allowed, decision, vaultLocked, verifiedBy }
            : { allowed, decision, vaultLocked };
        }
        if (isLock) {
          const lock = validateLockSnapshot(reply.json.lock);
          const result = { lock };
          if (LOCK_MODAL_ACTIONS.has(action)) {
            result.cancelled = reply.json.cancelled === true;
          }
          if (action === "enroll_lock") {
            result.recoveryKeyShownNatively = reply.json.recoveryKeyShownNatively === true;
          }
          return result;
        }
        if (!Array.isArray(reply.json.names) || !reply.json.names.every((entry) => typeof entry === "string")) {
          throw new Error("Vault 목록을 읽지 못했습니다.");
        }
        const { names, totpNames = [] } = reply.json;
        if (!Array.isArray(totpNames) || !totpNames.every((entry) => typeof entry === "string" && names.includes(entry))) {
          throw new Error("Vault 목록을 읽지 못했습니다.");
        }
        const result = { names, totpNames, cancelled: reply.json.cancelled === true };
        if (action === "show_totp" && !result.cancelled) {
          const { code, expiresAt } = reply.json;
          if (typeof code !== "string" || !/^(?:\d{6}|\d{8})$/.test(code) || !Number.isSafeInteger(expiresAt) || expiresAt <= 0) {
            throw new Error("인증 코드를 확인하지 못했습니다.");
          }
          result.code = code;
          result.expiresAt = expiresAt;
        }
        if (backup && !result.cancelled) {
          for (const key of backup.counts) {
            const count = reply.json[key];
            if (!Number.isSafeInteger(count) || count < 0) throw new Error(backup.failure);
            result[key] = count;
          }
        }
        return result;
      } catch (error) {
        if (backup && !BACKUP_ERRORS.has(error?.message)) throw new Error(backup.failure);
        throw error;
      }
    };
  }

  function explicitAction(event, activation) {
    return event.isTrusted === true && activation?.isActive === true;
  }

  function start(win) {
    if (win.top !== win || typeof win.naruApi !== "function") return;
    const doc = win.document;
    const request = createRequest(win.naruApi);
    const settingsMode = win.location.hash === SETTINGS_HASH;
    const root = doc.getElementById(settingsMode ? "vault-settings" : "vault-management");
    let leave;
    let switching = false;
    win.addEventListener("hashchange", () => {
      if (switching || (win.location.hash === SETTINGS_HASH) === settingsMode) return;
      switching = true;
      if (root) root.hidden = true;
      leave?.();
      // Restart at the new fragment so the two views have separate DOM and request lifetimes.
      win.location.reload();
    });
    if (settingsMode) {
      if (!root) return;
      doc.getElementById("vault-management")?.remove();
      root.hidden = false;
      leave = startVaultSettings(win, root, request);
    } else {
      if (root) root.hidden = false;
      leave = startManagement(win, request);
    }
  }

  /** @param {Window & typeof globalThis} win @param {HTMLElement} root */
  function startVaultSettings(win, root, request) {
    const doc = win.document;
    const globals = /** @type {any} */ (win);
    const UI = globals.NaruSettingsUI;
    const catalog = globals.NaruSettingsCatalog;
    const portability = globals.NaruVaultPortability;
    const chrome = win.chrome;
    if (!UI || !catalog || !portability || !chrome?.runtime) return;
    const scope = new AbortController();
    const { signal } = scope;
    /** @type {ReturnType<typeof validateLockSnapshot> | null} */
    let lock = null;
    let busy = false;
    let epoch = 0;
    let timer;
    let storage = null;
    if (chrome?.extension?.inIncognitoContext !== true) {
      try { storage = win.localStorage || null; } catch { storage = null; }
    }
    const availability = catalog.createAvailability({}, storage);
    const isAvailable = availability.isAvailable;
    const settingsState = (route) => ({
      pageId: route.pageId, tabId: route.tabId, sectionId: route.sectionId, rowId: route.rowId,
    });
    const historyRoute = () => {
      const state = win.history.state?.naruSettings;
      return state?.pageId === "passwords" ? state : undefined;
    };
    const view = UI.mount(root, {
      win, doc, chrome, isAvailable,
      navigate(route) {
        const destination = settingsState(route);
        if (route.pageId === "passwords") {
          win.history.pushState({ naruSettings: destination }, "", SETTINGS_HASH);
          view.setRoute(destination);
          return;
        }
        if (route.pageId === "context-awareness" && (route.sectionId || route.rowId)) {
          // The common settings router consumes this one-use hint. Its fields are catalog IDs.
          try { win.sessionStorage.setItem("naru.settings.destination", JSON.stringify(destination)); } catch { /* storage disabled */ }
        }
        win.location.assign(route.id === "extensions" ? route.href : chrome.runtime.getURL(route.href));
      },
      mountPage,
    }, historyRoute());
    win.addEventListener("popstate", () => {
      if (win.location.hash === SETTINGS_HASH) view.setRoute(historyRoute() ?? "passwords");
    }, { signal });
    win.addEventListener("storage", (event) => {
      if (availability.syncStorage(event)) view.search.refresh();
    }, { signal });
    return () => {
      scope.abort();
      view.dispose();
    };

    function mountPage(route, context) {
      if (route.pageId !== "passwords" || win.location.hash !== SETTINGS_HASH) return;
      const current = () => !signal.aborted && !context.signal.aborted && win.location.hash === SETTINGS_HASH;
      /** @template {keyof HTMLElementTagNameMap} K @param {K} tag */
      const make = (tag, label = "", className = "") => {
        const node = doc.createElement(tag);
        node.className = className;
        node.textContent = label;
        return node;
      };
      const cards = new Map();
      function addRow(id, control) {
        const entry = catalog.ROW_BY_ID[id];
        if (!cards.has(entry.sectionId)) {
          const card = make("div", "", "ui-settings-card");
          context.section(entry.sectionId).appendChild(card);
          cards.set(entry.sectionId, card);
        }
        const row = UI.createRow(doc, entry, { control });
        cards.get(entry.sectionId).appendChild(row.el);
        return row;
      }
      function actionButton(label, act, solid = false) {
        const button = make("button", label, `ui-button ui-button--${solid ? "solid" : "outline"}`);
        button.setAttribute("type", "button");
        button.addEventListener("click", (event) => {
          if (current() && !busy && !button.hidden && !button.disabled && explicitAction(event, win.navigator.userActivation)) return act(event);
        });
        return button;
      }
      function dialog(options) {
        const modal = UI.createModal(doc, options);
        context.main.appendChild(modal.el);
        context.own(modal.dispose);
        return modal;
      }
      function status() {
        const node = make("p", "", "vault-status vault-settings-status");
        node.setAttribute("role", "status");
        return node;
      }

      const lockStatus = status();
      let focusUnlock = false;
      const retry = actionButton("다시 시도", () => refreshLock(true));
      retry.classList.add("vault-settings-retry");
      const enroll = actionButton("금고 설정", () => runLock("enroll_lock", enrollRow));
      const unlock = actionButton("잠금 해제", () => unlockDialog.open(unlock));
      const open = make("a", "금고 열기", "ui-button ui-button--outline");
      open.setAttribute("href", chrome.runtime.getURL("vault.html#passwords"));
      const lockNow = actionButton("지금 잠그기", () => runLock("lock_now", lockRow));
      const enrollRow = addRow("enroll-vault", enroll);
      const unlockRow = addRow("unlock-vault", unlock);
      const openRow = addRow("open-vault", open);
      const lockRow = addRow("lock-vault", lockNow);
      const lockCard = cards.get("vault");
      lockCard.classList.add("vault-settings-lock-card");
      lockCard.parentNode.append(lockStatus, retry);

      /** @type {Array<[string, string, () => boolean | undefined]>} */
      const methods = [
        ["Windows Hello로 열기", "unlock_windows_hello", () => lock?.hasWindowsHello && lock.windowsHelloAvailable !== false],
        ["금고 암호로 열기", "unlock_password", () => lock?.hasMasterPassword],
        ["복구 키로 열기", "unlock_recovery", () => lock?.hasRecoveryKey],
      ];
      const unlockBody = make("div", "", "vault-settings-actions");
      const unlockMethods = methods.map(([label, action, visible]) => {
        const button = actionButton(label, () => {
          if (lock?.state !== "locked" || !visible()) return;
          unlockDialog.close();
          return runLock(action, unlockRow);
        });
        unlockBody.appendChild(button);
        return { button, visible };
      });
      const unlockDialog = dialog({ title: "잠금 해제", body: unlockBody, trigger: unlock });

      const importStatus = status();
      // Keep standalone portability feedback out of the settings dialog until handled here.
      const portabilityStatus = status();
      const operations = portability.createVaultPortabilityController({
        win, doc, statusElement: portabilityStatus,
        vaultRequest: (payload) => win.naruApi("POST", "/v1/vault", payload),
      });
      const choices = SETTINGS_TIMEOUTS.slice();
      // The frozen select factory passes the option ID. Capture its actual keyboard or click event.
      let selectionEvent;
      const timeout = UI.createSelect(doc, {
        label: "자동 잠금", choices, value: "", disabled: true,
        onChange(id) {
          if (!selectionEvent || !current() || busy || !canManage() || !SETTINGS_TIMEOUTS.some((choice) => choice.id === id)) return;
          const event = selectionEvent;
          return perform(async (valid) => {
            timeoutRow.setError(null);
            const outcome = await operations.setAutoLockTimeout(Number(id), event);
            if (!valid()) return;
            try {
              const snapshot = validateLockSnapshot(outcome?.lock);
              if (!portability.validateIdleTimeoutSecs(snapshot.idleTimeoutSecs).ok) throw new Error();
              setLock(snapshot);
            } catch {
              timeoutRow.setError("자동 잠금 시간을 바꾸지 못했습니다. 다시 시도하세요.");
              await readLock(valid);
            }
          });
        },
      });
      const captureSelection = (event) => {
        selectionEvent = explicitAction(event, win.navigator.userActivation) ? event : null;
        queueMicrotask(() => { if (selectionEvent === event) selectionEvent = null; });
      };
      timeout.el.addEventListener("click", captureSelection, true);
      timeout.el.addEventListener("keydown", captureSelection, true);
      context.own(timeout.dispose);
      const timeoutRow = addRow("vault-auto-lock", timeout.el);

      const formats = [["bitwarden_json", "Bitwarden JSON"], ["bitwarden_csv", "Bitwarden CSV"], ["onepassword_csv", "1Password CSV"], ["browser_csv", "브라우저 CSV"]];
      const format = UI.createSelect(doc, {
        label: "파일 형식", choices: formats.map(([id, label]) => ({ id, label })), value: formats[0][0],
        onChange(id) { selectedFormat = id; format.setValue(id); },
      });
      let selectedFormat = formats[0][0];
      context.own(format.dispose);
      const importBody = make("div", "", "vault-settings-actions");
      const chooseFile = actionButton("파일 선택", (event) => perform(async (valid) => {
        if (importDialog.el.hidden) return;
        confirmImport.hidden = true;
        importStatus.textContent = "";
        importStatus.removeAttribute("data-state");
        const preview = await operations.previewImport(selectedFormat, event);
        if (!valid() || importDialog.el.hidden) return operations.clearImportPreview();
        if (!preview) {
          showImportStatus();
          await readLock(valid);
          return;
        }
        const { ready, duplicate, invalid, overLimit } = preview.summary;
        importStatus.textContent = `가져오기 가능 ${ready}개 · 중복 ${duplicate}개 · 오류 ${invalid}개 · 한도 초과 ${overLimit}개`;
        confirmImport.hidden = ready === 0;
      }));
      const confirmImport = actionButton("가져오기", (event) => perform(async (valid) => {
        if (importDialog.el.hidden) return;
        const result = await operations.commitImport(event);
        if (!valid() || importDialog.el.hidden) return;
        if (result) {
          confirmImport.hidden = true;
          importStatus.removeAttribute("data-state");
          importStatus.textContent = `항목 ${result.imported}개를 가져왔습니다. 중복 ${result.skippedDuplicates}개는 건너뛰었습니다. 가져오기에 사용한 파일은 삭제하세요.`;
        } else {
          showImportStatus();
          await readLock(valid);
        }
      }), true);
      importBody.append(format.el, chooseFile, importStatus);
      const importButton = actionButton("가져오기", () => {
        clearImport();
        importDialog.open(importButton);
      });
      addRow("import-passwords", importButton);
      const importDialog = dialog({ title: "가져오기", body: importBody, trigger: importButton, cancelLabel: "닫기" });
      importDialog.cancel.parentNode.appendChild(confirmImport);
      importDialog.cancel.addEventListener("click", clearImport);
      importDialog.el.addEventListener("close", () => { if (importDialog.el.hidden) clearImport(); });
      function showImportStatus() {
        importStatus.textContent = portabilityStatus.textContent;
        importStatus.setAttribute("data-state", portabilityStatus.getAttribute("data-state") || "info");
      }
      function clearImport() {
        operations.clearImportPreview();
        confirmImport.hidden = true;
        importStatus.textContent = "";
        portabilityStatus.textContent = "";
        importStatus.removeAttribute("data-state");
      }

      const exportButton = backupButton("내보내기", "export_backup", "export-vault");
      const restoreButton = backupButton("백업 복원", "restore_backup", "restore-vault");
      function backupButton(label, action, id) {
        const backup = BACKUP[action];
        const trigger = actionButton(label, () => {
          row.setError(null);
          feedback.textContent = "";
          modal.open(trigger);
        });
        const row = addRow(id, trigger);
        const feedback = status();
        row.el.firstChild.appendChild(feedback);
        const modal = dialog({ title: backup.title, body: make("p", backup.detail), trigger });
        const confirm = actionButton(backup.confirm, () => {
          if (modal.el.hidden) return;
          modal.close();
          return perform(async (valid) => {
            try {
              const reply = await request({ action });
              if (valid()) feedback.textContent = reply.cancelled ? backup.cancelled : backup.complete(reply);
            } catch (error) {
              if (!valid()) return;
              row.setError(error.message === "백업할 Vault 항목이 없습니다." ? "백업할 항목이 없습니다." : error.message);
              await readLock(valid);
            }
          });
        }, true);
        modal.cancel.parentNode.appendChild(confirm);
        return { trigger, modal, feedback };
      }

      function canManage() { return lock !== null && lock.state !== "locked"; }
      function render() {
        for (const [id, row] of [["enroll-vault", enrollRow], ["unlock-vault", unlockRow], ["open-vault", openRow], ["lock-vault", lockRow]]) {
          row.el.hidden = !isAvailable(catalog.ROW_BY_ID[id].featureCondition);
        }
        for (const { button, visible } of unlockMethods) button.hidden = !visible();
        lockCard.hidden = !lock;
        retry.hidden = Boolean(lock) || !lockStatus.textContent;
        const working = busy || !canManage();
        enroll.disabled = unlock.disabled = lockNow.disabled = busy;
        importButton.disabled = exportButton.trigger.disabled = restoreButton.trigger.disabled = working;
        format.trigger.disabled = chooseFile.disabled = confirmImport.disabled = working;
        timeout.trigger.disabled = working || !portability.validateIdleTimeoutSecs(lock?.idleTimeoutSecs).ok;
      }

      /** @param {ReturnType<typeof validateLockSnapshot>} snapshot */
      function setLock(snapshot) {
        const previous = lock?.state;
        const previousSecs = lock?.idleTimeoutSecs;
        const focusedInContent = context.main.contains(doc.activeElement);
        lock = snapshot;
        const enrollmentChanged = availability.set("vaultNeedsEnrollment", lock.state === "uninitialized");
        const lockedChanged = availability.set("vaultLocked", lock.state === "locked");
        const unlockedChanged = availability.set("vaultUnlocked", lock.state === "unlocked");
        if (enrollmentChanged || lockedChanged || unlockedChanged) view.search.refresh();
        if (lock.state === "locked" && previous !== "locked") {
          clearImport();
          importDialog.close(false);
          exportButton.modal.close(false);
          restoreButton.modal.close(false);
          exportButton.feedback.textContent = restoreButton.feedback.textContent = "";
        } else if (lock.state !== "locked") unlockDialog.close(false);
        const secs = snapshot.idleTimeoutSecs;
        if (secs !== previousSecs) {
          choices.splice(SETTINGS_TIMEOUTS.length);
          const validTimeout = typeof secs === "number" && portability.validateIdleTimeoutSecs(secs).ok;
          if (validTimeout && !choices.some((choice) => Number(choice.id) === secs)) {
            choices.push({ id: String(secs), label: secs % 60 === 0 ? `${secs / 60}분` : `${secs}초` });
          }
          timeout.setValue(validTimeout ? String(secs) : "");
        }
        lockStatus.textContent = "";
        render();
        if (focusedInContent && lock.state === "locked" && previous !== "locked") focusUnlock = true;
      }

      function schedule() {
        win.clearTimeout(timer);
        if (current() && !doc.hidden && lock?.state === "unlocked") timer = win.setTimeout(() => refreshLock(), LOCK_POLL_MS);
      }
      async function readLock(valid, report = false) {
        try {
          const { lock: snapshot } = await request({ action: "lock_status" });
          if (valid()) setLock(snapshot);
        } catch {
          if (valid() && report) lockStatus.textContent = "금고 상태를 확인하지 못했습니다.";
        }
      }
      async function perform(action) {
        if (!current() || busy) return;
        win.clearTimeout(timer);
        const version = epoch;
        const valid = () => current() && epoch === version;
        busy = true;
        render();
        try { await action(valid); }
        finally {
          busy = false;
          if (current()) {
            render();
            if (focusUnlock) { focusUnlock = false; unlock.focus(); }
            schedule();
          }
        }
      }
      function refreshLock(report = false) {
        return perform((valid) => readLock(valid, report));
      }
      async function runLock(action, row) {
        if (row.el.hidden) return;
        await perform(async (valid) => {
          row.setError(null);
          try {
            const reply = await request({ action });
            if (valid()) setLock(reply.lock);
          } catch (error) {
            if (!valid()) return;
            row.setError(error.message);
            await readLock(valid);
          }
        });
        if (current() && row.el.hidden) (lock?.state === "unlocked" ? open : unlock).focus();
      }

      doc.addEventListener("visibilitychange", () => {
        if (doc.hidden) win.clearTimeout(timer);
        else void refreshLock();
      }, { signal: context.signal });
      win.addEventListener("pagehide", () => {
        epoch += 1;
        win.clearTimeout(timer);
        clearImport();
        importDialog.close(false);
        unlockDialog.close(false);
        exportButton.modal.close(false);
        restoreButton.modal.close(false);
      }, { signal: context.signal });
      win.addEventListener("pageshow", (event) => { if (event.persisted) void refreshLock(true); }, { signal: context.signal });
      context.own(() => { win.clearTimeout(timer); clearImport(); });
      void refreshLock(true);
    }
  }

  function startManagement(win, request) {
    const doc = win.document;
    const form = doc.getElementById("vault-add");
    const input = doc.getElementById("vault-name");
    const status = doc.getElementById("vault-status");
    const list = doc.getElementById("vault-items");
    const empty = doc.getElementById("vault-empty");
    const retry = doc.getElementById("vault-retry");
    const saveBackup = doc.getElementById("vault-export");
    const restoreBackup = doc.getElementById("vault-restore");
    const backupPanel = doc.getElementById("vault-backup-review");
    const backupTitle = doc.getElementById("vault-backup-review-title");
    const backupDetail = doc.getElementById("vault-backup-review-detail");
    const backupConfirm = doc.getElementById("vault-backup-confirm");
    const backupCancel = doc.getElementById("vault-backup-cancel");
    const backupSection = doc.getElementById("vault-backup-section");
    const itemsSection = doc.getElementById("vault-items-section");
    const searchInput = doc.getElementById("vault-search");
    const searchEmpty = doc.getElementById("vault-search-empty");
    const addDisclosure = doc.getElementById("vault-add-disclosure");
    const lockBadge = doc.getElementById("vault-lock-badge");
    const lockDetail = doc.getElementById("vault-lock-detail");
    const enrollLockBtn = doc.getElementById("vault-enroll-lock");
    const lockNowBtn = doc.getElementById("vault-lock-now");
    const lockGate = doc.getElementById("vault-lock-gate");
    const lockGateDetail = doc.getElementById("vault-lock-gate-detail");
    const unlockWindowsHelloBtn = doc.getElementById("vault-unlock-windows-hello");
    const unlockPasswordBtn = doc.getElementById("vault-unlock-password");
    const unlockRecoveryBtn = doc.getElementById("vault-unlock-recovery");
    const resetPasswordBtn = doc.getElementById("vault-reset-password");
    if (
      !form || !input || !status || !list || !empty || !retry ||
      !saveBackup || !restoreBackup || !backupPanel || !backupTitle || !backupDetail ||
      !backupConfirm || !backupCancel
    ) {
      return;
    }

    const success = {
      generate: "새 비밀번호를 만들어 저장했습니다.",
      add: "항목을 추가했습니다.",
      replace: "값을 바꿨습니다.",
      delete: "항목을 삭제했습니다.",
      copy: "값을 Windows 클립보드에 복사했습니다.",
      add_totp: "2단계 인증 코드 항목을 추가했습니다.",
      replace_totp: "인증 코드 설정 키를 교체했습니다.",
      copy_totp: "현재 인증 코드를 Windows 클립보드에 복사했습니다.",
    };
    const lockWaiting = {
      enroll_lock: "Windows 창에서 새 금고 암호를 입력하고 복구 키를 보관해 주세요.",
      unlock_password: "Windows 창에서 금고 암호를 입력해 주세요.",
      unlock_windows_hello: "Windows Hello 창에서 본인 확인을 진행해 주세요.",
      unlock_recovery: "Windows 창에서 64자리 복구 키를 입력해 주세요.",
      reset_master_password: "Windows 창에서 복구 키와 새 금고 암호를 입력해 주세요.",
    };
    const lockSuccess = {
      enroll_lock: "금고 암호 잠금을 설정했습니다. 복구 키를 안전한 곳에 보관해 주세요.",
      unlock_password: "금고 잠금을 해제했습니다.",
      unlock_windows_hello: "Windows Hello로 금고 잠금을 해제했습니다.",
      unlock_recovery: "복구 키로 금고 잠금을 해제했습니다.",
      reset_master_password: "금고 암호를 재설정하고 잠금을 해제했습니다.",
    };

    const HASH_TO_VIEW = {
      "#passwords": "passwords",
      "#passkeys": "passkeys",
      "#cards": "cards",
      "#sync": "sync",
      "#backup": "backup",
      "#security": "security",
      "#vault-items-section": "passwords",
      "#vault-add": "passwords",
      "#vault-origins-container": "passwords",
      "#vault-health-container": "passwords",
      "#vault-passkeys-container": "passkeys",
      "#vault-payment-policy-container": "cards",
      "#vault-identity-container": "cards",
      "#vault-sync-container": "sync",
      "#vault-backup-section": "backup",
      "#vault-import-preview-container": "backup",
      "#vault-backup-header-container": "backup",
      "#vault-lock-bar": "security",
      "#vault-hello-container": "security",
    };

    let busy = false;
    let leaving = false;
    /** @type {string[]} */
    let names = [];
    /** @type {Set<string>} */
    let totpNames = new Set();
    let searchQuery = "";
    let loaded = false;
    /** @type {string | null} */
    let confirming = null;
    /** @type {string | null} */
    let backupReview = null;
    let revealVersion = 0;
    let viewGeneration = 0;
    let activeView = "passwords";
    /** @type {Set<string>} */
    const loadedPortabilityViews = new Set();
    /** @type {{ name: string, display: any, toggle: any, timer: any } | null} */
    let revealed = null;
    /** @type {{ state: string, hasMasterPassword: boolean, hasWindowsHello: boolean, hasRecoveryKey: boolean, remainingIdleSecs: number | null, backoffRemainingSecs: number, failedAttempts: number, windowsHelloAvailable?: boolean, idleTimeoutSecs?: number } | null} */
    let lockState = null;
    let lockPollTimer = null;
    /** @type {any} */
    let portabilityCtrl = null;
    /** @type {HTMLElement | null} */
    let vaultPortabilitySection = null;
    const totpRows = new Map();

    function announce(text, failed = false) {
      status.textContent = text;
      status.classList.toggle("vault-error", failed);
    }

    function clearLockPoll() {
      if (lockPollTimer !== null) {
        win.clearTimeout(lockPollTimer);
        lockPollTimer = null;
      }
    }

    function scheduleLockPoll() {
      clearLockPoll();
      if (lockState?.state !== "unlocked" || doc.hidden) return;
      lockPollTimer = win.setTimeout(() => {
        lockPollTimer = null;
        if (doc.hidden || lockState?.state !== "unlocked") return;
        if (busy) {
          scheduleLockPoll();
          return;
        }
        void refreshLockStatus({ silent: true });
      }, LOCK_POLL_MS);
    }

    function button(text, name, command, action, style = "outline") {
      const control = doc.createElement("button");
      control.type = "button";
      control.className = "ui-button ui-button--" + style;
      control.textContent = text;
      control.setAttribute("aria-label", name + " " + text);
      control.setAttribute("data-vault-action", command);
      control.addEventListener("click", (event) => {
        if (busy || backupReview || lockState?.state === "locked" || !explicitAction(event, win.navigator.userActivation)) return;
        return action();
      });
      return control;
    }

    function clearTotp() {
      revealVersion += 1;
      if (!revealed) return;
      const { name, display, toggle, timer } = revealed;
      win.clearTimeout(timer);
      display.textContent = "";
      display.hidden = true;
      display.removeAttribute("data-expires-at");
      toggle.textContent = "코드 보기";
      toggle.setAttribute("aria-label", name + " 코드 보기");
      toggle.setAttribute("aria-expanded", "false");
      toggle.removeAttribute("aria-describedby");
      toggle.setAttribute("data-vault-action", "show_totp");
      revealed = null;
    }

    function enterLockedView() {
      viewGeneration += 1;
      clearTotp();
      clearLockPoll();
      totpRows.clear();
      names = [];
      totpNames = new Set();
      loaded = false;
      loadedPortabilityViews.clear();
      confirming = null;
      backupReview = null;
      list.replaceChildren();
      empty.hidden = true;
      if (searchEmpty) searchEmpty.hidden = true;
      retry.hidden = true;
      if (vaultPortabilitySection) vaultPortabilitySection.hidden = true;
      syncVaultViewContainers();
      portabilityCtrl?.clearView?.();
    }

    function revealTotp(name, reply, version, generation) {
      if (doc.hidden || version !== revealVersion || generation !== viewGeneration || lockState?.state === "locked") return;
      const row = totpRows.get(name);
      const deadline = reply.expiresAt * 1000;
      const delay = deadline - win.Date.now();
      if (delay <= 0) {
        announce("코드가 만료됐습니다. 코드 보기를 다시 누르세요.");
        return;
      }
      if (!row) return;
      const { display, toggle } = row;
      display.textContent = reply.code;
      display.hidden = false;
      display.setAttribute("data-expires-at", String(reply.expiresAt));
      toggle.textContent = "코드 숨기기";
      toggle.setAttribute("aria-label", name + " 코드 숨기기");
      toggle.setAttribute("aria-expanded", "true");
      toggle.setAttribute("aria-describedby", display.id);
      toggle.setAttribute("data-vault-action", "hide_totp");
      revealed = { name, display, toggle, timer: null };
      function expire() {
        if (version !== revealVersion || generation !== viewGeneration) return;
        const remaining = deadline - win.Date.now();
        if (remaining <= 0) clearTotp();
        else if (revealed) revealed.timer = win.setTimeout(expire, Math.min(remaining, 2_147_483_647));
      }
      expire();
    }

    function renderLockUi() {
      const state = lockState?.state ?? "uninitialized";
      const locked = state === "locked";
      const unlocked = state === "unlocked";
      const uninitialized = state === "uninitialized";

      if (lockBadge) {
        lockBadge.setAttribute("data-lock-state", state);
        lockBadge.textContent = locked ? "잠김" : unlocked ? "잠금 해제됨" : "잠금 사용 안 함";
      }
      if (lockDetail) {
        if (unlocked) {
          const secs = lockState?.remainingIdleSecs ?? 0;
          const minutes = Math.max(1, Math.ceil(secs / 60));
          lockDetail.textContent = `잠금 해제됨 · 자동 잠금까지 약 ${minutes}분`;
        } else if (locked) {
          const backoff = lockState?.backoffRemainingSecs ?? 0;
          lockDetail.textContent = backoff > 0
            ? `연속 오입력으로 잠시 잠겼습니다. 약 ${backoff}초 뒤에 다시 시도해 주세요.`
            : "금고 암호 또는 복구 키로 열어야 저장된 항목에 접근할 수 있습니다.";
        } else {
          lockDetail.textContent = "저장한 비밀번호와 결제 정보는 내 PC에 암호화되어 보관됩니다.";
        }
      }
      if (lockGateDetail) {
        const backoff = lockState?.backoffRemainingSecs ?? 0;
        lockGateDetail.textContent = backoff > 0
          ? `연속 오입력으로 잠시 잠겼습니다. 약 ${backoff}초 뒤에 다시 시도해 주세요.`
          : "금고 암호 또는 복구 키로 열 수 있습니다. 암호는 Windows 안전 입력창에서 입력합니다.";
      }

      if (enrollLockBtn) enrollLockBtn.hidden = !uninitialized;
      if (lockNowBtn) lockNowBtn.hidden = !unlocked;
      if (lockGate) lockGate.hidden = !locked;
      if (unlockWindowsHelloBtn) {
        unlockWindowsHelloBtn.hidden = !(locked && lockState?.hasWindowsHello === true);
      }
      form.hidden = locked;
      if (backupSection) backupSection.hidden = locked;
      if (itemsSection) itemsSection.hidden = locked;
      syncVaultViewContainers();
      syncRailNavAvailability(locked);
    }

    function openAncestorDetails(node) {
      let cur = node?.parentNode || null;
      while (cur) {
        if (cur.tagName === "DETAILS") cur.open = true;
        cur = cur.parentNode;
      }
    }

    function scrollToVaultAnchor(hash) {
      if (!hash.startsWith("#vault-") || !HASH_TO_VIEW[hash] || lockState?.state === "locked") return;
      const target = doc.getElementById(hash.slice(1));
      if (!target) return;
      openAncestorDetails(target);
      target.scrollIntoView?.({ block: "start" });
    }

    function syncVaultViewContainers() {
      if (typeof doc.querySelectorAll !== "function") return;
      const locked = lockState?.state === "locked";
      const views = Array.from(doc.querySelectorAll(".vault-view[data-vault-view]"));
      for (const view of views) {
        view.hidden = locked || view.getAttribute("data-vault-view") !== activeView;
      }
    }

    function selectVaultView(viewId, { hashTarget = "", lazyLoad = true } = {}) {
      const nextView = viewId || "passwords";
      if (nextView !== activeView) {
        clearTotp();
      }
      activeView = nextView;
      syncVaultViewContainers();
      syncActiveRailLink();
      if (hashTarget) scrollToVaultAnchor(hashTarget);
      if (lazyLoad && lockState?.state !== "locked") {
        void refreshPortabilityForView(activeView);
      }
    }

    function syncRailNavAvailability(locked) {
      const railSections = typeof doc.getElementById === "function" ? doc.getElementById("vault-rail-sections") : null;
      const links = typeof doc.querySelectorAll === "function"
        ? Array.from(doc.querySelectorAll("#vault-rail-sections a[href^='#']"))
        : Array.from(railSections?.children || []);
      for (const link of links) {
        if (!link || typeof link.getAttribute !== "function") continue;
        const requiresUnlock = link.getAttribute("data-vault-requires-unlock") === "true";
        if (!requiresUnlock) continue;
        if (locked) {
          link.setAttribute("aria-disabled", "true");
          link.setAttribute("tabindex", "-1");
        } else {
          link.removeAttribute?.("aria-disabled");
          link.removeAttribute?.("tabindex");
        }
      }
      syncActiveRailLink();
    }

    function syncActiveRailLink() {
      const railSections = typeof doc.getElementById === "function" ? doc.getElementById("vault-rail-sections") : null;
      const links = typeof doc.querySelectorAll === "function"
        ? Array.from(doc.querySelectorAll("#vault-rail-sections a[href^='#']"))
        : Array.from(railSections?.children || []);
      if (links.length === 0) return;
      const rawHash = String(win.location?.hash || "");
      const locked = lockState?.state === "locked";
      const mappedView = HASH_TO_VIEW[rawHash] || "";
      const matched =
        links.find((a) => a.getAttribute?.("href") === rawHash && !(locked && a.getAttribute?.("aria-disabled") === "true")) ||
        (mappedView
          ? links.find((a) => a.getAttribute?.("data-vault-view") === mappedView && !(locked && a.getAttribute?.("aria-disabled") === "true"))
          : null);
      const active =
        matched ||
        links.find((a) => a.getAttribute?.("data-vault-view") === activeView && !(locked && a.getAttribute?.("aria-disabled") === "true")) ||
        links.find((a) => !(locked && a.getAttribute?.("aria-disabled") === "true")) ||
        links[0];
      for (const link of links) {
        const isCurrent = link === active;
        if (typeof link.className === "string") {
          const baseCls = link.className.replace(/\bis-selected\b/g, "").trim();
          link.className = isCurrent ? `${baseCls} is-selected`.trim() : baseCls;
        }
        if (isCurrent) link.setAttribute("aria-current", "location");
        else link.removeAttribute?.("aria-current");
      }
    }

    function render() {
      clearTotp();
      totpRows.clear();
      list.replaceChildren();
      const locked = lockState?.state === "locked";
      const q = searchQuery.trim().toLowerCase();
      const visibleEntries = names
        .map((name, index) => ({ name, index }))
        .filter((entry) => !q || entry.name.toLowerCase().includes(q));
      empty.hidden = locked || !loaded || names.length > 0;
      if (searchEmpty) searchEmpty.hidden = locked || !loaded || names.length === 0 || visibleEntries.length > 0;
      if (addDisclosure && loaded && names.length === 0 && !locked) {
        /** @type {any} */ (addDisclosure).open = true;
      }
      if (locked) return;
      for (const { name, index } of visibleEntries) {
        const totp = totpNames.has(name);
        const row = doc.createElement("li");
        row.className = "vault-row";
        row.setAttribute("data-vault-kind", totp ? "totp" : "secret");
        const label = doc.createElement("strong");
        label.textContent = name;
        const summary = doc.createElement("div");
        summary.className = "vault-row-label";
        summary.append(label);
        if (totp) {
          const type = doc.createElement("span");
          type.className = "vault-row-type";
          type.textContent = "인증 코드";
          summary.append(type);
        }
        const actions = doc.createElement("div");
        actions.className = "vault-row-actions";
        row.append(summary, actions);
        list.append(row);
        if (confirming === name) {
          const question = doc.createElement("span");
          question.textContent = "이 항목을 삭제할까요?";
          const keep = button("취소", name, "cancel_delete", () => {
            confirming = null;
            render();
          });
          const confirm = button("삭제 확인", name, "confirm_delete", () => run(totp ? "delete_totp" : "delete", name), "danger");
          actions.append(question, keep, confirm);
          keep.focus();
        } else {
          const more = doc.createElement("details");
          more.className = "vault-row-more";
          const moreSummary = doc.createElement("summary");
          moreSummary.textContent = "⋯";
          moreSummary.setAttribute("aria-label", name + " 더보기");
          const moreMenu = doc.createElement("div");
          moreMenu.className = "vault-row-more-menu";
          more.append(moreSummary, moreMenu);
          if (totp) {
            const display = doc.createElement("code");
            display.id = `vault-totp-code-${index}`;
            display.className = "vault-totp-code";
            display.hidden = true;
            const toggle = button("코드 보기", name, "show_totp", () => {
              if (revealed?.name === name) return clearTotp();
              if (!doc.hidden) return run("show_totp", name);
            });
            toggle.setAttribute("aria-controls", display.id);
            toggle.setAttribute("aria-expanded", "false");
            summary.append(display);
            totpRows.set(name, { display, toggle });
            const fillTotpBtn = doc.createElement("button");
            fillTotpBtn.type = "button";
            fillTotpBtn.className = "ui-button ui-button--outline";
            fillTotpBtn.textContent = "현재 탭에 입력";
            fillTotpBtn.setAttribute("aria-label", name + " 현재 탭에 입력");
            fillTotpBtn.setAttribute("data-action", "fill-focused-totp");
            fillTotpBtn.setAttribute("data-vault-action", "fill_focused_totp");
            fillTotpBtn.addEventListener("click", (event) => {
              if (busy || backupReview || lockState?.state === "locked" || !explicitAction(event, win.navigator.userActivation)) return;
              if (portabilityCtrl && typeof portabilityCtrl.fillFocusedTotpByName === "function") {
                return portabilityCtrl.fillFocusedTotpByName(name, event);
              }
              announce("먼저 '자동완성 사이트 연결'에서 웹사이트 주소를 연결해 주세요.", true);
            });
            moreMenu.append(
              button("코드 복사", name, "copy_totp", () => run("copy_totp", name)),
              button("설정 키 교체", name, "replace_totp", () => run("replace_totp", name)),
            );
            actions.append(toggle, fillTotpBtn);
          } else {
            actions.append(button("복사", name, "copy", () => run("copy", name)));
            moreMenu.append(button("값 바꾸기", name, "replace", () => run("replace", name)));
          }
          moreMenu.append(button("삭제", name, "delete", () => {
            confirming = name;
            render();
          }));
          actions.append(more);
        }
      }
    }

    function renderControls() {
      const locked = lockState?.state === "locked";
      const blocked = busy || Boolean(backupReview) || locked;
      for (const control of [...form.querySelectorAll("button, input"), retry, ...list.querySelectorAll("button")]) {
        /** @type {any} */ (control).disabled = blocked;
      }
      /** @type {any} */ (saveBackup).disabled = blocked || !loaded || names.length === 0;
      /** @type {any} */ (restoreBackup).disabled = blocked;
      backupPanel.hidden = locked || !backupReview;
      /** @type {any} */ (backupConfirm).disabled = busy || !backupReview || locked;
      /** @type {any} */ (backupCancel).disabled = busy || !backupReview || locked;
      const preview = backupReview ? BACKUP[backupReview] : null;
      backupTitle.textContent = preview?.title || "";
      backupDetail.textContent = preview?.detail || "";
      backupConfirm.textContent = preview?.confirm || "";

      if (enrollLockBtn) /** @type {any} */ (enrollLockBtn).disabled = busy || Boolean(backupReview);
      if (lockNowBtn) /** @type {any} */ (lockNowBtn).disabled = false;
      const gateDisabled = busy;
      if (unlockWindowsHelloBtn) /** @type {any} */ (unlockWindowsHelloBtn).disabled = gateDisabled;
      if (unlockPasswordBtn) /** @type {any} */ (unlockPasswordBtn).disabled = gateDisabled;
      if (unlockRecoveryBtn) /** @type {any} */ (unlockRecoveryBtn).disabled = gateDisabled;
      if (resetPasswordBtn) /** @type {any} */ (resetPasswordBtn).disabled = gateDisabled;
    }

    function isFocusUsable(node) {
      if (!node || typeof node.focus !== "function") return false;
      if (node.disabled === true || node.hidden === true) return false;
      if (typeof node.getAttribute === "function" && node.getAttribute("aria-disabled") === "true") return false;
      if (node.isConnected === false) return false;
      let cur = node;
      while (cur) {
        if (cur.hidden === true) return false;
        cur = cur.parentNode;
      }
      return true;
    }

    function firstUsableFocus(candidates) {
      for (const node of candidates) {
        if (isFocusUsable(node)) return node;
      }
      return null;
    }

    function getRailLinks() {
      const railSections = typeof doc.getElementById === "function" ? doc.getElementById("vault-rail-sections") : null;
      return typeof doc.querySelectorAll === "function"
        ? Array.from(doc.querySelectorAll("#vault-rail-sections a[href^='#']"))
        : Array.from(railSections?.children || []);
    }

    function restoreFocusForLockTransition(prevState, nextState, prevActive) {
      if (nextState === "locked") {
        const lostOrLocked =
          !prevActive ||
          !isFocusUsable(prevActive) ||
          prevActive.getAttribute?.("data-vault-requires-unlock") === "true";
        if (!lostOrLocked) return;
        const unlockTarget = firstUsableFocus([unlockWindowsHelloBtn, unlockPasswordBtn, unlockRecoveryBtn]);
        if (unlockTarget) {
          unlockTarget.focus();
        } else if (lockGate && !lockGate.hidden && typeof lockGate.focus === "function") {
          lockGate.setAttribute?.("tabindex", "-1");
          lockGate.focus();
        }
        return;
      }
      if (prevState === "locked" && nextState === "unlocked") {
        const curActive = doc.activeElement || prevActive;
        const stillInGate = Boolean(lockGate && curActive && (curActive === lockGate || curActive.parentNode === lockGate));
        if (!curActive || !isFocusUsable(curActive) || stillInGate) {
          const links = getRailLinks();
          const preferredLink =
            links.find((l) => l.getAttribute?.("aria-current") === "location" && isFocusUsable(l)) ||
            links.find((l) => isFocusUsable(l));
          const fallback = firstUsableFocus([preferredLink, lockNowBtn, input]);
          fallback?.focus?.();
        }
      }
    }

    function applyLockSnapshot(snapshot) {
      const prevState = lockState?.state ?? null;
      const prevActive = doc.activeElement ?? null;
      lockState = snapshot;
      portabilityCtrl?.syncLockState?.(snapshot);
      if (snapshot.state === "locked") {
        enterLockedView();
      } else if (snapshot.state === "unlocked") {
        scheduleLockPoll();
        if (vaultPortabilitySection) vaultPortabilitySection.hidden = false;
      } else {
        clearLockPoll();
        if (vaultPortabilitySection) vaultPortabilitySection.hidden = false;
      }
      renderLockUi();
      renderControls();
      restoreFocusForLockTransition(prevState, snapshot.state, prevActive);
      return prevState;
    }

    async function refreshLockStatus({ autoLoad = false, silent = false } = {}) {
      if (leaving) return;
      const generationAtStart = viewGeneration;
      try {
        const reply = await request({ action: "lock_status" });
        // Ignore a stale unlocked poll if `lock_now` advanced `viewGeneration` while in-flight.
        if (leaving || (generationAtStart !== viewGeneration && reply.lock.state !== "locked")) return;
        const prevState = applyLockSnapshot(reply.lock);
        if (reply.lock.state === "locked") {
          if (prevState === "unlocked") {
            announce("Vault가 잠겼습니다. 항목을 보려면 잠금을 해제해 주세요.");
          }
          return;
        }
        if (autoLoad || (prevState === "locked" && !loaded)) {
          await run("list");
          await refreshPortabilityForView(activeView);
          if (!leaving) scrollToVaultAnchor(String(win.location?.hash || ""));
        }
      } catch (error) {
        if (!silent) {
          announce(error instanceof Error ? error.message : "Vault 잠금 상태를 확인하지 못했습니다.", true);
        }
      }
    }

    async function runLockAction(action) {
      if (leaving) return;
      if (action === "lock_now") {
        enterLockedView();
        renderControls();
        try {
          const reply = await request({ action: "lock_now" });
          if (leaving) return;
          applyLockSnapshot(reply.lock);
          announce("Vault를 잠갔습니다.");
        } catch (error) {
          announce(error instanceof Error ? error.message : "Vault를 잠그지 못했습니다.", true);
        }
        return;
      }

      if (busy) return;
      busy = true;
      backupReview = null;
      clearTotp();
      renderControls();
      announce(lockWaiting[action] || "");
      let nextLoad = false;
      try {
        const reply = await request({ action });
        if (leaving) return;
        applyLockSnapshot(reply.lock);
        if (reply.cancelled) {
          announce("작업을 취소했습니다.");
        } else {
          announce(lockSuccess[action] || "");
          if (reply.lock.state === "unlocked") {
            nextLoad = true;
          }
        }
      } catch (error) {
        announce(error instanceof Error ? error.message : "Vault 잠금 요청에 실패했습니다.", true);
        busy = false;
        renderControls();
        await refreshLockStatus({ silent: true });
        return;
      }
      busy = false;
      renderControls();
      if (nextLoad) {
        await run("list");
        await refreshPortabilityForView(activeView);
        if (!leaving) scrollToVaultAnchor(String(win.location?.hash || ""));
      }
    }

    async function run(action, name) {
      if (leaving || busy || lockState?.state === "locked") return;
      busy = true;
      const requestGen = viewGeneration;
      const backup = BACKUP[action];
      const revealToggle = action === "show_totp" ? totpRows.get(name)?.toggle : null;
      const restoreRevealFocus = revealToggle && doc.activeElement === revealToggle;
      if (action !== "copy" && action !== "copy_totp") clearTotp();
      const version = revealVersion;
      backupReview = null;
      renderControls();
      announce(backup?.waiting || (action === "list" ? "목록을 불러오는 중입니다." :
        action === "add_totp" || action === "replace_totp" ? "Windows 입력창에서 인증 코드 설정 키를 입력해 주세요." :
        action === "add" || action === "replace" ? "Windows 입력창에서 값을 입력해 주세요." : ""));
      let lockedDuringRequest = false;
      try {
        const reply = await request({ action, name });
        if (requestGen !== viewGeneration || lockState?.state === "locked") {
          return;
        }
        const redraw = !loaded || backup || confirming !== null || action === "list" ||
          names.length !== reply.names.length || names.some((item, index) => item !== reply.names[index]) ||
          totpNames.size !== reply.totpNames.length || reply.totpNames.some((item) => !totpNames.has(item));
        loaded = true;
        names = reply.names;
        totpNames = new Set(reply.totpNames);
        retry.hidden = true;
        confirming = null;
        if (["add", "generate", "add_totp"].includes(action) && !reply.cancelled) /** @type {any} */ (input).value = "";
        if (redraw) render();
        if (backup) announce(reply.cancelled ? backup.cancelled : backup.complete(reply));
        else announce(reply.cancelled ? "입력을 취소했습니다." : (success[action] || ""));
        if (action === "show_totp" && !reply.cancelled) revealTotp(name, reply, version, requestGen);
      } catch (error) {
        if (requestGen !== viewGeneration) {
          return;
        }
        const message = error instanceof Error ? error.message : "Vault 요청에 실패했습니다.";
        if (message.includes("잠겨")) {
          lockedDuringRequest = true;
        } else if (action === "list") {
          retry.hidden = false;
        }
        announce(message, true);
      } finally {
        busy = false;
        renderControls();
        if (requestGen === viewGeneration && lockState?.state !== "locked") {
          if (backup) backupOrigin(action).focus();
          if (restoreRevealFocus && version === revealVersion && !doc.hidden) revealToggle.focus();
        }
      }
      if (lockedDuringRequest) {
        await refreshLockStatus({ silent: true });
      }
    }

    function backupOrigin(action) {
      return action === "export_backup" && !/** @type {any} */ (saveBackup).disabled ? saveBackup : restoreBackup;
    }

    function prepareBackup(action, event) {
      if (busy || backupReview || lockState?.state === "locked" || !explicitAction(event, win.navigator.userActivation)) return;
      if (action === "export_backup" && (!loaded || names.length === 0)) return;
      clearTotp();
      backupReview = action;
      if (confirming !== null) {
        confirming = null;
        render();
      }
      announce("");
      renderControls();
      if (action === "restore_backup") backupCancel.focus();
      else backupConfirm.focus();
    }

    form.addEventListener("submit", (event) => {
      event.preventDefault();
      if (busy || backupReview || lockState?.state === "locked" || !explicitAction(event, win.navigator.userActivation)) return;
      const name = /** @type {any} */ (input).value.trim();
      if (!name || Array.from(name).length > 80 || /[\u0000-\u001f\u007f-\u009f]/.test(name)) {
        announce("항목 이름은 제어 문자 없이 1~80자로 적어 주세요.", true);
        input.focus();
        return;
      }
      const submitter = /** @type {any} */ (event).submitter?.id;
      const action = submitter === "vault-add-totp" ? "add_totp" : submitter === "vault-generate" ? "generate" : "add";
      return run(action, name);
    });
    retry.addEventListener("click", () => {
      if (!backupReview && lockState?.state !== "locked") return run("list");
    });
    saveBackup.addEventListener("click", (event) => prepareBackup("export_backup", event));
    restoreBackup.addEventListener("click", (event) => prepareBackup("restore_backup", event));
    backupCancel.addEventListener("click", (event) => {
      if (busy || !backupReview || !explicitAction(event, win.navigator.userActivation)) return;
      const action = backupReview;
      backupReview = null;
      renderControls();
      announce(BACKUP[action].cancelled);
      backupOrigin(action).focus();
    });
    backupConfirm.addEventListener("click", (event) => {
      if (busy || !backupReview || lockState?.state === "locked" || !explicitAction(event, win.navigator.userActivation)) return;
      return run(backupReview);
    });

    if (enrollLockBtn) {
      enrollLockBtn.addEventListener("click", (event) => {
        if (busy || backupReview || !explicitAction(event, win.navigator.userActivation)) return;
        return runLockAction("enroll_lock");
      });
    }
    if (lockNowBtn) {
      lockNowBtn.addEventListener("click", (event) => {
        if (!explicitAction(event, win.navigator.userActivation)) return;
        return runLockAction("lock_now");
      });
    }
    if (unlockWindowsHelloBtn) {
      unlockWindowsHelloBtn.addEventListener("click", (event) => {
        if (busy || !explicitAction(event, win.navigator.userActivation)) return;
        return runLockAction("unlock_windows_hello");
      });
    }
    if (unlockPasswordBtn) {
      unlockPasswordBtn.addEventListener("click", (event) => {
        if (busy || !explicitAction(event, win.navigator.userActivation)) return;
        return runLockAction("unlock_password");
      });
    }
    if (unlockRecoveryBtn) {
      unlockRecoveryBtn.addEventListener("click", (event) => {
        if (busy || !explicitAction(event, win.navigator.userActivation)) return;
        return runLockAction("unlock_recovery");
      });
    }
    if (resetPasswordBtn) {
      resetPasswordBtn.addEventListener("click", (event) => {
        if (busy || !explicitAction(event, win.navigator.userActivation)) return;
        return runLockAction("reset_master_password");
      });
    }

    doc.addEventListener("visibilitychange", () => {
      if (doc.hidden) {
        clearTotp();
        clearLockPoll();
      } else if (!busy) {
        void refreshLockStatus({ silent: true });
      }
    });
    win.addEventListener("pagehide", () => {
      clearTotp();
      clearLockPoll();
    });
    if (searchInput && typeof searchInput.addEventListener === "function") {
      searchInput.addEventListener("input", () => {
        searchQuery = String(/** @type {any} */ (searchInput).value || "");
        render();
      });
    }
    const railSectionsEl = typeof doc.getElementById === "function" ? doc.getElementById("vault-rail-sections") : null;
    if (railSectionsEl && typeof railSectionsEl.addEventListener === "function") {
      railSectionsEl.addEventListener("click", (event) => {
        const target = /** @type {any} */ (event?.target);
        const link = typeof target?.closest === "function" ? target.closest("a[href^='#']") : target;
        if (!link || typeof link.getAttribute !== "function") return;
        if (link.getAttribute("aria-disabled") === "true") {
          event.preventDefault?.();
          announce("금고가 잠겨 있어 먼저 잠금을 해제해야 이 섹션으로 이동할 수 있습니다.", true);
          return;
        }
        const href = link.getAttribute("href");
        const viewId = link.getAttribute("data-vault-view") || (href ? HASH_TO_VIEW[href] : "") || "";
        if (viewId) {
          event.preventDefault?.();
          if (href) {
            try { win.history?.replaceState?.(null, "", href); } catch { if (win.location) win.location.hash = href; }
          }
          selectVaultView(viewId, { hashTarget: href || "" });
          return;
        }
        if (href && win.location) {
          win.setTimeout?.(() => syncActiveRailLink(), 0);
        }
      });
    }
    vaultPortabilitySection = doc.getElementById("vault-portability-section");
    const portabilityApi = /** @type {any} */ (win).NaruVaultPortability;
    if (
      vaultPortabilitySection &&
      portabilityApi &&
      typeof portabilityApi.createVaultPortabilityController === "function" &&
      typeof win.naruApi?.vault === "function"
    ) {
      vaultPortabilitySection.hidden = false;
      portabilityCtrl = portabilityApi.createVaultPortabilityController({
        win,
        doc,
        vaultRequest: (payload) => {
          if (leaving) return Promise.reject(new Error("금고 화면을 닫았습니다."));
          return win.naruApi.vault(payload);
        },
        paymentPolicyRequest:
          typeof win.naruApi?.paymentPolicy === "function"
            ? (payload) => {
                if (leaving) return Promise.reject(new Error("금고 화면을 닫았습니다."));
                return win.naruApi.paymentPolicy(payload);
              }
            : undefined,
        controlsContainer: doc.getElementById("vault-portability-controls"),
        healthToolsContainer: doc.getElementById("vault-health-tools"),
        originsToolsContainer: doc.getElementById("vault-origins-tools"),
        importToolsContainer: doc.getElementById("vault-import-tools"),
        passphraseToolsContainer: doc.getElementById("vault-passphrase-tools"),
        securityToolsContainer: doc.getElementById("vault-security-tools"),
        backupInspectToolsContainer: doc.getElementById("vault-backup-inspect-tools"),
        helloContainer: doc.getElementById("vault-hello-container"),
        backupHeaderContainer: doc.getElementById("vault-backup-header-container"),
        healthContainer: doc.getElementById("vault-health-container"),
        originsContainer: doc.getElementById("vault-origins-container"),
        passkeysContainer: doc.getElementById("vault-passkeys-container"),
        syncContainer: doc.getElementById("vault-sync-container"),
        importPreviewContainer: doc.getElementById("vault-import-preview-container"),
        identityContainer: doc.getElementById("vault-identity-container"),
        paymentPolicyContainer: doc.getElementById("vault-payment-policy-container"),
        statusElement: doc.getElementById("vault-portability-status"),
        onLockSnapshot: (/** @type {any} */ snapshot) => {
          if (leaving) return;
          try {
            applyLockSnapshot(validateLockSnapshot(snapshot));
          } catch {
            // Partial lock payloads are handled safely without disrupting existing state.
          }
        },
        onVaultChanged: () => {
          if (lockState && lockState.state !== "locked") {
            void run("list");
          }
        },
      });
    }

    let portabilityRefreshPromise = null;
    let portabilityRefreshPending = false;

    const FORBIDDEN_SAVE_PROMPT_KEYS = new Set(["password", "secret", "value", "pass", "pwd", "token"]);

    function applySavePromptFromHash() {
      const rawHash = String(win.location?.hash || "");
      if (!rawHash.startsWith("#save-prompt=")) return false;
      selectVaultView("passwords", { lazyLoad: false });
      if (addDisclosure) /** @type {any} */ (addDisclosure).open = true;
      const encoded = rawHash.slice("#save-prompt=".length);
      try {
        const cleanUrl = String(win.location?.pathname || "") + String(win.location?.search || "");
        win.history?.replaceState?.(null, "", cleanUrl || "vault.html");
      } catch { /* ignore history API absence in unit harnesses */ }
      const params = new URLSearchParams(encoded);
      for (const k of params.keys()) {
        if (FORBIDDEN_SAVE_PROMPT_KEYS.has(k.toLowerCase())) {
          announce("보안 정책상 URL에서 비밀번호 평문을 받지 않습니다. Windows 보안 창에서 직접 입력해 주세요.", true);
          return false;
        }
      }
      const mode = params.get("mode") === "replace" ? "replace" : "add";
      const rawOrigin = String(params.get("origin") || "").replace(/[\u0000-\u001f\u007f-\u009f]/g, "").trim();
      let rawEntry = String(params.get("entry") || "").replace(/[\u0000-\u001f\u007f-\u009f]/g, "").trim();
      if (!rawEntry && rawOrigin) {
        try { rawEntry = new URL(rawOrigin).hostname; } catch { rawEntry = rawOrigin; }
      }
      const rawUser = String(params.get("username") || "").replace(/[\u0000-\u001f\u007f-\u009f]/g, "").trim();
      const entryName = Array.from(rawEntry).slice(0, 80).join("");
      if (entryName) {
        /** @type {any} */ (input).value = entryName;
        if (!doc.hidden && typeof input.focus === "function" && lockState?.state !== "locked") {
          input.focus();
        }
      }
      const label = rawOrigin || entryName || "선택한 사이트";
      const userNote = rawUser ? ` (사용자: ${rawUser})` : "";
      const modeNote = mode === "replace"
        ? `'${label}'${userNote} 비밀번호 업데이트 제안: 아래 목록에서 '교체'를 누르거나 항목 이름을 확인한 뒤 Windows 보안 창에서 새 비밀번호를 입력하세요.`
        : `'${label}'${userNote} 새 로그인 저장 제안: 위 항목 이름을 확인하고 '항목 추가'를 누른 뒤 Windows 보안 창에서 비밀번호를 입력하세요.`;
      announce(modeNote);
      return true;
    }

    win.addEventListener?.("hashchange", () => {
      if (leaving) return;
      const rawHash = String(win.location?.hash || "");
      const mapped = HASH_TO_VIEW[rawHash];
      if (mapped) selectVaultView(mapped, { hashTarget: rawHash });
      else syncActiveRailLink();
      applySavePromptFromHash();
    });

    async function refreshPortabilityForView(viewId) {
      if (leaving || !portabilityCtrl || lockState?.state === "locked") return;
      if (viewId === "passwords") {
        await portabilityCtrl.refreshOrigins?.();
        loadedPortabilityViews.add("passwords");
        return;
      }
      if (loadedPortabilityViews.has(viewId)) return;
      loadedPortabilityViews.add(viewId);
      if (viewId === "passkeys") {
        await portabilityCtrl.refreshPasskeys?.();
        await portabilityCtrl.refreshWebAuthnStatus?.();
      } else if (viewId === "cards") {
        await portabilityCtrl.refreshPaymentPolicy?.();
        await portabilityCtrl.refreshCardSecretStatus?.();
        await portabilityCtrl.refreshIdentities?.();
      } else if (viewId === "sync") {
        await portabilityCtrl.refreshServerSyncStatus?.();
      }
    }

    async function refreshPortabilitySections() {
      if (portabilityRefreshPromise) {
        portabilityRefreshPending = true;
        return portabilityRefreshPromise;
      }
      portabilityRefreshPromise = (async () => {
        do {
          portabilityRefreshPending = false;
          await portabilityCtrl?.refreshOrigins?.();
          await portabilityCtrl?.refreshPaymentPolicy?.();
          await portabilityCtrl?.refreshPasskeys?.();
          await portabilityCtrl?.refreshIdentities?.();
          await portabilityCtrl?.refreshWebAuthnStatus?.();
          await portabilityCtrl?.refreshServerSyncStatus?.();
          await portabilityCtrl?.refreshCardSecretStatus?.();
        } while (portabilityRefreshPending);
      })();
      try {
        return await portabilityRefreshPromise;
      } finally {
        portabilityRefreshPromise = null;
      }
    }

    const initialHash = String(win.location?.hash || "");
    if (HASH_TO_VIEW[initialHash]) {
      activeView = HASH_TO_VIEW[initialHash];
    }
    syncVaultViewContainers();
    applySavePromptFromHash();
    void refreshLockStatus({ autoLoad: true });
    return () => {
      if (leaving) return;
      leaving = true;
      enterLockedView();
      renderControls();
    };
  }

  if (typeof module === "object" && module.exports) module.exports = { createRequest, explicitAction, start };
  else start(window);
})();
