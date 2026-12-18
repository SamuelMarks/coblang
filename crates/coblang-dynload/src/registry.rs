//! Audited in-binary and shared-library dynamic `CALL` / `CANCEL` module registry.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock, RwLockReadGuard, RwLockWriteGuard};

use coblang_common::{CoblangError, Result};

use crate::{
    LoadedModuleHandle, ResolvedEntrySymbol, SymbolVisibilityScope, preload_module_with_scope,
    resolve_and_load_module, resolve_and_load_module_external_only, resolve_in_current_process,
    split_cobol_search_path_list,
};

/// Outcome of a COBOL `CANCEL` operation against [`DynamicModuleRegistry`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CancelOutcome {
    /// Target matched an in-binary or in-process COBOL module and executed its reset hook if present.
    ResetInBinary,
    /// Target matched a dynamically loaded shared object, invoked any reset hook, and unloaded the DSO.
    UnloadedDynamic,
    /// Target was not active (ISO 2023 `CANCEL` no-op).
    NotActive,
}

/// ISO COBOL contained-program callability rule (`IS COMMON` vs private child).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ContainedVisibility {
    /// Callable only by the immediate enclosing parent program.
    Private,
    /// Callable by the immediate enclosing parent and any sibling/descendant inside that parent (`IS COMMON`).
    Common,
}

/// Containment metadata recorded for a nested COBOL program.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ContainmentRule {
    /// Uppercase `PROGRAM-ID` of the immediate enclosing parent program (`None` for top-level).
    parent: Option<String>,
    /// `IS COMMON` vs private visibility.
    visibility: ContainedVisibility,
}

/// Run-unit dynamic module table resolving in-binary registered modules first, followed by
///
/// `COB_PRE_LOAD` libraries, cached shared objects (including alternate `ENTRY` points),
/// current-process symbols, and `-M` / `COB_LIBRARY_PATH` / `.` DSOs.
#[derive(Debug)]
pub struct DynamicModuleRegistry {
    /// Statically or explicitly registered in-binary COBOL/runtime modules keyed by uppercase name.
    in_binary: BTreeMap<String, ResolvedEntrySymbol>,
    /// Reverse index mapping exposed code/C-alias pointer addresses to `(entry, uppercase_name)`.
    code_ptr_index: BTreeMap<usize, (ResolvedEntrySymbol, String)>,
    /// Contained-program hierarchy rules keyed by uppercase `PROGRAM-ID`.
    containment: BTreeMap<String, ContainmentRule>,
    /// Alternate `ENTRY` ownership map (`UPPER_ENTRY_NAME -> UPPER_OWNER_PROGRAM_ID`).
    entry_owners: BTreeMap<String, String>,
    /// Explicit `-M <dir>` module search directories prepended ahead of `COB_LIBRARY_PATH`.
    extra_search_dirs: Vec<PathBuf>,
    /// Preloaded shared objects (`COB_PRE_LOAD`) searched in exact preload order.
    preloaded_dsos: Vec<(String, LoadedModuleHandle)>,
    /// Active dynamically loaded modules retained until `CANCEL` or `cob_tidy`.
    dso_cache: BTreeMap<String, (LoadedModuleHandle, ResolvedEntrySymbol)>,
    /// Deterministic insertion order of `dso_cache` keys for alternate `ENTRY` scanning.
    dso_order: Vec<String>,
    /// Uppercase stems of subdirectory-staged `.wasm`/`.so` modules activated via directory-qualified `CALL "DIR/SUB"`.
    activated_subdir_modules: BTreeSet<String>,
}

impl Default for DynamicModuleRegistry {
    /// Creates an empty [`DynamicModuleRegistry`].
    fn default() -> Self {
        Self::new()
    }
}

