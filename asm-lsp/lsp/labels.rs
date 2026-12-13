//! Unified assembly label analysis and indexing built directly on top of the
//! preprocessed token stream (`PreprocessedDoc`).
//!
//! Recognizes colon labels, scoped `.local` labels, directional numeric labels
//! (`1:`/`1f`/`1b`), `.comm`/`.lcomm`, Intel colon-less data/`proc` labels,
//! macro-generated labels (e.g. `SYM_FUNC_START(foo)`), relocations, and external
//! branch/call targets — serving semantic tokens, navigation, hover, completion,
//! highlight, and rename from a single cached index.

use std::collections::{HashMap, HashSet};

use lsp_types::{
    Position, Range, SemanticToken, SemanticTokenModifier, SemanticTokenType, SemanticTokensLegend,
};

use super::{
    hit_at_position, is_arm_cond,
    preprocessor::{
        MacroOrigin, PreprocessedDoc,
        expander::{ExpToken, format_tokens},
        lexer::PPTokenKind,
    },
};
use crate::{Assembler, Config, NameToRegisterMap};

/// Semantic token legend advertised by `asm-lsp`.
///
/// - `0` (`function`): assembly label definitions (`declaration`) and references.
/// - `1` (`macro`): C preprocessor macro definitions (`declaration`) and references.
#[must_use]
pub fn semantic_tokens_legend() -> SemanticTokensLegend {
    SemanticTokensLegend {
        token_types: vec![SemanticTokenType::FUNCTION, SemanticTokenType::MACRO],
        token_modifiers: vec![SemanticTokenModifier::DECLARATION],
    }
}

const TOKEN_TYPE_LABEL: u32 = 0;
const TOKEN_TYPE_MACRO: u32 = 1;
const TOKEN_MOD_DECLARATION: u32 = 1 << 0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LabelDefKind {
    /// Standard colon-terminated label (`foo:`, `.L0:`, `1:`, `foo::`).
    Colon,
    /// BSS symbol defined via `.comm` or `.lcomm`.
    Common,
    /// Intel/NASM/MASM/FASM colon-less label before a data or `proc` directive.
    DataLabel,
}

