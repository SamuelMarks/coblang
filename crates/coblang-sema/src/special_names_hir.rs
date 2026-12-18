//! `SPECIAL-NAMES` `ALPHABET` collation rank tables, `CLASS` 256-bit bitmaps, and `SWITCH-0..36` resolution.

use std::collections::BTreeSet;

use coblang_common::{
    ByteLength, ByteOffset, DataItemId, Dialect, ExpansionId, FileId, ScopeId, SourceSpan, SymbolId,
};
use coblang_diag::{
    DefaultColSeqMode, Diagnostic, DiagnosticCode, DiagnosticSink, DialectConfig,
    InternalCharsetMode, SymbolInterner, WarningGroup,
};
use coblang_hir::{HirAlphabetTable, HirCustomClass, HirDataItem, HirSwitchSpec};
use coblang_syntax::ast::{
    AlphabetDecl, AlphabetKind, ClassDecl, CurrencySignSpec, EnvironmentDivision, SpecialNamesAtom,
    SpecialNamesDataRole, SwitchDecl,
};

use crate::symbols::{ResolvedSymbol, SymbolTable};

/// Returns a fresh 256-byte ASCII-to-CP037 EBCDIC collation rank table.
#[must_use]
pub(crate) fn ebcdic_collation_ranks() -> Vec<u8> {
    ASCII_TO_CP037.to_vec()
}

/// ASCII-to-EBCDIC (IBM CP037 / US) byte mapping used for `ALPHABET ... IS EBCDIC` collation ordering.
const ASCII_TO_CP037: [u8; 256] = [
    0x00, 0x01, 0x02, 0x03, 0x37, 0x2D, 0x2E, 0x2F, 0x16, 0x05, 0x25, 0x0B, 0x0C, 0x0D, 0x0E, 0x0F,
    0x10, 0x11, 0x12, 0x13, 0x3C, 0x3D, 0x32, 0x26, 0x18, 0x19, 0x3F, 0x27, 0x1C, 0x1D, 0x1E, 0x1F,
    0x40, 0x5A, 0x7F, 0x7B, 0x5B, 0x6C, 0x50, 0x7D, 0x4D, 0x5D, 0x5C, 0x4E, 0x6B, 0x60, 0x4B, 0x61,
    0xF0, 0xF1, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8, 0xF9, 0x7A, 0x5E, 0x4C, 0x7E, 0x6E, 0x6F,
    0x7C, 0xC1, 0xC2, 0xC3, 0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9, 0xD1, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6,
    0xD7, 0xD8, 0xD9, 0xE2, 0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xBA, 0xE0, 0xBB, 0xB0, 0x6D,
    0x79, 0x81, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x91, 0x92, 0x93, 0x94, 0x95, 0x96,
    0x97, 0x98, 0x99, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7, 0xA8, 0xA9, 0xC0, 0x4F, 0xD0, 0xA1, 0x07,
    0x20, 0x21, 0x22, 0x23, 0x24, 0x15, 0x06, 0x17, 0x28, 0x29, 0x2A, 0x2B, 0x2C, 0x09, 0x0A, 0x1B,
    0x30, 0x31, 0x1A, 0x33, 0x34, 0x35, 0x36, 0x08, 0x38, 0x39, 0x3A, 0x3B, 0x04, 0x14, 0x3E, 0xFF,
    0x41, 0xAA, 0x4A, 0xB1, 0x9F, 0xB2, 0x6A, 0xB5, 0xBD, 0xB4, 0x9A, 0x8A, 0x5F, 0xCA, 0xAF, 0xBC,
    0x90, 0x8F, 0xEA, 0xFA, 0xBE, 0xA0, 0xB6, 0xB3, 0x9D, 0xDA, 0x9B, 0x8B, 0xB7, 0xB8, 0xB9, 0xAB,
    0x64, 0x65, 0x62, 0x66, 0x63, 0x67, 0x9E, 0x68, 0x74, 0x71, 0x72, 0x73, 0x78, 0x75, 0x76, 0x77,
    0xAC, 0x69, 0xED, 0xEE, 0xEB, 0xEF, 0xEC, 0xBF, 0x80, 0xFD, 0xFE, 0xFB, 0xFC, 0xAD, 0xAE, 0x59,
    0x44, 0x45, 0x42, 0x46, 0x43, 0x47, 0x9C, 0x48, 0x54, 0x51, 0x52, 0x53, 0x58, 0x55, 0x56, 0x57,
    0x8C, 0x49, 0xCD, 0xCE, 0xCB, 0xCF, 0xCC, 0xE1, 0x70, 0xDD, 0xDE, 0xDB, 0xDC, 0x8D, 0x8E, 0xDF,
];

