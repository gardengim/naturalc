//! JSON high-level IR (HIR) type definitions and semantic checks.
//!
//! The HIR is always fully typed: every node that produces a value carries
//! its `Ty` explicitly. The LLM front end is responsible for inferring a
//! concrete type even when the input source omits one — untyped-ness exists
//! only in the input, never in this representation.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Errors produced while parsing or validating HIR.
#[derive(Debug, Error)]
pub enum HirError {
    /// The JSON text could not be deserialized into a [`Module`].
    #[error("failed to parse HIR JSON: {0}")]
    Parse(String),
    /// The module deserialized successfully but failed a semantic check.
    #[error("semantic error: {0}")]
    Semantic(String),
}

/// Name of the built-in print intrinsic. It is not declared via `imports` —
/// validation and lowering recognize it directly, taking exactly one
/// [`Ty::Str`] argument and returning [`Ty::Unit`].
pub const PRINT_INTRINSIC: &str = "print";

/// A value type in the HIR.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Ty {
    I64,
    F64,
    Bool,
    Str,
    Unit,
}

/// A single function parameter.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Param {
    pub name: String,
    pub ty: Ty,
}

/// An expression, always carrying its result type.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Expr {
    IntLit { value: i64, ty: Ty },
    FloatLit { value: f64, ty: Ty },
    BoolLit { value: bool, ty: Ty },
    StrLit { value: String, ty: Ty },
    Var { name: String, ty: Ty },
    Call { callee: String, args: Vec<Expr>, ty: Ty },
}

impl Expr {
    /// The statically known type of this expression.
    pub fn ty(&self) -> Ty {
        match self {
            Expr::IntLit { ty, .. }
            | Expr::FloatLit { ty, .. }
            | Expr::BoolLit { ty, .. }
            | Expr::StrLit { ty, .. }
            | Expr::Var { ty, .. }
            | Expr::Call { ty, .. } => *ty,
        }
    }
}

/// A statement within a function body.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Stmt {
    Expr {
        expr: Expr,
    },
    Return {
        #[serde(default)]
        value: Option<Expr>,
    },
}

/// A function definition.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Function {
    pub name: String,
    #[serde(default)]
    pub params: Vec<Param>,
    pub ret_ty: Ty,
    pub body: Vec<Stmt>,
    #[serde(default)]
    pub exported: bool,
}

/// An externally defined function this module imports and may call. Symbol
/// linkage is resolved deterministically by the compiler — the LLM never
/// resolves imports itself.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Import {
    pub name: String,
    #[serde(default)]
    pub params: Vec<Ty>,
    pub ret_ty: Ty,
}

/// A compilation unit — one HIR module per input file.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Module {
    pub name: String,
    #[serde(default)]
    pub exports: Vec<String>,
    #[serde(default)]
    pub imports: Vec<Import>,
    pub functions: Vec<Function>,
}

/// Parse and semantically validate a HIR module from its JSON text.
pub fn parse_module(json: &str) -> Result<Module, HirError> {
    let module: Module =
        serde_json::from_str(json).map_err(|e| HirError::Parse(e.to_string()))?;
    validate(&module)?;
    Ok(module)
}

/// Run semantic checks over an already-deserialized module: every call
/// target resolves to a known function (module-local, imported, or the
/// `print` intrinsic) with matching arity, and every variable reference
/// resolves to an in-scope parameter.
pub fn validate(module: &Module) -> Result<(), HirError> {
    let local_arity: HashMap<&str, usize> = module
        .functions
        .iter()
        .map(|f| (f.name.as_str(), f.params.len()))
        .collect();
    let import_arity: HashMap<&str, usize> = module
        .imports
        .iter()
        .map(|i| (i.name.as_str(), i.params.len()))
        .collect();

    for function in &module.functions {
        let scope: HashSet<&str> = function.params.iter().map(|p| p.name.as_str()).collect();
        for stmt in &function.body {
            validate_stmt(stmt, &scope, &local_arity, &import_arity, &function.name)?;
        }
    }
    Ok(())
}

fn validate_stmt(
    stmt: &Stmt,
    scope: &HashSet<&str>,
    local_arity: &HashMap<&str, usize>,
    import_arity: &HashMap<&str, usize>,
    in_function: &str,
) -> Result<(), HirError> {
    match stmt {
        Stmt::Expr { expr } => validate_expr(expr, scope, local_arity, import_arity, in_function),
        Stmt::Return { value: Some(expr) } => {
            validate_expr(expr, scope, local_arity, import_arity, in_function)
        }
        Stmt::Return { value: None } => Ok(()),
    }
}

fn validate_expr(
    expr: &Expr,
    scope: &HashSet<&str>,
    local_arity: &HashMap<&str, usize>,
    import_arity: &HashMap<&str, usize>,
    in_function: &str,
) -> Result<(), HirError> {
    match expr {
        Expr::IntLit { .. } | Expr::FloatLit { .. } | Expr::BoolLit { .. } | Expr::StrLit { .. } => {
            Ok(())
        }
        Expr::Var { name, .. } => {
            if scope.contains(name.as_str()) {
                Ok(())
            } else {
                Err(HirError::Semantic(format!(
                    "in function `{in_function}`: unresolved variable `{name}`"
                )))
            }
        }
        Expr::Call { callee, args, .. } => {
            for arg in args {
                validate_expr(arg, scope, local_arity, import_arity, in_function)?;
            }
            let arity = if callee == PRINT_INTRINSIC {
                Some(1)
            } else {
                local_arity
                    .get(callee.as_str())
                    .or_else(|| import_arity.get(callee.as_str()))
                    .copied()
            };
            match arity {
                None => Err(HirError::Semantic(format!(
                    "in function `{in_function}`: call to unresolved function `{callee}`"
                ))),
                Some(expected) if expected != args.len() => Err(HirError::Semantic(format!(
                    "in function `{in_function}`: `{callee}` expects {expected} argument(s), got {}",
                    args.len()
                ))),
                Some(_) => Ok(()),
            }
        }
    }
}
