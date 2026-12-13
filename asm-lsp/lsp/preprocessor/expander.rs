//! Full ISO C99/C11/C23 + GNU macro expander implementing Dave Prosser's
//! hide-set algorithm with exact source provenance tracking.

use std::{collections::HashMap, path::Path, sync::Arc};

use lsp_types::Range;

use super::{
    MacroDef, MacroId, MacroRef, MacroRefKind,
    expr::{ConstVal, ExprTok, eval_strict_const_expr},
    lexer::{PPToken, PPTokenKind, lex_snippet},
};

const MAX_EXPANSION_DEPTH: usize = 256;
const MAX_EXPANDED_TOKENS: usize = 65_536;

/// A token flowing through macro expansion with exact main-file provenance.
#[derive(Debug, Clone)]
pub struct ExpToken {
    pub kind: PPTokenKind,
    pub text: Arc<str>,
    /// Range in the main file where this token originated (its own range, a macro
    /// argument's range, or the top-level macro invocation's range).
    pub origin_range: Range,
    /// True when synthesized from a macro body (false for raw main-file tokens and
    /// verbatim macro arguments).
    pub is_synthesized: bool,
    pub leading_space: bool,
    /// Dave Prosser hide-set preventing self-recursive macro re-expansion (zero-alloc when empty).
    pub hide_set: Vec<Arc<str>>,
}

impl ExpToken {
    #[must_use]
    pub fn from_pp(tok: &PPToken, is_synthesized: bool) -> Self {
        Self {
            kind: tok.kind,
            text: Arc::clone(&tok.text),
            origin_range: tok.range,
            is_synthesized,
            leading_space: tok.leading_space,
            hide_set: Vec::new(),
        }
    }

    fn is_hidden(&self, name: &str) -> bool {
        self.hide_set.iter().any(|h| h.as_ref() == name)
    }

    fn add_hide(&mut self, name: &Arc<str>) {
        if !self.is_hidden(name) {
            self.hide_set.push(Arc::clone(name));
        }
    }
}

/// Shared mutable state during macro expansion of a translation unit.
pub struct ExpandCtx<'a> {
    pub macros: &'a [MacroDef],
    pub active: &'a HashMap<Arc<str>, MacroId>,
    pub refs: &'a mut Vec<MacroRef>,
    pub record_refs: bool,
    pub current_file: &'a Path,
    pub counter: &'a mut u32,
}

enum WorkItem {
    Tok(ExpToken),
    /// Marks the end of a top-level main-file macro invocation so its exact expanded text
    /// can be captured for clangd-style hover.
    EndTopInvocation { ref_idx: usize, out_start: usize },
}

/// Expands a sequence of tokens in-place using Prosser's hide-set algorithm, optionally
/// pulling additional lines for multi-line function-like macro calls.
pub fn expand_tokens(
    input: Vec<ExpToken>,
    ctx: &mut ExpandCtx<'_>,
    pull_next_line: &mut dyn FnMut() -> Option<Vec<ExpToken>>,
) -> Vec<ExpToken> {
    expand_inner(input, ctx, pull_next_line, 0, true)
}

/// Expands tokens without pulling extra lines (used for `#if`/`#elif`/`#include` and prescan).
pub fn expand_tokens_single_line(
    input: Vec<ExpToken>,
    ctx: &mut ExpandCtx<'_>,
    capture_top_invocations: bool,
) -> Vec<ExpToken> {
    let mut no_more = || None;
    expand_inner(input, ctx, &mut no_more, 0, capture_top_invocations)
}

