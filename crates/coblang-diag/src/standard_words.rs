//! Per-era reserved-word, context-sensitive-word, and intrinsic-function registries.
//!
//! Covers all 10 formal COBOL standards (`COBOL-60` through `COBOL-2023`).

use std::collections::BTreeSet;

use coblang_common::StandardEra;

/// Core reserved words defined in CODASYL `COBOL-60` (April 1960).
const COBOL60_RESERVED_WORDS: &[&str] = &[
    "ABOUT",
    "ACCEPT",
    "ADD",
    "ADDRESS",
    "ADVANCING",
    "AFTER",
    "ALL",
    "ALPHABETIC",
    "ALPHANUMERIC",
    "ALTER",
    "ALTERNATE",
    "AN",
    "AND",
    "APPLY",
    "ARE",
    "AREA",
    "AREAS",
    "ASSIGN",
    "AT",
    "AUTHOR",
    "BEFORE",
    "BEGINNING",
    "BITS",
    "BLANK",
    "BLOCK",
    "BY",
    "CHARACTER",
    "CHARACTERS",
    "CHECK",
    "CLASS",
    "CLOSE",
    "COBOL",
    "COMPUTATIONAL",
    "COMPUTE",
    "CONFIGURATION",
    "CONSTANT",
    "CONTAINS",
    "CONTROL",
    "CONTROLS",
    "DATA",
    "DATE-COMPILED",
    "DATE-WRITTEN",
    "DECLARATIVES",
    "DEFINE",
    "DEPENDING",
    "DIGIT",
    "DIGITS",
    "DISPLAY",
    "DIVIDE",
    "DIVISION",
    "DOLLAR",
    "ELSE",
    "END",
    "ENDING",
    "ENTER",
    "ENVIRONMENT",
    "EQUAL",
    "EQUALS",
    "ERROR",
    "EVERY",
    "EXAMINE",
    "EXIT",
    "FD",
    "FILE",
    "FILE-CONTROL",
    "FILE-LIMIT",
    "FILE-LIMITS",
    "FILES",
    "FILLER",
    "FIRST",
    "FLOAT",
    "FOR",
    "FROM",
    "GIVING",
    "GO",
    "GREATER",
    "HIGH-VALUE",
    "HIGH-VALUES",
    "I-O",
    "I-O-CONTROL",
    "IDENTIFICATION",
    "IF",
    "IN",
    "INCLUDE",
    "INPUT",
    "INPUT-OUTPUT",
    "INSTALLATION",
    "INTO",
    "IS",
    "JUSTIFIED",
    "KEY",
    "LABEL",
    "LEADING",
    "LEFT",
    "LESS",
    "LIBRARY",
    "LINE",
    "LINES",
    "LOCATION",
    "LOCK",
    "LOW-VALUE",
    "LOW-VALUES",
    "MEMORY",
    "MODE",
    "MODULES",
    "MOVE",
    "MULTIPLE",
    "MULTIPLY",
    "NEGATIVE",
    "NEXT",
    "NO",
    "NOT",
    "NOTE",
    "NUMERIC",
    "OBJECT-COMPUTER",
    "OCCURS",
    "OF",
    "OFF",
    "OMITTED",
    "ON",
    "OPEN",
    "OPTIONAL",
    "OR",
    "OTHERWISE",
    "OUTPUT",
    "OVERFLOW",
    "PERFORM",
    "PLACES",
    "POINT",
    "POSITION",
    "POSITIVE",
    "PREPARED",
    "PROCEDURE",
    "PROCEED",
    "PROGRAM-ID",
    "PROTECT",
    "QUOTE",
    "QUOTES",
    "RANDOM",
    "READ",
    "RECORD",
    "RECORDS",
    "REDEFINES",
    "REEL",
    "REMARKS",
    "REPLACING",
    "RERUN",
    "RESERVE",
    "REVERSED",
    "REWIND",
    "RIGHT",
    "ROUNDED",
    "RUN",
    "SAME",
    "SECTION",
    "SECURITY",
    "SEEK",
    "SEGMENT-LIMIT",
    "SELECT",
    "SENTENCE",
    "SEQUENTIAL",
    "SIGN",
    "SIGNED",
    "SIZE",
    "SOURCE-COMPUTER",
    "SPACE",
    "SPACES",
    "SPECIAL-NAMES",
    "STANDARD",
    "STOP",
    "SUBTRACT",
    "SUPPRESS",
    "SWITCH",
    "SYNCHRONIZED",
    "TALLY",
    "TALLYING",
    "TAPE",
    "THAN",
    "THEN",
    "THROUGH",
    "THRU",
    "TIMES",
    "TO",
    "UNTIL",
    "UPON",
    "USAGE",
    "USE",
    "USING",
    "VALUE",
    "VALUES",
    "VARYING",
    "WHEN",
    "WITH",
    "WORDS",
    "WORKING-STORAGE",
    "WRITE",
    "ZERO",
    "ZEROES",
    "ZEROS",
];

