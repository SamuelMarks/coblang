//! Pure-Rust ISO COBOL `INSPECT` (`TALLYING`, `REPLACING`, `CONVERTING`, `BACKWARD`) and `TRANSFORM` engine (`Milestone M10`).

use coblang_decimal::OverpunchDialect;
use coblang_hir::{HirType, NumericSignSpec};

use crate::move_engine::MoveFieldDesc;
use crate::string_verbs::{
    OverpunchSignTag, find_subslice, reapply_overpunch_digit, strip_overpunch_digit,
};

/// Scan direction of an ISO/IEC 1989:2023 `INSPECT` statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum InspectDirection {
    /// Standard left-to-right scan (`INSPECT identifier-1 ...`).
    #[default]
    Forward,
    /// ISO 2023 right-to-left scan (`INSPECT [BACKWARD] identifier-1 [BACKWARD] ...`).
    Backward,
}

impl InspectDirection {
    /// Decodes a C-ABI integer code (`0` -> `Forward`, non-zero -> `Backward`).
    ///
    /// # Arguments
    ///
    /// * `code` - Raw ABI direction code.
    #[must_use]
    pub const fn from_abi_code(code: i32) -> Self {
        if code == 0 {
            Self::Forward
        } else {
            Self::Backward
        }
    }

    /// Encodes `self` into its C-ABI integer code (`0` for `Forward`, `1` for `Backward`).
    #[must_use]
    pub const fn to_abi_code(self) -> i32 {
        match self {
            Self::Forward => 0,
            Self::Backward => 1,
        }
    }
}

/// Match mode for an `INSPECT` `TALLYING` or `REPLACING` clause.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InspectMatchKind {
    /// `CHARACTERS` (matches 1 character position at a time).
    Characters,
    /// `ALL pattern`.
    All,
    /// `LEADING pattern` (contiguous occurrences at the scan-start edge of the clause window).
    Leading,
    /// `FIRST pattern` (at most once within the clause window).
    First,
    /// `TRAILING pattern` (contiguous occurrences at the scan-end edge of the clause window).
    Trailing,
}

/// Pattern or replacement operand supplied to `INSPECT` / `TRANSFORM`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InspectOperand<'a> {
    /// Explicit character slice (field or string literal).
    Bytes(&'a [u8]),
    /// Single-byte figurative constant (`SPACE`, `ZERO`, `LOW-VALUE`, `HIGH-VALUE`, `QUOTE`, `NULL`).
    FigurativeByte(u8),
    /// Multi-byte or single-byte `ALL literal` figurative constant tiled to the required length.
    FigurativeAll(&'a [u8]),
}

impl InspectOperand<'_> {
    /// Materializes `self` to match `target_len` when `self` is a figurative constant,
    /// or returns its literal bytes directly (`1` byte when `target_len == 0`).
    ///
    /// # Arguments
    ///
    /// * `target_len` - Desired byte width (`1` for standalone pattern matching, or `pat.len()` for `BY`/`TO`).
    #[must_use]
    pub fn materialize_for_len(self, target_len: usize) -> Vec<u8> {
        let req = target_len.max(1);
        match self {
            Self::Bytes(slice) => slice.to_vec(),
            Self::FigurativeByte(b) => vec![b; req],
            Self::FigurativeAll(pat) => {
                if pat.is_empty() {
                    vec![b' '; req]
                } else {
                    pat.iter().copied().cycle().take(req).collect()
                }
            }
        }
    }
}

/// Optional `BEFORE INITIAL` / `AFTER INITIAL` window specification on an `INSPECT` clause.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct InspectWindowSpec<'a> {
    /// Optional `AFTER INITIAL` pattern operand.
    pub after: Option<InspectOperand<'a>>,
    /// Optional `BEFORE INITIAL` pattern operand.
    pub before: Option<InspectOperand<'a>>,
}

/// Single `TALLYING` sub-clause inside [`execute_inspect_tallying`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InspectTallyClause<'a> {
    /// Index into the caller's `deltas` accumulator slice.
    pub counter_slot: usize,
    /// Match mode (`Characters`, `All`, `Leading`, `First`, `Trailing`).
    pub kind: InspectMatchKind,
    /// Pattern operand (ignored when `kind == InspectMatchKind::Characters`).
    pub pattern: InspectOperand<'a>,
    /// `BEFORE` / `AFTER` window bounds.
    pub window: InspectWindowSpec<'a>,
}

/// Single `REPLACING` sub-clause inside [`execute_inspect_replacing`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InspectReplaceClause<'a> {
    /// Match mode (`Characters`, `All`, `Leading`, `First`, `Trailing`).
    pub kind: InspectMatchKind,
    /// Pattern operand (ignored when `kind == InspectMatchKind::Characters`).
    pub pattern: InspectOperand<'a>,
    /// Replacement operand (`BY ...`).
    pub by: InspectOperand<'a>,
    /// `BEFORE` / `AFTER` window bounds.
    pub window: InspectWindowSpec<'a>,
}

