//! HIR to LLVM IR (text) lowering.
//!
//! Supports what the current HIR can express: functions with typed
//! parameters whose bodies are flat sequences of `print(...)` calls, `let`
//! declarations, assignments, primitive control flow (`label`/`jump`/
//! `cond_jump`, each mapping 1:1 to an LLVM basic block), and calls to
//! other functions in the same module (including recursive calls).
//! Arithmetic and logical binary operators are lowered for
//! `i64`/`f64`/`bool` operands; comparison operators additionally accept
//! `str` operands, lowered to a `strcmp` call. Calling a function that
//! returns `unit` as a sub-expression is rejected with
//! [`LowerError::Unsupported`] rather than silently mis-lowered (there is
//! no legal way to hold a `void` value in LLVM IR, and `hir::validate`
//! already rejects the one place such a value could otherwise land: a
//! `let`/`assign` of type `unit`).

use std::collections::{HashMap, HashSet};

use thiserror::Error;

use crate::hir::{AdtDef, BinOp, DEALLOC_INTRINSIC, Expr, Function, Module, Stmt, Ty, UnaryOp};

/// Every libc function the compiler itself calls, as `(symbol, declaration)`.
/// A module declares only the ones its own lowering asked for
/// ([`LowerCtx::need`]), so "no `@malloc` in the IR" stays a real proof that
/// nothing heap-allocates.
const RUNTIME_DECLS: &[(&str, &str)] = &[
    // The runtime traps (bounds, ADT tag, freed box, integer division).
    ("abort", "declare void @abort() noreturn"),
    // `main`'s CLI-argument errors. Deliberately `_exit`, not libc `exit`:
    // `exit` is an ordinary function `lib/std/process.nir` exports, and the
    // two must not share a symbol.
    ("_exit", "declare void @_exit(i32) noreturn"),
    // `main`'s CLI-argument parsing for i64/f64 params.
    ("strtoll", "declare i64 @strtoll(ptr, ptr, i32)"),
    ("strtod", "declare double @strtod(ptr, ptr)"),
    // `main`'s CLI-argument error messages. `dprintf(2, ...)` rather than
    // `fprintf(stderr, ...)`: `stderr`'s symbol name differs between glibc
    // and Darwin libc.
    ("dprintf", "declare i32 @dprintf(i32, ptr, ...)"),
    // `str` comparison.
    ("strcmp", "declare i32 @strcmp(ptr, ptr)"),
    // `box`, `alloc` and `concat` -- the only heap allocations.
    ("malloc", "declare ptr @malloc(i64)"),
    // The `dealloc` intrinsic.
    ("free", "declare void @free(ptr)"),
    // `concat`.
    ("strlen", "declare i64 @strlen(ptr)"),
    (
        MEMCPY,
        "declare void @llvm.memcpy.p0.p0.i64(ptr, ptr, i64, i1)",
    ),
    // Arrays and ADTs are zeroed and copied in place: LLVM's compile time
    // explodes on large first-class aggregate loads and stores.
    (MEMSET, "declare void @llvm.memset.p0.i64(ptr, i8, i64, i1)"),
    (
        MEMMOVE,
        "declare void @llvm.memmove.p0.p0.i64(ptr, ptr, i64, i1)",
    ),
    // `f64` -> integer casts.
    (FPTOSI_I64, "declare i64 @llvm.fptosi.sat.i64.f64(double)"),
    (FPTOSI_I8, "declare i8 @llvm.fptosi.sat.i8.f64(double)"),
];
const FPTOSI_I64: &str = "llvm.fptosi.sat.i64.f64";
const FPTOSI_I8: &str = "llvm.fptosi.sat.i8.f64";
const MEMSET: &str = "llvm.memset.p0.i64";
const MEMCPY: &str = "llvm.memcpy.p0.p0.i64";
const MEMMOVE: &str = "llvm.memmove.p0.p0.i64";

/// Errors produced while lowering HIR to LLVM IR text.
#[derive(Debug, Error)]
pub enum LowerError {
    #[error("lowering not yet implemented: {0}")]
    Unsupported(String),
    #[error("aggregate layout overflow while {0}")]
    LayoutOverflow(String),
    #[error(
        "`{0}` is exported or imported under that name, but the module also calls a native \
         function with the same symbol (an `extern`, or a libc function the compiler needs) -- \
         rename the exported function"
    )]
    SymbolClash(String),
}

/// Lower a validated HIR [`Module`] to LLVM IR text (a `.ll` file body).
pub fn lower_module(module: &Module) -> Result<String, LowerError> {
    let mut function_sigs: HashMap<String, (Vec<Ty>, Ty)> = module
        .functions
        .iter()
        .map(|f| {
            (
                f.name.clone(),
                (
                    f.params.iter().map(|p| p.ty.clone()).collect(),
                    f.ret_ty.clone(),
                ),
            )
        })
        .collect();
    // Imported functions are callable too -- their signature comes from the
    // `imports` declaration (hir::validate_linkage already confirmed it
    // matches the actual exporter before lowering ever runs).
    for import in &module.imports {
        function_sigs.insert(
            import.name.clone(),
            (import.params.clone(), import.ret_ty.clone()),
        );
    }

    let adt_defs: HashMap<String, AdtDef> = module
        .adts
        .iter()
        .map(|d| (d.name.clone(), d.clone()))
        .collect();

    let mut ctx = LowerCtx {
        string_constants: Vec::new(),
        array_constants: Vec::new(),
        function_sigs,
        adt_defs,
        extern_decls: Vec::new(),
        runtime: HashSet::new(),
        local_fns: module
            .functions
            .iter()
            .map(|f| f.name.clone())
            .filter(|name| name != "main" && !module.exports.contains(name))
            .collect(),
    };
    let mut function_bodies = String::new();

    for function in &module.functions {
        function_bodies.push_str(&lower_function(function, &mut ctx)?);
        function_bodies.push('\n');
    }

    // Exported and imported names are link symbols spelled as written, so one
    // can't share a name with a native function this module calls: there is
    // only one `@symbol`. (Local functions are renamed -- `llvm_name`.)
    for name in module
        .exports
        .iter()
        .chain(module.imports.iter().map(|i| &i.name))
    {
        if ctx.calls_native(name) {
            return Err(LowerError::SymbolClash(name.clone()));
        }
    }

    let mut out = String::new();
    out.push_str(&format!("; ModuleID = '{}'\n", module.name));

    // One named LLVM type per `AdtDef`: a tagged union, `{ i32, [N x i32] }`
    // -- a discriminant tag plus a payload big enough for the largest
    // variant. LLVM has no native union type, so variant fields are
    // written/read via `getelementptr i8` byte offsets into the payload
    // rather than named struct fields -- every variant of one `AdtDef`
    // shares it, reinterpreted per read/write. The payload is words, not
    // bytes, because a by-value move copies it element by element; `i32`
    // keeps the size exactly `adt_total_size`, with no padding after the tag.
    // Emitted up front so later uses can reference them by name regardless
    // of textual order.
    for def in &module.adts {
        let words = (adt_total_size(&def.name, &ctx.adt_defs)? - 4) / 4;
        out.push_str(&format!(
            "%adt.{} = type {{ i32, [{words} x i32] }}\n",
            def.name
        ));
    }

    for (name, escaped, len) in &ctx.string_constants {
        out.push_str(&format!(
            "@{name} = private unnamed_addr constant [{len} x i8] c\"{escaped}\"\n"
        ));
    }

    for definition in &ctx.array_constants {
        out.push_str(definition);
        out.push('\n');
    }

    out.push('\n');
    for (symbol, decl) in RUNTIME_DECLS {
        if ctx.runtime.contains(symbol) {
            out.push_str(decl);
            out.push('\n');
        }
    }

    // One `declare` per distinct native symbol reached via `Expr::Extern`
    // -- collected during body lowering above (see `LowerCtx::
    // declare_extern`), so every call to the same symbol shares one
    // declaration regardless of how many times it's called.
    for (symbol, param_tys, ty, is_variadic) in &ctx.extern_decls {
        // One declaration per symbol: a call may use another function type
        // than the declaration (opaque pointers), so the runtime's stands.
        if ctx.runtime.contains(symbol.as_str()) {
            continue;
        }
        let mut params = param_tys
            .iter()
            .map(map_ty)
            .collect::<Result<Vec<_>, LowerError>>()?
            .join(", ");
        if *is_variadic {
            if !params.is_empty() {
                params.push_str(", ");
            }
            params.push_str("...");
        }
        out.push_str(&format!("declare {} @{symbol}({params})\n", map_ty(ty)?));
    }

    // Other modules' exported functions this module calls -- resolved
    // deterministically at link time against another module's `define`,
    // never re-inferred by the LLM (see hir::validate_linkage).
    for import in &module.imports {
        let param_tys = import
            .params
            .iter()
            .map(map_ty)
            .collect::<Result<Vec<_>, LowerError>>()?
            .join(", ");
        out.push_str(&format!(
            "declare {} @{}({param_tys})\n",
            map_ty(&import.ret_ty)?,
            import.name
        ));
    }

    out.push('\n');
    out.push_str(&function_bodies);
    Ok(out)
}

struct LowerCtx {
    /// (global name, escaped byte content, byte length including the null
    /// terminator) for every string literal encountered, in encounter order.
    string_constants: Vec<(String, String, usize)>,
    /// One global definition per all-literal array literal.
    array_constants: Vec<String>,
    /// (param types, return type) for every function in the module, built
    /// once up front so a function's own body (including recursive calls
    /// to itself) can resolve any callee without a separate forward-decl
    /// pass.
    function_sigs: HashMap<String, (Vec<Ty>, Ty)>,
    /// ADT name -> its full definition, so `AdtLit`/`AdtTag`/`AdtField`
    /// lowering can look up a variant's field list (and thus each field's
    /// byte offset within the tagged union's payload buffer) by name.
    adt_defs: HashMap<String, AdtDef>,
    /// Distinct `Expr::Extern` symbols encountered so far, in first-
    /// encounter order, each with the `(param_tys, ty, is_variadic)`
    /// signature it was first called with -- populated during body
    /// lowering (see `declare_extern`), emitted as one `declare` per
    /// entry in the module preamble (see `lower_module`). Mirrors
    /// `string_constants`'s "interned in encounter order, emitted once
    /// at the end" shape. `is_variadic` (SPEC.md "Native Primitives,
    /// Part 1b") is true when this symbol was called with a non-empty
    /// `Expr::Extern::variadic_args` -- the `declare`/`call` shape for a
    /// truly variadic C function (fixed-prototype-prefix + trailing
    /// `...`) differs from a plain fixed-arity call.
    extern_decls: Vec<(String, Vec<Ty>, Ty, bool)>,
    /// [`RUNTIME_DECLS`] symbols the emitted bodies call.
    runtime: HashSet<&'static str>,
    /// Functions neither exported nor `main`, emitted as `@fn.<name>`.
    local_fns: HashSet<String>,
}

impl LowerCtx {
    /// Records that the module calls the [`RUNTIME_DECLS`] function `symbol`.
    fn need(&mut self, symbol: &'static str) {
        debug_assert!(RUNTIME_DECLS.iter().any(|(s, _)| *s == symbol));
        self.runtime.insert(symbol);
    }

    /// A local function's LLVM name carries a dot, which no HIR identifier
    /// or C symbol does, so it can't collide with `free`, an `extern`, etc.
    fn llvm_name(&self, function: &str) -> String {
        if self.local_fns.contains(function) {
            format!("fn.{function}")
        } else {
            function.to_string()
        }
    }

    /// Whether the emitted bodies call the native (C ABI) function `symbol`.
    fn calls_native(&self, symbol: &str) -> bool {
        // The memory intrinsics become calls to these.
        let via_intrinsic = matches!(symbol, "memcpy" | "memmove" | "memset")
            && [MEMSET, MEMCPY, MEMMOVE]
                .iter()
                .any(|i| self.runtime.contains(i));
        via_intrinsic
            || self.runtime.contains(symbol)
            || self.extern_decls.iter().any(|(s, ..)| s == symbol)
    }

    fn intern_string(&mut self, value: &str) -> String {
        let id = self.string_constants.len();
        let name = format!(".str.{id}");
        let (escaped, len) = escape_llvm_string(value);
        self.string_constants.push((name.clone(), escaped, len));
        name
    }

    /// Records `symbol` as needing a `declare` with the given signature,
    /// the first time it's seen. A later call to the same `symbol` with a
    /// different `(param_tys, ty, is_variadic)` is a [`LowerError`] --
    /// naturalc has no way to declare one native symbol under two
    /// conflicting signatures in the same module (LLVM wouldn't accept
    /// it either).
    fn declare_extern(
        &mut self,
        symbol: &str,
        param_tys: &[Ty],
        ty: &Ty,
        is_variadic: bool,
    ) -> Result<(), LowerError> {
        if let Some((_, existing_params, existing_ty, existing_variadic)) =
            self.extern_decls.iter().find(|(s, _, _, _)| s == symbol)
        {
            if existing_params != param_tys
                || existing_ty != ty
                || *existing_variadic != is_variadic
            {
                return Err(LowerError::Unsupported(format!(
                    "extern `{symbol}` is called with two different signatures in the same module"
                )));
            }
            return Ok(());
        }
        self.extern_decls.push((
            symbol.to_string(),
            param_tys.to_vec(),
            ty.clone(),
            is_variadic,
        ));
        Ok(())
    }
}

/// Maps a declared local's name to its stack slot (`alloca` pointer
/// register) and declared type.
type Locals = HashMap<String, (String, Ty)>;

