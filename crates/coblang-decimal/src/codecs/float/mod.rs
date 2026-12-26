//! `COMP-1` (`f32`), `COMP-2` (`f64`), `FLOAT-EXTENDED` (`binary128`), and `FLOAT-DECIMAL-16/34` (`BID`/`DPD`) codecs.

/// Submodule `comp1_comp2_bin128` of `float`.
mod comp1_comp2_bin128;
/// Submodule `ieee_dec_bid_dpd` of `float`.
mod ieee_dec_bid_dpd;
/// Submodule `scientific_fmt` of `float`.
mod scientific_fmt;

pub use self::comp1_comp2_bin128::{
    decode_comp1_ne, decode_comp2_ne, encode_comp1_ne, encode_comp2_ne, narrow_f64_to_f32,
};
pub use self::ieee_dec_bid_dpd::{format_f32_general, format_f64_general, format_f64_ibm_hfp};
pub use self::scientific_fmt::{pack_dpd_declet, unpack_dpd_declet};

/// Pure-Rust IEEE 754 quadruple-precision (`binary128` / `FLOAT-EXTENDED`) 16-byte representation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FloatBinary128([u8; 16]);

/// Tracks whether bits shifted off below bit `0` of an intermediate `binary128` significand were non-zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiscardedBitsSticky {
    /// All discarded bits below bit `0` were zero.
    Clean,
    /// At least one discarded bit below bit `0` was non-zero.
    HasNonZeroBits,
}

/// IEEE 754-2008 64-bit Decimal Floating-Point (`FLOAT-DECIMAL-16` / `decimal64` BID64).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Decimal64Bid([u8; 8]);

/// IEEE 754-2008 128-bit Decimal Floating-Point (`FLOAT-DECIMAL-34` / `decimal128` BID128).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Decimal128Bid([u8; 16]);

/// Arbitrary-precision unsigned integer (`2^{32}`-radix little-endian limbs) for exact `binary128` decimal conversion.
struct BigPos {
    /// Little-endian base-$2^{32}$ limbs (no trailing zero limbs).
    limbs: Vec<u32>,
}
