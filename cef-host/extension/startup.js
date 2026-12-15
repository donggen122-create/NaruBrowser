// Only the first tab of a normal launch receives a list from the host. Open the
// other pages in this window, then replace this temporary tab with the first page.
(async () => {
  let first;
  try {
    const self = await chrome.tabs.getCurrent();
    if (!self || self.incognito) return;
    const response = await fetch("https://naru-api.localhost/v1/startup-pages", {
      method: "POST", cache: "no-store", credentials: "omit",
    });
    if (!response.ok) return;
    const { pages } = await response.json();
    if (!Array.isArray(pages) || !pages.length) return;
    first = pages[0];
    let index = self.index + 1;
    for (const url of pages.slice(1)) {
      try {
        await chrome.tabs.create({ windowId: self.windowId, index, url, active: false });
        index++;
      } catch {
        // One page may be unavailable in this profile. Continue with the others.
      }
    }
  } finally {
    if (!first) {
      location.replace(chrome.runtime.getURL("newtab.html"));
    } else if (/^(?:https?:|about:blank)/i.test(first)) {
      location.replace(first);
    } else {
      // Browser and file pages use the same tabs API as Naru's settings links.
      const tab = await chrome.tabs.getCurrent();
      if (tab && tab.id != null) await chrome.tabs.update(tab.id, { url: first }).catch(() => location.replace(chrome.runtime.getURL("newtab.html")));
    }
  }
})().catch(() => {});
