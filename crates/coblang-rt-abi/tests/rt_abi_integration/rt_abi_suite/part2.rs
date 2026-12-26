//! Split test slice `part2` for `rt_abi_suite`.

use super::*;

/// Verifies M10 `coblang_rt_unstr_begin` and `coblang_rt_unstr_push_delim` C-ABI guards and staging.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn m10_unstring_abi_begin_and_delim_coverage() -> Result<()> {
    use coblang_rt::{
        coblang_rt_unstr_begin, coblang_rt_unstr_push_delim, coblang_rt_unstr_set_delim_spec,
    };

    let _guard = ABI_STATE_LOCK.lock();
    let np: *const u8 = core::ptr::null();

    #[expect(
        unsafe_code,
        reason = "Testing audited M10 `UNSTRING` begin/delim C-ABI entrypoints."
    )]
    // SAFETY: Non-null pointers reference stack buffers; null pointers test guard branches.
    unsafe {
        assert_eq!(coblang_rt_unstr_begin(np, 1, np, 0, 1), -1);
        assert_eq!(coblang_rt_unstr_begin(b"A".as_ptr(), 1, np, 1, 1), -1);
        assert_eq!(
            coblang_rt_unstr_begin(b"A".as_ptr(), 1, b"x".as_ptr(), 1, 1),
            -1
        );
        assert_eq!(coblang_rt_unstr_begin(b"A--B,C".as_ptr(), 6, np, 0, 1), 0);
        assert_eq!(coblang_rt_unstr_push_delim(0, np, 1, np, 0), -1);
        assert_eq!(coblang_rt_unstr_push_delim(0, b"-".as_ptr(), 1, np, 1), -1);
        assert_eq!(
            coblang_rt_unstr_push_delim(0, b"-".as_ptr(), 1, b"x".as_ptr(), 1),
            -1
        );
        assert_eq!(coblang_rt_unstr_push_delim(1, b"-".as_ptr(), 1, np, 0), 0);
        assert_eq!(coblang_rt_unstr_push_delim(0, b",".as_ptr(), 1, np, 0), 0);
        assert_eq!(coblang_rt_unstr_set_delim_spec(np, 1), -1);
    }
    core::hint::black_box(Ok(()))
}

/// Verifies M10 `coblang_rt_unstr_step`, `coblang_rt_unstr_finish`, and `coblang_rt_unstr_tally_delta` C-ABI entrypoints.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn m10_unstring_abi_step_and_finish_coverage() -> Result<()> {
    use coblang_decimal::PackedSignPolicy;
    use coblang_hir::{HirType, JustifiedSpec};
    use coblang_pic::MoveFieldDesc;
    use coblang_rt::{
        coblang_rt_unstr_begin, coblang_rt_unstr_finish, coblang_rt_unstr_push_delim,
        coblang_rt_unstr_set_delim_spec, coblang_rt_unstr_step, coblang_rt_unstr_tally_delta,
    };
    use coblang_rt_core::desc_codec::{RuntimeFieldSpec, encode_field_spec};

    let _guard = ABI_STATE_LOCK.lock();
    let np: *const u8 = core::ptr::null();
    let nmp: *mut u8 = core::ptr::null_mut();
    let a4 = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
            byte_len: 4,
            justified: JustifiedSpec::Left,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });
    let a1 = encode_field_spec(&RuntimeFieldSpec {
        desc: MoveFieldDesc::standard_gnu(HirType::Alphanumeric {
            byte_len: 1,
            justified: JustifiedSpec::Left,
        }),
        packed_sign_rule: PackedSignPolicy::Gnu,
    });

    #[expect(
        unsafe_code,
        reason = "Testing audited M10 `UNSTRING` step/finish C-ABI entrypoints."
    )]
    // SAFETY: Non-null pointers reference stack buffers; null pointers test guard branches.
    unsafe {
        let mut dst4 = *b"....";
        let mut dm = [b' '; 1];
        assert_eq!(coblang_rt_unstr_begin(b"A--B,C".as_ptr(), 6, np, 0, 1), 0);
        assert_eq!(coblang_rt_unstr_push_delim(1, b"-".as_ptr(), 1, np, 0), 0);
        assert_eq!(coblang_rt_unstr_push_delim(0, b",".as_ptr(), 1, np, 0), 0);
        assert_eq!(coblang_rt_unstr_set_delim_spec(b"x".as_ptr(), 1), 0);
        assert_eq!(
            coblang_rt_unstr_step(
                dst4.as_mut_ptr(),
                4,
                a4.as_ptr(),
                a4.len(),
                dm.as_mut_ptr(),
                1
            ),
            -2
        );
        assert_eq!(coblang_rt_unstr_set_delim_spec(a1.as_ptr(), a1.len()), 0);
        assert_eq!(
            coblang_rt_unstr_step(nmp, 4, a4.as_ptr(), a4.len(), nmp, 0),
            -2
        );
        assert_eq!(
            coblang_rt_unstr_step(dst4.as_mut_ptr(), 4, np, 4, nmp, 0),
            -2
        );
        assert_eq!(
            coblang_rt_unstr_step(dst4.as_mut_ptr(), 4, b"x".as_ptr(), 1, nmp, 0),
            -2
        );
        assert_eq!(
            coblang_rt_unstr_step(dst4.as_mut_ptr(), 4, a4.as_ptr(), a4.len(), nmp, 1),
            -2
        );
        assert_eq!(
            coblang_rt_unstr_step(
                dst4.as_mut_ptr(),
                4,
                a4.as_ptr(),
                a4.len(),
                dm.as_mut_ptr(),
                1
            ),
            1
        );
        assert_eq!(coblang_rt_unstr_finish(), 1);
        assert_eq!(coblang_rt_unstr_tally_delta(), 1);

        assert_eq!(coblang_rt_unstr_begin(b"Z".as_ptr(), 1, np, 0, 1), 0);
        assert_eq!(
            coblang_rt_unstr_step(dst4.as_mut_ptr(), 4, a4.as_ptr(), a4.len(), nmp, 0),
            1
        );
        assert_eq!(
            coblang_rt_unstr_step(
                dst4.as_mut_ptr(),
                4,
                a4.as_ptr(),
                a4.len(),
                dm.as_mut_ptr(),
                0
            ),
            -1
        );
        assert_eq!(coblang_rt_unstr_finish(), 0);
    }
    core::hint::black_box(Ok(()))
}

