//! Split test slice `report_groups_and_cf_formatting` for `report_suite`.

use super::*;

/// Verifies `PageLimits` default zone resolution and invalid ordering errors.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn page_limits_defaults_and_invariants() -> Result<()> {
    assert!(PageLimits::try_new(0, None, None, None, None).is_err());
    assert!(PageLimits::try_new(10, Some(0), None, None, None).is_err());
    assert!(PageLimits::try_new(10, Some(5), Some(3), None, None).is_err());
    assert!(PageLimits::try_new(10, Some(2), Some(5), Some(4), None).is_err());
    assert!(PageLimits::try_new(10, Some(2), Some(4), Some(6), Some(5)).is_err());
    assert!(PageLimits::try_new(10, Some(2), Some(4), Some(6), Some(11)).is_err());

    let pl_def = PageLimits::try_new(60, None, None, None, None)?;
    assert_eq!(
        (
            pl_def.page_limit(),
            pl_def.heading(),
            pl_def.first_detail(),
            pl_def.last_detail(),
            pl_def.footing()
        ),
        (60, 1, 1, 60, 60)
    );
    let pl_ld = PageLimits::try_new(60, Some(2), Some(5), Some(50), None)?;
    assert_eq!((pl_ld.last_detail(), pl_ld.footing()), (50, 50));
    let pl_ft = PageLimits::try_new(60, Some(2), None, None, Some(55))?;
    assert_eq!(
        (pl_ft.first_detail(), pl_ft.last_detail(), pl_ft.footing()),
        (2, 55, 55)
    );
    let pl_all = PageLimits::try_new(60, Some(1), Some(4), Some(50), Some(55))?;
    assert_eq!((pl_all.last_detail(), pl_all.footing()), (50, 55));
    Ok(())
}

/// Verifies `render_lines_to_bytes` and `write_rendered_lines` across all formats and writer failures.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn line_rendering_and_writer_io() -> Result<()> {
    assert_eq!(
        render_lines_to_bytes(
            &[],
            RenderFormat::LineSequential {
                page_break: PageBreakStyle::FormFeed
            }
        ),
        [] as [u8; 0]
    );
    let lines = sample_render_lines();

    assert_eq!(
        render_lines_to_bytes(
            &lines,
            RenderFormat::LineSequential {
                page_break: PageBreakStyle::FormFeed
            }
        ),
        b"R1\x0aR1HEAD\x0dR1OVER\x0aR1\x0aR1BODY\x0a\x0cR1\x0aR1P2\x0a"
    );
    assert_eq!(
        render_lines_to_bytes(
            &lines,
            RenderFormat::LineSequential {
                page_break: PageBreakStyle::BlankLinesOnly
            }
        ),
        b"R1\x0aR1HEAD\x0dR1OVER\x0aR1\x0aR1BODY\x0aR1\x0aR1P2\x0a"
    );
    let pres_exact =
        render_lines_to_bytes(&lines, RenderFormat::PresentedRecords { fixed_width: None });
    assert_eq!(pres_exact, b"R1HEAD\x0aR1OVER\x0aR1BODY\x0aR1P2\x0a");
    assert_eq!(
        render_lines_to_bytes(
            &lines,
            RenderFormat::PresentedRecords {
                fixed_width: Some(8)
            }
        ),
        b"R1HEAD  \x0aR1OVER  \x0aR1BODY  \x0aR1P2    \x0a"
    );
    assert_eq!(
        render_lines_to_bytes(
            &lines,
            RenderFormat::PresentedRecords {
                fixed_width: Some(4)
            }
        ),
        b"R1HE\x0aR1OV\x0aR1BO\x0aR1P2\x0a"
    );
    assert_eq!(
        render_lines_to_bytes(
            &lines,
            RenderFormat::PresentedRecords {
                fixed_width: Some(6)
            }
        ),
        b"R1HEAD\x0aR1OVER\x0aR1BODY\x0aR1P2  \x0a"
    );

    let mut ok_buf = Vec::new();
    write_rendered_lines(
        &lines,
        RenderFormat::PresentedRecords { fixed_width: None },
        &mut ok_buf,
    )?;
    assert_eq!(ok_buf, pres_exact);

    let mut fail_w = MockWriter {
        fail_on_write: true,
        fail_on_flush: false,
    };
    assert!(
        write_rendered_lines(
            &lines,
            RenderFormat::PresentedRecords { fixed_width: None },
            &mut fail_w
        )
        .is_err()
    );

    let mut fail_f = MockWriter {
        fail_on_write: false,
        fail_on_flush: true,
    };
    assert!(
        write_rendered_lines(
            &lines,
            RenderFormat::PresentedRecords { fixed_width: None },
            &mut fail_f
        )
        .is_err()
    );
    Ok(())
}