fn expand_inner(
    input: Vec<ExpToken>,
    ctx: &mut ExpandCtx<'_>,
    pull_next_line: &mut dyn FnMut() -> Option<Vec<ExpToken>>,
    depth: usize,
    capture_top_invocations: bool,
) -> Vec<ExpToken> {
    if depth >= MAX_EXPANSION_DEPTH || input.is_empty() {
        return input;
    }

    // Reverse worklist stack: next token to process is at `work.last()`.
    let mut work: Vec<WorkItem> = input.into_iter().rev().map(WorkItem::Tok).collect();
    let mut output: Vec<ExpToken> = Vec::new();
    let mut active_top_depth: usize = 0;

    while let Some(item) = work.pop() {
        if output.len() >= MAX_EXPANDED_TOKENS {
            break;
        }

        let tok = match item {
            WorkItem::EndTopInvocation { ref_idx, out_start } => {
                active_top_depth = active_top_depth.saturating_sub(1);
                finalize_invocation_ref(ctx.refs, ref_idx, &output[out_start..]);
                continue;
            }
            WorkItem::Tok(t) => t,
        };

        if tok.kind != PPTokenKind::Ident {
            output.push(tok);
            continue;
        }

        // Dynamic built-in macros (`__LINE__`, `__FILE__`, `__COUNTER__`)
        if let Some(dyn_tok) = expand_dynamic_builtin(&tok, ctx) {
            output.push(dyn_tok);
            continue;
        }

        let Some(&macro_id) = ctx.active.get(&tok.text) else {
            output.push(tok);
            continue;
        };
        if tok.is_hidden(&tok.text) {
            output.push(tok);
            continue;
        }

        let mdef = &ctx.macros[macro_id.0];
        let is_top_call = capture_top_invocations
            && ctx.record_refs
            && !tok.is_synthesized
            && active_top_depth == 0;

        let (top_ref_idx, mut replacement) = if let Some(ref params) = mdef.params {
            // Function-like macro: only expand if immediately followed by `(`.
            let mut deferred_markers = Vec::new();
            let args_and_rparen = peek_next_is_lparen(&mut work, &mut deferred_markers, pull_next_line)
                .then(|| collect_macro_args(&mut work, &mut deferred_markers, pull_next_line))
                .flatten();
            let Some((raw_args, rparen_tok)) = args_and_rparen else {
                for m in deferred_markers.into_iter().rev() {
                    work.push(m);
                }
                output.push(tok);
                continue;
            };

            let invocation_range = Range {
                start: tok.origin_range.start,
                end: rparen_tok.origin_range.end,
            };

            if is_top_call {
                record_unexpanded_arg_macro_refs(&raw_args, ctx);
            }
            let ref_idx = record_top_invocation_ref(is_top_call, macro_id, tok.origin_range, ctx);

            // Re-push any deferred EndTopInvocation markers *under* the new expansion so an
            // outer alias (`#define CALL_MAP MAP; CALL_MAP(REGS, PUSH)`) captures the full result.
            for m in deferred_markers.into_iter().rev() {
                work.push(m);
            }

            let mut hide = intersect_hide_sets(&tok.hide_set, &rparen_tok.hide_set);
            push_hide_unique(&mut hide, &mdef.name);

            let repl = substitute_function_macro(
                mdef,
                params,
                &raw_args,
                invocation_range,
                &hide,
                ctx,
                depth + 1,
            );
            (ref_idx, repl)
        } else {
            let ref_idx = record_top_invocation_ref(is_top_call, macro_id, tok.origin_range, ctx);
            let mut hide = tok.hide_set.clone();
            push_hide_unique(&mut hide, &mdef.name);
            let repl = instantiate_object_macro(mdef, tok.origin_range, &hide);
            (ref_idx, repl)
        };

        if let Some(first) = replacement.first_mut() {
            first.leading_space = tok.leading_space;
        }
        if let Some(ref_idx) = top_ref_idx {
            active_top_depth += 1;
            work.push(WorkItem::EndTopInvocation {
                ref_idx,
                out_start: output.len(),
            });
        }
        for rtok in replacement.into_iter().rev() {
            work.push(WorkItem::Tok(rtok));
        }
    }

    output
}

fn push_hide_unique(hide: &mut Vec<Arc<str>>, name: &Arc<str>) {
    if !hide.iter().any(|h| h == name) {
        hide.push(Arc::clone(name));
    }
}

fn record_top_invocation_ref(
    is_top_call: bool,
    macro_id: MacroId,
    range: Range,
    ctx: &mut ExpandCtx<'_>,
) -> Option<usize> {
    if !is_top_call {
        return None;
    }
    let idx = ctx.refs.len();
    ctx.refs.push(MacroRef {
        macro_id,
        range,
        kind: MacroRefKind::Invocation,
        expanded_text: None,
        const_value: None,
    });
    Some(idx)
}

fn finalize_invocation_ref(refs: &mut [MacroRef], ref_idx: usize, expanded: &[ExpToken]) {
    let text = format_tokens(expanded);
    let const_value = eval_expanded_const(expanded);
    if let Some(r) = refs.get_mut(ref_idx) {
        r.expanded_text = Some(text);
        r.const_value = const_value;
    }
}

