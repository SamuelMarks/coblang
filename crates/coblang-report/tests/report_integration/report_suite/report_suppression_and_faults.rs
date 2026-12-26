//! Split test slice `report_suppression_and_faults` for `report_suite`.

use super::*;

/// Verifies `NEXT GROUP` variants on paged reports (`Absolute`, `NextPage`, `RH` overlapping `PH`) and `RF ON NEXT PAGE`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn paged_next_group_and_rf_on_next_page() -> Result<()> {
    let mut env = MemoryReportEnv::new();
    let paged_ng = ReportDesc {
        report_name: String::from("PAGED-NG"),
        code_prefix: Vec::new(),
        page_limits: Some(PageLimits::try_new(10, Some(1), Some(3), Some(8), Some(9))?),
        controls: Vec::new(),
        groups: vec![
            ReportGroupDesc {
                name: None,
                kind: ReportGroupKind::ReportHeading,
                line: Some(LinePositionSpec::Absolute(1)),
                next_group: Some(NextGroupSpec::Relative(2)),
                present_when: PresentWhenSpec::Always,
                children: vec![lit_item(None, 1, b"RH")],
            },
            ReportGroupDesc {
                name: None,
                kind: ReportGroupKind::PageHeading,
                line: Some(LinePositionSpec::Absolute(1)),
                next_group: None,
                present_when: PresentWhenSpec::Always,
                children: vec![lit_item(None, 1, b"PH")],
            },
            ReportGroupDesc {
                name: Some(String::from("DA")),
                kind: ReportGroupKind::Detail,
                line: Some(LinePositionSpec::relative(1)),
                next_group: Some(NextGroupSpec::Absolute(6)),
                present_when: PresentWhenSpec::Always,
                children: vec![lit_item(None, 1, b"DA")],
            },
            ReportGroupDesc {
                name: Some(String::from("DB")),
                kind: ReportGroupKind::Detail,
                line: Some(LinePositionSpec::OnNextPage(4)),
                next_group: Some(NextGroupSpec::NextPage),
                present_when: PresentWhenSpec::Always,
                children: vec![lit_item(None, 1, b"DB")],
            },
            ReportGroupDesc {
                name: None,
                kind: ReportGroupKind::ReportFooting,
                line: Some(LinePositionSpec::OnNextPage(2)),
                next_group: None,
                present_when: PresentWhenSpec::Always,
                children: vec![lit_item(None, 1, b"RF-NP")],
            },
        ],
        sum_counters: Vec::new(),
    };
    let mut st = ReportState::try_new(paged_ng)?;
    st.initiate()?;
    st.generate(&GenerateTarget::DetailName(String::from("DA")), &mut env)?;
    st.generate(&GenerateTarget::DetailName(String::from("DA")), &mut env)?;
    st.generate(&GenerateTarget::DetailName(String::from("DB")), &mut env)?;
    st.generate(&GenerateTarget::DetailName(String::from("DA")), &mut env)?;
    st.terminate(&mut env)?;
    assert!(st.page_counter() >= 4);
    Ok(())
}

