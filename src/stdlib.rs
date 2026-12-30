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

/// `module` minus the exports in `taken`: the user's definition of a name
/// wins. The function itself stays, private, for the rest of the library.
/// `None` when nothing is left to offer.
pub fn without(module: &Module, taken: &[&str]) -> Option<Module> {
    let mut module = module.clone();
    module.exports.retain(|e| !taken.contains(&e.as_str()));
    (!module.exports.is_empty()).then_some(module)
}

/// The built-in libraries that export something `skeletons` import and none
/// of them exports, without the names `skeletons` already export.
pub fn needed(skeletons: &[ModuleSkeleton]) -> Vec<(&'static str, Module)> {
    let taken: Vec<&str> = skeletons
        .iter()
        .flat_map(|s| &s.exports)
        .map(String::as_str)
        .collect();
    let imports: Vec<&str> = skeletons
        .iter()
        .flat_map(|s| &s.imports)
        .map(|import| import.name.as_str())
        .collect();
    modules()
        .iter()
        .filter_map(|(file, module)| Some((*file, without(module, &taken)?)))
        .filter(|(_, m)| m.exports.iter().any(|e| imports.contains(&e.as_str())))
        .collect()
}
