//! Unified assembly label analysis and indexing.
//!
//! Performs dialect-aware scanning of label definitions and references (including local `.L*`,
//! numeric directional `1:`/`1f`/`1b`, `.comm`, NASM/MASM data labels, relocations, and external
//! branch/call targets) to serve semantic tokens, navigation, hover, completion, highlight, and
//! rename from a single source of truth.

use std::collections::{HashMap, HashSet};

use lsp_types::{Position, Range, SemanticToken, SemanticTokenModifier, SemanticTokenType, SemanticTokensLegend};

use super::byte_to_utf16_col;
use crate::{Arch, Assembler, Config, NameToRegisterMap};

/// Semantic token legend advertised by `asm-lsp`.
///
/// Uses the standard LSP `function` token type (with optional `declaration` modifier)
/// so label definitions and references receive consistent highlighting out of the box
/// across VS Code themes, Neovim, Helix, Zed, and Emacs without custom theme rules.
#[must_use]
pub fn semantic_tokens_legend() -> SemanticTokensLegend {
    SemanticTokensLegend {
        token_types: vec![SemanticTokenType::FUNCTION],
        token_modifiers: vec![SemanticTokenModifier::DECLARATION],
    }
}

const TOKEN_TYPE_LABEL: u32 = 0;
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
// Low-level dialect-aware line tokenizer
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokenKind {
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
struct RawToken<'a> {
    kind: TokenKind,
    text: &'a str,
    line: u32,
    start_byte: usize,
    end_byte: usize,
    start_utf16: u32,
    end_utf16: u32,
}

impl RawToken<'_> {
    const fn range(&self) -> Range {
        Range {
            start: Position {
                line: self.line,
                character: self.start_utf16,
            },
            end: Position {
                line: self.line,
                character: self.end_utf16,
            },
        }
    }
}

#[derive(Debug)]
struct Statement<'a> {
    line: u32,
    /// Full line slice up to the start of any line comment (byte-indexed from column 0).
    line_code: &'a str,
    end_byte: usize,
    tokens: Vec<RawToken<'a>>,
}

impl<'a> Statement<'a> {
    fn slice_from(&self, start_byte: usize) -> &'a str {
        self.line_code
            .get(start_byte..self.end_byte)
            .unwrap_or("")
            .trim()
    }
}

const fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'$' | b'?')
}

fn is_elf_attribute(s: &str) -> bool {
    matches!(
        s.to_ascii_lowercase().as_str(),
        "function"
            | "object"
            | "progbits"
            | "nobits"
            | "note"
            | "init_array"
            | "fini_array"
            | "preinit_array"
            | "tls_object"
            | "gnu_indirect_function"
            | "common"
            | "gnu_unique_object"
            | "plt"
            | "pltoff"
            | "got"
            | "gotpcrel"
            | "gotpcrelx"
            | "rex_gotpcrelx"
            | "gotoff"
            | "gotpc"
            | "gotent"
            | "pcrel"
            | "tlsgd"
            | "tlsld"
            | "tlsldm"
            | "dtpoff"
            | "tpoff"
            | "gottpoff"
            | "indntpoff"
            | "ntpoff"
            | "gotntpoff"
            | "size"
            | "abs"
            | "secrel32"
            | "imgrel"
    )
}

