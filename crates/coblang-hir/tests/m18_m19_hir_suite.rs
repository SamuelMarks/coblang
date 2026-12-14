//! Unit tests for Milestone M18 and M19 HIR statement span accessors (`m18_m19_hir`).

use coblang_common::{ByteLength, ByteOffset, ExpansionId, FileId, ReportId, SourceSpan};
use coblang_hir::{HirM18Stmt, HirM19Stmt, HirScreenOverrides};

/// Verifies `HirM18Stmt::span` and `HirM19Stmt::span` at runtime across all statement variants.
#[test]
fn m18_and_m19_stmt_span_accessors() {
    let sp = SourceSpan::new(
        FileId::new(3),
        ByteOffset::new(12),
        ByteLength::new(8),
        ExpansionId::ROOT,
    );
    for st in [
        HirM18Stmt::Initiate {
            reports: vec![(ReportId::new(0), String::from("R"))],
            site_label: String::from("s:1"),
            span: sp,
        },
        HirM18Stmt::GenerateDetail {
            report_id: ReportId::new(0),
            report_name: String::from("R"),
            group_name: String::from("D"),
            site_label: String::from("s:2"),
            span: sp,
        },
        HirM18Stmt::GenerateSummary {
            report_id: ReportId::new(0),
            report_name: String::from("R"),
            site_label: String::from("s:3"),
            span: sp,
        },
        HirM18Stmt::Terminate {
            reports: vec![(ReportId::new(0), String::from("R"))],
            site_label: String::from("s:4"),
            span: sp,
        },
        HirM18Stmt::SuppressPrinting { span: sp },
    ] {
        assert_eq!(std::hint::black_box(&st).span(), sp);
    }

    for st in [
        HirM19Stmt::DisplayScreen {
            items: Vec::new(),
            on_exception: Vec::new(),
            not_on_exception: Vec::new(),
            span: sp,
        },
        HirM19Stmt::AcceptScreen {
            screen_id: None,
            adhoc_place: None,
            overrides: Box::new(HirScreenOverrides::default()),
            on_exception: Vec::new(),
            not_on_exception: Vec::new(),
            span: sp,
        },
        HirM19Stmt::SetScreenAttr {
            screen_id: 0,
            on_bits: 1,
            off_bits: 0,
            span: sp,
        },
    ] {
        assert_eq!(std::hint::black_box(&st).span(), sp);
    }
}

/// Verifies `HirM20Stmt::span`, `HirM20Expr::span`, and `HirProgramFormatting::default` across all variants.
#[test]
fn m20_stmt_and_expr_span_and_formatting_default_coverage() {
    use coblang_common::{DataItemId, ProcedureId};
    use coblang_hir::{
        ExceptionCheckMask, HirConstValue, HirDecimalCommaMode, HirExpr, HirFigurative,
        HirJsonDetailMode, HirJsonGenerateStmt, HirJsonParseStmt, HirM20Stmt, HirOoInvokeStmt,
        HirOoReceiver, HirPlace, HirType, HirXmlAttrMode, HirXmlDeclMode, HirXmlGenerateStmt,
        HirXmlParseStmt, HirXmlStreamMode, JustifiedSpec,
    };

    let sp = SourceSpan::new(
        FileId::new(4),
        ByteOffset::new(20),
        ByteLength::new(10),
        ExpansionId::ROOT,
    );
    let ty = HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Left,
    };
    let pl = HirPlace {
        item: DataItemId::new(0),
        static_offset: ByteOffset::ZERO,
        subscripts: Vec::new(),
        refmod: None,
        effective_ty: ty.clone(),
        check_mask: ExceptionCheckMask::NONE,
        span: sp,
    };
    let ex = HirExpr::Const {
        value: HirConstValue::Figurative(HirFigurative::Space),
        span: sp,
    };

    for st in [
        HirM20Stmt::XmlGenerate(Box::new(HirXmlGenerateStmt {
            destination: pl.clone(),
            source: pl.clone(),
            count_in: None,
            xml_decl: HirXmlDeclMode::Omit,
            attr_mode: HirXmlAttrMode::ElementsOnly,
            dpc_comma: HirDecimalCommaMode::Period,
            namespace: None,
            namespace_prefix: None,
            name_overrides: Vec::new(),
            type_overrides: Vec::new(),
            field_suppress: Vec::new(),
            generic_suppress: Vec::new(),
            on_exception: Vec::new(),
            not_on_exception: Vec::new(),
            span: sp,
        })),
        HirM20Stmt::XmlParse(Box::new(HirXmlParseStmt {
            source: ex.clone(),
            encoding_ccsid: None,
            validating_schema: None,
            stream_mode: HirXmlStreamMode::Xmlss,
            proc_start: ProcedureId::new(0),
            proc_end: ProcedureId::new(0),
            on_exception: Vec::new(),
            not_on_exception: Vec::new(),
            span: sp,
        })),
        HirM20Stmt::JsonGenerate(Box::new(HirJsonGenerateStmt {
            destination: pl.clone(),
            source: pl.clone(),
            count_in: None,
            dpc_comma: HirDecimalCommaMode::Period,
            name_overrides: Vec::new(),
            field_suppress: Vec::new(),
            generic_suppress: Vec::new(),
            bool_fields: Vec::new(),
            on_exception: Vec::new(),
            not_on_exception: Vec::new(),
            span: sp,
        })),
        HirM20Stmt::JsonParse(Box::new(HirJsonParseStmt {
            source: ex.clone(),
            destination: pl.clone(),
            detail: HirJsonDetailMode::Standard,
            name_overrides: Vec::new(),
            suppressed_fields: Vec::new(),
            bool_fields: Vec::new(),
            on_exception: Vec::new(),
            not_on_exception: Vec::new(),
            span: sp,
        })),
        HirM20Stmt::OoInvoke(Box::new(HirOoInvokeStmt {
            receiver: HirOoReceiver::SelfRef,
            method_name: ex.clone(),
            args: Vec::new(),
            returning: None,
            span: sp,
        })),
        HirM20Stmt::OoBindSelfStorage {
            based_root: DataItemId::new(0),
            span: sp,
        },
        HirM20Stmt::OoSetRef(Box::new((pl, ex, sp))),
    ] {
        assert_eq!(std::hint::black_box(&st).span(), sp);
    }
}

/// Verifies `HirM20Expr::span` and `HirProgramFormatting::default`.
#[test]
fn m20_expr_span_and_formatting_default_coverage() {
    use coblang_hir::{
        HirConstValue, HirExpr, HirFigurative, HirM20Expr, HirOoInlineInvokeExpr, HirOoReceiver,
        HirProgramFormatting, HirType, JustifiedSpec,
    };

    let fmt = std::hint::black_box(HirProgramFormatting::default());
    assert_eq!(fmt.decimal_char, b'.');
    let sp = SourceSpan::new(
        FileId::new(4),
        ByteOffset::new(20),
        ByteLength::new(10),
        ExpansionId::ROOT,
    );
    let ty = HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Left,
    };
    let ex = HirExpr::Const {
        value: HirConstValue::Figurative(HirFigurative::Space),
        span: sp,
    };
    for me in [
        HirM20Expr::OoSelf { span: sp },
        HirM20Expr::OoInlineInvoke(Box::new(HirOoInlineInvokeExpr {
            receiver: HirOoReceiver::SelfRef,
            method_name: ex,
            args: Vec::new(),
            return_ty: ty,
            span: sp,
        })),
    ] {
        assert_eq!(std::hint::black_box(&me).span(), sp);
    }
}
