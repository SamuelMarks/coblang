//! Clean-room `EXTFH` File Control Description (`FCD2` 100/124-byte & `FCD3` 180/216-byte) codecs,
//! KDB (`KEY-DEF`) key-definition block encoder/decoder, 2-byte operation codes, I/O trace
//! formatting, and embedded public copybooks.

use core::fmt::Write as _;

use coblang_common::{CoblangError, FileStatusCode, PointerByteWidth, Result};

use crate::types::{
    AccessMode, CloseDisposition, FileOptionality, FileOrganization, OpenMode, StartRelation,
};

/// Clean-room `xfhfcd.cpy` (default 64-bit `FCD3`) copybook text embedded for compiler/test consumers.
pub const XFHFCD_CPY: &str = include_str!("../copy/xfhfcd.cpy");

/// Clean-room `xfhfcd3.cpy` (`FCD3`) copybook text embedded for compiler/test consumers.
pub const XFHFCD3_CPY: &str = include_str!("../copy/xfhfcd3.cpy");

/// Minimum byte length of a compact 32-bit `FCD2` block (`100` bytes).
pub const FCD2_BYTE_LEN: usize = 100;

/// Byte length of a legacy `FCD2` COBOL block with 64-bit `USAGE POINTER` fields (`124` bytes).
pub const FCD2_64_BYTE_LEN: usize = 124;

/// Byte length of a 32-bit `FCD3` block (`144` fixed bytes + `9 * 4`-byte pointers = `180` bytes).
pub const FCD3_32_BYTE_LEN: usize = 180;

/// Byte length of a 64-bit `FCD3` block (`144` fixed bytes + `9 * 8`-byte pointers = `216` bytes).
pub const FCD3_BYTE_LEN: usize = 216;

/// Returns the canonical `FCD3` byte length (`180` or `216`) for `ptr_width`.
///
/// # Arguments
///
/// * `ptr_width` - Target pointer storage width (`Bytes4` or `Bytes8`).
#[must_use]
pub const fn active_target_fcd3_byte_len(ptr_width: PointerByteWidth) -> usize {
    match ptr_width {
        PointerByteWidth::Bytes4 => FCD3_32_BYTE_LEN,
        PointerByteWidth::Bytes8 => FCD3_BYTE_LEN,
    }
}

/// Returns the byte offset of the `slot_idx`-th trailing `FCD3` pointer slot (`144 + slot_idx * ptr_width`).
///
/// # Arguments
///
/// * `slot_idx` - 0-based `FCD3` pointer slot index (`0 = handle`, `1 = record`, `2 = filename`, `4 = kdb`, `5 = col_seq`).
/// * `ptr_width` - Target pointer storage width (`Bytes4` or `Bytes8`).
#[must_use]
pub const fn fcd3_pointer_slot_offset(slot_idx: usize, ptr_width: PointerByteWidth) -> usize {
    144 + slot_idx * (ptr_width.as_u8() as usize)
}

/// Writes `addr` as a native-endian 4-byte (`Bytes4`) or 8-byte (`Bytes8`) pointer into `FCD3` slot `slot_idx`.
///
/// # Arguments
///
/// * `fcd_buf` - Mutable `FCD3` byte buffer (`>= 180` bytes for `Bytes4`, `>= 216` bytes for `Bytes8`).
/// * `slot_idx` - 0-based trailing `FCD3` pointer slot index (`0..9`).
/// * `addr` - Pointer address value.
/// * `ptr_width` - Target pointer storage width (`Bytes4` or `Bytes8`).
pub fn write_fcd3_pointer_slot(
    fcd_buf: &mut [u8],
    slot_idx: usize,
    addr: u64,
    ptr_width: PointerByteWidth,
) {
    let off = fcd3_pointer_slot_offset(slot_idx, ptr_width);
    match ptr_width {
        PointerByteWidth::Bytes4 => {
            let p32 = u32::try_from(addr).unwrap_or(u32::MAX);
            write_slice(fcd_buf, off, &p32.to_ne_bytes());
        }
        PointerByteWidth::Bytes8 => {
            write_slice(fcd_buf, off, &addr.to_ne_bytes());
        }
    }
}

/// `fcd-open-mode` flag bit indicating the connector is currently closed (`0x80`).
pub const FCD_OPEN_CLOSED: u8 = 0x80;

/// `fcd-other-flags` bit indicating `SELECT OPTIONAL` (`0x80`).
pub const FCD_OTHER_OPTIONAL: u8 = 0x80;

