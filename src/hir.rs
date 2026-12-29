//! JSON high-level IR (HIR) type definitions and semantic checks.
//!
//! The HIR is always fully typed: every node that produces a value carries
//! its `Ty` explicitly. The LLM front end is responsible for inferring a
//! concrete type even when the input source omits one — untyped-ness exists
//! only in the input, never in this representation.

use std::collections::{HashMap, HashSet};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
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

/// Name of the built-in heap-deallocation intrinsic. Takes exactly one
/// argument of type
/// [`Ty::Box`] and returns [`Ty::Unit`]. Legal as a bare statement via the
/// same generalized `Stmt::Expr` rule every other `unit`-typed call already
/// uses -- no separate statement-legality check needed. Freeing an already-
/// freed pointer, or unboxing one after it's been freed, traps via
/// `abort()` at runtime (see `lower.rs`) rather than corrupting memory.
/// Named `dealloc`, not `free` (renamed for clarity -- pairs with a future
/// `alloc` primitive; SPEC.md's "Vocabulary rename" roadmap) -- still
/// calls libc's real `free()` symbol at the LLVM level, only the HIR-level
/// intrinsic name changed.
pub const DEALLOC_INTRINSIC: &str = "dealloc";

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
    Array {
        elem: Box<Ty>,
        len: u32,
    },
    /// Names an [`AdtDef`] declared in [`Module::adts`] -- always resolved
    /// within the *same* module (no cross-module ADT sharing; see
    /// `validate`'s ADT-name resolution). A plain product type (what used
    /// to be a struct) is just an `AdtDef` with exactly one variant.
    Adt(String),
    /// A heap pointer to a value of the inner type. The only indirection
    /// mechanism in the language -- it exists specifically to let an ADT
    /// variant reference its own (or another) ADT type without creating an
    /// infinite-size type, the same role `Box<T>` plays in Rust's
    /// recursive enums. See `validate`'s self-reference check: a field
    /// typed `Ty::Box(_)` is never walked further when checking for
    /// infinite size, since a pointer is always the same size regardless
    /// of what it points to.
    Box(Box<Ty>),
    /// An opt-in ownership-tracked variant of [`Ty::Box`] -- identical in
    /// representation, allocation, and `free`-ability, but reading an
    /// `Owned`-typed variable anywhere except as `Expr::Unbox`'s direct
    /// operand consumes it (a compile-time move-check; see `validate`'s
    /// `check_owned_moves`). Raw `Ty::Box` has no such restriction --
    /// ownership is opt-in, not the default.
    Owned(Box<Ty>),
    /// A raw, untyped heap address (SPEC.md "Native Primitives, Part 2").
    /// Unlike `Ty::Box`/`Ty::Owned`, carries no payload type at the HIR
    /// level and gets none of their safety net -- no header word, no
    /// live/freed sentinel, no move-check. Produced by `Expr::Alloc`,
    /// read/written via `Expr::Load`/`Stmt::Store`, released via
    /// `dealloc` (which calls libc `free` directly for this type, with no
    /// header-word check -- there is no header to check).
    Ptr,
    /// An `i8`-width signed integer (SPEC.md "Native Primitives, Part
    /// 2b"). Same tier as `I64`/`F64`/`Bool` -- a plain scalar, not a
    /// pointer -- added to give `Expr::Load`/`Stmt::Store` a byte-sized
    /// value type, which naturalc-source string building (`to_str`,
    /// eventually relocated to `std` in Part 4b) needs to write one ASCII
    /// digit at a time.
    Byte,
}

/// Spelled exactly as the type appears in HIR JSON (`i64`,
/// `{"box":{"adt":"List"}}`), so a diagnostic fed back to the model names
/// types the way the model has to write them.
impl std::fmt::Display for Ty {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let json = serde_json::to_string(self).map_err(|_| std::fmt::Error)?;
        f.write_str(json.trim_matches('"'))
    }
}

/// A binary operator. Arithmetic operators (`Add`..`Rem`) require operands
/// of the same numeric type and produce that same type; comparisons
/// (`Eq`..`Ge`) require numeric (`i64`/`f64`) or `str` operands and produce
/// [`Ty::Bool`] -- `str` comparison is by content, byte-lexicographic for
/// ordering, the same semantics as Rust's `PartialEq`/`PartialOrd` for
/// `str`; logical operators (`And`, `Or`) require [`Ty::Bool`] operands and
/// produce [`Ty::Bool`]; `Concat` requires [`Ty::Str`] operands and
/// produces [`Ty::Str`], usable anywhere any other `str` value is (no
/// placement restriction, SPEC.md "Native Primitives, Part 4a").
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

/// A unary operator, used by [`Expr::Unary`]. `Neg` (arithmetic negation)
/// requires a [`Ty::I64`] or [`Ty::F64`] operand and produces that same
/// type; `Not` (boolean negation) requires [`Ty::Bool`] and produces
/// [`Ty::Bool`]. Unlike `BinOp::Concat`, neither has a placement
/// restriction -- no allocation or runtime string value is involved.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UnaryOp {
    Neg,
    Not,
}

/// A single function parameter, and also an ADT variant field declaration
/// (see [`VariantDef`]) -- both are just "a name with a type".
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Param {
    pub name: String,
    pub ty: Ty,
}

/// A user-defined algebraic data type (sum of products), declared at
/// [`Module::adts`] and referenced elsewhere via [`Ty::Adt`] (by name,
/// same-module only). A plain product type (what used to be a struct) is
/// just an `AdtDef` with exactly one variant; variant names and field
/// names (within one variant) must each be unique.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AdtDef {
    pub name: String,
    pub variants: Vec<VariantDef>,
}

/// One variant of an [`AdtDef`]: a name plus its ordered, typed fields.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct VariantDef {
    pub name: String,
    pub fields: Vec<Param>,
}

