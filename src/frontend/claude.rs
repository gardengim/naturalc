//! `ClaudeFrontend` -- a [`Frontend`] backed by the real Claude API.
//!
//! A thin wrapper around [`GenericFrontend`] (see `generic.rs`) with this
//! provider's [`ProviderSpec`] baked in -- the actual request/response logic
//! lives there, shared with any other `ApiStyle::AnthropicCompatible`
//! provider.

use super::generic::{ApiStyle, EffortWireShape, GenericFrontend, ProviderSpec};
use super::{Effort, Frontend, FrontendError, FrontendOutput, ModelInfo, SkeletonOutput};
use crate::hir::ModuleSkeleton;

const API_URL: &str = "https://api.anthropic.com/v1/messages";
/// Configurable via `CLAUDE_MODEL` -- Claude's model lineup moves faster
/// than this file does.
const DEFAULT_MODEL: &str = "claude-opus-4-8";

const CLAUDE_SPEC: ProviderSpec = ProviderSpec {
    api_style: ApiStyle::AnthropicCompatible,
    base_url_env: None,
    default_base_url: API_URL,
    api_key_env: "ANTHROPIC_API_KEY",
    model_env: "CLAUDE_MODEL",
    default_model: DEFAULT_MODEL,
    // The 4.5 models reject adaptive thinking -- they take a `budget_tokens`
    // one instead. https://platform.claude.com/docs/en/build-with-claude/thinking/reference/configuration
    effort_rules: &[
        ("claude-opus-4-5", EffortWireShape::ThinkingBudgetTokens),
        ("claude-haiku-4-5", EffortWireShape::ThinkingBudgetTokens),
    ],
    default_effort_shape: EffortWireShape::OutputConfigEffort,
    missing_api_key_hint: "ANTHROPIC_API_KEY is not set. Get an API key from \
         https://console.anthropic.com/ and set it, e.g. \
         `export ANTHROPIC_API_KEY=sk-ant-...`",
};

const MODELS_URL: &str = "https://api.anthropic.com/v1/models";
const ANTHROPIC_VERSION: &str = "2023-06-01";

/// Known model(s) for `--list-models`. Live when `api_key` is given (a real
/// call to Anthropic's own Models API); falls back to a single hardcoded
/// default entry with no key, so `--list-models` still works with zero
/// configuration.
pub fn known_models(api_key: Option<&str>) -> Result<Vec<ModelInfo>, FrontendError> {
    let Some(api_key) = api_key else {
        return Ok(vec![default_model_info()]);
    };
    let client = reqwest::blocking::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| FrontendError::Failed(format!("failed to build client: {e}")))?;
    let response = client
        .get(MODELS_URL)
        .header("x-api-key", api_key)
        .header("anthropic-version", ANTHROPIC_VERSION)
        .send()
        .map_err(|e| {
            FrontendError::Failed(format!(
                "request to Claude models list failed: {}",
                e.without_url()
            ))
        })?;
    let status = response.status().as_u16();
    let body_text = super::read_response_body(response, "list-models")?;
    parse_models_list(status, &body_text)
}

fn default_model_info() -> ModelInfo {
    ModelInfo {
        name: CLAUDE_SPEC.default_model.to_string(),
        description: "Default Claude model used by naturalc's front end (no API key set -- \
                       pass --api-key or set ANTHROPIC_API_KEY to list live models)"
            .to_string(),
    }
}

#[derive(serde::Deserialize)]
struct ListModelsResponse {
    #[serde(default)]
    data: Vec<ClaudeModel>,
}

#[derive(serde::Deserialize)]
struct ClaudeModel {
    id: String,
    #[serde(default)]
    display_name: String,
}

/// Parses Anthropic's Models API response into [`ModelInfo`]s -- pure, so
/// every shape (success, an API error, malformed JSON) is unit-testable
/// with canned text, no live network call.
fn parse_models_list(status: u16, body: &str) -> Result<Vec<ModelInfo>, FrontendError> {
    if status != 200 {
        let message = serde_json::from_str::<serde_json::Value>(body)
            .ok()
            .and_then(|v| v.get("error")?.get("message")?.as_str().map(str::to_string))
            .unwrap_or_else(|| body.to_string());
        return Err(FrontendError::Failed(format!(
            "Claude API error: {message} (HTTP {status})"
        )));
    }
    let parsed: ListModelsResponse = serde_json::from_str(body).map_err(|e| {
        FrontendError::Failed(format!("failed to parse Claude models list response: {e}"))
    })?;
    Ok(parsed
        .data
        .into_iter()
        .map(|m| ModelInfo {
            name: m.id,
            description: m.display_name,
        })
        .collect())
}

#[derive(Debug)]
pub struct ClaudeFrontend(GenericFrontend);

impl ClaudeFrontend {
    /// Construct a client using `explicit_key` if given (from `--api-key`),
    /// otherwise `ANTHROPIC_API_KEY` from the environment; the optional
    /// `explicit_model` (from `--model`) takes precedence over `CLAUDE_MODEL`
    /// from the environment. `effort` (from `--effort`) is threaded into
    /// every request's `output_config.effort` field if given.
    pub fn from_env(
        explicit_key: Option<String>,
        explicit_model: Option<String>,
        effort: Option<Effort>,
        verbose: bool,
        system_prompt: String,
    ) -> Result<Self, FrontendError> {
        GenericFrontend::from_env(
            &CLAUDE_SPEC,
            explicit_key,
            explicit_model,
            effort,
            verbose,
            system_prompt,
        )
        .map(Self)
    }

