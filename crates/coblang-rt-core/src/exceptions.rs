//! ISO/IEC 1989:2023 `EC-*` exception hierarchy, `>>TURN` mask state, declarative guard,
//! `RESUME` continuation target, and NIST CCVS-85 `DEBUG-ITEM` special-register state (`Milestone M13`).

use coblang_common::{CoblangError, Result};
use coblang_decimal::SizeErrorStatus;

/// Total number of canonical ISO/IEC 1989:2023 `EC-*` selectors and leaf conditions in [`EXCEPTION_CATALOG`].
pub const EXCEPTION_CATALOG_LEN: usize = 156;

/// Fixed 56-byte header prefix of the NIST CCVS-85 `DEBUG-ITEM` special register preceding `DEBUG-CONTENTS`.
pub const DEBUG_ITEM_HEADER_LEN: usize = 56;

/// Hierarchical depth of an [`ExceptionCode`] in the ISO 2023 `EC-*` tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExceptionLevel {
    /// Root `EC-ALL` wildcard matching every exception condition.
    All,
    /// Level-2 category node (e.g. `EC-SIZE`, `EC-BOUND`, `EC-I-O`).
    Category,
    /// Level-3 leaf condition (e.g. `EC-SIZE-ZERO-DIVIDE`, `EC-BOUND-SUBSCRIPT`).
    Leaf,
}

/// Default ISO/IEC 1989:2023 unhandled-exception termination classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExceptionSeverity {
    /// Non-leaf selector (`EC-ALL` or `EC-<CATEGORY>`) used in `>>TURN` and `USE AFTER EXCEPTION`.
    Selector,
    /// Fatal exception condition (terminates run unit abnormally if enabled and unhandled).
    Fatal,
    /// Non-fatal exception condition (continues at next statement when unhandled).
    NonFatal,
}

/// Cause disambiguator when mapping [`SizeErrorStatus::Overflowed`] to an ISO `EC-SIZE-*` code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SizeOverflowCause {
    /// High-order target capacity or 256-bit intermediate overflow (`EC-SIZE-OVERFLOW`).
    HighOrderOverflow,
    /// Non-zero fractional digit discarded under `ROUNDED MODE IS PROHIBITED` (`EC-SIZE-TRUNCATION`).
    ProhibitedTruncation,
}

/// ISO/IEC 1989:2023 `EC-*` exception category grouping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExceptionCategory {
    /// Root `EC-ALL` wildcard.
    All,
    /// `EC-ARGUMENT-*` intrinsic/UDF argument violations.
    Argument,
    /// `EC-ASYNC-*` ISO/IEC 1989:2023 asynchronous execution conditions.
    Async,
    /// `EC-BOUND-*` subscript, `ODO`, `RefMod`, pointer, and table-limit bounds violations.
    Bound,
    /// `EC-CONTINUE-*` `CONTINUE AFTER` negative-duration violations.
    Continue,
    /// `EC-DATA-*` incompatible data, NaN/infinity, conversion, and null-pointer dereferences.
    Data,
    /// `EC-FLOW-*` control-flow, `COMMIT`/`ROLLBACK`, `GLOBAL EXIT`/`GOBACK`, `SEARCH`, and `USE` violations.
    Flow,
    /// `EC-FUNCTION-*` user-defined and intrinsic function call/pointer violations.
    Function,
    /// `EC-I-O-*` file status and `AT END` / `INVALID KEY` / `EOP` conditions.
    Io,
    /// `EC-IMP-*` implementor-defined exception conditions.
    Imp,
    /// `EC-LOCALE-*` locale loading and formatting conditions.
    Locale,
    /// `EC-MCS-*` ISO/IEC 1989:2023 Message Control System conditions.
    Mcs,
    /// `EC-OO-*` object-oriented conformance, null-reference, and method lookup conditions.
    Oo,
    /// `EC-ORDER-*` ordering/collation support conditions.
    Order,
    /// `EC-OVERFLOW-*` `STRING` and `UNSTRING` overflow conditions.
    Overflow,
    /// `EC-PROGRAM-*` `CALL`/`CANCEL`, recursion, and argument mismatch conditions.
    Program,
    /// `EC-RAISING-*` undeclared propagated exception conditions.
    Raising,
    /// `EC-RANGE-*` `INDEX`, `INSPECT`, `PERFORM VARYING`, and `SEARCH` range conditions.
    Range,
    /// `EC-REPORT-*` Report Writer lifecycle and page-layout conditions.
    Report,
    /// `EC-SCREEN-*` `SCREEN SECTION` coordinate and field-overlap conditions.
    Screen,
    /// `EC-SIZE-*` fixed-point overflow, zero-divide, truncation, and exponentiation conditions.
    Size,
    /// `EC-SORT-MERGE-*` active sort/merge session and `RELEASE`/`RETURN`/sequence conditions.
    SortMerge,
    /// `EC-STORAGE-*` `ALLOCATE`/`FREE` heap availability and ownership conditions.
    Storage,
    /// `EC-USER-*` user-defined `RAISE` exception conditions.
    User,
    /// `EC-VALIDATE-*` `VALIDATE` verb format/content/relation conditions.
    Validate,
}

/// Strongly-typed ISO/IEC 1989:2023 `EC-*` exception condition identifier (`0..=155`).
#[repr(u16)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ExceptionCode {
    /// `EC-ALL` root wildcard.
    EcAll = 0,
    /// `EC-ARGUMENT` category.
    EcArgument = 1,
    /// `EC-ARGUMENT-FUNCTION` invalid intrinsic/UDF argument domain.
    EcArgumentFunction = 2,
    /// `EC-ARGUMENT-IMP` implementor argument condition.
    EcArgumentImp = 3,
    /// `EC-BOUND` category.
    EcBound = 4,
    /// `EC-BOUND-IMP` implementor bound condition.
    EcBoundImp = 5,
    /// `EC-BOUND-ODO` `OCCURS DEPENDING ON` object out of `min..=max`.
    EcBoundOdo = 6,
    /// `EC-BOUND-OVERFLOW` dynamic capacity overflow.
    EcBoundOverflow = 7,
    /// `EC-BOUND-PTR` pointer arithmetic out of allocated block bounds.
    EcBoundPtr = 8,
    /// `EC-BOUND-REF-MOD` reference modification offset/length out of bounds.
    EcBoundRefMod = 9,
    /// `EC-BOUND-SET` invalid `SET` index/pointer bound.
    EcBoundSet = 10,
    /// `EC-BOUND-SUBSCRIPT` table subscript out of `1..=current_occurs`.
    EcBoundSubscript = 11,
    /// `EC-BOUND-TABLE-LIMIT` dynamic table capacity exceeded.
    EcBoundTableLimit = 12,
    /// `EC-DATA` category.
    EcData = 13,
    /// `EC-DATA-CONVERSION` character set transcoding failure.
    EcDataConversion = 14,
    /// `EC-DATA-IMP` implementor data condition.
    EcDataImp = 15,
    /// `EC-DATA-INCOMPATIBLE` non-numeric data in numeric operation.
    EcDataIncompatible = 16,
    /// `EC-DATA-INFINITY` positive infinity operand/result.
    EcDataInfinity = 17,
    /// `EC-DATA-NEGATIVE-INFINITY` negative infinity operand/result.
    EcDataNegativeInfinity = 18,
    /// `EC-DATA-NOT-A-NUMBER` IEEE `NaN` operand/result.
    EcDataNotANumber = 19,
    /// `EC-DATA-PTR-NULL` dereference of `BASED`/`LINKAGE` item with `NULL` base address.
    EcDataPtrNull = 20,
    /// `EC-FLOW` category.
    EcFlow = 21,
    /// `EC-FLOW-GLOBAL-EXIT` invalid `EXIT` across global scope.
    EcFlowGlobalExit = 22,
    /// `EC-FLOW-GLOBAL-GOBACK` invalid `GOBACK` across global scope.
    EcFlowGlobalGoback = 23,
    /// `EC-FLOW-IMP` implementor control-flow condition.
    EcFlowImp = 24,
    /// `EC-FLOW-RELEASE` `RELEASE` executed outside `SORT` input procedure.
    EcFlowRelease = 25,
    /// `EC-FLOW-REPORT` report control-flow violation.
    EcFlowReport = 26,
    /// `EC-FLOW-RETURN` `RETURN` executed outside `SORT`/`MERGE` output procedure.
    EcFlowReturn = 27,
    /// `EC-FLOW-SEARCH` `SEARCH` control-flow violation.
    EcFlowSearch = 28,
    /// `EC-FLOW-USE` recursive `USE` declarative re-entrancy violation.
    EcFlowUse = 29,
    /// `EC-FUNCTION` category.
    EcFunction = 30,
    /// `EC-FUNCTION-ARG-OMITTED` required function argument omitted.
    EcFunctionArgOmitted = 31,
    /// `EC-FUNCTION-IMP` implementor function condition.
    EcFunctionImp = 32,
    /// `EC-FUNCTION-NOT-FOUND` dynamically resolved function not found.
    EcFunctionNotFound = 33,
    /// `EC-FUNCTION-PTR-INVALID` invalid `FUNCTION-POINTER` target.
    EcFunctionPtrInvalid = 34,
    /// `EC-FUNCTION-PTR-NULL` `NULL` `FUNCTION-POINTER` invocation.
    EcFunctionPtrNull = 35,
    /// `EC-I-O` category.
    EcIo = 36,
    /// `EC-I-O-AT-END` sequential `AT END` status `1x`.
    EcIoAtEnd = 37,
    /// `EC-I-O-EOP` end-of-page condition.
    EcIoEop = 38,
    /// `EC-I-O-EOP-OVERFLOW` page overflow condition.
    EcIoEopOverflow = 39,
    /// `EC-I-O-FILE-SHARING` record/file lock contention (`6x` / `5x`).
    EcIoFileSharing = 40,
    /// `EC-I-O-IMP` implementor I/O status `9x`.
    EcIoImp = 41,
    /// `EC-I-O-INVALID-KEY` indexed/relative key error status `2x`.
    EcIoInvalidKey = 42,
    /// `EC-I-O-LINAGE` invalid `LINAGE` parameter value.
    EcIoLinage = 43,
    /// `EC-I-O-LOGIC-ERROR` open/close/read/write protocol error status `4x`.
    EcIoLogicError = 44,
    /// `EC-I-O-PERMANENT-ERROR` physical/OS permanent I/O error status `3x`.
    EcIoPermanentError = 45,
    /// `EC-I-O-RECORD-CONTENT` invalid record content.
    EcIoRecordContent = 46,
    /// `EC-I-O-RECORD-OPERATION` invalid record operation.
    EcIoRecordOperation = 47,
    /// `EC-I-O-WARNING` non-fatal I/O completion warning status `0x` (`!= 00`).
    EcIoWarning = 48,
    /// `EC-IMP` category.
    EcImp = 49,
    /// `EC-IMP-ACCEPT` implementor `ACCEPT` failure.
    EcImpAccept = 50,
    /// `EC-IMP-DISPLAY` implementor `DISPLAY` failure.
    EcImpDisplay = 51,
    /// `EC-LOCALE` category.
    EcLocale = 52,
    /// `EC-LOCALE-IMP` implementor locale condition.
    EcLocaleImp = 53,
    /// `EC-LOCALE-INCOMPATIBLE` incompatible locale category.
    EcLocaleIncompatible = 54,
    /// `EC-LOCALE-INVALID` malformed locale specification.
    EcLocaleInvalid = 55,
    /// `EC-LOCALE-INVALID-PTR` invalid locale pointer.
    EcLocaleInvalidPtr = 56,
    /// `EC-LOCALE-MISSING` requested locale not installed.
    EcLocaleMissing = 57,
    /// `EC-LOCALE-SIZE` locale formatted output truncated.
    EcLocaleSize = 58,
    /// `EC-OO` category.
    EcOo = 59,
    /// `EC-OO-ARG-OMITTED` omitted required method argument.
    EcOoArgOmitted = 60,
    /// `EC-OO-CONFORMANCE` interface/class conformance failure.
    EcOoConformance = 61,
    /// `EC-OO-EXCEPTION` unhandled object exception.
    EcOoException = 62,
    /// `EC-OO-IMP` implementor OO condition.
    EcOoImp = 63,
    /// `EC-OO-METHOD` method resolution failure.
    EcOoMethod = 64,
    /// `EC-OO-NULL` `INVOKE` on `NULL` object reference.
    EcOoNull = 65,
    /// `EC-OO-RESOURCE` object allocation resource exhaustion.
    EcOoResource = 66,
    /// `EC-OO-UNIVERSAL` universal object violation.
    EcOoUniversal = 67,
    /// `EC-ORDER` category.
    EcOrder = 68,
    /// `EC-ORDER-IMP` implementor ordering condition.
    EcOrderImp = 69,
    /// `EC-ORDER-NOT-SUPPORTED` unsupported collation/order table.
    EcOrderNotSupported = 70,
    /// `EC-OVERFLOW` category.
    EcOverflow = 71,
    /// `EC-OVERFLOW-IMP` implementor overflow condition.
    EcOverflowImp = 72,
    /// `EC-OVERFLOW-STRING` `STRING` pointer overflow.
    EcOverflowString = 73,
    /// `EC-OVERFLOW-UNSTRING` `UNSTRING` receiving field/pointer overflow.
    EcOverflowUnstring = 74,
    /// `EC-PROGRAM` category.
    EcProgram = 75,
    /// `EC-PROGRAM-ARG-MISMATCH` `CALL` argument count/descriptor mismatch.
    EcProgramArgMismatch = 76,
    /// `EC-PROGRAM-ARG-OMITTED` non-`OPTIONAL` `LINKAGE` parameter omitted.
    EcProgramArgOmitted = 77,
    /// `EC-PROGRAM-CANCEL-ACTIVE` `CANCEL` of currently active program on call stack.
    EcProgramCancelActive = 78,
    /// `EC-PROGRAM-IMP` implementor subprogram condition.
    EcProgramImp = 79,
    /// `EC-PROGRAM-NOT-FOUND` dynamic `CALL` / `SET ... TO ENTRY` target not found.
    EcProgramNotFound = 80,
    /// `EC-PROGRAM-PTR-NULL` `CALL` through `NULL` `PROGRAM-POINTER`.
    EcProgramPtrNull = 81,
    /// `EC-PROGRAM-RECURSIVE-CALL` recursive call to non-`RECURSIVE` program.
    EcProgramRecursiveCall = 82,
    /// `EC-PROGRAM-RESOURCES` subprogram load resource exhaustion.
    EcProgramResources = 83,
    /// `EC-RAISING` category.
    EcRaising = 84,
    /// `EC-RAISING-IMP` implementor raising condition.
    EcRaisingImp = 85,
    /// `EC-RAISING-NOT-SPECIFIED` non-`RAISING` callee propagated an exception.
    EcRaisingNotSpecified = 86,
    /// `EC-RANGE` category.
    EcRange = 87,
    /// `EC-RANGE-IMP` implementor range condition.
    EcRangeImp = 88,
    /// `EC-RANGE-INDEX` index value outside representable range.
    EcRangeIndex = 89,
    /// `EC-RANGE-INSPECT-SIZE` `INSPECT` `REPLACING`/`CONVERTING` length mismatch.
    EcRangeInspectSize = 90,
    /// `EC-RANGE-INVALID` invalid range expression bounds.
    EcRangeInvalid = 91,
    /// `EC-RANGE-PERFORM-VARYING` invalid `PERFORM VARYING` step (`BY 0`).
    EcRangePerformVarying = 92,
    /// `EC-RANGE-PTR` invalid pointer displacement range.
    EcRangePtr = 93,
    /// `EC-RANGE-SEARCH-INDEX` `SEARCH` index out of table range.
    EcRangeSearchIndex = 94,
    /// `EC-RANGE-SEARCH-NO-MATCH` `SEARCH` exhausted table without match.
    EcRangeSearchNoMatch = 95,
    /// `EC-REPORT` category.
    EcReport = 96,
    /// `EC-REPORT-ACTIVE` `INITIATE` on already-active report.
    EcReportActive = 97,
    /// `EC-REPORT-COLUMN-OVERLAP` overlapping report column positions.
    EcReportColumnOverlap = 98,
    /// `EC-REPORT-FILE-MODE` report file not open for output.
    EcReportFileMode = 99,
    /// `EC-REPORT-IMP` implementor report condition.
    EcReportImp = 100,
    /// `EC-REPORT-INACTIVE` `GENERATE`/`TERMINATE` on inactive report.
    EcReportInactive = 101,
    /// `EC-REPORT-LINE-OVERLAP` non-monotonic report line progression.
    EcReportLineOverlap = 102,
    /// `EC-REPORT-NOT-TERMINATED` file closed with unterminated report.
    EcReportNotTerminated = 103,
    /// `EC-REPORT-PAGE-LIMIT` report line exceeds `PAGE LIMIT`.
    EcReportPageLimit = 104,
    /// `EC-REPORT-PAGE-WIDTH` report column exceeds page width.
    EcReportPageWidth = 105,
    /// `EC-REPORT-SUM-SIZE` report `SUM` accumulator size overflow.
    EcReportSumSize = 106,
    /// `EC-REPORT-VARYING` report `VARYING` clause error.
    EcReportVarying = 107,
    /// `EC-SCREEN` category.
    EcScreen = 108,
    /// `EC-SCREEN-FIELD-OVERLAP` overlapping screen fields.
    EcScreenFieldOverlap = 109,
    /// `EC-SCREEN-IMP` implementor screen condition.
    EcScreenImp = 110,
    /// `EC-SCREEN-LINE-NUMBER` screen line outside terminal height.
    EcScreenLineNumber = 111,
    /// `EC-SCREEN-STARTING-COLUMN` screen column outside terminal width.
    EcScreenStartingColumn = 112,
    /// `EC-SIZE` category.
    EcSize = 113,
    /// `EC-SIZE-ADDRESS` pointer/address conversion size error.
    EcSizeAddress = 114,
    /// `EC-SIZE-EXPONENTIATION` `0 ** 0`, `0 ** neg`, or `neg ** frac` domain error.
    EcSizeExponentiation = 115,
    /// `EC-SIZE-IMP` implementor size condition.
    EcSizeImp = 116,
    /// `EC-SIZE-OVERFLOW` arithmetic high-order overflow.
    EcSizeOverflow = 117,
    /// `EC-SIZE-TRUNCATION` significant high-order or prohibited fractional digit truncation.
    EcSizeTruncation = 118,
    /// `EC-SIZE-UNDERFLOW` floating-point underflow.
    EcSizeUnderflow = 119,
    /// `EC-SIZE-ZERO-DIVIDE` division or remainder by zero.
    EcSizeZeroDivide = 120,
    /// `EC-SORT-MERGE` category.
    EcSortMerge = 121,
    /// `EC-SORT-MERGE-ACTIVE` nested `SORT`/`MERGE` while session active.
    EcSortMergeActive = 122,
    /// `EC-SORT-MERGE-FILE-OPEN` `USING`/`GIVING` file already open.
    EcSortMergeFileOpen = 123,
    /// `EC-SORT-MERGE-IMP` implementor sort/merge condition.
    EcSortMergeImp = 124,
    /// `EC-SORT-MERGE-RELEASE` invalid `RELEASE` record length.
    EcSortMergeRelease = 125,
    /// `EC-SORT-MERGE-RETURN` `RETURN` past end of sort/merge stream.
    EcSortMergeReturn = 126,
    /// `EC-SORT-MERGE-SEQUENCE` `MERGE` input file out of key sequence.
    EcSortMergeSequence = 127,
    /// `EC-STORAGE` category.
    EcStorage = 128,
    /// `EC-STORAGE-IMP` implementor storage condition.
    EcStorageImp = 129,
    /// `EC-STORAGE-NOT-ALLOC` `FREE` of pointer not allocated by `ALLOCATE`.
    EcStorageNotAlloc = 130,
    /// `EC-STORAGE-NOT-AVAIL` `ALLOCATE` heap exhaustion.
    EcStorageNotAvail = 131,
    /// `EC-USER` category.
    EcUser = 132,
    /// `EC-USER-EXCEPTION` user-defined exception leaf.
    EcUserException = 133,
    /// `EC-VALIDATE` category.
    EcValidate = 134,
    /// `EC-VALIDATE-CONTENT` `VALIDATE` content error.
    EcValidateContent = 135,
    /// `EC-VALIDATE-FORMAT` `VALIDATE` format error.
    EcValidateFormat = 136,
    /// `EC-VALIDATE-IMP` implementor validate condition.
    EcValidateImp = 137,
    /// `EC-VALIDATE-RELATION` `VALIDATE` relation error.
    EcValidateRelation = 138,
    /// `EC-VALIDATE-VARYING` `VALIDATE` varying clause error.
    EcValidateVarying = 139,
    /// `EC-CONTINUE` category (`ISO/IEC 1989:2023`).
    EcContinue = 140,
    /// `EC-CONTINUE-IMP` implementor `CONTINUE` condition (`ISO/IEC 1989:2023`).
    EcContinueImp = 141,
    /// `EC-CONTINUE-LESS-THAN-ZERO` negative `CONTINUE AFTER` duration (`ISO/IEC 1989:2023`).
    EcContinueLessThanZero = 142,
    /// `EC-FLOW-APPLY-COMMIT` error applying transaction `COMMIT` (`ISO/IEC 1989:2023`).
    EcFlowApplyCommit = 143,
    /// `EC-FLOW-COMMIT` general transaction `COMMIT` failure (`ISO/IEC 1989:2023`).
    EcFlowCommit = 144,
    /// `EC-FLOW-ROLLBACK` transaction `ROLLBACK` failure (`ISO/IEC 1989:2023`).
    EcFlowRollback = 145,
    /// `EC-ASYNC` category (`ISO/IEC 1989:2023`).
    EcAsync = 146,
    /// `EC-ASYNC-COMPLETED` `WAIT FOR` handle already completed/awaited (`ISO/IEC 1989:2023`).
    EcAsyncCompleted = 147,
    /// `EC-ASYNC-FAILED` asynchronous task terminated abnormally (`ISO/IEC 1989:2023`).
    EcAsyncFailed = 148,
    /// `EC-ASYNC-IMP` implementor asynchronous execution condition (`ISO/IEC 1989:2023`).
    EcAsyncImp = 149,
    /// `EC-ASYNC-INVALID-HANDLE` uninitialized or unknown `ASYNC-HANDLE` (`ISO/IEC 1989:2023`).
    EcAsyncInvalidHandle = 150,
    /// `EC-MCS` category (`ISO/IEC 1989:2023`).
    EcMcs = 151,
    /// `EC-MCS-IMP` implementor MCS condition (`ISO/IEC 1989:2023`).
    EcMcsImp = 152,
    /// `EC-MCS-INVALID-TAG` invalid or blank MCS destination/source tag (`ISO/IEC 1989:2023`).
    EcMcsInvalidTag = 153,
    /// `EC-MCS-MESSAGE-LENGTH` received MCS message exceeds destination buffer (`ISO/IEC 1989:2023`).
    EcMcsMessageLength = 154,
    /// `EC-MCS-NO-CONVERSATION` inactive or unknown MCS conversation handle (`ISO/IEC 1989:2023`).
    EcMcsNoConversation = 155,
}

