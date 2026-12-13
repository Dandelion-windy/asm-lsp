//! Core LSP utilities (URI/path conversion, UTF-16 helpers, cached [`DocumentAnalysis`],
//! and basic protocol responses) plus re-exports for the specialized LSP submodules.

pub mod compile_db;
pub mod completion;
pub mod config;
pub mod diagnostics;
pub mod hover;
pub mod labels;
pub mod navigation;
pub mod preprocessor;

pub use compile_db::*;
pub use completion::*;
pub use config::*;
pub use diagnostics::*;
pub use hover::*;
pub use labels::*;
pub use navigation::*;
pub use preprocessor::*;

use std::{
    path::{Path, PathBuf},
    str::FromStr as _,
    sync::Arc,
};

use anyhow::Result;
use line_index::{LineCol, LineIndex, TextSize, WideEncoding, WideLineCol};
use lsp_server::{Connection, Message, RequestId, Response};
use lsp_types::{MessageType, Position, Range, Uri, notification::Notification as _};
use serde::Serialize;

use crate::{Config, ConfigSource, DocumentStore, ResolvedConfig, RootConfig, ServerStore};

// ---------------------------------------------------------------------------
// Cached per-document analysis (single source of truth for all LSP features)
// ---------------------------------------------------------------------------

/// Complete, immutable analysis snapshot for a single document version.
///
/// Computed once on first request after `didOpen`/`didChange` (or header change on disk)
/// and shared in O(1) via `Arc` across hover, completion, signature help, go-to-definition,
/// references, highlight, rename, document symbols, and semantic tokens.
#[derive(Debug)]
pub struct DocumentAnalysis {
    pub version: i32,
    pub language_id: String,
    pub main_path: Option<PathBuf>,
    pub resolved: ResolvedConfig,
    pub compile_env: CompileEnv,
    pub preprocessed: PreprocessedDoc,
    pub labels: DocumentLabels,
}

/// Returns the cached [`DocumentAnalysis`] for `uri` if valid for the current document
/// version, language mode, and included header timestamps; otherwise computes and caches it.
pub fn get_or_analyze_document(
    uri: &Uri,
    root_config: &RootConfig,
    doc_store: &mut DocumentStore,
    store: &mut ServerStore,
) -> Option<Arc<DocumentAnalysis>> {
    let doc = doc_store.text_store.get_document(uri)?;
    let version = doc.version();
    let language_id = doc.language_id();

    if let Some(cached) = doc_store.analysis_cache.get(uri)
        && cached.version == version
        && cached.language_id == language_id
        && cached.preprocessed.headers_unchanged()
    {
        return Some(Arc::clone(cached));
    }

    let content = doc.get_content(None);
    let req_path = uri_to_path(uri);
    let db = get_compile_db_for_path(&req_path, store);
    let resolved = resolve_config_with_db(root_config, &req_path, Some(language_id), &db);
    let compile_env = CompileEnv::for_request(&resolved.config, &req_path, &db);
    let toolchain = probe_toolchain(&compile_env, &resolved.config, &mut store.toolchain_cache);
    let main_path = (!req_path.as_os_str().is_empty()).then_some(req_path);
    let preprocessed = preprocess_document(
        content,
        main_path.as_deref(),
        &resolved.config,
        &compile_env,
        &toolchain,
        &mut store.header_cache,
    );
    let labels = DocumentLabels::analyze_preprocessed(
        content,
        &preprocessed,
        &resolved.config,
        |word| is_known_register(word, &resolved.config, &store.names_to_info.registers),
    );

    let analysis = Arc::new(DocumentAnalysis {
        version,
        language_id: language_id.to_string(),
        main_path,
        resolved,
        compile_env,
        preprocessed,
        labels,
    });
    doc_store
        .analysis_cache
        .insert(uri.clone(), Arc::clone(&analysis));
    Some(analysis)
}

/// Builds a standalone [`DocumentAnalysis`] for a raw text buffer and explicit `Config`
/// (without requiring `DocumentStore` or `compile_commands`).
#[must_use]
pub fn analyze_standalone(
    content: &str,
    config: &Config,
    registers: &crate::NameToRegisterMap,
) -> DocumentAnalysis {
    let env = CompileEnv::default();
    let mut cache = HeaderCache::default();
    let toolchain = ToolchainInfo::default();
    let preprocessed = preprocess_document(content, None, config, &env, &toolchain, &mut cache);
    let labels = DocumentLabels::analyze_preprocessed(content, &preprocessed, config, |word| {
        is_known_register(word, config, registers)
    });
    DocumentAnalysis {
        version: 0,
        language_id: String::new(),
        main_path: None,
        resolved: ResolvedConfig {
            config: config.clone(),
            source: ConfigSource::Fallback,
        },
        compile_env: env,
        preprocessed,
        labels,
    }
}