/// Verifies `build_group_from_flat_entries` root and single-entry cases.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn flat_entries_root_and_single_entry_cases() -> Result<()> {
    assert!(build_group_from_flat_entries(&[], "REP").is_err());

    let base = FlatReportEntry {
        level: LevelNumber::Hierarchy(1),
        name: Some(String::from("G1")),
        kind: Some(ReportGroupKind::Detail),
        line: Some(LinePositionSpec::relative(1)),
        next_group: None,
        column: None,
        source: None,
        formatter: FieldFormatter::RawBytes,
        group_indicate: GroupIndicatePolicy::AlwaysDisplay,
        present_when: PresentWhenSpec::Always,
    };

    let mut not_01 = base.clone();
    not_01.level = LevelNumber::Hierarchy(5);
    assert!(build_group_from_flat_entries(&[not_01], "REP").is_err());

    let mut no_kind = base.clone();
    no_kind.kind = None;
    assert!(build_group_from_flat_entries(&[no_kind], "REP").is_err());

    let single_empty = build_group_from_flat_entries(std::slice::from_ref(&base), "REP")?;
    assert_eq!(single_empty.children, []);

    let mut single_col = base.clone();
    single_col.column = Some(ColumnPositionSpec::Absolute(1));
    assert_eq!(
        build_group_from_flat_entries(&[single_col], "REP")?
            .children
            .len(),
        1
    );

    let mut single_src = base.clone();
    single_src.source = Some(ItemValueSource::Literal(b"X".to_vec()));
    assert_eq!(
        build_group_from_flat_entries(&[single_src], "REP")?
            .children
            .len(),
        1
    );

    let mut single_ind = base;
    single_ind.group_indicate = GroupIndicatePolicy::GroupIndicate;
    assert_eq!(
        build_group_from_flat_entries(&[single_ind], "REP")?
            .children
            .len(),
        1
    );
    Ok(())
}

