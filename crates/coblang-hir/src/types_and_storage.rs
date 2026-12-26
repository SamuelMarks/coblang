//! Cohesive `types_and_storage` submodule for `src`.

use super::{ExceptionCheckMask, HirM12FunctionCall};
use crate::HirM20Expr;
use coblang_common::{
    ByteOffset, DataItemId, DigitCount, FileConnectorId, FileLockBatchHint, LevelNumber,
    PointerByteWidth, ProgramUnitId, ScaleFactor, ScopeId, SourceSpan, SymbolId,
};

/// Elementary bytecode instruction for `PICTURE` formatting and de-editing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PicEditOp {
    /// Alphabetic character position (`A`).
    AlphaSlot,
    /// Alphanumeric character position (`X`).
    AnyCharSlot,
    /// Numeric decimal digit position (`9`).
    DigitSlot,
    /// Implied decimal point (`V`, occupies 0 storage bytes).
    ImpliedDecimal,
    /// Assumed decimal scaling position (`P`, occupies 0 storage bytes).
    ScalingPosition,
    /// Leading/trailing zero suppression replaced by space (`Z`).
    ZeroSuppressSpace,
    /// Check-protection zero suppression replaced by `*` (`*`).
    ZeroSuppressAsterisk,
    /// Floating `+` sign insertion/suppression (`++`).
    FloatingSignPlus,
    /// Floating `-` sign insertion/suppression (`--`).
    FloatingSignMinus,
    /// Floating currency symbol insertion/suppression (`$$`).
    FloatingCurrency(char),
    /// Prefix byte of a multi-character floating currency string before the anchor `FloatingCurrency`.
    FloatingCurrencyPrefixByte(u8),
    /// Fixed `+` sign character (`+`).
    FixedSignPlus,
    /// Fixed `-` sign character (`-`).
    FixedSignMinus,
    /// Fixed 2-byte credit indicator (`CR`).
    FixedCreditCr,
    /// Fixed 2-byte debit indicator (`DB`).
    FixedDebitDb,
    /// Fixed currency character (`$`).
    FixedCurrency(char),
    /// Simple space insertion (`B`).
    InsertBlank,
    /// Simple `'0'` insertion (`0`).
    InsertZero,
    /// Simple `'/'` insertion (`/`).
    InsertSlash,
    /// Grouping separator insertion (`,` or `.` under `DECIMAL-POINT IS COMMA`).
    InsertGroupSep,
    /// Actual decimal point insertion (`.` or `,` under `DECIMAL-POINT IS COMMA`).
    InsertDecimalPoint,
    /// Bit/boolean position (`1`).
    BitSlot,
    /// National UTF-16 character position (`N`).
    NationalSlot,
    /// UTF-8 character position (`U`).
    Utf8Slot,
}

/// Text justification policy on resolved HIR character items.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JustifiedSpec {
    /// Standard left-justified storage.
    Left,
    /// `JUSTIFIED RIGHT` storage.
    Right,
}

/// Zero-blanking policy on resolved HIR zoned/edited numeric items.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BlankZeroSpec {
    /// Display zero digits normally.
    RetainZero,
    /// Fill entire item with spaces when numeric value is zero (`BLANK WHEN ZERO`).
    BlankWhenZero,
}

/// Signedness capability of a numeric or edited HIR type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Signedness {
    /// Unsigned (`PIC 9(...)`).
    Unsigned,
    /// Signed (`PIC S9(...)`).
    Signed,
}

/// Exact zoned-decimal sign representation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NumericSignSpec {
    /// Unsigned item.
    Unsigned,
    /// Trailing embedded overpunch sign (default `PIC S9`).
    EmbeddedTrailing,
    /// Leading embedded overpunch sign (`SIGN IS LEADING`).
    EmbeddedLeading,
    /// Trailing separate `+`/`-` byte (`SIGN IS TRAILING SEPARATE`).
    SeparateTrailing,
    /// Leading separate `+`/`-` byte (`SIGN IS LEADING SEPARATE`).
    SeparateLeading,
}

/// Distinguishes standard `COMP-3` (with sign nibble) from unsigned `COMP-6` BCD.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Comp6Mode {
    /// Standard `PACKED-DECIMAL` / `COMP-3` with trailing sign nibble.
    StandardComp3,
    /// Unsigned `COMP-6` without sign nibble.
    UnsignedComp6,
}

/// Byte order of a binary integer HIR field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BinaryEndianness {
    /// Target native endianness (`COMP-5`, `BINARY-*`).
    Native,
    /// Big-endian network/mainframe byte order (`BINARY`/`COMP` under IBM/GnuCOBOL).
    BigEndian,
}

/// Decimal `PICTURE` truncation behavior on binary integer fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TruncationPolicy {
    /// Truncate to `PICTURE` `9(...)` digit count.
    TruncateToPic,
    /// Full native binary capacity with hardware display width (`COMP-5` / `COMP-X`).
    FullBinaryRange,
    /// Full native binary capacity preserving `PICTURE` display width (`BINARY`/`COMP` under `-fno-binary-truncate`).
    BinaryNoTrunc,
}

