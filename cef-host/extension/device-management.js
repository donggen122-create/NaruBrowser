// Credentials live in page memory. Explicit confirmation generates and sends a secret, and the credential
// controls show or copy it after a verified server reply.
/** @param {any} root */
(function (root) {
  "use strict";

  const r = /** @type {any} */ (root);

  const ID = /^[A-Za-z0-9_-]{1,64}$/;
  const ADMIN_TOKEN = /^[A-Za-z0-9_-]{43}$/;
  // The last character of a canonical 32-byte base64url value has two zero padding bits.
  const ACCESS_TOKEN = /^[A-Za-z0-9_-]{42}[AEIMQUYcgkosw048]$/;
  const CONTROL = /[\u0000-\u001f\u007f-\u009f]/g;
  const MAX_LABEL = 80;
  const MAX_LABEL_BYTES = 80;
  const MAX_DEVICES = 256;
  const BAD_REPLY = "서버 응답을 확인할 수 없습니다.";
  const RECOVERY_AUTH_ERROR = "서버 주소, 계정 ID, 복구 키를 확인하세요.";

  class DeviceError extends Error {}
  /** @type {(message: string) => never} */
  const fail = (message) => { throw new DeviceError(message); };

  // Same origin/account rules as conversation-share.js `targetOf` and remote-tasks.js `connection`
  // (those files mount their own screens when loaded in a page, so the rules are restated here and kept in step by tests).
  function targetOf(input) {
    let endpoint;
    try { endpoint = new URL(String(input.endpoint).trim()); } catch { fail("나루 서버 주소를 입력하세요."); }
    const loopback = endpoint.hostname === "localhost" || endpoint.hostname === "[::1]" ||
      /^127\.(?:\d{1,3}\.){2}\d{1,3}$/.test(endpoint.hostname);
    if ((endpoint.protocol !== "https:" && !(endpoint.protocol === "http:" && loopback)) ||
        endpoint.username || endpoint.password || endpoint.pathname !== "/" ||
        endpoint.search || endpoint.hash || endpoint.origin !== endpoint.href.slice(0, -1)) {
      fail("경로가 없는 HTTPS 서버 주소를 입력하세요. 개발 서버에는 로컬 HTTP 주소를 쓸 수 있습니다.");
    }
    const account_id = String(input.account_id).trim();
    if (!ID.test(account_id)) fail("계정 ID는 영문, 숫자, 밑줄, 붙임표 1~64자로 입력하세요.");
    return { endpoint: endpoint.origin, account_id };
  }

  const secretOf = (value) => {
    const secret = String(value).trim();
    if (!ADMIN_TOKEN.test(secret)) fail("계정 관리자 비밀값을 확인하세요.");
    return secret;
  };

  function labelOf(label, id) {
    const text = typeof label === "string" ? label.replace(CONTROL, " ").trim() : "";
    return Array.from(text || id).slice(0, MAX_LABEL).join("");
  }

  function devicesOf(body) {
    if (!Array.isArray(body?.devices) || body.devices.length > MAX_DEVICES) fail(BAD_REPLY);
    const seen = new Set();
    return body.devices.map((item) => {
      if (!item || !ID.test(item.id) || typeof item.revoked !== "boolean" || seen.has(item.id)) fail(BAD_REPLY);
      seen.add(item.id);
      return { id: item.id, label: labelOf(item.label, item.id), revoked: item.revoked };
    });
  }

  function statusError(status, action) {
    if ([401, 403, 404].includes(status)) return new DeviceError("서버 주소, 계정 ID, 관리자 비밀값을 확인하세요.");
    if (status === 429) return new DeviceError("서버가 바쁩니다. 잠시 후 다시 시도하세요.");
    return new DeviceError(`나루 서버가 ${action}을(를) 처리하지 못했습니다.`);
  }

  function registrationOf(input) {
    const id = input.id.trim();
    const label = input.label.trim();
    if (!ID.test(id)) fail("기기 ID는 영문, 숫자, 밑줄, 붙임표 1~64자로 입력하세요.");
    if (!label || /[\p{Cc}\p{Cs}]/u.test(input.label)) fail("제어 문자를 빼고 기기 이름을 입력하세요.");
    if (new TextEncoder().encode(label).length > MAX_LABEL_BYTES) {
      fail("기기 이름은 UTF-8 기준 80바이트까지 입력할 수 있습니다. 한글 한 글자는 보통 3바이트입니다.");
    }
    return { id, label };
  }

  function newSecret(crypto, failure) {
    const bytes = new Uint8Array(32);
    try { crypto.getRandomValues(bytes); } catch { fail(failure); }
    return btoa(String.fromCharCode(...bytes)).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
  }

  function accountActionRejection({ status, body }, wasRetry, recovering) {
    if (recovering) {
      if (wasRetry) return "";
      if ([401, 403, 404].includes(status)) return RECOVERY_AUTH_ERROR;
      if ([400, 409].includes(status)) return "서버가 계정 복구 요청을 거부했습니다. 복구 정보를 다시 확인하세요.";
      return "";
    }
    if (status === 409) return "이미 사용 중인 계정 ID입니다. 기존 계정에 연결하거나 다른 ID로 만드세요.";
    if (status === 507 && body?.error === "account_capacity") return "이 서버에서 만들 수 있는 계정 수 한도에 도달했습니다.";
    if (!wasRetry && status === 400) return "서버가 계정 정보를 거부했습니다. 계정 ID를 확인한 뒤 다시 시도하세요.";
    if (!wasRetry && [401, 403, 404].includes(status)) return "서버 주소와 초기 설정 비밀을 확인하세요.";
    return "";
  }

  function recoveryStatusOf(body, id) {
    if (body?.id !== id || typeof body?.enabled !== "boolean" || !Number.isSafeInteger(body.version) || body.version < 0) return null;
    return { enabled: body.enabled, version: body.version };
  }

  function registrationRejection(reply, wasRetry) {
    const { status, body } = reply;
    if (status === 409) {
      return body?.error === "device_revoked" ? "폐기된 기기 ID입니다. 다른 ID로 등록하세요."
        : "이미 등록된 기기 ID입니다. 다른 ID로 등록하세요.";
    }
    if (status === 400 && body?.error === "invalid_label") return "서버가 기기 이름을 거부했습니다. 이름을 다시 확인하세요.";
    if (status === 400 && !wasRetry) return "서버가 기기 등록 정보를 거부했습니다. 등록 내용을 다시 확인하세요.";
    if (status === 507 && body?.error === "device_capacity") return "이 계정은 등록할 수 있는 기기 수 한도에 도달했습니다.";
    if (!wasRetry && [401, 403, 404].includes(status)) return statusError(status, "기기 등록").message;
    return "";
  }

  // `command` is naruApi.command. The returned object is the whole behaviour of the screen, apart from drawing it.
  function createManager(command, crypto = root.crypto) {
    let epoch = 0;     // bumped by connect and disconnect: anything started under an older value is dropped
    let busy = false;  // one server call at a time; a second press while it runs does nothing
    let session = null;
    let devices = [];
    let selected = null;
    let review = null;
    let registration = null;
    let registered = null;
    let accountCreation = null;
    let createdAccount = null;
    let recoveryKeyState = null;
    let recoveryKeyDraft = null;
    let issuedRecoveryKey = null;

    function discardRegistration() {
      if (registration) registration.secret = "";
      registration = null;
    }

    function discardAccountDraft() {
      if (accountCreation) {
        accountCreation.credential = "";
        accountCreation.secret = "";
      }
      accountCreation = null;
    }

    function clearAccountCreation() {
      if (busy && (accountCreation || createdAccount)) {
        epoch += 1;
        busy = false;
      }
      discardAccountDraft();
      if (createdAccount) createdAccount.token = "";
      createdAccount = null;
    }

    async function call(sess, operation, extra) {
      const reply = await command({
        type: "naru_device_request", endpoint: sess.endpoint, account_id: sess.account_id,
        token: sess.token, operation, ...extra,
      });
      if (!reply || reply.ok !== true || !Number.isInteger(reply.status)) {
        fail(reply && typeof reply.error === "string" && reply.error ? reply.error
          : "나루 서버에 연결하지 못했습니다. 서버 주소와 연결 상태를 확인하세요.");
      }
      return reply;
    }

    async function write(sess, operation, extra) {
      try { return await call(sess, operation, extra); } catch { return null; }
    }

    async function read(sess) {
      const reply = await call(sess, "device_list");
      if (reply.status !== 200) throw statusError(reply.status, "기기 목록 읽기");
      return devicesOf(reply.body);
    }

    function adopt(list) {
      devices = list;
      if (selected && !list.some((d) => d.id === selected && !d.revoked)) { selected = null; review = null; }
      if (registered && list.some((d) => d.id === registered.id && d.revoked)) registered = null;
    }

    const snapshot = () => ({
      connected: Boolean(session), busy,
      account_id: session?.account_id || "", endpoint: session?.endpoint || "",
      devices: devices.map((d) => ({ ...d })), selected, review: review ? { ...review } : null,
      registrationReview: registration?.review || null,
      registrationRetry: Boolean(registration?.secret), registrationReady: Boolean(registered),
      accountReview: accountCreation?.review || null,
      accountRetry: Boolean(accountCreation?.secret), accountReady: Boolean(createdAccount),
      recoveryKeyState: recoveryKeyState ? { ...recoveryKeyState } : null,
      recoveryKeyReview: recoveryKeyDraft?.review || null,
      recoveryKeyRetry: Boolean(recoveryKeyDraft?.secret), recoveryKeyReady: Boolean(issuedRecoveryKey),
    });

    async function openSession(sess) {
      const mine = ++epoch;
      busy = true;
      try {
        const list = await read(sess);
        if (mine !== epoch) return { stale: true };
        session = sess;
        if (createdAccount === sess) createdAccount = null;
        adopt(list);
        return { stale: false };
      } catch (error) {
        if (mine !== epoch) return { stale: true };
        throw error;
      } finally { if (mine === epoch) busy = false; }
    }

    async function connect(input) {
      if (busy || session) fail("이미 연결되어 있습니다.");
      clearAccountCreation();
      return openSession({ ...targetOf(input), token: secretOf(input.secret) });
    }

    async function connectCreatedAccount() {
      if (busy) return { stale: true };
      if (!createdAccount || session) fail("이 화면에서 만든 계정을 먼저 확인하세요.");
      try {
        return await openSession(createdAccount);
      } catch {
        fail("새 계정에 연결하지 못했습니다. 서버 연결을 확인하고 다시 시도하세요.");
      }
    }

    function disconnect() {
      epoch += 1;
      busy = false;
      session = null;
      devices = [];
      selected = null;
      review = null;
      discardRegistration();
      registered = null;
      clearAccountCreation();
      clearRecoveryKey();
      recoveryKeyState = null;
    }

    async function refresh() {
      if (!session) fail("먼저 서버에 연결하세요.");
      if (busy) return { stale: true };
      const mine = epoch;
      busy = true;
      try {
        const list = await read(session);
        if (mine !== epoch) return { stale: true };
        adopt(list);
        return { stale: false };
      } finally { if (mine === epoch) busy = false; }
    }

    function select(id) {
      if (!session || busy) return;
      if (!devices.some((d) => d.id === id && !d.revoked)) fail("폐기할 수 있는 기기를 선택하세요.");
      if (selected !== id) review = null;
      selected = id;
    }

    // Shows what a confirmation would revoke. Nothing is sent.
    function prepare() {
      if (!session || busy) fail("먼저 서버에 연결하세요.");
      const device = devices.find((d) => d.id === selected && !d.revoked);
      if (!device) fail("폐기할 기기를 선택하세요.");
      review = { endpoint: session.endpoint, account_id: session.account_id, id: device.id, label: device.label };
      return { ...review };
    }

    function cancel() { review = null; }

    function prepareAccountAction(input, operation, inputCredential) {
      if (session || busy || accountCreation || createdAccount) fail("현재 연결이나 계정 화면을 닫고 다시 시도하세요.");
      const target = targetOf(input);
      const credential = String(inputCredential).trim();
      if (!ACCESS_TOKEN.test(credential)) fail(operation === "account_recover" ? RECOVERY_AUTH_ERROR : "서버의 초기 설정 비밀을 확인하세요.");
      accountCreation = { review: Object.freeze(target), operation, credential, secret: "" };
      return accountCreation.review;
    }

    const prepareAccountCreation = (input) => prepareAccountAction(input, "account_create", input.bootstrap);
    const prepareAccountRecovery = (input) => prepareAccountAction(input, "account_recover", input.recoveryKey);

    const accountCreationSecret = () => createdAccount?.token || "";

    async function confirmAccountCreation(shown) {
      if (busy) return { stale: true };
      const draft = accountCreation;
      if (!draft || shown !== draft.review) fail("계정 정보를 다시 확인하세요.");
      const recovering = draft.operation === "account_recover";
      const action = recovering ? "계정 복구" : "계정 만들기";
      const authError = recovering ? RECOVERY_AUTH_ERROR : "서버 주소와 초기 설정 비밀을 확인하세요.";
      const wasRetry = Boolean(draft.secret);
      if (!wasRetry) {
        const secret = newSecret(crypto, "관리자 비밀값을 만들지 못했습니다. 나루를 다시 열어 시도하세요.");
        if (secret === draft.credential) fail(`다른 관리자 비밀값이 필요합니다. ${action}를 다시 눌러 주세요.`);
        draft.secret = secret;
      }
      const mine = epoch;
      busy = true;
      try {
        const body = recovering ? { admin_secret: draft.secret } : { account_id: shown.account_id, admin_secret: draft.secret };
        const reply = await write({ ...shown, token: draft.credential }, draft.operation, { body });
        if (mine !== epoch) return { stale: true };
        // The server may have committed before losing the reply. Keep both credentials for an explicit retry.
        if (!reply) return { stale: false, error: `${action} 응답을 받지 못했습니다. ${action} 재시도를 누르세요.` };
        const successStatus = recovering ? reply.status === 200 : [200, 201].includes(reply.status);
        const status = recovering ? recoveryStatusOf(reply.body, shown.account_id) : null;
        const verified = recovering ? status?.enabled === false && status.version > 0 : reply.body?.id === shown.account_id;
        if (successStatus && verified) {
          createdAccount = { ...shown, token: draft.secret };
          discardAccountDraft();
          return { stale: false, ok: true };
        }
        const unauthorized = [401, 403, 404].includes(reply.status);
        const rejection = accountActionRejection(reply, wasRetry, recovering);
        if (rejection) {
          discardAccountDraft();
          return { stale: false, error: rejection };
        }
        const error = unauthorized ? authError : successStatus ? BAD_REPLY : statusError(reply.status, action).message;
        return { stale: false, error: `${error} 같은 요청으로 ${action}를 재시도할 수 있습니다.` };
      } finally { if (mine === epoch) busy = false; }
    }

    function discardRecoveryKeyDraft() {
      if (recoveryKeyDraft) recoveryKeyDraft.secret = "";
      recoveryKeyDraft = null;
    }

    function clearRecoveryKey() {
      if (busy) return;
      if (recoveryKeyDraft?.secret) recoveryKeyState = null;
      discardRecoveryKeyDraft();
      issuedRecoveryKey = null;
    }

    const recoveryKeySecret = () => issuedRecoveryKey?.secret || "";

    async function readRecoveryKey() {
      if (!session) fail("먼저 서버에 연결하세요.");
      if (busy || recoveryKeyDraft) return { stale: true };
      const sess = session;
      const mine = epoch;
      busy = true;
      recoveryKeyState = null;
      try {
        let reply;
        try { reply = await call(sess, "recovery_key_status"); } catch {
          if (mine !== epoch) return { stale: true };
          fail("복구 키 상태를 읽지 못했습니다. 서버 연결을 확인하고 다시 시도하세요.");
        }
        if (mine !== epoch) return { stale: true };
        if (reply.status === 404) fail("복구 키를 사용하려면 서버 키트를 베타65 이상으로 업데이트하세요.");
        if (reply.status !== 200) throw statusError(reply.status, "복구 키 상태 확인");
        const status = recoveryStatusOf(reply.body, sess.account_id);
        if (!status) fail(BAD_REPLY);
        recoveryKeyState = status;
        if (issuedRecoveryKey && (!status.enabled || status.version !== issuedRecoveryKey.version)) issuedRecoveryKey = null;
        return { stale: false };
      } finally { if (mine === epoch) busy = false; }
    }

    function prepareRecoveryKey() {
      if (!session || !recoveryKeyState || busy) fail("복구 키 상태를 먼저 확인하세요.");
      if (recoveryKeyDraft || issuedRecoveryKey) fail("현재 복구 키 화면을 닫고 다시 시도하세요.");
      if (recoveryKeyState.version === Number.MAX_SAFE_INTEGER) fail("이 계정의 복구 키 버전 한도에 도달했습니다.");
      const { endpoint, account_id } = session;
      const review = Object.freeze({ endpoint, account_id, ...recoveryKeyState });
      recoveryKeyDraft = { review, secret: "" };
      return review;
    }

    async function confirmRecoveryKey(shown) {
      if (busy) return { stale: true };
      const draft = recoveryKeyDraft;
      if (!session || !draft || shown !== draft.review) fail("복구 키 발급 정보를 다시 확인하세요.");
      const wasRetry = Boolean(draft.secret);
      if (!wasRetry) {
        const secret = newSecret(crypto, "복구 키를 만들지 못했습니다. 나루를 다시 열어 시도하세요.");
        if (secret === session.token) fail("다른 복구 키가 필요합니다. 복구 키 발급을 다시 눌러 주세요.");
        draft.secret = secret;
      }
      const mine = epoch;
      busy = true;
      try {
        const reply = await write(session, "recovery_key_set", {
          body: { expected_version: shown.version, recovery_secret: draft.secret },
        });
        if (mine !== epoch) return { stale: true };
        if (!reply) return { stale: false, error: "키 발급 응답을 받지 못했습니다. 복구 키 발급 재시도를 누르세요." };
        const status = recoveryStatusOf(reply.body, shown.account_id);
        if (reply.status === 200 && status?.enabled === true && status.version === shown.version + 1) {
          recoveryKeyState = status;
          issuedRecoveryKey = { secret: draft.secret, version: status.version };
          discardRecoveryKeyDraft();
          return { stale: false, ok: true };
        }
        if (reply.status === 409 || (!wasRetry && [400, 401, 403, 404].includes(reply.status))) {
          discardRecoveryKeyDraft();
          recoveryKeyState = null;
          const error = reply.status === 409 ? "복구 키 상태가 바뀌었습니다. 상태를 다시 확인한 뒤 발급을 진행하세요."
            : statusError(reply.status, "복구 키 발급").message;
          return { stale: false, error };
        }
        const error = reply.status === 200 ? BAD_REPLY : statusError(reply.status, "복구 키 발급").message;
        return { stale: false, error: `${error} 같은 요청으로 복구 키 발급을 재시도할 수 있습니다.` };
      } finally { if (mine === epoch) busy = false; }
    }

    function prepareRegistration(input) {
      if (!session || busy) fail("먼저 서버에 연결하세요.");
      if (registration || registered) fail("현재 등록 화면을 닫고 다시 시도하세요.");
      const { endpoint, account_id } = session;
      registration = { review: Object.freeze({ endpoint, account_id, ...registrationOf(input) }), secret: "" };
      return registration.review;
    }

    function clearRegistration() {
      if (busy) return;
      discardRegistration();
      registered = null;
    }

    const registrationToken = () => registered?.token || "";

    async function confirmRegistration(shown) {
      if (busy) return { stale: true };
      const draft = registration;
      if (!session || !draft || shown !== draft.review) fail("등록 정보를 다시 확인하세요.");
      const wasRetry = Boolean(draft.secret);
      if (!wasRetry) draft.secret = newSecret(crypto, "기기 토큰을 만들지 못했습니다. 나루를 다시 열어 시도하세요.");
      const mine = epoch;
      busy = true;
      try {
        const reply = await write(session, "device_register", {
          object_id: shown.id, body: { label: shown.label, device_secret: draft.secret },
        });
        if (mine !== epoch) return { stale: true };
        if (!reply) return { stale: false, error: "등록 응답을 받지 못했습니다. 등록 재시도를 누르세요." };
        if ([200, 201].includes(reply.status) && reply.body?.id === shown.id) {
          registered = { id: shown.id, token: `${shown.id}.${draft.secret}` };
          discardRegistration();
          return { stale: false, ok: true };
        }
        const rejection = registrationRejection(reply, wasRetry);
        if (rejection) {
          discardRegistration();
          return { stale: false, error: rejection };
        }
        const error = [200, 201].includes(reply.status) ? BAD_REPLY : statusError(reply.status, "기기 등록").message;
        return { stale: false, error: `${error} 같은 요청으로 등록을 재시도할 수 있습니다.` };
      } finally { if (mine === epoch) busy = false; }
    }

    // `shown` is what the owner saw. It must still be the current selection on the current connection.
    async function confirm(shown) {
      if (busy) return { stale: true };
      if (!session || !review || !shown || selected !== review.id ||
          shown.id !== review.id || shown.account_id !== review.account_id || shown.endpoint !== review.endpoint ||
          shown.label !== review.label) {
        fail("선택한 기기가 바뀌었습니다. 다시 확인하세요.");
      }
      const target = review;
      const sess = session;
      const mine = epoch;
      review = null; // one confirmation sends at most one request
      busy = true;
      /** @type {any} */
      let outcome;
      try {
        let reply;
        try { reply = await call(sess, "device_revoke", { object_id: target.id }); } catch (error) {
          if (mine !== epoch) return { stale: true };
          outcome = { ok: false, error: error.message };
        }
        if (mine !== epoch) return { stale: true };
        if (reply) {
          const done = reply.status === 200 && reply.body?.id === target.id && reply.body?.revoked === true;
          if (done && registered?.id === target.id) registered = null;
          outcome = done ? { ok: true } : { ok: false, error: reply.status === 200 ? BAD_REPLY : statusError(reply.status, "기기 폐기").message };
        }
        // The list is read again either way; success is claimed only for a verified reply.
        try {
          const list = await read(sess);
          if (mine !== epoch) return { stale: true };
          adopt(list);
          const now = devices.find((d) => d.id === target.id);
          outcome.revoked = Boolean(now?.revoked);
          if (!outcome.ok && outcome.revoked) outcome.already = true;
        } catch (error) {
          if (mine !== epoch) return { stale: true };
          outcome.refreshError = error.message;
        }
        return { stale: false, label: target.label, id: target.id, ...outcome };
      } finally { if (mine === epoch) busy = false; }
    }

    return { snapshot, connect, disconnect, refresh, select, prepare, cancel, confirm,
      prepareAccountCreation, prepareAccountRecovery, confirmAccountCreation, clearAccountCreation, accountCreationSecret, connectCreatedAccount,
      readRecoveryKey, prepareRecoveryKey, confirmRecoveryKey, recoveryKeySecret, clearRecoveryKey,
      prepareRegistration, clearRegistration, confirmRegistration, registrationToken };
  }

  function mount({ doc, win, command }) {
    const $ = (id) => doc.getElementById(id);
    const manager = createManager(command, win.crypto);

    function message(kind, text) {
      $("error").textContent = kind === "error" ? text : "";
      $("status").textContent = kind === "status" ? text : "";
    }

    function registrationMessage(kind, text) {
      $("register-error").textContent = kind === "error" ? text : "";
      $("register-status").textContent = kind === "status" ? text : "";
    }

    function accountCreationMessage(kind, text) {
      $("account-create-error").textContent = kind === "error" ? text : "";
      $("account-create-status").textContent = kind === "status" ? text : "";
    }

    function recoveryKeyMessage(kind, text) {
      $("recovery-key-error").textContent = kind === "error" ? text : "";
      $("recovery-key-status").textContent = kind === "status" ? text : "";
    }

    let accountMode = null;
    let accountShown = null;
    let accountSecretAccessed = false;
    const markAccountSecretAccessed = () => { accountSecretAccessed = true; };
    function renderAccountCreation(state) {
      accountShown = state.accountReview;
      const accountCreating = Boolean(accountMode);
      const recovering = accountMode === "recover";
      $("admin-secret-field").hidden = accountCreating;
      $("secret").disabled = accountCreating;
      $("connection-actions").hidden = accountCreating;
      $("account-create-start").hidden = state.connected;
      $("account-create-start").disabled = state.busy;
      $("account-recover-start").hidden = state.connected;
      $("account-recover-start").disabled = state.busy;
      $("account-create-section").hidden = !accountCreating;
      $("account-create-title").textContent = recovering ? "복구 키로 계정 복구" : "첫 계정 만들기";
      $("account-access-initial-label").textContent = recovering ? "복구 키" : "초기 설정 비밀";
      $("account-create-bootstrap-help").textContent = recovering
        ? "위에 서버 주소와 계정 ID를 입력하고 보관한 복구 키를 입력하세요."
        : "위에 서버 주소와 만들 계정 ID를 입력한 뒤, 서버 시작 때 받은 초기 설정 비밀을 입력하세요.";
      $("account-create-form").hidden = Boolean(accountShown) || state.accountReady;
      $("account-create-bootstrap").disabled = state.busy;
      $("account-create-review").disabled = state.busy;
      $("account-create-review-section").hidden = !accountShown;
      $("account-access-review-title").textContent = recovering ? "이 계정을 복구할까요?" : "이 계정을 만들까요?";
      $("account-create-review-server").textContent = accountShown?.endpoint || "";
      $("account-create-review-account").textContent = accountShown?.account_id || "";
      $("account-create-confirm").disabled = state.busy || !accountShown;
      const confirm = recovering ? ["이 계정 복구", "계정 복구 재시도"] : ["이 계정 만들기", "계정 만들기 재시도"];
      $("account-create-confirm").textContent = state.busy ? "처리 중" : confirm[state.accountRetry ? 1 : 0];
      $("account-recover-effects").hidden = !recovering;
      $("account-recover-next").hidden = !recovering;
      $("account-create-retry-note").hidden = state.busy || !state.accountRetry;
      $("account-create-retry-note").textContent = recovering
        ? "재시도하면 앞서 보낸 요청을 그대로 다시 보냅니다. 지금 취소하면 이미 교체됐을 수 있는 관리자 비밀값을 이 화면에서 복구할 수 없습니다."
        : "재시도하면 앞서 보낸 요청을 그대로 다시 보냅니다. 지금 취소하면 이미 만들어졌을 수 있는 계정의 관리자 비밀값을 이 화면에서 복구할 수 없습니다.";
      $("account-create-output").hidden = !state.accountReady;
      $("account-create-cancel").disabled = state.busy;
      $("account-create-cancel").textContent = state.accountReady ? "비밀값 지우고 닫기" : "취소";
      if (!state.accountReady) {
        accountSecretAccessed = false;
        $("account-create-secret").value = "";
      }
      $("account-create-connect").disabled = state.busy || !accountSecretAccessed;
      $("account-create-secret-field").hidden = !$("account-create-secret").value;
    }

    let recoveryKeyOpen = false;
    let recoveryKeyShown = null;
    function renderRecoveryKeys(state) {
      recoveryKeyShown = state.recoveryKeyReview;
      const status = state.recoveryKeyState;
      $("recovery-key-section").hidden = !state.connected;
      $("recovery-key-manage").hidden = recoveryKeyOpen;
      $("recovery-key-manage").disabled = state.busy;
      $("recovery-key-panel").hidden = !recoveryKeyOpen;
      $("recovery-key-summary").textContent = status ? (status.enabled ? "복구 키 사용 중" : "복구 키 미발급") : "";
      $("recovery-key-read").disabled = state.busy || Boolean(recoveryKeyShown);
      $("recovery-key-review").disabled = state.busy || !status || Boolean(recoveryKeyShown) || state.recoveryKeyReady;
      $("recovery-key-review").textContent = status?.enabled ? "복구 키 재발급 확인" : "복구 키 발급 확인";
      $("recovery-key-review-section").hidden = !recoveryKeyShown;
      $("recovery-key-review-server").textContent = recoveryKeyShown?.endpoint || "";
      $("recovery-key-review-account").textContent = recoveryKeyShown?.account_id || "";
      $("recovery-key-confirm").disabled = state.busy || !recoveryKeyShown;
      $("recovery-key-confirm").textContent = state.busy ? "처리 중" : state.recoveryKeyRetry ? "복구 키 발급 재시도" : "새 복구 키 발급";
      $("recovery-key-cancel").disabled = state.busy || !recoveryKeyShown;
      $("recovery-key-retry-note").hidden = state.busy || !state.recoveryKeyRetry;
      $("recovery-key-output").hidden = !state.recoveryKeyReady;
      $("recovery-key-clear").disabled = state.busy;
      if (!state.recoveryKeyReady) $("recovery-key-secret").value = "";
      $("recovery-key-secret-field").hidden = !$("recovery-key-secret").value;
    }

    let registrationShown = null;
    function renderRegistration(state) {
      registrationShown = state.registrationReview;
      $("register-section").hidden = !state.connected;
      $("register-form").hidden = Boolean(registrationShown) || state.registrationReady;
      $("register-inputs").disabled = state.busy;
      $("register-review-section").hidden = !registrationShown;
      $("register-review-server").textContent = registrationShown?.endpoint || "";
      $("register-review-account").textContent = registrationShown?.account_id || "";
      $("register-review-id").textContent = registrationShown?.id || "";
      $("register-review-label").textContent = registrationShown?.label || "";
      $("register-confirm").disabled = state.busy || !registrationShown;
      $("register-confirm").textContent = state.busy ? "처리 중" : state.registrationRetry ? "등록 재시도" : "이 기기 등록";
      $("register-cancel").disabled = state.busy || !registrationShown;
      $("register-cancel").textContent = state.registrationRetry ? "등록 시도 지우기" : "취소";
      $("register-retry-note").hidden = state.busy || !state.registrationRetry;
      $("register-output").hidden = !state.registrationReady;
      if (!state.registrationReady) $("register-token").value = "";
      $("register-token-field").hidden = !$("register-token").value;
    }

    function render() {
      const state = manager.snapshot();
      $("connect").disabled = state.connected || state.busy;
      $("disconnect").disabled = !state.connected;
      $("connection-inputs").disabled = state.connected || state.busy || Boolean(state.accountReview) || state.accountReady;
      $("connected").textContent = state.connected ? `${state.account_id} · ${state.endpoint}` : "";
      renderAccountCreation(state);
      renderRecoveryKeys(state);
      renderRegistration(state);
      $("devices-section").hidden = !state.connected;
      $("refresh").disabled = state.busy;
      $("review").disabled = state.busy || !state.selected;
      const list = $("device-list");
      list.replaceChildren();
      for (const device of state.devices) {
        const row = doc.createElement("li");
        const label = doc.createElement("label");
        const radio = doc.createElement("input");
        radio.type = "radio"; radio.name = "device"; radio.value = device.id;
        radio.checked = device.id === state.selected;
        radio.disabled = device.revoked || state.busy;
        radio.dataset.deviceId = device.id;
        const text = doc.createElement("span");
        text.textContent = `${device.label} (${device.id}) · ${device.revoked ? "폐기됨" : "사용 중"}`;
        label.append(radio, text);
        row.append(label);
        list.append(row);
      }
      $("empty").hidden = state.devices.length > 0;
      const review = state.review;
      $("review-section").hidden = !review;
      $("review-account").textContent = review ? review.account_id : "";
      $("review-server").textContent = review ? review.endpoint : "";
      $("review-id").textContent = review ? review.id : "";
      $("review-label").textContent = review ? review.label : "";
      $("confirm").disabled = state.busy || !review;
      $("cancel").disabled = state.busy || !review;
    }

    let reviewed = null;
    function act(fn, report = message) {
      return async (event) => {
        event?.preventDefault();
        report("error", "");
        let focus;
        try { focus = await fn(); } catch (error) { report("error", String(error.message || error)); }
        render();
        if (focus) $(focus).focus();
      };
    }
    const done = (result, text) => { if (!result.stale) message("status", text); };

    function clearConnection() {
      manager.disconnect();
      reviewed = null;
      $("secret").value = "";
      closeAccountCreation();
      recoveryKeyOpen = false;
      recoveryKeyMessage("status", "");
      $("register-id").value = "";
      $("register-label").value = "";
      registrationMessage("status", "");
    }

    const connectionTarget = () => ({ endpoint: $("endpoint").value, account_id: $("account").value });

    function closeAccountCreation() {
      accountMode = null;
      $("account-create-bootstrap").value = "";
      accountCreationMessage("status", "");
    }

    $("connect-form").addEventListener("submit", act(async () => {
      if (accountMode) return;
      const input = { ...connectionTarget(), secret: $("secret").value };
      $("secret").value = "";
      const pending = manager.connect(input);
      render();
      done(await pending, "기기 목록을 읽었습니다.");
    }));
    $("disconnect").addEventListener("click", act(async () => {
      clearConnection();
      message("status", "연결을 해제했습니다.");
    }));
    function startAccountAction(mode) {
      return act(() => {
        const state = manager.snapshot();
        if (state.connected || state.busy || accountMode) return;
        accountMode = mode;
        $("secret").value = "";
        message("status", "");
        if (!$("endpoint").value) return "endpoint";
        if (!$("account").value) return "account";
        return "account-create-bootstrap";
      }, accountCreationMessage);
    }
    $("account-create-start").addEventListener("click", startAccountAction("create"));
    $("account-recover-start").addEventListener("click", startAccountAction("recover"));
    for (const id of ["endpoint", "account"]) {
      $(id).addEventListener("input", () => {
        if (!accountMode) return;
        manager.clearAccountCreation();
        $("account-create-bootstrap").value = "";
        accountCreationMessage("status", "");
        render();
      });
    }
    $("account-create-form").addEventListener("submit", act(() => {
      if (!accountMode) return;
      const credential = $("account-create-bootstrap").value;
      $("account-create-bootstrap").value = "";
      if (accountMode === "recover") manager.prepareAccountRecovery({ ...connectionTarget(), recoveryKey: credential });
      else manager.prepareAccountCreation({ ...connectionTarget(), bootstrap: credential });
      return "account-create-confirm";
    }, accountCreationMessage));
    $("account-create-confirm").addEventListener("click", act(async () => {
      const pending = manager.confirmAccountCreation(accountShown);
      render();
      const result = await pending;
      if (result.stale) return;
      if (result.ok) {
        accountCreationMessage("status", accountMode === "recover" ? "계정을 복구했습니다." : "계정을 만들었습니다.");
        return "account-create-reveal";
      }
      accountCreationMessage("error", result.error);
      return manager.snapshot().accountReview ? "account-create-confirm" : "account-create-bootstrap";
    }, accountCreationMessage));
    $("account-create-cancel").addEventListener("click", act(() => {
      if (manager.snapshot().busy) return;
      const start = accountMode === "recover" ? "account-recover-start" : "account-create-start";
      manager.clearAccountCreation();
      closeAccountCreation();
      return start;
    }, accountCreationMessage));
    $("account-create-connect").addEventListener("click", act(async () => {
      if (!accountSecretAccessed) return;
      const pending = manager.connectCreatedAccount();
      render();
      const result = /** @type {any} */ (await pending);
      if (result.stale) return;
      const recovering = accountMode === "recover";
      closeAccountCreation();
      done(result, recovering ? "계정에 다시 연결했습니다. 복구 키 관리에서 새 복구 키를 발급하세요."
        : "새 계정에 연결했습니다. 첫 기기를 등록할 수 있습니다.");
      return recovering ? "recovery-key-manage" : "register-id";
    }, accountCreationMessage));
    const loadRecoveryKeys = act(async () => {
      if (!manager.snapshot().connected) return;
      recoveryKeyOpen = true;
      const pending = manager.readRecoveryKey();
      render();
      if (!(await pending).stale) return manager.snapshot().recoveryKeyReady ? "recovery-key-read" : "recovery-key-review";
    }, recoveryKeyMessage);
    $("recovery-key-manage").addEventListener("click", loadRecoveryKeys);
    $("recovery-key-read").addEventListener("click", loadRecoveryKeys);
    $("recovery-key-review").addEventListener("click", act(() => {
      manager.prepareRecoveryKey();
      return "recovery-key-confirm";
    }, recoveryKeyMessage));
    $("recovery-key-confirm").addEventListener("click", act(async () => {
      const pending = manager.confirmRecoveryKey(recoveryKeyShown);
      render();
      const result = await pending;
      if (result.stale) return;
      if (result.ok) {
        recoveryKeyMessage("status", "복구 키를 발급했습니다.");
        return "recovery-key-reveal";
      }
      recoveryKeyMessage("error", result.error);
      return manager.snapshot().recoveryKeyRetry ? "recovery-key-confirm" : "recovery-key-read";
    }, recoveryKeyMessage));
    const clearRecoveryKeys = act(() => {
      manager.clearRecoveryKey();
      return manager.snapshot().recoveryKeyState ? "recovery-key-review" : "recovery-key-read";
    }, recoveryKeyMessage);
    $("recovery-key-cancel").addEventListener("click", clearRecoveryKeys);
    $("recovery-key-clear").addEventListener("click", clearRecoveryKeys);
    $("refresh").addEventListener("click", act(async () => {
      const pending = manager.refresh();
      render();
      done(await pending, "기기 목록을 새로 읽었습니다.");
    }));
    $("device-list").addEventListener("change", act(async () => {
      const checked = $("device-list").querySelector("input:checked");
      reviewed = null;
      if (checked) manager.select(checked.dataset.deviceId);
    }));
    $("review").addEventListener("click", act(async () => { reviewed = manager.prepare(); }));
    $("cancel").addEventListener("click", act(async () => { reviewed = null; manager.cancel(); message("status", "폐기를 취소했습니다."); }));
    $("confirm").addEventListener("click", act(async () => {
      const shown = reviewed;
      reviewed = null;
      const pending = manager.confirm(shown);
      render();
      const result = /** @type {any} */ (await pending);
      if (result.stale) return;
      const suffix = result.refreshError ? ` 목록은 새로 읽지 못했습니다: ${result.refreshError}` : "";
      if (result.ok) message("status", `${result.label} (${result.id}) 기기를 폐기했습니다.${suffix}`);
      else if (result.already) message("status", `${result.label} (${result.id}) 기기는 이미 폐기되어 있습니다.${suffix}`);
      else message("error", `${result.error}${suffix}`);
    }));
    $("register-form").addEventListener("submit", act(() => {
      manager.prepareRegistration({ id: $("register-id").value, label: $("register-label").value });
      return "register-confirm";
    }, registrationMessage));
    $("register-confirm").addEventListener("click", act(async () => {
      const pending = manager.confirmRegistration(registrationShown);
      render();
      const result = /** @type {any} */ (await pending);
      if (result.stale) return;
      if (result.ok) {
        $("register-id").value = "";
        $("register-label").value = "";
        registrationMessage("status", "기기를 등록했습니다.");
        return "register-reveal";
      }
      registrationMessage("error", result.error);
      return manager.snapshot().registrationRetry ? "register-confirm" : "register-id";
    }, registrationMessage));
    $("register-cancel").addEventListener("click", act(() => {
      manager.clearRegistration();
      return "register-id";
    }, registrationMessage));
    $("register-clear").addEventListener("click", act(() => {
      manager.clearRegistration();
      return "register-id";
    }, registrationMessage));

    function revealCredential(id, credential) {
      if (!credential) return false;
      const field = $(id);
      field.value = credential;
      $(`${id}-field`).hidden = false;
      field.focus();
      field.setSelectionRange(0, credential.length);
      return true;
    }

    async function copyCredential(id, readCredential, report, label, markAccessed) {
      const credential = readCredential();
      if (!credential) return;
      try {
        await win.navigator.clipboard.writeText(credential);
        if (readCredential() === credential) {
          markAccessed?.();
          report("status", `${label}을 복사했습니다.`);
        }
      } catch {
        if (readCredential() !== credential) return;
        revealCredential(id, credential);
        markAccessed?.();
        report("error", `자동 복사에 실패했습니다. 선택된 ${label}을 직접 복사하세요.`);
      }
    }

    $("account-create-reveal").addEventListener("click", act(() => {
      if (revealCredential("account-create-secret", manager.accountCreationSecret())) markAccountSecretAccessed();
    }, accountCreationMessage));
    $("account-create-copy").addEventListener("click", act(() => {
      return copyCredential("account-create-secret", manager.accountCreationSecret, accountCreationMessage, "관리자 비밀값", markAccountSecretAccessed);
    }, accountCreationMessage));
    $("recovery-key-reveal").addEventListener("click", act(() => {
      revealCredential("recovery-key-secret", manager.recoveryKeySecret());
    }, recoveryKeyMessage));
    $("recovery-key-copy").addEventListener("click", act(() => {
      return copyCredential("recovery-key-secret", manager.recoveryKeySecret, recoveryKeyMessage, "복구 키");
    }, recoveryKeyMessage));
    $("register-reveal").addEventListener("click", act(() => {
      revealCredential("register-token", manager.registrationToken());
    }, registrationMessage));
    $("register-copy").addEventListener("click", act(() => {
      return copyCredential("register-token", manager.registrationToken, registrationMessage, "기기 토큰");
    }, registrationMessage));
    win.addEventListener("pagehide", () => { clearConnection(); message("status", ""); render(); });
    render();
  }

  if (typeof module === "object" && module.exports) {
    module.exports = { targetOf, secretOf, devicesOf, createManager, mount };
  } else if (r.document) {
    mount({ doc: r.document, win: r, command: (body) => r.naruApi.command(body) });
  }
})(globalThis);