/// Verifies runtime overflow and non-monotonic line errors across `DE` and `RF`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn runtime_zone_overflow_and_non_monotonic_errors() -> Result<()> {
    let mut env = MemoryReportEnv::new();

    let too_tall_de = ReportDesc {
        report_name: String::from("TALL-DE"),
        code_prefix: Vec::new(),
        page_limits: Some(PageLimits::try_new(10, Some(1), Some(2), Some(3), Some(8))?),
        controls: Vec::new(),
        groups: vec![ReportGroupDesc {
            name: Some(String::from("D")),
            kind: ReportGroupKind::Detail,
            line: Some(LinePositionSpec::Absolute(5)),
            next_group: None,
            present_when: PresentWhenSpec::Always,
            children: vec![lit_item(None, 1, b"TOO-LOW")],
        }],
        sum_counters: Vec::new(),
    };
    let mut st_err = ReportState::try_new(too_tall_de)?;
    st_err.initiate()?;
    assert!(
        st_err
            .generate(&GenerateTarget::DetailIndex(0), &mut env)
            .is_err()
    );

    let unpaged_bad_de = ReportDesc {
        report_name: String::from("BAD-UNPAGED"),
        code_prefix: Vec::new(),
        page_limits: None,
        controls: Vec::new(),
        groups: vec![ReportGroupDesc {
            name: Some(String::from("D")),
            kind: ReportGroupKind::Detail,
            line: Some(LinePositionSpec::Absolute(2)),
            next_group: None,
            present_when: PresentWhenSpec::Always,
            children: vec![lit_item(None, 1, b"X")],
        }],
        sum_counters: Vec::new(),
    };
    let mut st_ub = ReportState::try_new(unpaged_bad_de)?;
    st_ub.initiate()?;
    st_ub.generate(&GenerateTarget::DetailIndex(0), &mut env)?;
    assert!(
        st_ub
            .generate(&GenerateTarget::DetailIndex(0), &mut env)
            .is_err()
    );

    let unpaged_bad_rf = ReportDesc {
        report_name: String::from("BAD-RF"),
        code_prefix: Vec::new(),
        page_limits: None,
        controls: Vec::new(),
        groups: vec![
            ReportGroupDesc {
                name: Some(String::from("D")),
                kind: ReportGroupKind::Detail,
                line: Some(LinePositionSpec::Absolute(5)),
                next_group: None,
                present_when: PresentWhenSpec::Always,
                children: vec![lit_item(None, 1, b"X")],
            },
            ReportGroupDesc {
                name: None,
                kind: ReportGroupKind::ReportFooting,
                line: Some(LinePositionSpec::Absolute(2)),
                next_group: None,
                present_when: PresentWhenSpec::Always,
                children: vec![lit_item(None, 1, b"RF")],
            },
        ],
        sum_counters: Vec::new(),
    };
    let mut st_urf = ReportState::try_new(unpaged_bad_rf)?;
    st_urf.initiate()?;
    st_urf.generate(&GenerateTarget::DetailIndex(0), &mut env)?;
    assert!(st_urf.terminate(&mut env).is_err());
    Ok(())
}

