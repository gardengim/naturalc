use std::path::{Path, PathBuf};
use std::time::Instant;

use clap::Parser;
use naturalc::cli::{Args, EmitKind};
use naturalc::frontend::{
    self, CacheOutcome, CachingFrontend, Frontend, FrontendError, FrontendOutput, SkeletonOutput,
};
use naturalc::hir::ModuleSkeleton;
use naturalc::{hir, link, pipeline, stdlib};

/// Where `CachingFrontend` reads/writes cache entries, relative to the
/// current working directory. Project-local and gitignored, like `target/`.
const CACHE_DIR: &str = ".naturalc/cache";

fn main() {
    load_dotenv();
    let args = Args::parse();

    if args.verbose {
        eprintln!("naturalc: {args:?}");
    }

    let (provider_hint, model) = exit_on_usage_error(resolve_provider_and_model(
        args.provider,
        args.model.clone(),
    ));
    exit_on_usage_error(check_api_key_has_provider(&args, provider_hint));

    if args.list_models {
        print_model_list(provider_hint, args.api_key.clone());
        return;
    }

    exit_on_usage_error(check_output_args(&args));
    exit_on_error(check_inputs_readable(&args));

    if args.inputs.iter().all(|p| !needs_live_frontend(p)) {
        // The dev-path never calls an LLM, so there's nothing to cache --
        // and never wrapping it means it never creates `.naturalc/`.
        run_backend(&args, &HirJsonFrontend);
        return;
    }

    // Some, but not all, inputs are `.nir` -- a hand-authored library
    // (SPEC.md's "Native Primitives, Part 1") alongside an LLM-compiled
    // user file. The live frontend below is still needed for the
    // non-`.nir` files, but every `.nir` file must route around it
    // entirely, same as the all-`.nir` branch above.
    let mixed_sources = args.inputs.iter().any(|p| is_hir_json(p));

    let provider = exit_on_error(frontend::select_provider(provider_hint));
    let system_prompt = frontend::build_system_prompt(&lib_modules_for_prompt(&args));
    let built_frontend = exit_on_error(frontend::build_frontend(
        provider,
        args.api_key.clone(),
        model,
        args.effort,
        args.verbose,
        system_prompt.clone(),
    ));

    let built_frontend: Box<dyn Frontend> = Box::new(ProgressFrontend {
        inner: built_frontend,
        provider,
    });
    if should_use_cache(&args) {
        let live = CachingFrontend::new(built_frontend, CACHE_DIR, args.verbose, system_prompt);
        if mixed_sources {
            run_backend(&args, &MixedFrontend { live: &live });
        } else {
            run_backend(&args, &live);
        }
    } else if mixed_sources {
        run_backend(
            &args,
            &MixedFrontend {
                live: built_frontend.as_ref(),
            },
        );
    } else {
        run_backend(&args, built_frontend.as_ref());
    }
}

/// Prints one stderr line before each call to the model, so a slow compile
/// shows what it is waiting on. Sits inside `CachingFrontend`, so a cache
/// hit never reaches it.
struct ProgressFrontend {
    inner: Box<dyn Frontend>,
    provider: frontend::Provider,
}

impl ProgressFrontend {
    fn announce(&self, file: &str, step: &str) {
        eprintln!(
            "naturalc: asking {} to {step} `{file}`...",
            self.provider.as_str()
        );
    }
}

impl Frontend for ProgressFrontend {
    fn compile_to_skeleton(
        &self,
        source: &str,
        file: &str,
        other_skeletons: &[ModuleSkeleton],
    ) -> Result<SkeletonOutput, FrontendError> {
        self.announce(file, "outline");
        self.inner
            .compile_to_skeleton(source, file, other_skeletons)
    }

    fn compile_to_hir(
        &self,
        source: &str,
        file: &str,
        other_skeletons: &[ModuleSkeleton],
    ) -> Result<FrontendOutput, FrontendError> {
        self.announce(file, "compile");
        self.inner.compile_to_hir(source, file, other_skeletons)
    }

    fn repair_skeleton(
        &self,
        source: &str,
        file: &str,
        prior_reply: &str,
        diagnostics: &[String],
        other_skeletons: &[ModuleSkeleton],
    ) -> Result<SkeletonOutput, FrontendError> {
        self.announce(file, "repair the outline of");
        self.inner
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
        self.announce(file, "repair");
        self.inner
            .repair_hir(source, file, other_skeletons, prior_reply, diagnostics)
    }
}

/// A key given with `--api-key` has no environment variable to say which
/// provider it belongs to, so the provider must be named alongside it.
fn check_api_key_has_provider(
    args: &Args,
    provider_hint: Option<frontend::Provider>,
) -> Result<(), String> {
    if args.api_key.is_some() && provider_hint.is_none() {
        return Err(
            "`--api-key` needs `--provider` to say which provider the key is for \
             (e.g. `--provider=claude --api-key ...`), or a `<provider>/` model prefix"
                .to_string(),
        );
    }
    Ok(())
}

#[cfg(unix)]
fn same_file(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let id = |p: &Path| std::fs::metadata(p).map(|m| (m.dev(), m.ino())).ok();
    id(a).is_some() && id(a) == id(b)
}

#[cfg(not(unix))]
fn same_file(_: &Path, _: &Path) -> bool {
    false
}

