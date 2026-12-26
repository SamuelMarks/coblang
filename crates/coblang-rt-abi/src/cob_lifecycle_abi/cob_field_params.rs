//! Cohesive `cob_field_params` submodule for `cob_lifecycle_abi`.

use super::call_resolution_abi::{
    handle_unresolved_call_invoke, report_unhandled_fatal_ec, sync_any_numeric_writebacks,
    unpack_call_meta,
};

use super::runtime_context::{c_str_or_empty, split_caller_and_loc};

use super::signals_and_wasm_unwind::is_unresolved_entry_point_for_target;

use super::watch_and_gpi::store_numeric_edited_in_place;

use super::{
    ActiveModuleFrame, CallExceptionClause, CallerFramePushState, DecodedCallArgs,
    HostStderrWriter, ScalarParamAttr, UNCONSUMED_C_CALLEE_CP, cob_call_params, cob_init_c_abi,
    coblang_rt_current_narg, current_m12_module_id, current_runtime_file_line,
    ensure_env_preloads_loaded, is_program_currently_active, record_signal_stmt_location,
    should_exit_on_unhandled_call_error, with_c_abi_state,
};

use crate::cob_types::{
    COB_FLAG_HAVE_SIGN, COB_FLAG_JUSTIFIED, COB_FLAG_REAL_BINARY, COB_TYPE_NUMERIC_BINARY,
    COB_TYPE_NUMERIC_COMP5, COB_TYPE_NUMERIC_EDITED, CobFieldAttr, cob_attr_to_move_desc,
    is_numeric_cob_type,
};

use crate::{coblang_rt_enter_call, coblang_rt_leave_call};

use coblang_decimal::{FixedDecimal, HighOrderPolicy, RoundingMode};

use coblang_dynload::{
    ResolvedTargetKind, lookup_registered_code_ptr, resolve_dynamic_module_external_only,
    resolve_dynamic_module_for_caller,
};

use coblang_pic::{decode_numeric_field, store_decimal_to_field};

use coblang_rt_core::exceptions::ExceptionCode;

use coblang_rt_core::with_global_runtime;

use std::ffi::{c_char, c_void};

use std::io::Write;

use std::sync::atomic::Ordering;

/// Reports an invalid `CALL` to a `PROCEDURE DIVISION CHAINING` program and returns `-1` (or exits).
///
/// # Arguments
///
/// * `caller_push` - Whether a synthetic caller frame was pushed onto `module_stack`.
pub(super) fn handle_chaining_call_invoke(caller_push: CallerFramePushState) -> i32 {
    caller_push.pop_if_pushed();
    if let Some(loc) = current_runtime_file_line() {
        let _ignored = writeln!(
            HostStderrWriter,
            "libcob: {loc}: error: CALL of program with CHAINING clause"
        );
    } else {
        let _ignored = writeln!(
            HostStderrWriter,
            "libcob: error: CALL of program with CHAINING clause"
        );
    }
    let _ignored = HostStderrWriter.flush();
    if should_exit_on_unhandled_call_error() {
        crate::exit_process_flushing_coverage(1);
    }
    -1
}

