//! Exhaustive unit and 100% branch-coverage tests for `coblang-dynload`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use coblang_common::{CoblangError, Result};
use coblang_dynload::{
    SymbolMangleStyle, candidate_library_filenames, format_dlerror_ptr, load_module_from_file,
    mangle_program_symbol, resolve_and_load_module, resolve_in_current_process,
};

/// Monotonic counter ensuring isolated per-test scratch directories.
static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

/// Serializes tests mutating process-wide `global_module_registry()`.
static GLOBAL_REG_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Acquires [`GLOBAL_REG_LOCK`], recovering cleanly if poisoned.
fn lock_global_reg() -> std::sync::MutexGuard<'static, ()> {
    match GLOBAL_REG_LOCK.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Creates a fresh temporary directory for compiling test shared objects.
///
/// # Errors
///
/// Returns `CoblangError` if `create_dir_all` or a downstream fallible operation fails.
fn make_scratch_dir() -> Result<PathBuf> {
    let id = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("coblang-dynload-test-{}-{id}", std::process::id()));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Scans backwards from `pos` past ASCII whitespace and returns `(start, end)` of the preceding C identifier.
///
/// # Arguments
///
/// * `bytes` - Raw C source bytes.
/// * `pos` - Exclusive upper byte index.
#[cfg(target_env = "msvc")]
fn scan_prev_c_ident(bytes: &[u8], pos: usize) -> (usize, usize) {
    let mut end = pos;
    while end > 0 && bytes.get(end - 1).is_some_and(u8::is_ascii_whitespace) {
        end -= 1;
    }
    let mut start = end;
    while start > 0
        && bytes
            .get(start - 1)
            .is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_')
    {
        start -= 1;
    }
    (start, end)
}

/// Extracts top-level C function identifiers and non-`static` `char` data symbols at brace depth `0`
/// for MSVC `.def` `EXPORTS` generation (`<ident>` for functions, `<ident> DATA` for `char` globals).
///
/// # Arguments
///
/// * `c_src` - C source text.
#[cfg(target_env = "msvc")]
fn extract_c_function_exports(c_src: &str) -> Vec<String> {
    let bytes = c_src.as_bytes();
    let mut exports = Vec::new();
    let mut depth = 0_usize;
    let mut i = 0_usize;
    while let Some(&b) = bytes.get(i) {
        if b == b'{' {
            depth = depth.saturating_add(1);
        } else if b == b'}' {
            depth = depth.saturating_sub(1);
        } else if b == b'(' && depth == 0 {
            let (start, end) = scan_prev_c_ident(bytes, i);
            if let Some(ident) = c_src.get(start..end).filter(|s| !s.is_empty()) {
                exports.push(String::from(ident));
            }
        } else if b == b'=' && depth == 0 {
            let (start, end) = scan_prev_c_ident(bytes, i);
            let (kw_start, kw_end) = scan_prev_c_ident(bytes, start);
            let (pre_start, pre_end) = scan_prev_c_ident(bytes, kw_start);
            if c_src.get(kw_start..kw_end) == Some("char")
                && c_src.get(pre_start..pre_end) != Some("static")
                && let Some(ident) = c_src.get(start..end).filter(|s| !s.is_empty())
            {
                exports.push(format!("{ident} DATA"));
            }
        }
        i += 1;
    }
    exports
}

/// Compiles a small C snippet into a shared library at `out_lib`.
///
/// # Arguments
///
/// * `dir` - Temporary working directory.
/// * `stem` - C source stem name.
/// * `c_src` - C source text.
/// * `out_lib` - Destination `.so` / `.dylib` / `.dll` path.
///
/// # Errors
///
/// Returns `CoblangError` if `write`, `status` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn compile_c_shared(dir: &Path, stem: &str, c_src: &str, out_lib: &Path) -> Result<()> {
    let c_path = dir.join(format!("{stem}.c"));
    fs::write(&c_path, c_src)?;
    #[cfg(not(target_env = "msvc"))]
    {
        let status = Command::new("cc")
            .arg("-shared")
            .arg("-fPIC")
            .arg(&c_path)
            .arg("-o")
            .arg(out_lib)
            .status()?;
        assert!(status.success(), "cc -shared failed with {status}");
    }
    #[cfg(target_env = "msvc")]
    {
        let exports = extract_c_function_exports(c_src);
        let obj_path = dir.join(format!("{stem}.obj"));
        let imp_path = dir.join(format!("{stem}.imp.lib"));
        let mut cmd = Command::new("cl.exe");
        cmd.arg("/nologo")
            .arg("/MD")
            .arg("/LD")
            .arg(&c_path)
            .arg(format!("/Fo{}", obj_path.display()))
            .arg(format!("/Fe{}", out_lib.display()))
            .arg("/link")
            .arg(format!("/IMPLIB:{}", imp_path.display()));
        if !exports.is_empty() {
            let def_path = dir.join(format!("{stem}.def"));
            let mut def_text = String::from("LIBRARY\nEXPORTS\n");
            for sym in &exports {
                def_text.push_str("  ");
                def_text.push_str(sym);
                def_text.push('\n');
            }
            fs::write(&def_path, def_text)?;
            cmd.arg(format!("/DEF:{}", def_path.display()));
        }
        let out = cmd.output()?;
        assert!(
            out.status.success(),
            "cl.exe /LD failed ({}): {}\n{}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    Ok(())
}

/// Verifies [`mangle_program_symbol`] and [`candidate_library_filenames`] across mixed-case and hyphenated names.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn symbol_mangling_and_candidate_filenames() -> Result<()> {
    assert_eq!(
        mangle_program_symbol("mod-1", SymbolMangleStyle::CobolCanonical),
        "__coblang_prog_MOD_2D_1"
    );
    assert_eq!(
        mangle_program_symbol("mod-1", SymbolMangleStyle::RawC),
        "mod_1"
    );
    assert_eq!(
        mangle_program_symbol("c_func_2", SymbolMangleStyle::RawC),
        "c_func_2"
    );

    let upper_files = candidate_library_filenames("MOD1");
    assert_eq!(upper_files.len(), 8);
    let lower_files = candidate_library_filenames("mod1");
    assert_eq!(lower_files.len(), 4);
    core::hint::black_box(Ok(()))
}

/// Verifies canonical, raw-C fallback, missing-symbol, invalid-binary, interior-NUL, empty-name, and in-process resolution paths.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn dynamic_loader_end_to_end_and_error_branches() -> Result<()> {
    let dir = make_scratch_dir()?;

    // 1. Canonical COBOL symbol inside `.so` shared library.
    let mod1_lib = dir.join("mod1.so");
    compile_c_shared(
        &dir,
        "mod1",
        "int __coblang_prog_MOD1(void) { return 77; }",
        &mod1_lib,
    )?;
    let (_h1, sym1) = resolve_and_load_module("MOD1", std::slice::from_ref(&dir))?;
    assert_eq!(sym1.call(), 77);

    // 2. Raw-C fallback symbol inside `.dylib` shared library.
    let raw_lib = dir.join("rawmod.dylib");
    compile_c_shared(&dir, "rawmod", "int rawmod(void) { return 88; }", &raw_lib)?;
    let (_h2, sym2) = load_module_from_file(&raw_lib, "rawmod")?;
    assert_eq!(sym2.call(), 88);

    // 3. Valid shared library lacking target symbol -> `last_err` propagation in `resolve_and_load_module`.
    let nosym_lib = dir.join("nosym.so");
    compile_c_shared(
        &dir,
        "nosym",
        "int unrelated_fn(void) { return 1; }",
        &nosym_lib,
    )?;
    let err_nosym = resolve_and_load_module("nosym", std::slice::from_ref(&dir));
    assert!(matches!(
        err_nosym,
        Err(CoblangError::DynamicModuleLoad { .. })
    ));

    // 4. Corrupted non-ELF/non-Mach-O file -> `dlopen` failure + `dlerror()` message.
    let bad_lib = dir.join("corrupt.so");
    fs::write(&bad_lib, b"not a valid shared object")?;
    let err_bad = load_module_from_file(&bad_lib, "corrupt");
    assert!(matches!(
        err_bad,
        Err(CoblangError::DynamicModuleLoad { .. })
    ));

    // 5. Interior NUL byte in path -> `CString::new` error branch.
    let nul_path = PathBuf::from("bad\0path.so");
    let err_nul = load_module_from_file(&nul_path, "bad");
    assert!(matches!(
        err_nul,
        Err(CoblangError::DynamicModuleLoad { .. })
    ));

    // 6. Empty module name -> immediate validation error.
    let err_empty = resolve_and_load_module("   ", std::slice::from_ref(&dir));
    assert!(matches!(
        err_empty,
        Err(CoblangError::DynamicModuleLoad { .. })
    ));

    // 7. Non-existent module in valid directory -> not-found error.
    let err_missing = resolve_and_load_module("does_not_exist_xyz", std::slice::from_ref(&dir));
    assert!(matches!(
        err_missing,
        Err(CoblangError::DynamicModuleLoad { .. })
    ));

    // 7b. Extensionless Mach-O/ELF binary fallback (`0148`): short file, corrupt header, and valid DSO.
    fs::write(dir.join("shortbin"), b"xy")?;
    assert!(resolve_and_load_module("shortbin", std::slice::from_ref(&dir)).is_err());
    fs::write(dir.join("badmacho"), [0xCF, 0xFA, 0xED, 0xFE, 0, 0])?;
    assert!(resolve_and_load_module("BADMACHO", std::slice::from_ref(&dir)).is_err());
    let extless_tmp = dir.join("extless_tmp.dylib");
    compile_c_shared(
        &dir,
        "extless_ok",
        "int __coblang_prog_EXTLESS(void) { return 42; }",
        &extless_tmp,
    )?;
    fs::copy(&extless_tmp, dir.join("EXTLESS"))?;
    fs::remove_file(&extless_tmp)?;
    let (_h_extless, sym_extless) = resolve_and_load_module("EXTLESS", std::slice::from_ref(&dir))?;
    assert_eq!(sym_extless.call(), 42);

    // 8. Current-process lookup (`getpid` / `GetCurrentProcessId`) + `format_dlerror_ptr` null/non-null branches.
    assert!(resolve_in_current_process("definitely_not_in_proc_xyz").is_none());
    let proc_sym = if cfg!(windows) {
        "GetCurrentProcessId"
    } else {
        "getpid"
    };
    let (_h_inproc, entry_inproc) = resolve_and_load_module(proc_sym, std::slice::from_ref(&dir))?;
    assert!(entry_inproc.call() > 0);

    #[expect(
        unsafe_code,
        reason = "Exercising both null and valid CStr branches of `format_dlerror_ptr`."
    )]
    // SAFETY: `core::ptr::null()` and `c"sample error".as_ptr()` satisfy `format_dlerror_ptr` preconditions.
    unsafe {
        assert_eq!(
            format_dlerror_ptr(core::ptr::null()),
            "unknown dynamic linker error"
        );
        assert_eq!(format_dlerror_ptr(c"sample error".as_ptr()), "sample error");
    }

    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies `as_fn_ptr`, explicit parent/extension resolution, `open_shared_object_global`,
