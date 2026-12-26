//! Fixed 4096-byte `COBLISAM` paged storage, IEEE CRC32 integrity verification,
//! freelist reclamation, overflow record chains, and schema metadata (`Milestone M15`).

/// Submodule `backends` of `page`.
mod backends;
/// Submodule `cache_and_wal_hook` of `page`.
mod cache_and_wal_hook;
/// Submodule `header_and_crc` of `page`.
mod header_and_crc;

use crate::wal::{WalJournal, WalStoragePort};
use coblang_common::{Result, WalGeneration};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs::File;
use std::rc::Rc;

pub use self::backends::{
    decode_free_page, decode_overflow_page, encode_free_page, encode_overflow_page,
    verify_any_page_frame, verify_page_frame,
};
pub use self::header_and_crc::{build_framed_page, compute_page_crc32, crc32_bytes, crc32_update};

/// Fixed byte size of every physical and in-memory `COBLISAM` page (`4096` bytes).
pub const PAGE_SIZE: usize = 4096;

/// Eight-byte ASCII magic signature stamped at byte `0..8` of every `COBLISAM` page.
pub const MAGIC_BYTES: [u8; 8] = *b"COBLISAM";

/// Serialized binary page format version (`1`).
pub const FORMAT_VERSION: u16 = 1;

/// Byte length of the universal page frame header (`magic`, `version`, `kind`, `crc32`, `page_id`).
pub const FRAME_HEADER_BYTES: usize = 24;

/// Usable payload byte capacity inside each 4096-byte page (`4072` bytes).
pub const PAGE_PAYLOAD_BYTES: usize = PAGE_SIZE - FRAME_HEADER_BYTES;

/// Maximum number of split-key segments (`RECORD KEY IS seg1 seg2 ...`) per key descriptor.
pub const MAX_KEY_SEGMENTS: usize = 16;

/// Maximum total assembled byte width of a primary or alternate key (`512` bytes).
pub const MAX_KEY_BYTES: usize = 512;

/// Maximum number of `ALTERNATE RECORD KEY` indices supported per indexed file (`16`).
pub const MAX_ALTERNATE_KEYS: usize = 16;

/// Maximum logical record byte size supported by an ISAM file (`1 MiB`).
pub const MAX_RECORD_BYTES: u32 = 1_048_576;

/// Payload chunk capacity per [`PageKind::RecordPayload`] page (`4072 - 10 = 4062` bytes).
pub const OVERFLOW_CHUNK_CAPACITY: usize = PAGE_PAYLOAD_BYTES - 10;

