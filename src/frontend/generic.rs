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

use super::{
    Effort, Frontend, FrontendError, FrontendOutput, ModelInfo, SkeletonOutput, TokenUsage,
};
use crate::hir::ModuleSkeleton;

/// Which wire shape a [`ProviderSpec`] speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ApiStyle {
    OpenAiCompatible,
    AnthropicCompatible,
}

/// How `--effort` maps onto a specific provider+model's request. Resolved
/// per (provider, model) rather than fixed per provider -- see
/// `effort_wire_shape`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EffortWireShape {
    /// OpenAI-compatible: a top-level `{"reasoning": {"effort": "..."}}` object.
    ReasoningEffortObject,
    /// Anthropic-compatible (modern models): a top-level
    /// `{"output_config": {"effort": "..."}}` object, independent of `thinking`.
    OutputConfigEffort,
    /// Anthropic-compatible legacy models (e.g. `claude-opus-4-5`): manual
    /// thinking with `thinking: {"type": "enabled", "budget_tokens": N}` --
    /// no `output_config` at all.
    ThinkingBudgetTokens,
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
    /// `-v`: print each raw model reply (and, for Anthropic-compatible
    /// providers, its thinking trace when one comes back) to stderr as
    /// each call completes. See `super::print_verbose_reply`.
    verbose: bool,
    /// This run's composed system prompt (`prompt::build_system_prompt`) --
    /// identical on every call this frontend ever makes, so it's built once
    /// at construction rather than per-request.
    system_prompt: String,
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
        verbose: bool,
        system_prompt: String,
    ) -> Result<Self, FrontendError> {
        let base_url = spec.base_url_env.and_then(|var| std::env::var(var).ok());
        Self::from_config(
            spec,
            explicit_key.or_else(|| std::env::var(spec.api_key_env).ok()),
            base_url,
            explicit_model.or_else(|| std::env::var(spec.model_env).ok()),
            effort,
            verbose,
            system_prompt,
        )
    }

    pub(crate) fn from_config(
        spec: &'static ProviderSpec,
        api_key: Option<String>,
        base_url: Option<String>,
        model: Option<String>,
        effort: Option<Effort>,
        verbose: bool,
        system_prompt: String,
    ) -> Result<Self, FrontendError> {
        let api_key =
            api_key.ok_or_else(|| FrontendError::Failed(spec.missing_api_key_hint.to_string()))?;
        Ok(Self {
            client: Client::builder()
                .connect_timeout(std::time::Duration::from_secs(10))
                .timeout(std::time::Duration::from_secs(300))
                .build()
                .map_err(|e| FrontendError::Failed(format!("failed to build client: {e}")))?,
            api_key,
            base_url: base_url.unwrap_or_else(|| spec.default_base_url.to_string()),
            model: model.unwrap_or_else(|| spec.default_model.to_string()),
            effort,
            spec,
            verbose,
            system_prompt,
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
            client: Client::builder().build().unwrap(),
            api_key: api_key.into(),
            base_url: base_url.into(),
            model: spec.default_model.to_string(),
            effort: None,
            spec,
            verbose: false,
            system_prompt: super::build_system_prompt(&[]),
        }
    }
}

impl Frontend for GenericFrontend {
    fn compile_to_skeleton(
        &self,
        source: &str,
        file: &str,
        other_skeletons: &[ModuleSkeleton],
    ) -> Result<SkeletonOutput, FrontendError> {
        match self.spec.api_style {
            ApiStyle::OpenAiCompatible => {
                self.compile_to_skeleton_openai_compatible(source, file, other_skeletons)
            }
            ApiStyle::AnthropicCompatible => {
                self.compile_to_skeleton_anthropic_compatible(source, file, other_skeletons)
            }
        }
    }

    fn compile_to_hir(
        &self,
        source: &str,
        file: &str,
        other_skeletons: &[ModuleSkeleton],
    ) -> Result<FrontendOutput, FrontendError> {
        match self.spec.api_style {
            ApiStyle::OpenAiCompatible => {
                self.compile_to_hir_openai_compatible(source, file, other_skeletons)
            }
            ApiStyle::AnthropicCompatible => {
                self.compile_to_hir_anthropic_compatible(source, file, other_skeletons)
            }
        }
    }

    fn repair_skeleton(
        &self,
        source: &str,
        file: &str,
        prior_reply: &str,
        diagnostics: &[String],
        other_skeletons: &[ModuleSkeleton],
    ) -> Result<SkeletonOutput, FrontendError> {
        match self.spec.api_style {
            ApiStyle::OpenAiCompatible => self.repair_skeleton_openai_compatible(
                source,
                file,
                prior_reply,
                diagnostics,
                other_skeletons,
            ),
            ApiStyle::AnthropicCompatible => self.repair_skeleton_anthropic_compatible(
                source,
                file,
                prior_reply,
                diagnostics,
                other_skeletons,
            ),
        }
    }

