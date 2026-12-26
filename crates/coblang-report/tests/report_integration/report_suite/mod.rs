//! Modularized integration tests for `report_suite`.

use coblang_common::{CoblangError, DigitCount, LevelNumber, Result, ScaleFactor};
use coblang_decimal::FixedDecimal;
use coblang_hir::{BlankZeroSpec, HirType, JustifiedSpec, NumericSignSpec, PicEditOp, Signedness};
use coblang_pic::MoveFieldDesc;
use coblang_report::{
    ColumnPositionSpec, ConditionId, ControlDef, ControlKind, ControlLevelIndex, FieldFormatter,
    FieldId, FieldValue, FlatReportEntry, GenerateTarget, GroupIndicatePolicy, ItemValueSource,
    LinePositionSpec, MemoryReportEnv, NextGroupSpec, PageBreakStyle, PageLimits, PresentWhenSpec,
    RenderFormat, ReportDesc, ReportEnv, ReportFieldItem, ReportGroupDesc, ReportGroupKind,
    ReportHookContext, ReportLifecycleState, ReportLine, ReportLineAdvancing, ReportNode,
    ReportState, ReportSubGroup, SumAddend, SumCounterDesc, SumCounterId, SumUponFilter,
    build_group_from_flat_entries, render_lines_to_bytes, write_rendered_lines,
};
use std::io::{self, Write};

/// Child test slice `report_groups_and_cf_formatting`.
mod report_groups_and_cf_formatting;
/// Child test slice `report_suppression_and_faults`.
mod report_suppression_and_faults;

/// Mock writer that fails either on `write` or on `flush` to cover all I/O error branches.
struct MockWriter {
    /// Fail immediately during `write`.
    fail_on_write: bool,
    /// Fail during `flush`.
    fail_on_flush: bool,
}

impl Write for MockWriter {
    /// Writes `buf` or injects a synthetic I/O failure.
    ///
    /// # Arguments
    ///
    /// * `buf` - Test `&[u8]` buf argument.
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.fail_on_write {
            return Err(io::Error::other("injected write failure"));
        }
        Ok(buf.len())
    }

    /// Flushes or injects a synthetic I/O failure.
    fn flush(&mut self) -> io::Result<()> {
        if self.fail_on_flush {
            return Err(io::Error::other("injected flush failure"));
        }
        Ok(())
    }
}

/// Custom [`ReportEnv`] exercising `ReportHookContext` inspection, `SUPPRESS PRINTING`, and hook errors.
struct HookProbeEnv {
    /// Behavior selector (`1` = suppress printing, `2` = return error).
    mode: u8,
}

impl ReportEnv for HookProbeEnv {
    /// Returns an empty raw [`FieldValue`].
    ///
    /// # Arguments
    ///
    /// * `_field_id` - Test `FieldId` field id argument.
    fn read_field(&self, _field_id: FieldId) -> Result<FieldValue> {
        Ok(FieldValue::raw(b""))
    }

    /// No-op control restoration.
    ///
    /// # Arguments
    ///
    /// * `_field_id` - Test `FieldId` field id argument.
    /// * `_bytes` - Test `&[u8]` bytes argument.
    fn write_control_bytes(&mut self, _field_id: FieldId, _bytes: &[u8]) -> Result<()> {
        Ok(())
    }

    /// Always returns `true`.
    ///
    /// # Arguments
    ///
    /// * `_condition_id` - Test `ConditionId` condition id argument.
    fn eval_condition(&self, _condition_id: ConditionId) -> Result<bool> {
        Ok(true)
    }

    /// Exercises `ReportHookContext` getters, `set_page_counter`, `suppress_printing`, and hook errors.
    ///
    /// # Arguments
    ///
    /// * `ctx` - Test `&mut ReportHookContext<'_>` ctx argument.
    fn before_reporting(&mut self, ctx: &mut ReportHookContext<'_>) -> Result<()> {
        assert_eq!(ctx.report_name(), "MIN-REP");
        assert_eq!(ctx.group_name(), Some("DET-1"));
        assert_eq!(ctx.group_kind(), ReportGroupKind::Detail);
        assert_eq!(ctx.line_counter(), 0);
        if self.mode == 1 {
            assert_eq!(ctx.page_counter(), 1);
            ctx.set_page_counter(5);
            assert_eq!(ctx.page_counter(), 5);
        }
        assert!(!ctx.is_suppressed());
        assert!(ctx.sum_counter(SumCounterId::new(9)).is_err());
        if self.mode == 1 {
            ctx.suppress_printing();
            assert!(ctx.is_suppressed());
        } else if self.mode == 2 {
            return Err(CoblangError::ReportEngine {
                report_name: String::from("MIN-REP"),
                message: String::from("user hook failure"),
            });
        }
        Ok(())
    }
}

