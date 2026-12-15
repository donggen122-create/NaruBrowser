const out = document.getElementById("out");

async function report(label, work) {
  let record;
  try {
    record = { label, ok: true, value: await work(), at: Date.now() };
  } catch (error) {
    record = { label, ok: false, error: error.message, at: Date.now() };
  }
  out.textContent = JSON.stringify(record, null, 2);
  out.dataset.done = label;
  await chrome.storage.local.set({ [`last:${label}`]: record });
  return record;
}

async function activeTab() {
  const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
  return tab;
}

document.getElementById("group").addEventListener("click", () => report("group", async () => {
  const tab = await activeTab();
  const groupId = await chrome.tabs.group({ tabIds: [tab.id] });
  const group = await chrome.tabGroups.update(groupId, { title: "PoC", color: "blue" });
  return { tabId: tab.id, groupId, title: group.title, color: group.color };
}));

// activeTab: the popup click grants temporary access to the current page.
document.getElementById("title").addEventListener("click", () => report("title", async () => {
  const tab = await activeTab();
  const [injected] = await chrome.scripting.executeScript({
    target: { tabId: tab.id },
    func: () => ({ title: document.title, href: location.href }),
  });
  return injected.result;
}));

chrome.storage.local.get(null).then((all) => {
  out.textContent = JSON.stringify({ stored: Object.keys(all) }, null, 2);
});
