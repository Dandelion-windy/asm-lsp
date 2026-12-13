//! Clangd-style documentation hover and signature help.
//!
//! Covers C preprocessor macros (with expansions, constant values, and underlying
//! assembly docs), `#include` headers, labels, instructions, registers, directives,
//! symbol demangling, function-like macro signature help, and raw/macro-expanded
//! instruction signature help.

use std::{
    collections::{HashMap, HashSet},
    fmt::{Display, Write as _},
    path::Path,
};

use lsp_types::{
    Documentation, Hover, HoverContents, HoverParams, MarkupContent, MarkupKind,
    ParameterInformation, ParameterLabel, Position, Range, SignatureHelp, SignatureHelpParams,
    SignatureInformation,
};
use symbolic::{
    common::{Language, Name, NameMangling},
    demangle::{Demangle, DemangleOptions},
};

use super::{
    DocumentAnalysis, DocumentLabels, LabelDef, TextIndex, is_arm_cond, path_to_uri,
    preprocessor::{
        IncludeDirective, MacroDef, MacroHit, MacroOrigin, MacroRef, MacroRefKind,
        lexer::DialectComments,
    },
};
use crate::{
    Arch, Assembler, Config, Directive, Instruction, NameToInstructionMap, ServerStore,
};

const MAX_EXPANSION_LINES: usize = 32;
const MAX_EXPANSION_CHARS: usize = 2000;

const fn markdown_hover(value: String, range: Option<Range>) -> Hover {
    Hover {
        contents: HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value,
        }),
        range,
    }
}

fn demangle_symbol(word: &str) -> Option<String> {
    Name::new(word, NameMangling::Mangled, Language::Unknown).demangle(DemangleOptions::complete())
}

/// Produces a hover response backed by the cached [`DocumentAnalysis`].
#[must_use]
pub fn get_hover_resp_analyzed(
    params: &HoverParams,
    content: &str,
    analysis: &DocumentAnalysis,
    store: &ServerStore,
) -> Option<Hover> {
    let pos = params.text_document_position_params.position;
    let config = &analysis.resolved.config;
    let prep = &analysis.preprocessed;

    // 1. C preprocessor macro definition or reference (clangd style)
    if let Some(hit) = prep.macro_hit_at(pos) {
        return Some(format_macro_hover(hit, prep, config, store));
    }

    // 2. Direct `#include "..."` or `#include <...>` header hover (clangd style)
    if let Some(inc) = prep.include_at(pos) {
        return Some(format_include_hover(inc));
    }

    // 3. Inactive `#if` / `#ifdef` region: match clangd by suppressing symbol hover
    if prep.is_line_inactive(pos.line) {
        return None;
    }

    // 4. Label definition or reference (including macro-generated labels like `SYM_FUNC_START(fn)`)
    if let Some(def) = analysis.labels.definition_at(pos) {
        return Some(format_label_hover(
            def,
            content,
            &prep.line_index,
            &analysis.labels,
        ));
    }

    // 5. Instruction, directive, register, or C++ demangled symbol
    let (word, cursor_offset) = prep.line_index.word_at_position(content, pos);
    lookup_asm_doc_markdown(word, cursor_offset, config, store)
        .or_else(|| demangle_symbol(word))
        .map(|md| markdown_hover(md, None))
}

fn lookup_asm_doc_markdown(
    word: &str,
    cursor_offset: usize,
    config: &Config,
    store: &ServerStore,
) -> Option<String> {
    get_instr_hover_md(word, &store.names_to_info.instructions, config)
        .or_else(|| lookup_directive_md(word, &store.names_to_info.directives, config))
        .or_else(|| lookup_register_md(word, cursor_offset, config, store))
}

fn lookup_directive_md(
    word: &str,
    dir_map: &HashMap<(Assembler, String), Directive>,
    config: &Config,
) -> Option<String> {
    let lc = word.to_ascii_lowercase();
    dir_map
        .get(&(config.assembler, lc))
        .or_else(|| {
            config
                .is_assembler_enabled(Assembler::Nasm)
                .then(|| dir_map.get(&(config.assembler, format!("%{}", word.to_ascii_lowercase()))))
                .flatten()
        })
        .map(ToString::to_string)
}

