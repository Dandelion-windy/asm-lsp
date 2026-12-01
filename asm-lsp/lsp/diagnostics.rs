//! Diagnostics execution and output parsing: architecture-aware default compiler
//! selection, live in-memory buffer compilation via temporary files, flag rewriting,
//! and parser rules for assembler/compiler error messages.

use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::{
        LazyLock,
        atomic::{AtomicU64, Ordering as AtomicOrdering},
    },
};

use compile_commands::{CompileArgs, CompileCommand, SourceFile};
use log::{error, info, warn};
use lsp_types::{Diagnostic, Position, Range, Uri};
use regex::Regex;

use super::{UriConversion, process_uri};
use crate::{Arch, Assembler, Config, ustr};

const NULL_DEVICE: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };

/// Returns candidate `(compiler, pre_flags, post_flags)` invocations suitable for checking
/// syntax/assembling code for `cfg.instruction_set` and `cfg.assembler`.
#[must_use]
pub fn default_compilers_for_config(
    cfg: &Config,
) -> Vec<(&'static str, Vec<&'static str>, Vec<&'static str>)> {
    match cfg.assembler {
        Assembler::Nasm => {
            let fmt = if cfg!(windows) {
                if cfg.instruction_set == Arch::X86 {
                    "win32"
                } else {
                    "win64"
                }
            } else if cfg!(target_os = "macos") {
                if cfg.instruction_set == Arch::X86 {
                    "macho32"
                } else {
                    "macho64"
                }
            } else if cfg.instruction_set == Arch::X86 {
                "elf32"
            } else {
                "elf64"
            };
            return vec![("nasm", vec!["-f", fmt, "-o", NULL_DEVICE], vec![])];
        }
        Assembler::Fasm => {
            return vec![("fasm", vec![], vec![NULL_DEVICE])];
        }
        _ => {}
    }

    let asm_flags = vec!["-c", "-o", NULL_DEVICE];
    match cfg.instruction_set {
        Arch::RISCV => {
            let mut list = vec![
                ("riscv64-unknown-elf-gcc", asm_flags.clone(), vec![]),
                ("riscv64-linux-gnu-gcc", asm_flags.clone(), vec![]),
                ("riscv32-unknown-elf-gcc", asm_flags.clone(), vec![]),
                ("riscv32-linux-gnu-gcc", asm_flags.clone(), vec![]),
                ("riscv64-elf-gcc", asm_flags.clone(), vec![]),
                (
                    "clang",
                    vec!["--target=riscv64-unknown-elf", "-c", "-o", NULL_DEVICE],
                    vec![],
                ),
            ];
            if cfg!(any(target_arch = "riscv64", target_arch = "riscv32")) {
                list.insert(0, ("gcc", asm_flags, vec![]));
            }
            list
        }
        Arch::ARM64 => {
            let mut list = vec![
                ("aarch64-linux-gnu-gcc", asm_flags.clone(), vec![]),
                ("aarch64-none-elf-gcc", asm_flags.clone(), vec![]),
                ("aarch64-elf-gcc", asm_flags.clone(), vec![]),
                (
                    "clang",
                    vec!["--target=aarch64-linux-gnu", "-c", "-o", NULL_DEVICE],
                    vec![],
                ),
            ];
            if cfg!(target_arch = "aarch64") {
                list.insert(0, ("gcc", asm_flags, vec![]));
            }
            list
        }
        Arch::ARM => {
            let mut list = vec![
                ("arm-none-eabi-gcc", asm_flags.clone(), vec![]),
                ("arm-linux-gnueabihf-gcc", asm_flags.clone(), vec![]),
                ("arm-linux-gnueabi-gcc", asm_flags.clone(), vec![]),
                (
                    "clang",
                    vec!["--target=arm-none-eabi", "-c", "-o", NULL_DEVICE],
                    vec![],
                ),
            ];
            if cfg!(target_arch = "arm") {
                list.insert(0, ("gcc", asm_flags, vec![]));
            }
            list
        }
        Arch::X86 => {
            let mut list = Vec::new();
            if cfg!(any(target_arch = "x86", target_arch = "x86_64")) {
                list.push(("gcc", vec!["-m32", "-c", "-o", NULL_DEVICE], vec![]));
                list.push(("clang", vec!["-m32", "-c", "-o", NULL_DEVICE], vec![]));
            }
            list.push(("i686-linux-gnu-gcc", asm_flags, vec![]));
            list.push((
                "clang",
                vec!["--target=i686-linux-gnu", "-c", "-o", NULL_DEVICE],
                vec![],
            ));
            list
        }
        Arch::X86_64 | Arch::X86_AND_X86_64 => {
            let mut list = Vec::new();
            if cfg!(target_arch = "x86_64") {
                list.push(("gcc", asm_flags.clone(), vec![]));
                list.push(("clang", asm_flags.clone(), vec![]));
            }
            list.push(("x86_64-linux-gnu-gcc", asm_flags, vec![]));
            list.push((
                "clang",
                vec!["--target=x86_64-linux-gnu", "-c", "-o", NULL_DEVICE],
                vec![],
            ));
            list
        }
        Arch::Avr => vec![("avr-gcc", asm_flags, vec![])],
        Arch::None => Vec::new(),
    }
}

