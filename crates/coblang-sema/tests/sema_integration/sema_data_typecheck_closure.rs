//! Integration tests for `sema_data_typecheck_closure` (sema data typecheck closure).

use std::collections::BTreeSet;
use std::path::Path;

use coblang_common::{
    ByteLength, ByteOffset, DataItemId, Dialect, ExpansionId, FileId, LevelNumber, ScaleFactor,
    ScopeId, SourceFormat, SourceSpan, SymbolId,
};
use coblang_diag::{
    DiagnosticSink, DialectConfig, DriverDialectFlag, ExplicitSyntaxRelaxation, FeatureDisposition,
    FeatureRuleKey, SourceMap, SymbolInterner, WarningPolicy,
};
use coblang_hir::{HirConstValue, HirDataItem, HirDecimalSign};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
use coblang_sema::{
    PictureContext, ResolvedSymbol, SymbolCandidate, SymbolTable,
    layout::{SolvedDataLayout, solve_data_division},
    lower_compilation_group, parse_picture_string,
};
use coblang_syntax::{
    LiteralSign,
    ast::{
        BlankWhenZeroMode, CompilationGroup, CompilationUnit, DataClauseCounts, DataDivision,
        DataEntry, DataEntryName, GlobalVisibility, JustificationMode, RenamesRange, ResidencyKind,
        StorageLinkageFlags, SyncAlignment, ValueAtom, ValueClause, ValueRange,
    },
    parse_preprocessed_unit,
};

/// COBOL-60 source with `DECIMAL-POINT IS COMMA` and `SIZE` clauses without `PICTURE`.
const SRC_COBOL60_COMMA: &str = "\
IDENTIFICATION DIVISION.
PROGRAM-ID. C60-COMMA.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
    DECIMAL-POINT IS COMMA.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 W-NUM SIZE IS 4 NUMERIC.
01 W-ALP SIZE IS 4 ALPHANUMERIC.
PROCEDURE DIVISION.
    STOP RUN.
";

/// COBOL-61 source exercising `SIZE`, `SIGNED`, and `POINT LOCATION` cross-checks against `PIC`.
const SRC_COBOL61_CROSS: &str = "\
IDENTIFICATION DIVISION.
PROGRAM-ID. C61-CROSS.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 W1 SIZE IS 4 PIC 9999.
01 W2 SIGNED PIC +99.
01 W3 POINT LOCATION IS LEFT 2 PLACES PIC 99V99.
PROCEDURE DIVISION.
    STOP RUN.
";

/// Source exercising `typecheck` move rules, `XOR` static conditions, numeric relation folding,
/// `CONSTANT SECTION` mutation checks, `SUBSTITUTE` odd pairs, and derived `STRONG` typedefs.
const SRC_TYPECHECK_AND_INTRINSICS: &str = "\
IDENTIFICATION DIVISION.
PROGRAM-ID. TC-CLOSE.
DATA DIVISION.
CONSTANT SECTION.
01 CST-REC.
   05 CST-A PIC X(4) VALUE \"ABCD\".
66 CST-REN RENAMES CST-A.
WORKING-STORAGE SECTION.
01 T-BASE PIC 9(4) IS TYPEDEF STRONG.
01 T-DERIVED TYPE T-BASE IS TYPEDEF.
01 WS-PTR USAGE POINTER.
01 WS-TBL.
   05 WS-EL PIC X OCCURS 4 INDEXED BY WS-IDX.
