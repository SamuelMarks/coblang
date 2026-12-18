//! Safe runtime staging state for multi-clause `STRING`, `UNSTRING`, and `INSPECT` statements (`Milestone M10`).

use coblang_common::Result;
use coblang_pic::{
    InspectConvertSpec, InspectDirection, InspectOperand, InspectReplaceClause, InspectTallyClause,
    InspectWindowSpec, MoveFieldDesc, StringDelimiter, StringSourcePiece, UnstringDelimSpec,
    UnstringIntoSlot, execute_inspect_converting_with_direction,
    execute_inspect_replacing_with_direction, execute_inspect_tallying_with_direction,
    execute_string, execute_unstring, normalize_display_operand_bytes,
    normalize_display_operand_in_place, scan_next_unstring_token,
};
pub use coblang_pic::{InspectMatchKind, StringFlowOutcome, UnstringMatchMode};

use crate::desc_codec::{
    decode_field_spec, is_ascii_alpha_or_group_spec, is_ascii_left_alphanumeric_spec,
    is_ascii_unsigned_int_zoned_spec,
};

/// Stack-allocated descriptor capacity for `STRING` source pieces before falling back to heap `Vec`.
const STACK_STRING_PIECE_CAP: usize = 16;

/// Stack-allocated descriptor capacity for `UNSTRING` delimiters before falling back to heap `Vec`.
const STACK_UNSTRING_DELIM_CAP: usize = 16;

/// Copyable arena-backed delimiter descriptor for zero-allocation `STRING` staging.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CompactStringDelim {
    /// `DELIMITED BY SIZE` (`0`).
    Size,
    /// `DELIMITED BY <pattern>` slice inside `string_arena[start..start + len]` (`1`).
    ArenaPattern {
        /// Byte offset inside `string_arena`.
        start: usize,
        /// Byte length of the normalized pattern.
        len: usize,
    },
    /// `DELIMITED BY <figurative-byte>` (`2`).
    FigurativeByte(u8),
}

/// Owned delimiter specification for a staged `STRING` source piece.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StagedStringDelim {
    /// `DELIMITED BY SIZE` (`0`).
    Size,
    /// `DELIMITED BY <pattern>` (`1`).
    Pattern(Vec<u8>),
    /// `DELIMITED BY <figurative-byte>` (`2`).
    FigurativeByte(u8),
}

impl StagedStringDelim {
    /// Decodes `(delim_kind, raw_bytes, optional_spec)` into [`StagedStringDelim`].
    ///
    /// # Arguments
    ///
    /// * `delim_kind` - `0` `Size`, `1` `Pattern`, `2` `FigurativeByte`.
    /// * `raw` - Raw pattern bytes.
    /// * `spec_opt` - Optional serialized field spec.
    ///
    /// # Errors
    ///
    /// Returns an error if `spec_opt` is non-empty and malformed.
    pub fn from_raw(delim_kind: i32, raw: &[u8], spec_opt: Option<&[u8]>) -> Result<Self> {
        match delim_kind {
            1 => Ok(Self::Pattern(normalize_with_spec(raw, spec_opt)?)),
            2 => Ok(Self::FigurativeByte(raw.first().copied().unwrap_or(b' '))),
            _ => Ok(Self::Size),
        }
    }
}

/// Owned operand for staged `INSPECT` clauses (`Bytes`, `FigurativeByte`, or `FigurativeAll`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StagedInspectOperand {
    /// Explicit character bytes (`0`).
    Bytes(Vec<u8>),
    /// Single-byte figurative constant (`1`).
    FigurativeByte(u8),
    /// Multi-byte `ALL literal` figurative constant (`2`).
    FigurativeAll(Vec<u8>),
}

impl Default for StagedInspectOperand {
    /// Returns an empty [`StagedInspectOperand::Bytes`] operand.
    fn default() -> Self {
        Self::Bytes(Vec::new())
    }
}

impl StagedInspectOperand {
    /// Borrows `self` as an [`InspectOperand`].
    #[must_use]
    pub fn as_ref(&self) -> InspectOperand<'_> {
        match self {
            Self::Bytes(v) => InspectOperand::Bytes(v),
            Self::FigurativeByte(b) => InspectOperand::FigurativeByte(*b),
            Self::FigurativeAll(pat) => InspectOperand::FigurativeAll(pat),
        }
    }

    /// Constructs a [`StagedInspectOperand`] from ABI `(kind, raw_bytes, optional_spec)`.
    ///
    /// # Arguments
    ///
    /// * `kind` - `1` for `FigurativeByte`, `2` for `FigurativeAll`, else `Bytes`.
    /// * `raw` - Raw operand byte slice.
    /// * `spec_opt` - Optional serialized [`crate::desc_codec::RuntimeFieldSpec`] for zoned sign stripping.
    ///
    /// # Errors
    ///
    /// Returns an error if `spec_opt` is non-empty and malformed.
    pub fn from_raw(kind: i32, raw: &[u8], spec_opt: Option<&[u8]>) -> Result<Self> {
        match kind {
            1 => Ok(Self::FigurativeByte(raw.first().copied().unwrap_or(b' '))),
            2 => Ok(Self::FigurativeAll(raw.to_vec())),
            _ => Ok(Self::Bytes(normalize_with_spec(raw, spec_opt)?)),
        }
    }
}

/// Owned `TALLYING` clause staged in [`M10StringInspectStaging`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedTallyClause {
    /// Index into `tally_deltas`.
    pub counter_slot: usize,
    /// Clause match mode.
    pub kind: InspectMatchKind,
    /// Pattern operand.
    pub pattern: StagedInspectOperand,
    /// Optional `AFTER INITIAL` operand.
    pub after: Option<StagedInspectOperand>,
    /// Optional `BEFORE INITIAL` operand.
    pub before: Option<StagedInspectOperand>,
}

/// Owned `REPLACING` clause staged in [`M10StringInspectStaging`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedReplaceClause {
    /// Clause match mode.
    pub kind: InspectMatchKind,
    /// Pattern operand.
    pub pattern: StagedInspectOperand,
    /// Replacement (`BY`) operand.
    pub by: StagedInspectOperand,
    /// Optional `AFTER INITIAL` operand.
    pub after: Option<StagedInspectOperand>,
    /// Optional `BEFORE INITIAL` operand.
    pub before: Option<StagedInspectOperand>,
}

