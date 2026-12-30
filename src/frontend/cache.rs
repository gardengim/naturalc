//! `CachingFrontend` -- wraps any [`Frontend`] to skip the live LLM call
//! when the same `(source, prompt)` pair has already been compiled all the
//! way through to a working binary. See SPEC.md's "HIR Caching" section
//! for the design.
//!
//! `pipeline.rs` never learns this exists: `CachingFrontend<F>` implements
//! [`Frontend`] itself, so it's a drop-in wrapper around whatever concrete
//! frontend `main.rs` builds. The one thing the caller *does* need to know
//! about (via the plain [`Frontend`] trait, not this type) is to call
//! [`Frontend::commit`] once it knows the response survived lowering and
//! clang -- see that method's doc comment for why the write is deferred
//! that long instead of happening inside `compile_to_hir` itself.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use super::{Frontend, FrontendError, FrontendOutput, SkeletonOutput};
use crate::diag::Diagnostic;
use crate::hir;
use crate::hir::ModuleSkeleton;

/// Bumped whenever the on-disk entry format changes -- folded into the
/// cache key so a format change invalidates every existing entry instead of
/// misparsing it under the old shape. Bumped to 2 for the "Agentic
/// Frontend" two-stage generation (SPEC.md): entries are now tagged by
/// pass (`"skeleton"` vs `"body"`), and body entries additionally key on
/// `other_skeletons` -- neither dimension existed in version 1, so every
/// v1 entry is correctly treated as a miss (not misparsed) under v2.
const CACHE_FORMAT_VERSION: u32 = 2;

/// Whether the most recent `compile_to_hir` call for a given file was
/// served from the cache or required a live frontend call. Recorded per
/// file so `main.rs` can report it under `-v`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CacheOutcome {
    Hit,
    Miss,
}

/// Wraps `inner` so identical `(source, system_prompt)` pairs are served
/// from `<cache_dir>/<hash>.json` instead of calling `inner` again.
pub struct CachingFrontend<F: Frontend> {
    inner: F,
    cache_dir: PathBuf,
    prompt: String,
    verbose: bool,
    log: Mutex<HashMap<String, CacheOutcome>>,
    /// A cache-miss response staged in memory, keyed by `file`, not yet
    /// written to disk -- `compile_to_hir` populates this on a miss instead
    /// of writing immediately; [`Frontend::commit`] is what actually
    /// persists it, once the caller knows the response survived lowering
    /// *and* clang. A response that never gets `commit`ted (the pipeline
    /// fails downstream) is simply dropped, never touching disk.
    pending: Mutex<HashMap<String, (PathBuf, FrontendOutput)>>,
    /// Same staging role as `pending`, for Pass 1's `compile_to_skeleton`
    /// -- kept as a separate map (rather than folded into `pending`) since
    /// a file's skeleton and body entries have different on-disk shapes
    /// and different cache keys.
    pending_skeleton: Mutex<HashMap<String, (PathBuf, SkeletonOutput)>>,
}

impl<F: Frontend> CachingFrontend<F> {
    /// `cache_dir` need not exist yet -- it's created on the first write.
    /// `system_prompt` must be the exact string passed to `inner`'s own
    /// construction (`prompt::build_system_prompt`'s output) -- this is what
    /// makes the cache key correctly vary with which library `.nir` inputs
    /// this run's system prompt was built from.
    pub fn new(
        inner: F,
        cache_dir: impl Into<PathBuf>,
        verbose: bool,
        system_prompt: String,
    ) -> Self {
        Self::with_prompt(inner, cache_dir, system_prompt, verbose)
    }

    /// Like [`Self::new`], but named separately so tests can simulate a
    /// system-prompt edit without needing a real built `Frontend` to match.
    fn with_prompt(
        inner: F,
        cache_dir: impl Into<PathBuf>,
        prompt: impl Into<String>,
        verbose: bool,
    ) -> Self {
        Self {
            inner,
            cache_dir: cache_dir.into(),
            prompt: prompt.into(),
            verbose,
            log: Mutex::new(HashMap::new()),
            pending: Mutex::new(HashMap::new()),
            pending_skeleton: Mutex::new(HashMap::new()),
        }
    }

    /// The hit/miss outcome recorded for `file` by the most recent call to
    /// `compile_to_hir`, if any.
    pub fn outcome_for(&self, file: &str) -> Option<CacheOutcome> {
        self.log.lock().unwrap().get(file).copied()
    }

    /// Pass 1's cache key additionally folds in `other_skeletons` (every
    /// earlier file's already-confirmed skeleton in this compile), same
    /// dimension [`Self::entry_path`] already folds in for Pass 2 -- a
    /// different set of earlier-confirmed skeletons can change what this
    /// file's Pass 1 legitimately produces (e.g. which export names are
    /// still free), so it must be part of the key.
    fn skeleton_entry_path(
        &self,
        source: &str,
        prompt: &str,
        other_skeletons: &[ModuleSkeleton],
    ) -> PathBuf {
        let other_skeletons_json = serde_json::to_string(other_skeletons).unwrap_or_default();
        self.cache_dir.join(format!(
            "{:016x}.json",
            cache_key("skeleton", source, prompt, Some(&other_skeletons_json))
        ))
    }

