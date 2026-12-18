//! Lexical scope tree, `GLOBAL`/`IS COMMON` visibility, special registers, and qualified path resolution.

use std::collections::{BTreeMap, BTreeSet};

use coblang_common::{
    ByteLength, ByteOffset, DataItemId, Dialect, DigitCount, ExpansionId, FileConnectorId, FileId,
    LevelNumber, ProcedureId, Result, ScaleFactor, ScopeId, SourceSpan, SymbolId,
};
use coblang_diag::{
    Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig, SymbolInterner, WarningGroup,
};
use coblang_hir::{
    BinaryEndianness, BlankZeroSpec, DynamicOdoPresence, HirCondition88, HirConstValue,
    HirDataItem, HirFigurative, HirStorageSection, HirTruthValue, HirType, JustifiedSpec,
    NumericSignSpec, Signedness, TruncationPolicy,
};
use coblang_syntax::ast::{
    CommonVisibility, CompilationGroup, CompilationUnit, FunctionUnit, GlobalVisibility,
    ProcedureDivision, ProgramUnit, PrototypeKind,
};

/// Resolved target of a Data Division or `SPECIAL-NAMES` identifier lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedSymbol {
    /// Storage data item or `INDEXED BY` index item (`DataItemId`).
    DataItem(DataItemId),
    /// Level-`88` condition-name index into `conditions_88`.
    Condition88(usize),
    /// Compile-time level-`78` or `01 CONSTANT` value.
    Constant(HirConstValue),
    /// `SPECIAL-NAMES` switch-status condition (`ON STATUS` / `OFF STATUS`).
    SwitchCondition {
        /// Switch slot (`0..=36`).
        switch_index: u8,
        /// Expected switch state (`True` for `ON`, `False` for `OFF`).
        expected: HirTruthValue,
    },
    /// File connector (`FD`/`SD`/`SELECT`).
    File(FileConnectorId),
}

/// Candidate registration inside a [`ScopeSymbols`] table.
#[derive(Debug, Clone)]
pub struct SymbolCandidate {
    /// Resolved entity kind.
    pub target: ResolvedSymbol,
    /// Ordered ancestor qualifier chain (`[parent_group, ..., file_name]`, uppercase symbols).
    pub qualifiers: Vec<SymbolId>,
    /// Visibility to contained nested programs (`Local` vs `Global`).
    pub visibility: GlobalVisibility,
}

/// Section-sensitive paragraph or section lookup query passed to [`SymbolTable::resolve_procedure_in_section`].
#[derive(Debug, Clone, Copy)]
pub struct SectionProcedureLookup {
    /// Current program lexical [`ScopeId`].
    pub scope: ScopeId,
    /// Target paragraph or section symbol.
    pub name: SymbolId,
    /// Explicit `IN`/`OF` section qualifier, if any.
    pub section_qual: Option<SymbolId>,
    /// Enclosing `SECTION` symbol of the referencing statement, if any.
    pub current_section: Option<SymbolId>,
    /// Whether `-Wgoto-section` and `-Wgoto-different-section` flow warnings should be emitted.
    pub emit_goto_warnings: bool,
    /// Reference source span.
    pub span: SourceSpan,
}

/// Registered paragraph or section entry in `PROCEDURE DIVISION`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcedureEntry {
    /// Assigned [`ProcedureId`].
    pub id: ProcedureId,
    /// Paragraph or section name symbol.
    pub name: SymbolId,
    /// Optional enclosing `SECTION` name symbol (`None` for section headers or unsectioned paragraphs).
    pub section: Option<SymbolId>,
}

/// Symbol bindings owned by a single program/function/method lexical scope.
#[derive(Debug, Clone, Default)]
pub struct ScopeSymbols {
    /// Scope identifier.
    pub scope_id: Option<ScopeId>,
    /// Optional enclosing parent scope (`Some` for nested programs).
    pub parent_scope: Option<ScopeId>,
    /// Data, condition-88, constant, index, and file candidates keyed by leaf `SymbolId`.
    pub by_name: BTreeMap<SymbolId, Vec<SymbolCandidate>>,
    /// User-defined `SPECIAL-NAMES` `CLASS` names.
    pub custom_classes: BTreeSet<SymbolId>,
    /// Declared `ALPHABET` names.
    pub alphabets: BTreeSet<SymbolId>,
    /// Declared device mnemonics.
    pub device_mnemonics: BTreeSet<SymbolId>,
    /// Mapping from user-defined device mnemonic `SymbolId` to underlying system device `SymbolId`.
    pub device_mnemonic_targets: BTreeMap<SymbolId, SymbolId>,
    /// Optional `(low_value_byte, high_value_byte)` extremes for an active `PROGRAM COLLATING SEQUENCE`.
    pub collating_extremes: Option<(u8, u8)>,
    /// Unknown `ACCEPT FROM` / `DISPLAY UPON` device symbols already diagnosed in this scope.
    pub reported_unknown_devices: std::cell::RefCell<BTreeSet<SymbolId>>,
    /// Contained child program names `(name, ScopeId, is_common)`.
    pub child_programs: Vec<(SymbolId, ScopeId, bool)>,
    /// Procedure Division paragraphs and sections in declaration order.
    pub procedures: Vec<ProcedureEntry>,
}

/// Multi-scope symbol table for a compilation group.
#[derive(Debug, Default)]
pub struct SymbolTable {
    /// Arena of [`ScopeSymbols`] indexed by `ScopeId::as_u32()`.
    scopes: Vec<ScopeSymbols>,
    /// Compilation-group level-`78 ... GLOBAL` constants visible across sibling `PROGRAM-ID` units.
    group_global_constants: BTreeMap<SymbolId, HirConstValue>,
    /// Tracks `(scope, base, qualifiers)` tuples already diagnosed as hard undefined errors.
    reported_undefined: std::cell::RefCell<BTreeSet<(ScopeId, SymbolId, Vec<SymbolId>)>>,
    /// Tracks `(scope, base, qualifiers)` tuples diagnosed inside downgraded unreachable branches (`-Wignored-error`).
    ignored_undefined: std::cell::RefCell<BTreeSet<(ScopeId, SymbolId, Vec<SymbolId>)>>,
    /// `true` while lowering a statically unreachable branch whose errors will be downgraded under `-Wignored-error`.
    in_ignored_branch: std::cell::Cell<bool>,
}

impl SymbolTable {
    /// Returns `true` when lowering is currently inside a downgraded unreachable branch.
    #[must_use]
    pub const fn in_ignored_branch(&self) -> bool {
        self.in_ignored_branch.get()
    }

    /// Updates the unreachable-branch flag and returns the previous value.
    ///
    /// # Arguments
    ///
    /// * `active` - New unreachable-branch flag state.
    pub const fn set_in_ignored_branch(&self, active: bool) -> bool {
        self.in_ignored_branch.replace(active)
    }

    /// Records an undefined `(scope, base, qualifiers)` tuple and returns `true` when a diagnostic should be emitted.
    ///
    /// # Arguments
    ///
    /// * `scope` - Enclosing lexical [`ScopeId`].
    /// * `base` - Base identifier [`SymbolId`].
    /// * `qualifiers` - `IN`/`OF` qualifier [`SymbolId`] chain.
    fn should_report_undefined(
        &self,
        scope: ScopeId,
        base: SymbolId,
        qualifiers: Vec<SymbolId>,
    ) -> bool {
        let key = (scope, base, qualifiers);
        if self.reported_undefined.borrow().contains(&key) {
            return false;
        }
        if self.in_ignored_branch.get() {
            self.ignored_undefined.borrow_mut().insert(key)
        } else {
            self.reported_undefined.borrow_mut().insert(key)
        }
    }
    /// Registers a compilation-group level-`78 ... GLOBAL` constant visible to subsequent sibling units.
    ///
    /// # Arguments
    ///
    /// * `name` - Constant identifier [`SymbolId`].
    /// * `value` - Evaluated [`HirConstValue`].
    pub fn insert_group_global_constant(&mut self, name: SymbolId, value: HirConstValue) {
        self.group_global_constants.insert(name, value);
    }

    /// Allocates a new [`ScopeId`] with optional `parent` scope.
    ///
    /// # Arguments
    ///
    /// * `parent` - Enclosing program scope for nested subprograms.
    #[must_use]
    pub fn create_scope(&mut self, parent: Option<ScopeId>) -> ScopeId {
        let raw = u32::try_from(self.scopes.len()).unwrap_or(u32::MAX);
        let id = ScopeId::new(raw);
        self.scopes.push(ScopeSymbols {
            scope_id: Some(id),
            parent_scope: parent,
            ..ScopeSymbols::default()
        });
        id
    }

    /// Returns an immutable reference to `scope`'s [`ScopeSymbols`].
    ///
    /// # Arguments
    ///
    /// * `scope` - Target scope handle.
    #[must_use]
    pub fn scope(&self, scope: ScopeId) -> Option<&ScopeSymbols> {
        self.scopes.get(scope.as_u32() as usize)
    }

    /// Returns a mutable reference to `scope`'s [`ScopeSymbols`].
    ///
    /// # Arguments
    ///
    /// * `scope` - Target scope handle.
    #[must_use]
    pub fn scope_mut(&mut self, scope: ScopeId) -> Option<&mut ScopeSymbols> {
        self.scopes.get_mut(scope.as_u32() as usize)
    }

    /// Registers a named data, condition, constant, or file symbol in `scope`.
    ///
    /// # Arguments
    ///
    /// * `scope` - Owning lexical scope.
    /// * `name` - Leaf identifier symbol.
    /// * `candidate` - Candidate entry with qualifiers and `GLOBAL` visibility.
    pub fn insert_symbol(&mut self, scope: ScopeId, name: SymbolId, candidate: SymbolCandidate) {
        if let Some(sc) = self.scope_mut(scope) {
            sc.by_name.entry(name).or_default().push(candidate);
        }
    }

