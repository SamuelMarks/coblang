# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""Branch-complete unit tests for `rust_policy` ratchets and `shell_coverage` (`< 500` lines)."""

from __future__ import annotations

import json
import os
import pathlib
import tempfile
import unittest
from unittest import mock

from coblang_quality.rust_policy import (
    POLICY_CACHE_SCHEMA,
    RATCHET_CACHE_SCHEMA,
    scan_rust_error_policy_violations,
    verify_core_rust_and_repo_policies,
    verify_file_size_and_suppression_ratchets,
    verify_max_file_lines,
    verify_native_scoreboard_parity,
)
from coblang_quality.shell_coverage import (
    instrument_shell_script,
    to_posix_shell_path,
    verify_shell_branch_coverage,
)
from coblang_quality.tests.test_toolchain_env import create_compliant_workspace


class RustPolicyAndShellCovTest(unittest.TestCase):
    """Unit tests covering `rust_policy` ratchets and `shell_coverage`."""

    def test_rust_policy_ratchets_cache_and_shell_coverage(self) -> None:
        """Covers `rust_policy` (cache, `< 2,000`-line ratchet, zero-suppression/unwrap/test-Result) and `shell_coverage`."""
        sample_rs = (
            "// Result<u32, String> ignored\n"
            "/* outer /* nested\n */ Result<u8, String> */\n"
            'const A: &str = "esc\\\nline\n\\"Box<dyn Error>";\n'
            'const B: &str = r#"raw\nResult<u8, String>"#;\n'
            "fn r#type() -> Result<\n    Result<u8, u8>,\n    std::string::String\n> { todo!() }\n"
            "fn bad_str() -> Result<u8, &'static str> { todo!() }\n"
            "fn bad_unit() -> Result<u8, ()> { todo!() }\n"
            "fn ok_fn() -> Result<u8, CoblangError> { todo!() }\n"
            "type NoComma = Result<u8>;\n"
            "fn bad_box() -> Box<dyn core::error::Error + Send + Sync> { todo!() }\n"
            "struct E;\nimpl Error for E {}\n"
        )
        self.assertEqual(len(scan_rust_error_policy_violations(sample_rs, "crates/x/lib.rs")), 5)
        self.assertEqual(
            scan_rust_error_policy_violations("impl std::error::Error for CoblangError {}\n", "src/error.rs"),
            [],
        )
        for unclosed in (
            'r#"unclosed',
            '"unclosed',
            "/* unclosed",
            "type T = Result<u8, ",
            "let r = 1; // eof",
        ):
            _ = scan_rust_error_policy_violations(unclosed, "u.rs")

        with tempfile.TemporaryDirectory() as tmp_str:
            tmp = pathlib.Path(tmp_str)
            self.assertEqual(len(verify_native_scoreboard_parity(tmp)), 1)

            ok_ws = tmp / "ok"
            create_compliant_workspace(ok_ws)
            (ok_ws / "crates" / "workspace_inline" / "src").mkdir(parents=True)
            (ok_ws / "crates" / "workspace_inline" / "Cargo.toml").write_text(
                '[package]\nname = "w"\nversion = "0.1.0"\nlints.workspace = true\n',
                encoding="utf-8",
            )
            (ok_ws / "crates" / "workspace_inline" / "src" / "lib.rs").write_text("//! W.\n", encoding="utf-8")
            (ok_ws / "Cargo.toml").write_text(
                '[workspace]\nmembers = [".", "crates/demo", "crates/coblang-rt-abi", "crates/workspace_inline"]\n\n'
                '[workspace.lints.rust]\nunsafe_code = "forbid"\n'
                '[workspace.lints.clippy]\nall = "deny"\n',
                encoding="utf-8",
            )
            self.assertEqual(verify_core_rust_and_repo_policies(ok_ws), [])

            # Integration-binary sprawl ratchet (> 1 integration test target in one crate)
            (ok_ws / "crates" / "demo" / "tests").mkdir(parents=True, exist_ok=True)
            (ok_ws / "crates" / "demo" / "tests" / "a.rs").write_text(
                "//! A.\n#[test]\nfn ok() -> coblang_common::Result<()> { Ok(()) }\n",
                encoding="utf-8",
            )
            (ok_ws / "crates" / "demo" / "tests" / "b.rs").write_text("//! B.\n", encoding="utf-8")
            self.assertTrue(any("Integration-binary sprawl" in v for v in verify_core_rust_and_repo_policies(ok_ws)))
            (ok_ws / "crates" / "demo" / "tests" / "b.rs").unlink()
            self.assertEqual(verify_core_rust_and_repo_policies(ok_ws), [])

            # `.git`-backed cache miss, hit, corrupt JSON, wrong schema, non-dict entries, and COBLANG_NO_QUALITY_CACHE
            (ok_ws / ".git").mkdir()
            cache_f = ok_ws / ".git" / "coblang-quality-cache" / "rust-policy-v1.json"
            ratchet_cache_f = ok_ws / ".git" / "coblang-quality-cache" / "ratchet-policy-v1.json"
            self.assertEqual(verify_core_rust_and_repo_policies(ok_ws), [])
            self.assertTrue(cache_f.is_file())
            self.assertTrue(ratchet_cache_f.is_file())
            self.assertEqual(verify_core_rust_and_repo_policies(ok_ws), [])
            for cf, schema in (
                (cache_f, POLICY_CACHE_SCHEMA),
                (ratchet_cache_f, RATCHET_CACHE_SCHEMA),
            ):
                cf.write_text("{bad", encoding="utf-8")
                self.assertEqual(verify_core_rust_and_repo_policies(ok_ws), [])
                cf.write_text('{"schema": "old"}', encoding="utf-8")
                self.assertEqual(verify_core_rust_and_repo_policies(ok_ws), [])
                cf.write_text(
                    json.dumps({"schema": schema, "entries": []}),
                    encoding="utf-8",
                )
                self.assertEqual(verify_core_rust_and_repo_policies(ok_ws), [])
            with mock.patch.dict(os.environ, {"COBLANG_NO_QUALITY_CACHE": "1"}):
                self.assertEqual(verify_core_rust_and_repo_policies(ok_ws), [])

            # Scoreboard edge cases
            exp = ok_ws / "tests" / "expectations"
            (exp / "SCOREBOARD_WASM.json").write_text("{bad json", encoding="utf-8")
            (exp / "SCOREBOARD_WASM.md").write_text("bad md", encoding="utf-8")
            self.assertTrue(any("Malformed JSON" in v for v in verify_native_scoreboard_parity(ok_ws)))
            (exp / "SCOREBOARD_WASM.json").write_text(json.dumps({"total": {"total": 99}}), encoding="utf-8")
            self.assertEqual(len(verify_native_scoreboard_parity(ok_ws)), 2)
            (exp / "SCOREBOARD_WASM.md").unlink()
            self.assertTrue(any("Missing expectation scoreboard" in v for v in verify_native_scoreboard_parity(ok_ws)))
            (exp / "SCOREBOARD_WASM.json").unlink()
            (exp / "baseline-wasm.toml").write_text("canary/hello\tPASS\n", encoding="utf-8")
            self.assertEqual(verify_native_scoreboard_parity(ok_ws), [])
            (exp / "baseline-wasm.toml").write_text("t1\tXFAIL\nbad_line\n", encoding="utf-8")
            self.assertGreaterEqual(len(verify_native_scoreboard_parity(ok_ws)), 2)

            # Mutated workspace violating members, Cargo.toml/Cargo.lock deps, upload/node bans, file size, & suppressions
            bad_ws = tmp / "bad"
            create_compliant_workspace(bad_ws)
            (bad_ws / ".pre-commit-config.yaml").unlink()
            (bad_ws / "Cargo.toml").write_text(
                '[package]\nname = "root"\nanyhow = "1.0"\n[workspace.lints.rust]\nunsafe_code = "forbid"\n',
                encoding="utf-8",
            )
            (bad_ws / "Cargo.lock").write_text('[[package]]\nname = "anyhow"\n', encoding="utf-8")
            (bad_ws / "crates" / "demo" / "Cargo.toml").write_text('[package]\nname = "demo"\n', encoding="utf-8")
            (bad_ws / "crates" / "coblang-rt-abi" / "Cargo.toml").write_text(
                'not_kv\n[lints.rust]\nextra = "deny"\n', encoding="utf-8"
            )
            (bad_ws / "crates" / "demo" / "src" / "lib.rs").write_text(
                '//! Demo.\nconst S: &str = include_str!("../../ported/x");\n' + ("// line\n" * 15),
                encoding="utf-8",
            )
            (bad_ws / ".github" / "workflows" / "ci.yml").write_text(
                "git " + "push origin main\n" + "mi" + "se install node\n",
                encoding="utf-8",
            )
            (bad_ws / "target").mkdir()
            (bad_ws / "target" / "ign.py").write_text("x=1\n", encoding="utf-8")
            (bad_ws / "src" / "target").mkdir(parents=True)
            (bad_ws / "src" / "target" / "ign.rs").write_text("fn x(){}\n", encoding="utf-8")
            (bad_ws / "scripts" / "too_long.sh").write_text("#!/bin/sh\n" + ("# line\n" * 15), encoding="utf-8")
            (bad_ws / "scripts" / "bad_suppressions.py").write_text(
                '"""Doc."""\n'
                + "x: "
                + "An"
                + "y = 1  # type: "
                + "ignore\n"
                + "# pragma: no "
                + "cover\n"
                + ("\n" * 15),
                encoding="utf-8",
            )
            self.assertGreaterEqual(len(verify_core_rust_and_repo_policies(bad_ws)), 7)
            ratchet_v = verify_file_size_and_suppression_ratchets(bad_ws, max_lines=10, rs_oversized_ceiling=0)
            self.assertGreaterEqual(len(ratchet_v), 5)

            # `verify_max_file_lines`: <= 2,000 compliant, > 1,500 warning, 2,001 non-compliant across .rs, .py, .sh
            # plus zero-suppression, zero-unwrap/panic, and Result<()> integration-test ratchets.
            size_ws = tmp / "size_ratchet"
            (size_ws / "src").mkdir(parents=True)
            (size_ws / "tests").mkdir(parents=True)
            (size_ws / "crates" / "coblang-mlir-ffi" / "src").mkdir(parents=True)
            (size_ws / "scripts").mkdir(parents=True)
            (size_ws / "target").mkdir(parents=True)
            (size_ws / "target" / "ignored.rs").write_text("// x\n" * 2005, encoding="utf-8")
            (size_ws / "src" / "ok_2000.rs").write_text(
                "#[ex" + 'pect(unsafe_code, reason = "ok",)]\n' + ("// ok\n" * 1999),
                encoding="utf-8",
            )
            (size_ws / "crates" / "coblang-mlir-ffi" / "src" / "c_ffi.rs").write_text(
                "#![ex" + 'pect(non_snake_case, non_camel_case_types, reason = "ffi")]\n',
                encoding="utf-8",
            )
            (size_ws / "scripts" / "ok_1600.py").write_text('"""Doc."""\n' + ("# ok\n" * 1599), encoding="utf-8")
            (size_ws / "scripts" / "ok_2000.sh").write_text(
                "#!/bin/sh\n# shellcheck source=/dev/null\n" + ("# ok\n" * 1998),
                encoding="utf-8",
            )
            warn_sink: list[str] = []
            self.assertEqual(
                verify_max_file_lines(size_ws, max_lines=2000, warn_lines=1500, warning_sink=warn_sink),
                [],
            )
            self.assertEqual(len(warn_sink), 3)
            self.assertEqual(verify_file_size_and_suppression_ratchets(size_ws, max_lines=2000), [])

            # Non-compliant 2,001-line `.rs`, `.py`, and `.sh` fixtures + forbidden suppressions/unwrap/unit test
            (size_ws / "src" / "over_2001.rs").write_text(
                "#[al"
                + "low(dead_code)]\n#[ex"
                + 'pect(clippy::cast_lossless, reason = "bad")]\n'
                + "fn bad() { let _ = Some(1)."
                + "un"
                + "wrap(); }\n"
                + ("// over\n" * 1998),
                encoding="utf-8",
            )
            (size_ws / "tests" / "bad_unit_test.rs").write_text(
                "#[test]\nfn returns_unit() {}\n",
                encoding="utf-8",
            )
            (size_ws / "crates" / "coblang-mlir-ffi" / "src" / "bad_ffi.rs").write_text(
                "#[ex" + 'pect(clippy::too_many_arguments, reason = "not whitelisted")]\n',
                encoding="utf-8",
            )
            (size_ws / "scripts" / "over_2001.py").write_text('"""Doc."""\n' + ("# over\n" * 2000), encoding="utf-8")
            (size_ws / "scripts" / "over_2001.sh").write_text(
                "#!/bin/sh\n# shellcheck dis" + "able=SC2086\n" + ("# over\n" * 1999),
                encoding="utf-8",
            )
            size_errs = verify_max_file_lines(size_ws, max_lines=2000)
            self.assertEqual(len(size_errs), 3)
            sup_errs = verify_file_size_and_suppression_ratchets(size_ws, max_lines=2000)
            self.assertEqual(len(sup_errs), 9)

            # `shell_coverage`
            self.assertEqual(to_posix_shell_path(r"C:\Users\runner\tmp\ws"), "/c/Users/runner/tmp/ws")
            self.assertEqual(to_posix_shell_path("D:/a/coblang"), "/d/a/coblang")
            self.assertEqual(to_posix_shell_path("/tmp/ws"), "/tmp/ws")
            inst_txt, tgts = instrument_shell_script(
                '# comment\nf() {\n  for x in a b; do\n    if [ "$x" = a ]; then\n      echo a\n    elif [ "$x" = b ]; then\n      echo b\n    else\n      echo c\n    fi\n    if [ "$x" = a ]; then\n      echo a2\n    fi\n  done\n}\n',
                "t.sh",
            )
            self.assertIn("elif __cob_sh_cov", inst_txt)
            self.assertEqual(len(tgts.functions), 1)
            self.assertEqual(len(tgts.branches), 6)

            empty_sh_ws = tmp / "no_sh"
            empty_sh_ws.mkdir()
            self.assertEqual(verify_shell_branch_coverage(empty_sh_ws), [])

            uncov_ws = tmp / "uncov_sh"
            (uncov_ws / "scripts").mkdir(parents=True)
            (uncov_ws / "scripts" / "custom.sh").write_text(
                "#!/bin/sh\nf() {\n  if [ 1 = 2 ]; then\n    echo never\n  fi\n}\n",
                encoding="utf-8",
            )
            self.assertEqual(len(verify_shell_branch_coverage(uncov_ws)), 1)

            real_repo = pathlib.Path(__file__).resolve().parent.parent.parent.parent
            self.assertEqual(verify_shell_branch_coverage(real_repo), [])
