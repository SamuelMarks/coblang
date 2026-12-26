//! Split test slice `part2` for `coblang_wasm_suite`.

use super::*;

/// Verifies `package_wasip2_component` pass-through, `wit-embed`, `component-new`, and failure cleanup stages.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn component_packager_pipeline_stages() -> Result<()> {
    let dir = make_scratch_dir("component_pipe")?;
    let fake_tool = dir.join("wasm-tools");
    fs::write(&fake_tool, b"stub")?;
    let sysroot = dir.join("sysroot");
    let adapter_dir = sysroot.join("lib/coblang/wasm32-wasip2/adapters");
    fs::create_dir_all(&adapter_dir)?;
    let cmd_adapter = adapter_dir.join(ComponentAdapterFlavor::Command.canonical_filename());
    fs::write(&cmd_adapter, b"\0asm\x01\x00\x00\x00")?;
    let reactor_adapter = adapter_dir.join(ComponentAdapterFlavor::Reactor.canonical_filename());
    fs::write(&reactor_adapter, b"\0asm\x01\x00\x00\x00")?;

    let comp_in = dir.join("already_comp.wasm");
    fs::write(&comp_in, b"\0asm\x0d\x00\x01\x00")?;
    let comp_out = dir.join("copied_comp.wasm");
    let mut passthrough_spec = ComponentPackageSpec {
        core_wasm_path: comp_in.clone(),
        output_component_path: comp_in.clone(),
        wit_path: None,
        wit_world: None,
        adapter_flavor: ComponentAdapterFlavor::Command,
        explicit_adapter_path: None,
        explicit_wasm_tools_bin: Some(fake_tool.clone()),
        wasm_sysroot_dir: Some(sysroot.clone()),
    };
    let noop = ScriptedComponentRunner::new(Vec::new());
    assert_eq!(package_wasip2_component(&passthrough_spec, &noop)?, comp_in);
    passthrough_spec.output_component_path = comp_out.clone();
    assert_eq!(
        package_wasip2_component(&passthrough_spec, &noop)?,
        comp_out
    );

    let mut wasi_core = Vec::from(b"\0asm\x01\x00\x00\x00".as_slice());
    push_section(&mut wasi_core, 1, &[1, 0x60, 0, 0]);
    push_section(
        &mut wasi_core,
        2,
        b"\x01\x16wasi_snapshot_preview1\x0Bsched_yield\x00\x00",
    );
    let wasi_core_path = dir.join("wasi_core.wasm");
    fs::write(&wasi_core_path, &wasi_core)?;
    let wit_path = dir.join("prog.wit");
    fs::write(
        &wit_path,
        b"package coblang:generated@0.1.0;\nworld demo {}\n",
    )?;
    let built_comp = dir.join("built.component.wasm");

    let ok_exit = WasmComponentToolExit {
        status_code: Some(0),
        stdout: String::new(),
        stderr: String::new(),
    };
    let fail_exit = WasmComponentToolExit {
        status_code: Some(1),
        stdout: String::new(),
        stderr: String::from("err"),
    };
    let full_spec = ComponentPackageSpec {
        core_wasm_path: wasi_core_path,
        output_component_path: built_comp.clone(),
        wit_path: Some(wit_path.clone()),
        wit_world: Some(String::from("demo")),
        adapter_flavor: ComponentAdapterFlavor::Command,
        explicit_adapter_path: None,
        explicit_wasm_tools_bin: Some(fake_tool),
        wasm_sysroot_dir: Some(sysroot),
    };
    let runner_ok = ScriptedComponentRunner::new(vec![Ok(ok_exit.clone()), Ok(ok_exit.clone())]);
    assert_eq!(
        package_wasip2_component(&full_spec, &runner_ok)?,
        built_comp
    );
    assert_eq!(runner_ok.recorded_args.borrow().len(), 2);

    verify_hybrid_wasip2_core_reactor_selection(&dir, &wasi_core, &full_spec, &ok_exit)?;
    passthrough_spec.wit_path = Some(wit_path);
    let _ignored = package_wasip2_component(
        &passthrough_spec,
        &ScriptedComponentRunner::new(vec![Ok(ok_exit.clone()), Ok(ok_exit.clone())]),
    )?;
    assert!(
        package_wasip2_component(
            &full_spec,
            &ScriptedComponentRunner::new(vec![Ok(fail_exit.clone())])
        )
        .is_err()
    );
    assert!(
        package_wasip2_component(
            &full_spec,
            &ScriptedComponentRunner::new(vec![Ok(ok_exit), Ok(fail_exit)])
        )
        .is_err()
    );
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies `package_wasip2_component` pure-core (non-WASI) wrapping and explicit adapter override branches.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
#[test]
fn component_packager_pure_core_and_explicit_adapter_branches() -> Result<()> {
    let dir = make_scratch_dir("component_pure")?;
    let fake_tool = dir.join("wasm-tools");
    fs::write(&fake_tool, b"stub")?;
    let cmd_adapter = dir.join("custom_adapter.wasm");
    fs::write(&cmd_adapter, b"\0asm\x01\x00\x00\x00")?;
    let wit_path = dir.join("prog.wit");
    fs::write(
        &wit_path,
        b"package coblang:generated@0.1.0;\nworld demo {}\n",
    )?;
    let ok_exit = WasmComponentToolExit {
        status_code: Some(0),
        stdout: String::new(),
        stderr: String::new(),
    };
    let pure_core_path = dir.join("pure_core.wasm");
    fs::write(&pure_core_path, b"\0asm\x01\x00\x00\x00")?;
    let mut pure_spec = ComponentPackageSpec {
        core_wasm_path: pure_core_path,
        output_component_path: dir.join("pure.component.wasm"),
        wit_path: Some(wit_path),
        wit_world: None,
        adapter_flavor: ComponentAdapterFlavor::Reactor,
        explicit_adapter_path: None,
        explicit_wasm_tools_bin: Some(fake_tool),
        wasm_sysroot_dir: None,
    };
    let _ignored = package_wasip2_component(
        &pure_spec,
        &ScriptedComponentRunner::new(vec![Ok(ok_exit.clone()), Ok(ok_exit.clone())]),
    )?;
    pure_spec.wit_path = None;
    pure_spec.explicit_adapter_path = Some(cmd_adapter);
    let _ignored =
        package_wasip2_component(&pure_spec, &ScriptedComponentRunner::new(vec![Ok(ok_exit)]))?;
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies `playground_sdk.rs` in-memory compiler frontend APIs and JSON layout rendering.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn playground_sdk_in_memory_apis() -> Result<()> {
    let check_rep = coblang_wasm_check_source(
        "multi.cob",
        MULTI_UNIT_COBOL_SAMPLE,
        SourceFormat::Free,
        PointerByteWidth::Bytes4,
    )?;
    assert!(
        check_rep.ok,
        "unexpected diagnostics: {}",
        check_rep.rendered_diagnostics
    );
    assert_eq!(check_rep.unit_names.len(), 4);

    let layout_32 = coblang_wasm_inspect_layout_json(
        "multi.cob",
        MULTI_UNIT_COBOL_SAMPLE,
        SourceFormat::Free,
        PointerByteWidth::Bytes4,
    )?;
    for expected in [
        "\"pointer_width_bytes\": 4",
        "\"section\": \"FILE\"",
        "\"section\": \"WORKING-STORAGE\"",
        "\"section\": \"EXTERNAL-WORKING-STORAGE\"",
        "\"section\": \"GLOBAL-WORKING-STORAGE\"",
        "\"section\": \"BASED\"",
        "\"section\": \"LOCAL-STORAGE\"",
        "\"section\": \"LINKAGE\"",
        "\"name\": \"FILLER\"",
    ] {
        assert!(layout_32.contains(expected));
    }

    let mut esc_interner = SymbolInterner::default();
    let bs_sym = esc_interner.intern("BS\"\\\x07PROG")?;
    let mut bs_prog = make_empty_hir_program(bs_sym);
    let mut const_item = make_linkage_item(
        1,
        Some(esc_interner.intern("K-CONST")?),
        HirType::Alphanumeric {
            byte_len: 4,
            justified: JustifiedSpec::Left,
        },
    );
    const_item.section = HirStorageSection::CompileTimeConstant;
    bs_prog.data_items.push(const_item);
    let bs_json = render_hir_layout_json(
        &ResolvedHirModule(HirModule {
            programs: vec![bs_prog],
            ..HirModule::default()
        }),
        &esc_interner,
    );
    assert!(bs_json.contains("\\\"") && bs_json.contains("\\\\") && bs_json.contains("\\u0007"));
    assert!(bs_json.contains("\"section\": \"CONSTANT\""));

    assert!(
        coblang_wasm_preprocess(
            "multi.cob",
            MULTI_UNIT_COBOL_SAMPLE,
            SourceFormat::Free,
            PointerByteWidth::Bytes8,
        )?
        .contains("#line 1 \"multi.cob\"")
    );
    assert!(
        coblang_wasm_preprocess(
            "bad_cdf.cob",
            ">>SOURCE FORMAT IS FREE\n>>IF UNDEFINED_CDF_EXPR =\n",
            SourceFormat::Free,
            PointerByteWidth::Bytes4,
        )
        .is_err()
    );
    let syn_err_src = ">>SOURCE FORMAT IS FREE\nIDENTIFICATION DIVISION.\nPROGRAM-ID.\n";
    assert!(
        !coblang_wasm_check_source(
            "s.cob",
            syn_err_src,
            SourceFormat::Free,
            PointerByteWidth::Bytes4
        )?
        .ok
    );
    assert!(
        coblang_wasm_inspect_layout_json(
            "s.cob",
            syn_err_src,
            SourceFormat::Free,
            PointerByteWidth::Bytes4
        )
        .is_err()
    );
    Ok(())
}

/// Verifies `run_coblang_wasm_cli` across all subcommands and executes the `coblang-wasm` binary.
///
/// # Errors
///
/// Returns `CoblangError` if any fallible setup, compilation, or runtime step under test fails.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn playground_sdk_cli_subcommands_and_binary() -> Result<()> {
    let sema_err_src = ">>SOURCE FORMAT IS FREE\nIDENTIFICATION DIVISION.\nPROGRAM-ID. SEMA-BAD.\nPROCEDURE DIVISION.\n    MOVE NO-SUCH-VAR TO ALSO-MISSING.\n";
    assert!(
        !coblang_wasm_check_source(
            "e.cob",
            sema_err_src,
            SourceFormat::Free,
            PointerByteWidth::Bytes4
        )?
        .ok
    );
    assert!(
        coblang_wasm_emit_wit(
            "e.cob",
            sema_err_src,
            SourceFormat::Free,
            PointerByteWidth::Bytes4,
            &WitDocumentOptions::default(),
        )
        .is_err()
    );

    let dir = make_scratch_dir("cli")?;
    let valid_cob = dir.join("valid.cob");
    fs::write(
        &valid_cob,
        ">>SOURCE FORMAT IS FREE\nIDENTIFICATION DIVISION.\nPROGRAM-ID. CLI-DEMO.\nDATA DIVISION.\nLINKAGE SECTION.\n01 L-A PIC S9(9) COMP-5.\nPROCEDURE DIVISION USING L-A.\n    GOBACK.\n",
    )?;
    let bad_cob = dir.join("bad.cob");
    fs::write(&bad_cob, sema_err_src)?;

    let bomb_cob = dir.join("bomb.cob");
    fs::write(
        &bomb_cob,
        format!(
            ">>SOURCE FORMAT IS FREE\nREPLACE ==A== BY ==A A A A A A A A A A==.\n{}A.\n",
            "REPLACE ALSO ==A== BY ==A A A A A A A A A A==.\n".repeat(5)
        ),
    )?;
    let wasm_ok = dir.join("ok.wasm");
    fs::write(&wasm_ok, b"\0asm\x01\x00\x00\x00")?;
    let wasm_bad = dir.join("bad.wasm");
    fs::write(&wasm_bad, b"NOPE")?;

    let run_cli = |argv: &[&str]| -> i32 {
        let owned: Vec<String> = argv.iter().map(|s| (*s).to_owned()).collect();
        let mut out = Vec::new();
        let mut err = Vec::new();
        run_coblang_wasm_cli(&owned, &mut out, &mut err)
    };

    for (argv, expected) in [
        (&[][..], 2),
        (&["--help"][..], 0),
        (&["--version"][..], 0),
        (&["bogus-cmd"][..], 2),
        (&["check"][..], 2),
        (&["check", "--unknown-flag", "x.cob"][..], 2),
        (&["emit-wit", "-o"][..], 2),
        (&["check", "/nonexistent/coblang/nope.cob"][..], 1),
        (&["inspect-wasm"][..], 2),
    ] {
        assert_eq!(run_cli(argv), expected);
    }

    let v_str = valid_cob.to_string_lossy().into_owned();
    let b_str = bad_cob.to_string_lossy().into_owned();
    let bomb_str = bomb_cob.to_string_lossy().into_owned();
    let out_i = dir.join("out.i").to_string_lossy().into_owned();
    let dir_s = dir.to_string_lossy().into_owned();
    let glue_dir = dir.join("glue_out").to_string_lossy().into_owned();

    assert_eq!(run_cli(&["check", "--free", "--ilp32", &v_str]), 0);
    assert_eq!(run_cli(&["check", "--fixed", "--lp64", &b_str]), 1);
    assert_eq!(run_cli(&["check", "--free", &bomb_str]), 1);
    assert_eq!(run_cli(&["preprocess", &v_str]), 0);
    assert_eq!(run_cli(&["preprocess", "-o", &out_i, &v_str]), 0);
    assert_eq!(run_cli(&["preprocess", "-o", &dir_s, &v_str]), 1);
    assert_eq!(run_cli(&["preprocess", &bomb_str]), 1);
    assert_eq!(run_cli(&["layout-json", &v_str]), 0);
    assert_eq!(run_cli(&["layout-json", &b_str]), 1);
    assert_eq!(run_cli(&["layout-json", &bomb_str]), 1);
    assert_eq!(run_cli(&["emit-wit", &v_str]), 0);
    assert_eq!(run_cli(&["emit-wit", &b_str]), 1);
    assert_eq!(run_cli(&["emit-js-glue", &v_str]), 0);
    assert_eq!(
        run_cli(&["emit-js-glue", "--out-dir", &glue_dir, &v_str]),
        0
    );
    assert_eq!(run_cli(&["emit-js-glue", &b_str]), 1);
    assert_eq!(run_cli(&["emit-js-glue", "Cargo.toml"]), 1);
    assert_eq!(run_cli(&["inspect-wasm", &wasm_ok.to_string_lossy()]), 0);
    assert_eq!(run_cli(&["inspect-wasm", &wasm_bad.to_string_lossy()]), 1);

    let bin_status = Command::new(env!("CARGO_BIN_EXE_coblang-wasm"))
        .args(["check", "--free", &v_str])
        .status()?;
    assert!(bin_status.success());
    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}

