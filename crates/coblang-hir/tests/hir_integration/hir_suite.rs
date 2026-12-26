//! Integration tests for `hir_suite` (hir suite).

use coblang_common::{DigitCount, Result, ScaleFactor, SymbolId};
use coblang_hir::{
    BinaryEndianness, BlankZeroSpec, Comp6Mode, DataCategory, DynamicOdoPresence,
    ExceptionCheckMask, FloatBinaryWidth, FloatDecimalWidth, HirType, JustifiedSpec,
    NumericSignSpec, PicEditOp, Signedness, TruncationPolicy,
};

/// Exercises alphabetic, alphanumeric, alphanumeric-edited, and zoned-decimal [`HirType`] variants.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn hir_type_alpha_and_zoned_categories_and_sizes() -> Result<()> {
    let d5 = DigitCount::try_new(5)?;
    let s0 = ScaleFactor::ZERO;

    let cases = [
        (
            HirType::Alphabetic {
                byte_len: 3,
                justified: JustifiedSpec::Left,
            },
            DataCategory::Alphabetic,
            3,
        ),
        (
            HirType::Alphanumeric {
                byte_len: 8,
                justified: JustifiedSpec::Right,
            },
            DataCategory::Alphanumeric,
            8,
        ),
        (
            HirType::AlphanumericEdited {
                byte_len: 4,
                edit_ops: vec![PicEditOp::AnyCharSlot],
            },
            DataCategory::AlphanumericEdited,
            4,
        ),
        (
            HirType::ZonedDecimal {
                digits: d5,
                scale: s0,
                sign: NumericSignSpec::Unsigned,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            DataCategory::Numeric,
            5,
        ),
        (
            HirType::ZonedDecimal {
                digits: d5,
                scale: s0,
                sign: NumericSignSpec::EmbeddedLeading,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            DataCategory::Numeric,
            5,
        ),
        (
            HirType::ZonedDecimal {
                digits: d5,
                scale: s0,
                sign: NumericSignSpec::EmbeddedTrailing,
                blank_zero: BlankZeroSpec::BlankWhenZero,
            },
            DataCategory::Numeric,
            5,
        ),
        (
            HirType::ZonedDecimal {
                digits: d5,
                scale: s0,
                sign: NumericSignSpec::SeparateLeading,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            DataCategory::Numeric,
            6,
        ),
        (
            HirType::ZonedDecimal {
                digits: d5,
                scale: s0,
                sign: NumericSignSpec::SeparateTrailing,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            DataCategory::Numeric,
            6,
        ),
    ];

    for (ty, expected_cat, expected_bytes) in cases {
        assert_eq!(ty.category(), expected_cat);
        assert_eq!(ty.static_byte_size(), expected_bytes);
    }
    Ok(())
}

/// Exercises packed-decimal, binary-integer, and numeric-edited [`HirType`] variants.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn hir_type_packed_binary_and_edited_categories_and_sizes() -> Result<()> {
    let d5 = DigitCount::try_new(5)?;
    let d4 = DigitCount::try_new(4)?;
    let s0 = ScaleFactor::ZERO;

    let cases = [
        (
            HirType::PackedDecimal {
                digits: d5,
                scale: s0,
                sign: Signedness::Signed,
                unsigned_comp6: Comp6Mode::StandardComp3,
            },
            DataCategory::Numeric,
            3,
        ),
        (
            HirType::PackedDecimal {
                digits: d4,
                scale: s0,
                sign: Signedness::Unsigned,
                unsigned_comp6: Comp6Mode::UnsignedComp6,
            },
            DataCategory::Numeric,
            2,
        ),
        (
            HirType::BinaryInt {
                byte_width: 4,
                digits: d5,
                scale: s0,
                sign: Signedness::Signed,
                endian: BinaryEndianness::BigEndian,
                trunc: TruncationPolicy::TruncateToPic,
            },
            DataCategory::Numeric,
            4,
        ),
        (
            HirType::NumericEdited {
                byte_len: 7,
                digits: d5,
                scale: s0,
                sign_capability: Signedness::Signed,
                edit_ops: vec![PicEditOp::DigitSlot],
                blank_zero: BlankZeroSpec::BlankWhenZero,
            },
            DataCategory::NumericEdited,
            7,
        ),
    ];

    for (ty, expected_cat, expected_bytes) in cases {
        assert_eq!(ty.category(), expected_cat);
        assert_eq!(ty.static_byte_size(), expected_bytes);
    }
    Ok(())
}

/// Exercises floating-point, Unicode, bit, pointer, index, OO, and group [`HirType`] variants.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn hir_type_non_decimal_categories_and_static_sizes() -> Result<()> {
    let cases = [
        (
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits32,
            },
            DataCategory::Numeric,
            4,
        ),
        (
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits64,
            },
            DataCategory::Numeric,
            8,
        ),
        (
            HirType::FloatBinary {
                width: FloatBinaryWidth::Bits128,
            },
            DataCategory::Numeric,
            16,
        ),
        (
            HirType::FloatDecimal {
                width: FloatDecimalWidth::Decimal64,
            },
            DataCategory::Numeric,
            8,
        ),
        (
            HirType::FloatDecimal {
                width: FloatDecimalWidth::Decimal128,
            },
            DataCategory::Numeric,
            16,
        ),
        (
            HirType::National {
                char_len: 3,
                justified: JustifiedSpec::Left,
            },
            DataCategory::National,
            6,
        ),
        (
            HirType::NationalEdited {
                char_len: 4,
                edit_ops: vec![PicEditOp::NationalSlot],
            },
            DataCategory::NationalEdited,
            8,
        ),
        (HirType::Utf8 { byte_len: 12 }, DataCategory::Utf8, 12),
        (HirType::Bit { bit_len: 9 }, DataCategory::BooleanBit, 2),
        (HirType::Pointer, DataCategory::Pointer, 8),
        (HirType::ProgramPointer, DataCategory::Pointer, 8),
        (HirType::Index, DataCategory::Index, 8),
        (
            HirType::ObjectRef {
                class_sym: Some(SymbolId::new(1)),
            },
            DataCategory::ObjectReference,
            8,
        ),
        (
            HirType::Group {
                static_byte_len: 20,
                odo_presence: DynamicOdoPresence::StaticSize,
            },
            DataCategory::Group,
            20,
        ),
    ];

    for (ty, expected_cat, expected_bytes) in cases {
        assert_eq!(ty.category(), expected_cat);
        assert_eq!(ty.static_byte_size(), expected_bytes);
    }

    for ptr_ty in [
        HirType::Pointer,
        HirType::ProgramPointer,
        HirType::Index,
        HirType::ObjectRef { class_sym: None },
    ] {
        assert_eq!(
            ptr_ty.static_byte_size_for_target(coblang_common::PointerByteWidth::Bytes4),
            4
        );
        assert_eq!(
            ptr_ty.static_byte_size_for_target(coblang_common::PointerByteWidth::Bytes8),
            8
        );
    }
    core::hint::black_box(Ok(()))
}