fn lower_function(function: &Function, ctx: &mut LowerCtx) -> Result<String, LowerError> {
    let is_entry = function.name == "main";

    let mut instructions = Vec::new();
    let mut reg = 0usize;
    let mut locals: Locals = HashMap::new();

    let param_list = if is_entry && !function.params.is_empty() {
        lower_main_cli_args(function, ctx, &mut instructions, &mut reg, &mut locals)?;
        "i32 %.argc, ptr %.argv".to_string()
    } else {
        // Materialize each parameter into a stack slot so it behaves exactly
        // like a `let`-bound local for the rest of lowering (one uniform
        // alloca/load/store model, no separate "is this a param" branching).
        for param in &function.params {
            let llvm_ty = map_ty(&param.ty)?;
            let arg_name = format!("%arg.{}", param.name);
            let ptr_reg = next_reg(&mut reg);
            instructions.push(format!("  {ptr_reg} = alloca {llvm_ty}"));
            instructions.push(format!("  store {llvm_ty} {arg_name}, ptr {ptr_reg}"));
            locals.insert(param.name.clone(), (ptr_reg, param.ty.clone()));
        }
        function
            .params
            .iter()
            .map(|p| Ok(format!("{} %arg.{}", map_ty(&p.ty)?, p.name)))
            .collect::<Result<Vec<_>, LowerError>>()?
            .join(", ")
    };

    // Every `let` gets its slot up front (names are unique per function),
    // zero-initialized, so the slot is defined on every path: a `return` can
    // lower a later `defer` that reads it, and a `let` skipped by a jump reads
    // as zero. A `str` starts as "", not null. ponytail: `str`s nested inside
    // arrays/ADTs still zero to null; fill them in if that ever bites.
    for stmt in &function.body {
        if let Stmt::Let { name, ty, .. } = stmt {
            let llvm_ty = map_ty(ty)?;
            let ptr_reg = next_reg(&mut reg);
            instructions.push(format!("  {ptr_reg} = alloca {llvm_ty}"));
            if matches!(ty, Ty::Array { .. } | Ty::Adt(_)) {
                let size = ty_byte_size(ty, &ctx.adt_defs)?;
                ctx.need(MEMSET);
                instructions.push(format!(
                    "  call void @{MEMSET}(ptr {ptr_reg}, i8 0, i64 {size}, i1 false)"
                ));
            } else {
                let zero = if *ty == Ty::Str {
                    format!("@{}", ctx.intern_string(""))
                } else {
                    "zeroinitializer".to_string()
                };
                instructions.push(format!("  store {llvm_ty} {zero}, ptr {ptr_reg}"));
            }
            locals.insert(name.clone(), (ptr_reg, ty.clone()));
        }
    }

    // One hidden `i1` "reached" flag per `defer`, allocated up front and
    // initialized `false` -- set `true` when its `Stmt::Defer` actually
    // executes (see `lower_stmts`'s `Stmt::Defer` arm), checked before
    // every `return` (see its `Stmt::Return` arm). This is what lets a
    // defer run correctly regardless of how convoluted the label/jump
    // graph is, without any reachability analysis: "was this defer
    // reached" is answered by an actual runtime write, not a static
    // approximation.
    let mut defer_registry: Vec<(String, Expr)> = Vec::new();
    for stmt in &function.body {
        if let Stmt::Defer { expr } = stmt {
            let flag = next_reg(&mut reg);
            instructions.push(format!("  {flag} = alloca i1"));
            instructions.push(format!("  store i1 0, ptr {flag}"));
            defer_registry.push((flag, expr.clone()));
        }
    }

    let mut defer_index = 0usize;
    let mut fn_state = FnLowerState {
        is_entry,
        ret_ty: &function.ret_ty,
        defer_registry: &defer_registry,
        defer_index: &mut defer_index,
    };
    let terminated = lower_stmts(
        &function.body,
        ctx,
        &mut instructions,
        &mut reg,
        &locals,
        &mut fn_state,
    )?;

    if !terminated {
        if is_entry {
            instructions.push("  ret i32 0".to_string());
        } else if function.ret_ty == Ty::Unit {
            instructions.push("  ret void".to_string());
        } else {
            return Err(LowerError::Unsupported(format!(
                "function `{}` falls through without a return",
                function.name
            )));
        }
    }

    // `main` is always externally visible (the OS/libc startup code must
    // find it) regardless of whether it's listed in `exports`. Every other
    // function is only externally linked if the module actually exports
    // it -- otherwise `internal`, so a same-named private helper in a
    // different module can never collide with it at link time.
    let linkage = if ctx.local_fns.contains(&function.name) {
        "internal "
    } else {
        ""
    };

    // Every `alloca` moves to the entry block: one executed inside a loop
    // grows the stack on each iteration. Always legal -- an `alloca` here has
    // only a constant type as input, so it depends on no other value.
    let (mut body, rest): (Vec<_>, Vec<_>) = instructions
        .into_iter()
        .partition(|line| line.contains(" = alloca "));
    body.extend(rest);

    // `no-builtins`: an exported function may be named like a libc one
    // (`llabs`), and -O1 and up would otherwise swap calls to it for the
    // builtin. Clang's `-fno-builtin` flag has no effect on IR input.
    Ok(format!(
        "define {linkage}{} @{}({param_list}) \"no-builtins\" {{\nentry:\n{}\n}}\n",
        if is_entry {
            "i32".to_string()
        } else {
            map_ty(&function.ret_ty)?
        },
        ctx.llvm_name(&function.name),
        body.join("\n")
    ))
}

/// Populates `main`'s declared params (assumed by `hir::validate` to be
/// `i64`/`f64`/`str` only) from the real `argv` the linked binary's actual
/// `main(i32 %.argc, ptr %.argv)` receives -- `argv[0]` is the program name,
/// so declared param `i` reads `argv[i + 1]`.
///
/// Validates first: a wrong `argc`, or a non-numeric string for an
/// `i64`/`f64` param, prints an error to stderr (via `dprintf(2, ...)` --
/// see the prelude comment for why not `fprintf(stderr, ...)`) and calls
/// `exit(1)`, per SPEC Open Question 5 -- this is ordinary, expected input
/// validation, not an internal invariant violation, so it gets a message
/// and a clean exit rather than `abort()`. The `argc` check runs *before*
/// any `argv` read, so a short count never reads out of bounds. Reported
/// counts exclude `argv[0]` (the program name) -- "expected N argument(s)"
/// means N *user-supplied* arguments, matching how a person invoking the
/// binary thinks about it, not the raw `argc` value.
fn lower_main_cli_args(
    function: &Function,
    ctx: &mut LowerCtx,
    instructions: &mut Vec<String>,
    reg: &mut usize,
    locals: &mut Locals,
) -> Result<(), LowerError> {
    let expected_args = function.params.len();
    let expected_argc = expected_args as i64 + 1;

    let id = next_id(reg);
    let argc_ok_label = format!("argv.argc.ok.{id}");
    let argc_err_label = format!("argv.argc.err.{id}");

    let argc_matches = next_reg(reg);
    instructions.push(format!(
        "  {argc_matches} = icmp eq i32 %.argc, {expected_argc}"
    ));
    instructions.push(format!(
        "  br i1 {argc_matches}, label %{argc_ok_label}, label %{argc_err_label}"
    ));

    ctx.need("dprintf");
    ctx.need("_exit");
    instructions.push(format!("{argc_err_label}:"));
    let actual_args = next_reg(reg);
    instructions.push(format!("  {actual_args} = sub i32 %.argc, 1"));
    let argc_msg = ctx.intern_string(&format!(
        "error: expected {expected_args} argument(s), got %d\n"
    ));
    instructions.push(format!(
        "  call i32 (i32, ptr, ...) @dprintf(i32 2, ptr @{argc_msg}, i32 {actual_args})"
    ));
    instructions.push("  call void @_exit(i32 1)".to_string());
    instructions.push("  unreachable".to_string());

    instructions.push(format!("{argc_ok_label}:"));

    for (i, param) in function.params.iter().enumerate() {
        let argv_index = i + 1;
        let elem_ptr = next_reg(reg);
        instructions.push(format!(
            "  {elem_ptr} = getelementptr ptr, ptr %.argv, i64 {argv_index}"
        ));
        let arg_str = next_reg(reg);
        instructions.push(format!("  {arg_str} = load ptr, ptr {elem_ptr}"));

        let (llvm_ty, converted) = match param.ty {
            Ty::Str => ("ptr".to_string(), arg_str),
            Ty::I64 => {
                let endptr_slot = next_reg(reg);
                instructions.push(format!("  {endptr_slot} = alloca ptr"));
                let val = next_reg(reg);
                ctx.need("strtoll");
                instructions.push(format!(
                    "  {val} = call i64 @strtoll(ptr {arg_str}, ptr {endptr_slot}, i32 10)"
                ));
                lower_cli_parse_check(
                    &param.name,
                    i,
                    "integer",
                    &arg_str,
                    &endptr_slot,
                    ctx,
                    instructions,
                    reg,
                );
                ("i64".to_string(), val)
            }
            Ty::F64 => {
                let endptr_slot = next_reg(reg);
                instructions.push(format!("  {endptr_slot} = alloca ptr"));
                let val = next_reg(reg);
                ctx.need("strtod");
                instructions.push(format!(
                    "  {val} = call double @strtod(ptr {arg_str}, ptr {endptr_slot})"
                ));
                lower_cli_parse_check(
                    &param.name,
                    i,
                    "float",
                    &arg_str,
                    &endptr_slot,
                    ctx,
                    instructions,
                    reg,
                );
                ("double".to_string(), val)
            }
            _ => {
                return Err(LowerError::Unsupported(format!(
                    "`main` param `{}` has type {:?}, but only i64/f64/str CLI args are supported \
                     (hir::validate should have already rejected this)",
                    param.name, param.ty
                )));
            }
        };

        let ptr_reg = next_reg(reg);
        instructions.push(format!("  {ptr_reg} = alloca {llvm_ty}"));
        instructions.push(format!("  store {llvm_ty} {converted}, ptr {ptr_reg}"));
        locals.insert(param.name.clone(), (ptr_reg, param.ty.clone()));
    }
    Ok(())
}

/// Checks `strtoll`/`strtod`'s `endptr` out-param against the string it
/// parsed: if `endptr` still equals the original pointer, zero characters
/// were consumed -- not a valid number -- so print an error naming the
/// argument (1-indexed, matching how a person counts command-line
/// arguments) and its actual string value, then `exit(1)`. If parsing
/// consumed at least one character, falls through to `ok_label` and lets
/// the caller continue (this doesn't require the *entire* string to have
/// been consumed -- e.g. trailing whitespace -- only that it wasn't
/// rejected outright).
#[allow(clippy::too_many_arguments)]
fn lower_cli_parse_check(
    param_name: &str,
    index: usize,
    kind_noun: &str,
    arg_str: &str,
    endptr_slot: &str,
    ctx: &mut LowerCtx,
    instructions: &mut Vec<String>,
    reg: &mut usize,
) {
    let endptr_val = next_reg(reg);
    instructions.push(format!("  {endptr_val} = load ptr, ptr {endptr_slot}"));
    let parsed_ok = next_reg(reg);
    instructions.push(format!(
        "  {parsed_ok} = icmp ne ptr {endptr_val}, {arg_str}"
    ));

    let id = next_id(reg);
    let ok_label = format!("argv.parse.ok.{id}");
    let err_label = format!("argv.parse.err.{id}");
    instructions.push(format!(
        "  br i1 {parsed_ok}, label %{ok_label}, label %{err_label}"
    ));

    instructions.push(format!("{err_label}:"));
    let msg = ctx.intern_string(&format!(
        "error: argument {} ('{param_name}') is not a valid {kind_noun}: '%s'\n",
        index + 1
    ));
    instructions.push(format!(
        "  call i32 (i32, ptr, ...) @dprintf(i32 2, ptr @{msg}, ptr {arg_str})"
    ));
    instructions.push("  call void @_exit(i32 1)".to_string());
    instructions.push("  unreachable".to_string());

    instructions.push(format!("{ok_label}:"));
}

/// Lower a flat sequence of statements into `instructions`. Returns `true`
/// if control can never fall through past the end of this sequence (it
/// ends in a `return`/`jump`/`cond_jump`) -- `lower_function` uses this to
/// decide whether it still needs to synthesize an implicit trailing
/// return.
///
/// Each `Label` maps 1:1 to an LLVM basic block; `block_open` tracks
/// whether the block currently being emitted into still needs a
/// terminator. It starts `true` -- the function's own `entry:` block
/// (opened by `lower_function`'s wrapper, not by this function) is open
/// before any statement runs. A `Label` encountered while a block is still
/// open closes it first with an explicit fallthrough `br` (LLVM requires
/// every block to end in exactly one terminator; raw text can't have two
/// label lines back to back without one). `hir::validate` already
/// guarantees a `Return`/`Jump`/`CondJump` is only ever followed by a
/// `Label` or the end of the body, so `block_open` is never `false` when a
/// non-`Label` statement is reached.
///
/// `locals` already holds every param and `let` slot (see `lower_function`);
/// `hir::validate`'s scoping rules are its own concern, not re-derived here
/// (the same division of responsibility already used for type-checking).
/// Per-function bookkeeping threaded through `lower_stmts` -- grouped into
/// one struct purely to keep `lower_stmts`'s own argument count small;
/// `is_entry`/`ret_ty` govern `Stmt::Return`'s lowering, `defer_registry`/
/// `defer_index` govern `Stmt::Defer`'s (see `lower_function`, which
/// builds `defer_registry` via a pre-scan before `lower_stmts` runs).
struct FnLowerState<'a> {
    is_entry: bool,
    ret_ty: &'a Ty,
    defer_registry: &'a [(String, Expr)],
    defer_index: &'a mut usize,
}

