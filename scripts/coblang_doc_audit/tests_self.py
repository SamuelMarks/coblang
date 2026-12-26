# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""Branch-complete unit test suite for `coblang_doc_audit` (Rust, C/C++, Shell, and SHA-256 cache)."""

from __future__ import annotations

import os
import pathlib
import tempfile
import unittest
from collections.abc import Callable
from unittest import mock

from coblang_doc_audit.c_cpp_auditor import (
    _c_return_is_non_void,
    _split_c_params,
    audit_c_cpp_doc_coverage,
    audit_c_cpp_file_text,
    verify_cmake_cpp_layout,
)
from coblang_doc_audit.cache import (
    CACHE_SCHEMA_VERSION,
    DocAuditCache,
    resolve_default_doc_cache_path,
)
from coblang_doc_audit.rust_auditor import (
    _audit_rust_scope,
    _has_leading_inner_doc,
    _RustAuditAcc,
    audit_rust_doc_coverage,
)
from coblang_doc_audit.rust_lexer import (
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
)


class DocCoverageAuditSelfTests(unittest.TestCase):
    """Branch-complete unit tests for Rust, C/C++, Shell, and cache documentation coverage modules."""

    def test_cache_hit_miss_corruption_and_git_resolution(self) -> None:
        """Exercises `DocAuditCache` and `resolve_default_doc_cache_path` across all branches."""
        with tempfile.TemporaryDirectory() as tmp_raw:
            tmp = pathlib.Path(tmp_raw)
            self.assertIsNone(resolve_default_doc_cache_path(tmp))
            (tmp / ".git").mkdir()
            resolved = resolve_default_doc_cache_path(tmp)
            self.assertIsNotNone(resolved)
            with mock.patch.dict(os.environ, {"COBLANG_NO_QUALITY_CACHE": "1"}):
                self.assertIsNone(resolve_default_doc_cache_path(tmp))

            # Disabled cache (`None`)
            disabled = DocAuditCache(None)
            calls = 0

            def _compute(src: str, rel: str) -> tuple[int, int, list[str]]:
                """Counts compute invocations for cache hit/miss verification.

                Args:
                    src: Source text.
                    rel: Relative path label.

                Returns:
                    Synthetic `(documented, total, errors)` tuple.
                """
                nonlocal calls
                calls += 1
                return (1, 1, []) if "ok" in src else (0, 1, [f"{rel}:1: bad"])

            out1 = disabled.audit_or_get("rust", "a.rs", "ok", _compute)
            self.assertEqual((out1.documented, out1.total, out1.errors), (1, 1, ()))
            disabled.save()
            self.assertEqual(calls, 1)

            # Disk-backed cache: miss -> save -> reload hit -> content change miss
            c_file = tmp / "cache" / "doc.json"
            c1 = DocAuditCache(c_file)
            c1.save()  # Not dirty -> no-op branch
            self.assertFalse(c_file.exists())
            _ = c1.audit_or_get("rust", "a.rs", "ok", _compute)
            self.assertEqual(calls, 2)
            # In-memory cache hit
            _ = c1.audit_or_get("rust", "a.rs", "ok", _compute)
            self.assertEqual(calls, 2)
            c1.save()
            self.assertTrue(c_file.is_file())

            c2 = DocAuditCache(c_file)
            _ = c2.audit_or_get("rust", "a.rs", "ok", _compute)
            self.assertEqual(calls, 2)
            fail_out = c2.audit_or_get("rust", "a.rs", "bad", _compute)
            self.assertEqual(calls, 3)
            self.assertEqual(len(fail_out.errors), 1)

            # Corrupt JSON, wrong schema, and non-dict `entries` branches
            c_file.write_text("{corrupt", encoding="utf-8")
            _ = DocAuditCache(c_file)
            c_file.write_text('{"schema": "wrong"}', encoding="utf-8")
            _ = DocAuditCache(c_file)
            c_file.write_text(
                f'{{"schema": "{CACHE_SCHEMA_VERSION}", "entries": []}}',
                encoding="utf-8",
            )
            _ = DocAuditCache(c_file)

    def test_shell_5way_doc_auditor_branches(self) -> None:
        """Exercises `audit_shell_file_text` and `audit_shell_doc_coverage` across all branches."""
        good_sh = (
            "#!/usr/bin/env bash\n"
            "\n"
            "# @file scripts/demo.sh\n"
            "# @module Demo shell wrapper.\n"
            "# @exit 0 on success, non-zero on failure.\n"
            "\n"
            "# Ordinary comment cleared by following statement\n"
            "set -euo pipefail\n"
            "\n"
            "# @fn helper_zero\n"
            "# @brief Returns zero without taking arguments.\n"
            "# @arg none\n"
            "# @return 0 always.\n"
            "helper_zero() {\n"
            "    # $1 inside comment must be ignored\n"
            "    awk 'NR==1 {print $4}' </dev/null >/dev/null\n"
            '    if [[ "a" == "a" ]]; then\n'
            "        printf '%s\\n' ok >/dev/null\n"
            "    fi\n"
            "}\n"
            "\n"
            "# @fn one_arg\n"
            "# @brief Takes one positional parameter without variadic args.\n"
            "# @arg $1 item - Single input item.\n"
            "# @return 0 always.\n"
            "one_arg() {\n"
            '    printf "%s" "${1}"\n'
            "}\n"
            "\n"
            "# @fn run_main\n"
            "# @brief Entrypoint forwarding CLI flags.\n"
            "# @arg $1 mode - Execution mode selector.\n"
            "# @arg $@ extra_args - Remaining forwarded flags.\n"
            "# @return Propagated exit code.\n"
            "run_main() {\n"
            '    local mode="${1}"\n'
            '    printf "%s" "${mode}" "$@"\n'
            "}\n"
        )
        d_ok, t_ok, e_ok = audit_shell_file_text(good_sh, "scripts/demo.sh")
        self.assertEqual(e_ok, [])
        self.assertEqual(d_ok, t_ok)

        bad_sh = (
            "echo no_header_no_fn\n"
            "# @fn wrong_name\n"
            "# @arg none\n"
            "actual_fn() {\n"
            '    echo "$1" "$@"\n'
            "}\n"
            "undoc_zero() {\n"
            "    echo hi\n"
            "}\n"
        )
        d_bad, t_bad, e_bad = audit_shell_file_text(bad_sh, "scripts/bad.sh")
        self.assertLess(d_bad, t_bad)
        self.assertGreaterEqual(len(e_bad), 6)

        no_fn_sh = "#!/bin/sh\n# @file a.sh\n# @module M.\n# @exit 0.\necho hi\n"
        _, _, e_nofn = audit_shell_file_text(no_fn_sh, "a.sh")
        self.assertTrue(any("defines 0 functions" in err for err in e_nofn))
        # Empty / comment-only EOF after shebang
        _, _, _ = audit_shell_file_text("#!/bin/sh\n\n# @file x.sh\n", "x.sh")

        with tempfile.TemporaryDirectory() as tmp_raw:
            tmp = pathlib.Path(tmp_raw)
            (tmp / "target").mkdir()
            (tmp / "target" / "ign.sh").write_text("echo x\n", encoding="utf-8")
            (tmp / "dir.sh").mkdir()
            (tmp / "scripts").mkdir()
            (tmp / "scripts" / "demo.sh").write_text(good_sh, encoding="utf-8")
            ds, ts, es = audit_shell_doc_coverage(tmp, use_cache=False)
            self.assertEqual(es, [])
            self.assertEqual(ds, ts)
            ds2, ts2, es2 = audit_shell_doc_coverage(tmp, use_cache=True, cache_path=tmp / "sh_cache.json")
            self.assertEqual((ds2, ts2, es2), (ds, ts, []))

    def test_rust_tokenizer_and_helper_edge_cases(self) -> None:
        """Exercises all `tokenize_rust`, delimiter, generic, unquote, attribute, and pattern branches."""
        tricky_src = (
            "\ufeff//! Inner doc\n"
            "// plain comment\n"
            "//// four-slash non-doc\n"
            "/* outer /* nested\n */ comment */\n"
            "/** block outer doc\n */\n"
            "/*! block inner doc */\n"
            "/**/\n"
            'r#"raw\nstring"#\n'
            'r#"unclosed raw\n'
        )
        toks = tokenize_rust(tricky_src)
        self.assertTrue(any(t.kind == "INNER_DOC" for t in toks))
        self.assertTrue(any(t.kind == "OUTER_DOC" for t in toks))

        tricky_lits = (
            '"esc\\\nline\n\\"end" b"bytes" c"cstr" '
            "b'a' b'\\x7f' 'z' '\\n' '\\x7f' 'lt r#type 123_456.78 ..= -> => #! // eof_no_nl"
        )
        toks2 = tokenize_rust(tricky_lits)
        self.assertTrue(any(t.kind == "LIFETIME" and t.text == "'lt" for t in toks2))
        self.assertTrue(any(t.kind == "NUM" for t in toks2))
        toks_unclosed = tokenize_rust('"unterminated')
        self.assertEqual(toks_unclosed[0].kind, "STR")

        unclosed_p = tokenize_rust("(a, b")
        self.assertEqual(_find_matching_delim(unclosed_p, 0, "(", ")"), len(unclosed_p) - 1)
        gen_toks = tokenize_rust("<[u8; 4], Const<{ 1 + 2 }>, Fn(i32)>")
        self.assertEqual(_skip_angle_generics(gen_toks, 0), len(gen_toks))
        unclosed_g = tokenize_rust("<T")
        self.assertEqual(_skip_angle_generics(unclosed_g, 0), len(unclosed_g))
        comma_toks = tokenize_rust(", A<B, C>, [u8; 2], { 1 },, D")
        self.assertEqual(len(_split_top_level_commas(comma_toks)), 4)
        self.assertEqual(_split_top_level_commas([]), [])

        self.assertEqual(_unquote_rust_str('r#"hi"#'), "hi")
        self.assertEqual(_unquote_rust_str('b"hi"'), "hi")
        self.assertEqual(_unquote_rust_str('"hi"'), "hi")
        self.assertEqual(_unquote_rust_str("plain"), "plain")
        self.assertEqual(_inspect_attribute([]), ([], False))
        self.assertEqual(_inspect_attribute(tokenize_rust('doc = "hello"')), (["hello"], False))
        self.assertEqual(_inspect_attribute(tokenize_rust("doc = NON_STR")), (["doc"], False))
        self.assertEqual(_inspect_attribute(tokenize_rust("doc(hidden)")), (["doc"], False))
        self.assertEqual(
            _inspect_attribute(tokenize_rust('tokio::test(flavor = "multi_thread")')),
            ([], True),
        )
        self.assertEqual(_inspect_attribute(tokenize_rust("123")), ([], False))
        self.assertEqual(_inspect_attribute(tokenize_rust("(a)")), ([], False))

        self.assertEqual(_extract_pattern_bindings(tokenize_rust("#[attr]")), [])
        self.assertEqual(_extract_pattern_bindings(tokenize_rust("mut self")), [])
        self.assertEqual(_extract_pattern_bindings(tokenize_rust("ns::UNIT_CONST")), [])
        pat_toks = tokenize_rust(
            "#[cfg(unix)] mut self, "
            "#[allow(unused)] Pt { x, y: z, .. }: Pt, "
            "ns::Wrap(inner): ns::Wrap<[u8; 2]>, "
            "[s1, s2]: [u8; 2], "
            "<T as Trait>::Pat: i32, "
            "bare_no_colon, "
            "_: [u8; { 1 }]"
        )
        self.assertEqual(
            _parse_fn_parameter_bindings(pat_toks),
            ["x", "z", "inner", "s1", "s2", "T", "as", "Trait"],
        )
        self.assertFalse(_has_leading_inner_doc([]))
        self.assertTrue(_has_leading_inner_doc(tokenize_rust('#![allow(unused)]\n#![doc = "inner attr doc"]\n')))
        self.assertFalse(_has_leading_inner_doc(tokenize_rust("#![allow(unused)]\npub struct S;\n")))

    def test_rust_parser_covers_fields_variants_raw_idents_generics_and_destructured_args(
        self,
    ) -> None:
        """Verifies positive 100% and negative missing-doc detection across complex Rust syntax."""
        good_rs = (
            "//! File module docs.\n"
            "#![allow(dead_code)]\n"
            "use std::collections::{BTreeMap, BTreeSet};\n"
            "extern crate core;\n"
            "/// Macro docs.\nmacro_rules! m { ($x:ident) => { fn $x() {} }; }\n"
            "/// Paren macro.\nmacro_rules! mp ( () => {} );\n"
            "/// No-body macro.\nmacro_rules! mb;\n"
            "vec![1, 2, 3];\n"
            "foo! { 1 }\n"
            "/// Unit struct.\n#[allow(dead_code)]\npub(crate) struct Unit;\n"
            "/// Tuple struct.\npub struct Tup(pub(crate) u8);\n"
            "/// Where struct.\npub struct WhereS<T> where T: Clone {\n"
            "    /// Field v.\n    pub v: T,\n"
            "    +,\n"
            "    pub\n"
            "}\n"
            "/// Struct docs.\npub struct Pair<T> {\n"
            '    #[doc = "First field."]\n    #[cfg(unix)]\n    pub(super) a: T,\n'
            "    /// Second field.\n    b: u32,\n"
            "    #[cfg(windows)]\n"
            "}\n"
            "/// Where enum.\npub enum WhereE<T> where T: Clone {\n"
            "    /// Variant A.\n    + A(T),\n"
            "}\n"
            "/// Enum docs.\npub enum Kind {\n"
            '    #[doc = "Unit variant."]\n    Empty,\n'
            "    /// Struct variant.\n    Named {\n        /// Payload field.\n        val: i32,\n    },\n"
            "    #[cfg(windows)]\n"
            "}\n"
            "/// Const item.\npub const C_ARR: [u8; 2] = { ([1, 2]) };\n"
            "const _: () = ();\n"
            "const;\n"
            "/// Static mut item.\nstatic mut G_STATE: [u8; 1] = { ([0]) };\n"
            "/// Static tuple.\nstatic G_TUP: (u8, u8) = (1, 2);\n"
            "static;\n"
            "thread_local! {\n    /// Thread-local static.\n    static TL_VAL: u32 = 1;\n}\n"
            "/// Type alias.\npub type Callback = [Box<dyn Fn(i32) -> ({ 1 })>; 1];\n"
            "/// Tuple type.\npub type TupTy = (u8, u8);\n"
            "/// Brace type.\npub type TBrace = { u8 };\n"
            "/// External module.\npub mod submod;\n"
            "mod inline_mod {\n    //! Inline module inner doc.\n}\n"
            'extern "C" {\n    /// Foreign fn.\n    fn c_hook();\n}\n'
            '/// Extern C fn.\npub const unsafe extern "C" fn exported() -> (i32, [u8; 1]) { (0, [0]) }\n'
            "/// Trait alias.\npub trait CloneAlias = Clone;\n"
            "/// Trait docs.\npub unsafe trait Port {\n"
            "    /// Associated type.\n    type Out;\n"
            "    /// Method docs.\n    /// # Arguments\n    /// * `cb` - Callback.\n    /// * `x` - Tuple left.\n    /// * `y` - Tuple right.\n"
            "    fn r#return<F: FnOnce(i32) -> i32>(&self, cb: F, (x, y): (i32, i32)) -> Result<Self::Out, ()>;\n"
            "}\n"
            "impl Unit {\n    /// Inherent method.\n    pub fn make() -> impl Clone {\n"
            "        //! Inner note inside fn.\n"
            "        let _ = (1, [2]);\n        { let y = 3; let _ = y; }\n        0_u8\n    }\n}\n"
            "impl<T: Clone> Port for Pair<[T; 1]> {\n"
            "    /// Out type.\n    type Out = i32;\n"
            "    /// Impl method.\n    /// # Arguments\n    /// * `cb` - Callback.\n    /// * `x` - X.\n    /// * `y` - Y.\n"
            "    fn r#return<F: FnOnce(i32) -> i32>(&self, cb: F, (x, y): (i32, i32)) -> Result<i32, ()> { Ok(cb(x + y)) }\n"
            "}\n"
            "impl<T> !Send for (Pair<T>);\n"
            "#[test]\n/// Test docs without needing `# Arguments`.\nfn sample_test() {}\n"
        )
        for frag in (
            "pub",
            "/// d\nconst EOF_C: u8 = 1",
            "/// d\nstatic EOF_S: u8 = 1",
            "impl EofImpl",
            "struct EofStruct",
            "enum EofEnum",
            "trait EofTrait",
            "type EofType",
            "fn not_a_fn_ptr_or_call;",
            "/// Doc.\nfn eof_fn()",
            "{ let outside_fn_brace = 1; }",
        ):
            acc_f = _RustAuditAcc(rel_path="frag.rs")
            _audit_rust_scope(tokenize_rust(frag), "MOD", acc_f)

        with tempfile.TemporaryDirectory() as tmp_raw:
            tmp = pathlib.Path(tmp_raw)
            (tmp / "src" / "target").mkdir(parents=True)
            (tmp / "src" / "dir.rs").mkdir(parents=True)
            (tmp / "src" / "target" / "ignored.rs").write_text("fn ignored() {}\n", encoding="utf-8")
            (tmp / "src" / "lib.rs").write_text(good_rs, encoding="utf-8")
            doc_c, tot_c, errs = audit_rust_doc_coverage(tmp, use_cache=False)
            self.assertEqual(errs, [])
            self.assertEqual(doc_c, tot_c)
            self.assertGreater(tot_c, 15)
            self.assertEqual(
                audit_rust_doc_coverage(tmp, cache_path=tmp / "r_cache.json"),
                (doc_c, tot_c, []),
            )

            bad_rs = (
                "pub struct Undoc { pub f: u8 }\npub enum E { V { g: u8 } }\nfn calc(a: i32, b: i32) -> i32 { a + b }\n"
            )
            (tmp / "src" / "bad.rs").write_text(bad_rs, encoding="utf-8")
            d2, t2, errs2 = audit_rust_doc_coverage(tmp)
            self.assertLess(d2, t2)
            self.assertTrue(any("missing `//!`" in e for e in errs2))
            self.assertTrue(any("field `f`" in e for e in errs2))
            self.assertTrue(any("variant `E::V`" in e for e in errs2))
            self.assertTrue(any("field `g`" in e for e in errs2))
            self.assertTrue(any("parameter `a`" in e for e in errs2))

    def test_c_cpp_doxygen_and_cmake_layout_auditor(self) -> None:
        """Verifies Doxygen `@file`, `@struct`, field, `@param`, `@return`, and CMake `src/` checks."""
        self.assertEqual(_split_c_params("void"), [])
        self.assertEqual(_split_c_params("int a, ..., int"), ["a", "int"])
        self.assertEqual(_split_c_params("int a,"), ["a"])
        self.assertEqual(_split_c_params("*"), [])
        self.assertFalse(_c_return_is_non_void("static inline"))
        self.assertFalse(_c_return_is_non_void("void"))
        self.assertTrue(_c_return_is_non_void("void *"))

        good_h = (
            "/**\n * @file demo.h\n * @brief Demo header.\n */\n#define MULTI_MACRO \\\n    1\n#define CONT_EOF \\\n"
        )
        d0, t0, e0 = audit_c_cpp_file_text(good_h, "eof_macro.h")
        self.assertEqual(e0, [])
        self.assertEqual(d0, t0)
        _, _, _ = audit_c_cpp_file_text("/** @file c.h */\n#define NO_NL 1", "c.h")
        _, _, _ = audit_c_cpp_file_text('/** @file d.h */\n"unclosed_str', "d.h")
        _, _, _ = audit_c_cpp_file_text(
            "/** @file e.h */\n/** @brief s */\nstruct {/** @brief f */int a[2];}",
            "e.h",
        )

        rich_cpp = (
            "/**\n * @file rich.hpp\n * @brief Rich header.\n */\n"
            "/* regular block\n comment */\n"
            "// regular line comment\n"
            "//// four-slash line comment\n"
            "typedef int my_int_t;\n"
            "int plain_global = 1;\n"
            '"top_str";\n'
            "{\n0\n};\n"
            ";\n"
            'extern "C" {\n'
            "/** @brief Imported global counter. */\n"
            "extern int g_counter;\n"
            "/** @brief Static lookup table. */\n"
            'static const char *g_name = "line\\\ncont\nend";\n'
            "/** @struct box_s\n * @brief Box container.\n */\n"
            "/** @brief Extra doc line. */\n"
            "typedef struct box_s {\n"
            "    /* non-doc inside struct */\n"
            "    // line non-doc inside struct\n"
            "    /** @brief First part. */\n"
            "    /** @brief Value slot. */\n    int v;\n"
            "    /// Slash doc line 1.\n"
            "    /// Slash doc line 2.\n"
            "    int (*hook)(int);\n"
            "    ;\n"
            "} box_t;\n"
            "/** @brief Multiline alias struct. */\n"
            "typedef struct {\n    /** @brief Val. */\n    int z;\n}\nml_alias_t;\n"
            "/** @brief Nested struct. */\n"
            "struct outer_s { struct { /** @brief k */ int k; } /** @brief Inner field. */ inner; };\n"
            "}\n"
            "/// Triple-slash function doc line 1.\n"
            "/// @param in_val Input integer.\n"
            "/// @param fn_ptr Callback pointer.\n"
            "/// @return Transformed result.\n"
            "int run_box(int in_val, int (*fn_ptr)(void *, int));\n"
            "/** @brief Void helper.\n */\n"
            "void noop_helper(void) {\n"
            "    /// inner doc ignored inside body\n"
            '    const char *s = "a\\nb";\n'
            "    if (s) {}\n"
            "}\n"
            "if (1);\n"
            "(fn_call)(1);\n"
            "// trailing eof comment"
        )
        d, t, errs = audit_c_cpp_file_text(rich_cpp, "include/rich.hpp")
        self.assertEqual(errs, [])
        self.assertEqual(d, t)
        _, _, _ = audit_c_cpp_file_text("/** @file a.h */\n/// eof doc", "a.h")
        _, _, _ = audit_c_cpp_file_text("/** @file b.h */\n/** @brief s */\nstruct s { /// f\nint x; };", "b.h")

        bad_c = "struct s { int x; };\nstatic int g = 1;\nint add(int a) { return a; }\n"
        d_b, t_b, errs_b = audit_c_cpp_file_text(bad_c, "bad.c")
        self.assertLess(d_b, t_b)
        self.assertGreaterEqual(len(errs_b), 5)

        with tempfile.TemporaryDirectory() as tmp_raw:
            tmp = pathlib.Path(tmp_raw)
            (tmp / "target").mkdir()
            (tmp / "dir.c").mkdir()
            (tmp / "no_src_proj").mkdir()
            (tmp / "no_src_proj" / "CMakeLists.txt").write_text("project(nosrc)\n", encoding="utf-8")
            (tmp / "target" / "CMakeLists.txt").write_text("project(ign)\n", encoding="utf-8")
            (tmp / "target" / "ign.c").write_text("int x;\n", encoding="utf-8")

            (tmp / "proj_ok" / "src").mkdir(parents=True)
            (tmp / "proj_ok" / "CMakeLists.txt").write_text("project(ok)\n", encoding="utf-8")
            (tmp / "proj_ok" / "src" / "CMakeLists.txt").write_text("# lib\n", encoding="utf-8")
            (tmp / "proj_ok" / "src" / "ok.cpp").write_text(rich_cpp, encoding="utf-8")
            (tmp / "proj_c_only" / "src").mkdir(parents=True)
            (tmp / "proj_c_only" / "CMakeLists.txt").write_text("project(co)\n", encoding="utf-8")
            (tmp / "proj_c_only" / "src" / "only.c").write_text(good_h, encoding="utf-8")
            (tmp / "src").mkdir()
            (tmp / "src" / "lib.rs").write_text("//! Module doc.\n", encoding="utf-8")

            self.assertEqual(verify_cmake_cpp_layout(tmp), [])
            c_doc_n, c_tot_n, c_cov_errs = audit_c_cpp_doc_coverage(tmp, use_cache=False)
            self.assertEqual(c_cov_errs, [])
            self.assertEqual(
                audit_c_cpp_doc_coverage(tmp, cache_path=tmp / "c_cache.json"),
                (c_doc_n, c_tot_n, []),
            )

            (tmp / "CMakeLists.txt").write_text("project(demo)\n", encoding="utf-8")
            (tmp / "root.cpp").write_text(good_h, encoding="utf-8")
            (tmp / "src" / "sub.cpp").write_text(good_h, encoding="utf-8")
            cmake_errs = verify_cmake_cpp_layout(tmp)
            self.assertEqual(len(cmake_errs), 2)