/// Reserved words added in CODASYL `COBOL-61`.
const COBOL61_ADDED: &[&str] = &[
    "COMP",
    "CORR",
    "CORRESPONDING",
    "JUST",
    "PIC",
    "PICTURE",
    "RENAMES",
    "SYNC",
];

/// Reserved words added in CODASYL `COBOL-61 Extended` (1962: `SORT` and `REPORT WRITER`).
const COBOL61_EXT_ADDED: &[&str] = &[
    "ASCENDING",
    "CF",
    "CH",
    "CODE",
    "COLUMN",
    "CONTROL-FOOTING",
    "CONTROL-HEADING",
    "DE",
    "DESCENDING",
    "DETAIL",
    "FINAL",
    "FOOTING",
    "GENERATE",
    "GROUP",
    "HEADING",
    "INDICATE",
    "INITIATE",
    "LAST",
    "LIMIT",
    "LIMITS",
    "LINE-COUNTER",
    "NUMBER",
    "PAGE",
    "PAGE-COUNTER",
    "PF",
    "PH",
    "PLUS",
    "RD",
    "RELEASE",
    "REPORT",
    "REPORTING",
    "REPORTS",
    "RESET",
    "RETURN",
    "RF",
    "RH",
    "SD",
    "SORT",
    "SOURCE",
    "SUM",
    "TERMINATE",
    "TYPE",
];

/// Reserved words added in CODASYL `COBOL-65` (`COPY`, table handling `SEARCH` / `INDEXED BY` / `SET`, mass storage `ACTUAL KEY`).
const COBOL65_ADDED: &[&str] = &[
    "ACCESS",
    "ACTUAL",
    "COPY",
    "DOWN",
    "INDEX",
    "INDEX-DATA",
    "INDEXED",
    "INVALID",
    "PROCESSING",
    "SEARCH",
    "SET",
    "UNIT",
    "UP",
];

/// Early CODASYL words removed when ANS X3.23-1968 (`COBOL-68`) standardized `PICTURE` and dropped `CONSTANT SECTION` / `INCLUDE` / `DEFINE`.
const COBOL68_REMOVED: &[&str] = &[
    "ABOUT",
    "AN",
    "BITS",
    "CHECK",
    "CONSTANT",
    "DEFINE",
    "DIGIT",
    "DIGITS",
    "DOLLAR",
    "FLOAT",
    "INCLUDE",
    "INDEX-DATA",
    "LIBRARY",
    "LOCATION",
    "PLACES",
    "POINT",
    "PREPARED",
    "PROTECT",
    "SIGNED",
];

/// Reserved words added in ANS X3.23-1968 (`COBOL-68`: `CALL`, `LINKAGE`, Communications `CD` / `SEND` / `RECEIVE`).
const COBOL68_ADDED: &[&str] = &[
    "CALL",
    "CD",
    "COMMUNICATION",
    "COUNT",
    "CURRENCY",
    "DATE",
    "DECIMAL-POINT",
    "DESTINATION",
    "DISABLE",
    "EGI",
    "EMI",
    "ENABLE",
    "ESI",
    "INITIAL",
    "LINKAGE",
    "MESSAGE",
    "PURGE",
    "QUEUE",
    "RECEIVE",
    "SEGMENT",
    "SEND",
    "STATUS",
    "SUB-QUEUE-1",
    "SUB-QUEUE-2",
    "SUB-QUEUE-3",
    "SYMBOLIC",
    "TABLE",
    "TERMINAL",
    "TEXT",
    "TIME",
];