/// Precomputed IEEE 802.3 (`0xEDB8_8320`) CRC32 lookup table.
const CRC32_TABLE: [u32; 256] = [
    0x0000_0000,
    0x7707_3096,
    0xEE0E_612C,
    0x9909_51BA,
    0x076D_C419,
    0x706A_F48F,
    0xE963_A535,
    0x9E64_95A3,
    0x0EDB_8832,
    0x79DC_B8A4,
    0xE0D5_E91E,
    0x97D2_D988,
    0x09B6_4C2B,
    0x7EB1_7CBD,
    0xE7B8_2D07,
    0x90BF_1D91,
    0x1DB7_1064,
    0x6AB0_20F2,
    0xF3B9_7148,
    0x84BE_41DE,
    0x1ADA_D47D,
    0x6DDD_E4EB,
    0xF4D4_B551,
    0x83D3_85C7,
    0x136C_9856,
    0x646B_A8C0,
    0xFD62_F97A,
    0x8A65_C9EC,
    0x1401_5C4F,
    0x6306_6CD9,
    0xFA0F_3D63,
    0x8D08_0DF5,
    0x3B6E_20C8,
    0x4C69_105E,
    0xD560_41E4,
    0xA267_7172,
    0x3C03_E4D1,
    0x4B04_D447,
    0xD20D_85FD,
    0xA50A_B56B,
    0x35B5_A8FA,
    0x42B2_986C,
    0xDBBB_C9D6,
    0xACBC_F940,
    0x32D8_6CE3,
    0x45DF_5C75,
    0xDCD6_0DCF,
    0xABD1_3D59,
    0x26D9_30AC,
    0x51DE_003A,
    0xC8D7_5180,
    0xBFD0_6116,
    0x21B4_F4B5,
    0x56B3_C423,
    0xCFBA_9599,
    0xB8BD_A50F,
    0x2802_B89E,
    0x5F05_8808,
    0xC60C_D9B2,
    0xB10B_E924,
    0x2F6F_7C87,
    0x5868_4C11,
    0xC161_1DAB,
    0xB666_2D3D,
    0x76DC_4190,
    0x01DB_7106,
    0x98D2_20BC,
    0xEFD5_102A,
    0x71B1_8589,
    0x06B6_B51F,
    0x9FBF_E4A5,
    0xE8B8_D433,
    0x7807_C9A2,
    0x0F00_F934,
    0x9609_A88E,
    0xE10E_9818,
    0x7F6A_0DBB,
    0x086D_3D2D,
    0x9164_6C97,
    0xE663_5C01,
    0x6B6B_51F4,
    0x1C6C_6162,
    0x8565_30D8,
    0xF262_004E,
    0x6C06_95ED,
    0x1B01_A57B,
    0x8208_F4C1,
    0xF50F_C457,
    0x65B0_D9C6,
    0x12B7_E950,
    0x8BBE_B8EA,
    0xFCB9_887C,
    0x62DD_1DDF,
    0x15DA_2D49,
    0x8CD3_7CF3,
    0xFBD4_4C65,
    0x4DB2_6158,
    0x3AB5_51CE,
    0xA3BC_0074,
    0xD4BB_30E2,
    0x4ADF_A541,
    0x3DD8_95D7,
    0xA4D1_C46D,
    0xD3D6_F4FB,
    0x4369_E96A,
    0x346E_D9FC,
    0xAD67_8846,
    0xDA60_B8D0,
    0x4404_2D73,
    0x3303_1DE5,
    0xAA0A_4C5F,
    0xDD0D_7CC9,
    0x5005_713C,
    0x2702_41AA,
    0xBE0B_1010,
    0xC90C_2086,
    0x5768_B525,
    0x206F_85B3,
    0xB966_D409,
    0xCE61_E49F,
    0x5EDE_F90E,
    0x29D9_C998,
    0xB0D0_9822,
    0xC7D7_A8B4,
    0x59B3_3D17,
    0x2EB4_0D81,
    0xB7BD_5C3B,
    0xC0BA_6CAD,
    0xEDB8_8320,
    0x9ABF_B3B6,
    0x03B6_E20C,
    0x74B1_D29A,
    0xEAD5_4739,
    0x9DD2_77AF,
    0x04DB_2615,
    0x73DC_1683,
    0xE363_0B12,
    0x9464_3B84,
    0x0D6D_6A3E,
    0x7A6A_5AA8,
    0xE40E_CF0B,
    0x9309_FF9D,
    0x0A00_AE27,
    0x7D07_9EB1,
    0xF00F_9344,
    0x8708_A3D2,
    0x1E01_F268,
    0x6906_C2FE,
    0xF762_575D,
    0x8065_67CB,
    0x196C_3671,
    0x6E6B_06E7,
    0xFED4_1B76,
    0x89D3_2BE0,
    0x10DA_7A5A,
    0x67DD_4ACC,
    0xF9B9_DF6F,
    0x8EBE_EFF9,
    0x17B7_BE43,
    0x60B0_8ED5,
    0xD6D6_A3E8,
    0xA1D1_937E,
    0x38D8_C2C4,
    0x4FDF_F252,
    0xD1BB_67F1,
    0xA6BC_5767,
    0x3FB5_06DD,
    0x48B2_364B,
    0xD80D_2BDA,
    0xAF0A_1B4C,
    0x3603_4AF6,
    0x4104_7A60,
    0xDF60_EFC3,
    0xA867_DF55,
    0x316E_8EEF,
    0x4669_BE79,
    0xCB61_B38C,
    0xBC66_831A,
    0x256F_D2A0,
    0x5268_E236,
    0xCC0C_7795,
    0xBB0B_4703,
    0x2202_16B9,
    0x5505_262F,
    0xC5BA_3BBE,
    0xB2BD_0B28,
    0x2BB4_5A92,
    0x5CB3_6A04,
    0xC2D7_FFA7,
    0xB5D0_CF31,
    0x2CD9_9E8B,
    0x5BDE_AE1D,
    0x9B64_C2B0,
    0xEC63_F226,
    0x756A_A39C,
    0x026D_930A,
    0x9C09_06A9,
    0xEB0E_363F,
    0x7207_6785,
    0x0500_5713,
    0x95BF_4A82,
    0xE2B8_7A14,
    0x7BB1_2BAE,
    0x0CB6_1B38,
    0x92D2_8E9B,
    0xE5D5_BE0D,
    0x7CDC_EFB7,
    0x0BDB_DF21,
    0x86D3_D2D4,
    0xF1D4_E242,
    0x68DD_B3F8,
    0x1FDA_836E,
    0x81BE_16CD,
    0xF6B9_265B,
    0x6FB0_77E1,
    0x18B7_4777,
    0x8808_5AE6,
    0xFF0F_6A70,
    0x6606_3BCA,
    0x1101_0B5C,
    0x8F65_9EFF,
    0xF862_AE69,
    0x616B_FFD3,
    0x166C_CF45,
    0xA00A_E278,
    0xD70D_D2EE,
    0x4E04_8354,
    0x3903_B3C2,
    0xA767_2661,
    0xD060_16F7,
    0x4969_474D,
    0x3E6E_77DB,
    0xAED1_6A4A,
    0xD9D6_5ADC,
    0x40DF_0B66,
    0x37D8_3BF0,
    0xA9BC_AE53,
    0xDEBB_9EC5,
    0x47B2_CF7F,
    0x30B5_FFE9,
    0xBDBD_F21C,
    0xCABA_C28A,
    0x53B3_9330,
    0x24B4_A3A6,
    0xBAD0_3605,
    0xCDD7_0693,
    0x54DE_5729,
    0x23D9_67BF,
    0xB366_7A2E,
    0xC461_4AB8,
    0x5D68_1B02,
    0x2A6F_2B94,
    0xB40B_BE37,
    0xC30C_8EA1,
    0x5A05_DF1B,
    0x2D02_EF8D,
];

