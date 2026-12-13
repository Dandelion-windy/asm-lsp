//! Configuration loading (`.asm-lsp.toml`), `languageId` mapping, and three-tier
//! target architecture resolution.

use std::{
    cmp::Reverse,
    collections::HashSet,
    fs::create_dir_all,
    path::{Path, PathBuf},
};

use anyhow::{Result, anyhow};
use compile_commands::CompilationDatabase;
use dirs::config_dir;
use log::{error, info, warn};
use lsp_types::{InitializeParams, Uri};

use super::{UriConversion, compile_db::IndexedCompileDb, process_uri, uri_to_path};
use crate::{
    Arch, Assembler, Config, ConfigOptions, ConfigSource, ResolvedConfig, RootConfig,
};

/// Prints information about the server
///
/// - Server version
/// - Attempts to find the global configuration directories on the host machine,
///   and indicates whether a `.asm-lsp.toml` config file is present
pub fn run_info() {
    println!("asm-lsp-{}\n", env!("CARGO_PKG_VERSION"));
    let mut global_cfgs = get_global_cfg_dirs();
    println!("Default config architecture: {}", Arch::default());
    println!(
        "Global config director{}:",
        if global_cfgs.len() > 1 { "ies" } else { "y" }
    );
    for cfg_path in &mut global_cfgs {
        cfg_path.push("asm-lsp");
        print!("\t{}", cfg_path.display());
        cfg_path.push(".asm-lsp.toml");
        if cfg_path.exists() {
            println!(" -- Config detected");
        } else {
            println!(" -- No config detected");
        }
    }
}

fn apply_default_opts(cfg: &mut Config) {
    let opts = cfg.opts.get_or_insert_with(ConfigOptions::default);
    opts.diagnostics.get_or_insert(true);
    opts.default_diagnostics.get_or_insert(true);
}

/// Searches for global config in ~/.config/asm-lsp, then the project's directory
/// Project specific configs will override global configs
///
/// If no valid config files can be found, this function will cause the program
/// to exit with code -1
///
/// # Errors
///
/// Will return `Err` if an invalid configuration file is found
pub fn get_root_config(params: &InitializeParams) -> Result<RootConfig> {
    let report_err = |msg: &str| -> Result<RootConfig> {
        error!("{msg}");
        Err(anyhow!(msg.to_string()))
    };
    let mut has_config_file = true;
    let mut config = match (get_global_config(), get_project_config(params)) {
        // If we have a valid project config, ignore bad global configs
        (_, Some(Ok(proj_cfg))) => proj_cfg,
        (Some(Ok(global_cfg)), None) => global_cfg,
        (Some(Ok(_)) | None, Some(Err(e))) => {
            return report_err(&format!("Invalid project config file -- {e}"));
        }
        (Some(Err(e)), None) => {
            return report_err(&format!("Invalid global config file -- {e}"));
        }
        (Some(Err(e_global)), Some(Err(e_project))) => {
            return report_err(&format!(
                "Invalid project and global config files -- {e_project} -- {e_global}"
            ));
        }
        (None, None) => {
            has_config_file = false;
            info!("No configuration files found, using default options");
            RootConfig::default()
        }
    };

    // Validate project paths and enforce default diagnostics settings
    if let Some(ref mut projects) = config.projects {
        let Some(project_root) = get_project_root(params) else {
            return report_err("Unable to detect project root directory.");
        };

        for project in projects.iter_mut() {
            let project_path = project_root.join(&project.path);
            let Ok(canonicalized) = dunce::canonicalize(&project_path) else {
                return report_err(&format!(
                    "Failed to canonicalize project path \"{}\".",
                    project_path.display()
                ));
            };
            project.path = canonicalized;
            apply_default_opts(&mut project.config);
        }

        // Files first, then deeper subdirectories before parent directories
        projects.sort_by_cached_key(|p| (p.path.is_dir(), Reverse(p.path.as_os_str().len())));

        let mut path_check = HashSet::new();
        for project in projects {
            if !path_check.insert(&project.path) {
                return report_err(&format!(
                    "Multiple project configurations for \"{}\".",
                    project.path.display()
                ));
            }
        }
    }

    // Track whether the user explicitly provided `[default_config]` in a `.asm-lsp.toml` file
    config.has_explicit_default_config = has_config_file && config.default_config.is_some();

    if let Some(ref mut default_cfg) = config.default_config {
        apply_default_opts(default_cfg);
    } else {
        info!("No `default_config` specified, filling in default options");
        config.default_config = Some(Config::default());
    }

    Ok(config)
}

