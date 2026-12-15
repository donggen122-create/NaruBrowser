//! Isolated developer CLI REPL execution backed by CEF's 5-layer isolated RequestContext.
//!
//! Each `(profile_id, binding_id)` gets its own hidden CEF REPL context with no browser tabs,
//! no agent prelude, and no host bindings. Context isolation invariants (D-3) are enforced both
//! by static script policy preflight and by CEF's 5-layer sandboxed context (`cef-host/src/repl.rs`).

use super::{BrowserHost, OpError, TIMEOUT};
use crate::agent_rt::browser::engine::Endpoint;
use crate::profile_control::{
    check_d3_isolated_script_policy, ReplEvalReply, ReplResetReply,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MIN_REPL_TIMEOUT_MS: u64 = 1_000;
const MAX_REPL_TIMEOUT_MS: u64 = 120_000;
const MAX_CLI_REPL_BINDINGS: usize = 16;
const MAX_STDOUT_BYTES: usize = 2 * 1024 * 1024;
const HELPER_CDP_TIMEOUT: Duration = Duration::from_secs(5);
const DRAIN_FN_NAME: &str = "__naruCliReplDrain";
const TIMEOUT_MESSAGE: &str = "제한 시간 초과로 격리 REPL 컨텍스트를 종료하고 초기화했습니다.";

const CLI_REPL_BOOTSTRAP_JS: &str = r#"(() => {
  if (typeof globalThis.__naruCliReplDrain === 'function') return true;
  const state = { lines: [], bytes: 0, maxBytes: 2097152, truncated: false };
  const fmt = (value) => {
    if (typeof value === 'string') return value;
    if (value === undefined) return 'undefined';
    if (value === null) return 'null';
    if (typeof value === 'symbol' || typeof value === 'bigint' || typeof value === 'function') {
      return String(value);
    }
    try {
      const encoded = JSON.stringify(value);
      return encoded === undefined ? String(value) : encoded;
    } catch (_) {
      return String(value);
    }
  };
  const append = (args) => {
    if (state.truncated) return;
    const line = Array.from(args, fmt).join(' ');
    if (state.bytes + line.length + 1 > state.maxBytes) {
      const remain = Math.max(0, state.maxBytes - state.bytes);
      if (remain > 0) state.lines.push(line.slice(0, remain));
      state.truncated = true;
      state.bytes = state.maxBytes;
      return;
    }
    state.lines.push(line);
    state.bytes += line.length + 1;
  };
  for (const method of ['log', 'info', 'warn', 'error']) {
    console[method] = (...args) => append(args);
  }
  Object.defineProperty(globalThis, '__naruCliReplDrain', {
    value: () => {
      let out = state.lines.join('\n');
      if (state.truncated) out += '\n...[출력 2MiB 상한으로 잘림]';
      state.lines.length = 0;
      state.bytes = 0;
      state.truncated = false;
      return out;
    },
    enumerable: false,
    writable: false,
    configurable: false,
  });
  return true;
})()"#;

pub(crate) struct CliReplSlot {
    pub(crate) context_key: String,
    pub(crate) profile_id: String,
    /// Serializes evaluations on a single binding without blocking other bindings or shell core.
    run_lock: Mutex<()>,
    state: Mutex<CliReplSlotState>,
}

struct CliReplSlotState {
    ready: bool,
    last_used: Instant,
}

impl CliReplSlot {
    fn new(profile_id: &str, binding_id: &str) -> Self {
        Self {
            context_key: cli_repl_context_key(profile_id, binding_id),
            profile_id: profile_id.to_owned(),
            run_lock: Mutex::new(()),
            state: Mutex::new(CliReplSlotState {
                ready: false,
                last_used: Instant::now(),
            }),
        }
    }

    pub(crate) fn mark_gone(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.ready = false;
    }
}

fn cli_repl_context_key(profile_id: &str, binding_id: &str) -> String {
    format!("cli-repl:{profile_id}:{binding_id}")
}