/// `fcd-other-flags` bit indicating `ASSIGN EXTERNAL` environment resolution (`0x10`).
pub const FCD_OTHER_EXTERNAL_NAME: u8 = 0x10;

/// Strongly-typed `EXTFH` File Control Description structure version (`FCD2` vs `FCD3`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FcdVersion {
    /// Legacy `FCD2` (`version == 0`: `100` compact bytes or `124` 64-bit COBOL bytes).
    Fcd2,
    /// Modern 64-bit `FCD3` (`version >= 1`, `216` bytes).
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
    /// Random/direct keyed `READ`.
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
///
/// # Errors
///
/// Returns `CoblangError::InvalidDomainValue` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
fn decode_fa_subopcode(sub: u8) -> Result<ExtfhOp> {
    match sub {
        0x00 | 0x04 | 0x08 => Ok(ExtfhOp::Open(OpenMode::Input)),
        0x01 | 0x05 => Ok(ExtfhOp::Open(OpenMode::Output)),
        0x02 => Ok(ExtfhOp::Open(OpenMode::Io)),
        0x03 => Ok(ExtfhOp::Open(OpenMode::Extend)),
        0x0E | 0x0F => Ok(ExtfhOp::Unlock),
        0x80 => Ok(ExtfhOp::Close(CloseDisposition::Normal)),
        0x81 => Ok(ExtfhOp::Close(CloseDisposition::WithLock)),
        0x82 => Ok(ExtfhOp::Close(CloseDisposition::NoRewind)),
        0x84..=0x86 => Ok(ExtfhOp::Close(CloseDisposition::ReelUnit)),
        0x8C | 0xDE | 0xDF | 0xF9 => Ok(ExtfhOp::ReadPrevious),
        0x8D | 0x90 | 0x95 | 0xCA | 0xD4 | 0xD5 | 0xD8 | 0xD9 | 0xF5 => Ok(ExtfhOp::ReadNext),
        0x8E | 0x8F | 0x96 | 0xC9 | 0xD6 | 0xD7 | 0xDA | 0xDB | 0xF6 => Ok(ExtfhOp::ReadRandom),
        0xDC => Ok(ExtfhOp::Commit),
        0xDD => Ok(ExtfhOp::Rollback),
        0xE1..=0xE6 | 0xF3 => Ok(ExtfhOp::Write),
        0xE8 | 0xE9 => Ok(ExtfhOp::Start(StartRelation::Equal)),
        0xEA => Ok(ExtfhOp::Start(StartRelation::Greater)),
        0xEB => Ok(ExtfhOp::Start(StartRelation::GreaterOrEqual)),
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

/// Pure-Rust decoded snapshot of an `FCD2` (`100`/`124`-byte) or `FCD3` (`216`-byte) control block.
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
    /// Fixed (`true`) vs variable (`false`) record mode (`fcd-recording-mode == 0`).
    pub is_fixed: bool,
    /// Optional vs required file (`SELECT OPTIONAL`).
    pub optionality: FileOptionality,
    /// Whether `fcd-other-flags` sets `FCD--EXTERNAL-NAME` (`0x10`).
    pub external_name: bool,
    /// Key-of-reference index (`0 = primary`, `1.. = alternate`).
    pub key_id: u16,
    /// Advancing line count (`fcd-line-count`).
    pub line_count: u16,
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
        if ver == 1 || blk_len >= 152 {
            Ok(FcdVersion::Fcd3)
        } else {
            Ok(FcdVersion::Fcd2)
        }
    }

    /// Returns the minimum byte size required in memory for an FCD of `version` under the host pointer width.
    ///
    /// # Arguments
    ///
    /// * `header` - Leading FCD header slice (`>= 6` bytes) used to inspect version and declared length.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `header.len() < 6`.
    pub fn required_byte_len(header: &[u8]) -> Result<usize> {
        Self::required_byte_len_for_pointer_width(header, PointerByteWidth::default())
    }

    /// Returns the minimum byte size required in memory for an FCD of `version` under `ptr_width`.
    ///
    /// # Arguments
    ///
    /// * `header` - Leading FCD header slice (`>= 6` bytes) used to inspect version and declared length.
    /// * `ptr_width` - Target pointer byte width (`Bytes4` -> `100`/`180` default, `Bytes8` -> `124`/`216` default).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `header.len() < 6`.
    pub fn required_byte_len_for_pointer_width(
        header: &[u8],
        ptr_width: PointerByteWidth,
    ) -> Result<usize> {
        let ver = Self::detect_version(header)?;
        let declared = usize::from(read_be_u16(header, 2));
        Ok(match ver {
            FcdVersion::Fcd3 => {
                let default_len = active_target_fcd3_byte_len(ptr_width);
                if declared == FCD3_32_BYTE_LEN {
                    FCD3_32_BYTE_LEN
                } else if declared == 0 {
                    default_len
                } else {
                    declared.max(default_len)
                }
            }
            FcdVersion::Fcd2 => {
                if declared >= FCD2_64_BYTE_LEN {
                    declared
                } else if declared == 0 {
                    match ptr_width {
                        PointerByteWidth::Bytes4 => FCD2_BYTE_LEN,
                        PointerByteWidth::Bytes8 => FCD2_64_BYTE_LEN,
                    }
                } else {
                    declared.max(FCD2_BYTE_LEN)
                }
            }
        })
    }

    /// Decodes a complete `FCD2` (`>= 100` bytes) or `FCD3` (`>= 180` bytes) byte slice.
    ///
    /// # Arguments
    ///
    /// * `raw` - Raw FCD byte slice (`100` or `124` bytes for `FCD2`, `180` or `216` bytes for `FCD3`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `raw` is shorter than the version size.
    pub fn decode(raw: &[u8]) -> Result<Self> {
        match Self::detect_version(raw)? {
            FcdVersion::Fcd2 => decode_fcd2(raw),
            FcdVersion::Fcd3 => decode_fcd3(raw),
        }
    }

    /// Writes mutable output fields (`status`, `organization`, `open_mode`, `current_rec_len`,
    /// `min_rec_len`, `max_rec_len`, `relative_key`, `handle_addr`) back into `raw`.
    ///
    /// # Arguments
    ///
    /// * `raw` - Mutable FCD byte buffer (`>= 100` bytes for `FCD2`, `>= 180` bytes for `FCD3`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `raw` is shorter than the version size.
    pub fn write_back(&self, raw: &mut [u8]) -> Result<()> {
        let min_len = match self.version {
            FcdVersion::Fcd2 => FCD2_BYTE_LEN,
            FcdVersion::Fcd3 => FCD3_32_BYTE_LEN,
        };
        if raw.len() < min_len {
            return Err(CoblangError::InvalidDomainValue {
                domain_type: "DecodedFcd",
                value: format!("len={}", raw.len()),
                reason: format!("FCD write_back requires at least {min_len} bytes"),
            });
        }
        write_slice(raw, 0, &self.status);
        write_slice(raw, 5, &[encode_fcd_org(self.organization)]);
        let open_byte = match self.open_mode {
            Some(OpenMode::Input) => 0,
            Some(OpenMode::Output) => 1,
            Some(OpenMode::Io) => 2,
            Some(OpenMode::Extend) => 3,
            None => FCD_OPEN_CLOSED,
        };
        write_slice(raw, 7, &[open_byte]);
        let declared = usize::from(read_be_u16(raw, 2));
        match self.version {
            FcdVersion::Fcd3 => {
                write_slice(raw, 88, &self.current_rec_len.to_be_bytes());
                write_slice(raw, 92, &self.min_rec_len.to_be_bytes());
                write_slice(raw, 96, &self.max_rec_len.to_be_bytes());
                write_slice(raw, 136, &self.relative_key.to_be_bytes());
                if raw.len() >= FCD3_BYTE_LEN && declared != FCD3_32_BYTE_LEN {
                    write_slice(raw, 144, &self.handle_addr.to_ne_bytes());
                } else {
                    let h32 = u32::try_from(self.handle_addr).unwrap_or(u32::MAX);
                    write_slice(raw, 144, &h32.to_ne_bytes());
                }
            }
            FcdVersion::Fcd2 if raw.len() >= FCD2_64_BYTE_LEN && declared != FCD2_BYTE_LEN => {
                let cur16 = u16::try_from(self.current_rec_len).unwrap_or(u16::MAX);
                let min16 = u16::try_from(self.min_rec_len).unwrap_or(u16::MAX);
                let max16 = u16::try_from(self.max_rec_len).unwrap_or(u16::MAX);
                let rel32 = u32::try_from(self.relative_key).unwrap_or(u32::MAX);
                write_slice(raw, 28, &self.handle_addr.to_ne_bytes());
                write_slice(raw, 42, &max16.to_be_bytes());
                write_slice(raw, 47, &rel32.to_be_bytes());
                write_slice(raw, 52, &cur16.to_be_bytes());
                write_slice(raw, 54, &min16.to_be_bytes());
            }
            FcdVersion::Fcd2 => {
                let cur16 = u16::try_from(self.current_rec_len).unwrap_or(u16::MAX);
                let min16 = u16::try_from(self.min_rec_len).unwrap_or(u16::MAX);
                let max16 = u16::try_from(self.max_rec_len).unwrap_or(u16::MAX);
                let rel32 = u32::try_from(self.relative_key).unwrap_or(u32::MAX);
                let h32 = u32::try_from(self.handle_addr).unwrap_or(u32::MAX);
                write_slice(raw, 28, &h32.to_ne_bytes());
                write_slice(raw, 38, &max16.to_be_bytes());
                write_slice(raw, 43, &rel32.to_be_bytes());
                write_slice(raw, 48, &cur16.to_be_bytes());
                write_slice(raw, 50, &min16.to_be_bytes());
            }
        }
        Ok(())
    }
}

