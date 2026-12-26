//! Integration tests for `track_10h_rt_core_suite` (track 10h rt core suite).

use coblang_rt_core::exceptions::{
    DEBUG_ITEM_HEADER_LEN, DebugItemState, DebugRuntimeSwitch, DebugTriggerKind, DumpDestination,
    DumpItemRow, DumpSectionKind, DumpStackFrame, ExceptionCode, ExceptionRecord,
    ExceptionRuntimeState, MEMORY_CHECK_CANARY, ProfileFrameId, ProfileFrameSpec, ProfileNodeKind,
    RenderedModuleDump, RuntimeProfiler, RuntimeTraceTracker, TraceItemKind, TurnCheckingMode,
    format_cob_stacktrace, format_dump_raw_bytes, format_dump_section, format_module_dump_report,
    resolve_dump_destination, verify_memory_canary,
};

/// Silence `unused_crate_dependencies` across crate dependencies.
use coblang_codegen as _;
use coblang_common as _;
use coblang_diag as _;
use coblang_dynload as _;
use coblang_hir as _;
use coblang_mlir as _;
use coblang_mlir_ffi as _;
use coblang_pp as _;
use coblang_rt as _;
use coblang_sema as _;
use coblang_syntax as _;

/// Verifies `EC-BOUNDS` alias parsing and `DebugTriggerKind` static labels.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn ec_bounds_alias_and_debug_trigger_kinds() -> coblang_common::Result<()> {
    assert_eq!(
        ExceptionCode::from_cobol_name("ec-bounds").ok(),
        Some(ExceptionCode::EcBound)
    );
    assert_eq!(
        DebugTriggerKind::StartProgram.static_contents_label(),
        Some(&b"START PROGRAM"[..])
    );
    assert_eq!(
        DebugTriggerKind::FallThrough.static_contents_label(),
        Some(&b"FALL THROUGH"[..])
    );
    assert_eq!(
        DebugTriggerKind::PerformLoop.static_contents_label(),
        Some(&b"PERFORM LOOP"[..])
    );
    assert_eq!(
        DebugTriggerKind::GoToTransfer.static_contents_label(),
        Some(&b""[..])
    );
    assert_eq!(
        DebugTriggerKind::DataReference.static_contents_label(),
        None
    );
    assert_eq!(
        DebugTriggerKind::FileOperation.static_contents_label(),
        None
    );
    core::hint::black_box(Ok(()))
}

/// Verifies `READY TRACE` / `RESET TRACE` state transitions and trace event formatting.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn runtime_trace_tracker_formatting_and_toggles() -> coblang_common::Result<()> {
    let mut ex = ExceptionRuntimeState::default();
    assert!(!ex.trace().is_active());
    assert!(
        ex.trace_mut()
            .format_event(
                "minit.cob",
                "minit",
                TraceItemKind::Section,
                "OTHER-SEC",
                14
            )
            .is_none()
    );
    ex.trace_mut().ready_trace();
    assert!(ex.trace().is_active());
    let first = ex
        .trace_mut()
        .format_event(
            "minit.cob",
            "minit",
            TraceItemKind::Section,
            "OTHER-SEC",
            14,
        )
        .unwrap_or_default();
    assert_eq!(
        first,
        "Source: 'minit.cob'
Program-Id:  minit
Program-Id:  minit              Section: OTHER-SEC                       Line:     14
"
    );
    let second = ex
        .trace_mut()
        .format_event("minit.cob", "minit", TraceItemKind::Paragraph, "EX", 16)
        .unwrap_or_default();
    assert_eq!(
        second,
        "Program-Id:  minit            Paragraph: EX                              Line:     16
"
    );
    let third = ex
        .trace_mut()
        .format_event("minit.cob", "sub", TraceItemKind::Entry, "sub", 5)
        .unwrap_or_default();
    assert!(third.starts_with(
        "Program-Id:  sub
Program-Id:  sub                  Entry:"
    ));
    let fourth = ex
        .trace_mut()
        .format_event("minit.cob", "sub", TraceItemKind::Statement, "MOVE", 6)
        .unwrap_or_default();
    assert!(fourth.contains("MOVE"));
    let fifth = ex
        .trace_mut()
        .format_event("minit.cob", "callee2b", TraceItemKind::Exit, "callee2b", 14)
        .unwrap_or_default();
    assert!(fifth.contains("Program-Id:  callee2b              Exit: callee2b"));
    ex.trace_mut().reset_trace();
    assert!(!ex.trace().is_active());
    let def_tr = RuntimeTraceTracker::default();
    assert!(!def_tr.is_active());
    ex.reset();
    assert!(!ex.trace().is_active());
    core::hint::black_box(Ok(()))
}

