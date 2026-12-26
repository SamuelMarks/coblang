//! Unit tests for `m20_xml_json_oo`.

use std::collections::BTreeSet;
use std::path::Path;

use coblang_common::{DataItemId, Dialect, ScaleFactor, SourceFormat};
use coblang_diag::{
    DiagnosticSink, DialectConfig, DpcInDataMode, FeatureDisposition, SourceMap, SymbolInterner,
    WarningPolicy,
};
use coblang_hir::{HirConstValue, HirDecimalSign, HirFigurative, ResolvedHirModule};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
use coblang_syntax::parse_preprocessed_unit;

use super::*;

/// Asserts `cond` without introducing an untaken branch in `mod tests`.
///
/// # Arguments
///
/// * `cond` - Condition that must hold.
fn must(cond: bool) {
    let _ignored = 1_usize / usize::from(cond);
}

/// Compiles `src` under `dcfg`, returning diagnostic messages and optional lowered [`ResolvedHirModule`].
///
/// # Arguments
///
/// * `src` - Free-format COBOL source text.
/// * `dcfg` - Active [`DialectConfig`].
fn compile_with_cfg(src: &str, dcfg: &DialectConfig) -> (Vec<String>, Option<ResolvedHirModule>) {
    let mut resolver = InMemoryCopybookResolver::new();
    resolver.insert(
        None,
        "MKPCPY",
        "MKPCPY.cpy",
        "      >>SET DPC-IN-DATA \"NONE\"\n",
    );
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: dcfg,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm = SourceMap::new();
    let mut interner = SymbolInterner::new();
    let mut sink = DiagnosticSink::new(WarningPolicy::new(), 500);
    let hir_opt = preprocess_source_file(
        "m20t.cob",
        Path::new("m20t.cob"),
        src,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )
    .ok()
    .and_then(|pp| parse_preprocessed_unit(&pp, dcfg, &mut interner, &mut sink).ok())
    .and_then(|grp| crate::lower_compilation_group(&grp, dcfg, &mut interner, &mut sink).ok());
    let msgs = sink
        .diagnostics()
        .iter()
        .map(|d| d.message.clone())
        .collect();
    (msgs, hir_opt)
}

/// COBOL fixture for unconformable `Dialect::Gnu` OO `INTERFACE-ID` and `CLASS-ID` rejection.
const GNU_CLS_SRC: &str = r"
IDENTIFICATION DIVISION.
INTERFACE-ID. GIFACE.
END INTERFACE GIFACE.

IDENTIFICATION DIVISION.
CLASS-ID. GCLS.
ENVIRONMENT DIVISION.
FACTORY.
PROCEDURE DIVISION.
METHOD-ID. F1.
PROCEDURE DIVISION.
GOBACK.
END METHOD F1.
END FACTORY.
OBJECT.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 X PIC X.
PROCEDURE DIVISION.
METHOD-ID. M1.
PROCEDURE DIVISION.
GOBACK.
END METHOD M1.
END OBJECT.
END CLASS GCLS.
";

/// COBOL fixture for valid Phase-1 + Phase-2 OO lowering (`INTERFACE`, `FACTORY`, `OBJECT`, `SUPER`, `::`).
const OO_VALID_SRC: &str = r#"
IDENTIFICATION DIVISION.
INTERFACE-ID. IBASE.
END INTERFACE IBASE.

IDENTIFICATION DIVISION.
INTERFACE-ID. IPARENT INHERITS IBASE.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
INTERFACE IBASE.
PROCEDURE DIVISION.
METHOD-ID. IMETH.
DATA DIVISION.
LINKAGE SECTION.
01 IA PIC X(4).
01 IR PIC 9(4) COMP-5.
PROCEDURE DIVISION USING IA RETURNING IR.
END METHOD IMETH.
END INTERFACE IPARENT.

IDENTIFICATION DIVISION.
CLASS-ID. PBASE.
OBJECT.
DATA DIVISION.
WORKING-STORAGE SECTION.
77 P-SCALAR PIC 9(4) COMP-5 VALUE 1.
01 P-GRP.
   05 P-SUB PIC X(4) VALUE "BASE".
   88 P-IS-BASE VALUE "BASE".
PROCEDURE DIVISION.
METHOD-ID. BASEM.
DATA DIVISION.
LINKAGE SECTION.
01 A1 PIC X(4).
01 A2 PIC X(4).
01 RGRP.
   05 R1 PIC X(4).
PROCEDURE DIVISION USING BY VALUE A1 OPTIONAL A2 RETURNING RGRP.
GOBACK.
END METHOD BASEM.
END OBJECT.
END CLASS PBASE.

IDENTIFICATION DIVISION.
CLASS-ID. PSECOND INHERITS PBASE.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
CLASS PBASE.
OBJECT.
PROCEDURE DIVISION.
METHOD-ID. SINGLE-SUP.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 X PIC X(4) VALUE "ABCD".
01 R PIC X(4).
PROCEDURE DIVISION.
IF SELF = SELF
    CONTINUE
