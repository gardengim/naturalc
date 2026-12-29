//! The system prompt shared by every provider frontend, and the response
//! envelope it asks the model to produce.
//!
//! Every provider embeds [`build_system_prompt`] as its `system`/instruction
//! field verbatim (see `claude.rs`, `openai.rs`, `gemini.rs`) so the
//! contract -- schema, typing rules, diagnostics policy -- is defined once.
//! [`parse_envelope`] is the matching reader: it expects the model's reply
//! to be a single JSON object `{"diagnostics": [...], "hir": {...}}`, not a
//! bare [`Module`], so a model can flag a problem (ambiguity, nonsense
//! input) in-band alongside best-effort HIR.

use serde::Deserialize;

use crate::diag::Diagnostic;
use crate::hir::{self, Module, ModuleSkeleton};
#[cfg(test)]
use crate::hir::{BinOp, Expr, FieldInit, Function, Param, Stmt, Ty, UnaryOp};

use super::FrontendError;

/// The contract every provider frontend gives the model. Kept in sync with
/// `hir.rs` by the exhaustive `*_kind_name` matches below -- see
/// `prompt_mentions_every_hir_node_kind` in this module's tests, which
/// fails if a variant is added to `hir.rs` and this text isn't updated to
/// match.
const SYSTEM_PROMPT_TEMPLATE: &str = r#"You are the front end of naturalc: you translate a plain-English or pseudocode program description into strongly typed HIR (JSON) that a deterministic backend compiles to a native binary.

Reply with exactly one JSON object, nothing else -- no markdown fences, no prose around it:

{
  "diagnostics": [ { "severity": "warning" | "error", "message": "...", "line": <integer, optional> }, ... ],
  "hir": { ... }
}

"diagnostics": always present ([] if none). Choose the bucket by cause, not by whether you can produce HIR:
  - warning -- underspecified: a detail is missing (a number, a default), no stated rule conflicts. Assume a reasonable value and state it.
  - error -- self-contradictory: the input's own rules conflict (same case mapped to two incompatible outcomes; one part contradicts another). Name the conflict; do not pick a side and call it a "warning".
  - error -- incomprehensible/inexpressible: cannot become a program, or needs something this language can't express.
On any error, still emit a valid placeholder "hir" (a `main` returning 0); compilation stops on the error regardless. "line" is optional: the 1-indexed input line if you can point at the issue, omit rather than guess.

"hir" is a complete, valid Module matching the schema below exactly. Every object is JSON; extra fields are rejected -- add nothing not listed.

Each file is generated in two passes; the per-call instruction says which:
  - Pass 1 (skeleton): when told "Respond with ONLY the skeleton envelope", reply `{ "diagnostics": [...], "skeleton": {...} }`. "skeleton" is a Module except every "functions" entry is `{ "name": string, "params": [Param], "ret_ty": Ty, "doc": string }` -- signature only, NO "body" field anywhere. "exports"/"imports"/"adts" unchanged. Fill "doc" (one line: what it does, what its params mean) for every exported function -- it is the ONLY thing another file's Pass 2 sees about it; "" is fine for a non-exported one.
  - Pass 2 (default; the rest of this prompt): reply the full "hir" envelope. You may also get a block "Other modules already confirmed in this compile" -- other files' skeletons, final for this compile, each with its author's "doc". Read a function's "doc" for its real name and behavior before calling it; do not guess a name. Treat every name/params/ret_ty there as fixed: to call one, declare it in "imports" with that exact signature (copy the name verbatim), and never redeclare a function of that name yourself.

Module: { "name": string, "exports": [string], "imports": [Import], "adts": [AdtDef], "functions": [Function] }
  - "name": reflect this file's content (its main function or topic); it need not be "main". A pure library/helper file (no top-level "when run, do X") is named for what it provides.
  - "exports": names of functions other modules may call. [] for a single-file program.
  - "imports": functions this module calls that live in another module (see Import). [] unless the input describes multiple files.
  - "adts": named algebraic data types used here (see AdtDef). [] unless the input describes a record/struct or a choice between named shapes.

Import: { "name": string, "params": [Ty], "ret_ty": Ty } -- an externally defined function's signature so it can be called. Cross-module linkage is resolved by the compiler, not you.

Function: { "name": string, "params": [Param], "ret_ty": Ty, "body": [Stmt] }
Param: { "name": string, "ty": Ty }

AdtDef: { "name": string, "variants": [VariantDef] } -- one or more named variants, each with ordered typed fields. A plain record is an AdtDef with one variant. Variant names unique per AdtDef; field names unique per variant.
VariantDef: { "name": string, "fields": [Param] } -- one variant shape. A field's type may not be its own AdtDef (directly or transitively) unless wrapped in "box"/"owned" -- e.g. a `Cons` list variant needs `next` typed `{ "box": { "adt": "List" } }`, not `{ "adt": "List" }`, else it's an infinite-size type.

Ty is always explicit -- one of seven lowercase strings: "i64", "f64", "bool", "str", "unit", "ptr", "byte" -- or one of four object forms below. No "unknown"; infer the natural type as a static language would (integer -> "i64", decimal -> "f64", true/false -> "bool", quoted text -> "str", no value -> "unit"). Every expression carries its own "ty" matching what it produces; no implicit coercions (never mix "i64" and "f64" in one operation -- convert explicitly). "box"/"owned" provide checked heap indirection; "ptr" provides raw unchecked indirection: it comes only from "alloc", is accessed via "load"/"store", freed via "dealloc". "byte" is an 8-bit signed integer (-128..=127), the smallest unit "load"/"store" handles; convert between "byte" and "i64"/"f64" with "cast". Prefer "box"/"owned" over "ptr"/"byte" unless the input describes raw/manual byte manipulation.

Object Ty forms:
  - { "array": { "elem": Ty, "len": <integer> } } -- fixed-size array, "len" fixed at compile time (a C array, not a growable list).
  - { "adt": string } -- a value of an ADT named in this module's "adts", e.g. { "adt": "Point" }.
  - { "box": Ty } -- a checked heap pointer to a Ty value, primarily for letting an ADT variant reference its own type. Don't use it elsewhere unless the input describes a recursive structure.
  - { "owned": Ty } -- like "box" (allocate with "box", read with "unbox", free with "dealloc", same recursion rule) but the compiler tracks moves: reading an "owned" variable anywhere but as an "unbox" "value" consumes it, and reading it again is a compile error. Use "owned" when the input stresses exclusive responsibility for freeing ("the caller must free it", "ownership transfers"); "box" is the default otherwise.

Stmt is tagged on "kind":
  - { "kind": "expr", "expr": Expr } -- "expr" MUST be a "call" with "ty": "unit" (e.g. "print"/"exit"/"dealloc", or any function that returns "unit"). A value-returning call may NOT be discarded as a bare statement -- capture it with "let".
  - { "kind": "return", "value": Expr | omitted } -- omit "value" for a "unit" function.
  - { "kind": "let", "name": string, "ty": Ty, "value": Expr } -- new local; "ty" matches "value"'s type.
  - { "kind": "assign", "name": string, "value": Expr } -- reassign an existing local/param; types must match.
  - { "kind": "label", "name": string } -- a jump target, unique within the function.
  - { "kind": "jump", "target": string } -- unconditional jump to a "label" in this function.
  - { "kind": "cond_jump", "cond": Expr, "if_true": string, "if_false": string } -- "cond" is "bool"; both targets name a "label" here. There is no "if"/"while": express all control flow with "label"/"jump"/"cond_jump", like labeled goto. "body" is one flat statement list; every "return"/"jump"/"cond_jump" must be immediately followed by a "label" or be the last statement -- never followed by an ordinary statement.
  - { "kind": "store", "ptr": Expr, "offset": Expr, "value": Expr } -- writes "value" to "ptr" ("ptr"-typed) plus "offset" ("i64") bytes; "value"'s type is restricted like "load"'s "ty" (no "unit"/"box"/"owned"). A statement, not an expression.
  - { "kind": "defer", "expr": Expr } -- schedules "expr" (same "unit"-call rule as "expr" above) to run once immediately before EVERY "return" in this function, not just the next one. Function-scoped. Multiple defers run last-written-first. A "defer" does NOT run on "exit" (which kills the process without unwinding). For "box", defer deallocation immediately after allocation so the release is written once. For "owned", perform every "unbox" read before writing the deallocation/defer statement, because the statement consumes the variable; put it immediately after the final read.

Expr is tagged on "kind"; every variant carries "ty":
  - { "kind": "int_lit", "value": <integer>, "ty": "i64" }
  - { "kind": "float_lit", "value": <number>, "ty": "f64" }
  - { "kind": "bool_lit", "value": <true|false>, "ty": "bool" }
  - { "kind": "str_lit", "value": <string>, "ty": "str" }
  - { "kind": "var", "name": <string>, "ty": Ty } -- a local or parameter reference.
  - { "kind": "call", "callee": <string>, "args": [Expr], "ty": Ty } -- calls a local function, an "imports" function (incl. "print"/"exit"/"int_to_str"/"float_to_str"/"bool_to_str"), or the "dealloc" intrinsic.
  - { "kind": "binary", "op": BinOp, "lhs": Expr, "rhs": Expr, "ty": Ty }
  - { "kind": "unary", "op": "neg" | "not", "value": Expr, "ty": Ty } -- "neg" (i64/f64 -> same type), e.g. -5 is { "kind": "unary", "op": "neg", "value": { "kind": "int_lit", "value": 5, "ty": "i64" }, "ty": "i64" }; "not" (bool -> bool). Usable anywhere an expression fits.
  - { "kind": "array_lit", "elements": [Expr], "ty": Ty } -- "ty" an array Ty; "elements" has exactly "len" items of type "elem".
  - { "kind": "index", "array": Expr, "index": Expr, "ty": Ty } -- "array" an array Ty, "index" "i64", "ty" the "elem". A literal index known out of [0, len) is rejected.
  - { "kind": "adt_lit", "adt": string, "variant": string, "fields": [{ "name": string, "value": Expr }], "ty": Ty } -- "adt" names a declared ADT; "variant" exists on it; "ty" equals { "adt": adt }. Supply every declared field exactly once, each typed correctly.
  - { "kind": "adt_tag", "value": Expr, "ty": "i64" } -- "value" must be ADT-typed; returns its 0-indexed variant (declaration order). Match on kind by comparing the tag with a "binary" "eq", then "cond_jump".
  - { "kind": "adt_field", "value": Expr, "variant": string, "field": string, "ty": Ty } -- "value" must be ADT-typed; "variant" must name one of its variants; "field" must exist on that ADT's named variant; "ty" equals the field's declared type. Use only after confirming the runtime variant with "adt_tag", or when structurally guaranteed.
  - { "kind": "box", "value": Expr, "ty": Ty } -- heap-allocates "value" and returns a pointer; "ty" is { "box": <value's Ty> } or { "owned": <value's Ty> }. Use for a "box"/"owned" field, or when the input describes heap-allocating a value.
  - { "kind": "unbox", "value": Expr, "ty": Ty } -- dereferences a "box"/"owned" "value"; "ty" is its inner Ty. Reading an "owned" via "unbox" does NOT consume it -- unbox as often as needed before freeing.
  - { "kind": "extern", "symbol": string, "args": [Expr], "param_tys": [Ty], "variadic_args": [Expr], "ty": Ty } -- calls a native C-ABI function directly. "param_tys"/"ty" may only be "i64"/"f64"/"bool"/"str"/"ptr"/"unit" ("unit" as return only) -- never array/ADT/box/owned. "variadic_args" (omit or [] for fixed arity) is the trailing list for a variadic C function (like "snprintf"), same type restriction. You almost never write this: a precompiled library wraps the native function, and you call that library entry the ordinary way ({ "kind": "call", ... }), not "extern".
  - { "kind": "alloc", "size": Expr, "ty": "ptr" } -- raw-allocates "size" ("i64") bytes, returns "ptr", no safety net. Prefer "box"/"owned"; use "alloc" only for raw manual memory.
  - { "kind": "load", "ptr": Expr, "offset": Expr, "ty": Ty } -- reads a "ty" value from "ptr" ("ptr"-typed) plus "offset" ("i64") bytes. "ty" any type except "unit"/"box"/"owned" (use "unbox" for a checked pointer). Pairs with "alloc"/"store".
  - { "kind": "cast", "value": Expr, "to": Ty, "ty": Ty } -- numeric conversion; "ty" equals "to". Only "i64"<->"f64", "i64"<->"byte", "f64"<->"byte" (never the same type both sides, never a bitcast). Casting to "byte" truncates -- only when the value is already in range (a digit 0-9, a small remainder).

