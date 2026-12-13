//! Compilation database discovery, O(1) indexing, and toolchain probing.
//!
//! Parses `compile_commands.json` and `compile_flags.txt`, extracts full preprocessor
//! environments (`CompileEnv`), caches single-pass compiler probes (`ToolchainInfo`),
//! and infers target architecture and assembler settings.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    time::SystemTime,
};

use compile_commands::{CompilationDatabase, CompileArgs, CompileCommand, SourceFile};
use log::{info, warn};
use lsp_types::InitializeParams;

use super::config::get_project_root;
use crate::{Arch, Assembler, Config, ServerStore};

pub(crate) const NULL_DEVICE: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };

const DB_CANDIDATES: &[&str] = &[
    "compile_commands.json",
    "build/compile_commands.json",
    "compile_flags.txt",
    "build/compile_flags.txt",
];

// ---------------------------------------------------------------------------
// Command-line tokenization & CompileEnv extraction
// ---------------------------------------------------------------------------

/// Splits a shell-escaped `command` string from `compile_commands.json` into argv tokens.
#[must_use]
pub fn split_compile_command(cmd: &str) -> Vec<String> {
    shlex::split(cmd).unwrap_or_else(|| cmd.split_whitespace().map(str::to_string).collect())
}

/// Extracts `(has_executable, tokens)` from a `CompileCommand`.
#[must_use]
pub fn extract_cmd_tokens(cmd: &CompileCommand) -> (bool, Vec<String>) {
    match &cmd.arguments {
        Some(CompileArgs::Arguments(args)) => (true, args.clone()),
        Some(CompileArgs::Flags(flags)) => (false, flags.clone()),
        None => cmd
            .command
            .as_deref()
            .map_or((false, Vec::new()), |c| (true, split_compile_command(c))),
    }
}

/// Macro specification extracted from `-D` CLI flags or compiler `-dM` probes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacroSpec {
    pub name: String,
    pub params: Option<Vec<String>>,
    /// `Some("__VA_ARGS__")` for C99 `...`, or `Some(name)` for GNU `name...`.
    pub variadic_param: Option<String>,
    pub body: String,
}

/// A macro `-D` or `-U` directive extracted from compile flags in CLI order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliMacroOp {
    Define(MacroSpec),
    Undef(String),
}

/// Complete preprocessor environment extracted from a `CompileCommand` (and/or config overrides).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CompileEnv {
    pub compiler: Option<String>,
    pub directory: PathBuf,
    /// `-iquote <dir>` directories (searched for `"..."` includes only).
    pub quote_include_dirs: Vec<PathBuf>,
    /// `-I <dir>` directories.
    pub include_dirs: Vec<PathBuf>,
    /// `-isystem <dir>` directories.
    pub system_include_dirs: Vec<PathBuf>,
    /// `-idirafter <dir>` directories.
    pub after_include_dirs: Vec<PathBuf>,
    /// `-include <file>` / `-imacros <file>` forced pre-includes in CLI order.
    pub forced_includes: Vec<PathBuf>,
    /// `-D` / `-U` operations in exact CLI order.
    pub cli_macros: Vec<CliMacroOp>,
    /// `--sysroot` / `-isysroot` path.
    pub sysroot: Option<PathBuf>,
    /// `-nostdinc` / `-nostdinc++`.
    pub no_stdinc: bool,
    /// `-undef` (suppress compiler predefined macros).
    pub undef_builtins: bool,
    /// Target/arch/ABI flags relevant to predefined macros when probing the compiler.
    pub target_flags: Vec<String>,
}

pub(crate) fn resolve_rel_path(base_dir: &Path, raw: impl AsRef<Path>) -> PathBuf {
    let p = raw.as_ref();
    let joined = if p.is_absolute() || base_dir.as_os_str().is_empty() {
        p.to_path_buf()
    } else {
        base_dir.join(p)
    };
    dunce::canonicalize(&joined).unwrap_or(joined)
}