/// Identity 256-byte ordinal weight table (`weights[b] == b`).
const NATIVE_WEIGHTS: [u8; 256] = [
    0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B, 0x0C, 0x0D, 0x0E, 0x0F,
    0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x1A, 0x1B, 0x1C, 0x1D, 0x1E, 0x1F,
    0x20, 0x21, 0x22, 0x23, 0x24, 0x25, 0x26, 0x27, 0x28, 0x29, 0x2A, 0x2B, 0x2C, 0x2D, 0x2E, 0x2F,
    0x30, 0x31, 0x32, 0x33, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A, 0x3B, 0x3C, 0x3D, 0x3E, 0x3F,
    0x40, 0x41, 0x42, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4A, 0x4B, 0x4C, 0x4D, 0x4E, 0x4F,
    0x50, 0x51, 0x52, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x5B, 0x5C, 0x5D, 0x5E, 0x5F,
    0x60, 0x61, 0x62, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6A, 0x6B, 0x6C, 0x6D, 0x6E, 0x6F,
    0x70, 0x71, 0x72, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x7B, 0x7C, 0x7D, 0x7E, 0x7F,
    0x80, 0x81, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8A, 0x8B, 0x8C, 0x8D, 0x8E, 0x8F,
    0x90, 0x91, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A, 0x9B, 0x9C, 0x9D, 0x9E, 0x9F,
    0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7, 0xA8, 0xA9, 0xAA, 0xAB, 0xAC, 0xAD, 0xAE, 0xAF,
    0xB0, 0xB1, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA, 0xBB, 0xBC, 0xBD, 0xBE, 0xBF,
    0xC0, 0xC1, 0xC2, 0xC3, 0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xCB, 0xCC, 0xCD, 0xCE, 0xCF,
    0xD0, 0xD1, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA, 0xDB, 0xDC, 0xDD, 0xDE, 0xDF,
    0xE0, 0xE1, 0xE2, 0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xEB, 0xEC, 0xED, 0xEE, 0xEF,
    0xF0, 0xF1, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8, 0xF9, 0xFA, 0xFB, 0xFC, 0xFD, 0xFE, 0xFF,
];