    fn repair_hir(
        &self,
        source: &str,
        file: &str,
        other_skeletons: &[ModuleSkeleton],
        prior_reply: &str,
        diagnostics: &[String],
    ) -> Result<FrontendOutput, FrontendError> {
        match self.spec.api_style {
            ApiStyle::OpenAiCompatible => self.repair_hir_openai_compatible(
                source,
                file,
                other_skeletons,
                prior_reply,
                diagnostics,
            ),
            ApiStyle::AnthropicCompatible => self.repair_hir_anthropic_compatible(
                source,
                file,
                other_skeletons,
                prior_reply,
                diagnostics,
            ),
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

#[derive(Default, Deserialize)]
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
    /// Sends one OpenAI-compatible chat-completions request with
    /// `user_message` as the sole user turn, returning the raw
    /// `(status, body_text)` -- shared by both
    /// `compile_to_skeleton_openai_compatible` and
    /// `compile_to_hir_openai_compatible`, which differ only in what
    /// message they send and how they interpret the response.
    fn send_openai_compatible(
        &self,
        user_message: &str,
        file: &str,
    ) -> Result<(u16, String), FrontendError> {
        let request = ChatCompletionsRequest {
            model: &self.model,
            messages: vec![
                ChatMessage {
                    role: "system",
                    content: &self.system_prompt,
                },
                ChatMessage {
                    role: "user",
                    content: user_message,
                },
            ],
            response_format: ResponseFormat {
                kind: "json_object",
            },
            reasoning: self.effort.and_then(|effort| {
                match effort_wire_shape(self.spec, &self.model) {
                    EffortWireShape::ReasoningEffortObject => Some(ReasoningConfig {
                        effort: effort.as_str(),
                    }),
                    EffortWireShape::OutputConfigEffort | EffortWireShape::ThinkingBudgetTokens => {
                        None
                    }
                }
            }),
        };

        let response = self
            .client
            .post(chat_completions_url(&self.base_url))
            .header("Authorization", format!("Bearer {}", self.api_key))
            .json(&request)
            .send()
            .map_err(|e| {
                let message = format!("{file}: error: request to OpenAI API failed: {e}");
                super::send_failure(e.is_timeout(), e.is_connect(), message)
            })?;

        let status = response.status().as_u16();
        let wait = super::retry_after(response.headers());
        let body_text = super::read_response_body(response, file)?;
        super::honour_retry_after(
            wait,
            extract_openai_compatible_text(status, &body_text, file),
        )?;
        Ok((status, body_text))
    }

    fn compile_to_skeleton_openai_compatible(
        &self,
        source: &str,
        file: &str,
        other_skeletons: &[ModuleSkeleton],
    ) -> Result<SkeletonOutput, FrontendError> {
        let message = super::skeleton_request_message(source, other_skeletons);
        let (status, body_text) = self.send_openai_compatible(&message, file)?;
        handle_skeleton_response_openai_compatible(status, &body_text, file, self.verbose)
    }

    fn compile_to_hir_openai_compatible(
        &self,
        source: &str,
        file: &str,
        other_skeletons: &[ModuleSkeleton],
    ) -> Result<FrontendOutput, FrontendError> {
        let message = super::body_request_message(source, other_skeletons);
        let (status, body_text) = self.send_openai_compatible(&message, file)?;
        handle_response_openai_compatible(status, &body_text, file, self.verbose)
    }

    /// Reuses `send_openai_compatible`/`handle_skeleton_response_openai_compatible`
    /// exactly -- only `repair_request_message` differs from
    /// `skeleton_request_message`'s user turn; the HTTP request/response
    /// machinery (including `SYSTEM_PROMPT` as the system message) is
    /// identical.
    fn repair_skeleton_openai_compatible(
        &self,
        source: &str,
        file: &str,
        prior_reply: &str,
        diagnostics: &[String],
        other_skeletons: &[ModuleSkeleton],
    ) -> Result<SkeletonOutput, FrontendError> {
        let message =
            super::repair_request_message(source, prior_reply, diagnostics, other_skeletons);
        let (status, body_text) = self.send_openai_compatible(&message, file)?;
        handle_skeleton_response_openai_compatible(status, &body_text, file, self.verbose)
    }

    /// Same rationale as [`Self::repair_skeleton_openai_compatible`], one
    /// pass later.
    fn repair_hir_openai_compatible(
        &self,
        source: &str,
        file: &str,
        other_skeletons: &[ModuleSkeleton],
        prior_reply: &str,
        diagnostics: &[String],
    ) -> Result<FrontendOutput, FrontendError> {
        let message =
            super::repair_request_message(source, prior_reply, diagnostics, other_skeletons);
        let (status, body_text) = self.send_openai_compatible(&message, file)?;
        handle_response_openai_compatible(status, &body_text, file, self.verbose)
    }
}

/// Status/choice/truncation handling shared by
/// `handle_response_openai_compatible` and
/// `handle_skeleton_response_openai_compatible` -- they differ only in
/// which envelope-parsing function turns the returned text into a
/// [`FrontendOutput`] vs a [`SkeletonOutput`].
fn extract_openai_compatible_text(
    status: u16,
    body_json: &str,
    file: &str,
) -> Result<(String, Option<TokenUsage>), FrontendError> {
    let body: ChatCompletionsResponse = match serde_json::from_str(body_json) {
        Ok(body) => body,
        // A proxy's HTML 502 page, say: the status alone decides below.
        Err(_) if !(200..300).contains(&status) => Default::default(),
        Err(e) => {
            return Err(FrontendError::Failed(format!(
                "{file}: error: failed to parse OpenAI API response: {e}"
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
                "{file}: error: OpenAI API error: {message} (HTTP {status})"
            )));
        }
        return Err(FrontendError::Failed(format!(
            "{file}: error: OpenAI API error: {message}"
        )));
    }

    let choice = body.choices.into_iter().next().ok_or_else(|| {
        FrontendError::Failed(format!("{file}: error: OpenAI API response had no choices"))
    })?;

    if choice.finish_reason.as_deref() == Some("length") {
        return Err(FrontendError::Failed(format!(
            "{file}: error: OpenAI API response was truncated (finish_reason=length); \
             try a smaller input or a higher token limit"
        )));
    }

    let text = choice.message.content.ok_or_else(|| {
        FrontendError::Failed(format!(
            "{file}: error: OpenAI API response had no text content"
        ))
    })?;

    let usage = body.usage.map(|u| TokenUsage {
        input_tokens: u.prompt_tokens,
        output_tokens: u.completion_tokens,
    });

    Ok((text, usage))
}

/// Interpret one OpenAI-compatible response as either a compiled
/// [`FrontendOutput`] or a [`FrontendError`]. Network-independent, same
/// shape as every other provider's `handle_response` -- `verbose` (if
/// true) prints the raw reply to stderr via `super::print_verbose_reply`
/// as its only side effect. OpenAI's `/v1/chat/completions` doesn't
/// expose a raw reasoning/thinking trace for this compiler to surface
/// (unlike the Anthropic-compatible path below) -- a known gap, not an
/// oversight.
pub(super) fn handle_response_openai_compatible(
    status: u16,
    body_json: &str,
    file: &str,
    verbose: bool,
) -> Result<FrontendOutput, FrontendError> {
    let (text, usage) = extract_openai_compatible_text(status, body_json, file)?;
    if verbose {
        super::print_verbose_reply(file, &text, None, usage);
    }
    let (hir, diagnostics) = super::parse_envelope(&text, file).map_err(|e| e.with_usage(usage))?;
    Ok(FrontendOutput {
        hir,
        diagnostics,
        usage,
    })
}

/// Pass 1's counterpart to [`handle_response_openai_compatible`]: same
/// status/choice/truncation handling, parses the reply into a
/// [`ModuleSkeleton`] instead of a full [`Module`].
pub(super) fn handle_skeleton_response_openai_compatible(
    status: u16,
    body_json: &str,
    file: &str,
    verbose: bool,
) -> Result<SkeletonOutput, FrontendError> {
    let (text, usage) = extract_openai_compatible_text(status, body_json, file)?;
    if verbose {
        super::print_verbose_reply(file, &text, None, usage);
    }
    let (skeleton, diagnostics) =
        super::parse_skeleton_envelope(&text, file).map_err(|e| e.with_usage(usage))?;
    Ok(SkeletonOutput {
        skeleton,
        diagnostics,
        usage,
    })
}

/// Known model(s) for `--list-models`, shared by every `ApiStyle::
/// OpenAiCompatible` provider (OpenAI, xAI, Mistral, and any future one --
/// they all expose the same `GET /models` shape). Live when `api_key` is
/// given; falls back to a single hardcoded default entry (`spec.
/// default_model`) with no key, so `--list-models` still works with zero
/// configuration. Respects `spec.base_url_env`, same as an actual compile.
/// `provider_label` names the provider in the fallback description and any
/// error message (e.g. `"OpenAI"`, `"xAI"`).
pub(super) fn known_models_openai_compatible(
    spec: &ProviderSpec,
    api_key: Option<&str>,
    provider_label: &str,
) -> Result<Vec<ModelInfo>, FrontendError> {
    let Some(api_key) = api_key else {
        return Ok(vec![ModelInfo {
            name: spec.default_model.to_string(),
            description: format!(
                "Default {provider_label} model used by naturalc's front end (no API key set \
                 -- pass --api-key or set {} to list live models)",
                spec.api_key_env
            ),
        }]);
    };
    let base_url = spec
        .base_url_env
        .and_then(|var| std::env::var(var).ok())
        .unwrap_or_else(|| spec.default_base_url.to_string());
    let client = Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| FrontendError::Failed(format!("failed to build client: {e}")))?;
    let url = format!("{}/models", base_url.trim_end_matches('/'));
    let response = client.get(url).bearer_auth(api_key).send().map_err(|e| {
        FrontendError::Failed(format!(
            "request to {provider_label} models list failed: {}",
            e.without_url()
        ))
    })?;
    let status = response.status().as_u16();
    let body_text = super::read_response_body(response, "list-models")?;
    parse_openai_compatible_models_list(status, &body_text, provider_label)
}

/// Non-chat model families an OpenAI-compatible `/v1/models` endpoint may
/// also list (embeddings, audio, image, moderation) -- excluded by
/// substring match on `id`, since this endpoint has no field marking
/// chat-completion capability. A known heuristic, not a guarantee: a
/// future model family this list doesn't name could still slip through.
const NON_CHAT_ID_SUBSTRINGS: &[&str] = &[
    "whisper",
    "tts",
    "dall-e",
    "embed",
    "moderation",
    "davinci-002",
    "babbage-002",
];

#[derive(Deserialize)]
struct OpenAiCompatibleModelsResponse {
    #[serde(default)]
    data: Vec<OpenAiCompatibleModel>,
}

#[derive(Deserialize)]
struct OpenAiCompatibleModel {
    id: String,
    #[serde(default)]
    owned_by: String,
}

/// Parses an OpenAI-compatible `/v1/models` response into [`ModelInfo`]s --
/// pure, so every shape (success, an API error, malformed JSON) is unit-
/// testable with canned text, no live network call.
fn parse_openai_compatible_models_list(
    status: u16,
    body: &str,
    provider_label: &str,
) -> Result<Vec<ModelInfo>, FrontendError> {
    if status != 200 {
        let message = serde_json::from_str::<serde_json::Value>(body)
            .ok()
            .and_then(|v| v.get("error")?.get("message")?.as_str().map(str::to_string))
            .unwrap_or_else(|| body.to_string());
        return Err(FrontendError::Failed(format!(
            "{provider_label} API error: {message} (HTTP {status})"
        )));
    }
    let parsed: OpenAiCompatibleModelsResponse = serde_json::from_str(body).map_err(|e| {
        FrontendError::Failed(format!(
            "failed to parse {provider_label} models list response: {e}"
        ))
    })?;
    Ok(parsed
        .data
        .into_iter()
        .filter(|m| {
            !NON_CHAT_ID_SUBSTRINGS
                .iter()
                .any(|s| m.id.to_ascii_lowercase().contains(s))
        })
        .map(|m| ModelInfo {
            name: m.id,
            description: format!("owned by {}", m.owned_by),
        })
        .collect())
}

const ANTHROPIC_VERSION: &str = "2023-06-01";
const ANTHROPIC_MAX_TOKENS: u32 = 16000;

#[derive(Serialize)]
struct MessagesRequest<'a> {
    model: &'a str,
    max_tokens: u32,
    system: Vec<SystemBlock<'a>>,
    thinking: ThinkingConfig<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_config: Option<OutputConfig<'a>>,
    messages: Vec<MessageParam<'a>>,
}