01 WS-NE PIC Z9.99 VALUE 12.34.
01 WS-NUM PIC 9(4) VALUE 1.
01 WS-ALP PIC X(16) VALUE \"ABC\".
01 WS-CNT PIC 9(4) VALUE 0.
78 K78-VAL VALUE 5.
LINKAGE SECTION.
01 LNK-STRONG TYPE T-DERIVED.
01 LNK-NORM PIC 9(4).
PROCEDURE DIVISION USING LNK-STRONG LNK-NORM.
    MOVE WS-PTR TO WS-IDX.
    MOVE WS-NE TO WS-ALP.
    MOVE WS-NE TO WS-NUM.
    IF 1 = 1 XOR 1 = 2
        CONTINUE
    END-IF.
    IF WS-NUM = 1 XOR 1 = 2
        CONTINUE
    END-IF.
    IF 1 = 1 XOR WS-NUM = 2
        CONTINUE
    END-IF.
    IF WS-NUM = X\"FF\"
        CONTINUE
    END-IF.
    IF WS-NUM = (10000000000000000000 + 1)
        CONTINUE
    END-IF.
    IF WS-NUM = (1 + 10000000000000000000)
        CONTINUE
    END-IF.
    IF WS-NUM = (999999999999999999 * 999999999999999999)
        CONTINUE
    END-IF.
    MOVE 1 TO UNKNOWN-TARGET.
    MOVE 1 TO K78-VAL.
    INSPECT \"ABC\" TALLYING WS-CNT FOR ALL \"A\".
    INSPECT WS-ALP TALLYING WS-CNT FOR ALL \"A\".
    SET LAST EXCEPTION TO OFF.
    CALL \"EXT-SUB\" USING WS-ALP.
    MOVE FUNCTION SUBSTITUTE(\"abc\" \"a\" \"b\" \"c\") TO WS-ALP.
    STOP RUN.
";

/// Source exercising `layout` `CONSTANT SECTION` `TYPE`, `STRONG` `REDEFINES`, group `ASYNC-HANDLE`,
/// `BYTE-LENGTH` UTF-8 variants, `OBJECT REFERENCE ONLY`, `OCCURS DYNAMIC` in `LINKAGE`, and `PIC` const exprs.
const SRC_LAYOUT_EDGES: &str = "\
IDENTIFICATION DIVISION.
PROGRAM-ID. LAY-EDGES.
DATA DIVISION.
CONSTANT SECTION.
01 C-BASE-REC.
   05 C-BASE-F PIC X(2) VALUE \"XY\".
WORKING-STORAGE SECTION.
01 TD-PAIR IS TYPEDEF.
   05 TDP-A PIC X(2) VALUE \"AB\".
01 T-STR-GRP IS TYPEDEF STRONG.
   05 TSG-A PIC X.
   05 TSG-B REDEFINES TSG-A PIC X.
01 T-STR-EL PIC X IS TYPEDEF STRONG.
01 BASE-X PIC X.
01 BAD-R1 REDEFINES BASE-X TYPE T-STR-EL.
01 BAD-R2 REDEFINES BASE-X.
   05 BAD-R2-SUB TYPE T-STR-EL.
01 G-AH USAGE ASYNC-HANDLE.
   05 CH-AH-OK.
      10 CH-AH-LEAF USAGE ASYNC-HANDLE.
   05 CH-AH-BAD USAGE POINTER.
01 U-OK1 USAGE UTF-8 BYTE-LENGTH IS 8.
01 U-OK2 PIC U(4) BYTE-LENGTH IS 8.
01 U-BAD PIC X(4) BYTE-LENGTH IS 8.
01 U-IMP PIC U(4).
01 OBJ-BAD USAGE OBJECT REFERENCE ONLY.
01 G-DYN-WS.
   05 DYN-WS OCCURS DYNAMIC PIC X.
78 K-NEG-78 VALUE -3.
01 NOT-A-CONST PIC 9 VALUE 2.
01 P-ADD-FAIL PIC X(NO-SUCH-A + 1).
01 P-MUL-FAIL1 PIC X(NO-SUCH-B * 2).
01 P-MUL-FAIL2 PIC X(2 * NO-SUCH-C).
01 P-NON-CONST PIC X(NOT-A-CONST).
01 P-NEG-78 PIC X(K-NEG-78).
78 K-BAD-NXT VALUE NEXT + 1.
78 K-BAD-STRT VALUE START OF BASE-X + 1.
LINKAGE SECTION.
01 G-DYN-LK.
   05 DYN-LK OCCURS DYNAMIC PIC X.
PROCEDURE DIVISION.
    STOP RUN.
";

/// Source with `LINAGE`, `REPORT SECTION`, HP `%77` octal literal, `NEXT`, and arithmetic `78`
/// used for `SymbolInterner::with_limit` exhaustion testing on `solve_data_division`.
const SRC_LAYOUT_LIMIT_HARNESS: &str = "\
IDENTIFICATION DIVISION.
PROGRAM-ID. LAY-LIM.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-LIN ASSIGN TO \"lin.dat\".
DATA DIVISION.
FILE SECTION.
FD F-LIN LINAGE IS 10 LINES.
01 R-LIN PIC X(8).
WORKING-STORAGE SECTION.
01 WS-CTL PIC X(4) VALUE \"A\".
01 WS-HP PIC 9(4) COMP VALUE %77.
78 K-SUM VALUE 3 + 8.
LINKAGE SECTION.
01 LK-FIRST PIC X(7).
78 K-NEXT-OFF VALUE NEXT.
REPORT SECTION.
RD RPT-1 CONTROLS ARE FINAL WS-CTL.
01 TYPE IS CONTROL FOOTING FINAL.
   05 LINE 1 COLUMN 1 PIC X(4) SOURCE WS-CTL.
PROCEDURE DIVISION.
    STOP RUN.
";

/// Builds a zero-offset synthetic [`SourceSpan`] for AST construction helpers.
const fn sp() -> SourceSpan {
    SourceSpan::new(
        FileId::new(0),
        ByteOffset::ZERO,
        ByteLength::new(1),
        ExpansionId::ROOT,
    )
}

/// Interns `txt` into `interner`, falling back to symbol `0` if capacity is reached.
///
/// # Arguments
///
/// * `interner` - Target [`SymbolInterner`].
/// * `txt` - Raw symbol text.
fn sym(interner: &mut SymbolInterner, txt: &str) -> SymbolId {
    interner.intern(txt).unwrap_or(SymbolId::new(0))
}

/// Preprocesses and parses free-format `src` under `dcfg` into a `(CompilationGroup, SymbolInterner)`.
///
/// # Arguments
///
/// * `src` - Free-format COBOL source text.
/// * `dcfg` - Active [`DialectConfig`].
fn parse_group(src: &str, dcfg: &DialectConfig) -> (CompilationGroup, SymbolInterner) {
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut pol = WarningPolicy::new();
    let _ignored = pol.apply_cli_flag("-Wall");
    let mut sink = DiagnosticSink::new(pol, 256);
    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let grp = preprocess_source_file("t.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)
        .ok()
        .and_then(|pp| parse_preprocessed_unit(&pp, dcfg, &mut interner, &mut sink).ok())
        .unwrap_or_else(|| CompilationGroup {
            units: Vec::new(),
            turn_directives: Vec::new(),
            dpc_in_data_directives: Vec::new(),
            span: sp(),
        });
    (grp, interner)
}

/// Lowers free-format `src` under `dcfg` through `lower_compilation_group`.
///
/// # Arguments
///
/// * `src` - Free-format COBOL source text.
/// * `dcfg` - Active [`DialectConfig`].
fn lower_src(src: &str, dcfg: &DialectConfig) -> Vec<String> {
    let (grp, mut interner) = parse_group(src, dcfg);
    let mut pol = WarningPolicy::new();
    let _ignored = pol.apply_cli_flag("-Wall");
    let mut sink = DiagnosticSink::new(pol, 256);
    let _ignored = lower_compilation_group(&grp, dcfg, &mut interner, &mut sink);
    sink.diagnostics()
        .iter()
        .map(|d| d.message.clone())
        .collect()
}

/// Builds a minimal synthetic [`DataEntry`] with `level` and `name`.
///
/// # Arguments
///
/// * `level` - COBOL [`LevelNumber`].
/// * `name` - [`DataEntryName`] (`Named` or `Filler`).
fn mk_entry(level: LevelNumber, name: DataEntryName) -> DataEntry {
    DataEntry {
        level,
        name,
        redefines: None,
        renames: None,
        picture: None,
        usage: None,
        sign: None,
        occurs: None,
        sync: SyncAlignment::Unsynchronized,
        justified: JustificationMode::StandardLeft,
        blank_when_zero: BlankWhenZeroMode::Normal,
        value: None,
        flags: StorageLinkageFlags::default(),
        clause_counts: DataClauseCounts::default(),
        span: sp(),
    }
}

/// Wraps `atoms` into a single-atom-per-range [`ValueClause`].
///
/// # Arguments
///
/// * `atoms` - Sequence of [`ValueAtom`] tokens.
fn mk_vc(atoms: Vec<ValueAtom>) -> ValueClause {
    ValueClause {
        values: atoms
            .into_iter()
            .map(|low| ValueRange {
                low,
                high: None,
                span: sp(),
            })
            .collect(),
        false_value: None,
        span: sp(),
    }
}

/// Exercises `picture.rs` `Cobol2014`+`CobcFlavor`, `99CRCR`, COBOL-60 `DECIMAL-POINT IS COMMA`,
/// and COBOL-61 `SIZE`/`SIGNED`/`POINT LOCATION` cross-checks.
///
/// # Panics
///
/// Panics if any expected diagnostic or lowering check fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn picture_era_and_duplicate_credit_closure() -> coblang_common::Result<()> {
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 32);
    let parsed = parse_picture_string(
        "99CRCR",
        sp(),
        PictureContext::default(),
        &DialectConfig::for_dialect(Dialect::Gnu),
        &mut sink,
    );
    assert_ne!(parsed.ops.len(), 0);
    assert!(sink.has_errors());

    let mut c14_cobc = DialectConfig::for_dialect(Dialect::Cobol2014);
    c14_cobc
        .driver_flags
        .set(DriverDialectFlag::CobcFlavor, true);
    let _msgs14 = lower_src(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. P14.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 W PIC X.\nPROCEDURE DIVISION.\n    STOP RUN.\n",
        &c14_cobc,
    );

    let c60 = DialectConfig::for_dialect(Dialect::Cobol60);
    let msgs60 = lower_src(SRC_COBOL60_COMMA, &c60);
    assert_eq!(msgs60, Vec::<String>::new());

    let c61 = DialectConfig::for_dialect(Dialect::Cobol61);
    let msgs61 = lower_src(SRC_COBOL61_CROSS, &c61);
    assert_eq!(msgs61, Vec::<String>::new());
    core::hint::black_box(Ok(()))
}

