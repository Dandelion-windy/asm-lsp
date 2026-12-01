use anyhow::Result;
use compile_commands::{CompilationDatabase, SourceFile};
use log::{error, info, warn};
use lsp_server::{Connection, Message, Notification, Request, RequestId, Response};
use lsp_types::{
    CompletionParams, Diagnostic, DidChangeTextDocumentParams, DidCloseTextDocumentParams,
    DidOpenTextDocumentParams, DocumentDiagnosticReport, DocumentDiagnosticReportResult,
    DocumentHighlightParams, DocumentSymbolParams, DocumentSymbolResponse,
    FullDocumentDiagnosticReport, GotoDefinitionParams, HoverParams, PublishDiagnosticsParams,
    ReferenceParams, RelatedFullDocumentDiagnosticReport, RenameParams, SemanticTokensParams,
    SignatureHelpParams, TextDocumentPositionParams, Uri,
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
use lsp_textdocument::FullTextDocument;
use serde::{Deserialize, Serialize};
use tree_sitter::Parser;

use crate::{
    CompletionItems, Config, ConfigOptions, ConfigSource, DocumentStore, NameToInstructionMap,
    NameToRegisterMap, ResolvedConfig, RootConfig, ServerStore, TreeEntry, UriConversion,
    apply_compile_cmd_with_content, get_comp_resp, get_compile_cmd_for_req,
    get_compile_cmds_for_uri, get_default_compile_cmd, get_document_highlight_resp,
    get_document_symbols, get_goto_def_resp, get_hover_resp, get_prepare_rename_resp, get_ref_resp,
    get_rename_resp, get_semantic_tokens_resp, get_sig_help_resp, get_word_from_pos_params,
    infer_config_from_compile_cmd, process_uri, resolve_compile_entry_path, resolve_config,
    send_empty_resp, text_doc_change_to_ts_edit,
};

const ACTIVE_CONFIG_METHOD: &str = "asm-lsp/activeConfig";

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

fn resolve_doc_config(
    root_config: &RootConfig,
    uri: &Uri,
    language_id_override: Option<&str>,
    doc_store: &DocumentStore,
    store: &ServerStore,
) -> (ResolvedConfig, CompilationDatabase) {
    let lang_id = language_id_override.or_else(|| {
        doc_store
            .text_store
            .get_document(uri)
            .map(FullTextDocument::language_id)
    });
    let compile_cmds = get_compile_cmds_for_uri(uri, store);
    let resolved = resolve_config(root_config, uri, lang_id, &compile_cmds);
    (resolved, compile_cmds)
}

// A bug in Neovim can cause client->server RPC messages to be corrupted. If this
// happens, log the error and return instead of panicking.
macro_rules! cast_req {
    ($req:expr, $r:ty) => {{
        let Ok(request) = cast_req::<$r>($req) else {
            error!("Failed to cast request of type {}", <$r>::METHOD);
            return Ok(());
        };
        request
    }};
}

macro_rules! cast_notif {
    ($notif:expr, $r:ty) => {{
        let Ok(notification) = cast_notif::<$r>($notif) else {
            error!("Failed to cast notification of type {}", <$r>::METHOD);
            return Ok(());
        };
        notification
    }};
}

/// Handles `Request`s from the lsp client
///
/// # Errors
///
/// Returns errors from any of the handler functions. The majority of error sources
/// are failures to send a response via `connection`
///
/// # Panics
///
/// Panics if JSON encoding of a response fails, a json request fails to cast into
/// its equivalent in memory struct, or the server detects it is in an invalid state
pub fn handle_request(
    req: Request,
    connection: &Connection,
    config: &RootConfig,
    doc_store: &mut DocumentStore,
    store: &ServerStore,
) -> Result<()> {
    let start = std::time::Instant::now();
    match req.method.as_str() {
        HoverRequest::METHOD => {
            let (id, params) = cast_req!(req, HoverRequest);
            let (resolved, _) = resolve_doc_config(
                config,
                &params.text_document_position_params.text_document.uri,
                None,
                doc_store,
                store,
            );
            handle_hover_request(
                connection,
                id,
                &resolved.config,
                &params,
                doc_store,
                store,
            )?;
            info!(
                "{} request serviced in {}ms",
                HoverRequest::METHOD,
                start.elapsed().as_millis()
            );
        }
        Completion::METHOD => {
            let (id, params) = cast_req!(req, Completion);
            let (resolved, _) = resolve_doc_config(
                config,
                &params.text_document_position.text_document.uri,
                None,
                doc_store,
                store,
            );
            handle_completion_request(
                connection,
                id,
                &params,
                &resolved.config,
                doc_store,
                &store.completion_items,
            )?;
            info!(
                "{} request serviced in {}ms",
                Completion::METHOD,
                start.elapsed().as_millis()
            );
        }
        GotoDefinition::METHOD => {
            let (id, params) = cast_req!(req, GotoDefinition);
            let (resolved, _) = resolve_doc_config(
                config,
                &params.text_document_position_params.text_document.uri,
                None,
                doc_store,
                store,
            );
            handle_goto_def_request(
                connection,
                id,
                &params,
                &resolved.config,
                doc_store,
                &store.names_to_info.registers,
            )?;
            info!(
                "{} request serviced in {}ms",
                GotoDefinition::METHOD,
                start.elapsed().as_millis()
            );
        }
        DocumentSymbolRequest::METHOD => {
            let (id, params) = cast_req!(req, DocumentSymbolRequest);
            let (resolved, _) = resolve_doc_config(
                config,
                &params.text_document.uri,
                None,
                doc_store,
                store,
            );
            handle_document_symbols_request(
                connection,
                id,
                &params,
                &resolved.config,
                doc_store,
                &store.names_to_info.registers,
            )?;
            info!(
                "{} request serviced in {}ms",
                DocumentSymbolRequest::METHOD,
                start.elapsed().as_millis()
            );
        }
        DocumentHighlightRequest::METHOD => {
            let (id, params) = cast_req!(req, DocumentHighlightRequest);
            let (resolved, _) = resolve_doc_config(
                config,
                &params.text_document_position_params.text_document.uri,
                None,
                doc_store,
                store,
            );
            handle_document_highlight_request(
                connection,
                id,
                &params,
                &resolved.config,
                doc_store,
                &store.names_to_info.registers,
            )?;
            info!(
                "{} request serviced in {}ms",
                DocumentHighlightRequest::METHOD,
                start.elapsed().as_millis()
            );
        }
        PrepareRenameRequest::METHOD => {
            let (id, params) = cast_req!(req, PrepareRenameRequest);
            let (resolved, _) = resolve_doc_config(
                config,
                &params.text_document.uri,
                None,
                doc_store,
                store,
            );
            handle_prepare_rename_request(
                connection,
                id,
                &params,
                &resolved.config,
                doc_store,
                &store.names_to_info.registers,
            )?;
            info!(
                "{} request serviced in {}ms",
                PrepareRenameRequest::METHOD,
                start.elapsed().as_millis()
            );
        }
        Rename::METHOD => {
            let (id, params) = cast_req!(req, Rename);
            let (resolved, _) = resolve_doc_config(
                config,
                &params.text_document_position.text_document.uri,
                None,
                doc_store,
                store,
            );
            handle_rename_request(
                connection,
                id,
                &params,
                &resolved.config,
                doc_store,
                &store.names_to_info.registers,
            )?;
            info!(
                "{} request serviced in {}ms",
                Rename::METHOD,
                start.elapsed().as_millis()
            );
        }
        SemanticTokensFullRequest::METHOD => {
            let (id, params) = cast_req!(req, SemanticTokensFullRequest);
            let (resolved, _) = resolve_doc_config(
                config,
                &params.text_document.uri,
                None,
                doc_store,
                store,
            );
            handle_semantic_tokens_request(
                connection,
                id,
                &params,
                &resolved.config,
                doc_store,
                &store.names_to_info.registers,
            )?;
            info!(
                "{} request serviced in {}ms",
                SemanticTokensFullRequest::METHOD,
                start.elapsed().as_millis()
            );
        }
        SignatureHelpRequest::METHOD => {
            let (id, params) = cast_req!(req, SignatureHelpRequest);
            let (resolved, _) = resolve_doc_config(
                config,
                &params.text_document_position_params.text_document.uri,
                None,
                doc_store,
                store,
            );
            handle_signature_help_request(
                connection,
                id,
                &params,
                &resolved.config,
                doc_store,
                &store.names_to_info.instructions,
            )?;
            info!(
                "{} request serviced in {}ms",
                SignatureHelpRequest::METHOD,
                start.elapsed().as_millis()
            );
        }
        References::METHOD => {
            let (id, params) = cast_req!(req, References);
            let (resolved, _) = resolve_doc_config(
                config,
                &params.text_document_position.text_document.uri,
                None,
                doc_store,
                store,
            );
            handle_references_request(
                connection,
                id,
                &params,
                &resolved.config,
                doc_store,
                &store.names_to_info.registers,
            )?;
            info!(
                "{} request serviced in {}ms",
                References::METHOD,
                start.elapsed().as_millis()
            );
        }
        DocumentDiagnosticRequest::METHOD => {
            let (id, params) = cast_req!(req, DocumentDiagnosticRequest);
            let (resolved, discovered_cmds) = resolve_doc_config(
                config,
                &params.text_document.uri,
                None,
                doc_store,
                store,
            );
            let project_config = &resolved.config;
            // Ok to unwrap, this should never be `None`
            let diagnostics = if project_config.opts.as_ref().unwrap().diagnostics.unwrap() {
                let compile_cmds = get_compile_cmd_for_req(
                    config,
                    &params.text_document.uri,
                    &discovered_cmds,
                );
                info!(
                    "Selected compile command(s) for request: {:?}",
                    compile_cmds
                );
                let doc_content = doc_store
                    .text_store
                    .get_document(&params.text_document.uri)
                    .map(|d| d.get_content(None));
                collect_diagnostics(
                    &params.text_document.uri,
                    project_config,
                    resolved.source,
                    &compile_cmds,
                    doc_content,
                )
            } else {
                Vec::new()
            };

            let report = DocumentDiagnosticReportResult::Report(DocumentDiagnosticReport::Full(
                RelatedFullDocumentDiagnosticReport {
                    related_documents: None,
                    full_document_diagnostic_report: FullDocumentDiagnosticReport {
                        result_id: None,
                        items: diagnostics,
                    },
                },
            ));
            let result = serde_json::to_value(report).unwrap();
            let resp = Response {
                id,
                result: Some(result),
                error: None,
            };
            connection.sender.send(Message::Response(resp))?;
            info!(
                "{} request serviced in {}ms",
                DocumentDiagnosticRequest::METHOD,
                start.elapsed().as_millis()
            );
        }
        ACTIVE_CONFIG_METHOD => {
            let id = req.id;
            match serde_json::from_value::<ActiveConfigParams>(req.params) {
                Ok(params) => {
                    let (resolved, _) = resolve_doc_config(
                        config,
                        &params.uri,
                        params.language_id.as_deref(),
                        doc_store,
                        store,
                    );
                    let resp_body = ActiveConfigResponse {
                        arch: resolved.config.instruction_set.to_string(),
                        assembler: resolved.config.assembler.to_string(),
                        source: resolved.source,
                    };
                    let result = serde_json::to_value(resp_body).unwrap();
                    let resp = Response {
                        id,
                        result: Some(result),
                        error: None,
                    };
                    connection.sender.send(Message::Response(resp))?;
                }
                Err(e) => {
                    error!("Failed to parse {ACTIVE_CONFIG_METHOD} params: {e}");
                    send_empty_resp(connection, id)?;
                }
            }
        }
        method => warn!("Invalid request format: {method:?}"),
    }

    Ok(())
}

/// Handles `Notification`s from the lsp client
///
/// # Errors
///
/// Returns errors from any of the handler functions.
///
/// # Panics
///
/// Panics if JSON encoding of a response fails, a json request fails to cast into
/// its equivalent in memory struct, or the server detects it is in an invalid state
pub fn handle_notification(
    notif: Notification,
    connection: &Connection,
    doc_store: &mut DocumentStore,
    config: &RootConfig,
    store: &ServerStore,
) -> Result<()> {
    let start = std::time::Instant::now();
    match notif.method.as_str() {
        DidOpenTextDocument::METHOD => {
            let params = cast_notif!(notif, DidOpenTextDocument);
            handle_did_open_text_document_notification(&params, doc_store);
            info!(
                "{} notification serviced in {}ms",
                DidOpenTextDocument::METHOD,
                start.elapsed().as_millis()
            );
        }
        DidChangeTextDocument::METHOD => {
            let params = cast_notif!(notif, DidChangeTextDocument);
            handle_did_change_text_document_notification(&params, doc_store)?;
            info!(
                "{} notification serviced in {}ms",
                DidChangeTextDocument::METHOD,
                start.elapsed().as_millis()
            );
        }
        DidCloseTextDocument::METHOD => {
            let params = cast_notif!(notif, DidCloseTextDocument);
            handle_did_close_text_document_notification(&params, doc_store);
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
            if !store.client_supports_pull_diagnostics {
                let (resolved, discovered_cmds) = resolve_doc_config(
                    config,
                    &params.text_document.uri,
                    None,
                    doc_store,
                    store,
                );
                let project_config = &resolved.config;
                // Ok to unwrap, this should never be `None`
                if project_config.opts.as_ref().unwrap().diagnostics.unwrap() {
                    let compile_cmds = get_compile_cmd_for_req(
                        config,
                        &params.text_document.uri,
                        &discovered_cmds,
                    );
                    info!(
                        "Selected compile command(s) for request: {:?}",
                        compile_cmds
                    );
                    let doc_content = doc_store
                        .text_store
                        .get_document(&params.text_document.uri)
                        .map(|d| d.get_content(None));
                    let diagnostics = collect_diagnostics(
                        &params.text_document.uri,
                        project_config,
                        resolved.source,
                        &compile_cmds,
                        doc_content,
                    );
                    publish_diagnostics(connection, &params.text_document.uri, diagnostics)?;
                    info!(
                        "Published diagnostics on save in {}ms",
                        start.elapsed().as_millis()
                    );
                }
            }
        }
        method => warn!("Invalid notification format: {method:?}"),
    }
    Ok(())
}

fn cast_req<R>(req: Request) -> Result<(RequestId, R::Params)>
where
    R: lsp_types::request::Request,
    R::Params: serde::de::DeserializeOwned,
{
    match req.extract(R::METHOD) {
        Ok(value) => Ok(value),
        // Fixme please
        Err(e) => Err(anyhow::anyhow!("Error: {e}")),
    }
}

fn cast_notif<R>(notif: Notification) -> Result<R::Params>
where
    R: lsp_types::notification::Notification,
    R::Params: serde::de::DeserializeOwned,
{
    match notif.extract(R::METHOD) {
        Ok(value) => Ok(value),
        // Fixme please
        Err(e) => Err(anyhow::anyhow!("Error: {e}")),
    }
}

/// Handles hover requests
///
/// # Errors
///
/// Returns 'Err' if the response fails to send via `connection`
///
/// # Panics
///
/// Panics if JSON encoding of a response fails
pub fn handle_hover_request(
    connection: &Connection,
    id: RequestId,
    config: &Config,
    params: &HoverParams,
    doc_store: &mut DocumentStore,
    store: &ServerStore,
) -> Result<()> {
    let (word, cursor_offset) = if let Some(doc) = doc_store
        .text_store
        .get_document(&params.text_document_position_params.text_document.uri)
    {
        get_word_from_pos_params(doc, &params.text_document_position_params)
    } else {
        return send_empty_resp(connection, id);
    };

    // needed to appease the borrow checker, since `word` is a reference to owned
    // data inside `doc_store.text_store`, which we're passing as mutable
    let word = word.to_string();
    if let Some(hover_resp) = get_hover_resp(params, config, &word, cursor_offset, doc_store, store)
    {
        let result = serde_json::to_value(hover_resp).unwrap();
        let result = Response {
            id,
            result: Some(result),
            error: None,
        };
        return Ok(connection.sender.send(Message::Response(result))?);
    }

    send_empty_resp(connection, id)
}

/// Handles completion requests
///
/// # Errors
///
/// Returns 'Err' if the response fails to send via `connection`
///
/// # Panics
///
/// Panics if JSON encoding of a response fails
pub fn handle_completion_request(
    connection: &Connection,
    id: RequestId,
    params: &CompletionParams,
    config: &Config,
    doc_store: &mut DocumentStore,
    completion_items: &CompletionItems,
) -> Result<()> {
    let uri = &params.text_document_position.text_document.uri;
    if let Some(doc) = doc_store.text_store.get_document(uri)
        && let Some(ref mut tree_entry) = doc_store.tree_store.get_mut(uri)
        && let Some(comp_resp) = get_comp_resp(
            doc.get_content(None),
            tree_entry,
            params,
            config,
            completion_items,
        )
    {
        let result = serde_json::to_value(comp_resp).unwrap();
        let result = Response {
            id,
            result: Some(result),
            error: None,
        };
        return Ok(connection.sender.send(Message::Response(result))?);
    }

    send_empty_resp(connection, id)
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

/// Handles go to definition requests
///
/// # Errors
///
/// Returns 'Err' if the response fails to send via `connection`
///
/// # Panics
///
/// Panics if JSON encoding of a response fails
pub fn handle_goto_def_request(
    connection: &Connection,
    id: RequestId,
    params: &GotoDefinitionParams,
    config: &Config,
    doc_store: &DocumentStore,
    registers: &NameToRegisterMap,
) -> Result<()> {
    let uri = &params.text_document_position_params.text_document.uri;
    if let Some(doc) = doc_store.text_store.get_document(uri)
        && let Some(def_resp) = get_goto_def_resp(doc, config, registers, params)
    {
        return send_json_resp(connection, id, &def_resp);
    }

    send_empty_resp(connection, id)
}

/// Handles document symbols requests
///
/// # Errors
///
/// Returns 'Err' if the response fails to send via `connection`
///
/// # Panics
///
/// Panics if JSON encoding of a response fails
pub fn handle_document_symbols_request(
    connection: &Connection,
    id: RequestId,
    params: &DocumentSymbolParams,
    config: &Config,
    doc_store: &DocumentStore,
    registers: &NameToRegisterMap,
) -> Result<()> {
    let uri = &params.text_document.uri;
    if let Some(doc) = doc_store.text_store.get_document(uri)
        && let Some(symbols) =
            get_document_symbols(doc.get_content(None), config, registers, params)
    {
        return send_json_resp(connection, id, &DocumentSymbolResponse::Nested(symbols));
    }

    send_empty_resp(connection, id)
}

/// Handles document highlight requests
///
/// # Errors
///
/// Returns 'Err' if the response fails to send via `connection`
///
/// # Panics
///
/// Panics if JSON encoding of a response fails
pub fn handle_document_highlight_request(
    connection: &Connection,
    id: RequestId,
    params: &DocumentHighlightParams,
    config: &Config,
    doc_store: &DocumentStore,
    registers: &NameToRegisterMap,
) -> Result<()> {
    let uri = &params.text_document_position_params.text_document.uri;
    if let Some(doc) = doc_store.text_store.get_document(uri)
        && let Some(highlights) = get_document_highlight_resp(params, doc, config, registers)
    {
        return send_json_resp(connection, id, &highlights);
    }

    send_empty_resp(connection, id)
}

/// Handles prepare rename requests
///
/// # Errors
///
/// Returns 'Err' if the response fails to send via `connection`
///
/// # Panics
///
/// Panics if JSON encoding of a response fails
pub fn handle_prepare_rename_request(
    connection: &Connection,
    id: RequestId,
    params: &TextDocumentPositionParams,
    config: &Config,
    doc_store: &DocumentStore,
    registers: &NameToRegisterMap,
) -> Result<()> {
    let uri = &params.text_document.uri;
    if let Some(doc) = doc_store.text_store.get_document(uri)
        && let Some(resp) = get_prepare_rename_resp(params, doc, config, registers)
    {
        return send_json_resp(connection, id, &resp);
    }

    send_empty_resp(connection, id)
}

/// Handles rename requests
///
/// # Errors
///
/// Returns 'Err' if the response fails to send via `connection`
///
/// # Panics
///
/// Panics if JSON encoding of a response fails
pub fn handle_rename_request(
    connection: &Connection,
    id: RequestId,
    params: &RenameParams,
    config: &Config,
    doc_store: &DocumentStore,
    registers: &NameToRegisterMap,
) -> Result<()> {
    let uri = &params.text_document_position.text_document.uri;
    if let Some(doc) = doc_store.text_store.get_document(uri)
        && let Some(edit) = get_rename_resp(params, doc, config, registers)
    {
        return send_json_resp(connection, id, &edit);
    }

    send_empty_resp(connection, id)
}

/// Handles full-document semantic tokens requests
///
/// # Errors
///
/// Returns 'Err' if the response fails to send via `connection`
///
/// # Panics
///
/// Panics if JSON encoding of a response fails
pub fn handle_semantic_tokens_request(
    connection: &Connection,
    id: RequestId,
    params: &SemanticTokensParams,
    config: &Config,
    doc_store: &DocumentStore,
    registers: &NameToRegisterMap,
) -> Result<()> {
    let uri = &params.text_document.uri;
    if let Some(doc) = doc_store.text_store.get_document(uri) {
        let resp = get_semantic_tokens_resp(doc.get_content(None), config, registers);
        return send_json_resp(connection, id, &resp);
    }

    send_empty_resp(connection, id)
}

/// Handles signature help requests
///
/// # Errors
///
/// Returns 'Err' if the response fails to send via `connection`
///
/// # Panics
///
/// Panics if JSON encoding of a response fails
pub fn handle_signature_help_request(
    connection: &Connection,
    id: RequestId,
    params: &SignatureHelpParams,
    config: &Config,
    doc_store: &mut DocumentStore,
    names_to_instructions: &NameToInstructionMap,
) -> Result<()> {
    let uri = &params.text_document_position_params.text_document.uri;
    if let Some(doc) = doc_store.text_store.get_document(uri)
        && let Some(tree_entry) = doc_store.tree_store.get_mut(uri)
        && let Some(sig_resp) = get_sig_help_resp(
            doc.get_content(None),
            params,
            config,
            tree_entry,
            names_to_instructions,
        )
    {
        return send_json_resp(connection, id, &sig_resp);
    }

    send_empty_resp(connection, id)
}

/// Handles reference requests
///
/// # Errors
///
/// Returns 'Err' if the response fails to send via `connection`
///
/// # Panics
///
/// Panics if JSON encoding of a response fails
pub fn handle_references_request(
    connection: &Connection,
    id: RequestId,
    params: &ReferenceParams,
    config: &Config,
    doc_store: &DocumentStore,
    registers: &NameToRegisterMap,
) -> Result<()> {
    let uri = &params.text_document_position.text_document.uri;
    if let Some(doc) = doc_store.text_store.get_document(uri) {
        let ref_resp = get_ref_resp(params, doc, config, registers);
        return send_json_resp(connection, id, &ref_resp);
    }

    send_empty_resp(connection, id)
}

/// Collects diagnostics for the file specified by `uri`.
/// When `doc_content` is `Some`, compiles the live in-memory buffer so unsaved edits
/// are reflected immediately without lag.
#[must_use]
pub fn collect_diagnostics(
    uri: &Uri,
    cfg: &Config,
    source: ConfigSource,
    compile_cmds: &CompilationDatabase,
    doc_content: Option<&str>,
) -> Vec<Diagnostic> {
    let req_source_path = match process_uri(uri) {
        UriConversion::Canonicalized(p) => p,
        UriConversion::Unchecked(p) => {
            if doc_content.is_none() {
                error!(
                    "Failed to canonicalize request path {}, using {}",
                    uri.path().as_str(),
                    p.display()
                );
            }
            p
        }
    };

    if doc_content.is_none()
        && (uri.scheme().is_some_and(|s| s.as_str() != "file") || !req_source_path.exists())
    {
        return Vec::new();
    }

    let source_entries = compile_cmds.iter().filter(|entry| {
        let path_matches = match entry.file {
            SourceFile::File(_) => {
                resolve_compile_entry_path(entry).is_some_and(|p| p == req_source_path)
            }
            SourceFile::All => true,
        };
        if !path_matches {
            return false;
        }
        // If the user explicitly switched architecture via VS Code language mode,
        // skip compile_commands entries targeting a different architecture.
        if source == ConfigSource::LanguageMode {
            let (inferred_arch, _) = infer_config_from_compile_cmd(entry);
            if let Some(arch) = inferred_arch
                && !cfg.is_isa_enabled(arch)
            {
                return false;
            }
        }
        true
    });

    let mut has_entries = false;
    let mut diagnostics: Vec<Diagnostic> = Vec::new();
    for entry in source_entries {
        has_entries = true;
        apply_compile_cmd_with_content(cfg, &mut diagnostics, uri, entry, doc_content);
    }

    // If no user-provided entries corresponded to the file, invoke an architecture-appropriate
    // compiler (or user-provided compiler) in syntax-check / assemble-only mode
    if !has_entries
        && matches!(
            cfg.opts,
            // NOTE: We ensure this field is always `Some` at load time
            Some(ConfigOptions {
                // NOTE: We ensure this field is always `Some` at load time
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
            &get_default_compile_cmd(uri, cfg),
            doc_content,
        );
    }

    diagnostics
}

/// Sends a `PublishDiagnostics` notification to the client
///
/// # Errors
///
/// Returns `Err` if sending the notification via `connection` fails
///
/// # Panics
///
/// Panics if JSON encoding of the notification fails
pub fn publish_diagnostics(
    connection: &Connection,
    uri: &Uri,
    diagnostics: Vec<Diagnostic>,
) -> Result<()> {
    let params = PublishDiagnosticsParams {
        uri: uri.clone(),
        diagnostics,
        version: None,
    };
    let result = serde_json::to_value(params).unwrap();

    let notif = lsp_server::Notification {
        method: PublishDiagnostics::METHOD.to_string(),
        params: result,
    };
    Ok(connection.sender.send(Message::Notification(notif))?)
}

/// Produces diagnostics and sends a `PublishDiagnostics` notification to the client
/// Diagnostics are only produced for the file specified by `uri`
///
/// # Errors
///
/// Returns 'Err' if the response fails to send via `connection`
///
/// # Panics
///
/// Panics if JSON encoding of the notification fails
pub fn handle_diagnostics(
    connection: &Connection,
    uri: &Uri,
    cfg: &Config,
    compile_cmds: &CompilationDatabase,
) -> Result<()> {
    let diagnostics = collect_diagnostics(uri, cfg, ConfigSource::Fallback, compile_cmds, None);
    publish_diagnostics(connection, uri, diagnostics)
}

/// Handles did open text document notifications
///
/// # Errors
///
/// Returns 'Err' if the response fails to send via `connection`
///
/// # Panics
///
/// Panics if JSON encoding of a response fails, or if the parser
/// fails to set the language
pub fn handle_did_open_text_document_notification(
    params: &DidOpenTextDocumentParams,
    doc_store: &mut DocumentStore,
) {
    let raw_params = serde_json::to_value(params).unwrap();
    doc_store
        .text_store
        .listen(DidOpenTextDocument::METHOD, &raw_params);

    let mut parser = Parser::new();
    parser.set_language(&tree_sitter_asm::language()).unwrap();
    doc_store.tree_store.insert(
        params.text_document.uri.clone(),
        TreeEntry {
            tree: parser.parse(&params.text_document.text, None),
            parser,
        },
    );
}

/// Handles did change text document notifications
/// Edits are applied to `curr_doc` and `tree`, but `tree` is not
/// re-parsed
///
/// # Errors
///
/// Returns 'Err' if the response fails to send via `connection`
///
/// # Panics
///
/// Panics if JSON encoding of a response fails
pub fn handle_did_change_text_document_notification(
    params: &DidChangeTextDocumentParams,
    doc_store: &mut DocumentStore,
) -> Result<()> {
    let uri = &params.text_document.uri;
    // Compute incremental tree-sitter edit against the OLD document before mutating `text_store`.
    let pending_edit = if params.content_changes.len() == 1
        && params.content_changes[0].range.is_some()
        && let Some(old_doc) = doc_store.text_store.get_document(uri)
    {
        match text_doc_change_to_ts_edit(&params.content_changes[0], old_doc) {
            Ok(edit) => Some(edit),
            Err(e) => {
                warn!("Bad edit info, falling back to full tree reparse - Error: {e}");
                None
            }
        }
    } else {
        None
    };

    let raw_params = serde_json::to_value(params).unwrap();
    doc_store
        .text_store
        .listen(DidChangeTextDocument::METHOD, &raw_params);

    if let Some(doc) = doc_store.text_store.get_document(uri)
        && let Some(tree_entry) = doc_store.tree_store.get_mut(uri)
    {
        if let (Some(curr_tree), Some(edit)) = (tree_entry.tree.as_mut(), pending_edit) {
            curr_tree.edit(&edit);
        } else {
            tree_entry.tree = tree_entry.parser.parse(doc.get_content(None), None);
        }
    }

    Ok(())
}

/// Handles did close text document notifications
///
/// # Panics
///
/// Panics if JSON encoding of `params` fails
pub fn handle_did_close_text_document_notification(
    params: &DidCloseTextDocumentParams,
    doc_store: &mut DocumentStore,
) {
    let raw_params = serde_json::to_value(params).unwrap();
    doc_store
        .text_store
        .listen(DidCloseTextDocument::METHOD, &raw_params);
    doc_store.tree_store.remove(&params.text_document.uri);
}
