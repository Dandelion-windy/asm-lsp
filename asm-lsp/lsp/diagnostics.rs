//! Diagnostics execution and clangd-style compiler/assembler output parsing.
//!
//! Handles architecture-aware default compiler selection, live in-memory buffer
//! compilation via temporary files, flag rewriting, severity classification, and
//! `related_information` attachment for macro expansion traces and `#include`d header errors.

use std::{
    io::Write as _,
    path::{Path, PathBuf},
    process::Command,
    sync::LazyLock,
};

use compile_commands::{CompileArgs, CompileCommand, SourceFile};
use log::{info, warn};
use lsp_types::{
    Diagnostic, DiagnosticRelatedInformation, DiagnosticSeverity, Location, Position, Range, Uri,
};
use regex::Regex;

use super::{
    compile_db::{
        NULL_DEVICE, exe_stem_lower, extract_cmd_tokens, is_c_driver_stem, resolve_rel_path,
    },
    path_to_uri,
};
use crate::{Arch, Assembler, Config};

const ASM_FLAGS: &[&str] = &["-c", "-o", NULL_DEVICE];

/// Returns candidate `(compiler, pre_flags, post_flags)` invocations suitable for checking
/// syntax/assembling code for `cfg.instruction_set` and `cfg.assembler`.
#[must_use]
pub fn default_compilers_for_config(
    cfg: &Config,
) -> Vec<(&'static str, Vec<&'static str>, Vec<&'static str>)> {
    match cfg.assembler {
        Assembler::Nasm => {
            let fmt = match (cfg!(windows), cfg!(target_os = "macos"), cfg.instruction_set) {
                (true, _, Arch::X86) => "win32",
                (true, _, _) => "win64",
                (false, true, Arch::X86) => "macho32",
                (false, true, _) => "macho64",
                (false, false, Arch::X86) => "elf32",
                (false, false, _) => "elf64",
            };
            return vec![("nasm", vec!["-f", fmt, "-o", NULL_DEVICE], vec![])];
        }
        Assembler::Fasm => return vec![("fasm", vec![], vec![NULL_DEVICE])],
        _ => {}
    }

    let (host_ok, host_extra, cross_gccs, clang_target): (
        bool,
        Option<&'static str>,
        &[&'static str],
        Option<&'static str>,
    ) = match cfg.instruction_set {
        Arch::RISCV => (
            cfg!(any(target_arch = "riscv64", target_arch = "riscv32")),
            None,
            &[
                "riscv64-unknown-elf-gcc",
                "riscv64-linux-gnu-gcc",
                "riscv32-unknown-elf-gcc",
                "riscv32-linux-gnu-gcc",
                "riscv64-elf-gcc",
            ],
            Some("--target=riscv64-unknown-elf"),
        ),
        Arch::ARM64 => (
            cfg!(target_arch = "aarch64"),
            None,
            &[
                "aarch64-linux-gnu-gcc",
                "aarch64-none-elf-gcc",
                "aarch64-elf-gcc",
            ],
            Some("--target=aarch64-linux-gnu"),
        ),
        Arch::ARM => (
            cfg!(target_arch = "arm"),
            None,
            &[
                "arm-none-eabi-gcc",
                "arm-linux-gnueabihf-gcc",
                "arm-linux-gnueabi-gcc",
            ],
            Some("--target=arm-none-eabi"),
        ),
        Arch::X86 => (
            cfg!(any(target_arch = "x86", target_arch = "x86_64")),
            Some("-m32"),
            &["i686-linux-gnu-gcc"],
            Some("--target=i686-linux-gnu"),
        ),
        Arch::X86_64 | Arch::X86_AND_X86_64 => (
            cfg!(target_arch = "x86_64"),
            None,
            &["x86_64-linux-gnu-gcc"],
            Some("--target=x86_64-linux-gnu"),
        ),
        Arch::Avr => (false, None, &["avr-gcc"], None),
    };

    let mut list = Vec::new();
    if host_ok {
        let mut flags = Vec::with_capacity(4);
        if let Some(extra) = host_extra {
            flags.push(extra);
        }
        flags.extend_from_slice(ASM_FLAGS);
        list.push(("gcc", flags.clone(), vec![]));
        if matches!(
            cfg.instruction_set,
            Arch::X86 | Arch::X86_64 | Arch::X86_AND_X86_64
        ) {
            list.push(("clang", flags, vec![]));
        }
    }
    for &gcc in cross_gccs {
        list.push((gcc, ASM_FLAGS.to_vec(), vec![]));
    }
    if let Some(target) = clang_target {
        list.push(("clang", vec![target, "-c", "-o", NULL_DEVICE], vec![]));
    }
    list
}

/// Returns a fallback `CompileCommand` when no compilation database entry applies.
#[must_use]
pub const fn default_empty_compile_cmd() -> CompileCommand {
    CompileCommand {
        file: SourceFile::All,
        directory: PathBuf::new(),
        arguments: Some(CompileArgs::Flags(Vec::new())),
        command: None,
        output: None,
    }
}

fn create_temp_source(orig_path: &Path, content: &str) -> std::io::Result<tempfile::TempPath> {
    let ext = orig_path
        .extension()
        .and_then(|e| e.to_str())
        .filter(|e| !e.is_empty() && e.chars().all(|c| c.is_ascii_alphanumeric()))
        .unwrap_or("s");
    let mut file = tempfile::Builder::new()
        .prefix("asm_lsp_")
        .suffix(&format!(".{ext}"))
        .tempfile()?;
    file.write_all(content.as_bytes())?;
    Ok(file.into_temp_path())
}

enum IncludeFlagStyle {
    Quote, // GCC / Clang `-iquote <dir>`
    Plain, // `as` / `nasm` / `yasm` `-I<dir>`
    None,
}

fn include_flag_style(compiler: &str) -> IncludeFlagStyle {
    let base = exe_stem_lower(compiler);
    if is_c_driver_stem(&base) {
        IncludeFlagStyle::Quote
    } else if base == "as" || base.ends_with("-as") || matches!(base.as_str(), "nasm" | "yasm") {
        IncludeFlagStyle::Plain
    } else {
        IncludeFlagStyle::None
    }
}

fn arg_matches_source_path(arg: &str, directory: &Path, orig_path: &Path) -> bool {
    !arg.starts_with('-')
        && (Path::new(arg) == orig_path || resolve_rel_path(directory, arg) == orig_path)
}

fn rewrite_args_for_diagnostics(
    compiler: &str,
    args: &[String],
    directory: &Path,
    orig_path: &Path,
    effective_path: &Path,
) -> Vec<String> {
    let using_temp = effective_path != orig_path;
    let mut out = Vec::with_capacity(args.len() + 2);

    if using_temp
        && let Some(parent) = orig_path.parent()
        && parent.is_dir()
    {
        match include_flag_style(compiler) {
            IncludeFlagStyle::Quote => {
                out.push("-iquote".to_string());
                out.push(parent.to_string_lossy().into_owned());
            }
            IncludeFlagStyle::Plain => {
                out.push(format!("-I{}", parent.display()));
            }
            IncludeFlagStyle::None => {}
        }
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
        } else if matches!(arg.as_str(), "-MD" | "-MMD" | "-MP" | "-fcolor-diagnostics")
            || arg.starts_with("-Wp,-MD,")
            || arg.starts_with("-Wp,-MMD,")
            || arg.starts_with("-fdiagnostics-color")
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

/// Runs `compile_cmd` (compiling live in-memory `doc_content` when provided) and appends
/// parsed diagnostics to `diagnostics`.
pub fn apply_compile_cmd_with_content(
    cfg: &Config,
    diagnostics: &mut Vec<Diagnostic>,
    uri: &Uri,
    orig_path: &Path,
    compile_cmd: &CompileCommand,
    doc_content: Option<&str>,
) {
    info!("Attempting to apply compile command: {compile_cmd:?}");

    let temp_file = doc_content.and_then(|text| match create_temp_source(orig_path, text) {
        Ok(f) => Some(f),
        Err(e) => {
            warn!("Failed to create temporary source file for live diagnostics: {e}");
            None
        }
    });
    let effective_path: &Path = temp_file.as_deref().unwrap_or(orig_path);
    let effective_canon =
        dunce::canonicalize(effective_path).unwrap_or_else(|_| effective_path.to_path_buf());

    let parse_ctx = DiagParseContext {
        uri,
        orig_path,
        effective_path,
        effective_canon: &effective_canon,
        work_dir: &compile_cmd.directory,
        cfg,
    };

    let run_cmd = |compiler: &str,
                   pre: &[&str],
                   raw_args: &[String],
                   append_source: bool,
                   post: &[&str],
                   diagnostics: &mut Vec<Diagnostic>|
     -> bool {
        let rewritten = rewrite_args_for_diagnostics(
            compiler,
            raw_args,
            &compile_cmd.directory,
            orig_path,
            effective_path,
        );
        let mut cmd = Command::new(compiler);
        if !compile_cmd.directory.as_os_str().is_empty() {
            cmd.current_dir(&compile_cmd.directory);
        }
        cmd.args(pre).args(&rewritten);
        if append_source {
            cmd.arg(effective_path);
        }
        cmd.args(post);
        match cmd.output() {
            Ok(output) => {
                let output_str = String::from_utf8_lossy(&output.stderr);
                parse_tool_diagnostics(diagnostics, &output_str, &parse_ctx);
                true
            }
            Err(e) => {
                warn!("Failed to launch compile command process with {compiler} -- Error: {e}");
                false
            }
        }
    };

    let (has_exe, tokens) = extract_cmd_tokens(compile_cmd);
    if has_exe {
        if let Some((compiler, rest)) = tokens.split_first()
            && !rest.is_empty()
        {
            run_cmd(compiler, &[], rest, false, &[], diagnostics);
        }
        return;
    }

    // `CompileArgs::Flags` (from `compile_flags.txt` or default diagnostics)
    if let Some(compiler) = cfg.get_compiler() {
        run_cmd(compiler, &[], &tokens, true, &[], diagnostics);
        return;
    }

    let has_explicit_mode = tokens
        .iter()
        .any(|f| matches!(f.as_str(), "-S" | "-E" | "-fsyntax-only"));
    for (compiler, pre_flags, post_flags) in default_compilers_for_config(cfg) {
        let (pre, post) = if has_explicit_mode {
            (&[][..], &[][..])
        } else {
            (pre_flags.as_slice(), post_flags.as_slice())
        };
        if run_cmd(compiler, pre, &tokens, true, post, diagnostics) {
            return;
        }
    }
    info!(
        "No installed default compiler found for architecture {}; skipping default diagnostics",
        cfg.instruction_set
    );
}

struct DiagParseContext<'a> {
    uri: &'a Uri,
    orig_path: &'a Path,
    effective_path: &'a Path,
    effective_canon: &'a Path,
    work_dir: &'a Path,
    cfg: &'a Config,
}

impl DiagParseContext<'_> {
    fn resolve_reported_path(&self, raw: &str) -> PathBuf {
        resolve_rel_path(self.work_dir, raw)
    }

    fn is_main_file(&self, raw: &str) -> bool {
        let p = Path::new(raw);
        if p == self.effective_path || p == self.orig_path {
            return true;
        }
        let resolved = self.resolve_reported_path(raw);
        resolved == self.effective_path
            || resolved == self.effective_canon
            || resolved == self.orig_path
    }

    fn uri_for_path(&self, raw: &str) -> Option<Uri> {
        if self.is_main_file(raw) {
            return Some(self.uri.clone());
        }
        path_to_uri(&self.resolve_reported_path(raw))
    }
}