/// Decodes an ABI integer match-mode code into [`InspectMatchKind`].
///
/// # Arguments
///
/// * `code` - `0` `Characters`, `1` `All`, `2` `Leading`, `3` `First`, `4` `Trailing`.
#[must_use]
pub const fn decode_inspect_match_kind(code: i32) -> InspectMatchKind {
    match code {
        1 => InspectMatchKind::All,
        2 => InspectMatchKind::Leading,
        3 => InspectMatchKind::First,
        4 => InspectMatchKind::Trailing,
        _ => InspectMatchKind::Characters,
    }
}

/// Encodes [`InspectMatchKind`] into its ABI integer code.
///
/// # Arguments
///
/// * `kind` - [`InspectMatchKind`] variant.
#[must_use]
pub const fn encode_inspect_match_kind(kind: InspectMatchKind) -> i32 {
    match kind {
        InspectMatchKind::Characters => 0,
        InspectMatchKind::All => 1,
        InspectMatchKind::Leading => 2,
        InspectMatchKind::First => 3,
        InspectMatchKind::Trailing => 4,
    }
}

/// Normalizes `raw` bytes using optional serialized [`crate::desc_codec::RuntimeFieldSpec`] `spec_opt`.
///
/// # Arguments
///
/// * `raw` - Raw field or literal bytes.
/// * `spec_opt` - Optional serialized field spec (`None` or empty for plain literals).
///
/// # Errors
///
/// Returns an error if `spec_opt` is non-empty and malformed.
pub fn normalize_with_spec(raw: &[u8], spec_opt: Option<&[u8]>) -> Result<Vec<u8>> {
    match spec_opt.filter(|s| !s.is_empty()) {
        None => Ok(raw.to_vec()),
        Some(sb) => {
            let spec = decode_field_spec(sb)?;
            Ok(normalize_display_operand_bytes(raw, Some(&spec.desc)))
        }
    }
}

/// Decodes an optional serialized [`MoveFieldDesc`] (`None` when `spec_opt` is `None` or empty).
///
/// # Arguments
///
/// * `spec_opt` - Optional serialized [`crate::desc_codec::RuntimeFieldSpec`].
///
/// # Errors
///
/// Returns an error if `spec_opt` is non-empty and malformed.
pub fn decode_optional_move_desc(spec_opt: Option<&[u8]>) -> Result<Option<MoveFieldDesc>> {
    match spec_opt.filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(sb) => Ok(Some(decode_field_spec(sb)?.desc)),
    }
}

/// Window boundary selector for [`M10StringInspectStaging::inspect_set_window`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InspectWindowEdge {
    /// `AFTER INITIAL` bound.
    After,
    /// `BEFORE INITIAL` bound.
    Before,
}

/// Operand register selector for [`M10StringInspectStaging::inspect_set_operand`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InspectRegSlot {
    /// Primary pattern / `FROM` operand register.
    PatternOrFrom,
    /// Replacement `BY` / `TO` operand register.
    ByOrTo,
}

/// Appends `raw` to `arena`, stripping any embedded overpunch sign in-place when `spec_opt`
/// is a non-alphanumeric zoned decimal descriptor, and returns `(start, len)`.
///
/// # Arguments
///
/// * `arena` - Reusable byte arena receiving normalized bytes.
/// * `raw` - Raw operand bytes.
/// * `spec_opt` - Optional serialized [`crate::desc_codec::RuntimeFieldSpec`].
///
/// # Errors
///
/// Returns `Err(usize))` when validation, decoding, or execution fails.
fn append_normalized_to_arena(
    arena: &mut Vec<u8>,
    raw: &[u8],
    spec_opt: Option<&[u8]>,
) -> Result<(usize, usize)> {
    let start = arena.len();
    arena.extend_from_slice(raw);
    let len = raw.len();
    if let Some(sb) = spec_opt.filter(|s| !s.is_empty())
        && !is_ascii_alpha_or_group_spec(sb)
        && is_ascii_unsigned_int_zoned_spec(sb).is_none()
    {
        let spec = decode_field_spec(sb)?;
        normalize_display_operand_in_place(
            arena.get_mut(start..start + len).unwrap_or(&mut []),
            Some(&spec.desc),
        );
    }
    Ok((start, len))
}

/// Borrows a stack-allocated `[UnstringDelimSpec<'_>; 16]` slice when `spans.len() <= 16`,
/// populating `heap_fallback` only when `spans.len() > 16`.
///
/// # Arguments
///
/// * `arena` - Contiguous byte arena backing pattern spans.
/// * `spans` - Ordered `(mode, start, len)` delimiter span descriptors.
/// * `stack_buf` - Caller-owned stack array for `<= 16` delimiters.
/// * `heap_fallback` - Caller-owned `Vec` populated only when `spans.len() > 16`.
fn materialize_borrowed_unstring_delims<'a, 's>(
    arena: &'a [u8],
    spans: &[(UnstringMatchMode, usize, usize)],
    stack_buf: &'s mut [UnstringDelimSpec<'a>; STACK_UNSTRING_DELIM_CAP],
    heap_fallback: &'s mut Vec<UnstringDelimSpec<'a>>,
) -> &'s [UnstringDelimSpec<'a>] {
    let make_spec = |&(mode, start, len): &(UnstringMatchMode, usize, usize)| UnstringDelimSpec {
        mode,
        pattern: arena.get(start..start + len).unwrap_or(&[]),
    };
    if spans.len() <= STACK_UNSTRING_DELIM_CAP {
        for (dst_slot, span) in stack_buf.iter_mut().zip(spans.iter()) {
            *dst_slot = make_spec(span);
        }
        stack_buf.get(..spans.len()).unwrap_or(&[])
    } else {
        heap_fallback.extend(spans.iter().map(make_spec));
        heap_fallback.as_slice()
    }
}

/// Copies `src` left-justified into `dst` and pads any remaining trailing bytes with ASCII `' '`.
///
/// # Arguments
///
/// * `dst` - Destination ASCII `Alphanumeric` / `Group` byte buffer.
/// * `src` - Source substring bytes.
fn copy_ascii_left_padded(dst: &mut [u8], src: &[u8]) {
    let copy_n = dst.len().min(src.len());
    dst.get_mut(..copy_n)
        .unwrap_or(&mut [])
        .copy_from_slice(src.get(..copy_n).unwrap_or(&[]));
    dst.get_mut(copy_n..).unwrap_or(&mut []).fill(b' ');
}

