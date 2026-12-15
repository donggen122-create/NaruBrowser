// The beta welcome is offered once to a fresh browser profile.
(function (root) {
  "use strict";

  const KEY = "naru.beta-welcome";
  const ACCOUNT_LINK = "settings.html?beta-welcome=1#accounts";

  function readStage(win) {
    try { return win.localStorage.getItem(KEY); } catch { return undefined; }
  }
  function writeStage(win, stage) {
    try { win.localStorage.setItem(KEY, stage); return true; } catch { return false; }
  }

  function connected(snapshot) {
    return snapshot.loaded && snapshot.ai.providers.some((status) => status.available === true && status.connected === true);
  }

  async function freshProfile(api) {
    if (typeof api !== "function") return false;
    try {
      const response = await api("GET", "/v1/ping");
      return response?.status === 200 && response.json?.ok === true && response.json.fresh_profile === true;
    } catch {
      return false;
    }
  }

  function element(doc, tag, text, attributes = {}, children = []) {
    const node = doc.createElement(tag);
    if (text) node.textContent = text;
    for (const [name, value] of Object.entries(attributes)) node.setAttribute(name, value);
    for (const child of children) node.appendChild(child);
    return node;
  }

  function start({ doc, win, api }) {
    const open = element(doc, "a", "모델 계정 연결", {
      class: "ui-button ui-button--solid",
      href: ACCOUNT_LINK,
      "data-role": "beta-welcome-connect",
    });
    const later = element(doc, "button", "나중에", {
      class: "ui-button",
      type: "button",
      "data-role": "beta-welcome-later",
    });
    const title = element(doc, "h2", "나루 베타에 오신 것을 환영합니다", { id: "beta-welcome-title" });
    const intro = element(doc, "p", "웹 검색은 바로 쓸 수 있습니다. AI에게 질문하려면 사용할 모델 계정을 연결하세요.");
    const actions = element(doc, "div", "", { class: "beta-welcome-actions" }, [open, later]);
    const el = element(doc, "section", "", {
      class: "beta-welcome",
      "aria-labelledby": "beta-welcome-title",
      "data-role": "beta-welcome",
    }, [title, intro, actions]);
    el.hidden = true;

    let fresh = false;
    let latest = { loaded: false };
    let ownsOffer = false;
    let pendingClaim = null;

    function canShow() {
      return fresh && latest.loaded && !latest.ai.login_busy &&
        latest.ai.providers.some((status) => status.available === true) &&
        doc.visibilityState !== "hidden";
    }

    function claim() {
      if (!canShow() || connected(latest) || readStage(win) !== null) return;
      if (writeStage(win, "shown")) {
        ownsOffer = true;
        el.hidden = false;
      }
    }

    function refresh() {
      if (!fresh || !latest.loaded) return;
      const stage = readStage(win);
      if (connected(latest)) {
        el.hidden = true;
        if (stage === null || stage === "shown") writeStage(win, "connected");
        return;
      }
      if (ownsOffer) {
        el.hidden = !canShow() || stage !== "shown";
        return;
      }
      if (!canShow() || stage !== null || pendingClaim) return;
      const locks = win.navigator?.locks;
      if (!locks) return claim();
      // Two tabs opened together must not both display the one-time offer.
      pendingClaim = Promise.resolve().then(() => locks.request(KEY, claim)).catch(claim)
        .finally(() => { pendingClaim = null; });
      return pendingClaim;
    }

    open.addEventListener("click", () => {
      writeStage(win, "connecting");
      el.hidden = true;
    });
    later.addEventListener("click", () => {
      writeStage(win, "dismissed");
      el.hidden = true;
      doc.querySelector?.("#start-input")?.focus();
    });
    doc.addEventListener("visibilitychange", refresh);
    win.addEventListener("storage", (event) => { if (event.key === KEY) refresh(); });

    const ready = freshProfile(api).then((value) => {
      fresh = value;
      return refresh();
    });
    return {
      el,
      ready,
      render(snapshot) {
        latest = snapshot;
        return refresh();
      },
    };
  }

  function accounts({ doc, win }) {
    const devices = element(doc, "a", "기기와 도구", { href: "#devices" });
    const note = element(doc, "p", "이곳에서는 AI 답변에 사용할 모델 계정을 연결합니다. 북마크 동기화와 원격 작업에 쓰는 나루 서버 계정은 ", {
      class: "beta-account-note",
      "data-role": "beta-account-note",
    }, [devices, doc.createTextNode("에서 설정합니다.")]);
    const status = element(doc, "p", "", { role: "status", "data-role": "beta-account-status" });
    const chat = element(doc, "a", "대화 화면 열기", {
      class: "ui-button ui-button--solid",
      href: "conversation.html",
      "data-role": "beta-account-chat",
    });
    const flow = element(doc, "div", "", { class: "beta-welcome beta-account-flow", "data-role": "beta-account-flow" }, [status, chat]);
    const el = element(doc, "div", "", { class: "beta-account-guide" }, [note, flow]);
    flow.hidden = true;
    chat.hidden = true;

    return {
      el,
      render(snapshot) {
        const stage = readStage(win);
        const fromWelcome = new URLSearchParams(win.location.search || "").get("beta-welcome") === "1";
        flow.hidden = !fromWelcome || (stage !== "connecting" && stage !== "connected");
        if (flow.hidden) return;
        const ready = connected(snapshot) && !snapshot.ai.login_busy;
        chat.hidden = !ready;
        if (ready && stage === "connecting") writeStage(win, "connected");
        const text = ready ? "모델 계정이 연결되었습니다. 대화 화면에서 연결한 서비스를 선택해 질문할 수 있습니다."
          : !snapshot.loaded ? "모델 계정 상태를 확인하는 중입니다."
            : snapshot.ai.login_busy ? "로그인 화면에서 인증을 마치면 여기에서 연결 상태를 확인할 수 있습니다."
              : "아래에서 사용할 서비스의 연결 버튼을 눌러 인증을 시작하세요.";
        if (status.textContent !== text) status.textContent = text;
      },
    };
  }

  const api = { start, accounts, KEY };
  (/** @type {any} */ (root)).NaruBetaWelcome = api;
  if (typeof module === "object" && module.exports) module.exports = api;
})(typeof globalThis !== "undefined" ? globalThis : this);