/// Returns a default `CompileCommand` for the provided `uri`.
///
/// - If the user specified a compiler in their config, it will be used.
/// - Otherwise, an empty `Flags` command is returned so `apply_compile_cmd` selects an
///   architecture-appropriate compiler for `cfg.instruction_set`.
///
/// NOTE: Several fields within the returned `CompileCommand` are intentionally left
/// uninitialized to avoid unnecessary allocations. If you're using this function
/// in a new place, please reconsider this assumption
pub fn get_default_compile_cmd(uri: &Uri, cfg: &Config) -> CompileCommand {
    let source_path = match process_uri(uri) {
        UriConversion::Canonicalized(p) | UriConversion::Unchecked(p) => {
            p.to_string_lossy().into_owned()
        }
    };
    cfg.get_compiler().as_ref().map_or_else(
        || CompileCommand {
            file: SourceFile::All, // Field isn't checked when called, intentionally left in odd state here
            directory: PathBuf::new(), // Field isn't checked when called, intentionally left uninitialized here
            arguments: Some(CompileArgs::Flags(Vec::new())),
            command: None,
            output: None,
        },
        |compiler| CompileCommand {
            file: SourceFile::All, // Field isn't checked when called, intentionally left in odd state here
            directory: PathBuf::new(), // Field isn't checked when called, intentionally left uninitialized here
            arguments: Some(CompileArgs::Arguments(vec![
                (*compiler).to_string(),
                source_path,
            ])),
            command: None,
            output: None,
        },
    )
}

struct TempSourceFile {
    path: PathBuf,
}

impl TempSourceFile {
    fn create(orig_path: &Path, content: &str) -> std::io::Result<Self> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, AtomicOrdering::Relaxed);
        let ext = orig_path
            .extension()
            .and_then(|e| e.to_str())
            .filter(|e| !e.is_empty() && e.chars().all(|c| c.is_ascii_alphanumeric()))
            .unwrap_or("s");
        let path = std::env::temp_dir().join(format!(
            "asm_lsp_{}_{id}.{ext}",
            std::process::id(),
        ));
        std::fs::write(&path, content)?;
        Ok(Self { path })
    }
}

impl Drop for TempSourceFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn supports_include_flag(compiler: &str) -> bool {
    let base = Path::new(compiler)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(compiler)
        .to_ascii_lowercase();
    let base = base.strip_suffix(".exe").unwrap_or(&base);
    base.contains("gcc")
        || base.contains("g++")
        || base.contains("clang")
        || base == "cc"
        || base == "as"
        || base.ends_with("-cc")
        || base.ends_with("-as")
        || base == "nasm"
        || base == "yasm"
}

