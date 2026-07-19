//! `OpenAIFrontend` -- a [`Frontend`] backed by the OpenAI Chat Completions
//! API, and (via `OPENAI_BASE_URL`) any OpenAI-compatible proxy: local
//! servers, gateways, Azure OpenAI, etc. all speak the same request/response
//! shape, so one client covers all of them.
//!
//! A thin wrapper around [`GenericFrontend`] (see `generic.rs`) with this
//! provider's [`ProviderSpec`] baked in -- the actual request/response logic
//! lives there, shared with any other `ApiStyle::OpenAiCompatible` provider.

use super::generic::{ApiStyle, EffortWireShape, GenericFrontend, ProviderSpec};
use super::{Effort, Frontend, FrontendError, FrontendOutput, ModelInfo, SkeletonOutput};
use crate::hir::ModuleSkeleton;

const DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";
/// Configurable via `OPENAI_MODEL` -- OpenAI's model lineup moves faster
/// than this file does.
const DEFAULT_MODEL: &str = "gpt-4.1";

const OPENAI_SPEC: ProviderSpec = ProviderSpec {
    api_style: ApiStyle::OpenAiCompatible,
    base_url_env: Some("OPENAI_BASE_URL"),
    default_base_url: DEFAULT_BASE_URL,
    api_key_env: "OPENAI_API_KEY",
    model_env: "OPENAI_MODEL",
    default_model: DEFAULT_MODEL,
    effort_rules: &[],
    default_effort_shape: EffortWireShape::ReasoningEffortObject,
    missing_api_key_hint: "OPENAI_API_KEY is not set. Get an API key from \
         https://platform.openai.com/api-keys and set it, e.g. \
         `export OPENAI_API_KEY=sk-...` (for an OpenAI-compatible proxy, also set \
         OPENAI_BASE_URL)",
};

/// Known model(s) for `--list-models`. Live when `api_key` is given (a real
/// call to OpenAI's own `/v1/models`); falls back to a single hardcoded
/// default entry with no key, so `--list-models` still works with zero
/// configuration. Respects `OPENAI_BASE_URL`, same as an actual compile.
pub fn known_models(api_key: Option<&str>) -> Result<Vec<ModelInfo>, FrontendError> {
    let Some(api_key) = api_key else {
        return Ok(vec![default_model_info()]);
    };
    let base_url = OPENAI_SPEC
        .base_url_env
        .and_then(|var| std::env::var(var).ok())
        .unwrap_or_else(|| OPENAI_SPEC.default_base_url.to_string());
    let client = reqwest::blocking::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| FrontendError::Failed(format!("failed to build client: {e}")))?;
    let url = format!("{}/models", base_url.trim_end_matches('/'));
    let response = client.get(url).bearer_auth(api_key).send().map_err(|e| {
        FrontendError::Failed(format!("request to OpenAI models list failed: {}", e.without_url()))
    })?;
    let status = response.status().as_u16();
    let body_text = super::read_response_body(response, "list-models")?;
    parse_models_list(status, &body_text)
}

fn default_model_info() -> ModelInfo {
    ModelInfo {
        name: OPENAI_SPEC.default_model.to_string(),
        description: "Default OpenAI model used by naturalc's front end (no API key set -- \
                       pass --api-key or set OPENAI_API_KEY to list live models)"
            .to_string(),
    }
}

#[derive(serde::Deserialize)]
struct ListModelsResponse {
    #[serde(default)]
    data: Vec<OpenAiModel>,
}

#[derive(serde::Deserialize)]
struct OpenAiModel {
    id: String,
    #[serde(default)]
    owned_by: String,
}

/// Non-chat model families OpenAI's `/v1/models` also lists (embeddings,
/// audio, image, moderation) -- excluded by substring match on `id`, since
/// this endpoint has no field marking chat-completion capability. A known
/// heuristic, not a guarantee: a future model family this list doesn't
/// name could still slip through either way.
const NON_CHAT_ID_SUBSTRINGS: &[&str] =
    &["whisper", "tts", "dall-e", "embedding", "moderation", "davinci-002", "babbage-002"];

/// Parses OpenAI's `/v1/models` response into [`ModelInfo`]s -- pure, so
/// every shape (success, an API error, malformed JSON) is unit-testable
/// with canned text, no live network call.
fn parse_models_list(status: u16, body: &str) -> Result<Vec<ModelInfo>, FrontendError> {
    if status != 200 {
        let message = serde_json::from_str::<serde_json::Value>(body)
            .ok()
            .and_then(|v| v.get("error")?.get("message")?.as_str().map(str::to_string))
            .unwrap_or_else(|| body.to_string());
        return Err(FrontendError::Failed(format!(
            "OpenAI API error: {message} (HTTP {status})"
        )));
    }
    let parsed: ListModelsResponse = serde_json::from_str(body).map_err(|e| {
        FrontendError::Failed(format!("failed to parse OpenAI models list response: {e}"))
    })?;
    Ok(parsed
        .data
        .into_iter()
        .filter(|m| !NON_CHAT_ID_SUBSTRINGS.iter().any(|s| m.id.contains(s)))
        .map(|m| ModelInfo {
            name: m.id,
            description: format!("owned by {}", m.owned_by),
        })
        .collect())
}

#[derive(Debug)]
pub struct OpenAIFrontend(GenericFrontend);