/// `CONVERTING from TO to [BEFORE ...] [AFTER ...]` specification (also used for `TRANSFORM`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InspectConvertSpec<'a> {
    /// Source character alphabet (`FROM`).
    pub from: InspectOperand<'a>,
    /// Replacement character alphabet (`TO`).
    pub to: InspectOperand<'a>,
    /// `BEFORE` / `AFTER` window bounds.
    pub window: InspectWindowSpec<'a>,
}

/// Precomputed active window and `LEADING`/`TRAILING` state for one `INSPECT` clause.
#[derive(Debug, Clone)]
struct PreparedClause {
    /// Inclusive window start byte index.
    win_start: usize,
    /// Exclusive window end byte index.
    win_end: usize,
    /// Clause match mode.
    kind: InspectMatchKind,
    /// Materialized pattern bytes (empty for `Characters`).
    pat: Vec<u8>,
    /// Next expected left-edge byte index for an active `LEADING` run (`None` once terminated).
    lead_next: Option<usize>,
    /// Boundary of precomputed contiguous `TRAILING` occurrences (`trail_start` for `Forward`, `trail_end` for `Backward`).
    trail_bound: usize,
    /// Whether a `FIRST` clause has already fired.
    first_used: bool,
}

/// Preserved embedded-sign location, dialect, and tag on a `ZonedDecimal` `INSPECT` target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ZonedSignRestore {
    /// Target has no embedded overpunch sign.
    None,
    /// Leading byte carries an embedded overpunch sign.
    Leading(OverpunchDialect, OverpunchSignTag),
    /// Trailing byte carries an embedded overpunch sign.
    Trailing(OverpunchDialect, OverpunchSignTag),
}

/// Strips any embedded zoned overpunch sign on `buf` in-place, returning its [`ZonedSignRestore`] handle.
///
/// # Arguments
///
/// * `buf` - Mutable target field bytes.
/// * `desc` - Optional target [`MoveFieldDesc`].
fn detach_target_zoned_sign(buf: &mut [u8], desc: Option<&MoveFieldDesc>) -> ZonedSignRestore {
    let Some(d) = desc else {
        return ZonedSignRestore::None;
    };
    let HirType::ZonedDecimal { sign, .. } = d.ty else {
        return ZonedSignRestore::None;
    };
    match sign {
        NumericSignSpec::EmbeddedLeading => buf.first_mut().map_or(ZonedSignRestore::None, |b| {
            let (plain, tag) = strip_overpunch_digit(*b, d.overpunch);
            *b = plain;
            ZonedSignRestore::Leading(d.overpunch, tag)
        }),
        NumericSignSpec::EmbeddedTrailing => buf.last_mut().map_or(ZonedSignRestore::None, |b| {
            let (plain, tag) = strip_overpunch_digit(*b, d.overpunch);
            *b = plain;
            ZonedSignRestore::Trailing(d.overpunch, tag)
        }),
        NumericSignSpec::Unsigned
        | NumericSignSpec::SeparateLeading
        | NumericSignSpec::SeparateTrailing => ZonedSignRestore::None,
    }
}

/// Restores a previously detached [`ZonedSignRestore`] onto `buf`.
///
/// # Arguments
///
/// * `buf` - Mutable target field bytes.
/// * `restore` - Saved [`ZonedSignRestore`] state.
fn restore_target_zoned_sign(buf: &mut [u8], restore: ZonedSignRestore) {
    match restore {
        ZonedSignRestore::None => {}
        ZonedSignRestore::Leading(dialect, tag) => {
            let _ignored = buf
                .first_mut()
                .map(|first| *first = reapply_overpunch_digit(*first, tag, dialect));
        }
        ZonedSignRestore::Trailing(dialect, tag) => {
            let _ignored = buf
                .last_mut()
                .map(|last| *last = reapply_overpunch_digit(*last, tag, dialect));
        }
    }
}

/// Finds the rightmost occurrence of `needle` inside `haystack`, returning its starting byte index.
///
/// # Arguments
///
/// * `haystack` - Inspected byte slice.
/// * `needle` - Non-empty delimiter pattern.
#[must_use]
fn rfind_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.len() > haystack.len() {
        return None;
    }
    let last_start = haystack.len() - needle.len();
    (0..=last_start)
        .rev()
        .find(|&idx| haystack.get(idx..idx + needle.len()) == Some(needle))
}

