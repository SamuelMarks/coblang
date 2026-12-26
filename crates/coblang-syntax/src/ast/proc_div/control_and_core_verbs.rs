//! Cohesive `control_and_core_verbs` submodule for `proc_div`.

use super::{
    AcceptSource, CallArg, CloseDispositionSpec, Condition, CorrespondingMode, DataRef, DeleteKind,
    DisplayAdvancing, DivideOrientation, EvaluateSubject, EvaluateWhenBranch, EventHandlers, Expr,
    FileRetryPhrase, JsonBoolClause, JsonDetailPresence, MarkupNameClause, MarkupSuppressClause,
    OpenOptionSpec, PerformControl, QualifiedName, ReadDirection, ReadLockSpec, RelOp,
    RewriteLockSpec, RoundedTarget, SizeErrorHandlers, StartPositionSpec, StopKind, TruthValue,
    UsingParam, WriteHandlerKind, WriteTargetMode, XmlAttrPresence, XmlDeclPresence,
    XmlNationalReturn, XmlTypeClause, XmlValidatingTargetKind,
};
use crate::ast::data_div::KeyOrder;
use coblang_common::{SourceSpan, SymbolId};

/// Variant of an `EXIT` verb (`PROGRAM`, `PARAGRAPH`, `SECTION`, `PERFORM [CYCLE]`, `FUNCTION`, `METHOD`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExitKind {
    /// Bare `EXIT.` no-op endpoint paragraph marker.
    PlainEndpoint,
    /// `EXIT PROGRAM [RETURNING/GIVING expr | RAISING ...]`.
    Program(Option<Expr>),
    /// `EXIT PARAGRAPH`.
    Paragraph,
    /// `EXIT SECTION`.
    Section,
    /// `EXIT PERFORM` (break innermost inline `PERFORM`).
    PerformBreak,
    /// `EXIT PERFORM CYCLE` (continue next iteration of inline `PERFORM`).
    PerformCycle,
    /// `EXIT FUNCTION` (return from UDF).
    Function,
    /// `EXIT METHOD` (return from OO method).
    Method,
}

/// Optional `RETURNING` / `GIVING` destination in `CALL`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallReturning {
    /// No `RETURNING` clause (`RETURN-CODE` updated normally).
    Implicit,
    /// `RETURNING OMITTED` / `RETURNING NOTHING` (preserves caller's `RETURN-CODE`).
    Omitted,
    /// `RETURNING target-ref`.
    Target(DataRef),
}

/// File open mode in `OPEN {INPUT | OUTPUT | I-O | EXTEND} file ...`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OpenMode {
    /// Read-only (`INPUT`).
    Input,
    /// Create/truncate write (`OUTPUT`).
    Output,
    /// Read-write in-place (`I-O`).
    Io,
    /// Append (`EXTEND`).
    Extend,
}

/// Sub-operation inside `SET` (`TO`, `UP BY`, `DOWN BY`, `TO TRUE`, `TO FALSE`, `TO ADDRESS OF`, `TO NULL`, `TO ENTRY`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetAction {
    /// `SET target ... TO expr`.
    ToValue {
        /// Destination index/pointer/data references.
        targets: Vec<DataRef>,
        /// Source expression.
        value: Expr,
    },
    /// `SET prog-ptr ... TO {ENTRY | ADDRESS OF PROGRAM | ADDRESS OF ENTRY} expr`.
    ToEntry {
        /// Destination program-pointer or function-pointer references.
        targets: Vec<DataRef>,
        /// Entry module name expression (string literal or alphanumeric identifier).
        entry: Expr,
    },
    /// `SET idx ... {UP | DOWN} BY expr`.
    StepIndex {
        /// Destination index references.
        targets: Vec<DataRef>,
        /// Step direction (`Up` or `Down`).
        direction: StepDirection,
        /// Step amount expression.
        amount: Expr,
    },
    /// `SET cond-88 ... TO {TRUE | FALSE}`.
    ConditionState {
        /// Level-`88` condition references.
        targets: Vec<DataRef>,
        /// Desired boolean state.
        state: TruthValue,
    },
    /// `SET sw IS {ON | OFF}` hardware/software switch assignment.
    SwitchState {
        /// Switch mnemonic symbol.
        switch_name: SymbolId,
        /// `ON` (`True`) vs `OFF` (`False`).
        state: TruthValue,
    },
    /// `SET LAST EXCEPTION TO OFF` clearing active runtime exception state.
    LastExceptionOff,
    /// `SET ENVIRONMENT name [WITH] TO value` runtime environment variable mutation.
    Environment {
        /// Environment variable name expression.
        name: Expr,
        /// Desired environment variable value expression.
        value: Expr,
    },
    /// `SET screen-item ATTRIBUTE <attr> {ON | OFF} ...` (`GnuCOBOL` M19 screen attribute mutation).
    ScreenAttributes {
        /// Target `SCREEN SECTION` item reference.
        target: DataRef,
        /// Ordered attribute toggle specifications.
        toggles: Vec<super::super::report_screen::SetScreenAttrToggleAst>,
    },
    /// `SET LOCALE [category] TO {DEFAULT | USER-DEFAULT | SYSTEM-DEFAULT | expr}`.
    SetLocale {
        /// Optional locale category (`LC_ALL`, `LC_TIME`, `LC_COLLATE`, etc.; `None` = `LC_ALL`).
        category: Option<SymbolId>,
        /// Target locale specification.
        source: LocaleSourceAst,
    },
    /// `SET target ... FROM LOCALE [category]`.
    FromLocale {
        /// Destination data items receiving the active locale name.
        targets: Vec<DataRef>,
        /// Optional locale category (`None` = `LC_ALL`).
        category: Option<SymbolId>,
    },
}

