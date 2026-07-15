//! Crate-wide error type, threaded through the pipeline starting in Task 7.
#![allow(dead_code)]

use thiserror::Error;

/// Errors that can occur across the naturalc compilation pipeline.
#[derive(Debug, Error)]
pub enum CompileError {
    #[error("{0}")]
    Message(String),
}

/// Result alias used throughout the pipeline.
pub type Result<T> = std::result::Result<T, CompileError>;