#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelDef {
    pub name: String,
    /// UTF-16 LSP range covering just the label name (excluding trailing `:`).
    pub range: Range,
    /// UTF-16 LSP range covering the full label definition (including `:` if present).
    pub full_range: Range,
    pub line: u32,
    pub is_local: bool,
    pub is_numeric: bool,
    pub is_data: bool,
    /// True if the label name was synthesized inside a macro body rather than written
    /// directly in the document (or passed verbatim as a macro argument).
    pub is_synthesized: bool,
    /// Raw data directive text immediately following this label (for data-label hover/completion).
    pub data_preview: Option<String>,
    pub kind: LabelDefKind,
    /// Index of the enclosing non-local label definition (for scoping duplicate local `.labels`).
    parent_def: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LabelRefKind {
    /// Reference resolved to `DocumentLabels::defs[idx]`.
    Defined(usize),
    /// External/cross-file symbol in a branch/call instruction or symbol directive.
    External,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelRef {
    pub name: String,
    /// UTF-16 LSP range covering the referenced symbol name.
    pub range: Range,
    pub kind: LabelRefKind,
    /// True if this reference token was synthesized inside a macro body.
    pub is_synthesized: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LabelHit {
    Def(usize),
    Ref(usize),
}

/// Complete label index for a single assembly document.
#[derive(Debug, Default)]
pub struct DocumentLabels {
    pub defs: Vec<LabelDef>,
    pub refs: Vec<LabelRef>,
}

// ---------------------------------------------------------------------------
// Preprocessed token stream -> Assembly statement builder
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AsmTokKind {
    Ident,
    Percent,
    Attribute,
    Reloc,
    Colon,
    Comma,
    Semicolon,
    Other,
}

#[derive(Debug, Clone)]
struct AsmToken {
    kind: AsmTokKind,
    text: String,
    range: Range,
    is_synthesized: bool,
    /// Index range `[start_exp..end_exp)` into the parent `ExpandedLine::tokens`.
    exp_start: usize,
    exp_end: usize,
}

struct AsmStatement {
    tokens: Vec<AsmToken>,
    /// Index into `PreprocessedDoc::expanded_lines`.
    exp_line_idx: usize,
    /// True when no token in this statement came from macro expansion.
    all_raw: bool,
}

const fn is_asm_ident_punct(text: &str) -> bool {
    matches!(text.as_bytes(), b"." | b"$" | b"?")
}

fn can_join_into_asm_ident(tok: &ExpToken) -> bool {
    matches!(tok.kind, PPTokenKind::Ident | PPTokenKind::Number)
        || (tok.kind == PPTokenKind::Punct && is_asm_ident_punct(&tok.text))
}

/// Converts a preprocessed `ExpandedLine` into one or more assembly statements (splitting on `;`
/// and on unclosed-call line boundaries) while fusing adjacent assembly identifier pieces such
/// as `.Ldone`, `b.eq`, `$buf`, `%rax`, `@PLT`, and `:lo12:`.
fn build_statements(prep: &PreprocessedDoc) -> Vec<AsmStatement> {
    let mut statements = Vec::new();

    for (exp_line_idx, exp_line) in prep.expanded_lines.iter().enumerate() {
        let toks = &exp_line.tokens;
        let mut line_asm: Vec<AsmToken> = Vec::with_capacity(toks.len());
        let mut i = 0usize;

        while i < toks.len() {
            let t = &toks[i];

            if t.kind == PPTokenKind::Punct
                && let Some(kind) = match t.text.as_ref() {
                    ";" => Some(AsmTokKind::Semicolon),
                    ":" => Some(AsmTokKind::Colon),
                    "," => Some(AsmTokKind::Comma),
                    _ => None,
                }
            {
                line_asm.push(AsmToken {
                    kind,
                    text: t.text.to_string(),
                    range: t.origin_range,
                    is_synthesized: t.is_synthesized,
                    exp_start: i,
                    exp_end: i + 1,
                });
                i += 1;
                continue;
            }

            // Fused tokens: `@attribute`, `%register/%hi/%define`, or assembly identifier
            let fused_kind = if t.kind == PPTokenKind::Punct && t.text.as_ref() == "@" {
                Some(AsmTokKind::Attribute)
            } else if t.kind == PPTokenKind::Punct
                && t.text.as_ref() == "%"
                && toks.get(i + 1).is_some_and(|next| {
                    !next.leading_space
                        && matches!(next.kind, PPTokenKind::Ident | PPTokenKind::Number)
                        && next.origin_range.start.line == t.origin_range.start.line
                })
            {
                Some(AsmTokKind::Percent)
            } else if can_join_into_asm_ident(t) {
                Some(AsmTokKind::Ident)
            } else {
                None
            };

            if let Some(kind) = fused_kind {
                let start_i = i;
                let mut text = t.text.to_string();
                let mut range = t.origin_range;
                let mut synth = t.is_synthesized;
                i += 1;
                while i < toks.len()
                    && !toks[i].leading_space
                    && can_join_into_asm_ident(&toks[i])
                    && toks[i].origin_range.start.line == range.start.line
                {
                    text.push_str(&toks[i].text);
                    range.end = range.end.max(toks[i].origin_range.end);
                    synth |= toks[i].is_synthesized;
                    i += 1;
                }
                line_asm.push(AsmToken {
                    kind,
                    text,
                    range,
                    is_synthesized: synth,
                    exp_start: start_i,
                    exp_end: i,
                });
                continue;
            }

            // Other punctuator / string / char literal
            line_asm.push(AsmToken {
                kind: AsmTokKind::Other,
                text: t.text.to_string(),
                range: t.origin_range,
                is_synthesized: t.is_synthesized,
                exp_start: i,
                exp_end: i + 1,
            });
            i += 1;
        }

        // Mark ARM64 relocation operators sandwiched between adjacent colons (`:lo12:`, `:pg_hi21:`)
        for idx in 1..line_asm.len().saturating_sub(1) {
            if line_asm[idx].kind == AsmTokKind::Ident
                && line_asm[idx - 1].kind == AsmTokKind::Colon
                && line_asm[idx + 1].kind == AsmTokKind::Colon
                && line_asm[idx - 1].range.end == line_asm[idx].range.start
                && line_asm[idx].range.end == line_asm[idx + 1].range.start
            {
                line_asm[idx].kind = AsmTokKind::Reloc;
            }
        }

        // Split on `;` and on physical line jumps between non-synthesized tokens (e.g. unclosed `(`)
        let mut stmt_start = 0usize;
        for idx in 0..=line_asm.len() {
            let is_semi = idx < line_asm.len() && line_asm[idx].kind == AsmTokKind::Semicolon;
            let is_line_break = idx < line_asm.len()
                && idx > stmt_start
                && !line_asm[idx].is_synthesized
                && !line_asm[idx - 1].is_synthesized
                && line_asm[idx].range.start.line != line_asm[idx - 1].range.start.line;

            if idx == line_asm.len() || is_semi || is_line_break {
                if idx > stmt_start {
                    let slice = line_asm[stmt_start..idx].to_vec();
                    let all_raw = slice.iter().all(|t| !t.is_synthesized);
                    statements.push(AsmStatement {
                        tokens: slice,
                        exp_line_idx,
                        all_raw,
                    });
                }
                stmt_start = if is_semi { idx + 1 } else { idx };
            }
        }
    }

    statements
}

/// Extracts clean text for a statement's body (for data-label hover/completion preview).
fn extract_stmt_body(
    stmt: &AsmStatement,
    first_tok_idx: usize,
    raw_text: &str,
    prep: &PreprocessedDoc,
) -> String {
    if first_tok_idx >= stmt.tokens.len() {
        return String::new();
    }
    let exp_line = &prep.expanded_lines[stmt.exp_line_idx];
    let first = &stmt.tokens[first_tok_idx];
    let last = stmt.tokens.last().unwrap();

    if stmt.all_raw
        && first.range.start.line == last.range.end.line
        && let Some(raw_line) = prep.line_index.line_text(raw_text, first.range.start.line)
    {
        let start_b = prep.line_index.line_col_to_byte(raw_text, first.range.start);
        let end_b = prep.line_index.line_col_to_byte(raw_text, last.range.end);
        if start_b <= end_b {
            return raw_line[start_b..end_b].trim().to_string();
        }
    }

    format_tokens(&exp_line.tokens[first.exp_start..last.exp_end])
}

// ---------------------------------------------------------------------------
// Assembly keyword classifiers
// ---------------------------------------------------------------------------

fn is_data_directive(head: &str) -> bool {
    matches!(
        head.to_ascii_lowercase().as_str(),
        ".ascii"
            | ".asciz"
            | ".string"
            | ".string8"
            | ".string16"
            | ".string32"
            | ".string64"
            | ".byte"
            | ".2byte"
            | ".4byte"
            | ".8byte"
            | ".value"
            | ".half"
            | ".short"
            | ".hword"
            | ".word"
            | ".int"
            | ".long"
            | ".quad"
            | ".xword"
            | ".dword"
            | ".octa"
            | ".float"
            | ".single"
            | ".double"
            | ".tfloat"
            | ".uleb128"
            | ".sleb128"
            | ".zero"
            | ".space"
            | ".skip"
            | ".fill"
            | ".incbin"
            | "db"
            | "dw"
            | "dd"
            | "dq"
            | "dt"
            | "do"
            | "dy"
            | "dz"
            | "resb"
            | "resw"
            | "resd"
            | "resq"
            | "rest"
            | "reso"
            | "resy"
            | "resz"
            | "rb"
            | "rw"
            | "rd"
            | "rq"
            | "dcb"
            | "dcw"
            | "dcd"
            | "dcq"
    )
}

fn is_intel_colonless_label_directive(kw: &str) -> bool {
    is_data_directive(kw) || kw.eq_ignore_ascii_case("proc")
}

fn is_branch_or_call_mnemonic(head: &str) -> bool {
    let lc = head.to_ascii_lowercase();
    let base = lc
        .strip_suffix(".w")
        .or_else(|| lc.strip_suffix(".n"))
        .unwrap_or(&lc);

    let no_l = base.strip_prefix('l').unwrap_or(base);
    if matches!(no_l, "jmp" | "call")
        || matches!(no_l.strip_suffix(['w', 'l', 'q']), Some("jmp" | "call"))
        || matches!(base, "loop")
        || matches!(base.strip_suffix(['w', 'l', 'q']), Some("loop"))
    {
        return true;
    }

    if matches!(
        base,
        // x86 / x86-64 conditional jumps & loops
        "je" | "jne" | "jz" | "jnz" | "jg" | "jge" | "jl" | "jle"
            | "ja" | "jae" | "jb" | "jbe" | "jc" | "jnc" | "jo" | "jno"
            | "js" | "jns" | "jp" | "jpe" | "jnp" | "jpo"
            | "jna" | "jnae" | "jnb" | "jnbe" | "jng" | "jnge" | "jnl" | "jnle"
            | "jcxz" | "jecxz" | "jrcxz"
            | "loope" | "loopz" | "loopne" | "loopnz"
            // RISC-V (`beq`/`bne`/`blt`/`bge`/`bgt`/`ble` also matched by `b<cond>` below)
            | "j" | "jal" | "tail"
            | "beqi" | "bnei" | "bltu" | "bgeu" | "bgtu" | "bleu"
            | "beqz" | "bnez" | "blez" | "bgez" | "bltz" | "bgtz"
            | "c.j" | "c.jal" | "c.beqz" | "c.bnez"
            // ARM / ARM64
            | "b" | "bl" | "bc" | "cbz" | "cbnz" | "tbz" | "tbnz"
            // AVR
            | "rjmp" | "rcall" | "brbs" | "brbc" | "breq" | "brne" | "brcs" | "brcc"
            | "brsh" | "brlo" | "brmi" | "brpl" | "brge" | "brlt" | "brhs" | "brhc"
            | "brts" | "brtc" | "brvs" | "brvc" | "brie" | "brid"
    ) {
        return true;
    }

    if let Some(cond) = base.strip_prefix("b.").or_else(|| base.strip_prefix("bc."))
        && is_arm_cond(cond)
    {
        return true;
    }

    if let Some(cond) = base.strip_prefix("bl").or_else(|| base.strip_prefix('b'))
        && cond.len() == 2
        && is_arm_cond(cond)
    {
        return true;
    }

    false
}

fn symbol_directive_arity(head: &str) -> Option<usize> {
    match head.to_ascii_lowercase().as_str() {
        ".globl" | ".global" | ".extern" | ".local" | ".weak" | ".hidden" | ".protected"
        | ".internal" | "global" | "extern" | "public" | "extrn" | "export" | "import"
        | "entry" => Some(usize::MAX),
        ".type" | ".size" | ".thumb_func" | ".func" => Some(1),
        _ => None,
    }
}

fn is_operand_modifier(word: &str) -> bool {
    matches!(
        word.to_ascii_lowercase().as_str(),
        "byte"
            | "word"
            | "dword"
            | "qword"
            | "tword"
            | "tbyte"
            | "oword"
            | "dqword"
            | "xmmword"
            | "ymmword"
            | "zmmword"
            | "fword"
            | "mmword"
            | "ptr"
            | "short"
            | "near"
            | "far"
            | "rel"
            | "abs"
            | "offset"
            | "seg"
            | "wrt"
            | "strict"
            | "nosplit"
            | "lsl"
            | "lsr"
            | "asr"
            | "ror"
            | "rrx"
            | "msl"
            | "uxtb"
            | "uxth"
            | "uxtw"
            | "uxtx"
            | "sxtb"
            | "sxth"
            | "sxtw"
            | "sxtx"
    )
}

const fn is_numeric_literal(s: &str) -> bool {
    s.is_empty() || s.as_bytes()[0].is_ascii_digit()
}

fn parse_numeric_label_ref(s: &str) -> Option<(&str, bool)> {
    if s.len() < 2 {
        return None;
    }
    let (digits, dir) = s.split_at(s.len() - 1);
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    match dir {
        "f" | "F" => Some((digits, true)),
        "b" | "B" => Some((digits, false)),
        _ => None,
    }
}

/// Checks whether `word` is a known register name for the active `Config`.
#[must_use]
pub fn is_known_register(word: &str, config: &Config, registers: &NameToRegisterMap) -> bool {
    let lc = word.to_ascii_lowercase();
    config
        .instruction_set
        .concrete()
        .iter()
        .any(|&arch| registers.contains_key(&(arch, lc.clone())))
}

const fn is_label_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'$' | b'?')
}