/// Strongly-typed zero-based 4096-byte page identifier inside a `COBLISAM` file.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PageId(
    /// Underlying zero-based page number.
    pub u64,
);

/// Strongly-typed zero-based entry/cell slot index within a B+Tree page.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SlotIndex(
    /// Zero-based 16-bit slot index.
    pub u16,
);

/// Duplicate-key admission policy for primary and alternate B+Tree indices.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DuplicateKeyPolicy {
    /// Keys must be strictly unique (`"22"` on duplicate `WRITE` / `REWRITE`).
    Unique,
    /// `ALTERNATE RECORD KEY WITH DUPLICATES` preserving monotonic FIFO order (`"02"` status).
    AllowedFifo,
}

/// Validated zero-based `(offset, length)` byte slice segment within an ISAM record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct KeySegmentSpec {
    /// Zero-based starting byte offset inside the record.
    offset: u32,
    /// Non-zero byte length of this key segment.
    length: u32,
}

/// Sparse alternate index key-omission rule (`SUPPRESS WHEN ALL <byte>` / `SUPPRESS WHEN <string>`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum KeySuppression {
    /// Index every record unconditionally.
    #[default]
    None,
    /// Omit records whose extracted key consists solely of `byte` (`SUPPRESS WHEN ALL <lit>`).
    WhenAllByte(u8),
    /// Omit records whose extracted key begins with `bytes` (`SUPPRESS WHEN <string>`).
    WhenExactPadded(Vec<u8>),
}

/// Algebraic key-encoding mode for elementary binary integer `INDEXED` keys (`0123`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum KeyNumericOrdering {
    /// Raw byte order (alphanumeric/group/unsigned-big-endian keys).
    #[default]
    RawBytes,
    /// Unsigned little-endian binary integer (`reverse` bytes for unsigned lexicographic order).
    UnsignedLittleEndian,
    /// Two's-complement signed little-endian binary integer (`reverse` bytes and flip MSB `0x80`).
    SignedLittleEndian,
    /// Two's-complement signed big-endian binary integer (flip MSB `0x80`).
    SignedBigEndian,
}

/// Complete single-segment or composite/split (`RECORD KEY IS seg1 seg2`) key descriptor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeySpec {
    /// Ordered list of `1..=MAX_KEY_SEGMENTS` byte segments concatenated to form the key.
    segments: Vec<KeySegmentSpec>,
    /// Uniqueness vs FIFO-duplicate policy.
    duplicates: DuplicateKeyPolicy,
    /// Cached sum of all segment byte lengths (`1..=MAX_KEY_BYTES`).
    total_len: usize,
    /// Cached maximum `end_offset` across all segments.
    max_end: u32,
    /// Whether file/program `COLLATING SEQUENCE` applies to this key (`false` for elementary numeric keys).
    apply_collation: bool,
    /// Optional binary numeric key normalization applied when `!apply_collation`.
    numeric_ordering: KeyNumericOrdering,
    /// Optional per-key `COLLATING SEQUENCE OF key-name IS alphabet` override.
    collating_override: Option<CollatingSequence>,
    /// Optional sparse alternate index suppression rule.
    suppression: KeySuppression,
}

