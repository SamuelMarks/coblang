//! Pure-Rust (`#![forbid(unsafe_code)]`) RFC 1952 (`gzip`) + RFC 1951 (`DEFLATE` fixed-Huffman
//! LZ77) compressor for deterministic `.wasm.gz` binary-size telemetry across all hosts.

use crate::domain::ByteSize;

/// RFC 1951 length code table `(symbol_offset_from_257, base_length, extra_bits)` for lengths `3..=258`.
const LENGTH_BUCKETS: [(u16, u16, u8); 29] = [
    (0, 3, 0),
    (1, 4, 0),
    (2, 5, 0),
    (3, 6, 0),
    (4, 7, 0),
    (5, 8, 0),
    (6, 9, 0),
    (7, 10, 0),
    (8, 11, 1),
    (9, 13, 1),
    (10, 15, 1),
    (11, 17, 1),
    (12, 19, 2),
    (13, 23, 2),
    (14, 27, 2),
    (15, 31, 2),
    (16, 35, 3),
    (17, 43, 3),
    (18, 51, 3),
    (19, 59, 3),
    (20, 67, 4),
    (21, 83, 4),
    (22, 99, 4),
    (23, 115, 4),
    (24, 131, 5),
    (25, 163, 5),
    (26, 195, 5),
    (27, 227, 5),
    (28, 258, 0),
];

/// RFC 1951 distance code table `(code_5bit, base_distance, extra_bits)` for distances `1..=32_768`.
const DISTANCE_BUCKETS: [(u16, u16, u8); 30] = [
    (0, 1, 0),
    (1, 2, 0),
    (2, 3, 0),
    (3, 4, 0),
    (4, 5, 1),
    (5, 7, 1),
    (6, 9, 2),
    (7, 13, 2),
    (8, 17, 3),
    (9, 25, 3),
    (10, 33, 4),
    (11, 49, 4),
    (12, 65, 5),
    (13, 97, 5),
    (14, 129, 6),
    (15, 193, 6),
    (16, 257, 7),
    (17, 385, 7),
    (18, 513, 8),
    (19, 769, 8),
    (20, 1025, 9),
    (21, 1537, 9),
    (22, 2049, 10),
    (23, 3073, 10),
    (24, 4097, 11),
    (25, 6145, 11),
    (26, 8193, 12),
    (27, 12289, 12),
    (28, 16385, 13),
    (29, 24577, 13),
];

/// LSB-first bit accumulator writing RFC 1951 DEFLATE bitstreams into a `Vec<u8>`.
struct DeflateBitWriter {
    /// Emitted output bytes.
    out: Vec<u8>,
    /// Pending bits not yet flushed to `out`.
    bit_buf: u32,
    /// Number of valid low bits currently held in `bit_buf` (`0..8`).
    bit_len: u8,
}

impl DeflateBitWriter {
    /// Creates a writer initialized with the 10-byte RFC 1952 `gzip` header.
    ///
    /// # Arguments
    ///
    /// * `capacity_hint` - Estimated compressed byte capacity.
    fn with_gzip_header(capacity_hint: usize) -> Self {
        let mut out = Vec::with_capacity(capacity_hint.saturating_add(24));
        out.extend_from_slice(&[0x1F, 0x8B, 0x08, 0x00, 0, 0, 0, 0, 0x00, 0xFF]);
        Self {
            out,
            bit_buf: 0,
            bit_len: 0,
        }
    }

    /// Appends `count` (`0..=16`) low bits of `bits` in LSB-first order.
    ///
    /// # Arguments
    ///
    /// * `bits` - Bit payload.
    /// * `count` - Number of low bits to emit.
    fn write_lsb(&mut self, bits: u16, count: u8) {
        if count == 0 {
            return;
        }
        let mask = (1_u32 << u32::from(count)) - 1;
        self.bit_buf |= (u32::from(bits) & mask) << u32::from(self.bit_len);
        self.bit_len = self.bit_len.saturating_add(count);
        while self.bit_len >= 8 {
            let [low, ..] = self.bit_buf.to_le_bytes();
            self.out.push(low);
            self.bit_buf >>= 8;
            self.bit_len = self.bit_len.saturating_sub(8);
        }
    }

    /// Appends a `count`-bit (`1..=9`) Huffman codeword `code` in MSB-first order.
    ///
    /// # Arguments
    ///
    /// * `code` - Huffman codeword.
    /// * `count` - Bit width of `code`.
    fn write_huffman_msb(&mut self, code: u16, count: u8) {
        let mut rev = 0_u16;
        let mut cur = code;
        let mut rem = count;
        while rem > 0 {
            rev = (rev << 1) | (cur & 1);
            cur >>= 1;
            rem = rem.saturating_sub(1);
        }
        self.write_lsb(rev, count);
    }

    /// Emits a single RFC 1951 fixed-Huffman literal/length symbol (`0..=285`).
    ///
    /// # Arguments
    ///
    /// * `sym` - Literal (`0..=255`), end-of-block (`256`), or length (`257..=285`) symbol.
    fn write_fixed_lit_len(&mut self, sym: u16) {
        if sym <= 143 {
            self.write_huffman_msb(0x30 + sym, 8);
        } else if sym <= 255 {
            self.write_huffman_msb(0x190 + (sym - 144), 9);
        } else if sym <= 279 {
            self.write_huffman_msb(sym - 256, 7);
        } else {
            self.write_huffman_msb(0xC0 + (sym - 280), 8);
        }
    }

