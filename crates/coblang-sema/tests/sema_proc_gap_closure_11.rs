//! Stage 11 Procedure Division / HIR lowering coverage gap-closure suite for `coblang-sema`
//! (`lower_hir`, `m09a_verbs`, `m10_strings`, `m11_pointers`, `m13_exceptions`, `m14_fileio`,
//! `m8_flow`, and `m9_tables`).

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use coblang_common::{CoblangError, Dialect, Result, SourceFormat};
use coblang_diag::{
    AssignClauseDefault, BoundCheckToggle, ConstantFoldingMode, DefaultColSeqMode, DiagnosticSink,
    DialectConfig, ExplicitSyntaxRelaxation, FeatureDisposition, RelaxedSyntaxMode, SourceMap,
    SymbolInterner, WarningPolicy,
};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
use coblang_sema::lower_compilation_group;
use coblang_syntax::parse_preprocessed_unit;

/// Runs preprocessing, parsing, and semantic lowering, returning the [`DiagnosticSink`].
///
/// # Arguments
///
/// * `file_name` - Logical source filename.
/// * `format` - [`SourceFormat`] (`Free` or `Fixed`).
/// * `src` - COBOL source text.
/// * `dcfg` - [`DialectConfig`] settings.
/// * `wpol` - [`WarningPolicy`] settings.
/// * `resolver` - [`InMemoryCopybookResolver`] providing any referenced copybooks.
///
/// # Errors
///
/// Returns [`CoblangError`] if preprocessing or parsing encounters an internal limit failure.
fn run_sema_with_resolver(
    file_name: &str,
    format: SourceFormat,
    src: &str,
    dcfg: &DialectConfig,
    wpol: WarningPolicy,
    resolver: &InMemoryCopybookResolver,
) -> Result<DiagnosticSink> {
    let pp_cfg = PreprocessConfig {
        initial_format: format,
        dialect_config: dcfg,
        debug_policy: DebugLinePolicy::CompileDebugLines,
        initial_defines: &[],
        copybook_resolver: resolver,
    };
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(wpol, 500);
    let unit = preprocess_source_file(
        file_name,
        std::path::Path::new("."),
        src,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let grp = parse_preprocessed_unit(&unit, dcfg, &mut interner, &mut sink)?;
    let _ignored = lower_compilation_group(&grp, dcfg, &mut interner, &mut sink);
    Ok(sink)
}

/// Runs `coblang-sema` with an empty copybook resolver and default `-Wall -Wextra` warning policy.
///
/// # Arguments
///
/// * `file_name` - Logical source filename.
/// * `src` - Free-format COBOL source text.
/// * `dcfg` - [`DialectConfig`] settings.
///
/// # Errors
///
/// Returns [`CoblangError`] if warning policy configuration, preprocessing, or parsing fails.
fn run_free(file_name: &str, src: &str, dcfg: &DialectConfig) -> Result<DiagnosticSink> {
    let mut wpol = WarningPolicy::new();
    wpol.apply_cli_flag("-Wall")?;
    wpol.apply_cli_flag("-Wextra")?;
    wpol.apply_cli_flag("-Wunreachable")?;
    let resolver = InMemoryCopybookResolver::new();
    run_sema_with_resolver(file_name, SourceFormat::Free, src, dcfg, wpol, &resolver)
}

/// Verifies `cond`, returning an [`CoblangError::InvalidCli`] failure when `false`.
///
/// # Arguments
///
/// * `cond` - Expected predicate.
/// * `msg` - Diagnostic message on failure.
///
/// # Errors
///
/// Returns [`CoblangError::InvalidCli`] when `cond` is `false`.
fn ensure_true(cond: bool, msg: &str) -> Result<()> {
    if cond {
        Ok(())
    } else {
        Err(CoblangError::InvalidCli {
            message: String::from(msg),
        })
    }
}

/// Multi-unit prototype matching, role-swap, and signature mismatch fixture.
const PROTO_MATCH_AND_MISMATCH_SRC: &str = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PMATCH IS PROTOTYPE.
DATA DIVISION.
LINKAGE SECTION.
01 P-GRP.
   05 P-CH PIC X(4).
PROCEDURE DIVISION USING P-GRP.
END PROGRAM PMATCH.

IDENTIFICATION DIVISION.
PROGRAM-ID. PMIS-INIT IS PROTOTYPE.
DATA DIVISION.
LINKAGE SECTION.
01 A PIC 9(4).
PROCEDURE DIVISION USING A.
END PROGRAM PMIS-INIT.

IDENTIFICATION DIVISION.
PROGRAM-ID. PMIS-PARA IS PROTOTYPE.
DATA DIVISION.
LINKAGE SECTION.
01 A PIC 9(4).
PROCEDURE DIVISION USING A.
END PROGRAM PMIS-PARA.

IDENTIFICATION DIVISION.
PROGRAM-ID. PMIS-SEC IS PROTOTYPE.
DATA DIVISION.
LINKAGE SECTION.
01 A PIC 9(4).
PROCEDURE DIVISION USING A.
END PROGRAM PMIS-SEC.

IDENTIFICATION DIVISION.
PROGRAM-ID. PMIS-SEC2 IS PROTOTYPE.
DATA DIVISION.
LINKAGE SECTION.
01 A PIC 9(4).
PROCEDURE DIVISION USING A.
END PROGRAM PMIS-SEC2.

IDENTIFICATION DIVISION.
PROGRAM-ID. PMIS-EMPTY IS PROTOTYPE.
DATA DIVISION.
LINKAGE SECTION.
01 A PIC 9(4).
PROCEDURE DIVISION USING A.
END PROGRAM PMIS-EMPTY.

IDENTIFICATION DIVISION.
PROGRAM-ID. ROLE-SWAP-PF IS PROTOTYPE.
PROCEDURE DIVISION.
END PROGRAM ROLE-SWAP-PF.

IDENTIFICATION DIVISION.
FUNCTION-ID. ROLE-SWAP-FP IS PROTOTYPE.
DATA DIVISION.
LINKAGE SECTION.
01 R PIC 9.
PROCEDURE DIVISION RETURNING R.
END FUNCTION ROLE-SWAP-FP.

IDENTIFICATION DIVISION.
FUNCTION-ID. FMATCH IS PROTOTYPE.
DATA DIVISION.
LINKAGE SECTION.
01 R PIC 9(4).
PROCEDURE DIVISION RETURNING R.
END FUNCTION FMATCH.

IDENTIFICATION DIVISION.
FUNCTION-ID. FMIS IS PROTOTYPE.
DATA DIVISION.
LINKAGE SECTION.
01 R PIC 9(4).
PROCEDURE DIVISION RETURNING R.
END FUNCTION FMIS.

IDENTIFICATION DIVISION.
PROGRAM-ID. PMATCH.
DATA DIVISION.
LINKAGE SECTION.
01 P-GRP.
   05 P-CH PIC X(4).
PROCEDURE DIVISION USING P-GRP.
    GOBACK.
END PROGRAM PMATCH.

IDENTIFICATION DIVISION.
PROGRAM-ID. PMIS-INIT.
DATA DIVISION.
LINKAGE SECTION.
01 A PIC X(8).
PROCEDURE DIVISION USING A.
    CONTINUE.
END PROGRAM PMIS-INIT.

IDENTIFICATION DIVISION.
PROGRAM-ID. PMIS-PARA.
DATA DIVISION.
LINKAGE SECTION.
01 A PIC X(8).
PROCEDURE DIVISION USING A.
P1.
    CONTINUE.
END PROGRAM PMIS-PARA.

IDENTIFICATION DIVISION.
PROGRAM-ID. PMIS-SEC.
DATA DIVISION.
LINKAGE SECTION.
01 A PIC X(8).
PROCEDURE DIVISION USING A.
S1 SECTION.
    CONTINUE.
P1.
    GOBACK.
END PROGRAM PMIS-SEC.

IDENTIFICATION DIVISION.
PROGRAM-ID. PMIS-SEC2.
DATA DIVISION.
LINKAGE SECTION.
01 A PIC X(8).
PROCEDURE DIVISION USING A.
S1 SECTION.
P1.
    GOBACK.
END PROGRAM PMIS-SEC2.

IDENTIFICATION DIVISION.
PROGRAM-ID. PMIS-EMPTY.
DATA DIVISION.
LINKAGE SECTION.
01 A PIC X(8).
   88 C-A VALUE 'X'.
PROCEDURE DIVISION USING UNDECL-P C-A.
END PROGRAM PMIS-EMPTY.

IDENTIFICATION DIVISION.
PROGRAM-ID. ROLE-SWAP-FP.
PROCEDURE DIVISION.
    GOBACK.
END PROGRAM ROLE-SWAP-FP.

IDENTIFICATION DIVISION.
FUNCTION-ID. ROLE-SWAP-PF.
DATA DIVISION.
LINKAGE SECTION.
01 R PIC 9.
PROCEDURE DIVISION RETURNING R.
    MOVE 1 TO R
    GOBACK.
END FUNCTION ROLE-SWAP-PF.

IDENTIFICATION DIVISION.
FUNCTION-ID. FMATCH.
DATA DIVISION.
LINKAGE SECTION.
01 R PIC 9(4).
PROCEDURE DIVISION RETURNING R.
    MOVE 1 TO R
    GOBACK.
END FUNCTION FMATCH.

IDENTIFICATION DIVISION.
FUNCTION-ID. FMIS.
DATA DIVISION.
LINKAGE SECTION.
01 R PIC X(4).
PROCEDURE DIVISION RETURNING R.
    MOVE 'A' TO R
    GOBACK.
END FUNCTION FMIS.
";

/// Covers `lower_hir` program/function prototypes, `first_proc_stmt_span`, `DEFAULT ROUNDED`,
/// `ANY LENGTH` `FILLER`, `SYMBOLIC CONSTANT`, `__no_fast_compare`, and dangling `FILLER` linkage.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn lower_hir_prototypes_and_unit_flags() -> Result<()> {
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let proto_order_err = "
IDENTIFICATION DIVISION.
PROGRAM-ID. CONC1.
PROCEDURE DIVISION.
    GOBACK.
END PROGRAM CONC1.

IDENTIFICATION DIVISION.
PROGRAM-ID. LATE-PROTO IS PROTOTYPE.
END PROGRAM LATE-PROTO.

IDENTIFICATION DIVISION.
FUNCTION-ID. LATE-FN-PROTO IS PROTOTYPE.
DATA DIVISION.
LINKAGE SECTION.
01 R PIC 9.
PROCEDURE DIVISION RETURNING R.
END FUNCTION LATE-FN-PROTO.
";
    let s1 = run_free("proto_order.cob", proto_order_err, &dcfg)?;
    ensure_true(s1.has_errors(), "expected prototype ordering errors")?;

    let s2 = run_free("proto_mismatch.cob", PROTO_MATCH_AND_MISMATCH_SRC, &dcfg)?;
    ensure_true(
        s2.warning_count() >= 4,
        "expected prototype mismatch warnings",
    )?;

    let mut flag_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    flag_cfg.fast_compare_policy = coblang_diag::FastComparePolicy::Disabled;
    flag_cfg.recursive_check_policy = coblang_diag::RecursiveCheckPolicy::Disabled;
    flag_cfg
        .driver_flags
        .set(coblang_diag::DriverDialectFlag::ExecutableMain, true);
    flag_cfg
        .driver_flags
        .set(coblang_diag::DriverDialectFlag::GcobolFlavor, true);
    flag_cfg.bounds_checks.refmod = BoundCheckToggle::EnabledFatal;

    let unit_flags_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. UFLAGS.
OPTIONS.
    DEFAULT ROUNDED MODE IS NEAREST-EVEN.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
    SYMBOLIC CONSTANT SYM-STR IS 'HELLO' SYM-NUM IS 42.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-PTR USAGE POINTER.
01 WS-X   PIC X(8) VALUE SYM-STR.
01 WS-N   PIC 9(4) VALUE SYM-NUM.
LINKAGE SECTION.
01 FILLER PIC X ANY LENGTH.
01 LNK-ANY PIC X ANY LENGTH.
01 FILLER.
   05 LNK-FILLER-SUB PIC X(4).
PROCEDURE DIVISION USING LNK-ANY.
    ENTRY 'ALT-ENT' USING LNK-FILLER-SUB.
    DISPLAY WS-X WS-N LNK-FILLER-SUB.
    EXIT PROGRAM RETURNING 1.
    GOBACK.
END PROGRAM UFLAGS.
";
    let _ignored = run_free("unit_flags.cob", unit_flags_src, &flag_cfg)?;
    Ok(())
}

