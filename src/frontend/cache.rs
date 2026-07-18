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

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{Frontend, FrontendError, FrontendOutput, SkeletonOutput, SYSTEM_PROMPT};
use crate::diag::Diagnostic;
use crate::hir;
use crate::hir::ModuleSkeleton;

/// Bumped whenever the on-disk entry format changes -- folded into the
/// cache key so a format change invalidates every existing entry instead of
/// misparsing it under the old shape.
const CACHE_FORMAT_VERSION: u32 = 1;

/// Whether the most recent `compile_to_hir` call for a given file was
/// served from the cache or required a live frontend call. Recorded per
/// file so `main.rs` can report it under `-v`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CacheOutcome {
    Hit,
    Miss,
}

/// Wraps `inner` so identical `(source, SYSTEM_PROMPT)` pairs are served
/// from `<cache_dir>/<hash>.json` instead of calling `inner` again.
pub struct CachingFrontend<F: Frontend> {
    inner: F,
    cache_dir: PathBuf,
    prompt: &'static str,
    verbose: bool,
    log: RefCell<HashMap<String, CacheOutcome>>,
    /// A cache-miss response staged in memory, keyed by `file`, not yet
    /// written to disk -- `compile_to_hir` populates this on a miss instead
    /// of writing immediately; [`Frontend::commit`] is what actually
    /// persists it, once the caller knows the response survived lowering
    /// *and* clang. A response that never gets `commit`ted (the pipeline
    /// fails downstream) is simply dropped, never touching disk.
    pending: RefCell<HashMap<String, (PathBuf, FrontendOutput)>>,
}

impl<F: Frontend> CachingFrontend<F> {
    /// `cache_dir` need not exist yet -- it's created on the first write.
    pub fn new(inner: F, cache_dir: impl Into<PathBuf>, verbose: bool) -> Self {
        Self::with_prompt(inner, cache_dir, SYSTEM_PROMPT, verbose)
    }

    /// Like [`Self::new`], but lets the cache-key prompt be overridden.
    /// Used by tests to simulate a `SYSTEM_PROMPT` edit without touching
    /// the real constant; production code always goes through [`Self::new`].
    fn with_prompt(
        inner: F,
        cache_dir: impl Into<PathBuf>,
        prompt: &'static str,
        verbose: bool,
    ) -> Self {
        Self {
            inner,
            cache_dir: cache_dir.into(),
            prompt,
            verbose,
            log: RefCell::new(HashMap::new()),
            pending: RefCell::new(HashMap::new()),
        }
    }

    /// The hit/miss outcome recorded for `file` by the most recent call to
    /// `compile_to_hir`, if any.
    pub fn outcome_for(&self, file: &str) -> Option<CacheOutcome> {
        self.log.borrow().get(file).copied()
    }

    fn entry_path(&self, source: &str, prompt: &str) -> PathBuf {
        self.cache_dir
            .join(format!("{:016x}.json", cache_key(source, prompt)))
    }

    fn record(&self, file: &str, outcome: CacheOutcome) {
        self.log.borrow_mut().insert(file.to_string(), outcome);
    }
}

impl<F: Frontend> Frontend for CachingFrontend<F> {
    /// No caching yet -- straight pass-through to `self.inner`. A second
    /// cache-key dimension covering both this method and `compile_to_hir`'s
    /// new `other_skeletons` parameter is Task 54's job (SPEC.md's
    /// "Agentic Frontend" section); this method exists here only to keep
    /// `CachingFrontend` compiling against the widened trait.
    fn compile_to_skeleton(&self, source: &str, file: &str) -> Result<SkeletonOutput, FrontendError> {
        self.inner.compile_to_skeleton(source, file)
    }

    fn compile_to_hir(
        &self,
        source: &str,
        file: &str,
        other_skeletons: &[ModuleSkeleton],
    ) -> Result<FrontendOutput, FrontendError> {
        let path = self.entry_path(source, self.prompt);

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
            .borrow_mut()
            .insert(file.to_string(), (path, output.clone()));
        Ok(output)
    }

    fn cache_outcome(&self, file: &str) -> Option<CacheOutcome> {
        self.outcome_for(file)
    }

    fn commit(&self, file: &str) {
        if let Some((path, output)) = self.pending.borrow_mut().remove(file) {
            // Best-effort: a cache write failure (permissions, disk full)
            // must never fail the compile that just succeeded.
            if let Err(e) = write_entry(&path, &output)
                && self.verbose
            {
                eprintln!("naturalc: cache write failed for `{}`: {e}", path.display());
            }
        }
    }
}