/// Helper constructing an elementary printable literal item at `col` with optional `line`.
///
/// # Arguments
///
/// * `line` - Test `Option<LinePositionSpec>` line argument.
/// * `col` - Test `u32` col argument.
/// * `text` - Test `&[u8]` text argument.
fn lit_item(line: Option<LinePositionSpec>, col: u32, text: &[u8]) -> ReportNode {
    ReportNode::Elementary(ReportFieldItem {
        name: None,
        line,
        column: Some(ColumnPositionSpec::Absolute(col)),
        source: Some(ItemValueSource::Literal(text.to_vec())),
        formatter: FieldFormatter::RawBytes,
        group_indicate: GroupIndicatePolicy::AlwaysDisplay,
        present_when: PresentWhenSpec::Always,
    })
}

/// Helper constructing an elementary printable `SOURCE` field item at `col`.
///
/// # Arguments
///
/// * `line` - Test `Option<LinePositionSpec>` line argument.
/// * `col` - Test `u32` col argument.
/// * `fid` - Test `FieldId` fid argument.
/// * `indicate` - Test `GroupIndicatePolicy` indicate argument.
const fn src_item(
    line: Option<LinePositionSpec>,
    col: u32,
    fid: FieldId,
    indicate: GroupIndicatePolicy,
) -> ReportNode {
    ReportNode::Elementary(ReportFieldItem {
        name: None,
        line,
        column: Some(ColumnPositionSpec::Absolute(col)),
        source: Some(ItemValueSource::SourceField(fid)),
        formatter: FieldFormatter::RawBytes,
        group_indicate: indicate,
        present_when: PresentWhenSpec::Always,
    })
}

/// Helper constructing a minimal valid `ReportDesc` with one `DETAIL` group.
fn minimal_valid_desc() -> ReportDesc {
    ReportDesc {
        report_name: String::from("MIN-REP"),
        code_prefix: Vec::new(),
        page_limits: PageLimits::try_new(60, None, None, None, None).ok(),
        controls: Vec::new(),
        groups: vec![ReportGroupDesc {
            name: Some(String::from("DET-1")),
            kind: ReportGroupKind::Detail,
            line: Some(LinePositionSpec::relative(1)),
            next_group: None,
            present_when: PresentWhenSpec::Always,
            children: vec![lit_item(None, 1, b"ROW")],
        }],
        sum_counters: Vec::new(),
    }
}

/// Builds a 4-line fixture covering initial skip, overprint, multi-line advance, and page break.
fn sample_render_lines() -> Vec<ReportLine> {
    vec![
        ReportLine {
            page_number: 1,
            line_number: 2,
            advancing: ReportLineAdvancing::InitialLine { skip_before: 1 },
            group_kind: ReportGroupKind::PageHeading,
            code_prefix: b"R1".to_vec(),
            content: b"HEAD".to_vec(),
        },
        ReportLine {
            page_number: 1,
            line_number: 2,
            advancing: ReportLineAdvancing::SamePage { lines_down: 0 },
            group_kind: ReportGroupKind::Detail,
            code_prefix: b"R1".to_vec(),
            content: b"OVER".to_vec(),
        },
        ReportLine {
            page_number: 1,
            line_number: 4,
            advancing: ReportLineAdvancing::SamePage { lines_down: 2 },
            group_kind: ReportGroupKind::Detail,
            code_prefix: b"R1".to_vec(),
            content: b"BODY".to_vec(),
        },
        ReportLine {
            page_number: 2,
            line_number: 2,
            advancing: ReportLineAdvancing::NewPage { skip_before: 1 },
            group_kind: ReportGroupKind::PageHeading,
            code_prefix: b"R1".to_vec(),
            content: b"P2".to_vec(),
        },
    ]
}

/// Helper constructing a `01`-level `ReportGroupDesc` with `Always` visibility and no `NEXT GROUP`.
///
/// # Arguments
///
/// * `name` - Test `Option<&str>` name argument.
/// * `kind` - Test `ReportGroupKind` kind argument.
/// * `line` - Test `Option<LinePositionSpec>` line argument.
/// * `children` - Test `Vec<ReportNode>` children argument.
fn simple_grp(
    name: Option<&str>,
    kind: ReportGroupKind,
    line: Option<LinePositionSpec>,
    children: Vec<ReportNode>,
) -> ReportGroupDesc {
    ReportGroupDesc {
        name: name.map(String::from),
        kind,
        line,
        next_group: None,
        present_when: PresentWhenSpec::Always,
        children,
    }
}

