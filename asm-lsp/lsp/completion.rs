//! Context-aware code completion for instructions, registers, directives, and labels,
//! with ISA-grouped ranking and accurate directive/prefix replacement.

use std::collections::{HashMap, HashSet};

use lsp_types::{
    CompletionItem, CompletionItemKind, CompletionItemLabelDetails, CompletionList,
    CompletionParams, CompletionTextEdit, CompletionTriggerKind, Documentation, MarkupContent,
    MarkupKind, Position, Range, TextEdit,
};

use super::{DocumentLabels, byte_to_utf16_col, utf16_col_to_byte};
use crate::{
    Arch, ArchOrAssembler, Assembler, Completable, CompletionItems, Config, Directive, Instruction,
    Register, RegisterType, TreeEntry,
};

// ---------------------------------------------------------------------------
// ISA-based completion ranking & metadata helpers
// ---------------------------------------------------------------------------

fn first_clean_line(text: &str, max_chars: usize) -> Option<String> {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())?
        .replace("**", "")
        .replace('`', "");
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.chars().count() <= max_chars {
        return Some(trimmed.to_string());
    }
    let mut out: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
    while out.ends_with([' ', ',', ';', ':']) {
        out.pop();
    }
    out.push('…');
    Some(out)
}

fn pad_numeric_suffix(label: &str) -> String {
    let lc = label.to_ascii_lowercase();
    let digit_start = lc
        .char_indices()
        .rev()
        .take_while(|&(_, c)| c.is_ascii_digit())
        .last()
        .map(|(idx, _)| idx);
    if let Some(idx) = digit_start
        && idx > 0
        && let Ok(num) = lc[idx..].parse::<u32>()
    {
        return format!("{}{num:03}", &lc[..idx]);
    }
    lc
}

fn x86_isa_tier(isa: Option<&str>) -> (u8, u8) {
    let Some(raw) = isa else {
        return (0, 0);
    };
    let u = raw.trim().to_ascii_uppercase();
    match u.as_str() {
        "" | "BASE" | "I86" | "I186" | "I286" | "I386" | "I486" | "PENTIUM" | "PPRO"
        | "LONGMODE" | "X86" | "X86-64" => (0, 0),
        "LEGACY" | "BASE-LEGACY" | "DECIMAL" => (0, 1),
        "CMOV" | "CMPXCHG8B" | "CMPXCHG16B" | "LAHF-SAHF" | "LAHFSAHF" | "RDTSC" | "RDTSCP"
        | "CPUID" | "MOVBE" | "POPCNT" | "LZCNT" | "BMI" | "BMI1" | "BMI2" | "ADX" | "FSGSBASE"
        | "CLFLUSH" | "CLFLUSHOPT" | "CLWB" | "CLDEMOTE" | "PREFETCH" | "PREFETCHW"
        | "PREFETCHI" | "PREFETCHWT1" | "BASE-EXT" => (1, 0),
        "X87" | "FPU" | "FCMOV" => (2, 0),
        "MMX" | "MMX+" | "PENTIUMMMX" | "FEMMS" | "3DNOW!" | "3DNOW!+" | "3DNOW! GEODE" => (3, 0),
        "SSE" => (4, 0),
        "SSE2" => (5, 0),
        "SSE3" => (6, 0),
        "SSSE3" => (7, 0),
        "SSE4.1" | "SSE4" => (8, 0),
        "SSE4.2" | "SSE4A" => (9, 0),
        "AVX" | "F16C" => (10, 0),
        "FMA" | "FMA3" | "FMA4" => (11, 0),
        "AVX2" => (12, 0),
        "AES" | "VAES" | "PCLMULQDQ" | "VPCLMULQDQ" | "GFNI" | "SHA" | "SHA512" | "SM3" | "SM4"
        | "KEYLOCKER" | "AESKLE" | "WIDEKL" | "RDRAND" | "RDSEED" | "CRYPTO" => (13, 0),
        s if s.starts_with("AVX512")
            || s.starts_with("AVX-512")
            || s.starts_with("AVX10")
            || s.starts_with("AVX-VNNI")
            || s.starts_with("AVX-IFMA")
            || s.starts_with("AVX-NE") =>
        {
            (14, 0)
        }
        s if s.starts_with("AMX") => (15, 0),
        "CET" | "CET-IBT" | "CET-SS" | "MPX" | "WAITPKG" | "SERIALIZE" | "UINTR" | "MOVDIRI"
        | "MOVDIR64B" | "ENQCMD" | "HRESET" | "PTWRITE" | "RDPID" | "TSX" | "RTM" | "HLE"
        | "RAO-INT" | "CMPCCXADD" | "APX" | "USER-MSR" | "TBM" | "XOP" | "RDPMC" | "RDPRU" => {
            (16, 0)
        }
        "SYSTEM" | "VMX" | "SGX" | "SMX" | "TDX" | "FRED" | "LKGS" | "INVPCID" | "PKU"
        | "XSAVE" | "XSAVEOPT" | "XSAVEC" | "XSAVES" | "MONITOR" | "MONITORX" | "PBNDKB"
        | "CLZERO" | "MCOMMIT" => (17, 0),
        _ => (18, 0),
    }
}

