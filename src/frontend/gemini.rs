//! `GeminiFrontend` -- a [`Frontend`] backed by Google's Gemini
//! `generateContent` API.
//!
//! Follows the same shape as `claude.rs`/`openai.rs`: `compile_to_hir` is a
//! thin, largely untested network seam; `handle_response` is a pure
//! function over `(status, response_body_json)` that does all the actual
//! deciding, so every error path is unit-tested with canned JSON and no
//! live API key.

use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};

use super::{
    Effort, Frontend, FrontendError, FrontendOutput, ModelInfo, SkeletonOutput, TokenUsage,
};
use crate::hir::ModuleSkeleton;

const DEFAULT_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta";
/// Configurable via `GEMINI_MODEL` -- Gemini's model lineup moves faster
/// than this file does.
const DEFAULT_MODEL: &str = "gemini-2.5-pro";

/// Known model(s) for `--list-models`. Live when `api_key` is given (a real
/// call to Gemini's own `models.list` endpoint); falls back to a single
/// hardcoded default entry with no key, so `--list-models` still works with
/// zero configuration.
pub fn known_models(api_key: Option<&str>) -> Result<Vec<ModelInfo>, FrontendError> {
    let Some(api_key) = api_key else {
        return Ok(vec![default_model_info()]);
    };
    let client = Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| FrontendError::Failed(format!("failed to build client: {e}")))?;
    let url = format!(
        "{}/models?key={api_key}",
        DEFAULT_BASE_URL.trim_end_matches('/')
    );
    let response = client.get(url).send().map_err(|e| {
        FrontendError::Failed(format!(
            "request to Gemini models list failed: {}",
            e.without_url()
        ))
    })?;
    let status = response.status().as_u16();
    let body_text = super::read_response_body(response, "list-models")?;
    parse_models_list(status, &body_text)
}

fn default_model_info() -> ModelInfo {
    ModelInfo {
        name: DEFAULT_MODEL.to_string(),
        description: "Default Gemini model used by naturalc's front end (no API key set -- \
                       pass --api-key or set GEMINI_API_KEY to list live models)"
            .to_string(),
    }
}

#[derive(Deserialize)]
struct ListModelsResponse {
    #[serde(default)]
    models: Vec<GeminiModel>,
}

#[derive(Deserialize)]
struct GeminiModel {
    name: String,
    #[serde(rename = "displayName", default)]
    display_name: String,
    #[serde(rename = "supportedGenerationMethods", default)]
    supported_generation_methods: Vec<String>,
}

/// Parses Gemini's `models.list` response into [`ModelInfo`]s -- pure, so
/// every shape (success, an API error, malformed JSON) is unit-testable
/// with canned text, no live network call. Only models supporting
/// `generateContent` are kept (the list includes embedding/other-method-
/// only models this compiler never calls); each model's `"models/"` name
/// prefix is stripped so the printed name matches what `--model` expects.
fn parse_models_list(status: u16, body: &str) -> Result<Vec<ModelInfo>, FrontendError> {
    if status != 200 {
        let message = serde_json::from_str::<serde_json::Value>(body)
            .ok()
            .and_then(|v| v.get("error")?.get("message")?.as_str().map(str::to_string))
            .unwrap_or_else(|| body.to_string());
        return Err(FrontendError::Failed(format!(
            "Gemini API error: {message} (HTTP {status})"
        )));
    }
    let parsed: ListModelsResponse = serde_json::from_str(body).map_err(|e| {
        FrontendError::Failed(format!("failed to parse Gemini models list response: {e}"))
    })?;
    Ok(parsed
        .models
        .into_iter()
        .filter(|m| {
            m.supported_generation_methods
                .iter()
                .any(|m| m == "generateContent")
        })
        .map(|m| ModelInfo {
            name: m
                .name
                .strip_prefix("models/")
                .unwrap_or(&m.name)
                .to_string(),
            description: m.display_name,
        })
        .collect())
}

#[derive(Debug)]
pub struct GeminiFrontend {
    client: Client,
    api_key: String,
    base_url: String,
    model: String,
    effort: Option<Effort>,
    /// `-v`: print each raw model reply, and its thinking trace when one
    /// comes back (only requested/returned when `effort` is set), to
    /// stderr as each call completes. See `super::print_verbose_reply`.
    verbose: bool,
    /// This run's composed system prompt (`prompt::build_system_prompt`).
    system_prompt: String,
}

impl GeminiFrontend {
    /// Construct a client using `explicit_key` if given (from `--api-key`),
    /// otherwise `GEMINI_API_KEY` from the environment; `explicit_model`
    /// (from `--model`) takes precedence over `GEMINI_MODEL` from the
    /// environment. `effort` (from `--effort`) is threaded into every
    /// request's `generationConfig.thinkingConfig.thinkingBudget` field if
    /// given.
    pub fn from_env(
        explicit_key: Option<String>,
        explicit_model: Option<String>,
        effort: Option<Effort>,
        verbose: bool,
        system_prompt: String,
    ) -> Result<Self, FrontendError> {
        Self::from_config(
            explicit_key.or_else(|| std::env::var("GEMINI_API_KEY").ok()),
            explicit_model.or_else(|| std::env::var("GEMINI_MODEL").ok()),
            effort,
            verbose,
            system_prompt,
        )
    }

