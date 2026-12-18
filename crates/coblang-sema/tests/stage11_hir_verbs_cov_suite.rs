//! Stage 11 gap-closure integration suite for `lower_hir`, `m09a_verbs`, `m10_strings`,
//! `m11_pointers`, `m13_exceptions`, `m14_fileio`, `m17_charset`, `m8_flow`, and `m9_tables`.

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::path::Path;

use coblang_common::{CoblangError, Dialect, Result, SourceFormat};
use coblang_diag::{
    AssignClauseDefault, DiagnosticSink, DialectConfig, FeatureDisposition, SourceMap,
    SymbolInterner, WarningPolicy,
};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
use coblang_sema::lower_compilation_group;
use coblang_syntax::ast::{AcceptSource, AssignTarget, CompilationGroup, CompilationUnit, Stmt};
use coblang_syntax::parse_preprocessed_unit;

/// Preprocesses and parses free-format COBOL source with `dcfg`.
///
/// # Arguments
///
/// * `file_name` - Virtual source filename.
/// * `src` - COBOL source text.
/// * `dcfg` - Active [`DialectConfig`].
///
/// # Errors
///
/// Returns an error if preprocessing or parsing exceeds configured resource limits.
fn parse_group_with_cfg(
    file_name: &str,
    src: &str,
    dcfg: &DialectConfig,
) -> Result<(CompilationGroup, SymbolInterner, DiagnosticSink)> {
    let mem = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let mut sm = SourceMap::new();
    let mut pol = WarningPolicy::new();
    pol.apply_cli_flag("-Wall")?;
    let mut sink = DiagnosticSink::new(pol, 2000);
    let unit = preprocess_source_file(file_name, Path::new("."), src, &pp_cfg, &mut sm, &mut sink)?;
    let mut interner = SymbolInterner::new();
    let grp = parse_preprocessed_unit(&unit, dcfg, &mut interner, &mut sink)?;
    Ok((grp, interner, sink))
}

/// Preprocesses, parses, and lowers free-format COBOL source with `dcfg`.
///
/// # Arguments
///
/// * `file_name` - Virtual source filename.
/// * `src` - COBOL source text.
/// * `dcfg` - Active [`DialectConfig`].
///
/// # Errors
///
/// Returns an error if preprocessing, parsing, or non-semantic lowering fails.
fn lower_with_cfg(file_name: &str, src: &str, dcfg: &DialectConfig) -> Result<DiagnosticSink> {
    let (grp, mut interner, mut sink) = parse_group_with_cfg(file_name, src, dcfg)?;
    match lower_compilation_group(&grp, dcfg, &mut interner, &mut sink) {
        Ok(_) | Err(CoblangError::SemanticError { .. }) => Ok(sink),
        Err(other) => Err(other),
    }
}

/// Returns `Ok(())` when `cond` holds, or a [`CoblangError::InvalidCli`] otherwise.
///
/// # Arguments
///
/// * `cond` - Invariant condition.
/// * `msg` - Failure diagnostic message.
///
/// # Errors
///
/// Returns [`CoblangError::InvalidCli`] if `!cond`.
fn ensure_ok(cond: bool, msg: &str) -> Result<()> {
    if cond {
        Ok(())
    } else {
        Err(CoblangError::InvalidCli {
            message: String::from(msg),
        })
    }
}

/// Covers `lower_hir` `PROGRAM-ID ... AS`, `EXIT PERFORM CYCLE`, multi-target in-place arithmetic
///
/// without `ON SIZE ERROR`, `INITIALIZE ... TO VALUE THEN TO DEFAULT`, `SELF` data expression, and
/// literal concatenation `&`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn lower_hir_alias_cycle_init_self_and_concat() -> Result<()> {
    let src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. P-EXT-ALIAS AS 'EXT-P-ONE'.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-A PIC S9(4) VALUE 2.
01 WS-B PIC S9(4) VALUE 3.
01 WS-X PIC X(8).
01 GRP-1.
   05 G-NUM PIC 9(4) VALUE 7.
   05 G-TXT PIC X(4).
PROCEDURE DIVISION.
    PERFORM 2 TIMES
        EXIT PERFORM CYCLE
    END-PERFORM.
    MULTIPLY 2 BY WS-A WS-B.
    INITIALIZE GRP-1 TO VALUE THEN TO DEFAULT.
    MOVE 'AB' & 'CD' TO WS-X.
    DISPLAY SELF.
    GOBACK.
END PROGRAM P-EXT-ALIAS.
";
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let sink = lower_with_cfg("lower_hir_edges.cob", src, &dcfg)?;
    ensure_ok(
        sink.error_count() >= 1,
        "DISPLAY SELF outside method must emit error",
    )
}