fn riscv_single_ext_tier(ext: &str) -> u8 {
    let tok = ext
        .split([',', ' '])
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_uppercase();
    match tok.as_str() {
        "" | "I" | "RV32I" | "RV64I" | "E" => 0,
        "M" | "ZMMUL" => 1,
        "A" | "ZALRSC" | "ZAAMO" | "ZACAS" | "ZABHA" => 2,
        "ZICSR" | "ZIFENCEI" | "ZICNTR" | "ZIHPM" => 3,
        "F" | "ZFA" | "ZFINX" => 4,
        "D" | "ZDINX" => 5,
        "C" => 6,
        s if s.starts_with("ZC") => 6,
        "B" | "ZBA" | "ZBB" | "ZBC" | "ZBS" => 7,
        "Q" | "ZFH" | "ZFHMIN" | "ZFBFMIN" | "ZHINX" | "ZHINXMIN" => 8,
        "V" => 9,
        s if s.starts_with("ZV") => 9,
        s if s.starts_with("ZK") || s.starts_with("ZBK") => 10,
        s if s.starts_with("ZI") || s.starts_with("ZA") || s.starts_with("ZT") => 11,
        "H" | "N" => 12,
        s if s.starts_with("SM") || s.starts_with("SS") || s.starts_with("SD") || s == "SVINVAL" => {
            12
        }
        s if s.starts_with('X') => 14,
        _ => 13,
    }
}

fn riscv_isa_tier(isa: Option<&str>) -> (u8, u8) {
    let Some(raw) = isa else {
        return (13, 0);
    };
    // `A / B` means available under either extension -> use the most foundational (min) tier.
    // `A + B` means requires both -> use the higher (max) tier among requirements.
    let mut best = u8::MAX;
    for alt in raw.split('/') {
        let mut req_tier = 0u8;
        let mut any_part = false;
        for part in alt.split('+') {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            any_part = true;
            req_tier = req_tier.max(riscv_single_ext_tier(trimmed));
        }
        if any_part {
            best = best.min(req_tier);
        }
    }
    (if best == u8::MAX { 13 } else { best }, 0)
}

fn arm64_isa_tier(isa: Option<&str>) -> (u8, u8) {
    match isa.map(|s| s.trim().to_ascii_uppercase()).as_deref() {
        Some("A64") | None => (0, 0),
        Some("SYSTEM") => (1, 0),
        Some("FP" | "FLOAT") => (2, 0),
        Some("NEON" | "ADVSIMD") => (3, 0),
        Some("CRYPTO") => (4, 0),
        Some("SVE") => (5, 0),
        Some("SVE2") => (6, 0),
        Some("SME" | "MORTLACH") => (7, 0),
        Some("SME2" | "MORTLACH2") => (8, 0),
        Some(_) => (9, 0),
    }
}

fn arm32_isa_tier(isa: Option<&str>) -> (u8, u8) {
    match isa.map(|s| s.trim().to_ascii_uppercase()).as_deref() {
        Some("A32/T32" | "A32" | "T32" | "GENERAL") | None => (0, 0),
        Some("SYSTEM") => (1, 0),
        Some("VFP/NEON" | "FPSIMD" | "FP" | "NEON") => (2, 0),
        Some("CRYPTO") => (3, 0),
        Some(_) => (4, 0),
    }
}

