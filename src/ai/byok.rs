//! DPAPI-encrypted storage and validation for Commercial BYOK API keys
//! (OpenAI, Anthropic, Gemini) and Local OpenAI-compatible endpoints.
//!
//! Security boundaries:
//! - Keys are stored strictly encrypted via `crate::ai::credentials` (Windows DPAPI)
//!   under `<ai_root>/byok/<provider.key()>.dpapi`.
//! - Commercial providers NEVER accept custom `base_url` overrides (pinned HTTPS endpoints only).
//! - LocalOpenAi strictly requires loopback endpoints validated by `validate_local_openai_endpoint`.
//! - Plaintext keys are zeroized on drop (`write_volatile` + `SeqCst` fence) and never logged,
//!   serialized into `/v1/state`, or placed into URLs.

use super::{AiEvent, AiModel, Cancel, Provider, Sink};
use crate::agent_rt::provider::local_openai::validate_local_openai_endpoint;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{compiler_fence, Ordering};
use std::sync::Mutex;
use std::time::Duration;

pub(crate) const OPENAI_MODELS_URL: &str = "https://api.openai.com/v1/models";
pub(crate) const ANTHROPIC_MODELS_URL: &str = "https://api.anthropic.com/v1/models";
pub(crate) const GEMINI_MODELS_URL: &str = "https://generativelanguage.googleapis.com/v1beta/models";
const ANTHROPIC_VERSION: &str = "2023-06-01";
const TEST_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_API_KEY_LEN: usize = 512;
const MAX_CUSTOM_MODELS: usize = 16;
const MAX_DISCOVERED_MODELS: usize = 32;
const MAX_TEST_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Serialize, Deserialize)]
pub struct ByokStoredConfig {
    pub api_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(default)]
    pub custom_models: Vec<String>,
    #[serde(default)]
    pub key_hint: String,
    #[serde(default)]
    pub verified: bool,
    #[serde(default)]
    pub config_version: u64,
}

impl Drop for ByokStoredConfig {
    fn drop(&mut self) {
        // SAFETY: api_key owns a mutable UTF-8 byte buffer that we zeroize before deallocation.
        unsafe {
            let bytes = self.api_key.as_mut_vec();
            for slot in bytes.iter_mut() {
                std::ptr::write_volatile(slot, 0);
            }
            compiler_fence(Ordering::SeqCst);
            bytes.clear();
        }
    }
}

impl std::fmt::Debug for ByokStoredConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ByokStoredConfig")
            .field("api_key", &"[redacted]")
            .field("base_url", &self.base_url)
            .field("custom_models", &self.custom_models)
            .field("key_hint", &self.key_hint)
            .field("verified", &self.verified)
            .field("config_version", &self.config_version)
            .finish()
    }
}

pub(crate) fn byok_dir(ai_root: &Path) -> PathBuf {
    ai_root.join("byok")
}

fn config_path(ai_root: &Path, provider: Provider) -> PathBuf {
    byok_dir(ai_root).join(format!("{}.dpapi", provider.key()))
}

pub(crate) fn load_config(
    ai_root: &Path,
    provider: Provider,
) -> Result<Option<ByokStoredConfig>, String> {
    if !provider.is_byok_or_local() {
        return Ok(None);
    }
    super::credentials::load(&config_path(ai_root, provider))
}

pub fn mask_key_hint(key: &str) -> String {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() >= 8 {
        let suffix: String = chars[chars.len() - 4..].iter().collect();
        format!("••••{suffix}")
    } else {
        "••••".to_string()
    }
}

pub fn validate_model_id(provider: Provider, raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 96 {
        return Err("모델 ID는 1~96자여야 합니다.".to_string());
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '?' | '#' | '%' | '\\'))
        || trimmed.contains("..")
    {
        return Err("모델 ID에 허용되지 않는 문자가 포함되어 있습니다.".to_string());
    }
    if provider == Provider::GeminiApi
        && !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err("Gemini 모델 ID는 영문·숫자와 '.', '_', '-'만 사용할 수 있습니다.".to_string());
    }
    Ok(trimmed.to_string())
}

fn validate_api_key_format(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.len() > MAX_API_KEY_LEN {
        return Err("API 키 길이가 허용 범위를 초과했습니다.".to_string());
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("API 키에 공백이나 제어 문자를 포함할 수 없습니다.".to_string());
    }
    Ok(trimmed.to_string())
}

fn clean_models(provider: Provider, raw_models: &[String]) -> Result<Vec<String>, String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for raw in raw_models {
        for part in raw.split([',', '\n', '\r']) {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            let validated = validate_model_id(provider, trimmed)?;
            if seen.insert(validated.clone()) {
                out.push(validated);
                if out.len() > MAX_CUSTOM_MODELS {
                    return Err(format!(
                        "사용자 지정 모델은 최대 {MAX_CUSTOM_MODELS}개까지 등록할 수 있습니다."
                    ));
                }
            }
        }
    }
    Ok(out)
}