/// `EC-*` check verb keys, `RETURN-CODE` disabled diagnostics, `MOVE` multi-target staging,
/// `DISPLAY` `EC-BOUND-FATAL` span adjustment, `CORRESPONDING`, and bitwise operator fixture.
const EC_AND_ARITH_SRC: &str = "
>>TURN EC-BOUND-FATAL CHECKING ON
IDENTIFICATION DIVISION.
FUNCTION-ID. FN-RET.
DATA DIVISION.
LINKAGE SECTION.
01 R PIC 9(4).
PROCEDURE DIVISION RETURNING R.
    GOBACK RETURNING R.
END FUNCTION FN-RET.

IDENTIFICATION DIVISION.
PROGRAM-ID. P-EC-ARITH.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-A PIC S9(6) VALUE 10.
01 WS-B PIC S9(6) VALUE 3.
01 WS-C PIC S9(6) VALUE 2.
01 WS-STR PIC X(10) VALUE 'ABCDE'.
01 WS-P1 PIC X(5).
01 WS-P2 PIC X(5).
01 WS-DYN-LEN PIC 9(2) VALUE 4.
01 WS-PIC-L PIC X(8) OCCURS 1.
01 WS-TBL.
   05 WS-EL PIC X(4) OCCURS 3.
01 GRP-1.
   05 G-NUM1 PIC 9(4) VALUE 1.
   05 G-NUM2 PIC 9(4) VALUE 2.
   05 G-PTR  USAGE POINTER.
01 GRP-2.
   05 G-NUM1 PIC 9(4) VALUE 3.
   05 G-NUM2 PIC 9(4) VALUE 4.
   05 G-PTR  PIC X(4).
01 GRP-3.
   05 G-PTR  USAGE POINTER.
LINKAGE SECTION.
01 LNK-ANY PIC X ANY LENGTH.
PROCEDURE DIVISION USING LNK-ANY.
    COMPUTE WS-A = -(WS-B + WS-C + 1)
        ON SIZE ERROR DISPLAY 'SE'
    END-COMPUTE.
    COMPUTE WS-A = 1
        NOT ON SIZE ERROR DISPLAY 'NSE'
    END-COMPUTE.
    ADD WS-B WS-C TO WS-A
        ON SIZE ERROR DISPLAY 'SE'
    END-ADD.
    ADD WS-B TO WS-A.
    SUBTRACT WS-B WS-C FROM WS-A
        ON SIZE ERROR DISPLAY 'SE'
    END-SUBTRACT.
    SUBTRACT WS-B FROM WS-A
        NOT ON SIZE ERROR DISPLAY 'NSE'
    END-SUBTRACT.
    MULTIPLY WS-B BY WS-A.
    MULTIPLY WS-B BY WS-A
        NOT ON SIZE ERROR DISPLAY 'NSE'
    END-MULTIPLY.
    DIVIDE WS-B INTO WS-A
        NOT ON SIZE ERROR DISPLAY 'NSE'
    END-DIVIDE.
    CALL 'SUB'
        NOT ON EXCEPTION DISPLAY 'NE'
    END-CALL.
    STRING 'A' DELIMITED BY SIZE INTO WS-STR
        ON OVERFLOW DISPLAY 'OV'
    END-STRING.
    STRING 'A' DELIMITED BY SIZE INTO WS-STR
        NOT ON OVERFLOW DISPLAY 'NOV'
    END-STRING.
    UNSTRING WS-STR DELIMITED BY ' ' INTO WS-P1 WS-P2
        ON OVERFLOW DISPLAY 'OV'
    END-UNSTRING.
    UNSTRING WS-STR DELIMITED BY ' ' INTO WS-P1 WS-P2
        NOT ON OVERFLOW DISPLAY 'NOV'
    END-UNSTRING.
    MOVE WS-A TO WS-B WS-C.
    MOVE GRP-1 TO WS-P1 WS-P2.
    MOVE LNK-ANY TO WS-P1 WS-P2.
    MOVE LENGTH OF LNK-ANY TO WS-A.
    DISPLAY WS-EL(1).
    IF TRUE DISPLAY WS-EL(1) END-IF.
    DISPLAY WS-STR ON EXCEPTION CONTINUE END-DISPLAY.
    DISPLAY WS-STR.
    MOVE CORR GRP-1 TO GRP-2 GRP-3.
    MOVE CORR GRP-2 TO GRP-3.
    ADD CORR GRP-1 TO GRP-2.
    ADD CORR GRP-1 TO GRP-2
        ON SIZE ERROR DISPLAY 'CORR-SE'
    END-ADD.
    SUBTRACT CORR GRP-1 FROM GRP-2
        NOT ON SIZE ERROR DISPLAY 'CORR-NSE'
    END-SUBTRACT.
    COMPUTE WS-A = B-NOT WS-B.
    COMPUTE WS-A = (WS-B B-AND WS-C) B-OR (WS-B B-XOR 1).
    COMPUTE WS-A = (WS-B B-SHIFT-L 1) + (WS-B B-SHIFT-R 1).
    COMPUTE WS-A = (WS-B B-SHIFT-LC 1) + (WS-B B-SHIFT-RC 1).
    INITIALIZE GRP-1 NUMERIC TO VALUE.
    INITIALIZE GRP-1 OBJECT-REFERENCE TO VALUE.
    EXIT PROGRAM RETURNING 1.
    GOBACK RETURNING 1.