/// Verifies suppressed (`PRESENT WHEN` false / `SUPPRESS PRINTING`) and empty `RH`, `PH`, `PF`, `RF`, and summary pages.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn suppressed_and_empty_singleton_groups() -> Result<()> {
    let cond_false = ConditionId::new(1);
    let mut env = MemoryReportEnv::new();
    env.set_condition(cond_false, false);

    // 1. RH, PH, PF suppressed by hook; RF hidden by `PRESENT WHEN` false; plus a childless empty DE!
    let rd = ReportDesc {
        report_name: String::from("SUPP-ALL"),
        code_prefix: Vec::new(),
        page_limits: Some(PageLimits::try_new(10, Some(1), Some(3), Some(7), Some(8))?),
        controls: Vec::new(),
        groups: vec![
            simple_grp(
                Some("RH"),
                ReportGroupKind::ReportHeading,
                Some(LinePositionSpec::Absolute(1)),
                vec![lit_item(None, 1, b"RH")],
            ),
            simple_grp(
                Some("PH"),
                ReportGroupKind::PageHeading,
                Some(LinePositionSpec::Absolute(2)),
                vec![lit_item(None, 1, b"PH")],
            ),
            simple_grp(Some("EMPTY-DE"), ReportGroupKind::Detail, None, Vec::new()),
            simple_grp(
                Some("DE"),
                ReportGroupKind::Detail,
                Some(LinePositionSpec::relative(5)),
                vec![lit_item(None, 1, b"ROW")],
            ),
            simple_grp(
                Some("PF"),
                ReportGroupKind::PageFooting,
                Some(LinePositionSpec::Absolute(9)),
                vec![lit_item(None, 1, b"PF")],
            ),
            ReportGroupDesc {
                name: Some(String::from("RF")),
                kind: ReportGroupKind::ReportFooting,
                line: Some(LinePositionSpec::Absolute(10)),
                next_group: None,
                present_when: PresentWhenSpec::Condition(cond_false),
                children: vec![lit_item(None, 1, b"RF")],
            },
        ],
        sum_counters: Vec::new(),
    };
    env.set_before_reporting_hook(Box::new(|_mem, ctx| {
        if matches!(
            ctx.group_kind(),
            ReportGroupKind::ReportHeading
                | ReportGroupKind::PageHeading
                | ReportGroupKind::PageFooting
        ) {
            ctx.suppress_printing();
        }
        Ok(())
    }));
    let mut st = ReportState::try_new(rd)?;
    st.initiate()?;
    st.generate(
        &GenerateTarget::DetailName(String::from("EMPTY-DE")),
        &mut env,
    )?;
    st.generate(&GenerateTarget::DetailName(String::from("DE")), &mut env)?;
    st.generate(&GenerateTarget::DetailName(String::from("DE")), &mut env)?;
    st.terminate(&mut env)?;
    assert_eq!(st.emitted_lines().len(), 2);

    // 2. Summary report with no RF (empty page at terminate) AND summary report with RF ON NEXT PAGE on empty page + hook-suppressed RF.
    let mut env2 = MemoryReportEnv::new();
    let mut rd_no_rf = minimal_valid_desc();
    let mut st_no_rf = ReportState::try_new(rd_no_rf.clone())?;
    st_no_rf.initiate()?;
    st_no_rf.generate(&GenerateTarget::Summary, &mut env2)?;
    st_no_rf.terminate(&mut env2)?;
    assert_eq!(st_no_rf.emitted_lines(), []);

    rd_no_rf.groups.push(simple_grp(
        Some("RF-EMPTY-PG"),
        ReportGroupKind::ReportFooting,
        Some(LinePositionSpec::OnNextPage(2)),
        vec![lit_item(None, 1, b"RF")],
    ));
    let mut st_rf_empty = ReportState::try_new(rd_no_rf.clone())?;
    st_rf_empty.initiate()?;
    st_rf_empty.generate(&GenerateTarget::Summary, &mut env2)?;
    st_rf_empty.terminate(&mut env2)?;
    assert_eq!(st_rf_empty.page_counter(), 1);

    env2.set_before_reporting_hook(Box::new(|_mem, ctx| {
        if ctx.group_kind() == ReportGroupKind::ReportFooting {
            ctx.suppress_printing();
        }
        Ok(())
    }));
    let mut st_rf_supp = ReportState::try_new(rd_no_rf)?;
    st_rf_supp.initiate()?;
    st_rf_supp.generate(&GenerateTarget::Summary, &mut env2)?;
    st_rf_supp.terminate(&mut env2)?;
    assert_eq!(st_rf_supp.emitted_lines(), []);
    Ok(())
}