fn arg_matches_source_path(arg: &str, directory: &Path, orig_path: &Path) -> bool {
    if arg.starts_with('-') {
        return false;
    }
    let p = Path::new(arg);
    if p == orig_path {
        return true;
    }
    let candidate = if p.is_absolute() || directory.as_os_str().is_empty() {
        p.to_path_buf()
    } else {
        directory.join(p)
    };
    candidate == orig_path || candidate.canonicalize().is_ok_and(|c| c == orig_path)
}

fn rewrite_args_for_diagnostics(
    compiler: &str,
    args: &[String],
    directory: &Path,
    orig_path: &Path,
    effective_path: &Path,
) -> Vec<String> {
    let using_temp = effective_path != orig_path;
    let mut out = Vec::with_capacity(args.len() + 1);

    if using_temp
        && supports_include_flag(compiler)
        && let Some(parent) = orig_path.parent()
        && parent.is_dir()
    {
        out.push(format!("-I{}", parent.display()));
    }

    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "-o" && i + 1 < args.len() {
            out.push("-o".to_string());
            out.push(NULL_DEVICE.to_string());
            i += 2;
        } else if arg.starts_with("-o") && arg.len() > 2 {
            out.push(format!("-o{NULL_DEVICE}"));
            i += 1;
        } else if matches!(arg.as_str(), "-MD" | "-MMD" | "-MP")
            || arg.starts_with("-Wp,-MD,")
            || arg.starts_with("-Wp,-MMD,")
        {
            i += 1;
        } else if matches!(arg.as_str(), "-MF" | "-MT" | "-MQ") && i + 1 < args.len() {
            i += 2;
        } else if (arg.starts_with("-MF") || arg.starts_with("-MT") || arg.starts_with("-MQ"))
            && arg.len() > 3
        {
            i += 1;
        } else if using_temp && arg_matches_source_path(arg, directory, orig_path) {
            out.push(effective_path.to_string_lossy().into_owned());
            i += 1;
        } else {
            out.push(arg.clone());
            i += 1;
        }
    }
    out
}

/// Attempts to run the given compile command and parses the resulting output. Any
/// relevant output will be translated into a `Diagnostic` object and pushed into
/// `diagnostics`
pub fn apply_compile_cmd(
    cfg: &Config,
    diagnostics: &mut Vec<Diagnostic>,
    uri: &Uri,
    compile_cmd: &CompileCommand,
) {
    apply_compile_cmd_with_content(cfg, diagnostics, uri, compile_cmd, None);
}

