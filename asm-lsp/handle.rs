//! Thin LSP request and notification dispatcher.
//!
//! All text-document features share the cached [`crate::DocumentAnalysis`] snapshot
//! via [`crate::get_or_analyze_document`] so repeated requests on the same document
//! version complete in O(1) without redundant preprocessing or compile-DB rescans.

use std::path::Path;

use anyhow::Result;
use compile_commands::{CompilationDatabase, SourceFile};
use log::{error, info, warn};
use lsp_server::{Connection, Message, Notification, Request, RequestId, Response};
use lsp_types::{
    Diagnostic, DidChangeTextDocumentParams, DidCloseTextDocumentParams, DidOpenTextDocumentParams,
    DocumentDiagnosticReport, DocumentDiagnosticReportResult, DocumentSymbolResponse,
    FullDocumentDiagnosticReport, PublishDiagnosticsParams, Range,
    RelatedFullDocumentDiagnosticReport, TextDocumentIdentifier, Uri,
    notification::{
        DidChangeTextDocument, DidCloseTextDocument, DidOpenTextDocument, DidSaveTextDocument,
        Notification as _, PublishDiagnostics,
    },
    request::{
        Completion, DocumentDiagnosticRequest, DocumentHighlightRequest, DocumentSymbolRequest,
        GotoDefinition, HoverRequest, PrepareRenameRequest, References, Rename,
        Request as RequestMessage, SemanticTokensFullRequest, SignatureHelpRequest,
    },
};
use serde::{Deserialize, Serialize};

use crate::{
    Config, ConfigOptions, ConfigSource, DocumentStore, RootConfig, ServerStore,
    apply_compile_cmd_with_content, default_empty_compile_cmd, get_comp_resp_analyzed,
    get_compile_cmd_for_req, get_compile_db_for_path, get_document_highlight_resp_analyzed,
    get_document_symbols_analyzed, get_goto_def_resp_analyzed, get_hover_resp_analyzed,
    get_or_analyze_document, get_prepare_rename_resp_analyzed, get_ref_resp_analyzed,
    get_rename_resp_analyzed, get_semantic_tokens_resp_analyzed, get_sig_help_resp_analyzed,
    infer_config_from_compile_cmd, resolve_compile_entry_path, resolve_config_with_db,
    send_empty_resp, send_notif, uri_to_path,
};

