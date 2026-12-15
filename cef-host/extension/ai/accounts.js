import { button, h, option, reconcile, setText } from "./dom.js";
import { BYOK_PROVIDERS, LOCAL_PROVIDERS, PROVIDERS, SUBSCRIPTION_PROVIDERS, providerName, str } from "./shared.js";
import { busy, providerInfo } from "./state.js";

// ---- accounts ------------------------------------------------------------------------

function statusTextFor(info, fallbackDisconnected = "연결되지 않음") {
  if (!info) return "연결 상태 확인 전";
  const connected = info.connected === true;
  const isByokOrLocal = BYOK_PROVIDERS.includes(info.provider) || LOCAL_PROVIDERS.includes(info.provider);
  const connectedLabel = isByokOrLocal
    ? (info.verified === true ? "연결 확인됨" : "설정 저장됨 (미확인)")
    : "연결됨";
  const label = connected
    ? connectedLabel + (info.account ? ` · ${info.account}` : "")
    : info.available === true
      ? fallbackDisconnected
      : "현재 사용할 수 없음";
  return label + (info.detail ? `\n${info.detail}` : "");
}

function parseModelList(raw) {
  return String(raw || "")
    .split(/[,\n\r]+/)
    .map((s) => s.trim())
    .filter(Boolean);
}