/// `system` as a one-element content-block array (rather than a plain
/// string) specifically to attach `cache_control` -- `SYSTEM_PROMPT` is
/// identical on every call this frontend ever makes (skeleton, body,
/// every semantic-repair retry), so marking it `"ephemeral"` lets
/// Anthropic serve it from cache instead of re-processing it as fresh
/// input tokens each time. Unlike OpenAI/Gemini (both cache an identical
/// prompt prefix automatically, no request change needed), Anthropic's
/// prompt caching is opt-in via this field.
#[derive(Serialize)]
struct SystemBlock<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    text: &'a str,
    cache_control: CacheControl,
}

#[derive(Serialize)]
struct CacheControl {
    #[serde(rename = "type")]
    kind: &'static str,
}

#[derive(Serialize)]
struct ThinkingConfig<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    budget_tokens: Option<u32>,
}

/// `--effort`'s wire form for `ApiStyle::AnthropicCompatible` (SPEC.md Open
/// Question 4, Task 22.5) -- a top-level field independent of `thinking`,
/// not nested inside it.
#[derive(Serialize)]
struct OutputConfig<'a> {
    effort: &'a str,
}

#[derive(Serialize)]
struct MessageParam<'a> {
    role: &'a str,
    content: &'a str,
}

#[derive(Default, Deserialize)]
struct MessagesResponse {
    #[serde(default)]
    content: Vec<ContentBlock>,
    #[serde(default)]
    stop_reason: Option<String>,
    #[serde(default)]
    error: Option<AnthropicApiError>,
    #[serde(default)]
    usage: Option<AnthropicUsage>,
}

#[derive(Deserialize)]
struct AnthropicUsage {
    /// Only the uncached part: tokens written to or read from the prompt
    /// cache are counted in the two fields below, not here.
    input_tokens: u64,
    #[serde(default)]
    cache_creation_input_tokens: Option<u64>,
    #[serde(default)]
    cache_read_input_tokens: Option<u64>,
    output_tokens: u64,
}

#[derive(Deserialize)]
struct ContentBlock {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    text: Option<String>,
    /// Present on a `"type": "thinking"` block -- Claude's real reasoning
    /// trace, distinct from `text` (which `"thinking"`-typed blocks never
    /// carry). Surfaced under `-v` via `super::print_verbose_reply`.
    #[serde(default)]
    thinking: Option<String>,
}

#[derive(Deserialize)]
struct AnthropicApiError {
    message: String,
}

/// Builds the `thinking` and `output_config` pieces of an Anthropic-
/// compatible request for `effort`, resolved against `shape`. Pure and
/// independent of any particular `GenericFrontend` instance, so tests can
/// exercise every `(effort, shape)` combination without a network call.
fn anthropic_thinking_and_output_config(
    effort: Option<Effort>,
    shape: EffortWireShape,
) -> (ThinkingConfig<'static>, Option<OutputConfig<'static>>) {
    match effort {
        None => (
            ThinkingConfig {
                kind: "adaptive",
                budget_tokens: None,
            },
            None,
        ),
        Some(effort) => match shape {
            EffortWireShape::OutputConfigEffort => (
                ThinkingConfig {
                    kind: "adaptive",
                    budget_tokens: None,
                },
                Some(OutputConfig {
                    effort: effort.as_str(),
                }),
            ),
            EffortWireShape::ThinkingBudgetTokens => (
                ThinkingConfig {
                    kind: "enabled",
                    budget_tokens: Some(effort.as_claude_thinking_budget_tokens()),
                },
                None,
            ),
            EffortWireShape::ReasoningEffortObject => (
                ThinkingConfig {
                    kind: "adaptive",
                    budget_tokens: None,
                },
                None,
            ),
        },
    }
}

impl GenericFrontend {
    fn send_anthropic_compatible(
        &self,
        user_message: &str,
        file: &str,
    ) -> Result<(u16, String), FrontendError> {
        let (thinking, output_config) = anthropic_thinking_and_output_config(
            self.effort,
            effort_wire_shape(self.spec, &self.model),
        );
        let request = MessagesRequest {
            model: &self.model,
            max_tokens: ANTHROPIC_MAX_TOKENS,
            system: vec![SystemBlock {
                kind: "text",
                text: &self.system_prompt,
                cache_control: CacheControl { kind: "ephemeral" },
            }],
            thinking,
            output_config,
            messages: vec![MessageParam {
                role: "user",
                content: user_message,
            }],
        };

        let response = self
            .client
            .post(&self.base_url)
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", ANTHROPIC_VERSION)
            .json(&request)
            .send()
            .map_err(|e| {
                let message = format!("{file}: error: request to Claude API failed: {e}");
                super::send_failure(e.is_timeout(), e.is_connect(), message)
            })?;

        let status = response.status().as_u16();
        let wait = super::retry_after(response.headers());
        let body_text = super::read_response_body(response, file)?;
        super::honour_retry_after(
            wait,
            extract_anthropic_compatible_text(status, &body_text, file),
        )?;
        Ok((status, body_text))
    }

    fn compile_to_skeleton_anthropic_compatible(
        &self,
        source: &str,
        file: &str,
        other_skeletons: &[ModuleSkeleton],
    ) -> Result<SkeletonOutput, FrontendError> {
        let message = super::skeleton_request_message(source, other_skeletons);
        let (status, body_text) = self.send_anthropic_compatible(&message, file)?;
        handle_skeleton_response_anthropic_compatible(status, &body_text, file, self.verbose)
    }

