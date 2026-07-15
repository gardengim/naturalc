//! HIR to LLVM IR (text) lowering.
//!
//! Supports what the current HIR can express: zero-parameter functions
//! whose bodies are straight-line sequences of `print(...)` calls, `let`
//! declarations, assignments, and a terminating return. Arithmetic,
//! comparison, and logical binary operators are lowered for `i64`/`f64`/
//! `bool` operands. Control flow, user-defined function calls, and function
//! parameters are added in later tasks and rejected here with
//! [`LowerError::Unsupported`] rather than silently mis-lowered.

use std::collections::HashMap;

use thiserror::Error;

use crate::hir::{BinOp, Expr, Function, Module, Stmt, Ty, PRINT_INTRINSIC};

/// Errors produced while lowering HIR to LLVM IR text.
#[derive(Debug, Error)]
pub enum LowerError {
    #[error("lowering not yet implemented: {0}")]
    Unsupported(String),
}

/// Lower a validated HIR [`Module`] to LLVM IR text (a `.ll` file body).
pub fn lower_module(module: &Module) -> Result<String, LowerError> {
    let mut ctx = LowerCtx::default();
    let mut function_bodies = String::new();

    for function in &module.functions {
        function_bodies.push_str(&lower_function(function, &mut ctx)?);
        function_bodies.push('\n');
    }

    let mut out = String::new();
    out.push_str(&format!("; ModuleID = '{}'\n", module.name));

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

    out.push_str("\ndeclare i32 @printf(ptr, ...)\n\n");
    out.push_str(&function_bodies);
    Ok(out)
}

#[derive(Default)]
struct LowerCtx {
    /// (global name, escaped byte content, byte length including the null
    /// terminator) for every string literal encountered, in encounter order.
    string_constants: Vec<(String, String, usize)>,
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

fn lower_function(function: &Function, ctx: &mut LowerCtx) -> Result<String, LowerError> {
    if !function.params.is_empty() {
        return Err(LowerError::Unsupported(format!(
            "function `{}` has parameters; not yet supported",
            function.name
        )));
    }

    let is_entry = function.name == "main";

    let mut instructions = Vec::new();
    let mut reg = 0usize;
    let mut locals: Locals = HashMap::new();
    let mut terminated = false;

    for stmt in &function.body {
        match stmt {
            Stmt::Expr { expr } => {
                lower_print_call(expr, ctx, &mut instructions, &mut reg, &locals)?;
            }
            Stmt::Return { value } => {
                instructions.push(lower_return(value, is_entry, function.ret_ty, &mut reg, &locals)?);
                terminated = true;
            }
            Stmt::Let { name, ty, value } => {
                let operand = lower_expr(value, &mut instructions, &mut reg, &locals)?;
                let llvm_ty = map_ty(*ty);
                let ptr_reg = next_reg(&mut reg);
                instructions.push(format!("  {ptr_reg} = alloca {llvm_ty}"));
                instructions.push(format!("  store {llvm_ty} {operand}, ptr {ptr_reg}"));
                locals.insert(name.clone(), (ptr_reg, *ty));
            }
            Stmt::Assign { name, value } => {
                let operand = lower_expr(value, &mut instructions, &mut reg, &locals)?;
                let (ptr_reg, ty) = locals.get(name).cloned().ok_or_else(|| {
                    LowerError::Unsupported(format!(
                        "assignment to unknown variable `{name}` during lowering"
                    ))
                })?;
                let llvm_ty = map_ty(ty);
                instructions.push(format!("  store {llvm_ty} {operand}, ptr {ptr_reg}"));
            }
        }
    }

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

    Ok(format!(
        "define {} @{}() {{\nentry:\n{}\n}}\n",
        if is_entry { "i32" } else { map_ty(function.ret_ty) },
        function.name,
        instructions.join("\n")
    ))
}

fn lower_print_call(
    expr: &Expr,
    ctx: &mut LowerCtx,
    instructions: &mut Vec<String>,
    reg: &mut usize,
    locals: &Locals,
) -> Result<(), LowerError> {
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
                Ty::Str => {
                    let Expr::StrLit { value, .. } = arg else {
                        return Err(LowerError::Unsupported(
                            "print(str) only supports a literal string argument".to_string(),
                        ));
                    };
                    let name = ctx.intern_string(value);
                    instructions.push(format!(
                        "  call i32 (ptr, ...) @printf(ptr @.fmt.s, ptr @{name})"
                    ));
                }
                Ty::I64 => {
                    let operand = lower_expr(arg, instructions, reg, locals)?;
                    instructions.push(format!(
                        "  call i32 (ptr, ...) @printf(ptr @.fmt.i64, i64 {operand})"
                    ));
                }
                Ty::F64 => {
                    let operand = lower_expr(arg, instructions, reg, locals)?;
                    instructions.push(format!(
                        "  call i32 (ptr, ...) @printf(ptr @.fmt.f64, double {operand})"
                    ));
                }
                other => {
                    return Err(LowerError::Unsupported(format!(
                        "print does not support arguments of type {other:?}"
                    )));
                }
            }
            Ok(())
        }
        other => Err(LowerError::Unsupported(format!(
            "expression statement `{other:?}` not yet supported"
        ))),
    }
}

