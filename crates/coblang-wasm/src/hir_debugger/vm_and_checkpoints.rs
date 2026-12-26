//! Cohesive `vm_and_checkpoints` submodule for `hir_debugger`.

use super::watch_and_verbs::{
    compare_table_rows, decimal_to_i32, decimal_to_i64, extract_place_scale, map_hir_rounding,
    map_inspect_qual,
};
use super::{HirDebugSession, StagedInspectReplace, StagedInspectTally, StagedUnstringSlot};
use crate::ir_showcase::{FieldSlabEntry, SlabSectionKind, parse_hir_const_decimal};
use coblang_common::{DataItemId, ProcedureId};
use coblang_decimal::{
    FixedDecimal, HighOrderPolicy, OverpunchDialect, RoundingMode, SizeErrorStatus,
};
use coblang_hir::{
    DataCategory, HirAdvancing, HirBinOp, HirConstValue, HirDisplayDevice, HirDivideRemainderSpec,
    HirExpr, HirFigurative, HirInspectAction, HirInspectSpec, HirJsonGenerateStmt, HirM12Arg,
    HirM12Callee, HirMarkupNameOverride, HirPlace, HirSortTableSpec, HirStringDelim, HirStringSpec,
    HirUnstringMode, HirUnstringSpec,
};
use coblang_intrinsics::{
    IntrinsicId,
    math::{math_abs, math_factorial, math_mod, math_rem, math_sign, math_sqrt},
    stats::{stats_max, stats_mean, stats_min, stats_sum},
    strings::{
        MeasuredItem, TrimDirection as IntrTrimDir, str_byte_length, str_concatenate, str_length,
        str_lower_case, str_reverse, str_trim, str_upper_case,
    },
};
use coblang_pic::{
    InspectConvertSpec, InspectOperand, InspectReplaceClause, InspectTallyClause,
    InspectWindowSpec, MoveFieldDesc, MoveSource, StringDelimiter, StringFlowOutcome,
    StringSourcePiece, UnstringDelimSpec, UnstringIntoSlot, UnstringMatchMode,
    decode_numeric_field, execute_inspect_converting, execute_inspect_tallying_and_replacing,
    execute_move, execute_string, execute_unstring, format_field_for_display,
    store_decimal_to_field,
};
use coblang_xml_json::{
    CobolFieldName, DataNode, JsonGenerateOptions, NameMapping, NameOverride, ValueCategory,
    json_generate_into_buffer,
};
use core::ops::Range;

/// Mutable target buffer and slab metadata for `INSPECT ... TALLYING ... REPLACING ...`.
pub(super) struct InspectTallyReplaceTarget<'a> {
    /// Target field's [`SlabSectionKind`].
    pub(super) slab: SlabSectionKind,
    /// Target field's byte range inside `slab`.
    pub(super) range: Range<usize>,
    /// Target field [`MoveFieldDesc`].
    pub(super) target_desc: &'a MoveFieldDesc,
    /// Scratch copy of the target bytes.
    pub(super) target_buf: &'a mut [u8],
}

impl HirDebugSession {
    /// Evaluates `DIVIDE dividend BY divisor GIVING quotient REMAINDER remainder`.
    ///
    /// # Arguments
    ///
    /// * `spec` - Divide-remainder specification.
    /// * `check_overflow` - Whether size-error handlers are attached.
    pub(super) fn exec_divide_rem(
        &mut self,
        spec: &HirDivideRemainderSpec,
        check_overflow: bool,
    ) -> bool {
        let (num, e1) = self.eval_decimal_expr(&spec.dividend);
        let (den, e2) = self.eval_decimal_expr(&spec.divisor);
        if e1 || e2 || den.is_zero() {
            return true;
        }
        let (q_place, q_rnd) = &spec.quotient;
        let q_scale = extract_place_scale(q_place);
        let (q_val, q_st) = num
            .checked_div(&den, q_scale, map_hir_rounding(*q_rnd))
            .unwrap_or((FixedDecimal::ZERO, SizeErrorStatus::Overflowed));
        if q_st.is_error() {
            return true;
        }
        let (prod, _) = q_val.checked_mul_infallible(&den);
        let (rem_val, _) = num.checked_sub_infallible(&prod);

        let high_policy = if check_overflow {
            HighOrderPolicy::FlagOverflow
        } else {
            HighOrderPolicy::ModuloTruncate
        };
        let q_err =
            self.store_single_numeric(q_place, &q_val, map_hir_rounding(*q_rnd), high_policy);
        if q_err {
            return true;
        }
        self.store_single_numeric(
            &spec.remainder,
            &rem_val,
            RoundingMode::Truncation,
            high_policy,
        )
    }

    /// Stores `val` into `place`, restoring previous bytes if `high_policy == FlagOverflow` trips.
    ///
    /// # Arguments
    ///
    /// * `place` - Target [`HirPlace`].
    /// * `val` - Computed [`FixedDecimal`].
    /// * `mode` - [`RoundingMode`].
    /// * `high_policy` - [`HighOrderPolicy`].
    pub(super) fn store_single_numeric(
        &mut self,
        place: &HirPlace,
        val: &FixedDecimal,
        mode: RoundingMode,
        high_policy: HighOrderPolicy,
    ) -> bool {
        let (slab, range, field_desc) = self.resolve_place(place);
        let prev = self
            .slab_bytes(slab)
            .get(range.clone())
            .unwrap_or(&[])
            .to_vec();
        let st = self
            .with_slab_range_mut(slab, range.clone(), |dst| {
                store_decimal_to_field(val, dst, &field_desc, mode, high_policy).ok()
            })
            .flatten()
            .unwrap_or(SizeErrorStatus::Overflowed);
        if st.is_error() {
            if high_policy == HighOrderPolicy::FlagOverflow {
                let _restored: Option<()> =
                    self.with_slab_range_mut(slab, range, |dst| dst.copy_from_slice(&prev));
            }
            return true;
        }
        self.sync_return_code_if_special(place.item);
        false
    }