/// Exercises [`ExceptionCheckMask`] bit constructors, union, and flag queries.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn exception_check_mask_operations() -> Result<()> {
    let empty = ExceptionCheckMask::NONE;
    assert_eq!(empty.bits(), 0);
    let combined = ExceptionCheckMask::BOUND_SUBSCRIPT
        .union(ExceptionCheckMask::BOUND_ODO)
        .union(ExceptionCheckMask::BOUND_REF_MOD)
        .union(ExceptionCheckMask::SIZE_ERROR)
        .union(ExceptionCheckMask::BOUND_FATAL);
    assert_eq!(ExceptionCheckMask::from_bits(combined.bits()), combined);
    assert!(combined.contains(ExceptionCheckMask::BOUND_SUBSCRIPT));
    let cleared = combined.without(ExceptionCheckMask::BOUND_FATAL);
    assert!(!cleared.contains(ExceptionCheckMask::BOUND_FATAL));
    assert!(!empty.contains(ExceptionCheckMask::SIZE_ERROR));
    core::hint::black_box(Ok(()))
}

/// Verifies [`coblang_hir::HirFileRetrySpec`] ABI bitfield encoding and decoding round-trips.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn hir_file_retry_spec_abi_bits_roundtrip() -> Result<()> {
    use coblang_hir::HirFileRetrySpec;

    for spec in [
        HirFileRetrySpec::None,
        HirFileRetrySpec::Forever,
        HirFileRetrySpec::Seconds(45),
        HirFileRetrySpec::Times(12),
    ] {
        let encoded = spec.encode_abi_bits();
        assert_eq!(HirFileRetrySpec::decode_abi_bits(encoded), spec);
        assert_eq!(HirFileRetrySpec::decode_abi_bits(encoded | 0x5A), spec);
    }
    assert_eq!(
        HirFileRetrySpec::decode_abi_bits(0x3F),
        HirFileRetrySpec::None
    );
    core::hint::black_box(Ok(()))
}

