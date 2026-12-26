//! Cohesive `scope_tree` submodule for `symbols`.

use super::resolution_and_units::{build_debug_item_subfields, qualifiers_match};
use super::{
    ProcedureEntry, ResolvedSymbol, ScopeSymbols, SectionProcedureLookup, SymbolCandidate,
    SymbolTable,
};
use coblang_common::{
    ByteLength, ByteOffset, DataItemId, DigitCount, ExpansionId, FileId, LevelNumber, ProcedureId,
    Result, ScaleFactor, ScopeId, SourceSpan, SymbolId,
};
use coblang_diag::{
    Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig, SymbolInterner, WarningGroup,
};
use coblang_hir::{
    BinaryEndianness, BlankZeroSpec, DynamicOdoPresence, HirConstValue, HirDataItem, HirFigurative,
    HirStorageSection, HirType, JustifiedSpec, NumericSignSpec, Signedness, TruncationPolicy,
};
use coblang_syntax::ast::GlobalVisibility;
use std::collections::BTreeSet;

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
    pub(super) fn should_report_undefined(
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
    pub(super) fn register_string_and_object_special_registers(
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
    pub(super) fn register_crt_status_special_register(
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
    pub(super) fn register_debug_item_group(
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
    pub(super) fn register_special_item(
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
    pub(super) fn register_special_item_sym(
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
    pub(super) fn lookup_symbol_status(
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
pub(super) fn emit_goto_section_diagnostics(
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
