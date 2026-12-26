//! Modularized integration tests for `screen_suite`.

use coblang_common::{
    CoblangError, DataItemId, DigitCount, LevelNumber, Result, ScaleFactor, SymbolId,
};
use coblang_hir::{BlankZeroSpec, HirType, NumericSignSpec, PicEditOp, Signedness};
use coblang_pic::{
    CurrencySignSpec, DecimalPointKind, MoveFieldDesc, NumericPictureMeta, PictureProgram,
};
use coblang_rt_core::exceptions::ExceptionCode;
use coblang_screen::{
    AnsiVt100Backend, AtCompactSpec, CellStyle, ColSpec, ColorIntensity, CrtStatusCode,
    CursorFormat, CursorPosition, CursorVisibility, EditInsertMode, FieldStorage, KeyEvent,
    LevelScreenEntry, LineSpec, LiteralTileMode, MapFieldStorage, PromptSpec, ResolvedScreenField,
    ScreenAttrFlags, ScreenAttributeSet, ScreenCell, ScreenCol, ScreenColor, ScreenDataBinding,
    ScreenDimensions, ScreenEngine, ScreenExceptionKind, ScreenFieldPic, ScreenFieldSpec,
    ScreenLayout, ScreenNode, ScreenRow, TerminalBackend, VirtualGridBackend,
    decode_next_key_event, format_ansi_sgr, format_field_for_screen_display, translate_cell_char,
};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::{self, Cursor, Read, Write};
use std::rc::Rc;

/// Child test slice `screen_engine_display_accept`.
mod screen_engine_display_accept;

/// Shared byte buffer writer with configurable step-count I/O fault injection.
#[derive(Clone)]
struct StepWriter {
    /// Captured output bytes.
    buf: Rc<RefCell<Vec<u8>>>,
    /// Current operation counter (`write` + `flush`).
    calls: Rc<RefCell<usize>>,
    /// Optional 0-based call index at which to return an `io::Error`.
    fail_on_call: Option<usize>,
}

impl StepWriter {
    /// Creates an infallible [`StepWriter`] capturing output into an internal buffer.
    fn capture() -> (Self, Rc<RefCell<Vec<u8>>>) {
        let buf = Rc::new(RefCell::new(Vec::new()));
        let writer = Self {
            buf: Rc::clone(&buf),
            calls: Rc::new(RefCell::new(0)),
            fail_on_call: None,
        };
        (writer, buf)
    }

    /// Creates a [`StepWriter`] that fails on `call_idx`.
    ///
    /// # Arguments
    ///
    /// * `call_idx` - Test `usize` call idx argument.
    fn failing_at(call_idx: usize) -> Self {
        Self {
            buf: Rc::new(RefCell::new(Vec::new())),
            calls: Rc::new(RefCell::new(0)),
            fail_on_call: Some(call_idx),
        }
    }

    /// Increments call counter and returns `Err` when `fail_on_call` matches.
    ///
    /// # Errors
    ///
    /// Returns `io::Error` if an underlying filesystem or I/O stream operation fails.
    fn check_step(&self) -> io::Result<()> {
        let cur = *self.calls.borrow();
        *self.calls.borrow_mut() = cur.saturating_add(1);
        if self.fail_on_call == Some(cur) {
            Err(io::Error::other("injected writer fault"))
        } else {
            Ok(())
        }
    }
}

impl Write for StepWriter {
    /// Appends `data` unless `fail_on_call` triggers on this step.
    ///
    /// # Arguments
    ///
    /// * `data` - Test `&[u8]` data argument.
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.check_step()?;
        self.buf.borrow_mut().extend_from_slice(data);
        Ok(data.len())
    }

    /// Flushes output unless `fail_on_call` triggers on this step.
    fn flush(&mut self) -> io::Result<()> {
        self.check_step()
    }
}

/// Byte stream reader with configurable step-count I/O fault injection.
struct StepReader {
    /// Queued input bytes.
    data: VecDeque<u8>,
    /// Current `read` call index.
    calls: usize,
    /// Optional 0-based `read` call index at which to fail.
    fail_on_call: Option<usize>,
}

impl StepReader {
    /// Creates a [`StepReader`] over `bytes` that fails on `fail_on_call` (`None` for never).
    ///
    /// # Arguments
    ///
    /// * `bytes` - Test `&[u8]` bytes argument.
    /// * `fail_on_call` - Test `Option<usize>` fail on call argument.
    fn new(bytes: &[u8], fail_on_call: Option<usize>) -> Self {
        Self {
            data: bytes.iter().copied().collect(),
            calls: 0,
            fail_on_call,
        }
    }
}

impl Read for StepReader {
    /// Reads at most one byte into `buf` unless `fail_on_call` triggers.
    ///
    /// # Arguments
    ///
    /// * `buf` - Test `&mut [u8]` buf argument.
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let cur = self.calls;
        self.calls = cur.saturating_add(1);
        if self.fail_on_call == Some(cur) {
            return Err(io::Error::other("injected reader fault"));
        }
        let Some(slot) = buf.first_mut() else {
            return Ok(0);
        };
        let Some(next) = self.data.pop_front() else {
            return Ok(0);
        };
        *slot = next;
        Ok(1)
    }
}

/// [`TerminalBackend`] wrapper injecting deterministic backend errors on call `fail_at`.
struct FaultyBackend {
    /// Underlying [`VirtualGridBackend`].
    inner: VirtualGridBackend,
    /// Current fallible call index.
    calls: usize,
    /// Call index that triggers [`CoblangError::ScreenBackend`].
    fail_at: usize,
}

impl FaultyBackend {
    /// Creates a [`FaultyBackend`] wrapping `inner` and failing on `fail_at`.
    ///
    /// # Arguments
    ///
    /// * `inner` - Test `VirtualGridBackend` inner argument.
    /// * `fail_at` - Test `usize` fail at argument.
    const fn new(inner: VirtualGridBackend, fail_at: usize) -> Self {
        Self {
            inner,
            calls: 0,
            fail_at,
        }
    }

    /// Checks whether the current backend operation should fail.
    ///
    /// # Errors
    ///
    /// Returns `CoblangError::ScreenBackend` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
    fn step(&mut self) -> Result<()> {
        let cur = self.calls;
        self.calls = cur.saturating_add(1);
        if cur == self.fail_at {
            Err(CoblangError::ScreenBackend {
                message: format!("injected backend failure at step {cur}"),
            })
        } else {
            Ok(())
        }
    }
}

