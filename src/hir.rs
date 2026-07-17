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
/// argument of type [`Ty::Str`], [`Ty::I64`], or [`Ty::F64`], and returning
/// [`Ty::Unit`].
pub const PRINT_INTRINSIC: &str = "print";

/// Name of the built-in string-conversion intrinsic. Like [`PRINT_INTRINSIC`],
/// it is not declared via `imports`. Takes exactly one argument of type
/// [`Ty::I64`], [`Ty::F64`], or [`Ty::Bool`], and returns [`Ty::Str`].
///
/// Restricted, validation-enforced, to appearing only inside the argument
/// expression of a `print` call (directly, or nested through [`BinOp::Concat`]
/// operands) -- same restriction as `Concat` itself, and for the same
/// reason: the backend never materializes a real runtime `str` value, only
/// flattens a print-argument concat tree into a sequence of `printf` calls.
pub const TO_STR_INTRINSIC: &str = "to_str";

/// Name of the built-in process-exit intrinsic. Like [`PRINT_INTRINSIC`],
/// it is not declared via `imports`. Takes exactly one argument of type
/// [`Ty::I64`] (the process exit code) and returns [`Ty::Unit`]. Unlike
/// `to_str`, it has no position restriction -- it's meaningful as an
/// ordinary statement in any function, not just inside a `print` call's
/// argument expression. A call to it terminates the process immediately;
/// lowering treats it as a block terminator, the same way `Stmt::Return`
/// already is (see `lower.rs`).
pub const EXIT_INTRINSIC: &str = "exit";

/// A value type in the HIR. `Array` makes this recursive (via `Box`), so
/// `Ty` is no longer `Copy` -- every call site that used to rely on an
/// implicit copy (`*some_ty_ref`) now needs an explicit `.clone()`. Cloning
/// a non-`Array` `Ty` is as cheap as the old copy was (no allocation); only
/// `Array` involves a heap clone, and arrays are not expected to be cloned
/// in a hot loop anywhere in this compiler.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Ty {
    I64,
    F64,
    Bool,
    Str,
    Unit,
    /// A fixed-size array: `len` is part of the type, known at compile
    /// time (like Rust's `[T; N]`, not a growable `Vec`). This is the
    /// design choice that keeps lowering simple -- see `lower.rs`.
    Array { elem: Box<Ty>, len: u32 },
    /// Names a [`StructDef`] declared in [`Module::structs`] -- always
    /// resolved within the *same* module (no cross-module struct sharing;
    /// see `validate`'s struct-name resolution).
    Struct(String),
}

/// A binary operator. Arithmetic operators (`Add`..`Rem`) require operands
/// of the same numeric type and produce that same type; comparisons
/// (`Eq`..`Ge`) require numeric (`i64`/`f64`) or `str` operands and produce
/// [`Ty::Bool`] -- `str` comparison is by content, byte-lexicographic for
/// ordering, the same semantics as Rust's `PartialEq`/`PartialOrd` for
/// `str`; logical operators (`And`, `Or`) require [`Ty::Bool`] operands and
/// produce [`Ty::Bool`]; `Concat` requires [`Ty::Str`] operands and
/// produces [`Ty::Str`], restricted (like [`TO_STR_INTRINSIC`]) to
/// appearing only inside a `print` call's argument expression.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    Concat,
}

/// A single function parameter, and also a struct field declaration (see
/// [`StructDef`]) -- both are just "a name with a type".
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Param {
    pub name: String,
    pub ty: Ty,
}

/// A user-defined named product type, declared at [`Module::structs`] and
/// referenced elsewhere via [`Ty::Struct`] (by name, same-module only).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StructDef {
    pub name: String,
    pub fields: Vec<Param>,
}