pub(crate) fn curated_models(provider: Provider, custom_models: &[String]) -> Vec<AiModel> {
    let defaults: &[(&str, &str)] = match provider {
        Provider::OpenAiApi => &[
            ("gpt-5.4", "GPT-5.4"),
            ("gpt-5.4-mini", "GPT-5.4 Mini"),
            ("gpt-4.1", "GPT-4.1"),
            ("gpt-4.1-mini", "GPT-4.1 Mini"),
            ("o4-mini", "o4-mini"),
        ],
        Provider::AnthropicApi => &[
            ("claude-opus-4-6", "Claude Opus 4.6"),
            ("claude-sonnet-4-6", "Claude Sonnet 4.6"),
            ("claude-haiku-4-5", "Claude Haiku 4.5"),
        ],
        Provider::GeminiApi => &[
            ("gemini-2.5-pro", "Gemini 2.5 Pro"),
            ("gemini-2.5-flash", "Gemini 2.5 Flash"),
            ("gemini-2.5-flash-lite", "Gemini 2.5 Flash-Lite"),
        ],
        Provider::LocalOpenAi | Provider::OpenAiCodex | Provider::ClaudeCode => &[],
    };

    let mut seen = BTreeSet::new();
    let mut list = Vec::new();
    let make_model = |id: &str, name: &str| {
        let model = AiModel {
            id: id.to_string(),
            name: name.to_string(),
            ..AiModel::default()
        };
        if matches!(provider, Provider::OpenAiApi | Provider::OpenAiCodex) {
            model.with_options()
        } else {
            model
        }
    };

    for (id, name) in defaults {
        if seen.insert((*id).to_string()) {
            list.push(make_model(id, name));
        }
    }
    for custom in custom_models {
        if let Ok(valid) = validate_model_id(provider, custom) {
            if seen.insert(valid.clone()) {
                list.push(make_model(&valid, &valid));
            }
        }
    }
    list
}

pub(crate) fn save(
    ai_root: &Path,
    provider: Provider,
    api_key: String,
    base_url: Option<String>,
    models: Vec<String>,
    replace_models: bool,
) -> Result<ByokStoredConfig, String> {
    if !provider.is_byok_or_local() {
        return Err("구독 계정은 로그인으로 연결해 주세요.".to_string());
    }
    let dir = byok_dir(ai_root);
    std::fs::create_dir_all(&dir).map_err(|_| "API 키 저장 폴더를 만들지 못했습니다.".to_string())?;

    let existing = load_config(ai_root, provider)?;
    let normalized_url = match provider {
        Provider::OpenAiApi | Provider::AnthropicApi | Provider::GeminiApi => {
            if base_url
                .as_deref()
                .is_some_and(|u| !u.trim().is_empty())
            {
                return Err(
                    "상용 API 공급자는 고정 공식 엔드포인트만 지원하며 사용자 지정 URL을 허용하지 않습니다."
                        .to_string(),
                );
            }
            None
        }
        Provider::LocalOpenAi => {
            let raw_url = base_url
                .as_deref()
                .map(str::trim)
                .filter(|u| !u.is_empty())
                .or_else(|| existing.as_ref().and_then(|c| c.base_url.as_deref()))
                .ok_or_else(|| "로컬 LLM 루프백 주소(예: http://127.0.0.1:11434)를 입력해 주세요.".to_string())?;
            Some(validate_local_openai_endpoint(raw_url)?)
        }
        Provider::OpenAiCodex | Provider::ClaudeCode => unreachable!(),
    };

    let mut clean_key = validate_api_key_format(&api_key)?;
    if clean_key.is_empty() {
        if provider.is_commercial_byok() {
            if let Some(prev) = existing.as_ref().filter(|c| !c.api_key.is_empty()) {
                clean_key = prev.api_key.clone();
            } else {
                return Err("API 키를 입력해 주세요.".to_string());
            }
        } else if let Some(prev) = existing.as_ref().filter(|c| !c.api_key.is_empty()) {
            // Preserve existing optional bearer key if blank during model/URL update.
            clean_key = prev.api_key.clone();
        }
    }

    let mut clean_custom = clean_models(provider, &models)?;
    if clean_custom.is_empty() && !replace_models {
        if let Some(prev) = &existing {
            clean_custom = prev.custom_models.clone();
        }
    }
    if provider == Provider::LocalOpenAi && clean_custom.is_empty() {
        return Err("로컬 모델 이름(예: llama3.2)을 하나 이상 입력해 주세요.".to_string());
    }

    let hint = if clean_key.is_empty() {
        String::new()
    } else {
        mask_key_hint(&clean_key)
    };
    let config_version = existing.as_ref().map_or(1, |c| c.config_version.saturating_add(1));
    let stored = ByokStoredConfig {
        api_key: clean_key,
        base_url: normalized_url,
        custom_models: clean_custom,
        key_hint: hint,
        verified: false,
        config_version,
    };
    super::credentials::save(&config_path(ai_root, provider), &stored)?;
    Ok(stored)
}

