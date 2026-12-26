//! Shared test helper functions `helpers_ext_3` for `track_10f_fileio_abi_suite`.

use super::*;

/// Exercises `EXTFH` boundary guards, `GetInfo` (`0x0006`), `DeleteFile`, and full `FCD3` ISAM lifecycle.
///
/// # Arguments
///
/// * `dir` - Temporary directory.
///
/// # Errors
///
/// Returns `CoblangError` if `exercise_extfh_isam_kdb_open_and_query` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_extfh_guards_and_isam(dir: &Path) -> Result<()> {
    let op_open_out = ExtfhOp::Open(OpenMode::Output).encode();
    let mut bad_fcd = [0_u8; FCD3_BYTE_LEN];
    assert_eq!(extfh_call(None, Some(&mut bad_fcd)), -1);
    assert_eq!(extfh_call(Some(&op_open_out), None), -1);

    let mut fcd = [0_u8; FCD3_BYTE_LEN];
    put_be16(&mut fcd, 2, 216);
    set_u8(&mut fcd, 4, 1);
    set_u8(&mut fcd, 5, 2);
    set_u8(&mut fcd, 6, 8);
    set_u8(&mut fcd, 7, 0x80);
    assert_eq!(extfh_call(Some(&[0xFA, 0x77]), Some(&mut fcd)), 0);
    assert_eq!(fcd.get(..2), Some(b"30".as_slice()));

    assert_eq!(
        extfh_call(Some(&ExtfhOp::Commit.encode()), Some(&mut fcd)),
        0
    );
    assert_eq!(
        extfh_call(Some(&ExtfhOp::Rollback.encode()), Some(&mut fcd)),
        0
    );
    assert_eq!(
        extfh_call(Some(&ExtfhOp::GetInfo.encode()), Some(&mut fcd)),
        0
    );
    assert_eq!(fcd.get(..2), Some([b'9', 141].as_slice()));
    assert_eq!(
        extfh_call(Some(&ExtfhOp::DeleteFile.encode()), Some(&mut fcd)),
        0
    );
    assert_eq!(fcd.get(..2), Some([b'9', 141].as_slice()));
    assert_eq!(extfh_call(Some(&op_open_out), Some(&mut fcd)), 0);
    assert_eq!(fcd.get(..2), Some([b'9', 141].as_slice()));
    assert_eq!(
        extfh_call(
            Some(&ExtfhOp::Close(CloseDisposition::Normal).encode()),
            Some(&mut fcd),
        ),
        0
    );
    assert_eq!(fcd.get(..2), Some(b"42".as_slice()));
    for stale_op in [
        ExtfhOp::Flush.encode(),
        ExtfhOp::Unlock.encode(),
        ExtfhOp::ReadNext.encode(),
        ExtfhOp::Write.encode(),
        ExtfhOp::Rewrite.encode(),
        ExtfhOp::Delete.encode(),
        ExtfhOp::Start(StartRelation::Equal).encode(),
    ] {
        let _ignored = extfh_call(Some(&stale_op), Some(&mut fcd));
    }

    exercise_extfh_isam_kdb_open_and_query(dir, &mut fcd)?;
    exercise_extfh_isam_session_ops(&mut fcd);
    Ok(())
}