/// and `preload_module_by_name` across all success and error branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn preload_and_global_resolution_branches() -> Result<()> {
    use coblang_dynload::{open_shared_object_global, preload_module_by_name};

    let dir = make_scratch_dir()?;
    let sub = dir.join("sub");
    fs::create_dir_all(&sub)?;

    let sub_mod = sub.join("submod.so");
    compile_c_shared(
        &dir,
        "submod",
        "int __coblang_prog_SUBMOD(void) { return 12; }\nint __coblang_prog_ALTENT(void) { return 34; }",
        &sub_mod,
    )?;
    let nosym_lib = sub.join("nosym2.so");
    compile_c_shared(
        &dir,
        "nosym2",
        "int other_fn(void) { return 0; }",
        &nosym_lib,
    )?;

    let abs_stem = sub.join("submod").to_string_lossy().into_owned();
    let (_h_abs, entry_abs) = resolve_and_load_module(&abs_stem, &[])?;
    assert!(!entry_abs.as_fn_ptr().is_null());
    assert_eq!(entry_abs.call(), 12);

    let abs_ext_ok = sub_mod.to_string_lossy().into_owned();
    let (_h_ext, entry_ext) = resolve_and_load_module(&abs_ext_ok, &[])?;
    assert_eq!(entry_ext.call(), 12);

    let abs_ext_err = nosym_lib.to_string_lossy().into_owned();
    assert!(resolve_and_load_module(&abs_ext_err, &[]).is_err());

    let (_h_rel, entry_rel) = resolve_and_load_module("sub/submod", std::slice::from_ref(&dir))?;
    assert_eq!(entry_rel.call(), 12);
    assert!(resolve_and_load_module("sub/missing_ext.so", std::slice::from_ref(&dir)).is_err());

    assert!(open_shared_object_global(Path::new("bad\0global.so")).is_err());
    let corrupt_so = dir.join("corrupt_global.so");
    fs::write(&corrupt_so, b"invalid dso bytes")?;
    assert!(open_shared_object_global(&corrupt_so).is_err());

    let g_direct = preload_module_by_name(&abs_ext_ok, &[])?;
    assert!(g_direct.lookup_entry("ALTENT").is_some());
    assert!(g_direct.lookup_entry("NO_SUCH_SYM").is_none());
    let _g_abs_parent = preload_module_by_name(&abs_stem, &[])?;
    let _g_rel_parent = preload_module_by_name("sub/submod", std::slice::from_ref(&dir))?;
    let _g_stem = preload_module_by_name("submod", std::slice::from_ref(&sub))?;
    assert!(preload_module_by_name("missing_preload_xyz", std::slice::from_ref(&dir)).is_err());

    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies `execute_cobcrun_session` across missing runtime symbols, preloads, and DSO/entry dispatch.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn cobcrun_session_dispatch_and_error_branches() -> Result<()> {
    use coblang_dynload::{CobcrunExecSpec, execute_cobcrun_session};

    let _serial = lock_global_reg();
    let dir = make_scratch_dir()?;
    let sub = dir.join("sub");
    fs::create_dir_all(&sub)?;

    compile_c_shared(
        &dir,
        "submod_s",
        "int __coblang_prog_SUBMOD(void) { return 12; }\nint __coblang_prog_ALTENT(void) { return 34; }",
        &sub.join("submod.so"),
    )?;
    compile_c_shared(
        &dir,
        "nosym_s",
        "int other_fn(void) { return 0; }",
        &sub.join("nosym2.so"),
    )?;

    for (sub_name, stem, c_src) in [
        ("rt_empty", None, ""),
        ("rt_no_init", Some("rt1"), "void unrelated_rt(void) {}"),
        (
            "rt_no_tidy",
            Some("rt2"),
            "void cob_init(int c, const char **v) { (void)c; (void)v; }",
        ),
    ] {
        let rt_dir = dir.join(sub_name);
        fs::create_dir_all(&rt_dir)?;
        if let Some(st) = stem {
            compile_c_shared(&dir, st, c_src, &rt_dir.join("libcoblang_rt.so"))?;
        }
        assert!(
            execute_cobcrun_session(&CobcrunExecSpec {
                runtime_lib_dir: &rt_dir,
                preloads: &[],
                search_dirs: std::slice::from_ref(&sub),
                target: "SUBMOD",
                args: &[],
            })
            .is_err()
        );
    }

    let rt_valid = dir.join("rt_valid");
    fs::create_dir_all(&rt_valid)?;
    let rt3_c = if cfg!(unix) {
        "#include <signal.h>\nvoid leaked_sigpipe(int s) { (void)s; }\nvoid cob_init(int c, const char **v) { (void)c; (void)v; signal(13, leaked_sigpipe); }\nvoid cob_tidy(void) { signal(13, leaked_sigpipe); }"
    } else {
        "void cob_init(int c, const char **v) { (void)c; (void)v; }\nvoid cob_tidy(void) {}"
    };
    compile_c_shared(&dir, "rt3", rt3_c, &rt_valid.join("libcoblang_rt.so"))?;

    let preloads = vec![String::from("submod"), String::from("no_such_preload")];
    let args_nul = vec![String::from("arg\0one")];
    let (rc_bare, failed_list) = execute_cobcrun_session(&CobcrunExecSpec {
        runtime_lib_dir: &rt_valid,
        preloads: &preloads,
        search_dirs: std::slice::from_ref(&sub),
        target: "SUBMOD",
        args: &args_nul,
    })?;
    assert_eq!(rc_bare, 12);
    assert_eq!(failed_list, vec![String::from("no_such_preload")]);
    {
        use std::io::Write as _;
        let (pr, mut pw) = std::io::pipe()?;
        drop(pr);
        assert!(pw.write_all(b"after_session").is_err());
        coblang_dynload::write_all_ignoring_sigpipe(&mut pw, b"masked_sigpipe");
    }

    let slash_target = sub.join("submod").to_string_lossy().into_owned();
    for (args_slice, expected_rc) in [
        (&[String::from("ALTENT"), String::from("x")][..], 34_u8),
        (&[String::from("--regular-arg")][..], 12_u8),
        (&[][..], 12_u8),
    ] {
        let (rc_val, _) = execute_cobcrun_session(&CobcrunExecSpec {
            runtime_lib_dir: &rt_valid,
            preloads: &[],
            search_dirs: std::slice::from_ref(&sub),
            target: &slash_target,
            args: args_slice,
        })?;
        assert_eq!(rc_val, expected_rc);
    }

    let args_reg = [String::from("--regular-arg")];
    let slash_nosym = sub.join("nosym2").to_string_lossy().into_owned();
    for bad_target in [slash_nosym.as_str(), "sub/nonexistent_dso"] {
        assert!(
            execute_cobcrun_session(&CobcrunExecSpec {
                runtime_lib_dir: &rt_valid,
                preloads: &[],
                search_dirs: std::slice::from_ref(&sub),
                target: bad_target,
                args: &args_reg,
            })
            .is_err()
        );
    }

    verify_target_cobcrun_session_cli_branches(&rt_valid, &sub, &preloads, &args_nul);

    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Exercises every parser, preload-warning, success, and missing-module branch of
/// [`coblang_dynload::encode_target_cobcrun_session_args`] and
/// [`coblang_dynload::run_target_cobcrun_session_cli`].
///
/// # Arguments
///
/// * `rt_valid` - Directory containing a valid test `libcoblang_rt.so`.
/// * `sub` - Directory containing `submod.so`.
/// * `preloads` - Mixed `[valid, missing]` preload list.
/// * `args_nul` - Trailing guest argument slice.
///
/// # Panics
///
/// Panics if any CLI exit code or diagnostic assertion fails.
fn verify_target_cobcrun_session_cli_branches(
    rt_valid: &Path,
    sub: &Path,
    preloads: &[String],
    args_nul: &[String],
) {
    use coblang_dynload::{
        CobcrunExecSpec, encode_target_cobcrun_session_args, run_target_cobcrun_session_cli,
    };

    for bad_raw in [
        &[][..],
        &["rt"],
        &["rt", "disp"],
        &["rt", "disp", "exec"],
        &["rt", "disp", "exec", "bad_int"],
        &["rt", "disp", "exec", "999"],
        &["rt", "disp", "exec", "2", "only_one"],
        &["rt", "disp", "exec", "0"],
        &["rt", "disp", "exec", "0", "bad_sd_int"],
        &["rt", "disp", "exec", "0", "999"],
        &["rt", "disp", "exec", "0", "2", "only_one_sd"],
    ] {
        let bad_cli: Vec<String> = bad_raw.iter().map(|s| String::from(*s)).collect();
        let mut err = Vec::new();
        assert_eq!(run_target_cobcrun_session_cli(&bad_cli, &mut err), 1);
        assert!(String::from_utf8_lossy(&err).contains("invalid target_cobcrun_session"));
    }

    let ok_encoded = encode_target_cobcrun_session_args(
        &CobcrunExecSpec {
            runtime_lib_dir: rt_valid,
            preloads,
            search_dirs: std::slice::from_ref(&sub.to_path_buf()),
            target: "SUBMOD",
            args: args_nul,
        },
        "SUBMOD",
    );
    let mut ok_err = Vec::new();
    assert_eq!(run_target_cobcrun_session_cli(&ok_encoded, &mut ok_err), 12);
    assert!(
        String::from_utf8_lossy(&ok_err)
            .contains("libcob: warning: preloading of 'no_such_preload' failed")
    );

    let clean_encoded = encode_target_cobcrun_session_args(
        &CobcrunExecSpec {
            runtime_lib_dir: rt_valid,
            preloads: &[],
            search_dirs: std::slice::from_ref(&sub.to_path_buf()),
            target: "SUBMOD",
            args: &[],
        },
        "SUBMOD",
    );
    let mut clean_err = Vec::new();
    assert_eq!(
        run_target_cobcrun_session_cli(&clean_encoded, &mut clean_err),
        12
    );
    assert_eq!(clean_err, Vec::<u8>::new());

    let miss_encoded = encode_target_cobcrun_session_args(
        &CobcrunExecSpec {
            runtime_lib_dir: rt_valid,
            preloads,
            search_dirs: std::slice::from_ref(&sub.to_path_buf()),
            target: "NO_SUCH_TARGET",
            args: &[],
        },
        "DISP_NO_SUCH",
    );
    let mut miss_err = Vec::new();
    assert_eq!(
        run_target_cobcrun_session_cli(&miss_encoded, &mut miss_err),
        1
    );
    let miss_txt = String::from_utf8_lossy(&miss_err);
    assert!(miss_txt.contains("libcob: warning: preloading of 'no_such_preload' failed"));
    assert!(!miss_txt.contains("preloading of 'submod' failed"));
    assert!(miss_txt.contains("libcob: error: module 'DISP_NO_SUCH' not found"));
}

/// Sample in-binary 0-arg C-ABI callback.
const extern "C" fn inbin_zero_fn() -> i32 {
    41
}

/// Counter mutated by [`inbin_cancel_hook`] to prove `CANCEL` state reset.
static INBIN_CANCEL_COUNT: AtomicU64 = AtomicU64::new(0);

/// Sample in-binary `CANCEL` reset callback.
extern "C" fn inbin_cancel_hook() {
    let _ignored = INBIN_CANCEL_COUNT.fetch_add(1, Ordering::Relaxed);
}

/// Sample arity-generic COBOL thunk summing `word_count` `u64` words.
///
/// # Arguments
///
/// * `word_count` - Word count.
/// * `words_ptr` - Pointer to `word_count` `u64` words (or null when `word_count <= 0`).
///
/// # Safety
///
/// When `word_count > 0` and `!words_ptr.is_null()`, `words_ptr` must reference `word_count` readable `u64` words.
#[expect(
    unsafe_code,
    reason = "Audited `CobolThunkFn` adapter inside unit test."
)]
unsafe extern "C" fn inbin_sum_thunk(word_count: i32, words_ptr: *const u64) -> i64 {
    let Ok(n) = usize::try_from(word_count) else {
        return -1;
    };
    if n == 0 || words_ptr.is_null() {
        return 99;
    }
    // SAFETY: Caller supplies valid `words_ptr` slice of length `n`.
    let words = unsafe { core::slice::from_raw_parts(words_ptr, n) };
    let total: u64 = words.iter().copied().sum();
    i64::try_from(total).unwrap_or(i64::MAX)
}