fn lookup_register_md(
    word: &str,
    cursor_offset: usize,
    config: &Config,
    store: &ServerStore,
) -> Option<String> {
    if config.is_isa_enabled(Arch::ARM64)
        && let Some(dot) = word.find('.')
    {
        return if cursor_offset <= dot {
            get_doc_md_by_arch(&word[..dot], &store.names_to_info.registers, config)
        } else if let (Some(letter), Some(num)) = (word.get(dot + 2..), word.get(1..dot)) {
            let lower_register = format!("{letter}{num}");
            get_doc_md_by_arch(&lower_register, &store.names_to_info.registers, config)
        } else {
            None
        };
    }
    get_doc_md_by_arch(word, &store.names_to_info.registers, config)
}

// ---------------------------------------------------------------------------
// Clangd-style Macro & Header Hover Formatting
// ---------------------------------------------------------------------------

fn format_macro_hover(
    hit: MacroHit,
    prep: &super::preprocessor::PreprocessedDoc,
    config: &Config,
    store: &ServerStore,
) -> Hover {
    let (mdef, mref, range): (&MacroDef, Option<&MacroRef>, Option<Range>) = match hit {
        MacroHit::Def(id) => {
            let def = &prep.macros[id.0];
            (def, None, def.name_range)
        }
        MacroHit::Ref(idx) => {
            let r = &prep.refs[idx];
            (&prep.macros[r.macro_id.0], Some(r), Some(r.range))
        }
    };

    let mut out = format!("### macro `{}`", mdef.name);

    match &mdef.origin {
        MacroOrigin::CurrentFile => {
            if let (Some(_), Some(nr)) = (mref, mdef.name_range) {
                write!(&mut out, "\n\ndefined at line {}", nr.start.line + 1).unwrap();
            }
        }
        MacroOrigin::Header { path, line } => {
            let fname = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or_else(|| path.to_str().unwrap_or(""));
            if let Some(uri) = path_to_uri(path) {
                write!(
                    &mut out,
                    "\n\ndefined in [{fname}:{}]({}#L{})",
                    line + 1,
                    uri.as_str(),
                    line + 1
                )
                .unwrap();
            } else {
                write!(&mut out, "\n\ndefined in `{fname}:{}`", line + 1).unwrap();
            }
        }
        MacroOrigin::CommandLine => {
            out.push_str("\n\ndefined on command line");
        }
        MacroOrigin::Builtin => {
            out.push_str("\n\nbuilt-in macro");
        }
    }

    write!(&mut out, "\n\n---\n```c\n{}\n```", mdef.definition_text).unwrap();

    if let Some(r) = mref
        && r.kind == MacroRefKind::Invocation
        && let Some(ref expanded) = r.expanded_text
    {
        let trimmed = expanded.trim();
        if let Some(cv) = r.const_value {
            let decimal = if cv.unsigned {
                cv.bits.to_string()
            } else {
                cv.as_i64().to_string()
            };
            if trimmed == decimal {
                write!(&mut out, "\n\n---\nValue: {}", cv.format_hover()).unwrap();
            } else {
                write!(
                    &mut out,
                    "\n\n---\nExpands to: `{trimmed}`\n\nValue: {}",
                    cv.format_hover()
                )
                .unwrap();
            }
        } else if trimmed.is_empty() {
            out.push_str("\n\n---\nExpands to *(empty)*");
        } else {
            let formatted = format_expansion_block(trimmed, config);
            write!(&mut out, "\n\n---\nExpands to:\n```asm\n{formatted}\n```").unwrap();

            // If the macro expands to a single assembly instruction, register, or directive,
            // append its official assembly documentation right below (asm-lsp + clangd synergy).
            if !trimmed.contains(char::is_whitespace)
                && let Some(asm_md) = lookup_asm_doc_markdown(trimmed, 0, config, store)
            {
                write!(&mut out, "\n\n---\n{asm_md}").unwrap();
            }
        }
    }

    markdown_hover(out, range)
}

