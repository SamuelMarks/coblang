//! Binary wire codec and ABI dispatch constants shared between `coblang-mlir::lower_m14` and `coblang-rt-abi::fileio_abi`.

use coblang_common::{CoblangError, FileLockBatchHint, Result};
use coblang_hir::{
    HirAltKeySuppression, HirDuplicateKeyPolicy, HirFileAccessMode, HirFileLockMode,
    HirFileOptionality, HirFileOrganization, HirFileSharingMode, HirKeySegment,
    HirPrintAdvancingMode, HirRecordFormat,
};

/// 4-byte magic prefix identifying serialized [`FileConnectorWireSpec`] payloads.
const FILE_WIRE_MAGIC: &[u8; 4] = b"CBFC";

/// Post-I/O ABI return code: normal `0x` completion with no conditional branch.
pub const POST_IO_CONTINUE: i32 = 0;
/// Post-I/O ABI return code: execute inline `AT END` statements.
pub const POST_IO_FIRE_AT_END: i32 = 1;
/// Post-I/O ABI return code: execute inline `NOT AT END` statements.
pub const POST_IO_FIRE_NOT_AT_END: i32 = 2;
/// Post-I/O ABI return code: execute inline `INVALID KEY` / `ON EXCEPTION` statements.
pub const POST_IO_FIRE_INVALID_KEY: i32 = 3;
/// Post-I/O ABI return code: execute inline `NOT INVALID KEY` / `NOT ON EXCEPTION` statements.
pub const POST_IO_FIRE_NOT_INVALID_KEY: i32 = 4;
/// Post-I/O ABI return code: execute inline `AT END-OF-PAGE` statements.
pub const POST_IO_FIRE_AT_EOP: i32 = 5;
/// Post-I/O ABI return code: execute inline `NOT AT END-OF-PAGE` statements.
pub const POST_IO_FIRE_NOT_AT_EOP: i32 = 6;
/// Post-I/O ABI return code: invoke specific `USE AFTER ERROR PROCEDURE ON file-name` declarative.
pub const POST_IO_INVOKE_DECL_FILE: i32 = 7;
/// Post-I/O ABI return code: invoke `USE AFTER ERROR PROCEDURE ON INPUT` declarative.
pub const POST_IO_INVOKE_DECL_INPUT: i32 = 8;
/// Post-I/O ABI return code: invoke `USE AFTER ERROR PROCEDURE ON OUTPUT` declarative.
pub const POST_IO_INVOKE_DECL_OUTPUT: i32 = 9;
/// Post-I/O ABI return code: invoke `USE AFTER ERROR PROCEDURE ON I-O` declarative.
pub const POST_IO_INVOKE_DECL_IO: i32 = 10;
/// Post-I/O ABI return code: invoke `USE AFTER ERROR PROCEDURE ON EXTEND` declarative.
pub const POST_IO_INVOKE_DECL_EXTEND: i32 = 11;
/// Post-I/O ABI return code: fatal unhandled file I/O error (abort run unit).
pub const POST_IO_FATAL_ABORT: i32 = 12;

/// Declarative presence bitmask bit `0`: `ON file-name` declarative present.
pub const DECL_MASK_FILE: i32 = 1 << 0;
/// Declarative presence bitmask bit `1`: `ON INPUT` declarative present.
pub const DECL_MASK_INPUT: i32 = 1 << 1;
/// Declarative presence bitmask bit `2`: `ON OUTPUT` declarative present.
pub const DECL_MASK_OUTPUT: i32 = 1 << 2;
/// Declarative presence bitmask bit `3`: `ON I-O` declarative present.
pub const DECL_MASK_IO: i32 = 1 << 3;
/// Declarative presence bitmask bit `4`: `ON EXTEND` declarative present.
pub const DECL_MASK_EXTEND: i32 = 1 << 4;

/// Run-unit connector identity inside [`FileConnectorWireSpec`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum WireConnectorIdentity {
    /// Unit-scoped (or `IS GLOBAL`) file connector `(owner_unit, owner_fc)`.
    UnitOwned {
        /// Defining unit index.
        owner_unit: u32,
        /// Defining connector index within `owner_unit`.
        owner_fc: u32,
    },
    /// Run-unit-wide `FD ... IS EXTERNAL` connector keyed by canonical name.
    External(String),
}

/// Static `ASSIGN TO` specification inside [`FileConnectorWireSpec`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WireAssignKind {
    /// Static string literal (`ASSIGN TO "path"`).
    Literal(String),
    /// Explicit environment variable (`ASSIGN TO EXTERNAL name`).
    ExternalEnv(String),
    /// Dynamic runtime buffer passed at `OPEN` (`ASSIGN TO [DYNAMIC] var`).
    DynamicBuffer,
    /// Unqualified identifier (`DD_name` / `name` / literal fallback).
    EnvOrLiteral(String),
    /// Standard output console (`DISPLAY`).
    DisplayDevice,
    /// Standard input console (`KEYBOARD`).
    KeyboardDevice,
}

/// Serialized alternate key specification inside [`FileConnectorWireSpec`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireAltKey {
    /// Contiguous or split key byte segments.
    pub segments: Vec<HirKeySegment>,
    /// Duplicate-key admission policy.
    pub duplicates: HirDuplicateKeyPolicy,
    /// Optional sparse-index suppression rule.
    pub suppression: Option<HirAltKeySuppression>,
}