/// Computes `(win_start, win_end)` for `window` over `buf` per ISO/IEC 1989:2023 `BEFORE`/`AFTER` rules.
///
/// Both `BEFORE` and `AFTER` delimiters are located in the full inspected item `buf` using the
/// leftmost match under [`InspectDirection::Forward`] and the rightmost match under
/// [`InspectDirection::Backward`].
///
/// # Arguments
///
/// * `buf` - Normalized inspected byte slice.
/// * `window` - Clause [`InspectWindowSpec`].
/// * `direction` - [`InspectDirection`] (`Forward` vs `Backward`).
#[must_use]
pub fn resolve_inspect_window(
    buf: &[u8],
    window: InspectWindowSpec<'_>,
    direction: InspectDirection,
) -> (usize, usize) {
    match direction {
        InspectDirection::Forward => {
            let win_start = if let Some(after_op) = window.after {
                let after_pat = after_op.materialize_for_len(1);
                let Some(idx) = find_subslice(buf, &after_pat) else {
                    return (0, 0);
                };
                idx + after_pat.len()
            } else {
                0
            };
            let mut win_end = buf.len();
            if let Some(before_op) = window.before {
                let before_pat = before_op.materialize_for_len(1);
                if !before_pat.is_empty()
                    && let Some(idx) = find_subslice(buf, &before_pat)
                {
                    win_end = idx;
                }
            }
            if win_start >= win_end {
                (0, 0)
            } else {
                (win_start, win_end)
            }
        }
        InspectDirection::Backward => {
            let win_end = if let Some(after_op) = window.after {
                let after_pat = after_op.materialize_for_len(1);
                let Some(idx) = rfind_subslice(buf, &after_pat) else {
                    return (0, 0);
                };
                idx
            } else {
                buf.len()
            };
            let mut win_start = 0;
            if let Some(before_op) = window.before {
                let before_pat = before_op.materialize_for_len(1);
                if !before_pat.is_empty()
                    && let Some(idx) = rfind_subslice(buf, &before_pat)
                {
                    win_start = idx + before_pat.len();
                }
            }
            if win_start >= win_end {
                (0, 0)
            } else {
                (win_start, win_end)
            }
        }
    }
}

/// Precomputes window and `LEADING`/`TRAILING` span boundaries for a single clause.
///
/// # Arguments
///
/// * `buf` - Normalized inspected byte slice.
/// * `kind` - Clause [`InspectMatchKind`].
/// * `pattern` - Pattern [`InspectOperand`].
/// * `window` - Clause [`InspectWindowSpec`].
/// * `direction` - [`InspectDirection`].
#[must_use]
fn prepare_clause(
    buf: &[u8],
    kind: InspectMatchKind,
    pattern: InspectOperand<'_>,
    window: InspectWindowSpec<'_>,
    direction: InspectDirection,
) -> PreparedClause {
    let (win_start, win_end) = resolve_inspect_window(buf, window, direction);
    let pat = if kind == InspectMatchKind::Characters {
        Vec::new()
    } else {
        pattern.materialize_for_len(1)
    };

    let win_len = win_end.saturating_sub(win_start);
    let lead_next = if kind == InspectMatchKind::Leading && !pat.is_empty() && win_len >= pat.len()
    {
        match direction {
            InspectDirection::Forward => Some(win_start),
            InspectDirection::Backward => Some(win_end - pat.len()),
        }
    } else {
        None
    };

    let mut trail_bound = match direction {
        InspectDirection::Forward => win_end,
        InspectDirection::Backward => win_start,
    };
    if kind == InspectMatchKind::Trailing && !pat.is_empty() && win_start < win_end {
        let win_slice = buf.get(win_start..win_end).unwrap_or(&[]);
        match direction {
            InspectDirection::Forward => {
                let mut end_off = win_slice.len();
                while end_off >= pat.len()
                    && win_slice.get(end_off - pat.len()..end_off) == Some(pat.as_slice())
                {
                    end_off -= pat.len();
                }
                trail_bound = win_start + end_off;
            }
            InspectDirection::Backward => {
                let mut off = 0;
                while win_slice.get(off..off + pat.len()) == Some(pat.as_slice()) {
                    off += pat.len();
                }
                trail_bound = win_start + off;
            }
        }
    }

    PreparedClause {
        win_start,
        win_end,
        kind,
        pat,
        lead_next,
        trail_bound,
        first_used: false,
    }
}

/// Tests whether `buf[pos..pos + pat.len()] == pat`.
///
/// # Arguments
///
/// * `buf` - Inspected buffer.
/// * `pos` - Candidate start index.
/// * `pat` - Non-empty pattern slice.
#[must_use]
fn slice_matches(buf: &[u8], pos: usize, pat: &[u8]) -> bool {
    buf.get(pos..pos + pat.len()) == Some(pat)
}

