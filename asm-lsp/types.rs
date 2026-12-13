use std::{
    collections::{HashMap, HashSet},
    fmt::Display,
    hash::Hash,
    path::{Path, PathBuf},
    sync::Arc,
};

use bincode::{BorrowDecode, Encode};
use log::{info, warn};
use lsp_textdocument::TextDocuments;
use lsp_types::{CompletionItem, Uri};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use strum::{AsRefStr, Display, EnumString};

use crate::{DocumentAnalysis, FileStamp, HeaderCache, IndexedCompileDb, ToolchainInfo, ToolchainKey};

pub const BINCODE_CFG: bincode::config::Configuration = bincode::config::standard().with_no_limit();

// Instruction
#[derive(
    Default, Debug, Clone, Eq, PartialEq, Hash, Serialize, Deserialize, Encode, BorrowDecode,
)]
pub struct Instruction {
    pub name: String,
    pub summary: String,
    pub forms: Vec<InstructionForm>,
    pub asm_templates: Vec<String>,
    pub aliases: Vec<InstructionAlias>,
    pub url: Option<String>,
    pub arch: Arch,
    pub isa: Option<String>,
    pub sort_tier: u8,
}

impl Completable for Instruction {
    fn sort_text(&self, label: &str) -> String {
        crate::lsp::completion::instruction_sort_text(self, label)
    }

    fn label_description(&self) -> Option<String> {
        crate::lsp::completion::instruction_label_description(self)
    }

    fn short_detail(&self) -> Option<String> {
        crate::lsp::completion::instruction_short_detail(self)
    }
}

impl std::fmt::Display for Instruction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} [{}]\n{}\n",
            self.name,
            self.arch.as_ref(),
            self.summary
        )?;
        if !self.forms.is_empty() {
            write!(f, "\n## Forms\n")?;
            for form in &self.forms {
                write!(f, "\n{form}")?;
            }
        }
        if !self.asm_templates.is_empty() {
            write!(f, "\n## Templates\n")?;
            for tpl in &self.asm_templates {
                write!(f, "\n + `{tpl}`")?;
            }
        }
        if !self.aliases.is_empty() {
            write!(f, "\n## Aliases\n")?;
            for alias in &self.aliases {
                write!(f, "\n{alias}\n")?;
            }
        }
        if let Some(url) = &self.url {
            write!(f, "\n\nMore info: {url}")?;
        }
        Ok(())
    }
}

// AVR InstructionForm
#[derive(
    Default, Eq, PartialEq, Hash, Debug, Clone, Serialize, Deserialize, Encode, BorrowDecode,
)]
pub struct InstructionForm {
    pub avr_mnemonic: Option<String>,
    pub avr_summary: Option<String>,
    pub avr_version: Option<String>,
    pub avr_timing: Option<AvrTiming>,
    pub avr_status_register: Option<AvrStatusRegister>,
    pub operands: Vec<OperandType>,
}

impl std::fmt::Display for InstructionForm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(val) = &self.avr_mnemonic {
            write!(f, "- *AVR*: {val}")?;
            if let Some(version) = &self.avr_version {
                write!(f, " ({version})")?;
            }
            write!(f, "\n\n")?;
        }
        for (idx, op) in self.operands.iter().enumerate() {
            if idx > 0 {
                writeln!(f)?;
            }
            write!(f, "  + [{}]", op.as_ref())?;
        }
        if let Some(summary) = &self.avr_summary {
            write!(f, "\n\n{summary}")?;
        }
        if let Some(sreg) = &self.avr_status_register {
            write!(f, "\n\n{sreg}")?;
        }
        if let Some(timing) = &self.avr_timing {
            writeln!(f, "\n\n{timing}")?;
        }
        Ok(())
    }
}

// InstructionAlias
#[derive(
    Default, Eq, PartialEq, Hash, Debug, Clone, Serialize, Deserialize, Encode, BorrowDecode,
)]
pub struct InstructionAlias {
    pub title: String,
    pub summary: String,
    pub asm_templates: Vec<String>,
}

impl std::fmt::Display for InstructionAlias {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.title)?;
        if !self.summary.is_empty() {
            write!(f, "\n {}", self.summary)?;
        }
        for template in &self.asm_templates {
            write!(f, "\n + `{template}`")?;
        }
        Ok(())
    }
}

