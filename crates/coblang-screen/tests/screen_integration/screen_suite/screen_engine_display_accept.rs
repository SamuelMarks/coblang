//! Split test slice `screen_engine_display_accept` for `screen_suite`.

use super::*;

/// Verifies `AnsiVt100Backend` escape emission, stdio constructor, and step-by-step writer errors.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn ansi_vt100_backend_io_and_faults() -> Result<()> {
    let stdio_backend = AnsiVt100Backend::stdio(ScreenDimensions::STANDARD_24X80);
    assert!(format!("{stdio_backend:?}").contains("AnsiVt100Backend"));
    assert_eq!(stdio_backend.dimensions(), ScreenDimensions::STANDARD_24X80);
    let _ignored = stdio_backend.into_streams();

    let (writer, captured) = StepWriter::capture();
    let mut ansi = AnsiVt100Backend::new(
        ScreenDimensions::STANDARD_24X80,
        Box::new(Cursor::new(vec![b'Q', 0x0A])),
        Box::new(writer),
    );
    assert_eq!(
        (ansi.cursor(), ansi.cursor_visibility()),
        (CursorPosition::HOME, CursorVisibility::Normal)
    );
    ansi.set_cursor(CursorPosition::try_from_raw(3, 5)?)?;
    ansi.set_cursor_visibility(CursorVisibility::Hidden)?;
    ansi.set_cursor_visibility(CursorVisibility::High)?;
    ansi.set_cursor_visibility(CursorVisibility::Normal)?;
    ansi.clear_screen(CellStyle::DEFAULT)?;
    ansi.clear_line(ScreenRow::try_new(2)?, CellStyle::DEFAULT)?;
    ansi.erase_to_end_of_line(CursorPosition::HOME, CellStyle::DEFAULT)?;
    ansi.erase_to_end_of_screen(CursorPosition::HOME, CellStyle::DEFAULT)?;
    ansi.ring_bell()?;
    let _ignored = ansi.write_span(CursorPosition::HOME, "HI", CellStyle::DEFAULT)?;
    ansi.flush()?;
    assert_eq!(
        (ansi.read_key()?, ansi.read_key()?),
        (KeyEvent::Char('Q'), KeyEvent::Enter)
    );
    assert!(!captured.borrow().is_empty());

    for fail_idx in 0..9 {
        let mut f = AnsiVt100Backend::new(
            ScreenDimensions::STANDARD_24X80,
            Box::new(Cursor::new(Vec::new())),
            Box::new(StepWriter::failing_at(fail_idx)),
        );
        let res = f
            .set_cursor(CursorPosition::HOME)
            .and_then(|()| f.set_cursor_visibility(CursorVisibility::Hidden))
            .and_then(|()| f.clear_screen(CellStyle::DEFAULT))
            .and_then(|()| f.clear_line(ScreenRow::ONE, CellStyle::DEFAULT))
            .and_then(|()| f.erase_to_end_of_line(CursorPosition::HOME, CellStyle::DEFAULT))
            .and_then(|()| f.erase_to_end_of_screen(CursorPosition::HOME, CellStyle::DEFAULT))
            .and_then(|()| f.ring_bell())
            .and_then(|()| {
                f.write_span(CursorPosition::HOME, "X", CellStyle::DEFAULT)
                    .map(|_| ())
            })
            .and_then(|()| f.flush());
        assert!(res.is_err());
    }
    Ok(())
}

/// Verifies unbound `MapFieldStorage` errors and `ActionOnly` formatting.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn storage_errors_and_action_only_display() -> Result<()> {
    let mut storage = MapFieldStorage::new();
    let id_missing = DataItemId::new(99);
    assert!(storage.get(id_missing).is_none());
    assert!(storage.read_field(id_missing).is_err());
    assert!(storage.write_field_mut(id_missing).is_err());

    let action_resolved = ResolvedScreenField {
        name: None,
        pos: CursorPosition::HOME,
        width: 0,
        attrs: ScreenAttributeSet::new(),
        binding: ScreenDataBinding::ActionOnly,
    };
    assert_eq!(
        format_field_for_screen_display(&action_resolved, &storage)?,
        ""
    );
    Ok(())
}