/// One `name: value` pair in an [`Expr::AdtLit`]. A `Vec` (not a JSON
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
    IntLit {
        value: i64,
        ty: Ty,
    },
    FloatLit {
        value: f64,
        ty: Ty,
    },
    BoolLit {
        value: bool,
        ty: Ty,
    },
    StrLit {
        value: String,
        ty: Ty,
    },
    Var {
        name: String,
        ty: Ty,
    },
    Call {
        callee: String,
        args: Vec<Expr>,
        ty: Ty,
    },
    Binary {
        op: BinOp,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
        ty: Ty,
    },
    /// A unary operator applied to `value` -- see [`UnaryOp`]. Legal
    /// anywhere an ordinary `Expr` is (no placement restriction).
    Unary {
        op: UnaryOp,
        value: Box<Expr>,
        ty: Ty,
    },
    /// A fixed-size array literal. `elements.len()` must equal `ty`'s
    /// declared `len`, and every element's type must equal `ty`'s `elem`.
    ArrayLit {
        elements: Vec<Expr>,
        ty: Ty,
    },
    /// `array[index]`. `index` must be `i64`; `ty` is the array's element
    /// type. A runtime out-of-range index traps rather than reading
    /// out-of-bounds memory -- see `lower.rs` (Task 18).
    Index {
        array: Box<Expr>,
        index: Box<Expr>,
        ty: Ty,
    },
    /// Constructs one variant's value of an ADT. `variant` must be
    /// declared on the `adt` named [`AdtDef`]; `fields` must supply every
    /// field of that variant exactly once, each with a matching type;
    /// `ty` must equal `Ty::Adt(adt)`.
    AdtLit {
        adt: String,
        variant: String,
        fields: Vec<FieldInit>,
        ty: Ty,
    },
    /// Extracts `value`'s runtime variant discriminant as `Ty::I64`
    /// (0-based, declaration order). This is how a program implements
    /// "pattern matching": compare the tag with an int literal, then
    /// `CondJump` on the comparison. `value` must be ADT-typed; `ty` must
    /// be [`Ty::I64`].
    AdtTag {
        value: Box<Expr>,
        ty: Ty,
    },
    /// Reads a field out of `value`, assuming its runtime tag equals
    /// `variant`. `value` must be `Ty::Adt`-typed; `variant` must be
    /// declared on that ADT; `field` must exist on that variant; `ty` must
    /// equal the field's declared type. **Statically unchecked, runtime-
    /// trapping**: whether `value`'s actual tag equals `variant` is not
    /// verifiable at compile time (that's what `AdtTag` is for) -- a real
    /// mismatch traps via `abort()` at lowering, same posture as array
    /// out-of-bounds indexing. There is no syntax for writing through a
    /// field -- ADT values are read-only after construction, same stance
    /// as arrays and (formerly) structs.
    AdtField {
        value: Box<Expr>,
        variant: String,
        field: String,
        ty: Ty,
    },
    /// Heap-allocates space for `value`'s type, stores it, and produces a
    /// `Ty::Box(value.ty())` pointer. `ty` must equal that.
    Box {
        value: Box<Expr>,
        ty: Ty,
    },
    /// Dereferences a `Ty::Box(inner)` pointer, loading the pointee. `ty`
    /// must equal `inner`.
    Unbox {
        value: Box<Expr>,
        ty: Ty,
    },
    /// Calls a named native (C ABI) function with a declared signature --
    /// see SPEC.md's "Native Primitives, Part 1". `symbol` is plain data
    /// (the external function's name), not a HIR identifier -- it is not
    /// checked against `check_identifier`'s reserved-name rules, since it
    /// names something outside this module entirely, not something being
    /// declared. `param_tys`/`ty` are restricted to types with an
    /// unambiguous C ABI mapping (`I64`, `F64`, `Bool`, `Str`, `Ptr`, and
    /// `Unit` for `ty` only) -- `Array`/`Adt`/`Owned`/`Box` have
    /// naturalc-specific layout a foreign function can't be assumed to
    /// understand. `variadic_args` (SPEC.md "Native Primitives, Part
    /// 1b") is a separate trailing list of arguments passed to a truly
    /// variadic C function (e.g. `snprintf`) -- defaults to empty, in
    /// which case lowering is identical to before this field existed.
    /// Each entry must independently satisfy the same
    /// `is_extern_representable` restriction as `param_tys`. A non-empty
    /// `variadic_args` changes `lower.rs`'s emitted `declare`/`call`
    /// shape to the fixed-prototype-prefix-plus-`...` form a variadic
    /// call requires -- see `lower.rs`'s `declare_extern`.
    Extern {
        symbol: String,
        args: Vec<Expr>,
        param_tys: Vec<Ty>,
        #[serde(default)]
        variadic_args: Vec<Expr>,
        ty: Ty,
    },
    /// Raw-allocates `size` bytes on the heap and produces a `Ty::Ptr`
    /// pointer to it -- no header word, no live/freed sentinel (see
    /// `Expr::Box`, which does write one; SPEC.md "Native Primitives,
    /// Part 2"). `size` must be `Ty::I64`; `ty` must be `Ty::Ptr`.
    Alloc {
        size: Box<Expr>,
        ty: Ty,
    },
    /// Reads a `ty`-typed value from `ptr + offset` bytes (SPEC.md
    /// "Native Primitives, Part 2"). `ptr` must be `Ty::Ptr`; `offset`
    /// must be `Ty::I64`; `ty` may be any representable type except
    /// `Unit`, `Ty::Box`, or `Ty::Owned` (excluded so this can never
    /// bypass `Unbox`'s header-word check -- see
    /// `is_load_store_representable`).
    Load {
        ptr: Box<Expr>,
        offset: Box<Expr>,
        ty: Ty,
    },
    /// Converts `value` to type `to` (SPEC.md "Native Primitives, Part
    /// 2b"). `ty` must equal `to`. Restricted to the 6 directed pairs
    /// among `{I64, F64, Byte}` -- see `validate_expr`'s `Expr::Cast` arm
    /// for the exact table. Same-type casts and any pair touching
    /// `Bool`/`Str`/`Ptr`/`Array`/`Adt`/`Unit`/`Box`/`Owned` are rejected.
    Cast {
        value: Box<Expr>,
        to: Ty,
        ty: Ty,
    },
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
            | Expr::Unary { ty, .. }
            | Expr::ArrayLit { ty, .. }
            | Expr::Index { ty, .. }
            | Expr::AdtLit { ty, .. }
            | Expr::AdtTag { ty, .. }
            | Expr::AdtField { ty, .. }
            | Expr::Box { ty, .. }
            | Expr::Unbox { ty, .. }
            | Expr::Extern { ty, .. }
            | Expr::Alloc { ty, .. }
            | Expr::Load { ty, .. }
            | Expr::Cast { ty, .. } => ty.clone(),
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
    /// Zig-style RAII: schedules `expr` (must be a `unit`-typed call, same
    /// rule as `Stmt::Expr`) to run exactly once, automatically, before
    /// every `Return` in this function -- function-scoped, not
    /// block-scoped, since this language has no nested block structure
    /// for a narrower scope to attach to. Does not run if the function
    /// exits via the `exit` intrinsic. Multiple `Defer`s in one function
    /// run in reverse (LIFO) order of their textual position.
    Defer {
        expr: Expr,
    },
    /// Writes `value` to `ptr + offset` bytes (SPEC.md "Native
    /// Primitives, Part 2"). `ptr` must be `Ty::Ptr`; `offset` must be
    /// `Ty::I64`; `value`'s type is restricted the same way
    /// `Expr::Load`'s `ty` is (see `is_load_store_representable`).
    Store {
        ptr: Expr,
        offset: Expr,
        value: Expr,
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
    /// One-line human-readable description of this function's behavior,
    /// used only to build the dynamic "naturalc's standard library" section
    /// of `SYSTEM_PROMPT` (see `frontend::stdlib_docs`) from library `.nir`
    /// files -- never validated/lowered, purely prompt-generation metadata.
    /// Defaults empty so ordinary (non-library) HIR the LLM emits, which
    /// never sets this, still parses unchanged.
    #[serde(default)]
    pub doc: String,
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
    pub adts: Vec<AdtDef>,
    pub functions: Vec<Function>,
    /// One-line human-readable description of this library module as a
    /// whole, same prompt-generation-only purpose as `Function::doc`.
    #[serde(default)]
    pub doc: String,
}

impl Module {
    /// Strips this module down to a [`ModuleSkeleton`] -- every function's
    /// signature, no bodies. Used by the CLI's JSON dev-path frontend
    /// (which never calls an LLM, so Pass 1 of the "Agentic Frontend"
    /// two-stage generation has nothing to actually generate) and by
    /// [`crate::frontend::MockFrontend`]'s default skeleton response, so
    /// both share one place that knows how a `Module` maps onto its own
    /// skeleton shape.
    pub fn to_skeleton(&self) -> ModuleSkeleton {
        ModuleSkeleton {
            name: self.name.clone(),
            exports: self.exports.clone(),
            imports: self.imports.clone(),
            adts: self.adts.clone(),
            functions: self
                .functions
                .iter()
                .map(|f| FunctionSignature {
                    name: f.name.clone(),
                    params: f.params.clone(),
                    ret_ty: f.ret_ty.clone(),
                    doc: f.doc.clone(),
                })
                .collect(),
            doc: self.doc.clone(),
        }
    }
}

/// A function's signature only -- name, params, return type -- with no
/// `body` field anywhere on this type. Used by [`ModuleSkeleton`] (see
/// SPEC.md's "Agentic Frontend" section): a signature-only response the
/// LLM front end produces in a first pass, before any function body is
/// generated. Deliberately not `Function` with an empty `body` -- that
/// would make a skeleton look like a partially-valid `Module`, which it
/// is not (it is never accepted by [`validate`], which assumes every
/// function has a real, terminator-ending body).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FunctionSignature {
    pub name: String,
    #[serde(default)]
    pub params: Vec<Param>,
    pub ret_ty: Ty,
    /// One-line description of this function's behavior -- the model is
    /// asked to fill this in during Pass 1 (skeleton) for any exported
    /// function, since a sibling file's Pass 2 only ever sees the skeleton
    /// (never the body) of another module it calls into. Same prompt-
    /// generation-only role as `Function::doc`, just filled by the model
    /// here instead of hand-authored. Defaults empty for a skeleton the
    /// model didn't annotate, or one built by `Module::to_skeleton` from
    /// HIR that has no `doc` of its own.
    #[serde(default)]
    pub doc: String,
}

/// A module's signature-only shape: name, `exports`, `imports`, `adts`
/// (unchanged from [`Module`] -- ADTs and imports have no bodies to
/// omit), and every function's [`FunctionSignature`] only. Produced by
/// the first of the two LLM calls the "Agentic Frontend" feature makes
/// per module; see [`validate_skeleton_linkage`] for the cross-module
/// check this type enables before any function body is ever generated.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ModuleSkeleton {
    pub name: String,
    #[serde(default)]
    pub exports: Vec<String>,
    #[serde(default)]
    pub imports: Vec<Import>,
    #[serde(default)]
    pub adts: Vec<AdtDef>,
    pub functions: Vec<FunctionSignature>,
    /// Same role as `Module::doc` -- see `FunctionSignature::doc`.
    #[serde(default)]
    pub doc: String,
}

/// Most errors one check reports before the rest are summarized as a single
/// `... and N more` line. Keeps a repair prompt readable.
const MAX_REPORTED_ERRORS: usize = 20;

/// Parse and semantically validate a HIR module from its JSON text. A JSON
/// that does not fit the schema reports every bad function, statement, and
/// field by path (see [`schema_failure`]).
pub fn parse_module(json: &str) -> Result<Module, HirError> {
    match serde_json::from_str::<Module>(json) {
        Ok(module) => {
            validate(&module)?;
            Ok(module)
        }
        Err(err) => Err(schema_failure(json, &err, false)),
    }
}

/// Parse a [`ModuleSkeleton`] from its JSON text. Schema checks only; no
/// semantic validation (a skeleton has no bodies to validate).
pub fn parse_skeleton(json: &str) -> Result<ModuleSkeleton, HirError> {
    serde_json::from_str::<ModuleSkeleton>(json).map_err(|err| schema_failure(json, &err, true))
}

/// The `Parse` error for JSON that did not deserialize. Serde's own message
/// names no location (and a compact re-serialized module has no line to
/// point at), so this re-walks the document to name each bad function,
/// statement, and expression by JSON path. Falls back to serde's message when
/// the walk finds nothing, or when the text is not JSON at all.
fn schema_failure(json: &str, err: &serde_json::Error, skeleton: bool) -> HirError {
    let mut errs = Vec::new();
    if let Ok(root) = serde_json::from_str::<Value>(json) {
        top_level_schema_errors(&root, skeleton, &mut errs);
    }
    HirError::Parse(join_capped(errs).unwrap_or_else(|| err.to_string()))
}

/// Deduplicates, caps, and joins one-per-line error messages. `None` when
/// there are none.
fn join_capped(mut errs: Vec<String>) -> Option<String> {
    let mut seen = HashSet::new();
    errs.retain(|e| seen.insert(e.clone()));
    if errs.is_empty() {
        return None;
    }
    let extra = errs.len().saturating_sub(MAX_REPORTED_ERRORS);
    errs.truncate(MAX_REPORTED_ERRORS);
    if extra > 0 {
        errs.push(format!("... and {extra} more"));
    }
    Some(errs.join("\n"))
}