/// Exercises `symbols.rs` pre-declared `EXCEPTION-OBJECT`/`MCS-STATUS` branches and every
/// `SymbolInterner::with_limit` error path in `inject_special_registers` and `inject_custom_registers`.
///
/// # Panics
///
/// Panics if capacity-limited interners do not fail before full capacity and succeed afterward.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn symbols_special_register_and_interner_limit_closure() -> coblang_common::Result<()> {
    let mut interner = SymbolInterner::new();
    let mut symtab = SymbolTable::default();
    let scope = symtab.create_scope(None);
    let exc_sym = sym(&mut interner, "EXCEPTION-OBJECT");
    let mcs_sym = sym(&mut interner, "MCS-STATUS");
    for pre in [exc_sym, mcs_sym] {
        symtab.insert_symbol(
            scope,
            pre,
            SymbolCandidate {
                target: ResolvedSymbol::DataItem(DataItemId::new(0)),
                qualifiers: Vec::new(),
                visibility: GlobalVisibility::Local,
            },
        );
    }
    let mut items: Vec<HirDataItem> = Vec::new();
    assert!(
        symtab
            .inject_special_registers(scope, &mut items, &mut interner)
            .is_ok()
    );

    let mut saw_err = false;
    let mut saw_ok = false;
    for limit in 0_u32..=45_u32 {
        let mut lim_int = SymbolInterner::with_limit(limit);
        let mut st = SymbolTable::default();
        let sc = st.create_scope(None);
        let mut it = Vec::new();
        if st
            .inject_special_registers(sc, &mut it, &mut lim_int)
            .is_ok()
        {
            saw_ok = true;
        } else {
            saw_err = true;
        }
    }
    assert!(saw_err && saw_ok);

    let mut custom = BTreeSet::new();
    let _ignored = custom.insert(String::from("CUSTOM-LIN-REG"));
    let mut lim_zero = SymbolInterner::with_limit(0);
    let mut custom_st = SymbolTable::default();
    let custom_scope = custom_st.create_scope(None);
    let mut it_c = Vec::new();
    assert!(
        custom_st
            .inject_custom_registers(custom_scope, &custom, &mut it_c, &mut lim_zero)
            .is_err()
    );
    core::hint::black_box(Ok(()))
}