/// Verifies `-fdump` section formatting and `same as` run-length compression.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn dump_section_formatting_and_rle_compression() -> coblang_common::Result<()> {
    assert_eq!(
        format_dump_section(DumpSectionKind::WorkingStorage, &[]),
        ""
    );
    assert_eq!(
        DumpSectionKind::LocalStorage.header_title(),
        "LOCAL-STORAGE"
    );
    assert_eq!(
        DumpSectionKind::from_abi_code(1),
        DumpSectionKind::WorkingStorage
    );
    let rows = vec![
        DumpItemRow {
            level: 1,
            name: String::from("GRP"),
            subscript: None,
            formatted_value: None,
        },
        DumpItemRow {
            level: 5,
            name: String::from("A"),
            subscript: Some(1),
            formatted_value: Some(String::from("'x'")),
        },
        DumpItemRow {
            level: 5,
            name: String::from("A"),
            subscript: Some(2),
            formatted_value: Some(String::from("'x'")),
        },
        DumpItemRow {
            level: 10,
            name: String::from("B"),
            subscript: Some(1),
            formatted_value: Some(String::from("42")),
        },
        DumpItemRow {
            level: 10,
            name: String::from("B"),
            subscript: Some(2),
            formatted_value: Some(String::from("42")),
        },
        DumpItemRow {
            level: 10,
            name: String::from("B"),
            subscript: Some(3),
            formatted_value: Some(String::from("42")),
        },
        DumpItemRow {
            level: 15,
            name: String::from("LEAF"),
            subscript: None,
            formatted_value: Some(String::from("99")),
        },
    ];
    let ws = format_dump_section(DumpSectionKind::WorkingStorage, &rows);
    assert!(ws.contains(
        "WORKING-STORAGE
**********************
"
    ));
    assert!(ws.contains(
        "  05      A (2) same as (1)
"
    ));
    assert!(ws.contains(
        "     10   B (2..3) same as (1)
"
    ));
    assert!(ws.contains("       15 LEAF"));

    let lnk = format_dump_section(
        DumpSectionKind::Linkage,
        &[DumpItemRow {
            level: 1,
            name: String::from("A-TABLE"),
            subscript: None,
            formatted_value: Some(String::from("<NULL> address")),
        }],
    );
    assert!(lnk.contains(
        "LINKAGE
**********************
"
    ));
    assert!(lnk.contains(
        "<NULL> address
"
    ));
    core::hint::black_box(Ok(()))
}