/// IEEE 754 binary floating-point width.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FloatBinaryWidth {
    /// 32-bit `COMP-1` / `FLOAT-SHORT`.
    Bits32,
    /// 64-bit `COMP-2` / `FLOAT-LONG`.
    Bits64,
    /// 128-bit `FLOAT-EXTENDED`.
    Bits128,
}

/// IEEE 754-2008 decimal floating-point width.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FloatDecimalWidth {
    /// 64-bit `FLOAT-DECIMAL-16` (`decimal64`).
    Decimal64,
    /// 128-bit `FLOAT-DECIMAL-34` (`decimal128`).
    Decimal128,
}

/// Indicates whether a group item contains variable-length `OCCURS ... DEPENDING ON` children.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DynamicOdoPresence {
    /// Fixed compile-time group byte size.
    StaticSize,
    /// Contains at least one `OCCURS DEPENDING ON` subordinate table.
    HasDynamicOdo,
}

/// High-level ISO COBOL data category used by `MOVE`, `INITIALIZE`, and relational rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DataCategory {
    /// Alphabetic (`PIC A`).
    Alphabetic,
    /// Alphanumeric (`PIC X`).
    Alphanumeric,
    /// Alphanumeric-edited (`PIC X/B/0`).
    AlphanumericEdited,
    /// Exact or floating numeric (`9`, `COMP*`, `FLOAT*`).
    Numeric,
    /// Numeric-edited (`PIC Z,ZZ9.99`, etc.).
    NumericEdited,
    /// National UTF-16 (`PIC N`).
    National,
    /// National-edited (`PIC N/B/0`).
    NationalEdited,
    /// UTF-8 (`PIC U`).
    Utf8,
    /// Bit/boolean (`PIC 1 USAGE BIT`).
    BooleanBit,
    /// Data/program/function pointer.
    Pointer,
    /// Table `USAGE INDEX`.
    Index,
    /// OO `OBJECT REFERENCE`.
    ObjectReference,
    /// Composite group item (alphanumeric group semantics).
    Group,
}

/// Canonical, resolved COBOL storage and value type in HIR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HirType {
    /// `PIC A(n)`.
    Alphabetic {
        /// Storage length in bytes.
        byte_len: u32,
        /// Justification mode.
        justified: JustifiedSpec,
    },
    /// `PIC X(n)`.
    Alphanumeric {
        /// Storage length in bytes.
        byte_len: u32,
        /// Justification mode.
        justified: JustifiedSpec,
    },
    /// Edited alphanumeric display item.
    AlphanumericEdited {
        /// Storage length in bytes.
        byte_len: u32,
        /// Compiled editing bytecode.
        edit_ops: Vec<PicEditOp>,
    },
    /// `USAGE DISPLAY` zoned decimal (`PIC [S]9(...)V9(...)`).
    ZonedDecimal {
        /// Total decimal digits (`1..=38`).
        digits: DigitCount,
        /// Decimal scale (`-38..=38`).
        scale: ScaleFactor,
        /// Sign representation.
        sign: NumericSignSpec,
        /// `BLANK WHEN ZERO` setting.
        blank_zero: BlankZeroSpec,
    },
    /// `PACKED-DECIMAL` (`COMP-3`) or unsigned `COMP-6` BCD.
    PackedDecimal {
        /// Total decimal digits (`1..=38`).
        digits: DigitCount,
        /// Decimal scale.
        scale: ScaleFactor,
        /// Signed vs unsigned BCD.
        sign: Signedness,
        /// `StandardComp3` vs `UnsignedComp6`.
        unsigned_comp6: Comp6Mode,
    },
    /// Binary integer (`BINARY`, `COMP`, `COMP-4`, `COMP-5`, `COMP-X`, `BINARY-*`).
    BinaryInt {
        /// Storage width in bytes (`1..=16`).
        byte_width: u8,
        /// Logical decimal digit count.
        digits: DigitCount,
        /// Decimal scale.
        scale: ScaleFactor,
        /// Signed vs unsigned.
        sign: Signedness,
        /// Byte order.
        endian: BinaryEndianness,
        /// Truncation mode.
        trunc: TruncationPolicy,
    },
    /// Numeric-edited display item (`PIC $$$,$$9.99CR`, etc.).
    NumericEdited {
        /// Formatted storage byte length.
        byte_len: u32,
        /// Source numeric digit capacity.
        digits: DigitCount,
        /// Source decimal scale.
        scale: ScaleFactor,
        /// Whether negative sign indicator is present in `PICTURE`.
        sign_capability: Signedness,
        /// Compiled editing bytecode.
        edit_ops: Vec<PicEditOp>,
        /// `BLANK WHEN ZERO` setting.
        blank_zero: BlankZeroSpec,
    },
    /// Binary IEEE floating-point (`COMP-1`, `COMP-2`, `FLOAT-EXTENDED`).
    FloatBinary {
        /// 32, 64, or 128-bit width.
        width: FloatBinaryWidth,
    },
    /// Decimal IEEE 754-2008 floating-point (`FLOAT-DECIMAL-16`, `FLOAT-DECIMAL-34`).
    FloatDecimal {
        /// 64 or 128-bit width.
        width: FloatDecimalWidth,
    },
    /// `USAGE NATIONAL` UTF-16 character string (`2 * char_len` bytes).
    National {
        /// Number of UTF-16 code units.
        char_len: u32,
        /// Justification mode.
        justified: JustifiedSpec,
    },
    /// National-edited UTF-16 string.
    NationalEdited {
        /// Number of UTF-16 code units.
        char_len: u32,
        /// Compiled editing ops.
        edit_ops: Vec<PicEditOp>,
    },
    /// Fixed-byte `USAGE UTF-8 [BYTE-LENGTH IS m]` string.
    Utf8 {
        /// Maximum byte length.
        byte_len: u32,
    },
    /// Fixed-character-capacity `PIC U(n)` (`USAGE UTF-8`) string (`byte_len = 4 * max_chars`).
    Utf8Chars {
        /// Maximum Unicode scalar character count (`n` in `PIC U(n)`).
        max_chars: u32,
        /// Physical storage capacity in bytes (`4 * max_chars`).
        byte_len: u32,
    },
    /// `USAGE BIT` boolean/bit string.
    Bit {
        /// Number of bits.
        bit_len: u32,
    },
    /// `USAGE POINTER` (`4`-byte machine pointer on `ILP32` / `wasm32-*`; `8`-byte pointer on `LP64` / `LLP64` 64-bit targets).
    Pointer,
    /// `USAGE PROGRAM-POINTER` / `FUNCTION-POINTER`.
    ProgramPointer,
    /// `USAGE INDEX` (4 or 8-byte table offset/ordinal).
    Index,
    /// OO `USAGE OBJECT REFERENCE [class]`.
    ObjectRef {
        /// Optional static class constraint symbol.
        class_sym: Option<SymbolId>,
    },
    /// Alphanumeric group item (`01`..`49` parent or `66 RENAMES` span).
    Group {
        /// Maximum static byte length.
        static_byte_len: u32,
        /// Dynamic ODO indicator.
        odo_presence: DynamicOdoPresence,
    },
}