/// Verifies M10 `coblang_rt_insp_*` C-ABI entrypoints across valid, null-pointer, and malformed-spec paths.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn m10_inspect_abi_coverage() -> Result<()> {
    use coblang_rt::{
        coblang_rt_insp_begin, coblang_rt_insp_clear_win, coblang_rt_insp_convert,
        coblang_rt_insp_exec, coblang_rt_insp_get_delta, coblang_rt_insp_push_replace,
        coblang_rt_insp_push_tally, coblang_rt_insp_set_op, coblang_rt_insp_set_win,
    };

    let _guard = ABI_STATE_LOCK.lock();
    let np: *const u8 = core::ptr::null();
    let nmp: *mut u8 = core::ptr::null_mut();

    #[expect(
        unsafe_code,
        reason = "Testing audited M10 `INSPECT` C-ABI entrypoints."
    )]
    // SAFETY: Non-null pointers reference stack buffers; null pointers test guard branches.
    unsafe {
        coblang_rt_insp_begin(1);
        coblang_rt_insp_clear_win();
        assert_eq!(coblang_rt_insp_set_win(0, 0, np, 1, np, 0), -1);
        assert_eq!(coblang_rt_insp_set_win(0, 0, b"A".as_ptr(), 1, np, 1), -1);
        assert_eq!(
            coblang_rt_insp_set_win(0, 0, b"A".as_ptr(), 1, b"x".as_ptr(), 1),
            -1
        );
        assert_eq!(coblang_rt_insp_set_win(0, 0, b"A".as_ptr(), 1, np, 0), 0);
        assert_eq!(coblang_rt_insp_set_win(1, 0, b"Z".as_ptr(), 1, np, 0), 0);

        assert_eq!(coblang_rt_insp_set_op(0, 0, np, 1, np, 0), -1);
        assert_eq!(coblang_rt_insp_set_op(0, 0, b"B".as_ptr(), 1, np, 1), -1);
        assert_eq!(
            coblang_rt_insp_set_op(0, 0, b"B".as_ptr(), 1, b"x".as_ptr(), 1),
            -1
        );
        assert_eq!(coblang_rt_insp_set_op(0, 0, b"B".as_ptr(), 1, np, 0), 0);
        assert_eq!(coblang_rt_insp_set_op(1, 1, b"-".as_ptr(), 1, np, 0), 0);

        coblang_rt_insp_push_tally(0, 1);
        coblang_rt_insp_push_replace(1);
        let mut t = *b"ABBZ";
        assert_eq!(coblang_rt_insp_exec(nmp, 4, np, 0), -1);
        assert_eq!(coblang_rt_insp_exec(t.as_mut_ptr(), 4, np, 1), -1);
        assert_eq!(
            coblang_rt_insp_exec(t.as_mut_ptr(), 4, b"x".as_ptr(), 1),
            -1
        );
        assert_eq!(coblang_rt_insp_exec(t.as_mut_ptr(), 4, np, 0), 0);
        assert_eq!((&t, coblang_rt_insp_get_delta(0)), (b"A--Z", 2));

        assert_eq!(coblang_rt_insp_set_op(0, 0, b"-".as_ptr(), 1, np, 0), 0);
        assert_eq!(coblang_rt_insp_set_op(1, 0, b"+".as_ptr(), 1, np, 0), 0);
        assert_eq!(coblang_rt_insp_convert(nmp, 4, np, 0), -1);
        assert_eq!(coblang_rt_insp_convert(t.as_mut_ptr(), 4, np, 1), -1);
        assert_eq!(
            coblang_rt_insp_convert(t.as_mut_ptr(), 4, b"x".as_ptr(), 1),
            -1
        );
        assert_eq!(coblang_rt_insp_convert(t.as_mut_ptr(), 4, np, 0), 0);
        assert_eq!(&t, b"A++Z");
    }
    core::hint::black_box(Ok(()))
}