impl OpenAIFrontend {
    /// Construct a client using `explicit_key` if given (from `--api-key`),
    /// otherwise `OPENAI_API_KEY` from the environment; `OPENAI_BASE_URL`
    /// comes from the environment; `explicit_model` (from `--model`) takes
    /// precedence over `OPENAI_MODEL` from the environment. `effort` (from
    /// `--effort`) is threaded into every request's `reasoning.effort`
    /// field if given.
    pub fn from_env(
        explicit_key: Option<String>,
        explicit_model: Option<String>,
        effort: Option<Effort>,
        verbose: bool,
    ) -> Result<Self, FrontendError> {
        GenericFrontend::from_env(&OPENAI_SPEC, explicit_key, explicit_model, effort, verbose).map(Self)
    }

    #[cfg(test)]
    fn from_config(
        api_key: Option<String>,
        base_url: Option<String>,
        model: Option<String>,
        effort: Option<Effort>,
    ) -> Result<Self, FrontendError> {
        GenericFrontend::from_config(&OPENAI_SPEC, api_key, base_url, model, effort, false).map(Self)
    }

    /// Dev/test hook: point at a different base URL (e.g. a local stub).
    #[cfg(test)]
    fn with_base_url(api_key: impl Into<String>, base_url: impl Into<String>) -> Self {
        Self(GenericFrontend::with_base_url(&OPENAI_SPEC, api_key, base_url))
    }
}

impl Frontend for OpenAIFrontend {
    fn compile_to_skeleton(&self, source: &str, file: &str) -> Result<SkeletonOutput, FrontendError> {
        self.0.compile_to_skeleton(source, file)
    }

    fn compile_to_hir(
        &self,
        source: &str,
        file: &str,
        other_skeletons: &[ModuleSkeleton],
    ) -> Result<FrontendOutput, FrontendError> {
        self.0.compile_to_hir(source, file, other_skeletons)
    }

    fn repair_skeleton(
        &self,
        source: &str,
        file: &str,
        prior_reply: &str,
        diagnostics: &[String],
    ) -> Result<SkeletonOutput, FrontendError> {
        self.0.repair_skeleton(source, file, prior_reply, diagnostics)
    }

    fn repair_hir(
        &self,
        source: &str,
        file: &str,
        other_skeletons: &[ModuleSkeleton],
        prior_reply: &str,
        diagnostics: &[String],
    ) -> Result<FrontendOutput, FrontendError> {
        self.0.repair_hir(source, file, other_skeletons, prior_reply, diagnostics)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_api_key_fails_fast_with_a_helpful_message() {
        let err =
            OpenAIFrontend::from_config(None, None, None, None).expect_err("no key should error");
        assert!(matches!(err, FrontendError::Failed(_)));
        assert!(err.to_string().contains("OPENAI_API_KEY"));
    }

    #[test]
    fn present_api_key_constructs_with_defaults() {
        let frontend = OpenAIFrontend::from_config(Some("sk-test".to_string()), None, None, None)
            .expect("a present key should construct a client");
        assert_eq!(frontend.0.base_url, DEFAULT_BASE_URL);
        assert_eq!(frontend.0.model, DEFAULT_MODEL);
        assert_eq!(frontend.0.effort, None);
    }

    #[test]
    fn base_url_and_model_overrides_are_honored() {
        let frontend = OpenAIFrontend::from_config(
            Some("sk-test".to_string()),
            Some("http://localhost:8080/v1".to_string()),
            Some("local-llama".to_string()),
            None,
        )
        .expect("should construct");
        assert_eq!(frontend.0.base_url, "http://localhost:8080/v1");
        assert_eq!(frontend.0.model, "local-llama");
    }

    #[test]
    fn effort_override_is_honored() {
        let frontend =
            OpenAIFrontend::from_config(Some("sk-test".to_string()), None, None, Some(Effort::Medium))
                .expect("should construct");
        assert_eq!(frontend.0.effort, Some(Effort::Medium));
    }

    #[test]
    fn known_models_falls_back_to_the_default_with_no_api_key() {
        let models = known_models(None).expect("fallback listing never fails");
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].name, DEFAULT_MODEL);
        assert!(!models[0].description.is_empty());
    }

    #[test]
    fn parse_models_list_excludes_non_chat_model_families() {
        let body = r#"{"data": [
            { "id": "gpt-4.1", "object": "model", "owned_by": "openai" },
            { "id": "whisper-1", "object": "model", "owned_by": "openai" },
            { "id": "text-embedding-3-small", "object": "model", "owned_by": "openai" },
            { "id": "o3-mini", "object": "model", "owned_by": "openai" }
        ]}"#;
        let models = parse_models_list(200, body).expect("should parse");
        let names: Vec<&str> = models.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, vec!["gpt-4.1", "o3-mini"]);
    }

    #[test]
    fn parse_models_list_surfaces_a_non_200_status_as_a_clear_error() {
        let body = r#"{"error": {"message": "Incorrect API key provided"}}"#;
        let err = parse_models_list(401, body).expect_err("should fail");
        let message = err.to_string();
        assert!(message.contains("Incorrect API key provided"));
        assert!(message.contains("401"));
    }

    #[test]
    fn with_base_url_is_injectable_for_tests() {
        let frontend = OpenAIFrontend::with_base_url("sk-test", "http://127.0.0.1:1");
        assert_eq!(frontend.0.base_url, "http://127.0.0.1:1");
    }
}