pub(crate) fn disconnect(ai_root: &Path, provider: Provider) -> Result<(), String> {
    if !provider.is_byok_or_local() {
        return Ok(());
    }
    let path = config_path(ai_root, provider);
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err("저장된 API 키 설정을 삭제하지 못했습니다.".to_string()),
    }
}

pub(crate) fn publish_local_status(
    ai_root: &Path,
    provider: Provider,
    sink: &Sink,
    detail_override: Option<String>,
) {
    match load_config(ai_root, provider) {
        Ok(Some(cfg)) => {
            let connected = if provider == Provider::LocalOpenAi {
                cfg.base_url.is_some() && !cfg.custom_models.is_empty()
            } else {
                !cfg.api_key.is_empty()
            };
            let account = if !connected {
                None
            } else if provider == Provider::LocalOpenAi {
                cfg.base_url.clone()
            } else if !cfg.key_hint.is_empty() {
                Some(format!("API 키 ({})", cfg.key_hint))
            } else {
                Some("API 키 저장됨".to_string())
            };
            let detail = detail_override.unwrap_or_else(|| {
                if !connected {
                    "설정이 비어 있습니다.".to_string()
                } else if provider == Provider::LocalOpenAi {
                    if cfg.verified {
                        format!(
                            "연결 확인됨 · 로컬 루프백 서버 준비됨 ({}개 모델)",
                            cfg.custom_models.len()
                        )
                    } else {
                        format!(
                            "설정 저장됨 (미확인) · 로컬 모델 {}개",
                            cfg.custom_models.len()
                        )
                    }
                } else if cfg.verified {
                    "연결 확인됨 · Windows DPAPI로 암호화되어 저장되었습니다.".to_string()
                } else {
                    "설정 저장됨 (미확인) · Windows DPAPI로 암호화되어 저장되었습니다.".to_string()
                }
            });
            let models = if connected {
                curated_models(provider, &cfg.custom_models)
            } else {
                Vec::new()
            };
            let custom_models = cfg.custom_models.clone();
            let verified = connected && cfg.verified;
            sink(AiEvent::Status {
                provider,
                available: true,
                connected,
                account,
                detail,
            });
            sink(AiEvent::ByokMeta {
                provider,
                custom_models,
                testing: false,
                verified,
            });
            sink(AiEvent::Models { provider, models });
        }
        Ok(None) => {
            let detail = detail_override.unwrap_or_else(|| {
                if provider == Provider::LocalOpenAi {
                    "로컬 루프백 주소와 모델을 입력한 뒤 저장하세요.".to_string()
                } else {
                    "API 키가 설정되지 않았습니다.".to_string()
                }
            });
            sink(AiEvent::Status {
                provider,
                available: true,
                connected: false,
                account: None,
                detail,
            });
            sink(AiEvent::ByokMeta {
                provider,
                custom_models: Vec::new(),
                testing: false,
                verified: false,
            });
            sink(AiEvent::Models {
                provider,
                models: Vec::new(),
            });
        }
        Err(err) => {
            sink(AiEvent::Status {
                provider,
                available: true,
                connected: false,
                account: None,
                detail: err,
            });
            sink(AiEvent::ByokMeta {
                provider,
                custom_models: Vec::new(),
                testing: false,
                verified: false,
            });
            sink(AiEvent::Models {
                provider,
                models: Vec::new(),
            });
        }
    }
}

pub(crate) fn status(ai_root: &Path, provider: Provider, sink: &Sink) -> Result<(), String> {
    publish_local_status(ai_root, provider, sink, None);
    Ok(())
}

#[derive(Clone)]
struct TestedConfigSnapshot {
    api_key: String,
    base_url: Option<String>,
    config_version: u64,
}

impl Drop for TestedConfigSnapshot {
    fn drop(&mut self) {
        // SAFETY: api_key owns a mutable UTF-8 byte buffer that we zeroize before deallocation.
        unsafe {
            let bytes = self.api_key.as_mut_vec();
            for slot in bytes.iter_mut() {
                std::ptr::write_volatile(slot, 0);
            }
            compiler_fence(Ordering::SeqCst);
            bytes.clear();
        }
    }
}