/// Lowered `ENVIRONMENT DIVISION` `SPECIAL-NAMES` & `OBJECT-COMPUTER` tables for a `HirProgram`.
#[derive(Debug, Default)]
pub struct LoweredSpecialNames {
    /// Compiled 256-byte `ALPHABET` rank tables.
    pub alphabets: Vec<HirAlphabetTable>,
    /// Active `PROGRAM COLLATING SEQUENCE` index into `alphabets` when non-identity.
    pub collating_sequence: Option<usize>,
    /// Compiled 256-bit `CLASS` membership bitmaps.
    pub custom_classes: Vec<HirCustomClass>,
    /// Compiled `SWITCH-0..36` definitions.
    pub switches: Vec<HirSwitchSpec>,
}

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
fn is_identity_rank_table(ranks: &[u8]) -> bool {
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
fn compile_alphabet_with_dialect(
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
fn compile_custom_alphabet_specs(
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
fn atom_keyword<'a>(atom: &SpecialNamesAtom, interner: &'a SymbolInterner) -> Option<&'a str> {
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
fn mark_rank_if_unassigned(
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
fn assign_one_byte(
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
fn assign_byte_range(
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
fn resolve_spec_bytes(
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
fn resolve_spec_single_byte(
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
fn compile_custom_class(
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
fn set_bitmap_bit(bitmap: &mut [u8; 32], byte_val: u8) {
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
fn compile_switch_decl(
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
fn parse_switch_index_for_dialect(sys: &str, base_dialect: Dialect) -> u8 {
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

/// Shared scope, symbol-table, dialect, and interner context for `SPECIAL-NAMES` and device validation.
#[derive(Debug, Clone, Copy)]
pub struct SpecialNamesCheckEnv<'a> {
    /// Active unit lexical [`ScopeId`].
    pub scope: ScopeId,
    /// Symbol table for resolving data targets and `SPECIAL-NAMES` mnemonics.
    pub symtab: &'a SymbolTable,
    /// Active [`DialectConfig`].
    pub dialect: &'a DialectConfig,
    /// Shared [`SymbolInterner`].
    pub interner: &'a SymbolInterner,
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
fn validate_alphabet_reference(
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

/// Validates `ALPHABET` reserved names, redefinitions, ordinal bounds (`1..=256`), and duplicate character assignments.
///
/// # Arguments
///
/// * `alphabets` - AST `ALPHABET` declarations.
/// * `dialect` - Active dialect configuration.
/// * `interner` - Symbol interner.
/// * `sink` - Diagnostic sink.
fn validate_alphabet_decls(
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
fn validate_custom_alphabet_duplicates(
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
fn check_ordinal_atom_bounds(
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
fn mark_seen_byte(seen: &mut [bool; 256], byte_val: u8) -> bool {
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
fn validate_class_decls(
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
const fn is_prohibited_currency_pic_char(ch: char) -> bool {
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
fn validate_currency_sign_clause(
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
fn validate_single_currency_symbol(sym_str: &str, span: SourceSpan, sink: &mut DiagnosticSink) {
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
fn is_explicit_custom_system_name(sys: &str, dialect: &DialectConfig) -> bool {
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
fn validate_switch_decls(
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
fn validate_crt_and_cursor_clauses(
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

/// Direction of an `ACCEPT FROM` or `DISPLAY UPON` device transfer.
#[derive(Debug, Clone, Copy)]
pub enum DeviceIoDirection {
    /// Input transfer (`ACCEPT ... FROM <device>`).
    AcceptInput,
    /// Output transfer (`DISPLAY ... UPON <device>`).
    DisplayOutput,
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

/// Unit tests for `SPECIAL-NAMES` HIR table builders and semantic validators.
#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::layout::solve_data_division;
    use crate::picture::PictureContext;
    use coblang_common::SourceFormat;
    use coblang_diag::{SourceMap, WarningPolicy};
    use coblang_pp::{
        DebugLinePolicy, InMemoryCopybookResolver, PreprocessConfig, preprocess_source_file,
    };
    use coblang_syntax::ast::{ClassRange, CompilationUnit};
    use coblang_syntax::parse_preprocessed_unit;

    /// Creates a synthetic [`SourceSpan`].
    fn sp() -> SourceSpan {
        SourceSpan::new(
            FileId::new(0),
            ByteOffset::new(1),
            ByteLength::new(1),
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

    /// Parses free-form COBOL `src` and returns `(EnvironmentDivision, DataDivision, SymbolInterner)`.
    ///
    /// # Arguments
    ///
    /// * `src` - Free-form COBOL source text.
    fn parse_env_and_data(
        src: &str,
    ) -> (
        EnvironmentDivision,
        coblang_syntax::ast::DataDivision,
        SymbolInterner,
    ) {
        let mut sm = SourceMap::new();
        let mut interner = SymbolInterner::new();
        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 100);
        let resolver = InMemoryCopybookResolver::new();
        let dcfg = DialectConfig::for_dialect(Dialect::Gnu);
        let pp_cfg = PreprocessConfig {
            initial_format: SourceFormat::Free,
            dialect_config: &dcfg,
            debug_policy: DebugLinePolicy::StripDebugLines,
            initial_defines: &[],
            copybook_resolver: &resolver,
        };
        let mut env_out = EnvironmentDivision::default();
        let mut data_out = coblang_syntax::ast::DataDivision::default();
        let grp =
            preprocess_source_file("sn.cob", Path::new("."), src, &pp_cfg, &mut sm, &mut sink)
                .ok()
                .and_then(|pp| parse_preprocessed_unit(&pp, &dcfg, &mut interner, &mut sink).ok());
        for unit in grp.map_or_else(Vec::new, |g| g.units) {
            if let CompilationUnit::Program(prog) = unit {
                env_out = prog.environment;
                data_out = prog.data;
            }
        }
        (env_out, data_out, interner)
    }

    /// Tests `parse_switch_index` and `is_valid_switch_system_name` across ISO, IBM, and ACU dialects.
    ///
    /// # Panics
    ///
    /// Panics if any assertion in this test fails.
    #[test]
    fn switch_index_and_system_name_validation() {
        assert_eq!(ebcdic_collation_ranks().len(), 256);
        assert_eq!(parse_switch_index("SWITCH-5"), 5);
        assert_eq!(parse_switch_index("SWITCH 9"), 9);
        assert_eq!(parse_switch_index("UPSI-3"), 3);
        assert_eq!(parse_switch_index("UPSI 2"), 2);
        assert_eq!(parse_switch_index("SW-4"), 4);
        assert_eq!(parse_switch_index("SW7"), 7);
        assert_eq!(parse_switch_index("SWITCH B"), 2);
        assert_eq!(parse_switch_index_for_dialect("SWITCH B", Dialect::Gnu), 12);
        assert_eq!(parse_switch_index("CUSTOM-5"), 5);
        assert_eq!(parse_switch_index("CUSTOM-XYZ"), 0);
        assert_eq!(parse_switch_index("UNKNOWN"), 0);

        let gnu = DialectConfig::for_dialect(Dialect::Gnu);
        assert!(is_valid_switch_system_name("SWITCH-0", &gnu));
        assert!(is_valid_switch_system_name("UPSI-7", &gnu));
        assert!(!is_valid_switch_system_name("SW5", &gnu));

        let mut acu = DialectConfig::for_dialect(Dialect::Acu);
        assert!(is_valid_switch_system_name("SWITCH 12", &acu));
        assert!(is_valid_switch_system_name("SWITCH_Z", &acu));
        assert!(!is_valid_switch_system_name("SWITCH_99", &acu));
        assert!(!is_valid_switch_system_name("SWITCH_?", &acu));
        assert!(is_valid_switch_system_name("SW-5", &acu));
        assert!(is_valid_switch_system_name("SW15", &acu));
        assert!(!is_valid_switch_system_name("OTHER-SW", &acu));
        let _ignored = acu.explicit_reserved_words.insert(String::from("USW-31:1"));
        assert!(is_valid_switch_system_name("USW-31", &acu));
        let _ignored = acu
            .explicit_not_reserved_words
            .insert(String::from("SWITCH-1"));
        assert!(!is_valid_switch_system_name("SWITCH-1", &acu));
    }

    /// Exercises `build_special_names_tables` and `build_special_names_tables_with_dialect`.
    ///
    /// # Panics
    ///
    /// Panics if any assertion in this test fails.
    #[test]
    fn build_tables_alphabets_classes_and_switches() {
        let src = r#"
IDENTIFICATION DIVISION.
PROGRAM-ID. T1.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
OBJECT-COMPUTER. M1 PROGRAM COLLATING SEQUENCE IS A-EBC.
SPECIAL-NAMES.
    ALPHABET A-STD1 IS STANDARD-1
    ALPHABET A-STD2 IS STANDARD-2
    ALPHABET A-NAT IS NATIVE
    ALPHABET A-EBC IS EBCDIC
    ALPHABET A-CUST IS "A" THRU "C" "Z" THRU "X" 1 ALSO 66 SPACE ZERO QUOTE LOW-VALUE HIGH-VALUE
    SYMBOLIC CHARACTERS SYM-A IS 66 IN A-EBC
    SWITCH-2 IS SW-M ON IS SW-ON OFF IS SW-OFF
    CLASS CLS-1 IS "A" THRU "C" "D" THRU "B" "MN" IN A-CUST
    CLASS CLS-2 IS "A" THRU "C" "D" THRU "B".
PROCEDURE DIVISION.
    STOP RUN.
END PROGRAM T1.
IDENTIFICATION DIVISION.
CLASS-ID. T1-CLS.
END CLASS T1-CLS.
"#;
        let (env, _, mut interner) = parse_env_and_data(src);
        let out_std = build_special_names_tables(&env, DefaultColSeqMode::AsciiNative, &interner);
        assert_eq!(out_std.alphabets.len(), 5);
        assert_eq!(out_std.custom_classes.len(), 2);
        assert_eq!(out_std.switches.len(), 1);

        let mut ibm = DialectConfig::for_dialect(Dialect::Ibm);
        ibm.default_colseq = DefaultColSeqMode::Ebcdic;
        let gnu = DialectConfig::for_dialect(Dialect::Gnu);
        let empty_env = EnvironmentDivision::default();
        assert!(
            build_special_names_tables_with_dialect(&empty_env, &ibm, &interner)
                .collating_sequence
                .is_some()
        );
        let mut ibm_ebc = ibm.clone();
        ibm_ebc.internal_charset = InternalCharsetMode::Ebcdic;
        assert!(
            build_special_names_tables_with_dialect(&empty_env, &ibm_ebc, &interner)
                .collating_sequence
                .is_none()
        );
        assert!(
            build_special_names_tables_with_dialect(&empty_env, &gnu, &interner)
                .collating_sequence
                .is_none()
        );
        assert!(
            build_special_names_tables_with_dialect(&env, &ibm, &interner)
                .collating_sequence
                .is_some()
        );

        let s_thru = sym(&mut interner, "THRU");
        let s_also = sym(&mut interner, "ALSO");
        let s_word = sym(&mut interner, "CUSTOMWORD");
        let _ignored = compile_custom_alphabet_specs(
            &[
                SpecialNamesAtom::Word(s_word),
                SpecialNamesAtom::Word(s_thru),
            ],
            &gnu,
            &interner,
        );
        let _ignored = compile_custom_alphabet_specs(
            &[
                SpecialNamesAtom::Word(s_word),
                SpecialNamesAtom::Word(s_also),
            ],
            &gnu,
            &interner,
        );
        let cls_empty = ClassDecl {
            name: s_word,
            ranges: vec![ClassRange {
                low: SpecialNamesAtom::StringBytes(vec![0]),
                high: Some(SpecialNamesAtom::StringBytes(vec![255])),
            }],
            alphabet: Some(sym(&mut interner, "NO-ALPHA")),
            span: sp(),
        };
        let _ignored = compile_custom_class(&cls_empty, &[], &gnu, &interner);
    }

    /// Parses the shared `SPECIAL-NAMES` fixture and returns `(EnvironmentDivision, DataDivision, SymbolInterner)`.
    fn parse_special_names_diag_fixture() -> (
        EnvironmentDivision,
        coblang_syntax::ast::DataDivision,
        SymbolInterner,
    ) {
        let src = r##"
IDENTIFICATION DIVISION.
PROGRAM-ID. T2.
ENVIRONMENT DIVISION.
CONFIGURATION SECTION.
OBJECT-COMPUTER. M1 PROGRAM COLLATING SEQUENCE IS UNDEF-ALPHA.
SPECIAL-NAMES.
    CURRENCY SIGN IS "   "
    CURRENCY SIGN IS "9"
    CURRENCY SIGN IS "#"
    CURRENCY SIGN IS "   " WITH PICTURE SYMBOL "$"
    CURRENCY SIGN IS "9" WITH PICTURE SYMBOL "$"
    CURRENCY SIGN IS "US+" WITH PICTURE SYMBOL "AB"
    CURRENCY SIGN IS "EUR" WITH PICTURE SYMBOL "$"
    ALPHABET EBCDIC IS EBCDIC
    ALPHABET EBCDIC IS ASCII
    ALPHABET CLEAN-ALPHA IS "A" "B" 65
    ALPHABET MY-ALPHA IS "A" THRU "C" "D" THROUGH "B" 300 ALSO "A" "A" ALSO "Z" "Q" ALSO "A"
    SYMBOLIC CHARACTERS SC1 IS 1 IN NOT-AN-ALPHA
    SYMBOLIC CHARACTERS SC2 IS 2
    SWITCH-1 IS S1
    SWITCH-1 IS S2
    SWITCH-3 IS S3
    BAD-SW IS S4
    CRT STATUS IS WS-CRT
    CURSOR IS WS-CUR
    CLASS OK-CLS IS "A" THRU "C"
    CLASS MY-CLS IS "A" THRU "C" "D" THRU "B" "X" "X" IN MY-ALPHA
    CLASS MY-CLS IS "Z".
DATA DIVISION.
WORKING-STORAGE SECTION.
01 WS-CRT PIC XX.
01 WS-CUR PIC 9(4).
01 NOT-AN-ALPHA PIC X.
PROCEDURE DIVISION.
    STOP RUN.
"##;
        let (mut env, data, mut interner) = parse_env_and_data(src);
        env.span = None;
        env.configuration.special_names.switches.push(SwitchDecl {
            system_name: sym(&mut interner, "BAD-SW"),
            mnemonic: None,
            on_condition: None,
            off_condition: None,
            status_clauses: Vec::new(),
            span: sp(),
        });
        (env, data, interner)
    }

    /// Exercises `validate_special_names_division` across alphabets, classes, currency signs, switches, CRT STATUS, and CURSOR.
    ///
    /// # Panics
    ///
    /// Panics if any assertion in this test fails.
    #[test]
    fn validate_special_names_currency_alphabets_and_classes() {
        let (env, data, mut interner) = parse_special_names_diag_fixture();
        let mut symtab = SymbolTable::default();
        let scope = symtab.create_scope(None);
        let gnu = DialectConfig::for_dialect(Dialect::Gnu);
        let mut pol = WarningPolicy::new();
        let _ignored = pol.apply_cli_flag("-Wall");
        let mut sink = DiagnosticSink::new(pol, 300);
        let items = solve_data_division(
            &data,
            scope,
            PictureContext::default(),
            &gnu,
            &mut symtab,
            &mut interner,
            &mut sink,
        )
        .map_or_default(|l| l.items);
        let roles = vec![
            (SpecialNamesDataRole::CrtStatus, DataItemId::new(0)),
            (SpecialNamesDataRole::Cursor, DataItemId::new(1)),
        ];
        validate_special_names_division(
            &env,
            &items,
            &roles,
            SpecialNamesCheckEnv {
                scope,
                symtab: &symtab,
                dialect: &gnu,
                interner: &interner,
            },
            &mut sink,
        );
        assert!(sink.has_errors());
    }

    /// Exercises out-of-bounds role IDs, empty symbol tables, `EBCDIC` collating sequence, and default `EnvironmentDivision`.
    ///
    /// # Panics
    ///
    /// Panics if any assertion in this test fails.
    #[test]
    fn validate_special_names_roles_and_empty_tables() {
        let (mut env, data, mut interner) = parse_special_names_diag_fixture();
        let mut symtab = SymbolTable::default();
        let scope = symtab.create_scope(None);
        let gnu = DialectConfig::for_dialect(Dialect::Gnu);
        let mut pol = WarningPolicy::new();
        let _ignored = pol.apply_cli_flag("-Wall");
        let mut sink = DiagnosticSink::new(pol, 300);
        let items = solve_data_division(
            &data,
            scope,
            PictureContext::default(),
            &gnu,
            &mut symtab,
            &mut interner,
            &mut sink,
        )
        .map_or_default(|l| l.items);
        let roles_oob = vec![
            (SpecialNamesDataRole::CrtStatus, DataItemId::new(99)),
            (SpecialNamesDataRole::Cursor, DataItemId::new(99)),
        ];
        validate_special_names_division(
            &env,
            &[],
            &roles_oob,
            SpecialNamesCheckEnv {
                scope,
                symtab: &symtab,
                dialect: &gnu,
                interner: &interner,
            },
            &mut sink,
        );
        let empty_st = SymbolTable::default();
        validate_special_names_division(
            &env,
            &[],
            &roles_oob,
            SpecialNamesCheckEnv {
                scope,
                symtab: &empty_st,
                dialect: &gnu,
                interner: &interner,
            },
            &mut sink,
        );
        env.configuration.program_collating_sequence = Some(sym(&mut interner, "EBCDIC"));
        validate_special_names_division(
            &env,
            &items,
            &[],
            SpecialNamesCheckEnv {
                scope,
                symtab: &symtab,
                dialect: &gnu,
                interner: &interner,
            },
            &mut sink,
        );
        env.configuration.special_names.crt_status = None;
        env.configuration.special_names.cursor = None;
        env.configuration.program_collating_sequence = None;
        validate_special_names_division(
            &env,
            &items,
            &[],
            SpecialNamesCheckEnv {
                scope,
                symtab: &symtab,
                dialect: &gnu,
                interner: &interner,
            },
            &mut sink,
        );
        exercise_mismatched_alphabets_and_dup_switches(
            &mut env,
            scope,
            &symtab,
            &items,
            &mut interner,
            &mut sink,
        );
        let def_env = EnvironmentDivision::default();
        validate_special_names_division(
            &def_env,
            &[],
            &[],
            SpecialNamesCheckEnv {
                scope,
                symtab: &symtab,
                dialect: &gnu,
                interner: &interner,
            },
            &mut sink,
        );
        assert!(sink.has_errors());
    }

    /// Exercises mismatched alphabet literal domains, `NATIONAL COLLATING`, and duplicate `ON`/`OFF` switch clauses.
    ///
    /// # Arguments
    ///
    /// * `env` - Mutable [`EnvironmentDivision`].
    /// * `scope` - Unit [`ScopeId`].
    /// * `symtab` - Populated [`SymbolTable`].
    /// * `items` - Solved [`HirDataItem`] slice.
    /// * `interner` - Mutable [`SymbolInterner`].
    /// * `sink` - Diagnostic sink.
    fn exercise_mismatched_alphabets_and_dup_switches(
        env: &mut EnvironmentDivision,
        scope: ScopeId,
        symtab: &SymbolTable,
        items: &[HirDataItem],
        interner: &mut SymbolInterner,
        sink: &mut DiagnosticSink,
    ) {
        env.configuration.national_collating_spans.push(sp());
        env.configuration.special_names.alphabets.extend([
            AlphabetDecl {
                name: sym(interner, "MIS-ALNUM"),
                domain: coblang_syntax::ast::AlphabetDomain::Alphanumeric,
                mismatched_literal_span: Some(sp()),
                kind: AlphabetKind::Custom(vec![SpecialNamesAtom::StringBytes(vec![b'A'])]),
                span: sp(),
            },
            AlphabetDecl {
                name: sym(interner, "MIS-NAT"),
                domain: coblang_syntax::ast::AlphabetDomain::National,
                mismatched_literal_span: Some(sp()),
                kind: AlphabetKind::Custom(vec![SpecialNamesAtom::StringBytes(vec![b'A'])]),
                span: sp(),
            },
            AlphabetDecl {
                name: sym(interner, "OK-NAT"),
                domain: coblang_syntax::ast::AlphabetDomain::National,
                mismatched_literal_span: None,
                kind: AlphabetKind::Custom(vec![SpecialNamesAtom::StringBytes(vec![b'A'])]),
                span: sp(),
            },
        ]);
        env.configuration.special_names.switches.push(SwitchDecl {
            system_name: sym(interner, "SWITCH-0"),
            mnemonic: None,
            on_condition: None,
            off_condition: None,
            status_clauses: vec![
                (coblang_syntax::ast::SwitchClauseKind::On, sp()),
                (coblang_syntax::ast::SwitchClauseKind::On, sp()),
                (coblang_syntax::ast::SwitchClauseKind::Off, sp()),
                (coblang_syntax::ast::SwitchClauseKind::Off, sp()),
            ],
            span: sp(),
        });
        let cob23 = DialectConfig::for_dialect(Dialect::Cobol2023);
        validate_special_names_division(
            env,
            items,
            &[],
            SpecialNamesCheckEnv {
                scope,
                symtab,
                dialect: &cob23,
                interner,
            },
            sink,
        );
    }

    /// Exercises trailing `THRU` and `ALSO` atoms in `validate_custom_alphabet_duplicates`.
    ///
    /// # Panics
    ///
    /// Panics if any assertion in this test fails.
    #[test]
    fn custom_alphabet_trailing_keywords() {
        let mut interner = SymbolInterner::new();
        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 50);
        let gnu = DialectConfig::for_dialect(Dialect::Gnu);
        let s_thru = sym(&mut interner, "THRU");
        let s_also = sym(&mut interner, "ALSO");
        validate_custom_alphabet_duplicates(
            &[
                SpecialNamesAtom::StringBytes(vec![b'Z']),
                SpecialNamesAtom::Word(s_thru),
            ],
            "T",
            sp(),
            &gnu,
            &interner,
            &mut sink,
        );
        validate_custom_alphabet_duplicates(
            &[
                SpecialNamesAtom::StringBytes(vec![b'Z']),
                SpecialNamesAtom::Word(s_also),
            ],
            "T",
            sp(),
            &gnu,
            &interner,
            &mut sink,
        );
        assert!(!sink.has_errors());
    }

    /// Exercises `validate_accept_display_device` across input-only, output-only, bidirectional, mnemonic, and disabled devices.
    ///
    /// # Panics
    ///
    /// Panics if any assertion in this test fails.
    #[test]
    fn accept_display_device_checks() {
        let mut interner = SymbolInterner::new();
        let mut symtab = SymbolTable::default();
        let scope = symtab.create_scope(None);
        let sysin = sym(&mut interner, "SYSIN");
        let sysout = sym(&mut interner, "SYSOUT");
        let console = sym(&mut interner, "CONSOLE");
        let mnem_out = sym(&mut interner, "MY-OUT");
        let mnem_plain = sym(&mut interner, "MY-PLAIN");
        let custom_dev = sym(&mut interner, "CUSTOM-DEV");
        let undef_dev = sym(&mut interner, "NO-SUCH-DEV");
        let disabled_dev = sym(&mut interner, "PRINTER");
        symtab.register_device_mnemonic(scope, mnem_out, sysout);
        for candidate in [scope, ScopeId::new(99)] {
            if let Some(sc) = symtab.scope_mut(candidate) {
                let _ignored = sc.device_mnemonics.insert(mnem_plain);
            }
        }
        let mut dialect = DialectConfig::for_dialect(Dialect::Gnu);
        let _ignored = dialect
            .explicit_reserved_words
            .insert(String::from("CUSTOM-DEV"));
        let _ignored = dialect
            .explicit_not_reserved_words
            .insert(String::from("PRINTER"));

        let mut sink = DiagnosticSink::new(WarningPolicy::new(), 100);
        for (dev, dir) in [
            (disabled_dev, DeviceIoDirection::DisplayOutput),
            (disabled_dev, DeviceIoDirection::DisplayOutput),
            (mnem_out, DeviceIoDirection::AcceptInput),
            (mnem_out, DeviceIoDirection::DisplayOutput),
            (sysin, DeviceIoDirection::DisplayOutput),
            (sysin, DeviceIoDirection::AcceptInput),
            (console, DeviceIoDirection::AcceptInput),
            (mnem_plain, DeviceIoDirection::DisplayOutput),
            (custom_dev, DeviceIoDirection::DisplayOutput),
            (undef_dev, DeviceIoDirection::DisplayOutput),
            (undef_dev, DeviceIoDirection::DisplayOutput),
        ] {
            validate_accept_display_device(
                dev,
                dir,
                sp(),
                SpecialNamesCheckEnv {
                    scope,
                    symtab: &symtab,
                    dialect: &dialect,
                    interner: &interner,
                },
                &mut sink,
            );
        }
        assert!(sink.has_errors());
    }
}