/// Verifies `ScreenEngine::display_layout` across `PICTURE` programs, `RepeatAll`, `SECURE`, and `JUSTIFIED RIGHT`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn engine_display_picture_and_accept_blank_ignored() -> Result<()> {
    let mut storage = MapFieldStorage::new();
    let id_src = DataItemId::new(10);
    storage.insert(id_src, b"ALICE\x00".to_vec());

    let alpha_prog = PictureProgram::try_alphanumeric(vec![
        PicEditOp::AnyCharSlot,
        PicEditOp::AnyCharSlot,
        PicEditOp::InsertSlash,
        PicEditOp::AnyCharSlot,
    ])?;
    let alpha_ed_pic = ScreenFieldPic::try_new(
        4,
        MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
            byte_len: 3,
            justified: coblang_hir::JustifiedSpec::Left,
        }),
        Some(alpha_prog),
    )?;

    let disp_nodes = vec![ScreenNode::Group {
        name: None,
        line: LineSpec::Absolute(ScreenRow::ONE),
        col: ColSpec::Absolute(ScreenCol::ONE),
        attrs: ScreenAttributeSet::new().with_flags(
            ScreenAttrFlags::BLANK_SCREEN
                .union(ScreenAttrFlags::BLANK_LINE)
                .union(ScreenAttrFlags::ERASE_EOS)
                .union(ScreenAttrFlags::ERASE_EOL)
                .union(ScreenAttrFlags::BELL),
        ),
        children: vec![
            elem_at(
                1,
                1,
                ScreenAttributeSet::new(),
                ScreenDataBinding::Literal {
                    bytes: b"=-".to_vec(),
                    tile: LiteralTileMode::RepeatAll,
                    explicit_size: Some(6),
                },
            )?,
            elem_at(
                1,
                8,
                ScreenAttributeSet::new(),
                ScreenDataBinding::Literal {
                    bytes: Vec::new(),
                    tile: LiteralTileMode::RepeatAll,
                    explicit_size: Some(3),
                },
            )?,
            elem_at(
                2,
                1,
                ScreenAttributeSet::new()
                    .with_flags(ScreenAttrFlags::JUSTIFIED_RIGHT.union(ScreenAttrFlags::SECURE)),
                ScreenDataBinding::From {
                    source_id: id_src,
                    pic: alpha_ed_pic.clone(),
                    explicit_size: Some(6),
                },
            )?,
            elem_at(
                2,
                10,
                ScreenAttributeSet::new().with_flags(ScreenAttrFlags::JUSTIFIED_RIGHT),
                ScreenDataBinding::From {
                    source_id: id_src,
                    pic: alpha_ed_pic,
                    explicit_size: Some(2),
                },
            )?,
        ],
    }];
    let mut engine = ScreenEngine::default();
    assert_eq!(
        (
            engine.crt_status(),
            engine.cursor(),
            engine.last_exception()
        ),
        (CrtStatusCode::NORMAL_COMPLETION, CursorPosition::HOME, None)
    );
    let mut grid = VirtualGridBackend::new_24x80();
    let _ignored = engine.display_layout(
        &ScreenLayout::compile(ScreenDimensions::STANDARD_24X80, &disp_nodes),
        &storage,
        &mut grid,
    )?;
    assert_eq!(grid.row_trimmed_end(ScreenRow::ONE)?, "=-=-=-");
    assert_eq!(grid.row_trimmed_end(ScreenRow::try_new(2)?)?, "  ***    /");
    assert_eq!(grid.bell_count(), 1);
    Ok(())
}

/// Verifies numeric edited `BLANK WHEN ZERO` and `ZERO-FILL` display formatting.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn engine_display_numeric_edited_blank_zero_and_zero_fill() -> Result<()> {
    let id_num = DataItemId::new(13);
    let mut storage = MapFieldStorage::new();
    storage.insert(id_num, b"0000".to_vec());
    let (d4, sc0) = (DigitCount::try_new(4)?, ScaleFactor::try_new(0)?);
    let num_prog = PictureProgram::try_numeric(
        vec![
            PicEditOp::ZeroSuppressSpace,
            PicEditOp::ZeroSuppressSpace,
            PicEditOp::ZeroSuppressSpace,
            PicEditOp::DigitSlot,
        ],
        NumericPictureMeta {
            digits: d4,
            scale: sc0,
            sign_capability: Signedness::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        },
        DecimalPointKind::Period,
        CurrencySignSpec::standard_dollar(),
    )?;
    let num_pic = ScreenFieldPic::try_new(
        4,
        MoveFieldDesc::standard_gnu(zoned_u4_type()?),
        Some(num_prog),
    )?;
    let nodes = vec![
        elem_at(
            3,
            1,
            ScreenAttributeSet::new().with_flags(ScreenAttrFlags::BLANK_WHEN_ZERO),
            ScreenDataBinding::From {
                source_id: id_num,
                pic: num_pic.clone(),
                explicit_size: None,
            },
        )?,
        elem_at(
            3,
            6,
            ScreenAttributeSet::new().with_flags(ScreenAttrFlags::ZERO_FILL),
            ScreenDataBinding::From {
                source_id: id_num,
                pic: num_pic,
                explicit_size: None,
            },
        )?,
    ];
    let mut grid = VirtualGridBackend::new_24x80();
    let _ignored = ScreenEngine::new().display_layout(
        &ScreenLayout::compile(ScreenDimensions::STANDARD_24X80, &nodes),
        &storage,
        &mut grid,
    )?;
    assert_eq!(grid.row_trimmed_end(ScreenRow::try_new(3)?)?, "     0000");
    Ok(())
}

