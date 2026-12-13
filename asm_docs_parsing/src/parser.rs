use std::{collections::HashMap, str::FromStr};

use anyhow::{Result, anyhow};
use quick_xml::de::from_str;
use serde::Deserialize;

use asm_lsp::{
    Arch, Assembler, AvrStatusRegister, AvrTiming, Directive, Instruction, InstructionForm,
    OperandType, Register, RegisterBitInfo, RegisterType, RegisterWidth,
};

#[derive(Deserialize)]
struct XmlVal {
    #[serde(rename = "@value")]
    value: String,
}

#[derive(Deserialize)]
struct XmlAvrInstructionSet {
    #[serde(rename = "@name")]
    name: String,
    #[serde(rename = "Instruction", default)]
    instructions: Vec<XmlAvrInstruction>,
}

#[derive(Deserialize)]
struct XmlAvrInstruction {
    #[serde(rename = "@name")]
    name: String,
    #[serde(rename = "@summary", default)]
    summary: String,
    #[serde(rename = "Version", default)]
    versions: Vec<XmlAvrVersion>,
}

#[derive(Deserialize)]
struct XmlAvrVersion {
    #[serde(rename = "@value")]
    value: String,
    #[serde(rename = "InstructionForm", default)]
    forms: Vec<XmlAvrForm>,
}

#[derive(Deserialize)]
struct XmlAvrForm {
    #[serde(rename = "@mnemonic")]
    mnemonic: Option<String>,
    #[serde(rename = "@summary")]
    summary: Option<String>,
    #[serde(rename = "Operand", default)]
    operands: Vec<XmlOperand>,
    #[serde(rename = "Clocks")]
    clocks: Option<XmlClocks>,
    #[serde(rename = "SREG")]
    sreg: Option<XmlSreg>,
}

#[derive(Deserialize)]
struct XmlOperand {
    #[serde(rename = "@type")]
    type_: String,
}

#[derive(Deserialize)]
struct XmlClocks {
    #[serde(rename = "AVRe")]
    avre: Option<XmlVal>,
    #[serde(rename = "AVRxm")]
    avrxm: Option<XmlVal>,
    #[serde(rename = "AVRxt")]
    avrxt: Option<XmlVal>,
    #[serde(rename = "AVRrc")]
    avrrc: Option<XmlVal>,
}

#[derive(Deserialize)]
struct XmlSreg {
    #[serde(rename = "I")]
    i: Option<XmlVal>,
    #[serde(rename = "T")]
    t: Option<XmlVal>,
    #[serde(rename = "H")]
    h: Option<XmlVal>,
    #[serde(rename = "S")]
    s: Option<XmlVal>,
    #[serde(rename = "V")]
    v: Option<XmlVal>,
    #[serde(rename = "N")]
    n: Option<XmlVal>,
    #[serde(rename = "C")]
    c: Option<XmlVal>,
    #[serde(rename = "Z")]
    z: Option<XmlVal>,
}

fn sreg_char(val: Option<&XmlVal>) -> char {
    match val.map(|v| v.value.as_str()) {
        Some("–") => '-',
        Some(s) => s.chars().next().unwrap_or_default(),
        None => '\0',
    }
}

/// Parses AVR opcode XML (`docs_store/opcodes/avr.xml`).
pub fn populate_avr_instructions(xml_contents: &str) -> Result<Vec<Instruction>> {
    let set: XmlAvrInstructionSet = from_str(xml_contents)?;
    let arch = Arch::from_str(&set.name)?;
    assert_eq!(arch, Arch::Avr);

    let mut map = HashMap::<String, Instruction>::new();
    for raw in set.instructions {
        let mut forms = Vec::new();
        for ver in raw.versions {
            for f in ver.forms {
                let mut operands = Vec::new();
                for op in f.operands {
                    for part in op.type_.split(',').filter(|s| !s.is_empty()) {
                        let ty = OperandType::from_str(part).map_err(|_| {
                            anyhow!("Unknown value for operand type -- Variant: {}", op.type_)
                        })?;
                        operands.push(ty);
                    }
                }
                let avr_timing = f.clocks.and_then(|c| {
                    let t = AvrTiming {
                        avre: c.avre.map(|v| v.value),
                        avrxm: c.avrxm.map(|v| v.value),
                        avrxt: c.avrxt.map(|v| v.value),
                        avrrc: c.avrrc.map(|v| v.value),
                    };
                    (t.avre.is_some()
                        || t.avrxm.is_some()
                        || t.avrxt.is_some()
                        || t.avrrc.is_some())
                    .then_some(t)
                });
                let avr_status_register = f.sreg.and_then(|s| {
                    let any = s.i.is_some()
                        || s.t.is_some()
                        || s.h.is_some()
                        || s.s.is_some()
                        || s.v.is_some()
                        || s.n.is_some()
                        || s.c.is_some()
                        || s.z.is_some();
                    any.then(|| AvrStatusRegister {
                        i: sreg_char(s.i.as_ref()),
                        t: sreg_char(s.t.as_ref()),
                        h: sreg_char(s.h.as_ref()),
                        s: sreg_char(s.s.as_ref()),
                        v: sreg_char(s.v.as_ref()),
                        n: sreg_char(s.n.as_ref()),
                        c: sreg_char(s.c.as_ref()),
                        z: sreg_char(s.z.as_ref()),
                    })
                });
                forms.push(InstructionForm {
                    avr_mnemonic: f.mnemonic,
                    avr_summary: f.summary,
                    avr_version: Some(ver.value.clone()),
                    avr_timing,
                    avr_status_register,
                    operands,
                });
            }
        }
        let name = raw.name.to_ascii_lowercase();
        map.insert(
            name.clone(),
            Instruction {
                name,
                summary: raw.summary,
                forms,
                arch,
                isa: Some("AVR".to_string()),
                ..Instruction::default()
            },
        );
    }
    Ok(map.into_values().collect())
}

