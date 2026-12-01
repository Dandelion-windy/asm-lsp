//! Code navigation, symbol structure, highlighting, rename, and semantic tokens —
//! all backed by the unified [`DocumentLabels`] index.

use std::collections::HashMap;

use lsp_textdocument::FullTextDocument;
use lsp_types::{
    DocumentHighlight, DocumentHighlightKind, DocumentHighlightParams, DocumentSymbol,
    DocumentSymbolParams, GotoDefinitionParams, GotoDefinitionResponse, Location, Position,
    PrepareRenameResponse, Range, ReferenceParams, RenameParams, SemanticTokens,
    SemanticTokensResult, SymbolKind, TextDocumentPositionParams, TextEdit, WorkspaceEdit,
};

use super::{
    DocumentLabels, LabelDef, LabelHit, LabelRefKind, byte_to_utf16_col, is_known_register,
    is_valid_label_name,
};
use crate::{Config, NameToRegisterMap};

fn analyze_labels(
    text: &str,
    config: &Config,
    registers: &NameToRegisterMap,
) -> DocumentLabels {
    DocumentLabels::analyze(text, config, |word| is_known_register(word, config, registers))
}

fn line_end_position(lines: &[&str], line_idx: usize) -> Position {
    let clamped = line_idx.min(lines.len().saturating_sub(1));
    let line = lines.get(clamped).copied().unwrap_or("");
    Position {
        line: clamped as u32,
        character: byte_to_utf16_col(line, line.len()),
    }
}

fn make_symbol(def: &LabelDef, range: Range, children: Option<Vec<DocumentSymbol>>) -> DocumentSymbol {
    let kind = if def.is_data {
        SymbolKind::VARIABLE
    } else {
        SymbolKind::FUNCTION
    };
    #[allow(deprecated)]
    DocumentSymbol {
        name: def.name.clone(),
        detail: def.data_preview.clone(),
        kind,
        tags: None,
        deprecated: Some(false),
        range,
        selection_range: def.range,
        children,
    }
}

/// Get a hierarchical tree of document symbols (labels) describing the document's structure.
///
/// Local labels (e.g. `.L*`, numeric labels) are nested under their enclosing global code label,
/// and global code labels span to the line before the next top-level label so editor breadcrumbs
/// and sticky scroll work cleanly.
#[must_use]
pub fn get_document_symbols(
    curr_doc: &str,
    config: &Config,
    registers: &NameToRegisterMap,
    _params: &DocumentSymbolParams,
) -> Option<Vec<DocumentSymbol>> {
    let labels = analyze_labels(curr_doc, config, registers);
    let lines: Vec<&str> = curr_doc.lines().collect();

    let mut symbols: Vec<DocumentSymbol> = Vec::new();
    // Index in `symbols` of the active enclosing non-local code label (if any)
    let mut current_code_parent: Option<usize> = None;

    for (i, def) in labels.defs.iter().enumerate() {
        if def.name.is_empty() {
            continue;
        }

        if def.is_local {
            let sym = make_symbol(def, def.full_range, None);
            if let Some(parent_idx) = current_code_parent {
                let parent = &mut symbols[parent_idx];
                if sym.range.end > parent.range.end {
                    parent.range.end = sym.range.end;
                }
                parent.children.get_or_insert_with(Vec::new).push(sym);
            } else {
                symbols.push(sym);
            }
            continue;
        }

        let mut range = def.full_range;
        if !def.is_data {
            // Extend code label's range to the line before the next non-local label (or EOF)
            let next_top_line = labels.defs[i + 1..]
                .iter()
                .find(|d| !d.is_local)
                .map(|d| d.line as usize);

            let end_line = match next_top_line {
                Some(nl) if nl > def.line as usize => nl - 1,
                Some(_) => def.line as usize,
                None => lines.len().saturating_sub(1),
            };
            if end_line > def.line as usize {
                let candidate_end = line_end_position(&lines, end_line);
                if candidate_end > range.end {
                    range.end = candidate_end;
                }
            }
        }

        let sym = make_symbol(def, range, None);
        let idx = symbols.len();
        symbols.push(sym);
        current_code_parent = (!def.is_data).then_some(idx);
    }

    Some(symbols)
}