/// Usage checks on the output path, run before any compile work. Returns
/// the message for a usage error (exit 2).
fn check_output_args(args: &Args) -> Result<(), String> {
    let Some(output_arg) = &args.output else {
        return Ok(());
    };
    if output_arg.is_dir() {
        return Err(format!(
            "`-o {}` is a directory; name the output file inside it",
            output_arg.display()
        ));
    }
    if let Some(parent) = output_arg.parent().filter(|p| !p.as_os_str().is_empty())
        && !parent.is_dir()
    {
        return Err(format!(
            "`-o {}`: the directory `{}` does not exist",
            output_arg.display(),
            parent.display()
        ));
    }
    let Some(output) = canonical_path(output_arg) else {
        return Ok(());
    };
    for input in resolve_inputs(args) {
        if canonical_path(&input).as_ref() == Some(&output) || same_file(&input, output_arg) {
            return Err(format!(
                "`-o {}` names the input `{}`; the output would overwrite the source. \
                 Pass a different output path",
                output_arg.display(),
                input.display()
            ));
        }
    }
    if args.inputs.len() > 1 && (args.compile_only || args.emit == Some(EmitKind::Llvm)) {
        return Err(format!(
            "`-o` with `-c` or `--emit=llvm` needs a single input; each input is written \
             to its own file named after its stem (got {} inputs)",
            args.inputs.len()
        ));
    }
    Ok(())
}

/// Every input must be readable before any provider is chosen, so a typo
/// in a file name is reported as that, not as a missing API key.
fn check_inputs_readable(args: &Args) -> Result<(), String> {
    for input in resolve_inputs(args) {
        if let Err(e) = std::fs::File::open(&input) {
            let mut message = format!("failed to read `{}`: {e}", input.display());
            if input.is_relative() {
                let cwd = std::env::current_dir()
                    .map(|d| d.display().to_string())
                    .unwrap_or_else(|_| "?".to_string());
                message.push_str(&format!(
                    " (a relative path is relative to the current directory `{cwd}`; \
                     `-I <DIR>` adds directories to search)"
                ));
            }
            return Err(message);
        }
    }
    Ok(())
}

/// The absolute, symlink-resolved form of `path`. A path that does not
/// exist yet resolves through its parent directory, so an output can be
/// compared with an input before anything is written.
fn canonical_path(path: &Path) -> Option<PathBuf> {
    if let Ok(resolved) = std::fs::canonicalize(path) {
        return Some(resolved);
    }
    let name = path.file_name()?;
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    Some(std::fs::canonicalize(parent).ok()?.join(name))
}

/// Dispatches each call by `file`'s extension: `.nir` -> [`HirJsonFrontend`]
/// (parse directly, no LLM); anything else -> `live`. Lets a hand-authored
/// `.nir` library and an LLM-compiled user file compile together in one
/// run -- see SPEC.md's "Native Primitives, Part 1". `cache_outcome`/
/// `commit` are forwarded to `live` unconditionally rather than gated on
/// the file kind: a `.nir` file never reaches `live`'s `compile_to_hir`
/// in the first place, so `live`'s cache log simply has no entry for it
/// and these calls are no-ops for that file -- correct without needing a
/// second `is_hir_json` check here.
struct MixedFrontend<'a> {
    live: &'a dyn Frontend,
}