/// Evaluates `tokens` as a strict integer constant expression (for clangd-style hover value).
#[must_use]
pub fn eval_expanded_const(tokens: &[ExpToken]) -> Option<ConstVal> {
    let expr_toks: Vec<ExprTok<'_>> = tokens
        .iter()
        .map(|t| ExprTok {
            kind: t.kind,
            text: t.text.as_ref(),
        })
        .collect();
    eval_strict_const_expr(&expr_toks)
}

fn expand_dynamic_builtin(tok: &ExpToken, ctx: &mut ExpandCtx<'_>) -> Option<ExpToken> {
    let (kind, text) = match tok.text.as_ref() {
        "__LINE__" => (
            PPTokenKind::Number,
            Arc::from((tok.origin_range.start.line + 1).to_string()),
        ),
        "__FILE__" => {
            let escaped = escape_c_string(&ctx.current_file.to_string_lossy());
            (PPTokenKind::StringLit, Arc::from(format!("\"{escaped}\"")))
        }
        "__COUNTER__" => {
            let val = *ctx.counter;
            *ctx.counter = val.wrapping_add(1);
            (PPTokenKind::Number, Arc::from(val.to_string()))
        }
        _ => return None,
    };

    Some(ExpToken {
        kind,
        text,
        origin_range: tok.origin_range,
        is_synthesized: true,
        leading_space: tok.leading_space,
        hide_set: tok.hide_set.clone(),
    })
}

fn peek_next_is_lparen(
    work: &mut Vec<WorkItem>,
    deferred: &mut Vec<WorkItem>,
    pull_next_line: &mut dyn FnMut() -> Option<Vec<ExpToken>>,
) -> bool {
    loop {
        match work.pop() {
            Some(m @ WorkItem::EndTopInvocation { .. }) => deferred.push(m),
            Some(WorkItem::Tok(t)) => {
                let is_lparen = t.kind == PPTokenKind::Punct && t.text.as_ref() == "(";
                work.push(WorkItem::Tok(t));
                return is_lparen;
            }
            None => {
                // Only pull next line if available (allows multi-line `MACRO\n(args)` in C)
                let Some(next_line) = pull_next_line() else {
                    return false;
                };
                for t in next_line.into_iter().rev() {
                    work.push(WorkItem::Tok(t));
                }
            }
        }
    }
}

fn collect_macro_args(
    work: &mut Vec<WorkItem>,
    deferred: &mut Vec<WorkItem>,
    pull_next_line: &mut dyn FnMut() -> Option<Vec<ExpToken>>,
) -> Option<(Vec<Vec<ExpToken>>, ExpToken)> {
    // Consume the opening `(`
    let Some(WorkItem::Tok(lparen)) = work.pop() else {
        return None;
    };
    debug_assert_eq!(lparen.text.as_ref(), "(");

    let mut rollback: Vec<ExpToken> = vec![lparen];
    let mut args: Vec<Vec<ExpToken>> = Vec::new();
    let mut cur: Vec<ExpToken> = Vec::new();
    let mut paren_depth = 1u32;

    loop {
        let Some(item) = work.pop() else {
            let Some(next_line) = pull_next_line() else {
                // Unclosed `(` (e.g. mid-typing): restore all consumed tokens so no code is lost.
                for t in rollback.into_iter().rev() {
                    work.push(WorkItem::Tok(t));
                }
                return None;
            };
            for t in next_line.into_iter().rev() {
                work.push(WorkItem::Tok(t));
            }
            continue;
        };

        match item {
            m @ WorkItem::EndTopInvocation { .. } => deferred.push(m),
            WorkItem::Tok(t) => {
                rollback.push(t.clone());
                if t.kind == PPTokenKind::Punct {
                    match t.text.as_ref() {
                        "(" => {
                            paren_depth += 1;
                            cur.push(t);
                            continue;
                        }
                        ")" => {
                            paren_depth -= 1;
                            if paren_depth == 0 {
                                if !args.is_empty() || !cur.is_empty() {
                                    args.push(cur);
                                }
                                return Some((args, t));
                            }
                            cur.push(t);
                            continue;
                        }
                        "," if paren_depth == 1 => {
                            args.push(std::mem::take(&mut cur));
                            continue;
                        }
                        _ => {}
                    }
                }
                cur.push(t);
            }
        }
    }
}

