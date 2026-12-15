(function (root) {
  "use strict";
  const r = /** @type {any} */ (root);

  const commonJS = typeof module === "object" && module.exports;
  const bookmark = commonJS ? require("./bookmark-transfer.js") : r.NaruBookmarkTransfer;
  const history = commonJS ? require("./history-transfer.js") : r.NaruHistoryTransfer;
  const bookmarkReviews = new WeakMap();
  const bookmarkRuns = new WeakMap();
  const completedVisits = new WeakMap();

  function bookmarkPlan(tree, parsed, label, resume, reservedEmptyFolders) {
    return bookmark.plan(tree, parsed, {
      name: `가져온 북마크 (${label})`, skipExisting: true, skipRepeated: true, skipImportedEmptyFolders: true, resume,
      reservedEmptyFolders,
    });
  }

  async function prepareBookmarks(reply, bookmarksApi, label = reply?.label) {
    if (typeof label !== "string" || !label.trim()) throw new Error("북마크 프로필을 확인하지 못했습니다.");
    const parsed = bookmark.parseInstalledProfile(reply, reply?.kind, label);
    const plan = bookmarkPlan(await bookmarksApi.getTree(), parsed, label);
    const choices = [];
    const choiceByItem = new WeakMap();
    const previewEntries = [];
    function collect(items, path = []) {
      for (const item of items) {
        if (item.type === "folder" && item.children.length) {
          collect(item.children, [...path, item.title]);
          continue;
        }
        const choice = { key: `b${choices.length}`, title: item.title };
        if (path.length) choice.path = path.join(" / ");
        if (item.type === "bookmark") {
          choice.url = item.url;
          previewEntries.push({ title: item.title, url: item.url });
        }
        choices.push(choice);
        choiceByItem.set(item, choice);
      }
    }
    collect(plan.items);
    const prepared = {
      parsed, label, previewEntries, choices,
      bookmarks: plan.counts.bookmarks,
      folders: plan.items.length ? plan.counts.folders + 1 : 0,
      skipped: parsed.stats.skipped.duplicate + plan.existing + plan.repeated,
    };
    bookmarkReviews.set(prepared, { items: plan.items, choiceByItem, matchedEmptyFolders: plan.matchedEmptyFolders });
    return prepared;
  }

  function selectForImport(prepared, keys) {
    const chosen = new Set(keys);
    const review = bookmarkReviews.get(prepared);
    if (!review) {
      const entries = prepared.entries.filter((entry, index) => chosen.has(prepared.choices[index].key));
      const choices = prepared.choices.filter(choice => chosen.has(choice.key));
      return { ...prepared, entries, choices };
    }

    const choices = [];
    const previewEntries = [];
    let folders = 0;
    function select(items) {
      const kept = [];
      for (const item of items) {
        const choice = review.choiceByItem.get(item);
        if (!choice) {
          const children = select(item.children);
          if (children.length) {
            kept.push({ ...item, children });
            folders += 1;
          }
        } else if (chosen.has(choice.key)) {
          kept.push(item);
          choices.push(choice);
          if (item.type === "folder") folders += 1;
          else previewEntries.push({ title: item.title, url: item.url });
        }
      }
      return kept;
    }
    const items = select(review.items);
    const snapshot = {
      ...prepared, parsed: { ...prepared.parsed, items }, choices, previewEntries,
      bookmarks: previewEntries.length, folders: items.length ? folders + 1 : 0,
    };
    bookmarkReviews.set(snapshot, { ...review, items, selected: true });
    return snapshot;
  }

  async function applyBookmarks(prepared, bookmarksApi, locks) {
    return bookmark.withImportLock(locks, async () => {
      const review = bookmarkReviews.get(prepared);
      const selected = review?.selected;
      let resume = bookmarkRuns.get(prepared);
      if (!resume) {
        resume = { top: null, folders: new WeakMap() };
        if (selected) resume.writtenEmptyFolders = new Map();
        bookmarkRuns.set(prepared, resume);
      }
      const { parsed, label } = prepared;
      // Existing empty folders matched to items omitted during review still occupy those slots.
      const reserved = selected ? review.matchedEmptyFolders : null;
      const plan = bookmarkPlan(await bookmarksApi.getTree(), parsed, label, resume, reserved);
      const skipped = (selected ? prepared.skipped : parsed.stats.skipped.duplicate) + plan.existing + plan.repeated;
      if (!plan.items.length) return { added: 0, folders: 0, skipped };
      try {
        const written = await bookmark.applyPlan(bookmarksApi, plan, resume);
        return { added: written.bookmarks, folders: written.folders, skipped };
      } catch (error) {
        if (error?.progress) {
          error.progress.added = error.progress.bookmarks;
          error.progress.skipped = skipped;
        }
        throw error;
      }
    });
  }

  function prepareHistory(reply) {
    if (!Array.isArray(reply?.rows)) throw new Error("방문 기록 목록을 읽지 못했습니다.");
    const { entries, stats } = history.parseRows(reply.rows);
    const { MAX_SELECT } = history.limits;
    const limited = entries.slice(0, MAX_SELECT);
    return {
      entries: limited,
      choices: limited.map((entry, index) => ({ ...entry, key: `h${index}` })),
      truncated: reply.truncated === true || stats.overLimit > 0 || entries.length > MAX_SELECT,
      skipped: stats.omitted + stats.invalid + stats.duplicates,
    };
  }

  async function applyHistory(prepared, historyApi, locks, progressCallback, shouldStop = () => false) {
    // Chromium records import time, so add oldest first to retain the original visit order.
    const result = await history.withImportLock(locks, async () => {
      let completed = completedVisits.get(prepared);
      if (!completed) {
        completed = new Set();
        completedVisits.set(prepared, completed);
      }
      const order = prepared.entries.filter(entry => !completed.has(entry.url)).sort((a, b) => a.ms - b.ms);
      const out = { added: 0, skipped: 0, failed: 0, remaining: order.length };
      for (const { url } of order) {
        if (shouldStop()) break;
        try {
          const status = await history.importVisit(historyApi, url);
          completed.add(url);
          if (status === "added") out.added += 1;
          else out.skipped += 1;
        } catch {
          out.failed += 1;
        }
        out.remaining -= 1;
        progressCallback?.(order.length - out.remaining, order.length);
      }
      return out;
    });
    if (!result) throw new Error("다른 방문 기록 가져오기가 진행 중입니다. 끝난 뒤 다시 시도해 주세요.");
    return result;
  }

  const PERMISSION_LABELS = Object.freeze({
    notifications: "알림",
    camera: "카메라",
    microphone: "마이크",
    geolocation: "위치",
    clipboard: "클립보드",
  });

  const DECISION_LABELS = Object.freeze({
    allow: "허용",
    block: "차단",
  });

  function preparePermissions(reply) {
    if (!Array.isArray(reply?.rules)) throw new Error("사이트 권한 목록을 읽지 못했습니다.");
    const entries = [];
    const choices = [];
    let alreadyExistsCount = 0;
    for (const raw of reply.rules) {
      const origin = typeof raw?.origin === "string" ? raw.origin.trim() : "";
      const permLabel = PERMISSION_LABELS[raw?.permission];
      const decisionLabel = DECISION_LABELS[raw?.decision];
      if (!origin || !permLabel || !decisionLabel) continue;
      const alreadyExists = raw?.already_exists === true;
      if (alreadyExists) alreadyExistsCount += 1;
      const key = `p${entries.length}`;
      const entry = {
        key,
        origin,
        permission: raw.permission,
        decision: raw.decision,
        alreadyExists,
      };
      entries.push(entry);
      choices.push({
        key,
        origin,
        permission: raw.permission,
        decision: raw.decision,
        title: `${permLabel} · ${decisionLabel}`,
        url: origin,
        path: alreadyExists ? "나루에 이미 설정된 규칙 (기존 유지)" : "",
      });
    }
    const stats = reply.stats && typeof reply.stats === "object" ? reply.stats : {};
    const enc = reply.encrypted_skipped && typeof reply.encrypted_skipped === "object" ? reply.encrypted_skipped : {};
    return {
      entries,
      choices,
      alreadyExistsCount,
      truncated: reply.truncated === true,
      stats: {
        skipped_invalid_origin: Number(stats.skipped_invalid_origin) || 0,
        skipped_unsupported_setting: Number(stats.skipped_unsupported_setting) || 0,
        skipped_non_whitelisted_types: Number(stats.skipped_non_whitelisted_types) || 0,
        skipped_scoped_or_expired: Number(stats.skipped_scoped_or_expired) || 0,
        skipped_over_limit: Number(stats.skipped_over_limit) || 0,
      },
      encryptedSkipped: {
        v20_count: Number(enc.v20_count) || 0,
        other_encrypted_count: Number(enc.other_encrypted_count) || 0,
        total_skipped: Number(enc.total_skipped) || 0,
        locked_stores: Number(enc.locked_stores) || 0,
        notice: typeof enc.notice === "string" ? enc.notice : null,
      },
    };
  }

  async function withPermissionsLock(locks, task) {
    if (!locks?.request) return task();
    return locks.request("naru-permissions-import", { ifAvailable: true }, async lock => {
      if (!lock) return null;
      return task();
    });
  }

  async function applyPermissions(prepared, profileId, requestFn, locks) {
    if (typeof profileId !== "string" || !profileId.trim()) {
      throw new Error("원본 프로필을 확인할 수 없습니다.");
    }
    if (typeof requestFn !== "function") {
      throw new Error("사이트 권한 적용 요청 함수를 찾지 못했습니다.");
    }
    const rules = (prepared?.entries || []).map(entry => ({
      origin: entry.origin,
      permission: entry.permission,
      decision: entry.decision,
    }));
    if (!rules.length) return { added: 0, skippedExisting: 0 };
    const result = await withPermissionsLock(locks, () =>
      requestFn({ op: "apply_permissions", profile: profileId, rules })
    );
    if (!result) throw new Error("다른 사이트 권한 가져오기가 진행 중입니다. 끝난 뒤 다시 시도해 주세요.");
    return {
      added: Number(result.added) || 0,
      skippedExisting: Number(result.skipped_existing) || 0,
    };
  }

  const api = {
    prepareBookmarks,
    applyBookmarks,
    prepareHistory,
    applyHistory,
    preparePermissions,
    applyPermissions,
    selectForImport,
  };
  if (commonJS) module.exports = api;
  else r.NaruBrowserImportActions = api;
})(typeof globalThis !== "undefined" ? globalThis : this);