#[derive(Deserialize)]
struct XmlRegisterSet {
    #[serde(rename = "@name")]
    name: String,
    #[serde(rename = "$value", default)]
    items: Vec<XmlRegisterItem>,
}

#[derive(Deserialize)]
enum XmlRegisterItem {
    Register(XmlRegister),
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct XmlRegister {
    #[serde(rename = "@name")]
    name: String,
    #[serde(rename = "@description")]
    description: Option<String>,
    #[serde(rename = "@type")]
    reg_type: Option<String>,
    #[serde(rename = "@width")]
    width: Option<String>,
    #[serde(rename = "Flags")]
    flags: Option<XmlFlags>,
}

#[derive(Deserialize)]
struct XmlFlags {
    #[serde(rename = "Flag", default)]
    flag: Vec<XmlFlag>,
}

#[derive(Deserialize)]
struct XmlFlag {
    #[serde(rename = "@bit")]
    bit: u32,
    #[serde(rename = "@label", default)]
    label: String,
    #[serde(rename = "@description", default)]
    description: String,
    #[serde(rename = "@pae", default)]
    pae: String,
    #[serde(rename = "@longmode", default)]
    long_mode: String,
}

/// Parses register documentation XML (`docs_store/registers/{x86,x86_64,avr}.xml`).
pub fn populate_registers(xml_contents: &str) -> Result<Vec<Register>> {
    let set: XmlRegisterSet = from_str(xml_contents)?;
    let arch = Arch::from_str(&set.name)?;

    let mut map = HashMap::<String, Register>::new();
    for item in set.items {
        let XmlRegisterItem::Register(raw) = item else {
            continue;
        };
        let name = raw.name.to_ascii_lowercase();
        let flag_info = raw.flags.map_or_default(|fl| {
            fl.flag
                .into_iter()
                .map(|f| RegisterBitInfo {
                    bit: f.bit,
                    label: f.label,
                    description: f.description,
                    pae: f.pae,
                    long_mode: f.long_mode,
                })
                .collect()
        });
        map.insert(
            name.clone(),
            Register {
                name,
                description: raw.description,
                reg_type: raw.reg_type.and_then(|s| RegisterType::from_str(&s).ok()),
                width: raw.width.and_then(|s| RegisterWidth::from_str(&s).ok()),
                flag_info,
                arch,
                url: None,
            },
        );
    }
    Ok(map.into_values().collect())
}

#[derive(Deserialize)]
struct XmlDirectives {
    #[serde(rename = "directive", default)]
    directives: Vec<XmlToolDirective>,
}

#[derive(Deserialize)]
struct XmlToolDirective {
    #[serde(rename = "@name")]
    name: String,
    #[serde(rename = "@tool")]
    tool: String,
    #[serde(default)]
    description: String,
}

/// Parses MASM/NASM/FASM directive XML (`docs_store/directives/{masm,nasm,fasm}.xml`).
pub fn populate_masm_nasm_fasm_directives(xml_contents: &str) -> Result<Vec<Directive>> {
    let set: XmlDirectives = from_str(xml_contents)?;
    let mut map = HashMap::<String, Directive>::new();
    for raw in set.directives {
        let assembler = Assembler::from_str(&raw.tool)?;
        let name = raw.name.to_ascii_lowercase();
        map.insert(
            name.clone(),
            Directive {
                name,
                description: raw.description.trim_ascii().to_string(),
                assembler,
                ..Directive::default()
            },
        );
    }
    Ok(map.into_values().collect())
}

#[derive(Deserialize)]
struct XmlAvrAssembler {
    #[serde(rename = "@name")]
    name: String,
    #[serde(rename = "Directive", default)]
    directives: Vec<XmlAvrDirective>,
}

#[derive(Deserialize)]
struct XmlAvrDirective {
    #[serde(rename = "@name")]
    name: String,
    #[serde(rename = "@description", default)]
    description: String,
    #[serde(rename = "Signatures", default)]
    signatures: Vec<XmlSignatures>,
}

#[derive(Deserialize)]
struct XmlSignatures {
    #[serde(rename = "Signature", default)]
    signature: Vec<XmlSignature>,
}

#[derive(Deserialize)]
struct XmlSignature {
    #[serde(rename = "@sig")]
    sig: String,
}

/// Parses AVR directive XML (`docs_store/directives/avr.xml`).
pub fn populate_avr_directives(xml_contents: &str) -> Result<Vec<Directive>> {
    let set: XmlAvrAssembler = from_str(xml_contents)?;
    let assembler = Assembler::from_str(&set.name)?;

    let mut map = HashMap::<String, Directive>::new();
    for raw in set.directives {
        let name = raw.name.to_ascii_lowercase();
        let signatures = raw
            .signatures
            .into_iter()
            .flat_map(|s| s.signature.into_iter().map(|sig| sig.sig))
            .collect();
        map.insert(
            name.clone(),
            Directive {
                name,
                signatures,
                description: raw.description,
                assembler,
                ..Directive::default()
            },
        );
    }
    Ok(map.into_values().collect())
}