#[derive(
    Default, Debug, PartialEq, Eq, Hash, Clone, Serialize, Deserialize, Encode, BorrowDecode,
)]
pub struct AvrTiming {
    pub avre: Option<String>,
    pub avrxm: Option<String>,
    pub avrxt: Option<String>,
    pub avrrc: Option<String>,
}

impl Display for AvrTiming {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Timing: ")?;
        let mut has_prev = false;
        for (label, cycles) in [
            ("AVRE", &self.avre),
            ("AVRXM", &self.avrxm),
            ("AVRXT", &self.avrxt),
            ("AVRRC", &self.avrrc),
        ] {
            if let Some(cycles) = cycles {
                if has_prev {
                    write!(f, " | ")?;
                }
                write!(f, "{label}: {cycles}")?;
                has_prev = true;
            }
        }
        Ok(())
    }
}

#[derive(
    Default, Debug, PartialEq, Eq, Hash, Clone, Serialize, Deserialize, Encode, BorrowDecode,
)]
pub struct AvrStatusRegister {
    pub i: char,
    pub t: char,
    pub h: char,
    pub s: char,
    pub v: char,
    pub n: char,
    pub c: char,
    pub z: char,
}

impl std::fmt::Display for AvrStatusRegister {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(f, "I T H S V N Z C")?;
        writeln!(
            f,
            "{} {} {} {} {} {} {} {}",
            self.i, self.t, self.h, self.s, self.v, self.n, self.c, self.z
        )
    }
}

// Directive
#[derive(
    Default, Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Encode, BorrowDecode,
)]
pub struct Directive {
    pub name: String,
    pub signatures: Vec<String>,
    pub description: String,
    pub deprecated: bool,
    pub url: Option<String>,
    pub assembler: Assembler,
    pub sort_tier: u8,
}

impl Completable for Directive {
    fn sort_text(&self, label: &str) -> String {
        crate::lsp::completion::directive_sort_text(self, label)
    }

    fn label_description(&self) -> Option<String> {
        crate::lsp::completion::directive_label_description(self)
    }

    fn short_detail(&self) -> Option<String> {
        crate::lsp::completion::directive_short_detail(self)
    }
}

impl std::fmt::Display for Directive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} [{}]", self.name, self.assembler)?;
        if self.deprecated {
            write!(f, "\n**DEPRECATED**")?;
        }
        let desc = self.description.trim_end();
        if !desc.is_empty() {
            write!(f, "\n{desc}")?;
        }
        if !self.signatures.is_empty() {
            writeln!(f)?;
            for sig in &self.signatures {
                write!(f, "\n- {sig}")?;
            }
        }
        if let Some(url) = &self.url {
            write!(f, "\n\nMore info: {url}")?;
        }
        Ok(())
    }
}

// Register
#[derive(
    Default, Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Encode, BorrowDecode,
)]
pub struct Register {
    pub name: String,
    pub description: Option<String>,
    pub reg_type: Option<RegisterType>,
    pub width: Option<RegisterWidth>,
    pub flag_info: Vec<RegisterBitInfo>,
    pub arch: Arch,
    pub url: Option<String>,
}

impl Completable for Register {
    fn sort_text(&self, label: &str) -> String {
        crate::lsp::completion::register_sort_text(self, label)
    }

    fn label_description(&self) -> Option<String> {
        crate::lsp::completion::register_label_description(self)
    }

    fn short_detail(&self) -> Option<String> {
        crate::lsp::completion::register_short_detail(self)
    }
}

impl std::fmt::Display for Register {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} [{}]", self.name.to_uppercase(), self.arch.as_ref())?;
        if let Some(desc) = &self.description {
            write!(f, "\n{desc}")?;
        }
        let mut need_blank = true;
        let mut sep = |f: &mut std::fmt::Formatter<'_>| -> std::fmt::Result {
            if need_blank {
                need_blank = false;
                write!(f, "\n\n")
            } else {
                writeln!(f)
            }
        };
        if let Some(reg_type) = &self.reg_type {
            sep(f)?;
            write!(f, "Type: {reg_type}")?;
        }
        if let Some(width) = self.width {
            sep(f)?;
            write!(f, "Width: {width}")?;
        }
        if !self.flag_info.is_empty() {
            write!(f, "\n\n## Flags:")?;
            for flag in &self.flag_info {
                write!(f, "\n{flag}")?;
            }
        }
        if let Some(url) = &self.url {
            write!(f, "\n\nMore info: {url}")?;
        }
        Ok(())
    }
}