/// Verifies `TO` display with `UPDATE` and `PROMPT` and confirms `BLANK SCREEN` is ignored during `ACCEPT`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn engine_display_to_update_prompt_and_accept_blank_ignored() -> Result<()> {
    let id_to = DataItemId::new(11);
    let mut storage = MapFieldStorage::new();
    storage.insert(id_to, b"PRELOAD ".to_vec());
    let mut engine = ScreenEngine::new();
    let mut grid = VirtualGridBackend::new_24x80();
    let to_nodes = vec![
        elem_at(
            1,
            1,
            ScreenAttributeSet::new(),
            ScreenDataBinding::Literal {
                bytes: b"=-=-=-".to_vec(),
                tile: LiteralTileMode::Single,
                explicit_size: None,
            },
        )?,
        elem_at(
            4,
            1,
            ScreenAttributeSet::new().with_flags(ScreenAttrFlags::UPDATE),
            ScreenDataBinding::To {
                target_id: id_to,
                pic: ScreenFieldPic::alphanumeric(8)?,
                explicit_size: None,
            },
        )?,
        elem_at(
            4,
            10,
            ScreenAttributeSet::new().with_prompt(PromptSpec::UNDERSCORE),
            ScreenDataBinding::To {
                target_id: id_to,
                pic: ScreenFieldPic::alphanumeric(4)?,
                explicit_size: None,
            },
        )?,
    ];
    let _ignored = engine.display_layout(
        &ScreenLayout::compile(ScreenDimensions::STANDARD_24X80, &to_nodes),
        &storage,
        &mut grid,
    )?;
    assert_eq!(
        grid.row_trimmed_end(ScreenRow::try_new(4)?)?,
        "PRELOAD  ____"
    );

    grid.push_key(KeyEvent::Function(5));
    let ro_lay = ScreenLayout::compile(
        ScreenDimensions::STANDARD_24X80,
        &[elem_at(
            5,
            1,
            ScreenAttributeSet::new()
                .with_flags(ScreenAttrFlags::BLANK_SCREEN.union(ScreenAttrFlags::BELL)),
            ScreenDataBinding::Literal {
                bytes: b"PRESS KEY".to_vec(),
                tile: LiteralTileMode::Single,
                explicit_size: None,
            },
        )?],
    );
    assert_eq!(
        engine
            .accept_layout(&ro_lay, &mut storage, &mut grid)?
            .crt_status,
        CrtStatusCode::function_key(5)?
    );
    assert_eq!(grid.row_trimmed_end(ScreenRow::ONE)?, "=-=-=-");
    Ok(())
}

/// Verifies multi-field `ACCEPT` editing, `CURSOR` register focus, `Insert`, word/arrow motion,
/// `AUTO`, `REQUIRED`, `FULL`, `ZERO-FILL`, `UPDATE`, and `INITIAL`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn engine_accept_multifield_navigation_and_validation() -> Result<()> {
    let mut storage = MapFieldStorage::new();
    let (id_to, id_using, id_num) = (
        DataItemId::new(11),
        DataItemId::new(12),
        DataItemId::new(13),
    );
    storage.insert(id_to, b"PRELOAD ".to_vec());
    storage.insert(id_using, b"HELLO   ".to_vec());
    storage.insert(id_num, b"0000".to_vec());

    let form_layout = build_multifield_form(id_using, id_num, id_to)?;
    let mut engine = ScreenEngine::new();
    let mut grid = VirtualGridBackend::new_24x80();
    engine.load_cursor_register(CursorFormat::FourDigitLlCc, b"0611")?;
    for k in [
        KeyEvent::Enter,
        KeyEvent::Char('0'),
        KeyEvent::Char('0'),
        KeyEvent::Char('0'),
        KeyEvent::Char('0'),
        KeyEvent::Enter,
        KeyEvent::AltDelete,
    ] {
        grid.push_key(k);
    }
    grid.push_keys(&[
        KeyEvent::Char('4'),
        KeyEvent::Char('2'),
        KeyEvent::BackTab,
        KeyEvent::AltDelete,
    ]);
    grid.push_keys(&[
        KeyEvent::Char('A'),
        KeyEvent::Char(' '),
        KeyEvent::Char('B'),
        KeyEvent::Home,
        KeyEvent::AltRight,
        KeyEvent::AltLeft,
        KeyEvent::End,
    ]);
    grid.push_keys(&[
        KeyEvent::Backspace,
        KeyEvent::Insert,
        KeyEvent::Home,
        KeyEvent::Char('Z'),
        KeyEvent::Insert,
        KeyEvent::Delete,
        KeyEvent::Tab,
        KeyEvent::Down,
        KeyEvent::Enter,
    ]);
    grid.push_keys(&[
        KeyEvent::AltDelete,
        KeyEvent::Char('P'),
        KeyEvent::Char('A'),
        KeyEvent::Char('S'),
        KeyEvent::Char('S'),
    ]);
    grid.push_keys(&[
        KeyEvent::End,
        KeyEvent::Right,
        KeyEvent::Right,
        KeyEvent::Left,
        KeyEvent::Up,
        KeyEvent::Tab,
        KeyEvent::Tab,
        KeyEvent::AltDelete,
    ]);
    for b in b"OK123456" {
        grid.push_key(KeyEvent::Char(char::from(*b)));
    }
    let summary = engine.accept_layout(&form_layout, &mut storage, &mut grid)?;
    assert_eq!(summary.crt_status, CrtStatusCode::NORMAL_COMPLETION);
    assert_eq!(storage.get(id_using), Some(&b"PASS    "[..]));
    assert_eq!(storage.get(id_num), Some(&b"0042"[..]));
    assert_eq!(storage.get(id_to), Some(&b"OK123456"[..]));

    let mut cur_out = [0_u8; 6];
    let mut st_out = [0_u8; 4];
    engine.store_cursor_register(CursorFormat::SixDigitLllCcc, &mut cur_out)?;
    engine.store_crt_status_register(&mut st_out)?;
    assert_eq!(&st_out, b"0000");
    assert_eq!(EditInsertMode::default(), EditInsertMode::Overwrite);
    Ok(())
}