fn cache_key(source: &str, prompt: &str) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    let mut hasher = DefaultHasher::new();
    CACHE_FORMAT_VERSION.hash(&mut hasher);
    source.hash(&mut hasher);
    prompt.hash(&mut hasher);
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

/// Decode one cache entry into a [`FrontendOutput`] attributed to `file`.
/// Returns `None` for anything that doesn't fully validate -- malformed
/// JSON, HIR that no longer passes semantic checks, or an unrecognized
/// diagnostic severity -- so the caller can treat it as a plain miss.
fn decode_entry(text: &str, file: &str) -> Option<FrontendOutput> {
    let entry: CacheEntry = serde_json::from_str(text).ok()?;
    let hir_text = serde_json::to_string(&entry.hir).ok()?;
    let hir = hir::parse_module(&hir_text).ok()?;
    let diagnostics = entry
        .diagnostics
        .into_iter()
        .map(|d| match (d.severity.as_str(), d.line) {
            ("warning", Some(line)) => Some(Diagnostic::warning_with_line(file, line, d.message)),
            ("warning", None) => Some(Diagnostic::warning(file, d.message)),
            ("error", Some(line)) => Some(Diagnostic::error_with_line(file, line, d.message)),
            ("error", None) => Some(Diagnostic::error(file, d.message)),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;

    Some(FrontendOutput {
        hir,
        diagnostics,
        usage: None,
    })
}

fn write_entry(path: &Path, output: &FrontendOutput) -> std::io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));

    // Reject if parent is a symlink
    if let Ok(meta) = std::fs::symlink_metadata(parent)
        && meta.is_symlink()
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "cache directory is a symlink",
        ));
    }
    std::fs::create_dir_all(parent)?;

    // Reject if destination path is a symlink
    if let Ok(meta) = std::fs::symlink_metadata(path)
        && meta.is_symlink()
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "cache entry path is a symlink",
        ));
    }

    let hir =
        serde_json::to_value(&output.hir).map_err(|e| std::io::Error::other(e.to_string()))?;
    let diagnostics = output
        .diagnostics
        .iter()
        .map(|d| CachedDiagnostic {
            severity: if d.is_error() { "error" } else { "warning" }.to_string(),
            message: d.message.clone(),
            line: d.line,
        })
        .collect();
    let text = serde_json::to_string(&CacheEntry { hir, diagnostics })
        .map_err(|e| std::io::Error::other(e.to_string()))?;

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

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use super::*;
    use crate::frontend::TokenUsage;

    fn hello_world_module() -> hir::Module {
        let json = std::fs::read_to_string("tests/fixtures/hello_world.json")
            .expect("fixture should exist");
        hir::parse_module(&json).expect("fixture should validate")
    }

    /// A [`Frontend`] that counts calls via a shared `Rc<Cell<usize>>` (so
    /// the test keeps a handle to the counter after moving the frontend
    /// into a `CachingFrontend`), and returns a fixed, configurable result.
    struct CountingFrontend {
        calls: Rc<Cell<usize>>,
        hir: Option<hir::Module>,
        diagnostics: Vec<Diagnostic>,
        usage: Option<TokenUsage>,
    }

    impl CountingFrontend {
        fn succeeding(calls: Rc<Cell<usize>>, hir: hir::Module) -> Self {
            Self {
                calls,
                hir: Some(hir),
                diagnostics: Vec::new(),
                usage: None,
            }
        }

        fn succeeding_with_diagnostics(
            calls: Rc<Cell<usize>>,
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

        fn succeeding_with_usage(
            calls: Rc<Cell<usize>>,
            hir: hir::Module,
            usage: TokenUsage,
        ) -> Self {
            Self {
                calls,
                hir: Some(hir),
                diagnostics: Vec::new(),
                usage: Some(usage),
            }
        }

        fn always_failing(calls: Rc<Cell<usize>>) -> Self {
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
        ) -> Result<SkeletonOutput, FrontendError> {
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
            self.calls.set(self.calls.get() + 1);
            match &self.hir {
                Some(hir) => Ok(FrontendOutput {
                    hir: hir.clone(),
                    diagnostics: self.diagnostics.clone(),
                    usage: self.usage,
                }),
                None => Err(FrontendError::Failed(format!("{file}: always fails"))),
            }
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
        let calls = Rc::new(Cell::new(0));
        let cached = CachingFrontend::new(
            CountingFrontend::succeeding(calls.clone(), hello_world_module()),
            &dir.0,
            false,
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
    fn a_response_that_is_never_committed_is_not_cached() {
        // Simulates the real bug this staged-write design fixes: a
        // response that later fails lowering/clang must never poison the
        // cache -- the next run should call the inner frontend again, not
        // replay the same broken response forever.
        let dir = ScratchCacheDir::new("never-committed");
        let calls = Rc::new(Cell::new(0));
        let cached = CachingFrontend::new(
            CountingFrontend::succeeding(calls.clone(), hello_world_module()),
            &dir.0,
            false,
        );

        cached
            .compile_to_hir("some source", "main.txt", &[])
            .expect("first call should succeed");
        assert_eq!(cached.outcome_for("main.txt"), Some(CacheOutcome::Miss));
        // No `commit` call -- the pipeline never reached one, as if
        // lowering or clang had failed downstream.

        let path = cached.entry_path("some source", SYSTEM_PROMPT);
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
        let calls = Rc::new(Cell::new(0));
        let cached = CachingFrontend::new(
            CountingFrontend::succeeding(calls, hello_world_module()),
            &dir.0,
            false,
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
        let calls = Rc::new(Cell::new(0));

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

    #[test]
    fn two_different_inner_frontends_sharing_a_cache_dir_reuse_each_others_entries() {
        let dir = ScratchCacheDir::new("provider-agnostic");
        let calls_a = Rc::new(Cell::new(0));
        let calls_b = Rc::new(Cell::new(0));

        let frontend_a = CachingFrontend::new(
            CountingFrontend::succeeding(calls_a.clone(), hello_world_module()),
            &dir.0,
            false,
        );
        frontend_a
            .compile_to_hir("some source", "main.txt", &[])
            .expect("first provider should succeed");
        frontend_a.commit("main.txt");

        let frontend_b = CachingFrontend::new(
            CountingFrontend::succeeding(calls_b.clone(), hello_world_module()),
            &dir.0,
            false,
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
        let calls = Rc::new(Cell::new(0));
        let cached = CachingFrontend::new(
            CountingFrontend::succeeding(calls.clone(), hello_world_module()),
            &dir.0,
            false,
        );

        let path = cached.entry_path("some source", SYSTEM_PROMPT);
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
        let calls = Rc::new(Cell::new(0));
        let cached = CachingFrontend::new(
            CountingFrontend::always_failing(calls.clone()),
            &dir.0,
            false,
        );

        let result = cached.compile_to_hir("some source", "main.txt", &[]);
        assert!(result.is_err());

        let path = cached.entry_path("some source", SYSTEM_PROMPT);
        assert!(
            !path.exists(),
            "a frontend failure should never be written to the cache"
        );
    }

    #[test]
    fn an_output_with_error_diagnostics_is_still_cached() {
        let dir = ScratchCacheDir::new("error-diagnostics-cached");
        let calls = Rc::new(Cell::new(0));
        let inner = CountingFrontend::succeeding_with_diagnostics(
            calls.clone(),
            hello_world_module(),
            vec![Diagnostic::error("main.txt", "incomprehensible input")],
        );
        let cached = CachingFrontend::new(inner, &dir.0, false);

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
        let calls = Rc::new(Cell::new(0));
        let inner = CountingFrontend::succeeding_with_diagnostics(
            calls.clone(),
            hello_world_module(),
            vec![Diagnostic::warning("irrelevant.txt", "assumed defaults")],
        );
        let cached = CachingFrontend::new(inner, &dir.0, false);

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
        let calls = Rc::new(Cell::new(0));
        let inner = CountingFrontend::succeeding_with_diagnostics(
            calls.clone(),
            hello_world_module(),
            vec![Diagnostic::warning_with_line(
                "irrelevant.txt",
                5,
                "assumed defaults",
            )],
        );
        let cached = CachingFrontend::new(inner, &dir.0, false);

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
        let calls = Rc::new(Cell::new(0));
        let cached = CachingFrontend::new(
            CountingFrontend::succeeding(calls.clone(), hello_world_module()),
            &dir.0,
            false,
        );

        let path = cached.entry_path("some source", SYSTEM_PROMPT);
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
        let calls = Rc::new(Cell::new(0));
        let inner = CountingFrontend::succeeding_with_usage(
            calls.clone(),
            hello_world_module(),
            TokenUsage {
                input_tokens: 100,
                output_tokens: 50,
            },
        );
        let cached = CachingFrontend::new(inner, &dir.0, false);

        let first = cached
            .compile_to_hir("some source", "main.txt", &[])
            .expect("first call should succeed");
        assert_eq!(
            first.usage,
            Some(TokenUsage {
                input_tokens: 100,
                output_tokens: 50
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