// helper structs, types and functions
#[derive(Debug, Clone, Default)]
pub struct NameToInfoMaps {
    pub instructions: NameToInstructionMap,
    pub registers: NameToRegisterMap,
    pub directives: NameToDirectiveMap,
}

pub type NameToInstructionMap = HashMap<(Arch, String), Instruction>;

pub type NameToRegisterMap = HashMap<(Arch, String), Register>;

pub type NameToDirectiveMap = HashMap<(Assembler, String), Directive>;

fn load_bincode_table<K, V>(
    key: K,
    bytes: &[u8],
    kind: &str,
    name_of: fn(&V) -> &str,
    map: &mut HashMap<(K, String), V>,
) where
    K: Copy + Eq + Hash + Display,
    V: for<'de> bincode::BorrowDecode<'de, ()>,
{
    let start = std::time::Instant::now();
    let items = bincode::borrow_decode_from_slice::<Vec<V>, _>(bytes, BINCODE_CFG)
        .unwrap_or_else(|e| {
            panic!(
                "Error deserializing {key} {kind} -- {e}\nRegenerate serialized data with `cargo xtask regen`"
            )
        })
        .0;
    info!("{key} {kind} loaded in {}ms", start.elapsed().as_millis());
    for item in items {
        map.insert((key, name_of(&item).to_owned()), item);
    }
}

pub trait Completable: Display {
    fn sort_text(&self, label: &str) -> String {
        label.to_ascii_lowercase()
    }

    fn label_description(&self) -> Option<String> {
        None
    }

    fn short_detail(&self) -> Option<String> {
        None
    }
}

#[allow(non_camel_case_types)]
#[derive(
    Debug,
    Display,
    Hash,
    PartialEq,
    Eq,
    Clone,
    Copy,
    EnumString,
    AsRefStr,
    Serialize,
    Deserialize,
    Encode,
    BorrowDecode,
    JsonSchema,
)]
pub enum Arch {
    #[strum(serialize = "x86")]
    #[serde(rename = "x86")]
    X86,
    #[strum(serialize = "x86-64")]
    #[serde(rename = "x86-64")]
    X86_64,
    /// enables both `Arch::X86` and `Arch::X86_64`
    #[strum(serialize = "x86/x86-64")]
    #[serde(rename = "x86/x86-64")]
    X86_AND_X86_64,
    #[strum(serialize = "arm")]
    #[serde(rename = "arm")]
    ARM,
    #[strum(serialize = "arm64")]
    #[serde(rename = "arm64")]
    ARM64,
    #[strum(serialize = "riscv")]
    #[serde(rename = "riscv")]
    RISCV,
    #[strum(serialize = "AVR")]
    #[serde(rename = "AVR")]
    Avr,
}

impl Arch {
    pub const ALL: [Self; 7] = [
        Self::X86,
        Self::X86_64,
        Self::X86_AND_X86_64,
        Self::ARM,
        Self::ARM64,
        Self::RISCV,
        Self::Avr,
    ];