/// Like [`apply_compile_cmd`], but when `doc_content` is `Some`, compiles the live
/// in-memory document content via a temporary file so unsaved edits produce up-to-date
/// diagnostics immediately.
pub fn apply_compile_cmd_with_content(
    cfg: &Config,
    diagnostics: &mut Vec<Diagnostic>,
    uri: &Uri,
    compile_cmd: &CompileCommand,
    doc_content: Option<&str>,
) {
    info!("Attempting to apply compile command: {compile_cmd:?}");
    let orig_path = match process_uri(uri) {
        UriConversion::Canonicalized(p) | UriConversion::Unchecked(p) => p,
    };

    let temp_file = doc_content.and_then(|text| match TempSourceFile::create(&orig_path, text) {
        Ok(f) => Some(f),
        Err(e) => {
            warn!("Failed to create temporary source file for live diagnostics: {e}");
            None
        }
    });
    let effective_path: &Path = temp_file
        .as_ref()
        .map_or(orig_path.as_path(), |f| f.path.as_path());

    let run_explicit_argv = |compiler: &str, rest: &[String], diagnostics: &mut Vec<Diagnostic>| {
        let rewritten = rewrite_args_for_diagnostics(
            compiler,
            rest,
            &compile_cmd.directory,
            &orig_path,
            effective_path,
        );
        let mut cmd = Command::new(compiler);
        cmd.args(&rewritten);
        if !compile_cmd.directory.as_os_str().is_empty() {
            cmd.current_dir(&compile_cmd.directory);
        }
        match cmd.output() {
            Ok(output) => {
                let output_str = ustr::get_string(output.stderr);
                get_diagnostics(diagnostics, &output_str, cfg);
            }
            Err(e) => {
                error!("Failed to launch compile command process -- Error: {e}");
            }
        }
    };

    if let Some(ref args) = compile_cmd.arguments {
        match args {
            CompileArgs::Flags(flags) => {
                if let Some(compiler) = cfg.get_compiler() {
                    let rewritten = rewrite_args_for_diagnostics(
                        compiler,
                        flags,
                        &compile_cmd.directory,
                        &orig_path,
                        effective_path,
                    );
                    let mut cmd = Command::new(compiler);
                    if !compile_cmd.directory.as_os_str().is_empty() {
                        cmd.current_dir(&compile_cmd.directory);
                    }
                    match cmd.args(&rewritten).arg(effective_path).output() {
                        Ok(result) => {
                            let output_str = ustr::get_string(result.stderr);
                            get_diagnostics(diagnostics, &output_str, cfg);
                        }
                        Err(e) => {
                            warn!(
                                "Failed to launch compile command process with {compiler} -- Error: {e}"
                            );
                        }
                    }
                    return;
                }

                let has_explicit_mode = flags
                    .iter()
                    .any(|f| f == "-S" || f == "-E" || f == "-fsyntax-only");
                let candidates = default_compilers_for_config(cfg);
                let mut launched = false;
                for (compiler, pre_flags, post_flags) in candidates {
                    let rewritten = rewrite_args_for_diagnostics(
                        compiler,
                        flags,
                        &compile_cmd.directory,
                        &orig_path,
                        effective_path,
                    );
                    let mut cmd = Command::new(compiler);
                    if !compile_cmd.directory.as_os_str().is_empty() {
                        cmd.current_dir(&compile_cmd.directory);
                    }
                    if !has_explicit_mode {
                        cmd.args(&pre_flags);
                    }
                    cmd.args(&rewritten).arg(effective_path);
                    if !has_explicit_mode {
                        cmd.args(&post_flags);
                    }
                    match cmd.output() {
                        Ok(result) => {
                            let output_str = ustr::get_string(result.stderr);
                            get_diagnostics(diagnostics, &output_str, cfg);
                            launched = true;
                            break;
                        }
                        Err(e) => {
                            warn!(
                                "Failed to launch compile command process with {compiler} -- Error: {e}"
                            );
                        }
                    }
                }
                if !launched {
                    info!(
                        "No installed default compiler found for architecture {}; skipping default diagnostics",
                        cfg.instruction_set
                    );
                }
            }
            CompileArgs::Arguments(arguments) => {
                if arguments.len() < 2 {
                    return;
                }
                run_explicit_argv(&arguments[0], &arguments[1..], diagnostics);
            }
        }
    } else if let Some(args) = compile_cmd.args_from_cmd() {
        if args.len() < 2 {
            return;
        }
        run_explicit_argv(&args[0], &args[1..], diagnostics);
    }
}