/// Verifies every interior byte-truncation boundary across Custom, Type, Import, Function, Memory, and Export sections.
///
/// # Errors
///
/// Returns [`CoblangError`] if the complete baseline sections unexpectedly fail validation.
///
/// # Panics
///
/// Panics if any truncated WebAssembly section payload unexpectedly passes validation.
#[test]
fn wasm_binary_section_truncation_every_byte_boundary() -> Result<()> {
    let custom_payload: &[u8] = b"\x04name";
    let type_payload: &[u8] = &[1, 0x60, 1, 0x7F, 1, 0x7F];
    let import_payload: &[u8] = concat!(
        "\x05",
        "\x01m\x01f\x00\x00",
        "\x01m\x01t\x01\x70\x00\x01",
        "\x01m\x01n\x02\x01\x01\x02",
        "\x01m\x01g\x03\x7f\x00",
        "\x01m\x01e\x04\x00\x00",
    )
    .as_bytes();
    let func_payload: &[u8] = &[1, 0];
    let mem_payload: &[u8] = &[1, 0, 1];
    let export_payload: &[u8] = b"\x01\x01x\x03\x00";

    let mut full = Vec::from(b"\0asm\x01\x00\x00\x00".as_slice());
    push_section(&mut full, 0, custom_payload);
    push_section(&mut full, 1, type_payload);
    push_section(&mut full, 2, import_payload);
    push_section(&mut full, 3, func_payload);
    push_section(&mut full, 7, export_payload);
    let _summary = validate_and_profile_wasm_bytes("full_ok.wasm", &full)?;

    for (sec_id, payload) in [
        (0_u8, custom_payload),
        (1_u8, type_payload),
        (2_u8, import_payload),
        (3_u8, func_payload),
        (5_u8, mem_payload),
        (7_u8, export_payload),
    ] {
        for cut in 0..payload.len() {
            let Some(prefix) = payload.get(..cut) else {
                continue;
            };
            let mut buf = Vec::from(b"\0asm\x01\x00\x00\x00".as_slice());
            if sec_id == 3 {
                push_section(&mut buf, 1, type_payload);
            }
            push_section(&mut buf, sec_id, prefix);
            assert!(
                validate_and_profile_wasm_bytes("trunc.wasm", &buf).is_err(),
                "expected section {sec_id} truncated at {cut} to fail"
            );
        }
    }
    Ok(())
}