impl HirType {
    /// Returns the ISO COBOL [`DataCategory`] of this [`HirType`].
    #[must_use]
    pub const fn category(&self) -> DataCategory {
        match self {
            Self::Alphabetic { .. } => DataCategory::Alphabetic,
            Self::Alphanumeric { .. } => DataCategory::Alphanumeric,
            Self::AlphanumericEdited { .. } => DataCategory::AlphanumericEdited,
            Self::ZonedDecimal { .. }
            | Self::PackedDecimal { .. }
            | Self::BinaryInt { .. }
            | Self::FloatBinary { .. }
            | Self::FloatDecimal { .. } => DataCategory::Numeric,
            Self::NumericEdited { .. } => DataCategory::NumericEdited,
            Self::National { .. } => DataCategory::National,
            Self::NationalEdited { .. } => DataCategory::NationalEdited,
            Self::Utf8 { .. } | Self::Utf8Chars { .. } => DataCategory::Utf8,
            Self::Bit { .. } => DataCategory::BooleanBit,
            Self::Pointer | Self::ProgramPointer => DataCategory::Pointer,
            Self::Index => DataCategory::Index,
            Self::ObjectRef { .. } => DataCategory::ObjectReference,
            Self::Group { .. } => DataCategory::Group,
        }
    }

    /// Computes the single-element storage size in bytes for this [`HirType`] on 64-bit targets (`8`-byte pointers).
    #[must_use]
    pub const fn static_byte_size(&self) -> u32 {
        self.static_byte_size_for_target(PointerByteWidth::Bytes8)
    }

    /// Computes the single-element storage size in bytes for this [`HirType`] parameterized by target `ptr_width`
    /// (`4` bytes for `Pointer`, `ProgramPointer`, `Index`, and `ObjectRef` on `wasm32-*` `ILP32`; `8` bytes on 64-bit targets).
    ///
    /// # Arguments
    ///
    /// * `ptr_width` - Active target [`PointerByteWidth`].
    #[must_use]
    pub const fn static_byte_size_for_target(&self, ptr_width: PointerByteWidth) -> u32 {
        match self {
            Self::Alphabetic { byte_len, .. }
            | Self::Alphanumeric { byte_len, .. }
            | Self::AlphanumericEdited { byte_len, .. }
            | Self::NumericEdited { byte_len, .. }
            | Self::Utf8 { byte_len }
            | Self::Utf8Chars { byte_len, .. } => *byte_len,
            Self::ZonedDecimal { digits, sign, .. } => {
                let d = digits.get() as u32;
                match sign {
                    NumericSignSpec::SeparateLeading | NumericSignSpec::SeparateTrailing => d + 1,
                    NumericSignSpec::Unsigned
                    | NumericSignSpec::EmbeddedLeading
                    | NumericSignSpec::EmbeddedTrailing => d,
                }
            }
            Self::PackedDecimal {
                digits,
                unsigned_comp6,
                ..
            } => {
                let d = digits.get() as u32;
                match unsigned_comp6 {
                    Comp6Mode::StandardComp3 => (d / 2) + 1,
                    Comp6Mode::UnsignedComp6 => d.div_ceil(2),
                }
            }
            Self::BinaryInt { byte_width, .. } => *byte_width as u32,
            Self::FloatBinary { width } => match width {
                FloatBinaryWidth::Bits32 => 4,
                FloatBinaryWidth::Bits64 => 8,
                FloatBinaryWidth::Bits128 => 16,
            },
            Self::FloatDecimal { width } => match width {
                FloatDecimalWidth::Decimal64 => 8,
                FloatDecimalWidth::Decimal128 => 16,
            },
            Self::National { char_len, .. } | Self::NationalEdited { char_len, .. } => {
                char_len.saturating_mul(2)
            }
            Self::Bit { bit_len } => bit_len.div_ceil(8),
            Self::Pointer | Self::ProgramPointer | Self::Index | Self::ObjectRef { .. } => {
                ptr_width.as_u32()
            }
            Self::Group {
                static_byte_len, ..
            } => *static_byte_len,
        }
    }

