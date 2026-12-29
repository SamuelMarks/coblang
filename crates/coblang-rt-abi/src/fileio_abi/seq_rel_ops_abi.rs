//! Cohesive `seq_rel_ops_abi` submodule for `fileio_abi`.

use super::fh_registers_abi::is_status_success;
#[cfg(target_family = "wasm")]
use crate::cob_lifecycle_abi::HostStdoutWriter;
#[cfg(target_family = "wasm")]
use crate::fileio_abi::indexed_ops_abi::is_missing_local_command;
#[cfg(target_family = "wasm")]
use std::io::Write;

use super::indexed_ops_abi::{
    acquire_os_locks_for_path, close_engine_only, finish_pipe_attachment, make_temp_pipe_path,
    open_isam_adapter, release_held_os_locks,
};

#[cfg(not(target_family = "wasm"))]
use super::indexed_ops_abi::{finish_bidi_pipe_open, spawn_output_pipe_attachment};

use super::open_close_abi::build_connector_engine;

use super::state_and_connectors::{
    capture_pre_truncate_checkpoint, has_cross_proc_lock_fs, maybe_recover_orphaned_isam_wal,
    record_tx_open_baseline,
};

use super::{
    CachedConnectorEnv, ConnectorEngine, ConnectorOpenRequest, EnvWithoutCobFilePath,
    InProcessPathShare, IsamOpenPolicy, ManagedConnector, OpenAttemptCommit, PipeAttachment,
    RuntimeEnvLookup, TxCheckpoint, WriteGateMode, active_path_or_empty,
};

use coblang_common::{FileLockBatchHint, FileStatusCode, FileStatusKind, Result};

use coblang_fileio::{
    AssignResolutionConfig, AssignResolutionOrigin, AssignSource, CloseDisposition, EnvLookup,
    FileLockRegistry, IoFileFormatOverride, LinageParams, LiteralEnvPolicy, LockMode,
    LockSharingMode, OpenMode, PipeDirection, ResolvedAssignTarget, StandardDevice,
    env_flag_disabled, make_status_code, parse_io_file_override, parse_io_file_override_str,
    resolve_assign_target, resolve_cob_file_path_with_probe, split_concatenated_paths,
};

use coblang_hir::{
    HirAltKeySuppression, HirFileLockMode, HirFileOptionality, HirFileOrganization,
    HirFileSharingMode, HirKeySegment,
};

use coblang_isam::{KeySegmentSpec, KeySpec, KeySuppression};

use coblang_rt_core::fileio_wire::{DynamicAssignStorageKind, FileDialectProfile, WireAssignKind};

use std::collections::BTreeMap;

#[cfg(not(target_family = "wasm"))]
use std::fs::{self};

use std::io::{self};

use std::path::{Path, PathBuf};

#[cfg(not(target_family = "wasm"))]
use std::process::{Command, Stdio};

/// Resolves merged [`IoFileFormatOverride`] from `IX_OPTIONS`, `IO_<path_stem>`, and `IO_<file_name>`.
///
/// # Arguments
///
/// * `file_name` - Logical COBOL connector name.
/// * `resolved_path` - Optional resolved physical path whose stem may carry `IO_<STEM>`.
pub(super) fn resolve_effective_io_override(
    file_name: &str,
    resolved_path: Option<&Path>,
) -> IoFileFormatOverride {
    let mut merged = RuntimeEnvLookup
        .get_var("IX_OPTIONS")
        .map_or_else(IoFileFormatOverride::default, |val| {
            parse_io_file_override_str(&val)
        });
    if let Some(p) = resolved_path
        && let Some(stem) = p.file_name().and_then(|s| s.to_str())
    {
        merged.merge_from(parse_io_file_override(stem, &RuntimeEnvLookup));
    }
    merged.merge_from(parse_io_file_override(file_name, &RuntimeEnvLookup));
    merged
}

/// Attaches a sparse [`KeySuppression`] rule to `kspec` when `suppression` is present.
///
/// # Arguments
///
/// * `kspec` - Base [`KeySpec`].
/// * `suppression` - Optional HIR `SUPPRESS WHEN` specification.
pub(super) fn attach_key_suppression(
    kspec: KeySpec,
    suppression: Option<&HirAltKeySuppression>,
) -> KeySpec {
    let full_len = kspec.total_byte_len();
    match suppression {
        None => kspec,
        Some(HirAltKeySuppression::WhenAllByte(b)) => {
            kspec.with_suppression(KeySuppression::WhenAllByte(*b))
        }
        Some(HirAltKeySuppression::WhenExactBytes(bs)) => {
            let prefix: Vec<u8> = bs.iter().copied().take(full_len).collect();
            kspec.with_suppression(KeySuppression::WhenExactPadded(prefix))
        }
    }
}

/// Converts HIR key segments into validated [`KeySegmentSpec`]s.
///
/// # Arguments
///
/// * `segs` - HIR key segments.
///
/// # Errors
///
/// Returns `CoblangError` if `try_new` or a downstream fallible operation fails.
pub(super) fn convert_isam_segments(segs: &[HirKeySegment]) -> Result<Vec<KeySegmentSpec>> {
    let default_seg = [HirKeySegment {
        offset: 0,
        length: 1,
    }];
    let eff_segs = if segs.is_empty() { &default_seg } else { segs };
    let mut out = Vec::with_capacity(eff_segs.len());
    for s in eff_segs {
        out.push(KeySegmentSpec::try_new(s.offset, s.length)?);
    }
    Ok(out)
}