/// Verifies all M11 heap, pattern-fill, `BASED` check, `ENTRY` lookup, and `EXTERNAL` segment C-ABI entrypoints.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn m11_heap_based_entry_and_external_abi_coverage() -> Result<()> {
    use coblang_rt::{
        cob_free, cob_malloc, coblang_rt_alloc, coblang_rt_alloc_fill_pattern,
        coblang_rt_check_based, coblang_rt_free, coblang_rt_resolve_entry,
        coblang_rt_resolve_external,
    };

    let _guard = ABI_STATE_LOCK.lock();
    let np = core::ptr::null::<u8>();
    let huge = (1_i64 << 40) + 1;

    #[expect(
        unsafe_code,
        reason = "Testing audited M11 C-ABI entrypoints across valid, null, and boundary inputs."
    )]
    // SAFETY: Non-null pointers come from `coblang_rt_alloc`/`cob_malloc` or stack slices; null pointers test boundary guards.
    unsafe {
        cob_tidy();
        assert!(coblang_rt_alloc(0, 0).is_null());
        assert!(coblang_rt_alloc(huge, 0).is_null());
        let p1 = coblang_rt_alloc(20, i32::from(b'A'));
        assert!(!p1.is_null());
        assert_eq!(core::slice::from_raw_parts(p1, 20), &[b'A'; 20]);
        assert_eq!(coblang_rt_free(core::ptr::null_mut()), 0);
        let mut stack_byte = 0_u8;
        assert_eq!(coblang_rt_free(&raw mut stack_byte), 1);
        assert_eq!(coblang_rt_free(p1), 0);

        assert!(coblang_rt_alloc_fill_pattern(8, np, 2, 0).is_null());
        assert!(coblang_rt_alloc_fill_pattern(huge, b"XY".as_ptr(), 2, 0).is_null());
        let p_empty = coblang_rt_alloc_fill_pattern(4, np, 0, i32::from(b'.'));
        assert_eq!(core::slice::from_raw_parts(p_empty, 4), b"....");
        let p_pad = coblang_rt_alloc_fill_pattern(6, b"AB".as_ptr(), 2, i32::from(b' '));
        assert_eq!(core::slice::from_raw_parts(p_pad, 6), b"AB    ");
        let p_cyc = coblang_rt_alloc_fill_pattern(5, b"XY".as_ptr(), 2, -1);
        assert_eq!(core::slice::from_raw_parts(p_cyc, 5), b"XYXYX");

        let cm = cob_malloc(24);
        assert!(!cm.is_null());
        cob_free(cm);

        let non_null_probe = &raw const stack_byte;
        assert_eq!(
            coblang_rt_check_based(non_null_probe, np, 0, np, 0, np, 0),
            0
        );
        assert_eq!(coblang_rt_check_based(np, np, 1, np, 0, np, 0), -1);
        assert_eq!(
            coblang_rt_check_based(np, b"x:1".as_ptr(), 3, np, 1, np, 0),
            -1
        );
        assert_eq!(
            coblang_rt_check_based(np, b"x:1".as_ptr(), 3, b"R".as_ptr(), 1, np, 1),
            -1
        );
        // Note: `p_empty`, `p_pad`, and `p_cyc` are still live here, so `cob_tidy()` inside `check_based`
        // also exercises `free_all_tracked_heap_blocks` with live heap blocks!
        assert_eq!(
            coblang_rt_check_based(
                np,
                b"t.cob:9".as_ptr(),
                7,
                b"REC".as_ptr(),
                3,
                b"FLD".as_ptr(),
                3
            ),
            1
        );

        assert!(coblang_rt_resolve_entry(np, 1).is_null());
        assert!(coblang_rt_resolve_entry(b"no_such_entry_xyz".as_ptr(), 17).is_null());
        let host_proc_sym: &[u8] = if cfg!(windows) {
            b"GetCurrentProcessId"
        } else {
            b"getpid"
        };
        assert!(!coblang_rt_resolve_entry(host_proc_sym.as_ptr(), host_proc_sym.len()).is_null());

        assert!(coblang_rt_resolve_external(np, 1, 8, np, 0).is_null());
        assert!(coblang_rt_resolve_external(b"E1".as_ptr(), 2, 8, np, 1).is_null());
        assert!(coblang_rt_resolve_external(b"E1".as_ptr(), 2, huge, np, 0).is_null());
        let ext1 = coblang_rt_resolve_external(b"EXT_SEG".as_ptr(), 7, 6, b"HI".as_ptr(), 2);
        assert!(!ext1.is_null());
        assert_eq!(core::slice::from_raw_parts(ext1, 6), b"HI\0\0\0\0");
        let ext2 = coblang_rt_resolve_external(b"EXT_SEG".as_ptr(), 7, 6, b"ZZ".as_ptr(), 2);
        assert_eq!(ext1, ext2);
        cob_tidy();
    }
    core::hint::black_box(Ok(()))
}

