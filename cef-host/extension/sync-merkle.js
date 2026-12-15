// 16-way Merkle delta sync cache, BFS tree diff engine, and torn-read commit guard.
/** @param {any} root */
(function (root) {
  "use strict";

  const r = /** @type {any} */ (root);
  const nodeRequire = typeof require === "function" ? require : null;
  const node = typeof module === "object" && module.exports && nodeRequire;
  const cloud = node ? nodeRequire("./cloud-sync.js") : (r.NaruCloudSync || {});
  const SyncError = cloud.SyncError || Error;

  const MERKLE_DEPTH = 3;
  const MAX_CHILDREN = 16;
  const MAX_LEAVES = 512;
  const MAX_QUEUE = 256;
  const MAX_CACHED_NODES = 512;
  const MAX_CACHED_BUCKETS = 512;
  const PREFIX = "naru.syncMerkle.v1.";
  const INVALID_MERKLE = "서버의 변경 요약 정보를 확인하지 못했습니다. 다시 확인하세요.";

  const UUID_RE = /^[a-f0-9-]{36}$/i;
  const HASH_RE = /^[0-9a-f]{64}$/;
  const HEX_CHAR_RE = /^[0-9a-f]$/;
  const HEX_STR_RE = /^[0-9a-f]*$/;
  const ID_RE = /^[A-Za-z0-9_-]{1,64}$/;

  /** @param {unknown} value */
  const safeInt = (value) => typeof value === "number" && Number.isSafeInteger(value) && value >= 0;

  /** @param {unknown} value */
  function validNodePrefix(value) {
    return typeof value === "string" && value.length >= 0 && value.length < MERKLE_DEPTH && HEX_STR_RE.test(value);
  }

  /** @param {unknown} value */
  function validLeafPrefix(value) {
    return typeof value === "string" && value.length === MERKLE_DEPTH && HEX_STR_RE.test(value);
  }

  /**
   * @param {{ endpoint: string, account_id: string }} server
   * @returns {string}
   */
  function storageKey(server) {
    return PREFIX + JSON.stringify([server.endpoint, server.account_id]);
  }

  /**
   * Validates and normalizes a Merkle node view returned by the host projector.
   * Throws SyncError on any schema, prefix, hash, count, or child invariant violation.
   * @param {any} raw
   * @param {string} expectedPrefix
   */
  function validateNode(raw, expectedPrefix) {
    if (!validNodePrefix(expectedPrefix)) throw new SyncError(INVALID_MERKLE);
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) throw new SyncError(INVALID_MERKLE);
    if (raw.prefix !== expectedPrefix) throw new SyncError(INVALID_MERKLE);
    if (typeof raw.hash_hex !== "string" || !HASH_RE.test(raw.hash_hex)) throw new SyncError(INVALID_MERKLE);
    if (!safeInt(raw.item_count)) throw new SyncError(INVALID_MERKLE);
    if (!Array.isArray(raw.children) || raw.children.length > MAX_CHILDREN) throw new SyncError(INVALID_MERKLE);

    const seen = new Set();
    /** @type {Array<{ prefix: string, hash_hex: string, item_count: number }>} */
    const children = [];
    const expectedLen = expectedPrefix.length + 1;
    for (const child of raw.children) {
      if (!child || typeof child !== "object" || Array.isArray(child)) throw new SyncError(INVALID_MERKLE);
      if (typeof child.prefix !== "string" ||
          child.prefix.length !== expectedLen ||
          child.prefix.length > MERKLE_DEPTH ||
          !child.prefix.startsWith(expectedPrefix) ||
          !HEX_CHAR_RE.test(child.prefix.slice(-1)) ||
          seen.has(child.prefix)) {
        throw new SyncError(INVALID_MERKLE);
      }
      if (typeof child.hash_hex !== "string" || !HASH_RE.test(child.hash_hex) || !safeInt(child.item_count)) {
        throw new SyncError(INVALID_MERKLE);
      }
      seen.add(child.prefix);
      children.push({
        prefix: child.prefix,
        hash_hex: child.hash_hex,
        item_count: child.item_count,
      });
    }
    return {
      prefix: expectedPrefix,
      hash_hex: raw.hash_hex,
      item_count: raw.item_count,
      children,
    };
  }

  /**
   * Validates and normalizes a Merkle leaf list returned by the host projector (`{ prefix, leaves }`).
   * Throws SyncError on any schema, uniqueness, or hash invariant violation.
   * @param {any} raw
   * @param {string} expectedPrefix
   */
  function validateLeaves(raw, expectedPrefix) {
    if (!validLeafPrefix(expectedPrefix)) throw new SyncError(INVALID_MERKLE);
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) throw new SyncError(INVALID_MERKLE);
    if (raw.prefix !== expectedPrefix) throw new SyncError(INVALID_MERKLE);
    if (!Array.isArray(raw.leaves) || raw.leaves.length > MAX_LEAVES) throw new SyncError(INVALID_MERKLE);

    const seen = new Set();
    /** @type {Array<{ id: string, version: number, cursor: number, deleted: boolean, content_sha256: string }>} */
    const leaves = [];
    for (const leaf of raw.leaves) {
      if (!leaf || typeof leaf !== "object" || Array.isArray(leaf)) throw new SyncError(INVALID_MERKLE);
      if (typeof leaf.id !== "string" || !ID_RE.test(leaf.id) || seen.has(leaf.id)) throw new SyncError(INVALID_MERKLE);
      if (!safeInt(leaf.version) || !safeInt(leaf.cursor) || typeof leaf.deleted !== "boolean") {
        throw new SyncError(INVALID_MERKLE);
      }
      if (typeof leaf.content_sha256 !== "string") throw new SyncError(INVALID_MERKLE);
      const validHash = leaf.deleted
        ? (leaf.content_sha256 === "" || HASH_RE.test(leaf.content_sha256))
        : HASH_RE.test(leaf.content_sha256);
      if (!validHash) throw new SyncError(INVALID_MERKLE);
      seen.add(leaf.id);
      leaves.push({
        id: leaf.id,
        version: leaf.version,
        cursor: leaf.cursor,
        deleted: leaf.deleted,
        content_sha256: leaf.content_sha256,
      });
    }
    return leaves;
  }

  /**
   * Strictly validates a cached snapshot from storage. Returns null on any corruption or generation mismatch.
   * @param {any} raw
   * @param {string} [expectedGeneration]
   */
  function validateSnapshot(raw, expectedGeneration) {
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
    if (typeof raw.generation !== "string" || !UUID_RE.test(raw.generation)) return null;
    if (expectedGeneration !== undefined && raw.generation !== expectedGeneration) return null;
    if (typeof raw.rootHash !== "string" || !HASH_RE.test(raw.rootHash)) return null;
    if (!raw.nodes || typeof raw.nodes !== "object" || Array.isArray(raw.nodes)) return null;
    if (!raw.leaves || typeof raw.leaves !== "object" || Array.isArray(raw.leaves)) return null;

    const nodeEntries = Object.entries(raw.nodes);
    const leafEntries = Object.entries(raw.leaves);
    if (nodeEntries.length > MAX_CACHED_NODES || leafEntries.length > MAX_CACHED_BUCKETS) return null;

    /** @type {Record<string, any>} */
    const nodes = {};
    try {
      for (const [prefix, nodeValue] of nodeEntries) {
        if (!validNodePrefix(prefix)) return null;
        nodes[prefix] = validateNode(nodeValue, prefix);
      }
    } catch {
      return null;
    }

    if (!nodes[""] || nodes[""].hash_hex !== raw.rootHash) return null;

    /** @type {Record<string, any[]>} */
    const leaves = {};
    try {
      for (const [prefix, bucket] of leafEntries) {
        if (!validLeafPrefix(prefix)) return null;
        leaves[prefix] = validateLeaves({ prefix, leaves: bucket }, prefix);
      }
    } catch {
      return null;
    }

    return {
      generation: raw.generation,
      rootHash: raw.rootHash,
      nodes,
      leaves,
    };
  }

  /**
   * Builds a minimal root-only snapshot for initial bootstrap or post-fallback fast-path activation.
   * @param {string} generation
   * @param {any} rootNode
   */
  function minimalSnapshot(generation, rootNode) {
    if (typeof generation !== "string" || !UUID_RE.test(generation)) throw new SyncError(INVALID_MERKLE);
    const normalizedRoot = validateNode(rootNode, "");
    return {
      generation,
      rootHash: normalizedRoot.hash_hex,
      nodes: { "": normalizedRoot },
      leaves: {},
    };
  }

  /**
   * @param {any} area
   * @param {{ endpoint: string, account_id: string }} server
   * @param {string} [expectedGeneration]
   */
  async function load(area, server, expectedGeneration) {
    if (!area || typeof area.get !== "function") return null;
    const key = storageKey(server);
    let stored;
    try {
      stored = (await area.get(key))?.[key];
    } catch {
      return null;
    }
    return validateSnapshot(stored, expectedGeneration);
  }

  /**
   * @param {any} area
   * @param {{ endpoint: string, account_id: string }} server
   * @param {any} snapshot
   */
  async function save(area, server, snapshot) {
    const valid = validateSnapshot(snapshot);
    if (!valid) throw new SyncError(INVALID_MERKLE);
    await area.set({ [storageKey(server)]: valid });
  }

  /**
   * @param {any} area
   * @param {{ endpoint: string, account_id: string }} server
   */
  async function clear(area, server) {
    if (!area) return;
    const key = storageKey(server);
    if (typeof area.remove === "function") {
      await area.remove(key);
    } else if (typeof area.set === "function") {
      await area.set({ [key]: null });
    }
  }

  /**
   * Fetches and validates the remote Merkle root once (used for initial sync bootstrap).
   * @param {{ root: () => Promise<{ status: number, body: any }> }} transport
   * @returns {Promise<import("./types/naru-api.d.ts").MerkleBootstrapResult>}
   */
  async function bootstrapRoot(transport) {
    const reply = await transport.root();
    if (reply.status === 404) return { status: "unsupported", root: null };
    if (reply.status !== 200) return { status: "error", code: reply.status, root: null };
    return { status: "ok", root: validateNode(reply.body, "") };
  }

  /**
   * Removes cached nodes and leaves strictly under `prefix`, collecting removed leaf IDs.
   * @param {Record<string, any>} nextNodes
   * @param {Record<string, any[]>} nextLeaves
   * @param {string} prefix
   * @param {string[]} removedIds
   */
  function pruneSubtree(nextNodes, nextLeaves, prefix, removedIds) {
    for (const key of Object.keys(nextNodes)) {
      if (key === prefix || key.startsWith(prefix)) delete nextNodes[key];
    }
    for (const key of Object.keys(nextLeaves)) {
      if (key === prefix || key.startsWith(prefix)) {
        for (const leaf of nextLeaves[key]) removedIds.push(leaf.id);
        delete nextLeaves[key];
      }
    }
  }

  /**
   * Computes Merkle diff against a cached snapshot using bounded BFS over differing subtrees.
   * Never mutates storage; caller commits `nextCache` / `bootstrapCache` only after changes complete.
   * @param {{
   *   transport: {
   *     root: () => Promise<{ status: number, body: any }>,
   *     node: (prefix: string) => Promise<{ status: number, body: any }>,
   *     leaves: (prefix: string) => Promise<{ status: number, body: any }>,
   *   },
   *   cached: any,
   *   generation: string,
   *   maxRequests?: number,
   * }} options
   * @returns {Promise<import("./types/naru-api.d.ts").MerkleDiffResult>}
   */
  async function diff({ transport, cached, generation, maxRequests = 32 }) {
    if (typeof generation !== "string" || !UUID_RE.test(generation)) throw new SyncError(INVALID_MERKLE);
    const budget = safeInt(maxRequests) && maxRequests >= 1 ? maxRequests : 32;
    const validCached = cached ? validateSnapshot(cached, generation) : null;

    const rootReply = await transport.root();
    if (rootReply.status === 404) return { mode: "fallback", reason: "unsupported" };
    if (rootReply.status !== 200) return { mode: "error", status: rootReply.status };

    const remoteRoot = validateNode(rootReply.body, "");
    if (validCached && validCached.generation === generation && validCached.rootHash === remoteRoot.hash_hex) {
      return {
        mode: "unchanged",
        rootHash: remoteRoot.hash_hex,
        rootNode: remoteRoot,
        requestsUsed: 1,
      };
    }

    const bootstrapCache = minimalSnapshot(generation, remoteRoot);
    if (!validCached) {
      return {
        mode: "fallback",
        reason: "bootstrap",
        rootHash: remoteRoot.hash_hex,
        rootNode: remoteRoot,
        requestsUsed: 1,
        bootstrapCache,
      };
    }

    /** @type {Record<string, any>} */
    const nextNodes = { ...validCached.nodes, "": remoteRoot };
    /** @type {Record<string, any[]>} */
    const nextLeaves = { ...validCached.leaves };
    /** @type {string[]} */
    const changedIds = [];
    /** @type {string[]} */
    const removedIds = [];

    const visited = new Set([""]);
    /** @type {string[]} */
    const queue = [];
    let head = 0;

    /**
     * Enqueues differing children of `remoteNode`. Returns false if the queue cap is exceeded.
     * @param {{ prefix: string, hash_hex: string, item_count: number, children: Array<{ prefix: string, hash_hex: string, item_count: number }> }} remoteNode
     * @param {any} cachedNode
     */
    function enqueueDiffChildren(remoteNode, cachedNode) {
      const cachedMap = new Map(
        Array.isArray(cachedNode?.children)
          ? Array.from(cachedNode.children).map((/** @type {any} */ c) => [c.prefix, c.hash_hex])
          : []
      );
      const remotePrefixes = new Set(Array.from(remoteNode.children).map((c) => c.prefix));

      // Prune any previously cached child prefixes omitted by the remote node.
      for (const oldPrefix of cachedMap.keys()) {
        if (!remotePrefixes.has(oldPrefix)) {
          pruneSubtree(nextNodes, nextLeaves, oldPrefix, removedIds);
        }
      }

      for (const child of remoteNode.children) {
        if (!child.prefix.startsWith(remoteNode.prefix) ||
            child.prefix.length !== remoteNode.prefix.length + 1 ||
            child.prefix.length > MERKLE_DEPTH ||
            !HEX_CHAR_RE.test(child.prefix.slice(-1))) {
          throw new SyncError(INVALID_MERKLE);
        }
        if (cachedMap.has(child.prefix) && cachedMap.get(child.prefix) === child.hash_hex) {
          continue;
        }
        if (child.item_count === 0) {
          pruneSubtree(nextNodes, nextLeaves, child.prefix, removedIds);
          continue;
        }
        if (visited.has(child.prefix)) continue;
        if (queue.length - head >= MAX_QUEUE) return false;
        visited.add(child.prefix);
        queue.push(child.prefix);
      }
      return true;
    }

    if (!enqueueDiffChildren(remoteRoot, validCached.nodes[""])) {
      return {
        mode: "fallback",
        reason: "budget_exceeded",
        rootHash: remoteRoot.hash_hex,
        rootNode: remoteRoot,
        requestsUsed: 1,
        bootstrapCache,
      };
    }

    let requestsUsed = 1;
    while (head < queue.length) {
      const prefix = queue[head++];
      if (prefix.length > MERKLE_DEPTH) throw new SyncError(INVALID_MERKLE);
      if (requestsUsed >= budget) {
        return {
          mode: "fallback",
          reason: "budget_exceeded",
          rootHash: remoteRoot.hash_hex,
          rootNode: remoteRoot,
          requestsUsed,
          bootstrapCache,
        };
      }
      requestsUsed += 1;

      if (prefix.length < MERKLE_DEPTH) {
        const reply = await transport.node(prefix);
        if (reply.status === 404) return { mode: "fallback", reason: "unsupported" };
        if (reply.status !== 200) return { mode: "error", status: reply.status };
        const remoteNode = validateNode(reply.body, prefix);
        nextNodes[prefix] = remoteNode;
        if (!enqueueDiffChildren(remoteNode, validCached.nodes[prefix])) {
          return {
            mode: "fallback",
            reason: "budget_exceeded",
            rootHash: remoteRoot.hash_hex,
            rootNode: remoteRoot,
            requestsUsed,
            bootstrapCache,
          };
        }
      } else {
        const reply = await transport.leaves(prefix);
        if (reply.status === 404) return { mode: "fallback", reason: "unsupported" };
        if (reply.status !== 200) return { mode: "error", status: reply.status };
        const remoteLeaves = validateLeaves(reply.body, prefix);
        const prevLeaves = Array.isArray(validCached.leaves[prefix]) ? validCached.leaves[prefix] : [];
        const prevMap = new Map(prevLeaves.map((/** @type {any} */ leaf) => [leaf.id, leaf]));
        const remoteMap = new Map(remoteLeaves.map((leaf) => [leaf.id, leaf]));

        for (const leaf of remoteLeaves) {
          const prev = prevMap.get(leaf.id);
          if (!prev ||
              prev.version !== leaf.version ||
              prev.cursor !== leaf.cursor ||
              prev.deleted !== leaf.deleted ||
              prev.content_sha256 !== leaf.content_sha256) {
            changedIds.push(leaf.id);
          }
        }
        for (const prev of prevLeaves) {
          if (!remoteMap.has(prev.id)) {
            removedIds.push(prev.id);
          }
        }
        nextLeaves[prefix] = remoteLeaves;
      }
    }

    const boundedCache = (Object.keys(nextNodes).length <= MAX_CACHED_NODES &&
      Object.keys(nextLeaves).length <= MAX_CACHED_BUCKETS)
      ? {
        generation,
        rootHash: remoteRoot.hash_hex,
        nodes: nextNodes,
        leaves: nextLeaves,
      }
      : bootstrapCache;

    return {
      mode: "delta",
      rootHash: remoteRoot.hash_hex,
      rootNode: remoteRoot,
      changedIds,
      removedIds,
      requestsUsed,
      multiRoundTrip: requestsUsed > 1,
      nextCache: boundedCache,
    };
  }

  /**
   * Commits Merkle cache after a full changes feed sync (`has_more === false`).
   * For multi-round-trip delta results, re-verifies the remote root hash first to prevent
   * persisting torn reads when concurrent server mutations occurred during traversal.
   * @param {{
   *   area: any,
   *   server: { endpoint: string, account_id: string },
   *   transport: { root: () => Promise<{ status: number, body: any }> },
   *   generation: string,
   *   diffResult: any,
   * }} options
   */
  async function commitAfterSync({ area, server, transport, generation, diffResult }) {
    if (!diffResult) return { committed: false, reason: "none" };
    if (diffResult.mode === "fallback") {
      if (diffResult.bootstrapCache) {
        const snapshot = diffResult.bootstrapCache.generation === generation
          ? diffResult.bootstrapCache
          : minimalSnapshot(generation, diffResult.rootNode);
        await save(area, server, snapshot);
        return { committed: true, mode: "bootstrap" };
      }
      return { committed: false, reason: diffResult.reason || "fallback" };
    }
    if (diffResult.mode === "delta" && diffResult.nextCache) {
      if (diffResult.multiRoundTrip) {
        let confirmReply;
        try {
          confirmReply = await transport.root();
        } catch {
          await clear(area, server);
          return { committed: false, reason: "torn_read" };
        }
        if (confirmReply.status !== 200) {
          await clear(area, server);
          return { committed: false, reason: "torn_read" };
        }
        let confirmRoot;
        try {
          confirmRoot = validateNode(confirmReply.body, "");
        } catch {
          await clear(area, server);
          return { committed: false, reason: "torn_read" };
        }
        if (confirmRoot.hash_hex !== diffResult.rootHash) {
          // Concurrent write happened mid-sync: clear cache rather than storing a torn subtree
          // or a newer root hash that might sit ahead of the local changes cursor.
          await clear(area, server);
          return { committed: false, reason: "torn_read" };
        }
      }
      await save(area, server, diffResult.nextCache);
      return { committed: true, mode: "delta" };
    }
    return { committed: false, reason: "none" };
  }

  /** @type {import("./types/naru-api.d.ts").NaruSyncMerkleApi} */
  const exported = {
    MERKLE_DEPTH,
    MAX_CHILDREN,
    MAX_LEAVES,
    MAX_QUEUE,
    PREFIX,
    storageKey,
    validNodePrefix,
    validLeafPrefix,
    validateNode,
    validateLeaves,
    validateSnapshot,
    minimalSnapshot,
    bootstrapRoot,
    load,
    save,
    clear,
    diff,
    commitAfterSync,
  };

  if (node) module.exports = exported;
  else r.NaruSyncMerkle = exported;
})(typeof globalThis !== "undefined" ? globalThis : this);
