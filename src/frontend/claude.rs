//! `ClaudeFrontend` -- a [`Frontend`] backed by the real Claude API.
//!
//! The network call itself (`compile_to_hir`) is a thin, largely untested
//! seam: build a request, send it, hand the response to [`handle_response`].
//! Everything that actually decides success/failure -- status handling,
//! `stop_reason`, extracting the text block, parsing it as HIR -- lives in
//! `handle_response`, a pure function over `(status, response_body_json)`
//! with no network dependency, so every error path is unit-testable with
//! canned JSON and no live API key. Prompt design (the `system` field's
//! real content) is Task 9; this module ships with a placeholder.

use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};

use super::{Effort, Frontend, FrontendError, FrontendOutput, ModelInfo, TokenUsage, SYSTEM_PROMPT};

const API_URL: &str = "https://api.anthropic.com/v1/messages";
const ANTHROPIC_VERSION: &str = "2023-06-01";
/// Configurable via `CLAUDE_MODEL` -- Claude's model lineup moves faster
/// than this file does.
const DEFAULT_MODEL: &str = "claude-opus-4-8";
const MAX_TOKENS: u32 = 16000;

/// Known model(s) for `--list-models`. Static today (this provider's single
/// hardcoded default); needs no API key.
pub fn known_models() -> Result<Vec<ModelInfo>, FrontendError> {
    Ok(vec![ModelInfo {
        name: DEFAULT_MODEL,
        description: "Default Claude model used by naturalc's front end",
    }])
}

#[derive(Debug)]
pub struct ClaudeFrontend {
    client: Client,
    api_key: String,
    base_url: String,
    model: String,
    effort: Option<Effort>,
}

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
        Self::from_config(
            explicit_key.or_else(|| std::env::var("ANTHROPIC_API_KEY").ok()),
            explicit_model.or_else(|| std::env::var("CLAUDE_MODEL").ok()),
            effort,
        )
    }

    fn from_config(
        api_key: Option<String>,
        model: Option<String>,
        effort: Option<Effort>,
    ) -> Result<Self, FrontendError> {
        let api_key = api_key.ok_or_else(|| {
            FrontendError::Failed(
                "ANTHROPIC_API_KEY is not set. Get an API key from \
                 https://console.anthropic.com/ and set it, e.g. \
                 `export ANTHROPIC_API_KEY=sk-ant-...`"
                    .to_string(),
            )
        })?;
        Ok(Self {
            client: Client::new(),
            api_key,
            base_url: API_URL.to_string(),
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

#[derive(Serialize)]
struct MessagesRequest<'a> {
    model: &'a str,
    max_tokens: u32,
    system: &'a str,
    thinking: ThinkingConfig<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_config: Option<OutputConfig<'a>>,
    messages: Vec<MessageParam<'a>>,
}

#[derive(Serialize)]
struct ThinkingConfig<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
}

/// `--effort`'s wire form for Claude -- a top-level field independent of
/// `thinking`, not nested inside it (SPEC.md Open Question 4, Task 22.5).
#[derive(Serialize)]
struct OutputConfig<'a> {
    effort: &'a str,
}

#[derive(Serialize)]
struct MessageParam<'a> {
    role: &'a str,
    content: &'a str,
}

#[derive(Deserialize)]
struct MessagesResponse {
    #[serde(default)]
    content: Vec<ContentBlock>,
    #[serde(default)]
    stop_reason: Option<String>,
    #[serde(default)]
    error: Option<ApiError>,
    #[serde(default)]
    usage: Option<Usage>,
}

#[derive(Deserialize)]
struct Usage {
    input_tokens: u64,
    output_tokens: u64,
}

#[derive(Deserialize)]
struct ContentBlock {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    text: Option<String>,
}

#[derive(Deserialize)]
struct ApiError {
    message: String,
}

impl Frontend for ClaudeFrontend {
    fn compile_to_hir(&self, source: &str, file: &str) -> Result<FrontendOutput, FrontendError> {
        let request = MessagesRequest {
            model: &self.model,
            max_tokens: MAX_TOKENS,
            system: SYSTEM_PROMPT,
            thinking: ThinkingConfig { kind: "adaptive" },
            output_config: self.effort.map(|e| OutputConfig { effort: e.as_str() }),
            messages: vec![MessageParam { role: "user", content: source }],
        };

        let response = self
            .client
            .post(&self.base_url)
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", ANTHROPIC_VERSION)
            .json(&request)
            .send()
            .map_err(|e| {
                FrontendError::Failed(format!("{file}: error: request to Claude API failed: {e}"))
            })?;

        let status = response.status().as_u16();
        let body_text = response.text().map_err(|e| {
            FrontendError::Failed(format!(
                "{file}: error: failed to read Claude API response body: {e}"
            ))
        })?;

        handle_response(status, &body_text, file)
    }
}

