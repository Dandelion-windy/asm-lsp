mod regnerate_docs;
mod schema;
mod update_arm;
mod update_gas;
mod update_riscv;
mod update_x86;

use anyhow::Result;
use clap::{Args, Command, FromArgMatches as _, Subcommand};

#[derive(Subcommand)]
enum Commands {
    /// Generate a JSON schema for `.asm-lsp.toml` files
    Schema(Schema),
    /// Regenerate the serialized document stores from local `docs_store/` (use `--online` to also fetch x86, GAS, ARM & RISC-V)
    #[clap(alias = "regen")]
    RegenerateDocs(RegenerateDocs),
    /// Fetch official Arm A-Profile XML archives (AArch32 + A64 + SysReg) and serialize directly into `asm-lsp/serialized/`
    UpdateArm(UpdateArm),
    /// Fetch official RISC-V Unified DB `resolved_spec` + `riscv-asm-manual` pseudoinstructions and serialize directly into `asm-lsp/serialized/`
    UpdateRiscv(UpdateRiscv),
    /// Fetch official Intel SDM (`intel/SDM`) instruction specs and serialize directly into `asm-lsp/serialized/opcodes/{x86,x86_64}`
    UpdateX86(UpdateX86),
    /// Fetch official GNU `as` HTML manual and serialize GAS directives into `asm-lsp/serialized/directives/gas`
    UpdateGas(UpdateGas),
}

#[derive(Args)]
struct Schema;

#[derive(Args)]
struct RegenerateDocs {
    /// Also fetch & regenerate online-sourced x86/x86-64 (Intel SDM), GAS (binutils-gdb), ARM, and RISC-V databases
    #[arg(long)]
    online: bool,
}

#[derive(Args)]
struct UpdateArm {
    /// Override the official Arm A64 XML archive URL
    #[arg(long)]
    a64_url: Option<String>,
    /// Override the official Arm AArch32 XML archive URL
    #[arg(long)]
    aarch32_url: Option<String>,
    /// Override the official Arm SysReg XML archive URL
    #[arg(long)]
    sysreg_url: Option<String>,
}

#[derive(Args)]
struct UpdateRiscv {
    /// Override the `.tar.gz` URL for RISC-V Unified DB `resolved_spec`
    #[arg(long)]
    url: Option<String>,
    /// Override the raw URL for `riscv-non-isa/riscv-asm-manual` `asm-manual.adoc`
    #[arg(long)]
    asm_manual_url: Option<String>,
}

#[derive(Args)]
struct UpdateX86 {
    /// Branch name in `intel/SDM` to fetch (default: `main`)
    #[arg(long, default_value = "main")]
    git_ref: String,
    /// Override the full `.tar.gz` archive URL for `intel/SDM`
    #[arg(long)]
    url: Option<String>,
}

#[derive(Args)]
struct UpdateGas {
    /// Override the official GNU `as` single-page HTML manual URL
    #[arg(long)]
    url: Option<String>,
}

#[allow(clippy::missing_errors_doc)]
pub fn main() -> Result<()> {
    let cli = Command::new("xtask")
        .subcommand_required(true)
        .arg_required_else_help(true);

    let command = Commands::from_arg_matches(&Commands::augment_subcommands(cli).get_matches())?;

    match command {
        Commands::Schema(_) => Schema::run()?,
        Commands::RegenerateDocs(cmd) => cmd.run()?,
        Commands::UpdateArm(cmd) => cmd.run()?,
        Commands::UpdateRiscv(cmd) => cmd.run()?,
        Commands::UpdateX86(cmd) => cmd.run()?,
        Commands::UpdateGas(cmd) => cmd.run()?,
    }

    Ok(())
}