/// A schema checker for one JSON value at a location: pushes zero or more
/// located messages.
type Check = fn(&Value, &str, &mut Vec<String>);

/// `loc` extended by an object key. Keys of a function or statement follow
/// its `name (`x`)` label with a space, so `functions[0] (`main`) body[3]`.
fn sub_loc(loc: &str, key: &str) -> String {
    if loc.is_empty() {
        key.to_string()
    } else if loc.ends_with(')') {
        format!("{loc} {key}")
    } else {
        format!("{loc}.{key}")
    }
}

fn at(loc: &str, msg: impl std::fmt::Display) -> String {
    if loc.is_empty() {
        msg.to_string()
    } else {
        format!("{loc}: {msg}")
    }
}

fn check_as<T: DeserializeOwned>(v: &Value, loc: &str, errs: &mut Vec<String>) {
    if let Err(err) = T::deserialize(v) {
        errs.push(at(loc, err));
    }
}

/// An array whose items are each checked as `T`, or the whole value as
/// `Vec<T>` when it is not an array.
fn each<T: DeserializeOwned>(v: &Value, loc: &str, errs: &mut Vec<String>) {
    match v.as_array() {
        Some(items) => {
            for (i, item) in items.iter().enumerate() {
                check_as::<T>(item, &format!("{loc}[{i}]"), errs);
            }
        }
        None => check_as::<Vec<T>>(v, loc, errs),
    }
}

/// [`each`] for an array of nodes that get their own children checks.
fn each_node<T: DeserializeOwned>(
    v: &Value,
    loc: &str,
    errs: &mut Vec<String>,
    children: fn(&Map<String, Value>, &str, &mut Vec<String>),
) {
    match v.as_array() {
        Some(items) => {
            for (i, item) in items.iter().enumerate() {
                check_node::<T>(item, &format!("{loc}[{i}]"), errs, children);
            }
        }
        None => check_as::<Vec<T>>(v, loc, errs),
    }
}

fn known_keys(obj: &Map<String, Value>, loc: &str, known: &[&str], errs: &mut Vec<String>) {
    for key in obj.keys().filter(|k| !known.contains(&k.as_str())) {
        errs.push(at(loc, format!("unknown field `{key}`")));
    }
}

fn field(
    obj: &Map<String, Value>,
    loc: &str,
    key: &str,
    required: bool,
    check: Check,
    errs: &mut Vec<String>,
) {
    match obj.get(key) {
        Some(v) => check(v, &sub_loc(loc, key), errs),
        None if required => errs.push(at(loc, format!("missing field `{key}`"))),
        None => {}
    }
}

/// Checks one node as `T`. When it fails, its children are checked first,
/// so the report names the innermost bad piece; the node itself is reported
/// only when no child is at fault.
fn check_node<T: DeserializeOwned>(
    v: &Value,
    loc: &str,
    errs: &mut Vec<String>,
    children: fn(&Map<String, Value>, &str, &mut Vec<String>),
) {
    let Err(err) = T::deserialize(v) else {
        return;
    };
    let Some(obj) = v.as_object() else {
        errs.push(at(loc, err));
        return;
    };
    let before = errs.len();
    children(obj, loc, errs);
    if errs.len() == before {
        errs.push(at(loc, err));
    }
}

/// Children of a `kind`-tagged expression or statement: every field but the tag.
fn descend_children(obj: &Map<String, Value>, loc: &str, errs: &mut Vec<String>) {
    for (key, child) in obj.iter().filter(|(k, _)| k.as_str() != "kind") {
        descend_value(child, &sub_loc(loc, key), errs);
    }
}

/// Finds expressions inside an arbitrary sub-value, through plain objects
/// (a `FieldInit`, a `Ty`) and arrays, and checks each one it finds.
fn descend_value(v: &Value, loc: &str, errs: &mut Vec<String>) {
    match v {
        Value::Object(obj) if obj.contains_key("kind") => {
            check_node::<Expr>(v, loc, errs, descend_children);
        }
        Value::Object(obj) => descend_children(obj, loc, errs),
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                descend_value(item, &format!("{loc}[{i}]"), errs);
            }
        }
        _ => {}
    }
}

fn stmt_list(v: &Value, loc: &str, errs: &mut Vec<String>) {
    each_node::<Stmt>(v, loc, errs, descend_children);
}

/// A function's or skeleton signature's fields. `with_body` is false for a
/// skeleton, where `body` is unknown.
fn callable_children(obj: &Map<String, Value>, loc: &str, errs: &mut Vec<String>, with_body: bool) {
    let label = match obj.get("name").and_then(Value::as_str) {
        Some(name) => format!("{loc} (`{name}`)"),
        None => loc.to_string(),
    };
    let mut known = vec!["name", "params", "ret_ty", "doc"];
    if with_body {
        known.push("body");
    }
    known_keys(obj, &label, &known, errs);
    field(obj, &label, "name", true, check_as::<String>, errs);
    field(obj, &label, "params", false, each::<Param>, errs);
    field(obj, &label, "ret_ty", true, check_as::<Ty>, errs);
    if with_body {
        field(obj, &label, "body", true, stmt_list, errs);
    }
    field(obj, &label, "doc", false, check_as::<String>, errs);
}

fn function_children(obj: &Map<String, Value>, loc: &str, errs: &mut Vec<String>) {
    callable_children(obj, loc, errs, true);
}

fn signature_children(obj: &Map<String, Value>, loc: &str, errs: &mut Vec<String>) {
    callable_children(obj, loc, errs, false);
}

fn functions_check(v: &Value, loc: &str, errs: &mut Vec<String>) {
    each_node::<Function>(v, loc, errs, function_children);
}

fn signatures_check(v: &Value, loc: &str, errs: &mut Vec<String>) {
    each_node::<FunctionSignature>(v, loc, errs, signature_children);
}

/// The module's (or skeleton's) own fields, then every function's.
fn top_level_schema_errors(root: &Value, skeleton: bool, errs: &mut Vec<String>) {
    let Some(obj) = root.as_object() else {
        errs.push("expected a JSON object at the top level".to_string());
        return;
    };
    known_keys(
        obj,
        "",
        &["name", "exports", "imports", "adts", "functions", "doc"],
        errs,
    );
    field(obj, "", "name", true, check_as::<String>, errs);
    field(obj, "", "exports", false, each::<String>, errs);
    field(obj, "", "imports", false, each::<Import>, errs);
    field(obj, "", "adts", false, each::<AdtDef>, errs);
    let functions: Check = if skeleton {
        signatures_check
    } else {
        functions_check
    };
    field(obj, "", "functions", true, functions, errs);
    field(obj, "", "doc", false, check_as::<String>, errs);
}

/// A type's JSON spelling (`i64`, `{"box":"i64"}`, `add`), as a string.
fn json_name<T: Serialize>(value: &T) -> String {
    serde_json::to_string(value)
        .unwrap_or_default()
        .trim_matches('"')
        .to_string()
}

/// Spelled as HIR JSON (`add`, `neg`), so diagnostics match the input format.
impl std::fmt::Display for BinOp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&json_name(self))
    }
}

/// Spelled as HIR JSON (`neg`, `not`).
impl std::fmt::Display for UnaryOp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&json_name(self))
    }
}

/// One cross-module linkage problem found by [`linkage_issues`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkageIssue {
    pub message: String,
    /// Indices (into the checked slice) of the modules that could fix this
    /// by changing, best candidate first -- lets the pipeline send the
    /// issue back to the file at fault instead of failing the compile.
    pub modules: Vec<usize>,
}

/// Cross-module linkage checks for a set of modules meant to be linked
/// together: every `exports` entry names a function that module actually
/// defines; no two modules export the same symbol name (a real collision at
/// link time); every `imports` entry resolves to exactly one exporting
/// module whose actual signature matches what the importer declared; and
/// every ADT that signature mentions is declared identically on both sides
/// (ADTs are module-local, so the same name may carry different layouts).
/// Symbol linkage is always resolved this way -- deterministically, from the
/// HIR the modules declare -- never re-inferred by the LLM. Reports every
/// issue, not just the first.
pub fn linkage_issues(skeletons: &[ModuleSkeleton]) -> Vec<LinkageIssue> {
    let mut issues = Vec::new();
    let mut exporters: HashMap<&str, (usize, &FunctionSignature)> = HashMap::new();

    for (i, module) in skeletons.iter().enumerate() {
        for export in &module.exports {
            let Some(function) = module.functions.iter().find(|f| &f.name == export) else {
                issues.push(LinkageIssue {
                    message: format!(
                        "module `{}`: exports `{export}` but defines no function with that name",
                        module.name
                    ),
                    modules: vec![i],
                });
                continue;
            };
            if let Some((first, _)) = exporters.get(export.as_str()) {
                issues.push(LinkageIssue {
                    message: format!(
                        "duplicate export `{export}`: defined in both module `{}` and module `{}`",
                        skeletons[*first].name, module.name
                    ),
                    modules: vec![i, *first],
                });
                continue;
            }
            exporters.insert(export, (i, function));
        }
    }

    for (i, module) in skeletons.iter().enumerate() {
        for import in &module.imports {
            let Some((exporter, function)) = exporters.get(import.name.as_str()) else {
                issues.push(LinkageIssue {
                    message: format!(
                        "module `{}`: imports `{}` but no module exports a function with that name",
                        module.name, import.name
                    ),
                    modules: vec![i],
                });
                continue;
            };
            let exporter_module = &skeletons[*exporter];
            let export_params: Vec<Ty> = function.params.iter().map(|p| p.ty.clone()).collect();
            if export_params != import.params || function.ret_ty != import.ret_ty {
                issues.push(LinkageIssue {
                    message: format!(
                        "module `{}`: imports `{}` as {}, but module `{}` exports it as {}",
                        module.name,
                        import.name,
                        signature_text(&import.params, &import.ret_ty),
                        exporter_module.name,
                        signature_text(&export_params, &function.ret_ty)
                    ),
                    modules: vec![i, *exporter],
                });
                continue;
            }
            let mut checked = HashSet::new();
            for ty in import.params.iter().chain([&import.ret_ty]) {
                if let Some(adt) =
                    mismatched_adt(ty, &module.adts, &exporter_module.adts, &mut checked)
                {
                    issues.push(LinkageIssue {
                        message: format!(
                            "module `{}`: imports `{}` from module `{}`, but the two modules declare ADT `{adt}` differently -- its variants and fields must be identical (same names, types, and order) in both",
                            module.name, import.name, exporter_module.name
                        ),
                        modules: vec![i, *exporter],
                    });
                    break;
                }
            }
        }
    }

    issues
}