    /// Returns the fixed Unicode scalar character capacity `n` when `self` is [`Self::Utf8Chars`].
    #[must_use]
    pub const fn utf8_max_chars(&self) -> Option<u32> {
        match self {
            Self::Utf8Chars { max_chars, .. } => Some(*max_chars),
            _ => None,
        }
    }
}

/// Case-sensitivity rule for resolving [`HirStorageSection::ExternalWorkingStorage`] segment names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirExternalCaseMode {
    /// Implicit `IS EXTERNAL` item name folded to canonical ASCII uppercase.
    CanonicalUpper,
    /// Explicit `IS EXTERNAL AS "literal"` preserving original literal spelling.
    ExactAlias,
}

/// Storage section residency of a resolved [`HirDataItem`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirStorageSection {
    /// Record storage owned by a `FILE SECTION` connector.
    FileSection(FileConnectorId),
    /// Static/resident `WORKING-STORAGE SECTION`.
    WorkingStorage,
    /// Cross-program `IS EXTERNAL [AS "name"]` `WORKING-STORAGE` segment.
    ExternalWorkingStorage {
        /// Segment name symbol (item name or `AS` literal).
        external_name: SymbolId,
        /// Uppercase folding vs exact `AS` literal spelling.
        case_mode: HirExternalCaseMode,
    },
    /// Inherited `IS GLOBAL` storage root owned by an enclosing ancestor program.
    InheritedGlobal {
        /// Enclosing ancestor [`ProgramUnitId`] owning the backing global symbol.
        owner_unit: ProgramUnitId,
        /// Root [`DataItemId`] inside `owner_unit`.
        owner_root: DataItemId,
    },
    /// Heap/pointer-backed `BASED` item (`ALLOCATE` / `SET ADDRESS OF`).
    BasedStorage,
    /// Per-invocation stack/frame `LOCAL-STORAGE SECTION`.
    LocalStorage,
    /// Caller-supplied `LINKAGE SECTION`.
    Linkage,
    /// Compile-time level-`78` or `01 CONSTANT` entry.
    CompileTimeConstant,
    /// Compiler-synthesized special register (`RETURN-CODE`, `TALLY`, `SORT-RETURN`, `XML-CODE`, etc.).
    SpecialRegister,
}

/// Sort order for `OCCURS ... KEY` and `SORT table` specifications.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirSortDirection {
    /// Ascending comparison order (`ASCENDING KEY`).
    Ascending,
    /// Descending comparison order (`DESCENDING KEY`).
    Descending,
}

/// Resolved `ASCENDING` / `DESCENDING KEY` attached to an `OCCURS` table dimension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HirTableKey {
    /// Key sort direction.
    pub direction: HirSortDirection,
    /// Resolved subordinate (or self) [`DataItemId`] key field.
    pub key_item: DataItemId,
}

/// Table dimension stride and bounds metadata attached to a [`HirDataItem`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirOccursDim {
    /// Minimum occurrences (`0`..=`max`).
    pub min: u32,
    /// Maximum occurrences (`u32::MAX` for `UNBOUNDED`).
    pub max: u32,
    /// Static single-element stride in bytes.
    pub element_byte_stride: u32,
    /// Optional resolved `DEPENDING ON` object `DataItemId`.
    pub depending_on: Option<DataItemId>,
    /// Resolved `ASCENDING` / `DESCENDING KEY` fields declared on this dimension.
    pub keys: Vec<HirTableKey>,
    /// Implicit `INDEXED BY` [`DataItemId`]s declared on this dimension.
    pub indexed_by: Vec<DataItemId>,
}

/// Resolved Data Division item in `HirProgram`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirDataItem {
    /// Unique HIR item handle.
    pub id: DataItemId,
    /// Lexical scope owning this item.
    pub scope: ScopeId,
    /// Optional identifier (`None` for `FILLER`).
    pub name: Option<SymbolId>,
    /// COBOL level number.
    pub level: LevelNumber,
    /// Enclosing parent group item, if any.
    pub parent: Option<DataItemId>,
    /// Direct child items (in declaration order) when this item is a group.
    pub children: Vec<DataItemId>,
    /// Storage section residency.
    pub section: HirStorageSection,
    /// Resolved storage & value type.
    pub ty: HirType,
    /// Static byte offset from the root `01`/`77` record start.
    pub byte_offset: ByteOffset,
    /// Total static byte size (including own `OCCURS` multiplier).
    pub total_byte_size: u32,
    /// Inherited + own table dimensions from outermost `OCCURS` to innermost `OCCURS`.
    pub dimensions: Vec<HirOccursDim>,
    /// Optional `REDEFINES` target `DataItemId`.
    pub redefines: Option<DataItemId>,
    /// Optional nominal type symbol when instantiated from an `IS TYPEDEF STRONG` declaration.
    pub strong_typedef: Option<SymbolId>,
    /// Optional elementary `VALUE` literal/figurative initializer.
    pub initial_value: Option<HirConstValue>,
    /// Source span of the declaration.
    pub span: SourceSpan,
}