    /// Emits an LZ77 `(length, distance)` match (`3..=258`, `1..=32_768`) using fixed Huffman codes.
    ///
    /// # Arguments
    ///
    /// * `length` - Match length in bytes (`3..=258`).
    /// * `distance` - Backward byte distance (`1..=32_768`).
    fn write_lz77_match(&mut self, length: u16, distance: u16) {
        let mut chosen_len = (0_u16, 3_u16, 0_u8);
        for &entry in &LENGTH_BUCKETS {
            if entry.1 <= length {
                chosen_len = entry;
            }
        }
        self.write_fixed_lit_len(257 + chosen_len.0);
        self.write_lsb(length - chosen_len.1, chosen_len.2);

        let mut chosen_dist = (0_u16, 1_u16, 0_u8);
        for &entry in &DISTANCE_BUCKETS {
            if entry.1 <= distance {
                chosen_dist = entry;
            }
        }
        self.write_huffman_msb(chosen_dist.0, 5);
        self.write_lsb(distance - chosen_dist.1, chosen_dist.2);
    }

    /// Flushes any partial byte and appends the 8-byte RFC 1952 `(crc32, isize)` trailer.
    ///
    /// # Arguments
    ///
    /// * `crc32` - IEEE 802.3 CRC-32 of the uncompressed input.
    /// * `uncompressed_len_mod32` - Uncompressed byte length modulo `2^32`.
    fn finish_gzip(mut self, crc32: u32, uncompressed_len_mod32: u32) -> Vec<u8> {
        if self.bit_len > 0 {
            let [low, ..] = self.bit_buf.to_le_bytes();
            self.out.push(low);
        }
        self.out.extend_from_slice(&crc32.to_le_bytes());
        self.out
            .extend_from_slice(&uncompressed_len_mod32.to_le_bytes());
        self.out
    }
}

/// Computes the IEEE 802.3 CRC-32 checksum used by RFC 1952 `gzip` trailers.
///
/// # Arguments
///
/// * `data` - Uncompressed input byte slice.
#[must_use]
pub fn compute_gzip_crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFF_u32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// Computes a 12-bit (`0..4096`) hash slot for the 3-byte trigram starting at `pos` in `data`.
///
/// # Arguments
///
/// * `data` - Input byte slice.
/// * `pos` - Starting byte offset.
fn trigram_hash_slot(data: &[u8], pos: usize) -> Option<usize> {
    let b0 = usize::from(*data.get(pos)?);
    let b1 = usize::from(*data.get(pos.saturating_add(1))?);
    let b2 = usize::from(*data.get(pos.saturating_add(2))?);
    Some(((b0 << 8) ^ (b1 << 4) ^ b2) & 0x0FFF)
}

/// Measures match length (`0..=258`) between `data[prev..]` and `data[pos..]`.
///
/// # Arguments
///
/// * `data` - Input byte slice.
/// * `prev` - Earlier candidate offset (`prev < pos`).
/// * `pos` - Current scan offset.
fn measure_match_len(data: &[u8], prev: usize, pos: usize) -> u16 {
    let max_len = data.len().saturating_sub(pos).min(258);
    let mut matched = 0_usize;
    while matched < max_len && data.get(prev + matched) == data.get(pos + matched) {
        matched = matched.saturating_add(1);
    }
    u16::try_from(matched).unwrap_or(258)
}

/// Compresses `data` into a valid RFC 1952 `gzip` (`DEFLATE` fixed-Huffman + LZ77) byte vector.
///
/// # Arguments
///
/// * `data` - Uncompressed `.wasm` binary bytes.
#[must_use]
pub fn gzip_compress_bytes(data: &[u8]) -> Vec<u8> {
    let mut writer = DeflateBitWriter::with_gzip_header(data.len() / 2);
    // Final block (`BFINAL = 1`), fixed Huffman (`BTYPE = 01`) -> low 3 bits `0b011 = 3`.
    writer.write_lsb(0b011, 3);

    let mut head = vec![usize::MAX; 4096];
    let mut pos = 0_usize;
    while let Some(&lit) = data.get(pos) {
        let mut best_match: Option<(u16, u16)> = None;
        if let Some(slot) = trigram_hash_slot(data, pos) {
            let prev = head.get(slot).copied().unwrap_or(usize::MAX);
            let dist = pos.wrapping_sub(prev);
            if prev < pos && dist <= 32_768 {
                let mlen = measure_match_len(data, prev, pos);
                if mlen >= 4 {
                    let dist_u16 = u16::try_from(dist).unwrap_or(1);
                    best_match = Some((mlen, dist_u16));
                }
            }
            let _ = head.get_mut(slot).map(|entry| *entry = pos);
        }

        if let Some((mlen, dist)) = best_match {
            writer.write_lz77_match(mlen, dist);
            let step = usize::from(mlen);
            for inner in 1..step {
                let sub = pos.saturating_add(inner);
                if let Some(slot) = trigram_hash_slot(data, sub) {
                    let _ = head.get_mut(slot).map(|entry| *entry = sub);
                }
            }
            pos = pos.saturating_add(step);
        } else {
            writer.write_fixed_lit_len(u16::from(lit));
            pos = pos.saturating_add(1);
        }
    }

    writer.write_fixed_lit_len(256);
    let crc = compute_gzip_crc32(data);
    let [b0, b1, b2, b3, ..] = data.len().to_le_bytes();
    let isize_u32 = u32::from_le_bytes([b0, b1, b2, b3]);
    writer.finish_gzip(crc, isize_u32)
}

/// Computes the exact RFC 1952 `.wasm.gz` compressed [`ByteSize`] of `wasm_bytes`.
///
/// # Arguments
///
/// * `wasm_bytes` - Raw `.wasm` binary bytes.
#[must_use]
pub fn measure_gzip_compressed_size(wasm_bytes: &[u8]) -> ByteSize {
    let compressed = gzip_compress_bytes(wasm_bytes);
    ByteSize::from_raw(u64::try_from(compressed.len()).unwrap_or(u64::MAX))
}