fn signature_text(params: &[Ty], ret_ty: &Ty) -> String {
    let params: Vec<String> = params.iter().map(Ty::to_string).collect();
    format!("({}) -> {ret_ty}", params.join(", "))
}

/// The first ADT reachable from `ty` whose definition differs between two
/// modules, if any -- looks through arrays, `box`/`owned`, and nested ADT
/// fields, since every one of those layouts crosses the call boundary.
fn mismatched_adt(
    ty: &Ty,
    ours: &[AdtDef],
    theirs: &[AdtDef],
    checked: &mut HashSet<String>,
) -> Option<String> {
    match ty {
        Ty::Array { elem: inner, .. } | Ty::Box(inner) | Ty::Owned(inner) => {
            mismatched_adt(inner, ours, theirs, checked)
        }
        Ty::Adt(name) => {
            if !checked.insert(name.clone()) {
                return None;
            }
            let ours_def = ours.iter().find(|d| &d.name == name);
            if ours_def != theirs.iter().find(|d| &d.name == name) {
                return Some(name.clone());
            }
            ours_def?
                .variants
                .iter()
                .flat_map(|v| &v.fields)
                .find_map(|f| mismatched_adt(&f.ty, ours, theirs, checked))
        }
        _ => None,
    }
}

/// [`linkage_issues`] over full modules, as a single pass/fail result
/// carrying every issue, one per line.
pub fn validate_linkage(modules: &[Module]) -> Result<(), HirError> {
    let skeletons: Vec<ModuleSkeleton> = modules.iter().map(Module::to_skeleton).collect();
    validate_skeleton_linkage(&skeletons)
}

/// [`validate_linkage`] for the skeleton stage, before any body exists.
pub fn validate_skeleton_linkage(skeletons: &[ModuleSkeleton]) -> Result<(), HirError> {
    let issues = linkage_issues(skeletons);
    if issues.is_empty() {
        return Ok(());
    }
    let messages: Vec<String> = issues.into_iter().map(|i| i.message).collect();
    Err(HirError::Semantic(messages.join("\n")))
}

/// Names that would collide with an LLVM runtime symbol or intrinsic. Only
/// function, import, and export names become LLVM symbols, so only those are
/// checked against this list; locals, labels, and the rest need syntax only.
const RESERVED_SYMBOLS: &[&str] = &[
    DEALLOC_INTRINSIC,
    "printf",
    "abort",
    "malloc",
    "strtoll",
    "strtod",
    "dprintf",
    "strcmp",
    "snprintf",
    "strlen",
    "strcpy",
    "strcat",
    "_exit",
    "_Exit",
];

/// Functions that `lib/std` provides, but that a module must import; a call
/// without an import gets a hint saying so.
const STDLIB_CALLEES: &[&str] = &["print", "exit", "int_to_str", "float_to_str", "bool_to_str"];

/// `[A-Za-z_][A-Za-z0-9_]*`: the HIR's identifier grammar, which is also a
/// valid C identifier (so an `extern` symbol can use it too).
fn is_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(first) if first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn check_identifier(name: &str, context: &str) -> Result<(), HirError> {
    if is_identifier(name) {
        return Ok(());
    }
    Err(HirError::Semantic(format!(
        "{context} `{name}` is not a valid identifier; expected [A-Za-z_][A-Za-z0-9_]*"
    )))
}

/// [`check_identifier`] plus the runtime-symbol list, for names that become
/// LLVM symbols.
fn check_symbol_name(name: &str, context: &str) -> Result<(), HirError> {
    check_identifier(name, context)?;
    if RESERVED_SYMBOLS.contains(&name) {
        return Err(HirError::Semantic(format!(
            "{context} `{name}` conflicts with a built-in intrinsic or runtime symbol"
        )));
    }
    Ok(())
}

/// Labels additionally avoid `entry`, the name lowering gives the function's
/// own entry block.
fn check_label(name: &str, loc: &str) -> Result<(), HirError> {
    check_identifier(name, &format!("{loc}: label name"))?;
    if name == "entry" {
        return Err(HirError::Semantic(format!(
            "{loc}: label `entry` is a reserved compiler symbol"
        )));
    }
    Ok(())
}

fn check_value_ty(ty: &Ty, context: &str) -> Result<(), HirError> {
    if *ty == Ty::Unit {
        return Err(HirError::Semantic(format!(
            "{context} cannot have type unit"
        )));
    }
    match ty {
        Ty::Array { elem, .. } => check_value_ty(elem, context),
        Ty::Box(inner) | Ty::Owned(inner) => check_value_ty(inner, context),
        _ => Ok(()),
    }
}

fn message(err: HirError) -> String {
    match err {
        HirError::Semantic(msg) | HirError::Parse(msg) => msg,
    }
}

fn push_if_err(errs: &mut Vec<String>, result: Result<(), HirError>) {
    if let Err(err) = result {
        errs.push(message(err));
    }
}

/// The closest candidate to `name` when it is a plausible typo, as a
/// `; did you mean ...?` suffix. Empty when none is close.
fn did_you_mean<'a>(name: &str, candidates: impl Iterator<Item = &'a str>) -> String {
    let limit = if name.chars().count() <= 4 { 1 } else { 2 };
    match candidates
        .map(|c| (edit_distance(name, c), c))
        .filter(|(d, _)| *d <= limit)
        .min()
    {
        Some((_, close)) => format!("; did you mean `{close}`?"),
        None => String::new(),
    }
}

/// Levenshtein distance over chars.
fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut cur = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != *cb);
            cur.push((prev[j] + cost).min(prev[j + 1] + 1).min(cur[j] + 1));
        }
        prev = cur;
    }
    prev[b.len()]
}

/// Module-level declarations visible to every function body. Keys borrow
/// from the module; the first declaration of a duplicate name wins.
struct Env<'m> {
    adts: HashMap<&'m str, &'m AdtDef>,
    /// Module-local functions: name -> (param types, return type).
    locals: HashMap<&'m str, (Vec<Ty>, Ty)>,
    /// Imports: name -> (param types, return type).
    imports: HashMap<&'m str, (Vec<Ty>, Ty)>,
}

/// Run semantic checks over an already-deserialized module, collecting every
/// independent error into one message, one error per line (capped; see
/// [`MAX_REPORTED_ERRORS`]). Checking continues past an error: a `let` with
/// a bad initializer still declares its name, so later uses don't cascade.
///
/// Checks: identifiers and reserved symbols; ADT layout and self-reference;
/// exports and imports; function signatures and `main`'s shape; per-statement
/// typing, scoping, jumps, termination, ownership moves; and `extern` symbols.
pub fn validate(module: &Module) -> Result<(), HirError> {
    let mut errs = Vec::new();
    validate_module(module, &mut errs);
    match join_capped(errs) {
        None => Ok(()),
        Some(msg) => Err(HirError::Semantic(msg)),
    }
}

