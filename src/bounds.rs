//! Validated COBOL numeric, level, and exit-status domain newtypes.

#![deny(clippy::indexing_slicing)]

use crate::error::{CoblangError, Result};

/// Strongly-typed, invariant-validated COBOL Data Division level number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LevelNumber {
    /// Record/group/elementary hierarchy level (`01`..=`49`).
    Hierarchy(
        /// Validated hierarchy level in `1..=49`.
        u8,
    ),
    /// Level `66` (`RENAMES` aliasing entry).
    Renames66,
    /// Level `77` (independent elementary item).
    Independent77,
    /// Level `78` (compile-time named constant extension).
    Constant78,
    /// Level `88` (condition-name entry).
    Condition88,
}

impl LevelNumber {
    /// Validates and classifies a raw COBOL level integer (`1..=49`, `66`, `77`, `78`, or `88`).
    ///
    /// # Arguments
    ///
    /// * `raw` - Parsed unsigned integer level indicator.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `raw` is not a valid COBOL level number.
    pub fn parse(raw: u8) -> Result<Self> {
        match raw {
            1..=49 => Ok(Self::Hierarchy(raw)),
            66 => Ok(Self::Renames66),
            77 => Ok(Self::Independent77),
            78 => Ok(Self::Constant78),
            88 => Ok(Self::Condition88),
            invalid => Err(CoblangError::InvalidDomainValue {
                domain_type: "LevelNumber",
                value: invalid.to_string(),
                reason: String::from("expected 01..=49, 66, 77, 78, or 88"),
            }),
        }
    }

    /// Returns the numeric representation (`1..=88`) of this [`LevelNumber`].
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        match self {
            Self::Hierarchy(n) => n,
            Self::Renames66 => 66,
            Self::Independent77 => 77,
            Self::Constant78 => 78,
            Self::Condition88 => 88,
        }
    }
}

/// Validated decimal digit count (`1..=38`) for a COBOL numeric `PICTURE` or intermediate item.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DigitCount(
    /// Validated decimal digit count in `1..=38`.
    u8,
);

impl DigitCount {
    /// Minimum valid single decimal digit count (`1`).
    pub const ONE: Self = Self(1);

    /// Maximum supported decimal digits across ISO COBOL 2023, `GnuCOBOL`, and `gcobol` (`38`).
    pub const MAX_ISO_DIGITS: u8 = 38;

    /// Classic ANSI COBOL-85 numeric `PICTURE` digit limit (`18`).
    pub const MAX_COBOL85_DIGITS: u8 = 18;

    /// Constructs a validated [`DigitCount`] in `1..=38`.
    ///
    /// # Arguments
    ///
    /// * `raw` - Total decimal digit positions (`0` and `> 38` are rejected).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `raw == 0` or `raw > 38`.
    pub fn try_new(raw: u8) -> Result<Self> {
        if (1..=Self::MAX_ISO_DIGITS).contains(&raw) {
            Ok(Self(raw))
        } else {
            Err(CoblangError::InvalidDomainValue {
                domain_type: "DigitCount",
                value: raw.to_string(),
                reason: String::from("COBOL numeric digit count must be in 1..=38"),
            })
        }
    }

    /// Validates this [`DigitCount`] against a dialect-specific maximum digit limit.
    ///
    /// # Arguments
    ///
    /// * `max_digits` - Dialect maximum allowed `PICTURE` digits (e.g., `18` or `38`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `self.get() > max_digits`.
    pub fn validate_for_dialect(self, max_digits: u8) -> Result<Self> {
        if self.0 <= max_digits {
            Ok(self)
        } else {
            Err(CoblangError::InvalidDomainValue {
                domain_type: "DigitCount",
                value: self.0.to_string(),
                reason: format!("exceeds dialect maximum of {max_digits} digits"),
            })
        }
    }

    /// Returns the underlying `1..=38` digit count.
    #[must_use]
    pub const fn get(self) -> u8 {
        self.0
    }
}

/// Validated signed decimal scale factor (`-38..=38`, where positive counts fractional digits).
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ScaleFactor(
    /// Signed decimal scale factor in `-38..=38`.
    i16,
);

impl ScaleFactor {
    /// Zero fractional scaling (`0`).
    pub const ZERO: Self = Self(0);

    /// Minimum allowed `P` scaling factor (`-38`).
    pub const MIN_SCALE: i16 = -38;

    /// Maximum allowed fractional/`P` scaling factor (`38`).
    pub const MAX_SCALE: i16 = 38;

    /// Constructs a validated [`ScaleFactor`] within `-38..=38`.
    ///
    /// # Arguments
    ///
    /// * `raw` - Signed decimal scale (`PIC 9V99` -> `2`, `PIC 99P` -> `-1`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `raw` lies outside `-38..=38`.
    pub fn try_new(raw: i16) -> Result<Self> {
        if (Self::MIN_SCALE..=Self::MAX_SCALE).contains(&raw) {
            Ok(Self(raw))
        } else {
            Err(CoblangError::InvalidDomainValue {
                domain_type: "ScaleFactor",
                value: raw.to_string(),
                reason: String::from("COBOL decimal scale factor must be in -38..=38"),
            })
        }
    }

