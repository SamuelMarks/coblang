//! Cohesive `ec_taxonomy` submodule for `exceptions`.

/// Total number of canonical ISO/IEC 1989:2023 `EC-*` selectors and leaf conditions in `EXCEPTION_CATALOG`.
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

/// Cause disambiguator when mapping `SizeErrorStatus::Overflowed` to an ISO `EC-SIZE-*` code.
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

/// Static descriptor entry in `EXCEPTION_CATALOG` indexed by `ExceptionCode as usize`.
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
pub(super) const ROOT_EXCEPTION_SPEC: ExceptionSpec = ExceptionSpec {
    code: ExceptionCode::EcAll,
    name: "EC-ALL",
    category: ExceptionCategory::All,
    level: ExceptionLevel::All,
};