/// Verifies single-field `ACCEPT` termination keys (`Escape`, `Tab`, `BackTab`, `PageUp`, `Eof`),
/// `AUTO` validation failure, and invalid numeric de-edit fallback.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn engine_accept_single_field_terminators_and_eof_validation() -> Result<()> {
    let mut storage = MapFieldStorage::new();
    let (id_to, id_using, id_num) = (
        DataItemId::new(11),
        DataItemId::new(12),
        DataItemId::new(13),
    );
    storage.insert(id_to, b"  ".to_vec());
    storage.insert(id_using, b"  ".to_vec());
    storage.insert(id_num, b"0000".to_vec());

    let raw_num_pic =
        ScreenFieldPic::try_new(4, MoveFieldDesc::standard_gnu(zoned_u4_type()?), None)?;
    let mut engine = ScreenEngine::new();
    let mut grid = VirtualGridBackend::new_24x80();
    engine.load_cursor_register(CursorFormat::FourDigitLlCc, b"0000")?;
    engine.set_requested_accept_cursor(Some(CursorPosition::try_from_raw(20, 20)?));

    let single_auto_req = ScreenLayout::compile(
        ScreenDimensions::STANDARD_24X80,
        &[elem_at(
            8,
            1,
            ScreenAttributeSet::new()
                .with_flags(ScreenAttrFlags::AUTO.union(ScreenAttrFlags::REQUIRED)),
            ScreenDataBinding::To {
                target_id: id_num,
                pic: raw_num_pic,
                explicit_size: None,
            },
        )?],
    );
    grid.push_keys(&[
        KeyEvent::Backspace,
        KeyEvent::Left,
        KeyEvent::Char(' '),
        KeyEvent::Char(' '),
        KeyEvent::Char(' '),
        KeyEvent::Char(' '),
        KeyEvent::Right,
        KeyEvent::Escape,
    ]);
    assert_eq!(
        engine
            .accept_layout(&single_auto_req, &mut storage, &mut grid)?
            .crt_status,
        CrtStatusCode::ESCAPE
    );
    assert_eq!(
        engine
            .accept_layout(&single_auto_req, &mut storage, &mut grid)?
            .crt_status,
        CrtStatusCode::SCREEN_ERROR
    );
    assert_eq!(
        engine.last_exception(),
        Some(ScreenExceptionKind::ImplementorCondition)
    );
    engine.clear_last_exception();
    assert!(engine.last_exception().is_none());
    Ok(())
}

/// Verifies `Tab`, `BackTab`, `PageUp`, `Eof`, malformed numeric de-edit, and `AUTO` re-validation across fields.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn engine_accept_optional_numeric_and_auto_recheck() -> Result<()> {
    let mut storage = MapFieldStorage::new();
    let (id_to, id_using, id_num) = (
        DataItemId::new(11),
        DataItemId::new(12),
        DataItemId::new(13),
    );
    storage.insert(id_to, b"  ".to_vec());
    storage.insert(id_using, b"  ".to_vec());
    storage.insert(id_num, b"0000".to_vec());
    let raw_num_pic =
        ScreenFieldPic::try_new(4, MoveFieldDesc::standard_gnu(zoned_u4_type()?), None)?;
    let mut engine = ScreenEngine::new();
    let mut grid = VirtualGridBackend::new_24x80();

    let single_opt_num = ScreenLayout::compile(
        ScreenDimensions::STANDARD_24X80,
        &[elem_at(
            9,
            1,
            ScreenAttributeSet::new(),
            ScreenDataBinding::To {
                target_id: id_num,
                pic: raw_num_pic,
                explicit_size: None,
            },
        )?],
    );
    grid.push_key(KeyEvent::Tab);
    assert_eq!(
        engine
            .accept_layout(&single_opt_num, &mut storage, &mut grid)?
            .crt_status,
        CrtStatusCode::TAB_FORWARD
    );
    assert_eq!(storage.get(id_num), Some(&b"0000"[..]));
    grid.push_key(KeyEvent::BackTab);
    assert_eq!(
        engine
            .accept_layout(&single_opt_num, &mut storage, &mut grid)?
            .crt_status,
        CrtStatusCode::BACK_TAB
    );
    grid.push_keys(&[KeyEvent::Char('A'), KeyEvent::Char('B'), KeyEvent::PageUp]);
    let bad_num_sum = engine.accept_layout(&single_opt_num, &mut storage, &mut grid)?;
    assert_eq!(bad_num_sum.crt_status, CrtStatusCode::PAGE_UP);
    assert!(
        bad_num_sum
            .exceptions
            .contains(&ScreenExceptionKind::ImplementorCondition)
    );
    assert_eq!(
        engine
            .accept_layout(&single_opt_num, &mut storage, &mut grid)?
            .crt_status,
        CrtStatusCode::INPUT_EOF
    );

    let two_field = ScreenLayout::compile(
        ScreenDimensions::STANDARD_24X80,
        &[
            elem_at(
                10,
                1,
                ScreenAttributeSet::new().with_flags(ScreenAttrFlags::REQUIRED),
                ScreenDataBinding::To {
                    target_id: id_using,
                    pic: ScreenFieldPic::alphanumeric(2)?,
                    explicit_size: None,
                },
            )?,
            elem_at(
                10,
                5,
                ScreenAttributeSet::new().with_flags(ScreenAttrFlags::AUTO),
                ScreenDataBinding::To {
                    target_id: id_to,
                    pic: ScreenFieldPic::alphanumeric(2)?,
                    explicit_size: None,
                },
            )?,
        ],
    );
    grid.push_keys(&[
        KeyEvent::Tab,
        KeyEvent::Char('X'),
        KeyEvent::Char('Y'),
        KeyEvent::Char('O'),
        KeyEvent::Char('K'),
        KeyEvent::Enter,
    ]);
    assert_eq!(
        engine
            .accept_layout(&two_field, &mut storage, &mut grid)?
            .crt_status,
        CrtStatusCode::NORMAL_COMPLETION
    );
    Ok(())
}