END PROGRAM P-EC-ARITH.
";

/// Static dead-branch, `LENGTH OF <typedef>`, `PIC L`, relaxed subscripts, and `ADD/SUBTRACT TABLE` fixture.
const DEAD_AND_TABLE_ARITH_SRC: &str = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PDEAD.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 MY-TD IS TYPEDEF PIC X(12).
01 WS-LEN PIC 9(4) VALUE 3.
01 WS-DYN PIC LX(10) DEPENDING ON WS-LEN.
01 ODO-GRP.
   05 ODO-EL PIC X OCCURS 1 TO 3 DEPENDING ON WS-LEN.
01 WS-A   PIC 9(4) VALUE 1.
01 WS-X   PIC X(10).
01 TBL-2D.
   05 R1 OCCURS 2.
      10 C1 PIC X(2) OCCURS 3.
01 NUM-TBL.
   05 NT-EL PIC 9(4) OCCURS 2.
   05 ED-EL PIC ZZZ9 OCCURS 2.
   05 AL-EL PIC X(4) OCCURS 2.
PROCEDURE DIVISION.
    IF 1 = 2
        IF 1 = 2
            MOVE 1 TO UNDECL-DEAD
        END-IF
    END-IF.
    MOVE LENGTH OF MY-TD TO WS-A.
    MOVE LENGTH OF NO-SUCH-TD TO WS-A.
    MOVE LENGTH OF WS-DYN TO WS-A.
    MOVE LENGTH OF ODO-GRP TO WS-A.
    MOVE WS-DYN TO WS-X WS-X.
    MOVE 'AB' TO C1(1).
    MOVE LENGTH OF C1(WS-A, 1) TO WS-A.
    MOVE LENGTH OF C1(1, 1)(1:1) TO WS-A.
    MOVE 'AB' TO C1(ALL, ALL).
    MOVE 'AB' TO C1('BAD', 1).
    SORT C1 OF R1.
    SORT TBL-2D(1:2).
    MOVE 'X' TO CURRENT-DATE.
    MOVE 1 TO COL.
    ADD TABLE NT-EL 1 TO NT-EL.
    ADD TABLE AL-EL TO NT-EL GIVING ED-EL AL-EL.
    SUBTRACT TABLE NT-EL UNDECL-TBL FROM AL-EL.
    GOBACK.
";

/// Copybook `>>TURN` refmod, report-entry `NumericEdited`, and empty handler fixture.
const EMPTY_SE_AND_RPT_SRC: &str = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PEMPTYSE.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT RF ASSIGN 'rf.txt'.
DATA DIVISION.
FILE SECTION.
FD RF REPORT IS R1.
WORKING-STORAGE SECTION.
COPY TURNCPY.
01 WS-A PIC 9(4) VALUE 1.
01 WS-ED PIC ZZZ9.
01 WS-X PIC X(8) VALUE 'ABCDEFGH'.
01 G-ONE.
   05 ONLY-ONE PIC 9(4) VALUE 1.
01 G-TWO.
   05 ONLY-ONE PIC 9(4) VALUE 2.
REPORT SECTION.
RD R1.
01 TYPE DETAIL.
   05 RPT-ED LINE 1 COL 1 PIC ZZZ9 SOURCE WS-A.
PROCEDURE DIVISION.
    DISPLAY RF WS-ED.
    MOVE WS-X(1:2) TO WS-X(3:2).
>>TURN REF-MOD-ZERO-LENGTH CHECKING OFF
    MOVE WS-X(1:2) TO WS-X(5:2).
    COMPUTE WS-A = RPT-ED + 1.
    ADD 1 TO WS-A
        ON SIZE ERROR CONTINUE
        NOT ON SIZE ERROR CONTINUE
    END-ADD.
    ADD CORR 123 G-ONE TO G-TWO
        ON SIZE ERROR DISPLAY '1'
    END-ADD.
    CALL 'SUB'
        ON EXCEPTION CONTINUE
        NOT ON EXCEPTION CONTINUE
    END-CALL.
    GOBACK.
";

/// Covers `lower_hir` `EC-*` check verb keys, `RETURN-CODE` disabled diagnostics, `MOVE` multi-target
///
/// staging, `ACU`/`move-ibm`, `DISPLAY` `EC-BOUND-FATAL` span adjustment, `run_in_dead_branch`,
/// `arithmetic-osvs`, `ADD/SUBTRACT TABLE`, `CORRESPONDING` latching, and bitwise operators.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn lower_hir_verbs_bitwise_corr_and_subscripts() -> Result<()> {
    let mut ec_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    ec_cfg.bounds_checks.refmod = BoundCheckToggle::EnabledFatal;
    ec_cfg
        .disabled_registers
        .insert(String::from("RETURN-CODE"));
    ec_cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::MoveIbm,
        FeatureDisposition::Ok,
    );
    ec_cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::ArithmeticOsvs,
        FeatureDisposition::Ok,
    );

    let s1 = run_free("ec_arith.cob", EC_AND_ARITH_SRC, &ec_cfg)?;
    ensure_true(s1.has_errors(), "expected RETURN-CODE disabled diagnostics")?;

    let acu_cfg = DialectConfig::for_dialect(Dialect::Acu);
    let acu_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. P-ACU.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-NUM PIC 9(4) VALUE 1234.
01 WS-X   PIC X(4) VALUE 'ABCD'.
PROCEDURE DIVISION.
    MOVE SPACES TO WS-NUM.
    MOVE SPACES TO WS-X.
    MOVE SPACES TO WS-NUM(1:2).
    GOBACK.
";
    let s_acu = run_free("acu_move.cob", acu_src, &acu_cfg)?;
    ensure_true(!s_acu.has_errors(), "acu figurative move should succeed")?;

    lower_hir_table_arith_typedef_and_copy_refmod()?;
    Ok(())
}

/// Covers `ADD/SUBTRACT TABLE`, `LENGTH OF <typedef>`, `PIC L DEPENDING`, report-entry `NumericEdited`,
/// relaxed missing subscripts, `__INVALID_RESERVED_TARGET`, copybook `>>TURN` refmod, and empty handlers.
///
/// # Errors
///
/// Returns [`CoblangError`] if warning policy configuration, preprocessing, parsing, or invariant verification fails.
fn lower_hir_table_arith_typedef_and_copy_refmod() -> Result<()> {
    let mut no_rm_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    no_rm_cfg.constant_folding = ConstantFoldingMode::Enabled;
    no_rm_cfg.dead_code_policy = coblang_diag::DeadCodePolicy::RetainUnreachable;
    no_rm_cfg.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
    no_rm_cfg
        .custom_registers
        .insert(String::from("CURRENT-DATE"));

    let mut werr_pol = WarningPolicy::new();
    werr_pol.apply_cli_flag("-Werror=ignored-error")?;

    let resolver_empty = InMemoryCopybookResolver::new();
    let _ignored = run_sema_with_resolver(
        "dead_no_rm.cob",
        SourceFormat::Free,
        DEAD_AND_TABLE_ARITH_SRC,
        &no_rm_cfg,
        WarningPolicy::new(),
        &resolver_empty,
    )?;
    let mut std_gnu = DialectConfig::for_dialect(Dialect::Gnu);
    std_gnu.constant_folding = ConstantFoldingMode::Enabled;
    std_gnu
        .custom_registers
        .insert(String::from("CURRENT-DATE"));
    let _ignored = run_sema_with_resolver(
        "dead_werr.cob",
        SourceFormat::Free,
        DEAD_AND_TABLE_ARITH_SRC,
        &std_gnu,
        werr_pol,
        &resolver_empty,
    )?;
    let _ignored = run_sema_with_resolver(
        "dead_normal.cob",
        SourceFormat::Free,
        DEAD_AND_TABLE_ARITH_SRC,
        &std_gnu,
        WarningPolicy::new(),
        &resolver_empty,
    )?;

    let mut notrace_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    notrace_cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::SetNotrace,
        FeatureDisposition::Ok,
    );
    let mut copy_res = InMemoryCopybookResolver::new();
    copy_res.insert(
        None,
        "TURNCPY",
        "TURNCPY.cpy",
        ">>TURN REF-MOD-ZERO-LENGTH CHECKING OFF\n01 CPY-DUMMY PIC X.\n",
    );
    let _ignored = run_sema_with_resolver(
        "empty_se.cob",
        SourceFormat::Free,
        EMPTY_SE_AND_RPT_SRC,
        &notrace_cfg,
        WarningPolicy::new(),
        &copy_res,
    )?;
    Ok(())
}

