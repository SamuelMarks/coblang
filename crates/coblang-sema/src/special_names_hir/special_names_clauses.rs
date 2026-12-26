//! Cohesive `special_names_clauses` submodule for `special_names_hir`.

use super::alphabet_and_switches::{
    validate_alphabet_decls, validate_class_decls, validate_crt_and_cursor_clauses,
    validate_currency_sign_clause, validate_switch_decls,
};
use super::{LoweredSpecialNames, SpecialNamesCheckEnv, is_valid_switch_system_name};
use crate::symbols::SymbolTable;
use coblang_common::{
    ByteLength, ByteOffset, DataItemId, Dialect, ExpansionId, FileId, ScopeId, SourceSpan, SymbolId,
};
use coblang_diag::{
    DefaultColSeqMode, Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig,
    InternalCharsetMode, SymbolInterner, WarningGroup,
};
use coblang_hir::{HirAlphabetTable, HirCustomClass, HirDataItem, HirSwitchSpec};
use coblang_syntax::ast::{
    AlphabetDecl, AlphabetKind, ClassDecl, EnvironmentDivision, SpecialNamesAtom,
    SpecialNamesDataRole, SwitchDecl,
};

/// Compiles all `ALPHABET`, `PROGRAM COLLATING SEQUENCE`, `CLASS`, and `SWITCH` declarations in `env`.
///
/// # Arguments
///
/// * `env` - AST `ENVIRONMENT DIVISION`.
/// * `default_colseq` - Dialect default collating sequence (`-fdefault-colseq=`).
/// * `interner` - Symbol interner.
#[must_use]
pub fn build_special_names_tables(
    env: &EnvironmentDivision,
    default_colseq: DefaultColSeqMode,
    interner: &SymbolInterner,
) -> LoweredSpecialNames {
    let mut cfg = DialectConfig::for_dialect(Dialect::Gnu);
    cfg.default_colseq = default_colseq;
    build_special_names_tables_with_dialect(env, &cfg, interner)
}

/// Compiles `SPECIAL-NAMES` `ALPHABET`, `CLASS`, and `SWITCH` tables honoring `dialect`
/// (`internal_charset` and `-febcdic-table=` translation tables).
///
/// # Arguments
///
/// * `env` - AST `ENVIRONMENT DIVISION`.
/// * `dialect` - Active [`DialectConfig`].
/// * `interner` - Symbol interner.
#[must_use]
pub fn build_special_names_tables_with_dialect(
    env: &EnvironmentDivision,
    dialect: &DialectConfig,
    interner: &SymbolInterner,
) -> LoweredSpecialNames {
    let sn = &env.configuration.special_names;
    let mut alphabets: Vec<HirAlphabetTable> = sn
        .alphabets
        .iter()
        .map(|decl| compile_alphabet_with_dialect(decl, dialect, interner))
        .collect();

    let mut collating_sequence = env
        .configuration
        .program_collating_sequence
        .and_then(|alpha_sym| alphabets.iter().position(|a| a.name == alpha_sym))
        .filter(|&idx| {
            alphabets
                .get(idx)
                .is_some_and(|a| !is_identity_rank_table(&a.ranks))
        });

    if collating_sequence.is_none()
        && dialect.default_colseq == DefaultColSeqMode::Ebcdic
        && dialect.internal_charset == InternalCharsetMode::Ascii
    {
        let idx = alphabets.len();
        alphabets.push(HirAlphabetTable {
            name: SymbolId::new(u32::MAX),
            ranks: dialect.ebcdic_tables.ascii_to_ebcdic.to_vec(),
        });
        collating_sequence = Some(idx);
    }

    let custom_classes: Vec<HirCustomClass> = sn
        .classes
        .iter()
        .map(|cls| compile_custom_class(cls, &alphabets, dialect, interner))
        .collect();

    let switches: Vec<HirSwitchSpec> = sn
        .switches
        .iter()
        .filter(|sw| {
            let sys = interner.resolve_canonical(sw.system_name).unwrap_or("");
            is_valid_switch_system_name(sys, dialect)
        })
        .map(|sw| compile_switch_decl(sw, dialect, interner))
        .collect();

    LoweredSpecialNames {
        alphabets,
        collating_sequence,
        custom_classes,
        switches,
    }
}