/// Sample 0-arg C companion function.
const extern "C" fn raw_c_0() -> isize {
    10
}
/// Sample 1-arg C companion function.
///
/// # Arguments
///
/// * `a0` - Test `usize` a0 argument.
const extern "C" fn raw_c_1(a0: usize) -> isize {
    a0.cast_signed()
}
/// Sample 2-arg C companion function.
///
/// # Arguments
///
/// * `a0` - Test `usize` a0 argument.
/// * `a1` - Test `usize` a1 argument.
const extern "C" fn raw_c_2(a0: usize, a1: usize) -> isize {
    (a0 + a1).cast_signed()
}
/// Sample 3-arg C companion function.
///
/// # Arguments
///
/// * `a0` - Test `usize` a0 argument.
/// * `a1` - Test `usize` a1 argument.
/// * `a2` - Test `usize` a2 argument.
const extern "C" fn raw_c_3(a0: usize, a1: usize, a2: usize) -> isize {
    (a0 + a1 + a2).cast_signed()
}
/// Sample 4-arg C companion function.
///
/// # Arguments
///
/// * `a0` - Test `usize` a0 argument.
/// * `a1` - Test `usize` a1 argument.
/// * `a2` - Test `usize` a2 argument.
/// * `a3` - Test `usize` a3 argument.
const extern "C" fn raw_c_4(a0: usize, a1: usize, a2: usize, a3: usize) -> isize {
    (a0 + a1 + a2 + a3).cast_signed()
}
/// Sample 5-arg C companion function.
///
/// # Arguments
///
/// * `a0` - Test `usize` a0 argument.
/// * `a1` - Test `usize` a1 argument.
/// * `a2` - Test `usize` a2 argument.
/// * `a3` - Test `usize` a3 argument.
/// * `a4` - Test `usize` a4 argument.
const extern "C" fn raw_c_5(a0: usize, a1: usize, a2: usize, a3: usize, a4: usize) -> isize {
    (a0 + a1 + a2 + a3 + a4).cast_signed()
}
/// Sample 6-arg C companion function.
///
/// # Arguments
///
/// * `a0` - Test `usize` a0 argument.
/// * `a1` - Test `usize` a1 argument.
/// * `a2` - Test `usize` a2 argument.
/// * `a3` - Test `usize` a3 argument.
/// * `a4` - Test `usize` a4 argument.
/// * `a5` - Test `usize` a5 argument.
const extern "C" fn raw_c_6(
    a0: usize,
    a1: usize,
    a2: usize,
    a3: usize,
    a4: usize,
    a5: usize,
) -> isize {
    (a0 + a1 + a2 + a3 + a4 + a5).cast_signed()
}