/// Resolved level-`88` condition-name predicate attached to a conditional variable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirCondition88 {
    /// Condition-name symbol.
    pub name: SymbolId,
    /// Owning conditional variable `DataItemId`.
    pub parent_item: DataItemId,
    /// Inclusive `(low, optional_high)` literal ranges.
    pub ranges: Vec<(HirConstValue, Option<HirConstValue>)>,
    /// Optional `WHEN SET TO FALSE` value.
    pub false_value: Option<HirConstValue>,
    /// Source span.
    pub span: SourceSpan,
}

/// Distinguishes a standard `FD` file connector from an `SD` sort-merge connector in HIR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirConnectorKind {
    /// Standard `FD` file description.
    Fd,
    /// Sort-merge `SD` description.
    Sd,
}

/// Run-unit sharing identity of a [`HirFileConnector`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum HirConnectorSharing {
    /// Unit-scoped (or `IS GLOBAL` parent-unit-owned) file connector.
    UnitOwned {
        /// Defining [`ProgramUnitId`].
        owner_unit: ProgramUnitId,
        /// Defining [`FileConnectorId`] within `owner_unit`.
        owner_fc: FileConnectorId,
    },
    /// Run-unit-wide `FD ... IS EXTERNAL` connector keyed by uppercase external name.
    External {
        /// Canonical uppercase external file connector name.
        external_name: String,
    },
}

/// File organization of a [`HirFileConnector`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirFileOrganization {
    /// Record-sequential (`ORGANIZATION IS SEQUENTIAL`).
    Sequential,
    /// Newline-delimited text (`ORGANIZATION IS LINE SEQUENTIAL`).
    LineSequential,
    /// 1-based slot-numbered relative file (`ORGANIZATION IS RELATIVE`).
    Relative,
    /// B+Tree keyed ISAM file (`ORGANIZATION IS INDEXED`).
    Indexed,
}

/// File access mode of a [`HirFileConnector`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirFileAccessMode {
    /// Sequential traversal (`ACCESS MODE IS SEQUENTIAL`).
    Sequential,
    /// Direct random lookup (`ACCESS MODE IS RANDOM`).
    Random,
    /// Mixed sequential and random access (`ACCESS MODE IS DYNAMIC`).
    Dynamic,
}

/// `SELECT [OPTIONAL]` presence on a [`HirFileConnector`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirFileOptionality {
    /// Missing input file yields `"35"`.
    Required,
    /// `SELECT OPTIONAL` yields `"05"` / `"00"` on missing file.
    Optional,
}

/// Resolved `ASSIGN TO` path/device specification on a [`HirFileConnector`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HirAssignSpec {
    /// Static string literal path (`ASSIGN TO "myfile.dat"`).
    Literal(String),
    /// Explicit environment variable (`ASSIGN TO EXTERNAL env-name`).
    ExternalEnv(String),
    /// Dynamic `WORKING-STORAGE` / `LINKAGE` data item (`ASSIGN TO [DYNAMIC] data-item`).
    DynamicItem(DataItemId),
    /// Unqualified name resolved via environment (`DD_name` / `name`) or literal fallback.
    EnvOrLiteral(String),
    /// Standard output console (`ASSIGN TO DISPLAY`).
    DisplayDevice,
    /// Standard input console (`ASSIGN TO KEYBOARD`).
    KeyboardDevice,
}

/// Fixed vs variable record framing on a [`HirFileConnector`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirRecordFormat {
    /// Fixed-length records (`min_record_bytes == max_record_bytes`, no `DEPENDING ON`).
    Fixed,
    /// Variable-length records (`RECORD IS VARYING`, `DEPENDING ON`, or differing `01` sizes).
    Varying,
}

/// Byte-offset segment within an `FD` record for primary or alternate `INDEXED` keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HirKeySegment {
    /// Zero-based byte offset from the start of the `FD` record area.
    pub offset: u32,
    /// Segment width in bytes (`>= 1`).
    pub length: u32,
}

/// Duplicate-key policy on an `ALTERNATE RECORD KEY` in HIR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirDuplicateKeyPolicy {
    /// Keys must be strictly unique (`"22"` on duplicate).
    Unique,
    /// `WITH DUPLICATES` permitted in FIFO order (`"02"` status).
    WithDuplicates,
}

/// Sparse-index suppression rule on an `ALTERNATE RECORD KEY` in HIR.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum HirAltKeySuppression {
    /// Suppress index entry when every byte of the assembled key equals `byte` (`SUPPRESS WHEN ALL`).
    WhenAllByte(u8),
    /// Suppress index entry when the assembled key equals this exact byte sequence (`SUPPRESS WHEN lit`).
    WhenExactBytes(Vec<u8>),
}