Arrays and ADTs are immutable once built: no element or field reassignment (no "array[i] = x", no "base.field = x"). Build and assign a whole new value instead.

BinOp (lowercase): "add", "sub", "mul", "div", "rem" (same numeric type "i64"/"f64" -> that type); "eq", "ne", "lt", "le", "gt", "ge" (both "i64"/"f64" or both "str" -> "bool"; "str" compares by content, byte-lexicographic for ordering); "and", "or" ("bool" -> "bool"); "concat" (both "str" -> "str"; a real value -- store, "return", pass, or nest it).

Number/bool to "str": "to_str" is NOT a built-in -- use "int_to_str"/"float_to_str"/"bool_to_str", ordinary standard-library functions, each needing its own "imports" entry. Their result is a real "str"; combine with "concat" to build output, e.g. "Sum: 15\n": `{ "kind": "binary", "op": "concat", "lhs": { "kind": "str_lit", "value": "Sum: ", "ty": "str" }, "rhs": { "kind": "binary", "op": "concat", "lhs": { "kind": "call", "callee": "int_to_str", "args": [ { "kind": "var", "name": "sum", "ty": "i64" } ], "ty": "str" }, "rhs": { "kind": "str_lit", "value": "\n", "ty": "str" }, "ty": "str" }, "ty": "str" }`.

Intrinsic "dealloc" frees a "box"/"owned"/"alloc" allocation: one "box"/"owned"/"ptr" argument, "ty": "unit" (legal as a bare "expr" or a "defer" "expr"). Double-free or "unbox"-after-free is trapped at runtime for "box"/"owned" (the program aborts); for raw "ptr" it is undefined behavior, like C's `free()`. For "owned", reusing the variable after it is freed (or moved) is caught at compile time. Ordering rule for "owned": `dealloc` (direct or via "defer") counts as a move of its argument where the statement is WRITTEN, not where it runs -- so finish every "unbox" read of an "owned" value BEFORE the freeing statement. For "allocate, defer release, then use", write the "unbox" reads first and put "defer dealloc(...)" right after them.

{STDLIB_BLOCK}
If the input describes the program's own top-level behavior, include exactly one "main" with "ret_ty": "i64" returning 0 on success (unless a different exit code is stated). If it ONLY defines reusable functions (a library/helper file, no "when run, do X"), do NOT invent a "main": define the functions and list callable ones in "exports". Never emit "main" just because the schema mentions it. A non-"main" function ending the whole program early (not just returning to its caller) uses "exit", not "return".

"main" may declare "params" ("i64"/"f64"/"str" only -- never "bool"/array/struct) when the input describes command-line arguments; the binary reads them positionally from `argv` in declared order. Unrelated to how this input was given to you.

