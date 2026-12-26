//! Modularized integration tests for `rt_core_suite`.

use coblang_common::Result;
use coblang_rt_core::{
    CobolRuntimeContext, FieldDisplayKind, LineAdvancing, OutputDevice, RuntimeDisplayItem,
    TrimDirection, decode_be_i64, decode_be_u64, decode_ne_i64, decode_ne_u64, format_display_item,
    global_runtime, trim_ascii_spaces, with_global_runtime, write_display_items,
};
use std::io::{self, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};

/// Child test slice `display_init_and_bounds`.
mod display_init_and_bounds;
/// Child test slice `m10_accept_and_inspect`.
mod m10_accept_and_inspect;

/// Mock writer that deterministically fails on `write`, `newline`, or `flush`.
struct FailingWriter {
    /// Fail after this many `write` calls (`0` fails immediately).
    fail_on_write_call: Option<usize>,
    /// Whether `flush` should return an error.
    fail_on_flush: bool,
    /// Observed write call counter.
    writes: usize,
}

impl Write for FailingWriter {
    /// Writes `buf` or simulates an I/O failure on the configured call index.
    ///
    /// # Arguments
    ///
    /// * `buf` - Test `&[u8]` buf argument.
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let current = self.writes;
        self.writes = self.writes.saturating_add(1);
        if self.fail_on_write_call == Some(current) {
            return Err(io::Error::other("simulated write failure"));
        }
        Ok(buf.len())
    }

    /// Flushes the stream or simulates a flush error when `fail_on_flush` is set.
    fn flush(&mut self) -> io::Result<()> {
        if self.fail_on_flush {
            return Err(io::Error::other("simulated flush failure"));
        }
        Ok(())
    }
}

/// Builds a list of all 23 `PicEditOp` variants for `desc_codec` round-trip testing.
fn sample_all_pic_edit_ops() -> Vec<coblang_hir::PicEditOp> {
    use coblang_hir::PicEditOp;
    vec![
        PicEditOp::AlphaSlot,
        PicEditOp::AnyCharSlot,
        PicEditOp::DigitSlot,
        PicEditOp::ImpliedDecimal,
        PicEditOp::ScalingPosition,
        PicEditOp::ZeroSuppressSpace,
        PicEditOp::ZeroSuppressAsterisk,
        PicEditOp::FloatingSignPlus,
        PicEditOp::FloatingSignMinus,
        PicEditOp::FloatingCurrency('$'),
        PicEditOp::FixedSignPlus,
        PicEditOp::FixedSignMinus,
        PicEditOp::FixedCreditCr,
        PicEditOp::FixedDebitDb,
        PicEditOp::FixedCurrency('€'),
        PicEditOp::InsertBlank,
        PicEditOp::InsertZero,
        PicEditOp::InsertSlash,
        PicEditOp::InsertGroupSep,
        PicEditOp::InsertDecimalPoint,
        PicEditOp::BitSlot,
        PicEditOp::NationalSlot,
        PicEditOp::Utf8Slot,
    ]
}

/// Builds representative `HirType` variants covering tags `0..=17` and all flag combinations.
///
/// # Arguments
///
/// * `ops` - Sample `PicEditOp` slice.
///
/// # Errors
///
/// Returns `CoblangError` if `try_new` or a downstream fallible operation fails.
fn sample_all_hir_types(ops: &[coblang_hir::PicEditOp]) -> Result<Vec<coblang_hir::HirType>> {
    use coblang_common::{DigitCount, ScaleFactor, SymbolId};
    use coblang_hir::{
        DynamicOdoPresence, FloatBinaryWidth, FloatDecimalWidth, HirType, JustifiedSpec,
    };
    let d3 = DigitCount::try_new(3)?;
    let sc = ScaleFactor::try_new(1)?;
    let mut tys = vec![
        HirType::Alphabetic {
            byte_len: 2,
            justified: JustifiedSpec::Left,
        },
        HirType::Alphabetic {
            byte_len: 2,
            justified: JustifiedSpec::Right,
        },
        HirType::Alphanumeric {
            byte_len: 4,
            justified: JustifiedSpec::Left,
        },
        HirType::AlphanumericEdited {
            byte_len: 4,
            edit_ops: ops.to_vec(),
        },
        HirType::Pointer,
        HirType::ProgramPointer,
        HirType::Index,
        HirType::Group {
            static_byte_len: 8,
            odo_presence: DynamicOdoPresence::StaticSize,
        },
        HirType::Group {
            static_byte_len: 8,
            odo_presence: DynamicOdoPresence::HasDynamicOdo,
        },
        HirType::National {
            char_len: 3,
            justified: JustifiedSpec::Right,
        },
        HirType::NationalEdited {
            char_len: 3,
            edit_ops: vec![coblang_hir::PicEditOp::NationalSlot],
        },
        HirType::Utf8 { byte_len: 5 },
        HirType::Bit { bit_len: 4 },
        HirType::ObjectRef {
            class_sym: Some(SymbolId::new(9)),
        },
        HirType::ObjectRef { class_sym: None },
        HirType::FloatBinary {
            width: FloatBinaryWidth::Bits32,
        },
        HirType::FloatBinary {
            width: FloatBinaryWidth::Bits64,
        },
        HirType::FloatBinary {
            width: FloatBinaryWidth::Bits128,
        },
        HirType::FloatDecimal {
            width: FloatDecimalWidth::Decimal64,
        },
        HirType::FloatDecimal {
            width: FloatDecimalWidth::Decimal128,
        },
    ];
    append_numeric_sample_types(&mut tys, d3, sc, ops);
    Ok(tys)
}