/// Unified Milestone M11 `CALL` runtime dispatcher supporting static COBOL subprograms, dynamic
/// identifier/literal modules, `PROGRAM-POINTER` targets, companion C functions, and `CBL_*`/`C$*` built-ins.
///
/// # Arguments
///
/// * `caller_cstr` - Nullable NUL-terminated caller `PROGRAM-ID` string.
/// * `target_ptr` - Target name byte buffer (when `target_len_or_mode >= 0`) or raw code pointer (`-1`/`-2`).
/// * `target_len_or_mode` - `>= 0` name byte length, `-1` `PROGRAM-POINTER`, or `-2` static code pointer.
/// * `flags` - Bit `0`: caller has `ON EXCEPTION`; Bit `1`: preserve caller `RETURN-CODE` (`RETURNING OMITTED`).
/// * `argc` - Number of `CALL USING` arguments.
/// * `packed_meta` - Pointer to `2 * argc` `u64` words `[ptr_0, meta_0, ...]`, or null when `argc == 0`.
/// * `out_rc` - Optional out-pointer receiving the callee `i32` return value.
///
/// # Safety
///
/// Non-null pointers must uphold the lifetimes and ABI contracts of the invoked callee and `packed_meta`.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `coblang_rt_call_invoke` C-ABI entrypoint with full null guards."
)]
pub unsafe extern "C" fn coblang_rt_call_invoke(
    caller_cstr: *const c_char,
    target_ptr: *const u8,
    target_len_or_mode: i64,
    flags: i32,
    argc: usize,
    packed_meta: *const u64,
    out_rc: *mut i32,
) -> i32 {
    ensure_env_preloads_loaded();
    crate::cob_builtins_abi::ensure_all_runtime_builtins_registered();
    let on_exception = CallExceptionClause::from_bool((flags & 1) != 0);
    let preserve_rc = (flags & 2) != 0;
    let external_only = (flags & 4) != 0;
    let saved_rc = with_global_runtime(|rt| rt.return_code());
    // SAFETY: Nullable `caller_cstr` handled by `c_str_or_empty`.
    let raw_caller = unsafe { c_str_or_empty(caller_cstr) };
    let (caller_name, site_file, site_line, site_proc) = split_caller_and_loc(&raw_caller);
    if site_line == 0
        && let Some(loc) = current_runtime_file_line()
    {
        record_signal_stmt_location(&loc);
    }
    // SAFETY: Caller guarantees `packed_meta` has `2 * argc` `u64` words when non-null.
    let decoded = unsafe { unpack_call_meta(argc, packed_meta) };
    let root_cli_narg = with_global_runtime(|rt| rt.args().len().saturating_sub(1));
    let caller_push =
        push_or_update_caller_frame(&caller_name, &site_file, site_line, root_cli_narg);

    let resolved: Result<(coblang_dynload::ResolvedEntrySymbol, String), (String, bool)> =
        if let Ok(name_len) = usize::try_from(target_len_or_mode) {
            let target_name = decode_and_warn_call_target(target_ptr, name_len);
            if let Some(v_rc) = crate::fileio_abi::try_dispatch_vfile_from_call_invoke(
                &target_name,
                &decoded.c_arg_words,
            ) {
                finalize_call_invoke(v_rc, saved_rc, preserve_rc, caller_push, out_rc);
                return 0;
            }
            let builtin_words: Vec<usize> = decoded
                .c_arg_words
                .iter()
                .copied()
                .map(super::call_resolution_abi::u64_to_target_usize)
                .collect();
            // SAFETY: `decoded` slices match caller-supplied argument descriptors and passing modes.
            if let Some(b_rc) = unsafe {
                crate::cob_builtins_abi::dispatch_builtin_from_call_invoke(
                    &target_name,
                    &builtin_words,
                    &decoded.frame_ptrs,
                    &decoded.sizes,
                    &decoded.be_flags,
                    &decoded.constants,
                )
            } {
                finalize_call_invoke(b_rc, saved_rc, preserve_rc, caller_push, out_rc);
                return 0;
            }
            let caller_opt = (!caller_name.is_empty()).then_some(caller_name.as_str());
            resolve_dynamic_cached(target_name, caller_opt, external_only)
        } else if target_ptr.is_null() {
            Err((String::new(), false))
        } else if let Some(pair) = lookup_registered_code_ptr(target_ptr.expose_provenance()) {
            Ok(pair)
        } else {
            // SAFETY: Mode `-1`/`-2` supplies a candidate C-ABI code pointer.
            unsafe { coblang_dynload::ResolvedEntrySymbol::from_raw_code_ptr(target_ptr) }
                .map(|e| (e, String::from("PTR")))
                .ok_or_else(|| (String::new(), false))
        };

    let (entry, invoked_label) = match resolved {
        Ok(pair) => pair,
        Err((missing, is_entry_missing)) => {
            return handle_unresolved_call_invoke(
                &missing,
                is_entry_missing,
                on_exception,
                caller_push,
                (&caller_name, &site_file, site_line, &site_proc),
            );
        }
    };
    if entry.has_chaining() {
        return handle_chaining_call_invoke(caller_push);
    }
    if entry.is_nonrec_initial() && is_program_currently_active(&invoked_label) {
        return reject_recursive_initial_call(on_exception, caller_push);
    }

    // SAFETY: Validated `entry` and `decoded` parameter buffers matching target C/COBOL ABI.
    unsafe { execute_resolved_call_frame(&entry, invoked_label, decoded) }.map_or_else(
        |_| {
            caller_push.pop_if_pushed();
            with_global_runtime(|rt| {
                rt.exceptions_mut()
                    .raise_code(ExceptionCode::EcProgramNotFound);
            });
            -1
        },
        |rc| {
            finalize_call_invoke(rc, saved_rc, preserve_rc, caller_push, out_rc);
            0
        },
    )
}

/// Pushes a synthetic root caller frame or updates the active frame's call-site location.
///
/// # Arguments
///
/// * `caller_name` - Caller `PROGRAM-ID` (`""` when unknown).
/// * `site_file` - Call-site source filename.
/// * `site_line` - Call-site 1-based line (`0` when unavailable).
/// * `root_cli_narg` - Root CLI parameter count.
pub(super) fn push_or_update_caller_frame(
    caller_name: &str,
    site_file: &str,
    site_line: u32,
    root_cli_narg: usize,
) -> CallerFramePushState {
    with_c_abi_state(|st| {
        st.last_cobol_return = None;
        st.last_raw_ret64 = 0;
        if st.module_stack.is_empty() && !caller_name.is_empty() {
            let synth_n = if st.is_c_host_active() {
                usize::try_from(cob_call_params.load(Ordering::SeqCst).max(0)).unwrap_or(0)
            } else {
                root_cli_narg
            };
            st.module_stack.push(ActiveModuleFrame {
                module_name: caller_name.to_owned(),
                source_file: site_file.to_owned(),
                line: site_line,
                param_ptrs: vec![0; synth_n],
                param_sizes: vec![0; synth_n],
                ..ActiveModuleFrame::default()
            });
            CallerFramePushState::PushedSyntheticRoot
        } else {
            if let Some(top) = st.module_stack.last_mut()
                && site_line > 0
            {
                site_file.clone_into(&mut top.source_file);
                top.line = site_line;
            }
            CallerFramePushState::UpdatedExisting
        }
    })
}

/// Raises or reports `EC-PROGRAM-RECURSIVE-CALL` when a non-recursive `INITIAL` program is active.
///
/// # Arguments
///
/// * `on_exception` - Whether caller supplied `ON EXCEPTION`.
/// * `caller_push` - Whether a synthetic caller frame was pushed onto `module_stack`.
pub(super) fn reject_recursive_initial_call(
    on_exception: CallExceptionClause,
    caller_push: CallerFramePushState,
) -> i32 {
    caller_push.pop_if_pushed();
    if on_exception.is_present() {
        with_global_runtime(|rt| {
            rt.exceptions_mut()
                .raise_code(ExceptionCode::EcProgramRecursiveCall);
        });
        return -1;
    }
    report_unhandled_fatal_ec(ExceptionCode::EcProgramRecursiveCall);
    -1
}

