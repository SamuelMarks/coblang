//! Clean-room `EXTFH` File Control Description (`FCD2` 100-byte & `FCD3` 160-byte) codecs,
//! KDB (`KEY-DEF`) key-definition block decoder, 2-byte operation codes, and public copybooks.

use coblang_common::{CoblangError, Result};

use crate::types::{
    AccessMode, CloseDisposition, FileOptionality, FileOrganization, OpenMode, StartRelation,
};

/// Clean-room `xfhfcd.cpy` (`FCD2`) copybook text embedded for compiler/test consumers.
pub const XFHFCD_CPY: &str = include_str!("../copy/xfhfcd.cpy");

/// Clean-room `xfhfcd3.cpy` (`FCD3`) copybook text embedded for compiler/test consumers.
pub const XFHFCD3_CPY: &str = include_str!("../copy/xfhfcd3.cpy");

/// Byte length of a binary `FCD2` block on 64-bit targets (`100` bytes).
pub const FCD2_BYTE_LEN: usize = 100;

/// Byte length of a binary `FCD3` block on 64-bit targets (`160` bytes).
pub const FCD3_BYTE_LEN: usize = 160;

/// `fcd-open-mode` flag bit indicating the connector is currently closed (`0x80`).
pub const FCD_OPEN_CLOSED: u8 = 0x80;

/// `fcd-other-flags` bit indicating `SELECT OPTIONAL` (`0x80`).
pub const FCD_OTHER_OPTIONAL: u8 = 0x80;

/// Strongly-typed `EXTFH` File Control Description structure version (`FCD2` vs `FCD3`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FcdVersion {
    /// Legacy 100-byte `FCD2` (`version == 0`).
    Fcd2,
    /// Modern 160-byte 64-bit `FCD3` (`version >= 1`).
    Fcd3,
}

/// Decoded 2-byte `EXTFH` operation code (`[0xFA, sub]` or `[0x00, special]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExtfhOp {
    /// `OPEN` (`INPUT`, `OUTPUT`, `I-O`, or `EXTEND`).
    Open(OpenMode),
    /// `CLOSE` (`Normal`, `WithLock`, `NoRewind`, or `ReelUnit`).
    Close(CloseDisposition),
    /// Sequential forward `READ NEXT`.
    ReadNext,
    /// Sequential backward `READ PREVIOUS`.
    ReadPrevious,
    /// Random keyed `READ`.
    ReadRandom,
    /// `WRITE` (`advancing` encoded via `fcd-line-count` when `LINE-ADVANCING` is set).
    Write,
    /// `REWRITE`.
    Rewrite,
    /// `DELETE` record.
    Delete,
    /// `DELETE FILE`.
    DeleteFile,
    /// `START` with relational operator (`=`, `>`, `>=`, `<`, `<=`).
    Start(StartRelation),
    /// `UNLOCK` record locks on this file.
    Unlock,
    /// `COMMIT` transaction.
    Commit,
    /// `ROLLBACK` transaction.
    Rollback,
    /// `FLUSH` buffered file data (`0x0007`).
    Flush,
    /// `GETINFO` / metadata query (`0x0006`).
    GetInfo,
}

impl ExtfhOp {
    /// Decodes a 2-byte `EXTFH` opcode buffer into a strongly-typed [`ExtfhOp`].
    ///
    /// # Arguments
    ///
    /// * `op_bytes` - Two-byte `[hi, lo]` operation code passed to `EXTFH(opCode, fcd)`.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `op_bytes` is unrecognized.
    pub fn decode(op_bytes: [u8; 2]) -> Result<Self> {
        match op_bytes {
            [0x00, 0x06] => Ok(Self::GetInfo),
            [0x00, 0x07] => Ok(Self::Flush),
            [0x00 | 0xFA, sub] => decode_fa_subopcode(sub),
            [hi, lo] => Err(CoblangError::InvalidDomainValue {
                domain_type: "ExtfhOp",
                value: format!("0x{hi:02X}{lo:02X}"),
                reason: String::from("EXTFH high opcode byte must be 0xFA or 0x00"),
            }),
        }
    }