/// Builds the heading and detail groups for `SALES-REP`.
fn sales_heading_and_detail_groups() -> Vec<ReportGroupDesc> {
    let (f_dept, f_team, f_item, f_amt, f_bonus) = (
        FieldId::new(1),
        FieldId::new(2),
        FieldId::new(3),
        FieldId::new(4),
        FieldId::new(5),
    );
    let (l_fin, l_dept, l_team) = (
        ControlLevelIndex::new(0),
        ControlLevelIndex::new(1),
        ControlLevelIndex::new(2),
    );
    let rel1 = Some(LinePositionSpec::relative(1));
    let pg_elem = ReportNode::Elementary(ReportFieldItem {
        name: None,
        line: None,
        column: Some(ColumnPositionSpec::Relative(1)),
        source: Some(ItemValueSource::PageCounter),
        formatter: FieldFormatter::RawBytes,
        group_indicate: GroupIndicatePolicy::AlwaysDisplay,
        present_when: PresentWhenSpec::Always,
    });
    vec![
        simple_grp(
            Some("RH-GRP"),
            ReportGroupKind::ReportHeading,
            Some(LinePositionSpec::Absolute(1)),
            vec![lit_item(None, 1, b"=== SALES ===")],
        ),
        simple_grp(
            Some("PH-GRP"),
            ReportGroupKind::PageHeading,
            Some(LinePositionSpec::Absolute(2)),
            vec![lit_item(None, 1, b"PG:"), pg_elem],
        ),
        simple_grp(
            Some("CH-FINAL"),
            ReportGroupKind::ControlHeading(l_fin),
            rel1,
            vec![lit_item(None, 1, b"START-ALL")],
        ),
        simple_grp(
            Some("CH-DEPT"),
            ReportGroupKind::ControlHeading(l_dept),
            rel1,
            vec![
                lit_item(None, 1, b"DEPT="),
                src_item(None, 6, f_dept, GroupIndicatePolicy::AlwaysDisplay),
            ],
        ),
        simple_grp(
            Some("CH-TEAM"),
            ReportGroupKind::ControlHeading(l_team),
            rel1,
            vec![
                lit_item(None, 1, b"TEAM="),
                src_item(None, 6, f_team, GroupIndicatePolicy::AlwaysDisplay),
            ],
        ),
        simple_grp(
            Some("DET-MAIN"),
            ReportGroupKind::Detail,
            rel1,
            vec![
                src_item(None, 1, f_dept, GroupIndicatePolicy::GroupIndicate),
                src_item(None, 5, f_item, GroupIndicatePolicy::AlwaysDisplay),
                src_item(None, 10, f_amt, GroupIndicatePolicy::AlwaysDisplay),
            ],
        ),
        simple_grp(
            Some("DET-BONUS"),
            ReportGroupKind::Detail,
            rel1,
            vec![
                lit_item(None, 1, b"BNS"),
                src_item(None, 5, f_bonus, GroupIndicatePolicy::AlwaysDisplay),
            ],
        ),
    ]
}

/// Builds the footing groups (`CF`, `PF`, `RF`) for `SALES-REP`.
fn sales_footing_groups() -> Vec<ReportGroupDesc> {
    let (f_dept, f_team) = (FieldId::new(1), FieldId::new(2));
    let (s_team, s_dept, s_run, s_bonus) = (
        SumCounterId::new(0),
        SumCounterId::new(1),
        SumCounterId::new(2),
        SumCounterId::new(3),
    );
    let (l_fin, l_dept, l_team) = (
        ControlLevelIndex::new(0),
        ControlLevelIndex::new(1),
        ControlLevelIndex::new(2),
    );
    let sum_elem = |col: u32, sid: SumCounterId| {
        ReportNode::Elementary(ReportFieldItem {
            name: None,
            line: None,
            column: Some(ColumnPositionSpec::Absolute(col)),
            source: Some(ItemValueSource::SumCounter(sid)),
            formatter: FieldFormatter::RawBytes,
            group_indicate: GroupIndicatePolicy::AlwaysDisplay,
            present_when: PresentWhenSpec::Always,
        })
    };
    let rel1 = Some(LinePositionSpec::relative(1));
    vec![
        simple_grp(
            Some("CF-TEAM"),
            ReportGroupKind::ControlFooting(l_team),
            rel1,
            vec![
                lit_item(None, 1, b"CF-T:"),
                src_item(None, 6, f_team, GroupIndicatePolicy::AlwaysDisplay),
                sum_elem(9, s_team),
            ],
        ),
        simple_grp(
            Some("CF-DEPT"),
            ReportGroupKind::ControlFooting(l_dept),
            rel1,
            vec![
                lit_item(None, 1, b"CF-D:"),
                src_item(None, 6, f_dept, GroupIndicatePolicy::AlwaysDisplay),
                sum_elem(9, s_dept),
                sum_elem(14, s_run),
            ],
        ),
        simple_grp(
            Some("CF-FINAL"),
            ReportGroupKind::ControlFooting(l_fin),
            rel1,
            vec![
                lit_item(None, 1, b"GRAND="),
                sum_elem(7, s_run),
                lit_item(None, 12, b"BN="),
                sum_elem(15, s_bonus),
            ],
        ),
        simple_grp(
            Some("PF-GRP"),
            ReportGroupKind::PageFooting,
            Some(LinePositionSpec::Absolute(19)),
            vec![lit_item(None, 1, b"--PF--")],
        ),
        simple_grp(
            Some("RF-GRP"),
            ReportGroupKind::ReportFooting,
            Some(LinePositionSpec::Absolute(20)),
            vec![lit_item(None, 1, b"=== END ===")],
        ),
    ]
}