impl Frontend for MixedFrontend<'_> {
    fn needs_llm(&self, file: &str) -> bool {
        !is_hir_json(Path::new(file))
    }

    fn compile_to_skeleton(
        &self,
        source: &str,
        file: &str,
        other_skeletons: &[ModuleSkeleton],
    ) -> Result<SkeletonOutput, FrontendError> {
        if is_hir_json(Path::new(file)) {
            HirJsonFrontend.compile_to_skeleton(source, file, other_skeletons)
        } else {
            self.live.compile_to_skeleton(source, file, other_skeletons)
        }
    }

    fn compile_to_hir(
        &self,
        source: &str,
        file: &str,
        other_skeletons: &[ModuleSkeleton],
    ) -> Result<FrontendOutput, FrontendError> {
        if is_hir_json(Path::new(file)) {
            HirJsonFrontend.compile_to_hir(source, file, other_skeletons)
        } else {
            self.live.compile_to_hir(source, file, other_skeletons)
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
        if is_hir_json(Path::new(file)) {
            HirJsonFrontend.repair_skeleton(source, file, prior_reply, diagnostics, other_skeletons)
        } else {
            self.live
                .repair_skeleton(source, file, prior_reply, diagnostics, other_skeletons)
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
        if is_hir_json(Path::new(file)) {
            HirJsonFrontend.repair_hir(source, file, other_skeletons, prior_reply, diagnostics)
        } else {
            self.live
                .repair_hir(source, file, other_skeletons, prior_reply, diagnostics)
        }
    }

    fn cache_outcome(&self, file: &str) -> Option<CacheOutcome> {
        self.live.cache_outcome(file)
    }

    fn commit(&self, file: &str) {
        self.live.commit(file);
    }

    fn discard_hir(&self, file: &str) {
        self.live.discard_hir(file);
    }
}

/// Loads `.env` from the current working directory only -- never
/// `dotenvy::dotenv()`'s default of walking up parent directories, which
/// risks silently picking up an unrelated project's `.env` when naturalc
/// runs from a nested working directory. Fills in only environment
/// variables not already set in the real environment (`from_path`'s own
/// default behavior, not `from_path_override`) -- a real env var set
/// before naturalc ran always wins over the same key in `.env`. A missing
/// `.env` is not an error; a `.env` that exists but fails to parse (or
/// isn't readable) is a clear usage error, exit code 2, per this
/// project's "0 success, 1 compile error, 2 usage error" convention --
/// never silently ignored, since a malformed file the user clearly meant
/// to use is a real mistake worth surfacing.
fn load_dotenv() {
    match dotenvy::from_path(".env") {
        Ok(()) => {}
        Err(dotenvy::Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(dotenvy::Error::LineParse(statement, _)) => {
            let first = statement.lines().next().unwrap_or("").trim();
            let text = std::fs::read_to_string(".env").unwrap_or_default();
            match text.find(&statement) {
                Some(pos) => eprintln!(
                    "naturalc: `.env` line {}: cannot parse `{first}` (expected `KEY=value`)",
                    text[..pos].matches('\n').count() + 1
                ),
                None => {
                    eprintln!("naturalc: `.env`: cannot parse `{first}` (expected `KEY=value`)")
                }
            }
            std::process::exit(2);
        }
        Err(e) => {
            eprintln!("naturalc: failed to load `.env`: {e}");
            std::process::exit(2);
        }
    }
}

/// Whether HIR caching should wrap the live frontend for this run. A pure
/// policy check, extracted for testability -- mirrors
/// `frontend::select_provider_from`'s pattern of separating a decision from
/// the side effects (constructing `CachingFrontend`, touching disk) around it.
fn should_use_cache(args: &Args) -> bool {
    if args.no_cache {
        return false;
    }
    if let Ok(metadata) = std::fs::symlink_metadata(CACHE_DIR)
        && metadata.is_symlink()
    {
        if args.verbose {
            eprintln!(
                "naturalc: cache disabled because `{}` is a symlink",
                CACHE_DIR
            );
        }
        return false;
    }
    true
}

/// Unwrap `result`, or print it as `naturalc: {e}` and exit(1) -- the
/// uniform failure path for every frontend/pipeline/link stage that
/// reports its own complete error message (as opposed to the input-reading
/// paths below, which add their own "failed to read/write `<path>`" context
/// around a raw io::Error).
fn exit_on_error<T, E: std::fmt::Display>(result: Result<T, E>) -> T {
    match result {
        Ok(value) => value,
        Err(e) => {
            eprintln!("naturalc: {e}");
            std::process::exit(1);
        }
    }
}

/// Same shape as [`exit_on_error`], for a usage error (bad CLI input, not
/// a compile failure) -- exit code 2, per this project's "0 success, 1
/// compile error, 2 usage error" convention.
fn exit_on_usage_error<T, E: std::fmt::Display>(result: Result<T, E>) -> T {
    match result {
        Ok(value) => value,
        Err(e) => {
            eprintln!("naturalc: {e}");
            std::process::exit(2);
        }
    }
}

/// `--list-models`: print known model(s) per provider (or just `provider`
/// if given) and let `main` return -- no `<INPUT>` needed; works with no
/// API key too (falls back to a static default per provider), but prints
/// the real live listing when a key is available (`--api-key`, or that
/// provider's own environment variable).
fn print_model_list(provider: Option<naturalc::frontend::Provider>, api_key: Option<String>) {
    let listing = exit_on_error(frontend::list_models(provider, api_key.as_deref()));
    for (provider, models) in listing {
        for model in models {
            println!(
                "{}: {} — {}",
                provider.as_str(),
                model.name,
                model.description
            );
        }
    }
}

/// Splits a `"<provider>/<model>"`-shaped `--model` argument into its
/// provider and bare model name -- the same shorthand LiteLLM/OpenRouter
/// use (e.g. `gemini/gemini-3-flash-preview`, `anthropic/claude-opus-4-8`).
/// `None` if `model` has no recognized provider prefix; treated as a bare
/// model name unchanged, same as before this existed. Case-insensitive;
/// accepts each provider's common alternate name (`anthropic` for Claude,
/// `google` for Gemini, `grok` for xAI) alongside `Provider::as_str`'s own
/// spelling.
fn split_provider_prefixed_model(model: &str) -> Option<(frontend::Provider, &str)> {
    let (prefix, rest) = model.split_once('/')?;
    let provider = match prefix.to_ascii_lowercase().as_str() {
        "claude" | "anthropic" => frontend::Provider::Claude,
        "openai" => frontend::Provider::OpenAI,
        "gemini" | "google" => frontend::Provider::Gemini,
        "xai" | "grok" => frontend::Provider::XAI,
        "mistral" => frontend::Provider::Mistral,
        _ => return None,
    };
    Some((provider, rest))
}

/// Resolves the effective provider hint and bare model name from
/// `--provider` and `--model`, honoring a `"<provider>/<model>"` prefix on
/// `--model` if present. A prefix naming a *different* provider than an
/// explicit `--provider` is a conflicting-input usage error -- named
/// clearly so the user can fix whichever they meant, never silently
/// resolved one way over the other.
fn resolve_provider_and_model(
    explicit_provider: Option<frontend::Provider>,
    model: Option<String>,
) -> Result<(Option<frontend::Provider>, Option<String>), String> {
    let Some(model) = model else {
        return Ok((explicit_provider, None));
    };
    let Some((prefixed_provider, bare_model)) = split_provider_prefixed_model(&model) else {
        return Ok((explicit_provider, Some(model)));
    };
    if let Some(explicit) = explicit_provider
        && explicit != prefixed_provider
    {
        return Err(format!(
            "`--provider={}` conflicts with the provider prefix in `--model={model}` (implies `{}`)",
            explicit.as_str(),
            prefixed_provider.as_str()
        ));
    }
    Ok((Some(prefixed_provider), Some(bare_model.to_string())))
}

fn is_hir_json(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()) == Some("nir")
}

/// Already-lowered LLVM IR text (SPEC.md "Native Primitives, Part 5") --
/// read straight through to `link.rs`, skipping the `Frontend` and
/// `lower::lower_module` entirely for this input.
fn is_llvm_ir(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()) == Some("ll")
}

/// Whether `path` needs a live LLM `Frontend` call at all -- false for
/// `.nir` (parsed directly) and `.ll` (already lowered, never parsed as
/// HIR in the first place).
fn needs_live_frontend(path: &Path) -> bool {
    !is_hir_json(path) && !is_llvm_ir(path)
}