    /// Updates `self.state.return_code` when `item_id` is the `RETURN-CODE` special register.
    ///
    /// # Arguments
    ///
    /// * `item_id` - Modified [`DataItemId`].
    pub(super) fn sync_return_code_if_special(&mut self, item_id: DataItemId) {
        if let Some(entry) = self
            .slabs
            .field(item_id)
            .filter(|e| e.is_special_register && e.name == "RETURN-CODE")
        {
            let bytes = self
                .slab_bytes(entry.slab)
                .get(entry.slab_offset..entry.slab_offset + entry.single_byte_size)
                .unwrap_or(&[]);
            self.state.return_code = decimal_to_i32(
                &decode_numeric_field(bytes, &entry.desc).unwrap_or(FixedDecimal::ZERO),
            );
        }
    }

    /// Executes `DISPLAY`, appending formatted UTF-8 text to `stdout` or `stderr`.
    ///
    /// # Arguments
    ///
    /// * `operands` - Ordered `DISPLAY` expressions.
    /// * `device` - Output device (`Stdout`, `Stderr`, etc.).
    /// * `advancing` - Line advancing behavior (`AdvanceLine` vs `NoAdvancing`).
    pub(super) fn exec_display(
        &mut self,
        operands: &[HirExpr],
        device: HirDisplayDevice,
        advancing: HirAdvancing,
    ) {
        let mut line_buf = String::new();
        for op in operands {
            let bytes = self.eval_display_bytes(op);
            line_buf.push_str(&String::from_utf8_lossy(&bytes));
        }
        if advancing == HirAdvancing::AdvanceLine {
            line_buf.push('\n');
        }
        if device == HirDisplayDevice::Stderr {
            self.state.stderr.push_str(&line_buf);
        } else {
            self.state.stdout.push_str(&line_buf);
        }
    }

    /// Executes `INITIALIZE` over `targets` (resetting elementary items to spaces/zeros).
    ///
    /// # Arguments
    ///
    /// * `targets` - Target places to reset.
    pub(super) fn exec_initialize(&mut self, targets: &[HirPlace]) {
        for place in targets {
            let entries: Vec<FieldSlabEntry> =
                self.slabs.field(place.item).cloned().into_iter().collect();
            for entry in &entries {
                self.reset_item_recursive(entry);
            }
        }
    }

    /// Recursively resets `entry` (or its elementary children when a group) to category defaults.
    ///
    /// # Arguments
    ///
    /// * `entry` - [`FieldSlabEntry`] to reset.
    pub(super) fn reset_item_recursive(&mut self, entry: &FieldSlabEntry) {
        if entry.children.is_empty() {
            let fig = match entry.desc.category() {
                DataCategory::Numeric | DataCategory::NumericEdited => HirFigurative::Zero,
                _ => HirFigurative::Space,
            };
            let end = entry.slab_offset.saturating_add(entry.single_byte_size);
            let _reset: Option<_> =
                self.with_slab_range_mut(entry.slab, entry.slab_offset..end, |dst| {
                    execute_move(MoveSource::Figurative(fig), dst, &entry.desc)
                });
        } else {
            let children: Vec<FieldSlabEntry> = entry
                .children
                .iter()
                .filter_map(|&cid| self.slabs.field(cid).cloned())
                .collect();
            for child_entry in &children {
                self.reset_item_recursive(child_entry);
            }
        }
    }

    /// Executes `STRING ... INTO ...`, returning `true` if `ON OVERFLOW` triggered.
    ///
    /// # Arguments
    ///
    /// * `spec` - Lowered [`HirStringSpec`].
    pub(super) fn exec_string_verb(&mut self, spec: &HirStringSpec) -> bool {
        let mut ptr_val = spec.pointer.as_ref().map_or(1_i64, |p| {
            let (d, _) = self.eval_decimal_expr(&HirExpr::Place(p.clone()));
            decimal_to_i64(&d)
        });
        let raw_pieces: Vec<(Vec<u8>, Option<Vec<u8>>)> = spec
            .pieces
            .iter()
            .map(|(src_e, delim)| {
                let b = self.eval_raw_or_display_bytes(src_e);
                let d = match delim {
                    HirStringDelim::Size => None,
                    HirStringDelim::Pattern(pe) => Some(self.eval_raw_or_display_bytes(pe)),
                };
                (b, d)
            })
            .collect();
        let piece_refs: Vec<StringSourcePiece<'_>> = raw_pieces
            .iter()
            .map(|(b, d)| StringSourcePiece {
                bytes: b.as_slice(),
                delimiter: d
                    .as_deref()
                    .map_or(StringDelimiter::Size, StringDelimiter::Pattern),
            })
            .collect();

        let (slab, range, _) = self.resolve_place(&spec.into);
        let outcome = self
            .with_slab_range_mut(slab, range, |dst| {
                execute_string(&piece_refs, dst, &mut ptr_val)
            })
            .unwrap_or(StringFlowOutcome::Completed);

        if let Some(ptr_place) = &spec.pointer {
            let _ignored = self.store_single_numeric(
                ptr_place,
                &FixedDecimal::from_i64(ptr_val),
                RoundingMode::Truncation,
                HighOrderPolicy::ModuloTruncate,
            );
        }
        outcome == StringFlowOutcome::Overflowed
    }