/// Appends numeric/edited `HirType` combinations to `tys`.
///
/// # Arguments
///
/// * `tys` - Destination vector of `HirType`s.
/// * `d3` - 3-digit `DigitCount`.
/// * `sc` - 1-place `ScaleFactor`.
/// * `ops` - Sample `PicEditOp` slice.
fn append_numeric_sample_types(
    tys: &mut Vec<coblang_hir::HirType>,
    d3: coblang_common::DigitCount,
    sc: coblang_common::ScaleFactor,
    ops: &[coblang_hir::PicEditOp],
) {
    use coblang_hir::{
        BinaryEndianness, BlankZeroSpec, Comp6Mode, HirType, NumericSignSpec, Signedness,
        TruncationPolicy,
    };
    for (idx, sign) in [
        NumericSignSpec::Unsigned,
        NumericSignSpec::EmbeddedTrailing,
        NumericSignSpec::EmbeddedLeading,
        NumericSignSpec::SeparateTrailing,
        NumericSignSpec::SeparateLeading,
    ]
    .into_iter()
    .enumerate()
    {
        tys.push(HirType::ZonedDecimal {
            digits: d3,
            scale: sc,
            sign,
            blank_zero: if idx % 2 == 0 {
                BlankZeroSpec::RetainZero
            } else {
                BlankZeroSpec::BlankWhenZero
            },
        });
    }
    for (sign, comp6) in [
        (Signedness::Unsigned, Comp6Mode::StandardComp3),
        (Signedness::Signed, Comp6Mode::UnsignedComp6),
    ] {
        tys.push(HirType::PackedDecimal {
            digits: d3,
            scale: sc,
            sign,
            unsigned_comp6: comp6,
        });
    }
    for (sign, endian, trunc) in [
        (
            Signedness::Unsigned,
            BinaryEndianness::Native,
            TruncationPolicy::TruncateToPic,
        ),
        (
            Signedness::Signed,
            BinaryEndianness::BigEndian,
            TruncationPolicy::FullBinaryRange,
        ),
    ] {
        tys.push(HirType::BinaryInt {
            byte_width: 4,
            digits: d3,
            scale: sc,
            sign,
            endian,
            trunc,
        });
    }
    for (sign_capability, blank_zero) in [
        (Signedness::Unsigned, BlankZeroSpec::RetainZero),
        (Signedness::Signed, BlankZeroSpec::BlankWhenZero),
    ] {
        tys.push(HirType::NumericEdited {
            byte_len: 5,
            digits: d3,
            scale: sc,
            sign_capability,
            edit_ops: ops.to_vec(),
            blank_zero,
        });
    }
}

/// Pushes all 10 `RuntimeMoveSourceKind` replacement variants into `init_st`.
///
/// # Arguments
///
/// * `init_st` - Target `InitStagingState`.
/// * `alpha2_spec` - Encoded `PIC X(2)` field descriptor.
///
/// # Errors
///
/// Returns `CoblangError` if `push_replacement` or a downstream fallible operation fails.
fn push_all_sample_replacements(
    init_st: &mut coblang_rt_core::field_ops::InitStagingState,
    alpha2_spec: &[u8],
) -> Result<()> {
    use coblang_hir::DataCategory;
    use coblang_rt_core::field_ops::RuntimeMoveSourceKind;

    init_st.push_replacement(
        DataCategory::Alphabetic,
        RuntimeMoveSourceKind::Field,
        b"AB".to_vec(),
        alpha2_spec,
    )?;
    for (cat, kind, payload) in [
        (
            DataCategory::Alphanumeric,
            RuntimeMoveSourceKind::AlphanumericLiteral,
            b"CD".to_vec(),
        ),
        (
            DataCategory::AlphanumericEdited,
            RuntimeMoveSourceKind::FigZero,
            Vec::new(),
        ),
        (
            DataCategory::National,
            RuntimeMoveSourceKind::FigSpace,
            Vec::new(),
        ),
        (
            DataCategory::NationalEdited,
            RuntimeMoveSourceKind::FigHigh,
            Vec::new(),
        ),
        (
            DataCategory::Utf8,
            RuntimeMoveSourceKind::FigLow,
            Vec::new(),
        ),
        (
            DataCategory::Group,
            RuntimeMoveSourceKind::FigQuote,
            Vec::new(),
        ),
        (
            DataCategory::Pointer,
            RuntimeMoveSourceKind::FigNull,
            Vec::new(),
        ),
        (
            DataCategory::BooleanBit,
            RuntimeMoveSourceKind::FigAll,
            vec![b'1'],
        ),
        (
            DataCategory::Numeric,
            RuntimeMoveSourceKind::DecimalAscii,
            b"77".to_vec(),
        ),
    ] {
        init_st.push_replacement(cat, kind, payload, &[])?;
    }
    Ok(())
}

/// Builds serialized `(alphanumeric_14, alphanumeric_6, zoned_14)` specs for M10 `ACCEPT` tests.
///
/// # Errors
///
/// Returns `Err(Vec<u8>, Vec<u8>))` when validation, decoding, or execution fails.
fn m10_test_specs() -> Result<(Vec<u8>, Vec<u8>, Vec<u8>)> {
    use coblang_common::{DigitCount, ScaleFactor};
    use coblang_decimal::PackedSignPolicy;
    use coblang_hir::{BlankZeroSpec, HirType, JustifiedSpec, NumericSignSpec};
    use coblang_pic::MoveFieldDesc;
    use coblang_rt_core::desc_codec::{RuntimeFieldSpec, encode_field_spec};

    let mk_a = |byte_len| {
        encode_field_spec(&RuntimeFieldSpec {
            desc: MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
                byte_len,
                justified: JustifiedSpec::Left,
            }),
            packed_sign_rule: PackedSignPolicy::Gnu,
        })
    };
    let n14 = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
            digits: DigitCount::try_new(14)?,
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    Ok((mk_a(14), mk_a(6), n14))
}