const ACTIVE_CONFIG_METHOD: &str = "asm-lsp/activeConfig";
const INACTIVE_REGIONS_METHOD: &str = "asm-lsp/inactiveRegions";

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ActiveConfigParams {
    uri: Uri,
    language_id: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ActiveConfigResponse {
    arch: String,
    assembler: String,
    source: ConfigSource,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct InactiveRegionsParams {
    text_document: TextDocumentIdentifier,
    regions: Vec<Range>,
}

macro_rules! cast_req {
    ($req:expr, $r:ty) => {{
        let Ok(request) = $req.extract::<<$r as RequestMessage>::Params>(<$r>::METHOD) else {
            error!("Failed to cast request of type {}", <$r>::METHOD);
            return Ok(());
        };
        request
    }};
}

macro_rules! cast_notif {
    ($notif:expr, $r:ty) => {{
        let Ok(notification) =
            $notif.extract::<<$r as lsp_types::notification::Notification>::Params>(<$r>::METHOD)
        else {
            error!("Failed to cast notification of type {}", <$r>::METHOD);
            return Ok(());
        };
        notification
    }};
}

fn send_json_resp<T: Serialize>(connection: &Connection, id: RequestId, value: &T) -> Result<()> {
    let result = serde_json::to_value(value).unwrap();
    let resp = Response {
        id,
        result: Some(result),
        error: None,
    };
    Ok(connection.sender.send(Message::Response(resp))?)
}

fn send_opt_resp<T: Serialize>(
    connection: &Connection,
    id: RequestId,
    value: Option<T>,
) -> Result<()> {
    match value {
        Some(v) => send_json_resp(connection, id, &v),
        None => send_empty_resp(connection, id),
    }
}

/// Dispatches incoming LSP requests to their feature handlers.
///
/// # Errors
///
/// Returns `Err` if sending a response via `connection` fails.
///
/// # Panics
///
/// Panics if JSON serialization of a response fails.
pub fn handle_request(
    req: Request,
    connection: &Connection,
    config: &RootConfig,
    doc_store: &mut DocumentStore,
    store: &mut ServerStore,
) -> Result<()> {
    let start = std::time::Instant::now();
    let method = req.method.clone();

    match method.as_str() {
        HoverRequest::METHOD => {
            let (id, params) = cast_req!(req, HoverRequest);
            let uri = &params.text_document_position_params.text_document.uri;
            let resp = get_or_analyze_document(uri, config, doc_store, store).and_then(|analysis| {
                let text = doc_store.text_store.get_document(uri)?.get_content(None);
                get_hover_resp_analyzed(&params, text, &analysis, store)
            });
            send_opt_resp(connection, id, resp)?;
        }
        Completion::METHOD => {
            let (id, params) = cast_req!(req, Completion);
            let uri = &params.text_document_position.text_document.uri;
            let resp = get_or_analyze_document(uri, config, doc_store, store).and_then(|analysis| {
                let text = doc_store.text_store.get_document(uri)?.get_content(None);
                get_comp_resp_analyzed(
                    text,
                    &params,
                    &analysis,
                    &store.completion_items,
                    analysis.main_path.as_deref(),
                    store.client_supports_snippets,
                )
            });
            send_opt_resp(connection, id, resp)?;
        }
        GotoDefinition::METHOD => {
            let (id, params) = cast_req!(req, GotoDefinition);
            let uri = &params.text_document_position_params.text_document.uri;
            let resp = get_or_analyze_document(uri, config, doc_store, store)
                .and_then(|analysis| get_goto_def_resp_analyzed(&analysis, &params));
            send_opt_resp(connection, id, resp)?;
        }
        DocumentSymbolRequest::METHOD => {
            let (id, params) = cast_req!(req, DocumentSymbolRequest);
            let uri = &params.text_document.uri;
            let resp = get_or_analyze_document(uri, config, doc_store, store).and_then(|analysis| {
                let text = doc_store.text_store.get_document(uri)?.get_content(None);
                Some(DocumentSymbolResponse::Nested(
                    get_document_symbols_analyzed(text, &analysis),
                ))
            });
            send_opt_resp(connection, id, resp)?;
        }
        DocumentHighlightRequest::METHOD => {
            let (id, params) = cast_req!(req, DocumentHighlightRequest);
            let uri = &params.text_document_position_params.text_document.uri;
            let resp = get_or_analyze_document(uri, config, doc_store, store)
                .and_then(|analysis| get_document_highlight_resp_analyzed(&params, &analysis));
            send_opt_resp(connection, id, resp)?;
        }
        PrepareRenameRequest::METHOD => {
            let (id, params) = cast_req!(req, PrepareRenameRequest);
            let uri = &params.text_document.uri;
            let resp = get_or_analyze_document(uri, config, doc_store, store)
                .and_then(|analysis| get_prepare_rename_resp_analyzed(&params, &analysis));
            send_opt_resp(connection, id, resp)?;
        }
        Rename::METHOD => {
            let (id, params) = cast_req!(req, Rename);
            let uri = &params.text_document_position.text_document.uri;
            let resp = get_or_analyze_document(uri, config, doc_store, store)
                .and_then(|analysis| get_rename_resp_analyzed(&params, &analysis));
            send_opt_resp(connection, id, resp)?;
        }
        SemanticTokensFullRequest::METHOD => {
            let (id, params) = cast_req!(req, SemanticTokensFullRequest);
            let uri = &params.text_document.uri;
            let resp = get_or_analyze_document(uri, config, doc_store, store)
                .map(|analysis| get_semantic_tokens_resp_analyzed(&analysis));
            send_opt_resp(connection, id, resp)?;
        }
        SignatureHelpRequest::METHOD => {
            let (id, params) = cast_req!(req, SignatureHelpRequest);
            let uri = &params.text_document_position_params.text_document.uri;
            let resp = get_or_analyze_document(uri, config, doc_store, store).and_then(|analysis| {
                let text = doc_store.text_store.get_document(uri)?.get_content(None);
                get_sig_help_resp_analyzed(
                    text,
                    &params,
                    &analysis,
                    &store.names_to_info.instructions,
                )
            });
            send_opt_resp(connection, id, resp)?;
        }
        References::METHOD => {
            let (id, params) = cast_req!(req, References);
            let uri = &params.text_document_position.text_document.uri;
            let resp = get_or_analyze_document(uri, config, doc_store, store)
                .map(|analysis| get_ref_resp_analyzed(&params, &analysis));
            send_opt_resp(connection, id, resp)?;
        }
        DocumentDiagnosticRequest::METHOD => {
            let (id, params) = cast_req!(req, DocumentDiagnosticRequest);
            let uri = &params.text_document.uri;
            let diagnostics = compute_document_diagnostics(uri, config, doc_store, store);
            let report = DocumentDiagnosticReportResult::Report(DocumentDiagnosticReport::Full(
                RelatedFullDocumentDiagnosticReport {
                    related_documents: None,
                    full_document_diagnostic_report: FullDocumentDiagnosticReport {
                        result_id: None,
                        items: diagnostics,
                    },
                },
            ));
            send_json_resp(connection, id, &report)?;
        }
        ACTIVE_CONFIG_METHOD => {
            let id = req.id;
            match serde_json::from_value::<ActiveConfigParams>(req.params) {
                Ok(params) => {
                    let lang_id = params.language_id.as_deref().or_else(|| {
                        doc_store
                            .text_store
                            .get_document(&params.uri)
                            .map(lsp_textdocument::FullTextDocument::language_id)
                    });
                    let req_path = uri_to_path(&params.uri);
                    let db = get_compile_db_for_path(&req_path, store);
                    let resolved = resolve_config_with_db(config, &req_path, lang_id, &db);
                    let resp_body = ActiveConfigResponse {
                        arch: resolved.config.instruction_set.to_string(),
                        assembler: resolved.config.assembler.to_string(),
                        source: resolved.source,
                    };
                    send_json_resp(connection, id, &resp_body)?;
                }
                Err(e) => {
                    error!("Failed to parse {ACTIVE_CONFIG_METHOD} params: {e}");
                    send_empty_resp(connection, id)?;
                }
            }
        }
        _ => {
            warn!("Unsupported request method: {method:?}");
            return Ok(());
        }
    }

    info!("{method} request serviced in {}ms", start.elapsed().as_millis());
    Ok(())
}

/// Dispatches incoming LSP notifications.
///
/// # Errors
///
/// Returns `Err` if publishing diagnostics via `connection` fails.
///
/// # Panics
///
/// Panics if JSON encoding of notification params fails.
pub fn handle_notification(
    notif: Notification,
    connection: &Connection,
    doc_store: &mut DocumentStore,
    config: &RootConfig,
    store: &mut ServerStore,
) -> Result<()> {
    let start = std::time::Instant::now();
    match notif.method.as_str() {
        DidOpenTextDocument::METHOD => {
            let params = cast_notif!(notif, DidOpenTextDocument);
            handle_did_open_text_document_notification(&params, doc_store);
            publish_inactive_regions(
                connection,
                &params.text_document.uri,
                config,
                doc_store,
                store,
            )?;
            info!(
                "{} notification serviced in {}ms",
                DidOpenTextDocument::METHOD,
                start.elapsed().as_millis()
            );
        }
        DidChangeTextDocument::METHOD => {
            let params = cast_notif!(notif, DidChangeTextDocument);
            handle_did_change_text_document_notification(&params, doc_store);
            publish_inactive_regions(
                connection,
                &params.text_document.uri,
                config,
                doc_store,
                store,
            )?;
            info!(
                "{} notification serviced in {}ms",
                DidChangeTextDocument::METHOD,
                start.elapsed().as_millis()
            );
        }
        DidCloseTextDocument::METHOD => {
            let params = cast_notif!(notif, DidCloseTextDocument);
            handle_did_close_text_document_notification(&params, doc_store);
            send_inactive_regions(connection, &params.text_document.uri, Vec::new())?;
            if !store.client_supports_pull_diagnostics {
                publish_diagnostics(connection, &params.text_document.uri, Vec::new())?;
            }
            info!(
                "{} notification serviced in {}ms",
                DidCloseTextDocument::METHOD,
                start.elapsed().as_millis()
            );
        }
        DidSaveTextDocument::METHOD => {
            let params = cast_notif!(notif, DidSaveTextDocument);
            publish_inactive_regions(
                connection,
                &params.text_document.uri,
                config,
                doc_store,
                store,
            )?;
            if !store.client_supports_pull_diagnostics {
                let diagnostics = compute_document_diagnostics(
                    &params.text_document.uri,
                    config,
                    doc_store,
                    store,
                );
                publish_diagnostics(connection, &params.text_document.uri, diagnostics)?;
                info!(
                    "Published diagnostics on save in {}ms",
                    start.elapsed().as_millis()
                );
            }
        }
        method => warn!("Unsupported notification method: {method:?}"),
    }
    Ok(())
}

fn compute_document_diagnostics(
    uri: &Uri,
    config: &RootConfig,
    doc_store: &DocumentStore,
    store: &mut ServerStore,
) -> Vec<Diagnostic> {
    let doc = doc_store.text_store.get_document(uri);
    let lang_id = doc.map(lsp_textdocument::FullTextDocument::language_id);
    let req_path = uri_to_path(uri);
    let db = get_compile_db_for_path(&req_path, store);
    let resolved = resolve_config_with_db(config, &req_path, lang_id, &db);
    let project_config = &resolved.config;
    if !project_config
        .opts
        .as_ref()
        .and_then(|o| o.diagnostics)
        .unwrap_or(false)
    {
        return Vec::new();
    }

    let compile_cmds = get_compile_cmd_for_req(project_config, &req_path, &db);
    let doc_content = doc.map(|d| d.get_content(None));
    collect_diagnostics_for_path(
        uri,
        &req_path,
        project_config,
        resolved.source,
        &compile_cmds,
        doc_content,
    )
}

/// Collects diagnostics for `uri` using the live in-memory buffer when `doc_content` is `Some`.
#[must_use]
pub fn collect_diagnostics(
    uri: &Uri,
    cfg: &Config,
    source: ConfigSource,
    compile_cmds: &CompilationDatabase,
    doc_content: Option<&str>,
) -> Vec<Diagnostic> {
    let req_path = uri_to_path(uri);
    collect_diagnostics_for_path(uri, &req_path, cfg, source, compile_cmds, doc_content)
}

fn collect_diagnostics_for_path(
    uri: &Uri,
    req_source_path: &Path,
    cfg: &Config,
    source: ConfigSource,
    compile_cmds: &CompilationDatabase,
    doc_content: Option<&str>,
) -> Vec<Diagnostic> {
    if doc_content.is_none()
        && (uri.scheme().is_some_and(|s| s.as_str() != "file") || !req_source_path.exists())
    {
        return Vec::new();
    }

    let mut has_entries = false;
    let mut diagnostics = Vec::new();
    for entry in compile_cmds {
        let path_matches = match entry.file {
            SourceFile::File(_) => {
                resolve_compile_entry_path(entry).is_some_and(|p| p == req_source_path)
            }
            SourceFile::All => true,
        };
        if !path_matches {
            continue;
        }
        if source == ConfigSource::LanguageMode
            && let (Some(arch), _) = infer_config_from_compile_cmd(entry)
            && !cfg.is_isa_enabled(arch)
        {
            continue;
        }
        has_entries = true;
        apply_compile_cmd_with_content(cfg, &mut diagnostics, uri, req_source_path, entry, doc_content);
    }

    if !has_entries
        && matches!(
            cfg.opts,
            Some(ConfigOptions {
                default_diagnostics: Some(true),
                ..
            })
        )
    {
        info!(
            "No applicable user-provided commands for {}. Applying default compile command for {}",
            uri.path().as_str(),
            cfg.instruction_set
        );
        apply_compile_cmd_with_content(
            cfg,
            &mut diagnostics,
            uri,
            req_source_path,
            &default_empty_compile_cmd(),
            doc_content,
        );
    }

    diagnostics
}

fn send_inactive_regions(
    connection: &Connection,
    uri: &Uri,
    regions: Vec<Range>,
) -> Result<()> {
    send_notif(
        connection,
        INACTIVE_REGIONS_METHOD,
        &InactiveRegionsParams {
            text_document: TextDocumentIdentifier { uri: uri.clone() },
            regions,
        },
    )
}

fn publish_inactive_regions(
    connection: &Connection,
    uri: &Uri,
    config: &RootConfig,
    doc_store: &mut DocumentStore,
    store: &mut ServerStore,
) -> Result<()> {
    let regions = get_or_analyze_document(uri, config, doc_store, store)
        .and_then(|analysis| {
            let text = doc_store.text_store.get_document(uri)?.get_content(None);
            Some(analysis.preprocessed.inactive_region_ranges(text))
        })
        .unwrap_or_default();
    send_inactive_regions(connection, uri, regions)
}

/// Sends a `textDocument/publishDiagnostics` notification to the client.
///
/// # Errors
///
/// Returns `Err` if sending via `connection` fails.
///
/// # Panics
///
/// Panics if JSON encoding fails.
pub fn publish_diagnostics(
    connection: &Connection,
    uri: &Uri,
    diagnostics: Vec<Diagnostic>,
) -> Result<()> {
    send_notif(
        connection,
        PublishDiagnostics::METHOD,
        &PublishDiagnosticsParams {
            uri: uri.clone(),
            diagnostics,
            version: None,
        },
    )
}

fn sync_doc<T: Serialize>(method: &str, params: &T, uri: &Uri, doc_store: &mut DocumentStore) {
    let raw_params = serde_json::to_value(params).unwrap();
    doc_store.text_store.listen(method, &raw_params);
    doc_store.analysis_cache.remove(uri);
}

/// Handles `textDocument/didOpen` notifications.
///
/// # Panics
///
/// Panics if JSON encoding of `params` fails.
pub fn handle_did_open_text_document_notification(
    params: &DidOpenTextDocumentParams,
    doc_store: &mut DocumentStore,
) {
    sync_doc(
        DidOpenTextDocument::METHOD,
        params,
        &params.text_document.uri,
        doc_store,
    );
}

/// Handles `textDocument/didChange` notifications, invalidating the cached analysis so the
/// next request lazily re-preprocesses and re-indexes the updated buffer.
///
/// # Panics
///
/// Panics if JSON encoding of `params` fails.
pub fn handle_did_change_text_document_notification(
    params: &DidChangeTextDocumentParams,
    doc_store: &mut DocumentStore,
) {
    sync_doc(
        DidChangeTextDocument::METHOD,
        params,
        &params.text_document.uri,
        doc_store,
    );
}

/// Handles `textDocument/didClose` notifications.
///
/// # Panics
///
/// Panics if JSON encoding of `params` fails.
pub fn handle_did_close_text_document_notification(
    params: &DidCloseTextDocumentParams,
    doc_store: &mut DocumentStore,
) {
    sync_doc(
        DidCloseTextDocument::METHOD,
        params,
        &params.text_document.uri,
        doc_store,
    );
}
