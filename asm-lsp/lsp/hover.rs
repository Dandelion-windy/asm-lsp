//! Documentation hover (instructions, registers, directives, labels, symbol demangling,
//! and `#include` lookup) and signature help.

use std::{
    collections::HashMap,
    fmt::Write as _,
    path::PathBuf,
    sync::LazyLock,
};

use compile_commands::SourceFile;
use log::error;
use lsp_types::{
    Documentation, Hover, HoverContents, HoverParams, MarkupContent, MarkupKind, SignatureHelp,
    SignatureHelpParams, SignatureInformation, Uri,
};
use symbolic::common::{Language, Name, NameMangling};
use symbolic_demangle::{Demangle, DemangleOptions};

use super::{DocumentLabels, LabelDef, is_known_register};
use crate::{
    Arch, Assembler, Config, Directive, DocumentStore, Hoverable, Instruction,
    NameToInstructionMap, ServerStore, TreeEntry,
};

#[must_use]
pub fn get_hover_resp(
    params: &HoverParams,
    config: &Config,
    word: &str,
    cursor_offset: usize,
    doc_store: &mut DocumentStore,
    store: &ServerStore,
) -> Option<Hover> {
    // If the cursor is directly on a label definition or reference defined in this document,
    // prioritize label hover over colliding instruction/directive/register names (e.g. `loop:`).
    if let Some(label_hover) = get_label_resp(params, config, doc_store, store) {
        return Some(label_hover);
    }

    let instr_lookup = get_instr_hover_resp(word, &store.names_to_info.instructions, config);
    if instr_lookup.is_some() {
        return instr_lookup;
    }

    // directive lookup
    {
        if config.is_assembler_enabled(Assembler::Gas)
            || config.is_assembler_enabled(Assembler::Masm)
            || config.is_assembler_enabled(Assembler::Avr)
            || config.is_assembler_enabled(Assembler::Fasm)
        {
            // all gas and AVR directives have a '.' prefix, some masm directives do
            let directive_lookup =
                get_directive_hover_resp(word, &store.names_to_info.directives, config);
            if directive_lookup.is_some() {
                return directive_lookup;
            }
        } else if config.is_assembler_enabled(Assembler::Nasm) {
            // most nasm directives have no prefix, 2 have a '.' prefix
            let directive_lookup =
                get_directive_hover_resp(word, &store.names_to_info.directives, config);
            if directive_lookup.is_some() {
                return directive_lookup;
            }
            // Some nasm directives have a % prefix
            let prefixed = format!("%{word}");
            let directive_lookup =
                get_directive_hover_resp(&prefixed, &store.names_to_info.directives, config);
            if directive_lookup.is_some() {
                return directive_lookup;
            }
        }
    }

    let reg_lookup = if config.is_isa_enabled(Arch::ARM64) {
        word.find('.').map_or_else(
            || get_hover_resp_by_arch(word, &store.names_to_info.registers, config),
            |dot| {
                if cursor_offset <= dot {
                    // main vector register info on ARM64
                    let main_register = &word[0..dot];
                    get_hover_resp_by_arch(main_register, &store.names_to_info.registers, config)
                } else if let (Some(letter), Some(num)) = (word.get(dot + 2..), word.get(1..dot)) {
                    // if Vector = V21.2D -> lower Register = D21
                    // lower vector register info on ARM64
                    let mut lower_register = String::with_capacity(letter.len() + num.len());
                    lower_register.push_str(letter);
                    lower_register.push_str(num);
                    get_hover_resp_by_arch(&lower_register, &store.names_to_info.registers, config)
                } else {
                    None
                }
            },
        )
    } else {
        get_hover_resp_by_arch(word, &store.names_to_info.registers, config)
    };

    if reg_lookup.is_some() {
        return reg_lookup;
    }

    let demang = get_demangle_resp(word);
    if demang.is_some() {
        return demang;
    }

    let include_path = get_include_resp(
        &params.text_document_position_params.text_document.uri,
        word,
        &store.include_dirs,
    );
    if include_path.is_some() {
        return include_path;
    }

    None
}

