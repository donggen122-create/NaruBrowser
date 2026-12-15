// The complete baseline and its link live on the saved snapshot, so a receive updates both in one write.
(function (root) {
  "use strict";
  const r = /** @type {any} */ (root);
  const node = typeof module === "object" && module.exports;
  const groups = node ? require("./saved-tab-groups.js") : r.NaruSavedTabGroups;
  const transfer = node ? require("./group-sync.js") : r.NaruGroupSync;
  const lock = "naru.savedTabGroups.mutation.v1";
  const stale = "그룹이나 검토한 사본이 바뀌었습니다. 다시 비교하세요.";
  const equal = (a, b) => !!a && !!b && groups.contentKey(a) === groups.contentKey(b);
  const sameAccount = (a, b) => a.endpoint === b.endpoint && a.account_id === b.account_id;
  const sameTarget = (a, b) => sameAccount(a, b) && a.object_id === b.object_id;
  const sameRemote = (a, b) => a && b && a.version === b.version && a.deleted === b.deleted &&
    (a.deleted || equal(a.group, b.group));

  const tabUrls = (tabs) => tabs.map(tab => tab.url);
  const sameList = (a, b) => a.length === b.length && a.every((url, i) => url === b[i]);

  // Describe changes between retained URLs. A move or duplicate has no unique anchor.
  function tabEdits(base, next) {
    if (new Set(next).size !== next.length) return null;
    const positions = new Map(base.map((url, i) => [url, i]));
    const edits = [];
    let start = 0, added = [];
    for (const url of next) {
      if (!positions.has(url)) { added.push(url); continue; }
      const index = positions.get(url);
      if (index < start) return null;
      if (added.length || index > start) edits.push({start, end:index, added});
      start = index + 1;
      added = [];
    }
    if (added.length || start < base.length) edits.push({start, end:base.length, added});
    return edits;
  }

  function mergeTabUrls(base, local, remote) {
    if (sameList(local, remote) || sameList(base, remote)) return local;
    if (sameList(base, local)) return remote;
    if (new Set(base).size !== base.length) return null;
    const mine = tabEdits(base, local), theirs = tabEdits(base, remote);
    if (!mine || !theirs) return null;
    const edits = [...mine, ...theirs].sort((a, b) => a.start - b.start || a.end - b.end);
    const merged = [];
    let cursor = 0;
    /** @type {any} */
    let last = null;
    for (const edit of edits) {
      if (last && edit.start === last.start && edit.end === last.end && sameList(edit.added, last.added)) continue;
      if (edit.start < cursor || last?.start === edit.start) return null;
      merged.push(...base.slice(cursor, edit.start), ...edit.added);
      cursor = edit.end;
      last = edit;
    }
    merged.push(...base.slice(cursor));
    return merged.length && merged.length <= groups.MAX_TABS && new Set(merged).size === merged.length ? merged : null;
  }

  function mergePlan(base, local, remote, choices = {}) {
    const conflicts = [];
    const combined = {kind:groups.WIRE_KIND};
    for (const field of ["name", "title", "color"]) {
      if (local[field] === remote[field] || base[field] === remote[field]) combined[field] = local[field];
      else if (base[field] === local[field]) combined[field] = remote[field];
      else conflicts.push(field);
    }
    const tabs = mergeTabUrls(tabUrls(base.tabs), tabUrls(local.tabs), tabUrls(remote.tabs));
    if (tabs) combined.tabs = tabs.map(url => ({url}));
    else conflicts.push("tabs");
    for (const field of conflicts) {
      if (choices[field] === "local") combined[field] = local[field];
      if (choices[field] === "remote") combined[field] = remote[field];
    }
    // An otherwise valid combination of two large lists may exceed the transfer size limit.
    let group = groups.wireValueOf(combined);
    if (!group && combined.tabs && !conflicts.includes("tabs") && conflicts.every(field => Object.hasOwn(combined, field))) {
      conflicts.push("tabs");
      if (["local", "remote"].includes(choices.tabs)) {
        combined.tabs = choices.tabs === "local" ? local.tabs : remote.tabs;
        group = groups.wireValueOf(combined);
      }
    }
    return {conflicts, group};
  }

  function parseLink(key, value) {
    if (!value) return null;
    let target;
    if (typeof value.target?.object_id === "string") {
      target = transfer.targetOf({...value.target, transfer_id:value.target.object_id.slice(transfer.OBJECT_PREFIX.length)});
    }
    if (!target || !sameTarget(target, value.target) || typeof value.id !== "string" ||
        !/^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i.test(value.id) ||
        !Number.isSafeInteger(value.version) || value.version < 1 || !groups.wireValueOf(value.base)) {
      throw new Error("저장된 그룹 연결 정보를 확인하지 못했습니다.");
    }
    return {key, id:value.id, target, version:value.version, base:value.base};
  }

  function create({area, locks, sync}) {
    const locked = work => locks.request(lock, work);
    async function linksFor(server) {
      const all = await area.get(null);
      const links = [];
      for (const [key, row] of Object.entries(all)) {
        if (!key.startsWith(groups.PREFIX) || !row?.syncLink || !sameAccount(row.syncLink.target || {}, server)) continue;
        links.push(parseLink(key, row.syncLink));
      }
      return links;
    }
    async function load(key) {
      const raw = (await area.get(key))[key];
      const entry = groups.validEntry(key, raw);
      if (!entry) throw new Error("선택한 저장 그룹이 삭제되었거나 읽을 수 없습니다. 목록을 새로 확인하세요.");
      return {raw, local:groups.wireOf(entry), link:parseLink(key, raw.syncLink)};
    }
    async function linked(requested) {
      const data = await load(requested.key);
      if (!data.link || data.link.id !== requested.id || !sameTarget(data.link.target, requested.target)) throw new Error(stale);
      return /** @type {{ raw: any, local: any, link: any }} */ (data);
    }
    async function bind(target, key, reviewed, token, guard) {
      return locked(async () => {
        guard();
        const existing = await linksFor(target);
        if (existing.some(link => link && sameTarget(link.target, target))) throw new Error("이 서버 그룹은 이미 연결되어 있습니다.");
        const remote = await sync.read(target, token);
        guard();
        const {raw, link, local} = await load(key);
        guard();
        if (link) throw new Error("이 기기의 저장 그룹은 이미 연결되어 있습니다.");
        if (!sameRemote(remote, reviewed) || !equal(local, remote.group)) throw new Error(stale);
        const syncLink = {id:r.crypto.randomUUID(), target, version:remote.version, base:remote.group};
        await area.set({[key]:{...raw, syncLink}});
      });
    }
    async function checkpoint(data, remote, localGroup) {
      const {key} = data.link;
      const {group, version} = remote;
      const syncLink = {...data.raw.syncLink, version, base:group};
      const contents = localGroup ? {name:localGroup.name, title:localGroup.title, color:localGroup.color, tabs:groups.revisedTabs(data.raw.tabs, localGroup.tabs)} : {};
      await area.set({[key]:{...data.raw, ...contents, syncLink}});
      return parseLink(key, syncLink);
    }
    async function inspect(requested, token, guard, hint) {
      return locked(async () => {
        guard();
        const data = await linked(requested);
        const {local, link} = data;
        guard();
        const unchanged = hint?.id === link.target.object_id && hint.kind === "group" && !hint.deleted && hint.version === link.version;
        const remote = unchanged ? {version:link.version, deleted:false, group:link.base} : await sync.read(link.target, token);
        guard();
        const view = {link, local, remote};
        if (!local || remote.version < link.version || (remote.version === link.version && !equal(remote.group, link.base))) {
          return {...view, state:"unavailable"};
        }
        if (remote.deleted) return {...view, state:"remote-deleted"};
        const serverEdit = !equal(remote.group, link.base);
        const localEdit = !equal(local, link.base);
        if (serverEdit && localEdit && !equal(local, remote.group)) return {...view, state:"conflict"};
        const apply = serverEdit && !equal(local, remote.group);
        const next = remote.version === link.version ? link : await checkpoint(data, remote, apply ? remote.group : null);
        return {link:next, remote, local:apply ? remote.group : local, state:serverEdit ? "updated" : localEdit ? "local-edited" : "current"};
      });
    }
    async function choose(view, choice, token, guard, choices) {
      return locked(async () => {
        guard();
        const data = await linked(view.link);
        guard();
        if (choice === "unlink") {
          const raw = {...data.raw};
          delete raw.syncLink;
          await area.set({[data.link.key]:raw});
          return;
        }
        if (data.link.version !== view.link.version || !equal(data.link.base, view.link.base) || !equal(data.local, view.local)) throw new Error(stale);
        const remote = await sync.read(data.link.target, token);
        guard();
        if (!sameRemote(remote, view.remote)) throw new Error(stale);
        if (choice === "delete" && view.state === "remote-deleted" && remote.deleted) {
          await area.remove(data.link.key);
          return;
        }
        if (!["local-edited", "conflict"].includes(view.state) || !remote.group) throw new Error(stale);
        if (choice === "server") {
          await checkpoint(data, remote, remote.group);
        } else if (choice === "merge" && view.state === "conflict") {
          const {group} = mergePlan(data.link.base, data.local, remote.group, choices);
          if (!group) throw new Error("충돌한 항목에서 사용할 값을 선택하세요.");
          // Save the user's resolution with its reviewed baseline first. If sending fails,
          // ordinary reconciliation can publish this draft or accept a write that reached the server.
          await checkpoint(data, remote, group);
          if (equal(group, remote.group)) return;
          try {
            guard();
            const saved = await sync.commitUpload(data.link.target, token, group, {mode:"replace", version:remote.version});
            if (!saved.ok) throw new Error(stale);
            guard();
            await checkpoint(data, {version:saved.version, group}, group);
          } catch {
            throw new Error("합친 내용은 기기에 저장했습니다. 서버 반영 상태를 다시 비교하세요.");
          }
        } else if (choice === "publish") {
          const saved = await sync.commitUpload(data.link.target, token, data.local, {mode:"replace", version:remote.version});
          if (!saved.ok) throw new Error(stale);
          await checkpoint(data, {version:saved.version, group:data.local}, null);
        } else {
          throw new Error(stale);
        }
      });
    }
    return {list:linksFor, load, bind, inspect, choose};
  }
  const exported = {create, equal, mergePlan};
  if (node) module.exports = exported;
  else r.NaruGroupFollowStore = exported;
})(typeof globalThis !== "undefined" ? globalThis : this);