    /// Populates standard ISO / `GnuCOBOL` / `gcobol` implicit special registers into `scope` and `items`.
    ///
    /// # Arguments
    ///
    /// * `scope` - Program scope ID.
    /// * `items` - Program's `HirDataItem` arena.
    /// * `interner` - Shared [`SymbolInterner`].
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError`] if symbol interning fails.
    pub fn inject_special_registers(
        &mut self,
        scope: ScopeId,
        items: &mut Vec<HirDataItem>,
        interner: &mut SymbolInterner,
    ) -> Result<()> {
        let synth_span = SourceSpan::new(
            FileId::new(0),
            ByteOffset::ZERO,
            ByteLength::ZERO,
            ExpansionId::ROOT,
        );
        let s9_9 = HirType::BinaryInt {
            byte_width: 4,
            digits: DigitCount::try_new(9).unwrap_or(DigitCount::ONE),
            scale: ScaleFactor::ZERO,
            sign: Signedness::Signed,
            endian: BinaryEndianness::Native,
            trunc: TruncationPolicy::FullBinaryRange,
        };
        let s9_9_pic = HirType::BinaryInt {
            byte_width: 4,
            digits: DigitCount::try_new(9).unwrap_or(DigitCount::ONE),
            scale: ScaleFactor::ZERO,
            sign: Signedness::Signed,
            endian: BinaryEndianness::Native,
            trunc: TruncationPolicy::TruncateToPic,
        };
        let tally_sym = interner.intern("TALLY")?;
        if self.resolve_symbol_silent(scope, tally_sym, &[]).is_none() {
            let tally_ty = HirType::BinaryInt {
                byte_width: 4,
                digits: DigitCount::try_new(5).unwrap_or(DigitCount::ONE),
                scale: ScaleFactor::ZERO,
                sign: Signedness::Unsigned,
                endian: BinaryEndianness::Native,
                trunc: TruncationPolicy::TruncateToPic,
            };
            self.register_special_item_sym(
                scope,
                tally_sym,
                (tally_ty, 4),
                GlobalVisibility::Global,
                synth_span,
                items,
            );
        }
        let int_regs = [
            "NUMBER-OF-CALL-PARAMETERS",
            "LINAGE-COUNTER",
            "PAGE-COUNTER",
            "LINE-COUNTER",
            "PRINT-SWITCH",
        ];
        for reg in int_regs {
            self.register_special_item(scope, reg, (s9_9.clone(), 4), synth_span, items, interner)?;
        }
        for reg in [
            "RETURN-CODE",
            "SORT-RETURN",
            "XML-CODE",
            "XML-INFORMATION",
            "JSON-CODE",
            "JSON-STATUS",
        ] {
            let reg_res = self.register_special_item(
                scope,
                reg,
                (s9_9_pic.clone(), 4),
                synth_span,
                items,
                interner,
            );
            reg_res?;
        }

        self.register_crt_status_special_register(scope, synth_span, items, interner)?;
        self.register_string_and_object_special_registers(scope, synth_span, items, interner)?;
        self.register_debug_item_group(scope, synth_span, items, interner)?;
        Ok(())
    }

    /// Registers string (`WHEN-COMPILED`, `XML-*`) and `EXCEPTION-OBJECT` special registers into `scope`.
    ///
    /// # Arguments
    ///
    /// * `scope` - Target lexical [`ScopeId`].
    /// * `synth_span` - Synthetic zero-length [`SourceSpan`].
    /// * `items` - Program [`HirDataItem`] arena.
    /// * `interner` - Shared [`SymbolInterner`].
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError`] if symbol interning fails.
    fn register_string_and_object_special_registers(
        &mut self,
        scope: ScopeId,
        synth_span: SourceSpan,
        items: &mut Vec<HirDataItem>,
        interner: &mut SymbolInterner,
    ) -> Result<()> {
        let str_regs = [
            ("WHEN-COMPILED", 16_u32),
            ("XML-EVENT", 30_u32),
            ("XML-TEXT", 256_u32),
            ("XML-NTEXT", 256_u32),
            ("XML-NAMESPACE", 256_u32),
            ("XML-NNAMESPACE", 256_u32),
            ("XML-NAMESPACE-PREFIX", 256_u32),
            ("XML-NNAMESPACE-PREFIX", 256_u32),
        ];
        for (reg, len) in str_regs {
            let ty = HirType::Alphanumeric {
                byte_len: len,
                justified: JustifiedSpec::Left,
            };
            self.register_special_item(scope, reg, (ty, len), synth_span, items, interner)?;
        }
        let exc_sym = interner.intern("EXCEPTION-OBJECT")?;
        if self.resolve_symbol_silent(scope, exc_sym, &[]).is_none() {
            self.register_special_item_sym(
                scope,
                exc_sym,
                (HirType::ObjectRef { class_sym: None }, 8),
                GlobalVisibility::Local,
                synth_span,
                items,
            );
        }
        let mcs_sym = interner.intern("MCS-STATUS")?;
        if self.resolve_symbol_silent(scope, mcs_sym, &[]).is_none() {
            self.register_special_item_sym(
                scope,
                mcs_sym,
                (
                    HirType::Alphanumeric {
                        byte_len: 2,
                        justified: JustifiedSpec::Left,
                    },
                    2,
                ),
                GlobalVisibility::Local,
                synth_span,
                items,
            );
        }
        Ok(())
    }

    /// Registers `COB-CRT-STATUS` (`PIC 9(4) VALUE ZERO`) into `scope` and `items`.
    ///
    /// # Arguments
    ///
    /// * `scope` - Target program scope.
    /// * `synth_span` - Synthetic source span.
    /// * `items` - Output [`HirDataItem`] list.
    /// * `interner` - Symbol interner.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError`] if symbol interning fails.
    fn register_crt_status_special_register(
        &mut self,
        scope: ScopeId,
        synth_span: SourceSpan,
        items: &mut Vec<HirDataItem>,
        interner: &mut SymbolInterner,
    ) -> Result<()> {
        let crt_ty = HirType::ZonedDecimal {
            digits: DigitCount::try_new(4).unwrap_or(DigitCount::ONE),
            scale: ScaleFactor::ZERO,
            sign: NumericSignSpec::Unsigned,
            blank_zero: BlankZeroSpec::RetainZero,
        };
        let crt_sym = interner.intern("COB-CRT-STATUS")?;
        let crt_id = DataItemId::new(u32::try_from(items.len()).unwrap_or(0));
        items.push(HirDataItem {
            id: crt_id,
            scope,
            name: Some(crt_sym),
            level: LevelNumber::Independent77,
            parent: None,
            children: Vec::new(),
            section: HirStorageSection::SpecialRegister,
            ty: crt_ty,
            byte_offset: ByteOffset::ZERO,
            total_byte_size: 4,
            dimensions: Vec::new(),
            redefines: None,
            strong_typedef: None,
            initial_value: Some(HirConstValue::Figurative(HirFigurative::Zero)),
            span: synth_span,
        });
        self.insert_symbol(
            scope,
            crt_sym,
            SymbolCandidate {
                target: ResolvedSymbol::DataItem(crt_id),
                qualifiers: Vec::new(),
                visibility: GlobalVisibility::Local,
            },
        );
        Ok(())
    }

    /// Registers dialect-enabled custom special registers (`-fregister=LIN,COL`).
    ///
    /// # Arguments
    ///
    /// * `scope` - Program scope ID.
    /// * `custom_registers` - Uppercase custom register names from [`coblang_diag::DialectConfig`].
    /// * `items` - Program's `HirDataItem` arena.
    /// * `interner` - Shared [`SymbolInterner`].
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError`] if symbol interning fails.
    pub fn inject_custom_registers(
        &mut self,
        scope: ScopeId,
        custom_registers: &BTreeSet<String>,
        items: &mut Vec<HirDataItem>,
        interner: &mut SymbolInterner,
    ) -> Result<()> {
        let synth_span = SourceSpan::new(
            FileId::new(0),
            ByteOffset::ZERO,
            ByteLength::ZERO,
            ExpansionId::ROOT,
        );
        let reg_ty = HirType::BinaryInt {
            byte_width: 4,
            digits: DigitCount::try_new(9).unwrap_or(DigitCount::ONE),
            scale: ScaleFactor::ZERO,
            sign: Signedness::Signed,
            endian: BinaryEndianness::Native,
            trunc: TruncationPolicy::FullBinaryRange,
        };
        for reg in custom_registers {
            let sym = interner.intern(reg)?;
            if self.resolve_symbol_silent(scope, sym, &[]).is_none() {
                let (ty, sz) = if matches!(reg.as_str(), "CURRENT-DATE" | "TIME-OF-DAY") {
                    let n = if reg == "CURRENT-DATE" { 8 } else { 6 };
                    (
                        HirType::Alphanumeric {
                            byte_len: n,
                            justified: JustifiedSpec::Left,
                        },
                        n,
                    )
                } else {
                    (reg_ty.clone(), 4)
                };
                self.register_special_item_sym(
                    scope,
                    sym,
                    (ty, sz),
                    GlobalVisibility::Local,
                    synth_span,
                    items,
                );
            }
        }
        Ok(())
    }

    /// Synthesizes the standard 132-byte `01 DEBUG-ITEM` group and its `02` subfields in `WorkingStorage`
    /// unless the user program explicitly declared `DEBUG-ITEM`.
    ///
    /// # Arguments
    ///
    /// * `scope` - Target program scope.
    /// * `span` - Synthetic source span.
    /// * `items` - Unit `HirDataItem` arena.
    /// * `interner` - Shared [`SymbolInterner`].
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError`] if symbol interning fails.
    fn register_debug_item_group(
        &mut self,
        scope: ScopeId,
        span: SourceSpan,
        items: &mut Vec<HirDataItem>,
        interner: &mut SymbolInterner,
    ) -> Result<()> {
        let dbg_sym = interner.intern("DEBUG-ITEM")?;
        if self.resolve_symbol_silent(scope, dbg_sym, &[]).is_some() {
            return Ok(());
        }
        let fields = build_debug_item_subfields();
        let root_id = DataItemId::new(u32::try_from(items.len()).unwrap_or(0));
        let child_count = u32::try_from(fields.len()).unwrap_or(0);
        let child_ids: Vec<DataItemId> = (1..=child_count)
            .map(|k| DataItemId::new(root_id.as_u32().saturating_add(k)))
            .collect();
        let total_len = 132_u32;
        items.push(HirDataItem {
            id: root_id,
            scope,
            name: Some(dbg_sym),
            level: LevelNumber::Hierarchy(1),
            parent: None,
            children: child_ids,
            section: HirStorageSection::WorkingStorage,
            ty: HirType::Group {
                static_byte_len: total_len,
                odo_presence: DynamicOdoPresence::StaticSize,
            },
            byte_offset: ByteOffset::ZERO,
            total_byte_size: total_len,
            dimensions: Vec::new(),
            redefines: None,
            strong_typedef: None,
            initial_value: None,
            span,
        });
        self.insert_symbol(
            scope,
            dbg_sym,
            SymbolCandidate {
                target: ResolvedSymbol::DataItem(root_id),
                qualifiers: Vec::new(),
                visibility: GlobalVisibility::Local,
            },
        );

        for (opt_name, off, len, f_ty, init) in fields {
            let cid = DataItemId::new(u32::try_from(items.len()).unwrap_or(0));
            let opt_sym = match opt_name {
                Some(nm) => Some(interner.intern(nm)?),
                None => None,
            };
            items.push(HirDataItem {
                id: cid,
                scope,
                name: opt_sym,
                level: LevelNumber::Hierarchy(2),
                parent: Some(root_id),
                children: Vec::new(),
                section: HirStorageSection::WorkingStorage,
                ty: f_ty,
                byte_offset: ByteOffset::new(off),
                total_byte_size: len,
                dimensions: Vec::new(),
                redefines: None,
                strong_typedef: None,
                initial_value: init,
                span,
            });
            if let Some(sym) = opt_sym {
                self.insert_symbol(
                    scope,
                    sym,
                    SymbolCandidate {
                        target: ResolvedSymbol::DataItem(cid),
                        qualifiers: vec![dbg_sym],
                        visibility: GlobalVisibility::Local,
                    },
                );
            }
        }
        Ok(())
    }

    /// Inserts a single synthesized special-register [`HirDataItem`] and symbol binding into `scope`.
    ///
    /// # Arguments
    ///
    /// * `scope` - Target program/function/method scope.
    /// * `reg` - Special register name.
    /// * `spec` - Pair of synthesized `(HirType, static_byte_size)`.
    /// * `span` - Synthetic source span.
    /// * `items` - Program data-item arena.
    /// * `interner` - Symbol interner.
    ///
    /// # Errors
    ///
    /// Returns [`coblang_common::CoblangError`] if symbol interning fails.
    fn register_special_item(
        &mut self,
        scope: ScopeId,
        reg: &str,
        spec: (HirType, u32),
        span: SourceSpan,
        items: &mut Vec<HirDataItem>,
        interner: &mut SymbolInterner,
    ) -> Result<()> {
        let sym = interner.intern(reg)?;
        self.register_special_item_sym(scope, sym, spec, GlobalVisibility::Local, span, items);
        Ok(())
    }

    /// Inserts a pre-interned special-register [`HirDataItem`] with explicit [`GlobalVisibility`].
    ///
    /// # Arguments
    ///
    /// * `scope` - Target program/function/method scope.
    /// * `sym` - Pre-interned special register [`SymbolId`].
    /// * `spec` - Pair of synthesized `(HirType, static_byte_size)`.
    /// * `visibility` - Lexical visibility (`Local` vs `Global` for `TALLY`).
    /// * `span` - Synthetic source span.
    /// * `items` - Program data-item arena.
    fn register_special_item_sym(
        &mut self,
        scope: ScopeId,
        sym: SymbolId,
        spec: (HirType, u32),
        visibility: GlobalVisibility,
        span: SourceSpan,
        items: &mut Vec<HirDataItem>,
    ) {
        let (ty, byte_size) = spec;
        let id = DataItemId::new(u32::try_from(items.len()).unwrap_or(0));
        items.push(HirDataItem {
            id,
            scope,
            name: Some(sym),
            level: LevelNumber::Independent77,
            parent: None,
            children: Vec::new(),
            section: HirStorageSection::SpecialRegister,
            ty,
            byte_offset: ByteOffset::ZERO,
            total_byte_size: byte_size,
            dimensions: Vec::new(),
            redefines: None,
            strong_typedef: None,
            initial_value: None,
            span,
        });
        self.insert_symbol(
            scope,
            sym,
            SymbolCandidate {
                target: ResolvedSymbol::DataItem(id),
                qualifiers: Vec::new(),
                visibility,
            },
        );
    }

    /// Evicts synthesized special-register bindings for `reg_sym` across `scope` and its `parent_scope` chain.
    ///
    /// # Arguments
    ///
    /// * `scope` - Starting lexical scope.
    /// * `reg_sym` - Disabled special-register symbol (`-fnot-register=`).
    /// * `items` - Solved/preloaded [`HirDataItem`] arena used to verify zero-length synthetic spans.
    pub fn evict_synthesized_register_chain(
        &mut self,
        scope: ScopeId,
        reg_sym: SymbolId,
        items: &[HirDataItem],
    ) {
        let mut cur_opt = Some(scope);
        for _ in 0..=self.scopes.len() {
            let Some(cur) = cur_opt else {
                break;
            };
            let next_parent = self.scope(cur).and_then(|s| s.parent_scope);
            if let Some(sc) = self.scope_mut(cur)
                && let Some(list) = sc.by_name.get_mut(&reg_sym)
            {
                list.retain(|cand| match cand.target {
                    ResolvedSymbol::DataItem(did) => items
                        .get(did.as_u32() as usize)
                        .is_some_and(|it| it.span.len != ByteLength::ZERO),
                    _ => true,
                });
                if list.is_empty() {
                    let _ignored = sc.by_name.remove(&reg_sym);
                }
            }
            cur_opt = next_parent;
        }
    }

    /// Evicts synthesized `01 DEBUG-ITEM` and its `02` subfields from `scope` when neither
    /// `WITH DEBUGGING MODE` nor `USE FOR DEBUGGING` is active (`syn_misc/0094`).
    ///
    /// User-declared items with non-empty source spans are preserved.
    ///
    /// # Arguments
    ///
    /// * `scope` - Starting lexical scope.
    /// * `items` - Solved [`HirDataItem`] arena used to distinguish zero-length synthetic spans.
    /// * `interner` - Symbol interner.
    pub fn evict_synthesized_debug_item_group(
        &mut self,
        scope: ScopeId,
        items: &[HirDataItem],
        interner: &SymbolInterner,
    ) {
        /// Canonical names of synthesized `DEBUG-ITEM` special registers.
        const DEBUG_REGS: &[&str] = &[
            "DEBUG-ITEM",
            "DEBUG-LINE",
            "DEBUG-NAME",
            "DEBUG-SUB-1",
            "DEBUG-SUB-2",
            "DEBUG-SUB-3",
            "DEBUG-CONTENTS",
        ];
        let mut syms_to_evict = Vec::new();
        let mut cur_opt = Some(scope);
        for _ in 0..=self.scopes.len() {
            let Some(cur) = cur_opt else {
                break;
            };
            if let Some(sc) = self.scope(cur) {
                for &sym in sc.by_name.keys() {
                    if let Ok(canon) = interner.resolve_canonical(sym)
                        && DEBUG_REGS.contains(&canon)
                        && !syms_to_evict.contains(&sym)
                    {
                        syms_to_evict.push(sym);
                    }
                }
                cur_opt = sc.parent_scope;
            } else {
                break;
            }
        }
        for sym in syms_to_evict {
            self.evict_synthesized_register_chain(scope, sym, items);
        }
    }

    /// Registers a `SPECIAL-NAMES` device mnemonic along with its underlying system device symbol.
    ///
    /// # Arguments
    ///
    /// * `scope` - Target program scope.
    /// * `mnemonic` - User mnemonic symbol.
    /// * `system_device` - System device symbol (`SYSIN`, `SYSOUT`, `CONSOLE`, ...).
    pub fn register_device_mnemonic(
        &mut self,
        scope: ScopeId,
        mnemonic: SymbolId,
        system_device: SymbolId,
    ) {
        if let Some(sc) = self.scope_mut(scope) {
            let _ignored = sc.device_mnemonics.insert(mnemonic);
            let _ignored = sc.device_mnemonic_targets.insert(mnemonic, system_device);
        }
    }

    /// Resolves `base [{IN|OF} qualifiers...]` starting in `scope` and walking `GLOBAL` ancestors.
    ///
    /// Peeks symbol resolution inside `scope` without emitting diagnostics.
    ///
    /// # Arguments
    ///
    /// * `scope` - Lookup starting scope.
    /// * `base` - Leaf identifier symbol.
    /// * `qualifiers` - Required ordered subsequence of ancestor qualifiers.
    #[must_use]
    pub fn resolve_symbol_silent(
        &self,
        scope: ScopeId,
        base: SymbolId,
        qualifiers: &[SymbolId],
    ) -> Option<ResolvedSymbol> {
        self.lookup_symbol_status(scope, base, qualifiers).0
    }

    /// Resolves `(base, qualifiers)` starting in `scope`, returning `(resolved, is_ambiguous)`.
    ///
    /// # Arguments
    ///
    /// * `scope` - Lookup starting scope.
    /// * `base` - Leaf identifier symbol.
    /// * `qualifiers` - Required ordered subsequence of ancestor qualifiers.
    fn lookup_symbol_status(
        &self,
        scope: ScopeId,
        base: SymbolId,
        qualifiers: &[SymbolId],
    ) -> (Option<ResolvedSymbol>, bool) {
        let mut cur_opt = Some(scope);
        let mut in_local = true;

        while let Some(cur) = cur_opt {
            let Some(sc) = self.scope(cur) else {
                break;
            };
            if let Some(cands) = sc.by_name.get(&base) {
                let mut exact_matches = Vec::new();
                let mut partial_matches = Vec::new();
                for cand in cands {
                    if !in_local && cand.visibility != GlobalVisibility::Global {
                        continue;
                    }
                    if qualifiers_match(&cand.qualifiers, qualifiers) {
                        if cand.qualifiers.len() == qualifiers.len() {
                            exact_matches.push(&cand.target);
                        } else {
                            partial_matches.push(&cand.target);
                        }
                    }
                }
                if exact_matches.len() == 1 {
                    return (exact_matches.first().copied().cloned(), false);
                }
                let total = exact_matches.len() + partial_matches.len();
                if total == 1 {
                    return (partial_matches.first().copied().cloned(), false);
                }
                if total > 1 {
                    return (
                        exact_matches
                            .first()
                            .or_else(|| partial_matches.first())
                            .copied()
                            .cloned(),
                        true,
                    );
                }
            }
            cur_opt = sc.parent_scope;
            in_local = false;
        }
        if qualifiers.is_empty()
            && let Some(cval) = self.group_global_constants.get(&base)
        {
            return (Some(ResolvedSymbol::Constant(cval.clone())), false);
        }
        (None, false)
    }

    /// Resolves a qualified identifier (`base IN q1 OF q2`) starting in `scope`.
    ///
    /// # Arguments
    ///
    /// * `scope` - Lookup starting scope.
    /// * `base` - Leaf identifier symbol.
    /// * `qualifiers` - Required ordered subsequence of ancestor qualifiers.
    /// * `span` - Reference span for diagnostics.
    /// * `interner` - Interner for formatting identifier names in diagnostics.
    /// * `sink` - Diagnostic sink.
    pub fn resolve_symbol(
        &self,
        scope: ScopeId,
        base: SymbolId,
        qualifiers: &[SymbolId],
        span: SourceSpan,
        interner: &SymbolInterner,
        sink: &mut DiagnosticSink,
    ) -> Option<ResolvedSymbol> {
        let (resolved, is_ambiguous) = self.lookup_symbol_status(scope, base, qualifiers);
        if is_ambiguous {
            let label = interner.resolve_original(base).unwrap_or("identifier");
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0005AmbiguousSymbol,
                Some(span),
                format!("`{label}` is not uniquely defined; add `IN`/`OF` qualification"),
            ));
            return resolved;
        }
        if resolved.is_none() {
            if interner.resolve_canonical(base).ok() == Some("__MISSING_IDENT") {
                return None;
            }
            if self.should_report_undefined(scope, base, qualifiers.to_vec()) {
                let label = interner.resolve_original(base).unwrap_or("identifier");
                let msg = if qualifiers.is_empty()
                    && interner
                        .resolve_canonical(base)
                        .is_ok_and(DialectConfig::is_reserved_in_any_dialect)
                {
                    format!("'{label}' is not defined, but is a reserved word in another dialect")
                } else {
                    format!("'{label}' is not defined")
                };
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0004UndefinedSymbol,
                    Some(span),
                    msg,
                ));
            }
        }
        resolved
    }

    /// Resolves a paragraph or section reference (`name [IN section]`) inside `scope`.
    ///
    /// # Arguments
    ///
    /// * `scope` - Current program scope.
    /// * `name` - Paragraph or section symbol.
    /// * `section_qual` - Optional `IN`/`OF` section qualifier.
    /// * `span` - Reference span for diagnostics.
    /// * `interner` - Symbol interner.
    /// * `sink` - Diagnostic sink.
    pub fn resolve_procedure(
        &self,
        scope: ScopeId,
        name: SymbolId,
        section_qual: Option<SymbolId>,
        span: SourceSpan,
        interner: &SymbolInterner,
        sink: &mut DiagnosticSink,
    ) -> Option<ProcedureId> {
        let sc = self.scope(scope)?;
        let matches: Vec<ProcedureId> = sc
            .procedures
            .iter()
            .filter(|p| p.name == name && section_qual.is_none_or(|sq| p.section == Some(sq)))
            .map(|p| p.id)
            .collect();

        if matches.len() == 1 {
            matches.first().copied()
        } else if matches.is_empty() {
            if self.should_report_undefined(scope, name, section_qual.into_iter().collect()) {
                let label = interner.resolve_original(name).unwrap_or("procedure");
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0004UndefinedSymbol,
                    Some(span),
                    format!("`{label}` is not a defined paragraph or section"),
                ));
            }
            None
        } else {
            let label = interner.resolve_original(name).unwrap_or("procedure");
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0005AmbiguousSymbol,
                Some(span),
                format!("procedure `{label}` is ambiguous; qualify with `IN section-name`"),
            ));
            matches.first().copied()
        }
    }

    /// Resolves a `GO TO` / `PERFORM` procedure reference taking the caller's enclosing `SECTION` into account (`syn_definition/0012..0013`).
    ///
    /// # Arguments
    ///
    /// * `lookup` - [`SectionProcedureLookup`] specifying target procedure, qualifier, enclosing section, and `GO TO` warning toggle.
    /// * `interner` - Symbol interner.
    /// * `sink` - Diagnostic sink.
    pub fn resolve_procedure_in_section(
        &self,
        lookup: SectionProcedureLookup,
        interner: &SymbolInterner,
        sink: &mut DiagnosticSink,
    ) -> Option<ProcedureId> {
        let SectionProcedureLookup {
            scope,
            name,
            section_qual,
            current_section,
            emit_goto_warnings,
            span,
        } = lookup;
        let sc = self.scope(scope)?;
        let matches: Vec<&ProcedureEntry> = sc
            .procedures
            .iter()
            .filter(|p| p.name == name && section_qual.is_none_or(|sq| p.section == Some(sq)))
            .collect();
        let chosen = if let [only] = matches.as_slice() {
            Some(*only)
        } else if matches.is_empty() {
            if self.should_report_undefined(scope, name, section_qual.into_iter().collect()) {
                let label = interner.resolve_original(name).unwrap_or("procedure");
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0004UndefinedSymbol,
                    Some(span),
                    format!("`{label}` is not a defined paragraph or section"),
                ));
            }
            None
        } else if section_qual.is_none()
            && let Some(cur_sec) = current_section
            && let [local_only] = matches
                .iter()
                .copied()
                .filter(|p| p.section == Some(cur_sec))
                .collect::<Vec<_>>()
                .as_slice()
        {
            Some(*local_only)
        } else {
            let label = interner.resolve_original(name).unwrap_or("procedure");
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0005AmbiguousSymbol,
                Some(span),
                format!("procedure `{label}` is ambiguous; qualify with `IN section-name`"),
            ));
            matches.first().copied()
        };
        if emit_goto_warnings && let Some(target) = chosen {
            emit_goto_section_diagnostics(sc, target, current_section, span, interner, sink);
        }
        chosen.map(|p| p.id)
    }
}

