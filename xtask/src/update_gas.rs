//! Fetches the official GNU `as` HTML manual (`https://sourceware.org/binutils/docs/as.html`),
//! parses machine-independent and target-specific GAS assembler directives from its DOM,
//! converts descriptions directly to Markdown with `htmd`, and serializes them into
//! `asm-lsp/serialized/directives/gas`.

use std::{collections::BTreeMap, path::PathBuf, time::Duration};

use anyhow::{Context, Result, anyhow};
use asm_lsp::{Assembler, BINCODE_CFG, Directive};
use htmd::{
    HtmlToMarkdown,
    element_handler::{Element, Handlers},
    node::{Node, NodeType},
    options::{CodeBlockStyle, HeadingStyle, Options},
};
use reqwest::blocking::Client;

use crate::UpdateGas;

pub const DEFAULT_AS_HTML_URL: &str = "https://sourceware.org/binutils/docs/as.html";
const AS_DOCS_URL_PREFIX: &str = "https://sourceware.org/binutils/docs/as/";

const TARGET_DIRECTIVE_SECTIONS: &[(&str, &str)] = &[
    ("i386_002dDirectives", "x86"),
    ("RISC_002dV_002dDirectives", "RISC-V"),
    ("ARM-Directives", "ARM"),
    ("AArch64-Directives", "AArch64"),
];

const I386_PROSE_DIRECTIVES: &[(&str, &[(&str, &str)])] = &[
    (
        "i386_002dVariations",
        &[
            (".intel_syntax", ".intel_syntax [noprefix | prefix]"),
            (".att_syntax", ".att_syntax [prefix | noprefix]"),
        ],
    ),
    (
        "i386_002d16bit",
        &[
            (".code16", ".code16"),
            (".code16gcc", ".code16gcc"),
            (".code32", ".code32"),
            (".code64", ".code64"),
        ],
    ),
    (
        "i386_002dArch",
        &[(".arch", ".arch *cpu_type*[, *extension*...]")],
    ),
];

const PARAM_FAMILIES: &[(&str, &[&str])] = &[
    (".balign[wl]", &[".balign", ".balignw", ".balignl"]),
    (".p2align[wl]", &[".p2align", ".p2alignw", ".p2alignl"]),
    (
        ".dc[*size*]",
        &[
            ".dc", ".dc.a", ".dc.b", ".dc.d", ".dc.l", ".dc.s", ".dc.w", ".dc.x",
        ],
    ),
    (
        ".dcb[*size*]",
        &[
            ".dcb", ".dcb.b", ".dcb.d", ".dcb.l", ".dcb.s", ".dcb.w", ".dcb.x",
        ],
    ),
    (
        ".ds[*size*]",
        &[
            ".ds", ".ds.b", ".ds.d", ".ds.l", ".ds.p", ".ds.s", ".ds.w", ".ds.x",
        ],
    ),
];

impl UpdateGas {
    pub fn run(&self) -> Result<()> {
        let xtask_path: PathBuf = env!("CARGO_MANIFEST_DIR").into();
        let root_path = xtask_path
            .parent()
            .ok_or_else(|| anyhow!("Failed to locate workspace root"))?;

        let url = self.url.as_deref().unwrap_or(DEFAULT_AS_HTML_URL);
        let client = Client::builder()
            .timeout(Duration::from_secs(120))
            .user_agent("asm-lsp-xtask")
            .build()
            .context("Failed to create HTTP client")?;

        println!("Downloading {url}");
        let html = client
            .get(url)
            .send()
            .with_context(|| anyhow!("Failed to download {url}"))?
            .error_for_status()
            .with_context(|| anyhow!("HTTP error downloading {url}"))?
            .text()
            .with_context(|| anyhow!("Failed to read body from {url}"))?;

        let directives = parse_as_html(&html)?;
        if directives.is_empty() {
            return Err(anyhow!("Parsed zero GAS directives from {url}"));
        }

        let out_path = root_path.join("asm-lsp/serialized/directives/gas");
        let serialized = bincode::encode_to_vec(&directives, BINCODE_CFG)?;
        std::fs::write(&out_path, &serialized)
            .with_context(|| anyhow!("Failed to write {}", out_path.display()))?;

        println!(
            "  Serialized {} GAS directives -> {} ({} KB)",
            directives.len(),
            out_path.display(),
            serialized.len() / 1024
        );
        println!("GAS directive documentation updated from official GNU as HTML manual.");
        Ok(())
    }
}

