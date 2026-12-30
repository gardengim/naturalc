//! LLM front end: translates input source into the typed JSON HIR.
//!
//! [`Frontend`] is the seam between the deterministic pipeline
//! ([`crate::pipeline::compile`]) and whatever actually produces HIR --
//! [`MockFrontend`] here for tests, or one of five live providers
//! ([`claude::ClaudeFrontend`], [`openai::OpenAIFrontend`],
//! [`gemini::GeminiFrontend`], [`xai::XAIFrontend`],
//! [`mistral::MistralFrontend`]). Everything downstream of a `Frontend`
//! (retry policy, diagnostic gating, lowering, linking) is exercised
//! identically no matter which one is selected.

mod cache;
pub mod claude;
pub mod gemini;
mod generic;
pub mod mistral;
pub mod openai;
mod prompt;
pub mod xai;

pub use cache::{CacheOutcome, CachingFrontend};
pub use claude::ClaudeFrontend;
pub use gemini::GeminiFrontend;
pub use mistral::MistralFrontend;
pub use openai::OpenAIFrontend;
pub use xai::XAIFrontend;

pub use prompt::build_system_prompt;
pub(crate) use prompt::{parse_envelope, parse_skeleton_envelope};

use std::sync::atomic::{AtomicUsize, Ordering};

use clap::ValueEnum;
use thiserror::Error;

/// Wraps `source` with a Pass-1-specific instruction (see SPEC.md's
/// "Agentic Frontend" section), shared by every provider's
/// `compile_to_skeleton` so the actual wording lives in exactly one
/// place. Deliberately a request-time addition, not baked into
/// `SYSTEM_PROMPT` itself (Task 55's job) -- this wires the real request/
/// response plumbing now, ahead of the prompt's own wording being
/// finalized.
pub(crate) fn skeleton_request_message(source: &str, other_skeletons: &[ModuleSkeleton]) -> String {
    let base = format!(
        "Respond with ONLY the skeleton envelope: {{\"diagnostics\": [...], \
         \"skeleton\": {{\"name\": ..., \"exports\": [...], \"imports\": [...], \
         \"adts\": [...], \"functions\": [{{\"name\": ..., \"params\": [...], \
         \"ret_ty\": ..., \"doc\": ...}}]}}}} -- every function signature only, \
         no \"body\" field anywhere. Input:\n\n{source}"
    );
    append_other_skeletons_context(base, other_skeletons)
}

/// Appends `other_skeletons` (if any) to `base` as additional context --
/// shared by [`skeleton_request_message`] (Pass 1: avoid an export name
/// collision with a module already confirmed earlier in this sequential
/// compile) and [`body_request_message`] (Pass 2: call an already-
/// confirmed function by its real name/signature instead of guessing).
/// Returns `base` unchanged when `other_skeletons` is empty.
fn append_other_skeletons_context(base: String, other_skeletons: &[ModuleSkeleton]) -> String {
    if other_skeletons.is_empty() {
        return base;
    }
    let skeletons_json = serde_json::to_string(other_skeletons).unwrap_or_default();
    format!(
        "{base}\n\nOther modules already confirmed in this compile (their \
         signatures are final -- be consistent with them, do not redeclare or \
         contradict them; if you export a function of your own, do not reuse a \
         name already exported by one of these):\n{skeletons_json}"
    )
}

/// Appends `other_skeletons` (if any) to `source` as additional context
/// for Pass 2's `compile_to_hir` -- shared by every provider so the exact
/// wording lives in one place. Returns `source` unchanged when
/// `other_skeletons` is empty (the common single-module case).
pub(crate) fn body_request_message(source: &str, other_skeletons: &[ModuleSkeleton]) -> String {
    append_other_skeletons_context(source.to_string(), other_skeletons)
}

/// Builds the user turn for a repair call (Pass 1 or Pass 2): the compiler's
/// own deterministic diagnostics plus the one most recent invalid reply,
/// asking for a complete corrected envelope for the same pass. Deliberately
/// does not restate the schema/rules -- those are already in `SYSTEM_PROMPT`,
/// sent as every provider's system/instruction field on every request,
/// repair calls included. `other_skeletons` is every earlier file's
/// already-confirmed skeleton for a Pass 1 repair (same as
/// [`skeleton_request_message`]), or every *other* file's for a Pass 2
/// repair (same as [`body_request_message`]) -- `&[]` for either when none
/// apply yet.
pub(crate) fn repair_request_message(
    source: &str,
    prior_reply: &str,
    diagnostics: &[String],
    other_skeletons: &[ModuleSkeleton],
) -> String {
    let diagnostics_block = diagnostics
        .iter()
        .flat_map(|d| d.lines())
        .map(|d| format!("- {d}"))
        .collect::<Vec<_>>()
        .join("\n");
    let base = format!(
        "Your previous reply for this input failed compilation. Fix it and \
         reply again with the same envelope format described in your \
         instructions -- do not restate the schema, just the corrected JSON.\n\n\
         Diagnostics:\n{diagnostics_block}\n\n\
         Previous reply:\n{prior_reply}\n\n\
         Original input:\n{source}"
    );
    append_other_skeletons_context(base, other_skeletons)
}

use crate::diag::Diagnostic;
use crate::hir::{Module, ModuleSkeleton};

/// Which LLM provider's [`Frontend`] to use.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
#[value(rename_all = "lower")]
pub enum Provider {
    Claude,
    OpenAI,
    Gemini,
    XAI,
    Mistral,
}

impl Provider {
    pub fn as_str(self) -> &'static str {
        match self {
            Provider::Claude => "claude",
            Provider::OpenAI => "openai",
            Provider::Gemini => "gemini",
            Provider::XAI => "xai",
            Provider::Mistral => "mistral",
        }
    }
}

/// Reasoning/thinking effort level, threaded from `--effort` into every
/// provider's request. Per-provider wire mapping resolved in SPEC.md's Open
/// Questions §4 (Task 22.5): Claude gets a top-level `output_config.effort`
/// field, OpenAI a `reasoning_effort` field, Gemini a numeric
/// `generationConfig.thinkingConfig.thinkingBudget` (its default model,
/// `gemini-2.5-pro`, is 2.5-generation and has no named-level field).
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
#[value(rename_all = "lower")]
pub enum Effort {
    Low,
    Medium,
    High,
}

