//! Branch-complete integration tests for `coblang-screen` binary `terminfo` parsing,
//! SGR-1006 / X10 mouse event decoding, `ScreenEngine` mouse `CURSOR`/`CRT STATUS` updates,
//! and combined `COLOR` bitmask unpacking (`Phase G5`).

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use coblang_common::{DataItemId, Result};
use coblang_screen::{
    AnsiVt100Backend, ColSpec, ColorIntensity, CursorPosition, KeyEvent, LineSpec, MapFieldStorage,
    MouseActionKind, MouseButtonMask, OsTerminfoFs, ScreenAttrFlags, ScreenAttributeSet, ScreenCol,
    ScreenColor, ScreenDataBinding, ScreenDimensions, ScreenEngine, ScreenFieldPic,
    ScreenFieldSpec, ScreenLayout, ScreenRow, TERMINFO_MAGIC_EXTENDED_I32,
    TERMINFO_MAGIC_LEGACY_I16, TerminfoCapId, TerminfoFsPort, TerminfoProfile,
    decode_mouse_escape_packet, decode_next_key_event, unpack_combined_color_bitmask,
};

/// Deterministic in-memory [`TerminfoFsPort`] double for testing `$TERMINFO` and `$HOME/.terminfo` resolution.
#[derive(Default)]
struct MockTerminfoFs {
    /// Simulated environment variables.
    env: BTreeMap<String, String>,
    /// Simulated binary terminfo files by path.
    files: BTreeMap<PathBuf, Vec<u8>>,
}

impl TerminfoFsPort for MockTerminfoFs {
    /// Looks up `key` in the simulated environment map.
    ///
    /// # Arguments
    ///
    /// * `key` - Environment variable name.
    fn env_var(&self, key: &str) -> Option<String> {
        self.env.get(key).cloned().filter(|v| !v.is_empty())
    }

    /// Reads `path` from the simulated file map.
    ///
    /// # Arguments
    ///
    /// * `path` - Simulated binary terminfo path.
    fn read_file(&self, path: &Path) -> Option<Vec<u8>> {
        self.files.get(path).cloned()
    }
}

/// Synthesizes a valid binary `terminfo` image (`0x011A` or `0x021E`) for unit testing.
///
/// # Arguments
///
/// * `magic` - Binary terminfo magic header (`0x011A` or `0x021E`).
/// * `names_raw` - NUL-terminated terminal names section bytes.
/// * `bool_cnt` - Number of boolean capability flags.
/// * `caps` - Slice of `(string_table_slot, raw_capability_bytes)` pairs.
fn build_synthetic_terminfo(
    magic: u16,
    names_raw: &[u8],
    bool_cnt: usize,
    caps: &[(usize, &[u8])],
) -> Vec<u8> {
    let max_slot = caps.iter().map(|(s, _)| *s + 1).max().unwrap_or(0);
    let num_cnt = 2_usize;
    let num_width = if magic == TERMINFO_MAGIC_EXTENDED_I32 {
        4
    } else {
        2
    };
    let mut str_table = Vec::new();
    let mut offsets = vec![-1_i16; max_slot];
    for &(slot, val) in caps {
        let off = i16::try_from(str_table.len()).unwrap_or(0);
        if let Some(dst) = offsets.get_mut(slot) {
            *dst = off;
        }
        str_table.extend_from_slice(val);
        str_table.push(0);
    }

    let mut out = Vec::new();
    out.extend_from_slice(&magic.to_le_bytes());
    out.extend_from_slice(&(u16::try_from(names_raw.len()).unwrap_or(0)).to_le_bytes());
    out.extend_from_slice(&(u16::try_from(bool_cnt).unwrap_or(0)).to_le_bytes());
    out.extend_from_slice(&(u16::try_from(num_cnt).unwrap_or(0)).to_le_bytes());
    out.extend_from_slice(&(u16::try_from(max_slot).unwrap_or(0)).to_le_bytes());
    out.extend_from_slice(&(u16::try_from(str_table.len()).unwrap_or(0)).to_le_bytes());
    out.extend_from_slice(names_raw);
    out.resize(out.len() + bool_cnt, 1);
    if out.len() % 2 == 1 {
        out.push(0);
    }
    out.resize(out.len() + num_cnt * num_width, 0);
    for off in offsets {
        out.extend_from_slice(&off.to_le_bytes());
    }
    out.extend_from_slice(&str_table);
    out
}

