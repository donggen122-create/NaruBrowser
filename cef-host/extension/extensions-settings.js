// MV3 external Chrome extensions management component for Naru Settings (extensions section).
// Communicates strictly with POST /v1/extensions (RestrictedPage::Settings).
// Builds all DOM via createElement + textContent (zero HTML sinks).
(function (root) {
  "use strict";
  const r = /** @type {any} */ (root);

  /**
   * @template {keyof HTMLElementTagNameMap} Tag
   * @param {Document} doc
   * @param {Tag} tag
   * @param {any} [opts]
   * @param {any[]} [children]
   */
  function el(doc, tag, opts, children) {
    const node = doc.createElement(tag);
    if (opts && opts.cls) node.className = opts.cls;
    if (opts && opts.text !== undefined) node.textContent = String(opts.text);
    if (opts && opts.attrs) {
      for (const [k, v] of Object.entries(opts.attrs)) {
        if (v !== undefined && v !== null) node.setAttribute(k, String(v));
      }
    }
    if (opts && opts.on) {
      for (const [ev, fn] of Object.entries(opts.on)) {
        if (typeof fn === "function") node.addEventListener(ev, fn);
      }
    }
    if (Array.isArray(children)) {
      for (const child of children) {
        if (child) node.appendChild(child);
      }
    }
    return node;
  }

  /** @param {any} parent @param {any[]} nodes */
  function setChildren(parent, nodes) {
    const valid = nodes.filter(Boolean);
    if (typeof parent.replaceChildren === "function") {
      parent.replaceChildren(...valid);
      return;
    }
    while (parent.children && parent.children.length > 0) {
      parent.removeChild(parent.children[parent.children.length - 1]);
    }
    for (const node of valid) {
      parent.appendChild(node);
    }
  }

  /** @param {Document} doc @param {any} env @param {{ showTitle?: boolean }} [options] */
  function create(doc, env, options = {}) {
    const showTitle = options.showTitle !== false;
    const transport =
      typeof env.api?.extensions === "function"
        ? (payload) => env.api.extensions(payload)
        : typeof env.naruApi?.extensions === "function"
          ? (payload) => env.naruApi.extensions(payload)
          : typeof env.win?.naruApi?.extensions === "function"
            ? (payload) => env.win.naruApi.extensions(payload)
            : null;

    const status = el(doc, "p", { cls: "settings-note", attrs: { role: "status", "data-role": "extensions-status" } });
    const shortcutUnsupported = "이 확장은 기본 팝업이 없어 나루에서 실행 단축키를 지원하지 않습니다.";
    const cwsInput = el(doc, "input", {
      cls: "ui-input",
      attrs: {
        type: "text",
        placeholder: "Chrome 웹 스토어 URL 또는 32자 확장 ID",
        "aria-label": "Chrome 웹 스토어 확장 ID 또는 URL",
        "data-role": "ext-cws-input",
      },
    });
    const installCwsBtn = el(doc, "button", {
      cls: "ui-button ui-button--solid",
      text: "웹 스토어에서 설치",
      attrs: { type: "button", "data-role": "ext-install-cws" },
    });
    const pathInput = el(doc, "input", {
      cls: "ui-input",
      attrs: {
        type: "text",
        placeholder: "압축 해제된 MV3 폴더 또는 .crx 파일 경로 (예: C:\\Extensions\\my-ext.crx)",
        "aria-label": "MV3 확장 폴더 또는 CRX 파일 경로",
        "data-role": "ext-unpacked-path",
      },
    });
    const addBtn = el(doc, "button", {
      cls: "ui-button",
      text: "로컬 폴더 / .crx 추가",
      attrs: { type: "button", "data-role": "ext-add-unpacked" },
    });
    const cwsBtn = el(doc, "button", {
      cls: "ui-button",
      text: "Chrome 웹 스토어 열기",
      attrs: { type: "button", "data-role": "ext-open-cws" },
    });
    const listWrap = el(doc, "div", { cls: "ext-list", attrs: { "data-role": "ext-list" } });

    const pathDisclosure = el(doc, "details", { cls: "ui-disclosure", attrs: { "data-role": "ext-dev-disclosure" } }, [
      el(doc, "summary", { text: "개발자 모드 · 로컬 폴더 / .crx 설치" }),
      el(doc, "div", { cls: "ui-disclosure-body" }, [
        el(doc, "div", { cls: "row-actions" }, [pathInput, addBtn]),
      ]),
    ]);

    const container = el(doc, "div", { cls: "ext-settings-panel", attrs: { "data-role": "extensions-panel" } }, [
      showTitle ? el(doc, "h3", { cls: "settings-sub-title", text: "확장 프로그램" }) : null,
      el(doc, "p", {
        cls: "muted",
        text: "Chrome 웹 스토어나 파일로 확장 프로그램을 설치합니다.",
      }),
      el(doc, "div", { cls: "row-actions" }, [cwsInput, installCwsBtn, cwsBtn]),
      pathDisclosure,
      status,
      listWrap,
    ]);

    let cwsUrl = "https://chromewebstore.google.com/";
    let busy = false;

    /** @param {Extract<import("./types/naru-api.d.ts").ExtensionsReply, {ok: true}>} res */
    function renderState(res) {
      if (typeof res.cws_url === "string" && /^https:\/\//i.test(res.cws_url)) cwsUrl = res.cws_url;
      const items = Array.isArray(res.extensions) ? res.extensions : [];
      if (items.length === 0) {
        status.textContent = "등록된 외부 MV3 확장 프로그램이 없습니다.";
        setChildren(listWrap, []);
        return;
      }
      status.textContent = `등록된 외부 확장: ${items.length}개${res.restart_required_note ? " · " + res.restart_required_note : ""}`;
      const cards = items.map((item) => {
        const srcLabel = item.source === "cws" ? "웹 스토어" : item.source === "crx_file" ? "CRX 파일" : "로컬 폴더";
        const title = el(doc, "strong", { text: `${item.name || "확장"} (${item.version || "1.0"})` });
        const meta = el(doc, "span", {
          cls: "muted",
          text: `[${srcLabel}] ID: ${item.id}${item.popup_path ? " · 팝업: " + item.popup_path : ""}`,
        });
        const enableBtn = el(doc, "button", {
          cls: "ui-button",
          text: item.enabled ? "비활성화" : "활성화",
          attrs: { type: "button", "data-role": "ext-toggle-enable", "data-ext-id": item.id },
          on: {
            click: () => void runOp({ action: "set_enabled", id: item.id, enabled: !item.enabled }),
          },
        });
        const pinBtn = el(doc, "button", {
          cls: "ui-button",
          text: item.pinned ? "툴바 고정 해제" : "툴바에 고정",
          attrs: { type: "button", "data-role": "ext-toggle-pin", "data-ext-id": item.id },
          on: {
            click: () => void runOp({ action: "set_pinned", id: item.id, pinned: !item.pinned }),
          },
        });
        const updateBtn =
          item.source === "cws"
            ? el(doc, "button", {
                cls: "ui-button",
                text: "업데이트 확인",
                attrs: { type: "button", "data-role": "ext-update-cws", "data-ext-id": item.id },
                on: {
                  click: () => void runOp({ action: "update_cws", id: item.id }),
                },
              })
            : null;
        const supportsShortcut = item.supports_action_shortcut === true;
        const previousShortcut = item.user_shortcut || "";
        const shortcutError = el(doc, "p", { cls: "settings-row-error", attrs: { role: "alert", "data-role": "ext-shortcut-error" } });
        shortcutError.hidden = true;
        const shortcutInput = el(doc, "input", {
          cls: "ui-input",
          attrs: {
            type: "text",
            value: supportsShortcut ? previousShortcut : "",
            placeholder: "단축키 (예: Alt+Shift+E)",
            "aria-label": `${item.name} 실행 단축키`,
            "data-command": "_execute_action",
            "data-role": "ext-shortcut-input",
            "data-ext-id": item.id,
          },
        });
        const saveKeyBtn = el(doc, "button", {
          cls: "ui-button",
          text: "단축키 저장",
          attrs: { type: "button", "data-role": "ext-save-shortcut", "data-ext-id": item.id },
          on: {
            async click() {
              if (!supportsShortcut || saveKeyBtn.disabled || busy) return;
              shortcutError.hidden = true;
              shortcutInput.disabled = saveKeyBtn.disabled = true;
              const saved = await runOp({ action: "set_shortcut", id: item.id, shortcut: shortcutInput.value }, (reply) => {
                const message = reply.error;
                const conflict = reply.status === 409 && (!message || /^[a-z_]+$/.test(message));
                shortcutError.textContent = message === "unsupported_action" ? shortcutUnsupported
                  : conflict ? "이미 사용 중인 단축키입니다." : message || "실행 단축키를 저장하지 못했습니다.";
                shortcutError.hidden = false;
              });
              if (!saved && !env.signal?.aborted) {
                shortcutInput.value = previousShortcut;
                shortcutInput.disabled = saveKeyBtn.disabled = false;
              }
            },
          },
        });
        shortcutInput.disabled = saveKeyBtn.disabled = !supportsShortcut;
        const removeBtn = el(doc, "button", {
          cls: "ui-button",
          text: "제거",
          attrs: { type: "button", "data-role": "ext-remove", "data-ext-id": item.id },
          on: {
            click: () => void runOp({ action: "remove", id: item.id }),
          },
        });
        return el(doc, "div", { cls: "ui-card", attrs: { "data-ext-id": item.id } }, [
          el(doc, "div", { cls: "ui-card-body ext-card-body" }, [
            el(doc, "div", { cls: "row-actions" }, [title, meta]),
            item.description ? el(doc, "p", { cls: "muted", text: item.description }) : null,
            el(doc, "div", { cls: "row-actions" }, [enableBtn, pinBtn, updateBtn, shortcutInput, saveKeyBtn, removeBtn]),
            supportsShortcut ? null : el(doc, "p", { cls: "settings-note", text: shortcutUnsupported }),
            shortcutError,
          ]),
        ]);
      });
      setChildren(listWrap, cards);
    }

    /**
     * @param {Record<string, unknown>} payload
     * @param {(reply: {error?: string, status?: number}) => void} [onError]
     */
    async function runOp(payload, onError = (reply) => { status.textContent = reply.error || "확장 프로그램 요청을 처리하지 못했습니다."; }) {
      if (env.signal?.aborted || busy) return false;
      if (!transport) {
        onError({ error: "확장 프로그램 설정에 연결하지 못했습니다." });
        return false;
      }
      busy = true;
      try {
        const res = await transport(payload);
        if (env.signal?.aborted) return false;
        if (res?.ok === true && Array.isArray(res.extensions)) {
          renderState(res);
          return true;
        }
        onError(res || {});
        return false;
      } catch {
        if (!env.signal?.aborted) onError({ error: "확장 프로그램 작업 중 통신 오류가 발생했습니다." });
        return false;
      } finally {
        busy = false;
      }
    }

    installCwsBtn.addEventListener("click", () => {
      if (!transport || busy) return;
      const idOrUrl = String(cwsInput.value || "").trim();
      if (!idOrUrl) {
        status.textContent = "Chrome 웹 스토어 URL 또는 32자 확장 ID를 입력해 주세요.";
        return;
      }
      status.textContent = "Chrome 웹 스토어에서 패키지 확인 중...";
      void runOp({ action: "install_cws", id_or_url: idOrUrl }).then((ok) => {
        if (ok) cwsInput.value = "";
      });
    });

    addBtn.addEventListener("click", () => {
      const pathVal = String(pathInput.value || "").trim();
      if (!pathVal) {
        status.textContent = "추가할 MV3 확장 프로그램 폴더 또는 .crx 파일 경로를 입력해 주세요.";
        return;
      }
      const action = /\.crx$/i.test(pathVal) ? "install_crx_file" : "add_unpacked";
      void runOp({ action, path: pathVal }).then((ok) => {
        if (ok) pathInput.value = "";
      });
    });

    cwsBtn.addEventListener("click", () => {
      if (!env.signal?.aborted) env.win?.open?.(cwsUrl, "_blank", "noopener");
    });

    return {
      el: container,
      load: () => void runOp({ action: "list" }),
    };
  }

  r.NaruExtensionsSettings = { create };
  if (typeof module === "object" && module.exports) module.exports = { create };
})(/** @type {typeof globalThis} */ (typeof globalThis !== "undefined" ? globalThis : this));