/// Computes a deterministic `sortText` for an instruction, grouping by ISA tier.
///
/// Base/core instructions sort first, followed by extensions/FP/SIMD/Vector/specialized,
/// and alphabetically within each ISA group.
#[must_use]
pub fn instruction_sort_text(instr: &Instruction, label: &str) -> String {
    let (tier, sub) = match instr.arch {
        Arch::X86 | Arch::X86_64 | Arch::X86_AND_X86_64 => x86_isa_tier(instr.isa.as_deref()),
        Arch::RISCV => riscv_isa_tier(instr.isa.as_deref()),
        Arch::ARM64 => arm64_isa_tier(instr.isa.as_deref()),
        Arch::ARM => arm32_isa_tier(instr.isa.as_deref()),
        _ => (0, 0),
    };
    format!("{tier:02}_{sub:02}_{}", label.to_ascii_lowercase())
}

#[must_use]
pub fn instruction_label_description(instr: &Instruction) -> Option<String> {
    instr.isa.clone()
}

#[must_use]
pub fn instruction_short_detail(instr: &Instruction) -> Option<String> {
    first_clean_line(&instr.summary, 80)
}

#[must_use]
pub fn register_sort_text(reg: &Register, label: &str) -> String {
    let tier: u8 = match reg.reg_type {
        Some(RegisterType::GeneralPurpose | RegisterType::Pointer) => 0,
        Some(RegisterType::Flag | RegisterType::Segment) => 1,
        Some(RegisterType::FloatingPoint) => 2,
        Some(RegisterType::SpecialPurpose) => 3,
        Some(
            RegisterType::Control
            | RegisterType::ExtendedControl
            | RegisterType::ProtectedMode
            | RegisterType::Debug
            | RegisterType::MSR
            | RegisterType::Test,
        ) => 4,
        None => 5,
    };
    format!("{tier:02}_{}", pad_numeric_suffix(label))
}

#[must_use]
pub fn register_label_description(reg: &Register) -> Option<String> {
    let ty = match reg.reg_type {
        Some(RegisterType::GeneralPurpose) => Some("GPR"),
        Some(RegisterType::Pointer) => Some("Ptr"),
        Some(RegisterType::Segment) => Some("Seg"),
        Some(RegisterType::Flag) => Some("Flag"),
        Some(RegisterType::FloatingPoint) => Some("FP/SIMD"),
        Some(RegisterType::SpecialPurpose) => Some("Vec/Spec"),
        Some(RegisterType::Control | RegisterType::ExtendedControl) => Some("Ctrl/Sys"),
        Some(RegisterType::MSR) => Some("MSR"),
        Some(RegisterType::Debug) => Some("Debug"),
        Some(RegisterType::ProtectedMode) => Some("Prot"),
        Some(RegisterType::Test) => Some("Test"),
        None => None,
    };
    match (ty, reg.width) {
        (Some(t), Some(w)) => Some(format!("{t} ({w})")),
        (Some(t), None) => Some(t.to_string()),
        (None, Some(w)) => Some(w.to_string()),
        (None, None) => None,
    }
}

#[must_use]
pub fn register_short_detail(reg: &Register) -> Option<String> {
    reg.description
        .as_deref()
        .and_then(|d| first_clean_line(d, 80))
}