    /// Returns the signed `i16` scale factor.
    #[must_use]
    pub const fn get(self) -> i16 {
        self.0
    }
}

/// Strongly-typed process exit code returned by `coblang` compiler and runtime entry points.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CobolExitCode(
    /// Raw process exit status byte.
    u8,
);

impl CobolExitCode {
    /// Successful compilation or program execution (`0`).
    pub const SUCCESS: Self = Self(0);

    /// Compilation, runtime, or CLI failure (`1`).
    pub const ERROR: Self = Self(1);

    /// Deterministic scaffold/incremental unimplemented feature status (`78` / `EX_CONFIG`).
    pub const UNIMPLEMENTED: Self = Self(78);

    /// Wraps a raw `u8` exit status code.
    ///
    /// # Arguments
    ///
    /// * `code` - Raw process exit status byte.
    #[must_use]
    pub const fn new(code: u8) -> Self {
        Self(code)
    }

    /// Returns the underlying `u8` status byte.
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        self.0
    }
}

/// Canonical ISO COBOL two-character `FILE STATUS` classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FileStatusKind {
    /// `"00"` — Successful completion.
    Success00,
    /// `"02"` — Successful completion with duplicate alternate key detected/created.
    SuccessDuplicateKey02,
    /// `"04"` — Record read length differed from fixed FD bounds.
    SuccessRecordLengthMismatch04,
    /// `"05"` — `OPEN` / `CLOSE` on `OPTIONAL` non-existent file.
    SuccessOptionalFile05,
    /// `"07"` — `CLOSE` `NO REWIND` / `REEL` on non-reel medium.
    SuccessNonReel07,
    /// `"10"` — End-of-file (`AT END`) reached on sequential `READ`.
    AtEnd10,
    /// `"14"` — Sequential `READ` relative key exceeded `RELATIVE KEY` digit capacity.
    RelativeKeyOverflow14,
    /// `"21"` — Primary key sequence error or illegal primary key mutation on `REWRITE`.
    InvalidKeySequence21,
    /// `"22"` — Attempt to write duplicate primary or unique alternate/relative key.
    DuplicateKey22,
    /// `"23"` — Record not found for specified key on `READ` / `START` / `DELETE` / `REWRITE`.
    RecordNotFound23,
    /// `"24"` — Disk/boundary overflow on `RELATIVE` or `INDEXED` write.
    BoundaryViolation24,
    /// `"30"` — Permanent I/O error.
    PermanentError30,
    /// `"34"` — Sequential boundary violation.
    SequentialBoundary34,
    /// `"35"` — `OPEN INPUT` / `I-O` / `EXTEND` on missing non-`OPTIONAL` file.
    FileNotFound35,
    /// `"37"` — `OPEN` mode unsupported by device/permissions.
    OpenPermissionDenied37,
    /// `"38"` — `OPEN` attempted on file previously closed `WITH LOCK`.
    ClosedWithLock38,
    /// `"39"` — File attribute conflict between FD declaration and physical file header.
    AttributeConflict39,
    /// `"41"` — `OPEN` attempted on an already open file connector.
    AlreadyOpen41,
    /// `"42"` — `CLOSE` attempted on a file connector that is not open.
    NotOpenOnClose42,
    /// `"43"` — `REWRITE` or `DELETE` in sequential mode without prior successful `READ`.
    NoPriorRead43,
    /// `"44"` — Record length boundary violation on `WRITE` / `REWRITE`.
    RewriteLengthMismatch44,
    /// `"46"` — Sequential `READ` attempted after prior `AT END` (`"10"`) or failed `READ`/`START`.
    ReadBeyondEnd46,
    /// `"47"` — `READ` or `START` attempted on file not opened `INPUT` or `I-O`.
    ReadWrongOpenMode47,
    /// `"48"` — `WRITE` attempted on file not opened `OUTPUT`, `I-O`, or `EXTEND`.
    WriteWrongOpenMode48,
    /// `"49"` — `REWRITE` or `DELETE` attempted on file not opened `I-O`.
    RewriteDeleteWrongOpenMode49,
    /// `"51"` — Record locked by another file connector.
    RecordLocked51,
    /// `"61"` — File sharing conflict (`LOCK MODE EXCLUSIVE`).
    FileSharingConflict61,
    /// `"91"` — Runtime/OS implementation-defined file error.
    ImplementationDefined91,
}