fn lower_stmts(
    stmts: &[Stmt],
    ctx: &mut LowerCtx,
    instructions: &mut Vec<String>,
    reg: &mut usize,
    locals: &Locals,
    fn_state: &mut FnLowerState,
) -> Result<bool, LowerError> {
    let mut block_open = true;

    for stmt in stmts {
        match stmt {
            Stmt::Label { name } => {
                if block_open {
                    instructions.push(format!("  br label %{name}"));
                }
                instructions.push(format!("{name}:"));
                block_open = true;
            }
            Stmt::Jump { target } => {
                instructions.push(format!("  br label %{target}"));
                block_open = false;
            }
            Stmt::CondJump {
                cond,
                if_true,
                if_false,
            } => {
                let cond_operand = lower_expr(cond, ctx, instructions, reg, locals)?;
                instructions.push(format!(
                    "  br i1 {cond_operand}, label %{if_true}, label %{if_false}"
                ));
                block_open = false;
            }
            Stmt::Expr { expr } => {
                if lower_stmt_expr(expr, ctx, instructions, reg, locals)? {
                    block_open = false;
                }
            }
            Stmt::Return { value } => {
                // The value is computed *before* the defers run (as in Zig):
                // `return unbox(p)` must read `p` before `defer dealloc(p)`
                // frees it.
                let ret = lower_return(
                    value,
                    fn_state.is_entry,
                    fn_state.ret_ty,
                    ctx,
                    instructions,
                    reg,
                    locals,
                )?;
                // Check every defer in the function, in reverse (LIFO)
                // order of textual registration, before the actual
                // return -- each guarded by its own runtime flag, so a
                // defer whose statement was never reached on the path
                // actually taken correctly does not fire. Deliberately
                // *not* narrowed to "defers textually before this
                // return": with arbitrary jumps, a defer positioned later
                // in the source can still be reached (via a backward
                // jump) before an earlier-positioned return runs, so the
                // only sound option -- without doing real reachability
                // analysis, which this project has repeatedly declined to
                // build -- is to check all of them and let each flag
                // decide. A structurally-impossible check is just a
                // provably-false runtime branch, not a correctness risk.
                for (flag, deferred_expr) in fn_state.defer_registry.iter().rev() {
                    let flag_val = next_reg(reg);
                    instructions.push(format!("  {flag_val} = load i1, ptr {flag}"));
                    let id = next_id(reg);
                    let run_label = format!("defer.run.{id}");
                    let skip_label = format!("defer.skip.{id}");
                    instructions.push(format!(
                        "  br i1 {flag_val}, label %{run_label}, label %{skip_label}"
                    ));
                    instructions.push(format!("{run_label}:"));
                    lower_stmt_expr(deferred_expr, ctx, instructions, reg, locals)?;
                    instructions.push(format!("  br label %{skip_label}"));
                    instructions.push(format!("{skip_label}:"));
                }
                instructions.push(ret);
                block_open = false;
            }
            Stmt::Defer { .. } => {
                let (flag, _) = &fn_state.defer_registry[*fn_state.defer_index];
                instructions.push(format!("  store i1 1, ptr {flag}"));
                *fn_state.defer_index += 1;
            }
            // A `let`'s slot already exists (see `lower_function`).
            Stmt::Let { name, value, .. } | Stmt::Assign { name, value } => {
                let (ptr_reg, _) = locals.get(name).ok_or_else(|| {
                    LowerError::Unsupported(format!(
                        "assignment to unknown variable `{name}` during lowering"
                    ))
                })?;
                lower_store(value, ptr_reg, "", ctx, instructions, reg, locals)?;
            }
            Stmt::Store { ptr, offset, value } => {
                let gep = lower_ptr_offset(ptr, offset, ctx, instructions, reg, locals)?;
                lower_store(value, &gep, ", align 1", ctx, instructions, reg, locals)?;
            }
        }
    }
    Ok(!block_open)
}

/// Lowers a `Stmt::Expr`'s expression -- any call whose declared `ty` is
/// `unit` (`hir::validate` already enforces this; `dealloc` has its own
/// dedicated expansion below, everything else -- including `print`/`exit`,
/// now ordinary `std`-provided functions, not compiler intrinsics -- falls
/// through to an ordinary `call void`). Returns `true` if this statement
/// unconditionally terminates the current basic block (mirrors
/// `Stmt::Return`'s `true` in `lower_stmts`; nothing does this anymore --
/// `exit` no longer does, since it's an ordinary call now, not a
/// compiler-recognized terminator), `false` otherwise, so callers know
/// whether to keep lowering the rest of the containing statement list.
fn lower_stmt_expr(
    expr: &Expr,
    ctx: &mut LowerCtx,
    instructions: &mut Vec<String>,
    reg: &mut usize,
    locals: &Locals,
) -> Result<bool, LowerError> {
    match expr {
        Expr::Call { callee, args, .. } if callee == DEALLOC_INTRINSIC => {
            if args.len() != 1 {
                return Err(LowerError::Unsupported(format!(
                    "free called with {} arguments; expected 1",
                    args.len()
                )));
            }
            let ptr_operand = lower_expr(&args[0], ctx, instructions, reg, locals)?;
            ctx.need("free");
            if args[0].ty() == Ty::Ptr {
                // A raw `Ty::Ptr` (from `Expr::Alloc`) never had a header
                // word written -- there is nothing to check, so this calls
                // `free()` directly. Freeing an already-freed raw pointer
                // is real, undefined behavior at the libc level (same as
                // C's own free-twice) -- not caught here, unlike the
                // checked `Box`/`Owned` path below. See SPEC.md "Native
                // Primitives, Part 2".
                instructions.push(format!("  call void @free(ptr {ptr_operand})"));
                return Ok(false);
            }
            let header_ptr = emit_liveness_check(&ptr_operand, ctx, instructions, reg);
            // Mark freed before handing the block back to libc's `free` --
            // a later `Unbox`/`free` on this same pointer must trap, not
            // silently corrupt memory.
            instructions.push(format!("  store volatile i64 0, ptr {header_ptr}"));
            instructions.push(format!("  call void @free(ptr {header_ptr})"));
            Ok(false)
        }
        Expr::Call { callee, args, .. } => {
            let (param_tys, ret_ty) = ctx.function_sigs.get(callee).cloned().ok_or_else(|| {
                LowerError::Unsupported(format!(
                    "call to unknown function `{callee}` during lowering"
                ))
            })?;
            debug_assert_eq!(
                ret_ty,
                Ty::Unit,
                "hir::validate only allows a unit-returning call in statement position"
            );
            let mut arg_operands = Vec::with_capacity(args.len());
            for (arg, param_ty) in args.iter().zip(&param_tys) {
                let operand = lower_expr(arg, ctx, instructions, reg, locals)?;
                arg_operands.push(format!("{} {operand}", map_ty(param_ty)?));
            }
            instructions.push(format!(
                "  call void @{}({})",
                ctx.llvm_name(callee),
                arg_operands.join(", ")
            ));
            Ok(false)
        }
        // A `unit`-returning `extern` call as a bare statement -- e.g.
        // `lib/std/io.nir`'s `print` wraps `puts`/`printf` exactly this
        // way. `lower_expr`'s own `Expr::Extern` arm rejects `ty: Unit`
        // (same "no legal void sub-expression value" limitation as an
        // ordinary `Call`), so this is that arm's statement-position
        // counterpart, mirroring the generic `Expr::Call` arm just above.
        Expr::Extern {
            symbol,
            args,
            param_tys,
            variadic_args,
            ty,
        } if *ty == Ty::Unit => {
            let (call_prefix, joined_args) = lower_extern_call_args(
                symbol,
                args,
                param_tys,
                variadic_args,
                ty,
                ctx,
                instructions,
                reg,
                locals,
            )?;
            instructions.push(format!("  call void {call_prefix}@{symbol}({joined_args})"));
            Ok(false)
        }
        other => Err(LowerError::Unsupported(format!(
            "expression statement `{other:?}` not yet supported"
        ))),
    }
}

/// Emits the code computing a `return`'s value, and returns the `ret`
/// instruction itself for the caller to place after any defers.
fn lower_return(
    value: &Option<Expr>,
    is_entry: bool,
    ret_ty: &Ty,
    ctx: &mut LowerCtx,
    instructions: &mut Vec<String>,
    reg: &mut usize,
    locals: &Locals,
) -> Result<String, LowerError> {
    match value {
        None => Ok("  ret void".to_string()),
        Some(expr) => {
            if is_entry && expr.ty() != Ty::I64 {
                return Err(LowerError::Unsupported(
                    "`main` must return an i64 value".to_string(),
                ));
            }
            let operand = lower_expr(expr, ctx, instructions, reg, locals)?;
            let final_operand = if is_entry {
                let truncated = next_reg(reg);
                instructions.push(format!("  {truncated} = trunc i64 {operand} to i32"));
                truncated
            } else {
                operand
            };
            let llvm_ty = if is_entry {
                "i32".to_string()
            } else {
                map_ty(ret_ty)?
            };
            Ok(format!("  ret {llvm_ty} {final_operand}"))
        }
    }
}

fn lower_expr(
    expr: &Expr,
    ctx: &mut LowerCtx,
    instructions: &mut Vec<String>,
    reg: &mut usize,
    locals: &Locals,
) -> Result<String, LowerError> {
    match expr {
        Expr::IntLit { value, .. } => Ok(value.to_string()),
        Expr::FloatLit { value, .. } => Ok(format_f64_literal(*value)),
        Expr::BoolLit { value, .. } => Ok(if *value { "1" } else { "0" }.to_string()),
        Expr::StrLit { value, .. } => {
            let name = ctx.intern_string(value);
            Ok(format!("@{name}"))
        }
        Expr::Var { name, .. } => {
            let (ptr, var_ty) = locals.get(name).ok_or_else(|| {
                LowerError::Unsupported(format!("variable `{name}` not found during lowering"))
            })?;
            let llvm_ty = map_ty(var_ty)?;
            let dest = next_reg(reg);
            instructions.push(format!("  {dest} = load {llvm_ty}, ptr {ptr}"));
            Ok(dest)
        }
        // `and`/`or` short-circuit: the right operand runs only if the left
        // one hasn't already decided the result (`i < len and a[i] == x`).
        // An entry-block slot holds the result, so no `phi` needs to know
        // which block each operand ended in.
        Expr::Binary {
            op: op @ (BinOp::And | BinOp::Or),
            lhs,
            rhs,
            ..
        } => {
            let id = next_id(reg);
            let rhs_label = format!("logic.rhs.{id}");
            let end_label = format!("logic.end.{id}");
            let slot = next_reg(reg);
            instructions.push(format!("  {slot} = alloca i1"));
            let l = lower_expr(lhs, ctx, instructions, reg, locals)?;
            instructions.push(format!("  store i1 {l}, ptr {slot}"));
            let (if_true, if_false) = if *op == BinOp::And {
                (&rhs_label, &end_label)
            } else {
                (&end_label, &rhs_label)
            };
            instructions.push(format!("  br i1 {l}, label %{if_true}, label %{if_false}"));
            instructions.push(format!("{rhs_label}:"));
            let r = lower_expr(rhs, ctx, instructions, reg, locals)?;
            instructions.push(format!("  store i1 {r}, ptr {slot}"));
            instructions.push(format!("  br label %{end_label}"));
            instructions.push(format!("{end_label}:"));
            let dest = next_reg(reg);
            instructions.push(format!("  {dest} = load i1, ptr {slot}"));
            Ok(dest)
        }
        Expr::Binary { op, lhs, rhs, .. } => {
            let l = lower_expr(lhs, ctx, instructions, reg, locals)?;
            let r = lower_expr(rhs, ctx, instructions, reg, locals)?;
            if *op == BinOp::Concat {
                let buf = lower_concat(&l, &r, ctx, instructions, reg);
                // A nested `concat`'s buffer has no other use, so it's freed
                // here. Any other operand may be a literal or still be live.
                for (expr, operand) in [(lhs, &l), (rhs, &r)] {
                    if matches!(
                        **expr,
                        Expr::Binary {
                            op: BinOp::Concat,
                            ..
                        }
                    ) {
                        ctx.need("free");
                        instructions.push(format!("  call void @free(ptr {operand})"));
                    }
                }
                return Ok(buf);
            }
            if lhs.ty() == Ty::Str {
                ctx.need("strcmp");
                return lower_str_comparison(*op, &l, &r, instructions, reg);
            }
            let instr = binary_instruction(*op, &lhs.ty(), &l, &r)?;
            if matches!(op, BinOp::Div | BinOp::Rem) && matches!(lhs.ty(), Ty::I64 | Ty::Byte) {
                emit_division_check(&l, &r, rhs, ctx, instructions, reg)?;
            }
            let dest = next_reg(reg);
            instructions.push(format!("  {dest} = {instr}"));
            Ok(dest)
        }
        Expr::Unary { op, value, .. } => {
            let v = lower_expr(value, ctx, instructions, reg, locals)?;
            let instr = unary_instruction(*op, &value.ty(), &v)?;
            let dest = next_reg(reg);
            instructions.push(format!("  {dest} = {instr}"));
            Ok(dest)
        }
        Expr::Call { callee, args, .. } => {
            let (param_tys, ret_ty) = ctx.function_sigs.get(callee).cloned().ok_or_else(|| {
                LowerError::Unsupported(format!(
                    "call to unknown function `{callee}` during lowering"
                ))
            })?;
            if ret_ty == Ty::Unit {
                return Err(LowerError::Unsupported(format!(
                    "calling `{callee}`, which returns unit, as a sub-expression is not yet supported"
                )));
            }
            let mut arg_operands = Vec::with_capacity(args.len());
            for (arg, param_ty) in args.iter().zip(&param_tys) {
                let operand = lower_expr(arg, ctx, instructions, reg, locals)?;
                arg_operands.push(format!("{} {operand}", map_ty(param_ty)?));
            }
            let llvm_ret_ty = map_ty(&ret_ty)?;
            let joined_args = arg_operands.join(", ");
            let dest = next_reg(reg);
            instructions.push(format!(
                "  {dest} = call {llvm_ret_ty} @{}({joined_args})",
                ctx.llvm_name(callee)
            ));
            Ok(dest)
        }
        Expr::Index { ty, .. }
        | Expr::AdtField { ty, .. }
        | Expr::ArrayLit { ty, .. }
        | Expr::AdtLit { ty, .. } => {
            let (ptr, align) = lower_addr(expr, ctx, instructions, reg, locals)?;
            let llvm_ty = map_ty(ty)?;
            let dest = next_reg(reg);
            instructions.push(format!("  {dest} = load {llvm_ty}, ptr {ptr}{align}"));
            Ok(dest)
        }
        Expr::AdtTag { value, .. } => {
            let Ty::Adt(adt_name) = value.ty() else {
                return Err(LowerError::Unsupported(
                    "adt_tag base declared as a non-ADT type during lowering".to_string(),
                ));
            };
            let adt_llvm_ty = format!("%adt.{adt_name}");
            let (base, align) = lower_addr(value, ctx, instructions, reg, locals)?;
            let tag32 = load_adt_tag(&adt_llvm_ty, &base, align, instructions, reg);
            // `AdtTag`'s HIR type is always `Ty::I64` (see `hir::validate`),
            // widened from the `i32` tag actually stored.
            let dest = next_reg(reg);
            instructions.push(format!("  {dest} = sext i32 {tag32} to i64"));
            Ok(dest)
        }
        Expr::Box { value, ty } => {
            let (Ty::Box(inner_ty) | Ty::Owned(inner_ty)) = ty else {
                return Err(LowerError::Unsupported(
                    "box declared as a non-box type during lowering".to_string(),
                ));
            };
            let size = ty_byte_size(inner_ty, &ctx.adt_defs)?;
            // Every `box` allocation carries an 8-byte header (an `i64`
            // "live"/"freed" sentinel) immediately before the payload --
            // see `emit_liveness_check`/`free`'s lowering below. The
            // pointer this expression produces always points *past* the
            // header, so every other consumer (ADT fields, function
            // params, arrays of boxes) keeps treating it as an ordinary
            // opaque `ptr`, exactly as before.
            let alloc_size = checked_layout_add(size, 8, "sizing a box allocation's header")?;
            let raw = next_reg(reg);
            ctx.need("malloc");
            instructions.push(format!("  {raw} = call ptr @malloc(i64 {alloc_size})"));
            instructions.push(format!("  store i64 1, ptr {raw}"));
            let ptr = next_reg(reg);
            instructions.push(format!("  {ptr} = getelementptr i8, ptr {raw}, i64 8"));
            lower_store(value, &ptr, "", ctx, instructions, reg, locals)?;
            Ok(ptr)
        }
        Expr::Unbox { value, ty } => {
            let ptr_operand = lower_expr(value, ctx, instructions, reg, locals)?;
            emit_liveness_check(&ptr_operand, ctx, instructions, reg);
            let inner_llvm_ty = map_ty(ty)?;
            let dest = next_reg(reg);
            instructions.push(format!(
                "  {dest} = load {inner_llvm_ty}, ptr {ptr_operand}"
            ));
            Ok(dest)
        }
        Expr::Extern {
            symbol,
            args,
            param_tys,
            variadic_args,
            ty,
        } => {
            if *ty == Ty::Unit {
                // Same limitation as an ordinary Call returning unit (see
                // this file's module doc comment): there is no legal way
                // to hold a `void` value in LLVM IR as a sub-expression.
                return Err(LowerError::Unsupported(format!(
                    "calling extern `{symbol}`, which returns unit, as a sub-expression is not yet supported"
                )));
            }
            let (call_prefix, joined_args) = lower_extern_call_args(
                symbol,
                args,
                param_tys,
                variadic_args,
                ty,
                ctx,
                instructions,
                reg,
                locals,
            )?;
            let llvm_ret_ty = map_ty(ty)?;
            let dest = next_reg(reg);
            instructions.push(format!(
                "  {dest} = call {llvm_ret_ty} {call_prefix}@{symbol}({joined_args})"
            ));
            Ok(dest)
        }
        Expr::Alloc { size, .. } => {
            let size_operand = lower_expr(size, ctx, instructions, reg, locals)?;
            let dest = next_reg(reg);
            ctx.need("malloc");
            instructions.push(format!("  {dest} = call ptr @malloc(i64 {size_operand})"));
            Ok(dest)
        }
        Expr::Load { ptr, offset, ty } => {
            let gep = lower_ptr_offset(ptr, offset, ctx, instructions, reg, locals)?;
            let llvm_ty = map_ty(ty)?;
            let dest = next_reg(reg);
            // `align 1` -- a runtime-computed byte offset has no alignment
            // guarantee, same reasoning as ADT field reads/writes
            // (`lower_adt_lit`/`lower_adt_field`).
            instructions.push(format!("  {dest} = load {llvm_ty}, ptr {gep}, align 1"));
            Ok(dest)
        }
        Expr::Cast { value, to, .. } => {
            let operand = lower_expr(value, ctx, instructions, reg, locals)?;
            let from_ty = value.ty();
            // `Ptr`/`Str` share the identical LLVM representation
            // (`ptr`) -- a zero-cost bitcast, no instruction needed at
            // all, just reuse the operand register directly.
            if matches!((&from_ty, to), (Ty::Ptr, Ty::Str) | (Ty::Str, Ty::Ptr)) {
                return Ok(operand);
            }
            let from_llvm = map_ty(&from_ty)?;
            let to_llvm = map_ty(to)?;
            // Saturating (NaN -> 0): plain `fptosi` is poison out of range.
            if from_ty == Ty::F64 && matches!(to, Ty::I64 | Ty::Byte) {
                let intrinsic = if *to == Ty::I64 {
                    FPTOSI_I64
                } else {
                    FPTOSI_I8
                };
                ctx.need(intrinsic);
                let dest = next_reg(reg);
                instructions.push(format!(
                    "  {dest} = call {to_llvm} @{intrinsic}(double {operand})"
                ));
                return Ok(dest);
            }
            let opcode = match (&from_ty, to) {
                (Ty::I64, Ty::F64) => "sitofp",
                (Ty::I64, Ty::Byte) => "trunc",
                (Ty::Byte, Ty::I64) => "sext",
                (Ty::Byte, Ty::F64) => "sitofp",
                (f, t) => {
                    return Err(LowerError::Unsupported(format!(
                        "unsupported cast from {f:?} to {t:?}"
                    )));
                }
            };
            let dest = next_reg(reg);
            instructions.push(format!(
                "  {dest} = {opcode} {from_llvm} {operand} to {to_llvm}"
            ));
            Ok(dest)
        }
    }
}