END-IF
INVOKE SUPER "BASEM" USING BY CONTENT X OMITTED RETURNING R
GOBACK.
END METHOD SINGLE-SUP.
END OBJECT.
END CLASS PSECOND.

IDENTIFICATION DIVISION.
CLASS-ID. CHILDCLS INHERITS PBASE, PSECOND.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
CLASS PBASE
CLASS PSECOND
INTERFACE IPARENT.
FACTORY.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 FAC-G.
   05 FAC-SUB PIC X(2).
77 FAC-CNT PIC 9(4) COMP-5.
01 FILLER PIC X.
PROCEDURE DIVISION.
METHOD-ID. GET PROPERTY PVAL.
DATA DIVISION.
LINKAGE SECTION.
01 R-USAGE USAGE BINARY-LONG.
PROCEDURE DIVISION RETURNING R-USAGE.
GOBACK.
END METHOD.
METHOD-ID. MAKEOBJ.
DATA DIVISION.
LINKAGE SECTION.
01 R-OBJ USAGE OBJECT REFERENCE PBASE.
PROCEDURE DIVISION RETURNING R-OBJ.
GOBACK.
END METHOD MAKEOBJ.
END FACTORY.
OBJECT.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 C-OBJ-REF USAGE OBJECT REFERENCE PBASE.
01 C-ACT-REF USAGE OBJECT REFERENCE ACTIVE-CLASS.
01 C-ITEM PIC X(4).
PROCEDURE DIVISION.
METHOD-ID. OBJM.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
INTERFACE IPARENT.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 X PIC X(4) VALUE "ABCD".
01 OBJ-OUT USAGE OBJECT REFERENCE.
PROCEDURE DIVISION.
IF SELF = SELF
    CONTINUE
END-IF
INVOKE SUPER "BASEM" USING BY CONTENT X X RETURNING X
MOVE SUPER::"BASEM"(BY VALUE X, "LIT1") TO X
INVOKE C-ACT-REF "OBJM"
INVOKE SELF "OBJM"
GOBACK.
END METHOD OBJM.
METHOD-ID. ONLYCLASSREPO.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
CLASS PBASE.
PROCEDURE DIVISION.
GOBACK.
END METHOD ONLYCLASSREPO.
END OBJECT.
END CLASS CHILDCLS.

IDENTIFICATION DIVISION.
PROGRAM-ID. CALLER.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
CLASS PBASE
INTERFACE IPARENT.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 H USAGE OBJECT REFERENCE PBASE.
01 HI USAGE OBJECT REFERENCE IPARENT.
01 HU USAGE OBJECT REFERENCE UNMAPPEDCLS.
01 X PIC X(4) VALUE "1234".
01 R PIC X(4).
01 IR PIC 9(4) COMP-5.
01 DYN PIC X(8) VALUE "BASEM".
PROCEDURE DIVISION.
INVOKE PBASE "NEW" RETURNING H
INVOKE CHILDCLS "NEW" RETURNING H
INVOKE H DYN USING BY CONTENT X BY REFERENCE "LIT"
INVOKE H "BASEM" USING BY CONTENT X OMITTED
INVOKE HU "ANYM"
MOVE H::"BASEM"(X, X) TO R
MOVE H::DYN(X) TO R
MOVE HI::"IMETH"(X) TO IR
STOP RUN.
"#;

/// COBOL fixture for Phase-2 OO procedure/method diagnostics (`RETURNING`, `WrongFunction`, `VOIDM`).
const OO_PROC_ERR_SRC: &str = r#"
IDENTIFICATION DIVISION.
INTERFACE-ID. IUNMAPPED_BASE.
END INTERFACE IUNMAPPED_BASE.

IDENTIFICATION DIVISION.
INTERFACE-ID. IUNMAPPED_CHILD INHERITS IUNMAPPED_BASE.
END INTERFACE IUNMAPPED_CHILD.

IDENTIFICATION DIVISION.
FUNCTION-ID. FNCONFLICT.
DATA DIVISION.
LINKAGE SECTION.
01 R PIC 9(4) COMP-5.
PROCEDURE DIVISION RETURNING R.
MOVE 1 TO R
GOBACK.
END FUNCTION FNCONFLICT.

IDENTIFICATION DIVISION.
CLASS-ID. CPROC.
FACTORY.
PROCEDURE DIVISION.
METHOD-ID. SET PROPERTY PVAL.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 BAD-RET PIC 99.
LINKAGE SECTION.
01 V-IN PIC 99.
PROCEDURE DIVISION USING V-IN RETURNING BAD-RET.
GOBACK.
END METHOD.
END FACTORY.
OBJECT.
PROCEDURE DIVISION.
METHOD-ID. VOIDM.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 OBJ-OUT USAGE OBJECT REFERENCE.
LINKAGE SECTION.
01 A1 PIC X(4).
PROCEDURE DIVISION USING A1.
INVOKE ACTIVE-CLASS "NEW" RETURNING OBJ-OUT
IF SUPER = SELF
    CONTINUE