/// Standard default locale selector in `SET LOCALE ... TO {DEFAULT | USER-DEFAULT | SYSTEM-DEFAULT}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LocaleDefaultKind {
    /// `DEFAULT` (`"C"` / initial default locale).
    Default,
    /// `USER-DEFAULT` (process user locale or `"POSIX"`).
    UserDefault,
    /// `SYSTEM-DEFAULT` (`"C"` system locale).
    SystemDefault,
}

/// Right-hand source in `SET LOCALE ... TO <source>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocaleSourceAst {
    /// Built-in default selector (`DEFAULT`, `USER-DEFAULT`, `SYSTEM-DEFAULT`).
    DefaultSpec(LocaleDefaultKind),
    /// Explicit string literal, `SPECIAL-NAMES` `LOCALE` mnemonic, or identifier expression.
    Expr(Expr),
}

/// Naming mode for `EXHIBIT` (`EXHIBIT NAMED` vs `EXHIBIT`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExhibitNamedMode {
    /// Values only (`EXHIBIT a b`).
    ValuesOnly,
    /// `NAME = value` format (`EXHIBIT NAMED a b`).
    Named,
}

/// Change-tracking mode for `EXHIBIT` (`EXHIBIT CHANGED` vs unconditional `EXHIBIT`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExhibitChangedMode {
    /// Emit on every execution.
    Always,
    /// Emit only operands whose value changed since the previous execution of this `EXHIBIT` site.
    ChangedOnly,
}

/// Index step direction in `SET idx UP BY / DOWN BY`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StepDirection {
    /// `UP BY`.
    Up,
    /// `DOWN BY`.
    Down,
}

/// Allocation target unit on `ALLOCATE` (`ALLOCATE based-item` vs `ALLOCATE expr CHARACTERS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AllocateTargetUnit {
    /// No explicit `CHARACTERS` keyword (`ALLOCATE based-item` or numeric expression).
    BasedOrDefault,
    /// Explicit `CHARACTERS` keyword (`ALLOCATE expr CHARACTERS`).
    ExplicitCharacters,
}

/// Initialization policy on `ALLOCATE` (`Uninitialized`, `INITIALIZED`, or `INITIALIZED TO expr`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AllocateInitClause {
    /// No `INITIALIZED` clause (ISO 2023 Rules 8–9).
    Uninitialized,
    /// `INITIALIZED` without `TO` (ISO 2023 Rules 6–7).
    InitializedDefault,
    /// `INITIALIZED TO expr` (`GnuCOBOL` character-fill extension).
    InitializedTo(Expr),
}

/// Source group inside `STRING src ... DELIMITED BY {SIZE | delim}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StringSourceGroup {
    /// Source operands concatenated under this delimiter.
    pub sources: Vec<Expr>,
    /// `None` for `DELIMITED BY SIZE`, `Some(expr)` for `DELIMITED BY expr`.
    pub delimiter: Option<Expr>,
}

/// Delimiter specification in `UNSTRING ... DELIMITED BY [ALL] expr`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnstringDelimiter {
    /// Whether `ALL` consecutive occurrences collapse as a single delimiter.
    pub all_occurrences: DuplicateMatchMode,
    /// Delimiter pattern expression.
    pub pattern: Expr,
}

/// Whether `ALL` consecutive delimiters are collapsed in `UNSTRING`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DuplicateMatchMode {
    /// Single delimiter match.
    Single,
    /// `ALL` consecutive matches collapsed.
    AllRepeated,
}

/// Destination receiver triplet in `UNSTRING ... INTO dst [DELIMITER IN del] [COUNT IN cnt]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnstringTarget {
    /// Destination field.
    pub into: DataRef,
    /// Optional `DELIMITER IN` field.
    pub delimiter_in: Option<DataRef>,
    /// Optional `COUNT IN` field.
    pub count_in: Option<DataRef>,
}

/// Match qualifier in `INSPECT` (`CHARACTERS`, `ALL`, `LEADING`, `FIRST`, `TRAILING`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InspectQualifier {
    /// `CHARACTERS`.
    Characters,
    /// `ALL`.
    All,
    /// `LEADING`.
    Leading,
    /// `FIRST`.
    First,
    /// `TRAILING`.
    Trailing,
}

/// `BEFORE` / `AFTER INITIAL expr` window bound in `INSPECT`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InspectBound {
    /// `Before` vs `After`.
    pub side: BoundSide,
    /// Bound pattern expression.
    pub pattern: Expr,
}

/// Side of an `INSPECT` window (`BEFORE INITIAL` vs `AFTER INITIAL`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BoundSide {
    /// `BEFORE [INITIAL]`.
    Before,
    /// `AFTER [INITIAL]`.
    After,
}