/// Builds the multi-level `SALES-REP` descriptor (`CONTROLS ARE FINAL DEPT TEAM`, rolling & `UPON` sums).
///
/// # Errors
///
/// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
fn build_sales_report_desc() -> Result<ReportDesc> {
    let (f_dept, f_team, f_amt, f_bonus) = (
        FieldId::new(1),
        FieldId::new(2),
        FieldId::new(4),
        FieldId::new(5),
    );
    let (s_team, s_dept, s_run, s_bonus) = (
        SumCounterId::new(0),
        SumCounterId::new(1),
        SumCounterId::new(2),
        SumCounterId::new(3),
    );
    let (l_fin, l_dept, l_team) = (
        ControlLevelIndex::new(0),
        ControlLevelIndex::new(1),
        ControlLevelIndex::new(2),
    );
    let mut groups = sales_heading_and_detail_groups();
    groups.extend(sales_footing_groups());
    Ok(ReportDesc {
        report_name: String::from("SALES-REP"),
        code_prefix: Vec::new(),
        page_limits: Some(PageLimits::try_new(
            20,
            Some(1),
            Some(3),
            Some(14),
            Some(18),
        )?),
        controls: vec![
            ControlDef::final_control(),
            ControlDef::field("DEPT", f_dept),
            ControlDef::field("TEAM", f_team),
        ],
        groups,
        sum_counters: vec![
            SumCounterDesc {
                id: s_team,
                name: Some(String::from("S-TEAM")),
                owner_control_level: l_team,
                reset_level: l_team,
                addends: vec![SumAddend::SourceField(f_amt)],
                upon: SumUponFilter::AllGenerations,
            },
            SumCounterDesc {
                id: s_dept,
                name: Some(String::from("S-DEPT")),
                owner_control_level: l_dept,
                reset_level: l_dept,
                addends: vec![SumAddend::RollingCounter(s_team)],
                upon: SumUponFilter::AllGenerations,
            },
            SumCounterDesc {
                id: s_run,
                name: Some(String::from("S-RUN")),
                owner_control_level: l_dept,
                reset_level: l_fin,
                addends: vec![SumAddend::SourceField(f_amt)],
                upon: SumUponFilter::AllGenerations,
            },
            SumCounterDesc {
                id: s_bonus,
                name: Some(String::from("S-BONUS")),
                owner_control_level: l_fin,
                reset_level: l_fin,
                addends: vec![SumAddend::SourceField(f_bonus)],
                upon: SumUponFilter::NamedDetails(vec![String::from("DET-BONUS")]),
            },
        ],
    })
}

/// Constructs a single formatted elementary [`ReportNode`] for `FULL-FMT` tests.
///
/// # Arguments
///
/// * `col` - Horizontal column placement.
/// * `src` - Optional value source.
/// * `fmt` - Field formatter specification.
/// * `pw` - `PRESENT WHEN` predicate.
const fn fmt_elem_node(
    col: ColumnPositionSpec,
    src: Option<ItemValueSource>,
    fmt: FieldFormatter,
    pw: PresentWhenSpec,
) -> ReportNode {
    ReportNode::Elementary(ReportFieldItem {
        name: None,
        line: None,
        column: Some(col),
        source: src,
        formatter: fmt,
        group_indicate: GroupIndicatePolicy::AlwaysDisplay,
        present_when: pw,
    })
}