impl TerminalBackend for FaultyBackend {
    /// Delegates [`TerminalBackend::dimensions`] to `self.inner`.
    fn dimensions(&self) -> ScreenDimensions {
        self.inner.dimensions()
    }

    /// Delegates [`TerminalBackend::cursor`] to `self.inner`.
    fn cursor(&self) -> CursorPosition {
        self.inner.cursor()
    }

    /// Delegates [`TerminalBackend::cursor_visibility`] to `self.inner`.
    fn cursor_visibility(&self) -> CursorVisibility {
        self.inner.cursor_visibility()
    }

    /// Injects fault if scheduled, otherwise delegates [`TerminalBackend::set_cursor`].
    ///
    /// # Arguments
    ///
    /// * `pos` - Test `CursorPosition` pos argument.
    fn set_cursor(&mut self, pos: CursorPosition) -> Result<()> {
        self.step()?;
        self.inner.set_cursor(pos)
    }

    /// Injects fault if scheduled, otherwise delegates [`TerminalBackend::set_cursor_visibility`].
    ///
    /// # Arguments
    ///
    /// * `visibility` - Test `CursorVisibility` visibility argument.
    fn set_cursor_visibility(&mut self, visibility: CursorVisibility) -> Result<()> {
        self.step()?;
        self.inner.set_cursor_visibility(visibility)
    }

    /// Injects fault if scheduled, otherwise delegates [`TerminalBackend::clear_screen`].
    ///
    /// # Arguments
    ///
    /// * `style` - Test `CellStyle` style argument.
    fn clear_screen(&mut self, style: CellStyle) -> Result<()> {
        self.step()?;
        self.inner.clear_screen(style)
    }

    /// Injects fault if scheduled, otherwise delegates [`TerminalBackend::clear_line`].
    ///
    /// # Arguments
    ///
    /// * `row` - Test `ScreenRow` row argument.
    /// * `style` - Test `CellStyle` style argument.
    fn clear_line(&mut self, row: ScreenRow, style: CellStyle) -> Result<()> {
        self.step()?;
        self.inner.clear_line(row, style)
    }

    /// Injects fault if scheduled, otherwise delegates [`TerminalBackend::erase_to_end_of_line`].
    ///
    /// # Arguments
    ///
    /// * `pos` - Test `CursorPosition` pos argument.
    /// * `style` - Test `CellStyle` style argument.
    fn erase_to_end_of_line(&mut self, pos: CursorPosition, style: CellStyle) -> Result<()> {
        self.step()?;
        self.inner.erase_to_end_of_line(pos, style)
    }

    /// Injects fault if scheduled, otherwise delegates [`TerminalBackend::erase_to_end_of_screen`].
    ///
    /// # Arguments
    ///
    /// * `pos` - Test `CursorPosition` pos argument.
    /// * `style` - Test `CellStyle` style argument.
    fn erase_to_end_of_screen(&mut self, pos: CursorPosition, style: CellStyle) -> Result<()> {
        self.step()?;
        self.inner.erase_to_end_of_screen(pos, style)
    }

    /// Injects fault if scheduled, otherwise delegates [`TerminalBackend::ring_bell`].
    fn ring_bell(&mut self) -> Result<()> {
        self.step()?;
        self.inner.ring_bell()
    }

    /// Injects fault if scheduled, otherwise delegates [`TerminalBackend::write_span`].
    ///
    /// # Arguments
    ///
    /// * `pos` - Test `CursorPosition` pos argument.
    /// * `text` - Test `&str` text argument.
    /// * `style` - Test `CellStyle` style argument.
    fn write_span(
        &mut self,
        pos: CursorPosition,
        text: &str,
        style: CellStyle,
    ) -> Result<CursorPosition> {
        self.step()?;
        self.inner.write_span(pos, text, style)
    }

    /// Injects fault if scheduled, otherwise delegates [`TerminalBackend::flush`].
    fn flush(&mut self) -> Result<()> {
        self.step()?;
        self.inner.flush()
    }

    /// Injects fault if scheduled, otherwise delegates [`TerminalBackend::read_key`].
    fn read_key(&mut self) -> Result<KeyEvent> {
        self.step()?;
        self.inner.read_key()
    }
}

/// [`FieldStorage`] wrapper that succeeds on `read_field` and fails on `write_field_mut` when configured.
struct ReadOnlyFaultStorage {
    /// Backing storage map.
    inner: MapFieldStorage,
}

impl FieldStorage for ReadOnlyFaultStorage {
    /// Reads field bytes from `self.inner`.
    ///
    /// # Arguments
    ///
    /// * `id` - Test `DataItemId` id argument.
    fn read_field(&self, id: DataItemId) -> Result<&[u8]> {
        self.inner.read_field(id)
    }

    /// Always returns [`CoblangError::ScreenBackend`] to test write-back failure propagation.
    ///
    /// # Arguments
    ///
    /// * `_id` - Test `DataItemId` id argument.
    fn write_field_mut(&mut self, _id: DataItemId) -> Result<&mut [u8]> {
        Err(CoblangError::ScreenBackend {
            message: String::from("read-only fault storage"),
        })
    }
}

/// Builds a standard 4-digit unsigned zoned decimal [`HirType`].
///
/// # Errors
///
/// Returns `CoblangError` if `try_new` or a downstream fallible operation fails.
fn zoned_u4_type() -> Result<HirType> {
    Ok(HirType::ZonedDecimal {
        digits: DigitCount::try_new(4)?,
        scale: ScaleFactor::try_new(0)?,
        sign: NumericSignSpec::Unsigned,
        blank_zero: BlankZeroSpec::RetainZero,
    })
}

/// Builds a `ScreenFieldSpec` with `Absolute` coordinates (`row`, `col`), `attrs`, and `binding`.
///
/// # Arguments
///
/// * `row` - Test `u16` row argument.
/// * `col` - Test `u16` col argument.
/// * `attrs` - Test `ScreenAttributeSet` attrs argument.
/// * `binding` - Test `ScreenDataBinding` binding argument.
///
/// # Errors
///
/// Returns `CoblangError` if `try_new` or a downstream fallible operation fails.
fn elem_at(
    row: u16,
    col: u16,
    attrs: ScreenAttributeSet,
    binding: ScreenDataBinding,
) -> Result<ScreenNode> {
    Ok(ScreenNode::Elementary(ScreenFieldSpec {
        name: None,
        line: LineSpec::Absolute(ScreenRow::try_new(row)?),
        col: ColSpec::Absolute(ScreenCol::try_new(col)?),
        attrs,
        binding,
    }))
}

