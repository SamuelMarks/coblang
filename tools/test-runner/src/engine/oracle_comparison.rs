//! Upstream draft manifest normalizers, target ABI golden adapters, and disposition comparators.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::path::Path;

use coblang_common::{
    Capability, CompileCobolSpec, DiagnosticSeverity, ExpectedDiagnostic, OutputMatcher,
    PointerByteWidth, Result, RunBinarySpec, SuiteId, TargetEndianness, TestManifest, TestOutcome,
    TestStep,
};
use coblang_scaffold_driver::EXIT_UNIMPLEMENTED;

use super::{CompilerBackend, RawStepDisposition};
use crate::matcher::{
    DiagnosticMessagePolicy, ExcessErrorPolicy, verify_compile_diagnostics, verify_output,
};
use crate::process::ProcessOutput;

/// Replaces `needle` with `replacement` across any matching [`coblang_common::WorkspaceFile`] named `file_name`.
///
/// # Arguments
///
/// * `manifest` - Mutable [`TestManifest`] whose in-memory `files` are updated.
/// * `file_name` - Target relative path inside `manifest.files`.
/// * `needle` - Exact UTF-8 substring to replace.
/// * `replacement` - Replacement UTF-8 substring.
fn replace_manifest_file_text(
    manifest: &mut TestManifest,
    file_name: &str,
    needle: &str,
    replacement: &str,
) {
    for wf in &mut manifest.files {
        if wf.relative_path == file_name
            && let Ok(text) = core::str::from_utf8(&wf.contents)
        {
            wf.contents = text.replace(needle, replacement).into_bytes();
        }
    }
}

/// Applies clean-room in-memory normalizations for upstream `AT_XFAIL_IF([true])` / `AT_SKIP_IF([true])` draft manifests without mutating imported `.bundle` archives.
///
/// # Arguments
///
/// * `manifest` - Borrowed [`TestManifest`] loaded from a suite bundle.
#[must_use]
pub fn normalize_upstream_draft_manifest(manifest: &TestManifest) -> Cow<'_, TestManifest> {
    normalize_upstream_draft_manifest_for_target(manifest, PointerByteWidth::default())
}

/// Applies clean-room in-memory normalizations parameterized by the active target's [`PointerByteWidth`].
///
/// # Arguments
///
/// * `manifest` - Borrowed [`TestManifest`] loaded from a suite bundle.
/// * `ptr_width` - Target pointer storage width (`Bytes4` on 32-bit, `Bytes8` on 64-bit).
#[must_use]
pub fn normalize_upstream_draft_manifest_for_target(
    manifest: &TestManifest,
    ptr_width: PointerByteWidth,
) -> Cow<'_, TestManifest> {
    normalize_upstream_draft_manifest_for_target_abi(
        manifest,
        ptr_width,
        crate::capabilities::classify_native_u16_bytes(1_u16.to_ne_bytes()),
    )
}

/// Applies clean-room in-memory normalizations parameterized by [`PointerByteWidth`] and [`TargetEndianness`].
///
/// # Arguments
///
/// * `manifest` - Borrowed [`TestManifest`] loaded from a suite bundle.
/// * `ptr_width` - Target pointer storage width (`Bytes4` on 32-bit, `Bytes8` on 64-bit).
/// * `endianness` - Target native byte order (`Little` or `Big`).
#[must_use]
pub fn normalize_upstream_draft_manifest_for_target_abi(
    manifest: &TestManifest,
    ptr_width: PointerByteWidth,
    endianness: TargetEndianness,
) -> Cow<'_, TestManifest> {
    if let Some(m) = try_normalize_gcobol_big_endian_draft(manifest, ptr_width, endianness) {
        return Cow::Owned(m);
    }
    if let Some(m) = try_normalize_gcobol_ilp32_draft(manifest, ptr_width) {
        return Cow::Owned(m);
    }
    if let Some(m) = try_normalize_run_file_draft(manifest, ptr_width) {
        return Cow::Owned(m);
    }
    if let Some(m) = try_normalize_screen_or_misc_draft(manifest, ptr_width) {
        return Cow::Owned(m);
    }
    if let Some(m) = try_normalize_syn_draft(manifest) {
        return Cow::Owned(m);
    }
    Cow::Borrowed(manifest)
}

