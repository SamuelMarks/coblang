//! Cohesive `alphabet_and_switches` submodule for `special_names_hir`.

use super::special_names_clauses::{atom_keyword, resolve_spec_bytes, resolve_spec_single_byte};
use super::{DeviceIoDirection, SpecialNamesCheckEnv};
use crate::symbols::ResolvedSymbol;
use coblang_common::{DataItemId, Dialect, SourceSpan, SymbolId};
use coblang_diag::{
    Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig, SymbolInterner, WarningGroup,
};
use coblang_hir::HirDataItem;
use coblang_syntax::ast::{
    AlphabetDecl, AlphabetKind, ClassDecl, CurrencySignSpec, SpecialNamesAtom,
    SpecialNamesDataRole, SwitchDecl,
};
use std::collections::BTreeSet;

/// Validates `ALPHABET` reserved names, redefinitions, ordinal bounds (`1..=256`), and duplicate character assignments.
///
/// # Arguments
///
/// * `alphabets` - AST `ALPHABET` declarations.
/// * `dialect` - Active dialect configuration.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
pub(super) fn validate_alphabet_decls(
    alphabets: &[AlphabetDecl],
    dialect: &DialectConfig,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let mut seen_names = BTreeSet::new();
    for decl in alphabets {
        let canon = interner.resolve_canonical(decl.name).unwrap_or("");
        let orig = interner.resolve_original(decl.name).unwrap_or("alphabet");
        if matches!(
            canon,
            "EBCDIC"
                | "NATIVE"
                | "STANDARD-1"
                | "STANDARD-2"
                | "ASCII"
                | "UCS-4"
                | "UTF-8"
                | "UTF-16"
        ) {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(decl.span),
                format!("reserved alphabet-name `{orig}` is not permitted"),
            ));
        }
        if !seen_names.insert(decl.name) {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(decl.span),
                format!("redefinition of alphabet `{orig}`"),
            ));
        }
        if let Some(lit_sp) = decl.mismatched_literal_span {
            let msg = match decl.domain {
                coblang_syntax::ast::AlphabetDomain::Alphanumeric => {
                    "only literals of type alphanumeric allowed for alphanumeric alphabet"
                }
                coblang_syntax::ast::AlphabetDomain::National => {
                    "only literals of type national allowed for national alphabet"
                }
            };
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(lit_sp),
                String::from(msg),
            ));
        } else if decl.domain == coblang_syntax::ast::AlphabetDomain::Alphanumeric
            && let AlphabetKind::Custom(specs) = &decl.kind
        {
            validate_custom_alphabet_duplicates(specs, orig, decl.span, dialect, interner, sink);
        }
    }
}

/// Checks custom `ALPHABET` specs for ordinal bounds (`1..=256`) and duplicate character assignments.
///
/// # Arguments
///
/// * `specs` - Custom `ALPHABET` token list.
/// * `alpha_name` - Display name of the alphabet.
/// * `span` - Declaration span.
/// * `dialect` - Active dialect configuration.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
pub(super) fn validate_custom_alphabet_duplicates(
    specs: &[SpecialNamesAtom],
    alpha_name: &str,
    span: SourceSpan,
    dialect: &DialectConfig,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let mut seen = [false; 256];
    let mut has_dup = false;
    let mut idx = 0_usize;
    while let Some(atom) = specs.get(idx) {
        check_ordinal_atom_bounds(atom, span, interner, sink);
        let next_kw = specs.get(idx + 1).and_then(|a| atom_keyword(a, interner));
        if matches!(next_kw, Some("THRU" | "THROUGH"))
            && let Some(hi_atom) = specs.get(idx + 2)
        {
            check_ordinal_atom_bounds(hi_atom, span, interner, sink);
            let lo = resolve_spec_single_byte(atom, dialect, interner);
            let hi = resolve_spec_single_byte(hi_atom, dialect, interner);
            let (min_b, max_b) = if lo <= hi { (lo, hi) } else { (hi, lo) };
            for b in min_b..=max_b {
                if mark_seen_byte(&mut seen, b) {
                    has_dup = true;
                }
            }
            idx += 3;
            continue;
        }
        for b in resolve_spec_bytes(atom, dialect, interner) {
            if mark_seen_byte(&mut seen, b) {
                has_dup = true;
            }
        }
        idx += 1;
        while specs.get(idx).and_then(|a| atom_keyword(a, interner)) == Some("ALSO")
            && let Some(also_atom) = specs.get(idx + 1)
        {
            check_ordinal_atom_bounds(also_atom, span, interner, sink);
            for tb in resolve_spec_bytes(also_atom, dialect, interner) {
                if mark_seen_byte(&mut seen, tb) {
                    has_dup = true;
                }
            }
            idx += 2;
        }
    }
    if has_dup {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            format!("duplicate character values in alphabet `{alpha_name}`"),
        ));
    }
}