    /// Encodes `self` into its canonical 2-byte `[hi, lo]` `EXTFH` representation.
    #[must_use]
    pub const fn encode(self) -> [u8; 2] {
        match self {
            Self::GetInfo => [0x00, 0x06],
            Self::Flush => [0x00, 0x07],
            Self::Open(OpenMode::Input) => [0xFA, 0x00],
            Self::Open(OpenMode::Output) => [0xFA, 0x01],
            Self::Open(OpenMode::Io) => [0xFA, 0x02],
            Self::Open(OpenMode::Extend) => [0xFA, 0x03],
            Self::Close(CloseDisposition::Normal) => [0xFA, 0x80],
            Self::Close(CloseDisposition::WithLock) => [0xFA, 0x81],
            Self::Close(CloseDisposition::NoRewind) => [0xFA, 0x82],
            Self::Close(CloseDisposition::ReelUnit) => [0xFA, 0x84],
            Self::ReadNext => [0xFA, 0xF5],
            Self::ReadPrevious => [0xFA, 0xF9],
            Self::ReadRandom => [0xFA, 0xF6],
            Self::Write => [0xFA, 0xF3],
            Self::Rewrite => [0xFA, 0xF4],
            Self::Delete => [0xFA, 0xF7],
            Self::DeleteFile => [0xFA, 0xF8],
            Self::Start(StartRelation::Equal) => [0xFA, 0xE9],
            Self::Start(StartRelation::Greater) => [0xFA, 0xEA],
            Self::Start(StartRelation::GreaterOrEqual) => [0xFA, 0xEB],
            Self::Start(StartRelation::Less) => [0xFA, 0xFE],
            Self::Start(StartRelation::LessOrEqual) => [0xFA, 0xFF],
            Self::Unlock => [0xFA, 0x0E],
            Self::Commit => [0xFA, 0xDC],
            Self::Rollback => [0xFA, 0xDD],
        }
    }

    /// Returns the human-readable verb label for I/O trace formatting (`"OPEN"`, `"READ"`, etc.).
    #[must_use]
    pub const fn trace_label(self) -> &'static str {
        match self {
            Self::Open(_) => "OPEN",
            Self::Close(_) => "CLOSE",
            Self::ReadNext | Self::ReadPrevious | Self::ReadRandom => "READ",
            Self::Write => "WRITE",
            Self::Rewrite => "REWRITE",
            Self::Delete => "DELETE",
            Self::DeleteFile => "DELETE FILE",
            Self::Start(_) => "START",
            Self::Unlock => "UNLOCK",
            Self::Commit => "COMMIT",
            Self::Rollback => "ROLLBACK",
            Self::Flush => "FLUSH",
            Self::GetInfo => "GETINFO",
        }
    }
}

