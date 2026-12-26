//! Cohesive `runtime_state` submodule for `exceptions`.

use super::ec_taxonomy::ROOT_EXCEPTION_SPEC;
use super::{
    EXCEPTION_CATALOG_LEN, ExceptionCategory, ExceptionCode, ExceptionLevel, ExceptionSeverity,
    ExceptionSpec, SizeOverflowCause,
};
use coblang_common::{CoblangError, Result};
use coblang_decimal::SizeErrorStatus;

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
pub(super) fn pad_ascii_31(bytes: &[u8]) -> [u8; 31] {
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