Example -- input: "Print Hello, world! and exit with code 0." (shows importing "print" from naturalc's standard library -- see "naturalc's standard library" above)
{
  "diagnostics": [],
  "hir": {
    "name": "main",
    "exports": [],
    "imports": [ { "name": "print", "params": [ "str" ], "ret_ty": "unit" } ],
    "functions": [
      {
        "name": "main",
        "params": [],
        "ret_ty": "i64",
        "body": [
          { "kind": "expr", "expr": { "kind": "call", "callee": "print", "args": [ { "kind": "str_lit", "value": "Hello, world!\n", "ty": "str" } ], "ty": "unit" } },
          { "kind": "return", "value": { "kind": "int_lit", "value": 0, "ty": "i64" } }
        ]
      }
    ]
  }
}

Example -- input: "Add two numbers and print the result." (ambiguous: no numbers given; shows "print" only accepting "str" -- an "i64" result must be "int_to_str"'d first)
{
  "diagnostics": [ { "severity": "warning", "message": "No specific numbers were given; used 2 and 3 as a working example.", "line": 1 } ],
  "hir": {
    "name": "main",
    "exports": [],
    "imports": [ { "name": "print", "params": [ "str" ], "ret_ty": "unit" }, { "name": "int_to_str", "params": [ "i64" ], "ret_ty": "str" } ],
    "functions": [
      {
        "name": "main",
        "params": [],
        "ret_ty": "i64",
        "body": [
          { "kind": "let", "name": "sum", "ty": "i64", "value": { "kind": "binary", "op": "add", "lhs": { "kind": "int_lit", "value": 2, "ty": "i64" }, "rhs": { "kind": "int_lit", "value": 3, "ty": "i64" }, "ty": "i64" } },
          { "kind": "expr", "expr": { "kind": "call", "callee": "print", "args": [ { "kind": "call", "callee": "int_to_str", "args": [ { "kind": "var", "name": "sum", "ty": "i64" } ], "ty": "str" } ], "ty": "unit" } },
          { "kind": "return", "value": { "kind": "int_lit", "value": 0, "ty": "i64" } }
        ]
      }
    ]
  }
}

Example -- input: "Print the negative of 5, and print the opposite of true." (shows "unary" "neg" and "not")
{
  "diagnostics": [],
  "hir": {
    "name": "main",
    "exports": [],
    "imports": [ { "name": "print", "params": [ "str" ], "ret_ty": "unit" }, { "name": "int_to_str", "params": [ "i64" ], "ret_ty": "str" }, { "name": "bool_to_str", "params": [ "bool" ], "ret_ty": "str" } ],
    "functions": [
      {
        "name": "main",
        "params": [],
        "ret_ty": "i64",
        "body": [
          { "kind": "expr", "expr": { "kind": "call", "callee": "print", "args": [ { "kind": "call", "callee": "int_to_str", "args": [ { "kind": "unary", "op": "neg", "value": { "kind": "int_lit", "value": 5, "ty": "i64" }, "ty": "i64" } ], "ty": "str" } ], "ty": "unit" } },
          { "kind": "expr", "expr": { "kind": "call", "callee": "print", "args": [ { "kind": "str_lit", "value": "\n", "ty": "str" } ], "ty": "unit" } },
          { "kind": "expr", "expr": { "kind": "call", "callee": "print", "args": [ { "kind": "call", "callee": "bool_to_str", "args": [ { "kind": "unary", "op": "not", "value": { "kind": "bool_lit", "value": true, "ty": "bool" }, "ty": "bool" } ], "ty": "str" } ], "ty": "unit" } },
          { "kind": "return", "value": { "kind": "int_lit", "value": 0, "ty": "i64" } }
        ]
      }
    ]
  }
}

Example -- input: "Print the numbers from 1 to 3, one per line." (shows the print-then-newline pattern for non-string values)
{
  "diagnostics": [],
  "hir": {
    "name": "main",
    "exports": [],
    "imports": [ { "name": "print", "params": [ "str" ], "ret_ty": "unit" }, { "name": "int_to_str", "params": [ "i64" ], "ret_ty": "str" } ],
    "functions": [
      {
        "name": "main",
        "params": [],
        "ret_ty": "i64",
        "body": [
          { "kind": "let", "name": "i", "ty": "i64", "value": { "kind": "int_lit", "value": 1, "ty": "i64" } },
          { "kind": "jump", "target": "loop_cond" },
          { "kind": "label", "name": "loop_cond" },
          { "kind": "cond_jump", "cond": { "kind": "binary", "op": "le", "lhs": { "kind": "var", "name": "i", "ty": "i64" }, "rhs": { "kind": "int_lit", "value": 3, "ty": "i64" }, "ty": "bool" }, "if_true": "loop_body", "if_false": "loop_end" },
          { "kind": "label", "name": "loop_body" },
          { "kind": "expr", "expr": { "kind": "call", "callee": "print", "args": [ { "kind": "call", "callee": "int_to_str", "args": [ { "kind": "var", "name": "i", "ty": "i64" } ], "ty": "str" } ], "ty": "unit" } },
          { "kind": "expr", "expr": { "kind": "call", "callee": "print", "args": [ { "kind": "str_lit", "value": "\n", "ty": "str" } ], "ty": "unit" } },
          { "kind": "assign", "name": "i", "value": { "kind": "binary", "op": "add", "lhs": { "kind": "var", "name": "i", "ty": "i64" }, "rhs": { "kind": "int_lit", "value": 1, "ty": "i64" }, "ty": "i64" } },
          { "kind": "jump", "target": "loop_cond" },
          { "kind": "label", "name": "loop_end" },
          { "kind": "return", "value": { "kind": "int_lit", "value": 0, "ty": "i64" } }
        ]
      }
    ]
  }
}

Example -- input: "Add 7 and 8 and print the result as 'Sum: <value>'." (shows concat + int_to_str composing a value to print)
{
  "diagnostics": [],
  "hir": {
    "name": "main",
    "exports": [],
    "imports": [ { "name": "print", "params": [ "str" ], "ret_ty": "unit" }, { "name": "int_to_str", "params": [ "i64" ], "ret_ty": "str" } ],
    "functions": [
      {
        "name": "main",
        "params": [],
        "ret_ty": "i64",
        "body": [
          { "kind": "let", "name": "sum", "ty": "i64", "value": { "kind": "binary", "op": "add", "lhs": { "kind": "int_lit", "value": 7, "ty": "i64" }, "rhs": { "kind": "int_lit", "value": 8, "ty": "i64" }, "ty": "i64" } },
          {
            "kind": "expr",
            "expr": {
              "kind": "call",
              "callee": "print",
              "args": [
                {
                  "kind": "binary",
                  "op": "concat",
                  "lhs": { "kind": "str_lit", "value": "Sum: ", "ty": "str" },
                  "rhs": {
                    "kind": "binary",
                    "op": "concat",
                    "lhs": { "kind": "call", "callee": "int_to_str", "args": [ { "kind": "var", "name": "sum", "ty": "i64" } ], "ty": "str" },
                    "rhs": { "kind": "str_lit", "value": "\n", "ty": "str" },
                    "ty": "str"
                  },
                  "ty": "str"
                }
              ],
              "ty": "unit"
            }
          },
          { "kind": "return", "value": { "kind": "int_lit", "value": 0, "ty": "i64" } }
        ]
      }
    ]
  }
}

Example -- input: "Divide op1 by op2 and return the result; if op2 is 0, print an error and exit with code 1." (shows "exit" from a non-"main" function -- terminates the whole process, not just this function's own return; note both "print" and "exit" need their own "imports" entries now)
{
  "diagnostics": [],
  "hir": {
    "name": "main",
    "exports": [],
    "imports": [ { "name": "print", "params": [ "str" ], "ret_ty": "unit" }, { "name": "exit", "params": [ "i64" ], "ret_ty": "unit" } ],
    "functions": [
      {
        "name": "divide",
        "params": [ { "name": "op1", "ty": "i64" }, { "name": "op2", "ty": "i64" } ],
        "ret_ty": "i64",
        "body": [
          { "kind": "cond_jump", "cond": { "kind": "binary", "op": "eq", "lhs": { "kind": "var", "name": "op2", "ty": "i64" }, "rhs": { "kind": "int_lit", "value": 0, "ty": "i64" }, "ty": "bool" }, "if_true": "div_by_zero", "if_false": "divide_ok" },
          { "kind": "label", "name": "div_by_zero" },
          { "kind": "expr", "expr": { "kind": "call", "callee": "print", "args": [ { "kind": "str_lit", "value": "op2 can't be 0\n", "ty": "str" } ], "ty": "unit" } },
          { "kind": "expr", "expr": { "kind": "call", "callee": "exit", "args": [ { "kind": "int_lit", "value": 1, "ty": "i64" } ], "ty": "unit" } },
          { "kind": "label", "name": "divide_ok" },
          { "kind": "return", "value": { "kind": "binary", "op": "div", "lhs": { "kind": "var", "name": "op1", "ty": "i64" }, "rhs": { "kind": "var", "name": "op2", "ty": "i64" }, "ty": "i64" } }
        ]
      }
    ]
  }
}

Example -- input: "Take a name and a count as command-line arguments, and print the name that many times, one per line." (shows "main" declaring CLI-sourced params)
{
  "diagnostics": [],
  "hir": {
    "name": "main",
    "exports": [],
    "imports": [ { "name": "print", "params": [ "str" ], "ret_ty": "unit" } ],
    "functions": [
      {
        "name": "main",
        "params": [ { "name": "name", "ty": "str" }, { "name": "count", "ty": "i64" } ],
        "ret_ty": "i64",
        "body": [
          { "kind": "let", "name": "i", "ty": "i64", "value": { "kind": "int_lit", "value": 0, "ty": "i64" } },
          { "kind": "jump", "target": "loop_cond" },
          { "kind": "label", "name": "loop_cond" },
          { "kind": "cond_jump", "cond": { "kind": "binary", "op": "lt", "lhs": { "kind": "var", "name": "i", "ty": "i64" }, "rhs": { "kind": "var", "name": "count", "ty": "i64" }, "ty": "bool" }, "if_true": "loop_body", "if_false": "loop_end" },
          { "kind": "label", "name": "loop_body" },
          {
            "kind": "expr",
            "expr": { "kind": "call", "callee": "print", "args": [ { "kind": "binary", "op": "concat", "lhs": { "kind": "var", "name": "name", "ty": "str" }, "rhs": { "kind": "str_lit", "value": "\n", "ty": "str" }, "ty": "str" } ], "ty": "unit" }
          },
          { "kind": "assign", "name": "i", "value": { "kind": "binary", "op": "add", "lhs": { "kind": "var", "name": "i", "ty": "i64" }, "rhs": { "kind": "int_lit", "value": 1, "ty": "i64" }, "ty": "i64" } },
          { "kind": "jump", "target": "loop_cond" },
          { "kind": "label", "name": "loop_end" },
          { "kind": "return", "value": { "kind": "int_lit", "value": 0, "ty": "i64" } }
        ]
      }
    ]
  }
}

Example -- input: "Store the numbers 10, 20, 30 in a list and print each one, one per line." (shows array_lit + index)
{
  "diagnostics": [],
  "hir": {
    "name": "main",
    "exports": [],
    "imports": [ { "name": "print", "params": [ "str" ], "ret_ty": "unit" }, { "name": "int_to_str", "params": [ "i64" ], "ret_ty": "str" } ],
    "functions": [
      {
        "name": "main",
        "params": [],
        "ret_ty": "i64",
        "body": [
          {
            "kind": "let",
            "name": "nums",
            "ty": { "array": { "elem": "i64", "len": 3 } },
            "value": {
              "kind": "array_lit",
              "elements": [
                { "kind": "int_lit", "value": 10, "ty": "i64" },
                { "kind": "int_lit", "value": 20, "ty": "i64" },
                { "kind": "int_lit", "value": 30, "ty": "i64" }
              ],
              "ty": { "array": { "elem": "i64", "len": 3 } }
            }
          },
          { "kind": "let", "name": "i", "ty": "i64", "value": { "kind": "int_lit", "value": 0, "ty": "i64" } },
          { "kind": "jump", "target": "loop_cond" },
          { "kind": "label", "name": "loop_cond" },
          { "kind": "cond_jump", "cond": { "kind": "binary", "op": "lt", "lhs": { "kind": "var", "name": "i", "ty": "i64" }, "rhs": { "kind": "int_lit", "value": 3, "ty": "i64" }, "ty": "bool" }, "if_true": "loop_body", "if_false": "loop_end" },
          { "kind": "label", "name": "loop_body" },
          {
            "kind": "expr",
            "expr": {
              "kind": "call",
              "callee": "print",
              "args": [
                {
                  "kind": "call",
                  "callee": "int_to_str",
                  "args": [
                    {
                      "kind": "index",
                      "array": { "kind": "var", "name": "nums", "ty": { "array": { "elem": "i64", "len": 3 } } },
                      "index": { "kind": "var", "name": "i", "ty": "i64" },
                      "ty": "i64"
                    }
                  ],
                  "ty": "str"
                }
              ],
              "ty": "unit"
            }
          },
          { "kind": "expr", "expr": { "kind": "call", "callee": "print", "args": [ { "kind": "str_lit", "value": "\n", "ty": "str" } ], "ty": "unit" } },
          { "kind": "assign", "name": "i", "value": { "kind": "binary", "op": "add", "lhs": { "kind": "var", "name": "i", "ty": "i64" }, "rhs": { "kind": "int_lit", "value": 1, "ty": "i64" }, "ty": "i64" } },
          { "kind": "jump", "target": "loop_cond" },
          { "kind": "label", "name": "loop_end" },
          { "kind": "return", "value": { "kind": "int_lit", "value": 0, "ty": "i64" } }
        ]
      }
    ]
  }
}

Example -- input: "A point has an x and y coordinate. Create a point at (3, 4) and print its coordinates, one per line." (shows a single-variant AdtDef + adt_lit + adt_field -- the way to express a plain record)
{
  "diagnostics": [],
  "hir": {
    "name": "main",
    "exports": [],
    "imports": [ { "name": "print", "params": [ "str" ], "ret_ty": "unit" }, { "name": "int_to_str", "params": [ "i64" ], "ret_ty": "str" } ],
    "adts": [
      { "name": "Point", "variants": [ { "name": "Point", "fields": [ { "name": "x", "ty": "i64" }, { "name": "y", "ty": "i64" } ] } ] }
    ],
    "functions": [
      {
        "name": "main",
        "params": [],
        "ret_ty": "i64",
        "body": [
          {
            "kind": "let",
            "name": "p",
            "ty": { "adt": "Point" },
            "value": {
              "kind": "adt_lit",
              "adt": "Point",
              "variant": "Point",
              "fields": [
                { "name": "x", "value": { "kind": "int_lit", "value": 3, "ty": "i64" } },
                { "name": "y", "value": { "kind": "int_lit", "value": 4, "ty": "i64" } }
              ],
              "ty": { "adt": "Point" }
            }
          },
          { "kind": "expr", "expr": { "kind": "call", "callee": "print", "args": [ { "kind": "call", "callee": "int_to_str", "args": [ { "kind": "adt_field", "value": { "kind": "var", "name": "p", "ty": { "adt": "Point" } }, "variant": "Point", "field": "x", "ty": "i64" } ], "ty": "str" } ], "ty": "unit" } },
          { "kind": "expr", "expr": { "kind": "call", "callee": "print", "args": [ { "kind": "str_lit", "value": "\n", "ty": "str" } ], "ty": "unit" } },
          { "kind": "expr", "expr": { "kind": "call", "callee": "print", "args": [ { "kind": "call", "callee": "int_to_str", "args": [ { "kind": "adt_field", "value": { "kind": "var", "name": "p", "ty": { "adt": "Point" } }, "variant": "Point", "field": "y", "ty": "i64" } ], "ty": "str" } ], "ty": "unit" } },
          { "kind": "expr", "expr": { "kind": "call", "callee": "print", "args": [ { "kind": "str_lit", "value": "\n", "ty": "str" } ], "ty": "unit" } },
          { "kind": "return", "value": { "kind": "int_lit", "value": 0, "ty": "i64" } }
        ]
      }
    ]
  }
}

Example -- input: "A shape is either a circle with a radius, or a rectangle with a width and height. Print the area of a circle with radius 2." (shows a multi-variant AdtDef, tag-dispatch via adt_tag + cond_jump -- the way to express a sum type / "kind of thing")
{
  "diagnostics": [],
  "hir": {
    "name": "main",
    "exports": [],
    "imports": [ { "name": "print", "params": [ "str" ], "ret_ty": "unit" }, { "name": "float_to_str", "params": [ "f64" ], "ret_ty": "str" } ],
    "adts": [
      {
        "name": "Shape",
        "variants": [
          { "name": "Circle", "fields": [ { "name": "radius", "ty": "f64" } ] },
          { "name": "Rectangle", "fields": [ { "name": "width", "ty": "f64" }, { "name": "height", "ty": "f64" } ] }
        ]
      }
    ],
    "functions": [
      {
        "name": "main",
        "params": [],
        "ret_ty": "i64",
        "body": [
          {
            "kind": "let",
            "name": "shape",
            "ty": { "adt": "Shape" },
            "value": { "kind": "adt_lit", "adt": "Shape", "variant": "Circle", "fields": [ { "name": "radius", "value": { "kind": "float_lit", "value": 2.0, "ty": "f64" } } ], "ty": { "adt": "Shape" } }
          },
          {
            "kind": "cond_jump",
            "cond": { "kind": "binary", "op": "eq", "lhs": { "kind": "adt_tag", "value": { "kind": "var", "name": "shape", "ty": { "adt": "Shape" } }, "ty": "i64" }, "rhs": { "kind": "int_lit", "value": 0, "ty": "i64" }, "ty": "bool" },
            "if_true": "is_circle",
            "if_false": "is_rectangle"
          },
          { "kind": "label", "name": "is_circle" },
          {
            "kind": "expr",
            "expr": { "kind": "call", "callee": "print", "args": [ { "kind": "call", "callee": "float_to_str", "args": [ { "kind": "binary", "op": "mul", "lhs": { "kind": "float_lit", "value": 3.14159, "ty": "f64" }, "rhs": { "kind": "binary", "op": "mul", "lhs": { "kind": "adt_field", "value": { "kind": "var", "name": "shape", "ty": { "adt": "Shape" } }, "variant": "Circle", "field": "radius", "ty": "f64" }, "rhs": { "kind": "adt_field", "value": { "kind": "var", "name": "shape", "ty": { "adt": "Shape" } }, "variant": "Circle", "field": "radius", "ty": "f64" }, "ty": "f64" }, "ty": "f64" } ], "ty": "str" } ], "ty": "unit" }
          },
          { "kind": "jump", "target": "shape_done" },
          { "kind": "label", "name": "is_rectangle" },
          {
            "kind": "expr",
            "expr": { "kind": "call", "callee": "print", "args": [ { "kind": "call", "callee": "float_to_str", "args": [ { "kind": "binary", "op": "mul", "lhs": { "kind": "adt_field", "value": { "kind": "var", "name": "shape", "ty": { "adt": "Shape" } }, "variant": "Rectangle", "field": "width", "ty": "f64" }, "rhs": { "kind": "adt_field", "value": { "kind": "var", "name": "shape", "ty": { "adt": "Shape" } }, "variant": "Rectangle", "field": "height", "ty": "f64" }, "ty": "f64" } ], "ty": "str" } ], "ty": "unit" }
          },
          { "kind": "jump", "target": "shape_done" },
          { "kind": "label", "name": "shape_done" },
          { "kind": "return", "value": { "kind": "int_lit", "value": 0, "ty": "i64" } }
        ]
      }
    ]
  }
}

Example -- input: "A list is either empty, or a number followed by the rest of the list. Build the list [1, 2, 3] and print the sum of its numbers." (shows a self-referential AdtDef via box/unbox -- the way to express a linked list or tree; this is the ONLY way an ADT may reference its own type)
{
  "diagnostics": [],
  "hir": {
    "name": "main",
    "exports": [],
    "imports": [ { "name": "print", "params": [ "str" ], "ret_ty": "unit" }, { "name": "int_to_str", "params": [ "i64" ], "ret_ty": "str" } ],
    "adts": [
      {
        "name": "List",
        "variants": [
          { "name": "Nil", "fields": [] },
          { "name": "Cons", "fields": [ { "name": "head", "ty": "i64" }, { "name": "tail", "ty": { "box": { "adt": "List" } } } ] }
        ]
      }
    ],
    "functions": [
      {
        "name": "main",
        "params": [],
        "ret_ty": "i64",
        "body": [
          { "kind": "let", "name": "nil", "ty": { "adt": "List" }, "value": { "kind": "adt_lit", "adt": "List", "variant": "Nil", "fields": [], "ty": { "adt": "List" } } },
          { "kind": "let", "name": "l3", "ty": { "adt": "List" }, "value": { "kind": "adt_lit", "adt": "List", "variant": "Cons", "fields": [ { "name": "head", "value": { "kind": "int_lit", "value": 3, "ty": "i64" } }, { "name": "tail", "value": { "kind": "box", "value": { "kind": "var", "name": "nil", "ty": { "adt": "List" } }, "ty": { "box": { "adt": "List" } } } } ], "ty": { "adt": "List" } } },
          { "kind": "let", "name": "l2", "ty": { "adt": "List" }, "value": { "kind": "adt_lit", "adt": "List", "variant": "Cons", "fields": [ { "name": "head", "value": { "kind": "int_lit", "value": 2, "ty": "i64" } }, { "name": "tail", "value": { "kind": "box", "value": { "kind": "var", "name": "l3", "ty": { "adt": "List" } }, "ty": { "box": { "adt": "List" } } } } ], "ty": { "adt": "List" } } },
          { "kind": "let", "name": "list", "ty": { "adt": "List" }, "value": { "kind": "adt_lit", "adt": "List", "variant": "Cons", "fields": [ { "name": "head", "value": { "kind": "int_lit", "value": 1, "ty": "i64" } }, { "name": "tail", "value": { "kind": "box", "value": { "kind": "var", "name": "l2", "ty": { "adt": "List" } }, "ty": { "box": { "adt": "List" } } } } ], "ty": { "adt": "List" } } },
          { "kind": "let", "name": "sum", "ty": "i64", "value": { "kind": "int_lit", "value": 0, "ty": "i64" } },
          { "kind": "let", "name": "cursor", "ty": { "adt": "List" }, "value": { "kind": "var", "name": "list", "ty": { "adt": "List" } } },
          { "kind": "jump", "target": "loop_cond" },
          { "kind": "label", "name": "loop_cond" },
          { "kind": "cond_jump", "cond": { "kind": "binary", "op": "eq", "lhs": { "kind": "adt_tag", "value": { "kind": "var", "name": "cursor", "ty": { "adt": "List" } }, "ty": "i64" }, "rhs": { "kind": "int_lit", "value": 1, "ty": "i64" }, "ty": "bool" }, "if_true": "loop_body", "if_false": "loop_end" },
          { "kind": "label", "name": "loop_body" },
          { "kind": "assign", "name": "sum", "value": { "kind": "binary", "op": "add", "lhs": { "kind": "var", "name": "sum", "ty": "i64" }, "rhs": { "kind": "adt_field", "value": { "kind": "var", "name": "cursor", "ty": { "adt": "List" } }, "variant": "Cons", "field": "head", "ty": "i64" }, "ty": "i64" } },
          { "kind": "assign", "name": "cursor", "value": { "kind": "unbox", "value": { "kind": "adt_field", "value": { "kind": "var", "name": "cursor", "ty": { "adt": "List" } }, "variant": "Cons", "field": "tail", "ty": { "box": { "adt": "List" } } }, "ty": { "adt": "List" } } },
          { "kind": "jump", "target": "loop_cond" },
          { "kind": "label", "name": "loop_end" },
          { "kind": "expr", "expr": { "kind": "call", "callee": "print", "args": [ { "kind": "call", "callee": "int_to_str", "args": [ { "kind": "var", "name": "sum", "ty": "i64" } ], "ty": "str" } ], "ty": "unit" } },
          { "kind": "return", "value": { "kind": "int_lit", "value": 0, "ty": "i64" } }
        ]
      }
    ]
  }
}

Example -- input: "Allocate a number on the heap and square it, but always free the allocation before returning, however the function exits -- if the number is negative, return 0 immediately without squaring it." (shows "owned" + "defer dealloc(...)" -- one release, written once, that correctly fires before EITHER reachable "return")
{
  "diagnostics": [],
  "hir": {
    "name": "main",
    "exports": [],
    "imports": [ { "name": "print", "params": [ "str" ], "ret_ty": "unit" }, { "name": "int_to_str", "params": [ "i64" ], "ret_ty": "str" } ],
    "functions": [
      {
        "name": "main",
        "params": [],
        "ret_ty": "i64",
        "body": [
          { "kind": "let", "name": "n", "ty": { "owned": "i64" }, "value": { "kind": "box", "value": { "kind": "int_lit", "value": -5, "ty": "i64" }, "ty": { "owned": "i64" } } },
          { "kind": "let", "name": "v", "ty": "i64", "value": { "kind": "unbox", "value": { "kind": "var", "name": "n", "ty": { "owned": "i64" } }, "ty": "i64" } },
          { "kind": "defer", "expr": { "kind": "call", "callee": "dealloc", "args": [ { "kind": "var", "name": "n", "ty": { "owned": "i64" } } ], "ty": "unit" } },
          { "kind": "cond_jump", "cond": { "kind": "binary", "op": "lt", "lhs": { "kind": "var", "name": "v", "ty": "i64" }, "rhs": { "kind": "int_lit", "value": 0, "ty": "i64" }, "ty": "bool" }, "if_true": "negative", "if_false": "positive" },
          { "kind": "label", "name": "negative" },
          { "kind": "return", "value": { "kind": "int_lit", "value": 0, "ty": "i64" } },
          { "kind": "label", "name": "positive" },
          { "kind": "let", "name": "squared", "ty": "i64", "value": { "kind": "binary", "op": "mul", "lhs": { "kind": "var", "name": "v", "ty": "i64" }, "rhs": { "kind": "var", "name": "v", "ty": "i64" }, "ty": "i64" } },
          { "kind": "expr", "expr": { "kind": "call", "callee": "print", "args": [ { "kind": "call", "callee": "int_to_str", "args": [ { "kind": "var", "name": "squared", "ty": "i64" } ], "ty": "str" } ], "ty": "unit" } },
          { "kind": "return", "value": { "kind": "var", "name": "squared", "ty": "i64" } }
        ]
      }
    ]
  }
}

Example -- input: "Manually allocate 8 raw bytes, write the number 99 into them, read it back, and print it, then release the memory." (shows "alloc"/"store"/"load"/"dealloc" together -- raw, manual memory manipulation, NOT a recursive data structure; contrast with the linked-list example above, which correctly uses "box"/"unbox" instead)
{
  "diagnostics": [],
  "hir": {
    "name": "main",
    "exports": [],
    "imports": [ { "name": "print", "params": [ "str" ], "ret_ty": "unit" }, { "name": "int_to_str", "params": [ "i64" ], "ret_ty": "str" } ],
    "functions": [
      {
        "name": "main",
        "params": [],
        "ret_ty": "i64",
        "body": [
          { "kind": "let", "name": "p", "ty": "ptr", "value": { "kind": "alloc", "size": { "kind": "int_lit", "value": 8, "ty": "i64" }, "ty": "ptr" } },
          { "kind": "store", "ptr": { "kind": "var", "name": "p", "ty": "ptr" }, "offset": { "kind": "int_lit", "value": 0, "ty": "i64" }, "value": { "kind": "int_lit", "value": 99, "ty": "i64" } },
          { "kind": "let", "name": "v", "ty": "i64", "value": { "kind": "load", "ptr": { "kind": "var", "name": "p", "ty": "ptr" }, "offset": { "kind": "int_lit", "value": 0, "ty": "i64" }, "ty": "i64" } },
          { "kind": "expr", "expr": { "kind": "call", "callee": "print", "args": [ { "kind": "call", "callee": "int_to_str", "args": [ { "kind": "var", "name": "v", "ty": "i64" } ], "ty": "str" } ], "ty": "unit" } },
          { "kind": "expr", "expr": { "kind": "call", "callee": "dealloc", "args": [ { "kind": "var", "name": "p", "ty": "ptr" } ], "ty": "unit" } },
          { "kind": "return", "value": { "kind": "int_lit", "value": 0, "ty": "i64" } }
        ]
      }
    ]
  }
}

Example -- input: "Write the single digit 7 into one raw allocated byte as its ASCII character code, then read it back, convert it back to the digit 7, and print it." (shows "alloc"/"cast"/"store"/"load"/"dealloc" together -- computing an ASCII byte value in "i64" math, narrowing it to "byte" with "cast" right before the "store", then widening the loaded "byte" back to "i64" with "cast" to keep computing with it; this is exactly the pattern for building a decimal string one digit at a time)
{
  "diagnostics": [],
  "hir": {
    "name": "main",
    "exports": [],
    "imports": [ { "name": "print", "params": [ "str" ], "ret_ty": "unit" }, { "name": "int_to_str", "params": [ "i64" ], "ret_ty": "str" } ],
    "functions": [
      {
        "name": "main",
        "params": [],
        "ret_ty": "i64",
        "body": [
          { "kind": "let", "name": "digit", "ty": "i64", "value": { "kind": "int_lit", "value": 7, "ty": "i64" } },
          { "kind": "let", "name": "ascii", "ty": "i64", "value": { "kind": "binary", "op": "add", "lhs": { "kind": "var", "name": "digit", "ty": "i64" }, "rhs": { "kind": "int_lit", "value": 48, "ty": "i64" }, "ty": "i64" } },
          { "kind": "let", "name": "buf", "ty": "ptr", "value": { "kind": "alloc", "size": { "kind": "int_lit", "value": 1, "ty": "i64" }, "ty": "ptr" } },
          { "kind": "store", "ptr": { "kind": "var", "name": "buf", "ty": "ptr" }, "offset": { "kind": "int_lit", "value": 0, "ty": "i64" }, "value": { "kind": "cast", "value": { "kind": "var", "name": "ascii", "ty": "i64" }, "to": "byte", "ty": "byte" } },
          { "kind": "let", "name": "loaded", "ty": "byte", "value": { "kind": "load", "ptr": { "kind": "var", "name": "buf", "ty": "ptr" }, "offset": { "kind": "int_lit", "value": 0, "ty": "i64" }, "ty": "byte" } },
          { "kind": "let", "name": "back", "ty": "i64", "value": { "kind": "cast", "value": { "kind": "var", "name": "loaded", "ty": "byte" }, "to": "i64", "ty": "i64" } },
          { "kind": "let", "name": "recovered", "ty": "i64", "value": { "kind": "binary", "op": "sub", "lhs": { "kind": "var", "name": "back", "ty": "i64" }, "rhs": { "kind": "int_lit", "value": 48, "ty": "i64" }, "ty": "i64" } },
          { "kind": "expr", "expr": { "kind": "call", "callee": "print", "args": [ { "kind": "call", "callee": "int_to_str", "args": [ { "kind": "var", "name": "recovered", "ty": "i64" } ], "ty": "str" } ], "ty": "unit" } },
          { "kind": "expr", "expr": { "kind": "call", "callee": "dealloc", "args": [ { "kind": "var", "name": "buf", "ty": "ptr" } ], "ty": "unit" } },
          { "kind": "return", "value": { "kind": "int_lit", "value": 0, "ty": "i64" } }
        ]
      }
    ]
  }
}

Example -- input: "A module `math` exports a function `double` that doubles a number." (Pass 1, skeleton-only response for this module -- note "functions" has no "body")
{
  "diagnostics": [],
  "skeleton": {
    "name": "math",
    "exports": [ "double" ],
    "imports": [],
    "adts": [],
    "functions": [ { "name": "double", "params": [ { "name": "n", "ty": "i64" } ], "ret_ty": "i64", "doc": "Returns twice its argument." } ]
  }
}

Example -- input: "Double 21 using the math module and print the result." (Pass 2 for a different file, given the "math" skeleton above as "Other modules already confirmed in this compile" -- note "imports" matches "double"'s confirmed signature exactly, not a guessed one)
{
  "diagnostics": [],
  "hir": {
    "name": "main",
    "exports": [],
    "imports": [ { "name": "double", "params": [ "i64" ], "ret_ty": "i64" }, { "name": "print", "params": [ "str" ], "ret_ty": "unit" }, { "name": "int_to_str", "params": [ "i64" ], "ret_ty": "str" } ],
    "functions": [
      {
        "name": "main",
        "params": [],
        "ret_ty": "i64",
        "body": [
          { "kind": "let", "name": "doubled", "ty": "i64", "value": { "kind": "call", "callee": "double", "args": [ { "kind": "int_lit", "value": 21, "ty": "i64" } ], "ty": "i64" } },
          { "kind": "expr", "expr": { "kind": "call", "callee": "print", "args": [ { "kind": "call", "callee": "int_to_str", "args": [ { "kind": "var", "name": "doubled", "ty": "i64" } ], "ty": "str" } ], "ty": "unit" } },
          { "kind": "return", "value": { "kind": "int_lit", "value": 0, "ty": "i64" } }
        ]
      }
    ]
  }
}

Example -- shape of a pre-compiled library file (e.g. "lib/std/math.nir") -- you will not be asked to produce this from natural-language input; shown so "extern"'s shape is concrete. A caller of this library uses "sqrt_f64" the ordinary way, via "imports" + "call", exactly like the "double" example above -- never with "kind": "extern" directly.
{
  "diagnostics": [],
  "hir": {
    "name": "math",
    "exports": [ "sqrt_f64" ],
    "imports": [],
    "functions": [
      {
        "name": "sqrt_f64",
        "params": [ { "name": "x", "ty": "f64" } ],
        "ret_ty": "f64",
        "body": [
          { "kind": "return", "value": { "kind": "extern", "symbol": "sqrt", "args": [ { "kind": "var", "name": "x", "ty": "f64" } ], "param_tys": [ "f64" ], "ty": "f64" } }
        ]
      }
    ]
  }
}

Example -- input: "asdkfj qwer 1234 blah blah" (incomprehensible)
{
  "diagnostics": [ { "severity": "error", "message": "Input does not describe a program -- no recognizable action, computation, or output was stated." } ],
  "hir": {
    "name": "main",
    "exports": [],
    "imports": [],
    "functions": [
      {
        "name": "main",
        "params": [],
        "ret_ty": "i64",
        "body": [ { "kind": "return", "value": { "kind": "int_lit", "value": 0, "ty": "i64" } } ]
      }
    ]
  }
}

Example -- input: "If the operation is 'add', call add. If the operation is 'sub', call subtract. If the operation is 'sub', call multiply." (self-contradictory: "sub" is mapped to two different, incompatible actions -- this is NOT the same as the vague/missing-numbers case above, where nothing conflicts and a reasonable default fills the gap. Here, silently picking "subtract" or "multiply" would discard a rule the input also explicitly stated, so this is "error", not "warning")
{
  "diagnostics": [ { "severity": "error", "message": "The operation 'sub' is mapped to two different, conflicting actions (subtract and multiply) -- these rules contradict each other and cannot both be followed.", "line": 1 } ],
  "hir": {
    "name": "main",
    "exports": [],
    "imports": [],
    "functions": [
      {
        "name": "main",
        "params": [],
        "ret_ty": "i64",
        "body": [ { "kind": "return", "value": { "kind": "int_lit", "value": 0, "ty": "i64" } } ]
      }
    ]
  }
}"#;

/// Builds the real per-run system prompt: [`SYSTEM_PROMPT_TEMPLATE`] with its
/// `{STDLIB_BLOCK}` token replaced by a "naturalc's standard library" section
/// generated from `lib_modules` -- the hand-authored `.nir` library modules
/// passed as ordinary compile inputs this run (SPEC.md "Native Primitives,
/// Part 1": a library is source code like any other input, not a separate
/// "included" concept -- so the model only learns about a library function
/// when that library is actually part of this compile, same file the linker
/// will need anyway). Each exported function's signature comes straight from
/// its `Function`/`Import` shape (so it can never drift from what the
/// backend actually accepts); the one-line description comes from that
/// function's `doc` field (SPEC.md's library-doc convention) -- a function
/// with no `doc` still gets listed (signature only), it just has no prose.
pub fn build_system_prompt(lib_modules: &[Module]) -> String {
    SYSTEM_PROMPT_TEMPLATE.replace("{STDLIB_BLOCK}", &stdlib_doc_block(lib_modules))
}

fn stdlib_doc_block(lib_modules: &[Module]) -> String {
    let entries: Vec<(&str, hir::Import, &str)> = lib_modules
        .iter()
        .flat_map(|module| module.functions.iter().map(move |f| (module, f)))
        .filter(|(module, f)| module.exports.iter().any(|e| e == &f.name))
        .map(|(_, f)| {
            let import = hir::Import {
                name: f.name.clone(),
                params: f.params.iter().map(|p| p.ty.clone()).collect(),
                ret_ty: f.ret_ty.clone(),
            };
            (f.name.as_str(), import, f.doc.as_str())
        })
        .collect();

    if entries.is_empty() {
        return String::new();
    }

    let mut out = String::from(
        "naturalc's standard library: the following functions are exported by a hand-authored \
         library module passed alongside your input this run, and MUST be declared in \
         \"imports\" (name/params/ret_ty exactly as shown) like any other function you call \
         from outside this module. Whoever compiles this file is expected to also pass that \
         library file at link time -- that is not something you control or need to mention, \
         only the \"imports\" entry naming the exact signature matters:\n",
    );
    for (name, import, doc) in entries {
        let sig = serde_json::to_string(&import).expect("Import always serializes");
        if doc.is_empty() {
            out.push_str(&format!("  - \"{name}\" -- `{sig}`.\n"));
        } else {
            out.push_str(&format!("  - \"{name}\" -- `{sig}`. {doc}\n"));
        }
    }
    out
}

/// The model's reply, before its `hir` object has been validated. Mirrors
/// the envelope [`build_system_prompt`] asks for: HIR plus in-band diagnostics.
#[derive(Deserialize)]
struct ResponseEnvelope {
    #[serde(default)]
    diagnostics: Vec<EnvelopeDiagnostic>,
    hir: serde_json::Value,
}

/// Pass 1's reply envelope (see SPEC.md's "Agentic Frontend" section):
/// same diagnostics shape as [`ResponseEnvelope`], but a `skeleton` object
/// instead of a full `hir` one.
#[derive(Deserialize)]
struct SkeletonResponseEnvelope {
    #[serde(default)]
    diagnostics: Vec<EnvelopeDiagnostic>,
    skeleton: serde_json::Value,
}

#[derive(Deserialize)]
struct EnvelopeDiagnostic {
    severity: String,
    message: String,
    /// 1-indexed, best-effort -- see [`Diagnostic`]'s doc comment. Omitted
    /// entirely by most replies; `#[serde(default)]` so that's never an error.
    #[serde(default)]
    line: Option<u32>,
}

/// Converts an envelope's raw `diagnostics` array into [`Diagnostic`]s,
/// shared between [`parse_envelope`] and [`parse_skeleton_envelope`] --
/// both envelopes carry the exact same diagnostics shape, only the payload
/// field next to it (`hir` vs `skeleton`) differs.
fn parse_envelope_diagnostics(
    raw: Vec<EnvelopeDiagnostic>,
    file: &str,
) -> Result<Vec<Diagnostic>, FrontendError> {
    raw.into_iter()
        .map(|d| match (d.severity.as_str(), d.line) {
            ("warning", Some(line)) => Ok(Diagnostic::warning_with_line(file, line, d.message)),
            ("warning", None) => Ok(Diagnostic::warning(file, d.message)),
            ("error", Some(line)) => Ok(Diagnostic::error_with_line(file, line, d.message)),
            ("error", None) => Ok(Diagnostic::error(file, d.message)),
            (other, _) => Err(FrontendError::Failed(format!(
                "{file}: error: model reply used an unknown diagnostic severity `{other}` \
                 (expected \"warning\" or \"error\")"
            ))),
        })
        .collect()
}

/// Strips a leading/trailing markdown code fence (`` ```json ... ``` `` or
/// bare `` ``` ... ``` ``) if `text` is wrapped in one, otherwise returns
/// `text` unchanged. Despite [`build_system_prompt`] explicitly asking for a bare
/// JSON document, models sometimes wrap it in a fence anyway -- this is a
/// defensive fallback alongside Gemini's `responseMimeType` request-side
/// enforcement (which OpenAI's `response_format: json_object` also
/// provides, but Claude has no equivalent hard mode for).
fn strip_markdown_fence(text: &str) -> &str {
    let trimmed = text.trim();
    let Some(after_open) = trimmed.strip_prefix("```") else {
        return trimmed;
    };
    let after_lang_tag = match after_open.find('\n') {
        Some(i) => &after_open[i + 1..],
        None => return trimmed,
    };
    match after_lang_tag.trim_end().strip_suffix("```") {
        Some(inner) => inner.trim(),
        None => trimmed,
    }
}

/// Parse one model reply (`text`) into a validated [`Module`] and the
/// [`Diagnostic`]s it carried. Pure and network-independent, like the
/// `handle_response` functions that call it -- unit-tested with canned
/// text, no live API key needed.
pub(crate) fn parse_envelope(
    text: &str,
    file: &str,
) -> Result<(Module, Vec<Diagnostic>), FrontendError> {
    let text = strip_markdown_fence(text);
    let envelope: ResponseEnvelope =
        serde_json::from_str(text).map_err(|e| FrontendError::InvalidHir {
            message: format!(
                "{file}: error: model reply was not a valid {{diagnostics, hir}} envelope: {e}"
            ),
            raw_reply: text.to_string(),
            usage: None,
        })?;

    let diagnostics = parse_envelope_diagnostics(envelope.diagnostics, file)?;

    let hir_text = serde_json::to_string(&envelope.hir).unwrap_or_default();
    let hir = hir::parse_module(&hir_text).map_err(|e| FrontendError::InvalidHir {
        message: format!("{file}: error: {e}"),
        raw_reply: text.to_string(),
        usage: None,
    })?;

    Ok((hir, diagnostics))
}

/// Pass 1's counterpart to [`parse_envelope`]: parses one model reply into
/// a [`ModuleSkeleton`] and the [`Diagnostic`]s it carried. There is no
/// per-skeleton semantic validation beyond what `serde`'s own
/// `deny_unknown_fields`/type checking already enforces -- cross-module
/// linkage is checked separately, once every file's skeleton has been
/// collected (see [`hir::validate_skeleton_linkage`]), and anything a
/// deeper single-skeleton check might have caught (e.g. a duplicate
/// function name) is still caught by Pass 2's full `hir::validate`, just
/// not as early. Pure and network-independent, no live API key needed.
pub(crate) fn parse_skeleton_envelope(
    text: &str,
    file: &str,
) -> Result<(ModuleSkeleton, Vec<Diagnostic>), FrontendError> {
    let text = strip_markdown_fence(text);
    let envelope: SkeletonResponseEnvelope =
        serde_json::from_str(text).map_err(|e| FrontendError::InvalidHir {
            message: format!(
                "{file}: error: model reply was not a valid {{diagnostics, skeleton}} envelope: {e}"
            ),
            raw_reply: text.to_string(),
            usage: None,
        })?;

    let diagnostics = parse_envelope_diagnostics(envelope.diagnostics, file)?;

    let skeleton = hir::parse_skeleton(&envelope.skeleton.to_string()).map_err(|e| {
        FrontendError::InvalidHir {
            message: format!("{file}: error: {e}"),
            raw_reply: text.to_string(),
            usage: None,
        }
    })?;

    Ok((skeleton, diagnostics))
}

/// The `kind` string [`Ty`] serializes as. No wildcard arm: adding a `Ty`
/// variant without updating this function is a compile error, which is the
/// forcing function that keeps [`build_system_prompt`] from silently drifting out
/// of sync with `hir.rs`. Test-only: exists solely to back
/// `prompt_mentions_every_hir_node_kind` below.
#[cfg(test)]
fn ty_kind_name(ty: &Ty) -> &'static str {
    match ty {
        Ty::I64 => "i64",
        Ty::F64 => "f64",
        Ty::Bool => "bool",
        Ty::Str => "str",
        Ty::Unit => "unit",
        Ty::Array { .. } => "array",
        Ty::Adt(_) => "adt",
        Ty::Box(_) => "box",
        Ty::Owned(_) => "owned",
        Ty::Ptr => "ptr",
        Ty::Byte => "byte",
    }
}

#[cfg(test)]
fn bin_op_kind_name(op: BinOp) -> &'static str {
    match op {
        BinOp::Add => "add",
        BinOp::Sub => "sub",
        BinOp::Mul => "mul",
        BinOp::Div => "div",
        BinOp::Rem => "rem",
        BinOp::Eq => "eq",
        BinOp::Ne => "ne",
        BinOp::Lt => "lt",
        BinOp::Le => "le",
        BinOp::Gt => "gt",
        BinOp::Ge => "ge",
        BinOp::And => "and",
        BinOp::Or => "or",
        BinOp::Concat => "concat",
    }
}

#[cfg(test)]
fn unary_op_kind_name(op: UnaryOp) -> &'static str {
    match op {
        UnaryOp::Neg => "neg",
        UnaryOp::Not => "not",
    }
}

#[cfg(test)]
fn expr_kind_name(expr: &Expr) -> &'static str {
    match expr {
        Expr::IntLit { .. } => "int_lit",
        Expr::FloatLit { .. } => "float_lit",
        Expr::BoolLit { .. } => "bool_lit",
        Expr::StrLit { .. } => "str_lit",
        Expr::Var { .. } => "var",
        Expr::Call { .. } => "call",
        Expr::Binary { .. } => "binary",
        Expr::ArrayLit { .. } => "array_lit",
        Expr::Index { .. } => "index",
        Expr::AdtLit { .. } => "adt_lit",
        Expr::AdtTag { .. } => "adt_tag",
        Expr::AdtField { .. } => "adt_field",
        Expr::Box { .. } => "box",
        Expr::Unbox { .. } => "unbox",
        Expr::Unary { .. } => "unary",
        Expr::Extern { .. } => "extern",
        Expr::Alloc { .. } => "alloc",
        Expr::Load { .. } => "load",
        Expr::Cast { .. } => "cast",
    }
}