/// Records `ArgumentRef`s for active macros appearing verbatim in macro arguments
/// (e.g. `REGS` and `PUSH` in `MAP(REGS, PUSH)`), while letting nested expanding macro
/// calls in arguments record their own `Invocation` refs during argument prescan.
fn record_unexpanded_arg_macro_refs(raw_args: &[Vec<ExpToken>], ctx: &mut ExpandCtx<'_>) {
    for arg in raw_args {
        for (i, tok) in arg.iter().enumerate() {
            if tok.is_synthesized || tok.kind != PPTokenKind::Ident {
                continue;
            }
            let Some(&macro_id) = ctx.active.get(&tok.text) else {
                continue;
            };
            let mdef = &ctx.macros[macro_id.0];
            let followed_by_lparen = arg
                .get(i + 1)
                .is_some_and(|n| n.kind == PPTokenKind::Punct && n.text.as_ref() == "(");
            // If it will be expanded directly as an object-like or `M(...)` call during prescan,
            // leave room for prescan to record the richer `Invocation` ref with its expanded text;
            // otherwise (function-like macro passed by name, e.g. `REGS`/`PUSH`) record `ArgumentRef`.
            if mdef.params.is_some() && !followed_by_lparen {
                push_arg_ref_dedup(ctx.refs, macro_id, tok.origin_range);
            }
        }
    }
}

fn push_arg_ref_dedup(refs: &mut Vec<MacroRef>, macro_id: MacroId, range: Range) {
    if !refs.iter().any(|r| r.range == range) {
        refs.push(MacroRef {
            macro_id,
            range,
            kind: MacroRefKind::ArgumentRef,
            expanded_text: None,
            const_value: None,
        });
    }
}

fn intersect_hide_sets(a: &[Arc<str>], b: &[Arc<str>]) -> Vec<Arc<str>> {
    if a.is_empty() || b.is_empty() {
        return Vec::new();
    }
    a.iter()
        .filter(|x| b.iter().any(|y| y == *x))
        .cloned()
        .collect()
}

fn instantiate_object_macro(
    mdef: &MacroDef,
    invocation_range: Range,
    hide: &[Arc<str>],
) -> Vec<ExpToken> {
    let mut seq: Vec<PasteItem> = mdef
        .body
        .iter()
        .map(|t| {
            if t.kind == PPTokenKind::Punct && t.text.as_ref() == "##" {
                PasteItem::Glue
            } else {
                PasteItem::Tok(ExpToken {
                    kind: t.kind,
                    text: Arc::clone(&t.text),
                    origin_range: invocation_range,
                    is_synthesized: true,
                    leading_space: t.leading_space,
                    hide_set: hide.to_vec(),
                })
            }
        })
        .collect();
    apply_token_pasting(&mut seq, invocation_range);
    seq.into_iter()
        .filter_map(|item| match item {
            PasteItem::Tok(t) => Some(t),
            PasteItem::Placemarker | PasteItem::Glue => None,
        })
        .collect()
}

#[derive(Clone)]
enum PasteItem {
    Tok(ExpToken),
    Placemarker,
    Glue,
}