/// Emits `-Wgoto-section` or `-Wgoto-different-section` warnings on a resolved `GO TO` target (`syn_definition/0013`).
///
/// # Arguments
///
/// * `sc` - Enclosing [`ScopeSymbols`].
/// * `target` - Resolved [`ProcedureEntry`].
/// * `current_section` - Enclosing `SECTION` of the `GO TO` statement.
/// * `span` - `GO TO` target span.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
fn emit_goto_section_diagnostics(
    sc: &ScopeSymbols,
    target: &ProcedureEntry,
    current_section: Option<SymbolId>,
    span: SourceSpan,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let label = interner
        .resolve_original(target.name)
        .unwrap_or("procedure");
    let is_section_hdr =
        target.section.is_none() && sc.procedures.iter().any(|p| p.section == Some(target.name));
    if is_section_hdr {
        return;
    }
    if let Some(tgt_sec) = target.section
        && current_section.is_some_and(|cur| cur != tgt_sec)
    {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::GotoDifferentSection,
            Some(span),
            format!("GO TO paragraph '{label}' which is defined in another SECTION"),
        ));
    }
}

/// ISO C99/C11 reserved keywords disallowed as unescaped `PROGRAM-ID` or source file basenames (`syn_definition/0001..0002`).
const C_KEYWORDS: &[&str] = &[
    "auto", "break", "case", "char", "const", "continue", "default", "do", "double", "else",
    "enum", "extern", "float", "for", "goto", "if", "inline", "int", "long", "register",
    "restrict", "return", "short", "signed", "sizeof", "static", "struct", "switch", "typedef",
    "union", "unsigned", "void", "volatile", "while",
];

/// Returns `true` when `ident` matches an exact lowercase ISO C keyword.
///
/// # Arguments
///
/// * `ident` - Candidate identifier or file stem.
#[must_use]
pub fn is_c_keyword(ident: &str) -> bool {
    C_KEYWORDS.binary_search(&ident).is_ok()
}

/// Validates that a COBOL source file's stem does not collide with a C keyword (`syn_definition/0001`).
///
/// # Arguments
///
/// * `file_stem` - Source file stem without extension (e.g. `"short"` from `"short.cob"`).
/// * `sink` - Diagnostic sink.
pub fn validate_source_basename_c_keyword(file_stem: &str, sink: &mut DiagnosticSink) {
    if is_c_keyword(file_stem) {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            None,
            format!("invalid file base name '{file_stem}' - name duplicates a 'C' keyword"),
        ));
    }
}

/// Validates a `PROGRAM-ID` name against C-keyword, separator, quote, leading/trailing hyphen, and 31-byte rules (`syn_definition/0002`).
///
/// # Arguments
///
/// * `raw_name` - Original `PROGRAM-ID` spelling from source.
/// * `span` - `PROGRAM-ID` clause span.
/// * `sink` - Diagnostic sink.
pub fn validate_program_id_identifier(raw_name: &str, span: SourceSpan, sink: &mut DiagnosticSink) {
    if is_c_keyword(raw_name) {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            format!("invalid PROGRAM-ID '{raw_name}' - name duplicates a 'C' keyword"),
        ));
    } else if raw_name.starts_with([' ', '-']) {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            format!("invalid PROGRAM-ID '{raw_name}' - name cannot begin with space or hyphen"),
        ));
    } else if raw_name.ends_with([' ', '-']) {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            format!("invalid PROGRAM-ID '{raw_name}' - name cannot end with space or hyphen"),
        ));
    } else if raw_name.contains(['/', '\\']) {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            format!("invalid PROGRAM-ID '{raw_name}' - name cannot contain a directory separator"),
        ));
    } else if raw_name.contains('\'') {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            format!("invalid PROGRAM-ID '{raw_name}' - name cannot contain an apostrophe"),
        ));
    } else if raw_name.contains('"') {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            format!("invalid PROGRAM-ID '{raw_name}' - name cannot contain a quote"),
        ));
    } else if raw_name.len() > 31 {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            format!("invalid PROGRAM-ID '{raw_name}' - length exceeds maximum (31)"),
        ));
    }
}

/// Validates compilation-group `PROGRAM-ID` / `FUNCTION-ID` attributes, sibling/nested redefinitions, and `RETURNING` rules (`syn_definition/0001..0003, 0020..0025`).
///
/// # Arguments
///
/// * `group` - Parsed [`CompilationGroup`].
/// * `source_stem` - Optional source file stem without extension.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
pub fn validate_compilation_group_definitions(
    group: &CompilationGroup,
    source_stem: Option<&str>,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    if let Some(stem) = source_stem {
        validate_source_basename_c_keyword(stem, sink);
    }
    let mut seen_top_progs = BTreeSet::new();
    let mut seen_funcs: BTreeMap<SymbolId, PrototypeKind> = BTreeMap::new();
    for unit in &group.units {
        match unit {
            CompilationUnit::Program(prog) => {
                let mut root_ancestors = Vec::new();
                let mut root_commons = BTreeSet::new();
                let empty_data = BTreeSet::new();
                validate_program_unit_definitions(
                    prog,
                    0,
                    &mut seen_top_progs,
                    (&mut root_ancestors, &mut root_commons, &empty_data),
                    interner,
                    sink,
                );
            }
            CompilationUnit::Function(func) => {
                validate_function_unit_definitions(func, &mut seen_funcs, interner, sink);
            }
            CompilationUnit::Class(_) | CompilationUnit::Interface(_) => {}
        }
    }
}