/// Constructs the 3-field `SCREEN SECTION` layout used to test multi-field `ACCEPT` navigation.
///
/// # Arguments
///
/// * `id_using` - Test `DataItemId` id using argument.
/// * `id_num` - Test `DataItemId` id num argument.
/// * `id_to` - Test `DataItemId` id to argument.
///
/// # Errors
///
/// Returns `CoblangError` if `zoned_u4_type`, `alphanumeric` or a downstream fallible operation fails.
fn build_multifield_form(
    id_using: DataItemId,
    id_num: DataItemId,
    id_to: DataItemId,
) -> Result<ScreenLayout> {
    let raw_num_pic =
        ScreenFieldPic::try_new(4, MoveFieldDesc::standard_gnu(zoned_u4_type()?), None)?;
    let nodes = vec![
        elem_at(
            6,
            1,
            ScreenAttributeSet::new()
                .with_flags(
                    ScreenAttrFlags::AUTO
                        .union(ScreenAttrFlags::REQUIRED)
                        .union(ScreenAttrFlags::FULL)
                        .union(ScreenAttrFlags::SECURE),
                )
                .with_prompt(PromptSpec::UNDERSCORE),
            ScreenDataBinding::Using {
                target_id: id_using,
                pic: ScreenFieldPic::alphanumeric(4)?,
                explicit_size: None,
            },
        )?,
        elem_at(
            6,
            10,
            ScreenAttributeSet::new().with_flags(
                ScreenAttrFlags::REQUIRED
                    .union(ScreenAttrFlags::ZERO_FILL)
                    .union(ScreenAttrFlags::INITIAL),
            ),
            ScreenDataBinding::To {
                target_id: id_num,
                pic: raw_num_pic,
                explicit_size: None,
            },
        )?,
        elem_at(
            6,
            20,
            ScreenAttributeSet::new().with_flags(
                ScreenAttrFlags::UPDATE
                    .union(ScreenAttrFlags::JUSTIFIED_RIGHT)
                    .union(ScreenAttrFlags::AUTO),
            ),
            ScreenDataBinding::To {
                target_id: id_to,
                pic: ScreenFieldPic::alphanumeric(8)?,
                explicit_size: None,
            },
        )?,
    ];
    Ok(ScreenLayout::compile(
        ScreenDimensions::STANDARD_24X80,
        &nodes,
    ))
}

/// Verifies `ScreenRow`, `ScreenCol`, `ScreenDimensions`, and `ScreenColor` domain bounds and codecs.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn domain_coordinates_dimensions_and_colors() -> Result<()> {
    assert!(ScreenRow::try_new(0).is_err());
    assert!(ScreenRow::try_new(1000).is_err());
    let r5 = ScreenRow::try_new(5)?;
    let r10 = ScreenRow::try_new(10)?;
    assert_eq!(r5.get(), 5);
    assert_eq!(r5.zero_based_index(), 4);
    assert_eq!(r5.clamp_max(r10), r5);
    assert_eq!(r10.clamp_max(r5), r5);
    assert_eq!(r5.advance_clamped(3, r10).get(), 8);
    assert_eq!(r5.advance_clamped(20, r10), r10);
    assert_eq!(r5.retreat_clamped(2).get(), 3);
    assert_eq!(r5.retreat_clamped(9), ScreenRow::ONE);

    assert!(ScreenCol::try_new(0).is_err());
    assert!(ScreenCol::try_new(1000).is_err());
    let c4 = ScreenCol::try_new(4)?;
    let c12 = ScreenCol::try_new(12)?;
    assert_eq!(c4.get(), 4);
    assert_eq!(c4.zero_based_index(), 3);
    assert_eq!(c4.clamp_max(c12), c4);
    assert_eq!(c12.clamp_max(c4), c4);
    assert_eq!(c4.advance_clamped(5, c12).get(), 9);
    assert_eq!(c4.advance_clamped(25, c12), c12);
    assert_eq!(c4.retreat_clamped(2).get(), 2);
    assert_eq!(c4.retreat_clamped(9), ScreenCol::ONE);

    let custom_dims = ScreenDimensions::new(r10, c12);
    assert_eq!(custom_dims.cell_count(), 120);

    let dims_primary = ScreenDimensions::from_env_lookup(&mut |k| match k {
        "COB_SCREEN_LINES" => Some(String::from("43")),
        "COB_SCREEN_COLS" => Some(String::from("132")),
        _ => None,
    });
    assert_eq!(
        (dims_primary.rows.get(), dims_primary.cols.get()),
        (43, 132)
    );

    let dims_fallback = ScreenDimensions::from_env_lookup(&mut |k| match k {
        "LINES" => Some(String::from(" 25 ")),
        "COLUMNS" => Some(String::from("100")),
        _ => None,
    });
    assert_eq!(
        (dims_fallback.rows.get(), dims_fallback.cols.get()),
        (25, 100)
    );

    let dims_invalid = ScreenDimensions::from_env_lookup(&mut |k| match k {
        "COB_SCREEN_LINES" => Some(String::from("0")),
        "COB_SCREEN_COLS" => Some(String::from("not_a_number")),
        _ => None,
    });
    assert_eq!(dims_invalid, ScreenDimensions::STANDARD_24X80);
    assert_eq!(
        ScreenDimensions::from_env_lookup(&mut |_| None),
        ScreenDimensions::STANDARD_24X80
    );

    for code in 0_u8..=7 {
        let color = ScreenColor::from_cobol_code(code)?;
        assert_eq!(color.to_cobol_code(), code);
        assert!(color.ansi_fg_sgr() >= 30 && color.ansi_fg_sgr() <= 37);
        assert_eq!(color.ansi_bg_sgr(), color.ansi_fg_sgr() + 10);
    }
    assert!(ScreenColor::from_cobol_code(8).is_err());

    for ext in 0_u8..=15 {
        let (base, intensity) = ScreenColor::from_extended_code(ext)?;
        assert_eq!(base.to_cobol_code(), ext & 0x07);
        let exp_int = if ext < 8 {
            ColorIntensity::Standard
        } else {
            ColorIntensity::High
        };
        assert_eq!(intensity, exp_int);
    }
    assert!(ScreenColor::from_extended_code(16).is_err());

    for (kw, expected) in [
        ("black", ScreenColor::Black),
        ("BLUE", ScreenColor::Blue),
        ("Green", ScreenColor::Green),
        ("CYAN", ScreenColor::Cyan),
        ("RED", ScreenColor::Red),
        ("MAGENTA", ScreenColor::Magenta),
        ("BROWN", ScreenColor::Brown),
        ("YELLOW", ScreenColor::Brown),
        ("WHITE", ScreenColor::White),
    ] {
        assert_eq!(ScreenColor::from_keyword(kw)?, expected);
    }
    assert!(ScreenColor::from_keyword("CHARTREUSE").is_err());
    Ok(())
}