/// Executes one zero-allocation `UNSTRING` receiving step when `INTO` (and optional `DELIMITER IN`)
/// are plain left-justified ASCII `Alphanumeric` / `Group` fields.
///
/// # Arguments
///
/// * `src` - Normalized single-byte source buffer.
/// * `delims` - Borrowed delimiter slice.
/// * `ptr_one_based` - In/out 1-based cursor (`1 <= *ptr_one_based <= src.len()`).
/// * `into_buf` - Receiving `INTO` byte buffer.
/// * `delim_buf_opt` - Optional receiving `DELIMITER IN` byte buffer.
fn step_ascii_left_unstring_slot(
    src: &[u8],
    delims: &[UnstringDelimSpec<'_>],
    ptr_one_based: &mut i64,
    into_buf: &mut [u8],
    delim_buf_opt: Option<&mut [u8]>,
) -> i64 {
    let pos = usize::try_from(*ptr_one_based - 1).unwrap_or(0);
    let (token, matched_delim, next_pos) = if delims.is_empty() {
        let recv_cap = into_buf.len().max(1);
        let end = pos.saturating_add(recv_cap).min(src.len());
        (src.get(pos..end).unwrap_or(&[]), &[][..], end)
    } else {
        scan_next_unstring_token(src, pos, delims)
    };
    copy_ascii_left_padded(into_buf, token);
    if let Some(dbuf) = delim_buf_opt {
        copy_ascii_left_padded(dbuf, matched_delim);
    }
    *ptr_one_based = i64::try_from(next_pos).unwrap_or(0).saturating_add(1);
    i64::try_from(token.len()).unwrap_or(0)
}

/// Per-run-unit staging buffers for `STRING`, `UNSTRING`, and `INSPECT`.
#[derive(Debug)]
pub struct M10StringInspectStaging {
    /// Reusable flat byte arena holding normalized `STRING` source pieces and delimiter patterns.
    string_arena: Vec<u8>,
    /// Active delimiter applied to subsequent `string_push_src` calls.
    active_str_delim: CompactStringDelim,
    /// Staged `(start, len, delimiter)` spans inside `string_arena` for the active `STRING`.
    string_piece_spans: Vec<(usize, usize, CompactStringDelim)>,
    /// Final 1-based `POINTER` produced by the most recent `STRING` or `UNSTRING`.
    last_pointer_one_based: i64,
    /// Normalized source snapshot for the active `UNSTRING` statement (capacity reused across calls).
    unstring_src: Vec<u8>,
    /// Reusable flat byte arena holding normalized `UNSTRING` delimiter patterns.
    unstring_arena: Vec<u8>,
    /// Active [`crate::m17_unicode_ops::CharUnitMode`] of `unstring_src`.
    unstring_mode: crate::m17_unicode_ops::CharUnitMode,
    /// Decoded Unicode scalar vector when `unstring_mode != SingleByte`.
    unstring_chars: Vec<char>,
    /// Staged `(mode, start, len)` delimiter spans inside `unstring_arena`.
    unstring_delim_spans: Vec<(UnstringMatchMode, usize, usize)>,
    /// Optional destination field spec staged for `STRING ... INTO` when target is `NATIONAL`/`UTF-8`.
    pending_str_dst_mode: crate::m17_unicode_ops::CharUnitMode,
    /// Fast flag set when `pending_delim_in_spec` is a plain left-justified ASCII `Alphanumeric` / `Group`.
    pending_delim_in_ascii_left: bool,
    /// Serialized field spec staged for the next `UNSTRING` `DELIMITER IN` target when non-ASCII-left.
    pending_delim_in_spec: Vec<u8>,
    /// Current 1-based cursor inside `unstring_src`.
    unstring_ptr_one_based: i64,
    /// Whether `unstring_begin` detected an initial out-of-range `POINTER`.
    unstring_initial_overflow: bool,
    /// Accumulated count of `INTO` targets acted upon in the active `UNSTRING`.
    unstring_tally_delta: i64,
    /// Staged pattern / `FROM` operand for `INSPECT`.
    insp_pat_reg: StagedInspectOperand,
    /// Staged `BY` / `TO` operand for `INSPECT`.
    insp_by_reg: StagedInspectOperand,
    /// Staged `AFTER INITIAL` bound for `INSPECT`.
    insp_after_reg: Option<StagedInspectOperand>,
    /// Staged `BEFORE INITIAL` bound for `INSPECT`.
    insp_before_reg: Option<StagedInspectOperand>,
    /// Staged `TALLYING` clauses for the active `INSPECT` statement.
    inspect_tallies: Vec<StagedTallyClause>,
    /// Staged `REPLACING` clauses for the active `INSPECT` statement.
    inspect_replaces: Vec<StagedReplaceClause>,
    /// Computed counter deltas from the most recent `inspect_exec`.
    inspect_deltas: Vec<i64>,
    /// Active scan direction (`Forward` vs `Backward`) for the current `INSPECT` statement.
    insp_direction: InspectDirection,
}

impl Default for M10StringInspectStaging {
    /// Returns an empty [`M10StringInspectStaging`].
    fn default() -> Self {
        Self::new()
    }
}

impl M10StringInspectStaging {
    /// Creates an empty [`M10StringInspectStaging`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            string_arena: Vec::new(),
            active_str_delim: CompactStringDelim::Size,
            string_piece_spans: Vec::new(),
            last_pointer_one_based: 1,
            unstring_src: Vec::new(),
            unstring_arena: Vec::new(),
            unstring_mode: crate::m17_unicode_ops::CharUnitMode::SingleByte,
            unstring_chars: Vec::new(),
            unstring_delim_spans: Vec::new(),
            pending_str_dst_mode: crate::m17_unicode_ops::CharUnitMode::SingleByte,
            pending_delim_in_ascii_left: false,
            pending_delim_in_spec: Vec::new(),
            unstring_ptr_one_based: 1,
            unstring_initial_overflow: false,
            unstring_tally_delta: 0,
            insp_pat_reg: StagedInspectOperand::Bytes(Vec::new()),
            insp_by_reg: StagedInspectOperand::Bytes(Vec::new()),
            insp_after_reg: None,
            insp_before_reg: None,
            inspect_tallies: Vec::new(),
            inspect_replaces: Vec::new(),
            inspect_deltas: Vec::new(),
            insp_direction: InspectDirection::Forward,
        }
    }

    /// Clears all staged M10 buffers while retaining arena capacities.
    pub fn clear(&mut self) {
        self.string_arena.clear();
        self.active_str_delim = CompactStringDelim::Size;
        self.string_piece_spans.clear();
        self.last_pointer_one_based = 1;
        self.unstring_src.clear();
        self.unstring_arena.clear();
        self.unstring_mode = crate::m17_unicode_ops::CharUnitMode::SingleByte;
        self.unstring_chars.clear();
        self.unstring_delim_spans.clear();
        self.pending_str_dst_mode = crate::m17_unicode_ops::CharUnitMode::SingleByte;
        self.pending_delim_in_ascii_left = false;
        self.pending_delim_in_spec.clear();
        self.unstring_ptr_one_based = 1;
        self.unstring_initial_overflow = false;
        self.unstring_tally_delta = 0;
        self.insp_after_reg = None;
        self.insp_before_reg = None;
        self.insp_direction = InspectDirection::Forward;
        self.inspect_tallies.clear();
        self.inspect_replaces.clear();
        self.inspect_deltas.clear();
    }

    /// Returns the final 1-based `POINTER` value produced by the last `STRING` or `UNSTRING`.
    #[must_use]
    pub const fn last_pointer(&self) -> i64 {
        self.last_pointer_one_based
    }

    /// Returns the `TALLYING` increment produced by the last `UNSTRING`.
    #[must_use]
    pub const fn last_unstring_tally_delta(&self) -> i64 {
        self.unstring_tally_delta
    }

    /// Resets `STRING` piece staging before a new `STRING` statement.
    pub fn string_begin(&mut self) {
        self.string_arena.clear();
        self.active_str_delim = CompactStringDelim::Size;
        self.pending_str_dst_mode = crate::m17_unicode_ops::CharUnitMode::SingleByte;
        self.string_piece_spans.clear();
    }

    /// Configures the `INTO` destination field descriptor for `STRING` (selecting character-indexed
    /// UTF-16LE or UTF-8 mode when `dst_spec` is `NATIONAL` or `UTF-8`).
    ///
    /// # Arguments
    ///
    /// * `dst_spec` - Optional serialized [`crate::desc_codec::RuntimeFieldSpec`] of `INTO`.
    ///
    /// # Errors
    ///
    /// Returns an error if `dst_spec` is non-empty and malformed.
    pub fn string_set_dst_spec(&mut self, dst_spec: Option<&[u8]>) -> Result<()> {
        if let Some(sb) = dst_spec.filter(|s| !s.is_empty())
            && !is_ascii_alpha_or_group_spec(sb)
        {
            let spec = decode_field_spec(sb)?;
            self.pending_str_dst_mode =
                crate::m17_unicode_ops::CharUnitMode::from_desc(Some(&spec.desc));
        } else {
            self.pending_str_dst_mode = crate::m17_unicode_ops::CharUnitMode::SingleByte;
        }
        Ok(())
    }

    /// Sets the active [`StagedStringDelim`] applied to subsequent [`Self::string_push_src`] calls.
    ///
    /// # Arguments
    ///
    /// * `delim` - Active delimiter specification.
    pub fn string_set_delim(&mut self, delim: StagedStringDelim) {
        self.active_str_delim = match delim {
            StagedStringDelim::Size => CompactStringDelim::Size,
            StagedStringDelim::FigurativeByte(ch) => CompactStringDelim::FigurativeByte(ch),
            StagedStringDelim::Pattern(pat) => {
                let start = self.string_arena.len();
                let len = pat.len();
                self.string_arena.extend_from_slice(&pat);
                CompactStringDelim::ArenaPattern { start, len }
            }
        };
    }

    /// Stages the active `STRING` delimiter directly into `string_arena` without heap allocation.
    ///
    /// # Arguments
    ///
    /// * `delim_kind` - `0` `Size`, `1` `Pattern`, `2` `FigurativeByte`.
    /// * `raw` - Raw pattern bytes.
    /// * `spec_opt` - Optional serialized field spec.
    ///
    /// # Errors
    ///
    /// Returns an error if `spec_opt` is non-empty and malformed.
    pub fn string_set_delim_raw(
        &mut self,
        delim_kind: i32,
        raw: &[u8],
        spec_opt: Option<&[u8]>,
    ) -> Result<()> {
        self.active_str_delim = match delim_kind {
            1 => {
                let (start, len) =
                    append_normalized_to_arena(&mut self.string_arena, raw, spec_opt)?;
                CompactStringDelim::ArenaPattern { start, len }
            }
            2 => CompactStringDelim::FigurativeByte(raw.first().copied().unwrap_or(b' ')),
            _ => CompactStringDelim::Size,
        };
        Ok(())
    }

    /// Appends one source operand to the active `STRING` statement using the active delimiter.
    ///
    /// # Arguments
    ///
    /// * `src_bytes` - Raw source operand bytes.
    /// * `src_spec` - Optional serialized field spec of source (`None` for literals).
    ///
    /// # Errors
    ///
    /// Returns an error if `src_spec` is malformed.
    pub fn string_push_src(&mut self, src_bytes: &[u8], src_spec: Option<&[u8]>) -> Result<()> {
        let (start, len) = append_normalized_to_arena(&mut self.string_arena, src_bytes, src_spec)?;
        self.string_piece_spans
            .push((start, len, self.active_str_delim));
        Ok(())
    }

    /// Executes the staged `STRING` pieces into `dst` starting at `initial_ptr_one_based`.
    ///
    /// Stores the resulting 1-based pointer in [`Self::last_pointer`].
    ///
    /// # Arguments
    ///
    /// * `dst` - Mutable `INTO` destination byte slice.
    /// * `initial_ptr_one_based` - Initial 1-based write pointer (`1` when `WITH POINTER` is omitted).
    #[must_use]
    pub fn string_exec(&mut self, dst: &mut [u8], initial_ptr_one_based: i64) -> StringFlowOutcome {
        let mut ptr = initial_ptr_one_based;
        let mode = self.pending_str_dst_mode;
        self.pending_str_dst_mode = crate::m17_unicode_ops::CharUnitMode::SingleByte;
        let arena = self.string_arena.as_slice();
        let make_piece =
            |&(start, len, delim): &(usize, usize, CompactStringDelim)| StringSourcePiece {
                bytes: arena.get(start..start + len).unwrap_or(&[]),
                delimiter: match delim {
                    CompactStringDelim::Size => StringDelimiter::Size,
                    CompactStringDelim::FigurativeByte(ch) => StringDelimiter::FigurativeByte(ch),
                    CompactStringDelim::ArenaPattern {
                        start: pat_start,
                        len: pat_len,
                    } => StringDelimiter::Pattern(
                        arena.get(pat_start..pat_start + pat_len).unwrap_or(&[]),
                    ),
                },
            };
        let mut run_slice = |pieces: &[StringSourcePiece<'_>]| -> StringFlowOutcome {
            if mode == crate::m17_unicode_ops::CharUnitMode::SingleByte {
                execute_string(pieces, dst, &mut ptr)
            } else {
                crate::m17_unicode_ops::execute_unicode_string_borrowed(pieces, dst, mode, &mut ptr)
            }
        };
        let outcome = if self.string_piece_spans.len() <= STACK_STRING_PIECE_CAP {
            let mut stack_pieces = [StringSourcePiece {
                bytes: &[],
                delimiter: StringDelimiter::Size,
            }; STACK_STRING_PIECE_CAP];
            let n = self.string_piece_spans.len();
            for (dst_slot, span) in stack_pieces.iter_mut().zip(self.string_piece_spans.iter()) {
                *dst_slot = make_piece(span);
            }
            run_slice(stack_pieces.get(..n).unwrap_or(&[]))
        } else {
            let heap_pieces: Vec<StringSourcePiece<'_>> =
                self.string_piece_spans.iter().map(make_piece).collect();
            run_slice(&heap_pieces)
        };
        self.last_pointer_one_based = ptr;
        self.string_piece_spans.clear();
        self.string_arena.clear();
        outcome
    }

    /// Initializes `UNSTRING` staging with a normalized snapshot of `src` and initial 1-based `ptr_one_based`.
    ///
    /// # Arguments
    ///
    /// * `src_bytes` - Raw source field bytes.
    /// * `src_spec` - Optional serialized field spec of source.
    /// * `ptr_one_based` - Initial 1-based `POINTER` value (`1` when `WITH POINTER` is omitted).
    ///
    /// # Errors
    ///
    /// Returns an error if `src_spec` is malformed.
    pub fn unstring_begin(
        &mut self,
        src_bytes: &[u8],
        src_spec: Option<&[u8]>,
        ptr_one_based: i64,
    ) -> Result<()> {
        self.unstring_src.clear();
        self.unstring_src.extend_from_slice(src_bytes);
        if let Some(sb) = src_spec.filter(|s| !s.is_empty())
            && !is_ascii_alpha_or_group_spec(sb)
        {
            let spec = decode_field_spec(sb)?;
            self.unstring_mode = crate::m17_unicode_ops::CharUnitMode::from_desc(Some(&spec.desc));
            normalize_display_operand_in_place(&mut self.unstring_src, Some(&spec.desc));
        } else {
            self.unstring_mode = crate::m17_unicode_ops::CharUnitMode::SingleByte;
        }
        self.unstring_arena.clear();
        self.unstring_delim_spans.clear();
        self.pending_delim_in_ascii_left = false;
        self.pending_delim_in_spec.clear();
        self.unstring_tally_delta = 0;
        self.unstring_ptr_one_based = ptr_one_based;
        self.last_pointer_one_based = ptr_one_based;
        let len_i64 = if self.unstring_mode == crate::m17_unicode_ops::CharUnitMode::SingleByte {
            self.unstring_chars.clear();
            i64::try_from(self.unstring_src.len()).unwrap_or(i64::MAX)
        } else {
            self.unstring_chars =
                crate::m17_unicode_ops::bytes_to_unit_chars(&self.unstring_src, self.unstring_mode);
            i64::try_from(self.unstring_chars.len()).unwrap_or(i64::MAX)
        };
        self.unstring_initial_overflow = ptr_one_based < 1 || ptr_one_based > len_i64;
        Ok(())
    }

    /// Appends a delimiter specification (`Single` vs `AllRepeated`) to the active `UNSTRING`.
    ///
    /// # Arguments
    ///
    /// * `mode` - [`UnstringMatchMode`] (`Single` or `AllRepeated`).
    /// * `pat_bytes` - Raw delimiter pattern bytes.
    /// * `pat_spec` - Optional serialized field spec of pattern.
    ///
    /// # Errors
    ///
    /// Returns an error if `pat_spec` is malformed.
    pub fn unstring_push_delim(
        &mut self,
        mode: UnstringMatchMode,
        pat_bytes: &[u8],
        pat_spec: Option<&[u8]>,
    ) -> Result<()> {
        let (start, len) =
            append_normalized_to_arena(&mut self.unstring_arena, pat_bytes, pat_spec)?;
        self.unstring_delim_spans.push((mode, start, len));
        Ok(())
    }

    /// Stages serialized field descriptor bytes for the next `DELIMITER IN` slot.
    ///
    /// # Arguments
    ///
    /// * `spec_bytes` - Serialized [`crate::desc_codec::RuntimeFieldSpec`] bytes.
    pub fn unstring_set_delim_in_spec(&mut self, spec_bytes: &[u8]) {
        self.pending_delim_in_ascii_left = is_ascii_left_alphanumeric_spec(spec_bytes);
        self.pending_delim_in_spec.clear();
        if !self.pending_delim_in_ascii_left {
            self.pending_delim_in_spec.extend_from_slice(spec_bytes);
        }
    }

    /// Advances the active `UNSTRING` into one receiving slot, returning `Ok(Some(char_count))` if acted upon,
    /// or `Ok(None)` when the source was already exhausted or initially out-of-bounds.
    ///
    /// # Arguments
    ///
    /// * `into_buf` - Mutable target storage slice.
    /// * `into_spec_bytes` - Serialized [`crate::desc_codec::RuntimeFieldSpec`] of `into_buf`.
    /// * `delim_buf_opt` - Optional `DELIMITER IN` storage buffer (paired with `pending_delim_in_spec`).
    ///
    /// # Errors
    ///
    /// Returns an error if any field descriptor is malformed or target conversion fails.
    pub fn unstring_step_into(
        &mut self,
        into_buf: &mut [u8],
        into_spec_bytes: &[u8],
        delim_buf_opt: Option<&mut [u8]>,
    ) -> Result<Option<i64>> {
        let src_len = if self.unstring_mode == crate::m17_unicode_ops::CharUnitMode::SingleByte {
            i64::try_from(self.unstring_src.len()).unwrap_or(i64::MAX)
        } else {
            i64::try_from(self.unstring_chars.len()).unwrap_or(i64::MAX)
        };
        if self.unstring_initial_overflow || self.unstring_ptr_one_based > src_len {
            self.pending_delim_in_ascii_left = false;
            self.pending_delim_in_spec.clear();
            return Ok(None);
        }
        if self.unstring_mode == crate::m17_unicode_ops::CharUnitMode::SingleByte
            && is_ascii_left_alphanumeric_spec(into_spec_bytes)
            && (delim_buf_opt.is_none() || self.pending_delim_in_ascii_left)
        {
            self.pending_delim_in_ascii_left = false;
            self.pending_delim_in_spec.clear();
            let mut stack_buf = [UnstringDelimSpec {
                mode: UnstringMatchMode::Single,
                pattern: &[],
            }; STACK_UNSTRING_DELIM_CAP];
            let mut heap_fb = Vec::new();
            let delims = materialize_borrowed_unstring_delims(
                self.unstring_arena.as_slice(),
                self.unstring_delim_spans.as_slice(),
                &mut stack_buf,
                &mut heap_fb,
            );
            let count_val = step_ascii_left_unstring_slot(
                self.unstring_src.as_slice(),
                delims,
                &mut self.unstring_ptr_one_based,
                into_buf,
                delim_buf_opt,
            );
            self.unstring_tally_delta += 1;
            return Ok(Some(count_val));
        }
        self.unstring_step_into_general(into_buf, into_spec_bytes, delim_buf_opt)
    }

    /// Executes general `UNSTRING` receiving conversion (numeric, right-justified, EBCDIC, or Unicode targets).
    ///
    /// # Arguments
    ///
    /// * `into_buf` - Mutable target storage slice.
    /// * `into_spec_bytes` - Serialized [`crate::desc_codec::RuntimeFieldSpec`] of `into_buf`.
    /// * `delim_buf_opt` - Optional `DELIMITER IN` storage buffer.
    ///
    /// # Errors
    ///
    /// Returns `CoblangError` if `decode_field_spec` or a downstream fallible operation fails.
    fn unstring_step_into_general(
        &mut self,
        into_buf: &mut [u8],
        into_spec_bytes: &[u8],
        delim_buf_opt: Option<&mut [u8]>,
    ) -> Result<Option<i64>> {
        let into_spec = decode_field_spec(into_spec_bytes)?;
        let mut decoded_delim = match delim_buf_opt {
            Some(dbuf) => {
                let ddesc = if self.pending_delim_in_ascii_left {
                    MoveFieldDesc::standard_gnu(coblang_hir::HirType::Alphanumeric {
                        byte_len: u32::try_from(dbuf.len().max(1)).unwrap_or(u32::MAX),
                        justified: coblang_hir::JustifiedSpec::Left,
                    })
                } else {
                    decode_field_spec(&self.pending_delim_in_spec)?.desc
                };
                Some((dbuf, ddesc))
            }
            None => None,
        };
        self.pending_delim_in_ascii_left = false;
        self.pending_delim_in_spec.clear();
        if self.unstring_mode != crate::m17_unicode_ops::CharUnitMode::SingleByte {
            let arena_ref = self.unstring_arena.as_slice();
            let char_delims: Vec<(UnstringMatchMode, Vec<char>)> = self
                .unstring_delim_spans
                .iter()
                .map(|&(m, start, len)| {
                    let pat = arena_ref.get(start..start + len).unwrap_or(&[]);
                    (
                        m,
                        crate::m17_unicode_ops::decode_operand_auto_chars(pat, self.unstring_mode),
                    )
                })
                .collect();
            let delim_pair = decoded_delim
                .as_mut()
                .map(|(dbuf, ddesc)| (&mut **dbuf, &*ddesc));
            let cnt = crate::m17_unicode_ops::step_unicode_unstring(
                &self.unstring_chars,
                &char_delims,
                &mut self.unstring_ptr_one_based,
                (into_buf, &into_spec.desc),
                delim_pair,
            )?;
            self.unstring_tally_delta += 1;
            return Ok(Some(cnt));
        }
        let mut count_val = 0_i64;
        let mut step_tally = 0_i64;
        let delim_pair = decoded_delim
            .as_mut()
            .map(|(dbuf, ddesc)| (&mut **dbuf, &*ddesc));
        let mut slots = [UnstringIntoSlot {
            into_buf,
            into_desc: &into_spec.desc,
            delim_in: delim_pair,
            count_out: Some(&mut count_val),
        }];
        let mut stack_buf = [UnstringDelimSpec {
            mode: UnstringMatchMode::Single,
            pattern: &[],
        }; STACK_UNSTRING_DELIM_CAP];
        let mut heap_fb = Vec::new();
        let delims = materialize_borrowed_unstring_delims(
            self.unstring_arena.as_slice(),
            self.unstring_delim_spans.as_slice(),
            &mut stack_buf,
            &mut heap_fb,
        );
        let _ignored = execute_unstring(
            self.unstring_src.as_slice(),
            delims,
            &mut slots,
            &mut self.unstring_ptr_one_based,
            &mut step_tally,
        )?;
        self.unstring_tally_delta += step_tally;
        Ok(Some(count_val))
    }

    /// Completes the active `UNSTRING`, updating [`Self::last_pointer`] and returning [`StringFlowOutcome`].
    #[must_use]
    pub fn unstring_finish(&mut self) -> StringFlowOutcome {
        let src_len = if self.unstring_mode == crate::m17_unicode_ops::CharUnitMode::SingleByte {
            i64::try_from(self.unstring_src.len()).unwrap_or(i64::MAX)
        } else {
            i64::try_from(self.unstring_chars.len()).unwrap_or(i64::MAX)
        };
        let outcome = if self.unstring_initial_overflow || self.unstring_ptr_one_based <= src_len {
            StringFlowOutcome::Overflowed
        } else {
            StringFlowOutcome::Completed
        };
        self.last_pointer_one_based = self.unstring_ptr_one_based;
        self.unstring_src.clear();
        self.unstring_arena.clear();
        self.unstring_chars.clear();
        self.unstring_mode = crate::m17_unicode_ops::CharUnitMode::SingleByte;
        self.unstring_delim_spans.clear();
        outcome
    }

    /// Resets `INSPECT` staging buffers before a new `INSPECT` statement.
    ///
    /// # Arguments
    ///
    /// * `counter_count` - Number of distinct `TALLYING` counter slots in this statement.
    pub fn inspect_begin(&mut self, counter_count: usize) {
        self.insp_after_reg = None;
        self.insp_before_reg = None;
        self.insp_direction = InspectDirection::Forward;
        self.inspect_tallies.clear();
        self.inspect_replaces.clear();
        self.inspect_deltas.clear();
        self.inspect_deltas.resize(counter_count, 0);
    }

    /// Sets the [`InspectDirection`] (`Forward` vs `Backward`) for the active `INSPECT` statement.
    ///
    /// # Arguments
    ///
    /// * `direction` - Desired [`InspectDirection`].
    pub const fn inspect_set_direction(&mut self, direction: InspectDirection) {
        self.insp_direction = direction;
    }

    /// Clears staged `AFTER` / `BEFORE` window bounds prior to configuring the next sub-clause.
    pub fn inspect_clear_window(&mut self) {
        self.insp_after_reg = None;
        self.insp_before_reg = None;
    }

    /// Stages an `AFTER INITIAL` or `BEFORE INITIAL` window operand.
    ///
    /// # Arguments
    ///
    /// * `edge` - [`InspectWindowEdge::After`] or [`InspectWindowEdge::Before`].
    /// * `op` - Staged [`StagedInspectOperand`].
    pub fn inspect_set_window(&mut self, edge: InspectWindowEdge, op: StagedInspectOperand) {
        match edge {
            InspectWindowEdge::After => self.insp_after_reg = Some(op),
            InspectWindowEdge::Before => self.insp_before_reg = Some(op),
        }
    }

    /// Stages a pattern/`FROM` or `BY`/`TO` operand register.
    ///
    /// # Arguments
    ///
    /// * `slot` - [`InspectRegSlot::PatternOrFrom`] or [`InspectRegSlot::ByOrTo`].
    /// * `op` - Staged [`StagedInspectOperand`].
    pub fn inspect_set_operand(&mut self, slot: InspectRegSlot, op: StagedInspectOperand) {
        match slot {
            InspectRegSlot::PatternOrFrom => self.insp_pat_reg = op,
            InspectRegSlot::ByOrTo => self.insp_by_reg = op,
        }
    }

    /// Appends a `TALLYING` sub-clause using the currently staged pattern and window registers.
    ///
    /// # Arguments
    ///
    /// * `counter_slot` - Index into `inspect_deltas`.
    /// * `kind` - [`InspectMatchKind`].
    pub fn inspect_push_tally_from_regs(&mut self, counter_slot: usize, kind: InspectMatchKind) {
        self.inspect_tallies.push(StagedTallyClause {
            counter_slot,
            kind,
            pattern: self.insp_pat_reg.clone(),
            after: self.insp_after_reg.clone(),
            before: self.insp_before_reg.clone(),
        });
    }

    /// Appends a `REPLACING` sub-clause using the currently staged pattern, `BY`, and window registers.
    ///
    /// # Arguments
    ///
    /// * `kind` - [`InspectMatchKind`].
    pub fn inspect_push_replace_from_regs(&mut self, kind: InspectMatchKind) {
        self.inspect_replaces.push(StagedReplaceClause {
            kind,
            pattern: self.insp_pat_reg.clone(),
            by: self.insp_by_reg.clone(),
            after: self.insp_after_reg.clone(),
            before: self.insp_before_reg.clone(),
        });
    }

    /// Executes all staged `TALLYING` clauses followed by all staged `REPLACING` clauses on `target`.
    ///
    /// # Arguments
    ///
    /// * `target` - Mutable inspected field bytes.
    /// * `target_spec` - Optional serialized field spec of `target`.
    ///
    /// # Errors
    ///
    /// Returns an error if `target_spec` is non-empty and malformed.
    pub fn inspect_exec_tally_replace(
        &mut self,
        target: &mut [u8],
        target_spec: Option<&[u8]>,
    ) -> Result<()> {
        let desc_opt = decode_optional_move_desc(target_spec)?;
        let mode = crate::m17_unicode_ops::CharUnitMode::from_desc(desc_opt.as_ref());
        let dir = self.insp_direction;
        if mode != crate::m17_unicode_ops::CharUnitMode::SingleByte {
            crate::m17_unicode_ops::execute_unicode_inspect_tally_replace_with_direction(
                target,
                mode,
                &self.inspect_tallies,
                &self.inspect_replaces,
                &mut self.inspect_deltas,
                dir,
            );
            self.inspect_tallies.clear();
            self.inspect_replaces.clear();
            self.inspect_clear_window();
            self.insp_direction = InspectDirection::Forward;
            return Ok(());
        }
        if !self.inspect_tallies.is_empty() {
            let t_refs: Vec<InspectTallyClause<'_>> = self
                .inspect_tallies
                .iter()
                .map(|c| InspectTallyClause {
                    counter_slot: c.counter_slot,
                    kind: c.kind,
                    pattern: c.pattern.as_ref(),
                    window: InspectWindowSpec {
                        after: c.after.as_ref().map(StagedInspectOperand::as_ref),
                        before: c.before.as_ref().map(StagedInspectOperand::as_ref),
                    },
                })
                .collect();
            execute_inspect_tallying_with_direction(
                target,
                desc_opt.as_ref(),
                &t_refs,
                &mut self.inspect_deltas,
                dir,
            );
        }
        if !self.inspect_replaces.is_empty() {
            let r_refs: Vec<InspectReplaceClause<'_>> = self
                .inspect_replaces
                .iter()
                .map(|c| InspectReplaceClause {
                    kind: c.kind,
                    pattern: c.pattern.as_ref(),
                    by: c.by.as_ref(),
                    window: InspectWindowSpec {
                        after: c.after.as_ref().map(StagedInspectOperand::as_ref),
                        before: c.before.as_ref().map(StagedInspectOperand::as_ref),
                    },
                })
                .collect();
            execute_inspect_replacing_with_direction(target, desc_opt.as_ref(), &r_refs, dir);
        }
        self.inspect_tallies.clear();
        self.inspect_replaces.clear();
        self.insp_direction = InspectDirection::Forward;
        Ok(())
    }

    /// Reads the accumulated `TALLYING` increment for `slot` (`0` if out of range).
    ///
    /// # Arguments
    ///
    /// * `slot` - Counter slot index.
    #[must_use]
    pub fn inspect_tally_delta(&self, slot: usize) -> i64 {
        self.inspect_deltas.get(slot).copied().unwrap_or(0)
    }

    /// Executes an `INSPECT ... CONVERTING ...` or `TRANSFORM` operation on `target` using staged registers.
    ///
    /// # Arguments
    ///
    /// * `target` - Mutable inspected field bytes.
    /// * `target_spec` - Optional serialized field spec of `target`.
    ///
    /// # Errors
    ///
    /// Returns an error if `target_spec` is non-empty and malformed.
    pub fn inspect_exec_converting_from_regs(
        &mut self,
        target: &mut [u8],
        target_spec: Option<&[u8]>,
    ) -> Result<()> {
        let dir = self.insp_direction;
        let desc_opt = decode_optional_move_desc(target_spec)?;
        let mode = crate::m17_unicode_ops::CharUnitMode::from_desc(desc_opt.as_ref());
        if mode != crate::m17_unicode_ops::CharUnitMode::SingleByte {
            crate::m17_unicode_ops::execute_unicode_inspect_converting_with_direction(
                target,
                mode,
                &self.insp_pat_reg,
                &self.insp_by_reg,
                (self.insp_after_reg.as_ref(), self.insp_before_reg.as_ref()),
                dir,
            );
            self.inspect_clear_window();
            self.insp_direction = InspectDirection::Forward;
            return Ok(());
        }
        execute_inspect_converting_with_direction(
            target,
            desc_opt.as_ref(),
            InspectConvertSpec {
                from: self.insp_pat_reg.as_ref(),
                to: self.insp_by_reg.as_ref(),
                window: InspectWindowSpec {
                    after: self
                        .insp_after_reg
                        .as_ref()
                        .map(StagedInspectOperand::as_ref),
                    before: self
                        .insp_before_reg
                        .as_ref()
                        .map(StagedInspectOperand::as_ref),
                },
            },
            dir,
        );
        self.inspect_clear_window();
        self.insp_direction = InspectDirection::Forward;
        Ok(())
    }
}

