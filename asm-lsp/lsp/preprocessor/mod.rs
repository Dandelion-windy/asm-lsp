//! Complete C preprocessor engine for assembly files (`-x assembler-with-cpp`).
//!
//! Supports `#include`/`#include_next`, `#define`/`#undef`, `#if`/`#elif`/`#ifdef`/`#ifndef`,
//! variadic macros, `#` stringification, `##` token pasting, higher-order rescanning,
//! include guards / `#pragma once`, and exact source provenance for clangd-style LSP features.

pub mod expander;
pub mod expr;
pub mod lexer;

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use lsp_types::{Position, Range};

use self::{
    expander::{ExpToken, ExpandCtx, expand_tokens, expand_tokens_single_line},
    expr::{ConstVal, ExprTok, eval_pp_expr},
    lexer::{
        DialectComments, LexedFile, LogicalLine, PPToken, PPTokenKind, lex_file,
        lex_file_with_index, lex_snippet,
    },
};
use super::{
    TextIndex,
    compile_db::{CliMacroOp, CompileEnv, FileStamp, MacroSpec, ToolchainInfo, file_stamp},
    hit_at_position, pos_in_range_inclusive,
};
use crate::Config;

const MAX_INCLUDE_DEPTH: usize = 64;

/// Cache of lexed header files keyed by canonical path and `(mtime, byte_len)`.
pub type HeaderCache = HashMap<PathBuf, (FileStamp, Arc<LexedFile>)>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MacroId(pub usize);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MacroOrigin {
    /// Defined in the currently open document.
    CurrentFile,
    /// Defined in an included header file (`path`, 0-based `line`).
    Header { path: PathBuf, line: u32 },
    /// Defined via `-D` on the compile command line.
    CommandLine,
    /// Compiler / architecture built-in predefined macro.
    Builtin,
}

#[derive(Debug, Clone)]
pub struct MacroDef {
    pub id: MacroId,
    pub name: Arc<str>,
    /// `None` = object-like macro; `Some(params)` = function-like macro formal parameter names.
    pub params: Option<Vec<Arc<str>>>,
    /// `Some("__VA_ARGS__")` for C99 `...`, or `Some(name)` for GNU `name...`.
    pub variadic_param: Option<Arc<str>>,
    pub body: Vec<PPToken>,
    /// Full `#define ...` source snippet for clangd-style hover.
    pub definition_text: String,
    /// Concise single-line body preview for completion details & symbols.
    pub body_preview: String,
    pub origin: MacroOrigin,
    /// UTF-16 range of the macro name in its defining file (`None` for CLI/builtin).
    pub name_range: Option<Range>,
    /// Full UTF-16 range of the `#define` directive in its defining file.
    pub full_range: Option<Range>,
    /// 0-based line in the main file where this macro became active.
    pub active_from_line: u32,
    /// 0-based line in the main file where this macro was `#undef`'d or redefined.
    pub active_until_line: Option<u32>,
}

impl MacroDef {
    /// Returns formatted formal parameter labels (including `...` or GNU `name...`),
    /// or `None` for object-like macros.
    #[must_use]
    pub fn param_labels(&self) -> Option<Vec<String>> {
        let params = self.params.as_ref()?;
        let mut parts: Vec<String> = params.iter().map(ToString::to_string).collect();
        if let Some(ref va) = self.variadic_param {
            if va.as_ref() == "__VA_ARGS__" {
                parts.push("...".to_string());
            } else {
                parts.push(format!("{va}..."));
            }
        }
        Some(parts)
    }

