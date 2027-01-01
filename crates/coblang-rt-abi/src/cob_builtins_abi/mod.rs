//! Clean-room `SYSTEM`, `CBL_*`, and `C$*` (`C_*`) built-in runtime subroutines (`Milestone M11`).

/// Submodule `c_dollar_and_x91` of `cob_builtins_abi`.
mod c_dollar_and_x91;

/// Submodule `c_dollar_and_x91_part2` of `cob_builtins_abi`.
mod c_dollar_and_x91_part2;

/// Submodule `cbl_file_ops` of `cob_builtins_abi`.
mod cbl_file_ops;

/// Submodule `cbl_mem_bit_str` of `cob_builtins_abi`.
mod cbl_mem_bit_str;

/// Submodule `proc_tty_and_getopt` of `cob_builtins_abi`.
mod proc_tty_and_getopt;

pub use self::c_dollar_and_x91::{
    CBL_ERROR_PROC, CBL_EXIT_PROC, CBL_GC_GETOPT, dispatch_x91_builtin,
    encode_instab_preserving_tabs, error_proc_with_sizes, exit_proc_with_sizes, getopt_with_meta,
    has_unescaped_ls_nulls_control_byte, hosted_with_sizes, is_x91_target_name,
    parse_getopt_long_table,
};

#[cfg(not(target_family = "wasm"))]
use self::c_dollar_and_x91_part2::init_builtin_cbl_subroutines;

pub use self::c_dollar_and_x91_part2::{
    builtin_zero_arg_entry, ensure_all_runtime_builtins_registered, invoke_builtin_via_thunk,
    refresh_open_x91_line_seq_file, thunk_builtin_cob_getenv,
};

pub use self::cbl_file_ops::{
    C_JUSTIFY, C_TOLOWER, C_TOUPPER, CBL_AND, CBL_CLOSE_FILE, CBL_CREATE_FILE, CBL_EQ, CBL_IMP,
    CBL_NIMP, CBL_NOR, CBL_NOT, CBL_OPEN_FILE, CBL_OR, CBL_READ_FILE, CBL_TOLOWER, CBL_TOUPPER,
    CBL_WRITE_FILE, CBL_XOR, SYSTEM,
};

#[cfg(not(target_family = "wasm"))]
pub use self::cbl_file_ops::{SystemExecMode, prepare_native_system_command};

pub use self::cbl_mem_bit_str::{
    C_CALLEDBY, C_COPY, C_DELETE, C_FILEINFO, C_GETPID, C_MAKEDIR, C_NARG, C_PARAMSIZE,
    C_PRINTABLE, C_SLEEP, CBL_CHANGE_DIR, CBL_CHECK_FILE_EXIST, CBL_COPY_FILE, CBL_CREATE_DIR,
    CBL_DELETE_DIR, CBL_DELETE_FILE, CBL_FLUSH_FILE, CBL_GC_NANOSLEEP, CBL_GET_CURRENT_DIR,
    CBL_OC_NANOSLEEP, CBL_RENAME_FILE, cbl_flush_result_to_status, cobol_sleep_second_duration,
    decode_sleep_u64, nanosleep_with_meta, resolve_invoke_scalar_arg, sleep_with_meta,
};

pub use self::proc_tty_and_getopt::{
    CBL_ALLOC_MEM, CBL_FREE_MEM, CBL_GC_FORK, CBL_GC_HOSTED, CBL_GC_WAITPID, CBL_OC_DUMP,
    CBL_OC_HOSTED, dispatch_builtin_from_call_invoke, hosted_cobol_errno_ptr,
    read_signed_int_sized, sync_hosted_errno_after_c_call, sync_hosted_errno_before_c_call,
    try_dispatch_builtin_c_abi, try_dispatch_builtin_with_meta, write_signed_int_sized,
};