fn parse_macro_param_list(param_str: &str) -> (Vec<String>, Option<String>) {
    let mut params = Vec::new();
    let mut variadic_param = None;
    for part in param_str.split(',') {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        if p == "..." {
            variadic_param = Some("__VA_ARGS__".to_string());
        } else if let Some(named) = p.strip_suffix("...") {
            let trimmed = named.trim();
            variadic_param = Some(if trimmed.is_empty() {
                "__VA_ARGS__".to_string()
            } else {
                trimmed.to_string()
            });
        } else {
            params.push(p.to_string());
        }
    }
    (params, variadic_param)
}

/// Parses a `-D` specification (`NAME`, `NAME=VAL`, `NAME(a,b)=body`, `NAME(a,...)=body`).
pub(crate) fn parse_define_spec(spec: &str) -> Option<CliMacroOp> {
    let spec = spec.trim();
    if spec.is_empty() {
        return None;
    }

    let (lhs, body) = spec
        .find('=')
        .map_or_else(|| (spec, "1".to_string()), |eq| (&spec[..eq], spec[eq + 1..].to_string()));

    if let Some(lparen) = lhs.find('(')
        && lhs.ends_with(')')
    {
        let name = lhs[..lparen].trim();
        if name.is_empty() {
            return None;
        }
        let (params, variadic_param) = parse_macro_param_list(&lhs[lparen + 1..lhs.len() - 1]);
        return Some(CliMacroOp::Define(MacroSpec {
            name: name.to_string(),
            params: Some(params),
            variadic_param,
            body,
        }));
    }

    let name = lhs.trim();
    if name.is_empty() {
        return None;
    }
    Some(CliMacroOp::Define(MacroSpec {
        name: name.to_string(),
        params: None,
        variadic_param: None,
        body,
    }))
}

pub(crate) fn exe_stem_lower(exe: &str) -> String {
    let base = Path::new(exe)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(exe)
        .to_ascii_lowercase();
    base.strip_suffix(".exe").unwrap_or(&base).to_string()
}

fn is_wrapper_exe(tok: &str, base: &str) -> bool {
    (!tok.starts_with('-') && tok.contains('='))
        || matches!(base, "ccache" | "sccache" | "distcc" | "icecc" | "env" | "time")
}

pub(crate) fn is_c_driver_stem(base: &str) -> bool {
    base.contains("gcc")
        || base.contains("g++")
        || base.contains("clang")
        || base == "cc"
        || base == "cpp"
        || base.ends_with("-cc")
        || base.ends_with("-cpp")
}

fn take_flag_val<'a>(flat: &'a [String], j: &mut usize, flags: &[&str]) -> Option<&'a str> {
    let tok = flat[*j].as_str();
    for &flag in flags {
        if tok == flag {
            if let Some(next) = flat.get(*j + 1) {
                *j += 2;
                return Some(next.as_str());
            }
            return None;
        }
        if let Some(val) = tok.strip_prefix(flag)
            && !val.is_empty()
        {
            *j += 1;
            return Some(val);
        }
    }
    None
}

impl CompileEnv {
    /// Extracts a complete `CompileEnv` from a `CompileCommand` entry.
    #[must_use]
    pub fn from_command(cmd: &CompileCommand) -> Self {
        let (has_exe, tokens) = extract_cmd_tokens(cmd);
        let dir = if cmd.directory.as_os_str().is_empty() {
            PathBuf::new()
        } else {
            dunce::canonicalize(&cmd.directory).unwrap_or_else(|_| cmd.directory.clone())
        };
        Self::from_tokens(&dir, has_exe, &tokens)
    }