/// Exercises [`coblang_hir::HirBitExpr`] span and logical `bit_len` calculations across all variants.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn hir_bit_expr_span_and_bit_len_coverage() -> Result<()> {
    use coblang_common::{ByteLength, ByteOffset, DataItemId, ExpansionId, FileId, SourceSpan};
    use coblang_hir::{HirBitBinOp, HirBitExpr, HirM20Expr, HirPlace};

    let sp = SourceSpan::new(
        FileId::new(1),
        ByteOffset::new(4),
        ByteLength::new(8),
        ExpansionId::ROOT,
    );
    let lit = HirBitExpr::Literal {
        bits: b"101".to_vec(),
        span: sp,
    };
    assert_eq!(lit.span(), sp);
    assert_eq!(lit.bit_len(), 3);

    let pl_bit = HirBitExpr::Place(Box::new(HirPlace {
        item: DataItemId::new(0),
        static_offset: ByteOffset::ZERO,
        subscripts: Vec::new(),
        refmod: None,
        effective_ty: HirType::Bit { bit_len: 72 },
        check_mask: ExceptionCheckMask::NONE,
        span: sp,
    }));
    assert_eq!(pl_bit.span(), sp);
    assert_eq!(pl_bit.bit_len(), 72);

    let pl_other = HirBitExpr::Place(Box::new(HirPlace {
        item: DataItemId::new(1),
        static_offset: ByteOffset::ZERO,
        subscripts: Vec::new(),
        refmod: None,
        effective_ty: HirType::Alphanumeric {
            byte_len: 2,
            justified: JustifiedSpec::Left,
        },
        check_mask: ExceptionCheckMask::NONE,
        span: sp,
    }));
    assert_eq!(pl_other.bit_len(), 16);

    let inv = HirBitExpr::Not {
        operand: Box::new(lit),
        span: sp,
    };
    assert_eq!(inv.span(), sp);
    assert_eq!(inv.bit_len(), 3);

    let bin = HirBitExpr::Binary {
        op: HirBitBinOp::Xor,
        lhs: Box::new(inv),
        rhs: Box::new(pl_bit),
        span: sp,
    };
    assert_eq!(bin.span(), sp);
    assert_eq!(bin.bit_len(), 72);
    assert_eq!(HirM20Expr::Bit(Box::new(bin)).span(), sp);
    core::hint::black_box(Ok(()))
}

