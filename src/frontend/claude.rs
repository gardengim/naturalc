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
    // Claude Opus 4.5 predates `output_config.effort` -- it needs manual
    // thinking with `budget_tokens` instead. See SPEC.md's "Provider
    // Registry" section.
    effort_rules: &[("claude-opus-4-5", EffortWireShape::ThinkingBudgetTokens)],
    default_effort_shape: EffortWireShape::OutputConfigEffort,
    missing_api_key_hint: "ANTHROPIC_API_KEY is not set. Get an API key from \
         https://console.anthropic.com/ and set it, e.g. \
         `export ANTHROPIC_API_KEY=sk-ant-...`",
};

/// Known model(s) for `--list-models`. Static today (this provider's single
/// hardcoded default); needs no API key.
pub fn known_models() -> Result<Vec<ModelInfo>, FrontendError> {
    Ok(vec![ModelInfo {
        name: CLAUDE_SPEC.default_model,
        description: "Default Claude model used by naturalc's front end",
    }])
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
    ) -> Result<Self, FrontendError> {
        GenericFrontend::from_env(&CLAUDE_SPEC, explicit_key, explicit_model, effort).map(Self)
    }

    #[cfg(test)]
    fn from_config(
        api_key: Option<String>,
        model: Option<String>,
        effort: Option<Effort>,
    ) -> Result<Self, FrontendError> {
        GenericFrontend::from_config(&CLAUDE_SPEC, api_key, None, model, effort).map(Self)
    }

    /// Dev/test hook: point at a different base URL (e.g. a local stub).
    #[cfg(test)]
    fn with_base_url(api_key: impl Into<String>, base_url: impl Into<String>) -> Self {
        Self(GenericFrontend::with_base_url(&CLAUDE_SPEC, api_key, base_url))
    }
}

impl Frontend for ClaudeFrontend {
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
        let frontend = ClaudeFrontend::from_config(
            Some("sk-ant-test".to_string()),
            None,
            Some(Effort::Low),
        )
        .expect("should construct");
        assert_eq!(frontend.0.effort, Some(Effort::Low));
    }

    #[test]
    fn known_models_lists_the_default_and_needs_no_api_key() {
        let models = known_models().expect("static listing never fails");
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].name, DEFAULT_MODEL);
        assert!(!models[0].description.is_empty());
    }

    #[test]
    fn with_base_url_is_injectable_for_tests() {
        let frontend = ClaudeFrontend::with_base_url("sk-ant-test", "http://127.0.0.1:1");
        assert_eq!(frontend.0.base_url, "http://127.0.0.1:1");
    }
}