/// Maps HIR sharing clauses and `OPEN ... SHARING` option codes to [`LockSharingMode`].
///
/// # Arguments
///
/// * `sharing` - Optional connector-level `SHARING WITH` mode.
/// * `opt_code` - `HirOpenOption` integer code (`4` = `AllOther`, `5` = `NoOther`, `6` = `ReadOnly`).
pub(super) const fn map_sharing_mode(
    sharing: Option<HirFileSharingMode>,
    opt_code: i32,
) -> Option<LockSharingMode> {
    match opt_code {
        4 => Some(LockSharingMode::AllOther),
        5 => Some(LockSharingMode::NoOther),
        6 => Some(LockSharingMode::ReadOnly),
        _ => match sharing {
            Some(HirFileSharingMode::AllOther) => Some(LockSharingMode::AllOther),
            Some(HirFileSharingMode::NoOther) => Some(LockSharingMode::NoOther),
            Some(HirFileSharingMode::ReadOnly) => Some(LockSharingMode::ReadOnly),
            None => None,
        },
    }
}

/// Maps HIR lock and sharing modes to `coblang-fileio` [`LockMode`].
///
/// # Arguments
///
/// * `lock` - Declared `LOCK MODE`.
/// * `sharing` - Optional `SHARING WITH` mode.
pub(super) const fn map_lock_mode(
    lock: HirFileLockMode,
    sharing: Option<HirFileSharingMode>,
) -> LockMode {
    let eff_sharing = map_sharing_mode(sharing, 0);
    let is_excl_sharing = match eff_sharing {
        Some(sh) => sh.is_exclusive(),
        None => false,
    };
    if matches!(lock, HirFileLockMode::Exclusive) || is_excl_sharing {
        LockMode::Exclusive
    } else if matches!(lock, HirFileLockMode::Manual) {
        LockMode::Manual
    } else {
        LockMode::Automatic
    }
}

/// Computes the [`WriteGateMode`] required for `(mode, lock_mode, eff_sharing)`.
///
/// # Arguments
///
/// * `mode` - Requested [`OpenMode`].
/// * `lock_mode` - Declared [`HirFileLockMode`].
/// * `eff_sharing` - Effective [`LockSharingMode`] combining `SELECT` and `OPEN` clauses.
#[must_use]
pub(super) const fn resolve_write_gate_mode(
    mode: OpenMode,
    lock_mode: HirFileLockMode,
    eff_sharing: Option<LockSharingMode>,
) -> WriteGateMode {
    match mode {
        OpenMode::Input => match eff_sharing {
            Some(LockSharingMode::ReadOnly) => WriteGateMode::Shared,
            _ => WriteGateMode::Bypass,
        },
        OpenMode::Output | OpenMode::Io | OpenMode::Extend => match eff_sharing {
            Some(LockSharingMode::ReadOnly) => WriteGateMode::Exclusive,
            None if matches!(lock_mode, HirFileLockMode::Default) => WriteGateMode::Exclusive,
            _ => WriteGateMode::Shared,
        },
    }
}

/// Rebuilds sequential engines for path-specific format overrides and configures `LINAGE` prior to `OPEN`.
///
/// # Arguments
///
/// * `conn` - Target managed connector.
/// * `resolved_path` - Resolved physical path.
/// * `lin_vals` - `(body, footing, top, bottom)` `LINAGE` values.
/// * `locks` - Shared [`FileLockRegistry`].
///
/// # Errors
///
/// Returns `Err(FileStatusCode)` when validation, decoding, or execution fails.
pub(super) fn prepare_sequential_and_linage_open(
    conn: &mut ManagedConnector,
    resolved_path: &Path,
    lin_vals: (i64, i64, i64, i64),
    locks: &FileLockRegistry,
) -> core::result::Result<(), FileStatusCode> {
    if matches!(
        conn.spec.organization,
        HirFileOrganization::LineSequential | HirFileOrganization::Sequential
    ) {
        let _ignored = build_connector_engine(&conn.spec, &conn.ext, conn.lock_id, locks.clone())
            .map(|fresh| {
                conn.engine = fresh;
                if let ConnectorEngine::Sequential(seq) = &mut conn.engine {
                    let path_ovr =
                        resolve_effective_io_override(&conn.spec.file_name, Some(resolved_path));
                    if path_ovr.is_mf_format.is_some() || path_ovr.is_advancing_type.is_some() {
                        seq.config_mut().advancing_mode = path_ovr.resolve_advancing_mode(
                            conn.ext.dialect == FileDialectProfile::MicroFocus,
                            coblang_fileio::AdvancingDeclaration::Unspecified,
                        );
                    }
                }
            });
    }

    if lin_vals.0 > 0
        && let ConnectorEngine::Sequential(seq) = &mut conn.engine
    {
        let body = usize::try_from(lin_vals.0).unwrap_or(1);
        let foot = (lin_vals.1 > 0).then(|| usize::try_from(lin_vals.1).unwrap_or(1));
        let top = usize::try_from(lin_vals.2.max(0)).unwrap_or(0);
        let bot = usize::try_from(lin_vals.3.max(0)).unwrap_or(0);
        let Ok(params) = LinageParams::try_new(body, foot, top, bot) else {
            return Err(FileStatusKind::PermanentError30.code());
        };
        seq.set_next_linage_params(params);
    }
    Ok(())
}

