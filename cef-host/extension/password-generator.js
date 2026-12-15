// Local personal password generator ("비밀번호 생성기"). It makes one random password on an explicit "생성" and shows it
// masked in this page only. The result is never stored, sent, logged or read back: no storage, no network, no account,
// page, clipboard-read or existing-password access, and no new permission. The only output besides the screen is an
// explicit "복사" through the clipboard the page already has. Randomness comes from Web Crypto getRandomValues only;
// without it the page fails closed and makes nothing.
/** @param {any} root */
(function (root) {
  "use strict";

  const r = /** @type {any} */ (root);

  const DEFAULT_LENGTH = 20;
  const MIN_LENGTH = 12;
  const MAX_LENGTH = 128;
  const MAX_ATTEMPTS = 200;       // whole candidates drawn before giving up (acceptance is high; this only bounds work)
  const MAX_DRAWS = 64;           // random words drawn for one index before giving up (each draw is rejected < 50%)
  const UPPER = "ABCDEFGHIJKLMNOPQRSTUVWXYZ";
  const LOWER = "abcdefghijklmnopqrstuvwxyz";
  const DIGITS = "0123456789";
  const SYMBOLS = "!@#$%^&*()-_=+[]{};:,.?/";
  const AMBIGUOUS = "Il1O0o";     // visually confusable characters, removed on request
  const CLASSES = [["upper", UPPER], ["lower", LOWER], ["digits", DIGITS], ["symbols", SYMBOLS]];

  const TEXT = {
    unavailable: "이 환경에서는 안전한 난수를 사용할 수 없어 비밀번호를 만들지 않았습니다.",
    failed: "비밀번호를 만들지 못했습니다. 다시 시도해 주세요.",
    classes: "문자 종류를 하나 이상 선택하세요.",
    length: `길이는 ${MIN_LENGTH}에서 ${MAX_LENGTH} 사이의 정수로 입력하세요.`,
  };

  // Uniform integer in [0, n) from one 32-bit word per draw; words in the uneven tail are rejected, so no value is favoured.
  function randomBelow(n, cryptoObj) {
    if (!Number.isInteger(n) || n < 1 || n > 0x100000000) throw new Error("range");
    const limit = Math.floor(0x100000000 / n) * n;
    const word = new Uint32Array(1);
    for (let i = 0; i < MAX_DRAWS; i += 1) {
      cryptoObj.getRandomValues(word);
      if (word[0] < limit) return word[0] % n;
    }
    throw new Error("draws");
  }

  // The character classes (each with the ambiguous characters removed on request) for the chosen options.
  function pools(opts) {
    const drop = opts.noAmbiguous ? AMBIGUOUS : "";
    return CLASSES.filter(([name]) => opts[name]).map(([, chars]) => Array.from(chars).filter((c) => !drop.includes(c)));
  }

  // opts: { length, upper, lower, digits, symbols, noAmbiguous } -> { ok: true, value } | { ok: false, code, error }.
  // A whole candidate is drawn uniformly from the union alphabet and kept only if every chosen class appears in it, so the
  // result is uniform among all strings of that length that contain every chosen class. The error never holds the password.
  function generate(opts, cryptoObj) {
    const fail = (code) => ({ ok: false, code, error: TEXT[code] });
    const o = opts || {};
    const length = o.length;
    if (!Number.isInteger(length) || length < MIN_LENGTH || length > MAX_LENGTH) return fail("length");
    const groups = pools(o);
    if (!groups.length) return fail("classes");
    if (!cryptoObj || typeof cryptoObj.getRandomValues !== "function") return fail("unavailable");
    const alphabet = groups.flat();
    const sets = groups.map((g) => new Set(g));
    try {
      for (let attempt = 0; attempt < MAX_ATTEMPTS; attempt += 1) {
        const chars = [];
        for (let i = 0; i < length; i += 1) chars.push(alphabet[randomBelow(alphabet.length, cryptoObj)]);
        if (sets.every((set) => chars.some((c) => set.has(c)))) return { ok: true, value: chars.join("") };
      }
    } catch { return fail("failed"); }
    return fail("failed");
  }

  // Strict whole-number reading of the length field; anything else is NaN.
  function parseLength(text) {
    const s = String(text === undefined || text === null ? "" : text).trim();
    return /^\d{1,4}$/.test(s) ? Number(s) : NaN;
  }

  function mount(env) {
    const { doc, win } = env;
    const el = (name) => doc.getElementById(`pg-${name}`);
    const length = el("length"), result = el("result"), reveal = el("reveal"), copy = el("copy"), clearBtn = el("clear"),
      generateBtn = el("generate"), status = el("status");
    if (!length || !result || !generateBtn) return;
    const boxes = { upper: el("upper"), lower: el("lower"), digits: el("digits"), symbols: el("symbols") };
    const ambiguous = el("ambiguous");
    // Looked up when used, so a missing Web Crypto or clipboard is noticed then and the page fails closed.
    const cryptoOf = () => (env.crypto !== undefined ? env.crypto : (win && win.crypto) || null);
    const clipboardOf = () => (env.clipboard !== undefined ? env.clipboard : (win && win.navigator && win.navigator.clipboard) || null);

    let current = "";
    let shown = false;
    if (!length.value) length.value = String(DEFAULT_LENGTH);

    function say(message, isError) {
      status.textContent = message;
      if (isError) { status.setAttribute("data-error", ""); status.setAttribute("role", "alert"); } else {
        status.removeAttribute("data-error");
        status.setAttribute("role", "status");
      }
    }
    function paint() {
      const has = current !== "";
      result.value = current;
      result.setAttribute("type", has && shown ? "text" : "password");
      reveal.textContent = shown ? "숨기기" : "보기";
      reveal.setAttribute("aria-pressed", shown ? "true" : "false");
      reveal.disabled = !has;
      copy.disabled = !has;
      clearBtn.disabled = !has;
    }
    function wipe() { current = ""; shown = false; paint(); }

    function onGenerate() {
      wipe();
      const o = { length: parseLength(length.value), noAmbiguous: !!(ambiguous && ambiguous.checked) };
      for (const name of Object.keys(boxes)) o[name] = !!(boxes[name] && boxes[name].checked);
      const made = generate(o, cryptoOf());
      if (!made.ok) { say(made.error, true); return; }
      current = made.value;
      paint();
      say("새 비밀번호를 만들었습니다. 이 페이지에서만 보이며 저장하거나 보내지 않습니다. 가려진 상태이니 필요하면 \"보기\"를 누르세요.");
    }
    function onReveal() {
      if (!current) return;
      shown = !shown;
      paint();
      say(shown ? "비밀번호를 화면에 표시했습니다." : "비밀번호를 가렸습니다.");
    }
    async function onCopy() {
      if (!current) return;
      const clip = clipboardOf();
      if (!clip || typeof clip.writeText !== "function") { say("이 환경에서는 복사할 수 없습니다. \"보기\"로 확인한 뒤 직접 입력하세요.", true); return; }
      const copied = current;
      try {
        await clip.writeText(copied);
        if (current === copied) say("클립보드에 복사했습니다.");
      } catch { if (current === copied) say("복사하지 못했습니다. 다시 시도해 주세요.", true); }
    }
    function onClear() { wipe(); say("결과를 지웠습니다."); }
    // A changed setting would leave a result that no longer matches the choices: drop it.
    function onSetting() {
      if (current === "") return;
      wipe();
      say("설정이 바뀌어 결과를 지웠습니다. 다시 만들려면 \"생성\"을 누르세요.");
    }

    generateBtn.addEventListener("click", onGenerate);
    reveal.addEventListener("click", onReveal);
    copy.addEventListener("click", onCopy);
    clearBtn.addEventListener("click", onClear);
    for (const node of [length, ambiguous, ...Object.values(boxes)]) {
      if (!node) continue;
      node.addEventListener("input", onSetting);
      node.addEventListener("change", onSetting);
    }
    if (win && typeof win.addEventListener === "function") win.addEventListener("pagehide", () => { wipe(); say(""); });
    paint();
  }

  const api = { generate, randomBelow, pools, parseLength, mount, limits: { DEFAULT_LENGTH, MIN_LENGTH, MAX_LENGTH, MAX_ATTEMPTS, MAX_DRAWS }, AMBIGUOUS, SYMBOLS, TEXT };
  if (typeof module === "object" && module.exports) module.exports = api;
  else if (r.document) mount({ doc: r.document, win: r });
})(typeof globalThis !== "undefined" ? globalThis : this);
