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
}

impl SymbolTable {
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
            self.register_special_item_with_visibility(
                scope,
                "TALLY",
                tally_ty,
                4,
                GlobalVisibility::Global,
                synth_span,
                items,
                interner,
            )?;
        }
        let int_regs = [
            "SORT-RETURN",
            "NUMBER-OF-CALL-PARAMETERS",
            "LINAGE-COUNTER",
            "PAGE-COUNTER",
            "LINE-COUNTER",
            "PRINT-SWITCH",
        ];
        for reg in int_regs {
            self.register_special_item(scope, reg, s9_9.clone(), 4, synth_span, items, interner)?;
        }
        for reg in [
            "RETURN-CODE",
            "XML-CODE",
            "XML-INFORMATION",
            "JSON-CODE",
            "JSON-STATUS",
        ] {
            self.register_special_item(
                scope,
                reg,
                s9_9_pic.clone(),
                4,
                synth_span,
                items,
                interner,
            )?;
        }

        self.register_crt_status_special_register(scope, synth_span, items, interner)?;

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
            self.register_special_item(scope, reg, ty, len, synth_span, items, interner)?;
        }
        self.register_debug_item_group(scope, synth_span, items, interner)?;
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
                self.register_special_item(scope, reg, ty, sz, synth_span, items, interner)?;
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
    /// * `ty` - Synthesized HIR type.
    /// * `byte_size` - Static byte width.
    /// * `span` - Synthetic source span.
    /// * `items` - Program data-item arena.
    /// * `interner` - Symbol interner.
    #[expect(
        clippy::too_many_arguments,
        reason = "Internal special-register builder helper."
    )]
    fn register_special_item(
        &mut self,
        scope: ScopeId,
        reg: &str,
        ty: HirType,
        byte_size: u32,
        span: SourceSpan,
        items: &mut Vec<HirDataItem>,
        interner: &mut SymbolInterner,
    ) -> Result<()> {
        self.register_special_item_with_visibility(
            scope,
            reg,
            ty,
            byte_size,
            GlobalVisibility::Local,
            span,
            items,
            interner,
        )
    }

    /// Inserts a synthesized special-register [`HirDataItem`] with explicit [`GlobalVisibility`].
    ///
    /// # Arguments
    ///
    /// * `scope` - Target program/function/method scope.
    /// * `reg` - Special register name.
    /// * `ty` - Synthesized HIR type.
    /// * `byte_size` - Static byte width.
    /// * `visibility` - Lexical visibility (`Local` vs `Global` for `TALLY`).
    /// * `span` - Synthetic source span.
    /// * `items` - Program data-item arena.
    /// * `interner` - Symbol interner.
    #[expect(
        clippy::too_many_arguments,
        reason = "Internal special-register builder helper with explicit visibility."
    )]
    fn register_special_item_with_visibility(
        &mut self,
        scope: ScopeId,
        reg: &str,
        ty: HirType,
        byte_size: u32,
        visibility: GlobalVisibility,
        span: SourceSpan,
        items: &mut Vec<HirDataItem>,
        interner: &mut SymbolInterner,
    ) -> Result<()> {
        let sym = interner.intern(reg)?;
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
        Ok(())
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
                    let _ = sc.by_name.remove(&reg_sym);
                }
            }
            cur_opt = next_parent;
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
            let _ = sc.device_mnemonics.insert(mnemonic);
            let _ = sc.device_mnemonic_targets.insert(mnemonic, system_device);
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
            let label = interner.resolve_original(base).unwrap_or("identifier");
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0004UndefinedSymbol,
                Some(span),
                format!("`{label}` is not defined"),
            ));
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
            let label = interner.resolve_original(name).unwrap_or("procedure");
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0004UndefinedSymbol,
                Some(span),
                format!("`{label}` is not a defined paragraph or section"),
            ));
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
    /// * `scope` - Current program scope.
    /// * `name` - Target paragraph or section symbol.
    /// * `section_qual` - Explicit `IN`/`OF` section qualifier, if any.
    /// * `current_section` - Enclosing `SECTION` symbol of the referencing statement, if any.
    /// * `emit_goto_warnings` - Whether `-Wgoto-section` and `-Wgoto-different-section` should be emitted.
    /// * `span` - Reference source span.
    /// * `interner` - Symbol interner.
    /// * `sink` - Diagnostic sink.
    #[expect(
        clippy::too_many_arguments,
        reason = "Resolves section-sensitive procedure target and optional GO TO flow warnings."
    )]
    pub fn resolve_procedure_in_section(
        &self,
        scope: ScopeId,
        name: SymbolId,
        section_qual: Option<SymbolId>,
        current_section: Option<SymbolId>,
        emit_goto_warnings: bool,
        span: SourceSpan,
        interner: &SymbolInterner,
        sink: &mut DiagnosticSink,
    ) -> Option<ProcedureId> {
        let sc = self.scope(scope)?;
        let matches: Vec<&ProcedureEntry> = sc
            .procedures
            .iter()
            .filter(|p| p.name == name && section_qual.is_none_or(|sq| p.section == Some(sq)))
            .collect();
        let chosen = if let [only] = matches.as_slice() {
            Some(*only)
        } else if matches.is_empty() {
            let label = interner.resolve_original(name).unwrap_or("procedure");
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0004UndefinedSymbol,
                Some(span),
                format!("`{label}` is not a defined paragraph or section"),
            ));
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
    if is_section_hdr && current_section != Some(target.name) {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::Unreachable,
            Some(span),
            format!("GO TO SECTION '{label}'"),
        ));
    } else if let Some(tgt_sec) = target.section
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
    } else if raw_name.starts_with([' ', '-']) || raw_name.ends_with([' ', '-']) {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            format!(
                "invalid PROGRAM-ID '{raw_name}' - name cannot begin or end with space or hyphen"
            ),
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

/// Entry-point role of a compiled COBOL program unit (`-x` executable main vs callable module).
#[derive(Clone, Copy)]
pub enum ProgramEntryRole {
    /// Outermost executable main entry point (`-x`).
    ExecutableMain,
    /// Callable subprogram or dynamically loadable module (`-m`).
    Subprogram,
}

/// Form of the `PROCEDURE DIVISION RETURNING` header clause.
#[derive(Clone, Copy)]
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
    sibling_names: &mut BTreeSet<SymbolId>,
    enclosing: (
        &mut Vec<SymbolId>,
        &mut BTreeSet<SymbolId>,
        &BTreeSet<SymbolId>,
    ),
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
    let dup_prog = !sibling_names.insert(pid.name)
        || ancestors.contains(&pid.name)
        || visible_commons.contains(&pid.name);
    if dup_prog {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(pid.span),
            format!("redefinition of program name '{raw}'"),
        ));
    }
    if depth > 0 && pid.attributes.common == CommonVisibility::Common {
        let _ = visible_commons.insert(pid.name);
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
    ancestors.push(pid.name);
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
    let _ = ancestors.pop();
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
            let _ = data_syms.insert(sym);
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
        let _ = seen_funcs.insert(fid.name, fid.prototype);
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
    let mut seen_sections = BTreeSet::new();
    let mut seen_unsectioned = BTreeSet::new();
    for para in &proc_div.paragraphs {
        check_label_redefinition_and_var_clash(
            para.name,
            para.span,
            &mut seen_unsectioned,
            scope,
            symtab,
            dialect,
            interner,
            sink,
        );
    }
    for sec in &proc_div.sections {
        if seen_unsectioned.contains(&sec.name) {
            let _ = seen_sections.insert(sec.name);
        }
        check_label_redefinition_and_var_clash(
            sec.name,
            sec.span,
            &mut seen_sections,
            scope,
            symtab,
            dialect,
            interner,
            sink,
        );
        let mut seen_in_sec = BTreeSet::new();
        let _ = seen_in_sec.insert(sec.name);
        for para in &sec.paragraphs {
            check_label_redefinition_and_var_clash(
                para.name,
                para.span,
                &mut seen_in_sec,
                scope,
                symtab,
                dialect,
                interner,
                sink,
            );
        }
    }
}