/// Exercises `EXTFH` `INDEXED` KDB creation, `GetInfo` (`0x0006`), and header key reload.
///
/// # Arguments
///
/// * `dir` - Temporary directory.
/// * `fcd` - Mutable `FCD3` buffer.
///
/// # Errors
///
/// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_extfh_isam_kdb_open_and_query(
    dir: &Path,
    fcd: &mut [u8; FCD3_BYTE_LEN],
) -> Result<()> {
    let idx_path = dir.join("ext_isam.idx");
    let fname_s = idx_path.to_string_lossy().into_owned();
    let mut fname_buf = vec![b' '; 256];
    for (d, &s) in fname_buf.iter_mut().zip(fname_s.as_bytes().iter()) {
        *d = s;
    }
    let mut col_ranks = [0_u8; 256];
    for (i, b) in col_ranks.iter_mut().enumerate() {
        *b = u8::try_from(i).unwrap_or(0);
    }
    let mut rec_buf = *b"K001A001P001";
    let mut kdb_buf = [0_u8; 256];
    let _ignored = encode_kdb_block(
        &[
            KdbKeyEntry {
                allow_duplicates: false,
                suppress_char: None,
                is_numeric: false,
                components: vec![KdbComponent {
                    offset: 0,
                    length: 4,
                }],
            },
            KdbKeyEntry {
                allow_duplicates: true,
                suppress_char: Some(b' '),
                is_numeric: true,
                components: vec![KdbComponent {
                    offset: 4,
                    length: 4,
                }],
            },
            KdbKeyEntry {
                allow_duplicates: false,
                suppress_char: None,
                is_numeric: false,
                components: vec![KdbComponent {
                    offset: 8,
                    length: 4,
                }],
            },
        ],
        &mut kdb_buf,
    )?;

    put_be16(fcd, 54, 0);
    put_be16(fcd, 66, 4);
    put_be32(fcd, 88, 12);
    put_be32(fcd, 92, 12);
    put_be32(fcd, 96, 12);
    put_ptr64(fcd, 152, rec_buf.as_mut_ptr().expose_provenance());
    put_ptr64(fcd, 160, fname_buf.as_ptr().expose_provenance());
    put_ptr64(fcd, 176, kdb_buf.as_mut_ptr().expose_provenance());
    put_ptr64(fcd, 184, col_ranks.as_ptr().expose_provenance());

    let _ignored = extfh_call(Some(&ExtfhOp::GetInfo.encode()), Some(fcd));
    assert_eq!(fcd.get(..2), Some(b"35".as_slice()));
    let _ignored = extfh_call(Some(&ExtfhOp::DeleteFile.encode()), Some(fcd));
    assert_eq!(fcd.get(..2), Some(b"00".as_slice()));

    let _ignored = extfh_call(Some(&ExtfhOp::Open(OpenMode::Output).encode()), Some(fcd));
    assert_eq!(fcd.get(..2), Some(b"00".as_slice()));
    let _ignored = extfh_call(Some(&ExtfhOp::Open(OpenMode::Output).encode()), Some(fcd));
    assert_eq!(fcd.get(..2), Some(b"41".as_slice()));

    let _ignored = extfh_call(Some(&ExtfhOp::Write.encode()), Some(fcd));
    rec_buf.copy_from_slice(b"K002A002P002");
    let _ignored = extfh_call(Some(&ExtfhOp::Write.encode()), Some(fcd));
    let _ignored = extfh_call(Some(&ExtfhOp::Flush.encode()), Some(fcd));
    assert_eq!(fcd.get(..2), Some(b"00".as_slice()));
    let _ignored = extfh_call(Some(&ExtfhOp::Unlock.encode()), Some(fcd));
    let _ignored = extfh_call(
        Some(&ExtfhOp::Close(CloseDisposition::Normal).encode()),
        Some(fcd),
    );

    let mut q_kdb = [0_u8; 256];
    put_be16(&mut q_kdb, 0, 256);
    put_ptr64(fcd, 176, q_kdb.as_mut_ptr().expose_provenance());
    let _ignored = extfh_call(Some(&ExtfhOp::GetInfo.encode()), Some(fcd));
    assert_eq!(fcd.get(..2), Some(b"00".as_slice()));
    put_ptr64(fcd, 176, 0);
    let _ignored = extfh_call(Some(&ExtfhOp::GetInfo.encode()), Some(fcd));
    assert_eq!(fcd.get(..2), Some(b"00".as_slice()));

    put_be32(fcd, 88, 0);
    put_be32(fcd, 92, 0);
    put_be32(fcd, 96, 0);
    let _ignored = extfh_call(Some(&ExtfhOp::Open(OpenMode::Io).encode()), Some(fcd));
    assert_eq!(fcd.get(..2), Some(b"00".as_slice()));
    put_ptr64(fcd, 160, 0);
    put_ptr64(fcd, 184, 0);
    Ok(())
}