/// Micro Focus `ENTRY FOR GO TO` / `GO TO ENTRY` flattening fixture across nested control blocks.
const GOTO_ENTRY_SRC: &str = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PGOTOENT.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-A PIC 9(4) VALUE 1.
PROCEDURE DIVISION.
    PERFORM 2 TIMES
        MOVE 1 TO WS-A
    END-PERFORM.
    PERFORM 2 TIMES
        IF WS-A = 1
            EXIT PERFORM
        ELSE
            IF WS-A = 2
                EXIT PERFORM CYCLE
            END-IF
        END-IF
        ENTRY FOR GO TO E-LOOP
        MOVE 3 TO WS-A
    END-PERFORM.
    PERFORM 2 TIMES
        IF WS-A = 9
            ENTRY FOR GO TO E-IF-THEN
        END-IF
    END-PERFORM.
    PERFORM 2 TIMES
        IF WS-A = 9
            CONTINUE
        ELSE
            ENTRY FOR GO TO E-IF-ELSE
        END-IF
    END-PERFORM.
    PERFORM 2 TIMES
        EVALUATE WS-A
            WHEN 1
                ENTRY FOR GO TO E-EV-WHEN
        END-EVALUATE
    END-PERFORM.
    PERFORM 2 TIMES
        EVALUATE WS-A
            WHEN 1
                CONTINUE
            WHEN OTHER
                ENTRY FOR GO TO E-EV-OTHER
        END-EVALUATE
    END-PERFORM.
    MOVE 1 TO WS-A ENTRY FOR GO TO E1 MOVE 2 TO WS-A ENTRY FOR GO TO E2.
    ENTRY FOR GO TO E3.
P-PLAIN.
    GO TO ENTRY E1 E2 DEPENDING ON WS-A.
    GO TO ENTRY NO-SUCH-ENTRY.
    GOBACK.
";

/// Covers `m09a_verbs` `STOP` obsolete dialect labels/dispositions, unsigned 5-digit `COMP`
/// `EXHIBIT`, `ENTRY FOR GO TO` / `GO TO ENTRY` flattening, and `VALIDATE` `OCCURS` subtrees.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn m09a_verbs_stop_goto_entry_and_validate() -> Result<()> {
    let stop_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PSTOP.
DATA DIVISION.
WORKING-STORAGE SECTION.
78 C-MSG VALUE 'BYE'.
01 WS-MSG PIC X(4) VALUE 'STOP'.
01 WS-U5  PIC 9(5) COMP VALUE 12.
PROCEDURE DIVISION.
    EXHIBIT NAMED WS-U5.
    STOP WS-MSG.
    STOP C-MSG.
    GOBACK.
";
    for dial in [
        Dialect::Cobol85,
        Dialect::Cobol2002,
        Dialect::Cobol2014,
        Dialect::Cobol2023,
        Dialect::Gnu,
    ] {
        let cfg = DialectConfig::for_dialect(dial);
        let _ignored = run_free("stop_dial.cob", stop_src, &cfg)?;
    }
    for disp in [FeatureDisposition::Warning, FeatureDisposition::Ok] {
        let mut cfg = DialectConfig::for_dialect(Dialect::Gnu);
        cfg.feature_rules
            .insert(coblang_diag::FeatureRuleKey::StopIdentifier, disp);
        cfg.feature_rules
            .insert(coblang_diag::FeatureRuleKey::StopLiteral, disp);
        let _ignored = run_free("stop_disp.cob", stop_src, &cfg)?;
    }

    let mf_cfg = DialectConfig::for_dialect(Dialect::MicroFocus);
    let _ignored = run_free("goto_ent.cob", GOTO_ENTRY_SRC, &mf_cfg)?;

    let iso_cfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    let validate_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PVAL.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 ST-TBL.
   05 ST-ARR PIC X OCCURS 2.
01 BAD-ST PIC X.
   88 ST-88 VALUE '1'.
01 VAL-GRP.
   05 V-EL PIC 9(2) OCCURS 2
      INVALID WHEN V-EL(1) = 99
      VALIDATE-STATUS IS ST-ARR
      VALIDATE-STATUS IS ST-88.
PROCEDURE DIVISION.
    VALIDATE VAL-GRP.
    GOBACK.
";
    let _ignored = run_free("validate_occ.cob", validate_src, &iso_cfg)?;
    Ok(())
}

/// Covers `m10_strings` `ACCEPT FROM ENVIRONMENT` / `ARGUMENT-VALUE(idx)` and `INSPECT` diagnostics.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn m10_strings_accept_env_arg_and_inspect() -> Result<()> {
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PM10GAP.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-X   PIC X(10) VALUE 'AABBCCDD'.
01 WS-NUM PIC 9(4) VALUE 10.
PROCEDURE DIVISION.
    ACCEPT WS-X FROM ENVIRONMENT 'PATH'.
    ACCEPT WS-NUM FROM ENVIRONMENT 'PORT'.
    ACCEPT OMITTED FROM ENVIRONMENT 'HOME'.
    ACCEPT WS-X FROM ENVIRONMENT 'USER'
        ON EXCEPTION DISPLAY 'EX'
    END-ACCEPT.
    ACCEPT WS-X FROM ARGUMENT-VALUE(1).
    ACCEPT WS-NUM FROM ARGUMENT-VALUE(2).
    ACCEPT OMITTED FROM COMMAND-LINE(1).
    ACCEPT WS-X FROM ARGUMENT-VALUE(3)
        ON EXCEPTION DISPLAY 'EX'
    END-ACCEPT.
    INSPECT 'ABC' TALLYING WS-NUM FOR ALL 'A'.
    INSPECT FUNCTION LOWER-CASE(WS-X) TALLYING WS-NUM FOR ALL 'a'.
    INSPECT +WS-NUM TALLYING WS-NUM FOR ALL '0'.
    INSPECT SPACES TALLYING WS-NUM FOR ALL ' '.
    INSPECT 'ABC' REPLACING ALL 'A' BY 'B'.
    INSPECT 'ABC' CONVERTING 'A' TO 'B'.
    INSPECT UNDECL-TGT REPLACING ALL 'A' BY 'B'.
    INSPECT UNDECL-TGT CONVERTING 'A' TO 'B'.
    INSPECT WS-X TALLYING WS-X FOR ALL 'A'.
    INSPECT WS-X TALLYING UNDECL-CNT FOR CHARACTERS.
    INSPECT WS-X REPLACING ALL 'AB' BY 'CDE'.
    INSPECT WS-X TALLYING WS-NUM FOR ALL 123.
    INSPECT WS-X TALLYING WS-NUM FOR ALL 12.34.
    INSPECT WS-X TALLYING WS-NUM FOR ALL 1.5E2.
    GOBACK.
";
    let sink = run_free("m10_gap.cob", src, &dcfg)?;
    ensure_true(sink.has_errors(), "expected m10_strings diagnostics")
}

/// Covers `m11_pointers` `REPOSITORY. PROGRAM` prototype calls/entries, `ALLOCATE` strict vs linkage,
/// and `CALL X"91"` arity errors/warnings.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn m11_pointers_repo_proto_allocate_and_x91() -> Result<()> {
    let mut warn_proto_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    warn_proto_cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::ProgramPrototypes,
        FeatureDisposition::Warning,
    );

    let repo_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. EXT-PROTO IS PROTOTYPE.
PROCEDURE DIVISION.
END PROGRAM EXT-PROTO.

IDENTIFICATION DIVISION.
PROGRAM-ID. SHADOW-PROTO IS PROTOTYPE.
PROCEDURE DIVISION.
END PROGRAM SHADOW-PROTO.

IDENTIFICATION DIVISION.
PROGRAM-ID. PM11.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
    PROGRAM EXT-PROTO
    PROGRAM SHADOW-PROTO.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F1 ASSIGN 'f1.dat'.
DATA DIVISION.
FILE SECTION.
FD F1.
01 F1-REC PIC X(8).
WORKING-STORAGE SECTION.
01 SHADOW-PROTO PIC X(8) VALUE 'SHAD'.
01 PPTR USAGE PROGRAM-POINTER.
01 GRP.
   05 SUB-CALLEE PIC X(8) VALUE 'SUB'.
   05 ARR-CALLEE PIC X(8) OCCURS 2.