/// Verifies world, UDF, and alternate-entry identifier error propagation paths in `wit_gen.rs`.
///
/// # Errors
///
/// Returns [`CoblangError`] if symbol interning fails.
///
/// # Panics
///
/// Panics if any malformed synthetic HIR unit unexpectedly succeeds in WIT generation.
#[test]
fn wit_generator_remaining_error_propagation_paths() -> Result<()> {
    let mut interner = SymbolInterner::default();
    let ok_sym = interner.intern("OK-PROG")?;
    let bad_sym = interner.intern("---")?;
    let ok_prog = make_empty_hir_program(ok_sym);
    let ok_hir = ResolvedHirModule(HirModule {
        programs: vec![ok_prog.clone()],
        ..HirModule::default()
    });
    assert!(
        generate_wit_for_hir(
            &ok_hir,
            &interner,
            &WitDocumentOptions {
                world_name_override: Some(String::from("---")),
                ..WitDocumentOptions::default()
            },
        )
        .is_err()
    );

    let bad_world_hir = ResolvedHirModule(HirModule {
        programs: vec![make_empty_hir_program(bad_sym)],
        ..HirModule::default()
    });
    assert!(
        generate_wit_for_hir(&bad_world_hir, &interner, &WitDocumentOptions::default()).is_err()
    );

    let bad_udf_hir = ResolvedHirModule(HirModule {
        programs: vec![ok_prog.clone()],
        functions: vec![HirFunction {
            name: bad_sym,
            external_name: bad_sym,
            body: make_empty_hir_program(bad_sym),
        }],
        ..HirModule::default()
    });
    assert!(generate_wit_for_hir(&bad_udf_hir, &interner, &WitDocumentOptions::default()).is_err());

    let mut bad_entry_prog = ok_prog;
    bad_entry_prog
        .entry_statements
        .push(HirStmt::AltEntry(Box::new(HirAltEntrySpec {
            entry_name: bad_sym,
            using_params: Vec::new(),
            span: dummy_span(),
        })));
    assert!(
        generate_wit_for_hir(
            &ResolvedHirModule(HirModule {
                programs: vec![bad_entry_prog],
                ..HirModule::default()
            }),
            &interner,
            &WitDocumentOptions::default(),
        )
        .is_err()
    );
    Ok(())
}