/// Verifies `TerminfoCapId`, `TerminfoProfile` 16-bit & 32-bit binary parsers, error branches, and `$TERMINFO`/`$HOME` lookup.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn terminfo_binary_formats_env_lookup_and_cursor_formatting() -> Result<()> {
    assert_eq!(TerminfoCapId::FunctionKey(0).string_table_index(), None);
    assert_eq!(TerminfoCapId::FunctionKey(1).string_table_index(), Some(66));
    assert_eq!(
        TerminfoCapId::FunctionKey(11).string_table_index(),
        Some(68)
    );
    assert_eq!(
        TerminfoCapId::FunctionKey(12).string_table_index(),
        Some(217)
    );
    assert_eq!(TerminfoCapId::FunctionKey(99).string_table_index(), None);

    let def_prof = TerminfoProfile::default();
    let pos = CursorPosition::try_from_raw(5, 12)?;
    assert_eq!(def_prof.format_cursor_address(pos), "\x1b[5;12H");

    // Error paths: truncated header, bad magic, truncated body.
    assert!(TerminfoProfile::parse_binary_terminfo("vt", "/bad", &[0_u8; 4]).is_err());
    assert!(TerminfoProfile::parse_binary_terminfo("vt", "/bad", &[0xFF; 16]).is_err());
    let valid_16 = build_synthetic_terminfo(
        TERMINFO_MAGIC_LEGACY_I16,
        b"myterm|My Custom Terminal\0",
        3, // odd bool count exercises 16-bit alignment padding!
        &[(10, b"\x1b[%p1%d;%p2%dH"), (5, b"\x1b[2J")],
    );
    assert!(
        TerminfoProfile::parse_binary_terminfo(
            "myterm",
            "/trunc",
            valid_16.get(..20).unwrap_or(&[]),
        )
        .is_err()
    );

    let parsed_16 = TerminfoProfile::parse_binary_terminfo("myterm", "/ok16", &valid_16)?;
    assert_eq!(parsed_16.term_name, "myterm");
    assert_eq!(
        parsed_16.get_str(TerminfoCapId::ClearScreen),
        Some("\x1b[2J")
    );
    // Non-`%i` `cup` formats 0-based coordinates `(4, 11)`.
    assert_eq!(parsed_16.format_cursor_address(pos), "\x1b[4;11H");

    // Ncurses extended 32-bit magic `0x021E` with empty names section falls back to `term_name`.
    let valid_32 = build_synthetic_terminfo(
        TERMINFO_MAGIC_EXTENDED_I32,
        b"\0",
        0,
        &[(10, b"\x1b[%i%p1%d;%p2%dH"), (360, b"\x1b[38;5;%p1%dm")],
    );
    let parsed_32 = TerminfoProfile::parse_binary_terminfo("ext32", "/ok32", &valid_32)?;
    assert_eq!(parsed_32.term_name, "ext32");
    assert_eq!(
        parsed_32.get_str(TerminfoCapId::SetAnsiForeground),
        Some("\x1b[38;5;%p1%dm")
    );

    // Environment lookup: unset TERM, ascii subdir under $TERMINFO, hex subdir under $HOME/.terminfo, missing file fallback.
    let mut mock_fs = MockTerminfoFs::default();
    assert_eq!(
        TerminfoProfile::load_from_env(&mock_fs)?.term_name,
        "xterm-256color"
    );

    mock_fs
        .env
        .insert(String::from("TERM"), String::from("myterm"));
    mock_fs
        .env
        .insert(String::from("TERMINFO"), String::from("/opt/ti"));
    mock_fs
        .files
        .insert(PathBuf::from("/opt/ti/m/myterm"), valid_16);
    assert_eq!(
        TerminfoProfile::load_from_env(&mock_fs)?.term_name,
        "myterm"
    );

    let mut hex_fs = MockTerminfoFs::default();
    hex_fs
        .env
        .insert(String::from("TERM"), String::from("ext32"));
    hex_fs
        .env
        .insert(String::from("HOME"), String::from("/Users/dev"));
    hex_fs
        .files
        .insert(PathBuf::from("/Users/dev/.terminfo/65/ext32"), valid_32);
    assert_eq!(TerminfoProfile::load_from_env(&hex_fs)?.term_name, "ext32");

    let mut miss_fs = MockTerminfoFs::default();
    miss_fs
        .env
        .insert(String::from("TERM"), String::from("nonexistent-term-xyz"));
    assert_eq!(
        TerminfoProfile::load_from_env(&miss_fs)?.term_name,
        "xterm-256color"
    );

    let os_fs = OsTerminfoFs;
    let _ignored = os_fs.env_var("COBLANG_DEFINITELY_UNSET_VAR_12345");
    assert!(
        os_fs
            .read_file(Path::new("/definitely/missing/terminfo/entry"))
            .is_none()
    );
    Ok(())
}