#[allow(clippy::too_many_arguments)]
fn substitute_function_macro(
    mdef: &MacroDef,
    params: &[Arc<str>],
    raw_args: &[Vec<ExpToken>],
    invocation_range: Range,
    hide: &[Arc<str>],
    ctx: &mut ExpandCtx<'_>,
    depth: usize,
) -> Vec<ExpToken> {
    let fixed_count = params.len();

    // Build variadic argument by joining remaining args with `,`
    let mut va_raw: Vec<ExpToken> = Vec::new();
    if mdef.variadic_param.is_some() && raw_args.len() > fixed_count {
        for (k, arg) in raw_args[fixed_count..].iter().enumerate() {
            if k > 0 {
                va_raw.push(ExpToken {
                    kind: PPTokenKind::Punct,
                    text: Arc::from(","),
                    origin_range: invocation_range,
                    is_synthesized: true,
                    leading_space: false,
                    hide_set: Vec::new(),
                });
            }
            va_raw.extend(arg.iter().cloned());
        }
    }

    // Lazily prescan (expand) arguments only when substituted in non-# / non-## positions
    let mut prescanned_fixed: Vec<Option<Vec<ExpToken>>> = vec![None; fixed_count];
    let mut prescanned_va: Option<Vec<ExpToken>> = None;

    let mut seq = substitute_body_slice(
        &mdef.body,
        params,
        mdef.variadic_param.as_deref(),
        raw_args,
        &va_raw,
        &mut prescanned_fixed,
        &mut prescanned_va,
        invocation_range,
        ctx,
        depth,
    );

    // Record `ArgumentRef` for any macro names inside raw args that were never prescanned
    // (e.g. `##` operands like `concat_temp(A, B)` where `A` wasn't expanded during prescan).
    if ctx.record_refs {
        for (idx, prescanned) in prescanned_fixed.iter().enumerate() {
            if prescanned.is_none()
                && let Some(arg) = raw_args.get(idx)
            {
                for tok in arg {
                    if !tok.is_synthesized
                        && tok.kind == PPTokenKind::Ident
                        && let Some(&mid) = ctx.active.get(&tok.text)
                    {
                        push_arg_ref_dedup(ctx.refs, mid, tok.origin_range);
                    }
                }
            }
        }
    }

    apply_token_pasting(&mut seq, invocation_range);

    let mut out = Vec::with_capacity(seq.len());
    for item in seq {
        if let PasteItem::Tok(mut t) = item {
            for h in hide {
                t.add_hide(h);
            }
            out.push(t);
        }
    }
    out
}

enum ParamRef {
    Fixed(usize),
    Variadic,
}

fn lookup_param(
    name: &str,
    params: &[Arc<str>],
    variadic_name: Option<&str>,
) -> Option<ParamRef> {
    if let Some(va) = variadic_name
        && name == va
    {
        return Some(ParamRef::Variadic);
    }
    params
        .iter()
        .position(|p| p.as_ref() == name)
        .map(ParamRef::Fixed)
}