impl FileStatusKind {
    /// All canonical [`FileStatusKind`] variants in ascending status-code order.
    pub const ALL: &'static [Self] = &[
        Self::Success00,
        Self::SuccessDuplicateKey02,
        Self::SuccessRecordLengthMismatch04,
        Self::SuccessOptionalFile05,
        Self::SuccessNonReel07,
        Self::AtEnd10,
        Self::RelativeKeyOverflow14,
        Self::InvalidKeySequence21,
        Self::DuplicateKey22,
        Self::RecordNotFound23,
        Self::BoundaryViolation24,
        Self::PermanentError30,
        Self::SequentialBoundary34,
        Self::FileNotFound35,
        Self::OpenPermissionDenied37,
        Self::ClosedWithLock38,
        Self::AttributeConflict39,
        Self::AlreadyOpen41,
        Self::NotOpenOnClose42,
        Self::NoPriorRead43,
        Self::RewriteLengthMismatch44,
        Self::ReadBeyondEnd46,
        Self::ReadWrongOpenMode47,
        Self::WriteWrongOpenMode48,
        Self::RewriteDeleteWrongOpenMode49,
        Self::RecordLocked51,
        Self::FileSharingConflict61,
        Self::ImplementationDefined91,
    ];

    /// Converts this [`FileStatusKind`] into its two-byte ASCII [`FileStatusCode`].
    #[must_use]
    pub const fn code(self) -> FileStatusCode {
        let bytes = match self {
            Self::Success00 => *b"00",
            Self::SuccessDuplicateKey02 => *b"02",
            Self::SuccessRecordLengthMismatch04 => *b"04",
            Self::SuccessOptionalFile05 => *b"05",
            Self::SuccessNonReel07 => *b"07",
            Self::AtEnd10 => *b"10",
            Self::RelativeKeyOverflow14 => *b"14",
            Self::InvalidKeySequence21 => *b"21",
            Self::DuplicateKey22 => *b"22",
            Self::RecordNotFound23 => *b"23",
            Self::BoundaryViolation24 => *b"24",
            Self::PermanentError30 => *b"30",
            Self::SequentialBoundary34 => *b"34",
            Self::FileNotFound35 => *b"35",
            Self::OpenPermissionDenied37 => *b"37",
            Self::ClosedWithLock38 => *b"38",
            Self::AttributeConflict39 => *b"39",
            Self::AlreadyOpen41 => *b"41",
            Self::NotOpenOnClose42 => *b"42",
            Self::NoPriorRead43 => *b"43",
            Self::RewriteLengthMismatch44 => *b"44",
            Self::ReadBeyondEnd46 => *b"46",
            Self::ReadWrongOpenMode47 => *b"47",
            Self::WriteWrongOpenMode48 => *b"48",
            Self::RewriteDeleteWrongOpenMode49 => *b"49",
            Self::RecordLocked51 => *b"51",
            Self::FileSharingConflict61 => *b"61",
            Self::ImplementationDefined91 => *b"91",
        };
        FileStatusCode(bytes)
    }
}

/// Two-character ASCII `FILE STATUS` value (`[u8; 2]`, e.g. `b"00"`, `b"35"`).
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FileStatusCode(
    /// Two printable non-space ASCII status bytes.
    [u8; 2],
);

impl FileStatusCode {
    /// Constructs a [`FileStatusCode`] from its strongly-typed [`FileStatusKind`] classification.
    ///
    /// # Arguments
    ///
    /// * `kind` - Canonical ISO COBOL file status classification.
    #[must_use]
    pub const fn from_kind(kind: FileStatusKind) -> Self {
        kind.code()
    }

    /// Constructs a validated two-character ASCII [`FileStatusCode`].
    ///
    /// # Arguments
    ///
    /// * `bytes` - Two printable non-space ASCII status characters (`0x21..=0x7E`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if either byte is not printable non-space ASCII.
    pub fn try_from_ascii(bytes: [u8; 2]) -> Result<Self> {
        let [first, second] = bytes;
        if first.is_ascii_graphic() && second.is_ascii_graphic() {
            Ok(Self(bytes))
        } else {
            Err(CoblangError::InvalidDomainValue {
                domain_type: "FileStatusCode",
                value: format!("{bytes:?}"),
                reason: String::from("FILE STATUS bytes must be printable non-space ASCII"),
            })
        }
    }

    /// Classifies this two-character code into a canonical [`FileStatusKind`], if recognized.
    #[must_use]
    pub const fn kind(self) -> Option<FileStatusKind> {
        match u16::from_be_bytes(self.0) {
            0x3030 => Some(FileStatusKind::Success00),
            0x3032 => Some(FileStatusKind::SuccessDuplicateKey02),
            0x3034 => Some(FileStatusKind::SuccessRecordLengthMismatch04),
            0x3035 => Some(FileStatusKind::SuccessOptionalFile05),
            0x3037 => Some(FileStatusKind::SuccessNonReel07),
            0x3130 => Some(FileStatusKind::AtEnd10),
            0x3134 => Some(FileStatusKind::RelativeKeyOverflow14),
            0x3231 => Some(FileStatusKind::InvalidKeySequence21),
            0x3232 => Some(FileStatusKind::DuplicateKey22),
            0x3233 => Some(FileStatusKind::RecordNotFound23),
            0x3234 => Some(FileStatusKind::BoundaryViolation24),
            0x3330 => Some(FileStatusKind::PermanentError30),
            0x3334 => Some(FileStatusKind::SequentialBoundary34),
            0x3335 => Some(FileStatusKind::FileNotFound35),
            0x3337 => Some(FileStatusKind::OpenPermissionDenied37),
            0x3338 => Some(FileStatusKind::ClosedWithLock38),
            0x3339 => Some(FileStatusKind::AttributeConflict39),
            0x3431 => Some(FileStatusKind::AlreadyOpen41),
            0x3432 => Some(FileStatusKind::NotOpenOnClose42),
            0x3433 => Some(FileStatusKind::NoPriorRead43),
            0x3434 => Some(FileStatusKind::RewriteLengthMismatch44),
            0x3436 => Some(FileStatusKind::ReadBeyondEnd46),
            0x3437 => Some(FileStatusKind::ReadWrongOpenMode47),
            0x3438 => Some(FileStatusKind::WriteWrongOpenMode48),
            0x3439 => Some(FileStatusKind::RewriteDeleteWrongOpenMode49),
            0x3531 => Some(FileStatusKind::RecordLocked51),
            0x3631 => Some(FileStatusKind::FileSharingConflict61),
            0x3931 => Some(FileStatusKind::ImplementationDefined91),
            _ => None,
        }
    }