/// Verifies SGR-1006 & X10 mouse decoding, `AnsiVt100Backend` integration, and `ScreenEngine` `CURSOR`/`CRT STATUS`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn mouse_sgr1006_x10_and_screen_engine_accept() -> Result<()> {
    assert!(!MouseButtonMask::from_env_str("0").is_enabled());
    assert!(!MouseButtonMask::from_env_str("invalid").is_enabled());
    assert_eq!(MouseButtonMask::from_env_str("0x0f").bits(), 15);
    assert_eq!(MouseButtonMask::from_env_str("0X10").bits(), 16);
    assert_eq!(MouseButtonMask::from_env_str("7").bits(), 7);

    assert!(decode_mouse_escape_packet(b"\x1b[<0;10;5M", MouseButtonMask::DISABLED).is_none());
    assert!(decode_mouse_escape_packet(b"\x1b[A", MouseButtonMask::ALL_BUTTONS).is_none());
    assert!(decode_mouse_escape_packet(b"\x1b[<0;10;5;9M", MouseButtonMask::ALL_BUTTONS).is_none());
    assert!(decode_mouse_escape_packet(b"\x1b[<x;10;5M", MouseButtonMask::ALL_BUTTONS).is_none());
    assert!(decode_mouse_escape_packet(b"\x1b[<0;10;5", MouseButtonMask::ALL_BUTTONS).is_none());
    assert!(
        decode_mouse_escape_packet(b"\x1b[M\x10\x21\x21", MouseButtonMask::ALL_BUTTONS).is_none()
    );
    assert!(decode_mouse_escape_packet(b"\x1b[M !", MouseButtonMask::ALL_BUTTONS).is_none());

    let sgr_cases = [
        (
            &b"\x1b[<0;15;8M"[..],
            MouseActionKind::LeftPress,
            2041_u16,
            8_u16,
            15_u16,
        ),
        (
            &b"\x1b[<0;15;8m"[..],
            MouseActionKind::LeftRelease,
            2042,
            8,
            15,
        ),
        (
            &b"\x1b[<1;12;4M"[..],
            MouseActionKind::MiddlePress,
            2044,
            4,
            12,
        ),
        (
            &b"\x1b[<2;12;4M"[..],
            MouseActionKind::RightPress,
            2047,
            4,
            12,
        ),
        (&b"\x1b[<32;20;6M"[..], MouseActionKind::Motion, 2040, 6, 20),
        (&b"\x1b[<64;3;2M"[..], MouseActionKind::WheelUp, 2080, 2, 3),
        (
            &b"\x1b[<65;3;2M"[..],
            MouseActionKind::WheelDown,
            2081,
            2,
            3,
        ),
    ];
    for (pkt, exp_act, exp_code, exp_r, exp_c) in sgr_cases {
        let dec = decode_mouse_escape_packet(pkt, MouseButtonMask::ALL_BUTTONS);
        assert!(dec.is_some());
        if let Some(ev) = dec {
            assert_eq!(ev.action, exp_act);
            assert_eq!(ev.action.crt_status_code().get(), exp_code);
            assert_eq!(ev.position.row.get(), exp_r);
            assert_eq!(ev.position.col.get(), exp_c);
            assert_eq!(ev.consumed_bytes, pkt.len());
        }
    }

    // X10 6-byte packets: press, release, wheel.
    let x10_press = [0x1B, b'[', b'M', 32, 32 + 14, 32 + 7];
    let dec_x10 = decode_mouse_escape_packet(&x10_press, MouseButtonMask::ALL_BUTTONS);
    assert_eq!(
        dec_x10.map(|e| (e.action, e.position.row.get(), e.position.col.get())),
        Some((MouseActionKind::LeftPress, 7, 14))
    );
    let x10_rel = [0x1B, b'[', b'M', 32 + 3, 32 + 5, 32 + 2];
    assert_eq!(
        decode_mouse_escape_packet(&x10_rel, MouseButtonMask::ALL_BUTTONS).map(|e| e.action),
        Some(MouseActionKind::LeftRelease)
    );
    let x10_wheel = [0x1B, b'[', b'M', 32 + 64, 32 + 5, 32 + 2];
    assert_eq!(
        decode_mouse_escape_packet(&x10_wheel, MouseButtonMask::ALL_BUTTONS).map(|e| e.action),
        Some(MouseActionKind::WheelUp)
    );

    // Without mouse mask, `decode_next_key_event` treats `\x1b[<...` as `Escape`.
    let mut la = std::collections::VecDeque::new();
    let mut cur_dis = Cursor::new(&b"\x1b[<0;10;5M"[..]);
    assert_eq!(
        decode_next_key_event(&mut cur_dis, &mut la)?,
        KeyEvent::Escape
    );
    Ok(())
}

