//! Audited dual-version **LLVM 20 / LLVM 23** and **MLIR 20 / MLIR 23** C-API bindings and safe IR builders.
//!
//! Exposes:
//! - Safe `melior`-compatible [`Context`], [`ir`], [`dialect`], [`pass`], and [`utility`] modules so
//!   `coblang-mlir` remains 100% `#![forbid(unsafe_code)]`.
//! - Audited raw [`mlir_c`] and [`llvm_c`] FFI modules consumed by `coblang-codegen`.
//! - [`active_llvm_toolchain_version`] reporting whether the binary was linked against LLVM/MLIR `20` or `23`.

/// Safe `Context`, `DialectRegistry`, and active toolchain version query.
pub mod context;
/// Safe `arith`, `cf`, `func`, `llvm`, and `scf` dialect builders.
pub mod dialect;
/// Safe lifetime-branded MLIR IR types (`Location`, `Module`, `Block`, `Region`, `Operation`, `Type`, `Attribute`,
///
/// `Value`).
pub mod ir;
/// Audited `#[repr(C)]` LLVM 20/23 C-API types, enums, and `extern "C"` declarations.
pub mod llvm_c;
/// Audited `#[repr(C)]` MLIR 20/23 C-API types and `extern "C"` declarations.
pub mod mlir_c;
/// Safe `Pass`, `PassManager`, and normalized MLIR 20/23 pass constructors.
pub mod pass;
/// Safe `StringRef` byte-slice wrapper.
pub mod string_ref;
/// Pure-safe LLVM/MLIR 20 & 23 toolchain discovery and `llvm-config` link-directive parsers.
pub mod toolchain_config;
/// Dialect, pass, and LLVM IR translation registration helpers.
pub mod utility;

/// Unified workspace error type alias matching `melior::Error`.
pub type Error = coblang_common::CoblangError;

pub use context::{Context, active_llvm_toolchain_version};
pub use string_ref::StringRef;