fn tokenize_document<'a>(text: &'a str, config: &Config) -> Vec<Statement<'a>> {
    let semicolon_is_comment = matches!(
        config.assembler,
        Assembler::Nasm | Assembler::Masm | Assembler::Fasm | Assembler::Avr
    ) || config.instruction_set == Arch::Avr;
    let hash_is_comment = config.assembler == Assembler::Gas
        && !matches!(config.instruction_set, Arch::ARM | Arch::ARM64);
    let at_is_comment = config.instruction_set == Arch::ARM;

    let mut statements = Vec::new();
    let mut in_block_comment = false;

    for (line_idx, line) in text.lines().enumerate() {
        let line_num = line_idx as u32;
        let bytes = line.as_bytes();
        let len = bytes.len();

        // Skip C preprocessor lines (`#include`, `#define`, ...) and `#`-commented lines.
        if !in_block_comment && line.trim_start().starts_with('#') {
            continue;
        }

        let mut line_tokens: Vec<RawToken<'a>> = Vec::new();
        let mut code_end_byte = len;
        let mut i = 0;

        while i < len {
            if in_block_comment {
                if bytes[i] == b'*' && i + 1 < len && bytes[i + 1] == b'/' {
                    in_block_comment = false;
                    i += 2;
                } else {
                    i += 1;
                }
                continue;
            }

            let b = bytes[i];
            if b.is_ascii_whitespace() {
                i += 1;
                continue;
            }

            // Comments
            if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
                code_end_byte = i;
                break;
            }
            if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
                in_block_comment = true;
                i += 2;
                continue;
            }
            if b == b';' && semicolon_is_comment {
                code_end_byte = i;
                break;
            }
            if b == b'#' && hash_is_comment {
                code_end_byte = i;
                break;
            }

            // String and character literals
            if b == b'"' || b == b'`' {
                let quote = b;
                i += 1;
                while i < len {
                    if bytes[i] == b'\\' && i + 1 < len {
                        i += 2;
                        continue;
                    }
                    if bytes[i] == quote {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
                continue;
            }
            if b == b'\'' {
                // Only consume as a single-quoted literal if closed on the same line.
                let mut j = i + 1;
                let mut closed = false;
                while j < len {
                    if bytes[j] == b'\\' && j + 1 < len {
                        j += 2;
                        continue;
                    }
                    if bytes[j] == b'\'' {
                        j += 1;
                        closed = true;
                        break;
                    }
                    j += 1;
                }
                if closed {
                    i = j;
                } else {
                    // GAS `'c` character constant without closing quote
                    i = (i + 2).min(len);
                }
                continue;
            }

            // `@attribute` or ARM32 `@ comment`
            if b == b'@' {
                let start = i;
                let mut j = i + 1;
                while j < len && is_ident_byte(bytes[j]) {
                    j += 1;
                }
                let attr_name = &line[start + 1..j];
                let prev_adjacent_ident = line_tokens
                    .last()
                    .is_some_and(|t| t.kind == TokenKind::Ident && t.end_byte == start);
                if at_is_comment && !prev_adjacent_ident && !is_elf_attribute(attr_name) {
                    code_end_byte = start;
                    break;
                }
                line_tokens.push(RawToken {
                    kind: TokenKind::Attribute,
                    text: &line[start..j],
                    line: line_num,
                    start_byte: start,
                    end_byte: j,
                    start_utf16: byte_to_utf16_col(line, start),
                    end_utf16: byte_to_utf16_col(line, j),
                });
                i = j;
                continue;
            }

            // `%register`, `%hi`, NASM `%define`, etc.
            if b == b'%' && i + 1 < len && (bytes[i + 1].is_ascii_alphanumeric() || bytes[i + 1] == b'_') {
                let start = i;
                let mut j = i + 1;
                while j < len && is_ident_byte(bytes[j]) {
                    j += 1;
                }
                line_tokens.push(RawToken {
                    kind: TokenKind::Percent,
                    text: &line[start..j],
                    line: line_num,
                    start_byte: start,
                    end_byte: j,
                    start_utf16: byte_to_utf16_col(line, start),
                    end_utf16: byte_to_utf16_col(line, j),
                });
                i = j;
                continue;
            }

            // Punctuation tokens
            if matches!(b, b':' | b',' | b';') {
                let kind = match b {
                    b':' => TokenKind::Colon,
                    b',' => TokenKind::Comma,
                    _ => TokenKind::Semicolon,
                };
                let start_utf16 = byte_to_utf16_col(line, i);
                line_tokens.push(RawToken {
                    kind,
                    text: &line[i..=i],
                    line: line_num,
                    start_byte: i,
                    end_byte: i + 1,
                    start_utf16,
                    end_utf16: start_utf16 + 1,
                });
                i += 1;
                continue;
            }

            // Identifiers & numbers
            if is_ident_byte(b) {
                let start = i;
                let mut j = i + 1;
                while j < len && is_ident_byte(bytes[j]) {
                    j += 1;
                }
                let start_utf16 = byte_to_utf16_col(line, start);
                let end_utf16 = byte_to_utf16_col(line, j);
                line_tokens.push(RawToken {
                    kind: TokenKind::Ident,
                    text: &line[start..j],
                    line: line_num,
                    start_byte: start,
                    end_byte: j,
                    start_utf16,
                    end_utf16,
                });
                i = j;
                continue;
            }

            // Any other non-whitespace character (operators, brackets, `#`, `=`, UTF-8)
            let ch_len = line[i..].chars().next().map_or(1, char::len_utf8);
            let start_utf16 = byte_to_utf16_col(line, i);
            let end_utf16 = byte_to_utf16_col(line, i + ch_len);
            line_tokens.push(RawToken {
                kind: TokenKind::Other,
                text: &line[i..i + ch_len],
                line: line_num,
                start_byte: i,
                end_byte: i + ch_len,
                start_utf16,
                end_utf16,
            });
            i += ch_len;
        }

        // Mark ARM64 relocation operators sandwiched between colons (`:lo12:`, `:pg_hi21:`, ...)
        for idx in 1..line_tokens.len().saturating_sub(1) {
            if line_tokens[idx].kind == TokenKind::Ident
                && line_tokens[idx - 1].kind == TokenKind::Colon
                && line_tokens[idx + 1].kind == TokenKind::Colon
                && line_tokens[idx - 1].end_byte == line_tokens[idx].start_byte
                && line_tokens[idx].end_byte == line_tokens[idx + 1].start_byte
            {
                line_tokens[idx].kind = TokenKind::Reloc;
            }
        }

        if line_tokens.is_empty() {
            continue;
        }

        // Split line tokens on `;` into individual statements (when `;` is a statement separator)
        let code_slice = &line[..code_end_byte];
        let mut stmt_start_tok = 0;
        for idx in 0..=line_tokens.len() {
            let is_split = idx == line_tokens.len() || line_tokens[idx].kind == TokenKind::Semicolon;
            if is_split {
                if idx > stmt_start_tok {
                    let end_byte = if idx < line_tokens.len() {
                        line_tokens[idx].start_byte
                    } else {
                        code_slice.len()
                    };
                    statements.push(Statement {
                        line: line_num,
                        line_code: code_slice,
                        end_byte,
                        tokens: line_tokens[stmt_start_tok..idx].to_vec(),
                    });
                }
                stmt_start_tok = idx + 1;
            }
        }
    }

    statements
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