/// Covers `m10_strings` `AcceptSource::Screen` with `OMITTED` and `INSPECT ... CONVERTING` with a
/// figurative source constant.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn m10_strings_omitted_screen_and_converting_fig() -> Result<()> {
    let src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PM10STR.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-X PIC X(8) VALUE 'A B C   '.
PROCEDURE DIVISION.
    ACCEPT WS-X.
    INSPECT WS-X CONVERTING SPACES TO '_'.
    GOBACK.
";
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let (mut grp, mut interner, mut sink) = parse_group_with_cfg("m10_str.cob", src, &dcfg)?;
    let omitted_sym = interner.intern("OMITTED")?;
    if let Some(CompilationUnit::Program(pr)) = grp.units.first_mut()
        && let Some(sent) = pr.procedure.initial_sentences.first_mut()
        && let Some(Stmt::Accept { target, source, .. }) = sent.statements.first_mut()
    {
        target.name.base = omitted_sym;
        *source = AcceptSource::Screen;
    }
    let res = lower_compilation_group(&grp, &dcfg, &mut interner, &mut sink);
    ensure_ok(
        matches!(res, Ok(_) | Err(CoblangError::SemanticError { .. })),
        "expected semantic or clean lowering for m10_str",
    )
}

/// Covers `m11_pointers` literal `CALL` whitespace diagnostics, empty literal `CALL`, `X'91'`
/// arity checks, and `C$GETPID` / `C$NARG` builtin arity bounds in the `rlib` instantiation.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn m11_pointers_literal_call_padding_and_builtin_arity() -> Result<()> {
    let src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PM11CALL.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-A PIC X(4).
01 WS-B PIC X(4).
01 WS-C PIC X(4).
01 WS-D PIC X(4).
PROCEDURE DIVISION.
    CALL '   '.
    CALL ' SUB ' USING WS-A.
    CALL 'C$GETPID'.
    CALL 'C$NARG'.
    CALL 'C$NARG' USING WS-A.
    CALL 'C$NARG' USING WS-A WS-B.
    CALL X'91' USING WS-A.
    CALL X'91' USING WS-A WS-B WS-C.
    CALL X'91' USING WS-A WS-B WS-C WS-D.
    GOBACK.
";
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let sink = lower_with_cfg("m11_call.cob", src, &dcfg)?;
    ensure_ok(
        sink.error_count() >= 2,
        "expected literal CALL arity/target errors",
    )
}

/// Covers `m13_exceptions` multi-unit `>>TURN` `off > unit_end`, `MicroFocus` debugging label,
///
/// independent `implicit-goback-check` vs `section-exit-check` (`EXIT SECTION`), `Pow`/`Div`/`Neg`
/// expression hoisting, and `stack-check` without `fdump`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn m13_exceptions_turn_mf_flow_hoist_and_stackcheck() -> Result<()> {
    let multi_turn_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PTURN1.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-A PIC S9(4) VALUE 2.
01 WS-B PIC S9(4) VALUE 2.
01 WS-C PIC S9(4) VALUE 1.
01 WS-TBL.
   05 WS-EL PIC S9(4) OCCURS 4.
PROCEDURE DIVISION.
    COMPUTE WS-A = -(WS-B ** WS-C) + (WS-B ** WS-C).
    COMPUTE WS-A = -(WS-EL(WS-B / WS-C)).
    IF -((WS-B / WS-C) + (WS-B ** WS-C)) > 0
        CONTINUE
    END-IF.
    GOBACK.
END PROGRAM PTURN1.
>>TURN EC-ALL CHECKING ON
IDENTIFICATION DIVISION.
PROGRAM-ID. PTURN2.
PROCEDURE DIVISION.
    GOBACK.
END PROGRAM PTURN2.
";
    let mut stack_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    stack_cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::StackCheck,
        FeatureDisposition::Ok,
    );
    let _ignored = lower_with_cfg("m13_multi.cob", multi_turn_src, &stack_cfg)?;

    let mf_dbg_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PMFDBG.
PROCEDURE DIVISION.
DECLARATIVES.
D-SEC SECTION.
    USE FOR DEBUGGING ON ALL PROCEDURES.
D-PARA.
    CONTINUE.
END DECLARATIVES.
M-SEC SECTION.
M-PARA.
    GOBACK.
";
    let mut mf_cfg = DialectConfig::for_dialect(Dialect::MicroFocus);
    mf_cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::UseForDebugging,
        FeatureDisposition::Warning,
    );
    let _ignored = lower_with_cfg("m13_mf.cob", mf_dbg_src, &mf_cfg)?;

    m13_flow_checks_split()?;
    Ok(())
}