    /// Pass 2's cache key additionally folds in `other_skeletons`, so
    /// changing *another* file's confirmed skeleton invalidates only the
    /// bodies that were actually generated against it.
    fn entry_path(
        &self,
        source: &str,
        prompt: &str,
        other_skeletons: &[ModuleSkeleton],
    ) -> PathBuf {
        // `serde_json` preserves struct field declaration order, so hashing
        // the serialized bytes is a sufficient deterministic key -- no
        // custom ordering logic needed (SPEC.md's "Agentic Frontend").
        let other_skeletons_json = serde_json::to_string(other_skeletons).unwrap_or_default();
        self.cache_dir.join(format!(
            "{:016x}.json",
            cache_key("body", source, prompt, Some(&other_skeletons_json))
        ))
    }

    fn record(&self, file: &str, outcome: CacheOutcome) {
        self.log.lock().unwrap().insert(file.to_string(), outcome);
    }
}

impl<F: Frontend> Frontend for CachingFrontend<F> {
    fn needs_llm(&self, file: &str) -> bool {
        self.inner.needs_llm(file)
    }

    fn compile_to_skeleton(
        &self,
        source: &str,
        file: &str,
        other_skeletons: &[ModuleSkeleton],
    ) -> Result<SkeletonOutput, FrontendError> {
        let path = self.skeleton_entry_path(source, &self.prompt, other_skeletons);

        let cached = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| decode_skeleton_entry(&text, file));
        if let Some(output) = cached {
            return Ok(output);
        }
        // Missing, corrupt, or stale-format entry -- fall through and treat
        // this exactly like a miss rather than surfacing an error.

        let output = self
            .inner
            .compile_to_skeleton(source, file, other_skeletons)?;
        // Staged, not written -- see `commit`. A later `compile_to_skeleton`
        // for the same file (a frontend retry) simply overwrites this
        // entry; only the eventually-successful attempt's output should
        // ever be eligible to persist.
        self.pending_skeleton
            .lock()
            .unwrap()
            .insert(file.to_string(), (path, output.clone()));
        Ok(output)
    }

    fn compile_to_hir(
        &self,
        source: &str,
        file: &str,
        other_skeletons: &[ModuleSkeleton],
    ) -> Result<FrontendOutput, FrontendError> {
        let path = self.entry_path(source, &self.prompt, other_skeletons);

        let cached = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| decode_entry(&text, file));
        if let Some(output) = cached {
            self.record(file, CacheOutcome::Hit);
            return Ok(output);
        }
        // Missing, corrupt, or stale-format entry -- fall through and treat
        // this exactly like a miss rather than surfacing an error.

        self.record(file, CacheOutcome::Miss);
        let output = self.inner.compile_to_hir(source, file, other_skeletons)?;
        // Staged, not written -- see `commit`. A later `compile_to_hir` for
        // the same file (a frontend retry) simply overwrites this entry;
        // only the eventually-successful attempt's output should ever be
        // eligible to persist.
        self.pending
            .lock()
            .unwrap()
            .insert(file.to_string(), (path, output.clone()));
        Ok(output)
    }

    /// Repair calls are always live -- never served from, or written
    /// directly to, disk. The output replaces this file's
    /// `pending_skeleton` entry, so a successful repair is committed like a
    /// first-try success -- see [`Frontend::commit`]'s doc comment. It is
    /// keyed by the `other_skeletons` the repair saw: after a schema repair
    /// that is the first try's key; after a linkage repair (which also sees
    /// later files) it usually isn't, so the next run misses rather than
    /// serve a skeleton shaped by files its key doesn't name.
    fn repair_skeleton(
        &self,
        source: &str,
        file: &str,
        prior_reply: &str,
        diagnostics: &[String],
        other_skeletons: &[ModuleSkeleton],
    ) -> Result<SkeletonOutput, FrontendError> {
        let path = self.skeleton_entry_path(source, &self.prompt, other_skeletons);
        let output =
            self.inner
                .repair_skeleton(source, file, prior_reply, diagnostics, other_skeletons)?;
        self.pending_skeleton
            .lock()
            .unwrap()
            .insert(file.to_string(), (path, output.clone()));
        Ok(output)
    }

    /// Same rationale as [`Self::repair_skeleton`], staging into `pending`
    /// under the same `entry_path` a first-try `compile_to_hir` for this
    /// `(source, other_skeletons)` would have used.
    fn repair_hir(
        &self,
        source: &str,
        file: &str,
        other_skeletons: &[ModuleSkeleton],
        prior_reply: &str,
        diagnostics: &[String],
    ) -> Result<FrontendOutput, FrontendError> {
        let path = self.entry_path(source, &self.prompt, other_skeletons);
        let output =
            self.inner
                .repair_hir(source, file, other_skeletons, prior_reply, diagnostics)?;
        self.pending
            .lock()
            .unwrap()
            .insert(file.to_string(), (path, output.clone()));
        Ok(output)
    }

    fn cache_outcome(&self, file: &str) -> Option<CacheOutcome> {
        self.outcome_for(file)
    }

    fn discard_hir(&self, file: &str) {
        self.pending.lock().unwrap().remove(file);
    }

    fn commit(&self, file: &str) {
        // Best-effort: a cache write failure (permissions, disk full) must
        // never fail the compile that just succeeded.
        if let Some((path, output)) = self.pending_skeleton.lock().unwrap().remove(file)
            && let Err(e) = write_skeleton_entry(&path, &output)
            && self.verbose
        {
            eprintln!("naturalc: cache write failed for `{}`: {e}", path.display());
        }
        if let Some((path, output)) = self.pending.lock().unwrap().remove(file)
            && let Err(e) = write_entry(&path, &output)
            && self.verbose
        {
            eprintln!("naturalc: cache write failed for `{}`: {e}", path.display());
        }
    }
}

