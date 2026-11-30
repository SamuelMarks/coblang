//! Safe MLIR dialect builders (`arith`, `cf`, `func`, `llvm`, `scf`) and `DialectRegistry`.

/// `arith` integer arithmetic, cast, and comparison builders.
pub mod arith;
/// `cf` unstructured control-flow branch builders.
pub mod cf;
/// `func` function definition, call, and return builders.
pub mod func;
/// `llvm` pointer/array types, linkage attributes, and memory/intrinsic builders.
pub mod llvm;
/// `scf` structured `if`/`for`/`yield` builders.
pub mod scf;

pub use crate::context::DialectRegistry;
