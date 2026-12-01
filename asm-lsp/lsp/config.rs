//! Configuration loading (`.asm-lsp.toml`), `languageId` mapping, and three-tier
//! target architecture resolution.

use std::{
    cmp::Ordering,
    collections::HashSet,
    fs::create_dir_all,
    path::PathBuf,
    str::FromStr as _,
};

use anyhow::{Result, anyhow};
use compile_commands::CompilationDatabase;
use dirs::config_dir;
use log::{error, info, warn};
use lsp_types::{InitializeParams, Uri};

use super::{UriConversion, compile_db::infer_config_from_compile_db, process_uri};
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
    let mut global_cfgs: Vec<PathBuf> = get_global_cfg_dirs()
        .iter()
        .filter_map(|p| (*p).clone())
        .collect();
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
            return report_err(&format!("Inavlid project config file -- {e}"));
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
        if let Some(ref project_root) = get_project_root(params) {
            let mut project_idx = 0;
            while project_idx < projects.len() {
                let mut project_path = project_root.clone();
                project_path.push(&projects[project_idx].path);
                let Ok(canonicalized_project_path) = project_path.canonicalize() else {
                    return report_err(&format!(
                        "Failed to canonicalize project path \"{}\".",
                        project_path.display()
                    ));
                };
                projects[project_idx].path = canonicalized_project_path;
                if let Some(ref mut opts) = projects[project_idx].config.opts {
                    // Want diagnostics enabled by default
                    if opts.diagnostics.is_none() {
                        opts.diagnostics = Some(true);
                    }
                    // Want default diagnostics enabled by default
                    if opts.default_diagnostics.is_none() {
                        opts.default_diagnostics = Some(true);
                    }
                } else {
                    projects[project_idx].config.opts = Some(ConfigOptions::default());
                }

                project_idx += 1;
            }
        } else {
            return report_err("Unable to detect project root directory.");
        }

        // sort project configurations so when we select a project config at request
        // time, we find configs controlling specific files first, and then configs
        // for a sub-directory of another config before the parent config
        projects.sort_unstable_by(|c1, c2| {
            // - If both are files, we don't care
            // - If one is file and other is directory, file goes first
            // - Else (just assuming both are directories for the default case),
            //   go by the length metric (parent directories get placed *after*
            //   their children)
            let c1_dir = c1.path.is_dir();
            let c1_file = c1.path.is_file();
            let c2_dir = c2.path.is_dir();
            let c2_file = c2.path.is_file();
            if c1_file && c2_file {
                Ordering::Equal
            } else if c1_dir && c2_file {
                Ordering::Greater
            } else if c1_file && c2_dir {
                Ordering::Less
            } else {
                c2.path
                    .to_string_lossy()
                    .len()
                    .cmp(&c1.path.to_string_lossy().len())
            }
        });

        // Check if the user specified multiple configs pointing to the same
        // file or directory
        let mut path_check = HashSet::new();
        for project in projects {
            if path_check.contains(&project.path) {
                return report_err(&format!(
                    "Multiple project configurations for \"{}\".",
                    project.path.display()
                ));
            }
            path_check.insert(&project.path);
        }
    }

    // Track whether the user explicitly provided `[default_config]` in a `.asm-lsp.toml` file
    config.has_explicit_default_config = has_config_file && config.default_config.is_some();

    // Enforce default diagnostics settings for default config
    if let Some(ref mut default_cfg) = config.default_config {
        if let Some(ref mut opts) = default_cfg.opts {
            // Want diagnostics enabled by default
            if opts.diagnostics.is_none() {
                opts.diagnostics = Some(true);
            }
            // Want default diagnostics enabled by default
            if opts.default_diagnostics.is_none() {
                opts.default_diagnostics = Some(true);
            }
        } else {
            default_cfg.opts = Some(ConfigOptions::default());
        }
    } else {
        info!("No `default_config` specified, filling in default options");
        // provide a default empty configuration for sub-directories
        // not specified in `projects`
        config.default_config = Some(Config::default());
    }

    Ok(config)
}

#[must_use]
pub fn get_global_cfg_dirs() -> Vec<Option<PathBuf>> {
    if cfg!(target_os = "macos") {
        // `$HOME`/Library/Application Support/ and `$HOME`/.config/
        vec![config_dir(), alt_mac_config_dir()]
    } else {
        vec![config_dir()]
    }
}

/// Checks ~/.config/asm-lsp for a config file, creating directories along the way as necessary
fn get_global_config() -> Option<Result<RootConfig>> {
    let mut paths = get_global_cfg_dirs();

    for cfg_path in paths.iter_mut().flatten() {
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
    home::home_dir().map(|mut path| {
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
    if let Some(root_path) = &params.root_path {
        let Ok(parsed) = PathBuf::from_str(root_path.as_str());
        if let Ok(parsed_path) = parsed.canonicalize() {
            return Some(parsed_path);
        }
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
pub fn resolve_config(
    root_config: &RootConfig,
    req_uri: &Uri,
    language_id: Option<&str>,
    compile_cmds: &CompilationDatabase,
) -> ResolvedConfig {
    let request_path = match process_uri(req_uri) {
        UriConversion::Canonicalized(p) => p,
        UriConversion::Unchecked(p) => {
            warn!(
                "Failed to canonicalize request path {}, using {}",
                req_uri.path().as_str(),
                p.display()
            );
            p
        }
    };

    // Priority 1a: Explicit per-project config in `.asm-lsp.toml`
    if let Some(project) = root_config.get_project(&request_path) {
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
        } else if let Some((_, Some(cc_assem))) =
            infer_config_from_compile_db(&request_path, compile_cmds)
        {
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
    if let Some((opt_arch, opt_assem)) = infer_config_from_compile_db(&request_path, compile_cmds) {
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