impl Effort {
    /// The wire-level string Claude's `output_config.effort` and OpenAI's
    /// `reasoning_effort` both expect verbatim.
    pub fn as_str(self) -> &'static str {
        match self {
            Effort::Low => "low",
            Effort::Medium => "medium",
            Effort::High => "high",
        }
    }

    /// Gemini 2.5-generation models have no named effort level -- only a
    /// numeric `thinkingBudget` token count. These are arbitrary but
    /// ordered budgets (effort is a behavioral signal here, not a precise
    /// contract) within `gemini-2.5-pro`'s documented range.
    pub fn as_gemini_thinking_budget(self) -> u32 {
        match self {
            Effort::Low => 1024,
            Effort::Medium => 8192,
            Effort::High => 24576,
        }
    }

    /// Claude's legacy manual-thinking models (e.g. `claude-opus-4-5`) take
    /// `thinking.budget_tokens` instead of the newer `output_config.effort`
    /// field -- see `EffortWireShape::ThinkingBudgetTokens` in
    /// `frontend/generic.rs`. Same ordered-budget rationale as Gemini's.
    pub fn as_claude_thinking_budget_tokens(self) -> u32 {
        match self {
            Effort::Low => 1024,
            Effort::Medium => 8192,
            Effort::High => 24576,
        }
    }

    /// Gemini 3-generation models take a named `thinkingConfig.thinkingLevel`
    /// string instead of the 2.5-generation `thinkingBudget` numeric field --
    /// see `gemini.rs`'s `is_gemini_3_generation`. Gemini 3 also has a
    /// `"minimal"` level with no naturalc equivalent; unused here.
    pub fn as_gemini_thinking_level(self) -> &'static str {
        match self {
            Effort::Low => "low",
            Effort::Medium => "medium",
            Effort::High => "high",
        }
    }
}

/// One model a provider is known to support -- used by `--list-models`.
/// Live when an API key is available (an actual call to that provider's
/// models-list endpoint); falls back to a single hardcoded default entry
/// when no key is set, so `--list-models` still works with zero
/// configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelInfo {
    pub name: String,
    pub description: String,
}

/// (provider, its API key environment variable) for every provider, in a
/// fixed order used both for auto-detection and for error messages.
const PROVIDER_ENV_VARS: [(Provider, &str); 5] = [
    (Provider::Claude, "ANTHROPIC_API_KEY"),
    (Provider::OpenAI, "OPENAI_API_KEY"),
    (Provider::Gemini, "GEMINI_API_KEY"),
    (Provider::XAI, "XAI_API_KEY"),
    (Provider::Mistral, "MISTRAL_API_KEY"),
];

/// Determine which provider to use. `explicit` (from `--provider`) always
/// wins. Otherwise, auto-detect from whichever provider's API key
/// environment variable is set -- zero or more than one set without an
/// explicit choice is an error naming the ambiguity, never a silent pick.
pub fn select_provider(explicit: Option<Provider>) -> Result<Provider, FrontendError> {
    let present_vars: Vec<&str> = PROVIDER_ENV_VARS
        .iter()
        .filter(|(_, var)| std::env::var(var).is_ok())
        .map(|(_, var)| *var)
        .collect();
    select_provider_from(explicit, &present_vars)
}

/// Pure decision logic behind [`select_provider`], taking the set of
/// present env vars as a parameter rather than reading the process
/// environment directly -- fully unit-testable without env mutation, which
/// would otherwise race against other tests in the same process.
fn select_provider_from(
    explicit: Option<Provider>,
    present_vars: &[&str],
) -> Result<Provider, FrontendError> {
    if let Some(provider) = explicit {
        return Ok(provider);
    }

    let provider_for_var = |var: &str| {
        PROVIDER_ENV_VARS
            .iter()
            .find(|(_, v)| *v == var)
            .map(|(p, _)| *p)
            .unwrap_or_else(|| unreachable!("unknown provider API key variable: {var}"))
    };

    match present_vars {
        [only] => Ok(provider_for_var(only)),
        [] => Err(FrontendError::Failed(
            "no LLM provider configured: set one of ANTHROPIC_API_KEY, OPENAI_API_KEY, \
             GEMINI_API_KEY, XAI_API_KEY, MISTRAL_API_KEY, or pass --provider explicitly"
                .to_string(),
        )),
        multiple => {
            let names: Vec<&str> = multiple
                .iter()
                .map(|v| provider_for_var(v).as_str())
                .collect();
            Err(FrontendError::Failed(format!(
                "multiple LLM provider API keys are set ({}); pass --provider to choose one",
                names.join(", ")
            )))
        }
    }
}

/// Construct the concrete [`Frontend`] for `provider`. `api_key` (from
/// `--api-key`) takes precedence if given; otherwise falls back to that
/// provider's usual environment variable (e.g. `ANTHROPIC_API_KEY`). `model`
/// (from `--model`) takes precedence if given; otherwise falls back to that
/// provider's usual model environment variable (e.g. `CLAUDE_MODEL`), then
/// its hardcoded default. `effort` (from `--effort`) is threaded into every
/// request this frontend sends if given; `None` sends no effort-related
/// field at all, preserving today's behavior exactly. Any other
/// provider-specific overrides (base URL) always come from the environment.
/// `verbose` (from `-v`) makes the constructed frontend print each raw
/// model reply (and, where the provider actually returns one, its
/// reasoning/thinking trace) to stderr as each call completes -- see
/// `print_verbose_reply` below.
pub fn build_frontend(
    provider: Provider,
    api_key: Option<String>,
    model: Option<String>,
    effort: Option<Effort>,
    verbose: bool,
    system_prompt: String,
) -> Result<Box<dyn Frontend>, FrontendError> {
    match provider {
        Provider::Claude => Ok(Box::new(ClaudeFrontend::from_env(
            api_key,
            model,
            effort,
            verbose,
            system_prompt,
        )?)),
        Provider::OpenAI => Ok(Box::new(OpenAIFrontend::from_env(
            api_key,
            model,
            effort,
            verbose,
            system_prompt,
        )?)),
        Provider::Gemini => Ok(Box::new(GeminiFrontend::from_env(
            api_key,
            model,
            effort,
            verbose,
            system_prompt,
        )?)),
        Provider::XAI => Ok(Box::new(XAIFrontend::from_env(
            api_key,
            model,
            effort,
            verbose,
            system_prompt,
        )?)),
        Provider::Mistral => Ok(Box::new(MistralFrontend::from_env(
            api_key,
            model,
            effort,
            verbose,
            system_prompt,
        )?)),
    }
}