    /// Executes `UNSTRING ... INTO ...`, returning `true` if `ON OVERFLOW` triggered.
    ///
    /// # Arguments
    ///
    /// * `spec` - Lowered [`HirUnstringSpec`].
    pub(super) fn exec_unstring_verb(&mut self, spec: &HirUnstringSpec) -> bool {
        let src_bytes = self.eval_raw_or_display_bytes(&HirExpr::Place(spec.source.clone()));
        let mut ptr_val = spec.pointer.as_ref().map_or(1_i64, |p| {
            let (d, _) = self.eval_decimal_expr(&HirExpr::Place(p.clone()));
            decimal_to_i64(&d)
        });
        let mut tally_val = spec.tallying.as_ref().map_or(0_i64, |t| {
            let (d, _) = self.eval_decimal_expr(&HirExpr::Place(t.clone()));
            decimal_to_i64(&d)
        });
        let raw_delims: Vec<(UnstringMatchMode, Vec<u8>)> = spec
            .delimiters
            .iter()
            .map(|(m, e)| {
                let mode = match m {
                    HirUnstringMode::Single => UnstringMatchMode::Single,
                    HirUnstringMode::AllRepeated => UnstringMatchMode::AllRepeated,
                };
                (mode, self.eval_raw_or_display_bytes(e))
            })
            .collect();
        let delim_refs: Vec<UnstringDelimSpec<'_>> = raw_delims
            .iter()
            .map(|(mode, pat)| UnstringDelimSpec {
                mode: *mode,
                pattern: pat.as_slice(),
            })
            .collect();

        let mut target_bufs: Vec<StagedUnstringSlot> = Vec::with_capacity(spec.targets.len());
        for t in &spec.targets {
            let (slab, range, into_desc) = self.resolve_place(&t.into);
            let into_buf = self.slab_bytes(slab).get(range).unwrap_or(&[]).to_vec();
            let delim_pair = t.delimiter_in.as_ref().map(|dp| {
                let (ds, dr, dd) = self.resolve_place(dp);
                (self.slab_bytes(ds).get(dr).unwrap_or(&[]).to_vec(), dd)
            });
            target_bufs.push(StagedUnstringSlot {
                into_buf,
                into_desc,
                delim_pair,
                count: 0,
            });
        }

        let outcome = {
            let mut slots: Vec<UnstringIntoSlot<'_>> = target_bufs
                .iter_mut()
                .map(|staged| UnstringIntoSlot {
                    into_buf: staged.into_buf.as_mut_slice(),
                    into_desc: &staged.into_desc,
                    delim_in: staged
                        .delim_pair
                        .as_mut()
                        .map(|(db, dd)| (db.as_mut_slice(), &*dd)),
                    count_out: Some(&mut staged.count),
                })
                .collect();
            execute_unstring(
                &src_bytes,
                &delim_refs,
                &mut slots,
                &mut ptr_val,
                &mut tally_val,
            )
            .unwrap_or(StringFlowOutcome::Overflowed)
        };

        for (t, staged) in spec.targets.iter().zip(target_bufs) {
            let (slab, range, _) = self.resolve_place(&t.into);
            let _copied: Option<()> =
                self.with_slab_range_mut(slab, range, |dst| dst.copy_from_slice(&staged.into_buf));
            if let (Some(dp), Some((dbuf, _))) = (&t.delimiter_in, staged.delim_pair) {
                let (dslab, drange, _) = self.resolve_place(dp);
                let _dcopied: Option<()> =
                    self.with_slab_range_mut(dslab, drange, |dst| dst.copy_from_slice(&dbuf));
            }
            if let Some(cp) = &t.count_in {
                let _ignored = self.store_single_numeric(
                    cp,
                    &FixedDecimal::from_i64(staged.count),
                    RoundingMode::Truncation,
                    HighOrderPolicy::ModuloTruncate,
                );
            }
        }
        if let Some(pp) = &spec.pointer {
            let _ignored = self.store_single_numeric(
                pp,
                &FixedDecimal::from_i64(ptr_val),
                RoundingMode::Truncation,
                HighOrderPolicy::ModuloTruncate,
            );
        }
        if let Some(tp) = &spec.tallying {
            let _ignored = self.store_single_numeric(
                tp,
                &FixedDecimal::from_i64(tally_val),
                RoundingMode::Truncation,
                HighOrderPolicy::ModuloTruncate,
            );
        }
        outcome == StringFlowOutcome::Overflowed
    }