fn is_arm_cond(s: &str) -> bool {
    matches!(
        s,
        "eq" | "ne"
            | "cs"
            | "hs"
            | "cc"
            | "lo"
            | "mi"
            | "pl"
            | "vs"
            | "vc"
            | "hi"
            | "ls"
            | "ge"
            | "lt"
            | "gt"
            | "le"
            | "al"
            | "nv"
    )
}

fn is_branch_or_call_mnemonic(head: &str) -> bool {
    let lc = head.to_ascii_lowercase();
    let base = lc.strip_suffix(".w").or_else(|| lc.strip_suffix(".n")).unwrap_or(&lc);

    if matches!(
        base,
        // x86 / x86-64
        "jmp" | "ljmp" | "jmpw" | "jmpl" | "jmpq" | "ljmpw" | "ljmpl" | "ljmpq"
            | "call" | "lcall" | "callw" | "calll" | "callq" | "lcallw" | "lcalll" | "lcallq"
            | "je" | "jne" | "jz" | "jnz" | "jg" | "jge" | "jl" | "jle"
            | "ja" | "jae" | "jb" | "jbe" | "jc" | "jnc" | "jo" | "jno"
            | "js" | "jns" | "jp" | "jpe" | "jnp" | "jpo"
            | "jna" | "jnae" | "jnb" | "jnbe" | "jng" | "jnge" | "jnl" | "jnle"
            | "jcxz" | "jecxz" | "jrcxz"
            | "loop" | "loope" | "loopz" | "loopne" | "loopnz" | "loopw" | "loopl" | "loopq"
            // RISC-V
            | "j" | "jal" | "tail"
            | "beq" | "bne" | "beqi" | "bnei" | "blt" | "bge" | "bltu" | "bgeu"
            | "beqz" | "bnez" | "blez" | "bgez" | "bltz" | "bgtz"
            | "bgt" | "ble" | "bgtu" | "bleu"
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

    // ARM64 `b.<cond>` / `bc.<cond>`
    if let Some(cond) = base.strip_prefix("b.").or_else(|| base.strip_prefix("bc."))
        && is_arm_cond(cond)
    {
        return true;
    }

    // ARM32 `b<cond>` / `bl<cond>`
    if let Some(cond) = base.strip_prefix("bl").or_else(|| base.strip_prefix('b'))
        && cond.len() == 2
        && is_arm_cond(cond)
    {
        return true;
    }

    false
}

/// Returns how many leading comma-separated operands of a directive represent symbol names.
/// `Some(usize::MAX)` means all comma-separated operands are symbols (e.g. `.globl a, b`).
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
    if s.is_empty() {
        return true;
    }
    let bytes = s.as_bytes();
    // Standard decimal, `0x...`, `0b...`, `0o...`, or Intel suffix hex/bin/oct starting with digit
    bytes[0].is_ascii_digit()
}