/// Static descriptor entry in [`EXCEPTION_CATALOG`] indexed by `ExceptionCode as usize`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExceptionSpec {
    /// Strongly-typed [`ExceptionCode`] variant.
    pub code: ExceptionCode,
    /// Canonical uppercase ISO 2023 condition name (`<= 31` ASCII characters).
    pub name: &'static str,
    /// Owning [`ExceptionCategory`].
    pub category: ExceptionCategory,
    /// Tree level (`All`, `Category`, or `Leaf`).
    pub level: ExceptionLevel,
}

/// Root fallback descriptor (`EC-ALL`).
const ROOT_EXCEPTION_SPEC: ExceptionSpec = ExceptionSpec {
    code: ExceptionCode::EcAll,
    name: "EC-ALL",
    category: ExceptionCategory::All,
    level: ExceptionLevel::All,
};

/// Complete ordered catalog of all `156` ISO/IEC 1989:2023 `EC-*` selectors and leaf conditions.
pub const EXCEPTION_CATALOG: [ExceptionSpec; EXCEPTION_CATALOG_LEN] = {
    use ExceptionCategory as C;
    use ExceptionCode as E;
    use ExceptionLevel as L;
    [
        ExceptionSpec {
            code: E::EcAll,
            name: "EC-ALL",
            category: C::All,
            level: L::All,
        },
        ExceptionSpec {
            code: E::EcArgument,
            name: "EC-ARGUMENT",
            category: C::Argument,
            level: L::Category,
        },
        ExceptionSpec {
            code: E::EcArgumentFunction,
            name: "EC-ARGUMENT-FUNCTION",
            category: C::Argument,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcArgumentImp,
            name: "EC-ARGUMENT-IMP",
            category: C::Argument,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcBound,
            name: "EC-BOUND",
            category: C::Bound,
            level: L::Category,
        },
        ExceptionSpec {
            code: E::EcBoundImp,
            name: "EC-BOUND-IMP",
            category: C::Bound,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcBoundOdo,
            name: "EC-BOUND-ODO",
            category: C::Bound,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcBoundOverflow,
            name: "EC-BOUND-OVERFLOW",
            category: C::Bound,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcBoundPtr,
            name: "EC-BOUND-PTR",
            category: C::Bound,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcBoundRefMod,
            name: "EC-BOUND-REF-MOD",
            category: C::Bound,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcBoundSet,
            name: "EC-BOUND-SET",
            category: C::Bound,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcBoundSubscript,
            name: "EC-BOUND-SUBSCRIPT",
            category: C::Bound,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcBoundTableLimit,
            name: "EC-BOUND-TABLE-LIMIT",
            category: C::Bound,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcData,
            name: "EC-DATA",
            category: C::Data,
            level: L::Category,
        },
        ExceptionSpec {
            code: E::EcDataConversion,
            name: "EC-DATA-CONVERSION",
            category: C::Data,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcDataImp,
            name: "EC-DATA-IMP",
            category: C::Data,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcDataIncompatible,
            name: "EC-DATA-INCOMPATIBLE",
            category: C::Data,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcDataInfinity,
            name: "EC-DATA-INFINITY",
            category: C::Data,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcDataNegativeInfinity,
            name: "EC-DATA-NEGATIVE-INFINITY",
            category: C::Data,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcDataNotANumber,
            name: "EC-DATA-NOT-A-NUMBER",
            category: C::Data,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcDataPtrNull,
            name: "EC-DATA-PTR-NULL",
            category: C::Data,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcFlow,
            name: "EC-FLOW",
            category: C::Flow,
            level: L::Category,
        },
        ExceptionSpec {
            code: E::EcFlowGlobalExit,
            name: "EC-FLOW-GLOBAL-EXIT",
            category: C::Flow,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcFlowGlobalGoback,
            name: "EC-FLOW-GLOBAL-GOBACK",
            category: C::Flow,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcFlowImp,
            name: "EC-FLOW-IMP",
            category: C::Flow,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcFlowRelease,
            name: "EC-FLOW-RELEASE",
            category: C::Flow,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcFlowReport,
            name: "EC-FLOW-REPORT",
            category: C::Flow,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcFlowReturn,
            name: "EC-FLOW-RETURN",
            category: C::Flow,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcFlowSearch,
            name: "EC-FLOW-SEARCH",
            category: C::Flow,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcFlowUse,
            name: "EC-FLOW-USE",
            category: C::Flow,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcFunction,
            name: "EC-FUNCTION",
            category: C::Function,
            level: L::Category,
        },
        ExceptionSpec {
            code: E::EcFunctionArgOmitted,
            name: "EC-FUNCTION-ARG-OMITTED",
            category: C::Function,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcFunctionImp,
            name: "EC-FUNCTION-IMP",
            category: C::Function,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcFunctionNotFound,
            name: "EC-FUNCTION-NOT-FOUND",
            category: C::Function,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcFunctionPtrInvalid,
            name: "EC-FUNCTION-PTR-INVALID",
            category: C::Function,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcFunctionPtrNull,
            name: "EC-FUNCTION-PTR-NULL",
            category: C::Function,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcIo,
            name: "EC-I-O",
            category: C::Io,
            level: L::Category,
        },
        ExceptionSpec {
            code: E::EcIoAtEnd,
            name: "EC-I-O-AT-END",
            category: C::Io,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcIoEop,
            name: "EC-I-O-EOP",
            category: C::Io,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcIoEopOverflow,
            name: "EC-I-O-EOP-OVERFLOW",
            category: C::Io,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcIoFileSharing,
            name: "EC-I-O-FILE-SHARING",
            category: C::Io,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcIoImp,
            name: "EC-I-O-IMP",
            category: C::Io,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcIoInvalidKey,
            name: "EC-I-O-INVALID-KEY",
            category: C::Io,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcIoLinage,
            name: "EC-I-O-LINAGE",
            category: C::Io,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcIoLogicError,
            name: "EC-I-O-LOGIC-ERROR",
            category: C::Io,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcIoPermanentError,
            name: "EC-I-O-PERMANENT-ERROR",
            category: C::Io,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcIoRecordContent,
            name: "EC-I-O-RECORD-CONTENT",
            category: C::Io,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcIoRecordOperation,
            name: "EC-I-O-RECORD-OPERATION",
            category: C::Io,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcIoWarning,
            name: "EC-I-O-WARNING",
            category: C::Io,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcImp,
            name: "EC-IMP",
            category: C::Imp,
            level: L::Category,
        },
        ExceptionSpec {
            code: E::EcImpAccept,
            name: "EC-IMP-ACCEPT",
            category: C::Imp,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcImpDisplay,
            name: "EC-IMP-DISPLAY",
            category: C::Imp,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcLocale,
            name: "EC-LOCALE",
            category: C::Locale,
            level: L::Category,
        },
        ExceptionSpec {
            code: E::EcLocaleImp,
            name: "EC-LOCALE-IMP",
            category: C::Locale,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcLocaleIncompatible,
            name: "EC-LOCALE-INCOMPATIBLE",
            category: C::Locale,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcLocaleInvalid,
            name: "EC-LOCALE-INVALID",
            category: C::Locale,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcLocaleInvalidPtr,
            name: "EC-LOCALE-INVALID-PTR",
            category: C::Locale,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcLocaleMissing,
            name: "EC-LOCALE-MISSING",
            category: C::Locale,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcLocaleSize,
            name: "EC-LOCALE-SIZE",
            category: C::Locale,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcOo,
            name: "EC-OO",
            category: C::Oo,
            level: L::Category,
        },
        ExceptionSpec {
            code: E::EcOoArgOmitted,
            name: "EC-OO-ARG-OMITTED",
            category: C::Oo,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcOoConformance,
            name: "EC-OO-CONFORMANCE",
            category: C::Oo,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcOoException,
            name: "EC-OO-EXCEPTION",
            category: C::Oo,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcOoImp,
            name: "EC-OO-IMP",
            category: C::Oo,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcOoMethod,
            name: "EC-OO-METHOD",
            category: C::Oo,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcOoNull,
            name: "EC-OO-NULL",
            category: C::Oo,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcOoResource,
            name: "EC-OO-RESOURCE",
            category: C::Oo,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcOoUniversal,
            name: "EC-OO-UNIVERSAL",
            category: C::Oo,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcOrder,
            name: "EC-ORDER",
            category: C::Order,
            level: L::Category,
        },
        ExceptionSpec {
            code: E::EcOrderImp,
            name: "EC-ORDER-IMP",
            category: C::Order,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcOrderNotSupported,
            name: "EC-ORDER-NOT-SUPPORTED",
            category: C::Order,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcOverflow,
            name: "EC-OVERFLOW",
            category: C::Overflow,
            level: L::Category,
        },
        ExceptionSpec {
            code: E::EcOverflowImp,
            name: "EC-OVERFLOW-IMP",
            category: C::Overflow,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcOverflowString,
            name: "EC-OVERFLOW-STRING",
            category: C::Overflow,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcOverflowUnstring,
            name: "EC-OVERFLOW-UNSTRING",
            category: C::Overflow,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcProgram,
            name: "EC-PROGRAM",
            category: C::Program,
            level: L::Category,
        },
        ExceptionSpec {
            code: E::EcProgramArgMismatch,
            name: "EC-PROGRAM-ARG-MISMATCH",
            category: C::Program,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcProgramArgOmitted,
            name: "EC-PROGRAM-ARG-OMITTED",
            category: C::Program,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcProgramCancelActive,
            name: "EC-PROGRAM-CANCEL-ACTIVE",
            category: C::Program,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcProgramImp,
            name: "EC-PROGRAM-IMP",
            category: C::Program,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcProgramNotFound,
            name: "EC-PROGRAM-NOT-FOUND",
            category: C::Program,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcProgramPtrNull,
            name: "EC-PROGRAM-PTR-NULL",
            category: C::Program,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcProgramRecursiveCall,
            name: "EC-PROGRAM-RECURSIVE-CALL",
            category: C::Program,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcProgramResources,
            name: "EC-PROGRAM-RESOURCES",
            category: C::Program,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcRaising,
            name: "EC-RAISING",
            category: C::Raising,
            level: L::Category,
        },
        ExceptionSpec {
            code: E::EcRaisingImp,
            name: "EC-RAISING-IMP",
            category: C::Raising,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcRaisingNotSpecified,
            name: "EC-RAISING-NOT-SPECIFIED",
            category: C::Raising,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcRange,
            name: "EC-RANGE",
            category: C::Range,
            level: L::Category,
        },
        ExceptionSpec {
            code: E::EcRangeImp,
            name: "EC-RANGE-IMP",
            category: C::Range,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcRangeIndex,
            name: "EC-RANGE-INDEX",
            category: C::Range,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcRangeInspectSize,
            name: "EC-RANGE-INSPECT-SIZE",
            category: C::Range,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcRangeInvalid,
            name: "EC-RANGE-INVALID",
            category: C::Range,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcRangePerformVarying,
            name: "EC-RANGE-PERFORM-VARYING",
            category: C::Range,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcRangePtr,
            name: "EC-RANGE-PTR",
            category: C::Range,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcRangeSearchIndex,
            name: "EC-RANGE-SEARCH-INDEX",
            category: C::Range,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcRangeSearchNoMatch,
            name: "EC-RANGE-SEARCH-NO-MATCH",
            category: C::Range,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcReport,
            name: "EC-REPORT",
            category: C::Report,
            level: L::Category,
        },
        ExceptionSpec {
            code: E::EcReportActive,
            name: "EC-REPORT-ACTIVE",
            category: C::Report,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcReportColumnOverlap,
            name: "EC-REPORT-COLUMN-OVERLAP",
            category: C::Report,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcReportFileMode,
            name: "EC-REPORT-FILE-MODE",
            category: C::Report,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcReportImp,
            name: "EC-REPORT-IMP",
            category: C::Report,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcReportInactive,
            name: "EC-REPORT-INACTIVE",
            category: C::Report,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcReportLineOverlap,
            name: "EC-REPORT-LINE-OVERLAP",
            category: C::Report,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcReportNotTerminated,
            name: "EC-REPORT-NOT-TERMINATED",
            category: C::Report,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcReportPageLimit,
            name: "EC-REPORT-PAGE-LIMIT",
            category: C::Report,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcReportPageWidth,
            name: "EC-REPORT-PAGE-WIDTH",
            category: C::Report,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcReportSumSize,
            name: "EC-REPORT-SUM-SIZE",
            category: C::Report,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcReportVarying,
            name: "EC-REPORT-VARYING",
            category: C::Report,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcScreen,
            name: "EC-SCREEN",
            category: C::Screen,
            level: L::Category,
        },
        ExceptionSpec {
            code: E::EcScreenFieldOverlap,
            name: "EC-SCREEN-FIELD-OVERLAP",
            category: C::Screen,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcScreenImp,
            name: "EC-SCREEN-IMP",
            category: C::Screen,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcScreenLineNumber,
            name: "EC-SCREEN-LINE-NUMBER",
            category: C::Screen,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcScreenStartingColumn,
            name: "EC-SCREEN-STARTING-COLUMN",
            category: C::Screen,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcSize,
            name: "EC-SIZE",
            category: C::Size,
            level: L::Category,
        },
        ExceptionSpec {
            code: E::EcSizeAddress,
            name: "EC-SIZE-ADDRESS",
            category: C::Size,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcSizeExponentiation,
            name: "EC-SIZE-EXPONENTIATION",
            category: C::Size,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcSizeImp,
            name: "EC-SIZE-IMP",
            category: C::Size,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcSizeOverflow,
            name: "EC-SIZE-OVERFLOW",
            category: C::Size,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcSizeTruncation,
            name: "EC-SIZE-TRUNCATION",
            category: C::Size,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcSizeUnderflow,
            name: "EC-SIZE-UNDERFLOW",
            category: C::Size,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcSizeZeroDivide,
            name: "EC-SIZE-ZERO-DIVIDE",
            category: C::Size,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcSortMerge,
            name: "EC-SORT-MERGE",
            category: C::SortMerge,
            level: L::Category,
        },
        ExceptionSpec {
            code: E::EcSortMergeActive,
            name: "EC-SORT-MERGE-ACTIVE",
            category: C::SortMerge,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcSortMergeFileOpen,
            name: "EC-SORT-MERGE-FILE-OPEN",
            category: C::SortMerge,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcSortMergeImp,
            name: "EC-SORT-MERGE-IMP",
            category: C::SortMerge,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcSortMergeRelease,
            name: "EC-SORT-MERGE-RELEASE",
            category: C::SortMerge,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcSortMergeReturn,
            name: "EC-SORT-MERGE-RETURN",
            category: C::SortMerge,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcSortMergeSequence,
            name: "EC-SORT-MERGE-SEQUENCE",
            category: C::SortMerge,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcStorage,
            name: "EC-STORAGE",
            category: C::Storage,
            level: L::Category,
        },
        ExceptionSpec {
            code: E::EcStorageImp,
            name: "EC-STORAGE-IMP",
            category: C::Storage,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcStorageNotAlloc,
            name: "EC-STORAGE-NOT-ALLOC",
            category: C::Storage,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcStorageNotAvail,
            name: "EC-STORAGE-NOT-AVAIL",
            category: C::Storage,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcUser,
            name: "EC-USER",
            category: C::User,
            level: L::Category,
        },
        ExceptionSpec {
            code: E::EcUserException,
            name: "EC-USER-EXCEPTION",
            category: C::User,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcValidate,
            name: "EC-VALIDATE",
            category: C::Validate,
            level: L::Category,
        },
        ExceptionSpec {
            code: E::EcValidateContent,
            name: "EC-VALIDATE-CONTENT",
            category: C::Validate,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcValidateFormat,
            name: "EC-VALIDATE-FORMAT",
            category: C::Validate,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcValidateImp,
            name: "EC-VALIDATE-IMP",
            category: C::Validate,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcValidateRelation,
            name: "EC-VALIDATE-RELATION",
            category: C::Validate,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcValidateVarying,
            name: "EC-VALIDATE-VARYING",
            category: C::Validate,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcContinue,
            name: "EC-CONTINUE",
            category: C::Continue,
            level: L::Category,
        },
        ExceptionSpec {
            code: E::EcContinueImp,
            name: "EC-CONTINUE-IMP",
            category: C::Continue,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcContinueLessThanZero,
            name: "EC-CONTINUE-LESS-THAN-ZERO",
            category: C::Continue,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcFlowApplyCommit,
            name: "EC-FLOW-APPLY-COMMIT",
            category: C::Flow,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcFlowCommit,
            name: "EC-FLOW-COMMIT",
            category: C::Flow,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcFlowRollback,
            name: "EC-FLOW-ROLLBACK",
            category: C::Flow,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcAsync,
            name: "EC-ASYNC",
            category: C::Async,
            level: L::Category,
        },
        ExceptionSpec {
            code: E::EcAsyncCompleted,
            name: "EC-ASYNC-COMPLETED",
            category: C::Async,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcAsyncFailed,
            name: "EC-ASYNC-FAILED",
            category: C::Async,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcAsyncImp,
            name: "EC-ASYNC-IMP",
            category: C::Async,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcAsyncInvalidHandle,
            name: "EC-ASYNC-INVALID-HANDLE",
            category: C::Async,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcMcs,
            name: "EC-MCS",
            category: C::Mcs,
            level: L::Category,
        },
        ExceptionSpec {
            code: E::EcMcsImp,
            name: "EC-MCS-IMP",
            category: C::Mcs,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcMcsInvalidTag,
            name: "EC-MCS-INVALID-TAG",
            category: C::Mcs,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcMcsMessageLength,
            name: "EC-MCS-MESSAGE-LENGTH",
            category: C::Mcs,
            level: L::Leaf,
        },
        ExceptionSpec {
            code: E::EcMcsNoConversation,
            name: "EC-MCS-NO-CONVERSATION",
            category: C::Mcs,
            level: L::Leaf,
        },
    ]
};