/// Verifies profiler call-stack overflow warnings, live stack trace lines, and legacy CSV output.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn runtime_profiler_stack_overflow_trace_and_csv() -> coblang_common::Result<()> {
    let mut prof = RuntimeProfiler::default();
    assert!(!prof.can_emit_csv());
    assert!(prof.format_stack_trace_line("ENTER").is_none());
    prof.set_max_depth(0);
    prof.set_max_depth(2);

    let m_id = prof.register_frame("prog", "prog", "prog.cob", 4, ProfileNodeKind::Module);
    let m_dup = prof.register_frame("prog", "prog", "prog.cob", 4, ProfileNodeKind::Module);
    assert_eq!(m_id, m_dup);
    let e_id = prof.register_frame("prog", "ent", "prog.cob", 6, ProfileNodeKind::Entry);
    let s_id = prof.register_frame("prog", "SEC", "prog.cob", 7, ProfileNodeKind::Section);
    let p_id = prof.register_frame("prog", "PAR", "prog.cob", 8, ProfileNodeKind::Paragraph);

    assert_eq!(ProfileNodeKind::Module.csv_kind_label(), "PROGRAM");
    assert_eq!(ProfileNodeKind::Entry.csv_kind_label(), "ENTRY");
    assert_eq!(ProfileNodeKind::Section.csv_kind_label(), "SECTION");
    assert_eq!(ProfileNodeKind::Paragraph.csv_kind_label(), "PARAGRAPH");
    assert_eq!(ProfileNodeKind::Call.csv_kind_label(), "CALL");
    assert_eq!(ProfileNodeKind::Call.label(), "CALL");

    assert!(prof.enter_frame(m_id, "prog.cob", 4, 100).is_ok());
    let tr = prof.format_stack_trace_line("ENTER").unwrap_or_default();
    assert_eq!(
        tr,
        "prog (prog.cob:4 MODULE) -> ENTER
"
    );

    assert!(prof.enter_frame(p_id, "prog.cob", 5, 120).is_ok());
    prof.leave_frame(m_id, 200);
    assert!(prof.can_emit_csv());
    let csv = prof.render_csv();
    assert!(csv.contains(
        "prog,PAR,prog.cob,8,PARAGRAPH,1,80
"
    ));

    let ok_enter = prof.enter_frame(m_id, "prog.cob", 4, 300);
    assert!(ok_enter.is_ok());
    assert!(!ok_enter.is_err());
    assert_eq!(ok_enter.err(), None);
    assert!(prof.enter_frame(p_id, "prog.cob", 5, 310).is_ok());
    let ovf = prof.enter_frame(s_id, "prog.cob", 8, 320);
    assert!(!ovf.is_ok());
    assert!(ovf.is_err());
    assert!(
        ovf.err()
            .unwrap_or_default()
            .contains("[[cob_prof]] Profiling overflow at 2 calls")
    );
    assert!(prof.enter_frame(s_id, "prog.cob", 9, 330).is_ok());
    prof.record_hit(e_id);
    prof.leave_frame(s_id, 340);
    prof.leave_frame_tick(s_id);
    assert!(prof.enter_frame_tick(m_id, "prog.cob", 4).is_ok());
    assert!(!prof.can_emit_csv());
    assert!(prof.format_stack_trace_line("ENTER").is_none());

    let mut ex = ExceptionRuntimeState::new();
    assert!(!ex.profiler().can_emit_csv());
    let _ignored = ex
        .profiler_mut()
        .register_frame("p", "p", "p.cob", 1, ProfileNodeKind::Module);
    ex.reset();
    assert!(!ex.profiler().can_emit_csv());
    core::hint::black_box(Ok(()))
}

/// Verifies deterministic synthetic tick profiling and `COB_PROF_FORMAT` CSV template expansion.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn runtime_profiler_structured_ticks_and_csv_templates() -> coblang_common::Result<()> {
    let mut prof = RuntimeProfiler::new();
    let m1 = prof.register_full_frame(ProfileFrameSpec {
        module_id: "prog",
        section_name: "",
        paragraph_name: "",
        entry_name: "",
        source_file: "prog.cob",
        line: 4,
        kind: ProfileNodeKind::Module,
    });
    let s1 = prof.register_full_frame(ProfileFrameSpec {
        module_id: "prog",
        section_name: "1ST",
        paragraph_name: "",
        entry_name: "",
        source_file: "prog.cob",
        line: 5,
        kind: ProfileNodeKind::Section,
    });
    let p1 = prof.register_full_frame(ProfileFrameSpec {
        module_id: "prog",
        section_name: "1ST",
        paragraph_name: "PARA-1",
        entry_name: "",
        source_file: "prog.cob",
        line: 6,
        kind: ProfileNodeKind::Paragraph,
    });
    let c1 = prof.register_frame("prog", "sub", "prog.cob", 7, ProfileNodeKind::Call);
    let e1 = prof.register_frame("prog", "alt", "prog.cob", 8, ProfileNodeKind::Entry);

    assert_eq!(prof.top_frame_id(), None);
    assert!(!prof.consume_alt_fallthrough_skip());
    prof.arm_alt_fallthrough_skip(1);
    assert!(prof.consume_alt_fallthrough_skip());
    assert!(!prof.consume_alt_fallthrough_skip());

    assert!(prof.enter_frame_tick(m1, "prog.cob", 4).is_ok());
    assert_eq!(prof.top_frame_id(), Some(m1));
    prof.record_hit(s1);
    prof.record_hit(e1);
    assert!(prof.enter_frame_tick(p1, "prog.cob", 6).is_ok());
    assert!(prof.enter_frame_tick(c1, "prog.cob", 7).is_ok());
    prof.leave_frame_tick(c1);
    prof.leave_frame_tick(p1);
    prof.leave_frame_tick(m1);

    let def_csv = prof.render_csv_formatted(Some("."), 123_456);
    assert!(def_csv.contains(
        "prog,1ST,,,prog.cob:5,SECTION,3000000,0.003 s,1
"
    ));
    assert!(def_csv.contains(
        "prog,1ST,PARA-1,,prog.cob:6,PARAGRAPH,3000000,0.003 s,1
"
    ));
    let full_csv =
        prof.render_csv_formatted(Some("%i,%m,%s,%p,%e,%f,%l,%w,%k,%t,%h,%n,%x,%"), 123_456);
    assert!(full_csv.starts_with(
        "pid,program-id,section,paragraph,entry,file,line,location,kind,time-ns,time,ncalls,%x,%
"
    ));
    assert!(full_csv.contains("123456,prog,,,,prog.cob,4,prog.cob:4,PROGRAM,"));
    let none_csv = prof.render_csv_formatted(None, 1);
    assert!(none_csv.starts_with(
        "program-id,section,paragraph,entry,location,kind,time-ns,time,ncalls
"
    ));

    prof.set_max_depth(1);
    assert!(!prof.pop_top_frame_tick());
    assert!(prof.enter_frame_tick(m1, "prog.cob", 4).is_ok());
    assert!(prof.pop_top_frame_tick());
    assert!(prof.enter_frame_tick(m1, "prog.cob", 4).is_ok());
    assert!(prof.enter_frame_tick(p1, "prog.cob", 6).is_err());
    assert!(!prof.pop_top_frame_tick());
    core::hint::black_box(Ok(()))
}