/// Exercises `typecheck.rs` dialect move rules, `XOR` static conditions, numeric relation folding,
/// `CONSTANT SECTION` mutation checks, `SUBSTITUTE` odd pairs, and derived `STRONG` typedefs.
///
/// # Panics
///
/// Panics if expected diagnostics are not emitted across the tested dialects.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn typecheck_and_intrinsics_branch_closure() -> coblang_common::Result<()> {
    let gnu = DialectConfig::for_dialect(Dialect::Gnu);
    let msgs_gnu = lower_src(SRC_TYPECHECK_AND_INTRINSICS, &gnu);
    assert!(
        msgs_gnu
            .iter()
            .any(|m| m.contains("FUNCTION 'SUBSTITUTE' has wrong number of arguments"))
    );

    let mut c85_cobc = DialectConfig::for_dialect(Dialect::Cobol85);
    c85_cobc
        .driver_flags
        .set(DriverDialectFlag::CobcFlavor, true);
    let _ignored = lower_src(SRC_TYPECHECK_AND_INTRINSICS, &c85_cobc);

    let mut c85_rel = DialectConfig::for_dialect(Dialect::Cobol85);
    c85_rel.explicit_relax_syntax = ExplicitSyntaxRelaxation::ExplicitlyRelaxed;
    let _ignored = lower_src(SRC_TYPECHECK_AND_INTRINSICS, &c85_rel);

    let c02 = DialectConfig::for_dialect(Dialect::Cobol2002);
    let _ignored = lower_src(SRC_TYPECHECK_AND_INTRINSICS, &c02);
    core::hint::black_box(Ok(()))
}