impl ExceptionCode {
    /// Returns the complete [`EXCEPTION_CATALOG`] slice.
    #[must_use]
    pub const fn catalog() -> &'static [ExceptionSpec; EXCEPTION_CATALOG_LEN] {
        &EXCEPTION_CATALOG
    }

    /// Encodes this [`ExceptionCode`] as its stable `u16` C-ABI code (`0..=155`).
    #[must_use]
    pub const fn to_abi_id(self) -> u16 {
        self as u16
    }

    /// Decodes a `u16` C-ABI code into an [`ExceptionCode`].
    ///
    /// # Arguments
    ///
    /// * `raw` - Raw numeric C-ABI exception ID (`0..=155`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `raw >= 156`.
    pub fn from_abi_id(raw: u16) -> Result<Self> {
        EXCEPTION_CATALOG
            .get(usize::from(raw))
            .map(|spec| spec.code)
            .ok_or_else(|| CoblangError::InvalidDomainValue {
                domain_type: "ExceptionCode",
                value: raw.to_string(),
                reason: String::from("ABI exception ID out of range 0..=155"),
            })
    }

    /// Parses a case-insensitive COBOL `EC-*` name (e.g. `"ec-size-zero-divide"`).
    ///
    /// # Arguments
    ///
    /// * `raw_name` - Source or runtime `EC-*` identifier string.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `raw_name` is not a recognized ISO `EC-*` name.
    pub fn from_cobol_name(raw_name: &str) -> Result<Self> {
        let upper = raw_name.trim().to_ascii_uppercase();
        if upper == "EC-BOUNDS" {
            return Ok(Self::EcBound);
        }
        EXCEPTION_CATALOG
            .iter()
            .find(|spec| spec.name == upper)
            .map(|spec| spec.code)
            .ok_or_else(|| CoblangError::InvalidDomainValue {
                domain_type: "ExceptionCode",
                value: String::from(raw_name),
                reason: String::from("unrecognized ISO 2023 EC-* exception name"),
            })
    }

    /// Maps a decimal arithmetic [`SizeErrorStatus`] to its corresponding `EC-SIZE-*` leaf condition.
    ///
    /// # Arguments
    ///
    /// * `status` - Arithmetic [`SizeErrorStatus`] produced by `coblang-decimal`.
    /// * `overflow_cause` - Distinguishes high-order overflow from `ROUNDED MODE IS PROHIBITED` truncation.
    #[must_use]
    pub const fn from_size_error(
        status: SizeErrorStatus,
        overflow_cause: SizeOverflowCause,
    ) -> Option<Self> {
        match status {
            SizeErrorStatus::Exact => None,
            SizeErrorStatus::DivisionByZero => Some(Self::EcSizeZeroDivide),
            SizeErrorStatus::InvalidExponent => Some(Self::EcSizeExponentiation),
            SizeErrorStatus::Overflowed => match overflow_cause {
                SizeOverflowCause::HighOrderOverflow => Some(Self::EcSizeOverflow),
                SizeOverflowCause::ProhibitedTruncation => Some(Self::EcSizeTruncation),
            },
        }
    }

    /// Maps a 2-byte COBOL `FILE STATUS` code to its ISO/IEC 1989:2023 `EC-I-O-*` condition (`None` for `"00"`).
    ///
    /// # Arguments
    ///
    /// * `status` - Two-character ASCII `I-O` status bytes (e.g. `*b"00"`, `*b"10"`, `*b"35"`).
    #[must_use]
    pub const fn from_io_status_bytes(status: [u8; 2]) -> Option<Self> {
        match status {
            [b'0', b'0'] => None,
            [b'0', _] => Some(Self::EcIoWarning),
            [b'1', _] => Some(Self::EcIoAtEnd),
            [b'2', _] => Some(Self::EcIoInvalidKey),
            [b'3', _] => Some(Self::EcIoPermanentError),
            [b'4', _] => Some(Self::EcIoLogicError),
            [b'5', b'7'] => Some(Self::EcIoLinage),
            [b'5' | b'6', _] => Some(Self::EcIoFileSharing),
            [b'7', _] => Some(Self::EcIoRecordContent),
            _ => Some(Self::EcIoImp),
        }
    }

    /// Returns the [`ExceptionSpec`] metadata for `self`.
    #[must_use]
    pub fn spec(self) -> ExceptionSpec {
        EXCEPTION_CATALOG
            .get(usize::from(self.to_abi_id()))
            .copied()
            .unwrap_or(ROOT_EXCEPTION_SPEC)
    }

    /// Returns the canonical uppercase COBOL `EC-*` name for `self`.
    #[must_use]
    pub fn cobol_name(self) -> &'static str {
        self.spec().name
    }

    /// Returns the [`ExceptionCategory`] of `self`.
    #[must_use]
    pub fn category(self) -> ExceptionCategory {
        self.spec().category
    }

    /// Returns the [`ExceptionLevel`] (`All`, `Category`, or `Leaf`) of `self`.
    #[must_use]
    pub fn level(self) -> ExceptionLevel {
        self.spec().level
    }

    /// Returns the standard ISO/IEC 1989:2023 [`ExceptionSeverity`] for `self`.
    #[must_use]
    pub fn default_severity(self) -> ExceptionSeverity {
        match self.level() {
            ExceptionLevel::All | ExceptionLevel::Category => ExceptionSeverity::Selector,
            ExceptionLevel::Leaf => match self {
                Self::EcIoAtEnd
                | Self::EcIoEop
                | Self::EcIoEopOverflow
                | Self::EcIoInvalidKey
                | Self::EcIoWarning
                | Self::EcImpAccept
                | Self::EcImpDisplay
                | Self::EcOverflowImp
                | Self::EcOverflowString
                | Self::EcOverflowUnstring
                | Self::EcRangeImp
                | Self::EcRangeSearchIndex
                | Self::EcRangeSearchNoMatch
                | Self::EcScreenFieldOverlap
                | Self::EcScreenImp
                | Self::EcScreenLineNumber
                | Self::EcScreenStartingColumn
                | Self::EcStorageImp
                | Self::EcStorageNotAlloc
                | Self::EcUserException
                | Self::EcMcsMessageLength
                | Self::EcValidateContent
                | Self::EcValidateFormat
                | Self::EcValidateImp
                | Self::EcValidateRelation => ExceptionSeverity::NonFatal,
                _ => ExceptionSeverity::Fatal,
            },
        }
    }

    /// Formats `self` into the 31-byte space-padded ISO `FUNCTION EXCEPTION-STATUS` buffer.
    #[must_use]
    pub fn status_buffer_31(self) -> [u8; 31] {
        pad_ascii_31(self.cobol_name().as_bytes())
    }

    /// Returns `true` if `self` matches the `>>TURN` or `USE AFTER EXCEPTION` `selector`.
    ///
    /// # Arguments
    ///
    /// * `selector` - `EC-ALL`, category (`EC-SIZE`), or exact leaf (`EC-SIZE-ZERO-DIVIDE`) selector.
    #[must_use]
    pub fn matches_selector(self, selector: Self) -> bool {
        match selector.level() {
            ExceptionLevel::All => true,
            ExceptionLevel::Category => self.category() == selector.category(),
            ExceptionLevel::Leaf => self == selector,
        }
    }
}

/// Formats `bytes` into a fixed 31-byte right-space-padded ASCII buffer.
///
/// # Arguments
///
/// * `bytes` - Source ASCII identifier bytes.
#[must_use]
fn pad_ascii_31(bytes: &[u8]) -> [u8; 31] {
    let mut out = [b' '; 31];
    for (dst, &src) in out.iter_mut().zip(bytes.iter()) {
        *dst = src;
    }
    out
}

/// Checking toggle mode controlled by `>>TURN ec-name CHECKING {ON [[WITH] LOCATION] | OFF}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TurnCheckingMode {
    /// Disable runtime checking and location tracking for matching `EC-*` conditions (`0`).
    Disabled,
    /// Enable runtime checking without source location metadata (`1`).
    Enabled,
    /// Enable runtime checking and populate `FUNCTION EXCEPTION-LOCATION` (`2`).
    EnabledWithLocation,
}

impl TurnCheckingMode {
    /// Decodes a C-ABI integer mode (`0` = `Disabled`, `1` = `Enabled`, `2` = `EnabledWithLocation`).
    ///
    /// # Arguments
    ///
    /// * `code` - Raw ABI mode integer.
    #[must_use]
    pub const fn from_abi_code(code: i32) -> Self {
        match code {
            1 => Self::Enabled,
            2 => Self::EnabledWithLocation,
            _ => Self::Disabled,
        }
    }

    /// Encodes `self` into its C-ABI integer representation (`0..=2`).
    #[must_use]
    pub const fn to_abi_code(self) -> i32 {
        match self {
            Self::Disabled => 0,
            Self::Enabled => 1,
            Self::EnabledWithLocation => 2,
        }
    }
}

/// Re-entrancy guard state for `DECLARATIVES` `USE AFTER EXCEPTION` procedures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeclarativeGuardState {
    /// Normal procedure execution (declarative dispatch permitted).
    Idle,
    /// Currently executing inside a declarative section (nested `USE` triggers `EC-FLOW-USE`).
    InDeclarative,
}

/// Continuation target recorded by a `RESUME` statement inside an active `USE` declarative.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResumeTarget {
    /// No `RESUME` executed inside the active declarative.
    Unset,
    /// `RESUME [AT NEXT STATEMENT]` — resume immediately after the raising statement.
    NextStatement,
    /// `RESUME AT <procedure-name>` — branch to target paragraph/section index.
    ProcedureId(u32),
}

/// Snapshot of the most recently raised exception for `FUNCTION EXCEPTION-*` intrinsics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExceptionRecord {
    /// Raised [`ExceptionCode`].
    pub code: ExceptionCode,
    /// Statement verb name (e.g. `"DIVIDE"`, `"READ"`, `"ALLOCATE"`).
    pub statement: String,
    /// `PROGRAM-ID; paragraph/section; line` location string for `FUNCTION EXCEPTION-LOCATION`.
    pub location: String,
    /// Associated file connector name (`""` for non-I/O exceptions) for `FUNCTION EXCEPTION-FILE`.
    pub file_name: String,
}

/// Per-run-unit ISO 2023 exception mask, `>>PUSH`/`>>POP TURN` stack, last-exception snapshot,
/// `RESUME` target, and declarative re-entrancy guard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExceptionRuntimeState {
    /// 192-bit `[u64; 3]` bitmap indexed by `ExceptionCode::to_abi_id()` (`1` = checking enabled).
    enabled_bits: [u64; 3],
    /// 192-bit `[u64; 3]` bitmap indexed by `ExceptionCode::to_abi_id()` (`1` = `WITH LOCATION` enabled).
    location_bits: [u64; 3],
    /// Saved `(enabled_bits, location_bits)` snapshots pushed via `>>PUSH TURN` or call frames.
    turn_stack: Vec<([u64; 3], [u64; 3])>,
    /// Most recently raised exception record (`None` when clear / `SET LAST EXCEPTION TO OFF`).
    last_record: Option<ExceptionRecord>,
    /// Two-character ASCII `FILE STATUS` associated with the most recent I/O exception (`*b"00"` otherwise).
    last_io_status: [u8; 2],
    /// Re-entrancy state preventing recursive `USE` declarative loops.
    declarative_guard: DeclarativeGuardState,
    /// Pending continuation target chosen by `RESUME` inside the active declarative.
    resume_target: ResumeTarget,
    /// Run-unit `READY TRACE` / `RESET TRACE` state and source/module cursor.
    trace: RuntimeTraceTracker,
    /// Run-unit `-fprof` paragraph/section/module execution profiler.
    profiler: RuntimeProfiler,
}

impl Default for ExceptionRuntimeState {
    /// Creates a clean [`ExceptionRuntimeState`] with checking initially disabled and no active exception.
    fn default() -> Self {
        Self::new()
    }
}