/// Covers edge branches across exception masks, `DEBUG-ITEM`, and `READY TRACE` header caching.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn exhaustive_exceptions_and_debug_item_edge_branches() -> coblang_common::Result<()> {
    assert!(ExceptionCode::from_abi_id(999).is_err());
    assert!(ExceptionCode::from_cobol_name("EC-DOES-NOT-EXIST").is_err());
    assert_eq!(TurnCheckingMode::Disabled.to_abi_code(), 0);
    assert_eq!(TurnCheckingMode::Enabled.to_abi_code(), 1);
    assert_eq!(TurnCheckingMode::EnabledWithLocation.to_abi_code(), 2);
    assert_eq!(ProfileNodeKind::Entry.label(), "ENTRY");
    assert_eq!(ProfileNodeKind::Section.label(), "SECTION");

    let mut ex = ExceptionRuntimeState::default();
    let spec_tmp = ProfileFrameSpec {
        module_id: "m",
        section_name: "",
        paragraph_name: "",
        entry_name: "",
        source_file: "m.cob",
        line: 1,
        kind: ProfileNodeKind::Module,
    };
    assert_eq!(spec_tmp, spec_tmp);
    assert_ne!(format!("{spec_tmp:?}"), "");
    let fid_tmp = ex.profiler_mut().register_full_frame(spec_tmp);
    assert!(
        ex.profiler_mut()
            .enter_frame_tick(fid_tmp, "m.cob", 1)
            .is_ok()
    );
    let ex_cloned = ex.clone();
    assert_eq!(ex, ex_cloned);
    assert_ne!(format!("{ex:?}"), "");
    ex.reset();
    assert!(!ex.profiler().can_emit_csv());
    assert!(ex.pop_turn_state().is_err());
    assert!(ex.last_record().is_none());
    assert_eq!(ex.last_io_status(), *b"00");
    assert_eq!(ex.exception_status_31(), [b' '; 31]);
    assert_eq!(ex.exception_statement_31(), [b' '; 31]);
    ex.apply_turn(ExceptionCode::EcAll, TurnCheckingMode::EnabledWithLocation);
    ex.apply_turn(ExceptionCode::EcBoundSubscript, TurnCheckingMode::Disabled);
    assert!(!ex.is_enabled(ExceptionCode::EcBoundSubscript));
    assert!(ex.is_enabled(ExceptionCode::EcValidateRelation));
    assert!(ex.is_location_enabled(ExceptionCode::EcValidateRelation));
    assert!(ex.is_enabled(ExceptionCode::EcDataConversion));
    assert!(ex.is_location_enabled(ExceptionCode::EcDataConversion));
    ex.raise(ExceptionRecord {
        code: ExceptionCode::EcSizeZeroDivide,
        statement: String::from("divide"),
        location: String::from("P; S; 9"),
        file_name: String::new(),
    });
    assert!(ex.exception_status_31().starts_with(b"EC-SIZE-ZERO-DIVIDE"));
    assert!(ex.exception_statement_31().starts_with(b"DIVIDE"));
    assert!(ex.enter_declarative().is_ok());
    assert!(ex.enter_declarative().is_err());
    ex.leave_declarative();
    ex.raise_io_verbatim(
        *b"35",
        ExceptionRecord {
            code: ExceptionCode::EcIoPermanentError,
            statement: String::from("OPEN"),
            location: String::from("P; S; 10"),
            file_name: String::from("F1"),
        },
    );
    assert!(ex.last_record().is_some());
    assert_eq!(ex.last_io_status(), *b"35");

    let mut dbg = DebugItemState::default();
    assert_eq!(dbg.runtime_switch(), DebugRuntimeSwitch::DefaultFromProgram);
    dbg.populate("12", "VAR-A", [Some(-5), Some(12), None], b"HELLO");
    let rec = dbg.to_record_bytes(8);
    assert_eq!(rec.len(), DEBUG_ITEM_HEADER_LEN + 8);
    dbg.clear();
    assert_eq!(dbg.debug_line, [b' '; 6]);

    let mut tr = RuntimeTraceTracker::new();
    tr.ready_trace();
    let _ignored = tr.format_event("a.cob", "m1", TraceItemKind::Entry, "m1", 1);
    let same_mod = tr
        .format_event("a.cob", "m1", TraceItemKind::Statement, "DISPLAY", 2)
        .unwrap_or_default();
    assert!(!same_mod.contains("Source:"));
    assert!(!same_mod.starts_with(
        "Program-Id:  m1
"
    ));
    core::hint::black_box(Ok(()))
}

