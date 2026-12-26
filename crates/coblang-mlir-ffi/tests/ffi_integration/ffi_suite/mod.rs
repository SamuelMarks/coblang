//! Modularized integration tests for `ffi_suite`.

use coblang_common::{CoblangError, LlvmToolchainVersion, MsvcCrtLinkage, Result, TargetOsFamily};
use coblang_mlir_ffi::dialect::arith::CmpiPredicate;
use coblang_mlir_ffi::dialect::llvm::attributes::{Linkage, linkage};
use coblang_mlir_ffi::dialect::llvm::{AllocaOptions, LoadStoreOptions};
use coblang_mlir_ffi::dialect::{DialectRegistry, arith, cf, func, llvm, scf};
use coblang_mlir_ffi::ir::attribute::{
    BoolAttribute, DenseElementsAttribute, DenseI32ArrayAttribute, FlatSymbolRefAttribute,
    IntegerAttribute, StringAttribute, TypeAttribute,
};
use coblang_mlir_ffi::ir::block::BlockLike;
use coblang_mlir_ffi::ir::operation::{OperationBuilder, OperationLike, OperationMutLike};
use coblang_mlir_ffi::ir::r#type::{FunctionType, IntegerType, RankedTensorType};
use coblang_mlir_ffi::ir::{
    Attribute, Block, Identifier, Location, Module, Operation, Region, RegionLike, Type, Value,
    ValueLike,
};
use coblang_mlir_ffi::mlir_c::{MlirLogicalResult, MlirStringRef};
use coblang_mlir_ffi::pass::{PassManager, conversion, transform};
use coblang_mlir_ffi::toolchain_config::{
    BuildScriptHost, CoverageClangPair, CoverageInstrumentation, FfiShimLanguage, LlvmLinkMode,
    LlvmLinkOverride, REQUIRED_LLVM_COMPONENTS, RealBuildScriptHost, ShimCompileSpec,
    ToolchainEnvInputs, candidate_coverage_clang_pairs, candidate_llvm_config_paths,
    candidate_llvm_config_paths_for_os, capture_toolchain_env_inputs, clang_output_matches_major,
    classify_llvm_link_mode, cxx_stdlib_link_name, execute_mlir_ffi_build_script,
    execute_mlir_ffi_build_script_with_host, list_directory_filenames, locate_toolchain_with_host,
    parse_rustc_llvm_major, parse_shared_library_stem, parse_static_archive_stem,
    parse_system_lib_directives, parse_system_lib_tokens, plan_ffi_shim_compiles,
    plan_mlir_and_llvm_link_directives, resolve_coverage_clang_pair, resolve_requested_version,
    run_process_trimmed, should_link_mlir_static_stem, split_cross_platform_path,
    tokenize_llvm_config_words, try_run_mlir_ffi_build_with_host, validate_probed_version,
    verify_msvc_crt_compatibility,
};
use coblang_mlir_ffi::utility::{
    register_all_dialects, register_all_llvm_translations, register_all_passes,
};
use coblang_mlir_ffi::{Context, StringRef, active_llvm_toolchain_version};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::ptr;

/// Child test slice `llvm_passes_tailcall_and_toolchain`.
mod llvm_passes_tailcall_and_toolchain;

/// Initializes a fully-loaded MLIR [`Context`] for integration tests.
fn make_loaded_context() -> Context {
    register_all_passes();
    let registry = DialectRegistry::default();
    register_all_dialects(&registry);
    let ctx = Context::default();
    ctx.enable_multi_threading(false);
    ctx.append_dialect_registry(&registry);
    ctx.load_all_available_dialects();
    register_all_llvm_translations(&ctx);
    ctx.set_allow_unregistered_dialects(true);
    ctx
}