/// Complete static schema of a COBOL file connector passed across the C-ABI boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileConnectorWireSpec {
    /// Run-unit connector identity.
    pub identity: WireConnectorIdentity,
    /// Diagnostic COBOL connector name.
    pub file_name: String,
    /// File organization.
    pub organization: HirFileOrganization,
    /// File access mode.
    pub access_mode: HirFileAccessMode,
    /// `SELECT OPTIONAL` flag.
    pub optionality: HirFileOptionality,
    /// Static `ASSIGN TO` kind.
    pub assign: WireAssignKind,
    /// Fixed vs variable record format.
    pub record_format: HirRecordFormat,
    /// Minimum record byte size (`>= 1`).
    pub min_record_bytes: u32,
    /// Maximum record byte size (`>= min_record_bytes`).
    pub max_record_bytes: u32,
    /// Non-zero decimal digit capacity of `RELATIVE KEY` (`0` when unbounded / non-relative).
    pub relative_key_digits: u8,
    /// Connector-level `LOCK MODE`.
    pub lock_mode: HirFileLockMode,
    /// Optional connector-level `SHARING WITH` mode.
    pub sharing_mode: Option<HirFileSharingMode>,
    /// Record padding byte (`b' '` by default).
    pub padding_byte: u8,
    /// Raw binary vs line-advancing sequential framing.
    pub print_mode: HirPrintAdvancingMode,
    /// Optional 256-byte custom `COLLATING SEQUENCE` rank table.
    pub collating_ranks: Option<[u8; 256]>,
    /// Primary `RECORD KEY` segments (for `Indexed`).
    pub primary_key_segments: Vec<HirKeySegment>,
    /// Secondary `ALTERNATE RECORD KEY` specifications (for `Indexed`).
    pub alternate_keys: Vec<WireAltKey>,
}

/// Encodes a [`FileConnectorWireSpec`] into a compact deterministic byte vector.
///
/// # Arguments
///
/// * `spec` - Connector wire descriptor to serialize.
#[must_use]
pub fn encode_file_connector_spec(spec: &FileConnectorWireSpec) -> Vec<u8> {
    let mut out = Vec::with_capacity(96);
    out.extend_from_slice(FILE_WIRE_MAGIC);

    match &spec.identity {
        WireConnectorIdentity::UnitOwned {
            owner_unit,
            owner_fc,
        } => {
            out.push(0);
            out.extend_from_slice(&owner_unit.to_le_bytes());
            out.extend_from_slice(&owner_fc.to_le_bytes());
        }
        WireConnectorIdentity::External(name) => {
            out.push(1);
            push_str(&mut out, name);
        }
    }
    push_str(&mut out, &spec.file_name);

    out.push(match spec.organization {
        HirFileOrganization::Sequential => 0,
        HirFileOrganization::LineSequential => 1,
        HirFileOrganization::Relative => 2,
        HirFileOrganization::Indexed => 3,
    });
    out.push(match spec.access_mode {
        HirFileAccessMode::Sequential => 0,
        HirFileAccessMode::Random => 1,
        HirFileAccessMode::Dynamic => 2,
    });
    out.push(match spec.optionality {
        HirFileOptionality::Required => 0,
        HirFileOptionality::Optional => 1,
    });

    match &spec.assign {
        WireAssignKind::Literal(s) => {
            out.push(0);
            push_str(&mut out, s);
        }
        WireAssignKind::ExternalEnv(s) => {
            out.push(1);
            push_str(&mut out, s);
        }
        WireAssignKind::DynamicBuffer => out.push(2),
        WireAssignKind::EnvOrLiteral(s) => {
            out.push(3);
            push_str(&mut out, s);
        }
        WireAssignKind::DisplayDevice => out.push(4),
        WireAssignKind::KeyboardDevice => out.push(5),
    }

    out.push(match spec.record_format {
        HirRecordFormat::Fixed => 0,
        HirRecordFormat::Varying => 1,
    });
    out.extend_from_slice(&spec.min_record_bytes.to_le_bytes());
    out.extend_from_slice(&spec.max_record_bytes.to_le_bytes());
    out.push(spec.relative_key_digits);
    out.push(match spec.lock_mode {
        HirFileLockMode::Default => 0,
        HirFileLockMode::Manual => 1,
        HirFileLockMode::Automatic => 2,
        HirFileLockMode::Exclusive => 3,
    });
    out.push(match spec.sharing_mode {
        None => 0,
        Some(HirFileSharingMode::AllOther) => 1,
        Some(HirFileSharingMode::NoOther) => 2,
        Some(HirFileSharingMode::ReadOnly) => 3,
    });
    out.push(spec.padding_byte);
    out.push(match spec.print_mode {
        HirPrintAdvancingMode::RawBinary => 0,
        HirPrintAdvancingMode::LineAdvancing => 1,
    });

    if let Some(ranks) = &spec.collating_ranks {
        out.push(1);
        out.extend_from_slice(ranks);
    } else {
        out.push(0);
    }

    push_segments(&mut out, &spec.primary_key_segments);
    push_alt_keys(&mut out, &spec.alternate_keys);
    out
}