/// Parses a GAS directional numeric label reference like `1f` or `1b` into `("1", true=forward)`.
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
    match config.instruction_set {
        Arch::X86_AND_X86_64 => {
            registers.contains_key(&(Arch::X86_64, lc.clone()))
                || registers.contains_key(&(Arch::X86, lc))
        }
        Arch::None => false,
        arch => registers.contains_key(&(arch, lc)),
    }
}

/// Returns true if `name` is a valid non-numeric assembly label identifier (for rename validation).
#[must_use]
pub fn is_valid_label_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || name == "." || bytes[0].is_ascii_digit() {
        return false;
    }
    bytes.iter().all(|&b| is_ident_byte(b))
}

// ---------------------------------------------------------------------------
// DocumentLabels construction & query API
// ---------------------------------------------------------------------------

struct ParsedStmt<'a> {
    head: Option<&'a RawToken<'a>>,
    operands: &'a [RawToken<'a>],
    /// Indices into `defs` of labels defined at the start of this statement.
    def_indices: Vec<usize>,
    /// Start index of the non-label body in `Statement::raw_text` (for `data_preview`).
    body_text: &'a str,
}

impl DocumentLabels {
    /// Parses `text` and builds a complete index of label definitions and references.
    ///
    /// `is_register` is used to avoid flagging register operands as external branch targets
    /// (e.g. `jr ra`, `blr x8`, `call rax`).
    #[must_use]
    pub fn analyze<F>(text: &str, config: &Config, is_register: F) -> Self
    where
        F: Fn(&str) -> bool,
    {
        let statements = tokenize_document(text, config);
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
            let mut idx = 0;
            let mut stmt_def_indices = Vec::new();

            // 1a. Peel off one or more colon-terminated labels (`foo:`, `.L0:`, `1:`, `foo::`)
            while idx + 1 < tokens.len()
                && tokens[idx].kind == TokenKind::Ident
                && tokens[idx + 1].kind == TokenKind::Colon
                && tokens[idx].text != "."
            {
                let name_tok = &tokens[idx];
                let mut colon_tok = &tokens[idx + 1];
                idx += 2;
                // Support double-colon global labels (`foo::`)
                if idx < tokens.len()
                    && tokens[idx].kind == TokenKind::Colon
                    && colon_tok.end_byte == tokens[idx].start_byte
                {
                    colon_tok = &tokens[idx];
                    idx += 1;
                }

                let is_numeric = name_tok.text.bytes().all(|b| b.is_ascii_digit());
                let is_local = is_numeric || name_tok.text.starts_with('.');
                let def_idx = defs.len();
                let parent_def = if is_local { current_non_local } else { None };
                if !is_local {
                    current_non_local = Some(def_idx);
                }
                defs.push(LabelDef {
                    name: name_tok.text.to_string(),
                    range: name_tok.range(),
                    full_range: Range {
                        start: name_tok.range().start,
                        end: colon_tok.range().end,
                    },
                    line: stmt.line,
                    is_local,
                    is_numeric,
                    is_data: false,
                    data_preview: None,
                    kind: LabelDefKind::Colon,
                    parent_def,
                });
                stmt_def_indices.push(def_idx);
            }

            // Compute raw text of the remaining statement body (after any leading labels)
            let body_text = if idx < tokens.len() {
                stmt.slice_from(tokens[idx].start_byte)
            } else {
                ""
            };

            // 1b. Determine statement head & operands, and handle `.comm`/`.lcomm` & NASM/MASM labels
            let (head, operands) = if idx >= tokens.len() {
                (None, &tokens[tokens.len()..])
            } else if (tokens[idx].text.eq_ignore_ascii_case(".comm")
                || tokens[idx].text.eq_ignore_ascii_case(".lcomm"))
                && idx + 1 < tokens.len()
                && tokens[idx + 1].kind == TokenKind::Ident
                && tokens[idx + 1].text != "."
            {
                let sym_tok = &tokens[idx + 1];
                let is_local = sym_tok.text.starts_with('.');
                let def_idx = defs.len();
                let parent_def = if is_local { current_non_local } else { None };
                if !is_local {
                    current_non_local = Some(def_idx);
                }
                defs.push(LabelDef {
                    name: sym_tok.text.to_string(),
                    range: sym_tok.range(),
                    full_range: sym_tok.range(),
                    line: stmt.line,
                    is_local,
                    is_numeric: false,
                    is_data: true,
                    data_preview: Some(body_text.to_string()),
                    kind: LabelDefKind::Common,
                    parent_def,
                });
                stmt_def_indices.push(def_idx);
                // Operands start after the defined symbol name so we don't also treat it as a ref
                (Some(&tokens[idx]), &tokens[idx + 2..])
            } else if intel_colonless
                && idx + 1 < tokens.len()
                && tokens[idx].kind == TokenKind::Ident
                && tokens[idx + 1].kind == TokenKind::Ident
                && !is_numeric_literal(tokens[idx].text)
                && !tokens[idx].text.starts_with('.')
                && is_intel_colonless_label_directive(tokens[idx + 1].text)
            {
                let name_tok = &tokens[idx];
                let kw_tok = &tokens[idx + 1];
                let is_data = is_data_directive(kw_tok.text);
                let dir_text = stmt.slice_from(kw_tok.start_byte);
                let def_idx = defs.len();
                current_non_local = Some(def_idx);
                defs.push(LabelDef {
                    name: name_tok.text.to_string(),
                    range: name_tok.range(),
                    full_range: name_tok.range(),
                    line: stmt.line,
                    is_local: false,
                    is_numeric: false,
                    is_data,
                    data_preview: is_data.then(|| dir_text.to_string()),
                    kind: LabelDefKind::DataLabel,
                    parent_def: None,
                });
                stmt_def_indices.push(def_idx);
                (Some(kw_tok), &tokens[idx + 2..])
            } else {
                (Some(&tokens[idx]), &tokens[idx + 1..])
            };

            parsed_stmts.push(ParsedStmt {
                head,
                operands,
                def_indices: stmt_def_indices,
                body_text,
            });
        }