/// Decodes dynamic `CALL` target bytes `target_ptr[..name_len]`, emitting `GnuCOBOL`'s runtime
/// leading-space omission warning (`0166`) when leading spaces precede a non-empty name.
///
/// # Arguments
///
/// * `target_ptr` - Target identifier byte buffer pointer.
/// * `name_len` - Byte length of `target_ptr`.
#[must_use]
#[expect(
    unsafe_code,
    reason = "Reads validated `target_ptr[..name_len]` slice."
)]
pub(super) fn decode_and_warn_call_target(target_ptr: *const u8, name_len: usize) -> String {
    if name_len == 0 || target_ptr.is_null() {
        return String::new();
    }
    // SAFETY: Caller validated `name_len > 0` and non-null `target_ptr`.
    let raw = unsafe { core::slice::from_raw_parts(target_ptr, name_len) };
    let nul_cut = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    let head = raw.get(..nul_cut).unwrap_or(&[]);
    if head == [0x91] {
        return String::from("__COBLANG_X91__");
    }
    let lossy = String::from_utf8_lossy(head);
    let rtrimmed = lossy.trim_end_matches(' ');
    let trimmed = rtrimmed.trim_start_matches(' ');
    if !trimmed.is_empty()
        && rtrimmed.starts_with(' ')
        && !crate::rt_pal::rt_env_is_set("COB_DISABLE_WARNINGS")
    {
        if let Some(loc) = current_runtime_file_line() {
            let _ignored = writeln!(
                HostStderrWriter,
                "libcob: {loc}: warning: '{rtrimmed}' literal includes leading spaces which are omitted"
            );
        } else {
            let _ignored = writeln!(
                HostStderrWriter,
                "libcob: warning: '{rtrimmed}' literal includes leading spaces which are omitted"
            );
        }
        let _ignored = HostStderrWriter.flush();
    }
    trimmed.to_owned()
}

/// Expands 64-bit numeric `BY VALUE SIZE 8` companion-C scalar arguments into `(lo32, hi32)` 32-bit
/// machine-word pairs on native `ILP32` targets (`cdecl` on `i686`, even-aligned `AAPCS` on `arm`).
///
/// # Arguments
///
/// * `words` - Unpacked 64-bit `c_arg_words`.
/// * `sizes` - Per-parameter byte widths.
/// * `constants` - Per-parameter `const_kind` flags (`(kind & 0x03) == 2` designates `BY VALUE`).
/// * `attrs` - Per-parameter [`ScalarParamAttr`] descriptors.
#[cfg(all(target_pointer_width = "32", not(target_family = "wasm")))]
pub(super) fn expand_ilp32_companion_c_words(
    words: &[u64],
    sizes: &[usize],
    constants: &[u8],
    attrs: &[ScalarParamAttr],
) -> Vec<u64> {
    let mut out = Vec::with_capacity(words.len().saturating_mul(2));
    for (idx, &w) in words.iter().enumerate() {
        let is_val8 = (constants.get(idx).copied().unwrap_or(0) & 0x03) == 2
            && sizes.get(idx).copied().unwrap_or(0) == 8
            && attrs
                .get(idx)
                .is_some_and(|a| is_numeric_cob_type(a.field_type));
        if is_val8 {
            #[cfg(target_arch = "arm")]
            if out.len() % 2 == 1 {
                out.push(0);
            }
            #[cfg(target_endian = "little")]
            {
                out.push(w & 0xFFFF_FFFF);
                out.push(w >> 32);
            }
            #[cfg(target_endian = "big")]
            {
                out.push(w >> 32);
                out.push(w & 0xFFFF_FFFF);
            }
        } else {
            out.push(w);
        }
    }
    out
}

/// Pushes an [`ActiveModuleFrame`], invokes `entry`, pops the frame, and returns the 32-bit return code.
///
/// # Arguments
///
/// * `entry` - Resolved COBOL or C entrypoint.
/// * `invoked_label` - Invoked module / `ENTRY` identifier.
/// * `decoded` - Unpacked call arguments and frame-owned buffers.
///
/// # Errors
///
/// Returns [`coblang_common::CoblangError::DynamicModuleLoad`] if a companion C call exceeds supported arity.
///
/// # Safety
///
/// Caller guarantees `decoded.c_arg_words` satisfy `entry`'s ABI contract.
#[expect(
    unsafe_code,
    reason = "Dispatches validated `ResolvedEntrySymbol` with active frame."
)]
pub(super) unsafe fn execute_resolved_call_frame(
    entry: &coblang_dynload::ResolvedEntrySymbol,
    invoked_label: String,
    decoded: DecodedCallArgs,
) -> coblang_common::Result<i32> {
    let n_i32 = i32::try_from(decoded.frame_ptrs.len()).unwrap_or(0);
    let prev_cp = cob_call_params.swap(n_i32, Ordering::SeqCst);
    let is_c_companion = entry.target_kind() == ResolvedTargetKind::CompanionC;
    #[cfg(all(target_pointer_width = "32", not(target_family = "wasm")))]
    let c_words = if is_c_companion {
        expand_ilp32_companion_c_words(
            &decoded.c_arg_words,
            &decoded.sizes,
            &decoded.constants,
            &decoded.attrs,
        )
    } else {
        decoded.c_arg_words
    };
    #[cfg(not(all(target_pointer_width = "32", not(target_family = "wasm"))))]
    let c_words = decoded.c_arg_words;
    let prev_unconsumed =
        UNCONSUMED_C_CALLEE_CP.swap(if is_c_companion { n_i32 } else { -1 }, Ordering::SeqCst);
    with_c_abi_state(|st| {
        st.module_stack.push(ActiveModuleFrame {
            module_name: invoked_label,
            param_ptrs: decoded.frame_ptrs,
            param_sizes: decoded.sizes,
            param_attrs: decoded.attrs,
            param_constants: decoded.constants,
            owned_by_val_bufs: decoded.owned_bufs,
            cobol_scalar_by_val: decoded.scalar_by_val,
            prev_call_params: prev_cp,
            ..ActiveModuleFrame::default()
        });
    });
    coblang_rt_enter_call();
    // SAFETY: Forwarded from caller preconditions.
    let call_res = unsafe {
        if is_c_companion {
            crate::cob_builtins_abi::sync_hosted_errno_before_c_call();
            let res = entry.call_with_u64_args(&c_words);
            crate::cob_builtins_abi::sync_hosted_errno_after_c_call();
            res
        } else {
            entry.call_cobol_or_c_u64(&c_words)
        }
    };
    UNCONSUMED_C_CALLEE_CP.store(prev_unconsumed, Ordering::SeqCst);
    coblang_rt_leave_call();
    with_c_abi_state(|st| {
        if let Some(popped) = st.module_stack.pop() {
            cob_call_params.store(popped.prev_call_params, Ordering::SeqCst);
            sync_any_numeric_writebacks(&popped);
            sync_cob_file_bridge_assigns(&popped.param_ptrs, &popped.param_sizes);
        }
    });
    let ret64 = call_res?;
    with_c_abi_state(|st| {
        st.last_raw_ret64 = ret64.cast_unsigned();
    });
    let [b0, b1, b2, b3, ..] = ret64.to_le_bytes();
    Ok(i32::from_le_bytes([b0, b1, b2, b3]))
}