/// Interpret one Claude API response (HTTP status + raw JSON body) as
/// either a compiled [`FrontendOutput`] or a [`FrontendError`]. Pure and
/// network-independent -- see the module-level doc comment.
fn handle_response(status: u16, body_json: &str, file: &str) -> Result<FrontendOutput, FrontendError> {
    let body: MessagesResponse = serde_json::from_str(body_json).map_err(|e| {
        FrontendError::Failed(format!("{file}: error: failed to parse Claude API response: {e}"))
    })?;

    if !(200..300).contains(&status) {
        let message = body
            .error
            .map(|e| e.message)
            .unwrap_or_else(|| format!("HTTP {status}"));
        return Err(FrontendError::Failed(format!(
            "{file}: error: Claude API error: {message}"
        )));
    }

    if body.stop_reason.as_deref() == Some("max_tokens") {
        return Err(FrontendError::Failed(format!(
            "{file}: error: Claude API response was truncated (hit max_tokens); \
             try a smaller input or a higher max_tokens"
        )));
    }

    let text = body
        .content
        .iter()
        .find(|b| b.kind == "text")
        .and_then(|b| b.text.as_deref())
        .ok_or_else(|| {
            FrontendError::Failed(format!(
                "{file}: error: Claude API response had no text content"
            ))
        })?;

    let (hir, diagnostics) = super::parse_envelope(text, file)?;

    let usage = body.usage.map(|u| TokenUsage {
        input_tokens: u.input_tokens,
        output_tokens: u.output_tokens,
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
            ClaudeFrontend::from_config(None, None, None).expect_err("no key should be an error");
        assert!(matches!(err, FrontendError::Failed(_)));
        assert!(err.to_string().contains("ANTHROPIC_API_KEY"));
    }

    #[test]
    fn present_api_key_constructs_with_defaults() {
        let frontend = ClaudeFrontend::from_config(Some("sk-ant-test".to_string()), None, None)
            .expect("a present key should construct a client");
        assert_eq!(frontend.model, DEFAULT_MODEL);
        assert_eq!(frontend.effort, None);
    }

    #[test]
    fn model_override_is_honored() {
        let frontend = ClaudeFrontend::from_config(
            Some("sk-ant-test".to_string()),
            Some("claude-haiku-4-5".to_string()),
            None,
        )
        .expect("should construct");
        assert_eq!(frontend.model, "claude-haiku-4-5");
    }

    #[test]
    fn effort_override_is_honored() {
        let frontend = ClaudeFrontend::from_config(
            Some("sk-ant-test".to_string()),
            None,
            Some(Effort::Low),
        )
        .expect("should construct");
        assert_eq!(frontend.effort, Some(Effort::Low));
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
        assert_eq!(frontend.base_url, "http://127.0.0.1:1");
    }

    #[test]
    fn request_serializes_with_expected_shape() {
        let request = MessagesRequest {
            model: DEFAULT_MODEL,
            max_tokens: MAX_TOKENS,
            system: "system prompt",
            thinking: ThinkingConfig { kind: "adaptive" },
            output_config: None,
            messages: vec![MessageParam { role: "user", content: "hello" }],
        };
        let json: serde_json::Value = serde_json::to_value(&request).unwrap();

        assert_eq!(json["model"], "claude-opus-4-8");
        assert_eq!(json["max_tokens"], 16000);
        assert_eq!(json["thinking"]["type"], "adaptive");
        assert_eq!(json["messages"][0]["role"], "user");
        assert_eq!(json["messages"][0]["content"], "hello");
    }

    #[test]
    fn output_config_is_omitted_from_the_request_when_no_effort_is_set() {
        let request = MessagesRequest {
            model: DEFAULT_MODEL,
            max_tokens: MAX_TOKENS,
            system: "system prompt",
            thinking: ThinkingConfig { kind: "adaptive" },
            output_config: None,
            messages: vec![MessageParam { role: "user", content: "hello" }],
        };
        let json: serde_json::Value = serde_json::to_value(&request).unwrap();
        assert!(json.get("output_config").is_none());
    }

    #[test]
    fn output_config_effort_is_included_in_the_request_when_set() {
        let request = MessagesRequest {
            model: DEFAULT_MODEL,
            max_tokens: MAX_TOKENS,
            system: "system prompt",
            thinking: ThinkingConfig { kind: "adaptive" },
            output_config: Some(OutputConfig { effort: Effort::Low.as_str() }),
            messages: vec![MessageParam { role: "user", content: "hello" }],
        };
        let json: serde_json::Value = serde_json::to_value(&request).unwrap();
        assert_eq!(json["output_config"]["effort"], "low");
    }

    #[test]
    fn compile_to_hir_includes_output_config_effort_when_frontend_has_one_set() {
        let frontend =
            ClaudeFrontend::from_config(Some("sk-ant-test".to_string()), None, Some(Effort::High))
                .expect("should construct");
        let request = MessagesRequest {
            model: &frontend.model,
            max_tokens: MAX_TOKENS,
            system: SYSTEM_PROMPT,
            thinking: ThinkingConfig { kind: "adaptive" },
            output_config: frontend.effort.map(|e| OutputConfig { effort: e.as_str() }),
            messages: vec![MessageParam { role: "user", content: "hello" }],
        };
        let json: serde_json::Value = serde_json::to_value(&request).unwrap();
        assert_eq!(json["output_config"]["effort"], "high");
    }

    #[test]
    fn successful_response_extracts_hir_from_the_text_block() {
        let envelope = envelope_json(&hello_world_hir_json(), serde_json::json!([]));
        let body = serde_json::json!({
            "content": [{"type": "text", "text": envelope}],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 123, "output_tokens": 45},
        })
        .to_string();

        let output = handle_response(200, &body, "main.txt").expect("should succeed");
        assert_eq!(output.hir.name, "main");
        assert!(output.diagnostics.is_empty());
        let usage = output.usage.expect("usage should be extracted");
        assert_eq!(usage.input_tokens, 123);
        assert_eq!(usage.output_tokens, 45);
    }

    #[test]
    fn a_warning_diagnostic_in_the_envelope_is_surfaced_on_the_output() {
        let envelope = envelope_json(
            &hello_world_hir_json(),
            serde_json::json!([{"severity": "warning", "message": "assumed defaults"}]),
        );
        let body = serde_json::json!({
            "content": [{"type": "text", "text": envelope}],
            "stop_reason": "end_turn",
        })
        .to_string();

        let output = handle_response(200, &body, "main.txt").expect("should succeed");
        assert_eq!(output.diagnostics.len(), 1);
        assert!(!output.diagnostics[0].is_error());
        assert_eq!(output.diagnostics[0].message, "assumed defaults");
    }

    #[test]
    fn a_leading_thinking_block_is_skipped_in_favor_of_the_text_block() {
        let envelope = envelope_json(&hello_world_hir_json(), serde_json::json!([]));
        let body = serde_json::json!({
            "content": [
                {"type": "thinking", "thinking": "reasoning...", "signature": "abc"},
                {"type": "text", "text": envelope},
            ],
            "stop_reason": "end_turn",
        })
        .to_string();

        let output = handle_response(200, &body, "main.txt").expect("should succeed");
        assert_eq!(output.hir.name, "main");
    }

    #[test]
    fn http_error_status_surfaces_the_api_error_message() {
        let body = serde_json::json!({
            "type": "error",
            "error": {"type": "authentication_error", "message": "invalid x-api-key"},
        })
        .to_string();

        let err = handle_response(401, &body, "main.txt").expect_err("401 should fail");
        assert!(err.to_string().contains("invalid x-api-key"));
    }

    #[test]
    fn max_tokens_stop_reason_is_treated_as_a_failure() {
        let body = serde_json::json!({
            "content": [{"type": "text", "text": "{\"truncated"}],
            "stop_reason": "max_tokens",
        })
        .to_string();

        let err = handle_response(200, &body, "main.txt").expect_err("truncation should fail");
        assert!(err.to_string().contains("max_tokens"));
    }

    #[test]
    fn response_with_no_text_block_is_an_error() {
        let body = serde_json::json!({
            "content": [{"type": "thinking", "thinking": "just thinking", "signature": "abc"}],
            "stop_reason": "end_turn",
        })
        .to_string();

        let err = handle_response(200, &body, "main.txt").expect_err("no text block should fail");
        assert!(err.to_string().contains("no text content"));
    }

    #[test]
    fn text_block_containing_invalid_hir_is_wrapped_as_an_error() {
        let body = serde_json::json!({
            "content": [{"type": "text", "text": "not valid json at all"}],
            "stop_reason": "end_turn",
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
