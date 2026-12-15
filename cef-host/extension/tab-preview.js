// "탭 미리보기": the user presses the button, Chromium's own share picker opens, and the chosen web tab is shown
// in a muted read-only <video>. The stream goes nowhere else: no capture, recording, upload or host command.
// Never started without a click; every track is stopped on any way out. "다른 탭 선택" reopens the same native
// picker (again only on a click); the shown preview stays until the new tab is playing, then it is swapped.
(function (root) {
  "use strict";
  const r = /** @type {any} */ (root);

  const V = r.NaruAiView || (typeof require === "function" ? require("./ai-view.js") : null);
  const { h } = V;

  // Asked of the native picker. Whether the picker lists regular or private windows is the browser's decision.
  const CONSTRAINTS = {
    video: { displaySurface: "browser" },
    audio: false,
    monitorTypeSurfaces: "exclude",
    selfBrowserSurface: "exclude",
    surfaceSwitching: "exclude",
    preferCurrentTab: false,
  };
  const SAVE_LABEL = "현재 화면 PNG로 저장";
  const SAVE_FILENAME = "naru-tab-screenshot.png";
  const PIP_LABEL = "작은 창으로 보기";
  const IDLE_NOTE = "공유 선택창에서 고른 탭을 이 패널에서 실시간으로 봅니다.";

  function create(doc, opts = {}) {
    const media = opts.mediaDevices
      || (typeof navigator !== "undefined" ? navigator.mediaDevices : null)
      || doc.defaultView?.navigator?.mediaDevices;
    if (typeof media?.getDisplayMedia !== "function") return null;
    const view = opts.window || doc.defaultView || null;

    const title = h(doc, "h3", { cls: "ui-section-title", text: "탭 미리보기", attrs: { id: "shell-preview-title" } });
    const button = h(doc, "button", { cls: "ui-button ui-button--sm ui-button--outline", text: "탭 선택해서 미리보기", attrs: { type: "button", "data-role": "tab-preview-toggle" } });
    const switchButton = h(doc, "button", { cls: "ui-button ui-button--sm ui-button--outline", text: "다른 탭 선택", attrs: { type: "button", "data-role": "tab-preview-switch" } });
    switchButton.hidden = true;
    const saveButton = h(doc, "button", { cls: "ui-button ui-button--sm ui-button--outline", text: SAVE_LABEL, attrs: { type: "button", "data-role": "tab-preview-save" } });
    saveButton.hidden = true;
    const pipButton = h(doc, "button", { cls: "ui-button ui-button--sm ui-button--outline", text: PIP_LABEL, attrs: { type: "button", "aria-pressed": "false", "data-role": "tab-preview-pip" } });
    pipButton.hidden = true;
    const status = h(doc, "p", { cls: "shell-list-status", text: IDLE_NOTE, attrs: { "data-role": "tab-preview-status", role: "status" } });
    const frame = h(doc, "div", { cls: "shell-preview-frame", attrs: { "data-role": "tab-preview-frame" } });
    frame.hidden = true;
    const el = h(doc, "section", { cls: "shell-preview", attrs: { "data-role": "tab-preview", "aria-labelledby": "shell-preview-title" } }, [title, button, switchButton, saveButton, pipButton, status, frame]);

    let listening = false;
    let state = "idle"; // idle | starting | active
    let picking = false; // a native picker request (first or switch) is pending or being prepared
    let token = 0;
    let live = null; // { stream, video, ended } currently shown
    let candidate = null; // second selection being prepared while `live` is still shown
    let saving = null; // The currently shown entry whose frame is being encoded.

    const say = (text) => { if (status.textContent !== text) status.textContent = text; };
    function paintButton() {
      const text = state === "active" ? "미리보기 끝내기" : state === "starting" ? "선택창에서 탭을 고르는 중…" : "탭 선택해서 미리보기";
      if (button.textContent !== text) button.textContent = text;
      button.disabled = !listening || state === "starting";
      button.setAttribute("aria-pressed", String(state === "active"));
      switchButton.hidden = state !== "active";
      switchButton.disabled = !listening || picking;
      saveButton.hidden = state !== "active" || !live;
      saveButton.disabled = !listening || !!saving;
      paintPip();
    }

    // Floating window state is read from the browser (document.pictureInPictureElement), never kept as a copy.
    function isPip(entry) { return !!entry?.video && doc.pictureInPictureElement === entry.video; }
    function pipSupported(video) {
      return typeof video?.requestPictureInPicture === "function" && typeof doc.exitPictureInPicture === "function"
        && doc.pictureInPictureEnabled !== false && !video.disablePictureInPicture;
    }
    function paintPip() {
      const entry = live;
      pipButton.hidden = state !== "active" || !entry;
      const supported = !!entry && pipSupported(entry.video);
      const text = entry?.pipBusy === "enter" ? "작은 창 여는 중…" : entry?.pipBusy === "leave" ? "작은 창 닫는 중…" : !supported ? "작은 창 사용 불가" : PIP_LABEL;
      if (pipButton.textContent !== text) pipButton.textContent = text;
      pipButton.disabled = !listening || !!entry?.pipBusy || !supported;
      pipButton.setAttribute("aria-pressed", String(isPip(entry)));
    }
    // Exits the floating window only when it shows this very video; an unrelated or newer one is left alone.
    function closePipOf(video) {
      if (!video || doc.pictureInPictureElement !== video) return;
      try { Promise.resolve(doc.exitPictureInPicture()).catch(() => {}); } catch { /* already closed */ }
    }

    function stopTracks(incoming) {
      for (const track of incoming.getTracks()) { try { track.stop(); } catch { /* already stopped */ } }
    }

    // Drops listeners, the video and every track of one entry; safe to repeat.
    function dispose(entry) {
      if (!entry) return;
      for (const [track, fn] of entry.ended) track.removeEventListener?.("ended", fn);
      entry.ended = [];
      const video = entry.video;
      if (video) {
        closePipOf(video);
        for (const [name, fn] of entry.pipEvents || []) video.removeEventListener?.(name, fn);
        entry.pipEvents = [];
        entry.pipBusy = null;
        video.srcObject = null;
        try { video.pause?.(); } catch { /* nothing to pause */ }
        if (video.parentNode) video.parentNode.removeChild(video);
        else if (video.parent) video.parent.removeChild(video);
        entry.video = null;
      }
      stopTracks(entry.stream);
    }

    // Stops everything (shown and being prepared) and invalidates any open picker; safe at any time.
    function release(note) {
      token += 1;
      saving = null;
      const shown = live;
      const preparing = candidate;
      live = null;
      candidate = null;
      picking = false;
      state = "idle";
      dispose(shown);
      dispose(preparing);
      frame.hidden = true;
      view?.removeEventListener?.("pagehide", onPageHide);
      paintButton();
      if (note !== undefined) say(note);
    }
    function onPageHide() { release(IDLE_NOTE); }

    function entryOf(incoming) {
      /** @type {{ stream: any, video: any, ended: any[], pipEvents?: any[] }} */
      const entry = { stream: incoming, video: null, ended: [] };
      for (const track of incoming.getTracks()) {
        const fn = () => onEnded(entry);
        track.addEventListener?.("ended", fn);
        entry.ended.push([track, fn]);
      }
      entry.video = h(doc, "video", {
        cls: "shell-preview-video",
        attrs: { muted: "", autoplay: "", playsinline: "", "aria-label": "선택한 탭의 실시간 미리보기(읽기 전용)" },
        props: { muted: true, autoplay: true, playsInline: true, controls: false },
      });
      entry.video.srcObject = incoming;
      // Native enter/leave (including the user closing the floating window) only repaint the shown entry.
      const video = entry.video;
      entry.pipEvents = [["enterpictureinpicture", "작은 창으로 보는 중입니다."], ["leavepictureinpicture", "작은 창을 닫았습니다. 미리보기는 계속 보여 줍니다."]].map(([name, note]) => {
        const fn = () => { if (entry !== live || entry.video !== video) return; paintButton(); say(note); };
        video.addEventListener?.(name, fn);
        return [name, fn];
      });
      return entry;
    }

    function onEnded(entry) {
      if (entry === candidate) {
        candidate = null;
        dispose(entry);
        failPick("새로 고른 탭의 공유가 끝났습니다. 기존 미리보기를 계속 보여 줍니다.", "공유가 끝나 미리보기를 닫았습니다.");
        return;
      }
      if (entry !== live) return;
      if (picking) {
        // The shown tab ended while the second pick is still open: keep waiting for that pick.
        live = null;
        saving = null;
        dispose(entry);
        frame.hidden = true;
        state = "starting";
        paintButton();
        say("공유가 끝났습니다. 선택창에서 새 탭을 고르세요.");
      } else {
        release("공유가 끝나 미리보기를 닫았습니다.");
      }
    }

    // Ends a pick that produced nothing usable: keeps the shown preview if there is one, otherwise goes idle.
    function failPick(keepNote, idleNote) {
      picking = false;
      if (live) { paintButton(); say(keepNote); } else release(idleNote);
    }

    async function pick(mine) {
      let incoming;
      try {
        // Called straight from the click so the browser accepts the user's gesture.
        incoming = await media.getDisplayMedia(CONSTRAINTS);
      } catch (error) {
        if (mine !== token) return;
        const cancelled = error?.name === "NotAllowedError" || error?.name === "AbortError";
        failPick(
          cancelled ? "다른 탭 선택을 취소했습니다. 기존 미리보기를 계속 보여 줍니다." : "다른 탭을 시작하지 못했습니다. 기존 미리보기를 계속 보여 줍니다.",
          cancelled ? "탭 선택을 취소했습니다." : "이 환경에서는 탭 미리보기를 시작하지 못했습니다.");
        return;
      }
      // Closed or restarted while the picker was open: the late stream is stopped at once.
      if (mine !== token || !listening) { stopTracks(incoming); return; }
      const videos = incoming.getVideoTracks?.() || [];
      let surface;
      try { surface = videos[0]?.getSettings?.().displaySurface; } catch { surface = undefined; }
      if (videos.length !== 1 || surface !== "browser") {
        stopTracks(incoming);
        failPick("브라우저 탭이 아니어서 새 선택을 버렸습니다. 기존 미리보기를 계속 보여 줍니다.", "브라우저 탭이 아니어서 공유를 끝냈습니다. 선택창에서 탭을 골라 주세요.");
        return;
      }
      for (const track of incoming.getAudioTracks()) {
        track.stop();
        incoming.removeTrack(track);
      }
      const entry = entryOf(incoming);
      if (!live) {
        live = entry;
        frame.appendChild(entry.video);
        frame.hidden = false;
        state = "active";
        picking = false;
        paintButton();
        say("선택한 탭을 실시간으로 보는 중입니다.");
        try { await entry.video.play?.(); } catch { if (live === entry) release("영상을 재생하지 못해 공유를 끝냈습니다."); }
        return;
      }
      // Second selection: start it off-screen first, then swap; the first preview stays until then.
      candidate = entry;
      say("새로 고른 탭을 준비하는 중입니다. 기존 미리보기를 계속 보여 줍니다.");
      try {
        await entry.video.play?.();
      } catch {
        if (candidate !== entry) return;
        candidate = null;
        dispose(entry);
        failPick("새 탭을 재생하지 못했습니다. 기존 미리보기를 계속 보여 줍니다.", "영상을 재생하지 못해 공유를 끝냈습니다.");
        return;
      }
      if (candidate !== entry || mine !== token) return; // released meanwhile; release() already disposed it
      candidate = null;
      const old = live;
      saving = null;
      live = entry;
      frame.appendChild(entry.video);
      frame.hidden = false;
      dispose(old);
      state = "active";
      picking = false;
      paintButton();
      say("다른 탭으로 바꿔 실시간으로 보는 중입니다.");
    }

    function begin() {
      if (!listening || state !== "idle") return;
      const mine = ++token;
      state = "starting";
      picking = true;
      view?.addEventListener?.("pagehide", onPageHide);
      paintButton();
      say("화면 공유 선택창에서 미리볼 브라우저 탭을 고르세요.");
      pick(mine);
    }

    function switchTab() {
      if (!listening || state !== "active" || picking) return;
      const mine = ++token;
      picking = true;
      paintButton();
      say("화면 공유 선택창에서 바꿀 브라우저 탭을 고르세요. 기존 미리보기는 계속 보여 줍니다.");
      pick(mine);
    }

    // Only on the explicit click: the frame shown right now is drawn once onto a local canvas and encoded once.
    async function savePng() {
      if (!listening || state !== "active" || !live || saving) return;
      const entry = live;
      const video = entry.video;
      const width = video?.videoWidth || 0;
      const height = video?.videoHeight || 0;
      if (!video || !(video.readyState >= 2) || width <= 0 || height <= 0) { say("아직 화면이 준비되지 않았습니다. 잠시 후 다시 눌러 주세요."); return; }
      saving = entry;
      paintButton();
      let canvas = null;
      let blob = null;
      try {
        canvas = doc.createElement("canvas");
        canvas.width = width;
        canvas.height = height;
        const ctx = canvas.getContext("2d");
        if (!ctx) throw new Error("no 2d context");
        ctx.drawImage(video, 0, 0, width, height); // synchronous: exactly the frame shown at the click
        blob = await new Promise((resolve, reject) => {
          canvas.toBlob(result => result ? resolve(result) : reject(new Error("PNG encoding failed")), "image/png");
        });
      } catch {
        blob = null;
      }
      if (canvas) { canvas.width = 0; canvas.height = 0; }
      if (saving !== entry) return;
      saving = null;
      paintButton();
      if (!blob) { say("화면을 PNG로 저장하지 못했습니다."); return; }
      const urls = opts.url || r.URL || URL;
      let href;
      try { href = urls.createObjectURL(blob); } catch { say("화면을 PNG로 저장하지 못했습니다."); return; }
      const revoke = () => { try { urls.revokeObjectURL(href); } catch { /* already gone */ } };
      try {
        const anchor = doc.createElement("a");
        anchor.href = href;
        anchor.download = SAVE_FILENAME;
        anchor.rel = "noopener";
        anchor.hidden = true;
        const host = doc.body || el;
        host.appendChild(anchor);
        try { anchor.click(); } finally { host.removeChild(anchor); }
        say("현재 화면의 PNG 다운로드를 시작했습니다.");
      } catch {
        say("화면을 PNG로 저장하지 못했습니다.");
      }
      const later = opts.setTimeout || view?.setTimeout?.bind(view);
      if (typeof later === "function") later(revoke, 30000); else revoke();
    }

    // Only on the explicit click (requestPictureInPicture needs the user's gesture, so it is called before any await).
    async function togglePip() {
      const entry = live;
      const video = entry?.video;
      if (!listening || state !== "active" || !video || entry.pipBusy) return;
      const stale = () => entry.video !== video;
      if (isPip(entry)) {
        entry.pipBusy = "leave";
        paintButton();
        let failed = false;
        try { await doc.exitPictureInPicture(); } catch { failed = true; }
        if (stale()) return;
        entry.pipBusy = null;
        paintButton();
        if (failed && isPip(entry)) say("작은 창을 닫지 못했습니다.");
        return;
      }
      if (!pipSupported(video)) { paintButton(); say("이 환경에서는 작은 창으로 볼 수 없습니다."); return; }
      if (!(video.readyState >= 1) || !(video.videoWidth > 0)) { say("아직 화면이 준비되지 않았습니다. 잠시 후 다시 눌러 주세요."); return; }
      entry.pipBusy = "enter";
      let request;
      try { request = video.requestPictureInPicture(); } catch (error) { request = Promise.reject(error); }
      paintButton();
      say("작은 창을 여는 중입니다.");
      let error = null;
      try { await request; } catch (caught) { error = caught || new Error("failed"); }
      if (stale()) { closePipOf(video); return; } // released or replaced meanwhile: close only what this video opened
      entry.pipBusy = null;
      paintButton();
      if (!error) { say("작은 창으로 보는 중입니다."); return; }
      say(error.name === "NotAllowedError" ? "작은 창을 열 수 있는 권한이 없어 열지 못했습니다. 다시 눌러 주세요."
        : error.name === "NotSupportedError" ? "이 탭 영상은 작은 창을 지원하지 않습니다." : "작은 창을 열지 못했습니다.");
    }

    button.addEventListener("click", () => {
      if (state === "active") { release("미리보기를 끝냈습니다."); return; }
      begin();
    });
    switchButton.addEventListener("click", switchTab);
    saveButton.addEventListener("click", savePng);
    pipButton.addEventListener("click", togglePip);

    paintButton();
    return {
      el,
      start() { listening = true; paintButton(); },
      stop() { listening = false; release(IDLE_NOTE); },
    };
  }

  const api = { create, CONSTRAINTS };
  r.NaruTabPreview = api;
  if (typeof module === "object" && module.exports) module.exports = api;
})(typeof globalThis !== "undefined" ? globalThis : this);