    /// Executes `INSPECT` (`TALLYING`, `REPLACING`, or `CONVERTING`).
    ///
    /// # Arguments
    ///
    /// * `spec` - Lowered [`HirInspectSpec`].
    pub(super) fn exec_inspect_verb(&mut self, spec: &HirInspectSpec) {
        let (slab, range, target_desc) = self.resolve_place(&spec.target);
        let mut target_buf = self
            .slab_bytes(slab)
            .get(range.clone())
            .unwrap_or(&[])
            .to_vec();

        match &spec.action {
            HirInspectAction::Converting(conv) => {
                let from_b = self.eval_raw_or_display_bytes(&conv.from);
                let to_b = self.eval_raw_or_display_bytes(&conv.to);
                let aft_b = conv
                    .window
                    .after
                    .as_ref()
                    .map(|e| self.eval_raw_or_display_bytes(e));
                let bef_b = conv
                    .window
                    .before
                    .as_ref()
                    .map(|e| self.eval_raw_or_display_bytes(e));
                let cspec = InspectConvertSpec {
                    from: InspectOperand::Bytes(&from_b),
                    to: InspectOperand::Bytes(&to_b),
                    window: InspectWindowSpec {
                        after: aft_b.as_deref().map(InspectOperand::Bytes),
                        before: bef_b.as_deref().map(InspectOperand::Bytes),
                    },
                };
                execute_inspect_converting(&mut target_buf, Some(&target_desc), cspec);
                let _copied: Option<()> =
                    self.with_slab_range_mut(slab, range, |dst| dst.copy_from_slice(&target_buf));
            }
            HirInspectAction::TallyAndReplace {
                counters,
                tallies,
                replaces,
            } => {
                self.exec_inspect_tally_and_replace(
                    InspectTallyReplaceTarget {
                        slab,
                        range,
                        target_desc: &target_desc,
                        target_buf: &mut target_buf,
                    },
                    counters,
                    tallies,
                    replaces,
                );
            }
        }
    }

    /// Executes `INSPECT ... TALLYING ... REPLACING ...` against `target.target_buf` and commits deltas.
    ///
    /// # Arguments
    ///
    /// * `target` - Target slab metadata and scratch buffer.
    /// * `counters` - `TALLYING` counter places.
    /// * `tallies` - HIR `TALLYING` clauses.
    /// * `replaces` - HIR `REPLACING` clauses.
    pub(super) fn exec_inspect_tally_and_replace(
        &mut self,
        target: InspectTallyReplaceTarget<'_>,
        counters: &[HirPlace],
        tallies: &[coblang_hir::HirInspectTallyClause],
        replaces: &[coblang_hir::HirInspectReplaceClause],
    ) {
        let t_pats: Vec<StagedInspectTally> = tallies
            .iter()
            .map(|tc| StagedInspectTally {
                counter_slot: tc.counter_idx,
                kind: map_inspect_qual(tc.qualifier),
                pattern: tc
                    .pattern
                    .as_ref()
                    .map_or_default(|e| self.eval_raw_or_display_bytes(e)),
                after: tc
                    .window
                    .after
                    .as_ref()
                    .map(|e| self.eval_raw_or_display_bytes(e)),
                before: tc
                    .window
                    .before
                    .as_ref()
                    .map(|e| self.eval_raw_or_display_bytes(e)),
            })
            .collect();
        let r_pats: Vec<StagedInspectReplace> = replaces
            .iter()
            .map(|rc| StagedInspectReplace {
                kind: map_inspect_qual(rc.qualifier),
                pattern: rc
                    .pattern
                    .as_ref()
                    .map_or_default(|e| self.eval_raw_or_display_bytes(e)),
                by: self.eval_raw_or_display_bytes(&rc.by),
                after: rc
                    .window
                    .after
                    .as_ref()
                    .map(|e| self.eval_raw_or_display_bytes(e)),
                before: rc
                    .window
                    .before
                    .as_ref()
                    .map(|e| self.eval_raw_or_display_bytes(e)),
            })
            .collect();
        let t_clauses: Vec<InspectTallyClause<'_>> = t_pats
            .iter()
            .map(|st| InspectTallyClause {
                counter_slot: st.counter_slot,
                kind: st.kind,
                pattern: InspectOperand::Bytes(&st.pattern),
                window: InspectWindowSpec {
                    after: st.after.as_deref().map(InspectOperand::Bytes),
                    before: st.before.as_deref().map(InspectOperand::Bytes),
                },
            })
            .collect();
        let r_clauses: Vec<InspectReplaceClause<'_>> = r_pats
            .iter()
            .map(|sr| InspectReplaceClause {
                kind: sr.kind,
                pattern: InspectOperand::Bytes(&sr.pattern),
                by: InspectOperand::Bytes(&sr.by),
                window: InspectWindowSpec {
                    after: sr.after.as_deref().map(InspectOperand::Bytes),
                    before: sr.before.as_deref().map(InspectOperand::Bytes),
                },
            })
            .collect();

        let mut deltas = vec![0_i64; counters.len()];
        execute_inspect_tallying_and_replacing(
            target.target_buf,
            Some(target.target_desc),
            &t_clauses,
            &mut deltas,
            &r_clauses,
        );
        let _copied: Option<()> = self.with_slab_range_mut(target.slab, target.range, |dst| {
            dst.copy_from_slice(target.target_buf);
        });
        for (c_place, delta) in counters.iter().zip(deltas) {
            if delta != 0 {
                let (cur, _) = self.eval_decimal_expr(&HirExpr::Place(c_place.clone()));
                let (sum, _) = cur.checked_add_infallible(&FixedDecimal::from_i64(delta));
                let _ignored = self.store_single_numeric(
                    c_place,
                    &sum,
                    RoundingMode::Truncation,
                    HighOrderPolicy::ModuloTruncate,
                );
            }
        }
    }