/// Explicit per-key `COLLATING SEQUENCE OF <key> IS <alphabet>` override in HIR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum HirKeyCollationOverride {
    /// No per-key override declared; inherit the connector's file-level collating sequence.
    #[default]
    InheritFile,
    /// Explicit `ASCII` / `NATIVE` identity byte order (`0..=255`).
    NativeAscii,
    /// Explicit `EBCDIC` byte order (`Cp1140`).
    Ebcdic,
    /// Explicit `SPECIAL-NAMES. ALPHABET` index into `HirProgram::alphabets`.
    Alphabet(usize),
}

/// Resolved `ALTERNATE RECORD KEY` layout on a [`HirFileConnector`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirAltKeySpec {
    /// Optional synthetic split-key alias symbol (`KEY IS split-name = ...` / `SOURCE IS ...`).
    pub split_name: Option<SymbolId>,
    /// Declared key `DataItemId`s.
    pub key_items: Vec<DataItemId>,
    /// Contiguous or split key byte segments within the `FD` record area.
    pub segments: Vec<HirKeySegment>,
    /// Duplicate-key admission policy.
    pub duplicates: HirDuplicateKeyPolicy,
    /// Optional sparse-index suppression rule.
    pub suppression: Option<HirAltKeySuppression>,
    /// Optional per-key `COLLATING SEQUENCE` override.
    pub collating_override: HirKeyCollationOverride,
}

/// Connector-level `LOCK MODE` in HIR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirFileLockMode {
    /// Default lock behavior.
    Default,
    /// `LOCK MODE IS MANUAL`.
    Manual,
    /// `LOCK MODE IS AUTOMATIC`.
    Automatic,
    /// `LOCK MODE IS EXCLUSIVE`.
    Exclusive,
}

/// Connector-level `SHARING WITH` mode in HIR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirFileSharingMode {
    /// `SHARING WITH ALL OTHER`.
    AllOther,
    /// `SHARING WITH NO OTHER`.
    NoOther,
    /// `SHARING WITH READ ONLY`.
    ReadOnly,
}

/// Printer / line-advancing framing mode on a `SEQUENTIAL` [`HirFileConnector`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirPrintAdvancingMode {
    /// Unframed binary fixed/variable sequential records.
    RawBinary,
    /// Line-advancing sequential file (`ASSIGN TO PRINTER`, `LINAGE`, or `WRITE ... ADVANCING`).
    LineAdvancing,
}

/// Static literal or dynamic data-item parameter inside a [`HirLinageClause`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirLinageParam {
    /// Compile-time integer line count.
    Static(u32),
    /// Runtime integer data item evaluated at `OPEN` / page boundary.
    Dynamic(DataItemId),
}

/// Resolved `LINAGE` logical page layout on an `FD` [`HirFileConnector`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HirLinageClause {
    /// `LINAGE IS n LINES` page body count.
    pub body: HirLinageParam,
    /// Optional `WITH FOOTING AT f` footing start line.
    pub footing: Option<HirLinageParam>,
    /// Optional `LINES AT TOP t` top margin count.
    pub top: Option<HirLinageParam>,
    /// Optional `LINES AT BOTTOM b` bottom margin count.
    pub bottom: Option<HirLinageParam>,
    /// Associated `LINAGE-COUNTER` special-register [`DataItemId`].
    pub counter_item: DataItemId,
}

/// Explicit `-ffile-format=<mf|gc>` override on a [`HirFileConnector`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum HirFileFormatOverride {
    /// Inherit file format from the active COBOL dialect.
    #[default]
    DefaultDialect,
    /// Explicit Micro Focus file format (`-ffile-format=mf`).
    MicroFocus,
    /// Explicit `GnuCOBOL` GC-ISAM file format (`-ffile-format=gc`).
    GcIsam,
    /// ANS X3.23-1974 (`-std=cobol74`) `FILE STATUS` profile (`00`/`10`/`30`/`9x`).
    Cobol74,
}

