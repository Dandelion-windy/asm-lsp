//! Fetches the pre-resolved official RISC-V Unified DB archive
//! (`resolved_spec.tar.gz`) and the official `riscv-non-isa/riscv-asm-manual`
//! (`asm-manual.adoc` for standard pseudoinstructions and aliases), renders
//! `AsciiDoc` via system `asciidoctor` + `htmd`, and serializes them into
//! `asm-lsp/serialized/{opcodes,registers}/riscv`.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    io::{Cursor, Read},
    path::{Path, PathBuf},
    process::Command,
    sync::LazyLock,
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail};
use asm_lsp::{Arch, BINCODE_CFG, Instruction, Register, RegisterType};
use flate2::read::GzDecoder;
use htmd::{
    HtmlToMarkdown,
    element_handler::{Context as HtmdContext, Element, Handlers},
    node::{Node, NodeType},
};
use regex::Regex;
use reqwest::blocking::Client;
use serde::{Deserialize, de::IgnoredAny};
use tar::Archive;

use crate::UpdateRiscv;

const DEFAULT_RESOLVED_SPEC_URL: &str =
    "https://riscv.github.io/riscv-unified-db/resolved_spec/resolved_spec.tar.gz";
const DEFAULT_ASM_MANUAL_URL: &str =
    "https://raw.githubusercontent.com/riscv-non-isa/riscv-asm-manual/main/src/asm-manual.adoc";