impl DynamicModuleRegistry {
    /// Creates an empty [`DynamicModuleRegistry`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            in_binary: BTreeMap::new(),
            code_ptr_index: BTreeMap::new(),
            containment: BTreeMap::new(),
            entry_owners: BTreeMap::new(),
            extra_search_dirs: Vec::new(),
            preloaded_dsos: Vec::new(),
            dso_cache: BTreeMap::new(),
            dso_order: Vec::new(),
            activated_subdir_modules: BTreeSet::new(),
        }
    }

    /// Indexes both internal and C-callable addresses of `entry` under `upper_key`.
    ///
    /// # Arguments
    ///
    /// * `upper_key` - Uppercase logical program or `ENTRY` name.
    /// * `entry` - Resolved entrypoint descriptor.
    fn index_code_ptrs(&mut self, upper_key: &str, entry: ResolvedEntrySymbol) {
        let fn_addr = entry.as_fn_ptr().expose_provenance();
        self.code_ptr_index
            .insert(fn_addr, (entry, String::from(upper_key)));
        if let Some(alias_addr) = entry.c_alias_addr() {
            self.code_ptr_index
                .insert(alias_addr, (entry, String::from(upper_key)));
        }
    }

    /// Registers an in-binary module or `ENTRY` point that takes precedence over external DSOs.
    ///
    /// # Arguments
    ///
    /// * `module_name` - Logical COBOL `PROGRAM-ID` or `ENTRY` name.
    /// * `entry` - Resolved in-binary entrypoint descriptor.
    pub fn register_in_binary(&mut self, module_name: &str, entry: ResolvedEntrySymbol) {
        let key = module_name.trim().to_ascii_uppercase();
        if !key.is_empty() {
            self.index_code_ptrs(&key, entry);
            self.in_binary.insert(key, entry);
        }
    }

    /// Records the parent-child containment relationship and `COMMON` attribute of `program_name`.
    ///
    /// # Arguments
    ///
    /// * `program_name` - Child or root `PROGRAM-ID`.
    /// * `parent_program` - Immediate enclosing parent `PROGRAM-ID` (`None` for top-level).
    /// * `visibility` - [`ContainedVisibility`] (`Common` vs `Private`).
    pub fn register_containment_rule(
        &mut self,
        program_name: &str,
        parent_program: Option<&str>,
        visibility: ContainedVisibility,
    ) {
        let key = program_name.trim().to_ascii_uppercase();
        if key.is_empty() {
            return;
        }
        let parent = parent_program
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_uppercase);
        self.containment
            .insert(key, ContainmentRule { parent, visibility });
    }

    /// Records that alternate `ENTRY` `entry_name` belongs to `owner_program`.
    ///
    /// # Arguments
    ///
    /// * `entry_name` - Alternate `ENTRY` identifier.
    /// * `owner_program` - Enclosing `PROGRAM-ID`.
    pub fn register_entry_owner(&mut self, entry_name: &str, owner_program: &str) {
        let e_key = entry_name.trim().to_ascii_uppercase();
        let o_key = owner_program.trim().to_ascii_uppercase();
        if !e_key.is_empty() && !o_key.is_empty() {
            self.entry_owners.insert(e_key, o_key);
        }
    }

    /// Resolves `name` to its owning uppercase `PROGRAM-ID` (mapping `ENTRY` names to their owner).
    ///
    /// # Arguments
    ///
    /// * `name` - Program or alternate `ENTRY` identifier.
    #[must_use]
    pub fn canonical_owner(&self, name: &str) -> String {
        let key = name.trim().to_ascii_uppercase();
        self.entry_owners.get(&key).cloned().unwrap_or(key)
    }

    /// Returns `true` if `descendant_upper` is strictly nested inside `ancestor_upper`.
    ///
    /// # Arguments
    ///
    /// * `descendant_upper` - Candidate nested `PROGRAM-ID` (uppercase).
    /// * `ancestor_upper` - Candidate enclosing `PROGRAM-ID` (uppercase).
    #[must_use]
    fn is_strict_descendant_of(&self, descendant_upper: &str, ancestor_upper: &str) -> bool {
        let mut cur = self
            .containment
            .get(descendant_upper)
            .and_then(|r| r.parent.as_deref());
        let mut guard = 0_usize;
        while let Some(p) = cur {
            if p == ancestor_upper {
                return true;
            }
            guard = guard.saturating_add(1);
            if guard > self.containment.len() {
                break;
            }
            cur = self.containment.get(p).and_then(|r| r.parent.as_deref());
        }
        false
    }

    /// Checks ISO COBOL / `GnuCOBOL` contained-program & nested-`ENTRY` visibility for `target`
    /// when called from `caller`.
    ///
    /// # Arguments
    ///
    /// * `target` - Target `PROGRAM-ID` or `ENTRY` name.
    /// * `caller` - Optional caller `PROGRAM-ID` or `ENTRY` name (`None` for external C caller).
    #[must_use]
    pub fn is_callable_from(&self, target: &str, caller: Option<&str>) -> bool {
        let target_key = target.trim().to_ascii_uppercase();
        let is_alt_entry = self.entry_owners.contains_key(&target_key);
        let target_owner = self
            .entry_owners
            .get(&target_key)
            .map_or(target_key.as_str(), String::as_str);

        let Some(rule) = self.containment.get(target_owner) else {
            return true;
        };
        let Some(parent_prog) = rule.parent.as_deref() else {
            return true;
        };
        // Alternate `ENTRY` statements inside contained programs are not externally callable in GnuCOBOL (`0031`).
        let Some(raw_caller) = caller.map(str::trim).filter(|s| !s.is_empty()) else {
            return false;
        };
        let caller_owner = self.canonical_owner(raw_caller);
        if is_alt_entry {
            return caller_owner == target_owner;
        }
        if caller_owner == parent_prog {
            return true;
        }
        rule.visibility == ContainedVisibility::Common
            && caller_owner != target_owner
            && self.is_strict_descendant_of(&caller_owner, parent_prog)
    }

    /// Looks up a previously indexed [`ResolvedEntrySymbol`] and its uppercase name by code pointer.
    ///
    /// # Arguments
    ///
    /// * `code_addr` - Candidate function or C-alias pointer address.
    #[must_use]
    pub fn lookup_by_code_ptr(&self, code_addr: usize) -> Option<(ResolvedEntrySymbol, String)> {
        self.code_ptr_index.get(&code_addr).cloned()
    }

    /// Replaces the explicit `-M` module search directory list.
    ///
    /// # Arguments
    ///
    /// * `dirs` - Ordered `-M` directory paths searched ahead of `COB_LIBRARY_PATH`.
    pub fn set_extra_search_dirs(&mut self, dirs: Vec<PathBuf>) {
        self.extra_search_dirs = dirs;
    }

    /// Returns the configured `-M` extra module search directories.
    #[must_use]
    pub fn extra_search_dirs(&self) -> &[PathBuf] {
        &self.extra_search_dirs
    }

    /// Builds the ordered DSO search list combining `-M` directories, `COB_LIBRARY_PATH`, and `.`.
    ///
    /// # Arguments
    ///
    /// * `env_lib_path` - Optional `:`-separated `COB_LIBRARY_PATH` string.
    #[must_use]
    pub fn build_search_dirs(&self, env_lib_path: Option<&str>) -> Vec<PathBuf> {
        let mut dirs = self.extra_search_dirs.clone();
        if let Some(raw) = env_lib_path {
            dirs.extend(split_cobol_search_path_list(raw));
        }
        dirs.push(PathBuf::from("."));
        dirs
    }

    /// Preloads `:`-separated module specifications (`COB_PRE_LOAD`) in order, skipping already-preloaded
    /// keys and returning any specifications that failed to load.
    ///
    /// # Arguments
    ///
    /// * `preload_spec` - Optional `:`-separated `COB_PRE_LOAD` string.
    /// * `env_lib_path` - Optional `COB_LIBRARY_PATH` string.
    /// * `scope` - [`SymbolVisibilityScope`] (`Local` vs `Global` from `COB_LOAD_GLOBAL`).
    #[must_use]
    pub fn apply_preload_list(
        &mut self,
        preload_spec: Option<&str>,
        env_lib_path: Option<&str>,
        scope: SymbolVisibilityScope,
    ) -> Vec<String> {
        let Some(raw) = preload_spec else {
            return Vec::new();
        };
        let dirs = self.build_search_dirs(env_lib_path);
        let mut failed = Vec::new();
        for seg_pb in split_cobol_search_path_list(raw) {
            let seg = seg_pb.to_string_lossy();
            let key = seg.to_ascii_uppercase();
            if self.preloaded_dsos.iter().any(|(k, _)| k == &key) {
                continue;
            }
            match preload_module_with_scope(&seg, &dirs, scope) {
                Ok(handle) => self.preloaded_dsos.push((key, handle)),
                Err(_) => failed.push(seg.into_owned()),
            }
        }
        failed
    }

    /// Probes `in_binary` and `dso_cache` under a shared read lock without performing `dlopen` / `LoadLibraryExW`.
    ///
    /// # Arguments
    ///
    /// * `target` - Unquoted COBOL `CALL` target name.
    /// * `caller` - Optional caller `PROGRAM-ID` / `ENTRY` name for visibility enforcement.
    #[must_use]
    pub fn try_resolve_cached_for_caller(
        &self,
        target: &str,
        caller: Option<&str>,
    ) -> Option<Result<ResolvedEntrySymbol>> {
        let trimmed = target.trim();
        if trimmed.is_empty() {
            return Some(Err(CoblangError::DynamicModuleLoad {
                module_name: String::new(),
                searched_paths: String::new(),
                message: String::from("empty dynamic CALL module name"),
            }));
        }
        if !self.is_callable_from(trimmed, caller) {
            let message = if self
                .entry_owners
                .contains_key(&trimmed.to_ascii_uppercase())
            {
                format!("entry symbol for `{trimmed}` is not visible to caller")
            } else {
                String::from("contained program is not visible to caller")
            };
            return Some(Err(CoblangError::DynamicModuleLoad {
                module_name: String::from(trimmed),
                searched_paths: String::new(),
                message,
            }));
        }
        let key = trimmed.to_ascii_uppercase();
        if let Some(&entry) = self.in_binary.get(&key) {
            if self.is_unactivated_subdir_only_module(&key, None) {
                return None;
            }
            return Some(Ok(entry));
        }
        if let Some(&(_, entry)) = self.dso_cache.get(&key) {
            return Some(Ok(entry));
        }
        None
    }

    /// Resolves `target` on behalf of optional `caller`, enforcing contained `COMMON` visibility
    /// and searching in-binary modules, `COB_PRE_LOAD` handles, active `dso_cache` handles
    /// (including alternate `ENTRY` points), current-process symbols, and filesystem DSOs.
    ///
    /// # Arguments
    ///
    /// * `target` - Unquoted COBOL `CALL` target name.
    /// * `caller` - Optional caller `PROGRAM-ID` / `ENTRY` name for visibility enforcement.
    /// * `env_lib_path` - Optional `COB_LIBRARY_PATH` value.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::DynamicModuleLoad`] (`EC-PROGRAM-NOT-FOUND`) when `target` is empty,
    /// hidden by contained-program visibility rules, or absent from all modules.
    pub fn resolve_module_for_caller(
        &mut self,
        target: &str,
        caller: Option<&str>,
        env_lib_path: Option<&str>,
    ) -> Result<ResolvedEntrySymbol> {
        if let Some(hit) = self.try_resolve_cached_for_caller(target, caller) {
            return hit;
        }
        let trimmed = target.trim();
        let key = trimmed.to_ascii_uppercase();
        if trimmed.contains(['/', '\\'])
            && let Some(entry) = self.try_activate_subdir_in_binary_module(trimmed, env_lib_path)
        {
            return Ok(entry);
        }
        if !trimmed.contains(['/', '\\'])
            && let Some(&entry) = self.in_binary.get(&key)
        {
            if self.is_unactivated_subdir_only_module(&key, env_lib_path) {
                return Err(CoblangError::DynamicModuleLoad {
                    module_name: String::from(trimmed),
                    searched_paths: String::from("."),
                    message: format!(
                        "module `{trimmed}` is located in a subdirectory and has not been loaded"
                    ),
                });
            }
            return Ok(entry);
        }
        if !trimmed.contains(['/', '\\'])
            && crate::lookup_static_tu_entry(&key).is_some()
            && self.is_unactivated_subdir_only_module(&key, env_lib_path)
        {
            return Err(CoblangError::DynamicModuleLoad {
                module_name: String::from(trimmed),
                searched_paths: String::from("."),
                message: format!(
                    "module `{trimmed}` is located in a subdirectory and has not been loaded"
                ),
            });
        }
        let preloaded_hit = self
            .preloaded_dsos
            .iter()
            .find_map(|(_, h)| h.lookup_entry(trimmed));
        if let Some(entry) = preloaded_hit {
            self.index_code_ptrs(&key, entry);
            return Ok(entry);
        }
        let cached_entry_hit = self.dso_order.iter().find_map(|loaded_key| {
            self.dso_cache
                .get(loaded_key)
                .and_then(|(h, _)| h.lookup_cobol_entry(trimmed))
        });
        if let Some(entry) = cached_entry_hit {
            self.index_code_ptrs(&key, entry);
            return Ok(entry);
        }
        let dirs = self.build_search_dirs(env_lib_path);
        match resolve_and_load_module(trimmed, &dirs) {
            Ok((handle, entry)) => {
                self.index_code_ptrs(&key, entry);
                self.dso_order.push(key.clone());
                self.dso_cache.insert(key, (handle, entry));
                Ok(entry)
            }
            Err(load_err) => self
                .dso_order
                .iter()
                .find_map(|loaded_key| {
                    self.dso_cache
                        .get(loaded_key)
                        .and_then(|(h, _)| h.lookup_entry(trimmed))
                })
                .map_or(Err(load_err), |entry| {
                    self.index_code_ptrs(&key, entry);
                    Ok(entry)
                }),
        }
    }

    /// Resolves `target` strictly from external shared objects (`COB_PRE_LOAD` or filesystem DSOs),
    /// bypassing `in_binary` and `resolve_in_current_process` when an in-binary nested program
    /// with the same name is hidden from the caller by ISO COBOL containment rules.
    ///
    /// # Arguments
    ///
    /// * `target` - Unquoted COBOL `CALL` target name.
    /// * `env_lib_path` - Optional `COB_LIBRARY_PATH` value.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::DynamicModuleLoad`] when `target` is empty or absent from external DSOs.
    pub fn resolve_module_external_only(
        &mut self,
        target: &str,
        env_lib_path: Option<&str>,
    ) -> Result<ResolvedEntrySymbol> {
        let trimmed = target.trim();
        if trimmed.is_empty() {
            return Err(CoblangError::DynamicModuleLoad {
                module_name: String::new(),
                searched_paths: String::new(),
                message: String::from("empty dynamic CALL module name"),
            });
        }
        let key = trimmed.to_ascii_uppercase();
        if let Some(entry) = self
            .preloaded_dsos
            .iter()
            .find_map(|(_, h)| h.lookup_entry(trimmed))
        {
            self.index_code_ptrs(&key, entry);
            return Ok(entry);
        }
        if let Some(&(_, entry)) = self.dso_cache.get(&key) {
            return Ok(entry);
        }
        let dirs = self.build_search_dirs(env_lib_path);
        let (handle, entry) = resolve_and_load_module_external_only(trimmed, &dirs)?;
        self.index_code_ptrs(&key, entry);
        self.dso_order.push(key.clone());
        self.dso_cache.insert(key, (handle, entry));
        Ok(entry)
    }

    /// Resolves `target` without caller restriction across in-binary, preloaded, cached, and filesystem DSOs.
    ///
    /// # Arguments
    ///
    /// * `target` - Unquoted COBOL `CALL` target name.
    /// * `env_lib_path` - Optional `COB_LIBRARY_PATH` value.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::DynamicModuleLoad`] when `target` is empty or cannot be resolved.
    pub fn resolve_module(
        &mut self,
        target: &str,
        env_lib_path: Option<&str>,
    ) -> Result<ResolvedEntrySymbol> {
        self.resolve_module_for_caller(target, None, env_lib_path)
    }

    /// Resets state and physically unloads `target` for COBOL `CANCEL`.
    ///
    /// # Arguments
    ///
    /// * `target` - Unquoted COBOL `CANCEL` target name.
    #[must_use]
    pub fn cancel_module(&mut self, target: &str) -> CancelOutcome {
        self.cancel_module_with_policy(target, true)
    }

    /// Resets state and optionally unloads `target` according to `physical` (`COB_PHYSICAL_CANCEL`).
    ///
    /// # Arguments
    ///
    /// * `target` - Unquoted COBOL `CANCEL` target name.
    /// * `physical` - `true` to unload (`dlclose`) matching cached DSOs; `false` for logical state reset only.
    #[must_use]
    pub fn cancel_module_with_policy(&mut self, target: &str, physical: bool) -> CancelOutcome {
        let trimmed = target.trim();
        if trimmed.is_empty() {
            return CancelOutcome::NotActive;
        }
        let key = trimmed.to_ascii_uppercase();
        // `CANCEL` of an alternate `ENTRY` point is a no-op; only primary `PROGRAM-ID`s cancel.
        if self.entry_owners.contains_key(&key) {
            return CancelOutcome::NotActive;
        }
        if let Some(&entry) = self.in_binary.get(&key) {
            if physical {
                let _ignored = self.activated_subdir_modules.remove(&key);
            }
            let _ignored = entry.reset_state();
            return CancelOutcome::ResetInBinary;
        }
        if physical {
            let _ignored = self.activated_subdir_modules.remove(&key);
            let mut removed_keys: Vec<String> = Vec::new();
            let old_cache = std::mem::take(&mut self.dso_cache);
            for (loaded_key, (handle, entry)) in old_cache {
                let sub_opt = handle.lookup_cobol_entry(trimmed);
                if loaded_key == key || sub_opt.is_some() {
                    if let Some(sub_entry) = sub_opt {
                        let _ignored = sub_entry.reset_state();
                    }
                    let _ignored = entry.reset_state();
                    removed_keys.push(loaded_key);
                } else {
                    self.dso_cache.insert(loaded_key, (handle, entry));
                }
            }
            if !removed_keys.is_empty() {
                self.dso_order
                    .retain(|k| !removed_keys.iter().any(|mk| mk == k));
                return CancelOutcome::UnloadedDynamic;
            }
        } else {
            let mut reset_any = false;
            for (loaded_key, (handle, entry)) in &self.dso_cache {
                let sub_opt = handle.lookup_cobol_entry(trimmed);
                if loaded_key == &key || sub_opt.is_some() {
                    if let Some(sub_entry) = sub_opt {
                        let _ignored = sub_entry.reset_state();
                    } else {
                        let _ignored = entry.reset_state();
                    }
                    reset_any = true;
                }
            }
            if reset_any {
                return CancelOutcome::ResetInBinary;
            }
        }
        let preloaded_hit = self
            .preloaded_dsos
            .iter()
            .find_map(|(_, h)| h.lookup_entry(trimmed));
        if let Some(entry) = preloaded_hit {
            let _ignored = entry.reset_state();
            return CancelOutcome::ResetInBinary;
        }
        if let Some((_handle, entry)) = resolve_in_current_process(trimmed) {
            if physical {
                let _ignored = self.activated_subdir_modules.remove(&key);
            }
            if entry.reset_state() {
                return CancelOutcome::ResetInBinary;
            }
        }
        CancelOutcome::NotActive
    }

    /// Checks whether `upper_key` corresponds to a statically linked WebAssembly module staged exclusively
    /// inside a subdirectory (`<dir>/<stem>.{wasm,so}` starting with `\0asm`) that has not yet been
    /// activated via a directory-qualified `CALL "DIR/SUB"`.
    ///
    /// # Arguments
    ///
    /// * `upper_key` - Uppercase module stem (e.g. `"SUB"`).
    /// * `env_lib_path` - Optional `COB_LIBRARY_PATH` value.
    #[must_use]
    pub fn is_unactivated_subdir_only_module(
        &self,
        upper_key: &str,
        env_lib_path: Option<&str>,
    ) -> bool {
        if self.activated_subdir_modules.contains(upper_key) {
            return false;
        }
        let dirs = self.build_search_dirs(env_lib_path);
        let lower_key = upper_key.to_ascii_lowercase();
        let names = [
            format!("{upper_key}.wasm"),
            format!("{upper_key}.so"),
            format!("{lower_key}.wasm"),
            format!("{lower_key}.so"),
        ];
        for dir in &dirs {
            if names.iter().any(|n| has_wasm_magic_prefix(&dir.join(n))) {
                return false;
            }
        }
        for dir in &dirs {
            let Some(entries) = crate::dynload_read_dir(dir) else {
                continue;
            };
            for sub in entries {
                if crate::dynload_is_dir(&sub)
                    && names.iter().any(|n| has_wasm_magic_prefix(&sub.join(n)))
                {
                    return true;
                }
            }
        }
        false
    }

    /// Resolves and activates a directory-qualified `CALL "DIR/SUB"` against `in_binary` when the
    /// qualified `.wasm`/`.so` artifact exists on disk inside one of the search directories.
    ///
    /// # Arguments
    ///
    /// * `qualified_target` - Directory-qualified COBOL call target (e.g. `"DIR/SUB"`).
    /// * `env_lib_path` - Optional `COB_LIBRARY_PATH` value.
    pub fn try_activate_subdir_in_binary_module(
        &mut self,
        qualified_target: &str,
        env_lib_path: Option<&str>,
    ) -> Option<ResolvedEntrySymbol> {
        let stem = Path::new(qualified_target)
            .file_stem()
            .and_then(|s| s.to_str())?
            .to_ascii_uppercase();
        let entry = self
            .in_binary
            .get(&stem)
            .copied()
            .or_else(|| crate::lookup_static_tu_entry(&stem))?;
        let dirs = self.build_search_dirs(env_lib_path);
        let cands = [
            String::from(qualified_target),
            format!("{qualified_target}.wasm"),
            format!("{qualified_target}.so"),
        ];
        let found = dirs
            .iter()
            .any(|d| cands.iter().any(|c| has_wasm_magic_prefix(&d.join(c))));
        if found {
            let _ignored = self.activated_subdir_modules.insert(stem);
            Some(entry)
        } else {
            None
        }
    }

    /// Releases all cached and preloaded dynamic handles and clears all registrations (`cob_tidy`).
    pub fn clear_all(&mut self) {
        self.dso_cache.clear();
        self.dso_order.clear();
        self.preloaded_dsos.clear();
        self.extra_search_dirs.clear();
        self.code_ptr_index.clear();
        self.containment.clear();
        self.entry_owners.clear();
        self.in_binary.clear();
        self.activated_subdir_modules.clear();
    }

    /// Releases dynamically loaded and preloaded DSO handles while resetting static in-binary registrations.
    pub fn clear_loaded_dsos(&mut self) {
        self.activated_subdir_modules.clear();
        for entry in self.in_binary.values().copied() {
            let _ignored = entry.reset_state();
        }
        for &(_, entry) in self.dso_cache.values() {
            let _ignored = entry.reset_state();
        }
        for (mod_stem, handle) in &self.preloaded_dsos {
            if let Some(entry) = handle.lookup_entry(mod_stem) {
                let _ignored = entry.reset_state();
            }
        }
        self.dso_cache.clear();
        self.dso_order.clear();
        self.preloaded_dsos.clear();
    }
}

