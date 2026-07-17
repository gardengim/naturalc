//! HIR to LLVM IR (text) lowering.
//!
//! Supports what the current HIR can express: functions with typed
//! parameters whose bodies are sequences of `print(...)` calls, `let`
//! declarations, assignments, control flow (`if`/`else`, `while`), and
//! calls to other functions in the same module (including recursive
//! calls). Arithmetic and logical binary operators are lowered for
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
    BinOp, EXIT_INTRINSIC, Expr, Function, Module, Param, Stmt, Ty, PRINT_INTRINSIC, TO_STR_INTRINSIC,
};

/// Errors produced while lowering HIR to LLVM IR text.
#[derive(Debug, Error)]
pub enum LowerError {
    #[error("lowering not yet implemented: {0}")]
    Unsupported(String),
}

/// Lower a validated HIR [`Module`] to LLVM IR text (a `.ll` file body).
pub fn lower_module(module: &Module) -> Result<String, LowerError> {
    let mut function_sigs: HashMap<String, (Vec<Ty>, Ty)> = module
        .functions
        .iter()
        .map(|f| (f.name.clone(), (f.params.iter().map(|p| p.ty.clone()).collect(), f.ret_ty.clone())))
        .collect();
    // Imported functions are callable too -- their signature comes from the
    // `imports` declaration (hir::validate_linkage already confirmed it
    // matches the actual exporter before lowering ever runs).
    for import in &module.imports {
        function_sigs.insert(import.name.clone(), (import.params.clone(), import.ret_ty.clone()));
    }

    let struct_defs: HashMap<String, Vec<Param>> = module
        .structs
        .iter()
        .map(|d| (d.name.clone(), d.fields.clone()))
        .collect();

    let mut ctx = LowerCtx {
        string_constants: Vec::new(),
        function_sigs,
        struct_defs,
    };
    let mut function_bodies = String::new();

    for function in &module.functions {
        let is_exported = module.exports.iter().any(|name| name == &function.name);
        function_bodies.push_str(&lower_function(function, is_exported, &mut ctx)?);
        function_bodies.push('\n');
    }

    let mut out = String::new();
    out.push_str(&format!("; ModuleID = '{}'\n", module.name));

    // One named LLVM struct type per `StructDef`, emitted up front so every
    // later use (params, locals, other struct fields) can reference it by
    // name -- LLVM's textual IR resolves identified struct types regardless
    // of definition order, but emitting them first keeps the file readable
    // top-to-bottom the way a human would expect type declarations to come
    // before their uses.
    for def in &module.structs {
        let field_tys = def
            .fields
            .iter()
            .map(|f| map_ty(&f.ty))
            .collect::<Result<Vec<_>, LowerError>>()?
            .join(", ");
        out.push_str(&format!("%struct.{} = type {{ {field_tys} }}\n", def.name));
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
    // Backs the `exit(code)` intrinsic.
    out.push_str("declare void @exit(i32) noreturn\n");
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
    /// Struct name -> its fields in declaration order, the same order used
    /// for `%struct.Name`'s LLVM field indices -- `StructLit`/`FieldAccess`
    /// look a field's GEP index up here by name (input field order need not
    /// match this one; see `hir::validate`).
    struct_defs: HashMap<String, Vec<Param>>,
}

impl LowerCtx {
    fn intern_string(&mut self, value: &str) -> String {
        let id = self.string_constants.len();
        let name = format!(".str.{id}");
        let (escaped, len) = escape_llvm_string(value);
        self.string_constants.push((name.clone(), escaped, len));
        name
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

    let terminated = lower_stmts(
        &function.body,
        ctx,
        &mut instructions,
        &mut reg,
        &mut locals,
        is_entry,
        &function.ret_ty,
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
    let linkage = if is_entry || is_exported { "" } else { "internal " };

    Ok(format!(
        "define {linkage}{} @{}({param_list}) {{\nentry:\n{}\n}}\n",
        if is_entry { "i32".to_string() } else { map_ty(&function.ret_ty)? },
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
    instructions.push(format!("  {argc_matches} = icmp eq i32 %argc, {expected_argc}"));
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
    instructions.push("  call void @exit(i32 1)".to_string());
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
                    &param.name, i, "integer", &arg_str, &endptr_slot, ctx, instructions, reg,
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
                    &param.name, i, "float", &arg_str, &endptr_slot, ctx, instructions, reg,
                );
                ("double".to_string(), val)
            }
            _ => {
                return Err(LowerError::Unsupported(format!(
                    "`main` param `{}` has type {:?}, but only i64/f64/str CLI args are supported \
                     (hir::validate should have already rejected this)",
                    param.name, param.ty
                )))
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
    instructions.push(format!("  {parsed_ok} = icmp ne ptr {endptr_val}, {arg_str}"));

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
    instructions.push("  call void @exit(i32 1)".to_string());
    instructions.push("  unreachable".to_string());

    instructions.push(format!("{ok_label}:"));
}

/// Lower a straight-line sequence of statements into `instructions`.
/// Returns `true` if control can never fall through past the end of this
/// sequence (it always ends in a `return`) -- callers use this to stop
/// lowering anything that would follow, since LLVM requires exactly one
/// terminator per basic block and nothing after it.
///
/// `locals` is shared (not cloned) across nested blocks: `hir::validate`
/// already enforces that a `let` inside one branch isn't visible outside
/// it, so any HIR reaching this function is trusted to never reference a
/// branch-local variable from outside that branch. Lowering doesn't
/// re-derive that guarantee -- it assumes validated input, the same
/// division of responsibility used for type-checking.
fn lower_stmts(
    stmts: &[Stmt],
    ctx: &mut LowerCtx,
    instructions: &mut Vec<String>,
    reg: &mut usize,
    locals: &mut Locals,
    is_entry: bool,
    ret_ty: &Ty,
) -> Result<bool, LowerError> {
    for stmt in stmts {
        match stmt {
            Stmt::Expr { expr } => {
                if lower_stmt_expr(expr, ctx, instructions, reg, locals)? {
                    return Ok(true);
                }
            }
            Stmt::Return { value } => {
                instructions.push(lower_return(value, is_entry, ret_ty, ctx, reg, locals)?);
                return Ok(true);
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
            Stmt::If { cond, then, else_branch } => {
                let terminated =
                    lower_if(cond, then, else_branch, ctx, instructions, reg, locals, is_entry, ret_ty)?;
                if terminated {
                    return Ok(true);
                }
            }
            Stmt::While { cond, body } => {
                lower_while(cond, body, ctx, instructions, reg, locals, is_entry, ret_ty)?;
                // A while loop's condition can always be false on entry, so
                // it never unconditionally terminates the containing block.
            }
        }
    }
    Ok(false)
}

/// Lowers an `if`. Returns `true` if both branches unconditionally return
/// (so the merge block is unreachable and is not emitted at all).
#[allow(clippy::too_many_arguments)]
fn lower_if(
    cond: &Expr,
    then: &[Stmt],
    else_branch: &[Stmt],
    ctx: &mut LowerCtx,
    instructions: &mut Vec<String>,
    reg: &mut usize,
    locals: &mut Locals,
    is_entry: bool,
    ret_ty: &Ty,
) -> Result<bool, LowerError> {
    let cond_operand = lower_expr(cond, ctx, instructions, reg, locals)?;

    let id = next_id(reg);
    let then_label = format!("if.then.{id}");
    let else_label = format!("if.else.{id}");
    let merge_label = format!("if.merge.{id}");

    instructions.push(format!(
        "  br i1 {cond_operand}, label %{then_label}, label %{else_label}"
    ));

    instructions.push(format!("{then_label}:"));
    let then_terminated = lower_stmts(then, ctx, instructions, reg, locals, is_entry, ret_ty)?;
    if !then_terminated {
        instructions.push(format!("  br label %{merge_label}"));
    }

    instructions.push(format!("{else_label}:"));
    let else_terminated = lower_stmts(else_branch, ctx, instructions, reg, locals, is_entry, ret_ty)?;
    if !else_terminated {
        instructions.push(format!("  br label %{merge_label}"));
    }

    let both_terminated = then_terminated && else_terminated;
    if !both_terminated {
        instructions.push(format!("{merge_label}:"));
    }
    Ok(both_terminated)
}

/// Lowers a `while`. Always returns `Ok(())` -- unlike `if`, a loop can
/// always fall through immediately (the condition may be false on the
/// first check), so it never unconditionally terminates its block.
#[allow(clippy::too_many_arguments)]
fn lower_while(
    cond: &Expr,
    body: &[Stmt],
    ctx: &mut LowerCtx,
    instructions: &mut Vec<String>,
    reg: &mut usize,
    locals: &mut Locals,
    is_entry: bool,
    ret_ty: &Ty,
) -> Result<(), LowerError> {
    let id = next_id(reg);
    let cond_label = format!("while.cond.{id}");
    let body_label = format!("while.body.{id}");
    let end_label = format!("while.end.{id}");

    instructions.push(format!("  br label %{cond_label}"));
    instructions.push(format!("{cond_label}:"));
    let cond_operand = lower_expr(cond, ctx, instructions, reg, locals)?;
    instructions.push(format!(
        "  br i1 {cond_operand}, label %{body_label}, label %{end_label}"
    ));

    instructions.push(format!("{body_label}:"));
    let body_terminated = lower_stmts(body, ctx, instructions, reg, locals, is_entry, ret_ty)?;
    if !body_terminated {
        instructions.push(format!("  br label %{cond_label}"));
    }

    instructions.push(format!("{end_label}:"));
    Ok(())
}

/// Lowers a `Stmt::Expr`'s expression -- either `print(...)` or
/// `exit(...)`, the only two expressions the language currently allows to
/// appear as a bare statement. Returns `true` if this statement
/// unconditionally terminates the current basic block (only `exit` does
/// this -- mirrors `Stmt::Return`'s `true` in `lower_stmts`), `false`
/// otherwise, so callers know whether to keep lowering the rest of the
/// containing statement list.
fn lower_stmt_expr(
    expr: &Expr,
    ctx: &mut LowerCtx,
    instructions: &mut Vec<String>,
    reg: &mut usize,
    locals: &Locals,
) -> Result<bool, LowerError> {
    match expr {
        Expr::Call { callee, args, .. } if callee == PRINT_INTRINSIC => {
            if args.len() != 1 {
                return Err(LowerError::Unsupported(format!(
                    "print called with {} arguments; expected 1",
                    args.len()
                )));
            }
            let arg = &args[0];
            match arg.ty() {
                Ty::Str => lower_print_piece(arg, ctx, instructions, reg, locals)?,
                Ty::I64 => {
                    let operand = lower_expr(arg, ctx, instructions, reg, locals)?;
                    instructions.push(format!(
                        "  call i32 (ptr, ...) @printf(ptr @.fmt.i64, i64 {operand})"
                    ));
                }
                Ty::F64 => {
                    let operand = lower_expr(arg, ctx, instructions, reg, locals)?;
                    instructions.push(format!(
                        "  call i32 (ptr, ...) @printf(ptr @.fmt.f64, double {operand})"
                    ));
                }
                other => {
                    return Err(LowerError::Unsupported(format!(
                        "print does not support arguments of type {other:?}"
                    )))
                }
            }
            Ok(false)
        }
        Expr::Call { callee, args, .. } if callee == EXIT_INTRINSIC => {
            if args.len() != 1 {
                return Err(LowerError::Unsupported(format!(
                    "exit called with {} arguments; expected 1",
                    args.len()
                )));
            }
            let operand = lower_expr(&args[0], ctx, instructions, reg, locals)?;
            let code = next_reg(reg);
            instructions.push(format!("  {code} = trunc i64 {operand} to i32"));
            instructions.push(format!("  call void @exit(i32 {code})"));
            instructions.push("  unreachable".to_string());
            Ok(true)
        }
        other => Err(LowerError::Unsupported(format!(
            "expression statement `{other:?}` not yet supported"
        ))),
    }
}

/// Lowers one `str`-typed piece of a `print` call's argument -- a bare
/// string literal, or (recursively) a `Concat`/`to_str` tree -- into one or
/// more `printf` calls, left to right, with no intermediate `str` value
/// ever materialized. This is the lowering side of `hir::validate`'s
/// `in_print_arg` restriction: nothing reaches here except what that check
/// already allowed.
fn lower_print_piece(
    expr: &Expr,
    ctx: &mut LowerCtx,
    instructions: &mut Vec<String>,
    reg: &mut usize,
    locals: &Locals,
) -> Result<(), LowerError> {
    match expr {
        Expr::StrLit { value, .. } => {
            let name = ctx.intern_string(value);
            instructions.push(format!(
                "  call i32 (ptr, ...) @printf(ptr @.fmt.s, ptr @{name})"
            ));
            Ok(())
        }
        Expr::Binary { op: BinOp::Concat, lhs, rhs, .. } => {
            lower_print_piece(lhs, ctx, instructions, reg, locals)?;
            lower_print_piece(rhs, ctx, instructions, reg, locals)
        }
        Expr::Call { callee, args, .. } if callee == TO_STR_INTRINSIC => {
            lower_to_str_piece(&args[0], ctx, instructions, reg, locals)
        }
        // Any other str-typed expression (a variable, a CLI-sourced main
        // param, a field access, ...) -- str values are ordinary operands
        // now (see `Ty::Str` comparison support), so print just needs to
        // load/compute the pointer and hand it to printf like any other
        // scalar argument; only `Concat`/`to_str` get the special
        // no-materialization treatment above.
        other => {
            let operand = lower_expr(other, ctx, instructions, reg, locals)?;
            instructions.push(format!(
                "  call i32 (ptr, ...) @printf(ptr @.fmt.s, ptr {operand})"
            ));
            Ok(())
        }
    }
}

/// Lowers `to_str`'s argument straight into a `printf` call -- never a real
/// runtime `str` value. Numeric types reuse the existing `%lld`/`%f`
/// format globals; `bool` has no printf format, so it branches on the
/// value and prints one of two interned string globals, same basic-block
/// discipline as `lower_if`.
fn lower_to_str_piece(
    arg: &Expr,
    ctx: &mut LowerCtx,
    instructions: &mut Vec<String>,
    reg: &mut usize,
    locals: &Locals,
) -> Result<(), LowerError> {
    match arg.ty() {
        Ty::I64 => {
            let operand = lower_expr(arg, ctx, instructions, reg, locals)?;
            instructions.push(format!(
                "  call i32 (ptr, ...) @printf(ptr @.fmt.i64, i64 {operand})"
            ));
            Ok(())
        }
        Ty::F64 => {
            let operand = lower_expr(arg, ctx, instructions, reg, locals)?;
            instructions.push(format!(
                "  call i32 (ptr, ...) @printf(ptr @.fmt.f64, double {operand})"
            ));
            Ok(())
        }
        Ty::Bool => {
            let operand = lower_expr(arg, ctx, instructions, reg, locals)?;
            let id = next_id(reg);
            let true_label = format!("to_str.true.{id}");
            let false_label = format!("to_str.false.{id}");
            let done_label = format!("to_str.done.{id}");
            let true_str = ctx.intern_string("true");
            let false_str = ctx.intern_string("false");

            instructions.push(format!(
                "  br i1 {operand}, label %{true_label}, label %{false_label}"
            ));
            instructions.push(format!("{true_label}:"));
            instructions.push(format!(
                "  call i32 (ptr, ...) @printf(ptr @.fmt.s, ptr @{true_str})"
            ));
            instructions.push(format!("  br label %{done_label}"));
            instructions.push(format!("{false_label}:"));
            instructions.push(format!(
                "  call i32 (ptr, ...) @printf(ptr @.fmt.s, ptr @{false_str})"
            ));
            instructions.push(format!("  br label %{done_label}"));
            instructions.push(format!("{done_label}:"));
            Ok(())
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
            let llvm_ty = if is_entry { "i32".to_string() } else { map_ty(ret_ty)? };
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
            if lhs.ty() == Ty::Str {
                return lower_str_comparison(*op, &l, &r, instructions, reg);
            }
            let instr = binary_instruction(*op, &lhs.ty(), &l, &r)?;
            let dest = next_reg(reg);
            instructions.push(format!("  {dest} = {instr}"));
            Ok(dest)
        }
        Expr::Call { callee, args, .. } => {
            if callee == PRINT_INTRINSIC {
                return Err(LowerError::Unsupported(
                    "print() may only appear as a top-level statement".to_string(),
                ));
            }
            let (param_tys, ret_ty) = ctx.function_sigs.get(callee).cloned().ok_or_else(|| {
                LowerError::Unsupported(format!("call to unknown function `{callee}` during lowering"))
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
            instructions.push(format!("  {dest} = call {llvm_ret_ty} @{callee}({joined_args})"));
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
            instructions.push(format!("  store {array_llvm_ty} {array_operand}, ptr {temp_ptr}"));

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
            instructions.push(format!("  {below_len} = icmp slt i64 {index_operand}, {len}"));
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
        Expr::StructLit { name, fields, ty } => {
            // Like `Index`, a struct field needs an address for `getelementptr`
            // -- alloca a temp slot, store each field into it, then load the
            // whole aggregate back out as the SSA value this expression
            // produces (the same "spill for addressing, then reload" shape
            // `Index` uses for reading, just building instead of reading).
            let struct_llvm_ty = map_ty(ty)?;
            let field_defs = ctx.struct_defs.get(name).cloned().ok_or_else(|| {
                LowerError::Unsupported(format!("struct `{name}` not found during lowering"))
            })?;

            let temp_ptr = next_reg(reg);
            instructions.push(format!("  {temp_ptr} = alloca {struct_llvm_ty}"));

            for field_init in fields {
                let idx = field_defs.iter().position(|f| f.name == field_init.name).ok_or_else(|| {
                    LowerError::Unsupported(format!(
                        "struct `{name}` has no field `{}` during lowering",
                        field_init.name
                    ))
                })?;
                let field_llvm_ty = map_ty(&field_defs[idx].ty)?;
                let value_operand = lower_expr(&field_init.value, ctx, instructions, reg, locals)?;
                let field_ptr = next_reg(reg);
                instructions.push(format!(
                    "  {field_ptr} = getelementptr {struct_llvm_ty}, ptr {temp_ptr}, i32 0, i32 {idx}"
                ));
                instructions.push(format!("  store {field_llvm_ty} {value_operand}, ptr {field_ptr}"));
            }

            let dest = next_reg(reg);
            instructions.push(format!("  {dest} = load {struct_llvm_ty}, ptr {temp_ptr}"));
            Ok(dest)
        }
        Expr::FieldAccess { base, field, ty } => {
            let Ty::Struct(struct_name) = base.ty() else {
                return Err(LowerError::Unsupported(
                    "field access base declared as a non-struct type during lowering".to_string(),
                ));
            };
            let field_defs = ctx.struct_defs.get(&struct_name).cloned().ok_or_else(|| {
                LowerError::Unsupported(format!("struct `{struct_name}` not found during lowering"))
            })?;
            let idx = field_defs.iter().position(|f| &f.name == field).ok_or_else(|| {
                LowerError::Unsupported(format!(
                    "struct `{struct_name}` has no field `{field}` during lowering"
                ))
            })?;

            let struct_llvm_ty = map_ty(&base.ty())?;
            let field_llvm_ty = map_ty(ty)?;
            let base_operand = lower_expr(base, ctx, instructions, reg, locals)?;

            // Same "spill an SSA aggregate to a temp slot so GEP has an
            // address" move `Index` uses for arrays.
            let temp_ptr = next_reg(reg);
            instructions.push(format!("  {temp_ptr} = alloca {struct_llvm_ty}"));
            instructions.push(format!("  store {struct_llvm_ty} {base_operand}, ptr {temp_ptr}"));

            let field_ptr = next_reg(reg);
            instructions.push(format!(
                "  {field_ptr} = getelementptr {struct_llvm_ty}, ptr {temp_ptr}, i32 0, i32 {idx}"
            ));
            let dest = next_reg(reg);
            instructions.push(format!("  {dest} = load {field_llvm_ty}, ptr {field_ptr}"));
            Ok(dest)
        }
    }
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
            )))
        }
    };
    let cmp = next_reg(reg);
    instructions.push(format!("  {cmp} = call i32 @strcmp(ptr {l}, ptr {r})"));
    let dest = next_reg(reg);
    instructions.push(format!("  {dest} = icmp {predicate} i32 {cmp}, 0"));
    Ok(dest)
}

fn binary_instruction(op: BinOp, ty: &Ty, l: &str, r: &str) -> Result<String, LowerError> {
    let llvm_ty = map_ty(ty)?;
    let instr = match (op, ty) {
        (BinOp::Add, Ty::I64) => format!("add {llvm_ty} {l}, {r}"),
        (BinOp::Add, Ty::F64) => format!("fadd {llvm_ty} {l}, {r}"),
        (BinOp::Sub, Ty::I64) => format!("sub {llvm_ty} {l}, {r}"),
        (BinOp::Sub, Ty::F64) => format!("fsub {llvm_ty} {l}, {r}"),
        (BinOp::Mul, Ty::I64) => format!("mul {llvm_ty} {l}, {r}"),
        (BinOp::Mul, Ty::F64) => format!("fmul {llvm_ty} {l}, {r}"),
        (BinOp::Div, Ty::I64) => format!("sdiv {llvm_ty} {l}, {r}"),
        (BinOp::Div, Ty::F64) => format!("fdiv {llvm_ty} {l}, {r}"),
        (BinOp::Rem, Ty::I64) => format!("srem {llvm_ty} {l}, {r}"),
        (BinOp::Rem, Ty::F64) => format!("frem {llvm_ty} {l}, {r}"),
        (BinOp::And, Ty::Bool) => format!("and {llvm_ty} {l}, {r}"),
        (BinOp::Or, Ty::Bool) => format!("or {llvm_ty} {l}, {r}"),
        (BinOp::Eq, Ty::I64) => format!("icmp eq {llvm_ty} {l}, {r}"),
        (BinOp::Ne, Ty::I64) => format!("icmp ne {llvm_ty} {l}, {r}"),
        (BinOp::Lt, Ty::I64) => format!("icmp slt {llvm_ty} {l}, {r}"),
        (BinOp::Le, Ty::I64) => format!("icmp sle {llvm_ty} {l}, {r}"),
        (BinOp::Gt, Ty::I64) => format!("icmp sgt {llvm_ty} {l}, {r}"),
        (BinOp::Ge, Ty::I64) => format!("icmp sge {llvm_ty} {l}, {r}"),
        (BinOp::Eq, Ty::F64) => format!("fcmp oeq {llvm_ty} {l}, {r}"),
        (BinOp::Ne, Ty::F64) => format!("fcmp one {llvm_ty} {l}, {r}"),
        (BinOp::Lt, Ty::F64) => format!("fcmp olt {llvm_ty} {l}, {r}"),
        (BinOp::Le, Ty::F64) => format!("fcmp ole {llvm_ty} {l}, {r}"),
        (BinOp::Gt, Ty::F64) => format!("fcmp ogt {llvm_ty} {l}, {r}"),
        (BinOp::Ge, Ty::F64) => format!("fcmp oge {llvm_ty} {l}, {r}"),
        (op, ty) => {
            return Err(LowerError::Unsupported(format!(
                "operator `{op:?}` is not supported for operand type {ty:?}"
            )))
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

/// Maps a `Ty` to its LLVM type. `Ty::Array { elem, len }` maps to LLVM's
/// own fixed-size array type, `[len x elem]`, recursively -- no allocator
/// involved, since it's a plain aggregate type like any struct/array in
/// LLVM.
fn map_ty(ty: &Ty) -> Result<String, LowerError> {
    match ty {
        Ty::I64 => Ok("i64".to_string()),
        Ty::F64 => Ok("double".to_string()),
        Ty::Bool => Ok("i1".to_string()),
        Ty::Str => Ok("ptr".to_string()),
        Ty::Unit => Ok("void".to_string()),
        Ty::Array { elem, len } => Ok(format!("[{len} x {}]", map_ty(elem)?)),
        Ty::Struct(name) => Ok(format!("%struct.{name}")),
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
        let module = fixture_module("hello_world.json");
        let first = lower_module(&module).expect("should lower");
        let second = lower_module(&module).expect("should lower");
        assert_eq!(first, second);
    }

    #[test]
    fn lowered_ir_contains_the_expected_printf_call() {
        let module = fixture_module("hello_world.json");
        let ir = lower_module(&module).expect("should lower");

        assert!(ir.contains("declare i32 @printf(ptr, ...)"));
        assert!(ir.contains("define i32 @main()"));
        assert!(ir.contains("call i32 (ptr, ...) @printf(ptr @.fmt.s, ptr @.str.0)"));
        assert!(ir.contains("Hello, world!"));
        assert!(ir.contains("trunc i64 0 to i32"));
        assert!(ir.contains("ret i32 %t0"));
    }

    #[test]
    fn unsupported_return_shape_is_rejected_not_panicked() {
        let module = Module {
            name: "bad".to_string(),
            exports: vec![],
            imports: vec![],
            structs: vec![],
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

    #[test]
    fn structs_fixture_lowers_via_named_type_alloca_gep_and_no_malloc() {
        let module = fixture_module("structs.json");
        let ir = lower_module(&module).expect("should lower");

        assert!(ir.contains("%struct.Point = type { i64, i64 }"));
        assert!(ir.contains("%struct.Line = type { %struct.Point, %struct.Point, [2 x i64] }"));
        assert!(ir.contains("alloca %struct.Point"));
        assert!(ir.contains("getelementptr %struct.Point, ptr"));
        assert!(!ir.contains("malloc"));
    }

    #[test]
    fn lowering_a_struct_fixture_twice_is_byte_identical() {
        let module = fixture_module("structs.json");
        let first = lower_module(&module).expect("should lower");
        let second = lower_module(&module).expect("should lower");
        assert_eq!(first, second);
    }

    #[test]
    fn arithmetic_fixture_lowers_deterministically() {
        let module = fixture_module("arithmetic.json");
        let ir = lower_module(&module).expect("should lower");
        assert!(ir.contains("add i64"));
        assert!(ir.contains("mul i64"));
        assert!(ir.contains("alloca i64"));
        assert!(ir.contains("call i32 (ptr, ...) @printf(ptr @.fmt.i64,"));
    }

    #[test]
    fn fizzbuzz_fixture_lowers_to_valid_basic_block_structure() {
        let module = fixture_module("fizzbuzz.json");
        let ir = lower_module(&module).expect("should lower");

        // A while loop's three labels and its back-edge.
        assert!(ir.contains("while.cond."));
        assert!(ir.contains("while.body."));
        assert!(ir.contains("while.end."));
        assert!(ir.contains("br label %while.cond."));

        // Nested if/else emit their own then/else/merge labels.
        assert!(ir.contains("if.then."));
        assert!(ir.contains("if.else."));
        assert!(ir.contains("if.merge."));
    }

    #[test]
    fn string_ops_fixture_lowers_concat_and_to_str_to_a_printf_sequence() {
        let module = fixture_module("string_ops.json");
        let ir = lower_module(&module).expect("should lower");

        // "Sum: " concat to_str(sum) concat "\n" flattens into three printf
        // calls -- one per leaf -- with no intermediate string value.
        assert!(ir.contains("Sum: "));
        assert!(ir.contains("call i32 (ptr, ...) @printf(ptr @.fmt.i64,"));

        // to_str(bool) has no printf format -- it branches and prints one of
        // two interned string globals, same shape as `if` lowering.
        assert!(ir.contains("to_str.true."));
        assert!(ir.contains("to_str.false."));
        assert!(ir.contains("to_str.done."));
        assert!(ir.contains("true"));
        assert!(ir.contains("false"));

        // No heap allocation anywhere -- string building is entirely a
        // sequence of printf calls against interned globals and stack values.
        assert!(!ir.contains("malloc"));
    }

    #[test]
    fn arrays_fixture_lowers_via_insertvalue_getelementptr_and_a_bounds_trap() {
        let module = fixture_module("arrays.json");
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

        // No heap allocation -- arrays are stack-only aggregate values.
        assert!(!ir.contains("malloc"));
    }

    #[test]
    fn return_inside_if_inside_while_has_no_instructions_after_a_terminator() {
        let module = fixture_module("return_in_nested_while.json");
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
        assert_eq!(
            binary_instruction(BinOp::And, &Ty::Bool, "%t0", "%t1").unwrap(),
            "and i1 %t0, %t1"
        );
    }

    #[test]
    fn unsupported_operator_type_combination_is_rejected() {
        let err = binary_instruction(BinOp::And, &Ty::I64, "%t0", "%t1")
            .expect_err("`and` on i64 should be unsupported");
        assert!(matches!(err, LowerError::Unsupported(_)));
    }
}