/// Decodes a `0xFA`-prefixed `EXTFH` sub-opcode byte.
///
/// # Arguments
///
/// * `sub` - Low byte of `[0xFA, sub]`.
fn decode_fa_subopcode(sub: u8) -> Result<ExtfhOp> {
    match sub {
        0x00 | 0x04 | 0x08 => Ok(ExtfhOp::Open(OpenMode::Input)),
        0x01 | 0x05 => Ok(ExtfhOp::Open(OpenMode::Output)),
        0x02 => Ok(ExtfhOp::Open(OpenMode::Io)),
        0x03 => Ok(ExtfhOp::Open(OpenMode::Extend)),
        0x0E => Ok(ExtfhOp::Unlock),
        0x80 => Ok(ExtfhOp::Close(CloseDisposition::Normal)),
        0x81 => Ok(ExtfhOp::Close(CloseDisposition::WithLock)),
        0x82 => Ok(ExtfhOp::Close(CloseDisposition::NoRewind)),
        0x84 | 0x85 => Ok(ExtfhOp::Close(CloseDisposition::ReelUnit)),
        0x8C | 0xDE | 0xDF | 0xF9 => Ok(ExtfhOp::ReadPrevious),
        0x8D | 0x95 | 0xD8 | 0xD9 | 0xF5 => Ok(ExtfhOp::ReadNext),
        0x8E | 0x96 | 0xDA | 0xDB | 0xF6 => Ok(ExtfhOp::ReadRandom),
        0xDC => Ok(ExtfhOp::Commit),
        0xDD => Ok(ExtfhOp::Rollback),
        0xE9 => Ok(ExtfhOp::Start(StartRelation::Equal)),
        0xEA => Ok(ExtfhOp::Start(StartRelation::Greater)),
        0xEB => Ok(ExtfhOp::Start(StartRelation::GreaterOrEqual)),
        0xF3 => Ok(ExtfhOp::Write),
        0xF4 => Ok(ExtfhOp::Rewrite),
        0xF7 => Ok(ExtfhOp::Delete),
        0xF8 => Ok(ExtfhOp::DeleteFile),
        0xFE => Ok(ExtfhOp::Start(StartRelation::Less)),
        0xFF => Ok(ExtfhOp::Start(StartRelation::LessOrEqual)),
        other => Err(CoblangError::InvalidDomainValue {
            domain_type: "ExtfhOp",
            value: format!("0xFA{other:02X}"),
            reason: String::from("unrecognized EXTFH operation code"),
        }),
    }
}

/// Pure-Rust decoded snapshot of an `FCD2` (`100`-byte) or `FCD3` (`160`-byte) control block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedFcd {
    /// Detected `FCD2` vs `FCD3` structure version.
    pub version: FcdVersion,
    /// Two-byte status field (`fcd-file-status`).
    pub status: [u8; 2],
    /// Declared [`FileOrganization`] (`LineSequential`, `Sequential`, `Indexed`, `Relative`).
    pub organization: FileOrganization,
    /// Declared [`AccessMode`] (`Sequential`, `Random`, `Dynamic`).
    pub access_mode: AccessMode,
    /// Current open state (`None` when `fcd-open-mode & 0x80 != 0`).
    pub open_mode: Option<OpenMode>,
    /// Fixed (`true`) vs variable (`false`) record mode (`fcd-record-mode`).
    pub is_fixed: bool,
    /// Optional vs required file (`SELECT OPTIONAL`).
    pub optionality: FileOptionality,
    /// Key-of-reference index (`0 = primary`, `1.. = alternate`).
    pub key_id: u16,
    /// Effective partial/full key length (`0` = full key width).
    pub effective_key_len: u16,
    /// Filename byte length (`fcd-name-length`).
    pub filename_len: u16,
    /// Current logical record length (`fcd-current-rec-len`).
    pub current_rec_len: u32,
    /// Minimum logical record length (`fcd-min-rec-length`).
    pub min_rec_len: u32,
    /// Maximum logical record length (`fcd-max-rec-length`).
    pub max_rec_len: u32,
    /// 1-based relative record number (`fcd-rel-key`).
    pub relative_key: u64,
    /// Opaque runtime connector handle (`fcd-handle`).
    pub handle_addr: u64,
    /// Caller record buffer address (`fcd-record-address`).
    pub record_addr: u64,
    /// Caller filename buffer address (`fcd-filename-address`).
    pub filename_addr: u64,
    /// Optional KDB key-definition block address (`fcd-key-def-address`).
    pub key_def_addr: u64,
    /// Optional 256-byte collating table address (`fcd-col-seq-address`).
    pub col_seq_addr: u64,
}

impl DecodedFcd {
    /// Detects [`FcdVersion`] (`FCD2` vs `FCD3`) from the raw FCD header bytes (`bytes[0..6]`).
    ///
    /// # Arguments
    ///
    /// * `header` - At least 6 leading bytes of the FCD block.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `header.len() < 6`.
    pub fn detect_version(header: &[u8]) -> Result<FcdVersion> {
        if header.len() < 6 {
            return Err(CoblangError::InvalidDomainValue {
                domain_type: "DecodedFcd",
                value: format!("len={}", header.len()),
                reason: String::from("FCD header requires at least 6 bytes"),
            });
        }
        let ver = header.get(4).copied().unwrap_or(0);
        let blk_len = read_be_u16(header, 2);
        if ver >= 1 || blk_len >= 152 {
            Ok(FcdVersion::Fcd3)
        } else {
            Ok(FcdVersion::Fcd2)
        }
    }

