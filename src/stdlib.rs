//! The standard library (`lib/std/*.nir`), built into the binary so that
//! `naturalc hello.md` works from any directory. A library is added to a
//! compile only when an import would otherwise go unresolved, so passing your
//! own file (including a copy of one of these) always takes priority.

use std::sync::OnceLock;

use crate::hir::{self, Module, ModuleSkeleton};

/// `(file, JSON)`. The file name is what diagnostics show and what `-c` and
/// `--emit=llvm` name their outputs after.
const SOURCES: [(&str, &str); 4] = [
    ("naturalc_std_io.nir", include_str!("../lib/std/io.nir")),
    ("naturalc_std_math.nir", include_str!("../lib/std/math.nir")),
    (
        "naturalc_std_process.nir",
        include_str!("../lib/std/process.nir"),
    ),
    (
        "naturalc_std_string.nir",
        include_str!("../lib/std/string.nir"),
    ),
];

/// Every built-in library as `(file, module)`, sorted by module name.
pub fn modules() -> &'static [(&'static str, Module)] {
    static MODULES: OnceLock<Vec<(&str, Module)>> = OnceLock::new();
    MODULES.get_or_init(|| {
        SOURCES
            .iter()
            .map(|(file, json)| {
                let module = hir::parse_module(json).expect("built-in library is valid");
                (*file, module)
            })
            .collect()
    })
}

pub fn is_builtin(file: &str) -> bool {
    SOURCES.iter().any(|(name, _)| *name == file)
}

/// The built-in libraries that export something `skeletons` import and none
/// of them exports.
pub fn needed(skeletons: &[ModuleSkeleton]) -> Vec<&'static (&'static str, Module)> {
    let unresolved: Vec<&str> = skeletons
        .iter()
        .flat_map(|s| &s.imports)
        .map(|import| import.name.as_str())
        .filter(|name| {
            !skeletons
                .iter()
                .any(|s| s.exports.iter().any(|e| e == name))
        })
        .collect();
    modules()
        .iter()
        .filter(|(_, m)| m.exports.iter().any(|e| unresolved.contains(&e.as_str())))
        .collect()
}