/// Stores `value` at `dest`. An array or ADT already in memory is copied
/// there directly, never passing through a first-class aggregate.
fn lower_store(
    value: &Expr,
    dest: &str,
    align: &str,
    ctx: &mut LowerCtx,
    instructions: &mut Vec<String>,
    reg: &mut usize,
    locals: &Locals,
) -> Result<(), LowerError> {
    let ty = value.ty();
    let in_memory = matches!(
        value,
        Expr::Var { .. }
            | Expr::Index { .. }
            | Expr::AdtField { .. }
            | Expr::ArrayLit { .. }
            | Expr::AdtLit { .. }
    );
    if in_memory && matches!(ty, Ty::Array { .. } | Ty::Adt(_)) {
        let (src, _) = lower_addr(value, ctx, instructions, reg, locals)?;
        let size = ty_byte_size(&ty, &ctx.adt_defs)?;
        ctx.need(MEMMOVE);
        instructions.push(format!(
            "  call void @{MEMMOVE}(ptr {dest}, ptr {src}, i64 {size}, i1 false)"
        ));
    } else {
        let operand = lower_expr(value, ctx, instructions, reg, locals)?;
        let llvm_ty = map_ty(&ty)?;
        instructions.push(format!("  store {llvm_ty} {operand}, ptr {dest}{align}"));
    }
    Ok(())
}

/// Whether `expr` is a literal LLVM can spell as a constant.
fn is_constant(expr: &Expr) -> bool {
    match expr {
        Expr::IntLit { .. }
        | Expr::FloatLit { .. }
        | Expr::BoolLit { .. }
        | Expr::StrLit { .. } => true,
        Expr::ArrayLit { elements, .. } => elements.iter().all(is_constant),
        _ => false,
    }
}

/// The typed LLVM constant (`i64 7`, `[2 x i1] [i1 1, i1 0]`) for an
/// [`is_constant`] expression.
fn constant_text(expr: &Expr, ctx: &mut LowerCtx) -> Result<String, LowerError> {
    let value = match expr {
        Expr::IntLit { value, .. } => value.to_string(),
        Expr::FloatLit { value, .. } => format_f64_literal(*value),
        Expr::BoolLit { value, .. } => u8::from(*value).to_string(),
        Expr::StrLit { value, .. } => format!("@{}", ctx.intern_string(value)),
        Expr::ArrayLit { elements, .. } => {
            let elements = elements
                .iter()
                .map(|e| constant_text(e, ctx))
                .collect::<Result<Vec<_>, _>>()?;
            format!("[{}]", elements.join(", "))
        }
        other => {
            return Err(LowerError::Unsupported(format!(
                "`{other:?}` is not a constant"
            )));
        }
    };
    Ok(format!("{} {value}", map_ty(&expr.ty())?))
}

/// Lowers `expr` to where its value sits in memory, plus the alignment
/// suffix a load from there needs. A local, and any element or field of one,
/// is addressed in place; an all-literal array is a constant global; other
/// array and ADT literals are built in a slot; anything else is computed and
/// spilled to one.
fn lower_addr(
    expr: &Expr,
    ctx: &mut LowerCtx,
    instructions: &mut Vec<String>,
    reg: &mut usize,
    locals: &Locals,
) -> Result<(String, &'static str), LowerError> {
    match expr {
        Expr::Var { name, .. } => {
            let (ptr, _) = locals.get(name).ok_or_else(|| {
                LowerError::Unsupported(format!("variable `{name}` not found during lowering"))
            })?;
            Ok((ptr.clone(), ""))
        }
        Expr::Index { array, index, .. } => {
            let Ty::Array { len, .. } = array.ty() else {
                return Err(LowerError::Unsupported(
                    "index base declared as a non-array type during lowering".to_string(),
                ));
            };
            let array_llvm_ty = map_ty(&array.ty())?;
            let (base, align) = lower_addr(array, ctx, instructions, reg, locals)?;
            let index_operand = lower_expr(index, ctx, instructions, reg, locals)?;

            // Bounds check: trap rather than read out-of-bounds memory for a
            // runtime-computed index (a compile-time-constant out-of-range
            // index is already rejected by hir::validate; this still checks
            // it too, uniformly, rather than special-casing literal indices).
            let above_zero = next_reg(reg);
            instructions.push(format!("  {above_zero} = icmp sge i64 {index_operand}, 0"));
            let below_len = next_reg(reg);
            instructions.push(format!(
                "  {below_len} = icmp slt i64 {index_operand}, {len}"
            ));
            let in_bounds = next_reg(reg);
            instructions.push(format!("  {in_bounds} = and i1 {above_zero}, {below_len}"));
            emit_trap_unless(&in_bounds, "index", ctx, instructions, reg);

            let elem_ptr = next_reg(reg);
            instructions.push(format!(
                "  {elem_ptr} = getelementptr {array_llvm_ty}, ptr {base}, i64 0, i64 {index_operand}"
            ));
            Ok((elem_ptr, align))
        }
        Expr::AdtField {
            value,
            variant,
            field,
            ..
        } => {
            let Ty::Adt(adt_name) = value.ty() else {
                return Err(LowerError::Unsupported(
                    "adt_field base declared as a non-ADT type during lowering".to_string(),
                ));
            };
            let def = ctx.adt_defs.get(&adt_name).ok_or_else(|| {
                LowerError::Unsupported(format!("ADT `{adt_name}` not found during lowering"))
            })?;
            let variant_index = def
                .variants
                .iter()
                .position(|v| &v.name == variant)
                .ok_or_else(|| {
                    LowerError::Unsupported(format!(
                        "ADT `{adt_name}` has no variant `{variant}` during lowering"
                    ))
                })?;
            let offset = adt_field_byte_offset(&def.variants[variant_index], field, &ctx.adt_defs)?;
            let adt_llvm_ty = format!("%adt.{adt_name}");
            let (base, align) = lower_addr(value, ctx, instructions, reg, locals)?;

            // `hir::validate` can prove the ADT/variant/field names and types,
            // but not which variant an arbitrary runtime value holds. Check the
            // stored tag before reinterpreting its payload; a mismatch must
            // trap rather than read another variant's bytes as this field.
            let tag = load_adt_tag(&adt_llvm_ty, &base, align, instructions, reg);
            let tag_matches = next_reg(reg);
            instructions.push(format!(
                "  {tag_matches} = icmp eq i32 {tag}, {variant_index}"
            ));
            emit_trap_unless(&tag_matches, "adt_field", ctx, instructions, reg);

            let payload_ptr = adt_payload_ptr(&adt_llvm_ty, &base, instructions, reg);
            let field_ptr = next_reg(reg);
            instructions.push(format!(
                "  {field_ptr} = getelementptr i8, ptr {payload_ptr}, i32 {offset}"
            ));
            // Fields are packed, so nothing under one is known to be aligned.
            Ok((field_ptr, ", align 1"))
        }
        Expr::ArrayLit { elements, ty } => {
            let Ty::Array { .. } = ty else {
                return Err(LowerError::Unsupported(
                    "array literal declared as a non-array type during lowering".to_string(),
                ));
            };
            if is_constant(expr) {
                let constant = constant_text(expr, ctx)?;
                let name = format!("@.arr.{}", ctx.array_constants.len());
                ctx.array_constants
                    .push(format!("{name} = private unnamed_addr constant {constant}"));
                return Ok((name, ""));
            }
            // A fresh slot, so `a = [a[1], a[0]]` reads the old `a`.
            let array_llvm_ty = map_ty(ty)?;
            let slot = next_reg(reg);
            instructions.push(format!("  {slot} = alloca {array_llvm_ty}"));
            for (i, element) in elements.iter().enumerate() {
                let elem_ptr = next_reg(reg);
                instructions.push(format!(
                    "  {elem_ptr} = getelementptr {array_llvm_ty}, ptr {slot}, i64 0, i64 {i}"
                ));
                lower_store(element, &elem_ptr, "", ctx, instructions, reg, locals)?;
            }
            Ok((slot, ""))
        }
        Expr::AdtLit {
            adt,
            variant,
            fields,
            ..
        } => {
            let def = ctx.adt_defs.get(adt).cloned().ok_or_else(|| {
                LowerError::Unsupported(format!("ADT `{adt}` not found during lowering"))
            })?;
            let variant_index = def
                .variants
                .iter()
                .position(|v| &v.name == variant)
                .ok_or_else(|| {
                    LowerError::Unsupported(format!(
                        "ADT `{adt}` has no variant `{variant}` during lowering"
                    ))
                })?;
            let variant_def = &def.variants[variant_index];
            let adt_llvm_ty = format!("%adt.{adt}");

            let slot = next_reg(reg);
            instructions.push(format!("  {slot} = alloca {adt_llvm_ty}"));

            let tag_ptr = next_reg(reg);
            instructions.push(format!(
                "  {tag_ptr} = getelementptr {adt_llvm_ty}, ptr {slot}, i32 0, i32 0"
            ));
            instructions.push(format!("  store i32 {variant_index}, ptr {tag_ptr}"));

            let payload_ptr = adt_payload_ptr(&adt_llvm_ty, &slot, instructions, reg);
            for field_init in fields {
                let offset = adt_field_byte_offset(variant_def, &field_init.name, &ctx.adt_defs)?;
                let field_ptr = next_reg(reg);
                instructions.push(format!(
                    "  {field_ptr} = getelementptr i8, ptr {payload_ptr}, i32 {offset}"
                ));
                lower_store(
                    &field_init.value,
                    &field_ptr,
                    ", align 1",
                    ctx,
                    instructions,
                    reg,
                    locals,
                )?;
            }
            Ok((slot, ""))
        }
        _ => {
            let value = lower_expr(expr, ctx, instructions, reg, locals)?;
            let llvm_ty = map_ty(&expr.ty())?;
            let slot = next_reg(reg);
            instructions.push(format!("  {slot} = alloca {llvm_ty}"));
            instructions.push(format!("  store {llvm_ty} {value}, ptr {slot}"));
            Ok((slot, ""))
        }
    }
}

