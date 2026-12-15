// Receive changes only for grants enabled in this profile, using the existing linked-copy rules.
(function (root) {
  "use strict";

  const r = /** @type {any} */ (root);
  const node = typeof module === "object" && module.exports;
  const cloud = node ? require("./cloud-sync.js") : r.NaruCloudSync;
  const inbox = node ? require("./sync-changes.js") : r.NaruSyncChanges;
  const merkle = node ? require("./sync-merkle.js") : r.NaruSyncMerkle;
  const groups = node ? require("./saved-tab-groups.js") : r.NaruSavedTabGroups;
  const transfer = node ? require("./group-sync.js") : r.NaruGroupSync;
  const bookmarks = node ? require("./bookmark-follow-store.js") : r.NaruBookmarkFollowStore;
  const groupLinks = node ? require("./group-follow-store.js") : r.NaruGroupFollowStore;

  const ALARM = "naru-auto-sync";
  const PERIOD_MINUTES = 2;
  const CHANGED = "naru:auto-sync-changed";
  const CHECK_NOW = "naru:auto-sync-check-now";
  const STARTED = "naru.autoSync.started.v1";
  const SCHEDULE = "naru.autoSync.schedule.v1";
  const MAX_ACCOUNTS = 8;
  const MAX_OBJECTS = 4;
  const MAX_LINK_CHECKS = 12;
  const MAX_REVIEW_ITEMS = 24;
  const GRANT = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
  const REVIEW = new Set(["conflict", "remote-deleted", "local-missing", "unavailable"]);
  const NETWORK = "서버에 연결하지 못했습니다. 다음 자동 확인에서 다시 시도합니다.";
  const READ_FAILED = "자동으로 변경 내용을 확인하지 못했습니다.";
  const OLDER_COPY = "서버 사본이 변경 목록보다 오래됐습니다. 다음 자동 확인에서 다시 시도합니다.";
  const suffix = ({ endpoint, account_id }) => JSON.stringify([endpoint, account_id]);
  const accountLock = (server) => "naru.autoSync." + suffix(server);
  const resultKey = (server) => "naru.autoSync.result." + suffix(server);
  const progressKey = (server) => "naru.autoSync.progress.v1." + suffix(server);
  const noGuard = () => {};

  class AutoError extends Error {}

  function grantOf(item) {
    const server = cloud.serverOf(item);
    if (typeof item.grant_id !== "string" || !GRANT.test(item.grant_id) ||
        item.endpoint !== server.endpoint || item.account_id !== server.account_id) throw new AutoError(READ_FAILED);
    return { ...server, grant_id: item.grant_id };
  }

  function rotation(items, after, keyOf) {
    const ordered = [...items].sort((a, b) => keyOf(a) < keyOf(b) ? -1 : keyOf(a) > keyOf(b) ? 1 : 0);
    const start = ordered.findIndex((item) => keyOf(item) > after);
    return start > 0 ? [...ordered.slice(start), ...ordered.slice(0, start)] : ordered;
  }

  function install({ chrome, api, locks = r.navigator?.locks, ready, now = Date.now }) {
    const area = chrome.storage?.local, alarms = chrome.alarms;
    if (!area || !alarms || !locks || !r.crypto?.randomUUID || chrome.extension?.inIncognitoContext) return null;
    const marks = bookmarks.create({ area, locks, bookmarks: chrome.bookmarks });
    const command = (operation, fields) => api.command({ type: "naru_auto_sync", operation, ...fields });
    const groupStore = groupLinks.create({ area, locks, sync: {
      read: (target, job) => readObject(target, job, transfer.remoteOf),
    } });

    async function grants() {
      const res = await command("list");
      if (res?.ok !== true || !Array.isArray(res.accounts) || res.accounts.length > 128) throw new AutoError(READ_FAILED);
      const seen = new Set();
      return res.accounts.map((item) => {
        const grant = grantOf(item);
        const id = suffix(grant);
        if (seen.has(id)) throw new AutoError(READ_FAILED);
        seen.add(id);
        return grant;
      });
    }

    // The settings page takes this same lock before disabling or replacing the native grant.
    const withGrant = (grant, work) => locks.request(accountLock(grant), async () => {
      const current = await grants();
      if (!current.some((candidate) => suffix(candidate) === suffix(grant) && candidate.grant_id === grant.grant_id)) return null;
      return work();
    });

    function withGeneration(grant, generation, work) {
      if (generation === undefined) return work();
      const key = inbox.storageKey(grant);
      return locks.request(key, async () => {
        if ((await area.get(key))[key]?.generation !== generation) return null;
        return work();
      });
    }

    async function request(operation, fields) {
      let reply;
      try { reply = await command(operation, fields); } catch { throw new AutoError(NETWORK); }
      if (reply?.ok !== true || !Number.isInteger(reply.status)) throw new AutoError(NETWORK);
      return reply;
    }

    function statusError(status) {
      if (status === 401 || status === 403) return new AutoError("자동 수신에 쓰는 기기 인증을 확인하세요.");
      return new AutoError(status === 429 || status >= 500 ? NETWORK : READ_FAILED);
    }

    async function readPage(grant) {
      const key = inbox.storageKey(grant);
      return locks.request(key, async () => {
        const saved = (await area.get(key))[key];
        const previous = saved === undefined ? inbox.fresh(r.crypto.randomUUID()) : inbox.stored(saved);
        const prevHasMore = previous.hasMore === true || previous.has_more === true;
        const merkleTransport = merkle ? {
          root: () => request("merkle_root", grant),
          node: (prefix) => request("merkle_node", { ...grant, prefix }),
          leaves: (prefix) => request("merkle_leaves", { ...grant, prefix }),
        } : null;

        /** @type {any} */
        let diffResult = null;
        if (saved !== undefined && merkle && merkleTransport && !prevHasMore) {
          const cached = await merkle.load(area, grant, previous.generation);
          diffResult = await merkle.diff({
            transport: merkleTransport,
            cached,
            generation: previous.generation,
            maxRequests: 16,
          });
          if (diffResult.mode === "error") throw statusError(diffResult.status);
          if (diffResult.mode === "unchanged") {
            let next = previous;
            let shortcutError;
            try {
              const copy = await request("shortcut_change_metadata", grant);
              if (copy.status === 200) next = inbox.applyShortcutMetadata(next, copy.body);
              else if (copy.status !== 404) throw statusError(copy.status);
            } catch (error) {
              shortcutError = error instanceof AutoError || error instanceof cloud.SyncError ? error.message : READ_FAILED;
            }
            if (next.shortcuts !== previous.shortcuts) await area.set({ [key]: next });
            return { state: next, shortcutError };
          }
        }

        const reply = await request("changes", { ...grant, after: previous.cursor });
        if (reply.status === 400 && reply.body?.error === "cursor_ahead") {
          throw new AutoError("서버 변경 이력이 이 기기의 확인 위치보다 짧습니다. 변경 목록에서 조회 기록을 지운 뒤 다시 확인하세요.");
        }
        if (reply.status !== 200) throw statusError(reply.status);
        let next = inbox.applyPage(previous, reply.body);
        let shortcutError;
        try {
          const copy = await request("shortcut_change_metadata", grant);
          if (copy.status === 200) next = inbox.applyShortcutMetadata(next, copy.body);
          else if (copy.status !== 404) throw statusError(copy.status);
        } catch (error) {
          shortcutError = error instanceof AutoError || error instanceof cloud.SyncError ? error.message : READ_FAILED;
        }
        if (!saved || next.cursor !== previous.cursor || next.shortcuts !== previous.shortcuts || !!next.hasMore !== !!previous.hasMore) {
          await area.set({ [key]: next });
        }
        if (merkle && merkleTransport && reply.body.has_more === false && diffResult) {
          try {
            await merkle.commitAfterSync({
              area,
              server: grant,
              transport: merkleTransport,
              generation: next.generation,
              diffResult,
            });
          } catch {
            // Merkle cache persistence failure never rolls back a durable changes cursor.
          }
        }
        return { state: next, shortcutError };
      });
    }

    async function readObject(target, job, snapshotOf) {
      try {
        const reply = await request("object", { ...job.grant, object_id: target.object_id });
        if (reply.status !== 200 && reply.status !== 404) throw statusError(reply.status);
        const version = reply.body?.id === target.object_id ? reply.body.version : null;
        if ((reply.status === 404 && job.hasHint) ||
            (Number.isSafeInteger(version) && version < job.minVersion)) throw new AutoError(OLDER_COPY);
        if (reply.status === 404 || (reply.body?.deleted && reply.body.value != null)) {
          job.invalid = true;
          throw new AutoError(READ_FAILED);
        }
        let remote;
        try { remote = snapshotOf(reply.body, target.object_id); } catch { job.invalid = true; }
        if (!remote || (!remote.deleted && !remote.bookmark && !remote.group)) {
          job.invalid = true;
          throw new AutoError(READ_FAILED);
        }
        return remote;
      } catch (error) {
        if (!job.invalid) job.error = error.message;
        throw error;
      }
    }

    async function digest(kind, local) {
      if (!local) return null;
      const value = kind === "group" ? groups.contentKey(local) : JSON.stringify([local.title, local.url]);
      const hash = await r.crypto.subtle.digest("SHA-256", new TextEncoder().encode(value));
      return Array.from(new Uint8Array(hash), (byte) => byte.toString(16).padStart(2, "0")).join("");
    }

    async function prepare(grant, state) {
      const rows = new Map(state.rows.map((row) => [row.id, row]));
      const lists = await Promise.allSettled([marks.list(grant), groupStore.list(grant)]);
      const kinds = ["bookmark", "group"];
      const listed = new Set(kinds.filter((_, index) => lists[index].status === "fulfilled"));
      const items = kinds.flatMap((kind, index) => (/** @type {any} */ (lists[index]).value ?? []).map((link) => {
        const id = link.target.object_id;
        const hint = rows.get(id);
        return { kind, key: kind + ":" + id, link, hint };
      }));
      const key = progressKey(grant);
      const saved = (await area.get(key))[key];
      const resumable = saved?.grant_id === grant.grant_id && saved.generation === state.generation;
      return {
        items, listed, key, generation: state.generation,
        error: listed.size < kinds.length ? READ_FAILED : undefined,
        after: resumable && typeof saved.after === "string" ? saved.after : "",
        visited: resumable && saved.visited && typeof saved.visited === "object" ? saved.visited : {},
      };
    }

    const linkStamp = (link) => JSON.stringify([link.linkId ?? link.id, link.version]);
    const hintStamp = (hint) => JSON.stringify([hint?.version, hint?.kind, hint?.deleted]);
    const known = (item, prior) => prior?.link === linkStamp(item.link) &&
      (prior.hint === hintStamp(item.hint) || (item.hint?.kind === item.kind && !item.hint.deleted &&
         Number.isSafeInteger(prior.liveVersion) && item.hint.version <= prior.liveVersion));

    const hintAtBaseline = ({ kind, hint, link }) => hint?.version < link.version ||
      (hint?.version === link.version && !hint.deleted && hint.kind === kind);

    function bookmarkAtBaseline(item, prior) {
      if (item.kind !== "bookmark") return false;
      // An object read may already have found a newer version than the feed row.
      if (known(item, prior) && Number.isSafeInteger(prior.liveVersion)) return prior.liveVersion === item.link.version;
      return hintAtBaseline(item);
    }

    function candidates(progress, active, reviews, resolved) {
      for (const key of Object.keys(progress.visited)) {
        if (!active.has(key) && progress.listed.has(key.split(":", 1)[0])) delete progress.visited[key];
      }
      return progress.items.filter((item) => {
        const { key, hint, link, kind } = item;
        const prior = progress.visited[key];
        if (bookmarkAtBaseline(item, prior)) {
          if (prior?.link === linkStamp(link) && prior.state === "local-missing") reviews.add(key);
          return true;
        }
        if (kind !== "bookmark" && hintAtBaseline(item)) {
          resolved.add(key);
          return false;
        }
        if (hint && (hint.deleted || hint.kind !== kind)) {
          reviews.add(key);
          return false;
        }
        if (!known(item, prior)) return true;
        if (REVIEW.has(prior.state)) reviews.add(key);
        else resolved.add(key);
        return Object.hasOwn(prior, "digest");
      });
    }

    async function localFor(item) {
      const { link } = item;
      if (item.kind === "bookmark") return marks.localStatus(link);
      try { return await groupStore.load(link.key); } catch { return { link: null, local: null }; }
    }

    async function inspect(item, grant, progress, reviews) {
      const prior = progress.visited[item.key];
      if (bookmarkAtBaseline(item, prior)) {
        const current = await marks.localStatus(item.link);
        if (current.state === "unavailable" || current.link.version !== item.link.version) return { used: false };
        const missing = current.state === "local-missing";
        reviews.delete(item.key);
        if (missing) reviews.add(item.key);
        const checkpointChanged = !known(item, prior) || prior.state !== current.state || prior.liveVersion !== current.link.version;
        if (checkpointChanged) {
          progress.visited[item.key] = {
            link: linkStamp(current.link), hint: hintStamp(item.hint), state: current.state, liveVersion: current.link.version,
          };
        }
        return { used: false, resolved: !missing, checkpointChanged };
      }
      if (known(item, prior)) {
        const current = await localFor(item);
        if (current.link?.version === item.link.version && prior.digest === await digest(item.kind, current.local)) return { used: false };
      }
      const job = { grant, minVersion: Math.max(item.link.version, item.hint?.version ?? 0),
        hasHint: !!item.hint, invalid: false, error: null };
      let view;
      try {
        view = item.kind === "bookmark"
          ? await marks.reconcile(item.link, (target) => readObject(target, job, cloud.bookmarkSnapshotOf))
          : await groupStore.inspect(item.link, job, noGuard);
      } catch {
        view = { link: item.link, state: "unavailable" };
      }
      delete progress.visited[item.key];
      if (job.error) return { used: true, error: job.error };
      reviews.delete(item.key);
      if (REVIEW.has(view.state)) reviews.add(item.key);
      const watchLocal = view.state === "conflict" || view.state === "local-missing" ||
        (view.state === "unavailable" && view.remote && !view.local);
      if (view.state !== "unavailable" || job.invalid || watchLocal) {
        const checkpoint = { link: linkStamp(view.link), hint: hintStamp(item.hint), state: view.state };
        if (view.remote && !view.remote.deleted) checkpoint.liveVersion = view.remote.version;
        if (watchLocal) checkpoint.digest = await digest(item.kind, view.local);
        progress.visited[item.key] = checkpoint;
      }
      return { used: true, updated: view.state === "updated", resolved: !REVIEW.has(view.state) };
    }

    // Keep full passes in order while allowing settings changes between individual objects.
    const receive = (grant) => locks.request("naru.autoSync.receive." + suffix(grant), () => checkGrant(grant));

    async function checkGrant(grant) {
      let updated = 0, error, generation, progress;
      const reviews = new Set(), resolved = new Set(), active = new Set();
      try {
        progress = await withGrant(grant, async () => {
          const { state, shortcutError } = await readPage(grant);
          generation = state.generation;
          const prepared = await prepare(grant, state);
          if (shortcutError) prepared.error = shortcutError;
          return prepared;
        });
        if (!progress) return false;
        error = progress.error;
        for (const { key } of progress.items) active.add(key);
        const pending = rotation(candidates(progress, active, reviews, resolved), progress.after, (item) => item.key);
        let remaining = MAX_OBJECTS;
        for (const item of pending.slice(0, MAX_LINK_CHECKS)) {
          const summary = await withGrant(grant, () => withGeneration(grant, generation, async () => {
            const outcome = await inspect(item, grant, progress, reviews);
            if (outcome.used || outcome.checkpointChanged || progress.after !== item.key) {
              progress.after = item.key;
              await area.set({ [progress.key]: {
                grant_id: grant.grant_id, generation: progress.generation, after: progress.after, visited: progress.visited,
              } });
            }
            return outcome;
          }));
          if (!summary) return false;
          if (summary.updated) updated += 1;
          if (summary.resolved) resolved.add(item.key);
          if (summary.error) { error = summary.error; break; }
          if (summary.used && --remaining === 0) break;
        }
      } catch (failure) {
        error = failure instanceof AutoError || failure instanceof cloud.SyncError ? failure.message : READ_FAILED;
      }
      return await withGrant(grant, () => withGeneration(grant, generation, async () => {
        const key = resultKey(grant);
        const saved = (await area.get(key))[key];
        const previous = saved?.grant_id === grant.grant_id ? saved : null;
        const previousItems = Array.isArray(previous?.reviewItems) ? previous.reviewItems : [];
        const carried = previousItems.filter(({ kind, id }) => {
          const itemKey = kind + ":" + id;
          return !resolved.has(itemKey) && (active.has(itemKey) || !progress?.listed.has(kind));
        });
        const found = (progress?.items ?? []).filter(({ key }) => reviews.has(key)).map(({ kind, link }) => ({
          kind, id: link.target.object_id, title: kind === "bookmark" ? link.base.title : link.base.name,
        }));
        const merged = new Map((error ? [...carried, ...found] : [...found, ...carried])
          .map((item) => [item.kind + ":" + item.id, item]));
        const review = error && Number.isSafeInteger(previous?.review)
          ? Math.max(merged.size, previous.review - (previousItems.length - carried.length)) : merged.size;
        const checkedAt = now();
        const lastSuccessAt = error
          ? previous?.lastSuccessAt ?? (previous?.error ? undefined : previous?.checkedAt)
          : checkedAt;
        await area.set({ [key]: {
          grant_id: grant.grant_id, checkedAt, updated, review,
          reviewItems: [...merged.values()].slice(0, MAX_REVIEW_ITEMS),
          ...(Number.isFinite(lastSuccessAt) ? { lastSuccessAt } : {}),
          ...(error ? { error } : {}),
        } });
        return true;
      })) === true;
    }

    async function ensureAlarm() {
      if (!await alarms.get(ALARM)) await alarms.create(ALARM, { periodInMinutes: PERIOD_MINUTES });
    }

    async function run() {
      let enabled;
      try { enabled = await grants(); } catch (error) {
        await ensureAlarm();
        throw error;
      }
      if (!enabled.length) { await alarms.clear(ALARM); return; }
      await ensureAlarm();
      const after = (await area.get(SCHEDULE))[SCHEDULE];
      const selected = rotation(enabled, typeof after === "string" ? after : "", suffix).slice(0, MAX_ACCOUNTS);
      for (let i = 0; i < selected.length; i += 2) {
        const pair = selected.slice(i, i + 2);
        await Promise.allSettled(pair.map(receive));
        await area.set({ [SCHEDULE]: suffix(pair.at(-1)) });
      }
    }

    let running = null, again = false;
    function trigger(reconfigure = false) {
      if (running) {
        if (reconfigure) again = true;
        return running;
      }
      running = Promise.resolve(ready).then(async () => {
        let completed = false;
        do {
          again = false;
          try {
            await run();
            completed = true;
          } catch { /* The alarm will retry if the native list is temporarily unavailable. */ }
        } while (again);
        return completed;
      }).catch(() => {}).finally(() => { running = null; });
      return running;
    }

    // An extension worker can wake repeatedly in a single browser process. The
    // session marker survives those wakes even when CEF omits the startup event.
    const session = chrome.storage.session;
    let boot = null;
    function startup() {
      if (boot) return boot;
      let finished = false;
      boot = Promise.resolve(ready).then(async () => {
        if (session && (await session.get(STARTED))[STARTED] === true) {
          finished = true;
          return;
        }
        if (!await trigger()) return;
        if (session) await session.set({ [STARTED]: true });
        finished = true;
      }).catch(() => {}).finally(() => { if (!finished) boot = null; });
      return boot;
    }

    chrome.runtime.onStartup?.addListener(startup);
    chrome.runtime.onInstalled?.addListener(startup);
    alarms.onAlarm.addListener((alarm) => {
      if (alarm?.name === ALARM) return session && !boot ? startup() : trigger();
    });
    const settingsURL = chrome.runtime.getURL("cloud-sync.html");
    chrome.runtime.onMessage.addListener((msg, sender, respond) => {
      if ((msg?.type !== CHANGED && msg?.type !== CHECK_NOW) || sender?.id !== chrome.runtime.id ||
          sender.frameId !== 0 || sender.tab?.incognito !== false || !Number.isInteger(sender.tab.id) || sender.tab.id < 0 ||
          sender.url?.split("#", 1)[0] !== settingsURL) return false;
      if (msg.type === CHANGED) {
        trigger(true);
        respond({ ok: true });
        return false;
      }
      Promise.resolve(ready).then(() => receive(grantOf(msg))).then(
        (ok) => respond({ ok }),
        () => respond({ ok: false }),
      );
      return true;
    });
    if (session) startup();
    return { check: trigger, startup };
  }

  const exported = { install, ALARM, STARTED, accountLock, resultKey };
  if (node) module.exports = exported;
  else r.NaruAutoSync = exported;
})(typeof globalThis !== "undefined" ? globalThis : this);