/// Returns `true` when `ranks` is the trivial ASCII identity permutation `0..=255`.
///
/// # Arguments
///
/// * `ranks` - 256-entry collation rank slice.
#[must_use]
pub(super) fn is_identity_rank_table(ranks: &[u8]) -> bool {
    ranks.iter().enumerate().all(|(i, &r)| usize::from(r) == i)
}

/// Compiles a single `ALPHABET` AST declaration into a 256-entry [`HirAlphabetTable`] honoring `dialect`.
///
/// # Arguments
///
/// * `decl` - AST `ALPHABET` declaration.
/// * `dialect` - Active dialect configuration.
/// * `interner` - Symbol interner.
#[must_use]
pub(super) fn compile_alphabet_with_dialect(
    decl: &AlphabetDecl,
    dialect: &DialectConfig,
    interner: &SymbolInterner,
) -> HirAlphabetTable {
    let ranks = match &decl.kind {
        AlphabetKind::Custom(specs) => compile_custom_alphabet_specs(specs, dialect, interner),
        other => {
            crate::m17_charset::compile_builtin_alphabet_ranks(other, dialect).unwrap_or_default()
        }
    };
    HirAlphabetTable {
        name: decl.name,
        ranks,
    }
}

/// Compiles a custom `ALPHABET name IS ...` token list (`THRU` / `ALSO` / literals / ordinals) into 256 ranks.
///
/// # Arguments
///
/// * `specs` - Ordered specification symbol tokens.
/// * `dialect` - Active dialect configuration (governing `-finternal-ebcdic` literal translation).
/// * `interner` - Symbol interner.
#[must_use]
pub(super) fn compile_custom_alphabet_specs(
    specs: &[SpecialNamesAtom],
    dialect: &DialectConfig,
    interner: &SymbolInterner,
) -> Vec<u8> {
    let mut assigned = [false; 256];
    let mut ranks = [0_u8; 256];
    let mut next_rank: u8 = 0;
    let mut last_rank: u8 = 0;
    let mut idx = 0_usize;

    while let Some(atom) = specs.get(idx) {
        let next_kw = specs.get(idx + 1).and_then(|a| atom_keyword(a, interner));

        if matches!(next_kw, Some("THRU" | "THROUGH"))
            && let Some(hi_atom) = specs.get(idx + 2)
        {
            let lo = resolve_spec_single_byte(atom, dialect, interner);
            let hi = resolve_spec_single_byte(hi_atom, dialect, interner);
            assign_byte_range(
                lo,
                hi,
                &mut assigned,
                &mut ranks,
                &mut next_rank,
                &mut last_rank,
            );
            idx += 3;
            continue;
        }

        let bytes = resolve_spec_bytes(atom, dialect, interner);
        for &b in &bytes {
            assign_one_byte(
                b,
                next_rank,
                &mut assigned,
                &mut ranks,
                &mut next_rank,
                &mut last_rank,
            );
        }
        idx += 1;

        while specs.get(idx).and_then(|a| atom_keyword(a, interner)) == Some("ALSO")
            && let Some(also_atom) = specs.get(idx + 1)
        {
            let tie_bytes = resolve_spec_bytes(also_atom, dialect, interner);
            for &tb in &tie_bytes {
                let _ignored = mark_rank_if_unassigned(tb, last_rank, &mut assigned, &mut ranks);
            }
            idx += 2;
        }
    }

    for byte_val in 0_u8..=255_u8 {
        assign_one_byte(
            byte_val,
            next_rank,
            &mut assigned,
            &mut ranks,
            &mut next_rank,
            &mut last_rank,
        );
    }

    ranks.to_vec()
}