/// Exercises `EXTFH` `START`, `READ`, `REWRITE`, `DELETE`, null `record_addr`, and `Close` on an open `FCD3` ISAM file.
///
/// # Arguments
///
/// * `fcd` - Mutable `FCD3` buffer with an open `Io` ISAM session.
pub(super) fn exercise_extfh_isam_session_ops(fcd: &mut [u8; FCD3_BYTE_LEN]) {
    let mut rec_buf = *b"K001        ";
    put_ptr64(fcd, 152, rec_buf.as_mut_ptr().expose_provenance());
    for srel in [
        StartRelation::Equal,
        StartRelation::Greater,
        StartRelation::GreaterOrEqual,
        StartRelation::Less,
        StartRelation::LessOrEqual,
    ] {
        rec_buf.copy_from_slice(b"K001        ");
        let _ignored = extfh_call(Some(&ExtfhOp::Start(srel).encode()), Some(fcd));
    }
    let _ignored = extfh_call(Some(&ExtfhOp::ReadNext.encode()), Some(fcd));
    let _ignored = extfh_call(Some(&ExtfhOp::ReadPrevious.encode()), Some(fcd));
    put_be16(fcd, 60, 1);
    rec_buf.copy_from_slice(b"    A002    ");
    let _ignored = extfh_call(Some(&ExtfhOp::ReadRandom.encode()), Some(fcd));
    put_be16(fcd, 60, 99);
    let _ignored = extfh_call(Some(&ExtfhOp::ReadRandom.encode()), Some(fcd));
    put_be16(fcd, 60, 0);
    put_be16(fcd, 66, 0);
    rec_buf.copy_from_slice(b"K002A002UPD!");
    let _ignored = extfh_call(Some(&ExtfhOp::Rewrite.encode()), Some(fcd));
    let _ignored = extfh_call(Some(&ExtfhOp::Delete.encode()), Some(fcd));

    put_ptr64(fcd, 152, 0);
    let _ignored = extfh_call(Some(&ExtfhOp::ReadNext.encode()), Some(fcd));
    let _ignored = extfh_call(Some(&ExtfhOp::Write.encode()), Some(fcd));
    let _ignored = extfh_call(Some(&ExtfhOp::Rewrite.encode()), Some(fcd));
    let _ignored = extfh_call(Some(&ExtfhOp::Delete.encode()), Some(fcd));
    let _ignored = extfh_call(
        Some(&ExtfhOp::Start(StartRelation::Equal).encode()),
        Some(fcd),
    );
    let _ignored = extfh_call(
        Some(&ExtfhOp::Close(CloseDisposition::Normal).encode()),
        Some(fcd),
    );
}

