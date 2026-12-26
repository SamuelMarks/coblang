//! `#![forbid(unsafe_code)]` compiled System V (`0x011A`) & ncurses extended (`0x021E`) binary
//! `terminfo` parser and SGR-1006 / X10 mouse event decoder (`Phase G5`).

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use coblang_common::{CoblangError, Result};

use crate::types::{CrtStatusCode, CursorPosition, ScreenCol, ScreenRow};

/// Classic System V 16-bit numeric `terminfo` magic (`0o0432` = `0x011A`).
pub const TERMINFO_MAGIC_LEGACY_I16: u16 = 0x011A;

/// Ncurses 5/6 extended 32-bit numeric `terminfo` magic (`0o01036` = `0x021E`).
pub const TERMINFO_MAGIC_EXTENDED_I32: u16 = 0x021E;

/// Fixed byte length of the binary `terminfo` header (`6 * u16 = 12` bytes).
pub const TERMINFO_HEADER_BYTES: usize = 12;

/// Strongly-typed System V / ncurses string-capability slot identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TerminfoCapId {
    /// `clear` (`slot 5`): clear screen and home cursor.
    ClearScreen,
    /// `cup` (`slot 10`): parameterized cursor address (`row`, `col`).
    CursorAddress,
    /// `civis` (`slot 13`): make cursor invisible.
    CursorInvisible,
    /// `cnorm` (`slot 16`): make cursor normal visibility.
    CursorNormal,
    /// `blink` (`slot 26`): enter blinking attribute mode.
    EnterBlink,
    /// `bold` (`slot 27`): enter bold / highlight attribute mode.
    EnterBold,
    /// `rev` (`slot 34`): enter reverse-video mode.
    EnterReverse,
    /// `smso` (`slot 35`): enter standout mode.
    EnterStandout,
    /// `smul` (`slot 36`): enter underline mode.
    EnterUnderline,
    /// `sgr0` (`slot 39`): reset all video attributes.
    ExitAttributes,
    /// `cvvis` (`slot 40`): make cursor very visible.
    CursorVeryVisible,
    /// `rmso` (`slot 43`): exit standout mode.
    ExitStandout,
    /// `rmul` (`slot 44`): exit underline mode.
    ExitUnderline,
    /// `kf1`..`kf24` (`1..=24`): function key input escape sequence.
    FunctionKey(u8),
    /// `kmous` (`slot 355`): mouse event prefix sequence.
    KeyMouse,
    /// `setab` (`slot 359`): parameterized ANSI background color.
    SetAnsiBackground,
    /// `setaf` (`slot 360`): parameterized ANSI foreground color.
    SetAnsiForeground,
}

impl TerminfoCapId {
    /// Maps `self` to its standard System V / ncurses string-offset array index.
    #[must_use]
    pub const fn string_table_index(self) -> Option<usize> {
        match self {
            Self::ClearScreen => Some(5),
            Self::CursorAddress => Some(10),
            Self::CursorInvisible => Some(13),
            Self::CursorNormal => Some(16),
            Self::EnterBlink => Some(26),
            Self::EnterBold => Some(27),
            Self::EnterReverse => Some(34),
            Self::EnterStandout => Some(35),
            Self::EnterUnderline => Some(36),
            Self::ExitAttributes => Some(39),
            Self::CursorVeryVisible => Some(40),
            Self::ExitStandout => Some(43),
            Self::ExitUnderline => Some(44),
            Self::FunctionKey(n) if n >= 1 && n <= 10 => Some(65 + (n as usize)),
            Self::FunctionKey(11) => Some(68),
            Self::FunctionKey(n) if n >= 12 && n <= 24 => Some(205 + (n as usize)),
            Self::FunctionKey(_) => None,
            Self::KeyMouse => Some(355),
            Self::SetAnsiBackground => Some(359),
            Self::SetAnsiForeground => Some(360),
        }
    }
}

/// Trait port abstracting environment and filesystem lookups for `terminfo` databases.
pub trait TerminfoFsPort {
    /// Queries an environment variable (`"TERM"`, `"TERMINFO"`, `"HOME"`).
    ///
    /// # Arguments
    ///
    /// * `key` - Environment variable name.
    fn env_var(&self, key: &str) -> Option<String>;