/// Returns true if `name` is a valid non-numeric assembly label identifier (for rename validation).
#[must_use]
pub fn is_valid_label_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || name == "." || bytes[0].is_ascii_digit() {
        return false;
    }
    bytes.iter().all(|&b| is_label_ident_byte(b))
}

/// Returns true if `name` is a valid C preprocessor macro identifier (for rename validation).
#[must_use]
pub fn is_valid_macro_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    !bytes.is_empty()
        && (bytes[0].is_ascii_alphabetic() || bytes[0] == b'_')
        && bytes
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || b == b'_')
}

// ---------------------------------------------------------------------------
// DocumentLabels construction & query API
// ---------------------------------------------------------------------------

struct ParsedStmt<'a> {
    stmt: &'a AsmStatement,
    head_idx: usize,
    head: Option<&'a AsmToken>,
    operands: &'a [AsmToken],
    def_indices: Vec<usize>,
}

impl DocumentLabels {
    /// Builds a complete index of label definitions and references from `PreprocessedDoc`.
    #[must_use]
    pub fn analyze_preprocessed<F>(
        raw_text: &str,
        prep: &PreprocessedDoc,
        config: &Config,
        is_register: F,
    ) -> Self
    where
        F: Fn(&str) -> bool,
    {
        let statements = build_statements(prep);
        let intel_colonless = matches!(
            config.assembler,
            Assembler::Nasm | Assembler::Masm | Assembler::Fasm
        );

        let mut defs: Vec<LabelDef> = Vec::new();
        let mut parsed_stmts: Vec<ParsedStmt<'_>> = Vec::with_capacity(statements.len());
        let mut current_non_local: Option<usize> = None;

        // Pass 1: Extract label definitions and split each statement into (head, operands).
        for stmt in &statements {
            let tokens = &stmt.tokens;
            let mut idx = 0usize;
            let mut stmt_def_indices = Vec::new();

            let mut push_def = |name_tok: &AsmToken,
                                full_range: Range,
                                is_local: bool,
                                is_numeric: bool,
                                is_data: bool,
                                data_preview: Option<String>,
                                kind: LabelDefKind| {
                let def_idx = defs.len();
                let parent_def = if is_local { current_non_local } else { None };
                if !is_local {
                    current_non_local = Some(def_idx);
                }
                defs.push(LabelDef {
                    name: name_tok.text.clone(),
                    range: name_tok.range,
                    full_range,
                    line: name_tok.range.start.line,
                    is_local,
                    is_numeric,
                    is_data,
                    is_synthesized: name_tok.is_synthesized,
                    data_preview,
                    kind,
                    parent_def,
                });
                stmt_def_indices.push(def_idx);
            };

            // 1a. Peel off one or more colon-terminated labels (`foo:`, `.L0:`, `1:`, `foo::`)
            while idx + 1 < tokens.len()
                && tokens[idx].kind == AsmTokKind::Ident
                && tokens[idx + 1].kind == AsmTokKind::Colon
                && tokens[idx].text != "."
            {
                let name_tok = &tokens[idx];
                let mut colon_tok = &tokens[idx + 1];
                idx += 2;
                if idx < tokens.len()
                    && tokens[idx].kind == AsmTokKind::Colon
                    && colon_tok.range.end == tokens[idx].range.start
                {
                    colon_tok = &tokens[idx];
                    idx += 1;
                }

                let is_numeric = name_tok.text.bytes().all(|b| b.is_ascii_digit());
                let is_local = is_numeric || name_tok.text.starts_with('.');
                let full_range = if colon_tok.is_synthesized && !name_tok.is_synthesized {
                    name_tok.range
                } else {
                    Range {
                        start: name_tok.range.start,
                        end: colon_tok.range.end,
                    }
                };
                push_def(
                    name_tok,
                    full_range,
                    is_local,
                    is_numeric,
                    false,
                    None,
                    LabelDefKind::Colon,
                );
            }

            // 1b. Statement head & operands, handling `.comm`/`.lcomm` and Intel colon-less labels
            let (head_idx, head, operands) = if idx >= tokens.len() {
                (idx, None, &tokens[tokens.len()..])
            } else if (tokens[idx].text.eq_ignore_ascii_case(".comm")
                || tokens[idx].text.eq_ignore_ascii_case(".lcomm"))
                && idx + 1 < tokens.len()
                && tokens[idx + 1].kind == AsmTokKind::Ident
                && tokens[idx + 1].text != "."
            {
                let sym_tok = &tokens[idx + 1];
                let body_text = extract_stmt_body(stmt, idx, raw_text, prep);
                push_def(
                    sym_tok,
                    sym_tok.range,
                    sym_tok.text.starts_with('.'),
                    false,
                    true,
                    Some(body_text),
                    LabelDefKind::Common,
                );
                (idx, Some(&tokens[idx]), &tokens[idx + 2..])
            } else if intel_colonless
                && idx + 1 < tokens.len()
                && tokens[idx].kind == AsmTokKind::Ident
                && tokens[idx + 1].kind == AsmTokKind::Ident
                && !is_numeric_literal(&tokens[idx].text)
                && !tokens[idx].text.starts_with('.')
                && is_intel_colonless_label_directive(&tokens[idx + 1].text)
            {
                let name_tok = &tokens[idx];
                let kw_tok = &tokens[idx + 1];
                let is_data = is_data_directive(&kw_tok.text);
                let data_preview =
                    is_data.then(|| extract_stmt_body(stmt, idx + 1, raw_text, prep));
                push_def(
                    name_tok,
                    name_tok.range,
                    false,
                    false,
                    is_data,
                    data_preview,
                    LabelDefKind::DataLabel,
                );
                (idx + 1, Some(kw_tok), &tokens[idx + 2..])
            } else {
                (idx, Some(&tokens[idx]), &tokens[idx + 1..])
            };

            parsed_stmts.push(ParsedStmt {
                stmt,
                head_idx,
                head,
                operands,
                def_indices: stmt_def_indices,
            });
        }

        // Attach data-directive previews to colon labels (same-line or immediately following statement)
        for stmt_idx in 0..parsed_stmts.len() {
            if parsed_stmts[stmt_idx].def_indices.is_empty() {
                continue;
            }
            let Some(target) = parsed_stmts[stmt_idx..]
                .iter()
                .find(|s| s.head.is_some())
            else {
                continue;
            };
            if target.head.is_some_and(|h| is_data_directive(&h.text)) {
                let body_text = extract_stmt_body(target.stmt, target.head_idx, raw_text, prep);
                if !body_text.is_empty() {
                    for &def_idx in &parsed_stmts[stmt_idx].def_indices {
                        if defs[def_idx].kind == LabelDefKind::Colon {
                            defs[def_idx].is_data = true;
                            defs[def_idx].data_preview = Some(body_text.clone());
                        }
                    }
                }
            }
        }

        // Lookup indices for Pass 2
        let mut named_defs: HashMap<&str, Vec<usize>> = HashMap::new();
        let mut numeric_defs: HashMap<&str, Vec<usize>> = HashMap::new();
        for (i, def) in defs.iter().enumerate() {
            if def.is_numeric {
                numeric_defs.entry(def.name.as_str()).or_default().push(i);
            } else {
                named_defs.entry(def.name.as_str()).or_default().push(i);
            }
        }

        // Symbols declared via visibility directives (`.extern`, `.globl`, `.hidden`, ...)
        let mut declared_externals: HashSet<&str> = HashSet::new();
        for stmt in &parsed_stmts {
            let Some(head_tok) = stmt.head else {
                continue;
            };
            let Some(arity) = symbol_directive_arity(&head_tok.text) else {
                continue;
            };
            let mut slot = 0usize;
            for tok in stmt.operands {
                if tok.kind == AsmTokKind::Comma {
                    slot += 1;
                    continue;
                }
                if slot < arity
                    && tok.kind == AsmTokKind::Ident
                    && tok.text != "."
                    && !is_numeric_literal(&tok.text)
                    && !named_defs.contains_key(tok.text.as_str())
                    && !is_register(&tok.text)
                    && !is_operand_modifier(&tok.text)
                {
                    declared_externals.insert(tok.text.as_str());
                }
            }
        }

        let pick_named_def =
            |indices: &[usize], enclosing_parent: Option<usize>, tok_pos: Position| {
                if indices.len() == 1 {
                    return indices[0];
                }
                if let Some(same_scope) = indices
                    .iter()
                    .copied()
                    .find(|&d| defs[d].parent_def == enclosing_parent)
                {
                    return same_scope;
                }
                indices
                    .iter()
                    .copied()
                    .min_by_key(|&d| defs[d].line.abs_diff(tok_pos.line))
                    .unwrap_or(indices[0])
            };

        // Pass 2: Collect label references across all statement operands.
        let mut refs: Vec<LabelRef> = Vec::new();
        let mut active_parent: Option<usize> = None;
        for stmt in &parsed_stmts {
            for &def_idx in &stmt.def_indices {
                if !defs[def_idx].is_local {
                    active_parent = Some(def_idx);
                }
            }

            let is_branch_call = stmt.head.is_some_and(|t| is_branch_or_call_mnemonic(&t.text));
            let sym_dir_arity = stmt.head.and_then(|t| symbol_directive_arity(&t.text));

            let mut operand_slot = 0usize;
            for tok in stmt.operands {
                if tok.kind == AsmTokKind::Comma {
                    operand_slot += 1;
                    continue;
                }
                if tok.kind != AsmTokKind::Ident || tok.text == "." {
                    continue;
                }

                // 2a. GAS directional numeric local label reference (`1f`, `1b`)
                if let Some((digits, is_forward)) = parse_numeric_label_ref(&tok.text) {
                    if let Some(candidates) = numeric_defs.get(digits) {
                        let tok_pos = tok.range.start;
                        let target_idx = if is_forward {
                            candidates
                                .iter()
                                .copied()
                                .find(|&d| defs[d].range.start > tok_pos)
                        } else {
                            candidates
                                .iter()
                                .copied()
                                .rev()
                                .find(|&d| defs[d].range.start < tok_pos)
                        };
                        if let Some(def_idx) = target_idx {
                            refs.push(LabelRef {
                                name: tok.text.clone(),
                                range: tok.range,
                                kind: LabelRefKind::Defined(def_idx),
                                is_synthesized: tok.is_synthesized,
                            });
                        }
                    }
                    continue;
                }

                if is_numeric_literal(&tok.text) {
                    continue;
                }

                let in_sym_dir = sym_dir_arity.is_some_and(|max| operand_slot < max);

                // Normalize optional AT&T `$symbol` immediate prefix unless `$sym` itself is defined
                let (sym_name, sym_range) = if named_defs.contains_key(tok.text.as_str()) {
                    (tok.text.as_str(), tok.range)
                } else if let Some(stripped) = tok.text.strip_prefix('$') {
                    if is_numeric_literal(stripped) {
                        continue;
                    }
                    let mut range = tok.range;
                    range.start.character += 1;
                    (stripped, range)
                } else {
                    (tok.text.as_str(), tok.range)
                };

                // 2b. Defined named label lookup
                if let Some(indices) = named_defs.get(sym_name) {
                    let def_idx = pick_named_def(indices, active_parent, tok.range.start);
                    // Avoid recording a duplicate ref on top of the definition's own range
                    // (e.g. macro expanding `.globl foo; foo:` from `SYM_FUNC_START(foo)`).
                    if !tok.is_synthesized && defs[def_idx].range == sym_range {
                        continue;
                    }
                    if is_branch_call || in_sym_dir || !is_register(sym_name) {
                        refs.push(LabelRef {
                            name: sym_name.to_string(),
                            range: sym_range,
                            kind: LabelRefKind::Defined(def_idx),
                            is_synthesized: tok.is_synthesized,
                        });
                    }
                    continue;
                }

                // 2c. External/cross-file symbol in branch/call instructions or symbol directives
                if (is_branch_call || in_sym_dir || declared_externals.contains(sym_name))
                    && !is_operand_modifier(sym_name)
                    && !is_register(sym_name)
                {
                    refs.push(LabelRef {
                        name: sym_name.to_string(),
                        range: sym_range,
                        kind: LabelRefKind::External,
                        is_synthesized: tok.is_synthesized,
                    });
                }
            }
        }

        Self { defs, refs }
    }