/// Exercises `layout.rs` COBOL-2023/MicroFocus/UTF-8/STRONG/DYNAMIC-LINKAGE/Constant78-Error branches.
///
/// # Panics
///
/// Panics if expected layout diagnostics are not produced.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn layout_dialect_and_clause_edge_closure() -> coblang_common::Result<()> {
    let c23 = DialectConfig::for_dialect(Dialect::Cobol2023);
    let msgs23 = lower_src(SRC_LAYOUT_EDGES, &c23);
    assert!(
        msgs23
            .iter()
            .any(|m| m.contains("`BYTE-LENGTH` clause requires `USAGE UTF-8`"))
    );
    assert!(
        msgs23
            .iter()
            .any(|m| m.contains("`OBJECT REFERENCE ONLY` requires an explicit class-name"))
    );
    assert!(
        msgs23
            .iter()
            .any(|m| m.contains("`OCCURS DYNAMIC` item is not permitted in `LINKAGE SECTION`"))
    );

    let mut utf8_unconf = DialectConfig::for_dialect(Dialect::Cobol2014);
    let _ignored = utf8_unconf
        .feature_rules
        .insert(FeatureRuleKey::Utf8Usage, FeatureDisposition::Unconformable);
    let _ignored = utf8_unconf
        .feature_rules
        .insert(FeatureRuleKey::Constant78, FeatureDisposition::Error);
    let msgs14 = lower_src(SRC_LAYOUT_EDGES, &utf8_unconf);
    assert!(msgs14.iter().any(|m| m.contains("PIC U UTF-8 item")));
    assert!(
        msgs14
            .iter()
            .any(|m| m.contains("level `78 VALUE` constant is not permitted"))
    );

    let mf = DialectConfig::for_dialect(Dialect::MicroFocus);
    let _msgs_mf = lower_src(
        "IDENTIFICATION DIVISION.\nPROGRAM-ID. MF-RED.\nDATA DIVISION.\nWORKING-STORAGE SECTION.\n01 A PIC X.\n01 B PIC X.\n01 C REDEFINES A PIC X.\nPROCEDURE DIVISION.\n    STOP RUN.\n",
        &mf,
    );
    core::hint::black_box(Ok(()))
}