/// Verifies `CrtStatusCode`, `ScreenAttrFlags`, and `PromptSpec` operations.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn domain_crt_status_and_attribute_flags() -> Result<()> {
    assert!(CrtStatusCode::try_new(10_000).is_err());
    let st_ok = CrtStatusCode::try_new(2005)?;
    assert_eq!(st_ok, CrtStatusCode::ESCAPE);
    assert_eq!(st_ok.get(), 2005);
    assert_eq!(&st_ok.to_four_ascii_digits(), b"2005");
    assert!(CrtStatusCode::function_key(0).is_err());
    assert!(CrtStatusCode::function_key(65).is_err());
    let f12 = CrtStatusCode::function_key(12)?;
    assert_eq!(&f12.to_four_ascii_digits(), b"1012");

    assert_eq!(
        CrtStatusCode::NORMAL_COMPLETION.to_xopen_three_bytes(),
        [b'0', b'0', 0]
    );
    assert_eq!(f12.to_xopen_three_bytes(), [b'1', 12, 0]);
    assert_eq!(CrtStatusCode::ESCAPE.to_xopen_three_bytes(), [b'2', 5, 0]);
    assert_eq!(CrtStatusCode::TIMEOUT.to_xopen_three_bytes(), [b'9', 8, 0]);

    let mut short_reg = [0_u8; 2];
    assert!(f12.write_to_register(&mut short_reg).is_err());
    let mut xopen_reg = [0_u8; 3];
    f12.write_to_register(&mut xopen_reg)?;
    assert_eq!(xopen_reg, [b'1', 12, 0]);
    let mut std_reg = [0_u8; 4];
    f12.write_to_register(&mut std_reg)?;
    assert_eq!(&std_reg, b"1012");
    let mut wide_reg = [b'X'; 6];
    f12.write_to_register(&mut wide_reg)?;
    assert_eq!(&wide_reg, b"1012  ");

    let mut flags = ScreenAttrFlags::empty();
    assert!(flags.is_empty());
    flags.insert(ScreenAttrFlags::HIGHLIGHT);
    assert!(!flags.is_empty());
    assert!(flags.contains(ScreenAttrFlags::HIGHLIGHT));
    flags.remove(ScreenAttrFlags::HIGHLIGHT);
    assert!(flags.is_empty());
    let parent_hi = ScreenAttrFlags::HIGHLIGHT.union(ScreenAttrFlags::BLANK_SCREEN);
    let child_lo = parent_hi.inherit_into_child(ScreenAttrFlags::LOWLIGHT);
    assert!(child_lo.contains(ScreenAttrFlags::LOWLIGHT));
    assert!(!child_lo.contains(ScreenAttrFlags::HIGHLIGHT));
    assert!(!child_lo.contains(ScreenAttrFlags::BLANK_SCREEN));
    let child_hi = child_lo.inherit_into_child(ScreenAttrFlags::HIGHLIGHT);
    assert!(child_hi.contains(ScreenAttrFlags::HIGHLIGHT));
    assert!(!child_hi.contains(ScreenAttrFlags::LOWLIGHT));
    let child_keep = child_hi.inherit_into_child(ScreenAttrFlags::UNDERLINE);
    assert!(child_keep.contains(ScreenAttrFlags::HIGHLIGHT));
    assert!(child_keep.contains(ScreenAttrFlags::UNDERLINE));

    for kw in [
        "BELL",
        "BEEP",
        "HIGHLIGHT",
        "LOWLIGHT",
        "REVERSE-VIDEO",
        "REVERSE",
        "UNDERLINE",
        "BLINK",
        "LEFTLINE",
        "OVERLINE",
        "AUTO",
        "AUTO-SKIP",
        "AUTOTERMINATE",
        "SECURE",
        "NO-ECHO",
        "REQUIRED",
        "EMPTY-CHECK",
        "FULL",
        "LENGTH-CHECK",
        "PROMPT",
        "ZERO-FILL",
        "JUSTIFIED",
        "JUST",
        "UPDATE",
        "INITIAL",
        "GRAPHICS",
    ] {
        assert!(ScreenAttrFlags::from_keyword(kw).is_some());
    }
    assert!(ScreenAttrFlags::from_keyword("UNKNOWN-ATTR").is_none());

    assert_eq!(PromptSpec::default(), PromptSpec::UNDERSCORE);
    assert_eq!(PromptSpec::new('.').character, '.');
    assert_eq!(PromptSpec::new('\x00'), PromptSpec::UNDERSCORE);
    assert_eq!(CellStyle::default(), CellStyle::DEFAULT);
    Ok(())
}