/// Verifies multi-line items, `first_line_in_nodes` recursion, and `NEXT GROUP` footing overflow.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn multiline_items_and_first_line_in_nodes() -> Result<()> {
    let cond_false = ConditionId::new(1);
    let mut env = MemoryReportEnv::new();
    env.set_condition(cond_false, false);

    let mut rh = simple_grp(
        None,
        ReportGroupKind::ReportHeading,
        Some(LinePositionSpec::Absolute(2)),
        vec![lit_item(None, 1, b"RH2")],
    );
    rh.next_group = Some(NextGroupSpec::Absolute(1));
    let mut de1 = simple_grp(
        Some("DE1"),
        ReportGroupKind::Detail,
        None,
        vec![ReportNode::SubGroup(ReportSubGroup {
            name: None,
            line: None,
            present_when: PresentWhenSpec::Always,
            children: vec![
                lit_item(Some(LinePositionSpec::relative(1)), 1, b"L1"),
                fmt_elem_node(
                    ColumnPositionSpec::Absolute(5),
                    Some(ItemValueSource::Literal(b"HIDE".to_vec())),
                    FieldFormatter::RawBytes,
                    PresentWhenSpec::Condition(cond_false),
                ),
                ReportNode::Elementary(ReportFieldItem {
                    name: None,
                    line: None,
                    column: None,
                    source: None,
                    formatter: FieldFormatter::RawBytes,
                    group_indicate: GroupIndicatePolicy::AlwaysDisplay,
                    present_when: PresentWhenSpec::Always,
                }),
                lit_item(Some(LinePositionSpec::relative(1)), 1, b"L2"),
            ],
        })],
    );
    de1.next_group = Some(NextGroupSpec::Absolute(10));
    let mut de2 = simple_grp(
        Some("DE2"),
        ReportGroupKind::Detail,
        Some(LinePositionSpec::Absolute(7)),
        vec![lit_item(None, 1, b"D7")],
    );
    de2.next_group = Some(NextGroupSpec::Relative(5));

    let pf = simple_grp(
        None,
        ReportGroupKind::PageFooting,
        None,
        vec![
            ReportNode::SubGroup(ReportSubGroup {
                name: None,
                line: None,
                present_when: PresentWhenSpec::Always,
                children: Vec::new(),
            }),
            ReportNode::SubGroup(ReportSubGroup {
                name: None,
                line: Some(LinePositionSpec::Absolute(10)),
                present_when: PresentWhenSpec::Always,
                children: vec![lit_item(None, 1, b"PF10")],
            }),
        ],
    );
    let rf = simple_grp(
        None,
        ReportGroupKind::ReportFooting,
        None,
        vec![ReportNode::SubGroup(ReportSubGroup {
            name: None,
            line: None,
            present_when: PresentWhenSpec::Always,
            children: vec![lit_item(Some(LinePositionSpec::Absolute(11)), 1, b"RF11")],
        })],
    );

    let rd = ReportDesc {
        report_name: String::from("NODES-REP"),
        code_prefix: Vec::new(),
        page_limits: Some(PageLimits::try_new(12, Some(1), Some(3), Some(8), Some(9))?),
        controls: Vec::new(),
        groups: vec![rh, de1, de2, pf, rf],
        sum_counters: Vec::new(),
    };
    let mut st = ReportState::try_new(rd)?;
    st.initiate()?;
    st.generate(&GenerateTarget::DetailName(String::from("DE1")), &mut env)?;
    st.generate(&GenerateTarget::DetailName(String::from("DE2")), &mut env)?;
    st.terminate(&mut env)?;
    assert!(st.page_counter() >= 2);
    Ok(())
}

/// Verifies `first_line_in_nodes` returning `None` (unprinted elementary/empty `RF`) and unpaged `CH`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn unpaged_controls_and_line_less_rf() -> Result<()> {
    let mut env = MemoryReportEnv::new();
    let unpaged_ctrl = ReportDesc {
        report_name: String::from("UNPAGED-CTRL"),
        code_prefix: Vec::new(),
        page_limits: None,
        controls: vec![ControlDef::final_control()],
        groups: vec![
            simple_grp(
                None,
                ReportGroupKind::ControlHeading(ControlLevelIndex::ZERO),
                Some(LinePositionSpec::relative(1)),
                vec![lit_item(None, 1, b"CH")],
            ),
            simple_grp(
                Some("D"),
                ReportGroupKind::Detail,
                Some(LinePositionSpec::relative(1)),
                vec![lit_item(None, 1, b"DE")],
            ),
            simple_grp(
                None,
                ReportGroupKind::ReportFooting,
                None,
                vec![ReportNode::SubGroup(ReportSubGroup {
                    name: None,
                    line: None,
                    present_when: PresentWhenSpec::Always,
                    children: vec![ReportNode::Elementary(ReportFieldItem {
                        name: None,
                        line: None,
                        column: None,
                        source: None,
                        formatter: FieldFormatter::RawBytes,
                        group_indicate: GroupIndicatePolicy::AlwaysDisplay,
                        present_when: PresentWhenSpec::Always,
                    })],
                })],
            ),
        ],
        sum_counters: Vec::new(),
    };
    let mut st_uc = ReportState::try_new(unpaged_ctrl)?;
    st_uc.initiate()?;
    st_uc.generate(&GenerateTarget::DetailName(String::from("D")), &mut env)?;
    st_uc.terminate(&mut env)?;
    assert_eq!(st_uc.emitted_lines().len(), 2);
    Ok(())
}

