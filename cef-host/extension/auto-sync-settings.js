/** @param {any} root */
(function (root) {
  "use strict";
  const r = /** @type {any} */ (root);
  function mount({doc, win, chrome, api, cloud}) {
    const el = id => doc.getElementById("sync-" + id);
    const panel = el("auto"), locks = win.navigator?.locks, area = chrome.storage?.local;
    if (!panel || !locks || !area || !chrome.alarms || chrome.extension?.inIncognitoContext) return;
    const check = el("auto-check"), receive = el("auto-receive"), enable = el("auto-enable"), disable = el("auto-disable");
    const endpoint = el("endpoint"), account = el("account"), token = el("token");
    const status = el("auto-status"), result = el("auto-result"), reviews = el("auto-reviews");
    let state = null, summary = null, message = "", busy = false, revision = 0;
    const key = target => JSON.stringify([target.endpoint, target.account_id]);
    const resultKey = target => "naru.autoSync.result." + key(target);
    function target() {
      try { return cloud.serverOf({endpoint:endpoint.value, account_id:account.value}); } catch { return null; }
    }
    function render() {
      const scope = target();
      check.disabled = busy || !scope;
      receive.disabled = busy || !state?.enabled;
      enable.disabled = busy || !state?.saved || state.enabled || !cloud.SAVED_REFERENCE.test(token.value.trim());
      disable.disabled = busy || !state?.enabled;
      const label = state ? (state.enabled ? "자동 확인 켜짐" : "자동 확인 꺼짐") +
        " · " + state.scope.endpoint + " · 계정 " + state.scope.account_id + (state.device_id ? " · 기기 " + state.device_id : "") : "";
      status.textContent = [message, label].filter(Boolean).join(" ");
      if (!status.textContent) status.textContent = scope ? "이 계정의 자동 확인 상태를 볼 수 있습니다." : "서버 주소와 계정 ID를 입력하세요.";
      if (state && !state.enabled && enable.disabled && !busy) status.textContent += " 켜려면 위에서 저장된 기기 토큰을 사용하세요.";
      result.textContent = "";
      reviews.replaceChildren(); reviews.hidden = true;
      if (state?.enabled && summary?.grant_id === state.grant_id && Number.isFinite(summary.checkedAt)) {
        const checkedAt = new Date(summary.checkedAt).toLocaleString("ko-KR");
        if (summary.error) {
          const lastSuccess = Number.isFinite(summary.lastSuccessAt)
            ? " · 마지막 성공 " + new Date(summary.lastSuccessAt).toLocaleString("ko-KR") : "";
          const problem = summary.error === "자동 수신에 쓰는 기기 인증을 확인하세요."
            ? summary.error : "연결 상태와 동기화 설정을 확인한 뒤 다시 시도하세요.";
          result.textContent = "확인 실패 " + checkedAt + " · " + problem + lastSuccess +
            (summary.review > 0 ? " · 검토 필요 " + summary.review + "개" : "");
        } else {
          result.textContent = "확인 완료 " + checkedAt + " · 갱신 " + summary.updated + "개 · 검토 필요 " + summary.review + "개";
        }
        const authorized = cloud.TOKEN.test(token.value.trim());
        for (const item of (Array.isArray(summary.reviewItems) ? summary.reviewItems.slice(0,24) : [])) {
          if (!item || !["bookmark","group"].includes(item.kind) || typeof item.id !== "string" || !/^[a-z0-9_-]{1,64}$/i.test(item.id)) continue;
          const row = doc.createElement("li"), button = doc.createElement("button");
          const group = item.kind === "group", controller = group ? win.NaruGroupFollows : win.NaruBookmarkFollows;
          button.type = "button"; button.className = "sync-button";
          button.textContent = (group ? "저장 그룹 비교 · " : "북마크 비교 · ") + (item.title || item.id);
          button.setAttribute("data-auto-review", item.id); button.disabled = busy || !authorized || !controller?.review;
          button.addEventListener("click", () => controller.review(item.id));
          row.appendChild(button); reviews.appendChild(row);
        }
        reviews.hidden = !reviews.children.length;
        if (!reviews.hidden && !authorized) result.textContent += " 비교하려면 기기 토큰을 입력하거나 저장된 토큰을 선택하세요.";
      }
    }
    function reset() { revision++; state = null; summary = null; message = ""; render(); }
    async function manage(scope, operation, extra = {}) {
      const reply = await api.command({type:"naru_sync_credential", ...scope, operation, ...extra});
      if (!reply?.ok) throw new Error("저장 상태를 다시 확인하세요. 기기 토큰이 변경되었을 수 있습니다.");
      return reply;
    }
    function checked(scope, reply) {
      if (typeof reply.enabled !== "boolean" || typeof reply.saved !== "boolean" ||
          (reply.enabled ? (!reply.saved || typeof reply.grant_id !== "string" || !reply.grant_id) : reply.grant_id !== null)) {
        throw new Error("자동 확인 상태를 읽지 못했습니다.");
      }
      return {...reply, scope};
    }
    async function run(action) {
      if (busy) return;
      const scope = target(), mine = revision, prior = state, ref = token.value.trim();
      if (!scope) return;
      const current = () => mine === revision && target() && key(scope) === key(target()) &&
        (action !== "enable" || token.value.trim() === ref);
      const ensure = () => { if (!current()) throw new Error("선택한 계정이 바뀌었습니다."); };
      busy = true; message = action === "receive" ? "이 계정의 변경을 확인하는 중입니다." : ""; render();
      try {
        let reply = await locks.request("naru.autoSync." + key(scope), async () => {
          ensure();
          const now = checked(scope, await manage(scope, "auto_status"));
          ensure();
          if (action === "check") return now;
          if (!prior || prior.grant_id !== now.grant_id || prior.enabled !== now.enabled) throw new Error("자동 확인 설정이 바뀌었습니다. 상태를 다시 확인하세요.");
          if (action === "receive") {
            if (!now.enabled) throw new Error("이 계정의 자동 확인이 꺼져 있습니다.");
            return now;
          }
          if (action === "enable" && (!cloud.SAVED_REFERENCE.test(ref) || now.enabled)) throw new Error("저장된 기기 토큰을 먼저 선택하세요.");
          const metadata = await manage(scope, "status");
          ensure();
          if (!cloud.SAVED_REFERENCE.test(metadata.reference) || (action === "enable" && ref !== metadata.reference)) {
            throw new Error("기기 토큰이 바뀌었습니다. 저장 상태를 다시 확인하세요.");
          }
          if (action === "enable") {
            // Keep a durable wake scheduled even if the page closes just after the native save.
            if (!await chrome.alarms.get("naru-auto-sync")) await chrome.alarms.create("naru-auto-sync", {periodInMinutes:2});
            ensure();
          }
          const changed = await manage(scope, "auto_" + action, {expected_ref:metadata.reference});
          return checked(scope, changed);
        });
        if (action === "receive") {
          ensure();
          // The worker rechecks this grant under the same account lock.
          const response = await chrome.runtime.sendMessage({
            type: "naru:auto-sync-check-now", ...scope, grant_id: reply.grant_id,
          }).catch(() => null);
          if (!current()) return;
          reply = checked(scope, await manage(scope, "auto_status"));
          if (!current()) return;
          message = response?.ok !== true ? "확인을 완료하지 못했습니다. 계정 상태를 확인하고 다시 시도하세요." : "";
        } else if (action !== "check") {
          chrome.runtime.sendMessage({type:"naru:auto-sync-changed"}).catch(() => {});
        }
        if (!current()) return;
        const row = (await area.get(resultKey(scope)))[resultKey(scope)];
        if (!current()) return;
        state = reply; summary = row;
      } catch (error) {
        if (current()) { state = null; summary = null; message = error.message || "자동 확인을 처리하지 못했습니다."; }
      } finally { busy = false; render(); }
    }
    check.addEventListener("click", () => run("check"));
    receive.addEventListener("click", () => run("receive"));
    enable.addEventListener("click", () => run("enable"));
    disable.addEventListener("click", () => run("disable"));
    for (const field of [endpoint, account]) field.addEventListener("input", reset);
    token.addEventListener("input", render);
    for (const event of ["naru-sync-connection-changed","naru-auto-sync-credential-changed","pagehide"]) win.addEventListener(event, reset);
    chrome.storage.onChanged.addListener((changes, areaName) => {
      if (areaName !== "local" || !state) return;
      const change = changes[resultKey(state.scope)];
      if (change) { summary = change.newValue; render(); }
    });
    panel.hidden = false; render();
  }
  if (typeof module === "object" && module.exports) module.exports = {mount};
  else mount({doc:r.document, win:r, chrome:r.chrome, api:r.naruApi, cloud:r.NaruCloudSync});
})(typeof globalThis !== "undefined" ? globalThis : this);
