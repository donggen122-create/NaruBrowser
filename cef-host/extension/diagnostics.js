// Settings diagnostics panel for NaruBrowser (Track G3).
// Renders offline-safe host diagnostics via env.api.runDiagnostics() using
// document.createElement and textContent only.
/** @param {typeof globalThis} root */
(function (root) {
  "use strict";

  const STATUS_LABELS = {
    pass: "정상",
    warn: "주의",
    fail: "오류",
  };

  function statusBadgeText(status) {
    if (status === "pass") return STATUS_LABELS.pass;
    if (status === "warn") return STATUS_LABELS.warn;
    return STATUS_LABELS.fail;
  }

  function statusClassSuffix(status) {
    if (status === "pass" || status === "warn" || status === "fail") return status;
    return "fail";
  }

  function clearChildren(el) {
    const kids = Array.from(el.children || []);
    for (const kid of kids) el.removeChild(kid);
  }

  function createEl(doc, tag, className, text, attrs) {
    const el = doc.createElement(tag);
    if (className) el.className = className;
    if (text !== undefined && text !== null) el.textContent = String(text);
    if (attrs) {
      for (const [key, value] of Object.entries(attrs)) {
        if (value !== undefined && value !== null) el.setAttribute(key, String(value));
      }
    }
    return el;
  }

  function resolveClipboard(env) {
    if (env && env.clipboard && typeof env.clipboard.writeText === "function") {
      return env.clipboard;
    }
    if (env && env.win && env.win.navigator && env.win.navigator.clipboard && typeof env.win.navigator.clipboard.writeText === "function") {
      return env.win.navigator.clipboard;
    }
    if (typeof navigator !== "undefined" && navigator && navigator.clipboard && typeof navigator.clipboard.writeText === "function") {
      return navigator.clipboard;
    }
    return null;
  }

  function createPanel(env) {
    const safeEnv = env || {};
    const doc = safeEnv.doc || (/** @type {any} */ (root)).document;
    let busy = false;
    let lastReport = null;

    const panel = createEl(doc, "div", "diagnostics-panel", undefined, {
      "data-role": "diagnostics-panel",
    });

    const controls = createEl(doc, "div", "diagnostics-controls", undefined, {
      "data-role": "diagnostics-controls",
    });

    const runBtn = createEl(doc, "button", "ui-row diagnostics-run", "진단 실행", {
      type: "button",
      "data-role": "diagnostics-run",
    });

    const copyBtn = createEl(doc, "button", "ui-row diagnostics-copy", "진단 결과 복사", {
      type: "button",
      "data-role": "diagnostics-copy",
    });
    copyBtn.disabled = true;

    controls.appendChild(runBtn);
    controls.appendChild(copyBtn);

    const statusEl = createEl(doc, "p", "settings-note diagnostics-status", "진단을 실행하면 보안·저장소 상태를 확인합니다.", {
      role: "status",
      "data-role": "diagnostics-status",
    });

    const copyStatusEl = createEl(doc, "p", "settings-note diagnostics-copy-status", "", {
      role: "status",
      "data-role": "diagnostics-copy-status",
    });

    const listEl = createEl(doc, "ul", "diagnostics-list", undefined, {
      "data-role": "diagnostics-list",
    });

    panel.appendChild(controls);
    panel.appendChild(statusEl);
    panel.appendChild(copyStatusEl);
    panel.appendChild(listEl);

    function renderReport(report) {
      clearChildren(listEl);
      const overallText = statusBadgeText(report.overall);
      const ver = typeof report.version === "string" && report.version ? ` · v${report.version}` : "";
      statusEl.textContent = `전체 상태: ${overallText}${ver}`;
      statusEl.setAttribute("data-overall", statusClassSuffix(report.overall));

      const checks = Array.isArray(report.checks) ? report.checks : [];
      for (const check of checks) {
        const suffix = statusClassSuffix(check && check.status);
        const item = createEl(doc, "li", `diagnostics-item diagnostics-item-${suffix}`, undefined, {
          "data-role": "diagnostics-item",
          "data-check-id": check && check.id ? String(check.id) : "",
          "data-status": suffix,
        });

        const badge = createEl(
          doc,
          "span",
          `diagnostics-badge diagnostics-badge-${suffix}`,
          statusBadgeText(check && check.status),
          { "data-role": "diagnostics-badge" }
        );

        const label = createEl(
          doc,
          "strong",
          "diagnostics-label",
          check && (check.label || check.id) ? String(check.label || check.id) : "",
          { "data-role": "diagnostics-label" }
        );

        const detail = createEl(
          doc,
          "span",
          "diagnostics-detail",
          check && check.detail ? String(check.detail) : "",
          { "data-role": "diagnostics-detail" }
        );

        item.appendChild(badge);
        item.appendChild(label);
        item.appendChild(detail);
        listEl.appendChild(item);
      }

      lastReport = report;
      copyBtn.disabled = false;
    }

    function renderError(message) {
      clearChildren(listEl);
      lastReport = null;
      copyBtn.disabled = true;
      statusEl.setAttribute("data-overall", "fail");
      statusEl.textContent = message || "진단을 실행하지 못했습니다.";
    }

    async function runDiagnosticsFlow() {
      if (busy) return null;
      if (!safeEnv.api || typeof safeEnv.api.runDiagnostics !== "function") {
        renderError("진단 API를 사용할 수 없습니다.");
        return null;
      }

      busy = true;
      runBtn.disabled = true;
      copyBtn.disabled = true;
      copyStatusEl.textContent = "";
      statusEl.textContent = "진단 실행 중...";

      try {
        const reply = await safeEnv.api.runDiagnostics();
        if (reply && typeof reply === "object" && Array.isArray(reply.checks)) {
          renderReport(reply);
          return reply;
        }
        const errMsg =
          reply && typeof reply === "object" && typeof reply.error === "string" && reply.error
            ? reply.error
            : "진단 결과를 불러오지 못했습니다.";
        renderError(errMsg);
        return null;
      } catch (_err) {
        renderError("진단 요청 중 오류가 발생했습니다.");
        return null;
      } finally {
        busy = false;
        runBtn.disabled = false;
      }
    }

    async function copyReportFlow() {
      if (!lastReport) return false;
      const clipboard = resolveClipboard(safeEnv);
      if (!clipboard) {
        copyStatusEl.textContent = "클립보드를 사용할 수 없습니다.";
        return false;
      }
      try {
        await clipboard.writeText(JSON.stringify(lastReport, null, 2));
        copyStatusEl.textContent = "진단 JSON을 클립보드에 복사했습니다.";
        return true;
      } catch (_err) {
        copyStatusEl.textContent = "진단 JSON을 클립보드에 복사하지 못했습니다.";
        return false;
      }
    }

    runBtn.addEventListener("click", (event) => {
      if (!event || event.isTrusted !== true) return;
      return runDiagnosticsFlow();
    });

    copyBtn.addEventListener("click", (event) => {
      if (!event || event.isTrusted !== true) return;
      return copyReportFlow();
    });

    return {
      el: panel,
      run: runDiagnosticsFlow,
      getLastReport: () => lastReport,
    };
  }

  const api = { createPanel };
  (/** @type {any} */ (root)).NaruDiagnostics = api;
  if (typeof module === "object" && module.exports) module.exports = api;
})(/** @type {typeof globalThis} */ (typeof globalThis !== "undefined" ? globalThis : this));