impl ExceptionRuntimeState {
    /// Creates a clean [`ExceptionRuntimeState`] with all `>>TURN` bits cleared and no active exception.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            enabled_bits: [0; 3],
            location_bits: [0; 3],
            turn_stack: Vec::new(),
            last_record: None,
            last_io_status: *b"00",
            declarative_guard: DeclarativeGuardState::Idle,
            resume_target: ResumeTarget::Unset,
            trace: RuntimeTraceTracker::new(),
            profiler: RuntimeProfiler::new(),
        }
    }

    /// Resets `>>TURN` masks, `>>PUSH` stack, `LAST EXCEPTION`, I/O status, `RESUME`, and declarative guard.
    pub fn reset(&mut self) {
        self.enabled_bits = [0; 3];
        self.location_bits = [0; 3];
        self.turn_stack.clear();
        self.last_record = None;
        self.last_io_status = *b"00";
        self.declarative_guard = DeclarativeGuardState::Idle;
        self.resume_target = ResumeTarget::Unset;
        self.trace.reset();
        self.profiler.reset();
    }

    /// Returns a shared reference to the run-unit [`RuntimeTraceTracker`].
    #[must_use]
    pub const fn trace(&self) -> &RuntimeTraceTracker {
        &self.trace
    }

    /// Returns an exclusive reference to the run-unit [`RuntimeTraceTracker`].
    pub const fn trace_mut(&mut self) -> &mut RuntimeTraceTracker {
        &mut self.trace
    }

    /// Returns a shared reference to the run-unit [`RuntimeProfiler`].
    #[must_use]
    pub const fn profiler(&self) -> &RuntimeProfiler {
        &self.profiler
    }

    /// Returns an exclusive reference to the run-unit [`RuntimeProfiler`].
    pub const fn profiler_mut(&mut self) -> &mut RuntimeProfiler {
        &mut self.profiler
    }

    /// Clears `LAST EXCEPTION` and resets `last_io_status` to `"00"` (`SET LAST EXCEPTION TO OFF`).
    pub fn clear_last_exception(&mut self) {
        self.last_record = None;
        self.last_io_status = *b"00";
    }

    /// Pushes the active `(enabled_bits, location_bits)` `>>TURN` mask snapshot onto `turn_stack`.
    pub fn push_turn_state(&mut self) {
        self.turn_stack
            .push((self.enabled_bits, self.location_bits));
    }

    /// Pops and restores the most recently saved `>>TURN` mask snapshot from `turn_stack`.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] if `turn_stack` is empty.
    pub fn pop_turn_state(&mut self) -> Result<()> {
        let (enabled, location) =
            self.turn_stack
                .pop()
                .ok_or_else(|| CoblangError::InvalidDomainValue {
                    domain_type: "ExceptionRuntimeState",
                    value: String::from("empty turn_stack"),
                    reason: String::from("unbalanced >>POP TURN on empty turn stack"),
                })?;
        self.enabled_bits = enabled;
        self.location_bits = location;
        Ok(())
    }

    /// Applies `>>TURN selector CHECKING {ON [[WITH] LOCATION] | OFF}` across all matching [`EXCEPTION_CATALOG`] entries.
    ///
    /// # Arguments
    ///
    /// * `selector` - `EC-ALL`, category (`EC-BOUND`), or leaf (`EC-BOUND-SUBSCRIPT`).
    /// * `mode` - [`TurnCheckingMode`] (`Disabled`, `Enabled`, or `EnabledWithLocation`).
    pub fn apply_turn(&mut self, selector: ExceptionCode, mode: TurnCheckingMode) {
        for spec in &EXCEPTION_CATALOG {
            if spec.code.matches_selector(selector) {
                let id = spec.code.to_abi_id();
                let bit_mask = 1_u64 << (id % 64);
                let [e0, e1, e2] = &mut self.enabled_bits;
                let ew = match id / 64 {
                    0 => e0,
                    1 => e1,
                    _ => e2,
                };
                match mode {
                    TurnCheckingMode::Enabled | TurnCheckingMode::EnabledWithLocation => {
                        *ew |= bit_mask;
                    }
                    TurnCheckingMode::Disabled => *ew &= !bit_mask,
                }
                let [l0, l1, l2] = &mut self.location_bits;
                let lw = match id / 64 {
                    0 => l0,
                    1 => l1,
                    _ => l2,
                };
                match mode {
                    TurnCheckingMode::EnabledWithLocation => *lw |= bit_mask,
                    TurnCheckingMode::Enabled | TurnCheckingMode::Disabled => *lw &= !bit_mask,
                }
            }
        }
    }

    /// Enables or disables runtime checking for `code` (expanding category selectors).
    ///
    /// # Arguments
    ///
    /// * `code` - [`ExceptionCode`] condition or category selector to configure.
    /// * `enabled` - `true` to enable runtime checking; `false` to disable checking.
    pub fn set_enabled(&mut self, code: ExceptionCode, enabled: bool) {
        let mode = if enabled {
            TurnCheckingMode::Enabled
        } else {
            TurnCheckingMode::Disabled
        };
        self.apply_turn(code, mode);
    }

    /// Returns whether runtime checking is currently enabled for `code`.
    ///
    /// # Arguments
    ///
    /// * `code` - [`ExceptionCode`] condition to query.
    #[must_use]
    pub const fn is_enabled(&self, code: ExceptionCode) -> bool {
        let id = code.to_abi_id();
        let [w0, w1, w2] = self.enabled_bits;
        let word = match id / 64 {
            0 => w0,
            1 => w1,
            _ => w2,
        };
        (word & (1_u64 << (id % 64))) != 0
    }

    /// Returns whether `WITH LOCATION` provenance capture is currently enabled for `code`.
    ///
    /// # Arguments
    ///
    /// * `code` - [`ExceptionCode`] condition to query.
    #[must_use]
    pub const fn is_location_enabled(&self, code: ExceptionCode) -> bool {
        let id = code.to_abi_id();
        let [w0, w1, w2] = self.location_bits;
        let word = match id / 64 {
            0 => w0,
            1 => w1,
            _ => w2,
        };
        (word & (1_u64 << (id % 64))) != 0
    }

    /// Records a raised [`ExceptionRecord`] into `LAST EXCEPTION` verbatim.
    ///
    /// # Arguments
    ///
    /// * `record` - Structured [`ExceptionRecord`] snapshot.
    pub fn raise(&mut self, record: ExceptionRecord) {
        self.last_io_status = *b"00";
        self.last_record = Some(record);
    }

    /// Records `record` while eliding `record.location` unless [`Self::is_location_enabled`] holds for `record.code`.
    ///
    /// # Arguments
    ///
    /// * `record` - Candidate [`ExceptionRecord`] snapshot.
    pub fn raise_respecting_turn(&mut self, mut record: ExceptionRecord) {
        if !self.is_location_enabled(record.code) {
            record.location.clear();
        }
        self.last_io_status = *b"00";
        self.last_record = Some(record);
    }

    /// Records an `EC-I-O-*` exception together with its 2-character ASCII `FILE STATUS` code.
    ///
    /// # Arguments
    ///
    /// * `io_status` - Two-byte ASCII `FILE STATUS` (e.g. `*b"35"`, `*b"10"`, `*b"23"`).
    /// * `record` - Structured [`ExceptionRecord`] snapshot containing `file_name` and `statement`.
    pub fn raise_io(&mut self, io_status: [u8; 2], mut record: ExceptionRecord) {
        if !self.is_location_enabled(record.code) {
            record.location.clear();
        }
        self.last_io_status = io_status;
        self.last_record = Some(record);
    }

    /// Records an `EC-I-O-*` exception together with its 2-character ASCII `FILE STATUS` code,
    /// preserving `record.location` unconditionally for `FUNCTION EXCEPTION-LOCATION`.
    ///
    /// # Arguments
    ///
    /// * `io_status` - Two-byte ASCII `FILE STATUS` (e.g. `*b"35"`, `*b"10"`, `*b"23"`).
    /// * `record` - Structured [`ExceptionRecord`] snapshot containing `file_name`, `statement`, and `location`.
    pub fn raise_io_verbatim(&mut self, io_status: [u8; 2], record: ExceptionRecord) {
        self.last_io_status = io_status;
        self.last_record = Some(record);
    }

    /// Records `code` with minimal metadata when raised from compact runtime helpers.
    ///
    /// # Arguments
    ///
    /// * `code` - Raised [`ExceptionCode`].
    pub fn raise_code(&mut self, code: ExceptionCode) {
        self.last_io_status = *b"00";
        self.last_record = Some(ExceptionRecord {
            code,
            statement: String::new(),
            location: String::new(),
            file_name: String::new(),
        });
    }

    /// Returns a reference to the active [`ExceptionRecord`], if any.
    #[must_use]
    pub const fn last_record(&self) -> Option<&ExceptionRecord> {
        self.last_record.as_ref()
    }

    /// Returns the 2-byte ASCII `FILE STATUS` recorded for the active I/O exception (`*b"00"` otherwise).
    #[must_use]
    pub const fn last_io_status(&self) -> [u8; 2] {
        self.last_io_status
    }

    /// Formats `FUNCTION EXCEPTION-STATUS` (31 ASCII bytes; all spaces when no exception is active).
    #[must_use]
    pub fn exception_status_31(&self) -> [u8; 31] {
        self.last_record
            .as_ref()
            .map_or([b' '; 31], |rec| rec.code.status_buffer_31())
    }

    /// Formats `FUNCTION EXCEPTION-STATEMENT` (31 uppercase space-padded ASCII bytes).
    #[must_use]
    pub fn exception_statement_31(&self) -> [u8; 31] {
        self.last_record.as_ref().map_or([b' '; 31], |rec| {
            pad_ascii_31(rec.statement.to_ascii_uppercase().as_bytes())
        })
    }

    /// Returns raw `location` string (`""` when no exception or location is active).
    #[must_use]
    pub fn exception_location(&self) -> &str {
        self.last_record
            .as_ref()
            .map_or("", |rec| rec.location.as_str())
    }

    /// Returns ISO/IEC 1989:2023 `FUNCTION EXCEPTION-LOCATION` (`" "` single space when unset).
    #[must_use]
    pub fn format_exception_location_iso(&self) -> &str {
        let loc = self.exception_location();
        if loc.is_empty() { " " } else { loc }
    }

    /// Returns raw `file_name` string (`""` when no file exception is active).
    #[must_use]
    pub fn exception_file(&self) -> &str {
        self.last_record
            .as_ref()
            .map_or("", |rec| rec.file_name.as_str())
    }

    /// Formats ISO/IEC 1989:2023 `FUNCTION EXCEPTION-FILE` (`"00"` when no I/O exception is active,
    /// else `<2-char status><file-name>`).
    #[must_use]
    pub fn format_exception_file_iso(&self) -> String {
        if self.last_io_status == *b"00" {
            return String::from("00");
        }
        let status_str = String::from_utf8_lossy(&self.last_io_status);
        let file = self.exception_file();
        let mut out = String::with_capacity(2_usize.saturating_add(file.len()));
        out.push_str(&status_str);
        out.push_str(file);
        out
    }

    /// Enters a `DECLARATIVES` `USE` handler, raising `EC-FLOW-USE` if already inside a declarative.
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] after recording [`ExceptionCode::EcFlowUse`] on nested re-entry.
    pub fn enter_declarative(&mut self) -> Result<()> {
        match self.declarative_guard {
            DeclarativeGuardState::Idle => {
                self.declarative_guard = DeclarativeGuardState::InDeclarative;
                self.resume_target = ResumeTarget::Unset;
                Ok(())
            }
            DeclarativeGuardState::InDeclarative => {
                self.raise_code(ExceptionCode::EcFlowUse);
                Err(CoblangError::InvalidDomainValue {
                    domain_type: "DeclarativeGuardState",
                    value: String::from("InDeclarative"),
                    reason: String::from("recursive USE declarative invocation (EC-FLOW-USE)"),
                })
            }
        }
    }

    /// Records the [`ResumeTarget`] selected by a `RESUME` statement inside an active declarative.
    ///
    /// # Arguments
    ///
    /// * `target` - Chosen [`ResumeTarget`] (`NextStatement` or `ProcedureId`).
    ///
    /// # Errors
    ///
    /// Returns [`CoblangError::InvalidDomainValue`] after raising [`ExceptionCode::EcFlowUse`] when not inside a declarative.
    pub fn set_resume_target(&mut self, target: ResumeTarget) -> Result<()> {
        match self.declarative_guard {
            DeclarativeGuardState::InDeclarative => {
                self.resume_target = target;
                Ok(())
            }
            DeclarativeGuardState::Idle => {
                self.raise_code(ExceptionCode::EcFlowUse);
                Err(CoblangError::InvalidDomainValue {
                    domain_type: "ResumeTarget",
                    value: String::from("Idle"),
                    reason: String::from("RESUME executed outside active USE declarative"),
                })
            }
        }
    }

    /// Returns the [`ResumeTarget`] most recently selected in the active or just-completed declarative.
    #[must_use]
    pub const fn resume_target(&self) -> ResumeTarget {
        self.resume_target
    }

    /// Marks completion of the active `DECLARATIVES` `USE` handler.
    pub const fn leave_declarative(&mut self) {
        self.declarative_guard = DeclarativeGuardState::Idle;
    }

    /// Returns the current [`DeclarativeGuardState`].
    #[must_use]
    pub const fn declarative_guard(&self) -> DeclarativeGuardState {
        self.declarative_guard
    }
}

/// Compile-time `SOURCE-COMPUTER ... WITH DEBUGGING MODE` program attribute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProgramDebugMode {
    /// Compiled with `WITH DEBUGGING MODE` (`USE FOR DEBUGGING` sections compiled in).
    WithDebuggingMode,
    /// Compiled without `WITH DEBUGGING MODE`.
    WithoutDebuggingMode,
}

/// Runtime activation override for `USE FOR DEBUGGING` declaratives (`COB_SET_DEBUG`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DebugRuntimeSwitch {
    /// Follow the program's compile-time [`ProgramDebugMode`] (`COB_SET_DEBUG` unset).
    DefaultFromProgram,
    /// Explicitly enable runtime `USE FOR DEBUGGING` execution (`COB_SET_DEBUG=Y|1|ON|YES|TRUE`).
    ForceEnabled,
    /// Explicitly suppress runtime `USE FOR DEBUGGING` execution (`COB_SET_DEBUG=N|0|OFF|NO|FALSE`).
    ForceDisabled,
}

/// Parses a `COB_SET_DEBUG` environment string into [`DebugRuntimeSwitch`].
///
/// # Arguments
///
/// * `raw` - Raw environment variable string value.
#[must_use]
pub fn parse_cob_set_debug(raw: &str) -> DebugRuntimeSwitch {
    match raw.trim().to_ascii_uppercase().as_str() {
        "1" | "Y" | "YES" | "ON" | "TRUE" => DebugRuntimeSwitch::ForceEnabled,
        "0" | "N" | "NO" | "OFF" | "FALSE" => DebugRuntimeSwitch::ForceDisabled,
        _ => DebugRuntimeSwitch::DefaultFromProgram,
    }
}

/// NIST CCVS-85 `DEBUG-ITEM` special register state (`ANSI X3.23-1985` Debug Module).
///
/// Fixed layout prefix (`56` bytes before variable `DEBUG-CONTENTS`):
/// - `DEBUG-LINE` (`PIC X(6)`)
/// - `FILLER` (`PIC X VALUE SPACE`)
/// - `DEBUG-NAME` (`PIC X(30)`)
/// - `FILLER` (`PIC X VALUE SPACE`)
/// - `DEBUG-SUB-1` (`PIC S9999 SIGN IS LEADING SEPARATE` — 5 bytes)
/// - `FILLER` (`PIC X VALUE SPACE`)
/// - `DEBUG-SUB-2` (`PIC S9999 SIGN IS LEADING SEPARATE` — 5 bytes)
/// - `FILLER` (`PIC X VALUE SPACE`)
/// - `DEBUG-SUB-3` (`PIC S9999 SIGN IS LEADING SEPARATE` — 5 bytes)
/// - `FILLER` (`PIC X VALUE SPACE`)
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DebugItemState {
    /// `DEBUG-LINE` (`PIC X(6)`).
    pub debug_line: [u8; 6],
    /// `DEBUG-NAME` (`PIC X(30)`).
    pub debug_name: [u8; 30],
    /// Up to three signed 4-digit subscripts (`DEBUG-SUB-1..3`, `None` -> spaces).
    pub debug_subs: [Option<i16>; 3],
    /// Variable-length `DEBUG-CONTENTS` payload bytes.
    pub debug_contents: Vec<u8>,
    /// Runtime activation switch controlled by `COB_SET_DEBUG`.
    runtime_switch: DebugRuntimeSwitch,
}

impl Default for DebugItemState {
    /// Creates a space-initialized [`DebugItemState`].
    fn default() -> Self {
        Self::new()
    }
}

impl DebugItemState {
    /// Creates a space-initialized [`DebugItemState`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            debug_line: [b' '; 6],
            debug_name: [b' '; 30],
            debug_subs: [None; 3],
            debug_contents: Vec::new(),
            runtime_switch: DebugRuntimeSwitch::DefaultFromProgram,
        }
    }

    /// Resets all `DEBUG-ITEM` subfields to spaces and restores [`DebugRuntimeSwitch::DefaultFromProgram`].
    pub fn clear(&mut self) {
        self.debug_line = [b' '; 6];
        self.debug_name = [b' '; 30];
        self.debug_subs = [None; 3];
        self.debug_contents.clear();
        self.runtime_switch = DebugRuntimeSwitch::DefaultFromProgram;
    }

    /// Updates the runtime debugging switch (`COB_SET_DEBUG`).
    ///
    /// # Arguments
    ///
    /// * `switch` - Desired [`DebugRuntimeSwitch`] policy.
    pub const fn set_runtime_switch(&mut self, switch: DebugRuntimeSwitch) {
        self.runtime_switch = switch;
    }

    /// Returns the active [`DebugRuntimeSwitch`] policy.
    #[must_use]
    pub const fn runtime_switch(&self) -> DebugRuntimeSwitch {
        self.runtime_switch
    }

    /// Returns whether `USE FOR DEBUGGING` declaratives should execute for a program with `program_mode`.
    ///
    /// # Arguments
    ///
    /// * `program_mode` - Compile-time [`ProgramDebugMode`] of the executing program.
    #[must_use]
    pub const fn is_active_for_program(&self, program_mode: ProgramDebugMode) -> bool {
        match self.runtime_switch {
            DebugRuntimeSwitch::ForceEnabled => true,
            DebugRuntimeSwitch::ForceDisabled => false,
            DebugRuntimeSwitch::DefaultFromProgram => {
                matches!(program_mode, ProgramDebugMode::WithDebuggingMode)
            }
        }
    }

    /// Populates `DEBUG-ITEM` prior to invoking a `USE FOR DEBUGGING` declarative section.
    ///
    /// # Arguments
    ///
    /// * `line_str` - Source line number string (`DEBUG-LINE`).
    /// * `name` - Referenced identifier, file, or procedure name (`DEBUG-NAME`).
    /// * `subs` - Optional subscript values (`DEBUG-SUB-1..3`).
    /// * `contents` - `DEBUG-CONTENTS` payload (e.g. `"START PROGRAM"`, `"FALL THROUGH"`, or field bytes).
    pub fn populate(
        &mut self,
        line_str: &str,
        name: &str,
        subs: [Option<i16>; 3],
        contents: &[u8],
    ) {
        self.debug_line = [b' '; 6];
        for (d, &s) in self.debug_line.iter_mut().zip(line_str.as_bytes().iter()) {
            *d = s;
        }
        self.debug_name = [b' '; 30];
        for (d, &s) in self.debug_name.iter_mut().zip(name.as_bytes().iter()) {
            *d = s;
        }
        self.debug_subs = subs;
        self.debug_contents.clear();
        self.debug_contents.extend_from_slice(contents);
    }

    /// Writes the formatted `DEBUG-ITEM` record directly into `dst` (zero heap allocation),
    /// space-padding any trailing bytes beyond `56 + debug_contents.len()`.
    ///
    /// # Arguments
    ///
    /// * `dst` - Destination `DEBUG-ITEM` record slice (typically `>= 57` bytes).
    pub fn write_into_buffer(&self, dst: &mut [u8]) {
        dst.fill(b' ');
        let mut header = [b' '; DEBUG_ITEM_HEADER_LEN];
        for (d, &s) in header.iter_mut().zip(self.debug_line.iter()) {
            *d = s;
        }
        for (d, &s) in header.iter_mut().skip(7).zip(self.debug_name.iter()) {
            *d = s;
        }
        for (idx, sub_opt) in self.debug_subs.into_iter().enumerate() {
            let formatted = format_debug_sub(sub_opt);
            let offset = 38_usize.saturating_add(idx.saturating_mul(6));
            for (d, &s) in header.iter_mut().skip(offset).zip(formatted.iter()) {
                *d = s;
            }
        }
        for (d, &s) in dst.iter_mut().zip(header.iter()) {
            *d = s;
        }
        for (d, &s) in dst
            .iter_mut()
            .skip(DEBUG_ITEM_HEADER_LEN)
            .zip(self.debug_contents.iter())
        {
            *d = s;
        }
    }

    /// Materializes `DEBUG-ITEM` into a flat record of `56 + content_width` bytes.
    ///
    /// # Arguments
    ///
    /// * `content_width` - Declared byte width of `DEBUG-CONTENTS` (`>= 1` in `DEBUG-ITEM`).
    #[must_use]
    pub fn to_record_bytes(&self, content_width: usize) -> Vec<u8> {
        let mut buf = vec![b' '; DEBUG_ITEM_HEADER_LEN.saturating_add(content_width)];
        self.write_into_buffer(&mut buf);
        buf
    }
}

/// Formats one `DEBUG-SUB-n` (`PIC S9999 SIGN IS LEADING SEPARATE`, 5 bytes or spaces when `None`).
///
/// # Arguments
///
/// * `sub_opt` - Optional signed subscript (`-9999..=9999`).
#[must_use]
fn format_debug_sub(sub_opt: Option<i16>) -> [u8; 5] {
    let Some(val) = sub_opt else {
        return [b' '; 5];
    };
    let sign = if val < 0 { b'-' } else { b'+' };
    let mag = val.unsigned_abs().min(9999);
    [
        sign,
        b'0' + u8::try_from((mag / 1000) % 10).unwrap_or(0),
        b'0' + u8::try_from((mag / 100) % 10).unwrap_or(0),
        b'0' + u8::try_from((mag / 10) % 10).unwrap_or(0),
        b'0' + u8::try_from(mag % 10).unwrap_or(0),
    ]
}

/// Trigger origin for a `USE FOR DEBUGGING` declarative invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DebugTriggerKind {
    /// Initial entry to the first procedure of a program (`"START PROGRAM"`).
    StartProgram,
    /// Sequential fall-through into a monitored paragraph/section (`"FALL THROUGH"`).
    FallThrough,
    /// Out-of-line `PERFORM` entry (`"PERFORM LOOP"`).
    PerformLoop,
    /// Explicit `GO TO` / `ALTER` transfer (`" "` blank contents).
    GoToTransfer,
    /// Monitored data-item read/write reference (field value or `"<NULL>"`).
    DataReference,
    /// Monitored file connector `OPEN`/`CLOSE`/`READ`/`WRITE` operation.
    FileOperation,
}

impl DebugTriggerKind {
    /// Returns the static `DEBUG-CONTENTS` label for procedure-level triggers (`None` for data/file hooks).
    #[must_use]
    pub const fn static_contents_label(self) -> Option<&'static [u8]> {
        match self {
            Self::StartProgram => Some(b"START PROGRAM"),
            Self::FallThrough => Some(b"FALL THROUGH"),
            Self::PerformLoop => Some(b"PERFORM LOOP"),
            Self::GoToTransfer => Some(b""),
            Self::DataReference | Self::FileOperation => None,
        }
    }
}

/// Kind of execution event emitted under `READY TRACE` (`-ftrace` / `-ftraceall`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TraceItemKind {
    /// Module or alternate `ENTRY` point (`"Entry:"`).
    Entry,
    /// Subprogram exit (`"Exit:"`).
    Exit,
    /// `SECTION` header (`"Section:"`).
    Section,
    /// Paragraph header (`"Paragraph:"`).
    Paragraph,
    /// Executable COBOL verb under `-ftraceall` (`""`).
    Statement,
}

impl TraceItemKind {
    /// Returns the 11-character right-aligned prefix column used by `GnuCOBOL` trace output.
    #[must_use]
    pub const fn prefix_col_12(self) -> &'static str {
        match self {
            Self::Entry => "     Entry:",
            Self::Exit => "      Exit:",
            Self::Section => "   Section:",
            Self::Paragraph => " Paragraph:",
            Self::Statement => "           ",
        }
    }
}

/// Run-unit `READY TRACE` / `RESET TRACE` state and last-emitted source/program cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeTraceTracker {
    /// Whether `READY TRACE` (or `COB_SET_TRACE=Y`) is currently active.
    active: bool,
    /// Last source file header printed (`Source: '<file>'`).
    last_source: String,
    /// Last `Program-Id:` header printed.
    last_module: String,
    /// Last active 1-based line number recorded per `Program-Id` (`-ftrace` `Entry:`/`Exit:` carryover).
    module_lines: std::collections::BTreeMap<String, u32>,
}

impl Default for RuntimeTraceTracker {
    /// Creates an inactive [`RuntimeTraceTracker`].
    fn default() -> Self {
        Self::new()
    }
}