/// Sub-clause of an `INSPECT` verb (`TALLYING`, `REPLACING`, `CONVERTING`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InspectOperation {
    /// `TALLYING counter FOR {CHARACTERS | {ALL|LEADING|TRAILING} pat} [BEFORE/AFTER ...]`.
    Tallying {
        /// Counter destination.
        counter: DataRef,
        /// Match mode.
        qualifier: InspectQualifier,
        /// Pattern (`None` when `Characters`).
        pattern: Option<Expr>,
        /// Window bounds.
        bounds: Vec<InspectBound>,
    },
    /// `REPLACING {CHARACTERS BY rep | {ALL|LEADING|FIRST|TRAILING} pat BY rep} [BEFORE/AFTER ...]`.
    Replacing {
        /// Match mode.
        qualifier: InspectQualifier,
        /// Target pattern (`None` when `Characters`).
        pattern: Option<Expr>,
        /// Replacement expression.
        by: Expr,
        /// Window bounds.
        bounds: Vec<InspectBound>,
    },
    /// `CONVERTING from-chars TO to-chars [BEFORE/AFTER ...]`.
    Converting {
        /// Source alphabet string.
        from: Expr,
        /// Replacement alphabet string.
        to: Expr,
        /// Window bounds.
        bounds: Vec<InspectBound>,
    },
}

/// `SEARCH` vs `SEARCH ALL` mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SearchMode {
    /// Sequential linear `SEARCH`.
    Serial,
    /// Binary `SEARCH ALL`.
    BinaryAll,
}

/// `WITH FILLER` mode on `INITIALIZE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InitializeFillerMode {
    /// Leave `FILLER` items untouched (default).
    ExcludeFiller,
    /// `WITH FILLER` initializes `FILLER` items too.
    IncludeFiller,
}

/// `TO VALUE` vs default category zero/space mode on `INITIALIZE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InitializeValueMode {
    /// Category default (`0` / `SPACES`).
    CategoryDefault,
    /// `ALL TO VALUE` / `TO VALUE` restores Data Division `VALUE` clauses across all categories (skipping unvalued items).
    DefinedValue,
    /// `ALL TO VALUE THEN TO DEFAULT` restores `VALUE` clauses and resets unvalued items to category defaults.
    DefinedValueThenDefault,
    /// `<category> [DATA] TO VALUE` restores Data Division `VALUE` clauses only for one category.
    CategoryDefinedValue(SymbolId),
}