/// Dialect policy controlling `PROGRAM-ID` collision checks across [`validate_program_group_definitions`].
#[derive(Clone, Copy)]
struct ProgramDefValidationPolicy {
    /// Whether data-item vs `PROGRAM-ID` collisions should be diagnosed.
    check_data_vs_prog: bool,
    /// Optional strict-ISO standard display label when data-vs-label collisions are rejected (`COBOL 2002`..`COBOL 2023`).
    strict_iso_label_clash: Option<&'static str>,
}

/// Validates compilation-group `PROGRAM-ID` identifiers, `COMMON` placement, and sibling/nested program redefinitions (`syn_definition/0002..0003, 0020..0021`).
///
/// # Arguments
///
/// * `group` - Parsed [`CompilationGroup`].
/// * `dialect` - Active [`DialectConfig`].
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
pub fn validate_program_group_definitions(
    group: &CompilationGroup,
    dialect: &DialectConfig,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let check_data_vs_prog = dialect
        .feature_rules
        .get(&coblang_diag::FeatureRuleKey::ProgramNameRedefinition)
        != Some(&coblang_diag::FeatureDisposition::Ignore);
    let strict_iso_label_clash = matches!(
        dialect.base_dialect,
        Dialect::Cobol2002 | Dialect::Cobol2014 | Dialect::Cobol2023
    )
    .then(|| dialect.base_dialect.display_label());
    let policy = ProgramDefValidationPolicy {
        check_data_vs_prog,
        strict_iso_label_clash,
    };
    let mut seen_concrete_progs = BTreeSet::new();
    let mut seen_proto_progs = BTreeSet::new();
    for unit in &group.units {
        if let CompilationUnit::Program(prog) = unit {
            let empty_data = BTreeSet::new();
            validate_program_unit_defs_with_policy(
                prog,
                0,
                (&mut seen_concrete_progs, &mut seen_proto_progs, &empty_data),
                policy,
                interner,
                sink,
            );
        }
    }
}

/// Recursively validates `PROGRAM-ID` identifiers, `COMMON` placement, and program/label collisions under `policy`.
///
/// # Arguments
///
/// * `prog` - AST [`ProgramUnit`].
/// * `depth` - Nesting depth (`0` for outermost program).
/// * `seen_and_data` - Mutable `(seen_concrete_progs, seen_proto_progs, enclosing_data)` sets.
/// * `policy` - Active [`ProgramDefValidationPolicy`].
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
fn validate_program_unit_defs_with_policy(
    prog: &ProgramUnit,
    depth: usize,
    seen_and_data: (
        &mut BTreeSet<String>,
        &mut BTreeSet<String>,
        &BTreeSet<SymbolId>,
    ),
    policy: ProgramDefValidationPolicy,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let (seen_concrete_progs, seen_proto_progs, enclosing_data) = seen_and_data;
    let pid = &prog.identification.program_id;
    let raw = pid
        .raw_name
        .as_deref()
        .or_else(|| interner.resolve_original(pid.name).ok())
        .unwrap_or("");
    let is_synthetic = raw.starts_with("__");
    if !is_synthetic {
        validate_program_id_identifier(raw, pid.span, sink);
    }
    if depth == 0 && pid.attributes.common == CommonVisibility::Common {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(pid.span),
            String::from("`COMMON` may only be used in a contained program"),
        ));
    }
    if policy.check_data_vs_prog && depth > 0 && !is_synthetic && enclosing_data.contains(&pid.name)
    {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(pid.span),
            format!("redefinition of '{raw}'"),
        ));
        if !seen_concrete_progs.contains(raw) {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(pid.span),
                format!("redefinition of program name '{raw}'"),
            ));
        }
    }
    if !is_synthetic {
        let dup_prog = match pid.attributes.prototype {
            PrototypeKind::Concrete => !seen_concrete_progs.insert(String::from(raw)),
            PrototypeKind::Prototype => !seen_proto_progs.insert(String::from(raw)),
        };
        if dup_prog {
            let msg = if depth == 0 {
                format!("redefinition of program ID '{raw}'")
            } else {
                format!("redefinition of program name '{raw}'")
            };
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(pid.span),
                msg,
            ));
        }
    }
    let own_data_names = collect_and_check_prog_name_collisions_policy(
        prog,
        pid.name,
        policy.check_data_vs_prog && !is_synthetic,
        policy.strict_iso_label_clash,
        interner,
        sink,
    );
    let mut merged_data = enclosing_data.clone();
    merged_data.extend(own_data_names);
    let mut isolated_concrete;
    let child_concrete: &mut BTreeSet<String> = if depth == 0 {
        isolated_concrete = seen_concrete_progs.clone();
        &mut isolated_concrete
    } else {
        seen_concrete_progs
    };
    for child in &prog.nested_programs {
        validate_program_unit_defs_with_policy(
            child,
            depth + 1,
            (child_concrete, seen_proto_progs, &merged_data),
            policy,
            interner,
            sink,
        );
    }
}

/// Collects data-item symbols declared in `prog`, optionally warning on data-vs-program collisions and always rejecting procedure-label collisions.
///
/// # Arguments
///
/// * `prog` - AST [`ProgramUnit`].
/// * `prog_sym` - Enclosing `PROGRAM-ID` symbol.
/// * `warn_data_collision` - Whether to emit `W0003Redefinition` when a data item matches `prog_sym`.
/// * `strict_iso_label_clash` - Optional ISO standard label when data-vs-label collisions are rejected (`syn_definition/0035`).
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
fn collect_and_check_prog_name_collisions_policy(
    prog: &ProgramUnit,
    prog_sym: SymbolId,
    warn_data_collision: bool,
    strict_iso_label_clash: Option<&'static str>,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) -> BTreeSet<SymbolId> {
    let mut data_syms = BTreeSet::new();
    let all_entries = prog
        .data
        .working_storage
        .iter()
        .chain(prog.data.local_storage.iter())
        .chain(prog.data.linkage.iter())
        .chain(prog.data.file_section.iter().flat_map(|fd| &fd.records));
    for entry in all_entries {
        if let coblang_syntax::ast::DataEntryName::Named(sym) = entry.name {
            let _ignored = data_syms.insert(sym);
            if warn_data_collision && sym == prog_sym {
                let lbl = interner.resolve_original(sym).unwrap_or("program");
                sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0003Redefinition,
                    WarningGroup::Redefinition,
                    Some(entry.span),
                    format!("redefinition of '{lbl}'"),
                ));
            }
        }
    }
    let emit_iso_clash = |sym: SymbolId, sp: SourceSpan, sink_out: &mut DiagnosticSink| {
        if let Some(std_lbl) = strict_iso_label_clash
            && data_syms.contains(&sym)
        {
            let lbl = interner.resolve_original(sym).unwrap_or("label");
            sink_out.emit(Diagnostic::error(
                DiagnosticCode::E0009DialectUnconformable,
                Some(sp),
                format!(
                    "user-defined word re-used with different type does not conform to {std_lbl}"
                ),
            ));
            sink_out.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(sp),
                format!("redefinition of '{lbl}' as label-name"),
            ));
        }
    };
    for para in &prog.procedure.paragraphs {
        emit_iso_clash(para.name, para.span, sink);
        if para.name == prog_sym {
            let lbl = interner.resolve_original(para.name).unwrap_or("program");
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(para.span),
                format!("redefinition of '{lbl}'"),
            ));
        }
    }
    for sec in &prog.procedure.sections {
        emit_iso_clash(sec.name, sec.span, sink);
        if sec.name == prog_sym && !data_syms.contains(&sec.name) {
            let lbl = interner.resolve_original(sec.name).unwrap_or("program");
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(sec.span),
                format!("redefinition of '{lbl}'"),
            ));
        }
        for para in &sec.paragraphs {
            emit_iso_clash(para.name, para.span, sink);
            if para.name == prog_sym {
                let lbl = interner.resolve_original(para.name).unwrap_or("program");
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0007InvalidLayout,
                    Some(para.span),
                    format!("redefinition of '{lbl}'"),
                ));
            }
        }
    }
    data_syms
}

/// Validates duplicate `SECTION` headers and `SECTION`-vs-`PARAGRAPH` label collisions (`syn_definition/0033..0034`).
///
/// # Arguments
///
/// * `proc_div` - AST [`ProcedureDivision`].
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
pub fn validate_procedure_section_redefinitions(
    proc_div: &ProcedureDivision,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let mut seen_sections = BTreeSet::new();
    let mut seen_paras = BTreeSet::new();
    for para in &proc_div.paragraphs {
        let _ignored = seen_paras.insert(para.name);
    }
    for sec in &proc_div.sections {
        let is_dup_sec = !seen_sections.insert(sec.name) || seen_paras.contains(&sec.name);
        if is_dup_sec {
            let lbl = interner.resolve_original(sec.name).unwrap_or("section");
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(sec.span),
                format!("redefinition of '{lbl}'"),
            ));
        }
        for para in &sec.paragraphs {
            if seen_sections.contains(&para.name) {
                let lbl = interner.resolve_original(para.name).unwrap_or("paragraph");
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0007InvalidLayout,
                    Some(para.span),
                    format!("redefinition of '{lbl}'"),
                ));
            }
            let _ignored = seen_paras.insert(para.name);
        }
    }
}

/// Entry-point role of a compiled COBOL program unit (`-x` executable main vs callable module).
#[derive(Debug, Clone, Copy)]
pub enum ProgramEntryRole {
    /// Outermost executable main entry point (`-x`).
    ExecutableMain,
    /// Callable subprogram or dynamically loadable module (`-m`).
    Subprogram,
}

/// Form of the `PROCEDURE DIVISION RETURNING` header clause.
#[derive(Debug, Clone, Copy)]
pub enum ReturningHeaderClause {
    /// Named returning data item or no `OMITTED` keyword.
    NamedOrAbsent,
    /// Explicit `RETURNING OMITTED` / `RETURNING NOTHING`.
    Omitted,
}

/// Validates `PROCEDURE DIVISION RETURNING OMITTED` on an executable main program (`syn_definition/0023`).
///
/// # Arguments
///
/// * `entry_role` - Executable main vs callable subprogram compilation role.
/// * `returning_clause` - Whether `RETURNING OMITTED` / `RETURNING NOTHING` was specified.
/// * `proc_span` - `PROCEDURE DIVISION` header span.
/// * `sink` - Diagnostic sink.
pub fn validate_main_program_returning_omitted(
    entry_role: ProgramEntryRole,
    returning_clause: ReturningHeaderClause,
    proc_span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    if matches!(entry_role, ProgramEntryRole::ExecutableMain)
        && matches!(returning_clause, ReturningHeaderClause::Omitted)
    {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(proc_span),
            String::from("`RETURNING` clause cannot be `OMITTED` for main program"),
        ));
    }
}

/// Returns the span of the first executable statement in `proc_div`, if present.
///
/// # Arguments
///
/// * `proc_div` - Parsed [`ProcedureDivision`].
fn first_proc_division_stmt_span(proc_div: &ProcedureDivision) -> Option<SourceSpan> {
    if let Some(st) = proc_div
        .initial_sentences
        .iter()
        .find_map(|s| s.statements.first())
    {
        return Some(st.span());
    }
    for para in &proc_div.paragraphs {
        if let Some(st) = para.sentences.iter().find_map(|s| s.statements.first()) {
            return Some(st.span());
        }
    }
    for sec in &proc_div.sections {
        if let Some(st) = sec
            .initial_sentences
            .iter()
            .find_map(|s| s.statements.first())
        {
            return Some(st.span());
        }
        for para in &sec.paragraphs {
            if let Some(st) = para.sentences.iter().find_map(|s| s.statements.first()) {
                return Some(st.span());
            }
        }
    }
    None
}

/// Validates `PROCEDURE DIVISION USING` parameter layout on an executable main program (`syn_misc/0129`).
///
/// # Arguments
///
/// * `entry_role` - Executable main vs callable subprogram compilation role.
/// * `proc_div` - Parsed [`ProcedureDivision`].
/// * `scope` - Unit lexical [`ScopeId`].
/// * `symtab` - Populated [`SymbolTable`].
/// * `items` - Solved [`HirDataItem`] arena.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
pub fn validate_main_program_using_params(
    entry_role: ProgramEntryRole,
    proc_div: &ProcedureDivision,
    scope: ScopeId,
    symtab: &SymbolTable,
    items: &[HirDataItem],
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    if !matches!(entry_role, ProgramEntryRole::ExecutableMain)
        || !proc_div.header.chaining_params.is_empty()
    {
        return;
    }
    let Some(first_param) = proc_div.header.using_params.first() else {
        return;
    };
    if let Some(ResolvedSymbol::DataItem(parm_id)) =
        symtab.resolve_symbol_silent(scope, first_param.name, &[])
        && let Some(parm_item) = items.get(parm_id.as_u32() as usize)
    {
        if let Some(&c0_id) = parm_item.children.first()
            && let Some(c0) = items.get(c0_id.as_u32() as usize)
        {
            let is_s16_comp = matches!(
                c0.ty,
                HirType::BinaryInt {
                    byte_width: 2,
                    sign: Signedness::Signed,
                    trunc: TruncationPolicy::TruncateToPic | TruncationPolicy::BinaryNoTrunc,
                    ..
                }
            );
            if !is_s16_comp {
                let lbl = c0
                    .name
                    .and_then(|s| interner.resolve_original(s).ok())
                    .unwrap_or("FILLER");
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0007InvalidLayout,
                    Some(c0.span),
                    format!("item '{lbl}' is not a signed 16-bit COMP integer"),
                ));
            }
        }
        if let Some(&c1_id) = parm_item.children.get(1)
            && let Some(c1) = items.get(c1_id.as_u32() as usize)
        {
            let is_display = matches!(
                c1.ty,
                HirType::Group { .. }
                    | HirType::Alphanumeric { .. }
                    | HirType::Alphabetic { .. }
                    | HirType::AlphanumericEdited { .. }
                    | HirType::ZonedDecimal { .. }
                    | HirType::NumericEdited { .. }
            );
            if !is_display {
                let lbl = c1
                    .name
                    .and_then(|s| interner.resolve_original(s).ok())
                    .unwrap_or("FILLER");
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0007InvalidLayout,
                    Some(c1.span),
                    format!("item '{lbl}' must be USAGE DISPLAY"),
                ));
            }
        }
    }
    let warn_sp = first_proc_division_stmt_span(proc_div)
        .or(proc_div.span)
        .unwrap_or(first_param.span);
    sink.emit(Diagnostic::warning(
        DiagnosticCode::W0006GeneralWarning,
        WarningGroup::Unfinished,
        Some(warn_sp),
        String::from("parameter for main program is not implemented"),
    ));
}