/// One `name: value` pair in a [`Expr::StructLit`]. A `Vec` (not a JSON
/// object keyed by field name) so field order in the input is preserved
/// deterministically -- lowering order shouldn't depend on a `HashMap`'s
/// iteration order.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FieldInit {
    pub name: String,
    pub value: Expr,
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
    Binary { op: BinOp, lhs: Box<Expr>, rhs: Box<Expr>, ty: Ty },
    /// A fixed-size array literal. `elements.len()` must equal `ty`'s
    /// declared `len`, and every element's type must equal `ty`'s `elem`.
    ArrayLit { elements: Vec<Expr>, ty: Ty },
    /// `array[index]`. `index` must be `i64`; `ty` is the array's element
    /// type. A runtime out-of-range index traps rather than reading
    /// out-of-bounds memory -- see `lower.rs` (Task 18).
    Index { array: Box<Expr>, index: Box<Expr>, ty: Ty },
    /// Constructs a struct value. `name` must resolve to a same-module
    /// [`StructDef`]; `fields` must supply every declared field exactly
    /// once, each with a matching type.
    StructLit { name: String, fields: Vec<FieldInit>, ty: Ty },
    /// `base.field`. `base` must be struct-typed; `field` must exist on
    /// that struct; `ty` must equal the field's declared type. There is no
    /// syntax for writing through a field (`base.field = x`) -- structs
    /// are read-only after construction, same stance as arrays.
    FieldAccess { base: Box<Expr>, field: String, ty: Ty },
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
            | Expr::Call { ty, .. }
            | Expr::Binary { ty, .. }
            | Expr::ArrayLit { ty, .. }
            | Expr::Index { ty, .. }
            | Expr::StructLit { ty, .. }
            | Expr::FieldAccess { ty, .. } => ty.clone(),
        }
    }
}

/// A statement within a function body. A function body is a *flat*
/// sequence — there is no nested block structure. Control flow is
/// expressed via `Label`/`Jump`/`CondJump`, primitives that map 1:1 to
/// LLVM basic blocks (see `lower.rs`); [`validate`] enforces that every
/// jump target resolves to a same-function `Label`, and that every
/// `Return`/`Jump`/`CondJump` is immediately followed by a `Label` or the
/// end of the body (no dead code, no implicit fallthrough return).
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
    /// Declares a new local variable, initialized from `value`. `ty` must
    /// match `value`'s type exactly — no implicit coercion.
    Let {
        name: String,
        ty: Ty,
        value: Expr,
    },
    /// Reassigns an already-declared local variable or parameter. The new
    /// value's type must match the variable's declared type exactly.
    Assign {
        name: String,
        value: Expr,
    },
    /// Marks a jump target. Names are unique within a function.
    Label {
        name: String,
    },
    /// Unconditional jump to a `Label` in the same function — forward or
    /// backward.
    Jump {
        target: String,
    },
    /// Conditional jump. `cond` must have type [`Ty::Bool`]; `if_true` and
    /// `if_false` must each name a `Label` in the same function.
    CondJump {
        cond: Expr,
        if_true: String,
        if_false: String,
    },
}

/// A function definition. Whether it's externally visible to other modules
/// is decided entirely by [`Module::exports`] (a list of names) -- there is
/// no separate per-function flag, so there's exactly one place that says
/// "this symbol crosses a module boundary."
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Function {
    pub name: String,
    #[serde(default)]
    pub params: Vec<Param>,
    pub ret_ty: Ty,
    pub body: Vec<Stmt>,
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
    #[serde(default)]
    pub structs: Vec<StructDef>,
    pub functions: Vec<Function>,
}

/// Parse and semantically validate a HIR module from its JSON text.
pub fn parse_module(json: &str) -> Result<Module, HirError> {
    let module: Module =
        serde_json::from_str(json).map_err(|e| HirError::Parse(e.to_string()))?;
    validate(&module)?;
    Ok(module)
}

/// Signature of one exported function, plus which module it came from (for
/// error messages).
struct ExportSig<'a> {
    module: &'a str,
    param_tys: Vec<Ty>,
    ret_ty: Ty,
}

/// Cross-module linkage checks for a set of modules meant to be linked
/// together: every `exports` entry names a function that module actually
/// defines; no two modules export the same symbol name (a real collision at
/// link time); and every `imports` entry resolves to exactly one exporting
/// module whose actual signature matches what the importer declared. Symbol
/// linkage is always resolved this way -- deterministically, from the HIR
/// the modules declare -- never re-inferred by the LLM.
pub fn validate_linkage(modules: &[Module]) -> Result<(), HirError> {
    let mut exporters: HashMap<&str, ExportSig> = HashMap::new();

    for module in modules {
        for export_name in &module.exports {
            let function = module
                .functions
                .iter()
                .find(|f| &f.name == export_name)
                .ok_or_else(|| {
                    HirError::Semantic(format!(
                        "module `{}`: exports `{export_name}` but defines no function with that name",
                        module.name
                    ))
                })?;

            if let Some(existing) = exporters.get(export_name.as_str()) {
                return Err(HirError::Semantic(format!(
                    "duplicate export `{export_name}`: defined in both module `{}` and module `{}`",
                    existing.module, module.name
                )));
            }

            exporters.insert(
                export_name.as_str(),
                ExportSig {
                    module: &module.name,
                    param_tys: function.params.iter().map(|p| p.ty.clone()).collect(),
                    ret_ty: function.ret_ty.clone(),
                },
            );
        }
    }

    for module in modules {
        for import in &module.imports {
            let export = exporters.get(import.name.as_str()).ok_or_else(|| {
                HirError::Semantic(format!(
                    "module `{}`: imports `{}` but no module exports a function with that name",
                    module.name, import.name
                ))
            })?;

            if export.param_tys != import.params || export.ret_ty != import.ret_ty {
                return Err(HirError::Semantic(format!(
                    "module `{}`: imports `{}` as ({:?}) -> {:?}, but module `{}` exports it as ({:?}) -> {:?}",
                    module.name,
                    import.name,
                    import.params,
                    import.ret_ty,
                    export.module,
                    export.param_tys,
                    export.ret_ty
                )));
            }
        }
    }

    Ok(())
}