    fn compile_to_hir_anthropic_compatible(
        &self,
        source: &str,
        file: &str,
        other_skeletons: &[ModuleSkeleton],
    ) -> Result<FrontendOutput, FrontendError> {
        let message = super::body_request_message(source, other_skeletons);
        let (status, body_text) = self.send_anthropic_compatible(&message, file)?;
        handle_response_anthropic_compatible(status, &body_text, file, self.verbose)
    }

    /// Same rationale as `GenericFrontend`'s openai-compatible repair
    /// methods: only the user-turn builder differs, the request/response
    /// machinery is shared verbatim.
    fn repair_skeleton_anthropic_compatible(
        &self,
        source: &str,
        file: &str,
        prior_reply: &str,
        diagnostics: &[String],
        other_skeletons: &[ModuleSkeleton],
    ) -> Result<SkeletonOutput, FrontendError> {
        let message =
            super::repair_request_message(source, prior_reply, diagnostics, other_skeletons);
        let (status, body_text) = self.send_anthropic_compatible(&message, file)?;
        handle_skeleton_response_anthropic_compatible(status, &body_text, file, self.verbose)
    }

    fn repair_hir_anthropic_compatible(
        &self,
        source: &str,
        file: &str,
        other_skeletons: &[ModuleSkeleton],
        prior_reply: &str,
        diagnostics: &[String],
    ) -> Result<FrontendOutput, FrontendError> {
        let message =
            super::repair_request_message(source, prior_reply, diagnostics, other_skeletons);
        let (status, body_text) = self.send_anthropic_compatible(&message, file)?;
        handle_response_anthropic_compatible(status, &body_text, file, self.verbose)
    }
}