fn validate_module(module: &Module, errs: &mut Vec<String>) {
    push_if_err(errs, check_identifier(&module.name, "module name"));

    let mut env = Env {
        adts: HashMap::new(),
        locals: HashMap::new(),
        imports: HashMap::new(),
    };
    for def in &module.adts {
        push_if_err(errs, check_identifier(&def.name, "ADT name"));
        if env.adts.contains_key(def.name.as_str()) {
            errs.push(format!("duplicate ADT definition `{}`", def.name));
        } else {
            env.adts.insert(def.name.as_str(), def);
        }

        let mut variant_names: HashSet<&str> = HashSet::new();
        for variant in &def.variants {
            push_if_err(
                errs,
                check_identifier(&variant.name, &format!("ADT `{}` variant name", def.name)),
            );
            if !variant_names.insert(variant.name.as_str()) {
                errs.push(format!(
                    "ADT `{}`: duplicate variant `{}`",
                    def.name, variant.name
                ));
            }
            let mut field_names: HashSet<&str> = HashSet::new();
            for field in &variant.fields {
                let ctx = format!(
                    "ADT `{}` variant `{}` field `{}`",
                    def.name, variant.name, field.name
                );
                push_if_err(
                    errs,
                    check_identifier(
                        &field.name,
                        &format!("ADT `{}` variant `{}` field name", def.name, variant.name),
                    ),
                );
                push_if_err(errs, check_value_ty(&field.ty, &ctx));
                if !field_names.insert(field.name.as_str()) {
                    errs.push(format!(
                        "ADT `{}` variant `{}`: duplicate field `{}`",
                        def.name, variant.name, field.name
                    ));
                }
            }
        }
    }

    // Resolution and self-reference need every ADT name declared first.
    for def in &module.adts {
        for variant in &def.variants {
            for field in &variant.fields {
                push_if_err(
                    errs,
                    check_ty_resolves(
                        &field.ty,
                        &env.adts,
                        &format!(
                            "ADT `{}` variant `{}` field `{}`",
                            def.name, variant.name, field.name
                        ),
                    ),
                );
            }
        }
        push_if_err(errs, check_no_self_reference(&def.name, &env.adts));
    }

    let defined: HashSet<&str> = module.functions.iter().map(|f| f.name.as_str()).collect();
    let mut exported: HashSet<&str> = HashSet::new();
    for export in &module.exports {
        if let Err(err) = check_symbol_name(export, "export name") {
            errs.push(message(err));
        } else if !exported.insert(export.as_str()) {
            errs.push(format!("duplicate export `{export}`"));
        } else if !defined.contains(export.as_str()) {
            errs.push(format!(
                "exports `{export}` but defines no function with that name"
            ));
        }
    }

    for import in &module.imports {
        push_if_err(errs, check_symbol_name(&import.name, "import name"));
        for param_ty in &import.params {
            let ctx = format!("import `{}` parameter", import.name);
            push_if_err(errs, check_value_ty(param_ty, &ctx));
            push_if_err(errs, check_ty_resolves(param_ty, &env.adts, &ctx));
        }
        push_if_err(
            errs,
            check_ty_resolves(
                &import.ret_ty,
                &env.adts,
                &format!("import `{}` return type", import.name),
            ),
        );
        if env.imports.contains_key(import.name.as_str()) {
            errs.push(format!("duplicate import `{}`", import.name));
        } else {
            env.imports.insert(
                import.name.as_str(),
                (import.params.clone(), import.ret_ty.clone()),
            );
        }
    }

    for f in &module.functions {
        push_if_err(errs, check_symbol_name(&f.name, "function name"));
        if env.imports.contains_key(f.name.as_str()) {
            errs.push(format!(
                "function `{}` collides with an import of the same name",
                f.name
            ));
        }
        if env.locals.contains_key(f.name.as_str()) {
            errs.push(format!("duplicate function `{}`", f.name));
        } else {
            env.locals.insert(
                f.name.as_str(),
                (
                    f.params.iter().map(|p| p.ty.clone()).collect(),
                    f.ret_ty.clone(),
                ),
            );
        }
    }

    for function in &module.functions {
        validate_function(function, &env, errs);
    }
}

fn validate_function(function: &Function, env: &Env<'_>, errs: &mut Vec<String>) {
    let fname = function.name.as_str();
    let mut param_names: HashSet<&str> = HashSet::new();
    let mut scope: HashMap<&str, Ty> = HashMap::new();
    for param in &function.params {
        push_if_err(
            errs,
            check_identifier(&param.name, &format!("function `{fname}` parameter name")),
        );
        if !param_names.insert(param.name.as_str()) {
            errs.push(format!(
                "function `{fname}`: duplicate parameter `{}`",
                param.name
            ));
        }
        let ctx = format!("function `{fname}` param `{}`", param.name);
        push_if_err(errs, check_value_ty(&param.ty, &ctx));
        push_if_err(errs, check_ty_resolves(&param.ty, &env.adts, &ctx));
        scope
            .entry(param.name.as_str())
            .or_insert_with(|| param.ty.clone());
    }
    // `main`'s params are sourced from the compiled binary's own CLI `argv`
    // (see `lower.rs`), which only has a defined conversion for scalar
    // numeric/string types -- there's no established CLI convention yet for
    // a `bool`/array/ADT argument, so reject it here rather than guess one.
    // Its LLVM signature also differs from its HIR one, so calling it is
    // rejected too (see `Expr::Call`).
    if fname == "main" {
        for param in &function.params {
            if !matches!(param.ty, Ty::I64 | Ty::F64 | Ty::Str) {
                errs.push(format!(
                    "in function `main`: param `{}` has type {}, but `main`'s CLI-sourced params must be i64, f64, or str",
                    param.name, param.ty
                ));
            }
        }
        if function.ret_ty != Ty::I64 {
            errs.push(format!(
                "function `main` must return i64, got {}",
                function.ret_ty
            ));
        }
    }
    push_if_err(
        errs,
        check_ty_resolves(
            &function.ret_ty,
            &env.adts,
            &format!("function `{fname}` return type"),
        ),
    );

    let mut body = BodyCheck {
        env,
        fname,
        ret_ty: &function.ret_ty,
        labels: HashSet::new(),
        moved: HashSet::new(),
        scope,
        errs: Vec::new(),
    };
    body.run(&function.body);
    errs.append(&mut body.errs);
}

/// "in function `f`: body[3] (let `x`)": the statement's location, 0-based
/// to match the JSON `body` array.
fn stmt_loc(fname: &str, index: usize, stmt: &Stmt) -> String {
    let what = match stmt {
        Stmt::Expr { .. } => "expr".to_string(),
        Stmt::Return { .. } => "return".to_string(),
        Stmt::Let { name, .. } => format!("let `{name}`"),
        Stmt::Assign { name, .. } => format!("assign `{name}`"),
        Stmt::Label { name } => format!("label `{name}`"),
        Stmt::Jump { .. } => "jump".to_string(),
        Stmt::CondJump { .. } => "cond_jump".to_string(),
        Stmt::Defer { .. } => "defer".to_string(),
        Stmt::Store { .. } => "store".to_string(),
    };
    format!("in function `{fname}`: body[{index}] ({what})")
}

/// Per-function state for checking a flat statement body. Every error is
/// pushed to `errs`; the walk never stops early.
struct BodyCheck<'a, 'm> {
    env: &'a Env<'m>,
    fname: &'a str,
    ret_ty: &'a Ty,
    /// Every `label` in the body, collected before any statement is checked
    /// so forward and backward jumps both resolve.
    labels: HashSet<&'m str>,
    /// `Ty::Owned` locals already moved, in flat program order.
    moved: HashSet<&'m str>,
    scope: HashMap<&'m str, Ty>,
    errs: Vec<String>,
}

impl<'m> BodyCheck<'_, 'm> {
    /// Checks a flat body (see [`Stmt`]): labels first, then each statement
    /// in order, then termination discipline.
    fn run(&mut self, body: &'m [Stmt]) {
        for (i, stmt) in body.iter().enumerate() {
            if let Stmt::Label { name } = stmt {
                let loc = stmt_loc(self.fname, i, stmt);
                push_if_err(&mut self.errs, check_label(name, &loc));
                if !self.labels.insert(name.as_str()) {
                    self.errs.push(format!("{loc}: duplicate label `{name}`"));
                }
            }
        }

        for (i, stmt) in body.iter().enumerate() {
            self.check_stmt(stmt, &stmt_loc(self.fname, i, stmt));
            if is_terminator_stmt(stmt)
                && let Some(next) = body.get(i + 1)
                && !matches!(next, Stmt::Label { .. })
            {
                self.errs.push(format!(
                    "{}: unreachable statement immediately follows a terminator without an intervening label",
                    stmt_loc(self.fname, i + 1, next)
                ));
            }
        }

        match body.last() {
            Some(stmt) if is_terminator_stmt(stmt) => {}
            _ => self.errs.push(format!(
                "in function `{}`: function body must end in return, jump, cond_jump",
                self.fname
            )),
        }
    }

    /// Checks one expression: its own typing and scoping, then the move check.
    fn check_expr(&mut self, expr: &'m Expr, loc: &str) {
        push_if_err(
            &mut self.errs,
            validate_expr(expr, &self.scope, self.env, loc),
        );
        push_if_err(
            &mut self.errs,
            check_owned_moves(expr, &mut self.moved, loc, true),
        );
    }

    fn check_stmt(&mut self, stmt: &'m Stmt, loc: &str) {
        match stmt {
            Stmt::Label { .. } => {}
            Stmt::Jump { target } => {
                if !self.labels.contains(target.as_str()) {
                    self.errs
                        .push(format!("{loc}: jump to unresolved label `{target}`"));
                }
            }
            Stmt::CondJump {
                cond,
                if_true,
                if_false,
            } => {
                self.check_expr(cond, loc);
                if cond.ty() != Ty::Bool {
                    self.errs.push(format!(
                        "{loc}: cond_jump condition must be bool, got {}",
                        cond.ty()
                    ));
                }
                for target in [if_true, if_false] {
                    if !self.labels.contains(target.as_str()) {
                        self.errs.push(format!(
                            "{loc}: cond_jump target `{target}` is not a label in this function"
                        ));
                    }
                }
            }
            Stmt::Expr { expr } => {
                self.check_expr(expr, loc);
                if !returns_unit_call(expr) {
                    self.errs.push(format!(
                        "{loc}: expression statement must be a call to a function that returns unit"
                    ));
                }
            }
            Stmt::Defer { expr } => {
                self.check_expr(expr, loc);
                if !returns_unit_call(expr) {
                    self.errs.push(format!(
                        "{loc}: defer must be a call to a function that returns unit"
                    ));
                }
            }
            Stmt::Return { value: Some(expr) } => {
                self.check_expr(expr, loc);
                if *self.ret_ty == Ty::Unit {
                    self.errs
                        .push(format!("{loc}: returning a value in a unit function"));
                } else if expr.ty() != *self.ret_ty {
                    self.errs.push(format!(
                        "{loc}: returned value of type {} does not match function return type {}",
                        expr.ty(),
                        self.ret_ty
                    ));
                }
            }
            Stmt::Return { value: None } => {
                if *self.ret_ty != Ty::Unit {
                    self.errs.push(format!(
                        "{loc}: expected return value of type {}",
                        self.ret_ty
                    ));
                }
            }
            Stmt::Let { name, ty, value } => {
                push_if_err(
                    &mut self.errs,
                    check_identifier(name, &format!("{loc}: local name")),
                );
                let duplicate = self.scope.contains_key(name.as_str());
                if duplicate {
                    self.errs.push(format!("{loc}: duplicate local `{name}`"));
                }
                push_if_err(&mut self.errs, check_value_ty(ty, &format!("{loc}: let")));
                push_if_err(&mut self.errs, check_ty_resolves(ty, &self.env.adts, loc));
                self.check_expr(value, loc);
                if *ty != Ty::Unit && value.ty() != *ty {
                    self.errs.push(format!(
                        "{loc}: declared as {ty} but initializer has type {}",
                        value.ty()
                    ));
                }
                // Declared even when the initializer is bad, so later uses of
                // `name` don't add a cascading "unresolved variable".
                if !duplicate {
                    self.scope.insert(name.as_str(), ty.clone());
                }
            }
            Stmt::Assign { name, value } => {
                self.check_expr(value, loc);
                match self.scope.get(name.as_str()).cloned() {
                    None => {
                        let hint = did_you_mean(name, self.scope.keys().copied());
                        self.errs.push(format!(
                            "{loc}: assignment to undeclared variable `{name}`{hint}"
                        ));
                    }
                    Some(declared) if value.ty() != declared => {
                        self.errs.push(format!(
                            "{loc}: cannot assign {} to `{name}` of type {declared}",
                            value.ty()
                        ));
                    }
                    Some(_) => {}
                }
                // `name` now holds a completely fresh value -- if it was
                // previously moved, that's no longer true (matches the same
                // "reassigning a moved-from binding makes it usable again"
                // behavior real ownership systems have).
                self.moved.remove(name.as_str());
            }
            Stmt::Store { ptr, offset, value } => {
                self.check_expr(ptr, loc);
                self.check_expr(offset, loc);
                self.check_expr(value, loc);
                if ptr.ty() != Ty::Ptr {
                    self.errs.push(format!(
                        "{loc}: store pointer has type {}, expected ptr",
                        ptr.ty()
                    ));
                }
                if offset.ty() != Ty::I64 {
                    self.errs.push(format!(
                        "{loc}: store offset has type {}, expected i64",
                        offset.ty()
                    ));
                }
                if !is_load_store_representable(&value.ty()) {
                    self.errs.push(format!(
                        "{loc}: store value type {} is not representable (unit, box, and owned are excluded -- use dealloc for a checked pointer)",
                        value.ty()
                    ));
                }
            }
        }
    }
}