fn is_arm_cond_suffix(s: &str) -> bool {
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

fn search_for_hoverable_by_arch<'a, T: Hoverable>(
    word: &'a str,
    map: &'a HashMap<(Arch, String), T>,
    config: &Config,
) -> (Option<&'a T>, Option<&'a T>) {
    match config.instruction_set {
        Arch::X86_AND_X86_64 => {
            let x86_resp = map.get(&(Arch::X86, word.to_string()));
            let x86_64_resp = map.get(&(Arch::X86_64, word.to_string()));
            (x86_resp, x86_64_resp)
        }
        arch => (map.get(&(arch, word.to_string())), None),
    }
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
        "lcall" | "lcallw" | "lcalll" | "lcallq" => Some("call"),
        "ljmp" | "ljmpw" | "ljmpl" | "ljmpq" => Some("jmp"),
        "lret" | "lretw" | "lretl" | "lretq" => Some("ret"),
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
        "filds" | "fildl" | "fildll" | "fildq" => Some("fild"),
        "fists" | "fistl" => Some("fist"),
        "fistps" | "fistpl" | "fistpll" | "fistpq" => Some("fistp"),
        "fisttps" | "fisttpl" | "fisttpll" | "fisttpq" => Some("fisttp"),
        "flds" | "fldl" | "fldt" => Some("fld"),
        "fsts" | "fstl" => Some("fst"),
        "fstps" | "fstpl" | "fstpt" => Some("fstp"),
        "fadds" | "faddl" => Some("fadd"),
        "fsubs" | "fsubl" => Some("fsub"),
        "fsubrs" | "fsubrl" => Some("fsubr"),
        "fmuls" | "fmull" => Some("fmul"),
        "fdivs" | "fdivl" => Some("fdiv"),
        "fdivrs" | "fdivrl" => Some("fdivr"),
        "fcoms" | "fcoml" => Some("fcom"),
        "fcomps" | "fcompl" => Some("fcomp"),
        "fiadds" | "fiaddl" => Some("fiadd"),
        "fisubs" | "fisubl" => Some("fisub"),
        "fisubrs" | "fisubrl" => Some("fisubr"),
        "fimuls" | "fimull" => Some("fimul"),
        "fidivs" | "fidivl" => Some("fidiv"),
        "fidivrs" | "fidivrl" => Some("fidivr"),
        "ficoms" | "ficoml" => Some("ficom"),
        "ficomps" | "ficompl" => Some("ficomp"),
        _ => None,
    }
}

fn search_for_instr_by_arch<'a>(
    word: &'a str,
    map: &'a NameToInstructionMap,
    config: &Config,
) -> (Option<&'a Instruction>, Option<&'a Instruction>) {
    let direct = search_for_hoverable_by_arch(word, map, config);
    if direct.0.is_some() || direct.1.is_some() {
        return direct;
    }
    match config.instruction_set {
        Arch::X86 | Arch::X86_64 | Arch::X86_AND_X86_64 => {
            if let Some(alias) = gas_x86_mnemonic_alias(word) {
                let res = search_for_hoverable_by_arch(alias, map, config);
                if res.0.is_some() || res.1.is_some() {
                    return res;
                }
            }
            // GAS AT&T operand-size suffix fallback (e.g. `pushq` -> `push`, `movl` -> `mov`, `leaq` -> `lea`)
            if word.len() >= 3
                && let Some(base) = word.strip_suffix(['b', 'w', 'l', 'q'])
            {
                let res = search_for_hoverable_by_arch(base, map, config);
                if res.0.is_some() || res.1.is_some() {
                    return res;
                }
            }
            (None, None)
        }
        Arch::ARM64 => {
            // Official Arm A64 `b_cond.xml` uses mnemonic `b` for both `B <label>` and `B.<cond> <label>`
            if let Some(cond) = word.strip_prefix("b.")
                && is_arm_cond_suffix(cond)
            {
                return (map.get(&(Arch::ARM64, "b".to_string())), None);
            }
            (None, None)
        }
        Arch::ARM => {
            // AArch32 conditional execution suffixes like `beq` -> `b`, `movne` -> `mov`, `addgt` -> `add`
            if word.len() >= 3
                && let Some((base, cond)) = word.split_at_checked(word.len() - 2)
                && is_arm_cond_suffix(cond)
            {
                return (map.get(&(Arch::ARM, base.to_string())), None);
            }
            (None, None)
        }
        _ => (None, None),
    }
}