    /// Finds a non-synthesized label definition or reference covering `pos`.
    #[must_use]
    pub fn at_position(&self, pos: Position) -> Option<LabelHit> {
        let defs = self
            .defs
            .iter()
            .enumerate()
            .filter(|(_, d)| !d.is_synthesized)
            .map(|(i, d)| (d.range, LabelHit::Def(i)));
        let refs = self
            .refs
            .iter()
            .enumerate()
            .filter(|(_, r)| !r.is_synthesized)
            .map(|(i, r)| (r.range, LabelHit::Ref(i)));
        hit_at_position(pos, defs.chain(refs))
    }

    /// Resolves the target `LabelDef` for the label under `pos`.
    #[must_use]
    pub fn definition_at(&self, pos: Position) -> Option<&LabelDef> {
        match self.at_position(pos)? {
            LabelHit::Def(idx) => Some(&self.defs[idx]),
            LabelHit::Ref(idx) => match self.refs[idx].kind {
                LabelRefKind::Defined(def_idx) => Some(&self.defs[def_idx]),
                LabelRefKind::External => None,
            },
        }
    }

    /// Returns all non-synthesized occurrences `(range, is_definition)` of the label at `pos`,
    /// sorted by document position.
    #[must_use]
    pub fn occurrences_at(&self, pos: Position, include_declaration: bool) -> Vec<(Range, bool)> {
        let Some(hit) = self.at_position(pos) else {
            return Vec::new();
        };

        let mut out: Vec<(Range, bool)> = Vec::new();
        match hit {
            LabelHit::Def(def_idx) => {
                self.collect_for_def(def_idx, include_declaration, &mut out);
            }
            LabelHit::Ref(ref_idx) => match self.refs[ref_idx].kind {
                LabelRefKind::Defined(def_idx) => {
                    self.collect_for_def(def_idx, include_declaration, &mut out);
                }
                LabelRefKind::External => {
                    let target = &self.refs[ref_idx].name;
                    for r in &self.refs {
                        if !r.is_synthesized && r.kind == LabelRefKind::External && r.name == *target
                        {
                            out.push((r.range, false));
                        }
                    }
                }
            },
        }

        out.sort_by_key(|(r, _)| (r.start.line, r.start.character, r.end.character));
        out.dedup_by_key(|(r, _)| *r);
        out
    }