        // Attach data-directive previews to colon labels (same-line or immediately following statement)
        for stmt_idx in 0..parsed_stmts.len() {
            if parsed_stmts[stmt_idx].def_indices.is_empty() {
                continue;
            }
            // Find the first non-empty body starting at `stmt_idx` (allowing chained labels)
            let mut target_body: Option<(&str, &str)> = None;
            for lookahead in &parsed_stmts[stmt_idx..] {
                if let Some(head_tok) = lookahead.head {
                    target_body = Some((head_tok.text, lookahead.body_text));
                    break;
                }
            }
            if let Some((head_text, body_text)) = target_body
                && is_data_directive(head_text)
                && !body_text.is_empty()
            {
                for &def_idx in &parsed_stmts[stmt_idx].def_indices {
                    if defs[def_idx].kind == LabelDefKind::Colon {
                        defs[def_idx].is_data = true;
                        defs[def_idx].data_preview = Some(body_text.to_string());
                    }
                }
            }
        }

        // Build lookup indices for Pass 2
        let mut named_defs: HashMap<&str, Vec<usize>> = HashMap::new();
        let mut numeric_defs: HashMap<&str, Vec<usize>> = HashMap::new();
        for (i, def) in defs.iter().enumerate() {
            if def.is_numeric {
                numeric_defs.entry(def.name.as_str()).or_default().push(i);
            } else {
                named_defs.entry(def.name.as_str()).or_default().push(i);
            }
        }