/// Returns the canonical uppercase keyword if `atom` is [`SpecialNamesAtom::Word`].
///
/// # Arguments
///
/// * `atom` - Candidate `SPECIAL-NAMES` atom.
/// * `interner` - Symbol interner.
#[must_use]
pub(super) fn atom_keyword<'a>(
    atom: &SpecialNamesAtom,
    interner: &'a SymbolInterner,
) -> Option<&'a str> {
    match atom {
        SpecialNamesAtom::Word(sym) => interner.resolve_canonical(*sym).ok(),
        SpecialNamesAtom::StringBytes(_)
        | SpecialNamesAtom::RawHexBytes(_)
        | SpecialNamesAtom::OrdinalOneBased(_) => None,
    }
}

/// Marks `byte_val` with `rank_val` when unassigned, returning `true` if newly assigned.
///
/// # Arguments
///
/// * `byte_val` - Target byte (`0..=255`).
/// * `rank_val` - Rank to store.
/// * `assigned` - Assigned flags table.
/// * `ranks` - Output rank table.
pub(super) fn mark_rank_if_unassigned(
    byte_val: u8,
    rank_val: u8,
    assigned: &mut [bool; 256],
    ranks: &mut [u8; 256],
) -> bool {
    let slot = usize::from(byte_val);
    let mut dummy_flag = true;
    let flag = assigned.get_mut(slot).unwrap_or(&mut dummy_flag);
    if *flag {
        return false;
    }
    *flag = true;
    let mut dummy_rk = 0_u8;
    *ranks.get_mut(slot).unwrap_or(&mut dummy_rk) = rank_val;
    true
}

/// Assigns `rank_val` to `byte_val` if not yet assigned, advancing `next_rank`.
///
/// # Arguments
///
/// * `byte_val` - Target byte (`0..=255`).
/// * `rank_val` - Rank to assign.
/// * `assigned` - Assigned flags table.
/// * `ranks` - Output rank table.
/// * `next_rank` - Monotonic rank counter.
/// * `last_rank` - Most recently assigned rank (used by `ALSO`).
pub(super) fn assign_one_byte(
    byte_val: u8,
    rank_val: u8,
    assigned: &mut [bool; 256],
    ranks: &mut [u8; 256],
    next_rank: &mut u8,
    last_rank: &mut u8,
) {
    if mark_rank_if_unassigned(byte_val, rank_val, assigned, ranks) {
        *last_rank = rank_val;
        *next_rank = next_rank.saturating_add(1);
    }
}

/// Assigns consecutive collation ranks across an inclusive `lo..=hi` or reverse `lo..=hi` byte range.
///
/// # Arguments
///
/// * `lo` - Range starting byte.
/// * `hi` - Range ending byte.
/// * `assigned` - Assigned flags table.
/// * `ranks` - Output rank table.
/// * `next_rank` - Monotonic rank counter.
/// * `last_rank` - Most recently assigned rank.
pub(super) fn assign_byte_range(
    lo: u8,
    hi: u8,
    assigned: &mut [bool; 256],
    ranks: &mut [u8; 256],
    next_rank: &mut u8,
    last_rank: &mut u8,
) {
    if lo <= hi {
        for b in lo..=hi {
            assign_one_byte(b, *next_rank, assigned, ranks, next_rank, last_rank);
        }
    } else {
        let mut cur = lo;
        loop {
            assign_one_byte(cur, *next_rank, assigned, ranks, next_rank, last_rank);
            if cur == hi {
                break;
            }
            cur -= 1;
        }
    }
}