/// Prints a completed call's raw reply (and reasoning/thinking trace and
/// token usage, where available) to stderr under `-v` -- shared
/// formatting so every provider looks the same. Not gated on
/// `verbose` itself (callers only call this when `self.verbose` is true)
/// so it stays a plain, directly testable function rather than one more
/// thing every call site has to remember to check. `usage` is per-call
/// (this one skeleton/body/repair request), distinct from `main.rs`'s
/// `report_token_usage`, which prints the aggregated total across every
/// call once the whole compile finishes.
pub(crate) fn print_verbose_reply(
    file: &str,
    text: &str,
    thinking: Option<&str>,
    usage: Option<TokenUsage>,
) {
    // Written at once, so concurrent calls' output doesn't interleave.
    let thinking = thinking.map(|t| format!("naturalc: {file}: model thinking:\n{t}\n"));
    let usage = usage.map(|u| format!("\nnaturalc: {file}: token usage: {u}"));
    eprintln!(
        "{}naturalc: {file}: model reply:\n{text}{}",
        thinking.unwrap_or_default(),
        usage.unwrap_or_default()
    );
}

/// List known model(s) for `provider`, or for all five providers (in
/// `PROVIDER_ENV_VARS`'s fixed order) if `None`. Constructs no `Frontend`
/// -- `--list-models` still works with zero configuration, before the user
/// has picked a provider/key: with no key available for a given provider,
/// that provider's listing falls back to a single hardcoded default entry
/// instead of failing. `explicit_api_key` (from `--api-key`) is only used
/// when `provider` is also given explicitly -- with no `provider`, listing
/// all five, there is no single provider an explicit key could
/// unambiguously belong to, so it's ignored and each provider's own
/// environment variable is used instead.
pub fn list_models(
    provider: Option<Provider>,
    explicit_api_key: Option<&str>,
) -> Result<Vec<(Provider, Vec<ModelInfo>)>, FrontendError> {
    let providers: Vec<Provider> = match provider {
        Some(p) => vec![p],
        None => PROVIDER_ENV_VARS.iter().map(|(p, _)| *p).collect(),
    };
    providers
        .into_iter()
        .map(|p| {
            let env_var = PROVIDER_ENV_VARS
                .iter()
                .find(|(pp, _)| *pp == p)
                .map(|(_, v)| *v)
                .unwrap_or_else(|| {
                    unreachable!("every Provider has an entry in PROVIDER_ENV_VARS")
                });
            let key = if provider.is_some() {
                explicit_api_key
                    .map(str::to_string)
                    .or_else(|| std::env::var(env_var).ok())
            } else {
                std::env::var(env_var).ok()
            };
            let models = match p {
                Provider::Claude => claude::known_models(key.as_deref())?,
                Provider::OpenAI => openai::known_models(key.as_deref())?,
                Provider::Gemini => gemini::known_models(key.as_deref())?,
                Provider::XAI => xai::known_models(key.as_deref())?,
                Provider::Mistral => mistral::known_models(key.as_deref())?,
            };
            Ok((p, models))
        })
        .collect()
}

/// The result of one frontend compilation attempt: the HIR it produced,
/// plus any diagnostics (warnings for ambiguous input, or errors for
/// logic problems / incomprehensible input) it wants surfaced to the user.
#[derive(Clone, Debug)]
pub struct FrontendOutput {
    pub hir: Module,
    pub diagnostics: Vec<Diagnostic>,
    /// Token usage reported by the provider, if any -- `None` for
    /// [`MockFrontend`] and the CLI's JSON dev-path frontend, which never
    /// call an LLM. Surfaced under `-v`.
    pub usage: Option<TokenUsage>,
}

/// The result of one frontend skeleton-generation attempt (Pass 1 of the
/// "Agentic Frontend" two-stage generation, see SPEC.md) -- the same
/// shape as [`FrontendOutput`], but carrying a [`ModuleSkeleton`] instead
/// of a full [`Module`], since no function body exists yet at this stage.
#[derive(Clone, Debug)]
pub struct SkeletonOutput {
    pub skeleton: ModuleSkeleton,
    pub diagnostics: Vec<Diagnostic>,
    pub usage: Option<TokenUsage>,
}

/// Token counts for one frontend call, as reported by the provider.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// The part of `input_tokens` the provider read from its prompt cache.
    pub cached_input_tokens: u64,
}

impl std::fmt::Display for TokenUsage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} input", self.input_tokens)?;
        if self.cached_input_tokens > 0 {
            write!(f, " ({} cached)", self.cached_input_tokens)?;
        }
        write!(f, ", {} output", self.output_tokens)
    }
}

/// A frontend failed to produce any HIR at all for this attempt (as
/// opposed to producing HIR that then carries error diagnostics, which is
/// a normal, successful [`FrontendOutput`] handled by the pipeline's
/// diagnostic gating rather than this error type).
#[derive(Debug, Error)]
pub enum FrontendError {
    #[error("{0}")]
    Failed(String),
    #[error("{0}")]
    Retryable(String),
    /// [`Self::Retryable`], with the wait the provider asked for.
    #[error("{0}")]
    RetryAfter(String, std::time::Duration),
    /// The reply failed to deserialize or failed [`crate::hir::validate`] --
    /// unlike [`Self::Failed`], the offending `raw_reply` is kept so the
    /// pipeline can build a repair request from it instead of just giving
    /// up. Not used for transport failures or an unrecognized diagnostic
    /// severity, which have no "prior reply" worth repairing.
    /// `usage` is what the rejected reply cost: it was still paid for.
    #[error("{message}")]
    InvalidHir {
        message: String,
        raw_reply: String,
        usage: Option<TokenUsage>,
    },
}