/// Maps an effective [`LockSharingMode`] override back to [`HirFileSharingMode`].
///
/// # Arguments
///
/// * `decl_sharing` - File-level declared [`HirFileSharingMode`].
/// * `eff_sharing` - Effective [`LockSharingMode`] after `OPEN ... SHARING` statement overrides.
#[must_use]
pub(super) const fn resolve_effective_hir_sharing_mode(
    decl_sharing: Option<HirFileSharingMode>,
    eff_sharing: Option<LockSharingMode>,
) -> Option<HirFileSharingMode> {
    match eff_sharing {
        Some(LockSharingMode::AllOther) => Some(HirFileSharingMode::AllOther),
        Some(LockSharingMode::NoOther) => Some(HirFileSharingMode::NoOther),
        Some(LockSharingMode::ReadOnly) => Some(HirFileSharingMode::ReadOnly),
        None => decl_sharing,
    }
}

/// Executes `OPEN` against `conn`, handling path resolution, pipes, OS `flock`, WAL baseline, and `LINAGE`.
///
/// # Arguments
///
/// * `conn` - Target managed connector.
/// * `req` - [`ConnectorOpenRequest`] carrying dynamic `ASSIGN`, mode, option code, and `LINAGE` bounds.
/// * `locks` - Shared [`FileLockRegistry`].
/// * `tx_checkpoints` - Thread transactional checkpoint map.
/// * `out_lc` - Output `LINAGE-COUNTER` value when `LINAGE` is active.
pub(super) fn execute_open_on_connector(
    conn: &mut ManagedConnector,
    req: ConnectorOpenRequest<'_>,
    locks: &FileLockRegistry,
    tx_checkpoints: &mut BTreeMap<PathBuf, TxCheckpoint>,
    out_lc: &mut Option<i64>,
) -> FileStatusCode {
    if conn.active_mode.is_some() {
        return FileStatusKind::AlreadyOpen41.code();
    }
    if conn.closed_with_lock {
        return FileStatusKind::ClosedWithLock38.code();
    }
    let (resolved_path, pipe_opt) = match resolve_connector_open_path(conn, req.dyn_opt, req.mode) {
        Ok(pair) => pair,
        Err(code) => return code,
    };
    if let Err(code) = prepare_sequential_and_linage_open(conn, &resolved_path, req.lin_vals, locks)
    {
        return code;
    }

    let eff_sharing = map_sharing_mode(conn.spec.sharing_mode, req.opt_code);
    let wants_exclusive = conn.spec.lock_mode == HirFileLockMode::Exclusive
        || conn.batch_hint == FileLockBatchHint::MassUpdate
        || req.opt_code == 3
        || eff_sharing.is_some_and(LockSharingMode::is_exclusive);
    let gate_mode = resolve_write_gate_mode(req.mode, conn.spec.lock_mode, eff_sharing);

    if req.opt_code == 6 && req.mode != OpenMode::Input {
        return FileStatusKind::OpenPermissionDenied37.code();
    }

    let vfs_active = crate::wasm_host_abi::is_memory_vfs_mode_active();
    let existed_before = pipe_opt.is_none() && crate::rt_pal::rt_fs_is_file(&resolved_path);
    if req.mode == OpenMode::Output && existed_before {
        capture_pre_truncate_checkpoint(tx_checkpoints, &resolved_path);
    } else if !vfs_active
        && existed_before
        && conn.spec.organization == HirFileOrganization::Indexed
        && !tx_checkpoints.contains_key(&resolved_path)
        && resolve_effective_io_override(&conn.spec.file_name, Some(&resolved_path)).with_rollback
            != Some(false)
    {
        maybe_recover_orphaned_isam_wal(&resolved_path);
    }
    let already_open_in_proc = pipe_opt.is_none() && locks.has_open_connectors(&resolved_path);
    let pre_locks = if has_cross_proc_lock_fs() && existed_before && !already_open_in_proc {
        match acquire_os_locks_for_path(&resolved_path, wants_exclusive, gate_mode) {
            Ok(hl) => Some(hl),
            Err(code) => return code,
        }
    } else {
        None
    };

    let isam_opts = IsamOpenPolicy {
        lock_mode: conn.spec.lock_mode,
        sharing_mode: resolve_effective_hir_sharing_mode(conn.spec.sharing_mode, eff_sharing),
        batch_hint: conn.batch_hint,
        exclusive: wants_exclusive,
    };
    let code = match &mut conn.engine {
        ConnectorEngine::Sequential(seq) => seq.open(&resolved_path, req.mode),
        ConnectorEngine::LineSequential(ls) => ls.open(&resolved_path, req.mode),
        ConnectorEngine::Relative(rel) => rel.open(&resolved_path, req.mode),
        ConnectorEngine::Indexed(isam) => open_isam_adapter(
            isam,
            &resolved_path,
            req.mode,
            locks,
            conn.lock_id,
            isam_opts,
        ),
    };

    let final_code = finalize_open_attempt(
        conn,
        code,
        OpenAttemptCommit {
            mode: req.mode,
            opt_code: req.opt_code,
            existed_before,
            wants_exclusive,
            gate_mode,
            in_proc_share: if already_open_in_proc {
                InProcessPathShare::AlreadyOpenInProcess
            } else {
                InProcessPathShare::FirstOpenInProcess
            },
            resolved_path,
            pipe_opt,
            pre_locks,
        },
        out_lc,
    );
    if conn.pipe.is_none() && is_status_success(final_code) {
        let p = active_path_or_empty(conn.active_path.as_deref());
        record_tx_open_baseline(
            tx_checkpoints,
            &mut conn.engine,
            &conn.spec.file_name,
            conn.spec.organization,
            p,
            req.mode,
            existed_before,
        );
    }
    final_code
}