        // Collect symbols explicitly declared via visibility directives (`.extern`, `.globl`, `.hidden`, ...)
        // so references to them in non-branch instructions (e.g. `la a0, ext_sym`) are also recognized.
        let mut declared_externals: HashSet<&str> = HashSet::new();
        for stmt in &parsed_stmts {
            let Some(head_tok) = stmt.head else {
                continue;
            };
            let Some(arity) = symbol_directive_arity(head_tok.text) else {
                continue;
            };
            let mut slot = 0usize;
            for tok in stmt.operands {
                if tok.kind == TokenKind::Comma {
                    slot += 1;
                    continue;
                }
                if slot < arity
                    && tok.kind == TokenKind::Ident
                    && tok.text != "."
                    && !is_numeric_literal(tok.text)
                    && !named_defs.contains_key(tok.text)
                    && !is_register(tok.text)
                    && !is_operand_modifier(tok.text)
                {
                    declared_externals.insert(tok.text);
                }
            }
        }

        // Resolve a named label candidate list, preferring the local label in the same enclosing
        // non-local scope when a `.local` name is reused across multiple functions.
        let pick_named_def = |indices: &[usize], enclosing_parent: Option<usize>, tok_pos: Position| {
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
            // Fallback: nearest definition by line distance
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

            let head_text = stmt.head.map_or("", |t| t.text);
            let is_branch_call = !head_text.is_empty() && is_branch_or_call_mnemonic(head_text);
            let sym_dir_arity = (!head_text.is_empty())
                .then(|| symbol_directive_arity(head_text))
                .flatten();

            let mut operand_slot = 0usize;
            for tok in stmt.operands {
                if tok.kind == TokenKind::Comma {
                    operand_slot += 1;
                    continue;
                }
                if tok.kind != TokenKind::Ident || tok.text == "." {
                    continue;
                }

                // 2a. GAS directional numeric local label reference (`1f`, `1b`)
                if let Some((digits, is_forward)) = parse_numeric_label_ref(tok.text) {
                    if let Some(candidates) = numeric_defs.get(digits) {
                        let tok_pos = tok.range().start;
                        let target_idx = if is_forward {
                            candidates.iter().copied().find(|&d| defs[d].range.start > tok_pos)
                        } else {
                            candidates
                                .iter()
                                .copied()
                                .rev()
                                .find(|&d| defs[d].range.start < tok_pos)
                        };
                        if let Some(def_idx) = target_idx {
                            refs.push(LabelRef {
                                name: tok.text.to_string(),
                                range: tok.range(),
                                kind: LabelRefKind::Defined(def_idx),
                            });
                            continue;
                        }
                    }
                    // Not resolved to a numeric label in this file (could be Intel binary `10b`)
                    continue;
                }

                if is_numeric_literal(tok.text) {
                    continue;
                }

                // 2b. Defined named label lookup (handling AT&T `$symbol` immediate prefix)
                let tok_pos = tok.range().start;
                let (matched_name, matched_range, defined_idx) = named_defs.get(tok.text).map_or_else(
                    || {
                        if let Some(stripped) = tok.text.strip_prefix('$')
                            && !stripped.is_empty()
                            && !is_numeric_literal(stripped)
                            && let Some(indices) = named_defs.get(stripped)
                        {
                            let mut range = tok.range();
                            range.start.character += 1;
                            (
                                stripped,
                                range,
                                Some(pick_named_def(indices, active_parent, tok_pos)),
                            )
                        } else {
                            (tok.text, tok.range(), None)
                        }
                    },
                    |indices| {
                        (
                            tok.text,
                            tok.range(),
                            Some(pick_named_def(indices, active_parent, tok_pos)),
                        )
                    },
                );

                if let Some(def_idx) = defined_idx {
                    // Avoid hijacking register operands if a file happens to define a label
                    // with the same name as a register, unless in branch/call/directive position.
                    let in_sym_dir = sym_dir_arity.is_some_and(|max| operand_slot < max);
                    if is_branch_call || in_sym_dir || !is_register(matched_name) {
                        refs.push(LabelRef {
                            name: matched_name.to_string(),
                            range: matched_range,
                            kind: LabelRefKind::Defined(def_idx),
                        });
                    }
                    continue;
                }

                // 2c. External/cross-file symbol in branch/call instructions, symbol directives,
                // or previously declared via `.extern`/`.globl`/`.hidden`
                let (ext_name, ext_range) = if let Some(stripped) = tok.text.strip_prefix('$') {
                    if stripped.is_empty() || is_numeric_literal(stripped) {
                        continue;
                    }
                    let mut range = tok.range();
                    range.start.character += 1;
                    (stripped, range)
                } else {
                    (tok.text, tok.range())
                };
                let in_sym_dir = sym_dir_arity.is_some_and(|max| operand_slot < max);
                let is_declared_ext = declared_externals.contains(ext_name);
                if (is_branch_call || in_sym_dir || is_declared_ext)
                    && !is_operand_modifier(ext_name)
                    && !is_register(ext_name)
                {
                    refs.push(LabelRef {
                        name: ext_name.to_string(),
                        range: ext_range,
                        kind: LabelRefKind::External,
                    });
                }
            }
        }