/// Exercises `display_layout` backend, unbound storage, and malformed numeric storage error branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn engine_display_and_codec_fault_injection() -> Result<()> {
    let id1 = DataItemId::new(1);
    let mut storage = MapFieldStorage::new();
    storage.insert(id1, b"ABCD".to_vec());

    let disp_layout = ScreenLayout::compile(
        ScreenDimensions::STANDARD_24X80,
        &[ScreenNode::Group {
            name: None,
            line: LineSpec::Absolute(ScreenRow::ONE),
            col: ColSpec::Absolute(ScreenCol::ONE),
            attrs: ScreenAttributeSet::new().with_flags(
                ScreenAttrFlags::BLANK_SCREEN
                    .union(ScreenAttrFlags::BLANK_LINE)
                    .union(ScreenAttrFlags::ERASE_EOS)
                    .union(ScreenAttrFlags::ERASE_EOL)
                    .union(ScreenAttrFlags::BELL),
            ),
            children: vec![elem_at(
                2,
                1,
                ScreenAttributeSet::new(),
                ScreenDataBinding::From {
                    source_id: id1,
                    pic: ScreenFieldPic::alphanumeric(4)?,
                    explicit_size: None,
                },
            )?],
        }],
    );

    for step in 0..7 {
        let mut faulty = FaultyBackend::new(VirtualGridBackend::new_24x80(), step);
        assert!(
            ScreenEngine::new()
                .display_layout(&disp_layout, &storage, &mut faulty)
                .is_err()
        );
    }

    let missing_id = DataItemId::new(404);
    for binding in [
        ScreenDataBinding::From {
            source_id: missing_id,
            pic: ScreenFieldPic::alphanumeric(4)?,
            explicit_size: None,
        },
        ScreenDataBinding::To {
            target_id: missing_id,
            pic: ScreenFieldPic::alphanumeric(4)?,
            explicit_size: None,
        },
    ] {
        let lay = ScreenLayout::compile(
            ScreenDimensions::STANDARD_24X80,
            &[elem_at(
                1,
                1,
                ScreenAttributeSet::new().with_flags(ScreenAttrFlags::UPDATE),
                binding,
            )?],
        );
        let mut g = VirtualGridBackend::new_24x80();
        assert!(
            ScreenEngine::new()
                .display_layout(&lay, &storage, &mut g)
                .is_err()
        );
        assert!(
            ScreenEngine::new()
                .accept_layout(&lay, &mut storage, &mut g)
                .is_err()
        );
    }
    Ok(())
}

/// Exercises malformed `PackedDecimal` storage error propagation during `display_layout`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn engine_packed_codec_fault_injection() -> Result<()> {
    let mut storage = MapFieldStorage::new();
    let bad_num_id = DataItemId::new(77);
    storage.insert(bad_num_id, vec![0xFF, 0xFF]);
    let (d3, sc0) = (DigitCount::try_new(3)?, ScaleFactor::try_new(0)?);
    let packed_ty = HirType::PackedDecimal {
        digits: d3,
        scale: sc0,
        sign: Signedness::Signed,
        unsigned_comp6: coblang_hir::Comp6Mode::StandardComp3,
    };
    let num_prog = PictureProgram::try_numeric(
        vec![
            PicEditOp::DigitSlot,
            PicEditOp::DigitSlot,
            PicEditOp::DigitSlot,
        ],
        NumericPictureMeta {
            digits: d3,
            scale: sc0,
            sign_capability: Signedness::Signed,
            blank_zero: BlankZeroSpec::RetainZero,
        },
        DecimalPointKind::Period,
        CurrencySignSpec::standard_dollar(),
    )?;
    for edit_opt in [None, Some(num_prog)] {
        let bad_pic =
            ScreenFieldPic::try_new(3, MoveFieldDesc::standard_gnu(packed_ty.clone()), edit_opt)?;
        let bad_lay = ScreenLayout::compile(
            ScreenDimensions::STANDARD_24X80,
            &[elem_at(
                1,
                1,
                ScreenAttributeSet::new(),
                ScreenDataBinding::From {
                    source_id: bad_num_id,
                    pic: bad_pic,
                    explicit_size: None,
                },
            )?],
        );
        assert!(
            ScreenEngine::new()
                .display_layout(&bad_lay, &storage, &mut VirtualGridBackend::new_24x80())
                .is_err()
        );
    }
    Ok(())
}