/// Run semantic checks over an already-deserialized module: every call
/// target resolves to a known function (module-local, imported, or the
/// `print` intrinsic) with matching arity; every variable reference and
/// assignment resolves to an in-scope, correctly-typed binding; every
/// binary operator's operands agree in type and the node's declared result
/// type matches what the operator actually produces; and every literal's
/// declared type matches its own kind.
pub fn validate(module: &Module) -> Result<(), HirError> {
    let mut struct_sigs: HashMap<&str, &StructDef> = HashMap::new();
    for def in &module.structs {
        if struct_sigs.insert(def.name.as_str(), def).is_some() {
            return Err(HirError::Semantic(format!(
                "duplicate struct definition `{}`",
                def.name
            )));
        }
    }

    for def in &module.structs {
        for field in &def.fields {
            check_ty_resolves(
                &field.ty,
                &struct_sigs,
                &format!("struct `{}` field `{}`", def.name, field.name),
            )?;
        }
    }
    for def in &module.structs {
        check_no_self_reference(&def.name, &struct_sigs)?;
    }

    let local_sigs: HashMap<&str, (Vec<Ty>, Ty)> = module
        .functions
        .iter()
        .map(|f| (f.name.as_str(), (f.params.iter().map(|p| p.ty.clone()).collect(), f.ret_ty.clone())))
        .collect();
    let import_sigs: HashMap<&str, (Vec<Ty>, Ty)> = module
        .imports
        .iter()
        .map(|i| (i.name.as_str(), (i.params.clone(), i.ret_ty.clone())))
        .collect();

    for function in &module.functions {
        for param in &function.params {
            check_ty_resolves(
                &param.ty,
                &struct_sigs,
                &format!("function `{}` param `{}`", function.name, param.name),
            )?;
        }
        // `main`'s params are sourced from the compiled binary's own CLI
        // `argv` (see `lower.rs`), which only has a defined conversion for
        // scalar numeric/string types -- there's no established CLI
        // convention yet for a `bool`/array/struct argument, so reject it
        // here rather than guess one.
        if function.name == "main" {
            for param in &function.params {
                if !matches!(param.ty, Ty::I64 | Ty::F64 | Ty::Str) {
                    return Err(HirError::Semantic(format!(
                        "in function `main`: param `{}` has type {:?}, but `main`'s CLI-sourced params must be i64, f64, or str",
                        param.name, param.ty
                    )));
                }
            }
        }
        check_ty_resolves(
            &function.ret_ty,
            &struct_sigs,
            &format!("function `{}` return type", function.name),
        )?;

        let mut scope: HashMap<&str, Ty> = function
            .params
            .iter()
            .map(|p| (p.name.as_str(), p.ty.clone()))
            .collect();
        validate_function_body(
            &function.body,
            &mut scope,
            &local_sigs,
            &import_sigs,
            &struct_sigs,
            &function.name,
        )?;
    }
    Ok(())
}

/// If `ty` (or, for an array, its element type, recursively) names a
/// [`Ty::Struct`], checks that name resolves to a `struct_sigs` entry.
/// `context` is a human-readable description of where `ty` came from
/// (e.g. `"function \`f\` param \`p\`"`), prefixed onto the error message.
fn check_ty_resolves(
    ty: &Ty,
    struct_sigs: &HashMap<&str, &StructDef>,
    context: &str,
) -> Result<(), HirError> {
    match ty {
        Ty::Struct(name) if !struct_sigs.contains_key(name.as_str()) => Err(HirError::Semantic(
            format!("{context}: unresolved struct type `{name}`"),
        )),
        Ty::Array { elem, .. } => check_ty_resolves(elem, struct_sigs, context),
        _ => Ok(()),
    }
}

