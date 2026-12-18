//! Pure-safe Visual Studio Build Tools, Windows 10/11 SDK, `lld-link`/`link.exe`, and `clang-cl`/`cl.exe` discovery.

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::process::Command;

use coblang_common::{CCompilerFlavor, CoblangError, LinkerFlavor, Result, TargetArch};

/// Filesystem and `vswhere.exe` abstraction enabling 100% deterministic unit testing on all host OSes.
pub trait MsvcFsProbe {
    /// Returns `true` if `path` exists and is a regular file.
    ///
    /// # Arguments
    ///
    /// * `path` - Candidate file path.
    fn is_file(&self, path: &Path) -> bool;

    /// Returns `true` if `path` exists and is a directory.
    ///
    /// # Arguments
    ///
    /// * `path` - Candidate directory path.
    fn is_dir(&self, path: &Path) -> bool;

    /// Lists child entry names inside `dir` (returning an empty vector if unreadable).
    ///
    /// # Arguments
    ///
    /// * `dir` - Directory to enumerate.
    fn list_dir_names(&self, dir: &Path) -> Vec<String>;

    /// Queries `vswhere.exe` for the latest Visual Studio installation root containing VC tools.
    fn query_vswhere_install_path(&self) -> Option<PathBuf>;
}

/// Production [`MsvcFsProbe`] backed by `std::fs` and `vswhere.exe`.
#[derive(Debug, Clone)]
pub struct HostMsvcFsProbe {
    /// Path to `vswhere.exe` (`C:\Program Files (x86)\Microsoft Visual Studio\Installer\vswhere.exe`).
    pub vswhere_path: PathBuf,
}

impl Default for HostMsvcFsProbe {
    /// Constructs a [`HostMsvcFsProbe`] pointing to the canonical Visual Studio Installer `vswhere.exe` path.
    fn default() -> Self {
        Self {
            vswhere_path: PathBuf::from(
                r"C:\Program Files (x86)\Microsoft Visual Studio\Installer\vswhere.exe",
            ),
        }
    }
}

impl MsvcFsProbe for HostMsvcFsProbe {
    /// Checks `path.is_file()` on the host filesystem.
    ///
    /// # Arguments
    ///
    /// * `path` - Candidate file path.
    fn is_file(&self, path: &Path) -> bool {
        path.is_file()
    }

    /// Checks `path.is_dir()` on the host filesystem.
    ///
    /// # Arguments
    ///
    /// * `path` - Candidate directory path.
    fn is_dir(&self, path: &Path) -> bool {
        path.is_dir()
    }

    /// Reads sorted child entry names from `dir` on the host filesystem.
    ///
    /// # Arguments
    ///
    /// * `dir` - Directory path to enumerate.
    fn list_dir_names(&self, dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir).map_or_default(|entries| {
            entries
                .flatten()
                .filter_map(|e| e.file_name().into_string().ok())
                .collect()
        });
        names.sort();
        names
    }

    /// Executes `self.vswhere_path` to locate the latest Visual Studio installation path.
    fn query_vswhere_install_path(&self) -> Option<PathBuf> {
        run_vswhere_install_query(&self.vswhere_path)
    }
}