01 RES-B PIC X COMP-X.
01 FUN-B PIC X COMP-X.
LINKAGE SECTION.
01 LNK-BUF PIC X(16).
PROCEDURE DIVISION.
    CALL EXT-PROTO.
    SET PPTR TO ENTRY EXT-PROTO.
    SET PPTR TO ENTRY SUB-CALLEE.
    SET PPTR TO ENTRY SHADOW-PROTO.
    SET PPTR TO ENTRY ADDRESS OF SHADOW-PROTO.
    SET PPTR TO ENTRY SUB-CALLEE OF GRP.
    SET PPTR TO ENTRY ARR-CALLEE(1).
    SET PPTR TO ENTRY SHADOW-PROTO(1:2).
    CALL ADDRESS OF SHADOW-PROTO.
    CALL SUB-CALLEE OF GRP.
    CALL ARR-CALLEE(1).
    CALL SHADOW-PROTO(1:2).
    CALL UNDECL-PROG.
    ALLOCATE LNK-BUF.
    CALL X'91' USING RES-B.
    CALL X'91' USING RES-B FUN-B F1.
    CALL X'91' USING RES-B FUN-B F1 RES-B.
    GOBACK.
END PROGRAM PM11.
";
    let s_warn = run_free("m11_warn.cob", repo_src, &warn_proto_cfg)?;
    ensure_true(s_warn.has_errors(), "expected m11 call/x91 errors")?;

    let ok_proto_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    let _ignored = run_free("m11_ok.cob", repo_src, &ok_proto_cfg)?;

    let strict_iso = DialectConfig::for_dialect(Dialect::Cobol2023);
    let strict_alloc_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PALLOC-STRICT.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-PLAIN PIC X(8).
PROCEDURE DIVISION.
    ALLOCATE WS-PLAIN.
    GOBACK.
";
    let s_iso = run_free("m11_strict_alloc.cob", strict_alloc_src, &strict_iso)?;
    ensure_true(s_iso.has_errors(), "expected strict ALLOCATE BASED error")
}

/// Covers `m13_exceptions` `DEBUG-ITEM` disabled, `USE FOR DEBUGGING` dialects, `Cobol2023`
///
/// `LAST EXCEPTION` observers, `ArithEcDialectMode::GnuOsVs`, `-ftraceall` `DivideRemainder`/`Call`,
/// `-fdump` scope filters, and `-fmemory-check-pointer`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn m13_exceptions_debug_dialects_osvs_trace_and_fdump() -> Result<()> {
    let mut nodbg_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    nodbg_cfg
        .disabled_registers
        .insert(String::from("DEBUG-ITEM"));
    let _ignored = run_free(
        "no_dbg_reg.cob",
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. PNODBG.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 DEBUG-ITEM CONSTANT IS GLOBAL AS 7.\nPROCEDURE DIVISION.\n    GOBACK.\nIDENTIFICATION DIVISION.\nPROGRAM-ID. PNODBG-CHILD.\nPROCEDURE DIVISION.\n    GOBACK.\nEND PROGRAM PNODBG-CHILD.\nEND PROGRAM PNODBG.\n",
        &nodbg_cfg,
    )?;
    let _ignored = run_free(
        "use_dbg_no_mode.cob",
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. PDBGNO.\nPROCEDURE DIVISION.\nDECLARATIVES.\nD1 SECTION.\n    USE FOR DEBUGGING ON ALL PROCEDURES.\nD1-P.\n    CONTINUE.\nEND DECLARATIVES.\nM1 SECTION.\nP1.\n    GOBACK.\n",
        &nodbg_cfg,
    )?;

    let c85_cfg = DialectConfig::for_dialect(Dialect::Cobol85);
    let _ignored = run_free(
        "c85_plain.cob",
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. PC85.\nENVIRONMENT DIVISION.\nCONFIGURATION SECTION.\nSOURCE-COMPUTER. X WITH DEBUGGING MODE.\nPROCEDURE DIVISION.\n    STOP RUN.\n",
        &c85_cfg,
    )?;

    let use_dbg_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PUSEDBG.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SOURCE-COMPUTER. IBM-370 WITH DEBUGGING MODE.
PROCEDURE DIVISION.
DECLARATIVES.
D1 SECTION.
    USE FOR DEBUGGING ON ALL PROCEDURES.
D1-P.
    CONTINUE.
END DECLARATIVES.
MAIN-SEC SECTION.
P1.
    PERFORM D1-P.
    GOBACK.
";
    for dial in [
        Dialect::Cobol2002,
        Dialect::Cobol2014,
        Dialect::Acu,
        Dialect::Ibm,
        Dialect::Bs2000,
        Dialect::XOpen,
    ] {
        let cfg = DialectConfig::for_dialect(dial);
        let _ignored = run_free("use_dbg_dial.cob", use_dbg_src, &cfg)?;
    }
    let mut acu_strict = DialectConfig::for_dialect(Dialect::Acu);
    acu_strict.relaxed_syntax = RelaxedSyntaxMode::Strict;
    let _ignored = run_free("use_dbg_acu_strict.cob", use_dbg_src, &acu_strict)?;

    for disp in [FeatureDisposition::Archaic, FeatureDisposition::Warning] {
        let mut cfg = DialectConfig::for_dialect(Dialect::Gnu);
        cfg.feature_rules
            .insert(coblang_diag::FeatureRuleKey::UseForDebugging, disp);
        let _ignored = run_free("use_dbg_disp.cob", use_dbg_src, &cfg)?;
    }

    let decl_out_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PDECLOUT.
PROCEDURE DIVISION.
DECLARATIVES.
D1 SECTION.
    USE AFTER STANDARD EXCEPTION PROCEDURE ON INPUT.
D1-P.
    PERFORM P-OUT.
END DECLARATIVES.
MAIN-SEC SECTION.
P-OUT.
    GOBACK.
";
    let mut decl_ok = DialectConfig::for_dialect(Dialect::Gnu);
    decl_ok.feature_rules.insert(
        coblang_diag::FeatureRuleKey::ReferenceOutOfDeclaratives,
        FeatureDisposition::Ok,
    );
    let _ignored = run_free("decl_ok.cob", decl_out_src, &decl_ok)?;

    let mut decl_wno = DialectConfig::for_dialect(Dialect::Gnu);
    decl_wno.feature_rules.insert(
        coblang_diag::FeatureRuleKey::ReferenceOutOfDeclaratives,
        FeatureDisposition::Warning,
    );
    decl_wno.driver_flags.set(
        coblang_diag::DriverDialectFlag::SuppressDialectWarnings,
        true,
    );
    let _ignored = run_free("decl_wno.cob", decl_out_src, &decl_wno)?;

    m13_iso_observers_osvs_trace_and_dump()?;
    Ok(())
}

/// Exercises `Cobol2023` `*_observes_last_exception` branches, `GnuOsVs` arithmetic EC hoisting,
/// `-ftraceall`, `-fdump-ws`, and `-fmemory-check-pointer`.
///
/// # Errors
///
/// Returns [`CoblangError`] if preprocessing, parsing, or invariant verification fails.
fn m13_iso_observers_osvs_trace_and_dump() -> Result<()> {
    let mut iso_cfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    iso_cfg.enable_gcobol_flavor();
    let iso_dbg_not = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PISODBG.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SOURCE-COMPUTER. X WITH DEBUGGING MODE.
PROCEDURE DIVISION.
    IF NOT (DEBUG-CONTENTS = SPACES)
        CONTINUE
    END-IF.
    GOBACK.
";
    let _ignored = run_free("iso_dbg_not.cob", iso_dbg_not, &iso_cfg)?;

    let obs_cases = [
        "COMPUTE WS-A = FUNCTION LENGTH(FUNCTION EXCEPTION-STATUS) + 1.",
        "COMPUTE WS-A = 1 + FUNCTION LENGTH(FUNCTION EXCEPTION-STATUS).",
        "IF FUNCTION EXCEPTION-STATUS = SPACES CONTINUE END-IF.",
        "IF WS-A = 1 AND FUNCTION EXCEPTION-STATUS = SPACES CONTINUE END-IF.",
        "IF FUNCTION EXCEPTION-STATUS = SPACES AND WS-A = 1 CONTINUE END-IF.",
        "IF WS-X = 'A' OR FUNCTION EXCEPTION-STATUS CONTINUE END-IF.",
        "IF WS-X = FUNCTION EXCEPTION-STATUS OR 'A' CONTINUE END-IF.",
        "EVALUATE FUNCTION EXCEPTION-STATUS WHEN SPACES CONTINUE END-EVALUATE.",
        "EVALUATE WS-A WHEN 1 DISPLAY FUNCTION EXCEPTION-STATUS END-EVALUATE.",
        "PERFORM VARYING WS-A FROM FUNCTION LENGTH(FUNCTION EXCEPTION-STATUS) BY 1 UNTIL WS-A > 2 CONTINUE END-PERFORM.",
        "PERFORM VARYING WS-A FROM 1 BY FUNCTION LENGTH(FUNCTION EXCEPTION-STATUS) UNTIL WS-A > 2 CONTINUE END-PERFORM.",
        "IF EXCEPTION-OBJECT = NULL CONTINUE END-IF.",
    ];
    for (idx, stmt_line) in obs_cases.iter().enumerate() {
        let src = format!(
            "IDENTIFICATION DIVISION.\nPROGRAM-ID. POBS{idx}.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 WS-A PIC 9(4) VALUE 1.\n01 WS-X PIC X(32).\nPROCEDURE DIVISION.\n    {stmt_line}\n    GOBACK.\n"
        );
        let _ignored = run_free("iso_obs.cob", &src, &iso_cfg)?;
    }

    let mut osvs_ec = DialectConfig::for_dialect(Dialect::Gnu);
    osvs_ec.feature_rules.insert(
        coblang_diag::FeatureRuleKey::ArithmeticOsvs,
        FeatureDisposition::Ok,
    );
    let osvs_src = "
>>TURN EC-ALL CHECKING ON
IDENTIFICATION DIVISION.
PROGRAM-ID. POSVSEC.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-A PIC 9(4) VALUE 10.
01 WS-B PIC 9(4) VALUE 2.
PROCEDURE DIVISION.
    IF WS-A / WS-B > 1
        CONTINUE
    END-IF.
    GOBACK.
";
    let _ignored = run_free("osvs_ec.cob", osvs_src, &osvs_ec)?;

    let mut trace_dump_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    trace_dump_cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::Traceall,
        FeatureDisposition::Ok,
    );
    trace_dump_cfg
        .dump_divisions_mask
        .enable_scope(coblang_diag::DumpDivisionScope::WorkingStorage);
    trace_dump_cfg.memory_check_policy = coblang_diag::MemoryCheckPolicy::PointerOnly;
    let trace_dump_src = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PTRACEDMP.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-A PIC 9(4) VALUE 10.