    /// Executes `JSON GENERATE dst FROM src`, returning `true` on overflow or exception.
    ///
    /// # Arguments
    ///
    /// * `spec` - Lowered [`HirJsonGenerateStmt`].
    pub(super) fn exec_json_generate(&mut self, spec: &HirJsonGenerateStmt) -> bool {
        let root_opt = self
            .slabs
            .field(spec.source.item)
            .and_then(|src_entry| self.build_json_data_node(src_entry));
        let Some(root_node) = root_opt else {
            return true;
        };
        let mut opts = JsonGenerateOptions::new();
        for (item_id, ovr) in &spec.name_overrides {
            let mapping_opt = self
                .slabs
                .field(*item_id)
                .and_then(|f| CobolFieldName::try_new(&f.name).ok())
                .and_then(|fname| {
                    let ov_spec = match ovr {
                        HirMarkupNameOverride::Omitted => Some(NameOverride::Omitted),
                        HirMarkupNameOverride::Rename(alias) => {
                            NameOverride::try_rename(alias).ok()
                        }
                    }?;
                    Some(NameMapping::new(fname, ov_spec))
                });
            if let Some(mapping) = mapping_opt {
                opts = opts.with_name_mapping(mapping);
            }
        }

        let (dst_slab, dst_range, _) = self.resolve_place(&spec.destination);
        let outcome = self
            .with_slab_range_mut(dst_slab, dst_range, |buf| {
                json_generate_into_buffer(&root_node, &opts, buf).ok()
            })
            .flatten();
        outcome.is_none_or(|res| {
            if let Some(cnt_place) = &spec.count_in {
                let cnt_i64 = i64::try_from(res.count.get()).unwrap_or(0);
                let _ignored = self.store_single_numeric(
                    cnt_place,
                    &FixedDecimal::from_i64(cnt_i64),
                    RoundingMode::Truncation,
                    HighOrderPolicy::ModuloTruncate,
                );
            }
            res.json_code.raw() != 0
        })
    }

    /// Recursively constructs a [`DataNode`] hierarchy for `JSON GENERATE` from live slab bytes.
    ///
    /// # Arguments
    ///
    /// * `entry` - Root or child [`FieldSlabEntry`].
    pub(super) fn build_json_data_node(&self, entry: &FieldSlabEntry) -> Option<DataNode> {
        CobolFieldName::try_new(&entry.name).ok().map(|fname| {
            if entry.children.is_empty() {
                let raw = self
                    .slab_bytes(entry.slab)
                    .get(entry.slab_offset..entry.slab_offset + entry.single_byte_size)
                    .unwrap_or(&[]);
                let (cat, val_str) = match entry.desc.category() {
                    DataCategory::Numeric | DataCategory::NumericEdited => {
                        let v = decode_numeric_field(raw, &entry.desc)
                            .unwrap_or(FixedDecimal::ZERO)
                            .to_string();
                        (ValueCategory::Numeric, v)
                    }
                    DataCategory::National | DataCategory::NationalEdited => {
                        let disp = format_field_for_display(raw, &entry.desc).unwrap_or_default();
                        (
                            ValueCategory::National,
                            String::from_utf8_lossy(&disp).into_owned(),
                        )
                    }
                    _ => {
                        let disp = format_field_for_display(raw, &entry.desc);
                        (
                            ValueCategory::Alphanumeric,
                            String::from_utf8_lossy(disp.as_deref().unwrap_or(raw)).into_owned(),
                        )
                    }
                };
                DataNode::elementary(fname, cat, val_str)
            } else {
                let kids: Vec<DataNode> = entry
                    .children
                    .iter()
                    .filter_map(|&cid| self.slabs.field(cid))
                    .filter(|centry| centry.name != "FILLER")
                    .filter_map(|centry| self.build_json_data_node(centry))
                    .collect();
                DataNode::group(fname, kids)
            }
        })
    }

    /// Executes `GO TO` (unconditional, `ALTER`-overridden, or `DEPENDING ON`).
    ///
    /// # Arguments
    ///
    /// * `targets` - Target `ProcedureId` vector.
    /// * `depending_on` - Optional 1-based selector expression.
    pub(super) fn exec_goto(&mut self, targets: &[ProcedureId], depending_on: Option<&HirExpr>) {
        let chosen = depending_on.map_or_else(
            || {
                self.state
                    .current_proc_id
                    .and_then(|cur| self.state.alter_overrides.get(&cur).copied())
                    .or_else(|| targets.first().copied())
            },
            |sel_expr| {
                let (d, _) = self.eval_decimal_expr(sel_expr);
                let idx_1 = decimal_to_i64(&d);
                (idx_1 >= 1)
                    .then(|| usize::try_from(idx_1 - 1).ok())
                    .flatten()
                    .and_then(|i| targets.get(i).copied())
            },
        );

        if let Some(&(entry_pc, _, _)) = chosen.and_then(|pid| self.proc_directory.get(&pid)) {
            self.state.pc = entry_pc;
        } else {
            self.state.pc += 1;
        }
    }