/// Runs `vswhere_bin` and returns the trimmed installation directory when exit status is `0` and non-empty.
///
/// # Arguments
///
/// * `vswhere_bin` - Executable path to `vswhere.exe`.
#[must_use]
pub fn run_vswhere_install_query(vswhere_bin: &Path) -> Option<PathBuf> {
    let out = Command::new(vswhere_bin)
        .args([
            "-latest",
            "-products",
            "*",
            "-requires",
            "Microsoft.VisualStudio.Component.VC.Tools.x86.x64",
            "-property",
            "installationPath",
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
}

/// Complete resolved MSVC & Windows SDK toolchain environment for a target architecture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MsvcEnvironmentSpec {
    /// Selected PE/COFF linker flavor (`LldLink` or `MsvcLink`).
    pub linker_flavor: LinkerFlavor,
    /// Selected companion C compiler flavor (`ClangCl` or `MsvcCl`).
    pub c_compiler_flavor: CCompilerFlavor,
    /// Resolved executable path for `lld-link.exe` or `link.exe`.
    pub linker_path: PathBuf,
    /// Resolved executable path for `clang-cl.exe` or `cl.exe`.
    pub c_compiler_path: PathBuf,
    /// Visual C++ runtime library directories (`lib/x64` or `lib/arm64`, or preconfigured `LIB` dirs).
    pub vc_lib_dirs: Vec<PathBuf>,
    /// Windows SDK `um/<arch>` library directory (`kernel32.lib`, `ws2_32.lib`, `advapi32.lib`, etc.).
    pub sdk_um_lib_dir: Option<PathBuf>,
    /// Windows Universal CRT `ucrt/<arch>` library directory (`ucrt.lib`).
    pub sdk_ucrt_lib_dir: Option<PathBuf>,
    /// Ordered C/C++ header include directories (`VC\include`, `ucrt`, `um`, `shared`).
    pub include_dirs: Vec<PathBuf>,
}

impl MsvcEnvironmentSpec {
    /// Returns all library search directories in link priority order (`vc_lib_dirs`, `um`, `ucrt`).
    #[must_use]
    pub fn all_lib_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = self.vc_lib_dirs.clone();
        if let Some(um) = &self.sdk_um_lib_dir
            && !dirs.contains(um)
        {
            dirs.push(um.clone());
        }
        if let Some(ucrt) = &self.sdk_ucrt_lib_dir
            && !dirs.contains(ucrt)
        {
            dirs.push(ucrt.clone());
        }
        dirs
    }
}

/// Splits a semicolon-delimited Windows environment path list (`LIB`, `INCLUDE`, `PATH`) into non-empty `PathBuf`s.
///
/// # Arguments
///
/// * `raw` - Semicolon-separated Windows path string.
#[must_use]
pub fn split_semicolon_paths(raw: &str) -> Vec<PathBuf> {
    raw.split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .collect()
}

/// Discovers the Visual C++ tools, Windows SDK (`um` + `ucrt`), PE linker, and C compiler for `arch`.
///
/// # Arguments
///
/// * `arch` - Target Windows architecture (`X86_64` or `Aarch64`).
/// * `prefer_lld` - Prefer `lld-link.exe` over `link.exe` when available.
/// * `env_lookup` - Callback querying environment variables (`LIB`, `INCLUDE`, `PATH`, `VCToolsInstallDir`, `WindowsSdkDir`).
/// * `fs_probe` - Filesystem and `vswhere` probe implementation.
///
/// # Errors
///
/// Returns [`CoblangError::MsvcToolchainDiscovery`] if `arch` is unsupported or VC/SDK libraries, linker, or `cl` are missing.
pub fn discover_msvc_environment(
    arch: TargetArch,
    prefer_lld: bool,
    env_lookup: &dyn Fn(&str) -> Option<String>,
    fs_probe: &dyn MsvcFsProbe,
) -> Result<MsvcEnvironmentSpec> {
    let arch_sub = match arch {
        TargetArch::X86_64 => "x64",
        TargetArch::Aarch64 => "arm64",
        TargetArch::S390x
        | TargetArch::PowerPc64Le
        | TargetArch::PowerPc64
        | TargetArch::Riscv64
        | TargetArch::X86
        | TargetArch::Arm32
        | TargetArch::Wasm32
        | TargetArch::Wasm64
        | TargetArch::Other => {
            return Err(CoblangError::MsvcToolchainDiscovery {
                component: coblang_common::MsvcDiscoveryComponent::Arch,
                reason: String::from(
                    "MSVC toolchain requires `x86_64` or `aarch64` target architecture",
                ),
            });
        }
    };

    let vc_tools_dir = locate_vc_tools_dir(env_lookup, fs_probe);
    let (vc_lib_dirs, sdk_um_lib_dir, sdk_ucrt_lib_dir) =
        resolve_msvc_lib_dirs(arch_sub, vc_tools_dir.as_deref(), env_lookup, fs_probe)?;
    let include_dirs = resolve_msvc_include_dirs(vc_tools_dir.as_deref(), env_lookup, fs_probe);
    let path_dirs = env_lookup("PATH").map_or_else(Vec::new, |p| split_semicolon_paths(&p));

    let (linker_flavor, linker_path) = resolve_msvc_linker(
        arch_sub,
        prefer_lld,
        vc_tools_dir.as_deref(),
        &path_dirs,
        fs_probe,
    )?;
    let (c_compiler_flavor, c_compiler_path) =
        resolve_msvc_c_compiler(arch_sub, vc_tools_dir.as_deref(), &path_dirs, fs_probe)?;

    Ok(MsvcEnvironmentSpec {
        linker_flavor,
        c_compiler_flavor,
        linker_path,
        c_compiler_path,
        vc_lib_dirs,
        sdk_um_lib_dir,
        sdk_ucrt_lib_dir,
        include_dirs,
    })
}