#[must_use]
pub fn get_global_cfg_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = config_dir().into_iter().collect();
    if cfg!(target_os = "macos")
        && let Some(alt) = alt_mac_config_dir()
    {
        dirs.push(alt);
    }
    dirs
}

/// Checks ~/.config/asm-lsp for a config file, creating directories along the way as necessary
fn get_global_config() -> Option<Result<RootConfig>> {
    for mut cfg_path in get_global_cfg_dirs() {
        cfg_path.push("asm-lsp");
        info!(
            "Creating directories along {} as necessary...",
            cfg_path.display()
        );
        match create_dir_all(&cfg_path) {
            Ok(()) => {
                cfg_path.push(".asm-lsp.toml");
                if let Ok(config) = std::fs::read_to_string(&cfg_path) {
                    let cfg_path_s = cfg_path.display();
                    match toml::from_str::<RootConfig>(&config) {
                        Ok(config) => {
                            info!(
                                "Parsing global asm-lsp config from file -> {}",
                                cfg_path.display()
                            );
                            return Some(Ok(config));
                        }
                        Err(e) => {
                            error!("Failed to parse global config file {cfg_path_s} - Error: {e}");
                            return Some(Err(e.into()));
                        }
                    }
                }
            }
            Err(e) => {
                error!(
                    "Failed to create global config directory {} - Error: {e}",
                    cfg_path.display()
                );
            }
        }
    }

    None
}

// Returns `$HOME`/.config/ for usage on MacOS, as this isn't the default
// config directory
#[must_use]
pub fn alt_mac_config_dir() -> Option<PathBuf> {
    dirs::home_dir().map(|mut path| {
        path.push(".config");
        path
    })
}

/// Attempts to find the project's root directory given its `InitializeParams`
// 1. if we have workspace folders, then iterate through them and assign the first valid one to
//    the root path
// 2. If we don't have worksace folders or none of them is a valid path, check the (deprecated)
//    root_uri field
// 3. If both workspace folders and root_uri didn't provide a path, check the (deprecated)
//    root_path field
pub(super) fn get_project_root(params: &InitializeParams) -> Option<PathBuf> {
    // first check workspace folders
    if let Some(folders) = &params.workspace_folders {
        // if there's multiple, just visit in order until we find a valid folder
        for folder in folders {
            if let UriConversion::Canonicalized(parsed_path) = process_uri(&folder.uri) {
                info!("Detected project root: {}", parsed_path.display());
                return Some(parsed_path);
            }
        }
    }

    // if workspace folders weren't set or came up empty, we check the root_uri
    #[allow(deprecated)]
    if let Some(root_uri) = &params.root_uri
        && let UriConversion::Canonicalized(parsed_path) = process_uri(root_uri)
    {
        info!("Detected project root: {}", parsed_path.display());
        return Some(parsed_path);
    }

    // if both `workspace_folders` and `root_uri` weren't set or came up empty, we check the root_path
    #[allow(deprecated)]
    if let Some(root_path) = &params.root_path
        && let Ok(parsed_path) = dunce::canonicalize(root_path)
    {
        return Some(parsed_path);
    }

    warn!("Failed to detect project root");
    None
}

/// checks for a config specific to the project's root directory
///
/// # Errors
///
/// Returns `Err` if the file cannot be deserialized
fn get_project_config(params: &InitializeParams) -> Option<Result<RootConfig>> {
    if let Some(mut path) = get_project_root(params) {
        path.push(".asm-lsp.toml");
        match std::fs::read_to_string(&path) {
            Ok(config) => match toml::from_str::<RootConfig>(&config) {
                Ok(config) => {
                    info!(
                        "Parsing asm-lsp project config from file -> {}",
                        path.display()
                    );
                    return Some(Ok(config));
                }
                Err(e) => {
                    error!(
                        "Failed to parse project config file {} - Error: {e}",
                        path.display()
                    );
                    return Some(Err(e.into()));
                }
            },
            Err(e) => {
                error!("Failed to read config file {} - Error: {e}", path.display());
            }
        }
    }

    None
}