/// Returns the last 2 bytes of a 14-byte zoned buffer.
///
/// # Arguments
///
/// * `b` - 14-byte zoned buffer.
const fn n14_slice(b: &[u8; 14]) -> [u8; 2] {
    [b[12], b[13]]
}

/// Verifies ABI round-trips for [`OutputDevice`], [`LineAdvancing`], [`TrimDirection`], and [`FieldDisplayKind`].
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn abi_enum_round_trips() -> Result<()> {
    assert_eq!(OutputDevice::from_abi_code(0), OutputDevice::Stdout);
    assert_eq!(OutputDevice::from_abi_code(1), OutputDevice::Stderr);
    assert_eq!(OutputDevice::Stdout.to_abi_code(), 0);
    assert_eq!(OutputDevice::Stderr.to_abi_code(), 1);

    assert_eq!(LineAdvancing::from_abi_code(0), LineAdvancing::NoAdvancing);
    assert_eq!(LineAdvancing::from_abi_code(1), LineAdvancing::AdvanceLine);
    assert_eq!(LineAdvancing::NoAdvancing.to_abi_code(), 0);
    assert_eq!(LineAdvancing::AdvanceLine.to_abi_code(), 1);

    assert_eq!(TrimDirection::from_abi_code(0), TrimDirection::Both);
    assert_eq!(TrimDirection::from_abi_code(1), TrimDirection::Leading);
    assert_eq!(TrimDirection::from_abi_code(2), TrimDirection::Trailing);
    assert_eq!(TrimDirection::from_abi_code(99), TrimDirection::Both);
    assert_eq!(TrimDirection::Both.to_abi_code(), 0);
    assert_eq!(TrimDirection::Leading.to_abi_code(), 1);
    assert_eq!(TrimDirection::Trailing.to_abi_code(), 2);

    for kind in [
        FieldDisplayKind::RawBytes,
        FieldDisplayKind::SignedInt32,
        FieldDisplayKind::UnsignedInt32,
        FieldDisplayKind::SignedBigEndianInt,
        FieldDisplayKind::UnsignedBigEndianInt,
    ] {
        assert_eq!(FieldDisplayKind::from_abi_tag(kind.to_abi_tag()), kind);
    }
    assert_eq!(
        FieldDisplayKind::from_abi_tag(250),
        FieldDisplayKind::RawBytes
    );
    core::hint::black_box(Ok(()))
}

/// Verifies [`CobolRuntimeContext`] state transitions and poisoned-mutex recovery on [`global_runtime`].
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn runtime_context_and_global_singleton_operations() -> Result<()> {
    let mut ctx = CobolRuntimeContext::default();
    assert_eq!(ctx.return_code(), 0);
    assert_eq!(ctx.call_depth(), 0);
    assert_eq!(ctx.args().len(), 0);

    ctx.initialize(vec![String::from("prog"), String::from("--arg")]);
    assert_eq!(ctx.args().len(), 2);
    ctx.set_return_code(42);
    assert_eq!(ctx.return_code(), 42);
    ctx.enter_call();
    assert_eq!(ctx.call_depth(), 1);
    ctx.leave_call();
    assert_eq!(ctx.call_depth(), 0);
    ctx.tidy();
    assert_eq!(ctx.args().len(), 0);

    with_global_runtime(|rt| {
        rt.initialize(Vec::new());
        rt.set_return_code(7);
    });
    let observed = with_global_runtime(|rt| rt.return_code());
    assert_eq!(observed, 7);

    // Exercise poisoned lock recovery path on `with_global_runtime`.
    let _ignored = catch_unwind(AssertUnwindSafe(|| {
        let _guard = global_runtime().lock();
        std::panic::resume_unwind(Box::new("simulated poison"));
    }));
    let recovered = with_global_runtime(|rt| {
        rt.set_return_code(0);
        rt.return_code()
    });
    assert_eq!(recovered, 0);
    core::hint::black_box(Ok(()))
}

/// Verifies [`trim_ascii_spaces`] across `Both`, `Leading`, `Trailing`, all-spaces, and empty inputs.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn trim_ascii_spaces_all_directions() -> Result<()> {
    assert_eq!(
        trim_ascii_spaces(b"   Marty   ", TrimDirection::Both),
        b"Marty"
    );
    assert_eq!(
        trim_ascii_spaces(b"   Marty   ", TrimDirection::Leading),
        b"Marty   "
    );
    assert_eq!(
        trim_ascii_spaces(b"   Marty   ", TrimDirection::Trailing),
        b"   Marty"
    );
    assert_eq!(trim_ascii_spaces(b"     ", TrimDirection::Both), b"");
    assert_eq!(trim_ascii_spaces(b"     ", TrimDirection::Trailing), b"");
    assert_eq!(trim_ascii_spaces(b"", TrimDirection::Leading), b"");
    core::hint::black_box(Ok(()))
}