/// Appends every `arith` binary, comparison, select, and cast op to `entry` and returns the final `i32` SSA value.
///
/// # Arguments
///
/// * `ctx` - Active [`Context`].
/// * `entry` - Target [`Block`] receiving operations.
/// * `loc` - Source [`Location`].
///
/// # Errors
///
/// Returns `CoblangError` if `result` or a downstream fallible operation fails.
fn build_arith_chain<'c, 'a>(
    ctx: &'c Context,
    entry: &'a Block<'c>,
    loc: Location<'c>,
) -> Result<Value<'c, 'a>> {
    let i32_ty: Type<'c> = IntegerType::new(ctx, 32).into();
    let i64_ty: Type<'c> = IntegerType::new(ctx, 64).into();
    let f64_ty = Type::float64(ctx);
    let idx_ty = Type::index(ctx);

    let c2_op = entry.append_operation(arith::constant(
        ctx,
        IntegerAttribute::new(i32_ty, 2).into(),
        loc,
    ));
    let c1_op = entry.insert_operation_before(
        c2_op,
        arith::constant(ctx, IntegerAttribute::new(i32_ty, 4).into(), loc),
    );
    let c3_op = entry.insert_operation_after(
        c2_op,
        arith::constant(ctx, IntegerAttribute::new(i32_ty, 1).into(), loc),
    );
    let lhs: Value<'c, 'a> = c1_op.result(0)?.into();
    let rhs: Value<'c, 'a> = c2_op.result(0)?.into();
    let one: Value<'c, 'a> = c3_op.result(0)?.into();

    let mut acc = lhs;
    for op in [
        arith::subi(acc, rhs, loc),
        arith::muli(acc, rhs, loc),
        arith::divsi(acc, rhs, loc),
        arith::divui(acc, rhs, loc),
        arith::remsi(acc, rhs, loc),
        arith::remui(acc, rhs, loc),
        arith::andi(acc, rhs, loc),
        arith::ori(acc, rhs, loc),
        arith::xori(acc, rhs, loc),
        arith::shli(acc, one, loc),
        arith::shrui(acc, one, loc),
        arith::maxsi(acc, rhs, loc),
        arith::minsi(acc, rhs, loc),
    ] {
        acc = entry.append_operation(op).result(0)?.into();
    }
    for pred in [
        CmpiPredicate::Eq,
        CmpiPredicate::Ne,
        CmpiPredicate::Slt,
        CmpiPredicate::Sle,
        CmpiPredicate::Sgt,
        CmpiPredicate::Sge,
        CmpiPredicate::Ult,
        CmpiPredicate::Ule,
        CmpiPredicate::Ugt,
        CmpiPredicate::Uge,
    ] {
        let cmp_v: Value<'c, 'a> = entry
            .append_operation(arith::cmpi(ctx, pred, acc, rhs, loc))
            .result(0)?
            .into();
        acc = entry
            .append_operation(arith::select(cmp_v, acc, rhs, loc))
            .result(0)?
            .into();
    }
    let ext_s: Value<'c, 'a> = entry
        .append_operation(arith::extsi(acc, i64_ty, loc))
        .result(0)?
        .into();
    let trunc_v: Value<'c, 'a> = entry
        .append_operation(arith::trunci(ext_s, i32_ty, loc))
        .result(0)?
        .into();
    let ext_u: Value<'c, 'a> = entry
        .append_operation(arith::extui(trunc_v, i64_ty, loc))
        .result(0)?
        .into();
    let as_float: Value<'c, 'a> = entry
        .append_operation(arith::bitcast(ext_u, f64_ty, loc))
        .result(0)?
        .into();
    let as_wide_int: Value<'c, 'a> = entry
        .append_operation(arith::bitcast(as_float, i64_ty, loc))
        .result(0)?
        .into();
    let as_idx: Value<'c, 'a> = entry
        .append_operation(arith::index_cast(as_wide_int, idx_ty, loc))
        .result(0)?
        .into();
    let back_i32: Value<'c, 'a> = entry
        .append_operation(arith::index_cast(as_idx, i32_ty, loc))
        .result(0)?
        .into();
    Ok(entry
        .append_operation(llvm::intr_bswap(back_i32, i32_ty, loc))
        .result(0)?
        .into())
}

/// Appends `llvm`, `func`, and `scf` memory/call/loop operations to `entry`.
///
/// # Arguments
///
/// * `ctx` - Active [`Context`].
/// * `entry` - Destination [`Block`].
/// * `helper_ty` - Callee [`FunctionType`].
/// * `swapped` - Input `i32` [`Value`].
/// * `loc` - Source [`Location`].
///
/// # Errors
///
/// Returns `Err(Value<'c, 'a>))` when validation, decoding, or execution fails.
fn build_llvm_and_scf_ops<'c, 'a>(
    ctx: &'c Context,
    entry: &'a Block<'c>,
    helper_ty: FunctionType<'c>,
    swapped: Value<'c, 'a>,
    loc: Location<'c>,
) -> Result<(Value<'c, 'a>, Value<'c, 'a>)> {
    let i32_ty: Type<'c> = IntegerType::new(ctx, 32).into();
    let i64_ty: Type<'c> = IntegerType::new(ctx, 64).into();
    let ptr_ty = llvm::r#type::pointer(ctx, 0);

    let one: Value<'c, 'a> = entry
        .append_operation(arith::constant(
            ctx,
            IntegerAttribute::new(i32_ty, 1).into(),
            loc,
        ))
        .result(0)?
        .into();
    let align4 = IntegerAttribute::new(i64_ty, 4);
    let slot_a: Value<'c, 'a> = entry
        .append_operation(llvm::alloca(
            ctx,
            one,
            ptr_ty,
            loc,
            AllocaOptions::new()
                .align(Some(align4))
                .elem_type(Some(TypeAttribute::new(i32_ty))),
        ))
        .result(0)?
        .into();
    let _ignored = entry.append_operation(llvm::alloca(
        ctx,
        one,
        ptr_ty,
        loc,
        AllocaOptions::default().elem_type(Some(TypeAttribute::new(i32_ty))),
    ));
    let _ignored = entry.append_operation(llvm::store(
        ctx,
        swapped,
        slot_a,
        loc,
        LoadStoreOptions::new().align(Some(align4)),
    ));
    let _ignored = entry.append_operation(llvm::store(
        ctx,
        swapped,
        slot_a,
        loc,
        LoadStoreOptions::default(),
    ));
    let loaded_a: Value<'c, 'a> = entry
        .append_operation(llvm::load(
            ctx,
            slot_a,
            i32_ty,
            loc,
            LoadStoreOptions::new().align(Some(align4)),
        ))
        .result(0)?
        .into();
    let _ignored = entry.append_operation(llvm::load(
        ctx,
        slot_a,
        i32_ty,
        loc,
        LoadStoreOptions::default(),
    ));
    let _ignored = entry.append_operation(llvm::get_element_ptr(
        ctx,
        slot_a,
        DenseI32ArrayAttribute::new(ctx, &[0]),
        i32_ty,
        ptr_ty,
        loc,
    ));
    let _ignored = entry.append_operation(llvm::get_element_ptr_dynamic(
        ctx,
        slot_a,
        &[one],
        i32_ty,
        ptr_ty,
        loc,
    ));
    let _ignored = entry.append_operation(llvm::zero(ptr_ty, loc));
    let _ignored = entry.append_operation(func::constant(
        ctx,
        FlatSymbolRefAttribute::new(ctx, "helper"),
        helper_ty,
        loc,
    ));
    let called: Value<'c, 'a> = entry
        .append_operation(func::call(
            ctx,
            FlatSymbolRefAttribute::new(ctx, "helper"),
            &[loaded_a],
            &[i32_ty],
            loc,
        ))
        .result(0)?
        .into();
    let if_res = build_scf_ops(ctx, entry, called, one, loc)?;
    Ok((one, if_res))
}