/// Lowers `Expr::Extern`'s arguments (fixed `args` plus an optional
/// `variadic_args` tail) and declares its symbol -- shared by
/// `lower_expr`'s and `lower_stmt`'s `Expr::Extern` arms (SPEC.md
/// "Native Primitives, Part 1b"). Returns `(call_prefix, joined_args)`:
/// `call_prefix` is empty for a plain (non-variadic) call, matching
/// today's exact `call {ret} @symbol(...)` text; when `variadic_args`
/// is non-empty it's LLVM's explicit function-type call syntax
/// (`"(fixed_types, ...) "`, trailing space included) -- required so a
/// truly variadic C function's calling convention (which registers
/// floating variadic args land in) is generated correctly. Confirmed
/// empirically that omitting this (either a non-variadic declare/call,
/// or a fully-variadic zero-fixed-param one) silently corrupts or
/// crashes -- see SPEC.md's "Native Primitives, Part 1b" section.
#[allow(clippy::too_many_arguments)]
fn lower_extern_call_args(
    symbol: &str,
    args: &[Expr],
    param_tys: &[Ty],
    variadic_args: &[Expr],
    ty: &Ty,
    ctx: &mut LowerCtx,
    instructions: &mut Vec<String>,
    reg: &mut usize,
    locals: &Locals,
) -> Result<(String, String), LowerError> {
    ctx.declare_extern(symbol, param_tys, ty, !variadic_args.is_empty())?;
    let mut arg_operands = Vec::with_capacity(args.len() + variadic_args.len());
    for (arg, param_ty) in args.iter().zip(param_tys) {
        let operand = lower_expr(arg, ctx, instructions, reg, locals)?;
        arg_operands.push(format!("{} {operand}", map_ty(param_ty)?));
    }
    for arg in variadic_args {
        let operand = lower_expr(arg, ctx, instructions, reg, locals)?;
        arg_operands.push(format!("{} {operand}", map_ty(&arg.ty())?));
    }
    let call_prefix = if variadic_args.is_empty() {
        String::new()
    } else {
        let mut fixed = param_tys
            .iter()
            .map(map_ty)
            .collect::<Result<Vec<_>, LowerError>>()?
            .join(", ");
        if !fixed.is_empty() {
            fixed.push_str(", ");
        }
        fixed.push_str("...");
        format!("({fixed}) ")
    };
    Ok((call_prefix, arg_operands.join(", ")))
}

/// Computes `ptr + offset` (bytes) as a single `getelementptr i8` --
/// shared by `Expr::Load`'s and `Stmt::Store`'s lowering (SPEC.md
/// "Native Primitives, Part 2").
fn lower_ptr_offset(
    ptr: &Expr,
    offset: &Expr,
    ctx: &mut LowerCtx,
    instructions: &mut Vec<String>,
    reg: &mut usize,
    locals: &Locals,
) -> Result<String, LowerError> {
    let ptr_operand = lower_expr(ptr, ctx, instructions, reg, locals)?;
    let offset_operand = lower_expr(offset, ctx, instructions, reg, locals)?;
    let gep = next_reg(reg);
    instructions.push(format!(
        "  {gep} = getelementptr i8, ptr {ptr_operand}, i64 {offset_operand}"
    ));
    Ok(gep)
}

/// Branches on the `i1` `ok`: false calls `abort()`, true falls through into
/// a fresh `{name}.ok.N` block. The one shape of every runtime check here.
fn emit_trap_unless(
    ok: &str,
    name: &str,
    ctx: &mut LowerCtx,
    instructions: &mut Vec<String>,
    reg: &mut usize,
) {
    ctx.need("abort");
    let id = next_id(reg);
    instructions.push(format!(
        "  br i1 {ok}, label %{name}.ok.{id}, label %{name}.trap.{id}"
    ));
    instructions.push(format!("{name}.trap.{id}:"));
    instructions.push("  call void @abort()".to_string());
    instructions.push("  unreachable".to_string());
    instructions.push(format!("{name}.ok.{id}:"));
}

/// Integer `div`/`rem` by zero, and `MIN / -1`, are undefined behavior in
/// LLVM (division by zero silently printed 0) -- trap instead. A literal
/// divisor other than 0 and -1 can hit neither, so needs no check.
fn emit_division_check(
    l: &str,
    r: &str,
    rhs: &Expr,
    ctx: &mut LowerCtx,
    instructions: &mut Vec<String>,
    reg: &mut usize,
) -> Result<(), LowerError> {
    if matches!(rhs, Expr::IntLit { value, .. } if !matches!(value, 0 | -1)) {
        return Ok(());
    }
    let ty = rhs.ty();
    let min = if ty == Ty::Byte {
        i64::from(i8::MIN)
    } else {
        i64::MIN
    };
    let llvm_ty = map_ty(&ty)?;
    let mut emit = |instr: String| {
        let dest = next_reg(reg);
        instructions.push(format!("  {dest} = {instr}"));
        dest
    };
    let non_zero = emit(format!("icmp ne {llvm_ty} {r}, 0"));
    let not_min = emit(format!("icmp ne {llvm_ty} {l}, {min}"));
    let not_minus_one = emit(format!("icmp ne {llvm_ty} {r}, -1"));
    let no_overflow = emit(format!("or i1 {not_min}, {not_minus_one}"));
    let ok = emit(format!("and i1 {non_zero}, {no_overflow}"));
    emit_trap_unless(&ok, "div", ctx, instructions, reg);
    Ok(())
}

/// Checks that `ptr_operand` (a `box`-allocated pointer, offset past its
/// header -- see `Expr::Box`'s lowering above) is still "live". Traps via
/// `abort()` if it was already freed (or was never a valid allocation),
/// the same "runtime trap, not undefined behavior" posture as the
/// ADT-field-mismatch/array-bounds traps elsewhere in this file. Used by
/// both `Unbox` and `free`'s lowering (`lower_stmt_expr`).
///
/// The header accesses are `volatile`: the check deliberately reads memory
/// after `free`, which the optimizer otherwise knows is undefined and (at
/// `-O2`) replaced the whole trapping program with `unreachable`.
fn emit_liveness_check(
    ptr_operand: &str,
    ctx: &mut LowerCtx,
    instructions: &mut Vec<String>,
    reg: &mut usize,
) -> String {
    let header_ptr = next_reg(reg);
    instructions.push(format!(
        "  {header_ptr} = getelementptr i8, ptr {ptr_operand}, i64 -8"
    ));
    let live = next_reg(reg);
    instructions.push(format!("  {live} = load volatile i64, ptr {header_ptr}"));
    let is_live = next_reg(reg);
    instructions.push(format!("  {is_live} = icmp eq i64 {live}, 1"));
    emit_trap_unless(&is_live, "box_live", ctx, instructions, reg);
    header_ptr
}

/// Loads the `i32` tag (field 0) of the ADT at `base`.
fn load_adt_tag(
    adt_llvm_ty: &str,
    base: &str,
    align: &str,
    instructions: &mut Vec<String>,
    reg: &mut usize,
) -> String {
    let tag_ptr = next_reg(reg);
    instructions.push(format!(
        "  {tag_ptr} = getelementptr {adt_llvm_ty}, ptr {base}, i32 0, i32 0"
    ));
    let tag = next_reg(reg);
    instructions.push(format!("  {tag} = load i32, ptr {tag_ptr}{align}"));
    tag
}

/// GEPs from an ADT's own pointer (`base_ptr`, of LLVM type `adt_llvm_ty`)
/// to its payload buffer (field index 1 -- field 0 is always the `i32`
/// tag), returning the payload pointer register. Shared by `AdtLit`
/// (writing fields) and `AdtField` (reading one).
fn adt_payload_ptr(
    adt_llvm_ty: &str,
    base_ptr: &str,
    instructions: &mut Vec<String>,
    reg: &mut usize,
) -> String {
    let payload_ptr = next_reg(reg);
    instructions.push(format!(
        "  {payload_ptr} = getelementptr {adt_llvm_ty}, ptr {base_ptr}, i32 0, i32 1"
    ));
    payload_ptr
}

/// Lowers a `str`-typed `Eq`..`Ge` comparison to a `strcmp` call followed by
/// an `icmp` on its result against `0` -- content/lexicographic comparison,
/// matching Rust's `str` `PartialEq`/`PartialOrd`, not pointer identity.
/// `Ge`/`Gt`/`Lt`/`Le`'s only reachable operand type is `str` here because
/// `hir::validate` requires both `Binary` operands to share a type, and this
/// helper is only called when `lhs.ty() == Ty::Str`.
fn lower_str_comparison(
    op: BinOp,
    l: &str,
    r: &str,
    instructions: &mut Vec<String>,
    reg: &mut usize,
) -> Result<String, LowerError> {
    let predicate = match op {
        BinOp::Eq => "eq",
        BinOp::Ne => "ne",
        BinOp::Lt => "slt",
        BinOp::Le => "sle",
        BinOp::Gt => "sgt",
        BinOp::Ge => "sge",
        other => {
            return Err(LowerError::Unsupported(format!(
                "operator `{other:?}` is not supported for str operands"
            )));
        }
    };
    let cmp = next_reg(reg);
    instructions.push(format!("  {cmp} = call i32 @strcmp(ptr {l}, ptr {r})"));
    let dest = next_reg(reg);
    instructions.push(format!("  {dest} = icmp {predicate} i32 {cmp}, 0"));
    Ok(dest)
}

/// Lowers `BinOp::Concat` for real: `strlen` both operands, `malloc` a
/// buffer sized to fit both plus a null terminator, `memcpy` each by its
/// length to build the result -- no longer restricted to `print`'s argument
/// (SPEC.md "Native Primitives, Part 4a"), yields an ordinary `str` value
/// usable anywhere. Infallible (unlike `lower_str_comparison`, `Concat`
/// has no other operator to reject here -- `hir::validate` already
/// guarantees both operands are `str`).
fn lower_concat(
    l: &str,
    r: &str,
    ctx: &mut LowerCtx,
    instructions: &mut Vec<String>,
    reg: &mut usize,
) -> String {
    for symbol in ["strlen", "malloc", MEMCPY] {
        ctx.need(symbol);
    }
    let len_l = next_reg(reg);
    instructions.push(format!("  {len_l} = call i64 @strlen(ptr {l})"));
    let len_r = next_reg(reg);
    instructions.push(format!("  {len_r} = call i64 @strlen(ptr {r})"));
    let sum = next_reg(reg);
    instructions.push(format!("  {sum} = add i64 {len_l}, {len_r}"));
    let total = next_reg(reg);
    instructions.push(format!("  {total} = add i64 {sum}, 1"));
    let buf = next_reg(reg);
    instructions.push(format!("  {buf} = call ptr @malloc(i64 {total})"));
    instructions.push(format!(
        "  call void @{MEMCPY}(ptr {buf}, ptr {l}, i64 {len_l}, i1 false)"
    ));
    let tail = next_reg(reg);
    instructions.push(format!(
        "  {tail} = getelementptr i8, ptr {buf}, i64 {len_l}"
    ));
    // `r`'s length plus its null terminator.
    let tail_len = next_reg(reg);
    instructions.push(format!("  {tail_len} = add i64 {len_r}, 1"));
    instructions.push(format!(
        "  call void @{MEMCPY}(ptr {tail}, ptr {r}, i64 {tail_len}, i1 false)"
    ));
    buf
}

fn binary_instruction(op: BinOp, ty: &Ty, l: &str, r: &str) -> Result<String, LowerError> {
    let llvm_ty = map_ty(ty)?;
    let instr = match (op, ty) {
        (BinOp::Add, Ty::I64 | Ty::Byte) => format!("add {llvm_ty} {l}, {r}"),
        (BinOp::Add, Ty::F64) => format!("fadd {llvm_ty} {l}, {r}"),
        (BinOp::Sub, Ty::I64 | Ty::Byte) => format!("sub {llvm_ty} {l}, {r}"),
        (BinOp::Sub, Ty::F64) => format!("fsub {llvm_ty} {l}, {r}"),
        (BinOp::Mul, Ty::I64 | Ty::Byte) => format!("mul {llvm_ty} {l}, {r}"),
        (BinOp::Mul, Ty::F64) => format!("fmul {llvm_ty} {l}, {r}"),
        (BinOp::Div, Ty::I64 | Ty::Byte) => format!("sdiv {llvm_ty} {l}, {r}"),
        (BinOp::Div, Ty::F64) => format!("fdiv {llvm_ty} {l}, {r}"),
        (BinOp::Rem, Ty::I64 | Ty::Byte) => format!("srem {llvm_ty} {l}, {r}"),
        (BinOp::Rem, Ty::F64) => format!("frem {llvm_ty} {l}, {r}"),
        (BinOp::Eq, Ty::I64 | Ty::Byte) => format!("icmp eq {llvm_ty} {l}, {r}"),
        (BinOp::Ne, Ty::I64 | Ty::Byte) => format!("icmp ne {llvm_ty} {l}, {r}"),
        (BinOp::Lt, Ty::I64 | Ty::Byte) => format!("icmp slt {llvm_ty} {l}, {r}"),
        (BinOp::Le, Ty::I64 | Ty::Byte) => format!("icmp sle {llvm_ty} {l}, {r}"),
        (BinOp::Gt, Ty::I64 | Ty::Byte) => format!("icmp sgt {llvm_ty} {l}, {r}"),
        (BinOp::Ge, Ty::I64 | Ty::Byte) => format!("icmp sge {llvm_ty} {l}, {r}"),
        (BinOp::Eq, Ty::F64) => format!("fcmp oeq {llvm_ty} {l}, {r}"),
        // `une`, not `one`: NaN != anything (itself included) is true.
        (BinOp::Ne, Ty::F64) => format!("fcmp une {llvm_ty} {l}, {r}"),
        (BinOp::Lt, Ty::F64) => format!("fcmp olt {llvm_ty} {l}, {r}"),
        (BinOp::Le, Ty::F64) => format!("fcmp ole {llvm_ty} {l}, {r}"),
        (BinOp::Gt, Ty::F64) => format!("fcmp ogt {llvm_ty} {l}, {r}"),
        (BinOp::Ge, Ty::F64) => format!("fcmp oge {llvm_ty} {l}, {r}"),
        (op, ty) => {
            return Err(LowerError::Unsupported(format!(
                "operator `{op:?}` is not supported for operand type {ty:?}"
            )));
        }
    };
    Ok(instr)
}

