"use strict";
document.getElementById("version").textContent = "Manifest version: " + chrome.runtime.getManifest().version;
chrome.runtime.sendMessage({ type: "naru_demo_status" }, (reply) => {
  const output = document.getElementById("storage");
  if (chrome.runtime.lastError) { output.textContent = "Background error: " + chrome.runtime.lastError.message; return; }
  output.textContent = reply && reply.storage_ready
    ? "Background storage ready · stored version " + reply.version
    : "Background storage is not initialized.";
  output.dataset.ready = String(Boolean(reply && reply.storage_ready));
});