/// Attempts to match `prep` at left-edge `pos` during a [`InspectDirection::Forward`] scan,
/// returning matched byte count on success.
///
/// # Arguments
///
/// * `prep` - Mutable [`PreparedClause`].
/// * `buf` - Normalized inspected byte slice.
/// * `pos` - Current 0-based cursor index.
fn try_match_forward(prep: &mut PreparedClause, buf: &[u8], pos: usize) -> Option<usize> {
    if pos < prep.win_start || pos >= prep.win_end {
        return None;
    }
    match prep.kind {
        InspectMatchKind::Characters => Some(1),
        InspectMatchKind::All => {
            if !prep.pat.is_empty()
                && pos + prep.pat.len() <= prep.win_end
                && slice_matches(buf, pos, &prep.pat)
            {
                Some(prep.pat.len())
            } else {
                None
            }
        }
        InspectMatchKind::Leading => {
            if prep.lead_next.is_some_and(|np| pos > np) {
                prep.lead_next = None;
            }
            if prep.lead_next == Some(pos) {
                if slice_matches(buf, pos, &prep.pat) {
                    let next = pos + prep.pat.len();
                    prep.lead_next = (next + prep.pat.len() <= prep.win_end).then_some(next);
                    Some(prep.pat.len())
                } else {
                    prep.lead_next = None;
                    None
                }
            } else {
                None
            }
        }
        InspectMatchKind::First => {
            if !prep.first_used
                && !prep.pat.is_empty()
                && pos + prep.pat.len() <= prep.win_end
                && slice_matches(buf, pos, &prep.pat)
            {
                prep.first_used = true;
                Some(prep.pat.len())
            } else {
                None
            }
        }
        InspectMatchKind::Trailing => {
            let plen = prep.pat.len();
            if plen > 0
                && pos >= prep.trail_bound
                && pos + plen <= prep.win_end
                && (prep.win_end - pos).is_multiple_of(plen)
            {
                Some(plen)
            } else {
                None
            }
        }
    }
}

/// Attempts to match `prep` at left-edge `pos` during a [`InspectDirection::Backward`] scan,
/// returning matched byte count on success (`pos + len <= consumed_from`).
///
/// # Arguments
///
/// * `prep` - Mutable [`PreparedClause`].
/// * `buf` - Normalized inspected byte slice.
/// * `pos` - Current right-to-left 0-based cursor index.
/// * `consumed_from` - Lowest byte index already matched to the right of `pos`.
fn try_match_backward(
    prep: &mut PreparedClause,
    buf: &[u8],
    pos: usize,
    consumed_from: usize,
) -> Option<usize> {
    let eff_end = prep.win_end.min(consumed_from);
    if pos < prep.win_start || pos >= eff_end {
        return None;
    }
    match prep.kind {
        InspectMatchKind::Characters => Some(1),
        InspectMatchKind::All => {
            let plen = prep.pat.len();
            if plen > 0 && pos + plen <= eff_end && slice_matches(buf, pos, &prep.pat) {
                Some(plen)
            } else {
                None
            }
        }
        InspectMatchKind::Leading => {
            if prep.lead_next.is_some_and(|np| pos < np) {
                prep.lead_next = None;
            }
            if prep.lead_next == Some(pos) {
                let plen = prep.pat.len();
                if pos + plen <= eff_end && slice_matches(buf, pos, &prep.pat) {
                    prep.lead_next = if pos >= prep.win_start + plen {
                        Some(pos - plen)
                    } else {
                        None
                    };
                    Some(plen)
                } else {
                    prep.lead_next = None;
                    None
                }
            } else {
                None
            }
        }
        InspectMatchKind::First => {
            let plen = prep.pat.len();
            if !prep.first_used
                && plen > 0
                && pos + plen <= eff_end
                && slice_matches(buf, pos, &prep.pat)
            {
                prep.first_used = true;
                Some(plen)
            } else {
                None
            }
        }
        InspectMatchKind::Trailing => {
            let plen = prep.pat.len();
            if plen > 0
                && pos + plen <= prep.trail_bound.min(eff_end)
                && (pos - prep.win_start).is_multiple_of(plen)
            {
                Some(plen)
            } else {
                None
            }
        }
    }
}

/// Resolves a 1-byte [`InspectOperand`] without heap allocation when `op` represents a single-byte pattern/replacement.
///
/// # Arguments
///
/// * `op` - [`InspectOperand`] to inspect.
#[must_use]
const fn single_byte_inspect_operand(op: InspectOperand<'_>) -> Option<u8> {
    match op {
        InspectOperand::FigurativeAll(&[]) => Some(b' '),
        InspectOperand::Bytes(&[b])
        | InspectOperand::FigurativeByte(b)
        | InspectOperand::FigurativeAll(&[b, ..]) => Some(b),
        InspectOperand::Bytes(_) => None,
    }
}

/// Counts occurrences of `needle` in `buf` using 16-byte (`WASM simd128` / `SSE2` / `NEON`) exact chunks.
///
/// # Arguments
///
/// * `buf` - Input byte slice.
/// * `needle` - Target byte value.
#[must_use]
pub fn count_byte_chunked_16(buf: &[u8], needle: u8) -> i64 {
    let mut hits = 0_i64;
    let (chunks, rem) = buf.as_chunks::<16>();
    for chunk in chunks {
        let mut lane_hits = 0_i64;
        for &b in chunk {
            lane_hits += i64::from(b == needle);
        }
        hits += lane_hits;
    }
    for &b in rem {
        hits += i64::from(b == needle);
    }
    hits
}