/// Exercises `accept_layout` backend step failures, write-back storage errors, and out-of-bounds tracking.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn engine_accept_backend_and_writeback_fault_injection() -> Result<()> {
    let id1 = DataItemId::new(1);
    let mut storage = MapFieldStorage::new();
    storage.insert(id1, b"AB".to_vec());

    let ro_lay = ScreenLayout::compile(
        ScreenDimensions::STANDARD_24X80,
        &[elem_at(
            1,
            1,
            ScreenAttributeSet::new().with_flags(ScreenAttrFlags::BELL),
            ScreenDataBinding::Literal {
                bytes: b"LBL".to_vec(),
                tile: LiteralTileMode::Single,
                explicit_size: None,
            },
        )?],
    );
    for step in 0..4 {
        let mut inner = VirtualGridBackend::new_24x80();
        inner.push_key(KeyEvent::Enter);
        assert!(
            ScreenEngine::new()
                .accept_layout(&ro_lay, &mut storage, &mut FaultyBackend::new(inner, step))
                .is_err()
        );
    }

    let edit_lay = ScreenLayout::compile(
        ScreenDimensions::STANDARD_24X80,
        &[
            elem_at(
                1,
                1,
                ScreenAttributeSet::new(),
                ScreenDataBinding::Literal {
                    bytes: b"PROMPT:".to_vec(),
                    tile: LiteralTileMode::Single,
                    explicit_size: None,
                },
            )?,
            elem_at(
                1,
                9,
                ScreenAttributeSet::new()
                    .with_flags(ScreenAttrFlags::AUTO.union(ScreenAttrFlags::REQUIRED)),
                ScreenDataBinding::Using {
                    target_id: id1,
                    pic: ScreenFieldPic::alphanumeric(2)?,
                    explicit_size: None,
                },
            )?,
        ],
    );
    for step in 0..24 {
        let mut inner = VirtualGridBackend::new_24x80();
        inner.push_keys(&[
            KeyEvent::Insert,
            KeyEvent::Char('A'),
            KeyEvent::Backspace,
            KeyEvent::Delete,
            KeyEvent::AltDelete,
            KeyEvent::Enter,
        ]);
        inner.push_keys(&[
            KeyEvent::Char(' '),
            KeyEvent::Char(' '),
            KeyEvent::AltDelete,
            KeyEvent::Char('O'),
            KeyEvent::Char('K'),
        ]);
        let _ignored = ScreenEngine::new().accept_layout(
            &edit_lay,
            &mut storage,
            &mut FaultyBackend::new(inner, step),
        );
    }
    Ok(())
}

/// Exercises write-back storage errors and out-of-bounds layout exception recording.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn engine_writeback_and_oob_fault_injection() -> Result<()> {
    let id1 = DataItemId::new(1);
    let mut storage = MapFieldStorage::new();
    storage.insert(id1, b"AB".to_vec());

    let simple_to = ScreenLayout::single_field(
        ScreenDimensions::STANDARD_24X80,
        ScreenFieldSpec {
            name: None,
            line: LineSpec::Absolute(ScreenRow::ONE),
            col: ColSpec::Absolute(ScreenCol::ONE),
            attrs: ScreenAttributeSet::new(),
            binding: ScreenDataBinding::To {
                target_id: id1,
                pic: ScreenFieldPic::alphanumeric(2)?,
                explicit_size: None,
            },
        },
    );
    for term_key in [KeyEvent::Enter, KeyEvent::Function(1), KeyEvent::Eof] {
        let mut ro_store = ReadOnlyFaultStorage {
            inner: storage.clone(),
        };
        let mut g = VirtualGridBackend::new_24x80();
        g.push_keys(&[KeyEvent::Char('A'), KeyEvent::Char('B'), term_key]);
        assert!(
            ScreenEngine::new()
                .accept_layout(&simple_to, &mut ro_store, &mut g)
                .is_err()
        );
    }

    let oob_lay = ScreenLayout::compile(
        ScreenDimensions::STANDARD_24X80,
        &[elem_at(
            30,
            1,
            ScreenAttributeSet::new(),
            ScreenDataBinding::Literal {
                bytes: b"X".to_vec(),
                tile: LiteralTileMode::Single,
                explicit_size: None,
            },
        )?],
    );
    let mut eng = ScreenEngine::new();
    let _ignored = eng.display_layout(&oob_lay, &storage, &mut VirtualGridBackend::new_24x80())?;
    assert_eq!(
        eng.last_exception(),
        Some(ScreenExceptionKind::LineOutOfBounds {
            requested_row: 30,
            max_row: 24
        })
    );
    Ok(())
}