/// Appends serialized [`WireAltKey`] entries to `out`.
///
/// # Arguments
///
/// * `out` - Destination byte buffer.
/// * `alt_keys` - Alternate key descriptors.
fn push_alt_keys(out: &mut Vec<u8>, alt_keys: &[WireAltKey]) {
    let alt_cnt = u16::try_from(alt_keys.len()).unwrap_or(0);
    out.extend_from_slice(&alt_cnt.to_le_bytes());
    for ak in alt_keys.iter().take(usize::from(alt_cnt)) {
        push_segments(out, &ak.segments);
        out.push(match ak.duplicates {
            HirDuplicateKeyPolicy::Unique => 0,
            HirDuplicateKeyPolicy::WithDuplicates => 1,
        });
        match &ak.suppression {
            None => out.push(0),
            Some(HirAltKeySuppression::WhenAllByte(b)) => {
                out.push(1);
                out.push(*b);
            }
            Some(HirAltKeySuppression::WhenExactBytes(bs)) => {
                out.push(2);
                let n = u16::try_from(bs.len()).unwrap_or(0);
                out.extend_from_slice(&n.to_le_bytes());
                out.extend_from_slice(bs.get(..usize::from(n)).unwrap_or(&[]));
            }
        }
    }
}

/// Decodes a [`FileConnectorWireSpec`] from bytes produced by [`encode_file_connector_spec`].
///
/// # Arguments
///
/// * `bytes` - Serialized wire payload.
///
/// # Errors
///
/// Returns [`CoblangError::InvalidDomainValue`] if `bytes` is truncated or has an invalid magic/tag.
pub fn decode_file_connector_spec(bytes: &[u8]) -> Result<FileConnectorWireSpec> {
    let mut cur = WireCursor { bytes, pos: 0 };
    decode_base_spec(&mut cur)
}

/// Decodes the base [`FileConnectorWireSpec`] fields from `cur`, advancing `cur.pos` past the base payload.
///
/// # Arguments
///
/// * `cur` - Active wire cursor positioned at byte `0`.
fn decode_base_spec(cur: &mut WireCursor<'_>) -> Result<FileConnectorWireSpec> {
    let magic = cur.take(4)?;
    if magic != FILE_WIRE_MAGIC {
        return Err(wire_err("invalid CBFC magic header"));
    }

    let identity = match cur.u8()? {
        0 => WireConnectorIdentity::UnitOwned {
            owner_unit: cur.u32()?,
            owner_fc: cur.u32()?,
        },
        1 => WireConnectorIdentity::External(cur.str()?),
        _ => return Err(wire_err("invalid identity tag")),
    };
    let file_name = cur.str()?;

    let organization = match cur.u8()? {
        0 => HirFileOrganization::Sequential,
        1 => HirFileOrganization::LineSequential,
        2 => HirFileOrganization::Relative,
        3 => HirFileOrganization::Indexed,
        _ => return Err(wire_err("invalid organization tag")),
    };
    let access_mode = match cur.u8()? {
        0 => HirFileAccessMode::Sequential,
        1 => HirFileAccessMode::Random,
        2 => HirFileAccessMode::Dynamic,
        _ => return Err(wire_err("invalid access_mode tag")),
    };
    let optionality = match cur.u8()? {
        0 => HirFileOptionality::Required,
        1 => HirFileOptionality::Optional,
        _ => return Err(wire_err("invalid optionality tag")),
    };
    let assign = match cur.u8()? {
        0 => WireAssignKind::Literal(cur.str()?),
        1 => WireAssignKind::ExternalEnv(cur.str()?),
        2 => WireAssignKind::DynamicBuffer,
        3 => WireAssignKind::EnvOrLiteral(cur.str()?),
        4 => WireAssignKind::DisplayDevice,
        5 => WireAssignKind::KeyboardDevice,
        _ => return Err(wire_err("invalid assign tag")),
    };
    let record_format = match cur.u8()? {
        0 => HirRecordFormat::Fixed,
        1 => HirRecordFormat::Varying,
        _ => return Err(wire_err("invalid record_format tag")),
    };
    let min_record_bytes = cur.u32()?;
    let max_record_bytes = cur.u32()?;
    let relative_key_digits = cur.u8()?;
    let lock_mode = match cur.u8()? {
        0 => HirFileLockMode::Default,
        1 => HirFileLockMode::Manual,
        2 => HirFileLockMode::Automatic,
        3 => HirFileLockMode::Exclusive,
        _ => return Err(wire_err("invalid lock_mode tag")),
    };
    let sharing_mode = match cur.u8()? {
        0 => None,
        1 => Some(HirFileSharingMode::AllOther),
        2 => Some(HirFileSharingMode::NoOther),
        3 => Some(HirFileSharingMode::ReadOnly),
        _ => return Err(wire_err("invalid sharing_mode tag")),
    };
    let padding_byte = cur.u8()?;
    let print_mode = match cur.u8()? {
        0 => HirPrintAdvancingMode::RawBinary,
        1 => HirPrintAdvancingMode::LineAdvancing,
        _ => return Err(wire_err("invalid print_mode tag")),
    };

    let collating_ranks = match cur.u8()? {
        0 => None,
        1 => {
            let s = cur.take(256)?;
            let mut arr = [0_u8; 256];
            arr.copy_from_slice(s);
            Some(arr)
        }
        _ => return Err(wire_err("invalid collation tag")),
    };

    let primary_key_segments = cur.segments()?;
    let alternate_keys = decode_alt_keys(cur)?;

    Ok(FileConnectorWireSpec {
        identity,
        file_name,
        organization,
        access_mode,
        optionality,
        assign,
        record_format,
        min_record_bytes,
        max_record_bytes,
        relative_key_digits,
        lock_mode,
        sharing_mode,
        padding_byte,
        print_mode,
        collating_ranks,
        primary_key_segments,
        alternate_keys,
    })
}