fn format_expansion_block(expanded: &str, config: &Config) -> String {
    if DialectComments::from_config(config).semicolon_is_comment || !expanded.contains(';') {
        return truncate_chars(expanded, MAX_EXPANSION_CHARS);
    }

    let parts: Vec<&str> = expanded
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if parts.len() <= 1 {
        return truncate_chars(expanded, MAX_EXPANSION_CHARS);
    }

    let ends_with_semi = expanded.trim_end().ends_with(';');
    let mut out = String::new();
    for (idx, stmt) in parts.iter().enumerate() {
        if idx >= MAX_EXPANSION_LINES || out.len() + stmt.len() + 2 > MAX_EXPANSION_CHARS {
            let remaining = parts.len() - idx;
            let _ = write!(&mut out, "// ... (+{remaining} more statements)");
            return out;
        }
        out.push_str(stmt);
        if idx + 1 < parts.len() || ends_with_semi {
            out.push(';');
        }
        out.push('\n');
    }
    out.trim_end().to_string()
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{} ...", &s[..end])
}

fn format_include_hover(inc: &IncludeDirective) -> Hover {
    let display_name = Path::new(&inc.raw_path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(&inc.raw_path);
    let body = inc.resolved.as_ref().map_or_else(
        || {
            format!(
                "### header `{display_name}`\n\n---\nHeader not found in include search paths"
            )
        },
        |path| {
            path_to_uri(path).map_or_else(
                || format!("### header `{display_name}`\n\n---\n`{}`", path.display()),
                |uri| {
                    format!(
                        "### header `{display_name}`\n\n---\n[{}]({})",
                        path.display(),
                        uri.as_str()
                    )
                },
            )
        },
    );
    markdown_hover(body, Some(inc.path_range))
}

// ---------------------------------------------------------------------------
// Instruction / Directive / Register / Label Hover Helpers
// ---------------------------------------------------------------------------

fn lookup_by_arch<'a, T>(
    word: &str,
    map: &'a HashMap<(Arch, String), T>,
    config: &Config,
) -> Vec<&'a T> {
    config
        .instruction_set
        .concrete()
        .iter()
        .filter_map(|&arch| map.get(&(arch, word.to_string())))
        .collect()
}

fn gas_x86_mnemonic_alias(word: &str) -> Option<&'static str> {
    match word {
        "cbtw" => Some("cbw"),
        "cwtl" => Some("cwde"),
        "cltq" => Some("cdqe"),
        "cwtd" => Some("cwd"),
        "cltd" => Some("cdq"),
        "cqto" => Some("cqo"),
        "movsbw" | "movsbl" | "movswl" | "movsbq" | "movswq" => Some("movsx"),
        "movslq" => Some("movsxd"),
        "movzbw" | "movzbl" | "movzwl" | "movzbq" | "movzwq" => Some("movzx"),
        "movabs" | "movabsb" | "movabsw" | "movabsl" | "movabsq" => Some("mov"),
        "cmpsl" => Some("cmpsd"),
        "lodsl" => Some("lodsd"),
        "movsl" => Some("movsd"),
        "scasl" => Some("scasd"),
        "stosl" => Some("stosd"),
        "insl" => Some("insd"),
        "outsl" => Some("outsd"),
        "pushfl" => Some("pushfd"),
        "popfl" => Some("popfd"),
        "iretl" => Some("iretd"),
        _ => None,
    }
}