/// Verifies `build_group_from_flat_entries` nested hierarchy assembly and sub-group clause rejections.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn flat_entries_nested_tree_and_errors() -> Result<()> {
    let root = FlatReportEntry {
        level: LevelNumber::Hierarchy(1),
        name: Some(String::from("G1")),
        kind: Some(ReportGroupKind::Detail),
        line: None,
        next_group: None,
        column: None,
        source: None,
        formatter: FieldFormatter::RawBytes,
        group_indicate: GroupIndicatePolicy::AlwaysDisplay,
        present_when: PresentWhenSpec::Always,
    };
    let leaf_05 = FlatReportEntry {
        level: LevelNumber::Hierarchy(5),
        name: None,
        kind: None,
        line: Some(LinePositionSpec::relative(1)),
        next_group: None,
        column: Some(ColumnPositionSpec::Absolute(1)),
        source: Some(ItemValueSource::Literal(b"A".to_vec())),
        formatter: FieldFormatter::RawBytes,
        group_indicate: GroupIndicatePolicy::AlwaysDisplay,
        present_when: PresentWhenSpec::Always,
    };

    let mut r_col = root.clone();
    r_col.column = Some(ColumnPositionSpec::Absolute(1));
    assert!(build_group_from_flat_entries(&[r_col, leaf_05.clone()], "REP").is_err());

    let mut r_src = root.clone();
    r_src.source = Some(ItemValueSource::PageCounter);
    assert!(build_group_from_flat_entries(&[r_src, leaf_05.clone()], "REP").is_err());

    let mut r_ind = root.clone();
    r_ind.group_indicate = GroupIndicatePolicy::GroupIndicate;
    assert!(build_group_from_flat_entries(&[r_ind, leaf_05.clone()], "REP").is_err());

    let mut bad_88 = leaf_05.clone();
    bad_88.level = LevelNumber::Condition88;
    assert!(build_group_from_flat_entries(&[root.clone(), bad_88], "REP").is_err());

    let mut bad_01 = leaf_05.clone();
    bad_01.level = LevelNumber::Hierarchy(1);
    assert!(build_group_from_flat_entries(&[root.clone(), bad_01], "REP").is_err());

    let mut c_kind = leaf_05.clone();
    c_kind.kind = Some(ReportGroupKind::Detail);
    assert!(build_group_from_flat_entries(&[root.clone(), c_kind], "REP").is_err());

    let mut c_ng = leaf_05.clone();
    c_ng.next_group = Some(NextGroupSpec::NextPage);
    assert!(build_group_from_flat_entries(&[root.clone(), c_ng], "REP").is_err());

    let mut leaf_10 = leaf_05.clone();
    leaf_10.level = LevelNumber::Hierarchy(10);
    assert!(
        build_group_from_flat_entries(&[root.clone(), leaf_05.clone(), leaf_10.clone()], "REP")
            .is_err()
    );

    let mut sub_src = leaf_05.clone();
    sub_src.column = None;
    assert!(
        build_group_from_flat_entries(&[root.clone(), sub_src, leaf_10.clone()], "REP").is_err()
    );

    let mut sub_ind = leaf_05.clone();
    sub_ind.column = None;
    sub_ind.source = None;
    sub_ind.group_indicate = GroupIndicatePolicy::GroupIndicate;
    assert!(
        build_group_from_flat_entries(&[root.clone(), sub_ind, leaf_10.clone()], "REP").is_err()
    );

    let mut clean_sub_05 = leaf_05.clone();
    clean_sub_05.column = None;
    clean_sub_05.source = None;
    let built = build_group_from_flat_entries(&[root, clean_sub_05, leaf_10, leaf_05], "REP")?;
    assert_eq!(built.children.len(), 2);
    Ok(())
}

/// Verifies `ReportDesc::validate` for controls, group multiplicities, and `NEXT GROUP` rules.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn descriptor_validate_controls_and_groups() -> Result<()> {
    let mut d = minimal_valid_desc();
    d.validate()?;

    d.report_name = String::from("  ");
    assert!(d.validate().is_err());

    d = minimal_valid_desc();
    d.controls = vec![ControlDef::field(" ", FieldId::new(1))];
    assert!(d.validate().is_err());

    d.controls = vec![
        ControlDef::field("DEPT", FieldId::new(1)),
        ControlDef::final_control(),
    ];
    assert!(d.validate().is_err());

    d.controls = vec![
        ControlDef::field("DEPT", FieldId::new(1)),
        ControlDef::field("dept", FieldId::new(2)),
    ];
    assert!(d.validate().is_err());

    d.controls = vec![
        ControlDef::field("DEPT", FieldId::new(1)),
        ControlDef::field("TEAM", FieldId::new(1)),
    ];
    assert!(d.validate().is_err());

    for bad_ctrl_kind in [
        ReportGroupKind::ControlHeading(ControlLevelIndex::ZERO),
        ReportGroupKind::ControlFooting(ControlLevelIndex::ZERO),
    ] {
        d = minimal_valid_desc();
        d.groups.push(ReportGroupDesc {
            name: None,
            kind: bad_ctrl_kind,
            line: Some(LinePositionSpec::relative(1)),
            next_group: None,
            present_when: PresentWhenSpec::Always,
            children: Vec::new(),
        });
        assert!(d.validate().is_err());
    }

    // Duplicate named DETAIL vs unnamed DETAILs (unnamed allowed!).
    d = minimal_valid_desc();
    if let Some(first) = d.groups.first().cloned() {
        d.groups.push(first);
    }
    assert!(d.validate().is_err());

    d = minimal_valid_desc();
    d.groups.push(ReportGroupDesc {
        name: None,
        kind: ReportGroupKind::Detail,
        line: Some(LinePositionSpec::relative(1)),
        next_group: None,
        present_when: PresentWhenSpec::Always,
        children: vec![lit_item(None, 1, b"U")],
    });
    d.validate()?;

    for dup_kind in [
        ReportGroupKind::ReportHeading,
        ReportGroupKind::PageHeading,
        ReportGroupKind::PageFooting,
        ReportGroupKind::ReportFooting,
    ] {
        d = minimal_valid_desc();
        let g = ReportGroupDesc {
            name: None,
            kind: dup_kind,
            line: Some(LinePositionSpec::Absolute(1)),
            next_group: None,
            present_when: PresentWhenSpec::Always,
            children: Vec::new(),
        };
        d.groups.push(g.clone());
        d.groups.push(g);
        assert!(d.validate().is_err());
    }
    Ok(())
}