fn validate_models_response(provider: Provider, body: &[u8]) -> Result<Vec<String>, String> {
    let json: serde_json::Value = serde_json::from_slice(body).map_err(|_| {
        "모델 목록 응답이 올바른 JSON 형식이 아닙니다. 서버 주소와 응답을 확인해 주세요."
            .to_string()
    })?;
    if !json.is_object() {
        return Err("모델 목록 응답이 올바른 JSON 객체가 아닙니다.".to_string());
    }
    match provider {
        Provider::OpenAiApi | Provider::AnthropicApi | Provider::LocalOpenAi => {
            let Some(items) = json.get("data").and_then(|v| v.as_array()) else {
                return Err(
                    "모델 목록 응답 형식이 올바르지 않습니다 (data 배열이 필요합니다)."
                        .to_string(),
                );
            };
            if items.is_empty() {
                return Err("모델 목록 응답에 사용 가능한 모델이 없습니다.".to_string());
            }
            let mut discovered = Vec::new();
            let mut seen = BTreeSet::new();
            for item in items {
                let Some(id) = item
                    .get("id")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                else {
                    return Err(
                        "모델 목록 응답의 모델 항목 형식이 올바르지 않습니다.".to_string(),
                    );
                };
                if provider == Provider::LocalOpenAi && discovered.len() < MAX_DISCOVERED_MODELS {
                    if let Ok(valid) = validate_model_id(provider, id) {
                        if seen.insert(valid.clone()) {
                            discovered.push(valid);
                        }
                    }
                }
            }
            if provider == Provider::LocalOpenAi && discovered.is_empty() {
                return Err("모델 목록 응답에 사용 가능한 모델이 없습니다.".to_string());
            }
            Ok(discovered)
        }
        Provider::GeminiApi => {
            let Some(items) = json.get("models").and_then(|v| v.as_array()) else {
                return Err(
                    "Gemini 모델 목록 응답 형식이 올바르지 않습니다 (models 배열이 필요합니다)."
                        .to_string(),
                );
            };
            if items.is_empty() {
                return Err("Gemini 모델 목록 응답에 사용 가능한 모델이 없습니다.".to_string());
            }
            for item in items {
                let has_name = item
                    .get("name")
                    .and_then(|v| v.as_str())
                    .is_some_and(|s| !s.trim().is_empty());
                if !has_name {
                    return Err(
                        "Gemini 모델 목록 응답의 모델 항목 형식이 올바르지 않습니다.".to_string(),
                    );
                }
            }
            Ok(Vec::new())
        }
        Provider::OpenAiCodex | Provider::ClaudeCode => {
            Err("구독 계정은 연결 테스트 대상이 아닙니다.".to_string())
        }
    }
}

fn with_auth_lock<T>(
    auth_lock: Option<&Mutex<()>>,
    f: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    if let Some(lock) = auth_lock {
        let _guard = lock.lock().map_err(|_| "인증 저장 잠금 오류".to_string())?;
        f()
    } else {
        f()
    }
}

fn commit_test_outcome(
    ai_root: &Path,
    provider: Provider,
    cancel: &Cancel,
    auth_lock: Option<&Mutex<()>>,
    tested: &TestedConfigSnapshot,
    verified: bool,
    discovered: &[String],
) -> Result<(), String> {
    with_auth_lock(auth_lock, || {
        cancel.check()?;
        let Some(mut fresh_cfg) = load_config(ai_root, provider)? else {
            return if verified {
                Err("연결 테스트 중 연결이 해제되어 결과를 저장하지 않았습니다.".to_string())
            } else {
                Ok(())
            };
        };
        if fresh_cfg.api_key != tested.api_key
            || fresh_cfg.base_url != tested.base_url
            || fresh_cfg.config_version != tested.config_version
        {
            return if verified {
                Err("연결 테스트 중 설정이 변경되어 이전 결과를 저장하지 않았습니다.".to_string())
            } else {
                Ok(())
            };
        }
        let mut changed = fresh_cfg.verified != verified;
        fresh_cfg.verified = verified;
        if verified && provider == Provider::LocalOpenAi && !discovered.is_empty() {
            let mut merged = BTreeSet::new();
            let mut merged_list = Vec::new();
            for existing_id in &fresh_cfg.custom_models {
                if let Ok(valid) = validate_model_id(provider, existing_id) {
                    if merged.insert(valid.clone()) {
                        merged_list.push(valid);
                    }
                }
            }
            for id in discovered {
                if merged.insert(id.clone()) && merged_list.len() < MAX_DISCOVERED_MODELS {
                    merged_list.push(id.clone());
                }
            }
            if !merged_list.is_empty() && merged_list != fresh_cfg.custom_models {
                fresh_cfg.custom_models = merged_list;
                changed = true;
            }
        }
        if changed {
            super::credentials::save(&config_path(ai_root, provider), &fresh_cfg)?;
        }
        Ok(())
    })
}