END-IF
MOVE SELF::"VOIDM"(A1) TO A1
GOBACK.
END METHOD VOIDM.
END OBJECT.
END CLASS CPROC.

IDENTIFICATION DIVISION.
PROGRAM-ID. PROCERR.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
CLASS CPROC
CLASS BADCLS AS "FNCONFLICT".
DATA DIVISION.
WORKING-STORAGE SECTION.
01 H USAGE OBJECT REFERENCE CPROC.
01 HB USAGE OBJECT REFERENCE BADCLS.
01 GRP-O.
   05 H-Q USAGE OBJECT REFERENCE CPROC.
01 H-ARR USAGE OBJECT REFERENCE CPROC OCCURS 2.
01 X PIC X(4) VALUE "1234".
PROCEDURE DIVISION.
INVOKE SELF "NOPE"
INVOKE SUPER "NOPE"
INVOKE BADCLS "NOPE" USING OMITTED BY VALUE X BY REFERENCE X RETURNING X
MOVE BADCLS::"NOPE"(X) TO X
INVOKE HB "NOPE"
INVOKE H "VOIDM"
INVOKE H "VOIDM" USING OMITTED
INVOKE H "VOIDM" USING X X RETURNING X
INVOKE H "UNKNOWNCALL"
INVOKE H-Q OF GRP-O "VOIDM" USING X
INVOKE H-ARR(1) "VOIDM" USING X
INVOKE X(1:2) "VOIDM"
INVOKE ADDRESS OF X "VOIDM"
INVOKE (1 + 2) "VOIDM"
STOP RUN.
"#;

/// COBOL fixture for Phase-1 `DISPLAY SELF` / `DISPLAY H` / `SET H TO SELF` errors.
const OO_P1_STMT_ERR_SRC: &str = r#"
IDENTIFICATION DIVISION.
CLASS-ID. CDISP.
OBJECT.
PROCEDURE DIVISION.
METHOD-ID. MD.
PROCEDURE DIVISION.
DISPLAY SELF
GOBACK.
END METHOD MD.
END OBJECT.
END CLASS CDISP.

IDENTIFICATION DIVISION.
PROGRAM-ID. PDISP.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 H USAGE OBJECT REFERENCE.
01 X PIC X(4).
PROCEDURE DIVISION.
DISPLAY H
SET H TO SELF
MOVE UNDEFOBJ::"M"(X) TO X
STOP RUN.
"#;

/// COBOL fixture for Phase-1 duplicate/modifier/repository/cyclic `INHERITS` diagnostics.
const OO_ERR_SRC: &str = r#"
IDENTIFICATION DIVISION.
FUNCTION-ID. FNCONFLICT.
DATA DIVISION.
LINKAGE SECTION.
01 R PIC 9(4) COMP-5.
PROCEDURE DIVISION RETURNING R.
GOBACK.
END FUNCTION FNCONFLICT.

IDENTIFICATION DIVISION.
INTERFACE-ID. IP1.
END INTERFACE IP1.

IDENTIFICATION DIVISION.
INTERFACE-ID. IP1.
END INTERFACE IP1.

IDENTIFICATION DIVISION.
CLASS-ID. P1 FINAL FINAL ABSTRACT.
END CLASS P1.

IDENTIFICATION DIVISION.
CLASS-ID. P1 ABSTRACT ABSTRACT FINAL.
END CLASS P1.

IDENTIFICATION DIVISION.
CLASS-ID. MOD1 PUBLIC PUBLIC INTERNAL PARTIAL PARTIAL INHERITS P1, P1, UNREGP, GHOSTC.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
CLASS P1
CLASS GHOSTC
CLASS BADCLS AS "FNCONFLICT"
INTERFACE BADIF AS "FNCONFLICT"
INTERFACE GHOSTIF.
END CLASS MOD1.

IDENTIFICATION DIVISION.
CLASS-ID. MOD2 INTERNAL INTERNAL PUBLIC INHERITS MOD2.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
CLASS MOD2.
END CLASS MOD2.

IDENTIFICATION DIVISION.
CLASS-ID. CYCA INHERITS CYCB.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
CLASS CYCB.
END CLASS CYCA.

IDENTIFICATION DIVISION.
CLASS-ID. CYCB INHERITS CYCA.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
CLASS CYCA.
END CLASS CYCB.
"#;