/// Unit tests for M10E `INSPECT BACKWARD`, `FigurativeAll`, and Unicode staging dispatch.
#[cfg(test)]
mod tests {
    use coblang_decimal::PackedSignPolicy;
    use coblang_hir::HirType;
    use coblang_pic::{InspectDirection, InspectMatchKind, InspectOperand, MoveFieldDesc};

    use super::{InspectRegSlot, InspectWindowEdge, M10StringInspectStaging, StagedInspectOperand};
    use crate::desc_codec::{RuntimeFieldSpec, encode_field_spec};

    /// Traps via division-by-zero if `cond` is `false`, avoiding std `assert!` macro branch expansion.
    ///
    /// # Arguments
    ///
    /// * `cond` - Condition that must hold.
    fn must(cond: bool) {
        let _ignored = 1_usize / usize::from(cond);
    }

    /// Verifies `FigurativeAll` decoding, `inspect_set_direction`, and `UTF-8` `INSPECT` tally/replace/convert.
    #[test]
    fn inspect_backward_converting_unicode_and_figurative_all() {
        let op = StagedInspectOperand::from_raw(2, b"XY", None);
        must(
            op.as_ref().map(StagedInspectOperand::as_ref).ok()
                == Some(InspectOperand::FigurativeAll(b"XY")),
        );

        let mut st = M10StringInspectStaging::default();
        let u8_spec = encode_field_spec(&RuntimeFieldSpec {
            desc: MoveFieldDesc::standard_gnu(HirType::Utf8 { byte_len: 8 }),
            packed_sign_rule: PackedSignPolicy::Gnu,
        });
        let idx_spec = encode_field_spec(&RuntimeFieldSpec {
            desc: MoveFieldDesc::standard_gnu(HirType::BinaryInt {
                byte_width: 0,
                digits: coblang_common::DigitCount::ONE,
                scale: coblang_common::ScaleFactor::ZERO,
                sign: coblang_hir::Signedness::Unsigned,
                endian: coblang_hir::BinaryEndianness::Native,
                trunc: coblang_hir::TruncationPolicy::FullBinaryRange,
            }),
            packed_sign_rule: PackedSignPolicy::Gnu,
        });
        let mut tally_buf = *b"abXabYab";
        st.inspect_begin(1);
        st.inspect_set_direction(InspectDirection::Backward);
        st.inspect_set_operand(
            InspectRegSlot::PatternOrFrom,
            StagedInspectOperand::Bytes(b"ab".to_vec()),
        );
        st.inspect_push_tally_from_regs(0, InspectMatchKind::All);
        must(
            st.inspect_exec_tally_replace(&mut tally_buf, Some(&u8_spec))
                .is_ok(),
        );
        must(st.inspect_tally_delta(0) == 3);

        st.inspect_set_direction(InspectDirection::Backward);
        st.inspect_set_window(
            InspectWindowEdge::After,
            StagedInspectOperand::Bytes(b"Y".to_vec()),
        );
        st.inspect_set_window(
            InspectWindowEdge::Before,
            StagedInspectOperand::Bytes(b"X".to_vec()),
        );
        st.inspect_set_operand(
            InspectRegSlot::PatternOrFrom,
            StagedInspectOperand::Bytes(b"ab".to_vec()),
        );
        st.inspect_set_operand(
            InspectRegSlot::ByOrTo,
            StagedInspectOperand::Bytes(b"AB".to_vec()),
        );
        let mut target = *b"abXabYab";
        must(
            st.inspect_exec_converting_from_regs(&mut target, Some(&u8_spec))
                .is_ok(),
        );
        must(&target == b"abXABYab");

        let mut dst = [0_u8; 4];
        must(st.string_set_dst_spec(Some(&[0xFF])).is_err());
        must(st.unstring_begin(b"ab", Some(&[0xFF]), 1).is_err());
        must(st.unstring_begin(b"ab", None, 1).is_ok());
        must(st.unstring_step_into(&mut dst, &[0xFF], None).is_err());
        must(st.unstring_begin(b"ab", Some(&u8_spec), 1).is_ok());
        must(
            st.unstring_step_into(&mut dst[..1], &idx_spec, None)
                .is_err(),
        );
    }
}
