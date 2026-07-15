//! LLM front end: translates input source into the typed JSON HIR.
//!
//! [`Frontend`] is the seam between the deterministic pipeline
//! ([`crate::pipeline::compile`]) and whatever actually produces HIR --
//! [`MockFrontend`] here for tests, [`claude::ClaudeFrontend`] for the real
//! Claude API. Everything downstream of a `Frontend` (retry policy,
//! diagnostic gating, lowering, linking) is exercised identically for both.

pub mod claude;

pub use claude::ClaudeFrontend;

use std::cell::Cell;

use thiserror::Error;

use crate::diag::Diagnostic;
use crate::hir::Module;

/// The result of one frontend compilation attempt: the HIR it produced,
/// plus any diagnostics (warnings for ambiguous input, or errors for
/// logic problems / incomprehensible input) it wants surfaced to the user.
#[derive(Clone, Debug)]
pub struct FrontendOutput {
    pub hir: Module,
    pub diagnostics: Vec<Diagnostic>,
}

/// A frontend failed to produce any HIR at all for this attempt (as
/// opposed to producing HIR that then carries error diagnostics, which is
/// a normal, successful [`FrontendOutput`] handled by the pipeline's
/// diagnostic gating rather than this error type).
#[derive(Debug, Error)]
pub enum FrontendError {
    #[error("{0}")]
    Failed(String),
}

/// Translates program-shaped source text into HIR.
pub trait Frontend {
    fn compile_to_hir(&self, source: &str, file: &str) -> Result<FrontendOutput, FrontendError>;
}

/// A test-only frontend that returns a pre-programmed sequence of results:
/// the first `fail_until_call` calls fail, every call after that succeeds
/// with the same HIR and diagnostics. Used to exercise the pipeline's
/// retry policy and diagnostic handling without a live LLM.
pub struct MockFrontend {
    call_count: Cell<usize>,
    fail_until_call: usize,
    success_hir: Option<Module>,
    diagnostics: Vec<Diagnostic>,
}

impl MockFrontend {
    /// Every call succeeds with `hir` and no diagnostics.
    pub fn succeeding(hir: Module) -> Self {
        Self {
            call_count: Cell::new(0),
            fail_until_call: 0,
            success_hir: Some(hir),
            diagnostics: Vec::new(),
        }
    }

    /// Every call succeeds with `hir`, carrying the given diagnostics.
    pub fn succeeding_with_diagnostics(hir: Module, diagnostics: Vec<Diagnostic>) -> Self {
        Self {
            call_count: Cell::new(0),
            fail_until_call: 0,
            success_hir: Some(hir),
            diagnostics,
        }
    }

    /// The first `failures` calls return `Err`; every call after that
    /// succeeds with `hir`.
    pub fn failing_then_succeeding(failures: usize, hir: Module) -> Self {
        Self {
            call_count: Cell::new(0),
            fail_until_call: failures,
            success_hir: Some(hir),
            diagnostics: Vec::new(),
        }
    }

    /// Every call returns `Err`.
    pub fn always_failing() -> Self {
        Self {
            call_count: Cell::new(0),
            fail_until_call: usize::MAX,
            success_hir: None,
            diagnostics: Vec::new(),
        }
    }
}

impl Frontend for MockFrontend {
    fn compile_to_hir(&self, _source: &str, file: &str) -> Result<FrontendOutput, FrontendError> {
        let attempt = self.call_count.get() + 1;
        self.call_count.set(attempt);

        if attempt <= self.fail_until_call {
            return Err(FrontendError::Failed(format!(
                "{file}: mock frontend attempt {attempt} failed"
            )));
        }

        Ok(FrontendOutput {
            hir: self
                .success_hir
                .clone()
                .expect("MockFrontend configured to always fail should never reach this branch"),
            diagnostics: self.diagnostics.clone(),
        })
    }
}