impl FrontendError {
    /// Attaches what the call cost to a rejected reply; envelope parsing,
    /// which builds `InvalidHir`, only sees the reply text.
    fn with_usage(mut self, spent: Option<TokenUsage>) -> Self {
        if let Self::InvalidHir { usage, .. } = &mut self {
            *usage = spent;
        }
        self
    }
}

/// Translates program-shaped source text into HIR. `Sync`, because the
/// pipeline makes different files' Pass 2 calls from several threads.
pub trait Frontend: Sync {
    /// Whether compiling `file` costs a model call. `false` for a file the
    /// frontend reads directly.
    fn needs_llm(&self, _file: &str) -> bool {
        true
    }

    /// Pass 1 of the "Agentic Frontend" two-stage generation: produces a
    /// signature-only [`ModuleSkeleton`] for `source`, with no function
    /// bodies. See SPEC.md's "Agentic Frontend" section. `other_skeletons`
    /// is every earlier file's already-confirmed skeleton from this same
    /// compile (Pass 1 runs sequentially, one file at a time) -- so this
    /// file can avoid choosing an export name that collides with one
    /// already taken, not just avoid contradicting an already-confirmed
    /// signature. Empty for the first file, or when there's only one file.
    fn compile_to_skeleton(
        &self,
        source: &str,
        file: &str,
        other_skeletons: &[ModuleSkeleton],
    ) -> Result<SkeletonOutput, FrontendError>;

    /// Pass 2: produces the full HIR for `source`, given every *other*
    /// file's already-confirmed [`ModuleSkeleton`] (from this compile's
    /// own Pass 1, across every input file) as additional context -- so
    /// this file's generation can be consistent with signatures already
    /// committed elsewhere in the compile, rather than guessing at them.
    /// Empty when there is only one file, or when the caller has no
    /// skeletons to offer yet.
    fn compile_to_hir(
        &self,
        source: &str,
        file: &str,
        other_skeletons: &[ModuleSkeleton],
    ) -> Result<FrontendOutput, FrontendError>;

    /// Repairs a Pass 1 failure: `prior_reply` is the invalid raw reply
    /// [`compile_to_skeleton`](Self::compile_to_skeleton) got back, and
    /// `diagnostics` are the compiler's own deterministic error message(s)
    /// (deserialize failure -- Pass 1 has no deeper semantic check). Asks
    /// for a complete corrected skeleton envelope, not a patch -- HIR nodes
    /// have no stable IDs and diagnostics carry no reliable span, so a
    /// patch can't be safely targeted.
    fn repair_skeleton(
        &self,
        source: &str,
        file: &str,
        prior_reply: &str,
        diagnostics: &[String],
        other_skeletons: &[ModuleSkeleton],
    ) -> Result<SkeletonOutput, FrontendError>;

    /// Repairs a Pass 2 failure: `prior_reply` is either the invalid raw
    /// reply [`compile_to_hir`](Self::compile_to_hir) got back, or (for a
    /// post-lowering repair) the JSON of an already-*valid* [`Module`] that
    /// failed to lower -- `diagnostics` names what's wrong either way
    /// (deserialize/type/ownership/control-flow error, or a lowering
    /// failure). Same full-envelope-not-a-patch rationale as
    /// [`repair_skeleton`](Self::repair_skeleton).
    fn repair_hir(
        &self,
        source: &str,
        file: &str,
        other_skeletons: &[ModuleSkeleton],
        prior_reply: &str,
        diagnostics: &[String],
    ) -> Result<FrontendOutput, FrontendError>;

    /// Whether the most recent `compile_to_hir` call for `file` was served
    /// from a cache. `None` for frontends with no caching concept (every
    /// frontend except [`CachingFrontend`], which overrides this) -- lets
    /// `main.rs`'s `-v` reporting query any `&dyn Frontend` uniformly
    /// without knowing whether caching is in play.
    fn cache_outcome(&self, _file: &str) -> Option<CacheOutcome> {
        None
    }

    /// Called by the pipeline once `file`'s `compile_to_hir` output has been
    /// proven good all the way through -- lowered *and* linked/assembled by
    /// clang without error, not just semantically valid HIR. Only
    /// [`CachingFrontend`] does anything with this (persists the pending
    /// write for `file`, which `compile_to_hir` stages in memory rather than
    /// writing immediately); every other frontend's default no-op is
    /// correct as-is. This is what keeps a response that fails at the
    /// clang/LLVM-verifier step (a real lowering bug, not an LLM mistake)
    /// from being cached and silently replayed on the next run instead of
    /// giving the model another chance.
    fn commit(&self, _file: &str) {}

    /// Drops what [`commit`](Self::commit) would persist for `file`'s body:
    /// the pipeline rejected the reply it just got, but may still succeed
    /// with the one it had before.
    fn discard_hir(&self, _file: &str) {}
}

/// Forwards every [`Frontend`] method to the boxed value's own
/// implementation -- without this, a `Box<dyn Frontend>` wrapped in
/// [`CachingFrontend`] would silently use this trait's *default* methods
/// (always a no-op/`None`) instead of dispatching to whatever the boxed
/// frontend actually implements.
impl Frontend for Box<dyn Frontend> {
    fn needs_llm(&self, file: &str) -> bool {
        self.as_ref().needs_llm(file)
    }

    fn compile_to_skeleton(
        &self,
        source: &str,
        file: &str,
        other_skeletons: &[ModuleSkeleton],
    ) -> Result<SkeletonOutput, FrontendError> {
        self.as_ref()
            .compile_to_skeleton(source, file, other_skeletons)
    }

    fn compile_to_hir(
        &self,
        source: &str,
        file: &str,
        other_skeletons: &[ModuleSkeleton],
    ) -> Result<FrontendOutput, FrontendError> {
        self.as_ref().compile_to_hir(source, file, other_skeletons)
    }

    fn repair_skeleton(
        &self,
        source: &str,
        file: &str,
        prior_reply: &str,
        diagnostics: &[String],
        other_skeletons: &[ModuleSkeleton],
    ) -> Result<SkeletonOutput, FrontendError> {
        self.as_ref()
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
        self.as_ref()
            .repair_hir(source, file, other_skeletons, prior_reply, diagnostics)
    }

