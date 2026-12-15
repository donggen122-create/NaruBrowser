const SUBSCRIPTION_PROVIDERS = ["openai-codex", "claude-code"];
const BYOK_PROVIDERS = ["openai-api", "anthropic-api", "gemini-api"];
const LOCAL_PROVIDERS = ["local-openai"];
const PROVIDERS = [...SUBSCRIPTION_PROVIDERS, ...BYOK_PROVIDERS, ...LOCAL_PROVIDERS];
const PROVIDER_NAMES = {
  "openai-codex": "ChatGPT",
  "claude-code": "Claude",
  "openai-api": "OpenAI API",
  "anthropic-api": "Anthropic API",
  "gemini-api": "Gemini API",
  "local-openai": "로컬 모델 (Ollama · LM Studio)",
};
const LIMITS = { prompt: 8000, promptV1: 256000, title: 120, project: 80, instructions: 8000, search: 200 };
const MENU_SEARCH_FROM = 8; // a model or project menu of the composer gets a search field above this many entries (the list then scrolls)
const SEARCH_DELAY_MS = 250;

/** @param {unknown} value @param {string} [fallback] */
const str = (value, fallback = "") => (typeof value === "string" ? value : fallback);
const arr = (value) => (Array.isArray(value) ? value : []);
/** @param {unknown} value */
const chars = (value) => Array.from(String(value)).length;
const providerName = (provider) => PROVIDER_NAMES[provider] || str(provider, "AI");

/** @param {unknown} value @returns {value is number} */
const nonNegInt = (value) => typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
/** @param {unknown} value */
const formatCount = (value) => Number(value).toLocaleString("en-US");

export {
  BYOK_PROVIDERS,
  LIMITS,
  LOCAL_PROVIDERS,
  MENU_SEARCH_FROM,
  PROVIDERS,
  SEARCH_DELAY_MS,
  SUBSCRIPTION_PROVIDERS,
  arr,
  chars,
  formatCount,
  nonNegInt,
  providerName,
  str,
};