/// Resolved `SELECT` + `FD`/`SD` file connector in HIR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirFileConnector {
    /// Unique file connector handle within the owning `HirProgram`.
    pub id: FileConnectorId,
    /// Internal file connector symbol.
    pub name: SymbolId,
    /// `FD` vs `SD` connector kind.
    pub kind: HirConnectorKind,
    /// Unit-owned vs `IS EXTERNAL` run-unit sharing identity.
    pub sharing: HirConnectorSharing,
    /// Canonical `FileConnectorId` in this unit sharing the same `SAME RECORD AREA` buffer.
    pub record_area_group: FileConnectorId,
    /// File organization (`Sequential`, `LineSequential`, `Relative`, `Indexed`).
    pub organization: HirFileOrganization,
    /// File access mode (`Sequential`, `Random`, `Dynamic`).
    pub access_mode: HirFileAccessMode,
    /// `SELECT OPTIONAL` vs required.
    pub optionality: HirFileOptionality,
    /// Resolved `ASSIGN TO` specification.
    pub assign: HirAssignSpec,
    /// Fixed vs variable record format.
    pub record_format: HirRecordFormat,
    /// Minimum record byte size (`>= 1` when records exist).
    pub min_record_bytes: u32,
    /// Maximum record byte size across associated `01` records.
    pub max_record_bytes: u32,
    /// Optional `RECORD IS VARYING ... DEPENDING ON` length item.
    pub depending_on_item: Option<DataItemId>,
    /// Associated `01` record `DataItemId`s.
    pub records: Vec<DataItemId>,
    /// Optional resolved `FILE STATUS` `DataItemId`.
    pub status_item: Option<DataItemId>,
    /// Optional resolved secondary status `DataItemId`.
    pub secondary_status_item: Option<DataItemId>,
    /// Optional resolved `RELATIVE KEY` `DataItemId`.
    pub relative_key_item: Option<DataItemId>,
    /// Optional synthetic split-key alias symbol on the primary `RECORD KEY`.
    pub primary_split_name: Option<SymbolId>,
    /// Optional resolved primary `RECORD KEY` `DataItemId`s.
    pub primary_key_items: Vec<DataItemId>,
    /// Resolved primary key byte segments within the `FD` record area.
    pub primary_key_segments: Vec<HirKeySegment>,
    /// Resolved `ALTERNATE RECORD KEY` specifications.
    pub alternate_keys: Vec<HirAltKeySpec>,
    /// Connector-level `LOCK MODE`.
    pub lock_mode: HirFileLockMode,
    /// Batched `LOCK MODE ... WITH MASS-UPDATE` / `WITH BULK-ADDITION` hint.
    pub lock_batch_hint: FileLockBatchHint,
    /// Optional connector-level `SHARING WITH` mode.
    pub sharing_mode: Option<HirFileSharingMode>,
    /// `PADDING CHARACTER` byte (`b' '` by default).
    pub padding_byte: u8,
    /// Raw binary vs line-advancing sequential framing.
    pub print_mode: HirPrintAdvancingMode,
    /// Optional `LINAGE` logical page configuration.
    pub linage: Option<HirLinageClause>,
    /// Optional `COLLATING SEQUENCE` index into `HirProgram::alphabets`.
    pub collating_alphabet: Option<usize>,
    /// Optional per-key `COLLATING SEQUENCE` override on the primary `RECORD KEY`.
    pub primary_collating_override: HirKeyCollationOverride,
    /// Optional `-ffile-format=<mf|gc>` CLI/config override.
    pub file_format_override: HirFileFormatOverride,
    /// Source span.
    pub span: SourceSpan,
}

impl ExceptionCheckMask {
    /// Empty check mask (no extra `EC-*` checks active).
    pub const NONE: Self = Self(0);
    /// Subscript bounds checking (`EC-BOUND-SUBSCRIPT`).
    pub const BOUND_SUBSCRIPT: Self = Self(1 << 0);
    /// `OCCURS DEPENDING ON` range checking (`EC-BOUND-ODO`).
    pub const BOUND_ODO: Self = Self(1 << 1);
    /// Reference modification bounds checking (`EC-BOUND-REF-MOD`).
    pub const BOUND_REF_MOD: Self = Self(1 << 2);
    /// Size overflow/zero-divide checking (`EC-SIZE-*`).
    pub const SIZE_ERROR: Self = Self(1 << 3);
    /// Fatal `libcob` bounds-violation abort (`-debug`, `-fec=bound*`, `$SET BOUND`/`SSRANGE`).
    pub const BOUND_FATAL: Self = Self(1 << 4);
    /// Validate subscripts against static `OCCURS` maximum instead of dynamic `ODO` (`-fsubscript-check=max`).
    pub const SUBSCRIPT_MAX_STATIC: Self = Self(1 << 5);
    /// Permit zero-length reference modifications (`X(off:0)`) under `EC-BOUND-REF-MOD`.
    pub const REF_MOD_ZERO_OK: Self = Self(1 << 6);
    /// Use static `PICTURE L` maximum byte length instead of dynamic `DEPENDING ON` (`LENGTH OF` / `MOVE CORRESPONDING`).
    pub const STATIC_PIC_L_LEN: Self = Self(1 << 7);
    /// IBM mainframe byte-by-byte forward `MVC` overlap (`-fmove-ibm`).
    pub const MOVE_IBM: Self = Self(1 << 8);
    /// Micro Focus `$SET SSRANGE"1"` group-remaining reference-modification bound allowance.
    pub const REF_MOD_GROUP_BOUNDS: Self = Self(1 << 9);
    /// Receiving-place write flag for ISO-2014 `OCCURS DYNAMIC` automatic capacity expansion.
    pub const DYN_TABLE_WRITE: Self = Self(1 << 10);

    /// Creates a mask from raw bit flags.
    ///
    /// # Arguments
    ///
    /// * `bits` - Raw bitfield value.
    #[must_use]
    pub const fn from_bits(bits: u32) -> Self {
        Self(bits)
    }

    /// Returns the raw `u32` bitmask.
    #[must_use]
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Returns the bitwise union of `self` and `other`.
    ///
    /// # Arguments
    ///
    /// * `other` - Additional check mask bits to enable.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Returns `self` with all bits in `other` cleared.
    ///
    /// # Arguments
    ///
    /// * `other` - Mask bits to clear.
    #[must_use]
    pub const fn without(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    /// Returns `true` if all bits in `flag` are set in `self`.
    ///
    /// # Arguments
    ///
    /// * `flag` - Mask flag(s) to test.
    #[must_use]
    pub const fn contains(self, flag: Self) -> bool {
        (self.0 & flag.0) == flag.0
    }
}

/// Resolved 1-based reference-modification slice on a [`HirPlace`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirRefMod {
    /// 1-based start offset expression.
    pub offset: Box<HirExpr>,
    /// Optional slice length expression.
    pub length: Option<Box<HirExpr>>,
}