    /// Extracts a `CompileEnv` from a base directory and argv/flags slice.
    #[must_use]
    pub fn from_tokens(dir: &Path, has_exe: bool, tokens: &[String]) -> Self {
        let mut env = Self {
            directory: dir.to_path_buf(),
            ..Default::default()
        };

        let mut i = 0;
        if has_exe {
            while i < tokens.len() {
                let tok = tokens[i].trim();
                let base = exe_stem_lower(tok);
                if is_wrapper_exe(tok, &base) {
                    i += 1;
                    continue;
                }
                env.compiler = Some(tok.to_string());
                i += 1;
                break;
            }
        }

        // Flatten `-Wp,...` preprocessor pass-through flags inline while scanning
        let mut flat: Vec<String> = Vec::with_capacity(tokens.len().saturating_sub(i));
        for tok in &tokens[i..] {
            if let Some(wp) = tok.strip_prefix("-Wp,") {
                for sub in wp.split(',') {
                    if !sub.is_empty() {
                        flat.push(sub.to_string());
                    }
                }
            } else {
                flat.push(tok.clone());
            }
        }

        let mut j = 0;
        while j < flat.len() {
            if let Some(val) = take_flag_val(&flat, &mut j, &["-I"]) {
                env.include_dirs.push(resolve_rel_path(dir, val));
                continue;
            }
            if let Some(val) = take_flag_val(&flat, &mut j, &["-iquote"]) {
                env.quote_include_dirs.push(resolve_rel_path(dir, val));
                continue;
            }
            if let Some(val) = take_flag_val(&flat, &mut j, &["-isystem"]) {
                env.system_include_dirs.push(resolve_rel_path(dir, val));
                continue;
            }
            if let Some(val) = take_flag_val(&flat, &mut j, &["-idirafter"]) {
                env.after_include_dirs.push(resolve_rel_path(dir, val));
                continue;
            }
            if let Some(val) = take_flag_val(&flat, &mut j, &["-include", "-imacros"]) {
                env.forced_includes.push(resolve_rel_path(dir, val));
                continue;
            }
            if let Some(val) = take_flag_val(&flat, &mut j, &["-D"]) {
                if let Some(op) = parse_define_spec(val) {
                    env.cli_macros.push(op);
                }
                continue;
            }
            if let Some(val) = take_flag_val(&flat, &mut j, &["-U"]) {
                env.cli_macros.push(CliMacroOp::Undef(val.to_string()));
                continue;
            }

            let tok = flat[j].as_str();
            let next = flat.get(j + 1).map(String::as_str);
            if let Some(val) = tok.strip_prefix("--sysroot=") {
                env.sysroot = Some(resolve_rel_path(dir, val));
            } else if matches!(tok, "--sysroot" | "-isysroot")
                && let Some(val) = next
            {
                env.sysroot = Some(resolve_rel_path(dir, val));
                j += 2;
                continue;
            } else if matches!(tok, "-nostdinc" | "-nostdinc++") {
                env.no_stdinc = true;
            } else if tok == "-undef" {
                env.undef_builtins = true;
            } else if matches!(tok, "-target" | "--target" | "-arch")
                && let Some(val) = next
            {
                env.target_flags.push(tok.to_string());
                env.target_flags.push(val.to_string());
                j += 2;
                continue;
            } else if is_target_macro_flag(tok) {
                env.target_flags.push(tok.to_string());
            }

            j += 1;
        }

        env
    }

    /// Builds a `CompileEnv` for `uri`, combining `Config` overrides with the best
    /// matching entry from `db`.
    #[must_use]
    pub fn for_request(config: &Config, req_path: &Path, db: &IndexedCompileDb) -> Self {
        let mut env = db
            .best_entry(req_path)
            .map_or_default(Self::from_command);

        if let Some(compiler) = config.get_compiler() {
            env.compiler = Some(compiler.to_string());
        }
        if let Some(flags) = config.get_compile_flags_txt() {
            let dir = req_path.parent().unwrap_or_else(|| Path::new(""));
            let mut override_env = Self::from_tokens(dir, false, flags);
            override_env.compiler = env.compiler;
            return override_env;
        }
        env
    }
}

