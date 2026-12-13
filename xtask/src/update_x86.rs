//! Fetches official Intel® 64 and IA-32 Architectures Software Developer's Manual
//! (`https://github.com/intel/SDM`) directly from GitHub, parses all DocBook +
//! XML instruction specifications in memory, and serializes separate `x86` and
//! `x86_64` instruction databases directly into `asm-lsp/serialized/opcodes/`.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    io::{Cursor, Read},
    path::PathBuf,
    time::Duration,
};

use anyhow::{Context, Result, anyhow};
use asm_lsp::{Arch, BINCODE_CFG, Instruction};
use flate2::read::GzDecoder;
use quick_xml::{Reader, events::Event, name::QName};
use reqwest::blocking::Client;
use serde_json::Value;
use tar::Archive;

use crate::UpdateX86;

const INTEL_SDM_PAGE_PREFIX: &str = "https://intel.github.io/SDM/instruction/";

impl UpdateX86 {
    pub fn run(&self) -> Result<()> {
        let xtask_path: PathBuf = env!("CARGO_MANIFEST_DIR").into();
        let root_path = xtask_path
            .parent()
            .ok_or_else(|| anyhow!("Failed to locate workspace root"))?;

        let url = self.url.clone().unwrap_or_else(|| {
            format!(
                "https://codeload.github.com/intel/SDM/tar.gz/refs/heads/{}",
                self.git_ref
            )
        });

        println!("Downloading official Intel SDM archive:\n  {url}");
        let client = Client::builder()
            .timeout(Duration::from_secs(300))
            .user_agent("asm-lsp-xtask")
            .build()
            .context("Failed to create HTTP client")?;

        let bytes = client
            .get(&url)
            .send()
            .with_context(|| anyhow!("Failed to download {url}"))?
            .error_for_status()
            .with_context(|| anyhow!("HTTP error downloading {url}"))?
            .bytes()
            .with_context(|| anyhow!("Failed to read body from {url}"))?;

        println!(
            "  Downloaded {:.1} MiB, parsing Intel SDM DocBook & XML specs in memory...",
            bytes.len() as f64 / (1024.0 * 1024.0)
        );

        let mut index_json_raw: Option<String> = None;
        let mut docbooks: BTreeMap<String, String> = BTreeMap::new();
        let mut instr_xmls: BTreeMap<String, String> = BTreeMap::new();

        let mut archive = Archive::new(GzDecoder::new(Cursor::new(bytes.as_ref())));
        for entry in archive.entries().context("Failed to iterate intel/SDM tar.gz")? {
            let mut entry = entry.context("Failed to read tar entry")?;
            if !entry.header().entry_type().is_file() {
                continue;
            }
            let path = entry
                .path()
                .context("Failed to read tar path")?
                .to_string_lossy()
                .into_owned();

            if path.ends_with("/data/index.json.gz") {
                let mut gz_bytes = Vec::new();
                entry.read_to_end(&mut gz_bytes)?;
                let mut dec = GzDecoder::new(Cursor::new(gz_bytes));
                let mut json_str = String::new();
                dec.read_to_string(&mut json_str)?;
                index_json_raw = Some(json_str);
            } else if let Some(fname) = path.split_once("/data/sdm/").map(|(_, r)| r)
                && fname.ends_with(".docbook")
            {
                let mut content = String::new();
                if entry.read_to_string(&mut content).is_ok() {
                    let slug = fname.trim_end_matches(".docbook").to_string();
                    docbooks.insert(slug, content);
                }
            } else if let Some(fname) = path.split_once("/data/instruction/").map(|(_, r)| r)
                && fname.ends_with(".xml")
            {
                let mut content = String::new();
                if entry.read_to_string(&mut content).is_ok() {
                    let slug = fname.trim_end_matches(".xml").to_string();
                    instr_xmls.insert(slug, content);
                }
            }
        }

        if docbooks.is_empty() {
            return Err(anyhow!(
                "No DocBook files found under data/sdm/ in {url}"
            ));
        }

        let index_meta = index_json_raw
            .as_deref()
            .map(parse_index_json)
            .transpose()?
            .unwrap_or_default();

        let (x86_instrs, x86_64_instrs) =
            build_x86_instructions(&docbooks, &instr_xmls, &index_meta)?;

        let x86_path = root_path.join("asm-lsp/serialized/opcodes/x86");
        let x86_ser = bincode::encode_to_vec(&x86_instrs, BINCODE_CFG)?;
        std::fs::write(&x86_path, &x86_ser)
            .with_context(|| anyhow!("Failed to write {}", x86_path.display()))?;

        let x64_path = root_path.join("asm-lsp/serialized/opcodes/x86_64");
        let x64_ser = bincode::encode_to_vec(&x86_64_instrs, BINCODE_CFG)?;
        std::fs::write(&x64_path, &x64_ser)
            .with_context(|| anyhow!("Failed to write {}", x64_path.display()))?;

        println!(
            "  Serialized {} x86 instructions -> {} ({} KB)",
            x86_instrs.len(),
            x86_path.display(),
            x86_ser.len() / 1024
        );
        println!(
            "  Serialized {} x86-64 instructions -> {} ({} KB)",
            x86_64_instrs.len(),
            x64_path.display(),
            x64_ser.len() / 1024
        );
        println!("x86 & x86-64 instruction databases updated from official Intel SDM.");
        Ok(())
    }
}

#[derive(Debug, Default, Clone)]
struct IndexMeta {
    doc_name: String,
    short_desc: String,
    categories: Vec<String>,
    isa_sets: Vec<String>,
}