/// `UnaryOp::Neg` on `i64` has no dedicated LLVM negate instruction, so it
/// lowers to `sub i64 0, %x`; on `f64` it uses LLVM's dedicated `fneg`.
/// `UnaryOp::Not` lowers to `xor i1 %x, true` (`hir::validate` guarantees
/// `Not`'s operand is always `Ty::Bool`, so no other `(Not, _)` pair is
/// reachable here).
fn unary_instruction(op: UnaryOp, ty: &Ty, v: &str) -> Result<String, LowerError> {
    let llvm_ty = map_ty(ty)?;
    let instr = match (op, ty) {
        (UnaryOp::Neg, Ty::I64) => format!("sub {llvm_ty} 0, {v}"),
        (UnaryOp::Neg, Ty::F64) => format!("fneg {llvm_ty} {v}"),
        (UnaryOp::Not, Ty::Bool) => format!("xor {llvm_ty} {v}, true"),
        (op, ty) => {
            return Err(LowerError::Unsupported(format!(
                "operator `{op:?}` is not supported for operand type {ty:?}"
            )));
        }
    };
    Ok(instr)
}

/// Allocates the next unique numeric ID from a function-local counter.
/// Shared between register names and basic-block labels: they're distinct
/// name strings ("%t.3" vs. "index.ok.3") even when they share a number, so
/// reusing one counter for both is safe and avoids threading two counters
/// through every lowering function.
fn next_id(reg: &mut usize) -> usize {
    let id = *reg;
    *reg += 1;
    id
}

/// Register names are prefixed (`%t.0`, `%t.1`, ...) rather than bare numbers.
/// LLVM's textual IR requires purely numeric unnamed registers (`%0`, `%1`,
/// ...) to be assigned in strict, gap-free order matching every implicit
/// value slot in the function; a letter prefix makes them "named" values
/// instead, which carry no such ordering constraint. Registers share LLVM's
/// namespace with block labels, and user labels are spelled verbatim -- the
/// dot (never part of a HIR identifier) is what makes a clash impossible.
fn next_reg(reg: &mut usize) -> String {
    format!("%t.{}", next_id(reg))
}

/// The byte size of a value of type `ty` when packed into an ADT's raw
/// payload buffer (see `adt_max_variant_size`). Every field is packed
/// sequentially with no alignment padding -- reads/writes into the buffer
/// always use `align 1` (see `lower_adt_lit`/`lower_adt_field`), so
/// there's no correctness reason to align, and packing tightly keeps the
/// buffer size minimal. `Ty::Adt(name)` recurses into that ADT's own total
/// size (tag + its own max variant) -- safe from infinite recursion
/// because `hir::validate`'s self-reference check already rejects any
/// unboxed cycle before lowering ever runs.
fn ty_byte_size(ty: &Ty, adt_defs: &HashMap<String, AdtDef>) -> Result<u32, LowerError> {
    match ty {
        Ty::I64 | Ty::F64 | Ty::Str | Ty::Box(_) | Ty::Owned(_) | Ty::Ptr => Ok(8),
        Ty::Bool | Ty::Byte => Ok(1),
        Ty::Unit => Ok(0),
        Ty::Array { elem, len } => checked_layout_mul(
            *len,
            ty_byte_size(elem, adt_defs)?,
            "sizing an array payload",
        ),
        Ty::Adt(name) => adt_total_size(name, adt_defs),
    }
}

fn checked_layout_add(lhs: u32, rhs: u32, context: &str) -> Result<u32, LowerError> {
    lhs.checked_add(rhs).ok_or_else(|| {
        LowerError::LayoutOverflow(format!("{context}: {lhs} + {rhs} exceeds u32 byte size"))
    })
}

fn checked_layout_mul(lhs: u32, rhs: u32, context: &str) -> Result<u32, LowerError> {
    lhs.checked_mul(rhs).ok_or_else(|| {
        LowerError::LayoutOverflow(format!("{context}: {lhs} * {rhs} exceeds u32 byte size"))
    })
}

/// `name`'s own total emitted size: the `i32` tag plus its largest variant,
/// rounded up to whole `i32` words -- exactly LLVM's size for the emitted
/// type, and so the stride of an array of these. Anything smaller would let
/// such an array overrun the buffer sized for it.
fn adt_total_size(name: &str, adt_defs: &HashMap<String, AdtDef>) -> Result<u32, LowerError> {
    let def = adt_defs.get(name).ok_or_else(|| {
        LowerError::Unsupported(format!("ADT `{name}` not found during lowering"))
    })?;
    let context = format!("sizing ADT `{name}`");
    checked_layout_add(4, adt_max_variant_size(def, adt_defs)?, &context)?
        .checked_next_multiple_of(4)
        .ok_or(LowerError::LayoutOverflow(context))
}

/// The byte size of `def`'s largest variant, before `adt_total_size` rounds
/// it up to whole words.
fn adt_max_variant_size(
    def: &AdtDef,
    adt_defs: &HashMap<String, AdtDef>,
) -> Result<u32, LowerError> {
    def.variants
        .iter()
        .map(|variant| {
            variant.fields.iter().try_fold(0u32, |acc, field| {
                checked_layout_add(
                    acc,
                    ty_byte_size(&field.ty, adt_defs)?,
                    &format!("sizing variant `{}`", variant.name),
                )
            })
        })
        .try_fold(0u32, |max, size| Ok(max.max(size?)))
}

/// Byte offset of `field_name` within `variant`'s fields, packed
/// sequentially in declaration order (the same order used for GEP-like
/// byte offsets on both the write side, `lower_adt_lit`, and the read
/// side, `lower_adt_field` -- the literal's own field order in the HIR
/// need not match, since `hir::validate` only requires each declared
/// field to appear exactly once).
fn adt_field_byte_offset(
    variant: &crate::hir::VariantDef,
    field_name: &str,
    adt_defs: &HashMap<String, AdtDef>,
) -> Result<u32, LowerError> {
    let mut offset = 0u32;
    for field in &variant.fields {
        if field.name == field_name {
            return Ok(offset);
        }
        offset = checked_layout_add(
            offset,
            ty_byte_size(&field.ty, adt_defs)?,
            &format!("computing offset in variant `{}`", variant.name),
        )?;
    }
    Err(LowerError::Unsupported(format!(
        "variant `{}` has no field `{field_name}` during lowering",
        variant.name
    )))
}

/// Maps a `Ty` to its LLVM type. `Ty::Array { elem, len }` maps to LLVM's
/// own fixed-size array type, `[len x elem]`, recursively -- no allocator
/// involved, since it's a plain aggregate type like any struct/array in
/// LLVM.
fn map_ty(ty: &Ty) -> Result<String, LowerError> {
    match ty {
        Ty::I64 => Ok("i64".to_string()),
        Ty::F64 => Ok("double".to_string()),
        Ty::Bool => Ok("i1".to_string()),
        Ty::Byte => Ok("i8".to_string()),
        Ty::Str => Ok("ptr".to_string()),
        Ty::Unit => Ok("void".to_string()),
        Ty::Array { elem, len } => Ok(format!("[{len} x {}]", map_ty(elem)?)),
        // The named type itself isn't emitted until Task 30 lands real ADT
        // lowering; this is a forward reference to what that task will
        // declare (`%adt.<Name> = type { i32, [N x i32] }`).
        Ty::Adt(name) => Ok(format!("%adt.{name}")),
        Ty::Box(_) | Ty::Owned(_) | Ty::Ptr => Ok("ptr".to_string()),
    }
}

/// Format an `f64` as an LLVM floating-point constant. LLVM requires a
/// decimal point and at least one fractional digit for double literals.
fn format_f64_literal(value: f64) -> String {
    if value.fract() == 0.0 && value.is_finite() {
        format!("{value:.1}")
    } else {
        format!("{value}")
    }
}