/// Fully symbol-resolved addressable storage reference (`HirPlace`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HirPlace {
    /// Resolved target [`DataItemId`].
    pub item: DataItemId,
    /// Static byte offset of `item`.
    pub static_offset: ByteOffset,
    /// Resolved 1-based subscript expressions paired with static byte strides.
    pub subscripts: Vec<(HirExpr, u32)>,
    /// Optional 1-based `(offset : [length])` reference modification.
    pub refmod: Option<HirRefMod>,
    /// Effective [`HirType`] after subscripting / reference modification.
    pub effective_ty: HirType,
    /// Active runtime exception check mask at this access site.
    pub check_mask: ExceptionCheckMask,
    /// Source span.
    pub span: SourceSpan,
}

/// Explicit sign status of a decimal literal in [`HirConstValue::Decimal`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirDecimalSign {
    /// No explicit sign on `DecimalLit`, or sign already embedded in `IntegerLit` text.
    UnsignedOrEmbedded,
    /// Explicit leading `+` on `DecimalLit`.
    Positive,
    /// Explicit leading `-` on `DecimalLit`.
    Negative,
}

/// Compile-time constant / literal value in HIR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HirConstValue {
    /// Decoded raw alphanumeric/hex/EBCDIC byte string.
    Bytes(Vec<u8>),
    /// `NATIONAL` (`N"..."` / `NX"..."`) UTF-16BE byte sequence.
    NationalBytes(Vec<u8>),
    /// `UTF-8` (`U"..."` / `UX"..."`) UTF-8 byte sequence.
    Utf8Bytes(Vec<u8>),
    /// Interned integer/decimal literal text + scale (`0` for integer).
    Decimal {
        /// Signed or unsigned digit string symbol.
        text: SymbolId,
        /// Decimal scale.
        scale: ScaleFactor,
        /// Explicit decimal literal sign qualifier.
        sign: HirDecimalSign,
    },
    /// Interned floating-point literal symbol.
    Float(SymbolId),
    /// Figurative fill kind (`Zero`, `Space`, `High`, `Low`, `Quote`, `Null`, `AllBytes`).
    Figurative(HirFigurative),
}

/// Canonical figurative constant in HIR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HirFigurative {
    /// `ZERO`.
    Zero,
    /// `SPACE`.
    Space,
    /// `HIGH-VALUE`.
    HighValue,
    /// `LOW-VALUE`.
    LowValue,
    /// `QUOTE`.
    Quote,
    /// `NULL`.
    Null,
    /// `ALL <bytes>`.
    All(Vec<u8>),
}

/// Binary arithmetic/string operator in [`HirExpr::Binary`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HirBinOp {
    /// Addition (`+`).
    Add,
    /// Subtraction (`-`).
    Sub,
    /// Multiplication (`*`).
    Mul,
    /// Division (`/`).
    Div,
    /// Exponentiation (`**`).
    Pow,
    /// String concatenation (`&`).
    Concat,
    /// Bitwise `B-AND`.
    BitAnd,
    /// Bitwise `B-OR`.
    BitOr,
    /// Bitwise `B-XOR`.
    BitXor,
    /// Bitwise logical left shift (`B-LEFT` / `B-SHIFT-L`).
    BitShiftLeft,
    /// Bitwise logical right shift (`B-RIGHT` / `B-SHIFT-R`).
    BitShiftRight,
    /// Bitwise circular left rotate (`B-SHIFT-LC`).
    BitRotateLeft,
    /// Bitwise circular right rotate (`B-SHIFT-RC`).
    BitRotateRight,
}

/// Resolved expression node in HIR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HirExpr {
    /// Read from a resolved storage [`HirPlace`].
    Place(HirPlace),
    /// Address of a storage [`HirPlace`] (`ADDRESS OF x`).
    AddressOf(HirPlace),
    /// Byte/character length of a storage [`HirPlace`] (`LENGTH OF x`).
    LengthOf(HirPlace),
    /// Literal or compile-time constant.
    Const {
        /// Constant payload.
        value: HirConstValue,
        /// Source span.
        span: SourceSpan,
    },
    /// Unary negation (`-expr`).
    Neg(Box<Self>),
    /// Binary arithmetic or concatenation (`lhs op rhs`).
    Binary {
        /// Operator.
        op: HirBinOp,
        /// Left operand.
        lhs: Box<Self>,
        /// Right operand.
        rhs: Box<Self>,
        /// Source span.
        span: SourceSpan,
    },
    /// Intrinsic or User-Defined Function call.
    CallFunction {
        /// Function symbol.
        name: SymbolId,
        /// Lowered argument expressions.
        args: Vec<Self>,
        /// Source span.
        span: SourceSpan,
    },
    /// Fully typechecked Milestone M12 intrinsic or `FUNCTION-ID` call (`ALL` slices, keywords, refmod).
    M12Call(Box<HirM12FunctionCall>),
    /// Milestone M20 OO `SELF` reference or inline `receiver::"method"(...)` invocation.
    M20(Box<HirM20Expr>),
}