/// Words removed in ANS X3.23-1974 (`COBOL-74`: `NOTE`, `REMARKS`, `ACTUAL`, `SEEK`, `FILE-LIMITS`, `OTHERWISE`, `EQUALS`, `TALLY`).
const COBOL74_REMOVED: &[&str] = &[
    "ACTUAL",
    "EQUALS",
    "EXAMINE",
    "FILE-LIMIT",
    "FILE-LIMITS",
    "NOTE",
    "OTHERWISE",
    "PROCESSING",
    "REMARKS",
    "SEEK",
    "TALLY",
];

/// Reserved words added in ANS X3.23-1974 (`COBOL-74`: `INSPECT`, `STRING`, `UNSTRING`, `MERGE`, `START`, `DELETE`, `REWRITE`, `INDEXED`/`RELATIVE`/`DYNAMIC`, `DEBUGGING`).
const COBOL74_ADDED: &[&str] = &[
    "ALSO",
    "BOTTOM",
    "CANCEL",
    "CODE-SET",
    "COLLATING",
    "COMMA",
    "DAY",
    "DEBUG-CONTENTS",
    "DEBUG-ITEM",
    "DEBUG-LINE",
    "DEBUG-NAME",
    "DEBUG-SUB-1",
    "DEBUG-SUB-2",
    "DEBUG-SUB-3",
    "DEBUGGING",
    "DELETE",
    "DELIMITED",
    "DELIMITER",
    "DUPLICATES",
    "DYNAMIC",
    "END-OF-PAGE",
    "EOP",
    "EXCEPTION",
    "EXTEND",
    "INSPECT",
    "LINAGE",
    "LINAGE-COUNTER",
    "MERGE",
    "NATIVE",
    "ORGANIZATION",
    "POINTER",
    "PRINTING",
    "PROCEDURES",
    "REFERENCES",
    "RELATIVE",
    "REWRITE",
    "SEPARATE",
    "SEQUENCE",
    "START",
    "STRING",
    "TOP",
    "TRAILING",
    "UNSTRING",
];

/// Reserved words added in ANS X3.23-1985 + X3.23a-1989 (`COBOL-85`: `EVALUATE`, `INITIALIZE`, `CONTINUE`, `END-*`, `REPLACE`, `FUNCTION`, `GLOBAL`/`EXTERNAL`/`COMMON`, `BINARY`/`PACKED-DECIMAL`).
const COBOL85_ADDED: &[&str] = &[
    "ALPHABET",
    "ALPHABETIC-LOWER",
    "ALPHABETIC-UPPER",
    "ALPHANUMERIC-EDITED",
    "ANY",
    "BINARY",
    "COMMON",
    "CONTENT",
    "CONTINUE",
    "CONVERTING",
    "DAY-OF-WEEK",
    "END-ADD",
    "END-CALL",
    "END-COMPUTE",
    "END-DELETE",
    "END-DIVIDE",
    "END-EVALUATE",
    "END-IF",
    "END-MULTIPLY",
    "END-PERFORM",
    "END-READ",
    "END-RECEIVE",
    "END-RETURN",
    "END-REWRITE",
    "END-SEARCH",
    "END-START",
    "END-STRING",
    "END-SUBTRACT",
    "END-UNSTRING",
    "END-WRITE",
    "EVALUATE",
    "EXTERNAL",
    "FALSE",
    "FUNCTION",
    "GLOBAL",
    "INITIALIZE",
    "NUMERIC-EDITED",
    "ORDER",
    "OTHER",
    "PACKED-DECIMAL",
    "PADDING",
    "REFERENCE",
    "REPLACE",
    "STANDARD-1",
    "STANDARD-2",
    "TEST",
    "TRUE",
];

/// Obsolete COBOL-85 words deleted from ISO/IEC 1989:2002 (`COBOL-2002`).
const COBOL2002_REMOVED: &[&str] = &[
    "ALTER",
    "AUTHOR",
    "CD",
    "COMMUNICATION",
    "DATE-COMPILED",
    "DATE-WRITTEN",
    "DEBUG-CONTENTS",
    "DEBUG-ITEM",
    "DEBUG-LINE",
    "DEBUG-NAME",
    "DEBUG-SUB-1",
    "DEBUG-SUB-2",
    "DEBUG-SUB-3",
    "DISABLE",
    "EGI",
    "EMI",
    "ENABLE",
    "ENTER",
    "ESI",
    "INSTALLATION",
    "LABEL",
    "MEMORY",
    "MODULES",
    "MULTIPLE",
    "POSITION",
    "PROCEED",
    "PURGE",
    "QUEUE",
    "RERUN",
    "REVERSED",
    "SECURITY",
    "SEGMENT",
    "SEGMENT-LIMIT",
    "SUB-QUEUE-1",
    "SUB-QUEUE-2",
    "SUB-QUEUE-3",
    "TAPE",
    "WORDS",
];

