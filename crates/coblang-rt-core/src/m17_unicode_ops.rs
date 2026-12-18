//! Character-indexed `INSPECT`, `STRING`, and `UNSTRING` execution over `NATIONAL` (`UTF-16LE`)
//! and `UTF-8` (`PIC U`) fields (`Milestone M17`).

#![deny(clippy::indexing_slicing)]

use core::cmp::Ordering;

use coblang_common::{CoblangError, Result};
use coblang_hir::HirType;
use coblang_pic::{
    InspectDirection, InspectMatchKind, Justification, MoveFieldDesc, MoveSource, StringDelimiter,
    StringFlowOutcome, StringSourcePiece, UnstringMatchMode, execute_move,
    pad_or_truncate_utf8_bytes_lossless, pad_or_truncate_utf8_chars_lossless, utf8_active_prefix,
};

use crate::m10_staging::{
    StagedInspectOperand, StagedReplaceClause, StagedStringDelim, StagedTallyClause,
};

/// Character-unit mode of a `STRING`, `UNSTRING`, or `INSPECT` target/source field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CharUnitMode {
    /// Single-byte ASCII or EBCDIC (`1` byte per character position).
    #[default]
    SingleByte,
    /// `NATIONAL` / `NATIONAL-EDITED` (`2` bytes per UTF-16LE code unit).
    NationalUtf16Le,
    /// `UTF-8` (`USAGE UTF-8 [BYTE-LENGTH IS m]`, variable-width Unicode scalar positions).
    Utf8Scalars,
    /// `PIC U(n)` (`USAGE UTF-8`) fixed-character-capacity buffer (`n` Unicode scalar positions in `4 * n` bytes).
    Utf8FixedChars(u32),
}

impl CharUnitMode {
    /// Classifies `desc_opt` into its [`CharUnitMode`].
    ///
    /// # Arguments
    ///
    /// * `desc_opt` - Optional [`MoveFieldDesc`] of the subject/source/destination.
    #[must_use]
    pub const fn from_desc(desc_opt: Option<&MoveFieldDesc>) -> Self {
        match desc_opt {
            Some(d) => match d.ty {
                HirType::National { .. } | HirType::NationalEdited { .. } => Self::NationalUtf16Le,
                HirType::Utf8 { .. } => Self::Utf8Scalars,
                HirType::Utf8Chars { max_chars, .. } => Self::Utf8FixedChars(max_chars),
                _ => Self::SingleByte,
            },
            None => Self::SingleByte,
        }
    }
}

/// Decodes an operand byte slice into Unicode scalar `char` units under `mode`.
///
/// Handles UTF-16LE field bytes (`NationalUtf16Le`), UTF-16BE literals (`[0x00, b'A']` when heuristic
/// or explicit), and UTF-8/ASCII bytes.
///
/// # Arguments
///
/// * `raw` - Raw operand bytes.
/// * `mode` - Active [`CharUnitMode`].
#[must_use]
pub fn bytes_to_unit_chars(raw: &[u8], mode: CharUnitMode) -> Vec<char> {
    match mode {
        CharUnitMode::NationalUtf16Le => decode_utf16le_units_as_chars(raw),
        CharUnitMode::Utf8FixedChars(max_chars) => {
            let cap = max_chars as usize;
            let active = utf8_active_prefix(raw, max_chars);
            let mut chars: Vec<char> = String::from_utf8_lossy(active).chars().take(cap).collect();
            while chars.len() < cap {
                chars.push(' ');
            }
            chars
        }
        CharUnitMode::Utf8Scalars | CharUnitMode::SingleByte => {
            String::from_utf8_lossy(raw).chars().collect()
        }
    }
}

/// Decodes UTF-16LE byte pairs into `Vec<char>` (treating unpaired surrogates as `U+FFFD`).
///
/// # Arguments
///
/// * `bytes` - UTF-16LE byte slice.
#[must_use]
pub fn decode_utf16le_units_as_chars(bytes: &[u8]) -> Vec<char> {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .collect();
    char::decode_utf16(units)
        .map(|r| r.unwrap_or('\u{FFFD}'))
        .collect()
}

/// Encodes `chars` back into UTF-16LE bytes (`2` bytes per BMP unit).
///
/// # Arguments
///
/// * `chars` - Unicode scalar slice.
#[must_use]
pub fn encode_chars_to_utf16le(chars: &[char]) -> Vec<u8> {
    let mut out = Vec::with_capacity(chars.len() * 2);
    let mut buf = [0_u16; 2];
    for &ch in chars {
        for &u in ch.encode_utf16(&mut buf).iter() {
            out.extend_from_slice(&u.to_le_bytes());
        }
    }
    out
}

/// Encodes `chars` into a UTF-8 `Vec<u8>`.
///
/// # Arguments
///
/// * `chars` - Unicode scalar slice.
#[must_use]
pub fn encode_chars_to_utf8(chars: &[char]) -> Vec<u8> {
    let s: String = chars.iter().collect();
    s.into_bytes()
}

/// Materializes a [`StagedInspectOperand`] into `Vec<char>` under `mode`.
///
/// # Arguments
///
/// * `op` - Staged operand.
/// * `target_len` - Target character length (`1` for standalone pattern, or pattern len for `BY`/`TO`).
/// * `mode` - Active [`CharUnitMode`].
#[must_use]
fn materialize_operand_chars(
    op: &StagedInspectOperand,
    target_len: usize,
    mode: CharUnitMode,
) -> Vec<char> {
    let req = target_len.max(1);
    match op {
        StagedInspectOperand::FigurativeByte(b) => {
            let ch = char::from(*b);
            vec![ch; req]
        }
        StagedInspectOperand::FigurativeAll(pat) => {
            let unit = decode_operand_auto_chars(pat, mode);
            if unit.is_empty() {
                vec![' '; req]
            } else {
                unit.into_iter().cycle().take(req).collect()
            }
        }
        StagedInspectOperand::Bytes(raw) => decode_operand_auto_chars(raw, mode),
    }
}

/// Decodes an operand byte vector (which may be UTF-16LE from a `PIC N` field, UTF-16BE from `N"..."`,
/// or UTF-8/ASCII) into `Vec<char>`.
///
/// # Arguments
///
/// * `raw` - Raw operand bytes.
/// * `mode` - Subject [`CharUnitMode`].
#[must_use]
pub fn decode_operand_auto_chars(raw: &[u8], mode: CharUnitMode) -> Vec<char> {
    if mode == CharUnitMode::NationalUtf16Le && raw.len().is_multiple_of(2) && !raw.is_empty() {
        // Distinguish UTF-16BE (`[0x00, ascii]`) vs UTF-16LE (`[ascii, 0x00]`) when ASCII BMP.
        let pairs = raw.as_chunks::<2>().0;
        let looks_be = pairs.iter().all(|p| p[0] == 0 && p[1] != 0);
        if looks_be {
            let units: Vec<u16> = pairs.iter().map(|p| u16::from_be_bytes(*p)).collect();
            return char::decode_utf16(units)
                .map(|r| r.unwrap_or('\u{FFFD}'))
                .collect();
        }
        return decode_utf16le_units_as_chars(raw);
    }
    String::from_utf8_lossy(raw).chars().collect()
}

