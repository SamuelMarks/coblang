//! Unit test slice `part2` for `m14_fileio`.

use super::*;
use std::collections::BTreeMap;

/// Verifies missing `SELECT`, duplicate `FD`, missing `FD`, and `SORT` `SD` semantic diagnostics.
#[test]
fn missing_select_duplicate_fd_and_sort_sd_checks() {
    let src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. T1.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
SELECT F-SEQ ASSIGN "seq.dat" LINE SEQUENTIAL.
SELECT F-SRT ASSIGN "srt.dat".
SELECT F-MISS ASSIGN "miss.dat".
DATA DIVISION.
FILE SECTION.
FD F-UNSEL.
01 R-UNSEL PIC X(4).
SD S-UNSEL.
01 R-SUNSEL PIC X(4).
FD F-SEQ.
01 R-SEQ PIC X(4).
FD F-SEQ.
01 R-SEQ2 PIC X(4).
SD F-SRT.
01 R-SRT PIC X(4).
PROCEDURE DIVISION.
WRITE R-UNSEL.
RELEASE S-UNSEL.
SORT F-SEQ DESCENDING KEY R-SEQ USING F-SRT GIVING F-SRT.
RETURN R-SRT AT END CONTINUE.
RELEASE R-SEQ.
RETURN F-SEQ AT END CONTINUE.
RELEASE R-SUNSEL.
RETURN S-UNSEL AT END CONTINUE.
STOP RUN.
"#;
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let msgs = check_cobol(src, &dcfg, &[]);
    for needle in [
        "'F-UNSEL' is not defined",
        "'F-UNSEL' is not a file name",
        "duplicate file description for FILE F-SEQ",
        "missing file description for FILE F-MISS",
        "must be an SD filename",
        "RELEASE not allowed on this record item",
        "'S-UNSEL' is not a file name",
    ] {
        must(msgs.iter().any(|m| m.contains(needle)));
    }
}

/// Verifies `START`/`DELETE`/`REWRITE`/`OPEN` organization mismatches and `WRITE FILE FROM` diagnostics.
#[test]
fn start_delete_rewrite_open_and_write_file_from_diagnostics() {
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let msgs = check_cobol(T2_SRC, &dcfg, &[]);
    for needle in [
        "ORGANIZATION clause is invalid for file 'F-BAD'",
        "OPEN REVERSED is not implemented",
        "OPEN WITH NO REWIND is not implemented",
        "START not allowed on SEQUENTIAL files",
        "DELETE not allowed on SEQUENTIAL files",
        "DELETE not allowed on LINE SEQUENTIAL files",
        "REWRITE not allowed on LINE SEQUENTIAL files",
        "condition-name not allowed here: 'C-OK'",
        "WRITE subject does not refer to a record name",
        "WRITE requires a record name as subject",
        "WRITE FILE requires a FROM clause",
        "figurative constants not allowed in FROM clause",
        "literal in FROM clause must be alphanumeric",
    ] {
        must(msgs.iter().any(|m| m.contains(needle)));
    }

    let mut relaxed = DialectConfig::for_dialect(Dialect::Gnu);
    relaxed.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
    let rmsgs = check_cobol(T2_SRC, &relaxed, &[]);
    must(
        !rmsgs
            .iter()
            .any(|m| m.contains("figurative constants not allowed in FROM clause")),
    );
}