/// Exercises OO class/interface modifiers, repository conflicts, cycles, properties, and `INVOKE` / `::`.
#[test]
fn oo_modifiers_inheritance_cycles_properties_and_invoke_diagnostics() {
    let mut d_rule = DialectConfig::for_dialect(Dialect::Gnu);
    let _ignored = d_rule.feature_rules.insert(
        coblang_diag::FeatureRuleKey::OoCobol,
        FeatureDisposition::Ok,
    );
    must(oo_supported_in_dialect(&d_rule));
    let _ignored = d_rule.feature_rules.insert(
        coblang_diag::FeatureRuleKey::OoCobol,
        FeatureDisposition::Unconformable,
    );
    must(!oo_supported_in_dialect(&d_rule));

    let (gnu_msgs, _) = compile_with_cfg(GNU_CLS_SRC, &DialectConfig::for_dialect(Dialect::Gnu));
    must(
        gnu_msgs
            .iter()
            .any(|m| m.contains("object-oriented COBOL is not supported")),
    );

    let d2023 = DialectConfig::for_dialect(Dialect::Cobol2023);
    let (_, valid_hir) = compile_with_cfg(OO_VALID_SRC, &d2023);
    must(valid_hir.is_some());

    let (proc_msgs, _) = compile_with_cfg(OO_PROC_ERR_SRC, &d2023);
    must(
        proc_msgs
            .iter()
            .any(|m| m.contains("RETURNING item is not defined in LINKAGE SECTION")),
    );
    must(
        proc_msgs
            .iter()
            .any(|m| m.contains("CLASS or INTERFACE expected")),
    );

    let (p1_msgs, _) = compile_with_cfg(OO_P1_STMT_ERR_SRC, &d2023);
    must(!p1_msgs.is_empty());

    let (oo_msgs, _) = compile_with_cfg(OO_ERR_SRC, &d2023);
    must(
        oo_msgs
            .iter()
            .any(|m| m.contains("redefinition of class ID")),
    );
    must(
        oo_msgs
            .iter()
            .any(|m| m.contains("redefinition of interface ID")),
    );
    must(oo_msgs.iter().any(|m| m.contains("duplicate FINAL clause")));
    must(oo_msgs.iter().any(|m| m.contains("cyclically inheriting")));
}

/// COBOL fixture for valid `XML`/`JSON` generation, parsing, `88` booleans, and `$SET DPC-IN-DATA`.
const MARKUP_VALID_SRC: &str = r#"
  >>SET DPC-IN-DATA "XML"
IDENTIFICATION DIVISION.
PROGRAM-ID. MKP.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
SPECIAL-NAMES.
DECIMAL-POINT IS COMMA.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 DOC-BUF PIC X(256).
01 ENC-CODE PIC 9(4) COMP-5 VALUE 1208.
01 SCHEMA-BUF PIC X(32) VALUE SPACES.
01 REC.
   05 ZZ-INVALID-MARKUP-SRC PIC X.
   05 FLD-A PIC X(4) VALUE "ABCD".
   05 FLD-N PIC 99V99 VALUE 12,34.
   05 FLD-B1 PIC X VALUE "T".
  88 IS-B1 VALUE "T" WHEN SET TO FALSE IS "F".
   05 FLD-B2 PIC 9 VALUE 1.
  88 IS-B2 VALUE 1 WHEN SET TO FALSE IS ZERO.
   05 FLD-B3 PIC X VALUE " ".
  88 IS-B3 VALUE SPACE WHEN SET TO FALSE IS HIGH-VALUE.
   05 FLD-B4 PIC X VALUE "Y".
  88 IS-B4 VALUE "Y".
   66 REN-A RENAMES FLD-A.
PROCEDURE DIVISION.
MAIN-P.
XML GENERATE DOC-BUF FROM REC
    COUNT IN ENC-CODE
    WITH ENCODING ENC-CODE
    NAMESPACE IS DOC-BUF
    NAME OF FLD-A IS OMITTED
    NAME OF ZZ-INVALID-MARKUP-SRC IS "NOPE"
    TYPE OF ZZ-INVALID-MARKUP-SRC IS ATTRIBUTE
    SUPPRESS ZZ-INVALID-MARKUP-SRC
    SUPPRESS EVERY ELEMENT WHEN ZERO
    SUPPRESS EVERY NUMERIC ATTRIBUTE WHEN ZERO
    SUPPRESS EVERY NONNUMERIC CONTENT WHEN SPACE
    SUPPRESS EVERY WHEN LOW-VALUE
JSON GENERATE DOC-BUF FROM REC
    COUNT IN ENC-CODE
    NAME OF FLD-A OF REC IS OMITTED
    CONVERTING FLD-B1 TO JSON BOOLEAN
        ALSO FLD-B1 TO JSON BOOLEAN USING IS-B1
        ALSO FLD-B2 TO JSON BOOLEAN USING IS-B2
        ALSO FLD-B3 TO JSON BOOLEAN USING IS-B3
        ALSO FLD-B4 TO JSON BOOLEAN USING IS-B4
        ALSO ZZ-INVALID-MARKUP-SRC TO JSON BOOLEAN
    SUPPRESS EVERY NUMERIC ELEMENT WHEN ZERO