/// Verifies `CobolThunk`/`CobolCancel` mangling and `ResolvedEntrySymbol::call_with_args` across all arities.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn resolved_entry_thunk_and_companion_arity_dispatch() -> Result<()> {
    use coblang_dynload::{ResolvedEntrySymbol, ResolvedTargetKind};

    assert_eq!(
        mangle_program_symbol("sub-1", SymbolMangleStyle::CobolThunk),
        "__coblang_thunk_SUB_2D_1"
    );
    assert_eq!(
        mangle_program_symbol("sub-1", SymbolMangleStyle::CobolCancel),
        "__coblang_cancel_SUB_2D_1"
    );

    let plain_sym = ResolvedEntrySymbol::from_fn(inbin_zero_fn);
    assert_eq!(plain_sym.target_kind(), ResolvedTargetKind::CompanionC);
    assert!(!plain_sym.has_thunk());
    assert!(!plain_sym.has_cancel_hook());
    assert_eq!(plain_sym.call(), 41);
    assert_eq!(plain_sym.c_callable_fn_ptr(), plain_sym.as_fn_ptr());
    assert!(!plain_sym.reset_state());

    let alias_addr = (raw_c_0 as *const ()).expose_provenance();
    let cob_inbin = ResolvedEntrySymbol::from_cobol_in_binary(
        inbin_zero_fn,
        Some(alias_addr),
        Some(inbin_cancel_hook),
    );
    assert_eq!(cob_inbin.target_kind(), ResolvedTargetKind::CobolProgram);
    assert_eq!(
        cob_inbin.c_callable_fn_ptr().expose_provenance(),
        alias_addr
    );

    let thunk_sym =
        ResolvedEntrySymbol::from_thunk(inbin_zero_fn, inbin_sum_thunk, Some(inbin_cancel_hook));
    assert!(thunk_sym.has_thunk());
    assert!(thunk_sym.has_cancel_hook());
    assert_eq!(thunk_sym.call(), 99);
    let before_cnt = INBIN_CANCEL_COUNT.load(Ordering::Relaxed);
    assert!(thunk_sym.reset_state());
    assert_eq!(INBIN_CANCEL_COUNT.load(Ordering::Relaxed), before_cnt + 1);

    #[expect(
        unsafe_code,
        reason = "Testing `from_raw_code_ptr`, `call_cobol_or_c`, and `call_with_args` across all arity arms."
    )]
    // SAFETY: All function pointers are valid matching C-ABI functions in this test binary.
    unsafe {
        assert!(ResolvedEntrySymbol::from_raw_code_ptr(core::ptr::null()).is_none());
        let from_ptr = ResolvedEntrySymbol::from_raw_code_ptr(plain_sym.as_fn_ptr());
        assert_eq!(from_ptr.map(ResolvedEntrySymbol::call), Some(41));
        assert_eq!(
            cob_inbin.call_cobol_or_c(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10])?,
            41
        );
        assert_eq!(thunk_sym.call_cobol_or_c(&[1, 2, 3])?, 6);
        assert_eq!(plain_sym.call_cobol_or_c(&[])?, 41);
        assert_eq!(thunk_sym.call_with_args(&[1, 2, 3, 4, 5, 6, 7, 8])?, 36);

        let fns: [(*const u8, &[usize], i64); 7] = [
            ((raw_c_0 as *const ()).cast(), &[], 10),
            ((raw_c_1 as *const ()).cast(), &[5], 5),
            ((raw_c_2 as *const ()).cast(), &[2, 3], 5),
            ((raw_c_3 as *const ()).cast(), &[1, 2, 3], 6),
            ((raw_c_4 as *const ()).cast(), &[1, 2, 3, 4], 10),
            ((raw_c_5 as *const ()).cast(), &[1, 2, 3, 4, 5], 15),
            ((raw_c_6 as *const ()).cast(), &[1, 2, 3, 4, 5, 6], 21),
        ];
        for (ptr, slice, expected) in fns {
            let Some(sym) = ResolvedEntrySymbol::from_raw_code_ptr(ptr) else {
                continue;
            };
            assert_eq!(sym.call_with_args(slice)?, expected);
        }
        assert!(plain_sym.call_with_args(&[1, 2, 3, 4, 5, 6, 7]).is_err());
    }
    Ok(())
}