/// Exercises `EXTFH` empty/directory/non-ISAM/device paths, KDB-free `Indexed`, and invalid KDB bounds.
///
/// # Arguments
///
/// * `dir` - Temporary directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_extfh_edge_cases(dir: &Path) {
    let mut fcd = [0_u8; FCD3_BYTE_LEN];
    put_be16(&mut fcd, 2, 216);
    set_u8(&mut fcd, 4, 1);

    let ex_isam = dir.join("ext_isam.idx");
    let ex_s = ex_isam.to_string_lossy().into_owned();
    put_be16(&mut fcd, 54, u16::try_from(ex_s.len()).unwrap_or(0));
    put_ptr64(&mut fcd, 160, ex_s.as_ptr().expose_provenance());
    set_u8(&mut fcd, 5, 2);
    let _ignored = extfh_call(Some(&ExtfhOp::DeleteFile.encode()), Some(&mut fcd));
    assert_eq!(fcd.get(..2), Some(b"00".as_slice()));

    let empty_name = [b' '; 16];
    put_be16(&mut fcd, 54, 16);
    put_ptr64(&mut fcd, 160, empty_name.as_ptr().expose_provenance());
    set_u8(&mut fcd, 5, 0);
    let _ignored = extfh_call(Some(&ExtfhOp::GetInfo.encode()), Some(&mut fcd));
    let _ignored = extfh_call(
        Some(&ExtfhOp::Open(OpenMode::Output).encode()),
        Some(&mut fcd),
    );
    assert_eq!(fcd.get(..2), Some(b"31".as_slice()));

    let dir_s = dir.to_string_lossy().into_owned();
    put_be16(&mut fcd, 54, u16::try_from(dir_s.len()).unwrap_or(0));
    put_ptr64(&mut fcd, 160, dir_s.as_ptr().expose_provenance());
    let _ignored = extfh_call(Some(&ExtfhOp::GetInfo.encode()), Some(&mut fcd));
    assert_eq!(fcd.get(..2), Some(b"30".as_slice()));
    let _ignored = extfh_call(Some(&ExtfhOp::DeleteFile.encode()), Some(&mut fcd));
    assert_eq!(fcd.get(..2), Some(b"30".as_slice()));

    let non_isam = dir.join("plain.txt");
    let _ignored = fs::write(&non_isam, b"NOT_ISAM_DATA");
    let ni_s = non_isam.to_string_lossy().into_owned();
    put_be16(&mut fcd, 54, u16::try_from(ni_s.len()).unwrap_or(0));
    put_ptr64(&mut fcd, 160, ni_s.as_ptr().expose_provenance());
    let _ignored = extfh_call(Some(&ExtfhOp::GetInfo.encode()), Some(&mut fcd));
    assert_eq!(fcd.get(..2), Some(b"30".as_slice()));
    set_u8(&mut fcd, 5, 2);
    set_u8(&mut fcd, 7, 0x80);
    put_ptr64(&mut fcd, 176, 0);
    let _ignored = extfh_call(
        Some(&ExtfhOp::Open(OpenMode::Input).encode()),
        Some(&mut fcd),
    );

    let ext_np = dir.join("ext_noperm.idx");
    let _ignored = fs::write(&ext_np, b"x");
    #[cfg(windows)]
    let ext_excl_lock = {
        use std::os::windows::fs::OpenOptionsExt as _;
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&ext_np)
            .ok()
    };
    #[cfg(not(windows))]
    set_test_path_mode(&ext_np, 0o000);
    let perm_path_str = ext_np.to_string_lossy().into_owned();
    put_be16(
        &mut fcd,
        54,
        u16::try_from(perm_path_str.len()).unwrap_or(0),
    );
    put_ptr64(&mut fcd, 160, perm_path_str.as_ptr().expose_provenance());
    let _ignored = extfh_call(Some(&ExtfhOp::GetInfo.encode()), Some(&mut fcd));
    assert_eq!(fcd.get(..2), Some(b"30".as_slice()));
    let _ignored = extfh_call(
        Some(&ExtfhOp::Open(OpenMode::Input).encode()),
        Some(&mut fcd),
    );
    #[cfg(windows)]
    drop(ext_excl_lock);
    set_test_path_mode(&ext_np, 0o600);

    for special_nm in ["< echo x", ":CE:"] {
        put_be16(&mut fcd, 54, u16::try_from(special_nm.len()).unwrap_or(0));
        put_ptr64(&mut fcd, 160, special_nm.as_ptr().expose_provenance());
        let _ignored = extfh_call(Some(&ExtfhOp::DeleteFile.encode()), Some(&mut fcd));
    }

    exercise_extfh_nokdb_and_bad_kdb(dir, &mut fcd);
    exercise_extfh_varying_and_exact_suppress(dir, &mut fcd);
}

/// Exercises KDB-free `Indexed` creation, stale `handle_addr` close `"42"`, and out-of-bounds KDB `"30"`.
///
/// # Arguments
///
/// * `dir` - Test `&Path` dir argument.
/// * `fcd` - Test `&mut [u8; FCD3_BYTE_LEN]` fcd argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_extfh_nokdb_and_bad_kdb(dir: &Path, fcd: &mut [u8; FCD3_BYTE_LEN]) {
    let new_ix = dir.join("nokdb.idx");
    let nokdb_path_str = new_ix.to_string_lossy().into_owned();
    let mut rec = *b"K1DATA!!";
    put_be16(fcd, 54, u16::try_from(nokdb_path_str.len()).unwrap_or(0));
    set_u8(fcd, 5, 2);
    set_u8(fcd, 6, 4);
    set_u8(fcd, 7, 0x80);
    set_u8(fcd, 8, 1);
    set_u8(fcd, 19, 0x20);
    put_be16(fcd, 66, 2);
    put_be32(fcd, 88, 6);
    put_be32(fcd, 92, 0);
    put_be32(fcd, 96, 8);
    put_ptr64(fcd, 152, rec.as_mut_ptr().expose_provenance());
    put_ptr64(fcd, 160, nokdb_path_str.as_ptr().expose_provenance());
    put_ptr64(fcd, 176, 0);
    let _ignored = extfh_call(Some(&ExtfhOp::Open(OpenMode::Output).encode()), Some(fcd));
    let _ignored = extfh_call(Some(&ExtfhOp::Write.encode()), Some(fcd));
    put_be32(fcd, 88, 0);
    rec.copy_from_slice(b"K2DATA!!");
    let _ignored = extfh_call(Some(&ExtfhOp::Write.encode()), Some(fcd));
    let _ignored = extfh_call(
        Some(&ExtfhOp::Close(CloseDisposition::Normal).encode()),
        Some(fcd),
    );

    set_u8(fcd, 7, 1);
    put_ptr64(fcd, 144, 0xDEAD_BEEF);
    let _ignored = extfh_call(
        Some(&ExtfhOp::Close(CloseDisposition::Normal).encode()),
        Some(fcd),
    );
    assert_eq!(fcd.get(..2), Some(b"42".as_slice()));
    set_u8(fcd, 7, 0x80);
    put_ptr64(fcd, 144, 0);

    let mut bad_kdb = [0_u8; 128];
    let _ignored = encode_kdb_block(
        &[KdbKeyEntry {
            allow_duplicates: false,
            suppress_char: None,
            is_numeric: false,
            components: vec![KdbComponent {
                offset: 50,
                length: 4,
            }],
        }],
        &mut bad_kdb,
    );
    put_ptr64(fcd, 176, bad_kdb.as_ptr().expose_provenance());
    let _ignored = extfh_call(Some(&ExtfhOp::Open(OpenMode::Output).encode()), Some(fcd));
    assert_eq!(fcd.get(..2), Some(b"30".as_slice()));
}