    fn cache_outcome(&self, file: &str) -> Option<CacheOutcome> {
        self.as_ref().cache_outcome(file)
    }

    fn commit(&self, file: &str) {
        self.as_ref().commit(file)
    }

    fn discard_hir(&self, file: &str) {
        self.as_ref().discard_hir(file)
    }
}

/// A test-only frontend that returns a pre-programmed sequence of results:
/// the first `fail_until_call` calls fail, every call after that succeeds
/// with the same HIR and diagnostics. Used to exercise the pipeline's
/// retry policy and diagnostic handling without a live LLM.
pub struct MockFrontend {
    call_count: AtomicUsize,
    fail_until_call: usize,
    success_hir: Option<Module>,
    diagnostics: Vec<Diagnostic>,
    /// Overrides `compile_to_skeleton`'s source module when set -- needed
    /// by [`Self::invalid_always`], which has no `success_hir` (Pass 2
    /// never succeeds there) but still needs a valid skeleton for Pass 1 to
    /// get far enough to reach Pass 2 at all. Falls back to `success_hir`
    /// when `None`.
    skeleton_hir: Option<Module>,
    /// When set, `compile_to_hir` returns [`FrontendError::InvalidHir`]
    /// carrying this text instead of its normal success/transport-failure
    /// behavior -- simulates a reply that fails deserialization or
    /// `hir::validate`, needing repair rather than a blind resend.
    invalid_reply: Option<String>,
    repair_call_count: AtomicUsize,
    /// `repair_hir`'s first `repair_fail_until_call` calls return
    /// `Retryable` (transport failure *during* a repair call) before
    /// succeeding with `success_hir` -- lets a test prove transport
    /// retries still apply inside the semantic repair loop.
    repair_fail_until_call: usize,
    /// When true, `repair_hir` always returns `InvalidHir` -- simulates a
    /// model that never produces a valid repair, for exhausting the
    /// semantic repair budget.
    repair_always_invalid: bool,
    /// Overrides `repair_hir`'s success payload when set, distinct from
    /// `success_hir` -- needed by [`Self::lowering_fails_then_repaired`],
    /// where the *initial* `compile_to_hir` call must return a different
    /// (unlowerable) module than the eventual repair. Falls back to
    /// `success_hir` when `None`, preserving every other constructor's
    /// existing behavior (repair returns the same module the initial call
    /// would have).
    lowering_repair_hir: Option<Module>,
    /// Overrides `diagnostics` on `repair_hir` replies when set.
    repair_diagnostics: Option<Vec<Diagnostic>>,
}

impl MockFrontend {
    /// Diagnostics carried by `repair_hir` replies (and no others).
    #[cfg(test)]
    pub(crate) fn set_repair_diagnostics(&mut self, diagnostics: Vec<Diagnostic>) {
        self.repair_diagnostics = Some(diagnostics);
    }

    /// Every call succeeds with `hir` and no diagnostics.
    pub fn succeeding(hir: Module) -> Self {
        Self {
            call_count: AtomicUsize::new(0),
            fail_until_call: 0,
            success_hir: Some(hir),
            diagnostics: Vec::new(),
            skeleton_hir: None,
            invalid_reply: None,
            repair_call_count: AtomicUsize::new(0),
            repair_fail_until_call: 0,
            repair_always_invalid: false,
            lowering_repair_hir: None,
            repair_diagnostics: None,
        }
    }

    /// Every call succeeds with `hir`, carrying the given diagnostics.
    pub fn succeeding_with_diagnostics(hir: Module, diagnostics: Vec<Diagnostic>) -> Self {
        Self {
            call_count: AtomicUsize::new(0),
            fail_until_call: 0,
            success_hir: Some(hir),
            diagnostics,
            skeleton_hir: None,
            invalid_reply: None,
            repair_call_count: AtomicUsize::new(0),
            repair_fail_until_call: 0,
            repair_always_invalid: false,
            lowering_repair_hir: None,
            repair_diagnostics: None,
        }
    }

    /// The first `failures` calls return `Err`; every call after that
    /// succeeds with `hir`.
    pub fn failing_then_succeeding(failures: usize, hir: Module) -> Self {
        Self {
            call_count: AtomicUsize::new(0),
            fail_until_call: failures,
            success_hir: Some(hir),
            diagnostics: Vec::new(),
            skeleton_hir: None,
            invalid_reply: None,
            repair_call_count: AtomicUsize::new(0),
            repair_fail_until_call: 0,
            repair_always_invalid: false,
            lowering_repair_hir: None,
            repair_diagnostics: None,
        }
    }

    /// Every call returns `Err`.
    pub fn always_failing() -> Self {
        Self {
            call_count: AtomicUsize::new(0),
            fail_until_call: usize::MAX,
            success_hir: None,
            diagnostics: Vec::new(),
            skeleton_hir: None,
            invalid_reply: None,
            repair_call_count: AtomicUsize::new(0),
            repair_fail_until_call: 0,
            repair_always_invalid: false,
            lowering_repair_hir: None,
            repair_diagnostics: None,
        }
    }

    /// Pass 2's first `compile_to_hir` call returns `InvalidHir` carrying
    /// `invalid_reply`; the next `repair_hir` call succeeds with
    /// `repaired_hir`.
    pub fn invalid_then_repaired(invalid_reply: impl Into<String>, repaired_hir: Module) -> Self {
        Self {
            call_count: AtomicUsize::new(0),
            fail_until_call: 0,
            success_hir: Some(repaired_hir.clone()),
            diagnostics: Vec::new(),
            skeleton_hir: Some(repaired_hir),
            invalid_reply: Some(invalid_reply.into()),
            repair_call_count: AtomicUsize::new(0),
            repair_fail_until_call: 0,
            repair_always_invalid: false,
            lowering_repair_hir: None,
            repair_diagnostics: None,
        }
    }