/// Decodes a `180`-byte 32-bit or `216`-byte 64-bit `FCD3` slice into [`DecodedFcd`].
///
/// # Arguments
///
/// * `raw` - Raw byte slice (`>= 180` bytes).
///
/// # Errors
///
/// Returns `CoblangError::InvalidDomainValue` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
fn decode_fcd3(raw: &[u8]) -> Result<DecodedFcd> {
    if raw.len() < FCD3_32_BYTE_LEN {
        return Err(CoblangError::InvalidDomainValue {
            domain_type: "FCD3",
            value: format!("len={}", raw.len()),
            reason: format!("FCD3 requires at least {FCD3_32_BYTE_LEN} bytes"),
        });
    }
    let status = [
        raw.first().copied().unwrap_or(b'0'),
        raw.get(1).copied().unwrap_or(b'0'),
    ];
    let org = decode_fcd_org(raw.get(5).copied().unwrap_or(1));
    let access = decode_fcd_access(raw.get(6).copied().unwrap_or(0));
    let open_mode = decode_fcd_open(raw.get(7).copied().unwrap_or(FCD_OPEN_CLOSED));
    let is_fixed = raw.get(8).copied().unwrap_or(0) == 0;
    let flags2 = raw.get(19).copied().unwrap_or(0);
    let other_flags = raw.get(22).copied().unwrap_or(0);
    let optionality = if (flags2 & 0x20) != 0 || (other_flags & FCD_OTHER_OPTIONAL) != 0 {
        FileOptionality::Optional
    } else {
        FileOptionality::Required
    };
    let external_name = (other_flags & FCD_OTHER_EXTERNAL_NAME) != 0;
    let declared = usize::from(read_be_u16(raw, 2));
    let (handle_addr, record_addr, filename_addr, key_def_addr, col_seq_addr) =
        if raw.len() >= FCD3_BYTE_LEN && declared != FCD3_32_BYTE_LEN {
            (
                read_ne_u64(raw, 144),
                read_ne_u64(raw, 152),
                read_ne_u64(raw, 160),
                read_ne_u64(raw, 176),
                read_ne_u64(raw, 184),
            )
        } else {
            (
                u64::from(read_ne_u32(raw, 144)),
                u64::from(read_ne_u32(raw, 148)),
                u64::from(read_ne_u32(raw, 152)),
                u64::from(read_ne_u32(raw, 160)),
                u64::from(read_ne_u32(raw, 164)),
            )
        };
    Ok(DecodedFcd {
        version: FcdVersion::Fcd3,
        status,
        organization: org,
        access_mode: access,
        open_mode,
        is_fixed,
        optionality,
        external_name,
        key_id: read_be_u16(raw, 60),
        line_count: read_be_u16(raw, 62),
        effective_key_len: read_be_u16(raw, 66),
        filename_len: read_be_u16(raw, 54),
        current_rec_len: read_be_u32(raw, 88),
        min_rec_len: read_be_u32(raw, 92),
        max_rec_len: read_be_u32(raw, 96),
        relative_key: read_be_u64(raw, 136),
        handle_addr,
        record_addr,
        filename_addr,
        key_def_addr,
        col_seq_addr,
    })
}