/// Status/stop_reason handling shared by `handle_response_anthropic_compatible`
/// and `handle_skeleton_response_anthropic_compatible` -- they differ only in
/// which envelope-parsing function turns the returned text into a
/// [`FrontendOutput`] vs a [`SkeletonOutput`].
fn extract_anthropic_compatible_text(
    status: u16,
    body_json: &str,
    file: &str,
) -> Result<(String, Option<TokenUsage>, Option<String>), FrontendError> {
    let body: MessagesResponse = match serde_json::from_str(body_json) {
        Ok(body) => body,
        // A proxy's HTML 502 page, say: the status alone decides below.
        Err(_) if !(200..300).contains(&status) => Default::default(),
        Err(e) => {
            return Err(FrontendError::Failed(format!(
                "{file}: error: failed to parse Claude API response: {e}"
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
                "{file}: error: Claude API error: {message} (HTTP {status})"
            )));
        }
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

    // A "thinking"-typed block's reasoning trace lives in its own
    // `thinking` field, never `text` -- collected separately from the
    // final-answer text below, purely for `-v` display (never touches
    // parsing/validation).
    let thinking = body
        .content
        .iter()
        .find(|b| b.kind == "thinking")
        .and_then(|b| b.thinking.clone());

    let text = body
        .content
        .into_iter()
        .find(|b| b.kind == "text")
        .and_then(|b| b.text)
        .ok_or_else(|| {
            FrontendError::Failed(format!(
                "{file}: error: Claude API response had no text content"
            ))
        })?;

    let usage = body.usage.map(|u| TokenUsage {
        input_tokens: u.input_tokens
            + u.cache_creation_input_tokens.unwrap_or(0)
            + u.cache_read_input_tokens.unwrap_or(0),
        output_tokens: u.output_tokens,
    });

    Ok((text, usage, thinking))
}

/// Interpret one Anthropic-compatible response (HTTP status + raw JSON
/// body) as either a compiled [`FrontendOutput`] or a [`FrontendError`].
/// Network-independent, same shape as every other provider's
/// `handle_response` -- `verbose` (if true) prints the raw reply, and any
/// real thinking trace the response carried, to stderr via
/// `super::print_verbose_reply` as its only side effect.
pub(super) fn handle_response_anthropic_compatible(
    status: u16,
    body_json: &str,
    file: &str,
    verbose: bool,
) -> Result<FrontendOutput, FrontendError> {
    let (text, usage, thinking) = extract_anthropic_compatible_text(status, body_json, file)?;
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

/// Pass 1's counterpart to [`handle_response_anthropic_compatible`]: same
/// status/stop_reason handling, parses the reply into a [`ModuleSkeleton`]
/// instead of a full [`Module`].
pub(super) fn handle_skeleton_response_anthropic_compatible(
    status: u16,
    body_json: &str,
    file: &str,
    verbose: bool,
) -> Result<SkeletonOutput, FrontendError> {
    let (text, usage, thinking) = extract_anthropic_compatible_text(status, body_json, file)?;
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
        assert_eq!(
            effort_wire_shape(&TEST_SPEC, "gpt-4.1"),
            EffortWireShape::ReasoningEffortObject
        );
    }

    #[test]
    fn known_models_openai_compatible_falls_back_to_the_default_with_no_api_key() {
        let models = known_models_openai_compatible(&TEST_SPEC, None, "TestProvider")
            .expect("should not fail");
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].name, TEST_SPEC.default_model);
        assert!(models[0].description.contains("TestProvider"));
        assert!(
            models[0]
                .description
                .contains("NATURALC_TEST_GENERIC_API_KEY")
        );
    }

    #[test]
    fn parse_openai_compatible_models_list_excludes_non_chat_model_families() {
        let body = r#"{"data": [
            { "id": "gpt-4.1", "object": "model", "owned_by": "openai" },
            { "id": "whisper-1", "object": "model", "owned_by": "openai" },
            { "id": "mistral-embed", "object": "model", "owned_by": "mistralai" },
            { "id": "o3-mini", "object": "model", "owned_by": "openai" }
        ]}"#;
        let models =
            parse_openai_compatible_models_list(200, body, "TestProvider").expect("should parse");
        let names: Vec<&str> = models.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, vec!["gpt-4.1", "o3-mini"]);
    }

    #[test]
    fn parse_openai_compatible_models_list_surfaces_a_non_200_status_as_a_clear_error() {
        let body = r#"{"error": {"message": "Incorrect API key provided"}}"#;
        let err = parse_openai_compatible_models_list(401, body, "TestProvider")
            .expect_err("should fail");
        let message = err.to_string();
        assert!(message.contains("TestProvider"));
        assert!(message.contains("Incorrect API key provided"));
        assert!(message.contains("401"));
    }

    #[test]
    fn missing_api_key_fails_fast_with_the_specs_hint() {
        let err = GenericFrontend::from_config(
            &TEST_SPEC,
            None,
            None,
            None,
            None,
            false,
            crate::frontend::build_system_prompt(&[]),
        )
        .expect_err("no key should error");
        assert!(matches!(err, FrontendError::Failed(_)));
        assert!(err.to_string().contains("NATURALC_TEST_GENERIC_API_KEY"));
    }

    #[test]
    fn present_api_key_constructs_with_the_specs_defaults() {
        let frontend = GenericFrontend::from_config(
            &TEST_SPEC,
            Some("key".to_string()),
            None,
            None,
            None,
            false,
            crate::frontend::build_system_prompt(&[]),
        )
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
                ChatMessage {
                    role: "system",
                    content: "system prompt",
                },
                ChatMessage {
                    role: "user",
                    content: "hello",
                },
            ],
            response_format: ResponseFormat {
                kind: "json_object",
            },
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
            messages: vec![ChatMessage {
                role: "user",
                content: "hello",
            }],
            response_format: ResponseFormat {
                kind: "json_object",
            },
            reasoning: None,
        };
        let json: serde_json::Value = serde_json::to_value(&request).unwrap();
        assert!(json.get("reasoning").is_none());
    }

    #[test]
    fn reasoning_effort_is_included_in_the_request_when_set() {
        let request = ChatCompletionsRequest {
            model: "gpt-4.1",
            messages: vec![ChatMessage {
                role: "user",
                content: "hello",
            }],
            response_format: ResponseFormat {
                kind: "json_object",
            },
            reasoning: Some(ReasoningConfig {
                effort: Effort::High.as_str(),
            }),
        };
        let json: serde_json::Value = serde_json::to_value(&request).unwrap();
        assert_eq!(json["reasoning"]["effort"], "high");
    }

    fn hello_world_hir_json() -> String {
        std::fs::read_to_string("tests/fixtures/hello_world.nir").expect("fixture should exist")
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

        let output = handle_response_openai_compatible(200, &body, "main.txt", false)
            .expect("should succeed");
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

        let output = handle_response_openai_compatible(200, &body, "main.txt", false)
            .expect("should succeed");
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

        let err = handle_response_openai_compatible(401, &body, "main.txt", false)
            .expect_err("401 should fail");
        assert!(err.to_string().contains("Incorrect API key provided"));
    }

    #[test]
    fn length_finish_reason_is_treated_as_a_failure() {
        let body = serde_json::json!({
            "choices": [{"message": {"role": "assistant", "content": "{\"truncated"}, "finish_reason": "length"}],
        })
        .to_string();

        let err = handle_response_openai_compatible(200, &body, "main.txt", false)
            .expect_err("truncation should fail");
        assert!(err.to_string().contains("length"));
    }

    #[test]
    fn response_with_no_choices_is_an_error() {
        let body = serde_json::json!({ "choices": [] }).to_string();

        let err = handle_response_openai_compatible(200, &body, "main.txt", false)
            .expect_err("no choices should fail");
        assert!(err.to_string().contains("no choices"));
    }

    #[test]
    fn response_with_null_content_is_an_error() {
        let body = serde_json::json!({
            "choices": [{"message": {"role": "assistant", "content": null}, "finish_reason": "stop"}],
        })
        .to_string();

        let err = handle_response_openai_compatible(200, &body, "main.txt", false)
            .expect_err("null content should fail");
        assert!(err.to_string().contains("no text content"));
    }

    #[test]
    fn content_containing_invalid_hir_is_wrapped_as_an_error() {
        let body = serde_json::json!({
            "choices": [{"message": {"role": "assistant", "content": "not valid json"}, "finish_reason": "stop"}],
        })
        .to_string();

        let err = handle_response_openai_compatible(200, &body, "main.txt", false)
            .expect_err("invalid HIR should fail");
        assert!(err.to_string().contains("main.txt"));
    }

    #[test]
    fn malformed_response_body_is_a_clear_parse_error() {
        let err = handle_response_openai_compatible(200, "not even json", "main.txt", false)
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
    fn successful_skeleton_response_extracts_the_skeleton_from_the_message_content() {
        let envelope = skeleton_envelope_json(serde_json::json!([]));
        let body = serde_json::json!({
            "choices": [{"message": {"role": "assistant", "content": envelope}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 120, "completion_tokens": 40},
        })
        .to_string();

        let output = handle_skeleton_response_openai_compatible(200, &body, "main.txt", false)
            .expect("should succeed");
        assert_eq!(output.skeleton.name, "main");
        assert_eq!(output.skeleton.functions.len(), 1);
        assert!(output.diagnostics.is_empty());
        let usage = output.usage.expect("usage should be extracted");
        assert_eq!(usage.input_tokens, 120);
        assert_eq!(usage.output_tokens, 40);
    }

    #[test]
    fn skeleton_response_with_no_choices_is_an_error() {
        let body = serde_json::json!({ "choices": [] }).to_string();

        let err = handle_skeleton_response_openai_compatible(200, &body, "main.txt", false)
            .expect_err("no choices should fail");
        assert!(err.to_string().contains("no choices"));
    }

    #[test]
    fn skeleton_response_http_error_status_surfaces_the_api_error_message() {
        let body = serde_json::json!({
            "error": {"message": "Incorrect API key provided", "type": "invalid_request_error"},
        })
        .to_string();

        let err = handle_skeleton_response_openai_compatible(401, &body, "main.txt", false)
            .expect_err("401 should fail");
        assert!(err.to_string().contains("Incorrect API key provided"));
    }

    #[test]
    fn skeleton_response_length_finish_reason_is_treated_as_a_failure() {
        let body = serde_json::json!({
            "choices": [{"message": {"role": "assistant", "content": "{\"truncated"}, "finish_reason": "length"}],
        })
        .to_string();

        let err = handle_skeleton_response_openai_compatible(200, &body, "main.txt", false)
            .expect_err("truncation should fail");
        assert!(err.to_string().contains("length"));
    }

    #[test]
    fn skeleton_response_content_containing_invalid_json_is_wrapped_as_an_error() {
        let body = serde_json::json!({
            "choices": [{"message": {"role": "assistant", "content": "not valid json"}, "finish_reason": "stop"}],
        })
        .to_string();

        let err = handle_skeleton_response_openai_compatible(200, &body, "main.txt", false)
            .expect_err("invalid skeleton should fail");
        assert!(err.to_string().contains("main.txt"));
    }

    #[test]
    fn skeleton_malformed_response_body_is_a_clear_parse_error() {
        let err =
            handle_skeleton_response_openai_compatible(200, "not even json", "main.txt", false)
                .expect_err("malformed body should fail");
        assert!(err.to_string().contains("failed to parse"));
    }

    // -- ApiStyle::AnthropicCompatible --

    const TEST_ANTHROPIC_SPEC: ProviderSpec = ProviderSpec {
        api_style: ApiStyle::AnthropicCompatible,
        base_url_env: None,
        default_base_url: "https://api.anthropic.com/v1/messages",
        api_key_env: "NATURALC_TEST_GENERIC_ANTHROPIC_API_KEY",
        model_env: "NATURALC_TEST_GENERIC_ANTHROPIC_MODEL",
        default_model: "claude-opus-4-8",
        effort_rules: &[("claude-opus-4-5", EffortWireShape::ThinkingBudgetTokens)],
        default_effort_shape: EffortWireShape::OutputConfigEffort,
        missing_api_key_hint: "NATURALC_TEST_GENERIC_ANTHROPIC_API_KEY is not set",
    };

    #[test]
    fn effort_wire_shape_resolves_output_config_effort_for_the_anthropic_default() {
        assert_eq!(
            effort_wire_shape(&TEST_ANTHROPIC_SPEC, "claude-opus-4-8"),
            EffortWireShape::OutputConfigEffort
        );
    }

    #[test]
    fn effort_wire_shape_resolves_thinking_budget_tokens_for_a_legacy_claude_model() {
        assert_eq!(
            effort_wire_shape(&TEST_ANTHROPIC_SPEC, "claude-opus-4-5"),
            EffortWireShape::ThinkingBudgetTokens
        );
    }

    #[test]
    fn effort_wire_shape_resolves_reasoning_effort_object_for_any_openai_model() {
        assert_eq!(
            effort_wire_shape(&TEST_SPEC, "any-openai-model"),
            EffortWireShape::ReasoningEffortObject
        );
    }

    #[test]
    fn no_effort_omits_both_output_config_and_thinking_budget_tokens_for_either_shape() {
        let (thinking, output_config) =
            anthropic_thinking_and_output_config(None, EffortWireShape::OutputConfigEffort);
        assert_eq!(thinking.kind, "adaptive");
        assert_eq!(thinking.budget_tokens, None);
        assert!(output_config.is_none());

        let (thinking, output_config) =
            anthropic_thinking_and_output_config(None, EffortWireShape::ThinkingBudgetTokens);
        assert_eq!(thinking.kind, "adaptive");
        assert_eq!(thinking.budget_tokens, None);
        assert!(output_config.is_none());
    }

    #[test]
    fn output_config_effort_shape_sends_adaptive_thinking_plus_output_config() {
        let (thinking, output_config) = anthropic_thinking_and_output_config(
            Some(Effort::Low),
            EffortWireShape::OutputConfigEffort,
        );
        assert_eq!(thinking.kind, "adaptive");
        assert_eq!(thinking.budget_tokens, None);
        assert_eq!(
            output_config.expect("output_config should be set").effort,
            "low"
        );
    }

    #[test]
    fn thinking_budget_tokens_shape_omits_output_config_and_sends_enabled_thinking() {
        let (thinking, output_config) = anthropic_thinking_and_output_config(
            Some(Effort::Medium),
            EffortWireShape::ThinkingBudgetTokens,
        );
        assert_eq!(thinking.kind, "enabled");
        assert_eq!(
            thinking.budget_tokens,
            Some(Effort::Medium.as_claude_thinking_budget_tokens())
        );
        assert!(output_config.is_none());
    }

    #[test]
    fn a_claude_opus_4_5_request_with_effort_omits_output_config_and_uses_budget_tokens() {
        let (thinking, output_config) = anthropic_thinking_and_output_config(
            Some(Effort::High),
            effort_wire_shape(&TEST_ANTHROPIC_SPEC, "claude-opus-4-5"),
        );
        let request = MessagesRequest {
            model: "claude-opus-4-5",
            max_tokens: ANTHROPIC_MAX_TOKENS,
            system: vec![SystemBlock {
                kind: "text",
                text: "system prompt",
                cache_control: CacheControl { kind: "ephemeral" },
            }],
            thinking,
            output_config,
            messages: vec![MessageParam {
                role: "user",
                content: "hello",
            }],
        };
        let json: serde_json::Value = serde_json::to_value(&request).unwrap();
        assert!(json.get("output_config").is_none());
        assert_eq!(json["thinking"]["type"], "enabled");
        assert_eq!(
            json["thinking"]["budget_tokens"],
            Effort::High.as_claude_thinking_budget_tokens()
        );
    }

    #[test]
    fn a_claude_default_model_request_with_effort_is_unchanged_from_before_this_task() {
        let (thinking, output_config) = anthropic_thinking_and_output_config(
            Some(Effort::High),
            effort_wire_shape(&TEST_ANTHROPIC_SPEC, "claude-opus-4-8"),
        );
        let request = MessagesRequest {
            model: "claude-opus-4-8",
            max_tokens: ANTHROPIC_MAX_TOKENS,
            system: vec![SystemBlock {
                kind: "text",
                text: "system prompt",
                cache_control: CacheControl { kind: "ephemeral" },
            }],
            thinking,
            output_config,
            messages: vec![MessageParam {
                role: "user",
                content: "hello",
            }],
        };
        let json: serde_json::Value = serde_json::to_value(&request).unwrap();
        assert_eq!(json["thinking"]["type"], "adaptive");
        assert!(json["thinking"].get("budget_tokens").is_none());
        assert_eq!(json["output_config"]["effort"], "high");
    }

    #[test]
    fn anthropic_present_api_key_constructs_with_the_specs_defaults() {
        let frontend = GenericFrontend::from_config(
            &TEST_ANTHROPIC_SPEC,
            Some("sk-ant-test".to_string()),
            None,
            None,
            None,
            false,
            crate::frontend::build_system_prompt(&[]),
        )
        .expect("a present key should construct a client");
        assert_eq!(frontend.base_url, TEST_ANTHROPIC_SPEC.default_base_url);
        assert_eq!(frontend.model, TEST_ANTHROPIC_SPEC.default_model);
        assert_eq!(frontend.effort, None);
    }

    #[test]
    fn anthropic_request_serializes_with_expected_shape() {
        let request = MessagesRequest {
            model: "claude-opus-4-8",
            max_tokens: ANTHROPIC_MAX_TOKENS,
            system: vec![SystemBlock {
                kind: "text",
                text: "system prompt",
                cache_control: CacheControl { kind: "ephemeral" },
            }],
            thinking: ThinkingConfig {
                kind: "adaptive",
                budget_tokens: None,
            },
            output_config: None,
            messages: vec![MessageParam {
                role: "user",
                content: "hello",
            }],
        };
        let json: serde_json::Value = serde_json::to_value(&request).unwrap();

        assert_eq!(json["model"], "claude-opus-4-8");
        assert_eq!(json["max_tokens"], 16000);
        assert_eq!(json["thinking"]["type"], "adaptive");
        assert_eq!(json["messages"][0]["role"], "user");
        assert_eq!(json["messages"][0]["content"], "hello");
    }

    #[test]
    fn anthropic_output_config_is_omitted_from_the_request_when_no_effort_is_set() {
        let request = MessagesRequest {
            model: "claude-opus-4-8",
            max_tokens: ANTHROPIC_MAX_TOKENS,
            system: vec![SystemBlock {
                kind: "text",
                text: "system prompt",
                cache_control: CacheControl { kind: "ephemeral" },
            }],
            thinking: ThinkingConfig {
                kind: "adaptive",
                budget_tokens: None,
            },
            output_config: None,
            messages: vec![MessageParam {
                role: "user",
                content: "hello",
            }],
        };
        let json: serde_json::Value = serde_json::to_value(&request).unwrap();
        assert!(json.get("output_config").is_none());
    }

    #[test]
    fn anthropic_system_prompt_carries_ephemeral_cache_control() {
        // SYSTEM_PROMPT is identical on every call this frontend ever
        // makes -- marking it "ephemeral" lets Anthropic serve it from
        // cache instead of reprocessing it as fresh input tokens each time.
        let request = MessagesRequest {
            model: "claude-opus-4-8",
            max_tokens: ANTHROPIC_MAX_TOKENS,
            system: vec![SystemBlock {
                kind: "text",
                text: "system prompt",
                cache_control: CacheControl { kind: "ephemeral" },
            }],
            thinking: ThinkingConfig {
                kind: "adaptive",
                budget_tokens: None,
            },
            output_config: None,
            messages: vec![MessageParam {
                role: "user",
                content: "hello",
            }],
        };
        let json: serde_json::Value = serde_json::to_value(&request).unwrap();
        assert_eq!(json["system"][0]["type"], "text");
        assert_eq!(json["system"][0]["text"], "system prompt");
        assert_eq!(json["system"][0]["cache_control"]["type"], "ephemeral");
    }

    #[test]
    fn anthropic_output_config_effort_is_included_in_the_request_when_set() {
        let request = MessagesRequest {
            model: "claude-opus-4-8",
            max_tokens: ANTHROPIC_MAX_TOKENS,
            system: vec![SystemBlock {
                kind: "text",
                text: "system prompt",
                cache_control: CacheControl { kind: "ephemeral" },
            }],
            thinking: ThinkingConfig {
                kind: "adaptive",
                budget_tokens: None,
            },
            output_config: Some(OutputConfig {
                effort: Effort::Low.as_str(),
            }),
            messages: vec![MessageParam {
                role: "user",
                content: "hello",
            }],
        };
        let json: serde_json::Value = serde_json::to_value(&request).unwrap();
        assert_eq!(json["output_config"]["effort"], "low");
    }

    #[test]
    fn anthropic_successful_response_extracts_hir_from_the_text_block() {
        let envelope = envelope_json(&hello_world_hir_json(), serde_json::json!([]));
        let body = serde_json::json!({
            "content": [{"type": "text", "text": envelope}],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 123, "output_tokens": 45},
        })
        .to_string();

        let output = handle_response_anthropic_compatible(200, &body, "main.txt", false)
            .expect("should succeed");
        assert_eq!(output.hir.name, "main");
        assert!(output.diagnostics.is_empty());
        let usage = output.usage.expect("usage should be extracted");
        assert_eq!(usage.input_tokens, 123);
        assert_eq!(usage.output_tokens, 45);
    }

    #[test]
    fn anthropic_a_warning_diagnostic_in_the_envelope_is_surfaced_on_the_output() {
        let envelope = envelope_json(
            &hello_world_hir_json(),
            serde_json::json!([{"severity": "warning", "message": "assumed defaults"}]),
        );
        let body = serde_json::json!({
            "content": [{"type": "text", "text": envelope}],
            "stop_reason": "end_turn",
        })
        .to_string();

        let output = handle_response_anthropic_compatible(200, &body, "main.txt", false)
            .expect("should succeed");
        assert_eq!(output.diagnostics.len(), 1);
        assert!(!output.diagnostics[0].is_error());
        assert_eq!(output.diagnostics[0].message, "assumed defaults");
    }

    #[test]
    fn anthropic_a_leading_thinking_block_is_skipped_in_favor_of_the_text_block() {
        let envelope = envelope_json(&hello_world_hir_json(), serde_json::json!([]));
        let body = serde_json::json!({
            "content": [
                {"type": "thinking", "thinking": "reasoning...", "signature": "abc"},
                {"type": "text", "text": envelope},
            ],
            "stop_reason": "end_turn",
        })
        .to_string();

        let output = handle_response_anthropic_compatible(200, &body, "main.txt", false)
            .expect("should succeed");
        assert_eq!(output.hir.name, "main");
    }

    #[test]
    fn anthropic_a_thinking_block_is_captured_separately_from_the_final_text() {
        let envelope = envelope_json(&hello_world_hir_json(), serde_json::json!([]));
        let body = serde_json::json!({
            "content": [
                {"type": "thinking", "thinking": "reasoning about the input...", "signature": "abc"},
                {"type": "text", "text": envelope},
            ],
            "stop_reason": "end_turn",
        })
        .to_string();

        let (text, _usage, thinking) =
            extract_anthropic_compatible_text(200, &body, "main.txt").expect("should extract");
        assert_eq!(text, envelope);
        assert_eq!(thinking.as_deref(), Some("reasoning about the input..."));
    }

    #[test]
    fn anthropic_no_thinking_block_means_no_thinking_trace() {
        let envelope = envelope_json(&hello_world_hir_json(), serde_json::json!([]));
        let body = serde_json::json!({
            "content": [{"type": "text", "text": envelope}],
            "stop_reason": "end_turn",
        })
        .to_string();

        let (_text, _usage, thinking) =
            extract_anthropic_compatible_text(200, &body, "main.txt").expect("should extract");
        assert_eq!(thinking, None);
    }

    #[test]
    fn anthropic_http_error_status_surfaces_the_api_error_message() {
        let body = serde_json::json!({
            "type": "error",
            "error": {"type": "authentication_error", "message": "invalid x-api-key"},
        })
        .to_string();

        let err = handle_response_anthropic_compatible(401, &body, "main.txt", false)
            .expect_err("401 should fail");
        assert!(err.to_string().contains("invalid x-api-key"));
    }

    #[test]
    fn anthropic_max_tokens_stop_reason_is_treated_as_a_failure() {
        let body = serde_json::json!({
            "content": [{"type": "text", "text": "{\"truncated"}],
            "stop_reason": "max_tokens",
        })
        .to_string();

        let err = handle_response_anthropic_compatible(200, &body, "main.txt", false)
            .expect_err("truncation should fail");
        assert!(err.to_string().contains("max_tokens"));
    }

    #[test]
    fn anthropic_response_with_no_text_block_is_an_error() {
        let body = serde_json::json!({
            "content": [{"type": "thinking", "thinking": "just thinking", "signature": "abc"}],
            "stop_reason": "end_turn",
        })
        .to_string();

        let err = handle_response_anthropic_compatible(200, &body, "main.txt", false)
            .expect_err("no text block should fail");
        assert!(err.to_string().contains("no text content"));
    }

    #[test]
    fn anthropic_text_block_containing_invalid_hir_is_wrapped_as_an_error() {
        let body = serde_json::json!({
            "content": [{"type": "text", "text": "not valid json at all"}],
            "stop_reason": "end_turn",
        })
        .to_string();

        let err = handle_response_anthropic_compatible(200, &body, "main.txt", false)
            .expect_err("invalid HIR should fail");
        assert!(err.to_string().contains("main.txt"));
    }

    #[test]
    fn anthropic_malformed_response_body_is_a_clear_parse_error() {
        let err = handle_response_anthropic_compatible(200, "not even json", "main.txt", false)
            .expect_err("malformed body should fail");
        assert!(err.to_string().contains("failed to parse"));
    }

    #[test]
    fn anthropic_successful_skeleton_response_extracts_the_skeleton_from_the_first_text_block() {
        let envelope = skeleton_envelope_json(serde_json::json!([]));
        let body = serde_json::json!({
            "content": [{"type": "text", "text": envelope}],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 90, "output_tokens": 20},
        })
        .to_string();

        let output = handle_skeleton_response_anthropic_compatible(200, &body, "main.txt", false)
            .expect("should succeed");
        assert_eq!(output.skeleton.name, "main");
        assert_eq!(output.skeleton.functions.len(), 1);
        assert!(output.diagnostics.is_empty());
        let usage = output.usage.expect("usage should be extracted");
        assert_eq!(usage.input_tokens, 90);
        assert_eq!(usage.output_tokens, 20);
    }

    #[test]
    fn anthropic_skeleton_response_max_tokens_stop_reason_is_treated_as_a_failure() {
        let body = serde_json::json!({
            "content": [{"type": "text", "text": "{\"truncated"}],
            "stop_reason": "max_tokens",
        })
        .to_string();

        let err = handle_skeleton_response_anthropic_compatible(200, &body, "main.txt", false)
            .expect_err("truncation should fail");
        assert!(err.to_string().contains("max_tokens"));
    }

    #[test]
    fn anthropic_skeleton_response_http_error_status_surfaces_the_api_error_message() {
        let body = serde_json::json!({
            "error": {"message": "authentication_error"},
        })
        .to_string();

        let err = handle_skeleton_response_anthropic_compatible(401, &body, "main.txt", false)
            .expect_err("401 should fail");
        assert!(err.to_string().contains("authentication_error"));
    }

    #[test]
    fn anthropic_skeleton_response_with_no_text_block_is_an_error() {
        let body = serde_json::json!({
            "content": [{"type": "thinking", "thinking": "just thinking", "signature": "abc"}],
            "stop_reason": "end_turn",
        })
        .to_string();

        let err = handle_skeleton_response_anthropic_compatible(200, &body, "main.txt", false)
            .expect_err("no text block should fail");
        assert!(err.to_string().contains("no text content"));
    }

    #[test]
    fn anthropic_skeleton_malformed_response_body_is_a_clear_parse_error() {
        let err =
            handle_skeleton_response_anthropic_compatible(200, "not even json", "main.txt", false)
                .expect_err("malformed body should fail");
        assert!(err.to_string().contains("failed to parse"));
    }

    // -- Extensibility proof (Task 36): a brand-new provider fitting an
    // existing ApiStyle needs only one ProviderSpec const -- no new struct,
    // no new `impl Frontend`. Neither spec below is a real provider; both
    // exist solely to prove the mechanism generalizes beyond
    // Claude/OpenAI. --

    const IMAGINARY_OPENAI_COMPATIBLE_SPEC: ProviderSpec = ProviderSpec {
        api_style: ApiStyle::OpenAiCompatible,
        base_url_env: Some("IMAGINARY_BASE_URL"),
        default_base_url: "https://api.imaginary-llm.example/v1",
        api_key_env: "IMAGINARY_API_KEY",
        model_env: "IMAGINARY_MODEL",
        default_model: "imaginary-large",
        effort_rules: &[],
        default_effort_shape: EffortWireShape::ReasoningEffortObject,
        missing_api_key_hint: "IMAGINARY_API_KEY is not set",
    };

    #[test]
    fn a_brand_new_openai_compatible_provider_needs_only_a_provider_spec_const() {
        let frontend = GenericFrontend::from_config(
            &IMAGINARY_OPENAI_COMPATIBLE_SPEC,
            Some("imaginary-key".to_string()),
            None,
            None,
            Some(Effort::Medium),
            false,
            crate::frontend::build_system_prompt(&[]),
        )
        .expect("a present key should construct a client");

        assert_eq!(
            frontend.base_url,
            IMAGINARY_OPENAI_COMPATIBLE_SPEC.default_base_url
        );
        assert_eq!(
            frontend.model,
            IMAGINARY_OPENAI_COMPATIBLE_SPEC.default_model
        );

        // Replicates the exact request-building logic
        // `GenericFrontend::compile_to_hir_openai_compatible` uses (that
        // method itself makes a real network call, so it can't run in an
        // offline test) -- proves the shared branch handles a brand-new
        // spec correctly.
        let request = ChatCompletionsRequest {
            model: &frontend.model,
            messages: vec![ChatMessage {
                role: "user",
                content: "hello",
            }],
            response_format: ResponseFormat {
                kind: "json_object",
            },
            reasoning: frontend.effort.and_then(|effort| {
                match effort_wire_shape(&IMAGINARY_OPENAI_COMPATIBLE_SPEC, &frontend.model) {
                    EffortWireShape::ReasoningEffortObject => Some(ReasoningConfig {
                        effort: effort.as_str(),
                    }),
                    EffortWireShape::OutputConfigEffort | EffortWireShape::ThinkingBudgetTokens => {
                        None
                    }
                }
            }),
        };
        let json: serde_json::Value = serde_json::to_value(&request).unwrap();
        assert_eq!(json["model"], "imaginary-large");
        assert_eq!(json["reasoning"]["effort"], "medium");
    }

    const IMAGINARY_ANTHROPIC_COMPATIBLE_SPEC: ProviderSpec = ProviderSpec {
        api_style: ApiStyle::AnthropicCompatible,
        base_url_env: None,
        default_base_url: "https://api.imaginary-anthropic-proxy.example/v1/messages",
        api_key_env: "IMAGINARY_ANTHROPIC_API_KEY",
        model_env: "IMAGINARY_ANTHROPIC_MODEL",
        default_model: "imaginary-claude-like",
        effort_rules: &[],
        default_effort_shape: EffortWireShape::OutputConfigEffort,
        missing_api_key_hint: "IMAGINARY_ANTHROPIC_API_KEY is not set",
    };

    #[test]
    fn a_brand_new_anthropic_compatible_provider_needs_only_a_provider_spec_const() {
        let frontend = GenericFrontend::from_config(
            &IMAGINARY_ANTHROPIC_COMPATIBLE_SPEC,
            Some("imaginary-key".to_string()),
            None,
            None,
            Some(Effort::High),
            false,
            crate::frontend::build_system_prompt(&[]),
        )
        .expect("a present key should construct a client");

        assert_eq!(
            frontend.base_url,
            IMAGINARY_ANTHROPIC_COMPATIBLE_SPEC.default_base_url
        );
        assert_eq!(
            frontend.model,
            IMAGINARY_ANTHROPIC_COMPATIBLE_SPEC.default_model
        );

        let (thinking, output_config) = anthropic_thinking_and_output_config(
            frontend.effort,
            effort_wire_shape(&IMAGINARY_ANTHROPIC_COMPATIBLE_SPEC, &frontend.model),
        );
        let request = MessagesRequest {
            model: &frontend.model,
            max_tokens: ANTHROPIC_MAX_TOKENS,
            system: vec![SystemBlock {
                kind: "text",
                text: "system prompt",
                cache_control: CacheControl { kind: "ephemeral" },
            }],
            thinking,
            output_config,
            messages: vec![MessageParam {
                role: "user",
                content: "hello",
            }],
        };
        let json: serde_json::Value = serde_json::to_value(&request).unwrap();
        assert_eq!(json["model"], "imaginary-claude-like");
        assert_eq!(json["output_config"]["effort"], "high");
    }

    #[test]
    fn a_rejected_reply_still_reports_what_it_cost() {
        let openai = serde_json::json!({
            "choices": [{"message": {"content": "not json"}}],
            "usage": {"prompt_tokens": 7, "completion_tokens": 3},
        })
        .to_string();
        let anthropic = serde_json::json!({
            "content": [{"type": "text", "text": "not json"}],
            "usage": {"input_tokens": 7, "output_tokens": 3},
        })
        .to_string();

        for error in [
            handle_response_openai_compatible(200, &openai, "f", false).unwrap_err(),
            handle_skeleton_response_openai_compatible(200, &openai, "f", false).unwrap_err(),
            handle_response_anthropic_compatible(200, &anthropic, "f", false).unwrap_err(),
            handle_skeleton_response_anthropic_compatible(200, &anthropic, "f", false).unwrap_err(),
        ] {
            let FrontendError::InvalidHir { usage, .. } = error else {
                panic!("expected InvalidHir, got {error:?}");
            };
            assert_eq!(
                usage,
                Some(TokenUsage {
                    input_tokens: 7,
                    output_tokens: 3
                })
            );
        }
    }

    #[test]
    fn anthropic_input_tokens_include_cache_writes_and_reads() {
        let body = serde_json::json!({
            "content": [{"type": "text", "text": "{}"}],
            "usage": {
                "input_tokens": 5,
                "cache_creation_input_tokens": 100,
                "cache_read_input_tokens": 1000,
                "output_tokens": 2,
            },
        })
        .to_string();

        let (_, usage, _) = extract_anthropic_compatible_text(200, &body, "f").unwrap();

        assert_eq!(usage.unwrap().input_tokens, 1105);
    }

    #[test]
    fn an_http_error_with_a_non_json_body_is_still_classified_by_status() {
        type Extract = fn(u16, &str) -> Option<FrontendError>;
        let extractors: [Extract; 2] = [
            |status, body| extract_openai_compatible_text(status, body, "f").err(),
            |status, body| extract_anthropic_compatible_text(status, body, "f").err(),
        ];
        for extract in extractors {
            for status in [408, 429, 502, 503, 529] {
                let error = extract(status, "<html>Bad Gateway</html>").unwrap();
                assert!(
                    matches!(&error, FrontendError::Retryable(m) if m.contains(&status.to_string())),
                    "{status}: {error:?}"
                );
            }
            let error = extract(403, "<html>Forbidden</html>").unwrap();
            assert!(
                matches!(&error, FrontendError::Failed(m) if m.contains("HTTP 403")),
                "{error:?}"
            );
            let error = extract(200, "<html>captive portal</html>").unwrap();
            assert!(
                matches!(&error, FrontendError::Failed(m) if m.contains("failed to parse")),
                "{error:?}"
            );
        }
    }
}