    /// Decodes a complete `FCD2` (`>= 100` bytes) or `FCD3` (`>= 160` bytes) byte slice.
    ///
    /// # Arguments
    ///
    /// * `raw` - Raw FCD byte slice (`100` bytes for `FCD2`, `160` bytes for `FCD3`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `raw` is truncated.
    pub fn decode(raw: &[u8]) -> Result<Self> {
        match Self::detect_version(raw)? {
            FcdVersion::Fcd3 => decode_fcd3(raw),
            FcdVersion::Fcd2 => decode_fcd2(raw),
        }
    }

    /// Writes mutable output fields (`status`, `open_mode`, `current_rec_len`, `min_rec_len`,
    /// `max_rec_len`, `relative_key`, `handle_addr`) back into `raw`.
    ///
    /// # Arguments
    ///
    /// * `raw` - Mutable FCD byte buffer (`100` bytes for `FCD2`, `160` bytes for `FCD3`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `raw` is shorter than `self.version`'s size.
    pub fn write_back(&self, raw: &mut [u8]) -> Result<()> {
        let req = match self.version {
            FcdVersion::Fcd2 => FCD2_BYTE_LEN,
            FcdVersion::Fcd3 => FCD3_BYTE_LEN,
        };
        if raw.len() < req {
            return Err(CoblangError::InvalidDomainValue {
                domain_type: "DecodedFcd",
                value: format!("len={}", raw.len()),
                reason: format!("FCD write_back requires at least {req} bytes"),
            });
        }
        write_slice(raw, 0, &self.status);
        let open_byte = match self.open_mode {
            Some(OpenMode::Input) => 0,
            Some(OpenMode::Output) => 1,
            Some(OpenMode::Io) => 2,
            Some(OpenMode::Extend) => 3,
            None => FCD_OPEN_CLOSED,
        };
        if let Some(slot) = raw.get_mut(7) {
            *slot = open_byte;
        }
        match self.version {
            FcdVersion::Fcd3 => {
                write_slice(raw, 84, &self.current_rec_len.to_be_bytes());
                write_slice(raw, 88, &self.min_rec_len.to_be_bytes());
                write_slice(raw, 92, &self.max_rec_len.to_be_bytes());
                write_slice(raw, 104, &self.relative_key.to_be_bytes());
                write_slice(raw, 112, &self.handle_addr.to_ne_bytes());
            }
            FcdVersion::Fcd2 => {
                let cur16 = u16::try_from(self.current_rec_len).unwrap_or(u16::MAX);
                let min16 = u16::try_from(self.min_rec_len).unwrap_or(u16::MAX);
                let max16 = u16::try_from(self.max_rec_len).unwrap_or(u16::MAX);
                write_slice(raw, 28, &self.handle_addr.to_ne_bytes());
                write_slice(raw, 38, &cur16.to_be_bytes());
                write_slice(raw, 40, &min16.to_be_bytes());
                write_slice(raw, 44, &max16.to_be_bytes());
                write_slice(raw, 78, &self.relative_key.to_be_bytes());
            }
        }
        Ok(())
    }
}