/// Verifies [`DynamicModuleRegistry`] in-binary priority, `-M` / `COB_LIBRARY_PATH` search,
/// `CANCEL` state reset, and singleton poison recovery.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn registry_resolution_and_cancel_state_reset() -> Result<()> {
    use coblang_dynload::{
        CancelOutcome, DynamicModuleRegistry, ResolvedEntrySymbol, open_shared_object_global,
    };

    let plain_sym = ResolvedEntrySymbol::from_fn(inbin_zero_fn);
    let thunk_sym =
        ResolvedEntrySymbol::from_thunk(inbin_zero_fn, inbin_sum_thunk, Some(inbin_cancel_hook));
    let dir = make_scratch_dir()?;
    let m_dir = dir.join("mdir");
    let env_dir = dir.join("envdir");
    fs::create_dir_all(&m_dir)?;
    fs::create_dir_all(&env_dir)?;

    compile_c_shared(
        &dir,
        "stateful",
        concat!(
            "#include <stdint.h>\n",
            "static int counter = 10;\n",
            "int __coblang_prog_STATEFUL(void) { counter += 1; return counter; }\n",
            "long long __coblang_thunk_STATEFUL(int wc, const uint64_t *wp) {\n",
            "  (void)wc; (void)wp; counter += 1; return counter;\n",
            "}\n",
            "void __coblang_cancel_STATEFUL(void) { counter = 10; }\n"
        ),
        &m_dir.join("stateful.so"),
    )?;
    compile_c_shared(
        &dir,
        "envonly",
        "int __coblang_prog_ENVONLY(void) { return 55; }",
        &env_dir.join("envonly.so"),
    )?;
    let gproc_path = dir.join("gproc.so");
    compile_c_shared(
        &dir,
        "gproc",
        concat!(
            "static int gstate = 0;\n",
            "int __coblang_prog_GPROCMOD(void) { gstate += 1; return gstate; }\n",
            "void __coblang_cancel_GPROCMOD(void) { gstate = 0; }\n"
        ),
        &gproc_path,
    )?;
    let _global_keep = open_shared_object_global(&gproc_path)?;

    let mut reg = DynamicModuleRegistry::default();
    reg.register_in_binary("   ", plain_sym);
    reg.register_in_binary("stateful", thunk_sym);
    reg.set_extra_search_dirs(vec![m_dir.clone()]);
    assert_eq!(reg.extra_search_dirs(), std::slice::from_ref(&m_dir));
    let env_str = format!("{}:", env_dir.display());
    assert_eq!(reg.build_search_dirs(None).len(), 2);
    assert_eq!(reg.build_search_dirs(Some(&env_str)).len(), 3);

    assert!(reg.resolve_module("  ", None).is_err());
    assert_eq!(reg.resolve_module("STATEFUL", None)?.call(), 99);
    assert_eq!(reg.cancel_module("   "), CancelOutcome::NotActive);
    assert_eq!(reg.cancel_module("stateful"), CancelOutcome::ResetInBinary);
    #[cfg(windows)]
    let proc_sym = "GetCurrentProcessId";
    #[cfg(not(windows))]
    let proc_sym = "getpid";
    assert_eq!(reg.cancel_module(proc_sym), CancelOutcome::NotActive);
    assert_eq!(reg.cancel_module("GPROCMOD"), CancelOutcome::ResetInBinary);
    assert_eq!(
        reg.cancel_module("NEVER_LOADED_XYZ"),
        CancelOutcome::NotActive
    );
    reg.clear_all();
    reg.set_extra_search_dirs(vec![m_dir]);
    let s1 = reg.resolve_module("stateful", Some(&env_str))?;
    assert!(s1.has_thunk() && s1.has_cancel_hook() && s1.call() == 11);
    assert_eq!(reg.resolve_module("STATEFUL", Some(&env_str))?.call(), 12);
    assert_eq!(
        reg.cancel_module("stateful"),
        CancelOutcome::UnloadedDynamic
    );
    assert_eq!(reg.resolve_module("stateful", Some(&env_str))?.call(), 11);
    assert_eq!(reg.resolve_module("envonly", Some(&env_str))?.call(), 55);
    assert!(reg.resolve_module("missing_mod_xyz", None).is_err());
    reg.clear_loaded_dsos();
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies global singleton [`DynamicModuleRegistry`] helpers and `RwLock` poison recovery.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn global_registry_singleton_and_poison_recovery() -> Result<()> {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    use coblang_dynload::{
        CancelOutcome, DynamicModuleRegistry, ResolvedEntrySymbol, cancel_dynamic_module,
        clear_dynamic_module_registry, global_module_registry, register_in_binary_module,
        resolve_dynamic_module, set_extra_module_search_dirs, with_module_registry,
    };

    let plain_sym = ResolvedEntrySymbol::from_fn(inbin_zero_fn);
    let dir = make_scratch_dir()?;
    {
        let _serial = lock_global_reg();
        register_in_binary_module("INBIN_GLOBAL", plain_sym);
        set_extra_module_search_dirs(vec![dir.clone()]);
        assert_eq!(resolve_dynamic_module("inbin_global", None)?.call(), 41);
        assert_eq!(
            cancel_dynamic_module("inbin_global"),
            CancelOutcome::ResetInBinary
        );
        clear_dynamic_module_registry();

        let _ignored = catch_unwind(AssertUnwindSafe(|| {
            let _guard = global_module_registry().write();
            std::panic::resume_unwind(Box::new("simulated registry poison"));
        }));
        assert_eq!(
            coblang_dynload::canonical_owner_for_target("inbin_global"),
            "INBIN_GLOBAL"
        );
        with_module_registry(DynamicModuleRegistry::clear_all);
    }
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies contained-program `COMMON` visibility matrix and reverse code-pointer indexing.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn containment_visibility_and_reverse_code_ptr_lookup() -> Result<()> {
    use coblang_dynload::{
        CancelOutcome, ContainedVisibility, DynamicModuleRegistry, ResolvedEntrySymbol,
    };

    let mut reg = DynamicModuleRegistry::new();
    reg.register_containment_rule("  ", None, ContainedVisibility::Private);
    reg.register_entry_owner("  ", "ROOT");
    reg.register_entry_owner("ENT", "  ");
    reg.register_containment_rule("ROOT", None, ContainedVisibility::Private);
    reg.register_containment_rule("PRIV_CHILD", Some("ROOT"), ContainedVisibility::Private);
    reg.register_containment_rule("COMM_CHILD", Some("ROOT"), ContainedVisibility::Common);
    reg.register_containment_rule(
        "GRAND_CHILD",
        Some("PRIV_CHILD"),
        ContainedVisibility::Private,
    );
    reg.register_entry_owner("CHILD_ENT", "COMM_CHILD");
    reg.register_entry_owner("ROOT_ENT", "ROOT");
    reg.register_containment_rule("CYC1", Some("CYC2"), ContainedVisibility::Common);
    reg.register_containment_rule("CYC2", Some("CYC1"), ContainedVisibility::Common);
    reg.register_containment_rule(
        "TARGET_UNDER_X",
        Some("X_PARENT"),
        ContainedVisibility::Common,
    );
    assert!(!reg.is_callable_from("TARGET_UNDER_X", Some("CYC1")));

    assert!(reg.is_callable_from("UNREGISTERED", None));
    assert!(reg.is_callable_from("ROOT", None));
    assert!(!reg.is_callable_from("PRIV_CHILD", None));
    assert!(!reg.is_callable_from("PRIV_CHILD", Some("   ")));
    assert!(reg.is_callable_from("PRIV_CHILD", Some("ROOT")));
    assert!(reg.is_callable_from("PRIV_CHILD", Some("ROOT_ENT")));
    assert!(!reg.is_callable_from("PRIV_CHILD", Some("COMM_CHILD")));
    assert!(reg.is_callable_from("COMM_CHILD", Some("ROOT")));
    assert!(reg.is_callable_from("COMM_CHILD", Some("PRIV_CHILD")));
    assert!(reg.is_callable_from("COMM_CHILD", Some("GRAND_CHILD")));
    assert!(!reg.is_callable_from("COMM_CHILD", Some("COMM_CHILD")));
    assert!(!reg.is_callable_from("COMM_CHILD", Some("OUTSIDER")));
    assert!(!reg.is_callable_from("CHILD_ENT", Some("ROOT")));
    assert!(reg.is_callable_from("CHILD_ENT", Some("COMM_CHILD")));

    let alias_addr = (raw_c_0 as *const ()).expose_provenance();
    let cob_sym = ResolvedEntrySymbol::from_cobol_in_binary(
        inbin_zero_fn,
        Some(alias_addr),
        Some(inbin_cancel_hook),
    )
    .with_program_flags(coblang_dynload::EntryProgramFlags::NONREC_INITIAL);
    assert!(cob_sym.is_nonrec_initial());
    assert!(!cob_sym.has_chaining());
    let chain_sym = cob_sym.with_program_flags(coblang_dynload::EntryProgramFlags::CHAINING);
    assert!(!chain_sym.is_nonrec_initial());
    assert!(chain_sym.has_chaining());

    reg.register_in_binary("PRIV_CHILD", cob_sym);
    assert!(
        reg.resolve_module_for_caller("PRIV_CHILD", Some("OUTSIDER"), None)
            .is_err()
    );
    assert_eq!(
        reg.resolve_module_for_caller("PRIV_CHILD", Some("ROOT"), None)?
            .call(),
        41
    );
    assert!(reg.lookup_by_code_ptr(alias_addr).is_some());
    assert_eq!(reg.cancel_module("CHILD_ENT"), CancelOutcome::NotActive);

    let no_alias_sym = ResolvedEntrySymbol::from_cobol_in_binary(inbin_zero_fn, None, None);
    assert!(no_alias_sym.c_alias_addr().is_none());
    reg.register_in_binary("NO_ALIAS_CHILD", no_alias_sym);
    reg.clear_loaded_dsos();
    Ok(())
}

/// Verifies multi-unit DSO primary-program fallback scanning across missing/corrupt/matching DSOs.
///
/// # Arguments
///
/// * `reg` - Test `&mut coblang_dynload::DynamicModuleRegistry` reg argument.
/// * `dir` - Test `&Path` dir argument.
/// * `dir_str` - Test `&str` dir str argument.
///
/// # Errors
///
/// Returns `CoblangError` if an input constraint, I/O operation, or lowering invariant fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn verify_sibling_primary_dso_scan(
    reg: &mut coblang_dynload::DynamicModuleRegistry,
    dir: &Path,
    dir_str: &str,
) -> Result<()> {
    compile_c_shared(
        dir,
        "only_other",
        "int some_other(void) { return 1; }",
        &dir.join("only_other.dylib"),
    )?;
    compile_c_shared(
        dir,
        "only_other2",
        "int some_other(void) { return 1; }",
        &dir.join("only_other.so"),
    )?;
    fs::write(dir.join("bad_corrupt.so"), b"not a valid mach-o or elf")?;
    let missing_dir = dir.join("missing_sub").to_string_lossy().into_owned();
    let scan_path = format!("{missing_dir}:{dir_str}");
    assert_eq!(
        reg.resolve_module("SIBPRIMARY", Some(&scan_path))?.call(),
        109
    );
    assert!(reg.resolve_module("GHOSTONLY", Some(&scan_path)).is_err());
    reg.clear_loaded_dsos();
    Ok(())
}