/// Resolves a single `ALPHABET` or `CLASS` atom into one or more target execution bytes.
///
/// # Arguments
///
/// * `atom` - Strongly-typed `SPECIAL-NAMES` atom.
/// * `dialect` - Active dialect configuration (`-finternal-ebcdic` translates character literals).
/// * `interner` - Symbol interner.
#[must_use]
pub(super) fn resolve_spec_bytes(
    atom: &SpecialNamesAtom,
    dialect: &DialectConfig,
    interner: &SymbolInterner,
) -> Vec<u8> {
    let xlate = |src: &[u8]| -> Vec<u8> {
        if dialect.internal_charset == InternalCharsetMode::Ebcdic {
            src.iter()
                .map(|&b| {
                    dialect
                        .ebcdic_tables
                        .ascii_to_ebcdic
                        .get(usize::from(b))
                        .copied()
                        .unwrap_or(b)
                })
                .collect()
        } else {
            src.to_vec()
        }
    };
    match atom {
        SpecialNamesAtom::StringBytes(bytes) => xlate(bytes),
        SpecialNamesAtom::RawHexBytes(bytes) => bytes.clone(),
        SpecialNamesAtom::OrdinalOneBased(sym) => {
            let orig = interner.resolve_original(*sym).unwrap_or("");
            let ord = orig.parse::<u16>().unwrap_or(1).clamp(1, 256);
            vec![u8::try_from(ord - 1).unwrap_or(0)]
        }
        SpecialNamesAtom::Word(sym) => {
            let orig = interner.resolve_original(*sym).unwrap_or("");
            match orig.to_ascii_uppercase().as_str() {
                "SPACE" | "SPACES" => xlate(b" "),
                "ZERO" | "ZEROS" | "ZEROES" => xlate(b"0"),
                "QUOTE" | "QUOTES" => xlate(b"\""),
                "LOW-VALUE" | "LOW-VALUES" => vec![0x00],
                "HIGH-VALUE" | "HIGH-VALUES" => vec![0xFF],
                _ => xlate(orig.as_bytes()),
            }
        }
    }
}

/// Resolves a range endpoint atom to a single byte (`0x00` fallback when empty).
///
/// # Arguments
///
/// * `atom` - Endpoint atom.
/// * `dialect` - Active dialect configuration.
/// * `interner` - Symbol interner.
#[must_use]
pub(super) fn resolve_spec_single_byte(
    atom: &SpecialNamesAtom,
    dialect: &DialectConfig,
    interner: &SymbolInterner,
) -> u8 {
    resolve_spec_bytes(atom, dialect, interner)
        .first()
        .copied()
        .unwrap_or(0)
}

/// Compiles a `SPECIAL-NAMES. CLASS` declaration into a 256-bit [`HirCustomClass`] bitmap.
///
/// # Arguments
///
/// * `cls` - AST `CLASS` declaration.
/// * `alphabets` - Previously compiled `ALPHABET` tables in the same unit.
/// * `dialect` - Active dialect configuration.
/// * `interner` - Symbol interner.
#[must_use]
pub(super) fn compile_custom_class(
    cls: &ClassDecl,
    alphabets: &[HirAlphabetTable],
    dialect: &DialectConfig,
    interner: &SymbolInterner,
) -> HirCustomClass {
    let mut bitmap = [0_u8; 32];
    let alpha_ranks = cls
        .alphabet
        .and_then(|asym| alphabets.iter().find(|a| a.name == asym))
        .map(|a| a.ranks.as_slice());

    for range in &cls.ranges {
        if let Some(hi_atom) = &range.high {
            let lo = resolve_spec_single_byte(&range.low, dialect, interner);
            let hi = resolve_spec_single_byte(hi_atom, dialect, interner);
            if let Some(ranks) = alpha_ranks {
                let r_lo = ranks.get(usize::from(lo)).copied().unwrap_or(lo);
                let r_hi = ranks.get(usize::from(hi)).copied().unwrap_or(hi);
                let (min_r, max_r) = if r_lo <= r_hi {
                    (r_lo, r_hi)
                } else {
                    (r_hi, r_lo)
                };
                for (bu8, &rk) in (0_u8..=255_u8).zip(ranks.iter()) {
                    if (min_r..=max_r).contains(&rk) {
                        set_bitmap_bit(&mut bitmap, bu8);
                    }
                }
            } else {
                let (min_b, max_b) = if lo <= hi { (lo, hi) } else { (hi, lo) };
                for b in min_b..=max_b {
                    set_bitmap_bit(&mut bitmap, b);
                }
            }
        } else {
            for b in resolve_spec_bytes(&range.low, dialect, interner) {
                set_bitmap_bit(&mut bitmap, b);
            }
        }
    }

    HirCustomClass {
        name: cls.name,
        bitmap,
    }
}