/// Resolves each of `args.inputs` against `args.include_dirs` before
/// reading: a filename that doesn't exist as given (relative to cwd or
/// absolute) is tried under each `-I` directory in order, first match
/// wins -- same semantics as a C compiler's header search path (generic
/// path search, not a naturalc-specific pairing/discovery convention;
/// SPEC.md "Native Primitives, Part 5"). A filename resolved by neither
/// is passed through unchanged so the eventual read error names the
/// original path the user gave.
fn resolve_inputs(args: &Args) -> Vec<PathBuf> {
    args.inputs
        .iter()
        .map(|input| resolve_input(input, &args.include_dirs))
        .collect()
}

/// Parses every `.nir` file among `args.inputs` (resolved the same way
/// `run_backend` will resolve them) for `frontend::build_system_prompt` --
/// a library is source code like any other compile input, not a separate
/// "included" concept (SPEC.md "Native Primitives, Part 1"/Part 5's `-I`),
/// so the model only learns a library function's real name/signature/doc
/// when that library is actually part of this compile. A `.nir` file that
/// fails to parse is silently skipped here rather than erroring -- the
/// authoritative parse (and error message) happens later in `run_backend`
/// via `classify_inputs`; this pass only ever improves prompt quality, it
/// never gates compilation.
fn lib_modules_for_prompt(args: &Args) -> Vec<hir::Module> {
    let mut modules: Vec<hir::Module> = resolve_inputs(args)
        .into_iter()
        .filter(|p| is_hir_json(p))
        .filter_map(|p| std::fs::read_to_string(&p).ok())
        .filter_map(|json| hir::parse_module(&json).ok())
        .collect();
    // The built-in libraries are always callable, so the model hears about
    // each one the inputs don't already provide.
    let taken: Vec<String> = modules.iter().flat_map(|m| m.exports.clone()).collect();
    let taken: Vec<&str> = taken.iter().map(String::as_str).collect();
    modules.extend(
        stdlib::modules()
            .iter()
            .filter_map(|(_, builtin)| stdlib::without(builtin, &taken)),
    );
    // Sorted by module name, so the order of `-I`/command-line inputs can't
    // change the system prompt, and with it the cache key.
    modules.sort_by(|a, b| a.name.cmp(&b.name));
    modules
}

fn resolve_input(input: &Path, include_dirs: &[PathBuf]) -> PathBuf {
    if input.exists() {
        return input.to_path_buf();
    }
    for dir in include_dirs {
        let candidate = dir.join(input);
        if candidate.exists() {
            return candidate;
        }
    }
    input.to_path_buf()
}

/// Every resolved input, sorted into what the rest of the pipeline needs:
/// `sources` (files that go through `Frontend` -- natural language, or a
/// `.nir` that parses as a full [`hir::Module`]), `extra_skeletons` (a
/// `.nir` that parses only as a [`ModuleSkeleton`] -- the explicitly
/// co-passed pairing for a `.ll` input, SPEC.md "Native Primitives, Part
/// 5"; no naming/pairing convention, both are just ordinary compile
/// inputs), and `raw_ir` (`.ll` files, already-lowered IR text ready to
/// hand straight to `link.rs`).
struct ClassifiedInputs {
    sources: Vec<(String, String)>,
    extra_skeletons: Vec<hir::ModuleSkeleton>,
    raw_ir: Vec<(String, String)>,
}

fn classify_inputs(inputs: &[PathBuf]) -> ClassifiedInputs {
    let mut sources = Vec::new();
    let mut extra_skeletons = Vec::new();
    let mut raw_ir = Vec::new();

    for input in inputs {
        let text = match std::fs::read_to_string(input) {
            Ok(text) => text,
            Err(e) => {
                eprintln!("naturalc: failed to read `{}`: {e}", input.display());
                std::process::exit(1);
            }
        };
        let file = input.display().to_string();

        if is_llvm_ir(input) {
            raw_ir.push((file, text));
        } else if is_hir_json(input) {
            // A `.nir` file is either a full module (existing behavior) or
            // -- new in Part 5 -- skeleton-only (no function bodies at
            // all). `deny_unknown_fields` on both `Function` (requires
            // `body`) and `FunctionSignature` (rejects `body`) makes the
            // two shapes mutually exclusive, so trying `Module` first and
            // falling back to `ModuleSkeleton` never misclassifies either.
            match hir::parse_module(&text) {
                Ok(_) => sources.push((file, text)),
                Err(module_err) => match serde_json::from_str::<hir::ModuleSkeleton>(&text) {
                    Ok(skeleton) => extra_skeletons.push(skeleton),
                    Err(_) => {
                        eprintln!("naturalc: {file}: error: {module_err}");
                        std::process::exit(1);
                    }
                },
            }
        } else {
            sources.push((file, text));
        }
    }

    if !raw_ir.is_empty() && extra_skeletons.is_empty() {
        eprintln!(
            "naturalc: `{}`: a raw LLVM IR (`.ll`) input requires an explicitly paired \
             ModuleSkeleton `.nir` input listed among the compile's inputs -- naturalc infers \
             no naming/pairing convention between them, pass both files yourself",
            raw_ir[0].0
        );
        std::process::exit(2);
    }

    ClassifiedInputs {
        sources,
        extra_skeletons,
        raw_ir,
    }
}

/// Dev-only frontend that treats the input file as literal HIR JSON,
/// bypassing the LLM entirely. Lets the deterministic pipeline (retry
/// policy, diagnostics, cross-module linkage, lowering, linking) be
/// exercised end to end without a live provider API key.
struct HirJsonFrontend;