    /// Expands composite architectures (e.g. `X86_AND_X86_64`) into their concrete ISA variants.
    #[must_use]
    pub const fn concrete(self) -> &'static [Self] {
        match self {
            Self::X86 => &[Self::X86],
            Self::X86_64 => &[Self::X86_64],
            Self::X86_AND_X86_64 => &[Self::X86, Self::X86_64],
            Self::ARM => &[Self::ARM],
            Self::ARM64 => &[Self::ARM64],
            Self::RISCV => &[Self::RISCV],
            Self::Avr => &[Self::Avr],
        }
    }

    /// Setup registers for a particular architecture
    ///
    /// # Panics
    ///
    /// Panics if unable to deserialize `Register`
    pub fn setup_registers(self, names_to_registers: &mut HashMap<(Self, String), Register>) {
        for &arch in self.concrete() {
            let bytes: &[u8] = match arch {
                Self::ARM => include_bytes!("serialized/registers/arm"),
                Self::ARM64 => include_bytes!("serialized/registers/arm64"),
                Self::Avr => include_bytes!("serialized/registers/avr"),
                Self::RISCV => include_bytes!("serialized/registers/riscv"),
                Self::X86 => include_bytes!("serialized/registers/x86"),
                Self::X86_64 => include_bytes!("serialized/registers/x86_64"),
                Self::X86_AND_X86_64 => unreachable!(),
            };
            load_bincode_table(arch, bytes, "register set", |r| &r.name, names_to_registers);
        }
    }

    /// Setup instructions for a particular architecture
    ///
    /// # Panics
    ///
    /// Panics if unable to deserialize `Instruction`s
    pub fn setup_instructions(
        self,
        names_to_instructions: &mut HashMap<(Self, String), Instruction>,
    ) {
        for &arch in self.concrete() {
            let bytes: &[u8] = match arch {
                Self::ARM => include_bytes!("serialized/opcodes/arm"),
                Self::ARM64 => include_bytes!("serialized/opcodes/arm64"),
                Self::Avr => include_bytes!("serialized/opcodes/avr"),
                Self::RISCV => include_bytes!("serialized/opcodes/riscv"),
                Self::X86 => include_bytes!("serialized/opcodes/x86"),
                Self::X86_64 => include_bytes!("serialized/opcodes/x86_64"),
                Self::X86_AND_X86_64 => unreachable!(),
            };
            load_bincode_table(
                arch,
                bytes,
                "instruction set",
                |i| &i.name,
                names_to_instructions,
            );
        }
    }
}

impl Default for Arch {
    fn default() -> Self {
        if cfg!(target_arch = "x86") {
            Self::X86
        } else if cfg!(target_arch = "arm") {
            Self::ARM
        } else if cfg!(target_arch = "aarch64") {
            Self::ARM64
        } else if cfg!(any(target_arch = "riscv32", target_arch = "riscv64")) {
            Self::RISCV
        } else {
            Self::X86_64
        }
    }
}

#[derive(
    Debug,
    Display,
    Default,
    Hash,
    PartialEq,
    Eq,
    Clone,
    Copy,
    EnumString,
    AsRefStr,
    Serialize,
    Deserialize,
    Encode,
    BorrowDecode,
    JsonSchema,
)]
pub enum Assembler {
    #[strum(serialize = "avr")]
    #[serde(rename = "avr")]
    Avr,
    #[strum(serialize = "fasm")]
    #[serde(rename = "fasm")]
    Fasm,
    #[default]
    #[strum(serialize = "gas")]
    #[serde(rename = "gas")]
    Gas,
    #[strum(serialize = "go")]
    #[serde(rename = "go")]
    Go,
    #[strum(serialize = "masm")]
    #[serde(rename = "masm")]
    Masm,
    #[strum(serialize = "nasm")]
    #[serde(rename = "nasm")]
    Nasm,
}

impl Assembler {
    pub const ALL: [Self; 6] = [
        Self::Gas,
        Self::Go,
        Self::Masm,
        Self::Nasm,
        Self::Avr,
        Self::Fasm,
    ];

    /// Setup directives for an assembler
    ///
    /// # Panics
    ///
    /// Panics if unable to deserialize `Directive`s
    pub fn setup_directives(self, names_to_directives: &mut HashMap<(Self, String), Directive>) {
        let bytes: &[u8] = match self {
            Self::Avr => include_bytes!("serialized/directives/avr"),
            Self::Fasm => include_bytes!("serialized/directives/fasm"),
            Self::Gas => include_bytes!("serialized/directives/gas"),
            Self::Masm => include_bytes!("serialized/directives/masm"),
            Self::Nasm => include_bytes!("serialized/directives/nasm"),
            Self::Go => {
                warn!("There is currently no Go-specific assembler documentation");
                return;
            }
        };
        load_bincode_table(
            self,
            bytes,
            "directive set",
            |d| &d.name,
            names_to_directives,
        );
    }
}

#[derive(
    Debug,
    Hash,
    PartialEq,
    Eq,
    Clone,
    Copy,
    EnumString,
    AsRefStr,
    Display,
    Serialize,
    Deserialize,
    Encode,
    BorrowDecode,
)]
pub enum RegisterType {
    #[strum(serialize = "General Purpose Register")]
    GeneralPurpose,
    #[strum(serialize = "Special Purpose Register")]
    SpecialPurpose,
    #[strum(serialize = "Pointer Register")]
    Pointer,
    #[strum(serialize = "Segment Register")]
    Segment,
    #[strum(serialize = "Flag Register")]
    Flag,
    #[strum(serialize = "Control Register")]
    Control,
    #[strum(serialize = "Extended Control Register")]
    ExtendedControl,
    #[strum(serialize = "Machine State Register")]
    MSR,
    #[strum(serialize = "Debug Register")]
    Debug,
    #[strum(serialize = "Test Register")]
    Test,
    #[strum(serialize = "Protected Mode Register")]
    ProtectedMode,
    #[strum(serialize = "Floating Point Register")]
    FloatingPoint,
}