/// Maps an LSP `languageId` (e.g. from VS Code language mode) to an `(Arch, Option<Assembler>)`.
/// Returns `None` for generic `"asm"` or unrecognized language IDs.
#[must_use]
pub fn config_from_language_id(language_id: &str) -> Option<(Arch, Option<Assembler>)> {
    match language_id.to_ascii_lowercase().as_str() {
        "riscv" | "riscv32" | "riscv64" => Some((Arch::RISCV, None)),
        "arm" | "arm32" => Some((Arch::ARM, None)),
        "arm64" | "aarch64" => Some((Arch::ARM64, None)),
        "x86" | "x86_64" | "x86-64" => Some((Arch::X86_AND_X86_64, None)),
        "nasm" => Some((Arch::X86_AND_X86_64, Some(Assembler::Nasm))),
        "masm" => Some((Arch::X86_AND_X86_64, Some(Assembler::Masm))),
        "fasm" => Some((Arch::X86_AND_X86_64, Some(Assembler::Fasm))),
        _ => None,
    }
}

/// Resolves the effective `Config` and its `ConfigSource` for a request following priority:
/// 1. Explicit `.asm-lsp.toml` config (`[[project]]` or explicit `[default_config]`)
/// 2. Editor `languageId` (e.g. VS Code language mode `riscv`, `arm`, `arm64`, `x86`)
/// 3. `compile_commands.json` / `compile_flags.txt` target inference
///
/// Falls back to the host default `Config`.
#[must_use]
pub fn resolve_config_with_db(
    root_config: &RootConfig,
    request_path: &Path,
    language_id: Option<&str>,
    db: &IndexedCompileDb,
) -> ResolvedConfig {
    // Priority 1a: Explicit per-project config in `.asm-lsp.toml`
    if let Some(project) = root_config.get_project(request_path) {
        info!(
            "Selected project config with path \"{}\"",
            project.path.display()
        );
        return ResolvedConfig {
            config: project.config.clone(),
            source: ConfigSource::ProjectConfig,
        };
    }

    let base_config = root_config.default_config.clone().unwrap_or_default();

    // Priority 1b: Explicit `[default_config]` in `.asm-lsp.toml`
    if root_config.has_explicit_default_config {
        info!("Selected explicit default config");
        return ResolvedConfig {
            config: base_config,
            source: ConfigSource::DefaultConfig,
        };
    }

    // Priority 2: VS Code / editor language mode (`languageId`)
    if let Some(lang_id) = language_id
        && let Some((arch, opt_assem)) = config_from_language_id(lang_id)
    {
        let mut cfg = base_config;
        cfg.instruction_set = arch;
        if let Some(assem) = opt_assem {
            cfg.assembler = assem;
        } else if let Some((_, Some(cc_assem))) = db.infer_config(request_path) {
            cfg.assembler = cc_assem;
        }
        info!(
            "Selected config from language mode \"{lang_id}\": arch={}, assembler={}",
            cfg.instruction_set, cfg.assembler
        );
        return ResolvedConfig {
            config: cfg,
            source: ConfigSource::LanguageMode,
        };
    }

    // Priority 3: `compile_commands.json` / `compile_flags.txt`
    if let Some((opt_arch, opt_assem)) = db.infer_config(request_path) {
        let mut cfg = base_config;
        if let Some(arch) = opt_arch {
            cfg.instruction_set = arch;
        }
        if let Some(assem) = opt_assem {
            cfg.assembler = assem;
        }
        info!(
            "Selected config from compile_commands: arch={}, assembler={}",
            cfg.instruction_set, cfg.assembler
        );
        return ResolvedConfig {
            config: cfg,
            source: ConfigSource::CompileCommands,
        };
    }

    info!("Selected fallback default config");
    ResolvedConfig {
        config: base_config,
        source: ConfigSource::Fallback,
    }
}

/// Convenience wrapper around [`resolve_config_with_db`] accepting a raw [`CompilationDatabase`].
#[must_use]
pub fn resolve_config(
    root_config: &RootConfig,
    req_uri: &Uri,
    language_id: Option<&str>,
    compile_cmds: &CompilationDatabase,
) -> ResolvedConfig {
    let db = IndexedCompileDb::from_commands(compile_cmds.clone());
    resolve_config_with_db(root_config, &uri_to_path(req_uri), language_id, &db)
}