/// Verifies `USING` parameter and `RETURNING` item error propagation paths in `wit_gen.rs`.
///
/// # Errors
///
/// Returns [`CoblangError`] if symbol interning fails.
///
/// # Panics
///
/// Panics if any malformed parameter or return item unexpectedly succeeds in WIT generation.
#[test]
fn wit_generator_param_and_return_error_propagation_paths() -> Result<()> {
    let mut interner = SymbolInterner::default();
    let ok_sym = interner.intern("OK-PROG")?;
    let bad_sym = interner.intern("---")?;
    let grp_ty = HirType::Group {
        static_byte_len: 4,
        odo_presence: DynamicOdoPresence::StaticSize,
    };
    let ok_prog = make_empty_hir_program(ok_sym);

    let mut bad_param_prog = ok_prog.clone();
    bad_param_prog
        .data_items
        .push(make_linkage_item(1, Some(bad_sym), HirType::Pointer));
    bad_param_prog.using_params = vec![make_using_param(1)];
    assert!(
        generate_wit_for_hir(
            &ResolvedHirModule(HirModule {
                programs: vec![bad_param_prog],
                ..HirModule::default()
            }),
            &interner,
            &WitDocumentOptions::default(),
        )
        .is_err()
    );

    let mut missing_child_grp = make_linkage_item(1, Some(ok_sym), grp_ty.clone());
    missing_child_grp.children = vec![DataItemId::new(999)];
    let mut bad_grp_param_prog = ok_prog.clone();
    bad_grp_param_prog.data_items.push(missing_child_grp);
    bad_grp_param_prog.using_params = vec![make_using_param(1)];
    assert!(
        generate_wit_for_hir(
            &ResolvedHirModule(HirModule {
                programs: vec![bad_grp_param_prog],
                ..HirModule::default()
            }),
            &interner,
            &WitDocumentOptions::default(),
        )
        .is_err()
    );

    let mut missing_ret_prog = ok_prog.clone();
    missing_ret_prog.returning_item = Some(DataItemId::new(999));
    assert!(
        generate_wit_for_hir(
            &ResolvedHirModule(HirModule {
                programs: vec![missing_ret_prog],
                ..HirModule::default()
            }),
            &interner,
            &WitDocumentOptions::default(),
        )
        .is_err()
    );

    let mut bad_ret_grp_prog = ok_prog;
    bad_ret_grp_prog
        .data_items
        .push(make_linkage_item(1, Some(bad_sym), grp_ty));
    bad_ret_grp_prog.returning_item = Some(DataItemId::new(1));
    assert!(
        generate_wit_for_hir(
            &ResolvedHirModule(HirModule {
                programs: vec![bad_ret_grp_prog],
                ..HirModule::default()
            }),
            &interner,
            &WitDocumentOptions::default(),
        )
        .is_err()
    );
    Ok(())
}