/// `expr`/`defer` may only be a call (or extern call) returning `unit`.
fn returns_unit_call(expr: &Expr) -> bool {
    matches!(expr, Expr::Call { ty, .. } | Expr::Extern { ty, .. } if *ty == Ty::Unit)
}

/// If `ty` (or, for an array, its element type, recursively) names a
/// [`Ty::Adt`], checks that name resolves to an `adt_sigs` entry. Also
/// recurses into `Ty::Box`'s inner type -- a `Box` still needs its pointee
/// type to actually exist, even though (see [`referenced_adt`]) it's never
/// walked for the self-reference/infinite-size check below. `context` is a
/// human-readable description of where `ty` came from (e.g. `"function
/// \`f\` param \`p\`"`), prefixed onto the error message.
fn check_ty_resolves(
    ty: &Ty,
    adt_sigs: &HashMap<&str, &AdtDef>,
    context: &str,
) -> Result<(), HirError> {
    match ty {
        Ty::Adt(name) if !adt_sigs.contains_key(name.as_str()) => Err(HirError::Semantic(format!(
            "{context}: unresolved ADT type `{name}`"
        ))),
        Ty::Array { elem, .. } => check_ty_resolves(elem, adt_sigs, context),
        Ty::Box(inner) | Ty::Owned(inner) => check_ty_resolves(inner, adt_sigs, context),
        _ => Ok(()),
    }
}

/// The ADT named by `ty`, if any -- for an array, the ADT named by its
/// element type (recursively), so an array-of-ADT field still counts as
/// "referencing" that ADT for self-reference purposes. Deliberately does
/// **not** recurse into `Ty::Box`'s inner type: a `Box` field is always
/// pointer-sized regardless of what it points to, so it legally closes a
/// cycle that would otherwise be an infinite-size type -- this is what
/// makes `Cons(i64, Box<List>)` valid where an unboxed `Cons(i64, List)`
/// is (still, correctly) rejected below.
fn referenced_adt(ty: &Ty) -> Option<&str> {
    match ty {
        Ty::Adt(name) => Some(name.as_str()),
        Ty::Array { elem, .. } => referenced_adt(elem),
        _ => None,
    }
}

/// Walks the field-type graph reachable from `start`, rejecting an ADT that
/// contains itself, directly or transitively (A -> A, or A -> B -> A),
/// through an unboxed field of any variant. `visited` guards against
/// revisiting an ADT reachable by more than one path, which is legal (e.g.
/// two fields of the same ADT type) and must not be mistaken for a cycle. A
/// `Ty::Box` field never contributes an edge here (see `referenced_adt`) --
/// that's the mechanism that legalizes a recursive type like `Cons(i64,
/// Box<List>)`. An unresolved name is skipped; it is reported where it is used.
fn check_no_self_reference(start: &str, adt_sigs: &HashMap<&str, &AdtDef>) -> Result<(), HirError> {
    fn visit<'a>(
        name: &'a str,
        start: &str,
        adt_sigs: &HashMap<&'a str, &'a AdtDef>,
        visited: &mut HashSet<&'a str>,
    ) -> Result<(), HirError> {
        if !visited.insert(name) {
            return Ok(());
        }
        let Some(def) = adt_sigs.get(name) else {
            return Ok(());
        };
        for variant in &def.variants {
            for field in &variant.fields {
                if let Some(referenced) = referenced_adt(&field.ty) {
                    if referenced == start {
                        return Err(HirError::Semantic(format!(
                            "ADT `{start}` is self-referential (directly or transitively) via `{}`.`{}`.`{}` -- wrap it in `box` to make it recursive",
                            def.name, variant.name, field.name
                        )));
                    }
                    visit(referenced, start, adt_sigs, visited)?;
                }
            }
        }
        Ok(())
    }

    let mut visited = HashSet::new();
    visit(start, start, adt_sigs, &mut visited)
}

/// Walks `expr`, checking that every `Ty::Owned`-typed [`Expr::Var`] it
/// reads has not already been moved (SPEC.md "Memory Control"'s
/// move-check). Runs as a second, narrowly-scoped pass over each
/// statement's expressions, separate from `validate_expr`'s type-checking
/// walk -- `Ty::Owned`'s move state doesn't depend on anything
/// `validate_expr` computes, so this avoids threading a new mutable
/// parameter through that entire (much larger) recursive call graph.
///
/// `consuming` is `true` at every call site except the one place a read
/// doesn't move the value: `Expr::Unbox`'s own direct operand (see the
/// `Expr::Unbox` arm below, which flips it to `false` for its `value`
/// before recursing) -- dereferencing a pointer multiple times (e.g.
/// walking a linked list) must stay legal. A raw `Ty::Box` variable is
/// untouched by this check entirely (only `Var` nodes whose `ty` is
/// `Ty::Owned` are inspected) -- ownership tracking is opt-in.
///
/// This is a single flat pass in program order, the same "no dominance
/// analysis" honesty already applied to variable scoping elsewhere in
/// this file -- it does not attempt to prove an `Owned` value is freed on
/// every path, only that a variable already known to be moved isn't read
/// again.
fn check_owned_moves<'a>(
    expr: &'a Expr,
    moved: &mut HashSet<&'a str>,
    loc: &str,
    consuming: bool,
) -> Result<(), HirError> {
    match expr {
        Expr::Var { name, ty } => {
            if matches!(ty, Ty::Owned(_)) {
                if moved.contains(name.as_str()) {
                    return Err(HirError::Semantic(format!(
                        "{loc}: use of already-moved value `{name}`"
                    )));
                }
                if consuming {
                    moved.insert(name.as_str());
                }
            }
            Ok(())
        }
        Expr::IntLit { .. }
        | Expr::FloatLit { .. }
        | Expr::BoolLit { .. }
        | Expr::StrLit { .. } => Ok(()),
        Expr::Unbox { value, .. } => check_owned_moves(value, moved, loc, false),
        Expr::Call { args, .. } | Expr::ArrayLit { elements: args, .. } => args
            .iter()
            .try_for_each(|arg| check_owned_moves(arg, moved, loc, true)),
        Expr::Extern {
            args,
            variadic_args,
            ..
        } => args
            .iter()
            .chain(variadic_args.iter())
            .try_for_each(|arg| check_owned_moves(arg, moved, loc, true)),
        Expr::Binary { lhs, rhs, .. } => {
            check_owned_moves(lhs, moved, loc, true)?;
            check_owned_moves(rhs, moved, loc, true)
        }
        Expr::Unary { value, .. } => check_owned_moves(value, moved, loc, true),
        Expr::Index { array, index, .. } => {
            check_owned_moves(array, moved, loc, true)?;
            check_owned_moves(index, moved, loc, true)
        }
        Expr::AdtLit { fields, .. } => fields
            .iter()
            .try_for_each(|f| check_owned_moves(&f.value, moved, loc, true)),
        Expr::AdtTag { value, .. } | Expr::AdtField { value, .. } | Expr::Box { value, .. } => {
            check_owned_moves(value, moved, loc, true)
        }
        Expr::Alloc { size, .. } => check_owned_moves(size, moved, loc, true),
        Expr::Load { ptr, offset, .. } => {
            check_owned_moves(ptr, moved, loc, true)?;
            check_owned_moves(offset, moved, loc, true)
        }
        Expr::Cast { value, .. } => check_owned_moves(value, moved, loc, true),
    }
}