fn is_target_macro_flag(tok: &str) -> bool {
    tok.starts_with("--target=")
        || tok.starts_with("-march=")
        || tok.starts_with("-mabi=")
        || tok.starts_with("-mcpu=")
        || tok.starts_with("-mtune=")
        || tok.starts_with("-mcmodel=")
        || tok.starts_with("-mfpu=")
        || tok.starts_with("-mfloat-abi=")
        || tok.starts_with("-std=")
        || tok.starts_with("-O")
        || matches!(
            tok,
            "-m32"
                | "-m64"
                | "-mthumb"
                | "-marm"
                | "-mbig-endian"
                | "-mlittle-endian"
                | "-msoft-float"
                | "-mhard-float"
                | "-fpic"
                | "-fPIC"
                | "-fpie"
                | "-fPIE"
                | "-fno-pic"
                | "-fno-pie"
        )
}

// ---------------------------------------------------------------------------
// Cached toolchain probing (`compiler -E -dM -v -x assembler-with-cpp`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Hash, PartialEq, Eq)]
pub struct ToolchainKey {
    pub compiler: String,
    pub target_flags: Vec<String>,
    pub sysroot: Option<PathBuf>,
    pub no_stdinc: bool,
    pub undef_builtins: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ToolchainInfo {
    pub system_include_dirs: Vec<PathBuf>,
    pub builtin_macros: Vec<MacroSpec>,
}

/// Probes the compiler in `env` once per unique `ToolchainKey`.
///
/// Extracts predefined macros and system include directories, falling back to
/// architecture-derived macros when no C-compatible compiler is configured or installed.
#[must_use]
pub fn probe_toolchain(
    env: &CompileEnv,
    cfg: &Config,
    cache: &mut HashMap<ToolchainKey, Arc<ToolchainInfo>>,
) -> Arc<ToolchainInfo> {
    if let Some(ref compiler) = env.compiler
        && is_c_driver_stem(&exe_stem_lower(compiler))
    {
        let key = ToolchainKey {
            compiler: compiler.clone(),
            target_flags: env.target_flags.clone(),
            sysroot: env.sysroot.clone(),
            no_stdinc: env.no_stdinc,
            undef_builtins: env.undef_builtins,
        };

        if let Some(hit) = cache.get(&key) {
            return Arc::clone(hit);
        }

        let probed = run_compiler_probe(&key).unwrap_or_else(|| fallback_toolchain_info(cfg, env));
        let arc = Arc::new(probed);
        cache.insert(key, Arc::clone(&arc));
        return arc;
    }

    Arc::new(fallback_toolchain_info(cfg, env))
}

fn run_compiler_probe(key: &ToolchainKey) -> Option<ToolchainInfo> {
    let mut cmd = Command::new(&key.compiler);
    cmd.args(&key.target_flags);
    if let Some(ref sysroot) = key.sysroot {
        cmd.arg(format!("--sysroot={}", sysroot.display()));
    }
    if key.no_stdinc {
        cmd.arg("-nostdinc");
    }
    if key.undef_builtins {
        cmd.arg("-undef");
    }
    cmd.args(["-E", "-dM", "-v", "-x", "assembler-with-cpp", NULL_DEVICE])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let output = cmd.output().ok()?;
    if !output.status.success() {
        return None;
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    let builtin_macros = parse_dm_defines(&stdout);
    let system_include_dirs = parse_search_dirs(&stderr);

    info!(
        "Probed toolchain `{}` ({} builtin macros, {} system include dirs)",
        key.compiler,
        builtin_macros.len(),
        system_include_dirs.len()
    );

    Some(ToolchainInfo {
        system_include_dirs,
        builtin_macros,
    })
}

fn parse_dm_defines(stdout: &str) -> Vec<MacroSpec> {
    let mut macros = Vec::new();
    for line in stdout.lines() {
        let Some(rest) = line.strip_prefix("#define ") else {
            continue;
        };
        let rest = rest.trim_start();
        let name_end = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$'))
            .unwrap_or(rest.len());
        if name_end == 0 {
            continue;
        }
        let name = rest[..name_end].to_string();
        let after_name = &rest[name_end..];

        let (params, variadic_param, body) = if let Some(after_lparen) = after_name.strip_prefix('(')
            && let Some(rparen) = after_lparen.find(')')
        {
            let (ps, va) = parse_macro_param_list(&after_lparen[..rparen]);
            (Some(ps), va, after_lparen[rparen + 1..].trim().to_string())
        } else {
            (None, None, after_name.trim().to_string())
        };
        macros.push(MacroSpec {
            name,
            params,
            variadic_param,
            body,
        });
    }
    macros
}

fn parse_search_dirs(stderr: &str) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut seen = HashSet::new();
    let mut in_list = false;

    for line in stderr.lines() {
        if line.contains("#include \"...\" search starts here:")
            || line.contains("#include <...> search starts here:")
        {
            in_list = true;
            continue;
        }
        if line.contains("End of search list.") {
            in_list = false;
            continue;
        }
        if in_list {
            let trimmed = line.trim();
            if let Ok(canon) = dunce::canonicalize(trimmed)
                && seen.insert(canon.clone())
            {
                dirs.push(canon);
            }
        }
    }
    dirs
}

fn fallback_toolchain_info(cfg: &Config, env: &CompileEnv) -> ToolchainInfo {
    if env.undef_builtins {
        return ToolchainInfo::default();
    }
    let mut macros = Vec::new();
    let mut add = |name: &str, body: &str| {
        macros.push(MacroSpec {
            name: name.to_string(),
            params: None,
            variadic_param: None,
            body: body.to_string(),
        });
    };

    add("__ASSEMBLER__", "1");

    // Inspect target flags (e.g. `-march=rv32im_zicsr`, `-m32`, `-m64`) for precise fallbacks
    let last_march = env
        .target_flags
        .iter()
        .rev()
        .find_map(|f| f.strip_prefix("-march="))
        .map(str::to_ascii_lowercase);
    let last_x86_mode = env
        .target_flags
        .iter()
        .rev()
        .find(|f| matches!(f.as_str(), "-m32" | "-m64"))
        .map(String::as_str);

    match cfg.instruction_set {
        Arch::RISCV => {
            add("__riscv", "1");
            let xlen = match last_march.as_deref() {
                Some(m) if m.starts_with("rv32") => "32",
                Some(m) if m.starts_with("rv64") => "64",
                _ => "64",
            };
            add("__riscv_xlen", xlen);
            if let Some(ref m) = last_march {
                if m.starts_with("rv32e") || m.starts_with("rv64e") {
                    add("__riscv_e", "1");
                }
                if m.contains('c') {
                    add("__riscv_compressed", "1");
                }
            }
        }
        Arch::X86_64 => {
            add("__x86_64__", "1");
            add("__amd64__", "1");
        }
        Arch::X86 => {
            add("__i386__", "1");
        }
        Arch::X86_AND_X86_64 => {
            if last_x86_mode == Some("-m32") {
                add("__i386__", "1");
            } else {
                add("__x86_64__", "1");
                add("__amd64__", "1");
            }
        }
        Arch::ARM64 => {
            add("__aarch64__", "1");
        }
        Arch::ARM => {
            add("__arm__", "1");
            if env.target_flags.iter().any(|f| f == "-mthumb") {
                add("__thumb__", "1");
            }
        }
        Arch::Avr => {
            add("__AVR__", "1");
        }
    }

    ToolchainInfo {
        system_include_dirs: Vec::new(),
        builtin_macros: macros,
    }
}

// ---------------------------------------------------------------------------
// Indexed compilation database & cached discovery
// ---------------------------------------------------------------------------

/// Pre-indexed compilation database providing O(1) exact and directory lookups
/// without per-request filesystem canonicalization or cloning.
#[derive(Debug, Default)]
pub struct IndexedCompileDb {
    pub commands: CompilationDatabase,
    exact: HashMap<PathBuf, Vec<usize>>,
    by_dir: HashMap<PathBuf, Vec<usize>>,
    /// Pre-filtered assembly entries (`path`, `index`) for clangd-style same-language fallback.
    asm_entries: Vec<(PathBuf, usize)>,
    wildcard: Vec<usize>,
    unanimous: Option<(Option<Arch>, Option<Assembler>)>,
}

fn is_asm_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "s" | "asm" | "inc"))
}