/// Parses compiler/assembler stderr into structured LSP [`Diagnostic`] objects,
/// classifying severity and attaching macro expansion / header `note:` lines as
/// `related_information` (clangd style).
fn parse_tool_diagnostics(
    diagnostics: &mut Vec<Diagnostic>,
    tool_output: &str,
    ctx: &DiagParseContext<'_>,
) {
    if ctx.cfg.is_assembler_enabled(Assembler::Fasm) {
        parse_fasm_diagnostics(diagnostics, tool_output);
        return;
    }

    static INCLUDED_FROM_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(?:In file included from|                 from)\s+(.+?):(\d+)(?::\d+)?[,:]$").unwrap());
    static DIAG_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(.+?):(\d+):(?:(\d+):)?\s+(.*)$").unwrap());

    let mut include_line_in_main: Option<u32> = None;

    for line in tool_output.lines() {
        let trimmed = line.trim_end();

        // Track `In file included from <main>:<line>:` chains for header-originating errors
        if let Some(caps) = INCLUDED_FROM_RE.captures(trimmed) {
            if ctx.is_main_file(&caps[1])
                && let Ok(ln) = caps[2].parse::<u32>()
            {
                include_line_in_main = Some(ln.saturating_sub(1));
            }
            continue;
        }

        let Some(caps) = DIAG_RE.captures(trimmed) else {
            continue;
        };
        let file_str = &caps[1];
        let Ok(line_num) = caps[2].parse::<u32>() else {
            continue;
        };
        let col_num = caps
            .get(3)
            .and_then(|m| m.as_str().parse::<u32>().ok())
            .map_or(0, |c| c.saturating_sub(1));
        let raw_msg = caps[4].trim();

        let (severity, msg) = classify_severity(raw_msg);
        let zero_line = line_num.saturating_sub(1);
        let pos = Position {
            line: zero_line,
            character: col_num,
        };
        let range = Range { start: pos, end: pos };

        // Attach `note:` (e.g. `in expansion of macro '...'` / `in definition of macro '...'`)
        // as related_information on the preceding diagnostic rather than emitting a fake error.
        if severity == DiagnosticSeverity::INFORMATION {
            if let Some(last_diag) = diagnostics.last_mut()
                && let Some(loc_uri) = ctx.uri_for_path(file_str)
            {
                last_diag
                    .related_information
                    .get_or_insert_with(Vec::new)
                    .push(DiagnosticRelatedInformation {
                        location: Location {
                            uri: loc_uri,
                            range,
                        },
                        message: msg.to_string(),
                    });
            }
            continue;
        }

        if ctx.is_main_file(file_str) {
            include_line_in_main = None;
            diagnostics.push(Diagnostic {
                range,
                severity: Some(severity),
                source: Some("asm-lsp".to_string()),
                message: msg.to_string(),
                ..Default::default()
            });
        } else {
            // Error inside an `#include`d header: report on the `#include` line in the main file
            // with `related_information` jumping directly to the header location (clangd style).
            let main_line = include_line_in_main.unwrap_or(0);
            let main_pos = Position {
                line: main_line,
                character: 0,
            };
            let header_name = Path::new(file_str)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(file_str);
            let related = ctx.uri_for_path(file_str).map(|header_uri| {
                vec![DiagnosticRelatedInformation {
                    location: Location {
                        uri: header_uri,
                        range,
                    },
                    message: msg.to_string(),
                }]
            });
            diagnostics.push(Diagnostic {
                range: Range {
                    start: main_pos,
                    end: main_pos,
                },
                severity: Some(severity),
                source: Some("asm-lsp".to_string()),
                message: format!("In included file '{header_name}': {msg}"),
                related_information: related,
                ..Default::default()
            });
        }
    }
}