/// Verifies `CursorPosition`, `CursorFormat`, `KeyEvent`, and `ScreenExceptionKind`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn domain_cursor_codecs_key_events_and_exceptions() -> Result<()> {
    let r5 = ScreenRow::try_new(5)?;
    let c4 = ScreenCol::try_new(4)?;
    assert_eq!(CursorPosition::default(), CursorPosition::HOME);
    assert!(CursorPosition::try_from_raw(0, 1).is_err());
    assert!(CursorPosition::try_from_raw(1, 0).is_err());
    let big_pos = CursorPosition::try_from_raw(150, 200)?;
    assert_eq!(
        big_pos.clamp_to(ScreenDimensions::STANDARD_24X80),
        CursorPosition::try_from_raw(24, 80)?
    );

    let mut cur4 = [0_u8; 4];
    let mut cur6 = [0_u8; 6];
    assert!(
        CursorFormat::FourDigitLlCc
            .encode(big_pos, &mut [0_u8; 3])
            .is_err()
    );
    assert!(
        CursorFormat::SixDigitLllCcc
            .encode(big_pos, &mut [0_u8; 5])
            .is_err()
    );
    CursorFormat::FourDigitLlCc.encode(big_pos, &mut cur4)?;
    assert_eq!(&cur4, b"9999");
    let small_pos = CursorPosition::try_from_raw(7, 15)?;
    CursorFormat::FourDigitLlCc.encode(small_pos, &mut cur4)?;
    assert_eq!(&cur4, b"0715");
    CursorFormat::SixDigitLllCcc.encode(big_pos, &mut cur6)?;
    assert_eq!(&cur6, b"150200");

    assert!(CursorFormat::FourDigitLlCc.decode(b"12").is_err());
    assert!(CursorFormat::SixDigitLllCcc.decode(b"1234").is_err());
    assert_eq!(CursorFormat::FourDigitLlCc.decode(b"0015")?, None);
    assert_eq!(CursorFormat::FourDigitLlCc.decode(b"0700")?, None);
    assert_eq!(CursorFormat::FourDigitLlCc.decode(b"AB15")?, None);
    assert_eq!(CursorFormat::FourDigitLlCc.decode(b"07CD")?, None);
    assert_eq!(
        CursorFormat::FourDigitLlCc.decode(b" 715")?,
        Some(small_pos)
    );
    assert_eq!(
        CursorFormat::SixDigitLllCcc.decode(b"150200")?,
        Some(big_pos)
    );

    for (ev, code) in [
        (KeyEvent::Char('A'), CrtStatusCode::NORMAL_COMPLETION),
        (KeyEvent::Enter, CrtStatusCode::NORMAL_COMPLETION),
        (KeyEvent::Escape, CrtStatusCode::ESCAPE),
        (KeyEvent::Tab, CrtStatusCode::TAB_FORWARD),
        (KeyEvent::BackTab, CrtStatusCode::BACK_TAB),
        (KeyEvent::Backspace, CrtStatusCode::BACKSPACE_KEY),
        (KeyEvent::Delete, CrtStatusCode::DELETE_KEY),
        (KeyEvent::AltDelete, CrtStatusCode::DELETE_KEY),
        (KeyEvent::Insert, CrtStatusCode::INSERT_KEY),
        (KeyEvent::Home, CrtStatusCode::HOME_KEY),
        (KeyEvent::End, CrtStatusCode::END_KEY),
        (KeyEvent::Left, CrtStatusCode::LEFT_ARROW),
        (KeyEvent::AltLeft, CrtStatusCode::LEFT_ARROW),
        (KeyEvent::Right, CrtStatusCode::RIGHT_ARROW),
        (KeyEvent::AltRight, CrtStatusCode::RIGHT_ARROW),
        (KeyEvent::Up, CrtStatusCode::UP_ARROW),
        (KeyEvent::Down, CrtStatusCode::DOWN_ARROW),
        (KeyEvent::PageUp, CrtStatusCode::PAGE_UP),
        (KeyEvent::PageDown, CrtStatusCode::PAGE_DOWN),
        (KeyEvent::Function(3), CrtStatusCode::function_key(3)?),
        (KeyEvent::Function(99), CrtStatusCode::SCREEN_ERROR),
        (KeyEvent::Timeout, CrtStatusCode::TIMEOUT),
        (KeyEvent::Eof, CrtStatusCode::INPUT_EOF),
    ] {
        assert_eq!(ev.to_crt_status(), code);
    }

    assert_eq!(
        ScreenExceptionKind::LineOutOfBounds {
            requested_row: 30,
            max_row: 24
        }
        .exception_code(),
        ExceptionCode::EcScreenLineNumber
    );
    assert_eq!(
        ScreenExceptionKind::StartingColumnOutOfBounds {
            requested_col: 90,
            max_col: 80
        }
        .exception_code(),
        ExceptionCode::EcScreenStartingColumn
    );
    assert_eq!(
        ScreenExceptionKind::FieldOverlap { row: r5, col: c4 }.exception_code(),
        ExceptionCode::EcScreenFieldOverlap
    );
    assert_eq!(
        ScreenExceptionKind::ImplementorCondition.exception_code(),
        ExceptionCode::EcScreenImp
    );
    Ok(())
}