/// Exercises `EXTFH` `Varying` `Sequential`, corrupt KDB fallback, NUL-padded filenames, and `WhenExactPadded` reload.
///
/// # Arguments
///
/// * `dir` - Temporary directory.
/// * `fcd` - Mutable `FCD3` buffer.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_extfh_varying_and_exact_suppress(dir: &Path, fcd: &mut [u8; FCD3_BYTE_LEN]) {
    let mut rec = *b"K1DATA!!";
    let mut corrupt_kdb = [0xFF_u8; 32];
    put_be16(&mut corrupt_kdb, 0, 14);
    put_be16(&mut corrupt_kdb, 6, 2);
    let ck_path = dir.join("ckdb.idx").to_string_lossy().into_owned();
    put_be16(fcd, 54, u16::try_from(ck_path.len()).unwrap_or(0));
    set_u8(fcd, 5, 2);
    set_u8(fcd, 7, 1);
    set_u8(fcd, 8, 0);
    set_u8(fcd, 19, 0);
    put_be32(fcd, 92, 8);
    put_be32(fcd, 96, 8);
    put_ptr64(fcd, 144, 0xDEAD_BEEF);
    put_ptr64(fcd, 152, rec.as_mut_ptr().expose_provenance());
    put_ptr64(fcd, 160, ck_path.as_ptr().expose_provenance());
    put_ptr64(fcd, 176, corrupt_kdb.as_ptr().expose_provenance());
    let _ignored = extfh_call(Some(&ExtfhOp::Open(OpenMode::Output).encode()), Some(fcd));
    let _ignored = extfh_call(
        Some(&ExtfhOp::Close(CloseDisposition::Normal).encode()),
        Some(fcd),
    );

    let miss_in = dir.join("no_such_extfh.seq").to_string_lossy().into_owned();
    set_u8(fcd, 5, 1);
    set_u8(fcd, 7, 0x80);
    put_be16(fcd, 54, u16::try_from(miss_in.len()).unwrap_or(0));
    put_ptr64(fcd, 160, miss_in.as_ptr().expose_provenance());
    put_ptr64(fcd, 176, 0);
    let _ignored = extfh_call(Some(&ExtfhOp::Open(OpenMode::Input).encode()), Some(fcd));
    assert_eq!(fcd.get(..2), Some(b"35".as_slice()));

    let mut nul_fname = [b' '; 256];
    let vseq_p = dir.join("ext_vseq.dat").to_string_lossy().into_owned();
    for (d, &s) in nul_fname.iter_mut().zip(vseq_p.as_bytes().iter()) {
        *d = s;
    }
    if let Some(slot) = nul_fname.get_mut(vseq_p.len()) {
        *slot = 0;
    }
    set_u8(fcd, 5, 1);
    set_u8(fcd, 7, 0x80);
    set_u8(fcd, 8, 1);
    put_be16(fcd, 54, 0);
    put_be32(fcd, 88, 6);
    put_be32(fcd, 92, 12);
    put_be32(fcd, 96, 8);
    put_ptr64(fcd, 160, nul_fname.as_ptr().expose_provenance());
    let _ignored = extfh_call(Some(&ExtfhOp::Open(OpenMode::Output).encode()), Some(fcd));
    let _ignored = extfh_call(
        Some(&ExtfhOp::Close(CloseDisposition::Normal).encode()),
        Some(fcd),
    );

    put_be32(fcd, 88, 6);
    put_be32(fcd, 92, 4);
    put_be32(fcd, 96, 8);
    let _ignored = extfh_call(Some(&ExtfhOp::Open(OpenMode::Output).encode()), Some(fcd));
    let _ignored = extfh_call(Some(&ExtfhOp::Write.encode()), Some(fcd));
    put_be32(fcd, 88, 0);
    let _ignored = extfh_call(Some(&ExtfhOp::Write.encode()), Some(fcd));
    set_u8(fcd, 8, 0);
    let _ignored = extfh_call(Some(&ExtfhOp::Write.encode()), Some(fcd));
    let _ignored = extfh_call(
        Some(&ExtfhOp::Close(CloseDisposition::Normal).encode()),
        Some(fcd),
    );

    exercise_extfh_exact_suppress_reload(dir, fcd);
}