/// Verifies nested group-field error propagation in `wit_gen.rs`.
///
/// # Errors
///
/// Returns [`CoblangError`] if symbol interning fails.
///
/// # Panics
///
/// Panics if any malformed nested group unexpectedly succeeds in WIT generation.
#[test]
fn wit_nested_group_field_error_propagation() -> Result<()> {
    let mut interner = SymbolInterner::default();
    let ok_sym = interner.intern("OK-GRP")?;
    let bad_sym = interner.intern("---")?;
    let grp_ty = HirType::Group {
        static_byte_len: 4,
        odo_presence: DynamicOdoPresence::StaticSize,
    };

    let mut p_bad_field = make_empty_hir_program(ok_sym);
    let mut outer1 = make_linkage_item(1, Some(ok_sym), grp_ty.clone());
    outer1.children = vec![DataItemId::new(2)];
    p_bad_field.data_items.push(outer1);
    p_bad_field
        .data_items
        .push(make_linkage_item(2, Some(bad_sym), HirType::Pointer));
    p_bad_field.using_params = vec![make_using_param(1)];
    assert!(
        generate_wit_for_hir(
            &ResolvedHirModule(HirModule {
                programs: vec![p_bad_field],
                ..HirModule::default()
            }),
            &interner,
            &WitDocumentOptions::default(),
        )
        .is_err()
    );

    let mut p_bad_subgrp = make_empty_hir_program(ok_sym);
    let mut outer2 = make_linkage_item(1, Some(ok_sym), grp_ty.clone());
    outer2.children = vec![DataItemId::new(2)];
    let mut inner2 = make_linkage_item(2, Some(ok_sym), grp_ty);
    inner2.children = vec![DataItemId::new(999)];
    p_bad_subgrp.data_items.push(outer2);
    p_bad_subgrp.data_items.push(inner2);
    p_bad_subgrp.using_params = vec![make_using_param(1)];
    assert!(
        generate_wit_for_hir(
            &ResolvedHirModule(HirModule {
                programs: vec![p_bad_subgrp],
                ..HirModule::default()
            }),
            &interner,
            &WitDocumentOptions::default(),
        )
        .is_err()
    );
    Ok(())
}

