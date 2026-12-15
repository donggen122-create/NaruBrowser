// Wave 2-D renderers. The settings shell supplies the page lifetime and routing.
(function (root) {
  "use strict";

  const globals = /** @type {any} */ (root);
  const library = (name, file) => globals[name] || (typeof require === "function" ? require(file) : null);
  const LAST_USED = { id: "last_used", label: "마지막 사용" };
  const CLIENTS = [
    { id: "generic", label: "일반" }, { id: "claude", label: "Claude" },
    { id: "codex", label: "Codex" }, { id: "cursor", label: "Cursor" },
  ];

  function node(doc, tag, className, text = "") {
    const el = doc.createElement(tag);
    if (className) el.className = className;
    el.textContent = text;
    return el;
  }

  function replyValue(value, type, failure) {
    if (typeof value !== type) throw new Error(failure);
    return value;
  }

  function helpCommand(path) {
    const quotes = "'‘’‚‛";
    const literal = Array.from(path, (ch) => quotes.includes(ch) ? ch + ch : ch).join("");
    return `& '${literal}' --help`;
  }

  function mountPage(route, context, env = /** @type {any} */ ({})) {
    if (context.signal.aborted || !["developers", "mini-popup"].includes(route.pageId)) return;
    const { doc, signal, own, section } = context;
    const { api } = env;
    const win = env.win ?? globals.window;
    const ui = library("NaruSettingsUI", "./settings-ui.js");
    const { ROW_BY_ID, FAQ_ANSWERS, CARD_DESCRIPTIONS } = library("NaruSettingsCatalog", "./settings-catalog.js");
    const append = (parent, tag, cls, text = "") => parent.appendChild(node(doc, tag, cls, text));
    const card = (parent) => append(parent, "div", "ui-settings-card");

    function addRow(parent, id, control) {
      const row = ui.createRow(doc, ROW_BY_ID[id], { control });
      parent.appendChild(row.el);
      return row;
    }

    function disclosure(parent, id, body) {
      const entry = ROW_BY_ID[id];
      const details = ui.createFaq(doc, entry.label, body);
      details.summary.setAttribute("id", entry.mountTarget);
      details.summary.setAttribute("data-testid", entry.testId);
      details.summary.setAttribute("data-settings-row", id);
      parent.appendChild(details.el);
      return details.el;
    }

    async function request(payload, failure) {
      const reply = await api.settingsControls(payload);
      if (reply?.ok !== true) throw new Error(reply?.error || failure);
      return reply;
    }

    function addSwitch(parent, id, onChange) {
      const control = ui.createSwitch(doc, {
        label: ROW_BY_ID[id].label, disabled: true, onChange,
        onError(error) { row.setError(error); },
      });
      const row = addRow(parent, id, control.el);
      own(control.dispose);
      return { row, control, load(value) { control.setValue(value); control.setDisabled(false); } };
    }

    async function developers() {
      const cli = section("naru-cli");
      const settings = card(section("developer-settings"));
      const mcp = section("developer-mcp");
      const faq = section("developer-faq");
      const loadError = "개발자 설정을 불러오지 못했습니다.";
      let command = "";
      let copying = false;
      let timer;

      const cliActions = node(doc, "div", "row-actions");
      const help = append(cliActions, "button", "ui-button ui-button--solid", "사용법 열기");
      help.setAttribute("type", "button");
      const menuButton = append(cliActions, "button", "ui-button ui-button--icon", "⋯");
      menuButton.setAttribute("type", "button");
      menuButton.setAttribute("aria-label", "나루 CLI 메뉴");
      menuButton.disabled = true;
      const feedback = append(cliActions, "span", "settings-copy-feedback");
      feedback.setAttribute("role", "status");
      const cliRow = addRow(cli, "naru-cli", cliActions);
      const terminal = append(cliRow.el, "pre", "settings-cli-terminal", "PS> naru-cli --help");
      terminal.setAttribute("aria-hidden", "true");
      const menu = library("NaruMenu", "./ui-menu.js").create(doc, {
        trigger: menuButton, items: [{ id: "copy", label: "명령 복사" }], placement: "bottom-end",
        async onSelect() {
          if (!command || copying || signal.aborted) return;
          copying = true;
          win.clearTimeout(timer);
          feedback.textContent = "";
          cliRow.setError(null);
          try {
            await win.navigator.clipboard.writeText(command);
            if (signal.aborted) return;
            feedback.textContent = "복사했습니다";
            timer = win.setTimeout(() => { feedback.textContent = ""; }, 2250);
          } catch {
            if (!signal.aborted) cliRow.setError("명령을 복사하지 못했습니다.");
          } finally {
            copying = false;
          }
        },
      });
      menu.mount(cliActions);
      own(menu.dispose);
      own(() => win.clearTimeout(timer));
      menuButton.addEventListener("click", () => { if (!menuButton.disabled) menu.toggle(); });
      help.addEventListener("click", async () => {
        if (signal.aborted || help.disabled) return;
        help.disabled = true;
        cliRow.setError(null);
        try {
          const reply = await env.openPage?.("profile_cli");
          if (reply?.ok !== true) throw new Error();
        } catch {
          if (!signal.aborted) cliRow.setError("CLI 사용법을 열지 못했습니다.");
        } finally {
          if (!signal.aborted) help.disabled = false;
        }
      });

      const save = addSwitch(settings, "save-cli-sessions", async (value) => {
        const failure = "세션 저장 설정을 변경하지 못했습니다.";
        const reply = await request({ op: "set_save_sessions", value }, failure);
        return replyValue(reply.settings?.save_sessions, "boolean", failure);
      });

      const profiles = [LAST_USED];
      const profile = ui.createSelect(doc, {
        label: ROW_BY_ID["default-cli-profile"].label, choices: profiles, value: "", disabled: true,
        async onChange(value) {
          if (signal.aborted || profile.trigger.disabled) return;
          profile.trigger.disabled = true;
          profileRow.setError(null);
          try {
            const reply = await request({ op: "set_default_cli_profile", value }, "기본 프로필을 저장하지 못했습니다.");
            if (!signal.aborted) paintProfile(reply);
          } catch (error) {
            if (!signal.aborted) profileRow.setError(error);
          } finally {
            if (!signal.aborted) profile.trigger.disabled = false;
          }
        },
      });
      own(profile.dispose);
      const profileRow = addRow(settings, "default-cli-profile", profile.el);

      function paintProfile(reply) {
        const id = replyValue(reply.default_cli_profile, "string", loadError);
        if (!Array.isArray(reply.profiles)) throw new Error(loadError);
        const unavailable = id !== LAST_USED.id && reply.default_profile_available === false ? id : null;
        const choices = new Map([[LAST_USED.id, LAST_USED]]);
        for (const member of reply.profiles) {
          const memberId = member?.id;
          if (typeof memberId === "string" && memberId && memberId !== unavailable && !choices.has(memberId) &&
              typeof member.name === "string" && member.name.trim()) {
            choices.set(memberId, { id: memberId, label: member.name });
          }
        }
        profiles.splice(0, profiles.length, ...choices.values());
        const missing = !choices.has(id);
        profile.setValue(missing ? "" : id);
        profileRow.setError(missing ? "지정한 프로필을 찾을 수 없습니다. 기본 프로필을 다시 선택하세요." : null);
      }

      const external = addSwitch(card(mcp), "external-mcp-enabled", async (value) => {
        const failure = "나루 MCP 서버 설정을 저장하지 못했습니다.";
        const reply = await request({ op: "set_external_mcp_enabled", value }, failure);
        return replyValue(reply.external_mcp_enabled, "boolean", failure);
      });
      let client = CLIENTS[0].id;
      let configText = {};
      const configActions = node(doc, "div", "row-actions");
      const configError = node(doc, "span", "settings-row-error");
      configError.setAttribute("role", "alert");
      const clients = ui.createSelect(doc, {
        label: ROW_BY_ID["external-mcp-config"].label, choices: CLIENTS, value: client,
        onChange(value) { client = value; clients.setValue(value); paintConfig(); },
      });
      const config = ui.createCopy(doc, {
        win, label: "구성 복사", text: () => configText[client],
        onError(error) { configError.textContent = error ? "구성을 복사하지 못했습니다." : ""; },
      });
      config.trigger.disabled = true;
      own(clients.dispose);
      own(config.dispose);
      configActions.appendChild(clients.el);
      configActions.appendChild(config.el);
      configActions.appendChild(configError);
      disclosure(mcp, "external-mcp-config", configActions);

      function paintConfig() {
        const available = typeof configText[client] === "string" && Boolean(configText[client].trim());
        config.trigger.disabled = !available;
        configError.textContent = available ? "" : "MCP 구성을 불러오지 못했습니다.";
      }

      for (const id of ["cli-faq", "cli-mcp-faq"]) disclosure(faq, id, FAQ_ANSWERS[id]);

      try {
        const reply = await request({ op: "get_developer_settings" }, loadError);
        if (signal.aborted) return;
        const saveSessions = replyValue(reply.save_sessions, "boolean", loadError);
        const externalMcp = replyValue(reply.external_mcp_enabled, "boolean", loadError);
        paintProfile(reply);
        profile.trigger.disabled = false;
        save.load(saveSessions);
        external.load(externalMcp);

        // The host must supply the installed executable path and verbatim CLI output per client.
        if (typeof reply.cli_path === "string" && reply.cli_path.trim()) command = helpCommand(reply.cli_path);
        menuButton.disabled = !command;
        if (!command) cliRow.setError("나루 CLI 경로를 불러오지 못했습니다.");
        configText = reply.mcp_configs ?? {};
        paintConfig();
      } catch (error) {
        if (!signal.aborted) {
          save.row.setError(error);
          paintConfig();
        }
      }
    }

    async function miniPopup() {
      const id = "mini-popup-options";
      const options = section(id);
      append(options, "p", "settings-note", CARD_DESCRIPTIONS[id]);
      const shortcutCommand = ROW_BY_ID["mini-popup-shortcut"].shortcutCommand;
      let currentEnabled = false;
      /** @type {{ ctrl?: boolean, alt?: boolean, shift?: boolean, code?: string } | null} */
      let currentChord = null;
      /** @type {boolean | undefined} */
      let currentRegistered;
      let miniEpoch = 0;
      let shortcutSeq = 0;
      let appliedSeq = 0;
      const failure = "미니 팝업 설정을 불러오지 못했습니다.";
      const shortcutApi = typeof api === "function" ? Object.assign(
        /** @param {string} method @param {string} path @param {any} [body] */
        async (method, path, body) => {
          const isShortcuts = path === "/v1/shortcuts" && body?.action !== "recording";
          const isMutation = isShortcuts && method !== "GET";
          const callEpoch = isMutation ? ++miniEpoch : miniEpoch;
          const callSeq = isShortcuts ? ++shortcutSeq : 0;
          const reply = await api(method, path, body);
          if (!signal.aborted && isShortcuts && reply?.json?.ok === true) {
            if (callEpoch !== miniEpoch || callSeq < appliedSeq) return reply;
            appliedSeq = callSeq;
            const item = Array.isArray(reply.json.shortcuts)
              ? reply.json.shortcuts.find((/** @type {any} */ entry) => entry?.command === shortcutCommand)
              : null;
            if (item && Object.hasOwn(item, "chord")) {
              currentChord = item.chord || null;
            }
            if (!currentChord || !currentChord.code) {
              currentRegistered = false;
              paintStatus();
            } else if (typeof reply.json.global_hotkey_registered === "boolean") {
              currentRegistered = reply.json.global_hotkey_registered;
              paintStatus();
            } else if (body?.action === "set" || body?.action === "reset_one") {
              const refreshEpoch = ++miniEpoch;
              paintStatus();
              void request({ op: "get_mini_popup" }, failure).then((miniReply) => {
                if (signal.aborted || refreshEpoch !== miniEpoch) return;
                if (Object.hasOwn(miniReply, "chord")) currentChord = miniReply.chord || null;
                if (typeof miniReply.global_hotkey_registered === "boolean") {
                  currentRegistered = miniReply.global_hotkey_registered;
                }
                paintStatus();
              }).catch(() => {});
            } else {
              paintStatus();
            }
          }
          return reply;
        },
        api,
      ) : api;
      const shortcuts = library("NaruShortcutsSettings", "./shortcuts-settings.js");
      const editor = shortcuts.create(doc, { api: shortcutApi, win }, { command: shortcutCommand });
      own(editor.dispose);
      const shortcutRow = Array.from(editor.card.children).find((el) => el.getAttribute?.("data-settings-row") === "mini-popup-shortcut");
      const shortcutInfo = shortcutRow
        ? Array.from(shortcutRow.children).find((el) => el.className?.split(" ").includes("ui-settings-row-info"))
        : null;
      const shortcutStatus = shortcutInfo ? node(doc, "span", "ui-settings-row-desc") : null;
      if (shortcutInfo && shortcutStatus) {
        shortcutStatus.setAttribute("data-role", "mini-popup-shortcut-status");
        shortcutStatus.setAttribute("role", "status");
        shortcutStatus.hidden = true;
        shortcutInfo.appendChild(shortcutStatus);
      }

      function paintStatus() {
        if (!shortcutStatus) return;
        const hasChord = Boolean(currentChord && currentChord.code);
        if (currentEnabled && !hasChord) {
          shortcutStatus.className = "ui-settings-row-desc";
          shortcutStatus.textContent = "단축키를 지정하면 어디서든 미니 팝업을 열 수 있습니다.";
          shortcutStatus.hidden = false;
        } else if (currentEnabled && hasChord && currentRegistered === false) {
          shortcutStatus.className = "settings-row-error";
          shortcutStatus.textContent = "Windows 전역 단축키 등록에 실패했습니다. 다른 키 조합을 선택해 주세요.";
          shortcutStatus.hidden = false;
        } else {
          shortcutStatus.className = "ui-settings-row-desc";
          shortcutStatus.textContent = "";
          shortcutStatus.hidden = true;
        }
      }

      const enabled = addSwitch(card(options), "mini-popup-enabled", async (value) => {
        const failure = "미니 팝업 설정을 저장하지 못했습니다.";
        if (!value) await editor.stopRecording();
        if (signal.aborted) return value;
        const reply = await request({ op: "set_mini_popup_enabled", value }, failure);
        const saved = replyValue(reply.mini_popup_enabled, "boolean", failure);
        env.setAvailable?.("miniPopupEnabled", saved);
        if (!signal.aborted) applyReply(reply, saved, false);
        return saved;
      });
      function paint(value) {
        if (value) {
          if (!editor.el.parentNode) options.appendChild(editor.el);
          void editor.load();
        } else if (editor.el.parentNode) {
          options.removeChild(editor.el);
        }
      }
      function applyReply(reply, value, updateAvailable = true, readVersion = undefined) {
        ++miniEpoch;
        currentEnabled = value;
        if (Object.hasOwn(reply, "chord")) currentChord = reply.chord || null;
        if (typeof reply.global_hotkey_registered === "boolean") currentRegistered = reply.global_hotkey_registered;
        if (updateAvailable) {
          env.setAvailable?.(
            "miniPopupEnabled",
            value,
            readVersion !== undefined ? { ifUnchangedSince: readVersion } : undefined,
          );
        }
        paint(value);
        paintStatus();
      }

      try {
        const miniReadVersion = env.availabilityVersion?.("miniPopupEnabled");
        const reply = await request({ op: "get_mini_popup" }, failure);
        if (signal.aborted) return;
        const value = replyValue(reply.mini_popup_enabled, "boolean", failure);
        enabled.load(value);
        applyReply(reply, value, true, miniReadVersion);
      } catch (error) {
        if (!signal.aborted) enabled.row.setError(error);
      }
    }

    return route.pageId === "developers" ? developers() : miniPopup();
  }

  const exported = Object.freeze({ mountPage });
  if (typeof module === "object" && module.exports) module.exports = exported;
  else globals.NaruSettingsDevelopers = exported;
})(globalThis);