fn format_instr_hover_pair(pair: (Option<&Instruction>, Option<&Instruction>)) -> Option<Hover> {
    let value = match pair {
        (Some(x86), Some(x86_64))
            if x86.arch == Arch::X86
                && x86_64.arch == Arch::X86_64
                && x86.forms.is_empty()
                && x86_64.forms.is_empty()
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
            out.trim_end().to_string()
        }
        (Some(resp1), Some(resp2)) => format!("{resp1}\n\n{resp2}"),
        (Some(resp), None) | (None, Some(resp)) => format!("{resp}"),
        (None, None) => return None,
    };
    Some(Hover {
        contents: HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value,
        }),
        range: None,
    })
}

fn get_instr_hover_resp(
    word: &str,
    map: &NameToInstructionMap,
    config: &Config,
) -> Option<Hover> {
    let hovered_word = word.to_ascii_lowercase();
    format_instr_hover_pair(search_for_instr_by_arch(&hovered_word, map, config))
}

fn search_for_dir_by_assembler<'a>(
    word: &'a str,
    dir_map: &'a HashMap<(Assembler, String), Directive>,
    config: &Config,
) -> Option<&'a Directive> {
    dir_map.get(&(config.assembler, word.to_string()))
}

fn get_hover_resp_by_arch<T: Hoverable>(
    word: &str,
    map: &HashMap<(Arch, String), T>,
    config: &Config,
) -> Option<Hover> {
    // ensure hovered text is always lowercase
    let hovered_word = word.to_ascii_lowercase();
    let instr_resp = search_for_hoverable_by_arch(&hovered_word, map, config);
    let value = match instr_resp {
        (Some(resp1), Some(resp2)) => {
            format!("{resp1}\n\n{resp2}")
        }
        (Some(resp), None) | (None, Some(resp)) => {
            format!("{resp}")
        }
        (None, None) => return None,
    };

    Some(Hover {
        contents: HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value,
        }),
        range: None,
    })
}

fn get_directive_hover_resp(
    word: &str,
    dir_map: &HashMap<(Assembler, String), Directive>,
    config: &Config,
) -> Option<Hover> {
    let hovered_word = word.to_ascii_lowercase();
    search_for_dir_by_assembler(&hovered_word, dir_map, config).map(|dir_resp| Hover {
        contents: HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value: dir_resp.to_string(),
        }),
        range: None,
    })
}

/// Returns hover information for a defined label under the cursor (data preview for data
/// labels, or definition line, optional demangled name, and snippet preview for code labels).
fn get_label_resp(
    params: &HoverParams,
    config: &Config,
    doc_store: &DocumentStore,
    store: &ServerStore,
) -> Option<Hover> {
    let uri = &params.text_document_position_params.text_document.uri;
    let doc = doc_store.text_store.get_document(uri)?;
    let content = doc.get_content(None);
    let labels = DocumentLabels::analyze(content, config, |w| {
        is_known_register(w, config, &store.names_to_info.registers)
    });
    let def = labels.definition_at(params.text_document_position_params.position)?;

    // Preserve concise inline formatting for data labels (e.g. `` `.long 1, 2, 3` ``)
    if let Some(ref data) = def.data_preview {
        return Some(Hover {
            contents: HoverContents::Markup(MarkupContent {
                kind: MarkupKind::Markdown,
                value: format!("`{data}`"),
            }),
            range: None,
        });
    }

    Some(Hover {
        contents: HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value: format_code_label_hover(def, content, &labels),
        }),
        range: None,
    })
}