/// Decodes a `124`-byte 64-bit COBOL `FCD2` or `100`-byte 32-bit `FCD2` slice into [`DecodedFcd`].
///
/// # Arguments
///
/// * `raw` - Raw byte slice (`>= 100` bytes).
///
/// # Errors
///
/// Returns `CoblangError::InvalidDomainValue` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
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
    let declared = usize::from(read_be_u16(raw, 2));
    if raw.len() >= FCD2_64_BYTE_LEN && declared != FCD2_BYTE_LEN {
        let other = raw.get(25).copied().unwrap_or(0);
        let flags2 = raw.get(115).copied().unwrap_or(0);
        let optionality = if (other & FCD_OTHER_OPTIONAL) != 0 || (flags2 & 0x20) != 0 {
            FileOptionality::Optional
        } else {
            FileOptionality::Required
        };
        let external_name = (other & FCD_OTHER_EXTERNAL_NAME) != 0;
        let is_fixed = raw.get(51).copied().unwrap_or(0) == 0;
        return Ok(DecodedFcd {
            version: FcdVersion::Fcd2,
            status,
            organization: org,
            access_mode: access,
            open_mode,
            is_fixed,
            optionality,
            external_name,
            key_id: read_be_u16(raw, 56),
            line_count: 0,
            effective_key_len: read_be_u16(raw, 58),
            filename_len: read_be_u16(raw, 11),
            current_rec_len: u32::from(read_be_u16(raw, 52)),
            min_rec_len: u32::from(read_be_u16(raw, 54)),
            max_rec_len: u32::from(read_be_u16(raw, 42)),
            relative_key: u64::from(read_be_u32(raw, 47)),
            handle_addr: read_ne_u64(raw, 28),
            record_addr: read_ne_u64(raw, 60),
            filename_addr: read_ne_u64(raw, 68),
            key_def_addr: read_ne_u64(raw, 76),
            col_seq_addr: read_ne_u64(raw, 84),
        });
    }
    let other = raw.get(25).copied().unwrap_or(0);
    let flags2 = raw.get(91).copied().unwrap_or(0);
    let optionality = if (other & FCD_OTHER_OPTIONAL) != 0 || (flags2 & 0x20) != 0 {
        FileOptionality::Optional
    } else {
        FileOptionality::Required
    };
    let external_name = (other & FCD_OTHER_EXTERNAL_NAME) != 0;
    let is_fixed = raw.get(47).copied().unwrap_or(0) == 0;
    Ok(DecodedFcd {
        version: FcdVersion::Fcd2,
        status,
        organization: org,
        access_mode: access,
        open_mode,
        is_fixed,
        optionality,
        external_name,
        key_id: read_be_u16(raw, 52),
        line_count: 0,
        effective_key_len: read_be_u16(raw, 54),
        filename_len: read_be_u16(raw, 11),
        current_rec_len: u32::from(read_be_u16(raw, 48)),
        min_rec_len: u32::from(read_be_u16(raw, 50)),
        max_rec_len: u32::from(read_be_u16(raw, 38)),
        relative_key: u64::from(read_be_u32(raw, 43)),
        handle_addr: u64::from(read_ne_u32(raw, 28)),
        record_addr: u64::from(read_ne_u32(raw, 56)),
        filename_addr: u64::from(read_ne_u32(raw, 60)),
        key_def_addr: u64::from(read_ne_u32(raw, 64)),
        col_seq_addr: u64::from(read_ne_u32(raw, 68)),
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
    /// Whether duplicate values are permitted (`0x40` flag in KDB key flags).
    pub allow_duplicates: bool,
    /// Optional sparse suppression character (`SUPPRESS WHEN ALL <char>`, `0x02` flag).
    pub suppress_char: Option<u8>,
    /// Whether the key represents a numeric data item (`0x20` component descriptor/type).
    pub is_numeric: bool,
    /// Ordered key byte components (`1..=16`).
    pub components: Vec<KdbComponent>,
}

/// Parses an `EXTFH` Key Definition Block (`KDB`) byte slice into ordered [`KdbKeyEntry`] descriptors.
///
/// Standard KDB layout:
/// - Header (`14` bytes): `0..2` block length (`COMP-X`), `6..8` key count (`COMP-X`).
/// - Per-key descriptor (`16` bytes each starting at offset `14`):
///   `0..2` component count (`COMP-X`), `2..4` first component byte offset in KDB (`COMP-X`,
///   defaulting to sequential `14 + key_count * 16 + ...` when `0`),
///   `4` key flags (`0x40` = duplicates, `0x02` = sparse), `6` sparse byte.
/// - Per-component descriptor (`10` bytes each):
///   `0` descriptor (`0x20` = numeric), `1` type (`0x20` = numeric),
///   `2..6` 0-based record offset (`COMP-X` 4-byte, or 2-byte at `2..4` when `6..10 == 0`),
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
    let min_comp_region = 14_usize.saturating_add(key_count.saturating_mul(16));
    let mut next_implicit_comp_off = min_comp_region;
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
        let raw_comp_count = read_be_u16(kdb, kd_off);
        let comp_count = usize::from(if raw_comp_count == 0 || raw_comp_count == 0x2020 {
            1
        } else {
            raw_comp_count
        });
        let raw_comp_base = usize::from(read_be_u16(kdb, kd_off + 2));
        let comp_base = if raw_comp_base < min_comp_region || raw_comp_base == 0x2020 {
            next_implicit_comp_off
        } else {
            raw_comp_base
        };
        next_implicit_comp_off = comp_base.saturating_add(comp_count.saturating_mul(10));

        let key_flags = kdb.get(kd_off + 4).copied().unwrap_or(0);
        let sparse_ch = kdb.get(kd_off + 6).copied().unwrap_or(0);
        let allow_duplicates = (key_flags & 0x40) != 0 && idx > 0;
        let suppress_char = ((key_flags & 0x0B) != 0).then_some(sparse_ch);

        let mut comps = Vec::with_capacity(comp_count);
        let mut is_numeric = false;
        for c_idx in 0..comp_count {
            let c_off = comp_base.saturating_add(c_idx.saturating_mul(10));
            if c_off.saturating_add(10) > kdb.len() {
                return Err(CoblangError::InvalidDomainValue {
                    domain_type: "KDB",
                    value: format!("comp_off={c_off}"),
                    reason: String::from("KDB component descriptor extends past buffer"),
                });
            }
            let c_type = kdb.get(c_off + 1).copied().unwrap_or(0);
            let off32 = read_be_u32(kdb, c_off + 2);
            let len32 = read_be_u32(kdb, c_off + 6);
            if (c_type & 0x20) != 0 && off32 != 0x2020_2020 {
                is_numeric = true;
            }
            let (offset, length) = if len32 > 0 {
                let eff_off = if off32 == 0x2020_2020 { 0 } else { off32 };
                (eff_off, len32)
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
            is_numeric,
            components: comps,
        });
    }
    Ok(keys)
}