/// Checks a single section or paragraph label for duplicate definition and COBOL-2014 data-name collision.
///
/// # Arguments
///
/// * `name` - Section or paragraph symbol.
/// * `span` - Header span.
/// * `seen` - Set of labels already declared in the current namespace.
/// * `scope` - Unit lexical [`ScopeId`].
/// * `symtab` - Populated [`SymbolTable`].
/// * `dialect` - Active [`DialectConfig`].
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
#[expect(
    clippy::too_many_arguments,
    reason = "Checks both duplicate procedure labels and strict-ISO data-name reuse."
)]
fn check_label_redefinition_and_var_clash(
    name: SymbolId,
    span: SourceSpan,
    seen: &mut BTreeSet<SymbolId>,
    scope: ScopeId,
    symtab: &SymbolTable,
    dialect: &DialectConfig,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let lbl = interner.resolve_original(name).unwrap_or("label");
    if !seen.insert(name) {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            format!("redefinition of '{lbl}'"),
        ));
    }
    if matches!(
        dialect.base_dialect,
        Dialect::Cobol2002 | Dialect::Cobol2014 | Dialect::Cobol2023
    ) && symtab
        .scope(scope)
        .is_some_and(|sc| sc.by_name.contains_key(&name))
    {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0009DialectUnconformable,
            Some(span),
            String::from(
                "user-defined word re-used with different type does not conform to ISO COBOL",
            ),
        ));
        sink.emit(Diagnostic::error(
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
        let out_grp =
            preprocess_source_file("sym.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)
                .ok()
                .and_then(|pp| parse_preprocessed_unit(&pp, &dcfg, &mut interner, &mut sink).ok())
                .unwrap_or(CompilationGroup {
                    units: Vec::new(),
                    turn_directives: Vec::new(),
                    dpc_in_data_directives: Vec::new(),
                    span: sp(),
                });
        (out_grp, interner)
    }

    /// Exercises custom/disabled special registers and `evict_synthesized_register_chain`.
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
        let _ = symtab.inject_special_registers(parent, &mut items, &mut interner);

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
        let _ = symtab.inject_special_registers(pre_scope, &mut items, &mut interner);
        symtab.evict_synthesized_register_chain(pre_scope, tally_sym, &items);

        let mut custom = BTreeSet::new();
        let _ = custom.insert(String::from("MY-REG"));
        let _ = custom.insert(String::from("CURRENT-DATE"));
        let _ = custom.insert(String::from("TIME-OF-DAY"));
        let _ = custom.insert(String::from("RETURN-CODE"));
        let _ = symtab.inject_custom_registers(child, &custom, &mut items, &mut interner);
        let _ = symtab.inject_custom_registers(child, &custom, &mut items, &mut interner);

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
    #[test]
    fn resolve_procedure_local_disambiguation() {
        let fx = build_sectioned_proc_fixture();
        let [s1, s2, s3] = fx.secs;
        let [l_sym, _, _, _] = fx.paras;
        let [proc_local, proc_sec2, _, _] = fx.ids;
        let mut pol = WarningPolicy::new();
        let _ = pol.apply_cli_flag("-Wall");
        let _ = pol.apply_cli_flag("-Wunreachable");
        let mut sink = DiagnosticSink::new(pol, 100);
        assert!(
            fx.symtab
                .resolve_procedure_in_section(
                    ScopeId::new(99),
                    l_sym,
                    None,
                    None,
                    false,
                    sp(),
                    &fx.interner,
                    &mut sink
                )
                .is_none()
        );
        assert_eq!(
            fx.symtab.resolve_procedure_in_section(
                fx.scope,
                l_sym,
                Some(s1),
                Some(s3),
                false,
                sp(),
                &fx.interner,
                &mut sink
            ),
            Some(proc_local)
        );
        assert_eq!(
            fx.symtab.resolve_procedure_in_section(
                fx.scope,
                l_sym,
                None,
                Some(s1),
                true,
                sp(),
                &fx.interner,
                &mut sink
            ),
            Some(proc_local)
        );
        let _ = fx.symtab.resolve_procedure_in_section(
            fx.scope,
            l_sym,
            None,
            None,
            false,
            sp(),
            &fx.interner,
            &mut sink,
        );
        let _ = fx.symtab.resolve_procedure_in_section(
            fx.scope,
            s1,
            None,
            Some(s1),
            true,
            sp(),
            &fx.interner,
            &mut sink,
        );
        assert_eq!(
            fx.symtab.resolve_procedure_in_section(
                fx.scope,
                s2,
                None,
                Some(s1),
                true,
                sp(),
                &fx.interner,
                &mut sink
            ),
            Some(proc_sec2)
        );
    }

    /// Exercises `resolve_procedure_in_section` foreign/unsectioned `GO TO`, ambiguity, undefined, and duplicate targets.
    #[test]
    fn resolve_procedure_ambiguity_and_duplicates() {
        let mut fx = build_sectioned_proc_fixture();
        let [s1, _, s3] = fx.secs;
        let [l_sym, e2, unsec, undef] = fx.paras;
        let [_, _, proc_ext2, proc_unsec] = fx.ids;
        let mut pol = WarningPolicy::new();
        let _ = pol.apply_cli_flag("-Wall");
        let mut sink = DiagnosticSink::new(pol, 100);
        assert_eq!(
            fx.symtab.resolve_procedure_in_section(
                fx.scope,
                e2,
                None,
                Some(s1),
                true,
                sp(),
                &fx.interner,
                &mut sink
            ),
            Some(proc_ext2)
        );
        assert_eq!(
            fx.symtab.resolve_procedure_in_section(
                fx.scope,
                unsec,
                None,
                Some(s1),
                true,
                sp(),
                &fx.interner,
                &mut sink
            ),
            Some(proc_unsec)
        );
        let _ = fx.symtab.resolve_procedure_in_section(
            fx.scope,
            l_sym,
            None,
            Some(s3),
            false,
            sp(),
            &fx.interner,
            &mut sink,
        );
        let _ = fx.symtab.resolve_procedure_in_section(
            fx.scope,
            undef,
            None,
            Some(s1),
            true,
            sp(),
            &fx.interner,
            &mut sink,
        );
        let _ = fx.symtab.resolve_procedure_in_section(
            fx.scope,
            undef,
            None,
            Some(s1),
            false,
            sp(),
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
        let _ = fx.symtab.resolve_procedure_in_section(
            fx.scope,
            l_sym,
            Some(s1),
            Some(s1),
            false,
            sp(),
            &fx.interner,
            &mut sink,
        );
        assert!(sink.has_errors());
    }

    /// Exercises all exact/partial/ambiguous/global/qualifier branches of `lookup_symbol_status`.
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
        let _ = symtab.resolve_symbol(child, leaf, &[], sp(), &interner, &mut sink);
        symtab.insert_symbol(
            child,
            leaf,
            SymbolCandidate {
                target: ResolvedSymbol::DataItem(DataItemId::new(5)),
                qualifiers: vec![q1],
                visibility: GlobalVisibility::Local,
            },
        );
        let _ = symtab.resolve_symbol(child, leaf, &[q1], sp(), &interner, &mut sink);
    }

    /// Exercises `validate_compilation_group_definitions` on C keywords, `COMMON`, nested collisions, and `PROGRAM-ID` identifiers.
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
        let _ = pol.apply_cli_flag("-Wall");
        let mut sink = DiagnosticSink::new(pol, 200);
        validate_compilation_group_definitions(&grp, Some("short"), &interner, &mut sink);
        validate_compilation_group_definitions(&grp, Some("ok_stem"), &interner, &mut sink);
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
        let _ = pol.apply_cli_flag("-Wall");
        let mut sink = DiagnosticSink::new(pol, 200);
        validate_compilation_group_definitions(&grp, None, &interner, &mut sink);
        assert!(sink.has_errors());
    }

    /// Exercises `validate_procedure_division_labels` duplicate sections/paragraphs and COBOL-2014 variable reuse.
    #[test]
    fn procedure_label_redefinitions_and_iso_reuse() {
        let mut pol = WarningPolicy::new();
        let _ = pol.apply_cli_flag("-Wall");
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
}