/// Appends `scf.for` and `scf.if` structured control-flow operations to `entry`.
///
/// # Arguments
///
/// * `ctx` - Active [`Context`].
/// * `entry` - Destination [`Block`].
/// * `called` - Then-branch `i32` [`Value`].
/// * `one` - Else-branch `i32` [`Value`].
/// * `loc` - Source [`Location`].
///
/// # Errors
///
/// Returns `CoblangError` if `result` or a downstream fallible operation fails.
fn build_scf_ops<'c, 'a>(
    ctx: &'c Context,
    entry: &'a Block<'c>,
    called: Value<'c, 'a>,
    one: Value<'c, 'a>,
    loc: Location<'c>,
) -> Result<Value<'c, 'a>> {
    let i1_ty: Type<'c> = IntegerType::new(ctx, 1).into();
    let i32_ty: Type<'c> = IntegerType::new(ctx, 32).into();
    let idx_ty = Type::index(ctx);
    let idx0: Value<'c, 'a> = entry
        .append_operation(arith::constant(
            ctx,
            IntegerAttribute::new(idx_ty, 0).into(),
            loc,
        ))
        .result(0)?
        .into();
    let idx1: Value<'c, 'a> = entry
        .append_operation(arith::constant(
            ctx,
            IntegerAttribute::new(idx_ty, 1).into(),
            loc,
        ))
        .result(0)?
        .into();
    let for_reg = Region::new();
    let _ignored = for_reg
        .append_block(Block::new(&[(idx_ty, loc)]))
        .append_operation(scf::r#yield(&[], loc));
    let _ignored = entry.append_operation(scf::r#for(idx0, idx1, idx1, for_reg, loc));

    let cond_true: Value<'c, 'a> = entry
        .append_operation(arith::constant(
            ctx,
            IntegerAttribute::new(i1_ty, 1).into(),
            loc,
        ))
        .result(0)?
        .into();
    let then_reg = Region::new();
    let _ignored = then_reg
        .append_block(Block::new(&[]))
        .append_operation(scf::r#yield(&[called], loc));
    let else_reg = Region::new();
    let _ignored = else_reg
        .append_block(Block::new(&[]))
        .append_operation(scf::r#yield(&[one], loc));
    Ok(entry
        .append_operation(scf::r#if(cond_true, &[i32_ty], then_reg, else_reg, loc))
        .result(0)?
        .into())
}

/// Appends void and `i32` `llvm.func` stubs exercising both `llvm::r#return(None)` and `llvm::r#return(Some)`.
///
/// # Arguments
///
/// * `ctx` - Active [`Context`].
/// * `module` - Destination [`Module`].
/// * `loc` - Source [`Location`].
/// * `i32_ty` - `i32` [`Type`].
///
/// # Errors
///
/// Returns `CoblangError::MlirIrBuild` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
fn append_llvm_return_stubs<'c>(
    ctx: &'c Context,
    module: &Module<'c>,
    loc: Location<'c>,
    i32_ty: Type<'c>,
) -> Result<()> {
    let void_fn_ty =
        Type::parse(ctx, "!llvm.func<void ()>").ok_or_else(|| CoblangError::MlirIrBuild {
            construct: coblang_common::MlirBuildConstruct::TypeParse,
            message: String::from("void llvm.func"),
        })?;
    let void_region = Region::new();
    let _ignored = void_region
        .append_block(Block::new(&[]))
        .append_operation(llvm::r#return(None, loc));
    let _ignored = module.body().append_operation(
        OperationBuilder::new("llvm.func", loc)
            .add_attributes(&[
                (
                    Identifier::new(ctx, "sym_name"),
                    StringAttribute::new(ctx, "void_stub").into(),
                ),
                (
                    Identifier::new(ctx, "function_type"),
                    TypeAttribute::new(void_fn_ty).into(),
                ),
            ])
            .add_regions([void_region])
            .build()?,
    );

    let int_fn_ty =
        Type::parse(ctx, "!llvm.func<i32 ()>").ok_or_else(|| CoblangError::MlirIrBuild {
            construct: coblang_common::MlirBuildConstruct::TypeParse,
            message: String::from("i32 llvm.func"),
        })?;
    let int_region = Region::new();
    let int_block = int_region.append_block(Block::new(&[]));
    let zero_val: Value<'_, '_> = int_block
        .append_operation(arith::constant(
            ctx,
            IntegerAttribute::new(i32_ty, 0).into(),
            loc,
        ))
        .result(0)?
        .into();
    let _ignored = int_block.append_operation(llvm::r#return(Some(zero_val), loc));
    let _ignored = module.body().append_operation(
        OperationBuilder::new("llvm.func", loc)
            .add_attributes(&[
                (
                    Identifier::new(ctx, "sym_name"),
                    StringAttribute::new(ctx, "i32_stub").into(),
                ),
                (
                    Identifier::new(ctx, "function_type"),
                    TypeAttribute::new(int_fn_ty).into(),
                ),
            ])
            .add_regions([int_region])
            .build()?,
    );
    Ok(())
}

/// Runs all 9 conversion/transform passes on `module` and verifies the error path on a malformed module.
///
/// # Arguments
///
/// * `ctx` - Active [`Context`].
/// * `module` - Verified [`Module`] to lower.
/// * `loc` - Source [`Location`].
/// * `i32_ty` - `i32` [`Type`].
///
/// # Errors
///
/// Returns `CoblangError::MlirPassExecution` (or a propagated `CoblangError`) if validation, parsing, or execution fails.
///
/// # Panics
///
/// Panics if an assertion checking expected invariants fails.
fn run_full_pass_pipeline_and_error_check<'c>(
    ctx: &'c Context,
    module: &mut Module<'c>,
    loc: Location<'c>,
    i32_ty: Type<'c>,
) -> Result<()> {
    let pm = PassManager::new(ctx);
    pm.enable_verifier(true);
    pm.add_pass(transform::create_canonicalizer());
    pm.add_pass(transform::create_cse());
    pm.add_pass(transform::create_sccp());
    pm.add_pass(conversion::create_scf_to_control_flow());
    pm.nested_under("func.func")
        .add_pass(conversion::create_arith_to_llvm());
    pm.add_pass(conversion::create_control_flow_to_llvm());
    pm.add_pass(conversion::create_func_to_llvm());
    pm.add_pass(conversion::create_finalize_mem_ref_to_llvm());
    pm.add_pass(conversion::create_reconcile_unrealized_casts());
    pm.run(module)?;

    let mut bad_module = Module::new(loc);
    let unterminated_reg = Region::new();
    let _ignored = unterminated_reg.append_block(Block::new(&[]));
    let bad_fn = func::func(
        ctx,
        StringAttribute::new(ctx, "unterminated_fn"),
        TypeAttribute::new(FunctionType::new(ctx, &[], &[i32_ty]).into()),
        unterminated_reg,
        &[],
        loc,
    );
    let _ignored = bad_module.body().append_operation(bad_fn);
    assert!(!bad_module.as_operation().verify());
    let fail_pm = PassManager::new(ctx);
    fail_pm.enable_verifier(true);
    fail_pm.add_pass(transform::create_canonicalizer());
    assert!(matches!(
        fail_pm.run(&mut bad_module),
        Err(CoblangError::MlirPassExecution { .. })
    ));
    Ok(())
}

/// Deterministic in-memory [`BuildScriptHost`] mock exercising cross-OS and failure paths.
#[derive(Debug, Default)]
struct MockBuildHost {
    /// Simulated environment variables.
    envs: BTreeMap<String, String>,
    /// Simulated `(program, first_arg) -> Option<stdout>` command table (`None` simulates command failure).
    cmds: BTreeMap<(String, String), Option<String>>,
    /// Simulated `dir -> filenames` directory table (unmapped simulates `read_dir` error).
    dirs_list: BTreeMap<PathBuf, Vec<String>>,
    /// Simulated regular files.
    files: BTreeSet<PathBuf>,
    /// Simulated directories.
    dirs: BTreeSet<PathBuf>,
    /// Captured `cargo:...` output lines.
    cargo_lines: Vec<String>,
    /// Captured stderr error messages.
    errors: Vec<String>,
}

impl BuildScriptHost for MockBuildHost {
    /// Looks up `key` in `self.envs`.
    ///
    /// # Arguments
    ///
    /// * `key` - Environment variable key.
    fn env_var(&self, key: &str) -> Option<String> {
        self.envs.get(key).cloned()
    }

    /// Looks up `(program, first_arg)` in `self.cmds`.
    ///
    /// # Arguments
    ///
    /// * `program` - Command executable path.
    /// * `args` - Command arguments (keyed by first or second argument).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::UnsupportedToolchain`] when unmapped or mapped to `None`.
    fn run_command(&self, program: &Path, args: &[&str]) -> Result<String> {
        let key_arg =
            if args.first() == Some(&"--link-static") || args.first() == Some(&"--link-shared") {
                args.get(1).copied().unwrap_or("")
            } else {
                args.first().copied().unwrap_or("")
            };
        match self.cmds.get(&(
            program.to_string_lossy().into_owned(),
            String::from(key_arg),
        )) {
            Some(Some(out)) => Ok(out.clone()),
            Some(None) | None => Err(CoblangError::UnsupportedToolchain {
                requested: program.display().to_string(),
                reason: String::from("mock command failed"),
            }),
        }
    }

    /// Looks up `dir` in `self.dirs_list`.
    ///
    /// # Arguments
    ///
    /// * `dir` - Directory path.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::UnsupportedToolchain`] when unmapped.
    fn read_dir_names(&self, dir: &Path) -> Result<Vec<String>> {
        self.dirs_list
            .get(dir)
            .cloned()
            .ok_or_else(|| CoblangError::UnsupportedToolchain {
                requested: dir.display().to_string(),
                reason: String::from("dir missing"),
            })
    }

    /// Checks membership in `self.files`.
    ///
    /// # Arguments
    ///
    /// * `path` - File path.
    fn is_file(&self, path: &Path) -> bool {
        self.files.contains(path)
    }

    /// Checks membership in `self.dirs`.
    ///
    /// # Arguments
    ///
    /// * `path` - Directory path.
    fn is_dir(&self, path: &Path) -> bool {
        self.dirs.contains(path)
    }

    /// Appends `line` to `self.cargo_lines`.
    ///
    /// # Arguments
    ///
    /// * `line` - Cargo directive line.
    fn emit_cargo_line(&mut self, line: &str) {
        self.cargo_lines.push(String::from(line));
    }

    /// Appends `message` to `self.errors`.
    ///
    /// # Arguments
    ///
    /// * `message` - Error message text.
    fn write_error(&mut self, message: &str) {
        self.errors.push(String::from(message));
    }
}

/// Covers `toolchain_config` version-pinning and environment-variable resolution branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn toolchain_config_resolution_coverage() -> Result<()> {
    assert_eq!(LlvmLinkMode::Static.llvm_config_flag(), "--link-static");
    assert_eq!(
        LlvmLinkMode::CapiStaticPlusShared.llvm_config_flag(),
        "--link-shared"
    );
    assert_eq!(LlvmLinkMode::Shared.llvm_config_flag(), "--link-shared");

    let empty = ToolchainEnvInputs::default();
    assert_eq!(empty.configured_prefix_for(LlvmToolchainVersion::V20), None);
    assert_eq!(empty.configured_prefix_for(LlvmToolchainVersion::V23), None);
    assert_eq!(resolve_requested_version(&empty)?, None);

    let both_features = ToolchainEnvInputs {
        feature_20: true,
        feature_23: true,
        explicit_version: Some(String::from("   ")),
        ..ToolchainEnvInputs::default()
    };
    assert_eq!(resolve_requested_version(&both_features)?, None);

    let pin20 = ToolchainEnvInputs {
        feature_20: true,
        ..ToolchainEnvInputs::default()
    };
    assert_eq!(
        resolve_requested_version(&pin20)?,
        Some(LlvmToolchainVersion::V20)
    );

    let pin23 = ToolchainEnvInputs {
        feature_23: true,
        ..ToolchainEnvInputs::default()
    };
    assert_eq!(
        resolve_requested_version(&pin23)?,
        Some(LlvmToolchainVersion::V23)
    );

    let explicit_ok = ToolchainEnvInputs {
        feature_23: true,
        explicit_version: Some(String::from("23")),
        ..ToolchainEnvInputs::default()
    };
    assert_eq!(
        resolve_requested_version(&explicit_ok)?,
        Some(LlvmToolchainVersion::V23)
    );

    let explicit_unpinned = ToolchainEnvInputs {
        explicit_version: Some(String::from("20")),
        ..ToolchainEnvInputs::default()
    };
    assert_eq!(
        resolve_requested_version(&explicit_unpinned)?,
        Some(LlvmToolchainVersion::V20)
    );

    let conflict = ToolchainEnvInputs {
        feature_20: true,
        explicit_version: Some(String::from("23")),
        ..ToolchainEnvInputs::default()
    };
    assert!(matches!(
        resolve_requested_version(&conflict),
        Err(CoblangError::UnsupportedToolchain { .. })
    ));

    let env20 = ToolchainEnvInputs {
        mlir_200_prefix: Some(PathBuf::new()),
        llvm_201_prefix: Some(PathBuf::from("/opt/llvm-20")),
        ..ToolchainEnvInputs::default()
    };
    assert_eq!(
        resolve_requested_version(&env20)?,
        Some(LlvmToolchainVersion::V20)
    );

    let env23 = ToolchainEnvInputs {
        tablegen_230_prefix: Some(PathBuf::from("/opt/llvm-23")),
        ..ToolchainEnvInputs::default()
    };
    assert_eq!(
        resolve_requested_version(&env23)?,
        Some(LlvmToolchainVersion::V23)
    );

    let both_envs = ToolchainEnvInputs {
        mlir_200_prefix: Some(PathBuf::from("/opt/llvm-20")),
        mlir_230_prefix: Some(PathBuf::from("/opt/llvm-23")),
        ..ToolchainEnvInputs::default()
    };
    assert_eq!(resolve_requested_version(&both_envs)?, None);
    assert_ne!(
        candidate_llvm_config_paths(&both_envs, Some(LlvmToolchainVersion::V20)).len(),
        0
    );
    assert_ne!(
        candidate_llvm_config_paths(&both_envs, Some(LlvmToolchainVersion::V23)).len(),
        0
    );
    assert_ne!(candidate_llvm_config_paths(&empty, None).len(), 0);
    Ok(())
}

/// Covers `toolchain_config` version probing and static/shared/system library stem parsers.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn toolchain_config_parsers_coverage() -> Result<()> {
    assert_eq!(
        validate_probed_version("20.1.8", Some(LlvmToolchainVersion::V20))?,
        LlvmToolchainVersion::V20
    );
    assert_eq!(
        validate_probed_version("23.1.6", None)?,
        LlvmToolchainVersion::V23
    );
    assert!(validate_probed_version("20.1.8", Some(LlvmToolchainVersion::V23)).is_err());
    assert!(validate_probed_version("bad", None).is_err());

    assert_eq!(parse_static_archive_stem("libMLIRIR.a"), Some("MLIRIR"));
    assert_eq!(parse_static_archive_stem("libMLIR.dylib"), None);
    assert_eq!(parse_static_archive_stem("MLIRIR.lib"), Some("MLIRIR"));
    assert_eq!(parse_static_archive_stem("MLIR-C.lib"), None);
    assert_eq!(parse_static_archive_stem("other.txt"), None);

    assert_eq!(
        parse_shared_library_stem("libLLVM-23.dylib"),
        Some("LLVM-23")
    );
    assert_eq!(parse_shared_library_stem("libLLVM.so.23.1"), Some("LLVM"));
    assert_eq!(parse_shared_library_stem("libLLVM.a"), None);
    assert_eq!(parse_shared_library_stem("LLVM-C.dll"), Some("LLVM-C"));
    assert_eq!(parse_shared_library_stem("LLVM-C.lib"), Some("LLVM-C"));
    assert_eq!(parse_shared_library_stem("libfoo.lib"), None);

    let sys_libs = parse_system_lib_tokens(
        "-Wl,-search_paths_first -L/opt/lib -l -lz -lzstd /usr/lib/libm.so /usr/lib/libcurses.tbd /usr/lib/libfoo.a /usr/lib/unknown.xyz",
    );
    assert_eq!(sys_libs, vec!["z", "zstd", "m", "curses", "foo"]);

    assert_eq!(cxx_stdlib_link_name("windows", "msvc"), None);
    assert_eq!(cxx_stdlib_link_name("macos", ""), Some("c++"));
    assert_eq!(cxx_stdlib_link_name("freebsd", ""), Some("c++"));
    assert_eq!(cxx_stdlib_link_name("linux", "gnu"), Some("stdc++"));

    let active = active_llvm_toolchain_version();
    assert!(matches!(
        active,
        LlvmToolchainVersion::V20 | LlvmToolchainVersion::V23
    ));
    assert_eq!(
        coblang_mlir_ffi::context::map_compiled_major_version(20),
        LlvmToolchainVersion::V20
    );
    assert_eq!(
        coblang_mlir_ffi::context::map_compiled_major_version(23),
        LlvmToolchainVersion::V23
    );
    Ok(())
}

/// Covers `StringRef`, `Identifier`, `Location`, `Type`, and `Attribute` success and error branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn ir_types_attributes_and_string_ref_coverage() -> Result<()> {
    let empty_sr = StringRef::from("");
    assert_eq!(empty_sr.as_bytes(), b"");
    assert_eq!(empty_sr.as_str(), Ok(""));
    let raw_null_sr = MlirStringRef {
        data: ptr::null(),
        length: 4,
    };
    #[expect(
        unsafe_code,
        reason = "Exercises null-pointer guard in `StringRef::as_bytes`."
    )]
    // SAFETY: Null pointer with arbitrary length is explicitly guarded in `as_bytes`.
    let null_sr = unsafe { StringRef::from_raw(raw_null_sr) };
    assert_eq!(null_sr.as_bytes(), b"");

    let hello_sr = StringRef::from("hello");
    assert_eq!(hello_sr.to_raw().length, 5);
    assert_eq!(hello_sr.as_str(), Ok("hello"));

    let invalid_utf8 = [0xFF_u8, 0xFE_u8];
    let bad_raw = MlirStringRef {
        data: invalid_utf8.as_ptr().cast(),
        length: invalid_utf8.len(),
    };
    #[expect(
        unsafe_code,
        reason = "Exercises invalid UTF-8 branch in `StringRef::as_str`."
    )]
    // SAFETY: `invalid_utf8` outlives `bad_sr`.
    let bad_sr = unsafe { StringRef::from_raw(bad_raw) };
    assert!(bad_sr.as_str().is_err());

    assert!(MlirLogicalResult { value: 1 }.is_success());
    assert!(!MlirLogicalResult { value: 0 }.is_success());

    let ctx = make_loaded_context();
    let loc_file = Location::new(&ctx, "prog.cob", 10, 4);
    let loc_unk = Location::unknown(&ctx);
    assert_ne!(loc_file.to_raw().ptr, ptr::null());
    assert_ne!(loc_unk.to_raw().ptr, ptr::null());

    let id_a = Identifier::new(&ctx, "sym_name");
    let id_b = Identifier::new(&ctx, "sym_name");
    let id_c = Identifier::new(&ctx, "other");
    assert_eq!(id_a, id_b);
    assert_ne!(id_a, id_c);
    assert_eq!(id_a.as_string_ref().as_str(), Ok("sym_name"));

    let i32_ty: Type<'_> = IntegerType::new(&ctx, 32).into();
    let f32_ty = Type::float32(&ctx);
    let f64_ty = Type::float64(&ctx);
    let idx_ty = Type::index(&ctx);
    assert_eq!(i32_ty.to_string(), "i32");
    assert_ne!(f32_ty, f64_ty);
    assert_ne!(idx_ty, i32_ty);
    assert!(Type::parse(&ctx, "!llvm.struct<(ptr, i64)>").is_some());
    assert!(Type::parse(&ctx, "<<<not-a-valid-mlir-type>>>").is_none());
    assert!(Type::parse(&ctx, "i32\0bad").is_none());

    let unit_attr = Attribute::unit(&ctx);
    let bool_t: Attribute<'_> = BoolAttribute::new(&ctx, true).into();
    let bool_f: Attribute<'_> = BoolAttribute::new(&ctx, false).into();
    assert_ne!(bool_t, bool_f);
    assert_eq!(Attribute::parse(&ctx, "unit"), Some(unit_attr));
    assert!(Attribute::parse(&ctx, "<<<bad-attr>>>").is_none());
    assert!(Attribute::parse(&ctx, "unit\0bad").is_none());

    let int_attr = IntegerAttribute::new(i32_ty, 42);
    let generic_int: Attribute<'_> = int_attr.into();
    assert_eq!(generic_int.r#type(), i32_ty);
    assert_eq!(generic_int.to_string(), "42 : i32");
    assert_eq!(IntegerAttribute::try_from(generic_int)?.value(), 42);
    assert!(IntegerAttribute::try_from(unit_attr).is_err());

    let str_attr = StringAttribute::new(&ctx, "HELLO");
    let generic_str: Attribute<'_> = str_attr.into();
    assert_eq!(StringAttribute::try_from(generic_str)?.value(), "HELLO");
    let non_utf8_attr =
        Attribute::parse(&ctx, r#""\FF""#).ok_or_else(|| CoblangError::MlirIrBuild {
            construct: coblang_common::MlirBuildConstruct::AttributeParse,
            message: String::from("expected byte StringAttr"),
        })?;
    assert_eq!(StringAttribute::try_from(non_utf8_attr)?.value(), "");
    assert!(StringAttribute::try_from(unit_attr).is_err());

    let dense_i32 = DenseI32ArrayAttribute::new(&ctx, &[10, -20]);
    assert!(!dense_i32.is_empty());
    assert_eq!(dense_i32.len(), 2);
    assert_eq!(dense_i32.element(0)?, 10);
    assert_eq!(dense_i32.element(1)?, -20);
    assert!(dense_i32.element(2).is_err());
    assert!(DenseI32ArrayAttribute::new(&ctx, &[]).is_empty());
    let generic_dense: Attribute<'_> = dense_i32.into();
    assert_eq!(DenseI32ArrayAttribute::try_from(generic_dense)?.len(), 2);
    assert!(DenseI32ArrayAttribute::try_from(unit_attr).is_err());

    let tensor_ty: Type<'_> = RankedTensorType::new(&[2], i32_ty, None).into();
    let encoded_tensor_ty: Type<'_> = RankedTensorType::new(&[2], i32_ty, Some(unit_attr)).into();
    assert_ne!(tensor_ty.to_raw().ptr, ptr::null());
    assert_ne!(encoded_tensor_ty.to_raw().ptr, ptr::null());
    let elems = [
        IntegerAttribute::new(i32_ty, 1).into(),
        IntegerAttribute::new(i32_ty, 2).into(),
    ];
    let dense_elems: Attribute<'_> = DenseElementsAttribute::new(tensor_ty, &elems)?.into();
    assert!(dense_elems.to_string().contains("dense<"));
    assert!(DenseElementsAttribute::new(i32_ty, &elems).is_err());
    assert_ne!(
        linkage(&ctx, Linkage::Internal),
        linkage(&ctx, Linkage::External)
    );
    Ok(())
}