impl RuntimeTraceTracker {
    /// Creates a new inactive [`RuntimeTraceTracker`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            active: false,
            last_source: String::new(),
            last_module: String::new(),
            module_lines: std::collections::BTreeMap::new(),
        }
    }

    /// Resets `active` and clears cached `Source:` / `Program-Id:` headers.
    pub fn reset(&mut self) {
        self.active = false;
        self.last_source.clear();
        self.last_module.clear();
        self.module_lines.clear();
    }

    /// Enables runtime trace output (`READY TRACE` or `COB_SET_TRACE=Y`).
    pub const fn ready_trace(&mut self) {
        self.active = true;
    }

    /// Disables runtime trace output (`RESET TRACE`).
    pub const fn reset_trace(&mut self) {
        self.active = false;
    }

    /// Returns whether trace output is currently enabled.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.active
    }

    /// Formats a trace event if `self.active` is `true`, prepending `Source:` / `Program-Id:` headers on context change.
    ///
    /// When `line == 0` (used for `-ftrace` subprogram `Exit:` and fallthrough `Entry:` events where
    /// statement-level line tracking is inactive), reuses the module's last recorded procedure line.
    ///
    /// # Arguments
    ///
    /// * `source_file` - Source basename (e.g. `"caller.cob"`).
    /// * `module_id` - Active `PROGRAM-ID` (e.g. `"caller"`).
    /// * `kind` - [`TraceItemKind`] (`Entry`, `Exit`, `Section`, `Paragraph`, or `Statement`).
    /// * `item_name` - Procedure, entry, or statement verb name.
    /// * `line` - 1-based source line number (`0` to reuse the module's last recorded line).
    #[must_use]
    pub fn format_event(
        &mut self,
        source_file: &str,
        module_id: &str,
        kind: TraceItemKind,
        item_name: &str,
        line: u32,
    ) -> Option<String> {
        let eff_line = if line > 0 {
            let _ignored = self.module_lines.insert(String::from(module_id), line);
            line
        } else {
            self.module_lines.get(module_id).copied().unwrap_or(1)
        };
        if kind == TraceItemKind::Exit {
            let _ignored = self.module_lines.remove(module_id);
        }
        if !self.active {
            return None;
        }
        let mut out = String::with_capacity(96);
        if self.last_source != source_file {
            self.last_source.clear();
            self.last_source.push_str(source_file);
            self.last_module.clear();
            out.push_str("Source: '");
            out.push_str(source_file);
            out.push_str("'\n");
        }
        if self.last_module != module_id {
            self.last_module.clear();
            self.last_module.push_str(module_id);
            out.push_str("Program-Id:  ");
            out.push_str(module_id);
            out.push('\n');
        }
        let col12 = kind.prefix_col_12();
        let line_fmt =
            format!("Program-Id:  {module_id:<16}{col12} {item_name:<31} Line: {eff_line:>6}\n");
        out.push_str(&line_fmt);
        Some(out)
    }
}

/// Data section header category for `-fdump` runtime variable dumps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DumpSectionKind {
    /// `FILE` section.
    FileSection,
    /// `WORKING-STORAGE` section.
    WorkingStorage,
    /// `LOCAL-STORAGE` section.
    LocalStorage,
    /// `LINKAGE` section.
    Linkage,
}

impl DumpSectionKind {
    /// Returns the uppercase section banner printed in `-fdump` reports.
    #[must_use]
    pub const fn header_title(self) -> &'static str {
        match self {
            Self::FileSection => "FILE",
            Self::WorkingStorage => "WORKING-STORAGE",
            Self::LocalStorage => "LOCAL-STORAGE",
            Self::Linkage => "LINKAGE",
        }
    }

    /// Encodes `self` into a stable integer ABI code (`0..=3`).
    #[must_use]
    pub const fn to_abi_code(self) -> i64 {
        match self {
            Self::FileSection => 0,
            Self::WorkingStorage => 1,
            Self::LocalStorage => 2,
            Self::Linkage => 3,
        }
    }

    /// Decodes a `0..=3` ABI code into [`DumpSectionKind`].
    ///
    /// # Arguments
    ///
    /// * `code` - Numeric section code (`0..=3`).
    #[must_use]
    pub const fn from_abi_code(code: i64) -> Self {
        match code {
            0 => Self::FileSection,
            2 => Self::LocalStorage,
            3 => Self::Linkage,
            _ => Self::WorkingStorage,
        }
    }
}

/// Single formatted item row inside a `-fdump` section (supporting `<NULL> address` and `OCCURS` compression).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DumpItemRow {
    /// COBOL level number (`1..=49` or `77`).
    pub level: u8,
    /// Data-item name (e.g. `"A-TABLE"`, `"FLD-5-1"`).
    pub name: String,
    /// Optional 1-based subscript index when part of a single-dimensional `OCCURS` run.
    pub subscript: Option<u32>,
    /// Optional formatted value (`None` for non-null group headers, `Some("<NULL> address")` for unallocated `BASED`/`LINKAGE`).
    pub formatted_value: Option<String>,
}

/// Renders a `-fdump` section with `**********************` banner and `same as (...)` run-length compression.
///
/// # Arguments
///
/// * `section` - [`DumpSectionKind`] banner kind.
/// * `rows` - Ordered [`DumpItemRow`] slice.
#[must_use]
pub fn format_dump_section(section: DumpSectionKind, rows: &[DumpItemRow]) -> String {
    if rows.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    out.push_str(section.header_title());
    out.push_str("\n**********************\n");
    let mut idx = 0_usize;
    while let Some(row) = rows.get(idx) {
        if let (Some(sub_start), Some(val)) = (row.subscript, row.formatted_value.as_deref()) {
            let mut run_end_idx = idx;
            let mut last_sub = sub_start;
            while let Some(next_row) = rows.get(run_end_idx + 1) {
                if next_row.level == row.level
                    && next_row.name == row.name
                    && next_row.subscript == Some(last_sub + 1)
                    && next_row.formatted_value.as_deref() == Some(val)
                {
                    run_end_idx += 1;
                    last_sub += 1;
                } else {
                    break;
                }
            }
            out.push_str(&format_single_dump_row(
                row.level,
                &row.name,
                Some(sub_start),
                Some(val),
            ));
            if last_sub == sub_start + 1 {
                out.push_str(&format_same_as_line(
                    row.level,
                    &row.name,
                    &format!("({last_sub})"),
                    sub_start,
                ));
            } else if last_sub > sub_start + 1 {
                out.push_str(&format_same_as_line(
                    row.level,
                    &row.name,
                    &format!("({}..{last_sub})", sub_start + 1),
                    sub_start,
                ));
            }
            idx = run_end_idx + 1;
        } else {
            out.push_str(&format_single_dump_row(
                row.level,
                &row.name,
                row.subscript,
                row.formatted_value.as_deref(),
            ));
            idx += 1;
        }
    }
    out
}

/// Formats one indented `-fdump` item line (`"01        NAME.                          <NULL> address\n"` or `"  05      FLD                           'abc'\n"`).
///
/// # Arguments
///
/// * `level` - COBOL hierarchy level (`1..=49` or `77`).
/// * `name` - Data-item name.
/// * `sub` - Optional 1-based `OCCURS` subscript.
/// * `val_opt` - Optional formatted display value (`None` for group headers, `Some("<ABORTED>")` on unmapped memory).
#[must_use]
fn format_single_dump_row(
    level: u8,
    name: &str,
    sub: Option<u32>,
    val_opt: Option<&str>,
) -> String {
    let indent = dump_level_indent(level);
    let lvl_col = format!("{indent}{level:02}");
    let sub_suffix = sub.map_or_else(String::new, |s| format!(" ({s})"));
    match val_opt {
        None => format!("{lvl_col:<10}{name}{sub_suffix}.\n"),
        Some("<NULL> address") => {
            let lhs = format!("{lvl_col:<10}{name}{sub_suffix}.");
            if lhs.len() < 41 {
                format!("{lhs:<41}<NULL> address\n")
            } else {
                format!("{lhs} <NULL> address\n")
            }
        }
        Some("<ABORTED>") => {
            let lhs = format!("{lvl_col:<10}{name}{sub_suffix}");
            format!("{lhs:<41}\n >>>> Dump of {name} aborted! <<<< !!\n**********************\n")
        }
        Some(v) => {
            let lhs = format!("{lvl_col:<10}{name}{sub_suffix}");
            if lhs.len() < 41 {
                format!("{lhs:<41}{v}\n")
            } else {
                format!("{lhs} {v}\n")
            }
        }
    }
}

/// Formats a compressed `"same as (k)"` line for consecutive identical `OCCURS` occurrences.
///
/// # Arguments
///
/// * `level` - COBOL hierarchy level.
/// * `name` - Data-item name.
/// * `range_label` - Parenthesized subscript or range label (`"(2)"` or `"(2..5)"`).
/// * `ref_sub` - Reference 1-based subscript `k`.
#[must_use]
fn format_same_as_line(level: u8, name: &str, range_label: &str, ref_sub: u32) -> String {
    let indent = dump_level_indent(level);
    let lvl_col = format!("{indent}{level:02}");
    format!("{lvl_col:<10}{name} {range_label} same as ({ref_sub})\n")
}

/// Computes leading indentation spaces for a COBOL level number in `-fdump`.
///
/// # Arguments
///
/// * `level` - COBOL hierarchy level (`1..=49` or `77`).
#[must_use]
const fn dump_level_indent(level: u8) -> &'static str {
    if level == 1 || level == 77 {
        ""
    } else if level == 2 {
        " "
    } else if level <= 5 {
        "  "
    } else if level <= 10 {
        "     "
    } else {
        "       "
    }
}

/// Output routing target resolved from `COB_DUMP_FILE` on abnormal runtime termination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DumpDestination {
    /// `COB_DUMP_FILE=NONE` disables module variable dump output.
    Disabled,
    /// Empty or unset `COB_DUMP_FILE` writes module dump output directly to `stderr`.
    Stderr,
    /// Non-empty `COB_DUMP_FILE` path writes dump report to file and logs `"dump written to <path>"` on `stderr`.
    File(String),
}

/// Resolves `COB_DUMP_FILE` environment variable text into a [`DumpDestination`].
///
/// # Arguments
///
/// * `cob_dump_file` - Optional `COB_DUMP_FILE` value.
#[must_use]
pub fn resolve_dump_destination(cob_dump_file: Option<&str>) -> DumpDestination {
    let Some(raw) = cob_dump_file.map(str::trim) else {
        return DumpDestination::Stderr;
    };
    if raw.is_empty() {
        DumpDestination::Stderr
    } else if raw.eq_ignore_ascii_case("NONE") {
        DumpDestination::Disabled
    } else {
        DumpDestination::File(String::from(raw))
    }
}

/// Formats printable ASCII `bytes` in quoted 56-character `-fdump` continuation lines.
///
/// # Arguments
///
/// * `bytes` - Printable ASCII slice (`0x20..=0x7E`).
#[must_use]
fn format_quoted_dump_chunks(bytes: &[u8]) -> String {
    use core::fmt::Write as _;
    let mut out = String::new();
    let mut offset = 0_usize;
    while offset < bytes.len() {
        let end = (offset + 56).min(bytes.len());
        let chunk = bytes.get(offset..end).unwrap_or(&[]);
        if offset == 0 {
            out.push('\'');
        } else {
            let pos1 = offset + 1;
            let _ignored = write!(out, "\n{pos1:>40}:'");
        }
        for &b in chunk {
            out.push(char::from(b));
        }
        out.push('\'');
        offset = end;
    }
    out
}

/// Formats raw alphanumeric/numeric bytes into `GnuCOBOL` `-fdump` display notation
/// (`ALL SPACES`, `ALL ZEROES`, `ALL LOW-VALUES`, `ALL HIGH-VALUES`, `'text'`, or `0x...` hex).
///
/// # Arguments
///
/// * `bytes` - Raw storage slice.
#[must_use]
pub fn format_dump_raw_bytes(bytes: &[u8]) -> String {
    use core::fmt::Write as _;
    if bytes.is_empty() {
        return String::from("''");
    }
    if bytes.len() > 1 && bytes.iter().all(|&b| b == b' ') {
        return String::from("ALL SPACES");
    }
    if bytes.len() > 1 && bytes.iter().all(|&b| b == b'0') {
        return String::from("ALL ZEROES");
    }
    if bytes.iter().all(|&b| b == 0) {
        return if bytes.len() > 1 {
            String::from("ALL LOW-VALUES")
        } else {
            String::from("LOW-VALUE")
        };
    }
    if bytes.iter().all(|&b| b == 0xFF) {
        return if bytes.len() > 1 {
            String::from("ALL HIGH-VALUES")
        } else {
            String::from("HIGH-VALUE")
        };
    }
    if bytes.iter().all(|&b| (0x20..=0x7E).contains(&b)) {
        return format_quoted_dump_chunks(bytes);
    }
    let non_nul_len = bytes.iter().rposition(|&b| b != 0).map_or(0, |idx| idx + 1);
    if bytes.len() - non_nul_len >= 2 {
        let prefix = bytes.get(..non_nul_len).unwrap_or(&[]);
        if prefix.iter().all(|&b| (0x20..=0x7E).contains(&b)) {
            let mut out = format_quoted_dump_chunks(prefix);
            out.push_str("\n                                  trailing LOW-VALUES");
            return out;
        }
    }
    let mut hex = String::with_capacity(2 + bytes.len() * 2);
    hex.push_str("0x");
    for &b in bytes {
        let _ignored = write!(hex, "{b:02x}");
    }
    hex
}

/// Captured call-stack frame rendered by `COB_STACKTRACE` and `-fdump` module headers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DumpStackFrame {
    /// Active module / `PROGRAM-ID` name (e.g. `"sub1"`).
    pub module_name: String,
    /// Entry label name (e.g. `"sub1"`).
    pub entry_name: String,
    /// Source file of the entry point (e.g. `"prog.cob"`).
    pub entry_file: String,
    /// 1-based line number of the entry point.
    pub entry_line: u32,
    /// Last executed COBOL verb in this frame (e.g. `"MOVE"`, `"CALL"`).
    pub last_verb: String,
    /// Inner-to-outer `(procedure_label, source_file, line)` chain inside this frame.
    pub locations: Vec<(String, String, u32)>,
}

/// Pre-rendered section rows for a single module in a `-fdump` report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedModuleDump {
    /// Module `PROGRAM-ID` / `ENTRY` identifier.
    pub program_id: String,
    /// Source filename (e.g. `"prog.cob"`).
    pub source_file: String,
    /// Compile timestamp label (e.g. `"Jan 25 2002 12:00:00"`).
    pub compile_time: String,
    /// Ordered `(section_kind, rows)` pairs to render.
    pub sections: Vec<(DumpSectionKind, Vec<DumpItemRow>)>,
}

/// Formats `frames` (ordered outer-to-inner, printed inner-to-outer) into a `GnuCOBOL` stack trace block.
///
/// # Arguments
///
/// * `frames` - Outer-to-inner active call frames.
/// * `started_by` - Root program name for `" Started by <name>"`.
#[must_use]
pub fn format_cob_stacktrace(frames: &[DumpStackFrame], started_by: &str) -> String {
    use core::fmt::Write as _;
    if frames.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    for frame in frames.iter().rev() {
        let verb = if frame.last_verb.is_empty() {
            "STATEMENT"
        } else {
            frame.last_verb.as_str()
        };
        if let [(proc_lbl, file, line)] = frame.locations.as_slice()
            && proc_lbl.is_empty()
        {
            let _ignored = writeln!(
                out,
                " Last statement of \"{}\" was {verb} at line {line} of {file}",
                frame.module_name
            );
        } else {
            let _ignored = writeln!(
                out,
                " Last statement of \"{}\" was {verb}",
                frame.module_name
            );
            for (proc_lbl, file, line) in &frame.locations {
                if file.is_empty() {
                    continue;
                }
                if proc_lbl.is_empty() {
                    let _ignored = writeln!(out, "\tat {file}:{line}");
                } else {
                    let _ignored = writeln!(out, "\t{proc_lbl} at {file}:{line}");
                }
            }
        }
        let ent = if frame.entry_name.is_empty() {
            frame.module_name.as_str()
        } else {
            frame.entry_name.as_str()
        };
        let _ignored = writeln!(
            out,
            "\tENTRY {ent} at {}:{}",
            frame.entry_file, frame.entry_line
        );
    }
    let root = if started_by.is_empty() {
        frames.first().map_or("prog", |f| f.module_name.as_str())
    } else {
        started_by
    };
    let _ignored = writeln!(out, " Started by {root}");
    out
}

/// Formats a complete `-fdump` module report combining `reason`, `stacktrace`, and module variable sections.
///
/// # Arguments
///
/// * `reason` - Human-readable abort cause (`"unhandled fatal exception code: ..."`).
/// * `stacktrace` - Pre-formatted [`format_cob_stacktrace`] text.
/// * `modules` - Inner-to-outer [`RenderedModuleDump`] slice.
#[must_use]
pub fn format_module_dump_report(
    reason: &str,
    stacktrace: &str,
    modules: &[RenderedModuleDump],
) -> String {
    use core::fmt::Write as _;
    let mut out = format!("\nModule dump due to {reason}\n\n");
    if !stacktrace.is_empty() {
        out.push_str(stacktrace);
        out.push('\n');
    }
    for m in modules {
        let _ignored = writeln!(
            out,
            "Dump Program-Id {} from {} compiled {}\n",
            m.program_id, m.source_file, m.compile_time
        );
        for (sec_kind, rows) in &m.sections {
            let rendered = format_dump_section(*sec_kind, rows);
            if !rendered.is_empty() {
                out.push_str(&rendered);
                out.push('\n');
            }
        }
        let _ignored = writeln!(
            out,
            "END OF DUMP - {}\n**********************\n",
            m.program_id
        );
    }
    out
}

/// Typed storage formatting descriptor for `GnuCOBOL`-compatible `-fdump` variable output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DumpValueSpec {
    /// Legacy raw `0x...` hex fallback (`kind_tag == 0` for unannotated callers).
    LegacyRaw {
        /// Whether this entry is a group header.
        is_group: bool,
    },
    /// Group header (`"."` when non-null, `"."` + `<NULL> address` when null).
    Group,
    /// Elementary alphanumeric / edited / raw item.
    Alphanumeric,
    /// Elementary `USAGE DISPLAY` zoned decimal item.
    ZonedDecimal {
        /// Total declared decimal digits (`1..=38`).
        digits: u8,
        /// Fractional decimal digits (`0..=digits`).
        scale: u8,
        /// Whether declared `SIGNED` (`PIC S9...`).
        signed: bool,
        /// `SIGN IS LEADING` flag.
        leading_sign: bool,
        /// `SIGN IS SEPARATE` flag.
        separate_sign: bool,
    },
    /// Elementary `COMP-3` / `COMP-6` packed BCD item.
    PackedDecimal {
        /// Total declared decimal digits (`1..=38`).
        digits: u8,
        /// Fractional decimal digits (`0..=digits`).
        scale: u8,
        /// Whether declared `SIGNED` (`PIC S9...`).
        signed: bool,
        /// `true` for unsigned nibble-only `COMP-6`.
        comp6: bool,
    },
    /// Elementary `BINARY` / `COMP` / `COMP-4` / `COMP-5` / `COMP-X` integer item.
    BinaryInt {
        /// Declared display digit width (`1..=38`).
        digits: u8,
        /// Fractional decimal digits (`0..=digits`).
        scale: u8,
        /// Whether declared `SIGNED` (`PIC S9...`).
        signed: bool,
        /// `true` when stored big-endian (`COMP` / `COMP-4` / `COMP-X`).
        big_endian: bool,
    },
    /// Native pointer / `PROGRAM-POINTER` / `INDEX` slot (`4` bytes = `0x00000000` on `wasm32`, `8` bytes = `0x0000000000000000` on 64-bit).
    Pointer,
}