/// Returns `true` when `err` indicates that a shared library was opened on disk, but the requested
/// entry point symbol did not exist inside it (`0032_entry_point_visibility_2`).
///
/// # Arguments
///
/// * `err` - Dynamic loader error returned by [`resolve_dynamic_module_for_caller`].
#[must_use]
pub fn is_entry_point_missing_error(err: &CoblangError) -> bool {
    matches!(
        err,
        CoblangError::DynamicModuleLoad { message, .. }
            if message.contains("entry symbol for `")
    )
}

/// Returns a reference to the process-wide [`DynamicModuleRegistry`] reader-writer lock (`Phase G7`).
#[must_use]
pub fn global_module_registry() -> &'static RwLock<DynamicModuleRegistry> {
    /// Process-wide lazy module registry singleton (`RwLock` for concurrent `pthread`/Win32 lookups).
    static REGISTRY: OnceLock<RwLock<DynamicModuleRegistry>> = OnceLock::new();
    REGISTRY.get_or_init(|| RwLock::new(DynamicModuleRegistry::new()))
}

/// Acquires a shared read guard on [`global_module_registry`], recovering cleanly if poisoned.
fn read_module_registry() -> RwLockReadGuard<'static, DynamicModuleRegistry> {
    global_module_registry()
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Acquires an exclusive write guard on [`global_module_registry`], recovering cleanly if poisoned.
fn lock_module_registry() -> RwLockWriteGuard<'static, DynamicModuleRegistry> {
    global_module_registry()
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Executes read-only `op` against [`global_module_registry`], recovering cleanly if poisoned.
///
/// # Arguments
///
/// * `op` - Closure receiving `&DynamicModuleRegistry`.
pub fn with_module_registry_read<R, F>(op: F) -> R
where
    F: FnOnce(&DynamicModuleRegistry) -> R,
{
    let guard = read_module_registry();
    op(&guard)
}