fn valid_segment(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn truncate_stdout(mut stdout: String) -> String {
    if stdout.len() > MAX_STDOUT_BYTES {
        let mut cut = MAX_STDOUT_BYTES;
        while cut > 0 && !stdout.is_char_boundary(cut) {
            cut -= 1;
        }
        stdout.truncate(cut);
        stdout.push_str("\n...[출력 2MiB 상한으로 잘림]");
    }
    stdout
}

fn format_exception(details: &Value) -> String {
    if let Some(desc) = details
        .get("exception")
        .and_then(|e| e.get("description"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        return desc.to_owned();
    }
    if let Some(val) = details
        .get("exception")
        .and_then(|e| e.get("value"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        return val.to_owned();
    }
    details
        .get("text")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("REPL 스크립트 실행 중 예외가 발생했습니다.")
        .to_owned()
}

impl BrowserHost {
    pub(crate) fn mark_cli_repl_context_gone(&self, context_key: &str) {
        let slot = self
            .cli_repls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(context_key)
            .cloned();
        if let Some(slot) = slot {
            slot.mark_gone();
        }
    }

    pub fn close_all_cli_repls(&self) {
        let slots: Vec<Arc<CliReplSlot>> = {
            let mut map = self.cli_repls.lock().unwrap_or_else(|e| e.into_inner());
            map.drain().map(|(_, slot)| slot).collect()
        };
        if let Ok(engine) = self.engine() {
            for slot in slots {
                slot.mark_gone();
                engine.close_context(&slot.context_key);
            }
        }
    }

    fn acquire_cli_repl_slot(
        &self,
        profile_id: &str,
        binding_id: &str,
    ) -> (Arc<CliReplSlot>, Vec<String>) {
        let key = cli_repl_context_key(profile_id, binding_id);
        let mut evicted = Vec::new();
        let mut map = self.cli_repls.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = map.get(&key) {
            let mut state = existing.state.lock().unwrap_or_else(|e| e.into_inner());
            state.last_used = Instant::now();
            return (Arc::clone(existing), evicted);
        }
        while map.len() >= MAX_CLI_REPL_BINDINGS {
            let victim_key = map
                .iter()
                .filter_map(|(k, slot)| {
                    // Only evict idle slots so an in-flight evaluation is never disturbed.
                    let _idle = slot.run_lock.try_lock().ok()?;
                    let last = slot
                        .state
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .last_used;
                    Some((k.clone(), last))
                })
                .min_by_key(|(_, last)| *last)
                .map(|(k, _)| k);
            let Some(victim_key) = victim_key else {
                break;
            };
            if let Some(victim) = map.remove(&victim_key) {
                victim.mark_gone();
                evicted.push(victim.context_key.clone());
            }
        }
        let slot = Arc::new(CliReplSlot::new(profile_id, binding_id));
        map.insert(key, Arc::clone(&slot));
        (slot, evicted)
    }

    pub fn eval_isolated_repl(
        &self,
        profile_id: &str,
        binding_id: Option<&str>,
        fallback_binding_id: &str,
        script: &str,
        timeout_ms: u64,
        reset_context: bool,
    ) -> Result<ReplEvalReply, String> {
        let effective_profile = if valid_segment(profile_id) {
            profile_id.to_owned()
        } else {
            return Err("프로필 ID 형식이 올바르지 않습니다.".into());
        };
        let effective_binding = binding_id
            .filter(|id| !id.trim().is_empty())
            .unwrap_or(fallback_binding_id);
        let effective_binding = if valid_segment(effective_binding) {
            effective_binding.to_owned()
        } else {
            return Err("REPL 바인딩 ID 형식이 올바르지 않습니다.".into());
        };

        if let Err(policy_msg) = check_d3_isolated_script_policy(script) {
            return Ok(ReplEvalReply {
                ok: false,
                binding_id: effective_binding,
                profile_id: effective_profile,
                context_reset: false,
                stdout: String::new(),
                value: None,
                artifacts: Vec::new(),
                error: Some(policy_msg.to_owned()),
                timed_out: false,
            });
        }

        let clamped_timeout =
            Duration::from_millis(timeout_ms.clamp(MIN_REPL_TIMEOUT_MS, MAX_REPL_TIMEOUT_MS));
        let engine = self
            .engine()
            .map_err(|e| format!("브라우저 격리 REPL 엔진이 준비되지 않았습니다: {}", e.message))?;

        let (slot, evicted) = self.acquire_cli_repl_slot(&effective_profile, &effective_binding);
        for old_key in evicted {
            engine.close_context(&old_key);
        }

        let _run_guard = slot.run_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut did_reset = false;
        let needs_create = {
            let mut state = slot.state.lock().unwrap_or_else(|e| e.into_inner());
            state.last_used = Instant::now();
            if reset_context && state.ready {
                state.ready = false;
                did_reset = true;
                true
            } else {
                !state.ready
            }
        };

        if did_reset {
            engine.close_context(&slot.context_key);
        }

        let endpoint = Endpoint::Context(slot.context_key.clone());
        if needs_create {
            let key_for_create = slot.context_key.clone();
            self.ask(
                "create_context",
                self.options.context_timeout,
                None,
                |id| engine.create_context(id, &key_for_create),
            )
            .map_err(|e| format!("격리 REPL 컨텍스트를 만들지 못했습니다: {}", e.message))?;

            // Install isolated console capture helper once per fresh context.
            let boot = self.start(
                engine.as_ref(),
                &endpoint,
                None,
                "Runtime.evaluate",
                json!({
                    "expression": CLI_REPL_BOOTSTRAP_JS,
                    "returnByValue": true,
                }),
            );
            self.wait(boot, HELPER_CDP_TIMEOUT, None).map_err(|e| {
                engine.close_context(&slot.context_key);
                format!("격리 REPL 초기화를 완료하지 못했습니다: {}", e.message)
            })?;

            let mut state = slot.state.lock().unwrap_or_else(|e| e.into_inner());
            state.ready = true;
            state.last_used = Instant::now();
        } else {
            // Clear any leftover console lines before evaluating.
            let clear = self.start(
                engine.as_ref(),
                &endpoint,
                None,
                "Runtime.evaluate",
                json!({
                    "expression": format!(
                        "typeof globalThis.{DRAIN_FN_NAME} === 'function' ? globalThis.{DRAIN_FN_NAME}() : ''"
                    ),
                    "returnByValue": true,
                }),
            );
            if self.wait(clear, HELPER_CDP_TIMEOUT, None).is_err() {
                // Context may have vanished; recreate once cleanly.
                engine.close_context(&slot.context_key);
                let key_for_create = slot.context_key.clone();
                self.ask(
                    "create_context",
                    self.options.context_timeout,
                    None,
                    |id| engine.create_context(id, &key_for_create),
                )
                .map_err(|e| format!("격리 REPL 컨텍스트를 다시 만들지 못했습니다: {}", e.message))?;
                let boot = self.start(
                    engine.as_ref(),
                    &endpoint,
                    None,
                    "Runtime.evaluate",
                    json!({
                        "expression": CLI_REPL_BOOTSTRAP_JS,
                        "returnByValue": true,
                    }),
                );
                self.wait(boot, HELPER_CDP_TIMEOUT, None).map_err(|e| {
                    engine.close_context(&slot.context_key);
                    format!("격리 REPL 재초기화를 완료하지 못했습니다: {}", e.message)
                })?;
                did_reset = true;
                let mut state = slot.state.lock().unwrap_or_else(|e| e.into_inner());
                state.ready = true;
                state.last_used = Instant::now();
            }
        }

        let eval_sent = self.start(
            engine.as_ref(),
            &endpoint,
            None,
            "Runtime.evaluate",
            json!({
                "expression": script,
                "replMode": true,
                "awaitPromise": true,
                "returnByValue": false,
                "generatePreview": false,
            }),
        );

        let eval_result = match self.wait(eval_sent, clamped_timeout, None) {
            Ok(value) => value,
            Err(OpError { name, .. }) if name == TIMEOUT => {
                self.post(
                    engine.as_ref(),
                    &endpoint,
                    None,
                    "Runtime.terminateExecution",
                    json!({}),
                );
                engine.close_context(&slot.context_key);
                slot.mark_gone();
                return Ok(ReplEvalReply {
                    ok: false,
                    binding_id: effective_binding,
                    profile_id: effective_profile,
                    context_reset: true,
                    stdout: String::new(),
                    value: None,
                    artifacts: Vec::new(),
                    error: Some(TIMEOUT_MESSAGE.to_owned()),
                    timed_out: true,
                });
            }
            Err(error) => {
                engine.close_context(&slot.context_key);
                slot.mark_gone();
                return Err(format!("격리 REPL 실행 중 오류가 발생했습니다: {}", error.message));
            }
        };

        let stdout = self.drain_cli_repl_stdout(engine.as_ref(), &endpoint);
        let mut state = slot.state.lock().unwrap_or_else(|e| e.into_inner());
        state.last_used = Instant::now();
        drop(state);

        if let Some(details) = eval_result.get("exceptionDetails") {
            return Ok(ReplEvalReply {
                ok: false,
                binding_id: effective_binding,
                profile_id: effective_profile,
                context_reset: did_reset || reset_context,
                stdout,
                value: None,
                artifacts: Vec::new(),
                error: Some(format_exception(details)),
                timed_out: false,
            });
        }

        let extracted_value = self.extract_eval_value(engine.as_ref(), &endpoint, &eval_result);

        Ok(ReplEvalReply {
            ok: true,
            binding_id: effective_binding,
            profile_id: effective_profile,
            context_reset: did_reset || reset_context,
            stdout,
            value: extracted_value,
            artifacts: Vec::new(),
            error: None,
            timed_out: false,
        })
    }

    fn drain_cli_repl_stdout(
        &self,
        engine: &dyn super::engine::BrowserEngine,
        endpoint: &Endpoint,
    ) -> String {
        let sent = self.start(
            engine,
            endpoint,
            None,
            "Runtime.evaluate",
            json!({
                "expression": format!(
                    "typeof globalThis.{DRAIN_FN_NAME} === 'function' ? globalThis.{DRAIN_FN_NAME}() : ''"
                ),
                "returnByValue": true,
            }),
        );
        let raw = self
            .wait(sent, HELPER_CDP_TIMEOUT, None)
            .ok()
            .and_then(|v| {
                v.get("result")
                    .and_then(|r| r.get("value"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_default();
        truncate_stdout(raw)
    }

    fn extract_eval_value(
        &self,
        engine: &dyn super::engine::BrowserEngine,
        endpoint: &Endpoint,
        eval_result: &Value,
    ) -> Option<Value> {
        let remote = eval_result.get("result")?;
        let kind = remote.get("type").and_then(Value::as_str).unwrap_or("");
        if kind == "undefined" {
            return None;
        }
        if let Some(value) = remote.get("value") {
            return Some(value.clone());
        }
        if let Some(unserializable) = remote.get("unserializableValue").and_then(Value::as_str) {
            return Some(Value::String(unserializable.to_owned()));
        }
        let object_id = remote.get("objectId").and_then(Value::as_str)?;
        let serialize = self.start(
            engine,
            endpoint,
            None,
            "Runtime.callFunctionOn",
            json!({
                "objectId": object_id,
                "functionDeclaration": "function() { try { return JSON.stringify(this); } catch (_) { return null; } }",
                "returnByValue": true,
            }),
        );
        let json_text = self
            .wait(serialize, HELPER_CDP_TIMEOUT, None)
            .ok()
            .and_then(|v| {
                v.get("result")
                    .and_then(|r| r.get("value"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            });
        self.post(
            engine,
            endpoint,
            None,
            "Runtime.releaseObject",
            json!({ "objectId": object_id }),
        );
        json_text.and_then(|text| serde_json::from_str::<Value>(&text).ok())
    }

    pub fn reset_isolated_repl(
        &self,
        profile_id: &str,
        binding_id: Option<&str>,
    ) -> Result<ReplResetReply, String> {
        if !valid_segment(profile_id) {
            return Err("프로필 ID 형식이 올바르지 않습니다.".into());
        }
        if let Some(bid) = binding_id {
            if !valid_segment(bid) {
                return Err("REPL 바인딩 ID 형식이 올바르지 않습니다.".into());
            }
        }
        let targets: Vec<Arc<CliReplSlot>> = {
            let mut map = self.cli_repls.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(bid) = binding_id {
                let key = cli_repl_context_key(profile_id, bid);
                map.remove(&key).into_iter().collect()
            } else {
                let keys: Vec<String> = map
                    .iter()
                    .filter(|(_, slot)| slot.profile_id == profile_id)
                    .map(|(k, _)| k.clone())
                    .collect();
                keys.into_iter().filter_map(|k| map.remove(&k)).collect()
            }
        };
        let had_any = !targets.is_empty();
        if let Ok(engine) = self.engine() {
            for slot in targets {
                slot.mark_gone();
                engine.close_context(&slot.context_key);
            }
        }
        Ok(ReplResetReply {
            binding_id: binding_id.map(str::to_owned),
            profile_id: profile_id.to_owned(),
            context_reset: had_any || binding_id.is_some(),
        })
    }
}

pub(crate) fn new_cli_repl_map() -> Mutex<HashMap<String, Arc<CliReplSlot>>> {
    Mutex::new(HashMap::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_rt::browser::engine::{
        AttachedTabRead, BrowserEngine, EngineError, EngineEvent, EngineSink, PdfOutput, RequestId,
        Watch,
    };
    use crate::agent_rt::browser::BrowserOptions;
    use crate::agent_rt::clock::CancelToken;
    use std::sync::RwLock;

    struct ScriptedReplEngine {
        sink: RwLock<Option<Arc<dyn EngineSink>>>,
        created: Mutex<Vec<String>>,
        closed: Mutex<Vec<String>>,
        terminated: Mutex<Vec<String>>,
        hang_eval: bool,
    }

    impl ScriptedReplEngine {
        fn new(hang_eval: bool) -> Arc<Self> {
            Arc::new(Self {
                sink: RwLock::new(None),
                created: Mutex::new(Vec::new()),
                closed: Mutex::new(Vec::new()),
                terminated: Mutex::new(Vec::new()),
                hang_eval,
            })
        }

        fn emit(&self, event: EngineEvent) {
            if let Some(sink) = self.sink.read().unwrap().clone() {
                sink.send(event);
            }
        }
    }

    impl BrowserEngine for ScriptedReplEngine {
        fn attach(&self, sink: Arc<dyn EngineSink>) {
            *self.sink.write().unwrap() = Some(sink);
        }

        fn create_context(&self, id: RequestId, context: &str) {
            self.created.lock().unwrap().push(context.to_owned());
            self.emit(EngineEvent::Reply {
                id,
                result: Ok(json!({})),
            });
        }

        fn close_context(&self, context: &str) {
            self.closed.lock().unwrap().push(context.to_owned());
        }

        fn send(
            &self,
            id: RequestId,
            endpoint: &Endpoint,
            _session: Option<&str>,
            method: &str,
            params: Value,
        ) {
            match method {
                "Runtime.terminateExecution" => {
                    if let Endpoint::Context(ctx) = endpoint {
                        self.terminated.lock().unwrap().push(ctx.clone());
                    }
                    self.emit(EngineEvent::Reply {
                        id,
                        result: Ok(json!({})),
                    });
                }
                "Runtime.evaluate" => {
                    let expr = params["expression"].as_str().unwrap_or("");
                    if expr.contains(DRAIN_FN_NAME) {
                        let out = if expr.contains("Object.defineProperty") {
                            json!({"result": {"type": "boolean", "value": true}})
                        } else {
                            json!({"result": {"type": "string", "value": "hello from repl"}})
                        };
                        self.emit(EngineEvent::Reply { id, result: Ok(out) });
                        return;
                    }
                    if self.hang_eval {
                        // Deliberately never reply so timeout enforcement triggers.
                        return;
                    }
                    if expr == "throw new Error('boom')" {
                        self.emit(EngineEvent::Reply {
                            id,
                            result: Ok(json!({
                                "exceptionDetails": {
                                    "text": "Uncaught",
                                    "exception": {"description": "Error: boom"}
                                }
                            })),
                        });
                    } else {
                        self.emit(EngineEvent::Reply {
                            id,
                            result: Ok(json!({"result": {"type": "number", "value": 42}})),
                        });
                    }
                }
                _ => self.emit(EngineEvent::Reply {
                    id,
                    result: Err(EngineError::new("unsupported in test")),
                }),
            }
        }

        fn print_pdf(&self, id: RequestId, _: &str, _: Value, _: Arc<PdfOutput>) {
            self.emit(EngineEvent::Reply {
                id,
                result: Err(EngineError::new("unused")),
            });
        }
        fn list_tabs(&self, id: RequestId) {
            self.emit(EngineEvent::Reply {
                id,
                result: Ok(json!({"tabs": []})),
            });
        }
        fn read_attached_tab(
            &self,
            id: RequestId,
            _: &str,
            _: &str,
            _: Option<u64>,
            _: AttachedTabRead,
            _: &CancelToken,
        ) {
            self.emit(EngineEvent::Reply {
                id,
                result: Err(EngineError::new("unused")),
            });
        }
        fn open_tab(&self, id: RequestId, _: Option<&str>) {
            self.emit(EngineEvent::Reply {
                id,
                result: Err(EngineError::new("unused")),
            });
        }
        fn close_tab(&self, _: &str) {}
        fn watch_tab(&self, _: &str, _: Watch) {}
        fn decide_download(
            &self,
            _: &str,
            _: u64,
            _: u32,
            _: Option<crate::agent_rt::browser::download::DownloadFile>,
        ) {
        }
        fn group_tab(&self, id: RequestId, _: &str) {
            self.emit(EngineEvent::Reply {
                id,
                result: Ok(json!({})),
            });
        }
    }

    #[test]
    fn cli_repl_blocks_d3_forbidden_script_before_creating_context() {
        let host = BrowserHost::new(BrowserOptions::default());
        let engine = ScriptedReplEngine::new(false);
        host.attach_engine(engine.clone());

        let reply = host
            .eval_isolated_repl("default", Some("b1"), "fb", "fetch('https://x.test')", 5_000, false)
            .unwrap();
        assert!(!reply.ok);
        assert!(reply.error.as_deref().unwrap().contains("D-3"));
        assert!(engine.created.lock().unwrap().is_empty());
    }

    #[test]
    fn cli_repl_reuses_context_resets_on_request_and_captures_value_and_stdout() {
        let host = BrowserHost::new(BrowserOptions::default());
        let engine = ScriptedReplEngine::new(false);
        host.attach_engine(engine.clone());

        let r1 = host
            .eval_isolated_repl("default", Some("b1"), "fb", "1 + 41", 5_000, false)
            .unwrap();
        assert!(r1.ok);
        assert_eq!(r1.value, Some(json!(42)));
        assert_eq!(r1.stdout, "hello from repl");
        assert_eq!(engine.created.lock().unwrap().len(), 1);

        let r2 = host
            .eval_isolated_repl("default", Some("b1"), "fb", "1 + 41", 5_000, false)
            .unwrap();
        assert!(r2.ok);
        assert_eq!(engine.created.lock().unwrap().len(), 1);

        let r3 = host
            .eval_isolated_repl("default", Some("b1"), "fb", "1 + 41", 5_000, true)
            .unwrap();
        assert!(r3.ok);
        assert!(r3.context_reset);
        assert_eq!(engine.closed.lock().unwrap().len(), 1);
        assert_eq!(engine.created.lock().unwrap().len(), 2);

        let r_err = host
            .eval_isolated_repl("default", Some("b1"), "fb", "throw new Error('boom')", 5_000, false)
            .unwrap();
        assert!(!r_err.ok);
        assert_eq!(r_err.error.as_deref(), Some("Error: boom"));

        let reset = host.reset_isolated_repl("default", Some("b1")).unwrap();
        assert!(reset.context_reset);
        assert_eq!(engine.closed.lock().unwrap().len(), 2);
    }

    #[test]
    fn cli_repl_timeout_terminates_and_destroys_context() {
        let host = BrowserHost::new(BrowserOptions::default());
        let engine = ScriptedReplEngine::new(true);
        host.attach_engine(engine.clone());

        let reply = host
            .eval_isolated_repl("default", Some("hang"), "fb", "while(true){}", 1_000, false)
            .unwrap();
        assert!(!reply.ok);
        assert!(reply.timed_out);
        assert!(reply.context_reset);
        assert_eq!(engine.terminated.lock().unwrap().len(), 1);
        assert_eq!(engine.closed.lock().unwrap().len(), 1);
    }
}