fn format_code_label_hover(def: &LabelDef, content: &str, labels: &DocumentLabels) -> String {
    let kind_label = if def.is_local { "local label" } else { "label" };
    let mut out = format!("{kind_label} `{}` (line {})", def.name, def.line + 1);

    let mangled = Name::new(&def.name, NameMangling::Mangled, Language::Unknown);
    if let Some(demangled) = mangled.demangle(DemangleOptions::complete())
        && demangled != def.name
    {
        write!(&mut out, "\n\n`{demangled}`").unwrap();
    }

    // Collect up to 5 preview lines starting at the label definition, stopping before the next
    // non-local label so the snippet stays focused.
    let next_global_line = labels
        .defs
        .iter()
        .find(|d| d.line > def.line && !d.is_local)
        .map(|d| d.line as usize);
    let start = def.line as usize;
    let lines: Vec<&str> = content.lines().collect();
    let limit = next_global_line.unwrap_or(lines.len()).min(start + 5);
    let trimmed = lines
        .get(start..limit)
        .unwrap_or(&[])
        .join("\n")
        .trim_end()
        .to_string();
    if !trimmed.is_empty() {
        write!(&mut out, "\n\n```asm\n{trimmed}\n```").unwrap();
    }
    out
}

fn get_demangle_resp(word: &str) -> Option<Hover> {
    let name = Name::new(word, NameMangling::Mangled, Language::Unknown);
    let demangled = name.demangle(DemangleOptions::complete());
    if let Some(demang) = demangled {
        let value = demang;
        return Some(Hover {
            contents: HoverContents::Markup(MarkupContent {
                kind: MarkupKind::Markdown,
                value,
            }),
            range: None,
        });
    }

    None
}

fn get_include_resp(
    source_file: &Uri,
    filename: &str,
    include_dirs: &HashMap<SourceFile, Vec<PathBuf>>,
) -> Option<Hover> {
    let mut paths = String::new();

    type DirIter<'a> = Box<dyn Iterator<Item = &'a PathBuf> + 'a>;
    let mut dir_iter = include_dirs.get(&SourceFile::All).map_or_else(
        || Box::new(std::iter::empty()) as DirIter,
        |dirs| Box::new(dirs.iter()) as DirIter,
    );

    if let Ok(src_path) = PathBuf::from(source_file.as_str()).canonicalize()
        && let Some(dirs) = include_dirs.get(&SourceFile::File(src_path))
    {
        dir_iter = Box::new(dir_iter.chain(dirs.iter()));
    }

    for dir in dir_iter {
        match std::fs::read_dir(dir) {
            Ok(dir_reader) => {
                for file in dir_reader {
                    match file {
                        Ok(f) => {
                            if f.file_name() == filename {
                                writeln!(&mut paths, "file://{}", f.path().display()).unwrap();
                            }
                        }
                        Err(e) => {
                            error!(
                                "Failed to read item in {} - Error {e}",
                                dir.as_path().display()
                            );
                        }
                    }
                }
            }
            Err(e) => {
                error!(
                    "Failed to create directory reader for {} - Error {e}",
                    dir.as_path().display()
                );
            }
        }
    }

    if paths.is_empty() {
        None
    } else {
        Some(Hover {
            contents: HoverContents::Markup(MarkupContent {
                kind: MarkupKind::Markdown,
                value: paths,
            }),
            range: None,
        })
    }
}