/// Executes mutating `op` against [`global_module_registry`], recovering cleanly if poisoned.
///
/// # Arguments
///
/// * `op` - Closure receiving `&mut DynamicModuleRegistry`.
pub fn with_module_registry<R, F>(op: F) -> R
where
    F: FnOnce(&mut DynamicModuleRegistry) -> R,
{
    let mut guard = lock_module_registry();
    op(&mut guard)
}

/// Registers an in-binary module in [`global_module_registry`].
///
/// # Arguments
///
/// * `module_name` - Logical COBOL `PROGRAM-ID` or `ENTRY` name.
/// * `entry` - Resolved in-binary entrypoint descriptor.
pub fn register_in_binary_module(module_name: &str, entry: ResolvedEntrySymbol) {
    with_module_registry(|reg| reg.register_in_binary(module_name, entry));
}

/// Records containment visibility metadata in [`global_module_registry`].
///
/// # Arguments
///
/// * `program_name` - Child or root `PROGRAM-ID`.
/// * `parent_program` - Optional enclosing `PROGRAM-ID`.
/// * `visibility` - [`ContainedVisibility`] (`Common` vs `Private`).
pub fn register_containment_rule_global(
    program_name: &str,
    parent_program: Option<&str>,
    visibility: ContainedVisibility,
) {
    with_module_registry(|reg| {
        reg.register_containment_rule(program_name, parent_program, visibility);
    });
}