JSON PARSE DOC-BUF INTO REC
    WITH DETAIL
    NAME OF FLD-A IS OMITTED
    SUPPRESS FLD-B2
    CONVERTING FLD-B1 FROM JSON BOOLEAN USING IS-B1
        ALSO FLD-B4 FROM JSON BOOLEAN USING DOC-BUF
        ALSO FLD-B4 FROM JSON BOOLEAN USING "Y" AND "N"
        ALSO ZZ-INVALID-MARKUP-SRC FROM JSON BOOLEAN
COPY MKPCPY.
>>SET DPC-IN-DATA "JSON"
XML GENERATE DOC-BUF FROM REC WITH XML-DECLARATION WITH ATTRIBUTES
    NAMESPACE IS "http://example.com"
    NAMESPACE-PREFIX IS "ns"
    TYPE OF FLD-N IS ELEMENT
JSON GENERATE DOC-BUF FROM REC
JSON PARSE DOC-BUF INTO REC
XML PARSE DOC-BUF
    WITH ENCODING ENC-CODE
    VALIDATING WITH SCHEMA-BUF
    PROCESSING PROCEDURE H-P
GOBACK.
H-P.
CONTINUE.
"#;

/// COBOL fixture for Phase-2 `XML GENERATE` validation diagnostics.
const XML_VAL_ERR_SRC: &str = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. XMLVAL.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 DOC-BUF PIC X(256).
01 CNT-P PIC 99PP.
01 CNT-DEC PIC 99V99.
01 CNT-ALP PIC X(4).
01 NS-NUM PIC 9(4) VALUE 1234.
01 OUT-SIDE PIC X(4) VALUE "OUT".
   88 IS-OUT VALUE "OUT".
01 IGNORED-G.
   05 FILLER PIC X(4).
   05 PTR-CH USAGE POINTER.
   05 PFP-CH USAGE PROGRAM-POINTER.
01 DUP-G.
   05 SUB1.
  10 DUP-LEAF PIC X(2).
   05 SUB2.
  10 DUP-LEAF PIC X(2).
01 ATTR-NONE-G.
   05 FILLER PIC X(2).
   05 SUB-ONLY.
  10 LEAF-E PIC X(2).
   05 OCC-CH PIC X(2) OCCURS 2.
   05 TYPED-EL PIC X(2).
01 MAIN-G.
   05 CH-A PIC X(4).
   05 CH-R REDEFINES CH-A PIC X(4).
   05 PTR-IN-MAIN USAGE POINTER.
   05 CH-SUBG.
  10 CH-IN PIC X(2).
   05 CH-BIN PIC 9(4) COMP-5.
   05 CH-DEC PIC 99V99.
   05 CH-FLT USAGE COMP-1.
   66 MAIN-REN RENAMES CH-A.
PROCEDURE DIVISION.
P-ENTRY.
XML GENERATE DOC-BUF FROM MAIN-G(1:2)
    COUNT IN CNT-P
    NAMESPACE IS SPACES
    NAMESPACE-PREFIX IS ZERO
XML GENERATE DOC-BUF FROM MAIN-REN
    COUNT IN CNT-DEC
    NAMESPACE IS "bad <uri>"
    NAMESPACE-PREFIX IS "bad:pfx"
XML GENERATE DOC-BUF FROM IGNORED-G
    COUNT IN CNT-ALP
    NAMESPACE IS 123
    NAMESPACE-PREFIX IS 456
XML GENERATE DOC-BUF FROM DUP-G
    NAMESPACE IS NS-NUM
    NAMESPACE-PREFIX IS NS-NUM
XML GENERATE DOC-BUF FROM DUP-G
    NAMESPACE IS UNDEF-NS
    NAMESPACE-PREFIX IS IS-OUT
XML GENERATE DOC-BUF FROM DUP-G
    NAMESPACE IS FUNCTION TRIM(OUT-SIDE)
XML GENERATE DOC-BUF FROM ATTR-NONE-G
    WITH ATTRIBUTES
    TYPE OF TYPED-EL IS ELEMENT
XML GENERATE DOC-BUF FROM ATTR-NONE-G
    WITH ATTRIBUTES
    TYPE OF TYPED-EL IS ATTRIBUTE