fn is_common_gas_directive(name: &str) -> bool {
    matches!(
        name,
        ".text"
            | ".data"
            | ".bss"
            | ".section"
            | ".pushsection"
            | ".popsection"
            | ".previous"
            | ".subsection"
            | ".globl"
            | ".global"
            | ".local"
            | ".weak"
            | ".weakref"
            | ".extern"
            | ".hidden"
            | ".protected"
            | ".align"
            | ".balign"
            | ".balignw"
            | ".balignl"
            | ".p2align"
            | ".p2alignw"
            | ".p2alignl"
            | ".byte"
            | ".short"
            | ".hword"
            | ".word"
            | ".long"
            | ".int"
            | ".quad"
            | ".octa"
            | ".2byte"
            | ".4byte"
            | ".8byte"
            | ".float"
            | ".single"
            | ".double"
            | ".ascii"
            | ".asciz"
            | ".string"
            | ".zero"
            | ".space"
            | ".skip"
            | ".fill"
            | ".incbin"
            | ".include"
            | ".equ"
            | ".equiv"
            | ".eqv"
            | ".set"
            | ".macro"
            | ".endm"
            | ".exitm"
            | ".rept"
            | ".irp"
            | ".irpc"
            | ".endr"
            | ".if"
            | ".ifdef"
            | ".ifndef"
            | ".ifeq"
            | ".ifne"
            | ".ifgt"
            | ".ifge"
            | ".iflt"
            | ".ifle"
            | ".else"
            | ".elseif"
            | ".endif"
            | ".type"
            | ".size"
            | ".comm"
            | ".lcomm"
            | ".org"
            | ".file"
            | ".ident"
            | ".uleb128"
            | ".sleb128"
            | ".error"
            | ".warning"
            | ".option"
            | ".insn"
            | ".attribute"
            | ".arch"
            | ".arch_extension"
            | ".cpu"
            | ".fpu"
            | ".code16"
            | ".code32"
            | ".code64"
            | ".intel_syntax"
            | ".att_syntax"
            | ".arm"
            | ".thumb"
            | ".thumb_func"
            | ".syntax"
            | ".ltorg"
            | ".pool"
    )
}

#[must_use]
pub fn directive_sort_text(dir: &Directive, label: &str) -> String {
    let lc = label.to_ascii_lowercase();
    let tier: u8 = if dir.deprecated {
        4
    } else if lc.starts_with(".cfi_") || lc.starts_with(".loc") {
        2
    } else if lc.starts_with(".stab")
        || matches!(
            lc.as_str(),
            ".def"
                | ".endef"
                | ".scl"
                | ".val"
                | ".dim"
                | ".tag"
                | ".ln"
                | ".desc"
                | ".lsym"
                | ".vtable_entry"
                | ".vtable_inherit"
        )
    {
        3
    } else {
        u8::from(!(dir.assembler == Assembler::Gas && is_common_gas_directive(&lc)))
    };
    format!("{tier:02}_{lc}")
}

#[must_use]
pub fn directive_label_description(dir: &Directive) -> Option<String> {
    if dir.deprecated {
        Some("deprecated".to_string())
    } else if dir.name.starts_with(".cfi_") {
        Some("CFI".to_string())
    } else {
        Some(dir.assembler.to_string())
    }
}

#[must_use]
pub fn directive_short_detail(dir: &Directive) -> Option<String> {
    dir.signatures
        .first()
        .map(|s| s.replace(['*', '`'], ""))
        .or_else(|| first_clean_line(&dir.description, 80))
}

// ---------------------------------------------------------------------------
// Precomputed completion list generation
// ---------------------------------------------------------------------------

/// Given a `NameTo_SomeItem_` map, returns a pre-sorted `Vec<(U, CompletionItem)>`
/// for the items contained within the map.
#[must_use]
pub fn get_completes<T: Completable, U: ArchOrAssembler>(
    map: &HashMap<(U, String), T>,
    kind: Option<CompletionItemKind>,
) -> Vec<(U, CompletionItem)> {
    let mut items: Vec<(U, CompletionItem)> = map
        .iter()
        .map(|((arch_or_asm, name), item_info)| {
            let value = item_info.to_string();
            let sort_text = Some(item_info.sort_text(name));
            let label_details = item_info.label_description().map(|description| {
                CompletionItemLabelDetails {
                    detail: None,
                    description: Some(description),
                }
            });
            let detail = item_info.short_detail();

            (
                *arch_or_asm,
                CompletionItem {
                    label: (*name).clone(),
                    label_details,
                    kind,
                    detail,
                    documentation: Some(Documentation::MarkupContent(MarkupContent {
                        kind: MarkupKind::Markdown,
                        value,
                    })),
                    sort_text,
                    ..Default::default()
                },
            )
        })
        .collect();

    items.sort_by(|(_, a), (_, b)| {
        a.sort_text
            .as_deref()
            .unwrap_or(&a.label)
            .cmp(b.sort_text.as_deref().unwrap_or(&b.label))
            .then_with(|| a.label.cmp(&b.label))
    });
    items
}