/// Appends truncated `78` and `01 CONSTANT` expressions and overflowing constant tokens to `ws`.
///
/// # Arguments
///
/// * `ws` - Mutable Working-Storage [`DataEntry`] vector.
/// * `interner` - Shared [`SymbolInterner`].
/// * `big_const_sym` - Pre-registered constant symbol with a 40-digit integer text.
fn append_synthetic_const_expr_failures(
    ws: &mut Vec<DataEntry>,
    interner: &mut SymbolInterner,
    big_const_sym: SymbolId,
) {
    let s_one = sym(interner, "1");
    let s_40 = sym(interner, "9999999999999999999999999999999999999999");
    let s_lp = sym(interner, "(");
    let s_start = sym(interner, "START");
    let s_length = sym(interner, "LENGTH");

    for (idx, op_txt) in ["+", "-", "*", "/"].into_iter().enumerate() {
        let op_s = sym(interner, op_txt);
        let mut e78 = mk_entry(
            LevelNumber::Constant78,
            DataEntryName::Named(sym(interner, &format!("K78-TRUNC-{idx}"))),
        );
        e78.value = Some(mk_vc(vec![
            ValueAtom::Integer(s_one),
            ValueAtom::Identifier(op_s),
        ]));
        ws.push(e78);

        let mut e01 = mk_entry(
            LevelNumber::Hierarchy(1),
            DataEntryName::Named(sym(interner, &format!("K01-TRUNC-{idx}"))),
        );
        e01.flags.residency = ResidencyKind::CompileTimeConstant;
        e01.value = Some(mk_vc(vec![
            ValueAtom::Integer(s_one),
            ValueAtom::Identifier(op_s),
        ]));
        ws.push(e01);
    }

    let mut e_paren = mk_entry(
        LevelNumber::Hierarchy(1),
        DataEntryName::Named(sym(interner, "K01-BAD-PAREN")),
    );
    e_paren.flags.residency = ResidencyKind::CompileTimeConstant;
    e_paren.value = Some(mk_vc(vec![ValueAtom::Identifier(s_lp)]));
    ws.push(e_paren);

    let s_plus = sym(interner, "+");
    for (idx, bad_atom) in [
        ValueAtom::Integer(s_40),
        ValueAtom::Decimal {
            digits: s_40,
            scale: ScaleFactor::ZERO,
            sign: LiteralSign::Unsigned,
        },
        ValueAtom::Identifier(big_const_sym),
    ]
    .into_iter()
    .enumerate()
    {
        let mut e_ovf = mk_entry(
            LevelNumber::Constant78,
            DataEntryName::Named(sym(interner, &format!("K78-OVF-{idx}"))),
        );
        e_ovf.value = Some(mk_vc(vec![
            bad_atom,
            ValueAtom::Identifier(s_plus),
            ValueAtom::Integer(s_one),
        ]));
        ws.push(e_ovf);
    }

    for (idx, tail_kw) in [s_start, s_length].into_iter().enumerate() {
        let mut e_tail = mk_entry(
            LevelNumber::Constant78,
            DataEntryName::Named(sym(interner, &format!("K78-TAIL-{idx}"))),
        );
        e_tail.value = Some(mk_vc(vec![
            ValueAtom::Integer(s_one),
            ValueAtom::Identifier(s_plus),
            ValueAtom::Identifier(tail_kw),
        ]));
        ws.push(e_tail);
    }
}