/// Verifies [`DumpSectionKind`] ABI code roundtrips, [`resolve_dump_destination`], and [`format_dump_raw_bytes`].
///
/// # Panics
///
/// Panics if any assertion in this helper fails.
fn assert_dump_section_abi_and_raw_bytes() {
    assert_eq!(DumpSectionKind::FileSection.header_title(), "FILE");
    assert_eq!(DumpSectionKind::Linkage.header_title(), "LINKAGE");
    assert_eq!(DumpSectionKind::FileSection.to_abi_code(), 0);
    assert_eq!(DumpSectionKind::WorkingStorage.to_abi_code(), 1);
    assert_eq!(DumpSectionKind::LocalStorage.to_abi_code(), 2);
    assert_eq!(DumpSectionKind::Linkage.to_abi_code(), 3);
    assert_eq!(
        DumpSectionKind::from_abi_code(0),
        DumpSectionKind::FileSection
    );
    assert_eq!(
        DumpSectionKind::from_abi_code(2),
        DumpSectionKind::LocalStorage
    );
    assert_eq!(DumpSectionKind::from_abi_code(3), DumpSectionKind::Linkage);
    assert_eq!(
        DumpSectionKind::from_abi_code(9),
        DumpSectionKind::WorkingStorage
    );

    assert_eq!(resolve_dump_destination(None), DumpDestination::Stderr);
    assert_eq!(
        resolve_dump_destination(Some("  ")),
        DumpDestination::Stderr
    );
    assert_eq!(
        resolve_dump_destination(Some("none")),
        DumpDestination::Disabled
    );
    assert_eq!(
        resolve_dump_destination(Some("out.dump")),
        DumpDestination::File(String::from("out.dump"))
    );

    assert_eq!(format_dump_raw_bytes(b""), "''");
    assert_eq!(format_dump_raw_bytes(b"   "), "ALL SPACES");
    assert_eq!(format_dump_raw_bytes(b"\0\0"), "ALL LOW-VALUES");
    assert_eq!(format_dump_raw_bytes(b"\xFF\xFF"), "ALL HIGH-VALUES");
    assert_eq!(format_dump_raw_bytes(b"AB"), "'AB'");
    assert_eq!(format_dump_raw_bytes(b"\x01\x7F"), "0x017f");
}

