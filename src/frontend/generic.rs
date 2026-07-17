//! A data-driven [`Frontend`] shared by every provider that speaks one of a
//! small number of common wire shapes ([`ApiStyle`]) -- see SPEC.md's
//! "Provider Registry" section. Adding a provider that fits an existing
//! `ApiStyle` needs only a new [`ProviderSpec`] const, not a new struct or
//! `impl Frontend`. `claude.rs`/`openai.rs` become thin wrappers around
//! [`GenericFrontend`] with their own spec baked in; Gemini's distinct
//! `generateContent` shape stays its own hand-written implementation,
//! outside this mechanism entirely.

use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};

use super::{Effort, Frontend, FrontendError, FrontendOutput, TokenUsage, SYSTEM_PROMPT};

/// Which wire shape a [`ProviderSpec`] speaks. `AnthropicCompatible` is
/// added in a later task, once a second style exists to distinguish from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ApiStyle {
    OpenAiCompatible,
}

/// How `--effort` maps onto a specific provider+model's request. Resolved
/// per (provider, model) rather than fixed per provider -- see
/// `effort_wire_shape`, added alongside the second variant in a later task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EffortWireShape {
    /// OpenAI-compatible: a top-level `{"reasoning": {"effort": "..."}}` object.
    ReasoningEffortObject,
}

/// One provider's static configuration -- env var names, defaults, wire
/// style. Adding a provider that fits an existing [`ApiStyle`] needs only
/// one of these consts.
#[derive(Debug)]
pub(crate) struct ProviderSpec {
    pub(crate) api_style: ApiStyle,
    /// `None` if this provider has no base-URL override today (e.g. Claude).
    pub(crate) base_url_env: Option<&'static str>,
    pub(crate) default_base_url: &'static str,
    pub(crate) api_key_env: &'static str,
    pub(crate) model_env: &'static str,
    pub(crate) default_model: &'static str,
    /// Ordered `(model name prefix, shape)` rules, checked in order against
    /// the resolved model name; `default_effort_shape` applies if none match.
    pub(crate) effort_rules: &'static [(&'static str, EffortWireShape)],
    pub(crate) default_effort_shape: EffortWireShape,
    pub(crate) missing_api_key_hint: &'static str,
}

/// Resolves which [`EffortWireShape`] applies for `spec` given the already-
/// resolved `model` name -- a pure function of static data, no network.
pub(crate) fn effort_wire_shape(spec: &ProviderSpec, model: &str) -> EffortWireShape {
    spec.effort_rules
        .iter()
        .find(|(prefix, _)| model.starts_with(prefix))
        .map(|(_, shape)| *shape)
        .unwrap_or(spec.default_effort_shape)
}

#[derive(Debug)]
pub(crate) struct GenericFrontend {
    pub(super) client: Client,
    pub(super) api_key: String,
    pub(super) base_url: String,
    pub(super) model: String,
    pub(super) effort: Option<Effort>,
    spec: &'static ProviderSpec,
}

impl GenericFrontend {
    /// Construct a client using `explicit_key` if given, otherwise
    /// `spec.api_key_env` from the environment; `spec.base_url_env` (if any)
    /// comes from the environment; `explicit_model` takes precedence over
    /// `spec.model_env` from the environment.
    pub(crate) fn from_env(
        spec: &'static ProviderSpec,
        explicit_key: Option<String>,
        explicit_model: Option<String>,
        effort: Option<Effort>,
    ) -> Result<Self, FrontendError> {
        let base_url = spec.base_url_env.and_then(|var| std::env::var(var).ok());
        Self::from_config(
            spec,
            explicit_key.or_else(|| std::env::var(spec.api_key_env).ok()),
            base_url,
            explicit_model.or_else(|| std::env::var(spec.model_env).ok()),
            effort,
        )
    }

    pub(crate) fn from_config(
        spec: &'static ProviderSpec,
        api_key: Option<String>,
        base_url: Option<String>,
        model: Option<String>,
        effort: Option<Effort>,
    ) -> Result<Self, FrontendError> {
        let api_key =
            api_key.ok_or_else(|| FrontendError::Failed(spec.missing_api_key_hint.to_string()))?;
        Ok(Self {
            client: Client::new(),
            api_key,
            base_url: base_url.unwrap_or_else(|| spec.default_base_url.to_string()),
            model: model.unwrap_or_else(|| spec.default_model.to_string()),
            effort,
            spec,
        })
    }