    /// Reads a candidate binary `terminfo` file if it exists on disk.
    ///
    /// # Arguments
    ///
    /// * `path` - Candidate `terminfo` entry path.
    fn read_file(&self, path: &Path) -> Option<Vec<u8>>;
}

/// Production OS implementation of [`TerminfoFsPort`].
#[derive(Debug, Clone, Copy, Default)]
pub struct OsTerminfoFs;

impl TerminfoFsPort for OsTerminfoFs {
    /// Reads `key` from `std::env::var`.
    ///
    /// # Arguments
    ///
    /// * `key` - Environment variable name.
    fn env_var(&self, key: &str) -> Option<String> {
        std::env::var(key).ok().filter(|v| !v.is_empty())
    }

    /// Reads `path` via `std::fs::read` when present.
    ///
    /// # Arguments
    ///
    /// * `path` - Filesystem path to read.
    fn read_file(&self, path: &Path) -> Option<Vec<u8>> {
        std::fs::read(path).ok()
    }
}

/// Parsed `terminfo` capability profile with built-in `xterm-256color` fallback defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminfoProfile {
    /// Primary terminal name (e.g. `"xterm-256color"`).
    pub term_name: String,
    /// Extracted string capabilities keyed by [`TerminfoCapId`].
    strings: BTreeMap<TerminfoCapId, String>,
}

impl Default for TerminfoProfile {
    /// Returns the built-in `xterm-256color` / `vt100` fallback profile.
    fn default() -> Self {
        Self::xterm_256color_fallback()
    }
}

impl TerminfoProfile {
    /// Constructs a zero-I/O `xterm-256color` capability profile for Windows, WASM, or headless runs.
    #[must_use]
    pub fn xterm_256color_fallback() -> Self {
        let mut strings = BTreeMap::new();
        for (cap, val) in [
            (TerminfoCapId::ClearScreen, "\x1b[H\x1b[2J"),
            (TerminfoCapId::CursorAddress, "\x1b[%i%p1%d;%p2%dH"),
            (TerminfoCapId::CursorInvisible, "\x1b[?25l"),
            (TerminfoCapId::CursorNormal, "\x1b[?12l\x1b[?25h"),
            (TerminfoCapId::CursorVeryVisible, "\x1b[?12;25h"),
            (TerminfoCapId::EnterBlink, "\x1b[5m"),
            (TerminfoCapId::EnterBold, "\x1b[1m"),
            (TerminfoCapId::EnterReverse, "\x1b[7m"),
            (TerminfoCapId::EnterStandout, "\x1b[7m"),
            (TerminfoCapId::EnterUnderline, "\x1b[4m"),
            (TerminfoCapId::ExitAttributes, "\x1b[0m"),
            (TerminfoCapId::ExitStandout, "\x1b[27m"),
            (TerminfoCapId::ExitUnderline, "\x1b[24m"),
            (TerminfoCapId::KeyMouse, "\x1b[M"),
            (TerminfoCapId::SetAnsiBackground, "\x1b[4%p1%dm"),
            (TerminfoCapId::SetAnsiForeground, "\x1b[3%p1%dm"),
            (TerminfoCapId::FunctionKey(1), "\x1bOP"),
            (TerminfoCapId::FunctionKey(2), "\x1bOQ"),
            (TerminfoCapId::FunctionKey(3), "\x1bOR"),
            (TerminfoCapId::FunctionKey(4), "\x1bOS"),
            (TerminfoCapId::FunctionKey(5), "\x1b[15~"),
        ] {
            strings.insert(cap, String::from(val));
        }
        Self {
            term_name: String::from("xterm-256color"),
            strings,
        }
    }