/// Emits an error if `atom` is an out-of-range ordinal (`< 1` or `> 256`).
///
/// # Arguments
///
/// * `atom` - Candidate [`SpecialNamesAtom`].
/// * `span` - Diagnostic span.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
pub(super) fn check_ordinal_atom_bounds(
    atom: &SpecialNamesAtom,
    span: SourceSpan,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    if let SpecialNamesAtom::OrdinalOneBased(sym) = atom {
        let orig = interner.resolve_original(*sym).unwrap_or("0");
        let valid = orig.parse::<i64>().is_ok_and(|n| (1..=256).contains(&n));
        if !valid {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(span),
                format!("invalid character number `{orig}`; must be between 1 and 256"),
            ));
        }
    }
}

/// Marks `byte_val` as seen in `seen`, returning `true` if it was already marked.
///
/// # Arguments
///
/// * `seen` - 256-entry seen table.
/// * `byte_val` - Byte to mark.
pub(super) fn mark_seen_byte(seen: &mut [bool; 256], byte_val: u8) -> bool {
    let mut dummy = false;
    let slot = seen.get_mut(usize::from(byte_val)).unwrap_or(&mut dummy);
    let already = *slot;
    *slot = true;
    already
}

/// Validates `CLASS` declarations for duplicate class names and duplicate character values (`syn_definition/0056`).
///
/// # Arguments
///
/// * `classes` - AST `CLASS` declarations.
/// * `dialect` - Active dialect configuration.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
pub(super) fn validate_class_decls(
    classes: &[ClassDecl],
    dialect: &DialectConfig,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let mut seen_names = BTreeSet::new();
    for cls in classes {
        let orig = interner.resolve_original(cls.name).unwrap_or("class");
        if !seen_names.insert(cls.name) {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(cls.span),
                format!("redefinition of class `{orig}`"),
            ));
        }
        let mut seen = [false; 256];
        let mut has_dup = false;
        for range in &cls.ranges {
            check_ordinal_atom_bounds(&range.low, cls.span, interner, sink);
            if let Some(hi_atom) = &range.high {
                check_ordinal_atom_bounds(hi_atom, cls.span, interner, sink);
                let lo = resolve_spec_single_byte(&range.low, dialect, interner);
                let hi = resolve_spec_single_byte(hi_atom, dialect, interner);
                let (min_b, max_b) = if lo <= hi { (lo, hi) } else { (hi, lo) };
                for b in min_b..=max_b {
                    if mark_seen_byte(&mut seen, b) {
                        has_dup = true;
                    }
                }
            } else {
                for b in resolve_spec_bytes(&range.low, dialect, interner) {
                    if mark_seen_byte(&mut seen, b) {
                        has_dup = true;
                    }
                }
            }
        }
        if has_dup {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Obsolete,
                Some(cls.span),
                format!("duplicate character values in class '{orig}'"),
            ));
        }
    }
}

/// Returns `true` if `ch` is prohibited as a single-character COBOL `PICTURE` currency symbol.
///
/// # Arguments
///
/// * `ch` - Candidate currency character.
#[must_use]
pub(super) const fn is_prohibited_currency_pic_char(ch: char) -> bool {
    matches!(
        ch,
        '0'..='9'
            | 'A'
            | 'B'
            | 'C'
            | 'D'
            | 'E'
            | 'N'
            | 'P'
            | 'R'
            | 'S'
            | 'V'
            | 'X'
            | 'Z'
            | '+'
            | '-'
            | ','
            | '.'
            | '*'
            | '/'
            | ';'
            | '('
            | ')'
            | '"'
            | '\''
            | '='
            | ' '
    )
}