/// Byte-order mode for `CBL_READ_FILE` / `CBL_WRITE_FILE` integer parameters (`COMP-5` vs `COMP-X`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CblIntEndian {
    /// Host-native endianness (`COMP-5` or direct C caller).
    Native,
    /// Network / `COMP-X` big-endian byte order.
    BigEndian,
}

/// Environment lookup adapter consulting `coblang-rt-core` `SET ENVIRONMENT` overrides before `std::env`.
struct CblEnvLookup;

/// Endian-normalized 4-byte `errno` mirror shared by COBOL `CBL_GC_HOSTED("errno")` and `EXTERNAL AS "errno"`.
static HOSTED_COB_ERRNO: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Tracks whether the active COBOL run unit encodes `USAGE BINARY-LONG` in big-endian (`true` by default in `gnu`).
pub static HOSTED_ERRNO_BIG_ENDIAN: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(true);

/// Byte size of one 64-bit COBOL `CBL_GC_GETOPT` `OPTIONRECORD` (`25 + 1 + 8 + 4 = 38`).
const GETOPT_LONGOPT_RECORD_BYTES: usize = 25 + 1 + size_of::<usize>() + 4;

/// Persistent `CBL_GC_GETOPT` cursor across sequential `CALL 'CBL_GC_GETOPT'` invocations.
#[derive(Debug, Default)]
struct GetoptCursorState {
    /// Snapshot of `rt.args()` active for the current scan.
    argv_snapshot: Vec<String>,
    /// Current 1-based index into `argv_snapshot` (`0` when uninitialized).
    arg_idx: usize,
    /// Current byte index inside a clustered short-option token `"-jkl"`.
    short_pos: usize,
}

/// Parsed long-option descriptor from a `38`-byte COBOL `OPTIONRECORD`.
#[derive(Debug, Clone)]
pub struct ParsedLongOpt {
    /// Trimmed option name (`""` terminates the array).
    pub name: String,
    /// `0` = no arg, `1` = required arg, `2` = optional arg.
    pub has_val: u8,
    /// Optional target pointer receiving `val_bytes`.
    pub val_ptr: usize,
    /// `4`-byte `VAL` payload.
    pub val_bytes: [u8; 4],
}

/// Output buffer descriptors passed into [`CBL_GC_GETOPT`] step helpers.
struct GetoptOutputSlices {
    /// Optional `LONGIND` output pointer.
    longind_ptr: *mut u8,
    /// Byte width of `longind_ptr`.
    longind_len: usize,
    /// Whether `longind_ptr` uses big-endian integer encoding.
    longind_be: bool,
    /// Optional `RETURN-CHAR` output pointer.
    retchar_ptr: *mut u8,
    /// Byte width of `retchar_ptr`.
    retchar_len: usize,
    /// Optional `OPT-VAL` output pointer.
    optval_ptr: *mut u8,
    /// Byte width of `optval_len`.
    optval_len: usize,
}

/// Magic tag identifying a [`CobX91FileBridge`] descriptor materialized by `lower_m11` (`"X91FBRDG"`).
pub const COB_X91_FILE_BRIDGE_MAGIC: u64 = 0x5839_3146_4252_4447;

/// Clean-room `#[repr(C)]` file-connector bridge descriptor passed for `FD` arguments in `CALL X"91"`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CobX91FileBridge {
    /// Fixed [`COB_X91_FILE_BRIDGE_MAGIC`] sentinel.
    pub magic: u64,
    /// Non-zero when the file connector has `ORGANIZATION IS LINE SEQUENTIAL`.
    pub is_line_sequential: u64,
    /// Serialized `FileConnectorWireSpec` bytes pointer.
    pub spec_ptr: *const u8,
    /// Byte length of `spec_ptr`.
    pub spec_len: usize,
    /// Dynamic `ASSIGN` path buffer pointer (or null when literal).
    pub dyn_ptr: *const u8,
    /// Byte length of `dyn_ptr`.
    pub dyn_len: usize,
    /// Optional 2-byte `FILE STATUS` variable pointer.
    pub status_ptr: *mut u8,
}