impl DumpValueSpec {
    /// Returns `true` when `self` represents a group header.
    #[must_use]
    pub const fn is_group(self) -> bool {
        match self {
            Self::LegacyRaw { is_group } => is_group,
            Self::Group => true,
            Self::Alphanumeric
            | Self::ZonedDecimal { .. }
            | Self::PackedDecimal { .. }
            | Self::BinaryInt { .. }
            | Self::Pointer => false,
        }
    }

    /// Packs `(level, self)` into the 64-bit `s2` word of `__M13_RT__:DUMP:VAR`.
    ///
    /// # Arguments
    ///
    /// * `level` - COBOL hierarchy level (`1..=49` or `77`).
    #[must_use]
    pub const fn to_packed_bits(self, level: u8) -> i64 {
        let base = (level as i64) & 0x7F;
        match self {
            Self::LegacyRaw { is_group } => base | ((is_group as i64) << 8),
            Self::Group => base | (1 << 8) | (1 << 9),
            Self::Alphanumeric => base | (2 << 9),
            Self::ZonedDecimal {
                digits,
                scale,
                signed,
                leading_sign,
                separate_sign,
            } => {
                base | (3 << 9)
                    | ((digits as i64) << 12)
                    | ((scale as i64) << 20)
                    | ((signed as i64) << 28)
                    | ((leading_sign as i64) << 29)
                    | ((separate_sign as i64) << 30)
            }
            Self::PackedDecimal {
                digits,
                scale,
                signed,
                comp6,
            } => {
                base | (4 << 9)
                    | ((digits as i64) << 12)
                    | ((scale as i64) << 20)
                    | ((signed as i64) << 28)
                    | ((comp6 as i64) << 29)
            }
            Self::BinaryInt {
                digits,
                scale,
                signed,
                big_endian,
            } => {
                base | (5 << 9)
                    | ((digits as i64) << 12)
                    | ((scale as i64) << 20)
                    | ((signed as i64) << 28)
                    | ((big_endian as i64) << 29)
            }
            Self::Pointer => base | (6 << 9),
        }
    }

    /// Unpacks `(level, DumpValueSpec)` from a 64-bit `s2` word produced by [`Self::to_packed_bits`].
    ///
    /// # Arguments
    ///
    /// * `bits` - Packed 64-bit `s2` descriptor word.
    #[must_use]
    pub fn from_packed_bits(bits: i64) -> (u8, Self) {
        let level = u8::try_from(bits & 0x7F).unwrap_or(1);
        let is_grp = (bits & 0x100) != 0;
        let tag = (bits >> 9) & 0x7;
        let digits = u8::try_from((bits >> 12) & 0xFF).unwrap_or(1);
        let scale = u8::try_from((bits >> 20) & 0xFF).unwrap_or(0);
        let signed = ((bits >> 28) & 1) != 0;
        let flag_a = ((bits >> 29) & 1) != 0;
        let flag_b = ((bits >> 30) & 1) != 0;
        let spec = match tag {
            1 => Self::Group,
            2 => Self::Alphanumeric,
            3 => Self::ZonedDecimal {
                digits,
                scale,
                signed,
                leading_sign: flag_a,
                separate_sign: flag_b,
            },
            4 => Self::PackedDecimal {
                digits,
                scale,
                signed,
                comp6: flag_a,
            },
            5 => Self::BinaryInt {
                digits,
                scale,
                signed,
                big_endian: flag_a,
            },
            6 => Self::Pointer,
            _ => Self::LegacyRaw { is_group: is_grp },
        };
        (level, spec)
    }
}

/// Multi-dimensional `-fdump` row supporting group vs elementary `<NULL> address` punctuation and N-D `same as (...)` compression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DumpRichRow {
    /// COBOL hierarchy level (`1..=49` or `77`).
    pub level: u8,
    /// Data-item display name (`"FILLER"` when unnamed).
    pub name: String,
    /// Whether this item is a group header (`"."` suffix).
    pub is_group: bool,
    /// 1-based `OCCURS` subscripts from outermost to innermost (`[]`, `[1]`, `[1, 2]`).
    pub subscripts: Vec<u32>,
    /// Formatted value (`None` for non-null groups, `Some("<NULL> address")`, `Some("<ABORTED>")`, or display text).
    pub formatted_value: Option<String>,
}

/// Named `-fdump` section block (`FD <name>`, `WORKING-STORAGE`, `LOCAL-STORAGE`, or `LINKAGE`) inside [`RenderedRichModuleDump`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DumpSectionBlock {
    /// Banner title (`"FD FLATFILE"`, `"WORKING-STORAGE"`, `"LOCAL-STORAGE"`, `"LINKAGE"`).
    pub header_title: String,
    /// Optional status preamble printed immediately after `**********************\n` (e.g. `FD` open/status lines).
    pub preamble: String,
    /// Ordered item rows for this section block.
    pub rows: Vec<DumpRichRow>,
}

/// Pre-rendered module blocks for [`format_rich_module_dump_report`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedRichModuleDump {
    /// Module `PROGRAM-ID` / `ENTRY` identifier.
    pub program_id: String,
    /// Source filename (e.g. `"prog.cob"`).
    pub source_file: String,
    /// Compile timestamp label.
    pub compile_time: String,
    /// Ordered [`DumpSectionBlock`]s (`FD`s, `WORKING-STORAGE`, `LOCAL-STORAGE`, `LINKAGE`).
    pub blocks: Vec<DumpSectionBlock>,
}

/// Formats `bytes` according to `spec` using `GnuCOBOL` `-fdump` numeric, figurative, quoted, escaped, and hex-ruler rules.
///
/// # Arguments
///
/// * `bytes` - Live storage bytes of the item.
/// * `spec` - [`DumpValueSpec`] describing the item's storage representation.
#[must_use]
pub fn format_dump_typed_bytes(bytes: &[u8], spec: DumpValueSpec) -> Option<String> {
    match spec {
        DumpValueSpec::LegacyRaw { is_group: true } | DumpValueSpec::Group => None,
        DumpValueSpec::LegacyRaw { is_group: false } => Some(format_dump_raw_bytes(bytes)),
        DumpValueSpec::Alphanumeric => Some(format_gnu_dump_alphanumeric(bytes)),
        DumpValueSpec::ZonedDecimal {
            digits,
            scale,
            signed,
            leading_sign,
            separate_sign,
        } => Some(
            try_format_dump_zoned(
                bytes,
                digits,
                scale,
                DumpSignedness::from_signed(signed),
                ZonedSignPosition::from_leading(leading_sign),
                separate_sign,
            )
            .unwrap_or_else(|| format_gnu_dump_alphanumeric(bytes)),
        ),
        DumpValueSpec::PackedDecimal {
            digits,
            scale,
            signed,
            comp6,
        } => Some(
            try_format_dump_packed(
                bytes,
                digits,
                scale,
                DumpSignedness::from_signed(signed),
                comp6,
            )
            .unwrap_or_else(|| format_gnu_dump_alphanumeric(bytes)),
        ),
        DumpValueSpec::BinaryInt {
            digits,
            scale,
            signed,
            big_endian,
        } => Some(format_dump_binary(
            bytes,
            digits,
            scale,
            DumpSignedness::from_signed(signed),
            big_endian,
        )),
        DumpValueSpec::Pointer => Some(format_dump_pointer_bytes(bytes)),
    }
}

/// Formats a `4`-byte (`wasm32` `ILP32`) or `8`-byte (`64`-bit) little/big-endian pointer buffer as `0x...` hex.
///
/// # Arguments
///
/// * `bytes` - Live `4`-byte or `8`-byte pointer storage slice.
#[must_use]
fn format_dump_pointer_bytes(bytes: &[u8]) -> String {
    <[u8; 4]>::try_from(bytes).map_or_else(
        |_| {
            <[u8; 8]>::try_from(bytes).map_or_else(
                |_| format_dump_raw_bytes(bytes),
                |arr8| format!(" 0x{:016x}", u64::from_ne_bytes(arr8)),
            )
        },
        |arr4| format!(" 0x{:08x}", u32::from_ne_bytes(arr4)),
    )
}

/// Whether a `-fdump` numeric item was declared with a signed `PICTURE` (`S`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DumpSignedness {
    /// Unsigned numeric item (`PIC 9(...)`).
    Unsigned,
    /// Signed numeric item (`PIC S9(...)`).
    Signed,
}

impl DumpSignedness {
    /// Classifies a boolean `signed` descriptor flag into [`DumpSignedness`].
    ///
    /// # Arguments
    ///
    /// * `signed` - `true` when the item is declared `SIGNED`.
    #[must_use]
    const fn from_signed(signed: bool) -> Self {
        if signed { Self::Signed } else { Self::Unsigned }
    }

    /// Returns `true` when [`Self::Signed`].
    #[must_use]
    const fn is_signed(self) -> bool {
        matches!(self, Self::Signed)
    }
}

/// Sign position (`LEADING` vs `TRAILING`) on a zoned `USAGE DISPLAY` `-fdump` item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ZonedSignPosition {
    /// `SIGN IS TRAILING` (default).
    Trailing,
    /// `SIGN IS LEADING`.
    Leading,
}

impl ZonedSignPosition {
    /// Classifies a boolean `leading_sign` descriptor flag into [`ZonedSignPosition`].
    ///
    /// # Arguments
    ///
    /// * `leading_sign` - `true` when `SIGN IS LEADING`.
    #[must_use]
    const fn from_leading(leading_sign: bool) -> Self {
        if leading_sign {
            Self::Leading
        } else {
            Self::Trailing
        }
    }

    /// Returns `true` when [`Self::Leading`].
    #[must_use]
    const fn is_leading(self) -> bool {
        matches!(self, Self::Leading)
    }
}

/// Formats a decimal digit string with `GnuCOBOL` `-fdump` sign column (`'-'`, `'+'`, or `' '`) and optional `'.'` scale point.
///
/// # Arguments
///
/// * `digits_ascii` - Zero-padded ASCII digit slice of length `digits`.
/// * `scale` - Fractional digit count (`0..=digits.len()`).
/// * `signedness` - Whether the field is declared `SIGNED`.
/// * `is_neg` - Whether the decoded value is strictly negative (`< 0`).
#[must_use]
fn format_dump_fixed_digits(
    digits_ascii: &[u8],
    scale: usize,
    signedness: DumpSignedness,
    is_neg: bool,
) -> String {
    let any_nonzero = digits_ascii.iter().any(|&d| d != b'0');
    let eff_scale = scale.min(digits_ascii.len());
    let split_at = digits_ascii.len() - eff_scale;
    let mut out = String::with_capacity(digits_ascii.len() + 3);
    out.push(' ');
    if signedness.is_signed() {
        out.push(if is_neg && any_nonzero { '-' } else { '+' });
    }
    for &b in digits_ascii.get(..split_at).unwrap_or(&[]) {
        out.push(char::from(b));
    }
    if eff_scale > 0 {
        out.push('.');
        for &b in digits_ascii.get(split_at..).unwrap_or(&[]) {
            out.push(char::from(b));
        }
    }
    out
}

/// Decodes a single ASCII/overpunch sign byte into `(ascii_digit, is_negative)`.
///
/// # Arguments
///
/// * `b` - Raw sign-bearing byte in a `USAGE DISPLAY` field.
#[must_use]
const fn decode_zoned_sign_byte(b: u8) -> Option<(u8, bool)> {
    match b {
        b'0'..=b'9' => Some((b, false)),
        b'{' | b'@' => Some((b'0', false)),
        b'A'..=b'I' => Some((b'1' + (b - b'A'), false)),
        b'}' => Some((b'0', true)),
        b'J'..=b'R' => Some((b'1' + (b - b'J'), true)),
        b'p'..=b'y' => Some((b'0' + (b - b'p'), true)),
        _ => None,
    }
}

/// Attempts to format a `USAGE DISPLAY` zoned decimal field, returning `None` when bytes contain non-numeric data.
///
/// # Arguments
///
/// * `bytes` - Raw storage slice.
/// * `digits` - Declared decimal digit count.
/// * `scale` - Fractional digit count.
/// * `signedness` - Whether declared `SIGNED`.
/// * `sign_pos` - `SIGN IS LEADING` vs `SIGN IS TRAILING`.
/// * `separate_sign` - `SIGN IS SEPARATE` flag.
#[must_use]
fn try_format_dump_zoned(
    bytes: &[u8],
    digits: u8,
    scale: u8,
    signedness: DumpSignedness,
    sign_pos: ZonedSignPosition,
    separate_sign: bool,
) -> Option<String> {
    let signed = signedness.is_signed();
    let leading_sign = sign_pos.is_leading();
    let mut out_digits = Vec::with_capacity(bytes.len());
    let mut is_neg = false;
    if signed && separate_sign {
        let (sign_b, body) = if leading_sign {
            let (&first, rest) = bytes.split_first()?;
            (first, rest)
        } else {
            let (&last, rest) = bytes.split_last()?;
            (last, rest)
        };
        is_neg = match sign_b {
            b'-' => true,
            b'+' | b' ' => false,
            _ => return None,
        };
        if body.is_empty() {
            return None;
        }
        for &b in body {
            if !b.is_ascii_digit() {
                return None;
            }
            out_digits.push(b);
        }
    } else {
        if bytes.is_empty() {
            return None;
        }
        let sign_idx = if leading_sign { 0 } else { bytes.len() - 1 };
        for (i, &b) in bytes.iter().enumerate() {
            if signed && i == sign_idx {
                let (d, neg) = decode_zoned_sign_byte(b)?;
                is_neg = neg;
                out_digits.push(d);
            } else if b.is_ascii_digit() {
                out_digits.push(b);
            } else {
                return None;
            }
        }
    }
    let want = usize::from(digits).max(out_digits.len());
    while out_digits.len() < want {
        out_digits.insert(0, b'0');
    }
    Some(format_dump_fixed_digits(
        &out_digits,
        usize::from(scale),
        signedness,
        is_neg,
    ))
}

/// Attempts to format a `COMP-3` / `COMP-6` BCD field, returning `None` when any digit nibble exceeds `9`.
///
/// # Arguments
///
/// * `bytes` - Raw packed storage slice.
/// * `digits` - Declared decimal digit count.
/// * `scale` - Fractional digit count.
/// * `signedness` - Whether declared `SIGNED`.
/// * `comp6` - `true` for unsigned `COMP-6`.
#[must_use]
fn try_format_dump_packed(
    bytes: &[u8],
    digits: u8,
    scale: u8,
    signedness: DumpSignedness,
    comp6: bool,
) -> Option<String> {
    let signed = signedness.is_signed();
    let (&last, prefix) = bytes.split_last()?;
    let mut nibs = Vec::with_capacity(bytes.len() * 2);
    for &b in prefix {
        let hi = b >> 4;
        let lo = b & 0x0F;
        if hi > 9 || lo > 9 {
            return None;
        }
        nibs.push(b'0' + hi);
        nibs.push(b'0' + lo);
    }
    let hi_last = last >> 4;
    let lo_last = last & 0x0F;
    let is_neg = if comp6 {
        if hi_last > 9 || lo_last > 9 {
            return None;
        }
        nibs.push(b'0' + hi_last);
        nibs.push(b'0' + lo_last);
        false
    } else {
        if hi_last > 9 {
            return None;
        }
        nibs.push(b'0' + hi_last);
        signed && matches!(lo_last, 0x0B | 0x0D)
    };
    let want = usize::from(digits);
    let start = nibs.len().saturating_sub(want);
    let mut trimmed = nibs.get(start..).unwrap_or(&nibs).to_vec();
    while trimmed.len() < want {
        trimmed.insert(0, b'0');
    }
    Some(format_dump_fixed_digits(
        &trimmed,
        usize::from(scale),
        signedness,
        is_neg,
    ))
}

/// Formats a `1..=16`-byte binary integer (`BINARY`, `COMP`, `COMP-4`, `COMP-5`, `COMP-X`) for `-fdump`.
///
/// # Arguments
///
/// * `bytes` - Raw integer bytes.
/// * `digits` - Declared decimal digit width.
/// * `scale` - Fractional digit count.
/// * `signedness` - Whether declared `SIGNED`.
/// * `big_endian` - `true` for big-endian storage (`COMP` / `COMP-4` / `COMP-X`).
#[must_use]
fn format_dump_binary(
    bytes: &[u8],
    digits: u8,
    scale: u8,
    signedness: DumpSignedness,
    big_endian: bool,
) -> String {
    let signed = signedness.is_signed();
    if bytes.is_empty() || bytes.len() > 16 {
        return format_gnu_dump_alphanumeric(bytes);
    }
    let is_neg_ones_comp =
        big_endian && signed && bytes.len() > 8 && bytes.first().is_some_and(|b| (b & 0x80) != 0);
    let (mag, is_neg) = if is_neg_ones_comp {
        let mut acc = 0_u128;
        for &b in bytes {
            acc = (acc << 8) | u128::from(!b);
        }
        (acc, acc != 0)
    } else if signed {
        let msb_neg = if big_endian {
            bytes.first().is_some_and(|b| (b & 0x80) != 0)
        } else {
            bytes.last().is_some_and(|b| (b & 0x80) != 0)
        };
        let mut acc = if msb_neg { u128::MAX } else { 0_u128 };
        if big_endian {
            for &b in bytes {
                acc = (acc << 8) | u128::from(b);
            }
        } else {
            for &b in bytes.iter().rev() {
                acc = (acc << 8) | u128::from(b);
            }
        }
        let v = i128::from_ne_bytes(acc.to_ne_bytes());
        (v.unsigned_abs(), v < 0)
    } else {
        let mut acc = 0_u128;
        if big_endian {
            for &b in bytes {
                acc = (acc << 8) | u128::from(b);
            }
        } else {
            for &b in bytes.iter().rev() {
                acc = (acc << 8) | u128::from(b);
            }
        }
        (acc, false)
    };
    let dec_str = mag.to_string();
    let dec_b = dec_str.as_bytes();
    let want = usize::from(digits).max(1);
    let mut padded = Vec::with_capacity(want.max(dec_b.len()));
    if dec_b.len() < want {
        padded.resize(want - dec_b.len(), b'0');
        padded.extend_from_slice(dec_b);
    } else {
        let keep_from = dec_b.len() - want;
        padded.extend_from_slice(dec_b.get(keep_from..).unwrap_or(dec_b));
    }
    format_dump_fixed_digits(&padded, usize::from(scale), signedness, is_neg)
}

/// Formats printable ASCII `bytes` in `GnuCOBOL` 57-character quoted `-fdump` chunks (`57:'...'`).
///
/// # Arguments
///
/// * `bytes` - Printable ASCII slice (`0x20..=0x7E`).
#[must_use]
fn format_gnu_quoted_chunks(bytes: &[u8]) -> String {
    use core::fmt::Write as _;
    let mut out = String::new();
    let mut offset = 0_usize;
    while offset < bytes.len() {
        let end = (offset + 57).min(bytes.len());
        let chunk = bytes.get(offset..end).unwrap_or(&[]);
        if offset == 0 {
            out.push('\'');
        } else {
            let _ignored = write!(out, "\n{offset:>40}:'");
        }
        for &b in chunk {
            out.push(char::from(b));
        }
        out.push('\'');
        offset = end;
    }
    out
}