    /// Executes in-memory table `SORT` over `spec` (enabling subsequent `SEARCH ALL` binary search!).
    ///
    /// # Arguments
    ///
    /// * `spec` - Lowered [`HirSortTableSpec`].
    pub(super) fn exec_sort_table(&mut self, spec: &HirSortTableSpec) {
        let (slab, base_range, _) = self.resolve_place(&spec.table);
        let count = spec
            .count_odo
            .and_then(|odo_id| self.slabs.field(odo_id))
            .and_then(|f| {
                let raw = self
                    .slab_bytes(f.slab)
                    .get(f.slab_offset..f.slab_offset + f.single_byte_size)
                    .unwrap_or(&[]);
                decode_numeric_field(raw, &f.desc).ok()
            })
            .map_or(spec.max_count as usize, |d| {
                usize::try_from(decimal_to_i64(&d).max(0))
                    .unwrap_or(0)
                    .min(spec.max_count as usize)
            });
        let stride = (spec.stride as usize).max(1);
        let total_span = count.saturating_mul(stride);
        let start = base_range.start;
        let clamped_end = start
            .saturating_add(total_span)
            .min(self.slab_bytes(slab).len());
        let raw_table = self.slab_bytes(slab).get(start..clamped_end).unwrap_or(&[]);
        let mut elements: Vec<Vec<u8>> =
            raw_table.chunks_exact(stride).map(<[u8]>::to_vec).collect();
        let formatting = self
            .slabs
            .fields
            .first()
            .map_or(OverpunchDialect::AsciiGnu, |f| f.desc.overpunch);

        elements.sort_by(|a, b| compare_table_rows(a, b, &spec.keys, formatting));
        let _sorted: Option<()> = self.with_slab_range_mut(slab, start..clamped_end, |dst_table| {
            for (slot, row) in dst_table.chunks_exact_mut(stride).zip(elements.iter()) {
                slot.copy_from_slice(row);
            }
        });
    }

    /// Evaluates `expr` as an exact `(FixedDecimal, had_size_or_div_zero_error)` pair.
    ///
    /// # Arguments
    ///
    /// * `expr` - Arithmetic or scalar [`HirExpr`].
    pub(super) fn eval_decimal_expr(&self, expr: &HirExpr) -> (FixedDecimal, bool) {
        match expr {
            HirExpr::Place(pl) => {
                let (slab, range, field_desc) = self.resolve_place(pl);
                let bytes = self.slab_bytes(slab).get(range).unwrap_or(&[]);
                (
                    decode_numeric_field(bytes, &field_desc).unwrap_or(FixedDecimal::ZERO),
                    false,
                )
            }
            HirExpr::LengthOf(pl) => {
                let (_, r, _) = self.resolve_place(pl);
                let len = i64::try_from(r.len()).unwrap_or(0);
                (FixedDecimal::from_i64(len), false)
            }
            HirExpr::AddressOf(pl) => {
                let (_, r, _) = self.resolve_place(pl);
                let addr = 0x1000_0000_i64.saturating_add(i64::try_from(r.start).unwrap_or(0));
                (FixedDecimal::from_i64(addr), false)
            }
            HirExpr::Const { value, .. } => match value {
                HirConstValue::Decimal { text, scale, sign } => (
                    parse_hir_const_decimal(*text, *scale, *sign, &self.interner),
                    false,
                ),
                HirConstValue::Float(sym) => {
                    let raw = self.interner.resolve_original(*sym).unwrap_or("0");
                    (
                        FixedDecimal::parse_str(raw).unwrap_or(FixedDecimal::ZERO),
                        false,
                    )
                }
                HirConstValue::Bytes(b) | HirConstValue::Utf8Bytes(b) => {
                    let s = String::from_utf8_lossy(b);
                    (
                        FixedDecimal::parse_str(&s).unwrap_or(FixedDecimal::ZERO),
                        false,
                    )
                }
                HirConstValue::Figurative(_) | HirConstValue::NationalBytes(_) => {
                    (FixedDecimal::ZERO, false)
                }
            },
            HirExpr::Neg(inner) => {
                let (v, err) = self.eval_decimal_expr(inner);
                (v.negated(), err)
            }
            HirExpr::Binary { op, lhs, rhs, .. } => self.eval_binary_decimal(*op, lhs, rhs),
            HirExpr::CallFunction { args, .. } => args
                .first()
                .map_or((FixedDecimal::ZERO, false), |a| self.eval_decimal_expr(a)),
            HirExpr::M12Call(call) => (self.eval_m12_numeric(call), false),
            HirExpr::M20(_) => (FixedDecimal::ZERO, false),
        }
    }