/// Encodes `keys` into a caller-supplied KDB (`KEY-DEF`) byte slice (`0x0006` `OP-QUERY-FILE`),
/// returning the total populated KDB byte span.
///
/// # Arguments
///
/// * `keys` - Ordered primary + alternate [`KdbKeyEntry`] definitions.
/// * `kdb` - Mutable KDB byte buffer (`>= 14 + keys.len() * 16 + total_components * 10` bytes).
///
/// # Errors
///
/// Returns [`CoblangError::InvalidDomainValue`] if `kdb` is too small to hold `keys`.
pub fn encode_kdb_block(keys: &[KdbKeyEntry], kdb: &mut [u8]) -> Result<usize> {
    let total_comps: usize = keys.iter().map(|k| k.components.len()).sum();
    let comp_region_start = 14_usize.saturating_add(keys.len().saturating_mul(16));
    let required = comp_region_start.saturating_add(total_comps.saturating_mul(10));
    if kdb.len() < required {
        return Err(CoblangError::InvalidDomainValue {
            domain_type: "KDB",
            value: format!("len={}", kdb.len()),
            reason: format!("KDB encode requires at least {required} bytes"),
        });
    }
    if read_be_u16(kdb, 0) == 0 {
        let len16 = u16::try_from(required).unwrap_or(u16::MAX);
        write_slice(kdb, 0, &len16.to_be_bytes());
    }
    let nkeys16 = u16::try_from(keys.len()).unwrap_or(u16::MAX);
    write_slice(kdb, 6, &nkeys16.to_be_bytes());

    let mut comp_cursor = comp_region_start;
    for (idx, key) in keys.iter().enumerate() {
        let kd_off = 14_usize.saturating_add(idx.saturating_mul(16));
        let cnt16 = u16::try_from(key.components.len()).unwrap_or(u16::MAX);
        let off16 = u16::try_from(comp_cursor).unwrap_or(u16::MAX);
        let mut flags = 0_u8;
        if idx > 0 && key.allow_duplicates {
            flags |= 0x40;
        }
        if key.suppress_char.is_some() {
            flags |= 0x02;
        }
        let sparse = key.suppress_char.unwrap_or(0);
        write_slice(kdb, kd_off, &cnt16.to_be_bytes());
        write_slice(kdb, kd_off + 2, &off16.to_be_bytes());
        write_slice(kdb, kd_off + 4, &[flags, 0, sparse]);

        let desc_type = if key.is_numeric { 0x20_u8 } else { 0_u8 };
        for comp in &key.components {
            write_slice(kdb, comp_cursor, &[desc_type, desc_type]);
            write_slice(kdb, comp_cursor + 2, &comp.offset.to_be_bytes());
            write_slice(kdb, comp_cursor + 6, &comp.length.to_be_bytes());
            comp_cursor = comp_cursor.saturating_add(10);
        }
    }
    Ok(required)
}