/// `kind` ("skeleton" vs "body") and `other_skeletons_json` (Pass 2 only,
/// `None` for Pass 1) keep the two passes' cache entries from ever
/// colliding, even when `source` and `prompt` happen to match.
fn cache_key(kind: &str, source: &str, prompt: &str, other_skeletons_json: Option<&str>) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    let mut hasher = DefaultHasher::new();
    CACHE_FORMAT_VERSION.hash(&mut hasher);
    kind.hash(&mut hasher);
    source.hash(&mut hasher);
    prompt.hash(&mut hasher);
    other_skeletons_json.hash(&mut hasher);
    hasher.finish()
}

/// On-disk representation of one cached [`FrontendOutput`]. `hir` is kept
/// as a raw [`serde_json::Value`] rather than a typed `Module` so a read
/// always re-validates through [`hir::parse_module`] -- the same path a
/// live response's HIR goes through -- instead of trusting `serde`'s
/// structural deserialization alone. `usage` is deliberately not stored: a
/// cache hit spends no tokens, so a hit always reports `usage: None`, the
/// same value the CLI's JSON dev-path already reports (`-v` renders it as
/// "n/a (no live LLM call)").
#[derive(Serialize, Deserialize)]
struct CacheEntry {
    hir: serde_json::Value,
    diagnostics: Vec<CachedDiagnostic>,
}

/// [`Diagnostic`] has no serde derives (see `diag.rs`); this is a
/// deliberately minimal serializable stand-in. `file` is not stored --
/// diagnostics are re-attributed to whatever file is being compiled *now*
/// when read back, since a cache entry can be reused under a different
/// filename (same source content, different path). `line` is optional and
/// `#[serde(default)]` so entries written before this field existed still
/// read back fine -- as `line: None`, exactly what they were written with.
#[derive(Serialize, Deserialize)]
struct CachedDiagnostic {
    severity: String,
    message: String,
    #[serde(default)]
    line: Option<u32>,
}

/// Decodes cached diagnostics (re-attributed to `file`), shared by
/// [`decode_entry`] and [`decode_skeleton_entry`]. Returns `None` on an
/// unrecognized severity, so the caller can treat the whole entry as a miss.
fn decode_cached_diagnostics(cached: Vec<CachedDiagnostic>, file: &str) -> Option<Vec<Diagnostic>> {
    cached
        .into_iter()
        .map(|d| match (d.severity.as_str(), d.line) {
            ("warning", Some(line)) => Some(Diagnostic::warning_with_line(file, line, d.message)),
            ("warning", None) => Some(Diagnostic::warning(file, d.message)),
            ("error", Some(line)) => Some(Diagnostic::error_with_line(file, line, d.message)),
            ("error", None) => Some(Diagnostic::error(file, d.message)),
            _ => None,
        })
        .collect()
}

/// Encodes live diagnostics for on-disk storage, shared by [`write_entry`]
/// and [`write_skeleton_entry`].
fn cached_diagnostics(diagnostics: &[Diagnostic]) -> Vec<CachedDiagnostic> {
    diagnostics
        .iter()
        .map(|d| CachedDiagnostic {
            severity: if d.is_error() { "error" } else { "warning" }.to_string(),
            message: d.message.clone(),
            line: d.line,
        })
        .collect()
}

/// Decode one cache entry into a [`FrontendOutput`] attributed to `file`.
/// Returns `None` for anything that doesn't fully validate -- malformed
/// JSON, HIR that no longer passes semantic checks, or an unrecognized
/// diagnostic severity -- so the caller can treat it as a plain miss.
fn decode_entry(text: &str, file: &str) -> Option<FrontendOutput> {
    let entry: CacheEntry = serde_json::from_str(text).ok()?;
    let hir_text = serde_json::to_string(&entry.hir).ok()?;
    let hir = hir::parse_module(&hir_text).ok()?;
    let diagnostics = decode_cached_diagnostics(entry.diagnostics, file)?;

    Some(FrontendOutput {
        hir,
        diagnostics,
        usage: None,
    })
}