/// Reserved words added in ISO/IEC 1989:2002 (`COBOL-2002`).
const COBOL2002_ADDED: &[&str] = &[
    "ACTIVE-CLASS",
    "ALIGNED",
    "ALLOCATE",
    "ANYCASE",
    "B-AND",
    "B-NOT",
    "B-OR",
    "B-XOR",
    "BASED",
    "BINARY-CHAR",
    "BINARY-DOUBLE",
    "BINARY-LONG",
    "BINARY-SHORT",
    "BIT",
    "BOOLEAN",
    "CLASS-ID",
    "COL",
    "COLS",
    "COLUMNS",
    "CONDITION",
    "CONSTANT",
    "CRT",
    "CURSOR",
    "DATA-POINTER",
    "DEFAULT",
    "EC",
    "END-ACCEPT",
    "END-DISPLAY",
    "EO",
    "EXCEPTION-OBJECT",
    "FACTORY",
    "FLOAT-EXTENDED",
    "FLOAT-LONG",
    "FLOAT-SHORT",
    "FORMAT",
    "FREE",
    "FUNCTION-ID",
    "GET",
    "GOBACK",
    "GROUP-USAGE",
    "INTERFACE",
    "INTERFACE-ID",
    "INVOKE",
    "LC_ALL",
    "LC_COLLATE",
    "LC_CTYPE",
    "LC_MESSAGES",
    "LC_MONETARY",
    "LC_NUMERIC",
    "LC_TIME",
    "LOCAL-STORAGE",
    "LOCALE",
    "METHOD",
    "METHOD-ID",
    "MINUS",
    "NATIONAL",
    "NATIONAL-EDITED",
    "NESTED",
    "NULL",
    "OBJECT",
    "OBJECT-REFERENCE",
    "OPTIONS",
    "OVERRIDE",
    "PRESENT",
    "PROGRAM",
    "PROGRAM-POINTER",
    "PROPERTY",
    "PROTOTYPE",
    "RAISE",
    "RAISING",
    "REPOSITORY",
    "RESUME",
    "RETURNING",
    "SCREEN",
    "SELF",
    "SHARING",
    "SOURCES",
    "SUPER",
    "SYSTEM-DEFAULT",
    "TYPEDEF",
    "UNIVERSAL",
    "UNLOCK",
    "USER-DEFAULT",
    "VAL-STATUS",
    "VALID",
    "VALIDATE",
    "VALIDATE-STATUS",
];

/// Context-sensitive words introduced in ISO/IEC 1989:2002 (`COBOL-2002`).
const COBOL2002_CONTEXT_WORDS: &[&str] = &[
    "ARITHMETIC",
    "ATTRIBUTE",
    "AUTO",
    "AUTOMATIC",
    "AWAY-FROM-ZERO",
    "BACKGROUND-COLOR",
    "BELL",
    "BLINK",
    "BYTE-LENGTH",
    "CENTER",
    "CLASSIFICATION",
    "CYCLE",
    "ENTRY-CONVENTION",
    "EOL",
    "EOS",
    "ERASE",
    "EXPANDS",
    "FLOAT-BINARY-32",
    "FLOAT-BINARY-64",
    "FLOAT-BINARY-128",
    "FLOAT-DECIMAL-16",
    "FLOAT-DECIMAL-34",
    "FOREGROUND-COLOR",
    "FOREVER",
    "FULL",
    "HIGHLIGHT",
    "IGNORING",
    "IMPLEMENTS",
    "INITIALIZED",
    "INTERMEDIATE",
    "LEAP-SECOND",
    "LENGTH",
    "LOWLIGHT",
    "MANUAL",
    "MULTIPLE",
    "NEAREST-AWAY-FROM-ZERO",
    "NEAREST-EVEN",
    "NEAREST-TOWARD-ZERO",
    "NONE",
    "NORMAL",
    "NUMBERS",
    "ONLY",
    "PARAGRAPH",
    "PREVIOUS",
    "PROHIBITED",
    "RELATION",
    "REQUIRED",
    "RETRY",
    "REVERSE-VIDEO",
    "ROUNDING",
    "SECONDS",
    "SECURE",
    "SHORT",
    "SIGNED",
    "STANDARD-BINARY",
    "STANDARD-DECIMAL",
    "STATEMENT",
    "STEP",
    "STRONG",
    "SYMBOL",
    "TOWARD-GREATER",
    "TOWARD-LESSER",
    "TRUNCATION",
    "UCS-4",
    "UNDERLINE",
    "UNSIGNED",
    "UTF-16",
    "UTF-8",
    "YYYYDDD",
    "YYYYMMDD",
];

