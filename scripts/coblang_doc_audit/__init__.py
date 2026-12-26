# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""Modular 5-way documentation coverage auditors for Rust, C/C++, and POSIX/Bash Shell.

Provides token- and structure-aware 100% documentation coverage verification across:
- Rust (`*.rs`): file `//!`, modules, types, fields, enum variants, functions, and `# Arguments`.
- C / C++ (`*.c`, `*.cpp`, `*.h`, `*.hpp`): Doxygen `@file`, structs/unions, fields, `@param`, `@return`, and CMake `src/` layout.
- Shell (`*.sh`): file `@file`/`@module`/`@exit` headers, function `@fn`/`@brief`/`@return` blocks, and `@arg` parameter parity.
"""

from __future__ import annotations

from coblang_doc_audit.c_cpp_auditor import (
    _c_return_is_non_void,
    _split_c_params,
    audit_c_cpp_doc_coverage,
    audit_c_cpp_file_text,
    discover_c_cpp_files,
    verify_cmake_cpp_layout,
)
from coblang_doc_audit.cache import DocAuditCache, FileAuditOutcome
from coblang_doc_audit.rust_auditor import (
    _audit_enum_variants,
    _audit_named_fields,
    _audit_rust_scope,
    _has_leading_inner_doc,
    _RustAuditAcc,
    audit_rust_doc_coverage,
    audit_rust_file_text,
    discover_rust_files,
)
from coblang_doc_audit.rust_lexer import (
    EXCLUDED_REPO_DIRS,
    ITEM_QUALIFIERS,
    RustToken,
    _extract_pattern_bindings,
    _find_matching_delim,
    _inspect_attribute,
    _parse_fn_parameter_bindings,
    _skip_angle_generics,
    _split_top_level_commas,
    _unquote_rust_str,
    tokenize_rust,
)
from coblang_doc_audit.shell_auditor import (
    audit_shell_doc_coverage,
    audit_shell_file_text,
    discover_shell_files,
)

__all__ = [
    "EXCLUDED_REPO_DIRS",
    "ITEM_QUALIFIERS",
    "DocAuditCache",
    "FileAuditOutcome",
    "RustToken",
    "_RustAuditAcc",
    "_audit_enum_variants",
    "_audit_named_fields",
    "_audit_rust_scope",
    "_c_return_is_non_void",
    "_extract_pattern_bindings",
    "_find_matching_delim",
    "_has_leading_inner_doc",
    "_inspect_attribute",
    "_parse_fn_parameter_bindings",
    "_skip_angle_generics",
    "_split_c_params",
    "_split_top_level_commas",
    "_unquote_rust_str",
    "audit_c_cpp_doc_coverage",
    "audit_c_cpp_file_text",
    "audit_rust_doc_coverage",
    "audit_rust_file_text",
    "audit_shell_doc_coverage",
    "audit_shell_file_text",
    "discover_c_cpp_files",
    "discover_rust_files",
    "discover_shell_files",
    "tokenize_rust",
    "verify_cmake_cpp_layout",
]