01 WS-B PIC 9(4) VALUE 3.
01 WS-C PIC 9(4) VALUE 0.
01 WS-R PIC 9(4) VALUE 0.
LOCAL-STORAGE SECTION.
01 LS-IGNORED PIC X(4) VALUE 'LOCL'.
PROCEDURE DIVISION.
P-MAIN.
    PERFORM P-SUB WITH TEST AFTER UNTIL WS-A = 10.
    SET WS-A TO 5.
    DIVIDE WS-A BY WS-B GIVING WS-C REMAINDER WS-R.
    CALL 'SUB'.
    GOBACK.
P-SUB.
    DIVIDE WS-A BY WS-B GIVING WS-C REMAINDER WS-R.
    CALL 'SUB'.
";
    let _ignored = run_free("trace_dump.cob", trace_dump_src, &trace_dump_cfg)?;
    Ok(())
}

/// `m14_fileio` `DISK FROM`, `VALUE OF`, `PASSWORD`, `RECORDING MODE`, and `CODE-SET FOR` fixture.
const FILEIO_ASSIGN_CODESET_SRC: &str = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PM14A.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
    ALPHABET MY-EBCDIC IS EBCDIC.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-DISK-DEF ASSIGN TO DISK FROM WS-FNAME.
    SELECT F-DISK-SYN ASSIGN TO DISK FROM IMPLICIT-VAR.
    SELECT F-DYN-IMPL ASSIGN TO DYNAMIC IMPLICIT-VAR.
    SELECT F-DISK-UND ASSIGN TO DISK FROM NO-SUCH-FNAME.
    SELECT F-CONST    ASSIGN TO CONST-PATH.
    SELECT F-VAR-RULE ASSIGN TO WS-FNAME
        LOCK MODE IS MANUAL WITH MASS-UPDATE WITH BULK-ADDITION
        PASSWORD IS WS-PW
        FILE-LIMIT IS 1 THRU 10
        TRACK-AREA IS 1
        TRACK-LIMIT IS 1
        COLLATING SEQUENCE OF NATIONAL IS NATIVE.
    SELECT F-EXT      ASSIGN 'ext.dat'
        PASSWORD IS WS-PW
        PASSWORD IS WS-EXT-PW
        PASSWORD IS NO-SUCH-PW.
    SELECT F-REC-ERR  ASSIGN 'idx.dat'
        ORGANIZATION IS INDEXED
        RECORD KEY IS IDX-K.
    SELECT F-NO-FD-IDX ASSIGN 'nofd.idx'
        ORGANIZATION IS INDEXED
        RECORD KEY IS NOFD-K.
    SELECT F-NO-FD-SEQ ASSIGN 'nofd.seq'
        ORGANIZATION IS SEQUENTIAL
        RECORD DELIMITER IS BINARY-SEQUENTIAL.
I-O-CONTROL.
    MULTIPLE FILE TAPE CONTAINS F-CONST.
    APPLY WRITE-ONLY ON F-CONST.
DATA DIVISION.
FILE SECTION.
FD F-DISK-DEF
   VALUE OF FILE-ID IS VO-IMPL
   VALUE OF LABEL-ID IS 'LIT'.
01 REC-DISK-DEF PIC X(10).
FD F-DISK-SYN.
01 REC-DISK-SYN PIC X(10).
FD F-DYN-IMPL.
01 REC-DYN-IMPL PIC X(10).
FD F-DISK-UND.
01 REC-DISK-UND PIC X(10).
FD F-CONST
   CODE-SET IS MY-EBCDIC FOR REC-C1 WS-FNAME C1-SUB1 C1-SUB2 C2-SUB1 NO-SUCH-ITEM.
01 REC-C1.
   05 C1-GRP.
      10 C1-SUB1 PIC X(4).
      10 C1-SUB2 PIC X(4).
01 REC-C2.
   05 C2-SUB1 PIC X(4).
FD F-VAR-RULE.
01 REC-VAR-RULE PIC X(10).
FD F-EXT IS EXTERNAL.
01 REC-EXT PIC X(10).
FD F-REC-ERR
   RECORDING MODE IS U.
01 REC-IDX.
   05 IDX-K PIC X(4).
WORKING-STORAGE SECTION.
78 CONST-PATH VALUE 'const.dat'.
01 WS-FNAME PIC X(20) VALUE 'dyn.dat'.
01 WS-PW    PIC X(8) VALUE 'SECRET'.
01 WS-EXT-PW PIC X(8) IS EXTERNAL.
01 WS-K     PIC X(4).
01 WS-INTO  PIC X(10).
PROCEDURE DIVISION.
    READ NO-SUCH-FILE KEY IS WS-K INTO WS-INTO.
    READ NO-SUCH-FILE.
    GOBACK.
";

/// `m14_fileio` `RECORD DELIMITER`, split keys, and per-key `COLLATING SEQUENCE` fixture.
const FILEIO_DELIMS_AND_COLL_SRC: &str = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PM14B.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
    ALPHABET ALPHA-CUSTOM IS 'Z' THRU 'A'.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-LS-OK   ASSIGN WS-V RECORD DELIMITER IS LINE-SEQUENTIAL ORGANIZATION SEQUENTIAL.
    SELECT F-LS-PRE  ASSIGN 'a' RECORD DELIMITER IS LINE-SEQUENTIAL ORGANIZATION INDEXED RECORD KEY IS K-PRE.
    SELECT F-LS-POST ASSIGN 'b' ORGANIZATION INDEXED RECORD DELIMITER IS LINE-SEQUENTIAL RECORD KEY IS K-POST.
    SELECT F-BS-OK   ASSIGN 'c' ORGANIZATION SEQUENTIAL RECORD DELIMITER IS BINARY-SEQUENTIAL.
    SELECT F-BS-ERR  ASSIGN 'd' ORGANIZATION INDEXED RECORD DELIMITER IS BINARY-SEQUENTIAL RECORD KEY IS K-BS.
    SELECT F-S1-OK   ASSIGN 'e' ORGANIZATION SEQUENTIAL RECORD DELIMITER IS STANDARD-1.
    SELECT F-S1-ERR  ASSIGN 'f' ORGANIZATION INDEXED RECORD DELIMITER IS STANDARD-1 RECORD KEY IS K-S1.
    SELECT F-CU-OK   ASSIGN 'g' ORGANIZATION SEQUENTIAL RECORD DELIMITER IS 'CUSTOM'.
    SELECT F-CU-IDX  ASSIGN 'h' ORGANIZATION INDEXED RECORD DELIMITER IS 'CUSTOM' RECORD KEY IS K-CU.
    SELECT F-DYN-ON-FILE ASSIGN TO DYNAMIC F-BS-OK.
    SELECT F-FIT     ASSIGN 'fit.idx' ORGANIZATION IS INDEXED RECORD KEY IS K-FIT.
    SELECT F-COLL    ASSIGN 'coll.idx'
        ORGANIZATION IS INDEXED
        RECORD KEY IS SPLIT-PRIM = K-ALPHA K-ASCII
        ALTERNATE RECORD KEY IS K-ALPHA
        ALTERNATE RECORD KEY IS K-EBCDIC
        ALTERNATE RECORD KEY IS K-ASCII
        ALTERNATE RECORD KEY IS K-UNK
        ALTERNATE RECORD KEY IS K-NUM
        ALTERNATE RECORD KEY IS K-NUM2
        ALTERNATE RECORD KEY IS SPLIT-GOOD = K-ALPHA K-EBCDIC
        COLLATING SEQUENCE IS EBCDIC
        COLLATING SEQUENCE OF K-ALPHA IS ALPHA-CUSTOM
        COLLATING SEQUENCE OF K-EBCDIC IS EBCDIC
        COLLATING SEQUENCE OF K-ASCII IS ASCII
        COLLATING SEQUENCE OF K-UNK IS NO-SUCH-ALPHA
        COLLATING SEQUENCE OF K-NUM IS EBCDIC
        COLLATING SEQUENCE OF SPLIT-PRIM IS EBCDIC
        COLLATING SEQUENCE OF SPLIT-GOOD IS EBCDIC
        COLLATING SEQUENCE OF NO-SUCH-KEY IS EBCDIC.
    SELECT F-BAD-KEYS ASSIGN 'badk.idx'
        ORGANIZATION IS INDEXED
        RECORD KEY IS SPLIT-BAD-P = REC-LS-OK
        ALTERNATE RECORD KEY IS SPLIT-BAD-A = REC-LS-OK.