/// Strongly-typed identifier selecting the primary key (`0`) or an alternate key (`1..=16`).
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct KeyIndexId(
    /// `0` for primary `RECORD KEY`, `1 + i` for the `i`-th `ALTERNATE RECORD KEY`.
    u16,
);

/// Strongly-typed collating sequence identifier persisted in `COBLISAM` schema metadata.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CollatingId(
    /// Raw 16-bit collating sequence tag (`0 = NATIVE`, `1 = EBCDIC`, `>= 2` = custom `ALPHABET`).
    pub u16,
);

/// Complete 256-byte ordinal collating sequence persisted in the `COBLISAM` header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollatingSequence {
    /// Collating sequence tag checked on `OPEN` for attribute compatibility.
    id: CollatingId,
    /// Ordinal sort weight (`0..=255`) assigned to each possible input byte `0x00..=0xFF`.
    weights: [u8; 256],
}

/// Validated minimum and maximum logical record byte bounds for an `FD` entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RecordBounds {
    /// Minimum permitted record length in bytes (`>= 1`).
    min_bytes: u32,
    /// Maximum permitted record length in bytes (`min_bytes..=MAX_RECORD_BYTES`).
    max_bytes: u32,
}

/// Validated `ORGANIZATION IS INDEXED` schema persisted in `PageId::HEADER`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IsamSchema {
    /// Fixed or varying record length bounds.
    record_bounds: RecordBounds,
    /// Primary `RECORD KEY` descriptor (always [`DuplicateKeyPolicy::Unique`]).
    primary_key: KeySpec,
    /// Ordered `ALTERNATE RECORD KEY` descriptors (`0..=MAX_ALTERNATE_KEYS`).
    alternate_keys: Vec<KeySpec>,
    /// Active key collating sequence.
    collating: CollatingSequence,
}

/// Discriminator tag stamped at byte `10` of every 4096-byte `COBLISAM` page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PageKind {
    /// Page `0` file header (`schema`, `total_pages`, `free_head`, `record_count`, B+Tree roots).
    FileHeader,
    /// Reclaimed freelist page storing `next_free: Option<PageId>`.
    Free,
    /// Order-$B$ B+Tree internal separator/child routing node.
    BTreeInternal,
    /// Doubly-linked B+Tree leaf node (`prev_leaf`, `next_leaf`, sorted entries).
    BTreeLeaf,
    /// Chained overflow payload page for large variable/fixed records.
    RecordPayload,
}

/// Bounds-checked sequential cursor over a page payload byte slice.
pub(crate) struct PayloadReader<'buf, 'path> {
    /// Backing payload slice (`raw[24..4096]`).
    buf: &'buf [u8],
    /// Current zero-based read cursor inside `buf`.
    pos: usize,
    /// File path label for corruption diagnostics.
    path: &'path str,
    /// Owning page identifier for corruption diagnostics.
    page_id: PageId,
}

/// Decoded contents of `PageId::HEADER` (`PageKind::FileHeader`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileHeaderState {
    /// Total allocated 4096-byte pages in the file (`>= 1`).
    pub total_pages: u64,
    /// Head of the singly-linked reclaimed [`PageKind::Free`] page list.
    pub free_head: Option<PageId>,
    /// Number of live records currently stored in the file.
    pub record_count: u64,
    /// Monotonically increasing FIFO duplicate sequence counter (`>= 1`).
    pub next_dup_seq: u64,
    /// Root [`PageId`] of the primary `RECORD KEY` B+Tree (`None` when empty).
    pub primary_root: Option<PageId>,
    /// Root [`PageId`]s for each `ALTERNATE RECORD KEY` B+Tree (parallel to `schema.alternate_keys()`).
    pub alternate_roots: Vec<Option<PageId>>,
    /// Persisted [`IsamSchema`] metadata.
    pub schema: IsamSchema,
    /// Monotonic committed transaction generation counter (`>= 1`) for cross-process cache invalidation.
    pub tx_generation: WalGeneration,
}

