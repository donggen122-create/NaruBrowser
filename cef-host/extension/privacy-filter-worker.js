// Opt-in local "사이트 요청 차단" (docs: browser.privacy). The user types third-party DNS hostnames; this
// service-worker module turns them into ONE chrome.declarativeNetRequest dynamic block rule with a reserved id.
// No default list, no network, no analytics, no cookie/request-content access, no host permission.
// The canonical preferences live in chrome.storage.local; the DNR rule is derived from them and re-applied
// ("repair") at every worker start, so a half-finished change never leaves a state nobody chose.
(function (root) {
  "use strict";

  const STORE_KEY = "naru.privacyFilter.v1";
  const RULE_ID = 7310001;            // reserved; no other feature's dynamic rule may use it
  const MESSAGE_TYPE = "naru:privacy-filter";
  const PAGE = "privacy-filter.html";
  // 10,000 ordinary DNS names are one DNR rule of roughly 250 KB; chrome.storage.local (10 MB) holds that easily.
  // MAX_LIST_BYTES bounds the total name text so the exported file always stays under MAX_IMPORT_BYTES (1 MiB)
  // and can be imported again.
  const MAX_DOMAINS = 10000;
  const MAX_EXCEPTIONS = 50;
  const MAX_IMPORT_BYTES = 1024 * 1024;
  const MAX_LIST_BYTES = 1000 * 1000;
  const SAMPLE_DOMAINS = 20;
  const SAMPLE_UNSUPPORTED = 5;
  const EXPORT_FILENAME = "naru-site-block-list.txt";
  /** @type {() => { version: number, paused: boolean, domains: string[], exceptions: string[], subscription?: any, subRevision?: number }} */
  const emptyState = () => ({ version: 1, paused: false, domains: [], exceptions: [] });

  // A plain DNS hostname (or dotted IPv4) in canonical lowercase punycode, or { error }.
  function normalizeHost(raw) {
    if (typeof raw !== "string") return { error: "도메인을 입력하세요." };
    let text = raw.trim();
    if (!text) return { error: "도메인을 입력하세요." };
    if (text.length > 253) return { error: "도메인이 너무 깁니다." };
    if (text.includes("*")) return { error: "와일드카드(*)는 쓸 수 없습니다. 도메인을 그대로 입력하면 하위 도메인도 함께 적용됩니다." };
    if (text.includes("@")) return { error: "사용자 정보(@)가 들어간 주소는 쓸 수 없습니다." };
    if (/[/\\?#]/.test(text)) return { error: "주소나 경로가 아니라 도메인(예: tracker.example)만 입력하세요." };
    if (text.includes(":")) return { error: "포트·프로토콜(:)이 들어간 값은 쓸 수 없습니다. 도메인만 입력하세요." };
    if (/\s/.test(text)) return { error: "공백이 들어간 값은 쓸 수 없습니다." };
    if (/[\u0000- \u007f]/.test(text) || /[\[\]%<>"'`^|{}(),;=+!$&~]/.test(text)) return { error: "도메인에 쓸 수 없는 문자가 있습니다." };
    if (text.endsWith(".")) text = text.slice(0, -1);
    // The URL parser would silently rewrite shorthand/hex numeric hosts ("1.2.3", "0x7f.1"); judge the raw text.
    const rawLast = text.split(".").pop();
    if (rawLast && /^(0x[0-9a-f]*|[0-9]+)$/i.test(rawLast)) {
      const parts = text.split(".");
      const ok = parts.length === 4 && parts.every((l) => /^(0|[1-9][0-9]{0,2})$/.test(l) && Number(l) <= 255);
      return ok ? { host: text } : { error: "IP 주소 형식이 올바르지 않습니다. 점으로 나눈 IPv4 주소 4칸을 입력하세요." };
    }
    let host = "";
    try { host = new URL("http://" + text + "/").hostname; } catch { return { error: "올바른 도메인이 아닙니다." }; }
    if (!host || host.length > 253) return { error: "올바른 도메인이 아닙니다." };
    const labels = host.split(".");
    if (labels.some((l) => !l || l.length > 63 || !/^[a-z0-9-]+$/.test(l) || l.startsWith("-") || l.endsWith("-"))) {
      return { error: "올바른 도메인이 아닙니다." };
    }
    if (labels.length < 2) return { error: "최상위 도메인만으로는 범위가 너무 넓습니다. tracker.example처럼 입력하세요." };
    return { host };
  }

  // The one optional subscription source: a public https URL without credentials or fragment.
  // This is only validation; the worker never fetches it (the settings page does, on an explicit button).
  const MAX_URL_LENGTH = 2048;
  function normalizeSubscriptionUrl(raw) {
    if (typeof raw !== "string" || !raw.trim()) return { error: "목록 주소(https://…)를 입력하세요." };
    const text = raw.trim();
    if (text.length > MAX_URL_LENGTH) return { error: "목록 주소가 너무 깁니다." };
    let u;
    try { u = new URL(text); } catch { return { error: "올바른 주소가 아닙니다." }; }
    if (u.protocol !== "https:") return { error: "https:// 로 시작하는 주소만 사용할 수 있습니다." };
    if (u.username || u.password) return { error: "주소에 사용자 이름이나 비밀번호를 넣을 수 없습니다." };
    const host = u.hostname;
    if (host.startsWith("[") || host.includes(":") || isIpv4(host) || isLocalName(host) || normalizeHost(host).error) {
      return { error: "공개된 도메인 이름의 주소만 사용할 수 있습니다. IP 주소와 로컬 주소는 쓸 수 없습니다." };
    }
    u.hash = "";
    return { url: u.href };
  }

  const sameOrdered = (a, b) => a.length === b.length && a.every((v, i) => v === b[i]);
  // Manual domains first, then the subscription's domains that are not already manual: what is actually blocked.
  function effectiveDomains(state) {
    if (!state.subscription) return state.domains;
    const manual = new Set(state.domains);
    return state.domains.concat(state.subscription.domains.filter((h) => !manual.has(h)));
  }

  // Reads whatever is stored and returns a coherent state (unknown/corrupt parts are dropped, never guessed).
  // Older states have only domains/exceptions/paused; `subscription` and `subRevision` exist only after a subscribe.
  function canonicalState(value) {
    const out = emptyState();
    if (!value || typeof value !== "object" || value.version !== 1) return out;
    out.paused = value.paused === true;
    for (const [field, cap] of /** @type {[string, number][]} */ ([["domains", MAX_DOMAINS], ["exceptions", MAX_EXCEPTIONS]])) {
      const seen = new Set();
      for (const item of Array.isArray(value[field]) ? value[field] : []) {
        const r = normalizeHost(item);
        if (r.host && !seen.has(r.host) && seen.size < cap) { seen.add(r.host); out[field].push(r.host); }
      }
    }
    const sub = value.subscription;
    const url = sub && typeof sub === "object" ? normalizeSubscriptionUrl(sub.url) : { error: true };
    if (url.url) {
      const manual = /** @type {Set<string>} */ (new Set(out.domains));
      /** @type {Set<string>} */
      const seen = new Set();
      /** @type {string[]} */
      const domains = [];
      let union = manual.size;
      for (const item of Array.isArray(sub.domains) ? sub.domains : []) {
        const r = normalizeHost(item);
        if (!r.host || seen.has(r.host) || isIpv4(r.host) || isLocalName(r.host)) continue;
        if (!manual.has(r.host)) { if (union >= MAX_DOMAINS) continue; union += 1; }
        seen.add(r.host); domains.push(r.host);
      }
      out.subscription = { url: url.url, domains, updatedAt: Number.isFinite(sub.updatedAt) ? sub.updatedAt : 0 };
    }
    if (Number.isSafeInteger(value.subRevision) && value.subRevision > 0) out.subRevision = value.subRevision;
    return out;
  }

  // ---- Local filter list files (explicitly chosen by the user; parsing never touches the network) ----
  // Accepted lines: one hostname; a hosts line "0.0.0.0|127.0.0.1|:: name [name...]"; "||name^" (exactly that shape,
  // which means "the name and its subdomains" — the same thing a typed domain means here). Everything else
  // (modifiers like $third-party, paths, wildcards, @@ exceptions, ports, other addresses) is counted as unsupported
  // and never guessed at. IP literals and local aliases (localhost, *.local ...) are never imported.
  const SINK_ADDRESSES = new Set(["0.0.0.0", "127.0.0.1", "::"]);
  const LOCAL_NAMES = new Set(["localhost", "localhost.localdomain", "local", "broadcasthost", "ip6-localhost",
    "ip6-loopback", "ip6-localnet", "ip6-mcastprefix", "ip6-allnodes", "ip6-allrouters", "ip6-allhosts"]);
  const isLocalName = (host) => LOCAL_NAMES.has(host) || /\.(localhost|localdomain|local)$/.test(host);
  const isIpv4 = (host) => /^[0-9]{1,3}(\.[0-9]{1,3}){3}$/.test(host);
  const ABP_DOMAIN = /^\|\|([^\s^|*\/\\:?#$@%,]+)\^$/;
  const clip = (s) => (s.length > 60 ? s.slice(0, 60) + "…" : s);
  const utf8Length = (s) => new TextEncoder().encode(s).length;

  function parseFilterList(text) {
    const counts = { lines: 0, blank: 0, comments: 0, entries: 0, accepted: 0, duplicates: 0, unsupported: 0 };
    const accepted = [], seen = new Set(), unsupportedSamples = [];
    const entry = (name, shown) => {
      counts.entries += 1;
      const r = typeof name === "string" ? normalizeHost(name) : { error: true };
      if (r.error || isIpv4(r.host) || isLocalName(r.host)) {
        counts.unsupported += 1;
        if (unsupportedSamples.length < SAMPLE_UNSUPPORTED) unsupportedSamples.push(clip(shown === undefined ? String(name) : shown));
      } else if (seen.has(r.host)) counts.duplicates += 1;
      else { seen.add(r.host); accepted.push(r.host); counts.accepted += 1; }
    };
    const source = text.charCodeAt(0) === 0xfeff ? text.slice(1) : text;
    for (const raw of source.split(/\r\n|\r|\n/)) {
      counts.lines += 1;
      const trimmed = raw.trim();
      if (!trimmed) { counts.blank += 1; continue; }
      if (trimmed[0] === "#" || trimmed[0] === "!") { counts.comments += 1; continue; }
      if (trimmed.startsWith("||")) { const m = ABP_DOMAIN.exec(trimmed); entry(m ? m[1] : null, trimmed); continue; }
      const line = trimmed.replace(/\s+#.*$/, "");
      const tokens = line.split(/\s+/);
      if (tokens.length === 1) entry(tokens[0]);
      else if (SINK_ADDRESSES.has(tokens[0].toLowerCase())) tokens.slice(1).forEach((t) => entry(t));
      else entry(null, line);
    }
    return { counts, accepted, unsupportedSamples };
  }

  const listBytes = (names) => names.reduce((sum, n) => sum + n.length + 1, 0);

  // What importing `text` would do to `state`. Pure; { error } for unusable input, otherwise a plan whose
  // `problem` (when set) means the import must not be applied.
  function planImport(text, state) {
    if (typeof text !== "string") return { error: "가져올 파일 내용이 없습니다." };
    if (text.length > MAX_IMPORT_BYTES || utf8Length(text) > MAX_IMPORT_BYTES) {
      return { error: "파일이 너무 큽니다. 1 MiB 이하의 파일만 가져올 수 있습니다." };
    }
    const parsed = parseFilterList(text);
    const known = new Set(state.domains);
    const fresh = parsed.accepted.filter((h) => !known.has(h));
    const counts = { ...parsed.counts, alreadyListed: parsed.accepted.length - fresh.length, newCount: fresh.length };
    // Names already in the subscription are still imported as manual ones (they then survive unsubscribing),
    // so only names new to the effective union count against the limits.
    const union = effectiveDomains(state);
    const unionSet = new Set(union);
    const grow = fresh.filter((h) => !unionSet.has(h));
    const total = state.domains.length + fresh.length;
    const unionTotal = union.length + grow.length;
    let problem = "";
    if (!parsed.counts.accepted) problem = "가져올 수 있는 도메인이 없습니다.";
    else if (!fresh.length) problem = "새로 추가할 도메인이 없습니다. 모두 이미 목록에 있습니다.";
    else if (unionTotal > MAX_DOMAINS) problem = `가져오면 도메인이 ${unionTotal}개가 되어 최대 ${MAX_DOMAINS}개를 넘습니다.`;
    else if (listBytes(union) + listBytes(grow) > MAX_LIST_BYTES) problem = "가져오면 목록의 전체 크기가 한도를 넘습니다.";
    return { fresh, counts, total, problem, sample: fresh.slice(0, SAMPLE_DOMAINS), unsupportedSamples: parsed.unsupportedSamples };
  }

  // What subscribing (or updating) to `url` with the fetched `text` would do. Pure; { error } for unusable input,
  // otherwise a plan whose `problem` (when set) means it must not be applied.
  function planSubscription(text, url, state) {
    if (typeof text !== "string") return { error: "받은 목록 내용이 없습니다." };
    if (text.length > MAX_IMPORT_BYTES || utf8Length(text) > MAX_IMPORT_BYTES) {
      return { error: "목록이 너무 큽니다. 1 MiB 이하의 목록만 사용할 수 있습니다." };
    }
    const parsed = parseFilterList(text);
    const accepted = parsed.accepted;
    const current = state.subscription;
    const before = new Set(current ? current.domains : []);
    const after = new Set(accepted);
    const added = accepted.filter((h) => !before.has(h));
    const removed = current ? current.domains.filter((h) => !after.has(h)) : [];
    const manual = new Set(state.domains);
    const next = { ...state, subscription: { url, domains: accepted, updatedAt: 0 } };
    const union = effectiveDomains(next);
    const unchanged = Boolean(current) && current.url === url && !added.length && !removed.length;
    let problem = "";
    if (!accepted.length) problem = "사용할 수 있는 도메인이 없습니다.";
    else if (unchanged) problem = "받은 목록이 현재 구독 내용과 같습니다. 바꿀 것이 없습니다.";
    else if (union.length > MAX_DOMAINS) problem = `구독하면 도메인이 ${union.length}개가 되어 최대 ${MAX_DOMAINS}개를 넘습니다.`;
    else if (listBytes(union) > MAX_LIST_BYTES) problem = "구독하면 목록의 전체 크기가 한도를 넘습니다.";
    return {
      accepted, problem, unchanged,
      preview: {
        url, host: new URL(url).hostname, counts: parsed.counts, isUpdate: Boolean(current),
        remoteCount: accepted.length, previousCount: before.size, added: added.length, removed: removed.length,
        keptManual: accepted.filter((h) => manual.has(h)).length,
        effectiveBefore: effectiveDomains(state).length, effectiveAfter: union.length,
        addedSample: added.slice(0, SAMPLE_DOMAINS), removedSample: removed.slice(0, SAMPLE_DOMAINS),
        unsupportedSamples: parsed.unsupportedSamples, problem, canApply: !problem, baseRevision: state.subRevision || 0,
      },
    };
  }

  function exportText(state) {
    const names = effectiveDomains(state);
    const head = [`# 나루 사이트 요청 차단 목록 — 도메인 ${names.length}개`,
      state.subscription ? "# 한 줄에 도메인 하나입니다. 구독 목록의 도메인이 함께 담기며, 예외 사이트와 일시 중지 설정은 포함되지 않습니다."
        : "# 한 줄에 도메인 하나입니다. 예외 사이트와 일시 중지 설정은 포함되지 않습니다."];
    return head.concat(names).join("\n") + "\n";
  }

  // The single dynamic rule for a state, or null when nothing should be blocked (empty list or paused).
  function buildRule(state) {
    const names = effectiveDomains(state);
    if (state.paused || !names.length) return null;
    const condition = {
      requestDomains: names.slice(),
      domainType: "thirdParty",
      excludedResourceTypes: ["main_frame"],
    };
    if (state.exceptions.length) condition.excludedInitiatorDomains = state.exceptions.slice();
    return { id: RULE_ID, priority: 1, action: { type: "block" }, condition };
  }

  function create(chromeApi) {
    const dnr = chromeApi.declarativeNetRequest;
    const area = chromeApi.storage.local;
    let tail = Promise.resolve();
    // One mutation at a time over the latest stored state, whichever window asked.
    const serialize = (job) => { const run = tail.then(job, job); tail = run.catch(() => {}); return run; };

    const readState = async () => canonicalState((await area.get(STORE_KEY))[STORE_KEY]);
    // Atomic: removing and adding our one id in a single call; every other dynamic rule is left alone.
    async function applyRule(state) {
      const rule = buildRule(state);
      await dnr.updateDynamicRules({ removeRuleIds: [RULE_ID], addRules: rule ? [rule] : [] });
    }
    const limits = { domains: MAX_DOMAINS, exceptions: MAX_EXCEPTIONS, importBytes: MAX_IMPORT_BYTES, subscriptionBytes: MAX_IMPORT_BYTES };
    const view = (state, extra) => ({ ok: true, state, limits, ...extra });
    const failure = (error, extra) => ({ ok: false, error, ...extra });

    // Startup / read: the stored state is the truth; make the rule match it.
    const repair = () => serialize(async () => {
      const state = await readState();
      const expected = buildRule(state);
      const [current] = await dnr.getDynamicRules({ ruleIds: [RULE_ID] });
      const sameList = (actual, wanted) => Array.isArray(actual) && actual.length === wanted.length && wanted.every(value => actual.includes(value));
      // Chrome persists dynamic rules. Ordinary worker wake-ups should only read them.
      const matches = expected && current?.action?.type === "block" && current.priority === expected.priority &&
        current.condition?.domainType === "thirdParty" && sameList(current.condition.requestDomains, expected.condition.requestDomains) &&
        sameList(current.condition.excludedResourceTypes, ["main_frame"]) &&
        sameList(current.condition.excludedInitiatorDomains || [], expected.condition.excludedInitiatorDomains || []);
      if (expected ? !matches : Boolean(current)) await applyRule(state);
      return state;
    });

    // SHA-256 (hex) of the domains an import would add, in order, joined with newlines. Scoped to this import review only.
    async function importDigest(names) {
      const bytes = new TextEncoder().encode(names.join("\n"));
      const hash = new Uint8Array(await globalThis.crypto.subtle.digest("SHA-256", bytes));
      return Array.from(hash, (b) => b.toString(16).padStart(2, "0")).join("");
    }

    function mutate(change) {
      return serialize(async () => {
        const prev = await readState();
        const next = await change(JSON.parse(JSON.stringify(prev)));
        if (next.error) return failure(next.error, next.stale ? { stale: true } : undefined);
        if (next.unchanged) return view(prev, { message: next.unchanged });
        try { await applyRule(next.state); } catch {
          return failure("차단 규칙을 적용하지 못했습니다. 이전 설정이 그대로 유지됩니다.");
        }
        try { await area.set({ [STORE_KEY]: next.state }); } catch {
          try { await applyRule(prev); } catch {
            return failure("설정을 저장하거나 이전 규칙을 복원하지 못했습니다. 설정을 다시 열어 적용 상태를 확인하세요.");
          }
          return failure("설정을 저장하지 못해 이전 규칙으로 돌아갔습니다.");
        }
        return view(next.state, { message: next.message });
      });
    }

    const lists = new Map([["domain", "domains"], ["exception", "exceptions"]]);
    async function handle(message) {
      const op = message && message.op;
      if (op === "get") {
        try { return view(await repair()); } catch {
          return failure("차단 규칙을 확인하지 못했습니다.");
        }
      }
      if (op === "add") {
        const field = lists.get(message.kind);
        if (!field) return failure("알 수 없는 요청입니다.");
        const r = normalizeHost(message.value);
        if (r.error || !r.host) return failure(r.error || "올바른 도메인이 아닙니다.");
        return mutate((state) => {
          if (state[field].includes(r.host)) return { unchanged: `${r.host}은(는) 이미 목록에 있습니다.` };
          // A manual name that the subscription already blocks adds nothing to the effective list.
          const union = field === "domains" ? effectiveDomains(state) : state[field];
          const grows = !(field === "domains" && union.includes(r.host));
          if (grows && union.length >= (field === "domains" ? MAX_DOMAINS : MAX_EXCEPTIONS)) {
            return { error: `최대 ${field === "domains" ? MAX_DOMAINS : MAX_EXCEPTIONS}개까지 추가할 수 있습니다.` };
          }
          if (field === "domains" && grows && listBytes(union) + r.host.length + 1 > MAX_LIST_BYTES) {
            return { error: "목록의 전체 크기가 한도에 도달해 더 추가할 수 없습니다." };
          }
          state[field].push(r.host);
          return { state, message: `${r.host}을(를) 추가했습니다.` };
        });
      }
      if (op === "remove") {
        const field = lists.get(message.kind);
        if (!field || typeof message.value !== "string") return failure("알 수 없는 요청입니다.");
        return mutate((state) => {
          if (!state[field].includes(message.value)) return { unchanged: "이미 목록에 없습니다." };
          state[field] = state[field].filter((h) => h !== message.value);
          const kept = field === "domains" && state.subscription && state.subscription.domains.includes(message.value);
          return { state, message: `${message.value}을(를) 삭제했습니다.${kept ? " 구독 목록에도 있어 계속 차단됩니다." : ""}` };
        });
      }
      if (op === "subscription-url") {
        const u = normalizeSubscriptionUrl(message.url);
        return u.error ? failure(u.error) : { ok: true, url: u.url };
      }
      if (op === "subscription-preview") {
        const u = normalizeSubscriptionUrl(message.url);
        if (u.error) return failure(u.error);
        try {
          return await serialize(async () => {
            const plan = planSubscription(message.text, u.url, await readState());
            return plan.error ? failure(plan.error) : { ok: true, limits, preview: plan.preview };
          });
        } catch { return failure("받은 목록을 확인하지 못했습니다."); }
      }
      if (op === "subscription-commit") {
        const u = normalizeSubscriptionUrl(message.url);
        if (u.error) return failure(u.error);
        if (!Number.isSafeInteger(message.baseRevision) || message.baseRevision < 0) return failure("알 수 없는 요청입니다.");
        const staleMessage = "그 사이 구독 상태가 바뀌었습니다. 목록을 다시 확인한 뒤 적용하세요. 아무것도 바꾸지 않았습니다.";
        return mutate((state) => {
          const revision = state.subRevision || 0;
          const plan = planSubscription(message.text, u.url, state);
          if (plan.error) return { error: plan.error };
          const current = state.subscription;
          const same = Boolean(current) && current.url === u.url && sameOrdered(current.domains, plan.accepted);
          // An exact retry of a change that has already been saved (reply lost, double click, another tab) is not an error.
          if (same && revision !== message.baseRevision) return { unchanged: "이미 같은 내용으로 구독 중입니다. 아무것도 바꾸지 않았습니다." };
          if (revision !== message.baseRevision) return { error: staleMessage, stale: true };
          if (plan.problem) return { error: plan.problem, stale: true };
          state.subscription = { url: u.url, domains: plan.accepted, updatedAt: Date.now() };
          state.subRevision = revision + 1;
          const p = /** @type {any} */ (plan.preview || {});
          return { state, message: current
            ? `구독 목록을 갱신했습니다. 추가 ${p.added}개, 제거 ${p.removed}개, 지금 모두 ${p.effectiveAfter}개를 차단합니다.`
            : `구독을 시작했습니다. 도메인 ${p.remoteCount}개가 추가되어 모두 ${p.effectiveAfter}개를 차단합니다.` };
        });
      }
      if (op === "subscription-disconnect") {
        if (!Number.isSafeInteger(message.baseRevision) || message.baseRevision < 0) return failure("알 수 없는 요청입니다.");
        return mutate((state) => {
          const revision = state.subRevision || 0;
          if (!state.subscription) {
            // Already disconnected: by this very request (retry) or because there was nothing to disconnect.
            if (revision === message.baseRevision + 1 || revision === message.baseRevision) return { unchanged: "이미 구독이 해제되어 있습니다." };
            return { error: "그 사이 구독 상태가 바뀌었습니다. 아무것도 바꾸지 않았습니다.", stale: true };
          }
          if (revision !== message.baseRevision) {
            return { error: "그 사이 구독 목록이 갱신되었습니다. 현재 상태를 확인한 뒤 다시 해제하세요. 아무것도 바꾸지 않았습니다.", stale: true };
          }
          delete state.subscription;
          state.subRevision = revision + 1;
          return { state, message: "구독을 해제했습니다. 직접 저장한 도메인, 예외 사이트, 일시 중지 설정은 그대로입니다." };
        });
      }
      if (op === "import-preview") {
        try {
          return await serialize(async () => {
            const plan = planImport(message.text, await readState());
            if (plan.error) return failure(plan.error);
            const { fresh, ...preview } = plan;
            return { ok: true, limits, preview: { ...preview, canImport: !plan.problem, reviewDigest: await importDigest(fresh) } };
          });
        } catch { return failure("가져올 내용을 확인하지 못했습니다."); }
      }
      if (op === "import-commit") {
        return mutate(async (state) => {
          const plan = planImport(message.text, state);
          if (plan.error || !plan.counts || !plan.fresh) return { error: plan.error || "가져오기 정보를 읽을 수 없습니다." };
          if (plan.problem) return { error: plan.problem, stale: true };
          const staleMessage = "그 사이 차단 목록이 바뀌었거나 확인 정보가 없습니다. 파일을 다시 확인한 뒤 가져오세요. 아무것도 바꾸지 않았습니다.";
          if (plan.counts.newCount !== message.expectNew) return { error: staleMessage, stale: true };
          if (typeof message.reviewDigest !== "string" || message.reviewDigest !== await importDigest(plan.fresh)) {
            return { error: staleMessage, stale: true };
          }
          state.domains = state.domains.concat(plan.fresh);
          return { state, message: `새 도메인 ${plan.fresh.length}개를 가져왔습니다. 모두 ${state.domains.length}개입니다.` };
        });
      }
      if (op === "export") {
        try {
          return await serialize(async () => {
            const state = await readState();
            const count = effectiveDomains(state).length;
            if (!count) return failure("내보낼 차단 도메인이 없습니다.");
            const text = exportText(state);
            if (utf8Length(text) > MAX_IMPORT_BYTES) return failure("목록이 너무 커서 내보낼 수 없습니다.");
            return { ok: true, text, filename: EXPORT_FILENAME, count };
          });
        } catch { return failure("차단 목록을 읽지 못했습니다."); }
      }
      if (op === "set-paused") {
        if (typeof message.paused !== "boolean") return failure("알 수 없는 요청입니다.");
        return mutate((state) => {
          state.paused = message.paused;
          return { state, message: message.paused ? "차단을 일시 중지했습니다." : "차단을 다시 켰습니다." };
        });
      }
      return failure("알 수 없는 요청입니다.");
    }

    // Only the extension's own settings page, exactly, may configure the filter.
    function senderAllowed(sender) {
      try {
        return !!sender && sender.id === chromeApi.runtime.id && sender.url === chromeApi.runtime.getURL(PAGE)
          && (sender.frameId === undefined || sender.frameId === 0);
      } catch { return false; }
    }

    function onMessage(message, sender, sendResponse) {
      if (!message || message.type !== MESSAGE_TYPE) return false;
      if (!senderAllowed(sender)) { sendResponse({ ok: false, error: "허용되지 않은 요청입니다." }); return false; }
      handle(message).then(sendResponse, () => sendResponse({ ok: false, error: "요청을 처리하지 못했습니다." }));
      return true;
    }

    // Registered synchronously at worker start; the repair runs after it.
    function install() {
      chromeApi.runtime.onMessage.addListener(onMessage);
      repair().catch((error) => console.warn("naru privacy filter repair failed", error));
    }

    return { handle, repair, onMessage, install, senderAllowed };
  }

  const api = { create, normalizeHost, normalizeSubscriptionUrl, effectiveDomains, canonicalState, buildRule, parseFilterList, planImport, planSubscription, exportText, STORE_KEY, RULE_ID,
    MESSAGE_TYPE, PAGE, MAX_DOMAINS, MAX_EXCEPTIONS, MAX_IMPORT_BYTES, MAX_LIST_BYTES, EXPORT_FILENAME };
  if (typeof module === "object" && module.exports) module.exports = api;
  else (/** @type {any} */ (root)).NaruPrivacyFilter = api;
})(typeof globalThis !== "undefined" ? globalThis : this);