/// Records alternate `ENTRY` ownership in [`global_module_registry`].
///
/// # Arguments
///
/// * `entry_name` - Alternate `ENTRY` identifier.
/// * `owner_program` - Enclosing `PROGRAM-ID`.
pub fn register_entry_owner_global(entry_name: &str, owner_program: &str) {
    with_module_registry(|reg| reg.register_entry_owner(entry_name, owner_program));
}

/// Resolves `name` to its owning uppercase `PROGRAM-ID` in [`global_module_registry`].
///
/// # Arguments
///
/// * `name` - Program or alternate `ENTRY` name.
#[must_use]
pub fn canonical_owner_for_target(name: &str) -> String {
    with_module_registry_read(|reg| reg.canonical_owner(name))
}

/// Looks up a registered [`ResolvedEntrySymbol`] and uppercase name by code address in [`global_module_registry`].
///
/// # Arguments
///
/// * `code_addr` - Candidate function or C-alias pointer address.
#[must_use]
pub fn lookup_registered_code_ptr(code_addr: usize) -> Option<(ResolvedEntrySymbol, String)> {
    with_module_registry_read(|reg| reg.lookup_by_code_ptr(code_addr))
        .or_else(|| crate::lookup_static_tu_code_ptr(code_addr))
}

/// Applies `COB_PRE_LOAD` specifications in [`global_module_registry`].
///
/// # Arguments
///
/// * `preload_spec` - Optional `:`-separated `COB_PRE_LOAD` string.
/// * `env_lib_path` - Optional `COB_LIBRARY_PATH` string.
/// * `scope` - [`SymbolVisibilityScope`] (`Local` vs `Global`).
#[must_use]
pub fn apply_env_preloads(
    preload_spec: Option<&str>,
    env_lib_path: Option<&str>,
    scope: SymbolVisibilityScope,
) -> Vec<String> {
    with_module_registry(|reg| reg.apply_preload_list(preload_spec, env_lib_path, scope))
}