/// Map of canonical file paths to `(space_substituted_bytes, literal_tab_preserved_bytes)`.
type PendingInstabMap = std::collections::BTreeMap<std::path::PathBuf, (Vec<u8>, Vec<u8>)>;

/// Pending literal-tab-preserving `COB_LS_INSTAB` payload `(buggy_bytes, exact_bytes)` keyed by canonical path.
static PENDING_X91_INSTAB_FIX: std::sync::OnceLock<std::sync::Mutex<PendingInstabMap>> =
    std::sync::OnceLock::new();

/// Generates uniform `CobolThunkFn` (`unsafe extern "C" fn(i32, *const u64) -> i64`) adapters for built-in subroutines.
macro_rules! define_builtin_cbl_thunks {
    ($(($fn_name:ident, $primary:literal $(, $alias:literal)*)),* $(,)?) => {
        $(
            /// Uniform `CobolThunkFn` adapter forwarding to [`invoke_builtin_via_thunk`].
            ///
            /// # Arguments
            ///
            /// * `param_count` - Number of `u64` argument words supplied in `param_words`.
            /// * `param_words` - Pointer to `param_count` 64-bit argument words.
            ///
            /// # Safety
            ///
            /// Must uphold the pointer validity contract of [`invoke_builtin_via_thunk`].
            #[doc(hidden)]
            #[must_use]
            #[expect(
                unsafe_code,
                reason = "Forwards `CobolThunkFn` frame words directly to `invoke_builtin_via_thunk`."
            )]
            pub unsafe extern "C" fn $fn_name(param_count: i32, param_words: *const u64) -> i64 {
                // SAFETY: `CobolThunkFn` caller guarantees `(param_count, param_words)` frame validity.
                unsafe { invoke_builtin_via_thunk($primary, param_count, param_words) }
            }
        )*

        /// Registers all built-in `SYSTEM`, `CBL_*`, and `C$*` (`C_*`) runtime subroutines.
        ///
        /// Populates [`coblang_dynload::register_in_binary_module`] with exact-signature `CobolThunkFn` adapters
        /// (preventing WebAssembly `call_indirect` arity traps and `dlopen(NULL)` dependencies).
        pub fn register_all_builtin_cbl_subroutines() {
            use coblang_dynload::{ResolvedEntrySymbol, ResolvedTargetKind, register_in_binary_module};
            $(
                let sym = ResolvedEntrySymbol::from_thunk(builtin_zero_arg_entry, $fn_name, None);
                register_in_binary_module($primary, sym);
                $(
                    register_in_binary_module($alias, sym);
                )*
            )*
            let getenv_sym = ResolvedEntrySymbol::from_thunk(
                builtin_zero_arg_entry,
                thunk_builtin_cob_getenv,
                None,
            )
            .with_target_kind(ResolvedTargetKind::CompanionC);
            register_in_binary_module("cob_getenv", getenv_sym);
        }
    };
}