/// Validates a `CURRENCY SIGN IS ... [WITH PICTURE SYMBOL ...]` clause (`syn_misc/0026`).
///
/// # Arguments
///
/// * `cur` - AST [`CurrencySignSpec`].
/// * `dialect` - Active [`DialectConfig`].
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
pub(super) fn validate_currency_sign_clause(
    cur: &CurrencySignSpec,
    dialect: &DialectConfig,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let sign_str = interner.resolve_original(cur.sign_literal).unwrap_or("");
    if let Some(pic_sym) = cur.picture_symbol {
        if dialect.base_dialect != Dialect::Cobol2023 {
            sink.emit(Diagnostic::warning(
                DiagnosticCode::W0006GeneralWarning,
                WarningGroup::Unfinished,
                Some(cur.span),
                String::from("separate currency symbol and currency string is not implemented"),
            ));
        }
        if sign_str.trim().is_empty()
            || sign_str.chars().any(|c| {
                c.is_ascii_digit()
                    || matches!(
                        c,
                        '+' | '-' | ',' | '.' | '*' | '/' | ';' | '"' | '\'' | '='
                    )
            })
        {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(cur.span),
                format!("invalid CURRENCY SIGN '{sign_str}'"),
            ));
        }
        let pic_str = interner.resolve_original(pic_sym).unwrap_or("");
        let pic_sp = cur.picture_symbol_span.unwrap_or(cur.span);
        validate_single_currency_symbol(pic_str, pic_sp, sink);
    } else {
        validate_single_currency_symbol(sign_str, cur.span, sink);
    }
}

/// Validates a 1-character `PICTURE` currency symbol.
///
/// # Arguments
///
/// * `sym_str` - Candidate 1-char currency symbol string.
/// * `span` - Clause span.
/// * `sink` - Diagnostic sink.
pub(super) fn validate_single_currency_symbol(
    sym_str: &str,
    span: SourceSpan,
    sink: &mut DiagnosticSink,
) {
    let mut chars = sym_str.chars();
    let (Some(ch), None) = (chars.next(), chars.next()) else {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            String::from("currency symbol must be one character long"),
        ));
        return;
    };
    if is_prohibited_currency_pic_char(ch) {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            format!("invalid character '{ch}' in currency symbol"),
        ));
    }
}

/// Returns `true` when `sys` was explicitly added as a reserved system name in `dialect`.
///
/// # Arguments
///
/// * `sys` - Canonical uppercase system name.
/// * `dialect` - Active [`DialectConfig`].
#[must_use]
pub(super) fn is_explicit_custom_system_name(sys: &str, dialect: &DialectConfig) -> bool {
    let colon_prefix = format!("{sys}:");
    dialect
        .explicit_reserved_words
        .iter()
        .any(|w| w == sys || w.starts_with(&colon_prefix))
}

/// Returns `true` when `sys` is a valid system switch identifier in `dialect`.
///
/// # Arguments
///
/// * `sys` - Canonical uppercase system switch name.
/// * `dialect` - Active [`DialectConfig`].
#[must_use]
pub fn is_valid_switch_system_name(sys: &str, dialect: &DialectConfig) -> bool {
    if dialect.explicit_not_reserved_words.contains(sys) {
        return false;
    }
    if is_explicit_custom_system_name(sys, dialect) {
        return true;
    }
    if let Some(num_s) = sys.strip_prefix("SWITCH-") {
        return num_s.parse::<u8>().is_ok_and(|n| n <= 36);
    }
    if let Some(num_s) = sys.strip_prefix("UPSI-") {
        return num_s.parse::<u8>().is_ok_and(|n| n <= 7);
    }
    if dialect.base_dialect == Dialect::Acu {
        if let Some(tail) = sys
            .strip_prefix("SWITCH ")
            .or_else(|| sys.strip_prefix("SWITCH_"))
        {
            let trimmed = tail.trim();
            if trimmed.parse::<u8>().is_ok_and(|n| (1..=26).contains(&n)) {
                return true;
            }
            if let &[b'A'..=b'Z'] = trimmed.as_bytes() {
                return true;
            }
        }
        if let Some(num_s) = sys.strip_prefix("SW-").or_else(|| sys.strip_prefix("SW")) {
            return num_s.parse::<u8>().is_ok_and(|n| n <= 15);
        }
    }
    false
}

