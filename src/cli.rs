//! Command-line argument definitions for naturalc.

use std::path::PathBuf;

use clap::{Parser, ValueEnum};

use crate::frontend::{Effort, Provider};

/// Compile natural language to native machine code.
#[derive(Parser)]
#[command(
    name = "naturalc",
    version,
    about = "Compile natural language to native machine code"
)]
pub struct Args {
    /// Input files to compile (each file is one module). Not required when
    /// `--list-models` is passed.
    #[arg(required_unless_present = "list_models")]
    pub inputs: Vec<PathBuf>,

    /// Output path: the executable (default `a.out`). With `-c` or
    /// `--emit=llvm` it names the single output file instead.
    #[arg(short = 'o', long = "output")]
    pub output: Option<PathBuf>,

    /// Compile to object file(s); do not link
    #[arg(short = 'c')]
    pub compile_only: bool,

    /// Emit an intermediate representation instead of producing a binary
    #[arg(long = "emit", value_enum)]
    pub emit: Option<EmitKind>,

    /// Optimization level (0-3)
    #[arg(short = 'O', default_value = "0", value_parser = clap::value_parser!(u8).range(0..=3))]
    pub opt_level: u8,

    /// Which LLM provider to use. If omitted, auto-detected from whichever
    /// provider's API key environment variable is set.
    #[arg(short = 'p', long = "provider", value_enum)]
    pub provider: Option<Provider>,

    /// API key for the selected provider. Overrides the provider's usual
    /// environment variable (e.g. ANTHROPIC_API_KEY). Prefer the
    /// environment variable when possible -- a key passed here is visible
    /// to other processes via the command line / process list.
    #[arg(long = "api-key")]
    pub api_key: Option<String>,

    /// Model name to use with the selected provider. Overrides the
    /// provider's usual model environment variable (e.g. CLAUDE_MODEL,
    /// GEMINI_MODEL, OPENAI_MODEL), which in turn overrides that provider's
    /// hardcoded default. Also accepts a "<provider>/<name>" prefix (e.g.
    /// "gemini/gemini-3-flash-preview") to set both `-p`/`--provider` and
    /// the model name in one flag.
    #[arg(short = 'm', long = "model")]
    pub model: Option<String>,

    /// Print known model(s) per provider (or the selected `--provider`) and
    /// exit. Needs no API key and no <INPUTS>.
    #[arg(long = "list-models")]
    pub list_models: bool,

    /// Reasoning/thinking effort level, threaded into the selected
    /// provider's request. Omitting this flag sends no effort-related field
    /// at all, preserving each provider's own default behavior.
    #[arg(long = "effort", value_enum)]
    pub effort: Option<Effort>,

    /// Bypass HIR caching for this invocation: always call the live
    /// frontend, and never read or write `.naturalc/cache/`.
    #[arg(long = "no-cache")]
    pub no_cache: bool,

    /// Print pipeline stage timings and token usage
    #[arg(short = 'v', long = "verbose")]
    pub verbose: bool,

    /// Native library to link (clang `-l` semantics, e.g. `-l curl`
    /// links `libcurl`). Pure passthrough to the underlying `clang`
    /// invocation -- naturalc performs no verification that the named
    /// library actually provides whatever `extern` symbols a module
    /// declares (SPEC.md "Native Primitives, Part 5"). Repeatable.
    #[arg(short = 'l', long = "link-lib")]
    pub link_libs: Vec<String>,

    /// Native library search path (clang `-L` semantics). Pure
    /// passthrough, same as `-l`. Repeatable.
    #[arg(short = 'L', long = "link-search")]
    pub link_search_dirs: Vec<PathBuf>,

    /// Search path for resolving a compile-input filename that isn't
    /// found as given (generic path search, same semantics as a C
    /// compiler's header search path -- not discovery-by-import-name,
    /// no assumed file pairing, no bundling format; SPEC.md "Native
    /// Primitives, Part 5" -- naturalc is not a build system).
    /// Repeatable.
    #[arg(short = 'I', long = "include")]
    pub include_dirs: Vec<PathBuf>,
}