/// On-disk representation of one cached [`SkeletonOutput`] -- same shape
/// and rationale as [`CacheEntry`], just keyed on `skeleton` instead of
/// `hir`. There is no equivalent to `hir::parse_module`'s semantic
/// validation for a lone skeleton (cross-module linkage needs every
/// file's skeleton at once, and is re-checked by the pipeline regardless
/// of whether any given skeleton was a cache hit), so a read only
/// re-validates the shape via `serde`'s `deny_unknown_fields`.
#[derive(Serialize, Deserialize)]
struct SkeletonCacheEntry {
    skeleton: serde_json::Value,
    diagnostics: Vec<CachedDiagnostic>,
}

/// Decode one skeleton cache entry into a [`SkeletonOutput`] attributed to
/// `file`. Returns `None` for anything that doesn't fully validate --
/// mirrors [`decode_entry`] exactly, differing only in the target type.
fn decode_skeleton_entry(text: &str, file: &str) -> Option<SkeletonOutput> {
    let entry: SkeletonCacheEntry = serde_json::from_str(text).ok()?;
    let skeleton: ModuleSkeleton = serde_json::from_value(entry.skeleton).ok()?;
    let diagnostics = decode_cached_diagnostics(entry.diagnostics, file)?;

    Some(SkeletonOutput {
        skeleton,
        diagnostics,
        usage: None,
    })
}

/// Atomically writes `text` to `path` via a same-directory tempfile +
/// rename, refusing to follow a symlink at either `path` or its parent
/// directory -- shared by [`write_entry`] and [`write_skeleton_entry`],
/// which differ only in how `text` is produced.
fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));

    if let Ok(meta) = std::fs::symlink_metadata(parent)
        && meta.is_symlink()
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "cache directory is a symlink",
        ));
    }
    std::fs::create_dir_all(parent)?;

    if let Ok(meta) = std::fs::symlink_metadata(path)
        && meta.is_symlink()
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "cache entry path is a symlink",
        ));
    }

    use std::io::Write;
    let mut temp = tempfile::Builder::new()
        .prefix("entry-")
        .suffix(".tmp")
        .tempfile_in(parent)?;

    temp.write_all(text.as_bytes())?;
    temp.flush()?;

    temp.persist(path).map_err(|e| e.error)?;

    Ok(())
}

fn write_skeleton_entry(path: &Path, output: &SkeletonOutput) -> std::io::Result<()> {
    let skeleton =
        serde_json::to_value(&output.skeleton).map_err(|e| std::io::Error::other(e.to_string()))?;
    let diagnostics = cached_diagnostics(&output.diagnostics);
    let text = serde_json::to_string(&SkeletonCacheEntry {
        skeleton,
        diagnostics,
    })
    .map_err(|e| std::io::Error::other(e.to_string()))?;
    write_atomic(path, &text)
}