/// Builds the 7 elementary items inside `FULL-FMT`'s `DETAIL` subgroup.
///
/// # Arguments
///
/// * `pic_num` - Numeric-edited `MoveFieldDesc`.
/// * `pic_alpha` - Alphanumeric `MoveFieldDesc`.
fn full_formatter_detail_items(
    pic_num: &MoveFieldDesc,
    pic_alpha: &MoveFieldDesc,
) -> Vec<ReportNode> {
    let (f_num, f_txt) = (FieldId::new(2), FieldId::new(3));
    let abs = ColumnPositionSpec::Absolute;
    vec![
        fmt_elem_node(
            abs(1),
            None,
            FieldFormatter::RawBytes,
            PresentWhenSpec::Always,
        ),
        fmt_elem_node(
            abs(2),
            None,
            FieldFormatter::FixedWidthAlpha {
                width: 2,
                justified: JustifiedSpec::Left,
                space_byte: b'.',
            },
            PresentWhenSpec::Always,
        ),
        fmt_elem_node(
            abs(4),
            None,
            FieldFormatter::Picture {
                byte_len: 2,
                desc: pic_alpha.clone(),
            },
            PresentWhenSpec::Always,
        ),
        fmt_elem_node(
            abs(6),
            Some(ItemValueSource::SourceField(f_txt)),
            FieldFormatter::FixedWidthAlpha {
                width: 4,
                justified: JustifiedSpec::Right,
                space_byte: b' ',
            },
            PresentWhenSpec::Always,
        ),
        fmt_elem_node(
            abs(11),
            Some(ItemValueSource::LineCounter),
            FieldFormatter::Picture {
                byte_len: 3,
                desc: pic_num.clone(),
            },
            PresentWhenSpec::Always,
        ),
        fmt_elem_node(
            abs(15),
            Some(ItemValueSource::DecimalLiteral(FixedDecimal::from_i64(9))),
            FieldFormatter::Picture {
                byte_len: 3,
                desc: pic_num.clone(),
            },
            PresentWhenSpec::Always,
        ),
        fmt_elem_node(
            abs(19),
            Some(ItemValueSource::LineCounter),
            FieldFormatter::RawBytes,
            PresentWhenSpec::FieldNonZero(f_num),
        ),
    ]
}

/// Builds the `DETAIL` group for `FULL-FMT` exercising blank formatters, justification, and `PRESENT WHEN`.
///
/// # Arguments
///
/// * `pic_num` - Numeric-edited `MoveFieldDesc`.
/// * `pic_alpha` - Alphanumeric `MoveFieldDesc`.
fn build_full_formatter_detail(
    pic_num: &MoveFieldDesc,
    pic_alpha: &MoveFieldDesc,
) -> ReportGroupDesc {
    let (f_flag, f_num, cond_1) = (FieldId::new(1), FieldId::new(2), ConditionId::new(1));
    ReportGroupDesc {
        name: Some(String::from("DET")),
        kind: ReportGroupKind::Detail,
        line: None,
        next_group: Some(NextGroupSpec::Relative(2)),
        present_when: PresentWhenSpec::All(vec![
            PresentWhenSpec::Condition(cond_1),
            PresentWhenSpec::Not(Box::new(PresentWhenSpec::FieldEquals {
                field: f_flag,
                expected: b"SKIP".to_vec(),
            })),
        ]),
        children: vec![
            ReportNode::SubGroup(ReportSubGroup {
                name: None,
                line: Some(LinePositionSpec::relative(1)),
                present_when: PresentWhenSpec::Any(vec![
                    PresentWhenSpec::FieldEquals {
                        field: f_flag,
                        expected: b"SHOW".to_vec(),
                    },
                    PresentWhenSpec::FieldNonZero(f_num),
                ]),
                children: full_formatter_detail_items(pic_num, pic_alpha),
            }),
            ReportNode::SubGroup(ReportSubGroup {
                name: None,
                line: Some(LinePositionSpec::relative(1)),
                present_when: PresentWhenSpec::Any(Vec::new()),
                children: vec![lit_item(None, 1, b"NEVER")],
            }),
        ],
    }
}

/// Builds the 4 elementary items inside `FULL-FMT`'s `CONTROL FOOTING FINAL` group.
///
/// # Arguments
///
/// * `pic_num` - Numeric-edited `MoveFieldDesc`.
/// * `pic_alpha` - Alphanumeric `MoveFieldDesc`.
fn full_formatter_cf_items(pic_num: MoveFieldDesc, pic_alpha: MoveFieldDesc) -> Vec<ReportNode> {
    let (f_num, f_txt, sum_0) = (FieldId::new(2), FieldId::new(3), SumCounterId::new(0));
    let abs = ColumnPositionSpec::Absolute;
    vec![
        fmt_elem_node(
            abs(1),
            Some(ItemValueSource::SumCounter(sum_0)),
            FieldFormatter::Picture {
                byte_len: 3,
                desc: pic_num.clone(),
            },
            PresentWhenSpec::Always,
        ),
        fmt_elem_node(
            abs(5),
            Some(ItemValueSource::DecimalLiteral(FixedDecimal::from_i64(7))),
            FieldFormatter::RawBytes,
            PresentWhenSpec::Always,
        ),
        fmt_elem_node(
            abs(7),
            Some(ItemValueSource::SourceField(f_num)),
            FieldFormatter::Picture {
                byte_len: 3,
                desc: pic_num,
            },
            PresentWhenSpec::Always,
        ),
        fmt_elem_node(
            abs(11),
            Some(ItemValueSource::SourceField(f_txt)),
            FieldFormatter::Picture {
                byte_len: 4,
                desc: pic_alpha,
            },
            PresentWhenSpec::Always,
        ),
    ]
}