/// Verifies non-monotonic and `PAGE LIMIT`-exceeding errors across `RH` and `PH`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn singleton_heading_overflow_and_non_monotonic_errors() -> Result<()> {
    let mut env = MemoryReportEnv::new();
    let non_mono = || {
        vec![
            lit_item(Some(LinePositionSpec::Absolute(3)), 1, b"A"),
            lit_item(Some(LinePositionSpec::Absolute(2)), 1, b"B"),
        ]
    };
    let rel_over = || vec![lit_item(Some(LinePositionSpec::relative(25)), 1, b"OVER")];
    let lim = PageLimits::try_new(10, Some(1), Some(3), Some(7), Some(8))?;

    for children in [non_mono(), rel_over()] {
        let rd = ReportDesc {
            report_name: String::from("ERR-RH"),
            code_prefix: Vec::new(),
            page_limits: Some(lim),
            controls: Vec::new(),
            groups: vec![
                simple_grp(None, ReportGroupKind::ReportHeading, None, children),
                simple_grp(
                    Some("D"),
                    ReportGroupKind::Detail,
                    Some(LinePositionSpec::relative(1)),
                    vec![lit_item(None, 1, b"D")],
                ),
            ],
            sum_counters: Vec::new(),
        };
        let mut st = ReportState::try_new(rd)?;
        st.initiate()?;
        assert!(
            st.generate(&GenerateTarget::DetailName(String::from("D")), &mut env)
                .is_err()
        );
    }

    for children in [non_mono(), rel_over()] {
        let rd = ReportDesc {
            report_name: String::from("ERR-PH"),
            code_prefix: Vec::new(),
            page_limits: Some(lim),
            controls: Vec::new(),
            groups: vec![
                simple_grp(
                    None,
                    ReportGroupKind::ReportHeading,
                    Some(LinePositionSpec::Absolute(4)),
                    vec![lit_item(None, 1, b"RH")],
                ),
                simple_grp(None, ReportGroupKind::PageHeading, None, children),
                simple_grp(
                    Some("D"),
                    ReportGroupKind::Detail,
                    Some(LinePositionSpec::relative(1)),
                    vec![lit_item(None, 1, b"D")],
                ),
            ],
            sum_counters: Vec::new(),
        };
        let mut st = ReportState::try_new(rd)?;
        st.initiate()?;
        assert!(
            st.generate(&GenerateTarget::DetailName(String::from("D")), &mut env)
                .is_err()
        );
    }
    Ok(())
}

