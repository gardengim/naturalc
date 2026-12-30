//! Orchestrates one or more input files through the full compilation
//! pipeline: frontend (with bounded retry, per file) -> diagnostic gating
//! -> cross-module linkage checks -> lowering -> linking.
//!
//! This is the one piece of the compiler that's identical whether the
//! frontend is a [`crate::frontend::MockFrontend`] (tests) or a live LLM --
//! everything here is generic over [`Frontend`].
//!
//! Two independent retry mechanisms are layered here, deliberately kept
//! distinct:
//!   - **Transport retries** ([`retry_frontend_call`], bounded by
//!     [`MAX_FRONTEND_RETRIES`]) -- a blind resend of the identical
//!     request, for a failure that has nothing to do with what the model
//!     produced (a dropped connection, a 5xx, a rate limit).
//!   - **Semantic repair** ([`compile_skeleton_with_repair`],
//!     [`compile_hir_with_repair`], [`repair_linkage`], [`lower_with_repair`],
//!     bounded by [`MAX_SEMANTIC_REPAIR_ATTEMPTS`]) -- triggered by a
//!     *deterministic* compiler diagnosis of what the model produced (a
//!     schema violation, a `hir::validate` failure, a cross-module linkage
//!     mismatch, or a lowering failure on otherwise-valid HIR), feeding that
//!     diagnosis back so the model can fix its own output. Every individual repair attempt still goes through
//!     `retry_frontend_call` for transport retries -- the two budgets
//!     compose rather than substitute for each other.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use serde::Serialize;
use thiserror::Error;

use crate::diag::Diagnostic;
use crate::frontend::{Frontend, FrontendError, TokenUsage};
use crate::hir::{Module, ModuleSkeleton, Ty};
use crate::{hir, link, lower};

/// How many times to retry the frontend after it fails to produce any HIR
/// before giving up with a compile error. `2` means up to 3 total attempts.
pub const MAX_FRONTEND_RETRIES: usize = 2;

/// How many Pass 2 calls may be in flight at once: enough to overlap a
/// typical compile's files without tripping a provider's rate limit.
const MAX_PARALLEL_CALLS: usize = 4;

/// The longest a provider's `retry-after` is obeyed for.
const MAX_RETRY_AFTER: std::time::Duration = std::time::Duration::from_secs(60);

/// How many times a per-file semantic repair loop may re-prompt the model
/// after a deterministic failure (schema/type/ownership/control-flow, or a
/// lowering failure on otherwise-valid HIR) before giving up on that file.
/// Bounds token spend against a model that can't produce a valid reply --
/// deliberately separate from [`MAX_FRONTEND_RETRIES`], which only covers
/// transport failures and still applies *inside* every individual repair
/// attempt (see this module's doc comment).
pub const MAX_SEMANTIC_REPAIR_ATTEMPTS: usize = 2;

/// `(file stem, exports)` of every `lib/std/*.nir`, to name the missing
/// input when an import of one of these goes unresolved. A test keeps this
/// in step with the files.
const STDLIB_EXPORTS: &[(&str, &[&str])] = &[
    (
        "io",
        &[
            "print",
            "enable_raw_mode",
            "disable_raw_mode",
            "read_key",
            "sleep_ms",
        ],
    ),
    (
        "math",
        &[
            "sqrt_f64",
            "abs_f64",
            "abs_i64",
            "pow_f64",
            "fmin_f64",
            "min_i64",
            "fmax_f64",
            "max_i64",
            "floor_f64",
            "ceil_f64",
        ],
    ),
    ("process", &["exit"]),
    ("string", &["int_to_str", "float_to_str", "bool_to_str"]),
];

/// Backoff before the first retry (doubles, capped at 16s, on each
/// subsequent attempt). Near-zero under `cargo test` so retry tests don't
/// spend real wall-clock time sleeping.
#[cfg(not(test))]
const INITIAL_RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(1);
#[cfg(test)]
const INITIAL_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(1);

/// Errors that stop the pipeline before a binary is produced.
#[derive(Debug, Error)]
pub enum PipelineError {
    /// The frontend never produced HIR at all, even after retrying.
    #[error("{0}")]
    Frontend(String),
    /// At least one diagnostic (from a frontend, or from cross-module
    /// linkage checks) was an error -- e.g. incomprehensible input, a
    /// missing/duplicated `main`, or an unresolved/mismatched import.
    #[error("{0}")]
    Diagnostics(String),
    #[error(transparent)]
    Link(#[from] link::LinkError),
}

/// Compile `source` (attributed to `file` in diagnostics) through
/// `frontend` and link the result to a native executable at `output_path`,
/// at optimization level 0. A thin single-file wrapper over
/// [`compile_modules`].
pub fn compile<F: Frontend + ?Sized>(
    frontend: &F,
    source: &str,
    file: &str,
    output_path: &Path,
) -> Result<Vec<Diagnostic>, PipelineError> {
    compile_modules(
        frontend,
        &[(file.to_string(), source.to_string())],
        output_path,
        0,
    )
}

/// Compile every `(file, source)` pair through `frontend`, then lower and
/// link every module together into a native executable at `output_path`
/// with `-O<opt_level>`. See [`compile_modules_to_ir`] for the
/// frontend/diagnostic/linkage-checking phase this builds on.
pub fn compile_modules<F: Frontend + ?Sized>(
    frontend: &F,
    sources: &[(String, String)],
    output_path: &Path,
    opt_level: u8,
) -> Result<Vec<Diagnostic>, PipelineError> {
    let (irs, diagnostics, _usage) = compile_modules_to_ir(frontend, sources)?;
    let ir_refs: Vec<&str> = irs.iter().map(|(_file, ir)| ir.as_str()).collect();
    link::link_modules_with_opt(&ir_refs, output_path, opt_level, &[], &[])?;
    // Only now -- lowered *and* successfully linked by clang -- is each
    // file's frontend response worth persisting to a cache; see
    // `Frontend::commit`'s doc comment.
    for (file, _source) in sources {
        frontend.commit(file);
    }
    Ok(diagnostics)
}

/// `(file, module)` pairs in input order, every file's confirmed
/// [`ModuleSkeleton`] (also in input order -- needed by
/// [`compile_modules_to_ir`] to reconstruct each module's `other_skeletons`
/// for a post-lowering repair without re-running Pass 1), every diagnostic
/// produced, and the split token usage total -- see [`compile_modules_to_hir`].
type ModulesToHirResult = (
    Vec<(String, Module)>,
    Vec<ModuleSkeleton>,
    Vec<Diagnostic>,
    UsageTotals,
);

/// `(file, ir)` pairs in input order, every diagnostic produced, and the
/// split token usage total -- see [`compile_modules_to_ir`].
type ModulesToIrResult = (Vec<(String, String)>, Vec<Diagnostic>, UsageTotals);

/// Token usage split by call kind, accumulated across every file in a
/// compile. `initial` covers each file's first Pass 1/Pass 2 attempt;
/// `repair` covers every semantic-repair call (see
/// [`MAX_SEMANTIC_REPAIR_ATTEMPTS`]) -- kept separate rather than one
/// combined total so `-v` can show how much of the spend, if any, went to
/// recovering from a bad reply. `None` in either field means no call of
/// that kind reported usage (e.g. the CLI's JSON dev-path frontend, which
/// never calls an LLM at all).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UsageTotals {
    pub initial: Option<TokenUsage>,
    pub repair: Option<TokenUsage>,
}

/// The outcome of exhausting [`retry_frontend_call`]'s transport-retry
/// budget for one call: either every attempt failed for reasons unrelated
/// to what the model produced (`Frontend`, not repairable), or the model's
/// own reply was the problem (`InvalidHir`, carrying enough to build a
/// repair request from). Never used for a successful call, so it doesn't
/// need its own success variant -- callers get `Ok(T)` from
/// `retry_frontend_call` directly.
enum TerminalFailure {
    Frontend(String),
    InvalidHir { message: String, raw_reply: String },
}

/// The pause before a transport retry: what the provider `asked` for (up to
/// [`MAX_RETRY_AFTER`]), and never less than the `backoff`.
fn retry_wait(
    backoff: std::time::Duration,
    asked: Option<std::time::Duration>,
) -> std::time::Duration {
    asked.map_or(backoff, |wait| wait.min(MAX_RETRY_AFTER).max(backoff))
}

/// Retries `call` up to [`MAX_FRONTEND_RETRIES`] times with exponential
/// backoff on a transport failure -- shared by every call site that needs
/// it (an initial Pass 1/Pass 2 call, or any individual semantic-repair
/// call) so the retry/backoff logic exists in exactly one place. A reply
/// the model produced that the compiler itself rejects
/// (`FrontendError::InvalidHir`) is never retried here -- it's returned
/// immediately as `TerminalFailure::InvalidHir` so the caller can decide
/// whether to enter a semantic repair loop instead. What a rejected reply
/// cost is added to `usage` here, since no output will carry it back.
fn retry_frontend_call<T>(
    file: &str,
    usage: &mut Option<TokenUsage>,
    mut call: impl FnMut() -> Result<T, FrontendError>,
) -> Result<T, TerminalFailure> {
    let mut last_failure = String::new();
    let mut retry_delay = INITIAL_RETRY_DELAY;
    for attempt in 0..=MAX_FRONTEND_RETRIES {
        let (message, asked) = match call() {
            Ok(out) => return Ok(out),
            Err(FrontendError::Retryable(message)) => (message, None),
            Err(FrontendError::RetryAfter(message, wait)) => (message, Some(wait)),
            // Not worth retrying, so there are no attempts to report.
            Err(FrontendError::Failed(message)) => {
                return Err(TerminalFailure::Frontend(message));
            }
            Err(FrontendError::InvalidHir {
                message,
                raw_reply,
                usage: spent,
            }) => {
                accumulate_usage(usage, spent);
                return Err(TerminalFailure::InvalidHir { message, raw_reply });
            }
        };
        last_failure = message;
        if attempt < MAX_FRONTEND_RETRIES {
            std::thread::sleep(retry_wait(retry_delay, asked));
            retry_delay = std::cmp::min(retry_delay * 2, std::time::Duration::from_secs(16));
        }
    }
    Err(TerminalFailure::Frontend(format!(
        "{file}: error: frontend failed after {} attempt(s): {last_failure}",
        MAX_FRONTEND_RETRIES + 1
    )))
}

/// Adds `usage` (if any) into the running `total`, initializing it on the
/// first report -- shared by every call site that accumulates into a
/// [`UsageTotals`] field.
fn accumulate_usage(total: &mut Option<TokenUsage>, usage: Option<TokenUsage>) {
    if let Some(usage) = usage {
        let running = total.unwrap_or_default();
        *total = Some(TokenUsage {
            input_tokens: running.input_tokens + usage.input_tokens,
            output_tokens: running.output_tokens + usage.output_tokens,
            cached_input_tokens: running.cached_input_tokens + usage.cached_input_tokens,
        });
    }
}

/// Diagnostic messages fed into the next semantic-repair request, sorted
/// and deduplicated -- a lowering failure that repeats across attempts (or
/// a model that echoes the same complaint back) shouldn't grow the repair
/// prompt on every retry.
fn dedupe_diagnostics(mut diagnostics: Vec<String>) -> Vec<String> {
    diagnostics.sort();
    diagnostics.dedup();
    diagnostics
}

/// Fails with every error-severity diagnostic, one per line, if there is
/// one -- warnings never abort.
fn check_errors<'a>(
    diagnostics: impl IntoIterator<Item = &'a Diagnostic>,
) -> Result<(), PipelineError> {
    let errors: Vec<String> = diagnostics
        .into_iter()
        .filter(|d| d.is_error())
        .map(ToString::to_string)
        .collect();
    if errors.is_empty() {
        Ok(())
    } else {
        Err(PipelineError::Diagnostics(errors.join("\n")))
    }
}