/// The struct named by `ty`, if any -- for an array, the struct named by its
/// element type (recursively), so an array-of-structs field still counts as
/// "referencing" that struct for self-reference purposes.
fn referenced_struct(ty: &Ty) -> Option<&str> {
    match ty {
        Ty::Struct(name) => Some(name.as_str()),
        Ty::Array { elem, .. } => referenced_struct(elem),
        _ => None,
    }
}

/// Walks the field-type graph reachable from `start` (assumed already
/// resolved -- see `check_ty_resolves`), rejecting a struct that contains
/// itself, directly or transitively (A -> A, or A -> B -> A). `visited`
/// guards against revisiting a struct reachable by more than one path,
/// which is legal (e.g. two fields of the same struct type) and must not
/// be mistaken for a cycle.
fn check_no_self_reference(
    start: &str,
    struct_sigs: &HashMap<&str, &StructDef>,
) -> Result<(), HirError> {
    fn visit<'a>(
        name: &'a str,
        start: &str,
        struct_sigs: &HashMap<&'a str, &'a StructDef>,
        visited: &mut HashSet<&'a str>,
    ) -> Result<(), HirError> {
        if !visited.insert(name) {
            return Ok(());
        }
        let def = struct_sigs[name];
        for field in &def.fields {
            if let Some(referenced) = referenced_struct(&field.ty) {
                if referenced == start {
                    return Err(HirError::Semantic(format!(
                        "struct `{start}` is self-referential (directly or transitively) via `{}`.`{}`",
                        def.name, field.name
                    )));
                }
                visit(referenced, start, struct_sigs, visited)?;
            }
        }
        Ok(())
    }

    let mut visited = HashSet::new();
    visit(start, start, struct_sigs, &mut visited)
}

/// A statement that unconditionally ends control flow within the current
/// block: `Return`/`Jump`/`CondJump`, or a bare `exit(...)` call. `exit`
/// is a terminator in exactly the sense `lower.rs` already treats it as
/// (see [`EXIT_INTRINSIC`]'s doc comment) -- it stops the whole process,
/// not just the current function, so nothing after it in the same block
/// can ever run. Termination discipline (see [`validate_function_body`])
/// applies to it exactly like the other three.
fn is_terminator_stmt(stmt: &Stmt) -> bool {
    matches!(
        stmt,
        Stmt::Return { .. } | Stmt::Jump { .. } | Stmt::CondJump { .. }
    ) || matches!(
        stmt,
        Stmt::Expr { expr: Expr::Call { callee, .. } } if callee == EXIT_INTRINSIC
    )
}