/// Optional key or relative-record annotation attached to an [`IoTraceEvent`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IoTraceKeyInfo<'a> {
    /// No key or slot annotation.
    None,
    /// Indexed key slice (`raw` bytes and `is_numeric` display flag).
    IndexedKey {
        /// Raw key bytes inspected by `START` or random `READ`.
        raw: &'a [u8],
        /// Whether the key item is numeric (`Key :  123` vs `Key : 'ABC'`).
        is_numeric: bool,
    },
    /// 1-based `RELATIVE KEY` slot and declared decimal digit width (`Record# :  00001`).
    RelativeSlot {
        /// 1-based slot number.
        slot: u64,
        /// Zero-padded decimal width (`>= 5` default).
        digits: u8,
    },
}

/// Structured File I/O trace event formatted by [`format_io_trace_entry`] (`COB_TRACE_IO`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IoTraceEvent<'a> {
    /// Operation label (`"OPEN INPUT"`, `"OPEN OUTPUT"`, `"OPEN I_O"`, `"READ Sequential"`, `"READ"`, `"WRITE"`, etc.).
    pub op_label: &'a str,
    /// Logical COBOL file connector name (e.g. `"TSPFILE"`).
    pub file_name: &'a str,
    /// Optional resolved path suffix shown on `OPEN` (`Some("testisam")` -> `-> 'testisam'`).
    pub open_target: Option<&'a str>,
    /// Resulting 2-byte [`FileStatusCode`].
    pub status: FileStatusCode,
    /// Optional record payload bytes to dump (`WRITE`, `REWRITE`, `DELETE`, or successful `READ`).
    pub record: Option<&'a [u8]>,
    /// Optional `Key : ...` or `Record# : ...` trailer.
    pub key_info: IoTraceKeyInfo<'a>,
}