/// Formats escapable ASCII + `{NUL, TAB, LF, CR}` bytes in `GnuCOBOL` 57-column unquoted backslash notation.
///
/// # Arguments
///
/// * `bytes` - Non-empty byte slice containing only `{0x00, 0x09, 0x0A, 0x0D, 0x20..=0x7E}`.
#[must_use]
fn format_gnu_escaped_chunks(bytes: &[u8]) -> String {
    use core::fmt::Write as _;
    let mut out = String::new();
    let mut col_used = 0_usize;
    for (idx, &b) in bytes.iter().enumerate() {
        let (esc_prefix, ch, width) = match b {
            0x00 => (true, '0', 2_usize),
            b'\\' => (true, '\\', 2),
            b'\t' => (true, 't', 2),
            b'\n' => (true, 'n', 2),
            b'\r' => (true, 'r', 2),
            _ => (false, char::from(b), 1),
        };
        if col_used > 0 && col_used + width > 57 {
            let pos1 = idx + 1;
            let _ignored = write!(out, "\n{pos1:>38} : ");
            col_used = 0;
        }
        if esc_prefix {
            out.push('\\');
        }
        out.push(ch);
        col_used += width;
    }
    out
}

/// Formats arbitrary binary/control bytes using `GnuCOBOL`'s 24-byte 2-line character + uppercase hex ruler.
///
/// # Arguments
///
/// * `bytes` - Non-empty raw byte slice.
#[must_use]
fn format_gnu_hex_ruler(bytes: &[u8]) -> String {
    use core::fmt::Write as _;
    let mut out = String::new();
    let mut row_off = 0_usize;
    while row_off < bytes.len() {
        let end = (row_off + 24).min(bytes.len());
        let chunk = bytes.get(row_off..end).unwrap_or(&[]);
        if row_off > 0 {
            out.push_str("\n                                         ");
        }
        for (i, &b) in chunk.iter().enumerate() {
            if i > 0 && i % 4 == 0 {
                out.push(' ');
            }
            out.push(' ');
            out.push(if (0x20..=0x7E).contains(&b) {
                char::from(b)
            } else {
                ' '
            });
        }
        let pos1 = row_off + 1;
        let _ignored = write!(out, "\n{pos1:>38} x ");
        for (i, &b) in chunk.iter().enumerate() {
            if i > 0 && i % 4 == 0 {
                out.push(' ');
            }
            let _ignored = write!(out, "{b:02X}");
        }
        row_off = end;
    }
    out
}

/// Formats elementary alphanumeric or invalid-numeric bytes using `GnuCOBOL` `-fdump` conventions.
///
/// # Arguments
///
/// * `bytes` - Raw storage slice.
#[must_use]
pub fn format_gnu_dump_alphanumeric(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::from("''");
    }
    if bytes.iter().all(|&b| b == b' ') {
        return if bytes.len() > 1 {
            String::from("ALL SPACES")
        } else {
            String::from("SPACE")
        };
    }
    if bytes.len() > 1 && bytes.iter().all(|&b| b == b'0') {
        return String::from("ALL ZEROES");
    }
    if bytes.iter().all(|&b| b == 0) {
        return if bytes.len() > 1 {
            String::from("ALL LOW-VALUES")
        } else {
            String::from("LOW-VALUE")
        };
    }
    if bytes.iter().all(|&b| b == 0xFF) {
        return if bytes.len() > 1 {
            String::from("ALL HIGH-VALUES")
        } else {
            String::from("HIGH-VALUE")
        };
    }
    if bytes.iter().all(|&b| (0x20..=0x7E).contains(&b)) {
        let trim_len = bytes
            .iter()
            .rposition(|&b| b != b' ')
            .map_or(1, |idx| idx + 1);
        return format_gnu_quoted_chunks(bytes.get(..trim_len).unwrap_or(bytes));
    }
    let non_nul_len = bytes.iter().rposition(|&b| b != 0).map_or(0, |idx| idx + 1);
    if bytes.len() - non_nul_len >= 2 {
        let prefix = bytes.get(..non_nul_len).unwrap_or(&[]);
        if prefix.iter().all(|&b| (0x20..=0x7E).contains(&b)) {
            let mut out = format_gnu_quoted_chunks(prefix);
            out.push_str("\n                                  trailing LOW-VALUES");
            return out;
        }
    }
    if bytes
        .iter()
        .all(|&b| matches!(b, 0x00 | b'\t' | b'\n' | b'\r' | 0x20..=0x7E))
    {
        let trim_len = bytes
            .iter()
            .rposition(|&b| b != b' ')
            .map_or(bytes.len(), |idx| idx + 1);
        return format_gnu_escaped_chunks(bytes.get(..trim_len).unwrap_or(bytes));
    }
    format_gnu_hex_ruler(bytes)
}

/// Formats comma-separated 1-based subscripts (`" (1)"` or `" (1,2)"`), returning `""` when `subs` is empty.
///
/// # Arguments
///
/// * `subs` - 1-based subscript slice.
#[must_use]
fn format_sub_list_suffix(subs: &[u32]) -> String {
    use core::fmt::Write as _;
    if subs.is_empty() {
        return String::new();
    }
    let mut s = String::from(" (");
    for (i, &v) in subs.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        let _ignored = write!(s, "{v}");
    }
    s.push(')');
    s
}

/// Formats a single [`DumpRichRow`] line.
///
/// # Arguments
///
/// * `row` - Item row to format.
#[must_use]
fn format_single_rich_dump_row(row: &DumpRichRow) -> String {
    let indent = dump_level_indent(row.level);
    let lvl_col = if row.level == 0 {
        String::from("   INDEX")
    } else {
        format!("{indent}{:02}", row.level)
    };
    let sub_suffix = format_sub_list_suffix(&row.subscripts);
    let dot = if row.is_group { "." } else { "" };
    match row.formatted_value.as_deref() {
        None => format!("{lvl_col:<10}{}{sub_suffix}.\n", row.name),
        Some("<NULL> address") => {
            let lhs = format!("{lvl_col:<10}{}{sub_suffix}{dot}", row.name);
            if lhs.len() < 41 {
                format!("{lhs:<41}<NULL> address\n")
            } else {
                format!("{lhs} <NULL> address\n")
            }
        }
        Some("<ABORTED>") => {
            let lhs = format!("{lvl_col:<10}{}{sub_suffix}", row.name);
            format!(
                "{lhs:<41}\n >>>> Dump of {} aborted! <<<< !!\n**********************\n",
                row.name
            )
        }
        Some(v) if v.starts_with("<ABORTED_PARENT:") => {
            let parent = v
                .strip_prefix("<ABORTED_PARENT:")
                .and_then(|s| s.strip_suffix('>'))
                .unwrap_or(row.name.as_str());
            let lhs = format!("{lvl_col:<10}{}{sub_suffix}", row.name);
            format!("{lhs}\n >>>> Dump of {parent} aborted! <<<<\n**********************\n")
        }
        Some(v) => {
            let lhs = format!("{lvl_col:<10}{}{sub_suffix}", row.name);
            if lhs.len() < 41 {
                format!("{lhs:<41}{v}\n")
            } else {
                format!("{lhs} {v}\n")
            }
        }
    }
}

/// Renders a [`DumpSectionBlock`] with multi-dimensional `OCCURS` `same as (...)` run-length compression.
///
/// # Arguments
///
/// * `block` - Section block to render.
#[must_use]
pub fn format_dump_section_block(block: &DumpSectionBlock) -> String {
    use core::fmt::Write as _;
    if block.rows.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    out.push_str(&block.header_title);
    out.push_str("\n**********************\n");
    out.push_str(&block.preamble);
    let mut idx = 0_usize;
    while let Some(row) = block.rows.get(idx) {
        if !row.is_group
            && let Some((&sub_start, prefix_subs)) = row.subscripts.split_last()
            && let Some(val) = row.formatted_value.as_deref()
            && val != "<NULL> address"
            && val != "<ABORTED>"
            && !val.starts_with("<ABORTED_PARENT:")
        {
            let mut run_end_idx = idx;
            let mut last_sub = sub_start;
            while let Some(next_row) = block.rows.get(run_end_idx + 1) {
                if !next_row.is_group
                    && next_row.level == row.level
                    && next_row.name == row.name
                    && next_row.subscripts.split_last() == Some((&(last_sub + 1), prefix_subs))
                    && next_row.formatted_value.as_deref() == Some(val)
                {
                    run_end_idx += 1;
                    last_sub += 1;
                } else {
                    break;
                }
            }
            out.push_str(&format_single_rich_dump_row(row));
            if last_sub > sub_start {
                let tail_range = if last_sub == sub_start + 1 {
                    format!("{last_sub}")
                } else {
                    format!("{}..{last_sub}", sub_start + 1)
                };
                let mut range_lbl = String::from("(");
                for &ps in prefix_subs {
                    let _ignored = write!(range_lbl, "{ps},");
                }
                range_lbl.push_str(&tail_range);
                range_lbl.push(')');
                let indent = dump_level_indent(row.level);
                let lvl_col = format!("{indent}{:02}", row.level);
                let _ignored = writeln!(
                    out,
                    "{lvl_col:<10}{} {range_lbl} same as ({sub_start})",
                    row.name
                );
            }
            idx = run_end_idx + 1;
        } else {
            out.push_str(&format_single_rich_dump_row(row));
            idx += 1;
        }
    }
    out
}

/// Formats a complete `-fdump` report from [`RenderedRichModuleDump`] entries.
///
/// # Arguments
///
/// * `reason` - Human-readable abort cause.
/// * `stacktrace` - Pre-formatted [`format_cob_stacktrace`] text (or `""` when suppressed).
/// * `modules` - Inner-to-outer [`RenderedRichModuleDump`] slice.
#[must_use]
pub fn format_rich_module_dump_report(
    reason: &str,
    stacktrace: &str,
    modules: &[RenderedRichModuleDump],
) -> String {
    use core::fmt::Write as _;
    let mut out = format!("\nModule dump due to {reason}\n\n");
    if !stacktrace.is_empty() {
        out.push_str(stacktrace);
        out.push('\n');
    }
    for m in modules {
        let _ignored = writeln!(
            out,
            "Dump Program-Id {} from {} compiled {}\n",
            m.program_id, m.source_file, m.compile_time
        );
        for blk in &m.blocks {
            let rendered = format_dump_section_block(blk);
            if !rendered.is_empty() {
                out.push_str(&rendered);
                out.push('\n');
            }
        }
        let _ignored = writeln!(
            out,
            "END OF DUMP - {}\n**********************\n",
            m.program_id
        );
    }
    out
}

/// Canonical 8-byte `-fmemory-check` guard canary pattern placed between/after storage items.
pub const MEMORY_CHECK_CANARY: [u8; 8] = [0xC0, 0xB1, 0xA4, 0x6D, 0x5A, 0x5A, 0xA5, 0xA5];

/// Verifies an 8-byte `-fmemory-check` canary slice, returning a formatted `libcob:` fatal diagnostic on mismatch.
///
/// # Arguments
///
/// * `module_id` - Enclosing `PROGRAM-ID`.
/// * `item_name` - Guarded data-item name preceding the canary (`""` or `"*"` for pointer-only checks).
/// * `source_file` - Source filename at check site.
/// * `line` - 1-based source line at check site.
/// * `actual` - Live canary bytes read from storage.
#[must_use]
pub fn verify_memory_canary(
    module_id: &str,
    item_name: &str,
    source_file: &str,
    line: u32,
    actual: &[u8],
) -> Option<String> {
    _ = module_id;
    if actual == MEMORY_CHECK_CANARY {
        None
    } else if item_name == "*INIT" {
        Some(format!(
            "libcob: {source_file}:{line}: error: memory violation detected after INIT CALL\n"
        ))
    } else if item_name.is_empty() || item_name == "*" {
        Some(format!(
            "libcob: {source_file}:{line}: error: memory violation detected after CALL\n"
        ))
    } else {
        Some(format!(
            "libcob: {source_file}:{line}: error: memory violation detected for '{item_name}' after CALL\n"
        ))
    }
}

/// Strongly-typed identifier of a registered paragraph/section/module profiling frame (`-fprof`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProfileFrameId(u32);

impl ProfileFrameId {
    /// Constructs a [`ProfileFrameId`] from its raw zero-based index.
    ///
    /// # Arguments
    ///
    /// * `raw` - Zero-based frame index.
    #[must_use]
    pub const fn new(raw: u32) -> Self {
        Self(raw)
    }

    /// Returns the raw zero-based `u32` index.
    #[must_use]
    pub const fn as_u32(self) -> u32 {
        self.0
    }
}

/// Execution unit classification for `-fprof` profiling frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProfileNodeKind {
    /// Top-level or nested `PROGRAM-ID` / `FUNCTION-ID` (`"PROGRAM"` in CSV, `"MODULE"` in live trace).
    Module,
    /// Alternate `ENTRY` label (`"ENTRY"`).
    Entry,
    /// `PROCEDURE DIVISION` `SECTION` (`"SECTION"`).
    Section,
    /// `PROCEDURE DIVISION` paragraph (`"PARAGRAPH"`).
    Paragraph,
    /// Outbound `CALL` site (`"CALL"`).
    Call,
}

impl ProfileNodeKind {
    /// Returns the uppercase kind token used in `GnuCOBOL` `COB_PROF_TRACE` live stack output.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Module => "MODULE",
            Self::Entry => "ENTRY",
            Self::Section => "SECTION",
            Self::Paragraph => "PARAGRAPH",
            Self::Call => "CALL",
        }
    }

    /// Returns the uppercase kind token used in `GnuCOBOL` `%k` CSV output.
    #[must_use]
    pub const fn csv_kind_label(self) -> &'static str {
        match self {
            Self::Module => "PROGRAM",
            Self::Entry => "ENTRY",
            Self::Section => "SECTION",
            Self::Paragraph => "PARAGRAPH",
            Self::Call => "CALL",
        }
    }
}

/// Borrowed descriptor used when registering a structured `-fprof` frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProfileFrameSpec<'a> {
    /// Enclosing `PROGRAM-ID` (`%m`).
    pub module_id: &'a str,
    /// Enclosing `SECTION` name (`%s`).
    pub section_name: &'a str,
    /// Enclosing paragraph name (`%p`).
    pub paragraph_name: &'a str,
    /// `ENTRY` or `CALL` target name (`%e`).
    pub entry_name: &'a str,
    /// Source file basename (`%f`).
    pub source_file: &'a str,
    /// 1-based source line (`%l`).
    pub line: u32,
    /// [`ProfileNodeKind`] classification (`%k`).
    pub kind: ProfileNodeKind,
}

/// Static metadata and accumulated call count for a single [`ProfileFrameId`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileFrameMeta {
    /// Enclosing `PROGRAM-ID` name (`%m`).
    pub module_id: String,
    /// Procedure/entry/module display name for stack traces.
    pub name: String,
    /// Enclosing `SECTION` name (`%s`).
    pub section_name: String,
    /// Enclosing paragraph name (`%p`).
    pub paragraph_name: String,
    /// Alternate `ENTRY` or `CALL` target name (`%e`).
    pub entry_name: String,
    /// Source file basename (`%f`).
    pub source_file: String,
    /// 1-based declaration line number (`%l`).
    pub line: u32,
    /// [`ProfileNodeKind`] classification (`%k`).
    pub kind: ProfileNodeKind,
    /// Total invocation count across the run unit (`%n`).
    pub call_count: u64,
    /// Accumulated tick count in nanoseconds (`%t`).
    pub total_ticks: u64,
}

/// Default call-stack depth cap for `-fprof` before emitting `[[cob_prof]] Profiling overflow`.
pub const DEFAULT_PROF_MAX_DEPTH: usize = 1024;

/// Deterministic virtual tick increment (`1,000,000 ns` = `1 ms`) per stack transition.
pub const PROF_VIRTUAL_TICK_NS: u64 = 1_000_000;

/// Default `GnuCOBOL` `COB_PROF_FORMAT` column template when unset or `"."`.
pub const DEFAULT_PROF_CSV_FORMAT: &str = "%m,%s,%p,%e,%w,%k,%t,%h,%n";

/// Strongly-typed outcome of entering a `-fprof` call-stack frame.
#[derive(Debug)]
pub enum ProfileEnterOutcome {
    /// Frame entry was recorded cleanly (or ignored after an earlier overflow abort).
    Recorded,
    /// Call-stack depth reached `max_depth`, aborting profiling with formatted `libcob:` warning text.
    OverflowWarning(String),
}

impl ProfileEnterOutcome {
    /// Returns `true` when the frame entry completed without triggering a new overflow abort.
    #[must_use]
    pub const fn is_ok(&self) -> bool {
        matches!(self, Self::Recorded)
    }

    /// Returns `true` when this call triggered a `COB_PROF_MAX_DEPTH` overflow abort.
    #[must_use]
    pub const fn is_err(&self) -> bool {
        matches!(self, Self::OverflowWarning(_))
    }

    /// Consumes `self`, returning `Some(warning_text)` when [`Self::OverflowWarning`] occurred.
    #[must_use]
    pub fn err(self) -> Option<String> {
        match self {
            Self::Recorded => None,
            Self::OverflowWarning(msg) => Some(msg),
        }
    }
}

/// Run-unit `-fprof` execution profiler tracking call counts, stack depth overflow, and CSV output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeProfiler {
    /// Registered frame metadata table indexed by [`ProfileFrameId`].
    frames: Vec<ProfileFrameMeta>,
    /// First-entry order of `module_id`s (reversed on CSV render to match `GnuCOBOL` module list order).
    module_order: Vec<String>,
    /// Active call stack of `(frame_id, enter_ns)` pairs.
    active_stack: Vec<(ProfileFrameId, u64)>,
    /// Monotonic deterministic virtual clock in nanoseconds.
    virtual_clock_ns: u64,
    /// Maximum allowed `active_stack` depth (`COB_PROF_MAX_DEPTH`).
    max_depth: usize,
    /// Set to `true` once stack overflow aborts profiling for the remainder of the run unit.
    aborted_on_overflow: bool,
    /// Remaining `ALT_ENTRY` enter hooks to skip when sequential fallthrough crosses an `ENTRY` statement.
    alt_fallthrough_skip: u8,
    /// Deferred implicit `MODULE -> EXIT\n` trace line prepended to the next `"ENTER"` trace output.
    pending_enter_prefix: String,
}

impl Default for RuntimeProfiler {
    /// Creates an empty [`RuntimeProfiler`] with [`DEFAULT_PROF_MAX_DEPTH`].
    fn default() -> Self {
        Self::new()
    }
}