/// Synchronizes any `CobFile::assign` changes made by a C callee on `120`-byte `CobFile + CobX91FileBridge`
/// descriptors back into dynamic `ASSIGN` storage or the run-unit environment (`0030_call_using_file_name`).
///
/// # Arguments
///
/// * `param_ptrs` - Frame parameter pointer words.
/// * `param_sizes` - Frame parameter byte sizes.
#[expect(
    unsafe_code,
    reason = "Audited post-call synchronization of compiler-materialized `CobFile + CobX91FileBridge`."
)]
pub(super) fn sync_cob_file_bridge_assigns(param_ptrs: &[usize], param_sizes: &[usize]) {
    use coblang_rt_core::accept_env::EnvDisplayTarget;
    use coblang_rt_core::fileio_wire::{WireAssignKind, decode_file_connector_spec};

    let cf_sz = size_of::<crate::cob_types::CobFile>();
    let combined_sz = cf_sz.saturating_add(size_of::<crate::cob_builtins_abi::CobX91FileBridge>());
    for (&p, &sz) in param_ptrs.iter().zip(param_sizes.iter()) {
        if p == 0 || sz < combined_sz {
            continue;
        }
        // SAFETY: `sz >= combined_sz` compiler-emitted `CobFile` + `CobX91FileBridge` trailer.
        let (cob_file, bridge) = unsafe {
            let base = p as *const c_void;
            let tr = base
                .byte_add(cf_sz)
                .cast::<crate::cob_builtins_abi::CobX91FileBridge>();
            if core::ptr::read_unaligned(tr.cast::<u64>())
                != crate::cob_builtins_abi::COB_X91_FILE_BRIDGE_MAGIC
            {
                continue;
            }
            (
                core::ptr::read_unaligned(base.cast::<crate::cob_types::CobFile>()),
                core::ptr::read_unaligned(tr),
            )
        };
        if cob_file.assign.is_null() {
            continue;
        }
        // SAFETY: Non-null `cob_file.assign` points to an initialized `CobField`.
        let assign_fld = unsafe { core::ptr::read_unaligned(cob_file.assign) };
        if assign_fld.data.is_null() || assign_fld.size == 0 {
            continue;
        }
        // SAFETY: Non-null `assign_fld.data` holds `assign_fld.size` readable bytes.
        let assign_bytes =
            unsafe { core::slice::from_raw_parts(assign_fld.data.cast_const(), assign_fld.size) };
        let nul_end = assign_bytes
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(assign_bytes.len());
        let trimmed = String::from_utf8_lossy(assign_bytes.get(..nul_end).unwrap_or(&[]))
            .trim_end_matches(' ')
            .to_owned();
        if !bridge.dyn_ptr.is_null() && bridge.dyn_len > 0 {
            // SAFETY: Non-null `bridge.dyn_ptr` points to `bridge.dyn_len` writable bytes.
            let dst = unsafe {
                core::slice::from_raw_parts_mut(bridge.dyn_ptr.cast_mut(), bridge.dyn_len)
            };
            dst.fill(b' ');
            for (d, &s) in dst.iter_mut().zip(trimmed.as_bytes().iter()) {
                *d = s;
            }
        } else if !trimmed.is_empty() && !bridge.spec_ptr.is_null() && bridge.spec_len > 0 {
            // SAFETY: `bridge.spec_ptr[..bridge.spec_len]` is a compiler-emitted `FileConnectorWireSpec`.
            let spec_slice =
                unsafe { core::slice::from_raw_parts(bridge.spec_ptr, bridge.spec_len) };
            if let Ok(ws) = decode_file_connector_spec(spec_slice) {
                let env_key_opt = match ws.assign {
                    WireAssignKind::ExternalEnv(k) | WireAssignKind::EnvOrLiteral(k) => Some(k),
                    WireAssignKind::Literal(_)
                    | WireAssignKind::DynamicBuffer
                    | WireAssignKind::DisplayDevice
                    | WireAssignKind::KeyboardDevice => None,
                };
                if let Some(env_key) = env_key_opt {
                    with_global_runtime(|rt| {
                        rt.display_staging_mut().clear();
                        rt.display_staging_mut().push_raw(env_key.as_bytes());
                        rt.flush_display_to_env_target(EnvDisplayTarget::EnvironmentName);
                        rt.display_staging_mut().push_raw(trimmed.as_bytes());
                        rt.flush_display_to_env_target(EnvDisplayTarget::EnvironmentValue);
                    });
                }
            }
        }
    }
}