    /// Returns the raw two-byte ASCII status array.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 2] {
        &self.0
    }

    /// Returns the status as a two-character `&str`.
    #[must_use]
    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.0).unwrap_or("91")
    }

    /// Returns `true` when this status indicates successful completion (`'0'` first byte).
    #[must_use]
    pub const fn is_success(self) -> bool {
        let [hi, _] = self.0;
        hi == b'0'
    }
}

/// Strongly-typed compiler or test-runner resource budget classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResourceLimitKind {
    /// Maximum nested `COPY` inclusion depth.
    CopyDepth,
    /// Maximum preprocessed or `REPLACE`-expanded token stream length.
    ExpandedTokens,
    /// Maximum parser cursor operations per compilation group.
    ParseSteps,
    /// Maximum recursive-descent expression, condition, or statement nesting depth.
    ParseRecursionDepth,
    /// Maximum expanded `PICTURE` character positions.
    PictureLength,
    /// Maximum captured subprocess output bytes per stream.
    SubprocessOutputBytes,
}

impl ResourceLimitKind {
    /// All [`ResourceLimitKind`] variants in canonical order.
    pub const ALL: &'static [Self] = &[
        Self::CopyDepth,
        Self::ExpandedTokens,
        Self::ParseSteps,
        Self::ParseRecursionDepth,
        Self::PictureLength,
        Self::SubprocessOutputBytes,
    ];

    /// Returns the canonical diagnostic identifier for this [`ResourceLimitKind`].
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CopyDepth => "copy-depth",
            Self::ExpandedTokens => "expanded-tokens",
            Self::ParseSteps => "parse-steps",
            Self::ParseRecursionDepth => "parse-recursion-depth",
            Self::PictureLength => "picture-length",
            Self::SubprocessOutputBytes => "subprocess-output-bytes",
        }
    }
}

/// Validated byte capacity (`64..=1_048_576`) for slab-buffered `SEQUENTIAL` and `LINE SEQUENTIAL` I/O.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct IoSlabCapacity(
    /// Validated buffer byte length in `64..=1_048_576`.
    usize,
);

impl IoSlabCapacity {
    /// Minimum allowed slab size (`64` bytes, enabling deterministic small-slab boundary testing).
    pub const MIN_BYTES: usize = 64;

    /// Maximum allowed slab size (`1_048_576` bytes = `1 MiB`).
    pub const MAX_BYTES: usize = 1_048_576;

    /// Default `64 KiB` (`65_536`-byte) slab capacity used for high-throughput sequential file I/O.
    pub const DEFAULT_64_KIB: Self = Self(65_536);

    /// Validates and constructs an [`IoSlabCapacity`] in `64..=1_048_576`.
    ///
    /// # Arguments
    ///
    /// * `bytes` - Requested read or write slab byte capacity.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `bytes` lies outside `64..=1_048_576`.
    pub fn try_new(bytes: usize) -> Result<Self> {
        if (Self::MIN_BYTES..=Self::MAX_BYTES).contains(&bytes) {
            Ok(Self(bytes))
        } else {
            Err(CoblangError::InvalidDomainValue {
                domain_type: "IoSlabCapacity",
                value: bytes.to_string(),
                reason: String::from("I/O slab byte capacity must be in 64..=1048576"),
            })
        }
    }

    /// Returns the validated slab byte capacity.
    #[must_use]
    pub const fn get(self) -> usize {
        self.0
    }
}

/// Validated byte length (`1..=32`) for a `COMP-3` / `PACKED-DECIMAL` / `COMP-6` BCD storage slice.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PackedByteLen(
    /// Validated packed BCD storage width in `1..=32` bytes.
    u8,
);

impl PackedByteLen {
    /// Minimum packed BCD byte width (`1` byte = `1` digit + sign nibble).
    pub const MIN_BYTES: u8 = 1;

    /// Maximum packed BCD byte width (`32` bytes = up to `63` digits + sign nibble).
    pub const MAX_BYTES: u8 = 32;