/// Covers `Region`, `Block`, `Operation`, `OperationRefMut`, and `Module` inspection/mutation guards.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn region_block_operation_and_module_guards_coverage() -> Result<()> {
    let ctx = make_loaded_context();
    let loc = Location::unknown(&ctx);
    let i32_ty: Type<'_> = IntegerType::new(&ctx, 32).into();

    let unattached_reg = Region::default();
    assert!(unattached_reg.first_block().is_none());
    let unattached_blk_a = Block::new(&[(i32_ty, loc)]);
    let unattached_blk_b = Block::new(&[]);
    assert_ne!(unattached_blk_a, unattached_blk_b);
    assert_eq!(unattached_blk_a.argument_count(), 1);
    assert!(unattached_blk_a.argument(0).is_ok());
    assert!(unattached_blk_a.argument(1).is_err());
    assert!(unattached_blk_a.first_operation().is_none());
    assert!(unattached_blk_a.first_operation_mut().is_none());
    assert!(unattached_blk_a.next_in_region().is_none());

    assert!(
        OperationBuilder::new("arith.addi", loc)
            .add_results(&[])
            .add_attributes(&[])
            .add_regions([])
            .add_successors(&[])
            .enable_result_type_inference()
            .build()
            .is_err()
    );
    let one_const_op = OperationBuilder::new("arith.constant", loc)
        .add_attributes(&[(
            Identifier::new(&ctx, "value"),
            IntegerAttribute::new(i32_ty, 1).into(),
        )])
        .add_results(&[i32_ty])
        .build()?;
    assert!(one_const_op.next_in_block().is_none());
    let one_const_val: Value<'_, '_> = one_const_op.result(0)?.into();
    let _alloca_no_elem = llvm::alloca(
        &ctx,
        one_const_val,
        llvm::r#type::pointer(&ctx, 0),
        loc,
        AllocaOptions::default(),
    );
    let ok_infer = OperationBuilder::new("arith.constant", loc)
        .add_attributes(&[(
            Identifier::new(&ctx, "value"),
            IntegerAttribute::new(i32_ty, 7).into(),
        )])
        .enable_result_type_inference()
        .build()?;
    assert_eq!(ok_infer.result_count(), 1);
    assert_eq!(ok_infer.operand_count(), 0);
    assert_eq!(ok_infer.region_count(), 0);
    assert_eq!(ok_infer, ok_infer);
    let mut cloned_op = ok_infer.clone();
    assert_ne!(cloned_op, ok_infer);
    cloned_op.set_attribute("tag", StringAttribute::new(&ctx, "v").into());
    assert!(cloned_op.has_attribute("tag"));
    assert!(!cloned_op.has_attribute("missing_attr"));
    assert_ne!(cloned_op.attributes().count(), 0);
    assert!(cloned_op.attribute("tag").is_ok());
    assert!(cloned_op.attribute("missing_attr").is_err());
    assert!(cloned_op.operand(0).is_err());
    assert!(cloned_op.result(5).is_err());
    assert!(cloned_op.region(0).is_err());
    let owned_again: Operation<'_> = cloned_op.remove_from_parent();
    assert!(Module::from_operation(owned_again).is_err());
    Ok(())
}