fn search_for_instr_by_arch<'a>(
    word: &str,
    map: &'a NameToInstructionMap,
    config: &Config,
) -> Vec<&'a Instruction> {
    let direct = lookup_by_arch(word, map, config);
    if !direct.is_empty() {
        return direct;
    }
    match config.instruction_set {
        Arch::X86 | Arch::X86_64 | Arch::X86_AND_X86_64 => {
            let try_name = |name: &str| lookup_by_arch(name, map, config);
            if let Some(alias) = gas_x86_mnemonic_alias(word) {
                let res = try_name(alias);
                if !res.is_empty() {
                    return res;
                }
            }
            // Far `lcall`/`ljmp`/`lret` (with optional `[wlq]` suffix)
            if let Some(rest) = word.strip_prefix('l') {
                let base = if matches!(rest, "call" | "jmp" | "ret") {
                    Some(rest)
                } else {
                    rest.strip_suffix(['w', 'l', 'q'])
                        .filter(|b| matches!(*b, "call" | "jmp" | "ret"))
                };
                if let Some(base) = base {
                    let res = try_name(base);
                    if !res.is_empty() {
                        return res;
                    }
                }
            }
            // AT&T operand-size suffix (`b`/`w`/`l`/`q`) and x87 suffixes (`ll`/`s`/`t`)
            if word.len() >= 3 {
                if let Some(base) = word.strip_suffix(['b', 'w', 'l', 'q']) {
                    let res = try_name(base);
                    if !res.is_empty() {
                        return res;
                    }
                }
                if word.starts_with('f')
                    && let Some(base) = word
                        .strip_suffix("ll")
                        .or_else(|| word.strip_suffix(['s', 't']))
                {
                    let res = try_name(base);
                    if !res.is_empty() {
                        return res;
                    }
                }
            }
            Vec::new()
        }
        Arch::ARM64 => {
            if let Some(cond) = word.strip_prefix("b.")
                && is_arm_cond(cond)
            {
                return map.get(&(Arch::ARM64, "b".to_string())).into_iter().collect();
            }
            Vec::new()
        }
        Arch::ARM => {
            if word.len() >= 3
                && let Some((base, cond)) = word.split_at_checked(word.len() - 2)
                && is_arm_cond(cond)
            {
                return map.get(&(Arch::ARM, base.to_string())).into_iter().collect();
            }
            Vec::new()
        }
        _ => Vec::new(),
    }
}

fn format_instr_hover_md(instrs: &[&Instruction]) -> Option<String> {
    match instrs {
        [] => None,
        [single] => Some(single.to_string()),
        [x86, x86_64]
            if x86.arch == Arch::X86
                && x86_64.arch == Arch::X86_64
                && x86.summary == x86_64.summary =>
        {
            let mut out = format!("{} [x86/x86-64]\n{}\n", x86_64.name, x86_64.summary);
            if x86.asm_templates == x86_64.asm_templates {
                if !x86_64.asm_templates.is_empty() {
                    out.push_str("\n## Templates\n\n");
                    for tpl in &x86_64.asm_templates {
                        writeln!(&mut out, " + `{tpl}`").unwrap();
                    }
                }
            } else {
                if !x86_64.asm_templates.is_empty() {
                    out.push_str("\n## Templates (x86-64)\n\n");
                    for tpl in &x86_64.asm_templates {
                        writeln!(&mut out, " + `{tpl}`").unwrap();
                    }
                }
                let x86_only: Vec<&String> = x86
                    .asm_templates
                    .iter()
                    .filter(|t| !x86_64.asm_templates.contains(t))
                    .collect();
                if !x86_only.is_empty() {
                    out.push_str("\n## Templates (x86 32-bit only)\n\n");
                    for tpl in x86_only {
                        writeln!(&mut out, " + `{tpl}`").unwrap();
                    }
                }
            }
            if let Some(url) = x86_64.url.as_ref().or(x86.url.as_ref()) {
                write!(&mut out, "\nMore info: {url}").unwrap();
            }
            Some(out.trim_end().to_string())
        }
        many => Some(
            many.iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n\n"),
        ),
    }
}

fn get_instr_hover_md(
    word: &str,
    map: &NameToInstructionMap,
    config: &Config,
) -> Option<String> {
    let hovered_word = word.to_ascii_lowercase();
    format_instr_hover_md(&search_for_instr_by_arch(&hovered_word, map, config))
}

fn get_doc_md_by_arch<T: Display>(
    word: &str,
    map: &HashMap<(Arch, String), T>,
    config: &Config,
) -> Option<String> {
    let hovered_word = word.to_ascii_lowercase();
    let matches = lookup_by_arch(&hovered_word, map, config);
    (!matches.is_empty()).then(|| {
        matches
            .into_iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n\n")
    })
}