/// Verifies overlapping and `PAGE LIMIT`-exceeding errors across `PF` and `RF`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn singleton_footing_overflow_and_non_monotonic_errors() -> Result<()> {
    let mut env = MemoryReportEnv::new();
    let lim = PageLimits::try_new(10, Some(1), Some(3), Some(7), Some(8))?;

    for pf_line in [
        LinePositionSpec::Absolute(2),
        LinePositionSpec::relative(25),
    ] {
        let rd = ReportDesc {
            report_name: String::from("ERR-PF"),
            code_prefix: Vec::new(),
            page_limits: Some(lim),
            controls: Vec::new(),
            groups: vec![
                simple_grp(
                    Some("D"),
                    ReportGroupKind::Detail,
                    Some(LinePositionSpec::Absolute(5)),
                    vec![lit_item(None, 1, b"D")],
                ),
                simple_grp(
                    None,
                    ReportGroupKind::PageFooting,
                    Some(pf_line),
                    vec![lit_item(None, 1, b"PF")],
                ),
            ],
            sum_counters: Vec::new(),
        };
        let mut st = ReportState::try_new(rd)?;
        st.initiate()?;
        st.generate(&GenerateTarget::DetailName(String::from("D")), &mut env)?;
        assert!(st.terminate(&mut env).is_err());
    }

    let rd_rf = ReportDesc {
        report_name: String::from("ERR-RF"),
        code_prefix: Vec::new(),
        page_limits: Some(lim),
        controls: Vec::new(),
        groups: vec![
            simple_grp(
                Some("D"),
                ReportGroupKind::Detail,
                Some(LinePositionSpec::Absolute(5)),
                vec![lit_item(None, 1, b"D")],
            ),
            simple_grp(
                None,
                ReportGroupKind::ReportFooting,
                None,
                vec![lit_item(Some(LinePositionSpec::relative(25)), 1, b"OVER")],
            ),
        ],
        sum_counters: Vec::new(),
    };
    let mut st_rf = ReportState::try_new(rd_rf)?;
    st_rf.initiate()?;
    st_rf.generate(&GenerateTarget::DetailName(String::from("D")), &mut env)?;
    assert!(st_rf.terminate(&mut env).is_err());
    Ok(())
}

/// Covers `TERMINATE` when `PAGE FOOTING` uses relative positioning alongside `REPORT FOOTING`
/// and when an absolute `REPORT FOOTING` line precedes the current `LINE-COUNTER`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn terminate_relative_pf_and_past_line_rf() -> Result<()> {
    let lim = PageLimits::try_new(12, Some(1), Some(2), Some(8), Some(9))?;
    let mut env = MemoryReportEnv::new();

    // Case 1: Relative `PAGE FOOTING` alongside `REPORT FOOTING`.
    let rd_rel_pf = ReportDesc {
        report_name: String::from("REL-PF-RF"),
        code_prefix: Vec::new(),
        page_limits: Some(lim),
        controls: Vec::new(),
        groups: vec![
            simple_grp(
                Some("D"),
                ReportGroupKind::Detail,
                Some(LinePositionSpec::Absolute(5)),
                vec![lit_item(None, 1, b"DET")],
            ),
            simple_grp(
                None,
                ReportGroupKind::PageFooting,
                Some(LinePositionSpec::relative(1)),
                vec![lit_item(None, 1, b"PF-REL")],
            ),
            simple_grp(
                None,
                ReportGroupKind::ReportFooting,
                Some(LinePositionSpec::Absolute(11)),
                vec![lit_item(None, 1, b"RF-END")],
            ),
        ],
        sum_counters: Vec::new(),
    };
    let mut st_rel = ReportState::try_new(rd_rel_pf)?;
    st_rel.initiate()?;
    st_rel.generate(&GenerateTarget::DetailName(String::from("D")), &mut env)?;
    st_rel.terminate(&mut env)?;
    assert_eq!(st_rel.emitted_lines().len(), 3);

    // Case 2: Absolute `RF` at line 4 while `LINE-COUNTER` is already 6 (`report_line <= line_counter`),
    // causing `PF` (line 10) to print on Page 1 and `RF` (line 4) to advance to Page 2.
    let rd_past_rf = ReportDesc {
        report_name: String::from("PAST-RF"),
        code_prefix: Vec::new(),
        page_limits: Some(lim),
        controls: Vec::new(),
        groups: vec![
            simple_grp(
                Some("D"),
                ReportGroupKind::Detail,
                Some(LinePositionSpec::Absolute(6)),
                vec![lit_item(None, 1, b"DET6")],
            ),
            simple_grp(
                None,
                ReportGroupKind::PageFooting,
                Some(LinePositionSpec::Absolute(10)),
                vec![lit_item(None, 1, b"PF10")],
            ),
            simple_grp(
                None,
                ReportGroupKind::ReportFooting,
                Some(LinePositionSpec::Absolute(4)),
                vec![lit_item(None, 1, b"RF4")],
            ),
        ],
        sum_counters: Vec::new(),
    };
    let mut st_past = ReportState::try_new(rd_past_rf)?;
    st_past.initiate()?;
    st_past.generate(&GenerateTarget::DetailName(String::from("D")), &mut env)?;
    st_past.terminate(&mut env)?;
    assert_eq!(st_past.page_counter(), 2);
    assert_eq!(
        st_past.emitted_lines().last().map(|l| l.line_number),
        Some(4)
    );
    Ok(())
}

