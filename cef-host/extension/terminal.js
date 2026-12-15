/** @param {any} root */
(function (root) {
  "use strict";

  const r = /** @type {any} */ (root);
  const nodeRequire = typeof require === "function" ? require : null;
  const { h } = r.NaruAiView || (nodeRequire ? nodeRequire("./ai-view.js") : {});

  function createTerminalPage(doc, api, userActivation) {
    const select = h(doc, "select", { cls: "ui-input", attrs: { id: "terminal-project", "data-role": "terminal-project" } });
    const open = h(doc, "button", { cls: "ui-button ui-button--solid", text: "터미널 열기", attrs: { type: "button", "data-role": "terminal-open" } });
    const status = h(doc, "p", { cls: "terminal-status", attrs: { role: "status", "data-role": "terminal-status" } });
    const page = h(doc, "main", { cls: "terminal-page" }, [
      h(doc, "a", { cls: "ui-link", text: "대화로 이동", attrs: { href: "conversation.html" } }),
      h(doc, "h1", { text: "터미널" }),
      h(doc, "p", { cls: "terminal-description", text: "선택한 프로젝트의 작업 폴더에서 Windows PowerShell 창을 엽니다." }),
      h(doc, "section", { cls: "ui-card terminal-controls" }, [
        h(doc, "label", { text: "프로젝트", attrs: { for: "terminal-project" } }),
        select,
        open,
        status,
      ]),
    ]);
    doc.getElementById("app").appendChild(page);

    let projects = [];
    let ready = false;
    let connected = null;
    let opening = false;
    let feedback = "";

    function render() {
      select.disabled = !connected || !ready || !projects.length || opening;
      open.disabled = select.disabled || !projects.some(project => project.id === select.value);
      if (connected === false) status.textContent = "나루에 연결하지 못했습니다. 연결을 다시 시도하는 중입니다.";
      else if (!ready) status.textContent = "프로젝트 목록을 불러오는 중입니다.";
      else if (!projects.length) status.textContent = "대화에서 프로젝트를 만든 뒤 터미널을 열 수 있습니다.";
      else status.textContent = opening ? "터미널을 여는 중입니다." : feedback;
    }

    select.addEventListener("change", () => {
      feedback = "";
      render();
    });
    open.addEventListener("click", async (event) => {
      if (!event.isTrusted || !userActivation() || open.disabled) return;
      opening = true;
      feedback = "";
      render();
      const reply = await api.command({ type: "terminal_open", project_id: select.value });
      feedback = reply.ok ? "Windows PowerShell 창을 열었습니다." : reply.error || "터미널을 열지 못했습니다.";
      opening = false;
      render();
    });

    render();
    return api.subscribe((state) => {
      const workspace = state.ai?.workspace;
      ready = workspace?.ready === true;
      const next = (Array.isArray(workspace?.projects) ? workspace.projects : [])
        .filter(project => typeof project?.id === "string" && project.id)
        .map(({ id, name }) => ({ id, name: typeof name === "string" && name ? name : id }));
      if (JSON.stringify(next) !== JSON.stringify(projects)) {
        const previous = select.value;
        projects = next;
        while (select.children.length) select.removeChild(select.children[0]);
        for (const project of projects) {
          select.appendChild(h(doc, "option", { text: project.name, attrs: { value: project.id } }));
        }
        const preferred = [previous, workspace?.project_id].find(id => projects.some(project => project.id === id));
        select.value = preferred || projects[0]?.id || "";
      }
      render();
    }, (value) => {
      connected = value;
      render();
    });
  }

  if (typeof module === "object" && module.exports) module.exports = { createTerminalPage };
  else {
    const stop = createTerminalPage(r.document, r.naruApi, () => r.navigator.userActivation?.isActive === true);
    r.addEventListener("pagehide", stop, { once: true });
  }
})(typeof globalThis !== "undefined" ? globalThis : this);