fn format_label_hover(
    def: &LabelDef,
    content: &str,
    line_index: &TextIndex,
    labels: &DocumentLabels,
) -> Hover {
    if let Some(ref data) = def.data_preview {
        return markdown_hover(format!("`{data}`"), None);
    }

    let kind_label = if def.is_local { "local label" } else { "label" };
    let mut out = format!("{kind_label} `{}` (line {})", def.name, def.line + 1);

    if let Some(demangled) = demangle_symbol(&def.name)
        && demangled != def.name
    {
        write!(&mut out, "\n\n`{demangled}`").unwrap();
    }

    let next_global_line = labels
        .defs
        .iter()
        .find(|d| d.line > def.line && !d.is_local)
        .map(|d| d.line);
    let total_lines = line_index.line_count(content);
    let limit = next_global_line.unwrap_or(total_lines).min(def.line + 5);
    let snippet: Vec<&str> = (def.line..limit)
        .filter_map(|l| line_index.line_text(content, l))
        .collect();
    let trimmed = snippet.join("\n").trim_end().to_string();
    if !trimmed.is_empty() {
        write!(&mut out, "\n\n```asm\n{trimmed}\n```").unwrap();
    }

    markdown_hover(out, None)
}

// ---------------------------------------------------------------------------
// Signature Help (Function-like Macros + Raw & Macro-Expanded Instructions)
// ---------------------------------------------------------------------------

/// Produces signature help for either an active function-like C macro call
/// (`MAP(REGS, <cursor>)`) or an assembly instruction (including macro-expanded mnemonics
/// such as `STORE t0, <cursor>` -> `sw`).
#[must_use]
pub fn get_sig_help_resp_analyzed(
    content: &str,
    params: &SignatureHelpParams,
    analysis: &DocumentAnalysis,
    instr_info: &NameToInstructionMap,
) -> Option<SignatureHelp> {
    let pos = params.text_document_position_params.position;
    let prep = &analysis.preprocessed;
    let config = &analysis.resolved.config;

    // 1. Check if cursor is inside a function-like macro invocation (`MACRO(arg1, <cursor>)`)
    if let Some((macro_name, arg_idx)) =
        find_enclosing_macro_call(content, &prep.line_index, pos)
        && let Some(mdef) = prep.active_macro_by_name(&macro_name, pos.line)
        && let Some(param_labels) = mdef.param_labels()
    {
        return Some(build_macro_signature_help(mdef, param_labels, arg_idx));
    }

    // 2. Otherwise resolve the active assembly instruction mnemonic on the cursor line
    //    (resolving macro-expanded heads like `STORE` -> `sw` automatically).
    let (instr_name, via_macro) = find_line_instruction_mnemonic(content, pos, analysis)?;
    build_instruction_signature_help(&instr_name, via_macro.as_deref(), config, instr_info)
}

/// Scans backwards from `pos` to find the innermost open `IDENT(` call and counts commas
/// at depth 0, supporting both single-line and multi-line macro calls.
fn find_enclosing_macro_call(
    content: &str,
    line_index: &TextIndex,
    pos: Position,
) -> Option<(String, usize)> {
    let cur_line = line_index.line_text(content, pos.line)?;
    let cur_byte = line_index.line_col_to_byte(content, pos);

    // Gather up to 16 lines back (more than enough for multi-line calls) up to cursor
    let start_line = pos.line.saturating_sub(15);
    let mut prefix = String::new();
    for l in start_line..pos.line {
        if let Some(line) = line_index.line_text(content, l) {
            prefix.push_str(line);
            prefix.push('\n');
        }
    }
    prefix.push_str(&cur_line[..cur_byte]);

    let bytes = prefix.as_bytes();
    let mut depth = 0i32;
    let mut commas = 0usize;
    let mut i = bytes.len();

    while i > 0 {
        i -= 1;
        match bytes[i] {
            b')' => depth += 1,
            b'(' => {
                if depth == 0 {
                    // Found the unmatched `(` — scan backwards past optional spaces for `IDENT`
                    let mut end = i;
                    while end > 0 && matches!(bytes[end - 1], b' ' | b'\t') {
                        end -= 1;
                    }
                    let mut start = end;
                    while start > 0
                        && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_')
                    {
                        start -= 1;
                    }
                    if start < end && !bytes[start].is_ascii_digit() {
                        return Some((prefix[start..end].to_string(), commas));
                    }
                    return None;
                }
                depth -= 1;
            }
            b',' if depth == 0 => commas += 1,
            b';' if depth == 0 => return None,
            _ => {}
        }
    }
    None
}