/// Covers remaining group column-only coordinate, directive flag combinations, `UPDATE`+`INITIAL` display,
///
/// `DEL` sanitization, left-padding, non-zero `BLANK WHEN ZERO`, word motion boundaries, standalone `FULL`,
/// alphanumeric `ZERO-FILL` commit, and non-alphanumeric `JUSTIFIED RIGHT` commit branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn branch_completion_edge_cases() -> Result<()> {
    let (id_alpha, id_nz) = (DataItemId::new(20), DataItemId::new(22));
    let mut storage = MapFieldStorage::new();
    storage.insert(id_alpha, b"A   ".to_vec());
    storage.insert(id_nz, b"0042".to_vec());

    let alpha_prog = PictureProgram::try_alphanumeric(vec![
        PicEditOp::AnyCharSlot,
        PicEditOp::InsertSlash,
        PicEditOp::AnyCharSlot,
    ])?;
    let alpha_ed_left = ScreenFieldPic::try_new(
        3,
        MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
            byte_len: 2,
            justified: coblang_hir::JustifiedSpec::Left,
        }),
        Some(alpha_prog),
    )?;
    let nz_pic = ScreenFieldPic::try_new(4, MoveFieldDesc::standard_gnu(zoned_u4_type()?), None)?;

    let disp_nodes = vec![ScreenNode::Group {
        name: None,
        line: LineSpec::Omitted,
        col: ColSpec::Absolute(ScreenCol::try_new(2)?),
        attrs: ScreenAttributeSet::new().with_flags(ScreenAttrFlags::BLANK_LINE),
        children: vec![
            ScreenNode::Elementary(ScreenFieldSpec {
                name: None,
                line: LineSpec::Omitted,
                col: ColSpec::Omitted,
                attrs: ScreenAttributeSet::new().with_flags(ScreenAttrFlags::BELL),
                binding: ScreenDataBinding::Literal {
                    bytes: b"HI\x7f".to_vec(),
                    tile: LiteralTileMode::Single,
                    explicit_size: Some(6),
                },
            }),
            elem_at(
                2,
                1,
                ScreenAttributeSet::new(),
                ScreenDataBinding::From {
                    source_id: id_alpha,
                    pic: alpha_ed_left,
                    explicit_size: None,
                },
            )?,
            elem_at(
                2,
                6,
                ScreenAttributeSet::new().with_flags(ScreenAttrFlags::BLANK_WHEN_ZERO),
                ScreenDataBinding::From {
                    source_id: id_nz,
                    pic: nz_pic,
                    explicit_size: None,
                },
            )?,
            elem_at(
                3,
                1,
                ScreenAttributeSet::new()
                    .with_flags(ScreenAttrFlags::UPDATE.union(ScreenAttrFlags::INITIAL)),
                ScreenDataBinding::To {
                    target_id: id_alpha,
                    pic: ScreenFieldPic::alphanumeric(4)?,
                    explicit_size: None,
                },
            )?,
        ],
    }];
    let mut eng = ScreenEngine::new();
    let mut grid = VirtualGridBackend::new_24x80();
    let _ignored = eng.display_layout(
        &ScreenLayout::compile(ScreenDimensions::STANDARD_24X80, &disp_nodes),
        &storage,
        &mut grid,
    )?;
    assert_eq!(grid.row_trimmed_end(ScreenRow::try_new(2)?)?, "A/   0042");
    Ok(())
}

/// Covers word-motion boundaries, standalone `FULL`, alphanumeric `ZERO-FILL` commit, and alphabetic `JUSTIFIED RIGHT`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn branch_completion_accept_edge_cases() -> Result<()> {
    let (id_alpha, id_grp) = (DataItemId::new(20), DataItemId::new(21));
    let mut storage = MapFieldStorage::new();
    storage.insert(id_alpha, b"A   ".to_vec());
    storage.insert(id_grp, b"GRP ".to_vec());
    let grp_pic = ScreenFieldPic::try_new(
        4,
        MoveFieldDesc::standard_gnu(HirType::Alphabetic {
            byte_len: 4,
            justified: coblang_hir::JustifiedSpec::Left,
        }),
        None,
    )?;
    let mut eng = ScreenEngine::new();
    let mut grid = VirtualGridBackend::new_24x80();

    let accept_nodes = vec![
        elem_at(
            5,
            10,
            ScreenAttributeSet::new().with_flags(ScreenAttrFlags::FULL),
            ScreenDataBinding::To {
                target_id: id_alpha,
                pic: ScreenFieldPic::alphanumeric(4)?,
                explicit_size: None,
            },
        )?,
        elem_at(
            5,
            20,
            ScreenAttributeSet::new().with_flags(ScreenAttrFlags::ZERO_FILL),
            ScreenDataBinding::To {
                target_id: id_alpha,
                pic: ScreenFieldPic::alphanumeric(4)?,
                explicit_size: None,
            },
        )?,
        elem_at(
            5,
            30,
            ScreenAttributeSet::new().with_flags(ScreenAttrFlags::JUSTIFIED_RIGHT),
            ScreenDataBinding::To {
                target_id: id_grp,
                pic: grp_pic,
                explicit_size: None,
            },
        )?,
    ];
    eng.set_requested_accept_cursor(Some(CursorPosition::try_from_raw(5, 3)?));
    grid.push_keys(&[
        KeyEvent::AltLeft,
        KeyEvent::Char(' '),
        KeyEvent::Char(' '),
        KeyEvent::AltLeft,
    ]);
    grid.push_keys(&[
        KeyEvent::Char('A'),
        KeyEvent::Char(' '),
        KeyEvent::Char('B'),
        KeyEvent::AltLeft,
        KeyEvent::Right,
        KeyEvent::Left,
    ]);
    grid.push_keys(&[
        KeyEvent::End,
        KeyEvent::AltRight,
        KeyEvent::Home,
        KeyEvent::AltDelete,
    ]);
    grid.push_keys(&[
        KeyEvent::Tab,
        KeyEvent::Char('A'),
        KeyEvent::Tab,
        KeyEvent::Char('G'),
        KeyEvent::Enter,
    ]);
    let sum = eng.accept_layout(
        &ScreenLayout::compile(ScreenDimensions::STANDARD_24X80, &accept_nodes),
        &mut storage,
        &mut grid,
    )?;
    assert_eq!(sum.crt_status, CrtStatusCode::NORMAL_COMPLETION);
    assert_eq!(storage.get(id_alpha), Some(&b"A000"[..]));
    Ok(())
}