/// Resolves go-to-definition for the label under the cursor.
#[must_use]
pub fn get_goto_def_resp(
    curr_doc: &FullTextDocument,
    config: &Config,
    registers: &NameToRegisterMap,
    params: &GotoDefinitionParams,
) -> Option<GotoDefinitionResponse> {
    let labels = analyze_labels(curr_doc.get_content(None), config, registers);
    let pos = params.text_document_position_params.position;
    let def = labels.definition_at(pos)?;

    Some(GotoDefinitionResponse::Scalar(Location {
        uri: params
            .text_document_position_params
            .text_document
            .uri
            .clone(),
        range: def.range,
    }))
}

/// Finds all references (and optionally declarations) for the label under the cursor.
#[must_use]
pub fn get_ref_resp(
    params: &ReferenceParams,
    curr_doc: &FullTextDocument,
    config: &Config,
    registers: &NameToRegisterMap,
) -> Vec<Location> {
    let labels = analyze_labels(curr_doc.get_content(None), config, registers);
    let pos = params.text_document_position.position;
    let uri = &params.text_document_position.text_document.uri;

    labels
        .occurrences_at(pos, params.context.include_declaration)
        .into_iter()
        .map(|(range, _)| Location {
            uri: uri.clone(),
            range,
        })
        .collect()
}

/// Highlights all occurrences of the label under the cursor in the current document.
#[must_use]
pub fn get_document_highlight_resp(
    params: &DocumentHighlightParams,
    curr_doc: &FullTextDocument,
    config: &Config,
    registers: &NameToRegisterMap,
) -> Option<Vec<DocumentHighlight>> {
    let labels = analyze_labels(curr_doc.get_content(None), config, registers);
    let pos = params.text_document_position_params.position;
    let occurrences = labels.occurrences_at(pos, true);
    if occurrences.is_empty() {
        return None;
    }

    Some(
        occurrences
            .into_iter()
            .map(|(range, is_def)| DocumentHighlight {
                range,
                kind: Some(if is_def {
                    DocumentHighlightKind::WRITE
                } else {
                    DocumentHighlightKind::READ
                }),
            })
            .collect(),
    )
}

/// Checks whether the symbol under the cursor is a renameable named label defined in this document.
#[must_use]
pub fn get_prepare_rename_resp(
    params: &TextDocumentPositionParams,
    curr_doc: &FullTextDocument,
    config: &Config,
    registers: &NameToRegisterMap,
) -> Option<PrepareRenameResponse> {
    let labels = analyze_labels(curr_doc.get_content(None), config, registers);
    let (range, def) = renameable_label_at(&labels, params.position)?;

    Some(PrepareRenameResponse::RangeWithPlaceholder {
        range,
        placeholder: def.name.clone(),
    })
}

/// Renames a named label defined in the current document across its definition(s) and all references.
#[must_use]
pub fn get_rename_resp(
    params: &RenameParams,
    curr_doc: &FullTextDocument,
    config: &Config,
    registers: &NameToRegisterMap,
) -> Option<WorkspaceEdit> {
    if !is_valid_label_name(&params.new_name) {
        return None;
    }

    let labels = analyze_labels(curr_doc.get_content(None), config, registers);
    let pos = params.text_document_position.position;
    renameable_label_at(&labels, pos)?;

    let edits: Vec<TextEdit> = labels
        .occurrences_at(pos, true)
        .into_iter()
        .map(|(range, _)| TextEdit {
            range,
            new_text: params.new_name.clone(),
        })
        .collect();
    if edits.is_empty() {
        return None;
    }

    let mut changes = HashMap::new();
    changes.insert(params.text_document_position.text_document.uri.clone(), edits);
    Some(WorkspaceEdit {
        changes: Some(changes),
        ..Default::default()
    })
}

fn renameable_label_at(labels: &DocumentLabels, pos: Position) -> Option<(Range, &LabelDef)> {
    match labels.at_position(pos)? {
        LabelHit::Def(idx) => {
            let def = &labels.defs[idx];
            (!def.is_numeric).then_some((def.range, def))
        }
        LabelHit::Ref(idx) => match labels.refs[idx].kind {
            LabelRefKind::Defined(def_idx) => {
                let def = &labels.defs[def_idx];
                (!def.is_numeric).then_some((labels.refs[idx].range, def))
            }
            LabelRefKind::External => None,
        },
    }
}

/// Computes full-document LSP semantic tokens for label definitions and references.
#[must_use]
pub fn get_semantic_tokens_resp(
    curr_doc: &str,
    config: &Config,
    registers: &NameToRegisterMap,
) -> SemanticTokensResult {
    let labels = analyze_labels(curr_doc, config, registers);
    SemanticTokensResult::Tokens(SemanticTokens {
        result_id: None,
        data: labels.semantic_tokens(),
    })
}
