//! Split test slice `part2` for `m12_m13_sema_coverage`.

use super::*;

/// Covers early-return paths in `allocate_unit_init_call_guard` (no `LINKAGE`/`BASED`, no `CALL`, or no `WORKING-STORAGE` root).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn init_call_guard_early_return_branches_coverage() -> Result<()> {
    let mut cfg = DialectConfig::for_dialect(Dialect::Gnu);
    cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::StackCheck,
        coblang_diag::FeatureDisposition::Ok,
    );
    let src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. NO-PTR-PROG.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 W PIC X.
PROCEDURE DIVISION.
    CALL "X".
END PROGRAM NO-PTR-PROG.

IDENTIFICATION DIVISION.
PROGRAM-ID. NO-CALL-PROG.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 W PIC X.
LINKAGE SECTION.
01 L PIC X.
PROCEDURE DIVISION USING L.
    DISPLAY L.
END PROGRAM NO-CALL-PROG.

IDENTIFICATION DIVISION.
PROGRAM-ID. NO-WS-PROG.
DATA DIVISION.
LINKAGE SECTION.
01 L PIC X.
PROCEDURE DIVISION USING L.
P1.
    IF L = "A" CALL "Y" END-IF.
END PROGRAM NO-WS-PROG.

IDENTIFICATION DIVISION.
PROGRAM-ID. INIT-SENT-CALL.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 W PIC X.
LINKAGE SECTION.
01 L PIC X.
PROCEDURE DIVISION USING L.
    CALL "Z".
END PROGRAM INIT-SENT-CALL.

IDENTIFICATION DIVISION.
PROGRAM-ID. SEC-PARA-CALL.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 W PIC X.
LINKAGE SECTION.
01 L PIC X.
PROCEDURE DIVISION USING L.
S1 SECTION.
P1.
    EVALUATE L
        WHEN "A" CALL "Z"
    END-EVALUATE.
END PROGRAM SEC-PARA-CALL.
"#;
    let (sink, hir) = lower_with_config(src, &cfg)?;
    assert!(!sink.has_errors());
    assert!(hir.is_some());
    Ok(())
}