/// Decodes [`WireAltKey`] entries from `cur`.
///
/// # Arguments
///
/// * `cur` - Active wire cursor.
fn decode_alt_keys(cur: &mut WireCursor<'_>) -> Result<Vec<WireAltKey>> {
    let alt_cnt = usize::from(cur.u16()?);
    let mut alternate_keys = Vec::with_capacity(alt_cnt);
    for _ in 0..alt_cnt {
        let segments = cur.segments()?;
        let duplicates = match cur.u8()? {
            0 => HirDuplicateKeyPolicy::Unique,
            1 => HirDuplicateKeyPolicy::WithDuplicates,
            _ => return Err(wire_err("invalid duplicate policy tag")),
        };
        let suppression = match cur.u8()? {
            0 => None,
            1 => Some(HirAltKeySuppression::WhenAllByte(cur.u8()?)),
            2 => {
                let n = usize::from(cur.u16()?);
                Some(HirAltKeySuppression::WhenExactBytes(cur.take(n)?.to_vec()))
            }
            _ => return Err(wire_err("invalid suppression tag")),
        };
        alternate_keys.push(WireAltKey {
            segments,
            duplicates,
            suppression,
        });
    }
    Ok(alternate_keys)
}

/// Appends length-prefixed UTF-8 string bytes to `out`.
///
/// # Arguments
///
/// * `out` - Output buffer.
/// * `s` - String slice.
fn push_str(out: &mut Vec<u8>, s: &str) {
    let raw = s.as_bytes();
    let len = u16::try_from(raw.len()).unwrap_or(u16::MAX);
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(raw.get(..usize::from(len)).unwrap_or(&[]));
}

/// Appends length-prefixed [`HirKeySegment`]s to `out`.
///
/// # Arguments
///
/// * `out` - Output buffer.
/// * `segs` - Key segments.
fn push_segments(out: &mut Vec<u8>, segs: &[HirKeySegment]) {
    let cnt = u16::try_from(segs.len()).unwrap_or(0);
    out.extend_from_slice(&cnt.to_le_bytes());
    for seg in segs.iter().take(usize::from(cnt)) {
        out.extend_from_slice(&seg.offset.to_le_bytes());
        out.extend_from_slice(&seg.length.to_le_bytes());
    }
}

/// Builds a domain validation [`CoblangError`] for malformed [`FileConnectorWireSpec`] bytes.
///
/// # Arguments
///
/// * `reason` - Error description.
fn wire_err(reason: &'static str) -> CoblangError {
    CoblangError::InvalidDomainValue {
        domain_type: "FileConnectorWireSpec",
        value: String::from("<binary>"),
        reason: String::from(reason),
    }
}

/// Bounds-checked byte slice reader for [`decode_file_connector_spec`].
struct WireCursor<'a> {
    /// Source payload bytes.
    bytes: &'a [u8],
    /// Current read offset.
    pos: usize,
}

impl<'a> WireCursor<'a> {
    /// Reads `n` bytes or returns an EOF error.
    ///
    /// # Arguments
    ///
    /// * `n` - Requested byte count.
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.pos.saturating_add(n);
        let slice = self
            .bytes
            .get(self.pos..end)
            .ok_or_else(|| wire_err("eof"))?;
        self.pos = end;
        Ok(slice)
    }

    /// Reads one `u8`.
    fn u8(&mut self) -> Result<u8> {
        self.take(1).map(|s| s.first().copied().unwrap_or(0))
    }

    /// Reads a little-endian `u16`.
    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes([self.u8()?, self.u8()?]))
    }

    /// Reads a little-endian `u32`.
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes([
            self.u8()?,
            self.u8()?,
            self.u8()?,
            self.u8()?,
        ]))
    }

    /// Reads a `u16`-prefixed UTF-8 string.
    fn str(&mut self) -> Result<String> {
        let len = usize::from(self.u16()?);
        let raw = self.take(len)?;
        core::str::from_utf8(raw)
            .map(String::from)
            .map_err(|_| wire_err("invalid utf8"))
    }

    /// Reads a `u16`-prefixed [`HirKeySegment`] vector.
    fn segments(&mut self) -> Result<Vec<HirKeySegment>> {
        let cnt = usize::from(self.u16()?);
        let mut out = Vec::with_capacity(cnt);
        for _ in 0..cnt {
            out.push(HirKeySegment {
                offset: self.u32()?,
                length: self.u32()?,
            });
        }
        Ok(out)
    }
}

/// 4-byte magic marker identifying an optional [`FileConnectorWireExt`] trailer (`b"CBFX"`).
const FILE_WIRE_EXT_MAGIC: &[u8; 4] = b"CBFX";

/// Dialect-specific file I/O runtime profile (`GnuCOBOL`, `ISO`, or `Micro Focus`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FileDialectProfile {
    /// Standard `GnuCOBOL` (`-std=gnu`) profile (`"06"` on line split, `"05"` on `DELETE FILE` missing, BDB `"02"` policy).
    #[default]
    GnuStandard,
    /// `Micro Focus` (`-std=mf`) profile (`"00"` on line split, `[b'9', 13]` on `DELETE FILE` missing).
    MicroFocus,
    /// Strict ISO COBOL (`-std=cobol85`..`cobol2023`) profile (ISO `"02"` duplicate status on random `READ` and `REWRITE`).
    IsoStandard,
    /// Explicit `GnuCOBOL` GC-ISAM (`-ffile-format=gc`) profile.
    GcIsam,
}