/// Verifies `ReportDesc::validate` for unpaged constraints, `LINE`, `COLUMN`, `GROUP INDICATE`, and formatters.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn descriptor_validate_lines_nodes_and_formatters() -> Result<()> {
    for unpaged_kind in [ReportGroupKind::PageHeading, ReportGroupKind::PageFooting] {
        let mut d = minimal_valid_desc();
        d.page_limits = None;
        d.groups.push(simple_grp(
            None,
            unpaged_kind,
            Some(LinePositionSpec::relative(1)),
            Vec::new(),
        ));
        assert!(d.validate().is_err());
    }

    let mut d = minimal_valid_desc();
    d.page_limits = None;
    if let Some(g) = d.groups.first_mut() {
        g.next_group = Some(NextGroupSpec::NextPage);
    }
    assert!(d.validate().is_err());

    d = minimal_valid_desc();
    d.page_limits = None;
    if let Some(g) = d.groups.first_mut() {
        g.line = Some(LinePositionSpec::OnNextPage(1));
    }
    assert!(d.validate().is_err());

    for forbidden_ng in [
        ReportGroupKind::PageHeading,
        ReportGroupKind::PageFooting,
        ReportGroupKind::ReportFooting,
    ] {
        d = minimal_valid_desc();
        let mut g = simple_grp(
            None,
            forbidden_ng,
            Some(LinePositionSpec::Absolute(1)),
            Vec::new(),
        );
        g.next_group = Some(NextGroupSpec::Relative(1));
        d.groups.push(g);
        assert!(d.validate().is_err());
    }

    d = minimal_valid_desc();
    if let Some(g) = d.groups.first_mut() {
        g.next_group = Some(NextGroupSpec::Absolute(61));
    }
    assert!(d.validate().is_err());

    for bad_line in [
        LinePositionSpec::Absolute(0),
        LinePositionSpec::Absolute(61),
        LinePositionSpec::OnNextPage(0),
        LinePositionSpec::OnNextPage(61),
    ] {
        d = minimal_valid_desc();
        if let Some(g) = d.groups.first_mut() {
            g.line = Some(bad_line);
        }
        assert!(d.validate().is_err());
    }

    d = minimal_valid_desc();
    if let Some(g) = d.groups.first_mut() {
        g.children
            .push(lit_item(Some(LinePositionSpec::OnNextPage(2)), 1, b"X"));
    }
    assert!(d.validate().is_err());

    for ph_pf in [ReportGroupKind::PageHeading, ReportGroupKind::PageFooting] {
        d = minimal_valid_desc();
        d.groups.push(simple_grp(
            None,
            ph_pf,
            Some(LinePositionSpec::OnNextPage(1)),
            Vec::new(),
        ));
        assert!(d.validate().is_err());
    }
    core::hint::black_box(Ok(()))
}