/// Restores caller stack frame and stores callee return code into `*out_rc` and `RETURN-CODE`.
///
/// # Arguments
///
/// * `rc` - Raw integer status returned by the callee.
/// * `saved_rc` - Caller's `RETURN-CODE` prior to invocation.
/// * `preserve_rc` - When `true`, restores `saved_rc` into `RETURN-CODE` (`CALL ... RETURNING` / UDF).
/// * `caller_push` - Whether a synthetic caller frame was pushed onto `module_stack`.
/// * `out_rc` - Optional output pointer receiving `rc`.
#[expect(
    unsafe_code,
    reason = "Audited write to validated optional `out_rc` pointer."
)]
pub(super) fn finalize_call_invoke(
    rc: i32,
    saved_rc: i32,
    preserve_rc: bool,
    caller_push: CallerFramePushState,
    out_rc: *mut i32,
) {
    caller_push.pop_if_pushed();
    if !out_rc.is_null() {
        // SAFETY: Validated non-null `out_rc`.
        unsafe {
            *out_rc = rc;
        }
    }
    with_global_runtime(|rt| {
        rt.set_return_code(if preserve_rc { saved_rc } else { rc });
    });
}

/// Resolves `target_name` via [`resolve_dynamic_module_for_caller`] (or external-only DSO lookup)
/// with negative lookup caching.
///
/// # Arguments
///
/// * `target_name` - Trimmed dynamic call target identifier.
/// * `caller_opt` - Optional enclosing caller `PROGRAM-ID` for nested visibility checks.
/// * `external_only` - When `true`, skips in-binary symbols (`0033` / `0034`).
///
/// # Errors
///
/// Returns `Err((target_name, is_entry_point_missing))` if `target_name` cannot be resolved.
pub(super) fn resolve_dynamic_cached(
    target_name: String,
    caller_opt: Option<&str>,
    external_only: bool,
) -> Result<(coblang_dynload::ResolvedEntrySymbol, String), (String, bool)> {
    let env_lib = crate::rt_pal::rt_env_var("COB_LIBRARY_PATH");
    if external_only {
        return resolve_dynamic_module_external_only(&target_name, env_lib.as_deref())
            .map(|e| (e, target_name.clone()))
            .map_err(|err| (target_name, is_unresolved_entry_point_for_target(&err)));
    }
    let cache_key = (
        target_name.clone(),
        caller_opt.map(str::to_owned),
        env_lib.clone(),
    );
    let known_missing = with_c_abi_state(|st| st.unresolved_cache.contains(&cache_key));
    if known_missing {
        return Err((target_name, false));
    }
    resolve_dynamic_module_for_caller(&target_name, caller_opt, env_lib.as_deref())
        .map(|e| {
            if target_name.contains(['/', '\\']) {
                with_c_abi_state(|st| st.unresolved_cache.clear());
            }
            (e, target_name.clone())
        })
        .map_err(|err| {
            let entry_missing = is_unresolved_entry_point_for_target(&err);
            if !entry_missing {
                with_c_abi_state(|st| {
                    let _ignored = st.unresolved_cache.insert(cache_key);
                });
            }
            (target_name, entry_missing)
        })
}