DATA DIVISION.
FILE SECTION.
FD F-LS-OK LABEL RECORDS ARE STANDARD DATA RECORDS ARE REC-LS-OK.
01 REC-LS-OK PIC X(10).
FD F-LS-PRE.
01 REC-LS-PRE. 05 K-PRE PIC X(4).
FD F-LS-POST.
01 REC-LS-POST. 05 K-POST PIC X(4).
FD F-BS-OK.
01 REC-BS-OK PIC X(10).
FD F-BS-ERR.
01 REC-BS-ERR. 05 K-BS PIC X(4).
FD F-S1-OK.
01 REC-S1-OK PIC X(10).
FD F-S1-ERR.
01 REC-S1-ERR. 05 K-S1 PIC X(4).
FD F-CU-OK.
01 REC-CU-OK PIC X(10).
FD F-CU-IDX.
01 REC-CU-IDX. 05 K-CU PIC X(4).
FD F-FIT RECORD IS VARYING IN SIZE FROM 10 TO 30 CHARACTERS.
01 REC-FIT. 05 K-FIT PIC X(4).
FD F-COLL RECORD IS VARYING IN SIZE FROM 2 TO 30 CHARACTERS.
01 REC-COLL.
   05 K-ALPHA  PIC X(4).
   05 K-EBCDIC PIC X(4).
   05 K-ASCII  PIC X(4).
   05 K-UNK    PIC X(4).
   05 K-NUM    PIC 9(4).
   05 K-NUM2   PIC 9(4).
FD F-BAD-KEYS.
01 REC-BAD-KEYS PIC X(10).
WORKING-STORAGE SECTION.
01 WS-V PIC X(8) VALUE 'v.dat'.
PROCEDURE DIVISION.
    GOBACK.
";

/// Covers `m14_fileio` `DISK FROM`, `VALUE OF`, `PASSWORD`, `RECORDING MODE`, `RECORD DELIMITER`,
/// `CODE-SET FOR`, `KEY COLLATING SEQUENCE`, split key diagnostics, and `READ` undeclared file.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn m14_fileio_assign_delims_codeset_and_collation() -> Result<()> {
    let mut mf_fmt_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    mf_fmt_cfg.assign_clause = AssignClauseDefault::Dynamic;
    mf_fmt_cfg.default_file_colseq = DefaultColSeqMode::Ebcdic;
    mf_fmt_cfg.file_format_profile = coblang_diag::FileFormatProfile::MicroFocus;
    mf_fmt_cfg.driver_flags.set(
        coblang_diag::DriverDialectFlag::ExplicitWarnUnsupported,
        true,
    );
    mf_fmt_cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::AssignVariable,
        FeatureDisposition::Ok,
    );
    mf_fmt_cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::RecordDelimWithFixedRecs,
        FeatureDisposition::Warning,
    );

    let _ignored = run_free("m14_a.cob", FILEIO_ASSIGN_CODESET_SRC, &mf_fmt_cfg)?;
    let mut callfh_cfg = mf_fmt_cfg.clone();
    callfh_cfg
        .driver_flags
        .set(coblang_diag::DriverDialectFlag::HasCallfh, true);
    let _ignored = run_free("m14_a_fh.cob", FILEIO_ASSIGN_CODESET_SRC, &callfh_cfg)?;

    m14_fileio_delimiters_collations_and_missing_headers()?;
    Ok(())
}

/// Covers remaining `m14_fileio` `RECORD DELIMITER` combinations, `GcIsam` format, `assign-variable`
/// error disposition, `Cobol2014` `LABEL/DATA RECORDS`, split keys, and `KEY COLLATING SEQUENCE`.
///
/// # Errors
///
/// Returns [`CoblangError`] if preprocessing, parsing, or invariant verification fails.
fn m14_fileio_delimiters_collations_and_missing_headers() -> Result<()> {
    let mut gc_cfg = DialectConfig::for_dialect(Dialect::Cobol2014);
    gc_cfg.assign_clause = AssignClauseDefault::Dynamic;
    gc_cfg.file_format_profile = coblang_diag::FileFormatProfile::GcIsam;
    gc_cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::AssignVariable,
        FeatureDisposition::Error,
    );
    gc_cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::ImplicitAssignDynamicVar,
        FeatureDisposition::Ok,
    );

    let _ignored = run_free("m14_b.cob", FILEIO_DELIMS_AND_COLL_SRC, &gc_cfg)?;

    let no_data_dyn = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PNODATADYN.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT INPUT ASSIGN 'x'.
    SELECT F-DYN ASSIGN TO DYNAMIC DYN-NO-DATA.
DATA DIVISION.
FILE SECTION.
FD .
PROCEDURE DIVISION.
    GOBACK.
";
    let _ignored = run_free("m14_missing.cob", no_data_dyn, &gc_cfg)?;
    Ok(())
}

/// `m8_flow` unreachable verb labels, `PERFORM UNTIL`, `EVALUATE`, and `SET ... FH--FCD` fixture.
const M8_FLOW_GAP_SRC: &str = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PM8GAP.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F1 ASSIGN 'f1.dat'.
DATA DIVISION.
FILE SECTION.
FD F1.
01 F1-REC PIC X(8).
WORKING-STORAGE SECTION.
01 WS-A PIC S9(4) VALUE 1.
   88 C-ONE VALUE 1.
01 WS-PTR USAGE POINTER.
01 WS-TBL.
   05 WS-EL PIC X(2) OCCURS 2 INDEXED BY IDX-1.
PROCEDURE DIVISION.
P-START.
    IF FALSE PERFORM P1 FOREVER END-IF.
    PERFORM UNTIL TRUE
        EXIT PERFORM
    END-PERFORM.
    PERFORM WITH TEST AFTER UNTIL 1 = 1
        CONTINUE
    END-PERFORM.
    EVALUATE TRUE
        WHEN 1 = 1 CONTINUE
        WHEN WS-A = 2 CONTINUE
    END-EVALUATE.
    EVALUATE TRUE
        WHEN 1 = 2 CONTINUE
    END-EVALUATE.
    SET WS-PTR TO ADDRESS OF FH--FCD OF F1.
    SET WS-PTR TO ADDRESS OF FH--KEYDEF.
    SET WS-PTR TO ADDRESS OF FH--FCD OF WS-A.
    SET UNDECL-PTR TO ADDRESS OF FH--FCD.
    SET WS-PTR TO ADDRESS OF FH--FCD(1).
    SET WS-PTR TO ADDRESS OF FH--FCD(1:1).
    SET IDX-1 TO C-ONE.
    SET WS-PTR TO ADDRESS OF C-ONE.
    SET WS-A TO 7.
    SET UNDECL-SW TO OFF.
    SET LAST EXCEPTION TO OFF.
    GO TO P1.
    CONTINUE.
    CONTINUE AFTER 1 SECONDS.
P1. GO TO P2. MOVE 1 TO WS-A.
P2. GO TO P3. COMPUTE WS-A = 1.
P3. GO TO P4. SUBTRACT 1 FROM WS-A.
P4. GO TO P5. MULTIPLY 1 BY WS-A.
P5. GO TO P6. DIVIDE 1 INTO WS-A.
P6. GO TO P7. CALL 'SUB'.
P7. GO TO P8. PERFORM P1.
P8. GO TO P9. IF WS-A = 1 CONTINUE END-IF.
P9. GO TO P10. EVALUATE WS-A WHEN 1 CONTINUE END-EVALUATE.
P10. GO TO P11. SET IDX-1 TO 1.
P11. GO TO P12. GO TO P1.
P12. GOBACK. EXIT PARAGRAPH.
";