/// Updates explicit `-M` search directories in [`global_module_registry`].
///
/// # Arguments
///
/// * `dirs` - Ordered `-M` search directories.
pub fn set_extra_module_search_dirs(dirs: Vec<PathBuf>) {
    with_module_registry(|reg| reg.set_extra_search_dirs(dirs));
}

/// Resolves a dynamic `CALL` target through [`global_module_registry`] without caller restriction.
///
/// # Arguments
///
/// * `target` - Unquoted COBOL `CALL` target name.
/// * `env_lib_path` - Optional `COB_LIBRARY_PATH` environment string.
///
/// # Errors
///
/// Returns [`CoblangError::DynamicModuleLoad`] when `target` cannot be resolved.
pub fn resolve_dynamic_module(
    target: &str,
    env_lib_path: Option<&str>,
) -> Result<ResolvedEntrySymbol> {
    resolve_dynamic_module_for_caller(target, None, env_lib_path)
}

/// Resolves a dynamic `CALL` target strictly from external shared objects (`COB_PRE_LOAD` or DSOs)
/// through [`global_module_registry`].
///
/// # Arguments
///
/// * `target` - Unquoted COBOL `CALL` target name.
/// * `env_lib_path` - Optional `COB_LIBRARY_PATH` environment string.
///
/// # Errors
///
/// Returns [`CoblangError::DynamicModuleLoad`] when `target` cannot be resolved externally.
pub fn resolve_dynamic_module_external_only(
    target: &str,
    env_lib_path: Option<&str>,
) -> Result<ResolvedEntrySymbol> {
    with_module_registry(|reg| reg.resolve_module_external_only(target, env_lib_path))
}