fn with_text_edit(mut item: CompletionItem, range: Range) -> CompletionItem {
    item.text_edit = Some(CompletionTextEdit::Edit(TextEdit {
        range,
        new_text: item.label.clone(),
    }));
    item
}

/// Filter out duplicate completion suggestions, those disallowed by `config`,
/// and (when `prefix` is non-empty) those not starting with `prefix` (case-insensitive).
fn filtered_comp_list_arch(
    comps: &[(Arch, CompletionItem)],
    config: &Config,
    prefix: &str,
    edit_range: Option<Range>,
) -> Vec<CompletionItem> {
    let mut seen = HashSet::new();
    let prefix_lc = prefix.to_ascii_lowercase();
    let stripped_sigil = prefix_lc.strip_prefix('%');
    let has_sigil = stripped_sigil.is_some();

    comps
        .iter()
        .filter(|(arch, comp_item)| {
            if !config.is_isa_enabled(*arch) {
                return false;
            }
            if !prefix_lc.is_empty() {
                let lbl_lc = comp_item.label.to_ascii_lowercase();
                let direct_match = lbl_lc.starts_with(&prefix_lc);
                let sigil_match = stripped_sigil
                    .is_some_and(|rest| !lbl_lc.starts_with('%') && lbl_lc.starts_with(rest));
                if !direct_match && !sigil_match {
                    return false;
                }
            }
            seen.insert(comp_item.label.as_str())
        })
        .map(|(_, comp_item)| {
            let item = comp_item.clone();
            if let Some(mut range) = edit_range {
                // If user typed `%ra` and register label is `rax` (without `%`), keep `%` intact
                if has_sigil
                    && !item.label.starts_with('%')
                    && range.start.character < range.end.character
                {
                    range.start.character += 1;
                }
                with_text_edit(item, range)
            } else {
                item
            }
        })
        .collect()
}