fn write_entry(path: &Path, output: &FrontendOutput) -> std::io::Result<()> {
    let hir =
        serde_json::to_value(&output.hir).map_err(|e| std::io::Error::other(e.to_string()))?;
    let diagnostics = cached_diagnostics(&output.diagnostics);
    let text = serde_json::to_string(&CacheEntry { hir, diagnostics })
        .map_err(|e| std::io::Error::other(e.to_string()))?;
    write_atomic(path, &text)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::frontend::TokenUsage;

    const TEST_PROMPT: &str = "test system prompt";

    fn hello_world_module() -> hir::Module {
        let json = std::fs::read_to_string("tests/fixtures/hello_world.nir")
            .expect("fixture should exist");
        hir::parse_module(&json).expect("fixture should validate")
    }

    #[derive(Default)]
    struct Calls(AtomicUsize);

    impl Calls {
        fn get(&self) -> usize {
            self.0.load(Ordering::SeqCst)
        }
    }

    /// A [`Frontend`] that counts calls via a shared `Arc<Calls>` (so
    /// the test keeps a handle to the counter after moving the frontend
    /// into a `CachingFrontend`), and returns a fixed, configurable result.
    struct CountingFrontend {
        calls: Arc<Calls>,
        hir: Option<hir::Module>,
        diagnostics: Vec<Diagnostic>,
        usage: Option<TokenUsage>,
    }

    impl CountingFrontend {
        fn succeeding(calls: Arc<Calls>, hir: hir::Module) -> Self {
            Self {
                calls,
                hir: Some(hir),
                diagnostics: Vec::new(),
                usage: None,
            }
        }

        fn succeeding_with_diagnostics(
            calls: Arc<Calls>,
            hir: hir::Module,
            diagnostics: Vec<Diagnostic>,
        ) -> Self {
            Self {
                calls,
                hir: Some(hir),
                diagnostics,
                usage: None,
            }
        }

        fn succeeding_with_usage(calls: Arc<Calls>, hir: hir::Module, usage: TokenUsage) -> Self {
            Self {
                calls,
                hir: Some(hir),
                diagnostics: Vec::new(),
                usage: Some(usage),
            }
        }

        fn always_failing(calls: Arc<Calls>) -> Self {
            Self {
                calls,
                hir: None,
                diagnostics: Vec::new(),
                usage: None,
            }
        }
    }

    impl Frontend for CountingFrontend {
        fn compile_to_skeleton(
            &self,
            _source: &str,
            file: &str,
            _other_skeletons: &[ModuleSkeleton],
        ) -> Result<SkeletonOutput, FrontendError> {
            // Shares `calls` with `compile_to_hir` -- no existing test
            // calls `compile_to_skeleton`, so this doesn't change any
            // existing assertion; new Task 54 tests rely on it counting
            // Pass 1 calls specifically.
            self.calls.0.fetch_add(1, Ordering::SeqCst);
            match &self.hir {
                Some(hir) => Ok(SkeletonOutput {
                    skeleton: hir.to_skeleton(),
                    diagnostics: self.diagnostics.clone(),
                    usage: self.usage,
                }),
                None => Err(FrontendError::Failed(format!("{file}: always fails"))),
            }
        }

        fn compile_to_hir(
            &self,
            _source: &str,
            file: &str,
            _other_skeletons: &[ModuleSkeleton],
        ) -> Result<FrontendOutput, FrontendError> {
            self.calls.0.fetch_add(1, Ordering::SeqCst);
            match &self.hir {
                Some(hir) => Ok(FrontendOutput {
                    hir: hir.clone(),
                    diagnostics: self.diagnostics.clone(),
                    usage: self.usage,
                }),
                None => Err(FrontendError::Failed(format!("{file}: always fails"))),
            }
        }

        // No test in this module exercises repair -- these delegate
        // straight to the non-repair method, same as the mirrored provider
        // convention's plain success path.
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

    /// A fresh, never-shared-between-tests temp directory -- removed at
    /// the end of every test via a `Drop` guard so a failing assertion
    /// doesn't leak state into a later run.
    struct ScratchCacheDir(PathBuf);

    impl ScratchCacheDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("naturalc-cache-test-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            Self(dir)
        }
    }

    impl Drop for ScratchCacheDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_second_compile_of_the_same_source_is_a_cache_hit() {
        let dir = ScratchCacheDir::new("hit");
        let calls = Arc::new(Calls::default());
        let cached = CachingFrontend::new(
            CountingFrontend::succeeding(calls.clone(), hello_world_module()),
            &dir.0,
            false,
            TEST_PROMPT.to_string(),
        );

        cached
            .compile_to_hir("some source", "main.txt", &[])
            .expect("first call should succeed");
        assert_eq!(cached.outcome_for("main.txt"), Some(CacheOutcome::Miss));
        cached.commit("main.txt");

        cached
            .compile_to_hir("some source", "main.txt", &[])
            .expect("second call should succeed");
        assert_eq!(cached.outcome_for("main.txt"), Some(CacheOutcome::Hit));

        assert_eq!(
            calls.get(),
            1,
            "the inner frontend should only be called once"
        );
    }

    #[test]
    fn a_successfully_repaired_output_is_cached_and_replayed_as_a_hit() {
        // Simulates pipeline.rs's repair loop by driving `compile_to_hir`
        // then `repair_hir` directly: a successful repair should be
        // indistinguishable on disk from a first-try success, cached under
        // the *original* source's entry_path.
        let dir = ScratchCacheDir::new("repaired-then-hit");
        let inner = crate::frontend::MockFrontend::invalid_then_repaired(
            "not valid json",
            hello_world_module(),
        );
        let cached = CachingFrontend::new(inner, &dir.0, false, TEST_PROMPT.to_string());

        let err = cached
            .compile_to_hir("some source", "main.txt", &[])
            .expect_err("first call is configured to return an invalid reply");
        assert!(matches!(err, FrontendError::InvalidHir { .. }));

        let repaired = cached
            .repair_hir(
                "some source",
                "main.txt",
                &[],
                "not valid json",
                &["bad reply".to_string()],
            )
            .expect("repair should succeed");
        assert_eq!(repaired.hir.name, "main");
        cached.commit("main.txt");

        let second = cached
            .compile_to_hir("some source", "main.txt", &[])
            .expect("second call should hit the cache with the repaired output");
        assert_eq!(
            cached.outcome_for("main.txt"),
            Some(CacheOutcome::Hit),
            "a repaired-then-committed output should be a cache hit on the next identical-source compile"
        );
        assert_eq!(second.hir.name, "main");
    }

    #[test]
    fn a_response_that_is_never_committed_is_not_cached() {
        // Simulates the real bug this staged-write design fixes: a
        // response that later fails lowering/clang must never poison the
        // cache -- the next run should call the inner frontend again, not
        // replay the same broken response forever.
        let dir = ScratchCacheDir::new("never-committed");
        let calls = Arc::new(Calls::default());
        let cached = CachingFrontend::new(
            CountingFrontend::succeeding(calls.clone(), hello_world_module()),
            &dir.0,
            false,
            TEST_PROMPT.to_string(),
        );

        cached
            .compile_to_hir("some source", "main.txt", &[])
            .expect("first call should succeed");
        assert_eq!(cached.outcome_for("main.txt"), Some(CacheOutcome::Miss));
        // No `commit` call -- the pipeline never reached one, as if
        // lowering or clang had failed downstream.

        let path = cached.entry_path("some source", TEST_PROMPT, &[]);
        assert!(
            !path.exists(),
            "an uncommitted response should never be written to disk"
        );

        cached
            .compile_to_hir("some source", "main.txt", &[])
            .expect("second call should succeed");
        assert_eq!(
            cached.outcome_for("main.txt"),
            Some(CacheOutcome::Miss),
            "without a commit, the second call must call the inner frontend again, not replay a cached miss"
        );
        assert_eq!(calls.get(), 2);
    }

    #[test]
    fn cache_outcome_is_reachable_through_a_dyn_frontend_reference() {
        // This is the exact path main.rs's -v reporting uses: it only ever
        // holds a &dyn Frontend, never the concrete CachingFrontend type.
        let dir = ScratchCacheDir::new("dyn-dispatch");
        let calls = Arc::new(Calls::default());
        let cached = CachingFrontend::new(
            CountingFrontend::succeeding(calls, hello_world_module()),
            &dir.0,
            false,
            TEST_PROMPT.to_string(),
        );
        let as_dyn: &dyn Frontend = &cached;

        as_dyn
            .compile_to_hir("some source", "main.txt", &[])
            .expect("first call should succeed");
        assert_eq!(as_dyn.cache_outcome("main.txt"), Some(CacheOutcome::Miss));
        as_dyn.commit("main.txt");

        as_dyn
            .compile_to_hir("some source", "main.txt", &[])
            .expect("second call should succeed");
        assert_eq!(as_dyn.cache_outcome("main.txt"), Some(CacheOutcome::Hit));
    }

    #[test]
    fn a_prompt_change_invalidates_the_cache() {
        let dir = ScratchCacheDir::new("prompt-change");
        let calls = Arc::new(Calls::default());

        let cached_v1 = CachingFrontend::with_prompt(
            CountingFrontend::succeeding(calls.clone(), hello_world_module()),
            &dir.0,
            "prompt v1",
            false,
        );
        cached_v1
            .compile_to_hir("some source", "main.txt", &[])
            .expect("first call should succeed");
        assert_eq!(calls.get(), 1);

        let cached_v2 = CachingFrontend::with_prompt(
            CountingFrontend::succeeding(calls.clone(), hello_world_module()),
            &dir.0,
            "prompt v2",
            false,
        );
        cached_v2
            .compile_to_hir("some source", "main.txt", &[])
            .expect("second call should succeed");

        assert_eq!(
            calls.get(),
            2,
            "a different prompt should be a cache miss, not a hit"
        );
    }

    fn add_one_skeleton() -> ModuleSkeleton {
        ModuleSkeleton {
            name: "helpers".to_string(),
            exports: vec!["add_one".to_string()],
            imports: vec![],
            adts: vec![],
            functions: vec![crate::hir::FunctionSignature {
                name: "add_one".to_string(),
                params: vec![crate::hir::Param {
                    name: "x".to_string(),
                    ty: crate::hir::Ty::I64,
                }],
                ret_ty: crate::hir::Ty::I64,
                doc: String::new(),
            }],
            doc: String::new(),
        }
    }

    #[test]
    fn pass_1_skeleton_cache_key_depends_only_on_source_not_on_other_skeletons() {
        // Pass 1 has no `other_skeletons` parameter at all, but this proves
        // the *cache key* specifically ignores it -- i.e. two files with
        // identical source never miss each other's skeleton cache entry
        // just because they're compiled in a different multi-file context.
        let dir = ScratchCacheDir::new("skeleton-source-only");
        let calls = Arc::new(Calls::default());
        let cached = CachingFrontend::new(
            CountingFrontend::succeeding(calls.clone(), hello_world_module()),
            &dir.0,
            false,
            TEST_PROMPT.to_string(),
        );

        cached
            .compile_to_skeleton("some source", "a.txt", &[])
            .expect("first call should succeed");
        assert_eq!(calls.get(), 1);
        cached.commit("a.txt");

        cached
            .compile_to_skeleton("some source", "b.txt", &[])
            .expect("second call (different file, same source) should hit the cache");
        assert_eq!(
            calls.get(),
            1,
            "identical source should be a skeleton cache hit regardless of which file it's attributed to"
        );
    }

    #[test]
    fn pass_2_cache_key_changes_when_other_skeletons_changes_with_source_held_identical() {
        let dir = ScratchCacheDir::new("body-other-skeletons");
        let calls = Arc::new(Calls::default());
        let cached = CachingFrontend::new(
            CountingFrontend::succeeding(calls.clone(), hello_world_module()),
            &dir.0,
            false,
            TEST_PROMPT.to_string(),
        );

        cached
            .compile_to_hir("some source", "main.txt", &[])
            .expect("first call should succeed");
        assert_eq!(calls.get(), 1);
        cached.commit("main.txt");

        cached
            .compile_to_hir("some source", "main.txt", &[])
            .expect("second call, same empty other_skeletons, should hit the cache");
        assert_eq!(
            calls.get(),
            1,
            "identical other_skeletons should be a cache hit"
        );

        let other_skeletons = vec![add_one_skeleton()];
        cached
            .compile_to_hir("some source", "main.txt", &other_skeletons)
            .expect("third call should succeed");
        assert_eq!(
            calls.get(),
            2,
            "a changed other_skeletons, even with identical source, must be a cache miss -- \
             compiling this file alongside a different other file invalidates its body cache"
        );
    }

    #[test]
    fn two_different_inner_frontends_sharing_a_cache_dir_reuse_each_others_entries() {
        let dir = ScratchCacheDir::new("provider-agnostic");
        let calls_a = Arc::new(Calls::default());
        let calls_b = Arc::new(Calls::default());

        let frontend_a = CachingFrontend::new(
            CountingFrontend::succeeding(calls_a.clone(), hello_world_module()),
            &dir.0,
            false,
            TEST_PROMPT.to_string(),
        );
        frontend_a
            .compile_to_hir("some source", "main.txt", &[])
            .expect("first provider should succeed");
        frontend_a.commit("main.txt");

        let frontend_b = CachingFrontend::new(
            CountingFrontend::succeeding(calls_b.clone(), hello_world_module()),
            &dir.0,
            false,
            TEST_PROMPT.to_string(),
        );
        frontend_b
            .compile_to_hir("some source", "main.txt", &[])
            .expect("second provider should succeed");

        assert_eq!(calls_a.get(), 1);
        assert_eq!(
            calls_b.get(),
            0,
            "the second frontend should reuse the first's cache entry, never calling its own inner frontend"
        );
    }

    #[test]
    fn a_corrupt_cache_entry_is_treated_as_a_miss_not_an_error() {
        let dir = ScratchCacheDir::new("corrupt");
        let calls = Arc::new(Calls::default());
        let cached = CachingFrontend::new(
            CountingFrontend::succeeding(calls.clone(), hello_world_module()),
            &dir.0,
            false,
            TEST_PROMPT.to_string(),
        );

        let path = cached.entry_path("some source", TEST_PROMPT, &[]);
        std::fs::create_dir_all(&dir.0).expect("scratch dir should be creatable");
        std::fs::write(&path, b"not valid json at all").expect("should write the corrupt entry");

        let result = cached.compile_to_hir("some source", "main.txt", &[]);
        assert!(
            result.is_ok(),
            "a corrupt entry should fall back to the inner frontend, not error: {result:?}"
        );
        assert_eq!(
            calls.get(),
            1,
            "the corrupt entry should be treated as a miss"
        );
        assert_eq!(cached.outcome_for("main.txt"), Some(CacheOutcome::Miss));
    }

    #[test]
    fn a_frontend_failure_is_never_cached() {
        let dir = ScratchCacheDir::new("failure-not-cached");
        let calls = Arc::new(Calls::default());
        let cached = CachingFrontend::new(
            CountingFrontend::always_failing(calls.clone()),
            &dir.0,
            false,
            TEST_PROMPT.to_string(),
        );

        let result = cached.compile_to_hir("some source", "main.txt", &[]);
        assert!(result.is_err());

        let path = cached.entry_path("some source", TEST_PROMPT, &[]);
        assert!(
            !path.exists(),
            "a frontend failure should never be written to the cache"
        );
    }

    #[test]
    fn an_output_with_error_diagnostics_is_still_cached() {
        let dir = ScratchCacheDir::new("error-diagnostics-cached");
        let calls = Arc::new(Calls::default());
        let inner = CountingFrontend::succeeding_with_diagnostics(
            calls.clone(),
            hello_world_module(),
            vec![Diagnostic::error("main.txt", "incomprehensible input")],
        );
        let cached = CachingFrontend::new(inner, &dir.0, false, TEST_PROMPT.to_string());

        cached
            .compile_to_hir("some source", "main.txt", &[])
            .expect("an error diagnostic doesn't fail the call itself");
        cached.commit("main.txt");
        cached
            .compile_to_hir("some source", "main.txt", &[])
            .expect("second call should hit the cache");

        assert_eq!(
            calls.get(),
            1,
            "error-diagnostic output should still be cached"
        );
    }

    #[test]
    fn diagnostics_round_trip_re_attributed_to_the_current_file() {
        let dir = ScratchCacheDir::new("diagnostics-roundtrip");
        let calls = Arc::new(Calls::default());
        let inner = CountingFrontend::succeeding_with_diagnostics(
            calls.clone(),
            hello_world_module(),
            vec![Diagnostic::warning("irrelevant.txt", "assumed defaults")],
        );
        let cached = CachingFrontend::new(inner, &dir.0, false, TEST_PROMPT.to_string());

        cached
            .compile_to_hir("some source", "main.txt", &[])
            .expect("first call should succeed");
        cached.commit("main.txt");
        let second = cached
            .compile_to_hir("some source", "main.txt", &[])
            .expect("second call should hit the cache");

        assert_eq!(second.diagnostics.len(), 1);
        assert!(!second.diagnostics[0].is_error());
        assert_eq!(second.diagnostics[0].message, "assumed defaults");
        assert_eq!(
            second.diagnostics[0].file, "main.txt",
            "cached diagnostics should be re-attributed to the file being compiled now"
        );
    }

    #[test]
    fn a_diagnostics_line_number_round_trips_through_the_cache() {
        let dir = ScratchCacheDir::new("diagnostics-line-roundtrip");
        let calls = Arc::new(Calls::default());
        let inner = CountingFrontend::succeeding_with_diagnostics(
            calls.clone(),
            hello_world_module(),
            vec![Diagnostic::warning_with_line(
                "irrelevant.txt",
                5,
                "assumed defaults",
            )],
        );
        let cached = CachingFrontend::new(inner, &dir.0, false, TEST_PROMPT.to_string());

        cached
            .compile_to_hir("some source", "main.txt", &[])
            .expect("first call should succeed");
        cached.commit("main.txt");
        let second = cached
            .compile_to_hir("some source", "main.txt", &[])
            .expect("second call should hit the cache");

        assert_eq!(second.diagnostics[0].line, Some(5));
    }

    #[test]
    fn a_cache_entry_written_before_the_line_field_existed_still_reads_back() {
        // Simulates an on-disk entry from before CachedDiagnostic had a
        // `line` field -- must still parse, with line: None, not be
        // treated as corrupt.
        let dir = ScratchCacheDir::new("pre-line-field-entry");
        let calls = Arc::new(Calls::default());
        let cached = CachingFrontend::new(
            CountingFrontend::succeeding(calls.clone(), hello_world_module()),
            &dir.0,
            false,
            TEST_PROMPT.to_string(),
        );

        let path = cached.entry_path("some source", TEST_PROMPT, &[]);
        std::fs::create_dir_all(&dir.0).expect("scratch dir should be creatable");
        let old_shape_entry = serde_json::json!({
            "hir": serde_json::to_value(hello_world_module()).unwrap(),
            "diagnostics": [{"severity": "warning", "message": "assumed defaults"}],
        });
        std::fs::write(&path, old_shape_entry.to_string())
            .expect("should write the old-shape entry");

        let output = cached
            .compile_to_hir("some source", "main.txt", &[])
            .expect("an old-shape entry (no line field) should still parse as a hit");
        assert_eq!(cached.outcome_for("main.txt"), Some(CacheOutcome::Hit));
        assert_eq!(
            calls.get(),
            0,
            "a valid old-shape entry should not fall back to the inner frontend"
        );
        assert_eq!(output.diagnostics[0].line, None);
    }

    #[test]
    fn a_cache_hit_reports_no_token_usage() {
        let dir = ScratchCacheDir::new("usage-not-cached");
        let calls = Arc::new(Calls::default());
        let inner = CountingFrontend::succeeding_with_usage(
            calls.clone(),
            hello_world_module(),
            TokenUsage {
                input_tokens: 100,
                output_tokens: 50,
                cached_input_tokens: 0,
            },
        );
        let cached = CachingFrontend::new(inner, &dir.0, false, TEST_PROMPT.to_string());

        let first = cached
            .compile_to_hir("some source", "main.txt", &[])
            .expect("first call should succeed");
        assert_eq!(
            first.usage,
            Some(TokenUsage {
                input_tokens: 100,
                output_tokens: 50,
                cached_input_tokens: 0,
            })
        );
        cached.commit("main.txt");

        let second = cached
            .compile_to_hir("some source", "main.txt", &[])
            .expect("second call should hit the cache");
        assert_eq!(
            second.usage, None,
            "a cache hit spends no tokens, so usage should be None"
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlink_cache_directory_is_rejected() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let cache_dir = temp.path().join("cache");
        let target_dir = temp.path().join("target");
        std::fs::create_dir(&target_dir).unwrap();
        symlink(&target_dir, &cache_dir).unwrap();

        let output = FrontendOutput {
            hir: hello_world_module(),
            diagnostics: Vec::new(),
            usage: None,
        };

        let path = cache_dir.join("0000000000000000.json");
        let err = write_entry(&path, &output).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        assert!(err.to_string().contains("cache directory is a symlink"));
    }

    #[cfg(unix)]
    #[test]
    fn symlink_destination_path_is_rejected() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let cache_dir = temp.path().join("cache");
        std::fs::create_dir(&cache_dir).unwrap();

        let target_file = temp.path().join("target.json");
        std::fs::write(&target_file, "{}").unwrap();

        let path = cache_dir.join("0000000000000000.json");
        symlink(&target_file, &path).unwrap();

        let output = FrontendOutput {
            hir: hello_world_module(),
            diagnostics: Vec::new(),
            usage: None,
        };

        let err = write_entry(&path, &output).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        assert!(err.to_string().contains("cache entry path is a symlink"));
    }
}
