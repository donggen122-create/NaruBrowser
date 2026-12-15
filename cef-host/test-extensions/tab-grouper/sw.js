async function bump(key) {
  const stored = await chrome.storage.local.get(key);
  await chrome.storage.local.set({ [key]: (stored[key] ?? 0) + 1 });
}

chrome.runtime.onInstalled.addListener(() => bump("sw:installed"));
chrome.runtime.onStartup.addListener(() => bump("sw:startup"));
chrome.tabGroups.onCreated.addListener(() => bump("sw:groupCreated"));