fn build_macro_signature_help(
    mdef: &MacroDef,
    param_labels: Vec<String>,
    arg_idx: usize,
) -> SignatureHelp {
    let label = format!("{}({})", mdef.name, param_labels.join(", "));
    let parameters: Vec<ParameterInformation> = param_labels
        .into_iter()
        .map(|p| ParameterInformation {
            label: ParameterLabel::Simple(p),
            documentation: None,
        })
        .collect();
    let active_parameter = (!parameters.is_empty())
        .then(|| arg_idx.min(parameters.len() - 1) as u32);

    SignatureHelp {
        signatures: vec![SignatureInformation {
            label,
            documentation: Some(Documentation::MarkupContent(MarkupContent {
                kind: MarkupKind::Markdown,
                value: format!("```c\n{}\n```", mdef.definition_text),
            })),
            parameters: Some(parameters),
            active_parameter,
        }],
        active_signature: Some(0),
        active_parameter,
    }
}

fn find_line_instruction_mnemonic(
    content: &str,
    pos: Position,
    analysis: &DocumentAnalysis,
) -> Option<(String, Option<String>)> {
    let prep = &analysis.preprocessed;

    // Look for an expanded line matching `pos.line` first (handles macro-expanded mnemonics!).
    if let Some(exp_line) = prep
        .expanded_lines
        .iter()
        .find(|el| el.source_line == pos.line)
    {
        let toks = &exp_line.tokens;
        // Skip leading `label:` tokens
        let mut idx = 0usize;
        while idx + 1 < toks.len() && toks[idx + 1].text.as_ref() == ":" {
            idx += 2;
        }
        if let Some(first) = toks.get(idx) {
            // Reconstruct dotted mnemonics like `fmv.w.x` or `b.eq`
            let mut mnemonic = first.text.to_string();
            let mut j = idx + 1;
            while j < toks.len()
                && !toks[j].leading_space
                && (toks[j].text.as_ref() == "."
                    || matches!(
                        toks[j].kind,
                        super::preprocessor::lexer::PPTokenKind::Ident
                            | super::preprocessor::lexer::PPTokenKind::Number
                    ))
            {
                mnemonic.push_str(&toks[j].text);
                j += 1;
            }
            let via_macro = if first.is_synthesized {
                prep.refs
                    .iter()
                    .find(|r| r.range == first.origin_range)
                    .map(|r| prep.macros[r.macro_id.0].name.to_string())
            } else {
                None
            };
            return Some((mnemonic, via_macro));
        }
    }

    // Direct raw fallback (e.g. if line had no tokens expanded)
    let line = prep.line_index.line_text(content, pos.line)?;
    let trimmed = line.trim_start();
    let after_label = trimmed
        .split_once(':')
        .map_or(trimmed, |(_, rest)| rest.trim_start());
    let head = after_label.split_whitespace().next()?;
    (!head.is_empty()).then(|| (head.to_string(), None))
}

fn build_instruction_signature_help(
    instr_name: &str,
    via_macro: Option<&str>,
    config: &Config,
    instr_info: &NameToInstructionMap,
) -> Option<SignatureHelp> {
    let lookup_name = instr_name.to_ascii_lowercase();
    let matches = search_for_instr_by_arch(&lookup_name, instr_info, config);
    let mut seen_templates: HashSet<&str> = HashSet::new();
    let mut templates_md = String::new();

    for instr in matches {
        for tpl in &instr.asm_templates {
            if seen_templates.insert(tpl.as_str()) {
                writeln!(&mut templates_md, "`{tpl}`").unwrap();
            }
        }
    }

    if templates_md.is_empty() {
        return None;
    }

    let value = if let Some(m) = via_macro {
        format!("*Expanded from macro `{m}` → `{instr_name}`*\n\n{templates_md}")
    } else {
        templates_md
    };
    let label = via_macro.map_or_else(
        || instr_name.to_string(),
        |m| format!("{m} ({instr_name})"),
    );

    Some(SignatureHelp {
        signatures: vec![SignatureInformation {
            label,
            documentation: Some(Documentation::MarkupContent(MarkupContent {
                kind: MarkupKind::Markdown,
                value,
            })),
            parameters: None,
            active_parameter: None,
        }],
        active_signature: None,
        active_parameter: None,
    })
}