#[allow(clippy::too_many_arguments)]
fn substitute_body_slice(
    body: &[PPToken],
    params: &[Arc<str>],
    variadic_name: Option<&str>,
    raw_args: &[Vec<ExpToken>],
    va_raw: &[ExpToken],
    prescanned_fixed: &mut [Option<Vec<ExpToken>>],
    prescanned_va: &mut Option<Vec<ExpToken>>,
    invocation_range: Range,
    ctx: &mut ExpandCtx<'_>,
    depth: usize,
) -> Vec<PasteItem> {
    let mut out: Vec<PasteItem> = Vec::with_capacity(body.len());
    let mut i = 0usize;

    while i < body.len() {
        let tok = &body[i];

        // 1. GNU `, ## __VA_ARGS__` (or `, ## named_va`) comma-elision extension
        if tok.kind == PPTokenKind::Punct
            && tok.text.as_ref() == ","
            && i + 2 < body.len()
            && body[i + 1].kind == PPTokenKind::Punct
            && body[i + 1].text.as_ref() == "##"
            && body[i + 2].kind == PPTokenKind::Ident
            && matches!(
                lookup_param(&body[i + 2].text, params, variadic_name),
                Some(ParamRef::Variadic)
            )
        {
            if va_raw.is_empty() {
                // Swallow the comma and empty variadic arg
                out.push(PasteItem::Placemarker);
            } else {
                out.push(PasteItem::Tok(ExpToken {
                    kind: PPTokenKind::Punct,
                    text: Arc::from(","),
                    origin_range: invocation_range,
                    is_synthesized: true,
                    leading_space: tok.leading_space,
                    hide_set: Vec::new(),
                }));
                let expanded = prescan_slot(prescanned_va, va_raw, ctx, depth);
                push_arg_tokens(&mut out, expanded, true);
            }
            i += 3;
            continue;
        }

        // 2. C23 `__VA_OPT__(...)`
        if variadic_name.is_some()
            && tok.kind == PPTokenKind::Ident
            && tok.text.as_ref() == "__VA_OPT__"
            && body
                .get(i + 1)
                .is_some_and(|n| n.kind == PPTokenKind::Punct && n.text.as_ref() == "(")
            && let Some(close_idx) = find_matching_rparen(body, i + 1)
        {
            let va_expanded = prescan_slot(prescanned_va, va_raw, ctx, depth);
            if va_expanded.is_empty() {
                out.push(PasteItem::Placemarker);
            } else {
                let mut inner = substitute_body_slice(
                    &body[i + 2..close_idx],
                    params,
                    variadic_name,
                    raw_args,
                    va_raw,
                    prescanned_fixed,
                    prescanned_va,
                    invocation_range,
                    ctx,
                    depth,
                );
                if let Some(PasteItem::Tok(first)) = inner.first_mut() {
                    first.leading_space = tok.leading_space;
                }
                if inner.is_empty() {
                    out.push(PasteItem::Placemarker);
                } else {
                    out.extend(inner);
                }
            }
            i = close_idx + 1;
            continue;
        }

        // 3. Stringification `# param` (in `-x assembler-with-cpp`, `#` NOT followed by a
        //    formal parameter is preserved verbatim as a `#` punctuator for ARM/ARM64 immediates!)
        if tok.kind == PPTokenKind::Punct
            && tok.text.as_ref() == "#"
            && let Some(next) = body.get(i + 1)
            && next.kind == PPTokenKind::Ident
            && let Some(param_ref) = lookup_param(&next.text, params, variadic_name)
        {
            let raw = match param_ref {
                ParamRef::Fixed(idx) => raw_args.get(idx).map_or(&[][..], Vec::as_slice),
                ParamRef::Variadic => va_raw,
            };
            out.push(PasteItem::Tok(ExpToken {
                kind: PPTokenKind::StringLit,
                text: Arc::from(stringify_tokens(raw)),
                origin_range: invocation_range,
                is_synthesized: true,
                leading_space: tok.leading_space,
                hide_set: Vec::new(),
            }));
            i += 2;
            continue;
        }

        // 4. Token-pasting operator `##`
        if tok.kind == PPTokenKind::Punct && tok.text.as_ref() == "##" {
            out.push(PasteItem::Glue);
            i += 1;
            continue;
        }

        // 5. Formal parameter substitution
        if tok.kind == PPTokenKind::Ident
            && let Some(param_ref) = lookup_param(&tok.text, params, variadic_name)
        {
            let prev_is_glue = matches!(out.last(), Some(PasteItem::Glue));
            let next_is_glue = body
                .get(i + 1)
                .is_some_and(|n| n.kind == PPTokenKind::Punct && n.text.as_ref() == "##");

            if prev_is_glue || next_is_glue {
                // ISO C: arguments adjacent to `##` are substituted WITHOUT prescanning!
                let raw = match param_ref {
                    ParamRef::Fixed(idx) => raw_args.get(idx).map_or(&[][..], Vec::as_slice),
                    ParamRef::Variadic => va_raw,
                };
                if raw.is_empty() {
                    out.push(PasteItem::Placemarker);
                } else {
                    push_arg_tokens(&mut out, raw, tok.leading_space);
                }
            } else {
                let expanded: &[ExpToken] = match param_ref {
                    ParamRef::Fixed(idx) => {
                        let raw = raw_args.get(idx).map_or(&[][..], Vec::as_slice);
                        prescan_slot(&mut prescanned_fixed[idx], raw, ctx, depth)
                    }
                    ParamRef::Variadic => prescan_slot(prescanned_va, va_raw, ctx, depth),
                };
                push_arg_tokens(&mut out, expanded, tok.leading_space);
            }
            i += 1;
            continue;
        }

        // 6. Regular body token (synthesized from the macro definition)
        out.push(PasteItem::Tok(ExpToken {
            kind: tok.kind,
            text: Arc::clone(&tok.text),
            origin_range: invocation_range,
            is_synthesized: true,
            leading_space: tok.leading_space,
            hide_set: Vec::new(),
        }));
        i += 1;
    }

    out
}

fn prescan_slot<'a>(
    cache: &'a mut Option<Vec<ExpToken>>,
    raw: &[ExpToken],
    ctx: &mut ExpandCtx<'_>,
    depth: usize,
) -> &'a [ExpToken] {
    cache.get_or_insert_with(|| {
        let mut no_more = || None;
        expand_inner(raw.to_vec(), ctx, &mut no_more, depth, true)
    })
}