fn parse_index_json(raw: &str) -> Result<HashMap<String, IndexMeta>> {
    let root: Value = serde_json::from_str(raw).context("Failed to parse data/index.json")?;
    let mut map = HashMap::new();
    if let Some(arr) = root.get("instructions").and_then(Value::as_array) {
        for item in arr {
            let Some(fields) = item.as_array() else {
                continue;
            };
            if fields.len() < 8 {
                continue;
            }
            let doc_name = fields[0].as_str().unwrap_or_default().to_string();
            let short_desc = fields[2].as_str().unwrap_or_default().to_string();
            let categories = fields[3]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(ToString::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let isa_sets = fields[4]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(ToString::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let slug = fields[7].as_str().unwrap_or_default().to_string();
            if !slug.is_empty() {
                map.insert(
                    slug,
                    IndexMeta {
                        doc_name,
                        short_desc,
                        categories,
                        isa_sets,
                    },
                );
            }
        }
    }
    Ok(map)
}

#[derive(Debug, Default, Clone)]
struct XmlMnemonicInfo {
    valid32: bool,
    valid64: bool,
    cpuid_flags: BTreeSet<String>,
}

fn parse_instr_xml_mnemonics(xml: &str) -> HashMap<String, XmlMnemonicInfo> {
    let mut reader = Reader::from_str(xml);
    let mut out: HashMap<String, XmlMnemonicInfo> = HashMap::new();

    let mut cur_v32 = false;
    let mut cur_v64 = false;
    let mut cur_mnems: Vec<String> = Vec::new();
    let mut cur_flags: Vec<String> = Vec::new();
    let mut in_cpuid_flag = false;
    let mut flag_buf = String::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => match e.name() {
                QName(b"iform") => {
                    cur_v32 = false;
                    cur_v64 = false;
                    cur_mnems.clear();
                    cur_flags.clear();
                    for attr in e.attributes().flatten() {
                        match attr.key.into_inner() {
                            b"valid32" => {
                                cur_v32 = attr.unescape_value().is_ok_and(|v| v == "V");
                            }
                            b"valid64" => {
                                cur_v64 = attr.unescape_value().is_ok_and(|v| v == "V");
                            }
                            _ => {}
                        }
                    }
                }
                QName(b"assembly-syntax") => {
                    for attr in e.attributes().flatten() {
                        if attr.key.into_inner() == b"mnemonic"
                            && let Ok(v) = attr.unescape_value()
                        {
                            let m = v.trim().to_ascii_lowercase();
                            if !m.is_empty() && !m.contains(' ') {
                                cur_mnems.push(m);
                            }
                        }
                    }
                }
                QName(b"cpuid-flag") => {
                    in_cpuid_flag = true;
                    flag_buf.clear();
                }
                _ => {}
            },
            Ok(Event::Empty(ref e)) => {
                if e.name() == QName(b"assembly-syntax") {
                    for attr in e.attributes().flatten() {
                        if attr.key.into_inner() == b"mnemonic"
                            && let Ok(v) = attr.unescape_value()
                        {
                            let m = v.trim().to_ascii_lowercase();
                            if !m.is_empty() && !m.contains(' ') {
                                cur_mnems.push(m);
                            }
                        }
                    }
                }
            }
            Ok(Event::Text(ref t)) if in_cpuid_flag => {
                if let Ok(s) = t.unescape() {
                    flag_buf.push_str(&s);
                }
            }
            Ok(Event::End(ref e)) => match e.name() {
                QName(b"cpuid-flag") => {
                    in_cpuid_flag = false;
                    let f = flag_buf.trim().to_string();
                    if !f.is_empty() {
                        cur_flags.push(f);
                    }
                }
                QName(b"iform") => {
                    for mn in &cur_mnems {
                        let entry = out.entry(mn.clone()).or_default();
                        entry.valid32 |= cur_v32;
                        entry.valid64 |= cur_v64;
                        for f in &cur_flags {
                            entry.cpuid_flags.insert(f.clone());
                        }
                    }
                }
                _ => {}
            },
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }

    out
}

#[derive(Debug, Default)]
struct ParsedDocbook {
    doc_name: String,
    shortdesc: String,
    longdesc_paras: Vec<String>,
    flags_affected: String,
    tables: Vec<ParsedTable>,
}

#[derive(Debug, Default)]
struct ParsedTable {
    headers: Vec<String>,
    rows: Vec<Vec<Vec<String>>>,
}

fn clean_text(raw: &str) -> String {
    let cleaned = raw.replace(['\u{00ad}', '\u{200b}'], "").replace('\u{2028}', " ");
    let mut out = String::with_capacity(cleaned.len());
    let mut prev_space = false;
    for ch in cleaned.chars() {
        if ch.is_whitespace() {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

const fn is_skipped_tag(name: QName<'_>) -> bool {
    matches!(
        name.into_inner(),
        b"footnote"
            | b"footnoteref"
            | b"indexterm"
            | b"superscript"
            | b"anchor"
            | b"copyright"
            | b"col"
    )
}

fn parse_docbook(xml: &str) -> Result<ParsedDocbook> {
    let mut reader = Reader::from_str(xml);
    let mut doc = ParsedDocbook::default();

    let mut skip_depth = 0usize;
    let mut in_shortdesc = false;
    let mut in_encoding_table = false;
    let mut in_table = false;
    let mut in_thead = false;
    let mut in_tbody = false;
    let mut in_th = false;
    let mut in_td = false;
    let mut in_td_para = false;
    let mut in_longdesc = false;
    let mut in_longdesc_para = false;
    let mut in_flags = false;
    let mut in_flags_para = false;

    let mut buf = String::new();
    let mut cur_table = ParsedTable::default();
    let mut cur_row: Vec<Vec<String>> = Vec::new();
    let mut cur_cell_paras: Vec<String> = Vec::new();
    let mut flags_paras: Vec<String> = Vec::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                if skip_depth > 0 {
                    skip_depth += 1;
                    continue;
                }
                if is_skipped_tag(e.name()) {
                    skip_depth = 1;
                    continue;
                }
                match e.name() {
                    QName(b"instruction") => {
                        for attr in e.attributes().flatten() {
                            if attr.key.into_inner() == b"name"
                                && let Ok(v) = attr.unescape_value()
                            {
                                doc.doc_name = clean_text(&v);
                            }
                        }
                    }
                    QName(b"shortdesc") => {
                        in_shortdesc = true;
                        buf.clear();
                    }
                    QName(b"encoding_table") => in_encoding_table = true,
                    QName(b"table") if in_encoding_table => {
                        in_table = true;
                        cur_table = ParsedTable::default();
                    }
                    QName(b"thead") if in_table => in_thead = true,
                    QName(b"tbody") if in_table => in_tbody = true,
                    QName(b"th") if in_thead => {
                        in_th = true;
                        buf.clear();
                    }
                    QName(b"tr") if in_tbody => {
                        cur_row.clear();
                    }
                    QName(b"td") if in_tbody => {
                        in_td = true;
                        cur_cell_paras.clear();
                        buf.clear();
                    }
                    QName(b"para") if in_td => {
                        in_td_para = true;
                        buf.clear();
                    }
                    QName(b"longdesc") => in_longdesc = true,
                    QName(b"para") if in_longdesc && !in_encoding_table => {
                        in_longdesc_para = true;
                        buf.clear();
                    }
                    QName(b"subsection") => {
                        for attr in e.attributes().flatten() {
                            if attr.key.into_inner() == b"title"
                                && let Ok(v) = attr.unescape_value()
                            {
                                let t = v.trim();
                                if t.eq_ignore_ascii_case("Flags Affected")
                                    || t.eq_ignore_ascii_case("FPU Flags Affected")
                                {
                                    in_flags = true;
                                }
                            }
                        }
                    }
                    QName(b"para") if in_flags => {
                        in_flags_para = true;
                        buf.clear();
                    }
                    _ => {}
                }
            }
            Ok(Event::Text(ref t)) if skip_depth == 0 => {
                if (in_shortdesc || in_th || in_td || in_longdesc_para || in_flags_para)
                    && let Ok(s) = t.unescape()
                {
                    buf.push_str(&s);
                }
            }
            Ok(Event::End(ref e)) => {
                if skip_depth > 0 {
                    skip_depth -= 1;
                    continue;
                }
                match e.name() {
                    QName(b"shortdesc") if in_shortdesc => {
                        in_shortdesc = false;
                        doc.shortdesc = clean_text(&buf);
                        buf.clear();
                    }
                    QName(b"encoding_table") => in_encoding_table = false,
                    QName(b"table") if in_table => {
                        in_table = false;
                        doc.tables.push(std::mem::take(&mut cur_table));
                    }
                    QName(b"thead") if in_thead => in_thead = false,
                    QName(b"tbody") if in_tbody => in_tbody = false,
                    QName(b"th") if in_th => {
                        in_th = false;
                        cur_table.headers.push(clean_text(&buf));
                        buf.clear();
                    }
                    QName(b"para") if in_td_para => {
                        in_td_para = false;
                        let p = clean_text(&buf);
                        if !p.is_empty() {
                            cur_cell_paras.push(p);
                        }
                        buf.clear();
                    }
                    QName(b"td") if in_td => {
                        in_td = false;
                        let rem = clean_text(&buf);
                        if cur_cell_paras.is_empty() && !rem.is_empty() {
                            cur_cell_paras.push(rem);
                        }
                        buf.clear();
                        cur_row.push(std::mem::take(&mut cur_cell_paras));
                    }
                    QName(b"tr") if in_tbody => {
                        if !cur_row.is_empty() {
                            cur_table.rows.push(std::mem::take(&mut cur_row));
                        }
                    }
                    QName(b"para") if in_longdesc_para => {
                        in_longdesc_para = false;
                        let p = clean_text(&buf);
                        if !p.is_empty() {
                            doc.longdesc_paras.push(p);
                        }
                        buf.clear();
                    }
                    QName(b"longdesc") => in_longdesc = false,
                    QName(b"para") if in_flags_para => {
                        in_flags_para = false;
                        let p = clean_text(&buf);
                        if !p.is_empty() {
                            flags_paras.push(p);
                        }
                        buf.clear();
                    }
                    QName(b"subsection") if in_flags => {
                        in_flags = false;
                    }
                    _ => {}
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => {
                return Err(anyhow!(
                    "DocBook XML parse error at {}: {e}",
                    reader.buffer_position()
                ));
            }
            _ => {}
        }
    }

    if !flags_paras.is_empty() {
        doc.flags_affected = flags_paras.join(" ");
    }

    Ok(doc)
}

fn is_mode_valid(cell: &str) -> bool {
    let lc = cell.trim().to_ascii_lowercase();
    if lc.is_empty() {
        return false;
    }
    if lc.starts_with("valid") {
        return true;
    }
    if lc == "v" || lc.starts_with("v ") || lc.starts_with("v(") {
        return true;
    }
    // Handles `V1`, `V*` footnote-annotated `V`
    let mut chars = lc.chars();
    chars.next() == Some('v') && chars.all(|c| c.is_ascii_digit() || matches!(c, '*' | '.'))
}

fn parse_mode_flags(
    headers: &[String],
    row: &[Vec<String>],
) -> (bool, bool, Option<String>, Option<String>) {
    let mut mode64: Option<bool> = None;
    let mut mode32: Option<bool> = None;
    let mut cpuid: Option<String> = None;
    let mut desc: Option<String> = None;

    for (idx, h_raw) in headers.iter().enumerate() {
        let h = h_raw.to_ascii_lowercase();
        let Some(cell_paras) = row.get(idx) else {
            continue;
        };
        let cell_text = cell_paras.join(" ");
        let cell_trim = cell_text.trim();

        if h.contains("64/32") {
            if let Some((lhs, rhs)) = cell_trim.split_once('/') {
                mode64 = Some(is_mode_valid(lhs));
                mode32 = Some(is_mode_valid(rhs));
            }
        } else if h.contains("64-bit") || h.contains("64 bit") {
            mode64 = Some(is_mode_valid(cell_trim));
        } else if h.contains("compat") || h.contains("leg") || h.contains("32-bit") {
            mode32 = Some(is_mode_valid(cell_trim));
        } else if h.contains("cpuid") || h.contains("feature") {
            if !cell_trim.is_empty() {
                cpuid = Some(cell_trim.to_string());
            }
        } else if h.contains("description") && !cell_trim.is_empty() {
            desc = Some(cell_trim.to_string());
        }
    }

    (
        mode32.unwrap_or(true),
        mode64.unwrap_or(true),
        cpuid,
        desc,
    )
}

fn looks_like_opcode_prefix(tok: &str) -> bool {
    let u = tok.to_ascii_uppercase();
    if matches!(
        u.as_str(),
        "NP" | "REX" | "REX.W" | "REX.R" | "NFx" | "+" | "/R" | "IB" | "IW" | "ID" | "IO" | "CB"
            | "CW" | "CD" | "CP" | "CO" | "CT" | "IS4"
    ) {
        return true;
    }
    if u.starts_with("VEX.")
        || u.starts_with("EVEX.")
        || u.starts_with("REX.")
        || u.starts_with('/')
        || u.starts_with("!(")
    {
        return true;
    }
    // 2-hex-digit opcode byte (e.g. 0F, 66, F2, F3, 38, 3A, 89, B0+rb, 50+rw)
    let base = u.split('+').next().unwrap_or(&u);
    base.len() == 2 && base.chars().all(|c| c.is_ascii_hexdigit())
}

fn extract_instruction_line(
    headers: &[String],
    row: &[Vec<String>],
    known_mnems: &BTreeSet<String>,
) -> Option<(String, String)> {
    let h0 = headers.first().map(|s| s.to_ascii_lowercase()).unwrap_or_default();
    let h1 = headers.get(1).map(|s| s.to_ascii_lowercase()).unwrap_or_default();

    let raw_instr = if h0.contains("opcode") && h0.contains("instruction") && h1.is_empty() {
        // Layout like CRC32.docbook where `<th>Opcode/Instruction</th><th></th>` spans two separate `<td>` columns
        row.get(1)?.join(" ")
    } else if h0.contains("opcode") && h0.contains("instruction") {
        let paras = row.first()?;
        if paras.is_empty() {
            return None;
        }
        // Prefer the last para unless an earlier one matches better
        let candidate = paras.last()?.trim();
        // Handle rare single-para combined `VEX.128... 49 C0 TILERELEASE` or `... /r ibVPERMILPS ...`
        strip_leading_opcode_from_combined(candidate, known_mnems)
    } else if h1.contains("instruction") {
        row.get(1)?.join(" ")
    } else {
        row.first()?.last()?.clone()
    };

    let mut line = clean_text(&raw_instr);
    if line.is_empty() {
        return None;
    }

    // Strip leading lock/rep/rex prefixes when extracting the canonical mnemonic
    let mut parts: Vec<&str> = line.split_whitespace().collect();
    if parts.is_empty() {
        return None;
    }

    // Sometimes `REX.W + MOV ...` appears in the instruction column
    while parts.len() >= 2
        && (parts[0].eq_ignore_ascii_case("REX.W")
            || parts[0] == "+"
            || parts[0].eq_ignore_ascii_case("LOCK")
            || parts[0].eq_ignore_ascii_case("REP")
            || parts[0].eq_ignore_ascii_case("REPE")
            || parts[0].eq_ignore_ascii_case("REPZ")
            || parts[0].eq_ignore_ascii_case("REPNE")
            || parts[0].eq_ignore_ascii_case("REPNZ"))
    {
        parts.remove(0);
    }

    let mut raw_mnem = parts.first()?.trim_end_matches('*').to_ascii_lowercase();
    // Handle stray footnote digit directly attached to mnemonic (e.g. `fnstsw1` -> `fnstsw`)
    if !known_mnems.contains(&raw_mnem)
        && raw_mnem.len() > 2
        && raw_mnem.ends_with(|c: char| c.is_ascii_digit())
    {
        let stripped = raw_mnem.trim_end_matches(|c: char| c.is_ascii_digit());
        if known_mnems.contains(stripped) {
            raw_mnem = stripped.to_string();
            // Also clean the template mnemonic token
            if let Some((first, rest)) = line.split_once(' ') {
                line = format!("{} {rest}", first.trim_end_matches(|c: char| c.is_ascii_digit()));
            } else {
                line = line.trim_end_matches(|c: char| c.is_ascii_digit()).to_string();
            }
        }
    }

    if !raw_mnem.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        || !raw_mnem
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return None;
    }
    // Reject obvious hex/opcode garbage
    if looks_like_opcode_prefix(&raw_mnem) && !known_mnems.contains(&raw_mnem) {
        return None;
    }

    Some((raw_mnem, line))
}

fn strip_leading_opcode_from_combined(candidate: &str, known_mnems: &BTreeSet<String>) -> String {
    let tokens: Vec<&str> = candidate.split_whitespace().collect();
    if tokens.is_empty() {
        return String::new();
    }
    if !looks_like_opcode_prefix(tokens[0]) {
        return candidate.to_string();
    }
    // Scan for first token that is a known mnemonic or ends with a known mnemonic (e.g. `ibVPERMILPS`)
    for (idx, tok) in tokens.iter().enumerate() {
        let lc = tok.trim_end_matches('*').to_ascii_lowercase();
        if known_mnems.contains(&lc) {
            return tokens[idx..].join(" ");
        }
        // Handle concatenated `ibVPERMILPS`
        for pref in ["ib", "iw", "id"] {
            if let Some(rest) = tok.strip_prefix(pref)
                && known_mnems.contains(&rest.to_ascii_lowercase())
            {
                let mut rebuilt = vec![rest];
                rebuilt.extend_from_slice(&tokens[idx + 1..]);
                return rebuilt.join(" ");
            }
        }
    }
    // Fallback: skip all leading opcode tokens
    let first_non_op = tokens
        .iter()
        .position(|t| !looks_like_opcode_prefix(t))
        .unwrap_or(0);
    tokens[first_non_op..].join(" ")
}

fn x86_isa_rank(isa: &str) -> u8 {
    match isa {
        "Base" => 0,
        "Legacy" => 1,
        "CMOV" | "CMPXCHG8B" | "CMPXCHG16B" | "LAHF-SAHF" | "RDTSC" | "RDTSCP" | "CPUID"
        | "MOVBE" | "POPCNT" | "LZCNT" | "BMI1" | "BMI2" | "ADX" | "FSGSBASE" | "CLFLUSH"
        | "CLFLUSHOPT" | "CLWB" | "CLDEMOTE" | "PREFETCHW" | "PREFETCHI" => 2,
        "x87" | "FCMOV" => 3,
        "MMX" => 4,
        "SSE" => 5,
        "SSE2" => 6,
        "SSE3" => 7,
        "SSSE3" => 8,
        "SSE4.1" => 9,
        "SSE4.2" => 10,
        "AVX" | "F16C" => 11,
        "FMA" => 12,
        "AVX2" => 13,
        "AES" | "VAES" | "PCLMULQDQ" | "VPCLMULQDQ" | "GFNI" | "SHA" | "SHA512" | "SM3" | "SM4"
        | "KeyLocker" | "RDRAND" | "RDSEED" => 14,
        s if s.starts_with("AVX-512") || s.starts_with("AVX10") || s.starts_with("AVX-") => 15,
        s if s.starts_with("AMX") => 16,
        "CET" | "MPX" | "WAITPKG" | "SERIALIZE" | "UINTR" | "MOVDIRI" | "MOVDIR64B" | "ENQCMD"
        | "HRESET" | "PTWRITE" | "RDPID" | "TSX" | "RAO-INT" | "CMPCCXADD" | "APX"
        | "USER-MSR" => 17,
        "System" | "VMX" | "SGX" | "SMX" | "FRED" | "LKGS" | "INVPCID" | "PKU" | "XSAVE"
        | "MONITOR" => 18,
        _ => 19,
    }
}

fn normalize_single_cpuid_token(raw: &str) -> Option<String> {
    let u = raw
        .trim()
        .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '.' && c != '_' && c != '-')
        .to_ascii_uppercase();
    if u.is_empty() || matches!(u.as_str(), "AND" | "OR" | "NOT" | "N/A" | "NONE" | "BOTH") {
        return None;
    }
    let mapped = match u.as_str() {
        "I86" | "I186" | "I286" | "I386" | "I486" | "PENTIUM" | "PPRO" | "LONGMODE"
        | "INTEL64" | "PAUSE" | "FAT_NOP" | "I286PROT" => "Base",
        "X87" | "FPU" => "x87",
        "FCMOV" => "FCMOV",
        "PENTIUMMMX" | "MMX" | "SSE2MMX" => "MMX",
        "CMOV" => "CMOV",
        "CMPXCHG8B" | "CX8" => "CMPXCHG8B",
        "CMPXCHG16B" | "CX16" => "CMPXCHG16B",
        "LAHF" | "LAHF_SAHF" | "LAHF-SAHF" => "LAHF-SAHF",
        "RDTSC" => "RDTSC",
        "RDTSCP" => "RDTSCP",
        "MOVBE" | "MOVEBE" => "MOVBE",
        "POPCNT" => "POPCNT",
        "LZCNT" => "LZCNT",
        "BMI1" | "BMI" => "BMI1",
        "BMI2" => "BMI2",
        "ADX" | "ADOX_ADCX" | "ADOXADCX" => "ADX",
        "FSGSBASE" | "RDWRFSGS" => "FSGSBASE",
        "CLFLUSH" => "CLFLUSH",
        "CLFLUSHOPT" => "CLFLUSHOPT",
        "CLWB" => "CLWB",
        "CLDEMOTE" => "CLDEMOTE",
        "PREFETCHW" | "3DNOW_PREFETCH" => "PREFETCHW",
        "PREFETCHI" | "ICACHE_PREFETCH" => "PREFETCHI",
        "SSE" | "SSE_PREFETCH" | "FXSAVE" => "SSE",
        "SSE2" => "SSE2",
        "SSE3" => "SSE3",
        "SSSE3" => "SSSE3",
        "SSE4.1" | "SSE4_1" | "SSE41" | "SSE4" => "SSE4.1",
        "SSE4.2" | "SSE4_2" | "SSE42" => "SSE4.2",
        "AVX" | "AVX_SUPP" | "AVX_FP16" => "AVX",
        "F16C" => "F16C",
        "FMA" => "FMA",
        "AVX2" | "AVX2GATHER" => "AVX2",
        "AES" => "AES",
        "VAES" => "VAES",
        "PCLMULQDQ" => "PCLMULQDQ",
        "VPCLMULQDQ" => "VPCLMULQDQ",
        "GFNI" => "GFNI",
        "SHA" => "SHA",
        "SHA512" => "SHA512",
        "SM3" => "SM3",
        "SM4" => "SM4",
        "AESKLE" | "KL" | "WIDEKL" | "KLENABLED" | "KLSUPPORTED" | "KLWIDE" | "KEYLOCKER"
        | "KEYLOCKER_WIDE" => "KeyLocker",
        "RDRAND" => "RDRAND",
        "RDSEED" => "RDSEED",
        "CET" | "CET_IBT" | "CET_SS" | "IBT" | "SHSTK" => "CET",
        "MPX" => "MPX",
        "WAITPKG" => "WAITPKG",
        "SERIALIZE" => "SERIALIZE",
        "UINTR" => "UINTR",
        "MOVDIRI" => "MOVDIRI",
        "MOVDIR64B" => "MOVDIR64B",
        "ENQCMD" => "ENQCMD",
        "HRESET" => "HRESET",
        "PTWRITE" => "PTWRITE",
        "RDPID" | "RDP" => "RDPID",
        "RTM" | "HLE" | "TSX" | "TSXLDTRK" | "TSX_LDTRK" => "TSX",
        "RAO_INT" | "RAO-INT" => "RAO-INT",
        "CMPCCXADD" => "CMPCCXADD",
        "USER_MSR" | "USER-MSR" => "USER-MSR",
        "VMX" => "VMX",
        "SGX" => "SGX",
        "SMX" => "SMX",
        "FRED" => "FRED",
        "LKGS" => "LKGS",
        "INVPCID" => "INVPCID",
        "PKU" | "OSPKE" | "OSPKU" => "PKU",
        "XSAVE" | "OSXSAVE" | "XSAVEOPT" | "XSAVEC" | "XSAVES" => "XSAVE",
        "MONITOR" => "MONITOR",
        "MSRLIST" | "MSR_IMM" | "PCONFIG" | "SMAP" | "SEP" | "INTELPT" => "System",
        "BF16" => "AVX-512",
        "VPINSR_VPEXTR_YMM_ZMM" => "AVX10",
        s if s.starts_with("AVX512") => "AVX-512",
        s if s.starts_with("AVX10") => "AVX10",
        s if s.starts_with("AVX_VNNI") || s.starts_with("AVX-VNNI") => "AVX-VNNI",
        s if s.starts_with("AVX_IFMA") || s.starts_with("AVX-IFMA") => "AVX-IFMA",
        s if s.starts_with("AVX_NE") || s.starts_with("AVX-NE") => "AVX-NE-CONVERT",
        s if s.starts_with("AMX") => "AMX",
        s if s.starts_with("APX") => "APX",
        _ => return None,
    };
    Some(mapped.to_string())
}

fn classify_cpuid_expr(
    expr: Option<&str>,
    categories: &[String],
    xml_flags: &BTreeSet<String>,
    index_isa_sets: &[String],
) -> String {
    let mut best: Option<String> = None;

    if let Some(raw) = expr {
        // Split on whitespace/parens/slashes to read individual feature tokens
        for tok in raw.split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | ',' | '/')) {
            if let Some(norm) = normalize_single_cpuid_token(tok) {
                pick_best_isa(&mut best, &norm);
            }
        }
    }

    if best.is_none() {
        for flag in xml_flags {
            if let Some(norm) = normalize_single_cpuid_token(flag) {
                pick_best_isa(&mut best, &norm);
            }
        }
    }

    if best.is_none() {
        for set_name in index_isa_sets {
            if let Some(norm) = normalize_single_cpuid_token(set_name) {
                pick_best_isa(&mut best, &norm);
            }
        }
    }

    if let Some(found) = best {
        return found;
    }

    // Classify base instructions without CPUID flag using Intel SDM categories
    if categories.iter().any(|c| c.starts_with("fp/x87")) {
        return "x87".to_string();
    }
    if categories
        .iter()
        .any(|c| c == "integer/arithmetic/decimal")
    {
        return "Legacy".to_string();
    }
    if categories.iter().any(|c| {
        c.starts_with("system")
            || c.starts_with("virtualization")
            || c.starts_with("smm")
            || c.starts_with("sgx")
            || c.starts_with("security")
    }) {
        return "System".to_string();
    }

    "Base".to_string()
}