/// Verifies `AnsiVt100Backend::with_mouse_mask` and `ScreenEngine::accept_layout` `CURSOR`/`CRT STATUS` updates.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn screen_engine_accept_with_mouse_events() -> Result<()> {
    let x10_press = [0x1B, b'[', b'M', 32, 32 + 14, 32 + 7];
    // With `AnsiVt100Backend::with_mouse_mask`, `ScreenEngine::accept_layout` updates `CURSOR` and `CRT STATUS`!
    let mut input_bytes = Vec::new();
    input_bytes.extend_from_slice(b"A\x1b[<0;22;9M");
    input_bytes.extend_from_slice(&x10_press);
    let mut backend = AnsiVt100Backend::new(
        ScreenDimensions::STANDARD_24X80,
        Box::new(Cursor::new(input_bytes)),
        Box::new(Vec::<u8>::new()),
    )
    .with_terminfo(TerminfoProfile::xterm_256color_fallback())
    .with_mouse_mask(MouseButtonMask::ALL_BUTTONS);
    assert_eq!(backend.terminfo().term_name, "xterm-256color");
    assert!(backend.mouse_mask().is_enabled());

    let id = DataItemId::new(0);
    let mut storage = MapFieldStorage::new();
    storage.insert(id, b"    ".to_vec());
    let layout = ScreenLayout::single_field(
        ScreenDimensions::STANDARD_24X80,
        ScreenFieldSpec {
            name: None,
            line: LineSpec::Absolute(ScreenRow::try_new(2)?),
            col: ColSpec::Absolute(ScreenCol::try_new(4)?),
            attrs: ScreenAttributeSet::new(),
            binding: ScreenDataBinding::Using {
                target_id: id,
                pic: ScreenFieldPic::alphanumeric(4)?,
                explicit_size: None,
            },
        },
    );
    let mut engine = ScreenEngine::new();
    let summary = engine.accept_layout(&layout, &mut storage, &mut backend)?;
    assert_eq!(summary.crt_status.get(), 2041);
    assert_eq!(summary.final_cursor.row.get(), 9);
    assert_eq!(summary.final_cursor.col.get(), 22);
    assert_eq!(storage.get(id), Some(&b"A   "[..]));

    // Empty layout (`ACCEPT OMITTED`) with X10 mouse click.
    let empty_layout = ScreenLayout::compile(ScreenDimensions::STANDARD_24X80, &[]);
    let empty_sum = engine.accept_layout(&empty_layout, &mut storage, &mut backend)?;
    assert_eq!(empty_sum.crt_status.get(), 2041);
    assert_eq!(empty_sum.final_cursor.row.get(), 7);
    assert_eq!(empty_sum.final_cursor.col.get(), 14);
    Ok(())
}