/// Covers `Module::from_operation`, `Module::parse`, and mutable block operation cursors.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn module_and_mutable_cursor_coverage() -> Result<()> {
    let ctx = make_loaded_context();
    let loc = Location::unknown(&ctx);
    let i32_ty: Type<'_> = IntegerType::new(&ctx, 32).into();

    let raw_mod_op = OperationBuilder::new("builtin.module", loc)
        .add_regions([{
            let r = Region::new();
            let _ignored = r.append_block(Block::new(&[]));
            r
        }])
        .build()?;
    assert!(Module::from_operation(raw_mod_op).is_ok());
    assert!(Module::parse(&ctx, "module {}").is_some());
    assert!(Module::parse(&ctx, "module { bad_syntax !!! }").is_none());
    assert!(Module::parse(&ctx, "module {}\0bad").is_none());

    let mut module = Module::new(loc);
    {
        let mut mod_op_mut = module.as_operation_mut();
        mod_op_mut.set_attribute("cobol.unit", Attribute::unit(&ctx));
        assert!(mod_op_mut.has_attribute("cobol.unit"));
        assert_eq!(
            (*mod_op_mut).name(),
            Identifier::new(&ctx, "builtin.module")
        );
        _ = &mut *mod_op_mut;
    }
    let body = module.body();
    let op1 = body.append_operation(arith::constant(
        &ctx,
        IntegerAttribute::new(i32_ty, 1).into(),
        loc,
    ));
    let op2 = body.append_operation(arith::constant(
        &ctx,
        IntegerAttribute::new(i32_ty, 2).into(),
        loc,
    ));
    assert_eq!(op1, op1);
    assert_ne!(op1, op2);
    op1.set_attribute("tmp", Attribute::unit(&ctx));
    assert_ne!(format!("{op1}"), "");
    let _ignored = op1.location();
    let mut cur_mut = body.first_operation_mut();
    let mut visited = 0usize;
    while let Some(mut m) = cur_mut {
        visited += 1;
        cur_mut = m.next_in_block_mut();
    }
    assert_eq!(visited, 2);
    if let Some(second_mut) = body
        .first_operation_mut()
        .and_then(|mut m| m.next_in_block_mut())
    {
        let _removed = second_mut.remove_from_parent();
    }
    let _removed_first = op1.remove_from_parent();
    Ok(())
}