    /// Evaluates a binary arithmetic/bitwise [`HirBinOp`].
    ///
    /// # Arguments
    ///
    /// * `op` - Binary operator.
    /// * `lhs` - Left operand expression.
    /// * `rhs` - Right operand expression.
    pub(super) fn eval_binary_decimal(
        &self,
        op: HirBinOp,
        lhs: &HirExpr,
        rhs: &HirExpr,
    ) -> (FixedDecimal, bool) {
        let (l_val, l_err) = self.eval_decimal_expr(lhs);
        let (r_val, r_err) = self.eval_decimal_expr(rhs);
        if l_err || r_err {
            return (FixedDecimal::ZERO, true);
        }
        match op {
            HirBinOp::Add => {
                let (res, st) = l_val.checked_add_infallible(&r_val);
                (res, st.is_error())
            }
            HirBinOp::Sub => {
                let (res, st) = l_val.checked_sub_infallible(&r_val);
                (res, st.is_error())
            }
            HirBinOp::Mul => {
                let (res, st) = l_val.checked_mul_infallible(&r_val);
                (res, st.is_error())
            }
            HirBinOp::Div => {
                if r_val.is_zero() {
                    return (FixedDecimal::ZERO, true);
                }
                l_val
                    .checked_div(&r_val, 18, RoundingMode::NearestAwayFromZero)
                    .map_or((FixedDecimal::ZERO, true), |(q, st)| (q, st.is_error()))
            }
            HirBinOp::Pow => {
                let exp_i = decimal_to_i64(&r_val);
                if exp_i < 0 {
                    return (FixedDecimal::ZERO, false);
                }
                let mut acc = FixedDecimal::from_i64(1);
                for _ in 0..exp_i.min(64) {
                    let (p, st) = acc.checked_mul_infallible(&l_val);
                    if st.is_error() {
                        return (FixedDecimal::ZERO, true);
                    }
                    acc = p;
                }
                (acc, false)
            }
            HirBinOp::BitAnd | HirBinOp::BitOr | HirBinOp::BitXor => {
                let li = decimal_to_i64(&l_val);
                let ri = decimal_to_i64(&r_val);
                let out = match op {
                    HirBinOp::BitAnd => li & ri,
                    HirBinOp::BitOr => li | ri,
                    _ => li ^ ri,
                };
                (FixedDecimal::from_i64(out), false)
            }
            HirBinOp::BitShiftLeft
            | HirBinOp::BitShiftRight
            | HirBinOp::BitRotateLeft
            | HirBinOp::BitRotateRight => {
                let li = u64::from_ne_bytes(decimal_to_i64(&l_val).to_ne_bytes());
                let sh = u32::try_from(decimal_to_i64(&r_val).clamp(0, 63)).unwrap_or(0);
                let out_u = match op {
                    HirBinOp::BitShiftLeft => li << sh,
                    HirBinOp::BitShiftRight => li >> sh,
                    HirBinOp::BitRotateLeft => li.rotate_left(sh),
                    _ => li.rotate_right(sh),
                };
                (
                    FixedDecimal::from_i64(i64::from_ne_bytes(out_u.to_ne_bytes())),
                    false,
                )
            }
            HirBinOp::Concat => (FixedDecimal::ZERO, false),
        }
    }

    /// Evaluates `expr` into formatted human-readable `DISPLAY` bytes.
    ///
    /// # Arguments
    ///
    /// * `expr` - Source [`HirExpr`].
    pub(super) fn eval_display_bytes(&self, expr: &HirExpr) -> Vec<u8> {
        match expr {
            HirExpr::Place(pl) => {
                let (slab, range, field_desc) = self.resolve_place(pl);
                let raw = self.slab_bytes(slab).get(range).unwrap_or(&[]);
                let disp = format_field_for_display(raw, &field_desc);
                disp.as_deref().unwrap_or(raw).to_vec()
            }
            HirExpr::Const { value, .. } => self.const_to_display_bytes(value),
            HirExpr::Binary {
                op: HirBinOp::Concat,
                lhs,
                rhs,
                ..
            } => {
                let a = self.eval_display_bytes(lhs);
                let b = self.eval_display_bytes(rhs);
                str_concatenate(&[a.as_slice(), b.as_slice()])
            }
            HirExpr::CallFunction { args, .. } => {
                args.first().map_or_default(|a| self.eval_display_bytes(a))
            }
            HirExpr::M12Call(call) => self.eval_m12_bytes(call),
            _ => {
                let (val, _) = self.eval_decimal_expr(expr);
                val.to_string().into_bytes()
            }
        }
    }

    /// Evaluates `expr` into raw un-edited storage bytes (for `STRING`, `UNSTRING`, `INSPECT`).
    ///
    /// # Arguments
    ///
    /// * `expr` - Source [`HirExpr`].
    pub(super) fn eval_raw_or_display_bytes(&self, expr: &HirExpr) -> Vec<u8> {
        if let HirExpr::Place(pl) = expr {
            let (slab, range, _) = self.resolve_place(pl);
            return self.slab_bytes(slab).get(range).unwrap_or(&[]).to_vec();
        }
        self.eval_display_bytes(expr)
    }

    /// Formats a [`HirConstValue`] into display output bytes.
    ///
    /// # Arguments
    ///
    /// * `val` - Constant literal value.
    pub(super) fn const_to_display_bytes(&self, val: &HirConstValue) -> Vec<u8> {
        match val {
            HirConstValue::Bytes(b)
            | HirConstValue::Utf8Bytes(b)
            | HirConstValue::NationalBytes(b) => b.clone(),
            HirConstValue::Decimal { text, scale, sign } => {
                parse_hir_const_decimal(*text, *scale, *sign, &self.interner)
                    .to_string()
                    .into_bytes()
            }
            HirConstValue::Float(sym) => self
                .interner
                .resolve_original(*sym)
                .unwrap_or("0")
                .as_bytes()
                .to_vec(),
            HirConstValue::Figurative(fig) => match fig {
                HirFigurative::Zero => vec![b'0'],
                HirFigurative::Space => vec![b' '],
                HirFigurative::Quote => vec![b'"'],
                HirFigurative::HighValue => vec![0xFF],
                HirFigurative::LowValue | HirFigurative::Null => vec![0x00],
                HirFigurative::All(pat) => pat.clone(),
            },
        }
    }

