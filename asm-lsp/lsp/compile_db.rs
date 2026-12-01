//! Compilation database discovery and caching (`compile_commands.json` / `compile_flags.txt`),
//! include directory collection, and target architecture/assembler inference from compile commands.

use std::{
    borrow::ToOwned,
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

use compile_commands::{CompilationDatabase, CompileArgs, CompileCommand, SourceFile};
use log::{error, info, warn};
use lsp_types::{InitializeParams, Uri};

use super::{UriConversion, config::get_project_root, process_uri};
use crate::{Arch, Assembler, RootConfig, ServerStore, ustr};

/// Fetches default include directories, as well as any additional directories
/// as specified by a `compile_commands.json` or `compile_flags.txt` file in the
/// appropriate location
///
/// # Panics
#[must_use]
pub fn get_include_dirs(compile_cmds: &CompilationDatabase) -> HashMap<SourceFile, Vec<PathBuf>> {
    let mut include_map = HashMap::from([(SourceFile::All, Vec::new())]);

    let global_dirs = include_map.get_mut(&SourceFile::All).unwrap();
    for dir in get_default_include_dirs() {
        global_dirs.push(dir);
    }

    for (source_file, ref dir) in get_additional_include_dirs(compile_cmds) {
        include_map
            .entry(source_file)
            .and_modify(|dirs| dirs.push(dir.to_owned()))
            .or_insert_with(|| vec![dir.to_owned()]);
    }

    info!("Include directory map: {:?}", include_map);

    include_map
}

/// Returns a vector of default #include directories
#[must_use]
fn get_default_include_dirs() -> Vec<PathBuf> {
    let mut include_dirs = HashSet::new();
    // repeat "cpp" and "clang" so that each command can be run with
    // both set of args specified in `cmd_args`
    let cmds = &["cpp", "cpp", "clang", "clang"];
    let cmd_args = &[
        ["-v", "-E", "-x", "c", "/dev/null", "-o", "/dev/null"],
        ["-v", "-E", "-x", "c++", "/dev/null", "-o", "/dev/null"],
    ];

    for (cmd, args) in cmds.iter().zip(cmd_args.iter().cycle()) {
        if let Ok(cmd_output) = std::process::Command::new(cmd)
            .args(args)
            .stderr(std::process::Stdio::piped())
            .output()
            && cmd_output.status.success()
        {
            let output_str: String = ustr::get_string(cmd_output.stderr);

            output_str
                .lines()
                .skip_while(|line| !line.contains("#include \"...\" search starts here:"))
                .skip(1)
                .take_while(|line| {
                    !(line.contains("End of search list.")
                        || line.contains("#include <...> search starts here:"))
                })
                .filter_map(|line| PathBuf::from(line.trim()).canonicalize().ok())
                .for_each(|path| {
                    include_dirs.insert(path);
                });

            output_str
                .lines()
                .skip_while(|line| !line.contains("#include <...> search starts here:"))
                .skip(1)
                .take_while(|line| !line.contains("End of search list."))
                .filter_map(|line| PathBuf::from(line.trim()).canonicalize().ok())
                .for_each(|path| {
                    include_dirs.insert(path);
                });
        }
    }

    include_dirs.iter().cloned().collect::<Vec<PathBuf>>()
}

/// Returns a vector of source files and their associated additional include directories,
/// as specified by `compile_cmds`
#[must_use]
fn get_additional_include_dirs(compile_cmds: &CompilationDatabase) -> Vec<(SourceFile, PathBuf)> {
    let mut additional_dirs = Vec::new();

    for entry in compile_cmds {
        let Ok(entry_dir) = entry.directory.canonicalize() else {
            continue;
        };

        let source_file = match &entry.file {
            SourceFile::All => SourceFile::All,
            SourceFile::File(file) => {
                if file.is_absolute() {
                    entry.file.clone()
                } else if let Ok(dir) = entry_dir.join(file).canonicalize() {
                    SourceFile::File(dir)
                } else {
                    continue;
                }
            }
        };

        let mut check_dir = false;
        if let Some(args) = &entry.arguments {
            // `arguments` run as the compilation step for the translation unit `file`
            // We will try to canonicalize non-absolute paths as relative to `file`,
            // but this isn't possible if we have a SourceFile::All. Just don't
            // add the include directory and issue a warning in this case
            match args {
                CompileArgs::Flags(args) | CompileArgs::Arguments(args) => {
                    for arg in args.iter().map(|arg| arg.trim()) {
                        if check_dir {
                            // current arg is preceeded by lone '-I'
                            let dir = PathBuf::from(arg);
                            if dir.is_absolute() {
                                additional_dirs.push((source_file.clone(), dir));
                            } else if let SourceFile::File(ref source_path) = source_file {
                                if let Ok(full_include_path) = source_path.join(dir).canonicalize()
                                {
                                    additional_dirs.push((source_file.clone(), full_include_path));
                                }
                            } else {
                                warn!(
                                    "Additional relative include directories cannot be extracted for a compilation database entry targeting 'All'"
                                );
                            }
                            check_dir = false;
                        } else if arg.eq("-I") {
                            // -Irelative is stored as two separate args if parsed from `compile_flags.txt`
                            check_dir = true;
                        } else if arg.len() > 2 && arg.starts_with("-I") {
                            // '-Irelative'
                            let dir = PathBuf::from(&arg[2..]);
                            if dir.is_absolute() {
                                additional_dirs.push((source_file.clone(), dir));
                            } else if let SourceFile::File(ref source_path) = source_file {
                                if let Ok(full_include_path) = source_path.join(dir).canonicalize()
                                {
                                    additional_dirs.push((source_file.clone(), full_include_path));
                                }
                            } else {
                                warn!(
                                    "Additional relative include directories cannot be extracted for a compilation database entry targeting 'All'"
                                );
                            }
                        }
                    }
                }
            }
        } else if entry.command.is_some()
            && let Some(args) = entry.args_from_cmd()
        {
            for arg in args {
                if arg.starts_with("-I") && arg.len() > 2 {
                    // "All paths specified in the `command` or `file` fields must be either absolute or relative to..." the `directory` field
                    let incl_path = PathBuf::from(&arg[2..]);
                    if incl_path.is_absolute() {
                        additional_dirs.push((source_file.clone(), incl_path));
                    } else {
                        let dir = entry_dir.join(incl_path);
                        if let Ok(full_include_path) = dir.canonicalize() {
                            additional_dirs.push((source_file.clone(), full_include_path));
                        }
                    }
                }
            }
        }
    }

    additional_dirs
}

/// Attempts to find either the `compile_commands.json` or `compile_flags.txt`
/// file in the project's root or build directories, returning either file as a
/// `CompilationDatabase` object
///
/// If both are present, `compile_commands.json` will override `compile_flags.txt`
pub fn get_compile_cmds_from_file(params: &InitializeParams) -> Option<CompilationDatabase> {
    if let Some(mut path) = get_project_root(params) {
        // Check the project root directory first
        let db = get_compilation_db_files(&path);
        if db.is_some() {
            return db;
        }

        // "The convention is to name the file compile_commands.json and put it at the top of the
        // build directory."
        path.push("build");
        let db = get_compilation_db_files(&path);
        if db.is_some() {
            return db;
        }
    }

    None
}

fn parse_compile_commands_json(path: &Path, conts: &str) -> Option<CompilationDatabase> {
    match serde_json::from_str::<CompilationDatabase>(conts) {
        Ok(cmds) => Some(cmds),
        Err(e) => {
            warn!(
                "Failed to parse {} in full ({e}); attempting per-entry fallback",
                path.display()
            );
            let values: Vec<serde_json::Value> = serde_json::from_str(conts).ok()?;
            let cmds: CompilationDatabase = values
                .into_iter()
                .filter_map(|v| serde_json::from_value::<CompileCommand>(v).ok())
                .collect();
            if cmds.is_empty() { None } else { Some(cmds) }
        }
    }
}

fn load_compilation_db_file(db_path: &Path) -> Option<CompilationDatabase> {
    let conts = std::fs::read_to_string(db_path).ok()?;
    let file_name = db_path.file_name().and_then(|s| s.to_str())?;
    if file_name == "compile_commands.json" {
        parse_compile_commands_json(db_path, &conts)
    } else if file_name == "compile_flags.txt" {
        let dir = db_path.parent().unwrap_or_else(|| Path::new(""));
        Some(compile_commands::from_compile_flags_txt(dir, &conts))
    } else {
        None
    }
}

fn get_compilation_db_files(path: &Path) -> Option<CompilationDatabase> {
    // first check for compile_commands.json
    let cmp_cmd_path = path.join("compile_commands.json");
    if let Some(cmds) = load_compilation_db_file(&cmp_cmd_path) {
        return Some(cmds);
    }
    // then check for compile_flags.txt
    let cmp_flag_path = path.join("compile_flags.txt");
    load_compilation_db_file(&cmp_flag_path)
}

fn load_cached_db(
    db_path: &Path,
    store: &ServerStore,
) -> Option<CompilationDatabase> {
    let mtime = std::fs::metadata(db_path).ok()?.modified().ok();
    if let Ok(cache) = store.compile_db_cache.lock()
        && let Some((cached_mtime, cached_db)) = cache.get(db_path)
        && *cached_mtime == mtime
    {
        return Some(cached_db.clone());
    }
    let db = load_compilation_db_file(db_path)?;
    info!(
        "Loaded compilation database from {} ({} entries)",
        db_path.display(),
        db.len()
    );
    if let Ok(mut cache) = store.compile_db_cache.lock() {
        cache.insert(db_path.to_path_buf(), (mtime, db.clone()));
    }
    Some(db)
}

fn db_has_exact_match(req_path: &Path, db: &CompilationDatabase) -> bool {
    db.iter().any(|entry| match entry.file {
        SourceFile::All => true,
        SourceFile::File(_) => resolve_compile_entry_path(entry).is_some_and(|p| p == req_path),
    })
}

/// Finds the most relevant `CompilationDatabase` for `req_uri` by checking the startup
/// workspace database and walking up ancestor directories of the requested file
/// (checking `<dir>/compile_commands.json`, `<dir>/build/compile_commands.json`,
/// `<dir>/compile_flags.txt`, and `<dir>/build/compile_flags.txt`).
#[must_use]
pub fn get_compile_cmds_for_uri(req_uri: &Uri, store: &ServerStore) -> CompilationDatabase {
    let req_path = match process_uri(req_uri) {
        UriConversion::Canonicalized(p) | UriConversion::Unchecked(p) => p,
    };

    if db_has_exact_match(&req_path, &store.compile_commands) {
        return store.compile_commands.clone();
    }

    let mut nearest_db: Option<CompilationDatabase> = None;
    for dir in req_path.ancestors().skip(1) {
        let candidates = [
            dir.join("compile_commands.json"),
            dir.join("build").join("compile_commands.json"),
            dir.join("compile_flags.txt"),
            dir.join("build").join("compile_flags.txt"),
        ];
        for db_path in candidates {
            if !db_path.is_file() {
                continue;
            }
            if let Some(db) = load_cached_db(&db_path, store) {
                if db_has_exact_match(&req_path, &db) {
                    return db;
                }
                if nearest_db.is_none() {
                    nearest_db = Some(db);
                }
            }
        }
    }

    nearest_db.unwrap_or_else(|| store.compile_commands.clone())
}

/// Returns the compile command associated with `uri` if it exists, or the default
/// one from `compile_cmds` otherwise
///
/// - If the user specified a `compiler` *and* flags in their config, use that
/// - If the user specified a `compiler` but no flags in their config (`None`,
///   *not* an empty `Vec`), try to find flags from `compile_flags.txt` in
///   `compile_cmds` and combine the two
/// - If the user didn't specify any compiler info in the relevant config, return
///   the default commands from `compile_cmds`
///
/// # Panics
///
/// Will panic if `req_uri` can't be canonicalized
///
/// NOTE: Several fields within the returned `CompilationDatabase` are intentionally left
/// uninitialized to avoid unnecessary allocations. If you're using this function
/// in a new place, please reconsider this assumption
pub fn get_compile_cmd_for_req(
    config: &RootConfig,
    req_uri: &Uri,
    compile_cmds: &CompilationDatabase,
) -> CompilationDatabase {
    let request_path = match process_uri(req_uri) {
        UriConversion::Canonicalized(p) => p,
        UriConversion::Unchecked(p) => {
            error!(
                "Failed to canonicalize request path {}, using {}",
                req_uri.path().as_str(),
                p.display()
            );
            p
        }
    };
    let config = config.get_config(req_uri);
    match (config.get_compiler(), config.get_compile_flags_txt()) {
        (Some(compiler), Some(flags)) => {
            // Fill out the full command invocation
            let mut args = vec![compiler.to_owned()];
            args.append(&mut flags.clone());
            args.push(request_path.to_str().unwrap_or_default().to_string());
            vec![CompileCommand {
                file: SourceFile::File(request_path),
                directory: PathBuf::new(),
                arguments: Some(CompileArgs::Arguments(args)),
                command: None,
                output: None,
            }]
        }
        (Some(compiler), None) => {
            // Fill out the full command invocation, check if `compile_cmds`
            // has flags to tack on
            let mut args = vec![compiler.to_owned()];
            // Check if we have flags as the first compile command from files,
            // `compile_flags.txt` files get loaded as a single `CompileCommand`
            // object as structured in the below `if` block
            if compile_cmds.len() == 1
                && let CompileCommand {
                    arguments: Some(CompileArgs::Flags(flags)),
                    ..
                } = &compile_cmds[0]
            {
                args.append(&mut flags.clone());
            }
            args.push(request_path.to_str().unwrap_or_default().to_string());
            vec![CompileCommand {
                file: SourceFile::File(request_path),
                directory: PathBuf::new(),
                arguments: Some(CompileArgs::Arguments(args)),
                command: None,
                output: None,
            }]
        }
        (None, Some(flags)) => {
            // Fill out flags, no compiler
            vec![CompileCommand {
                file: SourceFile::File(request_path),
                directory: PathBuf::new(),
                arguments: Some(CompileArgs::Flags(flags.clone())),
                command: None,
                output: None,
            }]
        }
        (None, None) => {
            // Grab the default command from `compile_cmds`
            compile_cmds.clone()
        }
    }
}

/// Resolves the path of a `CompileCommand`'s `file` relative to its `directory` when needed.
#[must_use]
pub fn resolve_compile_entry_path(entry: &CompileCommand) -> Option<PathBuf> {
    let SourceFile::File(ref file) = entry.file else {
        return None;
    };
    let candidate = if file.is_absolute() || entry.directory.as_os_str().is_empty() {
        file.clone()
    } else {
        entry.directory.join(file)
    };
    let resolved = candidate.canonicalize().unwrap_or(candidate);
    if cfg!(windows)
        && let Some(stripped) = resolved.to_str().and_then(|s| s.strip_prefix("\\\\?\\"))
    {
        return Some(PathBuf::from(stripped));
    }
    Some(resolved)
}

fn arch_from_token(s: &str) -> Option<Arch> {
    let t = s.to_ascii_lowercase();
    if t.contains("riscv") || t.starts_with("rv32") || t.starts_with("rv64") {
        Some(Arch::RISCV)
    } else if t.contains("aarch64") || t.contains("arm64") {
        Some(Arch::ARM64)
    } else if t.starts_with("arm")
        || t.contains("-arm")
        || t.contains("thumb")
        || t.starts_with("cortex-m")
        || t.starts_with("cortex-r")
    {
        Some(Arch::ARM)
    } else if t.contains("x86_64") || t.contains("x86-64") || t.contains("amd64") {
        Some(Arch::X86_64)
    } else if t.contains("i386")
        || t.contains("i486")
        || t.contains("i586")
        || t.contains("i686")
        || t.starts_with("x86-")
    {
        Some(Arch::X86)
    } else if t == "avr" || t.starts_with("avr-") {
        Some(Arch::Avr)
    } else {
        None
    }
}

/// Infers target `(Option<Arch>, Option<Assembler>)` from a single `CompileCommand` entry
/// (from `compile_commands.json` or `compile_flags.txt`).
#[must_use]
pub fn infer_config_from_compile_cmd(cmd: &CompileCommand) -> (Option<Arch>, Option<Assembler>) {
    let owned: Vec<String>;
    let (has_exe, tokens): (bool, &[String]) = match &cmd.arguments {
        Some(CompileArgs::Arguments(args)) => (true, args),
        Some(CompileArgs::Flags(flags)) => (false, flags),
        None => match cmd.args_from_cmd() {
            Some(args) => {
                owned = args;
                (true, &owned)
            }
            None => return (None, None),
        },
    };

    let mut arch: Option<Arch> = None;
    let mut assem: Option<Assembler> = None;
    let mut i = 0;

    if has_exe {
        while i < tokens.len() {
            let tok = &tokens[i];
            let base = Path::new(tok)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(tok)
                .to_ascii_lowercase();
            let base = base.strip_suffix(".exe").unwrap_or(&base);
            if (!tok.starts_with('-') && tok.contains('='))
                || matches!(base, "ccache" | "sccache" | "distcc" | "icecc" | "env" | "time")
            {
                i += 1;
                continue;
            }
            assem = match base {
                "nasm" | "yasm" => {
                    arch = Some(Arch::X86_AND_X86_64);
                    Some(Assembler::Nasm)
                }
                "fasm" => {
                    arch = Some(Arch::X86_AND_X86_64);
                    Some(Assembler::Fasm)
                }
                "ml64" => {
                    arch = Some(Arch::X86_64);
                    Some(Assembler::Masm)
                }
                "ml" | "masm" | "uasm" | "jwasm" => {
                    arch = Some(Arch::X86);
                    Some(Assembler::Masm)
                }
                "avrasm" | "avrasm2" => {
                    arch = Some(Arch::Avr);
                    Some(Assembler::Avr)
                }
                b if b.contains("gcc")
                    || b.contains("g++")
                    || b.contains("clang")
                    || b == "cc"
                    || b == "as"
                    || b.ends_with("-cc")
                    || b.ends_with("-as") =>
                {
                    Some(Assembler::Gas)
                }
                _ => None,
            };
            arch = arch.or_else(|| arch_from_token(base));
            i += 1;
            break;
        }
    }

    while i < tokens.len() {
        let tok = tokens[i].as_str();
        let next = tokens.get(i + 1).map(String::as_str);

        if let Some(val) = tok
            .strip_prefix("--target=")
            .or_else(|| tok.strip_prefix("-march="))
            .or_else(|| tok.strip_prefix("-mcpu="))
        {
            if let Some(a) = arch_from_token(val) {
                let lc = val.to_ascii_lowercase();
                if (lc.starts_with("armv8") || lc.starts_with("armv9"))
                    && !lc.starts_with("armv8-m")
                    && !lc.starts_with("armv8-r")
                    && arch != Some(Arch::ARM)
                {
                    arch = Some(Arch::ARM64);
                } else {
                    arch = Some(a);
                }
            }
        } else if matches!(tok, "-target" | "--target" | "-arch")
            && let Some(val) = next
        {
            if let Some(a) = arch_from_token(val) {
                arch = Some(a);
            }
            i += 1;
        } else if matches!(tok, "-mthumb" | "-marm") {
            arch = Some(Arch::ARM);
        } else if tok == "-m32" && matches!(arch, None | Some(Arch::X86_64 | Arch::X86_AND_X86_64))
        {
            arch = Some(Arch::X86);
        } else if tok == "-m64" && matches!(arch, None | Some(Arch::X86 | Arch::X86_AND_X86_64)) {
            arch = Some(Arch::X86_64);
        } else if tok == "-f"
            && assem == Some(Assembler::Nasm)
            && let Some(fmt) = next
        {
            let f = fmt.to_ascii_lowercase();
            if f.contains("64") {
                arch = Some(Arch::X86_64);
            } else if f.contains("32") || f == "elf" || f == "bin" {
                arch = Some(Arch::X86);
            }
            i += 1;
        } else if let Some(wa) = tok.strip_prefix("-Wa,") {
            for sub in wa.split(',') {
                if let Some(val) = sub.strip_prefix("-march=")
                    && let Some(a) = arch_from_token(val)
                {
                    arch = Some(a);
                } else if matches!(sub, "-mthumb" | "-marm") {
                    arch = Some(Arch::ARM);
                }
            }
        }
        i += 1;
    }

    (arch, assem)
}

fn unanimous_config<'a>(
    entries: impl Iterator<Item = &'a CompileCommand>,
) -> Option<(Option<Arch>, Option<Assembler>)> {
    let mut arch: Option<Arch> = None;
    let mut assem: Option<Assembler> = None;

    for entry in entries {
        let (a, asm) = infer_config_from_compile_cmd(entry);
        if let Some(a) = a {
            if arch.is_some_and(|prev| prev != a) {
                return None;
            }
            arch = Some(a);
        }
        if let Some(asm) = asm {
            assem = match assem {
                None => Some(asm),
                Some(prev) if prev == asm => Some(prev),
                Some(_) => None,
            };
        }
    }

    if arch.is_some() || assem.is_some_and(|a| a != Assembler::default()) {
        Some((arch, assem))
    } else {
        None
    }
}