/// Verifies native `wasi:cli/run` with explicit adapter and remaining error propagation in `component.rs`.
///
/// # Errors
///
/// Returns [`CoblangError`] if fixture creation or expected component packaging fails.
///
/// # Panics
///
/// Panics if any expected error path unexpectedly succeeds.
#[test]
fn component_packager_edge_branches() -> Result<()> {
    let dir = make_scratch_dir("component_edges")?;
    let fake_tool = dir.join("wasm-tools");
    fs::write(&fake_tool, b"stub")?;
    let explicit_adapter = dir.join("custom_adapter.wasm");
    fs::write(&explicit_adapter, b"\0asm\x01\x00\x00\x00")?;
    let comp_in = dir.join("comp.wasm");
    fs::write(&comp_in, b"\0asm\x0d\x00\x01\x00")?;
    let wit_file = dir.join("demo.wit");
    fs::write(
        &wit_file,
        b"package coblang:generated@0.1.0;\nworld demo {}\n",
    )?;

    let mut p2_core = Vec::from(b"\0asm\x01\x00\x00\x00".as_slice());
    push_section(&mut p2_core, 1, &[1, 0x60, 0, 0]);
    push_section(&mut p2_core, 3, &[1, 0]);
    push_section(&mut p2_core, 7, b"\x01\x12wasi:cli/run@0.2.0\x00\x00");
    let p2_core_path = dir.join("p2_core.wasm");
    fs::write(&p2_core_path, &p2_core)?;

    let noop = ScriptedComponentRunner::new(Vec::new());
    let mut base_spec = ComponentPackageSpec {
        core_wasm_path: p2_core_path,
        output_component_path: dir.join("out.wasm"),
        wit_path: None,
        wit_world: None,
        adapter_flavor: ComponentAdapterFlavor::Command,
        explicit_adapter_path: Some(explicit_adapter),
        explicit_wasm_tools_bin: Some(fake_tool),
        wasm_sysroot_dir: None,
    };
    let _built = package_wasip2_component(&base_spec, &noop)?;

    assert!(
        package_wasip2_component(
            &ComponentPackageSpec {
                core_wasm_path: dir.join("missing_core.wasm"),
                ..base_spec.clone()
            },
            &noop,
        )
        .is_err()
    );
    assert!(
        package_wasip2_component(
            &ComponentPackageSpec {
                core_wasm_path: comp_in,
                output_component_path: dir.join("missing_sub/out.wasm"),
                ..base_spec.clone()
            },
            &noop,
        )
        .is_err()
    );
    assert!(
        package_wasip2_component(
            &ComponentPackageSpec {
                explicit_adapter_path: Some(dir.join("missing_adapter.wasm")),
                ..base_spec.clone()
            },
            &noop,
        )
        .is_err()
    );

    let fail_embed = ScriptedComponentRunner::new(vec![Err(CoblangError::InvalidCli {
        message: String::from("spawn fail embed"),
    })]);
    base_spec.wit_path = Some(wit_file);
    assert!(package_wasip2_component(&base_spec, &fail_embed).is_err());

    let fail_new = ScriptedComponentRunner::new(vec![Err(CoblangError::InvalidCli {
        message: String::from("spawn fail new"),
    })]);
    base_spec.wit_path = None;
    assert!(package_wasip2_component(&base_spec, &fail_new).is_err());

    let _ignored = fs::remove_dir_all(&dir);
    Ok(())
}