/// Validates a function's flat statement body. Two passes, since a
/// `Jump`/`CondJump` target may be a `Label` appearing later in the list
/// (a backward jump, e.g. a loop's back-edge, is exactly as legal as a
/// forward one) — pass 1 collects every `Label` name up front (erroring on
/// a duplicate); pass 2 walks the body in declaration order, validating
/// each statement's own expressions (`scope` threads straight through,
/// unlike the old per-branch scope-cloning this replaced — there is no
/// nesting left to clone a scope for), resolving jump targets against the
/// pass-1 label set, and enforcing termination discipline: a
/// `Return`/`Jump`/`CondJump` must be immediately followed by a `Label` or
/// the end of the body, and the body itself must end in one of those
/// three (no implicit fallthrough return, no dead code after a
/// terminator).
///
/// None of a statement's own expressions (a let/assign value, a cond_jump
/// condition, a return value, or a bare expression statement) are
/// themselves "inside a print call's argument" -- that context only
/// starts once `validate_expr` recognizes it's looking at `print`'s own
/// argument, so every call from here passes `in_print_arg: false`.
fn validate_function_body<'a>(
    body: &'a [Stmt],
    scope: &mut HashMap<&'a str, Ty>,
    local_sigs: &HashMap<&str, (Vec<Ty>, Ty)>,
    import_sigs: &HashMap<&str, (Vec<Ty>, Ty)>,
    struct_sigs: &HashMap<&str, &StructDef>,
    in_function: &str,
) -> Result<(), HirError> {
    let mut labels: HashSet<&str> = HashSet::new();
    for stmt in body {
        if let Stmt::Label { name } = stmt
            && !labels.insert(name.as_str())
        {
            return Err(HirError::Semantic(format!(
                "in function `{in_function}`: duplicate label `{name}`"
            )));
        }
    }

    for (i, stmt) in body.iter().enumerate() {
        match stmt {
            Stmt::Label { .. } => {}
            Stmt::Jump { target } => {
                if !labels.contains(target.as_str()) {
                    return Err(HirError::Semantic(format!(
                        "in function `{in_function}`: jump to unresolved label `{target}`"
                    )));
                }
            }
            Stmt::CondJump { cond, if_true, if_false } => {
                validate_expr(cond, scope, local_sigs, import_sigs, struct_sigs, in_function, false)?;
                if cond.ty() != Ty::Bool {
                    return Err(HirError::Semantic(format!(
                        "in function `{in_function}`: cond_jump condition must be bool, got {:?}",
                        cond.ty()
                    )));
                }
                for target in [if_true, if_false] {
                    if !labels.contains(target.as_str()) {
                        return Err(HirError::Semantic(format!(
                            "in function `{in_function}`: cond_jump target `{target}` is not a label in this function"
                        )));
                    }
                }
            }
            Stmt::Expr { expr } => {
                validate_expr(expr, scope, local_sigs, import_sigs, struct_sigs, in_function, false)?;
            }
            Stmt::Return { value: Some(expr) } => {
                validate_expr(expr, scope, local_sigs, import_sigs, struct_sigs, in_function, false)?;
            }
            Stmt::Return { value: None } => {}
            Stmt::Let { name, ty, value } => {
                check_ty_resolves(ty, struct_sigs, &format!("in function `{in_function}`: let `{name}`"))?;
                validate_expr(value, scope, local_sigs, import_sigs, struct_sigs, in_function, false)?;
                if *ty == Ty::Unit {
                    return Err(HirError::Semantic(format!(
                        "in function `{in_function}`: let `{name}` cannot have type unit"
                    )));
                }
                if value.ty() != *ty {
                    return Err(HirError::Semantic(format!(
                        "in function `{in_function}`: let `{name}` declared as {:?} but initializer has type {:?}",
                        ty,
                        value.ty()
                    )));
                }
                scope.insert(name.as_str(), ty.clone());
            }
            Stmt::Assign { name, value } => {
                validate_expr(value, scope, local_sigs, import_sigs, struct_sigs, in_function, false)?;
                let declared_ty = scope.get(name.as_str()).cloned().ok_or_else(|| {
                    HirError::Semantic(format!(
                        "in function `{in_function}`: assignment to undeclared variable `{name}`"
                    ))
                })?;
                if value.ty() != declared_ty {
                    return Err(HirError::Semantic(format!(
                        "in function `{in_function}`: cannot assign {:?} to `{name}` of type {:?}",
                        value.ty(),
                        declared_ty
                    )));
                }
            }
        }

        if is_terminator_stmt(stmt) {
            match body.get(i + 1) {
                None | Some(Stmt::Label { .. }) => {}
                Some(_) => {
                    return Err(HirError::Semantic(format!(
                        "in function `{in_function}`: unreachable statement immediately follows a terminator without an intervening label"
                    )));
                }
            }
        }
    }

    match body.last() {
        Some(stmt) if is_terminator_stmt(stmt) => Ok(()),
        _ => Err(HirError::Semantic(format!(
            "in function `{in_function}`: function body must end in return, jump, cond_jump, or a call to `{EXIT_INTRINSIC}`"
        ))),
    }
}

