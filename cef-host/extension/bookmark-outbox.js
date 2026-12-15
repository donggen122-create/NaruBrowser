// The native host stores and processes the outbox. This page previews commands and shows local job status.
/** @param {any} root */
(function (root) {
  "use strict";

  const r = /** @type {any} */ (root);

  const TYPE = "naru_bookmark_outbox";
  const UUID = /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i;
  const STALE = "대상이나 내용이 바뀌었습니다. 다시 미리 보세요.";
  const STATES = {
    pending: "전송 대기",
    sending: "처리 중",
    sent: "완료",
    conflict: "버전 충돌",
    unauthorized: "인증 실패",
    failed: "실패",
  };
  class OutboxError extends Error {}

  function jobsOf(reply) {
    if (!Array.isArray(reply.jobs) || reply.jobs.some((job) => !job || typeof job.job_id !== "string" || !UUID.test(job.job_id) ||
        (job.scope !== undefined && !["tab_group", "shortcuts"].includes(job.scope)) ||
        !Object.hasOwn(STATES, job.state) || !["upload", "delete"].includes(job.action) ||
        ![job.endpoint, job.account_id, job.object_id].every((field) => typeof field === "string") ||
        !Number.isSafeInteger(job.expected_version) || job.expected_version < 0 ||
        (job.title != null && typeof job.title !== "string"))) {
      throw new OutboxError("대기열 목록 응답을 확인하지 못했습니다.");
    }
    return reply.jobs;
  }

  function hasJob(jobs, command) {
    return jobs.some((job) => job.job_id === command.job_id && job.endpoint === command.endpoint &&
      job.account_id === command.account_id && job.object_id === command.object_id && job.action === command.action &&
      job.expected_version === command.expected_version && (job.scope ?? "bookmark") === (command.scope ?? "bookmark"));
  }

  function mount({ doc, win, api, buildPlan, planError }) {
    const $ = (id) => doc.getElementById(`sync-outbox-${id}`);
    const sources = { bookmark: $("bookmark"), folder: $("folder"), delete: $("delete") };
    const box = $("preview"), heading = $("preview-title"), destination = $("preview-target"), version = $("preview-version");
    const contents = $("preview-content"), excluded = $("preview-excluded"), confirm = $("confirm"), cancel = $("cancel");
    const refresh = $("refresh"), status = $("status"), list = $("list");
    if (!win.crypto?.randomUUID || [...Object.values(sources), box, heading, destination, version, contents, excluded, confirm, cancel, refresh, status, list].some((el) => !el)) return null;

    let busy = false;
    let revision = 0;
    let preparingScope = null;
    let pending = null;
    let availability = {};
    let rowButtons = [];

    function say(message, error = false) {
      status.textContent = message;
      if (error) status.setAttribute("data-error", "");
      else status.removeAttribute("data-error");
    }

    function render() {
      for (const [mode, button] of Object.entries(sources)) button.disabled = busy || !availability[mode];
      for (const button of rowButtons) button.disabled = busy;
      refresh.disabled = busy;
      box.hidden = !pending;
      confirm.disabled = cancel.disabled = busy || !pending;
      confirm.textContent = pending?.command ? "같은 예약 다시 확인" : "예약 확인";
    }

    function clearPreview() {
      pending = null;
      heading.textContent = destination.textContent = version.textContent = excluded.textContent = "";
      empty(contents);
      render();
    }

    function invalidate(scope) {
      if (scope && pending?.plan.scope !== scope && preparingScope !== scope) return;
      revision += 1;
      if (pending || preparingScope) {
        clearPreview();
        say(STALE, true);
      }
    }

    const view = (state) => { availability = state; render(); };

    function empty(element) {
      while (element.children.length) element.removeChild(element.children[0]);
    }

    function child(parent, tag, text, className) {
      const element = doc.createElement(tag);
      if (text) element.textContent = text;
      if (className) element.className = className;
      parent.appendChild(element);
      return element;
    }

    function fillTree(parent, items) {
      for (const item of items) {
        const row = child(parent, "li");
        child(row, "strong", item.title);
        if (item.url) child(row, "p", item.url, "sync-muted");
        if (item.children?.length) fillTree(child(row, "ul"), item.children);
      }
    }

    function showPreview(plan, action, source, readPlan) {
      pending = { plan, action, source, readPlan, command: null };
      const isDelete = action === "delete";
      heading.textContent = isDelete ? "이 서버 사본을 삭제하도록 예약할까요?" : "이 사본을 나중에 보내도록 예약할까요?";
      destination.textContent = `${plan.target.endpoint} · 계정 ${plan.target.account_id} · 객체 ${plan.target.object_id}`;
      const { expected_version: expected } = plan;
      version.textContent = expected === 0
        ? "예상 버전 0 · 새 객체로만 전송합니다. 이미 서버에 같은 ID가 있으면 버전 충돌로 표시됩니다."
        : `예상 버전 ${expected} · 서버 버전이 달라지면 버전 충돌로 표시됩니다.`;
      if (plan.change) version.textContent += ` ${plan.change}`;
      if (plan.scope === "tab_group") {
        child(contents, "li", plan.groupSummary);
        for (const tab of plan.value.tabs) child(contents, "li", tab.url);
      } else if (plan.scope === "shortcuts") {
        fillTree(contents, plan.value.links);
      } else {
        fillTree(contents, [plan.value]);
      }
      excluded.hidden = !plan.skipped;
      excluded.textContent = plan.skipped ? `지원하지 않는 주소 ${plan.skipped}개는 예약에서 제외합니다.` : "";
    }

    function showJobs(jobs) {
      empty(list);
      rowButtons = [];
      for (const job of jobs) {
        const row = child(list, "li");
        row.setAttribute("data-outbox-job", job.job_id);
        row.setAttribute("data-outbox-state", job.state);
        row.setAttribute("data-outbox-object", job.object_id);
        const kind = job.scope === "tab_group" ? "탭 그룹 " : job.scope === "shortcuts" ? "새 탭 바로가기 " : "";
        const action = kind + (job.action === "delete" ? "서버 사본 삭제" : "보내기");
        child(row, "strong", `${STATES[job.state]} · ${action}${job.title && job.scope !== "shortcuts" ? ` · ${job.title}` : ""}`);
        child(row, "p", `${job.endpoint} · 계정 ${job.account_id} · 객체 ${job.object_id} · 예상 버전 ${job.expected_version}`, "sync-muted");
        if (job.state === "conflict") child(row, "p", "서버에서 최신 버전을 다시 읽고 내용을 확인한 뒤 새로 예약하세요.");
        if (job.state === "unauthorized") child(row, "p", "서버에 등록된 기기 토큰을 확인한 뒤 새로 예약하세요.");
        if (job.state === "sending") continue;
        const actions = child(row, "div", "", "sync-actions");
        if (job.state === "pending") jobButton(actions, job, "retry", "지금 다시 시도");
        jobButton(actions, job, "remove", job.state === "pending" ? "예약 취소" : "기록 지우기");
      }
    }

    function jobButton(actions, job, operation, label) {
      const button = child(actions, "button", label, "sync-button");
      button.type = "button";
      button.setAttribute(`data-outbox-${operation}`, job.job_id);
      button.setAttribute("aria-label", `${label} · 객체 ${job.object_id}`);
      button.addEventListener("click", () => operate(operation, job.job_id));
      rowButtons.push(button);
    }

    async function request(operation, args = {}) {
      let reply;
      try { reply = await api.command({ type: TYPE, operation, ...args }); } catch {
        throw new OutboxError("나루 호스트에 연결하지 못했습니다.");
      }
      if (reply?.ok !== true) {
        let message = typeof reply?.error === "string" && reply.error.trim() ? reply.error : "나루 호스트 응답을 확인하지 못했습니다.";
        if (args.token) message = message.split(args.token).join("[기기 토큰]");
        throw new OutboxError(message.replace(/[\w-]{1,64}\.[\w-]{43}/g, "[기기 토큰]").slice(0, 240));
      }
      return jobsOf(reply);
    }

    async function run(progress, work) {
      if (busy) return;
      busy = true;
      say(progress);
      render();
      try { await work(); } catch (error) {
        say(error instanceof OutboxError ? error.message : planError(error) || "대기열 작업을 완료하지 못했습니다.", true);
      } finally {
        busy = false;
        render();
      }
    }

    function operate(operation, id) {
      return run("이 기기의 전송 대기열을 확인하는 중입니다.", async () => {
        const jobs = await request(operation, id ? { job_id: id } : {});
        showJobs(jobs);
        if (pending?.command && hasJob(jobs, pending.command)) {
          clearPreview();
          say("이 작업이 대기열에 등록된 것을 확인했습니다.");
        } else {
          say(jobs.length ? `예약 작업 ${jobs.length}개` : "예약 작업이 없습니다.");
        }
      });
    }

    function prepare(action, source, readPlan, scope) {
      if (busy || source.disabled) return;
      if (pending?.command) {
        say("등록 결과를 확인하려면 대기열을 새로고침하거나 같은 예약을 다시 확인하세요.", true);
        return;
      }
      clearPreview();
      const stamp = revision;
      return run("예약할 내용을 확인하는 중입니다.", async () => {
        preparingScope = scope || "bookmark";
        try {
          const plan = await readPlan();
          if (stamp !== revision) return;
          showPreview(plan, action, source, readPlan);
          say("");
          render();
          heading.focus();
        } catch (error) {
          if (stamp === revision) throw error;
        } finally { preparingScope = null; }
      });
    }

    confirm.addEventListener("click", () => {
      if (busy || !pending) return;
      const preview = pending;
      return run("이 기기의 전송 대기열에 예약하는 중입니다.", async () => {
        let checked;
        try { checked = await preview.readPlan(); } catch (error) {
          if (pending !== preview) return;
          clearPreview();
          throw error;
        }
        if (pending !== preview) return;
        if (JSON.stringify(checked) !== JSON.stringify(preview.plan)) {
          invalidate();
          return;
        }
        if (!preview.command) {
          const { target, token, expected_version, value } = preview.plan;
          const { action } = preview;
          preview.command = { job_id: win.crypto.randomUUID(), ...target, token, action, expected_version,
            ...(preview.plan.scope ? { scope: preview.plan.scope } : {}),
            ...(action === "upload" ? { value } : {}) };
        }
        try {
          const jobs = await request("enqueue", preview.command);
          showJobs(jobs);
          if (!hasJob(jobs, preview.command)) throw new OutboxError("대기열 목록에서 이번 예약을 확인하지 못했습니다.");
          if (pending === preview) clearPreview();
          say("이 기기의 전송 대기열에 예약했습니다.");
          status.focus();
        } catch (error) {
          const explanation = error instanceof OutboxError ? ` ${error.message}` : "";
          say(`예약 결과를 확인하지 못했습니다.${explanation} 대기열을 새로고침하거나 같은 예약을 다시 확인하세요.`, true);
        }
      });
    });

    cancel.addEventListener("click", () => {
      if (busy || !pending) return;
      const { command, source } = pending;
      clearPreview();
      say(command ? "등록 결과는 대기열을 새로고침해 확인하세요." : "");
      source.focus();
    });
    for (const [mode, button] of Object.entries(sources)) {
      button.addEventListener("click", () => prepare(mode === "delete" ? "delete" : "upload", button, () => buildPlan(mode)));
    }
    refresh.addEventListener("click", () => operate("list"));
    win.addEventListener("pageshow", (event) => { if (event?.persisted) operate("list"); });
    const ready = operate("list");
    return { invalidate, view, ready, prepare };
  }

  if (typeof module === "object" && module.exports) module.exports = { mount };
  else r.NaruBookmarkOutbox = { mount };
})(typeof globalThis !== "undefined" ? globalThis : this);