    fn from_config(
        api_key: Option<String>,
        model: Option<String>,
        effort: Option<Effort>,
        verbose: bool,
        system_prompt: String,
    ) -> Result<Self, FrontendError> {
        let api_key = api_key.ok_or_else(|| {
            FrontendError::Failed(
                "GEMINI_API_KEY is not set. Get an API key from \
                 https://aistudio.google.com/apikey and set it, e.g. \
                 `export GEMINI_API_KEY=...`"
                    .to_string(),
            )
        })?;
        Ok(Self {
            client: Client::builder()
                .connect_timeout(std::time::Duration::from_secs(10))
                .timeout(std::time::Duration::from_secs(300))
                .build()
                .map_err(|e| FrontendError::Failed(format!("failed to build client: {e}")))?,
            api_key,
            base_url: DEFAULT_BASE_URL.to_string(),
            model: model.unwrap_or_else(|| DEFAULT_MODEL.to_string()),
            effort,
            verbose,
            system_prompt,
        })
    }

    /// Dev/test hook: point at a different base URL (e.g. a local stub).
    #[cfg(test)]
    fn with_base_url(api_key: impl Into<String>, base_url: impl Into<String>) -> Self {
        Self {
            client: Client::builder().build().unwrap(),
            api_key: api_key.into(),
            base_url: base_url.into(),
            model: DEFAULT_MODEL.to_string(),
            verbose: false,
            effort: None,
            system_prompt: super::build_system_prompt(&[]),
        }
    }
}

/// Gemini takes the API key as a query parameter rather than a header.
fn generate_content_url(base_url: &str, model: &str, api_key: &str) -> String {
    format!(
        "{}/models/{model}:generateContent?key={api_key}",
        base_url.trim_end_matches('/')
    )
}

#[derive(Serialize)]
struct GenerateContentRequest<'a> {
    contents: Vec<Content<'a>>,
    #[serde(rename = "systemInstruction")]
    system_instruction: SystemInstruction<'a>,
    #[serde(rename = "generationConfig")]
    generation_config: GenerationConfig,
}

/// Forces Gemini to reply with a bare JSON document -- no markdown code
/// fences, no leading/trailing prose -- instead of relying solely on the
/// prompt's own instruction to that effect (models don't always follow it).
#[derive(Serialize)]
struct GenerationConfig {
    #[serde(rename = "responseMimeType")]
    response_mime_type: &'static str,
    #[serde(rename = "thinkingConfig", skip_serializing_if = "Option::is_none")]
    thinking_config: Option<ThinkingConfig>,
}

/// `--effort`'s wire form for Gemini (SPEC.md Open Question 4, Task 22.5;
/// per-model resolution added in Task 38, SPEC.md "Provider Registry").
/// 2.5-generation models (the default, `gemini-2.5-pro`) take a numeric
/// `thinkingBudget`; 3-generation models take a named `thinkingLevel`
/// instead -- mutually exclusive, only one is ever `Some`.
#[derive(Serialize)]
struct ThinkingConfig {
    #[serde(rename = "thinkingBudget", skip_serializing_if = "Option::is_none")]
    thinking_budget: Option<u32>,
    #[serde(rename = "thinkingLevel", skip_serializing_if = "Option::is_none")]
    thinking_level: Option<&'static str>,
    /// Asks Gemini to actually return its thinking trace as `thought:
    /// true`-marked parts (see `ResponsePart`), instead of just spending
    /// the budget silently -- only meaningful (and only set) alongside an
    /// actual `effort`; surfaced under `-v` via `super::print_verbose_reply`.
    #[serde(rename = "includeThoughts", skip_serializing_if = "Option::is_none")]
    include_thoughts: Option<bool>,
}

/// Whether `model` belongs to Gemini's 3-generation lineup, which takes
/// `thinkingConfig.thinkingLevel` (a named string) instead of 2.5-
/// generation's numeric `thinkingBudget`. A plain prefix match on the
/// resolved model name -- no live capability-discovery call, so an
/// unrecognized/future model name falls back to the numeric-budget shape
/// (today's behavior), never a regression for a model this can't classify.
fn is_gemini_3_generation(model: &str) -> bool {
    model.starts_with("gemini-3")
}

/// Builds the `thinkingConfig` for `effort`, resolved against `model`. Pure
/// and independent of any particular `GeminiFrontend` instance, so tests can
/// exercise every `(effort, model)` combination without a network call.
fn thinking_config_for(effort: Option<Effort>, model: &str) -> Option<ThinkingConfig> {
    let effort = effort?;
    Some(if is_gemini_3_generation(model) {
        ThinkingConfig {
            thinking_budget: None,
            thinking_level: Some(effort.as_gemini_thinking_level()),
            include_thoughts: Some(true),
        }
    } else {
        ThinkingConfig {
            thinking_budget: Some(effort.as_gemini_thinking_budget()),
            thinking_level: None,
            include_thoughts: Some(true),
        }
    })
}

