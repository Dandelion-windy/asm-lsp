//! Physical-to-logical C preprocessor lexer with exact UTF-16 source spans
//! and assembly-dialect comment awareness.

use std::sync::Arc;

use lsp_types::Range;

use crate::{Arch, Assembler, Config, TextIndex};

/// Assembly dialect comment settings for non-directive lines.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DialectComments {
    pub semicolon_is_comment: bool,
    pub hash_is_comment: bool,
    pub at_is_comment: bool,
}

impl DialectComments {
    /// Pure C comment rules (`/* ... */` and `// ...` only), used for `.h` headers and `#` directives.
    pub const C_ONLY: Self = Self {
        semicolon_is_comment: false,
        hash_is_comment: false,
        at_is_comment: false,
    };

    #[must_use]
    pub const fn from_config(config: &Config) -> Self {
        Self {
            semicolon_is_comment: matches!(
                config.assembler,
                Assembler::Nasm | Assembler::Masm | Assembler::Fasm | Assembler::Avr
            ) || matches!(config.instruction_set, Arch::Avr),
            hash_is_comment: matches!(config.assembler, Assembler::Gas)
                && !matches!(config.instruction_set, Arch::ARM | Arch::ARM64),
            at_is_comment: matches!(config.instruction_set, Arch::ARM),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PPTokenKind {
    Ident,
    Number,
    StringLit,
    CharLit,
    /// Angle-bracket header name (`<foo/bar.h>`) in `#include` / `#include_next`.
    HeaderName,
    Punct,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PPToken {
    pub kind: PPTokenKind,
    pub text: Arc<str>,
    pub range: Range,
    pub leading_space: bool,
}

#[derive(Debug, Clone)]
pub struct LogicalLine {
    pub start_line: u32,
    pub end_line: u32,
    pub raw_start_byte: usize,
    pub code_end_byte: usize,
    pub is_directive: bool,
    pub tokens: Vec<PPToken>,
}

#[derive(Debug)]
pub struct LexedFile {
    pub text: String,
    pub lines: Vec<LogicalLine>,
    /// Classic `#ifndef GUARD / #define GUARD ... #endif` include guard if present.
    pub include_guard: Option<Arc<str>>,
}

const fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

const fn is_ident_cont(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

pub(crate) fn is_pp_directive_keyword(word: &str) -> bool {
    crate::lsp::completion::PP_DIRECTIVES
        .iter()
        .any(|&(kw, _)| kw == word)
}

/// Standalone ELF section/symbol `@attribute` names that may follow whitespace on ARM32
/// (relocation modifiers like `sym@PLT` are already excluded by adjacency before this check).
pub(crate) fn is_elf_attribute(s: &str) -> bool {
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
    )
}

/// Checks whether `bytes[i..]` is a `\` line continuation (`\` + optional `[ \t]*` + `\r?\n`),
/// returning the byte index immediately after the newline if so.
fn line_continuation_end(bytes: &[u8], i: usize) -> Option<usize> {
    if bytes.get(i).copied() != Some(b'\\') {
        return None;
    }
    let mut j = i + 1;
    while j < bytes.len() && matches!(bytes[j], b' ' | b'\t') {
        j += 1;
    }
    if j < bytes.len() && bytes[j] == b'\r' {
        j += 1;
    }
    if j < bytes.len() && bytes[j] == b'\n' {
        Some(j + 1)
    } else {
        None
    }
}

/// Advances across a single logical character (skipping any embedded `\` + newline splice).
fn next_logical_byte(bytes: &[u8], mut i: usize) -> usize {
    while let Some(after) = line_continuation_end(bytes, i) {
        i = after;
    }
    i
}

fn skip_hws_spliced(bytes: &[u8], mut i: usize) -> usize {
    loop {
        i = next_logical_byte(bytes, i);
        if i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
            i += 1;
        } else {
            return i;
        }
    }
}

/// Checks if a logical line starting at `bytes[line_start..]` begins with `# <directive_kw>`.
fn peek_directive_keyword(src: &str, i: usize) -> Option<&str> {
    let bytes = src.as_bytes();
    let i = skip_hws_spliced(bytes, i);
    if bytes.get(i).copied() != Some(b'#') {
        return None;
    }
    let mut i = skip_hws_spliced(bytes, i + 1);
    if i >= bytes.len() || !is_ident_start(bytes[i]) {
        return None;
    }
    let kw_start = i;
    while i < bytes.len() && is_ident_cont(bytes[i]) {
        i += 1;
    }
    let kw = &src[kw_start..i];
    is_pp_directive_keyword(kw).then_some(kw)
}

/// Lexes an entire source file into logical lines of C preprocessor tokens.
#[must_use]
pub fn lex_file(text: String, dialect: DialectComments) -> LexedFile {
    let line_index = TextIndex::new(&text);
    lex_file_with_index(text, &line_index, dialect)
}

/// Lexes a source file reusing an already-computed [`TextIndex`].
#[must_use]
pub fn lex_file_with_index(
    text: String,
    line_index: &TextIndex,
    dialect: DialectComments,
) -> LexedFile {
    let lines = lex_lines(&text, line_index, dialect);
    let include_guard = detect_include_guard(&lines);
    LexedFile {
        text,
        lines,
        include_guard,
    }
}

/// Lexes a short C macro body snippet (e.g. from `-D` or compiler `-dM`) into `PPToken`s.
#[must_use]
pub fn lex_snippet(text: &str) -> Vec<PPToken> {
    let line_index = TextIndex::new(text);
    let mut out = Vec::new();
    for line in lex_lines(text, &line_index, DialectComments::C_ONLY) {
        out.extend(line.tokens);
    }
    out
}

fn lex_lines(src: &str, line_index: &TextIndex, dialect: DialectComments) -> Vec<LogicalLine> {
    let bytes = src.as_bytes();
    let len = bytes.len();

    let mut result = Vec::new();
    let mut i = 0usize;
    let mut in_block_comment = false;

    while i < len {
        let raw_start_byte = i;
        let start_line = line_index.line_of(raw_start_byte);

        // Determine whether this logical line is a C preprocessor directive.
        let directive_kw = if in_block_comment {
            None
        } else {
            peek_directive_keyword(src, i)
        };
        let is_directive = directive_kw.is_some();
        let expect_header_name = matches!(directive_kw, Some("include" | "include_next"));
        let line_dialect = if is_directive {
            DialectComments::C_ONLY
        } else {
            dialect
        };

        let mut tokens: Vec<PPToken> = Vec::new();
        let mut saw_space = false;
        let mut code_end_byte: Option<usize> = None;

        while i < len {
            if in_block_comment {
                if bytes[i] == b'*' && i + 1 < len && bytes[i + 1] == b'/' {
                    in_block_comment = false;
                    saw_space = true;
                    i += 2;
                } else if bytes[i] == b'\n' && tokens.is_empty() {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
                continue;
            }

            if let Some(after) = line_continuation_end(bytes, i) {
                i = after;
                continue;
            }

            let b = bytes[i];
            if let Some(next_i) = eol_len(bytes, i) {
                i += next_i;
                break;
            }
            if b == b' ' || b == b'\t' || b == 0x0b || b == 0x0c {
                saw_space = true;
                i += 1;
                continue;
            }

            // C line comment `// ...` (respecting backslash continuation)
            if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
                code_end_byte.get_or_insert(i);
                i += 2;
                while i < len {
                    if let Some(after) = line_continuation_end(bytes, i) {
                        i = after;
                        continue;
                    }
                    if let Some(step) = eol_len(bytes, i) {
                        i += step;
                        break;
                    }
                    i += 1;
                }
                break;
            }

            // C block comment `/* ... */`
            if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
                in_block_comment = true;
                saw_space = true;
                i += 2;
                continue;
            }

            // Assembly dialect line comments (non-directive lines only)
            if (b == b';' && line_dialect.semicolon_is_comment)
                || (b == b'#' && line_dialect.hash_is_comment)
            {
                code_end_byte.get_or_insert(i);
                i = skip_to_eol(bytes, i);
                break;
            }
            if b == b'@' && line_dialect.at_is_comment {
                let prev_adjacent_ident = !saw_space
                    && tokens
                        .last()
                        .is_some_and(|t| matches!(t.kind, PPTokenKind::Ident | PPTokenKind::Number));
                if !prev_adjacent_ident {
                    let mut j = i + 1;
                    while j < len && is_ident_cont(bytes[j]) {
                        j += 1;
                    }
                    if !is_elf_attribute(&src[i + 1..j]) {
                        code_end_byte.get_or_insert(i);
                        i = skip_to_eol(bytes, i);
                        break;
                    }
                }
            }

            // `<header.h>` immediately following `#include` / `#include_next`
            if expect_header_name && tokens.len() == 2 && b == b'<' {
                let start = i;
                i += 1;
                while i < len && bytes[i] != b'>' && bytes[i] != b'\n' && bytes[i] != b'\r' {
                    i += 1;
                }
                if i < len && bytes[i] == b'>' {
                    i += 1;
                }
                tokens.push(PPToken {
                    kind: PPTokenKind::HeaderName,
                    text: Arc::from(&src[start..i]),
                    range: Range {
                        start: line_index.position_at(start),
                        end: line_index.position_at(i),
                    },
                    leading_space: saw_space,
                });
                saw_space = false;
                continue;
            }

            // String literals `"..."` and backtick literals `` `...` ``
            if b == b'"' || b == b'`' {
                let quote = b;
                let start = i;
                let mut text_buf = String::new();
                let mut spliced = false;
                i += 1;
                while i < len {
                    if let Some(after) = line_continuation_end(bytes, i) {
                        if !spliced {
                            text_buf.push_str(&src[start..i]);
                            spliced = true;
                        }
                        i = after;
                        continue;
                    }
                    if bytes[i] == b'\n' || bytes[i] == b'\r' {
                        break;
                    }
                    if bytes[i] == b'\\' && i + 1 < len {
                        if spliced {
                            text_buf.push_str(&src[i..i + 2]);
                        }
                        i += 2;
                        continue;
                    }
                    let ch = bytes[i];
                    if spliced {
                        text_buf.push(ch as char);
                    }
                    i += 1;
                    if ch == quote {
                        break;
                    }
                }
                let text: Arc<str> = if spliced {
                    Arc::from(text_buf)
                } else {
                    Arc::from(&src[start..i])
                };
                tokens.push(PPToken {
                    kind: PPTokenKind::StringLit,
                    text,
                    range: Range {
                        start: line_index.position_at(start),
                        end: line_index.position_at(i),
                    },
                    leading_space: saw_space,
                });
                saw_space = false;
                continue;
            }

            // Single-quoted character literal `'...'` (with GAS `'c` unclosed fallback)
            if b == b'\'' {
                let start = i;
                let mut j = i + 1;
                let mut closed = false;
                while j < len && bytes[j] != b'\n' && bytes[j] != b'\r' {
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
                i = if closed { j } else { (i + 2).min(len) };
                tokens.push(PPToken {
                    kind: PPTokenKind::CharLit,
                    text: Arc::from(&src[start..i]),
                    range: Range {
                        start: line_index.position_at(start),
                        end: line_index.position_at(i),
                    },
                    leading_space: saw_space,
                });
                saw_space = false;
                continue;
            }

            // Identifiers `[A-Za-z_][A-Za-z0-9_]*`
            if is_ident_start(b) {
                let start = i;
                let (end, text) = scan_spliced(src, bytes, i, |c, _| is_ident_cont(c));
                i = end;
                tokens.push(PPToken {
                    kind: PPTokenKind::Ident,
                    text,
                    range: Range {
                        start: line_index.position_at(start),
                        end: line_index.position_at(end),
                    },
                    leading_space: saw_space,
                });
                saw_space = false;
                continue;
            }

            // Preprocessing numbers: `[0-9]` or `.[0-9]`
            if b.is_ascii_digit()
                || (b == b'.' && i + 1 < len && bytes[i + 1].is_ascii_digit())
            {
                let start = i;
                let (end, text) = scan_spliced(src, bytes, i, |c, prev| {
                    c.is_ascii_alphanumeric()
                        || c == b'_'
                        || c == b'.'
                        || (matches!(c, b'+' | b'-') && matches!(prev, b'e' | b'E' | b'p' | b'P'))
                });
                i = end;
                tokens.push(PPToken {
                    kind: PPTokenKind::Number,
                    text,
                    range: Range {
                        start: line_index.position_at(start),
                        end: line_index.position_at(end),
                    },
                    leading_space: saw_space,
                });
                saw_space = false;
                continue;
            }

            // Multi-char C punctuators
            let start = i;
            let punct_len = multi_char_punct_len(bytes, i);
            if punct_len > 0 {
                i += punct_len;
            } else {
                let ch_len = src[i..].chars().next().map_or(1, char::len_utf8);
                i += ch_len;
            }
            tokens.push(PPToken {
                kind: PPTokenKind::Punct,
                text: Arc::from(&src[start..i]),
                range: Range {
                    start: line_index.position_at(start),
                    end: line_index.position_at(i),
                },
                leading_space: saw_space,
            });
            saw_space = false;
        }

        if !tokens.is_empty() {
            let raw_end_byte = trim_eol(bytes, raw_start_byte, i);
            let end_line = line_index.line_of(raw_end_byte);
            let code_end = code_end_byte.map_or(raw_end_byte, |c| c.min(raw_end_byte));
            result.push(LogicalLine {
                start_line,
                end_line,
                raw_start_byte,
                code_end_byte: code_end,
                is_directive,
                tokens,
            });
        }
    }

    result
}

fn scan_spliced(
    src: &str,
    bytes: &[u8],
    start: usize,
    mut accept: impl FnMut(u8, u8) -> bool,
) -> (usize, Arc<str>) {
    let len = bytes.len();
    let mut i = start;
    let mut prev = 0u8;
    let mut spliced: Option<String> = None;

    while i < len {
        if let Some(after) = line_continuation_end(bytes, i) {
            if spliced.is_none() {
                spliced = Some(src[start..i].to_string());
            }
            i = after;
            continue;
        }
        let b = bytes[i];
        if i > start && !accept(b, prev) {
            break;
        }
        if let Some(ref mut buf) = spliced {
            buf.push(b as char);
        }
        prev = b;
        i += 1;
    }

    let text = spliced.map_or_else(|| Arc::from(&src[start..i]), Arc::from);
    (i, text)
}

const fn multi_char_punct_len(bytes: &[u8], i: usize) -> usize {
    let rem = bytes.len() - i;
    if rem >= 3 && bytes[i] == b'.' && bytes[i + 1] == b'.' && bytes[i + 2] == b'.' {
        return 3;
    }
    if rem >= 2 {
        match (bytes[i], bytes[i + 1]) {
            (b'#', b'#')
            | (b'<', b'<' | b'=')
            | (b'>', b'>' | b'=')
            | (b'=' | b'!', b'=')
            | (b'&', b'&')
            | (b'|', b'|') => return 2,
            _ => {}
        }
    }
    0
}

const fn eol_len(bytes: &[u8], i: usize) -> Option<usize> {
    match bytes[i] {
        b'\n' => Some(1),
        b'\r' => Some(if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
            2
        } else {
            1
        }),
        _ => None,
    }
}

const fn skip_to_eol(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() {
        if let Some(step) = eol_len(bytes, i) {
            return i + step;
        }
        i += 1;
    }
    i
}

const fn trim_eol(bytes: &[u8], start: usize, mut end: usize) -> usize {
    if end > start && bytes[end - 1] == b'\n' {
        end -= 1;
    }
    if end > start && bytes[end - 1] == b'\r' {
        end -= 1;
    }
    end
}

/// Detects the classic header include-guard pattern:
/// ```c
/// #ifndef GUARD
/// #define GUARD
/// ...
/// #endif
/// ```
fn detect_include_guard(lines: &[LogicalLine]) -> Option<Arc<str>> {
    if lines.len() < 3 {
        return None;
    }
    let first = &lines[0];
    let second = &lines[1];
    let last = &lines[lines.len() - 1];

    if !first.is_directive || !second.is_directive || !last.is_directive {
        return None;
    }
    if first.tokens.len() != 3
        || first.tokens[1].text.as_ref() != "ifndef"
        || first.tokens[2].kind != PPTokenKind::Ident
    {
        return None;
    }
    let guard = &first.tokens[2].text;
    if second.tokens.len() < 3
        || second.tokens[1].text.as_ref() != "define"
        || second.tokens[2].text != *guard
    {
        return None;
    }
    if last.tokens[1].text.as_ref() != "endif" {
        return None;
    }

    // Verify the initial `#ifndef` stays open (depth > 0) all the way until `last`
    let mut depth = 1u32;
    for line in &lines[1..lines.len() - 1] {
        if !line.is_directive {
            continue;
        }
        match line.tokens[1].text.as_ref() {
            "if" | "ifdef" | "ifndef" => depth += 1,
            "endif" => {
                depth -= 1;
                if depth == 0 {
                    return None;
                }
            }
            "else" | "elif" | "elifdef" | "elifndef" if depth == 1 => return None,
            _ => {}
        }
    }

    (depth == 1).then(|| Arc::clone(guard))
}
