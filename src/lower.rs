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

use std::collections::HashMap;

use thiserror::Error;

use crate::hir::{
    AdtDef, BinOp, DEALLOC_INTRINSIC, Expr, Function, Module, Stmt, TO_STR_INTRINSIC, Ty, UnaryOp,
};

/// Errors produced while lowering HIR to LLVM IR text.
#[derive(Debug, Error)]
pub enum LowerError {
    #[error("lowering not yet implemented: {0}")]
    Unsupported(String),
    #[error("aggregate layout overflow while {0}")]
    LayoutOverflow(String),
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
        function_sigs,
        adt_defs,
        extern_decls: Vec::new(),
    };
    let mut function_bodies = String::new();

    for function in &module.functions {
        let is_exported = module.exports.iter().any(|name| name == &function.name);
        function_bodies.push_str(&lower_function(function, is_exported, &mut ctx)?);
        function_bodies.push('\n');
    }

    let mut out = String::new();
    out.push_str(&format!("; ModuleID = '{}'\n", module.name));

    // One named LLVM type per `AdtDef`: a tagged union, `{ i32, [N x i8] }`
    // -- a discriminant tag plus a raw byte buffer sized to the largest
    // variant. LLVM has no native union type, so variant fields are
    // written/read via `getelementptr i8` byte offsets into the buffer
    // (see `lower_adt_lit`/`lower_adt_field`) rather than named struct
    // fields -- every variant of one `AdtDef` shares the same buffer,
    // reinterpreted per read/write. Emitted up front, like the old
    // `%struct.Name` types were, so later uses can reference them by name
    // regardless of textual order.
    for def in &module.adts {
        let max_size = adt_max_variant_size(def, &ctx.adt_defs)?;
        out.push_str(&format!(
            "%adt.{} = type {{ i32, [{max_size} x i8] }}\n",
            def.name
        ));
    }

    // Format strings backing the `print` intrinsic: printf("%s"/"%lld"/"%f", v)
    // rather than printf(v) directly, so a literal containing '%' can never
    // be misinterpreted as a format specifier.
    for (global, spec) in [(".fmt.s", "%s"), (".fmt.i64", "%lld"), (".fmt.f64", "%f")] {
        let (escaped, len) = escape_llvm_string(spec);
        out.push_str(&format!(
            "@{global} = private unnamed_addr constant [{len} x i8] c\"{escaped}\"\n"
        ));
    }

    for (name, escaped, len) in &ctx.string_constants {
        out.push_str(&format!(
            "@{name} = private unnamed_addr constant [{len} x i8] c\"{escaped}\"\n"
        ));
    }

    out.push_str("\ndeclare i32 @printf(ptr, ...)\n");
    // Used only for the array-index bounds trap -- `noreturn` lets LLVM
    // treat the block after a call to it as genuinely unreachable.
    out.push_str("declare void @abort() noreturn\n");
    // Backs `main`'s own CLI-argument-count validation error path (below),
    // unconditional in every module regardless of content. Deliberately
    // `_exit`, not the ordinary libc `exit` -- `exit` is no longer a
    // compiler-reserved name (SPEC.md "Native Primitives, Part 4a": it's
    // an ordinary naturalc function `lib/std/process.nir` exports), so a
    // module importing it would `declare @exit` with its own signature;
    // using a different native symbol here means the two declarations of
    // the *naturalc* name "exit" (this internal one, and any user
    // `imports`) never collide, even in the same module.
    out.push_str("declare void @_exit(i32) noreturn\n");
    // Backs `main`'s CLI-argument parsing for i64/f64-typed params.
    out.push_str("declare i64 @strtoll(ptr, ptr, i32)\n");
    out.push_str("declare double @strtod(ptr, ptr)\n");
    // Backs `main`'s CLI-argument validation error messages. `dprintf(fd,
    // ...)` writes formatted output straight to a file descriptor (2 =
    // stderr here) -- unlike `fprintf(stderr, ...)`, it needs no directly
    // linked `stderr` symbol, which differs between glibc (`stderr`) and
    // Darwin/BSD libc (`__stderrp`); it's POSIX and variadic exactly like
    // the already-declared `printf`, reusing the same format-string-
    // constant machinery.
    out.push_str("declare i32 @dprintf(i32, ptr, ...)\n");
    // Backs `str` comparison (`Eq`..`Ge`): content/lexicographic comparison
    // of the two null-terminated buffers, the same semantics as Rust's
    // `str` `PartialEq`/`PartialOrd`.
    out.push_str("declare i32 @strcmp(ptr, ptr)\n");
    // Backs `box` -- the only heap allocation in the language. Emitted
    // only when the module actually uses `box` -- several existing tests
    // assert "no malloc anywhere in the IR" as their proof that arrays/
    // structs/ADTs-without-`box` never heap-allocate, so an unconditional
    // declaration would make that assertion meaningless.
    if module_uses_box(module)
        || module_uses_alloc(module)
        || module_uses_to_str(module)
        || module_uses_concat(module)
    {
        out.push_str("declare ptr @malloc(i64)\n");
    }
    // Backs the `free` intrinsic (SPEC.md "Memory Control", resolving
    // Open Question 6). Emitted only when the module actually calls
    // `free`, same rationale as `malloc`'s gating above.
    if module_uses_dealloc(module) {
        out.push_str("declare void @free(ptr)\n");
    }
    // Backs `to_str`'s real materialization for `i64`/`f64` (a `bool`
    // argument needs neither -- it selects between two static string
    // constants). `snprintf` over `sprintf`: takes a bound so a very wide
    // `%f` rendering of an extreme `f64` can't overflow the malloc'd
    // buffer, same variadic-call-with-a-per-callsite-signature trick
    // `printf`'s own declaration already relies on.
    if module_uses_to_str(module) {
        out.push_str("declare i32 @snprintf(ptr, i64, ptr, ...)\n");
    }
    // Backs `BinOp::Concat`'s real materialization -- `strlen` sizes the
    // destination buffer, `strcpy`/`strcat` build the result.
    if module_uses_concat(module) {
        out.push_str("declare i64 @strlen(ptr)\n");
        out.push_str("declare ptr @strcpy(ptr, ptr)\n");
        out.push_str("declare ptr @strcat(ptr, ptr)\n");
    }

    // One `declare` per distinct native symbol reached via `Expr::Extern`
    // -- collected during body lowering above (see `LowerCtx::
    // declare_extern`), so every call to the same symbol shares one
    // declaration regardless of how many times it's called.
    for (symbol, param_tys, ty, is_variadic) in &ctx.extern_decls {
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
}

impl LowerCtx {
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
            if existing_params != param_tys || existing_ty != ty || *existing_variadic != is_variadic {
                return Err(LowerError::Unsupported(format!(
                    "extern `{symbol}` is called with two different signatures in the same module"
                )));
            }
            return Ok(());
        }
        self.extern_decls
            .push((symbol.to_string(), param_tys.to_vec(), ty.clone(), is_variadic));
        Ok(())
    }
}

/// Maps a declared local's name to its stack slot (`alloca` pointer
/// register) and declared type.
type Locals = HashMap<String, (String, Ty)>;