/// Computes `[start..end)` character window bounds inside `subject` for `after` / `before` under `direction`.
///
/// # Arguments
///
/// * `subject` - Subject character slice.
/// * `after` - Optional `AFTER INITIAL` operand.
/// * `before` - Optional `BEFORE INITIAL` operand.
/// * `mode` - Active [`CharUnitMode`].
/// * `direction` - [`InspectDirection`] (`Forward` vs `Backward`).
#[must_use]
fn resolve_char_window(
    subject: &[char],
    after: Option<&StagedInspectOperand>,
    before: Option<&StagedInspectOperand>,
    mode: CharUnitMode,
    direction: InspectDirection,
) -> (usize, usize) {
    match direction {
        InspectDirection::Forward => {
            let start = if let Some(af) = after {
                let pat = materialize_operand_chars(af, 1, mode);
                let Some(pos) = find_char_subslice(subject, &pat) else {
                    return (0, 0);
                };
                pos + pat.len()
            } else {
                0
            };
            let mut end = subject.len();
            if let Some(bf) = before {
                let pat = materialize_operand_chars(bf, 1, mode);
                if !pat.is_empty()
                    && let Some(pos) = find_char_subslice(subject, &pat)
                {
                    end = pos;
                }
            }
            if start >= end { (0, 0) } else { (start, end) }
        }
        InspectDirection::Backward => {
            let end = if let Some(af) = after {
                let pat = materialize_operand_chars(af, 1, mode);
                let Some(pos) = rfind_char_subslice(subject, &pat) else {
                    return (0, 0);
                };
                pos
            } else {
                subject.len()
            };
            let mut start = 0;
            if let Some(bf) = before {
                let pat = materialize_operand_chars(bf, 1, mode);
                if let Some(pos) = rfind_char_subslice(subject, &pat) {
                    start = pos + pat.len();
                }
            }
            if start >= end { (0, 0) } else { (start, end) }
        }
    }
}