// ---------------------------------------------------------------------------
// Basic protocol responses & shared helpers
// ---------------------------------------------------------------------------

/// Sends a JSON-RPC notification with serialized `params`.
///
/// # Errors
///
/// Returns `Err` if sending via `connection` fails.
///
/// # Panics
///
/// Panics if JSON serialization of `params` fails.
pub fn send_notif<T: Serialize>(connection: &Connection, method: &str, params: &T) -> Result<()> {
    let notif = lsp_server::Notification {
        method: method.to_string(),
        params: serde_json::to_value(params).unwrap(),
    };
    Ok(connection.sender.send(Message::Notification(notif))?)
}

/// Sends an empty, non-error (`null`) response indicating no information was available.
///
/// # Errors
///
/// Returns `Err` if the response fails to send via `connection`.
pub fn send_empty_resp(connection: &Connection, id: RequestId) -> Result<()> {
    let empty_resp = Response {
        id,
        result: Some(serde_json::Value::Null),
        error: None,
    };
    Ok(connection.sender.send(Message::Response(empty_resp))?)
}

/// Sends a `window/showMessage` notification to the client.
///
/// # Errors
///
/// Returns `Err` if sending via `connection` fails.
///
/// # Panics
///
/// Panics if JSON encoding of the notification fails.
pub fn send_notification(message: String, typ: MessageType, connection: &Connection) -> Result<()> {
    send_notif(
        connection,
        lsp_types::notification::ShowMessage::METHOD,
        &lsp_types::ShowMessageParams { typ, message },
    )
}

pub(crate) const fn pos_in_range_inclusive(pos: Position, range: Range) -> bool {
    pos.line == range.start.line
        && pos.character >= range.start.character
        && pos.character <= range.end.character
}

/// Finds the item whose range covers `pos`, preferring strictly interior hits
/// (`start <= char < end`) over boundary hits (`char == end`).
pub(crate) fn hit_at_position<T: Copy>(
    pos: Position,
    items: impl IntoIterator<Item = (Range, T)>,
) -> Option<T> {
    let mut boundary = None;
    for (range, item) in items {
        if pos_in_range_inclusive(pos, range) {
            if pos.character < range.end.character {
                return Some(item);
            }
            boundary = Some(item);
        }
    }
    boundary
}

pub(crate) fn is_arm_cond(s: &str) -> bool {
    matches!(
        s,
        "eq" | "ne"
            | "cs"
            | "hs"
            | "cc"
            | "lo"
            | "mi"
            | "pl"
            | "vs"
            | "vc"
            | "hi"
            | "ls"
            | "ge"
            | "lt"
            | "gt"
            | "le"
            | "al"
            | "nv"
    )
}

// ---------------------------------------------------------------------------
// Line index, UTF-16 <-> UTF-8 mapping & word extraction (via `line-index`)
// ---------------------------------------------------------------------------

/// Cached line-offset and UTF-16 wide-character index for a source document,
/// backed by `line_index::LineIndex` (SIMD-accelerated, O(1) ASCII fast-path).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextIndex(LineIndex);

impl Default for TextIndex {
    fn default() -> Self {
        Self::new("")
    }
}

impl TextIndex {
    #[must_use]
    pub fn new(text: &str) -> Self {
        Self(LineIndex::new(text))
    }

    /// Number of logical lines, matching `str::lines().count()`.
    #[must_use]
    pub fn line_count(&self, text: &str) -> u32 {
        if text.is_empty() {
            return 0;
        }
        let trimmed = text.strip_suffix('\n').unwrap_or(text);
        self.0.line_col(TextSize::of(trimmed)).line + 1
    }