/// Verifies combined ACUCOBOL / Micro Focus / `GnuCOBOL` `COLOR` bitmask unpacking.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn combined_color_bitmask_unpacking() {
    _ = ColorIntensity::Standard;
    assert_eq!(
        unpack_combined_color_bitmask(0),
        (None, None, ScreenAttrFlags::NONE)
    );
    // `3` (1-based Green) + `8 * 32 = 256` (1-based White) = `259`.
    let (fg, bg, fl) = unpack_combined_color_bitmask(259);
    assert_eq!(fg, Some(ScreenColor::Green));
    assert_eq!(bg, Some(ScreenColor::White));
    assert_eq!(fl, ScreenAttrFlags::NONE);

    // High-intensity fg (`0x000C` -> `11` 0-based = bright Cyan) + all 6 attribute bits.
    let all_mask = 0x000C_u32
        | (0x0002_u32 << 5)
        | 0x0400_u32
        | 0x0800_u32
        | 0x1000_u32
        | 0x2000_u32
        | 0x4000_u32
        | 0x8000_u32;
    let (fg2, bg2, fl2) = unpack_combined_color_bitmask(all_mask);
    assert_eq!(fg2, Some(ScreenColor::Cyan));
    assert_eq!(bg2, Some(ScreenColor::Blue));
    assert!(fl2.contains(ScreenAttrFlags::REVERSE_VIDEO));
    assert!(fl2.contains(ScreenAttrFlags::LOWLIGHT));
    assert!(fl2.contains(ScreenAttrFlags::HIGHLIGHT));
    assert!(fl2.contains(ScreenAttrFlags::UNDERLINE));
    assert!(fl2.contains(ScreenAttrFlags::BLINK));
    assert!(fl2.contains(ScreenAttrFlags::BLANK_SCREEN));

    // Out-of-range 5-bit color slots (`17..=31`) yield `None`.
    let (fg_bad, bg_bad, _) = unpack_combined_color_bitmask(0x0014_u32 | (0x0014_u32 << 5));
    assert_eq!(fg_bad, None);
    assert_eq!(bg_bad, None);
}

/// [`TerminfoFsPort`] stub returning an empty `"TERM"` string to exercise the empty-byte guard.
struct EmptyTermFs;

impl TerminfoFsPort for EmptyTermFs {
    /// Returns `Some("")` for `"TERM"` and `None` otherwise.
    ///
    /// # Arguments
    ///
    /// * `key` - Environment variable name.
    fn env_var(&self, key: &str) -> Option<String> {
        if key == "TERM" {
            Some(String::new())
        } else {
            None
        }
    }

    /// Always returns `None`.
    ///
    /// # Arguments
    ///
    /// * `path` - Candidate `terminfo` path.
    fn read_file(&self, path: &Path) -> Option<Vec<u8>> {
        _ = path;
        None
    }
}

/// Covers truncated/release SGR-1006 & X10 escape sequences in `backend.rs`, `OsTerminfoFs::env_var`
/// on present variables, empty `"TERM"` fallback, unterminated terminfo strings, and X10 coordinate bounds.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn screen_backend_mouse_eof_and_terminfo_edge_branches() -> Result<()> {
    use coblang_screen::decode_next_key_event_with_mouse;
    use std::collections::VecDeque;

    let mut la = VecDeque::new();
    let mut r_sgr_eof = Cursor::new(b"\x1b[<0;10".to_vec());
    assert_eq!(
        decode_next_key_event_with_mouse(&mut r_sgr_eof, &mut la, MouseButtonMask::ALL_BUTTONS)?,
        KeyEvent::Escape
    );

    let mut r_sgr_rel = Cursor::new(b"\x1b[<0;10;5m".to_vec());
    assert!(matches!(
        decode_next_key_event_with_mouse(&mut r_sgr_rel, &mut la, MouseButtonMask::ALL_BUTTONS)?,
        KeyEvent::Mouse { .. }
    ));

    let mut r_x10_dis = Cursor::new(b"\x1b[M".to_vec());
    assert_eq!(
        decode_next_key_event_with_mouse(&mut r_x10_dis, &mut la, MouseButtonMask::DISABLED)?,
        KeyEvent::Escape
    );

    let mut r_x10_eof = Cursor::new(b"\x1b[M!".to_vec());
    assert_eq!(
        decode_next_key_event_with_mouse(&mut r_x10_eof, &mut la, MouseButtonMask::ALL_BUTTONS)?,
        KeyEvent::Escape
    );

    assert!(OsTerminfoFs.env_var("PATH").is_some());
    let fallback_prof = TerminfoProfile::load_from_env(&EmptyTermFs)?;
    assert_eq!(fallback_prof.term_name, "xterm-256color");

    let mut ti_unterm = Vec::new();
    ti_unterm.extend_from_slice(&TERMINFO_MAGIC_LEGACY_I16.to_le_bytes());
    ti_unterm.extend_from_slice(&2_u16.to_le_bytes());
    ti_unterm.extend_from_slice(&0_u16.to_le_bytes());
    ti_unterm.extend_from_slice(&0_u16.to_le_bytes());
    ti_unterm.extend_from_slice(&6_u16.to_le_bytes());
    ti_unterm.extend_from_slice(&2_u16.to_le_bytes());
    ti_unterm.extend_from_slice(b"v\0");
    for idx in 0..6_u16 {
        let off: i16 = if idx == 5 { 0 } else { -1 };
        ti_unterm.extend_from_slice(&off.to_le_bytes());
    }
    ti_unterm.extend_from_slice(b"XY");
    let parsed_unterm = TerminfoProfile::parse_binary_terminfo("v", "v.ti", &ti_unterm)?;
    assert_eq!(parsed_unterm.term_name, "v");

    assert_eq!(
        decode_mouse_escape_packet(b"\x1b[M \x20!", MouseButtonMask::ALL_BUTTONS),
        None
    );
    assert_eq!(
        decode_mouse_escape_packet(b"\x1b[M !\x20", MouseButtonMask::ALL_BUTTONS),
        None
    );
    Ok(())
}