/// Verifies `AtCompactSpec`, `ScreenDataBinding`, and `ScreenAttributeSet` inheritance/override rules.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn layout_bindings_compact_specs_and_inheritance() -> Result<()> {
    assert!(AtCompactSpec::from_four_digit_llcc(10_000).is_err());
    let at_zero = AtCompactSpec::from_four_digit_llcc(0)?;
    assert_eq!((at_zero.line, at_zero.col), (LineSpec::Zero, ColSpec::Zero));
    let at_pos = AtCompactSpec::from_four_digit_llcc(512)?;
    assert_eq!(
        (at_pos.line, at_pos.col),
        (
            LineSpec::Absolute(ScreenRow::try_new(5)?),
            ColSpec::Absolute(ScreenCol::try_new(12)?)
        )
    );

    assert!(AtCompactSpec::from_six_digit_lllccc(1_000_000).is_err());
    let six_digit_zero = AtCompactSpec::from_six_digit_lllccc(0)?;
    assert_eq!(
        (six_digit_zero.line, six_digit_zero.col),
        (LineSpec::Zero, ColSpec::Zero)
    );
    let six_digit_pos = AtCompactSpec::from_six_digit_lllccc(24_080)?;
    assert_eq!(
        (six_digit_pos.line, six_digit_pos.col),
        (
            LineSpec::Absolute(ScreenRow::try_new(24)?),
            ColSpec::Absolute(ScreenCol::try_new(80)?)
        )
    );

    assert!(ScreenFieldPic::alphanumeric(0).is_err());
    assert!(ScreenFieldPic::alphanumeric(1000).is_err());
    let pic5 = ScreenFieldPic::alphanumeric(5)?;
    assert_eq!(pic5.display_width(), 5);
    assert!(pic5.edit_program().is_none());

    let b_act = ScreenDataBinding::ActionOnly;
    assert_eq!(b_act.effective_width(), 0);
    assert!(!b_act.is_editable());
    assert!(b_act.target_field_id().is_none());
    assert!(b_act.field_pic().is_none());

    let b_lit = ScreenDataBinding::Literal {
        bytes: b"HELLO".to_vec(),
        tile: LiteralTileMode::Single,
        explicit_size: None,
    };
    assert_eq!(b_lit.effective_width(), 5);
    assert!(b_lit.target_field_id().is_none());
    assert!(b_lit.field_pic().is_none());

    let b_lit_sized = ScreenDataBinding::Literal {
        bytes: b"-".to_vec(),
        tile: LiteralTileMode::RepeatAll,
        explicit_size: Some(10),
    };
    assert_eq!(b_lit_sized.effective_width(), 10);

    let id1 = DataItemId::new(1);
    let b_from = ScreenDataBinding::From {
        source_id: id1,
        pic: pic5.clone(),
        explicit_size: Some(7),
    };
    assert_eq!(b_from.effective_width(), 7);
    assert!(!b_from.is_editable());
    assert!(b_from.target_field_id().is_none());
    assert!(b_from.field_pic().is_some());

    let b_to = ScreenDataBinding::To {
        target_id: id1,
        pic: pic5,
        explicit_size: None,
    };
    assert_eq!(b_to.effective_width(), 5);
    assert!(b_to.is_editable());
    assert_eq!(b_to.target_field_id(), Some(id1));

    let parent_attrs = ScreenAttributeSet::new()
        .with_flags(ScreenAttrFlags::HIGHLIGHT.union(ScreenAttrFlags::BLANK_SCREEN))
        .with_fg_color(ScreenColor::Brown)
        .with_bg_color(ScreenColor::Blue);
    let child_override = ScreenAttributeSet::new()
        .with_flags(ScreenAttrFlags::LOWLIGHT)
        .with_fg_color(ScreenColor::White)
        .with_prompt(PromptSpec::new('.'));
    let merged = parent_attrs.inherit_into_child(&child_override);
    assert!(merged.flags.contains(ScreenAttrFlags::LOWLIGHT));
    assert!(!merged.flags.contains(ScreenAttrFlags::HIGHLIGHT));
    assert!(merged.flags.contains(ScreenAttrFlags::PROMPT));
    assert_eq!(merged.fg_color, Some(ScreenColor::White));
    assert_eq!(merged.bg_color, Some(ScreenColor::Blue));
    assert_eq!(merged.effective_prompt(), Some(PromptSpec::new('.')));
    assert_eq!(
        ScreenAttributeSet::new()
            .with_flags(ScreenAttrFlags::PROMPT)
            .effective_prompt(),
        Some(PromptSpec::UNDERSCORE)
    );
    assert_eq!(ScreenAttributeSet::new().effective_prompt(), None);
    Ok(())
}

/// Verifies `ScreenLayout::from_level_entries`, `BLANK SCREEN`/`BLANK LINE` resets, and `EC-SCREEN-*` detection.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn layout_level_hierarchies_and_ec_screen_detection() -> Result<()> {
    let pic5 = ScreenFieldPic::alphanumeric(5)?;
    let id1 = DataItemId::new(1);
    let lvl77 = LevelNumber::parse(77)?;
    assert!(
        ScreenLayout::from_level_entries(
            ScreenDimensions::STANDARD_24X80,
            &[LevelScreenEntry {
                level: lvl77,
                name: None,
                line: LineSpec::Omitted,
                col: ColSpec::Omitted,
                attrs: ScreenAttributeSet::new(),
                binding: ScreenDataBinding::ActionOnly,
            }]
        )
        .is_err()
    );

    let lvl01 = LevelNumber::parse(1)?;
    let lvl05 = LevelNumber::parse(5)?;
    let lvl10 = LevelNumber::parse(10)?;
    let entries = vec![
        LevelScreenEntry {
            level: lvl01,
            name: Some(SymbolId::new(0)),
            line: LineSpec::Zero,
            col: ColSpec::Zero,
            attrs: ScreenAttributeSet::new().with_flags(ScreenAttrFlags::BLANK_SCREEN),
            binding: ScreenDataBinding::ActionOnly,
        },
        LevelScreenEntry {
            level: lvl05,
            name: None,
            line: LineSpec::Omitted,
            col: ColSpec::Omitted,
            attrs: ScreenAttributeSet::new(),
            binding: ScreenDataBinding::ActionOnly,
        },
        LevelScreenEntry {
            level: lvl10,
            name: None,
            line: LineSpec::RelativePlus(2),
            col: ColSpec::RelativePlus(3),
            attrs: ScreenAttributeSet::new(),
            binding: ScreenDataBinding::Literal {
                bytes: b"HELLO".to_vec(),
                tile: LiteralTileMode::Single,
                explicit_size: None,
            },
        },
        LevelScreenEntry {
            level: lvl05,
            name: None,
            line: LineSpec::Zero,
            col: ColSpec::Omitted,
            attrs: ScreenAttributeSet::new(),
            binding: ScreenDataBinding::To {
                target_id: id1,
                pic: pic5.clone(),
                explicit_size: None,
            },
        },
        LevelScreenEntry {
            level: lvl01,
            name: None,
            line: LineSpec::RelativeMinus(1),
            col: ColSpec::RelativeMinus(2),
            attrs: ScreenAttributeSet::new().with_flags(ScreenAttrFlags::BLANK_LINE),
            binding: ScreenDataBinding::Using {
                target_id: id1,
                pic: pic5,
                explicit_size: None,
            },
        },
    ];
    let compiled = ScreenLayout::from_level_entries(ScreenDimensions::STANDARD_24X80, &entries)?;
    assert_eq!(compiled.dimensions(), ScreenDimensions::STANDARD_24X80);
    assert_eq!(compiled.fields().len(), 3);
    assert_eq!(compiled.editable_fields().len(), 2);
    assert_eq!(compiled.exceptions(), []);
    Ok(())
}

