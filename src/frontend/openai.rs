//! `OpenAIFrontend` -- a [`Frontend`] backed by the OpenAI Chat Completions
//! API, and (via `OPENAI_BASE_URL`) any OpenAI-compatible proxy: local
//! servers, gateways, Azure OpenAI, etc. all speak the same request/response
//! shape, so one client covers all of them.
//!
//! Follows the same shape as `claude.rs`: `compile_to_hir` is a thin,
//! largely untested network seam; `handle_response` is a pure function over
//! `(status, response_body_json)` that does all the actual deciding, so
//! every error path is unit-tested with canned JSON and no live API key.

use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};

use super::{Effort, Frontend, FrontendError, FrontendOutput, ModelInfo, TokenUsage, SYSTEM_PROMPT};

const DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";
/// Configurable via `OPENAI_MODEL` -- OpenAI's model lineup moves faster
/// than this file does.
const DEFAULT_MODEL: &str = "gpt-4.1";

/// Known model(s) for `--list-models`. Static today (this provider's single
/// hardcoded default); needs no API key.
pub fn known_models() -> Result<Vec<ModelInfo>, FrontendError> {
    Ok(vec![ModelInfo {
        name: DEFAULT_MODEL,
        description: "Default OpenAI model used by naturalc's front end",
    }])
}

#[derive(Debug)]
pub struct OpenAIFrontend {
    client: Client,
    api_key: String,
    base_url: String,
    model: String,
    effort: Option<Effort>,
}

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
    ) -> Result<Self, FrontendError> {
        Self::from_config(
            explicit_key.or_else(|| std::env::var("OPENAI_API_KEY").ok()),
            std::env::var("OPENAI_BASE_URL").ok(),
            explicit_model.or_else(|| std::env::var("OPENAI_MODEL").ok()),
            effort,
        )
    }

    fn from_config(
        api_key: Option<String>,
        base_url: Option<String>,
        model: Option<String>,
        effort: Option<Effort>,
    ) -> Result<Self, FrontendError> {
        let api_key = api_key.ok_or_else(|| {
            FrontendError::Failed(
                "OPENAI_API_KEY is not set. Get an API key from \
                 https://platform.openai.com/api-keys and set it, e.g. \
                 `export OPENAI_API_KEY=sk-...` (for an OpenAI-compatible proxy, also set \
                 OPENAI_BASE_URL)"
                    .to_string(),
            )
        })?;
        Ok(Self {
            client: Client::new(),
            api_key,
            base_url: base_url.unwrap_or_else(|| DEFAULT_BASE_URL.to_string()),
            model: model.unwrap_or_else(|| DEFAULT_MODEL.to_string()),
            effort,
        })
    }

    /// Dev/test hook: point at a different base URL (e.g. a local stub).
    #[cfg(test)]
    fn with_base_url(api_key: impl Into<String>, base_url: impl Into<String>) -> Self {
        Self {
            client: Client::new(),
            api_key: api_key.into(),
            base_url: base_url.into(),
            model: DEFAULT_MODEL.to_string(),
            effort: None,
        }
    }
}

