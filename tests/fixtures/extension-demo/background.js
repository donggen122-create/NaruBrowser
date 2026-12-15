"use strict";
chrome.runtime.onInstalled.addListener(() => {
  chrome.storage.local.set({ naruDemoVersion: "1.0.0", naruDemoReady: true });
});
chrome.runtime.onMessage.addListener((request, sender, reply) => {
  if (!request || request.type !== "naru_demo_status") return false;
  chrome.storage.local.get(["naruDemoVersion", "naruDemoReady"], (stored) => {
    reply({ version: stored.naruDemoVersion || null, storage_ready: stored.naruDemoReady === true });
  });
  return true;
});