/// Formats an [`IoTraceEvent`] into GnuCOBOL-compatible `COB_TRACE_IO` lines.
///
/// # Arguments
///
/// * `ev` - Structured [`IoTraceEvent`] describing the completed file operation.
#[must_use]
pub fn format_io_trace_entry(ev: &IoTraceEvent<'_>) -> String {
    let st_bytes = ev.status.as_bytes();
    let s0 = char::from(st_bytes.first().copied().unwrap_or(b'0'));
    let s1 = char::from(st_bytes.get(1).copied().unwrap_or(b'0'));
    let mut out = String::new();
    match ev.open_target {
        Some(target) => {
            let _ignored = writeln!(
                out,
                "            {} {} -> '{target}' Status: {s0}{s1}",
                ev.op_label, ev.file_name
            );
        }
        None => {
            let _ignored = writeln!(
                out,
                "            {} {} Status: {s0}{s1}",
                ev.op_label, ev.file_name
            );
        }
    }
    if let Some(rec) = ev.record {
        append_trace_record_dump(&mut out, rec);
    }
    match &ev.key_info {
        IoTraceKeyInfo::None => {}
        IoTraceKeyInfo::IndexedKey { raw, is_numeric } => {
            append_trace_key_line(&mut out, raw, *is_numeric);
        }
        IoTraceKeyInfo::RelativeSlot { slot, digits } => {
            let width = usize::from((*digits).max(5));
            let _ignored = writeln!(out, "        Record# :  {slot:0width$}");
        }
    }
    out
}

