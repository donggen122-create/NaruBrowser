(function (root) {
  "use strict";
  const r = /** @type {any} */ (root);
  const DAY = 86400000;
  const columns = [
    ["day", "날짜 (UTC)"], ["provider", "공급자"], ["model", "모델"],
    ["reported_rows", "집계 응답"], ["unreported_rows", "사용량 미제공"],
    ["input", "입력"], ["output", "출력"], ["cache_read", "캐시 읽기"],
    ["cache_write", "캐시 쓰기"], ["total_tokens", "공급자 보고 합계"], ["missing_total_rows", "합계 미제공 응답"],
  ];
  const isoDay = ms => new Date(ms).toISOString().slice(0, 10);

  function dateRange(start, end) {
    const parse = day => {
      if (!/^\d{4}-\d{2}-\d{2}$/.test(day)) return NaN;
      const ms = Date.parse(day + "T00:00:00Z");
      return Number.isFinite(ms) && isoDay(ms) === day ? ms : NaN;
    };
    const from = parse(start);
    const until = parse(end) + DAY;
    if (!Number.isFinite(from) || !Number.isFinite(until) || from < 0 || until <= from || until - from > 366 * DAY)
      throw new Error("시작일과 종료일을 확인해 주세요. 최대 366일을 조회할 수 있습니다.");
    return {from_ms:from, until_ms:until};
  }

  function monthRange(now) {
    const today = isoDay(now);
    return {start: today.slice(0, 8) + "01", end: today};
  }

  function parseBudget(value) {
    if (!/^[1-9]\d{0,15}$/.test(value) || !Number.isSafeInteger(Number(value)))
      throw new Error("월 예산을 1부터 9,007,199,254,740,991까지의 정수로 입력해 주세요.");
    return Number(value);
  }

  function providerUsage(rows) {
    const providers = new Map();
    for (const row of rows) {
      const entry = providers.get(row.provider) || {tokens: 0n, missing: 0};
      entry.tokens += BigInt(row.total_tokens);
      entry.missing += row.missing_total_rows;
      providers.set(row.provider, entry);
    }
    return providers;
  }

  function budgetSummary(entry, limit, partial) {
    const total = entry?.tokens || 0n;
    const fmt = n => n.toLocaleString("ko-KR");
    const missing = entry?.missing || 0;
    const parts = ["보고 합계 " + fmt(total) + "토큰."];
    if (missing) parts.push("합계 미제공 응답 " + fmt(missing) + "건.");
    if (partial) parts.push("일부 기록만 집계했습니다.");
    if (limit) {
      const left = BigInt(limit) - total;
      if (left < 0n) parts.push("예산보다 " + ((partial || missing) ? "최소 " : "") + fmt(-left) + "토큰 초과했습니다.");
      else if (left === 0n) parts.push("월 예산에 도달했습니다.");
      else if (partial || missing) parts.push("누락된 합계가 있어 남은 예산을 확정할 수 없습니다.");
      else parts.push("기록 기준 남은 예산 " + fmt(left) + "토큰.");
    } else parts.push("월 예산을 설정할 수 있습니다.");
    return parts.join(" ");
  }

  function csv(rows, partial) {
    function field(value) {
      if (typeof value === "number") return String(value);
      let text = String(value);
      if (/^[\s]*[=+@-]/.test(text) || /^[\t\r\n]/.test(text)) text = "'" + text;
      return '"' + text.replaceAll('"', '""') + '"';
    }
    const lines = [columns.map(c => c[1]).concat("집계 범위")];
    for (const row of rows) lines.push(columns.map(c => row[c[0]]).concat(partial ? "일부 기록" : "조회 범위"));
    return "\uFEFF" + lines.map(row => row.map(field).join(",")).join("\r\n") + "\r\n";
  }

  const PRICING_DISCLAIMER =
    "공식 정가표 기반 참고용 추정치이며 실제 공급자 청구서와 다를 수 있습니다. 구독 계정(Codex·Claude)은 별도 API 과금 대상이 아닙니다.";

  const CUSTOM_PRICING_STORAGE_KEY = "naru.usage.customPricing.v1";
  const MAX_CUSTOM_PRICING_ENTRIES = 64;
  const CONTROL_CHAR_RE = /[\u0000-\u001F\u007F]/;

  const PRICING_STATUS_LABELS = Object.freeze({
    custom: "사용자 단가",
    local: "로컬 $0",
    subscription: "구독 포함",
    priced: "참고 정가",
    unknown: "단가 미등록",
  });

  /** @type {Record<string, Array<[string, { input: number, output: number, cacheRead: number, cacheWrite: number }]>>} */
  const REFERENCE_PRICING_RULES = {
    "openai-api": [
      ["gpt-4.1-nano", { input: 0.10, output: 0.40, cacheRead: 0.025, cacheWrite: 0 }],
      ["gpt-4.1-mini", { input: 0.40, output: 1.60, cacheRead: 0.10, cacheWrite: 0 }],
      ["gpt-4.1", { input: 2.00, output: 8.00, cacheRead: 0.50, cacheWrite: 0 }],
      ["gpt-5-mini", { input: 0.25, output: 2.00, cacheRead: 0.025, cacheWrite: 0 }],
      ["gpt-5", { input: 1.25, output: 10.00, cacheRead: 0.125, cacheWrite: 0 }],
      ["gpt-4o-mini", { input: 0.15, output: 0.60, cacheRead: 0.075, cacheWrite: 0 }],
      ["gpt-4o", { input: 2.50, output: 10.00, cacheRead: 1.25, cacheWrite: 0 }],
      ["o4-mini", { input: 1.10, output: 4.40, cacheRead: 0.275, cacheWrite: 0 }],
      ["o3", { input: 2.00, output: 8.00, cacheRead: 0.50, cacheWrite: 0 }],
    ],
    "anthropic-api": [
      ["claude-haiku-4", { input: 1.00, output: 5.00, cacheRead: 0.10, cacheWrite: 1.25 }],
      ["claude-3-5-haiku", { input: 0.80, output: 4.00, cacheRead: 0.08, cacheWrite: 1.00 }],
      ["claude-sonnet-4", { input: 3.00, output: 15.00, cacheRead: 0.30, cacheWrite: 3.75 }],
      ["claude-3-7-sonnet", { input: 3.00, output: 15.00, cacheRead: 0.30, cacheWrite: 3.75 }],
      ["claude-3-5-sonnet", { input: 3.00, output: 15.00, cacheRead: 0.30, cacheWrite: 3.75 }],
      ["claude-opus-4", { input: 15.00, output: 75.00, cacheRead: 1.50, cacheWrite: 18.75 }],
    ],
    "gemini-api": [
      ["gemini-2.5-flash", { input: 0.30, output: 2.50, cacheRead: 0.075, cacheWrite: 0 }],
      ["gemini-2.0-flash", { input: 0.10, output: 0.40, cacheRead: 0.025, cacheWrite: 0 }],
      ["gemini-2.5-pro", { input: 1.25, output: 10.00, cacheRead: 0.31, cacheWrite: 0 }],
      ["gemini-3", { input: 2.00, output: 12.00, cacheRead: 0.50, cacheWrite: 0 }],
    ],
  };

  /**
   * Builds a normalized lookup key (`provider::model`) for custom pricing entries.
   * @param {unknown} provider
   * @param {unknown} model
   * @returns {string}
   */
  function customPriceKey(provider, model) {
    if (typeof provider !== "string" || typeof model !== "string") return "";
    if (CONTROL_CHAR_RE.test(provider) || CONTROL_CHAR_RE.test(model)) return "";
    const p = provider.trim().toLowerCase();
    const m = model.trim().toLowerCase();
    if (!p || !m || p.includes("::")) return "";
    return p + "::" + m;
  }

  /**
   * Parses a USD per 1M tokens rate in the inclusive range 0..=10000.
   * @param {unknown} raw
   * @returns {number}
   */
  function parseCustomPriceRate(raw) {
    let n;
    if (typeof raw === "number") {
      n = raw;
    } else if (typeof raw === "string") {
      const s = raw.trim();
      if (!s) throw new Error("단가를 입력해 주세요 (0~10,000 USD / 1M 토큰).");
      if (/^-/.test(s)) throw new Error("단가는 0 이상이어야 합니다.");
      if (!/^(?:\d+(?:\.\d+)?|\.\d+)$/.test(s)) {
        throw new Error("유효한 숫자 단가를 입력해 주세요 (0~10,000 USD / 1M 토큰).");
      }
      n = Number(s);
    } else {
      throw new Error("유효한 숫자 단가를 입력해 주세요 (0~10,000 USD / 1M 토큰).");
    }
    if (!Number.isFinite(n)) {
      throw new Error("유효한 숫자 단가를 입력해 주세요 (0~10,000 USD / 1M 토큰).");
    }
    if (n < 0) throw new Error("단가는 0 이상이어야 합니다.");
    if (n > 10000) throw new Error("단가는 10,000 USD 이하로 입력해 주세요.");
    return n === 0 ? 0 : n;
  }

  /**
   * Validates and normalizes up to 64 custom pricing entries keyed by `provider::model`.
   * @param {unknown} raw
   * @returns {Record<string, { input: number, output: number, cacheRead: number, cacheWrite: number }>}
   */
  function normalizeCustomPricingMap(raw) {
    /** @type {Record<string, { input: number, output: number, cacheRead: number, cacheWrite: number }>} */
    const out = {};
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) return out;
    for (const [rawKey, entry] of Object.entries(raw)) {
      if (Object.keys(out).length >= MAX_CUSTOM_PRICING_ENTRIES) break;
      if (typeof rawKey !== "string" || CONTROL_CHAR_RE.test(rawKey)) continue;
      const sep = rawKey.indexOf("::");
      if (sep <= 0) continue;
      const pRaw = rawKey.slice(0, sep);
      const mRaw = rawKey.slice(sep + 2);
      if (pRaw.length > 128 || mRaw.length > 256) continue;
      const key = customPriceKey(pRaw, mRaw);
      if (!key) continue;
      if (!entry || typeof entry !== "object" || Array.isArray(entry)) continue;
      try {
        const input = parseCustomPriceRate(entry.input);
        const output = parseCustomPriceRate(entry.output);
        const cacheRead =
          entry.cacheRead === undefined || entry.cacheRead === "" ? 0 : parseCustomPriceRate(entry.cacheRead);
        const cacheWrite =
          entry.cacheWrite === undefined || entry.cacheWrite === "" ? 0 : parseCustomPriceRate(entry.cacheWrite);
        out[key] = { input, output, cacheRead, cacheWrite };
      } catch {
        continue;
      }
    }
    return out;
  }

  /**
   * Looks up custom or official reference pricing (USD per 1M tokens) for a provider/model pair.
   * Returns null for subscription providers and unrecognized models when no custom entry exists.
   * @param {unknown} provider
   * @param {unknown} model
   * @param {unknown} [customPricing]
   * @returns {{ input: number, output: number, cacheRead: number, cacheWrite: number, source?: "custom" } | null}
   */
  function lookupReferencePricing(provider, model, customPricing) {
    if (customPricing && typeof customPricing === "object" && !Array.isArray(customPricing)) {
      const key = customPriceKey(provider, model);
      if (key && Object.prototype.hasOwnProperty.call(customPricing, key)) {
        const entry = customPricing[key];
        if (entry && typeof entry === "object" && !Array.isArray(entry)) {
          try {
            const input = parseCustomPriceRate(entry.input);
            const output = parseCustomPriceRate(entry.output);
            const cacheRead =
              entry.cacheRead === undefined || entry.cacheRead === "" ? 0 : parseCustomPriceRate(entry.cacheRead);
            const cacheWrite =
              entry.cacheWrite === undefined || entry.cacheWrite === "" ? 0 : parseCustomPriceRate(entry.cacheWrite);
            return { input, output, cacheRead, cacheWrite, source: "custom" };
          } catch {
            // Fall through to built-in rules when the custom entry is malformed.
          }
        }
      }
    }
    const p = typeof provider === "string" ? provider.trim().toLowerCase() : "";
    if (!p) return null;
    if (p === "local-openai") {
      return { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 };
    }
    if (p === "openai-codex" || p === "claude-code") {
      return null;
    }
    const rules = REFERENCE_PRICING_RULES[p];
    if (!rules) return null;
    const m = typeof model === "string" ? model.trim().toLowerCase() : "";
    if (!m) return null;
    for (const [pattern, rate] of rules) {
      if (m.includes(pattern)) {
        return { ...rate };
      }
    }
    return null;
  }

  /**
   * Formats a USD amount for dashboard display.
   * @param {unknown} value
   * @returns {string}
   */
  function formatUsd(value) {
    if (typeof value !== "number" || !Number.isFinite(value)) return "—";
    if (value === 0) return "$0.00";
    const abs = Math.abs(value);
    const sign = value < 0 ? "-" : "";
    if (abs > 0 && abs < 0.1) return sign + "$" + abs.toFixed(4);
    return sign + "$" + abs.toFixed(2);
  }

  /**
   * Aggregates token counts, cache hit rates, estimated BYOK costs, and cache savings.
   * @param {Array<Record<string, any>>} rows
   * @param {unknown} [customPricing]
   */
  function summarizeUsageAnalytics(rows, customPricing) {
    const list = Array.isArray(rows) ? rows : [];
    const customMap = normalizeCustomPricingMap(customPricing);
    const safeNum = v => (typeof v === "number" && Number.isFinite(v) && v >= 0 ? v : 0);

    let totalInput = 0;
    let totalOutput = 0;
    let totalCacheRead = 0;
    let totalCacheWrite = 0;
    let totalReportedTokens = 0;
    let pricedOrLocalRows = 0;
    let unpricedRowCount = 0;
    let costSum = 0;
    let savingsSum = 0;

    /** @type {Map<string, any>} */
    const groups = new Map();

    for (const row of list) {
      const provider = typeof row?.provider === "string" ? row.provider : "";
      const model = typeof row?.model === "string" ? row.model : "";
      const input = safeNum(row?.input);
      const output = safeNum(row?.output);
      const cacheRead = safeNum(row?.cache_read);
      const cacheWrite = safeNum(row?.cache_write);
      const totalTokens = safeNum(row?.total_tokens);

      totalInput += input;
      totalOutput += output;
      totalCacheRead += cacheRead;
      totalCacheWrite += cacheWrite;
      totalReportedTokens += totalTokens;

      const pNorm = provider.trim().toLowerCase();
      const pricing = lookupReferencePricing(provider, model, customMap);
      /** @type {"custom" | "local" | "subscription" | "priced" | "unknown"} */
      let pricingStatus = "unknown";
      if (pricing && pricing.source === "custom") pricingStatus = "custom";
      else if (pNorm === "local-openai") pricingStatus = "local";
      else if (pNorm === "openai-codex" || pNorm === "claude-code") pricingStatus = "subscription";
      else if (pricing !== null) pricingStatus = "priced";

      let rowCost = 0;
      let rowSavings = 0;
      if (pricing !== null) {
        pricedOrLocalRows += 1;
        rowCost =
          (input * pricing.input +
            output * pricing.output +
            cacheRead * pricing.cacheRead +
            cacheWrite * pricing.cacheWrite) /
          1e6;
        rowSavings = (cacheRead * Math.max(0, pricing.input - pricing.cacheRead)) / 1e6;
        costSum += rowCost;
        savingsSum += rowSavings;
      } else if (pNorm !== "local-openai") {
        unpricedRowCount += 1;
      }

      const key = provider + "\u0000" + model;
      let entry = groups.get(key);
      if (!entry) {
        entry = {
          provider,
          model,
          input: 0,
          output: 0,
          cache_read: 0,
          cache_write: 0,
          total_tokens: 0,
          cache_hit_rate: null,
          estimated_cost_usd: pricing !== null ? 0 : null,
          estimated_cache_savings_usd: pricing !== null ? 0 : null,
          pricing_status: pricingStatus,
        };
        groups.set(key, entry);
      }
      entry.input += input;
      entry.output += output;
      entry.cache_read += cacheRead;
      entry.cache_write += cacheWrite;
      entry.total_tokens += totalTokens;
      if (pricing !== null && entry.estimated_cost_usd !== null && entry.estimated_cache_savings_usd !== null) {
        entry.estimated_cost_usd += rowCost;
        entry.estimated_cache_savings_usd += rowSavings;
      }
    }

    const byProviderModel = [...groups.values()];
    for (const entry of byProviderModel) {
      const denom = entry.input + entry.cache_read;
      entry.cache_hit_rate = denom > 0 ? entry.cache_read / denom : null;
    }
    byProviderModel.sort(
      (a, b) =>
        b.total_tokens - a.total_tokens ||
        a.provider.localeCompare(b.provider) ||
        a.model.localeCompare(b.model)
    );

    const totalDenom = totalInput + totalCacheRead;
    return {
      totalInput,
      totalOutput,
      totalCacheRead,
      totalCacheWrite,
      totalReportedTokens,
      cacheHitRate: totalDenom > 0 ? totalCacheRead / totalDenom : null,
      estimatedCostUsd: pricedOrLocalRows > 0 ? costSum : null,
      estimatedCacheSavingsUsd: pricedOrLocalRows > 0 ? savingsSum : null,
      unpricedRowCount,
      byProviderModel,
    };
  }

  function mount(doc, win) {
    const el = id => doc.getElementById("usage-" + id);
    const from = el("from"), to = el("to"), save = el("save"), more = el("more");
    const status = el("status"), results = el("results"), rows = el("rows"), read = el("read");
    const analytics = el("analytics"), kpiTokens = el("kpi-tokens"), kpiCacheRate = el("kpi-cache-rate");
    const kpiCost = el("kpi-cost"), kpiSavings = el("kpi-savings"), pricingNote = el("pricing-note");
    const modelRows = el("model-rows");
    const now = Date.now();
    from.value = isoDay(now - 29 * DAY);
    to.value = isoDay(now);
    let current = null, epoch = 0, shown = 0;
    const budget = el("budget"), provider = el("provider"), limit = el("limit");
    const balance = el("balance"), note = el("budget-note"), remove = el("remove");
    const customForm = el("custom-pricing-form"), customProvider = el("custom-provider"), customModel = el("custom-model");
    const customInput = el("custom-input"), customOutput = el("custom-output");
    const customCacheRead = el("custom-cache-read"), customCacheWrite = el("custom-cache-write");
    const customSave = el("custom-save"), customStatus = el("custom-status"), customList = el("custom-list");
    const store = win.chrome.storage.local, prefix = "naru.usage.monthBudget.";
    let monthly = null, limits = new Map(), storageReady = false, storageError = false;
    /** @type {Map<string, any> | null} */
    let pendingChanges = new Map();
    /** @type {Record<string, { input: number, output: number, cacheRead: number, cacheWrite: number }>} */
    let customPricing = {};
    let customStorageReady = false, customStorageError = false;
    let hasPendingCustom = false;
    /** @type {Record<string, { input: number, output: number, cacheRead: number, cacheWrite: number }> | null} */
    let pendingCustomValue = null;

    function formatRateSummary(rate) {
      return (
        "입력 $" + rate.input +
        " · 출력 $" + rate.output +
        " · 캐시 읽기 $" + rate.cacheRead +
        " · 캐시 쓰기 $" + rate.cacheWrite +
        " / 1M"
      );
    }

    function renderCustomPricingList() {
      if (!customList) return;
      const entries = Object.entries(customPricing).sort((a, b) => a[0].localeCompare(b[0]));
      if (entries.length === 0) {
        const emptyLi = doc.createElement("li");
        emptyLi.className = "sync-muted";
        emptyLi.textContent = "등록된 사용자 단가가 없습니다.";
        customList.replaceChildren(emptyLi);
        return;
      }
      const nodes = entries.map(([key, rate]) => {
        const sep = key.indexOf("::");
        const pName = sep > 0 ? key.slice(0, sep) : key;
        const mName = sep > 0 ? key.slice(sep + 2) : "";
        const li = doc.createElement("li");
        li.className = "usage-custom-item";
        li.setAttribute("data-custom-key", key);

        const info = doc.createElement("div");
        info.className = "usage-custom-item-info";
        const title = doc.createElement("strong");
        title.className = "usage-custom-item-title";
        title.textContent = pName + " / " + mName;
        const ratesEl = doc.createElement("span");
        ratesEl.className = "usage-custom-item-rates";
        ratesEl.textContent = formatRateSummary(rate);
        info.appendChild(title);
        info.appendChild(ratesEl);

        const removeBtn = doc.createElement("button");
        removeBtn.type = "button";
        removeBtn.className = "sync-button";
        removeBtn.setAttribute("data-role", "usage-custom-remove");
        removeBtn.setAttribute("data-key", key);
        removeBtn.textContent = "삭제";
        removeBtn.addEventListener("click", () => { void removeCustomPricing(key); });

        li.appendChild(info);
        li.appendChild(removeBtn);
        return li;
      });
      customList.replaceChildren(...nodes);
    }

    function refreshAnalyticsIfLoaded() {
      if (current && Array.isArray(current.rows) && current.rows.length > 0) {
        renderAnalytics(current.rows);
      }
    }

    function refreshBudget(resetInput) {
      if (!monthly) return;
      const selected = provider.value;
      const choices = [...new Set([
        "openai-codex",
        "claude-code",
        "openai-api",
        "anthropic-api",
        "gemini-api",
        "local-openai",
        ...monthly.keys(),
        ...limits.keys(),
      ])].sort();
      provider.replaceChildren(...choices.map(name => new win.Option(name, name)));
      provider.value = choices.includes(selected) ? selected : (monthly.keys().next().value || choices[0]);
      const saved = limits.get(provider.value);
      if (resetInput || selected !== provider.value) limit.value = saved ? String(saved) : "";
      balance.textContent = budgetSummary(monthly.get(provider.value), saved, current.partial);
      remove.disabled = !storageReady || !saved;
      limit.disabled = !storageReady;
      const submitBtn = budget.querySelector('[type="submit"]');
      if (submitBtn) submitBtn.disabled = !storageReady;
      if (storageError) note.textContent = "이 프로필에서 예산 설정을 읽지 못했습니다.";
    }

    function updateLimit(map, key, value) {
      const name = key.slice(prefix.length);
      if (Number.isSafeInteger(value) && value > 0) map.set(name, value);
      else map.delete(name);
    }
    function storageChanged(changes, area) {
      if (area !== "local" || !changes || typeof changes !== "object") return;
      let changed = false, selectedChanged = false;
      for (const [key, change] of Object.entries(changes)) {
        if (key === CUSTOM_PRICING_STORAGE_KEY) {
          const nextMap = normalizeCustomPricingMap(change?.newValue);
          if (!customStorageReady && !customStorageError) {
            hasPendingCustom = true;
            pendingCustomValue = nextMap;
          } else {
            customPricing = nextMap;
            renderCustomPricingList();
            refreshAnalyticsIfLoaded();
          }
          continue;
        }
        if (!key.startsWith(prefix)) continue;
        changed = true;
        if (key === prefix + provider.value) selectedChanged = true;
        if (pendingChanges) pendingChanges.set(key, change.newValue);
        else updateLimit(limits, key, change.newValue);
      }
      if (changed && !pendingChanges) refreshBudget(selectedChanged);
    }
    win.chrome.storage.onChanged.addListener(storageChanged);
    async function loadBudgets() {
      try {
        const keys = (await store.getKeys()).filter(key => key.startsWith(prefix));
        for (const [key, value] of Object.entries(await store.get(keys))) updateLimit(limits, key, value);
        if (pendingChanges) for (const [key, value] of pendingChanges) updateLimit(limits, key, value);
        storageReady = true;
      } catch (_) { storageError = true; }
      pendingChanges = null;
      refreshBudget(true);
    }
    async function loadCustomPricing() {
      try {
        const stored = await store.get([CUSTOM_PRICING_STORAGE_KEY]);
        customPricing = hasPendingCustom && pendingCustomValue
          ? pendingCustomValue
          : normalizeCustomPricingMap(stored?.[CUSTOM_PRICING_STORAGE_KEY]);
        customStorageReady = true;
      } catch (_) {
        customStorageError = true;
        if (customStatus) customStatus.textContent = "이 프로필에서 사용자 단가 설정을 읽지 못했습니다.";
      }
      hasPendingCustom = false;
      pendingCustomValue = null;
      renderCustomPricingList();
      refreshAnalyticsIfLoaded();
    }
    loadBudgets();
    const customLoadPromise = loadCustomPricing();

    async function removeCustomPricing(key) {
      await customLoadPromise;
      if (!customStorageReady) {
        if (customStatus) customStatus.textContent = "이 프로필에서 사용자 단가 설정을 읽지 못했습니다.";
        return;
      }
      const next = { ...customPricing };
      delete next[key];
      try {
        await store.set({ [CUSTOM_PRICING_STORAGE_KEY]: next });
        customPricing = next;
        renderCustomPricingList();
        refreshAnalyticsIfLoaded();
        if (customStatus) customStatus.textContent = "사용자 단가를 삭제했습니다.";
      } catch (error) {
        if (customStatus) customStatus.textContent = error?.message || "사용자 단가를 삭제하지 못했습니다.";
      }
    }

    if (customForm) {
      customForm.addEventListener("submit", async event => {
        event.preventDefault();
        await customLoadPromise;
        if (!customStorageReady) {
          if (customStatus) customStatus.textContent = "이 프로필에서 사용자 단가 설정을 읽지 못했습니다.";
          return;
        }
        if (customSave) customSave.disabled = true;
        try {
          const pRaw = customProvider ? String(customProvider.value || "").trim() : "";
          const mRaw = customModel ? String(customModel.value || "").trim() : "";
          if (!pRaw || CONTROL_CHAR_RE.test(pRaw) || pRaw.includes("::") || pRaw.length > 64) {
            throw new Error("공급자 이름을 올바르게 입력해 주세요.");
          }
          if (!mRaw || CONTROL_CHAR_RE.test(mRaw) || mRaw.length > 128) {
            throw new Error("모델 이름을 올바르게 입력해 주세요.");
          }
          const key = customPriceKey(pRaw, mRaw);
          if (!key) throw new Error("공급자와 모델 이름을 모두 입력해 주세요.");
          if (!Object.prototype.hasOwnProperty.call(customPricing, key) && Object.keys(customPricing).length >= MAX_CUSTOM_PRICING_ENTRIES) {
            throw new Error("사용자 단가는 최대 64개까지 등록할 수 있습니다.");
          }
          const inputRate = parseCustomPriceRate(customInput ? customInput.value : "");
          const outputRate = parseCustomPriceRate(customOutput ? customOutput.value : "");
          const crText = customCacheRead ? String(customCacheRead.value || "").trim() : "";
          const cwText = customCacheWrite ? String(customCacheWrite.value || "").trim() : "";
          const cacheReadRate = crText === "" ? 0 : parseCustomPriceRate(crText);
          const cacheWriteRate = cwText === "" ? 0 : parseCustomPriceRate(cwText);

          const next = {
            ...customPricing,
            [key]: { input: inputRate, output: outputRate, cacheRead: cacheReadRate, cacheWrite: cacheWriteRate },
          };
          await store.set({ [CUSTOM_PRICING_STORAGE_KEY]: next });
          customPricing = next;
          renderCustomPricingList();
          refreshAnalyticsIfLoaded();
          if (customProvider) customProvider.value = "";
          if (customModel) customModel.value = "";
          if (customInput) customInput.value = "";
          if (customOutput) customOutput.value = "";
          if (customCacheRead) customCacheRead.value = "";
          if (customCacheWrite) customCacheWrite.value = "";
          if (customStatus) customStatus.textContent = "사용자 단가를 저장했습니다.";
        } catch (error) {
          if (customStatus) customStatus.textContent = error?.message || "사용자 단가를 저장하지 못했습니다.";
        } finally {
          if (customSave) customSave.disabled = false;
        }
      });
    }

    provider.addEventListener("change", () => { note.textContent = ""; refreshBudget(true); });
    async function editBudget(clear) {
      if (!storageReady || !monthly) return;
      const owner = provider.value, key = prefix + owner;
      let value;
      try {
        if (clear) await store.remove(key);
        else { value = parseBudget(limit.value.trim()); await store.set({[key]: value}); }
        // onChanged also updates other open usage pages.
        if (monthly && owner === provider.value) note.textContent = clear ? "월 예산을 해제했습니다." : "월 예산을 저장했습니다.";
      } catch (error) {
        if (owner === provider.value) note.textContent = error.message || "예산 설정을 변경하지 못했습니다.";
      }
    }
    budget.addEventListener("submit", event => { event.preventDefault(); editBudget(false); });
    remove.addEventListener("click", () => editBudget(true));
    el("month").addEventListener("click", () => {
      const month = monthRange(Date.now());
      from.value = month.start; to.value = month.end;
      el("form").requestSubmit();
    });
    for (const [, title] of columns) {
      const th = doc.createElement("th");
      th.scope = "col"; th.textContent = title;
      el("head").appendChild(th);
    }
    function clearAnalytics() {
      if (analytics) analytics.hidden = true;
      if (kpiTokens) kpiTokens.textContent = "";
      if (kpiCacheRate) kpiCacheRate.textContent = "";
      if (kpiCost) kpiCost.textContent = "";
      if (kpiSavings) kpiSavings.textContent = "";
      if (pricingNote) pricingNote.textContent = "";
      if (modelRows) modelRows.replaceChildren();
    }
    function renderAnalytics(reportRows) {
      if (!analytics || !modelRows) return;
      if (!Array.isArray(reportRows) || reportRows.length === 0) {
        clearAnalytics();
        return;
      }
      const summary = summarizeUsageAnalytics(reportRows, customPricing);
      analytics.hidden = false;
      if (kpiTokens) kpiTokens.textContent = summary.totalReportedTokens.toLocaleString("ko-KR");
      if (kpiCacheRate) kpiCacheRate.textContent = summary.cacheHitRate === null ? "—" : (summary.cacheHitRate * 100).toFixed(1) + "%";
      if (kpiCost) kpiCost.textContent = formatUsd(summary.estimatedCostUsd);
      if (kpiSavings) kpiSavings.textContent = formatUsd(summary.estimatedCacheSavingsUsd);
      if (pricingNote) pricingNote.textContent = PRICING_DISCLAIMER;
      const trNodes = summary.byProviderModel.map(entry => {
        const tr = doc.createElement("tr");
        const cells = [
          entry.provider || "—",
          entry.model || "—",
          entry.cache_hit_rate === null ? "—" : (entry.cache_hit_rate * 100).toFixed(1) + "%",
          formatUsd(entry.estimated_cost_usd),
          formatUsd(entry.estimated_cache_savings_usd),
          PRICING_STATUS_LABELS[entry.pricing_status] || PRICING_STATUS_LABELS.unknown,
        ];
        for (const text of cells) {
          const td = doc.createElement("td");
          td.textContent = text;
          tr.appendChild(td);
        }
        return tr;
      });
      modelRows.replaceChildren(...trNodes);
    }
    function invalidate() {
      epoch++;
      current = null; shown = 0;
      monthly = null; budget.hidden = true; note.textContent = "";
      rows.replaceChildren();
      clearAnalytics();
      save.disabled = true; more.hidden = true; results.hidden = true; read.disabled = false;
      status.textContent = "";
    }
    function showPage() {
      const chunk = current.rows.slice(shown, shown + 100);
      const frag = doc.createDocumentFragment();
      for (const row of chunk) {
        const tr = doc.createElement("tr");
        for (const [key] of columns) {
          const td = doc.createElement("td");
          const value = row[key];
          td.textContent = typeof value === "number" ? value.toLocaleString("ko-KR") : value;
          tr.appendChild(td);
        }
        frag.appendChild(tr);
      }
      rows.appendChild(frag);
      shown += chunk.length;
      more.hidden = shown >= current.rows.length;
    }
    for (const input of [from, to]) input.addEventListener("input", invalidate);
    win.addEventListener("pagehide", event => {
      invalidate();
      if (!event.persisted) win.chrome.storage.onChanged.removeListener(storageChanged);
    });
    more.addEventListener("click", () => { if (current) showPage(); });
    el("form").addEventListener("submit", async event => {
      event.preventDefault();
      invalidate();
      const mine = epoch;
      let range;
      try { range = dateRange(from.value, to.value); } catch (error) { status.textContent = error.message; return; }
      read.disabled = true;
      status.textContent = "대화에 기록된 사용량을 읽는 중입니다.";
      try {
        const reply = await win.naruApi("POST", "/v1/usage-report", range);
        if (mine !== epoch) return;
        const data = reply.json;
        if (reply.status !== 200 || !data || !Array.isArray(data.rows)) throw new Error(data?.error || "사용량을 읽지 못했습니다.");
        current = data;
        const month = monthRange(Date.now());
        if (from.value === month.start && to.value === month.end) {
          monthly = providerUsage(data.rows);
          budget.hidden = false;
          refreshBudget(true);
        }
        results.hidden = !data.rows.length; save.disabled = !data.rows.length;
        renderAnalytics(data.rows);
        showPage();
        const unavailable = data.rows.reduce((total, row) => total + row.unreported_rows, 0);
        let summary = data.rows.length ? "집계 항목 " + data.rows.length + "개. 사용량을 보내지 않은 응답 " + unavailable + "개." : "이 기간에 집계할 응답이 없습니다.";
        if (data.duplicate_rows_skipped) summary += " 복제본에서 중복 응답 " + data.duplicate_rows_skipped.toLocaleString("ko-KR") + "개를 제외했습니다.";
        if (data.partial) summary += " 일부 기록만 집계했습니다. CSV에도 같은 범위의 수치가 담깁니다.";
        status.textContent = summary;
      } catch (error) {
        if (mine === epoch) status.textContent = error.message || "사용량을 읽지 못했습니다.";
      } finally { if (mine === epoch) read.disabled = false; }
    });
    save.addEventListener("click", () => {
      if (!current || !current.rows.length) return;
      const blob = new Blob([csv(current.rows, current.partial)], {type:"text/csv;charset=utf-8"});
      const ref = win.URL.createObjectURL(blob), a = doc.createElement("a");
      a.href = ref;
      a.download = "나루-토큰-사용량-" + from.value + "_" + to.value + ".csv";
      try { doc.body.appendChild(a); a.click(); }
      finally { a.remove(); win.setTimeout(() => win.URL.revokeObjectURL(ref), 15000); }
    });
  }
  if (typeof module === "object" && module.exports) {
    module.exports = {
      CUSTOM_PRICING_STORAGE_KEY,
      dateRange,
      monthRange,
      parseBudget,
      providerUsage,
      budgetSummary,
      csv,
      customPriceKey,
      parseCustomPriceRate,
      normalizeCustomPricingMap,
      lookupReferencePricing,
      summarizeUsageAnalytics,
      formatUsd,
      mount,
    };
  } else mount(r.document, r);
})(typeof globalThis === "undefined" ? this : globalThis);