    /// Evaluates a typechecked [`coblang_hir::HirM12FunctionCall`] returning a [`FixedDecimal`].
    ///
    /// # Arguments
    ///
    /// * `call` - Lowered M12 intrinsic call.
    pub(super) fn eval_m12_numeric(&self, call: &coblang_hir::HirM12FunctionCall) -> FixedDecimal {
        let exprs = self.extract_m12_scalar_decimals(&call.args);
        let first = exprs.first().copied().unwrap_or(FixedDecimal::ZERO);
        let second = exprs.get(1).copied().unwrap_or(FixedDecimal::from_i64(1));
        if let HirM12Callee::Intrinsic { abi_code } = call.callee {
            match abi_code {
                x if x == IntrinsicId::Abs as u16 => math_abs(&first),
                x if x == IntrinsicId::Sign as u16 => math_sign(&first),
                x if x == IntrinsicId::Sqrt as u16 => {
                    math_sqrt(&first).unwrap_or(FixedDecimal::ZERO)
                }
                x if x == IntrinsicId::Factorial as u16 => {
                    math_factorial(&first).unwrap_or(FixedDecimal::ZERO)
                }
                x if x == IntrinsicId::Mod as u16 => {
                    math_mod(&first, &second).unwrap_or(FixedDecimal::ZERO)
                }
                x if x == IntrinsicId::Rem as u16 => {
                    math_rem(&first, &second).unwrap_or(FixedDecimal::ZERO)
                }
                x if x == IntrinsicId::Max as u16 => stats_max(&exprs).unwrap_or(first),
                x if x == IntrinsicId::Min as u16 => stats_min(&exprs).unwrap_or(first),
                x if x == IntrinsicId::Sum as u16 => {
                    stats_sum(&exprs).unwrap_or(FixedDecimal::ZERO)
                }
                x if x == IntrinsicId::Mean as u16 => {
                    stats_mean(&exprs).unwrap_or(FixedDecimal::ZERO)
                }
                x if x == IntrinsicId::ByteLength as u16 => {
                    let b = self.first_m12_bytes(&call.args);
                    FixedDecimal::from_i64(i64::try_from(str_byte_length(&b)).unwrap_or(0))
                }
                x if x == IntrinsicId::Length as u16 => {
                    let b = self.first_m12_bytes(&call.args);
                    let n = str_length(MeasuredItem::Alphanumeric(&b));
                    FixedDecimal::from_i64(i64::try_from(n).unwrap_or(0))
                }
                _ => first,
            }
        } else {
            first
        }
    }

    /// Evaluates a typechecked [`coblang_hir::HirM12FunctionCall`] returning character bytes.
    ///
    /// # Arguments
    ///
    /// * `call` - Lowered M12 intrinsic call.
    pub(super) fn eval_m12_bytes(&self, call: &coblang_hir::HirM12FunctionCall) -> Vec<u8> {
        if let HirM12Callee::Intrinsic { abi_code } = call.callee {
            let b = self.first_m12_bytes(&call.args);
            match abi_code {
                x if x == IntrinsicId::Trim as u16 => return str_trim(&b, IntrTrimDir::Both, None),
                x if x == IntrinsicId::UpperCase as u16 => return str_upper_case(&b),
                x if x == IntrinsicId::LowerCase as u16 => return str_lower_case(&b),
                x if x == IntrinsicId::Reverse as u16 => return str_reverse(&b),
                x if x == IntrinsicId::Concatenate as u16 => {
                    let parts: Vec<Vec<u8>> = call
                        .args
                        .iter()
                        .filter_map(|a| self.eval_m12_arg_bytes(a))
                        .collect();
                    let refs: Vec<&[u8]> = parts.iter().map(Vec::as_slice).collect();
                    return str_concatenate(&refs);
                }
                _ => {}
            }
        }
        self.eval_m12_numeric(call).to_string().into_bytes()
    }

    /// Extracts evaluated [`FixedDecimal`] series (expanding `ALL` table slices!) from `args`.
    ///
    /// # Arguments
    ///
    /// * `args` - M12 argument list.
    pub(super) fn extract_m12_scalar_decimals(&self, args: &[HirM12Arg]) -> Vec<FixedDecimal> {
        let mut out = Vec::with_capacity(args.len());
        for arg in args {
            match arg {
                HirM12Arg::Expr(e) => out.push(self.eval_decimal_expr(e).0),
                HirM12Arg::RawStoragePlace(p) => {
                    out.push(self.eval_decimal_expr(&HirExpr::Place(p.clone())).0);
                }
                HirM12Arg::TableSlice(ts) => {
                    let (slab, base_r, field_desc) = self.resolve_place(&ts.base_place);
                    for (bound, stride) in ts.varying_dims.iter().take(1) {
                        let cnt = match bound {
                            coblang_hir::HirSliceBound::StaticCount(n) => *n as usize,
                            coblang_hir::HirSliceBound::DynamicOdo {
                                dep_place,
                                max_occurs,
                            } => {
                                let (d, _) =
                                    self.eval_decimal_expr(&HirExpr::Place(dep_place.clone()));
                                usize::try_from(decimal_to_i64(&d).max(0))
                                    .unwrap_or(0)
                                    .min(*max_occurs as usize)
                            }
                        };
                        let elem_len = base_r.len();
                        for idx in 0..cnt {
                            let off = base_r.start + idx * (*stride as usize);
                            let raw = self
                                .slab_bytes(slab)
                                .get(off..off + elem_len)
                                .unwrap_or(&[]);
                            out.push(
                                decode_numeric_field(raw, &field_desc)
                                    .unwrap_or(FixedDecimal::ZERO),
                            );
                        }
                    }
                }
                _ => {}
            }
        }
        out
    }
}
