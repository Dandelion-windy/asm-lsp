use std::path::PathBuf;

use anyhow::{Result, anyhow};
use clap::{Parser, Subcommand};
use serde::{Deserialize, Serialize};

use asm_lsp::{
    Arch, Assembler, BINCODE_CFG, Directive, Instruction, Register,
    parser::{
        populate_avr_directives, populate_avr_instructions, populate_gas_directives,
        populate_instructions, populate_masm_nasm_fasm_directives, populate_registers,
    },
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

#[derive(Subcommand)]
#[command(about = "Parse and serialize assembly-related documentation")]
enum Commands {
    SerializeDocs(SerializeDocs),
}

fn run(opts: &SerializeDocs) -> Result<()> {
    match opts.doc_type {
        DocType::Instruction => {
            let path = opts.input_path.canonicalize()?;
            let instrs: Vec<Instruction>;
            match (path.is_dir(), opts.arch) {
                (true, Some(Arch::ARM | Arch::ARM64)) => {
                    return Err(anyhow!(
                        "ARM/ARM64 instructions are fetched and serialized directly via `cargo xtask update-arm`"
                    ));
                }
                (true, Some(arch_in)) => {
                    return Err(anyhow!(
                        "Directory parsing for {arch_in} instructions is not supported"
                    ));
                }
                (true, None) => {
                    return Err(anyhow!(
                        "`Arch` argument must be supplied when `input_path` is a directory"
                    ));
                }
                (false, arch_in) => {
                    let conts = std::fs::read_to_string(&path)?;
                    match arch_in {
                        Some(Arch::Avr) => {
                            instrs = populate_avr_instructions(&conts)?;
                        }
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
                            instrs = populate_instructions(&conts)?;
                        }
                    }
                }
            }
            if instrs.is_empty() {
                return Err(anyhow!("Zero instructions read in"));
            }
            let serialized = bincode::encode_to_vec(&instrs, BINCODE_CFG)?;
            std::fs::write(&opts.output_path, serialized)?;
        }
        DocType::Register => {
            let path = opts.input_path.canonicalize()?;
            let conts = std::fs::read_to_string(&path)?;
            let regs: Vec<Register> = match (path.is_dir(), opts.arch) {
                (true, _) => {
                    return Err(anyhow!("Directory parsing is not supported for registers"));
                }
                (false, None) => {
                    return Err(anyhow!(
                        "`arch` argument is requred when parsing register documentation"
                    ));
                }
                (false, Some(arch_in)) => {
                    if matches!(arch_in, Arch::ARM | Arch::ARM64) {
                        return Err(anyhow!(
                            "ARM/ARM64 registers/SysRegs are fetched and serialized directly via `cargo xtask update-arm`"
                        ));
                    }
                    if arch_in == Arch::RISCV {
                        return Err(anyhow!(
                            "RISC-V registers/CSRs are fetched and serialized directly via `cargo xtask update-riscv`"
                        ));
                    }
                    populate_registers(&conts)?
                }
            };
            if regs.is_empty() {
                return Err(anyhow!("Zero registers read in"));
            }
            let serialized = bincode::encode_to_vec(&regs, BINCODE_CFG)?;
            std::fs::write(&opts.output_path, serialized)?;
        }
        DocType::Directive => {
            let path = opts.input_path.canonicalize()?;
            let conts = std::fs::read_to_string(&path)?;
            let directives: Vec<Directive> = match (path.is_dir(), opts.assembler) {
                (true, _) => {
                    return Err(anyhow!("Directory parsing is not supported for directives"));
                }
                (false, None) => {
                    return Err(anyhow!(
                        "`assembler` argument is requred when parsing directive documentation"
                    ));
                }
                (false, Some(assembler_in)) => match assembler_in {
                    Assembler::Gas => {
                        return Err(anyhow!(
                            "GAS directives are fetched from official binutils-gdb .texi manuals via `cargo xtask update-gas`"
                        ));
                    }
                    Assembler::Go => populate_gas_directives(&conts)?,
                    Assembler::Masm | Assembler::Nasm | Assembler::Fasm => {
                        populate_masm_nasm_fasm_directives(&conts)?
                    }
                    Assembler::Avr => populate_avr_directives(&conts)?,
                    Assembler::None => unreachable!(),
                },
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