    /// Dev/test hook: point at a different base URL (e.g. a local stub).
    #[cfg(test)]
    pub(super) fn with_base_url(
        spec: &'static ProviderSpec,
        api_key: impl Into<String>,
        base_url: impl Into<String>,
    ) -> Self {
        Self {
            client: Client::new(),
            api_key: api_key.into(),
            base_url: base_url.into(),
            model: spec.default_model.to_string(),
            effort: None,
            spec,
        }
    }
}

impl Frontend for GenericFrontend {
    fn compile_to_hir(&self, source: &str, file: &str) -> Result<FrontendOutput, FrontendError> {
        match self.spec.api_style {
            ApiStyle::OpenAiCompatible => self.compile_to_hir_openai_compatible(source, file),
        }
    }
}

pub(super) fn chat_completions_url(base_url: &str) -> String {
    format!("{}/chat/completions", base_url.trim_end_matches('/'))
}

#[derive(Serialize)]
struct ChatCompletionsRequest<'a> {
    model: &'a str,
    messages: Vec<ChatMessage<'a>>,
    response_format: ResponseFormat<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning: Option<ReasoningConfig<'a>>,
}

/// `--effort`'s wire form for `ApiStyle::OpenAiCompatible` (SPEC.md Open
/// Question 4, Task 22.5). The research pass confirmed this shape against
/// OpenAI's general reasoning guide but not the `/v1/chat/completions`
/// parameter table specifically -- re-verify before relying on it against a
/// live model that claims `reasoning_effort` support instead.
#[derive(Serialize)]
struct ReasoningConfig<'a> {
    effort: &'a str,
}

#[derive(Serialize)]
struct ChatMessage<'a> {
    role: &'a str,
    content: &'a str,
}

#[derive(Serialize)]
struct ResponseFormat<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
}

#[derive(Deserialize)]
struct ChatCompletionsResponse {
    #[serde(default)]
    choices: Vec<Choice>,
    #[serde(default)]
    error: Option<ApiError>,
    #[serde(default)]
    usage: Option<Usage>,
}

#[derive(Deserialize)]
struct Usage {
    prompt_tokens: u64,
    completion_tokens: u64,
}

