//! Code navigation, symbol structure, highlighting, rename, and semantic tokens.
//!
//! All features are served in O(1) from the cached [`DocumentAnalysis`] covering
//! both assembly labels and C preprocessor macros / `#include` directives.

use std::collections::HashMap;

use lsp_types::{
    DocumentHighlight, DocumentHighlightKind, DocumentHighlightParams, DocumentSymbol,
    GotoDefinitionParams, GotoDefinitionResponse, Location, Position, PrepareRenameResponse, Range,
    ReferenceParams, RenameParams, SemanticTokens, SemanticTokensResult, SymbolKind,
    TextDocumentPositionParams, TextEdit, WorkspaceEdit,
};

use super::{
    DocumentAnalysis, DocumentLabels, LabelDef, LabelHit, LabelRefKind, is_valid_label_name,
    is_valid_macro_name, path_to_uri,
    preprocessor::{MacroHit, MacroId, MacroOrigin},
};

fn make_label_symbol(
    def: &LabelDef,
    range: Range,
    children: Option<Vec<DocumentSymbol>>,
) -> DocumentSymbol {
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

/// Returns a hierarchical tree of document symbols (labels with nested local labels,
/// plus `#define` macros defined in this document).
#[must_use]
pub fn get_document_symbols_analyzed(
    curr_doc: &str,
    analysis: &DocumentAnalysis,
) -> Vec<DocumentSymbol> {
    let labels = &analysis.labels;
    let prep = &analysis.preprocessed;
    let total_lines = prep.line_index.line_count(curr_doc);

    let mut symbols: Vec<DocumentSymbol> = Vec::new();
    let mut current_code_parent: Option<usize> = None;

    for (i, def) in labels.defs.iter().enumerate() {
        if def.is_synthesized {
            continue;
        }

        if def.is_local {
            let sym = make_label_symbol(def, def.full_range, None);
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
            let next_top_line = labels.defs[i + 1..]
                .iter()
                .find(|d| !d.is_local && !d.is_synthesized)
                .map(|d| d.line);

            let end_line = match next_top_line {
                Some(nl) if nl > def.line => nl - 1,
                Some(_) => def.line,
                None => total_lines.saturating_sub(1),
            };
            if end_line > def.line {
                range.end = prep.line_index.line_end_position(curr_doc, end_line);
            }
        }

        let sym = make_label_symbol(def, range, None);
        let idx = symbols.len();
        symbols.push(sym);
        current_code_parent = (!def.is_data).then_some(idx);
    }

    // Include `#define` macros defined in the current file
    for m in &prep.macros {
        if m.origin != MacroOrigin::CurrentFile {
            continue;
        }
        let (Some(sel_range), Some(full_range)) = (m.name_range, m.full_range) else {
            continue;
        };
        let detail = match (m.signature_suffix(), m.body_preview.is_empty()) {
            (Some(sig), false) => Some(format!("{sig} {}", m.body_preview)),
            (Some(sig), true) => Some(sig),
            (None, false) => Some(m.body_preview.clone()),
            (None, true) => None,
        };
        #[allow(deprecated)]
        symbols.push(DocumentSymbol {
            name: m.name.to_string(),
            detail,
            kind: SymbolKind::CONSTANT,
            tags: None,
            deprecated: Some(false),
            range: full_range,
            selection_range: sel_range,
            children: None,
        });
    }

    symbols.sort_by_key(|s| (s.selection_range.start.line, s.selection_range.start.character));
    symbols
}

/// Resolves go-to-definition for C macros (same file or cross-file into `#include`d headers),
/// `#include` header directives, and assembly labels (including macro-defined labels).
#[must_use]
pub fn get_goto_def_resp_analyzed(
    analysis: &DocumentAnalysis,
    params: &GotoDefinitionParams,
) -> Option<GotoDefinitionResponse> {
    let uri = &params.text_document_position_params.text_document.uri;
    let pos = params.text_document_position_params.position;
    let prep = &analysis.preprocessed;

    // 1. Macro definition or reference -> jump to `#define` (same file or external header!)
    if let Some(hit) = prep.macro_hit_at(pos) {
        let mdef = &prep.macros[prep.macro_id_of(hit).0];
        let name_range = mdef.name_range?;
        let target_uri = match &mdef.origin {
            MacroOrigin::CurrentFile => uri.clone(),
            MacroOrigin::Header { path, .. } => path_to_uri(path)?,
            MacroOrigin::CommandLine | MacroOrigin::Builtin => return None,
        };
        return Some(GotoDefinitionResponse::Scalar(Location {
            uri: target_uri,
            range: name_range,
        }));
    }

    // 2. `#include "..."` / `#include <...>` -> jump to header file
    if let Some(inc) = prep.include_at(pos) {
        let path = inc.resolved.as_ref()?;
        let target_uri = path_to_uri(path)?;
        return Some(GotoDefinitionResponse::Scalar(Location {
            uri: target_uri,
            range: Range::default(),
        }));
    }

    // 3. Assembly label (including labels defined via macros like `SYM_FUNC_START(fn)`)
    let def = analysis.labels.definition_at(pos)?;
    Some(GotoDefinitionResponse::Scalar(Location {
        uri: uri.clone(),
        range: def.range,
    }))
}

/// Finds all references (and optionally declarations) for the macro or label under the cursor.
#[must_use]
pub fn get_ref_resp_analyzed(
    params: &ReferenceParams,
    analysis: &DocumentAnalysis,
) -> Vec<Location> {
    let pos = params.text_document_position.position;
    let uri = &params.text_document_position.text_document.uri;
    let prep = &analysis.preprocessed;

    let occurrences = prep.macro_hit_at(pos).map_or_else(
        || {
            analysis
                .labels
                .occurrences_at(pos, params.context.include_declaration)
        },
        |hit| prep.macro_occurrences(prep.macro_id_of(hit), params.context.include_declaration),
    );

    occurrences
        .into_iter()
        .map(|(range, _)| Location {
            uri: uri.clone(),
            range,
        })
        .collect()
}

/// Highlights all occurrences of the macro or label under the cursor in the current document.
#[must_use]
pub fn get_document_highlight_resp_analyzed(
    params: &DocumentHighlightParams,
    analysis: &DocumentAnalysis,
) -> Option<Vec<DocumentHighlight>> {
    let pos = params.text_document_position_params.position;
    let prep = &analysis.preprocessed;

    let occurrences = prep.macro_hit_at(pos).map_or_else(
        || analysis.labels.occurrences_at(pos, true),
        |hit| prep.macro_occurrences(prep.macro_id_of(hit), true),
    );

    (!occurrences.is_empty()).then(|| {
        occurrences
            .into_iter()
            .map(|(range, is_write)| DocumentHighlight {
                range,
                kind: Some(if is_write {
                    DocumentHighlightKind::WRITE
                } else {
                    DocumentHighlightKind::READ
                }),
            })
            .collect()
    })
}

enum RenameTarget<'a> {
    Macro { id: MacroId, range: Range, name: &'a str },
    Label { range: Range, def: &'a LabelDef },
}

fn rename_target_at(analysis: &DocumentAnalysis, pos: Position) -> Option<RenameTarget<'_>> {
    let prep = &analysis.preprocessed;
    if let Some(hit) = prep.macro_hit_at(pos) {
        let id = prep.macro_id_of(hit);
        let range = match hit {
            MacroHit::Def(_) => prep.macros[id.0].name_range?,
            MacroHit::Ref(idx) => prep.refs[idx].range,
        };
        let def = &prep.macros[id.0];
        // Only allow in-document rename for macros defined in the current file
        return (def.origin == MacroOrigin::CurrentFile).then_some(RenameTarget::Macro {
            id,
            range,
            name: def.name.as_ref(),
        });
    }

    renameable_label_at(&analysis.labels, pos)
        .map(|(range, def)| RenameTarget::Label { range, def })
}

fn renameable_label_at(labels: &DocumentLabels, pos: Position) -> Option<(Range, &LabelDef)> {
    match labels.at_position(pos)? {
        LabelHit::Def(idx) => {
            let def = &labels.defs[idx];
            (!def.is_numeric && !def.is_synthesized).then_some((def.range, def))
        }
        LabelHit::Ref(idx) => match labels.refs[idx].kind {
            LabelRefKind::Defined(def_idx) => {
                let def = &labels.defs[def_idx];
                (!def.is_numeric && !def.is_synthesized).then_some((labels.refs[idx].range, def))
            }
            LabelRefKind::External => None,
        },
    }
}

/// Checks whether the macro or label under the cursor can be renamed.
#[must_use]
pub fn get_prepare_rename_resp_analyzed(
    params: &TextDocumentPositionParams,
    analysis: &DocumentAnalysis,
) -> Option<PrepareRenameResponse> {
    let (range, placeholder) = match rename_target_at(analysis, params.position)? {
        RenameTarget::Macro { range, name, .. } => (range, name.to_string()),
        RenameTarget::Label { range, def } => (range, def.name.clone()),
    };
    Some(PrepareRenameResponse::RangeWithPlaceholder { range, placeholder })
}

/// Renames a current-file macro or named label across its definition(s) and all references.
#[must_use]
pub fn get_rename_resp_analyzed(
    params: &RenameParams,
    analysis: &DocumentAnalysis,
) -> Option<WorkspaceEdit> {
    let pos = params.text_document_position.position;
    let occurrences = match rename_target_at(analysis, pos)? {
        RenameTarget::Macro { id, .. } => {
            if !is_valid_macro_name(&params.new_name) {
                return None;
            }
            analysis.preprocessed.macro_occurrences(id, true)
        }
        RenameTarget::Label { .. } => {
            if !is_valid_label_name(&params.new_name) {
                return None;
            }
            analysis.labels.occurrences_at(pos, true)
        }
    };

    let edits: Vec<TextEdit> = occurrences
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

/// Computes full-document LSP semantic tokens for labels and C preprocessor macros.
#[must_use]
pub fn get_semantic_tokens_resp_analyzed(analysis: &DocumentAnalysis) -> SemanticTokensResult {
    SemanticTokensResult::Tokens(SemanticTokens {
        result_id: None,
        data: analysis
            .labels
            .semantic_tokens_with_pp(&analysis.preprocessed),
    })
}
