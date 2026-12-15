// Pure validation, constant, and sanitization helpers extracted from vault_portability.js.
// Zero DOM sinks, zero eval, zero hardcoded route literals, zero array-method calls on children.
(() => {
  "use strict";

  const CONTROL_OR_BIDI_RE =
    /[\u0000-\u001F\u007F-\u009F\u061C\u180E\u200B-\u200F\u202A-\u202E\u2060-\u206F\uFEFF]/;
  const CONTROL_OR_BIDI_GLOBAL_RE =
    /[\u0000-\u001F\u007F-\u009F\u061C\u180E\u200B-\u200F\u202A-\u202E\u2060-\u206F\uFEFF]/g;

  const MAX_ENTRY_NAME_CHARS = 80;
  const MAX_ORIGIN_BYTES = 256;
  const MAX_USERNAME_LABEL_CHARS = 120;
  const MAX_PASSKEY_DISPLAY_NAME_CHARS = 80;
  const MIN_CREDENTIAL_ID_CHARS = 16;
  const MAX_CREDENTIAL_ID_CHARS = 256;
  const CREDENTIAL_ID_B64URL_RE = /^[A-Za-z0-9_-]{16,256}$/;
  const SYNC_ID_RE = /^[A-Za-z0-9._-]{1,64}$/;
  const MAX_SYNC_ENVELOPE_JSON_CHARS = 3 * 1024 * 1024;
  const MAX_DEK_TRANSFER_JSON_CHARS = 16 * 1024;
  const DEFAULT_SYNC_OBJECT_ID = "vault-primary";

  const MIN_AUTO_LOCK_IDLE_SECS = 300;
  const MAX_AUTO_LOCK_IDLE_SECS = 3600;
  const DEFAULT_AUTO_LOCK_IDLE_SECS = 1800;

  /** @type {ReadonlyArray<{ secs: number, label: string }>} */
  const AUTO_LOCK_IDLE_PRESETS = Object.freeze([
    Object.freeze({ secs: 300, label: "5분" }),
    Object.freeze({ secs: 600, label: "10분" }),
    Object.freeze({ secs: 900, label: "15분" }),
    Object.freeze({ secs: 1800, label: "30분 (기본)" }),
    Object.freeze({ secs: 3600, label: "60분" }),
  ]);

  const MIN_PASSPHRASE_WORDS = 4;
  const MAX_PASSPHRASE_WORDS = 8;
  const DEFAULT_PASSPHRASE_WORDS = 5;

  /** @type {ReadonlyArray<string>} */
  const PASSPHRASE_SEPARATORS = Object.freeze(["-", "_", ".", " "]);
  const PASSPHRASE_SEPARATOR_SET = new Set(PASSPHRASE_SEPARATORS);
  const MIN_BACKUP_FILE_BYTES = 52;

  /** @type {ReadonlyArray<{ id: string, label: string }>} */
  const IMPORT_FORMATS = Object.freeze([
    Object.freeze({ id: "bitwarden_json", label: "Bitwarden JSON (비암호화)" }),
    Object.freeze({ id: "bitwarden_csv", label: "Bitwarden CSV" }),
    Object.freeze({ id: "onepassword_csv", label: "1Password CSV" }),
    Object.freeze({ id: "browser_csv", label: "브라우저 CSV (Chrome / Edge / Firefox)" }),
  ]);

  const IMPORT_FORMAT_IDS = new Set(IMPORT_FORMATS.map((f) => f.id));

  /** @type {Readonly<Record<string, string>>} */
  const HEALTH_FLAG_LABELS = Object.freeze({
    too_short: "너무 짧음",
    low_entropy: "낮은 복잡도",
    reused: "중복 암호",
    single_class: "단일 문자군",
    whitespace_only: "공백 전용",
    missing_totp: "2FA(TOTP) 미설정",
  });

  /** @type {Readonly<Record<string, string>>} */
  const LENGTH_BUCKET_LABELS = Object.freeze({
    lt8: "8자 미만",
    "8_11": "8~11자",
    "12_15": "12~15자",
    "16_plus": "16자 이상",
    totp: "TOTP",
  });

  /** @type {Readonly<Record<string, string>>} */
  const IMPORT_STATUS_LABELS = Object.freeze({
    ready: "가져오기 가능",
    duplicate: "중복 건너뜀",
    invalid: "형식 오류",
    over_limit: "한도 초과(32개)",
  });

  /** @type {Readonly<Record<string, string>>} */
  const IMPORT_REASON_LABELS = Object.freeze({
    empty_password: "비밀번호가 비어 있습니다.",
    bad_name: "항목 이름을 확인할 수 없습니다.",
    bad_totp: "TOTP 설정 형식이 올바르지 않습니다.",
    duplicate_entry: "이미 같은 이름의 항목이 있습니다.",
    vault_full: "Vault 최대 항목 수(32개)를 초과합니다.",
    value_too_large: "값 크기가 허용 한도를 초과했습니다.",
    encrypted_item: "보안상 암호화된 항목은 원본 브라우저의 공식 내보내기 기능을 이용해 주세요.",
  });

  /** @type {ReadonlyArray<{ id: string, label: string }>} */
  const FILL_FIELD_TYPES = Object.freeze([
    Object.freeze({ id: "username", label: "아이디 / 이메일" }),
    Object.freeze({ id: "password", label: "비밀번호" }),
    Object.freeze({ id: "totp_code", label: "TOTP 인증 코드" }),
    Object.freeze({ id: "identity_full_name", label: "신원 이름" }),
    Object.freeze({ id: "identity_email", label: "신원 이메일" }),
    Object.freeze({ id: "identity_phone", label: "신원 전화번호" }),
    Object.freeze({ id: "identity_address", label: "신원 주소" }),
    Object.freeze({ id: "identity_postal_code", label: "신원 우편번호" }),
    Object.freeze({ id: "card_number", label: "카드 번호 (호스트 보안 주입)" }),
    Object.freeze({ id: "card_holder", label: "카드 소유자명" }),
    Object.freeze({ id: "card_expiry_month", label: "카드 만료 월" }),
    Object.freeze({ id: "card_expiry_year", label: "카드 만료 연도" }),
    Object.freeze({ id: "card_expiry_mm_yy", label: "카드 만료 MM/YY" }),
  ]);

  const FILL_FIELD_TYPE_IDS = new Set(FILL_FIELD_TYPES.map((f) => f.id));

  /** @type {Readonly<Record<string, string>>} */
  const FILL_REJECT_MESSAGES = Object.freeze({
    vault_locked: "Vault가 잠겨 있습니다. 먼저 잠금을 해제한 뒤 다시 시도해 주세요.",
    origin_binding_mismatch: "연결된 사이트 오리진과 요청한 오리진이 일치하지 않아 자동완성을 차단했습니다.",
    no_focused_target: "현재 탭에서 입력란에 포커스가 맞춰져 있지 않습니다.",
    non_main_frame_unsupported: "보안상 최상위 메인 프레임의 입력란에서만 자동완성을 지원합니다.",
    element_not_editable: "현재 선택된 입력란은 숨겨져 있거나 읽기 전용 또는 외부 폼 전송 대상이라 채울 수 없습니다.",
    field_kind_mismatch: "선택한 입력란 종류와 항목 종류가 일치하지 않아 자동완성을 차단했습니다.",
    toctou_frame_changed: "자동완성 도중 탭 주소나 포커스 대상이 변경되어 안전하게 중단했습니다.",
    cdp_unavailable: "현재 탭의 입력란 상태를 확인할 수 없어 자동완성을 중단했습니다.",
    secret_unavailable: "항목 값을 불러오지 못했습니다. Vault 상태를 확인해 주세요.",
    username_label_unavailable: "이 항목에 저장된 사용자 이름 표시값이 없습니다. 먼저 오리진 연결에서 사용자 이름을 등록해 주세요.",
    user_confirmation_denied: "사용자가 카드 자동완성 확인 창에서 취소했습니다.",
    card_policy_unavailable: "결제 정책 또는 카드 시크릿 상태를 확인할 수 없습니다.",
    deny_cross_origin_ancestor: "교차 오리진 상위 프레임이 감지되어 자동완성을 차단했습니다.",
    deny_opaque_sandbox: "샌드박스 또는 불투명 오리진에서는 자동완성을 허용하지 않습니다.",
    deny_insecure_scheme: "HTTPS 또는 로컬 루프백 사이트에서만 자동완성을 허용합니다.",
    deny_origin_mismatch: "현재 탭의 사이트 주소가 저장된 오리진과 일치하지 않습니다.",
  });

  function isTrustedActivation(event, win) {
    return Boolean(
      event &&
        event.isTrusted === true &&
        win &&
        win.navigator &&
        win.navigator.userActivation &&
        win.navigator.userActivation.isActive === true
    );
  }

  function sanitizeDisplayText(raw, maxChars = 160) {
    if (typeof raw !== "string") return "";
    const cleaned = raw.replace(CONTROL_OR_BIDI_GLOBAL_RE, "").trim();
    const chars = Array.from(cleaned);
    return chars.length > maxChars ? chars.slice(0, maxChars).join("") : cleaned;
  }

  function validateOriginInput(raw) {
    if (typeof raw !== "string") {
      return { ok: false, error: "오리진 주소를 입력해 주세요." };
    }
    if (CONTROL_OR_BIDI_RE.test(raw)) {
      return { ok: false, error: "오리진에 허용되지 않은 제어 문자나 서식 문자가 포함되어 있습니다." };
    }
    const trimmed = raw.trim();
    if (!trimmed || trimmed.length > MAX_ORIGIN_BYTES) {
      return { ok: false, error: "오리진 주소 길이가 올바르지 않습니다." };
    }
    let parsed;
    try {
      parsed = new URL(trimmed);
    } catch {
      return { ok: false, error: "올바른 오리진 URL 형식이 아닙니다." };
    }
    if (parsed.username || parsed.password) {
      return { ok: false, error: "오리진에 사용자 이름이나 비밀번호를 넣을 수 없습니다." };
    }
    const protocol = parsed.protocol.toLowerCase();
    const hostname = parsed.hostname.toLowerCase();
    const isHttps = protocol === "https:" && hostname.length > 0;
    const isLoopbackHttp = protocol === "http:" && (hostname === "localhost" || hostname === "127.0.0.1");
    if (!isHttps && !isLoopbackHttp) {
      return {
        ok: false,
        error: "HTTPS 또는 로컬 루프백(http://localhost, http://127.0.0.1) 오리진만 연결할 수 있습니다.",
      };
    }
    const canonical = parsed.origin;
    if (!canonical || canonical === "null" || canonical.length > MAX_ORIGIN_BYTES) {
      return { ok: false, error: "정규화된 오리진 형식이 올바르지 않습니다." };
    }
    return { ok: true, origin: canonical };
  }

  function validateEntryName(raw) {
    if (typeof raw !== "string" || CONTROL_OR_BIDI_RE.test(raw)) return null;
    const trimmed = raw.trim();
    const len = Array.from(trimmed).length;
    if (len < 1 || len > MAX_ENTRY_NAME_CHARS) return null;
    return trimmed;
  }

  function validateUsernameLabel(raw) {
    if (raw === undefined || raw === null || raw === "") {
      return { ok: true, label: null };
    }
    if (typeof raw !== "string" || CONTROL_OR_BIDI_RE.test(raw)) {
      return { ok: false, error: "사용자 이름 표시값에 제어 문자나 서식 문자를 넣을 수 없습니다." };
    }
    const trimmed = raw.trim();
    if (!trimmed) return { ok: true, label: null };
    if (Array.from(trimmed).length > MAX_USERNAME_LABEL_CHARS) {
      return { ok: false, error: "사용자 이름 표시값은 120자 이하로 적어 주세요." };
    }
    return { ok: true, label: trimmed };
  }

  function validateHealthReport(raw) {
    if (!raw || typeof raw !== "object" || Object.getPrototypeOf(raw) !== Object.prototype) {
      throw new Error("Vault 보안 점검 결과를 확인하지 못했습니다.");
    }
    const score = raw.score;
    const totalEntries = raw.totalEntries;
    const passwordEntries = raw.passwordEntries;
    const totpEntries = raw.totpEntries;
    const weakCount = raw.weakCount;
    const shortCount = raw.shortCount;
    const reusedCount = raw.reusedCount;
    const missingTotpCount = typeof raw.missingTotpCount === "number" ? raw.missingTotpCount : 0;
    const items = raw.items;

    const ints = [score, totalEntries, passwordEntries, totpEntries, weakCount, shortCount, reusedCount, missingTotpCount];
    if (
      ints.some((n) => !Number.isSafeInteger(n) || n < 0) ||
      score > 100 ||
      !Array.isArray(items)
    ) {
      throw new Error("Vault 보안 점검 결과 형식이 올바르지 않습니다.");
    }

    const cleanItems = items.map((item) => {
      if (!item || typeof item !== "object") {
        throw new Error("Vault 보안 점검 항목 형식이 올바르지 않습니다.");
      }
      const name = sanitizeDisplayText(item.name, MAX_ENTRY_NAME_CHARS);
      const isTotp = Boolean(item.isTotp);
      const bucket = typeof item.charLengthBucket === "string" && Object.hasOwn(LENGTH_BUCKET_LABELS, item.charLengthBucket)
        ? item.charLengthBucket
        : (isTotp ? "totp" : "lt8");
      const flags = Array.isArray(item.flags)
        ? item.flags.filter((f) => typeof f === "string" && Object.hasOwn(HEALTH_FLAG_LABELS, f))
        : [];
      const reuseGroupId =
        Number.isSafeInteger(item.reuseGroupId) && item.reuseGroupId > 0 ? item.reuseGroupId : null;
      const hasOriginBinding = Boolean(item.hasOriginBinding);
      const hasCompanionTotp = item.hasCompanionTotp === undefined ? !flags.includes("missing_totp") : Boolean(item.hasCompanionTotp);
      return {
        name,
        isTotp,
        charLengthBucket: bucket,
        flags,
        reuseGroupId,
        hasOriginBinding,
        hasCompanionTotp,
      };
    });

    return {
      score,
      totalEntries,
      passwordEntries,
      totpEntries,
      weakCount,
      shortCount,
      reusedCount,
      missingTotpCount,
      items: cleanItems,
    };
  }

  function validateImportPreview(raw) {
    if (!raw || typeof raw !== "object" || Object.getPrototypeOf(raw) !== Object.prototype) {
      throw new Error("가져오기 미리보기 응답을 확인하지 못했습니다.");
    }
    const importToken = typeof raw.importToken === "string" ? raw.importToken.trim() : "";
    const format = typeof raw.format === "string" && IMPORT_FORMAT_IDS.has(raw.format) ? raw.format : null;
    const summary = raw.summary;
    const rows = raw.rows;
    if (!importToken || !format || !summary || typeof summary !== "object" || !Array.isArray(rows)) {
      throw new Error("가져오기 미리보기 형식이 올바르지 않습니다.");
    }
    const counts = [summary.total, summary.ready, summary.duplicate, summary.invalid, summary.overLimit];
    if (counts.some((n) => !Number.isSafeInteger(n) || n < 0)) {
      throw new Error("가져오기 미리보기 집계 형식이 올바르지 않습니다.");
    }
    const cleanRows = rows.map((row, fallbackIdx) => {
      const status = typeof row?.status === "string" && Object.hasOwn(IMPORT_STATUS_LABELS, row.status)
        ? row.status
        : "invalid";
      const reasonCode =
        typeof row?.reasonCode === "string" && Object.hasOwn(IMPORT_REASON_LABELS, row.reasonCode)
          ? row.reasonCode
          : null;
      return {
        index: Number.isSafeInteger(row?.index) && row.index >= 0 ? row.index : fallbackIdx,
        name: sanitizeDisplayText(row?.name, MAX_ENTRY_NAME_CHARS),
        origin: row?.origin ? sanitizeDisplayText(row.origin, MAX_ORIGIN_BYTES) : null,
        usernameLabel: row?.usernameLabel ? sanitizeDisplayText(row.usernameLabel, MAX_USERNAME_LABEL_CHARS) : null,
        hasTotp: Boolean(row?.hasTotp),
        status,
        reasonCode,
      };
    });

    return {
      importToken,
      format,
      summary: {
        total: summary.total,
        ready: summary.ready,
        duplicate: summary.duplicate,
        invalid: summary.invalid,
        overLimit: summary.overLimit,
      },
      rows: cleanRows,
    };
  }

  function validateImportCommitOutcome(raw) {
    if (!raw || typeof raw !== "object" || Object.getPrototypeOf(raw) !== Object.prototype) {
      throw new Error("가져오기 적용 결과를 확인하지 못했습니다.");
    }
    const imported = raw.imported;
    const totpImported = typeof raw.totpImported === "number" ? raw.totpImported : 0;
    const skippedDuplicates = typeof raw.skippedDuplicates === "number" ? raw.skippedDuplicates : 0;
    const invalid = typeof raw.invalid === "number" ? raw.invalid : 0;
    const overLimit = typeof raw.overLimit === "number" ? raw.overLimit : 0;
    const counts = [imported, totpImported, skippedDuplicates, invalid, overLimit];
    if (counts.some((n) => !Number.isSafeInteger(n) || n < 0)) {
      throw new Error("가져오기 적용 결과 수치가 올바르지 않습니다.");
    }
    return { imported, totpImported, skippedDuplicates, invalid, overLimit };
  }

  function validatePassphraseOptions(raw) {
    const src = raw === undefined || raw === null ? {} : raw;
    if (typeof src !== "object" || Array.isArray(src)) {
      return { ok: false, error: "암호구 생성 옵션 형식이 올바르지 않습니다." };
    }
    const rawCount = src.word_count ?? src.wordCount ?? DEFAULT_PASSPHRASE_WORDS;
    if (!Number.isSafeInteger(rawCount) || rawCount < MIN_PASSPHRASE_WORDS || rawCount > MAX_PASSPHRASE_WORDS) {
      return {
        ok: false,
        error: `암호구 단어 수는 ${MIN_PASSPHRASE_WORDS}~${MAX_PASSPHRASE_WORDS}개 사이여야 합니다.`,
      };
    }
    const rawSep = src.separator === undefined ? "-" : src.separator;
    if (typeof rawSep !== "string" || !PASSPHRASE_SEPARATOR_SET.has(rawSep)) {
      return {
        ok: false,
        error: "암호구 구분자는 '-', '_', '.', 공백 중 하나만 선택할 수 있습니다.",
      };
    }
    const capitalize = src.capitalize === undefined ? false : Boolean(src.capitalize);
    const includeNumber =
      src.include_number !== undefined
        ? Boolean(src.include_number)
        : src.includeNumber !== undefined
          ? Boolean(src.includeNumber)
          : false;
    return {
      ok: true,
      options: {
        word_count: rawCount,
        separator: rawSep,
        capitalize,
        include_number: includeNumber,
      },
    };
  }

  function validateIdleTimeoutSecs(raw) {
    if (
      typeof raw !== "number" ||
      !Number.isSafeInteger(raw) ||
      raw < MIN_AUTO_LOCK_IDLE_SECS ||
      raw > MAX_AUTO_LOCK_IDLE_SECS
    ) {
      return {
        ok: false,
        error: `자동 잠금 시간은 ${MIN_AUTO_LOCK_IDLE_SECS}초(5분)에서 ${MAX_AUTO_LOCK_IDLE_SECS}초(60분) 사이여야 합니다.`,
      };
    }
    return { ok: true, idleSecs: raw };
  }

  function validateBackupHeaderInfo(raw) {
    if (!raw || typeof raw !== "object" || Object.getPrototypeOf(raw) !== Object.prototype) {
      throw new Error("백업 파일 헤더 정보를 확인하지 못했습니다.");
    }
    const formatVersion = raw.formatVersion ?? raw.format_version;
    const fileBytes = raw.fileBytes ?? raw.file_bytes;
    const includesOrigins = raw.includesOrigins ?? raw.includes_origins;
    const supportsTotp = raw.supportsTotp ?? raw.supports_totp;
    if (
      (formatVersion !== 1 && formatVersion !== 2 && formatVersion !== 3) ||
      !Number.isSafeInteger(fileBytes) ||
      fileBytes < MIN_BACKUP_FILE_BYTES ||
      typeof includesOrigins !== "boolean" ||
      typeof supportsTotp !== "boolean"
    ) {
      throw new Error("백업 파일 헤더 정보 형식이 올바르지 않습니다.");
    }
    return {
      formatVersion,
      fileBytes,
      includesOrigins,
      supportsTotp,
    };
  }

  function validateFillOutcome(raw) {
    if (!raw || typeof raw !== "object" || Object.getPrototypeOf(raw) !== Object.prototype) {
      throw new Error("자동완성 실행 결과를 확인하지 못했습니다.");
    }
    const filled = raw.filled === true;
    const decision = typeof raw.decision === "string" ? raw.decision : "deny_origin_mismatch";
    const rejectReason = typeof raw.rejectReason === "string" ? raw.rejectReason : null;
    const rawUserReason =
      typeof raw.userReason === "string" ? sanitizeDisplayText(raw.userReason, 220).trim() : "";
    const vaultLocked = raw.vaultLocked === true;
    const message = filled
      ? "현재 탭 입력란에 안전하게 채웠습니다."
      : rawUserReason ||
        (vaultLocked
          ? FILL_REJECT_MESSAGES.vault_locked
          : (rejectReason && FILL_REJECT_MESSAGES[rejectReason]) ||
            FILL_REJECT_MESSAGES[decision] ||
            "현재 탭 입력란에 자동완성을 실행하지 못했습니다.");
    return {
      filled,
      decision,
      rejectReason,
      userReason: rawUserReason || null,
      vaultLocked,
      message,
    };
  }

  function validateRpId(raw) {
    if (typeof raw !== "string" || CONTROL_OR_BIDI_RE.test(raw)) {
      return { ok: false, error: "RP ID에 허용되지 않은 제어 문자나 서식 문자가 포함되어 있습니다." };
    }
    const trimmed = raw.trim().toLowerCase().replace(/\.$/, "");
    if (!trimmed || trimmed.length > 253 || !/^[a-z0-9.-]+$/.test(trimmed)) {
      return { ok: false, error: "RP ID는 도메인 형식(예: example.com)으로 입력해 주세요." };
    }
    const labels = trimmed.split(".");
    if (
      labels.some(
        (label) =>
          !label ||
          label.length > 63 ||
          label.startsWith("-") ||
          label.endsWith("-")
      )
    ) {
      return { ok: false, error: "RP ID 도메인 형식이 올바르지 않습니다." };
    }
    return { ok: true, rpId: trimmed };
  }

  function validatePasskeyOrigin(raw, rpId) {
    if (typeof raw !== "string" || CONTROL_OR_BIDI_RE.test(raw)) {
      return { ok: false, error: "Passkey 오리진 형식이 올바르지 않습니다." };
    }
    const trimmed = raw.trim();
    if (!trimmed || trimmed.length > MAX_ORIGIN_BYTES) {
      return { ok: false, error: "Passkey 오리진 길이가 올바르지 않습니다." };
    }
    let parsed;
    try {
      parsed = new URL(trimmed);
    } catch {
      return { ok: false, error: "올바른 HTTPS Passkey 오리진 URL을 입력해 주세요." };
    }
    if (parsed.protocol.toLowerCase() !== "https:") {
      return { ok: false, error: "Passkey 오리진은 반드시 https:// 프로토콜이어야 합니다." };
    }
    if (parsed.username || parsed.password || parsed.port === "0") {
      return { ok: false, error: "Passkey 오리진에 자격 증명이나 잘못된 포트를 포함할 수 없습니다." };
    }
    const host = parsed.hostname.toLowerCase();
    if (!host || (host !== rpId && !host.endsWith("." + rpId))) {
      return {
        ok: false,
        error: `Passkey 오리진 호스트(${host || "없음"})가 RP ID(${rpId})와 일치하지 않습니다.`,
      };
    }
    const canonical = parsed.origin;
    if (!canonical || canonical === "null" || canonical.length > MAX_ORIGIN_BYTES) {
      return { ok: false, error: "정규화된 Passkey 오리진 형식이 올바르지 않습니다." };
    }
    return { ok: true, origin: canonical };
  }

  function validateCredentialIdB64Url(raw) {
    if (typeof raw !== "string" || CONTROL_OR_BIDI_RE.test(raw)) {
      return { ok: false, error: "자격 증명 ID 형식이 올바르지 않습니다." };
    }
    const trimmed = raw.trim();
    if (!CREDENTIAL_ID_B64URL_RE.test(trimmed)) {
      return {
        ok: false,
        error: `자격 증명 ID는 ${MIN_CREDENTIAL_ID_CHARS}~${MAX_CREDENTIAL_ID_CHARS}자의 Base64URL 문자만 허용됩니다.`,
      };
    }
    return { ok: true, credentialId: trimmed };
  }

  function validatePasskeyDisplayName(raw) {
    if (typeof raw !== "string" || CONTROL_OR_BIDI_RE.test(raw)) {
      return { ok: false, error: "표시 이름에 허용되지 않은 제어 문자나 서식 문자가 포함되어 있습니다." };
    }
    const trimmed = raw.trim();
    const len = Array.from(trimmed).length;
    if (len < 1 || len > MAX_PASSKEY_DISPLAY_NAME_CHARS) {
      return { ok: false, error: `표시 이름은 1~${MAX_PASSKEY_DISPLAY_NAME_CHARS}자로 입력해 주세요.` };
    }
    return { ok: true, displayName: trimmed };
  }

  function validatePasskeyMetadata(raw) {
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) {
      throw new Error("Passkey 메타데이터 형식이 올바르지 않습니다.");
    }
    const id = sanitizeDisplayText(raw.id, 64);
    const rpId = sanitizeDisplayText(raw.rp_id ?? raw.rpId, 253);
    const origin = sanitizeDisplayText(raw.origin, MAX_ORIGIN_BYTES);
    const credentialIdB64Url = sanitizeDisplayText(
      raw.credential_id_b64url ?? raw.credentialIdB64Url ?? raw.credentialId,
      MAX_CREDENTIAL_ID_CHARS
    );
    const userDisplayName = sanitizeDisplayText(
      raw.user_display_name ?? raw.userDisplayName,
      MAX_PASSKEY_DISPLAY_NAME_CHARS
    );
    const createdAtUnix = Number(raw.created_at_unix ?? raw.createdAtUnix ?? 0);
    const rawLastUsed = raw.last_used_at_unix ?? raw.lastUsedAtUnix ?? null;
    const lastUsedAtUnix =
      rawLastUsed !== null && Number.isSafeInteger(rawLastUsed) && rawLastUsed >= 0 ? rawLastUsed : null;
    if (
      !id ||
      !rpId ||
      !origin ||
      !credentialIdB64Url ||
      !userDisplayName ||
      !Number.isSafeInteger(createdAtUnix) ||
      createdAtUnix < 0
    ) {
      throw new Error("Passkey 메타데이터 필수 항목이 누락되었습니다.");
    }
    return {
      id,
      rp_id: rpId,
      origin,
      credential_id_b64url: credentialIdB64Url,
      user_display_name: userDisplayName,
      created_at_unix: createdAtUnix,
      last_used_at_unix: lastUsedAtUnix,
    };
  }

  function formatCredentialFingerprint(credId) {
    const clean = sanitizeDisplayText(credId, MAX_CREDENTIAL_ID_CHARS);
    if (clean.length <= 16) return clean;
    return `${clean.slice(0, 8)}…${clean.slice(-4)}`;
  }

  function validateSyncId(raw, label) {
    if (typeof raw !== "string" || CONTROL_OR_BIDI_RE.test(raw)) {
      return { ok: false, error: `${label} 형식이 올바르지 않습니다.` };
    }
    const trimmed = raw.trim();
    if (!SYNC_ID_RE.test(trimmed)) {
      return { ok: false, error: `${label}는 1~64자의 영문, 숫자, '.', '_', '-'만 사용할 수 있습니다.` };
    }
    return { ok: true, id: trimmed };
  }

  function validateSyncEnvelope(raw) {
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) {
      throw new Error("동기화 봉투 형식이 올바르지 않습니다.");
    }
    const magicB64 = typeof raw.magic_b64 === "string" ? raw.magic_b64.trim() : "";
    const accountId = typeof raw.account_id === "string" ? raw.account_id.trim() : "";
    const objectId = typeof raw.object_id === "string" ? raw.object_id.trim() : "";
    const version = raw.version;
    const saltB64 = typeof raw.salt_b64 === "string" ? raw.salt_b64.trim() : "";
    const nonceB64 = typeof raw.nonce_b64 === "string" ? raw.nonce_b64.trim() : "";
    const ciphertextB64 = typeof raw.ciphertext_b64 === "string" ? raw.ciphertext_b64.trim() : "";

    if (
      !magicB64 ||
      !SYNC_ID_RE.test(accountId) ||
      !SYNC_ID_RE.test(objectId) ||
      !Number.isSafeInteger(version) ||
      version < 1 ||
      !saltB64 ||
      !nonceB64 ||
      !ciphertextB64
    ) {
      throw new Error("암호화 동기화 봉투 필수 필드가 올바르지 않습니다.");
    }

    return {
      magic_b64: magicB64,
      account_id: accountId,
      object_id: objectId,
      version,
      salt_b64: saltB64,
      nonce_b64: nonceB64,
      ciphertext_b64: ciphertextB64,
    };
  }

  function validateSyncImportOutcome(raw) {
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) {
      throw new Error("동기화 가져오기 결과를 확인하지 못했습니다.");
    }
    const added = raw.added ?? 0;
    const updated = raw.updated ?? 0;
    const conflictsPreserved = raw.conflictsPreserved ?? raw.conflicts_preserved ?? 0;
    const tombstonesApplied = raw.tombstonesApplied ?? raw.tombstones_applied ?? 0;
    const counts = [added, updated, conflictsPreserved, tombstonesApplied];
    if (counts.some((n) => !Number.isSafeInteger(n) || n < 0)) {
      throw new Error("동기화 가져오기 집계 수치가 올바르지 않습니다.");
    }
    const version = Number.isSafeInteger(raw.version) && raw.version >= 1 ? raw.version : null;
    return {
      added,
      updated,
      conflictsPreserved,
      tombstonesApplied,
      version,
    };
  }

  function validateBase64UrlToken(raw, label) {
    if (typeof raw !== "string" || CONTROL_OR_BIDI_RE.test(raw)) {
      return { ok: false, error: `${label} 형식이 올바르지 않습니다.` };
    }
    const trimmed = raw.trim();
    if (!/^[A-Za-z0-9_-]{1,512}$/.test(trimmed)) {
      return { ok: false, error: `${label}는 1~512자의 Base64URL 문자열이어야 합니다.` };
    }
    return { ok: true, token: trimmed };
  }

  function validateIdentitySummary(raw) {
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) {
      throw new Error("신원 프로필 요약 형식이 올바르지 않습니다.");
    }
    const id = sanitizeDisplayText(raw.id, 64);
    const label = sanitizeDisplayText(raw.label, 80);
    const maskedName = sanitizeDisplayText(raw.maskedName ?? raw.masked_name, 120);
    const maskedEmail = sanitizeDisplayText(raw.maskedEmail ?? raw.masked_email, 160);
    const maskedPhone = sanitizeDisplayText(raw.maskedPhone ?? raw.masked_phone, 64);
    const hasAddress = Boolean(raw.hasAddress ?? raw.has_address);
    const hasPostalCode = Boolean(raw.hasPostalCode ?? raw.has_postal_code);
    const hasCountry = Boolean(raw.hasCountry ?? raw.has_country);
    const updatedAtUnix = Number(raw.updatedAtUnix ?? raw.updated_at_unix ?? 0);
    if (!id || !label || !Number.isSafeInteger(updatedAtUnix) || updatedAtUnix < 0) {
      throw new Error("신원 프로필 필수 요약 필드가 올바르지 않습니다.");
    }
    return {
      id,
      label,
      maskedName,
      maskedEmail,
      maskedPhone,
      hasAddress,
      hasPostalCode,
      hasCountry,
      updatedAtUnix,
    };
  }

  /**
   * Validates a 6-digit SAS verification code entered by the user during DEK transfer.
   * @param {unknown} raw
   * @returns {{ ok: true, code: string } | { ok: false, error: string }}
   */
  function validateSasCode6(raw) {
    if (typeof raw !== "string" || CONTROL_OR_BIDI_RE.test(raw)) {
      return { ok: false, error: "6자리 확인 코드(SAS)를 입력해 주세요." };
    }
    const normalized = raw.replace(/[\s-]+/g, "").trim();
    if (!/^\d{6}$/.test(normalized)) {
      return { ok: false, error: "확인 코드(SAS)는 정확한 6자리 숫자여야 합니다." };
    }
    return { ok: true, code: normalized };
  }

  /**
   * Strictly validates a NARUDEK1 ciphertext DEK transfer envelope JSON or object.
   * @param {unknown} rawOrJson
   * @returns {{ ok: true, envelope: Record<string, unknown> } | { ok: false, error: string }}
   */
  function validateDekTransferEnvelope(rawOrJson) {
    let raw = rawOrJson;
    if (typeof rawOrJson === "string") {
      if (!rawOrJson.trim() || rawOrJson.length > MAX_DEK_TRANSFER_JSON_CHARS) {
        return { ok: false, error: "DEK 이전 패키지 JSON 크기가 올바르지 않습니다." };
      }
      try {
        raw = JSON.parse(rawOrJson);
      } catch {
        return { ok: false, error: "DEK 이전 패키지 JSON 형식이 올바르지 않습니다." };
      }
    }
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) {
      return { ok: false, error: "DEK 이전 패키지 객체 형식이 올바르지 않습니다." };
    }
    const obj = /** @type {Record<string, unknown>} */ (raw);
    const magicB64 = typeof obj.magic_b64 === "string" ? obj.magic_b64.trim() : "";
    const schemaVersion = obj.schema_version;
    const keyGenerationId =
      typeof obj.key_generation_id === "string" ? sanitizeDisplayText(obj.key_generation_id, 64) : "";
    const createdAtUnix = Number(obj.created_at_unix);
    const expiresAtUnix = Number(obj.expires_at_unix);
    const kdfIterations = Number(obj.kdf_iterations);
    const saltB64 = typeof obj.salt_b64 === "string" ? obj.salt_b64.trim() : "";
    const nonceB64 = typeof obj.nonce_b64 === "string" ? obj.nonce_b64.trim() : "";
    const ciphertextB64 = typeof obj.ciphertext_b64 === "string" ? obj.ciphertext_b64.trim() : "";

    if (
      !magicB64 ||
      schemaVersion !== 1 ||
      !keyGenerationId ||
      !Number.isSafeInteger(createdAtUnix) ||
      createdAtUnix < 0 ||
      !Number.isSafeInteger(expiresAtUnix) ||
      expiresAtUnix <= 0 ||
      !Number.isSafeInteger(kdfIterations) ||
      kdfIterations < 600000 ||
      !saltB64 ||
      !nonceB64 ||
      !ciphertextB64
    ) {
      return { ok: false, error: "DEK 이전 패키지(NARUDEK1) 필수 필드가 올바르지 않습니다." };
    }

    return {
      ok: true,
      envelope: {
        magic_b64: magicB64,
        schema_version: 1,
        key_generation_id: keyGenerationId,
        created_at_unix: createdAtUnix,
        expires_at_unix: expiresAtUnix,
        kdf_iterations: kdfIterations,
        salt_b64: saltB64,
        nonce_b64: nonceB64,
        ciphertext_b64: ciphertextB64,
      },
    };
  }

  /**
   * Validates host workspace E2EE sync outcome counts cleanly.
   * @param {any} raw
   */
  function validateWorkspaceSyncResult(raw) {
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) {
      throw new Error("워크스페이스 E2EE 동기화 결과를 확인하지 못했습니다.");
    }
    const added = Number(raw.added ?? 0);
    const updated = Number(raw.updated ?? 0);
    const conflictCount = Number(raw.conflictsPreserved ?? raw.conflicts_preserved ?? 0);
    const version =
      Number.isSafeInteger(raw.version) && raw.version >= 0 ? raw.version : null;
    if (
      !Number.isSafeInteger(added) ||
      added < 0 ||
      !Number.isSafeInteger(updated) ||
      updated < 0 ||
      !Number.isSafeInteger(conflictCount) ||
      conflictCount < 0
    ) {
      throw new Error("워크스페이스 E2EE 동기화 집계 수치가 올바르지 않습니다.");
    }
    return {
      added,
      updated,
      conflictCount,
      version,
      exists: raw.exists !== false,
    };
  }

  const exported = Object.freeze({
    CONTROL_OR_BIDI_RE,
    CONTROL_OR_BIDI_GLOBAL_RE,
    MAX_ENTRY_NAME_CHARS,
    MAX_ORIGIN_BYTES,
    MAX_USERNAME_LABEL_CHARS,
    MAX_PASSKEY_DISPLAY_NAME_CHARS,
    MIN_CREDENTIAL_ID_CHARS,
    MAX_CREDENTIAL_ID_CHARS,
    CREDENTIAL_ID_B64URL_RE,
    SYNC_ID_RE,
    MAX_SYNC_ENVELOPE_JSON_CHARS,
    MAX_DEK_TRANSFER_JSON_CHARS,
    DEFAULT_SYNC_OBJECT_ID,
    MIN_AUTO_LOCK_IDLE_SECS,
    MAX_AUTO_LOCK_IDLE_SECS,
    DEFAULT_AUTO_LOCK_IDLE_SECS,
    AUTO_LOCK_IDLE_PRESETS,
    MIN_PASSPHRASE_WORDS,
    MAX_PASSPHRASE_WORDS,
    DEFAULT_PASSPHRASE_WORDS,
    PASSPHRASE_SEPARATORS,
    MIN_BACKUP_FILE_BYTES,
    IMPORT_FORMATS,
    IMPORT_FORMAT_IDS,
    HEALTH_FLAG_LABELS,
    LENGTH_BUCKET_LABELS,
    IMPORT_STATUS_LABELS,
    IMPORT_REASON_LABELS,
    FILL_FIELD_TYPES,
    FILL_FIELD_TYPE_IDS,
    FILL_REJECT_MESSAGES,
    isTrustedActivation,
    sanitizeDisplayText,
    validateOriginInput,
    validateEntryName,
    validateUsernameLabel,
    validateHealthReport,
    validateImportPreview,
    validateImportCommitOutcome,
    validatePassphraseOptions,
    validateIdleTimeoutSecs,
    validateBackupHeaderInfo,
    validateFillOutcome,
    validateRpId,
    validatePasskeyOrigin,
    validateCredentialIdB64Url,
    validatePasskeyDisplayName,
    validatePasskeyMetadata,
    formatCredentialFingerprint,
    validateSyncId,
    validateSyncEnvelope,
    validateSyncImportOutcome,
    validateBase64UrlToken,
    validateIdentitySummary,
    validateSasCode6,
    validateDekTransferEnvelope,
    validateWorkspaceSyncResult,
  });

  if (typeof globalThis !== "undefined") {
    /** @type {any} */ (globalThis).NaruVaultPortabilityValidators = exported;
  }
  if (typeof module !== "undefined" && module.exports) {
    module.exports = exported;
  }
})();
