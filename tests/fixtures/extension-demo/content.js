"use strict";
(() => {
  if (document.getElementById("naru-extension-demo-marker")) return;
  document.documentElement.dataset.naruExtensionDemo = chrome.runtime.getManifest().version;
  document.body.style.backgroundColor = "rgb(237, 249, 237)";
  const marker = document.createElement("div");
  marker.id = "naru-extension-demo-marker";
  marker.textContent = "Naru Extension Demo 1.0.0 · content script active";
  Object.assign(marker.style, { position: "fixed", bottom: "12px", right: "12px", padding: "12px",
    background: "#14532d", color: "white", font: "14px sans-serif", zIndex: "2147483647" });
  document.body.appendChild(marker);
  chrome.runtime.sendMessage({ type: "naru_demo_status" }, (reply) => {
    if (chrome.runtime.lastError) { marker.dataset.storageReady = "false"; return; }
    marker.dataset.storageReady = String(reply && reply.storage_ready === true);
    marker.textContent += reply && reply.storage_ready ? " · background storage ready" : " · storage not ready";
  });
})();