/// Reserved words removed in ISO/IEC 1989:2014 (`COBOL-2014` Annex F).
const COBOL2014_REMOVED: &[&str] = &["SEND", "TERMINAL"];

/// Reserved words added in ISO/IEC 1989:2014 (`COBOL-2014`).
const COBOL2014_ADDED: &[&str] = &[
    "FARTHEST-FROM-ZERO",
    "FLOAT-BINARY-128",
    "FLOAT-BINARY-32",
    "FLOAT-BINARY-64",
    "FLOAT-DECIMAL-16",
    "FLOAT-DECIMAL-34",
    "FLOAT-INFINITY",
    "FLOAT-NOT-A-NUMBER",
    "FLOAT-NOT-A-NUMBER-QUIET",
    "FLOAT-NOT-A-NUMBER-SIGNALING",
    "FUNCTION-POINTER",
    "INHERITS",
    "NEAREST-TO-ZERO",
];

/// Context-sensitive words added in ISO/IEC 1989:2014 (`COBOL-2014`).
const COBOL2014_CONTEXT_ADDED: &[&str] = &[
    "CAPACITY",
    "HIGH-ORDER-LEFT",
    "HIGH-ORDER-RIGHT",
    "PREFIXED",
    "SPECIFIED",
];

/// Reserved words added in ISO/IEC 1989:2023 (`COBOL-2023`).
const COBOL2023_ADDED: &[&str] = &[
    "ASYNC-HANDLE",
    "COMMIT",
    "CONTINUE",
    "DELETE",
    "END-JSON",
    "END-SEND",
    "END-WAIT",
    "END-XML",
    "JSON",
    "MCS-STATUS",
    "MESSAGE-TAG",
    "ROLLBACK",
    "SEND",
    "UTF-8",
    "WAIT",
    "XML",
    "XOR",
];

/// Context-sensitive words added in ISO/IEC 1989:2023 (`COBOL-2023`).
const COBOL2023_CONTEXT_ADDED: &[&str] = &[
    "ASYNC",
    "CONVERSATION",
    "COUNT",
    "DETACH",
    "FINALLY",
    "TRANSACTION",
];

/// Extended vendor / `GnuCOBOL` / `gcobol` default reserved words beyond `COBOL-2023`.
const VENDOR_EXTRA_RESERVED_WORDS: &[&str] = &[
    "ALTER",
    "CD",
    "COMMUNICATION",
    "COMP-1",
    "COMP-2",
    "COMP-3",
    "COMP-4",
    "COMP-5",
    "COMPUTATIONAL-1",
    "COMPUTATIONAL-2",
    "COMPUTATIONAL-3",
    "COMPUTATIONAL-4",
    "COMPUTATIONAL-5",
    "DESTROY",
    "DISABLE",
    "ENABLE",
    "END-INQUIRE",
    "END-INVOKE",
    "END-MODIFY",
    "ENTRY",
    "EXAMINE",
    "EXHIBIT",
    "HANDLE",
    "ID",
    "INQUIRE",
    "MODIFY",
    "NULLS",
    "PURGE",
    "READY",
    "TERMINAL",
    "THREAD",
    "TRACE",
    "TRANSFORM",
];

/// Inserts every word in `words` into `set`.
///
/// # Arguments
///
/// * `set` - Destination uppercase word set.
/// * `words` - Static slice of uppercase words to insert.
fn extend_set(set: &mut BTreeSet<String>, words: &[&str]) {
    for &w in words {
        let _ignored = set.insert(String::from(w));
    }
}