fn classify_severity(raw_msg: &str) -> (DiagnosticSeverity, &str) {
    for (prefix, sev) in [
        ("fatal error:", DiagnosticSeverity::ERROR),
        ("error:", DiagnosticSeverity::ERROR),
        ("Error:", DiagnosticSeverity::ERROR),
        ("warning:", DiagnosticSeverity::WARNING),
        ("Warning:", DiagnosticSeverity::WARNING),
        ("note:", DiagnosticSeverity::INFORMATION),
        ("Note:", DiagnosticSeverity::INFORMATION),
    ] {
        if let Some(rest) = raw_msg.strip_prefix(prefix) {
            return (sev, rest.trim());
        }
    }
    (DiagnosticSeverity::ERROR, raw_msg)
}

fn parse_fasm_diagnostics(diagnostics: &mut Vec<Diagnostic>, tool_output: &str) {
    static FASM_SOURCE_LOC: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(.+) \[(\d+)\]:$").unwrap());

    let mut source_loc: Option<(u32, u32, u32)> = None;
    let mut lines = tool_output.lines();

    while let Some(line) = lines.next() {
        if let Some(caps) = FASM_SOURCE_LOC.captures(line)
            && let Ok(line_number) = caps[2].parse::<u32>()
        {
            let (start_col, end_col) = lines.next().map_or((0, 0), |src| {
                let len = src.len() as u32;
                (len - src.trim_start().len() as u32, len)
            });
            source_loc = Some((line_number.saturating_sub(1), start_col, end_col));
        } else if let Some(msg) = line.strip_prefix("error: ")
            && let Some((line, start_col, end_col)) = source_loc.take()
        {
            diagnostics.push(Diagnostic {
                range: Range {
                    start: Position {
                        line,
                        character: start_col,
                    },
                    end: Position {
                        line,
                        character: end_col,
                    },
                },
                severity: Some(DiagnosticSeverity::ERROR),
                source: Some("asm-lsp".to_string()),
                message: msg.to_string(),
                ..Default::default()
            });
        }
    }
}