impl UpdateRiscv {
    pub fn run(&self) -> Result<()> {
        let xtask_path: PathBuf = env!("CARGO_MANIFEST_DIR").into();
        let root_path = xtask_path
            .parent()
            .ok_or_else(|| anyhow!("Failed to locate workspace root"))?;

        let spec_url = self
            .url
            .clone()
            .unwrap_or_else(|| DEFAULT_RESOLVED_SPEC_URL.to_string());
        let manual_url = self
            .asm_manual_url
            .clone()
            .unwrap_or_else(|| DEFAULT_ASM_MANUAL_URL.to_string());

        let client = Client::builder()
            .timeout(Duration::from_secs(300))
            .user_agent("asm-lsp-xtask")
            .build()
            .context("Failed to create HTTP client")?;

        println!("Downloading official RISC-V Unified DB resolved_spec archive:\n  {spec_url}");
        let spec_bytes = client
            .get(&spec_url)
            .send()
            .with_context(|| anyhow!("Failed to download {spec_url}"))?
            .error_for_status()
            .with_context(|| anyhow!("HTTP error downloading {spec_url}"))?
            .bytes()
            .with_context(|| anyhow!("Failed to read body from {spec_url}"))?;

        println!(
            "  Downloaded {:.1} MiB, loading resolved_spec via index.yaml...",
            spec_bytes.len() as f64 / (1024.0 * 1024.0)
        );
        let spec = load_resolved_spec(spec_bytes.as_ref())?;

        println!("Downloading official RISC-V Assembly Programmer's Manual:\n  {manual_url}");
        let asm_manual_adoc = client
            .get(&manual_url)
            .send()
            .with_context(|| anyhow!("Failed to download {manual_url}"))?
            .error_for_status()
            .with_context(|| anyhow!("HTTP error downloading {manual_url}"))?
            .text()
            .with_context(|| anyhow!("Failed to read body from {manual_url}"))?;

        println!(
            "  Parsed {} instructions, {} CSRs, {} register files; rendering AsciiDoc via asciidoctor...",
            spec.insts.len(),
            spec.csrs.len(),
            spec.register_files.len()
        );
        let (renderer, manual_html) = AsciidocRenderer::build(&spec, &asm_manual_adoc)?;

        let instructions = build_instructions(&spec.insts, &renderer, &manual_html)?;
        let registers = build_registers(&spec.register_files, &spec.csrs, &renderer);

        let opcodes_path = root_path.join("asm-lsp/serialized/opcodes/riscv");
        let opcodes_ser = bincode::encode_to_vec(&instructions, BINCODE_CFG)?;
        std::fs::write(&opcodes_path, &opcodes_ser)
            .with_context(|| anyhow!("Failed to write {}", opcodes_path.display()))?;

        let regs_path = root_path.join("asm-lsp/serialized/registers/riscv");
        let regs_ser = bincode::encode_to_vec(&registers, BINCODE_CFG)?;
        std::fs::write(&regs_path, &regs_ser)
            .with_context(|| anyhow!("Failed to write {}", regs_path.display()))?;

        println!(
            "  Serialized {} RISC-V instructions (incl. riscv-asm-manual pseudoinstructions) -> {} ({} KB)",
            instructions.len(),
            opcodes_path.display(),
            opcodes_ser.len() / 1024
        );
        println!(
            "  Serialized {} RISC-V registers/CSRs -> {} ({} KB)",
            registers.len(),
            regs_path.display(),
            regs_ser.len() / 1024
        );
        println!(
            "RISC-V documentation updated from riscv-unified-db resolved_spec + riscv-asm-manual."
        );
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Typed deserialization for `resolved_spec.tar.gz` (`index.yaml` + YAML docs)
// ---------------------------------------------------------------------------

struct ResolvedSpec {
    insts: Vec<(String, InstDoc)>,
    csrs: Vec<CsrDoc>,
    register_files: Vec<RegisterFileDoc>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum DefinedBy {
    Str(String),
    Extension { extension: Box<Self> },
    AllOf {
        #[serde(rename = "allOf")]
        items: Vec<Self>,
    },
    AnyOf {
        #[serde(rename = "anyOf")]
        items: Vec<Self>,
    },
    OneOf {
        #[serde(rename = "oneOf")]
        items: Vec<Self>,
    },
    Xlen { xlen: u64 },
    Named { name: String },
    Other(IgnoredAny),
}

impl DefinedBy {
    fn format(&self) -> String {
        match self {
            Self::Str(s) | Self::Named { name: s } => s.clone(),
            Self::Extension { extension } => extension.format(),
            Self::AllOf { items } => join_unique(items.iter().map(Self::format), " + "),
            Self::AnyOf { items } | Self::OneOf { items } => {
                join_unique(items.iter().map(Self::format), " / ")
            }
            Self::Xlen { xlen } => format!("RV{xlen}"),
            Self::Other(_) => String::new(),
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct InstDoc {
    name: String,
    long_name: String,
    assembly: String,
    description: String,
    #[serde(rename = "definedBy")]
    defined_by: Option<DefinedBy>,
    pseudoinstructions: Vec<PseudoRef>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct PseudoRef {
    when: String,
    to: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum TextField {
    Str(String),
    List(Vec<ConditionalText>),
}

impl TextField {
    fn as_text(&self) -> String {
        match self {
            Self::Str(s) => s.clone(),
            Self::List(items) => items
                .iter()
                .map(|c| c.text.trim())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("\n\n"),
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ConditionalText {
    text: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum BitLoc {
    Str(String),
    Num(u64),
}

impl fmt::Display for BitLoc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Str(s) => f.write_str(s),
            Self::Num(n) => write!(f, "{n}"),
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct CsrField {
    location: Option<BitLoc>,
    location_rv32: Option<BitLoc>,
    location_rv64: Option<BitLoc>,
    description: Option<TextField>,
}

impl CsrField {
    fn format_location(&self) -> String {
        if let Some(loc) = &self.location {
            return loc.to_string();
        }
        match (
            self.location_rv32.as_ref().map(ToString::to_string),
            self.location_rv64.as_ref().map(ToString::to_string),
        ) {
            (Some(a), Some(b)) if a == b => a,
            (Some(a), Some(b)) => format!("RV32:{a}, RV64:{b}"),
            (None, Some(b)) => format!("RV64:{b}"),
            (Some(a), None) => format!("RV32:{a}"),
            (None, None) => String::new(),
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct CsrDoc {
    name: String,
    long_name: String,
    address: Option<u64>,
    priv_mode: String,
    writable: Option<bool>,
    #[serde(rename = "definedBy")]
    defined_by: Option<DefinedBy>,
    description: String,
    fields: BTreeMap<String, CsrField>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RegisterFileDoc {
    register_class: String,
    registers: Vec<RegisterEntry>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RegisterEntry {
    name: String,
    abi_mnemonics: Vec<String>,
    caller_saved: bool,
    callee_saved: bool,
    description: String,
}

fn load_resolved_spec(tar_gz_bytes: &[u8]) -> Result<ResolvedSpec> {
    let mut raw_files = BTreeMap::<String, String>::new();
    let mut index_key: Option<String> = None;

    let mut archive = Archive::new(GzDecoder::new(Cursor::new(tar_gz_bytes)));
    for entry in archive.entries().context("Failed to read tar.gz entries")? {
        let mut entry = entry.context("Failed to decode tar entry")?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = entry
            .path()
            .context("Failed to read tar path")?
            .to_string_lossy()
            .into_owned();
        if !Path::new(&path)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("yaml"))
        {
            continue;
        }
        if path == "index.yaml" || path.ends_with("/index.yaml") {
            index_key = Some(path.clone());
        }
        let mut content = String::new();
        if entry.read_to_string(&mut content).is_ok() {
            raw_files.insert(path, content);
        }
    }

    let index_path = index_key
        .ok_or_else(|| anyhow!("Missing `index.yaml` in resolved_spec archive"))?;
    let root_prefix = index_path.strip_suffix("index.yaml").unwrap_or_default();
    let index_entries: Vec<String> = serde_yaml::from_str(&raw_files[&index_path])
        .context("Failed to parse `index.yaml`")?;

    let mut insts = Vec::new();
    let mut csrs = Vec::new();
    let mut register_files = Vec::new();

    for rel in index_entries {
        let full_key = format!("{root_prefix}{rel}");
        let Some(content) = raw_files.get(&full_key) else {
            continue;
        };
        if rel.starts_with("inst/") {
            let doc: InstDoc = serde_yaml::from_str(content)
                .with_context(|| anyhow!("Failed to parse instruction YAML `{rel}`"))?;
            insts.push((rel, doc));
        } else if rel.starts_with("csr/") {
            let doc: CsrDoc = serde_yaml::from_str(content)
                .with_context(|| anyhow!("Failed to parse CSR YAML `{rel}`"))?;
            csrs.push(doc);
        } else if rel.starts_with("register_file/") {
            let doc: RegisterFileDoc = serde_yaml::from_str(content)
                .with_context(|| anyhow!("Failed to parse register_file YAML `{rel}`"))?;
            register_files.push(doc);
        }
    }

    if insts.is_empty() {
        bail!("No instruction entries found via `index.yaml` in resolved_spec archive");
    }

    Ok(ResolvedSpec {
        insts,
        csrs,
        register_files,
    })
}

fn join_unique(iter: impl Iterator<Item = String>, sep: &str) -> String {
    let mut seen = BTreeSet::new();
    let mut parts = Vec::new();
    for item in iter {
        if !item.is_empty() && seen.insert(item.clone()) {
            parts.push(item);
        }
    }
    parts.join(sep)
}

// ---------------------------------------------------------------------------
// Shared AsciiDoc -> HTML (system `asciidoctor`) -> Markdown (`htmd`) pipeline
// ---------------------------------------------------------------------------

struct AsciidocRenderer {
    converter: HtmlToMarkdown,
    rendered: BTreeMap<String, String>,
}

impl AsciidocRenderer {
    fn build(spec: &ResolvedSpec, asm_manual_adoc: &str) -> Result<(Self, String)> {
        let mut unique = BTreeMap::<String, usize>::new();
        let mut ordered = Vec::<String>::new();
        let mut intern = |raw: &str| {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && !unique.contains_key(trimmed) {
                let id = ordered.len();
                unique.insert(trimmed.to_string(), id);
                ordered.push(trimmed.to_string());
            }
        };

        for (_, inst) in &spec.insts {
            intern(&inst.description);
        }
        for csr in &spec.csrs {
            intern(&csr.long_name);
            intern(&csr.description);
            for field in csr.fields.values() {
                if let Some(desc) = &field.description {
                    intern(&desc.as_text());
                }
            }
        }
        for rf in &spec.register_files {
            for reg in &rf.registers {
                intern(&reg.description);
            }
        }

        let tmp = tempfile::tempdir().context("Failed to create temp dir for asciidoctor")?;
        let in_dir = tmp.path().join("in");
        let out_dir = tmp.path().join("out");
        std::fs::create_dir_all(&in_dir)?;
        std::fs::create_dir_all(&out_dir)?;

        let mut adoc_paths = Vec::with_capacity(ordered.len() + 1);
        for (id, raw) in ordered.iter().enumerate() {
            let path = in_dir.join(format!("{id}.adoc"));
            std::fs::write(&path, strip_erb(raw))?;
            adoc_paths.push(path);
        }
        let manual_in = in_dir.join("asm-manual.adoc");
        std::fs::write(&manual_in, asm_manual_adoc)?;
        adoc_paths.push(manual_in);

        for chunk in adoc_paths.chunks(500) {
            let output = Command::new("asciidoctor")
                .args(["-b", "html5", "-s", "-q", "-a", "nofooter", "-D"])
                .arg(&out_dir)
                .args(chunk)
                .output()
                .context(
                    "Failed to execute system `asciidoctor`; please install asciidoctor and ensure it is on PATH",
                )?;
            if !output.status.success() {
                bail!(
                    "`asciidoctor` exited with {}: {}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr)
                );
            }
        }

        let converter = build_html_converter();
        let mut rendered = BTreeMap::new();
        for (id, raw) in ordered.into_iter().enumerate() {
            let html = std::fs::read_to_string(out_dir.join(format!("{id}.html")))
                .with_context(|| anyhow!("Missing asciidoctor HTML output for snippet {id}"))?;
            let md = converter
                .convert(&html)
                .with_context(|| anyhow!("Failed to convert HTML to Markdown for snippet {id}"))?;
            rendered.insert(raw, md.trim().to_string());
        }

        let manual_html = std::fs::read_to_string(out_dir.join("asm-manual.html"))
            .context("Missing asciidoctor HTML output for asm-manual.adoc")?;

        Ok((
            Self {
                converter,
                rendered,
            },
            manual_html,
        ))
    }

    fn render(&self, raw: &str, normalize_regs: bool) -> String {
        let Some(md) = self.rendered.get(raw.trim()) else {
            return String::new();
        };
        if normalize_regs {
            normalize_reg_names(md)
        } else {
            md.clone()
        }
    }

    fn first_sentence(&self, raw: &str, max_len: usize) -> String {
        let md = self.render(raw, false);
        if md.is_empty() {
            return String::new();
        }
        let first_para = md
            .split("\n\n")
            .next()
            .unwrap_or_default()
            .replace('\n', " ");
        let first_para = first_para.trim();
        static SENT_RE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^(.+?[.!?])(?:\s|$)").unwrap());
        let mut s = SENT_RE
            .captures(first_para)
            .map_or_else(|| first_para.to_string(), |c| c[1].to_string());
        if s.chars().count() > max_len {
            s = s.chars().take(max_len - 1).collect::<String>();
            s = s.trim_end_matches([' ', ',', ';', ':']).to_string();
            s.push('…');
        }
        s
    }
}

fn build_html_converter() -> HtmlToMarkdown {
    HtmlToMarkdown::builder()
        .add_handler(vec!["sup"], |handlers: &dyn Handlers, element: &Element| {
            if element
                .node
                .attr("class")
                .is_some_and(|c| c.contains("footnote"))
            {
                None
            } else {
                handlers.fallback(element)
            }
        })
        .add_handler(vec!["a"], |handlers: &dyn Handlers, element: &Element| {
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
        .add_handler(vec!["div"], |handlers: &dyn Handlers, element: &Element| {
            let is_admonition = element
                .node
                .attr("class")
                .is_some_and(|c| c.contains("admonitionblock"));
            if !is_admonition {
                return handlers.fallback(element);
            }
            let mut title = String::from("Note");
            let mut body = String::new();
            collect_admonition(handlers, element.node, &mut title, &mut body);
            let body = body.trim();
            if body.is_empty() {
                None
            } else {
                Some(format!("\n\n**{title}:** {body}\n\n").into())
            }
        })
        .build()
}

fn collect_admonition(
    handlers: &dyn Handlers,
    node: &Node<'_>,
    title: &mut String,
    body: &mut String,
) {
    for child in &node.children() {
        if child.tag_name() == Some("td") {
            let cls = child.attr("class");
            if cls.as_deref() == Some("icon") {
                let t = handlers.walk_children_content(&child, HtmdContext::INLINE);
                let t = t.trim();
                if !t.is_empty() {
                    *title = t.to_string();
                }
                continue;
            }
            if cls.as_deref() == Some("content") {
                *body = handlers.walk_children_content(&child, HtmdContext::BLOCK);
                continue;
            }
        }
        collect_admonition(handlers, &child, title, body);
    }
}

/// Strips remaining config-conditional ERB directives (`<% if ... %>`) present
/// in unconfigured (`_`) `resolved_spec` description strings before passing
/// them to `asciidoctor`.
fn strip_erb(text: &str) -> String {
    if !text.contains("<%") {
        return text.to_string();
    }
    static ERB_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?s)<%-?\s*(.*?)\s*-?%>").unwrap());
    let mut out = String::with_capacity(text.len());
    let mut stack: Vec<bool> = Vec::new();
    let mut pos = 0;

    for caps in ERB_RE.captures_iter(text) {
        let m = caps.get(0).unwrap();
        let active = stack.iter().all(|b| *b);
        if active {
            out.push_str(&text[pos..m.start()]);
        }
        let tag = caps[1].trim();
        if tag.starts_with("if ") || tag.starts_with("unless ") {
            stack.push(active);
        } else if tag.starts_with("elsif ") || tag == "else" {
            if let Some(top) = stack.last_mut() {
                *top = false;
            }
        } else if tag == "end" {
            stack.pop();
        }
        pos = m.end();
    }
    if stack.iter().all(|b| *b) {
        out.push_str(&text[pos..]);
    }
    out
}

fn normalize_reg_names(text: &str) -> String {
    static XD_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bxd\b").unwrap());
    static XS1_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bxs1\b").unwrap());
    static XS2_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bxs2\b").unwrap());
    static XS3_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bxs3\b").unwrap());
    let s = XD_RE.replace_all(text, "rd");
    let s = XS1_RE.replace_all(&s, "rs1");
    let s = XS2_RE.replace_all(&s, "rs2");
    XS3_RE.replace_all(&s, "rs3").into_owned()
}

// ---------------------------------------------------------------------------
// Instructions (resolved_spec + riscv-asm-manual pseudoinstructions)
// ---------------------------------------------------------------------------

struct UdbPseudoNote {
    template: String,
    base_name: String,
    when_cond: String,
    base_isa: String,
}

fn build_instructions(
    insts: &[(String, InstDoc)],
    renderer: &AsciidocRenderer,
    manual_html: &str,
) -> Result<Vec<Instruction>> {
    let mut map = BTreeMap::<String, Instruction>::new();
    let mut udb_pseudos = BTreeMap::<String, Vec<UdbPseudoNote>>::new();

    for (rel_path, doc) in insts {
        let name = doc.name.trim().to_ascii_lowercase();
        if name.is_empty() {
            continue;
        }

        let long_name = doc.long_name.trim();
        let mut ext = doc.defined_by.as_ref().map_or_default(DefinedBy::format);
        if ext.is_empty() {
            ext = rel_path.split('/').nth(1).unwrap_or_default().to_string();
        }

        let asm_norm = normalize_reg_names(doc.assembly.trim());
        let template = if asm_norm.is_empty() {
            name.clone()
        } else {
            format!("{name} {asm_norm}")
        };

        let desc = renderer.render(&doc.description, true);
        let header = if long_name.is_empty() {
            format!("Extension: `{ext}`")
        } else {
            format!("**{long_name}** (`{ext}`)")
        };

        let mut parts = vec![header];
        if !desc.is_empty() {
            parts.push(desc);
        }

        if !doc.pseudoinstructions.is_empty() {
            let mut seen = BTreeSet::new();
            let mut ps_list = Vec::new();
            for ps in &doc.pseudoinstructions {
                let to_str = normalize_reg_names(ps.to.trim());
                let head = to_str
                    .split_whitespace()
                    .next()
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                if !to_str.is_empty() && head != name && seen.insert(to_str.clone()) {
                    ps_list.push(format!("`{to_str}`"));
                    udb_pseudos
                        .entry(head)
                        .or_default()
                        .push(UdbPseudoNote {
                            template: to_str,
                            base_name: name.clone(),
                            when_cond: normalize_reg_names(ps.when.trim()),
                            base_isa: ext.clone(),
                        });
                }
            }
            if !ps_list.is_empty() {
                parts.push(format!("**Pseudoinstructions:** {}", ps_list.join(", ")));
            }
        }

        map.insert(
            name.clone(),
            Instruction {
                name,
                summary: parts.join("\n\n"),
                asm_templates: vec![template],
                arch: Arch::RISCV,
                isa: Some(ext),
                ..Default::default()
            },
        );
    }

    merge_asm_manual_pseudoinstructions(&mut map, &renderer.converter, manual_html)?;
    merge_remaining_udb_pseudos(&mut map, &udb_pseudos);

    let mut result: Vec<Instruction> = map.into_values().collect();
    for instr in &mut result {
        instr.sort_tier = riscv_isa_rank(instr.isa.as_deref());
    }
    Ok(result)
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

fn riscv_isa_rank(isa: Option<&str>) -> u8 {
    let Some(raw) = isa else {
        return 13;
    };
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
    if best == u8::MAX { 13 } else { best }
}

struct ManualPseudoForm {
    template: String,
    base_expansion: String,
    meaning: String,
    comment: String,
}

fn merge_asm_manual_pseudoinstructions(
    map: &mut BTreeMap<String, Instruction>,
    converter: &HtmlToMarkdown,
    manual_html: &str,
) -> Result<()> {
    let tree = converter
        .html_to_tree(manual_html)
        .context("Failed to parse asm-manual HTML DOM")?;

    let mut grouped = BTreeMap::<String, Vec<ManualPseudoForm>>::new();
    visit_tag(&tree.root(), "table", &mut |table| {
        parse_manual_pseudo_table(table, converter, &mut grouped);
    });

    if grouped.is_empty() {
        bail!("Parsed zero RISC-V pseudoinstructions from riscv-asm-manual HTML");
    }

    for (mnem, forms) in grouped {
        let mut templates = Vec::new();
        let mut form_lines = Vec::new();
        let mut meaning = String::new();
        let mut inferred_isa: Option<String> = None;

        for f in forms {
            if !templates.iter().any(|t| t == &f.template) {
                templates.push(f.template.clone());
            }
            if meaning.is_empty() && !f.meaning.is_empty() {
                meaning.clone_from(&f.meaning);
            }
            if inferred_isa.is_none() {
                inferred_isa = infer_isa_from_expansion(&f.base_expansion, map);
            }
            if !f.base_expansion.is_empty() {
                let exp_md = if f.base_expansion.starts_with('*') {
                    f.base_expansion.trim_start_matches('*').trim().to_string()
                } else {
                    format!("`{}`", f.base_expansion)
                };
                let comment_note = if f.comment.is_empty() {
                    String::new()
                } else {
                    format!(" — {}", f.comment)
                };
                let line = format!("- `{}` -> {exp_md}{comment_note}", f.template);
                if !form_lines.iter().any(|l| l == &line) {
                    form_lines.push(line);
                }
            }
        }

        if let Some(existing) = map.get_mut(&mnem) {
            let mut added_lines = Vec::new();
            for tpl in templates {
                if !existing.asm_templates.iter().any(|t| t == &tpl) {
                    existing.asm_templates.push(tpl);
                }
            }
            for line in form_lines {
                if !existing.summary.contains(&line) {
                    added_lines.push(line);
                }
            }
            if !added_lines.is_empty() {
                existing
                    .summary
                    .push_str("\n\n**Pseudoinstruction / Macro form(s):**\n");
                existing.summary.push_str(&added_lines.join("\n"));
            }
        } else {
            let isa = inferred_isa.unwrap_or_else(|| {
                if mnem.starts_with("c.") {
                    "C".to_string()
                } else {
                    "I".to_string()
                }
            });
            let title = if meaning.is_empty() {
                format!("**{mnem}** — Pseudoinstruction (`{isa}`)")
            } else {
                format!("**{meaning}** (`{isa}`, pseudoinstruction)")
            };
            let mut parts = vec![title];
            if !form_lines.is_empty() {
                parts.push(format!("**Expansion(s):**\n{}", form_lines.join("\n")));
            }
            map.insert(
                mnem.clone(),
                Instruction {
                    name: mnem,
                    summary: parts.join("\n\n"),
                    asm_templates: templates,
                    arch: Arch::RISCV,
                    isa: Some(isa),
                    ..Default::default()
                },
            );
        }
    }

    for (name, isa, expansion, detail) in [
        (
            "unimp",
            "Zicsr",
            "csrrw x0, cycle, x0",
            "`UNIMP` (`0xC0001073`): 32-bit illegal instruction trap alias for `csrrw x0, cycle, x0` (writing to read-only `cycle` CSR raises an illegal instruction exception). Emitted without the C extension or under `.option norvc`.",
        ),
        (
            "c.unimp",
            "C",
            "0x0000",
            "`C.UNIMP` (`0x0000`): 16-bit compressed all-zeroes illegal instruction trap.",
        ),
    ] {
        map.entry(name.to_string()).or_insert_with(|| Instruction {
            name: name.to_string(),
            summary: format!(
                "**Illegal instruction trap** (`{isa}`, pseudoinstruction)\n\n{detail}\n\n**Expansion(s):**\n- `{name}` -> `{expansion}`"
            ),
            asm_templates: vec![name.to_string()],
            arch: Arch::RISCV,
            isa: Some(isa.to_string()),
            ..Default::default()
        });
    }

    Ok(())
}

fn merge_remaining_udb_pseudos(
    map: &mut BTreeMap<String, Instruction>,
    udb_pseudos: &BTreeMap<String, Vec<UdbPseudoNote>>,
) {
    for (mnem, notes) in udb_pseudos {
        if map.contains_key(mnem) {
            continue;
        }
        let Some(first) = notes.first() else {
            continue;
        };
        let mut templates = Vec::new();
        let mut lines = Vec::new();
        for n in notes {
            if !templates.iter().any(|t| t == &n.template) {
                templates.push(n.template.clone());
            }
            let cond = if n.when_cond.is_empty() {
                String::new()
            } else {
                format!(" (when `{}`)", n.when_cond)
            };
            let line = format!("- `{}` -> `{}`{cond}", n.template, n.base_name);
            if !lines.iter().any(|l| l == &line) {
                lines.push(line);
            }
        }
        let isa = first.base_isa.clone();
        let summary = format!(
            "**{mnem}** — Pseudoinstruction (`{isa}`)\n\n**Expansion(s):**\n{}",
            lines.join("\n")
        );
        map.insert(
            mnem.clone(),
            Instruction {
                name: mnem.clone(),
                summary,
                asm_templates: templates,
                arch: Arch::RISCV,
                isa: Some(isa),
                ..Default::default()
            },
        );
    }
}

fn infer_isa_from_expansion(
    expansion: &str,
    map: &BTreeMap<String, Instruction>,
) -> Option<String> {
    for stmt in expansion.split(';') {
        let head = stmt
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if let Some(isa) = map.get(&head).and_then(|i| i.isa.clone())
            && !isa.is_empty()
        {
            return Some(isa);
        }
    }
    None
}

fn parse_manual_pseudo_table(
    table: &Node<'_>,
    converter: &HtmlToMarkdown,
    out: &mut BTreeMap<String, Vec<ManualPseudoForm>>,
) {
    let mut is_pseudo_table = false;
    let mut saw_first_row = false;

    visit_tag(table, "tr", &mut |row| {
        let children = row.children();
        let cells: Vec<Node<'_>> = children
            .iter()
            .filter(|c| matches!(c.tag_name(), Some("td" | "th")))
            .collect();
        if cells.len() < 3 {
            return;
        }
        let pseudo_raw = extract_cell_code(&cells[0]);
        let base_raw = extract_cell_code(&cells[1]);
        if !saw_first_row {
            saw_first_row = true;
            is_pseudo_table =
                pseudo_raw == "Pseudoinstruction" && base_raw == "Base Instruction(s)";
            return;
        }
        if !is_pseudo_table || pseudo_raw.is_empty() || pseudo_raw == "Pseudoinstruction" {
            return;
        }
        let meaning = render_children_md(&cells[2], converter);
        let comment = cells
            .get(3)
            .map_or_default(|c| render_children_md(c, converter));

        for (template, base_expansion) in expand_shorthand_pair(&pseudo_raw, &base_raw) {
            let mnem = template
                .split_whitespace()
                .next()
                .unwrap_or_default()
                .to_ascii_lowercase();
            if mnem.is_empty() {
                continue;
            }
            out.entry(mnem).or_default().push(ManualPseudoForm {
                template,
                base_expansion,
                meaning: meaning.clone(),
                comment: comment.clone(),
            });
        }
    });
}

fn visit_tag(node: &Node<'_>, tag: &str, f: &mut impl FnMut(&Node<'_>)) {
    for child in &node.children() {
        if child.tag_name() == Some(tag) {
            f(&child);
        } else {
            visit_tag(&child, tag, f);
        }
    }
}

fn extract_cell_code(node: &Node<'_>) -> String {
    fn walk(node: &Node<'_>, out: &mut String) {
        match node.node_type() {
            NodeType::Text => {
                if let Some(t) = node.text() {
                    out.push_str(&t);
                }
            }
            NodeType::Element => {
                if node.tag_name() == Some("sup")
                    && node.attr("class").is_some_and(|c| c.contains("footnote"))
                {
                    return;
                }
                if node.tag_name() == Some("br") {
                    out.push_str("; ");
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
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn render_children_md(node: &Node<'_>, converter: &HtmlToMarkdown) -> String {
    let mut parts = Vec::new();
    for child in &node.children() {
        if let Ok(md) = converter.convert(&child) {
            let trimmed = md.trim();
            if !trimmed.is_empty() {
                parts.push(trimmed.to_string());
            }
        }
    }
    parts.join("\n\n")
}

/// Expands official `riscv-asm-manual` mnemonic shorthands (`l{b|h|w|d}`,
/// `vmsge{u}.vx`, `rdcycle[h]`) in lockstep across the pseudoinstruction
/// template and its base instruction expansion.
fn expand_shorthand_pair(pseudo: &str, base: &str) -> Vec<(String, String)> {
    let mnem = pseudo.split_whitespace().next().unwrap_or_default();

    if let (Some(open), Some(close)) = (mnem.find('{'), mnem.find('}'))
        && open < close
    {
        let pat = &mnem[open..=close];
        let inner = &mnem[open + 1..close];
        let variants: Vec<&str> = if inner.contains('|') {
            inner.split('|').collect()
        } else {
            vec!["", inner]
        };
        return variants
            .into_iter()
            .flat_map(|v| {
                expand_shorthand_pair(&pseudo.replacen(pat, v, 1), &base.replace(pat, v))
            })
            .collect();
    }

    if let (Some(open), Some(close)) = (mnem.find('['), mnem.find(']'))
        && open < close
        && mnem[open + 1..close]
            .chars()
            .all(|c| c.is_ascii_alphabetic())
    {
        let pat = &mnem[open..=close];
        let inner = &mnem[open + 1..close];
        return ["", inner]
            .into_iter()
            .flat_map(|v| {
                expand_shorthand_pair(&pseudo.replacen(pat, v, 1), &base.replace(pat, v))
            })
            .collect();
    }

    vec![(pseudo.to_string(), base.to_string())]
}

// ---------------------------------------------------------------------------
// Registers (resolved_spec register_file/{X,F,V}.yaml + CSR YAMLs)
// ---------------------------------------------------------------------------

fn build_registers(
    register_files: &[RegisterFileDoc],
    csrs: &[CsrDoc],
    renderer: &AsciidocRenderer,
) -> Vec<Register> {
    let mut regs = BTreeMap::<String, Register>::new();
    let add = |regs: &mut BTreeMap<String, Register>,
               name: &str,
               description: String,
               reg_type: RegisterType| {
        let key = name.to_ascii_lowercase();
        regs.insert(
            key.clone(),
            Register {
                name: key,
                description: Some(description),
                reg_type: Some(reg_type),
                arch: Arch::RISCV,
                ..Default::default()
            },
        );
    };

    // 1. Architectural register files (`X`, `F`, `V`) directly from resolved_spec
    for rf in register_files {
        let (reg_type, kind_label) = match rf.register_class.as_str() {
            "general_purpose" => (RegisterType::GeneralPurpose, "Integer register"),
            "floating_point" => (RegisterType::FloatingPoint, "Floating-point register"),
            _ => (RegisterType::SpecialPurpose, "RVV vector register"),
        };

        for entry in &rf.registers {
            let name = entry.name.trim();
            if name.is_empty() {
                continue;
            }
            let desc = renderer.render(&entry.description, false);
            let saver_line = if entry.caller_saved {
                "\nCaller saved"
            } else if entry.callee_saved {
                "\nCallee saved"
            } else {
                ""
            };

            if entry.abi_mnemonics.is_empty() {
                add(&mut regs, name, format!("{desc}{saver_line}"), reg_type);
            } else {
                let abi_str = entry.abi_mnemonics.join("/");
                add(
                    &mut regs,
                    name,
                    format!("ABI: `{abi_str}` — {desc}{saver_line}"),
                    reg_type,
                );
                for abi in &entry.abi_mnemonics {
                    let alias_note = if entry.abi_mnemonics.len() > 1 {
                        format!(" (alias of `{name}` / `{abi_str}`)")
                    } else {
                        format!(" (`{name}`)")
                    };
                    add(
                        &mut regs,
                        abi,
                        format!("{kind_label}{alias_note} — {desc}{saver_line}"),
                        reg_type,
                    );
                }
            }
        }
    }

    // 2. All official CSRs from resolved_spec
    for doc in csrs {
        let name = doc.name.trim().to_ascii_lowercase();
        if name.is_empty() || regs.contains_key(&name) {
            continue;
        }

        let long_name = renderer.render(&doc.long_name, false);
        let ext = doc.defined_by.as_ref().map_or_default(DefinedBy::format);
        let desc = renderer.render(&doc.description, false);

        let mut meta = Vec::new();
        if let Some(a) = doc.address {
            meta.push(format!("CSR `0x{a:03x}`"));
        }
        if !doc.priv_mode.is_empty() {
            meta.push(format!("Privilege: `{}`", doc.priv_mode));
        }
        if let Some(w) = doc.writable {
            meta.push(if w { "Read/Write" } else { "Read-Only" }.to_string());
        }
        if !ext.is_empty() {
            meta.push(format!("Extension: `{ext}`"));
        }

        let mut header = if long_name.is_empty() {
            format!("**{name}**")
        } else {
            format!("**{long_name}**")
        };
        if !meta.is_empty() {
            header.push_str(" — ");
            header.push_str(&meta.join(" | "));
        }

        let mut parts = vec![header];
        if !desc.is_empty() {
            parts.push(desc);
        }

        if !doc.fields.is_empty() {
            let mut field_lines = Vec::new();
            for (fname, field) in &doc.fields {
                let loc = field.format_location();
                let fdesc = field
                    .description
                    .as_ref()
                    .map_or_default(|d| renderer.first_sentence(&d.as_text(), 140));
                let loc_str = if loc.is_empty() {
                    String::new()
                } else {
                    format!(" `[{loc}]`")
                };
                if fdesc.is_empty() {
                    field_lines.push(format!("- `{fname}`{loc_str}"));
                } else {
                    field_lines.push(format!("- `{fname}`{loc_str}: {fdesc}"));
                }
            }
            if !field_lines.is_empty() {
                parts.push(format!("**Fields:**\n{}", field_lines.join("\n")));
            }
        }

        add(&mut regs, &name, parts.join("\n\n"), RegisterType::Control);
    }

    regs.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_converter_handles_admonition_and_links() {
        let conv = build_html_converter();
        let html = r##"<div class="paragraph"><p>See <a href="#sec">Section 1</a> and <a href="https://riscv.org">RISC-V</a>.<sup class="footnote">[1]</sup></p></div>
<div class="admonitionblock note"><table><tr><td class="icon"><div class="title">Note</div></td><td class="content"><div class="paragraph"><p>Uses <code>rs1</code>.</p></div></td></tr></table></div>"##;
        let md = conv.convert(html).unwrap();
        assert!(
            md.contains("See Section 1 and [RISC-V](https://riscv.org)."),
            "got: {md}"
        );
        assert!(!md.contains("[1]"), "footnote ref leaked: {md}");
        assert!(md.contains("**Note:** Uses `rs1`."), "got: {md}");
    }

    #[test]
    fn shorthand_expansion_handles_braces_and_brackets() {
        assert_eq!(
            expand_shorthand_pair("rdcycle[h] rd", "csrrs rd, cycle[h], x0"),
            vec![
                ("rdcycle rd".into(), "csrrs rd, cycle, x0".into()),
                ("rdcycleh rd".into(), "csrrs rd, cycleh, x0".into()),
            ]
        );
        assert_eq!(
            expand_shorthand_pair(
                "l{b|w} rd, symbol",
                "auipc rd, symbol[31:12]; l{b|w} rd, symbol[11:0](rd)"
            ),
            vec![
                (
                    "lb rd, symbol".into(),
                    "auipc rd, symbol[31:12]; lb rd, symbol[11:0](rd)".into()
                ),
                (
                    "lw rd, symbol".into(),
                    "auipc rd, symbol[31:12]; lw rd, symbol[11:0](rd)".into()
                ),
            ]
        );
        assert_eq!(
            expand_shorthand_pair("vmsge{u}.vx vd, va, x", "vmslt{u}.vx vd, va, x"),
            vec![
                ("vmsge.vx vd, va, x".into(), "vmslt.vx vd, va, x".into()),
                ("vmsgeu.vx vd, va, x".into(), "vmsltu.vx vd, va, x".into()),
            ]
        );
    }
}