/// Pushes an [`ActiveModuleFrame`] prior to a static in-module COBOL `CALL` or C-ABI alias entry,
/// returning the caller's prior `RETURN-CODE`.
///
/// # Arguments
///
/// * `caller_cstr` - Nullable NUL-terminated caller `PROGRAM-ID` (`NULL` when entered via C-ABI alias).
/// * `target_cstr` - Nullable NUL-terminated target `PROGRAM-ID`.
/// * `argc` - Number of arguments.
/// * `packed_meta` - Interleaved `[ptr_word, meta_word, ...]` table (`2 * argc` `u64`s), or null.
///
/// # Safety
///
/// Non-null C strings must be NUL-terminated; non-null `packed_meta` must hold `2 * argc` `u64`s.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `coblang_rt_push_call_frame` C-ABI symbol with null guards."
)]
pub unsafe extern "C" fn coblang_rt_push_call_frame(
    caller_cstr: *const c_char,
    target_cstr: *const c_char,
    argc: usize,
    packed_meta: *const u64,
) -> i32 {
    let saved_rc = with_global_runtime(|rt| rt.return_code());
    // SAFETY: Nullable C strings handled by `c_str_or_empty`.
    let raw_caller = unsafe { c_str_or_empty(caller_cstr) };
    let (caller_name, site_file, site_line, _) = split_caller_and_loc(&raw_caller);
    // SAFETY: Nullable C strings handled by `c_str_or_empty`.
    let target_name = unsafe { c_str_or_empty(target_cstr) };
    // SAFETY: Caller guarantees `2 * argc` `u64`s when `packed_meta` is non-null.
    let mut decoded = unsafe { unpack_call_meta(argc, packed_meta) };

    // When entered from a C caller (`caller_cstr.is_null()`) with explicit `cob_call_params >= 0`,
    // honor the explicit count so trailing `OPTIONAL` parameters observe `IS OMITTED`.
    if caller_cstr.is_null() {
        if target_cstr.is_null() {
            verify_or_implicitly_init_for_c_entry();
        }
        let explicit_cp = cob_call_params.load(Ordering::SeqCst);
        let stale_c_cp = UNCONSUMED_C_CALLEE_CP.swap(-1, Ordering::SeqCst);
        if explicit_cp != stale_c_cp
            && let Ok(explicit_n) = usize::try_from(explicit_cp)
            && explicit_n < decoded.frame_ptrs.len()
        {
            decoded.frame_ptrs.truncate(explicit_n);
            decoded.scalar_by_val.truncate(explicit_n);
            decoded.sizes.truncate(explicit_n);
            decoded.attrs.truncate(explicit_n);
            decoded.constants.truncate(explicit_n);
        }
    }

    let eff_n = i32::try_from(decoded.frame_ptrs.len()).unwrap_or(0);
    let prev_cp = cob_call_params.swap(eff_n, Ordering::SeqCst);
    let root_cli_narg = with_global_runtime(|rt| rt.args().len().saturating_sub(1));
    with_c_abi_state(|st| {
        st.last_cobol_return = None;
        st.last_raw_ret64 = 0;
        let pushed_root = if st.module_stack.is_empty() && !caller_name.is_empty() {
            st.module_stack.push(ActiveModuleFrame {
                module_name: caller_name,
                source_file: site_file,
                line: site_line,
                param_ptrs: vec![0; root_cli_narg],
                param_sizes: vec![0; root_cli_narg],
                ..ActiveModuleFrame::default()
            });
            true
        } else {
            if let Some(top) = st.module_stack.last_mut()
                && site_line > 0
            {
                top.source_file = site_file;
                top.line = site_line;
            }
            false
        };
        st.module_stack.push(ActiveModuleFrame {
            module_name: target_name,
            param_ptrs: decoded.frame_ptrs,
            param_sizes: decoded.sizes,
            param_attrs: decoded.attrs,
            param_constants: decoded.constants,
            owned_by_val_bufs: decoded.owned_bufs,
            cobol_scalar_by_val: decoded.scalar_by_val,
            prev_call_params: prev_cp,
            pushed_root_caller: pushed_root,
            ..ActiveModuleFrame::default()
        });
    });
    saved_rc
}

/// Enforces `cob_init` (or runs implicit initialization under `-fimplicit-init`) when a C caller
/// invokes a COBOL entrypoint wrapper directly (`0118_call_in_from_c_with_init_missing_implicit`).
pub(super) fn verify_or_implicitly_init_for_c_entry() {
    if crate::is_run_unit_initialized() {
        return;
    }
    if crate::is_implicit_init_enabled() {
        #[expect(
            unsafe_code,
            reason = "Performs `-fimplicit-init` zero-arg `cob_init_c_abi(0, null)` initialization."
        )]
        // SAFETY: Passing `(0, null)` is explicitly supported by `cob_init_c_abi`.
        unsafe {
            cob_init_c_abi(0, core::ptr::null());
        }
        return;
    }
    let should_abort =
        with_c_abi_state(|st| st.stop_run_exit_enabled && st.module_stack.is_empty());
    if should_abort {
        let _ignored = writeln!(
            HostStderrWriter,
            "libcob: error: cob_init() has not been called"
        );
        let _ignored = HostStderrWriter.flush();
        crate::exit_process_flushing_coverage(1);
    }
}

/// Pops the active static `CALL` frame and returns the callee's `RETURN-CODE` (restoring `saved_rc`
/// when `preserve_rc != 0`).
///
/// # Arguments
///
/// * `saved_rc` - Caller's saved `RETURN-CODE` from [`coblang_rt_push_call_frame`].
/// * `preserve_rc` - Non-zero when `RETURNING OMITTED` preserves `saved_rc`.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `coblang_rt_pop_call_frame` C-ABI symbol."
)]
pub extern "C" fn coblang_rt_pop_call_frame(saved_rc: i32, preserve_rc: i32) -> i32 {
    let callee_rc = with_global_runtime(|rt| rt.return_code());
    let mut popped_frame = None;
    with_c_abi_state(|st| {
        if let Some(popped) = st.module_stack.pop() {
            cob_call_params.store(popped.prev_call_params, Ordering::SeqCst);
            if popped.pushed_root_caller {
                let _ignored = st.module_stack.pop();
            }
            popped_frame = Some(popped);
        }
    });
    if let Some(popped) = popped_frame.as_ref() {
        sync_any_numeric_writebacks(popped);
    }
    if preserve_rc != 0 {
        with_global_runtime(|rt| rt.set_return_code(saved_rc));
    }
    callee_rc
}

/// Copies `len` raw bytes from `src` to non-overlapping `dst` (`BY CONTENT` stack staging).
///
/// # Arguments
///
/// * `dst` - Destination byte buffer.
/// * `src` - Source byte buffer.
/// * `len` - Byte count to copy.
///
/// # Safety
///
/// When `len > 0` and both pointers are non-null, `src[..len]` and `dst[..len]` must be valid and non-overlapping.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `coblang_rt_raw_copy` C-ABI symbol with null guards."
)]
pub unsafe extern "C" fn coblang_rt_raw_copy(dst: *mut u8, src: *const u8, len: usize) {
    if len == 0 || dst.is_null() || src.is_null() {
        return;
    }
    let signed_len = len.cast_signed();
    if signed_len < 0 {
        let fill_n = signed_len.unsigned_abs();
        // SAFETY: Validated non-null `dst` (`fill_n` bytes) and `src` (`1` fill byte).
        unsafe {
            let fill_byte = *src;
            core::slice::from_raw_parts_mut(dst, fill_n).fill(fill_byte);
        }
        return;
    }
    // SAFETY: Validated non-null `dst`/`src` and caller guarantees `len` addressable bytes.
    unsafe {
        core::ptr::copy(src, dst, len);
    }
}