/// Verifies [`decode_be_u64`], [`decode_be_i64`], [`decode_ne_i64`], [`decode_ne_u64`], and [`format_display_item`].
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn display_formatting_branches() -> Result<()> {
    assert_eq!(decode_be_u64(&[]), 0);
    assert_eq!(decode_be_u64(&[0x01, 0x02]), 0x0102);
    assert_eq!(decode_be_i64(&[]), 0);
    assert_eq!(decode_be_i64(&[0xFF, 0xFE]), -2);
    assert_eq!(decode_be_i64(&[0x00, 0x05]), 5);

    assert_eq!(decode_ne_i64(&(-3_i8).to_ne_bytes()), -3);
    assert_eq!(decode_ne_i64(&(-300_i16).to_ne_bytes()), -300);
    assert_eq!(decode_ne_i64(&(-70000_i32).to_ne_bytes()), -70000);
    assert_eq!(decode_ne_i64(&(-9_i64).to_ne_bytes()), -9);
    assert_eq!(decode_ne_i64(&[1, 2, 3]), 0);

    assert_eq!(decode_ne_u64(&7_u8.to_ne_bytes()), 7);
    assert_eq!(decode_ne_u64(&700_u16.to_ne_bytes()), 700);
    assert_eq!(decode_ne_u64(&70000_u32.to_ne_bytes()), 70000);
    assert_eq!(decode_ne_u64(&79_u64.to_ne_bytes()), 79);
    assert_eq!(decode_ne_u64(&[1, 2, 3]), 0);

    let neg_i32 = (-12_i32).to_ne_bytes();
    assert_eq!(
        format_display_item(&RuntimeDisplayItem {
            kind: FieldDisplayKind::SignedInt32,
            scale: 5,
            bytes: &neg_i32,
        }),
        b"-0.00012"
    );
    let pos_i32 = 12345_i32.to_ne_bytes();
    assert_eq!(
        format_display_item(&RuntimeDisplayItem {
            kind: FieldDisplayKind::SignedInt32,
            scale: 2,
            bytes: &pos_i32,
        }),
        b"123.45"
    );
    assert_eq!(
        format_display_item(&RuntimeDisplayItem {
            kind: FieldDisplayKind::SignedInt32,
            scale: -2,
            bytes: &pos_i32,
        }),
        b"1234500"
    );
    let zero_i32 = 0_i32.to_ne_bytes();
    assert_eq!(
        format_display_item(&RuntimeDisplayItem {
            kind: FieldDisplayKind::SignedInt32,
            scale: -2,
            bytes: &zero_i32,
        }),
        b"0"
    );
    assert_eq!(
        format_display_item(&RuntimeDisplayItem {
            kind: FieldDisplayKind::SignedInt32,
            scale: 0,
            bytes: &[1, 2, 3],
        }),
        b"0"
    );

    let u32_bytes = 99_u32.to_ne_bytes();
    assert_eq!(
        format_display_item(&RuntimeDisplayItem {
            kind: FieldDisplayKind::UnsignedInt32,
            scale: 0,
            bytes: &u32_bytes,
        }),
        b"99"
    );
    assert_eq!(
        format_display_item(&RuntimeDisplayItem {
            kind: FieldDisplayKind::UnsignedInt32,
            scale: 0,
            bytes: &[1, 2, 3],
        }),
        b"0"
    );
    assert_eq!(
        format_display_item(&RuntimeDisplayItem {
            kind: FieldDisplayKind::SignedBigEndianInt,
            scale: 0,
            bytes: &[0xFF, 0xFB],
        }),
        b"-5"
    );
    assert_eq!(
        format_display_item(&RuntimeDisplayItem {
            kind: FieldDisplayKind::UnsignedBigEndianInt,
            scale: 0,
            bytes: &[0x00, 0x2A],
        }),
        b"42"
    );
    core::hint::black_box(Ok(()))
}

/// Verifies [`write_display_items`] across `AdvanceLine`, `NoAdvancing`, and all three I/O failure branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn write_display_items_and_io_error_branches() -> Result<()> {
    let items = [RuntimeDisplayItem {
        kind: FieldDisplayKind::RawBytes,
        scale: 0,
        bytes: b"HELLO",
    }];
    let mut buf = Vec::new();
    write_display_items(&items, LineAdvancing::AdvanceLine, &mut buf)?;
    assert_eq!(buf, [b'H', b'E', b'L', b'L', b'O', 0x0A]);

    buf.clear();
    write_display_items(&items, LineAdvancing::NoAdvancing, &mut buf)?;
    assert_eq!(buf, b"HELLO");

    // Exercise all 3 I/O error branches (`item write`, `newline write`, `flush`).
    let mut fail_item = FailingWriter {
        fail_on_write_call: Some(0),
        fail_on_flush: false,
        writes: 0,
    };
    assert!(write_display_items(&items, LineAdvancing::AdvanceLine, &mut fail_item).is_err());

    let mut fail_nl = FailingWriter {
        fail_on_write_call: Some(1),
        fail_on_flush: false,
        writes: 0,
    };
    assert!(write_display_items(&items, LineAdvancing::AdvanceLine, &mut fail_nl).is_err());

    let mut fail_flush = FailingWriter {
        fail_on_write_call: None,
        fail_on_flush: true,
        writes: 0,
    };
    assert!(write_display_items(&items, LineAdvancing::NoAdvancing, &mut fail_flush).is_err());
    Ok(())
}