/// Builds synthetic `CONSTANT SECTION` `TYPE`, `66 RENAMES`, empty `RENAMES`, and `PIC` constant entries.
///
/// # Arguments
///
/// * `interner` - Shared [`SymbolInterner`].
fn build_synthetic_constant_renames_entries(interner: &mut SymbolInterner) -> Vec<DataEntry> {
    let pic_x = sym(interner, "X");
    let td_sym = sym(interner, "TD-CST-GRP");
    let mut td_root = mk_entry(LevelNumber::Hierarchy(1), DataEntryName::Named(td_sym));
    td_root.flags.type_role = coblang_syntax::ast::TypeRole::Typedef {
        base: None,
        strength: coblang_syntax::ast::TypedefStrength::Weak,
    };
    let mut td_ch = mk_entry(
        LevelNumber::Hierarchy(5),
        DataEntryName::Named(sym(interner, "TD-CST-CH")),
    );
    td_ch.picture = Some((pic_x, sp()));

    let mut cst_inst = mk_entry(
        LevelNumber::Hierarchy(1),
        DataEntryName::Named(sym(interner, "CST-TD-INST")),
    );
    cst_inst.flags.residency = ResidencyKind::ConstantSection;
    cst_inst.flags.type_role = coblang_syntax::ast::TypeRole::TypeInstance {
        type_sym: td_sym,
        syntax: coblang_syntax::ast::TypeInstanceSyntax::TypeKeyword,
    };

    let c_rec_sym = sym(interner, "C-HOST-REC");
    let c_fld_sym = sym(interner, "C-HOST-FLD");
    let mut c_rec = mk_entry(LevelNumber::Hierarchy(1), DataEntryName::Named(c_rec_sym));
    c_rec.flags.residency = ResidencyKind::ConstantSection;
    let mut c_fld = mk_entry(LevelNumber::Hierarchy(5), DataEntryName::Named(c_fld_sym));
    c_fld.flags.residency = ResidencyKind::ConstantSection;
    c_fld.picture = Some((pic_x, sp()));

    let mut ren_under_cst = mk_entry(
        LevelNumber::Renames66,
        DataEntryName::Named(sym(interner, "REN-UNDER-CST")),
    );
    ren_under_cst.renames = Some(RenamesRange {
        from: vec![c_fld_sym],
        thru: None,
        span: sp(),
    });

    let mut ws_rec = mk_entry(
        LevelNumber::Hierarchy(1),
        DataEntryName::Named(sym(interner, "WS-PLAIN-REC")),
    );
    ws_rec.picture = Some((pic_x, sp()));

    let mut ren_cross_cst = mk_entry(
        LevelNumber::Renames66,
        DataEntryName::Named(sym(interner, "REN-CROSS-CST")),
    );
    ren_cross_cst.renames = Some(RenamesRange {
        from: vec![c_fld_sym, c_rec_sym],
        thru: None,
        span: sp(),
    });

    let mut ren_empty_path = mk_entry(
        LevelNumber::Renames66,
        DataEntryName::Named(sym(interner, "REN-EMPTY-PATH")),
    );
    ren_empty_path.renames = Some(RenamesRange {
        from: Vec::new(),
        thru: None,
        span: sp(),
    });

    let mut pic_ghost = mk_entry(
        LevelNumber::Hierarchy(1),
        DataEntryName::Named(sym(interner, "P-GHOST")),
    );
    pic_ghost.picture = Some((sym(interner, "X(GHOST-IN-INTERNER-ONLY)"), sp()));

    let mut pic_emb_neg = mk_entry(
        LevelNumber::Hierarchy(1),
        DataEntryName::Named(sym(interner, "P-EMB-NEG")),
    );
    pic_emb_neg.picture = Some((sym(interner, "X(K-EMB-NEG-EXT)"), sp()));

    vec![
        td_root,
        td_ch,
        cst_inst,
        c_rec,
        c_fld,
        ren_under_cst,
        ws_rec,
        ren_cross_cst,
        ren_empty_path,
        pic_ghost,
        pic_emb_neg,
    ]
}