/// Covers `-fdump` sections and raw byte notation edge branches.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn exhaustive_dump_section_and_raw_byte_branches() -> coblang_common::Result<()> {
    assert_dump_section_abi_and_raw_bytes();

    let row_tmp = DumpItemRow {
        level: 1,
        name: String::from("X"),
        subscript: None,
        formatted_value: None,
    };
    assert_eq!(row_tmp, row_tmp.clone());
    assert_ne!(format!("{row_tmp:?}"), "");

    let dump = format_dump_section(
        DumpSectionKind::WorkingStorage,
        &[
            DumpItemRow {
                level: 77,
                name: String::from("IND"),
                subscript: None,
                formatted_value: Some(String::from("1")),
            },
            DumpItemRow {
                level: 3,
                name: String::from("SINGLE-OCC"),
                subscript: Some(1),
                formatted_value: Some(String::from("7")),
            },
            DumpItemRow {
                level: 5,
                name: String::from("DIFF-LVL"),
                subscript: Some(2),
                formatted_value: Some(String::from("7")),
            },
            DumpItemRow {
                level: 5,
                name: String::from("DIFF-LVL"),
                subscript: Some(4),
                formatted_value: Some(String::from("7")),
            },
            DumpItemRow {
                level: 5,
                name: String::from("DIFF-LVL"),
                subscript: Some(5),
                formatted_value: Some(String::from("8")),
            },
            DumpItemRow {
                level: 5,
                name: String::from("OTHER-NAME"),
                subscript: Some(6),
                formatted_value: Some(String::from("8")),
            },
            DumpItemRow {
                level: 3,
                name: String::from("GRP-OCC"),
                subscript: Some(1),
                formatted_value: None,
            },
            DumpItemRow {
                level: 5,
                name: String::from("TAIL-SUB"),
                subscript: Some(1),
                formatted_value: Some(String::from("9")),
            },
        ],
    );
    assert!(dump.contains("77        IND"));
    assert!(dump.contains("  03      SINGLE-OCC (1)"));
    assert!(dump.contains(
        "  03      GRP-OCC (1).
"
    ));
    core::hint::black_box(Ok(()))
}