/// Verifies `RECORD VARYING`, `CODE-SET`, `RELATIVE KEY`, and `FILE STATUS` semantic checks.
#[test]
fn record_bounds_code_set_relative_key_and_status_checks() {
    let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let msgs = check_cobol(T3_SRC, &dcfg, &["-Wadditional", "-Wunfinished"]);
    for needle in [
        "I-O status codes are not numeric",
        "VSAM status ignored",
        "implied limits are equal",
        "RECORD clause invalid",
        "'NO-SUCH' is not an alphabet-name",
        "'EBCDIC' cannot be used here",
        "RELATIVE KEY RK-ALPHA is not numeric",
        "RELATIVE KEY RK-OCC cannot have OCCURS",
        "RELATIVE KEY R4-KEY cannot be in file record",
        "RELATIVE KEY RK-DEC must be integer",
        "RECORD DEPENDING must reference a data-item",
        "RECORD DEPENDING item 'R6-DEP' should be defined",
        "RECORD DEPENDING item 'WS-ALPHA-DEP' must be an unsigned integer",
        "FILE COLLATING SEQUENCE is unfinished",
        "is ignored for non-alphanumeric key 'R6-KEY'",
        "minimal record length 2 can not hold the key item",
        "cannot use RELATIVE KEY clause on INDEXED files",
        "ASSIGN DA-S-EXTF interpreted as 'EXTF'",
        "file size adjusted",
    ] {
        must(msgs.iter().any(|m| m.contains(needle)));
    }

    let mut relaxed = DialectConfig::for_dialect(Dialect::Gnu);
    relaxed.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
    let rmsgs = check_cobol(T3_SRC, &relaxed, &[]);
    must(
        rmsgs
            .iter()
            .any(|m| m.starts_with("warning: RECORD DEPENDING item 'R6-DEP'")),
    );

    for std_d in [
        Dialect::Cobol85,
        Dialect::Cobol2002,
        Dialect::Cobol2014,
        Dialect::Cobol2023,
        Dialect::Ibm,
    ] {
        let sdcfg = DialectConfig::for_dialect(std_d);
        let _ignored = check_cobol(T3_SRC, &sdcfg, &[]);
    }
    let mut mf_err = DialectConfig::for_dialect(Dialect::MicroFocus);
    let _ignored = mf_err.feature_rules.insert(
        coblang_diag::FeatureRuleKey::VsamStatus,
        FeatureDisposition::Error,
    );
    let _ignored = check_cobol(T3_SRC, &mf_err, &[]);
}