    #[cfg(test)]
    fn from_config(
        api_key: Option<String>,
        model: Option<String>,
        effort: Option<Effort>,
    ) -> Result<Self, FrontendError> {
        GenericFrontend::from_config(
            &CLAUDE_SPEC,
            api_key,
            None,
            model,
            effort,
            false,
            super::build_system_prompt(&[]),
        )
        .map(Self)
    }

    /// Dev/test hook: point at a different base URL (e.g. a local stub).
    #[cfg(test)]
    fn with_base_url(api_key: impl Into<String>, base_url: impl Into<String>) -> Self {
        Self(GenericFrontend::with_base_url(
            &CLAUDE_SPEC,
            api_key,
            base_url,
        ))
    }
}

impl Frontend for ClaudeFrontend {
    fn compile_to_skeleton(
        &self,
        source: &str,
        file: &str,
        other_skeletons: &[ModuleSkeleton],
    ) -> Result<SkeletonOutput, FrontendError> {
        self.0.compile_to_skeleton(source, file, other_skeletons)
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
        other_skeletons: &[ModuleSkeleton],
    ) -> Result<SkeletonOutput, FrontendError> {
        self.0
            .repair_skeleton(source, file, prior_reply, diagnostics, other_skeletons)
    }

    fn repair_hir(
        &self,
        source: &str,
        file: &str,
        other_skeletons: &[ModuleSkeleton],
        prior_reply: &str,
        diagnostics: &[String],
    ) -> Result<FrontendOutput, FrontendError> {
        self.0
            .repair_hir(source, file, other_skeletons, prior_reply, diagnostics)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The request body a frontend for `model` would send.
    fn body(model: &str, effort: Option<Effort>) -> serde_json::Value {
        let frontend = ClaudeFrontend::from_config(
            Some("sk-ant-test".to_string()),
            Some(model.to_string()),
            effort,
        )
        .unwrap();
        serde_json::to_value(frontend.0.messages_request("hello")).unwrap()
    }

    #[test]
    fn a_model_without_adaptive_thinking_is_never_sent_it() {
        for model in ["claude-haiku-4-5", "claude-opus-4-5-20251101"] {
            let json = body(model, None);
            assert!(json.get("thinking").is_none(), "{model}: {json}");
            assert!(json.get("output_config").is_none(), "{model}: {json}");

            let json = body(model, Some(Effort::Low));
            assert_eq!(json["thinking"]["type"], "enabled", "{model}");
            assert!(json.get("output_config").is_none(), "{model}: {json}");
        }
    }

    #[test]
    fn a_thinking_budget_stays_below_max_tokens() {
        for effort in [Effort::Low, Effort::Medium, Effort::High] {
            let json = body("claude-haiku-4-5", Some(effort));
            let budget = json["thinking"]["budget_tokens"].as_u64().unwrap();
            let max_tokens = json["max_tokens"].as_u64().unwrap();
            // The API's floor and ceiling, and the model's output limit.
            assert!(budget >= 1024 && budget < max_tokens && max_tokens <= 64_000);
        }
    }

    #[test]
    fn missing_api_key_fails_fast_with_a_helpful_message() {
        let err =
            ClaudeFrontend::from_config(None, None, None).expect_err("no key should be an error");
        assert!(matches!(err, FrontendError::Failed(_)));
        assert!(err.to_string().contains("ANTHROPIC_API_KEY"));
    }

    #[test]
    fn present_api_key_constructs_with_defaults() {
        let frontend = ClaudeFrontend::from_config(Some("sk-ant-test".to_string()), None, None)
            .expect("a present key should construct a client");
        assert_eq!(frontend.0.model, DEFAULT_MODEL);
        assert_eq!(frontend.0.effort, None);
    }

    #[test]
    fn model_override_is_honored() {
        let frontend = ClaudeFrontend::from_config(
            Some("sk-ant-test".to_string()),
            Some("claude-haiku-4-5".to_string()),
            None,
        )
        .expect("should construct");
        assert_eq!(frontend.0.model, "claude-haiku-4-5");
    }

    #[test]
    fn effort_override_is_honored() {
        let frontend =
            ClaudeFrontend::from_config(Some("sk-ant-test".to_string()), None, Some(Effort::Low))
                .expect("should construct");
        assert_eq!(frontend.0.effort, Some(Effort::Low));
    }

    #[test]
    fn known_models_falls_back_to_the_default_with_no_api_key() {
        let models = known_models(None).expect("fallback listing never fails");
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].name, DEFAULT_MODEL);
        assert!(!models[0].description.is_empty());
    }

    #[test]
    fn parse_models_list_maps_id_and_display_name() {
        let body = r#"{"data": [
            { "id": "claude-opus-4-8", "display_name": "Claude Opus 4.8", "type": "model" },
            { "id": "claude-sonnet-5", "display_name": "Claude Sonnet 5", "type": "model" }
        ]}"#;
        let models = parse_models_list(200, body).expect("should parse");
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].name, "claude-opus-4-8");
        assert_eq!(models[0].description, "Claude Opus 4.8");
    }

    #[test]
    fn parse_models_list_surfaces_a_non_200_status_as_a_clear_error() {
        let body = r#"{"error": {"type": "authentication_error", "message": "invalid x-api-key"}}"#;
        let err = parse_models_list(401, body).expect_err("should fail");
        let message = err.to_string();
        assert!(message.contains("invalid x-api-key"));
        assert!(message.contains("401"));
    }

    #[test]
    fn with_base_url_is_injectable_for_tests() {
        let frontend = ClaudeFrontend::with_base_url("sk-ant-test", "http://127.0.0.1:1");
        assert_eq!(frontend.0.base_url, "http://127.0.0.1:1");
    }
}