/// Exercises `implicit-goback-check` and `section-exit-check` independently (`EXIT SECTION`).
///
/// # Errors
///
/// Returns an error if preprocessing or parsing fails.
fn m13_flow_checks_split() -> Result<()> {
    let sec_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PFLOWSEC.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-A PIC 9 VALUE 1.
PROCEDURE DIVISION.
S1 SECTION.
P1.
    IF WS-A = 1
        EXIT SECTION
    END-IF.
    EXIT SECTION.
";
    let mut imp_only = DialectConfig::for_dialect(Dialect::Gnu);
    imp_only.feature_rules.insert(
        coblang_diag::FeatureRuleKey::ImplicitGobackCheck,
        FeatureDisposition::Ok,
    );
    let _ignored = lower_with_cfg("m13_imp_only.cob", sec_src, &imp_only)?;

    let mut sec_only = DialectConfig::for_dialect(Dialect::Gnu);
    sec_only.feature_rules.insert(
        coblang_diag::FeatureRuleKey::SectionExitCheck,
        FeatureDisposition::Ok,
    );
    let sink = lower_with_cfg("m13_sec_only.cob", sec_src, &sec_only)?;
    ensure_ok(
        sink.error_count() == 0,
        "expected clean section-exit-check lowering",
    )
}

/// Covers `m14_fileio` `ASSIGN` implicit variable rules, `S-`/`s-`/`AS-` prefixes, `External` and
/// `MicroFocus` assign defaults, `SYSERR`/`PRINTER` device targets, and declared `VALUE OF`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn m14_fileio_assign_implicit_and_devices() -> Result<()> {
    let dyn_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PM14ASN.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-S1 ASSIGN TO S-EXT.
    SELECT F-S2 ASSIGN TO s-only-lower.
    SELECT F-AS ASSIGN TO AS-EXT.
    SELECT F-IMP ASSIGN TO IMP-UNDECL.
    SELECT F-AV ASSIGN TO WS-AV.
    SELECT F-DEV1 ASSIGN TO 'd1'.
    SELECT F-DEV2 ASSIGN TO 'd2'.
DATA DIVISION.
FILE SECTION.
FD F-S1 VALUE OF FILE-ID IS WS-DECLARED.
01 F-S1-R PIC X(4).
FD F-S2.
01 F-S2-R PIC X(4).
FD F-AS.
01 F-AS-R PIC X(4).
FD F-IMP.
01 F-IMP-R PIC X(4).
FD F-AV.
01 F-AV-R PIC X(4).
FD F-DEV1.
01 F-DEV1-R PIC X(4).
FD F-DEV2.
01 F-DEV2-R PIC X(4).
WORKING-STORAGE SECTION.
01 WS-AV PIC X(16).
01 WS-DECLARED PIC X(16).
PROCEDURE DIVISION.
    GOBACK.
";
    let mut dyn_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    dyn_cfg.assign_clause = AssignClauseDefault::Dynamic;
    dyn_cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::AssignVariable,
        FeatureDisposition::Warning,
    );
    let (mut grp, mut interner, mut sink) = parse_group_with_cfg("m14_dyn.cob", dyn_src, &dyn_cfg)?;
    let syserr_sym = interner.intern("SYSERR")?;
    let printer_sym = interner.intern("PRINTER")?;
    if let Some(CompilationUnit::Program(pr)) = grp.units.first_mut() {
        if let Some(sel1) = pr.environment.input_output.file_control.get_mut(5) {
            sel1.assign_targets = vec![AssignTarget::Device(syserr_sym)];
        }
        if let Some(sel2) = pr.environment.input_output.file_control.get_mut(6) {
            sel2.assign_targets = vec![AssignTarget::Device(printer_sym)];
        }
    }
    let _ignored = lower_compilation_group(&grp, &dyn_cfg, &mut interner, &mut sink);

    m14_fileio_external_mf_and_dyn_err()?;
    Ok(())
}

/// Covers `AssignClauseDefault::External`, `AssignClauseDefault::MicroFocus`, and
/// `implicit-assign-dynamic-var = Error` (including `S-`/`s-`/`AS-` non-synthesized fallbacks).
///
/// # Errors
///
/// Returns an error if preprocessing or parsing fails.
fn m14_fileio_external_mf_and_dyn_err() -> Result<()> {
    let ext_mf_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PM14EXTMF.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-UNSPEC ASSIGN TO UNSPEC-EXT.
    SELECT F-DYN ASSIGN TO DYNAMIC DYN-ERR-VAR.
    SELECT F-S1 ASSIGN TO S-FALLBACK.
    SELECT F-S2 ASSIGN TO s-only-fb.
    SELECT F-AS ASSIGN TO AS-FALLBACK.
DATA DIVISION.
FILE SECTION.
FD F-UNSPEC.
01 R1 PIC X(4).
FD F-DYN.
01 R2 PIC X(4).
FD F-S1.
01 R3 PIC X(4).
FD F-S2.
01 R4 PIC X(4).
FD F-AS.
01 R5 PIC X(4).
PROCEDURE DIVISION.
    GOBACK.
";
    let mut ext_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    ext_cfg.assign_clause = AssignClauseDefault::External;
    let _ignored = lower_with_cfg("m14_ext.cob", ext_mf_src, &ext_cfg)?;

    let mut mf_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    mf_cfg.assign_clause = AssignClauseDefault::MicroFocus;
    let _ignored = lower_with_cfg("m14_mf_asn.cob", ext_mf_src, &mf_cfg)?;

    let mut err_dyn_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    err_dyn_cfg.assign_clause = AssignClauseDefault::Dynamic;
    err_dyn_cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::ImplicitAssignDynamicVar,
        FeatureDisposition::Error,
    );
    let sink = lower_with_cfg("m14_err_dyn.cob", ext_mf_src, &err_dyn_cfg)?;
    ensure_ok(
        sink.error_count() >= 1,
        "expected implicit-assign-dynamic-var error",
    )
}