/// An export keeps its bare name in the linked binary, so one spelled like a
/// native function some module calls would silently take over those calls.
/// `lower_module` only sees its own module; this looks across all of them.
fn check_native_clashes(
    irs: &[(String, String)],
    modules: &[ModuleSkeleton],
) -> Result<(), PipelineError> {
    for ((file, ir), caller) in irs.iter().zip(modules) {
        let natives = ir
            .lines()
            .filter_map(|line| line.strip_prefix("declare ")?.split_once('@'))
            .filter_map(|(_, rest)| Some(rest.split_once('(')?.0))
            .filter(|name| !caller.imports.iter().any(|i| i.name == *name));
        for name in natives {
            if let Some(exporter) = modules.iter().find(|m| m.exports.iter().any(|e| e == name)) {
                return Err(PipelineError::Diagnostics(
                    Diagnostic::error(
                        "link",
                        format!(
                            "module `{}` exports `{name}`, which would take over the native \
                             `{name}` that {file} calls -- rename the exported function",
                            exporter.name
                        ),
                    )
                    .to_string(),
                ));
            }
        }
    }
    Ok(())
}

/// One hint per imported standard-library function that nothing exports --
/// a missing compile input, which no amount of repair can supply.
fn stdlib_hints(skeletons: &[ModuleSkeleton]) -> BTreeSet<String> {
    skeletons
        .iter()
        .flat_map(|s| &s.imports)
        .map(|import| &import.name)
        .filter(|name| !skeletons.iter().any(|s| s.exports.contains(name)))
        .filter_map(|name| {
            let (file, _) = STDLIB_EXPORTS
                .iter()
                .find(|(_, exports)| exports.contains(&name.as_str()))?;
            Some(format!(
                "`{name}` is in the standard library: add lib/std/{file}.nir to the compile's inputs"
            ))
        })
        .collect()
}

/// The `link` error for `skeletons`, if they don't link.
fn linkage_error(skeletons: &[ModuleSkeleton]) -> Option<Diagnostic> {
    let error = hir::validate_skeleton_linkage(skeletons).err()?;
    let mut message = error.to_string();
    for hint in stdlib_hints(skeletons) {
        message.push('\n');
        message.push_str(&hint);
    }
    Some(Diagnostic::error("link", message))
}

/// Every skeleton except `skeletons[skip]`, then `extra_skeletons` -- the
/// cross-module context for one file's Pass 2 or repair call.
fn other_skeletons_of(
    skeletons: &[ModuleSkeleton],
    skip: usize,
    extra_skeletons: &[ModuleSkeleton],
) -> Vec<ModuleSkeleton> {
    skeletons
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != skip)
        .map(|(_, s)| s)
        .chain(extra_skeletons)
        .cloned()
        .collect()
}

/// Sends cross-module linkage issues back to the file at fault (see
/// [`hir::LinkageIssue::modules`]) for up to [`MAX_SEMANTIC_REPAIR_ATTEMPTS`]
/// rounds, replacing `items` (one per source file) and their `diagnostics`
/// with the repaired replies. A file that answers with what it already had
/// can't or won't change -- a hand-written `.nir` always does -- so the next
/// candidate gets the issue instead, and that doesn't count as a round.
/// Gives up silently: the caller re-checks linkage and reports what's left.
fn repair_linkage<T: PartialEq + Serialize>(
    items: &mut [T],
    diagnostics: &mut [Vec<Diagnostic>],
    extra_skeletons: &[ModuleSkeleton],
    to_skeleton: impl Fn(&T) -> ModuleSkeleton,
    mut repair: impl FnMut(
        usize,
        &[T],
        &str,
        &[String],
    ) -> Result<(T, Vec<Diagnostic>), TerminalFailure>,
) -> Result<(), PipelineError> {
    let mut stuck = vec![false; items.len()];
    // A file's last rejected reply and why, to feed back next round.
    let mut rejected: Vec<Option<(String, String)>> = vec![None; items.len()];
    let mut rounds = 0;
    while rounds < MAX_SEMANTIC_REPAIR_ATTEMPTS {
        let skeletons: Vec<ModuleSkeleton> = items
            .iter()
            .map(&to_skeleton)
            .chain(extra_skeletons.iter().cloned())
            .collect();
        if !stdlib_hints(&skeletons).is_empty() {
            break;
        }
        let mut blamed: BTreeMap<usize, Vec<String>> = BTreeMap::new();
        for issue in hir::linkage_issues(&skeletons) {
            let target = issue
                .modules
                .iter()
                .find(|&&i| i < items.len() && !stuck[i]);
            if let Some(&i) = target {
                blamed.entry(i).or_default().push(issue.message);
            }
        }
        if blamed.is_empty() {
            break;
        }

        let mut progressed = false;
        for (i, mut messages) in blamed {
            let prior = match rejected[i].take() {
                Some((raw_reply, message)) => {
                    messages.push(message);
                    raw_reply
                }
                None => serde_json::to_string(&items[i]).unwrap_or_default(),
            };
            match repair(i, items, &prior, &messages) {
                // An unchanged item's diagnostics still count: they may
                // be an error saying why it won't change.
                Ok((item, new_diagnostics)) => {
                    stuck[i] = item == items[i];
                    progressed |= !stuck[i];
                    items[i] = item;
                    diagnostics[i] = new_diagnostics;
                }
                Err(TerminalFailure::InvalidHir { message, raw_reply }) => {
                    rejected[i] = Some((raw_reply, message));
                    progressed = true;
                }
                Err(TerminalFailure::Frontend(message)) => {
                    return Err(PipelineError::Frontend(message));
                }
            }
        }
        rounds += usize::from(progressed);
    }
    Ok(())
}

/// Runs Pass 1 for one file, transparently repairing a deterministic
/// failure (a reply that doesn't deserialize into a [`ModuleSkeleton`]) up
/// to [`MAX_SEMANTIC_REPAIR_ATTEMPTS`] times before giving up -- see this
/// module's doc comment for how this composes with transport retries.
fn compile_skeleton_with_repair<F: Frontend + ?Sized>(
    frontend: &F,
    file: &str,
    source: &str,
    other_skeletons: &[ModuleSkeleton],
    usage: &mut UsageTotals,
) -> Result<(ModuleSkeleton, Vec<Diagnostic>), PipelineError> {
    let (mut raw_reply, mut diagnostics) =
        match retry_frontend_call(file, &mut usage.initial, || {
            frontend.compile_to_skeleton(source, file, other_skeletons)
        }) {
            Ok(output) => {
                accumulate_usage(&mut usage.initial, output.usage);
                return Ok((output.skeleton, output.diagnostics));
            }
            Err(TerminalFailure::Frontend(message)) => {
                return Err(PipelineError::Frontend(message));
            }
            Err(TerminalFailure::InvalidHir { message, raw_reply }) => (raw_reply, vec![message]),
        };

    let mut attempts = 0;
    while attempts < MAX_SEMANTIC_REPAIR_ATTEMPTS {
        attempts += 1;
        let deduped = dedupe_diagnostics(diagnostics.clone());
        match retry_frontend_call(file, &mut usage.repair, || {
            frontend.repair_skeleton(source, file, &raw_reply, &deduped, other_skeletons)
        }) {
            Ok(output) => {
                accumulate_usage(&mut usage.repair, output.usage);
                return Ok((output.skeleton, output.diagnostics));
            }
            Err(TerminalFailure::Frontend(message)) => {
                return Err(PipelineError::Frontend(message));
            }
            Err(TerminalFailure::InvalidHir {
                message,
                raw_reply: next_raw,
            }) => {
                let repeated = next_raw == raw_reply;
                raw_reply = next_raw;
                diagnostics = vec![message];
                // Asking again would only buy the same reply.
                if repeated {
                    break;
                }
            }
        }
    }

    Err(PipelineError::Frontend(format!(
        "{file}: error: semantic repair failed after {attempts} attempt(s): {}",
        diagnostics.join("; ")
    )))
}

/// Checks `module` (Pass 2's actual output for a file) still honors every
/// export `confirmed` (that same file's own Pass 1 skeleton) promised --
/// name, params, and `ret_ty` must match exactly. Only `confirmed.exports`
/// are checked (Pass 2 is free to add functions/imports Pass 1 didn't
/// mention; only *dropping or changing* an already-promised export is a
/// problem, since sibling files' Pass 2 calls already committed to calling
/// it exactly as promised -- see the "get_symbol" bug this guards against:
/// a file's own Pass 2 silently renamed/dropped a function its Pass 1
/// skeleton had exported, and nothing caught it until the final link.
/// Returns `Some(message)` for the first broken promise found, `None` if
/// `module` honors all of them.
fn own_skeleton_mismatch(confirmed: &ModuleSkeleton, module: &Module) -> Option<String> {
    for sig in &confirmed.functions {
        if !confirmed.exports.contains(&sig.name) {
            continue;
        }
        let Some(actual) = module.functions.iter().find(|f| f.name == sig.name) else {
            return Some(format!(
                "your own Pass 1 skeleton exported `{}` but the generated body has no function with that name -- \
                 keep every skeleton-exported function, its signature must not change",
                sig.name
            ));
        };
        if !module.exports.contains(&sig.name) {
            return Some(format!(
                "your own Pass 1 skeleton exported `{}` but this module's `exports` no longer lists it",
                sig.name
            ));
        }
        let actual_params: Vec<&Ty> = actual.params.iter().map(|p| &p.ty).collect();
        let sig_params: Vec<&Ty> = sig.params.iter().map(|p| &p.ty).collect();
        if actual_params != sig_params || actual.ret_ty != sig.ret_ty {
            return Some(format!(
                "your own Pass 1 skeleton exported `{}` with a different signature than the generated body -- \
                 an already-confirmed skeleton's signature cannot change in Pass 2",
                sig.name
            ));
        }
    }
    None
}

/// Runs Pass 2 for one file, transparently repairing a deterministic
/// failure (a reply that doesn't deserialize into a [`Module`], fails
/// [`hir::validate`]'s type/ownership/control-flow/identifier checks, or
/// breaks a promise this same file's own Pass 1 skeleton already made --
/// see [`own_skeleton_mismatch`]) up to [`MAX_SEMANTIC_REPAIR_ATTEMPTS`]
/// times before giving up. Mirrors [`compile_skeleton_with_repair`]
/// exactly, one pass later.
fn compile_hir_with_repair<F: Frontend + ?Sized>(
    frontend: &F,
    file: &str,
    source: &str,
    other_skeletons: &[ModuleSkeleton],
    confirmed_skeleton: &ModuleSkeleton,
    usage: &mut UsageTotals,
) -> Result<(Module, Vec<Diagnostic>), PipelineError> {
    let (mut raw_reply, mut diagnostics) =
        match retry_frontend_call(file, &mut usage.initial, || {
            frontend.compile_to_hir(source, file, other_skeletons)
        }) {
            Ok(output) => {
                accumulate_usage(&mut usage.initial, output.usage);
                match own_skeleton_mismatch(confirmed_skeleton, &output.hir) {
                    None => return Ok((output.hir, output.diagnostics)),
                    Some(message) => (
                        serde_json::to_string(&output.hir).unwrap_or_default(),
                        vec![message],
                    ),
                }
            }
            Err(TerminalFailure::Frontend(message)) => {
                return Err(PipelineError::Frontend(message));
            }
            Err(TerminalFailure::InvalidHir { message, raw_reply }) => (raw_reply, vec![message]),
        };

    let mut attempts = 0;
    while attempts < MAX_SEMANTIC_REPAIR_ATTEMPTS {
        attempts += 1;
        let deduped = dedupe_diagnostics(diagnostics.clone());
        let (next_raw, message) = match retry_frontend_call(file, &mut usage.repair, || {
            frontend.repair_hir(source, file, other_skeletons, &raw_reply, &deduped)
        }) {
            Ok(output) => {
                accumulate_usage(&mut usage.repair, output.usage);
                match own_skeleton_mismatch(confirmed_skeleton, &output.hir) {
                    None => return Ok((output.hir, output.diagnostics)),
                    Some(message) => (
                        serde_json::to_string(&output.hir).unwrap_or_default(),
                        message,
                    ),
                }
            }
            Err(TerminalFailure::Frontend(message)) => {
                return Err(PipelineError::Frontend(message));
            }
            Err(TerminalFailure::InvalidHir { message, raw_reply }) => (raw_reply, message),
        };
        let repeated = next_raw == raw_reply;
        raw_reply = next_raw;
        diagnostics = vec![message];
        if repeated {
            break;
        }
    }

    Err(PipelineError::Frontend(format!(
        "{file}: error: semantic repair failed after {attempts} attempt(s): {}",
        diagnostics.join("; ")
    )))
}