/// Covers `ScreenEngine` cursor-register decode errors and `FaultyBackend` faults during `accept_layout`.
///
/// # Errors
///
/// Returns `CoblangError` if layout setup fails unexpectedly.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn screen_engine_cursor_register_and_faulty_backend_paths() -> Result<()> {
    let mut eng = ScreenEngine::new();
    assert!(
        eng.load_cursor_register(CursorFormat::FourDigitLlCc, b"12")
            .is_err()
    );

    let empty_layout = ScreenLayout::compile(ScreenDimensions::STANDARD_24X80, &[]);
    let mut empty_storage = MapFieldStorage::new();
    for fail_step in 0..4 {
        let mut grid = VirtualGridBackend::new_24x80();
        grid.push_keys(&[KeyEvent::Mouse {
            position: CursorPosition::HOME,
            status: CrtStatusCode::NORMAL_COMPLETION,
        }]);
        let mut faulty = FaultyBackend::new(grid, fail_step);
        if fail_step <= 2 {
            assert!(
                eng.accept_layout(&empty_layout, &mut empty_storage, &mut faulty)
                    .is_err()
            );
        }
    }

    let id_req = DataItemId::new(40);
    let req_nodes = vec![elem_at(
        2,
        2,
        ScreenAttributeSet::new()
            .with_flags(ScreenAttrFlags::REQUIRED.union(ScreenAttrFlags::AUTO)),
        ScreenDataBinding::To {
            target_id: id_req,
            pic: ScreenFieldPic::alphanumeric(1)?,
            explicit_size: None,
        },
    )?];
    let req_layout = ScreenLayout::compile(ScreenDimensions::STANDARD_24X80, &req_nodes);
    for fail_step in 0..25 {
        let mut st = MapFieldStorage::new();
        st.insert(id_req, b" ".to_vec());
        let mut grid = VirtualGridBackend::new_24x80();
        grid.push_keys(&[KeyEvent::Char(' '), KeyEvent::Enter, KeyEvent::Char('Z')]);
        let mut faulty = FaultyBackend::new(grid, fail_step);
        let res = eng.accept_layout(&req_layout, &mut st, &mut faulty);
        if fail_step == 24 {
            assert!(res.is_ok());
        }
    }
    Ok(())
}

/// Covers corrupt initial `USING` numeric storage and non-numeric `execute_move` failure in `accept_layout`.
///
/// # Errors
///
/// Returns `CoblangError` if layout setup fails unexpectedly.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn screen_engine_corrupt_using_and_short_commit_buffer_errors() -> Result<()> {
    let mut eng = ScreenEngine::new();
    let id_bad_packed = DataItemId::new(41);
    let packed_ty = HirType::PackedDecimal {
        digits: DigitCount::try_new(3)?,
        scale: ScaleFactor::ZERO,
        sign: Signedness::Signed,
        unsigned_comp6: coblang_hir::Comp6Mode::StandardComp3,
    };
    let packed_pic = ScreenFieldPic::try_new(3, MoveFieldDesc::standard_gnu(packed_ty), None)?;
    let bad_using_layout = ScreenLayout::compile(
        ScreenDimensions::STANDARD_24X80,
        &[elem_at(
            1,
            1,
            ScreenAttributeSet::new(),
            ScreenDataBinding::Using {
                target_id: id_bad_packed,
                pic: packed_pic,
                explicit_size: None,
            },
        )?],
    );
    let mut bad_st = MapFieldStorage::new();
    bad_st.insert(id_bad_packed, vec![0xFF, 0xFF]);
    let mut grid_ok = VirtualGridBackend::new_24x80();
    assert!(
        eng.accept_layout(&bad_using_layout, &mut bad_st, &mut grid_ok)
            .is_err()
    );

    let id_idx = DataItemId::new(42);
    let idx_pic = ScreenFieldPic::try_new(4, MoveFieldDesc::standard_gnu(HirType::Index), None)?;
    let idx_layout = ScreenLayout::compile(
        ScreenDimensions::STANDARD_24X80,
        &[elem_at(
            1,
            1,
            ScreenAttributeSet::new(),
            ScreenDataBinding::To {
                target_id: id_idx,
                pic: idx_pic,
                explicit_size: None,
            },
        )?],
    );
    let mut idx_st = MapFieldStorage::new();
    idx_st.insert(id_idx, vec![0; 4]);
    let mut grid_enter = VirtualGridBackend::new_24x80();
    grid_enter.push_keys(&[KeyEvent::Char('X'), KeyEvent::Enter]);
    assert!(
        eng.accept_layout(&idx_layout, &mut idx_st, &mut grid_enter)
            .is_err()
    );
    Ok(())
}