impl Frontend for HirJsonFrontend {
    /// Never calls an LLM, so there's nothing to actually generate in two
    /// passes -- derives the skeleton directly from the already-parsed
    /// `Module` via [`hir::Module::to_skeleton`].
    fn compile_to_skeleton(
        &self,
        source: &str,
        file: &str,
        _other_skeletons: &[ModuleSkeleton],
    ) -> Result<SkeletonOutput, FrontendError> {
        hir::parse_module(source)
            .map(|hir| SkeletonOutput {
                skeleton: hir.to_skeleton(),
                diagnostics: Vec::new(),
                usage: None,
            })
            .map_err(|e| FrontendError::Failed(format!("{file}: error: {e}")))
    }

    fn compile_to_hir(
        &self,
        source: &str,
        file: &str,
        _other_skeletons: &[ModuleSkeleton],
    ) -> Result<FrontendOutput, FrontendError> {
        hir::parse_module(source)
            .map(|hir| FrontendOutput {
                hir,
                diagnostics: Vec::new(),
                usage: None,
            })
            .map_err(|e| FrontendError::Failed(format!("{file}: error: {e}")))
    }

    /// Never reached in practice: this frontend never calls an LLM, so its
    /// own failures are never `FrontendError::InvalidHir` and the pipeline
    /// never enters a repair loop for it. Delegates straight to the
    /// non-repair method for a well-defined result anyway (ignoring
    /// `prior_reply`/`diagnostics`), rather than panicking.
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
        source: &str,
        file: &str,
        other_skeletons: &[ModuleSkeleton],
        _prior_reply: &str,
        _diagnostics: &[String],
    ) -> Result<FrontendOutput, FrontendError> {
        self.compile_to_hir(source, file, other_skeletons)
    }
}

/// Output path for one module's `-c` (`.o`) or `--emit=llvm` (`.ll`) file.
/// A single input honours an explicit `-o` (checked in `check_output_args`
/// to be the only input); otherwise the input's stem in the current
/// directory, e.g. `app.txt` -> `app.o`.
fn per_module_output_path(args: &Args, input: &str, extension: &str) -> PathBuf {
    // `-o` names the user's one input; a built-in library's output goes
    // beside it.
    let builtin = stdlib::is_builtin(input);
    if let Some(output) = &args.output
        && !builtin
    {
        return output.clone();
    }
    let stem = Path::new(input)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("out");
    let name = format!("{stem}.{extension}");
    match args.output.as_deref().and_then(Path::parent) {
        Some(directory) if builtin => directory.join(name),
        _ => PathBuf::from(name),
    }
}

/// Fails when two of `files` would write the same stem-named output, which
/// would silently overwrite one with the other.
fn check_distinct_stems(files: &[&str]) -> Result<(), String> {
    let mut seen: Vec<(String, &str)> = Vec::new();
    for file in files {
        let stem = Path::new(file)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("out")
            .to_string();
        // Ignoring case, as macOS does by default.
        if let Some((_, other)) = seen.iter().find(|(s, _)| s.eq_ignore_ascii_case(&stem)) {
            return Err(format!(
                "`{other}` and `{file}` would both write `{stem}.*`; rename one input, or \
                 compile them separately"
            ));
        }
        seen.push((stem, file));
    }
    Ok(())
}

fn report_token_usage(usage: pipeline::UsageTotals) {
    match usage.initial {
        Some(u) => eprintln!("naturalc: token usage (initial): {u}"),
        None => eprintln!("naturalc: token usage (initial): n/a (no live LLM call)"),
    }
    // Only printed when at least one semantic-repair call actually
    // happened -- silent otherwise, same "unless it's in play" convention
    // as `report_cache_outcomes`.
    if let Some(u) = usage.repair {
        eprintln!("naturalc: token usage (repair): {u}");
    }
}

/// Prints `cache hit (<file>)` / `cache miss (<file>)` for each input, per
/// `frontend.cache_outcome`. Frontends with no caching concept (the JSON
/// dev-path, or any live frontend run with `--no-cache`) return `None` for
/// every file, so nothing is printed -- this is silent unless caching is
/// actually in play.
fn report_cache_outcomes(frontend: &dyn Frontend, sources: &[(String, String)]) {
    for (file, _) in sources {
        if let Some(outcome) = frontend.cache_outcome(file) {
            let label = match outcome {
                CacheOutcome::Hit => "cache hit",
                CacheOutcome::Miss => "cache miss",
            };
            eprintln!("naturalc: {label} ({file})");
        }
    }
}