/// Recursively validates `prog` and its contained `nested_programs` (`syn_definition/0002..0003, 0020..0021, 0025`).
///
/// # Arguments
///
/// * `prog` - AST [`ProgramUnit`].
/// * `depth` - Nesting depth (`0` for outermost program).
/// * `sibling_names` - Sibling `PROGRAM-ID` set at `depth`.
/// * `enclosing` - Mutable `(ancestor_prog_names, visible_common_progs, enclosing_data_names)` state.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
fn validate_program_unit_definitions(
    prog: &ProgramUnit,
    depth: usize,
    sibling_names: &mut BTreeSet<String>,
    enclosing: (&mut Vec<String>, &mut BTreeSet<String>, &BTreeSet<SymbolId>),
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let (ancestors, visible_commons, enclosing_data) = enclosing;
    let pid = &prog.identification.program_id;
    let raw = interner.resolve_original(pid.name).unwrap_or("");
    validate_program_id_identifier(raw, pid.span, sink);
    if depth == 0 && pid.attributes.common == CommonVisibility::Common {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(pid.span),
            String::from("`COMMON` may only be used in a contained program"),
        ));
    }
    if depth > 0 && enclosing_data.contains(&pid.name) {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(pid.span),
            format!("redefinition of '{raw}'"),
        ));
    }
    let raw_key = String::from(raw);
    let dup_prog = !sibling_names.insert(raw_key.clone())
        || ancestors.contains(&raw_key)
        || visible_commons.contains(&raw_key);
    if dup_prog {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(pid.span),
            format!("redefinition of program name '{raw}'"),
        ));
    }
    if depth > 0 && pid.attributes.common == CommonVisibility::Common {
        let _ignored = visible_commons.insert(raw_key.clone());
    }
    let own_data_names = collect_and_check_prog_name_collisions(prog, pid.name, interner, sink);
    if let Some(ret_sym) = prog.procedure.header.returning {
        let proc_sp = prog.procedure.span.unwrap_or(pid.span);
        validate_returning_target_item(
            ret_sym,
            &prog.procedure.header.using_params,
            &prog.data,
            ReturningSectionPolicy::AnyDataSection,
            proc_sp,
            interner,
            sink,
        );
    }
    let mut merged_data = enclosing_data.clone();
    merged_data.extend(own_data_names);
    ancestors.push(raw_key);
    let mut child_names = BTreeSet::new();
    let mut child_commons = visible_commons.clone();
    for child in &prog.nested_programs {
        validate_program_unit_definitions(
            child,
            depth + 1,
            &mut child_names,
            (ancestors, &mut child_commons, &merged_data),
            interner,
            sink,
        );
    }
    let _ignored = ancestors.pop();
}

/// Collects data-item symbols declared in `prog` and checks data/label collisions against `prog_sym` (`syn_definition/0020..0021`).
///
/// # Arguments
///
/// * `prog` - AST [`ProgramUnit`].
/// * `prog_sym` - Enclosing `PROGRAM-ID` symbol.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
fn collect_and_check_prog_name_collisions(
    prog: &ProgramUnit,
    prog_sym: SymbolId,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) -> BTreeSet<SymbolId> {
    let mut data_syms = BTreeSet::new();
    let all_entries = prog
        .data
        .working_storage
        .iter()
        .chain(prog.data.local_storage.iter())
        .chain(prog.data.linkage.iter())
        .chain(prog.data.file_section.iter().flat_map(|fd| &fd.records));
    for entry in all_entries {
        if let coblang_syntax::ast::DataEntryName::Named(sym) = entry.name {
            let _ignored = data_syms.insert(sym);
            if sym == prog_sym {
                let lbl = interner.resolve_original(sym).unwrap_or("program");
                sink.emit(Diagnostic::warning(
                    DiagnosticCode::W0003Redefinition,
                    WarningGroup::Redefinition,
                    Some(entry.span),
                    format!("redefinition of '{lbl}'"),
                ));
            }
        }
    }
    for para in &prog.procedure.paragraphs {
        if para.name == prog_sym {
            let lbl = interner.resolve_original(para.name).unwrap_or("program");
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(para.span),
                format!("redefinition of '{lbl}'"),
            ));
        }
    }
    for sec in &prog.procedure.sections {
        if sec.name == prog_sym {
            let lbl = interner.resolve_original(sec.name).unwrap_or("program");
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(sec.span),
                format!("redefinition of '{lbl}'"),
            ));
        }
        for para in &sec.paragraphs {
            if para.name == prog_sym {
                let lbl = interner.resolve_original(para.name).unwrap_or("program");
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0007InvalidLayout,
                    Some(para.span),
                    format!("redefinition of '{lbl}'"),
                ));
            }
        }
    }
    data_syms
}

/// Validates a `FUNCTION-ID` unit's prototype/definition redefinitions and mandatory `RETURNING` item (`syn_definition/0022..0023, 0025`).
///
/// # Arguments
///
/// * `func` - AST [`FunctionUnit`].
/// * `seen_funcs` - Previously seen function names and their [`PrototypeKind`].
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
fn validate_function_unit_definitions(
    func: &FunctionUnit,
    seen_funcs: &mut BTreeMap<SymbolId, PrototypeKind>,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let fid = &func.function_id;
    let raw = interner.resolve_original(fid.name).unwrap_or("function");
    if let Some(&prev_kind) = seen_funcs.get(&fid.name) {
        if prev_kind == PrototypeKind::Prototype && fid.prototype == PrototypeKind::Prototype {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0003Redefinition,
                WarningGroup::Redefinition,
                Some(fid.span),
                format!("redefinition of function prototype '{raw}'"),
            ));
        } else if prev_kind == PrototypeKind::Concrete && fid.prototype == PrototypeKind::Concrete {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(fid.span),
                format!("redefinition of function '{raw}'"),
            ));
        }
    } else {
        let _ignored = seen_funcs.insert(fid.name, fid.prototype);
    }
    let proc_sp = func.procedure.span.unwrap_or(fid.span);
    if let Some(ret_sym) = func.procedure.header.returning {
        validate_returning_target_item(
            ret_sym,
            &func.procedure.header.using_params,
            &func.data,
            ReturningSectionPolicy::LinkageOnly,
            proc_sp,
            interner,
            sink,
        );
    } else {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(proc_sp),
            String::from("`RETURNING` clause is required for a `FUNCTION`"),
        ));
    }
}

/// Data-section placement requirement for a `PROCEDURE DIVISION RETURNING` item.
#[derive(Clone, Copy)]
enum ReturningSectionPolicy {
    /// `PROGRAM-ID`: returning item may reside in `LINKAGE`, `WORKING-STORAGE`, or `LOCAL-STORAGE`.
    AnyDataSection,
    /// `FUNCTION-ID`: returning item must reside in `LINKAGE SECTION`.
    LinkageOnly,
}

/// Validates `PROCEDURE DIVISION RETURNING ret_sym` linkage, level, `OCCURS`, `REDEFINES`, and `USING` rules (`syn_definition/0025`).
///
/// # Arguments
///
/// * `ret_sym` - `RETURNING` target symbol.
/// * `using_params` - Formal `USING` parameters of the `PROCEDURE DIVISION`.
/// * `data` - Unit `DATA DIVISION`.
/// * `section_policy` - Whether `ret_sym` must reside in `LINKAGE SECTION`.
/// * `proc_span` - `PROCEDURE DIVISION` header span for diagnostics.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
fn validate_returning_target_item(
    ret_sym: SymbolId,
    using_params: &[coblang_syntax::ast::UsingParam],
    data: &coblang_syntax::ast::DataDivision,
    section_policy: ReturningSectionPolicy,
    proc_span: SourceSpan,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let lbl = interner.resolve_original(ret_sym).unwrap_or("RETURNING");
    if using_params.iter().any(|u| u.name == ret_sym) {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(proc_span),
            format!("'{lbl}' `USING` item duplicates `RETURNING` item"),
        ));
    }
    let linkage_hit = data
        .linkage
        .iter()
        .find(|e| e.name == coblang_syntax::ast::DataEntryName::Named(ret_sym));
    let other_hit = data
        .working_storage
        .iter()
        .chain(&data.local_storage)
        .find(|e| e.name == coblang_syntax::ast::DataEntryName::Named(ret_sym));
    if matches!(section_policy, ReturningSectionPolicy::LinkageOnly) && linkage_hit.is_none() {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(proc_span),
            String::from("`RETURNING` item is not defined in `LINKAGE SECTION`"),
        ));
        return;
    }
    if let Some(entry) = linkage_hit.or(other_hit) {
        let lvl = entry.level.as_u8();
        if lvl != 1 && lvl != 77 {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(proc_span),
                String::from("`RETURNING` item must have level `01` or `77`"),
            ));
        }
        if entry.occurs.is_some() {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(proc_span),
                format!("`RETURNING` item '{lbl}' should not have `OCCURS`"),
            ));
        }
        if entry.redefines.is_some() {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(proc_span),
                format!("'{lbl}' `REDEFINES` field not allowed here"),
            ));
        }
    }
}

/// Validates duplicate `SECTION`/`PARAGRAPH` labels and COBOL-2014 variable/label reuse (`syn_definition/0033..0035`).
///
/// # Arguments
///
/// * `proc_div` - AST [`ProcedureDivision`].
/// * `scope` - Unit lexical [`ScopeId`].
/// * `symtab` - Populated [`SymbolTable`].
/// * `dialect` - Active [`DialectConfig`].
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
pub fn validate_procedure_division_labels(
    proc_div: &ProcedureDivision,
    scope: ScopeId,
    symtab: &SymbolTable,
    dialect: &DialectConfig,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let mut ctx = LabelValidationCtx {
        scope,
        symtab,
        dialect,
        interner,
        sink,
    };
    let mut seen_sections = BTreeSet::new();
    let mut seen_unsectioned = BTreeSet::new();
    for para in &proc_div.paragraphs {
        check_label_redefinition_and_var_clash(
            para.name,
            para.span,
            &mut seen_unsectioned,
            &mut ctx,
        );
    }
    for sec in &proc_div.sections {
        if seen_unsectioned.contains(&sec.name) {
            let _ignored = seen_sections.insert(sec.name);
        }
        check_label_redefinition_and_var_clash(sec.name, sec.span, &mut seen_sections, &mut ctx);
        let mut seen_in_sec = BTreeSet::new();
        let _ignored = seen_in_sec.insert(sec.name);
        for para in &sec.paragraphs {
            check_label_redefinition_and_var_clash(
                para.name,
                para.span,
                &mut seen_in_sec,
                &mut ctx,
            );
        }
    }
}

/// Shared scope, symbol-table, dialect, and diagnostic context for procedure-label validation.
struct LabelValidationCtx<'a> {
    /// Unit lexical [`ScopeId`].
    scope: ScopeId,
    /// Populated [`SymbolTable`].
    symtab: &'a SymbolTable,
    /// Active [`DialectConfig`].
    dialect: &'a DialectConfig,
    /// Symbol interner.
    interner: &'a SymbolInterner,
    /// Diagnostic sink.
    sink: &'a mut DiagnosticSink,
}

/// Checks a single section or paragraph label for duplicate definition and COBOL-2014 data-name collision.
///
/// # Arguments
///
/// * `name` - Section or paragraph symbol.
/// * `span` - Header span.
/// * `seen` - Set of labels already declared in the current namespace.
/// * `ctx` - Shared [`LabelValidationCtx`].
fn check_label_redefinition_and_var_clash(
    name: SymbolId,
    span: SourceSpan,
    seen: &mut BTreeSet<SymbolId>,
    ctx: &mut LabelValidationCtx<'_>,
) {
    let lbl = ctx.interner.resolve_original(name).unwrap_or("label");
    if !seen.insert(name) {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            format!("redefinition of '{lbl}'"),
        ));
    }
    if matches!(
        ctx.dialect.base_dialect,
        Dialect::Cobol2002 | Dialect::Cobol2014 | Dialect::Cobol2023
    ) && ctx
        .symtab
        .scope(ctx.scope)
        .is_some_and(|sc| sc.by_name.contains_key(&name))
    {
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0009DialectUnconformable,
            Some(span),
            String::from(
                "user-defined word re-used with different type does not conform to ISO COBOL",
            ),
        ));
        ctx.sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            format!("redefinition of '{lbl}' as label-name"),
        ));
    }
}