/// Decodes a 160-byte `FCD3` slice into [`DecodedFcd`].
///
/// # Arguments
///
/// * `raw` - Raw byte slice (`>= 160` bytes).
fn decode_fcd3(raw: &[u8]) -> Result<DecodedFcd> {
    if raw.len() < FCD3_BYTE_LEN {
        return Err(CoblangError::InvalidDomainValue {
            domain_type: "FCD3",
            value: format!("len={}", raw.len()),
            reason: format!("FCD3 requires at least {FCD3_BYTE_LEN} bytes"),
        });
    }
    let status = [
        raw.first().copied().unwrap_or(b'0'),
        raw.get(1).copied().unwrap_or(b'0'),
    ];
    let org = decode_fcd_org(raw.get(5).copied().unwrap_or(1));
    let access = decode_fcd_access(raw.get(6).copied().unwrap_or(0));
    let open_mode = decode_fcd_open(raw.get(7).copied().unwrap_or(FCD_OPEN_CLOSED));
    let is_fixed = raw.get(8).copied().unwrap_or(1) != 0;
    let flags2 = raw.get(19).copied().unwrap_or(0);
    let other_hi = raw.get(22).copied().unwrap_or(0);
    let optionality = if (flags2 & 0x20) != 0 || (other_hi & FCD_OTHER_OPTIONAL) != 0 {
        FileOptionality::Optional
    } else {
        FileOptionality::Required
    };
    Ok(DecodedFcd {
        version: FcdVersion::Fcd3,
        status,
        organization: org,
        access_mode: access,
        open_mode,
        is_fixed,
        optionality,
        key_id: read_be_u16(raw, 61),
        effective_key_len: read_be_u16(raw, 67),
        filename_len: read_be_u16(raw, 55),
        current_rec_len: read_be_u32(raw, 84),
        min_rec_len: read_be_u32(raw, 88),
        max_rec_len: read_be_u32(raw, 92),
        relative_key: read_be_u64(raw, 104),
        handle_addr: read_ne_u64(raw, 112),
        record_addr: read_ne_u64(raw, 120),
        filename_addr: read_ne_u64(raw, 128),
        key_def_addr: read_ne_u64(raw, 144),
        col_seq_addr: read_ne_u64(raw, 152),
    })
}

/// Decodes a 100-byte `FCD2` slice into [`DecodedFcd`].
///
/// # Arguments
///
/// * `raw` - Raw byte slice (`>= 100` bytes).
fn decode_fcd2(raw: &[u8]) -> Result<DecodedFcd> {
    if raw.len() < FCD2_BYTE_LEN {
        return Err(CoblangError::InvalidDomainValue {
            domain_type: "FCD2",
            value: format!("len={}", raw.len()),
            reason: format!("FCD2 requires at least {FCD2_BYTE_LEN} bytes"),
        });
    }
    let status = [
        raw.first().copied().unwrap_or(b'0'),
        raw.get(1).copied().unwrap_or(b'0'),
    ];
    let org = decode_fcd_org(raw.get(5).copied().unwrap_or(1));
    let access = decode_fcd_access(raw.get(6).copied().unwrap_or(0));
    let open_mode = decode_fcd_open(raw.get(7).copied().unwrap_or(FCD_OPEN_CLOSED));
    let other = raw.get(14).copied().unwrap_or(0);
    let flags2 = raw.get(36).copied().unwrap_or(0);
    let optionality = if (other & FCD_OTHER_OPTIONAL) != 0 || (flags2 & 0x20) != 0 {
        FileOptionality::Optional
    } else {
        FileOptionality::Required
    };
    let is_fixed = raw.get(17).copied().unwrap_or(1) != 0;
    Ok(DecodedFcd {
        version: FcdVersion::Fcd2,
        status,
        organization: org,
        access_mode: access,
        open_mode,
        is_fixed,
        optionality,
        key_id: read_be_u16(raw, 22),
        effective_key_len: read_be_u16(raw, 26),
        filename_len: read_be_u16(raw, 10),
        current_rec_len: u32::from(read_be_u16(raw, 38)),
        min_rec_len: u32::from(read_be_u16(raw, 40)),
        max_rec_len: u32::from(read_be_u16(raw, 44)),
        relative_key: read_be_u64(raw, 78),
        handle_addr: read_ne_u64(raw, 28),
        record_addr: read_ne_u64(raw, 46),
        filename_addr: read_ne_u64(raw, 54),
        key_def_addr: read_ne_u64(raw, 62),
        col_seq_addr: read_ne_u64(raw, 70),
    })
}