fn common_dir_depth(a: &Path, b: &Path) -> usize {
    let a_dir = a.parent().unwrap_or_else(|| Path::new(""));
    let b_dir = b.parent().unwrap_or_else(|| Path::new(""));
    a_dir
        .components()
        .zip(b_dir.components())
        .take_while(|(x, y)| x == y)
        .count()
}

impl IndexedCompileDb {
    #[must_use]
    pub fn from_commands(commands: CompilationDatabase) -> Self {
        let mut exact: HashMap<PathBuf, Vec<usize>> = HashMap::new();
        let mut by_dir: HashMap<PathBuf, Vec<usize>> = HashMap::new();
        let mut asm_entries: Vec<(PathBuf, usize)> = Vec::new();
        let mut wildcard = Vec::new();

        for (idx, entry) in commands.iter().enumerate() {
            match entry.file {
                SourceFile::All => wildcard.push(idx),
                SourceFile::File(_) => {
                    if let Some(resolved) = resolve_compile_entry_path(entry) {
                        if let Some(parent) = resolved.parent() {
                            by_dir.entry(parent.to_path_buf()).or_default().push(idx);
                        }
                        if is_asm_path(&resolved) {
                            asm_entries.push((resolved.clone(), idx));
                        }
                        exact.entry(resolved).or_default().push(idx);
                    }
                }
            }
        }

        let unanimous = unanimous_config(commands.iter());
        Self {
            commands,
            exact,
            by_dir,
            asm_entries,
            wildcard,
            unanimous,
        }
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.commands.is_empty()
    }

