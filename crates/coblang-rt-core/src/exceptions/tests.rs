//! Unit tests for `exceptions`.

use super::*;

/// Verifies `-fdump` raw byte, row, section, stacktrace, and module dump formatting (`0149`/`0150`/`0152`).
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn dump_and_stacktrace_formatting_rules() {
    assert_eq!(format_dump_raw_bytes(b""), "''");
    assert_eq!(format_dump_raw_bytes(b"   "), "ALL SPACES");
    assert_eq!(format_dump_raw_bytes(b"00"), "ALL ZEROES");
    assert_eq!(format_dump_raw_bytes(&[0]), "LOW-VALUE");
    assert_eq!(format_dump_raw_bytes(&[0, 0]), "ALL LOW-VALUES");
    assert_eq!(format_dump_raw_bytes(&[0xFF]), "HIGH-VALUE");
    assert_eq!(format_dump_raw_bytes(&[0xFF, 0xFF]), "ALL HIGH-VALUES");
    assert_eq!(format_dump_raw_bytes(b"ABC"), "'ABC'");
    let long_txt =
        b"Quick brown fox jumped over the dog              Quick brown fox jumped over the dog";
    let wrapped = format_dump_raw_bytes(long_txt);
    assert!(wrapped.contains("57:'rown fox jumped over the dog'"));
    let mut with_nuls = b"Quick brown fox".to_vec();
    with_nuls.extend_from_slice(&[0, 0, 0]);
    assert!(format_dump_raw_bytes(&with_nuls).contains("trailing LOW-VALUES"));
    assert_eq!(format_dump_raw_bytes(&[0x01, 0x02]), "0x0102");

    let rows = vec![
        DumpItemRow {
            level: 1,
            name: String::from("GRP"),
            subscript: None,
            formatted_value: None,
        },
        DumpItemRow {
            level: 2,
            name: String::from("SUB2"),
            subscript: None,
            formatted_value: Some(String::from("'A'")),
        },
        DumpItemRow {
            level: 5,
            name: String::from("PTR-NULL"),
            subscript: None,
            formatted_value: Some(String::from("<NULL> address")),
        },
        DumpItemRow {
            level: 10,
            name: String::from("VERY-LONG-DATA-ITEM-NAME-EXCEEDING-FORTY-COLUMNS"),
            subscript: None,
            formatted_value: Some(String::from("<NULL> address")),
        },
        DumpItemRow {
            level: 15,
            name: String::from("VERY-LONG-DATA-ITEM-NAME-EXCEEDING-FORTY-COLUMNS-VAL"),
            subscript: Some(1),
            formatted_value: Some(String::from("'Z'")),
        },
        DumpItemRow {
            level: 1,
            name: String::from("TSP-RECORD"),
            subscript: None,
            formatted_value: Some(String::from("<ABORTED>")),
        },
    ];
    let sec_txt = format_dump_section(DumpSectionKind::Linkage, &rows);
    assert!(sec_txt.contains(" >>>> Dump of TSP-RECORD aborted! <<<< !!"));

    let frames = vec![
        DumpStackFrame {
            module_name: String::from("prog"),
            entry_name: String::from("prog"),
            entry_file: String::from("prog.cob"),
            entry_line: 91,
            last_verb: String::from("CALL"),
            locations: vec![
                (String::from("CALL-IT"), String::from("prog.cob"), 135),
                (String::new(), String::from("prog.cob"), 99),
            ],
        },
        DumpStackFrame {
            module_name: String::from("sub2"),
            entry_name: String::new(),
            entry_file: String::from("prog.cob"),
            entry_line: 238,
            last_verb: String::new(),
            locations: vec![(String::new(), String::from("cpyabrt"), 4)],
        },
    ];
    let st_txt = format_cob_stacktrace(&frames, "./prog");
    assert!(st_txt.contains("Last statement of \"sub2\" was STATEMENT at line 4 of cpyabrt"));
    assert!(st_txt.contains("\tCALL-IT at prog.cob:135"));
    assert!(st_txt.contains("Started by ./prog"));

    let report = format_module_dump_report(
        "signal SIGSEGV",
        &st_txt,
        &[RenderedModuleDump {
            program_id: String::from("sub2"),
            source_file: String::from("prog.cob"),
            compile_time: String::from("Jan 25 2002 12:00:00"),
            sections: vec![(DumpSectionKind::Linkage, rows)],
        }],
    );
    assert!(report.contains("END OF DUMP - sub2\n**********************\n\n"));
}

/// Verifies `verify_memory_canary` (`0210`) and recursive `RuntimeProfiler` (`0218`/`0219`/`0220`).
///
/// # Panics
///
/// Panics if any assertion in this test fails.
#[test]
fn memory_canary_and_recursive_profiler_semantics() {
    assert_eq!(
        verify_memory_canary("caller", "var", "caller.cob", 30, &MEMORY_CHECK_CANARY),
        None
    );
    assert_eq!(
        verify_memory_canary("caller", "var", "caller.cob", 30, &[0; 8]).as_deref(),
        Some("libcob: caller.cob:30: error: memory violation detected for 'var' after CALL\n")
    );
    assert_eq!(
        verify_memory_canary("caller", "", "caller.cob", 30, &[0; 8]).as_deref(),
        Some("libcob: caller.cob:30: error: memory violation detected after CALL\n")
    );
    assert_eq!(
        verify_memory_canary("caller", "*", "caller.cob", 30, &[0; 8]).as_deref(),
        Some("libcob: caller.cob:30: error: memory violation detected after CALL\n")
    );

    let mut prof = RuntimeProfiler::new();
    assert_eq!(prof.top_frame_kind_and_module(), None);
    let mod_f = prof.register_frame("prog", "prog", "prog.cob", 5, ProfileNodeKind::Module);
    let sec_f = prof.register_frame("prog", "INSIDE", "prog.cob", 18, ProfileNodeKind::Section);
    assert_eq!(prof.section_decl_line("prog", "INSIDE"), Some(18));
    assert_eq!(prof.section_decl_line("prog", "NONE"), None);
    let par_f = prof.register_full_frame(ProfileFrameSpec {
        module_id: "prog",
        section_name: "INSIDE",
        paragraph_name: "ITER",
        entry_name: "",
        source_file: "prog.cob",
        line: 21,
        kind: ProfileNodeKind::Paragraph,
    });
    assert!(prof.enter_frame_tick(mod_f, "prog.cob", 5).is_ok());
    assert_eq!(
        prof.top_frame_kind_and_module(),
        Some((ProfileNodeKind::Module, "prog"))
    );
    prof.record_hit(sec_f);
    assert!(prof.enter_frame_tick(par_f, "prog.cob", 21).is_ok());
    // Recursive inner activation of `par_f` should NOT double-credit `ITER` or `INSIDE`:
    assert!(prof.enter_frame_tick(par_f, "prog.cob", 21).is_ok());
    assert!(prof.pop_top_frame_tick());
    assert!(prof.pop_top_frame_tick());
    prof.leave_frame_tick(mod_f);
    let csv = prof.render_csv_formatted(None, 1);
    // Outer `par_f` entered at 1ms, inner entered at 2ms, inner popped at 3ms (skipped!), outer popped at 4ms -> 4 - 1 = 3ms:
    assert!(csv.contains("prog,INSIDE,ITER,,prog.cob:21,PARAGRAPH,3000000,0.003 s,2"));
    assert!(csv.contains("prog,INSIDE,,,prog.cob:18,SECTION,3000000,0.003 s,1"));
}
