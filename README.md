# Language Server for NASM/GAS/GO Assembly

[![crates.io](https://img.shields.io/crates/v/asm-lsp.svg)](https://crates.io/crates/asm-lsp)
[![Tests](https://github.com/bergercookie/asm-lsp/actions/workflows/lint_and_test.yml/badge.svg)](https://github.com/bergercookie/asm-lsp/actions/workflows/lint_and_test.yml)

> **Repository History & Fork Notice**
>
> This repository is derived from [bergercookie/asm-lsp](https://github.com/bergercookie/asm-lsp) (licensed under BSD-2-Clause; see [LICENSE](LICENSE)).
> To keep the Git repository lightweight and remove bulky raw documentation files that were previously committed in Git history (such as raw ARM XML dumps, `k1om.xml`, and legacy RISC-V `.rst.txt` files), this repository was **re-initialized from a clean snapshot without prior commit history**.
>
> **Notable changes compared to upstream:**
> - **Modular LSP layout**: Split the monolithic `lsp.rs` into focused submodules under `asm-lsp/lsp/` (`config`, `compile_db`, `diagnostics`, `hover`, `completion`, `navigation`).
> - **Automatic architecture detection & VS Code UX**: 3-tier priority resolution (`.asm-lsp.toml` → VS Code language mode → `compile_commands.json` / `compile_flags.txt`), status-bar architecture switcher, and TextMate syntax highlighting for RISC-V, ARM/ARM64, and x86/x86-64.
> - **ISA-grouped completions & robust directive completion**: Orders instruction completions by ISA/extension tier (core/base instructions first, followed by FP/SIMD/vector/specialized extensions) with `labelDetails` ISA badges, and reliably completes GAS/assembler directives (including `.incbin`, `.2byte`, `.p2align`, `.option`, etc.) without duplicating prefixes.
> - **Real-time diagnostics**: Compiles live in-memory buffers on edit (no save required) and cleanly handles pull diagnostics.
> - **Pure-Rust online official documentation updaters (no bulky raw x86/GAS/ARM/RISC-V docs stored in Git)**:
>   - `cargo xtask update-x86` — fetches official Intel SDM DocBook & XML instruction specs directly from [intel/SDM](https://github.com/intel/SDM) and compiles them into `asm-lsp/serialized/opcodes/{x86,x86_64}`.
>   - `cargo xtask update-gas` — fetches the official rendered GNU `as` HTML manual from [sourceware.org/binutils/docs/as](https://sourceware.org/binutils/docs/as/), converts descriptions to Markdown with `htmd`, and compiles them into `asm-lsp/serialized/directives/gas`.
>   - `cargo xtask update-arm` — fetches official Arm A-Profile AArch32, A64, and SysReg XML archives directly from [Arm A-Profile Downloads](https://support.arm.com/architectures/a-profile-architecture#Downloads) and compiles them into `asm-lsp/serialized/{opcodes,registers}/{arm,arm64}`.
>   - `cargo xtask update-riscv` — fetches official pre-resolved [riscv/riscv-unified-db](https://github.com/riscv/riscv-unified-db) (`resolved_spec.tar.gz`) together with [riscv-non-isa/riscv-asm-manual](https://github.com/riscv-non-isa/riscv-asm-manual) (`asm-manual.adoc` for standard pseudoinstructions and aliases), renders AsciiDoc via system `asciidoctor`, and compiles them into `asm-lsp/serialized/{opcodes,registers}/riscv`.
>   - `cargo xtask regen --online` — regenerates both local and online official documentation databases in one command.
>   - Removed legacy `k1om` docs and local raw `x86.xml`, `x86_64.xml`, `gas.xml`, and `x86_instr_docs.html` databases.

## Goal

Provide hovering, autocompletion, signature help, go to definition, and view
references for assembly files written in the GAS/NASM or GO assembly flavors. It
supports assembly files for the x86, x86_64, ARM, RISCV, and AVR instruction
sets. Supported assemblers include the Gas, Go, Masm, Nasm, AVR, and FASM
assemblers.

This tool can serve as reference when reading the assembly output of a program.
This way you can query what each command exactly does and deliberate about
whether the compiler is producing the desired output or whether you have to
tweak your code for optimisation.

## Installation

[![MSRV](https://img.shields.io/badge/MSRV-1.82.0-blue)](https://www.rust-lang.org/)

**Note**: The minimum supported Rust version (MSRV) is **1.88.0**, but this may change on the `master` branch.
...

### Using cargo

Install using the cargo package manager, either from `crates.io` or from github:

```bash
cargo install asm-lsp
# or to get the latest version from github
cargo install --git https://github.com/bergercookie/asm-lsp asm-lsp
```

Install using the cargo from source:

```bash
cargo install --path asm-lsp
```

### Precompiled Binaries

Download and uncompress the appropriate precompiled binaries from the project's
[releases page](https://github.com/bergercookie/asm-lsp/releases).

## Set up as a language server

Add a section like the following in your `settings.json` file:

```json
"asm-lsp": {
    "command": "asm-lsp",
    "filetypes": [
        "asm", "s", "S"
    ]
}
```

### [OPTIONAL] Configure via `.asm-lsp.toml`

Add a `.asm-lsp.toml` file like the following to your project's root directory
and/or `~/.config/asm-lsp/` (project configs will override global configs) to
selectively target specific assemblers and/or instruction sets. By default, diagnostics
are enabled and the server attempts to invoke `gcc` (and then `clang`) to generate
them. If the `compiler` config field is specified, the server will attempt to use
the specified compiler to generate diagnostics. Different configurations can be
created for different sub-directories or files within your project as `project`s.
Source files not contained within any `project` configs will use the default configuration
if provided.

#### Config Builder

Creating a `.asm-lsp.toml` file manually is fine, but can be error-prone as projects
grow in complexity. Running `asm-lsp gen-config` will walk you through the creation
of a config interactively, with informative prompts and extra validation checks
along the way.

```
$ asm-lsp gen-config --help
Generate a .asm-lsp.toml config file

Usage: asm-lsp gen-config [OPTIONS]

Options:
  -o, --output-dir <OUTPUT_DIR>      Directory to place .asm-lsp.toml into. (Default is the current directory)
  -g, --global-cfg                   Place the config in the global config directory
  -p, --project-path <PROJECT_PATH>  Path to the project this config is being generated for. (Default is the current directory)
  -w, --overwrite                    Overwrite any existing .asm-lsp.toml in the target directory
  -q, --quiet                        Don't display the generated config file after generation
  -h, --help                         Print help
```

#### NOTE

If the server reads in an invalid configuration file, it will display an error
message and exit.

```toml
[default_config]
# Configure documentation available for features like hover and completions
assembler = "go"
instruction_set = "x86/x86-64"

[opts]
# The `compiler` field is the name of a compiler/assembler on your path
# (or the absolute path to the file) that is used to build your source files
# This program will be used to generate diagnostics
compiler = "zig" # need "cc" as the first argument in `compile_flags.txt`
diagnostics = true
default_diagnostics = true

# Configure the server's treatment of source files in the `arm-project` sub-directory
[[project]]
path = "arm-project"
assembler = "gas"
instruction_set = "arm"

[project.opts]
compiler = "zig"
compile_flags_txt = [
  "cc",
  "-x",
  "assembler-with-cpp",
  "-g",
  "-Wall",
  "-Wextra",
  "-pedantic",
  "-pedantic-errors",
  "-std=c2y",
  "-target",
  "aarch64-linux-musl",
]
```

Valid options for the `instruction_set` field include:

- `"x86"`
- `"x86-64"`
- `"x86/x86-64"` (Enable both)
- `"arm"`
- `"arm64"`
- `"riscv"`
- `"avr"`

Valid options for the `assembler` field include:

- `"gas"`
- `"go"`
- `"masm"`
- `"nasm"`
- `"avr"`
- `"fasm"`

Don't see an architecture and/or assembler that you'd like to work with? File an
[issue](https://github.com/bergercookie/asm-lsp/issues/new/choose)! We would be
happy to add new options to the tool.

### [OPTIONAL] Extend functionality via `compile_commands.json`/`compile_flags.txt`

Add a [`compile_commands.json`](https://clang.llvm.org/docs/JSONCompilationDatabase.html#format)
or [`compile_flags.txt`](https://clang.llvm.org/docs/JSONCompilationDatabase.html#alternatives)
file to your project's root or root `build` directory to enable inline diagnostic
features, as well as to specify additional include directories for use in hover
features. If a `compile_commands.json` or `compile_flags.txt` file isn't provided,
the server will attempt to provide diagnostics with a default compile command.
This feature can be disabled by setting the `default_diagnostics` config field
to `false`.

To generate a `compile_commands.json` for an assembly project, run your build
under [Bear](https://github.com/rizsotto/Bear) (e.g. `bear -- make`). Bear
recognizes the `nasm`, `yasm`, and `fasm` assemblers and records each file's
include directories and defines, which is the same information asm-lsp reads for hover and
diagnostics.

### VSCode Support

The project has not published any VSCode extension package yet. However, there is
a development extension in the [`editors/code`](https://github.com/bergercookie/asm-lsp/blob/master/editors/code/README.md)
directory with setup instructions.

## Root directory must contain `.git`

The lsp searches for a `.git` directory to locate the root of your project.
Please be sure to run `git init` if your project is not already configured as a
git repository.

## Acknowledgements / Sources

- x86 and x86-64 instruction documentation is fetched directly from Intel's official [Intel SDM](https://github.com/intel/SDM) repository via `cargo xtask update-x86`

- x86 and x86-64 register documentation sourced from:
  - OS Dev's [x86](https://wiki.osdev.org/CPU_Registers_x86) and [x86-64](https://wiki.osdev.org/CPU_Registers_x86-64)
    pages
  - Various [Wikipedia pages](https://en.wikipedia.org/wiki/Streaming_SIMD_Extensions)
    for SIMD specifics

- GAS directives are fetched directly from the official rendered GNU `as` HTML manual ([sourceware.org/binutils/docs/as](https://sourceware.org/binutils/docs/as/)) via `cargo xtask update-gas`

- MASM and NASM directives sourced from the [asm-dude](https://github.com/HJLebbink/asm-dude)
    Visual Studio extension project. Additions sourced from [Microsoft](https://learn.microsoft.com/en-us/cpp/assembler/masm/directives-reference?view=msvc-170)
    and other [NASM](https://www.nasm.us/xdoc/2.13.03/html/nasmdoc0.html) [documentation](https://www.nasm.us/xdoc/2.16.03/html/nasmdoc7.html).

- ARM (AArch32) and ARM64 (A64) instruction and system register documentation is fetched directly from Arm's official [A-Profile Architecture Exploration Tools](https://support.arm.com/architectures/a-profile-architecture#Downloads) via `cargo xtask update-arm`

- RISC-V instruction, pseudoinstruction, register, and CSR documentation is fetched directly from [riscv/riscv-unified-db](https://github.com/riscv/riscv-unified-db) (`resolved_spec.tar.gz`) and [riscv-non-isa/riscv-asm-manual](https://github.com/riscv-non-isa/riscv-asm-manual) (`asm-manual.adoc`) via `cargo xtask update-riscv`

- AVR instruction documentation sourced from the [AVR documentation](https://ww1.microchip.com/downloads/en/DeviceDoc/AVR-InstructionSet-Manual-DS40002198.pdf)

- AVR assembler documentation sourced from the [AVR documentation](https://ww1.microchip.com/downloads/en/DeviceDoc/40001917A.pdf)

- AVR register documentation sourced from the [AVR documentation](https://developerhelp.microchip.com/xwiki/bin/view/products/mcu-mpu/8-bit-avr/structure/gpr/)