/// Verifies `EC-SCREEN-FIELD-OVERLAP`, `EC-SCREEN-LINE-NUMBER`, and `EC-SCREEN-STARTING-COLUMN` detection.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn layout_ec_screen_overlap_and_bounds() -> Result<()> {
    let small_dims = ScreenDimensions::new(ScreenRow::try_new(4)?, ScreenCol::try_new(10)?);
    let overlap_nodes = vec![
        ScreenNode::Elementary(ScreenFieldSpec {
            name: None,
            line: LineSpec::Omitted,
            col: ColSpec::Omitted,
            attrs: ScreenAttributeSet::new().with_flags(ScreenAttrFlags::BLANK_SCREEN),
            binding: ScreenDataBinding::Literal {
                bytes: b"ABCDE".to_vec(),
                tile: LiteralTileMode::Single,
                explicit_size: None,
            },
        }),
        ScreenNode::Elementary(ScreenFieldSpec {
            name: None,
            line: LineSpec::Absolute(ScreenRow::try_new(1)?),
            col: ColSpec::Absolute(ScreenCol::try_new(3)?),
            attrs: ScreenAttributeSet::new().with_flags(ScreenAttrFlags::BLANK_SCREEN),
            binding: ScreenDataBinding::Literal {
                bytes: b"XY".to_vec(),
                tile: LiteralTileMode::Single,
                explicit_size: None,
            },
        }),
        ScreenNode::Elementary(ScreenFieldSpec {
            name: None,
            line: LineSpec::Absolute(ScreenRow::try_new(1)?),
            col: ColSpec::Absolute(ScreenCol::try_new(3)?),
            attrs: ScreenAttributeSet::new(),
            binding: ScreenDataBinding::Literal {
                bytes: b"OVERLAP-WIDE".to_vec(),
                tile: LiteralTileMode::Single,
                explicit_size: None,
            },
        }),
        ScreenNode::Group {
            name: None,
            line: LineSpec::Absolute(ScreenRow::try_new(1)?),
            col: ColSpec::Absolute(ScreenCol::try_new(1)?),
            attrs: ScreenAttributeSet::new().with_flags(ScreenAttrFlags::BLANK_LINE),
            children: vec![ScreenNode::Elementary(ScreenFieldSpec {
                name: None,
                line: LineSpec::Absolute(ScreenRow::try_new(9)?),
                col: ColSpec::Absolute(ScreenCol::try_new(15)?),
                attrs: ScreenAttributeSet::new(),
                binding: ScreenDataBinding::ActionOnly,
            })],
        },
    ];
    let ov_layout = ScreenLayout::compile(small_dims, &overlap_nodes);
    assert!(
        ov_layout
            .exceptions()
            .contains(&ScreenExceptionKind::FieldOverlap {
                row: ScreenRow::try_new(1)?,
                col: ScreenCol::try_new(3)?,
            })
    );
    assert!(
        ov_layout
            .exceptions()
            .contains(&ScreenExceptionKind::LineOutOfBounds {
                requested_row: 9,
                max_row: 4,
            })
    );
    assert!(
        ov_layout
            .exceptions()
            .contains(&ScreenExceptionKind::StartingColumnOutOfBounds {
                requested_col: 15,
                max_col: 10,
            })
    );
    Ok(())
}

/// Verifies `VirtualGridBackend` frame buffer operations, SGR formatting, and DEC graphics translation.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn virtual_grid_backend_and_graphics_cells() -> Result<()> {
    assert_eq!(ScreenCell::default(), ScreenCell::BLANK);
    let gfx = ScreenAttrFlags::GRAPHICS;
    for (src, expected) in [
        ('\x00', ' '),
        ('\x7f', ' '),
        ('A', 'A'),
        ('q', '─'),
        ('x', '│'),
        ('l', '┌'),
        ('k', '┐'),
        ('m', '└'),
        ('j', '┘'),
        ('n', '┼'),
        ('t', '├'),
        ('u', '┤'),
        ('v', '┴'),
        ('w', '┬'),
        ('Z', 'Z'),
    ] {
        let flags = if src == 'A' {
            ScreenAttrFlags::NONE
        } else {
            gfx
        };
        assert_eq!(translate_cell_char(src, flags), expected);
    }

    let mut grid = VirtualGridBackend::default();
    assert_eq!(grid.dimensions(), ScreenDimensions::STANDARD_24X80);
    assert_eq!(grid.cursor(), CursorPosition::HOME);
    assert_eq!(grid.cursor_visibility(), CursorVisibility::Normal);
    grid.set_cursor_visibility(CursorVisibility::Hidden)?;
    assert_eq!(grid.cursor_visibility(), CursorVisibility::Hidden);
    assert_eq!(
        VirtualGridBackend::from_env_lookup(&mut |_| None).dimensions(),
        ScreenDimensions::STANDARD_24X80
    );

    let full_style = CellStyle::new(
        Some(ScreenColor::Green),
        Some(ScreenColor::Black),
        ScreenAttrFlags::HIGHLIGHT
            .union(ScreenAttrFlags::LOWLIGHT)
            .union(ScreenAttrFlags::UNDERLINE)
            .union(ScreenAttrFlags::BLINK)
            .union(ScreenAttrFlags::REVERSE_VIDEO)
            .union(ScreenAttrFlags::OVERLINE),
    );
    assert_eq!(format_ansi_sgr(full_style), "\x1b[0;1;2;4;5;7;53;32;40m");

    let r1 = ScreenRow::ONE;
    let r2 = ScreenRow::try_new(2)?;
    let _ignored = grid.write_span(CursorPosition::HOME, "HELLO WORLD", full_style)?;
    assert_eq!(grid.row_trimmed_end(r1)?, "HELLO WORLD");
    assert_eq!(grid.cell_at(CursorPosition::HOME)?.ch, 'H');
    assert!(grid.cell_at(CursorPosition::try_from_raw(25, 1)?).is_err());
    assert!(grid.cell_at(CursorPosition::try_from_raw(1, 81)?).is_err());
    assert!(grid.row_string(ScreenRow::try_new(25)?).is_err());
    assert!(grid.row_trimmed_end(ScreenRow::try_new(25)?).is_err());

    grid.erase_to_end_of_line(CursorPosition::try_from_raw(1, 6)?, CellStyle::DEFAULT)?;
    assert_eq!(grid.row_trimmed_end(r1)?, "HELLO");
    let _ignored = grid.write_span(
        CursorPosition::new(r2, ScreenCol::ONE),
        "ROW2",
        CellStyle::DEFAULT,
    )?;
    grid.clear_line(r2, CellStyle::DEFAULT)?;
    assert_eq!(grid.row_trimmed_end(r2)?, "");
    grid.erase_to_end_of_screen(CursorPosition::try_from_raw(1, 3)?, CellStyle::DEFAULT)?;
    assert_eq!(grid.row_trimmed_end(r1)?, "HE");
    assert_eq!(grid.snapshot().lines().count(), 24);
    grid.clear_screen(CellStyle::DEFAULT)?;
    assert_eq!(grid.row_trimmed_end(r1)?, "");
    grid.ring_bell()?;
    grid.flush()?;
    assert_eq!((grid.bell_count(), grid.flush_count()), (1, 1));

    grid.push_key(KeyEvent::Home);
    grid.push_keys(&[KeyEvent::End]);
    grid.push_text_with_enter("AB");
    assert_eq!(grid.remaining_keys(), 5);
    for exp in [
        KeyEvent::Home,
        KeyEvent::End,
        KeyEvent::Char('A'),
        KeyEvent::Char('B'),
        KeyEvent::Enter,
        KeyEvent::Eof,
    ] {
        assert_eq!(grid.read_key()?, exp);
    }
    Ok(())
}

