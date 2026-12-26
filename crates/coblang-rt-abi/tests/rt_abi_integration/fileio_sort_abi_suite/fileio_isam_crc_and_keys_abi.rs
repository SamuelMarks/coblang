//! Split test slice `fileio_isam_crc_and_keys_abi` for `fileio_sort_abi_suite`.

use super::*;

/// Exercises `SEQUENTIAL` `LINAGE`, `ADVANCING`, `CLOSE` reel/no-rewind dispositions, and `DECLARATIVES`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn sequential_linage_and_declaratives_abi() -> Result<()> {
    let (dir, _guard) = fresh_dir("seq-lin")?;
    let p_seq = dir.join("seq.dat");
    let mut spec = base_spec(
        1,
        1,
        HirFileOrganization::Sequential,
        p_seq.to_str().unwrap_or("seq.dat"),
    );
    spec.print_mode = HirPrintAdvancingMode::LineAdvancing;
    let sb = encode_file_connector_spec(&spec);
    let mut st = *b"00";

    assert_eq!(coblang_rt_decl_enter(1, 10), 1);
    assert_eq!(coblang_rt_decl_enter(1, 10), 0);
    assert_eq!(coblang_rt_decl_leave(1, 10), 0);
    assert_eq!(coblang_rt_decl_enter(1, 10), 1);
    assert_eq!(coblang_rt_decl_leave(1, 10), 0);

    // SAFETY: All slice/buffer pointers and lengths passed to `coblang_rt_file_*` are valid in-bounds locals.
    unsafe {
        let rc_miss = coblang_rt_file_open(
            sb.as_ptr(),
            sb.len(),
            ptr::null(),
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            DECL_MASK_INPUT,
        );
        assert_eq!(rc_miss, POST_IO_INVOKE_DECL_INPUT);
        assert_eq!(&st, b"35");

        let rc_open = coblang_rt_file_open(
            sb.as_ptr(),
            sb.len(),
            ptr::null(),
            0,
            1,
            0,
            4,
            3,
            1,
            1,
            st.as_mut_ptr(),
            DECL_MASK_FILE,
        );
        assert_eq!(rc_open, POST_IO_CONTINUE);
        assert_eq!(&st, b"00");
        assert_eq!(coblang_rt_file_last_linage_counter(), 1);

        let rc_dup = coblang_rt_file_open(
            sb.as_ptr(),
            sb.len(),
            ptr::null(),
            0,
            1,
            0,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            DECL_MASK_OUTPUT,
        );
        assert_eq!(rc_dup, POST_IO_INVOKE_DECL_OUTPUT);
        assert_eq!(&st, b"41");
    }
    exercise_seq_linage_writes_and_close(&sb);
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Exercises raw binary `SEQUENTIAL` `READ`, `REWRITE`, `DELETE` (`"49"`), `CLOSE WITH LOCK`, and `DELETE FILE` (`"38"`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn sequential_binary_rewrite_and_close_with_lock_abi() -> Result<()> {
    let (dir, _guard) = fresh_dir("seq-bin")?;
    let p_bin = dir.join("bin.dat");
    let bin_spec = base_spec(
        1,
        2,
        HirFileOrganization::Sequential,
        p_bin.to_str().unwrap_or("bin.dat"),
    );
    let bsb = encode_file_connector_spec(&bin_spec);
    let mut st = *b"00";

    // SAFETY: All slice/buffer pointers and lengths passed to `coblang_rt_file_*` are valid in-bounds locals.
    unsafe {
        let _ignored = coblang_rt_file_open(
            bsb.as_ptr(),
            bsb.len(),
            ptr::null(),
            0,
            1,
            1,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(&st, b"07");
        let _ignored = coblang_rt_file_write(
            bsb.as_ptr(),
            bsb.len(),
            b"ABCDEFGH".as_ptr(),
            8,
            0,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_close(bsb.as_ptr(), bsb.len(), 0, st.as_mut_ptr(), 0);
        let _ignored = coblang_rt_file_open(
            bsb.as_ptr(),
            bsb.len(),
            ptr::null(),
            0,
            2,
            0,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
    }
    exercise_seq_binary_io_and_lock(&bsb);
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Exercises `LINE SEQUENTIAL` `< cmd` input and `> cmd` output shell pipes.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn line_sequential_pipes_abi() -> Result<()> {
    let (dir, _guard) = fresh_dir("lspipe")?;
    let pipe_target = dir.join("piped_out.txt");
    let mut ls_spec = base_spec(2, 1, HirFileOrganization::LineSequential, "");
    ls_spec.assign = WireAssignKind::DynamicBuffer;
    ls_spec.record_format = HirRecordFormat::Varying;
    ls_spec.min_record_bytes = 1;
    ls_spec.max_record_bytes = 32;
    let lsb = encode_file_connector_spec(&ls_spec);
    let mut st = *b"00";
    #[cfg(windows)]
    let out_cmd = format!(r#"> findstr "^" > "{}""#, pipe_target.display());
    #[cfg(not(windows))]
    let out_cmd = format!("> cat > '{}'", pipe_target.display());

    // SAFETY: All slice/buffer pointers and lengths passed to `coblang_rt_file_*` are valid in-bounds locals.
    unsafe {
        let rc = coblang_rt_file_open(
            lsb.as_ptr(),
            lsb.len(),
            out_cmd.as_ptr(),
            out_cmd.len(),
            1,
            0,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(rc, POST_IO_CONTINUE);
        let _ignored = coblang_rt_file_write(
            lsb.as_ptr(),
            lsb.len(),
            b"HELLO PIPE   ".as_ptr(),
            13,
            0,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_close(lsb.as_ptr(), lsb.len(), 0, st.as_mut_ptr(), 0);
    }
    assert_eq!(fs::read_to_string(&pipe_target)?.trim(), "HELLO PIPE");

    #[cfg(windows)]
    let in_cmd = String::from("< echo FROM_PIPE");
    #[cfg(not(windows))]
    let in_cmd = String::from(
        "< printf 'FROM_PIPE
'",
    );
    // SAFETY: All slice/buffer pointers and lengths passed to `coblang_rt_file_*` are valid in-bounds locals.
    unsafe {
        let rc = coblang_rt_file_open(
            lsb.as_ptr(),
            lsb.len(),
            in_cmd.as_ptr(),
            in_cmd.len(),
            0,
            0,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(rc, POST_IO_CONTINUE);
        let mut buf = [b'?'; 16];
        let _ignored = coblang_rt_file_read(
            lsb.as_ptr(),
            lsb.len(),
            buf.as_mut_ptr(),
            16,
            0,
            0,
            ptr::null(),
            0,
            0,
            0,
            INLINE_FLAG_HAS_ON,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(&buf, b"FROM_PIPE       ");
        let _ignored = coblang_rt_file_close(lsb.as_ptr(), lsb.len(), 0, st.as_mut_ptr(), 0);
    }
    verify_dead_bidi_pipe_ignores_sigpipe(&lsb);
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Exercises `RELATIVE` dynamic I/O, digit-capacity overflow (`"24"`), `START FIRST`/`LAST`, `READ PREVIOUS`, and `UNLOCK`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn relative_dynamic_and_overflow_abi() -> Result<()> {
    let (dir, _guard) = fresh_dir("rel")?;
    let p_rel = dir.join("rel.dat");
    let mut rel_spec = base_spec(
        2,
        2,
        HirFileOrganization::Relative,
        p_rel.to_str().unwrap_or("rel.dat"),
    );
    rel_spec.access_mode = HirFileAccessMode::Dynamic;
    rel_spec.relative_key_digits = 1;
    let rsb = encode_file_connector_spec(&rel_spec);
    let mut st = *b"00";

    // SAFETY: All slice/buffer pointers and lengths passed to `coblang_rt_file_*` are valid in-bounds locals.
    unsafe {
        let _ignored = coblang_rt_file_open(
            rsb.as_ptr(),
            rsb.len(),
            ptr::null(),
            0,
            1,
            0,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_write(
            rsb.as_ptr(),
            rsb.len(),
            b"SLOT0002".as_ptr(),
            8,
            0,
            0,
            2,
            2,
            INLINE_FLAG_HAS_ON,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(&st, b"00");
        let _ignored = coblang_rt_file_write(
            rsb.as_ptr(),
            rsb.len(),
            b"SLOT0005".as_ptr(),
            8,
            0,
            0,
            5,
            2,
            INLINE_FLAG_HAS_ON,
            st.as_mut_ptr(),
            0,
        );
        let ovf = coblang_rt_file_write(
            rsb.as_ptr(),
            rsb.len(),
            b"SLOT0010".as_ptr(),
            8,
            0,
            0,
            10,
            2,
            INLINE_FLAG_HAS_ON,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(ovf, POST_IO_FIRE_INVALID_KEY);
        assert_eq!(&st, b"24");
        let _ignored = coblang_rt_file_close(rsb.as_ptr(), rsb.len(), 0, st.as_mut_ptr(), 0);
    }
    exercise_relative_dynamic_io_ops(&rsb);
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Exercises `INDEXED` ISAM `SUPPRESS WHEN ALL '*'`, `START FIRST`/`LAST`, `REWRITE`, and `DELETE`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn isam_suppress_when_and_dynamic_ops_abi() -> Result<()> {
    let (dir, _guard) = fresh_dir("isam")?;
    let p_idx = dir.join("cust.idx");
    let mut idx_spec = base_spec(
        3,
        1,
        HirFileOrganization::Indexed,
        p_idx.to_str().unwrap_or("cust.idx"),
    );
    idx_spec.access_mode = HirFileAccessMode::Dynamic;
    idx_spec.primary_key_segments = vec![HirKeySegment {
        offset: 0,
        length: 4,
    }];
    idx_spec.alternate_keys = vec![WireAltKey {
        segments: vec![HirKeySegment {
            offset: 4,
            length: 4,
        }],
        duplicates: HirDuplicateKeyPolicy::Unique,
        suppression: Some(HirAltKeySuppression::WhenAllByte(b'*')),
    }];
    let isb = encode_file_connector_spec(&idx_spec);
    let mut st = *b"00";

    // SAFETY: All slice/buffer pointers and lengths passed to `coblang_rt_file_*` are valid in-bounds locals.
    unsafe {
        let _ignored = coblang_rt_file_open(
            isb.as_ptr(),
            isb.len(),
            ptr::null(),
            0,
            1,
            0,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        for rec in [b"0001****", b"0002****", b"0003AAAA"] {
            let _ignored = coblang_rt_file_write(
                isb.as_ptr(),
                isb.len(),
                rec.as_ptr(),
                8,
                0,
                0,
                0,
                2,
                INLINE_FLAG_HAS_ON,
                st.as_mut_ptr(),
                0,
            );
            assert_eq!(&st, b"00");
        }
        let dup_rc = coblang_rt_file_write(
            isb.as_ptr(),
            isb.len(),
            b"0004AAAA".as_ptr(),
            8,
            0,
            0,
            0,
            2,
            INLINE_FLAG_HAS_ON,
            st.as_mut_ptr(),
            0,
        );
        assert_eq!(dup_rc, POST_IO_FIRE_INVALID_KEY);
        assert_eq!(&st, b"22");
        let _ignored = coblang_rt_file_close(isb.as_ptr(), isb.len(), 0, st.as_mut_ptr(), 0);
    }
    exercise_isam_dynamic_io_ops(&isb);
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Exercises simulated ISAM B+Tree page CRC32 corruption (`"30"`), fatal abort, and physical `DELETE FILE`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn isam_corrupted_page_crc32_and_physical_delete_abi() -> Result<()> {
    let (dir, _guard) = fresh_dir("isam-crc")?;
    let p_idx = dir.join("corrupt.idx");
    let mut idx_spec = base_spec(
        3,
        2,
        HirFileOrganization::Indexed,
        p_idx.to_str().unwrap_or("corrupt.idx"),
    );
    idx_spec.primary_key_segments = vec![HirKeySegment {
        offset: 0,
        length: 4,
    }];
    let isb = encode_file_connector_spec(&idx_spec);
    let mut st = *b"00";

    // SAFETY: All slice/buffer pointers and lengths passed to `coblang_rt_file_*` are valid in-bounds locals.
    unsafe {
        let _ignored = coblang_rt_file_open(
            isb.as_ptr(),
            isb.len(),
            ptr::null(),
            0,
            1,
            0,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_write(
            isb.as_ptr(),
            isb.len(),
            b"0001DATA".as_ptr(),
            8,
            0,
            0,
            0,
            0,
            0,
            st.as_mut_ptr(),
            0,
        );
        let _ignored = coblang_rt_file_close(isb.as_ptr(), isb.len(), 0, st.as_mut_ptr(), 0);
    }
    let mut raw_pages = fs::read(&p_idx)?;
    if let Some(byte_slot) = raw_pages.get_mut(24) {
        *byte_slot ^= 0xFF;
    }
    fs::write(&p_idx, &raw_pages)?;
    verify_corrupted_isam_and_physical_delete(&isb);
    close_all_open_connectors();
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Exercises `SORT` (with `DUPLICATES IN ORDER`) and `MERGE` (with custom reverse collation) C-ABI.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn sort_and_merge_execution_abi() -> Result<()> {
    let _guard = lock_abi_test();
    let d4 = DigitCount::try_new(4)?;
    let keys = vec![
        make_sort_key(
            0,
            4,
            HirSortDirection::Ascending,
            HirType::ZonedDecimal {
                digits: d4,
                scale: ScaleFactor::ZERO,
                sign: NumericSignSpec::Unsigned,
                blank_zero: BlankZeroSpec::RetainZero,
            },
            OverpunchDialect::AsciiGnu,
        ),
        make_sort_key(
            4,
            4,
            HirSortDirection::Descending,
            HirType::Alphanumeric {
                byte_len: 4,
                justified: JustifiedSpec::Left,
            },
            OverpunchDialect::AsciiGnu,
        ),
    ];
    let plan = encode_table_sort_plan(&DecodedTableSortPlan {
        stride: 8,
        collating_ranks: None,
        keys,
    });

    // SAFETY: All slice/buffer pointers and lengths passed to `coblang_rt_sort_*` are valid in-bounds locals.
    unsafe {
        assert_eq!(
            coblang_rt_sort_begin(
                plan.as_ptr(),
                plan.len(),
                6,
                8,
                SORT_FLAG_DUPLICATES_IN_ORDER
            ),
            0
        );
        assert_eq!(coblang_rt_sort_release(b"0020BB".as_ptr(), 6, 0), 0);
        assert_eq!(
            coblang_rt_sort_release(b"0010AAAA_EXTRA".as_ptr(), 14, 0),
            0
        );
        assert_eq!(coblang_rt_sort_release(b"0020ZZZZ".as_ptr(), 8, 0), 0);
        assert_eq!(coblang_rt_sort_finish_input(0), 0);

        let mut out = [0_u8; 8];
        assert_eq!(coblang_rt_sort_return(out.as_mut_ptr(), 8, 32, 0), 8);
        assert_eq!(&out, b"0010AAAA");
        assert_eq!(coblang_rt_sort_return(out.as_mut_ptr(), 8, 32, 0), 8);
        assert_eq!(&out, b"0020ZZZZ");
        assert_eq!(coblang_rt_sort_return(out.as_mut_ptr(), 8, 32, 0), 6);
        assert_eq!(&out, b"0020BB  ");
        assert_eq!(
            coblang_rt_sort_return(out.as_mut_ptr(), 8, 32, 0),
            SORT_RETURN_AT_END
        );
        assert_eq!(coblang_rt_sort_end(), 0);

        let mut rev_ranks = [0_u8; 256];
        for (i, slot) in rev_ranks.iter_mut().enumerate() {
            *slot = u8::try_from(255 - i).unwrap_or(0);
        }
        let merge_plan = encode_table_sort_plan(&DecodedTableSortPlan {
            stride: 4,
            collating_ranks: Some(rev_ranks),
            keys: Vec::new(),
        });
        assert_eq!(
            coblang_rt_sort_begin(
                merge_plan.as_ptr(),
                merge_plan.len(),
                4,
                4,
                SORT_FLAG_IS_MERGE
            ),
            0
        );
        assert_eq!(coblang_rt_sort_begin_merge_stream(), 0);
        assert_eq!(coblang_rt_sort_release(b"ZZZZ".as_ptr(), 4, 0), 0);
        assert_eq!(coblang_rt_sort_release(b"BBBB".as_ptr(), 4, 0), 0);
        assert_eq!(coblang_rt_sort_begin_merge_stream(), 0);
        assert_eq!(coblang_rt_sort_release(b"MMMM".as_ptr(), 4, 0), 0);
        assert_eq!(coblang_rt_sort_finish_input(0), 0);

        let mut m4 = [0_u8; 4];
        assert_eq!(coblang_rt_sort_return(m4.as_mut_ptr(), 4, 32, 0), 4);
        assert_eq!(&m4, b"ZZZZ");
        assert_eq!(coblang_rt_sort_return(m4.as_mut_ptr(), 4, 32, 0), 4);
        assert_eq!(&m4, b"MMMM");
        assert_eq!(coblang_rt_sort_return(m4.as_mut_ptr(), 4, 32, 0), 4);
        assert_eq!(&m4, b"BBBB");
        assert_eq!(coblang_rt_sort_end(), 0);
    }
    Ok(())
}

/// Exercises all `SortKeyType` numeric/float/national arms, `SORT-RETURN = 16` early abort, and session teardown.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn sort_all_key_types_and_abort_abi() -> Result<()> {
    let _guard = lock_abi_test();
    let d4 = DigitCount::try_new(4)?;
    let d5 = DigitCount::try_new(5)?;
    let rich_plan = build_rich_sort_plan_bytes(d4, d5);

    // SAFETY: All slice/buffer pointers and lengths passed to `coblang_rt_sort_*` are valid in-bounds locals.
    unsafe {
        let mut m4 = [0_u8; 4];
        assert_eq!(
            coblang_rt_sort_begin(rich_plan.as_ptr(), rich_plan.len(), 72, 72, 0),
            0
        );
        assert_eq!(coblang_rt_sort_release(b"X".as_ptr(), 1, 16), 16);
        assert_eq!(coblang_rt_sort_finish_input(16), 16);
        assert_eq!(
            coblang_rt_sort_return(m4.as_mut_ptr(), 4, 32, 16),
            SORT_RETURN_ABORTED
        );
        assert_eq!(coblang_rt_sort_end(), 16);

        assert_eq!(coblang_rt_sort_begin(b"bad".as_ptr(), 3, 4, 4, 0), 16);
        assert_eq!(coblang_rt_sort_begin_merge_stream(), 16);
        assert_eq!(coblang_rt_sort_release(b"X".as_ptr(), 1, 0), 16);
        assert_eq!(coblang_rt_sort_finish_input(0), 16);
        assert_eq!(
            coblang_rt_sort_return(ptr::null_mut(), 4, 32, 0),
            SORT_RETURN_ABORTED
        );
        assert_eq!(
            coblang_rt_sort_return(m4.as_mut_ptr(), 4, 32, 0),
            SORT_RETURN_ABORTED
        );
        assert_eq!(coblang_rt_sort_end(), 16);

        let _ignored = coblang_rt_sort_begin(rich_plan.as_ptr(), rich_plan.len(), 72, 72, 0);
        reset_all_sort_sessions();
        cob_tidy();
    }
    Ok(())
}

/// Covers remaining `sort_abi` state-machine errors, null pointers, short-record padding, and sign/width variants.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
#[expect(unsafe_code, reason = "Direct C-ABI test harness calls.")]
fn sort_abi_edge_cases_and_all_sign_modes() -> Result<()> {
    let _guard = lock_abi_test();
    let d4 = DigitCount::try_new(4)?;
    let mut keys = build_zoned_packed_edge_keys(d4);
    append_binary_float_edge_keys(&mut keys, d4);
    let plan = encode_table_sort_plan(&DecodedTableSortPlan {
        stride: 72,
        collating_ranks: None,
        keys,
    });
    let oob_plan = encode_table_sort_plan(&DecodedTableSortPlan {
        stride: 8,
        collating_ranks: None,
        keys: vec![make_sort_key(
            0,
            0,
            HirSortDirection::Ascending,
            HirType::Index,
            OverpunchDialect::AsciiGnu,
        )],
    });

    // SAFETY: Intentional null-pointer and state-transition checks on audited C-ABI entrypoints.
    unsafe {
        assert_eq!(coblang_rt_sort_begin(ptr::null(), 4, 8, 8, 0), 16);
        assert_eq!(
            coblang_rt_sort_begin(plan.as_ptr(), plan.len(), 8, usize::MAX, 0),
            16
        );
        assert_eq!(
            coblang_rt_sort_begin(oob_plan.as_ptr(), oob_plan.len(), 8, 8, 0),
            16
        );

        assert_eq!(
            coblang_rt_sort_begin(plan.as_ptr(), plan.len(), 72, 72, 0),
            0
        );
        assert_eq!(coblang_rt_sort_release(ptr::null(), 4, 0), 16);
        assert_eq!(coblang_rt_sort_release(b"AB".as_ptr(), 2, 0), 0);
        let mut buf = [0_u8; 4];
        assert_eq!(
            coblang_rt_sort_return(buf.as_mut_ptr(), 4, 32, 0),
            SORT_RETURN_ABORTED
        );
        assert_eq!(coblang_rt_sort_begin_merge_stream(), 16);
        let _ignored = coblang_rt_sort_end();

        assert_eq!(
            coblang_rt_sort_begin(plan.as_ptr(), plan.len(), 72, 72, 0),
            0
        );
        assert_eq!(coblang_rt_sort_release(b"CD".as_ptr(), 2, 0), 0);
        assert_eq!(coblang_rt_sort_finish_input(0), 0);
        assert_eq!(coblang_rt_sort_return(ptr::null_mut(), 0, 32, 0), 72);
        assert_eq!(coblang_rt_sort_finish_input(0), 16);
        assert_eq!(coblang_rt_sort_release(b"EF".as_ptr(), 2, 0), 16);
        let _ignored = coblang_rt_sort_end();

        assert_eq!(
            coblang_rt_sort_begin(plan.as_ptr(), plan.len(), 72, 72, SORT_FLAG_IS_MERGE),
            0
        );
        assert_eq!(coblang_rt_sort_release(b"GH".as_ptr(), 2, 0), 16);
        let _ignored = coblang_rt_sort_end();
    }
    Ok(())
}
