// Saved credentials are resolved by the native service. The sync inputs receive only the connection's reference.
/** @param {any} root */
(function (root) {
  "use strict";

  const r = /** @type {any} */ (root);

  const DEVICE_ID = /^[A-Za-z0-9_-]{1,64}$/;
  const FAILURE = "저장 정보를 처리하지 못했습니다. 저장 상태를 다시 확인하세요.";
  const HOST_ERRORS = new Set([
    "나루 서버 토큰을 확인하세요.",
    "저장한 동기화 자격 정보가 바뀌었습니다. 상태를 다시 확인하세요.",
    "이 서버와 계정에 저장한 기기 토큰이 없습니다.",
    "저장한 동기화 자격 정보가 너무 많습니다. 사용하지 않는 항목을 지운 뒤 다시 시도하세요.",
  ]);
  const sameServer = (a, b) => Boolean(a && b && a.endpoint === b.endpoint && a.account_id === b.account_id);

  function credentialOf(reply, referencePattern) {
    if (reply?.ok === true && reply.saved === false && reply.reference === null && reply.device_id === null) {
      return { saved: false, reference: null, device_id: null };
    }
    if (reply?.ok === true && reply.saved === true && typeof reply.reference === "string" && referencePattern.test(reply.reference) &&
        typeof reply.device_id === "string" && DEVICE_ID.test(reply.device_id)) {
      return { saved: true, reference: reply.reference, device_id: reply.device_id };
    }
    throw new Error(reply?.ok === false && HOST_ERRORS.has(reply.error) ? reply.error : FAILURE);
  }

  function mount({ doc, win, api, cloud }) {
    const $ = (id) => doc.getElementById(`sync-${id}`);
    const box = $("credential");
    if (!box || !cloud || typeof api?.command !== "function" || win.chrome?.extension?.inIncognitoContext === true) return;

    const endpoint = $("endpoint");
    const account = $("account");
    const token = $("token");
    const check = $("credential-check");
    const save = $("credential-save");
    const use = $("credential-use");
    const forget = $("credential-forget");
    const confirm = $("credential-confirm");
    const cancel = $("credential-cancel");
    const review = $("credential-review");
    const status = $("credential-status");
    const current = $("credential-current");
    let epoch = 0;
    let busy = false;
    let known = null;
    let active = null;
    let pending = null;
    let message = "";
    let settingToken = false;

    const server = () => {
      try { return cloud.serverOf({ endpoint: endpoint.value, account_id: account.value }); } catch { return null; }
    };
    const deviceToken = () => token.value.trim();
    const knownFor = (target) => sameServer(known?.target, target) ? known.credential : null;
    const activeFor = (target) => sameServer(active?.target, target) && active.reference === token.value ? active : null;

    function setToken(value) {
      if (token.value === value) return;
      token.value = value;
      settingToken = true;
      try { token.dispatchEvent(new win.Event("input", { bubbles: true })); } finally { settingToken = false; }
    }

    function clearActive() {
      active = null;
      if (cloud.SAVED_REFERENCE.test(deviceToken())) setToken("");
    }

    function render() {
      const target = server();
      const credential = knownFor(target);
      const auth = activeFor(target);
      const locked = busy || Boolean(pending) || !target;
      check.disabled = locked;
      save.disabled = locked || !credential || !cloud.RAW_TOKEN.test(deviceToken());
      use.disabled = locked || !credential?.saved || auth?.reference === credential.reference;
      forget.disabled = locked || !credential?.saved;
      review.hidden = !pending;
      confirm.disabled = !pending || busy;
      cancel.disabled = !pending || busy;
      const summary = !target ? "서버 주소와 계정 ID를 입력하세요."
        : !credential ? "이 서버와 계정의 저장 상태를 확인하세요."
          : credential.saved ? `이 프로필에 저장된 기기 ID: ${credential.device_id}` : "이 서버와 계정에 저장한 기기 토큰이 없습니다.";
      status.textContent = message ? `${message} ${summary}` : summary;
      current.textContent = auth ? "저장된 기기 토큰을 이 화면에서 사용 중입니다."
        : cloud.RAW_TOKEN.test(deviceToken()) ? "직접 입력한 기기 토큰을 사용 중입니다." : "";

      const replacing = pending?.operation === "save";
      $("credential-review-title").textContent = pending ? (replacing ? "저장된 기기 토큰을 교체할까요?" : "저장된 기기 토큰을 잊을까요?") : "";
      $("credential-review-target").textContent = pending ? `${pending.target.endpoint} · 계정 ${pending.target.account_id} · 저장된 기기 ${pending.deviceId}` : "";
      $("credential-review-note").textContent = pending ? (replacing
        ? `직접 입력한 ${pending.token.split(".", 1)[0]} 기기의 토큰으로 이 프로필에 저장된 토큰을 교체합니다.`
        : "이 프로필에 저장된 토큰을 지웁니다. 예약한 전송은 전송 대기열에서 별도로 취소할 수 있습니다.") : "";
      confirm.textContent = pending ? (replacing ? "저장된 기기 토큰 교체" : "저장된 기기 토큰 지우기") : "확인";
    }

    function contextChanged() {
      epoch += 1;
      known = null;
      pending = null;
      message = "";
      clearActive();
      render();
    }

    function tokenChanged() {
      if (settingToken) return;
      epoch += 1;
      pending = null;
      message = "";
      if (busy) known = null;
      if (!activeFor(server())) {
        if (cloud.SAVED_REFERENCE.test(deviceToken())) message = "저장한 토큰은 ‘저장된 기기 토큰 사용’을 눌러 불러오세요.";
        clearActive();
      }
      render();
    }

    async function run(operation, target, extra = {}) {
      const mine = epoch;
      const previous = knownFor(target);
      pending = null;
      busy = true;
      message = "저장 정보를 처리하는 중입니다.";
      render();
      try {
        const mutation = operation === "save" || operation === "forget";
        const send = () => {
          if (mine !== epoch || !sameServer(server(), target)) return null;
          return api.command({ type: "naru_sync_credential", operation, ...target, ...extra });
        };
        const lockKey = "naru.autoSync." + JSON.stringify([target.endpoint, target.account_id]);
        const reply = mutation && win.navigator?.locks ? await win.navigator.locks.request(lockKey, send) : await send();
        if (mutation && reply?.ok && win.chrome?.runtime?.sendMessage) {
          win.chrome.runtime.sendMessage({type:"naru:auto-sync-changed"}).catch(() => {});
          win.dispatchEvent(new win.Event("naru-auto-sync-credential-changed"));
        }
        if (mine !== epoch || !sameServer(server(), target)) return;
        const credential = credentialOf(reply, cloud.SAVED_REFERENCE);
        if ((operation === "save" && (!credential.saved || credential.device_id !== extra.token.split(".", 1)[0])) ||
            (operation === "forget" && credential.saved)) throw new Error(FAILURE);
        known = { target, credential };
        message = "";
        if (active && active.reference !== credential.reference) clearActive();
        if (operation === "save") {
          if (deviceToken() === extra.token) setToken("");
          message = "기기 토큰을 저장했습니다. ‘저장된 기기 토큰 사용’을 눌러 사용하세요.";
        } else if (operation === "forget") {
          clearActive();
          message = "이 프로필에 저장된 기기 토큰을 지웠습니다.";
        } else if (operation === "use" && credential.saved) {
          if (previous.reference === credential.reference && previous.device_id === credential.device_id) {
            active = { target, reference: credential.reference };
            setToken(credential.reference);
          } else {
            clearActive();
            message = "저장된 기기가 바뀌었습니다. 기기 ID를 확인한 뒤 다시 선택하세요.";
          }
        }
      } catch (error) {
        if (mine !== epoch || !sameServer(server(), target)) return;
        known = null;
        clearActive();
        message = HOST_ERRORS.has(error?.message) ? error.message : FAILURE;
      } finally {
        if (mine !== epoch || !sameServer(server(), target)) message = "";
        busy = false;
        render();
      }
    }

    function startReview(operation, target, credential, manualToken) {
      pending = { operation, target, reference: credential.reference, deviceId: credential.device_id, token: manualToken };
      message = "";
      render();
      confirm.focus();
    }

    check.addEventListener("click", () => {
      const target = server();
      if (!busy && !pending && target) return run("status", target);
    });
    save.addEventListener("click", () => {
      const target = server();
      const credential = knownFor(target);
      const manualToken = deviceToken();
      if (busy || pending || !credential || !cloud.RAW_TOKEN.test(manualToken)) return;
      if (!credential.saved) return run("save", target, { token: manualToken, expected_ref: null });
      startReview("save", target, credential, manualToken);
    });
    use.addEventListener("click", () => {
      const target = server();
      if (!busy && !pending && knownFor(target)?.saved) return run("use", target);
    });
    forget.addEventListener("click", () => {
      const target = server();
      const credential = knownFor(target);
      if (!busy && !pending && credential?.saved) startReview("forget", target, credential);
    });
    confirm.addEventListener("click", () => {
      if (!pending || busy) return;
      const action = pending;
      const target = server();
      if (!sameServer(action.target, target) || knownFor(target)?.reference !== action.reference ||
          (action.operation === "save" && deviceToken() !== action.token)) {
        contextChanged();
        return;
      }
      const extra = { expected_ref: action.reference };
      if (action.operation === "save") extra.token = action.token;
      return run(action.operation, target, extra);
    });
    cancel.addEventListener("click", () => {
      if (!pending || busy) return;
      const button = pending.operation === "save" ? save : forget;
      pending = null;
      render();
      button.focus();
    });
    endpoint.addEventListener("input", contextChanged);
    account.addEventListener("input", contextChanged);
    token.addEventListener("input", tokenChanged);
    win.addEventListener("naru-sync-connection-changed", contextChanged);
    win.addEventListener("pagehide", contextChanged);
    box.hidden = false;
    render();
  }

  if (typeof module === "object" && module.exports) module.exports = { mount };
  else mount({ doc: r.document, win: r, api: r.naruApi, cloud: r.NaruCloudSync });
})(globalThis);