fn build_html_converter() -> HtmlToMarkdown {
    HtmlToMarkdown::builder()
        .options(Options {
            heading_style: HeadingStyle::Atx,
            code_block_style: CodeBlockStyle::Fenced,
            bare_pre_as_code_block: true,
            ..Default::default()
        })
        .skip_tags(vec!["hr"])
        .add_handler(
            vec!["div", "ul"],
            |handlers: &dyn Handlers, element: &Element| {
                if has_class(element.node, "nav-panel") || has_class(element.node, "mini-toc") {
                    None
                } else {
                    handlers.fallback(element)
                }
            },
        )
        .add_handler(vec!["a"], |handlers: &dyn Handlers, element: &Element| {
            if has_class(element.node, "copiable-link")
                || has_class(element.node, "index-entry-id")
            {
                return None;
            }
            let is_external = element
                .node
                .attr("href")
                .is_some_and(|h| h.starts_with("http://") || h.starts_with("https://"));
            if is_external {
                handlers.fallback(element)
            } else {
                Some(handlers.walk_children(element.node, element.context))
            }
        })
        .add_handler(vec!["var"], |handlers: &dyn Handlers, element: &Element| {
            let inner = handlers.walk_children(element.node, element.context);
            let trimmed = inner.content.trim();
            if element.context.literal || trimmed.is_empty() {
                Some(inner)
            } else {
                Some(format!("*{trimmed}*").into())
            }
        })
        .add_handler(vec!["dt"], |handlers: &dyn Handlers, element: &Element| {
            let inner = handlers.walk_children(element.node, element.context);
            let trimmed = inner.content.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(format!("\n\n- {trimmed}\n").into())
            }
        })
        .add_handler(vec!["dd"], |handlers: &dyn Handlers, element: &Element| {
            let inner = handlers.walk_children(element.node, element.context);
            let trimmed = inner.content.trim();
            if trimmed.is_empty() {
                None
            } else {
                let indented = trimmed
                    .lines()
                    .map(|line| {
                        if line.is_empty() {
                            String::new()
                        } else {
                            format!("  {line}")
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                Some(format!("\n{indented}\n").into())
            }
        })
        .build()
}

fn parse_as_html(html: &str) -> Result<Vec<Directive>> {
    let converter = build_html_converter();
    let tree = converter
        .html_to_tree(html)
        .context("Failed to parse GNU as HTML DOM")?;
    let root = tree.root();

    let mut map = BTreeMap::<String, Directive>::new();
    let mut found_pseudo_ops = false;
    with_div_by_id(&root, "Pseudo-Ops", &mut |pseudo_ops| {
        found_pseudo_ops = true;
        parse_pseudo_ops(pseudo_ops, &converter, &mut map);
    });
    if !found_pseudo_ops {
        return Err(anyhow!(
            "Could not locate `id=\"Pseudo-Ops\"` chapter in as.html"
        ));
    }

    for &(section_id, target_label) in TARGET_DIRECTIVE_SECTIONS {
        with_div_by_id(&root, section_id, &mut |section| {
            let url = page_url(section_id, None);
            parse_dl_directives(
                section,
                &converter,
                &url,
                Some(target_label),
                None,
                &mut map,
            );
        });
        if section_id == "i386_002dDirectives" {
            parse_i386_prose(&root, &converter, &mut map);
        }
    }

    let mut directives: Vec<Directive> = map.into_values().collect();
    for dir in &mut directives {
        dir.sort_tier = gas_directive_tier(dir);
    }
    Ok(directives)
}

const COMMON_GAS_DIRECTIVES: &[&str] = &[
    ".text", ".data", ".bss", ".section", ".pushsection", ".popsection", ".previous",
    ".subsection", ".globl", ".global", ".local", ".weak", ".weakref", ".extern", ".hidden",
    ".protected", ".align", ".balign", ".balignw", ".balignl", ".p2align", ".p2alignw",
    ".p2alignl", ".byte", ".short", ".hword", ".word", ".long", ".int", ".quad", ".octa",
    ".2byte", ".4byte", ".8byte", ".float", ".single", ".double", ".ascii", ".asciz", ".string",
    ".zero", ".space", ".skip", ".fill", ".incbin", ".include", ".equ", ".equiv", ".eqv", ".set",
    ".macro", ".endm", ".exitm", ".rept", ".irp", ".irpc", ".endr", ".if", ".ifdef", ".ifndef",
    ".ifeq", ".ifne", ".ifgt", ".ifge", ".iflt", ".ifle", ".else", ".elseif", ".endif", ".type",
    ".size", ".comm", ".lcomm", ".org", ".file", ".ident", ".uleb128", ".sleb128", ".error",
    ".warning", ".option", ".insn", ".attribute", ".arch", ".arch_extension", ".cpu", ".fpu",
    ".code16", ".code32", ".code64", ".intel_syntax", ".att_syntax", ".arm", ".thumb",
    ".thumb_func", ".syntax", ".ltorg", ".pool",
];

const LEGACY_GAS_DIRECTIVES: &[&str] = &[
    ".def", ".endef", ".scl", ".val", ".dim", ".tag", ".ln", ".desc", ".lsym", ".vtable_entry",
    ".vtable_inherit",
];

fn gas_directive_tier(dir: &Directive) -> u8 {
    let lc = dir.name.to_ascii_lowercase();
    if dir.deprecated {
        4
    } else if lc.starts_with(".cfi_") || lc.starts_with(".loc") {
        2
    } else if lc.starts_with(".stab") || LEGACY_GAS_DIRECTIVES.contains(&lc.as_str()) {
        3
    } else {
        u8::from(!COMMON_GAS_DIRECTIVES.contains(&lc.as_str()))
    }
}

fn parse_pseudo_ops(
    pseudo_ops: &Node<'_>,
    converter: &HtmlToMarkdown,
    map: &mut BTreeMap<String, Directive>,
) {
    let mut deprecated_names = Vec::<String>::new();

    for sec in &pseudo_ops.children() {
        if !has_class(&sec, "section-level-extent") {
            continue;
        }
        let Some(sec_id) = sec.attr("id") else {
            continue;
        };

        if sec_id.eq_ignore_ascii_case("Deprecated") {
            for dl in &sec.children() {
                if dl.tag_name() != Some("dl") {
                    continue;
                }
                for dt in &dl.children() {
                    if dt.tag_name() == Some("dt")
                        && let Some(name) = extract_directive_name(&render_sig(&dt))
                    {
                        deprecated_names.push(name);
                    }
                }
            }
            continue;
        }

        // Skip COFF uppercase `.ABORT (COFF)` collision so `.abort` keeps its primary entry.
        if &*sec_id == "ABORT-_0028COFF_0029" {
            continue;
        }

        let mut had_subsection = false;
        for sub in &sec.children() {
            if has_class(&sub, "subsection-level-extent") {
                had_subsection = true;
                let sub_id = sub.attr("id");
                let url = page_url(&sec_id, sub_id.as_deref());
                parse_directive_block(&sub, &url, converter, map);
            }
        }
        if !had_subsection {
            let url = page_url(&sec_id, None);
            parse_directive_block(&sec, &url, converter, map);
        }
    }

    for dep in deprecated_names {
        if let Some(entry) = map.get_mut(&dep) {
            entry.deprecated = true;
        }
    }
}

fn parse_directive_block(
    section: &Node<'_>,
    url: &str,
    converter: &HtmlToMarkdown,
    map: &mut BTreeMap<String, Directive>,
) {
    let Some(heading_sig) = direct_heading_sig(section) else {
        return;
    };
    let description = render_body_md(section, converter);

    // Parameterized directive families (`.balign[wl]`, `.p2align[wl]`, `.dc[size]`, ...)
    for &(prefix, variants) in PARAM_FAMILIES {
        if let Some(args) = heading_sig.strip_prefix(prefix) {
            let args = args.trim();
            for &name in variants {
                let sig = format!("{name} {args}").trim().to_string();
                insert_directive(map, name, vec![sig], description.clone(), url);
            }
            return;
        }
    }

    if heading_sig.starts_with(".string ") && heading_sig.contains(".string8") {
        for name in [".string", ".string8", ".string16", ".string32", ".string64"] {
            insert_directive(
                map,
                name,
                vec![format!("{name} \"*str*\"")],
                description.clone(),
                url,
            );
        }
        return;
    }

    if heading_sig.starts_with(".stabd,") {
        parse_dl_directives(section, converter, url, None, None, map);
        return;
    }

    // `"X and Y"` headings (e.g. `.bundle_lock and .bundle_unlock`, `.cfi_remember_state and .cfi_restore_state`)
    if heading_sig.contains(" and .") {
        for part in heading_sig.split(" and ") {
            if let Some(name) = extract_directive_name(part) {
                insert_directive(
                    map,
                    &name,
                    vec![part.trim().to_string()],
                    description.clone(),
                    url,
                );
            }
        }
        return;
    }

    // Comma-separated alias headings (e.g. `.global *symbol*, .globl *symbol*`)
    if heading_sig.contains(", .") {
        let mut handled = false;
        for part in heading_sig.split(", ") {
            let p = part.trim();
            if p.starts_with('.')
                && let Some(name) = extract_directive_name(p)
            {
                insert_directive(map, &name, vec![p.to_string()], description.clone(), url);
                handled = true;
            }
        }
        if handled {
            return;
        }
    }

    let Some(name) = extract_directive_name(&heading_sig) else {
        return;
    };

    let mut sigs = vec![heading_sig];
    if matches!(name.as_str(), ".file" | ".type" | ".size" | ".symver") {
        let extra = extract_example_signatures(section, &name);
        if !extra.is_empty() {
            sigs = extra;
        }
    }

    insert_directive(map, &name, sigs, description, url);

    match name.as_str() {
        ".if" => parse_dl_directives(section, converter, url, None, None, map),
        ".macro" => {
            parse_dl_directives(
                section,
                converter,
                url,
                None,
                Some(&[".endm", ".exitm"]),
                map,
            );
        }
        ".rept" => insert_directive(
            map,
            ".endr",
            vec![".endr".to_string()],
            "Terminates a `.rept`, `.irp`, or `.irpc` repetition block.".to_string(),
            url,
        ),
        _ => {}
    }
}

fn parse_dl_directives(
    section: &Node<'_>,
    converter: &HtmlToMarkdown,
    url: &str,
    target_label: Option<&str>,
    allow_only: Option<&[&str]>,
    map: &mut BTreeMap<String, Directive>,
) {
    for dl in &section.children() {
        if dl.tag_name() != Some("dl") {
            continue;
        }
        let mut pending: Vec<(String, String)> = Vec::new();
        for child in &dl.children() {
            match child.tag_name() {
                Some("dt") => {
                    let sig = render_sig(&child).trim_end_matches('.').to_string();
                    if let Some(name) = extract_directive_name(&sig) {
                        pending.push((name, sig));
                    }
                }
                Some("dd") => {
                    if pending.is_empty() {
                        continue;
                    }
                    let body_md = render_body_md(&child, converter);
                    for (name, sig) in std::mem::take(&mut pending) {
                        if body_md.is_empty()
                            || allow_only.is_some_and(|ok| !ok.contains(&name.as_str()))
                        {
                            continue;
                        }
                        let desc = target_label.map_or_else(
                            || body_md.clone(),
                            |label| format!("*({label})* {body_md}"),
                        );
                        insert_directive(map, &name, vec![sig], desc, url);
                    }
                }
                _ => {}
            }
        }
    }
}

fn parse_i386_prose(
    root: &Node<'_>,
    converter: &HtmlToMarkdown,
    map: &mut BTreeMap<String, Directive>,
) {
    for &(node_id, entries) in I386_PROSE_DIRECTIVES {
        with_div_by_id(root, node_id, &mut |section| {
            let desc = render_body_md(section, converter);
            if desc.is_empty() {
                return;
            }
            let url = page_url(node_id, None);
            for &(name, sig) in entries {
                insert_directive(
                    map,
                    name,
                    vec![sig.to_string()],
                    format!("*(x86)* {desc}"),
                    &url,
                );
            }
        });
    }
}

fn extract_example_signatures(section: &Node<'_>, name: &str) -> Vec<String> {
    fn walk(node: &Node<'_>, name: &str, sigs: &mut Vec<String>) {
        if node.tag_name() == Some("pre") {
            let text = render_sig(node);
            if text.starts_with(name) && !text.contains('\n') && text.len() <= 90 {
                push_sig_unique(sigs, &text);
            }
            return;
        }
        for child in &node.children() {
            walk(&child, name, sigs);
        }
    }

    let mut sigs = Vec::new();
    walk(section, name, &mut sigs);
    sigs
}

fn page_url(section_id: &str, fragment: Option<&str>) -> String {
    let page = section_id.strip_prefix("g_t").unwrap_or(section_id);
    fragment.map_or_else(
        || format!("{AS_DOCS_URL_PREFIX}{page}.html"),
        |frag| format!("{AS_DOCS_URL_PREFIX}{page}.html#{frag}"),
    )
}

fn with_div_by_id(node: &Node<'_>, target_id: &str, f: &mut impl FnMut(&Node<'_>)) -> bool {
    if node.tag_name() == Some("div") && node.attr("id").as_deref() == Some(target_id) {
        f(node);
        return true;
    }
    for child in &node.children() {
        if with_div_by_id(&child, target_id, f) {
            return true;
        }
    }
    false
}

fn direct_heading_sig(section: &Node<'_>) -> Option<String> {
    for child in &section.children() {
        if matches!(child.tag_name(), Some("h2" | "h3" | "h4" | "h5")) {
            return Some(strip_section_number(&render_sig(&child)));
        }
    }
    None
}

fn has_class(node: &Node<'_>, needle: &str) -> bool {
    node.attr("class")
        .is_some_and(|cls| cls.split_whitespace().any(|c| c == needle))
}

fn render_body_md(node: &Node<'_>, converter: &HtmlToMarkdown) -> String {
    let mut parts = Vec::new();
    for child in &node.children() {
        if matches!(child.tag_name(), Some("h2" | "h3" | "h4" | "h5" | "hr"))
            || has_class(&child, "nav-panel")
            || has_class(&child, "mini-toc")
            || child
                .attr("class")
                .is_some_and(|c| c.contains("-level-extent"))
        {
            continue;
        }
        if let Ok(md) = converter.convert(&child) {
            let trimmed = md.trim();
            if !trimmed.is_empty() {
                parts.push(trimmed.to_string());
            }
        }
    }
    parts.join("\n\n")
}

fn render_sig(node: &Node<'_>) -> String {
    fn walk(node: &Node<'_>, out: &mut String) {
        match node.node_type() {
            NodeType::Text => {
                if let Some(t) = node.text() {
                    out.push_str(&t);
                }
            }
            NodeType::Element => {
                if has_class(node, "copiable-link") || has_class(node, "index-entry-id") {
                    return;
                }
                if node.tag_name() == Some("var") {
                    let mut inner = String::new();
                    for child in &node.children() {
                        walk(&child, &mut inner);
                    }
                    let inner = inner.trim();
                    if !inner.is_empty() {
                        out.push('*');
                        out.push_str(inner);
                        out.push('*');
                    }
                    return;
                }
                for child in &node.children() {
                    walk(&child, out);
                }
            }
            _ => {}
        }
    }

    let mut raw = String::new();
    walk(node, &mut raw);
    collapse_ws(&raw)
}

fn strip_section_number(heading: &str) -> String {
    let trimmed = heading.trim();
    let Some((first, rest)) = trimmed.split_once(char::is_whitespace) else {
        return trimmed.to_string();
    };
    if first.chars().all(|c| c.is_ascii_digit() || c == '.')
        && first.chars().any(|c| c.is_ascii_digit())
    {
        rest.trim().to_string()
    } else {
        trimmed.to_string()
    }
}

fn extract_directive_name(sig: &str) -> Option<String> {
    let mut tokens = sig.split_whitespace();
    let first = tokens.next()?;
    if let Some(name) = parse_dot_token(first) {
        return Some(name);
    }
    // Handle ARM/AArch64 prefix-operand forms like `*name* .req *register name*`
    let second = tokens.next()?;
    parse_dot_token(second)
}

fn parse_dot_token(token: &str) -> Option<String> {
    let trimmed = token.trim().trim_start_matches(['`', '\'', '"']);
    if !trimmed.starts_with('.') {
        return None;
    }
    let name: String = trimmed
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.'))
        .collect();
    let name = name.trim_end_matches('.').to_ascii_lowercase();
    if name.len() >= 2 && name.starts_with('.') {
        Some(name)
    } else {
        None
    }
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn push_sig_unique(sigs: &mut Vec<String>, sig: &str) {
    let cleaned = collapse_ws(sig);
    if !cleaned.is_empty() && !sigs.iter().any(|s| s == &cleaned) {
        sigs.push(cleaned);
    }
}

fn insert_directive(
    map: &mut BTreeMap<String, Directive>,
    name: &str,
    signatures: Vec<String>,
    description: String,
    url: &str,
) {
    let key = name.to_ascii_lowercase();
    if let Some(existing) = map.get_mut(&key) {
        for sig in signatures {
            push_sig_unique(&mut existing.signatures, &sig);
        }
        if existing.description.is_empty() && !description.is_empty() {
            existing.description = description;
        }
        if existing.url.is_none() {
            existing.url = Some(url.to_string());
        }
    } else {
        map.insert(
            key.clone(),
            Directive {
                name: key,
                signatures,
                description,
                deprecated: false,
                url: Some(url.to_string()),
                assembler: Assembler::Gas,
                sort_tier: 0,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    #[test]
    fn parses_pseudo_ops_deprecated_and_target_dl() {
        let html = r##"<!DOCTYPE html>
<html><body>
<div class="chapter-level-extent" id="Pseudo-Ops">
  <div class="section-level-extent" id="Abort">
    <div class="nav-panel"><p>Next: <a href="#Align">Align</a></p></div>
    <h3 class="section" id="g_t_002eabort"><span>7.1 <code class="code">.abort</code><a class="copiable-link" href="#g_t_002eabort"> &para;</a></span></h3>
    <p>This directive stops the assembly immediately.</p>
    <hr>
  </div>
  <div class="section-level-extent" id="Incbin">
    <h3 class="section" id="g_t_002eincbin"><span>7.50 <code class="code">.incbin &quot;<var class="var">file</var>&quot;[,<var class="var">skip</var>[,<var class="var">count</var>]]</code><a class="copiable-link" href="#g_t_002eincbin"> &para;</a></span></h3>
    <p>Includes <var class="var">file</var> verbatim. See <a href="#Invoking">Command-Line Options</a>.</p>
  </div>
  <div class="section-level-extent" id="g_t2byte">
    <h3 class="section" id="g_t_002e2byte"><span>7.115 <code class="code">.2byte <var class="var">expression</var></code><a class="copiable-link" href="#g_t_002e2byte"> &para;</a></span></h3>
    <p>Unaligned 2-byte integer.</p>
  </div>
  <div class="section-level-extent" id="Deprecated">
    <h3 class="section" id="Deprecated-Directives"><span>7.118 Deprecated Directives</span></h3>
    <dl class="table"><dt><code class="t">.abort</code></dt></dl>
  </div>
</div>
<div class="subsection-level-extent" id="RISC_002dV_002dDirectives">
  <h4 class="subsection"><span>9.38.2 RISC-V Directives</span></h4>
  <dl class="table">
    <dt><span><code class="code">.option <var class="var">argument</var></code><a class="copiable-link" href="#x"> &para;</a></span></dt>
    <dd><p>Modify RISC-V assembler options.</p></dd>
  </dl>
</div>
</body></html>"##;

        let dirs = parse_as_html(html).unwrap();
        let by_name: HashMap<&str, &Directive> =
            dirs.iter().map(|d| (d.name.as_str(), d)).collect();

        let abort = by_name[".abort"];
        assert!(abort.deprecated);
        assert_eq!(
            abort.url.as_deref(),
            Some("https://sourceware.org/binutils/docs/as/Abort.html")
        );

        let incbin = by_name[".incbin"];
        assert_eq!(
            incbin.signatures,
            vec![".incbin \"*file*\"[,*skip*[,*count*]]"]
        );
        assert!(incbin.description.contains("*file*"));
        assert!(incbin.description.contains("Command-Line Options"));
        assert!(!incbin.description.contains("#Invoking"));

        let two_byte = by_name[".2byte"];
        assert_eq!(
            two_byte.url.as_deref(),
            Some("https://sourceware.org/binutils/docs/as/2byte.html")
        );

        let option = by_name[".option"];
        assert!(option.description.starts_with("*(RISC-V)*"));
        assert_eq!(
            option.url.as_deref(),
            Some("https://sourceware.org/binutils/docs/as/RISC_002dV_002dDirectives.html")
        );
    }
}
