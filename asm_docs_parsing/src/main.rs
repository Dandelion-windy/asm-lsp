mod parser;

use std::path::PathBuf;

use anyhow::{Result, anyhow};
use clap::Parser;
use serde::{Deserialize, Serialize};

use asm_lsp::{Arch, Assembler, BINCODE_CFG, Directive, Instruction, Register};
use parser::{
    populate_avr_directives, populate_avr_instructions, populate_masm_nasm_fasm_directives,
    populate_registers,
};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, clap::ValueEnum)]
enum DocType {
    Instruction,
    Register,
    Directive,
}

#[derive(Parser, Debug)]
struct SerializeDocs {
    #[clap(
        required = true,
        help = "Path to the xml docs file or directory of docs files"
    )]
    input_path: PathBuf,
    #[arg(long, short, help = "Path to store the output file")]
    output_path: PathBuf,
    #[arg(
        long,
        short,
        required = true,
        help = "Serialize input as set of `instruction`, `register`, or `directive` items"
    )]
    doc_type: DocType,
    #[arg(
        long,
        help = "Architecture. Must be specified if `input_path` is a directory of opcode information, or register documentation. Ignored otherwise"
    )]
    arch: Option<Arch>,
    #[arg(
        long,
        help = "Assembler. Must be specified if parsing directive documentation, ignored otherwise"
    )]
    assembler: Option<Assembler>,
}

fn run(opts: &SerializeDocs) -> Result<()> {
    let path = opts.input_path.canonicalize()?;
    if path.is_dir() {
        return Err(anyhow!("Directory parsing is not supported"));
    }
    let conts = std::fs::read_to_string(&path)?;

    match opts.doc_type {
        DocType::Instruction => {
            let instrs: Vec<Instruction> = match opts.arch {
                Some(Arch::Avr) => populate_avr_instructions(&conts)?,
                Some(Arch::ARM | Arch::ARM64) => {
                    return Err(anyhow!(
                        "ARM/ARM64 instructions are fetched and serialized directly via `cargo xtask update-arm`"
                    ));
                }
                Some(Arch::RISCV) => {
                    return Err(anyhow!(
                        "RISC-V instructions are fetched and serialized directly via `cargo xtask update-riscv`"
                    ));
                }
                Some(Arch::X86 | Arch::X86_64 | Arch::X86_AND_X86_64) => {
                    return Err(anyhow!(
                        "x86/x86-64 instructions are fetched from official Intel SDM via `cargo xtask update-x86`"
                    ));
                }
                _ => {
                    return Err(anyhow!(
                        "`arch` argument is required when parsing instruction documentation"
                    ));
                }
            };
            if instrs.is_empty() {
                return Err(anyhow!("Zero instructions read in"));
            }
            let serialized = bincode::encode_to_vec(&instrs, BINCODE_CFG)?;
            std::fs::write(&opts.output_path, serialized)?;
        }
        DocType::Register => {
            let regs: Vec<Register> = match opts.arch {
                None => {
                    return Err(anyhow!(
                        "`arch` argument is required when parsing register documentation"
                    ));
                }
                Some(Arch::ARM | Arch::ARM64) => {
                    return Err(anyhow!(
                        "ARM/ARM64 registers/SysRegs are fetched and serialized directly via `cargo xtask update-arm`"
                    ));
                }
                Some(Arch::RISCV) => {
                    return Err(anyhow!(
                        "RISC-V registers/CSRs are fetched and serialized directly via `cargo xtask update-riscv`"
                    ));
                }
                Some(_) => populate_registers(&conts)?,
            };
            if regs.is_empty() {
                return Err(anyhow!("Zero registers read in"));
            }
            let serialized = bincode::encode_to_vec(&regs, BINCODE_CFG)?;
            std::fs::write(&opts.output_path, serialized)?;
        }
        DocType::Directive => {
            let directives: Vec<Directive> = match opts.assembler {
                None => {
                    return Err(anyhow!(
                        "`assembler` argument is required when parsing directive documentation"
                    ));
                }
                Some(Assembler::Gas) => {
                    return Err(anyhow!(
                        "GAS directives are fetched from official binutils-gdb manuals via `cargo xtask update-gas`"
                    ));
                }
                Some(Assembler::Masm | Assembler::Nasm | Assembler::Fasm) => {
                    populate_masm_nasm_fasm_directives(&conts)?
                }
                Some(Assembler::Avr) => populate_avr_directives(&conts)?,
                Some(Assembler::Go) => {
                    return Err(anyhow!(
                        "XML directive parsing is not supported for this assembler"
                    ));
                }
            };
            if directives.is_empty() {
                return Err(anyhow!("Zero directives read in"));
            }
            let serialized = bincode::encode_to_vec(&directives, BINCODE_CFG)?;
            std::fs::write(&opts.output_path, serialized)?;
        }
    }
    Ok(())
}