/// Looks up 1-based parameter `(ptr, size, attr, const_kind)` from the active frame.
///
/// # Arguments
///
/// * `num` - One-based parameter index.
#[must_use]
pub(super) fn inspect_active_param(num: i32) -> Option<(usize, usize, CobFieldAttr, u8)> {
    let idx = usize::try_from(num).ok().and_then(|n| n.checked_sub(1))?;
    with_c_abi_state(|st| {
        let top = st.module_stack.last()?;
        let ptr = *top.param_ptrs.get(idx)?;
        let sz = top.param_sizes.get(idx).copied().unwrap_or(0);
        let attr = top.param_attrs.get(idx).copied().map_or_else(
            CobFieldAttr::default_alphanumeric,
            ScalarParamAttr::to_cob_attr,
        );
        let ck = top.param_constants.get(idx).copied().unwrap_or(0);
        Some((ptr, sz, attr, ck))
    })
}

/// Returns the number of parameters passed to the active C/COBOL routine (`cob_get_num_params`).
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_num_params` C-ABI symbol."
)]
pub extern "C" fn cob_get_num_params() -> i32 {
    coblang_rt_current_narg()
}

/// Writes the active caller program name into `prog_out` (if non-null) and source line into `*line_out`,
/// returning the 1-based source line number (`cob_get_name_line`).
///
/// # Arguments
///
/// * `prog_out` - Optional C buffer (`>= 32` bytes) receiving caller `PROGRAM-ID`.
/// * `line_out` - Optional out-pointer receiving 1-based source line.
///
/// # Safety
///
/// Non-null `prog_out` must reference writable character storage; non-null `line_out` must point to an `i32`.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_name_line` C-ABI symbol."
)]
pub unsafe extern "C" fn cob_get_name_line(prog_out: *mut c_char, line_out: *mut i32) -> i32 {
    let mut prog_name = String::new();
    let mut line_no = 0_i32;
    with_c_abi_state(|st| {
        // When invoked inside a C callee pushed onto `module_stack`, inspect the caller frame first.
        let iter = if st.module_stack.len() >= 2 {
            st.module_stack
                .get(..st.module_stack.len() - 1)
                .unwrap_or(&[])
        } else {
            st.module_stack.as_slice()
        };
        for f in iter.iter().rev() {
            if prog_name.is_empty() && !f.module_name.is_empty() {
                prog_name.clone_from(&f.module_name);
            }
            if f.line > 0 {
                line_no = i32::try_from(f.line).unwrap_or(0);
                break;
            }
        }
    });
    if prog_name.is_empty()
        && let Some(m12_id) = current_m12_module_id()
    {
        prog_name = m12_id;
    }
    if line_no == 0 {
        let last_loc = with_global_runtime(|rt| rt.exceptions().exception_location().to_owned());
        if !last_loc.is_empty() {
            let mut parts = last_loc.split(';');
            let p0 = parts.next().unwrap_or("");
            if prog_name.is_empty() {
                p0.trim().clone_into(&mut prog_name);
            }
            if let Some(p2) = parts.nth(1) {
                line_no = p2.trim().parse::<i32>().unwrap_or(0);
            }
        }
    }
    if !prog_out.is_null() {
        let bytes = prog_name.as_bytes();
        let copy_n = bytes.len().min(31);
        // SAFETY: Caller guarantees non-null `prog_out` buffer.
        unsafe {
            if copy_n > 0 {
                core::ptr::copy_nonoverlapping(bytes.as_ptr(), prog_out.cast::<u8>(), copy_n);
            }
            *prog_out.add(copy_n) = 0;
        }
    }
    if !line_out.is_null() {
        // SAFETY: Validated non-null `line_out`.
        unsafe {
            *line_out = line_no;
        }
    }
    line_no
}

/// Returns the `COB_TYPE_*` code of 1-based parameter `num`, or `-1` if out of range (`cob_get_param_type`).
///
/// # Arguments
///
/// * `num` - One-based parameter index.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_param_type` C-ABI symbol."
)]
pub extern "C" fn cob_get_param_type(num: i32) -> i32 {
    inspect_active_param(num).map_or(-1, |(_, _, attr, _)| {
        if attr.field_type == COB_TYPE_NUMERIC_BINARY && (attr.flags & COB_FLAG_REAL_BINARY) != 0 {
            i32::from(COB_TYPE_NUMERIC_COMP5)
        } else {
            i32::from(attr.field_type)
        }
    })
}

/// Returns the decimal digit count of 1-based parameter `num`, or `-1` (`cob_get_param_digits`).
///
/// # Arguments
///
/// * `num` - One-based parameter index.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_param_digits` C-ABI symbol."
)]
pub extern "C" fn cob_get_param_digits(num: i32) -> i32 {
    inspect_active_param(num).map_or(-1, |(_, _, attr, _)| i32::from(attr.digits))
}

/// Returns the decimal scale of 1-based parameter `num`, or `0` (`cob_get_param_scale`).
///
/// # Arguments
///
/// * `num` - One-based parameter index.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_param_scale` C-ABI symbol."
)]
pub extern "C" fn cob_get_param_scale(num: i32) -> i32 {
    inspect_active_param(num).map_or(0, |(_, _, attr, _)| i32::from(attr.scale))
}

/// Returns the byte length of 1-based parameter `num`, or `-1` (`cob_get_param_size`).
///
/// # Arguments
///
/// * `num` - One-based parameter index.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_param_size` C-ABI symbol."
)]
pub extern "C" fn cob_get_param_size(num: i32) -> i32 {
    inspect_active_param(num).map_or(-1, |(_, sz, _, _)| i32::try_from(sz).unwrap_or(0))
}