/// Decodes a single key component `(offset, length)` from an `EXTFH` KDB (`KEY-DEF-BLOCK`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct KdbComponent {
    /// 0-based byte offset within the record.
    pub offset: u32,
    /// Byte length of the key component (`>= 1`).
    pub length: u32,
}

/// Decoded key entry inside an `EXTFH` KDB (`KEY-DEF-BLOCK`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KdbKeyEntry {
    /// Whether duplicate values are permitted (`0x40` / `0x02` flag in KDB key flags).
    pub allow_duplicates: bool,
    /// Optional sparse suppression character (`SUPPRESS WHEN ALL <char>`).
    pub suppress_char: Option<u8>,
    /// Ordered key byte components (`1..=16`).
    pub components: Vec<KdbComponent>,
}

/// Parses an `EXTFH` Key Definition Block (`KDB`) byte slice into ordered [`KdbKeyEntry`] descriptors.
///
/// Standard KDB layout:
/// - Header (`14` bytes): `0..2` block length (`COMP-X`), `6..8` key count (`COMP-X`).
/// - Per-key descriptor (`16` bytes each starting at offset `14`):
///   `0..2` component count (`COMP-X`), `2..4` first component byte offset in KDB (`COMP-X`),
///   `4` key flags (`0x40` = duplicates, `0x02` = sparse), `6` sparse byte.
/// - Per-component descriptor (`10` bytes each):
///   `2..6` 0-based record offset (`COMP-X` 4-byte, or 2-byte at `2..4` when `4..6 == 0`),
///   `6..10` byte length (`COMP-X` 4-byte, or 2-byte at `4..6` in compact layout).
///
/// # Arguments
///
/// * `kdb` - Raw KDB byte buffer.
///
/// # Errors
///
/// Returns [`CoblangError::InvalidDomainValue`] if `kdb` is malformed or truncated.
pub fn parse_kdb_block(kdb: &[u8]) -> Result<Vec<KdbKeyEntry>> {
    if kdb.len() < 14 {
        return Err(CoblangError::InvalidDomainValue {
            domain_type: "KDB",
            value: format!("len={}", kdb.len()),
            reason: String::from("KDB header requires at least 14 bytes"),
        });
    }
    let key_count = usize::from(read_be_u16(kdb, 6));
    let mut keys = Vec::with_capacity(key_count);
    for idx in 0..key_count {
        let kd_off = 14_usize.saturating_add(idx.saturating_mul(16));
        if kd_off.saturating_add(16) > kdb.len() {
            return Err(CoblangError::InvalidDomainValue {
                domain_type: "KDB",
                value: format!("key={idx}"),
                reason: String::from("KDB key descriptor extends past buffer"),
            });
        }
        let comp_count = usize::from(read_be_u16(kdb, kd_off).max(1));
        let comp_base = usize::from(read_be_u16(kdb, kd_off + 2));
        let key_flags = kdb.get(kd_off + 4).copied().unwrap_or(0);
        let sparse_ch = kdb.get(kd_off + 6).copied().unwrap_or(0);
        let allow_duplicates = (key_flags & 0x42) != 0 && idx > 0;
        let suppress_char =
            ((key_flags & 0x08) != 0 || (key_flags & 0x01) != 0).then_some(sparse_ch);

        let mut comps = Vec::with_capacity(comp_count);
        for c_idx in 0..comp_count {
            let c_off = comp_base.saturating_add(c_idx.saturating_mul(10));
            if c_off.saturating_add(10) > kdb.len() {
                return Err(CoblangError::InvalidDomainValue {
                    domain_type: "KDB",
                    value: format!("comp_off={c_off}"),
                    reason: String::from("KDB component descriptor extends past buffer"),
                });
            }
            let off32 = read_be_u32(kdb, c_off + 2);
            let len32 = read_be_u32(kdb, c_off + 6);
            let (offset, length) = if len32 > 0 {
                (off32, len32)
            } else {
                (
                    u32::from(read_be_u16(kdb, c_off + 2)),
                    u32::from(read_be_u16(kdb, c_off + 4)).max(1),
                )
            };
            comps.push(KdbComponent {
                offset,
                length: length.max(1),
            });
        }
        keys.push(KdbKeyEntry {
            allow_duplicates,
            suppress_char,
            components: comps,
        });
    }
    Ok(keys)
}