/// `m9_tables` `SEARCH ALL` key/non-key diagnostics and nested 2D table `SORT` fixture.
const M9_TABLES_GAP_SRC: &str = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PM9GAP.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-A PIC 9(4) VALUE 1.
   88 C-NONKEY VALUE 1.
01 GRP-A.
   05 DUP-FLD PIC X(2) VALUE 'AA'.
01 GRP-B.
   05 DUP-FLD PIC X(2) VALUE 'BB'.
01 TBL-NOKEY.
   05 NK-EL OCCURS 4 INDEXED BY NK-IDX PIC X(2).
01 TBL-2KEY.
   05 TK-EL OCCURS 4 ASCENDING KEY IS K1 K2 INDEXED BY TK-IDX.
      10 K1 PIC X(2).
         88 K1-RNG VALUE 'AA' THRU 'ZZ'.
      10 K2 PIC X(2).
01 NEST-IDX.
   05 OUTER-I OCCURS 2 INDEXED BY O-IDX.
      10 INNER-I OCCURS 3 ASCENDING KEY IS IK-I INDEXED BY I-IDX.
         15 IK-I PIC X(2).
01 NEST-NOIDX.
   05 OUTER-N OCCURS 2.
      10 INNER-N OCCURS 3 ASCENDING KEY IS IK-N INDEXED BY N-IDX.
         15 IK-N PIC X(2).
PROCEDURE DIVISION.
    SEARCH ALL NK-EL
        WHEN NK-EL(NK-IDX) = 'AA' CONTINUE
    END-SEARCH.
    SEARCH ALL TK-EL
        WHEN K2(TK-IDX) = 'BB' CONTINUE
    END-SEARCH.
    SEARCH ALL TK-EL
        WHEN DUP-FLD OF GRP-B = K1(TK-IDX) CONTINUE
    END-SEARCH.
    SEARCH ALL TK-EL
        WHEN K1-RNG CONTINUE
    END-SEARCH.
    SEARCH ALL TK-EL
        WHEN 1 = WS-A CONTINUE
    END-SEARCH.
    SEARCH ALL TK-EL
        WHEN TRUE CONTINUE
    END-SEARCH.
    SEARCH ALL TK-EL
        WHEN C-NONKEY CONTINUE
    END-SEARCH.
    SEARCH ALL TK-EL
        WHEN TRUE OR WS-A = 1 CONTINUE
    END-SEARCH.
    SEARCH ALL TK-EL
        WHEN WS-A = 1 OR TRUE CONTINUE
    END-SEARCH.
    SEARCH ALL TK-EL
        WHEN TRUE AND TRUE CONTINUE
    END-SEARCH.
    SEARCH ALL TK-EL
        WHEN NOT (1 = WS-A OR 2) CONTINUE
    END-SEARCH.
    SEARCH ALL TK-EL
        WHEN NOT (1 = 2 OR WS-A) CONTINUE
    END-SEARCH.
    SEARCH ALL TK-EL
        WHEN NOT (1 = 2 OR 3) CONTINUE
    END-SEARCH.
    SORT INNER-I.
    SORT INNER-N.
    GOBACK.
";

/// Covers `m8_flow` unreachable verb labels, `PERFORM UNTIL` boolean/const-true `ONCE`, `EVALUATE`
///
/// dead branches, `SET ... TO ADDRESS OF FH--FCD/FH--KEYDEF`, `SET` condition errors, and `m9_tables`
/// `SEARCH ALL` key/non-key diagnostics and 2D unsubscripted `SORT`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn m8_flow_and_m9_tables_gap_closure() -> Result<()> {
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let _ignored = run_free("m8_gap.cob", M8_FLOW_GAP_SRC, &dcfg)?;

    let m8_zero_files = "
IDENTIFICATION DIVISION.
PROGRAM-ID. PM8NOF.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-PTR USAGE POINTER.
PROCEDURE DIVISION.
    SET WS-PTR TO ADDRESS OF FH--FCD.
    GOBACK.
";
    let _ignored = run_free("m8_nof.cob", m8_zero_files, &dcfg)?;

    let s_m9 = run_free("m9_gap.cob", M9_TABLES_GAP_SRC, &dcfg)?;
    ensure_true(s_m9.has_errors(), "expected SEARCH ALL diagnostics")
}

/// Injects synthetic AST edge nodes (`SymbolicConstantDecl`, empty `Sentence`, `ACCEPT OMITTED`,
/// and equal-span subscripted `DISPLAY`) into `prog`.
///
/// # Arguments
///
/// * `prog` - Parsed [`coblang_syntax::ast::ProgramUnit`] to augment.
/// * `interner` - Shared [`SymbolInterner`].
///
/// # Errors
///
/// Returns [`CoblangError`] if symbol interning fails.
fn inject_synthetic_proc_edge_stmts(
    prog: &mut coblang_syntax::ast::ProgramUnit,
    interner: &mut SymbolInterner,
) -> Result<()> {
    use coblang_syntax::ast::{
        AcceptSource, DataRef, DataRefModifier, DisplayAdvancing, EventHandlers, Expr,
        QualifiedName, Sentence, Stmt, SubscriptItem, SymbolicConstantDecl, ValueAtom,
    };

    let sym_bad_const = interner.intern("SYN-BAD-CONST")?;
    let sym_undecl_atom = interner.intern("SYN-UNDECL-ATOM")?;
    let sym_omitted_kw = interner.intern("OMITTED")?;
    let sym_table_elem = interner.intern("WS-EL")?;
    let sym_lit_one = interner.intern("1")?;
    let sp = prog.span;
    prog.environment
        .configuration
        .special_names
        .symbolic_constants
        .push(SymbolicConstantDecl {
            name: sym_bad_const,
            value: ValueAtom::Identifier(sym_undecl_atom),
            span: sp,
        });
    if let Some(p_emp) = prog.procedure.paragraphs.first_mut() {
        p_emp.sentences.insert(
            0,
            Sentence {
                statements: Vec::new(),
                span: sp,
            },
        );
    }
    let omitted_ref = DataRef {
        modifier: DataRefModifier::Plain,
        name: QualifiedName {
            base: sym_omitted_kw,
            qualifiers: Vec::new(),
            span: sp,
        },
        subscripts: Vec::new(),
        refmod: None,
        span: sp,
    };
    let one_expr = Expr::Literal {
        atom: ValueAtom::Integer(sym_lit_one),
        span: sp,
    };
    let sub_dref = DataRef {
        modifier: DataRefModifier::Plain,
        name: QualifiedName {
            base: sym_table_elem,
            qualifiers: Vec::new(),
            span: sp,
        },
        subscripts: vec![SubscriptItem::Expr(one_expr.clone())],
        refmod: None,
        span: sp,
    };
    prog.procedure.initial_sentences.push(Sentence {
        statements: vec![
            Stmt::Accept {
                target: omitted_ref.clone(),
                source: AcceptSource::EnvironmentVar(Box::new(one_expr.clone())),
                screen_ext: None,
                handlers: EventHandlers::default(),
                span: sp,
            },
            Stmt::Accept {
                target: omitted_ref,
                source: AcceptSource::ArgumentAt(Box::new(one_expr)),
                screen_ext: None,
                handlers: EventHandlers::default(),
                span: sp,
            },
            Stmt::Display {
                operands: vec![Expr::Data(sub_dref)],
                upon: None,
                advancing: DisplayAdvancing::AdvanceLine,
                screen_ext: None,
                handlers: EventHandlers::default(),
                span: sp,
            },
        ],
        span: sp,
    });
    Ok(())
}

/// Covers synthetic AST edge paths unreachable from the surface parser: `ACCEPT OMITTED` with
///
/// `EnvironmentVar`/`ArgumentAt`, unresolved `ValueAtom::Identifier` in `SymbolicConstantDecl`,
/// and empty `Sentence` inside `split_sentences_at_entries`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn synthetic_ast_omitted_accept_symconst_and_empty_sentence() -> Result<()> {
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &dcfg,
        debug_policy: DebugLinePolicy::CompileDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 200);
    let base_src = "
>>TURN EC-BOUND-FATAL CHECKING ON
IDENTIFICATION DIVISION.
PROGRAM-ID. PSYNTH11.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-TBL.
   05 WS-EL PIC X OCCURS 2.
PROCEDURE DIVISION.
    ENTRY 'E-SYN'.
P-EMPTY.
    GOBACK.
";
    let unit = preprocess_source_file(
        "synth11.cob",
        std::path::Path::new("."),
        base_src,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let mut grp = parse_preprocessed_unit(&unit, &dcfg, &mut interner, &mut sink)?;
    if let Some(coblang_syntax::ast::CompilationUnit::Program(prog)) = grp.units.first_mut() {
        inject_synthetic_proc_edge_stmts(prog, &mut interner)?;
    }
    let _ignored = lower_compilation_group(&grp, &dcfg, &mut interner, &mut sink);
    Ok(())
}