/// Validates `SPECIAL-NAMES` switch declarations (`syn_misc/0027`, `run_extensions/0053`).
///
/// # Arguments
///
/// * `switches` - AST switch declarations.
/// * `dialect` - Active [`DialectConfig`].
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
pub(super) fn validate_switch_decls(
    switches: &[SwitchDecl],
    dialect: &DialectConfig,
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    for sw in switches {
        let canon = interner.resolve_canonical(sw.system_name).unwrap_or("");
        let orig = interner
            .resolve_original(sw.system_name)
            .unwrap_or("switch");
        if is_valid_switch_system_name(canon, dialect) {
            let mut seen_on = false;
            let mut seen_off = false;
            for &(kind, cl_sp) in &sw.status_clauses {
                match kind {
                    coblang_syntax::ast::SwitchClauseKind::On => {
                        if seen_on {
                            sink.emit(Diagnostic::error(
                                DiagnosticCode::E0007InvalidLayout,
                                Some(cl_sp),
                                String::from("duplicate ON clause"),
                            ));
                        }
                        seen_on = true;
                    }
                    coblang_syntax::ast::SwitchClauseKind::Off => {
                        if seen_off {
                            sink.emit(Diagnostic::error(
                                DiagnosticCode::E0007InvalidLayout,
                                Some(cl_sp),
                                String::from("duplicate OFF clause"),
                            ));
                        }
                        seen_off = true;
                    }
                }
            }
        } else {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(sw.span),
                format!("invalid system-name '{orig}'"),
            ));
            for &(_, cl_sp) in &sw.status_clauses {
                sink.emit(Diagnostic::error(
                    DiagnosticCode::E0007InvalidLayout,
                    Some(cl_sp),
                    String::from("ON/OFF usage requires a SWITCH name"),
                ));
            }
        }
    }
}

/// Validates `CRT STATUS` and `CURSOR` clauses in `SPECIAL-NAMES` against `DATA DIVISION` items (`syn_misc/0024..0025`).
///
/// # Arguments
///
/// * `sn` - AST `SPECIAL-NAMES` paragraph.
/// * `span` - Fallback environment span for clause diagnostics.
/// * `items` - Solved [`HirDataItem`] slice.
/// * `sn_role_items` - Data Division `IS SPECIAL-NAMES` role items.
/// * `check_env` - Shared [`SpecialNamesCheckEnv`] holding scope, symbol table, dialect, and interner.
/// * `sink` - Diagnostic sink.
pub(super) fn validate_crt_and_cursor_clauses(
    sn: &coblang_syntax::ast::SpecialNamesParagraph,
    span: SourceSpan,
    items: &[HirDataItem],
    sn_role_items: &[(SpecialNamesDataRole, DataItemId)],
    check_env: SpecialNamesCheckEnv<'_>,
    sink: &mut DiagnosticSink,
) {
    let SpecialNamesCheckEnv {
        scope,
        symtab,
        interner,
        ..
    } = check_env;
    if let Some(crt_sym) = sn.crt_status {
        let crt_sp = sn.crt_status_span.unwrap_or(span);
        if let Some((_, role_id)) = sn_role_items
            .iter()
            .find(|(r, _)| *r == SpecialNamesDataRole::CrtStatus)
        {
            let dup_sp = items
                .get(role_id.as_u32() as usize)
                .map_or(crt_sp, |it| it.span);
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(dup_sp),
                String::from("duplicate CRT STATUS clause"),
            ));
        }
        if let Some(ResolvedSymbol::DataItem(id)) =
            symtab.resolve_symbol(scope, crt_sym, &[], crt_sp, interner, sink)
            && let Some(it) = items.get(id.as_u32() as usize)
        {
            let crt_nm = interner.resolve_original(crt_sym).ok();
            crate::layout::validate_crt_status_item_type_named(crt_nm, &it.ty, it.span, sink);
        }
    }
    if let Some(cur_sym) = sn.cursor {
        let cur_sp = sn.cursor_span.unwrap_or(span);
        if let Some((_, role_id)) = sn_role_items
            .iter()
            .find(|(r, _)| *r == SpecialNamesDataRole::Cursor)
        {
            let dup_sp = items
                .get(role_id.as_u32() as usize)
                .map_or(cur_sp, |it| it.span);
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0007InvalidLayout,
                Some(dup_sp),
                String::from("duplicate CURSOR clause"),
            ));
        }
        let _ignored = symtab.resolve_symbol(scope, cur_sym, &[], cur_sp, interner, sink);
    }
}