/// `call(0..count)`, up to [`MAX_PARALLEL_CALLS`] at a time, with results
/// in index order. Indexes are claimed in order and every claimed one runs,
/// so although none is claimed after a failure (why pay for it?), the first
/// error in index order is the same on every run.
fn try_map_parallel<T: Send>(
    count: usize,
    call: impl Fn(usize) -> Result<T, PipelineError> + Sync,
) -> Result<Vec<T>, PipelineError> {
    let next = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    let worker = || {
        let mut done = Vec::new();
        while !failed.load(Ordering::SeqCst) {
            let i = next.fetch_add(1, Ordering::SeqCst);
            if i >= count {
                break;
            }
            let result = call(i);
            failed.fetch_or(result.is_err(), Ordering::SeqCst);
            done.push((i, result));
        }
        done
    };
    let mut results: Vec<_> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..count.min(MAX_PARALLEL_CALLS))
            .map(|_| {
                // The main thread's usual stack, not a spawned thread's
                // smaller one: parsing and checking HIR recurse.
                std::thread::Builder::new()
                    .stack_size(8 << 20)
                    .spawn_scoped(scope, worker)
                    .expect("failed to spawn a thread")
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|w| {
                w.join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            })
            .collect()
    });
    results.sort_by_key(|(i, _)| *i);
    results.into_iter().map(|(_, result)| result).collect()
}

fn has_main(module: &Module) -> bool {
    module.functions.iter().any(|f| f.name == "main")
}

/// Why a lowering repair's reply can't replace module `i`, one reason per
/// line: it must still keep its own Pass 1 promises, link against the other
/// modules (`linked`), and leave the program's one `main` where it was.
fn repaired_module_problems(
    module: &Module,
    had_main: bool,
    confirmed_skeleton: &ModuleSkeleton,
    linked: &[ModuleSkeleton],
    i: usize,
) -> Vec<String> {
    let mut candidate = linked.to_vec();
    candidate[i] = module.to_skeleton();
    let mut problems: Vec<String> = own_skeleton_mismatch(confirmed_skeleton, module)
        .into_iter()
        .chain(
            hir::linkage_issues(&candidate)
                .into_iter()
                .map(|i| i.message),
        )
        .collect();
    match (had_main, has_main(module)) {
        (true, false) => problems.push("this module must still define `main`".to_string()),
        (false, true) => problems.push("this module must not define `main`".to_string()),
        _ => {}
    }
    problems
}

/// Lowers `module` to LLVM IR text, repairing a lowering failure (valid
/// HIR the backend can't yet lower -- an unsupported construct, or a
/// layout overflow) up to [`MAX_SEMANTIC_REPAIR_ATTEMPTS`] times by
/// feeding the deterministic `LowerError` back to the model as
/// `repair_hir`'s `prior_reply` (the module's own JSON, since it's
/// already valid HIR, not an invalid reply) and `diagnostics`. A reply that
/// is invalid, or fails [`repaired_module_problems`], uses up an attempt and
/// is fed back the same way. `linked[i]` is updated to the accepted module.
#[allow(clippy::too_many_arguments)]
fn lower_with_repair<F: Frontend + ?Sized>(
    frontend: &F,
    file: &str,
    source: &str,
    other_skeletons: &[ModuleSkeleton],
    module: Module,
    confirmed_skeleton: &ModuleSkeleton,
    linked: &mut [ModuleSkeleton],
    i: usize,
    usage: &mut UsageTotals,
) -> Result<String, PipelineError> {
    let mut diagnostic = match lower::lower_module(&module) {
        Ok(ir) => return Ok(ir),
        Err(e) => e.to_string(),
    };
    let had_main = has_main(&module);
    let mut prior_reply = serde_json::to_string(&module).unwrap_or_default();

    let mut attempts = 0;
    while attempts < MAX_SEMANTIC_REPAIR_ATTEMPTS {
        attempts += 1;
        let diagnostics = [diagnostic.clone()];
        let (reply, next_diagnostic) = match retry_frontend_call(file, &mut usage.repair, || {
            frontend.repair_hir(source, file, other_skeletons, &prior_reply, &diagnostics)
        }) {
            Ok(output) => {
                accumulate_usage(&mut usage.repair, output.usage);
                check_errors(&output.diagnostics)?;
                let problems =
                    repaired_module_problems(&output.hir, had_main, confirmed_skeleton, linked, i);
                let next_diagnostic = if problems.is_empty() {
                    match lower::lower_module(&output.hir) {
                        Ok(ir) => {
                            linked[i] = output.hir.to_skeleton();
                            return Ok(ir);
                        }
                        Err(e) => e.to_string(),
                    }
                } else {
                    problems.join("\n")
                };
                let reply = serde_json::to_string(&output.hir).unwrap_or_default();
                (reply, next_diagnostic)
            }
            Err(TerminalFailure::Frontend(message)) => {
                return Err(PipelineError::Frontend(message));
            }
            Err(TerminalFailure::InvalidHir { message, raw_reply }) => (raw_reply, message),
        };
        if reply == prior_reply {
            // Unchanged from the very start -- a hand-written `.nir` always
            // is -- so there was never a repair to report.
            if attempts == 1 {
                return Err(PipelineError::Frontend(format!(
                    "{file}: error: {diagnostic}"
                )));
            }
            break;
        }
        prior_reply = reply;
        diagnostic = next_diagnostic;
    }

    Err(PipelineError::Frontend(format!(
        "{file}: error: lowering repair failed after {attempts} attempt(s): {diagnostic}"
    )))
}

/// Compile every `(file, source)` pair through `frontend` -- each
/// independently retried and, on a deterministic failure, repaired (see
/// this module's doc comment) -- then check cross-module linkage (exactly
/// one `main` across all modules; every import resolves to exactly one
/// matching export; see [`hir::validate_linkage`]). Does *not* lower or
/// link -- backs both [`compile_modules_to_ir`] (which lowers) and the
/// CLI's `--emit=hir` path (which just wants validated HIR). Returns
/// `(file, module)` pairs in input order, every file's confirmed skeleton
/// in the same order, every diagnostic produced (including warnings on an
/// otherwise-successful compile), and the split token usage total (for
/// `-v`).
pub fn compile_modules_to_hir<F: Frontend + ?Sized>(
    frontend: &F,
    sources: &[(String, String)],
) -> Result<ModulesToHirResult, PipelineError> {
    compile_modules_to_hir_with_extra_skeletons(frontend, sources, &[])
}

/// [`compile_modules_to_hir`], plus `extra_skeletons` -- [`ModuleSkeleton`]s
/// declared outside the frontend entirely (SPEC.md "Native Primitives,
/// Part 5": the paired skeleton for a precompiled `.ll` input, which never
/// goes through a `Frontend` and so has no full [`Module`] of its own).
/// Folded into both [`hir::validate_skeleton_linkage`] checks (after Pass 1
/// and after Pass 2) exactly like any frontend-produced module's skeleton, so a real module's `imports` of a `.ll`-declared export
/// resolves. Never appears in the returned `modules`/`skeletons` -- those
/// stay frontend-produced only, matching every other caller's expectations.
pub fn compile_modules_to_hir_with_extra_skeletons<F: Frontend + ?Sized>(
    frontend: &F,
    sources: &[(String, String)],
    extra_skeletons: &[ModuleSkeleton],
) -> Result<ModulesToHirResult, PipelineError> {
    let mut diagnostics = Vec::new();
    let mut usage = UsageTotals::default();

    // Pass 1: every file's skeleton (signatures only, no bodies), one at a
    // time, each given every earlier file's already-confirmed skeleton
    // (plus `extra_skeletons`, known upfront) as context -- so a later
    // file can avoid choosing an export name that collides with one
    // already taken, not just discover the collision as a hard error once
    // every skeleton is in (below). See SPEC.md's "Agentic Frontend"
    // section -- this lets cross-module import/export mismatches be caught
    // (below) before any body-generation call is ever made.
    //
    // When only one file needs a model, its Pass 1 would feed nothing: its
    // own Pass 2 never sees it, and the other files are read for free. It
    // is skipped, and until Pass 2 is done that file's slot holds an empty
    // skeleton, which promises nothing.
    let mut live = (0..sources.len()).filter(|&i| frontend.needs_llm(&sources[i].0));
    let lone = live.next().filter(|_| live.next().is_none());
    let mut skeletons: Vec<ModuleSkeleton> = Vec::with_capacity(sources.len());
    let mut skeleton_diagnostics = Vec::with_capacity(sources.len());
    for (i, (file, source)) in sources.iter().enumerate() {
        if lone == Some(i) {
            skeletons.push(ModuleSkeleton {
                name: String::new(),
                exports: Vec::new(),
                imports: Vec::new(),
                adts: Vec::new(),
                functions: Vec::new(),
                doc: String::new(),
            });
            skeleton_diagnostics.push(Vec::new());
            continue;
        }
        let other_skeletons: Vec<ModuleSkeleton> = skeletons
            .iter()
            .cloned()
            .chain(extra_skeletons.iter().cloned())
            .collect();
        let (skeleton, file_diagnostics) =
            compile_skeleton_with_repair(frontend, file, source, &other_skeletons, &mut usage)?;
        skeleton_diagnostics.push(file_diagnostics);
        skeletons.push(skeleton);
    }
    // An error here already fails the compile: spend nothing more on it.
    check_errors(skeleton_diagnostics.iter().flatten())?;

    // With a skeleton still to come, linkage is only checked after Pass 2.
    if lone.is_none() {
        repair_linkage(
            &mut skeletons,
            &mut skeleton_diagnostics,
            extra_skeletons,
            ModuleSkeleton::clone,
            |i, current, prior_reply, messages| {
                let (file, source) = &sources[i];
                let others = other_skeletons_of(current, i, extra_skeletons);
                let output = retry_frontend_call(file, &mut usage.repair, || {
                    frontend.repair_skeleton(source, file, prior_reply, messages, &others)
                })?;
                accumulate_usage(&mut usage.repair, output.usage);
                Ok((output.skeleton, output.diagnostics))
            },
        )?;
        check_errors(skeleton_diagnostics.iter().flatten())?;

        let all_skeletons: Vec<ModuleSkeleton> = skeletons
            .iter()
            .cloned()
            .chain(extra_skeletons.iter().cloned())
            .collect();
        if let Some(error) = linkage_error(&all_skeletons) {
            return Err(PipelineError::Diagnostics(error.to_string()));
        }
    }
    diagnostics.extend(skeleton_diagnostics.into_iter().flatten());

    // Pass 2: every file's full body, each independently retried/repaired,
    // given every *other* file's now-confirmed skeleton as context. No call
    // depends on another's reply, so they run concurrently.
    let replies = try_map_parallel(sources.len(), |i| {
        let (file, source) = &sources[i];
        let other_skeletons = other_skeletons_of(&skeletons, i, extra_skeletons);
        let mut spent = UsageTotals::default();
        let (module, file_diagnostics) = compile_hir_with_repair(
            frontend,
            file,
            source,
            &other_skeletons,
            &skeletons[i],
            &mut spent,
        )?;
        Ok((module, file_diagnostics, spent))
    })?;
    let mut modules: Vec<Module> = Vec::with_capacity(sources.len());
    let mut module_diagnostics = Vec::with_capacity(sources.len());
    for (module, file_diagnostics, spent) in replies {
        accumulate_usage(&mut usage.initial, spent.initial);
        accumulate_usage(&mut usage.repair, spent.repair);
        module_diagnostics.push(file_diagnostics);
        modules.push(module);
    }

    // No point paying for a repair if the compile is failing anyway.
    let has_errors = diagnostics
        .iter()
        .chain(module_diagnostics.iter().flatten())
        .any(Diagnostic::is_error);
    if !has_errors {
        repair_linkage(
            &mut modules,
            &mut module_diagnostics,
            extra_skeletons,
            Module::to_skeleton,
            |i, _current, prior_reply, messages| {
                let (file, source) = &sources[i];
                // The same context as the first Pass 2 call, so a repaired
                // body is cached where the next run will look for it.
                let others = other_skeletons_of(&skeletons, i, extra_skeletons);
                let output = retry_frontend_call(file, &mut usage.repair, || {
                    frontend.repair_hir(source, file, &others, prior_reply, messages)
                })?;
                accumulate_usage(&mut usage.repair, output.usage);
                match own_skeleton_mismatch(&skeletons[i], &output.hir) {
                    None => Ok((output.hir, output.diagnostics)),
                    Some(message) => {
                        // Another file's repair may still save the compile,
                        // and this reply must not be what gets cached.
                        frontend.discard_hir(file);
                        Err(TerminalFailure::InvalidHir {
                            message,
                            raw_reply: serde_json::to_string(&output.hir).unwrap_or_default(),
                        })
                    }
                }
            },
        )?;
    }
    diagnostics.extend(module_diagnostics.into_iter().flatten());
    if let Some(i) = lone {
        skeletons[i] = modules[i].to_skeleton();
    }

    // An executable needs exactly one entry point, wherever it lives among
    // the modules being linked together.
    let main_modules: Vec<&str> = modules
        .iter()
        .filter(|m| has_main(m))
        .map(|m| m.name.as_str())
        .collect();
    match main_modules.len() {
        1 => {}
        0 => diagnostics.push(Diagnostic::error(
            "link",
            "no `main` function found in any module; an executable needs a `main` entry point",
        )),
        _ => diagnostics.push(Diagnostic::error(
            "link",
            format!(
                "`main` is defined in more than one module ({}); an executable needs exactly one",
                main_modules.join(", ")
            ),
        )),
    }

    let final_skeletons: Vec<ModuleSkeleton> = modules
        .iter()
        .map(Module::to_skeleton)
        .chain(extra_skeletons.iter().cloned())
        .collect();
    diagnostics.extend(linkage_error(&final_skeletons));

    check_errors(&diagnostics)?;

    let modules: Vec<(String, Module)> = sources
        .iter()
        .zip(modules)
        .map(|((file, _), module)| (file.clone(), module))
        .collect();

    Ok((modules, skeletons, diagnostics, usage))
}