    /// Maximum standard signed `COMP-3` byte width whose `2 * bytes - 1` digits (`<= 37`) fit inside signed `i128`.
    pub const MAX_I128_BYTES: u8 = 19;

    /// Validates and constructs a [`PackedByteLen`] in `1..=32`.
    ///
    /// # Arguments
    ///
    /// * `bytes` - Packed BCD storage byte length.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `bytes == 0` or `bytes > 32`.
    pub fn try_new(bytes: u8) -> Result<Self> {
        if (Self::MIN_BYTES..=Self::MAX_BYTES).contains(&bytes) {
            Ok(Self(bytes))
        } else {
            Err(CoblangError::InvalidDomainValue {
                domain_type: "PackedByteLen",
                value: bytes.to_string(),
                reason: String::from("packed BCD byte length must be in 1..=32"),
            })
        }
    }

    /// Returns the underlying `1..=32` byte count.
    #[must_use]
    pub const fn get(self) -> u8 {
        self.0
    }

    /// Returns the maximum standard `COMP-3` decimal digit capacity (`2 * bytes - 1`).
    #[must_use]
    pub const fn max_decimal_digits(self) -> u8 {
        self.0.saturating_mul(2).saturating_sub(1)
    }

    /// Returns `true` when `2 * bytes - 1 <= 37`, guaranteeing every representable signed BCD integer fits in `i128`.
    #[must_use]
    pub const fn fits_in_i128(self) -> bool {
        self.0 <= Self::MAX_I128_BYTES
    }
}

/// Validated strictly positive finite relative runtime ratio ceiling (`coblang / reference_compiler`).
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpeedupRatioCeiling(
    /// Finite upper-bound ratio `> 0.0` (e.g. `1.0` requires `coblang` to be at least as fast as the baseline).
    f64,
);

/// Finite positive values exclude `NaN`, so `PartialEq` forms a total equivalence relation.
impl Eq for SpeedupRatioCeiling {}

impl SpeedupRatioCeiling {
    /// Validates that `max_ratio` is finite and strictly greater than `0.0`.
    ///
    /// # Arguments
    ///
    /// * `max_ratio` - Maximum permitted `coblang / oracle` wall-clock runtime ratio.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `max_ratio` is `NaN`, infinite, or `<= 0.0`.
    pub fn try_new(max_ratio: f64) -> Result<Self> {
        if max_ratio.is_finite() && max_ratio > 0.0 {
            Ok(Self(max_ratio))
        } else {
            Err(CoblangError::InvalidDomainValue {
                domain_type: "SpeedupRatioCeiling",
                value: max_ratio.to_string(),
                reason: String::from("speedup ratio ceiling must be finite and > 0.0"),
            })
        }
    }

    /// Returns the underlying `f64` ratio ceiling.
    #[must_use]
    pub const fn get(self) -> f64 {
        self.0
    }

    /// Returns `true` when `observed_ratio` is non-finite or strictly exceeds `self.get()`.
    ///
    /// # Arguments
    ///
    /// * `observed_ratio` - Measured `coblang / oracle` runtime ratio.
    #[must_use]
    pub fn is_exceeded_by(self, observed_ratio: f64) -> bool {
        !observed_ratio.is_finite() || observed_ratio > self.0
    }
}

/// Validated thread stack reserve size (`65_536..=1_073_741_824` bytes) for PE/COFF executables.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StackReserveBytes(
    /// Validated stack reserve byte count in `64 KiB ..= 1 GiB`.
    u64,
);

impl StackReserveBytes {
    /// Minimum allowed PE stack reserve (`64 KiB` = `65_536` bytes).
    pub const MIN_BYTES: u64 = 65_536;

    /// Maximum allowed PE stack reserve (`1 GiB` = `1_073_741_824` bytes).
    pub const MAX_BYTES: u64 = 1_073_741_824;

    /// Default `8 MiB` (`8_388_608` bytes) PE stack reserve matching Unix default main-thread stack size.
    pub const DEFAULT_8_MIB: Self = Self(8_388_608);

    /// Validates and constructs a [`StackReserveBytes`] value in `64 KiB ..= 1 GiB`.
    ///
    /// # Arguments
    ///
    /// * `bytes` - Requested main-thread stack reserve size in bytes.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `bytes` lies outside `65_536..=1_073_741_824`.
    pub fn try_new(bytes: u64) -> Result<Self> {
        if (Self::MIN_BYTES..=Self::MAX_BYTES).contains(&bytes) {
            Ok(Self(bytes))
        } else {
            Err(CoblangError::InvalidDomainValue {
                domain_type: "StackReserveBytes",
                value: bytes.to_string(),
                reason: String::from("PE stack reserve must be in 65536..=1073741824 bytes"),
            })
        }
    }

    /// Returns the validated stack reserve byte count.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }

    /// Formats the MSVC `/STACK:<bytes>` linker argument string.
    #[must_use]
    pub fn to_msvc_link_arg(self) -> String {
        format!("/STACK:{}", self.0)
    }

