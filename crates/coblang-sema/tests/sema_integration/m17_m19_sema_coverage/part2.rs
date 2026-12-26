//! Split test slice `part2` for `m17_m19_sema_coverage`.

use super::*;

/// Covers remaining `m19_screen` clauses, `88`/`FILLER`/duplicate screens, `CRT`/`SYSOUT` mixing,
/// MS `(r, c)` coordinates, vendor matrix items, and `SET ATTRIBUTE` / `FeatureDisposition` modes.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn m19_screen_clauses_devices_and_vendor_edges() -> Result<()> {
    for rules in [
        ScreenSectionRules::Gc,
        ScreenSectionRules::Std,
        ScreenSectionRules::Acu,
        ScreenSectionRules::Mf,
        ScreenSectionRules::Rm,
        ScreenSectionRules::Xopen,
    ] {
        for disp in [
            FeatureDisposition::Ok,
            FeatureDisposition::Warning,
            FeatureDisposition::Error,
        ] {
            let mut cfg = DialectConfig::for_dialect(Dialect::Gnu);
            cfg.screen_section_rules = rules;
            cfg.feature_rules
                .insert(coblang_diag::FeatureRuleKey::AcceptDisplayExtensions, disp);
            let (_, sink) = sema_with_cfg(M19_EDGES_A_SRC, &cfg)?;
            assert_ne!(sink.diagnostics(), []);
        }
    }
    let crt_src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. M19-CRT-CON.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
    CONSOLE IS CRT.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 COB-CRT-STATUS CONSTANT AS 1.
01 WS-N PIC 99.
SCREEN SECTION.
01 S-DUMMY LINE 1 COL 1 VALUE "D".
PROCEDURE DIVISION.
    DISPLAY WS-N.
    ACCEPT WS-N.
    STOP RUN.

IDENTIFICATION DIVISION.
PROGRAM-ID. INNER-CRT-CON.
PROCEDURE DIVISION.
    GOBACK.
END PROGRAM INNER-CRT-CON.
END PROGRAM M19-CRT-CON.
"#;
    let mut crt_cfg = DialectConfig::for_dialect(Dialect::Cobol2002);
    crt_cfg.feature_rules.insert(
        coblang_diag::FeatureRuleKey::AcceptDisplayExtensions,
        FeatureDisposition::Warning,
    );
    let (_, crt_sink) = sema_with_cfg(crt_src, &crt_cfg)?;
    assert!(!crt_sink.has_errors());
    Ok(())
}