/// Exercises [`HirType::utf8_max_chars`] and Communications Module (`comm_hir`) ABI codes.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn hir_utf8_max_chars_and_comm_hir_abi_codes() -> Result<()> {
    use coblang_hir::{
        HirCommDirection, HirCommEndpointMode, HirCommInitialMode, HirCommReceiveUnit,
        HirCommToggleAction,
    };

    let utf8_chars = HirType::Utf8Chars {
        max_chars: 10,
        byte_len: 40,
    };
    assert_eq!(utf8_chars.category(), DataCategory::Utf8);
    assert_eq!(utf8_chars.static_byte_size(), 40);
    assert_eq!(utf8_chars.utf8_max_chars(), Some(10));
    assert_eq!(HirType::Utf8 { byte_len: 12 }.utf8_max_chars(), None);

    assert_eq!(HirCommDirection::Input.to_abi_code(), 0);
    assert_eq!(HirCommDirection::Output.to_abi_code(), 1);
    assert_eq!(HirCommDirection::Io.to_abi_code(), 2);

    assert_eq!(HirCommInitialMode::default(), HirCommInitialMode::Standard);
    assert_eq!(HirCommInitialMode::Standard.to_abi_code(), 0);
    assert_eq!(HirCommInitialMode::Initial.to_abi_code(), 1);

    assert_eq!(HirCommToggleAction::Enable.to_abi_code(), 0);
    assert_eq!(HirCommToggleAction::Disable.to_abi_code(), 1);

    assert_eq!(HirCommEndpointMode::InputQueue.to_abi_code(), 0);
    assert_eq!(HirCommEndpointMode::InputTerminal.to_abi_code(), 1);
    assert_eq!(HirCommEndpointMode::IoTerminal.to_abi_code(), 2);
    assert_eq!(HirCommEndpointMode::OutputDestination.to_abi_code(), 3);

    assert_eq!(HirCommReceiveUnit::Message.to_abi_code(), 0);
    assert_eq!(HirCommReceiveUnit::Segment.to_abi_code(), 1);
    core::hint::black_box(Ok(()))
}

/// Exercises [`coblang_hir::HirCommStmt::span`] across all five Communications Module variants.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn hir_comm_stmt_spans_cover_all_variants() -> Result<()> {
    use coblang_common::{ByteLength, ByteOffset, DataItemId, ExpansionId, FileId, SourceSpan};
    use coblang_hir::{
        HirCommCd, HirCommDirection, HirCommEndpointMode, HirCommInitialMode, HirCommReceiveUnit,
        HirCommSendIndicator, HirCommStmt, HirCommToggleAction, HirPlace,
    };

    let sp = SourceSpan::new(
        FileId::new(2),
        ByteOffset::new(16),
        ByteLength::new(24),
        ExpansionId::ROOT,
    );
    let cd = HirCommCd {
        cd_item: DataItemId::new(1),
        direction: HirCommDirection::Io,
        initial: HirCommInitialMode::Initial,
        dest_occurs: 1,
        span: sp,
    };
    let place = HirPlace {
        item: DataItemId::new(1),
        static_offset: ByteOffset::ZERO,
        subscripts: Vec::new(),
        refmod: None,
        effective_ty: HirType::Alphanumeric {
            byte_len: 33,
            justified: JustifiedSpec::Left,
        },
        check_mask: ExceptionCheckMask::NONE,
        span: sp,
    };
    let stmts = [
        HirCommStmt::EnableDisable {
            action: HirCommToggleAction::Enable,
            mode: HirCommEndpointMode::InputQueue,
            cd,
            cd_place: place.clone(),
            key: None,
            span: sp,
        },
        HirCommStmt::Send {
            cd,
            cd_place: place.clone(),
            from: None,
            indicator: HirCommSendIndicator::Emi,
            advancing_lines: None,
            span: sp,
        },
        HirCommStmt::Receive {
            cd,
            cd_place: place.clone(),
            unit: HirCommReceiveUnit::Message,
            into: place.clone(),
            no_data: Vec::new(),
            with_data: Vec::new(),
            span: sp,
        },
        HirCommStmt::Purge {
            cd,
            cd_place: place.clone(),
            span: sp,
        },
        HirCommStmt::AcceptCount {
            cd,
            cd_place: place,
            span: sp,
        },
    ];
    for stmt in &stmts {
        assert_eq!(stmt.span(), sp);
    }
    core::hint::black_box(Ok(()))
}