/// Filter out duplicate directive completion suggestions and those disallowed by `config`.
/// `required_leading` optionally requires completion labels to start with a character (e.g. `.` or `%`).
fn filtered_comp_list_assem(
    comps: &[(Assembler, CompletionItem)],
    config: &Config,
    required_leading: Option<char>,
    prefix: &str,
    edit_range: Option<Range>,
) -> Vec<CompletionItem> {
    let mut seen = HashSet::new();
    let prefix_lc = prefix.to_ascii_lowercase();

    comps
        .iter()
        .filter(|(assem, comp_item)| {
            if !config.is_assembler_enabled(*assem) {
                return false;
            }
            if let Some(c) = required_leading
                && !comp_item.label.starts_with(c)
            {
                return false;
            }
            if !prefix_lc.is_empty() && !comp_item.label.to_ascii_lowercase().starts_with(&prefix_lc)
            {
                return false;
            }
            seen.insert(comp_item.label.as_str())
        })
        .map(|(_, comp_item)| {
            let item = comp_item.clone();
            if let Some(range) = edit_range {
                with_text_edit(item, range)
            } else {
                item
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Line / statement context analysis
// ---------------------------------------------------------------------------

const fn is_completion_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '%')
}

struct LineContext<'a> {
    token: &'a str,
    is_head: bool,
    head_token: &'a str,
    edit_range: Range,
}

fn analyze_line_context<'a>(
    line: &'a str,
    cursor_line: u32,
    cursor_utf16: usize,
    config: &Config,
) -> Option<LineContext<'a>> {
    let cursor_byte = utf16_col_to_byte(line, cursor_utf16);
    let before = &line[..cursor_byte];

    let semicolon_is_comment = matches!(
        config.assembler,
        Assembler::Nasm | Assembler::Masm | Assembler::Fasm | Assembler::Avr
    ) || config.instruction_set == Arch::Avr;
    let hash_is_comment = config.assembler == Assembler::Gas
        && !matches!(config.instruction_set, Arch::ARM | Arch::ARM64);

    // Track string literals, block comments, line comments, and `;` statement boundaries
    let bytes = before.as_bytes();
    let mut i = 0;
    let mut in_string = false;
    let mut in_block_comment = false;
    let mut stmt_start_byte = 0;

    while i < bytes.len() {
        let b = bytes[i];
        if in_block_comment {
            if b == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                in_block_comment = false;
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if in_string {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' => {
                in_string = true;
                i += 1;
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'/' => return None,
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                in_block_comment = true;
                i += 2;
            }
            b';' => {
                if semicolon_is_comment {
                    return None;
                }
                stmt_start_byte = i + 1;
                i += 1;
            }
            b'#' if hash_is_comment => return None,
            _ => i += 1,
        }
    }
    if in_string || in_block_comment {
        return None;
    }

    // Strip any leading labels (`label:` / `.L0:` / `1:`) from the current sub-statement
    let mut stmt_offset = stmt_start_byte;
    loop {
        let rest = &before[stmt_offset..];
        let trimmed_start = rest.len() - rest.trim_start().len();
        let trimmed = &rest[trimmed_start..];
        if let Some(colon_pos) = trimmed.find(':') {
            let label_part = &trimmed[..colon_pos];
            if !label_part.is_empty()
                && label_part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '$'))
            {
                stmt_offset += trimmed_start + colon_pos + 1;
                continue;
            }
        }
        break;
    }

    let stmt = &before[stmt_offset..];

    // Scan backwards from cursor to find the active token
    let token_start_in_stmt = stmt
        .char_indices()
        .rev()
        .take_while(|&(_, c)| is_completion_token_char(c))
        .last()
        .map_or(stmt.len(), |(idx, _)| idx);

    let token = &stmt[token_start_in_stmt..];
    let prefix_before = stmt[..token_start_in_stmt].trim();
    let is_head = prefix_before.is_empty();
    let head_token = if is_head {
        token
    } else {
        prefix_before.split_whitespace().next().unwrap_or_default()
    };

    let token_start_byte = stmt_offset + token_start_in_stmt;
    let edit_range = Range {
        start: Position {
            line: cursor_line,
            character: byte_to_utf16_col(line, token_start_byte),
        },
        end: Position {
            line: cursor_line,
            character: byte_to_utf16_col(line, cursor_byte),
        },
    };

    Some(LineContext {
        token,
        is_head,
        head_token,
        edit_range,
    })
}

fn collect_label_completions(
    curr_doc: &str,
    cursor_pos: Position,
    config: &Config,
    prefix: &str,
    edit_range: Range,
) -> Vec<CompletionItem> {
    let doc_labels = DocumentLabels::analyze(curr_doc, config, |_| false);
    let prefix_lc = prefix.to_ascii_lowercase();

    let mut seen_named: HashSet<&str> = HashSet::new();
    let mut numeric_before: HashMap<&str, u32> = HashMap::new();
    let mut numeric_after: HashMap<&str, u32> = HashMap::new();
    let mut items = Vec::new();

    for def in &doc_labels.defs {
        if def.is_numeric {
            if def.range.start < cursor_pos {
                numeric_before.insert(def.name.as_str(), def.line);
            } else if def.range.start > cursor_pos {
                numeric_after.entry(def.name.as_str()).or_insert(def.line);
            }
            continue;
        }
        if !seen_named.insert(def.name.as_str()) {
            continue;
        }
        if !prefix_lc.is_empty() && !def.name.to_ascii_lowercase().starts_with(&prefix_lc) {
            continue;
        }
        let description = if def.is_data {
            "data label"
        } else if def.is_local {
            "local label"
        } else {
            "label"
        };
        let detail = def
            .data_preview
            .clone()
            .or_else(|| Some(format!("line {}", def.line + 1)));
        let item = CompletionItem {
            label: def.name.clone(),
            kind: Some(CompletionItemKind::VARIABLE),
            detail,
            sort_text: Some(format!("05_{}", def.name.to_ascii_lowercase())),
            label_details: Some(CompletionItemLabelDetails {
                detail: None,
                description: Some(description.to_string()),
            }),
            ..Default::default()
        };
        items.push(with_text_edit(item, edit_range));
    }

    // Suggest directional `Nb` / `Nf` completions for numeric local labels visible from cursor
    for (dir_map, suffix, desc) in [
        (&numeric_before, 'b', "local label (backward)"),
        (&numeric_after, 'f', "local label (forward)"),
    ] {
        for (&digits, &line) in dir_map {
            let label = format!("{digits}{suffix}");
            if !prefix_lc.is_empty() && !label.starts_with(&prefix_lc) {
                continue;
            }
            let item = CompletionItem {
                label: label.clone(),
                kind: Some(CompletionItemKind::VARIABLE),
                detail: Some(format!("line {}", line + 1)),
                sort_text: Some(format!("05_{label}")),
                label_details: Some(CompletionItemLabelDetails {
                    detail: None,
                    description: Some(desc.to_string()),
                }),
                ..Default::default()
            };
            items.push(with_text_edit(item, edit_range));
        }
    }

    items.sort_by(|a, b| a.label.cmp(&b.label));
    items
}

