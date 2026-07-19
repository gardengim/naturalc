; ModuleID = 'helper'
@.fmt.s = private unnamed_addr constant [3 x i8] c"%s\00"
@.fmt.i64 = private unnamed_addr constant [5 x i8] c"%lld\00"
@.fmt.f64 = private unnamed_addr constant [3 x i8] c"%f\00"

declare i32 @printf(ptr, ...)
declare void @abort() noreturn
declare void @_exit(i32) noreturn
declare i64 @strtoll(ptr, ptr, i32)
declare double @strtod(ptr, ptr)
declare i32 @dprintf(i32, ptr, ...)
declare i32 @strcmp(ptr, ptr)

define i64 @add_one(i64 %arg.n) {
entry:
  %t0 = alloca i64
  store i64 %arg.n, ptr %t0
  %t1 = load i64, ptr %t0
  %t2 = add i64 %t1, 1
  ret i64 %t2
}