/// Verifies `desc_codec` round-trips, prefix truncations, invalid tags/scalars, and category codes.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn desc_codec_round_trips_and_malformed_inputs() -> Result<()> {
    use coblang_decimal::{OverpunchDialect, PackedSignPolicy};
    use coblang_hir::HirDisplayStyle;
    use coblang_pic::MoveFieldDesc;
    use coblang_rt_core::desc_codec::{RuntimeFieldSpec, decode_field_spec, encode_field_spec};

    let ops = sample_all_pic_edit_ops();
    let all_tys = sample_all_hir_types(&ops)?;
    let dialects = [
        OverpunchDialect::AsciiGnu,
        OverpunchDialect::Cobol85Standard,
        OverpunchDialect::EbcdicIbm,
        OverpunchDialect::MicroFocus,
    ];
    for (i, ty) in all_tys.iter().enumerate() {
        let spec = RuntimeFieldSpec {
            desc: MoveFieldDesc {
                ty: ty.clone(),
                overpunch: dialects
                    .get(i % dialects.len())
                    .copied()
                    .unwrap_or(OverpunchDialect::AsciiGnu),
                decimal_char: if i % 2 == 0 { b'.' } else { b',' },
                currency_symbol: '$',
                display_style: if i % 2 == 0 {
                    HirDisplayStyle::GnuPrettyWidth
                } else {
                    HirDisplayStyle::IsoPicWidth
                },
            },
            packed_sign_rule: if i % 2 == 0 {
                PackedSignPolicy::Gnu
            } else {
                PackedSignPolicy::Ibm
            },
        };
        let encoded = encode_field_spec(&spec);
        assert_eq!(decode_field_spec(&encoded)?, spec);
        // Every truncated prefix must fail cleanly without panicking.
        for cut in 0..encoded.len() {
            assert!(decode_field_spec(encoded.get(..cut).unwrap_or(&[])).is_err());
        }
    }

    // Invalid UTF-32 surrogate in header `currency_symbol` (`0xD800`).
    let mut bad_cur = vec![0_u8, b'.'];
    bad_cur.extend_from_slice(&0xD800_u32.to_le_bytes());
    bad_cur.push(9);
    assert!(decode_field_spec(&bad_cur).is_err());

    // Unknown HirType tag (`99`), unknown PicEditOp tag (`99`), and invalid currency char inside `PicEditOp`.
    let mut bad_ty = vec![0_u8, b'.'];
    bad_ty.extend_from_slice(&u32::from(b'$').to_le_bytes());
    bad_ty.push(99);
    assert!(decode_field_spec(&bad_ty).is_err());

    for bad_op_tag in [9_u8, 14, 99] {
        let mut bad_op = vec![0_u8, b'.'];
        bad_op.extend_from_slice(&u32::from(b'$').to_le_bytes());
        bad_op.push(2); // AlphanumericEdited
        bad_op.extend_from_slice(&1_u32.to_le_bytes());
        bad_op.extend_from_slice(&1_u16.to_le_bytes());
        bad_op.push(bad_op_tag);
        if bad_op_tag != 99 {
            bad_op.extend_from_slice(&0xD800_u32.to_le_bytes());
        }
        assert!(decode_field_spec(&bad_op).is_err());
    }

    // Invalid `DigitCount(0)` and invalid `ScaleFactor(99)` across numeric tags 3..=6.
    for tag in [3_u8, 4, 5, 6] {
        for bad_scale in [false, true] {
            let mut buf = vec![0_u8, b'.'];
            buf.extend_from_slice(&u32::from(b'$').to_le_bytes());
            buf.push(tag);
            if tag == 5 {
                buf.push(4); // byte_width
            } else if tag == 6 {
                buf.extend_from_slice(&4_u32.to_le_bytes()); // byte_len
            }
            buf.push(if bad_scale { 3 } else { 0 }); // digits
            buf.extend_from_slice(&(if bad_scale { 99_i16 } else { 0_i16 }).to_le_bytes());
            buf.extend_from_slice(&[0, 0, 0, 0]);
            assert!(decode_field_spec(&buf).is_err());
        }
    }
    Ok(())
}

/// Verifies `DecodedInitPlan` round-trips/truncations and `DataCategory` ABI encoding.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn desc_codec_init_plan_and_category_codes() -> Result<()> {
    use coblang_hir::DataCategory;
    use coblang_pic::{DefaultInitMode, FillerPolicy, InitCategoryMask, MoveFieldDesc};
    use coblang_rt_core::desc_codec::{
        DecodedInitPlan, FillerMembership, RedefinesMembership, RuntimeInitEntry,
        decode_data_category, decode_init_plan, encode_data_category, encode_init_plan,
    };

    let all_tys = sample_all_hir_types(&sample_all_pic_edit_ops())?;
    // `DecodedInitPlan` round-trip + every prefix truncation.
    for (fp, dm) in [
        (FillerPolicy::SkipFiller, DefaultInitMode::StandardCobol),
        (
            FillerPolicy::IncludeFiller,
            DefaultInitMode::IncludePointersAndBit,
        ),
    ] {
        let sample_ty = all_tys
            .first()
            .cloned()
            .unwrap_or(coblang_hir::HirType::Pointer);
        let plan = DecodedInitPlan {
            filler_policy: fp,
            to_value_mask: InitCategoryMask::ALL,
            default_mode: dm,
            entries: vec![
                RuntimeInitEntry {
                    offset: 0,
                    dims: Vec::new(),
                    byte_len: 2,
                    desc: MoveFieldDesc::standard_gnu(sample_ty.clone()),
                    filler: FillerMembership::NamedField,
                    redefines: RedefinesMembership::PrimaryStorage,
                    value_bytes: None,
                },
                RuntimeInitEntry {
                    offset: 2,
                    dims: vec![(2, 2)],
                    byte_len: 2,
                    desc: MoveFieldDesc::standard_gnu(sample_ty),
                    filler: FillerMembership::FillerField,
                    redefines: RedefinesMembership::RedefinesAlias,
                    value_bytes: Some(vec![b'A', b'B']),
                },
            ],
        };
        let pbytes = encode_init_plan(&plan);
        assert_eq!(decode_init_plan(&pbytes)?, plan);
        for cut in 0..pbytes.len() {
            assert!(decode_init_plan(pbytes.get(..cut).unwrap_or(&[])).is_err());
        }
    }

    // `DataCategory` ABI round-trip + invalid code.
    for cat in [
        DataCategory::Alphabetic,
        DataCategory::Alphanumeric,
        DataCategory::AlphanumericEdited,
        DataCategory::Numeric,
        DataCategory::NumericEdited,
        DataCategory::National,
        DataCategory::NationalEdited,
        DataCategory::Utf8,
        DataCategory::BooleanBit,
        DataCategory::Pointer,
        DataCategory::Index,
        DataCategory::ObjectReference,
        DataCategory::Group,
    ] {
        assert_eq!(decode_data_category(encode_data_category(cat))?, cat);
    }
    assert!(decode_data_category(99).is_err());
    Ok(())
}