#[derive(Serialize)]
struct Content<'a> {
    role: &'a str,
    parts: Vec<Part<'a>>,
}

#[derive(Serialize)]
struct Part<'a> {
    text: &'a str,
}

#[derive(Serialize)]
struct SystemInstruction<'a> {
    parts: Vec<Part<'a>>,
}

#[derive(Default, Deserialize)]
struct GenerateContentResponse {
    #[serde(default)]
    candidates: Vec<Candidate>,
    #[serde(default)]
    error: Option<ApiError>,
    #[serde(rename = "usageMetadata", default)]
    usage_metadata: Option<UsageMetadata>,
}

#[derive(Deserialize)]
struct UsageMetadata {
    #[serde(rename = "promptTokenCount")]
    prompt_token_count: u64,
    #[serde(rename = "candidatesTokenCount")]
    candidates_token_count: u64,
    /// Counted apart from the candidates, but billed as output.
    #[serde(rename = "thoughtsTokenCount", default)]
    thoughts_token_count: u64,
    /// Part of `prompt_token_count`, not in addition to it.
    #[serde(rename = "cachedContentTokenCount", default)]
    cached_content_token_count: u64,
}

#[derive(Deserialize)]
struct Candidate {
    #[serde(default)]
    content: Option<CandidateContent>,
    #[serde(rename = "finishReason", default)]
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct CandidateContent {
    #[serde(default)]
    parts: Vec<ResponsePart>,
}

#[derive(Deserialize)]
struct ResponsePart {
    #[serde(default)]
    text: Option<String>,
    /// `true` on a thinking-trace part (only present when
    /// `ThinkingConfig::include_thoughts` was set) -- distinguishes it
    /// from the actual final-answer part, which never carries this field.
    #[serde(default)]
    thought: Option<bool>,
}

#[derive(Deserialize)]
struct ApiError {
    message: String,
}

impl GeminiFrontend {
    fn send(&self, user_message: &str, file: &str) -> Result<(u16, String), FrontendError> {
        let request = GenerateContentRequest {
            contents: vec![Content {
                role: "user",
                parts: vec![Part { text: user_message }],
            }],
            system_instruction: SystemInstruction {
                parts: vec![Part {
                    text: &self.system_prompt,
                }],
            },
            generation_config: GenerationConfig {
                response_mime_type: "application/json",
                thinking_config: thinking_config_for(self.effort, &self.model),
            },
        };

        let url = generate_content_url(&self.base_url, &self.model, &self.api_key);

        let response = self.client.post(url).json(&request).send().map_err(|e| {
            let (timed_out, connecting) = (e.is_timeout(), e.is_connect());
            let message = format!(
                "{file}: error: request to Gemini API failed: {}",
                e.without_url()
            );
            super::send_failure(timed_out, connecting, message)
        })?;

        let status = response.status().as_u16();
        let wait = super::retry_after(response.headers());
        let body_text = super::read_response_body(response, file)?;
        super::honour_retry_after(wait, extract_text(status, &body_text, file))?;
        Ok((status, body_text))
    }
}

impl Frontend for GeminiFrontend {
    fn compile_to_skeleton(
        &self,
        source: &str,
        file: &str,
        other_skeletons: &[ModuleSkeleton],
    ) -> Result<SkeletonOutput, FrontendError> {
        let message = super::skeleton_request_message(source, other_skeletons);
        let (status, body_text) = self.send(&message, file)?;
        handle_skeleton_response(status, &body_text, file, self.verbose)
    }

    fn compile_to_hir(
        &self,
        source: &str,
        file: &str,
        other_skeletons: &[ModuleSkeleton],
    ) -> Result<FrontendOutput, FrontendError> {
        let message = super::body_request_message(source, other_skeletons);
        let (status, body_text) = self.send(&message, file)?;
        handle_response(status, &body_text, file, self.verbose)
    }

    /// Reuses `send`/`handle_skeleton_response` exactly -- only
    /// `repair_request_message` differs from `skeleton_request_message`'s
    /// user turn; `SYSTEM_PROMPT` is still sent as `send`'s
    /// `system_instruction`, unchanged.
    fn repair_skeleton(
        &self,
        source: &str,
        file: &str,
        prior_reply: &str,
        diagnostics: &[String],
        other_skeletons: &[ModuleSkeleton],
    ) -> Result<SkeletonOutput, FrontendError> {
        let message =
            super::repair_request_message(source, prior_reply, diagnostics, other_skeletons);
        let (status, body_text) = self.send(&message, file)?;
        handle_skeleton_response(status, &body_text, file, self.verbose)
    }