    /// Resolves `$TERM` through `$TERMINFO`, `$HOME/.terminfo`, `/usr/share/terminfo`, and `/lib/terminfo`,
    /// falling back to [`Self::xterm_256color_fallback`] if `$TERM` is unset or no entry exists on disk.
    ///
    /// # Arguments
    ///
    /// * `fs_port` - [`TerminfoFsPort`] providing environment and file access.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::TerminfoDatabase`] if a matched file on disk has corrupt binary headers.
    pub fn load_from_env(fs_port: &dyn TerminfoFsPort) -> Result<Self> {
        let Some(term) = fs_port.env_var("TERM") else {
            return Ok(Self::xterm_256color_fallback());
        };
        let Some(&first_byte) = term.as_bytes().first() else {
            return Ok(Self::xterm_256color_fallback());
        };
        let ascii_dir = String::from(char::from(first_byte));
        let hex_dir = format!("{first_byte:02x}");

        let mut roots = Vec::with_capacity(4);
        if let Some(ti) = fs_port.env_var("TERMINFO") {
            roots.push(PathBuf::from(ti));
        }
        if let Some(home) = fs_port.env_var("HOME") {
            roots.push(PathBuf::from(home).join(".terminfo"));
        }
        roots.push(PathBuf::from("/usr/share/terminfo"));
        roots.push(PathBuf::from("/lib/terminfo"));

        for root in &roots {
            for sub in [&ascii_dir, &hex_dir] {
                let candidate = root.join(sub).join(&term);
                if let Some(bytes) = fs_port.read_file(&candidate) {
                    let path_str = candidate.to_string_lossy().into_owned();
                    return Self::parse_binary_terminfo(&term, &path_str, &bytes);
                }
            }
        }
        Ok(Self::xterm_256color_fallback())
    }

    /// Parses a compiled System V (`0x011A`) or ncurses extended (`0x021E`) binary `terminfo` buffer.
    ///
    /// # Arguments
    ///
    /// * `term_name` - Logical terminal name (`$TERM`).
    /// * `source_path` - Path label for [`CoblangError::TerminfoDatabase`].
    /// * `bytes` - Raw binary `terminfo` entry bytes.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::TerminfoDatabase`] on truncated headers, unknown magic, or out-of-bounds tables.
    pub fn parse_binary_terminfo(term_name: &str, source_path: &str, bytes: &[u8]) -> Result<Self> {
        if bytes.len() < TERMINFO_HEADER_BYTES {
            return Err(ti_err(
                term_name,
                source_path,
                "truncated 12-byte terminfo header",
            ));
        }
        let magic = read_le_u16(bytes, 0);
        let num_width: usize = match magic {
            TERMINFO_MAGIC_LEGACY_I16 => 2,
            TERMINFO_MAGIC_EXTENDED_I32 => 4,
            _ => {
                return Err(ti_err(
                    term_name,
                    source_path,
                    "unrecognized terminfo magic word",
                ));
            }
        };
        let names_sz = usize::from(read_le_u16(bytes, 2));
        let bool_cnt = usize::from(read_le_u16(bytes, 4));
        let num_cnt = usize::from(read_le_u16(bytes, 6));
        let str_cnt = usize::from(read_le_u16(bytes, 8));
        let str_tbl_sz = usize::from(read_le_u16(bytes, 10));

        let after_bools = TERMINFO_HEADER_BYTES + names_sz + bool_cnt;
        let num_start = after_bools + (after_bools % 2);
        let str_off_start = num_start + (num_cnt * num_width);
        let str_tbl_start = str_off_start + (str_cnt * 2);
        let total_needed = str_tbl_start + str_tbl_sz;
        if bytes.len() < total_needed {
            return Err(ti_err(
                term_name,
                source_path,
                "terminfo section table exceeds file size",
            ));
        }

        let mut profile = Self::xterm_256color_fallback();
        profile.term_name = extract_primary_term_name(bytes, names_sz, term_name);
        let str_table = bytes.get(str_tbl_start..total_needed).unwrap_or(&[]);

        for cap in tracked_capabilities() {
            let slot = cap.string_table_index().unwrap_or(usize::MAX);
            if slot < str_cnt {
                let raw_off = read_le_i16(bytes, str_off_start + slot * 2);
                if raw_off >= 0 {
                    let start = usize::try_from(raw_off).unwrap_or(0);
                    if let Some(val) = extract_nul_string(str_table, start) {
                        profile.strings.insert(cap, val);
                    }
                }
            }
        }
        Ok(profile)
    }

    /// Queries the raw capability string for `cap`.
    ///
    /// # Arguments
    ///
    /// * `cap` - [`TerminfoCapId`] to inspect.
    #[must_use]
    pub fn get_str(&self, cap: TerminfoCapId) -> Option<&str> {
        self.strings.get(&cap).map(String::as_str)
    }

