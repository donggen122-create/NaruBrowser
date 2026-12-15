// Extracted Settings panel for Adblock.
// Classic script + CommonJS compatible, pure-DOM only (zero HTML sinks).
(function (root) {
  "use strict";

  function defaultH(doc, tag, opts = {}, children = []) {
    const node = doc.createElement(tag);
    if (opts.cls) node.className = opts.cls;
    if (opts.text !== undefined) node.textContent = String(opts.text);
    if (opts.attrs) {
      for (const [k, v] of Object.entries(opts.attrs)) {
        if (v !== undefined && v !== null) node.setAttribute(k, String(v));
      }
    }
    if (opts.on) {
      for (const [ev, fn] of Object.entries(opts.on)) node.addEventListener(ev, fn);
    }
    for (const child of children) if (child) node.appendChild(child);
    return node;
  }

  function createAdblockPanel(doc, env, deps) {
    const h = (deps && deps.h) || defaultH;
    const transport = typeof env.api?.adblock === "function" ? (p) => env.api.adblock(p) : null;
    const setChildren = (parent, nodes) => {
      const valid = nodes.filter(Boolean);
      if (typeof parent.replaceChildren === "function") {
        parent.replaceChildren(...valid);
        return;
      }
      while (parent.children && parent.children.length > 0) {
        parent.removeChild(parent.children[parent.children.length - 1]);
      }
      for (const n of valid) parent.appendChild(n);
    };
    const enableCheck = h(doc, "input", { cls: "ui-switch", attrs: { type: "checkbox", "aria-label": "웹페이지 광고와 추적기 차단", "data-role": "adblock-enabled" } });
    const subListWrap = h(doc, "div", { cls: "adblock-sub-list", attrs: { "data-role": "adblock-subscriptions" } });
    const subNameInput = h(doc, "input", {
      cls: "ui-input",
      attrs: { type: "text", placeholder: "구독 이름 (예: 커스텀 필터)", "data-role": "adblock-sub-name" },
    });
    const subUrlInput = h(doc, "input", {
      cls: "ui-input",
      attrs: { type: "url", placeholder: "HTTPS EasyList URL (https://...)", "data-role": "adblock-sub-url" },
    });
    const addSubBtn = h(doc, "button", {
      cls: "ui-button",
      text: "구독 추가",
      attrs: { type: "button", "data-role": "adblock-add-sub" },
    });
    const refreshSubsBtn = h(doc, "button", {
      cls: "ui-button",
      text: "구독 목록 지금 업데이트",
      attrs: { type: "button", "data-role": "adblock-refresh-subs" },
    });
    const rulesInput = h(doc, "textarea", {
      cls: "ui-input",
      attrs: { rows: "4", placeholder: "사용자 필터 규칙 (줄바꿈 구분, 예: ||tracker.example^)", "data-role": "adblock-custom-rules" },
    });
    const saveBtn = h(doc, "button", {
      cls: "ui-button",
      text: "차단 규칙 저장",
      attrs: { type: "button", "data-role": "adblock-save-rules" },
    });
    const status = h(doc, "p", { cls: "settings-note", attrs: { role: "status", "data-role": "adblock-status" } });
    const rulesDisclosure = h(doc, "details", {
      cls: "ui-disclosure",
      attrs: { "data-role": "adblock-rules-disclosure" },
    }, [
      h(doc, "summary", { text: "필터 구독 및 사용자 규칙" }),
      h(doc, "div", { cls: "ui-disclosure-body" }, [
        subListWrap,
        h(doc, "div", { cls: "row-actions" }, [subNameInput, subUrlInput, addSubBtn, refreshSubsBtn]),
        rulesInput,
        h(doc, "div", { cls: "row-actions" }, [saveBtn]),
      ]),
    ]);
    const card = h(doc, "div", { cls: "ui-settings-group", attrs: { "data-role": "adblock-panel" } }, [
      h(doc, "h3", { cls: "ui-settings-group-label", text: "광고 · 추적 차단" }),
      h(doc, "div", { cls: "ui-settings-card" }, [
        h(doc, "div", { cls: "ui-settings-row" }, [
          h(doc, "div", { cls: "ui-settings-row-info" }, [
            h(doc, "span", { cls: "ui-settings-row-title", text: "광고와 추적기 차단" }),
            status,
          ]),
          h(doc, "div", { cls: "ui-settings-row-ctrl" }, [enableCheck]),
        ]),
      ]),
      rulesDisclosure,
    ]);
    let busy = false;
    const runAdblockOp = async (payload) => {
      if (!transport || busy) return null;
      busy = true;
      try {
        const res = await transport(payload);
        paint(res);
        return res;
      } catch (err) {
        status.textContent = (err && err.message) || "광고 차단 작업 중 통신 오류가 발생했습니다.";
        return null;
      } finally {
        busy = false;
      }
    };
    const renderSubs = (subs) => {
      if (!Array.isArray(subs) || subs.length === 0) {
        setChildren(subListWrap, []);
        return;
      }
      const rows = subs.map((sub) => {
        const cb = h(doc, "input", {
          attrs: {
            type: "checkbox",
            "data-role": "adblock-sub-toggle",
            "data-sub-id": sub.id,
            ...(sub.enabled ? { checked: "checked" } : {}),
          },
        });
        cb.checked = Boolean(sub.enabled);
        cb.addEventListener("change", async () => {
          const prev = !cb.checked;
          const res = await runAdblockOp({ action: "set_subscription_enabled", id: sub.id, enabled: Boolean(cb.checked) });
          if (!res || !res.ok) cb.checked = prev;
        });
        const metaText = sub.last_error
          ? `${sub.name} (오류: ${sub.last_error})`
          : `${sub.name} (${Number(sub.rule_count || 0)}개 규칙)`;
        const label = h(doc, "label", { cls: "appearance-theme" }, [cb, h(doc, "span", { text: metaText })]);
        const delBtn = !sub.builtin
          ? h(doc, "button", {
              cls: "ui-button",
              text: "삭제",
              attrs: { type: "button", "data-role": "adblock-sub-remove", "data-sub-id": sub.id },
            })
          : null;
        if (delBtn) {
          delBtn.addEventListener("click", async () => {
            await runAdblockOp({ action: "remove_subscription", id: sub.id });
          });
        }
        return h(doc, "div", { cls: "row-actions", attrs: { "data-sub-id": sub.id } }, [label, delBtn].filter(Boolean));
      });
      setChildren(subListWrap, rows);
    };
    const paint = (res) => {
      if (!res || !res.ok) {
        status.textContent = (res && res.error) || "광고 차단 상태를 불러오지 못했습니다.";
        return;
      }
      enableCheck.checked = Boolean(res.enabled);
      rulesInput.value = Array.isArray(res.custom_rules) ? res.custom_rules.join("\n") : "";
      renderSubs(res.subscriptions);
      const subRules = Number(res.subscription_rule_count || 0);
      status.textContent = `${res.enabled ? "활성" : "비활성"} · 누적 차단 ${Number(res.blocked_count || 0)}건 · 기본 규칙 ${Number(res.builtin_rule_count || 0)}개 · 구독 규칙 ${subRules}개`;
    };
    enableCheck.addEventListener("change", async () => {
      const prev = !enableCheck.checked;
      const res = await runAdblockOp({ action: "set_enabled", enabled: Boolean(enableCheck.checked) });
      if (!res || !res.ok) enableCheck.checked = prev;
    });
    addSubBtn.addEventListener("click", async () => {
      if (!transport || busy) return;
      const name = String(subNameInput.value || "").trim();
      const url = String(subUrlInput.value || "").trim();
      if (!name || !url) {
        status.textContent = "구독 이름과 https:// URL을 모두 입력해 주세요.";
        return;
      }
      const res = await runAdblockOp({ action: "add_subscription", name, url });
      if (res && res.ok) {
        subNameInput.value = "";
        subUrlInput.value = "";
      }
    });
    refreshSubsBtn.addEventListener("click", async () => {
      if (!transport || busy) return;
      status.textContent = "필터 구독 목록을 업데이트하는 중...";
      await runAdblockOp({ action: "refresh_subscriptions" });
    });
    saveBtn.addEventListener("click", async () => {
      await runAdblockOp({ action: "set_custom_rules", rules_text: String(rulesInput.value || "") });
    });
    return {
      el: card,
      load: () => { void runAdblockOp({ action: "get" }); },
    };
  }

  function createFilterEditor(doc, { run }) {
    const h = (tag, options, children) => defaultH(doc, tag, options, children);
    const input = (tag, label, attrs) => h(tag, {
      cls: "ui-input", attrs: { "aria-label": label, ...attrs },
    });
    const button = (label, onClick, ariaLabel = label) => {
      const el = h("button", { cls: "ui-button", text: label, attrs: { type: "button", "aria-label": ariaLabel } });
      el.addEventListener("click", (event) => {
        if (event.isTrusted && !el.disabled) return onClick();
      });
      return el;
    };
    const field = (label, control) => h("label", { cls: "settings-card-body" }, [h("span", { text: label }), control]);
    const name = input("input", "이름", { type: "text" });
    const url = input("input", "URL", { type: "url" });
    const rules = input("textarea", "필터 규칙", { rows: "4" });
    const list = h("div", { cls: "adblock-sub-list" });
    const add = button("추가", async () => {
      if (await run({ action: "add_subscription", name: name.value.trim(), url: url.value.trim() })) {
        name.value = "";
        url.value = "";
      }
    });
    const refresh = button("업데이트", () => run({ action: "refresh_subscriptions" }));
    const save = button("저장", () => run({ action: "set_custom_rules", rules_text: rules.value }));
    const el = h("div", { cls: "ui-disclosure-body settings-card-body" }, [
      h("h3", { cls: "settings-content-heading", text: "구독" }),
      list,
      field("이름", name),
      field("URL", url),
      h("div", { cls: "row-actions" }, [add, refresh]),
      h("h3", { cls: "settings-content-heading", text: "사용자 필터" }),
      field("필터 규칙", rules),
      h("div", { cls: "row-actions" }, [save]),
    ]);
    let disabled = true;
    let subscriptionControls = [];
    let savedRules;
    let subscriptionsKey;

    function setDisabled(value) {
      disabled = value;
      for (const control of [name, url, rules, add, refresh, save, ...subscriptionControls]) control.disabled = value;
    }

    function paint(reply, action) {
      const nextRules = reply.custom_rules.join("\n");
      if (savedRules === undefined || rules.value === savedRules || action === "set_custom_rules") rules.value = nextRules;
      savedRules = nextRules;
      const key = JSON.stringify(reply.subscriptions);
      if (key === subscriptionsKey) return;
      subscriptionsKey = key;
      const hadFocus = list.contains(doc.activeElement);
      const focusId = doc.activeElement?.getAttribute("data-sub-focus");
      while (list.children.length) list.removeChild(list.children[0]);
      subscriptionControls = [];
      for (const sub of reply.subscriptions) {
        const id = String(sub.id);
        const label = String(sub.name);
        const toggle = h("input", { attrs: { type: "checkbox", "data-sub-focus": `toggle-${id}` } });
        toggle.checked = sub.enabled;
        toggle.addEventListener("change", async (event) => {
          if (!event.isTrusted || disabled) { toggle.checked = sub.enabled; return; }
          if (!await run({ action: "set_subscription_enabled", id, enabled: toggle.checked })) toggle.checked = sub.enabled;
        });
        subscriptionControls.push(toggle);
        const controls = [h("label", { cls: "appearance-theme" }, [toggle, h("span", { text: label })])];
        if (!sub.builtin) {
          const remove = button("삭제", () => run({ action: "remove_subscription", id }), `${label} 삭제`);
          remove.setAttribute("data-sub-focus", `remove-${id}`);
          subscriptionControls.push(remove);
          controls.push(remove);
        }
        if (sub.last_error) controls.push(h("span", { cls: "settings-row-error", text: String(sub.last_error) }));
        list.appendChild(h("div", { cls: "row-actions" }, controls));
      }
      setDisabled(disabled);
      if (hadFocus) (subscriptionControls.find((control) => control.getAttribute("data-sub-focus") === focusId) || add).focus();
    }

    setDisabled(true);
    return { el, paint, setDisabled };
  }

  const exported = { createAdblockPanel, createFilterEditor };
  /** @type {any} */ (root).NaruSettingsPanels = exported;
  if (typeof module === "object" && module && module.exports) {
    module.exports = exported;
  }
})(typeof globalThis !== "undefined" ? globalThis : this);