pub fn get_comp_resp(
    curr_doc: &str,
    _tree_entry: &mut TreeEntry,
    params: &CompletionParams,
    config: &Config,
    completion_items: &CompletionItems,
) -> Option<CompletionList> {
    let cursor_line = params.text_document_position.position.line as usize;
    let cursor_char = params.text_document_position.position.character as usize;

    let line = curr_doc.lines().nth(cursor_line).unwrap_or("");
    let ctx = analyze_line_context(line, cursor_line as u32, cursor_char, config)?;

    let trigger_char = params
        .context
        .as_ref()
        .filter(|c| c.trigger_kind == CompletionTriggerKind::TRIGGER_CHARACTER)
        .and_then(|c| c.trigger_character.as_deref());

    // 1. Dot-prefixed assembler directive at statement head (e.g. `.`, `.inc`, `.incbin`, `.2byte`, `.ALLOC`)
    if ctx.is_head && ctx.token.starts_with('.') {
        let items = filtered_comp_list_assem(
            &completion_items.directives,
            config,
            Some('.'),
            ctx.token,
            Some(ctx.edit_range),
        );
        if !items.is_empty() {
            return Some(CompletionList {
                is_incomplete: true,
                items,
            });
        }
        return None;
    }

    // 2. Percent-prefixed directive at statement head (e.g. NASM `%define`, `%include`)
    if ctx.is_head && ctx.token.starts_with('%') {
        let items = filtered_comp_list_assem(
            &completion_items.directives,
            config,
            Some('%'),
            ctx.token,
            Some(ctx.edit_range),
        );
        if !items.is_empty() {
            return Some(CompletionList {
                is_incomplete: true,
                items,
            });
        }
        return None;
    }

    // 3. Explicit register sigil (`%` in x86/x86-64 GAS) in operand position
    if !ctx.is_head && (ctx.token.starts_with('%') || trigger_char == Some("%")) {
        let items = filtered_comp_list_arch(
            &completion_items.registers,
            config,
            ctx.token,
            Some(ctx.edit_range),
        );
        if !items.is_empty() {
            return Some(CompletionList {
                is_incomplete: true,
                items,
            });
        }
    }

    // 4. Statement head: instructions (including dotted mnemonics like `fmv.s`, `b.eq`) + directives
    if ctx.is_head {
        let mut items = filtered_comp_list_arch(
            &completion_items.instructions,
            config,
            ctx.token,
            Some(ctx.edit_range),
        );
        items.append(&mut filtered_comp_list_assem(
            &completion_items.directives,
            config,
            None,
            ctx.token,
            Some(ctx.edit_range),
        ));
        if !items.is_empty() {
            return Some(CompletionList {
                is_incomplete: true,
                items,
            });
        }
        return None;
    }

    // 5. Operand position: registers (for instructions) + document labels
    let mut items = if ctx.head_token.starts_with('.') || ctx.head_token.starts_with('%') {
        Vec::new()
    } else {
        filtered_comp_list_arch(
            &completion_items.registers,
            config,
            ctx.token,
            Some(ctx.edit_range),
        )
    };

    items.extend(collect_label_completions(
        curr_doc,
        params.text_document_position.position,
        config,
        ctx.token,
        ctx.edit_range,
    ));

    if !items.is_empty() {
        return Some(CompletionList {
            is_incomplete: true,
            items,
        });
    }

    None
}