    /// Rounds the stack reserve upward to a 64 KiB WebAssembly page multiple (`65_536`-byte alignment,
    /// inherently satisfying the 16-byte WebAssembly shadow-stack ABI alignment).
    #[must_use]
    pub const fn to_wasm_page_aligned_bytes(self) -> u64 {
        let rem = self.0 % WasmMemoryPages::PAGE_SIZE_BYTES;
        if rem == 0 {
            self.0
        } else {
            self.0 + (WasmMemoryPages::PAGE_SIZE_BYTES - rem)
        }
    }

    /// Formats the `wasm-ld` `-z` argument payload (`"stack-size=<page_aligned_bytes>"`).
    #[must_use]
    pub fn to_wasm_ld_z_arg(self) -> String {
        format!("stack-size={}", self.to_wasm_page_aligned_bytes())
    }
}

/// Validated WebAssembly linear-memory initial and maximum page bounds (`64 KiB` per page).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WasmMemoryPages {
    /// Initial linear-memory allocation in `64 KiB` WebAssembly pages (`>= 1`).
    initial_pages: u32,
    /// Maximum linear-memory growth ceiling in `64 KiB` WebAssembly pages (`>= initial_pages`).
    max_pages: u32,
    /// Whether `Memory64` (`wasm64-*`) page ceilings (`> 65_536` pages = `> 4 GiB`) are permitted.
    memory64: bool,
}

impl WasmMemoryPages {
    /// Standard WebAssembly linear-memory page size in bytes (`64 KiB` = `65_536` bytes).
    pub const PAGE_SIZE_BYTES: u64 = 65_536;

    /// Maximum addressable `64 KiB` pages in 32-bit WebAssembly (`65_536` pages = `4 GiB`).
    pub const MAX_WASM32_PAGES: u32 = 65_536;

    /// Curated default ceiling for 64-bit `Memory64` WebAssembly (`262_144` pages = `16 GiB`).
    pub const MAX_WASM64_PAGES: u32 = 262_144;

    /// Default `wasm32` linear-memory bounds (`256` initial pages = `16 MiB`, `16_384` max pages = `1 GiB`),
    /// accommodating an `8 MiB` `--stack-first` shadow stack plus `.data`/`.bss` and dynamic heap.
    pub const DEFAULT_WASM32: Self = Self {
        initial_pages: 256,
        max_pages: 16_384,
        memory64: false,
    };

    /// Default `wasm64` (`Memory64`) linear-memory bounds (`256` initial pages = `16 MiB`, `131_072` max pages = `8 GiB`).
    pub const DEFAULT_WASM64: Self = Self {
        initial_pages: 256,
        max_pages: 131_072,
        memory64: true,
    };

    /// Validates and constructs [`WasmMemoryPages`] for `32`-bit or `64`-bit (`memory64`) WebAssembly.
    ///
    /// # Arguments
    ///
    /// * `initial_pages` - Initial `64 KiB` page count (`>= 1`).
    /// * `max_pages` - Maximum `64 KiB` page count (`initial_pages..=ceiling`).
    /// * `memory64` - `true` when targeting `wasm64-*` (`MAX_WASM64_PAGES`), `false` for `wasm32-*` (`MAX_WASM32_PAGES`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `initial_pages == 0`, `initial_pages > max_pages`,
    /// or `max_pages` exceeds the address-space page ceiling.
    pub fn try_new(initial_pages: u32, max_pages: u32, memory64: bool) -> Result<Self> {
        let ceiling = if memory64 {
            Self::MAX_WASM64_PAGES
        } else {
            Self::MAX_WASM32_PAGES
        };
        if initial_pages == 0 {
            return Err(CoblangError::InvalidDomainValue {
                domain_type: "WasmMemoryPages",
                value: format!("{initial_pages}..={max_pages}"),
                reason: String::from("initial WebAssembly memory pages must be at least 1"),
            });
        }
        if initial_pages > max_pages {
            return Err(CoblangError::InvalidDomainValue {
                domain_type: "WasmMemoryPages",
                value: format!("{initial_pages}..={max_pages}"),
                reason: String::from("initial WebAssembly memory pages must not exceed max_pages"),
            });
        }
        if max_pages > ceiling {
            return Err(CoblangError::InvalidDomainValue {
                domain_type: "WasmMemoryPages",
                value: max_pages.to_string(),
                reason: format!(
                    "max WebAssembly memory pages must not exceed {ceiling} for active address width"
                ),
            });
        }
        Ok(Self {
            initial_pages,
            max_pages,
            memory64,
        })
    }

    /// Returns the validated initial `64 KiB` page count.
    #[must_use]
    pub const fn initial_pages(self) -> u32 {
        self.initial_pages
    }

    /// Returns the validated maximum `64 KiB` page count.
    #[must_use]
    pub const fn max_pages(self) -> u32 {
        self.max_pages
    }

    /// Returns the initial linear-memory byte size (`initial_pages * 65_536`).
    #[must_use]
    pub const fn initial_bytes(self) -> u64 {
        (self.initial_pages as u64) * Self::PAGE_SIZE_BYTES
    }