/// Attempts to parse `tool_output`, translating it into `Diagnostic` objects
/// and placing them into `diagnostics`
///
/// Looks for diagnostics of the following form:
///
/// <file name>:<line number>: Error: <Error message>
///
/// As more assemblers are incorporated, this can be updated
///
/// # Panics
fn get_diagnostics(diagnostics: &mut Vec<Diagnostic>, tool_output: &str, cfg: &Config) {
    // Special handingling for FASM assembler diagnostics
    if cfg.is_assembler_enabled(Assembler::Fasm) {
        // https://flatassembler.net/docs.php?article=manual - 1.1.3 Compile messages
        static FASM_SOURCE_LOC: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^(.+) \[(\d+)\]:$").unwrap());
        // TODO: Look into including macro defintion locations as related information
        // static FASM_MACRO_INSTR_LOC: LazyLock<Regex> =
        //     LazyLock::new(|| Regex::new(r"^(.+) \[(\d+)\]: .+ \[(\d+\)]:$").unwrap());
        static FASM_ERR_MSG: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^error: (.+)").unwrap());

        let mut source_line: Option<u32> = None;
        let mut source_start_col: Option<u32> = None;
        let mut source_end_col: Option<u32> = None;
        let mut lines = tool_output.lines();
        while let Some(line) = lines.next() {
            // for line in tool_output.lines() {
            if let Some(caps) = FASM_SOURCE_LOC.captures(line) {
                // the entire capture is always at the 0th index,
                // then we have 2 more explicit capture groups
                if caps.len() == 3 {
                    let Ok(line_number) = caps[2].parse::<u32>() else {
                        continue;
                    };
                    source_line = Some(line_number);
                    if let Some(src) = lines.next() {
                        let len = src.len() as u32;
                        source_start_col = Some(len - src.trim_start().len() as u32);
                        source_end_col = Some(len);
                    }
                }
            } else if let Some(caps) = FASM_ERR_MSG.captures(line) {
                if caps.len() != 2 {
                    continue;
                }
                if let Some(line_number) = source_line {
                    let err_msg = caps[1].to_string();
                    let start_col = source_start_col.unwrap_or(0);
                    let end_col = source_end_col.unwrap_or(0);
                    diagnostics.push(Diagnostic::new_simple(
                        Range {
                            start: Position {
                                line: line_number - 1,
                                character: start_col,
                            },
                            end: Position {
                                line: line_number - 1,
                                character: end_col,
                            },
                        },
                        err_msg,
                    ));
                }
                source_line = None;
            }
        }
    } else {
        // TODO: Consolidate/ clean this up...regexes are hard
        static DIAG_REG_LINE_COLUMN: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^.*:(\d+):(\d+):\s+(.*)$").unwrap());
        static DIAG_REG_LINE_ONLY: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^.*:(\d+):\s+(.*)$").unwrap());
        for line in tool_output.lines() {
            // first check if we have an error message of the form:
            // :<line>:<column>: <error message here>
            if let Some(caps) = DIAG_REG_LINE_COLUMN.captures(line) {
                // the entire capture is always at the 0th index,
                // then we have 3 more explicit capture groups
                if caps.len() == 4 {
                    let Ok(line_number) = caps[1].parse::<u32>() else {
                        continue;
                    };
                    let Ok(column_number) = caps[2].parse::<u32>() else {
                        continue;
                    };
                    let err_msg = &caps[3];
                    diagnostics.push(Diagnostic::new_simple(
                        Range {
                            start: Position {
                                line: line_number.saturating_sub(1),
                                character: column_number,
                            },
                            end: Position {
                                line: line_number.saturating_sub(1),
                                character: column_number,
                            },
                        },
                        String::from(err_msg),
                    ));
                    continue;
                }
            }
            // if the above check for lines *and* columns didn't match, see if we
            // have an error message of the form:
            // :<line>: <error message here>
            if let Some(caps) = DIAG_REG_LINE_ONLY.captures(line) {
                if caps.len() < 3 {
                    // the entire capture is always at the 0th index,
                    // then we have 2 more explicit capture groups
                    continue;
                }
                let Ok(line_number) = caps[1].parse::<u32>() else {
                    continue;
                };
                let err_msg = &caps[2];
                diagnostics.push(Diagnostic::new_simple(
                    Range {
                        start: Position {
                            line: line_number.saturating_sub(1),
                            character: 0,
                        },
                        end: Position {
                            line: line_number.saturating_sub(1),
                            character: 0,
                        },
                    },
                    String::from(err_msg),
                ));
            }
        }
    }
}