/// Sets bit `byte_val` inside a 32-byte (`256`-bit) class membership bitmap.
///
/// # Arguments
///
/// * `bitmap` - Mutable 32-byte bitmap.
/// * `byte_val` - Character byte to mark present.
pub(super) fn set_bitmap_bit(bitmap: &mut [u8; 32], byte_val: u8) {
    let idx = usize::from(byte_val >> 3);
    let mask = 1_u8 << (byte_val & 7);
    let mut dummy = 0_u8;
    *bitmap.get_mut(idx).unwrap_or(&mut dummy) |= mask;
}

/// Compiles a `SPECIAL-NAMES` switch declaration into a [`HirSwitchSpec`].
///
/// # Arguments
///
/// * `sw` - AST `SwitchDecl`.
/// * `dialect` - Active [`DialectConfig`].
/// * `interner` - Symbol interner.
#[must_use]
pub(super) fn compile_switch_decl(
    sw: &SwitchDecl,
    dialect: &DialectConfig,
    interner: &SymbolInterner,
) -> HirSwitchSpec {
    let sys = interner.resolve_canonical(sw.system_name).unwrap_or("");
    let index = parse_switch_index_for_dialect(sys, dialect.base_dialect);
    HirSwitchSpec {
        index,
        mnemonic: sw.mnemonic,
        on_cond: sw.on_condition,
        off_cond: sw.off_condition,
    }
}

/// Maps a system switch name (`SWITCH-0`..`SWITCH-36`, `SWITCH-A`..`SWITCH-Z`, `UPSI-0`..`UPSI-7`) to `0..=36`.
///
/// # Arguments
///
/// * `sys` - Canonical uppercase system switch identifier.
#[must_use]
pub fn parse_switch_index(sys: &str) -> u8 {
    parse_switch_index_for_dialect(sys, Dialect::Acu)
}

/// Maps a system switch name to `0..=36` honoring ACU (`A=1..Z=26`) vs `GnuCOBOL` (`A=11..Z=36`) numbering.
///
/// # Arguments
///
/// * `sys` - Canonical uppercase system switch identifier.
/// * `base_dialect` - Active base COBOL [`Dialect`].
#[must_use]
pub(super) fn parse_switch_index_for_dialect(sys: &str, base_dialect: Dialect) -> u8 {
    let tail = sys
        .strip_prefix("SWITCH-")
        .or_else(|| sys.strip_prefix("SWITCH"))
        .or_else(|| sys.strip_prefix("UPSI-"))
        .or_else(|| sys.strip_prefix("UPSI"))
        .or_else(|| sys.strip_prefix("SW-"))
        .or_else(|| sys.strip_prefix("SW"))
        .unwrap_or(sys)
        .trim();
    if let Ok(num) = tail.parse::<u8>() {
        return num.min(36);
    }
    if let &[ch @ b'A'..=b'Z'] = tail.as_bytes() {
        let base = if base_dialect == Dialect::Acu { 1 } else { 11 };
        return (ch - b'A' + base).min(36);
    }
    if let Some((_, suffix)) = sys.rsplit_once('-')
        && let Ok(num) = suffix.trim().parse::<u8>()
    {
        return num.min(36);
    }
    0
}