/// Infers target `(Option<Arch>, Option<Assembler>)` for `req_path` from the
/// `compile_commands.json` / `compile_flags.txt` entries.
#[must_use]
pub fn infer_config_from_compile_db(
    req_path: &Path,
    compile_cmds: &CompilationDatabase,
) -> Option<(Option<Arch>, Option<Assembler>)> {
    if compile_cmds.is_empty() {
        return None;
    }

    // 1. Exact file match (prefer the latest matching entry if Bear recorded multiple builds)
    //    or `SourceFile::All` (`compile_flags.txt`)
    let mut exact_match: Option<(Option<Arch>, Option<Assembler>)> = None;
    for entry in compile_cmds {
        let matched = match entry.file {
            SourceFile::All => true,
            SourceFile::File(_) => resolve_compile_entry_path(entry).is_some_and(|p| p == req_path),
        };
        if matched {
            let res = infer_config_from_compile_cmd(entry);
            if res.0.is_some() || res.1.is_some_and(|a| a != Assembler::default()) {
                exact_match = Some(res);
            }
        }
    }
    if exact_match.is_some() {
        return exact_match;
    }

    // 2. Unlisted file in the same directory or unanimous workspace DB
    if let Some(parent) = req_path.parent() {
        let same_dir: Vec<&CompileCommand> = compile_cmds
            .iter()
            .filter(|e| {
                resolve_compile_entry_path(e)
                    .and_then(|p| p.parent().map(|d| d == parent))
                    .unwrap_or(false)
            })
            .collect();
        if !same_dir.is_empty()
            && let Some(res) = unanimous_config(same_dir.into_iter())
        {
            return Some(res);
        }
    }

    unanimous_config(compile_cmds.iter())
}