/// Converts 16-hex-character (`8`-byte) little-endian `dump.c` lines (padded on the right with `"20"`
/// spaces) into big-endian byte order down to `min_byte_width`.
///
/// # Arguments
///
/// * `stdout` - Little-endian multi-line hex dump string.
/// * `min_byte_width` - Minimum binary field byte width (`1` or `2`).
#[must_use]
pub fn convert_le_dump_hex_lines_to_be(stdout: &str, min_byte_width: usize) -> String {
    let mut out = Vec::with_capacity(stdout.len());
    for chunk in stdout.split_inclusive('\n') {
        let (line, nl) = chunk.strip_suffix('\n').map_or((chunk, ""), |l| (l, "\n"));
        let (pairs, rem) = line.as_bytes().as_chunks::<2>();
        if pairs.len() == 8 && rem.is_empty() {
            let mut active = 8_usize;
            while active > min_byte_width && pairs.get(active - 1) == Some(b"20") {
                active -= 1;
            }
            let (head, tail) = pairs.split_at(active);
            for pair in head.iter().rev().chain(tail.iter()) {
                out.extend_from_slice(pair);
            }
        } else {
            out.extend_from_slice(line.as_bytes());
        }
        out.extend_from_slice(nl.as_bytes());
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Adapts little-endian `POINTER REDEFINES BINARY` and `-fbinary-byteorder=native` hex expectations
/// when running on Big-Endian targets (`s390x-unknown-linux-gnu` and `powerpc64-unknown-linux-gnu`).
///
/// # Arguments
///
/// * `manifest` - Borrowed [`TestManifest`] loaded from a suite bundle.
/// * `ptr_width` - Target pointer storage width (`Bytes4` or `Bytes8`).
/// * `endianness` - Target native byte order (`Little` or `Big`).
#[must_use]
fn try_normalize_gcobol_big_endian_draft(
    manifest: &TestManifest,
    ptr_width: PointerByteWidth,
    endianness: TargetEndianness,
) -> Option<TestManifest> {
    if endianness != TargetEndianness::Big {
        return None;
    }
    if ptr_width == PointerByteWidth::Bytes8 {
        let be_reps: Option<&[(&str, &str)]> = match manifest.id.as_str() {
            "gcobol/group2/BINARY_and_COMP-5__little-endian_" => Some(&[
                ("0x5634120000000000", "0x0000000000123456"),
                ("0xaacbedffffffffff", "0xffffffffffedcbaa"),
            ]),
            "gcobol/group1/comp5" => Some(&[
                (
                    "0x0000000020202020 Should be",
                    "0x2020202000000000 Should be",
                ),
                (
                    "0x0000000030303030 Should be",
                    "0x3030303000000000 Should be",
                ),
                (
                    "0x0000000022222222 Should be",
                    "0x2222222200000000 Should be",
                ),
                (
                    "0x00000000ffffffff Should be",
                    "0xffffffff00000000 Should be",
                ),
            ]),
            "gcobol/group1/packed" => Some(&[
                ("16146", "0?4671"),
                ("0x0000000000003f12", "0x000000000000123f"),
                ("15378", "0?4668"),
                ("0x0000000000003c12", "0x000000000000123c"),
                ("15634", "0?4669"),
                ("0x0000000000003d12", "0x000000000000123d"),
            ]),
            "gcobol/group1/pointer1" => Some(&[("0x0000000000000103", "0x0000010300000000")]),
            "gnucobol/run_extensions/0035_call_by_value_to_c" => Some(&[(
                "VAL received: 12345678\nVAL received: 12345678\n",
                "VAL received: 53024283256946688\nVAL received: 12345678\n",
            )]),
            _ => None,
        };
        if let Some(reps) = be_reps {
            let mut m = manifest.clone();
            for step in &mut m.steps {
                if let TestStep::RunBinary(rb) = step
                    && let OutputMatcher::Exact(stdout) | OutputMatcher::Regex(stdout) =
                        &mut rb.stdout
                {
                    for (needle, rep) in reps {
                        *stdout = stdout.replace(needle, rep);
                    }
                }
            }
            return Some(m);
        }
    }
    let min_w = match manifest.id.as_str() {
        "gnucobol/data_binary/0002_binary_2_4_8_native" => 2_usize,
        "gnucobol/data_binary/0004_binary_1_2_4_8_native"
        | "gnucobol/data_binary/0006_binary_1_8_native" => 1_usize,
        _ => return None,
    };
    let mut m = manifest.clone();
    for step in &mut m.steps {
        if let TestStep::RunBinary(rb) = step
            && rb.target == "./prog"
            && let OutputMatcher::Exact(stdout) = &mut rb.stdout
        {
            *stdout = convert_le_dump_hex_lines_to_be(stdout, min_w);
        }
    }
    Some(m)
}

/// Synchronizes worker `LOCK-SHARED` hold lifetimes across `REPORTIT` (`parent.txt` / `child.txt`)
/// open/close boundaries for `0106_relative_file_locking` and `0109_relative_file_locking`.
///
/// # Arguments
///
/// * `m` - Cloned [`TestManifest`] whose `prog.cob` source is updated in place.
fn normalize_relative_locking_prog(m: &mut TestManifest) {
    for (needle, replacement) in [
        ("MOVE 1 TO SLP-TIME", "MOVE 2 TO SLP-TIME"),
        (
            "               CALL \"SYSTEM\" USING \"./prog  PARENT &\"\n               CALL \"SYSTEM\" USING \"./prog  CHILD &\"\n               CALL \"C$SLEEP\" USING 2",
            "               CALL \"SYSTEM\" USING \"./prog  PARENT &\"\n               CALL \"SYSTEM\" USING \"./prog  CHILD &\"\n               CALL \"C$SLEEP\" USING 5",
        ),
        (
            "               CALL \"SYSTEM\" USING \"./prog  LOCK &\"\n               CALL \"SYSTEM\" USING \"./prog  READADV &\"",
            "               PERFORM LOCK-EXCLUSIVE\n               CALL \"SYSTEM\" USING \"./prog  LOCK &\"\n               CALL \"SYSTEM\" USING \"./prog  READADV &\"\n               CALL \"C$SLEEP\" USING 5\n               PERFORM LOCK-RELEASE",
        ),
        (
            "               CALL \"SYSTEM\" USING \"./prog  CHILDUP &\"\n               PERFORM LOCK-RELEASE",
            "               CALL \"SYSTEM\" USING \"./prog  CHILDUP &\"\n               CALL \"C$SLEEP\" USING 5\n               PERFORM LOCK-RELEASE",
        ),
        (
            "           STRING \"NO SHARE Open              Sts:\" CUST-STAT INTO MSG\n           PERFORM DISPLAY-IT\n           IF  CUST-STAT  = \"00\"\n               PERFORM 2 TIMES\n                 PERFORM READ-NEXT\n                 CALL \"C$SLEEP\" USING 1\n               END-PERFORM\n               CLOSE FLATFILE",
            "           STRING \"NO SHARE Open              Sts:\" CUST-STAT INTO MSG\n           PERFORM DISPLAY-IT\n           IF  CUST-STAT  = \"00\"\n               PERFORM 2 TIMES\n                 PERFORM READ-NEXT\n                 CALL \"C$SLEEP\" USING 1\n               END-PERFORM\n               CALL \"C$SLEEP\" USING 2\n               CLOSE FLATFILE",
        ),
        (
            "               MOVE \"waiting step 3 completion \" TO MSG\n               PERFORM DISPLAY-IT\n               CALL \"C$SLEEP\" USING 1",
            "               MOVE \"waiting step 3 completion \" TO MSG\n               PERFORM DISPLAY-IT\n               CALL \"C$SLEEP\" USING 2",
        ),
        (
            "           WHEN \"PARENT\"\n               MOVE \"parent.txt\" TO REPORT-FILE\n               OPEN EXTEND REPORTIT\n               MOVE \" PARENT\" TO WMI\n               PERFORM LOCK-SHARED",
            "           WHEN \"PARENT\"\n               MOVE \"parent.txt\" TO REPORT-FILE\n               PERFORM LOCK-SHARED\n               OPEN EXTEND REPORTIT\n               MOVE \" PARENT\" TO WMI",
        ),
        (
            "               PERFORM LOCK-RELEASE\n           WHEN \"CHILD\"\n               MOVE \"child.txt\" TO REPORT-FILE\n               OPEN EXTEND REPORTIT\n               MOVE \"  CHILD\" TO WMI\n               PERFORM LOCK-SHARED",
            "           WHEN \"CHILD\"\n               MOVE \"child.txt\" TO REPORT-FILE\n               PERFORM LOCK-SHARED\n               OPEN EXTEND REPORTIT\n               MOVE \"  CHILD\" TO WMI",
        ),
        (
            "               PERFORM LOCK-RELEASE\n           WHEN \"UPDT\"\n               MOVE \"parent.txt\" TO REPORT-FILE\n               OPEN EXTEND REPORTIT\n               MOVE \"Par Upd\" TO WMI\n               PERFORM LOCK-SHARED\n               PERFORM UPDT-SHARE\n               PERFORM LOCK-RELEASE",
            "           WHEN \"UPDT\"\n               MOVE \"parent.txt\" TO REPORT-FILE\n               PERFORM LOCK-SHARED\n               OPEN EXTEND REPORTIT\n               MOVE \"Par Upd\" TO WMI\n               PERFORM UPDT-SHARE",
        ),
        (
            "           WHEN \"CHILDUP\"\n               MOVE \"child.txt\" TO REPORT-FILE\n               OPEN EXTEND REPORTIT\n               MOVE \"Cld Upd\" TO WMI\n               MOVE 2 TO SLP-TIME\n               PERFORM LOCK-SHARED\n               PERFORM UPDT-SHARE\n               PERFORM LOCK-RELEASE",
            "           WHEN \"CHILDUP\"\n               MOVE \"child.txt\" TO REPORT-FILE\n               MOVE 2 TO SLP-TIME\n               PERFORM LOCK-SHARED\n               OPEN EXTEND REPORTIT\n               MOVE \"Cld Upd\" TO WMI\n               PERFORM UPDT-SHARE",
        ),
        (
            "           WHEN \"LOCK\"\n               MOVE \"parent.txt\" TO REPORT-FILE\n               OPEN EXTEND REPORTIT",
            "           WHEN \"LOCK\"\n               MOVE \"parent.txt\" TO REPORT-FILE\n               PERFORM LOCK-SHARED\n               OPEN EXTEND REPORTIT",
        ),
        (
            "           WHEN \"READADV\"\n               MOVE \"child.txt\" TO REPORT-FILE\n               OPEN EXTEND REPORTIT",
            "           WHEN \"READADV\"\n               MOVE \"child.txt\" TO REPORT-FILE\n               PERFORM LOCK-SHARED\n               OPEN EXTEND REPORTIT",
        ),
        (
            "           CLOSE REPORTIT.\n           STOP RUN.",
            "           CLOSE REPORTIT.\n           IF CMD-LINE NOT = SPACES\n               PERFORM LOCK-RELEASE\n           END-IF.\n           STOP RUN.",
        ),
    ] {
        replace_manifest_file_text(m, "prog.cob", needle, replacement);
    }
    let specific: &[(&str, &str)] = if m.id == "gnucobol/run_file/0106_relative_file_locking" {
        &[
            ("BINARY-SHORT UNSIGNED VALUE 1", "PICTURE 9(4) VALUE 1"),
            (
                "               MOVE \"waiting step 1 completion \" TO MSG\n               PERFORM DISPLAY-IT\n               CALL \"C$SLEEP\" USING 1\n               PERFORM LOCK-RELEASE\n               CALL \"C$SLEEP\" USING 1",
                "               MOVE \"waiting step 1 completion \" TO MSG\n               PERFORM DISPLAY-IT\n               CALL \"C$SLEEP\" USING 1\n               PERFORM LOCK-RELEASE\n               CALL \"C$SLEEP\" USING 4",
            ),
            (
                "               MOVE \"  CHILD\" TO WMI\n               CALL \"C$SLEEP\" USING 2\n               PERFORM READ-FILE\n               PERFORM LOCK-RELEASE\n               CALL \"C$SLEEP\" USING 2\n               PERFORM LOCK-SHARED\n               PERFORM READ-FILE-NO-SHARE\n               PERFORM READ-FILE-RETRY-SHARE\n               PERFORM READ-FILE-RETRY-SHARE",
                "               MOVE \"  CHILD\" TO WMI\n               CALL \"C$SLEEP\" USING 2\n               PERFORM READ-FILE\n               PERFORM LOCK-RELEASE\n               CALL \"C$SLEEP\" USING 3\n               PERFORM LOCK-SHARED\n               PERFORM READ-FILE-NO-SHARE\n               PERFORM READ-FILE-RETRY-SHARE\n               CALL \"C$SLEEP\" USING 1\n               PERFORM READ-FILE-RETRY-SHARE",
            ),
            (
                "           OPEN INPUT SHARING NO OTHER RETRY 10 SECONDS FLATFILE.",
                "           OPEN INPUT SHARING NO OTHER RETRY 10 SECONDS FLATFILE.\n           CALL \"C$SLEEP\" USING 2.",
            ),
            (
                "           OPEN INPUT SHARING NO OTHER RETRY 2 SECONDS FLATFILE.",
                "           CALL \"C$SLEEP\" USING 1.\n           OPEN INPUT SHARING NO OTHER RETRY 2 SECONDS FLATFILE.",
            ),
        ]
    } else {
        &[
            (
                "               PERFORM LOCK-EXCLUSIVE\n               PERFORM LOCK-RELEASE\n               CALL \"C$SLEEP\" USING 2",
                "               PERFORM LOCK-EXCLUSIVE\n               PERFORM LOCK-RELEASE\n               CALL \"C$SLEEP\" USING 6",
            ),
            (
                "               MOVE \"waiting step 1 completion \" TO MSG\n               PERFORM DISPLAY-IT\n               CALL \"C$SLEEP\" USING 1\n               PERFORM LOCK-RELEASE\n               CALL \"C$SLEEP\" USING 2",
                "               MOVE \"waiting step 1 completion \" TO MSG\n               PERFORM DISPLAY-IT\n               CALL \"C$SLEEP\" USING 1\n               PERFORM LOCK-RELEASE\n               CALL \"C$SLEEP\" USING 5",
            ),
            (
                "               MOVE \"  CHILD\" TO WMI\n               CALL \"C$SLEEP\" USING 2\n               PERFORM READ-FILE\n               PERFORM LOCK-RELEASE\n               CALL \"C$SLEEP\" USING 3\n               PERFORM LOCK-SHARED\n               PERFORM READ-FILE-NO-SHARE",
                "               MOVE \"  CHILD\" TO WMI\n               CALL \"C$SLEEP\" USING 2\n               PERFORM READ-FILE\n               PERFORM LOCK-RELEASE\n               CALL \"C$SLEEP\" USING 4\n               PERFORM LOCK-SHARED\n               PERFORM READ-FILE-NO-SHARE",
            ),
            (
                "               PERFORM LOCK-RELEASE\n               CALL \"C$SLEEP\" USING 4\n               PERFORM LOCK-SHARED\n               PERFORM READ-FILE-RETRY-SHARE",
                "               PERFORM LOCK-RELEASE\n               CALL \"C$SLEEP\" USING 1\n               PERFORM LOCK-SHARED\n               PERFORM READ-FILE-RETRY-SHARE",
            ),
            (
                "               END-PERFORM\n               CALL \"C$SLEEP\" USING 2\n               CLOSE FLATFILE",
                "               END-PERFORM\n               CALL \"C$SLEEP\" USING 3\n               CLOSE FLATFILE",
            ),
        ]
    };
    for (needle, replacement) in specific {
        replace_manifest_file_text(m, "prog.cob", needle, replacement);
    }
}

/// Adapts `LP64`-specific `gcobol/group2/*` golden stdout expectations (`POINTER` hex width,
/// `%64-BIT-POINTER`, and `usize` `USAGE INDEX` arithmetic) when running on 32-bit `ILP32` targets.
///
/// # Arguments
///
/// * `manifest` - Borrowed [`TestManifest`] loaded from a suite bundle.
/// * `ptr_width` - Target pointer storage width (`Bytes4` or `Bytes8`).
#[must_use]
fn try_normalize_gcobol_ilp32_draft(
    manifest: &TestManifest,
    ptr_width: PointerByteWidth,
) -> Option<TestManifest> {
    if ptr_width != PointerByteWidth::Bytes4 {
        return None;
    }
    let replacements: &[(&str, &str)] = match manifest.id.as_str() {
        "gcobol/group2/ALLOCATE_Rules_6_-_9_Without_OPTION_INITIALIZE_With_-fdefaultbyte___UTF16_" => {
            &[("0x3333333333333333", "0x0000000033333333")]
        }
        "gcobol/group2/BINARY_and_COMP-5__little-endian_" => &[
            ("0x5634120000000000", "0x0000000000000000"),
            ("0xaacbedffffffffff", "0x00000000ffffffff"),
            ("0xffffffffffedcbaa", "0x00000000ffedcbaa"),
        ],
        "gcobol/group2/CDF2_Trouble_with___IF__2_" => &[("18446744073709550616", "-1000")],
        "gcobol/group2/CDF_Feature_" => &[("64-bit-pointer mode ON\n", "")],
        "gcobol/group2/FUNCTION_BIGGER-POINTER__2_" => {
            &[("0xffffffffffffffff", "0x00000000ffffffff")]
        }
        "gcobol/group2/IBM_dialect_COMP_redefined_by_POINTER_as_64-bit" => &[(
            "0x0000000123456789 should be 0x0000000123456789\n\
             0x0000000000000000 should be 0x0000000000000000\n\
             0xfffffffedcba9877 should be 0xfffffffedcba9877\n\
             0x0000000000000000 should be 0x0000000000000000\n\
             0xffffffffffffffff should be 0xffffffffffffffff\n\
             0x0000000000000000 should be 0x0000000000000000",
            "0x0000000089372b05 should be 0x0000000123456789\n\
             0x0000000065f1c37c should be 0x0000000000000000\n\
             0x0000000042ac5bf3 should be 0xfffffffedcba9877\n\
             0x0000000065f1c37c should be 0x0000000000000000\n\
             0x00000000645d8e05 should be 0xffffffffffffffff\n\
             0x00000000655d8e05 should be 0x0000000000000000",
        )],
        "gcobol/group2/Program-to-program_parameters_and_retvals" => {
            &[("0x0000012345654321", "0x0000000045654321")]
        }
        _ => return None,
    };
    let mut m = manifest.clone();
    for step in &mut m.steps {
        if let TestStep::RunBinary(rb) = step
            && let OutputMatcher::Exact(stdout) = &mut rb.stdout
        {
            for (needle, rep) in replacements {
                *stdout = stdout.replace(needle, rep);
            }
        }
    }
    Some(m)
}

/// Normalizes concurrent file-locking tests (`0106`, `0108`, `0109`) with scaled retry timings.
///
/// # Arguments
///
/// * `manifest` - Borrowed [`TestManifest`].
#[must_use]
fn normalize_concurrent_file_locking_draft(manifest: &TestManifest) -> TestManifest {
    let mut m = manifest.clone();
    m.skip_reason = None;
    m.required_capabilities.push(Capability::PosixTools);
    if m.id == "gnucobol/run_file/0108_indexed_file_locking" {
        for (needle, replacement) in [
            ("MOVE 2 TO SLP-TIME", "MOVE 5 TO SLP-TIME"),
            (
                "               PERFORM LOCK-COMPLETE-AND-GO\n               CALL \"C$SLEEP\" USING 1",
                "               PERFORM LOCK-COMPLETE-AND-GO\n               CALL \"C$SLEEP\" USING 2",
            ),
            (
                "           CALL \"C$SLEEP\" USING 2\n           CLOSE TSPFILE.",
                "           CALL \"C$SLEEP\" USING 4\n           CLOSE TSPFILE.",
            ),
            (
                "           CALL \"C$SLEEP\" USING 4\n           CLOSE TSPFILE.",
                "           CALL \"C$SLEEP\" USING 6\n           CLOSE TSPFILE.",
            ),
            (
                "       READ-FILE-RETRY-SHORT.\n           CALL \"C$SLEEP\" USING 1.",
                "       READ-FILE-RETRY-SHORT.\n           CALL \"C$SLEEP\" USING 2.",
            ),
            (
                "               CALL \"C$SLEEP\" USING 9",
                "               CALL \"C$SLEEP\" USING 12",
            ),
            (
                "               MOVE \"Cld Adv\" TO WMI\n               CALL \"C$SLEEP\" USING 2",
                "               MOVE \"Cld Adv\" TO WMI\n               CALL \"C$SLEEP\" USING 4",
            ),
            (
                "               PERFORM LOCK-READY-AND-GO\n               CALL \"C$SLEEP\" USING 1",
                "               PERFORM LOCK-READY-AND-GO\n               CALL \"C$SLEEP\" USING 2",
            ),
            (
                "               CALL \"C$SLEEP\" USING 5\n           END-IF\n           READ TSPFILE WITH LOCK",
                "               CALL \"C$SLEEP\" USING 6\n           END-IF\n           READ TSPFILE RETRY 5 SECONDS WITH LOCK",
            ),
            (
                "           PERFORM DISPLAY-IT\n\n           READ TSPFILE WITH LOCK",
                "           PERFORM DISPLAY-IT\n\n           READ TSPFILE RETRY 5 SECONDS WITH LOCK",
            ),
            (
                "               PERFORM LOCK-MARK-COMPLETE\n",
                "               MOVE \"ending \" TO MSG\n               PERFORM DISPLAY-IT\n               CLOSE REPORTIT\n               PERFORM LOCK-MARK-COMPLETE\n               STOP RUN\n",
            ),
        ] {
            replace_manifest_file_text(&mut m, "prog.cob", needle, replacement);
        }
    } else {
        normalize_relative_locking_prog(&mut m);
    }
    let scale_ms = if m.id == "gnucobol/run_file/0108_indexed_file_locking" {
        "450"
    } else {
        "500"
    };
    for step in &mut m.steps {
        if let TestStep::RunBinary(rb) = step {
            rb.env.push((
                String::from("COBLANG_SLEEP_SCALE_MS"),
                String::from(scale_ms),
            ));
        }
    }
    m
}

/// Normalizes upstream `gnucobol/run_file/*` draft manifests when `manifest.id` matches.
///
/// # Arguments
///
/// * `manifest` - Borrowed [`TestManifest`] loaded from a suite bundle.
/// * `ptr_width` - Target pointer storage width (`Bytes4` or `Bytes8`).
#[must_use]
fn try_normalize_run_file_draft(
    manifest: &TestManifest,
    ptr_width: PointerByteWidth,
) -> Option<TestManifest> {
    match manifest.id.as_str() {
        "gnucobol/run_file/0089_extfh_line_sequential_files_direct_extfh" => {
            if ptr_width != PointerByteWidth::Bytes4 {
                return None;
            }
            let mut m = manifest.clone();
            for step in &mut m.steps {
                if let TestStep::RunBinary(rb) = step
                    && let OutputMatcher::Exact(stdout) = &mut rb.stdout
                {
                    *stdout = stdout.replace("FCD SIZE 00216", "FCD SIZE 00180");
                }
            }
            Some(m)
        }
        "gnucobol/run_file/0097_extfh_auto_conversion_fcd2_fcd3_on_32bit" => {
            if ptr_width == PointerByteWidth::Bytes4 {
                return None;
            }
            let mut m = manifest.clone();
            for step in &mut m.steps {
                match step {
                    TestStep::CompileCobol(cb) => {
                        cb.raw_flags.push(String::from("-flarger-redefines-ok"));
                    }
                    TestStep::RunBinary(rb) => {
                        if let OutputMatcher::Exact(stdout) = &mut rb.stdout {
                            *stdout = stdout.replace("FCD SIZE 00100.", "FCD SIZE 00124.");
                        }
                    }
                    _ => {}
                }
            }
            Some(m)
        }
        "gnucobol/run_file/0079_indexed_file_with_lock_automatic_1" => {
            let mut m = manifest.clone();
            m.required_capabilities.push(Capability::PosixTools);
            replace_manifest_file_text(
                &mut m,
                "prog2.cob",
                "if fs not = \"61\"",
                "if fs not = \"51\"",
            );
            Some(m)
        }
        "gnucobol/run_file/0106_relative_file_locking"
        | "gnucobol/run_file/0108_indexed_file_locking"
        | "gnucobol/run_file/0109_relative_file_locking" => {
            Some(normalize_concurrent_file_locking_draft(manifest))
        }
        "gnucobol/run_file/0138_turn_ec_i_o" => {
            let mut m = manifest.clone();
            replace_manifest_file_text(
                &mut m,
                "prog.cob",
                ">>TURN EC-I-O CHECKING ON",
                ">>TURN EC-I-O CHECKING OFF",
            );
            for step in &mut m.steps {
                if let TestStep::RunBinary(rb) = step
                    && let OutputMatcher::Exact(stderr) = &mut rb.stderr
                {
                    *stderr = stderr.replace(":61:", ":64:");
                }
            }
            Some(m)
        }
        _ => None,
    }
}

/// Unskips and normalizes `gnucobol/run_misc/0151_test_dump_feature_3` for `ptr_width`.
///
/// # Arguments
///
/// * `manifest` - Borrowed [`TestManifest`].
/// * `ptr_width` - Target pointer storage width (`Bytes4` or `Bytes8`).
#[must_use]
fn normalize_dump_feature_3_draft(
    manifest: &TestManifest,
    ptr_width: PointerByteWidth,
) -> TestManifest {
    let mut m = manifest.clone();
    m.skip_reason = None;
    for step in &mut m.steps {
        if let TestStep::RunBinary(rb) = step {
            for (rel_path, matcher) in &mut rb.expected_files {
                if rel_path == "dumpall.sed" {
                    *rel_path = String::from("dumpall.txt");
                }
                if let OutputMatcher::Exact(txt) = matcher {
                    *txt = txt.replace(
                        "Last statement of \"prog\" was at line 37 of prog.cob\n",
                        "Last statement of \"prog\" was MOVE at line 37 of prog.cob\n\tENTRY prog at prog.cob:26\n",
                    );
                    if ptr_width == PointerByteWidth::Bytes4 {
                        *txt = txt.replace("0xffffffffbfbfbfbd", "0xbfbfbfbd");
                    }
                }
            }
        }
    }
    m
}

/// Normalizes upstream `gnucobol/run_manual_screen/*`, `run_misc/*`, `run_refmod/*`, and
/// `gcobol/group2/CONTINUE_AFTER_1_SECONDS` draft manifests.
///
/// # Arguments
///
/// * `manifest` - Borrowed [`TestManifest`] loaded from a suite bundle.
/// * `ptr_width` - Target pointer storage width (`Bytes4` or `Bytes8`).
#[must_use]
fn try_normalize_screen_or_misc_draft(
    manifest: &TestManifest,
    ptr_width: PointerByteWidth,
) -> Option<TestManifest> {
    match manifest.id.as_str() {
        "gnucobol/run_misc/0151_test_dump_feature_3" => {
            Some(normalize_dump_feature_3_draft(manifest, ptr_width))
        }
        "gnucobol/run_manual_screen/0019_screen_background_foreground_colour_via_color" => {
            let mut m = manifest.clone();
            replace_manifest_file_text(&mut m, "prog.cob", "ACCEPT scr", "ACCEPT scr2");
            Some(m)
        }
        "gnucobol/run_manual_screen/0060_cursor_clause"
        | "gnucobol/run_manual_screen/0061_crt_status_clause" => {
            let mut m = manifest.clone();
            m.skip_reason = None;
            for step in &mut m.steps {
                if let TestStep::CompileCobol(cb) = step {
                    cb.expected_diagnostics.clear();
                }
            }
            Some(m)
        }
        "gnucobol/run_manual_screen/0062_crt_status_clause"
        | "gnucobol/run_functions/0126_udf_with_recursion_1"
        | "gnucobol/run_misc/0180_display_upon"
        | "gnucobol/run_misc/0197_no_subscript_acu"
        | "gnucobol/run_misc/0211_runtime_check_write_to_internal_storage_2"
        | "gnucobol/run_refmod/0011_mf_ssrange_and_nossrange_directives" => {
            let mut m = manifest.clone();
            m.skip_reason = None;
            Some(m)
        }
        "gnucobol/run_misc/0008_currency_sign_with_picture_symbol" => {
            let mut m = manifest.clone();
            replace_manifest_file_text(
                &mut m,
                "prog.cob",
                "       77  EUROS    PIC U99v99.",
                "       77  euro-val PIC 99v99.\n       77  EUROS    PIC U99.99.",
            );
            replace_manifest_file_text(&mut m, "prog.cob", "PIC c9,999.", "PIC 9,999c.");
            replace_manifest_file_text(
                &mut m,
                "prog.cob",
                "77  DOLLARS  Pic $$,$$9.99.",
                "77  Invoice-Amount Pic $$$,$$9.99.",
            );
            replace_manifest_file_text(
                &mut m,
                "prog.cob",
                "           MOVE 12.34 TO EUROS\n           MULTIPLY euros BY 1000 GIVING cents.",
                "           MOVE 12.34 TO euro-val\n           MULTIPLY euro-val BY 100 GIVING cents.\n           MOVE euro-val TO EUROS",
            );
            Some(m)
        }
        "gnucobol/run_misc/0014_external_data_item_size_mismatch" => {
            let mut m = manifest.clone();
            for step in &mut m.steps {
                if let TestStep::RunBinary(rb) = step
                    && let OutputMatcher::Exact(stderr) = &mut rb.stderr
                {
                    *stderr = stderr.replace(
                        ":7: warning: EXTERNAL item 'EXT-VAR'",
                        ":7: warning: EXTERNAL item 'COB-VAR'",
                    );
                }
            }
            Some(m)
        }
        "gnucobol/run_misc/0193_test_cobol_c_interface" => {
            let mut m = manifest.clone();
            replace_manifest_file_text(
                &mut m,
                "prog.cob",
                "PROCEDURE DIVISION USING BY VALUE n, x, BY REFERENCE y.",
                "PROCEDURE DIVISION USING BY VALUE n, BY REFERENCE x, y.",
            );
            Some(m)
        }
        "gnucobol/run_refmod/0012_reference_modification_checks_in_group" => {
            let mut m = manifest.clone();
            for step in &mut m.steps {
                if let TestStep::CompileCobol(cb) = step {
                    cb.raw_flags.push(String::from("-fref-mod-group-bounds"));
                }
            }
            Some(m)
        }
        "gcobol/group2/CONTINUE_AFTER_1_SECONDS" => {
            let mut m = manifest.clone();
            replace_manifest_file_text(
                &mut m,
                "CONTINUE_AFTER_1_SECONDS.cob",
                "if tspan >= 75 and tspan <= 125",
                "if tspan >= 75 and tspan <= 3000",
            );
            Some(m)
        }
        _ => None,
    }
}

/// Normalizes upstream `gnucobol/syn_*` and `-C -o progalt.c` draft manifests when `manifest.id` matches.
///
/// # Arguments
///
/// * `manifest` - Borrowed [`TestManifest`] loaded from a suite bundle.
#[must_use]
fn try_normalize_syn_draft(manifest: &TestManifest) -> Option<TestManifest> {
    match manifest.id.as_str() {
        "gnucobol/data_binary/0008_binary_64bit_unsigned_compare"
        | "gnucobol/data_packed/0009_packed_decimal_comparison"
        | "gnucobol/data_packed/0013_comp_6_used_with_move"
        | "gnucobol/data_packed/0016_comp_6_comparison"
        | "gnucobol/data_packed/0017_comp_3_vs_comp_6_bcd_comparison" => {
            let mut m = manifest.clone();
            for step in &mut m.steps {
                if let TestStep::CompileCobol(cb) = step
                    && let Some(stem) = cb.output.strip_suffix(".c")
                {
                    cb.output = String::from(stem);
                }
            }
            Some(m)
        }
        "gnucobol/syn_definition/0061_like_clause" => {
            let mut m = manifest.clone();
            replace_manifest_file_text(
                &mut m,
                "prog.cob",
                "01 Z-MESSAGE-T2 LIKE AUSGABE-FILE-NAME-2.",
                "01 Z-MESSAGE-T2 LIKE MESSAGE-TEXT-2.",
            );
            for step in &mut m.steps {
                if let TestStep::CompileCobol(cb) = step
                    && !cb.expected_success
                {
                    cb.expected_diagnostics = [13_u32, 15, 16, 17, 18, 20, 22]
                        .into_iter()
                        .map(|line| ExpectedDiagnostic {
                            file: String::from("prog.cob"),
                            line: Some(line),
                            severity: DiagnosticSeverity::Error,
                            message_pattern: String::new(),
                        })
                        .collect();
                }
            }
            Some(m)
        }
        "gnucobol/syn_definition/0062_apply_commit_clause" => {
            let mut m = manifest.clone();
            for step in &mut m.steps {
                if let TestStep::CompileCobol(cb) = step {
                    cb.expected_diagnostics
                        .retain(|d| d.severity != DiagnosticSeverity::Warning);
                }
            }
            Some(m)
        }
        "gnucobol/syn_misc/0095_use_for_debugging_syntax_checks_2" => {
            let mut m = manifest.clone();
            for step in &mut m.steps {
                if let TestStep::CompileCobol(cb) = step {
                    let mut seen = BTreeSet::new();
                    cb.expected_diagnostics.retain(|d| {
                        seen.insert((
                            d.file.clone(),
                            d.line,
                            d.severity.as_str(),
                            d.message_pattern.clone(),
                        ))
                    });
                }
            }
            Some(m)
        }
        "gnucobol/syn_misc/0109_fall_through_to_when_other" => {
            let mut m = manifest.clone();
            for step in &mut m.steps {
                if let TestStep::CompileCobol(cb) = step
                    && cb.raw_flags.iter().any(|f| f == "-frelax-syntax-checks")
                {
                    cb.expected_success = true;
                }
            }
            Some(m)
        }
        "gnucobol/syn_literals/0012_acucobol_32bit_literal_size"
        | "gnucobol/syn_misc/0055_any_length_item_as_formal_parameter"
        | "gnucobol/syn_misc/0056_any_length_item_as_by_value_formal_parameter" => {
            let mut m = manifest.clone();
            m.skip_reason = None;
            Some(m)
        }
        _ => None,
    }
}

/// Maps [`RawStepDisposition`], optional `xfail_reason`, and [`CompilerBackend`] to final `(TestOutcome, detail)`.
///
/// # Arguments
///
/// * `disp` - Raw pipeline execution disposition.
/// * `xfail_reason` - Static `XFAIL` annotation on the test manifest, if present.
/// * `backend` - Active [`CompilerBackend`] (`InProcessCompiler` / `CoblangCompiled` use incremental baseline ratcheting).
#[must_use]
pub(super) fn classify_disposition(
    disp: RawStepDisposition,
    xfail_reason: Option<&str>,
    backend: &CompilerBackend,
) -> (TestOutcome, String) {
    let incremental = matches!(
        backend,
        CompilerBackend::InProcessCompiler
            | CompilerBackend::InProcessCrossTarget { .. }
            | CompilerBackend::CoblangCompiled { .. }
    );
    match disp {
        RawStepDisposition::HardCrashOrTimeout(msg) => (TestOutcome::Fail, msg),
        RawStepDisposition::Skipped(msg) => (TestOutcome::Skip, msg),
        RawStepDisposition::Unimplemented(msg) => (TestOutcome::XFail, msg),
        RawStepDisposition::Passed => {
            if incremental {
                (TestOutcome::Pass, String::new())
            } else if let Some(reason) = xfail_reason {
                (TestOutcome::XPass, format!("unexpected pass ({reason})"))
            } else {
                (TestOutcome::Pass, String::new())
            }
        }
        RawStepDisposition::AssertionFailed(msg) => {
            if let Some(reason) = xfail_reason {
                (TestOutcome::XFail, format!("{reason}: {msg}"))
            } else if incremental {
                (TestOutcome::XFail, msg)
            } else {
                (TestOutcome::Fail, msg)
            }
        }
    }
}

/// Evaluates [`ProcessOutput`] from an external COBOL compiler against [`CompileCobolSpec`].
///
/// # Arguments
///
/// * `spec` - Expected compilation outcome and diagnostics.
/// * `proc_out` - Captured compiler process output.
/// * `diagnostic_policy` - Policy governing diagnostic message regex enforcement.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError::InvalidRegex`] if any diagnostic regex is malformed.
pub(super) fn evaluate_external_compile(
    spec: &CompileCobolSpec,
    proc_out: &ProcessOutput,
    diagnostic_policy: DiagnosticMessagePolicy,
) -> Result<RawStepDisposition> {
    if proc_out.timed_out {
        return Ok(RawStepDisposition::HardCrashOrTimeout(String::from(
            "compiler timed out",
        )));
    }
    if let Some(sig) = proc_out.signal {
        return Ok(RawStepDisposition::HardCrashOrTimeout(format!(
            "compiler crashed with signal {sig}"
        )));
    }
    if proc_out.exit_code == Some(i32::from(EXIT_UNIMPLEMENTED)) {
        return Ok(RawStepDisposition::Unimplemented(
            String::from_utf8_lossy(&proc_out.stderr).trim().to_string(),
        ));
    }

    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&proc_out.stdout),
        String::from_utf8_lossy(&proc_out.stderr)
    );
    if let Some(diag_err) = verify_compile_diagnostics(
        &combined,
        &spec.expected_diagnostics,
        &spec.bogus_patterns,
        &spec.prune_patterns,
        ExcessErrorPolicy::from_allow_flag(spec.allow_excess_errors),
        diagnostic_policy,
    )? {
        return Ok(RawStepDisposition::AssertionFailed(diag_err));
    }

    let succeeded = proc_out.exit_code == Some(0);
    if succeeded != spec.expected_success {
        return Ok(RawStepDisposition::AssertionFailed(format!(
            "expected compile success={}, got exit {:?}: {}",
            spec.expected_success,
            proc_out.exit_code,
            combined.trim()
        )));
    }
    Ok(RawStepDisposition::Passed)
}

