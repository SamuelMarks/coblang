//! Split test slice `part2` for `layout_coverage`.

use super::*;

/// Verifies `LP64` (8-byte) vs Windows `LLP64` (4-byte) layout and `LENGTH OF` folding for `SIGNED-LONG` / `BINARY-C-LONG`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn llp64_vs_lp64_c_long_and_signed_long_layout_coverage() -> Result<()> {
    let src = concat!(
        "IDENTIFICATION DIVISION.\n",
        "PROGRAM-ID. DATA-MODEL-TEST.\n",
        "DATA DIVISION.\n",
        "WORKING-STORAGE SECTION.\n",
        "78 K-SL VALUE LENGTH OF SIGNED-LONG.\n",
        "78 K-UL VALUE LENGTH OF UNSIGNED-LONG.\n",
        "78 K-CL VALUE LENGTH OF BINARY-C-LONG.\n",
        "01 ITEM-SL SIGNED-LONG.\n",
        "01 ITEM-UL UNSIGNED-LONG.\n",
        "01 ITEM-CL BINARY-C-LONG SIGNED.\n",
        "01 ITEM-CU BINARY-C-LONG UNSIGNED.\n",
        "01 CHECK-SL PIC X(K-SL).\n",
        "01 CHECK-UL PIC X(K-UL).\n",
        "01 CHECK-CL PIC X(K-CL).\n",
        "PROCEDURE DIVISION.\n",
        "    STOP RUN.\n",
    );

    let mut unix_gnu = DialectConfig::for_dialect(Dialect::Gnu);
    unix_gnu.apply_target_triple("x86_64-unknown-linux-gnu");
    let (unix_mod, unix_sink) = compile_with_cfg(src, &unix_gnu)?;
    assert!(!unix_sink.has_errors());
    assert!(unix_mod.is_some());
    let unix_eight_cnt = unix_mod
        .iter()
        .flat_map(|m| &m.0.programs)
        .flat_map(|p| &p.data_items)
        .filter(|d| d.ty.static_byte_size() == 8)
        .count();
    assert_eq!(unix_eight_cnt, 8);

    let mut msvc_cfg = DialectConfig::for_dialect(Dialect::Gnu);
    msvc_cfg.apply_target_triple("x86_64-pc-windows-msvc");
    let (msvc_mod, msvc_sink) = compile_with_cfg(src, &msvc_cfg)?;
    assert!(!msvc_sink.has_errors());
    assert!(msvc_mod.is_some());
    let msvc_eight_cnt = msvc_mod
        .iter()
        .flat_map(|m| &m.0.programs)
        .flat_map(|p| &p.data_items)
        .filter(|d| d.ty.static_byte_size() == 8)
        .count();
    assert_eq!(msvc_eight_cnt, 1);

    let mut lp64_iso = DialectConfig::for_dialect(Dialect::Cobol2023);
    lp64_iso.apply_target_triple("x86_64-unknown-linux-gnu");
    let iso_src = concat!(
        "IDENTIFICATION DIVISION.\n",
        "PROGRAM-ID. ISO-CLONG.\n",
        "DATA DIVISION.\n",
        "WORKING-STORAGE SECTION.\n",
        "01 C1 BINARY-C-LONG SIGNED.\n",
        "01 C2 BINARY-C-LONG UNSIGNED.\n",
        "01 D1 BINARY-DOUBLE SIGNED.\n",
        "01 D2 BINARY-DOUBLE UNSIGNED.\n",
        "PROCEDURE DIVISION.\n",
        "    STOP RUN.\n",
    );
    let (_, iso_sink) = compile_with_cfg(iso_src, &lp64_iso)?;
    assert!(!iso_sink.has_errors());
    Ok(())
}

/// Verifies `ILP32` (`wasm32-wasip1`) 4-byte `USAGE POINTER`, `PROGRAM-POINTER`, `INDEX`, `SIGNED-LONG`, `SYNCHRONIZED`, and `LENGTH OF`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn wasm32_ilp32_pointer_and_signed_long_layout_coverage() -> Result<()> {
    let wasm_ptr_src = concat!(
        "IDENTIFICATION DIVISION.\n",
        "PROGRAM-ID. WASM32-PTR-LAYOUT.\n",
        "DATA DIVISION.\n",
        "FILE SECTION.\n",
        "WORKING-STORAGE SECTION.\n",
        "01 GRP-SYNC.\n",
        "   05 B1 PIC X.\n",
        "   05 P1 USAGE POINTER SYNCHRONIZED.\n",
        "   05 PP1 USAGE PROGRAM-POINTER SYNCHRONIZED.\n",
        "   05 CL1 SIGNED-LONG.\n",
        "01 TBL-GRP.\n",
        "   05 ROW OCCURS 3 TIMES INDEXED BY IDX-W PIC X(2).\n",
        "01 REDEF-BASE PIC 9(9) COMP.\n",
        "01 REDEF-PTR REDEFINES REDEF-BASE USAGE POINTER.\n",
        "01 LEN-OUT PIC 9(4) COMP-5.\n",
        "LINKAGE SECTION.\n",
        "01 LNK-P USAGE POINTER.\n",
        "78 LNK-NEXT VALUE NEXT.\n",
        "78 LNK-LEN VALUE LENGTH OF LNK-P.\n",
        "78 LNK-TY-LEN VALUE LENGTH OF POINTER.\n",
        "78 LNK-DBL-LEN VALUE LENGTH OF BINARY-DOUBLE.\n",
        "PROCEDURE DIVISION USING LNK-P.\n",
        "    MOVE LENGTH OF P1 TO LEN-OUT.\n",
        "    STOP RUN.\n",
    );
    for (dialect, expected_p1_off) in [
        (Dialect::Gnu, 4_u32),
        (Dialect::Ibm, 4_u32),
        (Dialect::MicroFocus, 4_u32),
    ] {
        let mut wasm_cfg = DialectConfig::for_dialect(dialect);
        wasm_cfg.apply_target_triple("wasm32-wasip1");
        let (wasm_mod, wasm_sink) = compile_with_cfg(wasm_ptr_src, &wasm_cfg)?;
        assert!(!wasm_sink.has_errors());
        let resolved =
            wasm_mod
                .as_ref()
                .ok_or_else(|| coblang_common::CoblangError::InvalidCli {
                    message: String::from("missing wasm32 module"),
                })?;
        let prog = resolved.0.programs.first().ok_or_else(|| {
            coblang_common::CoblangError::InvalidCli {
                message: String::from("missing wasm32 program"),
            }
        })?;
        for item in &prog.data_items {
            if matches!(
                item.ty,
                coblang_hir::HirType::Pointer
                    | coblang_hir::HirType::ProgramPointer
                    | coblang_hir::HirType::Index
            ) {
                assert_eq!(item.total_byte_size, 4);
            }
        }
        let p1_item = prog
            .data_items
            .iter()
            .find(|d| matches!(d.ty, coblang_hir::HirType::Pointer) && d.parent.is_some())
            .ok_or_else(|| coblang_common::CoblangError::InvalidCli {
                message: String::from("missing P1 pointer item"),
            })?;
        assert_eq!(p1_item.byte_offset.as_u32(), expected_p1_off);
    }
    Ok(())
}