/// Reader yielding a fixed byte prefix and then returning a deterministic [`std::io::Error`].
struct PrefixThenFailReader {
    /// Remaining prefix bytes to yield before failing.
    prefix: Vec<u8>,
    /// Current read cursor inside `prefix`.
    cursor: usize,
}

impl std::io::Read for PrefixThenFailReader {
    /// Yields one byte from `self.prefix` until exhausted, then returns `ErrorKind::BrokenPipe`.
    ///
    /// # Arguments
    ///
    /// * `buf` - Destination read buffer.
    ///
    /// # Errors
    ///
    /// Returns [`std::io::Error`] once `self.prefix` has been consumed.
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if let Some(&b) = self.prefix.get(self.cursor) {
            if let Some(slot) = buf.first_mut() {
                *slot = b;
                self.cursor += 1;
                return Ok(1);
            }
            return Ok(0);
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::BrokenPipe,
            "simulated mouse packet read failure",
        ))
    }
}

/// Covers mouse packet I/O errors, malformed SGR-1006 fields, and out-of-range `terminfo` string offsets.
///
/// # Errors
///
/// Returns `CoblangError` if valid `terminfo` parsing fails unexpectedly.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn mouse_packet_io_errors_malformed_sgr1006_and_terminfo_oob_offset() -> Result<()> {
    use coblang_screen::decode_next_key_event_with_mouse;
    use std::collections::VecDeque;

    let mut la = VecDeque::new();
    let mut fail_sgr = PrefixThenFailReader {
        prefix: b"\x1b[<0;".to_vec(),
        cursor: 0,
    };
    assert!(
        decode_next_key_event_with_mouse(&mut fail_sgr, &mut la, MouseButtonMask::ALL_BUTTONS)
            .is_err()
    );

    let mut fail_x10 = PrefixThenFailReader {
        prefix: b"\x1b[M!".to_vec(),
        cursor: 0,
    };
    assert!(
        decode_next_key_event_with_mouse(&mut fail_x10, &mut la, MouseButtonMask::ALL_BUTTONS)
            .is_err()
    );

    for bad_sgr in [
        b"\x1b[<\xFFM".as_slice(),
        b"\x1b[<0M".as_slice(),
        b"\x1b[<0;x;1M".as_slice(),
        b"\x1b[<0;1M".as_slice(),
        b"\x1b[<0;1;xM".as_slice(),
    ] {
        assert_eq!(
            decode_mouse_escape_packet(bad_sgr, MouseButtonMask::ALL_BUTTONS),
            None
        );
    }

    let mut ti_oob = Vec::new();
    ti_oob.extend_from_slice(&TERMINFO_MAGIC_LEGACY_I16.to_le_bytes());
    ti_oob.extend_from_slice(&2_u16.to_le_bytes());
    ti_oob.extend_from_slice(&0_u16.to_le_bytes());
    ti_oob.extend_from_slice(&0_u16.to_le_bytes());
    ti_oob.extend_from_slice(&6_u16.to_le_bytes());
    ti_oob.extend_from_slice(&2_u16.to_le_bytes());
    ti_oob.extend_from_slice(b"v\0");
    for idx in 0..6_u16 {
        let off: i16 = if idx == 5 { 50 } else { -1 };
        ti_oob.extend_from_slice(&off.to_le_bytes());
    }
    ti_oob.extend_from_slice(b"XY");
    let parsed_oob = TerminfoProfile::parse_binary_terminfo("v", "v.ti", &ti_oob)?;
    assert_eq!(parsed_oob.term_name, "v");
    Ok(())
}