/// Returns `1` if 1-based parameter `num` is signed, `0` if unsigned, or `-1` (`cob_get_param_sign`).
///
/// # Arguments
///
/// * `num` - One-based parameter index.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_param_sign` C-ABI symbol."
)]
pub extern "C" fn cob_get_param_sign(num: i32) -> i32 {
    inspect_active_param(num).map_or(-1, |(_, _, attr, _)| {
        i32::from((attr.flags & COB_FLAG_HAVE_SIGN) != 0)
    })
}

/// Returns the constant/passing mode (`0`=REF, `1`=LITERAL, `2`=BY VALUE, `3`=BY CONTENT) of parameter `num`.
///
/// # Arguments
///
/// * `num` - One-based parameter index.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_param_constant` C-ABI symbol."
)]
pub extern "C" fn cob_get_param_constant(num: i32) -> i32 {
    inspect_active_param(num).map_or(-1, |(_, _, _, ck)| i32::from(ck & 0x03))
}

/// Returns `1` if 1-based parameter `num` is `JUSTIFIED RIGHT`, `0` otherwise (`cob_get_param_right`).
///
/// # Arguments
///
/// * `num` - One-based parameter index.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_param_right` C-ABI symbol."
)]
pub extern "C" fn cob_get_param_right(num: i32) -> i32 {
    inspect_active_param(num).map_or(-1, |(_, _, attr, _)| {
        i32::from((attr.flags & COB_FLAG_JUSTIFIED) != 0)
    })
}

/// Decodes the unscaled 64-bit integer value of 1-based numeric parameter `num` (`cob_get_s64_param`).
///
/// # Arguments
///
/// * `num` - One-based parameter index.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_get_s64_param` C-ABI symbol."
)]
pub extern "C" fn cob_get_s64_param(num: i32) -> i64 {
    let Some((ptr, sz, attr, _)) = inspect_active_param(num) else {
        return 0;
    };
    if ptr == 0 || sz == 0 {
        return 0;
    }
    // SAFETY: `ptr` points to caller parameter storage of `sz` bytes.
    let bytes = unsafe { core::slice::from_raw_parts(ptr as *const u8, sz) };
    let field_desc = cob_attr_to_move_desc(sz, attr);
    let Ok(decoded_val) = decode_numeric_field(bytes, &field_desc) else {
        return 0;
    };
    let v128 = decoded_val.mantissa().to_i128().unwrap_or(0);
    i64::try_from(v128.clamp(i128::from(i64::MIN), i128::from(i64::MAX))).unwrap_or(0)
}

/// Emits a `libcob:` runtime warning line prefixed with active `<file>:<line>` when warnings are enabled.
///
/// # Arguments
///
/// * `body` - Warning message body following `warning: `.
pub(super) fn emit_c_api_runtime_warning(body: &str) {
    if crate::rt_pal::rt_env_is_set("COB_DISABLE_WARNINGS") {
        return;
    }
    if let Some(loc) = current_runtime_file_line() {
        let _ignored = writeln!(HostStderrWriter, "libcob: {loc}: warning: {body}");
    } else {
        let _ignored = writeln!(HostStderrWriter, "libcob: warning: {body}");
    }
    let _ignored = HostStderrWriter.flush();
}

/// Stores unscaled 64-bit integer `val` into 1-based writable numeric parameter `num` (`cob_put_s64_param`).
///
/// # Arguments
///
/// * `num` - One-based parameter index.
/// * `val` - Unscaled signed 64-bit integer to store.
#[unsafe(no_mangle)]
#[expect(
    unsafe_code,
    reason = "Exported clean-room `cob_put_s64_param` C-ABI symbol."
)]
pub extern "C" fn cob_put_s64_param(num: i32, val: i64) -> i32 {
    let nargs = coblang_rt_current_narg();
    let Some((ptr, sz, attr, ck)) = inspect_active_param(num) else {
        emit_c_api_runtime_warning(&format!(
            "cob_put_s64_param: parameter {num} is not within range of {nargs}"
        ));
        return -1;
    };
    let is_const_literal = (ck & 0x04) != 0 || ck == 1;
    if is_const_literal {
        emit_c_api_runtime_warning(&format!(
            "cob_put_s64_param: attempt to over-write constant parameter {num} with '{val}'"
        ));
        return -1;
    }
    if ptr == 0
        || sz == 0
        || !(is_numeric_cob_type(attr.field_type) || attr.field_type == COB_TYPE_NUMERIC_EDITED)
    {
        return -1;
    }
    let scale = coblang_common::ScaleFactor::try_new(attr.scale.clamp(-38, 38))
        .unwrap_or(coblang_common::ScaleFactor::ZERO);
    let scaled_val = FixedDecimal::from_i128_scaled(i128::from(val), scale);
    // SAFETY: Non-literal `ptr` (`BY REFERENCE` or temporary `BY CONTENT`/`BY VALUE` copy) with `sz > 0`.
    let dst = unsafe { core::slice::from_raw_parts_mut(ptr as *mut u8, sz) };
    if attr.field_type == COB_TYPE_NUMERIC_EDITED {
        store_numeric_edited_in_place(dst, &scaled_val, attr);
        return 0;
    }
    let field_desc = cob_attr_to_move_desc(sz, attr);
    let _ignored = store_decimal_to_field(
        &scaled_val,
        dst,
        &field_desc,
        RoundingMode::Truncation,
        HighOrderPolicy::ModuloTruncate,
    );
    0
}