/// Resolves a dynamic `CALL` target on behalf of `caller` through [`global_module_registry`].
///
/// # Arguments
///
/// * `target` - Unquoted COBOL `CALL` target name.
/// * `caller` - Optional caller `PROGRAM-ID` or `ENTRY` name.
/// * `env_lib_path` - Optional `COB_LIBRARY_PATH` environment string.
///
/// # Errors
///
/// Returns [`CoblangError::DynamicModuleLoad`] when `target` is hidden or cannot be resolved.
pub fn resolve_dynamic_module_for_caller(
    target: &str,
    caller: Option<&str>,
    env_lib_path: Option<&str>,
) -> Result<ResolvedEntrySymbol> {
    if let Some(hit) =
        with_module_registry_read(|reg| reg.try_resolve_cached_for_caller(target, caller))
    {
        return hit;
    }
    with_module_registry(|reg| reg.resolve_module_for_caller(target, caller, env_lib_path))
}

/// Performs COBOL `CANCEL` state reset and/or DSO unload on `target` in [`global_module_registry`].
///
/// # Arguments
///
/// * `target` - Unquoted COBOL `CANCEL` target name.
#[must_use]
pub fn cancel_dynamic_module(target: &str) -> CancelOutcome {
    with_module_registry(|reg| reg.cancel_module(target))
}

/// Clears cached dynamic shared objects from [`global_module_registry`].
pub fn clear_dynamic_module_registry() {
    with_module_registry(DynamicModuleRegistry::clear_loaded_dsos);
}

/// Returns `true` when `path` is a regular file beginning with the 4-byte `\0asm` WebAssembly magic header.
///
/// # Arguments
///
/// * `path` - Candidate filesystem path.
#[must_use]
fn has_wasm_magic_prefix(path: &Path) -> bool {
    crate::dynload_read_prefix4(path) == Some(*b"\0asm")
}