/// Produces a signature help response if the appropriate instruction forms can
/// be found
pub fn get_sig_help_resp(
    curr_doc: &str,
    params: &SignatureHelpParams,
    config: &Config,
    tree_entry: &mut TreeEntry,
    instr_info: &NameToInstructionMap,
) -> Option<SignatureHelp> {
    let cursor_line = params.text_document_position_params.position.line as usize;

    tree_entry.tree = tree_entry.parser.parse(curr_doc, tree_entry.tree.as_ref());
    if let Some(ref tree) = tree_entry.tree {
        // Instruction with any (including zero) argument(s)
        static QUERY_INSTR_ANY_ARGS: LazyLock<tree_sitter::Query> = LazyLock::new(|| {
            tree_sitter::Query::new(
                &tree_sitter_asm::language(),
                "(instruction kind: (word) @instr_name)",
            )
            .unwrap()
        });

        let mut line_cursor = tree_sitter::QueryCursor::new();
        line_cursor.set_point_range(std::ops::Range {
            start: tree_sitter::Point {
                row: cursor_line,
                column: 0,
            },
            end: tree_sitter::Point {
                row: cursor_line,
                column: usize::MAX,
            },
        });
        let curr_doc = curr_doc.as_bytes();

        let matches: Vec<tree_sitter::QueryMatch<'_, '_>> = line_cursor
            .matches(&QUERY_INSTR_ANY_ARGS, tree.root_node(), curr_doc)
            .collect();
        if let Some(match_) = matches.first() {
            let caps = match_.captures;
            if caps.len() == 1
                && caps[0].node.end_byte() <= curr_doc.len()
                && let Ok(instr_name) = caps[0].node.utf8_text(curr_doc)
            {
                let mut value = String::new();
                let lookup_name = instr_name.to_ascii_lowercase();
                let (instr1, instr2) = search_for_instr_by_arch(&lookup_name, instr_info, config);
                let instructions = vec![instr1, instr2];
                let mut seen_templates = std::collections::HashSet::new();
                for instr in instructions.into_iter().flatten() {
                    match instr.arch {
                        Arch::X86 | Arch::X86_64 => {
                            if instr.forms.is_empty() {
                                for tpl in &instr.asm_templates {
                                    if seen_templates.insert(tpl.clone()) {
                                        writeln!(&mut value, "`{tpl}`").unwrap();
                                    }
                                }
                            } else {
                                for form in &instr.forms {
                                    if let Some(ref gas_name) = form.gas_name
                                        && instr_name.eq_ignore_ascii_case(gas_name)
                                    {
                                        writeln!(&mut value, "**{}**\n{form}", instr.arch).unwrap();
                                    } else if let Some(ref go_name) = form.go_name
                                        && instr_name.eq_ignore_ascii_case(go_name)
                                    {
                                        writeln!(&mut value, "**{}**\n{form}", instr.arch).unwrap();
                                    }
                                }
                            }
                        }
                        Arch::ARM | Arch::ARM64 | Arch::RISCV => {
                            for tpl in &instr.asm_templates {
                                writeln!(&mut value, "`{tpl}`").unwrap();
                            }
                        }
                        _ => {}
                    }
                }
                if !value.is_empty() {
                    return Some(SignatureHelp {
                        signatures: vec![SignatureInformation {
                            label: instr_name.to_string(),
                            documentation: Some(Documentation::MarkupContent(MarkupContent {
                                kind: MarkupKind::Markdown,
                                value,
                            })),
                            parameters: None,
                            active_parameter: None,
                        }],
                        active_signature: None,
                        active_parameter: None,
                    });
                }
            }
        }
    }

    None
}

#[must_use]
pub fn instr_filter_targets(instr: &Instruction, config: &Config) -> Instruction {
    let mut instr = instr.clone();

    let forms = instr
        .forms
        .iter()
        .filter(|form| {
            (form.gas_name.is_some() && config.is_assembler_enabled(Assembler::Gas))
                || (form.go_name.is_some() && config.is_assembler_enabled(Assembler::Go))
        })
        .map(|form| {
            let mut filtered = form.clone();
            // handle cases where gas and go both have names on the same form
            if !config.is_assembler_enabled(Assembler::Gas) {
                filtered.gas_name = None;
            }
            if !config.is_assembler_enabled(Assembler::Go) {
                filtered.go_name = None;
            }
            filtered
        })
        .collect();

    instr.forms = forms;
    instr
}