/// Covers nested sub-group assembly and sub-group `ReportState::try_new` validation errors.
///
/// # Panics
///
/// Panics if any expected validation failure unexpectedly succeeds.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn report_descriptor_nested_subgroup_validation_errors() -> Result<()> {
    let mk_flat = |lvl: u8, kind: Option<ReportGroupKind>, col: Option<u32>| FlatReportEntry {
        level: LevelNumber::Hierarchy(lvl),
        name: None,
        kind,
        line: Some(LinePositionSpec::relative(1)),
        next_group: None,
        column: col.map(ColumnPositionSpec::Absolute),
        source: None,
        formatter: FieldFormatter::RawBytes,
        group_indicate: GroupIndicatePolicy::AlwaysDisplay,
        present_when: PresentWhenSpec::Always,
    };
    assert!(
        build_group_from_flat_entries(
            &[
                mk_flat(1, Some(ReportGroupKind::Detail), None),
                mk_flat(3, None, None),
                mk_flat(5, None, Some(1)),
                mk_flat(7, None, Some(2)),
            ],
            "NEST-ERR",
        )
        .is_err()
    );

    let mut bad_sub_line = minimal_valid_desc();
    bad_sub_line.groups.push(simple_grp(
        None,
        ReportGroupKind::PageHeading,
        None,
        vec![ReportNode::SubGroup(ReportSubGroup {
            name: None,
            line: Some(LinePositionSpec::Absolute(0)),
            present_when: PresentWhenSpec::Always,
            children: vec![lit_item(None, 1, b"X")],
        })],
    ));
    assert!(ReportState::try_new(bad_sub_line).is_err());

    let mut bad_sub_child = minimal_valid_desc();
    bad_sub_child.groups.push(simple_grp(
        None,
        ReportGroupKind::PageHeading,
        None,
        vec![ReportNode::SubGroup(ReportSubGroup {
            name: None,
            line: Some(LinePositionSpec::Absolute(1)),
            present_when: PresentWhenSpec::Always,
            children: vec![src_item(
                None,
                1,
                FieldId::new(1),
                GroupIndicatePolicy::GroupIndicate,
            )],
        })],
    ));
    assert!(ReportState::try_new(bad_sub_child).is_err());
    core::hint::black_box(Ok(()))
}

