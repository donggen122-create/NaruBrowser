// Link a saved group to a reviewed server object without affecting its live browser tabs.
/** @param {any} root */
(function (root) {
  "use strict";
  const r = /** @type {any} */ (root);
  function mount({doc, win, chrome, api}) {
    const el = id => doc.getElementById("sync-group-follow-" + id);
    const fields = ["endpoint", "account", "token", "group-id", "group-select"].map(id => doc.getElementById("sync-" + id));
    const [endpoint, account, token, transferId, selected] = fields;
    const locks = win.navigator?.locks;
    if (!el("prepare") || !locks || !chrome.storage?.local || chrome.extension?.inIncognitoContext) return;
    const cloud = win.NaruCloudSync, transfer = win.NaruGroupSync, engine = win.NaruGroupFollowStore;
    const sync = transfer.createGroupSync(body => api.command(body));
    const store = engine.create({area:chrome.storage.local, locks, sync});
    const labels = {linked:"연결됨", current:"최신 상태", updated:"서버 변경 반영됨", "local-edited":"이 기기에서 수정됨",
      conflict:"양쪽에서 수정됨", "remote-deleted":"서버 그룹 삭제됨", unavailable:"사본 확인 필요",
      bind:"저장 그룹 연결 확인", detach:"저장 그룹 연결 해제"};
    let epoch = 0, selectionEpoch = 0, active = null, links = [], view = null, confirming = false;
    const states = new Map();
    let mergeChoices = null;
    function context() {
      return {server:cloud.serverOf({endpoint:endpoint.value, account_id:account.value}), token:token.value.trim(), epoch};
    }
    function guard(ctx) {
      const now = context();
      if (ctx.epoch !== epoch || now.token !== ctx.token || now.server.endpoint !== ctx.server.endpoint ||
          now.server.account_id !== ctx.server.account_id) throw new Error("연결 정보가 바뀌었습니다. 다시 확인하세요.");
    }
    function target(ctx) { return transfer.targetOf({...ctx.server, transfer_id:transferId.value}); }
    function sameSelection(ctx, draft) {
      guard(ctx);
      if (selectionEpoch !== draft.selection || selected.value !== draft.key || target(ctx).object_id !== draft.target.object_id) {
        throw new Error("선택한 그룹이나 전송 ID가 바뀌었습니다. 다시 확인하세요.");
      }
    }
    function say(message, error = false) {
      const status = el("status");
      status.textContent = message;
      status.toggleAttribute("data-error", error);
    }
    const fieldLabels = {name:"저장 이름", title:"탭 그룹 제목", color:"색", tabs:"탭 순서"};
    function urlList(id, group) {
      el(id).replaceChildren(...(group?.tabs || []).map(tab => {
        const item = doc.createElement("li"); item.textContent = tab.url; return item;
      }));
    }
    function renderMerge() {
      const plan = engine.mergePlan(view.link.base, view.local, view.remote.group, mergeChoices);
      const fields = el("merge-fields");
      const signature = plan.conflicts.join(",");
      if (fields.dataset.fields !== signature) {
        fields.dataset.fields = signature;
        fields.replaceChildren(...plan.conflicts.map(field => {
          const label = doc.createElement("label"), select = doc.createElement("select");
          label.append(fieldLabels[field]);
          select.dataset.field = field;
          for (const [value, text] of [["", "사용할 값 선택"], ["local", "기기"], ["remote", "서버"]]) {
            const option = doc.createElement("option");
            option.value = value;
            const group = value === "local" ? view.local : view.remote.group;
            const detail = field === "tabs" ? group.tabs.length + "개" : field === "color" ? transfer.colorName(group.color) : group[field] || "(없음)";
            option.textContent = value && detail ? text + " · " + detail : text;
            select.appendChild(option);
          }
          select.value = mergeChoices[field] || "";
          label.appendChild(select);
          return label;
        }));
      }
      el("merge-summary").textContent = plan.group ? transfer.describeGroup(plan.group) :
        plan.conflicts.some(field => !mergeChoices[field]) ? "양쪽에서 다르게 바꾼 항목의 값을 골라 주세요." : "합친 그룹이 전송 크기 제한을 넘습니다. 다른 값을 선택하세요.";
      urlList("merge-urls", plan.group);
      return !!plan.group;
    }

    function present() {
      el("panel").hidden = !view;
      if (!view) return;
      const dest = view.target || view.link.target;
      el("heading").textContent = confirming ? "이 기기의 내용으로 서버 그룹을 교체할까요?" : labels[view.state];
      el("target").textContent = dest.endpoint + " · 계정 " + dest.account_id + " · " + dest.object_id +
        " · 서버 버전 " + (view.remote?.version ?? view.link?.version) + " · 기기 저장 ID " + (view.key || view.link.key).slice(win.NaruSavedTabGroups.PREFIX.length);
      for (const [id, group] of [["local", view.local], ["remote", view.remote?.group]]) {
        const label = id === "local" ? "기기 사본" : "서버 사본";
        const description = group ? transfer.describeGroup(group) : id === "remote" && view.remote?.deleted ? "삭제됨" : "확인하지 않음";
        el(id).textContent = label + " · " + description;
        urlList(id + "-urls", group);
      }
      const edited = ["conflict", "local-edited"].includes(view.state);
      const merging = !!mergeChoices;
      el("merge-editor").hidden = !merging;
      const complete = merging && renderMerge();
      const choosing = !confirming && !merging;
      const visible = {bind:view.state === "bind", server:edited && choosing, publish:edited && choosing,
        merge:view.state === "conflict" && choosing, "merge-save":merging, "merge-cancel":merging,
        confirm:confirming, delete:view.state === "remote-deleted", keep:view.state !== "bind" && choosing, close:true};
      for (const [name, show] of Object.entries(visible)) {
        el(name).hidden = !show; el(name).disabled = !!active || (name === "merge-save" && !complete);
      }
    }
    function render() {
      let ctx, aim;
      try { ctx = context(); aim = target(ctx); } catch { /* incomplete form */ }
      const auth = ctx && cloud.TOKEN.test(ctx.token);
      el("prepare").disabled = !!active || !aim || !auth;
      el("show").disabled = !!active || !ctx;
      const list = el("list"); list.replaceChildren();
      for (const link of links) {
        const prior = states.get(link.id);
        const state = prior?.link.version === link.version ? prior.state : "linked";
        const row = doc.createElement("li"), title = doc.createElement("strong"), actions = doc.createElement("div");
        row.dataset.groupFollowId = link.target.object_id; row.dataset.groupFollowState = state;
        row.dataset.groupFollowVersion = String(link.version);
        title.textContent = link.base.name + " · " + labels[state] + " · " + link.target.object_id + " · 버전 " + link.version;
        actions.className = "sync-actions";
        for (const [name, caption] of [["review", "변경 받기 · 비교"], ["detach", "연결 해제"]]) {
          const button = doc.createElement("button");
          button.type = "button"; button.className = "sync-button"; button.textContent = caption;
          button.setAttribute("data-group-follow-" + name, link.target.object_id);
          button.disabled = !!active || (name === "review" && !auth);
          button.addEventListener("click", () => {
            if (name === "review") inspect(link);
            else { resetView(); view = {state:"detach", link, local:null}; present(); el("heading").focus(); }
          });
          actions.appendChild(button);
        }
        row.append(title, actions); list.appendChild(row);
      }
      present();
    }
    function resetView() { view = null; confirming = false; mergeChoices = null; }
    async function reload(ctx) {
      const fresh = await store.list(ctx.server); guard(ctx); links = fresh;
    }
    function run(action) {
      if (active) return;
      let ctx;
      try { ctx = context(); } catch (error) { say(error.message, true); return; }
      active = Promise.resolve().then(() => action(ctx)).catch(error => {
        if (epoch === ctx.epoch) say(error.message || "그룹을 처리할 수 없습니다.", true);
      }).finally(() => { active = null; render(); });
      render();
      return active;
    }
    function reset() { epoch++; selectionEpoch++; resetView(); links = []; states.clear(); say(""); render(); }
    for (const field of [endpoint, account, token]) field.addEventListener("input", reset);
    for (const [field, event] of [[transferId, "input"], [selected, "change"]]) {
      field.addEventListener(event, () => { selectionEpoch++; resetView(); say(""); render(); });
    }
    win.addEventListener("naru-sync-connection-changed", reset);
    win.addEventListener("pagehide", reset);
    win.addEventListener("pageshow", render);
    el("show").addEventListener("click", () => run(async ctx => {
      resetView(); await reload(ctx); say("이 계정에 연결된 저장 그룹 " + links.length + "개");
    }));
    el("prepare").addEventListener("click", () => run(async ctx => {
      resetView();
      const draft = {state:"bind", key:selected.value, target:target(ctx), selection:selectionEpoch};
      if (!draft.key) throw new Error("위 목록에서 연결할 저장 그룹을 고르세요. 서버 사본만 있으면 먼저 기기에 저장하세요.");
      const remote = await sync.read(draft.target, ctx.token);
      sameSelection(ctx, draft);
      if (!remote.group) throw new Error("이 전송 ID에 연결할 서버 그룹이 없습니다.");
      const {local, link} = await store.load(draft.key);
      sameSelection(ctx, draft);
      if (link) throw new Error("이 기기의 저장 그룹은 이미 연결되어 있습니다.");
      if (!engine.equal(remote.group, local)) throw new Error("그룹 이름·색·탭 순서가 같은 저장 그룹을 선택하세요. 받기에서 서버 사본을 새 그룹으로 저장할 수 있습니다.");
      view = {...draft, local, remote}; present(); el("heading").focus(); say("두 사본을 확인한 뒤 연결하세요.");
    }));
    el("bind").addEventListener("click", () => run(async ctx => {
      const draft = view;
      if (draft?.state !== "bind") return;
      resetView();
      await store.bind(draft.target, draft.key, draft.remote, ctx.token, () => sameSelection(ctx, draft));
      guard(ctx); await reload(ctx); say("저장 그룹을 연결했습니다.");
    }));
    function inspect(link) {
      return run(async ctx => {
        resetView();
        if (typeof link === "string") {
          const id = link;
          await reload(ctx);
          link = links.find(item => item.target.object_id === id);
          if (!link) throw new Error("이 계정에서 연결한 저장 그룹을 찾을 수 없습니다.");
        }
        const next = await store.inspect(link, ctx.token, () => guard(ctx)); guard(ctx);
        await reload(ctx); states.set(link.id, next); view = next; present(); el("heading").focus(); say(labels[next.state]);
      });
    }
    function resolve(choice) {
      return run(async ctx => {
        const reviewed = view;
        if (!reviewed?.link || (choice === "publish" && !confirming)) return;
        const choices = mergeChoices;
        if (choice === "merge" && !choices) return;
        resetView();
        await store.choose(reviewed, choice, ctx.token, () => guard(ctx), choices); guard(ctx);
        states.delete(reviewed.link.id); await reload(ctx);
        say({unlink:"연결을 해제하고 기기의 저장 그룹을 유지했습니다.", delete:"연결한 저장 그룹을 기기에서 삭제했습니다.",
          merge:"합친 내용을 기기와 서버에 저장했습니다.", server:"서버 내용을 이 기기의 저장 그룹에 반영했습니다.", publish:"이 기기의 저장 그룹을 서버에 보냈습니다."}[choice]);
      });
    }
    for (const [button, choice] of [["server","server"], ["confirm","publish"], ["delete","delete"], ["keep","unlink"]]) {
      el(button).addEventListener("click", () => resolve(choice));
    }
    el("merge").addEventListener("click", () => {
      if (active || view?.state !== "conflict") return;
      mergeChoices = {};
      delete el("merge-fields").dataset.fields;
      present(); el("merge-heading").focus();
    });
    el("merge-fields").addEventListener("change", event => {
      const field = event.target.dataset.field;
      if (!active && mergeChoices && Object.hasOwn(fieldLabels, field)) {
        mergeChoices[field] = event.target.value;
        present();
      }
    });
    el("merge-save").addEventListener("click", () => resolve("merge"));
    el("merge-cancel").addEventListener("click", () => { mergeChoices = null; present(); el("merge").focus(); });
    el("publish").addEventListener("click", () => { confirming = true; present(); el("confirm").focus(); });
    el("close").addEventListener("click", () => { resetView(); render(); say(""); });
    render();
    async function receive(server, credential, rows, ensureCaller) {
      while (active) await active;
      ensureCaller();
      const ctx = context();
      if (ctx.server.endpoint !== server.endpoint || ctx.server.account_id !== server.account_id || ctx.token !== credential) return "";
      let message = "";
      await run(async ctx => {
        const check = () => { ensureCaller(); guard(ctx); };
        await reload(ctx); check();
        if (!links.length) return;
        const hints = new Map(rows.map(row => [row.id, row]));
        let updated = 0, review = 0;
        for (const link of links) {
          try {
            const next = await store.inspect(link, credential, check, hints.get(link.target.object_id)); check();
            states.set(link.id, next);
            if (view?.link?.id === link.id) resetView();
            if (next.state === "updated") updated++;
            if (["conflict","remote-deleted","unavailable","local-edited"].includes(next.state)) review++;
          } catch (error) {
            check();
            message = "저장 그룹 변경 확인이 중단됐습니다. " + error.message;
            say(message, true); return;
          }
        }
        await reload(ctx); check();
        if (links.length) { message = "연결된 저장 그룹 " + links.length + "개 · 갱신 " + updated + "개 · 확인 필요 " + review + "개"; say(message); }
      });
      return message;
    }
    return {receive, review:inspect};
  }
  if (typeof module === "object" && module.exports) module.exports = {mount};
  else r.NaruGroupFollows = mount({doc:r.document, win:r, chrome:r.chrome, api:r.naruApi});
})(typeof globalThis !== "undefined" ? globalThis : this);