function accounts(doc, ctrl, { settings = false } = {}) {
  const errors = new Map();
  const pending = new Set();
  let disposed = false;
  let snapshot;
  function errorLine(provider) {
    const el = h(doc, "p", { cls: "settings-row-error", attrs: { role: "alert", "data-role": `account-error-${provider}` } });
    el.hidden = true;
    errors.set(provider, el);
    return el;
  }
  function showError(provider, message) {
    const el = errors.get(provider);
    setText(el, message);
    el.hidden = !message;
  }
  async function send(command, failure) {
    if (!settings) return ctrl.send(command);
    const provider = command.provider || "login";
    if (disposed || pending.has(provider)) return;
    pending.add(provider);
    showError(provider, "");
    if (command.type === "ai_connect") showError("login", "");
    if (snapshot) view.render(snapshot);
    let ok = false;
    try { ok = (await ctrl.send(command))?.ok === true; }
    catch { /* Command and transport errors can contain submitted input. */ }
    if (disposed) return;
    pending.delete(provider);
    if (!ok) showError(provider, failure);
    if (snapshot) view.render(snapshot);
  }
  const name = (provider) => settings && provider === "local-openai" ? "로컬 모델" : providerName(provider);
  // 1. Subscription accounts (ChatGPT · Claude CLI)
  const subRows = SUBSCRIPTION_PROVIDERS.map((provider) => {
    const status = h(doc, "p", { cls: "account-status", attrs: { "data-role": `status-${provider}` } });
    const connect = button(doc, "연결", () => send({ type: "ai_connect", provider }, "로그인을 시작하지 못했습니다."), "small-button", `connect-${provider}`);
    connect.setAttribute("aria-label", `${providerName(provider)} 구독 로그인`);
    const disconnect = button(doc, "연결 해제", () => send({ type: "ai_disconnect", provider }, "연결을 해제하지 못했습니다."), "small-button", `disconnect-${provider}`);
    disconnect.setAttribute("aria-label", `${providerName(provider)} 연결 해제`);
    const info = h(doc, "div", { cls: "ui-settings-row-info" }, [h(doc, "strong", { cls: "ui-settings-row-title", text: providerName(provider) }), status]);
    if (settings) info.appendChild(errorLine(provider));
    const el = h(doc, "article", { cls: "account-row ui-settings-row" }, [info, h(doc, "div", { cls: "row-actions ui-settings-row-ctrl" }, [connect, disconnect])]);
    return { kind: "subscription", provider, el, status, connect, disconnect };
  });
  const loginText = h(doc, "p", { text: "외부 로그인 화면에서 인증을 완료해 주세요. 완료될 때까지 기다리는 중입니다." });
  const loginUrl = h(doc, "code", { cls: "login-url", attrs: { "data-role": "login-url" } });
  const cancelLogin = button(doc, settings ? "취소" : "로그인 취소", () => send({ type: "ai_cancel_login" }, "로그인을 취소하지 못했습니다."), "small-button", "cancel-login");
  const login = h(doc, "div", { cls: "login-box", attrs: { "data-role": "login" } },
    settings ? [cancelLogin] : [loginText, loginUrl, cancelLogin]);

  // 2. Commercial API keys (OpenAI Platform · Anthropic · Gemini)
  const byokPlaceholders = {
    "openai-api": { key: "OpenAI API 키 (sk-...)", models: "gpt-5.4, o4-mini (선택)" },
    "anthropic-api": { key: "Anthropic API 키 (sk-ant-...)", models: "claude-opus-4-6 (선택)" },
    "gemini-api": { key: "Gemini API 키 (AIza...)", models: "gemini-2.5-pro (선택)" },
  };
  const byokRows = BYOK_PROVIDERS.map((provider) => {
    const ph = byokPlaceholders[provider] || { key: "API 키", models: "추가 모델 ID (쉼표 구분)" };
    const status = h(doc, "p", { cls: "account-status", attrs: { "data-role": `status-${provider}` } });
    const keyInput = h(doc, "input", {
      cls: "ui-input",
      attrs: {
        type: "password",
        autocomplete: "off",
        spellcheck: "false",
        placeholder: settings ? "API 키" : ph.key,
        "aria-label": `${providerName(provider)} API 키`,
        "data-role": `byok-key-${provider}`,
      },
    });
    const modelsInput = h(doc, "input", {
      cls: "ui-input",
      attrs: {
        type: "text",
        autocomplete: "off",
        spellcheck: "false",
        placeholder: settings ? "모델 ID" : ph.models,
        "aria-label": `${providerName(provider)} ${settings ? "모델 ID" : "추가 모델 ID"}`,
        "data-role": `byok-models-${provider}`,
      },
    });
    const saveBtn = button(doc, "저장", () => {
      const api_key = str(keyInput.value).trim();
      const models = parseModelList(modelsInput.value);
      keyInput.value = "";
      return send({ type: "ai_byok_save", provider, api_key, models, replace_models: true }, "API 키 또는 모델 ID를 저장하지 못했습니다.");
    }, "small-button", `byok-save-${provider}`);
    const testLabel = "연결 테스트";
    const testBtn = button(doc, testLabel, () => send({ type: "ai_byok_test", provider }, "연결 테스트에 실패했습니다."), "small-button", `byok-test-${provider}`);
    const disconnect = button(doc, "연결 해제", () => send({ type: "ai_disconnect", provider }, "연결을 해제하지 못했습니다."), "small-button", `disconnect-${provider}`);
    disconnect.setAttribute("aria-label", `${providerName(provider)} 키 삭제`);
    const el = h(doc, "article", { cls: "account-byok-row", attrs: { "data-role": `account-card-${provider}` } }, [
      h(doc, "div", { cls: "account-byok-head" }, [h(doc, "strong", { text: providerName(provider) }), status]),
      h(doc, "div", { cls: "account-byok-fields" }, [keyInput, modelsInput]),
      h(doc, "div", { cls: "account-byok-actions" }, [saveBtn, testBtn, disconnect]),
    ]);
    if (settings) el.appendChild(errorLine(provider));
    return {
      kind: "byok",
      provider,
      el,
      status,
      keyInput,
      modelsInput,
      saveBtn,
      testBtn,
      testLabel,
      disconnect,
      lastSyncedModels: null,
    };
  });

  // 3. Local OpenAI-compatible loopback runtimes (Ollama · LM Studio · llama.cpp)
  const localRows = LOCAL_PROVIDERS.map((provider) => {
    const status = h(doc, "p", { cls: "account-status", attrs: { "data-role": `status-${provider}` } });
    const urlInput = h(doc, "input", {
      cls: "ui-input",
      attrs: {
        type: "url",
        autocomplete: "off",
        spellcheck: "false",
        placeholder: settings ? "서버 주소" : "http://127.0.0.1:11434",
        "aria-label": settings ? "서버 주소" : "로컬 LLM 루프백 주소",
        "data-role": `byok-url-${provider}`,
      },
    });
    const modelsInput = h(doc, "input", {
      cls: "ui-input",
      attrs: {
        type: "text",
        autocomplete: "off",
        spellcheck: "false",
        placeholder: settings ? "모델 ID" : "llama3.2 (쉼표로 여러 모델 구분)",
        "aria-label": settings ? "로컬 모델 ID" : "로컬 모델 이름",
        "data-role": `byok-models-${provider}`,
      },
    });
    const keyInput = h(doc, "input", {
      cls: "ui-input",
      attrs: {
        type: "password",
        autocomplete: "off",
        spellcheck: "false",
        placeholder: settings ? "API 키" : "선택 토큰 (비워 두어도 됨)",
        "aria-label": settings ? "로컬 모델 API 키 (선택)" : "로컬 LLM 선택 토큰",
        "data-role": `byok-key-${provider}`,
      },
    });
    const saveBtn = button(doc, "저장", () => {
      const base_url = str(urlInput.value).trim();
      const models = parseModelList(modelsInput.value);
      const api_key = str(keyInput.value).trim();
      keyInput.value = "";
      return send({ type: "ai_byok_save", provider, api_key, base_url, models, replace_models: true }, "서버 주소, 모델 ID 또는 API 키를 저장하지 못했습니다.");
    }, "small-button", `byok-save-${provider}`);
    const testLabel = settings ? "연결 테스트" : "연결 테스트 · 모델 조회";
    const testBtn = button(doc, testLabel, () => send({ type: "ai_byok_test", provider }, "연결 테스트에 실패했습니다."), "small-button", `byok-test-${provider}`);
    const disconnect = button(doc, "연결 해제", () => send({ type: "ai_disconnect", provider }, "연결을 해제하지 못했습니다."), "small-button", `disconnect-${provider}`);
    const el = h(doc, "article", { cls: "account-byok-row", attrs: { "data-role": `account-card-${provider}` } }, [
      h(doc, "div", { cls: "account-byok-head" }, [h(doc, "strong", { text: name(provider) }), status]),
      h(doc, "div", { cls: "account-byok-fields" }, [urlInput, modelsInput, keyInput]),
      h(doc, "div", { cls: "account-byok-actions" }, [saveBtn, testBtn, disconnect]),
    ]);
    if (settings) el.appendChild(errorLine(provider));
    return {
      kind: "local",
      provider,
      el,
      status,
      urlInput,
      modelsInput,
      keyInput,
      saveBtn,
      testBtn,
      testLabel,
      disconnect,
      lastSyncedModels: null,
    };
  });

  const byokDisclosure = h(doc, "details", { cls: "account-group account-group--disclosure", attrs: { "data-role": "account-group-byok" } }, [
    h(doc, "summary", { cls: "account-group-summary", text: "내 API 키로 연결 (OpenAI · Anthropic · Gemini)" }),
    h(doc, "div", { cls: "account-group-body" }, [
      h(doc, "p", { cls: "account-group-hint", text: "입력한 키는 이 PC에 암호화되어 보관되며 공식 서버로만 전송됩니다." }),
      ...byokRows.map((row) => row.el),
    ]),
  ]);
  byokDisclosure.open = false;
  let byokAutoExpanded = false;

  const localDisclosure = h(doc, "details", { cls: "account-group account-group--disclosure", attrs: { "data-role": "account-group-local" } }, [
    h(doc, "summary", { cls: "account-group-summary", text: "로컬 모델 (Ollama · LM Studio · llama.cpp)" }),
    h(doc, "div", { cls: "account-group-body" }, [
      h(doc, "p", { cls: "account-group-hint", text: "이 PC에서 실행 중인 로컬 주소(localhost)만 연결할 수 있습니다." }),
      ...localRows.map((row) => row.el),
    ]),
  ]);
  localDisclosure.open = false;
  let localAutoExpanded = false;

  const groups = settings ? {
    "subscription-providers": h(doc, "div", { cls: "ui-settings-card" }, [...subRows.map((row) => row.el), login, errorLine("login")]),
    "api-providers": h(doc, "div", { cls: "account-group-body" }, byokRows.map((row) => row.el)),
    "local-provider": h(doc, "div", { cls: "account-group-body" }, localRows.map((row) => row.el)),
  } : null;
  const el = groups ? h(doc, "div", { cls: "accounts" }, Object.values(groups)) : h(doc, "div", { cls: "accounts" }, [
    h(doc, "section", { cls: "account-group ui-settings-group", attrs: { "data-role": "account-group-subscription" } }, [
      h(doc, "h3", { cls: "account-group-head ui-settings-group-label", text: "구독 계정 연결" }),
      h(doc, "div", { cls: "ui-settings-card" }, subRows.map((row) => row.el)),
      login,
    ]),
    byokDisclosure,
    localDisclosure,
  ]);

  function status(info, absent) {
    if (!settings) return statusTextFor(info, absent);
    if (!info?.connected) return statusTextFor(info && { ...info, account: null, detail: "" }, absent);
    const detail = str(info.detail);
    // Test results from the host describe the outcome without including response bodies or keys.
    if (/^연결 테스트 성공(?: · 로컬 모델 \d+개 감지됨)?$/.test(detail)) {
      return info.verified === true ? `연결 확인됨 · ${detail}` : detail;
    }
    if (detail.startsWith("인증이 거부되었습니다")) return "인증이 거부되었습니다.";
    if (/^(연결 테스트 (실패|응답 시간)|요청 한도 초과|엔드포인트에 연결하지 못했습니다|모델 목록 응답|Gemini 모델 목록 응답|연결 테스트용|응답 본문을 읽지 못했습니다|AI 요청 시간이 초과되었습니다)/.test(detail)) return "연결 테스트에 실패했습니다.";
    const isByokOrLocal = BYOK_PROVIDERS.includes(info.provider) || LOCAL_PROVIDERS.includes(info.provider);
    if (isByokOrLocal) return info.verified === true ? "연결 확인됨" : "설정 저장됨 (미확인)";
    return "연결됨";
  }
  const view = {
    el, groups,
    render(next) {
      if (disposed) return;
      const { ai } = next;
      if (settings && snapshot?.ai.login_busy && !ai.login_busy) {
        showError("login", ai.error && ai.error !== "로그인 취소를 처리하고 있습니다." ? "로그인을 완료하지 못했습니다." : "");
      }
      snapshot = next;
      const isBusy = busy(ai);
      for (const row of subRows) {
        const info = providerInfo(ai, row.provider);
        const connected = !!info && info.connected === true;
        setText(row.status, status(info, "연결되지 않음"));
        row.connect.hidden = connected;
        row.connect.disabled = !info || info.available !== true || isBusy || pending.size > 0;
        row.disconnect.hidden = !connected;
        row.disconnect.disabled = isBusy || pending.has(row.provider);
      }
      let byokConnected = false;
      for (const row of byokRows) {
        const info = providerInfo(ai, row.provider);
        const connected = !!info && info.connected === true;
        if (connected) byokConnected = true;
        const rowTesting = !!info && info.testing === true;
        const rowBusy = isBusy || rowTesting || pending.has(row.provider);
        const syncedModels = Array.isArray(info?.custom_models) ? info.custom_models.join(", ") : "";
        if (syncedModels !== row.lastSyncedModels && doc.activeElement !== row.modelsInput) {
          row.modelsInput.value = syncedModels;
          row.lastSyncedModels = syncedModels;
        }
        setText(row.status, status(info, "API 키 미설정"));
        row.keyInput.disabled = rowBusy;
        row.modelsInput.disabled = rowBusy;
        row.saveBtn.disabled = rowBusy;
        row.testBtn.hidden = !connected;
        row.testBtn.disabled = rowBusy;
        setText(row.testBtn, rowTesting ? "테스트 중..." : row.testLabel);
        row.disconnect.hidden = !connected;
        row.disconnect.disabled = rowBusy;
      }
      let localConnected = false;
      for (const row of localRows) {
        const info = providerInfo(ai, row.provider);
        const connected = !!info && info.connected === true;
        if (connected) localConnected = true;
        const rowTesting = !!info && info.testing === true;
        const rowBusy = isBusy || rowTesting || pending.has(row.provider);
        const syncedModels = Array.isArray(info?.custom_models) ? info.custom_models.join(", ") : "";
        if (syncedModels !== row.lastSyncedModels && doc.activeElement !== row.modelsInput) {
          row.modelsInput.value = syncedModels;
          row.lastSyncedModels = syncedModels;
        }
        setText(row.status, status(info, "설정되지 않음"));
        if (connected && info.account && doc.activeElement !== row.urlInput && !row.urlInput.value) {
          row.urlInput.value = info.account;
        }
        row.urlInput.disabled = rowBusy;
        row.modelsInput.disabled = rowBusy;
        row.keyInput.disabled = rowBusy;
        row.saveBtn.disabled = rowBusy;
        row.testBtn.hidden = !connected;
        row.testBtn.disabled = rowBusy;
        setText(row.testBtn, rowTesting ? "테스트 중..." : row.testLabel);
        row.disconnect.hidden = !connected;
        row.disconnect.disabled = rowBusy;
      }
      if (byokConnected) {
        if (!byokAutoExpanded) {
          byokDisclosure.open = true;
          byokAutoExpanded = true;
        }
      } else {
        byokAutoExpanded = false;
      }
      if (localConnected) {
        if (!localAutoExpanded) {
          localDisclosure.open = true;
          localAutoExpanded = true;
        }
      } else {
        localAutoExpanded = false;
      }
      login.hidden = !ai.login_busy;
      if (!settings) {
        setText(loginUrl, ai.login_url || "");
        loginUrl.hidden = !ai.login_url;
      }
      cancelLogin.disabled = !ai.login_busy || pending.has("login");
    },
    dispose() {
      disposed = true;
      snapshot = undefined;
      for (const row of [...byokRows, ...localRows]) row.keyInput.value = "";
    },
  };
  return view;
}