/// Verifies `COB_PRE_LOAD` priority (`Local` + `Global`), alternate `ENTRY` scanning on loaded DSOs,
/// and entry-point error classification.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn preload_list_alternate_entries_and_error_classification() -> Result<()> {
    use coblang_dynload::{
        CancelOutcome, DynamicModuleRegistry, SymbolVisibilityScope, is_entry_point_missing_error,
    };

    let dir = make_scratch_dir()?;
    compile_c_shared(
        &dir,
        "pre_a",
        concat!(
            "static int pa = 10;\n",
            "int __coblang_prog_ENT1(void) { return 11; }\n",
            "int __coblang_prog_ENT2(void) { return pa; }\n",
            "void __coblang_cancel_ENT2(void) { pa = 20; }\n",
            "char __coblang_nonrec_init___coblang_prog_ENT1 = 1;\n",
            "char __coblang_chaining___coblang_prog_ENT2 = 1;\n"
        ),
        &dir.join("pre_a.so"),
    )?;
    compile_c_shared(
        &dir,
        "pre_b",
        concat!(
            "int __coblang_prog_ENT2(void) { return 55; }\n",
            "int __coblang_prog_ENT3(void) { return 77; }\n"
        ),
        &dir.join("pre_b.so"),
    )?;
    compile_c_shared(
        &dir,
        "multi_ent",
        concat!(
            "int __coblang_prog_MAINMOD(void) { return 101; }\n",
            "int mainmod(void) { return 102; }\n",
            "int __coblang_prog_SUBENT(void) { return 103; }\n",
            "char __cobol_cancel_pending___coblang_prog_SIBPRIMARY = 0;\n",
            "int __coblang_prog_SIBPRIMARY(void) { return 109; }\n",
            "char __cobol_cancel_pending___coblang_prog_GHOSTONLY = 0;\n"
        ),
        &dir.join("mainmod.so"),
    )?;

    let mut reg = DynamicModuleRegistry::new();
    let dir_str = dir.to_string_lossy().into_owned();
    verify_sibling_primary_dso_scan(&mut reg, &dir, &dir_str)?;
    let empty_vec: Vec<String> = Vec::new();
    assert_eq!(
        reg.apply_preload_list(None, Some(&dir_str), SymbolVisibilityScope::Local),
        empty_vec
    );
    let failed = reg.apply_preload_list(
        Some("pre_a$PATHSEPpre_b${PATHSEP}pre_a:missing_pre_mod"),
        Some(&dir_str),
        SymbolVisibilityScope::Local,
    );
    assert_eq!(failed, vec![String::from("missing_pre_mod")]);
    let ent1 = reg.resolve_module("ent1", Some(&dir_str))?;
    assert!(ent1.is_nonrec_initial());
    assert_eq!(ent1.call(), 11);
    let ent2 = reg.resolve_module("ent2", Some(&dir_str))?;
    assert!(ent2.has_chaining());
    assert_eq!(ent2.call(), 10);
    assert_eq!(reg.resolve_module("ent3", Some(&dir_str))?.call(), 77);
    assert_eq!(reg.cancel_module("ent2"), CancelOutcome::ResetInBinary);
    assert_eq!(reg.resolve_module("ent2", Some(&dir_str))?.call(), 20);

    let main_sym = reg.resolve_module("mainmod", Some(&dir_str))?;
    assert!(main_sym.c_alias_addr().is_some());
    assert_eq!(main_sym.call(), 101);
    assert_eq!(reg.resolve_module("MAINMOD", Some(&dir_str))?.call(), 101);
    assert_eq!(reg.resolve_module("SUBENT", Some(&dir_str))?.call(), 103);
    let _ignored = reg.apply_preload_list(
        Some("mainmod"),
        Some(&dir_str),
        SymbolVisibilityScope::Local,
    );
    reg.clear_loaded_dsos();

    if let Err(err_ep) = reg.resolve_module("only_other", Some(&dir_str)) {
        assert!(is_entry_point_missing_error(&err_ep));
    } else {
        return Err(CoblangError::DynamicModuleLoad {
            module_name: String::from("only_other"),
            searched_paths: String::new(),
            message: String::from("expected missing entry point"),
        });
    }
    if let Err(err_mod) = reg.resolve_module("no_such_dso_anywhere", Some(&dir_str)) {
        assert!(!is_entry_point_missing_error(&err_mod));
    }
    assert!(!is_entry_point_missing_error(
        &CoblangError::AbiNullOrInvalidPointer {
            symbol: "test",
            param_name: "p",
        }
    ));

    verify_global_registry_wrappers(&dir_str);
    verify_external_only_and_secondary_c_branches(&dir, &dir_str)?;
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Exercises `resolve_and_load_module_external_only`, `resolve_module_external_only`,
///
/// `resolve_dynamic_module_external_only`, `$PWD`/`${PWD}` preload placeholders, invalid C
/// identifier characters, cancel-marker alternate entry discovery, and cached secondary C lookup.
///
/// # Arguments
///
/// * `dir` - Temporary DSO directory.
/// * `dir_str` - Stringified temporary DSO directory path.
///
/// # Errors
///
/// Returns `CoblangError` if `load_module_from_file`, `resolve_module_for_caller` or a downstream fallible operation fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn verify_external_only_and_secondary_c_branches(dir: &Path, dir_str: &str) -> Result<()> {
    use coblang_dynload::{
        DynamicModuleRegistry, SymbolVisibilityScope, load_module_from_file,
        resolve_and_load_module_external_only, resolve_dynamic_module_external_only,
        resolve_in_current_process, with_module_registry,
    };

    assert!(resolve_in_current_process("bad\0nul").is_none());

    let multi_c_path = dir.join("callee32.so");
    compile_c_shared(
        dir,
        "callee32",
        concat!(
            "int callee32(void) { return 32; }\n",
            "int callee64(void) { return 64; }\n",
            "char __coblang_primary___coblang_prog_PRIMARYALT = 1;\n",
            "int __coblang_prog_PRIMARYALT(void) { return 92; }\n",
            "char __cobol_cancel_pending___coblang_prog_CANCELONLYENT = 0;\n",
            "int __coblang_prog_CANCELONLYENT(void) { return 91; }\n",
            "int __coblang_prog_HIDDENALTENT(void) { return 93; }\n",
        ),
        &multi_c_path,
    )?;

    let (h_multi, _) = load_module_from_file(&multi_c_path, "callee32")?;
    assert!(h_multi.lookup_entry("bad$char").is_none());

    // Alternate COBOL entry scan hitting both `primary_marker` and `cancel_marker`.
    let (_, prim_ent) = resolve_and_load_module_external_only("PRIMARYALT", &[dir.to_path_buf()])?;
    assert_eq!(prim_ent.call(), 92);
    let (_, alt_ent) =
        resolve_and_load_module_external_only("CANCELONLYENT", &[dir.to_path_buf()])?;
    assert_eq!(alt_ent.call(), 91);
    assert!(resolve_and_load_module_external_only("HIDDENALTENT", &[dir.to_path_buf()]).is_err());
    assert!(resolve_and_load_module_external_only("   ", &[dir.to_path_buf()]).is_err());

    // Uncached secondary C entry (`callee64`) resolved via sibling DSO scan (`0035`).
    let (_, c64_direct) = resolve_and_load_module_external_only("callee64", &[dir.to_path_buf()])?;
    assert_eq!(c64_direct.call(), 64);

    // Secondary C entry (`callee64`) resolved from already-cached `callee32` DSO when `env_lib_path` is `None`.
    let mut reg = DynamicModuleRegistry::new();
    assert_eq!(
        reg.resolve_module_for_caller("callee32", None, Some(dir_str))?
            .call(),
        32
    );
    assert_eq!(
        reg.resolve_module_for_caller("callee64", None, None)?
            .call(),
        64
    );

    // `resolve_module_external_only`: empty error, preloaded hit, uncached load, cached hit, missing error.
    assert!(
        reg.resolve_module_external_only("  ", Some(dir_str))
            .is_err()
    );
    assert!(
        reg.resolve_module_external_only("no_such_ext_mod", Some(dir_str))
            .is_err()
    );
    assert_eq!(
        reg.resolve_module_external_only("mainmod", Some(dir_str))?
            .call(),
        101
    );
    assert_eq!(
        reg.resolve_module_external_only("MAINMOD", Some(dir_str))?
            .call(),
        101
    );
    let _ignored = reg.apply_preload_list(
        Some("$PWD/nonexistent_pwd_mod:${PWD}/nonexistent_pwd_mod2:pre_a"),
        Some(dir_str),
        SymbolVisibilityScope::Local,
    );
    assert_eq!(
        reg.resolve_module_external_only("ent1", Some(dir_str))?
            .call(),
        11
    );

    {
        let _serial = lock_global_reg();
        with_module_registry(DynamicModuleRegistry::clear_all);
        assert_eq!(
            resolve_dynamic_module_external_only("mainmod", Some(dir_str))?.call(),
            101
        );
        with_module_registry(DynamicModuleRegistry::clear_all);
    }
    Ok(())
}

/// Exercises global registry wrapper functions (`register_containment_rule_global`, `apply_env_preloads`).
///
/// # Arguments
///
/// * `dir_str` - Test `&str` dir str argument.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn verify_global_registry_wrappers(dir_str: &str) {
    use coblang_dynload::{
        ContainedVisibility, DynamicModuleRegistry, ResolvedEntrySymbol, SymbolVisibilityScope,
        apply_env_preloads, canonical_owner_for_target, clear_dynamic_module_registry,
        lookup_registered_code_ptr, register_containment_rule_global, register_entry_owner_global,
        register_in_binary_module, resolve_dynamic_module_for_caller, with_module_registry,
    };

    let _serial = lock_global_reg();

    let empty_vec: Vec<String> = Vec::new();
    let alias_addr = (raw_c_0 as *const ()).expose_provenance();
    let cob_sym = ResolvedEntrySymbol::from_cobol_in_binary(
        inbin_zero_fn,
        Some(alias_addr),
        Some(inbin_cancel_hook),
    );
    with_module_registry(DynamicModuleRegistry::clear_all);
    register_containment_rule_global("G_CHILD", Some("G_ROOT"), ContainedVisibility::Common);
    register_entry_owner_global("G_ENT", "G_CHILD");
    assert_eq!(canonical_owner_for_target("g_ent"), "G_CHILD");
    register_in_binary_module("G_CHILD", cob_sym);
    assert!(lookup_registered_code_ptr(alias_addr).is_some());
    let g_failed = apply_env_preloads(Some("pre_a"), Some(dir_str), SymbolVisibilityScope::Local);
    assert_eq!(g_failed, empty_vec);
    assert!(resolve_dynamic_module_for_caller("G_CHILD", Some("G_ROOT"), None).is_ok());
    clear_dynamic_module_registry();
    with_module_registry(DynamicModuleRegistry::clear_all);
}

