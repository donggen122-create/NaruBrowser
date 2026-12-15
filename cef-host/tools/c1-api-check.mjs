// C1 host API check (debug bundle, isolated profile, NARU_TEST_CHAT_FIXTURE).
// Runs fetch() inside the built-in extension's service worker over DevTools and
// prints one JSON line per step. When the worker is asleep the same fetch runs
// in an extension-origin tab showing manifest.json; no shell screen is involved.
//   node c1-api-check.mjs <port> echo      status, send, conversations, projects
//   node c1-api-check.mjs <port> slow      send + cancel
//   node c1-api-check.mjs <port> stream    send and follow every revision to the end
//   node c1-api-check.mjs <port> restart   state after a restart (conversation kept)
//   node c1-api-check.mjs <port> wait      one held /v1/state request (25 s)
//   node c1-api-check.mjs <port> limit     33 held requests: the 33rd gets 429
//   node c1-api-check.mjs <port> forbidden <page-url-substring>   fetch from a web page
const [port, mode, arg] = process.argv.slice(2);
const base = `http://127.0.0.1:${port}`;
const API = "https://naru-api.localhost";

function connect(url) {
  return new Promise((resolve, reject) => {
    const socket = new WebSocket(url);
    let next = 1;
    const pending = new Map();
    socket.onopen = () => resolve({
      send(method, params = {}) {
        const id = next++;
        socket.send(JSON.stringify({ id, method, params }));
        return new Promise((ok, fail) => pending.set(id, { ok, fail }));
      },
      close() { socket.close(); },
    });
    socket.onerror = () => reject(new Error(`cannot connect ${url}`));
    socket.onmessage = (event) => {
      const message = JSON.parse(event.data);
      const waiter = pending.get(message.id);
      if (!waiter) return;
      pending.delete(message.id);
      if (message.error) waiter.fail(new Error(JSON.stringify(message.error)));
      else waiter.ok(message.result);
    };
  });
}

async function target(match) {
  const list = await (await fetch(`${base}/json/list`)).json();
  const found = list.find((item) => item.url.includes(match));
  if (!found) throw new Error(`no target matching ${match}: ${list.map((t) => `${t.type}:${t.url}`).join(" | ")}`);
  return connect(found.webSocketDebuggerUrl);
}

// The service worker when it is running, otherwise an extension-origin document
// that is not one of the shell's screens (the manifest shown as a tab).
async function extensionContext() {
  const list = await (await fetch(`${base}/json/list`)).json();
  const origin = list.map((item) => /^chrome-extension:\/\/[a-p]{32}/.exec(item.url)?.[0]).find(Boolean)
    ?? "chrome-extension://gpeoaafiehpfjmacmkloaghjnndnfjok";
  if (list.some((item) => item.url.endsWith("/background.js"))) return target("/background.js");
  if (!list.some((item) => item.url.endsWith("/manifest.json"))) {
    await fetch(`${base}/json/new?${encodeURIComponent(`${origin}/manifest.json`)}`, { method: "PUT" });
    await new Promise((resolve) => setTimeout(resolve, 1500));
  }
  return target("/manifest.json");
}

async function evaluate(client, expression) {
  const result = await client.send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true });
  if (result.exceptionDetails) {
    return { exception: result.exceptionDetails.exception?.description ?? result.exceptionDetails.text };
  }
  return result.result.value;
}

// Runs in the page / worker: one request, answer as {status, ms, body}.
const call = `async (method, path, body) => {
  const started = performance.now();
  try {
    const response = await fetch(${JSON.stringify(API)} + path, { method, body, cache: "no-store" });
    const text = await response.text();
    let json; try { json = JSON.parse(text); } catch { json = text; }
    return { status: response.status, ms: Math.round(performance.now() - started), body: json };
  } catch (error) {
    return { failed: String(error), ms: Math.round(performance.now() - started) };
  }
}`;

function brief(state) {
  const ai = state.body?.ai;
  if (!ai) return state;
  return {
    status: state.status,
    ms: state.ms,
    revision: state.body.revision,
    provider: ai.provider,
    model: ai.model,
    providers: ai.providers.map((p) => `${p.provider}:${p.connected ? "connected" : "off"}`),
    models: ai.models.map((m) => m.id),
    running: ai.running,
    error: ai.error,
    messages: ai.messages.map((m) => `${m.role}/${m.status}/${m.text}`),
    active_id: ai.workspace.active_id,
    project_id: ai.workspace.project_id,
    projects: ai.workspace.projects.map((p) => p.name),
    conversations: ai.workspace.conversations.map((c) => `${c.title}${c.archived ? " (archived)" : ""}${c.project_id ? " [project]" : ""}`),
    agent: ai.agent,
    has_context: "context" in ai,
  };
}