/// Builds a descriptor exercising `Picture`, `FixedWidthAlpha`, `PRESENT WHEN` combinators, and `RF` before `PF`.
///
/// # Errors
///
/// Returns `CoblangError` if `try_new` or a downstream fallible operation fails.
fn build_full_formatter_desc() -> Result<ReportDesc> {
    let (f_num, sum_0) = (FieldId::new(2), SumCounterId::new(0));
    let pic_num = MoveFieldDesc::standard_gnu(HirType::NumericEdited {
        byte_len: 3,
        digits: DigitCount::try_new(3)?,
        scale: ScaleFactor::try_new(0)?,
        sign_capability: Signedness::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
        edit_ops: vec![
            PicEditOp::ZeroSuppressSpace,
            PicEditOp::ZeroSuppressSpace,
            PicEditOp::DigitSlot,
        ],
    });
    let pic_alpha = MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
        byte_len: 4,
        justified: JustifiedSpec::Left,
    });
    let mut cover = simple_grp(
        Some("COVER"),
        ReportGroupKind::ReportHeading,
        Some(LinePositionSpec::Absolute(2)),
        vec![lit_item(None, 1, b"COVER PAGE")],
    );
    cover.next_group = Some(NextGroupSpec::NextPage);
    let det = build_full_formatter_detail(&pic_num, &pic_alpha);
    let cf_items = full_formatter_cf_items(pic_num.clone(), pic_alpha.clone());
    let ph_items = vec![
        fmt_elem_node(
            ColumnPositionSpec::Absolute(1),
            Some(ItemValueSource::Literal(b"HDR".to_vec())),
            FieldFormatter::Picture {
                byte_len: 4,
                desc: pic_alpha,
            },
            PresentWhenSpec::Always,
        ),
        fmt_elem_node(
            ColumnPositionSpec::Relative(1),
            Some(ItemValueSource::PageCounter),
            FieldFormatter::Picture {
                byte_len: 3,
                desc: pic_num,
            },
            PresentWhenSpec::Always,
        ),
    ];
    Ok(ReportDesc {
        report_name: String::from("FULL-FMT"),
        code_prefix: Vec::new(),
        page_limits: Some(PageLimits::try_new(
            12,
            Some(1),
            Some(3),
            Some(8),
            Some(10),
        )?),
        controls: vec![ControlDef::final_control()],
        groups: vec![
            cover,
            simple_grp(
                None,
                ReportGroupKind::PageHeading,
                Some(LinePositionSpec::Absolute(1)),
                ph_items,
            ),
            det,
            simple_grp(
                None,
                ReportGroupKind::ControlFooting(ControlLevelIndex::ZERO),
                Some(LinePositionSpec::relative(1)),
                cf_items,
            ),
            simple_grp(
                None,
                ReportGroupKind::PageFooting,
                Some(LinePositionSpec::Absolute(12)),
                vec![lit_item(None, 1, b"PF12")],
            ),
            simple_grp(
                None,
                ReportGroupKind::ReportFooting,
                Some(LinePositionSpec::Absolute(11)),
                vec![lit_item(None, 1, b"RF11")],
            ),
        ],
        sum_counters: vec![SumCounterDesc {
            id: sum_0,
            name: None,
            owner_control_level: ControlLevelIndex::ZERO,
            reset_level: ControlLevelIndex::ZERO,
            addends: vec![SumAddend::SourceField(f_num)],
            upon: SumUponFilter::AllGenerations,
        }],
    })
}

/// Step-counting [`ReportEnv`] wrapper around [`MemoryReportEnv`] that injects a fault at `fail_at`.
struct FaultyReportEnv {
    /// Underlying data/condition bindings.
    inner: MemoryReportEnv,
    /// Zero-based call ordinal at which to fail.
    fail_at: usize,
    /// Mutable call counter incremented on every `ReportEnv` query/mutation.
    step: std::cell::Cell<usize>,
}

impl FaultyReportEnv {
    /// Advances `self.step` and returns an injected error when `cur == self.fail_at`.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::ReportEngine`] when the configured fault step is reached.
    fn tick(&self) -> Result<()> {
        let cur = self.step.get();
        self.step.set(cur + 1);
        if cur == self.fail_at {
            return Err(CoblangError::ReportEngine {
                report_name: String::from("FAULT-SWEEP"),
                message: format!("injected env fault at step {cur}"),
            });
        }
        Ok(())
    }
}

impl ReportEnv for FaultyReportEnv {
    /// Injects a fault or forwards `read_field` to `self.inner`.
    ///
    /// # Arguments
    ///
    /// * `field_id` - Requested [`FieldId`].
    fn read_field(&self, field_id: FieldId) -> Result<FieldValue> {
        self.tick()?;
        self.inner.read_field(field_id)
    }