/// Replaces every byte equal to `from_b` with `to_b` in `buf` using branchless 16-byte (`WASM simd128` / `SSE2` / `NEON`) chunks.
///
/// # Arguments
///
/// * `buf` - Mutable byte slice.
/// * `from_b` - Source byte to match.
/// * `to_b` - Replacement byte.
pub fn replace_byte_chunked_16(buf: &mut [u8], from_b: u8, to_b: u8) {
    let (chunks, rem) = buf.as_chunks_mut::<16>();
    for chunk in chunks {
        for slot in chunk {
            *slot = if *slot == from_b { to_b } else { *slot };
        }
    }
    for slot in rem {
        *slot = if *slot == from_b { to_b } else { *slot };
    }
}

/// Converts ASCII lowercase (`'a'..='z'`) bytes in `buf` to uppercase in-place using branchless 16-byte (`simd128`) chunks.
///
/// # Arguments
///
/// * `buf` - Mutable ASCII/UTF-8 byte slice.
pub fn uppercase_ascii_in_place_16(buf: &mut [u8]) {
    let (chunks, rem) = buf.as_chunks_mut::<16>();
    for chunk in chunks {
        for slot in chunk {
            let is_low = slot.wrapping_sub(b'a') <= 25;
            *slot = if is_low { *slot - 32 } else { *slot };
        }
    }
    for slot in rem {
        let is_low = slot.wrapping_sub(b'a') <= 25;
        *slot = if is_low { *slot - 32 } else { *slot };
    }
}

/// Converts ASCII uppercase (`'A'..='Z'`) bytes in `buf` to lowercase in-place using branchless 16-byte (`simd128`) chunks.
///
/// # Arguments
///
/// * `buf` - Mutable ASCII/UTF-8 byte slice.
pub fn lowercase_ascii_in_place_16(buf: &mut [u8]) {
    let (chunks, rem) = buf.as_chunks_mut::<16>();
    for chunk in chunks {
        for slot in chunk {
            let is_up = slot.wrapping_sub(b'A') <= 25;
            *slot = if is_up { *slot + 32 } else { *slot };
        }
    }
    for slot in rem {
        let is_up = slot.wrapping_sub(b'A') <= 25;
        *slot = if is_up { *slot + 32 } else { *slot };
    }
}

/// Returns `true` when every byte in `buf` equals `expected` using branchless 16-byte (`simd128`) chunks.
///
/// # Arguments
///
/// * `buf` - Input byte slice.
/// * `expected` - Expected uniform fill/padding byte (e.g. `b' '`).
#[must_use]
pub fn is_all_byte_16(buf: &[u8], expected: u8) -> bool {
    let (chunks, rem) = buf.as_chunks::<16>();
    for chunk in chunks {
        let mut diff_or = 0_u8;
        for &b in chunk {
            diff_or |= b ^ expected;
        }
        if diff_or != 0 {
            return false;
        }
    }
    rem.iter().all(|&b| b == expected)
}

/// Counts occurrences of `needle` in `buf` using 32-byte (`AVX2` / `2xNEON`) exact chunks.
///
/// # Arguments
///
/// * `buf` - Input byte slice.
/// * `needle` - Target byte value.
#[must_use]
pub fn count_byte_chunked_32(buf: &[u8], needle: u8) -> i64 {
    let mut hits = 0_i64;
    let (chunks, rem) = buf.as_chunks::<32>();
    for chunk in chunks {
        let mut lane_hits = 0_i64;
        for &b in chunk {
            lane_hits += i64::from(b == needle);
        }
        hits += lane_hits;
    }
    for &b in rem {
        hits += i64::from(b == needle);
    }
    hits
}

/// Replaces every byte equal to `from_b` with `to_b` in `buf` using branchless 32-byte (`AVX2` / `2xNEON`) chunks.
///
/// # Arguments
///
/// * `buf` - Mutable byte slice.
/// * `from_b` - Source byte to match.
/// * `to_b` - Replacement byte.
pub fn replace_byte_chunked_32(buf: &mut [u8], from_b: u8, to_b: u8) {
    let (chunks, rem) = buf.as_chunks_mut::<32>();
    for chunk in chunks {
        for slot in chunk {
            *slot = if *slot == from_b { to_b } else { *slot };
        }
    }
    for slot in rem {
        *slot = if *slot == from_b { to_b } else { *slot };
    }
}