/// Validates all `SPECIAL-NAMES` clauses (`ALPHABET`, `CLASS`, `CURRENCY SIGN`, `SWITCH`, `CRT STATUS`, `CURSOR`).
///
/// # Arguments
///
/// * `env` - AST `ENVIRONMENT DIVISION`.
/// * `items` - Solved [`HirDataItem`] slice.
/// * `sn_role_items` - Items carrying `IS SPECIAL-NAMES` clauses in `DATA DIVISION`.
/// * `check_env` - Shared [`SpecialNamesCheckEnv`] holding scope, symbol table, dialect, and interner.
/// * `sink` - Diagnostic sink.
pub fn validate_special_names_division(
    env: &EnvironmentDivision,
    items: &[HirDataItem],
    sn_role_items: &[(SpecialNamesDataRole, DataItemId)],
    check_env: SpecialNamesCheckEnv<'_>,
    sink: &mut DiagnosticSink,
) {
    let SpecialNamesCheckEnv {
        scope,
        symtab,
        dialect,
        interner,
    } = check_env;
    let sn = &env.configuration.special_names;
    validate_alphabet_decls(&sn.alphabets, dialect, interner, sink);
    validate_class_decls(&sn.classes, dialect, interner, sink);
    for cur in &sn.currency_signs {
        validate_currency_sign_clause(cur, dialect, interner, sink);
    }
    validate_switch_decls(&sn.switches, dialect, interner, sink);
    let fallback_sp = env.span.unwrap_or_else(|| {
        SourceSpan::new(
            FileId::new(0),
            ByteOffset::new(0),
            ByteLength::new(0),
            ExpansionId::ROOT,
        )
    });
    if let Some(coll_sym) = env.configuration.program_collating_sequence {
        validate_alphabet_reference(
            coll_sym,
            &sn.alphabets,
            env.configuration
                .program_collating_span
                .unwrap_or(fallback_sp),
            (scope, symtab),
            interner,
            sink,
        );
    }
    for &nat_sp in &env.configuration.national_collating_spans {
        sink.emit(Diagnostic::warning(
            DiagnosticCode::W0006GeneralWarning,
            WarningGroup::Others,
            Some(nat_sp),
            String::from("NATIONAL COLLATING SEQUENCE is not implemented"),
        ));
    }
    for cls in &sn.classes {
        if let Some(alpha_sym) = cls.alphabet {
            validate_alphabet_reference(
                alpha_sym,
                &sn.alphabets,
                cls.span,
                (scope, symtab),
                interner,
                sink,
            );
        }
    }
    for sym_char in &sn.symbolic_chars {
        if let Some(alpha_sym) = sym_char.alphabet {
            validate_alphabet_reference(
                alpha_sym,
                &sn.alphabets,
                sym_char.span,
                (scope, symtab),
                interner,
                sink,
            );
        }
    }
    validate_crt_and_cursor_clauses(sn, fallback_sp, items, sn_role_items, check_env, sink);
}

/// Validates that a referenced alphabet symbol names either a standard collating sequence or a declared `ALPHABET`.
///
/// # Arguments
///
/// * `alpha_sym` - Referenced alphabet [`SymbolId`].
/// * `alphabets` - Declared `SPECIAL-NAMES` `ALPHABET` entries.
/// * `span` - Reference source span.
/// * `scope_symtab` - `(ScopeId, &SymbolTable)` pair for checking whether `alpha_sym` is defined at all.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
pub(super) fn validate_alphabet_reference(
    alpha_sym: SymbolId,
    alphabets: &[AlphabetDecl],
    span: SourceSpan,
    scope_symtab: (ScopeId, &SymbolTable),
    interner: &SymbolInterner,
    sink: &mut DiagnosticSink,
) {
    let (scope, symtab) = scope_symtab;
    let canon = interner.resolve_canonical(alpha_sym).unwrap_or("");
    let is_builtin = matches!(
        canon,
        "NATIVE" | "STANDARD-1" | "STANDARD-2" | "EBCDIC" | "ASCII"
    );
    let is_declared = alphabets.iter().any(|a| a.name == alpha_sym);
    if !is_builtin && !is_declared {
        let orig = interner.resolve_original(alpha_sym).unwrap_or("alphabet");
        if symtab
            .resolve_symbol_silent(scope, alpha_sym, &[])
            .is_none()
        {
            sink.emit(Diagnostic::error(
                DiagnosticCode::E0004UndefinedSymbol,
                Some(span),
                format!("'{orig}' is not defined"),
            ));
        }
        sink.emit(Diagnostic::error(
            DiagnosticCode::E0007InvalidLayout,
            Some(span),
            format!("'{orig}' is not an alphabet-name"),
        ));
    }
}
