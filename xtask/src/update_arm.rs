use std::{
    collections::{BTreeMap, HashMap},
    io::{Cursor, Read},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail};
use asm_lsp::{
    Arch, BINCODE_CFG, Instruction, InstructionAlias, Register, RegisterType, RegisterWidth,
};
use flate2::read::GzDecoder;
use quick_xml::{Reader, events::Event, name::QName};
use regex::Regex;
use reqwest::blocking::Client;
use tar::Archive;

use crate::UpdateArm;

const ARM_DOWNLOADS_PAGE: &str = "https://support.arm.com/architectures/a-profile-architecture";

struct ArmArchiveUrls {
    a64: String,
    aarch32: String,
    sysreg: String,
}

impl UpdateArm {
    pub fn run(&self) -> Result<()> {
        let xtask_path: PathBuf = env!("CARGO_MANIFEST_DIR").into();
        let root_path = xtask_path
            .parent()
            .ok_or_else(|| anyhow!("Failed to locate workspace root"))?;

        let client = Client::builder()
            .timeout(Duration::from_secs(600))
            .build()
            .context("Failed to create HTTP client")?;

        let discovered = if self.a64_url.is_none()
            || self.aarch32_url.is_none()
            || self.sysreg_url.is_none()
        {
            Some(discover_arm_urls(&client)?)
        } else {
            None
        };

        let a64_url = self
            .a64_url
            .clone()
            .or_else(|| discovered.as_ref().map(|d| d.a64.clone()))
            .ok_or_else(|| anyhow!("Could not determine official Arm A64 XML archive URL"))?;
        let aarch32_url = self
            .aarch32_url
            .clone()
            .or_else(|| discovered.as_ref().map(|d| d.aarch32.clone()))
            .ok_or_else(|| anyhow!("Could not determine official Arm AArch32 XML archive URL"))?;
        let sysreg_url = self
            .sysreg_url
            .clone()
            .or_else(|| discovered.as_ref().map(|d| d.sysreg.clone()))
            .ok_or_else(|| anyhow!("Could not determine official Arm SysReg XML archive URL"))?;

        fetch_and_serialize_arm_opcodes(
            &client,
            &aarch32_url,
            Arch::ARM,
            &root_path.join("asm-lsp/serialized/opcodes/arm"),
        )?;
        fetch_and_serialize_arm_opcodes(
            &client,
            &a64_url,
            Arch::ARM64,
            &root_path.join("asm-lsp/serialized/opcodes/arm64"),
        )?;
        fetch_and_serialize_arm_registers(
            &client,
            &sysreg_url,
            &root_path.join("asm-lsp/serialized/registers/arm"),
            &root_path.join("asm-lsp/serialized/registers/arm64"),
        )?;

        println!(
            "ARM & ARM64 instruction and register databases updated from official Arm specifications."
        );
        Ok(())
    }
}

