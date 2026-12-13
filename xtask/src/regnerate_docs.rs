use crate::{RegenerateDocs, UpdateArm, UpdateGas, UpdateRiscv, UpdateX86};

use std::{
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, anyhow};

const PARSE_EXE: &str = "target/release/asm_docs_parsing";

impl RegenerateDocs {
    pub fn run(&self) -> Result<()> {
        // TODO: Ideally this would just call into the logic we have set up in the
        // asm-lsp-parsing package.
        let xtask_path: PathBuf = env!("CARGO_MANIFEST_DIR").into();
        let root_path = xtask_path.parent().unwrap();
        let status = Command::new("cargo")
            .args(["build", "-p", "asm_docs_parsing", "--release"])
            .current_dir(root_path)
            .status()?;
        if !status.success() {
            return Err(anyhow!("Failed to build asm_docs_parsing in release mode"));
        }
        gen_opcodes(root_path)?;
        gen_registers(root_path)?;
        gen_directives(root_path)?;
        if self.online {
            UpdateX86 {
                git_ref: "main".to_string(),
                url: None,
            }
            .run()?;
            UpdateGas { url: None }.run()?;
            UpdateArm {
                a64_url: None,
                aarch32_url: None,
                sysreg_url: None,
            }
            .run()?;
            UpdateRiscv {
                url: None,
                asm_manual_url: None,
            }
            .run()?;
        } else {
            println!(
                "Note: x86/x86-64 (Intel SDM), GAS directives (GNU as HTML manual), ARM/ARM64, and RISC-V docs are fetched from official online sources."
            );
            println!(
                "Run `cargo xtask update-x86`, `cargo xtask update-gas`, `cargo xtask update-arm`, `cargo xtask update-riscv`, or `cargo xtask regen --online` to refresh them."
            );
        }
        Ok(())
    }
}

fn gen_opcodes(root_path: &Path) -> Result<()> {
    println!("Regenerating local opcodes...");
    println!("\tavr");
    Command::new(PARSE_EXE)
        .args([
            "docs_store/opcodes/avr.xml",
            "-o",
            "asm-lsp/serialized/opcodes/avr",
        ])
        .arg("--doc-type")
        .arg("instruction")
        .arg("--arch")
        .arg("AVR")
        .current_dir(root_path)
        .status()
        .with_context(|| anyhow!("Failed to regenerate serialized avr opcodes"))?;

    Ok(())
}

fn gen_registers(root_path: &Path) -> Result<()> {
    println!("Regenerating local registers...");
    println!("\tavr");
    Command::new(PARSE_EXE)
        .args([
            "docs_store/registers/avr.xml",
            "-o",
            "asm-lsp/serialized/registers/avr",
        ])
        .arg("--doc-type")
        .arg("register")
        .arg("--arch")
        .arg("AVR")
        .current_dir(root_path)
        .status()
        .with_context(|| anyhow!("Failed to regenerate serialized avr registers"))?;
    println!("\tx86");
    Command::new(PARSE_EXE)
        .args([
            "docs_store/registers/x86.xml",
            "-o",
            "asm-lsp/serialized/registers/x86",
        ])
        .arg("--doc-type")
        .arg("register")
        .arg("--arch")
        .arg("x86")
        .current_dir(root_path)
        .status()
        .with_context(|| anyhow!("Failed to regenerate serialized x86 registers"))?;
    println!("\tx86-64");
    Command::new(PARSE_EXE)
        .args([
            "docs_store/registers/x86_64.xml",
            "-o",
            "asm-lsp/serialized/registers/x86_64",
        ])
        .arg("--doc-type")
        .arg("register")
        .arg("--arch")
        .arg("x86-64")
        .current_dir(root_path)
        .status()
        .with_context(|| anyhow!("Failed to regenerate serialized x86-64 registers"))?;

    Ok(())
}

fn gen_directives(root_path: &Path) -> Result<()> {
    println!("Regenerating directives...");
    println!("\tavr");
    Command::new(PARSE_EXE)
        .args([
            "docs_store/directives/avr.xml",
            "-o",
            "asm-lsp/serialized/directives/avr",
        ])
        .arg("--doc-type")
        .arg("directive")
        .arg("--assembler")
        .arg("avr")
        .current_dir(root_path)
        .status()
        .with_context(|| anyhow!("Failed to regenerate serialized avr directives"))?;
    println!("\tfasm");
    Command::new(PARSE_EXE)
        .args([
            "docs_store/directives/fasm.xml",
            "-o",
            "asm-lsp/serialized/directives/fasm",
        ])
        .arg("--doc-type")
        .arg("directive")
        .arg("--assembler")
        .arg("fasm")
        .current_dir(root_path)
        .status()
        .with_context(|| anyhow!("Failed to regenerate serialized fasm directives"))?;
    println!("\tmasm");
    Command::new(PARSE_EXE)
        .args([
            "docs_store/directives/masm.xml",
            "-o",
            "asm-lsp/serialized/directives/masm",
        ])
        .arg("--doc-type")
        .arg("directive")
        .arg("--assembler")
        .arg("masm")
        .current_dir(root_path)
        .status()
        .with_context(|| anyhow!("Failed to regenerate serialized masm directives"))?;
    println!("\tnasm");
    Command::new(PARSE_EXE)
        .args([
            "docs_store/directives/nasm.xml",
            "-o",
            "asm-lsp/serialized/directives/nasm",
        ])
        .arg("--doc-type")
        .arg("directive")
        .arg("--assembler")
        .arg("nasm")
        .current_dir(root_path)
        .status()
        .with_context(|| anyhow!("Failed to regenerate serialized nasm directives"))?;

    Ok(())
}