fn lower_return(
    value: &Option<Expr>,
    is_entry: bool,
    ret_ty: Ty,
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
            let operand = lower_expr(expr, &mut instructions, reg, locals)?;
            let final_operand = if is_entry {
                let truncated = next_reg(reg);
                instructions.push(format!("  {truncated} = trunc i64 {operand} to i32"));
                truncated
            } else {
                operand
            };
            let llvm_ty = if is_entry { "i32" } else { map_ty(ret_ty) };
            instructions.push(format!("  ret {llvm_ty} {final_operand}"));
            Ok(instructions.join("\n"))
        }
    }
}

fn lower_expr(
    expr: &Expr,
    instructions: &mut Vec<String>,
    reg: &mut usize,
    locals: &Locals,
) -> Result<String, LowerError> {
    match expr {
        Expr::IntLit { value, .. } => Ok(value.to_string()),
        Expr::FloatLit { value, .. } => Ok(format_f64_literal(*value)),
        Expr::BoolLit { value, .. } => Ok(if *value { "1" } else { "0" }.to_string()),
        Expr::StrLit { .. } => Err(LowerError::Unsupported(
            "string literals may only appear as the argument to `print`".to_string(),
        )),
        Expr::Var { name, .. } => {
            let (ptr, var_ty) = locals.get(name).ok_or_else(|| {
                LowerError::Unsupported(format!("variable `{name}` not found during lowering"))
            })?;
            let llvm_ty = map_ty(*var_ty);
            let dest = next_reg(reg);
            instructions.push(format!("  {dest} = load {llvm_ty}, ptr {ptr}"));
            Ok(dest)
        }
        Expr::Binary { op, lhs, rhs, .. } => {
            let l = lower_expr(lhs, instructions, reg, locals)?;
            let r = lower_expr(rhs, instructions, reg, locals)?;
            let instr = binary_instruction(*op, lhs.ty(), &l, &r)?;
            let dest = next_reg(reg);
            instructions.push(format!("  {dest} = {instr}"));
            Ok(dest)
        }
        Expr::Call { .. } => Err(LowerError::Unsupported(
            "function calls are only supported as top-level print statements".to_string(),
        )),
    }
}

fn binary_instruction(op: BinOp, ty: Ty, l: &str, r: &str) -> Result<String, LowerError> {
    let llvm_ty = map_ty(ty);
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

/// Register names are prefixed (`%t0`, `%t1`, ...) rather than bare numbers.
/// LLVM's textual IR requires purely numeric unnamed registers (`%0`, `%1`,
/// ...) to be assigned in strict, gap-free order matching every implicit
/// value slot in the function; a letter prefix makes them "named" values
/// instead, which carry no such ordering constraint.
fn next_reg(reg: &mut usize) -> String {
    let name = format!("%t{reg}");
    *reg += 1;
    name
}

fn map_ty(ty: Ty) -> &'static str {
    match ty {
        Ty::I64 => "i64",
        Ty::F64 => "double",
        Ty::Bool => "i1",
        Ty::Str => "ptr",
        Ty::Unit => "void",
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
            functions: vec![Function {
                name: "main".to_string(),
                params: vec![],
                ret_ty: Ty::I64,
                exported: true,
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
    fn arithmetic_fixture_lowers_deterministically() {
        let module = fixture_module("arithmetic.json");
        let ir = lower_module(&module).expect("should lower");
        assert!(ir.contains("add i64"));
        assert!(ir.contains("mul i64"));
        assert!(ir.contains("alloca i64"));
        assert!(ir.contains("call i32 (ptr, ...) @printf(ptr @.fmt.i64,"));
    }

    #[test]
    fn binary_instruction_selects_expected_opcodes() {
        assert_eq!(
            binary_instruction(BinOp::Add, Ty::I64, "%t0", "%t1").unwrap(),
            "add i64 %t0, %t1"
        );
        assert_eq!(
            binary_instruction(BinOp::Div, Ty::I64, "%t0", "%t1").unwrap(),
            "sdiv i64 %t0, %t1"
        );
        assert_eq!(
            binary_instruction(BinOp::Rem, Ty::I64, "%t0", "%t1").unwrap(),
            "srem i64 %t0, %t1"
        );
        assert_eq!(
            binary_instruction(BinOp::Add, Ty::F64, "%t0", "%t1").unwrap(),
            "fadd double %t0, %t1"
        );
        assert_eq!(
            binary_instruction(BinOp::Lt, Ty::I64, "%t0", "%t1").unwrap(),
            "icmp slt i64 %t0, %t1"
        );
        assert_eq!(
            binary_instruction(BinOp::And, Ty::Bool, "%t0", "%t1").unwrap(),
            "and i1 %t0, %t1"
        );
    }

    #[test]
    fn unsupported_operator_type_combination_is_rejected() {
        let err = binary_instruction(BinOp::And, Ty::I64, "%t0", "%t1")
            .expect_err("`and` on i64 should be unsupported");
        assert!(matches!(err, LowerError::Unsupported(_)));
    }
}