fn pick_best_isa(slot: &mut Option<String>, candidate: &str) {
    match slot.as_deref() {
        Some(curr) if x86_isa_rank(curr) <= x86_isa_rank(candidate) => {}
        _ => *slot = Some(candidate.to_string()),
    }
}

#[derive(Default)]
struct MnemonicAcc {
    shortdesc: String,
    row_descs: Vec<String>,
    longdesc: String,
    flags_affected: String,
    templates: Vec<String>,
    isa: Option<String>,
    url: Option<String>,
    has_exact_page: bool,
}

fn push_unique_capped(vec: &mut Vec<String>, item: String, max_len: usize) {
    if !item.is_empty() && vec.len() < max_len && !vec.iter().any(|x| x == &item) {
        vec.push(item);
    }
}

fn build_x86_instructions(
    docbooks: &BTreeMap<String, String>,
    instr_xmls: &BTreeMap<String, String>,
    index_meta: &HashMap<String, IndexMeta>,
) -> Result<(Vec<Instruction>, Vec<Instruction>)> {
    let mut map32 = BTreeMap::<String, MnemonicAcc>::new();
    let mut map64 = BTreeMap::<String, MnemonicAcc>::new();

    for (slug, db_xml) in docbooks {
        let doc = parse_docbook(db_xml)
            .with_context(|| anyhow!("Failed to parse Intel SDM DocBook: {slug}.docbook"))?;
        let meta = index_meta.get(slug);
        let xml_info = instr_xmls
            .get(slug)
            .map(|x| parse_instr_xml_mnemonics(x))
            .unwrap_or_default();

        // Build set of known mnemonics for this page (from XML + docbook name)
        let mut known_mnems: BTreeSet<String> = xml_info.keys().cloned().collect();
        for part in doc
            .doc_name
            .split(['/', ',', ' '])
            .chain(
                meta.map_or("", |m| m.doc_name.as_str())
                    .split(['/', ',', ' ']),
            )
        {
            let p = part.trim().to_ascii_lowercase();
            if p.len() >= 2 && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                known_mnems.insert(p);
            }
        }

        let categories = meta.map(|m| m.categories.as_slice()).unwrap_or(&[]);
        let index_isa_sets = meta.map(|m| m.isa_sets.as_slice()).unwrap_or(&[]);
        let shortdesc = if !doc.shortdesc.is_empty() {
            doc.shortdesc.clone()
        } else {
            meta.map(|m| m.short_desc.clone()).unwrap_or_default()
        };

        // Keep concise, readable first 2-3 paragraphs from `<longdesc>` (max ~1000 chars)
        let mut longdesc = String::new();
        for para in &doc.longdesc_paras {
            if para.starts_with("IA-32 Architecture Compatibility")
                || para.starts_with("For further information")
            {
                continue;
            }
            if !longdesc.is_empty() && longdesc.len() + para.len() + 2 > 1000 {
                break;
            }
            if !longdesc.is_empty() {
                longdesc.push_str("\n\n");
            }
            longdesc.push_str(para);
            if longdesc.len() >= 450 {
                break;
            }
        }

        let page_url = format!("{INTEL_SDM_PAGE_PREFIX}{slug}.html");
        let empty_flags = BTreeSet::new();

        for table in &doc.tables {
            for row in &table.rows {
                let Some((mnem, template)) = extract_instruction_line(&table.headers, row, &known_mnems)
                else {
                    continue;
                };
                let (mut v32, mut v64, cpuid, row_desc) = parse_mode_flags(&table.headers, row);
                if let Some(xi) = xml_info.get(&mnem) {
                    // If DocBook table lacked explicit mode columns, trust XML flags
                    if !table.headers.iter().any(|h| {
                        let hl = h.to_ascii_lowercase();
                        hl.contains("64") || hl.contains("compat")
                    }) {
                        v32 = xi.valid32;
                        v64 = xi.valid64;
                    }
                }
                let xml_flags = xml_info
                    .get(&mnem)
                    .map_or(&empty_flags, |xi| &xi.cpuid_flags);
                let isa = classify_cpuid_expr(cpuid.as_deref(), categories, xml_flags, index_isa_sets);

                let annotated_tpl = match cpuid.as_deref() {
                    Some(c) if !c.is_empty() && isa != "Base" => format!("{template}  [{c}]"),
                    _ => template,
                };

                let is_exact_page = slug.eq_ignore_ascii_case(&mnem);
                let update_acc = |target: &mut BTreeMap<String, MnemonicAcc>| {
                    let acc = target.entry(mnem.clone()).or_default();
                    if is_exact_page && !acc.has_exact_page {
                        // Dedicated page (e.g. `MOVQ.docbook` for `movq`) takes precedence over
                        // multi-mnemonic pages (e.g. `MOVD-MOVQ.docbook`) for summary & URL.
                        acc.has_exact_page = true;
                        if !shortdesc.is_empty() {
                            acc.shortdesc.clone_from(&shortdesc);
                        }
                        if !longdesc.is_empty() {
                            acc.longdesc.clone_from(&longdesc);
                        }
                        if !doc.flags_affected.is_empty() {
                            acc.flags_affected.clone_from(&doc.flags_affected);
                        }
                        acc.url = Some(page_url.clone());
                        acc.row_descs.clear();
                    } else {
                        if acc.shortdesc.is_empty() {
                            acc.shortdesc.clone_from(&shortdesc);
                        }
                        if acc.longdesc.is_empty() {
                            acc.longdesc.clone_from(&longdesc);
                        }
                        if acc.flags_affected.is_empty() {
                            acc.flags_affected.clone_from(&doc.flags_affected);
                        }
                        if acc.url.is_none() {
                            acc.url = Some(page_url.clone());
                        }
                    }
                    pick_best_isa(&mut acc.isa, &isa);
                    push_unique_capped(&mut acc.templates, annotated_tpl.clone(), 24);
                    if !acc.has_exact_page
                        && let Some(ref rd) = row_desc
                        && known_mnems.len() > 2
                    {
                        push_unique_capped(&mut acc.row_descs, rd.clone(), 3);
                    }
                };

                if v32 {
                    update_acc(&mut map32);
                }
                if v64 {
                    update_acc(&mut map64);
                }
            }
        }
    }

    let mut x86_map = finalize_arch_map(Arch::X86, map32);
    let mut x64_map = finalize_arch_map(Arch::X86_64, map64);

    // Fill the small handful of core instructions not yet ported into Intel's preview SDM repo.
    // Using `or_insert_with` ensures official intel/SDM entries automatically win once added.
    insert_preview_gap_fallbacks(&mut x86_map, &mut x64_map);

    Ok((x86_map.into_values().collect(), x64_map.into_values().collect()))
}