#[cfg(test)]
fn stmt_kind_name(stmt: &Stmt) -> &'static str {
    match stmt {
        Stmt::Expr { .. } => "expr",
        Stmt::Return { .. } => "return",
        Stmt::Let { .. } => "let",
        Stmt::Assign { .. } => "assign",
        Stmt::Label { .. } => "label",
        Stmt::Jump { .. } => "jump",
        Stmt::CondJump { .. } => "cond_jump",
        Stmt::Defer { .. } => "defer",
        Stmt::Store { .. } => "store",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One instance of every `Ty`, `BinOp`, `Expr`, and `Stmt` variant --
    /// deliberately constructed, not derived, so `ty_kind_name` etc. above
    /// stay the single source of truth enforced by the compiler.
    fn every_ty() -> Vec<Ty> {
        vec![
            Ty::I64,
            Ty::F64,
            Ty::Bool,
            Ty::Str,
            Ty::Unit,
            Ty::Array {
                elem: Box::new(Ty::I64),
                len: 1,
            },
            Ty::Adt("Point".to_string()),
            Ty::Box(Box::new(Ty::Adt("Point".to_string()))),
            Ty::Owned(Box::new(Ty::Adt("Point".to_string()))),
            Ty::Ptr,
            Ty::Byte,
        ]
    }

    fn every_bin_op() -> Vec<BinOp> {
        vec![
            BinOp::Add,
            BinOp::Sub,
            BinOp::Mul,
            BinOp::Div,
            BinOp::Rem,
            BinOp::Eq,
            BinOp::Ne,
            BinOp::Lt,
            BinOp::Le,
            BinOp::Gt,
            BinOp::Ge,
            BinOp::And,
            BinOp::Or,
            BinOp::Concat,
        ]
    }

    fn every_unary_op() -> Vec<UnaryOp> {
        vec![UnaryOp::Neg, UnaryOp::Not]
    }

    fn every_expr() -> Vec<Expr> {
        vec![
            Expr::IntLit {
                value: 0,
                ty: Ty::I64,
            },
            Expr::FloatLit {
                value: 0.0,
                ty: Ty::F64,
            },
            Expr::BoolLit {
                value: true,
                ty: Ty::Bool,
            },
            Expr::StrLit {
                value: String::new(),
                ty: Ty::Str,
            },
            Expr::Var {
                name: "x".to_string(),
                ty: Ty::I64,
            },
            Expr::Call {
                callee: "f".to_string(),
                args: vec![],
                ty: Ty::Unit,
            },
            Expr::Binary {
                op: BinOp::Add,
                lhs: Box::new(Expr::IntLit {
                    value: 0,
                    ty: Ty::I64,
                }),
                rhs: Box::new(Expr::IntLit {
                    value: 0,
                    ty: Ty::I64,
                }),
                ty: Ty::I64,
            },
            Expr::Unary {
                op: UnaryOp::Neg,
                value: Box::new(Expr::IntLit {
                    value: 0,
                    ty: Ty::I64,
                }),
                ty: Ty::I64,
            },
            Expr::ArrayLit {
                elements: vec![Expr::IntLit {
                    value: 0,
                    ty: Ty::I64,
                }],
                ty: Ty::Array {
                    elem: Box::new(Ty::I64),
                    len: 1,
                },
            },
            Expr::Index {
                array: Box::new(Expr::ArrayLit {
                    elements: vec![Expr::IntLit {
                        value: 0,
                        ty: Ty::I64,
                    }],
                    ty: Ty::Array {
                        elem: Box::new(Ty::I64),
                        len: 1,
                    },
                }),
                index: Box::new(Expr::IntLit {
                    value: 0,
                    ty: Ty::I64,
                }),
                ty: Ty::I64,
            },
            Expr::AdtLit {
                adt: "Point".to_string(),
                variant: "Point".to_string(),
                fields: vec![FieldInit {
                    name: "x".to_string(),
                    value: Expr::IntLit {
                        value: 0,
                        ty: Ty::I64,
                    },
                }],
                ty: Ty::Adt("Point".to_string()),
            },
            Expr::AdtTag {
                value: Box::new(Expr::Var {
                    name: "p".to_string(),
                    ty: Ty::Adt("Point".to_string()),
                }),
                ty: Ty::I64,
            },
            Expr::AdtField {
                value: Box::new(Expr::Var {
                    name: "p".to_string(),
                    ty: Ty::Adt("Point".to_string()),
                }),
                variant: "Point".to_string(),
                field: "x".to_string(),
                ty: Ty::I64,
            },
            Expr::Box {
                value: Box::new(Expr::Var {
                    name: "p".to_string(),
                    ty: Ty::Adt("Point".to_string()),
                }),
                ty: Ty::Box(Box::new(Ty::Adt("Point".to_string()))),
            },
            Expr::Unbox {
                value: Box::new(Expr::Var {
                    name: "bp".to_string(),
                    ty: Ty::Box(Box::new(Ty::Adt("Point".to_string()))),
                }),
                ty: Ty::Adt("Point".to_string()),
            },
            Expr::Extern {
                symbol: "sqrt".to_string(),
                args: vec![Expr::FloatLit {
                    value: 0.0,
                    ty: Ty::F64,
                }],
                param_tys: vec![Ty::F64],
                variadic_args: vec![],
                ty: Ty::F64,
            },
            Expr::Alloc {
                size: Box::new(Expr::IntLit {
                    value: 8,
                    ty: Ty::I64,
                }),
                ty: Ty::Ptr,
            },
            Expr::Load {
                ptr: Box::new(Expr::Alloc {
                    size: Box::new(Expr::IntLit {
                        value: 8,
                        ty: Ty::I64,
                    }),
                    ty: Ty::Ptr,
                }),
                offset: Box::new(Expr::IntLit {
                    value: 0,
                    ty: Ty::I64,
                }),
                ty: Ty::I64,
            },
            Expr::Cast {
                value: Box::new(Expr::IntLit {
                    value: 65,
                    ty: Ty::I64,
                }),
                to: Ty::Byte,
                ty: Ty::Byte,
            },
        ]
    }

    fn every_stmt() -> Vec<Stmt> {
        vec![
            Stmt::Expr {
                expr: Expr::IntLit {
                    value: 0,
                    ty: Ty::I64,
                },
            },
            Stmt::Return { value: None },
            Stmt::Let {
                name: "x".to_string(),
                ty: Ty::I64,
                value: Expr::IntLit {
                    value: 0,
                    ty: Ty::I64,
                },
            },
            Stmt::Assign {
                name: "x".to_string(),
                value: Expr::IntLit {
                    value: 0,
                    ty: Ty::I64,
                },
            },
            Stmt::Label {
                name: "l0".to_string(),
            },
            Stmt::Jump {
                target: "l0".to_string(),
            },
            Stmt::CondJump {
                cond: Expr::BoolLit {
                    value: true,
                    ty: Ty::Bool,
                },
                if_true: "l0".to_string(),
                if_false: "l0".to_string(),
            },
            Stmt::Defer {
                expr: Expr::Call {
                    callee: "f".to_string(),
                    args: vec![],
                    ty: Ty::Unit,
                },
            },
            Stmt::Store {
                ptr: Expr::Alloc {
                    size: Box::new(Expr::IntLit {
                        value: 8,
                        ty: Ty::I64,
                    }),
                    ty: Ty::Ptr,
                },
                offset: Expr::IntLit {
                    value: 0,
                    ty: Ty::I64,
                },
                value: Expr::IntLit {
                    value: 0,
                    ty: Ty::I64,
                },
            },
        ]
    }

    #[test]
    fn prompt_mentions_every_hir_node_kind() {
        for ty in every_ty() {
            let name = ty_kind_name(&ty);
            assert!(
                SYSTEM_PROMPT_TEMPLATE.contains(&format!("\"{name}\"")),
                "SYSTEM_PROMPT_TEMPLATE is missing Ty variant `{name}`"
            );
        }
        for op in every_bin_op() {
            let name = bin_op_kind_name(op);
            assert!(
                SYSTEM_PROMPT_TEMPLATE.contains(&format!("\"{name}\"")),
                "SYSTEM_PROMPT_TEMPLATE is missing BinOp variant `{name}`"
            );
        }
        for op in every_unary_op() {
            let name = unary_op_kind_name(op);
            assert!(
                SYSTEM_PROMPT_TEMPLATE.contains(&format!("\"{name}\"")),
                "SYSTEM_PROMPT_TEMPLATE is missing UnaryOp variant `{name}`"
            );
        }
        for expr in every_expr() {
            let name = expr_kind_name(&expr);
            assert!(
                SYSTEM_PROMPT_TEMPLATE.contains(&format!("\"kind\": \"{name}\"")),
                "SYSTEM_PROMPT_TEMPLATE is missing Expr variant `{name}`"
            );
        }
        for stmt in every_stmt() {
            let name = stmt_kind_name(&stmt);
            assert!(
                SYSTEM_PROMPT_TEMPLATE.contains(&format!("\"kind\": \"{name}\"")),
                "SYSTEM_PROMPT_TEMPLATE is missing Stmt variant `{name}`"
            );
        }
    }

    #[test]
    fn prompt_mentions_print_as_a_std_provided_function_and_envelope_shape() {
        // `print` is no longer a compiler intrinsic (SPEC.md "Native
        // Primitives, Part 4a") -- it's an ordinary `lib/std/io.nir`-
        // exported function, so the prompt just needs to still mention it
        // (e.g. in a library-import example), not a `hir::PRINT_INTRINSIC`
        // constant, which no longer exists.
        assert!(SYSTEM_PROMPT_TEMPLATE.contains("print"));
        assert!(SYSTEM_PROMPT_TEMPLATE.contains("\"diagnostics\""));
        assert!(SYSTEM_PROMPT_TEMPLATE.contains("\"hir\""));
    }

    #[test]
    fn build_system_prompt_with_no_libraries_omits_the_stdlib_section() {
        let prompt = build_system_prompt(&[]);
        assert!(!prompt.contains("the following functions are exported by a hand-authored"));
        // The rest of the template (schema/rules) is still there unchanged.
        assert!(prompt.contains("\"diagnostics\""));
    }

    #[test]
    fn build_system_prompt_lists_only_exported_functions_with_exact_signature_and_doc() {
        let module = hir::Module {
            name: "mylib".to_string(),
            exports: vec!["helper".to_string()],
            imports: vec![],
            adts: vec![],
            doc: "a test library".to_string(),
            functions: vec![
                Function {
                    name: "helper".to_string(),
                    params: vec![Param {
                        name: "x".to_string(),
                        ty: Ty::I64,
                    }],
                    ret_ty: Ty::Str,
                    body: vec![],
                    doc: "does helper things".to_string(),
                },
                Function {
                    name: "not_exported".to_string(),
                    params: vec![],
                    ret_ty: Ty::Unit,
                    body: vec![],
                    doc: "should never appear".to_string(),
                },
            ],
        };

        let prompt = build_system_prompt(std::slice::from_ref(&module));
        assert!(prompt.contains("naturalc's standard library"));
        assert!(prompt.contains(
            r#""helper" -- `{"name":"helper","params":["i64"],"ret_ty":"str"}`. does helper things"#
        ));
        assert!(!prompt.contains("not_exported"));
        assert!(!prompt.contains("should never appear"));
    }

    #[test]
    fn build_system_prompt_lists_a_function_with_no_doc_as_signature_only() {
        let module = hir::Module {
            name: "mylib".to_string(),
            exports: vec!["undocumented".to_string()],
            imports: vec![],
            adts: vec![],
            doc: String::new(),
            functions: vec![Function {
                name: "undocumented".to_string(),
                params: vec![],
                ret_ty: Ty::Unit,
                body: vec![],
                doc: String::new(),
            }],
        };

        let prompt = build_system_prompt(&[module]);
        assert!(prompt.contains(
            r#""undocumented" -- `{"name":"undocumented","params":[],"ret_ty":"unit"}`."#
        ));
    }

    #[test]
    fn prompt_mentions_exit_as_a_std_provided_function() {
        // Same rationale as the print test above -- `exit` is an ordinary
        // `lib/std/process.nir`-exported function now, not
        // `hir::EXIT_INTRINSIC`.
        assert!(SYSTEM_PROMPT_TEMPLATE.contains("exit"));
    }

    #[test]
    fn prompt_documents_the_skeleton_envelope_shape_and_its_missing_body_field() {
        assert!(SYSTEM_PROMPT_TEMPLATE.contains("\"skeleton\""));
        assert!(SYSTEM_PROMPT_TEMPLATE.contains("Pass 1"));
        assert!(SYSTEM_PROMPT_TEMPLATE.contains("NO \"body\" field"));
    }

    #[test]
    fn prompt_documents_other_skeletons_context_for_pass_2() {
        assert!(SYSTEM_PROMPT_TEMPLATE.contains("Other modules already confirmed in this compile"));
        assert!(SYSTEM_PROMPT_TEMPLATE.contains("never redeclare"));
    }

    #[test]
    fn prompt_skeleton_section_covers_every_moduleskeleton_and_functionsignature_field() {
        // ModuleSkeleton/FunctionSignature (hir.rs) are a strict subset of
        // Module/Function's fields, all of which the Module/Function schema
        // text already documents by name -- this test is the Task 55
        // extension of the no-wildcard sync pattern to the skeleton types
        // specifically: it fails if a field is ever renamed on one side
        // without the other, or if the "no body" callout regresses.
        for field in [
            "\"name\"",
            "\"exports\"",
            "\"imports\"",
            "\"adts\"",
            "\"functions\"",
            "\"params\"",
            "\"ret_ty\"",
            "\"doc\"",
        ] {
            assert!(
                SYSTEM_PROMPT_TEMPLATE.contains(field),
                "SYSTEM_PROMPT_TEMPLATE is missing ModuleSkeleton/FunctionSignature field {field}"
            );
        }
    }

    #[test]
    fn prompt_mentions_the_free_intrinsic() {
        assert!(SYSTEM_PROMPT_TEMPLATE.contains(hir::DEALLOC_INTRINSIC));
    }

    #[test]
    fn prompt_documents_the_generalized_bare_statement_rule() {
        assert!(SYSTEM_PROMPT_TEMPLATE.contains("\"ty\": \"unit\""));
        assert!(SYSTEM_PROMPT_TEMPLATE.contains("returns \"unit\""));
        assert!(SYSTEM_PROMPT_TEMPLATE.contains("not just"));
    }

    #[test]
    fn prompt_documents_the_optional_line_field_as_omit_rather_than_guess() {
        assert!(SYSTEM_PROMPT_TEMPLATE.contains("\"line\""));
        assert!(SYSTEM_PROMPT_TEMPLATE.contains("omit"));
    }

    #[test]
    fn prompt_documents_adt_validity_rules() {
        for rule in [
            "\"adt\" names a declared ADT",
            "\"variant\" exists on it",
            "\"value\" must be ADT-typed",
            "\"field\" must exist on that ADT",
        ] {
            assert!(
                SYSTEM_PROMPT_TEMPLATE.contains(rule),
                "SYSTEM_PROMPT_TEMPLATE is missing ADT validity rule: {rule}"
            );
        }
    }

    #[test]
    fn prompt_distinguishes_checked_and_raw_indirection() {
        assert!(
            SYSTEM_PROMPT_TEMPLATE.contains("\"box\"/\"owned\" provide checked heap indirection")
        );
        assert!(SYSTEM_PROMPT_TEMPLATE.contains("\"ptr\" provides raw unchecked indirection"));
    }

    #[test]
    fn prompt_documents_owned_defer_ordering() {
        assert!(
            SYSTEM_PROMPT_TEMPLATE
                .contains("For \"box\", defer deallocation immediately after allocation")
        );
        assert!(SYSTEM_PROMPT_TEMPLATE.contains(
            "For \"owned\", perform every \"unbox\" read before writing the deallocation/defer statement"
        ));
        assert!(SYSTEM_PROMPT_TEMPLATE.contains("the statement consumes the variable"));
    }

    /// Extracts the first balanced top-level `{...}` JSON object starting
    /// at or after `from` in `text`.
    fn extract_json_object(text: &str, from: usize) -> &str {
        let region = &text[from..];
        let open = region.find('{').expect("expected a `{` after the marker");
        let mut depth = 0i32;
        for (i, c) in region[open..].char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return &region[open..=open + i];
                    }
                }
                _ => {}
            }
        }
        panic!("unbalanced braces while extracting a JSON example");
    }

    #[test]
    fn every_prompt_example_is_itself_a_valid_envelope() {
        // Each "Example --" block's JSON must itself parse and validate --
        // otherwise the few-shot examples would be teaching the model to
        // produce invalid output. Scoped to just those markers (rather than
        // every balanced `{...}` in the prompt) so inline schema
        // descriptions like `Module: { "name": string, ... }`, which are
        // not themselves valid JSON, aren't mistaken for examples.
        let marker = "Example --";
        let mut examples = Vec::new();
        let mut search_from = 0;
        while let Some(rel) = SYSTEM_PROMPT_TEMPLATE[search_from..].find(marker) {
            let marker_at = search_from + rel;
            examples.push(extract_json_object(SYSTEM_PROMPT_TEMPLATE, marker_at));
            search_from = marker_at + marker.len();
        }

        assert!(
            examples.len() >= 3,
            "expected at least 3 \"Example --\" blocks in SYSTEM_PROMPT_TEMPLATE"
        );
        let mut saw_a_skeleton_example = false;
        for example in examples {
            let value: serde_json::Value =
                serde_json::from_str(example).expect("example should itself be valid JSON");
            if value.get("skeleton").is_some() {
                saw_a_skeleton_example = true;
                let (_skeleton, _diags) = parse_skeleton_envelope(example, "prompt-example")
                    .unwrap_or_else(|e| panic!("SYSTEM_PROMPT_TEMPLATE skeleton example failed to parse/validate: {e}\n{example}"));
            } else {
                let (_hir, _diags) = parse_envelope(example, "prompt-example")
                    .unwrap_or_else(|e| panic!("SYSTEM_PROMPT_TEMPLATE example failed to parse/validate: {e}\n{example}"));
            }
        }
        assert!(
            saw_a_skeleton_example,
            "expected at least one \"skeleton\" envelope example in SYSTEM_PROMPT_TEMPLATE (Task 55)"
        );
    }

    #[test]
    fn strip_markdown_fence_removes_a_json_tagged_fence() {
        let fenced = "```json\n{\"a\": 1}\n```";
        assert_eq!(strip_markdown_fence(fenced), "{\"a\": 1}");
    }

    #[test]
    fn strip_markdown_fence_removes_a_bare_fence() {
        let fenced = "```\n{\"a\": 1}\n```";
        assert_eq!(strip_markdown_fence(fenced), "{\"a\": 1}");
    }

    #[test]
    fn strip_markdown_fence_leaves_unfenced_text_unchanged() {
        assert_eq!(strip_markdown_fence("{\"a\": 1}"), "{\"a\": 1}");
    }

    #[test]
    fn parse_envelope_recovers_from_a_markdown_fenced_reply() {
        let envelope = serde_json::json!({
            "diagnostics": [],
            "hir": {
                "name": "main",
                "exports": [],
                "imports": [],
                "functions": [{
                    "name": "main",
                    "params": [],
                    "ret_ty": "i64",
                    "body": [{"kind": "return", "value": {"kind": "int_lit", "value": 0, "ty": "i64"}}]
                }]
            }
        })
        .to_string();
        let fenced = format!("```json\n{envelope}\n```");

        let (hir, diagnostics) = parse_envelope(&fenced, "main.txt")
            .expect("a markdown-fenced envelope should still parse");
        assert_eq!(hir.name, "main");
        assert!(diagnostics.is_empty());
    }

    #[test]
    fn parses_a_well_formed_envelope_with_a_warning() {
        let text = serde_json::json!({
            "diagnostics": [{"severity": "warning", "message": "assumed defaults"}],
            "hir": {
                "name": "main",
                "exports": [],
                "imports": [],
                "functions": [{
                    "name": "main",
                    "params": [],
                    "ret_ty": "i64",
                    "body": [{"kind": "return", "value": {"kind": "int_lit", "value": 0, "ty": "i64"}}]
                }]
            }
        })
        .to_string();

        let (hir, diagnostics) = parse_envelope(&text, "main.txt").expect("should parse");
        assert_eq!(hir.name, "main");
        assert_eq!(diagnostics.len(), 1);
        assert!(!diagnostics[0].is_error());
        assert_eq!(diagnostics[0].message, "assumed defaults");
        assert_eq!(
            diagnostics[0].line, None,
            "a reply without \"line\" should leave it None"
        );
    }

    #[test]
    fn parses_a_diagnostic_that_includes_a_line_number() {
        let text = serde_json::json!({
            "diagnostics": [{"severity": "warning", "message": "assumed defaults", "line": 3}],
            "hir": {
                "name": "main",
                "exports": [],
                "imports": [],
                "functions": [{
                    "name": "main",
                    "params": [],
                    "ret_ty": "i64",
                    "body": [{"kind": "return", "value": {"kind": "int_lit", "value": 0, "ty": "i64"}}]
                }]
            }
        })
        .to_string();

        let (_hir, diagnostics) = parse_envelope(&text, "main.txt").expect("should parse");
        assert_eq!(diagnostics[0].line, Some(3));
        assert_eq!(
            diagnostics[0].to_string(),
            "main.txt:3: warning: assumed defaults"
        );
    }

    #[test]
    fn parses_an_envelope_with_an_error_diagnostic_and_placeholder_hir() {
        let text = serde_json::json!({
            "diagnostics": [{"severity": "error", "message": "incomprehensible input"}],
            "hir": {
                "name": "main",
                "exports": [],
                "imports": [],
                "functions": [{
                    "name": "main",
                    "params": [],
                    "ret_ty": "i64",
                    "body": [{"kind": "return", "value": {"kind": "int_lit", "value": 0, "ty": "i64"}}]
                }]
            }
        })
        .to_string();

        let (_hir, diagnostics) = parse_envelope(&text, "main.txt").expect("should still parse");
        assert_eq!(diagnostics.len(), 1);
        assert!(diagnostics[0].is_error());
    }

    #[test]
    fn unknown_severity_is_rejected() {
        let text = serde_json::json!({
            "diagnostics": [{"severity": "info", "message": "huh"}],
            "hir": {"name": "main", "exports": [], "imports": [], "functions": []}
        })
        .to_string();

        let err = parse_envelope(&text, "main.txt").expect_err("unknown severity should fail");
        assert!(err.to_string().contains("unknown diagnostic severity"));
    }

    #[test]
    fn missing_hir_field_is_a_clear_error() {
        let text = serde_json::json!({"diagnostics": []}).to_string();
        let err = parse_envelope(&text, "main.txt").expect_err("missing hir should fail");
        assert!(err.to_string().contains("main.txt"));
    }

    #[test]
    fn invalid_hir_inside_a_valid_envelope_is_a_clear_error() {
        let text = serde_json::json!({
            "diagnostics": [],
            "hir": {"name": "main", "exports": [], "imports": [], "functions": [], "bogus": true}
        })
        .to_string();

        let err = parse_envelope(&text, "main.txt").expect_err("unknown HIR field should fail");
        assert!(err.to_string().contains("main.txt"));
    }

    #[test]
    fn parses_a_well_formed_skeleton_envelope_with_a_warning() {
        let text = serde_json::json!({
            "diagnostics": [{"severity": "warning", "message": "assumed defaults"}],
            "skeleton": {
                "name": "main",
                "exports": ["add_one"],
                "imports": [],
                "adts": [],
                "functions": [{
                    "name": "add_one",
                    "params": [{"name": "x", "ty": "i64"}],
                    "ret_ty": "i64"
                }]
            }
        })
        .to_string();

        let (skeleton, diagnostics) =
            parse_skeleton_envelope(&text, "main.txt").expect("should parse");
        assert_eq!(skeleton.name, "main");
        assert_eq!(skeleton.exports, vec!["add_one".to_string()]);
        assert_eq!(skeleton.functions.len(), 1);
        assert_eq!(diagnostics.len(), 1);
        assert!(!diagnostics[0].is_error());
    }

    #[test]
    fn skeleton_envelope_recovers_from_a_markdown_fenced_reply() {
        let envelope = serde_json::json!({
            "diagnostics": [],
            "skeleton": {
                "name": "main",
                "exports": [],
                "imports": [],
                "adts": [],
                "functions": []
            }
        })
        .to_string();
        let fenced = format!("```json\n{envelope}\n```");

        let (skeleton, diagnostics) = parse_skeleton_envelope(&fenced, "main.txt")
            .expect("a markdown-fenced skeleton envelope should still parse");
        assert_eq!(skeleton.name, "main");
        assert!(diagnostics.is_empty());
    }

    #[test]
    fn a_skeleton_with_a_body_field_is_rejected() {
        let text = serde_json::json!({
            "diagnostics": [],
            "skeleton": {
                "name": "main",
                "exports": [],
                "imports": [],
                "adts": [],
                "functions": [{
                    "name": "main",
                    "params": [],
                    "ret_ty": "i64",
                    "body": [{"kind": "return", "value": {"kind": "int_lit", "value": 0, "ty": "i64"}}]
                }]
            }
        })
        .to_string();

        let err = parse_skeleton_envelope(&text, "main.txt")
            .expect_err("a body field on a skeleton function should be rejected");
        assert!(err.to_string().contains("main.txt"));
    }

    #[test]
    fn a_bad_skeleton_reply_names_the_function_at_fault() {
        let reply = r#"{ "diagnostics": [], "skeleton": { "name": "m", "functions": [ { "name": "f" } ] } }"#;
        let Err(FrontendError::InvalidHir { message, .. }) = parse_skeleton_envelope(reply, "x.md")
        else {
            panic!("a signature without ret_ty should be rejected");
        };
        assert!(
            message.contains("functions[0] (`f`): missing field `ret_ty`"),
            "{message}"
        );
    }

    #[test]
    fn missing_skeleton_field_is_a_clear_error() {
        let text = serde_json::json!({"diagnostics": []}).to_string();
        let err =
            parse_skeleton_envelope(&text, "main.txt").expect_err("missing skeleton should fail");
        assert!(err.to_string().contains("main.txt"));
    }

    #[test]
    fn unknown_severity_is_rejected_in_a_skeleton_envelope() {
        let text = serde_json::json!({
            "diagnostics": [{"severity": "info", "message": "huh"}],
            "skeleton": {"name": "main", "exports": [], "imports": [], "adts": [], "functions": []}
        })
        .to_string();

        let err =
            parse_skeleton_envelope(&text, "main.txt").expect_err("unknown severity should fail");
        assert!(err.to_string().contains("unknown diagnostic severity"));
    }
}