/// Attempts a zero-allocation forward single-clause `TALLYING` scan (`CHARACTERS` or `ALL` without `BEFORE`/`AFTER`).
///
/// # Arguments
///
/// * `buf` - Normalized inspected byte slice.
/// * `clauses` - Candidate [`InspectTallyClause`] slice.
/// * `deltas` - Mutable counter increments indexed by `clause.counter_slot`.
/// * `direction` - [`InspectDirection`].
#[must_use]
fn try_execute_single_tally_fast(
    buf: &[u8],
    clauses: &[InspectTallyClause<'_>],
    deltas: &mut [i64],
    direction: InspectDirection,
) -> bool {
    let [c] = clauses else {
        return false;
    };
    if direction != InspectDirection::Forward
        || c.window.after.is_some()
        || c.window.before.is_some()
    {
        return false;
    }
    match c.kind {
        InspectMatchKind::Characters => {
            let n = i64::try_from(buf.len()).unwrap_or(0);
            let _ignored = deltas.get_mut(c.counter_slot).map(|acc| *acc += n);
            true
        }
        InspectMatchKind::All => match c.pattern {
            InspectOperand::Bytes([]) => true,
            InspectOperand::Bytes(pat) if pat.len() > 1 => {
                let mut hits = 0_i64;
                let mut pos = 0;
                while pos + pat.len() <= buf.len() {
                    if slice_matches(buf, pos, pat) {
                        hits += 1;
                        pos += pat.len();
                    } else {
                        pos += 1;
                    }
                }
                let _ignored = deltas.get_mut(c.counter_slot).map(|acc| *acc += hits);
                true
            }
            other => {
                let b0 = single_byte_inspect_operand(other).unwrap_or(b' ');
                let hits = count_byte_chunked_16(buf, b0);
                let _ignored = deltas.get_mut(c.counter_slot).map(|acc| *acc += hits);
                true
            }
        },
        InspectMatchKind::Leading | InspectMatchKind::First | InspectMatchKind::Trailing => false,
    }
}

/// Attempts a zero-allocation forward single-clause `REPLACING` pass (`CHARACTERS` or `ALL` without `BEFORE`/`AFTER`).
///
/// # Arguments
///
/// * `target` - Mutable inspected field bytes (embedded zoned sign already detached).
/// * `clauses` - Candidate [`InspectReplaceClause`] slice.
/// * `direction` - [`InspectDirection`].
#[must_use]
fn try_execute_single_replace_fast(
    target: &mut [u8],
    clauses: &[InspectReplaceClause<'_>],
    direction: InspectDirection,
) -> bool {
    let [c] = clauses else {
        return false;
    };
    if direction != InspectDirection::Forward
        || c.window.after.is_some()
        || c.window.before.is_some()
    {
        return false;
    }
    match c.kind {
        InspectMatchKind::Characters => {
            let Some(rep_b) = single_byte_inspect_operand(c.by) else {
                return false;
            };
            target.fill(rep_b);
            true
        }
        InspectMatchKind::All => {
            let (Some(from_b), Some(to_b)) = (
                single_byte_inspect_operand(c.pattern),
                single_byte_inspect_operand(c.by),
            ) else {
                return false;
            };
            replace_byte_chunked_16(target, from_b, to_b);
            true
        }
        InspectMatchKind::Leading | InspectMatchKind::First | InspectMatchKind::Trailing => false,
    }
}

/// Executes an `INSPECT [BACKWARD] ... TALLYING ...` pass over `target` with explicit [`InspectDirection`].
///
/// # Arguments
///
/// * `target` - Inspected target field bytes.
/// * `target_desc` - Optional [`MoveFieldDesc`] for embedded zoned sign normalization.
/// * `clauses` - Ordered [`InspectTallyClause`] rules.
/// * `deltas` - Mutable counter increments indexed by `clause.counter_slot`.
/// * `direction` - [`InspectDirection`] (`Forward` vs `Backward`).
pub fn execute_inspect_tallying_with_direction(
    target: &[u8],
    target_desc: Option<&MoveFieldDesc>,
    clauses: &[InspectTallyClause<'_>],
    deltas: &mut [i64],
    direction: InspectDirection,
) {
    let norm: std::borrow::Cow<'_, [u8]> = if matches!(
        target_desc.map(|d| &d.ty),
        Some(HirType::ZonedDecimal {
            sign: NumericSignSpec::EmbeddedLeading | NumericSignSpec::EmbeddedTrailing,
            ..
        })
    ) {
        let mut owned = target.to_vec();
        let _ignored = detach_target_zoned_sign(&mut owned, target_desc);
        std::borrow::Cow::Owned(owned)
    } else {
        std::borrow::Cow::Borrowed(target)
    };
    let buf: &[u8] = &norm;
    if try_execute_single_tally_fast(buf, clauses, deltas, direction) {
        return;
    }
    let mut prepared: Vec<(usize, PreparedClause)> = clauses
        .iter()
        .map(|c| {
            (
                c.counter_slot,
                prepare_clause(buf, c.kind, c.pattern, c.window, direction),
            )
        })
        .collect();

    match direction {
        InspectDirection::Forward => {
            let mut pos = 0;
            while pos < buf.len() {
                let mut step = 1;
                for (slot, prep) in &mut prepared {
                    if let Some(len) = try_match_forward(prep, buf, pos) {
                        let _ignored = deltas.get_mut(*slot).map(|acc| *acc += 1);
                        step = len;
                        break;
                    }
                }
                pos += step;
            }
        }
        InspectDirection::Backward => {
            let mut consumed_from = buf.len();
            for pos in (0..buf.len()).rev() {
                for (slot, prep) in &mut prepared {
                    if let Some(len) = try_match_backward(prep, buf, pos, consumed_from) {
                        let _ignored = deltas.get_mut(*slot).map(|acc| *acc += 1);
                        consumed_from = pos;
                        _ = len;
                        break;
                    }
                }
            }
        }
    }
}

/// Executes a forward `INSPECT ... TALLYING ...` pass over `target`, accumulating match counts into `deltas`.
///
/// Note: COBOL `INSPECT TALLYING` **adds** to the existing value of each counter; callers
/// initialize `deltas` to `0` and add each resulting `deltas[i]` onto counter `i`.
///
/// # Arguments
///
/// * `target` - Inspected target field bytes.
/// * `target_desc` - Optional [`MoveFieldDesc`] for embedded zoned sign normalization.
/// * `clauses` - Ordered [`InspectTallyClause`] rules.
/// * `deltas` - Mutable counter increments indexed by `clause.counter_slot`.
pub fn execute_inspect_tallying(
    target: &[u8],
    target_desc: Option<&MoveFieldDesc>,
    clauses: &[InspectTallyClause<'_>],
    deltas: &mut [i64],
) {
    execute_inspect_tallying_with_direction(
        target,
        target_desc,
        clauses,
        deltas,
        InspectDirection::Forward,
    );
}

/// Executes an `INSPECT [BACKWARD] ... REPLACING ...` pass in-place on `target` with explicit [`InspectDirection`].
///
/// # Arguments
///
/// * `target` - Mutable inspected field bytes.
/// * `target_desc` - Optional [`MoveFieldDesc`] for embedded zoned sign detach/restore.
/// * `clauses` - Ordered [`InspectReplaceClause`] rules.
/// * `direction` - [`InspectDirection`] (`Forward` vs `Backward`).
pub fn execute_inspect_replacing_with_direction(
    target: &mut [u8],
    target_desc: Option<&MoveFieldDesc>,
    clauses: &[InspectReplaceClause<'_>],
    direction: InspectDirection,
) {
    let sign_restore = detach_target_zoned_sign(target, target_desc);
    if try_execute_single_replace_fast(target, clauses, direction) {
        restore_target_zoned_sign(target, sign_restore);
        return;
    }
    let snapshot = target.to_vec();
    let mut prepared: Vec<(PreparedClause, Vec<u8>)> = clauses
        .iter()
        .map(|c| {
            let prep = prepare_clause(&snapshot, c.kind, c.pattern, c.window, direction);
            let rep_len = if c.kind == InspectMatchKind::Characters {
                1
            } else {
                prep.pat.len().max(1)
            };
            let rep_bytes = c.by.materialize_for_len(rep_len);
            (prep, rep_bytes)
        })
        .collect();

    match direction {
        InspectDirection::Forward => {
            let mut pos = 0;
            while pos < snapshot.len() {
                let mut step = 1;
                for (prep, rep) in &mut prepared {
                    if let Some(len) = try_match_forward(prep, &snapshot, pos) {
                        let _ignored = target
                            .get_mut(pos..pos + len)
                            .zip(rep.get(..len))
                            .map(|(dst_seg, src_seg)| dst_seg.copy_from_slice(src_seg));
                        step = len;
                        break;
                    }
                }
                pos += step;
            }
        }
        InspectDirection::Backward => {
            let mut consumed_from = snapshot.len();
            for pos in (0..snapshot.len()).rev() {
                for (prep, rep) in &mut prepared {
                    if let Some(len) = try_match_backward(prep, &snapshot, pos, consumed_from) {
                        let _ignored = target
                            .get_mut(pos..pos + len)
                            .zip(rep.get(..len))
                            .map(|(dst_seg, src_seg)| dst_seg.copy_from_slice(src_seg));
                        consumed_from = pos;
                        break;
                    }
                }
            }
        }
    }
    restore_target_zoned_sign(target, sign_restore);
}

/// Executes a forward `INSPECT ... REPLACING ...` pass in-place on `target`.
///
/// # Arguments
///
/// * `target` - Mutable inspected field bytes.
/// * `target_desc` - Optional [`MoveFieldDesc`] for embedded zoned sign detach/restore.
/// * `clauses` - Ordered [`InspectReplaceClause`] rules.
pub fn execute_inspect_replacing(
    target: &mut [u8],
    target_desc: Option<&MoveFieldDesc>,
    clauses: &[InspectReplaceClause<'_>],
) {
    execute_inspect_replacing_with_direction(
        target,
        target_desc,
        clauses,
        InspectDirection::Forward,
    );
}

/// Executes an `INSPECT [BACKWARD] ... CONVERTING ...` pass in-place on `target` with explicit [`InspectDirection`].
///
/// # Arguments
///
/// * `target` - Mutable inspected field bytes.
/// * `target_desc` - Optional [`MoveFieldDesc`] for embedded zoned sign detach/restore.
/// * `spec` - [`InspectConvertSpec`] conversion specification.
/// * `direction` - [`InspectDirection`] (`Forward` vs `Backward`).
pub fn execute_inspect_converting_with_direction(
    target: &mut [u8],
    target_desc: Option<&MoveFieldDesc>,
    spec: InspectConvertSpec<'_>,
    direction: InspectDirection,
) {
    let sign_restore = detach_target_zoned_sign(target, target_desc);
    let (win_start, win_end) = resolve_inspect_window(target, spec.window, direction);
    let from_bytes = spec.from.materialize_for_len(1);
    let to_bytes = spec.to.materialize_for_len(from_bytes.len());

    let mut map = [None; 256];
    for (&f_b, &t_b) in from_bytes.iter().zip(to_bytes.iter()) {
        let _ignored = map.get_mut(usize::from(f_b)).map(|entry| {
            if entry.is_none() {
                *entry = Some(t_b);
            }
        });
    }

    for ch in target.get_mut(win_start..win_end).unwrap_or(&mut []) {
        if let Some(mapped) = map.get(usize::from(*ch)).copied().flatten() {
            *ch = mapped;
        }
    }
    restore_target_zoned_sign(target, sign_restore);
}

/// Executes a forward `INSPECT ... CONVERTING ...` or `TRANSFORM` pass in-place on `target`.
///
/// Each character inside the active window is translated at most once using the first matching
/// byte in `spec.from` (ISO/IEC 1989:2023 `INSPECT` Format 4 single-translation rule).
///
/// # Arguments
///
/// * `target` - Mutable inspected field bytes.
/// * `target_desc` - Optional [`MoveFieldDesc`] for embedded zoned sign detach/restore.
/// * `spec` - [`InspectConvertSpec`] conversion specification.
pub fn execute_inspect_converting(
    target: &mut [u8],
    target_desc: Option<&MoveFieldDesc>,
    spec: InspectConvertSpec<'_>,
) {
    execute_inspect_converting_with_direction(target, target_desc, spec, InspectDirection::Forward);
}

/// Executes a combined ISO COBOL Format 3 `INSPECT [BACKWARD] ... TALLYING ... REPLACING ...` statement.
///
/// # Arguments
///
/// * `target` - Mutable inspected field bytes.
/// * `target_desc` - Optional [`MoveFieldDesc`] for embedded zoned sign detach/restore.
/// * `tally_clauses` - Ordered [`InspectTallyClause`] rules.
/// * `deltas` - Mutable counter increments indexed by `clause.counter_slot`.
/// * `replace_clauses` - Ordered [`InspectReplaceClause`] rules.
/// * `direction` - [`InspectDirection`] (`Forward` vs `Backward`).
pub fn execute_inspect_tallying_and_replacing_with_direction(
    target: &mut [u8],
    target_desc: Option<&MoveFieldDesc>,
    tally_clauses: &[InspectTallyClause<'_>],
    deltas: &mut [i64],
    replace_clauses: &[InspectReplaceClause<'_>],
    direction: InspectDirection,
) {
    execute_inspect_tallying_with_direction(target, target_desc, tally_clauses, deltas, direction);
    execute_inspect_replacing_with_direction(target, target_desc, replace_clauses, direction);
}

/// Executes a combined forward ISO COBOL Format 3 `INSPECT ... TALLYING ... REPLACING ...` statement.
///
/// Per ISO/IEC 1989:2023 `INSPECT` General Rules, `TALLYING` executes completely against the
/// initial contents of `target` before `REPLACING` mutates `target` in-place.
///
/// # Arguments
///
/// * `target` - Mutable inspected field bytes.
/// * `target_desc` - Optional [`MoveFieldDesc`] for embedded zoned sign detach/restore.
/// * `tally_clauses` - Ordered [`InspectTallyClause`] rules.
/// * `deltas` - Mutable counter increments indexed by `clause.counter_slot`.
/// * `replace_clauses` - Ordered [`InspectReplaceClause`] rules.
pub fn execute_inspect_tallying_and_replacing(
    target: &mut [u8],
    target_desc: Option<&MoveFieldDesc>,
    tally_clauses: &[InspectTallyClause<'_>],
    deltas: &mut [i64],
    replace_clauses: &[InspectReplaceClause<'_>],
) {
    execute_inspect_tallying_and_replacing_with_direction(
        target,
        target_desc,
        tally_clauses,
        deltas,
        replace_clauses,
        InspectDirection::Forward,
    );
}

/// Executes a legacy COBOL `TRANSFORM target CHARACTERS FROM from TO to` statement in-place.
///
/// Equivalent to `INSPECT target CONVERTING from TO to` across the entire item.
///
/// # Arguments
///
/// * `target` - Mutable target field bytes.
/// * `target_desc` - Optional [`MoveFieldDesc`] for embedded zoned sign detach/restore.
/// * `from` - Source character alphabet (`FROM`).
/// * `to` - Replacement character alphabet (`TO`).
pub fn execute_transform(
    target: &mut [u8],
    target_desc: Option<&MoveFieldDesc>,
    from: InspectOperand<'_>,
    to: InspectOperand<'_>,
) {
    execute_inspect_converting(
        target,
        target_desc,
        InspectConvertSpec {
            from,
            to,
            window: InspectWindowSpec::default(),
        },
    );
}