fn push_arg_tokens(out: &mut Vec<PasteItem>, arg: &[ExpToken], first_space: bool) {
    for (idx, t) in arg.iter().enumerate() {
        let mut cloned = t.clone();
        if idx == 0 {
            cloned.leading_space = first_space;
        }
        out.push(PasteItem::Tok(cloned));
    }
}

fn find_matching_rparen(tokens: &[PPToken], lparen_idx: usize) -> Option<usize> {
    let mut depth = 0u32;
    for (idx, tok) in tokens.iter().enumerate().skip(lparen_idx) {
        if tok.kind == PPTokenKind::Punct {
            if tok.text.as_ref() == "(" {
                depth += 1;
            } else if tok.text.as_ref() == ")" {
                depth -= 1;
                if depth == 0 {
                    return Some(idx);
                }
            }
        }
    }
    None
}

/// Performs all `##` token pastes left-to-right on `seq`.
fn apply_token_pasting(seq: &mut Vec<PasteItem>, invocation_range: Range) {
    if !seq.iter().any(|x| matches!(x, PasteItem::Glue)) {
        return;
    }

    let mut out: Vec<PasteItem> = Vec::with_capacity(seq.len());
    let mut i = 0usize;
    while i < seq.len() {
        if matches!(seq[i], PasteItem::Glue) {
            i += 1;
            let Some(rhs) = seq.get(i).cloned() else {
                break;
            };
            i += 1;

            let lhs = out.pop().unwrap_or(PasteItem::Placemarker);
            match (lhs, rhs) {
                (PasteItem::Placemarker, PasteItem::Placemarker) => {
                    out.push(PasteItem::Placemarker);
                }
                (PasteItem::Placemarker, PasteItem::Tok(r)) => out.push(PasteItem::Tok(r)),
                (PasteItem::Tok(l), PasteItem::Placemarker) => out.push(PasteItem::Tok(l)),
                (PasteItem::Tok(l), PasteItem::Tok(r)) => {
                    let combined = format!("{}{}", l.text, r.text);
                    let relexed = lex_snippet(&combined);
                    let hide = intersect_hide_sets(&l.hide_set, &r.hide_set);
                    if relexed.is_empty() {
                        out.push(PasteItem::Placemarker);
                    } else {
                        for (k, pt) in relexed.into_iter().enumerate() {
                            out.push(PasteItem::Tok(ExpToken {
                                kind: pt.kind,
                                text: pt.text,
                                origin_range: invocation_range,
                                is_synthesized: true,
                                leading_space: if k == 0 { l.leading_space } else { false },
                                hide_set: hide.clone(),
                            }));
                        }
                    }
                }
                (PasteItem::Glue, _) | (_, PasteItem::Glue) => {}
            }
            continue;
        }
        out.push(seq[i].clone());
        i += 1;
    }
    *seq = out;
}

fn stringify_tokens(tokens: &[ExpToken]) -> String {
    let mut raw = String::new();
    for (idx, t) in tokens.iter().enumerate() {
        if idx > 0 && t.leading_space {
            raw.push(' ');
        }
        raw.push_str(&t.text);
    }
    format!("\"{}\"", escape_c_string(raw.trim()))
}

fn escape_c_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            _ => out.push(ch),
        }
    }
    out
}

/// Formats expanded tokens into clean, readable text (respecting `leading_space` and avoiding
/// accidental identifier/number pasting when two alnum tokens meet with `leading_space == false`).
#[must_use]
pub fn format_tokens(tokens: &[ExpToken]) -> String {
    let mut out = String::new();
    let mut prev_kind: Option<PPTokenKind> = None;
    let mut prev_text: &str = "";

    for (idx, tok) in tokens.iter().enumerate() {
        let needs_space = if idx == 0 {
            false
        } else if tok.leading_space {
            true
        } else {
            // Prevent adjacent identifiers/numbers from visually merging into one token
            matches!(
                (prev_kind, tok.kind),
                (
                    Some(PPTokenKind::Ident | PPTokenKind::Number),
                    PPTokenKind::Ident | PPTokenKind::Number
                )
            ) || (prev_text == "+" && tok.text.as_ref() == "+")
                || (prev_text == "-" && tok.text.as_ref() == "-")
        };

        if needs_space {
            out.push(' ');
        }
        out.push_str(&tok.text);
        prev_kind = Some(tok.kind);
        prev_text = tok.text.as_ref();
    }
    out
}