/// Checks whether `required` is an ordered subsequence of `actual` ancestor qualifiers.
///
/// # Arguments
///
/// * `actual` - Candidate's full ancestor chain from immediate parent outward.
/// * `required` - User-supplied `IN`/`OF` qualifiers from immediate outward.
#[must_use]
fn qualifiers_match(actual: &[SymbolId], required: &[SymbolId]) -> bool {
    if required.is_empty() {
        return true;
    }
    let mut act_iter = actual.iter();
    for req in required {
        if !act_iter.any(|a| a == req) {
            return false;
        }
    }
    true
}

/// Helper alias keeping `HirCondition88` referenced for layout-to-symbol handoff.
pub type Condition88List = Vec<HirCondition88>;

/// Tuple `(opt_name, byte_offset, byte_len, ty, initial_value)` describing one `DEBUG-ITEM` subfield.
type DebugSubfieldSpec = (
    Option<&'static str>,
    u32,
    u32,
    HirType,
    Option<HirConstValue>,
);

/// Builds the 11 standard 132-byte `DEBUG-ITEM` subfield specifications.
fn build_debug_item_subfields() -> [DebugSubfieldSpec; 11] {
    let sub_ty = HirType::ZonedDecimal {
        digits: DigitCount::try_new(4).unwrap_or(DigitCount::ONE),
        scale: ScaleFactor::ZERO,
        sign: NumericSignSpec::SeparateLeading,
        blank_zero: BlankZeroSpec::RetainZero,
    };
    let space_val = Some(HirConstValue::Figurative(HirFigurative::Space));
    let zero_val = Some(HirConstValue::Figurative(HirFigurative::Zero));
    let alnum = |byte_len: u32| HirType::Alphanumeric {
        byte_len,
        justified: JustifiedSpec::Left,
    };
    [
        (Some("DEBUG-LINE"), 0, 6, alnum(6), space_val.clone()),
        (None, 6, 1, alnum(1), space_val.clone()),
        (Some("DEBUG-NAME"), 7, 30, alnum(30), space_val.clone()),
        (None, 37, 1, alnum(1), space_val.clone()),
        (Some("DEBUG-SUB-1"), 38, 5, sub_ty.clone(), zero_val.clone()),
        (None, 43, 1, alnum(1), space_val.clone()),
        (Some("DEBUG-SUB-2"), 44, 5, sub_ty.clone(), zero_val.clone()),
        (None, 49, 1, alnum(1), space_val.clone()),
        (Some("DEBUG-SUB-3"), 50, 5, sub_ty, zero_val),
        (None, 55, 1, alnum(1), space_val.clone()),
        (Some("DEBUG-CONTENTS"), 56, 76, alnum(76), space_val),
    ]
}