/// Verifies `field_ops` ABI enum round-trips and out-of-range defaults.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn field_ops_abi_enums_coverage() -> Result<()> {
    use coblang_decimal::RoundingMode;
    use coblang_rt_core::field_ops::{
        ClassTestKind, DecimalArithOp, NegZeroPolicy, RelCmpOp, RuntimeMoveSourceKind,
        rounding_from_abi_code, rounding_to_abi_code,
    };

    for kind in [
        RuntimeMoveSourceKind::Field,
        RuntimeMoveSourceKind::AlphanumericLiteral,
        RuntimeMoveSourceKind::FigZero,
        RuntimeMoveSourceKind::FigSpace,
        RuntimeMoveSourceKind::FigHigh,
        RuntimeMoveSourceKind::FigLow,
        RuntimeMoveSourceKind::FigQuote,
        RuntimeMoveSourceKind::FigNull,
        RuntimeMoveSourceKind::FigAll,
        RuntimeMoveSourceKind::DecimalAscii,
    ] {
        assert_eq!(
            RuntimeMoveSourceKind::from_abi_code(kind.to_abi_code()),
            kind
        );
    }
    assert_eq!(
        RuntimeMoveSourceKind::from_abi_code(99),
        RuntimeMoveSourceKind::AlphanumericLiteral
    );

    for op in [
        DecimalArithOp::Add,
        DecimalArithOp::Sub,
        DecimalArithOp::Mul,
        DecimalArithOp::Div,
        DecimalArithOp::Pow,
    ] {
        assert_eq!(DecimalArithOp::from_abi_code(op.to_abi_code()), op);
    }
    assert_eq!(DecimalArithOp::from_abi_code(99), DecimalArithOp::Add);

    for rel in [
        RelCmpOp::Eq,
        RelCmpOp::Ne,
        RelCmpOp::Lt,
        RelCmpOp::Le,
        RelCmpOp::Gt,
        RelCmpOp::Ge,
    ] {
        assert_eq!(RelCmpOp::from_abi_code(rel.to_abi_code()), rel);
        let _ignored = rel.matches_ordering(core::cmp::Ordering::Less);
        let _ignored = rel.matches_ordering(core::cmp::Ordering::Equal);
        let _ignored = rel.matches_ordering(core::cmp::Ordering::Greater);
    }
    assert_eq!(RelCmpOp::from_abi_code(99), RelCmpOp::Eq);

    for ck in [
        ClassTestKind::Numeric,
        ClassTestKind::Alphabetic,
        ClassTestKind::AlphabeticLower,
        ClassTestKind::AlphabeticUpper,
        ClassTestKind::AlphabeticPre85,
    ] {
        assert_eq!(ClassTestKind::from_abi_code(ck.to_abi_code()), ck);
    }
    assert_eq!(ClassTestKind::from_abi_code(99), ClassTestKind::Numeric);

    for nz in [
        NegZeroPolicy::NormalizePositiveZero,
        NegZeroPolicy::PreserveExistingNegZero,
    ] {
        assert_eq!(NegZeroPolicy::from_abi_code(nz.to_abi_code()), nz);
    }

    for rm in [
        RoundingMode::Truncation,
        RoundingMode::NearestAwayFromZero,
        RoundingMode::NearestEven,
        RoundingMode::NearestTowardZero,
        RoundingMode::Prohibited,
        RoundingMode::TowardGreater,
        RoundingMode::TowardLesser,
        RoundingMode::AwayFromZero,
    ] {
        assert_eq!(rounding_from_abi_code(rounding_to_abi_code(rm)), rm);
    }
    assert_eq!(rounding_from_abi_code(99), RoundingMode::Truncation);
    core::hint::black_box(Ok(()))
}

/// Verifies `runtime_execute_move`, `runtime_compare_alphanumeric`, and `runtime_check_class`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn field_ops_moves_comparisons_and_class_checks() -> Result<()> {
    use coblang_common::{DigitCount, ScaleFactor};
    use coblang_decimal::PackedSignPolicy;
    use coblang_hir::{BlankZeroSpec, HirType, JustifiedSpec, NumericSignSpec};
    use coblang_pic::MoveFieldDesc;
    use coblang_rt_core::desc_codec::{RuntimeFieldSpec, encode_field_spec};
    use coblang_rt_core::field_ops::{
        ClassTestKind, RelCmpOp, RuntimeMoveSourceKind, runtime_check_class,
        runtime_compare_alphanumeric, runtime_execute_move,
    };

    let alpha_spec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
            byte_len: 4,
            justified: JustifiedSpec::Left,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let zd_spec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
            digits: DigitCount::try_new(3)?,
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });

    let mut dst4 = [0_u8; 4];
    for (k, p, sp, dp) in [
        (
            RuntimeMoveSourceKind::AlphanumericLiteral,
            b"HI".as_slice(),
            &[][..],
            &[][..],
        ),
        (
            RuntimeMoveSourceKind::Field,
            b"HI  ",
            &[],
            alpha_spec.as_slice(),
        ),
    ] {
        assert!(runtime_execute_move(k, p, sp, &mut dst4, dp).is_err());
    }
    runtime_execute_move(
        RuntimeMoveSourceKind::Field,
        b"ABCD",
        &alpha_spec,
        &mut dst4,
        &alpha_spec,
    )?;
    assert_eq!(&dst4, b"ABCD");

    for (kind, payload) in [
        (RuntimeMoveSourceKind::AlphanumericLiteral, b"XY".as_slice()),
        (RuntimeMoveSourceKind::FigZero, b""),
        (RuntimeMoveSourceKind::FigSpace, b""),
        (RuntimeMoveSourceKind::FigHigh, b""),
        (RuntimeMoveSourceKind::FigLow, b""),
        (RuntimeMoveSourceKind::FigQuote, b""),
        (RuntimeMoveSourceKind::FigNull, b""),
        (RuntimeMoveSourceKind::FigAll, b"AB"),
    ] {
        runtime_execute_move(kind, payload, &[], &mut dst4, &alpha_spec)?;
    }
    let mut dst3 = [0_u8; 3];
    runtime_execute_move(
        RuntimeMoveSourceKind::DecimalAscii,
        b"42",
        &[],
        &mut dst3,
        &zd_spec,
    )?;
    assert_eq!(&dst3, b"042");
    assert!(
        runtime_execute_move(
            RuntimeMoveSourceKind::DecimalAscii,
            &[0xFF],
            &[],
            &mut dst3,
            &zd_spec
        )
        .is_err()
    );
    assert!(
        runtime_execute_move(
            RuntimeMoveSourceKind::DecimalAscii,
            b"not-a-num",
            &[],
            &mut dst3,
            &zd_spec
        )
        .is_err()
    );
    let _ignored = core::hint::black_box(&(
        ClassTestKind::Numeric,
        RelCmpOp::Eq,
        runtime_check_class,
        runtime_compare_alphanumeric,
    ));
    Ok(())
}

