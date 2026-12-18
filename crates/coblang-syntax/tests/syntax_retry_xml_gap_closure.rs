//! Targeted 100.00% function, line, and branch coverage suite for `coblang-syntax`
//! (`FIND-STRING START AFTER`, `SPECIAL-NAMES XML-SCHEMA` / `X"..."` atoms, and file I/O `RETRY` / lock clauses).

#![forbid(unsafe_code)]
#![deny(clippy::indexing_slicing)]

use std::path::Path;

use coblang_common::{Dialect, Result, SourceFormat};
use coblang_diag::{DiagnosticSink, DialectConfig, SourceMap, SymbolInterner, WarningPolicy};
use coblang_pp::{
    DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
};
use coblang_syntax::parse_preprocessed_unit;

/// Preprocesses, lexes, and parses `src` under `fmt` and `dialect`.
///
/// # Arguments
///
/// * `src` - Synthetic COBOL source code.
/// * `fmt` - Source reference format.
/// * `dialect` - Active [`DialectConfig`].
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
fn parse_cobol(src: &str, fmt: SourceFormat, dialect: &DialectConfig) -> Result<DiagnosticSink> {
    let mem = InMemoryCopybookResolver::new();
    let pp_cfg = PreprocessConfig {
        initial_format: fmt,
        dialect_config: dialect,
        debug_policy: DebugLinePolicy::StripDebugLines,
        initial_defines: &[],
        copybook_resolver: &mem,
    };
    let mut sm = SourceMap::new();
    let mut pol = WarningPolicy::new();
    pol.apply_cli_flag("-Wall")?;
    let mut sink = DiagnosticSink::new(pol, 512);
    let unit = preprocess_source_file(
        "syntax_retry_xml_gap.cob",
        Path::new("."),
        src,
        &pp_cfg,
        &mut sm,
        &mut sink,
    )?;
    let mut interner = SymbolInterner::new();
    let _ignored = parse_preprocessed_unit(&unit, dialect, &mut interner, &mut sink)?;
    Ok(sink)
}

/// Covers `FIND-STRING(... START AFTER ...)`, `SPECIAL-NAMES. XML-SCHEMA` arms, and `X"..."` alphabet atoms.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn cover_find_string_xml_schema_and_hex_special_names_atom() -> Result<()> {
    let dialect = DialectConfig::for_dialect(Dialect::Gnu);
    let _ignored = parse_cobol(
        "IDENTIFICATION DIVISION.\n\
         PROGRAM-ID. SYN-XML1.\n\
         ENVIRONMENT DIVISION.\n\
         CONFIGURATION SECTION.\n\
         SPECIAL-NAMES.\n\
             ALPHABET MY-HEX IS X\"41\" ALSO X\"42\"\n\
             XML-SCHEMA SCH1 IS \"schema.xsd\".\n\
         DATA DIVISION.\n\
         WORKING-STORAGE SECTION.\n\
         01 WS-N PIC 9(4).\n\
         PROCEDURE DIVISION.\n\
             MOVE FUNCTION FIND-STRING(\"ABCABC\" \"A\" START AFTER 2) TO WS-N.\n\
             STOP RUN.\n",
        SourceFormat::Free,
        &dialect,
    )?;

    let _ignored = parse_cobol(
        "IDENTIFICATION DIVISION.\n\
         PROGRAM-ID. SYN-XML2.\n\
         ENVIRONMENT DIVISION.\n\
         CONFIGURATION SECTION.\n\
         SPECIAL-NAMES.\n\
             XML-SCHEMA ONLY-MNEMONIC.\n\
         PROCEDURE DIVISION.\n\
             STOP RUN.\n",
        SourceFormat::Free,
        &dialect,
    )?;

    let _ignored = parse_cobol(
        "IDENTIFICATION DIVISION.\n\
         PROGRAM-ID. SYN-XML3.\n\
         ENVIRONMENT DIVISION.\n\
         CONFIGURATION SECTION.\n\
         SPECIAL-NAMES.\n\
             XML-SCHEMA.\n\
         PROCEDURE DIVISION.\n\
             STOP RUN.\n",
        SourceFormat::Free,
        &dialect,
    )?;

    Ok(())
}

/// Covers `DELETE`, `OPEN`, `REWRITE`, and `WRITE` `RETRY` and lock-modifier branches in `stmt.rs`.
///
/// # Errors
///
/// Propagates preprocessing or parser resource errors.
#[test]
fn cover_file_io_retry_and_lock_modifier_branches() -> Result<()> {
    let dialect = DialectConfig::for_dialect(Dialect::Gnu);
    let _ignored = parse_cobol(
        "IDENTIFICATION DIVISION.\n\
         PROGRAM-ID. SYN-RETRY.\n\
         ENVIRONMENT DIVISION.\n\
         INPUT-OUTPUT SECTION.\n\
         FILE-CONTROL.\n\
             SELECT F1 ASSIGN TO \"f1.dat\".\n\
         DATA DIVISION.\n\
         FILE SECTION.\n\
         FD F1.\n\
         01 REC1 PIC X(10).\n\
         PROCEDURE DIVISION.\n\
             OPEN RETRY FOREVER INPUT F1.\n\
             OPEN RETRY FOREVER INPUT F1 RETRY FOR 3 SECONDS.\n\
             OPEN INPUT F1 RETRY 2 TIMES.\n\
             DELETE F1 RECORD RETRY FOREVER WITH NO LOCK END-DELETE.\n\
             DELETE F1 BOGUS-MOD END-DELETE.\n\
             REWRITE REC1 RETRY FOREVER WITH KEPT LOCK END-REWRITE.\n\
             REWRITE REC1 RETRY FOR 5 SECONDS NO LOCK LOCK BOGUS-MOD END-REWRITE.\n\
             WRITE REC1 RETRY FOREVER WITH NO LOCK END-WRITE.\n\
             STOP RUN.\n",
        SourceFormat::Free,
        &dialect,
    )?;
    Ok(())
}