XML GENERATE DOC-BUF FROM MAIN-G
    NAME OF MAIN-G IS "1bad"
    NAME OF CH-IN IS "ok"
    NAME OF CH-A OF MAIN-G IS "ok"
    NAME OF OUT-SIDE IS "ok"
    NAME OF IS-OUT IS "ok"
    NAME OF CH-R IS "ok"
    NAME OF PTR-IN-MAIN IS "ok"
    NAME OF P-ENTRY IS "ok"
    NAME OF UNDEF-SUB IS "ok"
    TYPE OF CH-SUBG IS CONTENT
    TYPE OF OUT-SIDE IS ATTRIBUTE
    TYPE OF CH-R IS ATTRIBUTE
    TYPE OF PTR-IN-MAIN IS ATTRIBUTE
    TYPE OF UNDEF-SUB IS ATTRIBUTE
    SUPPRESS CH-SUBG WHEN SPACE
    SUPPRESS OUT-SIDE
    SUPPRESS CH-R
    SUPPRESS UNDEF-SUB
    SUPPRESS CH-A WHEN LOW-VALUE
    SUPPRESS CH-BIN WHEN SPACE
    SUPPRESS CH-BIN WHEN LOW-VALUE
    SUPPRESS CH-DEC WHEN HIGH-VALUE
    SUPPRESS CH-FLT WHEN LOW-VALUE
    SUPPRESS CH-A(1:1)
GOBACK.
"#;

/// COBOL fixture for undefined `XML`/`JSON` destination, source, condition, and procedure targets.
const MARKUP_UNDEF_SRC: &str = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. MKPERR.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 DOC-BUF PIC X(64).
01 REC.
   05 FLD-A PIC X(4).
PROCEDURE DIVISION.
JSON GENERATE DOC-BUF FROM REC
    CONVERTING FLD-A TO JSON BOOLEAN USING UNDEF-COND
XML GENERATE UNDEF-DST FROM UNDEF-SRC
    NAME OF FLD-A IS "x"
    TYPE OF FLD-A IS ELEMENT
    SUPPRESS FLD-A
XML GENERATE DOC-BUF FROM ZZ-INVALID-MARKUP-SRC
JSON GENERATE UNDEF-DST FROM UNDEF-SRC
JSON PARSE DOC-BUF INTO UNDEF-DST
XML PARSE DOC-BUF PROCESSING PROCEDURE UNDEF-PROC
GOBACK.
"#;

/// Exercises `XML`/`JSON` options, `88`-level booleans, `66 RENAMES`, `$SET DPC-IN-DATA`, and helpers.
#[test]
fn xml_json_encoding_validating_suppress_booleans_dpc_and_helpers() {
    let mut d_compat = DialectConfig::for_dialect(Dialect::Gnu);
    d_compat.xml_parse_mode = XmlParseMode::Compat;
    d_compat.dpc_in_data = DpcInDataMode::All;

    let (_, hir_opt) = compile_with_cfg(MARKUP_VALID_SRC, &d_compat);
    must(hir_opt.is_some());
    let (_, xmlss_hir) =
        compile_with_cfg(MARKUP_VALID_SRC, &DialectConfig::for_dialect(Dialect::Gnu));
    must(xmlss_hir.is_some());

    let (xv_msgs, _) = compile_with_cfg(XML_VAL_ERR_SRC, &d_compat);
    for needle in [
        "`COUNT IN` item may not have `P` scaling",
        "all children of `XML GENERATE` input record are ignored",
        "non-unique names",
        "no attributes can be generated",
    ] {
        must(xv_msgs.iter().any(|m| m.contains(needle)));
    }
    collect_xml_tree_stats(
        DataItemId::new(9999),
        0,
        &[],
        &mut 0,
        &mut false,
        &mut BTreeSet::new(),
        &mut false,
    );

    let (err_msgs, _) = compile_with_cfg(MARKUP_UNDEF_SRC, &d_compat);
    must(!err_msgs.is_empty());

    let mut interner = SymbolInterner::new();
    let sym = interner.intern("42").unwrap_or(SymbolId::new(0));
    must(const_to_text(&HirConstValue::Bytes(b"Y".to_vec()), &interner) == "Y");
    let dec_c = HirConstValue::Decimal {
        sign: HirDecimalSign::UnsignedOrEmbedded,
        text: sym,
        scale: ScaleFactor::ZERO,
    };
    must(const_to_text(&dec_c, &interner) == "42");
    must(const_to_text(&HirConstValue::Figurative(HirFigurative::Zero), &interner) == "0");
    must(const_to_text(&HirConstValue::Figurative(HirFigurative::Space), &interner) == " ");
    must(
        const_to_text(
            &HirConstValue::Figurative(HirFigurative::HighValue),
            &interner,
        ) == "1",
    );

    must(!is_valid_uri_bytes(b""));
    must(!is_valid_uri_bytes(b"a<b"));
    must(is_valid_uri_bytes(b"http://example.com"));
    must(!is_valid_xml_name_bytes(b"", true));
    must(is_valid_xml_name_bytes(b":abc", true));
    must(!is_valid_xml_name_bytes(b":abc", false));
    must(is_valid_xml_name_bytes(b"_a-b.c:d\xC3\xA9", true));
    must(!is_valid_xml_name_bytes(b"_a:b", false));
    must(is_valid_xml_name_bytes(b"\xC3\xA9x", false));

    let id_expr = Expr::Literal {
        atom: coblang_syntax::ast::ValueAtom::Identifier(sym),
        span: SourceSpan::new(
            coblang_common::FileId::new(0),
            coblang_common::ByteOffset::new(0),
            coblang_common::ByteLength::new(0),
            coblang_common::ExpansionId::ROOT,
        ),
    };
    must(extract_literal_method_canon(&id_expr, &interner).as_deref() == Some("42"));

    let _ignored = hir_opt
        .into_iter()
        .flat_map(|h| h.0.programs)
        .next()
        .map(|mut prog| {
            must(prog.data_items.iter().any(is_xml_ignored_item));
            let _ignored = prog
                .data_items
                .iter()
                .find(|it| !is_xml_ignored_item(it))
                .cloned()
                .map(|mut sample| {
                    sample.ty = HirType::ObjectRef { class_sym: None };
                    must(is_xml_ignored_item(&sample));
                    sample.ty = HirType::Pointer;
                    sample.level = LevelNumber::Renames66;
                    must(is_xml_ignored_item(&sample));
                });
            let _ignored =
                is_strict_descendant(DataItemId::new(9999), DataItemId::new(0), &prog.data_items);
            prog.returning_item = Some(DataItemId::new(0));
            let _ignored = promote_oo_method_returning(&mut prog, false);
            prog.returning_item = Some(DataItemId::new(0));
            let _ignored = promote_oo_method_returning(&mut prog, true);
            prog.returning_item = Some(DataItemId::new(9999));
            must(promote_oo_method_returning(&mut prog, true) == 0);
        });
}