impl OpenAttemptCommit {
    /// Constructs a synthetic [`OpenAttemptCommit`] for internal fallback branch tests.
    ///
    /// # Arguments
    ///
    /// * `mode` - Requested [`OpenMode`].
    /// * `wants_exclusive` - Whether an exclusive OS file lock is required.
    /// * `gate_mode` - Advisory [`WriteGateMode`].
    /// * `resolved_path` - Resolved physical path.
    /// * `pipe_opt` - Optional [`PipeAttachment`].
    #[must_use]
    pub(super) const fn synthetic_test(
        mode: OpenMode,
        wants_exclusive: bool,
        gate_mode: WriteGateMode,
        resolved_path: PathBuf,
        pipe_opt: Option<PipeAttachment>,
    ) -> Self {
        Self {
            mode,
            opt_code: 0,
            existed_before: false,
            wants_exclusive,
            gate_mode,
            in_proc_share: InProcessPathShare::FirstOpenInProcess,
            resolved_path,
            pipe_opt,
            pre_locks: None,
        }
    }
}

/// Finalizes connector state and OS advisory locks following an engine `open` attempt.
///
/// # Arguments
///
/// * `conn` - Target connector.
/// * `code` - Raw engine status code.
/// * `commit` - Staged [`OpenAttemptCommit`] path, lock, and pipe state.
/// * `out_lc` - Output `LINAGE-COUNTER`.
pub(super) fn finalize_open_attempt(
    conn: &mut ManagedConnector,
    mut code: FileStatusCode,
    commit: OpenAttemptCommit,
    out_lc: &mut Option<i64>,
) -> FileStatusCode {
    let OpenAttemptCommit {
        mode,
        opt_code,
        existed_before,
        wants_exclusive,
        gate_mode,
        in_proc_share,
        resolved_path,
        pipe_opt,
        pre_locks,
    } = commit;
    if is_status_success(code) {
        if !existed_before
            && pipe_opt.is_none()
            && conn.spec.optionality == HirFileOptionality::Optional
            && matches!(mode, OpenMode::Input | OpenMode::Io | OpenMode::Extend)
            && code == FileStatusKind::Success00.code()
        {
            code = FileStatusKind::SuccessOptionalFile05.code();
        }
        if matches!(opt_code, 1 | 2) {
            code = FileStatusKind::SuccessNonReel07.code();
        }
        let held_locks = if pre_locks.is_some() {
            pre_locks
        } else if has_cross_proc_lock_fs()
            && pipe_opt.is_none()
            && in_proc_share == InProcessPathShare::FirstOpenInProcess
            && crate::rt_pal::rt_fs_exists(&resolved_path)
        {
            match acquire_os_locks_for_path(&resolved_path, wants_exclusive, gate_mode) {
                Ok(hl) => Some(hl),
                Err(conflict) => {
                    let _ignored = close_engine_only(&mut conn.engine, CloseDisposition::Normal);
                    return conflict;
                }
            }
        } else {
            None
        };
        conn.active_mode = Some(mode);
        conn.active_path = Some(resolved_path);
        conn.os_locks = held_locks;
        conn.pipe = pipe_opt;
        conn.env_cache.set(CachedConnectorEnv::default());
        if let ConnectorEngine::Sequential(seq) = &conn.engine
            && let Some(lc) = seq.linage_counter()
        {
            *out_lc = i64::try_from(lc).ok();
        }
    } else if let Some(hl) = pre_locks {
        release_held_os_locks(hl);
    } else if let Some(pipe) = pipe_opt {
        finish_pipe_attachment(pipe);
    }
    code
}

impl EnvLookup for EnvWithoutCobFilePath {
    /// Delegates all variables except `COB_FILE_PATH` to [`RuntimeEnvLookup`].
    ///
    /// # Arguments
    ///
    /// * `name` - Environment variable name.
    fn get_var(&self, name: &str) -> Option<String> {
        if name == "COB_FILE_PATH" {
            None
        } else {
            RuntimeEnvLookup.get_var(name)
        }
    }
}

