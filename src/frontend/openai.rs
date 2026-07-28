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
/// Shared with every other `ApiStyle::OpenAiCompatible` provider -- see
/// `generic::known_models_openai_compatible`.
pub fn known_models(api_key: Option<&str>) -> Result<Vec<ModelInfo>, FrontendError> {
    super::generic::known_models_openai_compatible(&OPENAI_SPEC, api_key, "OpenAI")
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
        system_prompt: String,
    ) -> Result<Self, FrontendError> {
        GenericFrontend::from_env(
            &OPENAI_SPEC,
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
        base_url: Option<String>,
        model: Option<String>,
        effort: Option<Effort>,
    ) -> Result<Self, FrontendError> {
        GenericFrontend::from_config(
            &OPENAI_SPEC,
            api_key,
            base_url,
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
            &OPENAI_SPEC,
            api_key,
            base_url,
        ))
    }
}

impl Frontend for OpenAIFrontend {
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
        let frontend = OpenAIFrontend::from_config(
            Some("sk-test".to_string()),
            None,
            None,
            Some(Effort::Medium),
        )
        .expect("should construct");
        assert_eq!(frontend.0.effort, Some(Effort::Medium));
    }

    #[test]
    fn known_models_falls_back_to_the_default_with_no_api_key() {
        // Full parsing/filtering coverage lives in generic.rs's tests
        // (known_models_openai_compatible/parse_openai_compatible_models_list,
        // shared by every ApiStyle::OpenAiCompatible provider) -- this just
        // proves OpenAI's own OPENAI_SPEC wiring reaches that shared path.
        let models = known_models(None).expect("fallback listing never fails");
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].name, DEFAULT_MODEL);
        assert!(!models[0].description.is_empty());
    }

    #[test]
    fn with_base_url_is_injectable_for_tests() {
        let frontend = OpenAIFrontend::with_base_url("sk-test", "http://127.0.0.1:1");
        assert_eq!(frontend.0.base_url, "http://127.0.0.1:1");
    }
}