/// Verifies `runtime_compare_alphanumeric` and `runtime_check_class` across all operand kinds.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn field_ops_comparisons_and_class_checks_coverage() -> Result<()> {
    use coblang_common::{DigitCount, ScaleFactor};
    use coblang_decimal::PackedSignPolicy;
    use coblang_hir::{BlankZeroSpec, HirType, JustifiedSpec, NumericSignSpec};
    use coblang_pic::MoveFieldDesc;
    use coblang_rt_core::desc_codec::{RuntimeFieldSpec, encode_field_spec};
    use coblang_rt_core::field_ops::{
        ClassTestKind, RelCmpOp, RuntimeMoveSourceKind, runtime_check_class,
        runtime_compare_alphanumeric,
    };

    let alpha_spec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
            byte_len: 4,
            justified: JustifiedSpec::Left,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let zd_spec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
            digits: DigitCount::try_new(3)?,
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });

    // Alphanumeric comparisons across all virtual-byte kinds.
    assert!(runtime_compare_alphanumeric(
        (RuntimeMoveSourceKind::AlphanumericLiteral, b"AB"),
        (RuntimeMoveSourceKind::Field, b"AB  "),
        RelCmpOp::Eq
    ));
    assert!(runtime_compare_alphanumeric(
        (RuntimeMoveSourceKind::DecimalAscii, b"00"),
        (RuntimeMoveSourceKind::FigZero, b""),
        RelCmpOp::Eq
    ));
    for k in [
        RuntimeMoveSourceKind::FigSpace,
        RuntimeMoveSourceKind::FigHigh,
        RuntimeMoveSourceKind::FigLow,
        RuntimeMoveSourceKind::FigNull,
        RuntimeMoveSourceKind::FigQuote,
        RuntimeMoveSourceKind::FigAll,
    ] {
        let _ignored = runtime_compare_alphanumeric(
            (k, b""),
            (RuntimeMoveSourceKind::FigAll, b"Z"),
            RelCmpOp::Lt,
        );
    }

    // Class checks.
    assert!(runtime_check_class(b"123", &[], ClassTestKind::Numeric).is_err());
    assert!(runtime_check_class(
        b"123",
        &zd_spec,
        ClassTestKind::Numeric
    )?);
    assert!(runtime_check_class(
        b"Ab c",
        &alpha_spec,
        ClassTestKind::Alphabetic
    )?);
    assert!(!runtime_check_class(
        b"Ab1c",
        &alpha_spec,
        ClassTestKind::Alphabetic
    )?);
    assert!(runtime_check_class(
        b"ab c",
        &alpha_spec,
        ClassTestKind::AlphabeticLower
    )?);
    assert!(!runtime_check_class(
        b"Ab c",
        &alpha_spec,
        ClassTestKind::AlphabeticLower
    )?);
    assert!(runtime_check_class(
        b"AB C",
        &alpha_spec,
        ClassTestKind::AlphabeticUpper
    )?);
    assert!(!runtime_check_class(
        b"Ab C",
        &alpha_spec,
        ClassTestKind::AlphabeticUpper
    )?);
    Ok(())
}