/// A statement that unconditionally ends control flow within the current
/// block: `Return`/`Jump`/`CondJump`. `exit` is no longer one of these --
/// it's an ordinary `std`-provided function now (SPEC.md "Native
/// Primitives, Part 4a"), not a compiler-recognized terminator; a function
/// calling it still needs its own explicit `return`/`jump`/`cond_jump`
/// afterward, same as calling any other function.
fn is_terminator_stmt(stmt: &Stmt) -> bool {
    matches!(
        stmt,
        Stmt::Return { .. } | Stmt::Jump { .. } | Stmt::CondJump { .. }
    )
}

/// Validates one expression's typing and scoping. Returns the first error
/// found in it; sibling subexpressions after that point are not checked.
/// `loc` names the enclosing statement.
fn validate_expr(
    expr: &Expr,
    scope: &HashMap<&str, Ty>,
    env: &Env<'_>,
    loc: &str,
) -> Result<(), HirError> {
    let fail =
        |msg: String| -> Result<(), HirError> { Err(HirError::Semantic(format!("{loc}: {msg}"))) };
    match expr {
        Expr::IntLit { ty, value } if *ty == Ty::Byte => {
            if !(-128..=127).contains(value) {
                return fail(format!(
                    "byte literal value {value} out of range for i8 (-128..=127)"
                ));
            }
            Ok(())
        }
        Expr::IntLit { ty, .. } if *ty != Ty::I64 => fail(format!(
            "integer literal declared as {ty}, expected i64 or byte"
        )),
        Expr::IntLit { .. } => Ok(()),
        Expr::FloatLit { ty, .. } if *ty != Ty::F64 => {
            fail(format!("float literal declared as {ty}, expected f64"))
        }
        Expr::FloatLit { .. } => Ok(()),
        Expr::BoolLit { ty, .. } if *ty != Ty::Bool => {
            fail(format!("bool literal declared as {ty}, expected bool"))
        }
        Expr::BoolLit { .. } => Ok(()),
        Expr::StrLit { ty, .. } if *ty != Ty::Str => {
            fail(format!("string literal declared as {ty}, expected str"))
        }
        Expr::StrLit { value, .. } if value.contains('\0') => {
            fail("string literal contains a NUL byte, which would silently truncate it".to_string())
        }
        Expr::StrLit { .. } => Ok(()),
        Expr::Var { name, ty } => match scope.get(name.as_str()) {
            None => fail(format!(
                "unresolved variable `{name}`{}",
                did_you_mean(name, scope.keys().copied())
            )),
            Some(actual_ty) if actual_ty != ty => fail(format!(
                "variable `{name}` referenced as {ty} but declared as {actual_ty}"
            )),
            Some(_) => Ok(()),
        },
        Expr::Call { callee, args, ty } => {
            if callee == DEALLOC_INTRINSIC {
                if args.len() != 1 {
                    return fail(format!(
                        "`{DEALLOC_INTRINSIC}` expects 1 argument(s), got {}",
                        args.len()
                    ));
                }
                validate_expr(&args[0], scope, env, loc)?;
                if !matches!(args[0].ty(), Ty::Box(_) | Ty::Owned(_) | Ty::Ptr) {
                    return fail(format!(
                        "`{DEALLOC_INTRINSIC}` does not support arguments of type {}",
                        args[0].ty()
                    ));
                }
                if *ty != Ty::Unit {
                    return fail(format!(
                        "`{DEALLOC_INTRINSIC}` call declared as returning {ty}, expected unit"
                    ));
                }
                return Ok(());
            }
            if callee == "main" {
                return fail("`main` cannot be called: it is the program entry point".to_string());
            }

            for arg in args {
                check_value_ty(&arg.ty(), &format!("{loc}: call argument"))?;
                validate_expr(arg, scope, env, loc)?;
            }

            let Some((param_tys, ret_ty)) = env
                .locals
                .get(callee.as_str())
                .or_else(|| env.imports.get(callee.as_str()))
            else {
                let hint = if STDLIB_CALLEES.contains(&callee.as_str()) {
                    format!("; `{callee}` must be declared in \"imports\"")
                } else {
                    did_you_mean(callee, env.locals.keys().chain(env.imports.keys()).copied())
                };
                return fail(format!("call to unresolved function `{callee}`{hint}"));
            };

            if param_tys.len() != args.len() {
                return fail(format!(
                    "`{callee}` expects {} argument(s), got {}",
                    param_tys.len(),
                    args.len()
                ));
            }
            for (i, (arg, expected_ty)) in args.iter().zip(param_tys).enumerate() {
                if arg.ty() != *expected_ty {
                    return fail(format!(
                        "`{callee}` argument {} has type {}, expected {expected_ty}",
                        i + 1,
                        arg.ty()
                    ));
                }
            }
            if *ty != *ret_ty {
                return fail(format!(
                    "call to `{callee}` declared as returning {ty} but `{callee}` returns {ret_ty}"
                ));
            }
            Ok(())
        }
        Expr::Binary { op, lhs, rhs, ty } => {
            validate_expr(lhs, scope, env, loc)?;
            validate_expr(rhs, scope, env, loc)?;

            let (lhs_ty, rhs_ty) = (lhs.ty(), rhs.ty());
            if lhs_ty != rhs_ty {
                return fail(format!(
                    "`{op}` operands have mismatched types {lhs_ty} and {rhs_ty}"
                ));
            }

            let expected_result_ty = match op {
                BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem => {
                    if !matches!(lhs_ty, Ty::I64 | Ty::F64 | Ty::Byte) {
                        return fail(format!("`{op}` requires numeric operands, got {lhs_ty}"));
                    }
                    lhs_ty
                }
                BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                    if !matches!(lhs_ty, Ty::I64 | Ty::F64 | Ty::Str | Ty::Byte) {
                        return fail(format!(
                            "`{op}` requires numeric or str operands, got {lhs_ty}"
                        ));
                    }
                    Ty::Bool
                }
                BinOp::And | BinOp::Or => {
                    if lhs_ty != Ty::Bool {
                        return fail(format!("`{op}` requires bool operands, got {lhs_ty}"));
                    }
                    Ty::Bool
                }
                BinOp::Concat => {
                    if lhs_ty != Ty::Str {
                        return fail(format!("`concat` requires str operands, got {lhs_ty}"));
                    }
                    Ty::Str
                }
            };

            if *ty != expected_result_ty {
                return fail(format!(
                    "`{op}` result declared as {ty} but should be {expected_result_ty}"
                ));
            }
            Ok(())
        }
        Expr::Unary { op, value, ty } => {
            validate_expr(value, scope, env, loc)?;
            let value_ty = value.ty();
            let expected_result_ty = match op {
                UnaryOp::Neg => {
                    if !matches!(value_ty, Ty::I64 | Ty::F64) {
                        return fail(format!("`{op}` requires a numeric operand, got {value_ty}"));
                    }
                    value_ty
                }
                UnaryOp::Not => {
                    if value_ty != Ty::Bool {
                        return fail(format!("`{op}` requires a bool operand, got {value_ty}"));
                    }
                    Ty::Bool
                }
            };
            if *ty != expected_result_ty {
                return fail(format!(
                    "`{op}` result declared as {ty} but should be {expected_result_ty}"
                ));
            }
            Ok(())
        }
        Expr::ArrayLit { elements, ty } => {
            let Ty::Array { elem, len } = ty else {
                return fail(format!("array literal declared as non-array type {ty}"));
            };
            if elements.len() as u32 != *len {
                return fail(format!(
                    "array literal has {} element(s), expected {len}",
                    elements.len()
                ));
            }
            for (i, element) in elements.iter().enumerate() {
                validate_expr(element, scope, env, loc)?;
                if element.ty() != **elem {
                    return fail(format!(
                        "array element {} has type {}, expected {elem}",
                        i + 1,
                        element.ty()
                    ));
                }
            }
            Ok(())
        }
        Expr::Index { array, index, ty } => {
            validate_expr(array, scope, env, loc)?;
            validate_expr(index, scope, env, loc)?;

            let Ty::Array { elem, len } = array.ty() else {
                return fail(format!(
                    "cannot index a value of type {}, expected an array",
                    array.ty()
                ));
            };
            if index.ty() != Ty::I64 {
                return fail(format!("array index must be i64, got {}", index.ty()));
            }
            if *ty != *elem {
                return fail(format!(
                    "index result declared as {ty} but array element type is {elem}"
                ));
            }
            if let Expr::IntLit { value, .. } = index.as_ref()
                && (*value < 0 || *value as u64 >= u64::from(len))
            {
                return fail(format!(
                    "array index {value} out of range for array of length {len}"
                ));
            }
            Ok(())
        }
        Expr::AdtLit {
            adt,
            variant,
            fields,
            ty,
        } => {
            let Some(def) = env.adts.get(adt.as_str()) else {
                return fail(format!("ADT literal references unresolved ADT `{adt}`"));
            };
            let Some(variant_def) = def.variants.iter().find(|v| &v.name == variant) else {
                return fail(format!("ADT `{adt}` has no variant `{variant}`"));
            };
            if *ty != Ty::Adt(adt.clone()) {
                return fail(format!(
                    "ADT literal for `{adt}`::`{variant}` declared as {ty}, expected {}",
                    Ty::Adt(adt.clone())
                ));
            }

            let mut seen: HashSet<&str> = HashSet::new();
            for field_init in fields {
                validate_expr(&field_init.value, scope, env, loc)?;
                let Some(field_def) = variant_def
                    .fields
                    .iter()
                    .find(|f| f.name == field_init.name)
                else {
                    return fail(format!(
                        "ADT `{adt}` variant `{variant}` has no field `{}` (extra field in literal)",
                        field_init.name
                    ));
                };
                if !seen.insert(field_init.name.as_str()) {
                    return fail(format!(
                        "ADT literal for `{adt}`::`{variant}` initializes field `{}` more than once",
                        field_init.name
                    ));
                }
                if field_init.value.ty() != field_def.ty {
                    return fail(format!(
                        "ADT `{adt}` variant `{variant}` field `{}` has type {}, expected {}",
                        field_init.name,
                        field_init.value.ty(),
                        field_def.ty
                    ));
                }
            }
            if seen.len() != variant_def.fields.len() {
                let missing: Vec<&str> = variant_def
                    .fields
                    .iter()
                    .map(|f| f.name.as_str())
                    .filter(|n| !seen.contains(n))
                    .collect();
                return fail(format!(
                    "ADT literal for `{adt}`::`{variant}` is missing field(s): {}",
                    missing.join(", ")
                ));
            }
            Ok(())
        }
        Expr::AdtTag { value, ty } => {
            validate_expr(value, scope, env, loc)?;
            if !matches!(value.ty(), Ty::Adt(_)) {
                return fail(format!(
                    "cannot read the variant tag of non-ADT type {}",
                    value.ty()
                ));
            }
            if *ty != Ty::I64 {
                return fail(format!("adt_tag declared as {ty}, expected i64"));
            }
            Ok(())
        }
        Expr::AdtField {
            value,
            variant,
            field,
            ty,
        } => {
            validate_expr(value, scope, env, loc)?;

            let Ty::Adt(adt_name) = value.ty() else {
                return fail(format!(
                    "cannot access field `{field}` on non-ADT type {}",
                    value.ty()
                ));
            };
            let Some(def) = env.adts.get(adt_name.as_str()) else {
                return fail(format!(
                    "adt_field base has unresolved ADT type `{adt_name}`"
                ));
            };
            let Some(variant_def) = def.variants.iter().find(|v| &v.name == variant) else {
                return fail(format!(
                    "ADT `{adt_name}` has no variant `{variant}` (unknown variant in adt_field)"
                ));
            };
            let Some(field_def) = variant_def.fields.iter().find(|f| &f.name == field) else {
                return fail(format!(
                    "ADT `{adt_name}` variant `{variant}` has no field `{field}` (unknown field access)"
                ));
            };
            if *ty != field_def.ty {
                return fail(format!(
                    "adt_field `.{field}` declared as {ty}, expected {}",
                    field_def.ty
                ));
            }
            Ok(())
        }
        Expr::Box { value, ty } => {
            validate_expr(value, scope, env, loc)?;
            check_value_ty(&value.ty(), &format!("{loc}: boxed value"))?;
            let raw = Ty::Box(Box::new(value.ty()));
            let owned = Ty::Owned(Box::new(value.ty()));
            if *ty != raw && *ty != owned {
                return fail(format!("box declared as {ty}, expected {raw} or {owned}"));
            }
            Ok(())
        }
        Expr::Unbox { value, ty } => {
            validate_expr(value, scope, env, loc)?;
            let inner = match value.ty() {
                Ty::Box(inner) | Ty::Owned(inner) => inner,
                other => return fail(format!("cannot unbox non-box type {other}")),
            };
            if *ty != *inner {
                return fail(format!("unbox declared as {ty}, expected {inner}"));
            }
            Ok(())
        }
        Expr::Extern {
            symbol,
            args,
            param_tys,
            variadic_args,
            ty,
        } => {
            if !is_identifier(symbol) {
                return fail(format!(
                    "extern symbol `{symbol}` is not a valid C identifier; expected [A-Za-z_][A-Za-z0-9_]*"
                ));
            }
            for arg in args {
                validate_expr(arg, scope, env, loc)?;
            }
            for arg in variadic_args {
                validate_expr(arg, scope, env, loc)?;
                if !is_extern_representable(&arg.ty()) {
                    return fail(format!(
                        "extern call variadic argument type {} is not representable across the extern boundary (only i64, f64, bool, str, ptr are allowed)",
                        arg.ty()
                    ));
                }
            }
            if args.len() != param_tys.len() {
                return fail(format!(
                    "extern call expects {} argument(s), got {}",
                    param_tys.len(),
                    args.len()
                ));
            }
            for (i, (arg, expected_ty)) in args.iter().zip(param_tys).enumerate() {
                if arg.ty() != *expected_ty {
                    return fail(format!(
                        "extern call argument {} has type {}, expected {expected_ty}",
                        i + 1,
                        arg.ty()
                    ));
                }
            }
            for param_ty in param_tys {
                if !is_extern_representable(param_ty) || *param_ty == Ty::Unit {
                    return fail(format!(
                        "extern call parameter type {param_ty} is not representable across the extern boundary (only i64, f64, bool, str, ptr are allowed)"
                    ));
                }
            }
            if !is_extern_representable(ty) {
                return fail(format!(
                    "extern call return type {ty} is not representable across the extern boundary (only i64, f64, bool, str, unit, ptr are allowed)"
                ));
            }
            Ok(())
        }
        Expr::Alloc { size, ty } => {
            validate_expr(size, scope, env, loc)?;
            if size.ty() != Ty::I64 {
                return fail(format!("alloc size has type {}, expected i64", size.ty()));
            }
            if *ty != Ty::Ptr {
                return fail(format!("alloc declared as {ty}, expected ptr"));
            }
            Ok(())
        }
        Expr::Load { ptr, offset, ty } => {
            validate_expr(ptr, scope, env, loc)?;
            validate_expr(offset, scope, env, loc)?;
            if ptr.ty() != Ty::Ptr {
                return fail(format!("load pointer has type {}, expected ptr", ptr.ty()));
            }
            if offset.ty() != Ty::I64 {
                return fail(format!(
                    "load offset has type {}, expected i64",
                    offset.ty()
                ));
            }
            if !is_load_store_representable(ty) {
                return fail(format!(
                    "load type {ty} is not representable (unit, box, and owned are excluded -- use unbox for a checked pointer)"
                ));
            }
            Ok(())
        }
        Expr::Cast { value, to, ty } => {
            validate_expr(value, scope, env, loc)?;
            let from = value.ty();
            if !is_supported_cast(&from, to) {
                return fail(format!(
                    "cannot cast {from} to {to} (only i64/f64/byte conversions are supported)"
                ));
            }
            if *ty != *to {
                return fail(format!("cast declared as {ty}, expected {to}"));
            }
            Ok(())
        }
    }
}