/// Covers unpaged body emission failure and invalid numeric field decodes in `PRESENT WHEN`, `SUM`, and `Picture`.
///
/// # Errors
///
/// Returns `CoblangError` if `DigitCount::try_new` or valid `ReportState::try_new` setup fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn report_engine_unpaged_and_numeric_decode_errors() -> Result<()> {
    let z2 = MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
        digits: DigitCount::try_new(2)?,
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
    });
    for (pw, sum_addends, item_src, fmt) in [
        (
            PresentWhenSpec::FieldNonZero(FieldId::new(1)),
            Vec::new(),
            ItemValueSource::Literal(b"1".to_vec()),
            FieldFormatter::RawBytes,
        ),
        (
            PresentWhenSpec::Always,
            vec![SumAddend::SourceField(FieldId::new(1))],
            ItemValueSource::Literal(b"1".to_vec()),
            FieldFormatter::RawBytes,
        ),
        (
            PresentWhenSpec::Always,
            Vec::new(),
            ItemValueSource::SourceField(FieldId::new(1)),
            FieldFormatter::Picture {
                byte_len: 2,
                desc: z2.clone(),
            },
        ),
        (
            PresentWhenSpec::Always,
            Vec::new(),
            ItemValueSource::Literal(b"XX".to_vec()),
            FieldFormatter::Picture {
                byte_len: 2,
                desc: z2,
            },
        ),
        (
            PresentWhenSpec::Always,
            Vec::new(),
            ItemValueSource::SourceField(FieldId::new(9)),
            FieldFormatter::RawBytes,
        ),
    ] {
        let mut g = simple_grp(
            Some("D"),
            ReportGroupKind::Detail,
            Some(LinePositionSpec::relative(1)),
            vec![ReportNode::Elementary(ReportFieldItem {
                name: None,
                line: None,
                column: Some(ColumnPositionSpec::Absolute(1)),
                source: Some(item_src),
                formatter: fmt,
                group_indicate: GroupIndicatePolicy::AlwaysDisplay,
                present_when: PresentWhenSpec::Always,
            })],
        );
        g.present_when = pw;
        let sums = if sum_addends.is_empty() {
            Vec::new()
        } else {
            vec![SumCounterDesc {
                id: SumCounterId::new(0),
                name: None,
                owner_control_level: ControlLevelIndex::ZERO,
                reset_level: ControlLevelIndex::ZERO,
                addends: sum_addends,
                upon: SumUponFilter::AllGenerations,
            }]
        };
        let rd = ReportDesc {
            report_name: String::from("UNPAGED-ERR"),
            code_prefix: Vec::new(),
            page_limits: None,
            controls: if sums.is_empty() {
                Vec::new()
            } else {
                vec![ControlDef::final_control()]
            },
            groups: vec![g],
            sum_counters: sums,
        };
        let mut st = ReportState::try_new(rd)?;
        st.initiate()?;
        let mut env = MemoryReportEnv::new();
        env.set_raw_field(FieldId::new(1), b"BAD");
        assert!(
            st.generate(&GenerateTarget::DetailName(String::from("D")), &mut env)
                .is_err()
        );
    }
    Ok(())
}

/// Sweeps step-by-step [`FaultyReportEnv`] failures across `GENERATE` (initial, overflow, control break) and `TERMINATE`.
///
/// # Errors
///
/// Returns `CoblangError` if constructing the baseline [`ReportDesc`] fails.
///
/// # Panics
///
/// Panics if the fault-free run fails unexpectedly.
#[test]
fn report_engine_step_counting_env_fault_sweep() -> Result<()> {
    for rf_line in [10_u32, 7_u32] {
        let rd = build_fault_sweep_report_desc(rf_line)?;
        for fail_at in 0..95 {
            let mut inner = MemoryReportEnv::new();
            inner.set_condition(ConditionId::new(1), true);
            inner.set_raw_field(FieldId::new(1), b"A");
            inner.set_raw_field(FieldId::new(2), b"05");
            inner.set_raw_field(FieldId::new(3), b"HEAD");
            inner.set_raw_field(FieldId::new(4), b"OK");
            inner.set_raw_field(FieldId::new(5), b"1");
            let mut env = FaultyReportEnv {
                inner,
                fail_at,
                step: std::cell::Cell::new(0),
            };
            let mut st = ReportState::try_new(rd.clone())?;
            st.initiate()?;
            let det = GenerateTarget::DetailName(String::from("D"));
            let run = (|| -> Result<()> {
                st.generate(&det, &mut env)?;
                st.generate(&det, &mut env)?;
                st.generate(&det, &mut env)?;
                env.inner.set_raw_field(FieldId::new(1), b"B");
                st.generate(&det, &mut env)?;
                st.terminate(&mut env)
            })();
            if fail_at == 94 {
                run?;
            }
        }
    }
    Ok(())
}