/// Removes every word in `words` from `set`.
///
/// # Arguments
///
/// * `set` - Mutable uppercase word set.
/// * `words` - Static slice of uppercase words to remove.
fn remove_set(set: &mut BTreeSet<String>, words: &[&str]) {
    for &w in words {
        let _ignored = set.remove(w);
    }
}

/// Returns the specification-derived `(reserved_words, context_sensitive_words)` sets for `era`.
///
/// # Arguments
///
/// * `era` - Target formal standard era (`Cobol60`..=`Cobol2023`).
#[must_use]
pub fn standard_word_tables_for_era(era: StandardEra) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut reserved = BTreeSet::new();
    let mut context = BTreeSet::new();
    extend_set(&mut reserved, COBOL60_RESERVED_WORDS);
    if era >= StandardEra::Cobol61 {
        extend_set(&mut reserved, COBOL61_ADDED);
    }
    if era >= StandardEra::Cobol61Extended {
        extend_set(&mut reserved, COBOL61_EXT_ADDED);
    }
    if era >= StandardEra::Cobol65 {
        extend_set(&mut reserved, COBOL65_ADDED);
    }
    if era >= StandardEra::Cobol68 {
        remove_set(&mut reserved, COBOL68_REMOVED);
        extend_set(&mut reserved, COBOL68_ADDED);
    }
    if era >= StandardEra::Cobol74 {
        remove_set(&mut reserved, COBOL74_REMOVED);
        extend_set(&mut reserved, COBOL74_ADDED);
    }
    if era >= StandardEra::Cobol85 {
        extend_set(&mut reserved, COBOL85_ADDED);
    }
    if era >= StandardEra::Cobol2002 {
        remove_set(&mut reserved, COBOL2002_REMOVED);
        extend_set(&mut reserved, COBOL2002_ADDED);
        extend_set(&mut context, COBOL2002_CONTEXT_WORDS);
    }
    if era >= StandardEra::Cobol2014 {
        remove_set(&mut reserved, COBOL2014_REMOVED);
        extend_set(&mut reserved, COBOL2014_ADDED);
        remove_set(&mut context, COBOL2014_ADDED);
        extend_set(&mut context, COBOL2014_CONTEXT_ADDED);
    }
    if era >= StandardEra::Cobol2023 {
        extend_set(&mut reserved, COBOL2023_ADDED);
        let _ignored = context.remove("UTF-8");
        extend_set(&mut context, COBOL2023_CONTEXT_ADDED);
    }
    (reserved, context)
}

/// Returns the default vendor-superset `(reserved_words, context_sensitive_words)` pair for `Dialect::Default` / `Dialect::Gnu` / `gcobol`.
#[must_use]
pub fn default_vendor_word_tables() -> (BTreeSet<String>, BTreeSet<String>) {
    let (mut reserved, mut context) = standard_word_tables_for_era(StandardEra::Cobol2023);
    extend_set(&mut reserved, VENDOR_EXTRA_RESERVED_WORDS);
    for &w in VENDOR_EXTRA_RESERVED_WORDS {
        let _ignored = context.remove(w);
    }
    (reserved, context)
}

/// Returns `(reserved_words, context_sensitive_words)` for COBOL-85-derived vendor dialects (`Ibm`, `MicroFocus`, `Bs2000`, `XOpen`).
#[must_use]
pub fn cobol85_vendor_word_tables() -> (BTreeSet<String>, BTreeSet<String>) {
    let (mut reserved, context) = standard_word_tables_for_era(StandardEra::Cobol85);
    extend_set(
        &mut reserved,
        &[
            "COMP-1",
            "COMP-2",
            "COMP-3",
            "COMP-4",
            "COMP-5",
            "COMPUTATIONAL-1",
            "COMPUTATIONAL-2",
            "COMPUTATIONAL-3",
            "COMPUTATIONAL-4",
            "COMPUTATIONAL-5",
            "ENTRY",
            "EXAMINE",
            "EXHIBIT",
            "GOBACK",
            "ID",
            "NULL",
            "NULLS",
            "POINTER",
            "PROCEDURE-POINTER",
            "READY",
            "RETURNING",
            "SCREEN",
            "TRACE",
            "TRANSFORM",
        ],
    );
    (reserved, context)
}