/// The conversions `Expr::Cast` supports: every ordered pair among
/// `{I64, F64, Byte}` except the 3 same-type pairs (pointless -- write
/// the value directly; SPEC.md "Native Primitives, Part 2b"), plus
/// `Ptr<->Str` (SPEC.md "Native Primitives, Part 1b" -- both are the
/// identical LLVM `ptr` representation, a zero-cost bitcast, not a
/// numeric conversion; see `lower.rs`'s `Expr::Cast` arm, which emits no
/// instruction for this pair). Any other pair (`Bool`, `Array`, `Adt`,
/// `Unit`, `Box`, `Owned`, or a numeric `Ptr` conversion) is rejected --
/// `Cast` never becomes a general reinterpret/bitcast escape hatch
/// between unrelated representations.
fn is_supported_cast(from: &Ty, to: &Ty) -> bool {
    matches!(
        (from, to),
        (Ty::I64, Ty::F64)
            | (Ty::F64, Ty::I64)
            | (Ty::I64, Ty::Byte)
            | (Ty::Byte, Ty::I64)
            | (Ty::F64, Ty::Byte)
            | (Ty::Byte, Ty::F64)
            | (Ty::Ptr, Ty::Str)
            | (Ty::Str, Ty::Ptr)
    )
}

/// Whether `ty` may be `Expr::Load`'s `ty` / `Stmt::Store`'s `value` type
/// -- any representable type except `Unit` (nothing to load/store),
/// `Ty::Box`, or `Ty::Owned` (excluded specifically so raw `load`/`store`
/// can never bypass `Unbox`'s header-word check; SPEC.md "Native
/// Primitives, Part 2").
fn is_load_store_representable(ty: &Ty) -> bool {
    !matches!(ty, Ty::Unit | Ty::Box(_) | Ty::Owned(_))
}

/// Whether `ty` has an unambiguous C ABI mapping and may cross an
/// [`Expr::Extern`] boundary -- `Unit` is valid only as a return type
/// (checked separately by the `Expr::Extern` validation arm above, which
/// rejects it inside `param_tys`).
fn is_extern_representable(ty: &Ty) -> bool {
    matches!(
        ty,
        Ty::I64 | Ty::F64 | Ty::Bool | Ty::Str | Ty::Unit | Ty::Ptr
    )
}