/// Unit tests for symbol-table special registers, procedure resolution, and `syn_definition` validators.
#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use coblang_common::{ExpansionId, FileConnectorId, FileId, SourceFormat};
    use coblang_diag::{SourceMap, WarningPolicy};
    use coblang_pp::{
        DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
    };
    use coblang_syntax::parse_preprocessed_unit;

    /// Creates a synthetic non-zero [`SourceSpan`].
    fn sp() -> SourceSpan {
        SourceSpan::new(
            FileId::new(0),
            ByteOffset::new(1),
            ByteLength::new(4),
            ExpansionId::ROOT,
        )
    }

    /// Interns `text` losslessly for unit tests.
    ///
    /// # Arguments
    ///
    /// * `interner` - Mutable [`SymbolInterner`].
    /// * `text` - Identifier text.
    fn sym(interner: &mut SymbolInterner, text: &str) -> SymbolId {
        interner.intern(text).unwrap_or(SymbolId::new(0))
    }

    /// Parses free-form COBOL `src` into `(CompilationGroup, SymbolInterner)`.
    ///
    /// # Arguments
    ///
    /// * `src` - Free-form COBOL source text.
    fn parse_group(src: &str) -> (CompilationGroup, SymbolInterner) {
        let mut sm = SourceMap::new();
        let mut interner = SymbolInterner::new();
        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 200);
        let resolver = InMemoryCopybookResolver::new();
        let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
        let pp_cfg = PreprocessConfig {
            initial_format: SourceFormat::Free,
            dialect_config: &dcfg,
            debug_policy: DebugLinePolicy::StripDebugLines,
            initial_defines: &[],
            copybook_resolver: &resolver,
        };
        let empty_grp = CompilationGroup {
            units: Vec::new(),
            turn_directives: Vec::new(),
            dpc_in_data_directives: Vec::new(),
            span: sp(),
        };
        let out_grp =
            preprocess_source_file("sym.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)
                .ok()
                .and_then(|pp| parse_preprocessed_unit(&pp, &dcfg, &mut interner, &mut sink).ok())
                .unwrap_or(empty_grp);
        (out_grp, interner)
    }

    /// Exercises custom/disabled special registers and `evict_synthesized_register_chain`.
    ///
    /// # Panics
    ///
    /// Panics if any assertion in this test fails.
    #[test]
    fn custom_registers_and_eviction_chain() {
        let mut interner = SymbolInterner::new();
        let mut symtab = SymbolTable::default();
        assert!(symtab.scope(ScopeId::new(99)).is_none());
        assert!(symtab.scope_mut(ScopeId::new(99)).is_none());
        symtab.register_device_mnemonic(ScopeId::new(99), SymbolId::new(0), SymbolId::new(1));
        symtab.evict_synthesized_register_chain(ScopeId::new(99), SymbolId::new(0), &[]);

        let parent = symtab.create_scope(None);
        let child = symtab.create_scope(Some(parent));
        let pre_scope = symtab.create_scope(None);
        let mut items = Vec::new();
        let _ignored = symtab.inject_special_registers(parent, &mut items, &mut interner);

        let tally_sym = sym(&mut interner, "TALLY");
        let dbg_sym = sym(&mut interner, "DEBUG-ITEM");
        for pre_sym in [tally_sym, dbg_sym] {
            symtab.insert_symbol(
                pre_scope,
                pre_sym,
                SymbolCandidate {
                    target: ResolvedSymbol::File(FileConnectorId::new(0)),
                    qualifiers: Vec::new(),
                    visibility: GlobalVisibility::Local,
                },
            );
        }
        let _ignored = symtab.inject_special_registers(pre_scope, &mut items, &mut interner);
        symtab.evict_synthesized_register_chain(pre_scope, tally_sym, &items);

        let mut custom = BTreeSet::new();
        let _ignored = custom.insert(String::from("MY-REG"));
        let _ignored = custom.insert(String::from("CURRENT-DATE"));
        let _ignored = custom.insert(String::from("TIME-OF-DAY"));
        let _ignored = custom.insert(String::from("RETURN-CODE"));
        let _ignored = symtab.inject_custom_registers(child, &custom, &mut items, &mut interner);
        let _ignored = symtab.inject_custom_registers(child, &custom, &mut items, &mut interner);

        let user_id = DataItemId::new(u32::try_from(items.len()).unwrap_or(0));
        items.push(HirDataItem {
            id: user_id,
            scope: child,
            name: Some(tally_sym),
            level: LevelNumber::Hierarchy(1),
            parent: None,
            children: Vec::new(),
            section: HirStorageSection::WorkingStorage,
            ty: HirType::Alphanumeric {
                byte_len: 1,
                justified: JustifiedSpec::Left,
            },
            byte_offset: ByteOffset::ZERO,
            total_byte_size: 1,
            dimensions: Vec::new(),
            redefines: None,
            strong_typedef: None,
            initial_value: None,
            span: sp(),
        });
        symtab.insert_symbol(
            child,
            tally_sym,
            SymbolCandidate {
                target: ResolvedSymbol::DataItem(user_id),
                qualifiers: Vec::new(),
                visibility: GlobalVisibility::Local,
            },
        );
        let rc_sym = sym(&mut interner, "RETURN-CODE");
        let unused_sym = sym(&mut interner, "NEVER-INSERTED");
        symtab.evict_synthesized_register_chain(child, unused_sym, &items);
        symtab.evict_synthesized_register_chain(child, rc_sym, &items);
        symtab.evict_synthesized_register_chain(child, tally_sym, &items);
        assert!(symtab.resolve_symbol_silent(child, rc_sym, &[]).is_none());
        assert_eq!(
            symtab.resolve_symbol_silent(child, tally_sym, &[]),
            Some(ResolvedSymbol::DataItem(user_id))
        );
    }

    /// Fixture bundle for sectioned procedure-resolution tests.
    struct SectionedProcFixture {
        /// Populated symbol interner.
        interner: SymbolInterner,
        /// Populated symbol table.
        symtab: SymbolTable,
        /// Root scope ID.
        scope: ScopeId,
        /// Section symbols `[S-1, S-2, S-3]`.
        secs: [SymbolId; 3],
        /// Paragraph symbols `[L, E-2, U-PARA, NO-SUCH-PARA]`.
        paras: [SymbolId; 4],
        /// Expected resolved [`ProcedureId`]s `[proc_local, proc_sec2, proc_ext2, proc_unsec]`.
        ids: [ProcedureId; 4],
    }

    /// Constructs a [`SectionedProcFixture`] with multiple sections and duplicate paragraph names.
    fn build_sectioned_proc_fixture() -> SectionedProcFixture {
        let mut interner = SymbolInterner::new();
        let mut symtab = SymbolTable::default();
        let scope = symtab.create_scope(None);
        let s1 = sym(&mut interner, "S-1");
        let s2 = sym(&mut interner, "S-2");
        let s3 = sym(&mut interner, "S-3");
        let l_sym = sym(&mut interner, "L");
        let e2 = sym(&mut interner, "E-2");
        let unsec = sym(&mut interner, "U-PARA");
        let undef = sym(&mut interner, "NO-SUCH-PARA");
        symtab.register_device_mnemonic(scope, s1, s2);
        let proc_local = ProcedureId::new(1);
        let proc_sec2 = ProcedureId::new(2);
        let proc_ext2 = ProcedureId::new(4);
        let proc_unsec = ProcedureId::new(6);
        for sc in &mut symtab.scopes {
            sc.procedures.extend([
                ProcedureEntry {
                    id: ProcedureId::new(0),
                    name: s1,
                    section: None,
                },
                ProcedureEntry {
                    id: proc_local,
                    name: l_sym,
                    section: Some(s1),
                },
                ProcedureEntry {
                    id: proc_sec2,
                    name: s2,
                    section: None,
                },
                ProcedureEntry {
                    id: ProcedureId::new(3),
                    name: l_sym,
                    section: Some(s2),
                },
                ProcedureEntry {
                    id: proc_ext2,
                    name: e2,
                    section: Some(s2),
                },
                ProcedureEntry {
                    id: ProcedureId::new(5),
                    name: s3,
                    section: None,
                },
                ProcedureEntry {
                    id: proc_unsec,
                    name: unsec,
                    section: None,
                },
            ]);
        }
        SectionedProcFixture {
            interner,
            symtab,
            scope,
            secs: [s1, s2, s3],
            paras: [l_sym, e2, unsec, undef],
            ids: [proc_local, proc_sec2, proc_ext2, proc_unsec],
        }
    }

    /// Exercises `resolve_procedure_in_section` local section disambiguation and cross-section `GO TO` warnings.
    ///
    /// # Panics
    ///
    /// Panics if any assertion in this test fails.
    #[test]
    fn resolve_procedure_local_disambiguation() {
        let fx = build_sectioned_proc_fixture();
        let [s1, s2, s3] = fx.secs;
        let [l_sym, _, _, _] = fx.paras;
        let [proc_local, proc_sec2, _, _] = fx.ids;
        let mut pol = WarningPolicy::new();
        let _ignored = pol.apply_cli_flag("-Wall");
        let _ignored = pol.apply_cli_flag("-Wunreachable");
        let mut sink = DiagnosticSink::new(pol, 100);
        assert!(
            fx.symtab
                .resolve_procedure_in_section(
                    SectionProcedureLookup {
                        scope: ScopeId::new(99),
                        name: l_sym,
                        section_qual: None,
                        current_section: None,
                        emit_goto_warnings: false,
                        span: sp(),
                    },
                    &fx.interner,
                    &mut sink
                )
                .is_none()
        );
        assert_eq!(
            fx.symtab.resolve_procedure_in_section(
                SectionProcedureLookup {
                    scope: fx.scope,
                    name: l_sym,
                    section_qual: Some(s1),
                    current_section: Some(s3),
                    emit_goto_warnings: false,
                    span: sp(),
                },
                &fx.interner,
                &mut sink
            ),
            Some(proc_local)
        );
        assert_eq!(
            fx.symtab.resolve_procedure_in_section(
                SectionProcedureLookup {
                    scope: fx.scope,
                    name: l_sym,
                    section_qual: None,
                    current_section: Some(s1),
                    emit_goto_warnings: true,
                    span: sp(),
                },
                &fx.interner,
                &mut sink
            ),
            Some(proc_local)
        );
        let _ignored = fx.symtab.resolve_procedure_in_section(
            SectionProcedureLookup {
                scope: fx.scope,
                name: l_sym,
                section_qual: None,
                current_section: None,
                emit_goto_warnings: false,
                span: sp(),
            },
            &fx.interner,
            &mut sink,
        );
        let _ignored = fx.symtab.resolve_procedure_in_section(
            SectionProcedureLookup {
                scope: fx.scope,
                name: s1,
                section_qual: None,
                current_section: Some(s1),
                emit_goto_warnings: true,
                span: sp(),
            },
            &fx.interner,
            &mut sink,
        );
        assert_eq!(
            fx.symtab.resolve_procedure_in_section(
                SectionProcedureLookup {
                    scope: fx.scope,
                    name: s2,
                    section_qual: None,
                    current_section: Some(s1),
                    emit_goto_warnings: true,
                    span: sp(),
                },
                &fx.interner,
                &mut sink
            ),
            Some(proc_sec2)
        );
    }

    /// Exercises `resolve_procedure_in_section` foreign/unsectioned `GO TO`, ambiguity, undefined, and duplicate targets.
    ///
    /// # Panics
    ///
    /// Panics if any assertion in this test fails.
    #[test]
    fn resolve_procedure_ambiguity_and_duplicates() {
        let mut fx = build_sectioned_proc_fixture();
        let [s1, _, s3] = fx.secs;
        let [l_sym, e2, unsec, undef] = fx.paras;
        let [_, _, proc_ext2, proc_unsec] = fx.ids;
        let mut pol = WarningPolicy::new();
        let _ignored = pol.apply_cli_flag("-Wall");
        let mut sink = DiagnosticSink::new(pol, 100);
        assert_eq!(
            fx.symtab.resolve_procedure_in_section(
                SectionProcedureLookup {
                    scope: fx.scope,
                    name: e2,
                    section_qual: None,
                    current_section: Some(s1),
                    emit_goto_warnings: true,
                    span: sp(),
                },
                &fx.interner,
                &mut sink
            ),
            Some(proc_ext2)
        );
        assert_eq!(
            fx.symtab.resolve_procedure_in_section(
                SectionProcedureLookup {
                    scope: fx.scope,
                    name: unsec,
                    section_qual: None,
                    current_section: Some(s1),
                    emit_goto_warnings: true,
                    span: sp(),
                },
                &fx.interner,
                &mut sink
            ),
            Some(proc_unsec)
        );
        let _ignored = fx.symtab.resolve_procedure_in_section(
            SectionProcedureLookup {
                scope: fx.scope,
                name: l_sym,
                section_qual: None,
                current_section: Some(s3),
                emit_goto_warnings: false,
                span: sp(),
            },
            &fx.interner,
            &mut sink,
        );
        let _ignored = fx.symtab.resolve_procedure_in_section(
            SectionProcedureLookup {
                scope: fx.scope,
                name: undef,
                section_qual: None,
                current_section: Some(s1),
                emit_goto_warnings: true,
                span: sp(),
            },
            &fx.interner,
            &mut sink,
        );
        let _ignored = fx.symtab.resolve_procedure_in_section(
            SectionProcedureLookup {
                scope: fx.scope,
                name: undef,
                section_qual: None,
                current_section: Some(s1),
                emit_goto_warnings: false,
                span: sp(),
            },
            &fx.interner,
            &mut sink,
        );
        for sc in &mut fx.symtab.scopes {
            sc.procedures.push(ProcedureEntry {
                id: ProcedureId::new(7),
                name: l_sym,
                section: Some(s1),
            });
        }
        let _ignored = fx.symtab.resolve_procedure_in_section(
            SectionProcedureLookup {
                scope: fx.scope,
                name: l_sym,
                section_qual: Some(s1),
                current_section: Some(s1),
                emit_goto_warnings: false,
                span: sp(),
            },
            &fx.interner,
            &mut sink,
        );
        assert!(sink.has_errors());
    }

    /// Exercises all exact/partial/ambiguous/global/qualifier branches of `lookup_symbol_status`.
    ///
    /// # Panics
    ///
    /// Panics if any assertion in this test fails.
    #[test]
    fn lookup_symbol_status_all_branches() {
        let mut interner = SymbolInterner::new();
        let mut symtab = SymbolTable::default();
        let parent = symtab.create_scope(None);
        let child = symtab.create_scope(Some(parent));
        let leaf = sym(&mut interner, "FLD");
        let q1 = sym(&mut interner, "GRP-A");
        let q2 = sym(&mut interner, "GRP-B");
        let g_const = sym(&mut interner, "G-CONST");
        symtab.insert_group_global_constant(g_const, HirConstValue::Bytes(vec![b'7']));

        symtab.insert_symbol(
            parent,
            leaf,
            SymbolCandidate {
                target: ResolvedSymbol::DataItem(DataItemId::new(1)),
                qualifiers: vec![q1],
                visibility: GlobalVisibility::Local,
            },
        );
        symtab.insert_symbol(
            parent,
            leaf,
            SymbolCandidate {
                target: ResolvedSymbol::DataItem(DataItemId::new(2)),
                qualifiers: vec![q2],
                visibility: GlobalVisibility::Global,
            },
        );
        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
        assert!(
            symtab
                .resolve_symbol(ScopeId::new(99), leaf, &[], sp(), &interner, &mut sink)
                .is_none()
        );
        assert_eq!(
            symtab.resolve_symbol(child, leaf, &[q2], sp(), &interner, &mut sink),
            Some(ResolvedSymbol::DataItem(DataItemId::new(2)))
        );
        assert_eq!(
            symtab.resolve_symbol(child, leaf, &[], sp(), &interner, &mut sink),
            Some(ResolvedSymbol::DataItem(DataItemId::new(2)))
        );
        assert!(
            symtab
                .resolve_symbol(child, leaf, &[q1], sp(), &interner, &mut sink)
                .is_none()
        );
        assert_eq!(
            symtab.resolve_symbol(child, g_const, &[], sp(), &interner, &mut sink),
            Some(ResolvedSymbol::Constant(HirConstValue::Bytes(vec![b'7'])))
        );
        assert!(
            symtab
                .resolve_symbol(child, g_const, &[q1], sp(), &interner, &mut sink)
                .is_none()
        );

        symtab.insert_symbol(
            child,
            leaf,
            SymbolCandidate {
                target: ResolvedSymbol::DataItem(DataItemId::new(3)),
                qualifiers: vec![q1],
                visibility: GlobalVisibility::Local,
            },
        );
        symtab.insert_symbol(
            child,
            leaf,
            SymbolCandidate {
                target: ResolvedSymbol::DataItem(DataItemId::new(4)),
                qualifiers: vec![q2],
                visibility: GlobalVisibility::Local,
            },
        );
        let _ignored = symtab.resolve_symbol(child, leaf, &[], sp(), &interner, &mut sink);
        symtab.insert_symbol(
            child,
            leaf,
            SymbolCandidate {
                target: ResolvedSymbol::DataItem(DataItemId::new(5)),
                qualifiers: vec![q1],
                visibility: GlobalVisibility::Local,
            },
        );
        let _ignored = symtab.resolve_symbol(child, leaf, &[q1], sp(), &interner, &mut sink);
    }

    /// Exercises `validate_compilation_group_definitions` on C keywords, `COMMON`, nested collisions, and `PROGRAM-ID` identifiers.
    ///
    /// # Panics
    ///
    /// Panics if any assertion in this test fails.
    #[test]
    fn compilation_group_program_id_and_nesting_diagnostics() {
        let src = r"
IDENTIFICATION DIVISION.
PROGRAM-ID. short IS COMMON.
ENVIRONMENT DIVISION.
INPUT-OUTPUT SECTION.
FILE-CONTROL.
    SELECT F-IN ASSIGN TO 'f'.
DATA DIVISION.
FILE SECTION.
FD F-IN.
01 F-REC PIC X.
WORKING-STORAGE SECTION.
01 FILLER PIC X.
01 short PIC X.
01 OUTER-VAR PIC X.
PROCEDURE DIVISION RETURNING UNDEF-RET.
short.
P-OK.
S-SEC SECTION.
short.
P-OK2.
    STOP RUN.
IDENTIFICATION DIVISION.
PROGRAM-ID. SUB-CMN IS COMMON.
PROCEDURE DIVISION.
    GOBACK.
END PROGRAM SUB-CMN.
IDENTIFICATION DIVISION.
PROGRAM-ID. OUTER-VAR.
PROCEDURE DIVISION.
    IDENTIFICATION DIVISION.
    PROGRAM-ID. OUTER-VAR.
    PROCEDURE DIVISION.
        GOBACK.
    END PROGRAM OUTER-VAR.
    IDENTIFICATION DIVISION.
    PROGRAM-ID. SUB-CMN.
    PROCEDURE DIVISION.
        GOBACK.
    END PROGRAM SUB-CMN.
END PROGRAM OUTER-VAR.
END PROGRAM short.
IDENTIFICATION DIVISION.
PROGRAM-ID. short.
PROCEDURE DIVISION.
short SECTION.
    STOP RUN.
END PROGRAM short.
IDENTIFICATION DIVISION.
CLASS-ID. C-DUMMY.
END CLASS C-DUMMY.
";
        let (grp, interner) = parse_group(src);
        let mut pol = WarningPolicy::new();
        let _ignored = pol.apply_cli_flag("-Wall");
        let mut sink = DiagnosticSink::new(pol, 200);
        validate_compilation_group_definitions(&grp, Some("short"), &interner, &mut sink);
        validate_compilation_group_definitions(&grp, Some("ok_stem"), &interner, &mut sink);
        let iso2023 = DialectConfig::for_dialect(Dialect::Cobol2023);
        let gnu_cfg = DialectConfig::for_dialect(Dialect::Gnu);
        validate_program_group_definitions(&grp, &iso2023, &interner, &mut sink);
        validate_program_group_definitions(&grp, &gnu_cfg, &interner, &mut sink);
        validate_main_program_returning_omitted(
            ProgramEntryRole::ExecutableMain,
            ReturningHeaderClause::Omitted,
            sp(),
            &mut sink,
        );
        validate_main_program_returning_omitted(
            ProgramEntryRole::ExecutableMain,
            ReturningHeaderClause::NamedOrAbsent,
            sp(),
            &mut sink,
        );
        validate_main_program_returning_omitted(
            ProgramEntryRole::Subprogram,
            ReturningHeaderClause::Omitted,
            sp(),
            &mut sink,
        );
        let long_id = "A".repeat(35);
        for bad_id in [
            "",
            " p",
            "p ",
            "-p",
            "A/B",
            "A\\B",
            "A'B",
            "A\"B",
            long_id.as_str(),
        ] {
            validate_program_id_identifier(bad_id, sp(), &mut sink);
        }
        assert!(sink.has_errors());
    }

    /// Exercises `FUNCTION-ID` prototypes/definitions and `RETURNING` validation.
    ///
    /// # Panics
    ///
    /// Panics if any assertion in this test fails.
    #[test]
    fn function_units_returning_and_procedure_labels() {
        let src = r#"
IDENTIFICATION DIVISION.
FUNCTION-ID. F1 AS "f1" IS PROTOTYPE.
DATA DIVISION.
LINKAGE SECTION.
01 R1 PIC 9.
PROCEDURE DIVISION RETURNING R1.
END FUNCTION F1.
IDENTIFICATION DIVISION.
FUNCTION-ID. F1 AS "f1" IS PROTOTYPE.
DATA DIVISION.
LINKAGE SECTION.
01 R1 PIC 9.
PROCEDURE DIVISION RETURNING R1.
END FUNCTION F1.
IDENTIFICATION DIVISION.
FUNCTION-ID. F1 AS "f1".
DATA DIVISION.
LINKAGE SECTION.
01 R1 PIC 9.
PROCEDURE DIVISION RETURNING R1.
    GOBACK.
END FUNCTION F1.
IDENTIFICATION DIVISION.
FUNCTION-ID. F2.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-R PIC 9.
PROCEDURE DIVISION RETURNING WS-R.
    GOBACK.
END FUNCTION F2.
IDENTIFICATION DIVISION.
FUNCTION-ID. F2.
PROCEDURE DIVISION.
    GOBACK.
END FUNCTION F2.
IDENTIFICATION DIVISION.
FUNCTION-ID. F3.
DATA DIVISION.
LINKAGE SECTION.
01 G1.
   05 SUB-R PIC 9 OCCURS 2.
PROCEDURE DIVISION USING SUB-R RETURNING SUB-R.
    GOBACK.
END FUNCTION F3.
IDENTIFICATION DIVISION.
FUNCTION-ID. F4.
DATA DIVISION.
LINKAGE SECTION.
01 BASE-R PIC 9.
01 RED-R REDEFINES BASE-R PIC 9.
PROCEDURE DIVISION RETURNING RED-R.
    GOBACK.
END FUNCTION F4.
IDENTIFICATION DIVISION.
FUNCTION-ID. F2 IS PROTOTYPE.
DATA DIVISION.
LINKAGE SECTION.
77 R77 PIC 9.
PROCEDURE DIVISION RETURNING R77.
END FUNCTION F2.
"#;
        let (grp, interner) = parse_group(src);
        let mut pol = WarningPolicy::new();
        let _ignored = pol.apply_cli_flag("-Wall");
        let mut sink = DiagnosticSink::new(pol, 200);
        validate_compilation_group_definitions(&grp, None, &interner, &mut sink);
        assert!(sink.has_errors());
    }

    /// Exercises `validate_procedure_division_labels` duplicate sections/paragraphs and COBOL-2014 variable reuse.
    ///
    /// # Panics
    ///
    /// Panics if any assertion in this test fails.
    #[test]
    fn procedure_label_redefinitions_and_iso_reuse() {
        let mut pol = WarningPolicy::new();
        let _ignored = pol.apply_cli_flag("-Wall");
        let mut sink = DiagnosticSink::new(pol, 200);
        let lbl_src = r"
IDENTIFICATION DIVISION.
PROGRAM-ID. LBLPROG.
DATA DIVISION.
WORKING-STORAGE SECTION.
77 WORD PIC 9.
PROCEDURE DIVISION.
U1.
U1.
U1 SECTION.
WORD SECTION.
WORD.
P-CLEAN.
    STOP RUN.
END PROGRAM LBLPROG.
IDENTIFICATION DIVISION.
CLASS-ID. LBL-CLS.
END CLASS LBL-CLS.
";
        let (lbl_grp, mut lbl_int) = parse_group(lbl_src);
        let mut st = SymbolTable::default();
        let sc = st.create_scope(None);
        let w_sym = sym(&mut lbl_int, "WORD");
        st.insert_symbol(
            sc,
            w_sym,
            SymbolCandidate {
                target: ResolvedSymbol::DataItem(DataItemId::new(0)),
                qualifiers: Vec::new(),
                visibility: GlobalVisibility::Local,
            },
        );
        let iso = DialectConfig::for_dialect(Dialect::Cobol2014);
        let gnu = DialectConfig::for_dialect(Dialect::Gnu);
        for unit in &lbl_grp.units {
            if let CompilationUnit::Program(p) = unit {
                validate_procedure_division_labels(
                    &p.procedure,
                    sc,
                    &st,
                    &iso,
                    &lbl_int,
                    &mut sink,
                );
                validate_procedure_division_labels(
                    &p.procedure,
                    sc,
                    &st,
                    &gnu,
                    &lbl_int,
                    &mut sink,
                );
            }
        }
        assert!(sink.has_errors());
    }

    /// Exercises `insert_group_global_constant` resolution across sibling scopes and qualified non-fallback.
    ///
    /// # Panics
    ///
    /// Panics if any assertion in this test fails.
    #[test]
    fn group_global_constant_resolution_branches() {
        let mut interner = SymbolInterner::new();
        let mut st = SymbolTable::default();
        let sc = st.create_scope(None);
        let g_sym = sym(&mut interner, "GLOB-78");
        let q_sym = sym(&mut interner, "SOME-GRP");
        let missing_sym = sym(&mut interner, "MISSING-78");
        st.insert_group_global_constant(g_sym, HirConstValue::Bytes(b"GVAL".to_vec()));

        assert!(matches!(
            st.resolve_symbol_silent(sc, g_sym, &[]),
            Some(ResolvedSymbol::Constant(_))
        ));
        assert!(st.resolve_symbol_silent(sc, g_sym, &[q_sym]).is_none());
        assert!(st.resolve_symbol_silent(sc, missing_sym, &[]).is_none());
    }

    /// Exercises `in_ignored_branch`, `evict_synthesized_debug_item_group`, `__MISSING_IDENT`,
    ///
    /// dialect-reserved undefined words, duplicate `resolve_procedure`, synthetic/prototype programs,
    /// section redefinitions, and `validate_main_program_using_params`.
    ///
    /// # Panics
    ///
    /// Panics if any assertion in this test fails.
    #[test]
    fn ignored_branch_debug_evict_synth_prog_and_main_using() {
        let mut interner = SymbolInterner::new();
        let s_undef = sym(&mut interner, "UNDEF-IG");
        let s_missing = sym(&mut interner, "__MISSING_IDENT");
        let s_other_res = sym(&mut interner, "CONSOLE");
        let s_proc_miss = sym(&mut interner, "NO-SUCH-PARA");

        let mut symtab = SymbolTable::default();
        let parent = symtab.create_scope(None);
        let child = symtab.create_scope(Some(parent));
        let mut items = Vec::new();
        let _ignored = symtab.inject_special_registers(parent, &mut items, &mut interner);
        let _ignored = symtab.inject_special_registers(child, &mut items, &mut interner);
        symtab.insert_symbol(
            child,
            SymbolId::new(99_999),
            SymbolCandidate {
                target: ResolvedSymbol::Condition88(0),
                qualifiers: Vec::new(),
                visibility: GlobalVisibility::Local,
            },
        );
        symtab.evict_synthesized_debug_item_group(ScopeId::new(999), &items, &interner);
        symtab.evict_synthesized_debug_item_group(child, &items, &interner);

        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 200);
        assert!(
            symtab
                .resolve_symbol(parent, s_missing, &[], sp(), &interner, &mut sink)
                .is_none()
        );
        let _ignored = symtab.resolve_symbol(parent, s_other_res, &[], sp(), &interner, &mut sink);
        let prev = symtab.set_in_ignored_branch(true);
        assert!(!prev);
        let _ignored = symtab.resolve_symbol(parent, s_undef, &[], sp(), &interner, &mut sink);
        let _ignored = symtab.resolve_symbol(parent, s_undef, &[], sp(), &interner, &mut sink);
        let _ignored = symtab.set_in_ignored_branch(false);
        let _ignored =
            symtab.resolve_procedure(parent, s_proc_miss, None, sp(), &interner, &mut sink);
        let _ignored =
            symtab.resolve_procedure(parent, s_proc_miss, None, sp(), &interner, &mut sink);

        let prog_src = r"