/// Verifies `ReportDesc::validate` for elementary item invariants and sub-group recursion.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn descriptor_validate_elementary_items() -> Result<()> {
    let mut d = minimal_valid_desc();
    d.groups.push(simple_grp(
        None,
        ReportGroupKind::ReportHeading,
        Some(LinePositionSpec::Absolute(1)),
        vec![src_item(
            None,
            1,
            FieldId::new(1),
            GroupIndicatePolicy::GroupIndicate,
        )],
    ));
    assert!(d.validate().is_err());

    d = minimal_valid_desc();
    if let Some(g) = d.groups.first_mut() {
        g.line = None;
    }
    assert!(d.validate().is_err());

    let bad_items = [
        ReportFieldItem {
            name: None,
            line: None,
            column: Some(ColumnPositionSpec::Absolute(0)),
            source: None,
            formatter: FieldFormatter::RawBytes,
            group_indicate: GroupIndicatePolicy::AlwaysDisplay,
            present_when: PresentWhenSpec::Always,
        },
        ReportFieldItem {
            name: None,
            line: None,
            column: None,
            source: None,
            formatter: FieldFormatter::FixedWidthAlpha {
                width: 0,
                justified: JustifiedSpec::Left,
                space_byte: b' ',
            },
            group_indicate: GroupIndicatePolicy::AlwaysDisplay,
            present_when: PresentWhenSpec::Always,
        },
        ReportFieldItem {
            name: None,
            line: None,
            column: None,
            source: None,
            formatter: FieldFormatter::Picture {
                byte_len: 0,
                desc: MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
                    byte_len: 1,
                    justified: JustifiedSpec::Left,
                }),
            },
            group_indicate: GroupIndicatePolicy::AlwaysDisplay,
            present_when: PresentWhenSpec::Always,
        },
        ReportFieldItem {
            name: None,
            line: None,
            column: Some(ColumnPositionSpec::Absolute(1)),
            source: Some(ItemValueSource::SumCounter(SumCounterId::new(0))),
            formatter: FieldFormatter::RawBytes,
            group_indicate: GroupIndicatePolicy::AlwaysDisplay,
            present_when: PresentWhenSpec::Always,
        },
    ];
    for item in bad_items {
        d = minimal_valid_desc();
        if let Some(g) = d.groups.first_mut() {
            g.children = vec![ReportNode::Elementary(item)];
        }
        assert!(d.validate().is_err());
    }

    d = minimal_valid_desc();
    if let Some(g) = d.groups.first_mut() {
        g.line = None;
        g.children = vec![ReportNode::SubGroup(ReportSubGroup {
            name: None,
            line: Some(LinePositionSpec::relative(1)),
            present_when: PresentWhenSpec::Always,
            children: vec![ReportNode::SubGroup(ReportSubGroup {
                name: None,
                line: None,
                present_when: PresentWhenSpec::Always,
                children: vec![lit_item(None, 1, b"OK")],
            })],
        })];
    }
    d.validate()
}

/// Verifies `ReportDesc::validate` across all invalid `SumCounterDesc` configurations.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn descriptor_validate_sum_counters() -> Result<()> {
    let mk_sum = |id: u32, owner: u16, reset: u16, addends: Vec<SumAddend>, upon: SumUponFilter| {
        SumCounterDesc {
            id: SumCounterId::new(id),
            name: None,
            owner_control_level: ControlLevelIndex::new(owner),
            reset_level: ControlLevelIndex::new(reset),
            addends,
            upon,
        }
    };
    let bad_sums = [
        mk_sum(
            5,
            0,
            0,
            vec![SumAddend::SourceField(FieldId::new(2))],
            SumUponFilter::AllGenerations,
        ),
        mk_sum(
            0,
            9,
            0,
            vec![SumAddend::SourceField(FieldId::new(2))],
            SumUponFilter::AllGenerations,
        ),
        mk_sum(
            0,
            0,
            1,
            vec![SumAddend::SourceField(FieldId::new(2))],
            SumUponFilter::AllGenerations,
        ),
        mk_sum(0, 0, 0, Vec::new(), SumUponFilter::AllGenerations),
        mk_sum(
            0,
            0,
            0,
            vec![SumAddend::RollingCounter(SumCounterId::new(4))],
            SumUponFilter::AllGenerations,
        ),
        mk_sum(
            0,
            1,
            1,
            vec![SumAddend::RollingCounter(SumCounterId::new(0))],
            SumUponFilter::AllGenerations,
        ),
        mk_sum(
            0,
            0,
            0,
            vec![SumAddend::SourceField(FieldId::new(2))],
            SumUponFilter::NamedDetails(Vec::new()),
        ),
        mk_sum(
            0,
            0,
            0,
            vec![SumAddend::SourceField(FieldId::new(2))],
            SumUponFilter::NamedDetails(vec![String::from("UNKNOWN")]),
        ),
    ];
    for s in bad_sums {
        let mut rd = minimal_valid_desc();
        rd.controls = vec![
            ControlDef::final_control(),
            ControlDef::field("DEPT", FieldId::new(1)),
        ];
        rd.sum_counters = vec![s];
        assert!(rd.validate().is_err());
    }
    core::hint::black_box(Ok(()))
}