/// Exhaustive COBOL statement AST covering all 47 ISO/IEC 1989:2023 + dialect verbs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stmt {
    /// `ACCEPT dst [FROM ...]`
    Accept {
        /// Target variable (or screen item).
        target: DataRef,
        /// Source specification.
        source: AcceptSource,
        /// Optional extended `SCREEN` / CRT positioning and attribute clauses.
        screen_ext: Option<Box<super::super::report_screen::ScreenAcceptStmtAst>>,
        /// Optional `[NOT] ON EXCEPTION` handlers.
        handlers: EventHandlers,
        /// Source span.
        span: SourceSpan,
    },
    /// `ACCEPT OMITTED ...` single-key wait without target field (`Milestone M19`).
    AcceptOmitted(Box<super::super::report_screen::ScreenAcceptStmtAst>),
    /// `ADD a ... TO dst ...` / `ADD a ... TO b GIVING dst ...` / `ADD CORR grp1 TO grp2`
    Add {
        /// `Standard` vs `Corresponding`.
        mode: CorrespondingMode,
        /// Summand operands prior to `TO` / `GIVING`.
        operands: Vec<Expr>,
        /// Optional `TO` operand when `GIVING` is also used (`ADD A TO B GIVING C`).
        to_giving_mid: Option<Expr>,
        /// In-place `TO` targets (when `giving` is empty).
        to_targets: Vec<RoundedTarget>,
        /// `GIVING` result targets.
        giving_targets: Vec<RoundedTarget>,
        /// `ON SIZE ERROR` handlers.
        size_error: SizeErrorHandlers,
        /// Source span.
        span: SourceSpan,
    },
    /// `ALLOCATE {expr CHARACTERS | data-name} [INITIALIZED [TO expr]] [RETURNING ptr]`
    Allocate {
        /// Character count expression or `BASED` item expression.
        target: Expr,
        /// Whether `CHARACTERS` keyword was explicitly specified (`ExplicitCharacters`) vs `BasedOrDefault`.
        unit: AllocateTargetUnit,
        /// Initialization clause (`Uninitialized`, `InitializedDefault`, or `InitializedTo(Expr)`).
        initialized: AllocateInitClause,
        /// Optional `RETURNING` pointer target.
        returning: Option<DataRef>,
        /// Source span.
        span: SourceSpan,
    },
    /// `ALTER para-1 TO [PROCEED TO] para-2 ...`
    Alter {
        /// `(altered_paragraph, new_target_paragraph)` pairs.
        pairs: Vec<(QualifiedName, QualifiedName)>,
        /// Source span.
        span: SourceSpan,
    },
    /// `CALL target [USING ...] [RETURNING ...] [ON EXCEPTION/OVERFLOW ...]`
    Call {
        /// Static literal or dynamic identifier callee expression.
        callee: Expr,
        /// Argument list.
        args: Vec<CallArg>,
        /// `RETURNING` / `GIVING` disposition (`Implicit`, `Omitted`, or `Target`).
        returning: CallReturning,
        /// `ON EXCEPTION` / `ON OVERFLOW` handlers.
        handlers: EventHandlers,
        /// Source span.
        span: SourceSpan,
    },
    /// `CANCEL target ...`
    Cancel {
        /// Module name expressions to cancel.
        targets: Vec<Expr>,
        /// Source span.
        span: SourceSpan,
    },
    /// `CLOSE file ...`
    Close {
        /// Closed file connector symbols.
        files: Vec<SymbolId>,
        /// Per-file close disposition parallel to `files`.
        dispositions: Vec<CloseDispositionSpec>,
        /// Source span.
        span: SourceSpan,
    },
    /// ANSI COBOL-68 / 74 / 85 Communications Module statement (`ENABLE`, `DISABLE`, `SEND`, `RECEIVE`, `PURGE`, `ACCEPT ... COUNT`).
    Comm(Box<super::super::comm::CommStmtAst>),
    /// `COMMIT`
    Commit {
        /// Source span.
        span: SourceSpan,
    },
    /// `COMPUTE dst [ROUNDED] ... = expr [ON SIZE ERROR ...]`
    Compute {
        /// Destination targets.
        targets: Vec<RoundedTarget>,
        /// Evaluated arithmetic expression.
        expr: Expr,
        /// `ON SIZE ERROR` handlers.
        size_error: SizeErrorHandlers,
        /// Source span.
        span: SourceSpan,
    },
    /// `CONTINUE [AFTER expr SECONDS]`
    Continue {
        /// Optional GnuCOBOL/ISO delay expression.
        after_seconds: Option<Expr>,
        /// Source span.
        span: SourceSpan,
    },
    /// `DELETE file [RECORD] [INVALID KEY ...]` or `DELETE FILE file ...`
    Delete {
        /// Target file connector(s).
        files: Vec<SymbolId>,
        /// `Record` vs `PhysicalFile` (`DELETE FILE`).
        kind: DeleteKind,
        /// `INVALID KEY` / `EXCEPTION` handlers.
        handlers: EventHandlers,
        /// Source span.
        span: SourceSpan,
    },
    /// `DISPLAY expr ... [UPON dev] [WITH NO ADVANCING]`
    Display {
        /// Displayed expressions.
        operands: Vec<Expr>,
        /// Optional `UPON` device/mnemonic symbol.
        upon: Option<SymbolId>,
        /// Newline policy.
        advancing: DisplayAdvancing,
        /// Optional extended `SCREEN` / CRT positioning and per-item clauses.
        screen_ext: Option<Box<super::super::report_screen::ScreenDisplayStmtAst>>,
        /// Optional `ON EXCEPTION` handlers.
        handlers: EventHandlers,
        /// Source span.
        span: SourceSpan,
    },
    /// `DIVIDE a {INTO | BY} b [GIVING ...] [REMAINDER ...] [ON SIZE ERROR ...]`
    Divide {
        /// `Into` (`b / a`) vs `By` (`a / b`).
        orientation: DivideOrientation,
        /// First operand (`a`).
        lhs: Expr,
        /// Second operand (`b`, when `GIVING` is present).
        rhs: Option<Expr>,
        /// In-place `INTO` targets (when `GIVING` is absent).
        into_targets: Vec<RoundedTarget>,
        /// `GIVING` quotient targets.
        giving_targets: Vec<RoundedTarget>,
        /// Optional `REMAINDER` target.
        remainder: Option<DataRef>,
        /// `ON SIZE ERROR` handlers.
        size_error: SizeErrorHandlers,
        /// Source span.
        span: SourceSpan,
    },
    /// `ENTRY "name" [USING ...]`
    Entry {
        /// Entry point literal symbol.
        entry_name: SymbolId,
        /// Formal parameters.
        using_params: Vec<UsingParam>,
        /// Source span.
        span: SourceSpan,
    },
    /// `ENTRY FOR GO [TO] name` jumpable label extension.
    EntryForGoTo {
        /// Entry label symbol.
        entry_name: SymbolId,
        /// Source span.
        span: SourceSpan,
    },
    /// `EVALUATE subject [ALSO ...] WHEN ... [WHEN OTHER ...] END-EVALUATE`
    Evaluate {
        /// Evaluated subjects.
        subjects: Vec<EvaluateSubject>,
        /// `WHEN` branches.
        branches: Vec<EvaluateWhenBranch>,
        /// Optional `WHEN OTHER` fallback statements.
        when_other: Vec<Self>,
        /// Source span.
        span: SourceSpan,
    },
    /// `EXHIBIT [NAMED] [CHANGED] expr ... [UPON device]`
    Exhibit {
        /// `ValuesOnly` vs `Named` (`NAME = value`).
        named: ExhibitNamedMode,
        /// `Always` vs `ChangedOnly`.
        changed: ExhibitChangedMode,
        /// Exhibited expressions.
        operands: Vec<Expr>,
        /// Optional `UPON` device/mnemonic symbol.
        upon: Option<SymbolId>,
        /// Source span.
        span: SourceSpan,
    },
    /// `EXIT [PROGRAM | PARAGRAPH | SECTION | PERFORM [CYCLE] | FUNCTION | METHOD]`
    Exit {
        /// Exit target flavor.
        kind: ExitKind,
        /// Source span.
        span: SourceSpan,
    },
    /// `FREE ptr ...`
    Free {
        /// Pointer or `BASED` item targets to deallocate.
        targets: Vec<DataRef>,
        /// Source span.
        span: SourceSpan,
    },
    /// `GENERATE report-or-detail-name`
    Generate {
        /// Report or detail group identifier.
        target: SymbolId,
        /// Source span.
        span: SourceSpan,
    },
    /// `GO TO [proc ...] [DEPENDING ON expr]`
    GoTo {
        /// Target procedure names (0 for `ALTER`able bare `GO TO.`, 1 for unconditional, N for `DEPENDING ON`).
        targets: Vec<QualifiedName>,
        /// Optional 1-based `DEPENDING ON` selector expression.
        depending_on: Option<Expr>,
        /// Source span.
        span: SourceSpan,
    },
    /// `GO [TO] ENTRY name ... [DEPENDING [ON] expr]` jump extension.
    GoToEntry {
        /// Target `(entry_name, span)` pairs.
        targets: Vec<(SymbolId, SourceSpan)>,
        /// Optional 1-based `DEPENDING ON` selector expression.
        depending_on: Option<Expr>,
        /// Source span.
        span: SourceSpan,
    },
    /// `GOBACK [RETURNING expr]`
    Goback {
        /// Optional return status expression.
        returning: Option<Expr>,
        /// Source span.
        span: SourceSpan,
    },
    /// `IF cond [THEN] ... [ELSE ...] [END-IF]`
    If {
        /// Condition predicate.
        condition: Condition,
        /// `THEN` statements (`NEXT SENTENCE` represented as `Stmt::NextSentence`).
        then_body: Vec<Self>,
        /// `ELSE` statements.
        else_body: Vec<Self>,
        /// Source span.
        span: SourceSpan,
    },
    /// `INITIALIZE target ... [WITH FILLER] [REPLACING ...] [TO VALUE]`
    Initialize {
        /// Target items.
        targets: Vec<DataRef>,
        /// `WITH FILLER` setting.
        filler: InitializeFillerMode,
        /// `CategoryDefault` vs `DefinedValue`.
        value_mode: InitializeValueMode,
        /// Optional `(category_sym, replacement_expr)` rules.
        replacing: Vec<(SymbolId, Expr)>,
        /// Source span.
        span: SourceSpan,
    },
    /// `INITIATE report-name ...`
    Initiate {
        /// Report descriptors to initiate.
        reports: Vec<SymbolId>,
        /// Source span.
        span: SourceSpan,
    },
    /// `INSPECT target TALLYING / REPLACING / CONVERTING ...`
    Inspect {
        /// Inspected data item or expression.
        target: Expr,
        /// Ordered `TALLYING` / `REPLACING` / `CONVERTING` operations.
        operations: Vec<InspectOperation>,
        /// Source span.
        span: SourceSpan,
    },
    /// `INVOKE receiver "method" [USING ...] [RETURNING ...]`
    Invoke {
        /// Object or class receiver.
        receiver: Expr,
        /// Method name expression/literal.
        method: Expr,
        /// Arguments.
        args: Vec<CallArg>,
        /// Optional `RETURNING` target.
        returning: Option<DataRef>,
        /// Source span.
        span: SourceSpan,
    },
    /// `JSON GENERATE dst FROM src [COUNT IN cnt] ... [ON EXCEPTION ...]`
    JsonGenerate {
        /// Output JSON buffer.
        destination: DataRef,
        /// Source COBOL group/item.
        source: DataRef,
        /// Optional character/byte count target.
        count_in: Option<DataRef>,
        /// `NAME [OF] item [IS] {literal | OMITTED}` overrides.
        name_mappings: Vec<MarkupNameClause>,
        /// `SUPPRESS ...` clauses.
        suppress_clauses: Vec<MarkupSuppressClause>,
        /// `CONVERTING item TO [JSON] BOOLEAN ...` clauses.
        converting_clauses: Vec<JsonBoolClause>,
        /// Exception handlers.
        handlers: EventHandlers,
        /// Source span.
        span: SourceSpan,
    },
    /// `JSON PARSE src INTO dst ... [ON EXCEPTION ...]`
    JsonParse {
        /// Input JSON text item.
        source: Expr,
        /// Target COBOL group/item.
        destination: DataRef,
        /// `[WITH] DETAIL` anomaly reporting mode.
        detail: JsonDetailPresence,
        /// `NAME [OF] item [IS] {literal | OMITTED}` overrides.
        name_mappings: Vec<MarkupNameClause>,
        /// `SUPPRESS ...` clauses.
        suppress_clauses: Vec<MarkupSuppressClause>,
        /// `CONVERTING item FROM [JSON] BOOLEAN ...` clauses.
        converting_clauses: Vec<JsonBoolClause>,
        /// Exception handlers.
        handlers: EventHandlers,
        /// Source span.
        span: SourceSpan,
    },
    /// `MERGE sd-file ON {ASCENDING|DESCENDING} KEY ... USING f1 f2 ... {GIVING ... | OUTPUT PROCEDURE ...}`
    Merge {
        /// `SD` sort-merge file symbol.
        sd_file: SymbolId,
        /// Key specifications `(order, key_refs)`.
        keys: Vec<(KeyOrder, Vec<DataRef>)>,
        /// Optional `COLLATING SEQUENCE` alphabet.
        collating_sequence: Option<SymbolId>,
        /// Input `USING` files.
        using_files: Vec<SymbolId>,
        /// Output `GIVING` files.
        giving_files: Vec<SymbolId>,
        /// Optional `OUTPUT PROCEDURE` `(start, optional_thru)`.
        output_proc: Option<(QualifiedName, Option<QualifiedName>)>,
        /// Source span.
        span: SourceSpan,
    },
    /// `MOVE [CORRESPONDING] src TO dst ...`
    Move {
        /// `Standard` vs `Corresponding`.
        mode: CorrespondingMode,
        /// Source expression or group.
        source: Expr,
        /// Destination target(s).
        targets: Vec<DataRef>,
        /// Source span.
        span: SourceSpan,
    },
    /// `MULTIPLY a BY b ... [GIVING dst ...] [ON SIZE ERROR ...]`
    Multiply {
        /// Multiplicand (`a`).
        lhs: Expr,
        /// Multiplier (`b`, when `GIVING` is present).
        rhs: Option<Expr>,
        /// In-place `BY` targets (when `GIVING` is empty).
        by_targets: Vec<RoundedTarget>,
        /// `GIVING` product targets.
        giving_targets: Vec<RoundedTarget>,
        /// `ON SIZE ERROR` handlers.
        size_error: SizeErrorHandlers,
        /// Source span.
        span: SourceSpan,
    },
    /// `NEXT SENTENCE`
    NextSentence {
        /// Source span.
        span: SourceSpan,
    },
    /// `OPEN {INPUT | OUTPUT | I-O | EXTEND} file ...`
    Open {
        /// `(open_mode, file_name)` pairs.
        entries: Vec<(OpenMode, SymbolId)>,
        /// Per-entry open options parallel to `entries`.
        options: Vec<OpenOptionSpec>,
        /// Per-entry `RETRY` lock-wait specifications parallel to `entries`.
        retries: Vec<FileRetryPhrase>,
        /// Source span.
        span: SourceSpan,
    },
    /// Inline `PERFORM [control] body... END-PERFORM`
    PerformInline {
        /// Iteration control (`Once`, `Times`, `Until`, `Varying`).
        control: PerformControl,
        /// Loop body statements.
        body: Vec<Self>,
        /// Source span.
        span: SourceSpan,
    },
    /// Out-of-line `PERFORM proc-1 [{THRU|THROUGH} proc-2] [control]`
    PerformOutofLine {
        /// Starting paragraph or section.
        start: QualifiedName,
        /// Optional inclusive ending paragraph or section.
        thru: Option<QualifiedName>,
        /// Iteration control.
        control: PerformControl,
        /// Source span.
        span: SourceSpan,
    },
    /// `RAISE [EXCEPTION ec-name | obj]`
    Raise {
        /// Optional raised exception or object symbol/expr.
        target: Option<Expr>,
        /// Source span.
        span: SourceSpan,
    },
    /// `READ file [NEXT | PREVIOUS] [RECORD] [INTO dst] [KEY IS key] [AT END / INVALID KEY ...]`
    Read {
        /// File connector symbol.
        file: SymbolId,
        /// `NextOrDefault`, `ExplicitNext`, `Previous`, or `Random`.
        direction: ReadDirection,
        /// Optional `INTO` working-storage destination.
        into: Option<DataRef>,
        /// Optional `KEY IS` reference.
        key: Option<DataRef>,
        /// Explicit record lock modifier (`WITH LOCK`, `WITH NO LOCK`, etc.).
        lock_mode: ReadLockSpec,
        /// Optional `RETRY` lock-wait phrase (`RETRY n SECONDS` / `RETRY FOREVER`).
        retry: FileRetryPhrase,
        /// `AT END` / `INVALID KEY` handlers.
        handlers: EventHandlers,
        /// Source span.
        span: SourceSpan,
    },
    /// `RELEASE record-name [FROM src]`
    Release {
        /// `SD` record item.
        record: DataRef,
        /// Optional `FROM` source expression.
        from: Option<Expr>,
        /// Source span.
        span: SourceSpan,
    },
    /// `RESUME [AT NEXT STATEMENT | AT proc-name]`
    Resume {
        /// Optional resume target procedure (`None` = `NEXT STATEMENT`).
        target: Option<QualifiedName>,
        /// Source span.
        span: SourceSpan,
    },
    /// `RETURN sd-file [RECORD] [INTO dst] AT END ... [NOT AT END ...]`
    Return {
        /// `SD` file connector symbol.
        sd_file: SymbolId,
        /// Optional `INTO` destination.
        into: Option<DataRef>,
        /// `AT END` / `NOT AT END` handlers.
        handlers: EventHandlers,
        /// Lookahead span immediately following `RETURN sd-file [RECORD] [INTO dst]`.
        header_end_span: SourceSpan,
        /// Source span.
        span: SourceSpan,
    },
    /// `REWRITE record-name [FROM src] [INVALID KEY ...]` or `REWRITE FILE file-name FROM src`
    Rewrite {
        /// File record item (or file name when `target_mode == WriteTargetMode::FileName`).
        record: DataRef,
        /// Whether `REWRITE FILE file-name` syntax was used.
        target_mode: WriteTargetMode,
        /// Optional `FROM` source expression.
        from: Option<Expr>,
        /// Explicit post-rewrite record lock release/hold modifier (`WITH NO LOCK` / `WITH KEPT LOCK`).
        lock_mode: RewriteLockSpec,
        /// Optional `RETRY` lock-wait phrase (`RETRY n SECONDS` / `RETRY FOREVER`).
        retry: FileRetryPhrase,
        /// `INVALID KEY` handlers.
        handlers: EventHandlers,
        /// Source span.
        span: SourceSpan,
    },
    /// `ROLLBACK`
    Rollback {
        /// Source span.
        span: SourceSpan,
    },
    /// `SEARCH [ALL] table [VARYING idx] [AT END ...] WHEN cond ...`
    Search {
        /// `Serial` vs `BinaryAll`.
        mode: SearchMode,
        /// Table item reference.
        table: DataRef,
        /// Optional `VARYING` index/identifier.
        varying: Option<DataRef>,
        /// Optional `AT END` statements.
        at_end: Vec<Self>,
        /// `(condition, statements)` `WHEN` arms.
        when_arms: Vec<(Condition, Vec<Self>)>,
        /// Source span.
        span: SourceSpan,
    },
    /// `SET ...` (indexes, pointers, `88` condition-names, switches, environment).
    Set {
        /// Sub-operations executed left-to-right.
        actions: Vec<SetAction>,
        /// Source span.
        span: SourceSpan,
    },
    /// File `SORT sd-file ON KEY ... {USING ... | INPUT PROCEDURE ...} {GIVING ... | OUTPUT PROCEDURE ...}`
    SortFile {
        /// `SD` file symbol.
        sd_file: SymbolId,
        /// Key specifications.
        keys: Vec<(KeyOrder, Vec<DataRef>)>,
        /// `WITH DUPLICATES IN ORDER` flag (`TruthValue::True` when specified).
        duplicates_in_order: TruthValue,
        /// Optional `COLLATING SEQUENCE` alphabet.
        collating_sequence: Option<SymbolId>,
        /// Input `USING` files.
        using_files: Vec<SymbolId>,
        /// Optional `INPUT PROCEDURE` `(start, optional_thru)`.
        input_proc: Option<(QualifiedName, Option<QualifiedName>)>,
        /// Output `GIVING` files.
        giving_files: Vec<SymbolId>,
        /// Optional `OUTPUT PROCEDURE` `(start, optional_thru)`.
        output_proc: Option<(QualifiedName, Option<QualifiedName>)>,
        /// Source span.
        span: SourceSpan,
    },
    /// In-memory table `SORT table-name [ON {ASCENDING|DESCENDING} KEY ...] [WITH DUPLICATES] [[COLLATING] SEQUENCE IS alpha]`
    SortTable {
        /// Table item reference.
        table: DataRef,
        /// Optional explicit keys (uses `OCCURS` keys when empty).
        keys: Vec<(KeyOrder, Vec<DataRef>)>,
        /// `WITH DUPLICATES IN ORDER`.
        duplicates_in_order: TruthValue,
        /// Optional `[COLLATING] SEQUENCE` alphabet/code-name symbol.
        collating_sequence: Option<SymbolId>,
        /// Source span.
        span: SourceSpan,
    },
    /// `START file [FIRST | LAST | KEY IS rel_op key [WITH SIZE/LENGTH n]] [INVALID KEY ...]`
    Start {
        /// File connector symbol.
        file: SymbolId,
        /// Optional `(RelOp, key_ref)` positioning relation.
        key_rel: Option<(RelOp, DataRef)>,
        /// Positioning mode (`KeyRelation`, `First`, or `Last`).
        position: StartPositionSpec,
        /// Optional `WITH SIZE/LENGTH expr` partial key byte length.
        key_length: Option<Expr>,
        /// `INVALID KEY` handlers.
        handlers: EventHandlers,
        /// Source span.
        span: SourceSpan,
    },
    /// `STOP {RUN [RETURNING/GIVING expr] | literal}`
    Stop {
        /// `StopRun(optional_status)` vs `StopLiteral(expr)`.
        kind: StopKind,
        /// Source span.
        span: SourceSpan,
    },
    /// `STRING src ... DELIMITED BY ... INTO dst [WITH POINTER ptr] [ON OVERFLOW ...]`
    StringVerb {
        /// Source groups.
        groups: Vec<StringSourceGroup>,
        /// Destination field.
        into: DataRef,
        /// Optional `WITH POINTER` 1-based position variable.
        pointer: Option<DataRef>,
        /// `ON OVERFLOW` / `NOT ON OVERFLOW` handlers.
        handlers: EventHandlers,
        /// Source span.
        span: SourceSpan,
    },
    /// `SUBTRACT a ... FROM dst ... [GIVING ...] [ON SIZE ERROR ...]` or `SUBTRACT CORR a FROM b`
    Subtract {
        /// `Standard` vs `Corresponding`.
        mode: CorrespondingMode,
        /// Subtrahend expressions.
        subtrahends: Vec<Expr>,
        /// Minuend expression when `GIVING` is used (`SUBTRACT A FROM B GIVING C`).
        from_giving_minuend: Option<Expr>,
        /// In-place `FROM` targets (when `GIVING` is empty).
        from_targets: Vec<RoundedTarget>,
        /// `GIVING` difference targets.
        giving_targets: Vec<RoundedTarget>,
        /// `ON SIZE ERROR` handlers.
        size_error: SizeErrorHandlers,
        /// Source span.
        span: SourceSpan,
    },
    /// `SUPPRESS [PRINTING]`
    Suppress {
        /// Source span.
        span: SourceSpan,
    },
    /// `TERMINATE report-name ...`
    Terminate {
        /// Report descriptors to terminate.
        reports: Vec<SymbolId>,
        /// Source span.
        span: SourceSpan,
    },
    /// `TRANSFORM target CHARACTERS FROM from-alpha TO to-alpha`
    Transform {
        /// Transformed field.
        target: DataRef,
        /// Source alphabet expression.
        from: Expr,
        /// Replacement alphabet expression.
        to: Expr,
        /// Source span.
        span: SourceSpan,
    },
    /// `UNLOCK file [RECORD | RECORDS]`
    Unlock {
        /// Unlocked file connector symbol.
        file: SymbolId,
        /// Source span.
        span: SourceSpan,
    },
    /// `UNSTRING src [DELIMITED BY ...] INTO ... [WITH POINTER ptr] [TALLYING IN tally] [ON OVERFLOW ...]`
    Unstring {
        /// Source string field.
        source: DataRef,
        /// Delimiter patterns.
        delimiters: Vec<UnstringDelimiter>,
        /// Destination receiver fields.
        targets: Vec<UnstringTarget>,
        /// Optional `WITH POINTER` position variable.
        pointer: Option<DataRef>,
        /// Optional `TALLYING IN` field counter.
        tallying: Option<DataRef>,
        /// `ON OVERFLOW` / `NOT ON OVERFLOW` handlers.
        handlers: EventHandlers,
        /// Source span.
        span: SourceSpan,
    },
    /// `VALIDATE target ...`
    Validate {
        /// Validated data items.
        targets: Vec<DataRef>,
        /// Source span.
        span: SourceSpan,
    },
    /// `WRITE [FILE] record-or-file [FROM src] [{BEFORE|AFTER} ADVANCING ...] [AT EOP / INVALID KEY ...]`
    Write {
        /// Record data reference (or file name when `target_mode == WriteTargetMode::FileName`).
        record: DataRef,
        /// Whether `WRITE FILE file-name` syntax was used.
        target_mode: WriteTargetMode,
        /// Optional `FROM` source expression.
        from: Option<Expr>,
        /// Optional advancing specification `(Before|After, expr_or_page)`.
        advancing: Option<(BoundSide, Expr)>,
        /// Distinguishes `AT END-OF-PAGE` from `INVALID KEY` handler clauses.
        handler_kind: WriteHandlerKind,
        /// `AT END-OF-PAGE` / `INVALID KEY` handlers.
        handlers: EventHandlers,
        /// Source span.
        span: SourceSpan,
    },
    /// `XML GENERATE dst FROM src [COUNT IN cnt] ... [ON EXCEPTION ...]`
    XmlGenerate {
        /// Output XML buffer.
        destination: DataRef,
        /// Source COBOL group/item.
        source: DataRef,
        /// Optional count output variable.
        count_in: Option<DataRef>,
        /// Optional `[WITH] ENCODING expr` specification.
        encoding: Option<Box<Expr>>,
        /// `[WITH] XML-DECLARATION` presence.
        xml_declaration: XmlDeclPresence,
        /// `[WITH] ATTRIBUTES` presence.
        attributes: XmlAttrPresence,
        /// Optional `NAMESPACE [IS] expr` URI.
        namespace: Option<Box<Expr>>,
        /// Optional `NAMESPACE-PREFIX [IS] expr` prefix.
        namespace_prefix: Option<Box<Expr>>,
        /// `NAME [OF] item [IS] {literal | OMITTED}` overrides.
        name_mappings: Vec<MarkupNameClause>,
        /// `TYPE [OF] item [IS] {ATTRIBUTE | ELEMENT | CONTENT}` overrides.
        type_mappings: Vec<XmlTypeClause>,
        /// `SUPPRESS ...` clauses.
        suppress_clauses: Vec<MarkupSuppressClause>,
        /// Exception handlers.
        handlers: EventHandlers,
        /// Lookahead terminator span immediately following the `XML GENERATE` body.
        end_span: SourceSpan,
        /// Source span.
        span: SourceSpan,
    },
    /// CODASYL `COBOL-60`..=`COBOL-74` `ENTER language-name [routine-name]` inter-language context verb.
    Enter {
        /// Target language name symbol (e.g. `COBOL`, `LINKAGE`, `FORTRAN`).
        language: SymbolId,
        /// Optional foreign routine symbol when switching out of `COBOL`.
        routine: Option<SymbolId>,
        /// Source span.
        span: SourceSpan,
    },
    /// CODASYL `COBOL-61`..=`COBOL-68` `SEEK file-name [RECORD]` mass-storage positioning verb.
    Seek {
        /// File connector symbol.
        file: SymbolId,
        /// Source span.
        span: SourceSpan,
    },
    /// `XML PARSE src PROCESSING PROCEDURE proc-1 [THRU proc-2] [ON EXCEPTION ...]`
    XmlParse {
        /// Input XML document expression.
        source: Expr,
        /// Optional `[WITH] ENCODING expr` specification.
        encoding: Option<Expr>,
        /// Optional `RETURNING NATIONAL` mode.
        returning_national: XmlNationalReturn,
        /// Optional `VALIDATING [WITH] [FILE] expr` schema target.
        validating: Option<Expr>,
        /// Whether `FILE` was explicitly specified in `VALIDATING [WITH] [FILE]`.
        validating_kind: XmlValidatingTargetKind,
        /// Processing procedure `(start, optional_thru)`.
        processing_proc: (QualifiedName, Option<QualifiedName>),
        /// Exception handlers.
        handlers: EventHandlers,
        /// Source span.
        span: SourceSpan,
    },
    /// ISO/IEC 1989:2023 Asynchronous Execution (`CALL/PERFORM ... ASYNC`, `WAIT FOR`) and MCS (`SEND`, `RECEIVE`).
    Cobol2023(Box<super::super::cobol2023::Cobol2023StmtAst>),
}