async function main() {
  const out = (step, value) => console.log(JSON.stringify({ step, ...value }));
  if (mode === "forbidden") {
    const page = await target(arg);
    out("page GET /v1/state", await evaluate(page, `(${call})("GET", "/v1/state")`));
    out("page POST /v1/command", await evaluate(page, `(${call})("POST", "/v1/command", '{"type":"ai_status"}')`));
    page.close();
    return;
  }
  const worker = await extensionContext();
  const request = (method, path, body) =>
    evaluate(worker, `(${call})(${JSON.stringify(method)}, ${JSON.stringify(path)}, ${body === undefined ? "undefined" : JSON.stringify(body)})`);
  const command = (object) => request("POST", "/v1/command", JSON.stringify(object));
  const state = (since = 0) => request("GET", `/v1/state?since=${since}`);
  // Long-polls like a page until `done(ai)`; returns every revision seen.
  const follow = async (since, done) => {
    const seen = [];
    for (let i = 0; i < 200; i++) {
      const answer = await state(since);
      const ai = answer.body.ai;
      seen.push({ revision: answer.body.revision, running: ai.running, text: ai.messages.at(-1)?.text ?? "" });
      since = answer.body.revision;
      if (done(ai)) return { seen, last: answer };
    }
    throw new Error("state never arrived");
  };
  const connectedState = async () => {
    out("ai_status", await command({ type: "ai_status" }));
    const { last } = await follow(0, (ai) => ai.model === "fixture-echo" && ai.providers.every((p) => p.connected));
    out("state after ai_status", brief(last));
    return last.body.revision;
  };

  if (mode === "echo") {
    out("GET /v1/ping", await request("GET", "/v1/ping"));
    out("POST /v1/echo (removed)", await request("POST", "/v1/echo", "x"));
    out("not json", await request("POST", "/v1/command", "not json"));
    out("unknown type", await command({ type: "nope" }));
    out("unknown field", await command({ type: "ai_status", extra: 1 }));
    out("ai_read_page (not in C1)", await command({ type: "ai_read_page" }));
    out("65 KiB body", await request("POST", "/v1/command", JSON.stringify({ type: "ai_search_conversations", query: "a".repeat(65 * 1024) })));
    out("rejected: no account yet", await command({ type: "ai_send", provider: "openai-codex", model: "fixture-echo", prompt: "아직" }));
    let revision = await connectedState();
    out("ai_new_conversation", await command({ type: "ai_new_conversation", project_id: null }));
    const sent = await command({ type: "ai_send", provider: "openai-codex", model: "fixture-echo", prompt: "나루 C1 시험 공급자에게 보내는 긴 문장입니다" });
    out("ai_send", sent);
    const streamed = await follow(revision, (ai) => !ai.running && ai.messages.length === 2);
    out("stream", { revisions: streamed.seen });
    out("state after send", brief(streamed.last));
    const id = streamed.last.body.ai.workspace.active_id;
    out("ai_rename_conversation", await command({ type: "ai_rename_conversation", id, title: "이름 바꾼 대화" }));
    out("ai_create_project", await command({ type: "ai_create_project", name: "C1 프로젝트", instructions: "짧게 답한다" }));
    const project = (await state()).body.ai.workspace.projects[0].id;
    out("ai_assign_project", await command({ type: "ai_assign_project", id, project_id: project }));
    out("ai_assign_project (unknown project)", await command({ type: "ai_assign_project", id, project_id: "none" }));
    out("ai_search_conversations", await command({ type: "ai_search_conversations", query: "이름" }));
    out("state after edits", brief(await state()));
    out("ai_search_conversations (clear)", await command({ type: "ai_search_conversations", query: "" }));
    out("ai_connect (fixture refuses)", await command({ type: "ai_connect", provider: "openai-codex" }));
  } else if (mode === "slow") {
    const revision = await connectedState();
    out("ai_new_conversation", await command({ type: "ai_new_conversation", project_id: null }));
    out("ai_send", await command({ type: "ai_send", provider: "openai-codex", model: "fixture-echo", prompt: "가나다라마바사아자차카타파하".repeat(4) }));
    const partial = await follow(revision, (ai) => ai.running && (ai.messages.at(-1)?.text ?? "") !== "");
    out("first piece", brief(partial.last));
    out("ai_send while running", await command({ type: "ai_send", provider: "openai-codex", model: "fixture-echo", prompt: "또" }));
    out("ai_cancel", await command({ type: "ai_cancel" }));
    out("state after cancel", brief(await state()));
    await new Promise((resolve) => setTimeout(resolve, 1500));
    out("state 1.5 s later", brief(await state()));
  } else if (mode === "stream") {
    const revision = await connectedState();
    out("ai_send", await command({ type: "ai_send", provider: "openai-codex", model: "fixture-echo", prompt: "하나둘셋넷다섯여섯일곱여덟" }));
    const streamed = await follow(revision, (ai) => !ai.running && ai.messages.at(-1)?.status === "complete");
    out("stream", { revisions: streamed.seen });
  } else if (mode === "restart") {
    out("state after restart", brief(await state()));
    await connectedState();
  } else if (mode === "wait") {
    const now = await state();
    out("current", { revision: now.body.revision });
    const held = await state(now.body.revision);
    out("held request", { status: held.status, ms: held.ms, revision: held.body.revision });
    out("stale revision", await state(now.body.revision + 1000).then((a) => ({ status: a.status, ms: a.ms, revision: a.body.revision })));
  } else if (mode === "limit") {
    const revision = (await state()).body.revision;
    const answer = await evaluate(worker, `(async () => {
      const call = ${call};
      const controller = new AbortController();
      const held = [];
      for (let i = 0; i < 40; i++) {
        held.push(fetch(${JSON.stringify(API)} + "/v1/state?since=${revision}", { signal: controller.signal, cache: "no-store" })
          .then((r) => r.status, (e) => "aborted"));
      }
      await new Promise((resolve) => setTimeout(resolve, 1500));
      const early = await Promise.all(held.map((p) => Promise.race([p, Promise.resolve("held")])));
      controller.abort();
      const late = await Promise.all(held);
      await new Promise((resolve) => setTimeout(resolve, 500));
      const after = await call("GET", "/v1/state?since=0");
      const count = (list) => list.reduce((m, v) => (m[v] = (m[v] ?? 0) + 1, m), {});
      return { after_1500ms: count(early), after_abort: count(late), next_request: after.status };
    })()`);
    out("40 parallel waits", answer);
  } else {
    throw new Error(`unknown mode ${mode}`);
  }
  worker.close();
}

main().then(() => process.exit(0), (error) => { console.error(String(error)); process.exit(1); });