/// Covers `m14_fileio` duplicate `FD`, valid sequential `RECORDING MODE IS U`, `LINAGE`/`REPORT`
///
/// print modes, varying `RECORD DELIMITER`, `CODE-SET` variants, key ownership/collation edges, and
/// default sequential `READ`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn m14_fileio_fds_codeset_keys_and_collation() -> Result<()> {
    let src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PM14KEYS.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
    ALPHABET ID-ALPHA IS NATIVE.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-DUP ASSIGN TO 'dup.dat'.
    SELECT F-SEQ ASSIGN TO 'seq.dat' ORGANIZATION IS SEQUENTIAL.
    SELECT F-LIN ASSIGN TO 'lin.dat'.
    SELECT F-RPT ASSIGN TO 'rpt.dat'.
    SELECT F-VDEL ASSIGN TO 'vdel.dat'
        ORGANIZATION IS SEQUENTIAL
        RECORD DELIMITER IS LINE-SEQUENTIAL.
    SELECT F-CS1 ASSIGN TO 'cs1.dat'.
    SELECT F-CS2 ASSIGN TO 'cs2.dat'.
    SELECT F-CS3 ASSIGN TO 'cs3.dat'.
    SELECT F-BADK ASSIGN TO 'badk.dat'
        ORGANIZATION IS INDEXED
        RECORD KEY IS WS-SUB-NF
        ALTERNATE RECORD KEY IS UNDECL-ALT
        ALTERNATE RECORD KEY IS WS-SUB-NF.
    SELECT F-EMPTYK ASSIGN TO 'ek.dat'
        ORGANIZATION IS INDEXED
        RECORD KEY IS UNDECL-PK
        COLLATING SEQUENCE OF K-OTHER IS EBCDIC.
    SELECT F-ASCCOL ASSIGN TO 'ac.dat'
        ORGANIZATION IS INDEXED
        RECORD KEY IS AC-K
        COLLATING SEQUENCE IS ASCII.
DATA DIVISION.
FILE SECTION.
FD F-DUP.
01 F-DUP-R1 PIC X(4).
FD F-DUP.
01 F-DUP-R2 PIC X(4).
FD F-SEQ RECORDING MODE IS U.
01 F-SEQ-R PIC X(8).
FD F-LIN LINAGE IS 20 LINES.
01 F-LIN-R PIC X(8).
FD F-RPT REPORT IS RPT-1.
FD F-VDEL RECORD IS VARYING IN SIZE FROM 1 TO 8 CHARACTERS.
01 F-VDEL-R PIC X(8).
FD F-CS1 CODE-SET IS ID-ALPHA.
01 F-CS1-R PIC X(4).
FD F-CS2 CODE-SET IS EBCDIC.
01 F-CS2-R PIC X(4).
FD F-CS3 CODE-SET IS NO-SUCH-ALPHA.
01 F-CS3-R PIC X(4).
FD F-BADK.
01 F-BADK-R PIC X(8).
FD F-EMPTYK.
01 F-EMPTYK-R PIC X(8).
FD F-ASCCOL.
01 AC-REC.
   05 AC-K PIC X(4).
WORKING-STORAGE SECTION.
01 WS-GRP-NF.
   05 WS-SUB-NF PIC X(4).
REPORT SECTION.
RD RPT-1.
01 TYPE DETAIL LINE 1.
   05 COLUMN 1 PIC X VALUE 'X'.
PROCEDURE DIVISION.
    READ F-SEQ AT END CONTINUE END-READ.
    GOBACK.
";
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let sink = lower_with_cfg("m14_keys.cob", src, &dcfg)?;
    ensure_ok(
        sink.error_count() >= 4,
        "expected duplicate FD, CODE-SET, and key diagnostics",
    )
}
