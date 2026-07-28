//! `XAIFrontend` -- a [`Frontend`] backed by xAI's Grok API, which speaks
//! the same OpenAI-compatible `/v1/chat/completions` shape as OpenAI itself.
//!
//! A thin wrapper around [`GenericFrontend`] (see `generic.rs`) with this
//! provider's [`ProviderSpec`] baked in -- the actual request/response logic
//! lives there, shared with any other `ApiStyle::OpenAiCompatible` provider.

use super::generic::{ApiStyle, EffortWireShape, GenericFrontend, ProviderSpec};
use super::{Effort, Frontend, FrontendError, FrontendOutput, ModelInfo, SkeletonOutput};
use crate::hir::ModuleSkeleton;

const DEFAULT_BASE_URL: &str = "https://api.x.ai/v1";
/// Configurable via `XAI_MODEL` -- xAI's Grok lineup moves faster than
/// this file does.
const DEFAULT_MODEL: &str = "grok-4";

const XAI_SPEC: ProviderSpec = ProviderSpec {
    api_style: ApiStyle::OpenAiCompatible,
    base_url_env: Some("XAI_BASE_URL"),
    default_base_url: DEFAULT_BASE_URL,
    api_key_env: "XAI_API_KEY",
    model_env: "XAI_MODEL",
    default_model: DEFAULT_MODEL,
    // Whether Grok's `/v1/chat/completions` actually honors a
    // `{"reasoning": {"effort": "..."}}` object is unverified (same
    // "re-verify against live docs" caveat OpenAI's own shape already
    // carries) -- `--effort` is opt-in (never sent unless passed), so an
    // unrecognized field is the worst case, not a hard failure.
    effort_rules: &[],
    default_effort_shape: EffortWireShape::ReasoningEffortObject,
    missing_api_key_hint: "XAI_API_KEY is not set. Get an API key from \
         https://console.x.ai/ and set it, e.g. \
         `export XAI_API_KEY=xai-...`",
};

/// Known model(s) for `--list-models`. Live when `api_key` is given (a real
/// call to xAI's own `/v1/models`); falls back to a single hardcoded
/// default entry with no key, so `--list-models` still works with zero
/// configuration. Shared with every other `ApiStyle::OpenAiCompatible`
/// provider -- see `generic::known_models_openai_compatible`.
pub fn known_models(api_key: Option<&str>) -> Result<Vec<ModelInfo>, FrontendError> {
    super::generic::known_models_openai_compatible(&XAI_SPEC, api_key, "xAI")
}

#[derive(Debug)]
pub struct XAIFrontend(GenericFrontend);

impl XAIFrontend {
    /// Construct a client using `explicit_key` if given (from `--api-key`),
    /// otherwise `XAI_API_KEY` from the environment; `XAI_BASE_URL` comes
    /// from the environment; `explicit_model` (from `--model`) takes
    /// precedence over `XAI_MODEL` from the environment. `effort` (from
    /// `--effort`) is threaded into every request's `reasoning.effort`
    /// field if given.
    pub fn from_env(
        explicit_key: Option<String>,
        explicit_model: Option<String>,
        effort: Option<Effort>,
        verbose: bool,
        system_prompt: String,
    ) -> Result<Self, FrontendError> {
        GenericFrontend::from_env(
            &XAI_SPEC,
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
            &XAI_SPEC,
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
        Self(GenericFrontend::with_base_url(&XAI_SPEC, api_key, base_url))
    }
}

impl Frontend for XAIFrontend {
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

    #[test]
    fn missing_api_key_fails_fast_with_a_helpful_message() {
        let err = XAIFrontend::from_config(None, None, None).expect_err("no key should error");
        assert!(matches!(err, FrontendError::Failed(_)));
        assert!(err.to_string().contains("XAI_API_KEY"));
    }

    #[test]
    fn present_api_key_constructs_with_defaults() {
        let frontend = XAIFrontend::from_config(Some("xai-test".to_string()), None, None)
            .expect("a present key should construct a client");
        assert_eq!(frontend.0.base_url, DEFAULT_BASE_URL);
        assert_eq!(frontend.0.model, DEFAULT_MODEL);
        assert_eq!(frontend.0.effort, None);
    }

    #[test]
    fn model_override_is_honored() {
        let frontend = XAIFrontend::from_config(
            Some("xai-test".to_string()),
            Some("grok-3".to_string()),
            None,
        )
        .expect("should construct");
        assert_eq!(frontend.0.model, "grok-3");
    }

    #[test]
    fn effort_override_is_honored() {
        let frontend =
            XAIFrontend::from_config(Some("xai-test".to_string()), None, Some(Effort::Medium))
                .expect("should construct");
        assert_eq!(frontend.0.effort, Some(Effort::Medium));
    }

    #[test]
    fn known_models_falls_back_to_the_default_with_no_api_key() {
        // Full parsing/filtering coverage lives in generic.rs's tests,
        // shared by every ApiStyle::OpenAiCompatible provider -- this just
        // proves xAI's own XAI_SPEC wiring reaches that shared path.
        let models = known_models(None).expect("fallback listing never fails");
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].name, DEFAULT_MODEL);
        assert!(!models[0].description.is_empty());
    }

    #[test]
    fn with_base_url_is_injectable_for_tests() {
        let frontend = XAIFrontend::with_base_url("xai-test", "http://127.0.0.1:1");
        assert_eq!(frontend.0.base_url, "http://127.0.0.1:1");
    }
}