    /// Formats cursor addressing (`cup`) for 1-based `(row, col)`.
    ///
    /// Supports standard terminfo `%i` (increment 0-based params to 1-based), `%p1%d`, and `%p2%d`.
    ///
    /// # Arguments
    ///
    /// * `pos` - Validated 1-based [`CursorPosition`].
    #[must_use]
    pub fn format_cursor_address(&self, pos: CursorPosition) -> String {
        let tpl = self
            .get_str(TerminfoCapId::CursorAddress)
            .unwrap_or("\x1b[%i%p1%d;%p2%dH");
        let zero_row = pos.row.get().saturating_sub(1);
        let zero_col = pos.col.get().saturating_sub(1);
        let (r_val, c_val) = if tpl.contains("%i") {
            (zero_row.saturating_add(1), zero_col.saturating_add(1))
        } else {
            (zero_row, zero_col)
        };
        tpl.replace("%i", "")
            .replace("%p1%d", &r_val.to_string())
            .replace("%p2%d", &c_val.to_string())
    }
}

/// Bitmask enabling mouse events inside `SCREEN SECTION` `ACCEPT` (`COB_MOUSE_FLAGS`).
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct MouseButtonMask(
    /// Bitmask (`bit 0` = button 1 press, `bit 1` = button 1 release/click, `bit 2` = motion, `bit 3` = button 2/3).
    u32,
);

impl MouseButtonMask {
    /// Disabled mouse mask (`0`).
    pub const DISABLED: Self = Self(0);
    /// Default all-buttons mask (`0x0F`).
    pub const ALL_BUTTONS: Self = Self(0x0F);

    /// Parses a `COB_MOUSE_FLAGS` numeric string (decimal or `0x` hex; invalid/negative disables mouse).
    ///
    /// # Arguments
    ///
    /// * `raw` - Raw `COB_MOUSE_FLAGS` environment variable text.
    #[must_use]
    pub fn from_env_str(raw: &str) -> Self {
        let trimmed = raw.trim();
        trimmed
            .strip_prefix("0x")
            .or_else(|| trimmed.strip_prefix("0X"))
            .map_or_else(
                || Self(trimmed.parse::<u32>().unwrap_or(0)),
                |hex| Self(u32::from_str_radix(hex, 16).unwrap_or(0)),
            )
    }

    /// Returns `true` when any mouse reporting flag bit is active.
    #[must_use]
    pub const fn is_enabled(self) -> bool {
        self.0 != 0
    }

    /// Returns the underlying `u32` bitmask.
    #[must_use]
    pub const fn bits(self) -> u32 {
        self.0
    }
}

/// Mouse interaction classification decoded from SGR-1006 or X10 escape sequences.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MouseActionKind {
    /// Left button (`1`) pressed.
    LeftPress,
    /// Left button (`1`) released.
    LeftRelease,
    /// Middle button (`2`) pressed.
    MiddlePress,
    /// Right button (`3`) pressed.
    RightPress,
    /// Pointer motion / drag event.
    Motion,
    /// Wheel scroll up.
    WheelUp,
    /// Wheel scroll down.
    WheelDown,
}

impl MouseActionKind {
    /// Maps `self` to its GnuCOBOL-compatible `CRT STATUS` code (`2041`..`2081`).
    #[must_use]
    pub fn crt_status_code(self) -> CrtStatusCode {
        let raw: u16 = match self {
            Self::Motion => 2040,
            Self::LeftPress => 2041,
            Self::LeftRelease => 2042,
            Self::MiddlePress => 2044,
            Self::RightPress => 2047,
            Self::WheelUp => 2080,
            Self::WheelDown => 2081,
        };
        CrtStatusCode::try_new(raw).unwrap_or(CrtStatusCode::NORMAL_COMPLETION)
    }
}

/// Decoded SGR-1006 (`\x1b[<btn;col;rowM`/`m`) or X10 (`\x1b[M<b+32><x+32><y+32>`) mouse packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecodedMouseEvent {
    /// Classified button/wheel/motion action.
    pub action: MouseActionKind,
    /// Clamped 1-based cursor coordinates (`CURSOR IS ...`).
    pub position: CursorPosition,
    /// Byte length consumed from the terminal input buffer.
    pub consumed_bytes: usize,
}