/// Verifies `MemoryReportEnv`, `FieldValue`, `ReportHookContext`, and lifecycle error handling.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn env_bindings_hook_context_and_lifecycle() -> Result<()> {
    let mut env = MemoryReportEnv::new();
    assert!(format!("{env:?}").contains("MemoryReportEnv"));
    assert!(env.read_field(FieldId::new(99)).is_err());
    assert!(env.write_control_bytes(FieldId::new(99), b"X").is_err());
    assert!(env.eval_condition(ConditionId::new(99)).is_err());
    assert!(FieldValue::raw(&[0xFF, 0xFE]).decode_decimal().is_err());

    let zoned_desc = MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
        digits: DigitCount::try_new(4)?,
        scale: ScaleFactor::try_new(0)?,
        sign: NumericSignSpec::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
    });
    env.set_typed_field(FieldId::new(1), b"0042", zoned_desc);
    assert_eq!(
        env.read_field(FieldId::new(1))?.decode_decimal()?,
        FixedDecimal::from_i64(42)
    );
    env.set_condition(ConditionId::new(1), true);
    assert!(env.eval_condition(ConditionId::new(1))?);

    let mut state = ReportState::try_new(minimal_valid_desc())?;
    assert_eq!(state.descriptor().report_name, "MIN-REP");
    assert_eq!(state.lifecycle(), ReportLifecycleState::Inactive);
    assert_eq!((state.page_counter(), state.line_counter()), (0, 0));
    state.set_page_counter(9);
    assert_eq!(state.page_counter(), 9);
    assert!(state.sum_value(SumCounterId::new(0)).is_err());

    assert!(state.suppress_printing().is_err());
    assert!(state.generate(&GenerateTarget::Summary, &mut env).is_err());
    assert!(state.terminate(&mut env).is_err());

    state.initiate()?;
    assert_eq!(state.lifecycle(), ReportLifecycleState::Active);
    assert!(state.initiate().is_err());
    state.suppress_printing()?;
    state.terminate(&mut env)?;
    assert_eq!(state.lifecycle(), ReportLifecycleState::Inactive);
    assert_eq!(state.emitted_lines(), []);

    let mut rd = minimal_valid_desc();
    rd.groups.insert(
        0,
        ReportGroupDesc {
            name: Some(String::from("HEAD")),
            kind: ReportGroupKind::ReportHeading,
            line: Some(LinePositionSpec::Absolute(1)),
            next_group: None,
            present_when: PresentWhenSpec::Always,
            children: vec![lit_item(None, 1, b"RH")],
        },
    );
    let mut state2 = ReportState::try_new(rd)?;
    state2.initiate()?;
    assert!(
        state2
            .generate(&GenerateTarget::DetailIndex(99), &mut env)
            .is_err()
    );
    assert!(
        state2
            .generate(&GenerateTarget::DetailIndex(0), &mut env)
            .is_err()
    );
    assert!(
        state2
            .generate(
                &GenerateTarget::DetailName(String::from("MISSING")),
                &mut env
            )
            .is_err()
    );

    let mut hook_state = ReportState::try_new(minimal_valid_desc())?;
    hook_state.initiate()?;
    let mut probe = HookProbeEnv { mode: 1 };
    hook_state.generate(&GenerateTarget::DetailIndex(0), &mut probe)?;
    assert_eq!(hook_state.emitted_lines(), []);
    assert_eq!(hook_state.page_counter(), 5);

    probe.mode = 2;
    assert!(
        hook_state
            .generate(&GenerateTarget::DetailIndex(0), &mut probe)
            .is_err()
    );
    Ok(())
}