def run_cli_self_tests(cli_main: Callable[[list[str]], int]) -> int:
    """Runs `DocCoverageAuditSelfTests` plus `doc_coverage_audit.py` CLI flag matrix tests.

    Args:
        cli_main: `doc_coverage_audit.main` callable to verify CLI flags without circular import.

    Returns:
        Exit status `0` on success, `1` on failure.
    """
    with tempfile.TemporaryDirectory() as tmp_raw:
        tmp = pathlib.Path(tmp_raw)
        (tmp / "src").mkdir()
        (tmp / "src" / "lib.rs").write_text("//! Module doc.\n", encoding="utf-8")
        (tmp / "scripts").mkdir()
        (tmp / "scripts" / "ok.sh").write_text(
            "#!/bin/sh\n"
            "# @file scripts/ok.sh\n"
            "# @module Demo.\n"
            "# @exit 0.\n"
            "# @fn run\n"
            "# @brief Run.\n"
            "# @arg none\n"
            "# @return 0.\n"
            "run() {\n    :\n}\n",
            encoding="utf-8",
        )
        assert cli_main(["--repo-root", str(tmp), "--no-cache"]) == 0
        assert cli_main(["--repo-root", str(tmp), "--rust-only"]) == 0
        assert cli_main(["--repo-root", str(tmp), "--c-only"]) == 0
        assert cli_main(["--repo-root", str(tmp), "--shell-only"]) == 0

        many_undoc = "".join(f"pub fn f{idx}(x: i32) {{}}\n" for idx in range(30))
        (tmp / "src" / "many_bad.rs").write_text(many_undoc, encoding="utf-8")
        assert cli_main(["--repo-root", str(tmp), "--no-cache"]) == 1

    suite = unittest.defaultTestLoader.loadTestsFromTestCase(DocCoverageAuditSelfTests)
    result = unittest.TextTestRunner(verbosity=0).run(suite)
    return 0 if result.wasSuccessful() else 1