/// Resolves a connector's `ASSIGN TO` path (and optional pipe / standard stream / concatenation) at `OPEN`.
///
/// # Arguments
///
/// * `conn` - Target connector (updates `last_assign_label` and `last_assign_display`).
/// * `dyn_opt` - Dynamic `ASSIGN` variable bytes (`None` when pointer is `NULL`).
/// * `mode` - Requested [`OpenMode`].
///
/// # Errors
///
/// Returns `Err(Option<PipeAttachment>), FileStatusCode)` when validation, decoding, or execution fails.
pub(super) fn resolve_connector_open_path(
    conn: &mut ManagedConnector,
    dyn_opt: Option<&[u8]>,
    mode: OpenMode,
) -> core::result::Result<(PathBuf, Option<PipeAttachment>), FileStatusCode> {
    let assign_src = build_assign_source_and_labels(conn, dyn_opt)?;
    let orig_name = if conn.ext.dyn_storage == DynamicAssignStorageKind::UnsetImplicit {
        conn.ext
            .dyn_var_name
            .clone()
            .unwrap_or_else(|| conn.last_assign_label.clone())
    } else {
        conn.last_assign_label.clone()
    };
    let mut cfg = AssignResolutionConfig::default();
    if env_flag_disabled(&RuntimeEnvLookup, "COB_FILE_MAPPING")
        || conn.ext.dyn_storage == DynamicAssignStorageKind::UnsetImplicit
    {
        cfg.literal_env_policy = LiteralEnvPolicy::LiteralOnly;
    }

    let resolved = resolve_assign_target(
        &conn.spec.file_name,
        &assign_src,
        cfg,
        &EnvWithoutCobFilePath,
    )
    .map_err(|_err| make_status_code(*b"31"))?;

    match resolved.target {
        ResolvedAssignTarget::FilesystemPath(p) => {
            let p_str = p.to_string_lossy().into_owned();
            if matches!(mode, OpenMode::Input | OpenMode::Io)
                && matches!(
                    conn.spec.organization,
                    HirFileOrganization::Sequential | HirFileOrganization::LineSequential
                )
                && let Some(parts) = split_concatenated_paths(&p_str, &RuntimeEnvLookup)
            {
                conn.last_assign_label.clone_from(&p_str);
                conn.last_assign_display = if p_str != orig_name && !orig_name.is_empty() {
                    format!("'{orig_name}' => {p_str}")
                } else {
                    format!("'{p_str}'")
                };
                return build_concatenated_input_temp(conn, &parts, mode == OpenMode::Io);
            }
            let prefer_existing = matches!(mode, OpenMode::Input | OpenMode::Io);
            let final_path =
                resolve_cob_file_path_with_probe(&p, &RuntimeEnvLookup, true, |cand| {
                    if prefer_existing {
                        crate::rt_pal::rt_fs_exists(cand)
                    } else {
                        crate::rt_pal::rt_fs_exists(cand)
                            || cand.parent().is_some_and(crate::rt_pal::rt_fs_is_dir)
                    }
                });
            let final_str = final_path.to_string_lossy().into_owned();
            let was_mapped = matches!(
                resolved.origin,
                AssignResolutionOrigin::DdUpperEnv
                    | AssignResolutionOrigin::DdLowerEnv
                    | AssignResolutionOrigin::DirectEnv
            ) || final_str != p_str
                || (conn.ext.dyn_storage == DynamicAssignStorageKind::UnsetImplicit
                    && final_str != orig_name);
            conn.last_assign_label.clone_from(&final_str);
            conn.last_assign_display =
                if was_mapped && final_str != orig_name && !orig_name.is_empty() {
                    format!("'{orig_name}' => {final_str}")
                } else {
                    format!("'{final_str}'")
                };
            Ok((final_path, None))
        }
        ResolvedAssignTarget::StandardDevice(dev) => open_standard_stream_target(conn, dev, mode),
        ResolvedAssignTarget::Pipe { direction, command } => {
            open_pipe_command_target(conn, direction, &command, mode)
        }
    }
}