// ---- provider / model ----------------------------------------------------------------

function modelPicker(doc, ctrl) {
  const providerSelect = h(doc, "select", { attrs: { "aria-label": "서비스", "data-role": "provider" } },
    PROVIDERS.map((provider) => option(doc, provider, providerName(provider))));
  const modelSelect = h(doc, "select", { attrs: { "aria-label": "모델", "data-role": "model" } });
  let modelKey = null;
  providerSelect.addEventListener("change", () => {
    const { ai } = ctrl.snapshot();
    if (providerSelect.value !== ai.provider && !busy(ai)) {
      ctrl.send({ type: "ai_select", provider: providerSelect.value, model: "" });
    } else providerSelect.value = ai.provider;
  });
  modelSelect.addEventListener("change", () => {
    const { ai } = ctrl.snapshot();
    if (!busy(ai) && ai.models.some((item) => item.id === modelSelect.value)) {
      ctrl.send({ type: "ai_select", provider: ai.provider, model: modelSelect.value });
    } else modelSelect.value = ai.model;
  });
  const el = h(doc, "div", { cls: "model-picker" }, [providerSelect, modelSelect]);
  return {
    el,
    render({ ai }) {
      providerSelect.value = ai.provider;
      providerSelect.disabled = busy(ai);
      const missing = ai.model && !ai.models.some((item) => item.id === ai.model) ? ai.model : "";
      const key = JSON.stringify([missing, ...ai.models.map((item) => [item.id, str(item.name, item.id)])]);
      if (key !== modelKey) {
        const options = ai.models.map((item) => option(doc, item.id, str(item.name, item.id)));
        if (missing) options.unshift(option(doc, missing, `${missing} · 사용 불가`));
        if (!options.length) options.push(option(doc, "", "사용 가능한 모델 없음"));
        reconcile(modelSelect, options);
        modelKey = key;
      }
      modelSelect.value = ai.model;
      modelSelect.disabled = busy(ai) || ai.models.length === 0;
    },
  };
}

export { accounts, modelPicker };