/// Abstract 4096-byte random-access block device backing a [`Pager`].
pub trait PageIo: std::fmt::Debug {
    /// Human-readable file path or identifier used in [`coblang_common::CoblangError::IsamStorage`] diagnostics.
    fn path_label(&self) -> &str;

    /// Returns the current number of physical 4096-byte pages stored in the device.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError`] if querying device size fails or byte size is not a multiple of 4096.
    fn page_count(&mut self) -> Result<u64>;

    /// Reads an exact 4096-byte page at `page_id` into `buf`.
    ///
    /// # Arguments
    ///
    /// * `page_id` - Zero-based target page identifier.
    /// * `buf` - Destination 4096-byte buffer.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError`] if `page_id` is out of bounds or reading fails.
    fn read_raw_page(&mut self, page_id: PageId, buf: &mut [u8; PAGE_SIZE]) -> Result<()>;

    /// Writes an exact 4096-byte page `buf` at `page_id`.
    ///
    /// # Arguments
    ///
    /// * `page_id` - Zero-based target page identifier.
    /// * `buf` - Source 4096-byte page buffer.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError`] if seeking or writing fails.
    fn write_raw_page(&mut self, page_id: PageId, buf: &[u8; PAGE_SIZE]) -> Result<()>;

    /// Truncates the physical or virtual store to `page_count` 4096-byte pages (`ROLLBACK` support).
    ///
    /// # Arguments
    ///
    /// * `page_count` - Retained 4096-byte page count.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError`] if truncation fails.
    fn truncate_pages(&mut self, page_count: u64) -> Result<()> {
        _ = page_count;
        Ok(())
    }

    /// Flushes committed pages to stable storage (`COMMIT` / `COB_SYNC`).
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError`] if syncing fails.
    fn sync_data(&mut self) -> Result<()> {
        Ok(())
    }
}

/// OS filesystem [`PageIo`] implementation backed by [`std::fs::File`].
#[derive(Debug)]
pub struct DiskPageIo {
    /// Display path for diagnostics.
    path_label: String,
    /// Open random-access file handle.
    file: File,
}

/// Read-only vs read-write OS descriptor permission selector for [`DiskPageIo::open_existing`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiskAccessPerm {
    /// Open file descriptor with `O_RDONLY` (`OPEN INPUT`).
    ReadOnly,
    /// Open file descriptor with `O_RDWR` (`OPEN I-O` / `OPEN EXTEND`).
    ReadWrite,
}

/// Cloneable handle to an in-memory virtual file supporting `OPEN`/`CLOSE` persistence.
#[derive(Debug, Clone, Default)]
pub struct MemoryDisk {
    /// Diagnostic label for the virtual file.
    label: String,
    /// `None` when the virtual file does not yet exist; `Some(pages)` once created.
    image: Rc<RefCell<Option<Vec<[u8; PAGE_SIZE]>>>>,
}

/// [`PageIo`] implementation backed by a shared [`MemoryDisk`].
#[derive(Debug, Clone)]
pub struct MemoryPageIo {
    /// Underlying shared virtual file.
    disk: MemoryDisk,
}

/// [`PageIo`] implementation backed by a virtual file path inside [`coblang_fileio::MemoryVfs`].
#[derive(Debug, Clone)]
pub struct VfsPageIo {
    /// Shared virtual file system store.
    vfs: coblang_fileio::MemoryVfs,
    /// Target virtual file path.
    path: std::path::PathBuf,
    /// Diagnostic path label.
    path_label: String,
    /// Whether write operations are permitted on this handle.
    writable: DiskAccessPerm,
}

/// Bounded clean-page capacity (`0` disables caching; `256` = `1 MiB` default) for [`CleanPageLruCache`].
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CleanPageCacheCapacity(
    /// Maximum number of verified 4 KiB B+Tree node pages retained in userspace memory.
    usize,
);

/// Verified 4096-byte B+Tree clean-page frame and last-access tick stored inside [`CleanPageLruCache`].
#[derive(Debug)]
struct CachedCleanPage {
    /// Verified [`PageKind`] (`BTreeInternal` or `BTreeLeaf`).
    kind: PageKind,
    /// Heap-boxed CRC32-verified 4096-byte page frame.
    raw: Box<[u8; PAGE_SIZE]>,
    /// Monotonic access tick indexing into `CleanPageLruCache::order`.
    last_tick: u64,
}

/// Safe (`#![forbid(unsafe_code)]`), bounded userspace LRU buffer pool caching verified 4 KiB
/// [`PageKind::BTreeInternal`] and [`PageKind::BTreeLeaf`] pages across `READ` and `START` probes.
#[derive(Debug)]
pub struct CleanPageLruCache {
    /// Configured maximum page count (`0` disables retention).
    capacity: CleanPageCacheCapacity,
    /// Monotonic access counter establishing strict total LRU ordering without raw pointers.
    clock: u64,
    /// Cached clean pages keyed by [`PageId`].
    entries: BTreeMap<PageId, CachedCleanPage>,
    /// Access-ordered `(tick -> PageId)` index evicting the oldest entry in `O(log C)`.
    order: BTreeMap<u64, PageId>,
}

/// Cross-process `tx_generation` cache-invalidation policy for [`Pager`] and [`crate::IsamFile`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SharedCacheCoherency {
    /// Assume exclusive or single-connector ownership (`LOCK MODE EXCLUSIVE` / `WITH MASS-UPDATE`).
    LocalConnectorOnly,
    /// Re-probe `PageId::HEADER` `tx_generation` across concurrent OS processes (`LOCK MODE AUTOMATIC`/`MANUAL`).
    CrossProcessGeneration,
}