/// Exercises Phase-2 file verbs (`OPEN`, `CLOSE`, `READ`, `WRITE`, `REWRITE`, `DELETE`, `START`,
///
/// `UNLOCK`, `SORT`, `MERGE`, `RELEASE`), split keys, `EBCDIC` collation, `GLOBAL` connector
/// remapping, ODO `FILE STATUS` checks, `REPORT` file verb rejection, and `MicroFocus` / `IBM` rules.
#[test]
fn phase2_file_verbs_split_keys_global_remap_and_dialect_rules() {
    let d_gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &d_gnu,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 200);
    let hir_opt = preprocess_source_file(
        "fvv.cob",
        Path::new("fvv.cob"),
        VALID_VERBS_SRC,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )
    .ok()
    .and_then(|pp| parse_preprocessed_unit(&pp, &d_gnu, &mut interner, &mut sink).ok())
    .and_then(|grp| lower_compilation_group(&grp, &d_gnu, &mut interner, &mut sink).ok());
    must(hir_opt.is_some());
    let _ignored = hir_opt.map(|hir| {
        for p0 in &hir.0.programs {
            for fc in &p0.files {
                let refs = collect_connector_referenced_items(fc);
                let mut full_map = BTreeMap::new();
                for &id in &refs {
                    let _ignored = full_map.insert(id, id);
                }
                let _ignored = remap_inherited_file_connector(fc, fc.id, &full_map);
                let _ignored = remap_inherited_file_connector(fc, fc.id, &BTreeMap::new());
            }
        }
    });

    let pos_msgs = check_cobol(
        FULL_M14_MATRIX_SRC,
        &DialectConfig::for_dialect(Dialect::Default),
        &[],
    );
    must(!pos_msgs.iter().any(|m| m.starts_with("error:")));

    for disp in [
        FeatureDisposition::Error,
        FeatureDisposition::Warning,
        FeatureDisposition::Ok,
    ] {
        let mut neg_cfg = DialectConfig::for_dialect(Dialect::Cobol2023);
        let _ignored = neg_cfg
            .feature_rules
            .insert(coblang_diag::FeatureRuleKey::AssignExtDyn, disp);
        let _ignored = neg_cfg
            .feature_rules
            .insert(coblang_diag::FeatureRuleKey::ImplicitAssignDynamicVar, disp);
        let neg_msgs = check_cobol(FULL_M14_NEG_SRC, &neg_cfg, &["-Wall"]);
        must(!neg_msgs.is_empty());
    }

    let d_mf = DialectConfig::for_dialect(Dialect::MicroFocus);
    let mf_msgs = check_cobol(VERB_ERR_SRC, &d_mf, &[]);
    must(mf_msgs.iter().any(|m| m.contains("substituting zero")));
    must(
        mf_msgs
            .iter()
            .any(|m| m.contains("not allowed on REPORT files")),
    );

    for disp in [
        FeatureDisposition::Error,
        FeatureDisposition::Unconformable,
        FeatureDisposition::Warning,
        FeatureDisposition::Archaic,
        FeatureDisposition::Obsolete,
        FeatureDisposition::Ok,
    ] {
        let mut dc = DialectConfig::for_dialect(Dialect::Ibm);
        dc.assign_clause = AssignClauseDefault::External;
        let _ignored = dc
            .feature_rules
            .insert(coblang_diag::FeatureRuleKey::AssignVariable, disp);
        let _ignored = dc
            .feature_rules
            .insert(coblang_diag::FeatureRuleKey::ImplicitAssignDynamicVar, disp);
        let _ignored = check_cobol(ODO_AND_KEYS_SRC, &dc, &["-Wall"]);
    }
    let mut dc_dyn = DialectConfig::for_dialect(Dialect::Gnu);
    dc_dyn.assign_clause = AssignClauseDefault::Dynamic;
    let _ignored = dc_dyn.feature_rules.insert(
        coblang_diag::FeatureRuleKey::AssignVariable,
        FeatureDisposition::Warning,
    );
    let _ignored = dc_dyn.feature_rules.insert(
        coblang_diag::FeatureRuleKey::ImplicitAssignDynamicVar,
        FeatureDisposition::Warning,
    );
    let dyn_msgs = check_cobol(ODO_AND_KEYS_SRC, &dc_dyn, &["-Wall"]);
    must(dyn_msgs.iter().any(|m| m.contains("ASSIGN variable used")));
}

/// Exercises remaining edge branches, zero-width spans, AST `AssignTarget::Device` variants,
/// `-Werror` obsolete promotion, and `SORT-RETURN` constant shadowing.
#[test]
fn m14_remaining_edge_branches_and_ast_device_guards() {
    let zsp = SourceSpan::new(
        FileId::new(1),
        ByteOffset::new(5),
        ByteLength::new(0),
        ExpansionId::ROOT,
    );
    must(end_token_span(zsp).start == ByteOffset::new(5));
    rebase_record_subtree(DataItemId::new(9999), DataItemId::new(0), 0, &mut []);
    must(
        resolve_decl_set_from_slices(FileConnectorId::new(999), &[], &[])
            .on_file
            .is_none(),
    );
    must(
        match_indexed_key_slot_in_slices(FileConnectorId::new(999), DataItemId::new(0), &[], &[])
            == 0,
    );

    let mut d_gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let _ignored = check_cobol(EDGE_BRANCHES_SRC, &d_gnu, &["-Wall"]);
    let _ignored = check_cobol(EDGE_BRANCHES_SRC, &d_gnu, &["-Wall", "-Werror"]);
    d_gnu.assign_clause = AssignClauseDefault::Dynamic;
    let _ignored = check_cobol(EDGE_BRANCHES_SRC, &d_gnu, &["-Wall"]);

    let mut d_mf_strict = DialectConfig::for_dialect(Dialect::MicroFocus);
    d_mf_strict.explicit_relax_syntax = ExplicitSyntaxRelaxation::DefaultStandard;
    let _ignored = check_cobol(EDGE_BRANCHES_SRC, &d_mf_strict, &[]);
    exercise_ast_device_targets();
}