/// Exercises Windows drive-letter path splitting, `.dll` candidate ordering, and `ProcessTreeGuard`.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn windows_drive_path_splitting_dll_candidates_and_sandbox() -> Result<()> {
    use coblang_common::TargetOsFamily;
    use coblang_dynload::{
        ProcessTreeGuard, candidate_library_filenames_for_os, configure_isolated_command,
        send_group_sigkill_for_pid, split_cobol_search_path_list,
    };

    let split = split_cobol_search_path_list(
        r"C:\cob\mods;D:/cob/libs:E:\more${PATHSEP}/unix/dir:$PATHSEP",
    );
    assert_eq!(
        split,
        vec![
            PathBuf::from(r"C:\cob\mods"),
            PathBuf::from("D:/cob/libs"),
            PathBuf::from(r"E:\more"),
            PathBuf::from("/unix/dir"),
        ]
    );
    assert_eq!(
        split_cobol_search_path_list("   ; : "),
        Vec::<PathBuf>::new()
    );
    assert_eq!(
        split_cobol_search_path_list("ab:1:/x:C:rel:D:"),
        vec![
            PathBuf::from("ab"),
            PathBuf::from("1"),
            PathBuf::from("/x"),
            PathBuf::from("C"),
            PathBuf::from("rel"),
            PathBuf::from("D"),
        ]
    );

    let win_cands = candidate_library_filenames_for_os("MOD1", TargetOsFamily::Windows);
    assert_eq!(win_cands.first().map(String::as_str), Some("MOD1.dll"));
    let unix_cands = candidate_library_filenames_for_os("mod1", TargetOsFamily::Linux);
    assert_eq!(unix_cands.first().map(String::as_str), Some("mod1.dylib"));

    send_group_sigkill_for_pid(0);
    send_group_sigkill_for_pid(1);
    send_group_sigkill_for_pid(u32::MAX);

    #[cfg(unix)]
    let mut cmd = {
        let mut c = Command::new("/bin/sleep");
        c.arg("10");
        c
    };
    #[cfg(windows)]
    let mut cmd = {
        let mut c = Command::new("cmd");
        c.args(["/C", "ping", "-n", "5", "127.0.0.1"]);
        c
    };
    configure_isolated_command(&mut cmd);
    let mut child = coblang_dynload::spawn_command_retrying_busy(&mut cmd)?;
    let guard = ProcessTreeGuard::attach(&child);
    assert_ne!(guard.child_pid(), 0);
    guard.kill_tree(&mut child);
    let _ignored = child.wait();

    let mut missing_cmd = Command::new("/nonexistent/coblang_dynload_missing_bin_xyz");
    assert!(coblang_dynload::spawn_command_retrying_busy(&mut missing_cmd).is_err());

    let mut transient_calls = 0_u32;
    let mut recovered_child =
        coblang_dynload::retry_spawn_on_executable_busy(3, std::time::Duration::ZERO, &mut || {
            transient_calls += 1;
            if transient_calls < 3 {
                Err(std::io::Error::from(std::io::ErrorKind::ExecutableFileBusy))
            } else {
                #[cfg(unix)]
                let mut ok_cmd = Command::new("true");
                #[cfg(windows)]
                let mut ok_cmd = {
                    let mut c = Command::new("cmd");
                    c.args(["/C", "exit", "0"]);
                    c
                };
                ok_cmd.spawn()
            }
        })?;
    let _ignored = recovered_child.wait();
    assert_eq!(transient_calls, 3);

    let mut exhausted_calls = 0_u32;
    let exhausted =
        coblang_dynload::retry_spawn_on_executable_busy(2, std::time::Duration::ZERO, &mut || {
            exhausted_calls += 1;
            Err(std::io::Error::from(std::io::ErrorKind::ExecutableFileBusy))
        });
    assert_eq!(
        exhausted.err().map(|e| e.kind()),
        Some(std::io::ErrorKind::ExecutableFileBusy)
    );
    assert_eq!(exhausted_calls, 3);
    assert_eq!(coblang_dynload::ETXTBSY_MAX_RETRIES, 50);
    assert_eq!(coblang_dynload::ETXTBSY_BACKOFF_MS, 2);
    Ok(())
}

/// Verifies [`coblang_dynload::ModuleVisibilityTracker`] state transitions and `Local` vs `Global` DSO symbol isolation.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn module_visibility_tracker_and_local_vs_global_dso_isolation() -> Result<()> {
    use coblang_dynload::{
        ModuleVisibilityTracker, SymbolVisibilityScope, open_shared_object_with_scope,
    };

    let mut tracker = ModuleVisibilityTracker::new();
    // Already-loaded modules (e.g. `.exe` or startup DLL) opened as `Local` remain globally visible.
    tracker.record_open(0x1000, true, SymbolVisibilityScope::Local);
    assert!(tracker.is_globally_visible(0x1000));

    // Freshly loaded `Local` module is excluded from global scans until promoted or closed.
    tracker.record_open(0x2000, false, SymbolVisibilityScope::Local);
    assert!(!tracker.is_globally_visible(0x2000));
    tracker.record_close(0x2000, true);
    assert!(!tracker.is_globally_visible(0x2000));
    tracker.record_close(0x2000, false);
    assert!(tracker.is_globally_visible(0x2000));

    // Promotion from `Local` -> `Global` keeps the module globally visible even after subsequent `Local` opens.
    tracker.record_open(0x3000, false, SymbolVisibilityScope::Local);
    assert!(!tracker.is_globally_visible(0x3000));
    tracker.record_open(0x3000, true, SymbolVisibilityScope::Global);
    assert!(tracker.is_globally_visible(0x3000));
    tracker.record_open(0x3000, false, SymbolVisibilityScope::Local);
    assert!(tracker.is_globally_visible(0x3000));
    tracker.record_close(0x3000, false);

    // End-to-end native DSO check: `Local` C-alias symbol does not leak into `resolve_in_current_process`,
    // whereas `preload_global_library` (`Global`) does.
    let dir = make_scratch_dir()?;
    let ext = if cfg!(windows) {
        "dll"
    } else if cfg!(target_os = "macos") {
        "dylib"
    } else {
        "so"
    };
    let local_lib = dir.join(format!("vis_local.{ext}"));
    compile_c_shared(
        &dir,
        "vis_local",
        "int __coblang_prog_VIS_40_LOCAL(void) { return 31; }\nint vis_local_c_alias(void) { return 31; }\n",
        &local_lib,
    )?;
    let (h_loc1, sym_loc) = load_module_from_file(&local_lib, "VIS@LOCAL")?;
    assert_eq!(sym_loc.call(), 31);
    assert!(resolve_in_current_process("vis_local_c_alias").is_none());
    let (h_loc2, _) = load_module_from_file(&local_lib, "VIS@LOCAL")?;
    drop(h_loc2);
    assert!(resolve_in_current_process("vis_local_c_alias").is_none());
    drop(h_loc1);

    let global_lib = dir.join(format!("vis_global.{ext}"));
    compile_c_shared(
        &dir,
        "vis_global",
        "int vis_global_c_sym_77(void) { return 77; }\n",
        &global_lib,
    )?;
    let _h_glob = open_shared_object_with_scope(&global_lib, SymbolVisibilityScope::Global)?;
    let resolved_glob = resolve_in_current_process("vis_global_c_sym_77");
    assert!(resolved_glob.is_some());
    if let Some((_hg, entry)) = resolved_glob {
        assert_eq!(entry.call(), 77);
    }
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Host module loader callback used by [`wasm_table_pointer_and_host_loader_hooks`].
///
/// # Arguments
///
/// * `name` - Requested COBOL module name.
fn sample_wasm_host_loader(name: &str) -> Option<coblang_dynload::ResolvedEntrySymbol> {
    (name.eq_ignore_ascii_case("WASM_HOST_MOD"))
        .then(|| coblang_dynload::ResolvedEntrySymbol::from_fn(inbin_zero_fn))
}