/// Exercises `EXTFH` `GetInfo` (`COB_FILE_PATH` probe + `WhenExactPadded`) and `Input`-mode `ReadRandom`/`Write`/`Rewrite`.
///
/// # Arguments
///
/// * `dir` - Temporary directory.
/// * `fcd` - Mutable `FCD3` buffer.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_extfh_exact_suppress_reload(dir: &Path, fcd: &mut [u8; FCD3_BYTE_LEN]) {
    let ex_path = dir.join("exact_sup.idx");
    let mut sp = base_spec(
        (8, 20),
        "FEXSUP",
        HirFileOrganization::Indexed,
        WireAssignKind::Literal(ex_path.to_string_lossy().into_owned()),
        12,
    );
    sp.access_mode = HirFileAccessMode::Dynamic;
    sp.primary_key_segments = vec![HirKeySegment {
        offset: 0,
        length: 4,
    }];
    sp.alternate_keys = vec![WireAltKey {
        segments: vec![HirKeySegment {
            offset: 4,
            length: 4,
        }],
        duplicates: HirDuplicateKeyPolicy::Unique,
        suppression: Some(HirAltKeySuppression::WhenExactBytes(b"XXXX".to_vec())),
    }];
    let mut st = [0_u8; 2];
    let w = enc_default(&sp);
    let _ignored = file_open(Some(&w), None, (1, 0), (0, 0, 0, 0), Some(&mut st), 0);
    let _ignored = file_write(
        Some(&w),
        Some(b"K001XXXXDATA"),
        (0, 0),
        (0, 0, 0),
        Some(&mut st),
        0,
    );
    let _ignored = file_close(Some(&w), 0, Some(&mut st), 0);

    let empty_sub = dir.join("empty_ext");
    let _ignored = fs::create_dir_all(&empty_sub);
    set_rt_env(
        "COB_FILE_PATH",
        &format!("{}:{}", empty_sub.display(), dir.display()),
    );
    let rel_nm = "exact_sup.idx";
    let mut q_kdb = [0_u8; 256];
    put_be16(&mut q_kdb, 0, 256);
    let mut rbuf = *b"K001        ";
    set_u8(fcd, 5, 2);
    set_u8(fcd, 6, 8);
    set_u8(fcd, 7, 0x80);
    set_u8(fcd, 8, 0);
    put_be16(fcd, 54, u16::try_from(rel_nm.len()).unwrap_or(0));
    put_be16(fcd, 60, 0);
    put_be16(fcd, 66, 0);
    put_be32(fcd, 92, 12);
    put_be32(fcd, 96, 12);
    put_ptr64(fcd, 152, rbuf.as_mut_ptr().expose_provenance());
    put_ptr64(fcd, 160, rel_nm.as_ptr().expose_provenance());
    put_ptr64(fcd, 176, q_kdb.as_mut_ptr().expose_provenance());
    let _ignored = extfh_call(Some(&ExtfhOp::GetInfo.encode()), Some(fcd));
    assert_eq!(fcd.get(..2), Some(b"00".as_slice()));

    put_ptr64(fcd, 176, 0);
    let _ignored = extfh_call(Some(&ExtfhOp::Open(OpenMode::Input).encode()), Some(fcd));
    assert_eq!(fcd.get(..2), Some(b"00".as_slice()));
    let _ignored = extfh_call(Some(&ExtfhOp::ReadRandom.encode()), Some(fcd));
    let _ignored = extfh_call(Some(&ExtfhOp::Write.encode()), Some(fcd));
    let _ignored = extfh_call(Some(&ExtfhOp::Rewrite.encode()), Some(fcd));
    let _ignored = extfh_call(
        Some(&ExtfhOp::Close(CloseDisposition::Normal).encode()),
        Some(fcd),
    );
    unset_rt_env("COB_FILE_PATH");
}