/// Locates `VCToolsInstallDir` via environment override, `vswhere.exe`, or standard Visual Studio 2022 roots.
///
/// # Arguments
///
/// * `env_lookup` - Environment lookup callback.
/// * `fs_probe` - Filesystem probe.
fn locate_vc_tools_dir(
    env_lookup: &dyn Fn(&str) -> Option<String>,
    fs_probe: &dyn MsvcFsProbe,
) -> Option<PathBuf> {
    if let Some(raw_vc) = env_lookup("VCToolsInstallDir") {
        let pb = PathBuf::from(raw_vc.trim_end_matches(['/', '\\']));
        if fs_probe.is_dir(&pb) {
            return Some(pb);
        }
    }
    let mut vs_roots = Vec::new();
    if let Some(vswhere_root) = fs_probe.query_vswhere_install_path() {
        vs_roots.push(vswhere_root);
    }
    for vs_ver in ["18", "2022"] {
        for edition in ["Enterprise", "Professional", "Community", "BuildTools"] {
            vs_roots.push(PathBuf::from(format!(
                "C:/Program Files/Microsoft Visual Studio/{vs_ver}/{edition}"
            )));
        }
    }
    for root in vs_roots {
        let msvc_parent = root.join("VC").join("Tools").join("MSVC");
        let mut versions = fs_probe.list_dir_names(&msvc_parent);
        versions.sort();
        if let Some(latest) = versions.pop() {
            let candidate = msvc_parent.join(latest);
            if fs_probe.is_dir(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

/// Resolves VC and Windows 10/11 SDK (`um` + `ucrt`) library directories from `LIB` or SDK installation roots.
///
/// # Arguments
///
/// * `arch_sub` - `"x64"` or `"arm64"`.
/// * `vc_tools_dir` - Optional resolved `VCToolsInstallDir`.
/// * `env_lookup` - Environment lookup callback.
/// * `fs_probe` - Filesystem probe.
///
/// # Errors
///
/// Returns [`CoblangError::MsvcToolchainDiscovery`] if neither ambient `LIB` nor `VC`+`ucrt` SDK directories exist.
fn resolve_msvc_lib_dirs(
    arch_sub: &str,
    vc_tools_dir: Option<&Path>,
    env_lookup: &dyn Fn(&str) -> Option<String>,
    fs_probe: &dyn MsvcFsProbe,
) -> Result<(Vec<PathBuf>, Option<PathBuf>, Option<PathBuf>)> {
    if let Some(raw_lib) = env_lookup("LIB") {
        let parsed = split_semicolon_paths(&raw_lib);
        if !parsed.is_empty() {
            let mut vc = Vec::new();
            let mut um = None;
            let mut ucrt = None;
            for dir in parsed {
                let norm = dir
                    .to_string_lossy()
                    .replace('\\', "/")
                    .to_ascii_lowercase();
                if norm.contains("/um/") {
                    um = Some(dir);
                } else if norm.contains("/ucrt/") {
                    ucrt = Some(dir);
                } else {
                    vc.push(dir);
                }
            }
            return Ok((vc, um, ucrt));
        }
    }

    let mut vc_dirs = Vec::new();
    if let Some(vc) = vc_tools_dir {
        let vc_arch = vc.join("lib").join(arch_sub);
        if fs_probe.is_dir(&vc_arch) {
            vc_dirs.push(vc_arch);
        }
    }

    let sdk_root = env_lookup("WindowsSdkDir")
        .or_else(|| env_lookup("UniversalCRTSdkDir"))
        .map_or_else(
            || PathBuf::from("C:/Program Files (x86)/Windows Kits/10"),
            |s| PathBuf::from(s.trim_end_matches(['/', '\\'])),
        );
    let sdk_ver = resolve_sdk_version(&sdk_root, env_lookup, fs_probe);
    let (mut um_dir, mut ucrt_dir) = (None, None);
    if let Some(ver) = sdk_ver {
        let cand_um = sdk_root.join("Lib").join(&ver).join("um").join(arch_sub);
        if fs_probe.is_dir(&cand_um) {
            um_dir = Some(cand_um);
        }
        let cand_ucrt = sdk_root.join("Lib").join(&ver).join("ucrt").join(arch_sub);
        if fs_probe.is_dir(&cand_ucrt) {
            ucrt_dir = Some(cand_ucrt);
        }
    }

    if vc_dirs.is_empty() || ucrt_dir.is_none() {
        return Err(CoblangError::MsvcToolchainDiscovery {
            component: coblang_common::MsvcDiscoveryComponent::WindowsSdkUcrt,
            reason: format!(
                "missing VC `lib/{arch_sub}` or Windows SDK `ucrt/{arch_sub}` (set `LIB` or install VS C++ Build Tools)"
            ),
        });
    }
    Ok((vc_dirs, um_dir, ucrt_dir))
}

/// Resolves the Windows 10/11 SDK version directory (e.g. `"10.0.22621.0"`).
///
/// # Arguments
///
/// * `sdk_root` - Windows Kits `10` root directory.
/// * `env_lookup` - Environment lookup callback.
/// * `fs_probe` - Filesystem probe.
fn resolve_sdk_version(
    sdk_root: &Path,
    env_lookup: &dyn Fn(&str) -> Option<String>,
    fs_probe: &dyn MsvcFsProbe,
) -> Option<String> {
    if let Some(ver) = env_lookup("WindowsSdkVersion").or_else(|| env_lookup("UCRTVersion")) {
        let clean = ver.trim().trim_end_matches(['/', '\\']);
        if !clean.is_empty() {
            return Some(String::from(clean));
        }
    }
    let mut versions: Vec<String> = fs_probe
        .list_dir_names(&sdk_root.join("Lib"))
        .into_iter()
        .filter(|n| n.starts_with("10."))
        .collect();
    versions.sort();
    versions.pop()
}

/// Resolves MSVC and Windows SDK C/C++ header directories from `INCLUDE` or SDK layout.
///
/// # Arguments
///
/// * `vc_tools_dir` - Optional `VCToolsInstallDir`.
/// * `env_lookup` - Environment lookup callback.
/// * `fs_probe` - Filesystem probe.
fn resolve_msvc_include_dirs(
    vc_tools_dir: Option<&Path>,
    env_lookup: &dyn Fn(&str) -> Option<String>,
    fs_probe: &dyn MsvcFsProbe,
) -> Vec<PathBuf> {
    if let Some(raw_inc) = env_lookup("INCLUDE") {
        let parsed = split_semicolon_paths(&raw_inc);
        if !parsed.is_empty() {
            return parsed;
        }
    }
    let mut inc = Vec::new();
    if let Some(vc) = vc_tools_dir {
        let vc_inc = vc.join("include");
        if fs_probe.is_dir(&vc_inc) {
            inc.push(vc_inc);
        }
    }
    let sdk_root = env_lookup("WindowsSdkDir").map_or_else(
        || PathBuf::from("C:/Program Files (x86)/Windows Kits/10"),
        |s| PathBuf::from(s.trim_end_matches(['/', '\\'])),
    );
    if let Some(ver) = resolve_sdk_version(&sdk_root, env_lookup, fs_probe) {
        for sub in ["ucrt", "um", "shared"] {
            let p = sdk_root.join("Include").join(&ver).join(sub);
            if fs_probe.is_dir(&p) {
                inc.push(p);
            }
        }
    }
    inc
}

/// Returns `true` when `dir` is a Git-for-Windows or MSYS2 `/usr/bin` directory whose `link.exe`
/// is the POSIX coreutils file-link utility rather than Microsoft's PE/COFF `link.exe`.
///
/// # Arguments
///
/// * `dir` - Candidate `PATH` directory being probed for `link.exe`.
#[must_use]
pub fn is_posix_coreutils_usr_bin(dir: &Path) -> bool {
    let norm = dir
        .to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase();
    norm == "/usr/bin" || norm.ends_with("/git/usr/bin") || norm.ends_with("/msys64/usr/bin")
}

/// Locates `lld-link.exe` or `link.exe` across `PATH`, LLVM roots, and `VCToolsInstallDir\bin\Hostx64\<arch>`.
///
/// # Arguments
///
/// * `arch_sub` - `"x64"` or `"arm64"`.
/// * `prefer_lld` - Whether to check `lld-link.exe` before `link.exe`.
/// * `vc_tools_dir` - Optional `VCToolsInstallDir`.
/// * `path_dirs` - Directories parsed from `PATH`.
/// * `fs_probe` - Filesystem probe.
///
/// # Errors
///
/// Returns [`CoblangError::MsvcToolchainDiscovery`] if neither `lld-link.exe` nor `link.exe` exists.
fn resolve_msvc_linker(
    arch_sub: &str,
    prefer_lld: bool,
    vc_tools_dir: Option<&Path>,
    path_dirs: &[PathBuf],
    fs_probe: &dyn MsvcFsProbe,
) -> Result<(LinkerFlavor, PathBuf)> {
    let find_lld = || -> Option<PathBuf> {
        for dir in path_dirs {
            let cand = dir.join("lld-link.exe");
            if fs_probe.is_file(&cand) {
                return Some(cand);
            }
        }
        for root in [
            "C:/Program Files/LLVM/bin",
            "C:/llvm-mlir-20/bin",
            "C:/llvm-mlir-20-x64/bin",
            "C:/llvm-mlir-20-arm64/bin",
            "C:/llvm-mlir-23/bin",
            "C:/llvm-mlir-23-x64/bin",
            "C:/llvm-mlir-23-arm64/bin",
        ] {
            let cand = Path::new(root).join("lld-link.exe");
            if fs_probe.is_file(&cand) {
                return Some(cand);
            }
        }
        None
    };
    let find_msvc_link = || -> Option<PathBuf> {
        if let Some(vc) = vc_tools_dir {
            for host_dir in ["Hostx64", "Hostarm64"] {
                let cand = vc
                    .join("bin")
                    .join(host_dir)
                    .join(arch_sub)
                    .join("link.exe");
                if fs_probe.is_file(&cand) {
                    return Some(cand);
                }
            }
        }
        for dir in path_dirs {
            if is_posix_coreutils_usr_bin(dir) {
                continue;
            }
            let cand = dir.join("link.exe");
            if fs_probe.is_file(&cand) {
                return Some(cand);
            }
        }
        None
    };

    if prefer_lld && let Some(lld) = find_lld() {
        return Ok((LinkerFlavor::LldLink, lld));
    }
    if let Some(lnk) = find_msvc_link() {
        return Ok((LinkerFlavor::MsvcLink, lnk));
    }
    if let Some(lld) = find_lld() {
        return Ok((LinkerFlavor::LldLink, lld));
    }
    Err(CoblangError::MsvcToolchainDiscovery {
        component: coblang_common::MsvcDiscoveryComponent::Linker,
        reason: String::from("neither `lld-link.exe` nor `link.exe` found in VC tools or `PATH`"),
    })
}

/// Locates `cl.exe` or `clang-cl.exe` in `VCToolsInstallDir\bin\Hostx64\<arch>` or `PATH`.
///
/// # Arguments
///
/// * `arch_sub` - `"x64"` or `"arm64"`.
/// * `vc_tools_dir` - Optional `VCToolsInstallDir`.
/// * `path_dirs` - Directories parsed from `PATH`.
/// * `fs_probe` - Filesystem probe.
///
/// # Errors
///
/// Returns [`CoblangError::MsvcToolchainDiscovery`] if neither `cl.exe` nor `clang-cl.exe` exists.
fn resolve_msvc_c_compiler(
    arch_sub: &str,
    vc_tools_dir: Option<&Path>,
    path_dirs: &[PathBuf],
    fs_probe: &dyn MsvcFsProbe,
) -> Result<(CCompilerFlavor, PathBuf)> {
    if let Some(vc) = vc_tools_dir {
        for host_dir in ["Hostx64", "Hostarm64"] {
            let cand = vc.join("bin").join(host_dir).join(arch_sub).join("cl.exe");
            if fs_probe.is_file(&cand) {
                return Ok((CCompilerFlavor::MsvcCl, cand));
            }
        }
    }
    for dir in path_dirs {
        let cl = dir.join("cl.exe");
        if fs_probe.is_file(&cl) {
            return Ok((CCompilerFlavor::MsvcCl, cl));
        }
        let clang_cl = dir.join("clang-cl.exe");
        if fs_probe.is_file(&clang_cl) {
            return Ok((CCompilerFlavor::ClangCl, clang_cl));
        }
    }
    Err(CoblangError::MsvcToolchainDiscovery {
        component: coblang_common::MsvcDiscoveryComponent::Cl,
        reason: String::from("neither `cl.exe` nor `clang-cl.exe` found in VC tools or `PATH`"),
    })
}
