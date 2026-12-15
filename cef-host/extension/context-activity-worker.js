// The native opt-in controls which exact foreground domains may be observed.
(function (root) {
  "use strict";

  const PATH = "/v1/context-activity-worker";
  const CHANGED = "naru-context-activity-changed";
  const ALARM = "naru-context-activity-reconcile";
  const RECONCILE_MINUTES = 2;
  const HOST_LABEL = /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/;
  const validId = (id) => Number.isInteger(id) && id >= 0;

  function allowedDomain(tab, domains) {
    if (typeof tab.url !== "string") return null;
    let url;
    try { url = new URL(tab.url); } catch { return null; }
    if (url.protocol !== "http:" && url.protocol !== "https:") return null;
    const hostname = url.hostname.toLowerCase().replace(/\.$/, "");
    if (hostname.length > 253 || !hostname.split(".").every((label) => HOST_LABEL.test(label))) return null;
    return domains.has(hostname) ? hostname : null;
  }

  function focusedNormalWindow(win) {
    return validId(win?.id) && win.focused === true && win.type === "normal"
      && win.incognito === false && win.state !== "minimized";
  }

  function install({ chrome, api, ready }) {
    const { windows, tabs, runtime, alarms } = chrome;
    if (chrome.extension?.inIncognitoContext || !windows?.onFocusChanged || !tabs?.onActivated || !alarms?.onAlarm) return;

    let policy = null;
    let policyEpoch = 0;
    let viewEpoch = 0;
    let refreshPending = false;
    let samplePending = false;
    let running = false;
    // Undefined means there has been no focus event yet. Null means Chrome reported no focused window.
    let focusedWindow;

    const request = (body) => api("POST", PATH, body);

    async function readPolicy() {
      try {
        const { json, status } = await request({ op: "policy" });
        if (status !== 200 || json?.ok !== true || typeof json.collecting !== "boolean"
          || typeof json.revision !== "string" || json.revision.length === 0
          || !Array.isArray(json.domains) || json.domains.some((domain) => typeof domain !== "string")) return null;
        return { collecting: json.collecting, revision: json.revision, domains: new Set(json.domains) };
      } catch {
        return null;
      }
    }

    async function reconcileLater(enabledOrUnavailable) {
      try {
        if (enabledOrUnavailable) await alarms.create(ALARM, { delayInMinutes: RECONCILE_MINUTES });
        else await alarms.clear(ALARM);
      } catch {
        // Startup, settings changes and browser events can still trigger work.
      }
    }

    async function foregroundDomain(domains, isCurrent) {
      if (focusedWindow === null) return null;
      try {
        const win = focusedWindow === undefined ? await windows.getLastFocused() : await windows.get(focusedWindow);
        if (!isCurrent() || !focusedNormalWindow(win) || (focusedWindow !== undefined && win.id !== focusedWindow)) return null;
        const active = await tabs.query({ windowId: win.id, active: true });
        if (!isCurrent() || active.length !== 1) return null;
        const [tab] = active;
        if (tab.windowId !== win.id || !validId(tab.id) || tab.active !== true || tab.incognito !== false || tab.discarded) return null;
        // The previously focused window can lose focus while the active tab query is in flight.
        const confirmed = await windows.get(win.id);
        if (!isCurrent() || !focusedNormalWindow(confirmed) || confirmed.id !== win.id) return null;
        return allowedDomain(tab, domains);
      } catch {
        return null;
      }
    }

    async function drain() {
      // A new worker may wake before the host has handled /v1/ready.
      await Promise.resolve(ready).catch(() => {});
      while (refreshPending || samplePending) {
        if (refreshPending) {
          refreshPending = false;
          const epoch = policyEpoch;
          const next = await readPolicy();
          if (epoch !== policyEpoch) continue;
          policy = next;
          samplePending = true;
          await reconcileLater(policy?.collecting !== false);
          if (epoch !== policyEpoch) continue;
        }

        samplePending = false;
        if (!policy?.collecting || !policy.domains.size) continue;
        const currentPolicy = policy;
        const epoch = viewEpoch;
        const isCurrent = () => policy === currentPolicy && viewEpoch === epoch;
        const domain = await foregroundDomain(currentPolicy.domains, isCurrent);
        if (!isCurrent()) continue;
        try {
          const { json, status } = await request({ op: "observe", revision: currentPolicy.revision, domain });
          if (status !== 200 || json?.ok !== true) {
            if (policy === currentPolicy) policy = null;
          }
        } catch {
          if (policy === currentPolicy) policy = null;
        }
      }
    }

    function run() {
      if (running) return;
      running = true;
      drain().finally(() => {
        running = false;
        if (refreshPending || samplePending) run();
      });
    }

    function refresh() {
      // Drop the cached opt-in as soon as the settings page reports a change.
      policy = null;
      policyEpoch += 1;
      refreshPending = true;
      run();
    }

    function viewChanged() {
      if (!policy?.collecting || !policy.domains.size) return;
      viewEpoch += 1;
      samplePending = true;
      run();
    }

    function maybeViewChanged(windowId) {
      if (focusedWindow === undefined || focusedWindow === windowId) viewChanged();
    }

    windows.onFocusChanged.addListener((windowId) => {
      focusedWindow = validId(windowId) ? windowId : null;
      viewChanged();
    });
    windows.onRemoved?.addListener((windowId) => {
      if (focusedWindow === windowId) {
        focusedWindow = null;
        viewChanged();
      } else if (focusedWindow === undefined) {
        viewChanged();
      }
    });
    tabs.onActivated.addListener(() => {
      // Returning from a private window can activate a regular tab before
      // Chrome reports the regular window's focus. Read the current window.
      focusedWindow = undefined;
      viewChanged();
    });
    tabs.onUpdated?.addListener((_tabId, change, tab) => {
      if (tab?.active === true && tab.incognito === false
        && (typeof change.url === "string" || change.status === "complete" || typeof change.discarded === "boolean")) {
        maybeViewChanged(tab.windowId);
      }
    });
    tabs.onRemoved?.addListener((_tabId, info) => maybeViewChanged(info.windowId));
    tabs.onAttached?.addListener((_tabId, info) => maybeViewChanged(info.newWindowId));
    tabs.onDetached?.addListener((_tabId, info) => maybeViewChanged(info.oldWindowId));
    tabs.onReplaced?.addListener(viewChanged);
    runtime.onStartup?.addListener(refresh);
    runtime.onInstalled?.addListener(refresh);
    runtime.onMessage.addListener((message, sender, respond) => {
      if (message?.type !== CHANGED || sender?.id !== runtime.id || sender.frameId !== 0
        || sender.tab?.incognito !== false
        || sender.url?.split(/[?#]/, 1)[0] !== runtime.getURL("context-activity.html")) return;
      refresh();
      respond({ ok: true });
    });
    alarms.onAlarm.addListener((alarm) => {
      if (alarm?.name === ALARM) {
        focusedWindow = undefined;
        refresh();
      }
    });

    refresh();
  }

  const worker = { install };
  if (typeof module === "object" && module.exports) module.exports = worker;
  else root.NaruContextActivity = worker;
})(globalThis);
