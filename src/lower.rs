//! HIR to LLVM IR (text) lowering.
//!
//! v0 supports exactly what the current HIR can express: a zero-parameter
//! function body consisting of `print(<string literal>)` statements
//! followed by a single integer-literal (or void) return. Anything wider
//! (arithmetic, control flow, user function calls, ...) is added in later
//! tasks and rejected here with [`LowerError::Unsupported`] rather than
//! silently mis-lowered.

use thiserror::Error;

use crate::hir::{Expr, Function, Module, Stmt, Ty, PRINT_INTRINSIC};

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

    // Shared format string backing the `print` intrinsic: printf("%s", s)
    // rather than printf(s) directly, so a literal containing '%' can never
    // be misinterpreted as a format specifier.
    let (fmt_escaped, fmt_len) = escape_llvm_string("%s");
    out.push_str(&format!(
        "@.fmt.s = private unnamed_addr constant [{fmt_len} x i8] c\"{fmt_escaped}\"\n"
    ));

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

fn lower_function(function: &Function, ctx: &mut LowerCtx) -> Result<String, LowerError> {
    if !function.params.is_empty() {
        return Err(LowerError::Unsupported(format!(
            "function `{}` has parameters; not yet supported",
            function.name
        )));
    }

    let is_entry = function.name == "main";
    let llvm_ret_ty = if is_entry { "i32" } else { map_ty(function.ret_ty) };

    let mut instructions = Vec::new();
    let mut terminated = false;

    for stmt in &function.body {
        match stmt {
            Stmt::Expr { expr } => {
                instructions.push(lower_print_call(expr, ctx)?);
            }
            Stmt::Return { value } => {
                instructions.push(lower_return(value, is_entry, function.ret_ty)?);
                terminated = true;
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
        "define {llvm_ret_ty} @{}() {{\nentry:\n{}\n}}\n",
        function.name,
        instructions.join("\n")
    ))
}

fn lower_print_call(expr: &Expr, ctx: &mut LowerCtx) -> Result<String, LowerError> {
    match expr {
        Expr::Call { callee, args, .. } if callee == PRINT_INTRINSIC => {
            if args.len() != 1 {
                return Err(LowerError::Unsupported(format!(
                    "print called with {} arguments; expected 1",
                    args.len()
                )));
            }
            match &args[0] {
                Expr::StrLit { value, .. } => {
                    let name = ctx.intern_string(value);
                    Ok(format!("  call i32 (ptr, ...) @printf(ptr @.fmt.s, ptr @{name})"))
                }
                other => Err(LowerError::Unsupported(format!(
                    "print argument `{other:?}` not yet supported"
                ))),
            }
        }
        other => Err(LowerError::Unsupported(format!(
            "expression statement `{other:?}` not yet supported"
        ))),
    }
}

fn lower_return(value: &Option<Expr>, is_entry: bool, ret_ty: Ty) -> Result<String, LowerError> {
    match value {
        None => Ok("  ret void".to_string()),
        Some(Expr::IntLit { value, .. }) => {
            let llvm_ty = if is_entry { "i32" } else { map_ty(ret_ty) };
            Ok(format!("  ret {llvm_ty} {value}"))
        }
        Some(other) => Err(LowerError::Unsupported(format!(
            "return value `{other:?}` not yet supported"
        ))),
    }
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

    fn hello_world_module() -> Module {
        let json = std::fs::read_to_string("tests/fixtures/hello_world.json")
            .expect("fixture should exist");
        hir::parse_module(&json).expect("fixture should validate")
    }

    #[test]
    fn lowering_the_same_module_twice_is_byte_identical() {
        let module = hello_world_module();
        let first = lower_module(&module).expect("should lower");
        let second = lower_module(&module).expect("should lower");
        assert_eq!(first, second);
    }

    #[test]
    fn lowered_ir_contains_the_expected_printf_call() {
        let module = hello_world_module();
        let ir = lower_module(&module).expect("should lower");

        assert!(ir.contains("declare i32 @printf(ptr, ...)"));
        assert!(ir.contains("define i32 @main()"));
        assert!(ir.contains("call i32 (ptr, ...) @printf(ptr @.fmt.s, ptr @.str.0)"));
        assert!(ir.contains("Hello, world!"));
        assert!(ir.contains("ret i32 0"));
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
}