    /// Formats the function-like parameter signature, e.g. `"(c, f)"` or `"(fmt, ...)"`.
    #[must_use]
    pub fn signature_suffix(&self) -> Option<String> {
        Some(format!("({})", self.param_labels()?.join(", ")))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MacroRefKind {
    /// Macro expanded in code, `#if`, `#elif`, or `#include`.
    Invocation,
    /// Macro passed by name as an argument to another macro (e.g. `REGS`, `PUSH` in `MAP(REGS, PUSH)`).
    ArgumentRef,
    /// Macro checked in `#ifdef`, `#ifndef`, `#elifdef`, `#elifndef`, or `defined(...)`.
    Condition,
    /// Macro referenced inside another `#define` body.
    InDefineBody,
    /// Target of `#undef`.
    Undef,
}

#[derive(Debug, Clone)]
pub struct MacroRef {
    pub macro_id: MacroId,
    /// Exact UTF-16 range of the macro identifier in the main file.
    pub range: Range,
    pub kind: MacroRefKind,
    /// Exact expanded output at this invocation site (for clangd-style hover).
    pub expanded_text: Option<String>,
    /// Evaluated integer value when the expansion is a pure constant expression.
    pub const_value: Option<ConstVal>,
}

#[derive(Debug, Clone)]
pub struct IncludeDirective {
    /// UTF-16 range of the `"path"` or `<path>` token in the main file.
    pub path_range: Range,
    /// Header path without surrounding quotes / angle brackets.
    pub raw_path: String,
    pub resolved: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InactiveRange {
    pub start_line: u32,
    pub end_line: u32,
}

#[derive(Debug, Clone)]
pub struct ExpandedLine {
    /// 0-based starting physical line in the main file.
    pub source_line: u32,
    pub tokens: Vec<ExpToken>,
}

/// Ordered include search directories derived from `CompileEnv` and `ToolchainInfo`.
#[derive(Debug, Clone, Default)]
pub struct IncludeSearchPaths {
    pub quote_dirs: Vec<PathBuf>,
    pub include_dirs: Vec<PathBuf>,
    pub system_dirs: Vec<PathBuf>,
    pub after_dirs: Vec<PathBuf>,
}

impl IncludeSearchPaths {
    #[must_use]
    pub fn from_env(env: &CompileEnv, toolchain: &ToolchainInfo) -> Self {
        let mut system_dirs = env.system_include_dirs.clone();
        if !env.no_stdinc {
            for d in &toolchain.system_include_dirs {
                if !system_dirs.contains(d) {
                    system_dirs.push(d.clone());
                }
            }
        }
        Self {
            quote_dirs: env.quote_include_dirs.clone(),
            include_dirs: env.include_dirs.clone(),
            system_dirs,
            after_dirs: env.after_include_dirs.clone(),
        }
    }

    fn search_dirs<'a>(&'a self, is_angled: bool, current_file: Option<&'a Path>) -> Vec<&'a Path> {
        let mut dirs = Vec::new();
        if !is_angled {
            if let Some(dir) = current_file.and_then(Path::parent) {
                dirs.push(dir);
            }
            dirs.extend(self.quote_dirs.iter().map(PathBuf::as_path));
        }
        dirs.extend(self.include_dirs.iter().map(PathBuf::as_path));
        dirs.extend(self.system_dirs.iter().map(PathBuf::as_path));
        dirs.extend(self.after_dirs.iter().map(PathBuf::as_path));
        dirs
    }

    /// Resolves `#include` / `#include_next` following GCC/Clang search order.
    #[must_use]
    pub fn resolve(
        &self,
        raw_path: &str,
        is_angled: bool,
        is_next: bool,
        current_file: Option<&Path>,
    ) -> Option<PathBuf> {
        let rel = Path::new(raw_path);
        if rel.is_absolute() {
            return rel
                .is_file()
                .then(|| dunce::canonicalize(rel).unwrap_or_else(|_| rel.to_path_buf()));
        }

        let current_dir = current_file.and_then(Path::parent);
        let search = self.search_dirs(is_angled, current_file);
        let start_idx = if is_next {
            current_dir
                .and_then(|cur| search.iter().position(|&d| d == cur))
                .map_or(0, |idx| idx + 1)
        } else {
            0
        };

        for dir in &search[start_idx..] {
            let candidate = dir.join(rel);
            if candidate.is_file() {
                return Some(dunce::canonicalize(&candidate).unwrap_or(candidate));
            }
        }
        None
    }

    /// Returns all directories searched for `#include` completion (`"..."` vs `<...>`).
    #[must_use]
    pub fn completion_dirs(&self, is_angled: bool, current_file: Option<&Path>) -> Vec<PathBuf> {
        let mut seen = HashSet::new();
        self.search_dirs(is_angled, current_file)
            .into_iter()
            .filter(|p| p.is_dir() && seen.insert(*p))
            .map(Path::to_path_buf)
            .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MacroHit {
    Def(MacroId),
    Ref(usize),
}

/// Complete preprocessing result for a single open document.
#[derive(Debug, Default)]
pub struct PreprocessedDoc {
    pub macros: Vec<MacroDef>,
    pub refs: Vec<MacroRef>,
    pub includes: Vec<IncludeDirective>,
    pub inactive_ranges: Vec<InactiveRange>,
    pub expanded_lines: Vec<ExpandedLine>,
    pub include_paths: IncludeSearchPaths,
    /// Cached line-offset and UTF-16 index for the main document.
    pub line_index: TextIndex,
    /// Canonical header paths and their `(mtime, len)` stamps read during preprocessing.
    pub header_deps: Vec<(PathBuf, FileStamp)>,
}

impl PreprocessedDoc {
    /// Checks whether every included header dependency still has the same `(mtime, len)` on disk.
    #[must_use]
    pub fn headers_unchanged(&self) -> bool {
        self.header_deps
            .iter()
            .all(|(path, stamp)| file_stamp(path).is_some_and(|cur| cur == *stamp))
    }

    /// Returns true if 0-based `line` lies inside an inactive `#if` / `#ifdef` branch.
    #[must_use]
    pub fn is_line_inactive(&self, line: u32) -> bool {
        self.inactive_ranges
            .iter()
            .any(|r| line >= r.start_line && line <= r.end_line)
    }

    /// Converts inactive `#if`/`#ifdef` line spans into exact UTF-16 LSP ranges.
    #[must_use]
    pub fn inactive_region_ranges(&self, text: &str) -> Vec<Range> {
        self.inactive_ranges
            .iter()
            .map(|r| Range {
                start: Position {
                    line: r.start_line,
                    character: 0,
                },
                end: self.line_index.line_end_position(text, r.end_line),
            })
            .collect()
    }

    #[must_use]
    pub fn macro_id_of(&self, hit: MacroHit) -> MacroId {
        match hit {
            MacroHit::Def(id) => id,
            MacroHit::Ref(idx) => self.refs[idx].macro_id,
        }
    }

    /// Finds a `#define` name or macro reference covering `pos` in the main file.
    #[must_use]
    pub fn macro_hit_at(&self, pos: Position) -> Option<MacroHit> {
        let defs = self
            .macros
            .iter()
            .filter(|m| m.origin == MacroOrigin::CurrentFile)
            .filter_map(|m| m.name_range.map(|r| (r, MacroHit::Def(m.id))));
        let refs = self
            .refs
            .iter()
            .enumerate()
            .map(|(i, r)| (r.range, MacroHit::Ref(i)));
        hit_at_position(pos, defs.chain(refs))
    }

    /// Finds an `#include` header path covering `pos`.
    #[must_use]
    pub fn include_at(&self, pos: Position) -> Option<&IncludeDirective> {
        self.includes
            .iter()
            .find(|inc| pos_in_range_inclusive(pos, inc.path_range))
    }

    /// Returns all macros currently active at `line` (0-based), deduplicated by name
    /// (keeping the latest active definition).
    #[must_use]
    pub fn active_macros_at_line(&self, line: u32) -> Vec<&MacroDef> {
        let mut by_name: HashMap<&str, &MacroDef> = HashMap::new();
        for m in &self.macros {
            if m.active_from_line <= line && m.active_until_line.is_none_or(|u| u > line) {
                by_name.insert(m.name.as_ref(), m);
            }
        }
        by_name.into_values().collect()
    }

    /// Looks up the active macro definition for `name` at 0-based `line`.
    #[must_use]
    pub fn active_macro_by_name(&self, name: &str, line: u32) -> Option<&MacroDef> {
        self.macros
            .iter()
            .rev()
            .find(|m| {
                m.name.as_ref() == name
                    && m.active_from_line <= line
                    && m.active_until_line.is_none_or(|u| u > line)
            })
    }

    /// Returns all `(range, is_write)` occurrences of `id` in the main document,
    /// sorted by position and deduplicated.
    #[must_use]
    pub fn macro_occurrences(&self, id: MacroId, include_declaration: bool) -> Vec<(Range, bool)> {
        let mut out = Vec::new();
        if include_declaration
            && let Some(def) = self.macros.get(id.0)
            && def.origin == MacroOrigin::CurrentFile
            && let Some(range) = def.name_range
        {
            out.push((range, true));
        }
        for r in &self.refs {
            if r.macro_id == id {
                let is_write = r.kind == MacroRefKind::Undef;
                out.push((r.range, is_write));
            }
        }
        out.sort_by_key(|(r, _)| (r.start.line, r.start.character, r.end.character));
        out.dedup_by_key(|(r, _)| *r);
        out
    }
}

/// Preprocesses `text` using the given `Config`, `CompileEnv`, `ToolchainInfo`, and `HeaderCache`.
#[must_use]
pub fn preprocess_document(
    text: &str,
    main_path: Option<&Path>,
    config: &Config,
    env: &CompileEnv,
    toolchain: &ToolchainInfo,
    header_cache: &mut HeaderCache,
) -> PreprocessedDoc {
    let dialect = DialectComments::from_config(config);
    let include_paths = IncludeSearchPaths::from_env(env, toolchain);
    let line_index = TextIndex::new(text);
    let total_lines = line_index.line_count(text);

    let mut pp = Preprocessor {
        macros: Vec::new(),
        active: HashMap::new(),
        refs: Vec::new(),
        includes: Vec::new(),
        inactive_ranges: Vec::new(),
        expanded_lines: Vec::new(),
        include_paths,
        header_cache,
        header_deps: Vec::new(),
        seen_deps: HashSet::new(),
        pragma_once: HashSet::new(),
        dialect,
        counter: 0,
        main_define_bodies: Vec::new(),
    };

    // 1. Seed toolchain predefined macros
    for bm in &toolchain.builtin_macros {
        pp.insert_external_macro(bm, MacroOrigin::Builtin);
    }

    // 2. Apply `-D` and `-U` flags in exact CLI order
    for op in &env.cli_macros {
        match op {
            CliMacroOp::Define(spec) => {
                pp.insert_external_macro(spec, MacroOrigin::CommandLine);
            }
            CliMacroOp::Undef(name) => {
                pp.undef_macro(name, 0);
            }
        }
    }

    // 3. Process `-include` / `-imacros` forced pre-includes
    for forced_path in &env.forced_includes {
        if forced_path.is_file() {
            pp.process_header_file(forced_path, 0, 1);
        }
    }

    // 4. Preprocess main document
    let lexed_main = lex_file_with_index(text.to_string(), &line_index, dialect);
    let main_file_path = main_path.unwrap_or_else(|| Path::new("<buffer>"));
    pp.process_file(&lexed_main, main_file_path, true, 0, 0, total_lines);

    // 5. Resolve macro references inside main-file `#define` bodies (including forward refs)
    pp.resolve_define_body_refs();

    pp.refs.sort_by_key(|r| (r.range.start.line, r.range.start.character));

    PreprocessedDoc {
        macros: pp.macros,
        refs: pp.refs,
        includes: pp.includes,
        inactive_ranges: pp.inactive_ranges,
        expanded_lines: pp.expanded_lines,
        include_paths: pp.include_paths,
        line_index,
        header_deps: pp.header_deps,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BranchState {
    Active,
    WaitingForMatch,
    Done,
}

struct CondFrame {
    parent_active: bool,
    state: BranchState,
    seen_else: bool,
}

impl CondFrame {
    const fn is_active(&self) -> bool {
        matches!(self.state, BranchState::Active)
    }
}

struct PendingDefineBody {
    macro_id: MacroId,
    define_line: u32,
}

struct Preprocessor<'a> {
    macros: Vec<MacroDef>,
    active: HashMap<Arc<str>, MacroId>,
    refs: Vec<MacroRef>,
    includes: Vec<IncludeDirective>,
    inactive_ranges: Vec<InactiveRange>,
    expanded_lines: Vec<ExpandedLine>,
    include_paths: IncludeSearchPaths,
    header_cache: &'a mut HeaderCache,
    header_deps: Vec<(PathBuf, FileStamp)>,
    seen_deps: HashSet<PathBuf>,
    pragma_once: HashSet<PathBuf>,
    dialect: DialectComments,
    counter: u32,
    main_define_bodies: Vec<PendingDefineBody>,
}

impl Preprocessor<'_> {
    fn insert_external_macro(&mut self, spec: &MacroSpec, origin: MacroOrigin) {
        let name_arc: Arc<str> = Arc::from(spec.name.as_str());
        let params_arc: Option<Vec<Arc<str>>> = spec
            .params
            .as_ref()
            .map(|ps| ps.iter().map(|s| Arc::from(s.as_str())).collect());
        let variadic_param = spec
            .variadic_param
            .as_deref()
            .map(Arc::<str>::from);
        let body = lex_snippet(&spec.body);
        let body_trimmed = spec.body.trim();

        let id = MacroId(self.macros.len());
        if let Some(prev_id) = self.active.insert(Arc::clone(&name_arc), id) {
            self.macros[prev_id.0].active_until_line = Some(0);
        }
        let mut def = MacroDef {
            id,
            name: name_arc,
            params: params_arc,
            variadic_param,
            body,
            definition_text: String::new(),
            body_preview: body_trimmed.to_string(),
            origin,
            name_range: None,
            full_range: None,
            active_from_line: 0,
            active_until_line: None,
        };
        let sig = def.signature_suffix().unwrap_or_default();
        def.definition_text = if body_trimmed.is_empty() {
            format!("#define {}{sig}", spec.name)
        } else {
            format!("#define {}{sig} {body_trimmed}", spec.name)
        };
        self.macros.push(def);
    }

    fn expand_single_line(
        &mut self,
        input: Vec<ExpToken>,
        file_path: &Path,
        record_refs: bool,
    ) -> Vec<ExpToken> {
        let mut ctx = ExpandCtx {
            macros: &self.macros,
            active: &self.active,
            refs: &mut self.refs,
            record_refs,
            current_file: file_path,
            counter: &mut self.counter,
        };
        expand_tokens_single_line(input, &mut ctx, record_refs)
    }

    fn undef_macro(&mut self, name: &str, main_line: u32) -> Option<MacroId> {
        let prev_id = self.active.remove(name)?;
        self.macros[prev_id.0].active_until_line = Some(main_line);
        Some(prev_id)
    }

    fn load_header(&mut self, path: &Path) -> Option<Arc<LexedFile>> {
        let stamp = file_stamp(path)?;

        if self.seen_deps.insert(path.to_path_buf()) {
            self.header_deps.push((path.to_path_buf(), stamp));
        }

        if let Some((cached_stamp, cached)) = self.header_cache.get(path)
            && *cached_stamp == stamp
        {
            return Some(Arc::clone(cached));
        }

        let content = std::fs::read_to_string(path).ok()?;
        let is_c_header = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "h" | "hh" | "hpp" | "hxx"));
        let dialect = if is_c_header {
            DialectComments::C_ONLY
        } else {
            self.dialect
        };
        let lexed = Arc::new(lex_file(content, dialect));

        self.header_cache
            .insert(path.to_path_buf(), (stamp, Arc::clone(&lexed)));
        Some(lexed)
    }

    fn process_header_file(&mut self, path: &Path, main_line: u32, depth: usize) {
        if depth > MAX_INCLUDE_DEPTH || self.pragma_once.contains(path) {
            return;
        }
        let Some(lexed) = self.load_header(path) else {
            return;
        };
        // GCC/Clang multiple-include guard optimization: O(1) skip if guard macro is already defined
        if let Some(ref guard) = lexed.include_guard
            && self.active.contains_key(guard)
        {
            return;
        }
        self.process_file(&lexed, path, false, main_line, depth, 0);
    }

    fn process_file(
        &mut self,
        lexed: &LexedFile,
        file_path: &Path,
        in_main: bool,
        main_line: u32,
        depth: usize,
        total_main_lines: u32,
    ) {
        let lines = &lexed.lines;
        let mut cond_stack: Vec<CondFrame> = Vec::new();
        let mut inactive_start: Option<u32> = None;
        let mut line_idx = 0usize;

        while line_idx < lines.len() {
            let line = &lines[line_idx];
            let active = is_cond_active(&cond_stack);

            if line.is_directive {
                let kw = line.tokens[1].text.as_ref();
                let was_active = active;
                let cur_main_line = if in_main { line.start_line } else { main_line };

                match kw {
                    "if" | "ifdef" | "ifndef" | "elif" | "elifdef" | "elifndef" | "else" | "endif" => {
                        let directive_in_active_parent = match kw {
                            "if" | "ifdef" | "ifndef" => was_active,
                            _ => cond_stack.last().is_none_or(|f| f.parent_active),
                        };
                        if in_main
                            && directive_in_active_parent
                            && !was_active
                            && let Some(start) = inactive_start.take()
                            && line.start_line > start
                        {
                            self.inactive_ranges.push(InactiveRange {
                                start_line: start,
                                end_line: line.start_line - 1,
                            });
                        }
                        self.handle_conditional(
                            kw,
                            &line.tokens[2..],
                            &mut cond_stack,
                            file_path,
                            in_main,
                        );
                        if in_main && directive_in_active_parent && !is_cond_active(&cond_stack) {
                            inactive_start = Some(line.end_line + 1);
                        }
                    }
                    _ if active => match kw {
                        "define" => {
                            self.handle_define(line, &lexed.text, file_path, in_main, cur_main_line);
                        }
                        "undef" => {
                            self.handle_undef(&line.tokens[2..], in_main, cur_main_line);
                        }
                        "include" | "include_next" => {
                            self.handle_include(
                                kw == "include_next",
                                line,
                                file_path,
                                in_main,
                                cur_main_line,
                                depth,
                            );
                        }
                        "pragma"
                            if line
                                .tokens
                                .get(2)
                                .is_some_and(|t| t.text.as_ref() == "once") =>
                        {
                            self.pragma_once.insert(file_path.to_path_buf());
                        }
                        _ => {}
                    },
                    _ => {}
                }

                line_idx += 1;
                continue;
            }

            if !active {
                line_idx += 1;
                continue;
            }

            if !in_main {
                // Included headers only contribute macros / nested includes / pragma once.
                line_idx += 1;
                continue;
            }

            // Active non-directive main-file line: expand macros (supporting multi-line calls).
            let source_line = line.start_line;
            let input: Vec<ExpToken> = line
                .tokens
                .iter()
                .map(|t| ExpToken::from_pp(t, false))
                .collect();
            line_idx += 1;

            let mut pull_next = || -> Option<Vec<ExpToken>> {
                let next_line = lines.get(line_idx)?;
                if next_line.is_directive {
                    return None;
                }
                line_idx += 1;
                Some(
                    next_line
                        .tokens
                        .iter()
                        .map(|t| ExpToken::from_pp(t, false))
                        .collect(),
                )
            };

            let expanded = {
                let mut ctx = ExpandCtx {
                    macros: &self.macros,
                    active: &self.active,
                    refs: &mut self.refs,
                    record_refs: true,
                    current_file: file_path,
                    counter: &mut self.counter,
                };
                expand_tokens(input, &mut ctx, &mut pull_next)
            };

            if !expanded.is_empty() {
                self.expanded_lines.push(ExpandedLine {
                    source_line,
                    tokens: expanded,
                });
            }
        }

        // Close any unclosed inactive conditional block running to EOF
        if in_main
            && let Some(start) = inactive_start
            && total_main_lines > start
        {
            self.inactive_ranges.push(InactiveRange {
                start_line: start,
                end_line: total_main_lines - 1,
            });
        }
    }

    fn handle_define(
        &mut self,
        line: &LogicalLine,
        file_text: &str,
        file_path: &Path,
        in_main: bool,
        cur_main_line: u32,
    ) {
        let Some(name_tok) = line.tokens.get(2) else {
            return;
        };
        if name_tok.kind != PPTokenKind::Ident {
            return;
        }

        let name = Arc::clone(&name_tok.text);
        let mut body_start = 3usize;
        let mut params: Option<Vec<Arc<str>>> = None;
        let mut variadic_param: Option<Arc<str>> = None;

        // ISO C: function-like macro ONLY when `(` immediately follows `NAME` with NO whitespace!
        if let Some(lparen) = line.tokens.get(3)
            && !lparen.leading_space
            && lparen.kind == PPTokenKind::Punct
            && lparen.text.as_ref() == "("
        {
            let mut param_list = Vec::new();
            let mut idx = 4usize;
            while idx < line.tokens.len() {
                let t = &line.tokens[idx];
                if t.kind == PPTokenKind::Punct && t.text.as_ref() == ")" {
                    idx += 1;
                    break;
                }
                if t.kind == PPTokenKind::Punct && t.text.as_ref() == "..." {
                    variadic_param = Some(Arc::from("__VA_ARGS__"));
                } else if t.kind == PPTokenKind::Ident {
                    // Check GNU named variadic `args...`
                    if line
                        .tokens
                        .get(idx + 1)
                        .is_some_and(|n| n.kind == PPTokenKind::Punct && n.text.as_ref() == "...")
                    {
                        variadic_param = Some(Arc::clone(&t.text));
                        idx += 1;
                    } else {
                        param_list.push(Arc::clone(&t.text));
                    }
                }
                idx += 1;
            }
            params = Some(param_list);
            body_start = idx;
        }

        let body: Vec<PPToken> = line.tokens[body_start..].to_vec();
        let definition_text = file_text[line.raw_start_byte..line.code_end_byte]
            .trim()
            .to_string();
        let body_preview = format_pp_tokens(&body);

        let full_range = Range {
            start: line.tokens[0].range.start,
            end: line.tokens.last().map_or(name_tok.range.end, |t| t.range.end),
        };

        let id = MacroId(self.macros.len());
        if let Some(prev_id) = self.active.insert(Arc::clone(&name), id) {
            self.macros[prev_id.0].active_until_line = Some(cur_main_line);
        }

        let origin = if in_main {
            MacroOrigin::CurrentFile
        } else {
            MacroOrigin::Header {
                path: file_path.to_path_buf(),
                line: line.start_line,
            }
        };

        self.macros.push(MacroDef {
            id,
            name,
            params,
            variadic_param,
            body,
            definition_text,
            body_preview,
            origin,
            name_range: Some(name_tok.range),
            full_range: Some(full_range),
            active_from_line: cur_main_line,
            active_until_line: None,
        });

        if in_main {
            self.main_define_bodies.push(PendingDefineBody {
                macro_id: id,
                define_line: cur_main_line,
            });
        }
    }

    fn handle_undef(&mut self, args: &[PPToken], in_main: bool, cur_main_line: u32) {
        let Some(name_tok) = args.first() else {
            return;
        };
        if name_tok.kind != PPTokenKind::Ident {
            return;
        }
        if let Some(prev_id) = self.undef_macro(&name_tok.text, cur_main_line)
            && in_main
        {
            self.refs.push(MacroRef {
                macro_id: prev_id,
                range: name_tok.range,
                kind: MacroRefKind::Undef,
                expanded_text: None,
                const_value: None,
            });
        }
    }

    fn resolve_include_spec(
        &mut self,
        args: &[PPToken],
        file_path: &Path,
        record_refs: bool,
    ) -> Option<(String, bool, Range)> {
        if let Some(parsed) = parse_direct_include(args) {
            return Some(parsed);
        }
        let input: Vec<ExpToken> = args.iter().map(|t| ExpToken::from_pp(t, false)).collect();
        let expanded = self.expand_single_line(input, file_path, record_refs);
        let (raw, angled) = parse_include_spec(
            &expanded,
            |t| t.kind,
            |t| t.text.as_ref(),
        )?;
        let span = Range {
            start: args.first()?.range.start,
            end: args.last()?.range.end,
        };
        Some((raw, angled, span))
    }

    fn handle_include(
        &mut self,
        is_next: bool,
        line: &LogicalLine,
        file_path: &Path,
        in_main: bool,
        cur_main_line: u32,
        depth: usize,
    ) {
        let Some((raw_path, is_angled, path_range)) =
            self.resolve_include_spec(&line.tokens[2..], file_path, in_main)
        else {
            return;
        };

        let resolved = self
            .include_paths
            .resolve(&raw_path, is_angled, is_next, Some(file_path));

        if in_main {
            self.includes.push(IncludeDirective {
                path_range,
                raw_path,
                resolved: resolved.clone(),
            });
        }

        if let Some(target_path) = resolved {
            self.process_header_file(&target_path, cur_main_line, depth + 1);
        }
    }

    fn handle_conditional(
        &mut self,
        kw: &str,
        args: &[PPToken],
        stack: &mut Vec<CondFrame>,
        file_path: &Path,
        in_main: bool,
    ) {
        match kw {
            "if" | "ifdef" | "ifndef" => {
                let parent_active = is_cond_active(stack);
                let taken = parent_active
                    && if kw == "if" {
                        self.eval_if_directive(args, file_path, in_main)
                    } else {
                        self.eval_ifdef_directive(args, kw == "ifndef", in_main)
                    };
                stack.push(CondFrame {
                    parent_active,
                    state: if taken {
                        BranchState::Active
                    } else {
                        BranchState::WaitingForMatch
                    },
                    seen_else: false,
                });
            }
            "elif" | "elifdef" | "elifndef" => {
                if let Some(top) = stack.last_mut()
                    && !top.seen_else
                {
                    if top.parent_active && top.state == BranchState::WaitingForMatch {
                        let matched = if kw == "elif" {
                            self.eval_if_directive(args, file_path, in_main)
                        } else {
                            self.eval_ifdef_directive(args, kw == "elifndef", in_main)
                        };
                        if matched {
                            top.state = BranchState::Active;
                        }
                    } else {
                        top.state = BranchState::Done;
                    }
                }
            }
            "else" => {
                if let Some(top) = stack.last_mut()
                    && !top.seen_else
                {
                    top.seen_else = true;
                    top.state = if top.parent_active && top.state == BranchState::WaitingForMatch {
                        BranchState::Active
                    } else {
                        BranchState::Done
                    };
                }
            }
            "endif" => {
                stack.pop();
            }
            _ => {}
        }
    }

    fn eval_ifdef_directive(&mut self, args: &[PPToken], negate: bool, in_main: bool) -> bool {
        let Some(name_tok) = args.first() else {
            return negate;
        };
        if name_tok.kind != PPTokenKind::Ident {
            return negate;
        }
        let defined = if let Some(&mid) = self.active.get(&name_tok.text) {
            if in_main {
                self.refs.push(MacroRef {
                    macro_id: mid,
                    range: name_tok.range,
                    kind: MacroRefKind::Condition,
                    expanded_text: None,
                    const_value: None,
                });
            }
            true
        } else {
            false
        };
        if negate { !defined } else { defined }
    }

    fn eval_if_directive(&mut self, args: &[PPToken], file_path: &Path, in_main: bool) -> bool {
        // Phase 1: resolve `defined(X)` / `defined X` and `__has_include(...)` before macro expansion
        let mut pre: Vec<ExpToken> = Vec::with_capacity(args.len());
        let mut i = 0usize;
        while i < args.len() {
            let tok = &args[i];

            if tok.kind == PPTokenKind::Ident && tok.text.as_ref() == "defined" {
                let (ident_tok, next_i) = if args
                    .get(i + 1)
                    .is_some_and(|t| t.kind == PPTokenKind::Punct && t.text.as_ref() == "(")
                    && args.get(i + 2).is_some_and(|t| t.kind == PPTokenKind::Ident)
                    && args
                        .get(i + 3)
                        .is_some_and(|t| t.kind == PPTokenKind::Punct && t.text.as_ref() == ")")
                {
                    (Some(&args[i + 2]), i + 4)
                } else if args.get(i + 1).is_some_and(|t| t.kind == PPTokenKind::Ident) {
                    (Some(&args[i + 1]), i + 2)
                } else {
                    (None, i + 1)
                };

                let is_def = if let Some(id_tok) = ident_tok {
                    if let Some(&mid) = self.active.get(&id_tok.text) {
                        if in_main {
                            self.refs.push(MacroRef {
                                macro_id: mid,
                                range: id_tok.range,
                                kind: MacroRefKind::Condition,
                                expanded_text: None,
                                const_value: None,
                            });
                        }
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };

                pre.push(ExpToken {
                    kind: PPTokenKind::Number,
                    text: Arc::from(if is_def { "1" } else { "0" }),
                    origin_range: tok.range,
                    is_synthesized: true,
                    leading_space: tok.leading_space,
                    hide_set: Vec::new(),
                });
                i = next_i;
                continue;
            }

            if tok.kind == PPTokenKind::Ident
                && matches!(tok.text.as_ref(), "__has_include" | "__has_include_next")
                && args
                    .get(i + 1)
                    .is_some_and(|t| t.kind == PPTokenKind::Punct && t.text.as_ref() == "(")
            {
                let is_next = tok.text.as_ref() == "__has_include_next";
                let mut depth = 1u32;
                let mut j = i + 2;
                while j < args.len() && depth > 0 {
                    if args[j].kind == PPTokenKind::Punct {
                        if args[j].text.as_ref() == "(" {
                            depth += 1;
                        } else if args[j].text.as_ref() == ")" {
                            depth -= 1;
                        }
                    }
                    j += 1;
                }
                let inner = &args[i + 2..j.saturating_sub(1)];
                let found = self.eval_has_include(inner, is_next, file_path);
                pre.push(ExpToken {
                    kind: PPTokenKind::Number,
                    text: Arc::from(if found { "1" } else { "0" }),
                    origin_range: tok.range,
                    is_synthesized: true,
                    leading_space: tok.leading_space,
                    hide_set: Vec::new(),
                });
                i = j;
                continue;
            }

            pre.push(ExpToken::from_pp(tok, false));
            i += 1;
        }

        // Phase 2: macro-expand remaining tokens in the `#if` expression
        let expanded = self.expand_single_line(pre, file_path, in_main);

        // Phase 3: evaluate constant expression
        let expr_toks: Vec<ExprTok<'_>> = expanded
            .iter()
            .map(|t| ExprTok {
                kind: t.kind,
                text: t.text.as_ref(),
            })
            .collect();
        eval_pp_expr(&expr_toks)
    }

    fn eval_has_include(&mut self, inner: &[PPToken], is_next: bool, file_path: &Path) -> bool {
        self.resolve_include_spec(inner, file_path, false)
            .and_then(|(raw, angled, _)| {
                self.include_paths
                    .resolve(&raw, angled, is_next, Some(file_path))
            })
            .is_some()
    }

    /// Scans main-file `#define` bodies to record `InDefineBody` macro references so hover,
    /// go-to-definition, references, rename, and semantic tokens work inside `#define` bodies
    /// (just like clangd!).
    fn resolve_define_body_refs(&mut self) {
        let pending = std::mem::take(&mut self.main_define_bodies);
        for item in pending {
            let mdef = &self.macros[item.macro_id.0];
            let body_tokens: Vec<(Arc<str>, Range)> = mdef
                .body
                .iter()
                .filter(|t| t.kind == PPTokenKind::Ident)
                .filter(|t| {
                    let is_param = mdef
                        .params
                        .as_ref()
                        .is_some_and(|ps| ps.iter().any(|p| p == &t.text))
                        || mdef.variadic_param.as_ref().is_some_and(|va| va == &t.text);
                    !is_param && t.text.as_ref() != "__VA_OPT__"
                })
                .map(|t| (Arc::clone(&t.text), t.range))
                .collect();

            for (ident, range) in body_tokens {
                // Prefer macro active at definition line, falling back to macro active at EOF
                // (handles forward-referenced macros inside `#define` bodies).
                let target_id = self
                    .macros
                    .iter()
                    .rev()
                    .find(|m| {
                        m.name == ident
                            && m.id != item.macro_id
                            && m.active_from_line <= item.define_line
                            && m.active_until_line.is_none_or(|u| u > item.define_line)
                    })
                    .map(|m| m.id)
                    .or_else(|| self.active.get(&ident).copied().filter(|&id| id != item.macro_id));

                if let Some(macro_id) = target_id {
                    self.refs.push(MacroRef {
                        macro_id,
                        range,
                        kind: MacroRefKind::InDefineBody,
                        expanded_text: None,
                        const_value: None,
                    });
                }
            }
        }
    }
}

fn is_cond_active(stack: &[CondFrame]) -> bool {
    stack.last().is_none_or(CondFrame::is_active)
}

fn parse_include_spec<T>(
    tokens: &[T],
    kind_of: impl Fn(&T) -> PPTokenKind,
    text_of: impl Fn(&T) -> &str,
) -> Option<(String, bool)> {
    let first = tokens.first()?;
    match kind_of(first) {
        PPTokenKind::StringLit => {
            let inner = text_of(first).strip_prefix('"')?.strip_suffix('"')?;
            Some((inner.to_string(), false))
        }
        PPTokenKind::HeaderName => {
            let inner = text_of(first).strip_prefix('<')?.strip_suffix('>')?;
            Some((inner.to_string(), true))
        }
        PPTokenKind::Punct if text_of(first) == "<" => {
            let end_idx = tokens
                .iter()
                .position(|t| kind_of(t) == PPTokenKind::Punct && text_of(t) == ">")?;
            let path: String = tokens[1..end_idx].iter().map(text_of).collect();
            Some((path, true))
        }
        _ => None,
    }
}

fn parse_direct_include(tokens: &[PPToken]) -> Option<(String, bool, Range)> {
    let (path, is_angled) = parse_include_spec(tokens, |t| t.kind, |t| t.text.as_ref())?;
    let first = &tokens[0];
    let range = if first.kind == PPTokenKind::Punct && first.text.as_ref() == "<" {
        let end_idx = tokens
            .iter()
            .position(|t| t.kind == PPTokenKind::Punct && t.text.as_ref() == ">")?;
        Range {
            start: first.range.start,
            end: tokens[end_idx].range.end,
        }
    } else {
        first.range
    };
    Some((path, is_angled, range))
}

fn format_pp_tokens(tokens: &[PPToken]) -> String {
    let mut out = String::new();
    for (idx, t) in tokens.iter().enumerate() {
        if idx > 0 && t.leading_space {
            out.push(' ');
        }
        out.push_str(&t.text);
    }
    out
}
