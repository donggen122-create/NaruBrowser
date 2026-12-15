// Follow selected server bookmarks by keeping the last agreed contents in this browser profile.
(function (root) {
  "use strict";

  const r = /** @type {any} */ (root);

  const KEY = "naru.bookmarkFollow.v1";
  const ID = /^[a-z0-9_-]{1,64}$/i;
  const LINK_ID = /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i;
  const STALE = "연결 대상이나 검토한 내용이 바뀌었습니다. 다시 확인하세요.";
  const STORAGE_READ = "이 프로필의 북마크 연결 기록을 읽지 못했습니다.";
  const STORAGE_WRITE = "이 프로필의 북마크 연결 기록을 저장하지 못했습니다.";
  const LOCAL_READ = "이 기기의 북마크를 읽거나 수정할 수 없습니다.";
  const PUBLISH_UNVERIFIED = "서버에 전송됐는지 확인하지 못했습니다. 서버 사본을 다시 확인하세요.";
  const noop = () => {};
  class FollowError extends Error {}

  function serverOf(value) {
    if (typeof value?.endpoint !== "string" || typeof value.account_id !== "string" || !ID.test(value.account_id)) return null;
    let address;
    try { address = new URL(value.endpoint); } catch { return null; }
    const loopback = address.hostname === "localhost" || address.hostname === "[::1]" || /^127(?:\.\d{1,3}){3}$/.test(address.hostname);
    if (address.protocol !== "https:" && !(address.protocol === "http:" && loopback)) return null;
    if (address.href !== address.origin + "/") return null;
    return { endpoint: address.origin, account_id: value.account_id };
  }

  function targetOf(value) {
    const server = serverOf(value);
    if (!server || typeof value.object_id !== "string" || !ID.test(value.object_id)) return null;
    return { ...server, object_id: value.object_id };
  }

  const sameServer = (left, right) => left.endpoint === right.endpoint && left.account_id === right.account_id;
  const sameTarget = (left, right) => sameServer(left, right) && left.object_id === right.object_id;
  const sameBookmark = (left, right) => !!left && !!right && left.title === right.title && left.url === right.url;
  const versionIsValid = (value) => Number.isSafeInteger(value) && value > 0;
  const localIdIsValid = (value) => typeof value === "string" && value.length > 0;

  function bookmarkOf(value) {
    if (typeof value?.title !== "string" || value.title.length > 512 ||
        typeof value.url !== "string" || value.url.length > 8192) return null;
    let address;
    try { address = new URL(value.url); } catch { return null; }
    if (!["http:", "https:"].includes(address.protocol) || address.username || address.password || address.href !== value.url) return null;
    return { title: value.title, url: value.url };
  }

  function remoteOf(value) {
    if (!versionIsValid(value?.version) || typeof value.deleted !== "boolean" || value.folder != null) return null;
    if (value.bookmark?.kind !== undefined && value.bookmark.kind !== "naru_bookmark_v1") return null;
    const bookmark = value.deleted ? null : bookmarkOf(value.bookmark);
    if (value.deleted ? value.bookmark !== null : !bookmark) return null;
    return { version: value.version, deleted: value.deleted, bookmark };
  }

  const sameRemote = (left, right) => !!left && !!right && left.version === right.version && left.deleted === right.deleted &&
    (left.deleted || sameBookmark(left.bookmark, right.bookmark));
  const usableRemote = (remote, link) => remote && (remote.version > link.version ||
    (remote.version === link.version && !remote.deleted && sameBookmark(remote.bookmark, link.base)));
  const hasLocalEdit = (view) => ["conflict", "local-edited"].includes(view?.state);
  /** @type {(state: string, link: any, local?: any, remote?: any) => { state: string, link: any, local: any, remote: any }} */
  const result = (state, link, local = null, remote = null) => ({ state, link, local, remote });

  function mergePlan(base, local, remote, choices = {}) {
    const fields = ["title", "url"], conflicts = [], candidate = {};
    for (const field of fields) {
      const mine = local[field], theirs = remote[field];
      let value;
      if (mine === theirs || base[field] === theirs) value = mine;
      else if (base[field] === mine) value = theirs;
      const valid = field === "title"
        ? typeof value === "string" && value.length <= 512 && !!value && value.trim() === value
        : !!bookmarkOf({title:"", url:value});
      if (!valid) {
        conflicts.push(field);
        if (choices[field] === "local") value = mine;
        else if (choices[field] === "remote") value = theirs;
        else continue;
      }
      candidate[field] = value;
    }
    const mark = bookmarkOf(candidate);
    return { conflicts, bookmark:mark?.title && mark.title === mark.title.trim() ? mark : null };
  }

  function storedLinks(raw) {
    if (raw === undefined) return [];
    if (!Array.isArray(raw)) throw new FollowError(STORAGE_READ);
    const linkIds = new Set(), localIds = new Set(), targets = new Set();
    return raw.map((entry) => {
      const target = targetOf(entry?.target);
      const base = bookmarkOf(entry?.base);
      const targetKey = target && JSON.stringify([target.endpoint, target.account_id, target.object_id]);
      if (!target || !base || !localIdIsValid(entry.localId) || !versionIsValid(entry.version) ||
          typeof entry.linkId !== "string" || !LINK_ID.test(entry.linkId) || linkIds.has(entry.linkId) ||
          localIds.has(entry.localId) || targets.has(targetKey)) throw new FollowError(STORAGE_READ);
      linkIds.add(entry.linkId);
      localIds.add(entry.localId);
      targets.add(targetKey);
      return { target, localId: entry.localId, version: entry.version, base, linkId: entry.linkId };
    });
  }

  function findLink(links, requested) {
    const target = targetOf(requested?.target);
    if (!target) return null;
    return links.find((link) => link.linkId === requested.linkId && link.localId === requested.localId &&
      sameTarget(link.target, target)) ?? null;
  }

  function create({ area, locks, bookmarks }) {
    const locked = (work) => locks.request(KEY, work);

    async function load() {
      let values;
      try { values = await area.get(KEY); } catch { throw new FollowError(STORAGE_READ); }
      if (!values || typeof values !== "object" || Array.isArray(values)) throw new FollowError(STORAGE_READ);
      return storedLinks(values[KEY]);
    }

    async function save(links) {
      try { await area.set({ [KEY]: links }); } catch { throw new FollowError(STORAGE_WRITE); }
    }

    async function localOf(id) {
      let nodes;
      try {
        nodes = await bookmarks.get(id);
      } catch (error) {
        if ((error?.message ?? error) === "Can't find bookmark for id.") return null;
        throw new FollowError(LOCAL_READ);
      }
      if (Array.isArray(nodes) && nodes.length === 0) return null;
      const node = nodes?.[0];
      if (!Array.isArray(nodes) || nodes.length !== 1 || node?.id !== id || node.unmodifiable ||
          typeof node.title !== "string" || typeof node.url !== "string") throw new FollowError(LOCAL_READ);
      return { title: node.title, url: node.url };
    }

    async function readRemote(target, read) {
      try { return remoteOf(await read({ ...target })); } catch { return null; }
    }

    async function applyBookmark(id, bookmark, patch = bookmark) {
      const message = "이 기기의 북마크를 업데이트했는지 확인하지 못했습니다.";
      let node;
      try { node = await bookmarks.update(id, { ...patch }); } catch { throw new FollowError(message); }
      if (node?.id !== id || !sameBookmark(node, bookmark)) throw new FollowError(message);
    }

    async function checkpoint(links, link, remote) {
      const next = { ...link, version: remote.version, base: remote.bookmark };
      await save(links.map((row) => row === link ? next : row));
      return next;
    }

    async function list(value) {
      const server = serverOf(value);
      if (!server) throw new FollowError("북마크 연결을 확인할 서버와 계정을 선택하세요.");
      return locked(async () => (await load()).filter((link) => sameServer(link.target, server)));
    }

    async function localStatus(requested, guard = noop) {
      return locked(async () => {
        guard();
        const links = await load();
        guard();
        const link = findLink(links, requested);
        if (!link) return result("unavailable", requested);
        let local;
        try { local = await localOf(link.localId); } catch {
          guard();
          return result("unavailable", link);
        }
        guard();
        const state = !local ? "local-missing" : sameBookmark(local, link.base) ? "current" : "local-edited";
        return result(state, link, local);
      });
    }

    async function unbound(candidates) {
      return locked(async () => {
        const linked = new Set((await load()).map((link) => link.localId));
        return candidates.filter(({ id }) => !linked.has(id));
      });
    }

    async function bind(value, localId, reviewed, read, guard = noop, replaceMissing = null) {
      const target = targetOf(value), expected = remoteOf(reviewed);
      if (!target || !localIdIsValid(localId) || !expected || expected.deleted) throw new FollowError(STALE);
      return locked(async () => {
        guard();
        const links = await load();
        guard();
        const existing = links.find((link) => sameTarget(link.target, target));
        if (replaceMissing) {
          const rm = /** @type {any} */ (replaceMissing);
          if (!existing || existing !== findLink(links, rm) || existing.version !== rm.version ||
              !sameBookmark(existing.base, rm.base) || !usableRemote(expected, existing)) throw new FollowError(STALE);
        } else if (existing) throw new FollowError("이 서버 북마크는 이미 연결되어 있습니다.");
        if (links.some((link) => link.localId === localId)) throw new FollowError("선택한 북마크는 이미 다른 서버 사본과 연결되어 있습니다.");
        const remote = await readRemote(target, read);
        guard();
        if (!remote || !sameRemote(remote, expected)) throw new FollowError(STALE);
        const local = await localOf(localId);
        guard();
        if (!sameBookmark(local, remote.bookmark)) throw new FollowError("선택한 북마크의 제목과 주소가 서버 사본과 같아야 합니다.");
        if (existing && await localOf(existing.localId)) throw new FollowError(STALE);
        guard();
        const link = { target, localId, version: remote.version, base: remote.bookmark, linkId: existing?.linkId ?? r.crypto.randomUUID() };
        await save(existing ? links.map((item) => item === existing ? link : item) : [...links, link]);
        return link;
      });
    }

    async function reconcile(requested, read, guard = noop) {
      return locked(async () => {
        guard();
        const links = await load();
        guard();
        const link = findLink(links, requested);
        if (!link) return result("unavailable", requested);
        const remote = await readRemote(link.target, read);
        guard();
        if (!remote || !usableRemote(remote, link)) return result("unavailable", link);

        let local;
        try { local = await localOf(link.localId); } catch {
          guard();
          return result("unavailable", link, null, remote);
        }
        guard();
        if (!local) return result("local-missing", link, null, remote);
        if (remote.deleted) return result("remote-deleted", link, local, remote);

        const remoteChanged = !sameBookmark(remote.bookmark, link.base);
        const localChanged = !sameBookmark(local, link.base);
        if (remoteChanged && !sameBookmark(local, remote.bookmark)) {
          if (localChanged) return result("conflict", link, local, remote);
          try { await applyBookmark(link.localId, remote.bookmark); } catch {
            return result("unavailable", link, local, remote);
          }
          local = remote.bookmark;
        }

        // Complete the checkpoint after updating even if the form changed while Chrome wrote.
        // A failed checkpoint can be recovered when the next check sees identical contents.
        let next = link;
        if (remote.version !== link.version) {
          try { next = await checkpoint(links, link, remote); } catch {
            return result("unavailable", link, local, remote);
          }
        }
        const state = remoteChanged ? "updated" : localChanged ? "local-edited" : "current";
        return result(state, next, local, remote);
      });
    }

    async function resolve(view, choice, read, guard = noop) {
      const expected = remoteOf(view?.remote);
      const localExpected = view?.local && { ...view.local };
      const isDelete = choice === "delete";
      const canUseServer = choice === "server" && hasLocalEdit(view) && expected && !expected.deleted;
      const canDelete = isDelete && view?.state === "remote-deleted" && expected?.deleted;
      if (!localExpected || !(canUseServer || canDelete)) throw new FollowError(STALE);

      return locked(async () => {
        const { links, link, remote } = await verifyReview(view.link, expected, localExpected, read, guard);
        guard();
        if (isDelete) {
          try { await bookmarks.remove(link.localId); } catch {
            throw new FollowError("이 기기의 북마크를 삭제했는지 확인하지 못했습니다.");
          }
          try { await save(links.filter((row) => row !== link)); } catch {
            throw new FollowError("이 기기의 북마크는 삭제했지만 연결 기록을 저장하지 못했습니다.");
          }
          return result("deleted", null, null, remote);
        }
        await applyBookmark(link.localId, remote.bookmark);
        const next = await checkpoint(links, link, remote);
        return result("updated", next, remote.bookmark, remote);
      });
    }

    async function verifyReview(requested, expected, localExpected, read, guard) {
      guard();
      const links = await load();
      guard();
      const link = findLink(links, requested);
      if (!link || link.version !== requested.version || !sameBookmark(link.base, requested.base)) throw new FollowError(STALE);
      const remote = await readRemote(link.target, read);
      guard();
      if (!remote || !usableRemote(remote, link) || !sameRemote(remote, expected)) throw new FollowError(STALE);
      const local = await localOf(link.localId);
      if (!sameBookmark(local, localExpected)) throw new FollowError(STALE);
      return { links, link, remote };
    }

    async function publish(view, read, write, guard = noop, choices) {
      const expected = remoteOf(view?.remote);
      const merging = choices !== undefined;
      if (!hasLocalEdit(view) || !expected || expected.deleted || (merging && view.state !== "conflict")) throw new FollowError(STALE);
      const desired = merging ? mergePlan(view.link.base, view.local, expected.bookmark, choices).bookmark : bookmarkOf(view.local);
      if (merging && !desired) throw new FollowError("합칠 제목과 주소에서 사용할 값을 확인하세요.");
      if (!desired || !desired.title || desired.title !== desired.title.trim()) {
        throw new FollowError("제목이 있고 앞뒤 공백이 없는 HTTP(S) 북마크만 서버에 보낼 수 있습니다.");
      }

      return locked(async () => {
        const { links, link, remote } = await verifyReview(view.link, expected, view.local, read, guard);
        const needsUpload = !sameBookmark(desired, remote.bookmark);
        if (!merging && (sameBookmark(desired, link.base) || !needsUpload)) throw new FollowError(STALE);
        if (needsUpload && !versionIsValid(remote.version + 1)) throw new FollowError(STALE);
        guard();
        if (merging) {
          // Native bookmark changes can race the profile lock. Only set fields selected to change.
          const patch = {};
          if (desired.title !== view.local.title) patch.title = desired.title;
          if (desired.url !== view.local.url) patch.url = desired.url;
          if (Object.keys(patch).length) await applyBookmark(link.localId, desired, patch);
          // Keep the native draft and the reviewed peer baseline if the versioned PUT fails.
          const baseline = await checkpoint(links, link, remote);
          const local = await localOf(link.localId);
          if (!needsUpload) {
            return result(!local ? "local-missing" : sameBookmark(local, desired) ? "merged" : "local-edited", baseline, local, remote);
          }
          guard();
          if (!sameBookmark(local, desired)) throw new FollowError(STALE);
        }
        let saved;
        try {
          saved = remoteOf(await write({ ...link.target }, remote.version, { ...desired }));
        } catch (error) {
          if (merging) throw new FollowError("합친 내용은 기기에 저장했습니다. 서버 사본을 다시 비교하세요.");
          throw new FollowError(error?.status === 409
            ? "전송 중에 서버 사본이 바뀌었습니다. 다시 확인하세요."
            : PUBLISH_UNVERIFIED);
        }
        if (!saved || saved.deleted || saved.version !== remote.version + 1 || !sameBookmark(saved.bookmark, desired)) {
          throw new FollowError(PUBLISH_UNVERIFIED);
        }

        // The successful PUT fixes the checkpoint to the bytes sent, even if the bookmark or form changed.
        const next = await checkpoint(links, link, saved);
        let local;
        try { local = await localOf(link.localId); } catch { return result("published", next, null, saved); }
        const state = !local ? "local-missing" : sameBookmark(local, saved.bookmark) ? (merging ? "merged" : "published") : "local-edited";
        return result(state, next, local, saved);
      });
    }

    async function unlink(requested, guard = noop) {
      return locked(async () => {
        guard();
        const links = await load();
        guard();
        const link = findLink(links, requested);
        if (!link) throw new FollowError(STALE);
        await save(links.filter((row) => row !== link));
      });
    }

    return { list, localStatus, unbound, bind, reconcile, resolve, publish, unlink };
  }

  const exported = { create, FollowError, mergePlan };
  if (typeof module === "object" && module.exports) module.exports = exported;
  else r.NaruBookmarkFollowStore = exported;
})(typeof globalThis !== "undefined" ? globalThis : this);
