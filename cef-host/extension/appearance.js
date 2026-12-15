// The same extension origin serves the new tab, settings and the side panel.
(() => {
  "use strict";
  const key = "naru.appearance.theme";
  const media = { system: "(prefers-color-scheme: dark)", light: "not all", dark: "all" };
  const palettes = document.querySelectorAll("link[data-dark-palette]");
  const listeners = new Set();
  let applied;
  function read() {
    try {
      const stored = localStorage.getItem(key);
      return stored && Object.hasOwn(media, stored) ? stored : "system";
    } catch { return "system"; }
  }
  function apply() {
    const value = read();
    const query = media[value];
    for (const link of /** @type {NodeListOf<HTMLLinkElement>} */ (palettes)) link.media = query;
    if (applied === value) return;
    applied = value;
    for (const listener of listeners) listener(value);
  }
  function set(value) {
    if (!Object.hasOwn(media, value)) return false;
    try {
      if (value === "system") localStorage.removeItem(key);
      else localStorage.setItem(key, value);
    } catch { return false; }
    apply();
    return true;
  }
  function subscribe(listener) {
    listeners.add(listener);
    return () => listeners.delete(listener);
  }
  window.NaruAppearance = { read, set, subscribe };
  window.addEventListener("storage", event => {
    if (event.key === key || event.key === null) apply();
  });
  window.addEventListener("pageshow", apply);
  apply();
})();