    fn collect_for_def(
        &self,
        def_idx: usize,
        include_declaration: bool,
        out: &mut Vec<(Range, bool)>,
    ) {
        let def = &self.defs[def_idx];
        let scope_to_exact_def = def.is_numeric
            || (def.is_local
                && self
                    .defs
                    .iter()
                    .filter(|d| !d.is_numeric && d.name == def.name)
                    .count()
                    > 1);

        if scope_to_exact_def {
            if include_declaration && !def.is_synthesized {
                out.push((def.range, true));
            }
            for r in &self.refs {
                if !r.is_synthesized && r.kind == LabelRefKind::Defined(def_idx) {
                    out.push((r.range, false));
                }
            }
        } else {
            let target = &def.name;
            if include_declaration {
                for d in &self.defs {
                    if !d.is_synthesized && !d.is_numeric && d.name == *target {
                        out.push((d.range, true));
                    }
                }
            }
            for r in &self.refs {
                if !r.is_synthesized
                    && let LabelRefKind::Defined(idx) = r.kind
                    && !self.defs[idx].is_numeric
                    && self.defs[idx].name == *target
                {
                    out.push((r.range, false));
                }
            }
        }
    }

    /// Encodes label definitions/references and C preprocessor macro definitions/references
    /// into delta-encoded LSP semantic tokens.
    #[must_use]
    pub fn semantic_tokens_with_pp(&self, prep: &PreprocessedDoc) -> Vec<SemanticToken> {
        let mut spans: Vec<(u32, u32, u32, u32, u32)> =
            Vec::with_capacity(self.defs.len() + self.refs.len() + prep.refs.len() + 16);
        let mut push_span = |range: Range, ty: u32, mods: u32| {
            let len = range.end.character.saturating_sub(range.start.character);
            if len > 0 {
                spans.push((range.start.line, range.start.character, len, ty, mods));
            }
        };

        for def in &self.defs {
            if !def.is_synthesized {
                push_span(def.range, TOKEN_TYPE_LABEL, TOKEN_MOD_DECLARATION);
            }
        }
        for r in &self.refs {
            if !r.is_synthesized {
                push_span(r.range, TOKEN_TYPE_LABEL, 0);
            }
        }
        for m in &prep.macros {
            if m.origin == MacroOrigin::CurrentFile
                && let Some(range) = m.name_range
            {
                push_span(range, TOKEN_TYPE_MACRO, TOKEN_MOD_DECLARATION);
            }
        }
        for r in &prep.refs {
            push_span(r.range, TOKEN_TYPE_MACRO, 0);
        }

        // Sort by (line, start, token_type, DECLARATION first)
        spans.sort_by_key(|&(line, start, _, ty, mods)| {
            (line, start, ty, std::cmp::Reverse(mods))
        });

        let mut tokens = Vec::with_capacity(spans.len());
        let mut prev_line = 0u32;
        let mut prev_start = 0u32;
        let mut last_end: Option<(u32, u32)> = None;

        for (line, start, length, token_type, modifiers) in spans {
            if let Some((ll, le)) = last_end
                && ll == line
                && start < le
            {
                continue;
            }
            let delta_line = line - prev_line;
            let delta_start = if delta_line == 0 {
                start - prev_start
            } else {
                start
            };
            tokens.push(SemanticToken {
                delta_line,
                delta_start,
                length,
                token_type,
                token_modifiers_bitset: modifiers,
            });
            prev_line = line;
            prev_start = start;
            last_end = Some((line, start + length));
        }

        tokens
    }
}