/// Storage class of a dynamic `ASSIGN` variable for `OPEN` runtime diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DynamicAssignStorageKind {
    /// Static `ASSIGN` (not backed by a dynamic variable).
    #[default]
    None,
    /// `WORKING-STORAGE` or `LOCAL-STORAGE` data item.
    WorkingOrLocal,
    /// `BASED` data item (pointer may be `NULL` at `OPEN`).
    Based,
    /// `LINKAGE SECTION` data item (pointer may be `NULL` when omitted by caller).
    Linkage,
    /// Implicitly defined `ASSIGN DYNAMIC` variable never initialized.
    UnsetImplicit,
}

/// Extended dialect, dynamic-`ASSIGN`, and per-key collation metadata appended to [`FileConnectorWireSpec`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FileConnectorWireExt {
    /// Active file dialect profile.
    pub dialect: FileDialectProfile,
    /// Storage class of any dynamic `ASSIGN` variable.
    pub dyn_storage: DynamicAssignStorageKind,
    /// Original COBOL variable name of a dynamic `ASSIGN` item (for diagnostics).
    pub dyn_var_name: Option<String>,
    /// Whether `collating_ranks` applies to the primary `RECORD KEY` (`true` by default).
    pub primary_apply_collation: bool,
    /// Per-alternate-key flag indicating whether `collating_ranks` applies (`true` when empty/omitted).
    pub alt_apply_collation: Vec<bool>,
    /// Whether runtime source location tracking (`-debug` / `>>TURN` / `DECLARATIVES`) is enabled on this unit.
    pub has_source_location: bool,
}

/// Encodes `spec` together with its [`FileConnectorWireExt`] trailer.
///
/// # Arguments
///
/// * `spec` - Base [`FileConnectorWireSpec`].
/// * `ext` - Extended dialect/key/dynamic-assign metadata.
#[must_use]
pub fn encode_file_connector_spec_with_ext(
    spec: &FileConnectorWireSpec,
    ext: &FileConnectorWireExt,
) -> Vec<u8> {
    let mut out = encode_file_connector_spec(spec);
    out.extend_from_slice(FILE_WIRE_EXT_MAGIC);
    out.push(match ext.dialect {
        FileDialectProfile::GnuStandard => 0,
        FileDialectProfile::MicroFocus => 1,
        FileDialectProfile::IsoStandard => 2,
        FileDialectProfile::GcIsam => 3,
    });
    out.push(match ext.dyn_storage {
        DynamicAssignStorageKind::None => 0,
        DynamicAssignStorageKind::WorkingOrLocal => 1,
        DynamicAssignStorageKind::Based => 2,
        DynamicAssignStorageKind::Linkage => 3,
        DynamicAssignStorageKind::UnsetImplicit => 4,
    });
    match &ext.dyn_var_name {
        None => out.push(0),
        Some(name) => {
            out.push(1);
            push_str(&mut out, name);
        }
    }
    out.push(u8::from(ext.primary_apply_collation));
    let alt_n = u16::try_from(ext.alt_apply_collation.len()).unwrap_or(0);
    out.extend_from_slice(&alt_n.to_le_bytes());
    for &flag in ext.alt_apply_collation.iter().take(usize::from(alt_n)) {
        out.push(u8::from(flag));
    }
    out.push(u8::from(ext.has_source_location));
    out
}

/// Decodes a [`FileConnectorWireSpec`] and optional [`FileConnectorWireExt`] trailer from `bytes`.
///
/// # Arguments
///
/// * `bytes` - Serialized wire payload from [`encode_file_connector_spec`] or [`encode_file_connector_spec_with_ext`].
///
/// # Errors
///
/// Returns [`CoblangError::InvalidDomainValue`] if `bytes` has an invalid header or malformed trailer.
pub fn decode_file_connector_spec_with_ext(
    bytes: &[u8],
) -> Result<(FileConnectorWireSpec, FileConnectorWireExt)> {
    let mut cur = WireCursor { bytes, pos: 0 };
    let spec = decode_base_spec(&mut cur)?;
    if bytes.get(cur.pos..cur.pos + 4) != Some(FILE_WIRE_EXT_MAGIC) {
        return Ok((
            spec,
            FileConnectorWireExt {
                dialect: FileDialectProfile::IsoStandard,
                primary_apply_collation: true,
                has_source_location: true,
                ..FileConnectorWireExt::default()
            },
        ));
    }
    cur.pos += 4;
    let dialect = match cur.u8()? {
        0 => FileDialectProfile::GnuStandard,
        1 => FileDialectProfile::MicroFocus,
        2 => FileDialectProfile::IsoStandard,
        3 => FileDialectProfile::GcIsam,
        _ => return Err(wire_err("invalid dialect tag")),
    };
    let dyn_storage = match cur.u8()? {
        0 => DynamicAssignStorageKind::None,
        1 => DynamicAssignStorageKind::WorkingOrLocal,
        2 => DynamicAssignStorageKind::Based,
        3 => DynamicAssignStorageKind::Linkage,
        4 => DynamicAssignStorageKind::UnsetImplicit,
        _ => return Err(wire_err("invalid dyn_storage tag")),
    };
    let dyn_var_name = match cur.u8()? {
        0 => None,
        1 => Some(cur.str()?),
        _ => return Err(wire_err("invalid dyn_var_name tag")),
    };
    let primary_apply_collation = cur.u8()? != 0;
    let alt_n = usize::from(cur.u16()?);
    let mut alt_apply_collation = Vec::with_capacity(alt_n);
    for _ in 0..alt_n {
        alt_apply_collation.push(cur.u8()? != 0);
    }
    let has_source_location = if cur.pos < bytes.len() {
        cur.u8()? != 0
    } else {
        true
    };
    Ok((
        spec,
        FileConnectorWireExt {
            dialect,
            dyn_storage,
            dyn_var_name,
            primary_apply_collation,
            alt_apply_collation,
            has_source_location,
        },
    ))
}