fn finalize_arch_map(
    arch: Arch,
    accs: BTreeMap<String, MnemonicAcc>,
) -> BTreeMap<String, Instruction> {
    let mut out = BTreeMap::new();
    for (name, acc) in accs {
        let isa_label = acc.isa.clone().unwrap_or_else(|| "Base".to_string());
        let mut parts = Vec::new();
        if !acc.shortdesc.is_empty() {
            parts.push(format!("**{}** (`{isa_label}`)", acc.shortdesc));
        } else {
            parts.push(format!("ISA: `{isa_label}`"));
        }
        // For multi-mnemonic pages (like Jcc / CMOVcc / SETcc), surface specific row description
        if !acc.row_descs.is_empty() {
            let joined = acc.row_descs.join(" ");
            if !joined.eq_ignore_ascii_case(&acc.shortdesc) {
                parts.push(joined);
            }
        }
        if !acc.longdesc.is_empty() {
            parts.push(acc.longdesc);
        }
        if !acc.flags_affected.is_empty() {
            parts.push(format!("**Flags Affected:** {}", acc.flags_affected));
        }

        let sort_tier = x86_isa_rank(&isa_label);
        out.insert(
            name.clone(),
            Instruction {
                name,
                summary: parts.join("\n\n"),
                forms: Vec::new(),
                asm_templates: acc.templates,
                aliases: Vec::new(),
                url: acc.url,
                arch,
                isa: Some(isa_label),
                sort_tier,
            },
        );
    }
    out
}