    /// Like [`Self::invalid_then_repaired`], but `repair_hir`'s first
    /// `repair_failures` calls fail with a transport-retryable error before
    /// the eventual repair succeeds with `repaired_hir`.
    pub fn invalid_then_repair_transport_retry(
        invalid_reply: impl Into<String>,
        repair_failures: usize,
        repaired_hir: Module,
    ) -> Self {
        Self {
            call_count: AtomicUsize::new(0),
            fail_until_call: 0,
            success_hir: Some(repaired_hir.clone()),
            diagnostics: Vec::new(),
            skeleton_hir: Some(repaired_hir),
            invalid_reply: Some(invalid_reply.into()),
            repair_call_count: AtomicUsize::new(0),
            repair_fail_until_call: repair_failures,
            repair_always_invalid: false,
            lowering_repair_hir: None,
            repair_diagnostics: None,
        }
    }

    /// Pass 2 never succeeds: `compile_to_hir` and every `repair_hir` call
    /// return `InvalidHir` -- exhausts the semantic repair budget.
    /// `skeleton_source` lets Pass 1 still succeed, since Pass 2 is never
    /// reached without it.
    pub fn invalid_always(skeleton_source: Module, invalid_reply: impl Into<String>) -> Self {
        Self {
            call_count: AtomicUsize::new(0),
            fail_until_call: 0,
            success_hir: None,
            diagnostics: Vec::new(),
            skeleton_hir: Some(skeleton_source),
            invalid_reply: Some(invalid_reply.into()),
            repair_call_count: AtomicUsize::new(0),
            repair_fail_until_call: 0,
            repair_always_invalid: true,
            lowering_repair_hir: None,
            repair_diagnostics: None,
        }
    }

    /// `compile_to_hir` succeeds with `unlowerable_hir` -- valid per
    /// `hir::validate`, but expected to fail `lower::lower_module` -- and
    /// `repair_hir` succeeds with a *different* module, `repaired_hir`,
    /// that does lower cleanly. Models a post-lowering repair, where the
    /// initial reply is semantically valid HIR the backend can't yet lower.
    pub fn lowering_fails_then_repaired(unlowerable_hir: Module, repaired_hir: Module) -> Self {
        Self {
            call_count: AtomicUsize::new(0),
            fail_until_call: 0,
            success_hir: Some(unlowerable_hir),
            diagnostics: Vec::new(),
            skeleton_hir: Some(repaired_hir.clone()),
            invalid_reply: None,
            repair_call_count: AtomicUsize::new(0),
            repair_fail_until_call: 0,
            repair_always_invalid: false,
            lowering_repair_hir: Some(repaired_hir),
            repair_diagnostics: None,
        }
    }
}

impl Frontend for MockFrontend {
    /// A simple success-only skeleton response derived from `success_hir`
    /// (via [`Module::to_skeleton`]) -- does not consume `fail_until_call`/
    /// `call_count`, which stay scoped to `compile_to_hir`'s own retry
    /// behavior, unchanged from before this method existed. A mock with no
    /// configured `success_hir` (`always_failing`) fails here too, rather
    /// than panicking, so that configuration's contract holds for Pass 1
    /// as well as Pass 2.
    fn compile_to_skeleton(
        &self,
        _source: &str,
        file: &str,
        _other_skeletons: &[ModuleSkeleton],
    ) -> Result<SkeletonOutput, FrontendError> {
        match self.skeleton_hir.as_ref().or(self.success_hir.as_ref()) {
            Some(hir) => Ok(SkeletonOutput {
                skeleton: hir.to_skeleton(),
                diagnostics: Vec::new(),
                usage: None,
            }),
            None => Err(FrontendError::Retryable(format!(
                "{file}: mock frontend has no configured skeleton"
            ))),
        }
    }

    fn compile_to_hir(
        &self,
        _source: &str,
        file: &str,
        _other_skeletons: &[ModuleSkeleton],
    ) -> Result<FrontendOutput, FrontendError> {
        if let Some(raw) = &self.invalid_reply {
            return Err(FrontendError::InvalidHir {
                message: format!("{file}: mock frontend produced invalid HIR"),
                raw_reply: raw.clone(),
                usage: None,
            });
        }

        let attempt = self.call_count.fetch_add(1, Ordering::SeqCst) + 1;

        if attempt <= self.fail_until_call {
            return Err(FrontendError::Retryable(format!(
                "{file}: mock frontend attempt {attempt} failed"
            )));
        }

        Ok(FrontendOutput {
            hir: self
                .success_hir
                .clone()
                .expect("MockFrontend configured to always fail should never reach this branch"),
            diagnostics: self.diagnostics.clone(),
            usage: None,
        })
    }

    fn repair_skeleton(
        &self,
        source: &str,
        file: &str,
        _prior_reply: &str,
        _diagnostics: &[String],
        other_skeletons: &[ModuleSkeleton],
    ) -> Result<SkeletonOutput, FrontendError> {
        self.compile_to_skeleton(source, file, other_skeletons)
    }

    fn repair_hir(
        &self,
        _source: &str,
        file: &str,
        _other_skeletons: &[ModuleSkeleton],
        _prior_reply: &str,
        _diagnostics: &[String],
    ) -> Result<FrontendOutput, FrontendError> {
        if self.repair_always_invalid {
            return Err(FrontendError::InvalidHir {
                message: format!("{file}: mock frontend repair still invalid"),
                raw_reply: "still invalid".to_string(),
                usage: None,
            });
        }

        let attempt = self.repair_call_count.fetch_add(1, Ordering::SeqCst) + 1;

        if attempt <= self.repair_fail_until_call {
            return Err(FrontendError::Retryable(format!(
                "{file}: mock frontend repair attempt {attempt} failed"
            )));
        }

        Ok(FrontendOutput {
            hir: self
                .lowering_repair_hir
                .clone()
                .or_else(|| self.success_hir.clone())
                .expect("MockFrontend repair configured without a success_hir"),
            diagnostics: self
                .repair_diagnostics
                .clone()
                .unwrap_or_else(|| self.diagnostics.clone()),
            usage: None,
        })
    }
}

/// A failed request. One that timed out after connecting is not resent: the
/// provider may still be generating (and billing) its reply, and a second
/// try would wait just as long.
pub(crate) fn send_failure(timed_out: bool, connecting: bool, message: String) -> FrontendError {
    if timed_out && !connecting {
        FrontendError::Failed(format!("{message} (timed out; not resent)"))
    } else {
        FrontendError::Retryable(message)
    }
}