    #[must_use]
    pub fn has_exact_match(&self, req_path: &Path) -> bool {
        !self.wildcard.is_empty() || self.exact.contains_key(req_path)
    }

    /// Returns all entries matching `req_path` (exact path matches plus wildcard `compile_flags.txt`).
    #[must_use]
    pub fn matching_entries(&self, req_path: &Path) -> Vec<&CompileCommand> {
        let mut out = Vec::new();
        if let Some(indices) = self.exact.get(req_path) {
            out.extend(indices.iter().map(|&i| &self.commands[i]));
        }
        out.extend(self.wildcard.iter().map(|&i| &self.commands[i]));
        out
    }

    /// Returns the best `CompileCommand` for `req_path` (clangd-style):
    /// 1. Exact file match (latest)
    /// 2. Wildcard `compile_flags.txt`
    /// 3. Nearest assembly entry (`.S`/`.s`/`.asm`) by longest shared directory prefix
    /// 4. Same-directory sibling or latest entry in the database
    #[must_use]
    pub fn best_entry(&self, req_path: &Path) -> Option<&CompileCommand> {
        if let Some(indices) = self.exact.get(req_path)
            && let Some(&last) = indices.last()
        {
            return Some(&self.commands[last]);
        }
        if let Some(&idx) = self.wildcard.last() {
            return Some(&self.commands[idx]);
        }
        if let Some(&(_, idx)) = self
            .asm_entries
            .iter()
            .max_by_key(|(path, idx)| (common_dir_depth(path, req_path), *idx))
        {
            return Some(&self.commands[idx]);
        }
        if let Some(parent) = req_path.parent()
            && let Some(indices) = self.by_dir.get(parent)
            && let Some(&last) = indices.last()
        {
            return Some(&self.commands[last]);
        }
        self.commands.last()
    }

    /// Infers target `(Option<Arch>, Option<Assembler>)` for `req_path` in O(1).
    #[must_use]
    pub fn infer_config(&self, req_path: &Path) -> Option<(Option<Arch>, Option<Assembler>)> {
        let mut exact_match = None;
        for entry in self.matching_entries(req_path) {
            let res = infer_config_from_compile_cmd(entry);
            if is_informative_config(res) {
                exact_match = Some(res);
            }
        }
        if exact_match.is_some() {
            return exact_match;
        }

        if let Some(parent) = req_path.parent()
            && let Some(indices) = self.by_dir.get(parent)
            && let Some(res) = unanimous_config(indices.iter().map(|&i| &self.commands[i]))
        {
            return Some(res);
        }

        self.unanimous
    }
}