    /// Returns the maximum linear-memory byte size (`max_pages * 65_536`).
    #[must_use]
    pub const fn max_bytes(self) -> u64 {
        (self.max_pages as u64) * Self::PAGE_SIZE_BYTES
    }

    /// Returns `true` when configured for 64-bit `Memory64` (`wasm64-*`) addressing.
    #[must_use]
    pub const fn is_memory64(self) -> bool {
        self.memory64
    }
}

/// Monotonic 64-bit transaction generation counter (`>= 1`) stored in `COBLISAM` file headers.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WalGeneration(
    /// Non-zero committed transaction generation number.
    u64,
);

impl WalGeneration {
    /// Initial generation assigned when a `COBLISAM` database is formatted (`1`).
    pub const INITIAL: Self = Self(1);

    /// Validates that `raw >= 1` and constructs a [`WalGeneration`].
    ///
    /// # Arguments
    ///
    /// * `raw` - Candidate 64-bit generation counter (`0` is reserved for legacy unversioned headers).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `raw == 0`.
    pub fn try_new(raw: u64) -> Result<Self> {
        if raw >= 1 {
            Ok(Self(raw))
        } else {
            Err(CoblangError::InvalidDomainValue {
                domain_type: "WalGeneration",
                value: raw.to_string(),
                reason: String::from("WAL transaction generation must be >= 1"),
            })
        }
    }

    /// Returns the underlying `u64` generation number.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }

    /// Advances the generation counter by `1`, checking for `u64::MAX` overflow.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `self` is already `u64::MAX`.
    pub fn next_checked(self) -> Result<Self> {
        self.0
            .checked_add(1)
            .map(Self)
            .ok_or_else(|| CoblangError::InvalidDomainValue {
                domain_type: "WalGeneration",
                value: self.0.to_string(),
                reason: String::from("WAL transaction generation overflowed u64::MAX"),
            })
    }
}

/// Validated non-negative POSIX `off_t`-compatible byte-range record lock slot (`0x4000_0000_0000_0000..=i64::MAX`).
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RecordLockSlotOffset(
    /// High-offset 1-byte lock coordinate guaranteed not to overlap physical data pages (`< 4 EiB`) or overflow `i64`.
    u64,
);

impl RecordLockSlotOffset {
    /// Start of the dedicated advisory record-lock byte region (`4 EiB`, well above physical file data).
    pub const LOCK_REGION_BASE: u64 = 0x4000_0000_0000_0000;

    /// Inclusive upper bound fitting signed 64-bit POSIX `off_t` (`0x7FFF_FFFF_FFFF_FFFF`).
    pub const MAX_OFFSET: u64 = i64::MAX as u64;

    /// Bitmask extracting the 62-bit hash displacement added onto [`Self::LOCK_REGION_BASE`].
    const HASH_DISPLACEMENT_MASK: u64 = 0x3FFF_FFFF_FFFF_FFFF;

    /// FNV-1a 64-bit offset basis used for cross-process deterministic key hashing.
    const FNV1A_BASIS: u64 = 0xCBF2_9CE4_8422_2325;

    /// FNV-1a 64-bit prime multiplier.
    const FNV1A_PRIME: u64 = 0x0100_0000_01B3;

    /// Validates that `raw` lies inside `LOCK_REGION_BASE..=MAX_OFFSET`.
    ///
    /// # Arguments
    ///
    /// * `raw` - Candidate byte offset for OS byte-range record locking.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `raw` falls below `LOCK_REGION_BASE` or exceeds `i64::MAX`.
    pub fn try_new(raw: u64) -> Result<Self> {
        if (Self::LOCK_REGION_BASE..=Self::MAX_OFFSET).contains(&raw) {
            Ok(Self(raw))
        } else {
            Err(CoblangError::InvalidDomainValue {
                domain_type: "RecordLockSlotOffset",
                value: format!("{raw:#x}"),
                reason: String::from(
                    "record lock slot offset must lie in 0x4000_0000_0000_0000..=0x7FFF_FFFF_FFFF_FFFF",
                ),
            })
        }
    }

    /// Derives a deterministic cross-process [`RecordLockSlotOffset`] from primary key or slot bytes.
    ///
    /// # Arguments
    ///
    /// * `key_bytes` - Canonical primary-key or big-endian relative-slot byte slice.
    #[must_use]
    pub fn from_key_bytes(key_bytes: &[u8]) -> Self {
        let mut hash = Self::FNV1A_BASIS;
        for &byte in key_bytes {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(Self::FNV1A_PRIME);
        }
        let folded = (hash ^ (hash >> 62)) & Self::HASH_DISPLACEMENT_MASK;
        Self(Self::LOCK_REGION_BASE | folded)
    }

    /// Derives a deterministic [`RecordLockSlotOffset`] for a 1-based relative record number.
    ///
    /// # Arguments
    ///
    /// * `slot_number` - 1-based relative record number.
    #[must_use]
    pub fn from_relative_slot(slot_number: u64) -> Self {
        Self::from_key_bytes(&slot_number.to_be_bytes())
    }

    /// Returns the raw `u64` byte offset.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }

