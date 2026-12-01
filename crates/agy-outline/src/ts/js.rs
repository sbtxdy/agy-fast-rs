//! Tree-sitter AST extractor for TypeScript, TSX, and JavaScript.

use agy_core::OutlineSymbol;
use tree_sitter::Node;

use super::extract::{
    MAX_CONTAINER_DEPTH, TsCtx, clean_name, format_compact_tag, make_symbol, strip_quotes,
    summarize_tag_list,
};
use super::fields::{extract_ts_enum_variants, extract_ts_object_fields};
use super::js_exports::{
    ContainerScope, emit_renamed_export_clause, scan_container_scope, try_extract_cjs_export,
    unwrap_js_parens,
};

#[derive(Clone, Copy)]
struct JsStmtCtx<'a, 'tree> {
    exported: bool,
    outer_span: Option<(usize, usize)>,
    outer_decorators: &'a [Node<'tree>],
    depth: usize,
    scope: &'a ContainerScope,
}

pub(crate) fn extract_ts_js_from_root(root: Node<'_>, ctx: &TsCtx<'_>) -> Vec<OutlineSymbol> {
    let mut out = Vec::new();
    collect_ts_js_container(root, ctx, 0, &mut out);
    out
}

fn collect_child_decorators<'tree>(node: Node<'tree>) -> Vec<Node<'tree>> {
    let mut c = node.walk();
    node.named_children(&mut c)
        .filter(|ch| ch.kind() == "decorator")
        .collect()
}

fn collect_preceding_sibling_decorators<'tree>(node: Node<'tree>) -> Vec<Node<'tree>> {
    let mut out = Vec::new();
    let mut prev = node.prev_named_sibling();
    while let Some(sib) = prev {
        match sib.kind() {
            "decorator" => out.push(sib),
            "comment" => {}
            _ => break,
        }
        prev = sib.prev_named_sibling();
    }
    out.reverse();
    out
}