define_builtin_cbl_thunks!(
    (thunk_builtin_system, "SYSTEM"),
    (thunk_builtin_cbl_and, "CBL_AND"),
    (thunk_builtin_cbl_or, "CBL_OR"),
    (thunk_builtin_cbl_xor, "CBL_XOR"),
    (thunk_builtin_cbl_eq, "CBL_EQ"),
    (thunk_builtin_cbl_not, "CBL_NOT"),
    (thunk_builtin_cbl_imp, "CBL_IMP"),
    (thunk_builtin_cbl_nimp, "CBL_NIMP"),
    (thunk_builtin_cbl_nor, "CBL_NOR"),
    (
        thunk_builtin_cbl_toupper,
        "CBL_TOUPPER",
        "C$TOUPPER",
        "C_TOUPPER"
    ),
    (
        thunk_builtin_cbl_tolower,
        "CBL_TOLOWER",
        "C$TOLOWER",
        "C_TOLOWER"
    ),
    (thunk_builtin_cbl_alloc_mem, "CBL_ALLOC_MEM"),
    (thunk_builtin_cbl_free_mem, "CBL_FREE_MEM"),
    (thunk_builtin_cbl_open_file, "CBL_OPEN_FILE"),
    (thunk_builtin_cbl_create_file, "CBL_CREATE_FILE"),
    (thunk_builtin_cbl_read_file, "CBL_READ_FILE"),
    (thunk_builtin_cbl_write_file, "CBL_WRITE_FILE"),
    (thunk_builtin_cbl_close_file, "CBL_CLOSE_FILE"),
    (thunk_builtin_cbl_flush_file, "CBL_FLUSH_FILE"),
    (thunk_builtin_cbl_delete_file, "CBL_DELETE_FILE"),
    (thunk_builtin_cbl_copy_file, "CBL_COPY_FILE"),
    (thunk_builtin_cbl_rename_file, "CBL_RENAME_FILE"),
    (thunk_builtin_cbl_check_file_exist, "CBL_CHECK_FILE_EXIST"),
    (thunk_builtin_cbl_change_dir, "CBL_CHANGE_DIR"),
    (thunk_builtin_cbl_create_dir, "CBL_CREATE_DIR"),
    (thunk_builtin_cbl_delete_dir, "CBL_DELETE_DIR"),
    (thunk_builtin_cbl_get_current_dir, "CBL_GET_CURRENT_DIR"),
    (
        thunk_builtin_cbl_oc_nanosleep,
        "CBL_OC_NANOSLEEP",
        "CBL_GC_NANOSLEEP"
    ),
    (thunk_builtin_cbl_oc_dump, "CBL_OC_DUMP"),
    (thunk_builtin_cbl_gc_window, "CBL_GC_WINDOW"),
    (thunk_builtin_cbl_gc_set_scr_size, "CBL_GC_SET_SCR_SIZE"),
    (thunk_builtin_cbl_get_csr_pos, "CBL_GET_CSR_POS"),
    (thunk_builtin_cbl_get_prog_info, "CBL_GET_PROGRAM_INFO"),
    (thunk_builtin_c_narg, "C$NARG", "C_NARG"),
    (thunk_builtin_c_paramsize, "C$PARAMSIZE", "C_PARAMSIZE"),
    (thunk_builtin_c_calledby, "C$CALLEDBY", "C_CALLEDBY"),
    (thunk_builtin_c_justify, "C$JUSTIFY", "C_JUSTIFY"),
    (thunk_builtin_c_printable, "C$PRINTABLE", "C_PRINTABLE"),
    (thunk_builtin_c_makedir, "C$MAKEDIR", "C_MAKEDIR"),
    (thunk_builtin_c_copy, "C$COPY", "C_COPY"),
    (thunk_builtin_c_delete, "C$DELETE", "C_DELETE"),
    (thunk_builtin_c_fileinfo, "C$FILEINFO", "C_FILEINFO"),
    (thunk_builtin_c_getpid, "C$GETPID", "C_GETPID"),
    (thunk_builtin_c_sleep, "C$SLEEP", "C_SLEEP"),
);

/// Linker-retained constructor pointer ensuring [`init_builtin_cbl_subroutines`] runs before `main()`.
#[cfg(not(target_family = "wasm"))]
#[used]
#[cfg_attr(target_os = "macos", unsafe(link_section = "__DATA,__mod_init_func"))]
#[cfg_attr(target_os = "linux", unsafe(link_section = ".init_array"))]
#[cfg_attr(windows, unsafe(link_section = ".CRT$XCU"))]
#[expect(
    unsafe_code,
    reason = "Standard Mach-O `__DATA,__mod_init_func` / ELF `.init_array` / PE `.CRT$XCU` initializer pointer."
)]
static BUILTIN_CBL_INIT: extern "C" fn() = init_builtin_cbl_subroutines;