/// Verifies VT100/CSI/SS3/UTF-8 keystroke decoding, `AnsiVt100Backend`, and stream I/O error propagation.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn ansi_vt100_backend_and_escape_sequence_decoder() -> Result<()> {
    let mut grid = VirtualGridBackend::new_24x80();
    let mut ansi_stream: Vec<u8> = Vec::new();
    ansi_stream.extend_from_slice(&[0x0D, 0x0A, 0x0D, b'X', 0x0A, 0x09, 0x08, 0x7F, 0x01]);
    ansi_stream
        .extend_from_slice(b"\x1bb\x1bf\x1bd\x1b?\x1b[A\x1b[B\x1b[C\x1b[D\x1b[H\x1b[F\x1b[Z\x1b[?");
    ansi_stream.extend_from_slice(
        b"\x1b[[A\x1b[[Z\x1b[1~\x1b[2~\x1b[3~\x1b[3;3~\x1b[4~\x1b[5~\x1b[6~\x1b[7~\x1b[8~\x1b[99~",
    );
    ansi_stream.extend_from_slice(b"\x1b[15~\x1b[17~\x1b[24~\x1b[1;3D\x1b[1;2D\x1b[1;3C\x1b[1;2C");
    ansi_stream.extend_from_slice(b"\x1b[1;2A\x1b[1;2B\x1b[1;2H\x1b[1;2F\x1b[1;2P\x1b[1;2X");
    ansi_stream
        .extend_from_slice(b"\x1bOP\x1bOQ\x1bOR\x1bOS\x1bOH\x1bOF\x1bOA\x1bOB\x1bOC\x1bOD\x1bOZ");
    ansi_stream.extend_from_slice("é€𝄞".as_bytes());
    ansi_stream.extend_from_slice(&[0xFF, 0xC3, 0x28, 0x04]);

    grid.push_ansi_bytes(&ansi_stream);
    for expected in [
        KeyEvent::Enter,
        KeyEvent::Enter,
        KeyEvent::Char('X'),
        KeyEvent::Enter,
        KeyEvent::Tab,
        KeyEvent::Backspace,
        KeyEvent::Backspace,
        KeyEvent::Char(' '),
        KeyEvent::AltLeft,
        KeyEvent::AltRight,
        KeyEvent::AltDelete,
        KeyEvent::Escape,
        KeyEvent::Up,
        KeyEvent::Down,
        KeyEvent::Right,
        KeyEvent::Left,
        KeyEvent::Home,
        KeyEvent::End,
        KeyEvent::BackTab,
        KeyEvent::Escape,
        KeyEvent::Function(1),
        KeyEvent::Escape,
        KeyEvent::Home,
        KeyEvent::Insert,
        KeyEvent::Delete,
        KeyEvent::AltDelete,
        KeyEvent::End,
        KeyEvent::PageUp,
        KeyEvent::PageDown,
        KeyEvent::Home,
        KeyEvent::End,
        KeyEvent::Escape,
        KeyEvent::Function(5),
        KeyEvent::Function(6),
        KeyEvent::Function(12),
        KeyEvent::AltLeft,
        KeyEvent::Left,
        KeyEvent::AltRight,
        KeyEvent::Right,
        KeyEvent::Up,
        KeyEvent::Down,
        KeyEvent::Home,
        KeyEvent::End,
        KeyEvent::Function(1),
        KeyEvent::Escape,
        KeyEvent::Function(1),
        KeyEvent::Function(2),
        KeyEvent::Function(3),
        KeyEvent::Function(4),
        KeyEvent::Home,
        KeyEvent::End,
        KeyEvent::Up,
        KeyEvent::Down,
        KeyEvent::Right,
        KeyEvent::Left,
        KeyEvent::Escape,
        KeyEvent::Char('é'),
        KeyEvent::Char('€'),
        KeyEvent::Char('𝄞'),
        KeyEvent::Char('\u{FFFD}'),
        KeyEvent::Char('\u{FFFD}'),
        KeyEvent::Char('('),
    ] {
        assert_eq!(grid.read_key()?, expected);
    }
    Ok(())
}

/// Verifies truncated escape/UTF-8 handling at EOF and `StepReader` I/O error propagation.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn ansi_truncated_and_reader_faults() -> Result<()> {
    for truncated in [
        &[0x0D_u8][..],
        &b"\x1b"[..],
        &b"\x1b["[..],
        &b"\x1b[["[..],
        &b"\x1b[12"[..],
        &b"\x1bO"[..],
        &[0xE2_u8, 0x82][..],
    ] {
        let _ignored = decode_next_key_event(&mut Cursor::new(truncated), &mut VecDeque::new())?;
    }
    for fail_step in 0..5 {
        let mut bad_reader = StepReader::new(&[0xE2, 0x82, 0xAC], Some(fail_step));
        let _ignored = VirtualGridBackend::new_24x80().read_ansi_keys(&mut bad_reader);
    }
    for (seq, max_steps) in [
        (&[0x0D_u8, 0x0A][..], 2_usize),
        (&b"\x1b[1;3~"[..], 6_usize),
        (&b"\x1b[[A"[..], 4_usize),
        (&b"\x1bOP"[..], 3_usize),
    ] {
        for fail_step in 0..max_steps {
            assert!(
                decode_next_key_event(
                    &mut StepReader::new(seq, Some(fail_step)),
                    &mut VecDeque::new()
                )
                .is_err()
            );
        }
    }
    Ok(())
}