struct GapFallback {
    name: &'static str,
    isa: &'static str,
    shortdesc: &'static str,
    detail: &'static str,
    templates32: &'static [&'static str],
    templates64: &'static [&'static str],
}

fn insert_preview_gap_fallbacks(
    x86_map: &mut BTreeMap<String, Instruction>,
    x64_map: &mut BTreeMap<String, Instruction>,
) {
    const GAPS: &[GapFallback] = &[
        GapFallback {
            name: "nop",
            isa: "Base",
            shortdesc: "No Operation",
            detail: "Performs no operation. Takes up space in the instruction stream without affecting machine context except the instruction pointer.",
            templates32: &["NOP", "NOP r/m16", "NOP r/m32"],
            templates64: &["NOP", "NOP r/m16", "NOP r/m32"],
        },
        GapFallback {
            name: "pause",
            isa: "SSE2",
            shortdesc: "Spin Loop Hint",
            detail: "Improves the performance of spin-wait loops by providing a hint to the processor that the code sequence is a spin-wait loop.",
            templates32: &["PAUSE"],
            templates64: &["PAUSE"],
        },
        GapFallback {
            name: "sysret",
            isa: "Base",
            shortdesc: "Return From Fast System Call",
            detail: "Returns from an OS system-call handler to user code at privilege level 3, loading RIP from RCX and RFLAGS from R11.",
            templates32: &[],
            templates64: &["SYSRET"],
        },
        GapFallback {
            name: "in",
            isa: "Base",
            shortdesc: "Input From Port",
            detail: "Copies the value from the I/O port specified with the second operand (source) to the destination operand (AL, AX, or EAX).",
            templates32: &["IN AL, imm8", "IN AX, imm8", "IN EAX, imm8", "IN AL, DX", "IN AX, DX", "IN EAX, DX"],
            templates64: &["IN AL, imm8", "IN AX, imm8", "IN EAX, imm8", "IN AL, DX", "IN AX, DX", "IN EAX, DX"],
        },
        GapFallback {
            name: "out",
            isa: "Base",
            shortdesc: "Output to Port",
            detail: "Copies the value from the second operand (AL, AX, or EAX) to the I/O port specified with the destination operand.",
            templates32: &["OUT imm8, AL", "OUT imm8, AX", "OUT imm8, EAX", "OUT DX, AL", "OUT DX, AX", "OUT DX, EAX"],
            templates64: &["OUT imm8, AL", "OUT imm8, AX", "OUT imm8, EAX", "OUT DX, AL", "OUT DX, AX", "OUT DX, EAX"],
        },
        GapFallback {
            name: "ltr",
            isa: "System",
            shortdesc: "Load Task Register",
            detail: "Loads the source operand into the segment selector field of the task register.",
            templates32: &["LTR r/m16"],
            templates64: &["LTR r/m16"],
        },
        GapFallback {
            name: "invlpg",
            isa: "System",
            shortdesc: "Invalidate TLB Entries",
            detail: "Invalidates any translation lookaside buffer (TLB) entries specified with the source operand.",
            templates32: &["INVLPG m"],
            templates64: &["INVLPG m"],
        },
        GapFallback {
            name: "rdrand",
            isa: "RDRAND",
            shortdesc: "Read Random Number",
            detail: "Loads a hardware-generated random value into the destination register and sets CF=1 on success.",
            templates32: &["RDRAND r16", "RDRAND r32"],
            templates64: &["RDRAND r16", "RDRAND r32", "RDRAND r64"],
        },
        GapFallback {
            name: "rdseed",
            isa: "RDSEED",
            shortdesc: "Read Random SEED",
            detail: "Loads a hardware-generated random seed value into the destination register and sets CF=1 on success.",
            templates32: &["RDSEED r16", "RDSEED r32"],
            templates64: &["RDSEED r16", "RDSEED r32", "RDSEED r64"],
        },
        GapFallback {
            name: "vzeroupper",
            isa: "AVX",
            shortdesc: "Zero Upper Bits of YMM Registers",
            detail: "Zeroes the upper bits of all YMM/ZMM registers above bit 127 to avoid AVX-SSE transition penalties.",
            templates32: &["VZEROUPPER"],
            templates64: &["VZEROUPPER"],
        },
        GapFallback {
            name: "vzeroall",
            isa: "AVX",
            shortdesc: "Zero XMM, YMM, and ZMM Registers",
            detail: "Zeroes the contents of all YMM/ZMM registers.",
            templates32: &["VZEROALL"],
            templates64: &["VZEROALL"],
        },
        GapFallback {
            name: "monitor",
            isa: "MONITOR",
            shortdesc: "Set Up Monitor Address",
            detail: "Arms address monitoring hardware using the linear address specified in EAX/RAX.",
            templates32: &["MONITOR"],
            templates64: &["MONITOR"],
        },
        GapFallback {
            name: "mwait",
            isa: "MONITOR",
            shortdesc: "Monitor Wait",
            detail: "Provides hints to allow the processor to enter an implementation-dependent optimized state until a write occurs to the monitored address range.",
            templates32: &["MWAIT"],
            templates64: &["MWAIT"],
        },
        GapFallback {
            name: "lock",
            isa: "Base",
            shortdesc: "Assert LOCK# Signal Prefix",
            detail: "Causes the processor's LOCK# signal to be asserted during execution of the accompanying read-modify-write memory instruction, turning it into an atomic operation.",
            templates32: &["LOCK instruction"],
            templates64: &["LOCK instruction"],
        },
        GapFallback {
            name: "rep",
            isa: "Base",
            shortdesc: "Repeat String Operation Prefix",
            detail: "Repeats a string instruction (`INS`, `MOVS`, `OUTS`, `LODS`, `STOS`) the number of times specified in the count register (`ECX`/`RCX`).",
            templates32: &["REP string-instruction"],
            templates64: &["REP string-instruction"],
        },
        GapFallback {
            name: "repe",
            isa: "Base",
            shortdesc: "Repeat String Operation While Equal Prefix",
            detail: "Repeats a string comparison instruction (`CMPS`, `SCAS`) while `ZF=1` and count register (`ECX`/`RCX`) is non-zero.",
            templates32: &["REPE string-instruction"],
            templates64: &["REPE string-instruction"],
        },
        GapFallback {
            name: "repz",
            isa: "Base",
            shortdesc: "Repeat String Operation While Zero Prefix",
            detail: "Synonym for `REPE`. Repeats a string comparison instruction while `ZF=1` and count register is non-zero.",
            templates32: &["REPZ string-instruction"],
            templates64: &["REPZ string-instruction"],
        },
        GapFallback {
            name: "repne",
            isa: "Base",
            shortdesc: "Repeat String Operation While Not Equal Prefix",
            detail: "Repeats a string comparison instruction (`CMPS`, `SCAS`) while `ZF=0` and count register (`ECX`/`RCX`) is non-zero.",
            templates32: &["REPNE string-instruction"],
            templates64: &["REPNE string-instruction"],
        },
        GapFallback {
            name: "repnz",
            isa: "Base",
            shortdesc: "Repeat String Operation While Not Zero Prefix",
            detail: "Synonym for `REPNE`. Repeats a string comparison instruction while `ZF=0` and count register is non-zero.",
            templates32: &["REPNZ string-instruction"],
            templates64: &["REPNZ string-instruction"],
        },
    ];

    for g in GAPS {
        let summary = format!("**{}** (`{}`)\n\n{}", g.shortdesc, g.isa, g.detail);
        let sort_tier = x86_isa_rank(g.isa);
        if !g.templates32.is_empty() {
            x86_map.entry(g.name.to_string()).or_insert_with(|| Instruction {
                name: g.name.to_string(),
                summary: summary.clone(),
                forms: Vec::new(),
                asm_templates: g.templates32.iter().map(|s| (*s).to_string()).collect(),
                aliases: Vec::new(),
                url: None,
                arch: Arch::X86,
                isa: Some(g.isa.to_string()),
                sort_tier,
            });
        }
        if !g.templates64.is_empty() {
            x64_map.entry(g.name.to_string()).or_insert_with(|| Instruction {
                name: g.name.to_string(),
                summary,
                forms: Vec::new(),
                asm_templates: g.templates64.iter().map(|s| (*s).to_string()).collect(),
                aliases: Vec::new(),
                url: None,
                arch: Arch::X86_64,
                isa: Some(g.isa.to_string()),
                sort_tier,
            });
        }
    }
}