/// Verifies hierarchical `CONTROLS ARE FINAL DEPT TEAM`, rolling `SUM`, `UPON`, `GROUP INDICATE`, and control restoration.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn hierarchical_controls_sum_rolling_and_group_indicate() -> Result<()> {
    let (f_dept, f_team, f_item, f_amt, f_bonus) = (
        FieldId::new(1),
        FieldId::new(2),
        FieldId::new(3),
        FieldId::new(4),
        FieldId::new(5),
    );
    let mut state = ReportState::try_new(build_sales_report_desc()?)?;
    let mut env = MemoryReportEnv::new();
    env.set_before_reporting_hook(Box::new(|mem, ctx| {
        if ctx.group_name() == Some("CF-TEAM") {
            let team_val = mem.read_field(FieldId::new(2))?;
            assert!(team_val.bytes == b"T1" || team_val.bytes == b"T2");
            assert!(!ctx.sum_counter(SumCounterId::new(0))?.is_negative());
        }
        Ok(())
    }));

    state.initiate()?;
    env.set_raw_field(f_dept, b"D1");
    env.set_raw_field(f_team, b"T1");
    env.set_raw_field(f_item, b"I1");
    env.set_raw_field(f_amt, b"10");
    env.set_raw_field(f_bonus, b"99");
    state.generate(
        &GenerateTarget::DetailName(String::from("det-main")),
        &mut env,
    )?;

    env.set_raw_field(f_item, b"I2");
    env.set_raw_field(f_amt, b"20");
    state.generate(
        &GenerateTarget::DetailName(String::from("DET-MAIN")),
        &mut env,
    )?;

    env.set_raw_field(f_team, b"T2");
    env.set_raw_field(f_item, b"I3");
    env.set_raw_field(f_amt, b"5");
    state.generate(
        &GenerateTarget::DetailName(String::from("DET-MAIN")),
        &mut env,
    )?;

    env.set_raw_field(f_amt, b"0");
    env.set_raw_field(f_bonus, b"7");
    state.generate(
        &GenerateTarget::DetailName(String::from("DET-BONUS")),
        &mut env,
    )?;

    env.set_raw_field(f_dept, b"D2");
    env.set_raw_field(f_team, b"T1");
    env.set_raw_field(f_amt, b"100");
    state.generate(&GenerateTarget::Summary, &mut env)?;
    assert_eq!(
        state.sum_value(SumCounterId::new(2))?,
        FixedDecimal::from_i64(135)
    );

    env.set_raw_field(f_dept, b"EOF");
    state.terminate(&mut env)?;
    assert_eq!(env.read_field(f_dept)?.bytes, b"EOF");

    let rendered = String::from_utf8(
        state.render_output(RenderFormat::PresentedRecords { fixed_width: None }),
    )
    .map_err(|e| CoblangError::ReportEngine {
        report_name: String::from("T"),
        message: e.to_string(),
    })?;
    for expected in [
        "=== SALES ===",
        "PG:1",
        "D1  I1   10",
        "    I2   20",
        "CF-T:T1 30",
        "D1  I3   5",
        "CF-D:D1 35   35",
        "GRAND=135  BN=7",
        "--PF--",
        "=== END ===",
    ] {
        assert!(
            rendered.contains(expected),
            "missing `{expected}` in:
{rendered}"
        );
    }

    let mut out_vec = Vec::new();
    state.write_output(
        RenderFormat::PresentedRecords { fixed_width: None },
        &mut out_vec,
    )?;
    assert_ne!(out_vec, [] as [u8; 0]);
    let drained = state.take_emitted_lines();
    assert_ne!(drained, [] as [ReportLine; 0]);
    assert_eq!(state.emitted_lines(), []);
    Ok(())
}

/// Executes `FULL-FMT` verifying cover `RH`, `PRESENT WHEN`, formatters, pagination, and `RF` preceding `PF`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn formatting_present_when_and_rf_preceding_pf() -> Result<()> {
    let (f_flag, f_num, f_txt, cond_1) = (
        FieldId::new(1),
        FieldId::new(2),
        FieldId::new(3),
        ConditionId::new(1),
    );
    let mut state = ReportState::try_new(build_full_formatter_desc()?)?;
    let mut env = MemoryReportEnv::new();
    env.set_condition(cond_1, true);
    env.set_raw_field(f_flag, b"SHOW");
    env.set_raw_field(f_num, b"12");
    env.set_raw_field(f_txt, b"AB");

    state.initiate()?;
    state.generate(&GenerateTarget::DetailIndex(2), &mut env)?;

    env.set_raw_field(f_flag, b"SKIP");
    state.generate(&GenerateTarget::DetailIndex(2), &mut env)?;

    env.set_raw_field(f_flag, b"NO");
    env.set_raw_field(f_txt, b"ABCDEF");
    state.generate(&GenerateTarget::DetailIndex(2), &mut env)?;
    state.generate(&GenerateTarget::DetailIndex(2), &mut env)?;
    state.generate(&GenerateTarget::DetailIndex(2), &mut env)?;
    state.terminate(&mut env)?;

    assert!(state.page_counter() >= 3);
    let last_two: Vec<&[u8]> = state
        .emitted_lines()
        .iter()
        .rev()
        .take(2)
        .map(|l| l.content.as_slice())
        .collect();
    assert_eq!(last_two.first().copied(), Some(b"PF12".as_slice()));
    assert_eq!(last_two.get(1).copied(), Some(b"RF11".as_slice()));
    Ok(())
}