#[cfg(test)]
pub(crate) fn test_connection(
    ai_root: &Path,
    provider: Provider,
    cancel: &Cancel,
    sink: &Sink,
) -> Result<(), String> {
    test_connection_locked(ai_root, provider, cancel, sink, None, None)
}

#[cfg(test)]
pub(crate) fn test_connection_with_override(
    ai_root: &Path,
    provider: Provider,
    cancel: &Cancel,
    sink: &Sink,
    override_models_url: Option<&str>,
) -> Result<(), String> {
    test_connection_locked(ai_root, provider, cancel, sink, None, override_models_url)
}

pub(crate) fn test_connection_locked(
    ai_root: &Path,
    provider: Provider,
    cancel: &Cancel,
    sink: &Sink,
    auth_lock: Option<&Mutex<()>>,
    override_models_url: Option<&str>,
) -> Result<(), String> {
    cancel.check()?;
    let cfg = with_auth_lock(auth_lock, || {
        load_config(ai_root, provider)?
            .ok_or_else(|| "먼저 API 키 또는 로컬 서버 설정을 저장해 주세요.".to_string())
    })?;
    let tested = TestedConfigSnapshot {
        api_key: cfg.api_key.clone(),
        base_url: cfg.base_url.clone(),
        config_version: cfg.config_version,
    };
    let (target_url, auth_header) = match provider {
        Provider::OpenAiApi => {
            if cfg.api_key.is_empty() {
                return Err("저장된 OpenAI API 키가 없습니다.".to_string());
            }
            let url = override_models_url.unwrap_or(OPENAI_MODELS_URL).to_string();
            (url, Some(("authorization", format!("Bearer {}", cfg.api_key))))
        }
        Provider::AnthropicApi => {
            if cfg.api_key.is_empty() {
                return Err("저장된 Anthropic API 키가 없습니다.".to_string());
            }
            let url = override_models_url.unwrap_or(ANTHROPIC_MODELS_URL).to_string();
            (url, Some(("x-api-key", cfg.api_key.clone())))
        }
        Provider::GeminiApi => {
            if cfg.api_key.is_empty() {
                return Err("저장된 Gemini API 키가 없습니다.".to_string());
            }
            let url = override_models_url.unwrap_or(GEMINI_MODELS_URL).to_string();
            (url, Some(("x-goog-api-key", cfg.api_key.clone())))
        }
        Provider::LocalOpenAi => {
            let base = cfg
                .base_url
                .as_deref()
                .ok_or_else(|| "로컬 LLM 주소가 설정되지 않았습니다.".to_string())?;
            let valid_base = validate_local_openai_endpoint(base)?;
            let url = if let Some(u) = override_models_url {
                u.to_string()
            } else if valid_base.ends_with("/v1") {
                format!("{valid_base}/models")
            } else if valid_base.ends_with("/chat/completions") {
                format!("{}/models", valid_base.trim_end_matches("/chat/completions"))
            } else {
                format!("{valid_base}/v1/models")
            };
            let auth = (!cfg.api_key.is_empty()).then(|| ("authorization", format!("Bearer {}", cfg.api_key)));
            (url, auth)
        }
        Provider::OpenAiCodex | Provider::ClaudeCode => {
            return Err("구독 계정은 연결 테스트 대상이 아닙니다.".to_string());
        }
    };
    drop(cfg);

    let https_only = provider.is_commercial_byok() && override_models_url.is_none();
    let request_result: Result<Vec<String>, String> = super::http_run(cancel, TEST_TIMEOUT.as_secs(), async move {
        let client = reqwest::Client::builder()
            .https_only(https_only)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(TEST_TIMEOUT)
            .timeout(TEST_TIMEOUT)
            .build()
            .map_err(|_| "연결 테스트용 HTTP 클라이언트를 만들지 못했습니다.".to_string())?;
        let mut req = client.get(target_url).header("accept", "application/json");
        if provider == Provider::AnthropicApi {
            req = req.header("anthropic-version", ANTHROPIC_VERSION);
        }
        if let Some((name, value)) = auth_header {
            req = req.header(name, value);
        }
        let mut resp = req.send().await.map_err(|err| {
            if err.is_timeout() {
                "연결 테스트 응답 시간이 초과되었습니다.".to_string()
            } else {
                "엔드포인트에 연결하지 못했습니다. 주소와 네트워크 상태를 확인하세요.".to_string()
            }
        })?;
        let status = resp.status();
        if status.as_u16() == 401 || status.as_u16() == 403 {
            return Err(format!(
                "인증이 거부되었습니다 (HTTP {}). API 키를 확인해 주세요.",
                status.as_u16()
            ));
        }
        if status.as_u16() == 429 {
            return Err("요청 한도 초과(HTTP 429)입니다. 잠시 후 다시 테스트해 주세요.".to_string());
        }
        if !status.is_success() {
            return Err(format!("연결 테스트 실패 (HTTP {}).", status.as_u16()));
        }
        let mut body = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|_| "응답 본문을 읽지 못했습니다.".to_string())?
        {
            if body.len() + chunk.len() > MAX_TEST_RESPONSE_BYTES {
                return Err("모델 목록 응답이 너무 큽니다.".to_string());
            }
            body.extend_from_slice(&chunk);
        }
        validate_models_response(provider, &body)
    });

    let discovered = match request_result {
        Ok(discovered) => discovered,
        Err(err) => {
            if !cancel.cancelled() {
                let _ = commit_test_outcome(ai_root, provider, cancel, auth_lock, &tested, false, &[]);
            }
            return Err(err);
        }
    };

    cancel.check()?;
    commit_test_outcome(
        ai_root,
        provider,
        cancel,
        auth_lock,
        &tested,
        true,
        &discovered,
    )?;
    cancel.check()?;

    let discovered_note = if provider == Provider::LocalOpenAi {
        format!("연결 테스트 성공 · 로컬 모델 {}개 감지됨", discovered.len())
    } else {
        "연결 테스트 성공".to_string()
    };
    publish_local_status(ai_root, provider, sink, Some(discovered_note));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(windows)]
    use std::io::{Read, Write};
    #[cfg(windows)]
    use std::net::TcpListener;
    #[cfg(windows)]
    use std::sync::{Arc, Mutex};

    struct TestDir(PathBuf);
    impl TestDir {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("naru-byok-test-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[cfg(windows)]
    #[test]
    fn dpapi_roundtrip_and_debug_redaction() {
        let dir = TestDir::new();
        let saved = save(
            &dir.0,
            Provider::OpenAiApi,
            "sk-live-secret-value-123456".to_string(),
            None,
            vec!["gpt-5.4-custom".to_string()],
            false,
        )
        .unwrap();
        assert_eq!(saved.key_hint, "••••3456");
        let debug_str = format!("{saved:?}");
        assert!(!debug_str.contains("sk-live-secret-value-123456"));
        assert!(debug_str.contains("[redacted]"));

        let loaded = load_config(&dir.0, Provider::OpenAiApi).unwrap().unwrap();
        assert_eq!(loaded.api_key, "sk-live-secret-value-123456");
        assert_eq!(loaded.custom_models, vec!["gpt-5.4-custom".to_string()]);

        // Updating custom models with blank key preserves existing encrypted key.
        let updated = save(
            &dir.0,
            Provider::OpenAiApi,
            "".to_string(),
            None,
            vec!["o3".to_string()],
            false,
        )
        .unwrap();
        assert_eq!(updated.api_key, "sk-live-secret-value-123456");
        assert_eq!(updated.custom_models, vec!["o3".to_string()]);

        // replace_models: false preserves existing custom_models when empty; true clears them.
        let kept = save(
            &dir.0,
            Provider::OpenAiApi,
            "".to_string(),
            None,
            vec![],
            false,
        )
        .unwrap();
        assert_eq!(kept.custom_models, vec!["o3".to_string()]);

        let cleared = save(
            &dir.0,
            Provider::OpenAiApi,
            "".to_string(),
            None,
            vec![],
            true,
        )
        .unwrap();
        assert!(cleared.custom_models.is_empty());

        disconnect(&dir.0, Provider::OpenAiApi).unwrap();
        assert!(load_config(&dir.0, Provider::OpenAiApi).unwrap().is_none());
    }

    #[test]
    fn rejects_custom_base_url_for_commercial_and_non_loopback_for_local() {
        let dir = TestDir::new();
        for p in [Provider::OpenAiApi, Provider::AnthropicApi, Provider::GeminiApi] {
            let err = save(
                &dir.0,
                p,
                "sk-test-secret-1234".to_string(),
                Some("https://evil.example/v1".to_string()),
                vec![],
                false,
            )
            .unwrap_err();
            assert!(err.contains("고정 공식 엔드포인트"), "{p:?}: {err}");
        }

        let bad_local = save(
            &dir.0,
            Provider::LocalOpenAi,
            "".to_string(),
            Some("https://remote.example:11434".to_string()),
            vec!["llama3.2".to_string()],
            false,
        );
        assert!(bad_local.is_err());

        let bad_gemini_model = validate_model_id(Provider::GeminiApi, "gemini-2.5/../../evil");
        assert!(bad_gemini_model.is_err());
    }

    #[cfg(windows)]
    #[test]
    fn test_connection_verifies_headers_and_discovers_local_models() {
        let dir = TestDir::new();
        let events: Arc<Mutex<Vec<AiEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let sink_events = Arc::clone(&events);
        let sink: Sink = Arc::new(move |ev| sink_events.lock().unwrap().push(ev));
        let cancel = Cancel::default();

        // 1. Commercial Gemini: verifies x-goog-api-key header (not URL query)
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let h1 = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            assert!(req.to_ascii_lowercase().contains("x-goog-api-key: gm-secret-key-9876"));
            let body = r#"{"models":[{"name":"models/gemini-2.5-pro"}]}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(resp.as_bytes()).unwrap();
        });
        save(
            &dir.0,
            Provider::GeminiApi,
            "gm-secret-key-9876".to_string(),
            None,
            vec![],
            false,
        )
        .unwrap();
        test_connection_with_override(
            &dir.0,
            Provider::GeminiApi,
            &cancel,
            &sink,
            Some(&format!("http://{addr}/v1beta/models")),
        )
        .unwrap();
        h1.join().unwrap();

        // 2. LocalOpenAi: discovers returned /v1/models
        let listener2 = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr2 = listener2.local_addr().unwrap();
        let h2 = std::thread::spawn(move || {
            let (mut stream, _) = listener2.accept().unwrap();
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let body = r#"{"data":[{"id":"llama3.2"},{"id":"qwen2.5:14b"}]}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(resp.as_bytes()).unwrap();
        });
        let saved_local = save(
            &dir.0,
            Provider::LocalOpenAi,
            "".to_string(),
            Some(format!("http://{addr2}")),
            vec!["llama3.2".to_string()],
            false,
        )
        .unwrap();
        assert!(!saved_local.verified);
        test_connection(&dir.0, Provider::LocalOpenAi, &cancel, &sink).unwrap();
        h2.join().unwrap();

        let reloaded = load_config(&dir.0, Provider::LocalOpenAi).unwrap().unwrap();
        assert!(reloaded.verified);
        assert!(reloaded.custom_models.contains(&"qwen2.5:14b".to_string()));
        assert!(events.lock().unwrap().iter().any(|ev| matches!(
            ev,
            AiEvent::ByokMeta {
                provider: Provider::LocalOpenAi,
                testing: false,
                verified: true,
                ..
            }
        )));
    }

    #[cfg(windows)]
    #[test]
    fn test_connection_rejects_html_broken_json_and_missing_data_array_on_http_200() {
        let dir = TestDir::new();
        let events: Arc<Mutex<Vec<AiEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let sink_events = Arc::clone(&events);
        let sink: Sink = Arc::new(move |ev| sink_events.lock().unwrap().push(ev));
        let cancel = Cancel::default();

        let serve_once = |content_type: &'static str, body: &'static str| {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let handle = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                stream.write_all(resp.as_bytes()).unwrap();
            });
            (addr, handle)
        };

        // First establish a verified local-openai config, then verify invalid 200 responses fail & clear verified.
        let (ok_addr, ok_h) = serve_once("application/json", r#"{"data":[{"id":"llama3.2"}]}"#);
        save(
            &dir.0,
            Provider::LocalOpenAi,
            "".to_string(),
            Some(format!("http://{ok_addr}")),
            vec!["llama3.2".to_string()],
            false,
        )
        .unwrap();
        test_connection(&dir.0, Provider::LocalOpenAi, &cancel, &sink).unwrap();
        ok_h.join().unwrap();
        assert!(load_config(&dir.0, Provider::LocalOpenAi).unwrap().unwrap().verified);

        for (ct, bad_body) in [
            ("text/html", "<html><body>Captive Portal</body></html>"),
            ("application/json", "{not-json"),
            ("application/json", r#"{"object":"list"}"#),
            ("application/json", r#"{"data":"not-an-array"}"#),
            ("application/json", r#"{"data":[]}"#),
            ("application/json", r#"{"data":[{"id":"bad model id"}]}"#),
            ("application/json", r#"{"data":[{"missing_id":true}]}"#),
        ] {
            let (addr, h) = serve_once(ct, bad_body);
            let err = test_connection_with_override(
                &dir.0,
                Provider::LocalOpenAi,
                &cancel,
                &sink,
                Some(&format!("http://{addr}/v1/models")),
            )
            .unwrap_err();
            h.join().unwrap();
            assert!(!err.is_empty());
            assert!(
                !load_config(&dir.0, Provider::LocalOpenAi).unwrap().unwrap().verified,
                "failed test must clear verified flag for body: {bad_body}"
            );
        }

        // Commercial providers must also reject HTML captive-portal HTTP 200 and empty model lists.
        save(
            &dir.0,
            Provider::OpenAiApi,
            "sk-test-openai-key-1234".to_string(),
            None,
            vec![],
            false,
        )
        .unwrap();
        for (oa_ct, oa_body) in [
            ("text/html", "<html>login</html>"),
            ("application/json", r#"{"object":"list","data":[]}"#),
        ] {
            let (oa_addr, oa_h) = serve_once(oa_ct, oa_body);
            assert!(test_connection_with_override(
                &dir.0,
                Provider::OpenAiApi,
                &cancel,
                &sink,
                Some(&format!("http://{oa_addr}/v1/models")),
            )
            .is_err());
            oa_h.join().unwrap();
            assert!(!load_config(&dir.0, Provider::OpenAiApi).unwrap().unwrap().verified);
        }

        save(
            &dir.0,
            Provider::GeminiApi,
            "gm-test-key-1234".to_string(),
            None,
            vec![],
            false,
        )
        .unwrap();
        for gm_body in [
            r#"{"data":[{"id":"wrong-schema"}]}"#,
            r#"{"models":[]}"#,
        ] {
            let (gm_addr, gm_h) = serve_once("application/json", gm_body);
            assert!(test_connection_with_override(
                &dir.0,
                Provider::GeminiApi,
                &cancel,
                &sink,
                Some(&format!("http://{gm_addr}/v1beta/models")),
            )
            .is_err());
            gm_h.join().unwrap();
            assert!(!load_config(&dir.0, Provider::GeminiApi).unwrap().unwrap().verified);
        }
    }

    #[cfg(windows)]
    #[test]
    fn delayed_test_response_never_overwrites_disconnected_or_reconfigured_local_config() {
        let dir = TestDir::new();
        let sink: Sink = Arc::new(|_| {});
        let cancel = Cancel::default();

        // 1. Disconnect while HTTP test is waiting for response
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (req_tx, req_rx) = std::sync::mpsc::channel();
        let (resp_tx, resp_rx) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            req_tx.send(()).unwrap();
            resp_rx.recv().unwrap();
            let body = r#"{"data":[{"id":"stale-model"}]}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes());
        });

        save(
            &dir.0,
            Provider::LocalOpenAi,
            "".to_string(),
            Some(format!("http://{addr}")),
            vec!["old-model".to_string()],
            false,
        )
        .unwrap();
        let dir_path = dir.0.clone();
        let test_sink = Arc::clone(&sink);
        let test_cancel = Cancel::default();
        let test_thread = std::thread::spawn(move || {
            test_connection(&dir_path, Provider::LocalOpenAi, &test_cancel, &test_sink)
        });

        req_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        disconnect(&dir.0, Provider::LocalOpenAi).unwrap();
        resp_tx.send(()).unwrap();

        let res = test_thread.join().unwrap();
        server.join().unwrap();
        assert!(res.is_err());
        assert!(
            load_config(&dir.0, Provider::LocalOpenAi).unwrap().is_none(),
            "delayed HTTP 200 must never resurrect disconnected config"
        );

        // 2. Reconfigure while HTTP test is waiting for response
        let listener2 = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr2 = listener2.local_addr().unwrap();
        let (req_tx2, req_rx2) = std::sync::mpsc::channel();
        let (resp_tx2, resp_rx2) = std::sync::mpsc::channel();
        let server2 = std::thread::spawn(move || {
            let (mut stream, _) = listener2.accept().unwrap();
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            req_tx2.send(()).unwrap();
            resp_rx2.recv().unwrap();
            let body = r#"{"data":[{"id":"stale-discovered"}]}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes());
        });

        save(
            &dir.0,
            Provider::LocalOpenAi,
            "".to_string(),
            Some(format!("http://{addr2}")),
            vec!["old-model".to_string()],
            false,
        )
        .unwrap();
        let dir_path2 = dir.0.clone();
        let test_thread2 = std::thread::spawn(move || {
            test_connection(&dir_path2, Provider::LocalOpenAi, &cancel, &sink)
        });

        req_rx2.recv_timeout(Duration::from_secs(5)).unwrap();
        save(
            &dir.0,
            Provider::LocalOpenAi,
            "".to_string(),
            Some("http://127.0.0.1:11435".to_string()),
            vec!["fresh-model".to_string()],
            true,
        )
        .unwrap();
        resp_tx2.send(()).unwrap();

        let res2 = test_thread2.join().unwrap();
        server2.join().unwrap();
        assert!(res2.is_err());
        let final_cfg = load_config(&dir.0, Provider::LocalOpenAi).unwrap().unwrap();
        assert_eq!(final_cfg.base_url.as_deref(), Some("http://127.0.0.1:11435"));
        assert_eq!(final_cfg.custom_models, vec!["fresh-model".to_string()]);
        assert!(!final_cfg.verified);
    }
}