#[derive(
    Debug,
    Hash,
    PartialEq,
    Eq,
    Clone,
    Copy,
    EnumString,
    AsRefStr,
    Display,
    Serialize,
    Deserialize,
    Encode,
    BorrowDecode,
)]
pub enum RegisterWidth {
    #[strum(serialize = "512 bits")]
    Bits512,
    #[strum(serialize = "256 bits")]
    Bits256,
    #[strum(serialize = "128 bits")]
    Bits128,
    #[strum(serialize = "32(64) bits")]
    Bits32Or64,
    #[strum(serialize = "64 bits")]
    Bits64,
    #[strum(serialize = "48 bits")]
    Bits48,
    #[strum(serialize = "32 bits")]
    Bits32,
    #[strum(serialize = "16 bits")]
    Bits16,
    #[strum(serialize = "8 bits")]
    Bits8,
    #[strum(serialize = "8 high bits of lower 16 bits")]
    Upper8Lower16,
    #[strum(serialize = "8 lower bits")]
    Lower8Lower16,
}

#[derive(
    Debug, Clone, PartialEq, Eq, Hash, Serialize, Default, Deserialize, Encode, BorrowDecode,
)]
pub struct RegisterBitInfo {
    pub bit: u32,
    pub label: String,
    pub description: String,
    pub pae: String,
    pub long_mode: String,
}