/// Compile one module per input file (each file is its own module, per
/// SPEC), resolving cross-module imports/exports, then either dump
/// intermediates (`--emit=hir`, `--emit=llvm`), emit object files (`-c`),
/// or link them all into one executable at `-o`. `frontend` is either the
/// CLI's JSON dev-path ([`HirJsonFrontend`]) or a real LLM-backed
/// [`Frontend`] -- everything past reading the input files is identical.
fn run_backend(args: &Args, frontend: &dyn Frontend) {
    let resolved_inputs = resolve_inputs(args);
    let classified = classify_inputs(&resolved_inputs);

    if args.emit == Some(EmitKind::Hir) {
        run_emit_hir(
            args,
            frontend,
            &classified.sources,
            &classified.extra_skeletons,
        );
        return;
    }

    if (args.compile_only || args.emit == Some(EmitKind::Llvm)) && args.output.is_none() {
        let files: Vec<&str> = classified
            .sources
            .iter()
            .map(|(file, _)| file.as_str())
            .chain(classified.raw_ir.iter().map(|(file, _)| file.as_str()))
            .collect();
        if let Err(message) = check_distinct_stems(&files) {
            eprintln!("naturalc: {message}");
            std::process::exit(2);
        }
    }

    let frontend_start = Instant::now();
    let (mut irs, diagnostics, usage) =
        exit_on_error(pipeline::compile_modules_to_ir_with_extra_skeletons(
            frontend,
            &classified.sources,
            &classified.extra_skeletons,
        ));
    irs.extend(classified.raw_ir);

    for diagnostic in &diagnostics {
        eprintln!("{diagnostic}");
    }

    if args.verbose {
        eprintln!(
            "naturalc: frontend + lowering: {:?}",
            frontend_start.elapsed()
        );
        report_cache_outcomes(frontend, &classified.sources);
        report_token_usage(usage);
    }

    if args.emit == Some(EmitKind::Llvm) {
        for (file, ir) in &irs {
            let path = per_module_output_path(args, file, "ll");
            if let Err(e) = std::fs::write(&path, ir) {
                eprintln!("naturalc: failed to write `{}`: {e}", path.display());
                std::process::exit(1);
            }
            if args.verbose {
                eprintln!("naturalc: wrote {}", path.display());
            }
        }
        // Written out, so the reply is worth keeping; see `commit` below.
        for (file, _) in &irs {
            frontend.commit(file);
        }
        return;
    }

    if args.compile_only {
        for (file, ir) in &irs {
            let path = per_module_output_path(args, file, "o");
            exit_on_error(link::compile_object(ir, &path, args.opt_level));
            // Only now -- clang actually assembled this file's IR without
            // error -- is its frontend response worth caching; see
            // `Frontend::commit`'s doc comment. A no-op for a `.ll` file's
            // own name -- `frontend` never had a cache entry for it.
            frontend.commit(file);
            if args.verbose {
                eprintln!("naturalc: wrote {}", path.display());
            }
        }
        return;
    }

    let link_start = Instant::now();
    let ir_refs: Vec<&str> = irs.iter().map(|(_file, ir)| ir.as_str()).collect();
    let output = args.output.as_deref().unwrap_or(Path::new("a.out"));
    let linked = link::link_modules_with_opt(
        &ir_refs,
        output,
        args.opt_level,
        &args.link_libs,
        &args.link_search_dirs,
    );
    // Clang accepted the IR, so these replies are worth caching even when
    // the link itself failed (a missing symbol or `-l` library is the
    // program's problem, not the model's); see `Frontend::commit`'s doc
    // comment. IR clang rejects is never committed.
    if commit_after_link(&linked) {
        for (file, _) in &irs {
            frontend.commit(file);
        }
    }
    exit_on_error(linked);
    if args.verbose {
        eprintln!("naturalc: linking: {:?}", link_start.elapsed());
    }
}

/// Whether a link result proves the IR was accepted by clang: success, or a
/// link failure that isn't [`link::LinkError::InvalidIr`]. A rejected IR
/// means the reply that produced it must not be cached.
fn commit_after_link(result: &Result<(), link::LinkError>) -> bool {
    matches!(result, Ok(()) | Err(link::LinkError::ClangFailed(_)))
}