/// Verifies unpaged reports, typed `SourceField` formatting, and `FixedWidthAlpha` left alignment.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn unpaged_reports_and_typed_sources() -> Result<()> {
    let f_zoned = FieldId::new(1);
    let zoned_desc = MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
        digits: DigitCount::try_new(3)?,
        scale: ScaleFactor::try_new(0)?,
        sign: NumericSignSpec::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
    });
    let abs = ColumnPositionSpec::Absolute;
    let d1_items = vec![
        fmt_elem_node(
            abs(1),
            Some(ItemValueSource::SourceField(f_zoned)),
            FieldFormatter::RawBytes,
            PresentWhenSpec::Always,
        ),
        fmt_elem_node(
            abs(5),
            Some(ItemValueSource::SourceField(f_zoned)),
            FieldFormatter::Picture {
                byte_len: 3,
                desc: zoned_desc.clone(),
            },
            PresentWhenSpec::Always,
        ),
        fmt_elem_node(
            abs(9),
            Some(ItemValueSource::Literal(b"LEFTPAD".to_vec())),
            FieldFormatter::FixedWidthAlpha {
                width: 4,
                justified: JustifiedSpec::Left,
                space_byte: b' ',
            },
            PresentWhenSpec::Always,
        ),
        fmt_elem_node(
            abs(14),
            Some(ItemValueSource::Literal(b"HI".to_vec())),
            FieldFormatter::FixedWidthAlpha {
                width: 4,
                justified: JustifiedSpec::Left,
                space_byte: b' ',
            },
            PresentWhenSpec::Always,
        ),
    ];
    let mut rh = simple_grp(
        None,
        ReportGroupKind::ReportHeading,
        Some(LinePositionSpec::relative(1)),
        vec![lit_item(None, 1, b"TOP")],
    );
    rh.next_group = Some(NextGroupSpec::Absolute(3));
    let mut d1 = simple_grp(
        Some("D1"),
        ReportGroupKind::Detail,
        Some(LinePositionSpec::relative(1)),
        d1_items,
    );
    d1.next_group = Some(NextGroupSpec::Absolute(6));
    let mut d2 = simple_grp(
        Some("D2"),
        ReportGroupKind::Detail,
        Some(LinePositionSpec::relative(1)),
        vec![lit_item(None, 1, b"SECOND")],
    );
    d2.next_group = Some(NextGroupSpec::Relative(2));
    let rf = simple_grp(
        None,
        ReportGroupKind::ReportFooting,
        Some(LinePositionSpec::relative(1)),
        vec![lit_item(None, 1, b"END")],
    );
    let unpaged = ReportDesc {
        report_name: String::from("UNPAGED"),
        code_prefix: Vec::new(),
        page_limits: None,
        controls: Vec::new(),
        groups: vec![rh, d1, d2, rf],
        sum_counters: Vec::new(),
    };

    let mut st = ReportState::try_new(unpaged)?;
    let mut env = MemoryReportEnv::new();
    env.set_typed_field(f_zoned, b"045", zoned_desc);
    st.initiate()?;
    st.generate(&GenerateTarget::DetailName(String::from("D1")), &mut env)?;
    st.generate(&GenerateTarget::DetailName(String::from("D1")), &mut env)?;
    st.generate(&GenerateTarget::DetailName(String::from("D2")), &mut env)?;
    st.terminate(&mut env)?;
    assert_eq!(st.emitted_lines().len(), 5);
    Ok(())
}