/// Appends printable 80-column or hex/ASCII 32-byte record dump lines to `out`.
///
/// # Arguments
///
/// * `out` - Destination trace buffer.
/// * `rec` - Record byte slice.
fn append_trace_record_dump(out: &mut String, rec: &[u8]) {
    if rec.is_empty() {
        out.push_str("         Record : ''\n");
        return;
    }
    if rec.iter().all(|&b| (0x20..=0x7E).contains(&b)) {
        for (chunk_idx, chunk) in rec.chunks(80).enumerate() {
            let text = String::from_utf8_lossy(chunk);
            if chunk_idx == 0 {
                let _ignored = writeln!(out, "         Record : '{text}'");
            } else {
                let off = chunk_idx.saturating_mul(80);
                let _ignored = writeln!(out, "{off:>17}:'    {text}'");
            }
        }
    } else {
        let chunks: Vec<&[u8]> = rec.chunks(32).collect();
        let last_idx = chunks.len().saturating_sub(1);
        for (chunk_idx, chunk) in chunks.into_iter().enumerate() {
            let has_more = chunk_idx < last_idx;
            if chunk_idx == 0 {
                out.push_str("         Record : ");
            } else {
                out.push_str("                  ");
            }
            for (g_idx, grp) in chunk.chunks(4).enumerate() {
                if g_idx > 0 {
                    out.push(' ');
                }
                for &b in grp {
                    out.push(' ');
                    out.push(if (0x20..=0x7E).contains(&b) {
                        char::from(b)
                    } else {
                        ' '
                    });
                }
            }
            if has_more {
                out.push_str(" _\n");
            } else {
                out.push_str("  _\n");
            }
            let one_based = chunk_idx.saturating_mul(32).saturating_add(1);
            let _ignored = write!(out, "{one_based:>15} x ");
            for (g_idx, grp) in chunk.chunks(4).enumerate() {
                if g_idx > 0 {
                    out.push(' ');
                }
                for &b in grp {
                    let _ignored = write!(out, "{b:02X}");
                }
            }
            if has_more {
                out.push_str(" _\n");
            } else {
                out.push('\n');
            }
        }
    }
}

/// Appends a formatted `Key : ...` trace line to `out`.
///
/// # Arguments
///
/// * `out` - Destination trace buffer.
/// * `raw` - Raw key bytes.
/// * `is_numeric` - Whether the key item is numeric (`Key :  123` vs `Key : 'ABC'`).
fn append_trace_key_line(out: &mut String, raw: &[u8], is_numeric: bool) {
    if !raw.is_empty() && raw.iter().all(|&b| b == 0x00) {
        out.push_str("            Key : ALL LOW-VALUES\n");
    } else if !raw.is_empty() && raw.iter().all(|&b| b == 0xFF) {
        out.push_str("            Key : ALL HIGH-VALUES\n");
    } else if is_numeric && raw.iter().all(|&b| (0x20..=0x7E).contains(&b)) {
        let _ignored = writeln!(out, "            Key :  {}", String::from_utf8_lossy(raw));
    } else {
        let _ignored = writeln!(out, "            Key : '{}'", String::from_utf8_lossy(raw));
    }
}

/// Maps [`FileOrganization`] to its `fcd-organization` byte (`0..=3`).
///
/// # Arguments
///
/// * `org` - Strongly-typed [`FileOrganization`].
#[must_use]
const fn encode_fcd_org(org: FileOrganization) -> u8 {
    match org {
        FileOrganization::LineSequential => 0,
        FileOrganization::Sequential => 1,
        FileOrganization::Indexed => 2,
        FileOrganization::Relative => 3,
    }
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

/// Maps `fcd-access-mode` byte (`0`/`1` = sequential, `4` = random, `8` = dynamic) to [`AccessMode`].
///
/// # Arguments
///
/// * `b` - Raw `fcd-access-mode` byte.
#[must_use]
const fn decode_fcd_access(b: u8) -> AccessMode {
    match b & 0x7F {
        4 | 2 => AccessMode::Random,
        8 | 3 => AccessMode::Dynamic,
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
    for (d, &s) in arr.iter_mut().zip(buf.iter().skip(offset)) {
        *d = s;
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
    for (d, &s) in arr.iter_mut().zip(buf.iter().skip(offset)) {
        *d = s;
    }
    u64::from_be_bytes(arr)
}

/// Reads a native-endian 32-bit pointer word at `offset` (`0` if out of bounds).
///
/// # Arguments
///
/// * `buf` - Source byte slice.
/// * `offset` - Starting byte offset.
#[must_use]
fn read_ne_u32(buf: &[u8], offset: usize) -> u32 {
    let mut arr = [0_u8; 4];
    for (d, &s) in arr.iter_mut().zip(buf.iter().skip(offset)) {
        *d = s;
    }
    u32::from_ne_bytes(arr)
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
    for (d, &s) in arr.iter_mut().zip(buf.iter().skip(offset)) {
        *d = s;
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
    for (d, &s) in dst.iter_mut().skip(offset).zip(src.iter()) {
        *d = s;
    }
}