#[derive(Deserialize)]
struct Choice {
    message: ChoiceMessage,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct ChoiceMessage {
    #[serde(default)]
    content: Option<String>,
}

#[derive(Deserialize)]
struct ApiError {
    message: String,
}

impl GenericFrontend {
    fn compile_to_hir_openai_compatible(
        &self,
        source: &str,
        file: &str,
    ) -> Result<FrontendOutput, FrontendError> {
        let request = ChatCompletionsRequest {
            model: &self.model,
            messages: vec![
                ChatMessage { role: "system", content: SYSTEM_PROMPT },
                ChatMessage { role: "user", content: source },
            ],
            response_format: ResponseFormat { kind: "json_object" },
            reasoning: self.effort.map(|effort| match effort_wire_shape(self.spec, &self.model) {
                EffortWireShape::ReasoningEffortObject => ReasoningConfig { effort: effort.as_str() },
            }),
        };

        let response = self
            .client
            .post(chat_completions_url(&self.base_url))
            .header("Authorization", format!("Bearer {}", self.api_key))
            .json(&request)
            .send()
            .map_err(|e| {
                FrontendError::Failed(format!("{file}: error: request to OpenAI API failed: {e}"))
            })?;

        let status = response.status().as_u16();
        let body_text = response.text().map_err(|e| {
            FrontendError::Failed(format!(
                "{file}: error: failed to read OpenAI API response body: {e}"
            ))
        })?;

        handle_response_openai_compatible(status, &body_text, file)
    }
}

/// Interpret one OpenAI-compatible response as either a compiled
/// [`FrontendOutput`] or a [`FrontendError`]. Pure and network-independent,
/// same shape as every other provider's `handle_response`.
pub(super) fn handle_response_openai_compatible(
    status: u16,
    body_json: &str,
    file: &str,
) -> Result<FrontendOutput, FrontendError> {
    let body: ChatCompletionsResponse = serde_json::from_str(body_json).map_err(|e| {
        FrontendError::Failed(format!("{file}: error: failed to parse OpenAI API response: {e}"))
    })?;

    if !(200..300).contains(&status) {
        let message = body
            .error
            .map(|e| e.message)
            .unwrap_or_else(|| format!("HTTP {status}"));
        return Err(FrontendError::Failed(format!(
            "{file}: error: OpenAI API error: {message}"
        )));
    }

    let choice = body.choices.first().ok_or_else(|| {
        FrontendError::Failed(format!("{file}: error: OpenAI API response had no choices"))
    })?;

    if choice.finish_reason.as_deref() == Some("length") {
        return Err(FrontendError::Failed(format!(
            "{file}: error: OpenAI API response was truncated (finish_reason=length); \
             try a smaller input or a higher token limit"
        )));
    }

    let text = choice.message.content.as_deref().ok_or_else(|| {
        FrontendError::Failed(format!(
            "{file}: error: OpenAI API response had no text content"
        ))
    })?;

    let (hir, diagnostics) = super::parse_envelope(text, file)?;

    let usage = body.usage.map(|u| TokenUsage {
        input_tokens: u.prompt_tokens,
        output_tokens: u.completion_tokens,
    });

    Ok(FrontendOutput { hir, diagnostics, usage })
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_SPEC: ProviderSpec = ProviderSpec {
        api_style: ApiStyle::OpenAiCompatible,
        base_url_env: Some("NATURALC_TEST_GENERIC_BASE_URL"),
        default_base_url: "https://api.openai.com/v1",
        api_key_env: "NATURALC_TEST_GENERIC_API_KEY",
        model_env: "NATURALC_TEST_GENERIC_MODEL",
        default_model: "gpt-4.1",
        effort_rules: &[],
        default_effort_shape: EffortWireShape::ReasoningEffortObject,
        missing_api_key_hint: "NATURALC_TEST_GENERIC_API_KEY is not set",
    };

    #[test]
    fn effort_wire_shape_falls_back_to_the_default_when_no_rule_matches() {
        assert_eq!(effort_wire_shape(&TEST_SPEC, "gpt-4.1"), EffortWireShape::ReasoningEffortObject);
    }

    #[test]
    fn missing_api_key_fails_fast_with_the_specs_hint() {
        let err = GenericFrontend::from_config(&TEST_SPEC, None, None, None, None)
            .expect_err("no key should error");
        assert!(matches!(err, FrontendError::Failed(_)));
        assert!(err.to_string().contains("NATURALC_TEST_GENERIC_API_KEY"));
    }

    #[test]
    fn present_api_key_constructs_with_the_specs_defaults() {
        let frontend =
            GenericFrontend::from_config(&TEST_SPEC, Some("key".to_string()), None, None, None)
                .expect("a present key should construct a client");
        assert_eq!(frontend.base_url, TEST_SPEC.default_base_url);
        assert_eq!(frontend.model, TEST_SPEC.default_model);
        assert_eq!(frontend.effort, None);
    }

    #[test]
    fn chat_completions_url_appends_the_path_regardless_of_trailing_slash() {
        assert_eq!(
            chat_completions_url("https://api.openai.com/v1"),
            "https://api.openai.com/v1/chat/completions"
        );
        assert_eq!(
            chat_completions_url("http://localhost:8080/v1/"),
            "http://localhost:8080/v1/chat/completions"
        );
    }

    #[test]
    fn request_serializes_with_expected_shape() {
        let request = ChatCompletionsRequest {
            model: "gpt-4.1",
            messages: vec![
                ChatMessage { role: "system", content: "system prompt" },
                ChatMessage { role: "user", content: "hello" },
            ],
            response_format: ResponseFormat { kind: "json_object" },
            reasoning: None,
        };
        let json: serde_json::Value = serde_json::to_value(&request).unwrap();

        assert_eq!(json["model"], "gpt-4.1");
        assert_eq!(json["messages"][1]["role"], "user");
        assert_eq!(json["messages"][1]["content"], "hello");
        assert_eq!(json["response_format"]["type"], "json_object");
    }

    #[test]
    fn reasoning_is_omitted_from_the_request_when_no_effort_is_set() {
        let request = ChatCompletionsRequest {
            model: "gpt-4.1",
            messages: vec![ChatMessage { role: "user", content: "hello" }],
            response_format: ResponseFormat { kind: "json_object" },
            reasoning: None,
        };
        let json: serde_json::Value = serde_json::to_value(&request).unwrap();
        assert!(json.get("reasoning").is_none());
    }

    #[test]
    fn reasoning_effort_is_included_in_the_request_when_set() {
        let request = ChatCompletionsRequest {
            model: "gpt-4.1",
            messages: vec![ChatMessage { role: "user", content: "hello" }],
            response_format: ResponseFormat { kind: "json_object" },
            reasoning: Some(ReasoningConfig { effort: Effort::High.as_str() }),
        };
        let json: serde_json::Value = serde_json::to_value(&request).unwrap();
        assert_eq!(json["reasoning"]["effort"], "high");
    }

    fn hello_world_hir_json() -> String {
        std::fs::read_to_string("tests/fixtures/hello_world.json").expect("fixture should exist")
    }

    fn envelope_json(hir_json: &str, diagnostics: serde_json::Value) -> String {
        let hir: serde_json::Value = serde_json::from_str(hir_json).unwrap();
        serde_json::json!({ "diagnostics": diagnostics, "hir": hir }).to_string()
    }

    #[test]
    fn successful_response_extracts_hir_from_the_message_content() {
        let envelope = envelope_json(&hello_world_hir_json(), serde_json::json!([]));
        let body = serde_json::json!({
            "choices": [{"message": {"role": "assistant", "content": envelope}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 200, "completion_tokens": 60},
        })
        .to_string();

        let output = handle_response_openai_compatible(200, &body, "main.txt").expect("should succeed");
        assert_eq!(output.hir.name, "main");
        assert!(output.diagnostics.is_empty());
        let usage = output.usage.expect("usage should be extracted");
        assert_eq!(usage.input_tokens, 200);
        assert_eq!(usage.output_tokens, 60);
    }

    #[test]
    fn a_warning_diagnostic_in_the_envelope_is_surfaced_on_the_output() {
        let envelope = envelope_json(
            &hello_world_hir_json(),
            serde_json::json!([{"severity": "warning", "message": "assumed defaults"}]),
        );
        let body = serde_json::json!({
            "choices": [{"message": {"role": "assistant", "content": envelope}, "finish_reason": "stop"}],
        })
        .to_string();

        let output = handle_response_openai_compatible(200, &body, "main.txt").expect("should succeed");
        assert_eq!(output.diagnostics.len(), 1);
        assert!(!output.diagnostics[0].is_error());
        assert_eq!(output.diagnostics[0].message, "assumed defaults");
    }

    #[test]
    fn http_error_status_surfaces_the_api_error_message() {
        let body = serde_json::json!({
            "error": {"message": "Incorrect API key provided", "type": "invalid_request_error"},
        })
        .to_string();

        let err = handle_response_openai_compatible(401, &body, "main.txt").expect_err("401 should fail");
        assert!(err.to_string().contains("Incorrect API key provided"));
    }

    #[test]
    fn length_finish_reason_is_treated_as_a_failure() {
        let body = serde_json::json!({
            "choices": [{"message": {"role": "assistant", "content": "{\"truncated"}, "finish_reason": "length"}],
        })
        .to_string();

        let err =
            handle_response_openai_compatible(200, &body, "main.txt").expect_err("truncation should fail");
        assert!(err.to_string().contains("length"));
    }

    #[test]
    fn response_with_no_choices_is_an_error() {
        let body = serde_json::json!({ "choices": [] }).to_string();

        let err =
            handle_response_openai_compatible(200, &body, "main.txt").expect_err("no choices should fail");
        assert!(err.to_string().contains("no choices"));
    }

    #[test]
    fn response_with_null_content_is_an_error() {
        let body = serde_json::json!({
            "choices": [{"message": {"role": "assistant", "content": null}, "finish_reason": "stop"}],
        })
        .to_string();

        let err = handle_response_openai_compatible(200, &body, "main.txt")
            .expect_err("null content should fail");
        assert!(err.to_string().contains("no text content"));
    }

    #[test]
    fn content_containing_invalid_hir_is_wrapped_as_an_error() {
        let body = serde_json::json!({
            "choices": [{"message": {"role": "assistant", "content": "not valid json"}, "finish_reason": "stop"}],
        })
        .to_string();

        let err = handle_response_openai_compatible(200, &body, "main.txt")
            .expect_err("invalid HIR should fail");
        assert!(err.to_string().contains("main.txt"));
    }

    #[test]
    fn malformed_response_body_is_a_clear_parse_error() {
        let err = handle_response_openai_compatible(200, "not even json", "main.txt")
            .expect_err("malformed body should fail");
        assert!(err.to_string().contains("failed to parse"));
    }
}