        Self { defs, refs }
    }

    /// Finds a label definition or reference covering `pos`.
    #[must_use]
    pub fn at_position(&self, pos: Position) -> Option<LabelHit> {
        let mut boundary_hit = None;
        for (i, def) in self.defs.iter().enumerate() {
            if pos_in_range_strict(pos, def.range) {
                return Some(LabelHit::Def(i));
            }
            if pos_in_range_inclusive(pos, def.range) {
                boundary_hit = Some(LabelHit::Def(i));
            }
        }
        for (i, r) in self.refs.iter().enumerate() {
            if pos_in_range_strict(pos, r.range) {
                return Some(LabelHit::Ref(i));
            }
            if pos_in_range_inclusive(pos, r.range) {
                boundary_hit = Some(LabelHit::Ref(i));
            }
        }
        boundary_hit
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

    /// Returns all occurrences `(range, is_definition)` of the label at `pos`,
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
                        if r.kind == LabelRefKind::External && r.name == *target {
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
            // Numeric labels and reused local `.labels` are scoped to the specific definition
            if include_declaration {
                out.push((def.range, true));
            }
            for r in &self.refs {
                if r.kind == LabelRefKind::Defined(def_idx) {
                    out.push((r.range, false));
                }
            }
        } else {
            let target = &def.name;
            if include_declaration {
                for d in &self.defs {
                    if !d.is_numeric && d.name == *target {
                        out.push((d.range, true));
                    }
                }
            }
            for r in &self.refs {
                if let LabelRefKind::Defined(idx) = r.kind
                    && !self.defs[idx].is_numeric
                    && self.defs[idx].name == *target
                {
                    out.push((r.range, false));
                }
            }
        }
    }

    /// Encodes all label definitions and references into delta-encoded LSP semantic tokens.
    #[must_use]
    pub fn semantic_tokens(&self) -> Vec<SemanticToken> {
        let mut spans: Vec<(u32, u32, u32, u32)> =
            Vec::with_capacity(self.defs.len() + self.refs.len());

        for def in &self.defs {
            let len = def.range.end.character.saturating_sub(def.range.start.character);
            if len > 0 {
                spans.push((
                    def.range.start.line,
                    def.range.start.character,
                    len,
                    TOKEN_MOD_DECLARATION,
                ));
            }
        }
        for r in &self.refs {
            let len = r.range.end.character.saturating_sub(r.range.start.character);
            if len > 0 {
                spans.push((r.range.start.line, r.range.start.character, len, 0));
            }
        }

        spans.sort_by_key(|&(line, start, _, mods)| (line, start, std::cmp::Reverse(mods)));

        let mut tokens = Vec::with_capacity(spans.len());
        let mut prev_line = 0u32;
        let mut prev_start = 0u32;
        let mut last_end: Option<(u32, u32)> = None;

        for (line, start, length, modifiers) in spans {
            // Skip duplicate or overlapping spans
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
                token_type: TOKEN_TYPE_LABEL,
                token_modifiers_bitset: modifiers,
            });
            prev_line = line;
            prev_start = start;
            last_end = Some((line, start + length));
        }

        tokens
    }
}

const fn pos_in_range_strict(pos: Position, range: Range) -> bool {
    pos.line == range.start.line
        && pos.character >= range.start.character
        && pos.character < range.end.character
}

const fn pos_in_range_inclusive(pos: Position, range: Range) -> bool {
    pos.line == range.start.line
        && pos.character >= range.start.character
        && pos.character <= range.end.character
}
