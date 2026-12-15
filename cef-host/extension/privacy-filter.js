// Settings page of "사이트 요청 차단". It only talks to the service worker (privacy-filter-worker.js); every
// change is validated and applied there. A failed change keeps what the user typed.
// Import: the page reads one explicitly chosen local file, asks the worker for a preview, and applies nothing
// until the user presses the confirm button; the worker re-parses and re-checks the latest list at that moment.
// Subscription: the only network access of this feature. It happens in this page, only when the user presses
// 미리 보기 / 새로 확인 (never at startup or in the background); the worker validates, diffs and saves the result.
(function (root) {
  "use strict";

  const r = /** @type {any} */ (root);

  const TYPE = "naru:privacy-filter";
  const PAGE_SIZE = 100;              // display paging only; stored data is never truncated
  const DEFAULT_IMPORT_BYTES = 1024 * 1024;
  const SUBSCRIPTION_TIMEOUT_MS = 15000;
  const SUBSCRIPTION_ACCEPT = "text/plain, */*;q=0.1";
  const userError = (message) => Object.assign(new Error(message), { user: true });
  const CONNECT_ERROR = "나루 확장 서비스에 연결하지 못했습니다. 잠시 후 다시 시도하세요.";
  const COUNT_ROWS = [
    ["lines", "전체 줄"], ["comments", "주석 줄"], ["blank", "빈 줄"], ["entries", "도메인 후보"],
    ["accepted", "사용 가능한 도메인(중복 제외)"], ["duplicates", "파일 안 중복"], ["unsupported", "지원하지 않는 항목"],
    ["alreadyListed", "이미 목록에 있음"], ["newCount", "새로 추가될 도메인"],
  ];

  function mount(env) {
    const { doc } = env;
    const send = env.send || ((payload) => r.chrome?.runtime?.sendMessage({ type: TYPE, ...payload }));
    const el = (id) => doc.getElementById("pf-" + id);
    const status = el("status"), stateText = el("state"), pause = el("pause");
    const kinds = {
      domain: { input: el("domain-input"), add: el("domain-add"), form: el("domain-form"), list: el("domain-list"), empty: "차단할 도메인이 없습니다." },
      exception: { input: el("exception-input"), add: el("exception-add"), form: el("exception-form"), list: el("exception-list"), empty: "예외 사이트가 없습니다." },
    };
    const search = el("domain-search"), count = el("domain-count"), more = el("domain-more");
    const file = el("import-file"), panel = el("import-preview"), source = el("import-source"), counts = el("import-counts");
    const samples = el("import-samples"), rejected = el("import-rejected"), rejectedTitle = el("import-rejected-title");
    const plan = el("import-plan"), confirm = el("import-confirm"), cancel = el("import-cancel"), exportButton = el("export");
    const download = env.download || defaultDownload;
    // Optional "목록 구독" card; an older page without these elements simply has no subscription controls.
    const S = {};
    for (const id of ["form", "url", "preview", "current", "refresh", "disconnect", "panel", "source", "counts", "added", "removed",
      "plan", "confirm", "cancel", "disconnect-panel", "disconnect-text", "disconnect-confirm", "disconnect-cancel"]) S[id] = el("sub-" + id);
    const subOn = Boolean(S.form && S.url && S.preview && S.panel && S.confirm && S.cancel);
    const setTimer = env.setTimeout || ((fn, ms) => r.setTimeout(fn, ms));
    const clearTimer = env.clearTimeout || ((t) => r.clearTimeout(t));
    // Fetching happens only inside this function, which only the explicit 미리 보기 / 새로 확인 buttons reach.
    const request = env.fetch || ((url, init) => r.fetch(url, init));
    let state = null;
    let subPending = null;              // { url, text, preview } of a fetched list waiting for confirmation
    let disconnecting = null;           // subRevision the open disconnect confirmation was shown for, else null
    let limits = { importBytes: DEFAULT_IMPORT_BYTES };
    let pending = null;                 // { name, text, preview } of the file waiting for confirmation
    let shown = PAGE_SIZE;
    let busy = false;
    let refreshPending = false;
    let revision = 0;

    function defaultDownload(text, filename) {
      const url = r.URL.createObjectURL(new r.Blob([text], { type: "text/plain;charset=utf-8" }));
      const a = doc.createElement("a");
      a.href = url; a.download = filename; a.hidden = true;
      doc.body.appendChild(a); a.click(); doc.body.removeChild(a);
      r.setTimeout(() => r.URL.revokeObjectURL(url), 30000);
    }

    function showStatus(message, isError) {
      status.textContent = message;
      if (isError) { status.setAttribute("data-error", ""); status.setAttribute("role", "alert"); } else {
        status.removeAttribute("data-error");
        status.setAttribute("role", "status");
      }
    }
    const clear = (node) => { while (node.children.length) node.removeChild(node.children[0]); };
    function row(tag, text, attrs) {
      const li = doc.createElement(tag); li.textContent = text;
      for (const [k, v] of Object.entries(attrs || {})) li.setAttribute(k, v);
      return li;
    }

    function renderDomains() {
      const k = kinds.domain;
      clear(k.list);
      const all = state ? state.domains : [];
      const query = (search.value || "").trim().toLowerCase();
      const matches = query ? all.filter((h) => h.includes(query)) : all;
      if (state && !all.length) k.list.appendChild(row("li", k.empty, { class: "pf-empty" })).className = "pf-empty";
      else if (state && !matches.length) k.list.appendChild(row("li", "찾는 도메인이 없습니다.")).className = "pf-empty";
      for (const host of matches.slice(0, shown)) {
        const li = doc.createElement("li");
        const name = doc.createElement("span"); name.textContent = host;
        const del = doc.createElement("button");
        del.type = "button"; del.className = "sync-button"; del.textContent = "삭제";
        del.setAttribute("data-role", "remove-domain");
        del.setAttribute("aria-label", `${host} 삭제`);
        del.disabled = busy;
        del.addEventListener("click", () => run({ op: "remove", kind: "domain", value: host }));
        li.appendChild(name); li.appendChild(del); k.list.appendChild(li);
      }
      const visible = Math.min(shown, matches.length);
      count.textContent = !state || !all.length ? ""
        : query ? `찾은 ${matches.length}개 중 ${visible}개를 표시합니다. (전체 ${all.length}개)`
          : `전체 ${all.length}개 중 ${visible}개를 표시합니다.`;
      more.hidden = visible >= matches.length;
      more.disabled = busy;
    }

    function renderPreview() {
      panel.hidden = !pending;
      if (!pending) return;
      const p = pending.preview;
      source.textContent = `원본 파일: ${pending.name}`;
      clear(counts);
      for (const [key, label] of COUNT_ROWS) counts.appendChild(row("li", `${label}: ${p.counts[key] || 0}개`, { "data-count": key }));
      clear(samples);
      for (const host of p.sample) samples.appendChild(row("li", host));
      if (!p.sample.length) samples.appendChild(row("li", "새로 추가될 도메인이 없습니다.")).className = "pf-empty";
      clear(rejected);
      for (const text of p.unsupportedSamples || []) rejected.appendChild(row("li", text));
      rejected.hidden = rejectedTitle.hidden = !(p.unsupportedSamples || []).length;
      const c = p.counts;
      plan.textContent = p.canImport
        ? `가져오기를 누르면 새 도메인 ${c.newCount}개를 현재 ${p.total - c.newCount}개 목록 끝에 추가해 모두 ${p.total}개가 됩니다. 이미 있는 ${c.alreadyListed}개, 파일 안 중복 ${c.duplicates}개, 지원하지 않는 항목 ${c.unsupported}개는 건너뜁니다. 기존 도메인, 예외 사이트, 일시 중지 설정은 바꾸지 않습니다.`
        : `${p.problem} 가져올 수 없으며 아무것도 바꾸지 않습니다.`;
      plan.setAttribute("data-can-import", p.canImport ? "true" : "false");
      confirm.disabled = busy || !p.canImport;
      cancel.disabled = busy;
    }

    // Manual names plus the subscription's names that are not already manual: what is actually blocked.
    const remoteOnly = (s) => { const manual = new Set(s.domains); return s.subscription ? s.subscription.domains.filter((h) => !manual.has(h)) : []; };
    const effectiveCount = (s) => s.domains.length + remoteOnly(s).length;

    function renderSubscription() {
      if (!subOn) return;
      const sub = state && state.subscription;
      const manualNote = "직접 저장한 도메인, 예외 사이트, 일시 중지 설정은 바꾸지 않습니다.";
      if (S.current) {
        const when = sub && sub.updatedAt > 0 ? ` 마지막 갱신: ${new Date(sub.updatedAt).toLocaleString("ko-KR")}.` : "";
        S.current.textContent = !state ? "" : sub
          ? `구독 중: ${sub.url} — 도메인 ${sub.domains.length}개(직접 저장한 것과 겹치지 않는 ${remoteOnly(state).length}개가 추가로 차단됨).${when} 자동으로 갱신하지 않으며 새로 확인을 눌러야만 다시 받습니다.`
          : "구독 중인 목록이 없습니다.";
      }
      const idle = !busy && Boolean(state);
      S.preview.disabled = !idle;
      S.url.disabled = busy;
      if (S.refresh) { S.refresh.hidden = !sub; S.refresh.disabled = !idle; }
      const confirming = disconnecting !== null;
      if (S.disconnect) { S.disconnect.hidden = !sub || confirming; S.disconnect.disabled = !idle; }
      if (S["disconnect-panel"]) {
        S["disconnect-panel"].hidden = !sub || !confirming;
        if (sub && confirming && S["disconnect-text"]) {
          S["disconnect-text"].textContent = `연결을 해제하면 구독 목록에서 받은 도메인 ${sub.domains.length}개 중 직접 저장하지 않은 ${remoteOnly(state).length}개를 더 이상 차단하지 않습니다. ${manualNote} 목록 주소와 받은 도메인만 지워집니다.`;
        }
        if (S["disconnect-confirm"]) S["disconnect-confirm"].disabled = !idle;
        if (S["disconnect-cancel"]) S["disconnect-cancel"].disabled = busy;
      }
      S.panel.hidden = !subPending;
      if (!subPending) return;
      const p = subPending.preview;
      if (S.source) S.source.textContent = `출처: ${p.url} (${p.host})`;
      if (S.counts) {
        clear(S.counts);
        for (const [key, text] of [["remote", `목록의 도메인: ${p.remoteCount}개`], ["added", `새로 들어오는 도메인: ${p.added}개`],
          ["removed", `목록에서 빠지는 도메인: ${p.removed}개`], ["kept", `직접 저장한 것과 겹침(구독을 해제해도 유지): ${p.keptManual}개`],
          ["unsupported", `지원하지 않는 항목: ${(p.counts && p.counts.unsupported) || 0}개`],
          ["total", `적용 후 차단 도메인: ${p.effectiveBefore}개 → ${p.effectiveAfter}개`]]) S.counts.appendChild(row("li", text, { "data-count": key }));
      }
      for (const [node, items, none] of [[S.added, p.addedSample, "새로 들어오는 도메인이 없습니다."], [S.removed, p.removedSample, "빠지는 도메인이 없습니다."]]) {
        if (!node) continue;
        clear(node);
        for (const host of items || []) node.appendChild(row("li", host));
        if (!(items || []).length) node.appendChild(row("li", none)).className = "pf-empty";
      }
      if (S.plan) {
        S.plan.textContent = p.canApply
          ? `${p.isUpdate ? "갱신" : "구독"}을 누르면 ${p.url} 의 도메인 ${p.remoteCount}개를 구독 목록으로 저장하고 모두 ${p.effectiveAfter}개를 차단합니다. ${manualNote}`
          : `${p.problem} 적용할 수 없으며 아무것도 바꾸지 않습니다.`;
        S.plan.setAttribute("data-can-apply", p.canApply ? "true" : "false");
      }
      S.confirm.textContent = p.isUpdate ? "갱신" : "구독";
      S.confirm.disabled = busy || !p.canApply;
      S.cancel.disabled = busy;
    }

    function render() {
      const eff = state ? effectiveCount(state) : 0;
      stateText.textContent = !state ? "상태를 확인하는 중입니다."
        : !eff ? "차단 중인 도메인이 없습니다. 아무 요청도 막지 않습니다."
          : state.paused ? `일시 중지됨 — 도메인 ${eff}개가 목록에 있지만 지금은 막지 않습니다.`
            : `차단 중 — 도메인 ${eff}개${state.subscription ? `(직접 ${state.domains.length}개 + 구독 ${remoteOnly(state).length}개)` : ""}, 예외 사이트 ${state.exceptions.length}개`;
      pause.textContent = state && state.paused ? "다시 차단하기" : "일시 중지";
      pause.disabled = busy || !state;
      for (const [kind, k] of Object.entries(kinds)) {
        k.add.disabled = busy || !state;
        k.input.disabled = busy;
        if (kind === "domain") { renderDomains(); continue; }
        clear(k.list);
        const items = state ? state.exceptions : [];
        if (state && !items.length) k.list.appendChild(row("li", k.empty)).className = "pf-empty";
        for (const host of items) {
          const li = doc.createElement("li");
          const name = doc.createElement("span"); name.textContent = host;
          const del = doc.createElement("button");
          del.type = "button"; del.className = "sync-button"; del.textContent = "삭제";
          del.setAttribute("data-role", "remove-exception");
          del.setAttribute("aria-label", `${host} 삭제`);
          del.disabled = busy;
          del.addEventListener("click", () => run({ op: "remove", kind, value: host }));
          li.appendChild(name); li.appendChild(del); k.list.appendChild(li);
        }
      }
      file.disabled = busy || !state;
      exportButton.disabled = busy || !state || !eff;
      renderPreview();
      renderSubscription();
    }

    // One worker conversation at a time; `job` returns true on success.
    async function guarded(start, job) {
      if (busy) return false;
      revision += 1;
      busy = true; render(); showStatus(start);
      try {
        return await job();
      } catch {
        showStatus(CONNECT_ERROR, true);
        return false;
      } finally {
        busy = false; render();
        if (refreshPending) { refreshPending = false; queueMicrotask(refresh); }
      }
    }

    // Returns true when the worker accepted the change.
    function run(payload) {
      return guarded("적용하는 중입니다.", async () => {
        const reply = await send(payload);
        if (reply && reply.ok && reply.state) {
          state = reply.state;
          if (reply.limits) limits = reply.limits;
          showStatus(reply.message || "");
          return true;
        }
        showStatus((reply && reply.error) || "요청을 처리하지 못했습니다.", true);
        return false;
      });
    }

    for (const [kind, k] of Object.entries(kinds)) {
      k.form.addEventListener("submit", async (event) => {
        if (event && event.preventDefault) event.preventDefault();
        const ok = await run({ op: "add", kind, value: k.input.value });
        if (ok) k.input.value = "";
      });
    }
    pause.addEventListener("click", () => run({ op: "set-paused", paused: !(state && state.paused) }));
    search.addEventListener("input", () => { shown = PAGE_SIZE; renderDomains(); });
    more.addEventListener("click", () => { shown += PAGE_SIZE; renderDomains(); });

    file.addEventListener("change", async () => {
      const chosen = file.files && file.files[0];
      if (!chosen) return;
      pending = null;
      const max = limits.importBytes || DEFAULT_IMPORT_BYTES;
      if (!(chosen.size <= max)) {
        file.value = ""; render();
        showStatus(`파일이 너무 큽니다. ${Math.floor(max / 1024)} KiB 이하의 파일만 가져올 수 있습니다. 아무것도 바꾸지 않았습니다.`, true);
        return;
      }
      await guarded("파일을 확인하는 중입니다.", async () => {
        let text;
        try { text = await chosen.text(); } catch {
          showStatus("파일을 읽지 못했습니다. 아무것도 바꾸지 않았습니다.", true);
          return false;
        }
        const reply = await send({ op: "import-preview", text });
        if (reply && reply.ok && reply.preview) {
          if (reply.limits) limits = reply.limits;
          pending = { name: String(chosen.name || "").slice(0, 120), text, preview: reply.preview };
          showStatus(reply.preview.canImport ? "내용을 확인하고 가져오기를 눌러야 적용됩니다. 아직 아무것도 바뀌지 않았습니다."
            : "이 파일은 가져올 수 없습니다. 아무것도 바꾸지 않았습니다.", !reply.preview.canImport);
          return true;
        }
        showStatus((reply && reply.error) || "파일을 확인하지 못했습니다.", true);
        return false;
      });
      file.value = "";                  // lets the same file be chosen again
    });

    cancel.addEventListener("click", () => {
      if (busy || !pending) return;
      pending = null; render();
      showStatus("가져오기를 취소했습니다. 아무것도 바뀌지 않았습니다.");
    });

    confirm.addEventListener("click", () => {
      if (busy || !pending || !pending.preview.canImport) return Promise.resolve(false);
      const current = pending;
      return guarded("가져오는 중입니다.", async () => {
        const reply = await send({ op: "import-commit", text: current.text, expectNew: current.preview.counts.newCount, reviewDigest: current.preview.reviewDigest });
        if (reply && reply.ok && reply.state) {
          state = reply.state;
          if (reply.limits) limits = reply.limits;
          pending = null;
          showStatus(reply.message || "가져왔습니다.");
          return true;
        }
        if (reply && reply.stale) pending = null;       // the preview no longer describes the list; choose the file again
        showStatus((reply && reply.error) || "가져오지 못했습니다. 아무것도 바뀌지 않았습니다.", true);
        return false;
      });
    });

    exportButton.addEventListener("click", () => guarded("내보내는 중입니다.", async () => {
      const reply = await send({ op: "export" });
      if (reply && reply.ok && typeof reply.text === "string") {
        download(reply.text, reply.filename);
        showStatus(`도메인 ${reply.count}개를 ${reply.filename} 파일로 내보냈습니다. 예외 사이트와 일시 중지 설정은 담기지 않습니다.`);
        return true;
      }
      showStatus((reply && reply.error) || "내보내지 못했습니다.", true);
      return false;
    }));

    // ---- Subscription: one explicitly requested download of a public https text list, reviewed before it is saved ----
    // No cookies, no referrer, no redirects, no stored credentials; at most `max` decoded bytes; aborted after a timeout.
    async function downloadList(url, max) {
      const AbortCtl = env.AbortController || r.AbortController;
      const ctl = new AbortCtl();
      let timedOut = false;
      const timer = setTimer(() => { timedOut = true; ctl.abort(); }, env.subscriptionTimeoutMs || SUBSCRIPTION_TIMEOUT_MS);
      const tooBig = () => userError(`목록이 너무 큽니다. ${Math.floor(max / 1024)} KiB 이하의 목록만 구독할 수 있습니다. 아무것도 바꾸지 않았습니다.`);
      try {
        let res;
        try {
          res = await request(url, { method: "GET", mode: "cors", credentials: "omit", cache: "no-store", redirect: "error",
            referrer: "", referrerPolicy: "no-referrer", headers: { Accept: SUBSCRIPTION_ACCEPT }, signal: ctl.signal });
        } catch {
          throw userError(timedOut ? "목록을 받는 시간이 너무 오래 걸려 중단했습니다. 아무것도 바꾸지 않았습니다."
            : "목록을 받지 못했습니다. 주소, 인터넷 연결, 서버의 접근 허용(CORS) 설정을 확인하세요. 리디렉션은 허용되지 않습니다. 아무것도 바꾸지 않았습니다.");
        }
        if (res.redirected || res.type === "opaqueredirect" || (res.status >= 300 && res.status < 400)) {
          throw userError("목록 주소가 다른 주소로 연결됩니다. 리디렉션은 허용되지 않습니다. 아무것도 바꾸지 않았습니다.");
        }
        if (!res.ok) throw userError(`서버가 오류(${res.status})로 응답했습니다. 아무것도 바꾸지 않았습니다.`);
        const declared = Number(res.headers && res.headers.get && res.headers.get("content-length"));
        if (Number.isFinite(declared) && declared > max) { ctl.abort(); throw tooBig(); }
        const chunks = [];
        let total = 0;
        try {
          const reader = res.body && res.body.getReader && res.body.getReader();
          if (reader) {
            for (;;) {
              const { done, value } = await reader.read();
              if (done) break;
              total += value.byteLength;
              if (total > max) { ctl.abort(); try { await reader.cancel(); } catch { /* already aborted */ } throw tooBig(); }
              chunks.push(value);
            }
          } else if (res.body != null) {
            throw userError("이 화면에서 목록의 크기를 확인하며 읽을 수 없습니다.");
          }
        } catch (error) {
          if (error && error.user) throw error;
          throw userError(timedOut ? "목록을 받는 시간이 너무 오래 걸려 중단했습니다. 아무것도 바꾸지 않았습니다."
            : "목록을 끝까지 받지 못했습니다. 아무것도 바꾸지 않았습니다.");
        }
        const bytes = new Uint8Array(total);
        let at = 0;
        for (const chunk of chunks) { bytes.set(chunk, at); at += chunk.byteLength; }
        return new TextDecoder("utf-8").decode(bytes);
      } finally {
        clearTimer(timer);
      }
    }

    // Fetch + worker preview. Changes nothing; the result waits for the confirm button.
    function previewSubscription(rawUrl) {
      subPending = null; disconnecting = null;
      return guarded("목록을 받아 확인하는 중입니다.", async () => {
        try {
          const checked = await send({ op: "subscription-url", url: rawUrl });
          if (!checked || !checked.ok) { showStatus((checked && checked.error) || "주소를 확인하지 못했습니다.", true); return false; }
          const text = await downloadList(checked.url, limits.subscriptionBytes || limits.importBytes || DEFAULT_IMPORT_BYTES);
          const reply = await send({ op: "subscription-preview", url: checked.url, text });
          if (reply && reply.ok && reply.preview) {
            if (reply.limits) limits = reply.limits;
            subPending = { url: checked.url, text, preview: reply.preview };
            showStatus(reply.preview.canApply ? "내용을 확인하고 구독(또는 갱신)을 눌러야 적용됩니다. 아직 아무것도 바뀌지 않았습니다."
              : "이 목록은 적용할 수 없습니다. 아무것도 바꾸지 않았습니다.", !reply.preview.canApply);
            return true;
          }
          showStatus((reply && reply.error) || "받은 목록을 확인하지 못했습니다.", true);
          return false;
        } catch (error) {
          if (!error || !error.user) throw error;
          showStatus(error.message, true);
          return false;
        }
      });
    }

    if (subOn) {
      S.form.addEventListener("submit", (event) => {
        if (event && event.preventDefault) event.preventDefault();
        if (busy) return Promise.resolve(false);
        return previewSubscription(S.url.value);
      });
      if (S.refresh) S.refresh.addEventListener("click", () => (busy || !(state && state.subscription) ? Promise.resolve(false) : previewSubscription(state.subscription.url)));
      S.cancel.addEventListener("click", () => {
        if (busy || !subPending) return;
        subPending = null; render();
        showStatus("구독 변경을 취소했습니다. 아무것도 바뀌지 않았습니다.");
      });
      S.confirm.addEventListener("click", () => {
        if (busy || !subPending || !subPending.preview.canApply) return Promise.resolve(false);
        const current = subPending;
        return guarded("구독을 적용하는 중입니다.", async () => {
          const reply = await send({ op: "subscription-commit", url: current.url, text: current.text, baseRevision: current.preview.baseRevision });
          if (reply && reply.ok && reply.state) {
            state = reply.state;
            if (reply.limits) limits = reply.limits;
            subPending = null;
            showStatus(reply.message || "구독을 적용했습니다.");
            return true;
          }
          if (reply && reply.stale) { subPending = null; refreshPending = true; }   // the preview no longer describes the saved state
          showStatus((reply && reply.error) || "구독을 적용하지 못했습니다. 아무것도 바뀌지 않았습니다.", true);
          return false;
        });
      });
      if (S.disconnect) S.disconnect.addEventListener("click", () => {
        if (busy || !(state && state.subscription)) return;
        subPending = null; disconnecting = state.subRevision || 0; render();   // the revision the user is shown and confirms
        showStatus("구독 해제를 확인하세요. 아직 아무것도 바뀌지 않았습니다.");
      });
      if (S["disconnect-cancel"]) S["disconnect-cancel"].addEventListener("click", () => {
        if (busy || disconnecting === null) return;
        disconnecting = null; render();
        showStatus("구독 해제를 취소했습니다. 아무것도 바뀌지 않았습니다.");
      });
      if (S["disconnect-confirm"]) S["disconnect-confirm"].addEventListener("click", () => {
        if (busy || disconnecting === null || !(state && state.subscription)) return Promise.resolve(false);
        const base = disconnecting;
        return guarded("구독을 해제하는 중입니다.", async () => {
          const reply = await send({ op: "subscription-disconnect", baseRevision: base });
          if (reply && reply.ok && reply.state) {
            state = reply.state;
            if (reply.limits) limits = reply.limits;
            disconnecting = null;
            showStatus(reply.message || "구독을 해제했습니다.");
            return true;
          }
          if (reply && reply.stale) { disconnecting = null; refreshPending = true; }
          showStatus((reply && reply.error) || "구독을 해제하지 못했습니다. 아무것도 바뀌지 않았습니다.", true);
          return false;
        });
      });
    }

    async function refresh() {
      if (busy) { refreshPending = true; return; }
      const mine = ++revision;
      try {
        const reply = await send({ op: "get" });
        if (mine !== revision) return;
        if (!reply?.ok) { showStatus(reply?.error || "차단 상태를 확인하지 못했습니다.", true); return; }
        state = reply.state;
        if (reply.limits) limits = reply.limits;
        render();
      } catch {
        if (mine === revision) showStatus("차단 상태를 확인하지 못했습니다.", true);
      }
    }
    const events = env.storageChanges || r.chrome?.storage?.onChanged;
    events?.addListener((changes, area) => {
      if (area === "local" && Object.hasOwn(changes, "naru.privacyFilter.v1")) refresh();
    });
    (env.win || r).addEventListener?.("focus", () => { if (!state) refresh(); });
    render();
    return run({ op: "get" });
  }

  if (typeof module === "object" && module.exports) module.exports = { mount };
  else mount({ doc: r.document });
})(typeof globalThis !== "undefined" ? globalThis : this);