/// [`compile_modules_to_hir`] plus lowering every module to LLVM IR text,
/// transparently repairing a lowering failure per module (see
/// [`lower_with_repair`]). Used both by [`compile_modules`] (which links,
/// too) and by the CLI's `-c`/`--emit=llvm` paths (which don't link).
pub fn compile_modules_to_ir<F: Frontend + ?Sized>(
    frontend: &F,
    sources: &[(String, String)],
) -> Result<ModulesToIrResult, PipelineError> {
    compile_modules_to_ir_with_extra_skeletons(frontend, sources, &[])
}

/// [`compile_modules_to_ir`] plus `extra_skeletons` -- see
/// [`compile_modules_to_hir_with_extra_skeletons`].
pub fn compile_modules_to_ir_with_extra_skeletons<F: Frontend + ?Sized>(
    frontend: &F,
    sources: &[(String, String)],
    extra_skeletons: &[ModuleSkeleton],
) -> Result<ModulesToIrResult, PipelineError> {
    let (modules, skeletons, diagnostics, mut usage) =
        compile_modules_to_hir_with_extra_skeletons(frontend, sources, extra_skeletons)?;

    // What each module currently exports and imports, for re-checking a
    // lowering repair.
    let mut linked: Vec<ModuleSkeleton> = modules
        .iter()
        .map(|(_file, module)| module.to_skeleton())
        .chain(extra_skeletons.iter().cloned())
        .collect();

    let mut irs: Vec<(String, String)> = Vec::with_capacity(modules.len());
    for (i, (file, module)) in modules.into_iter().enumerate() {
        let other_skeletons = other_skeletons_of(&skeletons, i, extra_skeletons);
        let source = &sources[i].1;
        let ir = lower_with_repair(
            frontend,
            &file,
            source,
            &other_skeletons,
            module,
            &skeletons[i],
            &mut linked,
            i,
            &mut usage,
        )?;
        irs.push((file, ir));
    }
    check_native_clashes(&irs, &linked[..irs.len()])?;

    Ok((irs, diagnostics, usage))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frontend::MockFrontend;
    use crate::hir;

    /// A trivially valid, self-contained module -- no `imports`, so it
    /// compiles and links standalone -- used throughout this file's tests
    /// as generic "some successful HIR" filler wherever the *content*
    /// doesn't matter, only that it validates/lowers/links successfully.
    /// Deliberately not `hello_world.nir` itself: that fixture now
    /// `imports` `print` from `lib/std/io.nir` (SPEC.md "Native
    /// Primitives, Part 4a"), which a single-file compile in these tests
    /// can never resolve (nothing else exports it) -- unrelated to what
    /// any of these tests are actually checking (retry policy, caching,
    /// diagnostic gating), so it isn't worth dragging a second module into
    /// every one of them just to satisfy linkage.
    fn hello_world_module() -> crate::hir::Module {
        use crate::hir::{Expr, Function, Module, Stmt, Ty};
        Module {
            doc: String::new(),
            name: "main".to_string(),
            exports: vec![],
            imports: vec![],
            adts: vec![],
            functions: vec![Function {
                doc: String::new(),
                name: "main".to_string(),
                params: vec![],
                ret_ty: Ty::I64,
                body: vec![Stmt::Return {
                    value: Some(Expr::IntLit {
                        value: 0,
                        ty: Ty::I64,
                    }),
                }],
            }],
        }
    }

    fn fixture_module(name: &str) -> crate::hir::Module {
        let json = std::fs::read_to_string(format!("tests/fixtures/{name}"))
            .expect("fixture should exist");
        hir::parse_module(&json).expect("fixture should validate")
    }

    /// A frontend that returns one of two canned modules depending on which
    /// file it's asked to compile -- lets a MockFrontend-style test drive
    /// `compile_modules` across more than one input.
    struct TwoModuleFrontend {
        app: crate::hir::Module,
        helper: crate::hir::Module,
    }

    impl Frontend for TwoModuleFrontend {
        fn compile_to_skeleton(
            &self,
            _source: &str,
            file: &str,
            _other_skeletons: &[crate::hir::ModuleSkeleton],
        ) -> Result<crate::frontend::SkeletonOutput, FrontendError> {
            let hir = if file.contains("helper") {
                self.helper.clone()
            } else {
                self.app.clone()
            };
            Ok(crate::frontend::SkeletonOutput {
                skeleton: hir.to_skeleton(),
                diagnostics: Vec::new(),
                usage: None,
            })
        }

        fn compile_to_hir(
            &self,
            _source: &str,
            file: &str,
            _other_skeletons: &[crate::hir::ModuleSkeleton],
        ) -> Result<crate::frontend::FrontendOutput, FrontendError> {
            let hir = if file.contains("helper") {
                self.helper.clone()
            } else {
                self.app.clone()
            };
            Ok(crate::frontend::FrontendOutput {
                hir,
                diagnostics: Vec::new(),
                usage: None,
            })
        }

        // No test using this double exercises repair -- delegate straight
        // to the non-repair method.
        fn repair_skeleton(
            &self,
            source: &str,
            file: &str,
            _prior_reply: &str,
            _diagnostics: &[String],
            other_skeletons: &[crate::hir::ModuleSkeleton],
        ) -> Result<crate::frontend::SkeletonOutput, FrontendError> {
            self.compile_to_skeleton(source, file, other_skeletons)
        }

        fn repair_hir(
            &self,
            source: &str,
            file: &str,
            other_skeletons: &[crate::hir::ModuleSkeleton],
            _prior_reply: &str,
            _diagnostics: &[String],
        ) -> Result<crate::frontend::FrontendOutput, FrontendError> {
            self.compile_to_hir(source, file, other_skeletons)
        }
    }

    /// A frontend that records the order of every `compile_to_skeleton`/
    /// `compile_to_hir` call it receives, and what `other_skeletons` each
    /// `compile_to_hir` call was actually given -- proves Pass 1 completes
    /// before Pass 2 starts, and that cross-module skeleton visibility
    /// actually works, without needing a live LLM.
    struct RecordingFrontend {
        modules: std::collections::HashMap<String, crate::hir::Module>,
        calls: std::sync::RwLock<Vec<String>>,
        other_skeletons_seen:
            std::sync::RwLock<std::collections::HashMap<String, Vec<crate::hir::ModuleSkeleton>>>,
    }

    impl RecordingFrontend {
        fn new(modules: Vec<(&str, crate::hir::Module)>) -> Self {
            Self {
                modules: modules
                    .into_iter()
                    .map(|(f, m)| (f.to_string(), m))
                    .collect(),
                calls: std::sync::RwLock::new(Vec::new()),
                other_skeletons_seen: std::sync::RwLock::new(std::collections::HashMap::new()),
            }
        }
    }

    impl Frontend for RecordingFrontend {
        fn compile_to_skeleton(
            &self,
            _source: &str,
            file: &str,
            other_skeletons: &[crate::hir::ModuleSkeleton],
        ) -> Result<crate::frontend::SkeletonOutput, FrontendError> {
            self.calls.write().unwrap().push(format!("skeleton:{file}"));
            self.other_skeletons_seen
                .write()
                .unwrap()
                .insert(format!("skeleton:{file}"), other_skeletons.to_vec());
            let module = self
                .modules
                .get(file)
                .expect("test should only ask for configured files");
            Ok(crate::frontend::SkeletonOutput {
                skeleton: module.to_skeleton(),
                diagnostics: Vec::new(),
                usage: None,
            })
        }

        fn compile_to_hir(
            &self,
            _source: &str,
            file: &str,
            other_skeletons: &[crate::hir::ModuleSkeleton],
        ) -> Result<crate::frontend::FrontendOutput, FrontendError> {
            self.calls.write().unwrap().push(format!("body:{file}"));
            self.other_skeletons_seen
                .write()
                .unwrap()
                .insert(file.to_string(), other_skeletons.to_vec());
            let module = self
                .modules
                .get(file)
                .expect("test should only ask for configured files");
            Ok(crate::frontend::FrontendOutput {
                hir: module.clone(),
                diagnostics: Vec::new(),
                usage: None,
            })
        }

        // No test using this double exercises repair -- delegate straight
        // to the non-repair method.
        fn repair_skeleton(
            &self,
            source: &str,
            file: &str,
            _prior_reply: &str,
            _diagnostics: &[String],
            other_skeletons: &[crate::hir::ModuleSkeleton],
        ) -> Result<crate::frontend::SkeletonOutput, FrontendError> {
            self.compile_to_skeleton(source, file, other_skeletons)
        }

        fn repair_hir(
            &self,
            source: &str,
            file: &str,
            other_skeletons: &[crate::hir::ModuleSkeleton],
            _prior_reply: &str,
            _diagnostics: &[String],
        ) -> Result<crate::frontend::FrontendOutput, FrontendError> {
            self.compile_to_hir(source, file, other_skeletons)
        }
    }

    #[test]
    fn pass_1_completes_for_every_file_before_pass_2_starts_for_any_file() {
        let frontend = RecordingFrontend::new(vec![
            ("app.json", fixture_module("multi_module_app.nir")),
            ("helper.json", fixture_module("multi_module_helper.nir")),
        ]);
        let sources = [
            ("app.json".to_string(), String::new()),
            ("helper.json".to_string(), String::new()),
        ];

        compile_modules_to_hir(&frontend, &sources)
            .expect("well-formed two-module compile should succeed");

        let calls = frontend.calls.read().unwrap();
        let last_skeleton_call = calls
            .iter()
            .rposition(|c| c.starts_with("skeleton:"))
            .unwrap();
        let first_body_call = calls.iter().position(|c| c.starts_with("body:")).unwrap();
        assert!(
            last_skeleton_call < first_body_call,
            "expected every skeleton call before any body call, got order: {calls:?}"
        );
    }

    #[test]
    fn pass_2_receives_the_other_files_confirmed_skeleton() {
        let helper_module = fixture_module("multi_module_helper.nir");
        let frontend = RecordingFrontend::new(vec![
            ("app.json", fixture_module("multi_module_app.nir")),
            ("helper.json", helper_module.clone()),
        ]);
        let sources = [
            ("app.json".to_string(), String::new()),
            ("helper.json".to_string(), String::new()),
        ];

        compile_modules_to_hir(&frontend, &sources)
            .expect("well-formed two-module compile should succeed");

        let seen = frontend.other_skeletons_seen.read().unwrap();
        let app_saw = seen
            .get("app.json")
            .expect("app.json's body call should have been recorded");
        assert_eq!(
            app_saw,
            &vec![helper_module.to_skeleton()],
            "app.json's body-generation call should have received helper's confirmed skeleton"
        );
    }

    #[test]
    fn pass_1_receives_every_earlier_files_already_confirmed_skeleton() {
        let app_module = fixture_module("multi_module_app.nir");
        let frontend = RecordingFrontend::new(vec![
            ("app.json", app_module.clone()),
            ("helper.json", fixture_module("multi_module_helper.nir")),
        ]);
        let sources = [
            ("app.json".to_string(), String::new()),
            ("helper.json".to_string(), String::new()),
        ];

        compile_modules_to_hir(&frontend, &sources)
            .expect("well-formed two-module compile should succeed");

        let seen = frontend.other_skeletons_seen.read().unwrap();
        assert_eq!(
            seen.get("skeleton:app.json"),
            Some(&vec![]),
            "the first file's Pass 1 call has no earlier-confirmed skeleton to see yet"
        );
        assert_eq!(
            seen.get("skeleton:helper.json"),
            Some(&vec![app_module.to_skeleton()]),
            "the second file's Pass 1 call should see the first file's already-confirmed skeleton, \
             so it can avoid re-using one of its export names"
        );
    }

    #[test]
    fn skeleton_linkage_failure_stops_before_any_pass_2_call() {
        let frontend = RecordingFrontend::new(vec![
            ("app.json", fixture_module("multi_module_app.nir")),
            // Deliberately no `add_one` anywhere -- app.json's skeleton
            // imports it, so skeleton linkage must fail before any body
            // call is ever made.
            ("other.json", module("other", &[], &[])),
        ]);
        let sources = [
            ("app.json".to_string(), String::new()),
            ("other.json".to_string(), String::new()),
        ];

        let err = compile_modules_to_hir(&frontend, &sources)
            .expect_err("an unresolved import at the skeleton stage should fail the compile");

        assert!(matches!(err, PipelineError::Diagnostics(_)));
        let body_calls = frontend
            .calls
            .read()
            .unwrap()
            .iter()
            .filter(|c| c.starts_with("body:"))
            .count();
        assert_eq!(
            body_calls, 0,
            "no body-generation call should ever be made after a skeleton-linkage failure"
        );
    }

    fn temp_output(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "naturalc-pipeline-test-{name}-{}",
            std::process::id()
        ))
    }

    /// Tests asserting a *successful* compile go all the way through
    /// `link::link_modules`, which shells out to clang. Skip gracefully if it
    /// isn't on PATH, matching `tests/e2e_backend.rs`'s convention; tests
    /// that only exercise error paths never reach clang and don't need
    /// this gate.
    fn clang_available() -> bool {
        std::process::Command::new("clang")
            .arg("--version")
            .output()
            .is_ok()
    }

    #[test]
    fn pipeline_runs_end_to_end_with_a_mock_frontend() {
        if !clang_available() {
            eprintln!("skipping: clang not found on PATH");
            return;
        }
        let frontend = MockFrontend::succeeding(hello_world_module());
        let output = temp_output("end-to-end");

        let result = compile(&frontend, "irrelevant source", "main.txt", &output);

        let cleanup = std::fs::remove_file(&output);
        match &result {
            Ok(_) => {}
            Err(e) => panic!("expected the pipeline to succeed, got: {e}"),
        }
        assert!(
            cleanup.is_ok(),
            "pipeline should have produced a binary at {output:?}"
        );
    }

    #[test]
    fn frontend_failing_twice_then_succeeding_still_compiles() {
        if !clang_available() {
            eprintln!("skipping: clang not found on PATH");
            return;
        }
        let frontend = MockFrontend::failing_then_succeeding(2, hello_world_module());
        let output = temp_output("retry-then-succeed");

        let result = compile(&frontend, "irrelevant source", "main.txt", &output);
        let _ = std::fs::remove_file(&output);

        assert!(
            result.is_ok(),
            "two failures then a success should still compile: {result:?}"
        );
    }

    #[test]
    fn frontend_failing_three_times_is_a_compile_error() {
        let frontend = MockFrontend::always_failing();
        let output = temp_output("always-failing");

        let result = compile(&frontend, "irrelevant source", "main.txt", &output);
        let _ = std::fs::remove_file(&output);

        match result {
            Err(PipelineError::Frontend(message)) => {
                assert!(message.contains("3 attempt"), "message: {message}");
            }
            other => panic!("expected a Frontend error after exhausting retries, got: {other:?}"),
        }
    }

    #[test]
    fn error_diagnostic_produces_no_binary_and_a_compile_error() {
        let frontend = MockFrontend::succeeding_with_diagnostics(
            hello_world_module(),
            vec![Diagnostic::error("main.txt", "incomprehensible input")],
        );
        let output = temp_output("error-diagnostic");

        let result = compile(&frontend, "irrelevant source", "main.txt", &output);

        assert!(matches!(result, Err(PipelineError::Diagnostics(_))));
        assert!(
            !output.exists(),
            "no binary should be produced when there's an error diagnostic"
        );
    }

    #[test]
    fn warning_diagnostic_still_produces_a_binary() {
        if !clang_available() {
            eprintln!("skipping: clang not found on PATH");
            return;
        }
        let frontend = MockFrontend::succeeding_with_diagnostics(
            hello_world_module(),
            vec![Diagnostic::warning(
                "main.txt",
                "slightly ambiguous phrasing",
            )],
        );
        let output = temp_output("warning-diagnostic");

        let result = compile(&frontend, "irrelevant source", "main.txt", &output);
        let cleanup = std::fs::remove_file(&output);

        let diagnostics = result.expect("a warning should not block compilation");
        assert_eq!(diagnostics.len(), 1);
        assert!(!diagnostics[0].is_error());
        assert!(
            cleanup.is_ok(),
            "binary should have been produced despite the warning"
        );
    }

    #[test]
    fn missing_main_is_an_error_diagnostic_not_a_frontend_failure() {
        let module_without_main = {
            let json = std::fs::read_to_string("tests/fixtures/malformed_missing_main.nir")
                .expect("fixture should exist");
            hir::parse_module(&json).expect("fixture should validate")
        };
        let frontend = MockFrontend::succeeding(module_without_main);
        let output = temp_output("missing-main");

        let result = compile(&frontend, "irrelevant source", "helper_only.txt", &output);

        match result {
            Err(PipelineError::Diagnostics(message)) => {
                assert!(message.contains("main"), "message: {message}");
            }
            other => panic!("expected a Diagnostics error for missing main, got: {other:?}"),
        }
        assert!(!output.exists());
    }

    #[test]
    fn compile_modules_to_hir_returns_validated_modules_without_lowering() {
        let frontend = MockFrontend::succeeding(hello_world_module());

        let (modules, _skeletons, diagnostics, usage) = compile_modules_to_hir(
            &frontend,
            &[("main.txt".to_string(), "irrelevant".to_string())],
        )
        .expect("a single well-formed module should validate");

        assert_eq!(modules.len(), 1);
        assert_eq!(modules[0].0, "main.txt");
        assert_eq!(modules[0].1.name, "main");
        assert!(diagnostics.is_empty());
        assert_eq!(usage, UsageTotals::default());
    }

    #[test]
    fn compile_modules_links_two_files_via_import_export() {
        if !clang_available() {
            eprintln!("skipping: clang not found on PATH");
            return;
        }
        let frontend = TwoModuleFrontend {
            app: fixture_module("multi_module_app.nir"),
            helper: fixture_module("multi_module_helper.nir"),
        };
        let output = temp_output("two-module-link");

        let result = compile_modules(
            &frontend,
            &[
                ("app.txt".to_string(), "irrelevant".to_string()),
                ("helper.txt".to_string(), "irrelevant".to_string()),
            ],
            &output,
            0,
        );
        let cleanup = std::fs::remove_file(&output);

        assert!(
            result.is_ok(),
            "two matching modules should link: {result:?}"
        );
        assert!(
            cleanup.is_ok(),
            "a binary should have been produced at {output:?}"
        );
    }

    #[test]
    fn compile_modules_reports_unresolved_cross_module_import() {
        // Only app.txt this time -- nothing exports `add_one`.
        let frontend = TwoModuleFrontend {
            app: fixture_module("multi_module_app.nir"),
            helper: fixture_module("multi_module_app.nir"), // unused; file won't match "helper"
        };
        let output = temp_output("unresolved-import");

        let result = compile_modules(
            &frontend,
            &[("app.txt".to_string(), "irrelevant".to_string())],
            &output,
            0,
        );

        match result {
            Err(PipelineError::Diagnostics(message)) => {
                assert!(message.contains("add_one"), "message: {message}");
            }
            other => {
                panic!("expected a Diagnostics error for the unresolved import, got: {other:?}")
            }
        }
        assert!(!output.exists());
    }

    // -- Semantic repair loop --

    /// A module that's valid per `hir::validate` (a `Let`/`Let`/`Return`
    /// with consistent types throughout) but that `lower::lower_module`
    /// rejects: two `Expr::Extern` nodes name the same native `symbol` with
    /// conflicting signatures, a lowering-stage-only conflict `hir::validate`
    /// doesn't check. Mirrors
    /// `lower::tests::calling_the_same_extern_symbol_with_two_different_signatures_is_a_lower_error`.
    fn unlowerable_extern_conflict_module() -> Module {
        use crate::hir::{Expr, Function, Stmt, Ty};
        Module {
            doc: String::new(),
            name: "m".to_string(),
            exports: vec![],
            imports: vec![],
            adts: vec![],
            functions: vec![Function {
                doc: String::new(),
                name: "main".to_string(),
                params: vec![],
                ret_ty: Ty::I64,
                body: vec![
                    Stmt::Let {
                        name: "a".to_string(),
                        ty: Ty::I64,
                        value: Expr::Extern {
                            symbol: "same_name".to_string(),
                            args: vec![Expr::IntLit {
                                value: 1,
                                ty: Ty::I64,
                            }],
                            param_tys: vec![Ty::I64],
                            variadic_args: vec![],
                            ty: Ty::I64,
                        },
                    },
                    Stmt::Let {
                        name: "b".to_string(),
                        ty: Ty::F64,
                        value: Expr::Extern {
                            symbol: "same_name".to_string(),
                            args: vec![Expr::FloatLit {
                                value: 1.0,
                                ty: Ty::F64,
                            }],
                            param_tys: vec![Ty::F64],
                            variadic_args: vec![],
                            ty: Ty::F64,
                        },
                    },
                    Stmt::Return {
                        value: Some(Expr::Var {
                            name: "a".to_string(),
                            ty: Ty::I64,
                        }),
                    },
                ],
            }],
        }
    }

    #[test]
    fn a_pass_2_schema_failure_is_repaired_and_the_compile_succeeds() {
        let frontend = crate::frontend::MockFrontend::invalid_then_repaired(
            "not valid json",
            hello_world_module(),
        );

        let (modules, _skeletons, diagnostics, usage) = compile_modules_to_hir(
            &frontend,
            &[("main.txt".to_string(), "irrelevant".to_string())],
        )
        .expect("an invalid first reply should be repaired, not fail the compile");

        assert_eq!(modules.len(), 1);
        assert_eq!(modules[0].1.name, "main");
        assert!(diagnostics.is_empty());
        assert_eq!(
            usage.initial, None,
            "MockFrontend reports no usage on its initial call"
        );
        assert_eq!(
            usage.repair, None,
            "MockFrontend reports no usage on its repair call either"
        );
    }

    #[test]
    fn pass_2_dropping_its_own_promised_export_is_repaired_not_silently_accepted() {
        // The "get_symbol" bug: nothing imports `helper`, so without the
        // own-skeleton check dropping it would compile cleanly.
        let promised = module("main", &["helper"], &[]);
        let mut frontend = Scripted::new(&[
            ("main.md", std::slice::from_ref(&promised)),
            ("other.md", &[module("other", &[], &[])]),
        ]);
        frontend.bodies = script(&[
            ("main.md", &[module("main", &[], &[]), promised.clone()]),
            ("other.md", &[module("other", &[], &[])]),
        ]);

        let (modules, ..) = compile_modules_to_hir(&frontend, &sources(&["main.md", "other.md"]))
            .expect("a broken own-skeleton promise should be repaired");

        assert_eq!(frontend.count("repair_hir"), 1);
        assert_eq!(modules[0].1, promised);
    }

    #[test]
    fn a_model_that_never_produces_valid_hir_exhausts_the_repair_budget_and_fails_cleanly() {
        let frontend = crate::frontend::MockFrontend::invalid_always(
            hello_world_module(),
            "still not valid json",
        );

        let err = compile_modules_to_hir(
            &frontend,
            &[("main.txt".to_string(), "irrelevant".to_string())],
        )
        .expect_err("a model that never repairs its output should fail, not loop forever");

        match err {
            PipelineError::Frontend(message) => {
                assert!(
                    message.contains(&format!("{MAX_SEMANTIC_REPAIR_ATTEMPTS} attempt")),
                    "message should name the exhausted repair budget: {message}"
                );
            }
            other => panic!("expected a Frontend error, got: {other:?}"),
        }
    }

    #[test]
    fn a_transport_failure_during_a_repair_call_is_still_retried() {
        // repair_hir fails once (transport-retryable) before succeeding --
        // proves MAX_FRONTEND_RETRIES still applies *inside* a semantic
        // repair attempt, distinct from MAX_SEMANTIC_REPAIR_ATTEMPTS itself.
        let frontend = crate::frontend::MockFrontend::invalid_then_repair_transport_retry(
            "not valid json",
            1,
            hello_world_module(),
        );

        let (modules, _skeletons, diagnostics, _usage) = compile_modules_to_hir(
            &frontend,
            &[("main.txt".to_string(), "irrelevant".to_string())],
        )
        .expect("a transport failure during repair should still be retried, not abandoned");

        assert_eq!(modules.len(), 1);
        assert!(diagnostics.is_empty());
    }

    #[test]
    fn a_lowering_failure_on_valid_hir_triggers_repair_and_relowering() {
        let frontend = crate::frontend::MockFrontend::lowering_fails_then_repaired(
            unlowerable_extern_conflict_module(),
            hello_world_module(),
        );

        let (irs, diagnostics, _usage) = compile_modules_to_ir(
            &frontend,
            &[("main.txt".to_string(), "irrelevant".to_string())],
        )
        .expect("a lowering failure on valid HIR should be repaired, not fail the compile");

        assert_eq!(irs.len(), 1);
        assert!(diagnostics.is_empty());
        // The repaired module (the trivial "return 0" module) lowered
        // successfully -- its IR contains no trace of the original
        // unlowerable module's conflicting extern symbol.
        assert!(!irs[0].1.contains("same_name"));
    }

    // -- Linkage repair --

    const ONE_TOKEN: TokenUsage = TokenUsage {
        input_tokens: 1,
        output_tokens: 1,
        cached_input_tokens: 0,
    };

    /// A scripted frontend: each file has a queue of replies per pass (the
    /// last one repeats), `Err` standing for a rejected (`InvalidHir`)
    /// reply. Records every call, so tests can see exactly what a repair
    /// request was built from.
    #[derive(Default)]
    struct Scripted {
        /// Returned with every Pass 1 reply.
        skeleton_diagnostics: Vec<Diagnostic>,
        /// Returned with every Pass 1 repair reply.
        repair_diagnostics: Vec<Diagnostic>,
        skeletons: Replies,
        bodies: Replies,
        calls: std::sync::RwLock<Vec<Call>>,
    }

    type Replies = std::sync::RwLock<
        std::collections::HashMap<String, std::collections::VecDeque<Result<Module, String>>>,
    >;

    struct Call {
        kind: &'static str,
        file: String,
        prior: String,
        diagnostics: Vec<String>,
        others: Vec<ModuleSkeleton>,
    }

    fn script(files: &[(&str, &[Module])]) -> Replies {
        let replies = files
            .iter()
            .map(|(f, ms)| (f.to_string(), ms.iter().cloned().map(Ok).collect()))
            .collect();
        std::sync::RwLock::new(replies)
    }

    impl Scripted {
        /// Same replies for both passes -- the common case.
        fn new(files: &[(&str, &[Module])]) -> Self {
            Self {
                skeletons: script(files),
                bodies: script(files),
                ..Default::default()
            }
        }

        fn reply(
            &self,
            kind: &'static str,
            file: &str,
            prior: &str,
            diagnostics: &[String],
            others: &[ModuleSkeleton],
        ) -> Result<Module, FrontendError> {
            self.calls.write().unwrap().push(Call {
                kind,
                file: file.to_string(),
                prior: prior.to_string(),
                diagnostics: diagnostics.to_vec(),
                others: others.to_vec(),
            });
            let replies = if kind.ends_with("skeleton") {
                &self.skeletons
            } else {
                &self.bodies
            };
            let mut replies = replies.write().unwrap();
            let queue = replies.get_mut(file).expect("file should be scripted");
            let next = if queue.len() > 1 {
                queue.pop_front().unwrap()
            } else {
                queue[0].clone()
            };
            next.map_err(|raw_reply| FrontendError::InvalidHir {
                message: format!("{file}: error: rejected reply"),
                raw_reply,
                usage: Some(ONE_TOKEN),
            })
        }

        fn count(&self, kind: &str) -> usize {
            self.calls
                .read()
                .unwrap()
                .iter()
                .filter(|c| c.kind == kind)
                .count()
        }

        fn skeleton_output(module: Module) -> crate::frontend::SkeletonOutput {
            crate::frontend::SkeletonOutput {
                skeleton: module.to_skeleton(),
                diagnostics: Vec::new(),
                usage: Some(ONE_TOKEN),
            }
        }

        fn body_output(hir: Module) -> crate::frontend::FrontendOutput {
            crate::frontend::FrontendOutput {
                hir,
                diagnostics: Vec::new(),
                usage: Some(ONE_TOKEN),
            }
        }
    }

    impl Frontend for Scripted {
        /// As `main.rs` does it: a `.nir` is read without a model.
        fn needs_llm(&self, file: &str) -> bool {
            !file.ends_with(".nir")
        }

        fn compile_to_skeleton(
            &self,
            _source: &str,
            file: &str,
            others: &[ModuleSkeleton],
        ) -> Result<crate::frontend::SkeletonOutput, FrontendError> {
            let mut output = self
                .reply("skeleton", file, "", &[], others)
                .map(Self::skeleton_output)?;
            output.diagnostics = self.skeleton_diagnostics.clone();
            Ok(output)
        }

        fn compile_to_hir(
            &self,
            _source: &str,
            file: &str,
            others: &[ModuleSkeleton],
        ) -> Result<crate::frontend::FrontendOutput, FrontendError> {
            self.reply("body", file, "", &[], others)
                .map(Self::body_output)
        }

        fn repair_skeleton(
            &self,
            _source: &str,
            file: &str,
            prior: &str,
            diagnostics: &[String],
            others: &[ModuleSkeleton],
        ) -> Result<crate::frontend::SkeletonOutput, FrontendError> {
            let mut output = self
                .reply("repair_skeleton", file, prior, diagnostics, others)
                .map(Self::skeleton_output)?;
            output.diagnostics = self.repair_diagnostics.clone();
            Ok(output)
        }

        fn repair_hir(
            &self,
            _source: &str,
            file: &str,
            others: &[ModuleSkeleton],
            prior: &str,
            diagnostics: &[String],
        ) -> Result<crate::frontend::FrontendOutput, FrontendError> {
            self.reply("repair_hir", file, prior, diagnostics, others)
                .map(Self::body_output)
        }
    }

    /// A module exporting every function in `exports`, importing every name
    /// in `imports` (all `() -> i64`), with a `main` if it's called "main".
    fn module(name: &str, exports: &[&str], imports: &[&str]) -> Module {
        let mut module = hello_world_module();
        let body = module.functions[0].body.clone();
        module.name = name.to_string();
        if name != "main" {
            module.functions.clear();
        }
        for export in exports {
            module.exports.push(export.to_string());
            module.functions.push(crate::hir::Function {
                doc: String::new(),
                name: export.to_string(),
                params: vec![],
                ret_ty: Ty::I64,
                body: body.clone(),
            });
        }
        for import in imports {
            module.imports.push(crate::hir::Import {
                name: import.to_string(),
                params: vec![],
                ret_ty: Ty::I64,
            });
        }
        module
    }

    fn sources(files: &[&str]) -> Vec<(String, String)> {
        files
            .iter()
            .map(|f| (f.to_string(), String::new()))
            .collect()
    }

    #[test]
    fn pass_1_linkage_mismatch_is_repaired_in_the_file_at_fault() {
        let wrong = module("main", &[], &["player_create"]);
        let right = module("main", &[], &["create_player"]);
        let player = module("player", &["create_player"], &[]);
        let mut frontend = Scripted::new(&[
            ("main.md", std::slice::from_ref(&right)),
            ("player.md", std::slice::from_ref(&player)),
        ]);
        frontend.skeletons = script(&[
            ("main.md", &[wrong.clone(), right]),
            ("player.md", std::slice::from_ref(&player)),
        ]);
        let extra = module("native", &["native_fn"], &[]).to_skeleton();

        compile_modules_to_hir_with_extra_skeletons(
            &frontend,
            &sources(&["main.md", "player.md"]),
            std::slice::from_ref(&extra),
        )
        .expect("the import should be repaired");

        assert_eq!(frontend.count("repair_skeleton"), 1);
        let calls = frontend.calls.read().unwrap();
        let repair = calls.iter().find(|c| c.kind == "repair_skeleton").unwrap();
        assert_eq!(repair.file, "main.md");
        assert_eq!(
            repair.prior,
            serde_json::to_string(&wrong.to_skeleton()).unwrap()
        );
        assert!(
            repair.diagnostics[0].contains("player_create"),
            "{:?}",
            repair.diagnostics
        );
        assert_eq!(repair.others, vec![player.to_skeleton(), extra]);
    }

    #[test]
    fn linkage_repair_moves_to_the_next_candidate_when_a_file_cannot_change() {
        // Duplicate export: the later file is blamed first. It answers
        // identically (as a hand-written `.nir` would), so the earlier one
        // gets the issue next, without using up a repair round.
        let a = module("a", &["helper"], &[]);
        let a_fixed = module("a", &["other"], &[]);
        let b = module("b", &["helper"], &[]);
        let main = module("main", &[], &[]);
        let mut frontend = Scripted::new(&[
            ("main.md", std::slice::from_ref(&main)),
            ("a.md", std::slice::from_ref(&a_fixed)),
            ("b.nir", std::slice::from_ref(&b)),
        ]);
        frontend.skeletons = script(&[
            ("main.md", std::slice::from_ref(&main)),
            ("a.md", &[a, a_fixed]),
            ("b.nir", std::slice::from_ref(&b)),
        ]);

        compile_modules_to_hir(&frontend, &sources(&["main.md", "a.md", "b.nir"]))
            .expect("the earlier file should be asked once the later one can't change");

        let calls = frontend.calls.read().unwrap();
        let repaired: Vec<&str> = calls
            .iter()
            .filter(|c| c.kind == "repair_skeleton")
            .map(|c| c.file.as_str())
            .collect();
        assert_eq!(repaired, ["b.nir", "a.md"]);
    }

    #[test]
    fn an_unfixable_linkage_issue_fails_before_any_pass_2_call() {
        // Every reply differs but none resolves the import: the round budget
        // is what stops it.
        let replies: Vec<Module> = (0..5)
            .map(|i| module("main", &[], &[format!("missing_{i}").as_str()]))
            .collect();
        let frontend = Scripted::new(&[
            ("main.md", &replies),
            ("other.md", &[module("other", &[], &[])]),
        ]);

        let err =
            compile_modules_to_hir(&frontend, &sources(&["main.md", "other.md"])).unwrap_err();

        assert!(matches!(&err, PipelineError::Diagnostics(m) if m.starts_with("link: error:")));
        assert_eq!(
            frontend.count("repair_skeleton"),
            MAX_SEMANTIC_REPAIR_ATTEMPTS
        );
        assert_eq!(frontend.count("body"), 0);
    }

    #[test]
    fn an_identical_linkage_repair_stops_at_once() {
        let frontend = Scripted::new(&[
            ("main.md", &[module("main", &[], &["nope"])]),
            ("other.md", &[module("other", &[], &[])]),
        ]);

        let err =
            compile_modules_to_hir(&frontend, &sources(&["main.md", "other.md"])).unwrap_err();

        assert!(matches!(&err, PipelineError::Diagnostics(m) if m.contains("nope")));
        assert_eq!(frontend.count("repair_skeleton"), 1);
    }

    #[test]
    fn a_rejected_linkage_repair_reply_is_fed_back_on_the_next_round() {
        let wrong = module("main", &[], &["player_create"]);
        let right = module("main", &[], &["create_player"]);
        let player = module("player", &["create_player"], &[]);
        let mut frontend = Scripted::new(&[
            ("main.md", std::slice::from_ref(&right)),
            ("player.md", std::slice::from_ref(&player)),
        ]);
        frontend.skeletons.get_mut().unwrap().insert(
            "main.md".into(),
            [Ok(wrong), Err("junk".into()), Ok(right)].into(),
        );

        compile_modules_to_hir(&frontend, &sources(&["main.md", "player.md"]))
            .expect("the second repair round should succeed");

        let calls = frontend.calls.read().unwrap();
        let last = calls.iter().rfind(|c| c.kind == "repair_skeleton").unwrap();
        assert_eq!(last.prior, "junk");
        assert!(
            last.diagnostics
                .iter()
                .any(|d| d.contains("rejected reply")),
            "{:?}",
            last.diagnostics
        );
    }

    #[test]
    fn pass_2_linkage_mismatch_is_repaired() {
        // Pass 1 is clean; main's body then imports a name nobody exports.
        let main = module("main", &[], &["create_player"]);
        let wrong_body = module("main", &[], &["player_create"]);
        let player = module("player", &["create_player"], &[]);
        let mut frontend = Scripted::new(&[
            ("main.md", std::slice::from_ref(&main)),
            ("player.md", std::slice::from_ref(&player)),
        ]);
        frontend.bodies = script(&[
            ("main.md", &[wrong_body.clone(), main.clone()]),
            ("player.md", std::slice::from_ref(&player)),
        ]);

        let (modules, ..) = compile_modules_to_hir(&frontend, &sources(&["main.md", "player.md"]))
            .expect("the body's import should be repaired");

        assert_eq!(modules[0].1, main);
        let calls = frontend.calls.read().unwrap();
        let repair = calls.iter().find(|c| c.kind == "repair_hir").unwrap();
        assert_eq!(repair.file, "main.md");
        assert_eq!(repair.prior, serde_json::to_string(&wrong_body).unwrap());
        assert_eq!(repair.others, vec![player.to_skeleton()]);
    }

    #[test]
    fn a_pass_2_linkage_repair_that_breaks_its_own_skeleton_is_rejected() {
        let promised = module("main", &["helper"], &["create_player"]);
        let player = module("player", &["create_player"], &[]);
        let mut frontend = Scripted::new(&[
            ("main.md", std::slice::from_ref(&promised)),
            ("player.md", std::slice::from_ref(&player)),
        ]);
        // The first repair fixes the import but drops the promised export.
        frontend.bodies = script(&[
            (
                "main.md",
                &[
                    module("main", &["helper"], &["player_create"]),
                    module("main", &[], &["create_player"]),
                    promised.clone(),
                ],
            ),
            ("player.md", std::slice::from_ref(&player)),
        ]);

        let (modules, ..) = compile_modules_to_hir(&frontend, &sources(&["main.md", "player.md"]))
            .expect("the second repair honours the skeleton");

        assert_eq!(modules[0].1, promised);
        let calls = frontend.calls.read().unwrap();
        let last = calls.iter().rfind(|c| c.kind == "repair_hir").unwrap();
        assert!(
            last.diagnostics
                .iter()
                .any(|d| d.contains("Pass 1 skeleton")),
            "{:?}",
            last.diagnostics
        );
    }

    #[test]
    fn pass_2_sees_extra_skeletons() {
        let main = module("main", &[], &["native_fn"]);
        let frontend = Scripted::new(&[("main.md", std::slice::from_ref(&main))]);
        let extra = module("native", &["native_fn"], &[]).to_skeleton();

        compile_modules_to_hir_with_extra_skeletons(
            &frontend,
            &sources(&["main.md"]),
            std::slice::from_ref(&extra),
        )
        .expect("the extra skeleton satisfies the import");

        let calls = frontend.calls.read().unwrap();
        let body = calls.iter().find(|c| c.kind == "body").unwrap();
        assert_eq!(body.others, vec![extra]);
    }

    #[test]
    fn a_pass_1_error_diagnostic_stops_before_pass_2() {
        // Also an unresolved import: no linkage repair is paid for either.
        let main = module("main", &[], &["nope"]);
        let mut frontend = Scripted::new(&[
            ("main.md", std::slice::from_ref(&main)),
            ("other.md", &[module("other", &[], &[])]),
        ]);
        frontend.skeleton_diagnostics = vec![Diagnostic::error("x.md", "incomprehensible input")];

        let err =
            compile_modules_to_hir(&frontend, &sources(&["main.md", "other.md"])).unwrap_err();

        let line = "x.md: error: incomprehensible input";
        assert_eq!(err.to_string(), format!("{line}\n{line}"));
        assert_eq!(
            frontend.count("skeleton"),
            2,
            "every file still gets Pass 1"
        );
        assert_eq!(frontend.count("repair_skeleton"), 0);
        assert_eq!(frontend.count("body"), 0);
    }

    // -- Lowering repair --

    /// Exports `helper` and imports nothing, but can't lower.
    fn unlowerable_helper() -> Module {
        let mut m = unlowerable_extern_conflict_module();
        let helper = module("helper", &["helper"], &[]);
        m.name = "helper".to_string();
        m.functions[0].name = "broken".to_string();
        m.functions.extend(helper.functions);
        m.exports = helper.exports;
        m
    }

    fn lowering_repair(replies: &[Result<Module, String>]) -> (Scripted, ModulesToIrResult) {
        let main = module("main", &[], &["helper"]);
        let helper = module("helper", &["helper"], &[]);
        let mut frontend = Scripted::new(&[
            ("main.md", std::slice::from_ref(&main)),
            ("helper.md", std::slice::from_ref(&helper)),
        ]);
        let mut queue = vec![Ok(unlowerable_helper())];
        queue.extend_from_slice(replies);
        frontend
            .bodies
            .get_mut()
            .unwrap()
            .insert("helper.md".into(), queue.into());
        let result = compile_modules_to_ir(&frontend, &sources(&["main.md", "helper.md"]))
            .expect("the repair should eventually be accepted");
        (frontend, result)
    }

    fn last_repair_diagnostics(frontend: &Scripted) -> String {
        let calls = frontend.calls.read().unwrap();
        let last = calls.iter().rfind(|c| c.kind == "repair_hir").unwrap();
        last.diagnostics.join("\n")
    }

    #[test]
    fn an_invalid_lowering_repair_reply_consumes_an_attempt_and_is_fed_back() {
        let (frontend, _) =
            lowering_repair(&[Err("junk".into()), Ok(module("helper", &["helper"], &[]))]);

        assert_eq!(frontend.count("repair_hir"), 2);
        assert!(last_repair_diagnostics(&frontend).contains("rejected reply"));
    }

    #[test]
    fn a_lowering_repair_that_drops_a_promised_export_is_rejected() {
        let (frontend, _) = lowering_repair(&[
            Ok(module("helper", &[], &[])),
            Ok(module("helper", &["helper"], &[])),
        ]);

        assert_eq!(frontend.count("repair_hir"), 2);
        let diagnostics = last_repair_diagnostics(&frontend);
        assert!(diagnostics.contains("Pass 1 skeleton"), "{diagnostics}");
        assert!(diagnostics.contains("imports `helper`"), "{diagnostics}");
    }

    #[test]
    fn a_lowering_repair_that_adds_a_second_main_or_a_bad_import_is_rejected() {
        let mut bad = module("helper", &["helper"], &["nope"]);
        bad.functions.extend(hello_world_module().functions);
        let (frontend, _) = lowering_repair(&[Ok(bad), Ok(module("helper", &["helper"], &[]))]);

        let diagnostics = last_repair_diagnostics(&frontend);
        assert!(diagnostics.contains("nope"), "{diagnostics}");
        assert!(
            diagnostics.contains("must not define `main`"),
            "{diagnostics}"
        );
    }

    #[test]
    fn an_error_diagnostic_on_a_lowering_repair_fails_the_compile() {
        let mut frontend = crate::frontend::MockFrontend::lowering_fails_then_repaired(
            unlowerable_extern_conflict_module(),
            hello_world_module(),
        );
        frontend.set_repair_diagnostics(vec![Diagnostic::error("main.txt", "gave up")]);

        let err = compile_modules_to_ir(&frontend, &sources(&["main.txt"])).unwrap_err();

        assert_eq!(err.to_string(), "main.txt: error: gave up");
    }

    #[test]
    fn an_unresolved_stdlib_import_names_the_library_and_skips_repair() {
        let main = module("main", &[], &["print", "sqrt_f64"]);
        let frontend = Scripted::new(&[
            ("main.md", &[main]),
            ("other.md", &[module("other", &[], &[])]),
        ]);

        let err =
            compile_modules_to_hir(&frontend, &sources(&["main.md", "other.md"])).unwrap_err();

        let message = err.to_string();
        for hint in [
            "`print` is in the standard library: add lib/std/io.nir to the compile's inputs",
            "`sqrt_f64` is in the standard library: add lib/std/math.nir to the compile's inputs",
        ] {
            assert!(message.contains(hint), "{message}");
        }
        assert_eq!(frontend.count("repair_skeleton"), 0);
        assert_eq!(frontend.count("body"), 0);
    }

    #[test]
    fn stdlib_table_matches_the_exports_of_lib_std() {
        let table: BTreeMap<String, BTreeSet<String>> = STDLIB_EXPORTS
            .iter()
            .map(|(file, exports)| {
                let exports = exports.iter().map(|e| e.to_string()).collect();
                (file.to_string(), exports)
            })
            .collect();
        let files: BTreeMap<String, BTreeSet<String>> = std::fs::read_dir("lib/std")
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|e| e == "nir"))
            .map(|path| {
                let stem = path.file_stem().unwrap().to_string_lossy().into_owned();
                let json = std::fs::read_to_string(&path).unwrap();
                let module = hir::parse_module(&json).expect("stdlib should validate");
                (stem, module.exports.into_iter().collect())
            })
            .collect();

        assert_eq!(table, files);
    }

    #[test]
    fn rejected_replies_count_toward_usage() {
        let main = module("main", &[], &[]);
        let mut frontend = Scripted::new(&[("main.md", std::slice::from_ref(&main))]);
        frontend
            .bodies
            .get_mut()
            .unwrap()
            .insert("main.md".into(), [Err("junk".into()), Ok(main)].into());

        let (.., usage) = compile_modules_to_hir(&frontend, &sources(&["main.md"])).unwrap();

        // The rejected body, then the one repair.
        assert_eq!(usage.initial.unwrap().input_tokens, 1);
        assert_eq!(usage.repair.unwrap().input_tokens, 1);
    }

    #[test]
    fn a_retry_waits_as_long_as_the_server_asks_up_to_a_cap() {
        let secs = std::time::Duration::from_secs;

        assert_eq!(retry_wait(secs(1), None), secs(1));
        assert_eq!(retry_wait(secs(1), Some(secs(7))), secs(7));
        assert_eq!(retry_wait(secs(2), Some(secs(0))), secs(2));
        assert_eq!(retry_wait(secs(1), Some(secs(3600))), MAX_RETRY_AFTER);
    }

    #[test]
    fn a_reply_that_names_its_wait_is_retried() {
        let mut calls = 0;
        let result = retry_frontend_call("f", &mut None, || {
            calls += 1;
            Err::<(), _>(FrontendError::RetryAfter(
                "busy".to_string(),
                std::time::Duration::from_millis(1),
            ))
        });

        assert_eq!(calls, MAX_FRONTEND_RETRIES + 1);
        assert!(matches!(result, Err(TerminalFailure::Frontend(m)) if m.ends_with("busy")));
    }

    #[test]
    fn cache_reads_accumulate_with_the_rest_of_the_usage() {
        let mut total = None;
        let call = TokenUsage {
            input_tokens: 10,
            output_tokens: 1,
            cached_input_tokens: 8,
        };
        accumulate_usage(&mut total, Some(call));
        accumulate_usage(&mut total, Some(call));

        assert_eq!(total.unwrap().cached_input_tokens, 16);
    }

    #[test]
    fn a_non_retryable_failure_claims_no_attempts() {
        let result = retry_frontend_call::<()>("f", &mut None, || {
            Err(FrontendError::Failed("f: error: bad key".to_string()))
        });

        assert!(matches!(result, Err(TerminalFailure::Frontend(m)) if m == "f: error: bad key"));
    }

    #[test]
    fn a_lowering_failure_the_frontend_cannot_change_claims_no_repair() {
        // What a hand-written `.nir` does: every "repair" is the same module.
        let frontend = Scripted::new(&[("m.nir", &[unlowerable_extern_conflict_module()])]);

        let err = compile_modules_to_ir(&frontend, &sources(&["m.nir"])).unwrap_err();

        let message = err.to_string();
        assert!(message.starts_with("m.nir: error: "), "{message}");
        assert!(message.contains("same_name"), "{message}");
        assert!(!message.contains("attempt"), "{message}");
        assert_eq!(frontend.count("repair_hir"), 1);
    }

    #[test]
    fn an_identical_invalid_reply_stops_repair_early() {
        for kind in ["skeleton", "body"] {
            let main = module("main", &[], &[]);
            let mut frontend = Scripted::new(&[
                ("main.md", &[main]),
                ("other.md", &[module("other", &[], &[])]),
            ]);
            let replies = if kind == "skeleton" {
                &mut frontend.skeletons
            } else {
                &mut frontend.bodies
            };
            replies
                .get_mut()
                .unwrap()
                .insert("main.md".into(), [Err("junk".to_string())].into());

            let err =
                compile_modules_to_hir(&frontend, &sources(&["main.md", "other.md"])).unwrap_err();

            assert!(err.to_string().contains("after 1 attempt(s)"), "{err}");
            let calls = frontend.calls.read().unwrap();
            let repairs = calls.iter().filter(|c| c.kind.starts_with("repair"));
            assert_eq!(repairs.count(), 1, "{kind}");
        }
    }

    #[test]
    fn an_error_diagnostic_on_an_unchanged_linkage_repair_is_reported() {
        let mut frontend = Scripted::new(&[
            ("main.md", &[module("main", &[], &["nope"])]),
            ("other.md", &[module("other", &[], &[])]),
        ]);
        frontend.repair_diagnostics = vec![Diagnostic::error("main.md", "cannot resolve")];

        let err =
            compile_modules_to_hir(&frontend, &sources(&["main.md", "other.md"])).unwrap_err();

        assert_eq!(err.to_string(), "main.md: error: cannot resolve");
    }

    // -- A lone model file --

    fn kinds_and_files(frontend: &Scripted) -> Vec<String> {
        let calls = frontend.calls.read().unwrap();
        calls
            .iter()
            .map(|c| format!("{}:{}", c.kind, c.file))
            .collect()
    }

    #[test]
    fn a_lone_model_file_gets_no_pass_1_call() {
        let main = module("main", &[], &[]);
        let mut frontend = Scripted::new(&[("main.md", std::slice::from_ref(&main))]);
        // Would be printed a second time if Pass 1 ran.
        frontend.skeleton_diagnostics = vec![Diagnostic::warning("main.md", "vague")];

        let (_, skeletons, diagnostics, _) =
            compile_modules_to_hir(&frontend, &sources(&["main.md"])).unwrap();

        assert_eq!(kinds_and_files(&frontend), ["body:main.md"]);
        assert_eq!(skeletons, [main.to_skeleton()]);
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
    }

    #[test]
    fn the_free_skeletons_reach_a_lone_model_files_pass_2() {
        let main = module("main", &[], &["helper"]);
        let lib = module("lib", &["helper"], &[]);
        let frontend = Scripted::new(&[
            ("main.md", std::slice::from_ref(&main)),
            ("lib.nir", std::slice::from_ref(&lib)),
        ]);

        let (_, skeletons, ..) =
            compile_modules_to_hir(&frontend, &sources(&["main.md", "lib.nir"])).unwrap();

        assert_eq!(skeletons, [main.to_skeleton(), lib.to_skeleton()]);
        let calls = frontend.calls.read().unwrap();
        assert!(
            !calls
                .iter()
                .any(|c| c.kind == "skeleton" && c.file == "main.md")
        );
        let body = calls
            .iter()
            .find(|c| c.kind == "body" && c.file == "main.md")
            .unwrap();
        assert_eq!(body.others, vec![lib.to_skeleton()]);
    }

    #[test]
    fn a_linkage_repair_may_change_a_lone_model_files_exports() {
        // Only the hand-written file relies on them, and it cannot change.
        let right = module("player", &["create_player"], &[]);
        let mut wrong = right.clone();
        wrong.functions[0].params.push(crate::hir::Param {
            name: "id".to_string(),
            ty: Ty::I64,
        });
        let main = module("main", &[], &["create_player"]);
        let frontend = Scripted::new(&[
            ("player.md", &[wrong, right.clone()]),
            ("main.nir", std::slice::from_ref(&main)),
        ]);

        let (modules, skeletons, ..) =
            compile_modules_to_hir(&frontend, &sources(&["player.md", "main.nir"])).unwrap();

        assert_eq!(modules[0].1, right);
        assert_eq!(skeletons[0], right.to_skeleton());
    }

    // -- Concurrent Pass 2 --

    /// `a.md`'s Pass 2 replies only once `b.md`'s has: the calls must
    /// overlap, and they finish in the reverse of input order.
    #[derive(Default)]
    struct SecondFirst {
        b_done: std::sync::Mutex<bool>,
        changed: std::sync::Condvar,
        fail: bool,
    }

    impl Frontend for SecondFirst {
        fn compile_to_skeleton(
            &self,
            _source: &str,
            file: &str,
            _others: &[ModuleSkeleton],
        ) -> Result<crate::frontend::SkeletonOutput, FrontendError> {
            Ok(Scripted::skeleton_output(Self::module_for(file)))
        }

        fn compile_to_hir(
            &self,
            _source: &str,
            file: &str,
            _others: &[ModuleSkeleton],
        ) -> Result<crate::frontend::FrontendOutput, FrontendError> {
            if file == "a.md" {
                let wait = std::time::Duration::from_secs(5);
                let done = self.b_done.lock().unwrap();
                let (_done, waited) = self
                    .changed
                    .wait_timeout_while(done, wait, |done| !*done)
                    .unwrap();
                assert!(!waited.timed_out(), "b.md's call never overlapped");
            } else {
                *self.b_done.lock().unwrap() = true;
                self.changed.notify_all();
            }
            if self.fail {
                return Err(FrontendError::Failed(format!("{file}: down")));
            }
            let mut output = Scripted::body_output(Self::module_for(file));
            output.diagnostics = vec![Diagnostic::warning(file, "vague")];
            Ok(output)
        }

        fn repair_skeleton(
            &self,
            source: &str,
            file: &str,
            _prior: &str,
            _diagnostics: &[String],
            others: &[ModuleSkeleton],
        ) -> Result<crate::frontend::SkeletonOutput, FrontendError> {
            self.compile_to_skeleton(source, file, others)
        }

        fn repair_hir(
            &self,
            source: &str,
            file: &str,
            others: &[ModuleSkeleton],
            _prior: &str,
            _diagnostics: &[String],
        ) -> Result<crate::frontend::FrontendOutput, FrontendError> {
            self.compile_to_hir(source, file, others)
        }
    }

    impl SecondFirst {
        fn module_for(file: &str) -> Module {
            module(if file == "a.md" { "main" } else { "b" }, &[], &[])
        }
    }

    #[test]
    fn pass_2_results_follow_input_order_however_the_calls_finish() {
        let frontend = SecondFirst::default();

        let (modules, _, diagnostics, usage) =
            compile_modules_to_hir(&frontend, &sources(&["a.md", "b.md"])).unwrap();

        let files: Vec<&str> = modules.iter().map(|(f, _)| f.as_str()).collect();
        assert_eq!(files, ["a.md", "b.md"]);
        assert_eq!(modules[0].1.name, "main");
        let warned: Vec<String> = diagnostics.iter().map(ToString::to_string).collect();
        assert_eq!(warned, ["a.md: warning: vague", "b.md: warning: vague"]);
        // Two skeletons and two bodies.
        assert_eq!(usage.initial.unwrap().input_tokens, 4);
    }

    #[test]
    fn the_reported_pass_2_error_is_the_first_in_input_order() {
        let frontend = SecondFirst {
            fail: true,
            ..Default::default()
        };

        let err = compile_modules_to_hir(&frontend, &sources(&["a.md", "b.md"])).unwrap_err();

        assert_eq!(err.to_string(), "a.md: down");
    }

    #[test]
    fn parallel_calls_are_capped_and_none_starts_after_a_failure() {
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        let (running, peak, started) = (
            AtomicUsize::new(0),
            AtomicUsize::new(0),
            AtomicUsize::new(0),
        );
        let pause = || std::thread::sleep(std::time::Duration::from_millis(5));

        let all = try_map_parallel(3 * MAX_PARALLEL_CALLS, |i| {
            peak.fetch_max(running.fetch_add(1, SeqCst) + 1, SeqCst);
            pause();
            running.fetch_sub(1, SeqCst);
            Ok(i)
        });
        assert_eq!(
            all.unwrap(),
            (0..3 * MAX_PARALLEL_CALLS).collect::<Vec<_>>()
        );
        assert!(peak.load(SeqCst) <= MAX_PARALLEL_CALLS);

        let failed: Result<Vec<()>, _> = try_map_parallel(100, |i| {
            started.fetch_add(1, SeqCst);
            if i == 0 {
                return Err(PipelineError::Frontend("first".into()));
            }
            pause();
            Ok(())
        });
        assert_eq!(failed.unwrap_err().to_string(), "first");
        assert!(started.load(SeqCst) < 100);
    }

    // -- Caching across repairs --

    /// One compile through a `CachingFrontend` over `frontend`, committing
    /// on success as the real drivers do.
    fn cached_compile(
        frontend: Scripted,
        cache_dir: &Path,
    ) -> (
        Vec<(String, Module)>,
        crate::frontend::CachingFrontend<Scripted>,
    ) {
        let cached =
            crate::frontend::CachingFrontend::new(frontend, cache_dir, false, "prompt".into());
        let sources =
            ["main.md", "player.md"].map(|file| (file.to_string(), format!("source of {file}")));
        let (modules, ..) = compile_modules_to_hir(&cached, &sources).expect("should compile");
        for (file, _) in &sources {
            cached.commit(file);
        }
        (modules, cached)
    }

    #[test]
    fn a_second_run_after_a_linkage_repair_reaches_the_same_modules() {
        let main = module("main", &[], &["create_player"]);
        let player = module("player", &["create_player"], &[]);
        let frontend = || {
            let mut frontend = Scripted::new(&[
                ("main.md", std::slice::from_ref(&main)),
                ("player.md", std::slice::from_ref(&player)),
            ]);
            frontend.skeletons = script(&[
                (
                    "main.md",
                    &[module("main", &[], &["player_create"]), main.clone()],
                ),
                ("player.md", std::slice::from_ref(&player)),
            ]);
            frontend
        };
        let cache = tempfile::tempdir().unwrap();

        let (first, _) = cached_compile(frontend(), cache.path());
        let (second, _) = cached_compile(frontend(), cache.path());

        assert_eq!(first, second);
        assert_eq!(second[0].1, main);
    }

    #[test]
    fn a_rejected_linkage_repair_reply_is_never_cached() {
        // Both bodies import something unresolved. main's repair is rejected
        // (drops its promised export), but player's repair happens to supply
        // what main's first body wanted, so the compile succeeds with it.
        let promised = module("main", &["helper"], &[]);
        let player = module("player", &[], &[]);
        let frontend = || {
            let mut frontend = Scripted::new(&[
                ("main.md", std::slice::from_ref(&promised)),
                ("player.md", std::slice::from_ref(&player)),
            ]);
            frontend.bodies = script(&[
                (
                    "main.md",
                    &[
                        module("main", &["helper"], &["z"]),
                        module("main", &[], &[]),
                    ],
                ),
                (
                    "player.md",
                    &[
                        module("player", &[], &["nope"]),
                        module("player", &["z"], &[]),
                    ],
                ),
            ]);
            frontend
        };
        let cache = tempfile::tempdir().unwrap();

        let (first, _) = cached_compile(frontend(), cache.path());
        assert!(first[0].1.exports.contains(&"helper".to_string()));

        let (second, cached) = cached_compile(frontend(), cache.path());

        assert_eq!(first, second);
        assert_eq!(
            cached.outcome_for("main.md"),
            Some(crate::frontend::CacheOutcome::Miss)
        );
    }
}