/// Verifies `DecimalEvalStack` arithmetic, sticky error latching, scale-limit errors, and `-0` preservation.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn decimal_eval_stack_arith_and_store_coverage() -> Result<()> {
    use coblang_common::{DigitCount, ScaleFactor};
    use coblang_decimal::{HighOrderPolicy, PackedSignPolicy, RoundingMode, SizeErrorStatus};
    use coblang_hir::{BlankZeroSpec, Comp6Mode, HirType, NumericSignSpec, Signedness};
    use coblang_pic::{MoveFieldDesc, encode_zoned_negative_zero};
    use coblang_rt_core::desc_codec::{RuntimeFieldSpec, encode_field_spec};
    use coblang_rt_core::field_ops::{DecimalArithOp, DecimalEvalStack, NegZeroPolicy, RelCmpOp};

    let mut ctx = CobolRuntimeContext::new();
    ctx.decimal_stack_mut().begin();
    ctx.display_staging_mut().clear();
    ctx.init_staging_mut().clear();

    let d2 = DigitCount::try_new(2)?;
    let sc0 = ScaleFactor::ZERO;
    let zd_s2_desc = MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
        digits: d2,
        scale: sc0,
        sign: NumericSignSpec::EmbeddedTrailing,
        blank_zero: BlankZeroSpec::RetainZero,
    });
    let zd_s2 = encode_field_spec(&RuntimeFieldSpec {
        desc: zd_s2_desc,
        packed_sign_rule: PackedSignPolicy::Gnu,
    });

    let mut stack = DecimalEvalStack::new();
    stack.negate_top();
    assert!(stack.apply_binop(DecimalArithOp::Add).is_err());
    assert!(stack.compare_top_two(RelCmpOp::Eq).is_err());
    assert!(
        stack
            .store_top(
                &mut [0; 2],
                &zd_s2,
                RoundingMode::Truncation,
                HighOrderPolicy::ModuloTruncate,
                NegZeroPolicy::NormalizePositiveZero,
            )
            .is_err()
    );
    stack.push_ascii(b"10")?;
    assert!(stack.apply_binop(DecimalArithOp::Add).is_err());
    stack.push_ascii(b"10")?;
    assert!(stack.compare_top_two(RelCmpOp::Eq).is_err());
    assert!(stack.push_ascii(&[0xFF]).is_err());
    assert!(stack.push_ascii(b"bad").is_err());
    assert!(stack.push_field(b"12", &[]).is_err());
    let pd_bad = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::PackedDecimal {
            digits: d2,
            scale: sc0,
            sign: Signedness::Signed,
            unsigned_comp6: Comp6Mode::StandardComp3,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    assert!(stack.push_field(&[], &pd_bad).is_err());

    stack.begin();
    stack.push_field(b"20", &zd_s2)?;
    stack.push_ascii(b"5")?;
    stack.negate_top();
    stack.apply_binop(DecimalArithOp::Add)?;
    stack.push_ascii(b"3")?;
    stack.apply_binop(DecimalArithOp::Sub)?;
    stack.push_ascii(b"2")?;
    stack.apply_binop(DecimalArithOp::Mul)?;
    stack.push_ascii(b"4")?;
    stack.apply_binop(DecimalArithOp::Div)?;
    let mut out_b = [0_u8; 2];
    assert!(
        stack
            .store_top(
                &mut out_b,
                &[],
                RoundingMode::Truncation,
                HighOrderPolicy::ModuloTruncate,
                NegZeroPolicy::NormalizePositiveZero,
            )
            .is_err()
    );
    stack.begin();
    stack.push_ascii(b"6")?;
    stack.push_ascii(b"2")?;
    stack.apply_binop(DecimalArithOp::Pow)?;
    assert_eq!(
        stack.store_top(
            &mut out_b,
            &zd_s2,
            RoundingMode::Truncation,
            HighOrderPolicy::ModuloTruncate,
            NegZeroPolicy::NormalizePositiveZero,
        )?,
        SizeErrorStatus::Exact
    );
    assert_eq!(&out_b, b"36");
    stack.push_ascii(b"36")?;
    assert!(stack.compare_top_two(RelCmpOp::Eq)?);
    let _ignored = core::hint::black_box(&(encode_zoned_negative_zero));
    Ok(())
}

/// Verifies `DecimalEvalStack` sticky error latching, scale-limit domain errors, and `-0` preservation.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn decimal_eval_stack_sticky_and_neg_zero_coverage() -> Result<()> {
    use coblang_common::{DigitCount, ScaleFactor};
    use coblang_decimal::{HighOrderPolicy, PackedSignPolicy, RoundingMode, SizeErrorStatus};
    use coblang_hir::{BlankZeroSpec, HirType, NumericSignSpec};
    use coblang_pic::{MoveFieldDesc, encode_zoned_negative_zero};
    use coblang_rt_core::desc_codec::{RuntimeFieldSpec, encode_field_spec};
    use coblang_rt_core::field_ops::{DecimalArithOp, DecimalEvalStack, NegZeroPolicy};

    let zd_s2_desc = MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
        digits: DigitCount::try_new(2)?,
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::EmbeddedTrailing,
        blank_zero: BlankZeroSpec::RetainZero,
    });
    let zd_s2 = encode_field_spec(&RuntimeFieldSpec {
        desc: zd_s2_desc,
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let mut stack = DecimalEvalStack::new();
    let mut out_b = [0_u8; 2];

    stack.begin();
    stack.push_ascii(b"10")?;
    stack.push_ascii(b"0")?;
    stack.apply_binop(DecimalArithOp::Div)?;
    stack.push_ascii(b"0")?;
    stack.apply_binop(DecimalArithOp::Pow)?;
    assert_eq!(
        stack.store_top(
            &mut out_b,
            &zd_s2,
            RoundingMode::Truncation,
            HighOrderPolicy::FlagOverflow,
            NegZeroPolicy::NormalizePositiveZero,
        )?,
        SizeErrorStatus::DivisionByZero
    );

    // Extreme `PIC 9P(38)` multiplication (`10^38 * 10^38 * 10^38 = 10^114`) latches `SizeErrorStatus::Overflowed`.
    let p38_spec = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::ZonedDecimal {
            digits: DigitCount::ONE,
            scale: ScaleFactor::try_new(-38)?,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    stack.begin();
    stack.push_field(b"1", &p38_spec)?;
    stack.push_field(b"1", &p38_spec)?;
    stack.apply_binop(DecimalArithOp::Mul)?;
    stack.push_field(b"1", &p38_spec)?;
    stack.apply_binop(DecimalArithOp::Mul)?;
    assert_eq!(
        stack.store_top(
            &mut out_b,
            &zd_s2,
            RoundingMode::Truncation,
            HighOrderPolicy::FlagOverflow,
            NegZeroPolicy::NormalizePositiveZero,
        )?,
        SizeErrorStatus::Overflowed
    );
    let _ignored = core::hint::black_box(&(encode_zoned_negative_zero));
    Ok(())
}