/// Maps `fcd-organization` byte to [`FileOrganization`].
///
/// # Arguments
///
/// * `b` - Raw `fcd-organization` byte.
#[must_use]
const fn decode_fcd_org(b: u8) -> FileOrganization {
    match b {
        0 => FileOrganization::LineSequential,
        2 => FileOrganization::Indexed,
        3 => FileOrganization::Relative,
        _ => FileOrganization::Sequential,
    }
}

/// Maps `fcd-access-mode` byte to [`AccessMode`].
///
/// # Arguments
///
/// * `b` - Raw `fcd-access-mode` byte.
#[must_use]
const fn decode_fcd_access(b: u8) -> AccessMode {
    match b & 0x03 {
        1 => AccessMode::Random,
        2 => AccessMode::Dynamic,
        _ => AccessMode::Sequential,
    }
}

/// Maps `fcd-open-mode` byte to `Option<OpenMode>`.
///
/// # Arguments
///
/// * `b` - Raw `fcd-open-mode` byte.
#[must_use]
const fn decode_fcd_open(b: u8) -> Option<OpenMode> {
    if (b & FCD_OPEN_CLOSED) != 0 {
        return None;
    }
    match b & 0x0F {
        0 => Some(OpenMode::Input),
        1 => Some(OpenMode::Output),
        2 => Some(OpenMode::Io),
        3 => Some(OpenMode::Extend),
        _ => None,
    }
}

/// Reads a big-endian `u16` at `offset` (`0` if out of bounds).
///
/// # Arguments
///
/// * `buf` - Source byte slice.
/// * `offset` - Starting byte offset.
#[must_use]
fn read_be_u16(buf: &[u8], offset: usize) -> u16 {
    let b0 = buf.get(offset).copied().unwrap_or(0);
    let b1 = buf.get(offset.saturating_add(1)).copied().unwrap_or(0);
    u16::from_be_bytes([b0, b1])
}

/// Reads a big-endian `u32` at `offset` (`0` if out of bounds).
///
/// # Arguments
///
/// * `buf` - Source byte slice.
/// * `offset` - Starting byte offset.
#[must_use]
fn read_be_u32(buf: &[u8], offset: usize) -> u32 {
    let mut arr = [0_u8; 4];
    if let Some(src) = buf.get(offset..offset.saturating_add(4)) {
        arr.copy_from_slice(src);
    }
    u32::from_be_bytes(arr)
}

/// Reads a big-endian `u64` at `offset` (`0` if out of bounds).
///
/// # Arguments
///
/// * `buf` - Source byte slice.
/// * `offset` - Starting byte offset.
#[must_use]
fn read_be_u64(buf: &[u8], offset: usize) -> u64 {
    let mut arr = [0_u8; 8];
    if let Some(src) = buf.get(offset..offset.saturating_add(8)) {
        arr.copy_from_slice(src);
    }
    u64::from_be_bytes(arr)
}

/// Reads a native-endian 64-bit pointer word at `offset` (`0` if out of bounds).
///
/// # Arguments
///
/// * `buf` - Source byte slice.
/// * `offset` - Starting byte offset.
#[must_use]
fn read_ne_u64(buf: &[u8], offset: usize) -> u64 {
    let mut arr = [0_u8; 8];
    if let Some(src) = buf.get(offset..offset.saturating_add(8)) {
        arr.copy_from_slice(src);
    }
    u64::from_ne_bytes(arr)
}

/// Copies `src` into `dst[offset..offset + src.len()]` when in bounds.
///
/// # Arguments
///
/// * `dst` - Destination byte buffer.
/// * `offset` - Starting byte offset.
/// * `src` - Source bytes to write.
fn write_slice(dst: &mut [u8], offset: usize, src: &[u8]) {
    if let Some(target) = dst.get_mut(offset..offset.saturating_add(src.len())) {
        target.copy_from_slice(src);
    }
}