/// `--emit=hir`: run the frontend and cross-module linkage checks (same
/// gating as a normal compile) but stop before lowering, and print the
/// validated HIR as pretty-printed JSON to stdout -- one module object for
/// a single input, a JSON array of modules for several.
fn run_emit_hir(
    args: &Args,
    frontend: &dyn Frontend,
    sources: &[(String, String)],
    extra_skeletons: &[hir::ModuleSkeleton],
) {
    let frontend_start = Instant::now();
    let (modules, _skeletons, diagnostics, usage) = exit_on_error(
        pipeline::compile_modules_to_hir_with_extra_skeletons(frontend, sources, extra_skeletons),
    );

    for diagnostic in &diagnostics {
        eprintln!("{diagnostic}");
    }

    if args.verbose {
        eprintln!("naturalc: frontend: {:?}", frontend_start.elapsed());
        report_cache_outcomes(frontend, sources);
        report_token_usage(usage);
    }

    // One input prints its module object as before; several print a single
    // JSON array, so stdout is one valid document either way.
    let json = if let [(_, module)] = modules.as_slice() {
        serde_json::to_string_pretty(module)
    } else {
        let all: Vec<&hir::Module> = modules.iter().map(|(_, module)| module).collect();
        serde_json::to_string_pretty(&all)
    }
    .expect("HIR always serializes to JSON");
    match &args.output {
        None => println!("{json}"),
        Some(path) => {
            if let Err(e) = std::fs::write(path, format!("{json}\n")) {
                eprintln!("naturalc: failed to write `{}`: {e}", path.display());
                std::process::exit(1);
            }
        }
    }
    // Parsed and checked, and printed: the replies are good (see `commit`).
    for (file, _) in sources {
        frontend.commit(file);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_provider_prefixed_model_resolves_both_the_provider_and_bare_model() {
        let (provider, model) =
            resolve_provider_and_model(None, Some("gemini/gemini-3-flash-preview".to_string()))
                .expect("should resolve");
        assert_eq!(provider, Some(frontend::Provider::Gemini));
        assert_eq!(model, Some("gemini-3-flash-preview".to_string()));
    }

    #[test]
    fn provider_prefix_accepts_industry_standard_alternate_names() {
        let (provider, model) =
            resolve_provider_and_model(None, Some("anthropic/claude-opus-4-8".to_string()))
                .expect("should resolve");
        assert_eq!(provider, Some(frontend::Provider::Claude));
        assert_eq!(model, Some("claude-opus-4-8".to_string()));

        let (provider, _) =
            resolve_provider_and_model(None, Some("google/gemini-2.5-pro".to_string()))
                .expect("should resolve");
        assert_eq!(provider, Some(frontend::Provider::Gemini));

        let (provider, _) = resolve_provider_and_model(None, Some("grok/grok-4".to_string()))
            .expect("should resolve");
        assert_eq!(provider, Some(frontend::Provider::XAI));
    }

    #[test]
    fn xai_and_mistral_provider_prefixes_resolve_correctly() {
        let (provider, model) = resolve_provider_and_model(None, Some("xai/grok-4".to_string()))
            .expect("should resolve");
        assert_eq!(provider, Some(frontend::Provider::XAI));
        assert_eq!(model, Some("grok-4".to_string()));

        let (provider, model) =
            resolve_provider_and_model(None, Some("mistral/mistral-large-latest".to_string()))
                .expect("should resolve");
        assert_eq!(provider, Some(frontend::Provider::Mistral));
        assert_eq!(model, Some("mistral-large-latest".to_string()));
    }

    #[test]
    fn a_bare_model_with_no_recognized_prefix_passes_through_unchanged() {
        let (provider, model) =
            resolve_provider_and_model(None, Some("gpt-4.1".to_string())).expect("should resolve");
        assert_eq!(provider, None);
        assert_eq!(model, Some("gpt-4.1".to_string()));
    }

    #[test]
    fn a_model_with_a_slash_but_no_recognized_provider_prefix_passes_through_unchanged() {
        // A locally-hosted or namespaced model id that happens to contain a
        // slash but doesn't name one of the three known providers -- not
        // every "/" is a provider prefix.
        let (provider, model) =
            resolve_provider_and_model(None, Some("org/custom-model".to_string()))
                .expect("should resolve");
        assert_eq!(provider, None);
        assert_eq!(model, Some("org/custom-model".to_string()));
    }

    #[test]
    fn a_matching_explicit_provider_and_model_prefix_is_fine() {
        let (provider, model) = resolve_provider_and_model(
            Some(frontend::Provider::Gemini),
            Some("gemini/gemini-3-flash-preview".to_string()),
        )
        .expect("should resolve");
        assert_eq!(provider, Some(frontend::Provider::Gemini));
        assert_eq!(model, Some("gemini-3-flash-preview".to_string()));
    }

    #[test]
    fn a_conflicting_explicit_provider_and_model_prefix_is_a_clear_usage_error() {
        let err = resolve_provider_and_model(
            Some(frontend::Provider::Claude),
            Some("gemini/gemini-3-flash-preview".to_string()),
        )
        .expect_err("conflicting provider/prefix should be rejected");
        assert!(err.contains("--provider=claude"));
        assert!(err.contains("--model=gemini/gemini-3-flash-preview"));
    }

    #[test]
    fn no_model_at_all_passes_the_explicit_provider_through_unchanged() {
        let (provider, model) = resolve_provider_and_model(Some(frontend::Provider::OpenAI), None)
            .expect("should resolve");
        assert_eq!(provider, Some(frontend::Provider::OpenAI));
        assert_eq!(model, None);
    }

    fn args_with_no_cache(no_cache: bool) -> Args {
        Args {
            inputs: vec![PathBuf::from("main.txt")],
            output: None,
            compile_only: false,
            emit: None,
            opt_level: 0,
            provider: None,
            api_key: None,
            model: None,
            list_models: false,
            effort: None,
            no_cache,
            verbose: false,
            link_libs: vec![],
            link_search_dirs: vec![],
            include_dirs: vec![],
        }
    }

    #[test]
    fn lib_modules_for_prompt_only_parses_nir_inputs_and_skips_the_rest() {
        let mut args = args_with_no_cache(false);
        args.inputs = vec![PathBuf::from("lib/std/io.nir"), PathBuf::from("main.txt")];

        let modules = lib_modules_for_prompt(&args);
        // The `.nir` given, plus the three built-ins it doesn't replace.
        let names: Vec<&str> = modules.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["io", "math", "process", "string"]);
        assert!(modules[0].exports.contains(&"read_key".to_string()));

        let prompt = frontend::build_system_prompt(&modules);
        assert!(prompt.contains("\"read_key\""));
        assert!(prompt.contains("Non-blocking"));
    }

    /// Only a shared export hides a built-in's function, not a shared module
    /// name.
    #[test]
    fn a_user_module_named_like_a_built_in_does_not_hide_it_from_the_prompt() {
        let path = std::env::temp_dir().join(format!("naturalc-own-io-{}.nir", std::process::id()));
        std::fs::write(
            &path,
            r#"{ "name": "io", "exports": ["helper"], "functions": [ { "name": "helper", "ret_ty": "unit", "body": [ { "kind": "return" } ] } ] }"#,
        )
        .unwrap();
        let mut args = args_with_no_cache(false);
        args.inputs = vec![path.clone()];

        let prompt = frontend::build_system_prompt(&lib_modules_for_prompt(&args));

        assert!(prompt.contains("\"read_key\""));
        assert!(prompt.contains("\"helper\""));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn output_naming_an_input_is_a_usage_error_in_either_spelling() {
        let dir = std::env::temp_dir().join(format!("naturalc-o-input-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let input = dir.join("src.nir");
        std::fs::write(&input, "{}").unwrap();

        let mut args = args_with_no_cache(false);
        args.inputs = vec![input.clone()];
        args.output = Some(input.clone());
        assert!(check_output_args(&args).is_err());

        // Same file via a different spelling (`./` segment).
        args.output = Some(dir.join(".").join("src.nir"));
        assert!(check_output_args(&args).is_err());

        args.output = Some(dir.join("other.out"));
        assert!(check_output_args(&args).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn should_use_cache_is_true_by_default() {
        assert!(should_use_cache(&args_with_no_cache(false)));
    }

    #[test]
    fn should_use_cache_is_false_when_no_cache_is_set() {
        assert!(!should_use_cache(&args_with_no_cache(true)));
    }

    fn mock_hir_module() -> hir::Module {
        hir::parse_module(
            r#"{
                "name": "from_mock",
                "functions": [
                    { "name": "main", "params": [], "ret_ty": "i64",
                      "body": [{ "kind": "return", "value": { "kind": "int_lit", "value": 0, "ty": "i64" } }] }
                ]
            }"#,
        )
        .expect("mock module should parse")
    }

    /// A `.nir`-named file routes to [`HirJsonFrontend`]'s real parse-the-
    /// source-directly behavior -- proven by giving it a *different* module
    /// (name `"from_json"`) than the wrapped mock's `"from_mock"`, and
    /// checking the result is the JSON one, not the mock's.
    #[test]
    fn mixed_frontend_routes_a_nir_named_file_to_hir_json_frontend() {
        let mock = naturalc::frontend::MockFrontend::succeeding(mock_hir_module());
        let mixed = MixedFrontend { live: &mock };

        let json_source = r#"{
            "name": "from_json",
            "functions": [
                { "name": "helper", "params": [], "ret_ty": "i64",
                  "body": [{ "kind": "return", "value": { "kind": "int_lit", "value": 1, "ty": "i64" } }] }
            ]
        }"#;
        let output = mixed
            .compile_to_hir(json_source, "lib/std/math.nir", &[])
            .expect("a well-formed .nir source should parse directly");

        assert_eq!(output.hir.name, "from_json");
    }

    /// A non-`.nir`-named file routes to the wrapped live frontend --
    /// proven by giving it deliberately un-parseable "source" text (real
    /// natural-language input never looks like valid HIR JSON) and
    /// confirming the mock's canned response comes back regardless.
    #[test]
    fn mixed_frontend_routes_a_non_nir_named_file_to_the_live_frontend() {
        let mock = naturalc::frontend::MockFrontend::succeeding(mock_hir_module());
        let mixed = MixedFrontend { live: &mock };

        let output = mixed
            .compile_to_hir("this is plain English, not JSON", "main.md", &[])
            .expect("a non-.nir file should route to the live (mock) frontend");

        assert_eq!(output.hir.name, "from_mock");
    }

    /// The `.nir` extension rename must be exclusive, not additive -- a
    /// bare `.json` file (the format's old extension) no longer routes to
    /// [`HirJsonFrontend`]; it's an ordinary non-JSON-input file now.
    #[test]
    fn mixed_frontend_no_longer_routes_a_bare_json_named_file_to_hir_json_frontend() {
        let mock = naturalc::frontend::MockFrontend::succeeding(mock_hir_module());
        let mixed = MixedFrontend { live: &mock };

        let json_source = r#"{"name": "from_json", "functions": []}"#;
        let output = mixed
            .compile_to_hir(json_source, "lib/std/math.json", &[])
            .expect("routes to the live frontend regardless of source content");

        assert_eq!(
            output.hir.name, "from_mock",
            "a bare .json file should no longer be treated as HIR JSON"
        );
    }

    #[test]
    fn mixed_frontend_forwards_commit_and_cache_outcome_to_the_live_frontend() {
        let cached = CachingFrontend::new(
            naturalc::frontend::MockFrontend::succeeding(mock_hir_module()),
            std::env::temp_dir().join(format!(
                "naturalc-mixed-frontend-test-{}",
                std::process::id()
            )),
            false,
            frontend::build_system_prompt(&[]),
        );
        let mixed = MixedFrontend { live: &cached };

        mixed
            .compile_to_hir("plain English", "main.md", &[])
            .expect("should compile via the live (cached) frontend");
        assert_eq!(mixed.cache_outcome("main.md"), Some(CacheOutcome::Miss));

        mixed.commit("main.md");
        assert_eq!(cached.outcome_for("main.md"), Some(CacheOutcome::Miss));
    }

    #[test]
    fn only_rejected_ir_blocks_the_cache_commit_after_linking() {
        assert!(commit_after_link(&Ok(())));
        assert!(commit_after_link(&Err(link::LinkError::ClangFailed(
            "undefined symbol".into()
        ))));
        assert!(!commit_after_link(&Err(link::LinkError::InvalidIr(
            "broken module".into()
        ))));
        assert!(!commit_after_link(&Err(link::LinkError::ClangNotFound)));
    }

    #[test]
    fn emit_hir_commits_the_reply_so_the_next_run_is_a_cache_hit() {
        let dir = std::env::temp_dir().join(format!("naturalc-emit-commit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let prompt = frontend::build_system_prompt(&[]);
        let cached = CachingFrontend::new(
            naturalc::frontend::MockFrontend::succeeding(mock_hir_module()),
            &dir,
            false,
            prompt.clone(),
        );
        let args = args_with_no_cache(false);
        let sources = vec![("main.md".to_string(), "plain English".to_string())];

        run_emit_hir(&args, &cached, &sources, &[]);

        let replay = CachingFrontend::new(
            naturalc::frontend::MockFrontend::always_failing(),
            &dir,
            false,
            prompt,
        );
        let output = replay
            .compile_to_hir("plain English", "main.md", &[])
            .expect("the committed reply should be served from the cache");
        assert_eq!(output.hir.name, "from_mock");
        assert_eq!(replay.outcome_for("main.md"), Some(CacheOutcome::Hit));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn library_order_on_the_command_line_does_not_change_the_prompt() {
        let mut forward = args_with_no_cache(false);
        forward.inputs = vec![
            PathBuf::from("lib/std/io.nir"),
            PathBuf::from("lib/std/math.nir"),
        ];
        let mut reverse = args_with_no_cache(false);
        reverse.inputs = vec![
            PathBuf::from("lib/std/math.nir"),
            PathBuf::from("lib/std/io.nir"),
        ];

        let names: Vec<String> = lib_modules_for_prompt(&forward)
            .into_iter()
            .map(|m| m.name)
            .collect();
        assert_eq!(names, ["io", "math", "process", "string"]);
        assert_eq!(
            frontend::build_system_prompt(&lib_modules_for_prompt(&forward)),
            frontend::build_system_prompt(&lib_modules_for_prompt(&reverse)),
        );
    }
}