/// Validates dynamic/static `ASSIGN` inputs and populates initial `last_assign_label` / `last_assign_display`.
///
/// # Arguments
///
/// * `conn` - Target connector.
/// * `dyn_opt` - Dynamic `ASSIGN` variable bytes (`None` if pointer is `NULL`).
///
/// # Errors
///
/// Returns `Err(FileStatusCode)` when validation, decoding, or execution fails.
pub(super) fn build_assign_source_and_labels(
    conn: &mut ManagedConnector,
    dyn_opt: Option<&[u8]>,
) -> core::result::Result<AssignSource, FileStatusCode> {
    match &conn.spec.assign {
        WireAssignKind::Literal(s) => {
            conn.last_assign_label.clone_from(s);
            conn.last_assign_display = format!("'{s}'");
            Ok(AssignSource::Literal(s.clone()))
        }
        WireAssignKind::ExternalEnv(s) | WireAssignKind::EnvOrLiteral(s) => {
            conn.last_assign_label.clone_from(s);
            conn.last_assign_display = format!("'{s}'");
            Ok(AssignSource::ExternalName(s.clone()))
        }
        WireAssignKind::DisplayDevice => {
            conn.last_assign_label = String::from("DISPLAY");
            conn.last_assign_display = String::from("'DISPLAY'");
            Ok(AssignSource::Device(StandardDevice::DisplayStdout))
        }
        WireAssignKind::KeyboardDevice => {
            conn.last_assign_label = String::from("KEYBOARD");
            conn.last_assign_display = String::from("'KEYBOARD'");
            Ok(AssignSource::Device(StandardDevice::KeyboardStdin))
        }
        WireAssignKind::DynamicBuffer => {
            if conn.ext.dyn_storage == DynamicAssignStorageKind::UnsetImplicit {
                let var = conn
                    .ext
                    .dyn_var_name
                    .clone()
                    .unwrap_or_else(|| conn.spec.file_name.clone());
                let sanitized: String = var
                    .chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() || c == '_' {
                            c
                        } else {
                            '_'
                        }
                    })
                    .collect();
                for cand in [
                    format!("DD_{sanitized}"),
                    format!("dd_{sanitized}"),
                    sanitized,
                    var.clone(),
                ] {
                    if let Some(val) = RuntimeEnvLookup.get_var(&cand) {
                        let trimmed = val.trim_matches(|c: char| c == ' ' || c == '\0');
                        if !trimmed.is_empty() {
                            conn.last_assign_label = String::from(trimmed);
                            conn.last_assign_display = if trimmed == var {
                                format!("'{var}'")
                            } else {
                                format!("'{var}' => {trimmed}")
                            };
                            return Ok(AssignSource::Literal(String::from(trimmed)));
                        }
                    }
                }
                conn.last_assign_label.clone_from(&var);
                conn.last_assign_display = format!("'{var}'");
                return Ok(AssignSource::Literal(var));
            }
            let Some(dyn_bytes) = dyn_opt else {
                conn.last_assign_label = String::from("field with NULL address");
                conn.last_assign_display = String::from("'field with NULL address'");
                return Err(make_status_code(*b"31"));
            };
            let nul_cut = dyn_bytes
                .iter()
                .position(|&b| b == 0)
                .and_then(|i| dyn_bytes.get(..i))
                .unwrap_or(dyn_bytes);
            if nul_cut.is_empty() {
                conn.last_assign_label.clear();
                conn.last_assign_display = String::from("''");
                return Err(make_status_code(*b"31"));
            }
            if nul_cut.iter().all(|&b| b == b' ') {
                conn.last_assign_label = String::from(" ");
                conn.last_assign_display = String::from("' '");
                return Err(make_status_code(*b"31"));
            }
            Ok(AssignSource::DynamicVariable(dyn_bytes.to_vec()))
        }
    }
}

/// Concatenates `parts` into a temporary staging file for `COB_SEQ_CONCAT_NAME` `OPEN INPUT` / `OPEN I-O`.
///
/// # Arguments
///
/// * `conn` - Target connector.
/// * `parts` - Component file path strings.
/// * `write_back` - `true` when `OPEN I-O` should write modified slices back to `parts` on `CLOSE`.
///
/// # Errors
///
/// Returns `Err(Option<PipeAttachment>), FileStatusCode)` when validation, decoding, or execution fails.
pub(super) fn build_concatenated_input_temp(
    conn: &ManagedConnector,
    parts: &[String],
    write_back: bool,
) -> core::result::Result<(PathBuf, Option<PipeAttachment>), FileStatusCode> {
    let mut combined = Vec::new();
    let mut spans = Vec::new();
    for part in parts {
        let resolved =
            resolve_cob_file_path_with_probe(Path::new(part), &RuntimeEnvLookup, true, |c| {
                crate::rt_pal::rt_fs_exists(c)
            });
        match crate::rt_pal::rt_fs_read(&resolved) {
            Ok(bytes) => {
                if write_back {
                    spans.push((resolved, bytes.len()));
                }
                combined.extend_from_slice(&bytes);
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if conn.spec.optionality == HirFileOptionality::Required {
                    return Err(FileStatusKind::FileNotFound35.code());
                }
                if write_back {
                    spans.push((resolved, 0));
                }
            }
            Err(_) => return Err(FileStatusKind::PermanentError30.code()),
        }
    }
    let tmp = make_temp_pipe_path("concat");
    crate::rt_pal::rt_fs_write(&tmp, &combined)
        .map_err(|_err| FileStatusKind::PermanentError30.code())?;
    Ok((
        tmp.clone(),
        Some(PipeAttachment::InputTemp {
            temp_path: tmp,
            concat_parts: spans,
        }),
    ))
}

/// Prepares a [`PipeAttachment::StandardStream`] for `STDOUT`, `STDERR`, or `STDIN`.
///
/// # Arguments
///
/// * `conn` - Target connector.
/// * `dev` - Resolved [`StandardDevice`].
/// * `mode` - Requested [`OpenMode`].
///
/// # Errors
///
/// Returns `Err(Option<PipeAttachment>), FileStatusCode)` when validation, decoding, or execution fails.
pub(super) fn open_standard_stream_target(
    conn: &ManagedConnector,
    dev: StandardDevice,
    mode: OpenMode,
) -> core::result::Result<(PathBuf, Option<PipeAttachment>), FileStatusCode> {
    if !matches!(
        conn.spec.organization,
        HirFileOrganization::LineSequential | HirFileOrganization::Sequential
    ) {
        return Err(FileStatusKind::OpenPermissionDenied37.code());
    }
    match dev {
        StandardDevice::DisplayStdout | StandardDevice::SyserrStderr => {
            if !matches!(mode, OpenMode::Output | OpenMode::Extend) {
                return Err(FileStatusKind::OpenPermissionDenied37.code());
            }
            let tmp = make_temp_pipe_path("std");
            crate::rt_pal::rt_fs_write(&tmp, b"")
                .map_err(|_err| FileStatusKind::PermanentError30.code())?;
            Ok((
                tmp.clone(),
                Some(PipeAttachment::StandardStream {
                    temp_path: tmp,
                    device: dev,
                    forwarded_bytes: 0,
                }),
            ))
        }
        StandardDevice::KeyboardStdin => {
            if mode != OpenMode::Input {
                return Err(FileStatusKind::OpenPermissionDenied37.code());
            }
            let tmp = make_temp_pipe_path("stdin");
            crate::rt_pal::rt_fs_write(&tmp, b"")
                .map_err(|_err| FileStatusKind::PermanentError30.code())?;
            Ok((
                tmp.clone(),
                Some(PipeAttachment::StandardStream {
                    temp_path: tmp,
                    device: dev,
                    forwarded_bytes: 0,
                }),
            ))
        }
    }
}