/// Attempts to decode an SGR-1006 or X10 mouse escape packet at the front of `buf`.
///
/// Returns `None` if `mask` is disabled or `buf` does not begin with a complete mouse packet.
///
/// # Arguments
///
/// * `buf` - Raw terminal input bytes beginning at `\x1b`.
/// * `mask` - Active [`MouseButtonMask`] (`COB_MOUSE_FLAGS`).
#[must_use]
pub fn decode_mouse_escape_packet(buf: &[u8], mask: MouseButtonMask) -> Option<DecodedMouseEvent> {
    if !mask.is_enabled() {
        return None;
    }
    if buf.starts_with(b"\x1b[<") {
        decode_sgr1006_packet(buf)
    } else if buf.starts_with(b"\x1b[M") {
        decode_x10_packet(buf)
    } else {
        None
    }
}

/// Decodes SGR-1006 `\x1b[<btn;col;rowM` (press) or `m` (release).
///
/// # Arguments
///
/// * `buf` - Raw terminal input slice starting with `\x1b[<`.
fn decode_sgr1006_packet(buf: &[u8]) -> Option<DecodedMouseEvent> {
    let tail = buf.get(3..).unwrap_or(&[]);
    let term_offset = tail.iter().position(|&b| b == b'M' || b == b'm')?;
    let term_byte = tail.get(term_offset).copied().unwrap_or(b'M');
    let body = std::str::from_utf8(tail.get(..term_offset).unwrap_or(&[])).ok()?;
    let mut parts = body.split(';');
    let btn_code = parts.next().unwrap_or("").parse::<u16>().ok()?;
    let col_raw = parts.next()?.parse::<u16>().ok()?;
    let row_raw = parts.next()?.parse::<u16>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    let action = classify_mouse_button(btn_code, term_byte == b'm');
    let row = ScreenRow::try_new(row_raw.clamp(1, ScreenRow::MAX_ROW)).unwrap_or(ScreenRow::ONE);
    let col = ScreenCol::try_new(col_raw.clamp(1, ScreenCol::MAX_COL)).unwrap_or(ScreenCol::ONE);
    Some(DecodedMouseEvent {
        action,
        position: CursorPosition::new(row, col),
        consumed_bytes: 3 + term_offset + 1,
    })
}

/// Decodes classic X10 `\x1b[M<cb><cx><cy>` 6-byte mouse packet.
///
/// # Arguments
///
/// * `buf` - Raw terminal input slice starting with `\x1b[M`.
fn decode_x10_packet(buf: &[u8]) -> Option<DecodedMouseEvent> {
    let cb = buf.get(3).copied()?;
    let cx = buf.get(4).copied()?;
    let cy = buf.get(5).copied()?;
    if cb < 32 || cx < 33 || cy < 33 {
        return None;
    }
    let btn_code = u16::from(cb - 32);
    let is_release = (btn_code & 0x03) == 3 && (btn_code & 64) == 0;
    let action = classify_mouse_button(btn_code, is_release);
    let col = ScreenCol::try_new(u16::from(cx - 32)).unwrap_or(ScreenCol::ONE);
    let row = ScreenRow::try_new(u16::from(cy - 32)).unwrap_or(ScreenRow::ONE);
    Some(DecodedMouseEvent {
        action,
        position: CursorPosition::new(row, col),
        consumed_bytes: 6,
    })
}

/// Classifies an SGR-1006 / X10 numeric button code and release flag into [`MouseActionKind`].
///
/// # Arguments
///
/// * `btn_code` - Decoded SGR-1006 / X10 button & modifier bitfield.
/// * `is_release` - `true` when the event marks a button release (`'m'` or X10 code `3`).
#[must_use]
const fn classify_mouse_button(btn_code: u16, is_release: bool) -> MouseActionKind {
    if (btn_code & 64) != 0 {
        if (btn_code & 1) == 0 {
            MouseActionKind::WheelUp
        } else {
            MouseActionKind::WheelDown
        }
    } else if (btn_code & 32) != 0 {
        MouseActionKind::Motion
    } else if is_release {
        MouseActionKind::LeftRelease
    } else {
        match btn_code & 0x03 {
            1 => MouseActionKind::MiddlePress,
            2 => MouseActionKind::RightPress,
            _ => MouseActionKind::LeftPress,
        }
    }
}