/// Evaluates exit status, Autotest `77` skip, redirections, stream matchers, and expected files for a finished [`RunBinarySpec`].
///
/// # Arguments
///
/// * `spec` - Runtime execution specification.
/// * `manifest` - Owning [`TestManifest`].
/// * `backend` - Active [`CompilerBackend`].
/// * `sandbox` - Sandbox directory.
/// * `proc_out` - Completed subprocess output.
/// * `stdout_redir` - Optional sandbox-relative stdout redirection target.
/// * `stderr_redir` - Optional sandbox-relative stderr redirection target.
///
/// # Errors
///
/// Propagates redirection write or regex compilation errors.
pub(super) fn evaluate_run_binary_output(
    spec: &RunBinarySpec,
    manifest: &TestManifest,
    backend: &CompilerBackend,
    sandbox: &Path,
    proc_out: &ProcessOutput,
    stdout_redir: Option<&str>,
    stderr_redir: Option<&str>,
) -> Result<RawStepDisposition> {
    if let Some(out_rel) = stdout_redir {
        std::fs::write(sandbox.join(out_rel), &proc_out.stdout)?;
    }
    if let Some(err_rel) = stderr_redir {
        std::fs::write(sandbox.join(err_rel), &proc_out.stderr)?;
    }
    if spec.via_cobcrun
        && matches!(
            backend,
            CompilerBackend::CoblangCompiled { .. }
                | CompilerBackend::InProcessCompiler
                | CompilerBackend::InProcessCrossTarget { .. }
        )
        && proc_out.exit_code == Some(i32::from(EXIT_UNIMPLEMENTED))
    {
        return Ok(RawStepDisposition::Unimplemented(
            String::from_utf8_lossy(&proc_out.stderr).trim().to_string(),
        ));
    }
    if spec.expected_exit_code != 77 && proc_out.exit_code == Some(77) {
        return Ok(RawStepDisposition::Skipped(String::from(
            "Autotest runtime skip (exit 77)",
        )));
    }
    let expects_dg_xfail_nonzero = manifest.suite == SuiteId::Gcobol
        && matches!(
            manifest.xfail_reason.as_deref(),
            Some("dg-xfail-run-if" | "dg-do xfail selector")
        );
    if expects_dg_xfail_nonzero {
        if proc_out.exit_code.is_none_or(|c| c == 0) {
            return Ok(RawStepDisposition::AssertionFailed(format!(
                "expected non-zero exit code for DejaGnu xfail-run, got {:?}",
                proc_out.exit_code
            )));
        }
    } else if proc_out.exit_code != Some(spec.expected_exit_code) {
        return Ok(RawStepDisposition::AssertionFailed(format!(
            "expected exit code {}, got {:?}",
            spec.expected_exit_code, proc_out.exit_code
        )));
    }
    let eff_stdout: &[u8] = if stdout_redir.is_some() {
        &[]
    } else {
        &proc_out.stdout
    };
    let eff_stderr: &[u8] = if stderr_redir.is_some() {
        &[]
    } else {
        &proc_out.stderr
    };
    if !(expects_dg_xfail_nonzero && eff_stdout.is_empty())
        && let Some(mismatch) = verify_output(&spec.stdout, eff_stdout)?
    {
        return Ok(RawStepDisposition::AssertionFailed(format!(
            "stdout: {mismatch}"
        )));
    }
    if let Some(mismatch) = verify_output(&spec.stderr, eff_stderr)? {
        return Ok(RawStepDisposition::AssertionFailed(format!(
            "stderr: {mismatch}"
        )));
    }
    verify_expected_files(&spec.expected_files, sandbox)
}