/// Exercises OO class inheritance cycle detection and method lookup helpers.
#[test]
fn oo_group_catalog_cycle_and_lookup_helpers() {
    let mut cyc_cat = OoGroupCatalog::default();
    for (k, p) in [("CA", "CB"), ("CB", "CA")] {
        cyc_cat.classes_by_ext.insert(
            String::from(k),
            OoTypeInfo {
                source_name: String::from(k),
                external_name: String::from(k),
                parent_names: vec![String::from(p)],
                factory_implements: Vec::new(),
                object_implements: Vec::new(),
                properties: BTreeMap::new(),
                is_final: false,
                is_abstract: false,
                methods: BTreeMap::new(),
                method_overloads: BTreeMap::new(),
                object_ws_entries: Vec::new(),
            },
        );
    }
    must(cyc_cat.lookup_method("CA", "M", None).is_none());
    must(!has_inheritance_cycle("OTHER", "CA", &cyc_cat));
    let mut base_methods = BTreeMap::new();
    base_methods.insert(
        (HirOoCompartment::Object, String::from("M")),
        OoMethodSig {
            compartment: HirOoCompartment::Object,
            param_optional: Vec::new(),
            param_types: Vec::new(),
            param_strong_types: Vec::new(),
            param_oo_refs: Vec::new(),
            has_returning: false,
            return_cat: DataCategory::Pointer,
            return_ty: HirType::Pointer,
            return_strong_type: None,
            return_oo_modifiers: coblang_syntax::ast::ObjectRefModifiers::default(),
        },
    );
    cyc_cat.classes_by_ext.insert(
        String::from("CB"),
        OoTypeInfo {
            source_name: String::from("CB"),
            external_name: String::from("CB"),
            parent_names: Vec::new(),
            factory_implements: Vec::new(),
            object_implements: Vec::new(),
            properties: BTreeMap::new(),
            is_final: false,
            is_abstract: false,
            methods: base_methods,
            method_overloads: BTreeMap::new(),
            object_ws_entries: Vec::new(),
        },
    );
    must(cyc_cat.lookup_method("CA", "M", None).is_some());
    must(cyc_cat.collect_object_ws_hierarchy("CA").is_empty());
    let mk_sp = |len: u32| {
        SourceSpan::new(
            coblang_common::FileId::new(0),
            coblang_common::ByteOffset::ZERO,
            coblang_common::ByteLength::new(len),
            coblang_common::ExpansionId::ROOT,
        )
    };
    must(
        crate::lower_hir::unpack_bit_literal_chars(
            &[],
            coblang_syntax::StringPrefix::BitB,
            mk_sp(0),
        ) == vec![b'0'],
    );
    must(
        crate::lower_hir::unpack_bit_literal_chars(
            &[0x01],
            coblang_syntax::StringPrefix::BitB,
            mk_sp(4),
        ) == vec![b'1'],
    );
    must(
        crate::lower_hir::unpack_bit_literal_chars(
            &[0x00],
            coblang_syntax::StringPrefix::BitHexBX,
            mk_sp(5),
        )
        .len()
            == 4,
    );
    must(
        crate::lower_hir::unpack_bit_literal_chars(
            &[0x80],
            coblang_syntax::StringPrefix::BitB,
            mk_sp(0),
        )
        .len()
            == 8,
    );
}