/// Optional wire trailer magic for per-key `COLLATING SEQUENCE OF <key>` overrides.
const FILE_WIRE_KEY_COL_MAGIC: &[u8; 4] = b"KCOL";

/// Per-key `COLLATING SEQUENCE OF <key>` override serialized after [`FileConnectorWireExt`].
#[expect(
    clippy::large_enum_variant,
    reason = "Inline Copy 256-byte ordinal table avoids heap allocation per ISAM key descriptor."
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WireKeyCollationOverride {
    /// Inherit the connector's file-level collating sequence.
    #[default]
    InheritFile,
    /// Explicit `ASCII` / `NATIVE` identity byte order (`0..=255`).
    NativeAscii,
    /// Explicit 256-byte ordinal rank table (`EBCDIC` or `SPECIAL-NAMES. ALPHABET`).
    CustomRanks([u8; 256]),
    /// Elementary unsigned little-endian binary integer key.
    BinaryUnsignedLe,
    /// Elementary signed little-endian binary integer key.
    BinarySignedLe,
    /// Elementary signed big-endian binary integer key.
    BinarySignedBe,
}

/// Appends one [`WireKeyCollationOverride`] to `out`.
///
/// # Arguments
///
/// * `out` - Destination byte buffer.
/// * `ovr` - Key collation override to encode.
fn push_key_col_override(out: &mut Vec<u8>, ovr: &WireKeyCollationOverride) {
    match ovr {
        WireKeyCollationOverride::InheritFile => out.push(0),
        WireKeyCollationOverride::NativeAscii => out.push(1),
        WireKeyCollationOverride::CustomRanks(ranks) => {
            out.push(2);
            out.extend_from_slice(ranks);
        }
        WireKeyCollationOverride::BinaryUnsignedLe => out.push(3),
        WireKeyCollationOverride::BinarySignedLe => out.push(4),
        WireKeyCollationOverride::BinarySignedBe => out.push(5),
    }
}

/// Reads one [`WireKeyCollationOverride`] from `cur`.
///
/// # Arguments
///
/// * `cur` - Active wire cursor.
///
/// # Errors
///
/// Returns [`CoblangError::InvalidDomainValue`] if the override tag or payload is truncated/invalid.
fn decode_key_col_override(cur: &mut WireCursor<'_>) -> Result<WireKeyCollationOverride> {
    match cur.u8()? {
        0 => Ok(WireKeyCollationOverride::InheritFile),
        1 => Ok(WireKeyCollationOverride::NativeAscii),
        2 => {
            let slice = cur
                .bytes
                .get(cur.pos..cur.pos + 256)
                .ok_or_else(|| wire_err("truncated key collating ranks"))?;
            cur.pos += 256;
            let mut ranks = [0_u8; 256];
            ranks.copy_from_slice(slice);
            Ok(WireKeyCollationOverride::CustomRanks(ranks))
        }
        3 => Ok(WireKeyCollationOverride::BinaryUnsignedLe),
        4 => Ok(WireKeyCollationOverride::BinarySignedLe),
        5 => Ok(WireKeyCollationOverride::BinarySignedBe),
        _ => Err(wire_err("invalid key collating override tag")),
    }
}

/// Encodes `spec` and `ext` plus optional per-key [`WireKeyCollationOverride`] trailers when any key overrides file collation.
///
/// # Arguments
///
/// * `spec` - Base [`FileConnectorWireSpec`].
/// * `ext` - Extended dialect/key/dynamic-assign metadata.
/// * `primary_ovr` - Primary key collation override.
/// * `alt_ovrs` - Per-alternate-key collation overrides.
#[must_use]
pub fn encode_file_connector_spec_with_key_col(
    spec: &FileConnectorWireSpec,
    ext: &FileConnectorWireExt,
    primary_ovr: &WireKeyCollationOverride,
    alt_ovrs: &[WireKeyCollationOverride],
) -> Vec<u8> {
    let mut out = encode_file_connector_spec_with_ext(spec, ext);
    let any_ovr = *primary_ovr != WireKeyCollationOverride::InheritFile
        || alt_ovrs
            .iter()
            .any(|o| *o != WireKeyCollationOverride::InheritFile);
    if any_ovr {
        out.extend_from_slice(FILE_WIRE_KEY_COL_MAGIC);
        push_key_col_override(&mut out, primary_ovr);
        let cnt = u16::try_from(alt_ovrs.len()).unwrap_or(0);
        out.extend_from_slice(&cnt.to_le_bytes());
        for ovr in alt_ovrs.iter().take(usize::from(cnt)) {
            push_key_col_override(&mut out, ovr);
        }
    }
    out
}