/// Verifies WebAssembly `__indirect_function_table` code-address bounds (`>= 1`), `.wasm` candidate filenames, and host module loader hooks.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn wasm_table_pointer_and_host_loader_hooks() -> Result<()> {
    use coblang_common::TargetOsFamily;
    use coblang_dynload::{
        candidate_library_filenames_for_os, is_plausible_code_address,
        query_wasm_host_module_loader, register_wasm_host_module_loader,
        resolve_in_current_process,
    };

    assert!(!is_plausible_code_address(0, true));
    assert!(is_plausible_code_address(1, true));
    assert!(is_plausible_code_address(2, true));
    assert!(!is_plausible_code_address(0, false));
    assert!(!is_plausible_code_address(4095, false));
    assert!(is_plausible_code_address(4096, false));

    let wasm_cands = candidate_library_filenames_for_os("SUB1", TargetOsFamily::Wasi);
    assert_eq!(
        wasm_cands,
        vec![
            String::from("SUB1.wasm"),
            String::from("libSUB1.wasm"),
            String::from("sub1.wasm"),
            String::from("libsub1.wasm"),
        ]
    );

    register_wasm_host_module_loader(Some(sample_wasm_host_loader));
    assert!(query_wasm_host_module_loader("OTHER_MOD").is_none());
    let loaded = resolve_in_current_process("WASM_HOST_MOD");
    assert!(loaded.is_some());
    if let Some((handle, entry)) = loaded {
        assert_eq!(entry.call(), 41);
        drop(handle);
    }
    register_wasm_host_module_loader(None);
    assert!(query_wasm_host_module_loader("WASM_HOST_MOD").is_none());
    core::hint::black_box(Ok(()))
}

/// Uniform `CobolThunkFn` summing 64-bit argument words without 32-bit truncation (`Phase G7`).
///
/// # Arguments
///
/// * `param_count` - Number of `u64` words in `param_words`.
/// * `param_words` - Pointer to `param_count` 64-bit argument words.
///
/// # Safety
///
/// When `param_count > 0` and `!param_words.is_null()`, `param_words` must reference `param_count` readable `u64` words.
#[expect(
    unsafe_code,
    reason = "Reads `n` validated `u64` words supplied by `call_with_u64_args`."
)]
unsafe extern "C" fn sum_u64_thunk(param_count: i32, param_words: *const u64) -> i64 {
    let n = usize::try_from(param_count).unwrap_or(0);
    if n == 0 || param_words.is_null() {
        return 0;
    }
    // SAFETY: Caller supplies `n` readable `u64` elements at `param_words`.
    let slice = unsafe { core::slice::from_raw_parts(param_words, n) };
    let mut acc = 0_u64;
    for &w in slice {
        acc = acc.wrapping_add(w);
    }
    acc.cast_signed()
}

/// Verifies `RwLock` read probing, `entry_owners` hidden-entry diagnostics, and 64-bit `call_with_u64_args` (`Phase G7`).
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn phase_g7_rwlock_entry_owners_and_u64_thunk_forwarding() -> Result<()> {
    use coblang_dynload::{
        ContainedVisibility, DynamicModuleRegistry, ResolvedEntrySymbol,
        is_entry_point_missing_error, with_module_registry_read,
    };

    let mut reg = DynamicModuleRegistry::new();
    reg.register_containment_rule("PRIVCHILD", Some("OUTERROOT"), ContainedVisibility::Private);
    reg.register_entry_owner("PRIVALTENT", "PRIVCHILD");
    if let Some(Err(err_alt)) = reg.try_resolve_cached_for_caller("PRIVALTENT", Some("OUTERROOT")) {
        assert!(is_entry_point_missing_error(&err_alt));
    } else {
        return Err(CoblangError::DynamicModuleLoad {
            module_name: String::from("PRIVALTENT"),
            searched_paths: String::new(),
            message: String::from("expected hidden alternate entry error"),
        });
    }
    assert!(reg.try_resolve_cached_for_caller("   ", None).is_some());

    let _ignored =
        with_module_registry_read(|r| r.try_resolve_cached_for_caller("NO_SUCH_G7", None));

    let sym = ResolvedEntrySymbol::from_thunk(inbin_zero_fn, sum_u64_thunk, None);
    let hi_word: u64 = 0x0123_4567_89AB_CDEF;
    #[expect(
        unsafe_code,
        reason = "Exercises `call_with_u64_args` and `call_cobol_or_c_u64` with full 64-bit words."
    )]
    // SAFETY: `sym` wraps `sum_u64_thunk`, which safely reads `&[u64]`.
    unsafe {
        assert_eq!(
            sym.call_with_u64_args(&[hi_word, 1])?,
            (hi_word + 1).cast_signed()
        );
        assert_eq!(sym.call_cobol_or_c_u64(&[hi_word])?, hi_word.cast_signed());
    }
    Ok(())
}

/// Covers subdirectory-staged `.wasm` module gating, activation, static TU code-ptr lookup, and logical in-process cancel.
///
/// # Errors
///
/// Returns `CoblangError` if temporary filesystem setup fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn subdir_wasm_activation_and_logical_in_process_cancel_coverage() -> Result<()> {
    use coblang_dynload::{
        CancelOutcome, DynamicModuleRegistry, ResolvedEntrySymbol, lookup_registered_code_ptr,
        lookup_static_tu_code_ptr, register_static_tu_entry,
    };

    let _guard = lock_global_reg();
    let dir = make_scratch_dir()?;
    let missing_dir = dir.join("missing_search_dir");
    let sub_dir = dir.join("sub_dir");
    let static_dir = dir.join("static_dir");
    let override_dir = dir.join("override_top");
    fs::create_dir_all(&sub_dir)?;
    fs::create_dir_all(&static_dir)?;
    fs::create_dir_all(&override_dir)?;

    let wasm_hdr = b"\0asm\x01\x00\x00\x00";
    fs::write(sub_dir.join("WASM_SUB.wasm"), wasm_hdr)?;
    fs::write(sub_dir.join("ENV_OVERRIDE_SUB.wasm"), wasm_hdr)?;
    fs::write(override_dir.join("ENV_OVERRIDE_SUB.wasm"), wasm_hdr)?;
    fs::write(dir.join("TOP_WASM.wasm"), wasm_hdr)?;
    fs::write(dir.join("plain_note.txt"), b"note")?;
    fs::write(static_dir.join("STATIC_SUB_77.wasm"), wasm_hdr)?;

    let sym = ResolvedEntrySymbol::from_cobol_in_binary(inbin_zero_fn, Some(0xBEEF_7701), None);
    register_static_tu_entry("STATIC_SUB_77", sym);
    assert!(lookup_static_tu_code_ptr(0).is_none());
    assert!(lookup_static_tu_code_ptr(0xDEAD_FFFF).is_none());
    assert_eq!(
        lookup_registered_code_ptr(0xBEEF_7701).map(|(_, n)| n),
        Some(String::from("STATIC_SUB_77"))
    );
    assert_eq!(
        lookup_static_tu_code_ptr(sym.as_fn_ptr().expose_provenance()).map(|(_, n)| n),
        Some(String::from("STATIC_SUB_77"))
    );

    let mut reg = DynamicModuleRegistry::new();
    reg.set_extra_search_dirs(vec![missing_dir, dir.clone()]);
    reg.register_in_binary("WASM_SUB", sym);
    reg.register_in_binary("ENV_OVERRIDE_SUB", sym);
    reg.register_in_binary("TOP_WASM", sym);

    assert!(
        reg.resolve_module_for_caller("WASM_SUB", None, None)
            .is_err()
    );
    assert!(
        reg.resolve_module_for_caller("TOP_WASM", None, None)
            .is_ok()
    );
    let override_str = override_dir.to_string_lossy().into_owned();
    assert!(
        reg.resolve_module_for_caller("ENV_OVERRIDE_SUB", None, Some(&override_str))
            .is_ok()
    );
    assert!(
        reg.try_activate_subdir_in_binary_module("/", None)
            .is_none()
    );
    assert!(
        reg.resolve_module_for_caller("missing_sub/WASM_SUB", None, None)
            .is_err()
    );
    assert!(
        reg.resolve_module_for_caller("sub_dir/WASM_SUB", None, None)
            .is_ok()
    );
    assert!(
        reg.resolve_module_for_caller("WASM_SUB", None, None)
            .is_ok()
    );
    assert!(
        reg.resolve_module_for_caller("STATIC_SUB_77", None, None)
            .is_err()
    );
    register_static_tu_entry(
        "STATIC_NONSUB_77",
        ResolvedEntrySymbol::from_cobol_in_binary(inbin_zero_fn, Some(0xBEEF_7702), None),
    );
    assert!(
        reg.resolve_module_for_caller("STATIC_NONSUB_77", None, None)
            .is_err()
    );
    assert!(
        reg.try_activate_subdir_in_binary_module("static_dir/STATIC_SUB_77", None)
            .is_some()
    );
    let proc_sym = if cfg!(windows) {
        "GetCurrentProcessId"
    } else {
        "getpid"
    };
    assert_eq!(
        reg.cancel_module_with_policy(proc_sym, false),
        CancelOutcome::NotActive
    );

    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}