    /// Same rationale as [`Self::repair_skeleton`], one pass later.
    fn repair_hir(
        &self,
        source: &str,
        file: &str,
        other_skeletons: &[ModuleSkeleton],
        prior_reply: &str,
        diagnostics: &[String],
    ) -> Result<FrontendOutput, FrontendError> {
        let message =
            super::repair_request_message(source, prior_reply, diagnostics, other_skeletons);
        let (status, body_text) = self.send(&message, file)?;
        handle_response(status, &body_text, file, self.verbose)
    }
}

/// Status/finishReason handling shared by [`handle_response`] and
/// [`handle_skeleton_response`] -- they differ only in which
/// envelope-parsing function turns the returned text into a
/// [`FrontendOutput`] vs a [`SkeletonOutput`]. The final-answer part is
/// the first part *not* marked `thought: true`; every `thought: true`
/// part's text is joined separately as the reasoning trace (only present
/// at all when `ThinkingConfig::include_thoughts` was set, i.e. `effort`
/// was given) -- purely for `-v` display via `super::print_verbose_reply`,
/// never touches parsing/validation.
fn extract_text(
    status: u16,
    body_json: &str,
    file: &str,
) -> Result<(String, Option<TokenUsage>, Option<String>), FrontendError> {
    let body: GenerateContentResponse = match serde_json::from_str(body_json) {
        Ok(body) => body,
        // A proxy's HTML 502 page, say: the status alone decides below.
        Err(_) if !(200..300).contains(&status) => Default::default(),
        Err(e) => {
            return Err(FrontendError::Failed(format!(
                "{file}: error: failed to parse Gemini API response: {e}"
            )));
        }
    };

    if !(200..300).contains(&status) {
        let message = body
            .error
            .map(|e| e.message)
            .unwrap_or_else(|| format!("HTTP {status}"));
        if status == 408 || status == 429 || status >= 500 {
            return Err(FrontendError::Retryable(format!(
                "{file}: error: Gemini API error: {message} (HTTP {status})"
            )));
        }
        return Err(FrontendError::Failed(format!(
            "{file}: error: Gemini API error: {message}"
        )));
    }

    let candidate = body.candidates.into_iter().next().ok_or_else(|| {
        FrontendError::Failed(format!(
            "{file}: error: Gemini API response had no candidates"
        ))
    })?;

    if candidate.finish_reason.as_deref() == Some("MAX_TOKENS") {
        return Err(FrontendError::Failed(format!(
            "{file}: error: Gemini API response was truncated (finishReason=MAX_TOKENS); \
             try a smaller input or a higher token limit"
        )));
    }

    let parts = candidate.content.map(|c| c.parts).unwrap_or_default();

    let thinking: Vec<String> = parts
        .iter()
        .filter(|p| p.thought == Some(true))
        .filter_map(|p| p.text.clone())
        .collect();
    let thinking = if thinking.is_empty() {
        None
    } else {
        Some(thinking.join("\n"))
    };

    let text = parts
        .into_iter()
        .find(|p| p.thought != Some(true))
        .and_then(|p| p.text)
        .ok_or_else(|| {
            FrontendError::Failed(format!(
                "{file}: error: Gemini API response had no text content"
            ))
        })?;

    let usage = body.usage_metadata.map(|u| TokenUsage {
        input_tokens: u.prompt_token_count,
        output_tokens: u.candidates_token_count + u.thoughts_token_count,
        cached_input_tokens: u.cached_content_token_count,
    });

    Ok((text, usage, thinking))
}

/// Interpret one Gemini response as either a compiled [`FrontendOutput`] or
/// a [`FrontendError`]. Network-independent -- see the module-level doc
/// comment. `verbose` (if true) prints the raw reply, and any real
/// thinking trace the response carried, to stderr via
/// `super::print_verbose_reply` as its only side effect.
fn handle_response(
    status: u16,
    body_json: &str,
    file: &str,
    verbose: bool,
) -> Result<FrontendOutput, FrontendError> {
    let (text, usage, thinking) = extract_text(status, body_json, file)?;
    if verbose {
        super::print_verbose_reply(file, &text, thinking.as_deref(), usage);
    }
    let (hir, diagnostics) = super::parse_envelope(&text, file).map_err(|e| e.with_usage(usage))?;
    Ok(FrontendOutput {
        hir,
        diagnostics,
        usage,
    })
}

/// Pass 1's counterpart to [`handle_response`]: same status/finishReason
/// handling, parses the reply into a [`ModuleSkeleton`] instead of a full
/// [`Module`].
fn handle_skeleton_response(
    status: u16,
    body_json: &str,
    file: &str,
    verbose: bool,
) -> Result<SkeletonOutput, FrontendError> {
    let (text, usage, thinking) = extract_text(status, body_json, file)?;
    if verbose {
        super::print_verbose_reply(file, &text, thinking.as_deref(), usage);
    }
    let (skeleton, diagnostics) =
        super::parse_skeleton_envelope(&text, file).map_err(|e| e.with_usage(usage))?;
    Ok(SkeletonOutput {
        skeleton,
        diagnostics,
        usage,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hello_world_hir_json() -> String {
        std::fs::read_to_string("tests/fixtures/hello_world.nir").expect("fixture should exist")
    }

    /// Wraps a bare HIR JSON string in the `{diagnostics, hir}` envelope
    /// [`parse_envelope`](super::super::parse_envelope) expects.
    fn envelope_json(hir_json: &str, diagnostics: serde_json::Value) -> String {
        let hir: serde_json::Value = serde_json::from_str(hir_json).unwrap();
        serde_json::json!({ "diagnostics": diagnostics, "hir": hir }).to_string()
    }

    #[test]
    fn missing_api_key_fails_fast_with_a_helpful_message() {
        let err = GeminiFrontend::from_config(
            None,
            None,
            None,
            false,
            crate::frontend::build_system_prompt(&[]),
        )
        .expect_err("no key should error");
        assert!(matches!(err, FrontendError::Failed(_)));
        assert!(err.to_string().contains("GEMINI_API_KEY"));
    }

    #[test]
    fn present_api_key_constructs_with_defaults() {
        let frontend = GeminiFrontend::from_config(
            Some("test-key".to_string()),
            None,
            None,
            false,
            crate::frontend::build_system_prompt(&[]),
        )
        .expect("a present key should construct a client");
        assert_eq!(frontend.base_url, DEFAULT_BASE_URL);
        assert_eq!(frontend.model, DEFAULT_MODEL);
        assert_eq!(frontend.effort, None);
    }

    #[test]
    fn model_override_is_honored() {
        let frontend = GeminiFrontend::from_config(
            Some("test-key".to_string()),
            Some("gemini-flash".to_string()),
            None,
            false,
            crate::frontend::build_system_prompt(&[]),
        )
        .expect("should construct");
        assert_eq!(frontend.model, "gemini-flash");
    }

    #[test]
    fn effort_override_is_honored() {
        let frontend = GeminiFrontend::from_config(
            Some("test-key".to_string()),
            None,
            Some(Effort::High),
            false,
            crate::frontend::build_system_prompt(&[]),
        )
        .expect("should construct");
        assert_eq!(frontend.effort, Some(Effort::High));
    }

    #[test]
    fn known_models_falls_back_to_the_default_with_no_api_key() {
        let models = known_models(None).expect("fallback listing never fails");
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].name, DEFAULT_MODEL);
        assert!(!models[0].description.is_empty());
    }

    #[test]
    fn parse_models_list_keeps_only_generate_content_models_and_strips_the_prefix() {
        let body = r#"{
            "models": [
                { "name": "models/gemini-2.5-pro", "displayName": "Gemini 2.5 Pro", "supportedGenerationMethods": ["generateContent"] },
                { "name": "models/embedding-001", "displayName": "Embedding 001", "supportedGenerationMethods": ["embedContent"] },
                { "name": "models/gemini-3-pro-preview", "displayName": "Gemini 3 Pro Preview", "supportedGenerationMethods": ["generateContent", "countTokens"] }
            ]
        }"#;
        let models = parse_models_list(200, body).expect("should parse");
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].name, "gemini-2.5-pro");
        assert_eq!(models[0].description, "Gemini 2.5 Pro");
        assert_eq!(models[1].name, "gemini-3-pro-preview");
    }

    #[test]
    fn parse_models_list_surfaces_a_non_200_status_as_a_clear_error() {
        let body = r#"{"error": {"message": "API key not valid"}}"#;
        let err = parse_models_list(400, body).expect_err("should fail");
        let message = err.to_string();
        assert!(message.contains("API key not valid"));
        assert!(message.contains("400"));
    }

    #[test]
    fn with_base_url_is_injectable_for_tests() {
        let frontend = GeminiFrontend::with_base_url("test-key", "http://127.0.0.1:1");
        assert_eq!(frontend.base_url, "http://127.0.0.1:1");
    }

    #[test]
    fn generate_content_url_embeds_model_and_key_regardless_of_trailing_slash() {
        assert_eq!(
            generate_content_url(
                "https://generativelanguage.googleapis.com/v1beta",
                "gemini-2.5-pro",
                "secret"
            ),
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:generateContent?key=secret"
        );
        assert_eq!(
            generate_content_url("http://localhost:8080/", "local-model", "secret"),
            "http://localhost:8080/models/local-model:generateContent?key=secret"
        );
    }

    #[test]
    fn request_serializes_with_expected_shape() {
        let request = GenerateContentRequest {
            contents: vec![Content {
                role: "user",
                parts: vec![Part { text: "hello" }],
            }],
            system_instruction: SystemInstruction {
                parts: vec![Part {
                    text: "system prompt",
                }],
            },
            generation_config: GenerationConfig {
                response_mime_type: "application/json",
                thinking_config: None,
            },
        };
        let json: serde_json::Value = serde_json::to_value(&request).unwrap();

        assert_eq!(json["contents"][0]["role"], "user");
        assert_eq!(json["contents"][0]["parts"][0]["text"], "hello");
        assert_eq!(
            json["systemInstruction"]["parts"][0]["text"],
            "system prompt"
        );
        assert_eq!(
            json["generationConfig"]["responseMimeType"],
            "application/json"
        );
    }

    #[test]
    fn thinking_config_is_omitted_from_the_request_when_no_effort_is_set() {
        let request = GenerateContentRequest {
            contents: vec![Content {
                role: "user",
                parts: vec![Part { text: "hello" }],
            }],
            system_instruction: SystemInstruction {
                parts: vec![Part {
                    text: "system prompt",
                }],
            },
            generation_config: GenerationConfig {
                response_mime_type: "application/json",
                thinking_config: None,
            },
        };
        let json: serde_json::Value = serde_json::to_value(&request).unwrap();
        assert!(json["generationConfig"].get("thinkingConfig").is_none());
    }

    #[test]
    fn thinking_budget_is_included_in_the_request_when_effort_is_set() {
        let request = GenerateContentRequest {
            contents: vec![Content {
                role: "user",
                parts: vec![Part { text: "hello" }],
            }],
            system_instruction: SystemInstruction {
                parts: vec![Part {
                    text: "system prompt",
                }],
            },
            generation_config: GenerationConfig {
                response_mime_type: "application/json",
                thinking_config: Some(ThinkingConfig {
                    thinking_budget: Some(Effort::Medium.as_gemini_thinking_budget()),
                    thinking_level: None,
                    include_thoughts: Some(true),
                }),
            },
        };
        let json: serde_json::Value = serde_json::to_value(&request).unwrap();
        assert_eq!(
            json["generationConfig"]["thinkingConfig"]["thinkingBudget"],
            8192
        );
        assert!(
            json["generationConfig"]["thinkingConfig"]
                .get("thinkingLevel")
                .is_none()
        );
        assert_eq!(
            json["generationConfig"]["thinkingConfig"]["includeThoughts"],
            true
        );
    }

    #[test]
    fn is_gemini_3_generation_matches_only_the_gemini_3_prefix() {
        assert!(is_gemini_3_generation("gemini-3-pro"));
        assert!(is_gemini_3_generation("gemini-3"));
        assert!(!is_gemini_3_generation("gemini-2.5-pro"));
        assert!(!is_gemini_3_generation("gemini-2.5-flash"));
        assert!(!is_gemini_3_generation("some-future-model"));
    }

    #[test]
    fn thinking_config_for_no_effort_is_none_for_either_generation() {
        assert!(thinking_config_for(None, "gemini-2.5-pro").is_none());
        assert!(thinking_config_for(None, "gemini-3-pro").is_none());
    }

    #[test]
    fn thinking_config_for_a_25_generation_model_uses_thinking_budget() {
        let config = thinking_config_for(Some(Effort::Low), "gemini-2.5-pro")
            .expect("effort should produce a thinking config");
        assert_eq!(
            config.thinking_budget,
            Some(Effort::Low.as_gemini_thinking_budget())
        );
        assert_eq!(config.thinking_level, None);
    }

    #[test]
    fn thinking_config_for_a_gemini_3_model_uses_thinking_level() {
        let config = thinking_config_for(Some(Effort::Low), "gemini-3-pro")
            .expect("effort should produce a thinking config");
        assert_eq!(config.thinking_budget, None);
        assert_eq!(
            config.thinking_level,
            Some(Effort::Low.as_gemini_thinking_level())
        );
    }

    #[test]
    fn a_gemini_3_request_with_effort_sends_thinking_level_not_thinking_budget() {
        let config = thinking_config_for(Some(Effort::High), "gemini-3-pro-preview")
            .expect("effort should produce a thinking config");
        let json = serde_json::to_value(&config).unwrap();
        assert_eq!(json["thinkingLevel"], "high");
        assert!(json.get("thinkingBudget").is_none());
    }

    #[test]
    fn a_default_model_request_with_effort_is_unchanged_from_task_23() {
        let config = thinking_config_for(Some(Effort::High), DEFAULT_MODEL)
            .expect("effort should produce a thinking config");
        let json = serde_json::to_value(&config).unwrap();
        assert_eq!(json["thinkingBudget"], 24576);
        assert!(json.get("thinkingLevel").is_none());
    }

    #[test]
    fn successful_response_extracts_hir_from_the_first_part() {
        let envelope = envelope_json(&hello_world_hir_json(), serde_json::json!([]));
        let body = serde_json::json!({
            "candidates": [{
                "content": {"parts": [{"text": envelope}], "role": "model"},
                "finishReason": "STOP",
            }],
            "usageMetadata": {"promptTokenCount": 80, "candidatesTokenCount": 20, "thoughtsTokenCount": 10},
        })
        .to_string();

        let output = handle_response(200, &body, "main.txt", false).expect("should succeed");
        assert_eq!(output.hir.name, "main");
        assert!(output.diagnostics.is_empty());
        let usage = output.usage.expect("usage should be extracted");
        assert_eq!(usage.input_tokens, 80);
        assert_eq!(usage.output_tokens, 30);
    }

    #[test]
    fn a_thought_marked_part_is_skipped_for_the_final_answer_but_collected_separately() {
        let envelope = envelope_json(&hello_world_hir_json(), serde_json::json!([]));
        let body = serde_json::json!({
            "candidates": [{
                "content": {"parts": [
                    {"text": "reasoning about the input...", "thought": true},
                    {"text": envelope},
                ], "role": "model"},
                "finishReason": "STOP",
            }],
        })
        .to_string();

        let (text, _usage, thinking) =
            extract_text(200, &body, "main.txt").expect("should extract");
        assert_eq!(text, envelope);
        assert_eq!(thinking.as_deref(), Some("reasoning about the input..."));

        // The public handle_response entry point picks the same
        // non-thought part -- a thought-marked part never leaks into the
        // parsed HIR.
        let output = handle_response(200, &body, "main.txt", false).expect("should succeed");
        assert_eq!(output.hir.name, "main");
    }

    #[test]
    fn no_thought_marked_part_means_no_thinking_trace() {
        let envelope = envelope_json(&hello_world_hir_json(), serde_json::json!([]));
        let body = serde_json::json!({
            "candidates": [{
                "content": {"parts": [{"text": envelope}], "role": "model"},
                "finishReason": "STOP",
            }],
        })
        .to_string();

        let (_text, _usage, thinking) =
            extract_text(200, &body, "main.txt").expect("should extract");
        assert_eq!(thinking, None);
    }

    #[test]
    fn a_warning_diagnostic_in_the_envelope_is_surfaced_on_the_output() {
        let envelope = envelope_json(
            &hello_world_hir_json(),
            serde_json::json!([{"severity": "warning", "message": "assumed defaults"}]),
        );
        let body = serde_json::json!({
            "candidates": [{
                "content": {"parts": [{"text": envelope}], "role": "model"},
                "finishReason": "STOP",
            }],
        })
        .to_string();

        let output = handle_response(200, &body, "main.txt", false).expect("should succeed");
        assert_eq!(output.diagnostics.len(), 1);
        assert!(!output.diagnostics[0].is_error());
        assert_eq!(output.diagnostics[0].message, "assumed defaults");
    }

    #[test]
    fn http_error_status_surfaces_the_api_error_message() {
        let body = serde_json::json!({
            "error": {"code": 400, "message": "API key not valid", "status": "INVALID_ARGUMENT"},
        })
        .to_string();

        let err = handle_response(400, &body, "main.txt", false).expect_err("400 should fail");
        assert!(err.to_string().contains("API key not valid"));
    }

    #[test]
    fn max_tokens_finish_reason_is_treated_as_a_failure() {
        let body = serde_json::json!({
            "candidates": [{
                "content": {"parts": [{"text": "{\"truncated"}], "role": "model"},
                "finishReason": "MAX_TOKENS",
            }],
        })
        .to_string();

        let err =
            handle_response(200, &body, "main.txt", false).expect_err("truncation should fail");
        assert!(err.to_string().contains("MAX_TOKENS"));
    }

    #[test]
    fn response_with_no_candidates_is_an_error() {
        let body = serde_json::json!({ "candidates": [] }).to_string();

        let err =
            handle_response(200, &body, "main.txt", false).expect_err("no candidates should fail");
        assert!(err.to_string().contains("no candidates"));
    }

    #[test]
    fn response_with_no_parts_is_an_error() {
        let body = serde_json::json!({
            "candidates": [{"content": {"parts": []}, "finishReason": "STOP"}],
        })
        .to_string();

        let err = handle_response(200, &body, "main.txt", false).expect_err("no parts should fail");
        assert!(err.to_string().contains("no text content"));
    }

    #[test]
    fn text_containing_invalid_hir_is_wrapped_as_an_error() {
        let body = serde_json::json!({
            "candidates": [{
                "content": {"parts": [{"text": "not valid json"}], "role": "model"},
                "finishReason": "STOP",
            }],
        })
        .to_string();

        let err =
            handle_response(200, &body, "main.txt", false).expect_err("invalid HIR should fail");
        assert!(err.to_string().contains("main.txt"));
    }

    #[test]
    fn malformed_response_body_is_a_clear_parse_error() {
        let err = handle_response(200, "not even json", "main.txt", false)
            .expect_err("malformed body should fail");
        assert!(err.to_string().contains("failed to parse"));
    }

    fn skeleton_envelope_json(diagnostics: serde_json::Value) -> String {
        serde_json::json!({
            "diagnostics": diagnostics,
            "skeleton": {
                "name": "main",
                "exports": ["add_one"],
                "imports": [],
                "adts": [],
                "functions": [{
                    "name": "add_one",
                    "params": [{"name": "x", "ty": "i64"}],
                    "ret_ty": "i64"
                }]
            }
        })
        .to_string()
    }

    #[test]
    fn successful_skeleton_response_extracts_the_skeleton_from_the_first_part() {
        let envelope = skeleton_envelope_json(serde_json::json!([]));
        let body = serde_json::json!({
            "candidates": [{
                "content": {"parts": [{"text": envelope}], "role": "model"},
                "finishReason": "STOP",
            }],
            "usageMetadata": {"promptTokenCount": 50, "candidatesTokenCount": 15},
        })
        .to_string();

        let output =
            handle_skeleton_response(200, &body, "main.txt", false).expect("should succeed");
        assert_eq!(output.skeleton.name, "main");
        assert_eq!(output.skeleton.functions.len(), 1);
        assert!(output.diagnostics.is_empty());
        let usage = output.usage.expect("usage should be extracted");
        assert_eq!(usage.input_tokens, 50);
        assert_eq!(usage.output_tokens, 15);
    }

    #[test]
    fn skeleton_response_http_error_status_surfaces_the_api_error_message() {
        let body = serde_json::json!({
            "error": {"code": 400, "message": "API key not valid", "status": "INVALID_ARGUMENT"},
        })
        .to_string();

        let err =
            handle_skeleton_response(400, &body, "main.txt", false).expect_err("400 should fail");
        assert!(err.to_string().contains("API key not valid"));
    }

    #[test]
    fn skeleton_response_max_tokens_finish_reason_is_treated_as_a_failure() {
        let body = serde_json::json!({
            "candidates": [{
                "content": {"parts": [{"text": "{\"truncated"}], "role": "model"},
                "finishReason": "MAX_TOKENS",
            }],
        })
        .to_string();

        let err = handle_skeleton_response(200, &body, "main.txt", false)
            .expect_err("truncation should fail");
        assert!(err.to_string().contains("MAX_TOKENS"));
    }

    #[test]
    fn skeleton_response_with_no_candidates_is_an_error() {
        let body = serde_json::json!({ "candidates": [] }).to_string();

        let err = handle_skeleton_response(200, &body, "main.txt", false)
            .expect_err("no candidates should fail");
        assert!(err.to_string().contains("no candidates"));
    }

    #[test]
    fn skeleton_text_containing_invalid_json_is_wrapped_as_an_error() {
        let body = serde_json::json!({
            "candidates": [{
                "content": {"parts": [{"text": "not valid json"}], "role": "model"},
                "finishReason": "STOP",
            }],
        })
        .to_string();

        let err = handle_skeleton_response(200, &body, "main.txt", false)
            .expect_err("invalid skeleton should fail");
        assert!(err.to_string().contains("main.txt"));
    }

    #[test]
    fn skeleton_malformed_response_body_is_a_clear_parse_error() {
        let err = handle_skeleton_response(200, "not even json", "main.txt", false)
            .expect_err("malformed body should fail");
        assert!(err.to_string().contains("failed to parse"));
    }

    #[test]
    fn prompt_cache_reads_are_reported() {
        let body = serde_json::json!({
            "candidates": [{"content": {"parts": [{"text": "{}"}]}}],
            "usageMetadata": {
                "promptTokenCount": 1200,
                "candidatesTokenCount": 3,
                "cachedContentTokenCount": 1000,
            },
        })
        .to_string();

        let (_, usage, _) = extract_text(200, &body, "f").unwrap();

        let usage = usage.unwrap();
        assert_eq!(
            (usage.input_tokens, usage.cached_input_tokens),
            (1200, 1000)
        );
    }

    #[test]
    fn a_rejected_reply_still_reports_what_it_cost() {
        let body = serde_json::json!({
            "candidates": [{"content": {"parts": [{"text": "not json"}]}}],
            "usageMetadata": {"promptTokenCount": 7, "candidatesTokenCount": 3},
        })
        .to_string();

        for error in [
            handle_response(200, &body, "f", false).unwrap_err(),
            handle_skeleton_response(200, &body, "f", false).unwrap_err(),
        ] {
            let FrontendError::InvalidHir { usage, .. } = error else {
                panic!("expected InvalidHir, got {error:?}");
            };
            assert_eq!(
                usage.map(|u| (u.input_tokens, u.output_tokens)),
                Some((7, 3))
            );
        }
    }

    #[test]
    fn an_http_error_with_a_non_json_body_is_still_classified_by_status() {
        for status in [408, 429, 502, 503] {
            let error = handle_response(status, "<html></html>", "f", false).unwrap_err();
            assert!(
                matches!(&error, FrontendError::Retryable(m) if m.contains(&status.to_string())),
                "{status}: {error:?}"
            );
        }
        let error = handle_response(403, "<html></html>", "f", false).unwrap_err();
        assert!(
            matches!(&error, FrontendError::Failed(m) if m.contains("HTTP 403")),
            "{error:?}"
        );
    }
}