/// COBOL fixture for `ABSTRACT` instantiation, `FACTORY` `TYPEDEF`, `FACTORY OF` receiver, and duplicate `IMPLEMENTS`.
const OO_UNIT_EDGES_SRC: &str = r#"
IDENTIFICATION DIVISION.
INTERFACE-ID. IF-DUP.
PROCEDURE DIVISION.
METHOD-ID. IM.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 IF-WS PIC 9(4).
PROCEDURE DIVISION.
GOBACK.
END METHOD IM.
END INTERFACE IF-DUP.

IDENTIFICATION DIVISION.
CLASS-ID. ABS-U IS ABSTRACT.
FACTORY.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 T-FAC IS TYPEDEF PIC 9(4).
01 F-VAR PIC 9(4).
PROCEDURE DIVISION.
METHOD-ID. NEW.
DATA DIVISION.
LINKAGE SECTION.
01 R USAGE OBJECT REFERENCE.
PROCEDURE DIVISION RETURNING R.
GOBACK.
END METHOD NEW.
END FACTORY.
OBJECT.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 O-VAR PIC 9(4).
PROCEDURE DIVISION.
METHOD-ID. IM.
PROCEDURE DIVISION.
GOBACK.
END METHOD IM.
END OBJECT.
END CLASS ABS-U.

IDENTIFICATION DIVISION.
CLASS-ID. CONC-U.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
INTERFACE IF-DUP.
FACTORY.
PROCEDURE DIVISION.
METHOD-ID. NEW.
DATA DIVISION.
LINKAGE SECTION.
01 R USAGE OBJECT REFERENCE.
PROCEDURE DIVISION RETURNING R.
GOBACK.
END METHOD NEW.
END FACTORY.
OBJECT.
IMPLEMENTS IF-DUP, IF-DUP.
PROCEDURE DIVISION.
METHOD-ID. IM.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
INTERFACE IF-DUP.
PROCEDURE DIVISION.
GOBACK.
END METHOD IM.
END OBJECT.
END CLASS CONC-U.

IDENTIFICATION DIVISION.
PROGRAM-ID. CALL-U.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
REPOSITORY.
CLASS ABS-U
CLASS CONC-U.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 H USAGE OBJECT REFERENCE.
01 HF USAGE OBJECT REFERENCE FACTORY OF CONC-U.
PROCEDURE DIVISION.
INVOKE ABS-U "NEW" RETURNING H
SET H TO ABS-U::"NEW"()
SET H TO CONC-U::"NEW"()
INVOKE HF "NEW" RETURNING H
STOP RUN.
"#;

/// Exercises `ABSTRACT` `NEW`, `FACTORY` `TYPEDEF`, `FACTORY OF`, duplicate `IMPLEMENTS`, and interner capacity errors.
#[test]
fn oo_unit_abstract_typedef_and_interner_caps() {
    let d2023 = DialectConfig::for_dialect(Dialect::Cobol2023);
    let (msgs, _) = compile_with_cfg(OO_UNIT_EDGES_SRC, &d2023);
    must(msgs.iter().any(|m| m.contains("ABSTRACT CLASS")));

    let resolver = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: SourceFormat::Free,
        dialect_config: &d2023,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &resolver,
    };
    let mut sm = SourceMap::new();
    let mut probe_sink = DiagnosticSink::new(WarningPolicy::new(), 200);
    let mut probe_int = SymbolInterner::new();
    let _ignored = preprocess_source_file(
        "cap.cob",
        Path::new("cap.cob"),
        OO_UNIT_EDGES_SRC,
        &pp_cfg,
        &mut sm,
        &mut probe_sink,
    )
    .ok()
    .and_then(|pp| {
        parse_preprocessed_unit(&pp, &d2023, &mut probe_int, &mut probe_sink)
            .ok()
            .inspect(|g| {
                let base = u32::try_from(probe_int.len()).unwrap_or(0);
                let _low =
                    crate::lower_compilation_group(g, &d2023, &mut probe_int, &mut probe_sink);
                let top = u32::try_from(probe_int.len()).unwrap_or(base);
                for cap in base..=top {
                    let mut capped = SymbolInterner::with_limit(cap);
                    let mut csink = DiagnosticSink::new(WarningPolicy::new(), 200);
                    let _r = parse_preprocessed_unit(&pp, &d2023, &mut capped, &mut csink)
                        .and_then(|cg| {
                            crate::lower_compilation_group(&cg, &d2023, &mut capped, &mut csink)
                        });
                }
            })
    });
}