impl std::fmt::Debug for Args {
    /// Hand-written so `--api-key` is never printed verbatim (e.g. under
    /// `-v`, which logs `{args:?}`) -- only whether it was set.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Args")
            .field("inputs", &self.inputs)
            .field("output", &self.output)
            .field("compile_only", &self.compile_only)
            .field("emit", &self.emit)
            .field("opt_level", &self.opt_level)
            .field("provider", &self.provider)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("model", &self.model)
            .field("list_models", &self.list_models)
            .field("effort", &self.effort)
            .field("no_cache", &self.no_cache)
            .field("verbose", &self.verbose)
            .finish()
    }
}

/// Intermediate representation that `--emit` can dump instead of linking.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum EmitKind {
    /// The JSON high-level IR produced by the front end.
    Hir,
    /// The generated LLVM IR text.
    Llvm,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Args {
        let mut full = vec!["naturalc"];
        full.extend_from_slice(args);
        Args::try_parse_from(full).expect("expected args to parse successfully")
    }

    #[test]
    fn defaults_are_applied() {
        let args = parse(&["input.txt"]);
        assert_eq!(args.inputs, vec![PathBuf::from("input.txt")]);
        assert_eq!(args.output, None);
        assert!(!args.compile_only);
        assert_eq!(args.emit, None);
        assert_eq!(args.opt_level, 0);
        assert_eq!(args.provider, None);
        assert_eq!(args.api_key, None);
        assert_eq!(args.model, None);
        assert!(!args.list_models);
        assert!(!args.no_cache);
        assert!(!args.verbose);
        assert_eq!(args.effort, None);
        assert!(args.link_libs.is_empty());
        assert!(args.link_search_dirs.is_empty());
        assert!(args.include_dirs.is_empty());
    }

    #[test]
    fn repeated_link_lib_flags_parse_in_order() {
        let args = parse(&["input.txt", "-l", "foo", "-l", "bar"]);
        assert_eq!(args.link_libs, vec!["foo".to_string(), "bar".to_string()]);
    }

    #[test]
    fn repeated_link_search_dir_flags_parse_in_order() {
        let args = parse(&["input.txt", "-L", "dir1", "-L", "dir2"]);
        assert_eq!(
            args.link_search_dirs,
            vec![PathBuf::from("dir1"), PathBuf::from("dir2")]
        );
    }

    #[test]
    fn repeated_include_dir_flags_parse_in_order() {
        let args = parse(&["input.txt", "-I", "dir1", "-I", "dir2"]);
        assert_eq!(
            args.include_dirs,
            vec![PathBuf::from("dir1"), PathBuf::from("dir2")]
        );
    }

    #[test]
    fn api_key_flag_is_parsed() {
        let args = parse(&["input.txt", "--api-key=sk-test-123"]);
        assert_eq!(args.api_key, Some("sk-test-123".to_string()));
    }

    #[test]
    fn model_flag_is_parsed() {
        let args = parse(&["input.txt", "--model=gemini-2.5-flash"]);
        assert_eq!(args.model, Some("gemini-2.5-flash".to_string()));
    }

    #[test]
    fn short_model_and_provider_flags_are_parsed() {
        let args = parse(&["input.txt", "-m", "gemini-2.5-flash", "-p", "gemini"]);
        assert_eq!(args.model, Some("gemini-2.5-flash".to_string()));
        assert_eq!(args.provider, Some(Provider::Gemini));
    }

    #[test]
    fn no_cache_flag_is_recognized() {
        let args = parse(&["input.txt", "--no-cache"]);
        assert!(args.no_cache);
    }

    #[test]
    fn debug_output_never_contains_the_raw_api_key() {
        let args = parse(&["input.txt", "--api-key=sk-super-secret-value"]);
        let debug = format!("{args:?}");
        assert!(!debug.contains("sk-super-secret-value"));
        assert!(debug.contains("redacted"));
    }

    #[test]
    fn provider_flag_is_parsed() {
        assert_eq!(
            parse(&["input.txt", "--provider=claude"]).provider,
            Some(Provider::Claude)
        );
        assert_eq!(
            parse(&["input.txt", "--provider=openai"]).provider,
            Some(Provider::OpenAI)
        );
        assert_eq!(
            parse(&["input.txt", "--provider=gemini"]).provider,
            Some(Provider::Gemini)
        );
        assert_eq!(
            parse(&["input.txt", "--provider=xai"]).provider,
            Some(Provider::XAI)
        );
        assert_eq!(
            parse(&["input.txt", "--provider=mistral"]).provider,
            Some(Provider::Mistral)
        );
    }

    #[test]
    fn invalid_provider_value_is_rejected() {
        let full = ["naturalc", "input.txt", "--provider=llama"];
        assert!(Args::try_parse_from(full).is_err());
    }

    #[test]
    fn accepts_multiple_input_files() {
        let args = parse(&["a.txt", "b.txt"]);
        assert_eq!(
            args.inputs,
            vec![PathBuf::from("a.txt"), PathBuf::from("b.txt")]
        );
    }

    #[test]
    fn short_output_flag_sets_output_path() {
        let args = parse(&["input.txt", "-o", "main"]);
        assert_eq!(args.output, Some(PathBuf::from("main")));
    }

    #[test]
    fn compile_only_flag_is_recognized() {
        let args = parse(&["input.txt", "-c"]);
        assert!(args.compile_only);
    }

    #[test]
    fn emit_hir_is_parsed() {
        let args = parse(&["input.txt", "--emit=hir"]);
        assert_eq!(args.emit, Some(EmitKind::Hir));
    }

    #[test]
    fn emit_llvm_is_parsed() {
        let args = parse(&["input.txt", "--emit=llvm"]);
        assert_eq!(args.emit, Some(EmitKind::Llvm));
    }

    #[test]
    fn invalid_emit_value_is_rejected() {
        let full = ["naturalc", "input.txt", "--emit=asm"];
        assert!(Args::try_parse_from(full).is_err());
    }

    #[test]
    fn attached_optimization_level_is_parsed() {
        let args = parse(&["input.txt", "-O2"]);
        assert_eq!(args.opt_level, 2);
    }

    #[test]
    fn optimization_level_out_of_range_is_rejected() {
        assert!(Args::try_parse_from(["naturalc", "input.txt", "-O9"]).is_err());
    }

    #[test]
    fn verbose_flag_is_recognized() {
        let args = parse(&["input.txt", "-v"]);
        assert!(args.verbose);
    }

    #[test]
    fn missing_input_file_is_rejected() {
        assert!(Args::try_parse_from(["naturalc"]).is_err());
    }

    #[test]
    fn list_models_flag_is_parsed_and_needs_no_input_file() {
        let args = Args::try_parse_from(["naturalc", "--list-models"])
            .expect("should parse without <INPUT>");
        assert!(args.list_models);
        assert!(args.inputs.is_empty());
    }

    #[test]
    fn effort_flag_is_parsed() {
        assert_eq!(
            parse(&["input.txt", "--effort=low"]).effort,
            Some(Effort::Low)
        );
        assert_eq!(
            parse(&["input.txt", "--effort=medium"]).effort,
            Some(Effort::Medium)
        );
        assert_eq!(
            parse(&["input.txt", "--effort=high"]).effort,
            Some(Effort::High)
        );
    }

    #[test]
    fn invalid_effort_value_is_rejected() {
        let full = ["naturalc", "input.txt", "--effort=extreme"];
        assert!(Args::try_parse_from(full).is_err());
    }

    #[test]
    fn list_models_flag_composes_with_provider() {
        let args = Args::try_parse_from(["naturalc", "--list-models", "--provider=gemini"])
            .expect("should parse");
        assert!(args.list_models);
        assert_eq!(args.provider, Some(Provider::Gemini));
    }
}