/// Normalizes a leading path-qualified program token (`./prog    HELLO` -> `.\prog.exe    HELLO`)
/// for Windows `cmd.exe /D /S /C` pipe execution while leaving arguments and bare commands (`sh ./p`) untouched.
///
/// # Arguments
///
/// * `command` - Pipe shell command string following `<`, `>`, or `|`.
/// * `is_file_fn` - Predicate testing whether a candidate path exists as a regular file.
#[must_use]
pub fn normalize_windows_pipe_command_with_probe(
    command: &str,
    is_file_fn: &dyn Fn(&Path) -> bool,
) -> String {
    let trimmed = command.trim_start();
    let split_idx = trimmed.find(char::is_whitespace).unwrap_or(trimmed.len());
    let (first, rest) = trimmed.split_at(split_idx);
    if !first.contains(['/', '\\']) {
        return String::from(trimmed);
    }
    let mut win_prog = first.replace('/', "\\");
    if !is_file_fn(Path::new(&win_prog)) {
        let exe_cand = format!("{win_prog}.exe");
        if is_file_fn(Path::new(&exe_cand)) {
            win_prog = exe_cand;
        }
    }
    format!("{win_prog}{rest}")
}

/// Checks whether the leading program token in `cmd` specifies an explicit relative/absolute path
/// where neither `<first>` nor `<first>.exe` exists.
///
/// # Arguments
///
/// * `cmd` - Trimmed command string.
/// * `exists_fn` - Predicate testing whether a candidate path exists.
#[must_use]
pub fn is_missing_local_command_with_probe(cmd: &str, exists_fn: &dyn Fn(&Path) -> bool) -> bool {
    let Some(first) = cmd.split_whitespace().next() else {
        return true;
    };
    if !first.contains(['/', '\\']) {
        return false;
    }
    !exists_fn(Path::new(first))
        && !exists_fn(Path::new(&format!("{first}.exe")))
        && !exists_fn(Path::new(&format!("{first}.wasm")))
}

/// Builds a cross-platform shell `Command` (`cmd.exe /D /S /C "<command>"` on Windows, `sh -c` on Unix) for pipe `ASSIGN`s.
///
/// # Arguments
///
/// * `command` - Shell command string following `<`, `>`, or `|`.
#[cfg(not(target_family = "wasm"))]
#[must_use]
pub fn build_pipe_shell_command(command: &str) -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;

        let norm = normalize_windows_pipe_command_with_probe(command, &Path::is_file);
        let mut cmd = Command::new("cmd");
        cmd.args(["/D", "/S", "/C"]).raw_arg(format!("\"{norm}\""));
        cmd
    }
    #[cfg(not(windows))]
    {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", command]);
        cmd
    }
}

/// Spawns or stages a `< cmd`, `> cmd`, or `| cmd` shell pipe for `OPEN`.
///
/// # Arguments
///
/// * `conn` - Target connector.
/// * `direction` - Parsed [`PipeDirection`].
/// * `command` - Shell command string.
/// * `mode` - Requested [`OpenMode`].
///
/// # Errors
///
/// Returns `Err(Option<PipeAttachment>), FileStatusCode)` when validation, decoding, or execution fails.
pub(super) fn open_pipe_command_target(
    conn: &ManagedConnector,
    direction: PipeDirection,
    command: &str,
    mode: OpenMode,
) -> core::result::Result<(PathBuf, Option<PipeAttachment>), FileStatusCode> {
    if !matches!(
        conn.spec.organization,
        HirFileOrganization::LineSequential | HirFileOrganization::Sequential
    ) {
        return Err(FileStatusKind::OpenPermissionDenied37.code());
    }
    #[cfg(target_family = "wasm")]
    {
        open_wasm_rpc_pipe_command_target(direction, command, mode)
    }
    #[cfg(not(target_family = "wasm"))]
    match direction {
        PipeDirection::ReadFromCommand => {
            if mode != OpenMode::Input {
                return Err(FileStatusKind::OpenPermissionDenied37.code());
            }
            let out = build_pipe_shell_command(command)
                .stderr(Stdio::null())
                .output()
                .map_err(|_err| FileStatusKind::OpenPermissionDenied37.code())?;
            let tmp = make_temp_pipe_path("in");
            fs::write(&tmp, &out.stdout).map_err(|_err| FileStatusKind::PermanentError30.code())?;
            Ok((
                tmp.clone(),
                Some(PipeAttachment::InputTemp {
                    temp_path: tmp,
                    concat_parts: Vec::new(),
                }),
            ))
        }
        PipeDirection::WriteToCommand => {
            if !matches!(mode, OpenMode::Output | OpenMode::Extend) {
                return Err(FileStatusKind::OpenPermissionDenied37.code());
            }
            let cmd = command.trim_start_matches('>').trim();
            spawn_output_pipe_attachment(cmd)
        }
        PipeDirection::BidirectionalCommand => {
            if mode == OpenMode::Input {
                let out = build_pipe_shell_command(command)
                    .stderr(Stdio::null())
                    .output()
                    .map_err(|_err| FileStatusKind::OpenPermissionDenied37.code())?;
                let tmp = make_temp_pipe_path("in");
                fs::write(&tmp, &out.stdout)
                    .map_err(|_err| FileStatusKind::PermanentError30.code())?;
                return Ok((
                    tmp.clone(),
                    Some(PipeAttachment::InputTemp {
                        temp_path: tmp,
                        concat_parts: Vec::new(),
                    }),
                ));
            }
            if mode == OpenMode::Io {
                let child = build_pipe_shell_command(command)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .spawn()
                    .map_err(|_err| FileStatusKind::OpenPermissionDenied37.code())?;
                return finish_bidi_pipe_open(child);
            }
            spawn_output_pipe_attachment(command)
        }
    }
}

