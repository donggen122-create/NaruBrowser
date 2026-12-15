// Explicit links between a server bookmark and one existing Chromium bookmark ID.
/** @param {any} root */
(function (root) {
  "use strict";
  const r = /** @type {any} */ (root);
  const nodeRequire = typeof require === "function" ? require : null;
  const node = typeof module === "object" && module.exports && nodeRequire;
  const cloud = node ? nodeRequire("./cloud-sync.js") : (r.NaruCloudSync || {});
  const engine = node ? nodeRequire("./bookmark-follow-store.js") : (r.NaruBookmarkFollowStore || {});
  const labels = {
    linked:"연결됨", merged:"합친 내용 저장됨", published:"기기 변경 전송됨", updated:"서버 변경 반영됨", current:"최신 상태", "local-edited":"이 기기에서 수정됨",
    conflict:"양쪽에서 수정됨", "remote-deleted":"서버 사본 삭제됨", "local-missing":"로컬 북마크를 찾을 수 없음",
    unavailable:"현재 서버 사본을 적용할 수 없음", detach:"북마크 연결 해제",
  };
  const pair = mark => mark ? mark.title + " · " + mark.url : "없음";
  const same = (a,b) => !!a && !!b && a.title === b.title && a.url === b.url;

  function matches(tree, wanted) {
    const result = [], stack = (tree || []).map(item=>({item,path:""}));
    while (stack.length) {
      const {item,path} = stack.pop();
      if (item.unmodifiable) continue;
      if (same(item,wanted) && typeof item.id === "string") result.push({id:item.id,path});
      const next = item.title ? (path ? path + " / " : "") + item.title : path;
      for (const child of [...(item.children || [])].reverse()) stack.push({item:child,path:next});
    }
    return result;
  }

  function mount({doc,win,chrome,api}) {
    const el = id => doc.getElementById("sync-follow-" + id);
    const prepare = el("prepare"), show = el("show"), select = el("select"), confirm = el("confirm");
    const list = el("list"), binding = el("binding"), add = el("add"), box = el("comparison"), status = el("status");
    const fields = ["endpoint","account","token","object"].map(key=>doc.getElementById("sync-" + key));
    const [endpoint,account,token,object] = fields;
    const area = chrome.storage?.local, locks = win.navigator?.locks, bookmarks = chrome.bookmarks;
    if (!prepare || !engine || !area || !locks || !bookmarks || chrome.extension?.inIncognitoContext) return null;
    const store = engine.create({area,locks,bookmarks});
    let epoch = 0, selectionEpoch = 0, pending = null, details = null, links = [], views = new Map();
    let active = null, publishReview = null, mergeChoices;

    function context() {
      return {server:cloud.serverOf({endpoint:endpoint.value,account_id:account.value}),token:token.value.trim(),epoch};
    }
    function guard(ctx) {
      const now = context();
      if (ctx.epoch !== epoch || now.server.endpoint !== ctx.server.endpoint ||
          now.server.account_id !== ctx.server.account_id || now.token !== ctx.token) throw new cloud.SyncError("연결 정보가 바뀌었습니다.");
    }
    function target() { return cloud.targetOf({endpoint:endpoint.value,account_id:account.value,object_id:object.value}); }
    function say(text,error=false) {
      status.textContent = text;
      if (error) status.setAttribute("data-error",""); else status.removeAttribute("data-error");
    }
    async function read(ctx,aim,batch) {
      guard(ctx);
      let res;
      try {
        res = await cloud.requestDevice(cmd=>api.command(cmd),aim,ctx.token,"object_get");
      } catch (error) {
        if (batch) batch.interrupted = true;
        throw error;
      }
      guard(ctx);
      if (res.status === 404) return {version:0,deleted:false,bookmark:null};
      if (res.status !== 200) {
        if (batch && ([401,403,429].includes(res.status) || res.status >= 500)) batch.interrupted = true;
        throw cloud.errorForStatus(res.status);
      }
      return cloud.bookmarkSnapshotOf(res.body,aim.object_id);
    }
    async function write(ctx,aim,expectedVersion,local) {
      guard(ctx);
      const value = cloud.bookmarkOf(local);
      if (!same(value,local)) throw new cloud.SyncError("전송할 북마크의 제목과 주소를 확인하세요.");
      const reply = await cloud.requestDevice(cmd=>api.command(cmd),aim,ctx.token,"object_put",{expected_version:expectedVersion,value});
      if (reply.status !== 200) {
        const error=cloud.errorForStatus(reply.status);
        error.status=reply.status;
        throw error;
      }
      return cloud.bookmarkSnapshotOf(reply.body,aim.object_id);
    }
    function button(parent,text,attr,id,fn,disabled) {
      const b=doc.createElement("button");
      b.type="button"; b.className="sync-button"; b.textContent=text; b.setAttribute(attr,id); b.disabled=disabled;
      b.addEventListener("click",fn); parent.appendChild(b);
    }
    function render() {
      let ctx,aim;
      try { ctx=context(); aim=target(); } catch { /* incomplete fields */ }
      const busy=!!active, authorized=ctx && cloud.TOKEN.test(ctx.token);
      prepare.disabled=busy || !authorized || !aim; show.disabled=busy || !ctx;
      binding.hidden=!pending; select.disabled=busy || !pending?.candidates.length;
      confirm.disabled=busy || !pending || !select.value; el("cancel").disabled=busy;
      add.hidden=!pending || !!pending.candidates.length; add.disabled=busy;
      list.replaceChildren();
      for (const link of links) {
        const view=views.get(link.linkId), state=view?.link?.version===link.version ? view.state : "linked";
        const row=doc.createElement("li"), title=doc.createElement("strong"), meta=doc.createElement("p");
        row.setAttribute("data-follow-id",link.target.object_id); row.setAttribute("data-follow-state",state);
        row.setAttribute("data-follow-version",String(link.version));
        title.textContent=link.base.title + " · " + (labels[state] || labels.linked);
        meta.textContent="객체 " + link.target.object_id + " · 로컬 ID " + link.localId + " · 연결 기준 버전 " + link.version;
        row.appendChild(title); row.appendChild(meta);
        const actions=doc.createElement("div"); actions.className="sync-actions"; row.appendChild(actions);
        button(actions,"변경 받기 · 비교","data-follow-review",link.target.object_id,()=>inspect(link),busy || !authorized);
        button(actions,"연결 해제","data-follow-detach",link.target.object_id,()=>{
          details={state:"detach",link}; render(); el("detail").focus();
        },busy);
        list.appendChild(row);
      }
      box.hidden=!details;
      el("recover").hidden=details?.state!=="local-missing" || !details.remote?.bookmark;
      el("recover").disabled=busy;
      el("keep-local").textContent=details?.state==="local-missing" ? "연결 해제" : "기기 사본 유지 · 연결 해제";
      confirm.textContent=pending?.replaces ? "선택한 북마크로 다시 연결" : "선택한 북마크 연결";
      if (details) {
        el("detail").textContent=(labels[details.state] || details.state) + " · " + details.link.target.object_id;
        el("local-copy").textContent=details.state==="detach" ? "마지막 연결 기준 · " + pair(details.link.base) : "기기 사본 · " + (details.state === "unavailable" && !details.local ? "확인하지 못함" : pair(details.local));
        el("remote-copy").textContent=details.state==="detach" ? "연결을 해제하면 다음 서버 변경을 받지 않습니다." :
          "서버 사본 · " + (details.remote?.deleted ? "삭제됨" : pair(details.remote?.bookmark)) +
          (details.remote?.version ? " · 버전 " + details.remote.version : "");
      }
      if (publishReview !== details) publishReview = null;
      if (!publishReview) mergeChoices = undefined;
      const plan = mergeChoices && engine.mergePlan(details.link.base, details.local, details.remote.bookmark, mergeChoices);
      el("merge").hidden = details?.state !== "conflict";
      el("merge-fields").hidden = !plan?.conflicts.length;
      for (const field of ["title", "url"]) {
        const input = el("merge-" + field);
        el("merge-" + field + "-row").hidden = !plan?.conflicts.includes(field);
        input.disabled = busy;
        input.value = mergeChoices?.[field] || "";
        input.options[1].textContent = plan ? "기기 · " + details.local[field] : "기기";
        input.options[2].textContent = plan ? "서버 · " + details.remote.bookmark[field] : "서버";
      }
      const edited = ["conflict","local-edited"].includes(details?.state);
      el("use-server").hidden=!edited;
      el("publish").hidden=!edited || !same(cloud.bookmarkOf(details?.local),details?.local);
      el("publish-box").hidden=!publishReview;
      el("publish-cancel").disabled=busy || !publishReview;
      el("publish-confirm").disabled=busy || !publishReview || (!!plan && !plan.bookmark);
      el("publish-confirm").textContent=plan ? "합친 북마크를 기기와 서버에 저장" : "이 내용으로 서버 사본 교체";
      el("publish-note").textContent=publishReview ? publishReview.link.target.endpoint + " · 계정 " +
        publishReview.link.target.account_id + " · 객체 " + publishReview.link.target.object_id +
        " · 서버 버전 " + publishReview.remote.version + (plan ? (plan.bookmark ? " · 합친 북마크 · " + pair(plan.bookmark) :
          " · 사용할 제목과 HTTP(S) 주소를 골라 주세요.") : "의 내용을 이 북마크로 교체합니다. " + pair(publishReview.local)) : "";
      el("delete-local").hidden=details?.state!=="remote-deleted" || !details.local;
      for (const id of ["use-server","publish","merge","delete-local","keep-local","close"]) el(id).disabled=busy || !!publishReview;
    }
    async function listLinks(ctx) {
      const latest=await store.list(ctx.server); guard(ctx); links=latest;
      const ids=new Set(links.map(link=>link.linkId));
      for (const id of views.keys()) if (!ids.has(id)) views.delete(id);
      if (details && !ids.has(details.link.linkId)) details=null;
    }
    function run(message,fn) {
      if (active) return active;
      let ctx;
      try { ctx=context(); } catch (err) { say(err.message,true); return Promise.resolve(); }
      say(message);
      active=Promise.resolve().then(()=>{guard(ctx); return fn(ctx);}).catch(error=>{
        if (ctx.epoch===epoch) say(error?.message || "북마크 연결을 확인하지 못했습니다.",true);
      }).finally(()=>{ active=null; render(); });
      render();
      return active;
    }
    function validBinding(ctx,p) {
      guard(ctx);
      if (!p || p.revision !== selectionEpoch || (!p.replaces && target().object_id !== p.target.object_id)) throw new cloud.SyncError("객체 ID가 바뀌었습니다. 다시 확인하세요.");
    }
    function displayChoices(p,candidates) {
      p.candidates=candidates; pending=p;
      el("server").textContent=p.target.endpoint + " · 계정 " + p.target.account_id + " · " + p.target.object_id + " · 버전 " + p.remote.version + " · " + pair(p.remote.bookmark);
      select.replaceChildren();
      const append=(id,label)=>{const opt=doc.createElement("option"); opt.value=id; opt.textContent=label; select.appendChild(opt);};
      append("",candidates.length ? "같은 제목과 주소의 북마크 선택" : "일치하는 로컬 북마크 없음");
      for (const entry of candidates) append(entry.id,(entry.path || "북마크") + " · ID " + entry.id);
      select.value=candidates.length===1 ? candidates[0].id : "";
    }
    function prepareBinding(missing) {
      return run("서버 사본과 로컬 북마크를 확인하는 중입니다.",async ctx=>{
        const p={target:missing?.link.target ?? target(),revision:selectionEpoch,replaces:missing?.link};
        pending=null; details=null;
        const remote=await read(ctx,p.target);
        validBinding(ctx,p);
        if (!remote.bookmark || remote.deleted) throw new cloud.SyncError("삭제되지 않은 서버 북마크의 객체 ID를 입력하세요.");
        if (missing && (remote.version!==missing.remote.version || !same(remote.bookmark,missing.remote.bookmark))) {
          throw new cloud.SyncError("서버 사본이 바뀌었습니다. 다시 비교하세요.");
        }
        p.remote=remote;
        const candidates=await store.unbound(matches(await bookmarks.getTree(),remote.bookmark));
        validBinding(ctx,p);
        displayChoices(p,candidates);
        say("서버와 함께 갱신할 로컬 북마크를 확인하세요.");
      }).then(()=>{
        if (pending) (pending.candidates.length ? select : add).focus();
      });
    }
    prepare.addEventListener("click",()=>prepareBinding(null));
    el("recover").addEventListener("click",()=>{
      if (details?.state==="local-missing" && details.remote?.bookmark) return prepareBinding(details);
    });
    select.addEventListener("change",render);
    add.addEventListener("click",()=>run("북마크바를 확인하는 중입니다.",async ctx=>{
      const p=pending; validBinding(ctx,p);
      await locks.request("naru.bookmarkFollow.add",async ()=>{
        const remote=await read(ctx,p.target); validBinding(ctx,p);
        if (remote.version!==p.remote.version || !same(remote.bookmark,p.remote.bookmark)) throw new cloud.SyncError("서버 사본이 바뀌었습니다. 다시 확인하세요.");
        const tree=await bookmarks.getTree();
        let candidates=await store.unbound(matches(tree,p.remote.bookmark));
        validBinding(ctx,p);
        if (!candidates.length) {
          await bookmarks.create({parentId:cloud.barOf(tree).id,...p.remote.bookmark});
          candidates=await store.unbound(matches(await bookmarks.getTree(),p.remote.bookmark));
          validBinding(ctx,p);
        }
        displayChoices(p,candidates);
      });
      say("연결할 항목을 확인하고 선택한 북마크 연결을 누르세요.");
    }));
    confirm.addEventListener("click",()=>run("선택한 북마크를 확인하는 중입니다.",async ctx=>{
      const p=pending, id=select.value; validBinding(ctx,p);
      if (!p.candidates.some(entry=>entry.id===id)) throw new cloud.SyncError("로컬 북마크를 선택하세요.");
      const link=await store.bind(p.target,id,p.remote,aim=>read(ctx,aim),()=>validBinding(ctx,p),p.replaces);
      guard(ctx); views.delete(link.linkId); pending=null; await listLinks(ctx);
      say(p.replaces ? "북마크 연결을 복구했습니다. 다음 변경도 이 북마크에 반영합니다." : "연결했습니다. 새 변경 확인에서 이 북마크의 변경을 받습니다.");
    }));
    el("cancel").addEventListener("click",()=>{pending=null; say(""); render();});
    show.addEventListener("click",()=>run("이 계정의 연결을 읽는 중입니다.",async ctx=>{
      await listLinks(ctx); say(links.length ? "연결된 북마크 " + links.length + "개" : "연결된 북마크가 없습니다.");
    }));
    function inspect(link) {
      return run("서버 버전과 로컬 내용을 확인하는 중입니다.",async ctx=>{
        details=null;
        if (typeof link === "string") {
          const id = link;
          await listLinks(ctx); guard(ctx);
          link = links.find(item => item.target.object_id === id);
          if (!link) throw new cloud.SyncError("이 계정에서 연결한 북마크를 찾을 수 없습니다.");
        }
        const view=await store.reconcile(link,aim=>read(ctx,aim),()=>guard(ctx));
        guard(ctx); views.set(link.linkId,view); await listLinks(ctx); details=view;
        render(); el("detail").focus(); say(labels[view.state] || "");
      });
    }
    function resolve(choice) {
      return run("확인한 사본을 처리하는 중입니다.",async ctx=>{
        const viewed=details;
        if (!viewed) return;
        details=null;
        if (choice==="unlink") {
          await store.unlink(viewed.link,()=>guard(ctx));
        } else {
          const view=await store.resolve(viewed,choice,aim=>read(ctx,aim),()=>guard(ctx));
          guard(ctx); if (view.link) views.set(view.link.linkId,view);
        }
        guard(ctx); await listLinks(ctx);
        say(choice==="unlink" ? "연결을 해제했습니다. 기기 사본은 유지됩니다." :
          choice==="delete" ? "확인한 로컬 북마크를 삭제하고 연결을 해제했습니다." : "검토한 서버 내용을 기기 사본에 반영했습니다.");
      });
    }
    el("use-server").addEventListener("click",()=>resolve("server"));
    el("delete-local").addEventListener("click",()=>resolve("delete"));
    el("keep-local").addEventListener("click",()=>resolve("unlink"));
    el("merge").addEventListener("click",()=>{
      if (active || details?.state !== "conflict") return;
      publishReview=details; mergeChoices={}; render();
      const first = ["title","url"].find(field => !el("merge-" + field + "-row").hidden);
      el(first ? "merge-" + first : "publish-confirm").focus();
    });
    for (const field of ["title","url"]) {
      el("merge-" + field).addEventListener("change", event => {
        if (active || !mergeChoices || publishReview !== details) return;
        mergeChoices[field]=event.target.value; render();
      });
    }
    el("publish").addEventListener("click",()=>{
      if (active || el("publish").hidden || !details?.remote?.bookmark) return;
      publishReview=details; render(); el("publish-cancel").focus();
    });
    el("publish-cancel").addEventListener("click",()=>{
      const trigger=mergeChoices ? "merge" : "publish";
      publishReview=null; render(); el(trigger).focus();
    });
    el("publish-confirm").addEventListener("click",()=> {
      const view=publishReview, choices=mergeChoices && {...mergeChoices};
      if (!view || view!==details || el("publish-confirm").disabled) return;
      return run("서버 버전을 다시 확인하고 보내는 중입니다.",async ctx=>{
        details=publishReview=null;
        const result=await store.publish(view,aim=>read(ctx,aim),(aim,version,local)=>write(ctx,aim,version,local),()=>guard(ctx),choices);
        guard(ctx); views.set(result.link.linkId,result);
        await listLinks(ctx);
        say((choices ? "서버 버전 " : "서버에 보낸 버전 ") + result.link.version + (result.state==="local-edited" ? " · 전송 도중 바뀐 로컬 내용이 남아 있습니다." : result.state==="local-missing" ? " · 전송 후 로컬 북마크가 없어졌습니다." : " · " + labels[result.state]));
      });
    });
    el("close").addEventListener("click",()=>{details=null; render();});
    function clear() {
      epoch++; selectionEpoch++; pending=null; details=null; links=[]; views.clear(); say(""); render();
    }
    [endpoint,account,token].forEach(input=>input.addEventListener("input",clear));
    object.addEventListener("input",()=>{selectionEpoch++; pending=null; render();});
    win.addEventListener("naru-sync-connection-changed",clear);
    win.addEventListener("pagehide",clear);
    win.addEventListener("pageshow",render);
    render();

    async function receive(server,credential,rows,ensureCaller) {
      while (active) await active;
      ensureCaller();
      const ctx=context();
      if (ctx.server.endpoint!==server.endpoint || ctx.server.account_id!==server.account_id || ctx.token!==credential) return;
      const summary=await run("연결된 북마크의 변경을 확인하는 중입니다.",async ctx=>{
        const check=()=>{ensureCaller(); guard(ctx);};
        await listLinks(ctx); check();
        const hints=new Map(rows.map(row=>[row.id,row]));
        const batch = {interrupted:false};
        let updated=0, review=0;
        for (const link of links) {
          const hint=hints.get(link.target.object_id);
          const unchanged=hint?.version===link.version && !hint.deleted && hint.kind==="bookmark";
          const view=unchanged ? await store.localStatus(link,check) : await store.reconcile(link,aim=>read(ctx,aim,batch),check);
          check(); views.set(link.linkId,view);
          if (details?.link.linkId===link.linkId) details=null;
          if (view.state==="updated") updated++;
          if (["conflict","remote-deleted","unavailable","local-missing"].includes(view.state)) review++;
          if (batch.interrupted) break;
        }
        await listLinks(ctx); check();
        const result=links.length ? "연결된 북마크 " + links.length + "개 · 갱신 " + updated + "개 · 확인 필요 " + review + "개" : "";
        const message = result + (batch.interrupted ? " · 연결을 확인한 뒤 새 변경 확인을 다시 누르세요." : "");
        say(message,batch.interrupted); return message;
      });
      return summary ?? "연결된 북마크의 처리 결과를 확인하세요.";
    }
    return {receive, review:inspect};
  }
  if (node) module.exports={mount,matches};
  else r.NaruBookmarkFollows=mount({doc:r.document,win:r,chrome:r.chrome,api:r.naruApi});
})(typeof globalThis!=="undefined"?globalThis:this);