/// The `retry-after` header, in its seconds form. The HTTP-date form is left
/// to the pipeline's own backoff.
pub(crate) fn retry_after(headers: &reqwest::header::HeaderMap) -> Option<std::time::Duration> {
    let value = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?;
    value
        .trim()
        .parse()
        .ok()
        .map(std::time::Duration::from_secs)
}

/// Fails with [`FrontendError::RetryAfter`] if `parsed` is a retryable reply
/// and the provider named a `wait`; otherwise leaves it to the caller.
pub(crate) fn honour_retry_after<T>(
    wait: Option<std::time::Duration>,
    parsed: Result<T, FrontendError>,
) -> Result<(), FrontendError> {
    match (wait, parsed) {
        (Some(wait), Err(FrontendError::Retryable(message))) => {
            Err(FrontendError::RetryAfter(message, wait))
        }
        _ => Ok(()),
    }
}

pub(crate) fn read_response_body(
    mut response: reqwest::blocking::Response,
    file: &str,
) -> Result<String, FrontendError> {
    use std::io::Read;
    let mut body_bytes = Vec::new();
    let mut chunk = [0; 8192];
    loop {
        let n = response.read(&mut chunk).map_err(|e| {
            let timed_out = e
                .get_ref()
                .and_then(|e| e.downcast_ref::<reqwest::Error>())
                .is_some_and(reqwest::Error::is_timeout);
            let message = format!("{file}: error: failed to read API response body: {e}");
            send_failure(timed_out, false, message)
        })?;
        if n == 0 {
            break;
        }
        body_bytes.extend_from_slice(&chunk[..n]);
        if body_bytes.len() > 10 * 1024 * 1024 {
            return Err(FrontendError::Failed(format!(
                "{file}: error: API response exceeded 10MB limit"
            )));
        }
    }
    String::from_utf8(body_bytes).map_err(|e| {
        FrontendError::Failed(format!(
            "{file}: error: failed to parse response body as UTF-8: {e}"
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_request_that_timed_out_after_connecting_is_not_resent() {
        let failure = |timed_out, connecting| send_failure(timed_out, connecting, "m".into());

        assert!(matches!(
            failure(true, false),
            FrontendError::Failed(m) if m.contains("not resent")
        ));
        for (timed_out, connecting) in [(true, true), (false, true), (false, false)] {
            assert!(matches!(
                failure(timed_out, connecting),
                FrontendError::Retryable(_)
            ));
        }
    }

    #[test]
    fn retry_after_is_read_in_seconds() {
        let read = |value: &str| {
            let mut headers = reqwest::header::HeaderMap::new();
            headers.insert(reqwest::header::RETRY_AFTER, value.parse().unwrap());
            retry_after(&headers)
        };

        assert_eq!(read("7"), Some(std::time::Duration::from_secs(7)));
        assert_eq!(read("Wed, 21 Oct 2026 07:28:00 GMT"), None);
        assert_eq!(retry_after(&Default::default()), None);
    }

    #[test]
    fn only_a_retryable_reply_takes_the_servers_wait() {
        let wait = Some(std::time::Duration::from_secs(7));
        let retryable = || Err::<(), _>(FrontendError::Retryable("busy".into()));

        assert!(matches!(
            honour_retry_after(wait, retryable()),
            Err(FrontendError::RetryAfter(m, w)) if m == "busy" && Some(w) == wait
        ));
        assert!(honour_retry_after(None, retryable()).is_ok());
        assert!(honour_retry_after(wait, Err::<(), _>(FrontendError::Failed("no".into()))).is_ok());
    }

    #[test]
    fn token_usage_mentions_cache_reads_only_when_there_are_some() {
        let mut usage = TokenUsage {
            input_tokens: 1200,
            output_tokens: 3,
            cached_input_tokens: 0,
        };
        assert_eq!(usage.to_string(), "1200 input, 3 output");

        usage.cached_input_tokens = 1000;
        assert_eq!(usage.to_string(), "1200 input (1000 cached), 3 output");
    }

    #[test]
    fn mock_frontend_derives_a_skeleton_from_its_configured_hir() {
        let module = Module {
            name: "app".to_string(),
            exports: vec!["helper".to_string()],
            imports: vec![],
            adts: vec![],
            doc: String::new(),
            functions: vec![crate::hir::Function {
                name: "helper".to_string(),
                params: vec![crate::hir::Param {
                    name: "n".to_string(),
                    ty: crate::hir::Ty::I64,
                }],
                ret_ty: crate::hir::Ty::I64,
                doc: String::new(),
                body: vec![crate::hir::Stmt::Return {
                    value: Some(crate::hir::Expr::Var {
                        name: "n".to_string(),
                        ty: crate::hir::Ty::I64,
                    }),
                }],
            }],
        };
        let mock = MockFrontend::succeeding(module.clone());

        let output = mock
            .compile_to_skeleton("irrelevant source", "app.txt", &[])
            .expect("configured MockFrontend should produce a skeleton");

        assert_eq!(output.skeleton, module.to_skeleton());
    }

    #[test]
    fn mock_frontend_with_no_configured_hir_fails_to_produce_a_skeleton_too() {
        let mock = MockFrontend::always_failing();

        let err = mock
            .compile_to_skeleton("irrelevant source", "app.txt", &[])
            .expect_err("an always-failing MockFrontend should fail Pass 1 too, not panic");

        assert!(matches!(err, FrontendError::Retryable(_)));
    }

    #[test]
    fn skeleton_request_message_omits_other_skeletons_context_when_empty() {
        let message = skeleton_request_message("some input", &[]);
        assert_eq!(message, skeleton_request_message("some input", &[]));
        assert!(!message.contains("Other modules already confirmed"));
        assert!(message.contains("some input"));
    }

    #[test]
    fn skeleton_request_message_includes_earlier_files_confirmed_exports_and_docs() {
        let module = Module {
            name: "map".to_string(),
            exports: vec!["get_symbol".to_string()],
            imports: vec![],
            adts: vec![],
            doc: String::new(),
            functions: vec![crate::hir::Function {
                name: "get_symbol".to_string(),
                params: vec![],
                ret_ty: crate::hir::Ty::Str,
                body: vec![],
                doc: "Returns the map tile's display character.".to_string(),
            }],
        };
        let message = skeleton_request_message("some input", &[module.to_skeleton()]);
        assert!(message.contains("Other modules already confirmed"));
        assert!(message.contains("do not reuse a"));
        assert!(message.contains("\"get_symbol\""));
        assert!(message.contains("Returns the map tile's display character."));
    }

    #[test]
    fn explicit_provider_always_wins_regardless_of_env() {
        let result = select_provider_from(Some(Provider::Gemini), &[]);
        assert_eq!(result.unwrap(), Provider::Gemini);

        let result = select_provider_from(
            Some(Provider::Claude),
            &["OPENAI_API_KEY", "GEMINI_API_KEY"],
        );
        assert_eq!(result.unwrap(), Provider::Claude);
    }

    #[test]
    fn auto_detects_the_single_configured_provider() {
        assert_eq!(
            select_provider_from(None, &["ANTHROPIC_API_KEY"]).unwrap(),
            Provider::Claude
        );
        assert_eq!(
            select_provider_from(None, &["OPENAI_API_KEY"]).unwrap(),
            Provider::OpenAI
        );
        assert_eq!(
            select_provider_from(None, &["GEMINI_API_KEY"]).unwrap(),
            Provider::Gemini
        );
    }

    #[test]
    fn no_provider_configured_is_a_clear_error() {
        let err = select_provider_from(None, &[]).expect_err("no keys should fail");
        assert!(err.to_string().contains("no LLM provider configured"));
    }

    #[test]
    fn multiple_providers_configured_without_explicit_choice_is_a_clear_error() {
        let err = select_provider_from(None, &["ANTHROPIC_API_KEY", "OPENAI_API_KEY"])
            .expect_err("ambiguous keys should fail");
        let message = err.to_string();
        assert!(message.contains("claude"));
        assert!(message.contains("openai"));
        assert!(message.contains("--provider"));
    }

    #[test]
    fn build_frontend_fails_cleanly_when_the_selected_providers_key_is_missing() {
        // Constructing via build_frontend goes through each provider's
        // from_env(), which reads real process env -- this only asserts
        // the failure path is reachable and well-formed, not the specific
        // key state of this process (which the test doesn't control).
        for provider in [
            Provider::Claude,
            Provider::OpenAI,
            Provider::Gemini,
            Provider::XAI,
            Provider::Mistral,
        ] {
            match build_frontend(provider, None, None, None, false, build_system_prompt(&[])) {
                Ok(_) => {} // a key happens to be set in this environment
                Err(e) => assert!(!e.to_string().is_empty()),
            }
        }
    }

    #[test]
    fn build_frontend_explicit_api_key_overrides_a_missing_env_var() {
        // Regardless of this process's real env, an explicit key should
        // always be enough to construct successfully.
        for provider in [
            Provider::Claude,
            Provider::OpenAI,
            Provider::Gemini,
            Provider::XAI,
            Provider::Mistral,
        ] {
            let frontend = build_frontend(
                provider,
                Some("explicit-test-key".to_string()),
                None,
                None,
                false,
                build_system_prompt(&[]),
            );
            assert!(
                frontend.is_ok(),
                "explicit key should be sufficient for {provider:?}"
            );
        }
    }

    #[test]
    fn list_models_with_no_provider_lists_all_five_in_fixed_order() {
        let listing = list_models(None, None).expect("fallback listing never fails");
        let providers: Vec<Provider> = listing.iter().map(|(p, _)| *p).collect();
        assert_eq!(
            providers,
            vec![
                Provider::Claude,
                Provider::OpenAI,
                Provider::Gemini,
                Provider::XAI,
                Provider::Mistral
            ]
        );
        for (_, models) in &listing {
            assert!(!models.is_empty());
        }
    }

    #[test]
    fn list_models_with_a_provider_lists_only_that_provider() {
        let listing =
            list_models(Some(Provider::Gemini), None).expect("fallback listing never fails");
        assert_eq!(listing.len(), 1);
        assert_eq!(listing[0].0, Provider::Gemini);
    }

    #[test]
    fn effort_as_str_matches_wire_level_names() {
        assert_eq!(Effort::Low.as_str(), "low");
        assert_eq!(Effort::Medium.as_str(), "medium");
        assert_eq!(Effort::High.as_str(), "high");
    }

    #[test]
    fn effort_gemini_thinking_budgets_are_strictly_ordered() {
        assert!(
            Effort::Low.as_gemini_thinking_budget() < Effort::Medium.as_gemini_thinking_budget()
        );
        assert!(
            Effort::Medium.as_gemini_thinking_budget() < Effort::High.as_gemini_thinking_budget()
        );
    }

    #[test]
    fn build_frontend_with_an_effort_level_still_constructs() {
        for provider in [
            Provider::Claude,
            Provider::OpenAI,
            Provider::Gemini,
            Provider::XAI,
            Provider::Mistral,
        ] {
            let frontend = build_frontend(
                provider,
                Some("explicit-test-key".to_string()),
                None,
                Some(Effort::Low),
                false,
                build_system_prompt(&[]),
            );
            assert!(
                frontend.is_ok(),
                "effort should not block construction for {provider:?}"
            );
        }
    }

    #[test]
    fn list_models_needs_no_api_key() {
        // Unlike build_frontend, list_models must succeed with zero
        // configuration -- with no key available, it falls back to a
        // static default entry per provider instead of failing.
        for provider in [
            Provider::Claude,
            Provider::OpenAI,
            Provider::Gemini,
            Provider::XAI,
            Provider::Mistral,
        ] {
            assert!(list_models(Some(provider), None).is_ok());
        }
    }

    #[test]
    fn repair_message_bullets_every_line_of_a_multi_line_diagnostic() {
        let diagnostics = ["first\nsecond".to_string(), "third".to_string()];

        let message = repair_request_message("src", "prior", &diagnostics, &[]);

        assert!(
            message.contains("Diagnostics:\n- first\n- second\n- third\n\n"),
            "{message}"
        );
    }
}