/// Returns the ordered list of [`TerminfoCapId`] capabilities extracted from binary `terminfo` files.
#[must_use]
fn tracked_capabilities() -> Vec<TerminfoCapId> {
    let mut caps = vec![
        TerminfoCapId::ClearScreen,
        TerminfoCapId::CursorAddress,
        TerminfoCapId::CursorInvisible,
        TerminfoCapId::CursorNormal,
        TerminfoCapId::CursorVeryVisible,
        TerminfoCapId::EnterBlink,
        TerminfoCapId::EnterBold,
        TerminfoCapId::EnterReverse,
        TerminfoCapId::EnterStandout,
        TerminfoCapId::EnterUnderline,
        TerminfoCapId::ExitAttributes,
        TerminfoCapId::ExitStandout,
        TerminfoCapId::ExitUnderline,
        TerminfoCapId::KeyMouse,
        TerminfoCapId::SetAnsiBackground,
        TerminfoCapId::SetAnsiForeground,
    ];
    for fk in 1_u8..=24_u8 {
        caps.push(TerminfoCapId::FunctionKey(fk));
    }
    caps
}

/// Extracts the primary terminal name before `|` or NUL from the `names` section.
///
/// # Arguments
///
/// * `bytes` - Complete binary `terminfo` buffer.
/// * `names_sz` - Byte length of the `names` section.
/// * `fallback` - Default terminal name if the `names` section is empty or non-UTF-8.
fn extract_primary_term_name(bytes: &[u8], names_sz: usize, fallback: &str) -> String {
    let slice = bytes
        .get(TERMINFO_HEADER_BYTES..TERMINFO_HEADER_BYTES + names_sz)
        .unwrap_or(&[]);
    let end = slice
        .iter()
        .position(|&b| b == 0 || b == b'|')
        .unwrap_or(slice.len());
    let head = slice.get(..end).unwrap_or(&[]);
    std::str::from_utf8(head)
        .ok()
        .filter(|s| !s.is_empty())
        .map_or_else(|| String::from(fallback), String::from)
}

/// Extracts a NUL-terminated UTF-8/ASCII capability string starting at `start` inside `str_table`.
///
/// # Arguments
///
/// * `str_table` - String table section slice.
/// * `start` - Zero-based starting byte offset inside `str_table`.
fn extract_nul_string(str_table: &[u8], start: usize) -> Option<String> {
    let tail = str_table.get(start..)?;
    let nul_pos = tail.iter().position(|&b| b == 0)?;
    let body = tail.get(..nul_pos).unwrap_or(&[]);
    std::str::from_utf8(body).ok().map(String::from)
}

/// Builds a [`CoblangError::TerminfoDatabase`] error.
///
/// # Arguments
///
/// * `term_name` - Logical terminal name.
/// * `path` - Filesystem path of the corrupt `terminfo` entry.
/// * `reason` - Failure explanation.
#[must_use]
fn ti_err(term_name: &str, path: &str, reason: &str) -> CoblangError {
    CoblangError::TerminfoDatabase {
        term_name: String::from(term_name),
        path: PathBuf::from(path),
        reason: String::from(reason),
    }
}

/// Reads a little-endian `u16` at `offset` from `buf`.
///
/// # Arguments
///
/// * `buf` - Source byte buffer.
/// * `offset` - Zero-based byte offset.
#[must_use]
fn read_le_u16(buf: &[u8], offset: usize) -> u16 {
    let b0 = buf.get(offset).copied().unwrap_or(0);
    let b1 = buf.get(offset + 1).copied().unwrap_or(0);
    u16::from_le_bytes([b0, b1])
}

/// Reads a little-endian `i16` at `offset` from `buf`.
///
/// # Arguments
///
/// * `buf` - Source byte buffer.
/// * `offset` - Zero-based byte offset.
#[must_use]
fn read_le_i16(buf: &[u8], offset: usize) -> i16 {
    let b0 = buf.get(offset).copied().unwrap_or(0);
    let b1 = buf.get(offset + 1).copied().unwrap_or(0);
    i16::from_le_bytes([b0, b1])
}