/// Returns `(reserved_words, context_sensitive_words)` for ACUCOBOL-GT (`Dialect::Acu`).
#[must_use]
pub fn acu_vendor_word_tables() -> (BTreeSet<String>, BTreeSet<String>) {
    let (mut reserved, context) = cobol85_vendor_word_tables();
    let _ignored = reserved.remove("REFERENCES");
    extend_set(
        &mut reserved,
        &[
            "DESTROY",
            "END-INQUIRE",
            "END-MODIFY",
            "HANDLE",
            "INQUIRE",
            "MODIFY",
            "THREAD",
        ],
    );
    (reserved, context)
}

/// Resolves a `.conf` `reserved-words: <profile>` value into `(reserved_words, context_sensitive_words)`.
///
/// # Arguments
///
/// * `lower_val` - Lowercased unquoted `.conf` value (e.g. `"cobol85"`, `"cobol2023"`, `"default"`).
#[must_use]
pub fn word_tables_for_conf_profile(
    lower_val: &str,
) -> Option<(BTreeSet<String>, BTreeSet<String>)> {
    match lower_val {
        "cobol60" => Some(standard_word_tables_for_era(StandardEra::Cobol60)),
        "cobol61" => Some(standard_word_tables_for_era(StandardEra::Cobol61)),
        "cobol61ext" => Some(standard_word_tables_for_era(StandardEra::Cobol61Extended)),
        "cobol65" => Some(standard_word_tables_for_era(StandardEra::Cobol65)),
        "cobol68" => Some(standard_word_tables_for_era(StandardEra::Cobol68)),
        "cobol74" => Some(standard_word_tables_for_era(StandardEra::Cobol74)),
        "cobol85" => Some(standard_word_tables_for_era(StandardEra::Cobol85)),
        "cobol2002" => Some(standard_word_tables_for_era(StandardEra::Cobol2002)),
        "cobol2014" | "strict" => Some(standard_word_tables_for_era(StandardEra::Cobol2014)),
        "cobol2023" | "cobol" => Some(standard_word_tables_for_era(StandardEra::Cobol2023)),
        "default" | "gnu" => Some(default_vendor_word_tables()),
        "acu" => Some(acu_vendor_word_tables()),
        "ibm" | "mf" | "bs2000" | "rm" | "mvs" | "xopen" | "gcos" | "realia" => {
            Some(cobol85_vendor_word_tables())
        }
        "no" | "off" => Some((BTreeSet::new(), BTreeSet::new())),
        _ => None,
    }
}

/// Returns `true` when `word_upper` is reserved or context-sensitive in at least one standard or vendor dialect.
///
/// # Arguments
///
/// * `word_upper` - Canonical uppercase identifier token.
#[must_use]
pub fn is_word_in_any_standard_or_vendor_table(word_upper: &str) -> bool {
    COBOL60_RESERVED_WORDS.contains(&word_upper)
        || COBOL61_ADDED.contains(&word_upper)
        || COBOL61_EXT_ADDED.contains(&word_upper)
        || COBOL65_ADDED.contains(&word_upper)
        || COBOL68_ADDED.contains(&word_upper)
        || COBOL74_ADDED.contains(&word_upper)
        || COBOL85_ADDED.contains(&word_upper)
        || COBOL2002_ADDED.contains(&word_upper)
        || COBOL2002_CONTEXT_WORDS.contains(&word_upper)
        || COBOL2014_ADDED.contains(&word_upper)
        || COBOL2014_CONTEXT_ADDED.contains(&word_upper)
        || COBOL2023_ADDED.contains(&word_upper)
        || COBOL2023_CONTEXT_ADDED.contains(&word_upper)
        || VENDOR_EXTRA_RESERVED_WORDS.contains(&word_upper)
}