impl std::fmt::Display for RegisterBitInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.label.is_empty() {
            write!(f, "{:2}: {}", self.bit, self.description)?;
        } else {
            write!(f, "{:2}: {} - {}", self.bit, self.label, self.description)?;
        }
        if !self.pae.is_empty() {
            write!(f, ", PAE: {}", self.pae)?;
        }
        if !self.long_mode.is_empty() {
            write!(f, " , Long Mode: {}", self.long_mode)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigSource {
    ProjectConfig,
    DefaultConfig,
    LanguageMode,
    CompileCommands,
    Fallback,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedConfig {
    pub config: Config,
    pub source: ConfigSource,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RootConfig {
    pub default_config: Option<Config>,
    #[serde(rename = "project")]
    pub projects: Option<Vec<ProjectConfig>>,
    #[serde(skip)]
    #[schemars(skip)]
    pub has_explicit_default_config: bool,
}

impl Default for RootConfig {
    fn default() -> Self {
        Self {
            default_config: Some(Config::default()),
            projects: None,
            has_explicit_default_config: false,
        }
    }
}

impl RootConfig {
    /// Returns the `Project` associated with `request_path`
    #[must_use]
    pub fn get_project<'a>(&'a self, request_path: &Path) -> Option<&'a ProjectConfig> {
        self.projects.as_ref()?.iter().find(|project| {
            (project.path.is_dir() && request_path.starts_with(&project.path))
                || (project.path.is_file() && request_path == project.path)
        })
    }

    fn all_configs(&self) -> impl Iterator<Item = &Config> {
        self.default_config.iter().chain(
            self.projects
                .iter()
                .flat_map(|ps| ps.iter().map(|p| &p.config)),
        )
    }

    #[must_use]
    pub fn effective_arches(&self) -> HashSet<Arch> {
        self.all_configs()
            .flat_map(|c| c.instruction_set.concrete().iter().copied())
            .collect()
    }

    #[must_use]
    pub fn effective_assemblers(&self) -> HashSet<Assembler> {
        self.all_configs().map(|c| c.assembler).collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectConfig {
    // Path to a directory or source file on which this config applies
    // Can be relative to the server's root directory, or absolute
    pub path: PathBuf,
    /// Config for this project. If `path` is a directory, applies to all files
    /// and subdirectories. If `path` is a file, just applies to that file
    #[serde(flatten)]
    pub config: Config,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Config {
    pub version: Option<String>,
    pub assembler: Assembler,
    pub instruction_set: Arch,
    pub opts: Option<ConfigOptions>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            version: None,
            assembler: Assembler::default(),
            instruction_set: Arch::default(),
            opts: Some(ConfigOptions::default()),
        }
    }
}

impl Config {
    #[must_use]
    pub fn get_compiler(&self) -> Option<&str> {
        self.opts.as_ref()?.compiler.as_deref()
    }

    #[must_use]
    pub fn get_compile_flags_txt(&self) -> Option<&[String]> {
        self.opts.as_ref()?.compile_flags_txt.as_deref()
    }

    #[must_use]
    pub fn is_isa_enabled(&self, isa: Arch) -> bool {
        isa == self.instruction_set || self.instruction_set.concrete().contains(&isa)
    }

    #[must_use]
    pub fn is_assembler_enabled(&self, assembler: Assembler) -> bool {
        self.assembler == assembler
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConfigOptions {
    // Specify compiler to generate diagnostics via `compile_flags.txt`
    pub compiler: Option<String>,
    // List of compile flags to override compilation behavior for this config.
    // Do not include the input source file as an argument
    // *Not* a path to `compile_flags.txt`
    pub compile_flags_txt: Option<Vec<String>>,
    // Turn diagnostics feature on/off
    pub diagnostics: Option<bool>,
    // Turn default diagnostics (no compilation db detected) on/off
    pub default_diagnostics: Option<bool>,
}

impl Default for ConfigOptions {
    fn default() -> Self {
        Self {
            compiler: None,
            compile_flags_txt: None,
            diagnostics: Some(true),
            default_diagnostics: Some(true),
        }
    }
}

/// AVR instruction operand types.
#[allow(non_camel_case_types)]
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    EnumString,
    AsRefStr,
    Serialize,
    Deserialize,
    Encode,
    BorrowDecode,
)]
pub enum OperandType {
    Rd,
    Rr,
    X,
    Y,
    Z,
    #[strum(serialize = "-X")]
    NegX,
    #[strum(serialize = "-Y")]
    NegY,
    #[strum(serialize = "-Z")]
    NegZ,
    #[strum(serialize = "X+")]
    XPlus,
    #[strum(serialize = "Y+")]
    YPlus,
    #[strum(serialize = "Z+")]
    ZPlus,
    #[strum(serialize = "Y+q")]
    YPlusQ,
    #[strum(serialize = "Z+q")]
    ZPlusQ,
    A,
    K,
    k,
    s,
    b,
}

// lsp types

/// Stores open document buffers and their cached [`DocumentAnalysis`] snapshots.
#[derive(Default)]
pub struct DocumentStore {
    pub text_store: TextDocuments,
    pub analysis_cache: HashMap<Uri, Arc<DocumentAnalysis>>,
}

impl DocumentStore {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

#[derive(Debug, Clone, Default)]
pub struct CompletionItems {
    pub instructions: Vec<(Arch, CompletionItem)>,
    pub registers: Vec<(Arch, CompletionItem)>,
    pub directives: Vec<(Assembler, CompletionItem)>,
}

/// Server-wide documentation tables and caches shared across requests.
#[derive(Default, Debug)]
pub struct ServerStore {
    /// Links names of instructions, registers, and directives to their documentation
    pub names_to_info: NameToInfoMaps,
    /// Pre-sorted completion items for instructions, registers, and directives
    pub completion_items: CompletionItems,
    /// Pre-indexed workspace compilation database (`compile_commands.json` / `compile_flags.txt`)
    pub compile_db: Arc<IndexedCompileDb>,
    /// Whether the client advertises LSP pull diagnostics (`textDocument.diagnostic`)
    pub client_supports_pull_diagnostics: bool,
    /// Whether the client advertises snippet completion items (`snippetSupport`)
    pub client_supports_snippets: bool,
    /// Cached compilation databases discovered in ancestor directories of opened files
    pub compile_db_cache: HashMap<PathBuf, (FileStamp, Arc<IndexedCompileDb>)>,
    /// Cached toolchain built-in macros & system include directories per unique compiler+flags key
    pub toolchain_cache: HashMap<ToolchainKey, Arc<ToolchainInfo>>,
    /// Cached lexed `#include` header files validated by `(mtime, byte_len)`
    pub header_cache: HeaderCache,
}