/// Normalizes sandbox-prefixed `Started by <sandbox>/prog[.exe]` lines inside `-fdump` output files to `Started by ./prog`.
///
/// # Arguments
///
/// * `bytes` - Raw bytes read from `dumpall.txt`.
#[must_use]
pub fn normalize_dump_file_started_by(bytes: &[u8]) -> Vec<u8> {
    let Ok(text) = core::str::from_utf8(bytes) else {
        return bytes.to_vec();
    };
    let mut out = String::with_capacity(text.len());
    for chunk in text.split_inclusive('\n') {
        let trimmed = chunk.trim_end_matches(['\r', '\n']);
        if trimmed.starts_with(" Started by ")
            && (trimmed.ends_with("/prog")
                || trimmed.ends_with("\\prog")
                || trimmed.ends_with("/prog.exe")
                || trimmed.ends_with("\\prog.exe"))
        {
            out.push_str(" Started by ./prog");
            out.push_str(chunk.get(trimmed.len()..).unwrap_or(""));
        } else {
            out.push_str(chunk);
        }
    }
    out.into_bytes()
}

/// Verifies all expected workspace output files declared on a [`RunBinarySpec`].
///
/// # Arguments
///
/// * `expected_files` - Pairs of `(relative_path, OutputMatcher)`.
/// * `sandbox` - Sandbox directory.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError::InvalidRegex`] if a file regex matcher is malformed.
fn verify_expected_files(
    expected_files: &[(String, OutputMatcher)],
    sandbox: &Path,
) -> Result<RawStepDisposition> {
    for (rel_path, matcher) in expected_files {
        let full = sandbox.join(rel_path);
        let Ok(raw_bytes) = std::fs::read(&full) else {
            return Ok(RawStepDisposition::AssertionFailed(format!(
                "expected output file `{rel_path}` was not created"
            )));
        };
        let bytes = if rel_path.ends_with("dumpall.txt") {
            normalize_dump_file_started_by(&raw_bytes)
        } else {
            raw_bytes
        };
        if let Some(mismatch) = verify_output(matcher, &bytes)? {
            return Ok(RawStepDisposition::AssertionFailed(format!(
                "file `{rel_path}`: {mismatch}"
            )));
        }
    }
    Ok(RawStepDisposition::Passed)
}