/// Finds the first 0-based index where `needle` occurs inside `haystack`.
///
/// # Arguments
///
/// * `haystack` - Searched character slice.
/// * `needle` - Non-empty pattern slice.
#[must_use]
fn find_char_subslice(haystack: &[char], needle: &[char]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Finds the last 0-based index where `needle` occurs inside `haystack`.
///
/// # Arguments
///
/// * `haystack` - Searched character slice.
/// * `needle` - Non-empty pattern slice.
#[must_use]
fn rfind_char_subslice(haystack: &[char], needle: &[char]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    let last_start = haystack.len() - needle.len();
    (0..=last_start)
        .rev()
        .find(|&idx| haystack.get(idx..idx + needle.len()) == Some(needle))
}

/// Executes staged forward `INSPECT` `TALLYING` and `REPLACING` clauses over `NATIONAL` or `UTF-8` `target`.
///
/// # Arguments
///
/// * `target` - Mutable target field bytes.
/// * `mode` - `NationalUtf16Le` or `Utf8Scalars`.
/// * `tallies` - Staged [`StagedTallyClause`] slice.
/// * `replaces` - Staged [`StagedReplaceClause`] slice.
/// * `deltas` - Mutable counter delta accumulator slice.
pub fn execute_unicode_inspect_tally_replace(
    target: &mut [u8],
    mode: CharUnitMode,
    tallies: &[StagedTallyClause],
    replaces: &[StagedReplaceClause],
    deltas: &mut [i64],
) {
    execute_unicode_inspect_tally_replace_with_direction(
        target,
        mode,
        tallies,
        replaces,
        deltas,
        InspectDirection::Forward,
    );
}

/// Executes staged `INSPECT [BACKWARD]` `TALLYING` and `REPLACING` clauses over `NATIONAL` or `UTF-8` `target`.
///
/// # Arguments
///
/// * `target` - Mutable target field bytes.
/// * `mode` - `NationalUtf16Le` or `Utf8Scalars`.
/// * `tallies` - Staged [`StagedTallyClause`] slice.
/// * `replaces` - Staged [`StagedReplaceClause`] slice.
/// * `deltas` - Mutable counter delta accumulator slice.
/// * `direction` - [`InspectDirection`] (`Forward` vs `Backward`).
pub fn execute_unicode_inspect_tally_replace_with_direction(
    target: &mut [u8],
    mode: CharUnitMode,
    tallies: &[StagedTallyClause],
    replaces: &[StagedReplaceClause],
    deltas: &mut [i64],
    direction: InspectDirection,
) {
    let mut chars = bytes_to_unit_chars(target, mode);
    if !tallies.is_empty() {
        tally_unicode_chars(&chars, mode, tallies, deltas, direction);
    }
    if !replaces.is_empty() {
        replace_unicode_chars(&mut chars, mode, replaces, direction);
        write_back_unicode_chars(target, &chars, mode);
    }
}

/// Prepared per-clause Unicode window and `LEADING`/`TRAILING` state.
#[derive(Debug, Clone)]
struct PreparedUnicodeClause {
    /// Inclusive window start character index.
    ws: usize,
    /// Exclusive window end character index.
    we: usize,
    /// Clause match mode.
    kind: InspectMatchKind,
    /// Decoded pattern characters.
    pat: Vec<char>,
    /// Next expected left-edge index for `LEADING`.
    lead_next: Option<usize>,
    /// Precomputed `TRAILING` boundary.
    trail_bound: usize,
    /// Whether `FIRST` has fired.
    first_used: bool,
}

/// Precomputes [`PreparedUnicodeClause`] for one Unicode `INSPECT` clause.
///
/// # Arguments
///
/// * `chars` - Subject character slice.
/// * `kind` - Clause [`InspectMatchKind`].
/// * `pattern` - Pattern operand.
/// * `bounds` - `(after, before)` window bounds.
/// * `mode` - Active [`CharUnitMode`].
/// * `direction` - [`InspectDirection`].
#[must_use]
fn prepare_unicode_clause(
    chars: &[char],
    kind: InspectMatchKind,
    pattern: &StagedInspectOperand,
    bounds: (Option<&StagedInspectOperand>, Option<&StagedInspectOperand>),
    mode: CharUnitMode,
    direction: InspectDirection,
) -> PreparedUnicodeClause {
    let (ws, we) = resolve_char_window(chars, bounds.0, bounds.1, mode, direction);
    let pat = if kind == InspectMatchKind::Characters {
        Vec::new()
    } else {
        materialize_operand_chars(pattern, 1, mode)
    };
    let wlen = we.saturating_sub(ws);
    let lead_next = if kind == InspectMatchKind::Leading && wlen >= pat.len() {
        match direction {
            InspectDirection::Forward => Some(ws),
            InspectDirection::Backward => Some(we - pat.len()),
        }
    } else {
        None
    };
    let mut trail_bound = match direction {
        InspectDirection::Forward => we,
        InspectDirection::Backward => ws,
    };
    if kind == InspectMatchKind::Trailing && !pat.is_empty() && ws < we {
        let win_slice = chars.get(ws..we).unwrap_or(&[]);
        match direction {
            InspectDirection::Forward => {
                let mut end_off = win_slice.len();
                while end_off >= pat.len()
                    && win_slice.get(end_off - pat.len()..end_off) == Some(pat.as_slice())
                {
                    end_off -= pat.len();
                }
                trail_bound = ws + end_off;
            }
            InspectDirection::Backward => {
                let mut off = 0;
                while win_slice.get(off..off + pat.len()) == Some(pat.as_slice()) {
                    off += pat.len();
                }
                trail_bound = ws + off;
            }
        }
    }
    PreparedUnicodeClause {
        ws,
        we,
        kind,
        pat,
        lead_next,
        trail_bound,
        first_used: false,
    }
}

/// Attempts to match `prep` at left-edge `pos` over `chars` under `direction`.
///
/// # Arguments
///
/// * `prep` - Mutable [`PreparedUnicodeClause`].
/// * `chars` - Subject character slice.
/// * `pos` - Candidate character index.
/// * `consumed_from` - Right-to-left consumption ceiling (used when `Backward`).
/// * `direction` - [`InspectDirection`].
fn try_match_unicode_clause(
    prep: &mut PreparedUnicodeClause,
    chars: &[char],
    pos: usize,
    consumed_from: usize,
    direction: InspectDirection,
) -> Option<usize> {
    let eff_end = match direction {
        InspectDirection::Forward => prep.we,
        InspectDirection::Backward => prep.we.min(consumed_from),
    };
    if pos < prep.ws || pos >= eff_end {
        return None;
    }
    let plen = prep.pat.len();
    match prep.kind {
        InspectMatchKind::Characters => Some(1),
        InspectMatchKind::All => {
            (plen > 0 && pos + plen <= eff_end && chars.get(pos..pos + plen) == Some(&prep.pat))
                .then_some(plen)
        }
        InspectMatchKind::First => {
            if !prep.first_used
                && plen > 0
                && pos + plen <= eff_end
                && chars.get(pos..pos + plen) == Some(&prep.pat)
            {
                prep.first_used = true;
                Some(plen)
            } else {
                None
            }
        }
        InspectMatchKind::Leading => {
            match direction {
                InspectDirection::Forward => {
                    if prep.lead_next.is_some_and(|np| pos > np) {
                        prep.lead_next = None;
                    }
                    if prep.lead_next == Some(pos) {
                        if chars.get(pos..pos + plen) == Some(&prep.pat) {
                            let nxt = pos + plen;
                            prep.lead_next = (nxt + plen <= prep.we).then_some(nxt);
                            return Some(plen);
                        }
                        prep.lead_next = None;
                    }
                }
                InspectDirection::Backward => {
                    if prep.lead_next.is_some_and(|np| pos < np) {
                        prep.lead_next = None;
                    }
                    if prep.lead_next == Some(pos) {
                        if pos + plen <= eff_end && chars.get(pos..pos + plen) == Some(&prep.pat) {
                            prep.lead_next = if pos >= prep.ws + plen {
                                Some(pos - plen)
                            } else {
                                None
                            };
                            return Some(plen);
                        }
                        prep.lead_next = None;
                    }
                }
            }
            None
        }
        InspectMatchKind::Trailing => match direction {
            InspectDirection::Forward => (plen > 0
                && pos >= prep.trail_bound
                && pos + plen <= eff_end
                && (prep.we - pos).is_multiple_of(plen))
            .then_some(plen),
            InspectDirection::Backward => (plen > 0
                && pos + plen <= prep.trail_bound.min(eff_end)
                && (pos - prep.ws).is_multiple_of(plen))
            .then_some(plen),
        },
    }
}

/// Executes `TALLYING` clauses over `chars` under `direction`.
///
/// # Arguments
///
/// * `chars` - Subject character slice.
/// * `mode` - Active [`CharUnitMode`].
/// * `tallies` - Staged tally clauses.
/// * `deltas` - Output counter increments.
/// * `direction` - [`InspectDirection`].
fn tally_unicode_chars(
    chars: &[char],
    mode: CharUnitMode,
    tallies: &[StagedTallyClause],
    deltas: &mut [i64],
    direction: InspectDirection,
) {
    let mut preps: Vec<(usize, PreparedUnicodeClause)> = tallies
        .iter()
        .map(|c| {
            (
                c.counter_slot,
                prepare_unicode_clause(
                    chars,
                    c.kind,
                    &c.pattern,
                    (c.after.as_ref(), c.before.as_ref()),
                    mode,
                    direction,
                ),
            )
        })
        .collect();
    match direction {
        InspectDirection::Forward => {
            for (slot, prep) in &preps {
                if prep.kind == InspectMatchKind::Trailing && !prep.pat.is_empty() {
                    let count =
                        i64::try_from((prep.we - prep.trail_bound) / prep.pat.len()).unwrap_or(0);
                    if let Some(d) = deltas.get_mut(*slot) {
                        *d += count;
                    }
                }
            }
            let mut pos = 0;
            while pos < chars.len() {
                let mut step = 1;
                for (slot, prep) in &mut preps {
                    if prep.kind != InspectMatchKind::Trailing
                        && let Some(len) =
                            try_match_unicode_clause(prep, chars, pos, chars.len(), direction)
                    {
                        if let Some(d) = deltas.get_mut(*slot) {
                            *d += 1;
                        }
                        step = len;
                        break;
                    }
                }
                pos += step;
            }
        }
        InspectDirection::Backward => {
            let mut consumed = chars.len();
            for pos in (0..chars.len()).rev() {
                for (slot, prep) in &mut preps {
                    if try_match_unicode_clause(prep, chars, pos, consumed, direction).is_some() {
                        if let Some(d) = deltas.get_mut(*slot) {
                            *d += 1;
                        }
                        consumed = pos;
                        break;
                    }
                }
            }
        }
    }
}

/// Executes `REPLACING` clauses in-place over `chars` under `direction`.
///
/// # Arguments
///
/// * `chars` - Mutable subject character slice.
/// * `mode` - Active [`CharUnitMode`].
/// * `replaces` - Staged replace clauses.
/// * `direction` - [`InspectDirection`].
fn replace_unicode_chars(
    chars: &mut [char],
    mode: CharUnitMode,
    replaces: &[StagedReplaceClause],
    direction: InspectDirection,
) {
    let snapshot = chars.to_vec();
    let mut preps: Vec<(PreparedUnicodeClause, Vec<char>)> = replaces
        .iter()
        .map(|c| {
            let p = prepare_unicode_clause(
                &snapshot,
                c.kind,
                &c.pattern,
                (c.after.as_ref(), c.before.as_ref()),
                mode,
                direction,
            );
            let rlen = if c.kind == InspectMatchKind::Characters {
                1
            } else {
                p.pat.len().max(1)
            };
            let rep = materialize_operand_chars(&c.by, rlen, mode);
            (p, rep)
        })
        .collect();
    match direction {
        InspectDirection::Forward => {
            let mut pos = 0;
            while pos < snapshot.len() {
                let mut step = 1;
                for (prep, rep) in &mut preps {
                    if let Some(len) =
                        try_match_unicode_clause(prep, &snapshot, pos, snapshot.len(), direction)
                    {
                        for (dst, &src) in chars.iter_mut().skip(pos).take(len).zip(rep.iter()) {
                            *dst = src;
                        }
                        step = len;
                        break;
                    }
                }
                pos += step;
            }
        }
        InspectDirection::Backward => {
            let mut consumed = snapshot.len();
            for pos in (0..snapshot.len()).rev() {
                for (prep, rep) in &mut preps {
                    if let Some(len) =
                        try_match_unicode_clause(prep, &snapshot, pos, consumed, direction)
                    {
                        for (dst, &src) in chars.iter_mut().skip(pos).take(len).zip(rep.iter()) {
                            *dst = src;
                        }
                        consumed = pos;
                        break;
                    }
                }
            }
        }
    }
}

/// Executes forward `INSPECT ... CONVERTING` over `NATIONAL` or `UTF-8` `target`.
///
/// # Arguments
///
/// * `target` - Mutable target field bytes.
/// * `mode` - `NationalUtf16Le` or `Utf8Scalars`.
/// * `from` - `FROM` character map operand.
/// * `to` - `TO` character map operand.
/// * `bounds` - Optional `(after, before)` window bounds.
pub fn execute_unicode_inspect_converting(
    target: &mut [u8],
    mode: CharUnitMode,
    from: &StagedInspectOperand,
    to: &StagedInspectOperand,
    bounds: (Option<&StagedInspectOperand>, Option<&StagedInspectOperand>),
) {
    execute_unicode_inspect_converting_with_direction(
        target,
        mode,
        from,
        to,
        bounds,
        InspectDirection::Forward,
    );
}

/// Executes `INSPECT [BACKWARD] ... CONVERTING` over `NATIONAL` or `UTF-8` `target`.
///
/// # Arguments
///
/// * `target` - Mutable target field bytes.
/// * `mode` - `NationalUtf16Le` or `Utf8Scalars`.
/// * `from` - `FROM` character map operand.
/// * `to` - `TO` character map operand.
/// * `bounds` - Optional `(after, before)` window bounds.
/// * `direction` - [`InspectDirection`] (`Forward` vs `Backward`).
pub fn execute_unicode_inspect_converting_with_direction(
    target: &mut [u8],
    mode: CharUnitMode,
    from: &StagedInspectOperand,
    to: &StagedInspectOperand,
    bounds: (Option<&StagedInspectOperand>, Option<&StagedInspectOperand>),
    direction: InspectDirection,
) {
    let mut chars = bytes_to_unit_chars(target, mode);
    let (ws, we) = resolve_char_window(&chars, bounds.0, bounds.1, mode, direction);
    let from_c = materialize_operand_chars(from, 1, mode);
    let to_c = materialize_operand_chars(to, from_c.len().max(1), mode);
    for ch in chars.iter_mut().skip(ws).take(we.saturating_sub(ws)) {
        if let Some(idx) = from_c.iter().position(|&fc| fc == *ch)
            && let Some(&mapped) = to_c.get(idx)
        {
            *ch = mapped;
        }
    }
    write_back_unicode_chars(target, &chars, mode);
}

/// Writes `chars` back into `target` according to `mode` (`UTF-16LE` or lossless `UTF-8` space-padded).
///
/// # Arguments
///
/// * `target` - Mutable target byte buffer.
/// * `chars` - Updated Unicode scalar slice.
/// * `mode` - `NationalUtf16Le` or `Utf8Scalars`.
fn write_back_unicode_chars(target: &mut [u8], chars: &[char], mode: CharUnitMode) {
    match mode {
        CharUnitMode::NationalUtf16Le => {
            let encoded = encode_chars_to_utf16le(chars);
            for pair in target.as_chunks_mut::<2>().0 {
                *pair = [b' ', 0x00];
            }
            let n = target.len().min(encoded.len());
            target
                .get_mut(..n)
                .unwrap_or(&mut [])
                .copy_from_slice(encoded.get(..n).unwrap_or(&[]));
        }
        CharUnitMode::Utf8FixedChars(max_chars) => {
            let raw = encode_chars_to_utf8(chars);
            let padded = pad_or_truncate_utf8_chars_lossless(
                &raw,
                max_chars as usize,
                target.len(),
                Justification::Left,
            );
            target.copy_from_slice(&padded);
        }
        CharUnitMode::Utf8Scalars | CharUnitMode::SingleByte => {
            let raw = encode_chars_to_utf8(chars);
            let padded =
                pad_or_truncate_utf8_bytes_lossless(&raw, target.len(), Justification::Left);
            target.copy_from_slice(&padded);
        }
    }
}

/// Executes character-indexed `STRING` into a `NATIONAL` or `UTF-8` destination.
///
/// Updates `*ptr_one_based` in character positions (`1..=capacity+1`).
///
/// Executes a character-indexed `STRING` over borrowed [`StringSourcePiece`] slices (`NATIONAL` or `UTF-8`).
///
/// # Arguments
///
/// * `pieces` - Borrowed source pieces and delimiters.
/// * `dst` - Mutable destination byte slice.
/// * `mode` - `NationalUtf16Le` or `Utf8Scalars`.
/// * `ptr_one_based` - In/out 1-based character pointer.
#[must_use]
pub fn execute_unicode_string_borrowed(
    pieces: &[StringSourcePiece<'_>],
    dst: &mut [u8],
    mode: CharUnitMode,
    ptr_one_based: &mut i64,
) -> StringFlowOutcome {
    let mut dst_chars = bytes_to_unit_chars(dst, mode);
    let cap = i64::try_from(dst_chars.len()).unwrap_or(0);
    if *ptr_one_based < 1 || *ptr_one_based > cap {
        return StringFlowOutcome::Overflowed;
    }
    let mut overflow = StringFlowOutcome::Completed;
    'outer: for piece in pieces {
        let src_c = decode_operand_auto_chars(piece.bytes, mode);
        let eff: &[char] = match piece.delimiter {
            StringDelimiter::Size => &src_c,
            StringDelimiter::FigurativeByte(b) => {
                let dch = char::from(b);
                let stop = src_c.iter().position(|&c| c == dch).unwrap_or(src_c.len());
                src_c.get(..stop).unwrap_or(&[])
            }
            StringDelimiter::Pattern(pat_raw) => {
                let pat_c = decode_operand_auto_chars(pat_raw, mode);
                let stop = find_char_subslice(&src_c, &pat_c).unwrap_or(src_c.len());
                src_c.get(..stop).unwrap_or(&[])
            }
        };
        for &ch in eff {
            if *ptr_one_based > cap {
                overflow = StringFlowOutcome::Overflowed;
                break 'outer;
            }
            let idx = usize::try_from(*ptr_one_based - 1).unwrap_or(0);
            for slot in dst_chars.iter_mut().skip(idx).take(1) {
                *slot = ch;
            }
            *ptr_one_based += 1;
        }
    }
    write_back_unicode_chars(dst, &dst_chars, mode);
    overflow
}

/// Executes a character-indexed `STRING` over `pieces` into `dst` (`NATIONAL` or `UTF-8`).
///
/// # Arguments
///
/// * `pieces` - Staged `(raw_bytes, StagedStringDelim)` slice.
/// * `dst` - Mutable destination byte slice.
/// * `mode` - `NationalUtf16Le` or `Utf8Scalars`.
/// * `ptr_one_based` - In/out 1-based character pointer.
#[must_use]
pub fn execute_unicode_string(
    pieces: &[(Vec<u8>, StagedStringDelim)],
    dst: &mut [u8],
    mode: CharUnitMode,
    ptr_one_based: &mut i64,
) -> StringFlowOutcome {
    let borrowed: Vec<StringSourcePiece<'_>> = pieces
        .iter()
        .map(|(src_raw, delim)| StringSourcePiece {
            bytes: src_raw,
            delimiter: match delim {
                StagedStringDelim::Size => StringDelimiter::Size,
                StagedStringDelim::FigurativeByte(b) => StringDelimiter::FigurativeByte(*b),
                StagedStringDelim::Pattern(pat) => StringDelimiter::Pattern(pat),
            },
        })
        .collect();
    execute_unicode_string_borrowed(&borrowed, dst, mode, ptr_one_based)
}

/// Advances one character-indexed `UNSTRING` step over `src_chars` (`NATIONAL` or `UTF-8`),
/// storing into `into_buf`, optional `delim_in`, and returning extracted character count.
///
/// # Arguments
///
/// * `src_chars` - Decoded Unicode scalar vector of the `UNSTRING` source.
/// * `delims` - `(UnstringMatchMode, decoded_pattern_chars)` delimiter rules.
/// * `ptr_one_based` - In/out 1-based character cursor.
/// * `into_pair` - `(into_buf, into_desc)` target slot.
/// * `delim_pair` - Optional `(delim_buf, delim_desc)` delimiter output slot.
///
/// # Errors
///
/// Returns an error if `execute_move` into `into_buf` or `delim_buf` fails.
pub fn step_unicode_unstring(
    src_chars: &[char],
    delims: &[(UnstringMatchMode, Vec<char>)],
    ptr_one_based: &mut i64,
    into_pair: (&mut [u8], &MoveFieldDesc),
    delim_pair: Option<(&mut [u8], &MoveFieldDesc)>,
) -> Result<i64> {
    let (into_buf, into_desc) = into_pair;
    let start = usize::try_from((*ptr_one_based - 1).max(0)).unwrap_or(src_chars.len());
    let tail = src_chars.get(start..).unwrap_or(&[]);

    if delims.is_empty() {
        let cap = match into_desc.ty {
            HirType::National { char_len, .. } | HirType::NationalEdited { char_len, .. } => {
                usize::try_from(char_len).unwrap_or(tail.len())
            }
            _ => into_buf.len(),
        };
        let take = tail.len().min(cap);
        let chunk = tail.get(..take).unwrap_or(&[]);
        let chunk_u8 = encode_chars_to_utf8(chunk);
        execute_move(MoveSource::Utf8Literal(&chunk_u8), into_buf, into_desc)?;
        if let Some((dbuf, ddesc)) = delim_pair {
            execute_move(MoveSource::Utf8Literal(b""), dbuf, ddesc)?;
        }
        let n_i64 = i64::try_from(take).unwrap_or(0);
        *ptr_one_based += n_i64;
        return Ok(n_i64);
    }

    // Find earliest leftmost delimiter match in `tail`
    let mut best: Option<(usize, UnstringMatchMode, Vec<char>)> = None;
    for (d_mode, pat) in delims {
        if !pat.is_empty()
            && let Some(rel) = find_char_subslice(tail, pat)
            && best.as_ref().is_none_or(|(b_rel, _, _)| rel < *b_rel)
        {
            best = Some((rel, *d_mode, pat.clone()));
        }
    }

    match best {
        None => {
            let chunk_u8 = encode_chars_to_utf8(tail);
            execute_move(MoveSource::Utf8Literal(&chunk_u8), into_buf, into_desc)?;
            if let Some((dbuf, ddesc)) = delim_pair {
                execute_move(MoveSource::Utf8Literal(b""), dbuf, ddesc)?;
            }
            let count = i64::try_from(tail.len()).unwrap_or(0);
            *ptr_one_based = i64::try_from(src_chars.len()).unwrap_or(0) + 1;
            Ok(count)
        }
        Some((rel, d_mode, pat)) => {
            let chunk = tail.get(..rel).unwrap_or(&[]);
            let chunk_u8 = encode_chars_to_utf8(chunk);
            execute_move(MoveSource::Utf8Literal(&chunk_u8), into_buf, into_desc)?;
            let mut consume = pat.len();
            if d_mode == UnstringMatchMode::AllRepeated {
                while tail.get(rel + consume..rel + consume + pat.len()) == Some(pat.as_slice()) {
                    consume += pat.len();
                }
            }
            if let Some((dbuf, ddesc)) = delim_pair {
                let pat_u8 = encode_chars_to_utf8(&pat);
                execute_move(MoveSource::Utf8Literal(&pat_u8), dbuf, ddesc)?;
            }
            let count = i64::try_from(chunk.len()).unwrap_or(0);
            *ptr_one_based += i64::try_from(rel + consume).unwrap_or(0);
            Ok(count)
        }
    }
}

/// Evaluates `FUNCTION CHAR(ordinal_one_based)` under an optional 256-byte `PROGRAM COLLATING SEQUENCE`
/// rank table (`ranks[byte] = 0-based ordinal`), properly preserving `ALSO` tied ordinals.
///
/// # Arguments
///
/// * `ordinal_one_based` - 1-based ordinal position (`1..=256`).
/// * `collating_ranks` - Optional 256-byte `PROGRAM COLLATING SEQUENCE` rank table.
///
/// # Errors
///
/// Returns [`CoblangError::InvalidDomainValue`] if `ordinal_one_based` is out of range or has no matching character.
pub fn eval_collated_char(
    ordinal_one_based: i64,
    collating_ranks: Option<&[u8; 256]>,
) -> Result<u8> {
    if !(1..=256).contains(&ordinal_one_based) {
        return Err(CoblangError::InvalidDomainValue {
            domain_type: "CHAR ordinal",
            value: ordinal_one_based.to_string(),
            reason: String::from("ordinal must be in 1..=256"),
        });
    }
    let ord_zero = u8::try_from(ordinal_one_based - 1).unwrap_or(0);
    let Some(ranks) = collating_ranks else {
        return Ok(ord_zero);
    };
    ranks
        .iter()
        .position(|&r| r == ord_zero)
        .and_then(|idx| u8::try_from(idx).ok())
        .ok_or_else(|| CoblangError::InvalidDomainValue {
            domain_type: "CHAR ordinal",
            value: ordinal_one_based.to_string(),
            reason: String::from("ordinal not present in custom collating sequence"),
        })
}

/// Evaluates `FUNCTION ORD(bytes)` (`1..=256`) under an optional 256-byte `PROGRAM COLLATING SEQUENCE`
/// rank table (`ranks[byte] = 0-based ordinal`), preserving shared `ALSO` ordinals.
///
/// # Arguments
///
/// * `bytes` - Single-character argument byte slice.
/// * `collating_ranks` - Optional 256-byte `PROGRAM COLLATING SEQUENCE` rank table.
///
/// # Errors
///
/// Returns [`CoblangError::InvalidDomainValue`] if `bytes` is empty.
pub fn eval_collated_ord(bytes: &[u8], collating_ranks: Option<&[u8; 256]>) -> Result<u16> {
    let Some(&first) = bytes.first() else {
        return Err(CoblangError::InvalidDomainValue {
            domain_type: "ORD argument",
            value: String::new(),
            reason: String::from("ORD requires a non-empty character argument"),
        });
    };
    let ord_zero = collating_ranks.map_or(first, |ranks| {
        ranks.get(usize::from(first)).copied().unwrap_or(first)
    });
    Ok(u16::from(ord_zero) + 1)
}

/// Compares two single-byte alphanumeric slices under `collating_ranks`, padding shorter slices with `space_byte`.
///
/// # Arguments
///
/// * `lhs` - Left byte slice.
/// * `rhs` - Right byte slice.
/// * `collating_ranks` - Optional 256-byte `PROGRAM COLLATING SEQUENCE` rank table.
/// * `space_byte` - Space pad byte (`0x20` for ASCII, `0x40` for EBCDIC).
#[must_use]
pub fn compare_alphanumeric_with_ranks(
    lhs: &[u8],
    rhs: &[u8],
    collating_ranks: Option<&[u8; 256]>,
    space_byte: u8,
) -> Ordering {
    let len = lhs.len().max(rhs.len());
    for idx in 0..len {
        let lb = lhs.get(idx).copied().unwrap_or(space_byte);
        let rb = rhs.get(idx).copied().unwrap_or(space_byte);
        let (lw, rw) = collating_ranks.map_or((lb, rb), |ranks| {
            (
                ranks.get(usize::from(lb)).copied().unwrap_or(lb),
                ranks.get(usize::from(rb)).copied().unwrap_or(rb),
            )
        });
        if lw != rw {
            return lw.cmp(&rw);
        }
    }
    Ordering::Equal
}

/// Evaluates `FUNCTION ORD-MIN` (1-based argument index) over alphanumeric slices under `collating_ranks`.
///
/// Ties break toward the earliest argument index per ISO/IEC 1989:2023.
///
/// # Arguments
///
/// * `items` - Non-empty slice of alphanumeric argument byte slices.
/// * `collating_ranks` - Optional 256-byte `PROGRAM COLLATING SEQUENCE` rank table.
/// * `space_byte` - Space pad byte (`0x20` for ASCII, `0x40` for EBCDIC).
///
/// # Errors
///
/// Returns [`CoblangError::InvalidDomainValue`] if `items` is empty.
pub fn eval_collated_ord_min(
    items: &[&[u8]],
    collating_ranks: Option<&[u8; 256]>,
    space_byte: u8,
) -> Result<usize> {
    let Some((&first, rest)) = items.split_first() else {
        return Err(CoblangError::InvalidDomainValue {
            domain_type: "ORD-MIN arguments",
            value: String::from("0"),
            reason: String::from("ORD-MIN requires at least one argument"),
        });
    };
    let mut best_idx = 0_usize;
    let mut best_val = first;
    for (offset, &cand) in rest.iter().enumerate() {
        if compare_alphanumeric_with_ranks(cand, best_val, collating_ranks, space_byte)
            == Ordering::Less
        {
            best_idx = offset + 1;
            best_val = cand;
        }
    }
    Ok(best_idx + 1)
}

/// Evaluates `FUNCTION ORD-MAX` (1-based argument index) over alphanumeric slices under `collating_ranks`.
///
/// Ties break toward the earliest argument index per ISO/IEC 1989:2023.
///
/// # Arguments
///
/// * `items` - Non-empty slice of alphanumeric argument byte slices.
/// * `collating_ranks` - Optional 256-byte `PROGRAM COLLATING SEQUENCE` rank table.
/// * `space_byte` - Space pad byte (`0x20` for ASCII, `0x40` for EBCDIC).
///
/// # Errors
///
/// Returns [`CoblangError::InvalidDomainValue`] if `items` is empty.
pub fn eval_collated_ord_max(
    items: &[&[u8]],
    collating_ranks: Option<&[u8; 256]>,
    space_byte: u8,
) -> Result<usize> {
    let Some((&first, rest)) = items.split_first() else {
        return Err(CoblangError::InvalidDomainValue {
            domain_type: "ORD-MAX arguments",
            value: String::from("0"),
            reason: String::from("ORD-MAX requires at least one argument"),
        });
    };
    let mut best_idx = 0_usize;
    let mut best_val = first;
    for (offset, &cand) in rest.iter().enumerate() {
        if compare_alphanumeric_with_ranks(cand, best_val, collating_ranks, space_byte)
            == Ordering::Greater
        {
            best_idx = offset + 1;
            best_val = cand;
        }
    }
    Ok(best_idx + 1)
}

/// Unit tests for M10E collated `CHAR`/`ORD`/`ORD-MIN`/`ORD-MAX` and directional Unicode `INSPECT`/`UNSTRING`.
#[cfg(test)]
mod tests {
    use core::cmp::Ordering;

    use coblang_hir::HirType;
    use coblang_pic::{InspectDirection, InspectMatchKind, MoveFieldDesc, UnstringMatchMode};

    use super::{
        CharUnitMode, compare_alphanumeric_with_ranks, eval_collated_char, eval_collated_ord,
        eval_collated_ord_max, eval_collated_ord_min, execute_unicode_inspect_converting,
        execute_unicode_inspect_converting_with_direction,
        execute_unicode_inspect_tally_replace_with_direction, step_unicode_unstring,
    };
    use crate::m10_staging::{StagedInspectOperand, StagedReplaceClause, StagedTallyClause};

    /// Traps via division-by-zero if `cond` is `false`, avoiding std `assert!` macro branch expansion.
    ///
    /// # Arguments
    ///
    /// * `cond` - Condition that must hold.
    fn must(cond: bool) {
        let _ignored = 1_usize / usize::from(cond);
    }

    /// Verifies `eval_collated_char`, `eval_collated_ord`, `eval_collated_ord_min`, and `eval_collated_ord_max`.
    #[test]
    fn collated_char_ord_min_and_max_all_branches() {
        must(eval_collated_char(0, None).is_err());
        must(eval_collated_char(257, None).is_err());
        must(eval_collated_char(66, None).ok() == Some(b'A'));

        let mut ranks = [0_u8; 256];
        for (i, slot) in ranks.iter_mut().enumerate() {
            if i == usize::from(b'Z') {
                *slot = 0;
            } else if i == usize::from(b'A') {
                *slot = 1;
            } else if i == 0 {
                *slot = 2;
            } else {
                *slot = u8::try_from(i.min(254)).unwrap_or(254);
            }
        }
        must(eval_collated_char(1, Some(&ranks)).ok() == Some(b'Z'));
        must(eval_collated_char(256, Some(&ranks)).is_err());

        must(eval_collated_ord(b"", None).is_err());
        must(eval_collated_ord(b"A", None).ok() == Some(66));
        must(eval_collated_ord(b"Z", Some(&ranks)).ok() == Some(1));

        must(compare_alphanumeric_with_ranks(b"A", b"A ", None, b' ') == Ordering::Equal);
        must(compare_alphanumeric_with_ranks(b"A", b"A", Some(&ranks), b' ') == Ordering::Equal);
        must(compare_alphanumeric_with_ranks(b"AB", b"A", Some(&ranks), b' ') == Ordering::Greater);
        must(compare_alphanumeric_with_ranks(b"A", b"AB", Some(&ranks), b' ') == Ordering::Less);
        must(compare_alphanumeric_with_ranks(b"Z", b"A", Some(&ranks), b' ') == Ordering::Less);

        must(eval_collated_ord_min(&[], None, b' ').is_err());
        must(eval_collated_ord_max(&[], None, b' ').is_err());
        let items: [&[u8]; 3] = [b"A", b"Z", b"A "];
        must(eval_collated_ord_min(&items, Some(&ranks), b' ').ok() == Some(2));
        must(eval_collated_ord_min(&items, None, b' ').ok() == Some(1));
        must(eval_collated_ord_min(&[b"Z", b"A"], None, b' ').ok() == Some(2));
        must(eval_collated_ord_max(&items, None, b' ').ok() == Some(2));
        must(eval_collated_ord_max(&items, Some(&ranks), b' ').ok() == Some(1));
        must(eval_collated_ord_max(&[b"Z", b"A"], Some(&ranks), b' ').ok() == Some(2));
        must(eval_collated_ord_max(&[b"Z", b"A"], None, b' ').ok() == Some(1));
    }

    /// Verifies backward Unicode `INSPECT` `Leading`, `Trailing`, `Characters`, and short-`deltas` branches.
    #[test]
    fn unicode_inspect_backward_tally_and_replace_edges() {
        let mut buf = *b"ABABXABYAB";
        let mut deltas = [0_i64; 2];
        execute_unicode_inspect_tally_replace_with_direction(
            &mut buf,
            CharUnitMode::Utf8Scalars,
            &[
                StagedTallyClause {
                    counter_slot: 0,
                    kind: InspectMatchKind::Leading,
                    pattern: StagedInspectOperand::Bytes(b"AB".to_vec()),
                    after: None,
                    before: None,
                },
                StagedTallyClause {
                    counter_slot: 1,
                    kind: InspectMatchKind::Trailing,
                    pattern: StagedInspectOperand::Bytes(b"AB".to_vec()),
                    after: None,
                    before: None,
                },
                StagedTallyClause {
                    counter_slot: 1,
                    kind: InspectMatchKind::Trailing,
                    pattern: StagedInspectOperand::FigurativeAll(Vec::new()),
                    after: Some(StagedInspectOperand::Bytes(b"NOPE".to_vec())),
                    before: None,
                },
                StagedTallyClause {
                    counter_slot: 5,
                    kind: InspectMatchKind::Characters,
                    pattern: StagedInspectOperand::FigurativeAll(Vec::new()),
                    after: Some(StagedInspectOperand::Bytes(b"Y".to_vec())),
                    before: Some(StagedInspectOperand::Bytes(b"X".to_vec())),
                },
            ],
            &[
                StagedReplaceClause {
                    kind: InspectMatchKind::Leading,
                    pattern: StagedInspectOperand::Bytes(b"AB".to_vec()),
                    by: StagedInspectOperand::FigurativeAll(b"!".to_vec()),
                    after: Some(StagedInspectOperand::Bytes(b"Y".to_vec())),
                    before: Some(StagedInspectOperand::Bytes(b"X".to_vec())),
                },
                StagedReplaceClause {
                    kind: InspectMatchKind::Characters,
                    pattern: StagedInspectOperand::Bytes(b"Q".to_vec()),
                    by: StagedInspectOperand::Bytes(b"?".to_vec()),
                    after: Some(StagedInspectOperand::Bytes(b"Y".to_vec())),
                    before: Some(StagedInspectOperand::Bytes(b"B".to_vec())),
                },
            ],
            &mut deltas,
            InspectDirection::Backward,
        );
        must(deltas == [1, 2]);
        must(&buf == b"ABABX!!YAB");
    }

    /// Verifies backward `Leading` reaching `pos < ws + plen`, consumed truncation, and `pos < np`.
    #[test]
    fn unicode_inspect_backward_leading_overlap_edges() {
        let mut lead_all = *b"ABAB";
        let mut d_la = [0_i64; 1];
        execute_unicode_inspect_tally_replace_with_direction(
            &mut lead_all,
            CharUnitMode::Utf8Scalars,
            &[StagedTallyClause {
                counter_slot: 0,
                kind: InspectMatchKind::Leading,
                pattern: StagedInspectOperand::Bytes(b"AB".to_vec()),
                after: None,
                before: None,
            }],
            &[StagedReplaceClause {
                kind: InspectMatchKind::Trailing,
                pattern: StagedInspectOperand::Bytes(Vec::new()),
                by: StagedInspectOperand::Bytes(b"Z".to_vec()),
                after: None,
                before: None,
            }],
            &mut d_la,
            InspectDirection::Backward,
        );
        must(d_la == [2]);

        let mut lead_stop = *b"XXAB";
        let mut deltas_stop = [0_i64; 1];
        execute_unicode_inspect_tally_replace_with_direction(
            &mut lead_stop,
            CharUnitMode::Utf8Scalars,
            &[StagedTallyClause {
                counter_slot: 0,
                kind: InspectMatchKind::Leading,
                pattern: StagedInspectOperand::Bytes(b"AB".to_vec()),
                after: None,
                before: None,
            }],
            &[],
            &mut deltas_stop,
            InspectDirection::Backward,
        );
        must(deltas_stop == [1]);

        let mut skip_np = *b"XYZAB";
        let mut d_np = [0_i64; 2];
        execute_unicode_inspect_tally_replace_with_direction(
            &mut skip_np,
            CharUnitMode::Utf8Scalars,
            &[
                StagedTallyClause {
                    counter_slot: 0,
                    kind: InspectMatchKind::All,
                    pattern: StagedInspectOperand::Bytes(b"AB".to_vec()),
                    after: None,
                    before: None,
                },
                StagedTallyClause {
                    counter_slot: 1,
                    kind: InspectMatchKind::Leading,
                    pattern: StagedInspectOperand::Bytes(b"AB".to_vec()),
                    after: None,
                    before: None,
                },
            ],
            &[],
            &mut d_np,
            InspectDirection::Backward,
        );
        must(d_np == [1, 0]);

        let mut trunc_eff = *b"XYZAB";
        let mut d_tr = [0_i64; 2];
        execute_unicode_inspect_tally_replace_with_direction(
            &mut trunc_eff,
            CharUnitMode::Utf8Scalars,
            &[
                StagedTallyClause {
                    counter_slot: 0,
                    kind: InspectMatchKind::All,
                    pattern: StagedInspectOperand::Bytes(b"B".to_vec()),
                    after: None,
                    before: None,
                },
                StagedTallyClause {
                    counter_slot: 1,
                    kind: InspectMatchKind::Leading,
                    pattern: StagedInspectOperand::Bytes(b"AB".to_vec()),
                    after: None,
                    before: None,
                },
            ],
            &[],
            &mut d_tr,
            InspectDirection::Backward,
        );
        must(d_tr == [1, 0]);
    }

    /// Verifies forward `Trailing`, `First`, `Leading` `pos > np`, and inverted window bounds.
    #[test]
    fn unicode_inspect_forward_trailing_edges() {
        let u8_desc = MoveFieldDesc::standard_gnu(HirType::Utf8 { byte_len: 8 });
        must(CharUnitMode::from_desc(Some(&u8_desc)) == CharUnitMode::Utf8Scalars);

        let mut fwd = *b"ABABA";
        let mut df = [0_i64; 1];
        execute_unicode_inspect_tally_replace_with_direction(
            &mut fwd,
            CharUnitMode::Utf8Scalars,
            &[
                StagedTallyClause {
                    counter_slot: 0,
                    kind: InspectMatchKind::First,
                    pattern: StagedInspectOperand::Bytes(Vec::new()),
                    after: None,
                    before: None,
                },
                StagedTallyClause {
                    counter_slot: 0,
                    kind: InspectMatchKind::First,
                    pattern: StagedInspectOperand::Bytes(b"ZZ".to_vec()),
                    after: Some(StagedInspectOperand::Bytes(b"B".to_vec())),
                    before: Some(StagedInspectOperand::Bytes(b"A".to_vec())),
                },
                StagedTallyClause {
                    counter_slot: 0,
                    kind: InspectMatchKind::Trailing,
                    pattern: StagedInspectOperand::FigurativeAll(Vec::new()),
                    after: None,
                    before: None,
                },
                StagedTallyClause {
                    counter_slot: 5,
                    kind: InspectMatchKind::Trailing,
                    pattern: StagedInspectOperand::Bytes(b"A".to_vec()),
                    after: None,
                    before: None,
                },
                StagedTallyClause {
                    counter_slot: 5,
                    kind: InspectMatchKind::All,
                    pattern: StagedInspectOperand::Bytes(b"AB".to_vec()),
                    after: None,
                    before: None,
                },
                StagedTallyClause {
                    counter_slot: 0,
                    kind: InspectMatchKind::Leading,
                    pattern: StagedInspectOperand::Bytes(b"AB".to_vec()),
                    after: None,
                    before: None,
                },
            ],
            &[
                StagedReplaceClause {
                    kind: InspectMatchKind::Trailing,
                    pattern: StagedInspectOperand::FigurativeAll(Vec::new()),
                    by: StagedInspectOperand::Bytes(b"Z".to_vec()),
                    after: None,
                    before: None,
                },
                StagedReplaceClause {
                    kind: InspectMatchKind::Trailing,
                    pattern: StagedInspectOperand::Bytes(b"YZWQR".to_vec()),
                    by: StagedInspectOperand::Bytes(b"!!!!!".to_vec()),
                    after: None,
                    before: Some(StagedInspectOperand::Bytes(b"B".to_vec())),
                },
                StagedReplaceClause {
                    kind: InspectMatchKind::Trailing,
                    pattern: StagedInspectOperand::Bytes(b"BA".to_vec()),
                    by: StagedInspectOperand::Bytes(b"xy".to_vec()),
                    after: None,
                    before: None,
                },
            ],
            &mut df,
            InspectDirection::Forward,
        );
        must(&fwd == b"Axyxy");

        let mut short_first = *b"X";
        let mut d_sf = [0_i64; 1];
        execute_unicode_inspect_tally_replace_with_direction(
            &mut short_first,
            CharUnitMode::Utf8Scalars,
            &[StagedTallyClause {
                counter_slot: 0,
                kind: InspectMatchKind::First,
                pattern: StagedInspectOperand::Bytes(b"AB".to_vec()),
                after: None,
                before: None,
            }],
            &[],
            &mut d_sf,
            InspectDirection::Forward,
        );
        must(d_sf == [0]);
    }

    /// Verifies `CONVERTING` (`UTF-8` & `NationalUtf16Le`), backward/forward `Trailing` overlap, and `UTF-8` `UNSTRING`.
    #[test]
    fn unicode_inspect_converting_and_unstring_edges() {
        let mut fwd_cons = *b"XBA";
        let mut dc = [0_i64; 1];
        execute_unicode_inspect_tally_replace_with_direction(
            &mut fwd_cons,
            CharUnitMode::Utf8Scalars,
            &[],
            &[
                StagedReplaceClause {
                    kind: InspectMatchKind::All,
                    pattern: StagedInspectOperand::Bytes(b"B".to_vec()),
                    by: StagedInspectOperand::Bytes(b"!".to_vec()),
                    after: None,
                    before: None,
                },
                StagedReplaceClause {
                    kind: InspectMatchKind::Trailing,
                    pattern: StagedInspectOperand::Bytes(b"BA".to_vec()),
                    by: StagedInspectOperand::Bytes(b"??".to_vec()),
                    after: None,
                    before: None,
                },
            ],
            &mut dc,
            InspectDirection::Forward,
        );
        must(&fwd_cons == b"X!A");

        let mut bwd_trail = *b"ABABC";
        let mut db = [0_i64; 2];
        execute_unicode_inspect_tally_replace_with_direction(
            &mut bwd_trail,
            CharUnitMode::Utf8Scalars,
            &[
                StagedTallyClause {
                    counter_slot: 0,
                    kind: InspectMatchKind::All,
                    pattern: StagedInspectOperand::Bytes(b"BC".to_vec()),
                    after: None,
                    before: None,
                },
                StagedTallyClause {
                    counter_slot: 1,
                    kind: InspectMatchKind::Trailing,
                    pattern: StagedInspectOperand::Bytes(b"AB".to_vec()),
                    after: None,
                    before: None,
                },
                StagedTallyClause {
                    counter_slot: 1,
                    kind: InspectMatchKind::Leading,
                    pattern: StagedInspectOperand::Bytes(b"LONGPATTERN".to_vec()),
                    after: None,
                    before: Some(StagedInspectOperand::Bytes(Vec::new())),
                },
                StagedTallyClause {
                    counter_slot: 1,
                    kind: InspectMatchKind::All,
                    pattern: StagedInspectOperand::Bytes(b"A".to_vec()),
                    after: Some(StagedInspectOperand::Bytes(b"TOOLONGPATTERN".to_vec())),
                    before: None,
                },
                StagedTallyClause {
                    counter_slot: 1,
                    kind: InspectMatchKind::All,
                    pattern: StagedInspectOperand::Bytes(b"A".to_vec()),
                    after: None,
                    before: Some(StagedInspectOperand::Bytes(b"Z".to_vec())),
                },
            ],
            &[],
            &mut db,
            InspectDirection::Backward,
        );
        must(db == [1, 2]);

        let mut fwd = *b"Axyxy";
        execute_unicode_inspect_converting(
            &mut fwd,
            CharUnitMode::Utf8Scalars,
            &StagedInspectOperand::Bytes(b"Ax".to_vec()),
            &StagedInspectOperand::Bytes(b"a".to_vec()),
            (None, None),
        );
        must(&fwd == b"axyxy");

        let mut nat = [b'A', 0, b'B', 0];
        execute_unicode_inspect_converting_with_direction(
            &mut nat,
            CharUnitMode::NationalUtf16Le,
            &StagedInspectOperand::Bytes(vec![b'A', 0]),
            &StagedInspectOperand::Bytes(vec![b'Z', 0]),
            (None, None),
            InspectDirection::Backward,
        );
        must(nat == [b'Z', 0, b'B', 0]);
    }

    /// Verifies `UTF-8` `step_unicode_unstring` success and destination/delimiter move-error propagation.
    #[test]
    fn unicode_unstring_step_and_error_edges() {
        let mut into1 = [0_u8; 2];
        let mut d_out1 = [0_u8; 1];
        let u2_desc = MoveFieldDesc::standard_gnu(HirType::Utf8 { byte_len: 2 });
        let u1_desc = MoveFieldDesc::standard_gnu(HirType::Utf8 { byte_len: 1 });
        let ptr_desc = MoveFieldDesc::standard_gnu(HirType::BinaryInt {
            byte_width: 0,
            digits: coblang_common::DigitCount::ONE,
            scale: coblang_common::ScaleFactor::ZERO,
            sign: coblang_hir::Signedness::Unsigned,
            endian: coblang_hir::BinaryEndianness::Native,
            trunc: coblang_hir::TruncationPolicy::FullBinaryRange,
        });
        let mut ptr1 = 1_i64;
        let c1 = step_unicode_unstring(
            &['A', 'B', ',', 'C', 'D'],
            &[(UnstringMatchMode::Single, vec![','])],
            &mut ptr1,
            (&mut into1, &u2_desc),
            Some((&mut d_out1, &u1_desc)),
        );
        must(c1.ok() == Some(2));
        must(&into1 == b"AB");
        must(&d_out1 == b",");

        let mut short1 = [0_u8; 1];
        let mut dshort1 = [0_u8; 1];
        let mut p = 1_i64;
        must(step_unicode_unstring(&['A'], &[], &mut p, (&mut short1, &ptr_desc), None).is_err());
        let mut p2 = 1_i64;
        must(
            step_unicode_unstring(
                &['A'],
                &[],
                &mut p2,
                (&mut into1, &u2_desc),
                Some((&mut dshort1, &ptr_desc)),
            )
            .is_err(),
        );
        let mut p3 = 1_i64;
        must(
            step_unicode_unstring(
                &['A'],
                &[(UnstringMatchMode::Single, vec![','])],
                &mut p3,
                (&mut short1, &ptr_desc),
                None,
            )
            .is_err(),
        );
        let mut p4 = 1_i64;
        must(
            step_unicode_unstring(
                &['A'],
                &[(UnstringMatchMode::Single, vec![','])],
                &mut p4,
                (&mut into1, &u2_desc),
                Some((&mut dshort1, &ptr_desc)),
            )
            .is_err(),
        );
        let mut p5 = 1_i64;
        must(
            step_unicode_unstring(
                &['A', ','],
                &[(UnstringMatchMode::Single, vec![','])],
                &mut p5,
                (&mut short1, &ptr_desc),
                None,
            )
            .is_err(),
        );
        let mut p6 = 1_i64;
        must(
            step_unicode_unstring(
                &['A', ','],
                &[(UnstringMatchMode::Single, vec![','])],
                &mut p6,
                (&mut into1, &u2_desc),
                Some((&mut dshort1, &ptr_desc)),
            )
            .is_err(),
        );
    }
}