fn main() {
    let opts = SerializeDocs::parse();
    if let Err(e) = run(&opts) {
        eprintln!("Error: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn assert_multiset_eq<T: Eq + std::hash::Hash + std::fmt::Debug>(
        ser_vec: Vec<T>,
        raw_vec: Vec<T>,
    ) {
        let mut counts: HashMap<T, usize> = HashMap::new();
        for item in ser_vec {
            *counts.entry(item).or_insert(0) += 1;
        }
        for item in raw_vec {
            let entry = counts
                .get_mut(&item)
                .unwrap_or_else(|| panic!("Serialized file missing entry {item:?}"));
            assert!(*entry != 0, "Extra entry in XML for {item:?}");
            *entry -= 1;
        }
        for (item, count) in counts {
            assert_eq!(count, 0, "Stale entry in serialized file: {item:?}");
        }
    }

    #[test]
    fn serialized_x86_registers_are_up_to_date() {
        let ser = include_bytes!("../../asm-lsp/serialized/registers/x86");
        let ser_vec = bincode::borrow_decode_from_slice::<Vec<Register>, _>(ser, BINCODE_CFG)
            .unwrap()
            .0;
        let mut raw_vec =
            populate_registers(include_str!("../../docs_store/registers/x86.xml")).unwrap();
        if cfg!(target_os = "windows") {
            for r in &mut raw_vec {
                r.description = r.description.as_ref().map(|d| d.replace('\r', ""));
            }
        }
        assert_multiset_eq(ser_vec, raw_vec);
    }

    #[test]
    fn serialized_x86_64_registers_are_up_to_date() {
        let ser = include_bytes!("../../asm-lsp/serialized/registers/x86_64");
        let ser_vec = bincode::borrow_decode_from_slice::<Vec<Register>, _>(ser, BINCODE_CFG)
            .unwrap()
            .0;
        let mut raw_vec =
            populate_registers(include_str!("../../docs_store/registers/x86_64.xml")).unwrap();
        if cfg!(target_os = "windows") {
            for r in &mut raw_vec {
                r.description = r.description.as_ref().map(|d| d.replace('\r', ""));
            }
        }
        assert_multiset_eq(ser_vec, raw_vec);
    }

    #[test]
    fn serialized_avr_registers_are_up_to_date() {
        let ser = include_bytes!("../../asm-lsp/serialized/registers/avr");
        let ser_vec = bincode::borrow_decode_from_slice::<Vec<Register>, _>(ser, BINCODE_CFG)
            .unwrap()
            .0;
        let mut raw_vec =
            populate_registers(include_str!("../../docs_store/registers/avr.xml")).unwrap();
        if cfg!(target_os = "windows") {
            for r in &mut raw_vec {
                r.description = r.description.as_ref().map(|d| d.replace('\r', ""));
            }
        }
        assert_multiset_eq(ser_vec, raw_vec);
    }

    #[test]
    fn serialized_avr_instructions_are_up_to_date() {
        let ser = include_bytes!("../../asm-lsp/serialized/opcodes/avr");
        let mut ser_vec =
            bincode::borrow_decode_from_slice::<Vec<Instruction>, _>(ser, BINCODE_CFG)
                .unwrap()
                .0;
        let mut raw_vec =
            populate_avr_instructions(include_str!("../../docs_store/opcodes/avr.xml")).unwrap();
        if cfg!(target_os = "windows") {
            for instr in &mut raw_vec {
                instr.summary = instr.summary.replace('\r', "");
                for form in &mut instr.forms {
                    form.avr_summary = form.avr_summary.as_ref().map(|d| d.replace('\r', ""));
                }
            }
        }
        for instr in &mut ser_vec {
            instr.url = None;
        }
        for instr in &mut raw_vec {
            instr.url = None;
        }
        assert_multiset_eq(ser_vec, raw_vec);
    }

    #[test]
    fn serialized_directives_are_up_to_date() {
        type DirectiveParser = fn(&str) -> Result<Vec<Directive>>;
        let cases: [(&[u8], &str, DirectiveParser); 4] = [
            (
                include_bytes!("../../asm-lsp/serialized/directives/masm"),
                include_str!("../../docs_store/directives/masm.xml"),
                populate_masm_nasm_fasm_directives,
            ),
            (
                include_bytes!("../../asm-lsp/serialized/directives/nasm"),
                include_str!("../../docs_store/directives/nasm.xml"),
                populate_masm_nasm_fasm_directives,
            ),
            (
                include_bytes!("../../asm-lsp/serialized/directives/avr"),
                include_str!("../../docs_store/directives/avr.xml"),
                populate_avr_directives,
            ),
            (
                include_bytes!("../../asm-lsp/serialized/directives/fasm"),
                include_str!("../../docs_store/directives/fasm.xml"),
                populate_masm_nasm_fasm_directives,
            ),
        ];
        for (ser, xml, parse_fn) in cases {
            let ser_vec = bincode::borrow_decode_from_slice::<Vec<Directive>, _>(ser, BINCODE_CFG)
                .unwrap()
                .0;
            let mut raw_vec = parse_fn(xml).unwrap();
            if cfg!(target_os = "windows") {
                for d in &mut raw_vec {
                    d.description = d.description.replace('\r', "");
                }
            }
            assert_multiset_eq(ser_vec, raw_vec);
        }
    }
}