fn fetch_downloads_page(client: &Client) -> Result<String> {
    if let Ok(resp) = client.get(ARM_DOWNLOADS_PAGE).send()
        && resp.status().is_success()
        && let Ok(text) = resp.text()
    {
        return Ok(text);
    }

    let output = Command::new("curl")
        .args(["-fsSL", "--max-time", "30", ARM_DOWNLOADS_PAGE])
        .output()
        .context("Failed to fetch Arm downloads page via curl")?;
    if !output.status.success() {
        bail!(
            "Failed to fetch {ARM_DOWNLOADS_PAGE}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    String::from_utf8(output.stdout).context("Arm downloads page is not valid UTF-8")
}

fn discover_arm_urls(client: &Client) -> Result<ArmArchiveUrls> {
    println!("Discovering latest official Arm A-Profile XML archives from {ARM_DOWNLOADS_PAGE}...");
    let html = fetch_downloads_page(client)?;

    let decoded = html
        .replace("\\u002F", "/")
        .replace("\\u003C", "<")
        .replace("\\u003E", ">")
        .replace("\\u0026", "&")
        .replace("\\/", "/");

    let a64_re = Regex::new(
        r"https://developer\.arm\.com/-/cdn-downloads/permalink/Exploration-Tools-A64-ISA/ISA_A64/ISA_A64_xml_A_profile-(\d{4}-\d{2})\.tar\.gz",
    )?;
    let a32_re = Regex::new(
        r"https://developer\.arm\.com/-/cdn-downloads/permalink/Exploration-Tools-AArch32-ISA/ISA_AArch32/ISA_AArch32_xml_A_profile-(\d{4}-\d{2})\.tar\.gz",
    )?;
    let sysreg_re = Regex::new(
        r"https://developer\.arm\.com/-/cdn-downloads/permalink/Exploration-Tools-Arm-Architecture-System-Registers/SysReg/SysReg_xml_A_profile-(\d{4}-\d{2})\.tar\.gz",
    )?;

    let pick_latest = |re: &Regex, label: &str| -> Result<String> {
        re.captures_iter(&decoded)
            .max_by(|a, b| a[1].cmp(&b[1]))
            .map(|c| c[0].to_string())
            .ok_or_else(|| anyhow!("Failed to locate official Arm {label} archive URL on {ARM_DOWNLOADS_PAGE}"))
    };

    Ok(ArmArchiveUrls {
        a64: pick_latest(&a64_re, "A64 ISA")?,
        aarch32: pick_latest(&a32_re, "AArch32 ISA")?,
        sysreg: pick_latest(&sysreg_re, "SysReg")?,
    })
}

fn read_xmls_from_archive(bytes: &[u8]) -> Result<Vec<(String, String)>> {
    let mut xmls = Vec::new();
    let is_gzip = bytes.len() >= 2 && bytes[0] == 0x1f && bytes[1] == 0x8b;

    if is_gzip {
        let mut archive = Archive::new(GzDecoder::new(Cursor::new(bytes)));
        collect_xml_entries(&mut archive, &mut xmls)?;
    } else {
        // Arm's CDN serves some `.tar.gz` URLs as uncompressed POSIX tar archives.
        let mut archive = Archive::new(Cursor::new(bytes));
        collect_xml_entries(&mut archive, &mut xmls)?;
    }

    xmls.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(xmls)
}

fn collect_xml_entries<R: Read>(
    archive: &mut Archive<R>,
    out: &mut Vec<(String, String)>,
) -> Result<()> {
    for entry in archive.entries().context("Failed to iterate tar archive")? {
        let mut entry = entry.context("Failed to read tar entry")?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = entry
            .path()
            .context("Failed to read tar entry path")?
            .to_string_lossy()
            .into_owned();
        if !path.ends_with(".xml") {
            continue;
        }
        let mut buf = String::new();
        if entry.read_to_string(&mut buf).is_ok() {
            out.push((path, buf));
        }
    }
    Ok(())
}

fn download_bytes(client: &Client, url: &str) -> Result<Vec<u8>> {
    let bytes = client
        .get(url)
        .send()
        .with_context(|| anyhow!("Failed to download {url}"))?
        .error_for_status()
        .with_context(|| anyhow!("HTTP error downloading {url}"))?
        .bytes()
        .with_context(|| anyhow!("Failed to read response body from {url}"))?;
    Ok(bytes.to_vec())
}

fn fetch_and_serialize_arm_opcodes(
    client: &Client,
    url: &str,
    arch: Arch,
    out_path: &Path,
) -> Result<()> {
    println!("Downloading official {arch} XML archive:\n  {url}");
    let bytes = download_bytes(client, url)?;

    println!(
        "  Downloaded {:.1} MiB, parsing XML entries in memory...",
        bytes.len() as f64 / (1024.0 * 1024.0)
    );
    let xmls = read_xmls_from_archive(&bytes)?;
    let instrs = parse_arm_xml_docs(
        arch,
        xmls.iter().map(|(n, c)| (n.as_str(), c.as_str())),
    )?;
    if instrs.is_empty() {
        return Err(anyhow!("Parsed zero instructions from {url}"));
    }

    let serialized = bincode::encode_to_vec(&instrs, BINCODE_CFG)?;
    std::fs::write(out_path, &serialized)
        .with_context(|| anyhow!("Failed to write {}", out_path.display()))?;
    println!(
        "  Serialized {} {arch} instructions -> {} ({} KB)",
        instrs.len(),
        out_path.display(),
        serialized.len() / 1024
    );
    Ok(())
}

fn fetch_and_serialize_arm_registers(
    client: &Client,
    url: &str,
    arm32_out: &Path,
    arm64_out: &Path,
) -> Result<()> {
    println!("Downloading official Arm SysReg XML archive:\n  {url}");
    let bytes = download_bytes(client, url)?;
    println!(
        "  Downloaded {:.1} MiB, parsing SysReg XML entries in memory...",
        bytes.len() as f64 / (1024.0 * 1024.0)
    );

    let xmls = read_xmls_from_archive(&bytes)?;
    let (sys32, sys64) =
        parse_arm_sysreg_xml_docs(xmls.iter().map(|(n, c)| (n.as_str(), c.as_str())))?;

    let arm32_regs = merge_core_and_sysregs(core_arm32_registers(), sys32);
    let arm64_regs = merge_core_and_sysregs(core_arm64_registers(), sys64);

    let ser32 = bincode::encode_to_vec(&arm32_regs, BINCODE_CFG)?;
    std::fs::write(arm32_out, &ser32)
        .with_context(|| anyhow!("Failed to write {}", arm32_out.display()))?;
    println!(
        "  Serialized {} arm registers/SysRegs -> {} ({} KB)",
        arm32_regs.len(),
        arm32_out.display(),
        ser32.len() / 1024
    );

    let ser64 = bincode::encode_to_vec(&arm64_regs, BINCODE_CFG)?;
    std::fs::write(arm64_out, &ser64)
        .with_context(|| anyhow!("Failed to write {}", arm64_out.display()))?;
    println!(
        "  Serialized {} arm64 registers/SysRegs -> {} ({} KB)",
        arm64_regs.len(),
        arm64_out.display(),
        ser64.len() / 1024
    );

    Ok(())
}

fn merge_core_and_sysregs(core: Vec<Register>, sysregs: Vec<Register>) -> Vec<Register> {
    let mut map = BTreeMap::<String, Register>::new();
    for reg in sysregs {
        map.insert(reg.name.clone(), reg);
    }
    // Architectural GPR/FP/SIMD core definitions take precedence where names overlap (e.g. `sp`, `lr`, `pc`)
    for reg in core {
        map.insert(reg.name.clone(), reg);
    }
    map.into_values().collect()
}

fn make_reg(
    arch: Arch,
    name: impl Into<String>,
    description: impl Into<String>,
    reg_type: RegisterType,
    width: RegisterWidth,
) -> Register {
    Register {
        name: name.into().to_ascii_lowercase(),
        description: Some(description.into()),
        reg_type: Some(reg_type),
        width: Some(width),
        arch,
        ..Default::default()
    }
}

fn core_arm32_registers() -> Vec<Register> {
    let mut regs = Vec::new();
    let gpr_info: &[(&str, &[&str], &str)] = &[
        ("r0", &["a1"], "Argument / result / scratch register (AAPCS32, caller-saved)"),
        ("r1", &["a2"], "Argument / result / scratch register (AAPCS32, caller-saved)"),
        ("r2", &["a3"], "Argument / scratch register (AAPCS32, caller-saved)"),
        ("r3", &["a4"], "Argument / scratch register (AAPCS32, caller-saved)"),
        ("r4", &["v1"], "Variable register 1 (AAPCS32, callee-saved)"),
        ("r5", &["v2"], "Variable register 2 (AAPCS32, callee-saved)"),
        ("r6", &["v3"], "Variable register 3 (AAPCS32, callee-saved)"),
        ("r7", &["v4"], "Variable register 4 / Thumb frame pointer / Linux syscall number (callee-saved)"),
        ("r8", &["v5"], "Variable register 5 (AAPCS32, callee-saved)"),
        ("r9", &["v6", "sb"], "Platform / static base register (AAPCS32, callee-saved)"),
        ("r10", &["v7", "sl"], "Variable register 7 / stack limit (AAPCS32, callee-saved)"),
        ("r11", &["v8", "fp"], "Frame pointer (AAPCS32, callee-saved)"),
        ("r12", &["ip"], "Intra-procedure-call scratch register (AAPCS32, caller-saved)"),
        ("r13", &["sp"], "Stack pointer"),
        ("r14", &["lr"], "Link register (return address)"),
        ("r15", &["pc"], "Program counter"),
    ];
    for &(rname, aliases, desc) in gpr_info {
        let alias_str = aliases.join("/");
        let rt = match rname {
            "r13" | "r14" | "r15" => RegisterType::Pointer,
            _ => RegisterType::GeneralPurpose,
        };
        regs.push(make_reg(
            Arch::ARM,
            rname,
            format!("Alias: `{alias_str}` — {desc}"),
            rt,
            RegisterWidth::Bits32,
        ));
        for &alias in aliases {
            regs.push(make_reg(
                Arch::ARM,
                alias,
                format!("AArch32 register (`{rname}`) — {desc}"),
                rt,
                RegisterWidth::Bits32,
            ));
        }
    }

    for i in 0..32 {
        regs.push(make_reg(
            Arch::ARM,
            format!("s{i}"),
            format!("Single-precision VFP/NEON floating-point register `S{i}`"),
            RegisterType::FloatingPoint,
            RegisterWidth::Bits32,
        ));
        regs.push(make_reg(
            Arch::ARM,
            format!("d{i}"),
            format!("Double-precision VFP/NEON floating-point / 64-bit SIMD register `D{i}`"),
            RegisterType::FloatingPoint,
            RegisterWidth::Bits64,
        ));
    }
    for i in 0..16 {
        regs.push(make_reg(
            Arch::ARM,
            format!("q{i}"),
            format!("128-bit Advanced SIMD (NEON) quadword register `Q{i}` (`D{}`:`D{}`)", i * 2 + 1, i * 2),
            RegisterType::FloatingPoint,
            RegisterWidth::Bits128,
        ));
    }
    regs
}

fn core_arm64_registers() -> Vec<Register> {
    let mut regs = Vec::new();
    for i in 0..=30u32 {
        let role = match i {
            0..=7 => "Parameter / result register (AAPCS64, caller-saved)",
            8 => "Indirect result location register `XR` (AAPCS64, caller-saved)",
            9..=15 => "Temporary / scratch register (AAPCS64, caller-saved)",
            16 => "Intra-procedure-call scratch register `IP0` (AAPCS64, caller-saved)",
            17 => "Intra-procedure-call scratch register `IP1` (AAPCS64, caller-saved)",
            18 => "Platform register `PR` (AAPCS64)",
            19..=28 => "Callee-saved register (AAPCS64)",
            29 => "Frame pointer `FP` (AAPCS64, callee-saved)",
            30 => "Procedure link register `LR` (AAPCS64)",
            _ => unreachable!(),
        };
        regs.push(make_reg(
            Arch::ARM64,
            format!("x{i}"),
            format!("64-bit general-purpose register `X{i}` — {role}"),
            RegisterType::GeneralPurpose,
            RegisterWidth::Bits64,
        ));
        regs.push(make_reg(
            Arch::ARM64,
            format!("w{i}"),
            format!("Lower 32-bit view of `X{i}` (writes zero-extend upper 32 bits) — {role}"),
            RegisterType::GeneralPurpose,
            RegisterWidth::Bits32,
        ));
    }

    regs.push(make_reg(Arch::ARM64, "xzr", "64-bit zero register (reads as 0, writes are discarded)", RegisterType::GeneralPurpose, RegisterWidth::Bits64));
    regs.push(make_reg(Arch::ARM64, "wzr", "32-bit zero register (reads as 0, writes are discarded)", RegisterType::GeneralPurpose, RegisterWidth::Bits32));
    regs.push(make_reg(Arch::ARM64, "sp", "64-bit current Stack Pointer", RegisterType::Pointer, RegisterWidth::Bits64));
    regs.push(make_reg(Arch::ARM64, "wsp", "32-bit view of the current Stack Pointer", RegisterType::Pointer, RegisterWidth::Bits32));
    regs.push(make_reg(Arch::ARM64, "pc", "64-bit Program Counter (not directly writable as a GPR in A64)", RegisterType::Pointer, RegisterWidth::Bits64));
    regs.push(make_reg(Arch::ARM64, "fp", "Frame Pointer alias for `X29` (AAPCS64, callee-saved)", RegisterType::Pointer, RegisterWidth::Bits64));
    regs.push(make_reg(Arch::ARM64, "lr", "Link Register alias for `X30` (return address)", RegisterType::Pointer, RegisterWidth::Bits64));

    for i in 0..32 {
        regs.push(make_reg(Arch::ARM64, format!("v{i}"), format!("128-bit SIMD / floating-point vector register `V{i}`"), RegisterType::FloatingPoint, RegisterWidth::Bits128));
        regs.push(make_reg(Arch::ARM64, format!("q{i}"), format!("128-bit quadword scalar FP/SIMD view of `V{i}`"), RegisterType::FloatingPoint, RegisterWidth::Bits128));
        regs.push(make_reg(Arch::ARM64, format!("d{i}"), format!("64-bit double-precision FP/SIMD view of `V{i}`"), RegisterType::FloatingPoint, RegisterWidth::Bits64));
        regs.push(make_reg(Arch::ARM64, format!("s{i}"), format!("32-bit single-precision FP/SIMD view of `V{i}`"), RegisterType::FloatingPoint, RegisterWidth::Bits32));
        regs.push(make_reg(Arch::ARM64, format!("h{i}"), format!("16-bit half-precision FP/SIMD view of `V{i}`"), RegisterType::FloatingPoint, RegisterWidth::Bits16));
        regs.push(make_reg(Arch::ARM64, format!("b{i}"), format!("8-bit byte scalar view of `V{i}`"), RegisterType::FloatingPoint, RegisterWidth::Bits8));
        regs.push(make_reg(Arch::ARM64, format!("z{i}"), format!("SVE scalable vector register `Z{i}` (low 128 bits overlap `V{i}`)"), RegisterType::SpecialPurpose, RegisterWidth::Bits512));
    }
    for i in 0..16 {
        regs.push(make_reg(Arch::ARM64, format!("p{i}"), format!("SVE scalable predicate register `P{i}`"), RegisterType::SpecialPurpose, RegisterWidth::Bits64));
    }

    regs
}

// ---------------------------------------------------------------------------
// Official Arm A-Profile ISA & SysReg XML parsers
// ---------------------------------------------------------------------------

fn bytes_to_str(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap_or_default()
}

fn collapse_ws(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_space = false;
    for ch in input.chars() {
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

fn push_unique(vec: &mut Vec<String>, item: String) {
    if !item.is_empty() && !vec.iter().any(|existing| existing == &item) {
        vec.push(item);
    }
}

fn arm_isa_rank(isa: &str) -> u8 {
    match isa {
        "A64" | "A32/T32" | "A32" | "T32" => 0,
        "System" => 1,
        "FP" => 2,
        "NEON" | "VFP/NEON" => 3,
        "Crypto" => 4,
        "SVE" => 5,
        "SVE2" => 6,
        "SME" => 7,
        "SME2" => 8,
        _ => 9,
    }
}

fn classify_arm_isa(arch: Arch, instr_class: Option<&str>, is_crypto: bool) -> String {
    match arch {
        Arch::ARM64 => match instr_class {
            Some("general") => {
                if is_crypto {
                    "Crypto".to_string()
                } else {
                    "A64".to_string()
                }
            }
            Some("system") => "System".to_string(),
            Some("float") => "FP".to_string(),
            Some("advsimd") => {
                if is_crypto {
                    "Crypto".to_string()
                } else {
                    "NEON".to_string()
                }
            }
            Some("sve") => "SVE".to_string(),
            Some("sve2") => "SVE2".to_string(),
            Some("mortlach") => "SME".to_string(),
            Some("mortlach2") => "SME2".to_string(),
            _ => "A64".to_string(),
        },
        Arch::ARM => match instr_class {
            Some("system") => "System".to_string(),
            Some("fpsimd" | "float" | "advsimd") => {
                if is_crypto {
                    "Crypto".to_string()
                } else {
                    "VFP/NEON".to_string()
                }
            }
            _ => "A32/T32".to_string(),
        },
        _ => String::new(),
    }
}

fn pick_more_foundational_arm_isa(existing: &mut Option<String>, candidate: &str) {
    if candidate.is_empty() {
        return;
    }
    match existing {
        Some(curr) if arm_isa_rank(curr) <= arm_isa_rank(candidate) => {}
        _ => *existing = Some(candidate.to_string()),
    }
}

/// Parses a sequence of `(filename, xml_contents)` pairs from official Arm A-profile
/// ISA XML archives (`ISA_AArch32_xml_*` for `Arch::ARM`, `ISA_A64_xml_*` for `Arch::ARM64`).
fn parse_arm_xml_docs<'a>(
    arch: Arch,
    xml_docs: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Result<Vec<Instruction>> {
    let mut instructions_map = HashMap::<String, Instruction>::new();
    let mut alias_map = HashMap::<String, Vec<InstructionAlias>>::new();
    let mut alias_isa_map = HashMap::<String, String>::new();

    for (file_name, xml) in xml_docs {
        let stem = file_name
            .rsplit('/')
            .next()
            .unwrap_or(file_name)
            .strip_suffix(".xml")
            .unwrap_or(file_name);
        if matches!(
            stem,
            "notice"
                | "constraint_text_mappings"
                | "shared_pseudocode"
                | "encodingindex"
                | "index"
                | "fpsimdindex"
                | "sveindex"
                | "mortlachindex"
                | "a32_encindex"
                | "t32_encindex"
        ) {
            continue;
        }

        parse_single_arm_xml(
            arch,
            xml,
            &mut instructions_map,
            &mut alias_map,
            &mut alias_isa_map,
        )?;
    }

    for (alias_name, mut aliases) in alias_map {
        let alias_isa = alias_isa_map.remove(&alias_name);
        if let Some(entry) = instructions_map.get_mut(&alias_name) {
            entry.aliases.append(&mut aliases);
            if let Some(ref isa) = alias_isa {
                pick_more_foundational_arm_isa(&mut entry.isa, isa);
            }
        } else {
            let summary = aliases.first().map_or_default(|a| a.summary.clone());
            let mut templates = Vec::new();
            for alias in &aliases {
                for tpl in &alias.asm_templates {
                    push_unique(&mut templates, tpl.clone());
                }
            }
            instructions_map.insert(
                alias_name.clone(),
                Instruction {
                    name: alias_name,
                    summary,
                    asm_templates: templates,
                    aliases,
                    arch,
                    isa: alias_isa,
                    ..Default::default()
                },
            );
        }
    }

    let mut result: Vec<Instruction> = instructions_map.into_values().collect();
    for instr in &mut result {
        instr.sort_tier = instr.isa.as_deref().map_or(0, arm_isa_rank);
    }
    result.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(result)
}

fn parse_single_arm_xml(
    arch: Arch,
    xml_contents: &str,
    instructions_map: &mut HashMap<String, Instruction>,
    alias_map: &mut HashMap<String, Vec<InstructionAlias>>,
    alias_isa_map: &mut HashMap<String, String>,
) -> Result<()> {
    let mut reader = Reader::from_str(xml_contents);

    let mut section_type = String::new();
    let mut section_title = String::new();
    let mut top_mnemonic: Option<String> = None;
    let mut top_alias_mnemonic: Option<String> = None;
    let mut top_instr_class: Option<String> = None;
    let mut iclass_mnemonic: Option<String> = None;
    let mut iclass_alias_mnemonic: Option<String> = None;
    let mut iclass_instr_class: Option<String> = None;
    let mut enc_mnemonic: Option<String> = None;
    let mut enc_alias_mnemonic: Option<String> = None;
    let mut enc_instr_class: Option<String> = None;
    let mut is_crypto_feature = false;

    let mut in_desc = false;
    let mut in_brief = false;
    let mut in_authored = false;
    let mut in_authored_first_para = false;
    let mut authored_para_done = false;
    let mut in_aliasto = false;
    let mut in_iclass = false;
    let mut in_encoding = false;
    let mut in_template = false;

    let mut brief_buf = String::new();
    let mut authored_buf = String::new();
    let mut aliasto_buf = String::new();
    let mut curr_template = String::new();

    // Per-encoding collected templates: (mnemonic, alias_mnemonic, instr_class, template)
    type EncTemplateRow = (Option<String>, Option<String>, Option<String>, String);
    let mut enc_templates: Vec<EncTemplateRow> = Vec::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => match e.name() {
                QName(b"alphaindex" | b"encodingindex") => return Ok(()),
                QName(b"instructionsection") => {
                    for attr in e.attributes().flatten() {
                        match attr.key.into_inner() {
                            b"type" => section_type = bytes_to_str(&attr.value).to_string(),
                            b"title" => section_title = bytes_to_str(&attr.value).to_string(),
                            _ => {}
                        }
                    }
                    if section_type != "instruction" && section_type != "alias" {
                        return Ok(());
                    }
                }
                QName(b"desc") => in_desc = true,
                QName(b"brief") if in_desc => in_brief = true,
                QName(b"authored") if in_desc => in_authored = true,
                QName(b"para") if in_authored && !authored_para_done => {
                    in_authored_first_para = true;
                }
                QName(b"aliasto") => in_aliasto = true,
                QName(b"iclass") => {
                    in_iclass = true;
                    iclass_mnemonic = None;
                    iclass_alias_mnemonic = None;
                    iclass_instr_class = None;
                }
                QName(b"encoding") => {
                    in_encoding = true;
                    enc_mnemonic = None;
                    enc_alias_mnemonic = None;
                    enc_instr_class = None;
                }
                QName(b"asmtemplate") if in_encoding => {
                    in_template = true;
                    curr_template.clear();
                }
                _ => {}
            },
            Ok(Event::Empty(ref e)) if e.name() == QName(b"arch_variant") => {
                for attr in e.attributes().flatten() {
                    if attr.key.into_inner() == b"feature" {
                        let feat = bytes_to_str(&attr.value);
                        if feat.contains("AES")
                            || feat.contains("SHA")
                            || feat.contains("SM3")
                            || feat.contains("SM4")
                            || feat.contains("PMULL")
                        {
                            is_crypto_feature = true;
                        }
                    }
                }
            }
            Ok(Event::Empty(ref e)) if e.name() == QName(b"docvar") => {
                let mut key = String::new();
                let mut val = String::new();
                for attr in e.attributes().flatten() {
                    match attr.key.into_inner() {
                        b"key" => key = bytes_to_str(&attr.value).to_string(),
                        b"value" => val = bytes_to_str(&attr.value).to_string(),
                        _ => {}
                    }
                }
                let val_lc = val.trim().to_ascii_lowercase();
                if val_lc.is_empty() {
                    continue;
                }
                if key == "mnemonic" {
                    if in_encoding {
                        enc_mnemonic = Some(val_lc);
                    } else if in_iclass {
                        iclass_mnemonic = Some(val_lc);
                    } else if top_mnemonic.is_none() {
                        top_mnemonic = Some(val_lc);
                    }
                } else if key == "alias_mnemonic" {
                    if in_encoding {
                        enc_alias_mnemonic = Some(val_lc);
                    } else if in_iclass {
                        iclass_alias_mnemonic = Some(val_lc);
                    } else if top_alias_mnemonic.is_none() {
                        top_alias_mnemonic = Some(val_lc);
                    }
                } else if key == "instr-class" {
                    if in_encoding {
                        enc_instr_class = Some(val_lc);
                    } else if in_iclass {
                        iclass_instr_class = Some(val_lc);
                    } else if top_instr_class.is_none() {
                        top_instr_class = Some(val_lc);
                    }
                }
            }
            Ok(Event::Text(ref txt)) => {
                if in_template {
                    if let Ok(cleaned) = txt.unescape() {
                        curr_template.push_str(&cleaned);
                    }
                } else if in_brief {
                    if let Ok(cleaned) = txt.unescape() {
                        brief_buf.push_str(&cleaned);
                    }
                } else if in_authored_first_para {
                    if let Ok(cleaned) = txt.unescape() {
                        authored_buf.push_str(&cleaned);
                    }
                } else if in_aliasto
                    && let Ok(cleaned) = txt.unescape()
                {
                    aliasto_buf.push_str(&cleaned);
                }
            }
            Ok(Event::End(ref e)) => match e.name() {
                QName(b"instructionsection") => break,
                QName(b"desc") => {
                    in_desc = false;
                    in_brief = false;
                    in_authored = false;
                    in_authored_first_para = false;
                }
                QName(b"brief") => in_brief = false,
                QName(b"authored") => {
                    in_authored = false;
                    in_authored_first_para = false;
                }
                QName(b"para") if in_authored_first_para => {
                    in_authored_first_para = false;
                    authored_para_done = true;
                }
                QName(b"aliasto") => in_aliasto = false,
                QName(b"asmtemplate") if in_template => {
                    in_template = false;
                    let cleaned = collapse_ws(&curr_template);
                    if !cleaned.is_empty() {
                        let m = enc_mnemonic
                            .clone()
                            .or_else(|| iclass_mnemonic.clone())
                            .or_else(|| top_mnemonic.clone());
                        let am = enc_alias_mnemonic
                            .clone()
                            .or_else(|| iclass_alias_mnemonic.clone())
                            .or_else(|| top_alias_mnemonic.clone());
                        let ic = enc_instr_class
                            .clone()
                            .or_else(|| iclass_instr_class.clone())
                            .or_else(|| top_instr_class.clone());
                        enc_templates.push((m, am, ic, cleaned));
                    }
                    curr_template.clear();
                }
                QName(b"encoding") => {
                    in_encoding = false;
                    enc_mnemonic = None;
                    enc_alias_mnemonic = None;
                    enc_instr_class = None;
                }
                QName(b"iclass") => {
                    in_iclass = false;
                    iclass_mnemonic = None;
                    iclass_alias_mnemonic = None;
                    iclass_instr_class = None;
                }
                _ => {}
            },
            Ok(Event::Eof) => break,
            Err(e) => return Err(anyhow!("ARM XML parse error at {}: {e}", reader.buffer_position())),
            _ => {}
        }
    }

    let brief = collapse_ws(&brief_buf);
    let authored = collapse_ws(&authored_buf);
    let aliasto = collapse_ws(&aliasto_buf);

    let mut summary = String::new();
    if !brief.is_empty() {
        summary.push_str(&brief);
    }
    if !authored.is_empty() && !authored.eq_ignore_ascii_case(&brief) {
        if !summary.is_empty() {
            summary.push_str("\n\n");
        }
        summary.push_str(&authored);
    }

    if section_type == "alias" {
        let mut by_alias = HashMap::<String, (Option<String>, Vec<String>)>::new();
        for (_, am, ic, tpl) in enc_templates {
            if let Some(name) = am.or_else(|| top_alias_mnemonic.clone()) {
                let isa_str = classify_arm_isa(
                    arch,
                    ic.as_deref().or(top_instr_class.as_deref()),
                    is_crypto_feature,
                );
                let (isa_slot, list) = by_alias.entry(name).or_default();
                pick_more_foundational_arm_isa(isa_slot, &isa_str);
                push_unique(list, tpl);
            }
        }
        if by_alias.is_empty()
            && let Some(name) = top_alias_mnemonic
        {
            let isa_str = classify_arm_isa(arch, top_instr_class.as_deref(), is_crypto_feature);
            by_alias.insert(name, (Some(isa_str), Vec::new()));
        }

        let alias_summary = if aliasto.is_empty() {
            summary
        } else if summary.is_empty() {
            format!("Alias of `{aliasto}`.")
        } else {
            format!("{summary}\n\nAlias of `{aliasto}`.")
        };

        for (alias_name, (isa_opt, templates)) in by_alias {
            if let Some(isa_str) = isa_opt {
                let entry_isa = alias_isa_map.get(&alias_name).cloned();
                let mut merged = entry_isa;
                pick_more_foundational_arm_isa(&mut merged, &isa_str);
                if let Some(m) = merged {
                    alias_isa_map.insert(alias_name.clone(), m);
                }
            }
            let entry = alias_map.entry(alias_name).or_default();
            entry.push(InstructionAlias {
                title: section_title.clone(),
                summary: alias_summary.clone(),
                asm_templates: templates,
            });
        }
    } else if section_type == "instruction" {
        let mut by_mnem = HashMap::<String, (Option<String>, Vec<String>)>::new();
        for (m, _, ic, tpl) in enc_templates {
            if let Some(name) = m.or_else(|| top_mnemonic.clone()) {
                let isa_str = classify_arm_isa(
                    arch,
                    ic.as_deref().or(top_instr_class.as_deref()),
                    is_crypto_feature,
                );
                let (isa_slot, list) = by_mnem.entry(name).or_default();
                pick_more_foundational_arm_isa(isa_slot, &isa_str);
                push_unique(list, tpl);
            }
        }
        if by_mnem.is_empty()
            && let Some(name) = top_mnemonic
        {
            let isa_str = classify_arm_isa(arch, top_instr_class.as_deref(), is_crypto_feature);
            by_mnem.insert(name, (Some(isa_str), Vec::new()));
        }

        for (mnem, (isa_opt, templates)) in by_mnem {
            if let Some(existing) = instructions_map.get_mut(&mnem) {
                for tpl in templates {
                    push_unique(&mut existing.asm_templates, tpl);
                }
                if existing.summary.is_empty() {
                    existing.summary.clone_from(&summary);
                }
                if let Some(ref isa_str) = isa_opt {
                    pick_more_foundational_arm_isa(&mut existing.isa, isa_str);
                }
            } else {
                instructions_map.insert(
                    mnem.clone(),
                    Instruction {
                        name: mnem,
                        summary: summary.clone(),
                        asm_templates: templates,
                        arch,
                        isa: isa_opt,
                        ..Default::default()
                    },
                );
            }
        }
    }

    Ok(())
}

/// Parses a sequence of `(filename, xml_contents)` pairs from Arm's official
/// `SysReg_xml_A_profile-*.tar.gz` archive into `(arm32_sysregs, arm64_sysregs)`.
fn parse_arm_sysreg_xml_docs<'a>(
    xml_docs: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Result<(Vec<Register>, Vec<Register>)> {
    let mut arm32 = HashMap::<String, Register>::new();
    let mut arm64 = HashMap::<String, Register>::new();

    for (file_name, xml) in xml_docs {
        let base = file_name.rsplit('/').next().unwrap_or(file_name);
        if !base.starts_with("AArch64-") && !base.starts_with("AArch32-") {
            continue;
        }
        parse_single_arm_sysreg_xml(xml, &mut arm32, &mut arm64)?;
    }

    let mut v32: Vec<Register> = arm32.into_values().collect();
    v32.sort_by(|a, b| a.name.cmp(&b.name));
    let mut v64: Vec<Register> = arm64.into_values().collect();
    v64.sort_by(|a, b| a.name.cmp(&b.name));
    Ok((v32, v64))
}

fn first_sentence_compact(text: &str, max_chars: usize) -> String {
    let cleaned = collapse_ws(text);
    if cleaned.is_empty() {
        return String::new();
    }
    let sentence = cleaned
        .find(". ")
        .map_or(cleaned.as_str(), |idx| &cleaned[..=idx]);
    if sentence.chars().count() <= max_chars {
        return sentence.to_string();
    }
    let mut out: String = sentence.chars().take(max_chars.saturating_sub(1)).collect();
    while out.ends_with([' ', ',', ';', ':']) {
        out.pop();
    }
    out.push('…');
    out
}

fn parse_single_arm_sysreg_xml(
    xml_contents: &str,
    arm32: &mut HashMap<String, Register>,
    arm64: &mut HashMap<String, Register>,
) -> Result<()> {
    let mut reader = Reader::from_str(xml_contents);

    let mut in_register = false;
    let mut exec_state = String::new();
    let mut short_name = String::new();
    let mut long_name = String::new();
    let mut purpose = String::new();
    let mut reg_width: Option<RegisterWidth> = None;
    let mut array_start: Option<u32> = None;
    let mut array_end: Option<u32> = None;

    let mut in_short_name = false;
    let mut in_long_name = false;
    let mut in_array_start = false;
    let mut in_array_end = false;
    let mut in_purpose = false;
    let mut in_purpose_para = false;
    let mut purpose_done = false;

    let mut in_first_fields = false;
    let mut finished_first_fields = false;
    let mut in_field = false;
    let mut in_field_name = false;
    let mut in_field_msb = false;
    let mut in_field_lsb = false;
    let mut in_field_desc = false;
    let mut in_field_desc_para = false;
    let mut field_desc_done = false;

    let mut field_name = String::new();
    let mut field_msb = String::new();
    let mut field_lsb = String::new();
    let mut field_desc = String::new();
    let mut fields_out: Vec<String> = Vec::new();
    let mut seen_fields: Vec<String> = Vec::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => match e.name() {
                QName(b"register") => {
                    let mut is_reg = false;
                    let mut is_stub = false;
                    exec_state.clear();
                    for attr in e.attributes().flatten() {
                        match attr.key.into_inner() {
                            b"execution_state" => {
                                exec_state = bytes_to_str(&attr.value).to_string();
                            }
                            b"is_register" => {
                                is_reg = bytes_to_str(&attr.value).eq_ignore_ascii_case("true");
                            }
                            b"is_stub_entry" => {
                                is_stub = bytes_to_str(&attr.value).eq_ignore_ascii_case("true");
                            }
                            _ => {}
                        }
                    }
                    if is_reg && !is_stub && (exec_state == "AArch64" || exec_state == "AArch32") {
                        in_register = true;
                        short_name.clear();
                        long_name.clear();
                        purpose.clear();
                        reg_width = None;
                        array_start = None;
                        array_end = None;
                        purpose_done = false;
                        in_first_fields = false;
                        finished_first_fields = false;
                        fields_out.clear();
                        seen_fields.clear();
                    }
                }
                QName(b"reg_short_name") if in_register => in_short_name = true,
                QName(b"reg_long_name") if in_register => in_long_name = true,
                QName(b"reg_array_start") if in_register => in_array_start = true,
                QName(b"reg_array_end") if in_register => in_array_end = true,
                QName(b"purpose_text") if in_register => in_purpose = true,
                QName(b"para") if in_purpose && !purpose_done => in_purpose_para = true,
                QName(b"fields") if in_register && !finished_first_fields => {
                    in_first_fields = true;
                    for attr in e.attributes().flatten() {
                        if attr.key.into_inner() == b"length" {
                            match bytes_to_str(&attr.value) {
                                "64" => reg_width = Some(RegisterWidth::Bits64),
                                "32" => reg_width = Some(RegisterWidth::Bits32),
                                "128" => reg_width = Some(RegisterWidth::Bits128),
                                _ => {}
                            }
                        }
                    }
                }
                QName(b"field") if in_first_fields => {
                    in_field = true;
                    field_name.clear();
                    field_msb.clear();
                    field_lsb.clear();
                    field_desc.clear();
                    field_desc_done = false;
                }
                QName(b"field_name") if in_field => in_field_name = true,
                QName(b"field_msb") if in_field => in_field_msb = true,
                QName(b"field_lsb") if in_field => in_field_lsb = true,
                QName(b"field_description") if in_field => in_field_desc = true,
                QName(b"para") if in_field_desc && !field_desc_done => in_field_desc_para = true,
                _ => {}
            },
            Ok(Event::Text(ref txt)) => {
                if !in_register {
                    continue;
                }
                if let Ok(cleaned) = txt.unescape() {
                    if in_short_name {
                        short_name.push_str(&cleaned);
                    } else if in_long_name {
                        long_name.push_str(&cleaned);
                    } else if in_array_start {
                        array_start = cleaned.trim().parse::<u32>().ok();
                    } else if in_array_end {
                        array_end = cleaned.trim().parse::<u32>().ok();
                    } else if in_purpose_para {
                        purpose.push_str(&cleaned);
                    } else if in_field_name {
                        field_name.push_str(&cleaned);
                    } else if in_field_msb {
                        field_msb.push_str(&cleaned);
                    } else if in_field_lsb {
                        field_lsb.push_str(&cleaned);
                    } else if in_field_desc_para {
                        field_desc.push_str(&cleaned);
                    }
                }
            }
            Ok(Event::End(ref e)) => match e.name() {
                QName(b"reg_short_name") => in_short_name = false,
                QName(b"reg_long_name") => in_long_name = false,
                QName(b"reg_array_start") => in_array_start = false,
                QName(b"reg_array_end") => in_array_end = false,
                QName(b"para") if in_purpose_para => {
                    in_purpose_para = false;
                    purpose_done = true;
                }
                QName(b"purpose_text") => {
                    in_purpose = false;
                    in_purpose_para = false;
                }
                QName(b"field_name") => in_field_name = false,
                QName(b"field_msb") => in_field_msb = false,
                QName(b"field_lsb") => in_field_lsb = false,
                QName(b"para") if in_field_desc_para => {
                    in_field_desc_para = false;
                    field_desc_done = true;
                }
                QName(b"field_description") => {
                    in_field_desc = false;
                    in_field_desc_para = false;
                }
                QName(b"field") if in_field => {
                    in_field = false;
                    let fname = collapse_ws(&field_name);
                    if !fname.is_empty()
                        && !fname.eq_ignore_ascii_case("0")
                        && !fname.eq_ignore_ascii_case("1")
                        && !fname.starts_with("RES")
                        && !seen_fields.contains(&fname)
                        && fields_out.len() < 32
                    {
                        seen_fields.push(fname.clone());
                        let msb = field_msb.trim();
                        let lsb = field_lsb.trim();
                        let range = if msb.is_empty() {
                            String::new()
                        } else if lsb.is_empty() || msb == lsb {
                            format!(" `[{msb}]`")
                        } else {
                            format!(" `[{msb}:{lsb}]`")
                        };
                        let fdesc = first_sentence_compact(&field_desc, 120);
                        if fdesc.is_empty() {
                            fields_out.push(format!("- `{fname}`{range}"));
                        } else {
                            fields_out.push(format!("- `{fname}`{range}: {fdesc}"));
                        }
                    }
                }
                QName(b"fields") if in_first_fields => {
                    in_first_fields = false;
                    finished_first_fields = true;
                }
                QName(b"register") if in_register => {
                    in_register = false;
                    let short = collapse_ws(&short_name);
                    if short.is_empty() {
                        continue;
                    }
                    let long = collapse_ws(&long_name);
                    let purp = collapse_ws(&purpose);
                    let mut parts = Vec::new();
                    if !long.is_empty() {
                        parts.push(format!("**{long}** ({exec_state} System Register)"));
                    } else {
                        parts.push(format!("{exec_state} System Register"));
                    }
                    if !purp.is_empty() {
                        parts.push(purp);
                    }
                    if !fields_out.is_empty() {
                        parts.push(format!("**Fields:**\n{}", fields_out.join("\n")));
                    }
                    let description = parts.join("\n\n");

                    let (arch, target_map) = if exec_state == "AArch64" {
                        (Arch::ARM64, &mut *arm64)
                    } else {
                        (Arch::ARM, &mut *arm32)
                    };

                    let reg_type = if matches!(
                        short.to_ascii_lowercase().as_str(),
                        "fpcr" | "fpsr" | "fpscr" | "fpexc"
                    ) {
                        RegisterType::FloatingPoint
                    } else if matches!(
                        short.to_ascii_lowercase().as_str(),
                        "nzcv" | "daif" | "currentel" | "spsel" | "cpsr" | "apsr"
                    ) {
                        RegisterType::Flag
                    } else {
                        RegisterType::Control
                    };

                    // Expand indexed register arrays like `PMEVCNTR<n>_EL0` (0..=30)
                    let mut names_to_insert = Vec::new();
                    if let (Some(start), Some(end)) = (array_start, array_end)
                        && short.contains("<n>")
                        && end >= start
                        && end - start <= 32
                    {
                        for idx in start..=end {
                            names_to_insert.push(
                                short.replace("<n>", &idx.to_string()).to_ascii_lowercase(),
                            );
                        }
                    } else if !short.contains('<') && !short.contains(' ') {
                        names_to_insert.push(short.to_ascii_lowercase());
                    }

                    for reg_name in names_to_insert {
                        target_map.entry(reg_name.clone()).or_insert_with(|| Register {
                            name: reg_name,
                            description: Some(description.clone()),
                            reg_type: Some(reg_type),
                            width: reg_width,
                            arch,
                            ..Default::default()
                        });
                    }
                }
                _ => {}
            },
            Ok(Event::Eof) => break,
            Err(e) => {
                return Err(anyhow!(
                    "ARM SysReg XML parse error at {}: {e}",
                    reader.buffer_position()
                ));
            }
            _ => {}
        }
    }

    Ok(())
}