/// Returns the formal [`StandardEra`] in which canonical uppercase `intrinsic_name` was standardized,
/// or `None` for non-standard vendor extensions (`UUID4`, `U*`, `SUBSTITUTE-CASE`, `MODULE-ID`, `MAXX`, `MINN`, etc.).
///
/// # Arguments
///
/// * `intrinsic_name` - Canonical uppercase intrinsic function name (e.g. `"ACOS"`, `"ABS"`, `"TRIM"`, `"SUBSTITUTE"`).
#[must_use]
pub fn intrinsic_standard_era(intrinsic_name: &str) -> Option<StandardEra> {
    match intrinsic_name {
        // 42 ANSI X3.23a-1989 (COBOL-85 Intrinsic Function Amendment) intrinsics:
        "ACOS" | "ANNUITY" | "ASIN" | "ATAN" | "CHAR" | "COS" | "CURRENT-DATE"
        | "DATE-OF-INTEGER" | "DAY-OF-INTEGER" | "FACTORIAL" | "INTEGER" | "INTEGER-OF-DATE"
        | "INTEGER-OF-DAY" | "INTEGER-PART" | "LENGTH" | "LOG" | "LOG10" | "LOWER-CASE" | "MAX"
        | "MEAN" | "MEDIAN" | "MIDRANGE" | "MIN" | "MOD" | "NUMVAL" | "NUMVAL-C" | "ORD"
        | "ORD-MAX" | "ORD-MIN" | "PRESENT-VALUE" | "RANDOM" | "RANGE" | "REM" | "REVERSE"
        | "SIN" | "SQRT" | "STANDARD-DEVIATION" | "SUM" | "TAN" | "UPPER-CASE" | "VARIANCE"
        | "WHEN-COMPILED" => Some(StandardEra::Cobol85),
        other => modern_intrinsic_standard_era(other),
    }
}

/// Resolves ISO `COBOL-2002`, `COBOL-2014`, and `COBOL-2023` intrinsic function introduction eras.
///
/// # Arguments
///
/// * `intrinsic_name` - Canonical uppercase intrinsic function name.
#[must_use]
fn modern_intrinsic_standard_era(intrinsic_name: &str) -> Option<StandardEra> {
    match intrinsic_name {
        // 37 ISO/IEC 1989:2002 intrinsics:
        "ABS"
        | "BOOLEAN-OF-INTEGER"
        | "BYTE-LENGTH"
        | "CHAR-NATIONAL"
        | "DATE-TO-YYYYMMDD"
        | "DAY-TO-YYYYDDD"
        | "DISPLAY-OF"
        | "E"
        | "EXCEPTION-FILE"
        | "EXCEPTION-FILE-N"
        | "EXCEPTION-LOCATION"
        | "EXCEPTION-LOCATION-N"
        | "EXCEPTION-STATEMENT"
        | "EXCEPTION-STATUS"
        | "EXP"
        | "EXP10"
        | "FRACTION-PART"
        | "HIGHEST-ALGEBRAIC"
        | "INTEGER-OF-BOOLEAN"
        | "LOCALE-COMPARE"
        | "LOCALE-DATE"
        | "LOCALE-TIME"
        | "LOCALE-TIME-FROM-SECONDS"
        | "LOWEST-ALGEBRAIC"
        | "NATIONAL-OF"
        | "NUMVAL-F"
        | "PI"
        | "SECONDS-PAST-MIDNIGHT"
        | "SIGN"
        | "STANDARD-COMPARE"
        | "STORED-CHAR-LENGTH"
        | "TEST-DATE-YYYYMMDD"
        | "TEST-DAY-YYYYDDD"
        | "TEST-NUMVAL"
        | "TEST-NUMVAL-C"
        | "TEST-NUMVAL-F"
        | "YEAR-TO-YYYY" => Some(StandardEra::Cobol2002),

        // 11 ISO/IEC 1989:2014 intrinsics:
        "COMBINED-DATETIME"
        | "CONCATENATE"
        | "CURRENCY-SYMBOL"
        | "FORMATTED-CURRENT-DATE"
        | "FORMATTED-DATE"
        | "FORMATTED-DATETIME"
        | "FORMATTED-TIME"
        | "INTEGER-OF-FORMATTED-DATE"
        | "SECONDS-FROM-FORMATTED-TIME"
        | "TEST-FORMATTED-DATETIME"
        | "TRIM" => Some(StandardEra::Cobol2014),

        // 12 ISO/IEC 1989:2023 intrinsics:
        "BASECONVERT" | "BIT-OF" | "BIT-TO-CHAR" | "CONCAT" | "CONTENT-OF" | "CONVERT"
        | "FIND-STRING" | "HEX-OF" | "HEX-TO-CHAR" | "MODULE-NAME" | "SMALLEST-ALGEBRAIC"
        | "SUBSTITUTE" => Some(StandardEra::Cobol2023),

        _ => None,
    }
}