/// `in_print_arg` is `true` only while validating the expression tree that
/// is (or is a `Concat` piece of) a `print` call's own argument -- the one
/// position [`BinOp::Concat`] and [`TO_STR_INTRINSIC`] are allowed to
/// appear in. It starts `false` at every statement boundary (see
/// `validate_stmt`), becomes `true` specifically when recursing into
/// `print`'s argument, and propagates unchanged into `Concat`'s own lhs/rhs
/// (so a nested concat chain built for one `print` call is all "the print
/// argument"), but never into any other call's arguments or any other
/// binary operator's operands.
fn validate_expr(
    expr: &Expr,
    scope: &HashMap<&str, Ty>,
    local_sigs: &HashMap<&str, (Vec<Ty>, Ty)>,
    import_sigs: &HashMap<&str, (Vec<Ty>, Ty)>,
    struct_sigs: &HashMap<&str, &StructDef>,
    in_function: &str,
    in_print_arg: bool,
) -> Result<(), HirError> {
    match expr {
        Expr::IntLit { ty, .. } if *ty != Ty::I64 => Err(HirError::Semantic(format!(
            "in function `{in_function}`: integer literal declared as {ty:?}, expected i64"
        ))),
        Expr::IntLit { .. } => Ok(()),
        Expr::FloatLit { ty, .. } if *ty != Ty::F64 => Err(HirError::Semantic(format!(
            "in function `{in_function}`: float literal declared as {ty:?}, expected f64"
        ))),
        Expr::FloatLit { .. } => Ok(()),
        Expr::BoolLit { ty, .. } if *ty != Ty::Bool => Err(HirError::Semantic(format!(
            "in function `{in_function}`: bool literal declared as {ty:?}, expected bool"
        ))),
        Expr::BoolLit { .. } => Ok(()),
        Expr::StrLit { ty, .. } if *ty != Ty::Str => Err(HirError::Semantic(format!(
            "in function `{in_function}`: string literal declared as {ty:?}, expected str"
        ))),
        Expr::StrLit { .. } => Ok(()),
        Expr::Var { name, ty } => match scope.get(name.as_str()) {
            None => Err(HirError::Semantic(format!(
                "in function `{in_function}`: unresolved variable `{name}`"
            ))),
            Some(actual_ty) if *actual_ty != *ty => Err(HirError::Semantic(format!(
                "in function `{in_function}`: variable `{name}` referenced as {ty:?} but declared as {actual_ty:?}"
            ))),
            Some(_) => Ok(()),
        },
        Expr::Call { callee, args, ty } => {
            if callee == PRINT_INTRINSIC {
                if args.len() != 1 {
                    return Err(HirError::Semantic(format!(
                        "in function `{in_function}`: `print` expects 1 argument(s), got {}",
                        args.len()
                    )));
                }
                // `true`: this is exactly the one position `Concat`/`to_str`
                // are allowed to appear in.
                validate_expr(&args[0], scope, local_sigs, import_sigs, struct_sigs, in_function, true)?;
                if !matches!(args[0].ty(), Ty::Str | Ty::I64 | Ty::F64) {
                    return Err(HirError::Semantic(format!(
                        "in function `{in_function}`: print does not support arguments of type {:?}",
                        args[0].ty()
                    )));
                }
                return Ok(());
            }

            if callee == TO_STR_INTRINSIC {
                if !in_print_arg {
                    return Err(HirError::Semantic(format!(
                        "in function `{in_function}`: `{TO_STR_INTRINSIC}` may only appear inside a `print` call's argument expression"
                    )));
                }
                if args.len() != 1 {
                    return Err(HirError::Semantic(format!(
                        "in function `{in_function}`: `{TO_STR_INTRINSIC}` expects 1 argument(s), got {}",
                        args.len()
                    )));
                }
                // `false`: to_str's own argument is a plain value (a
                // variable, a literal, an arithmetic expression) -- not
                // itself part of the concat tree being built for `print`.
                validate_expr(&args[0], scope, local_sigs, import_sigs, struct_sigs, in_function, false)?;
                if !matches!(args[0].ty(), Ty::I64 | Ty::F64 | Ty::Bool) {
                    return Err(HirError::Semantic(format!(
                        "in function `{in_function}`: `{TO_STR_INTRINSIC}` does not support arguments of type {:?}",
                        args[0].ty()
                    )));
                }
                if *ty != Ty::Str {
                    return Err(HirError::Semantic(format!(
                        "in function `{in_function}`: `{TO_STR_INTRINSIC}` call declared as returning {ty:?}, expected str"
                    )));
                }
                return Ok(());
            }

            if callee == EXIT_INTRINSIC {
                if args.len() != 1 {
                    return Err(HirError::Semantic(format!(
                        "in function `{in_function}`: `{EXIT_INTRINSIC}` expects 1 argument(s), got {}",
                        args.len()
                    )));
                }
                validate_expr(&args[0], scope, local_sigs, import_sigs, struct_sigs, in_function, false)?;
                if args[0].ty() != Ty::I64 {
                    return Err(HirError::Semantic(format!(
                        "in function `{in_function}`: `{EXIT_INTRINSIC}` does not support arguments of type {:?}",
                        args[0].ty()
                    )));
                }
                if *ty != Ty::Unit {
                    return Err(HirError::Semantic(format!(
                        "in function `{in_function}`: `{EXIT_INTRINSIC}` call declared as returning {ty:?}, expected unit"
                    )));
                }
                return Ok(());
            }

            for arg in args {
                validate_expr(arg, scope, local_sigs, import_sigs, struct_sigs, in_function, false)?;
            }

            let (param_tys, ret_ty) = local_sigs
                .get(callee.as_str())
                .or_else(|| import_sigs.get(callee.as_str()))
                .ok_or_else(|| {
                    HirError::Semantic(format!(
                        "in function `{in_function}`: call to unresolved function `{callee}`"
                    ))
                })?;

            if param_tys.len() != args.len() {
                return Err(HirError::Semantic(format!(
                    "in function `{in_function}`: `{callee}` expects {} argument(s), got {}",
                    param_tys.len(),
                    args.len()
                )));
            }
            for (i, (arg, expected_ty)) in args.iter().zip(param_tys).enumerate() {
                if arg.ty() != *expected_ty {
                    return Err(HirError::Semantic(format!(
                        "in function `{in_function}`: `{callee}` argument {} has type {:?}, expected {:?}",
                        i + 1,
                        arg.ty(),
                        expected_ty
                    )));
                }
            }
            if *ty != *ret_ty {
                return Err(HirError::Semantic(format!(
                    "in function `{in_function}`: call to `{callee}` declared as returning {:?} but `{callee}` returns {:?}",
                    ty, ret_ty
                )));
            }
            Ok(())
        }
        Expr::Binary { op, lhs, rhs, ty } => {
            if *op == BinOp::Concat && !in_print_arg {
                return Err(HirError::Semantic(format!(
                    "in function `{in_function}`: `concat` may only appear inside a `print` call's argument expression"
                )));
            }
            // `Concat`'s own operands are still "the print argument" (a
            // nested concat chain is all one expression being flattened for
            // one `print` call); every other operator's operands are not.
            let child_in_print_arg = *op == BinOp::Concat;
            validate_expr(lhs, scope, local_sigs, import_sigs, struct_sigs, in_function, child_in_print_arg)?;
            validate_expr(rhs, scope, local_sigs, import_sigs, struct_sigs, in_function, child_in_print_arg)?;

            let (lhs_ty, rhs_ty) = (lhs.ty(), rhs.ty());
            if lhs_ty != rhs_ty {
                return Err(HirError::Semantic(format!(
                    "in function `{in_function}`: `{op:?}` operands have mismatched types {lhs_ty:?} and {rhs_ty:?}"
                )));
            }

            let expected_result_ty = match op {
                BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem => {
                    if !matches!(lhs_ty, Ty::I64 | Ty::F64) {
                        return Err(HirError::Semantic(format!(
                            "in function `{in_function}`: `{op:?}` requires numeric operands, got {lhs_ty:?}"
                        )));
                    }
                    lhs_ty
                }
                BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                    if !matches!(lhs_ty, Ty::I64 | Ty::F64 | Ty::Str) {
                        return Err(HirError::Semantic(format!(
                            "in function `{in_function}`: `{op:?}` requires numeric or str operands, got {lhs_ty:?}"
                        )));
                    }
                    Ty::Bool
                }
                BinOp::And | BinOp::Or => {
                    if lhs_ty != Ty::Bool {
                        return Err(HirError::Semantic(format!(
                            "in function `{in_function}`: `{op:?}` requires bool operands, got {lhs_ty:?}"
                        )));
                    }
                    Ty::Bool
                }
                BinOp::Concat => {
                    if lhs_ty != Ty::Str {
                        return Err(HirError::Semantic(format!(
                            "in function `{in_function}`: `concat` requires str operands, got {lhs_ty:?}"
                        )));
                    }
                    Ty::Str
                }
            };

            if *ty != expected_result_ty {
                return Err(HirError::Semantic(format!(
                    "in function `{in_function}`: `{op:?}` result declared as {ty:?} but should be {expected_result_ty:?}"
                )));
            }
            Ok(())
        }
        Expr::ArrayLit { elements, ty } => {
            let Ty::Array { elem, len } = ty else {
                return Err(HirError::Semantic(format!(
                    "in function `{in_function}`: array literal declared as non-array type {ty:?}"
                )));
            };
            if elements.len() as u32 != *len {
                return Err(HirError::Semantic(format!(
                    "in function `{in_function}`: array literal has {} element(s), expected {len}",
                    elements.len()
                )));
            }
            for (i, element) in elements.iter().enumerate() {
                validate_expr(element, scope, local_sigs, import_sigs, struct_sigs, in_function, false)?;
                if element.ty() != **elem {
                    return Err(HirError::Semantic(format!(
                        "in function `{in_function}`: array element {} has type {:?}, expected {elem:?}",
                        i + 1,
                        element.ty()
                    )));
                }
            }
            Ok(())
        }
        Expr::Index { array, index, ty } => {
            validate_expr(array, scope, local_sigs, import_sigs, struct_sigs, in_function, false)?;
            validate_expr(index, scope, local_sigs, import_sigs, struct_sigs, in_function, false)?;

            let Ty::Array { elem, len } = array.ty() else {
                return Err(HirError::Semantic(format!(
                    "in function `{in_function}`: cannot index a value of type {:?}, expected an array",
                    array.ty()
                )));
            };
            if index.ty() != Ty::I64 {
                return Err(HirError::Semantic(format!(
                    "in function `{in_function}`: array index must be i64, got {:?}",
                    index.ty()
                )));
            }
            if *ty != *elem {
                return Err(HirError::Semantic(format!(
                    "in function `{in_function}`: index result declared as {ty:?} but array element type is {elem:?}"
                )));
            }
            if let Expr::IntLit { value, .. } = index.as_ref()
                && (*value < 0 || *value as u64 >= u64::from(len))
            {
                return Err(HirError::Semantic(format!(
                    "in function `{in_function}`: array index {value} out of range for array of length {len}"
                )));
            }
            Ok(())
        }
        Expr::StructLit { name, fields, ty } => {
            let def = struct_sigs.get(name.as_str()).ok_or_else(|| {
                HirError::Semantic(format!(
                    "in function `{in_function}`: struct literal references unresolved struct `{name}`"
                ))
            })?;
            if *ty != Ty::Struct(name.clone()) {
                return Err(HirError::Semantic(format!(
                    "in function `{in_function}`: struct literal for `{name}` declared as {ty:?}, expected {:?}",
                    Ty::Struct(name.clone())
                )));
            }

            let mut seen: HashSet<&str> = HashSet::new();
            for field_init in fields {
                validate_expr(
                    &field_init.value,
                    scope,
                    local_sigs,
                    import_sigs,
                    struct_sigs,
                    in_function,
                    false,
                )?;
                let field_def = def.fields.iter().find(|f| f.name == field_init.name).ok_or_else(|| {
                    HirError::Semantic(format!(
                        "in function `{in_function}`: struct `{name}` has no field `{}` (extra field in literal)",
                        field_init.name
                    ))
                })?;
                if !seen.insert(field_init.name.as_str()) {
                    return Err(HirError::Semantic(format!(
                        "in function `{in_function}`: struct literal for `{name}` initializes field `{}` more than once",
                        field_init.name
                    )));
                }
                if field_init.value.ty() != field_def.ty {
                    return Err(HirError::Semantic(format!(
                        "in function `{in_function}`: struct `{name}` field `{}` has type {:?}, expected {:?}",
                        field_init.name,
                        field_init.value.ty(),
                        field_def.ty
                    )));
                }
            }
            if seen.len() != def.fields.len() {
                let missing: Vec<&str> = def
                    .fields
                    .iter()
                    .map(|f| f.name.as_str())
                    .filter(|n| !seen.contains(n))
                    .collect();
                return Err(HirError::Semantic(format!(
                    "in function `{in_function}`: struct literal for `{name}` is missing field(s): {}",
                    missing.join(", ")
                )));
            }
            Ok(())
        }
        Expr::FieldAccess { base, field, ty } => {
            validate_expr(base, scope, local_sigs, import_sigs, struct_sigs, in_function, false)?;

            let Ty::Struct(struct_name) = base.ty() else {
                return Err(HirError::Semantic(format!(
                    "in function `{in_function}`: cannot access field `{field}` on non-struct type {:?}",
                    base.ty()
                )));
            };
            let def = struct_sigs.get(struct_name.as_str()).ok_or_else(|| {
                HirError::Semantic(format!(
                    "in function `{in_function}`: field access base has unresolved struct type `{struct_name}`"
                ))
            })?;
            let field_def = def.fields.iter().find(|f| f.name == *field).ok_or_else(|| {
                HirError::Semantic(format!(
                    "in function `{in_function}`: struct `{struct_name}` has no field `{field}` (unknown field access)"
                ))
            })?;
            if *ty != field_def.ty {
                return Err(HirError::Semantic(format!(
                    "in function `{in_function}`: field access `.{field}` declared as {ty:?}, expected {:?}",
                    field_def.ty
                )));
            }
            Ok(())
        }
    }
}