fn summarize_ts_decorators(decorators: &[Node<'_>], ctx: &TsCtx<'_>) -> Option<String> {
    let tags: Vec<String> = decorators
        .iter()
        .map(|&d| format_compact_tag(ctx.text(d), 36))
        .filter(|t| !t.is_empty())
        .collect();
    summarize_tag_list(&tags)
}

fn first_decl_line_skipping_decorators(node: Node<'_>) -> usize {
    let mut c = node.walk();
    for ch in node.children(&mut c) {
        let k = ch.kind();
        if k != "decorator" && !k.contains("comment") {
            return ch.start_position().row + 1;
        }
    }
    node.start_position().row + 1
}

pub(super) fn build_js_class<'tree>(
    node: Node<'tree>,
    name: String,
    span: (usize, usize),
    exported: bool,
    outer_decorators: &[Node<'tree>],
    depth: usize,
    ctx: &TsCtx<'_>,
) -> OutlineSymbol {
    let mut decorators = outer_decorators.to_vec();
    decorators.extend(collect_child_decorators(node));
    let mut class_span = span;
    if let Some(first) = decorators.first() {
        class_span.0 = class_span.0.min(first.start_position().row + 1);
    }
    let detail = summarize_ts_decorators(&decorators, ctx);
    let children = if depth < MAX_CONTAINER_DEPTH {
        node.child_by_field_name("body")
            .map(|body| collect_ts_class_members(body, ctx, exported))
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let mut sym = make_symbol("class", name, class_span, exported, detail, children);
    sym.decl_line = first_decl_line_skipping_decorators(node);
    sym
}

fn collect_ts_js_container(
    container: Node<'_>,
    ctx: &TsCtx<'_>,
    depth: usize,
    out: &mut Vec<OutlineSymbol>,
) {
    let scope = scan_container_scope(container, ctx, depth);
    let base_ctx = JsStmtCtx {
        exported: false,
        outer_span: None,
        outer_decorators: &[],
        depth,
        scope: &scope,
    };
    let mut cursor = container.walk();
    for node in container.named_children(&mut cursor) {
        collect_ts_js_statement(node, ctx, base_ctx, out);
    }
}

fn collect_ts_js_statement<'tree>(
    node: Node<'tree>,
    ctx: &TsCtx<'_>,
    stmt_ctx: JsStmtCtx<'_, 'tree>,
    out: &mut Vec<OutlineSymbol>,
) {
    let span = stmt_ctx.outer_span.unwrap_or_else(|| ctx.span(node));
    match node.kind() {
        "export_statement" => {
            let export_span = ctx.span(node);
            let outer_decorators = collect_child_decorators(node);
            if let Some(decl) = node.child_by_field_name("declaration") {
                let nested_ctx = JsStmtCtx {
                    exported: true,
                    outer_span: Some(export_span),
                    outer_decorators: &outer_decorators,
                    depth: stmt_ctx.depth,
                    scope: stmt_ctx.scope,
                };
                collect_ts_js_statement(decl, ctx, nested_ctx, out);
            } else if let Some(val) = node.child_by_field_name("value") {
                let inner = unwrap_js_parens(val);
                if inner.kind() == "identifier"
                    && stmt_ctx
                        .scope
                        .declared_kinds
                        .contains_key(&clean_name(ctx.text(inner), 80))
                {
                    return;
                }
                collect_ts_default_value(val, ctx, export_span, &outer_decorators, stmt_ctx.depth, out);
            } else {
                let has_source = node.child_by_field_name("source").is_some();
                let mut c = node.walk();
                let mut emitted_clause = false;
                for ch in node.named_children(&mut c) {
                    if !has_source && ch.kind() == "export_clause" {
                        emit_renamed_export_clause(ch, ctx, stmt_ctx.scope, out);
                        emitted_clause = true;
                    } else if !emitted_clause
                        && matches!(
                            ch.kind(),
                            "class"
                                | "class_declaration"
                                | "abstract_class_declaration"
                                | "function_declaration"
                                | "generator_function_declaration"
                                | "function_expression"
                                | "generator_function"
                                | "arrow_function"
                        )
                    {
                        collect_ts_default_value(
                            ch,
                            ctx,
                            export_span,
                            &outer_decorators,
                            stmt_ctx.depth,
                            out,
                        );
                        break;
                    }
                }
            }
        }
        "ambient_declaration" => {
            let nested_ctx = JsStmtCtx {
                outer_span: Some(span),
                ..stmt_ctx
            };
            let mut c = node.walk();
            for ch in node.named_children(&mut c) {
                collect_ts_js_statement(ch, ctx, nested_ctx, out);
            }
        }
        "class_declaration" | "abstract_class_declaration" | "class" => {
            let raw_name = ctx.field_text(node, "name");
            let is_exported = stmt_ctx.exported
                || raw_name
                    .as_deref()
                    .is_some_and(|n| stmt_ctx.scope.deferred_exports.contains(n));
            let name = raw_name.unwrap_or_else(|| "default".to_string());
            out.push(build_js_class(
                node,
                name,
                span,
                is_exported,
                stmt_ctx.outer_decorators,
                stmt_ctx.depth,
                ctx,
            ));
        }
        "function_declaration"
        | "generator_function_declaration"
        | "function_signature"
        | "interface_declaration"
        | "type_alias_declaration"
        | "enum_declaration"
        | "internal_module"
        | "module" => {
            let Some(name) = ctx.field_text(node, "name") else {
                return;
            };
            let is_exported = stmt_ctx.exported || stmt_ctx.scope.deferred_exports.contains(&name);
            let kind = match node.kind() {
                "function_declaration" | "generator_function_declaration" | "function_signature" => {
                    "function"
                }
                "interface_declaration" => "interface",
                "type_alias_declaration" => "type",
                "enum_declaration" => "enum",
                _ => "namespace",
            };
            let mut children = Vec::new();
            if kind == "namespace"
                && stmt_ctx.depth < MAX_CONTAINER_DEPTH
                && let Some(body) = node.child_by_field_name("body")
            {
                collect_ts_js_container(body, ctx, stmt_ctx.depth + 1, &mut children);
            }
            let mut sym = make_symbol(kind, name, span, is_exported, None, children);
            match node.kind() {
                "interface_declaration" => {
                    if let Some(body) = node.child_by_field_name("body") {
                        sym.fields = extract_ts_object_fields(body, ctx);
                    }
                }
                "type_alias_declaration" => {
                    if let Some(val) = node.child_by_field_name("value")
                        && val.kind() == "object_type"
                    {
                        sym.fields = extract_ts_object_fields(val, ctx);
                    }
                }
                "enum_declaration" => {
                    sym.fields = extract_ts_enum_variants(node, ctx);
                }
                _ => {}
            }
            out.push(sym);
        }
        "lexical_declaration" | "variable_declaration" => {
            let mut c = node.walk();
            let declarators: Vec<Node<'_>> = node
                .named_children(&mut c)
                .filter(|ch| ch.kind() == "variable_declarator")
                .collect();
            let single = declarators.len() == 1;
            let default_kind = if node.kind() == "variable_declaration" {
                "var"
            } else {
                "const"
            };
            for decl in declarators {
                let Some(name_node) = decl.child_by_field_name("name") else {
                    continue;
                };
                let item_span = if single { span } else { ctx.span(decl) };
                if name_node.kind() == "identifier" {
                    let name = clean_name(ctx.text(name_node), 80);
                    if name.is_empty() {
                        continue;
                    }
                    let is_exported =
                        stmt_ctx.exported || stmt_ctx.scope.deferred_exports.contains(&name);
                    let val = decl.child_by_field_name("value").map(unwrap_js_parens);
                    if val.is_some_and(is_js_fn_expr) {
                        out.push(make_symbol(
                            "function",
                            name,
                            item_span,
                            is_exported,
                            None,
                            Vec::new(),
                        ));
                    } else if let Some(cls) = val
                        && is_js_class_expr(cls)
                    {
                        out.push(build_js_class(
                            cls,
                            name,
                            item_span,
                            is_exported,
                            &[],
                            stmt_ctx.depth,
                            ctx,
                        ));
                    } else if is_exported {
                        out.push(make_symbol(
                            default_kind,
                            name,
                            item_span,
                            true,
                            None,
                            Vec::new(),
                        ));
                    }
                } else if matches!(name_node.kind(), "object_pattern" | "array_pattern") {
                    let mut names = Vec::new();
                    collect_js_pattern_idents(name_node, ctx, &mut names);
                    for name in names {
                        let is_exported =
                            stmt_ctx.exported || stmt_ctx.scope.deferred_exports.contains(&name);
                        if is_exported {
                            out.push(make_symbol(
                                default_kind,
                                name,
                                item_span,
                                true,
                                None,
                                Vec::new(),
                            ));
                        }
                    }
                }
            }
        }
        "expression_statement" => {
            if stmt_ctx.depth == 0
                && let Some(expr) = node.named_child(0)
                && !try_extract_cjs_export(expr, ctx, span, stmt_ctx.depth, stmt_ctx.scope, out)
            {
                try_extract_js_test_call(expr, ctx, 0, out);
            }
        }
        _ => {}
    }
}

pub(super) fn collect_ts_default_value<'tree>(
    val: Node<'tree>,
    ctx: &TsCtx<'_>,
    span: (usize, usize),
    outer_decorators: &[Node<'tree>],
    depth: usize,
    out: &mut Vec<OutlineSymbol>,
) {
    match val.kind() {
        "function_declaration"
        | "generator_function_declaration"
        | "function_expression"
        | "generator_function"
        | "arrow_function" => {
            let name = ctx
                .field_text(val, "name")
                .unwrap_or_else(|| "default".to_string());
            out.push(make_symbol("function", name, span, true, None, Vec::new()));
        }
        "class" | "class_declaration" | "abstract_class_declaration" => {
            let name = ctx
                .field_text(val, "name")
                .unwrap_or_else(|| "default".to_string());
            out.push(build_js_class(val, name, span, true, outer_decorators, depth, ctx));
        }
        _ => {
            out.push(make_symbol("default", "default", span, true, None, Vec::new()));
        }
    }
}

pub(super) fn is_js_fn_expr(node: Node<'_>) -> bool {
    matches!(
        node.kind(),
        "arrow_function" | "function_expression" | "generator_function" | "function"
    )
}

pub(super) fn is_js_class_expr(node: Node<'_>) -> bool {
    matches!(
        node.kind(),
        "class" | "class_declaration" | "abstract_class_declaration"
    )
}

pub(super) fn collect_js_pattern_idents(
    node: Node<'_>,
    ctx: &TsCtx<'_>,
    out: &mut Vec<String>,
) {
    match node.kind() {
        "identifier" | "shorthand_property_identifier_pattern" => {
            let name = clean_name(ctx.text(node), 80);
            if !name.is_empty() {
                out.push(name);
            }
        }
        "pair_pattern" => {
            if let Some(val) = node.child_by_field_name("value") {
                collect_js_pattern_idents(val, ctx, out);
            }
        }
        "assignment_pattern" | "object_assignment_pattern" => {
            if let Some(left) = node.child_by_field_name("left") {
                collect_js_pattern_idents(left, ctx, out);
            }
        }
        "object_pattern" | "array_pattern" | "rest_pattern" => {
            let mut c = node.walk();
            for ch in node.named_children(&mut c) {
                collect_js_pattern_idents(ch, ctx, out);
            }
        }
        _ => {}
    }
}

fn ts_member_is_private(node: Node<'_>, name: &str, ctx: &TsCtx<'_>) -> bool {
    if name.starts_with('#') {
        return true;
    }
    let mut c = node.walk();
    node.children(&mut c).any(|ch| {
        ch.kind() == "accessibility_modifier"
            && matches!(ctx.text(ch).trim(), "private" | "protected")
    })
}

fn ts_member_span_and_detail(
    node: Node<'_>,
    ctx: &TsCtx<'_>,
) -> ((usize, usize), usize, Option<String>) {
    let (mut start_line, end_line) = ctx.span(node);
    let decl_line = first_decl_line_skipping_decorators(node);
    let mut decorators = collect_preceding_sibling_decorators(node);
    decorators.extend(collect_child_decorators(node));
    if let Some(first) = decorators.first() {
        start_line = start_line.min(first.start_position().row + 1);
    }
    ((start_line, end_line), decl_line, summarize_ts_decorators(&decorators, ctx))
}

pub(super) fn collect_ts_class_members(
    body: Node<'_>,
    ctx: &TsCtx<'_>,
    parent_exported: bool,
) -> Vec<OutlineSymbol> {
    let mut members = Vec::new();
    let mut cursor = body.walk();
    for node in body.named_children(&mut cursor) {
        let name = match node.kind() {
            "method_definition" | "method_signature" | "abstract_method_signature" => {
                ctx.field_text(node, "name")
            }
            "public_field_definition" | "field_definition"
                if node.child_by_field_name("value").is_some_and(is_js_fn_expr) =>
            {
                ctx.field_text(node, "name")
                    .or_else(|| ctx.field_text(node, "property"))
            }
            _ => None,
        };
        if let Some(name) = name {
            let exported = parent_exported && !ts_member_is_private(node, &name, ctx);
            let (span, decl_line, detail) = ts_member_span_and_detail(node, ctx);
            let mut sym = make_symbol("method", name, span, exported, detail, Vec::new());
            sym.decl_line = decl_line;
            members.push(sym);
        }
    }
    members
}

fn try_extract_js_test_call(
    expr: Node<'_>,
    ctx: &TsCtx<'_>,
    depth: usize,
    out: &mut Vec<OutlineSymbol>,
) {
    if expr.kind() != "call_expression" {
        return;
    }
    let Some(func) = expr.child_by_field_name("function") else {
        return;
    };
    let kind = match ctx.text(func).trim().split('.').next().unwrap_or("") {
        "describe" | "suite" => "suite",
        "it" | "test" => "test",
        _ => return,
    };
    let Some(args) = expr.child_by_field_name("arguments") else {
        return;
    };
    let Some(first_arg) = args
        .named_child(0)
        .filter(|n| matches!(n.kind(), "string" | "template_string"))
    else {
        return;
    };
    let label = clean_name(strip_quotes(ctx.text(first_arg)), 64);
    if label.is_empty() {
        return;
    }
    let mut children = Vec::new();
    if kind == "suite"
        && depth == 0
        && let Some(cb) = args.named_child(1)
        && let Some(body) = cb.child_by_field_name("body")
    {
        let mut c = body.walk();
        for stmt in body.named_children(&mut c) {
            if stmt.kind() == "expression_statement"
                && let Some(inner) = stmt.named_child(0)
            {
                try_extract_js_test_call(inner, ctx, depth + 1, &mut children);
            }
        }
    }
    out.push(make_symbol(kind, label, ctx.span(expr), false, None, children));
}