/// Stages `< cmd`, `> cmd`, or `| cmd` shell pipes on WebAssembly via `COBLANG_WASM_HOST_RPC_DIR`.
///
/// # Arguments
///
/// * `direction` - Parsed [`PipeDirection`].
/// * `command` - Shell command string.
/// * `mode` - Requested [`OpenMode`].
///
/// # Errors
///
/// Returns `Err(Option<PipeAttachment>), FileStatusCode)` when validation, decoding, or execution fails.
#[cfg(target_family = "wasm")]
pub(super) fn open_wasm_rpc_pipe_command_target(
    direction: PipeDirection,
    command: &str,
    mode: OpenMode,
) -> core::result::Result<(PathBuf, Option<PipeAttachment>), FileStatusCode> {
    match direction {
        PipeDirection::ReadFromCommand => {
            if mode != OpenMode::Input {
                return Err(FileStatusKind::OpenPermissionDenied37.code());
            }
            let Some((_, stdout)) =
                crate::wasm_host_abi::try_wasm_host_rpc_exec(command, Some(&[]), true)
            else {
                return Err(FileStatusKind::OpenPermissionDenied37.code());
            };
            let tmp = make_temp_pipe_path("in");
            crate::rt_pal::rt_fs_write(&tmp, &stdout)
                .map_err(|_err| FileStatusKind::PermanentError30.code())?;
            Ok((
                tmp.clone(),
                Some(PipeAttachment::InputTemp {
                    temp_path: tmp,
                    concat_parts: Vec::new(),
                }),
            ))
        }
        PipeDirection::WriteToCommand => {
            if !matches!(mode, OpenMode::Output | OpenMode::Extend) {
                return Err(FileStatusKind::OpenPermissionDenied37.code());
            }
            let cmd = command.trim_start_matches('>').trim();
            if is_missing_local_command(cmd) {
                return Err(FileStatusKind::OpenPermissionDenied37.code());
            }
            let _ignored = HostStdoutWriter.flush();
            let tmp = make_temp_pipe_path("out");
            crate::rt_pal::rt_fs_write(&tmp, b"")
                .map_err(|_err| FileStatusKind::PermanentError30.code())?;
            Ok((
                tmp.clone(),
                Some(PipeAttachment::WasmHostRpcPipe {
                    temp_path: tmp,
                    command: String::from(cmd),
                    is_bidi: false,
                    stdin_buf: Vec::new(),
                    stdout_reader: None,
                }),
            ))
        }
        PipeDirection::BidirectionalCommand => {
            if mode == OpenMode::Input {
                let Some((_, stdout)) =
                    crate::wasm_host_abi::try_wasm_host_rpc_exec(command, Some(&[]), true)
                else {
                    return Err(FileStatusKind::OpenPermissionDenied37.code());
                };
                let tmp = make_temp_pipe_path("in");
                crate::rt_pal::rt_fs_write(&tmp, &stdout)
                    .map_err(|_err| FileStatusKind::PermanentError30.code())?;
                return Ok((
                    tmp.clone(),
                    Some(PipeAttachment::InputTemp {
                        temp_path: tmp,
                        concat_parts: Vec::new(),
                    }),
                ));
            }
            let _ignored = HostStdoutWriter.flush();
            let tmp = make_temp_pipe_path("bidi");
            crate::rt_pal::rt_fs_write(&tmp, b"")
                .map_err(|_err| FileStatusKind::PermanentError30.code())?;
            Ok((
                tmp.clone(),
                Some(PipeAttachment::WasmHostRpcPipe {
                    temp_path: tmp,
                    command: String::from(command),
                    is_bidi: mode == OpenMode::Io,
                    stdin_buf: Vec::new(),
                    stdout_reader: None,
                }),
            ))
        }
    }
}