    /// Injects a fault or forwards `write_control_bytes` to `self.inner`.
    ///
    /// # Arguments
    ///
    /// * `field_id` - Control [`FieldId`].
    /// * `bytes` - Control bytes to restore.
    fn write_control_bytes(&mut self, field_id: FieldId, bytes: &[u8]) -> Result<()> {
        self.tick()?;
        self.inner.write_control_bytes(field_id, bytes)
    }

    /// Injects a fault or forwards `eval_condition` to `self.inner`.
    ///
    /// # Arguments
    ///
    /// * `condition_id` - Condition handle.
    fn eval_condition(&self, condition_id: ConditionId) -> Result<bool> {
        self.tick()?;
        self.inner.eval_condition(condition_id)
    }

    /// Forwards `before_reporting` to `self.inner`.
    ///
    /// # Arguments
    ///
    /// * `ctx` - Declarative hook context.
    fn before_reporting(&mut self, ctx: &mut ReportHookContext<'_>) -> Result<()> {
        self.inner.before_reporting(ctx)
    }
}

/// Builds the nested `REPORT HEADING` sub-group tree for [`build_fault_sweep_report_desc`].
fn build_fault_sweep_rh_node() -> ReportNode {
    let c_ok = ConditionId::new(1);
    let complex_pw = PresentWhenSpec::All(vec![PresentWhenSpec::Any(vec![
        PresentWhenSpec::Not(Box::new(PresentWhenSpec::FieldEquals {
            field: FieldId::new(4),
            expected: b"OK".to_vec(),
        })),
        PresentWhenSpec::FieldNonZero(FieldId::new(5)),
    ])]);
    let rh_leaf = ReportNode::Elementary(ReportFieldItem {
        name: None,
        line: None,
        column: Some(ColumnPositionSpec::Absolute(1)),
        source: Some(ItemValueSource::SourceField(FieldId::new(3))),
        formatter: FieldFormatter::FixedWidthAlpha {
            width: 4,
            justified: JustifiedSpec::Left,
            space_byte: b' ',
        },
        group_indicate: GroupIndicatePolicy::AlwaysDisplay,
        present_when: complex_pw,
    });
    let rh_inner = ReportNode::SubGroup(ReportSubGroup {
        name: None,
        line: Some(LinePositionSpec::Absolute(1)),
        present_when: PresentWhenSpec::Condition(c_ok),
        children: vec![rh_leaf],
    });
    ReportNode::SubGroup(ReportSubGroup {
        name: None,
        line: None,
        present_when: PresentWhenSpec::Condition(c_ok),
        children: vec![rh_inner],
    })
}

/// Builds a multi-control paged [`ReportDesc`] exercising all `PRESENT WHEN`, sub-group, and page-break paths.
///
/// # Arguments
///
/// * `rf_line` - Absolute 1-based line number for `REPORT FOOTING` (`7` < `PF`, or `10` > `PF`).
///
/// # Errors
///
/// Returns `CoblangError` if `PageLimits::try_new` or `DigitCount::try_new` fails.
fn build_fault_sweep_report_desc(rf_line: u32) -> Result<ReportDesc> {
    let lim = PageLimits::try_new(10, Some(1), Some(3), Some(5), Some(8))?;
    let c_ok = ConditionId::new(1);
    let f_ctrl = FieldId::new(1);
    let f_amt = FieldId::new(2);
    let z2 = MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
        digits: DigitCount::try_new(2)?,
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
    });
    let mut cf_grp = simple_grp(
        None,
        ReportGroupKind::ControlFooting(ControlLevelIndex::new(1)),
        Some(LinePositionSpec::relative(1)),
        vec![lit_item(None, 1, b"CF")],
    );
    cf_grp.next_group = Some(NextGroupSpec::NextPage);
    cf_grp.present_when = PresentWhenSpec::Condition(c_ok);
    let mk_cond_grp = |kind: ReportGroupKind, line: LinePositionSpec, children: Vec<ReportNode>| {
        let mut g = simple_grp(None, kind, Some(line), children);
        g.present_when = PresentWhenSpec::Condition(c_ok);
        g
    };
    let det_item = ReportNode::Elementary(ReportFieldItem {
        name: None,
        line: None,
        column: Some(ColumnPositionSpec::Absolute(1)),
        source: Some(ItemValueSource::SourceField(f_amt)),
        formatter: FieldFormatter::Picture {
            byte_len: 2,
            desc: z2,
        },
        group_indicate: GroupIndicatePolicy::AlwaysDisplay,
        present_when: PresentWhenSpec::Condition(c_ok),
    });
    Ok(ReportDesc {
        report_name: String::from("FAULT-SWEEP"),
        code_prefix: Vec::new(),
        page_limits: Some(lim),
        controls: vec![
            ControlDef::final_control(),
            ControlDef::field("DEPT", f_ctrl),
        ],
        groups: vec![
            ReportGroupDesc {
                name: None,
                kind: ReportGroupKind::ReportHeading,
                line: None,
                next_group: None,
                present_when: PresentWhenSpec::Condition(c_ok),
                children: vec![build_fault_sweep_rh_node()],
            },
            mk_cond_grp(
                ReportGroupKind::PageHeading,
                LinePositionSpec::Absolute(2),
                vec![lit_item(None, 1, b"PH")],
            ),
            mk_cond_grp(
                ReportGroupKind::ControlHeading(ControlLevelIndex::new(1)),
                LinePositionSpec::Absolute(3),
                vec![lit_item(None, 1, b"CH")],
            ),
            simple_grp(
                Some("D"),
                ReportGroupKind::Detail,
                Some(LinePositionSpec::relative(1)),
                vec![det_item],
            ),
            cf_grp,
            mk_cond_grp(
                ReportGroupKind::PageFooting,
                LinePositionSpec::Absolute(9),
                vec![lit_item(None, 1, b"PF")],
            ),
            mk_cond_grp(
                ReportGroupKind::ReportFooting,
                LinePositionSpec::Absolute(rf_line),
                vec![lit_item(None, 1, b"RF")],
            ),
        ],
        sum_counters: vec![SumCounterDesc {
            id: SumCounterId::new(0),
            name: None,
            owner_control_level: ControlLevelIndex::new(1),
            reset_level: ControlLevelIndex::new(1),
            addends: vec![SumAddend::SourceField(f_amt)],
            upon: SumUponFilter::AllGenerations,
        }],
    })
}