/// Covers `format_cob_stacktrace`, `format_module_dump_report`, and `verify_memory_canary` edge branches.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn stacktrace_report_and_memory_canary_formatting() -> coblang_common::Result<()> {
    assert_eq!(format_cob_stacktrace(&[], ""), "");
    let frames = vec![
        DumpStackFrame {
            module_name: String::from("prog"),
            entry_name: String::new(),
            entry_file: String::from("prog.cob"),
            entry_line: 10,
            last_verb: String::new(),
            locations: vec![(String::new(), String::from("prog.cob"), 12)],
        },
        DumpStackFrame {
            module_name: String::from("sub1"),
            entry_name: String::from("sub1"),
            entry_file: String::from("sub1.cob"),
            entry_line: 5,
            last_verb: String::from("MOVE"),
            locations: vec![
                (String::from("MAIN-P"), String::from("sub1.cob"), 8),
                (String::new(), String::from("sub1.cob"), 6),
            ],
        },
    ];
    let st_auto = format_cob_stacktrace(&frames, "");
    assert!(st_auto.contains(r#"Last statement of "sub1" was MOVE"#));
    assert!(st_auto.contains("MAIN-P at sub1.cob:8"));
    assert!(st_auto.contains("\tat sub1.cob:6"));
    assert!(st_auto.contains(r#"Last statement of "prog" was STATEMENT at line 12 of prog.cob"#));
    assert!(st_auto.contains("Started by prog"));
    let st_explicit = format_cob_stacktrace(&frames, "./prog");
    assert!(st_explicit.contains("Started by ./prog"));

    let mods = vec![RenderedModuleDump {
        program_id: String::from("sub1"),
        source_file: String::from("sub1.cob"),
        compile_time: String::from("Jan 25 2002 12:00:00"),
        sections: vec![
            (DumpSectionKind::LocalStorage, Vec::new()),
            (
                DumpSectionKind::WorkingStorage,
                vec![DumpItemRow {
                    level: 1,
                    name: String::from("PTR-ITEM"),
                    subscript: None,
                    formatted_value: Some(String::from("<NULL> address")),
                }],
            ),
        ],
    }];
    let rep = format_module_dump_report("NULL ptr", &st_auto, &mods);
    assert!(rep.contains("Module dump due to NULL ptr"));
    assert!(rep.contains("Dump Program-Id sub1 from sub1.cob"));
    assert!(rep.contains("<NULL> address"));
    let rep_nostack = format_module_dump_report("NULL ptr", "", &[]);
    assert!(!rep_nostack.contains("Started by"));

    assert!(verify_memory_canary("prog", "TBL", "prog.cob", 20, &MEMORY_CHECK_CANARY).is_none());
    let bad = verify_memory_canary("prog", "TBL", "prog.cob", 20, &[0_u8; 8]);
    assert_eq!(
        bad.as_deref(),
        Some(
            "libcob: prog.cob:20: error: memory violation detected for 'TBL' after CALL
"
        )
    );
    core::hint::black_box(Ok(()))
}

/// Covers `RuntimeProfiler` section lookup and orphan paragraph parent resolution.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn exhaustive_profiler_lookup_branches() -> coblang_common::Result<()> {
    let mut prof = RuntimeProfiler::new();
    let _s_other_mod = prof.register_full_frame(ProfileFrameSpec {
        module_id: "m0",
        section_name: "SEC-B",
        paragraph_name: "",
        entry_name: "",
        source_file: "m0.cob",
        line: 5,
        kind: ProfileNodeKind::Section,
    });
    let m1 = prof.register_full_frame(ProfileFrameSpec {
        module_id: "m1",
        section_name: "",
        paragraph_name: "",
        entry_name: "",
        source_file: "m1.cob",
        line: 1,
        kind: ProfileNodeKind::Module,
    });
    let _m1_other_file = prof.register_full_frame(ProfileFrameSpec {
        module_id: "m1",
        section_name: "",
        paragraph_name: "",
        entry_name: "",
        source_file: "copy1.cpy",
        line: 1,
        kind: ProfileNodeKind::Module,
    });
    let _s_first = prof.register_full_frame(ProfileFrameSpec {
        module_id: "m1",
        section_name: "SEC-A",
        paragraph_name: "",
        entry_name: "",
        source_file: "m1.cob",
        line: 10,
        kind: ProfileNodeKind::Section,
    });
    let _s_second = prof.register_full_frame(ProfileFrameSpec {
        module_id: "m1",
        section_name: "SEC-B",
        paragraph_name: "",
        entry_name: "",
        source_file: "m1.cob",
        line: 20,
        kind: ProfileNodeKind::Section,
    });
    let p_in_sec_b = prof.register_full_frame(ProfileFrameSpec {
        module_id: "m1",
        section_name: "SEC-B",
        paragraph_name: "P-B",
        entry_name: "",
        source_file: "m1.cob",
        line: 21,
        kind: ProfileNodeKind::Paragraph,
    });
    let p_orphan = prof.register_full_frame(ProfileFrameSpec {
        module_id: "m1",
        section_name: "MISSING-SEC",
        paragraph_name: "P1",
        entry_name: "",
        source_file: "m1.cob",
        line: 2,
        kind: ProfileNodeKind::Paragraph,
    });
    assert!(prof.enter_frame_tick(m1, "m1.cob", 1).is_ok());
    assert!(prof.enter_frame_tick(p_in_sec_b, "m1.cob", 21).is_ok());
    prof.leave_frame_tick(p_in_sec_b);
    assert!(prof.enter_frame_tick(p_orphan, "m1.cob", 2).is_ok());
    let leg = prof.render_csv();
    assert!(leg.contains("m1,m1,m1.cob,1,MODULE,1,"));
    core::hint::black_box(Ok(()))
}

/// Covers `RuntimeProfiler` zero-line deduplication, bogus frame IDs, format edge cases, and depth overflow.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn exhaustive_profiler_bogus_id_and_overflow_branches() -> coblang_common::Result<()> {
    let mut prof = RuntimeProfiler::new();
    let m1 = prof.register_full_frame(ProfileFrameSpec {
        module_id: "m1",
        section_name: "",
        paragraph_name: "",
        entry_name: "",
        source_file: "m1.cob",
        line: 1,
        kind: ProfileNodeKind::Module,
    });
    let m2 = prof.register_full_frame(ProfileFrameSpec {
        module_id: "m2",
        section_name: "",
        paragraph_name: "",
        entry_name: "",
        source_file: "m2.cob",
        line: 0,
        kind: ProfileNodeKind::Module,
    });
    let m2_lookup = prof.register_full_frame(ProfileFrameSpec {
        module_id: "m2",
        section_name: "",
        paragraph_name: "",
        entry_name: "",
        source_file: "m2.cob",
        line: 9,
        kind: ProfileNodeKind::Module,
    });
    assert_ne!(m2, m2_lookup);
    let m2_zero = prof.register_full_frame(ProfileFrameSpec {
        module_id: "m2",
        section_name: "",
        paragraph_name: "",
        entry_name: "",
        source_file: "m2.cob",
        line: 0,
        kind: ProfileNodeKind::Module,
    });
    assert_eq!(m2, m2_zero);
    let bogus = ProfileFrameId::new(999);
    prof.record_hit(bogus);
    assert!(prof.enter_frame_tick(bogus, "m1.cob", 1).is_ok());
    let _ignored = prof.format_stack_trace_line("ENTER");
    prof.leave_frame_tick(m1);
    assert!(prof.enter_frame_tick(m2_lookup, "m2.cob", 9).is_ok());
    prof.leave_frame(bogus, 10_000_000);
    let csv_trail = prof.render_csv_formatted(Some("%m,%"), 42);
    assert!(csv_trail.contains(
        "m2,%
"
    ));
    let csv_empty = prof.render_csv_formatted(Some("   "), 42);
    assert!(csv_empty.starts_with("program-id,"));
    assert_eq!(format_dump_raw_bytes(b"A"), "'A'");
    core::hint::black_box(Ok(()))
}

/// Covers `RuntimeProfiler` section-parent matching across multiple modules and max-depth overflow.
///
/// # Panics
///
/// Panics if any assertion in this test fails.
///
/// # Errors
///
/// Returns `CoblangError` if any invariant check under test fails.
#[test]
fn exhaustive_profiler_section_parent_and_depth_overflow() -> coblang_common::Result<()> {
    let mut prof = RuntimeProfiler::new();
    let m1 = prof.register_full_frame(ProfileFrameSpec {
        module_id: "m1",
        section_name: "",
        paragraph_name: "",
        entry_name: "",
        source_file: "m1.cob",
        line: 1,
        kind: ProfileNodeKind::Module,
    });
    let bogus = ProfileFrameId::new(999);

    let other_sec = prof.register_full_frame(ProfileFrameSpec {
        module_id: "other_mod",
        section_name: "SEC-Z",
        paragraph_name: "",
        entry_name: "",
        source_file: "o.cob",
        line: 2,
        kind: ProfileNodeKind::Section,
    });
    prof.record_hit(other_sec);
    let m2_sec = prof.register_full_frame(ProfileFrameSpec {
        module_id: "m2",
        section_name: "SEC-Z",
        paragraph_name: "",
        entry_name: "",
        source_file: "m2.cob",
        line: 3,
        kind: ProfileNodeKind::Section,
    });
    prof.record_hit(m2_sec);
    let m2_par = prof.register_full_frame(ProfileFrameSpec {
        module_id: "m2",
        section_name: "SEC-Z",
        paragraph_name: "PAR-Z",
        entry_name: "",
        source_file: "m2.cob",
        line: 4,
        kind: ProfileNodeKind::Paragraph,
    });
    assert!(prof.enter_frame(m2_par, "m2.cob", 4, 100).is_ok());
    prof.leave_frame(m2_par, 150);
    let orphan_par = prof.register_full_frame(ProfileFrameSpec {
        module_id: "m2",
        section_name: "UNREGISTERED-SEC",
        paragraph_name: "PAR-ORPHAN",
        entry_name: "",
        source_file: "m2.cob",
        line: 5,
        kind: ProfileNodeKind::Paragraph,
    });
    assert!(prof.enter_frame(orphan_par, "m2.cob", 5, 200).is_ok());
    prof.leave_frame(orphan_par, 250);

    prof.set_max_depth(1);
    assert!(prof.enter_frame(bogus, "m1.cob", 1, 0).is_ok());
    assert!(prof.enter_frame(m1, "m1.cob", 2, 0).is_err());

    let mut ex_state = ExceptionRuntimeState::new();
    ex_state.set_enabled(ExceptionCode::EcSizeOverflow, true);
    assert!(ex_state.is_enabled(ExceptionCode::EcSizeOverflow));
    ex_state.set_enabled(ExceptionCode::EcSizeOverflow, false);
    assert!(!ex_state.is_enabled(ExceptionCode::EcSizeOverflow));
    core::hint::black_box(Ok(()))
}