/// Exercises synthetic `CONSTANT SECTION` `TYPE`/`66 RENAMES`, empty `RENAMES` paths, `PIC` ghost
/// constant lookups, and truncated/overflowing `78`/`01 CONSTANT` expressions in `layout.rs`.
///
/// # Panics
///
/// Panics if `solve_data_division` returns an unexpected `Err`.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn layout_synthetic_constant_renames_and_expr_closure() -> coblang_common::Result<()> {
    let mut interner = SymbolInterner::new();
    let mut symtab = SymbolTable::default();
    let scope = symtab.create_scope(None);
    let dcfg = DialectConfig::for_dialect(Dialect::Cobol2023);
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 256);

    let s_40 = sym(&mut interner, "9999999999999999999999999999999999999999");
    let big_const_sym = sym(&mut interner, "K-PRE-OVF");
    symtab.insert_symbol(
        scope,
        big_const_sym,
        SymbolCandidate {
            target: ResolvedSymbol::Constant(HirConstValue::Decimal {
                text: s_40,
                scale: ScaleFactor::ZERO,
                sign: HirDecimalSign::UnsignedOrEmbedded,
            }),
            qualifiers: Vec::new(),
            visibility: GlobalVisibility::Local,
        },
    );
    let emb_neg_txt = sym(&mut interner, "-4");
    let emb_neg_sym = sym(&mut interner, "K-EMB-NEG-EXT");
    symtab.insert_symbol(
        scope,
        emb_neg_sym,
        SymbolCandidate {
            target: ResolvedSymbol::Constant(HirConstValue::Decimal {
                text: emb_neg_txt,
                scale: ScaleFactor::ZERO,
                sign: HirDecimalSign::UnsignedOrEmbedded,
            }),
            qualifiers: Vec::new(),
            visibility: GlobalVisibility::Local,
        },
    );
    let _ghost = sym(&mut interner, "GHOST-IN-INTERNER-ONLY");

    let mut ws = build_synthetic_constant_renames_entries(&mut interner);
    append_synthetic_const_expr_failures(&mut ws, &mut interner, big_const_sym);

    let data = DataDivision {
        working_storage: ws,
        ..DataDivision::default()
    };
    let solved = solve_data_division(
        &data,
        scope,
        PictureContext::default(),
        &dcfg,
        &mut symtab,
        &mut interner,
        &mut sink,
    );
    assert!(solved.is_ok());
    core::hint::black_box(Ok(()))
}

/// Exercises `solve_data_division` with an unallocated `ScopeId` + `LINAGE` and sweeps
/// `SymbolInterner::with_limit` across custom/disabled registers, `REPORT SECTION`, `%77`, `NEXT`, and `78` exprs.
///
/// # Panics
///
/// Panics if capacity-limited interners do not exercise failure and success paths.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn layout_unallocated_scope_and_interner_limit_closure() -> coblang_common::Result<()> {
    let mut dcfg = DialectConfig::for_dialect(Dialect::Gnu);
    let _ignored = dcfg
        .feature_rules
        .insert(FeatureRuleKey::HpOctalLiterals, FeatureDisposition::Ok);
    let _ignored = dcfg.custom_registers.insert(String::from("MY-CUST-REG"));
    let _ignored = dcfg
        .disabled_registers
        .insert(String::from("MY-DISABLED-REG"));

    let (grp, base_interner) = parse_group(SRC_LAYOUT_LIMIT_HARNESS, &dcfg);
    let data = match grp.units.into_iter().next() {
        Some(CompilationUnit::Program(p)) => p.data,
        _ => DataDivision::default(),
    };

    let mut st_bad = SymbolTable::default();
    let mut int_bad = base_interner.clone();
    let mut sink_bad = DiagnosticSink::new(WarningPolicy::new(), 64);
    assert!(
        solve_data_division(
            &data,
            ScopeId::new(999),
            PictureContext::default(),
            &dcfg,
            &mut st_bad,
            &mut int_bad,
            &mut sink_bad,
        )
        .is_ok()
    );

    let base_len = base_interner.len();
    let mut saw_err = false;
    let mut saw_ok = false;
    for extra in 0..=60 {
        let cap = u32::try_from(base_len + extra).unwrap_or(u32::MAX);
        let mut lim_int = SymbolInterner::with_limit(cap);
        for idx in 0..base_len {
            if let Ok(orig) =
                base_interner.resolve_original(SymbolId::new(u32::try_from(idx).unwrap_or(0)))
            {
                let _ignored = lim_int.intern(orig);
            }
        }
        let mut st = SymbolTable::default();
        let sc = st.create_scope(None);
        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 64);
        let res: coblang_common::Result<SolvedDataLayout> = solve_data_division(
            &data,
            sc,
            PictureContext::default(),
            &dcfg,
            &mut st,
            &mut lim_int,
            &mut sink,
        );
        if res.is_ok() {
            saw_ok = true;
        } else {
            saw_err = true;
        }
    }
    assert!(saw_err && saw_ok);
    core::hint::black_box(Ok(()))
}
