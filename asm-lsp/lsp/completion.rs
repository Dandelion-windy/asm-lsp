//! Context-aware code completion backed by the cached [`DocumentAnalysis`].
//!
//! Supports C preprocessor directives, `#include` header paths, active macros
//! (clangd style with parameter snippets), instructions, registers, directives, and labels.

use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

use lsp_types::{
    CompletionItem, CompletionItemKind, CompletionItemLabelDetails, CompletionList,
    CompletionParams, CompletionTextEdit, Documentation, InsertTextFormat, MarkupContent,
    MarkupKind, Position, Range, TextEdit,
};

use super::{
    DocumentAnalysis, DocumentLabels, TextIndex,
    preprocessor::{MacroDef, MacroOrigin, PreprocessedDoc, lexer::DialectComments},
};
use crate::{
    Completable, CompletionItems, Config, Directive, Instruction, Register, RegisterType,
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

#[must_use]
pub fn instruction_sort_text(instr: &Instruction, label: &str) -> String {
    format!("{:02}_{}", instr.sort_tier, label.to_ascii_lowercase())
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
        ) => 8,
        None => 10,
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

#[must_use]
pub fn directive_sort_text(dir: &Directive, label: &str) -> String {
    format!("{:02}_{}", dir.sort_tier, label.to_ascii_lowercase())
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

fn starts_with_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
    haystack
        .as_bytes()
        .get(..needle.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(needle.as_bytes()))
}

#[must_use]
pub fn get_completes<T: Completable, U: Copy>(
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

const MAX_COMPLETIONS: usize = 500;

fn finish_completions(mut items: Vec<CompletionItem>) -> Option<CompletionList> {
    if items.is_empty() {
        return None;
    }
    items.sort_by(|a, b| {
        a.sort_text
            .as_deref()
            .unwrap_or(&a.label)
            .cmp(b.sort_text.as_deref().unwrap_or(&b.label))
            .then_with(|| a.label.cmp(&b.label))
    });
    items.truncate(MAX_COMPLETIONS);
    Some(CompletionList {
        is_incomplete: true,
        items,
    })
}

fn filtered_comp_list<U: Copy>(
    comps: &[(U, CompletionItem)],
    mut enabled: impl FnMut(U) -> bool,
    prefix: &str,
    edit_range: Range,
    allow_reg_sigil: bool,
) -> Vec<CompletionItem> {
    let mut seen = HashSet::new();
    let stripped_sigil = allow_reg_sigil.then(|| prefix.strip_prefix('%')).flatten();

    comps
        .iter()
        .filter(|(key, comp_item)| {
            if !enabled(*key) {
                return false;
            }
            let direct_match = starts_with_ignore_ascii_case(&comp_item.label, prefix);
            let sigil_match = stripped_sigil.is_some_and(|rest| {
                !comp_item.label.starts_with('%')
                    && starts_with_ignore_ascii_case(&comp_item.label, rest)
            });
            (direct_match || sigil_match) && seen.insert(comp_item.label.as_str())
        })
        .map(|(_, comp_item)| {
            let mut range = edit_range;
            if stripped_sigil.is_some() && !comp_item.label.starts_with('%') {
                range.start.character += 1;
            }
            with_text_edit(comp_item.clone(), range)
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Preprocessor completion (`#directive`, `#include`, `#ifdef`, active macros)
// ---------------------------------------------------------------------------

pub(crate) const PP_DIRECTIVES: &[(&str, &str)] = &[
    ("define", "Define a preprocessor macro"),
    ("include", "Include a header file"),
    ("include_next", "Include next header in search path"),
    ("undef", "Undefine a macro"),
    ("if", "Conditional compilation expression"),
    ("ifdef", "Conditional compilation if macro is defined"),
    ("ifndef", "Conditional compilation if macro is not defined"),
    ("elif", "Else-if conditional branch"),
    ("elifdef", "Else-if macro is defined"),
    ("elifndef", "Else-if macro is not defined"),
    ("else", "Else conditional branch"),
    ("endif", "End conditional block"),
    ("pragma", "Implementation-defined directive (e.g. `#pragma once`)"),
    ("error", "Emit preprocessor error"),
    ("warning", "Emit preprocessor warning"),
    ("line", "Override line number / filename"),
];

enum PreprocessorCompContext<'a> {
    DirectiveKeyword {
        prefix: &'a str,
        edit_range: Range,
    },
    IncludePath {
        is_angled: bool,
        raw_prefix: &'a str,
        name_prefix: &'a str,
        edit_range: Range,
    },
    MacroName {
        prefix: &'a str,
        edit_range: Range,
        allow_snippets: bool,
    },
}

fn analyze_pp_line<'a>(
    line: &'a str,
    cursor_line: u32,
    cursor_byte: usize,
    line_index: &TextIndex,
) -> Option<PreprocessorCompContext<'a>> {
    let before = &line[..cursor_byte];
    let trimmed_start = before.len() - before.trim_start().len();
    let rest = &before[trimmed_start..];
    if !rest.starts_with('#') {
        return None;
    }

    let after_hash_start = trimmed_start + 1;
    let after_hash = &before[after_hash_start..];
    let kw_ws = after_hash.len() - after_hash.trim_start().len();
    let kw_start = after_hash_start + kw_ws;
    let after_kw_ws = &before[kw_start..];

    // Still typing directive keyword (`#def<cursor>` or `#<cursor>`)
    let kw_end_rel = after_kw_ws
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(after_kw_ws.len());
    if kw_end_rel == after_kw_ws.len() {
        return Some(PreprocessorCompContext::DirectiveKeyword {
            prefix: after_kw_ws,
            edit_range: line_index.line_utf16_range(cursor_line, kw_start, cursor_byte),
        });
    }

    let kw = &after_kw_ws[..kw_end_rel];
    let args_start = kw_start + kw_end_rel;
    let args = &before[args_start..];

    // `#include "..."` / `#include <...>` path completion
    if matches!(kw, "include" | "include_next") {
        let trimmed_args = args.trim_start();
        let delim = trimmed_args.as_bytes().first().copied();
        if matches!(delim, Some(b'"' | b'<')) {
            let is_angled = delim == Some(b'<');
            let close = if is_angled { '>' } else { '"' };
            let inside = &trimmed_args[1..];
            if !inside.contains(close) {
                let path_start_byte = cursor_byte - inside.len();
                let (name_prefix, name_start_byte) = inside.rfind('/').map_or(
                    (inside, path_start_byte),
                    |slash| (&inside[slash + 1..], path_start_byte + slash + 1),
                );
                return Some(PreprocessorCompContext::IncludePath {
                    is_angled,
                    raw_prefix: inside,
                    name_prefix,
                    edit_range: line_index.line_utf16_range(
                        cursor_line,
                        name_start_byte,
                        cursor_byte,
                    ),
                });
            }
        }
        return None;
    }

    // Macro name completion in `#ifdef`, `#ifndef`, `#undef`, `#if`, `#elif`, `#define` body
    let allow_snippets = matches!(kw, "if" | "elif" | "define");
    if matches!(
        kw,
        "ifdef" | "ifndef" | "elifdef" | "elifndef" | "undef" | "if" | "elif" | "define"
    ) {
        let tok_start_in_args = args
            .char_indices()
            .rev()
            .take_while(|&(_, c)| c.is_ascii_alphanumeric() || c == '_')
            .last()
            .map_or(args.len(), |(idx, _)| idx);
        let prefix = &args[tok_start_in_args..];
        let tok_start_byte = args_start + tok_start_in_args;

        // Inside `#define NAME` (still naming the macro being defined), do not complete macros
        if kw == "define" && args[..tok_start_in_args].trim().is_empty() {
            return None;
        }
        let in_defined_op = args[..tok_start_in_args]
            .trim_end()
            .trim_end_matches('(')
            .trim_end()
            .ends_with("defined");

        return Some(PreprocessorCompContext::MacroName {
            prefix,
            edit_range: line_index.line_utf16_range(cursor_line, tok_start_byte, cursor_byte),
            allow_snippets: allow_snippets && !in_defined_op,
        });
    }

    None
}

fn complete_pp_directives(prefix: &str, edit_range: Range) -> Vec<CompletionItem> {
    PP_DIRECTIVES
        .iter()
        .filter(|(kw, _)| starts_with_ignore_ascii_case(kw, prefix))
        .map(|(kw, doc)| {
            with_text_edit(
                CompletionItem {
                    label: (*kw).to_string(),
                    kind: Some(CompletionItemKind::KEYWORD),
                    detail: Some((*doc).to_string()),
                    sort_text: Some(format!("00_{kw}")),
                    ..Default::default()
                },
                edit_range,
            )
        })
        .collect()
}

fn complete_include_paths(
    prep: &PreprocessedDoc,
    main_path: Option<&Path>,
    is_angled: bool,
    raw_prefix: &str,
    name_prefix: &str,
    edit_range: Range,
) -> Vec<CompletionItem> {
    let subdir = raw_prefix.rfind('/').map_or("", |slash| &raw_prefix[..slash]);
    let mut seen: HashSet<String> = HashSet::new();
    let mut items = Vec::new();

    for base_dir in prep.include_paths.completion_dirs(is_angled, main_path) {
        let search_dir = if subdir.is_empty() {
            base_dir
        } else {
            base_dir.join(subdir)
        };
        let Ok(entries) = std::fs::read_dir(&search_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(fname) = entry.file_name().into_string() else {
                continue;
            };
            if fname.starts_with('.') || !starts_with_ignore_ascii_case(&fname, name_prefix) {
                continue;
            }
            let is_dir = entry.file_type().is_ok_and(|ft| ft.is_dir());
            let label = if is_dir { format!("{fname}/") } else { fname };
            if !seen.insert(label.clone()) {
                continue;
            }
            let item = CompletionItem {
                label: label.clone(),
                kind: Some(if is_dir {
                    CompletionItemKind::FOLDER
                } else {
                    CompletionItemKind::FILE
                }),
                detail: Some(search_dir.display().to_string()),
                sort_text: Some(format!(
                    "{}_{}",
                    if is_dir { "0" } else { "1" },
                    label.to_ascii_lowercase()
                )),
                ..Default::default()
            };
            items.push(with_text_edit(item, edit_range));
        }
    }

    items
}

fn collect_macro_completions(
    prep: &PreprocessedDoc,
    cursor_line: u32,
    prefix: &str,
    edit_range: Range,
    allow_snippets: bool,
) -> Vec<CompletionItem> {
    let show_dunder = prefix.starts_with('_');

    prep.active_macros_at_line(cursor_line)
        .into_iter()
        .filter(|m| {
            // Match clangd: suppress internal `__*` built-in macros unless the user explicitly types `_`.
            !(m.origin == MacroOrigin::Builtin && m.name.starts_with("__") && !show_dunder)
                && starts_with_ignore_ascii_case(&m.name, prefix)
        })
        .map(|m| build_macro_completion_item(m, edit_range, allow_snippets))
        .collect()
}

fn build_macro_completion_item(
    m: &MacroDef,
    edit_range: Range,
    allow_snippets: bool,
) -> CompletionItem {
    let sig = m.signature_suffix();
    let detail = if m.body_preview.is_empty() {
        Some("#define".to_string())
    } else {
        first_clean_line(&m.body_preview, 80)
    };
    let origin_desc = match &m.origin {
        MacroOrigin::CurrentFile => "macro".to_string(),
        MacroOrigin::Header { path, .. } => path
            .file_name()
            .and_then(|s| s.to_str())
            .map_or_else(|| "macro".to_string(), |f| format!("macro ({f})")),
        MacroOrigin::CommandLine => "macro (-D)".to_string(),
        MacroOrigin::Builtin => "built-in".to_string(),
    };

    let (new_text, insert_text_format) = if allow_snippets
        && let Some(ref params) = m.params
    {
        let mut placeholders: Vec<String> = params
            .iter()
            .enumerate()
            .map(|(i, p)| format!("${{{}:{p}}}", i + 1))
            .collect();
        if let Some(ref va) = m.variadic_param {
            placeholders.push(format!("${{{}:{va}}}", placeholders.len() + 1));
        }
        (
            format!("{}({})", m.name, placeholders.join(", ")),
            Some(InsertTextFormat::SNIPPET),
        )
    } else {
        (m.name.to_string(), None)
    };

    let tier = match m.origin {
        MacroOrigin::CurrentFile => "03",
        MacroOrigin::Header { .. } | MacroOrigin::CommandLine => "04",
        MacroOrigin::Builtin => "09",
    };

    CompletionItem {
        label: m.name.to_string(),
        label_details: Some(CompletionItemLabelDetails {
            detail: sig,
            description: Some(origin_desc),
        }),
        kind: Some(CompletionItemKind::CONSTANT),
        detail,
        documentation: Some(Documentation::MarkupContent(MarkupContent {
            kind: MarkupKind::Markdown,
            value: format!("```c\n{}\n```", m.definition_text),
        })),
        sort_text: Some(format!("{tier}_{}", m.name.to_ascii_lowercase())),
        insert_text_format,
        text_edit: Some(CompletionTextEdit::Edit(TextEdit {
            range: edit_range,
            new_text,
        })),
        ..Default::default()
    }
}

// ---------------------------------------------------------------------------
// Assembly statement context analysis & label completion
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
    cursor_byte: usize,
    line_index: &TextIndex,
    config: &Config,
) -> Option<LineContext<'a>> {
    let before = &line[..cursor_byte];
    let dialect = DialectComments::from_config(config);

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
                if dialect.semicolon_is_comment {
                    return None;
                }
                stmt_start_byte = i + 1;
                i += 1;
            }
            b'#' if dialect.hash_is_comment => return None,
            b'@' if dialect.at_is_comment => return None,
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
    let edit_range = line_index.line_utf16_range(cursor_line, token_start_byte, cursor_byte);

    Some(LineContext {
        token,
        is_head,
        head_token,
        edit_range,
    })
}