    /// Returns the offset as a non-negative `i64` suitable for POSIX `flock.l_start` (`off_t`).
    #[must_use]
    #[expect(
        clippy::cast_possible_wrap,
        reason = "Invariants guarantee `self.0 <= i64::MAX as u64`."
    )]
    pub const fn as_posix_off_t(self) -> i64 {
        self.0 as i64
    }
}

/// Validated page capacity (`16..=16_384` 4096-byte pages) for `coblang-isam` `CleanPageLruCache`.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CleanPagePoolCapacity(
    /// Maximum cached clean 4096-byte B+Tree pages (`64 KiB..=64 MiB`).
    usize,
);

impl CleanPagePoolCapacity {
    /// Minimum clean-page cache ceiling (`16` pages = `64 KiB`).
    pub const MIN_PAGES: usize = 16;

    /// Maximum clean-page cache ceiling (`16_384` pages = `64 MiB`).
    pub const MAX_PAGES: usize = 16_384;

    /// Compact default ceiling (`64` pages = `256 KiB`) minimizing Peak RSS on small/medium ISAM datasets.
    pub const DEFAULT_COMPACT: Self = Self(64);

    /// Standard ceiling (`256` pages = `1 MiB`) used under `WITH MASS-UPDATE` / `WITH BULK-ADDITION`.
    pub const DEFAULT_MASS_UPDATE: Self = Self(256);

    /// Validates and constructs a [`CleanPagePoolCapacity`] in `16..=16_384`.
    ///
    /// # Arguments
    ///
    /// * `pages` - Maximum number of 4096-byte pages to retain in the clean-page LRU pool.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `pages` lies outside `16..=16_384`.
    pub fn try_new(pages: usize) -> Result<Self> {
        if (Self::MIN_PAGES..=Self::MAX_PAGES).contains(&pages) {
            Ok(Self(pages))
        } else {
            Err(CoblangError::InvalidDomainValue {
                domain_type: "CleanPagePoolCapacity",
                value: pages.to_string(),
                reason: String::from("ISAM clean-page pool capacity must be in 16..=16384 pages"),
            })
        }
    }

    /// Returns the validated maximum page count.
    #[must_use]
    pub const fn get(self) -> usize {
        self.0
    }

    /// Returns the maximum cached payload footprint in bytes (`pages * 4096`).
    #[must_use]
    pub const fn max_bytes(self) -> usize {
        self.0 * 4096
    }
}

/// Validated digit threshold (`1..=38`) above or at which wide decimal division/codec helpers are outlined at `-O1`/`-O2`.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DecimalOutlineDigitThreshold(
    /// Decimal digit count (`1..=38`) triggering module-local helper outlining.
    u8,
);

impl DecimalOutlineDigitThreshold {
    /// Minimum valid decimal digit threshold (`1`).
    pub const MIN_DIGITS: u8 = 1;

    /// Maximum ISO-2023 fixed-point decimal digit threshold (`38`).
    pub const MAX_DIGITS: u8 = 38;

    /// Default `-O1`/`-O2`/`-Os`/`-Oz` threshold (`19` digits: `<= 18` stays inline `i64`; `19..=37` outlines `i128`/`i256` helpers).
    pub const DEFAULT_OUTLINED_O2: Self = Self(19);

    /// Default `-O3`/`-Ofast` threshold (`38` digits: all `1..=37` `FastDecimal` operations inline into hot loops).
    pub const DEFAULT_INLINED_O3: Self = Self(38);

    /// Validates and constructs a [`DecimalOutlineDigitThreshold`] in `1..=38`.
    ///
    /// # Arguments
    ///
    /// * `digits` - Minimum decimal digit count (`1..=38`) to outline into a module-local helper.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `digits == 0` or `digits > 38`.
    pub fn try_new(digits: u8) -> Result<Self> {
        if (Self::MIN_DIGITS..=Self::MAX_DIGITS).contains(&digits) {
            Ok(Self(digits))
        } else {
            Err(CoblangError::InvalidDomainValue {
                domain_type: "DecimalOutlineDigitThreshold",
                value: digits.to_string(),
                reason: String::from("decimal outline digit threshold must be in 1..=38"),
            })
        }
    }

    /// Selects the default [`DecimalOutlineDigitThreshold`] for `opt` (`38` at `-O3`, `19` at `-O0..=-O2`/`-Os`/`-Oz`).
    ///
    /// # Arguments
    ///
    /// * `opt` - Active [`crate::OptimizationLevel`].
    #[must_use]
    pub const fn default_for_opt_level(opt: crate::OptimizationLevel) -> Self {
        match opt {
            crate::OptimizationLevel::O3 => Self::DEFAULT_INLINED_O3,
            crate::OptimizationLevel::O0
            | crate::OptimizationLevel::O1
            | crate::OptimizationLevel::O2
            | crate::OptimizationLevel::Os
            | crate::OptimizationLevel::Oz => Self::DEFAULT_OUTLINED_O2,
        }
    }

    /// Returns the underlying `1..=38` digit threshold.
    #[must_use]
    pub const fn get(self) -> u8 {
        self.0
    }
}