/// Verifies Windows `FILETIME` conversion, `st_mode` synthesis, `VirtualQuery` `MBI` readability predicates,
/// zero-filled `coblang_rt_alloc` fast path, and `libcob.h` C17/C++20 `-Wall -Wextra -Werror` cleanliness.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn windows_ucrt_mbi_helpers_and_libcob_header_conformance() -> Result<()> {
    use coblang_rt::{
        coblang_rt_alloc, coblang_rt_free, is_win32_mbi_readable, synthesize_windows_stat_mode,
        windows_filetime_to_unix_secs,
    };

    assert_eq!(windows_filetime_to_unix_secs(0), 0);
    assert_eq!(windows_filetime_to_unix_secs(116_444_735_999_999_999), 0);
    assert_eq!(windows_filetime_to_unix_secs(116_444_736_000_000_000), 0);
    assert_eq!(windows_filetime_to_unix_secs(116_444_736_050_000_000), 5);

    assert_eq!(synthesize_windows_stat_mode(0, true), 0o040_755);
    assert_eq!(synthesize_windows_stat_mode(1, true), 0o040_555);
    assert_eq!(synthesize_windows_stat_mode(0, false), 0o100_644);
    assert_eq!(synthesize_windows_stat_mode(1, false), 0o100_444);

    assert!(!is_win32_mbi_readable(0x2000, 0x04));
    assert!(!is_win32_mbi_readable(0x1000, 0x01));
    assert!(!is_win32_mbi_readable(0x1000, 0x104));
    assert!(!is_win32_mbi_readable(0x1000, 0x10));
    assert!(is_win32_mbi_readable(0x1000, 0x02));
    assert!(is_win32_mbi_readable(0x1000, 0x04));

    let probe_val = 0x1234_5678_u64;
    assert!(coblang_rt::m13_abi::is_readable_memory_range(
        (&raw const probe_val).addr(),
        size_of::<u64>()
    ));
    assert!(!coblang_rt::m13_abi::is_readable_memory_range(0x1000, 16));
    assert!(!coblang_rt::m13_abi::is_readable_memory_range(
        usize::MAX,
        2
    ));
    assert!(!coblang_rt::m13_abi::is_readable_memory_range(
        usize::MAX - 4096,
        16
    ));

    let _guard = ABI_STATE_LOCK.lock();
    #[expect(
        unsafe_code,
        reason = "Verifies zero-filled `coblang_rt_alloc` fast path returns zeroed 16B-aligned storage."
    )]
    // SAFETY: `zptr` is checked non-null, read over its exact 64-byte allocation, and freed once.
    unsafe {
        let zptr = coblang_rt_alloc(64, 0);
        assert!(!zptr.is_null());
        assert_eq!((zptr as usize) % 16, 0);
        assert_eq!(core::slice::from_raw_parts(zptr, 64), &[0_u8; 64]);
        assert_eq!(coblang_rt_free(zptr), 0);
    }

    let inc_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("include");
    verify_libcob_header_syntax_cleanliness(&inc_dir);

    #[cfg(windows)]
    {
        let wide_u = 123_456_789_012_345_678_901_234_567_890_u128;
        assert_eq!(coblang_rt::__udivti3(wide_u, 1_000_000), wide_u / 1_000_000);
        assert_eq!(coblang_rt::__umodti3(wide_u, 1_000_000), wide_u % 1_000_000);
        let wide_s = -123_456_789_012_345_678_901_234_567_890_i128;
        assert_eq!(coblang_rt::__divti3(wide_s, 1_000_000), wide_s / 1_000_000);
        assert_eq!(coblang_rt::__modti3(wide_s, 1_000_000), wide_s % 1_000_000);
    }
    core::hint::black_box(Ok(()))
}