fn lower_function(
    function: &Function,
    is_exported: bool,
    ctx: &mut LowerCtx,
) -> Result<String, LowerError> {
    let is_entry = function.name == "main";

    let mut instructions = Vec::new();
    let mut reg = 0usize;
    let mut locals: Locals = HashMap::new();

    let param_list = if is_entry && !function.params.is_empty() {
        lower_main_cli_args(function, ctx, &mut instructions, &mut reg, &mut locals)?;
        "i32 %argc, ptr %argv".to_string()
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
        &mut locals,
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
    let linkage = if is_entry || is_exported {
        ""
    } else {
        "internal "
    };

    Ok(format!(
        "define {linkage}{} @{}({param_list}) {{\nentry:\n{}\n}}\n",
        if is_entry {
            "i32".to_string()
        } else {
            map_ty(&function.ret_ty)?
        },
        function.name,
        instructions.join("\n")
    ))
}

/// Populates `main`'s declared params (assumed by `hir::validate` to be
/// `i64`/`f64`/`str` only) from the real `argv` the linked binary's actual
/// `main(i32 %argc, ptr %argv)` receives -- `argv[0]` is the program name,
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
        "  {argc_matches} = icmp eq i32 %argc, {expected_argc}"
    ));
    instructions.push(format!(
        "  br i1 {argc_matches}, label %{argc_ok_label}, label %{argc_err_label}"
    ));

    instructions.push(format!("{argc_err_label}:"));
    let actual_args = next_reg(reg);
    instructions.push(format!("  {actual_args} = sub i32 %argc, 1"));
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
            "  {elem_ptr} = getelementptr ptr, ptr %argv, i64 {argv_index}"
        ));
        let arg_str = next_reg(reg);
        instructions.push(format!("  {arg_str} = load ptr, ptr {elem_ptr}"));

        let (llvm_ty, converted) = match param.ty {
            Ty::Str => ("ptr".to_string(), arg_str),
            Ty::I64 => {
                let endptr_slot = next_reg(reg);
                instructions.push(format!("  {endptr_slot} = alloca ptr"));
                let val = next_reg(reg);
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
/// `locals` is shared (not cloned) — there is no nested scope left to
/// clone; `hir::validate`'s scoping rules are its own concern, not
/// re-derived here (the same division of responsibility already used for
/// type-checking).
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
    locals: &mut Locals,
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
                instructions.push(lower_return(
                    value,
                    fn_state.is_entry,
                    fn_state.ret_ty,
                    ctx,
                    reg,
                    locals,
                )?);
                block_open = false;
            }
            Stmt::Defer { .. } => {
                let (flag, _) = &fn_state.defer_registry[*fn_state.defer_index];
                instructions.push(format!("  store i1 1, ptr {flag}"));
                *fn_state.defer_index += 1;
            }
            Stmt::Let { name, ty, value } => {
                let operand = lower_expr(value, ctx, instructions, reg, locals)?;
                let llvm_ty = map_ty(ty)?;
                let ptr_reg = next_reg(reg);
                instructions.push(format!("  {ptr_reg} = alloca {llvm_ty}"));
                instructions.push(format!("  store {llvm_ty} {operand}, ptr {ptr_reg}"));
                locals.insert(name.clone(), (ptr_reg, ty.clone()));
            }
            Stmt::Assign { name, value } => {
                let operand = lower_expr(value, ctx, instructions, reg, locals)?;
                let (ptr_reg, ty) = locals.get(name).cloned().ok_or_else(|| {
                    LowerError::Unsupported(format!(
                        "assignment to unknown variable `{name}` during lowering"
                    ))
                })?;
                let llvm_ty = map_ty(&ty)?;
                instructions.push(format!("  store {llvm_ty} {operand}, ptr {ptr_reg}"));
            }
            Stmt::Store { ptr, offset, value } => {
                let gep = lower_ptr_offset(ptr, offset, ctx, instructions, reg, locals)?;
                let value_operand = lower_expr(value, ctx, instructions, reg, locals)?;
                let llvm_ty = map_ty(&value.ty())?;
                instructions.push(format!(
                    "  store {llvm_ty} {value_operand}, ptr {gep}, align 1"
                ));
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
            let header_ptr = emit_liveness_check(&ptr_operand, instructions, reg);
            // Mark freed before handing the block back to libc's `free` --
            // a later `Unbox`/`free` on this same pointer must trap, not
            // silently corrupt memory.
            instructions.push(format!("  store i64 0, ptr {header_ptr}"));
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
                "  call void @{callee}({})",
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
        Expr::Extern { symbol, args, param_tys, variadic_args, ty } if *ty == Ty::Unit => {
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

/// Materializes `to_str`'s result as a real, general-purpose `str` value
/// (a `ptr`) -- `print` is no longer a compiler intrinsic (SPEC.md "Native
/// Primitives, Part 4a"), so `to_str` no longer has a flattened,
/// non-materializing print-argument fast path either; every `to_str` call
/// goes through this now. `i64`/`f64` malloc
/// a small fixed-size buffer and `snprintf` the formatted value into it
/// (bounded, so an extreme `f64` can't overflow it); `bool` needs no
/// allocation at all -- it selects between two static string constants.
fn lower_to_str_materialized(
    arg: &Expr,
    ctx: &mut LowerCtx,
    instructions: &mut Vec<String>,
    reg: &mut usize,
    locals: &Locals,
) -> Result<String, LowerError> {
    // `i64::MIN` is 20 digits (incl. sign) + a null terminator = 21;
    // `f64`'s `%f` rendering can in principle be far longer for an
    // extreme exponent, so this is a pragmatic bound, not an exact one.
    // ponytail: fixed-size to_str buffer, revisit if a realistic f64
    // input overflows it -- `snprintf` truncates safely either way
    // (bounded write), never corrupts memory, just an incomplete string.
    const TO_STR_BUFFER_SIZE: usize = 64;

    match arg.ty() {
        Ty::I64 | Ty::F64 => {
            let operand = lower_expr(arg, ctx, instructions, reg, locals)?;
            let buf = next_reg(reg);
            instructions.push(format!("  {buf} = call ptr @malloc(i64 {TO_STR_BUFFER_SIZE})"));
            let (fmt_global, llvm_ty) = match arg.ty() {
                Ty::I64 => (".fmt.i64", "i64"),
                Ty::F64 => (".fmt.f64", "double"),
                _ => unreachable!("matched above"),
            };
            instructions.push(format!(
                "  call i32 (ptr, i64, ptr, ...) @snprintf(ptr {buf}, i64 {TO_STR_BUFFER_SIZE}, \
                 ptr @{fmt_global}, {llvm_ty} {operand})"
            ));
            Ok(buf)
        }
        Ty::Bool => {
            let operand = lower_expr(arg, ctx, instructions, reg, locals)?;
            let true_str = ctx.intern_string("true");
            let false_str = ctx.intern_string("false");
            let dest = next_reg(reg);
            instructions.push(format!(
                "  {dest} = select i1 {operand}, ptr @{true_str}, ptr @{false_str}"
            ));
            Ok(dest)
        }
        other => Err(LowerError::Unsupported(format!(
            "to_str does not support arguments of type {other:?}"
        ))),
    }
}

fn lower_return(
    value: &Option<Expr>,
    is_entry: bool,
    ret_ty: &Ty,
    ctx: &mut LowerCtx,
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
            let mut instructions = Vec::new();
            let operand = lower_expr(expr, ctx, &mut instructions, reg, locals)?;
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
            instructions.push(format!("  ret {llvm_ty} {final_operand}"));
            Ok(instructions.join("\n"))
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
        Expr::Binary { op, lhs, rhs, .. } => {
            let l = lower_expr(lhs, ctx, instructions, reg, locals)?;
            let r = lower_expr(rhs, ctx, instructions, reg, locals)?;
            if *op == BinOp::Concat {
                return Ok(lower_concat(&l, &r, instructions, reg));
            }
            if lhs.ty() == Ty::Str {
                return lower_str_comparison(*op, &l, &r, instructions, reg);
            }
            let instr = binary_instruction(*op, &lhs.ty(), &l, &r)?;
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
        Expr::Call { callee, args, .. } if callee == TO_STR_INTRINSIC => {
            lower_to_str_materialized(&args[0], ctx, instructions, reg, locals)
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
                "  {dest} = call {llvm_ret_ty} @{callee}({joined_args})"
            ));
            Ok(dest)
        }
        Expr::ArrayLit { elements, ty } => {
            // Arrays are ordinary SSA aggregate values here, the same way a
            // scalar is a value in a register -- built field-by-field from
            // `undef` via `insertvalue`, no alloca/store needed for the
            // literal itself. This is what lets `let`/`assign`/call-argument
            // lowering treat an array exactly like any other typed operand,
            // with no array-specific cases anywhere but here and `Index`.
            let Ty::Array { elem, .. } = ty else {
                return Err(LowerError::Unsupported(
                    "array literal declared as a non-array type during lowering".to_string(),
                ));
            };
            let array_llvm_ty = map_ty(ty)?;
            let elem_llvm_ty = map_ty(elem)?;
            let mut current = "undef".to_string();
            for (i, element) in elements.iter().enumerate() {
                let operand = lower_expr(element, ctx, instructions, reg, locals)?;
                let dest = next_reg(reg);
                instructions.push(format!(
                    "  {dest} = insertvalue {array_llvm_ty} {current}, {elem_llvm_ty} {operand}, {i}"
                ));
                current = dest;
            }
            Ok(current)
        }
        Expr::Index { array, index, ty } => {
            let Ty::Array { len, .. } = array.ty() else {
                return Err(LowerError::Unsupported(
                    "index base declared as a non-array type during lowering".to_string(),
                ));
            };
            let array_llvm_ty = map_ty(&array.ty())?;
            let elem_llvm_ty = map_ty(ty)?;
            let array_operand = lower_expr(array, ctx, instructions, reg, locals)?;
            let index_operand = lower_expr(index, ctx, instructions, reg, locals)?;

            // GEP needs an address, but `array_operand` is an SSA value (see
            // ArrayLit) -- spill it to a fresh stack slot so it has one.
            let temp_ptr = next_reg(reg);
            instructions.push(format!("  {temp_ptr} = alloca {array_llvm_ty}"));
            instructions.push(format!(
                "  store {array_llvm_ty} {array_operand}, ptr {temp_ptr}"
            ));

            // Bounds check: trap rather than read out-of-bounds memory for a
            // runtime-computed index (a compile-time-constant out-of-range
            // index is already rejected by hir::validate; this still checks
            // it too, uniformly, rather than special-casing literal indices).
            let id = next_id(reg);
            let ok_label = format!("index.ok.{id}");
            let trap_label = format!("index.trap.{id}");

            let above_zero = next_reg(reg);
            instructions.push(format!("  {above_zero} = icmp sge i64 {index_operand}, 0"));
            let below_len = next_reg(reg);
            instructions.push(format!(
                "  {below_len} = icmp slt i64 {index_operand}, {len}"
            ));
            let in_bounds = next_reg(reg);
            instructions.push(format!("  {in_bounds} = and i1 {above_zero}, {below_len}"));
            instructions.push(format!(
                "  br i1 {in_bounds}, label %{ok_label}, label %{trap_label}"
            ));

            instructions.push(format!("{trap_label}:"));
            instructions.push("  call void @abort()".to_string());
            instructions.push("  unreachable".to_string());

            instructions.push(format!("{ok_label}:"));
            let elem_ptr = next_reg(reg);
            instructions.push(format!(
                "  {elem_ptr} = getelementptr {array_llvm_ty}, ptr {temp_ptr}, i64 0, i64 {index_operand}"
            ));
            let dest = next_reg(reg);
            instructions.push(format!("  {dest} = load {elem_llvm_ty}, ptr {elem_ptr}"));
            Ok(dest)
        }
        Expr::AdtLit {
            adt,
            variant,
            fields,
            ..
        } => {
            // Like `StructLit` before it, an ADT literal needs an address
            // for `getelementptr` -- alloca a temp slot, store the tag and
            // each field into it, then load the whole aggregate back out
            // as the SSA value this expression produces.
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

            let temp_ptr = next_reg(reg);
            instructions.push(format!("  {temp_ptr} = alloca {adt_llvm_ty}"));

            let tag_ptr = next_reg(reg);
            instructions.push(format!(
                "  {tag_ptr} = getelementptr {adt_llvm_ty}, ptr {temp_ptr}, i32 0, i32 0"
            ));
            instructions.push(format!("  store i32 {variant_index}, ptr {tag_ptr}"));

            let payload_ptr = adt_payload_ptr(&adt_llvm_ty, &temp_ptr, instructions, reg);
            for field_init in fields {
                let offset = adt_field_byte_offset(variant_def, &field_init.name, &ctx.adt_defs)?;
                let field_llvm_ty = map_ty(&field_init.value.ty())?;
                let value_operand = lower_expr(&field_init.value, ctx, instructions, reg, locals)?;
                let field_ptr = next_reg(reg);
                instructions.push(format!(
                    "  {field_ptr} = getelementptr i8, ptr {payload_ptr}, i32 {offset}"
                ));
                instructions.push(format!(
                    "  store {field_llvm_ty} {value_operand}, ptr {field_ptr}, align 1"
                ));
            }

            let dest = next_reg(reg);
            instructions.push(format!("  {dest} = load {adt_llvm_ty}, ptr {temp_ptr}"));
            Ok(dest)
        }
        Expr::AdtTag { value, .. } => {
            let Ty::Adt(adt_name) = value.ty() else {
                return Err(LowerError::Unsupported(
                    "adt_tag base declared as a non-ADT type during lowering".to_string(),
                ));
            };
            let adt_llvm_ty = format!("%adt.{adt_name}");
            let value_operand = lower_expr(value, ctx, instructions, reg, locals)?;
            let temp_ptr = spill_adt_value(&adt_llvm_ty, &value_operand, instructions, reg);

            let tag_ptr = next_reg(reg);
            instructions.push(format!(
                "  {tag_ptr} = getelementptr {adt_llvm_ty}, ptr {temp_ptr}, i32 0, i32 0"
            ));
            let tag32 = next_reg(reg);
            instructions.push(format!("  {tag32} = load i32, ptr {tag_ptr}"));
            // `AdtTag`'s HIR type is always `Ty::I64` (see `hir::validate`),
            // widened from the `i32` tag actually stored.
            let dest = next_reg(reg);
            instructions.push(format!("  {dest} = sext i32 {tag32} to i64"));
            Ok(dest)
        }
        Expr::AdtField {
            value,
            variant,
            field,
            ty,
        } => {
            let Ty::Adt(adt_name) = value.ty() else {
                return Err(LowerError::Unsupported(
                    "adt_field base declared as a non-ADT type during lowering".to_string(),
                ));
            };
            let def = ctx.adt_defs.get(&adt_name).cloned().ok_or_else(|| {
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
            let variant_def = &def.variants[variant_index];
            let offset = adt_field_byte_offset(variant_def, field, &ctx.adt_defs)?;
            let adt_llvm_ty = format!("%adt.{adt_name}");
            let field_llvm_ty = map_ty(ty)?;
            let value_operand = lower_expr(value, ctx, instructions, reg, locals)?;
            let temp_ptr = spill_adt_value(&adt_llvm_ty, &value_operand, instructions, reg);

            // `hir::validate` can prove the ADT/variant/field names and types,
            // but not which variant an arbitrary runtime value holds. Check the
            // stored tag before reinterpreting its payload; a mismatch must
            // trap rather than read another variant's bytes as this field.
            let tag_ptr = next_reg(reg);
            instructions.push(format!(
                "  {tag_ptr} = getelementptr {adt_llvm_ty}, ptr {temp_ptr}, i32 0, i32 0"
            ));
            let tag = next_reg(reg);
            instructions.push(format!("  {tag} = load i32, ptr {tag_ptr}"));
            let tag_matches = next_reg(reg);
            instructions.push(format!(
                "  {tag_matches} = icmp eq i32 {tag}, {variant_index}"
            ));
            let id = next_id(reg);
            let ok_label = format!("adt_field.ok.{id}");
            let trap_label = format!("adt_field.trap.{id}");
            instructions.push(format!(
                "  br i1 {tag_matches}, label %{ok_label}, label %{trap_label}"
            ));
            instructions.push(format!("{trap_label}:"));
            instructions.push("  call void @abort()".to_string());
            instructions.push("  unreachable".to_string());
            instructions.push(format!("{ok_label}:"));

            let payload_ptr = adt_payload_ptr(&adt_llvm_ty, &temp_ptr, instructions, reg);
            let field_ptr = next_reg(reg);
            instructions.push(format!(
                "  {field_ptr} = getelementptr i8, ptr {payload_ptr}, i32 {offset}"
            ));
            let dest = next_reg(reg);
            instructions.push(format!(
                "  {dest} = load {field_llvm_ty}, ptr {field_ptr}, align 1"
            ));
            Ok(dest)
        }
        Expr::Box { value, ty } => {
            let (Ty::Box(inner_ty) | Ty::Owned(inner_ty)) = ty else {
                return Err(LowerError::Unsupported(
                    "box declared as a non-box type during lowering".to_string(),
                ));
            };
            let inner_llvm_ty = map_ty(inner_ty)?;
            let size = ty_byte_size(inner_ty, &ctx.adt_defs)?;
            // Every `box` allocation carries an 8-byte header (an `i64`
            // "live"/"freed" sentinel) immediately before the payload --
            // see `emit_liveness_check`/`free`'s lowering below. The
            // pointer this expression produces always points *past* the
            // header, so every other consumer (ADT fields, function
            // params, arrays of boxes) keeps treating it as an ordinary
            // opaque `ptr`, exactly as before.
            let alloc_size = checked_layout_add(size, 8, "sizing a box allocation's header")?;
            let value_operand = lower_expr(value, ctx, instructions, reg, locals)?;
            let raw = next_reg(reg);
            instructions.push(format!("  {raw} = call ptr @malloc(i64 {alloc_size})"));
            instructions.push(format!("  store i64 1, ptr {raw}"));
            let ptr = next_reg(reg);
            instructions.push(format!("  {ptr} = getelementptr i8, ptr {raw}, i64 8"));
            instructions.push(format!(
                "  store {inner_llvm_ty} {value_operand}, ptr {ptr}"
            ));
            Ok(ptr)
        }
        Expr::Unbox { value, ty } => {
            let ptr_operand = lower_expr(value, ctx, instructions, reg, locals)?;
            emit_liveness_check(&ptr_operand, instructions, reg);
            let inner_llvm_ty = map_ty(ty)?;
            let dest = next_reg(reg);
            instructions.push(format!(
                "  {dest} = load {inner_llvm_ty}, ptr {ptr_operand}"
            ));
            Ok(dest)
        }
        Expr::Extern { symbol, args, param_tys, variadic_args, ty } => {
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
            if matches!(
                (&from_ty, to),
                (Ty::Ptr, Ty::Str) | (Ty::Str, Ty::Ptr)
            ) {
                return Ok(operand);
            }
            let from_llvm = map_ty(&from_ty)?;
            let to_llvm = map_ty(to)?;
            let opcode = match (&from_ty, to) {
                (Ty::I64, Ty::F64) => "sitofp",
                (Ty::F64, Ty::I64) => "fptosi",
                (Ty::I64, Ty::Byte) => "trunc",
                (Ty::F64, Ty::Byte) => "fptosi",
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

/// Checks that `ptr_operand` (a `box`-allocated pointer, offset past its
/// header -- see `Expr::Box`'s lowering above) is still "live". Traps via
/// `abort()` if it was already freed (or was never a valid allocation),
/// the same "runtime trap, not undefined behavior" posture as the
/// ADT-field-mismatch/array-bounds traps elsewhere in this file. Used by
/// both `Unbox` and `free`'s lowering (`lower_stmt_expr`).
fn emit_liveness_check(ptr_operand: &str, instructions: &mut Vec<String>, reg: &mut usize) -> String {
    let header_ptr = next_reg(reg);
    instructions.push(format!(
        "  {header_ptr} = getelementptr i8, ptr {ptr_operand}, i64 -8"
    ));
    let live = next_reg(reg);
    instructions.push(format!("  {live} = load i64, ptr {header_ptr}"));
    let is_live = next_reg(reg);
    instructions.push(format!("  {is_live} = icmp eq i64 {live}, 1"));
    let id = next_id(reg);
    let ok_label = format!("box_live.ok.{id}");
    let trap_label = format!("box_live.trap.{id}");
    instructions.push(format!(
        "  br i1 {is_live}, label %{ok_label}, label %{trap_label}"
    ));
    instructions.push(format!("{trap_label}:"));
    instructions.push("  call void @abort()".to_string());
    instructions.push("  unreachable".to_string());
    instructions.push(format!("{ok_label}:"));
    header_ptr
}

/// Spills an SSA-valued ADT aggregate (`value_operand`, of LLVM type
/// `adt_llvm_ty`) to a fresh stack slot so its tag/payload can be
/// addressed via `getelementptr`, returning the slot's pointer register --
/// the "materialize an SSA aggregate so GEP has an address" move shared by
/// every ADT-reading lowering path (`AdtTag`, `AdtField`).
fn spill_adt_value(
    adt_llvm_ty: &str,
    value_operand: &str,
    instructions: &mut Vec<String>,
    reg: &mut usize,
) -> String {
    let temp_ptr = next_reg(reg);
    instructions.push(format!("  {temp_ptr} = alloca {adt_llvm_ty}"));
    instructions.push(format!(
        "  store {adt_llvm_ty} {value_operand}, ptr {temp_ptr}"
    ));
    temp_ptr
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
/// buffer sized to fit both plus a null terminator, `strcpy`/`strcat` to
/// build the result -- no longer restricted to `print`'s argument
/// (SPEC.md "Native Primitives, Part 4a"), yields an ordinary `str` value
/// usable anywhere. Infallible (unlike `lower_str_comparison`, `Concat`
/// has no other operator to reject here -- `hir::validate` already
/// guarantees both operands are `str`).
fn lower_concat(l: &str, r: &str, instructions: &mut Vec<String>, reg: &mut usize) -> String {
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
    let copied = next_reg(reg);
    instructions.push(format!("  {copied} = call ptr @strcpy(ptr {buf}, ptr {l})"));
    let catted = next_reg(reg);
    instructions.push(format!("  {catted} = call ptr @strcat(ptr {buf}, ptr {r})"));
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
        (BinOp::And, Ty::Bool) => format!("and {llvm_ty} {l}, {r}"),
        (BinOp::Or, Ty::Bool) => format!("or {llvm_ty} {l}, {r}"),
        (BinOp::Eq, Ty::I64 | Ty::Byte) => format!("icmp eq {llvm_ty} {l}, {r}"),
        (BinOp::Ne, Ty::I64 | Ty::Byte) => format!("icmp ne {llvm_ty} {l}, {r}"),
        (BinOp::Lt, Ty::I64 | Ty::Byte) => format!("icmp slt {llvm_ty} {l}, {r}"),
        (BinOp::Le, Ty::I64 | Ty::Byte) => format!("icmp sle {llvm_ty} {l}, {r}"),
        (BinOp::Gt, Ty::I64 | Ty::Byte) => format!("icmp sgt {llvm_ty} {l}, {r}"),
        (BinOp::Ge, Ty::I64 | Ty::Byte) => format!("icmp sge {llvm_ty} {l}, {r}"),
        (BinOp::Eq, Ty::F64) => format!("fcmp oeq {llvm_ty} {l}, {r}"),
        (BinOp::Ne, Ty::F64) => format!("fcmp one {llvm_ty} {l}, {r}"),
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
/// name strings ("%t3" vs. "if.then.3") even when they share a number, so
/// reusing one counter for both is safe and avoids threading two counters
/// through every lowering function.
fn next_id(reg: &mut usize) -> usize {
    let id = *reg;
    *reg += 1;
    id
}

/// Register names are prefixed (`%t0`, `%t1`, ...) rather than bare numbers.
/// LLVM's textual IR requires purely numeric unnamed registers (`%0`, `%1`,
/// ...) to be assigned in strict, gap-free order matching every implicit
/// value slot in the function; a letter prefix makes them "named" values
/// instead, which carry no such ordering constraint.
fn next_reg(reg: &mut usize) -> String {
    format!("%t{}", next_id(reg))
}

/// Whether any function body in `module` contains an `Expr::Alloc` --
/// used, alongside `module_uses_box`, to decide whether `malloc` needs
/// declaring at all (see `lower_module`; SPEC.md "Native Primitives,
/// Part 2"). Kept as its own named gate rather than folded into
/// `module_uses_box`'s meaning, since `box` and raw `alloc` are
/// different features that happen to share `malloc` as an implementation
/// detail.
fn module_uses_alloc(module: &Module) -> bool {
    module
        .functions
        .iter()
        .any(|f| f.body.iter().any(stmt_uses_alloc))
}

fn stmt_uses_alloc(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Expr { expr } | Stmt::Let { value: expr, .. } | Stmt::Assign { value: expr, .. } => {
            expr_uses_alloc(expr)
        }
        Stmt::Defer { expr } => expr_uses_alloc(expr),
        Stmt::Return { value: Some(expr) } => expr_uses_alloc(expr),
        Stmt::Return { value: None } | Stmt::Label { .. } | Stmt::Jump { .. } => false,
        Stmt::CondJump { cond, .. } => expr_uses_alloc(cond),
        Stmt::Store { ptr, offset, value } => {
            expr_uses_alloc(ptr) || expr_uses_alloc(offset) || expr_uses_alloc(value)
        }
    }
}

fn expr_uses_alloc(expr: &Expr) -> bool {
    match expr {
        Expr::Alloc { .. } => true,
        Expr::IntLit { .. }
        | Expr::FloatLit { .. }
        | Expr::BoolLit { .. }
        | Expr::StrLit { .. }
        | Expr::Var { .. } => false,
        Expr::Call { args, .. } | Expr::ArrayLit { elements: args, .. } => {
            args.iter().any(expr_uses_alloc)
        }
        Expr::Extern { args, variadic_args, .. } => {
            args.iter().chain(variadic_args.iter()).any(expr_uses_alloc)
        }
        Expr::Binary { lhs, rhs, .. } => expr_uses_alloc(lhs) || expr_uses_alloc(rhs),
        Expr::Unary { value, .. } => expr_uses_alloc(value),
        Expr::Index { array, index, .. } => expr_uses_alloc(array) || expr_uses_alloc(index),
        Expr::AdtLit { fields, .. } => fields.iter().any(|f| expr_uses_alloc(&f.value)),
        Expr::AdtTag { value, .. } | Expr::AdtField { value, .. } | Expr::Unbox { value, .. } | Expr::Box { value, .. } => {
            expr_uses_alloc(value)
        }
        Expr::Load { ptr, offset, .. } => expr_uses_alloc(ptr) || expr_uses_alloc(offset),
        Expr::Cast { value, .. } => expr_uses_alloc(value),
    }
}

/// Whether any function body in `module` contains a `box` expression
/// anywhere in its expression trees -- used to decide whether `malloc`
/// needs declaring at all (see `lower_module`).
fn module_uses_box(module: &Module) -> bool {
    module
        .functions
        .iter()
        .any(|f| f.body.iter().any(stmt_uses_box))
}

/// Whether any function body in `module` calls the `free` intrinsic --
/// used to decide whether `free` needs declaring at all (see
/// `lower_module`), same gating rationale as `module_uses_box`/`malloc`.
fn module_uses_dealloc(module: &Module) -> bool {
    module
        .functions
        .iter()
        .any(|f| f.body.iter().any(stmt_uses_free))
}

fn stmt_uses_free(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Expr { expr } | Stmt::Let { value: expr, .. } | Stmt::Assign { value: expr, .. } => {
            expr_uses_dealloc(expr)
        }
        Stmt::Defer { expr } => expr_uses_dealloc(expr),
        Stmt::Return { value: Some(expr) } => expr_uses_dealloc(expr),
        Stmt::Return { value: None } | Stmt::Label { .. } | Stmt::Jump { .. } => false,
        Stmt::CondJump { cond, .. } => expr_uses_dealloc(cond),
        Stmt::Store { ptr, offset, value } => {
            expr_uses_dealloc(ptr) || expr_uses_dealloc(offset) || expr_uses_dealloc(value)
        }
    }
}

fn expr_uses_dealloc(expr: &Expr) -> bool {
    match expr {
        Expr::Call { callee, args, .. } => {
            callee == DEALLOC_INTRINSIC || args.iter().any(expr_uses_dealloc)
        }
        Expr::IntLit { .. }
        | Expr::FloatLit { .. }
        | Expr::BoolLit { .. }
        | Expr::StrLit { .. }
        | Expr::Var { .. } => false,
        Expr::ArrayLit { elements: args, .. } => args.iter().any(expr_uses_dealloc),
        Expr::Extern { args, variadic_args, .. } => {
            args.iter().chain(variadic_args.iter()).any(expr_uses_dealloc)
        }
        Expr::Binary { lhs, rhs, .. } => expr_uses_dealloc(lhs) || expr_uses_dealloc(rhs),
        Expr::Unary { value, .. } => expr_uses_dealloc(value),
        Expr::Index { array, index, .. } => expr_uses_dealloc(array) || expr_uses_dealloc(index),
        Expr::AdtLit { fields, .. } => fields.iter().any(|f| expr_uses_dealloc(&f.value)),
        Expr::AdtTag { value, .. }
        | Expr::AdtField { value, .. }
        | Expr::Unbox { value, .. }
        | Expr::Box { value, .. } => expr_uses_dealloc(value),
        Expr::Alloc { size, .. } => expr_uses_dealloc(size),
        Expr::Load { ptr, offset, .. } => expr_uses_dealloc(ptr) || expr_uses_dealloc(offset),
        Expr::Cast { value, .. } => expr_uses_dealloc(value),
    }
}

/// Whether any function body in `module` calls `to_str` -- gates
/// `malloc`/`snprintf`'s declarations (see `lower_module`), same simple
/// structural recursion as `module_uses_box`/`module_uses_dealloc`.
/// `print` is no longer a compiler intrinsic (SPEC.md "Native Primitives,
/// Part 4a"), so there's no more flattened print-argument fast path to
/// exempt `to_str` from -- every call now genuinely needs materialization.
fn module_uses_to_str(module: &Module) -> bool {
    module
        .functions
        .iter()
        .any(|f| f.body.iter().any(stmt_uses_to_str))
}

fn stmt_uses_to_str(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Expr { expr } | Stmt::Let { value: expr, .. } | Stmt::Assign { value: expr, .. } => {
            expr_uses_to_str(expr)
        }
        Stmt::Defer { expr } => expr_uses_to_str(expr),
        Stmt::Return { value: Some(expr) } => expr_uses_to_str(expr),
        Stmt::Return { value: None } | Stmt::Label { .. } | Stmt::Jump { .. } => false,
        Stmt::CondJump { cond, .. } => expr_uses_to_str(cond),
        Stmt::Store { ptr, offset, value } => {
            expr_uses_to_str(ptr) || expr_uses_to_str(offset) || expr_uses_to_str(value)
        }
    }
}

fn expr_uses_to_str(expr: &Expr) -> bool {
    match expr {
        Expr::Call { callee, args, .. } => {
            callee == TO_STR_INTRINSIC || args.iter().any(expr_uses_to_str)
        }
        Expr::IntLit { .. }
        | Expr::FloatLit { .. }
        | Expr::BoolLit { .. }
        | Expr::StrLit { .. }
        | Expr::Var { .. } => false,
        Expr::ArrayLit { elements: args, .. } => args.iter().any(expr_uses_to_str),
        Expr::Extern { args, variadic_args, .. } => {
            args.iter().chain(variadic_args.iter()).any(expr_uses_to_str)
        }
        Expr::Binary { lhs, rhs, .. } => expr_uses_to_str(lhs) || expr_uses_to_str(rhs),
        Expr::Unary { value, .. } => expr_uses_to_str(value),
        Expr::Index { array, index, .. } => expr_uses_to_str(array) || expr_uses_to_str(index),
        Expr::AdtLit { fields, .. } => fields.iter().any(|f| expr_uses_to_str(&f.value)),
        Expr::AdtTag { value, .. }
        | Expr::AdtField { value, .. }
        | Expr::Unbox { value, .. }
        | Expr::Box { value, .. } => expr_uses_to_str(value),
        Expr::Alloc { size, .. } => expr_uses_to_str(size),
        Expr::Load { ptr, offset, .. } => expr_uses_to_str(ptr) || expr_uses_to_str(offset),
        Expr::Cast { value, .. } => expr_uses_to_str(value),
    }
}

/// Whether any function body in `module` uses `BinOp::Concat` -- gates
/// `malloc`/`strlen`/`strcpy`/`strcat`'s declarations (see
/// `lower_module`), same rationale and shape as `module_uses_to_str`.
fn module_uses_concat(module: &Module) -> bool {
    module
        .functions
        .iter()
        .any(|f| f.body.iter().any(stmt_uses_concat))
}

fn stmt_uses_concat(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Expr { expr } | Stmt::Let { value: expr, .. } | Stmt::Assign { value: expr, .. } => {
            expr_uses_concat(expr)
        }
        Stmt::Defer { expr } => expr_uses_concat(expr),
        Stmt::Return { value: Some(expr) } => expr_uses_concat(expr),
        Stmt::Return { value: None } | Stmt::Label { .. } | Stmt::Jump { .. } => false,
        Stmt::CondJump { cond, .. } => expr_uses_concat(cond),
        Stmt::Store { ptr, offset, value } => {
            expr_uses_concat(ptr) || expr_uses_concat(offset) || expr_uses_concat(value)
        }
    }
}

fn expr_uses_concat(expr: &Expr) -> bool {
    match expr {
        Expr::Call { args, .. } => args.iter().any(expr_uses_concat),
        Expr::IntLit { .. }
        | Expr::FloatLit { .. }
        | Expr::BoolLit { .. }
        | Expr::StrLit { .. }
        | Expr::Var { .. } => false,
        Expr::ArrayLit { elements: args, .. } => args.iter().any(expr_uses_concat),
        Expr::Extern { args, variadic_args, .. } => {
            args.iter().chain(variadic_args.iter()).any(expr_uses_concat)
        }
        Expr::Binary { op, lhs, rhs, .. } => {
            *op == BinOp::Concat || expr_uses_concat(lhs) || expr_uses_concat(rhs)
        }
        Expr::Unary { value, .. } => expr_uses_concat(value),
        Expr::Index { array, index, .. } => expr_uses_concat(array) || expr_uses_concat(index),
        Expr::AdtLit { fields, .. } => fields.iter().any(|f| expr_uses_concat(&f.value)),
        Expr::AdtTag { value, .. }
        | Expr::AdtField { value, .. }
        | Expr::Unbox { value, .. }
        | Expr::Box { value, .. } => expr_uses_concat(value),
        Expr::Alloc { size, .. } => expr_uses_concat(size),
        Expr::Load { ptr, offset, .. } => expr_uses_concat(ptr) || expr_uses_concat(offset),
        Expr::Cast { value, .. } => expr_uses_concat(value),
    }
}

fn stmt_uses_box(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Expr { expr } | Stmt::Let { value: expr, .. } | Stmt::Assign { value: expr, .. } => {
            expr_uses_box(expr)
        }
        Stmt::Defer { expr } => expr_uses_box(expr),
        Stmt::Return { value: Some(expr) } => expr_uses_box(expr),
        Stmt::Return { value: None } | Stmt::Label { .. } | Stmt::Jump { .. } => false,
        Stmt::CondJump { cond, .. } => expr_uses_box(cond),
        Stmt::Store { ptr, offset, value } => {
            expr_uses_box(ptr) || expr_uses_box(offset) || expr_uses_box(value)
        }
    }
}

fn expr_uses_box(expr: &Expr) -> bool {
    match expr {
        Expr::Box { .. } => true,
        Expr::IntLit { .. }
        | Expr::FloatLit { .. }
        | Expr::BoolLit { .. }
        | Expr::StrLit { .. }
        | Expr::Var { .. } => false,
        Expr::Call { args, .. } | Expr::ArrayLit { elements: args, .. } => {
            args.iter().any(expr_uses_box)
        }
        Expr::Extern { args, variadic_args, .. } => {
            args.iter().chain(variadic_args.iter()).any(expr_uses_box)
        }
        Expr::Binary { lhs, rhs, .. } => expr_uses_box(lhs) || expr_uses_box(rhs),
        Expr::Unary { value, .. } => expr_uses_box(value),
        Expr::Index { array, index, .. } => expr_uses_box(array) || expr_uses_box(index),
        Expr::AdtLit { fields, .. } => fields.iter().any(|f| expr_uses_box(&f.value)),
        Expr::AdtTag { value, .. } | Expr::AdtField { value, .. } | Expr::Unbox { value, .. } => {
            expr_uses_box(value)
        }
        Expr::Alloc { size, .. } => expr_uses_box(size),
        Expr::Load { ptr, offset, .. } => expr_uses_box(ptr) || expr_uses_box(offset),
        Expr::Cast { value, .. } => expr_uses_box(value),
    }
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

/// `name`'s own total emitted size: the `i32` tag plus its largest
/// variant's payload buffer.
fn adt_total_size(name: &str, adt_defs: &HashMap<String, AdtDef>) -> Result<u32, LowerError> {
    let def = adt_defs.get(name).ok_or_else(|| {
        LowerError::Unsupported(format!("ADT `{name}` not found during lowering"))
    })?;
    checked_layout_add(
        4,
        adt_max_variant_size(def, adt_defs)?,
        &format!("sizing ADT `{name}`"),
    )
}

/// The byte size of `def`'s largest variant -- the payload buffer size
/// its emitted `%adt.<Name> = type { i32, [N x i8] }` needs.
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
        // declare (`%adt.<Name> = type { i32, [N x i8] }`).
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
        assert!(ir.contains("ret i32 %t0"));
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
        assert!(!ir.contains("store i64 0, ptr"));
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
        assert!(ir.contains("store i64 0, ptr"));
    }

    #[test]
    fn load_and_store_lower_correctly_for_every_representable_type() {
        let module = fixture_module("load_store_all_types.nir");
        let ir = lower_module(&module).expect("should lower");

        // `align 1` on every load/store -- a runtime-computed byte offset
        // has no alignment guarantee.
        assert!(ir.contains("store i64 42, ptr %t3, align 1"));
        assert!(ir.contains("load i64, ptr %t5, align 1"));
        assert!(ir.contains("store double 3.5, ptr %t3, align 1"));
        assert!(ir.contains("load double, ptr %t5, align 1"));
        assert!(ir.contains("store i1 1, ptr %t3, align 1"));
        assert!(ir.contains("load i1, ptr %t5, align 1"));
        assert!(ir.contains("store ptr @.str.0, ptr %t3, align 1"));
        assert!(ir.contains("store [2 x i64]"));
        assert!(ir.contains("load [2 x i64]"));
        assert!(ir.contains("store %adt.Pair"));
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
        assert!(ir.contains("fptosi double 7.9 to i64"));
        assert!(ir.contains("trunc i64 65 to i8"));
        assert!(ir.contains("sext i8") && ir.contains("to i64"));
        assert!(ir.contains("fptosi double 9.0 to i8"));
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
        assert!(ir.contains("getelementptr i8, ptr %t"), "expected an offset-past-header getelementptr");
        // free: liveness check (getelementptr -8, load, icmp, trap), then
        // poison the header and call the real libc free.
        assert!(ir.contains("getelementptr i8, ptr %t") && ir.contains("i64 -8"));
        assert!(ir.contains("icmp eq i64"));
        assert!(ir.contains("call void @abort()"));
        assert!(ir.contains("store i64 0, ptr"));
        assert!(ir.contains("call void @free(ptr"));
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
            name: "m".to_string(),
            exports: vec![],
            imports: vec![],
            adts: vec![],
            functions: vec![Function {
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
                    Stmt::Return { value: Some(Expr::IntLit { value: 0, ty: Ty::I64 }) },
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
            name: "m".to_string(),
            exports: vec![],
            imports: vec![],
            adts: vec![],
            functions: vec![Function {
                name: "main".to_string(),
                params: vec![],
                ret_ty: Ty::I64,
                body: vec![
                    Stmt::Let {
                        name: "upper".to_string(),
                        ty: Ty::Str,
                        value: Expr::Extern {
                            symbol: "shout".to_string(),
                            args: vec![Expr::StrLit { value: "hi".to_string(), ty: Ty::Str }],
                            param_tys: vec![Ty::Str],
                            variadic_args: vec![],
                            ty: Ty::Str,
                        },
                    },
                    Stmt::Return { value: Some(Expr::IntLit { value: 0, ty: Ty::I64 }) },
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
            name: "m".to_string(),
            exports: vec![],
            imports: vec![],
            adts: vec![],
            functions: vec![Function {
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
                    Stmt::Return { value: Some(Expr::IntLit { value: 0, ty: Ty::I64 }) },
                ],
            }],
        };

        let err = lower_module(&module).expect_err("a unit-returning extern used as a sub-expression should be rejected");
        assert!(matches!(err, LowerError::Unsupported(_)));
        assert!(err.to_string().contains("log_it"));
    }

    #[test]
    fn calling_the_same_extern_symbol_twice_emits_only_one_declare() {
        let call = |arg: i64| Expr::Extern {
            symbol: "labs".to_string(),
            args: vec![Expr::IntLit { value: arg, ty: Ty::I64 }],
            param_tys: vec![Ty::I64],
            variadic_args: vec![],
            ty: Ty::I64,
        };
        let module = Module {
            name: "m".to_string(),
            exports: vec![],
            imports: vec![],
            adts: vec![],
            functions: vec![Function {
                name: "main".to_string(),
                params: vec![],
                ret_ty: Ty::I64,
                body: vec![
                    Stmt::Let { name: "a".to_string(), ty: Ty::I64, value: call(-1) },
                    Stmt::Let { name: "b".to_string(), ty: Ty::I64, value: call(-2) },
                    Stmt::Return { value: Some(Expr::Var { name: "a".to_string(), ty: Ty::I64 }) },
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
            name: "m".to_string(),
            exports: vec![],
            imports: vec![],
            adts: vec![],
            functions: vec![Function {
                name: "main".to_string(),
                params: vec![],
                ret_ty: Ty::I64,
                body: vec![
                    Stmt::Let {
                        name: "a".to_string(),
                        ty: Ty::I64,
                        value: Expr::Extern {
                            symbol: "same_name".to_string(),
                            args: vec![Expr::IntLit { value: 1, ty: Ty::I64 }],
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
                            args: vec![Expr::FloatLit { value: 1.0, ty: Ty::F64 }],
                            param_tys: vec![Ty::F64],
                            variadic_args: vec![],
                            ty: Ty::F64,
                        },
                    },
                    Stmt::Return { value: Some(Expr::Var { name: "a".to_string(), ty: Ty::I64 }) },
                ],
            }],
        };

        let err = lower_module(&module).expect_err("conflicting signatures for one symbol should be a lower error");
        assert!(matches!(err, LowerError::Unsupported(_)));
        assert!(err.to_string().contains("same_name"));
    }

    #[test]
    fn calling_the_same_extern_symbol_once_variadic_and_once_not_is_a_lower_error() {
        let module = Module {
            name: "m".to_string(),
            exports: vec![],
            imports: vec![],
            adts: vec![],
            functions: vec![Function {
                name: "main".to_string(),
                params: vec![],
                ret_ty: Ty::I64,
                body: vec![
                    Stmt::Let {
                        name: "a".to_string(),
                        ty: Ty::I64,
                        value: Expr::Extern {
                            symbol: "same_name".to_string(),
                            args: vec![Expr::IntLit { value: 1, ty: Ty::I64 }],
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
                            args: vec![Expr::IntLit { value: 1, ty: Ty::I64 }],
                            param_tys: vec![Ty::I64],
                            variadic_args: vec![Expr::FloatLit { value: 2.0, ty: Ty::F64 }],
                            ty: Ty::I64,
                        },
                    },
                    Stmt::Return { value: Some(Expr::Var { name: "a".to_string(), ty: Ty::I64 }) },
                ],
            }],
        };

        let err = lower_module(&module)
            .expect_err("calling the same symbol once variadic and once not should be a lower error");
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
            name: "bad".to_string(),
            exports: vec![],
            imports: vec![],
            adts: vec![],
            functions: vec![Function {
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

    /// `to_str` outside `print`'s own argument has no lowering support yet
    /// today -- `hir::validate` still restricts it to `print`'s direct
    /// argument (Task 64's job to lift), so this is built by hand,
    /// bypassing `hir::validate` entirely, same precedent as
    /// `unsupported_return_shape_is_rejected_not_panicked` above. Proves
    /// `to_str`'s result can be stored in a `let` and read back later --
    /// not just inlined into an active `printf` composition.
    /// `print` is no longer a compiler intrinsic, so this hand-built module
    /// (still bypassing `hir::validate`, same rationale as the module-level
    /// doc comment above) defines its own tiny local `print` wrapping
    /// `puts` via `extern` -- deliberately a fresh symbol name the compiler
    /// never declares unconditionally elsewhere (unlike `printf`/`malloc`/
    /// `exit`/`strcmp`), so it can't collide with the compiler's own
    /// prelude declarations. `puts` appends a trailing newline (unlike the
    /// real `lib/std/io.nir` print, Task 66's job, which uses a fixed
    /// `"%s"` `printf` format specifically to avoid one) -- callers of
    /// this helper account for that in their own assertions.
    fn to_str_stored_in_a_let_module(arg: Expr) -> Module {
        Module {
            name: "main".to_string(),
            exports: vec![],
            imports: vec![],
            adts: vec![],
            functions: vec![
                Function {
                    name: "print".to_string(),
                    params: vec![crate::hir::Param { name: "s".to_string(), ty: Ty::Str }],
                    ret_ty: Ty::Unit,
                    body: vec![Stmt::Expr {
                        expr: Expr::Extern {
                            symbol: "puts".to_string(),
                            args: vec![Expr::Var { name: "s".to_string(), ty: Ty::Str }],
                            param_tys: vec![Ty::Str],
                            variadic_args: vec![],
                            ty: Ty::Unit,
                        },
                    }],
                },
                Function {
                    name: "main".to_string(),
                    params: vec![],
                    ret_ty: Ty::I64,
                    body: vec![
                        Stmt::Let {
                            name: "s".to_string(),
                            ty: Ty::Str,
                            value: Expr::Call {
                                callee: TO_STR_INTRINSIC.to_string(),
                                args: vec![arg],
                                ty: Ty::Str,
                            },
                        },
                        Stmt::Expr {
                            expr: Expr::Call {
                                callee: "print".to_string(),
                                args: vec![Expr::Var { name: "s".to_string(), ty: Ty::Str }],
                                ty: Ty::Unit,
                            },
                        },
                        Stmt::Return { value: Some(Expr::IntLit { value: 0, ty: Ty::I64 }) },
                    ],
                },
            ],
        }
    }

    #[test]
    fn to_str_of_an_i64_stored_in_a_let_materializes_a_real_ptr() {
        let module = to_str_stored_in_a_let_module(Expr::IntLit { value: 42, ty: Ty::I64 });
        let ir = lower_module(&module).expect("to_str stored in a let should now lower");

        assert!(ir.contains("declare ptr @malloc(i64)"));
        assert!(ir.contains("@snprintf"));
        assert!(ir.contains("call ptr @malloc"));
    }

    #[test]
    fn to_str_of_an_f64_stored_in_a_let_materializes_a_real_ptr() {
        let module = to_str_stored_in_a_let_module(Expr::FloatLit { value: 3.5, ty: Ty::F64 });
        let ir = lower_module(&module).expect("to_str(f64) stored in a let should lower");

        assert!(ir.contains("call ptr @malloc"));
        assert!(ir.contains("@.fmt.f64"));
    }

    #[test]
    fn to_str_of_a_bool_stored_in_a_let_materializes_a_static_string_ptr() {
        let module = to_str_stored_in_a_let_module(Expr::BoolLit { value: true, ty: Ty::Bool });
        let ir = lower_module(&module).expect("to_str(bool) stored in a let should lower");

        // No allocation needed -- selects between two static constants.
        assert!(ir.contains("select i1"));
    }

    #[test]
    fn to_str_stored_in_a_let_and_printed_produces_the_correct_digits() {
        // End-to-end proof, not just IR-text assertions: compiles and runs.
        let module = to_str_stored_in_a_let_module(Expr::IntLit { value: 42, ty: Ty::I64 });
        let ir = lower_module(&module).expect("should lower");

        let dir = std::env::temp_dir().join(format!(
            "naturalc-to-str-materialize-test-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let ll_path = dir.join("main.ll");
        std::fs::write(&ll_path, &ir).expect("should write .ll");
        let output_path = dir.join("main.out");

        let clang = std::process::Command::new("clang")
            .arg(&ll_path)
            .arg("-o")
            .arg(&output_path)
            .output();
        let Ok(clang_output) = clang else {
            eprintln!("skipping: clang not found on PATH");
            return;
        };
        if !clang_output.status.success() {
            panic!(
                "clang failed: {}",
                String::from_utf8_lossy(&clang_output.stderr)
            );
        }

        let run = std::process::Command::new(&output_path)
            .output()
            .expect("compiled binary should run");
        // `puts` (this test's stand-in `print`, see the helper's doc
        // comment) appends a trailing newline, unlike the real
        // `lib/std/io.nir` print.
        assert_eq!(String::from_utf8_lossy(&run.stdout), "42\n");

        let _ = std::fs::remove_dir_all(&dir);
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
        assert!(ir.contains("%adt.Shape = type { i32, [16 x i8] }"));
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

        assert!(ir.contains("%adt.Point = type { i32, [16 x i8] }"));
        // Line's fields: start (Point, 4-byte tag + 16-byte payload = 20)
        // + end (Point, 20) + weights ([2 x i64], 16) = 56 bytes.
        assert!(ir.contains("%adt.Line = type { i32, [56 x i8] }"));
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
        // l2.tail, l2 -> list.tail) -- exactly one `call ptr @malloc` each,
        // plus a fourth for `to_str`'s own formatting buffer (the fixture
        // prints the computed sum), no more than that.
        assert_eq!(ir.matches("call ptr @malloc(i64").count(), 4);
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
        // `print` is no longer a compiler intrinsic -- the fixture now
        // `to_str`s its computed value before printing it (real
        // materialization, Task 63), routed through `snprintf`, not a
        // direct `printf(@.fmt.i64, ...)` call.
        assert!(ir.contains("@snprintf"));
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
    fn string_ops_fixture_lowers_concat_and_to_str_via_real_materialization() {
        // `concat`/`to_str` are no longer restricted to `print`'s argument
        // and no longer flatten into a direct `printf` sequence (SPEC.md
        // "Native Primitives, Part 4a") -- this fixture's "Sum: " + to_str
        // (sum) + "\n" now genuinely materializes a real `str` value via
        // `strlen`/`malloc`/`strcpy`/`strcat` (`lower_concat`) and
        // `snprintf` (`lower_to_str_materialized`), then hands the result
        // to `print` as an ordinary one-argument call.
        let module = fixture_module("string_ops.nir");
        let ir = lower_module(&module).expect("should lower");

        assert!(ir.contains("Sum: "));
        assert!(ir.contains("@snprintf"));
        assert!(ir.contains("call i64 @strlen(ptr"));
        assert!(ir.contains("call ptr @strcpy(ptr"));
        assert!(ir.contains("call ptr @strcat(ptr"));
        assert!(ir.contains("call ptr @malloc(i64"));

        // to_str(bool) has no snprintf format -- it selects between two
        // interned string globals, no branching/allocation needed.
        assert!(ir.contains("select i1"));
        assert!(ir.contains("true"));
        assert!(ir.contains("false"));

        // Every result reaches `print` as an ordinary call, not a raw
        // `printf`.
        assert_eq!(ir.matches("call void @print(ptr").count(), 3);
    }

    #[test]
    fn arrays_fixture_lowers_via_insertvalue_getelementptr_and_a_bounds_trap() {
        let module = fixture_module("arrays.nir");
        let ir = lower_module(&module).expect("should lower");

        // ArrayLit builds the value with insertvalue from undef, one
        // element at a time -- no alloca for the literal itself.
        assert!(ir.contains("insertvalue [3 x i64] undef, i64"));

        // Index spills the SSA array value to a stack slot to get an
        // address, bounds-checks the index, and GEPs into it.
        assert!(ir.contains("alloca [3 x i64]"));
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
            binary_instruction(BinOp::Add, &Ty::I64, "%t0", "%t1").unwrap(),
            "add i64 %t0, %t1"
        );
        assert_eq!(
            binary_instruction(BinOp::Div, &Ty::I64, "%t0", "%t1").unwrap(),
            "sdiv i64 %t0, %t1"
        );
        assert_eq!(
            binary_instruction(BinOp::Rem, &Ty::I64, "%t0", "%t1").unwrap(),
            "srem i64 %t0, %t1"
        );
        assert_eq!(
            binary_instruction(BinOp::Add, &Ty::F64, "%t0", "%t1").unwrap(),
            "fadd double %t0, %t1"
        );
        assert_eq!(
            binary_instruction(BinOp::Lt, &Ty::I64, "%t0", "%t1").unwrap(),
            "icmp slt i64 %t0, %t1"
        );
    }

    #[test]
    fn binary_instruction_selects_expected_opcodes_for_byte() {
        assert_eq!(
            binary_instruction(BinOp::Add, &Ty::Byte, "%t0", "%t1").unwrap(),
            "add i8 %t0, %t1"
        );
        assert_eq!(
            binary_instruction(BinOp::Div, &Ty::Byte, "%t0", "%t1").unwrap(),
            "sdiv i8 %t0, %t1"
        );
        assert_eq!(
            binary_instruction(BinOp::Lt, &Ty::Byte, "%t0", "%t1").unwrap(),
            "icmp slt i8 %t0, %t1"
        );
    }

    #[test]
    fn unary_instruction_selects_expected_opcodes() {
        assert_eq!(
            unary_instruction(UnaryOp::Neg, &Ty::I64, "%t0").unwrap(),
            "sub i64 0, %t0"
        );
        assert_eq!(
            unary_instruction(UnaryOp::Neg, &Ty::F64, "%t0").unwrap(),
            "fneg double %t0"
        );
        assert_eq!(
            unary_instruction(UnaryOp::Not, &Ty::Bool, "%t0").unwrap(),
            "xor i1 %t0, true"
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
        let err = binary_instruction(BinOp::And, &Ty::I64, "%t0", "%t1")
            .expect_err("`and` on i64 should be unsupported");
        assert!(matches!(err, LowerError::Unsupported(_)));
    }

    #[test]
    fn unsupported_unary_operator_type_combination_is_rejected() {
        let err = unary_instruction(UnaryOp::Neg, &Ty::Bool, "%t0")
            .expect_err("`neg` on bool should be unsupported");
        assert!(matches!(err, LowerError::Unsupported(_)));
    }
}