/// Escape a Rust string for use inside an LLVM `c"..."` constant literal.
/// Returns the escaped content and the total byte length including the
/// appended null terminator (the value LLVM's `[N x i8]` array size needs).
fn escape_llvm_string(value: &str) -> (String, usize) {
    let mut escaped = String::new();
    let mut len = 0usize;
    for byte in value.as_bytes() {
        len += 1;
        match *byte {
            b'\\' => escaped.push_str("\\5C"),
            b'"' => escaped.push_str("\\22"),
            0x20..=0x7e => escaped.push(*byte as char),
            other => escaped.push_str(&format!("\\{other:02X}")),
        }
    }
    escaped.push_str("\\00");
    len += 1;
    (escaped, len)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hir;

    fn fixture_module(name: &str) -> Module {
        let json = std::fs::read_to_string(format!("tests/fixtures/{name}"))
            .expect("fixture should exist");
        hir::parse_module(&json).expect("fixture should validate")
    }

    #[test]
    fn lowering_the_same_module_twice_is_byte_identical() {
        let module = fixture_module("hello_world.nir");
        let first = lower_module(&module).expect("should lower");
        let second = lower_module(&module).expect("should lower");
        assert_eq!(first, second);
    }

    #[test]
    fn lowered_ir_contains_the_expected_print_call() {
        // `print` is no longer a compiler intrinsic (SPEC.md "Native
        // Primitives, Part 4a") -- `hello_world.nir` now `imports` it and
        // calls it like any other function, routed through the generic
        // `call void @print(...)` path, not a hardcoded `printf` call.
        let module = fixture_module("hello_world.nir");
        let ir = lower_module(&module).expect("should lower");

        assert!(ir.contains("define i32 @main()"));
        assert!(ir.contains("call void @print(ptr @.str.0)"));
        assert!(ir.contains("Hello, world!"));
        assert!(ir.contains("trunc i64 0 to i32"));
        assert!(ir.contains("ret i32 %t.0"));
    }

    #[test]
    fn lowered_ir_contains_a_void_call_statement_with_no_destination_register() {
        let module = fixture_module("void_call_app.nir");
        let ir = lower_module(&module).expect("should lower");

        assert!(ir.contains("  call void @log(ptr @.str.0)"));
        assert!(!ir.contains("= call void @log"));
    }

    #[test]
    fn dealloc_on_a_raw_ptr_calls_free_directly_with_no_header_word_check() {
        let module = fixture_module("dealloc_raw_ptr.nir");
        let ir = lower_module(&module).expect("should lower");

        assert!(ir.contains("declare void @free(ptr)"));
        assert!(ir.contains("call void @free("));
        // No liveness check emitted for this call site -- a raw `ptr` was
        // never given a header word to check. Contrast with the `box`/
        // `owned` path (see the header-check test below), which always
        // loads the header before deciding whether to trap.
        assert!(!ir.contains("call void @abort()"));
        assert!(!ir.contains("store volatile i64 0, ptr"));
    }

    #[test]
    fn dealloc_on_a_box_still_gets_the_checked_header_word_path() {
        // Unaffected by Task 75's widening -- box_free_then_unbox_traps.nir
        // frees a `box`-typed pointer, which must still go through the
        // liveness check (load the header, compare against the live
        // sentinel, trap via abort() if it doesn't match).
        let module = fixture_module("box_free_then_unbox_traps.nir");
        let ir = lower_module(&module).expect("should lower");

        assert!(ir.contains("declare void @free(ptr)"));
        assert!(ir.contains("call void @abort()"));
        assert!(ir.contains("store volatile i64 0, ptr"));
    }

    #[test]
    fn load_and_store_lower_correctly_for_every_representable_type() {
        let module = fixture_module("load_store_all_types.nir");
        let ir = lower_module(&module).expect("should lower");

        // `align 1` on every load/store -- a runtime-computed byte offset
        // has no alignment guarantee.
        assert!(ir.contains("store i64 42, ptr %t.3, align 1"));
        assert!(ir.contains("load i64, ptr %t.5, align 1"));
        assert!(ir.contains("store double 3.5, ptr %t.3, align 1"));
        assert!(ir.contains("load double, ptr %t.5, align 1"));
        assert!(ir.contains("store i1 1, ptr %t.3, align 1"));
        assert!(ir.contains("load i1, ptr %t.5, align 1"));
        assert!(ir.contains("store ptr @.str.0, ptr %t.3, align 1"));
        // Array and ADT literals are copied to the address, not stored as
        // first-class aggregates.
        assert!(ir.contains("call void @llvm.memmove.p0.p0.i64(ptr %t.3, ptr @.arr.0, i64 16,"));
        assert!(ir.contains("call void @llvm.memmove.p0.p0.i64(ptr %t.3, ptr %t."));
        assert!(ir.contains("load [2 x i64]"));
        assert!(ir.contains("load %adt.Pair"));
        // A ptr-typed store/load (the `test_ptr` function storing one
        // alloc'd pointer into another) uses the same `ptr` LLVM type as
        // every other pointer operation in this file -- distinguishing it
        // requires the `align 1` it carries, already asserted above via
        // the other cases; here just confirm it's present at all.
        assert!(ir.matches("ptr @malloc(i64 8)").count() >= 2);
    }

    #[test]
    fn cast_lowers_correctly_for_all_six_supported_pairs() {
        let module = fixture_module("cast_all_pairs.nir");
        let ir = lower_module(&module).expect("should lower");

        assert!(ir.contains("sitofp i64 7 to double"));
        assert!(ir.contains("call i64 @llvm.fptosi.sat.i64.f64(double 7.9)"));
        assert!(ir.contains("trunc i64 65 to i8"));
        assert!(ir.contains("sext i8") && ir.contains("to i64"));
        assert!(ir.contains("call i8 @llvm.fptosi.sat.i8.f64(double 9.0)"));
        assert!(ir.contains("sitofp i8") && ir.contains("to double"));
    }

    #[test]
    fn cast_between_ptr_and_str_emits_no_conversion_instruction() {
        let module = fixture_module("cast_ptr_str.nir");
        let ir = lower_module(&module).expect("should lower");

        // Ptr<->Str is a zero-cost bitcast (both are LLVM `ptr`) -- no
        // sitofp/fptosi/sext/bitcast instruction should appear anywhere
        // in this fixture's IR (note: `main`'s own i64->i32 exit-code
        // convention legitimately emits a `trunc`, unrelated to Cast --
        // not asserted against here).
        assert!(!ir.contains("sitofp"));
        assert!(!ir.contains("fptosi"));
        assert!(!ir.contains("sext"));
        assert!(!ir.contains("bitcast"));
        // The malloc'd pointer is stored/loaded/stored again across the
        // p -> s -> q chain with no instruction in between other than
        // the ordinary load/store `let` already does for every type.
        assert!(ir.contains("call ptr @malloc(i64 8)"));
    }

    #[test]
    fn alloc_lowers_to_a_bare_malloc_call_with_no_header_word() {
        let module = fixture_module("alloc_basic.nir");
        let ir = lower_module(&module).expect("should lower");

        assert!(ir.contains("declare ptr @malloc(i64)"));
        assert!(ir.contains("call ptr @malloc(i64 8)"));
        // Contrast with `box`: no `store i64 1, ptr ...` liveness sentinel
        // anywhere -- raw `alloc` writes no header at all.
        assert!(!ir.contains("store i64 1"));
    }

    #[test]
    fn lowered_ir_writes_a_live_header_before_a_box_allocation_and_checks_it_before_freeing() {
        let module = fixture_module("box_free_then_unbox_traps.nir");
        let ir = lower_module(&module).expect("should lower");

        assert!(ir.contains("declare void @free(ptr)"));
        // Box: malloc(size + header), write the live sentinel, then offset
        // past it for the returned pointer.
        assert!(ir.contains("call ptr @malloc(i64 16)"));
        assert!(ir.contains("store i64 1, ptr"));
        assert!(
            ir.contains("getelementptr i8, ptr %t."),
            "expected an offset-past-header getelementptr"
        );
        // free: liveness check (getelementptr -8, load, icmp, trap), then
        // poison the header and call the real libc free.
        assert!(ir.contains("getelementptr i8, ptr %t.") && ir.contains("i64 -8"));
        assert!(ir.contains("icmp eq i64"));
        assert!(ir.contains("call void @abort()"));
        assert!(ir.contains("store volatile i64 0, ptr"));
        assert!(ir.contains("call void @free(ptr"));
    }

    #[test]
    fn an_exported_name_colliding_with_a_called_symbol_is_a_clear_error() {
        // An exported `labs` wrapping the extern `labs` would call itself.
        let wrapper = r#"{"name":"m","exports":["labs"],"imports":[],"functions":[
            {"name":"labs","params":[{"name":"x","ty":"i64"}],"ret_ty":"i64","body":[
                {"kind":"return","value":{"kind":"extern","symbol":"labs",
                 "args":[{"kind":"var","name":"x","ty":"i64"}],"param_tys":["i64"],"ty":"i64"}}]}]}"#;
        // An exported `free` would be what `dealloc` calls.
        let free = r#"{"name":"m","exports":["free"],"imports":[],"functions":[
            {"name":"free","params":[{"name":"p","ty":"ptr"}],"ret_ty":"unit","body":[
                {"kind":"expr","expr":{"kind":"call","callee":"dealloc",
                 "args":[{"kind":"var","name":"p","ty":"ptr"}],"ty":"unit"}},
                {"kind":"return"}]}]}"#;
        for (json, symbol) in [(wrapper, "`labs`"), (free, "`free`")] {
            let err = lower_module(&crate::hir::parse_module(json).unwrap()).unwrap_err();
            assert!(matches!(err, LowerError::SymbolClash(_)), "{err}");
            assert!(err.to_string().contains(symbol), "{err}");
        }
    }

    #[test]
    fn a_runtime_function_is_declared_only_when_the_module_calls_it() {
        let ir = lower_module(&fixture_module("hello_world.nir")).unwrap();
        for (_, declaration) in RUNTIME_DECLS {
            assert!(!ir.contains(declaration), "{declaration}");
        }
        let ir = lower_module(&fixture_module("concat_stored_in_a_let.nir")).unwrap();
        for symbol in ["malloc", "strlen", MEMCPY] {
            let declared = RUNTIME_DECLS
                .iter()
                .any(|(s, d)| *s == symbol && ir.contains(d));
            assert!(declared, "{symbol}");
        }
        assert!(!ir.contains("@free"));
    }

    #[test]
    fn no_free_declaration_when_the_module_never_calls_dealloc() {
        let module = fixture_module("linked_list.nir");
        let ir = lower_module(&module).expect("should lower");

        assert!(!ir.contains("@free"));
    }

    #[test]
    fn lowered_ir_declares_and_calls_each_distinct_extern_symbol_exactly_once() {
        let module = fixture_module("extern_math.nir");
        let ir = lower_module(&module).expect("should lower");

        assert_eq!(ir.matches("declare double @sqrt(double)").count(), 1);
        assert_eq!(ir.matches("declare i64 @labs(i64)").count(), 1);
        assert!(ir.contains("= call double @sqrt(double 16.0"));
        assert!(ir.contains("= call i64 @labs(i64 -7)"));
    }

    #[test]
    fn extern_variadic_call_lowers_to_the_fixed_prefix_plus_ellipsis_shape() {
        // SPEC.md "Native Primitives, Part 1b": the empirically-verified
        // correct shape -- fixed-prototype-prefix + trailing `...`, both
        // in the `declare` and at the `call` site. A non-variadic or
        // fully-variadic zero-fixed-param declare/call both silently
        // corrupt or crash (see SPEC.md for the confirming `.ll` runs).
        let module = fixture_module("extern_variadic_snprintf.nir");
        let ir = lower_module(&module).expect("should lower");

        assert!(ir.contains("declare i64 @snprintf(ptr, i64, ptr, ...)"));
        assert!(ir.contains("call i64 (ptr, i64, ptr, ...) @snprintf("));
        assert!(ir.contains("double 3.14159"));
    }

    #[test]
    fn extern_call_returning_bool_lowers_correctly() {
        let module = Module {
            doc: String::new(),
            name: "m".to_string(),
            exports: vec![],
            imports: vec![],
            adts: vec![],
            functions: vec![Function {
                doc: String::new(),
                name: "main".to_string(),
                params: vec![],
                ret_ty: Ty::I64,
                body: vec![
                    Stmt::Let {
                        name: "flag".to_string(),
                        ty: Ty::Bool,
                        value: Expr::Extern {
                            symbol: "is_ready".to_string(),
                            args: vec![],
                            param_tys: vec![],
                            variadic_args: vec![],
                            ty: Ty::Bool,
                        },
                    },
                    Stmt::Return {
                        value: Some(Expr::IntLit {
                            value: 0,
                            ty: Ty::I64,
                        }),
                    },
                ],
            }],
        };
        let ir = lower_module(&module).expect("should lower");

        assert!(ir.contains("declare i1 @is_ready()"));
        assert!(ir.contains("= call i1 @is_ready()"));
    }

    #[test]
    fn extern_call_with_a_str_argument_and_return_lowers_correctly() {
        let module = Module {
            doc: String::new(),
            name: "m".to_string(),
            exports: vec![],
            imports: vec![],
            adts: vec![],
            functions: vec![Function {
                doc: String::new(),
                name: "main".to_string(),
                params: vec![],
                ret_ty: Ty::I64,
                body: vec![
                    Stmt::Let {
                        name: "upper".to_string(),
                        ty: Ty::Str,
                        value: Expr::Extern {
                            symbol: "shout".to_string(),
                            args: vec![Expr::StrLit {
                                value: "hi".to_string(),
                                ty: Ty::Str,
                            }],
                            param_tys: vec![Ty::Str],
                            variadic_args: vec![],
                            ty: Ty::Str,
                        },
                    },
                    Stmt::Return {
                        value: Some(Expr::IntLit {
                            value: 0,
                            ty: Ty::I64,
                        }),
                    },
                ],
            }],
        };
        let ir = lower_module(&module).expect("should lower");

        assert!(ir.contains("declare ptr @shout(ptr)"));
        assert!(ir.contains("= call ptr @shout(ptr"));
    }

    #[test]
    fn extern_call_returning_unit_as_a_sub_expression_is_rejected_not_mis_lowered() {
        let module = Module {
            doc: String::new(),
            name: "m".to_string(),
            exports: vec![],
            imports: vec![],
            adts: vec![],
            functions: vec![Function {
                doc: String::new(),
                name: "helper".to_string(),
                params: vec![],
                ret_ty: Ty::I64,
                body: vec![
                    Stmt::Let {
                        name: "discard".to_string(),
                        ty: Ty::Unit,
                        value: Expr::Extern {
                            symbol: "log_it".to_string(),
                            args: vec![],
                            param_tys: vec![],
                            variadic_args: vec![],
                            ty: Ty::Unit,
                        },
                    },
                    Stmt::Return {
                        value: Some(Expr::IntLit {
                            value: 0,
                            ty: Ty::I64,
                        }),
                    },
                ],
            }],
        };

        let err = lower_module(&module)
            .expect_err("a unit-returning extern used as a sub-expression should be rejected");
        assert!(matches!(err, LowerError::Unsupported(_)));
        assert!(err.to_string().contains("log_it"));
    }

    #[test]
    fn calling_the_same_extern_symbol_twice_emits_only_one_declare() {
        let call = |arg: i64| Expr::Extern {
            symbol: "labs".to_string(),
            args: vec![Expr::IntLit {
                value: arg,
                ty: Ty::I64,
            }],
            param_tys: vec![Ty::I64],
            variadic_args: vec![],
            ty: Ty::I64,
        };
        let module = Module {
            doc: String::new(),
            name: "m".to_string(),
            exports: vec![],
            imports: vec![],
            adts: vec![],
            functions: vec![Function {
                doc: String::new(),
                name: "main".to_string(),
                params: vec![],
                ret_ty: Ty::I64,
                body: vec![
                    Stmt::Let {
                        name: "a".to_string(),
                        ty: Ty::I64,
                        value: call(-1),
                    },
                    Stmt::Let {
                        name: "b".to_string(),
                        ty: Ty::I64,
                        value: call(-2),
                    },
                    Stmt::Return {
                        value: Some(Expr::Var {
                            name: "a".to_string(),
                            ty: Ty::I64,
                        }),
                    },
                ],
            }],
        };
        let ir = lower_module(&module).expect("should lower");

        assert_eq!(ir.matches("declare i64 @labs(i64)").count(), 1);
        assert_eq!(ir.matches("call i64 @labs(i64").count(), 2);
    }

    #[test]
    fn calling_the_same_extern_symbol_with_two_different_signatures_is_a_lower_error() {
        let module = Module {
            doc: String::new(),
            name: "m".to_string(),
            exports: vec![],
            imports: vec![],
            adts: vec![],
            functions: vec![Function {
                doc: String::new(),
                name: "main".to_string(),
                params: vec![],
                ret_ty: Ty::I64,
                body: vec![
                    Stmt::Let {
                        name: "a".to_string(),
                        ty: Ty::I64,
                        value: Expr::Extern {
                            symbol: "same_name".to_string(),
                            args: vec![Expr::IntLit {
                                value: 1,
                                ty: Ty::I64,
                            }],
                            param_tys: vec![Ty::I64],
                            variadic_args: vec![],
                            ty: Ty::I64,
                        },
                    },
                    Stmt::Let {
                        name: "b".to_string(),
                        ty: Ty::F64,
                        value: Expr::Extern {
                            symbol: "same_name".to_string(),
                            args: vec![Expr::FloatLit {
                                value: 1.0,
                                ty: Ty::F64,
                            }],
                            param_tys: vec![Ty::F64],
                            variadic_args: vec![],
                            ty: Ty::F64,
                        },
                    },
                    Stmt::Return {
                        value: Some(Expr::Var {
                            name: "a".to_string(),
                            ty: Ty::I64,
                        }),
                    },
                ],
            }],
        };

        let err = lower_module(&module)
            .expect_err("conflicting signatures for one symbol should be a lower error");
        assert!(matches!(err, LowerError::Unsupported(_)));
        assert!(err.to_string().contains("same_name"));
    }

    #[test]
    fn calling_the_same_extern_symbol_once_variadic_and_once_not_is_a_lower_error() {
        let module = Module {
            doc: String::new(),
            name: "m".to_string(),
            exports: vec![],
            imports: vec![],
            adts: vec![],
            functions: vec![Function {
                doc: String::new(),
                name: "main".to_string(),
                params: vec![],
                ret_ty: Ty::I64,
                body: vec![
                    Stmt::Let {
                        name: "a".to_string(),
                        ty: Ty::I64,
                        value: Expr::Extern {
                            symbol: "same_name".to_string(),
                            args: vec![Expr::IntLit {
                                value: 1,
                                ty: Ty::I64,
                            }],
                            param_tys: vec![Ty::I64],
                            variadic_args: vec![],
                            ty: Ty::I64,
                        },
                    },
                    Stmt::Let {
                        name: "b".to_string(),
                        ty: Ty::I64,
                        value: Expr::Extern {
                            symbol: "same_name".to_string(),
                            args: vec![Expr::IntLit {
                                value: 1,
                                ty: Ty::I64,
                            }],
                            param_tys: vec![Ty::I64],
                            variadic_args: vec![Expr::FloatLit {
                                value: 2.0,
                                ty: Ty::F64,
                            }],
                            ty: Ty::I64,
                        },
                    },
                    Stmt::Return {
                        value: Some(Expr::Var {
                            name: "a".to_string(),
                            ty: Ty::I64,
                        }),
                    },
                ],
            }],
        };

        let err = lower_module(&module).expect_err(
            "calling the same symbol once variadic and once not should be a lower error",
        );
        assert!(matches!(err, LowerError::Unsupported(_)));
        assert!(err.to_string().contains("same_name"));
    }

    #[test]
    fn lowered_ir_uses_a_flag_per_defer_checked_before_each_return() {
        let module = fixture_module("defer_multiple_run_in_lifo_order.nir");
        let ir = lower_module(&module).expect("should lower");

        // One alloca'd i1 flag per defer, initialized false.
        assert_eq!(ir.matches("= alloca i1").count(), 3);
        assert_eq!(ir.matches("store i1 0, ptr").count(), 3);
        // Each `Stmt::Defer` sets its own flag true when reached.
        assert_eq!(ir.matches("store i1 1, ptr").count(), 3);
        // The single `return` checks all three flags.
        assert_eq!(ir.matches("= load i1, ptr").count(), 3);
        assert!(ir.contains("defer.run."));
        assert!(ir.contains("defer.skip."));
    }

    #[test]
    fn unsupported_return_shape_is_rejected_not_panicked() {
        let module = Module {
            doc: String::new(),
            name: "bad".to_string(),
            exports: vec![],
            imports: vec![],
            adts: vec![],
            functions: vec![Function {
                doc: String::new(),
                name: "main".to_string(),
                params: vec![],
                ret_ty: Ty::I64,
                body: vec![Stmt::Return {
                    value: Some(Expr::FloatLit {
                        value: 1.0,
                        ty: Ty::F64,
                    }),
                }],
            }],
        };

        let err = lower_module(&module).expect_err("float return should be unsupported");
        assert!(matches!(err, LowerError::Unsupported(_)));
    }

    // The struct-lowering tests that used to live here (`%struct.Point =
    // type { i64, i64 }` etc.) are gone, not just disabled: `structs.json`
    // now contains AdtLit/AdtField nodes (Task 29), and real ADT lowering
    // -- a different `%adt.Name` tag+buffer layout, not a plain field
    // struct -- is Task 30's job. Their assertions couldn't survive
    // unchanged either way; see the `adt_shapes`/`structs` tests below and
    // in `tests/e2e_backend.rs` for the replacements.

    #[test]
    fn adt_shapes_fixture_lowers_via_tagged_union_type_and_byte_offset_geps() {
        let module = fixture_module("adt_shapes.nir");
        let ir = lower_module(&module).expect("should lower");

        // Circle{radius:f64} = 8 bytes, Rectangle{width,height:f64} = 16
        // bytes -- the emitted type's payload buffer is sized to the
        // larger variant.
        assert!(ir.contains("%adt.Shape = type { i32, [4 x i32] }"));
        assert!(ir.contains("alloca %adt.Shape"));
        // The tag is field 0; the payload buffer is field 1.
        assert!(ir.contains("getelementptr %adt.Shape, ptr"));
        // Field writes/reads into the payload go through a raw i8 GEP with
        // no natural alignment guaranteed, so they're always align 1.
        assert!(ir.contains("getelementptr i8, ptr"));
        assert!(ir.contains("align 1"));
        // adt_tag widens the stored i32 tag to the HIR's i64, while every
        // adt_field checks the stored tag before reading the payload.
        assert!(ir.contains("sext i32"));
        assert!(ir.contains("icmp eq i32"));
        assert!(ir.contains("adt_field.ok."));
        assert!(ir.contains("adt_field.trap."));
        // No longer asserting "no malloc anywhere in the IR" -- the fixture
        // prints a computed f64 area via `to_str`, which legitimately
        // mallocs a formatting buffer now (Task 63's real materialization);
        // that's unrelated noise for what this test actually proves (the
        // ADT/struct tagged-union layout itself never allocates -- stack
        // `alloca` + byte-offset GEPs only, see the assertions above).
    }

    #[test]
    fn structs_fixture_lowers_single_variant_adts_via_the_same_tagged_union_scheme() {
        let module = fixture_module("structs.nir");
        let ir = lower_module(&module).expect("should lower");

        assert!(ir.contains("%adt.Point = type { i32, [4 x i32] }"));
        // Line's fields: start (Point, 4-byte tag + 16-byte payload = 20)
        // + end (Point, 20) + weights ([2 x i64], 16) = 56 bytes.
        assert!(ir.contains("%adt.Line = type { i32, [14 x i32] }"));
        // See `adt_shapes_fixture_...`'s comment above -- `to_str`'s own
        // malloc is expected now, not evidence the struct layout allocates.
    }

    #[test]
    fn lowering_the_adt_shapes_fixture_twice_is_byte_identical() {
        let module = fixture_module("adt_shapes.nir");
        let first = lower_module(&module).expect("should lower");
        let second = lower_module(&module).expect("should lower");
        assert_eq!(first, second);
    }

    #[test]
    fn linked_list_fixture_lowers_box_via_malloc_and_unbox_via_load_no_free() {
        let module = fixture_module("linked_list.nir");
        let ir = lower_module(&module).expect("should lower");

        assert!(ir.contains("declare ptr @malloc(i64)"));
        // Three `box` expressions in the fixture (nil -> l3.tail, l3 ->
        // l2.tail, l2 -> list.tail) -- exactly one `call ptr @malloc`
        // each, no more than that. `to_str` is no longer a compiler
        // intrinsic (SPEC.md "Native Primitives, Part 4b") -- the
        // fixture's `int_to_str` call is an external, unresolved-in-
        // this-module-alone call, contributing no `malloc` here.
        assert_eq!(ir.matches("call ptr @malloc(i64").count(), 3);
        // `unbox` is a plain load through the box pointer -- no bitcast
        // needed (opaque pointers), no allocation.
        assert!(ir.contains("= load %adt.List, ptr"));
        assert!(!ir.contains("free"));
    }

    #[test]
    fn lowering_the_linked_list_fixture_twice_is_byte_identical() {
        let module = fixture_module("linked_list.nir");
        let first = lower_module(&module).expect("should lower");
        let second = lower_module(&module).expect("should lower");
        assert_eq!(first, second);
    }

    #[test]
    fn goto_loop_fixture_lowers_label_jump_cond_jump_to_llvm_basic_blocks() {
        let module = fixture_module("goto_loop.nir");
        let ir = lower_module(&module).expect("should lower");

        assert!(ir.contains("loop_head:"));
        assert!(ir.contains("loop_body:"));
        assert!(ir.contains("loop_end:"));
        // The cond_jump branches directly into loop_body/loop_end -- no
        // separate unconditional jump into either is ever emitted.
        assert!(ir.contains(", label %loop_body, label %loop_end"));
        // The loop's back-edge is an explicit unconditional jump.
        assert!(ir.contains("br label %loop_head"));
    }

    #[test]
    fn lowering_a_goto_loop_fixture_twice_is_byte_identical() {
        let module = fixture_module("goto_loop.nir");
        let first = lower_module(&module).expect("should lower");
        let second = lower_module(&module).expect("should lower");
        assert_eq!(first, second);
    }

    #[test]
    fn arithmetic_fixture_lowers_deterministically() {
        let module = fixture_module("arithmetic.nir");
        let ir = lower_module(&module).expect("should lower");
        assert!(ir.contains("add i64"));
        assert!(ir.contains("mul i64"));
        assert!(ir.contains("alloca i64"));
        // `print` and `to_str` are no longer compiler intrinsics -- the
        // fixture `int_to_str`s its computed value before printing it,
        // an ordinary imported-function call (SPEC.md "Native
        // Primitives, Part 4b"), not a direct `printf(@.fmt.i64, ...)`
        // call or a compiler-hardcoded `snprintf`.
        assert!(ir.contains("call ptr @int_to_str(i64"));
    }

    #[test]
    fn fizzbuzz_fixture_lowers_to_valid_basic_block_structure() {
        let module = fixture_module("fizzbuzz.nir");
        let ir = lower_module(&module).expect("should lower");

        // The loop's cond/body/end labels and its back-edge.
        assert!(ir.contains("while_0_cond:"));
        assert!(ir.contains("while_0_body:"));
        assert!(ir.contains("while_0_end:"));
        assert!(ir.contains("br label %while_0_cond"));

        // Nested cond_jumps emit their own then/else/end labels.
        assert!(ir.contains("if_1_then:"));
        assert!(ir.contains("if_1_else:"));
        assert!(ir.contains("if_1_end:"));
    }

    #[test]
    fn string_ops_fixture_lowers_concat_and_calls_the_relocated_to_str_functions() {
        // `concat` is not restricted to `print`'s argument and doesn't
        // flatten into a direct `printf` sequence (SPEC.md "Native
        // Primitives, Part 4a") -- this fixture's "Sum: " + int_to_str
        // (sum) + "\n" genuinely materializes a real `str` value via
        // `strlen`/`malloc`/`memcpy` (`lower_concat`). `to_str`
        // itself is no longer a compiler intrinsic (SPEC.md "Native
        // Primitives, Part 4b") -- `int_to_str`/`bool_to_str` are
        // ordinary imported functions now, lowered as plain `call`s (this
        // single-module lowering doesn't resolve them against
        // `lib/std/string.nir`'s real definition -- that's `link.rs`'s
        // job; see `tests/e2e_backend.rs` for the real, linked proof).
        let module = fixture_module("string_ops.nir");
        let ir = lower_module(&module).expect("should lower");

        assert!(ir.contains("Sum: "));
        assert!(ir.contains("call ptr @int_to_str(i64"));
        assert!(ir.contains("call ptr @bool_to_str(i1"));
        assert!(ir.contains("call i64 @strlen(ptr"));
        assert!(ir.contains("call void @llvm.memcpy.p0.p0.i64(ptr"));
        assert!(!ir.contains("@strcpy") && !ir.contains("@strcat"));
        assert!(ir.contains("call ptr @malloc(i64"));

        // Every result reaches `print` as an ordinary call, not a raw
        // `printf`.
        assert_eq!(ir.matches("call void @print(ptr").count(), 3);
    }

    #[test]
    fn concat_frees_only_the_buffers_of_syntactically_nested_concats() {
        let module = fixture_module("concat_temporaries.nir");
        let ir = lower_module(&module).expect("should lower");

        // Four of the fixture's `concat`s have a `concat` operand, one of
        // them on both sides. Variables, literals and call results stay.
        assert_eq!(ir.matches("call void @free(ptr ").count(), 5);
    }

    #[test]
    fn arrays_fixture_lowers_via_getelementptr_and_a_bounds_trap() {
        let module = fixture_module("arrays.nir");
        let ir = lower_module(&module).expect("should lower");

        // An all-literal array is a constant global copied into the slot.
        assert!(ir.contains("private unnamed_addr constant [3 x i64] [i64 "));
        assert!(ir.contains("call void @llvm.memmove.p0.p0.i64("));
        assert!(!ir.contains("insertvalue"));
        assert!(!ir.contains("store [3 x i64]"));

        // Index bounds-checks and GEPs straight into the local's slot: no
        // copy of the array, and no slot besides the `let`'s own.
        assert_eq!(ir.matches("alloca [3 x i64]").count(), 1);
        assert!(!ir.contains("= load [3 x i64]"));
        assert!(ir.contains("icmp sge i64"));
        assert!(ir.contains("icmp slt i64"));
        assert!(ir.contains("index.trap."));
        assert!(ir.contains("call void @abort()"));
        assert!(ir.contains("unreachable"));
        assert!(ir.contains("getelementptr [3 x i64],"));

        // Arrays themselves are stack-only aggregate values -- no
        // allocation there; not asserting "no malloc anywhere in the IR"
        // overall, since the fixture prints an element via `to_str`, which
        // legitimately mallocs its own formatting buffer now (Task 63).
    }

    #[test]
    fn aggregates_are_built_zeroed_and_copied_without_first_class_stores() {
        let module = fixture_module("array_literals.nir");
        let ir = lower_module(&module).expect("should lower");

        assert!(ir.contains("call void @llvm.memset.p0.i64("));
        assert!(!ir.contains("insertvalue"));
        // The one aggregate store left spills `unbox`'s result to index it.
        assert_eq!(ir.matches("store [").count(), 1);
        assert!(!ir.contains("store %adt."));
    }

    #[test]
    fn return_inside_nested_cond_jumps_has_no_instructions_after_a_terminator() {
        let module = fixture_module("return_in_nested_goto.nir");
        let ir = lower_module(&module).expect("should lower");

        // Walk each basic block (a label line up to the next label or the
        // closing brace) and assert its terminator (`ret`/`br`) is the last
        // instruction -- nothing may follow it in the same block.
        let mut in_block = false;
        let mut terminated = false;
        let mut violations = Vec::new();
        for line in ir.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with(';') || trimmed.starts_with('@') {
                continue;
            }
            if trimmed.starts_with("define") || trimmed.starts_with("declare") {
                continue;
            }
            if trimmed == "}" {
                in_block = false;
                continue;
            }
            if trimmed.ends_with(':') {
                in_block = true;
                terminated = false;
                continue;
            }
            if !in_block {
                continue;
            }
            if terminated {
                violations.push(trimmed.to_string());
            }
            if trimmed.starts_with("ret") || trimmed.starts_with("br ") {
                terminated = true;
            }
        }

        assert!(
            violations.is_empty(),
            "instructions found after a block terminator: {violations:?}"
        );
    }

    #[test]
    fn binary_instruction_selects_expected_opcodes() {
        assert_eq!(
            binary_instruction(BinOp::Add, &Ty::I64, "%t.0", "%t.1").unwrap(),
            "add i64 %t.0, %t.1"
        );
        assert_eq!(
            binary_instruction(BinOp::Div, &Ty::I64, "%t.0", "%t.1").unwrap(),
            "sdiv i64 %t.0, %t.1"
        );
        assert_eq!(
            binary_instruction(BinOp::Rem, &Ty::I64, "%t.0", "%t.1").unwrap(),
            "srem i64 %t.0, %t.1"
        );
        assert_eq!(
            binary_instruction(BinOp::Add, &Ty::F64, "%t.0", "%t.1").unwrap(),
            "fadd double %t.0, %t.1"
        );
        assert_eq!(
            binary_instruction(BinOp::Lt, &Ty::I64, "%t.0", "%t.1").unwrap(),
            "icmp slt i64 %t.0, %t.1"
        );
    }

    #[test]
    fn binary_instruction_selects_expected_opcodes_for_byte() {
        assert_eq!(
            binary_instruction(BinOp::Add, &Ty::Byte, "%t.0", "%t.1").unwrap(),
            "add i8 %t.0, %t.1"
        );
        assert_eq!(
            binary_instruction(BinOp::Div, &Ty::Byte, "%t.0", "%t.1").unwrap(),
            "sdiv i8 %t.0, %t.1"
        );
        assert_eq!(
            binary_instruction(BinOp::Lt, &Ty::Byte, "%t.0", "%t.1").unwrap(),
            "icmp slt i8 %t.0, %t.1"
        );
    }

    #[test]
    fn unary_instruction_selects_expected_opcodes() {
        assert_eq!(
            unary_instruction(UnaryOp::Neg, &Ty::I64, "%t.0").unwrap(),
            "sub i64 0, %t.0"
        );
        assert_eq!(
            unary_instruction(UnaryOp::Neg, &Ty::F64, "%t.0").unwrap(),
            "fneg double %t.0"
        );
        assert_eq!(
            unary_instruction(UnaryOp::Not, &Ty::Bool, "%t.0").unwrap(),
            "xor i1 %t.0, true"
        );
    }

    #[test]
    fn aggregate_layout_arithmetic_reports_overflow_instead_of_wrapping() {
        let add_err = checked_layout_add(u32::MAX, 1, "test aggregate")
            .expect_err("adding beyond u32 must fail");
        assert!(matches!(add_err, LowerError::LayoutOverflow(_)));
        assert!(add_err.to_string().contains("test aggregate"));

        let mul_err = ty_byte_size(
            &Ty::Array {
                elem: Box::new(Ty::I64),
                len: u32::MAX,
            },
            &HashMap::new(),
        )
        .expect_err("sizing an oversized array payload must fail");
        assert!(matches!(mul_err, LowerError::LayoutOverflow(_)));
        assert!(mul_err.to_string().contains("array payload"));
    }

    #[test]
    fn unsupported_operator_type_combination_is_rejected() {
        let err = binary_instruction(BinOp::And, &Ty::I64, "%t.0", "%t.1")
            .expect_err("`and` on i64 should be unsupported");
        assert!(matches!(err, LowerError::Unsupported(_)));
    }

    #[test]
    fn unsupported_unary_operator_type_combination_is_rejected() {
        let err = unary_instruction(UnaryOp::Neg, &Ty::Bool, "%t.0")
            .expect_err("`neg` on bool should be unsupported");
        assert!(matches!(err, LowerError::Unsupported(_)));
    }
}