impl RuntimeProfiler {
    /// Creates an empty [`RuntimeProfiler`] with [`DEFAULT_PROF_MAX_DEPTH`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            frames: Vec::new(),
            module_order: Vec::new(),
            active_stack: Vec::new(),
            virtual_clock_ns: 0,
            max_depth: DEFAULT_PROF_MAX_DEPTH,
            aborted_on_overflow: false,
            alt_fallthrough_skip: 0,
            pending_enter_prefix: String::new(),
        }
    }

    /// Clears all recorded frames, active stack entries, virtual clock, and overflow latch.
    pub fn reset(&mut self) {
        self.frames.clear();
        self.module_order.clear();
        self.active_stack.clear();
        self.virtual_clock_ns = 0;
        self.max_depth = DEFAULT_PROF_MAX_DEPTH;
        self.aborted_on_overflow = false;
        self.alt_fallthrough_skip = 0;
        self.pending_enter_prefix.clear();
    }

    /// Arms a skip counter for the next `count` `ALT_ENTRY` enter hooks during sequential fallthrough.
    ///
    /// # Arguments
    ///
    /// * `count` - Number of `ALT_ENTRY` enter hooks (`MODULE`, `PARAGRAPH`, `ENTRY`) to skip.
    pub const fn arm_alt_fallthrough_skip(&mut self, count: u8) {
        self.alt_fallthrough_skip = count;
    }

    /// Consumes one `ALT_ENTRY` fallthrough skip token, returning `true` when the hook should be skipped.
    pub const fn consume_alt_fallthrough_skip(&mut self) -> bool {
        if self.alt_fallthrough_skip > 0 {
            self.alt_fallthrough_skip -= 1;
            true
        } else {
            false
        }
    }

    /// Returns the innermost [`ProfileFrameId`] currently on `active_stack`, if any.
    #[must_use]
    pub fn top_frame_id(&self) -> Option<ProfileFrameId> {
        self.active_stack.last().map(|&(fid, _)| fid)
    }

    /// Returns the [`ProfileNodeKind`] and `module_id` of the innermost frame on `active_stack`, if any.
    #[must_use]
    pub fn top_frame_kind_and_module(&self) -> Option<(ProfileNodeKind, &str)> {
        let fid = self.top_frame_id()?;
        let meta = self.frames.get(fid.as_u32() as usize)?;
        Some((meta.kind, meta.module_id.as_str()))
    }

    /// Returns the 1-based declaration line of a registered `Section` frame in `module_id`, if present.
    ///
    /// # Arguments
    ///
    /// * `module_id` - Enclosing `PROGRAM-ID` (`%m`).
    /// * `section_name` - Registered `SECTION` name (`%s`).
    #[must_use]
    pub fn section_decl_line(&self, module_id: &str, section_name: &str) -> Option<u32> {
        self.frames
            .iter()
            .find(|f| {
                f.kind == ProfileNodeKind::Section
                    && f.module_id == module_id
                    && f.section_name == section_name
            })
            .map(|f| f.line)
    }

    /// Configures the maximum call-stack depth (`COB_PROF_MAX_DEPTH`).
    ///
    /// # Arguments
    ///
    /// * `max_depth` - Maximum permitted stack depth (`>= 1`).
    pub const fn set_max_depth(&mut self, max_depth: usize) {
        self.max_depth = if max_depth == 0 { 1 } else { max_depth };
    }

    /// Registers (or looks up an existing) structured profiling frame via [`ProfileFrameSpec`].
    ///
    /// # Arguments
    ///
    /// * `spec` - Structured [`ProfileFrameSpec`] metadata.
    pub fn register_full_frame(&mut self, spec: ProfileFrameSpec<'_>) -> ProfileFrameId {
        if let Some((idx, _)) = self.frames.iter().enumerate().find(|(_, f)| {
            f.module_id == spec.module_id
                && f.section_name == spec.section_name
                && f.paragraph_name == spec.paragraph_name
                && f.entry_name == spec.entry_name
                && f.source_file == spec.source_file
                && (spec.line == 0 || f.line == spec.line)
                && f.kind == spec.kind
        }) {
            return ProfileFrameId::new(u32::try_from(idx).unwrap_or(0));
        }
        let disp_name = match spec.kind {
            ProfileNodeKind::Module => spec.module_id,
            ProfileNodeKind::Section => spec.section_name,
            ProfileNodeKind::Paragraph => spec.paragraph_name,
            ProfileNodeKind::Entry | ProfileNodeKind::Call => spec.entry_name,
        };
        let id = ProfileFrameId::new(u32::try_from(self.frames.len()).unwrap_or(0));
        self.frames.push(ProfileFrameMeta {
            module_id: String::from(spec.module_id),
            name: String::from(disp_name),
            section_name: String::from(spec.section_name),
            paragraph_name: String::from(spec.paragraph_name),
            entry_name: String::from(spec.entry_name),
            source_file: String::from(spec.source_file),
            line: spec.line,
            kind: spec.kind,
            call_count: 0,
            total_ticks: 0,
        });
        id
    }

    /// Registers (or looks up an existing) profiling frame, returning its [`ProfileFrameId`].
    ///
    /// # Arguments
    ///
    /// * `module_id` - Enclosing `PROGRAM-ID`.
    /// * `name` - Procedure/section/module name.
    /// * `source_file` - Source file basename.
    /// * `line` - 1-based declaration line.
    /// * `kind` - [`ProfileNodeKind`].
    pub fn register_frame(
        &mut self,
        module_id: &str,
        name: &str,
        source_file: &str,
        line: u32,
        kind: ProfileNodeKind,
    ) -> ProfileFrameId {
        let (sec, par, ent) = match kind {
            ProfileNodeKind::Module => ("", "", ""),
            ProfileNodeKind::Section => (name, "", ""),
            ProfileNodeKind::Paragraph => ("", name, ""),
            ProfileNodeKind::Entry | ProfileNodeKind::Call => ("", "", name),
        };
        self.register_full_frame(ProfileFrameSpec {
            module_id,
            section_name: sec,
            paragraph_name: par,
            entry_name: ent,
            source_file,
            line,
            kind,
        })
    }

    /// Records a stackless invocation hit on a `Section` or `Entry` [`ProfileFrameId`].
    ///
    /// # Arguments
    ///
    /// * `frame_id` - Target [`ProfileFrameId`].
    pub fn record_hit(&mut self, frame_id: ProfileFrameId) {
        if self.aborted_on_overflow {
            return;
        }
        if let Some(meta) = self.frames.get_mut(frame_id.as_u32() as usize) {
            meta.call_count += 1;
        }
    }

    /// Returns `true` when entering a caller `CALL` frame finds an un-popped recursive `MODULE` frame
    /// sitting directly above the caller's `PARAGRAPH` frame after an `ENTRY` implicit fallthrough.
    ///
    /// # Arguments
    ///
    /// * `incoming_id` - Candidate [`ProfileFrameId`] about to enter.
    #[must_use]
    fn should_unwind_dangling_entry_module(&self, incoming_id: ProfileFrameId) -> bool {
        self.frames
            .get(incoming_id.as_u32() as usize)
            .filter(|m| m.kind == ProfileNodeKind::Call && !m.paragraph_name.is_empty())
            .is_some_and(|in_meta| {
                self.active_stack
                    .split_last()
                    .is_some_and(|(&(top_id, _), below)| {
                        below.last().is_some_and(|&(caller_id, _)| {
                            self.frames
                                .get(top_id.as_u32() as usize)
                                .zip(self.frames.get(caller_id.as_u32() as usize))
                                .is_some_and(|(top_meta, caller_meta)| {
                                    top_meta.kind == ProfileNodeKind::Module
                                        && top_meta.module_id == in_meta.module_id
                                        && caller_meta.kind == ProfileNodeKind::Paragraph
                                        && caller_meta.module_id == in_meta.module_id
                                        && caller_meta.paragraph_name == in_meta.paragraph_name
                                })
                        })
                    })
            })
    }

    /// Enters `frame_id` advancing the internal deterministic [`PROF_VIRTUAL_TICK_NS`] clock.
    ///
    /// # Arguments
    ///
    /// * `frame_id` - Entered [`ProfileFrameId`].
    /// * `call_site_file` - Source file at the call site.
    /// * `call_site_line` - 1-based line number at the call site.
    #[must_use]
    pub fn enter_frame_tick(
        &mut self,
        frame_id: ProfileFrameId,
        call_site_file: &str,
        call_site_line: u32,
    ) -> ProfileEnterOutcome {
        self.pending_enter_prefix.clear();
        if !self.aborted_on_overflow && self.should_unwind_dangling_entry_module(frame_id) {
            self.pending_enter_prefix = self.render_current_stack_line("EXIT").unwrap_or_default();
            let _ignored = self.pop_top_frame_tick_inner();
        }
        let ts = self.virtual_clock_ns;
        match self.enter_frame(frame_id, call_site_file, call_site_line, ts) {
            ProfileEnterOutcome::Recorded => {
                if !self.aborted_on_overflow {
                    self.virtual_clock_ns =
                        self.virtual_clock_ns.saturating_add(PROF_VIRTUAL_TICK_NS);
                }
                ProfileEnterOutcome::Recorded
            }
            ProfileEnterOutcome::OverflowWarning(msg) => ProfileEnterOutcome::OverflowWarning(msg),
        }
    }

    /// Pops only the single innermost frame from `active_stack` advancing [`PROF_VIRTUAL_TICK_NS`].
    pub fn pop_top_frame_tick(&mut self) -> bool {
        self.pending_enter_prefix.clear();
        self.pop_top_frame_tick_inner()
    }

    /// Pops the innermost frame from `active_stack` without clearing `pending_enter_prefix`.
    fn pop_top_frame_tick_inner(&mut self) -> bool {
        if self.aborted_on_overflow {
            return false;
        }
        let Some((top_id, start_ns)) = self.active_stack.pop() else {
            return false;
        };
        let now_ns = self.virtual_clock_ns;
        self.virtual_clock_ns = self.virtual_clock_ns.saturating_add(PROF_VIRTUAL_TICK_NS);
        self.credit_elapsed_to_frame_and_section(top_id, now_ns.saturating_sub(start_ns));
        true
    }

    /// Leaves `frame_id` advancing [`PROF_VIRTUAL_TICK_NS`] on each unwound stack frame.
    ///
    /// # Arguments
    ///
    /// * `frame_id` - Exiting [`ProfileFrameId`].
    pub fn leave_frame_tick(&mut self, frame_id: ProfileFrameId) {
        self.pending_enter_prefix.clear();
        if self.aborted_on_overflow {
            return;
        }
        while let Some((top_id, start_ns)) = self.active_stack.pop() {
            let now_ns = self.virtual_clock_ns;
            self.virtual_clock_ns = self.virtual_clock_ns.saturating_add(PROF_VIRTUAL_TICK_NS);
            self.credit_elapsed_to_frame_and_section(top_id, now_ns.saturating_sub(start_ns));
            if top_id == frame_id {
                break;
            }
        }
    }

    /// Enters `frame_id` at `now_ns`; returns [`ProfileEnterOutcome::OverflowWarning`] if `max_depth` is exceeded.
    ///
    /// # Arguments
    ///
    /// * `frame_id` - Entered [`ProfileFrameId`].
    /// * `call_site_file` - Source file at the call site.
    /// * `call_site_line` - 1-based line number at the call site.
    /// * `now_ns` - Monotonic timestamp in nanoseconds.
    #[must_use]
    pub fn enter_frame(
        &mut self,
        frame_id: ProfileFrameId,
        call_site_file: &str,
        call_site_line: u32,
        now_ns: u64,
    ) -> ProfileEnterOutcome {
        use core::fmt::Write as _;
        if self.aborted_on_overflow {
            return ProfileEnterOutcome::Recorded;
        }
        if self.active_stack.len() >= self.max_depth {
            self.aborted_on_overflow = true;
            let depth = self.active_stack.len();
            let mut msg = format!(
                "libcob: {call_site_file}:{call_site_line}: warning: [[cob_prof]] Profiling overflow at {depth} calls, aborting profiling.\n\
                 libcob: {call_site_file}:{call_site_line}: warning:   Last {depth} calls on stack:\n"
            );
            for &(fid, _) in self.active_stack.iter().rev() {
                if let Some(meta) = self.frames.get(fid.as_u32() as usize) {
                    let _ignored = writeln!(
                        msg,
                        "libcob: {call_site_file}:{call_site_line}: warning:   * {} at {}:{}",
                        meta.name, meta.source_file, meta.line
                    );
                }
            }
            self.active_stack.clear();
            return ProfileEnterOutcome::OverflowWarning(msg);
        }
        if let Some(meta) = self.frames.get_mut(frame_id.as_u32() as usize) {
            meta.call_count += 1;
            let mid = meta.module_id.clone();
            if !self.module_order.iter().any(|m| m == &mid) {
                self.module_order.push(mid);
            }
        }
        self.active_stack.push((frame_id, now_ns));
        ProfileEnterOutcome::Recorded
    }

    /// Leaves the top frame on `active_stack` (matching up to `frame_id` on multi-level `EXIT SECTION`/`GOBACK`).
    ///
    /// # Arguments
    ///
    /// * `frame_id` - Exiting [`ProfileFrameId`].
    /// * `now_ns` - Monotonic timestamp in nanoseconds.
    pub fn leave_frame(&mut self, frame_id: ProfileFrameId, now_ns: u64) {
        if self.aborted_on_overflow {
            return;
        }
        while let Some((top_id, start_ns)) = self.active_stack.pop() {
            self.credit_elapsed_to_frame_and_section(top_id, now_ns.saturating_sub(start_ns));
            if top_id == frame_id {
                break;
            }
        }
    }

    /// Credits `elapsed` nanoseconds to `top_id` and (when `top_id` is a `Paragraph`) to its parent `Section`,
    /// skipping recursive inner activations while an outer activation of `top_id` remains on `active_stack`.
    ///
    /// # Arguments
    ///
    /// * `top_id` - Completed [`ProfileFrameId`].
    /// * `elapsed` - Elapsed nanoseconds.
    fn credit_elapsed_to_frame_and_section(&mut self, top_id: ProfileFrameId, elapsed: u64) {
        if self
            .active_stack
            .iter()
            .any(|&(anc_id, _)| anc_id == top_id)
        {
            return;
        }
        let mut parent_sec: Option<(String, String)> = None;
        if let Some(meta) = self.frames.get_mut(top_id.as_u32() as usize) {
            meta.total_ticks = meta.total_ticks.saturating_add(elapsed);
            if meta.kind == ProfileNodeKind::Paragraph && !meta.section_name.is_empty() {
                parent_sec = Some((meta.module_id.clone(), meta.section_name.clone()));
            }
        }
        if let Some((mod_id, sec_name)) = parent_sec
            && let Some(sec_meta) = self.frames.iter_mut().find(|f| {
                f.kind == ProfileNodeKind::Section
                    && f.module_id == mod_id
                    && f.section_name == sec_name
            })
        {
            sec_meta.total_ticks = sec_meta.total_ticks.saturating_add(elapsed);
        }
    }

    /// Formats the current `active_stack` chain with trailing `action` without consulting `pending_enter_prefix`.
    ///
    /// # Arguments
    ///
    /// * `action` - `"ENTER"` or `"EXIT"`.
    #[must_use]
    fn render_current_stack_line(&self, action: &str) -> Option<String> {
        use core::fmt::Write as _;
        if self.aborted_on_overflow || self.active_stack.is_empty() {
            return None;
        }
        let mut out = String::new();
        for &(fid, _) in &self.active_stack {
            if let Some(m) = self.frames.get(fid.as_u32() as usize) {
                let _ignored = write!(
                    out,
                    "{} ({}:{} {}) -> ",
                    m.name,
                    m.source_file,
                    m.line,
                    m.kind.label()
                );
            }
        }
        out.push_str(action);
        out.push('\n');
        Some(out)
    }

    /// Formats the active stack chain for `COB_PROF_TRACE` live trace (`"a (f:1 MODULE) -> ENTER\n"`).
    ///
    /// # Arguments
    ///
    /// * `action` - `"ENTER"` or `"EXIT"`.
    #[must_use]
    pub fn format_stack_trace_line(&self, action: &str) -> Option<String> {
        let cur = self.render_current_stack_line(action)?;
        if action == "ENTER" && !self.pending_enter_prefix.is_empty() {
            Some(format!("{}{cur}", self.pending_enter_prefix))
        } else {
            Some(cur)
        }
    }

    /// Returns `true` if profiling recorded at least one frame and did not abort on overflow.
    #[must_use]
    pub fn can_emit_csv(&self) -> bool {
        !self.aborted_on_overflow && self.frames.iter().any(|f| f.call_count > 0)
    }

    /// Renders the legacy 7-column CSV profiling table (`module,name,source,line,kind,calls,ticks\n`).
    #[must_use]
    pub fn render_csv(&self) -> String {
        use core::fmt::Write as _;
        let mut csv = String::from("module,name,source,line,kind,calls,ticks\n");
        for f in &self.frames {
            if f.call_count > 0 {
                let _ignored = writeln!(
                    csv,
                    "{},{},{},{},{},{},{}",
                    f.module_id,
                    f.name,
                    f.source_file,
                    f.line,
                    f.kind.label(),
                    f.call_count,
                    f.total_ticks
                );
            }
        }
        csv
    }

    /// Renders a `GnuCOBOL`-compatible CSV profiling table honoring `COB_PROF_FORMAT`.
    ///
    /// # Arguments
    ///
    /// * `format_spec` - Optional `COB_PROF_FORMAT` template (defaults to [`DEFAULT_PROF_CSV_FORMAT`]).
    /// * `pid` - Process identifier substituted for `%i`.
    #[must_use]
    pub fn render_csv_formatted(&self, format_spec: Option<&str>, pid: u32) -> String {
        let fmt_str = match format_spec.map(str::trim) {
            Some(s) if !s.is_empty() && s != "." => s,
            _ => DEFAULT_PROF_CSV_FORMAT,
        };
        let mut csv = expand_prof_template_header(fmt_str);
        csv.push('\n');
        for mod_id in self.module_order.iter().rev() {
            for f in &self.frames {
                if &f.module_id == mod_id {
                    csv.push_str(&expand_prof_template_row(fmt_str, f, pid));
                    csv.push('\n');
                }
            }
        }
        csv
    }
}

/// Expands `COB_PROF_FORMAT` `%` placeholders into the CSV header line.
///
/// # Arguments
///
/// * `fmt_str` - Raw `COB_PROF_FORMAT` pattern.
#[must_use]
fn expand_prof_template_header(fmt_str: &str) -> String {
    let mut out = String::with_capacity(fmt_str.len() * 2);
    let mut chars = fmt_str.chars();
    while let Some(ch) = chars.next() {
        if ch == '%' {
            match chars.next() {
                Some('i') => out.push_str("pid"),
                Some('m') => out.push_str("program-id"),
                Some('s') => out.push_str("section"),
                Some('p') => out.push_str("paragraph"),
                Some('e') => out.push_str("entry"),
                Some('f') => out.push_str("file"),
                Some('l') => out.push_str("line"),
                Some('w') => out.push_str("location"),
                Some('k') => out.push_str("kind"),
                Some('t') => out.push_str("time-ns"),
                Some('h') => out.push_str("time"),
                Some('n') => out.push_str("ncalls"),
                Some(other) => {
                    out.push('%');
                    out.push(other);
                }
                None => out.push('%'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// Expands `COB_PROF_FORMAT` `%` placeholders for a single [`ProfileFrameMeta`] data row.
///
/// # Arguments
///
/// * `fmt_str` - Raw `COB_PROF_FORMAT` pattern.
/// * `f` - Frame metadata row.
/// * `pid` - Process identifier for `%i`.
#[must_use]
fn expand_prof_template_row(fmt_str: &str, f: &ProfileFrameMeta, pid: u32) -> String {
    use core::fmt::Write as _;
    let mut out = String::with_capacity(fmt_str.len() * 2);
    let mut chars = fmt_str.chars();
    while let Some(ch) = chars.next() {
        if ch == '%' {
            match chars.next() {
                Some('i') => {
                    let _ignored = write!(out, "{pid}");
                }
                Some('m') => out.push_str(&f.module_id),
                Some('s') => out.push_str(&f.section_name),
                Some('p') => out.push_str(&f.paragraph_name),
                Some('e') => out.push_str(&f.entry_name),
                Some('f') => out.push_str(&f.source_file),
                Some('l') => {
                    let _ignored = write!(out, "{}", f.line);
                }
                Some('w') => {
                    let _ignored = write!(out, "{}:{}", f.source_file, f.line);
                }
                Some('k') => out.push_str(f.kind.csv_kind_label()),
                Some('t') => {
                    let _ignored = write!(out, "{}", f.total_ticks);
                }
                Some('h') => {
                    let ms = f.total_ticks / 1_000_000;
                    let _ignored = write!(out, "{}.{:03} s", ms / 1000, ms % 1000);
                }
                Some('n') => {
                    let _ignored = write!(out, "{}", f.call_count);
                }
                Some(other) => {
                    out.push('%');
                    out.push(other);
                }
                None => out.push('%'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// Unit tests for exception state formatting, `-fdump` output, and stacktrace rendering.
#[cfg(test)]
mod tests {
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
}