/// Decodes a [`FileConnectorWireSpec`], [`FileConnectorWireExt`], and optional per-key [`WireKeyCollationOverride`]s from `bytes`.
///
/// # Arguments
///
/// * `bytes` - Serialized wire payload.
///
/// # Errors
///
/// Returns [`CoblangError::InvalidDomainValue`] if `bytes` has a malformed header or trailer.
pub fn decode_file_connector_spec_with_key_col(
    bytes: &[u8],
) -> Result<(
    FileConnectorWireSpec,
    FileConnectorWireExt,
    WireKeyCollationOverride,
    Vec<WireKeyCollationOverride>,
)> {
    let mut cur = WireCursor { bytes, pos: 0 };
    let spec = decode_base_spec(&mut cur)?;
    if bytes.get(cur.pos..cur.pos + 4) != Some(FILE_WIRE_EXT_MAGIC) {
        return Ok((
            spec,
            FileConnectorWireExt {
                dialect: FileDialectProfile::IsoStandard,
                primary_apply_collation: true,
                has_source_location: true,
                ..FileConnectorWireExt::default()
            },
            WireKeyCollationOverride::InheritFile,
            Vec::new(),
        ));
    }
    cur.pos += 4;
    let dialect = match cur.u8()? {
        0 => FileDialectProfile::GnuStandard,
        1 => FileDialectProfile::MicroFocus,
        2 => FileDialectProfile::IsoStandard,
        3 => FileDialectProfile::GcIsam,
        _ => return Err(wire_err("invalid dialect tag")),
    };
    let dyn_storage = match cur.u8()? {
        0 => DynamicAssignStorageKind::None,
        1 => DynamicAssignStorageKind::WorkingOrLocal,
        2 => DynamicAssignStorageKind::Based,
        3 => DynamicAssignStorageKind::Linkage,
        4 => DynamicAssignStorageKind::UnsetImplicit,
        _ => return Err(wire_err("invalid dyn_storage tag")),
    };
    let dyn_var_name = match cur.u8()? {
        0 => None,
        1 => Some(cur.str()?),
        _ => return Err(wire_err("invalid dyn_var_name tag")),
    };
    let primary_apply_collation = cur.u8()? != 0;
    let alt_n = usize::from(cur.u16()?);
    let mut alt_apply_collation = Vec::with_capacity(alt_n);
    for _ in 0..alt_n {
        alt_apply_collation.push(cur.u8()? != 0);
    }
    let has_source_location = if cur.pos < bytes.len() {
        cur.u8()? != 0
    } else {
        true
    };
    let ext = FileConnectorWireExt {
        dialect,
        dyn_storage,
        dyn_var_name,
        primary_apply_collation,
        alt_apply_collation,
        has_source_location,
    };
    if bytes.get(cur.pos..cur.pos + 4) != Some(FILE_WIRE_KEY_COL_MAGIC) {
        return Ok((spec, ext, WireKeyCollationOverride::InheritFile, Vec::new()));
    }
    cur.pos += 4;
    let pk_ovr = decode_key_col_override(&mut cur)?;
    let ovr_n = usize::from(cur.u16()?);
    let mut alt_ovrs = Vec::with_capacity(ovr_n);
    for _ in 0..ovr_n {
        alt_ovrs.push(decode_key_col_override(&mut cur)?);
    }
    Ok((spec, ext, pk_ovr, alt_ovrs))
}

/// 4-byte magic suffix identifying an optional [`FileLockBatchHint`] trailer (`b"LBHT"`).
const FILE_WIRE_BATCH_HINT_MAGIC: &[u8; 4] = b"LBHT";

/// Appends a 5-byte [`FileLockBatchHint`] trailer (`b"LBHT"` + tag) when `hint` is non-default.
///
/// # Arguments
///
/// * `wire_bytes` - Mutable serialized connector wire payload.
/// * `hint` - Connector [`FileLockBatchHint`] (`MassUpdate` or `BulkAddition`).
pub fn append_wire_lock_batch_hint(wire_bytes: &mut Vec<u8>, hint: FileLockBatchHint) {
    let tag = match hint {
        FileLockBatchHint::None => return,
        FileLockBatchHint::MassUpdate => 1_u8,
        FileLockBatchHint::BulkAddition => 2_u8,
    };
    wire_bytes.extend_from_slice(FILE_WIRE_BATCH_HINT_MAGIC);
    wire_bytes.push(tag);
}

/// Extracts any trailing [`FileLockBatchHint`] appended by [`append_wire_lock_batch_hint`].
///
/// # Arguments
///
/// * `wire_bytes` - Serialized connector wire payload.
#[must_use]
pub fn decode_wire_lock_batch_hint(wire_bytes: &[u8]) -> FileLockBatchHint {
    let Some(tail_start) = wire_bytes.len().checked_sub(5) else {
        return FileLockBatchHint::None;
    };
    if wire_bytes.get(tail_start..tail_start + 4) != Some(FILE_WIRE_BATCH_HINT_MAGIC) {
        return FileLockBatchHint::None;
    }
    match wire_bytes.last().copied().unwrap_or(0) {
        1 => FileLockBatchHint::MassUpdate,
        2 => FileLockBatchHint::BulkAddition,
        _ => FileLockBatchHint::None,
    }
}