/// Attempts to find either `compile_commands.json` or `compile_flags.txt` in the project's
/// root or `build/` directory.
#[must_use]
pub fn get_compile_cmds_from_file(params: &InitializeParams) -> Option<IndexedCompileDb> {
    let root = get_project_root(params)?;
    DB_CANDIDATES
        .iter()
        .find_map(|rel| load_compilation_db_file(&root.join(rel)))
        .map(IndexedCompileDb::from_commands)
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

fn load_cached_db(db_path: &Path, store: &mut ServerStore) -> Option<Arc<IndexedCompileDb>> {
    let stamp = file_stamp(db_path)?;

    if let Some((cached_stamp, cached_db)) = store.compile_db_cache.get(db_path)
        && *cached_stamp == stamp
    {
        return Some(Arc::clone(cached_db));
    }

    let raw = load_compilation_db_file(db_path)?;
    let indexed = Arc::new(IndexedCompileDb::from_commands(raw));
    info!(
        "Loaded compilation database from {} ({} entries)",
        db_path.display(),
        indexed.commands.len()
    );
    store
        .compile_db_cache
        .insert(db_path.to_path_buf(), (stamp, Arc::clone(&indexed)));
    Some(indexed)
}

/// Finds the most relevant `IndexedCompileDb` for `req_path` by checking the startup workspace
/// database and walking ancestor directories for `compile_commands.json` / `compile_flags.txt`.
#[must_use]
pub fn get_compile_db_for_path(
    req_path: &Path,
    store: &mut ServerStore,
) -> Arc<IndexedCompileDb> {
    if store.compile_db.has_exact_match(req_path) {
        return Arc::clone(&store.compile_db);
    }

    let mut nearest_db: Option<Arc<IndexedCompileDb>> = None;
    for dir in req_path.ancestors().skip(1) {
        for rel in DB_CANDIDATES {
            let db_path = dir.join(rel);
            if !db_path.is_file() {
                continue;
            }
            if let Some(db) = load_cached_db(&db_path, store) {
                if db.has_exact_match(req_path) {
                    return db;
                }
                if nearest_db.is_none() {
                    nearest_db = Some(db);
                }
            }
        }
    }

    nearest_db.unwrap_or_else(|| Arc::clone(&store.compile_db))
}

/// Returns the compile command(s) for diagnostics on `request_path`, honoring `.asm-lsp.toml`
/// overrides (`compiler` / `compile_flags_txt`) before falling back to `db`.
#[must_use]
pub fn get_compile_cmd_for_req(
    cfg: &Config,
    request_path: &Path,
    db: &IndexedCompileDb,
) -> CompilationDatabase {
    match (cfg.get_compiler(), cfg.get_compile_flags_txt()) {
        (Some(compiler), flags_opt) => {
            let mut args = vec![compiler.to_owned()];
            if let Some(flags) = flags_opt {
                args.extend(flags.iter().cloned());
            } else if let Some(&idx) = db.wildcard.last()
                && let Some(CompileArgs::Flags(flags)) = &db.commands[idx].arguments
            {
                args.extend(flags.iter().cloned());
            }
            args.push(request_path.to_string_lossy().into_owned());
            vec![CompileCommand {
                file: SourceFile::File(request_path.to_path_buf()),
                directory: PathBuf::new(),
                arguments: Some(CompileArgs::Arguments(args)),
                command: None,
                output: None,
            }]
        }
        (None, Some(flags)) => vec![CompileCommand {
            file: SourceFile::File(request_path.to_path_buf()),
            directory: PathBuf::new(),
            arguments: Some(CompileArgs::Flags(flags.to_vec())),
            command: None,
            output: None,
        }],
        (None, None) => {
            let exact: CompilationDatabase = db
                .matching_entries(request_path)
                .into_iter()
                .cloned()
                .collect();
            if !exact.is_empty() {
                exact
            } else if let Some(donor) = db.best_entry(request_path) {
                vec![transfer_compile_cmd(donor, request_path)]
            } else {
                Vec::new()
            }
        }
    }
}

/// Transfers a nearby `CompileCommand` entry to an unlisted source file (clangd-style
/// interpolation): rewrites the source path argument and drops C-only flags when
/// transferring from a C/C++ entry.
fn transfer_compile_cmd(donor: &CompileCommand, target_path: &Path) -> CompileCommand {
    let donor_path = resolve_compile_entry_path(donor);
    let from_non_asm = donor_path.as_deref().is_some_and(|p| !is_asm_path(p));
    let (has_exe, tokens) = extract_cmd_tokens(donor);
    let target_str = target_path.to_string_lossy().into_owned();

    let mut out = Vec::with_capacity(tokens.len() + 2);
    let mut replaced_source = false;
    let mut i = 0;

    while i < tokens.len() {
        let tok = &tokens[i];
        if from_non_asm {
            if tok.starts_with("-std=") || tok.starts_with("-x") && tok.len() > 2 {
                i += 1;
                continue;
            }
            if tok == "-x" && i + 1 < tokens.len() {
                i += 2;
                continue;
            }
        }
        if let Some(ref dp) = donor_path
            && !tok.starts_with('-')
            && !replaced_source
            && resolve_rel_path(&donor.directory, tok) == *dp
        {
            out.push(target_str.clone());
            replaced_source = true;
            i += 1;
            continue;
        }
        out.push(tok.clone());
        i += 1;
    }

    if from_non_asm && has_exe && !out.is_empty() {
        out.insert(1, "-xassembler-with-cpp".to_string());
    }
    if has_exe && !replaced_source {
        out.push(target_str);
    }

    CompileCommand {
        directory: donor.directory.clone(),
        file: SourceFile::File(target_path.to_path_buf()),
        arguments: Some(if has_exe {
            CompileArgs::Arguments(out)
        } else {
            CompileArgs::Flags(out)
        }),
        command: None,
        output: None,
    }
}

/// Resolves the path of a `CompileCommand`'s `file` relative to its `directory` when needed.
#[must_use]
pub fn resolve_compile_entry_path(entry: &CompileCommand) -> Option<PathBuf> {
    let SourceFile::File(ref file) = entry.file else {
        return None;
    };
    Some(resolve_rel_path(&entry.directory, file))
}

// ---------------------------------------------------------------------------
// Architecture & assembler inference
// ---------------------------------------------------------------------------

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

/// Infers target `(Option<Arch>, Option<Assembler>)` from a single `CompileCommand` entry.
#[must_use]
pub fn infer_config_from_compile_cmd(cmd: &CompileCommand) -> (Option<Arch>, Option<Assembler>) {
    let (has_exe, tokens) = extract_cmd_tokens(cmd);
    if tokens.is_empty() {
        return (None, None);
    }

    let mut arch: Option<Arch> = None;
    let mut assem: Option<Assembler> = None;
    let mut i = 0;

    if has_exe {
        while i < tokens.len() {
            let tok = &tokens[i];
            let base = exe_stem_lower(tok);
            if is_wrapper_exe(tok, &base) {
                i += 1;
                continue;
            }
            assem = match base.as_str() {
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
                b if is_c_driver_stem(b) || b == "as" || b.ends_with("-as") => Some(Assembler::Gas),
                _ => None,
            };
            arch = arch.or_else(|| arch_from_token(&base));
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

fn is_informative_config((arch, assem): (Option<Arch>, Option<Assembler>)) -> bool {
    arch.is_some() || assem.is_some_and(|a| a != Assembler::default())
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

    is_informative_config((arch, assem)).then_some((arch, assem))
}

/// File stamp `(mtime, byte_len)` for cache validation.
pub type FileStamp = (Option<SystemTime>, u64);

pub(crate) fn file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok(), meta.len()))
}