IDENTIFICATION DIVISION.
FUNCTION-ID. FN-DUM.
END FUNCTION FN-DUM.
IDENTIFICATION DIVISION.
PROGRAM-ID. PROTO-DUP IS PROTOTYPE.
END PROGRAM PROTO-DUP.
IDENTIFICATION DIVISION.
PROGRAM-ID. PROTO-DUP IS PROTOTYPE.
END PROGRAM PROTO-DUP.
IDENTIFICATION DIVISION.
PROGRAM-ID. OUTER-P.
DATA DIVISION.
WORKING-STORAGE SECTION.
01 OUTER-P PIC X.
01 __SYNTH PIC X.
PROCEDURE DIVISION.
TOP-DUP.
    CONTINUE.
SEC-A SECTION.
    CONTINUE.
SEC-A SECTION.
SEC-A.
    CONTINUE.
TOP-DUP SECTION.
    STOP RUN.
IDENTIFICATION DIVISION.
PROGRAM-ID. __SYNTH.
END PROGRAM __SYNTH.
END PROGRAM OUTER-P.
";
        let (mut grp, p_int) = parse_group(prog_src);
        let mut ignore_redef = DialectConfig::for_dialect(Dialect::Cobol2023);
        let _ignored = ignore_redef.feature_rules.insert(
            coblang_diag::FeatureRuleKey::ProgramNameRedefinition,
            coblang_diag::FeatureDisposition::Ignore,
        );
        for u in &mut grp.units {
            if let CompilationUnit::Program(p) = u {
                p.identification.program_id.raw_name = None;
                validate_procedure_section_redefinitions(&p.procedure, &p_int, &mut sink);
            }
        }
        validate_program_group_definitions(&grp, &ignore_redef, &p_int, &mut sink);
        exercise_main_using_unit_helper();
    }

    /// Exercises `validate_main_program_using_params` and `first_proc_division_stmt_span` across all AST shapes.
    fn exercise_main_using_unit_helper() {
        let mut pol = WarningPolicy::new();
        let _ignored = pol.apply_cli_flag("-Wall");
        let mut sink = DiagnosticSink::new(pol, 200);
        let snippets = [
            "IDENTIFICATION DIVISION.\nFUNCTION-ID. F0.\nEND FUNCTION F0.\nIDENTIFICATION DIVISION.\nPROGRAM-ID. M0.\nPROCEDURE DIVISION USING P-G.\n    STOP RUN.\n",
            "IDENTIFICATION DIVISION.\nPROGRAM-ID. M1.\nPROCEDURE DIVISION.\nP1.\n    CONTINUE.\n",
            "IDENTIFICATION DIVISION.\nPROGRAM-ID. M2.\nPROCEDURE DIVISION.\nSEC1 SECTION.\n    CONTINUE.\n",
            "IDENTIFICATION DIVISION.\nPROGRAM-ID. M3.\nPROCEDURE DIVISION.\nSEC1 SECTION.\nP1.\n    CONTINUE.\n",
            "IDENTIFICATION DIVISION.\nPROGRAM-ID. M4.\nPROCEDURE DIVISION.\nP1.\nSEC1 SECTION.\nP2.\n",
        ];
        for (idx, snippet) in snippets.iter().enumerate() {
            let (mut grp, mut int) = parse_group(snippet);
            let p_sym = sym(&mut int, "P-G");
            let c0_sym = sym(&mut int, "C-LEN");
            let c1_sym = sym(&mut int, "C-TXT");
            let mut st = SymbolTable::default();
            let sc = st.create_scope(None);
            for u in &mut grp.units {
                if let CompilationUnit::Program(p) = u {
                    if idx > 0 {
                        p.procedure.span = None;
                        p.procedure
                            .header
                            .using_params
                            .push(coblang_syntax::ast::UsingParam {
                                mode: coblang_syntax::ast::PassingMode::ByReference,
                                optionality: coblang_syntax::ast::ParamOptionality::Required,
                                name: p_sym,
                                span: sp(),
                            });
                    }
                    validate_main_program_using_params(
                        ProgramEntryRole::ExecutableMain,
                        &p.procedure,
                        sc,
                        &st,
                        &[],
                        &int,
                        &mut sink,
                    );
                    if idx == 0 {
                        validate_main_program_using_params(
                            ProgramEntryRole::Subprogram,
                            &p.procedure,
                            sc,
                            &st,
                            &[],
                            &int,
                            &mut sink,
                        );
                        let mut ch_proc = p.procedure.clone();
                        ch_proc.header.chaining_params.push(p_sym);
                        validate_main_program_using_params(
                            ProgramEntryRole::ExecutableMain,
                            &ch_proc,
                            sc,
                            &st,
                            &[],
                            &int,
                            &mut sink,
                        );
                        let mut no_u = p.procedure.clone();
                        no_u.header.using_params.clear();
                        validate_main_program_using_params(
                            ProgramEntryRole::ExecutableMain,
                            &no_u,
                            sc,
                            &st,
                            &[],
                            &int,
                            &mut sink,
                        );
                        check_main_using_item_variants(
                            &p.procedure,
                            sc,
                            &mut st,
                            (p_sym, c0_sym, c1_sym),
                            &int,
                            &mut sink,
                        );
                    }
                }
            }
        }
    }

    /// Constructs a synthetic `LINKAGE SECTION` [`HirDataItem`] for `USING` parameter validation tests.
    ///
    /// # Arguments
    ///
    /// * `sc` - Scope ID.
    /// * `id` - Raw item ID.
    /// * `nm` - Optional item name.
    /// * `ty` - Item [`HirType`].
    /// * `children` - Child [`DataItemId`] list.
    fn mk_using_test_item(
        sc: ScopeId,
        id: u32,
        nm: Option<SymbolId>,
        ty: HirType,
        children: Vec<DataItemId>,
    ) -> HirDataItem {
        HirDataItem {
            id: DataItemId::new(id),
            scope: sc,
            name: nm,
            level: LevelNumber::Hierarchy(1),
            parent: None,
            children,
            section: HirStorageSection::Linkage,
            ty,
            byte_offset: ByteOffset::ZERO,
            total_byte_size: 4,
            dimensions: Vec::new(),
            redefines: None,
            strong_typedef: None,
            initial_value: None,
            span: sp(),
        }
    }

    /// Exercises valid, invalid, named, `FILLER`, and out-of-bounds parameter item trees for `validate_main_program_using_params`.
    ///
    /// # Arguments
    ///
    /// * `proc_div` - Parsed [`ProcedureDivision`].
    /// * `sc` - Scope ID.
    /// * `st` - Mutable [`SymbolTable`].
    /// * `syms` - `(p_sym, c0_sym, c1_sym)` parameter and child symbols.
    /// * `int` - Symbol interner.
    /// * `sink` - Diagnostic sink.
    fn check_main_using_item_variants(
        proc_div: &ProcedureDivision,
        sc: ScopeId,
        st: &mut SymbolTable,
        syms: (SymbolId, SymbolId, SymbolId),
        int: &SymbolInterner,
        sink: &mut DiagnosticSink,
    ) {
        let (p_sym, c0_sym, c1_sym) = syms;
        st.insert_symbol(
            sc,
            p_sym,
            SymbolCandidate {
                target: ResolvedSymbol::DataItem(DataItemId::new(0)),
                qualifiers: Vec::new(),
                visibility: GlobalVisibility::Local,
            },
        );
        let run = |items: &[HirDataItem], sink_ref: &mut DiagnosticSink| {
            validate_main_program_using_params(
                ProgramEntryRole::ExecutableMain,
                proc_div,
                sc,
                st,
                items,
                int,
                sink_ref,
            );
        };
        run(&[], sink);
        let gty = HirType::Group {
            static_byte_len: 4,
            odo_presence: DynamicOdoPresence::StaticSize,
        };
        run(
            &[mk_using_test_item(sc, 0, None, gty.clone(), Vec::new())],
            sink,
        );
        run(
            &[mk_using_test_item(
                sc,
                0,
                None,
                gty.clone(),
                vec![DataItemId::new(9), DataItemId::new(10)],
            )],
            sink,
        );
        let s16_ty = HirType::BinaryInt {
            byte_width: 2,
            digits: DigitCount::try_new(4).unwrap_or(DigitCount::ONE),
            scale: ScaleFactor::ZERO,
            sign: Signedness::Signed,
            endian: BinaryEndianness::BigEndian,
            trunc: TruncationPolicy::TruncateToPic,
        };
        let disp_ty = HirType::Alphanumeric {
            byte_len: 4,
            justified: JustifiedSpec::Left,
        };
        let grp_12 = mk_using_test_item(
            sc,
            0,
            None,
            gty,
            vec![DataItemId::new(1), DataItemId::new(2)],
        );
        run(
            &[
                grp_12.clone(),
                mk_using_test_item(sc, 1, Some(c0_sym), s16_ty, Vec::new()),
                mk_using_test_item(sc, 2, Some(c1_sym), disp_ty, Vec::new()),
            ],
            sink,
        );
        for (n0, n1) in [(Some(c0_sym), Some(c1_sym)), (None, None)] {
            run(
                &[
                    grp_12.clone(),
                    mk_using_test_item(sc, 1, n0, HirType::Pointer, Vec::new()),
                    mk_using_test_item(sc, 2, n1, HirType::Pointer, Vec::new()),
                ],
                sink,
            );
        }
    }

    /// Exercises `SymbolTable::inject_custom_registers` when the interner reaches its capacity limit.
    ///
    /// # Panics
    ///
    /// Panics if the capacity-limited interner unexpectedly succeeds.
    #[test]
    fn inject_custom_registers_interner_limit_error() {
        let mut st = SymbolTable::default();
        let sc = st.create_scope(None);
        let regs = BTreeSet::from([String::from("TIME-OF-DAY")]);
        let mut items = Vec::new();
        let mut capped = SymbolInterner::with_limit(0);
        assert!(
            st.inject_custom_registers(sc, &regs, &mut items, &mut capped)
                .is_err()
        );
    }
}