    /// Returns 0-based `line` without trailing `\r`/`\n` in O(1).
    #[must_use]
    pub fn line_text<'a>(&self, text: &'a str, line: u32) -> Option<&'a str> {
        let range = self.0.line(line)?;
        let slice = &text[usize::from(range.start())..usize::from(range.end())];
        Some(slice.trim_end_matches(['\r', '\n']))
    }

    /// Returns the 0-based line number containing `byte_offset`.
    #[must_use]
    pub fn line_of(&self, byte_offset: usize) -> u32 {
        let clamped = TextSize::from(byte_offset.min(usize::from(self.0.len())) as u32);
        self.0.line_col(clamped).line
    }

    /// Converts a UTF-8 byte offset in the document to an LSP UTF-16 `Position`.
    #[must_use]
    pub fn position_at(&self, byte_offset: usize) -> Position {
        let clamped = TextSize::from(byte_offset.min(usize::from(self.0.len())) as u32);
        let lc = self.0.line_col(clamped);
        let wlc = self.0.to_wide(WideEncoding::Utf16, lc).unwrap_or(WideLineCol {
            line: lc.line,
            col: lc.col,
        });
        Position {
            line: wlc.line,
            character: wlc.col,
        }
    }

    /// Converts an LSP UTF-16 `Position` into a UTF-8 byte index within that line.
    #[must_use]
    pub fn line_col_to_byte(&self, text: &str, pos: Position) -> usize {
        let Some(line) = self.line_text(text, pos.line) else {
            return 0;
        };
        self.0
            .to_utf8(
                WideEncoding::Utf16,
                WideLineCol {
                    line: pos.line,
                    col: pos.character,
                },
            )
            .map_or(line.len(), |lc| (lc.col as usize).min(line.len()))
    }

    /// Converts a UTF-8 byte offset on `line` into an LSP UTF-16 column offset.
    #[must_use]
    pub fn line_byte_to_utf16(&self, line: u32, byte_col: usize) -> u32 {
        self.0
            .to_wide(
                WideEncoding::Utf16,
                LineCol {
                    line,
                    col: byte_col as u32,
                },
            )
            .map_or(byte_col as u32, |w| w.col)
    }

    /// Builds a single-line LSP UTF-16 `Range` from UTF-8 byte offsets on `line`.
    #[must_use]
    pub fn line_utf16_range(&self, line: u32, start_byte: usize, end_byte: usize) -> Range {
        Range {
            start: Position {
                line,
                character: self.line_byte_to_utf16(line, start_byte),
            },
            end: Position {
                line,
                character: self.line_byte_to_utf16(line, end_byte),
            },
        }
    }

    /// Returns the LSP UTF-16 `Position` at the end of `line` (excluding `\r`/`\n`).
    #[must_use]
    pub fn line_end_position(&self, text: &str, line: u32) -> Position {
        let len = self.line_text(text, line).map_or(0, str::len);
        Position {
            line,
            character: self.line_byte_to_utf16(line, len),
        }
    }

    /// Returns the identifier/dotted word under `pos` and the cursor's byte offset into it.
    #[must_use]
    pub fn word_at_position<'a>(&self, text: &'a str, pos: Position) -> (&'a str, usize) {
        let Some(line) = self.line_text(text, pos.line) else {
            return ("", 0);
        };
        let cursor_byte = self.line_col_to_byte(text, pos);
        let is_ident_char = |c: char| c.is_alphanumeric() || c == '_' || c == '.';
        let start = line[..cursor_byte]
            .char_indices()
            .rfind(|&(_, c)| !is_ident_char(c))
            .map_or(0, |(i, c)| i + c.len_utf8());
        let end = line[cursor_byte..]
            .char_indices()
            .find(|&(_, c)| !is_ident_char(c))
            .map_or(line.len(), |(i, _)| cursor_byte + i);
        (&line[start..end], cursor_byte - start)
    }
}

// ---------------------------------------------------------------------------
// URI <-> filesystem path conversion
// ---------------------------------------------------------------------------

pub enum UriConversion {
    Canonicalized(PathBuf),
    Unchecked(PathBuf),
}

/// Converts an LSP `Uri` into a filesystem `PathBuf`, canonicalizing via `dunce` when it exists.
#[must_use]
pub fn process_uri(uri: &Uri) -> UriConversion {
    let path = url::Url::parse(uri.as_str())
        .ok()
        .and_then(|u| u.to_file_path().ok())
        .unwrap_or_else(|| PathBuf::from(uri.path().as_str()));

    dunce::canonicalize(&path).map_or(UriConversion::Unchecked(path), UriConversion::Canonicalized)
}

/// Extracts a `PathBuf` from an LSP `Uri` (canonicalized when it exists on disk).
#[must_use]
pub fn uri_to_path(uri: &Uri) -> PathBuf {
    match process_uri(uri) {
        UriConversion::Canonicalized(p) | UriConversion::Unchecked(p) => p,
    }
}

/// Converts a filesystem `Path` to a percent-encoded `file://` `Uri`.
#[must_use]
pub fn path_to_uri(path: &Path) -> Option<Uri> {
    let url = url::Url::from_file_path(path).ok()?;
    Uri::from_str(url.as_str()).ok()
}
