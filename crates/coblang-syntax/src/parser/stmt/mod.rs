//! `PROCEDURE DIVISION`, `DECLARATIVES`, section/paragraph, and 47-verb statement parser.

#![deny(clippy::indexing_slicing)]

/// Submodule `console_markup_oo_verbs` of `stmt`.
mod console_markup_oo_verbs;
/// Submodule `console_markup_oo_verbs_part2` of `stmt`.
mod console_markup_oo_verbs_part2;
/// Submodule `data_and_arith_verbs` of `stmt`.
mod data_and_arith_verbs;
/// Submodule `file_and_report_verbs` of `stmt`.
mod file_and_report_verbs;
/// Submodule `flow_verbs` of `stmt`.
mod flow_verbs;
/// Submodule `proc_structure` of `stmt`.
mod proc_structure;
/// Submodule `string_and_table_verbs` of `stmt`.
mod string_and_table_verbs;

/// Checks if `w` is a COBOL statement verb starter.
///
/// # Arguments
///
/// * `w` - Optional uppercase word.
#[must_use]
pub(crate) fn is_verb_starter(w: Option<&str>) -> bool {
    matches!(
        w,
        Some(
            "ACCEPT"
                | "ADD"
                | "ALLOCATE"
                | "ALTER"
                | "CALL"
                | "CANCEL"
                | "CLOSE"
                | "COMMIT"
                | "COMPUTE"
                | "CONTINUE"
                | "DELETE"
                | "DESTROY"
                | "DISABLE"
                | "DISPLAY"
                | "DIVIDE"
                | "ENABLE"
                | "ENTRY"
                | "EVALUATE"
                | "EXAMINE"
                | "EXHIBIT"
                | "EXIT"
                | "FREE"
                | "GENERATE"
                | "GO"
                | "GOBACK"
                | "IF"
                | "INITIALIZE"
                | "INITIATE"
                | "INQUIRE"
                | "INSPECT"
                | "INVOKE"
                | "JSON"
                | "MERGE"
                | "MODIFY"
                | "MOVE"
                | "MULTIPLY"
                | "NEXT"
                | "OPEN"
                | "PERFORM"
                | "PURGE"
                | "RAISE"
                | "READ"
                | "RECEIVE"
                | "RELEASE"
                | "RESUME"
                | "RETURN"
                | "REWRITE"
                | "ROLLBACK"
                | "SEARCH"
                | "SEND"
                | "SET"
                | "SORT"
                | "START"
                | "STOP"
                | "STRING"
                | "SUBTRACT"
                | "SUPPRESS"
                | "TERMINATE"
                | "TRANSFORM"
                | "UNLOCK"
                | "UNSTRING"
                | "VALIDATE"
                | "WAIT"
                | "WRITE"
                | "XML"
        )
    )
}

/// Checks if `w` is an explicit `END-*` scope terminator or mid-construct branch delimiter (`ELSE`, `WHEN`).
///
/// # Arguments
///
/// * `w` - Uppercase word.
#[must_use]
pub(crate) fn is_block_terminator_word(w: &str) -> bool {
    matches!(
        w,
        "ELSE"
            | "WHEN"
            | "END-ACCEPT"
            | "END-ADD"
            | "END-CALL"
            | "END-COMPUTE"
            | "END-DELETE"
            | "END-DISPLAY"
            | "END-DIVIDE"
            | "END-EVALUATE"
            | "END-IF"
            | "END-INQUIRE"
            | "END-INVOKE"
            | "END-JSON"
            | "END-MODIFY"
            | "END-MULTIPLY"
            | "END-PERFORM"
            | "END-READ"
            | "END-RECEIVE"
            | "END-RETURN"
            | "END-REWRITE"
            | "END-SEARCH"
            | "END-SEND"
            | "END-START"
            | "END-WAIT"
            | "END-STRING"
            | "END-SUBTRACT"
            | "END-UNSTRING"
            | "END-WRITE"
            | "END-XML"
    )
}

/// Scope of a `SECTION` header when checking segmentation priorities.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SectionScope {
    /// Inside `DECLARATIVES. ... END DECLARATIVES.`.
    Declaratives,
    /// Main `PROCEDURE DIVISION` section body.
    MainBody,
}

/// Whether a section segment priority token carried an explicit `+` / `-` sign.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SegmentSignPresence {
    /// Unsigned integer literal (`00`..`99`).
    Unsigned,
    /// Leading `+` or `-` sign present.
    Signed,
}

/// Relative arrival order of `NOT [ON|AT] ...` vs `[ON|AT] ...` handlers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NotHandlerOrder {
    /// Neither handler seen yet.
    NoneYet,
    /// `NOT` handler arrived before positive handler.
    NotSeenFirst,
    /// Positive handler has been seen.
    OnSeen,
}