/// Dirty-page flush policy for [`Pager`] and [`crate::IsamFile`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PageWritePolicy {
    /// Flush dirty pages immediately on each operation (`commit_tx`).
    WriteThrough,
    /// Coalesce dirty pages in memory until `CLOSE`, `COMMIT`, or `SYNC` (`WITH BULK-ADDITION` / WASI batching).
    CoalesceDirtyPages,
}

/// Transactional 4096-byte page manager handling CRC32 verification, clean-page LRU caching, freelist reuse, and overflow chains.
#[derive(Debug)]
pub struct Pager {
    /// Dynamic block device (`DiskPageIo`, `MemoryPageIo`, or test fault-injector).
    io: Box<dyn PageIo>,
    /// Live (or in-flight transaction) file header state.
    header: FileHeaderState,
    /// Snapshot of `header` taken at `begin_tx` for atomic rollback on error.
    saved_header: Option<FileHeaderState>,
    /// Dirty non-header pages staged during the active operation and flushed atomically in `commit_tx`.
    staged_pages: BTreeMap<PageId, [u8; PAGE_SIZE]>,
    /// Bounded userspace LRU cache of verified clean `BTreeInternal` and `BTreeLeaf` pages.
    clean_cache: CleanPageLruCache,
    /// Cross-process `tx_generation` header probing policy for shared opens.
    shared_coherency: SharedCacheCoherency,
    /// Immediate write-through vs deferred write-back coalescing policy.
    write_policy: PageWritePolicy,
    /// Coalesced dirty non-header pages awaiting `flush_coalesced`.
    deferred_dirty: BTreeMap<PageId, [u8; PAGE_SIZE]>,
    /// Whether `self.header` has un-flushed mutations under `write_coalescing`.
    deferred_header_dirty: bool,
    /// Optional page-level `COBLWAL1` undo journal for `O(dirty_pages)` `COMMIT` and `ROLLBACK`.
    wal: Option<WalJournal<Box<dyn WalStoragePort>>>,
}