fn collect_label_completions(
    doc_labels: &DocumentLabels,
    cursor_pos: Position,
    prefix: &str,
    edit_range: Range,
) -> Vec<CompletionItem> {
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
        if !seen_named.insert(def.name.as_str())
            || !starts_with_ignore_ascii_case(&def.name, prefix)
        {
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

    for (dir_map, suffix, desc) in [
        (&numeric_before, 'b', "local label (backward)"),
        (&numeric_after, 'f', "local label (forward)"),
    ] {
        for (&digits, &line) in dir_map {
            let label = format!("{digits}{suffix}");
            if !starts_with_ignore_ascii_case(&label, prefix) {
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

    items
}

fn head_is_directive_or_macro_directive(
    head: &str,
    prep: &PreprocessedDoc,
    cursor_line: u32,
) -> bool {
    if head.starts_with('.') || head.starts_with('%') {
        return true;
    }
    prep.active_macro_by_name(head, cursor_line)
        .is_some_and(|m| m.body_preview.starts_with('.') || m.body_preview.starts_with('%'))
}

/// Computes completions backed by the cached [`DocumentAnalysis`].
#[must_use]
pub fn get_comp_resp_analyzed(
    curr_doc: &str,
    params: &CompletionParams,
    analysis: &DocumentAnalysis,
    completion_items: &CompletionItems,
    main_path: Option<&Path>,
    supports_snippets: bool,
) -> Option<CompletionList> {
    let cursor_pos = params.text_document_position.position;
    let cursor_line = cursor_pos.line;
    let config = &analysis.resolved.config;
    let prep = &analysis.preprocessed;
    let line = prep.line_index.line_text(curr_doc, cursor_line).unwrap_or("");
    let cursor_byte = prep.line_index.line_col_to_byte(curr_doc, cursor_pos);

    // 0. Preprocessor directive line (`#define`, `#include "..."`, `#ifdef`, `#if`, ...)
    if let Some(pp_ctx) = analyze_pp_line(line, cursor_line, cursor_byte, &prep.line_index) {
        let items = match pp_ctx {
            PreprocessorCompContext::DirectiveKeyword { prefix, edit_range } => {
                complete_pp_directives(prefix, edit_range)
            }
            PreprocessorCompContext::IncludePath {
                is_angled,
                raw_prefix,
                name_prefix,
                edit_range,
            } => complete_include_paths(
                prep,
                main_path,
                is_angled,
                raw_prefix,
                name_prefix,
                edit_range,
            ),
            PreprocessorCompContext::MacroName {
                prefix,
                edit_range,
                allow_snippets,
            } => collect_macro_completions(
                prep,
                cursor_line,
                prefix,
                edit_range,
                supports_snippets && allow_snippets,
            ),
        };
        return finish_completions(items);
    }

    let ctx = analyze_line_context(line, cursor_line, cursor_byte, &prep.line_index, config)?;

    // 1. `.` or `%` prefixed assembler directive at statement head
    if ctx.is_head && ctx.token.starts_with(['.', '%']) {
        return finish_completions(filtered_comp_list(
            &completion_items.directives,
            |a| config.is_assembler_enabled(a),
            ctx.token,
            ctx.edit_range,
            false,
        ));
    }

    // 2. Explicit register sigil (`%` in x86/x86-64 GAS) in operand position
    if !ctx.is_head && ctx.token.starts_with('%') {
        let items = filtered_comp_list(
            &completion_items.registers,
            |a| config.is_isa_enabled(a),
            ctx.token,
            ctx.edit_range,
            true,
        );
        if !items.is_empty() {
            return finish_completions(items);
        }
    }

    // 3. Statement head: instructions + directives + active macros
    if ctx.is_head {
        let mut items = filtered_comp_list(
            &completion_items.instructions,
            |a| config.is_isa_enabled(a),
            ctx.token,
            ctx.edit_range,
            false,
        );
        items.extend(filtered_comp_list(
            &completion_items.directives,
            |a| config.is_assembler_enabled(a),
            ctx.token,
            ctx.edit_range,
            false,
        ));
        items.extend(collect_macro_completions(
            prep,
            cursor_line,
            ctx.token,
            ctx.edit_range,
            supports_snippets,
        ));
        return finish_completions(items);
    }

    // 4. Operand position: registers (unless head is a directive) + labels + active macros
    let mut items = if head_is_directive_or_macro_directive(ctx.head_token, prep, cursor_line) {
        Vec::new()
    } else {
        filtered_comp_list(
            &completion_items.registers,
            |a| config.is_isa_enabled(a),
            ctx.token,
            ctx.edit_range,
            true,
        )
    };

    items.extend(collect_label_completions(
        &analysis.labels,
        cursor_pos,
        ctx.token,
        ctx.edit_range,
    ));
    items.extend(collect_macro_completions(
        prep,
        cursor_line,
        ctx.token,
        ctx.edit_range,
        supports_snippets,
    ));

    finish_completions(items)
}