fn chat_completions_url(base_url: &str) -> String {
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

/// `--effort`'s wire form for OpenAI (SPEC.md Open Question 4, Task 22.5).
/// The research pass confirmed this shape against OpenAI's general
/// reasoning guide but not the `/v1/chat/completions` parameter table
/// specifically -- re-verify before relying on it against a live model
/// that claims `reasoning_effort` support instead.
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

impl Frontend for OpenAIFrontend {
    fn compile_to_hir(&self, source: &str, file: &str) -> Result<FrontendOutput, FrontendError> {
        let request = ChatCompletionsRequest {
            model: &self.model,
            messages: vec![
                ChatMessage { role: "system", content: SYSTEM_PROMPT },
                ChatMessage { role: "user", content: source },
            ],
            response_format: ResponseFormat { kind: "json_object" },
            reasoning: self.effort.map(|e| ReasoningConfig { effort: e.as_str() }),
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

        handle_response(status, &body_text, file)
    }
}

/// Interpret one OpenAI (or compatible proxy) response as either a compiled
/// [`FrontendOutput`] or a [`FrontendError`]. Pure and network-independent
/// -- see the module-level doc comment.
fn handle_response(status: u16, body_json: &str, file: &str) -> Result<FrontendOutput, FrontendError> {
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

    fn hello_world_hir_json() -> String {
        std::fs::read_to_string("tests/fixtures/hello_world.json").expect("fixture should exist")
    }

    /// Wraps a bare HIR JSON string in the `{diagnostics, hir}` envelope
    /// [`parse_envelope`](super::super::parse_envelope) expects.
    fn envelope_json(hir_json: &str, diagnostics: serde_json::Value) -> String {
        let hir: serde_json::Value = serde_json::from_str(hir_json).unwrap();
        serde_json::json!({ "diagnostics": diagnostics, "hir": hir }).to_string()
    }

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
        assert_eq!(frontend.base_url, DEFAULT_BASE_URL);
        assert_eq!(frontend.model, DEFAULT_MODEL);
        assert_eq!(frontend.effort, None);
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
        assert_eq!(frontend.base_url, "http://localhost:8080/v1");
        assert_eq!(frontend.model, "local-llama");
    }

    #[test]
    fn effort_override_is_honored() {
        let frontend =
            OpenAIFrontend::from_config(Some("sk-test".to_string()), None, None, Some(Effort::Medium))
                .expect("should construct");
        assert_eq!(frontend.effort, Some(Effort::Medium));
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
        let frontend = OpenAIFrontend::with_base_url("sk-test", "http://127.0.0.1:1");
        assert_eq!(frontend.base_url, "http://127.0.0.1:1");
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
            model: DEFAULT_MODEL,
            messages: vec![
                ChatMessage { role: "system", content: "system prompt" },
                ChatMessage { role: "user", content: "hello" },
            ],
            response_format: ResponseFormat { kind: "json_object" },
            reasoning: None,
        };
        let json: serde_json::Value = serde_json::to_value(&request).unwrap();

        assert_eq!(json["model"], DEFAULT_MODEL);
        assert_eq!(json["messages"][1]["role"], "user");
        assert_eq!(json["messages"][1]["content"], "hello");
        assert_eq!(json["response_format"]["type"], "json_object");
    }

    #[test]
    fn reasoning_is_omitted_from_the_request_when_no_effort_is_set() {
        let request = ChatCompletionsRequest {
            model: DEFAULT_MODEL,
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
            model: DEFAULT_MODEL,
            messages: vec![ChatMessage { role: "user", content: "hello" }],
            response_format: ResponseFormat { kind: "json_object" },
            reasoning: Some(ReasoningConfig { effort: Effort::High.as_str() }),
        };
        let json: serde_json::Value = serde_json::to_value(&request).unwrap();
        assert_eq!(json["reasoning"]["effort"], "high");
    }

    #[test]
    fn successful_response_extracts_hir_from_the_message_content() {
        let envelope = envelope_json(&hello_world_hir_json(), serde_json::json!([]));
        let body = serde_json::json!({
            "choices": [{"message": {"role": "assistant", "content": envelope}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 200, "completion_tokens": 60},
        })
        .to_string();

        let output = handle_response(200, &body, "main.txt").expect("should succeed");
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

        let output = handle_response(200, &body, "main.txt").expect("should succeed");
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

        let err = handle_response(401, &body, "main.txt").expect_err("401 should fail");
        assert!(err.to_string().contains("Incorrect API key provided"));
    }

    #[test]
    fn length_finish_reason_is_treated_as_a_failure() {
        let body = serde_json::json!({
            "choices": [{"message": {"role": "assistant", "content": "{\"truncated"}, "finish_reason": "length"}],
        })
        .to_string();

        let err = handle_response(200, &body, "main.txt").expect_err("truncation should fail");
        assert!(err.to_string().contains("length"));
    }

    #[test]
    fn response_with_no_choices_is_an_error() {
        let body = serde_json::json!({ "choices": [] }).to_string();

        let err = handle_response(200, &body, "main.txt").expect_err("no choices should fail");
        assert!(err.to_string().contains("no choices"));
    }

    #[test]
    fn response_with_null_content_is_an_error() {
        let body = serde_json::json!({
            "choices": [{"message": {"role": "assistant", "content": null}, "finish_reason": "stop"}],
        })
        .to_string();

        let err = handle_response(200, &body, "main.txt").expect_err("null content should fail");
        assert!(err.to_string().contains("no text content"));
    }

    #[test]
    fn content_containing_invalid_hir_is_wrapped_as_an_error() {
        let body = serde_json::json!({
            "choices": [{"message": {"role": "assistant", "content": "not valid json"}, "finish_reason": "stop"}],
        })
        .to_string();

        let err = handle_response(200, &body, "main.txt").expect_err("invalid HIR should fail");
        assert!(err.to_string().contains("main.txt"));
    }

    #[test]
    fn malformed_response_body_is_a_clear_parse_error() {
        let err = handle_response(200, "not even json", "main.txt")
            .expect_err("malformed body should fail");
        assert!(err.to_string().contains("failed to parse"));
    }
}