/// Validates a device/mnemonic target in `ACCEPT ... FROM <device>` or `DISPLAY ... UPON <device>` (`syn_misc/0028`).
///
/// # Arguments
///
/// * `device_sym` - Device or mnemonic symbol.
/// * `direction` - Input (`ACCEPT FROM`) vs output (`DISPLAY UPON`) transfer direction.
/// * `span` - Statement/device span.
/// * `check_env` - Shared [`SpecialNamesCheckEnv`] holding scope, symbol table, dialect, and interner.
/// * `sink` - Diagnostic sink.
pub fn validate_accept_display_device(
    device_sym: SymbolId,
    direction: DeviceIoDirection,
    span: SourceSpan,
    check_env: SpecialNamesCheckEnv<'_>,
    sink: &mut DiagnosticSink,
) {
    let SpecialNamesCheckEnv {
        scope,
        symtab,
        dialect,
        interner,
    } = check_env;
    let orig = interner.resolve_original(device_sym).unwrap_or("device");
    let mapped_sys = symtab
        .scope(scope)
        .and_then(|sc| sc.device_mnemonic_targets.get(&device_sym).copied());
    let is_registered_mnem = mapped_sys.is_some()
        || symtab
            .scope(scope)
            .is_some_and(|sc| sc.device_mnemonics.contains(&device_sym));
    let resolved_sys = mapped_sys.unwrap_or(device_sym);
    let canon = interner.resolve_canonical(resolved_sys).unwrap_or("");
    if !is_registered_mnem && dialect.explicit_not_reserved_words.contains(canon) {
        let first_time = symtab
            .scope(scope)
            .is_none_or(|sc| sc.reported_unknown_devices.borrow_mut().insert(device_sym));
        if first_time {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0004UndefinedSymbol,
                Some(span),
                format!("unknown device '{orig}'; it may exist in another dialect"),
            ));
        }
        return;
    }
    let is_in_only = matches!(canon, "SYSIN" | "SYSIPT" | "STDIN");
    let is_out_only = matches!(
        canon,
        "SYSOUT"
            | "SYSLIST"
            | "SYSLST"
            | "SYSPUNCH"
            | "SYSPCH"
            | "STDOUT"
            | "STDERR"
            | "SYSERR"
            | "PRINTER"
    );
    let is_both = matches!(
        canon,
        "CONSOLE"
            | "COMMAND-LINE"
            | "ARGUMENT-NUMBER"
            | "ARGUMENT-VALUE"
            | "ENVIRONMENT-NAME"
            | "ENVIRONMENT-VALUE"
    );
    let is_accept = matches!(direction, DeviceIoDirection::AcceptInput);
    if is_accept && is_out_only {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            format!("'{orig}' is not an input device"),
        ));
    } else if !is_accept && is_in_only {
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0008TypeMismatch,
            Some(span),
            format!("'{orig}' is not an output device"),
        ));
    } else if !is_in_only
        && !is_out_only
        && !is_both
        && !is_registered_mnem
        && !is_explicit_custom_system_name(canon, dialect)
    {
        let first_time = symtab
            .scope(scope)
            .is_none_or(|sc| sc.reported_unknown_devices.borrow_mut().insert(device_sym));
        if first_time {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0004UndefinedSymbol,
                Some(span),
                format!("unknown device '{orig}'; not defined in SPECIAL-NAMES"),
            ));
        }
    }
}