/// Unit tests for [`FileConnectorWireExt`] trailer encoding and decoding.
#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a minimal [`FileConnectorWireSpec`] fixture.
    fn fixture_spec() -> FileConnectorWireSpec {
        FileConnectorWireSpec {
            identity: WireConnectorIdentity::UnitOwned {
                owner_unit: 1,
                owner_fc: 0,
            },
            file_name: String::from("F"),
            organization: HirFileOrganization::Sequential,
            access_mode: HirFileAccessMode::Sequential,
            optionality: HirFileOptionality::Required,
            assign: WireAssignKind::Literal(String::from("f.dat")),
            record_format: HirRecordFormat::Fixed,
            min_record_bytes: 10,
            max_record_bytes: 10,
            relative_key_digits: 0,
            lock_mode: HirFileLockMode::Default,
            sharing_mode: None,
            padding_byte: b' ',
            print_mode: HirPrintAdvancingMode::RawBinary,
            collating_ranks: None,
            primary_key_segments: Vec::new(),
            alternate_keys: Vec::new(),
        }
    }

    /// Exercises `encode_file_connector_spec_with_ext` and `decode_file_connector_spec_with_ext`.
    #[test]
    fn wire_ext_roundtrip_legacy_fallback_and_invalid_tags() -> Result<()> {
        let spec = fixture_spec();
        let base_only = encode_file_connector_spec(&spec);
        let (dec_s, dec_e) = decode_file_connector_spec_with_ext(&base_only)?;
        assert_eq!(dec_s, spec);
        assert_eq!(dec_e.dialect, FileDialectProfile::IsoStandard);
        assert!(dec_e.primary_apply_collation);
        assert!(dec_e.has_source_location);

        for (dialect, dyn_storage, var_opt, loc_flag) in [
            (
                FileDialectProfile::GnuStandard,
                DynamicAssignStorageKind::None,
                None,
                false,
            ),
            (
                FileDialectProfile::MicroFocus,
                DynamicAssignStorageKind::WorkingOrLocal,
                Some(String::from("WS-PATH")),
                true,
            ),
            (
                FileDialectProfile::IsoStandard,
                DynamicAssignStorageKind::Based,
                None,
                true,
            ),
            (
                FileDialectProfile::GnuStandard,
                DynamicAssignStorageKind::Linkage,
                None,
                false,
            ),
            (
                FileDialectProfile::GnuStandard,
                DynamicAssignStorageKind::UnsetImplicit,
                Some(String::from("IMP-P")),
                true,
            ),
            (
                FileDialectProfile::GcIsam,
                DynamicAssignStorageKind::None,
                None,
                true,
            ),
        ] {
            let ext = FileConnectorWireExt {
                dialect,
                dyn_storage,
                dyn_var_name: var_opt,
                primary_apply_collation: loc_flag,
                alt_apply_collation: vec![true, false],
                has_source_location: loc_flag,
            };
            let bytes = encode_file_connector_spec_with_ext(&spec, &ext);
            let (rs, re) = decode_file_connector_spec_with_ext(&bytes)?;
            assert_eq!(rs, spec);
            assert_eq!(re, ext);
        }

        // Legacy trailer missing trailing `has_source_location` byte -> defaults `true`.
        let sample_ext = FileConnectorWireExt {
            dialect: FileDialectProfile::GnuStandard,
            dyn_storage: DynamicAssignStorageKind::None,
            dyn_var_name: None,
            primary_apply_collation: false,
            alt_apply_collation: Vec::new(),
            has_source_location: false,
        };
        let mut without_loc = encode_file_connector_spec_with_ext(&spec, &sample_ext);
        let _ = without_loc.pop();
        let (_, re_noloc) = decode_file_connector_spec_with_ext(&without_loc)?;
        assert!(re_noloc.has_source_location);

        // Invalid `dialect`, `dyn_storage`, and `dyn_var_name` tags, plus base decode error.
        assert!(decode_file_connector_spec_with_ext(b"BAD").is_err());
        let ext_pos = base_only.len() + 4;
        let full = encode_file_connector_spec_with_ext(&spec, &sample_ext);
        for (off, bad_val) in [(ext_pos, 99_u8), (ext_pos + 1, 99), (ext_pos + 2, 99)] {
            let mut corrupted = full.clone();
            for slot in corrupted.iter_mut().skip(off).take(1) {
                *slot = bad_val;
            }
            assert!(decode_file_connector_spec_with_ext(&corrupted).is_err());
        }
        Ok(())
    }

    /// Exercises `append_wire_lock_batch_hint` and `decode_wire_lock_batch_hint` trailer roundtrips.
    #[test]
    fn wire_lock_batch_hint_roundtrip_and_invalid_tag() {
        let spec = fixture_spec();
        let full = encode_file_connector_spec(&spec);
        assert_eq!(
            decode_wire_lock_batch_hint(b"tiny"),
            FileLockBatchHint::None
        );
        assert_eq!(decode_wire_lock_batch_hint(&full), FileLockBatchHint::None);
        let mut with_mass = full.clone();
        append_wire_lock_batch_hint(&mut with_mass, FileLockBatchHint::None);
        assert_eq!(with_mass.len(), full.len());
        append_wire_lock_batch_hint(&mut with_mass, FileLockBatchHint::MassUpdate);
        assert_eq!(
            decode_wire_lock_batch_hint(&with_mass),
            FileLockBatchHint::MassUpdate
        );
        let mut with_bulk = full;
        append_wire_lock_batch_hint(&mut with_bulk, FileLockBatchHint::BulkAddition);
        assert_eq!(
            decode_wire_lock_batch_hint(&with_bulk),
            FileLockBatchHint::BulkAddition
        );
        let mut bad_hint = b"0123LBHT\x09".to_vec();
        assert_eq!(
            decode_wire_lock_batch_hint(&bad_hint),
            FileLockBatchHint::None
        );
        bad_hint.clear();
    }
}