/// Verifies identifier newtypes, `ControlDef`, `ReportGroupKind`, and positioning spec constructors.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn domain_newtypes_and_positioning_specs() -> Result<()> {
    let fid = FieldId::new(7);
    assert_eq!(fid.as_u32(), 7);
    let sid = SumCounterId::new(3);
    assert_eq!((sid.as_u32(), sid.as_usize()), (3, 3));
    let cid = ConditionId::new(11);
    assert_eq!(cid.as_u32(), 11);

    let cli = ControlLevelIndex::new(2);
    assert_eq!((cli.as_u16(), cli.as_usize()), (2, 2));
    assert_eq!(ControlLevelIndex::ZERO.as_u16(), 0);
    assert_eq!(ControlLevelIndex::try_from_usize(5)?.as_u16(), 5);
    assert!(ControlLevelIndex::try_from_usize(usize::from(u16::MAX) + 1).is_err());

    assert_eq!(ControlDef::final_control().kind, ControlKind::Final);
    assert_eq!(
        ControlDef::field("WS-DEPT", fid).kind,
        ControlKind::DataField(fid)
    );

    let kinds = [
        (ReportGroupKind::ReportHeading, false, None, "RH"),
        (ReportGroupKind::PageHeading, false, None, "PH"),
        (ReportGroupKind::ControlHeading(cli), true, Some(cli), "CH"),
        (ReportGroupKind::Detail, true, None, "DE"),
        (ReportGroupKind::ControlFooting(cli), true, Some(cli), "CF"),
        (ReportGroupKind::PageFooting, false, None, "PF"),
        (ReportGroupKind::ReportFooting, false, None, "RF"),
    ];
    for (k, is_body, lvl, code) in kinds {
        assert_eq!(
            (k.is_body_group(), k.control_level(), k.short_code()),
            (is_body, lvl, code)
        );
    }

    assert!(LinePositionSpec::try_absolute(0).is_err());
    assert_eq!(
        LinePositionSpec::try_absolute(4)?,
        LinePositionSpec::Absolute(4)
    );
    assert!(LinePositionSpec::try_on_next_page(0).is_err());
    assert_eq!(
        LinePositionSpec::try_on_next_page(2)?,
        LinePositionSpec::OnNextPage(2)
    );
    assert_eq!(LinePositionSpec::relative(0), LinePositionSpec::Relative(0));

    assert!(ColumnPositionSpec::try_absolute(0).is_err());
    assert_eq!(
        ColumnPositionSpec::try_absolute(10)?,
        ColumnPositionSpec::Absolute(10)
    );
    assert_eq!(
        ColumnPositionSpec::relative(2),
        ColumnPositionSpec::Relative(2)
    );

    assert!(NextGroupSpec::try_absolute(0).is_err());
    assert_eq!(
        NextGroupSpec::try_absolute(12)?,
        NextGroupSpec::Absolute(12)
    );
    assert!(NextGroupSpec::try_relative(0).is_err());
    assert_eq!(NextGroupSpec::try_relative(3)?, NextGroupSpec::Relative(3));
    assert_eq!(NextGroupSpec::next_page(), NextGroupSpec::NextPage);
    Ok(())
}