/// Exercises `EXTFH` `FCD2` (`124` bytes) across `Relative`, `LineSequential`, and `Sequential`.
///
/// # Arguments
///
/// * `dir` - Temporary directory.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
pub(super) fn exercise_extfh_fcd2_orgs(dir: &Path) {
    let mut rec = *b"K1DATA!!";
    let mut fcd2 = [0_u8; FCD2_64_BYTE_LEN];
    let rel_p = dir.join("ext_rel.dat");
    let rel_s = rel_p.to_string_lossy().into_owned();
    set_u8(&mut fcd2, 4, 0);
    set_u8(&mut fcd2, 5, 3);
    set_u8(&mut fcd2, 6, 0);
    set_u8(&mut fcd2, 7, 0x80);
    put_be16(&mut fcd2, 11, u16::try_from(rel_s.len()).unwrap_or(0));
    put_be16(&mut fcd2, 42, 8);
    put_be16(&mut fcd2, 52, 8);
    put_be16(&mut fcd2, 54, 8);
    put_ptr64(&mut fcd2, 60, rec.as_mut_ptr().expose_provenance());
    put_ptr64(&mut fcd2, 68, rel_s.as_ptr().expose_provenance());
    let _ignored = extfh_call(
        Some(&ExtfhOp::Open(OpenMode::Output).encode()),
        Some(&mut fcd2),
    );
    assert_eq!(fcd2.get(..2), Some(b"00".as_slice()));
    let _ignored = extfh_call(Some(&ExtfhOp::Write.encode()), Some(&mut fcd2));
    assert_eq!(fcd2.get(..2), Some(b"00".as_slice()));
    let _ignored = extfh_call(Some(&ExtfhOp::Unlock.encode()), Some(&mut fcd2));
    let _ignored = extfh_call(
        Some(&ExtfhOp::Close(CloseDisposition::Normal).encode()),
        Some(&mut fcd2),
    );
    let _ignored = extfh_call(
        Some(&ExtfhOp::Open(OpenMode::Input).encode()),
        Some(&mut fcd2),
    );
    assert_eq!(fcd2.get(..2), Some(b"00".as_slice()));
    let _ignored = extfh_call(Some(&ExtfhOp::ReadNext.encode()), Some(&mut fcd2));

    let sp_open = base_spec(
        (8, 0),
        "FOPEN",
        HirFileOrganization::LineSequential,
        WireAssignKind::Literal(dir.join("open_ls.txt").to_string_lossy().into_owned()),
        4,
    );
    let mut st = [0_u8; 2];
    let _ignored = file_open(
        Some(&enc_default(&sp_open)),
        None,
        (1, 0),
        (0, 0, 0, 0),
        Some(&mut st),
        0,
    );
    close_all_open_connectors();

    for (org_b, acc_b, tag) in [
        (0_u8, 0_u8, "ls2.txt"),
        (1, 0, "seq2.dat"),
        (3, 4, "rel2.dat"),
    ] {
        let p = dir.join(tag);
        let ps = p.to_string_lossy().into_owned();
        set_u8(&mut fcd2, 5, org_b);
        set_u8(&mut fcd2, 6, acc_b);
        set_u8(&mut fcd2, 7, 0x80);
        put_be16(&mut fcd2, 11, u16::try_from(ps.len()).unwrap_or(0));
        put_ptr64(&mut fcd2, 28, 0);
        put_ptr64(&mut fcd2, 68, ps.as_ptr().expose_provenance());
        put_ptr64(&mut fcd2, 76, 0);
        let _ignored = extfh_call(
            Some(&ExtfhOp::Open(OpenMode::Output).encode()),
            Some(&mut fcd2),
        );
        assert_eq!(fcd2.get(..2), Some(b"00".as_slice()));
        let _ignored = extfh_call(
            Some(&ExtfhOp::Close(CloseDisposition::Normal).encode()),
            Some(&mut fcd2),
        );
    }
}
