//! AST-native compact field and enum-variant extraction for `signatures` type previews.

use agyrs_core::lex::collapse_compact_ws;
use tree_sitter::Node;

use super::analysis::{WalkControl, walk_tree_preorder};
use super::c_oo::c_contains_func_declarator;
use super::extract::TsCtx;

const MAX_COLLECTED_FIELDS: usize = 256;

/// Returns `node`'s UTF-8 text with any nested Tree-sitter comment/attribute nodes removed.
fn node_text_clean(node: Node<'_>, ctx: &TsCtx<'_>, skip_kinds: &[&str]) -> String {
    let base = node.start_byte();
    let end = node.end_byte();
    let mut skipped: Vec<(usize, usize)> = Vec::new();

    walk_tree_preorder(node, |cur| {
        if cur.id() == node.id() {
            return WalkControl::Continue;
        }
        let k = cur.kind();
        if k.contains("comment") || skip_kinds.contains(&k) {
            skipped.push((cur.start_byte(), cur.end_byte()));
            return WalkControl::SkipChildren;
        }
        WalkControl::Continue
    });

    if skipped.is_empty() {
        return collapse_compact_ws(ctx.text(node));
    }

    skipped.sort_unstable();
    let mut buf = String::with_capacity(end - base);
    let mut cursor = base;
    for (s, e) in skipped {
        if s > cursor
            && let Ok(seg) = std::str::from_utf8(&ctx.src[cursor..s])
        {
            buf.push_str(seg);
            buf.push(' ');
        }
        cursor = cursor.max(e);
    }
    if cursor < end
        && let Ok(seg) = std::str::from_utf8(&ctx.src[cursor..end])
    {
        buf.push_str(seg);
    }
    collapse_compact_ws(&buf)
}

fn push_trimmed(out: &mut Vec<String>, raw: String) {
    let trimmed = raw.trim().trim_end_matches([';', ',']).trim();
    if !trimmed.is_empty() && out.len() < MAX_COLLECTED_FIELDS {
        out.push(trimmed.to_string());
    }
}

pub(crate) fn extract_rust_struct_fields(node: Node<'_>, ctx: &TsCtx<'_>) -> Vec<String> {
    let Some(body) = node.child_by_field_name("body") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut c = body.walk();
    for ch in body.named_children(&mut c) {
        if ch.kind() == "field_declaration" {
            push_trimmed(&mut out, node_text_clean(ch, ctx, &["attribute_item"]));
        }
    }
    out
}

pub(crate) fn extract_rust_enum_variants(node: Node<'_>, ctx: &TsCtx<'_>) -> Vec<String> {
    let Some(body) = node.child_by_field_name("body") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut c = body.walk();
    for ch in body.named_children(&mut c) {
        if ch.kind() != "enum_variant" {
            continue;
        }
        let Some(name_node) = ch.child_by_field_name("name") else {
            continue;
        };
        let name = ctx.text(name_node).trim();
        if name.is_empty() {
            continue;
        }
        let item = match ch.child_by_field_name("body") {
            Some(vbody) if vbody.kind() == "field_declaration_list" => {
                format!("{name} {{ ... }}")
            }
            Some(vbody) if vbody.kind() == "ordered_field_declaration_list" => {
                format!("{name}{}", node_text_clean(vbody, ctx, &["attribute_item"]))
            }
            _ => name.to_string(),
        };
        push_trimmed(&mut out, item);
    }
    out
}

pub(crate) fn extract_ts_object_fields(body: Node<'_>, ctx: &TsCtx<'_>) -> Vec<String> {
    let mut out = Vec::new();
    let mut c = body.walk();
    for ch in body.named_children(&mut c) {
        if matches!(
            ch.kind(),
            "property_signature"
                | "method_signature"
                | "index_signature"
                | "call_signature"
                | "construct_signature"
        ) {
            push_trimmed(&mut out, node_text_clean(ch, ctx, &["decorator"]));
        }
    }
    out
}

pub(crate) fn extract_ts_enum_variants(node: Node<'_>, ctx: &TsCtx<'_>) -> Vec<String> {
    let Some(body) = node.child_by_field_name("body") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut c = body.walk();
    for ch in body.named_children(&mut c) {
        let name_node = match ch.kind() {
            "enum_assignment" => ch.child_by_field_name("name"),
            "property_identifier" | "string" => Some(ch),
            _ => None,
        };
        if let Some(n) = name_node {
            push_trimmed(&mut out, collapse_compact_ws(ctx.text(n)));
        }
    }
    out
}

pub(crate) fn extract_go_type_fields(type_node: Node<'_>, ctx: &TsCtx<'_>) -> Vec<String> {
    let mut out = Vec::new();
    match type_node.kind() {
        "struct_type" => {
            let mut c = type_node.walk();
            let Some(list) = type_node
                .named_children(&mut c)
                .find(|ch| ch.kind() == "field_declaration_list")
            else {
                return out;
            };
            let mut lc = list.walk();
            for ch in list.named_children(&mut lc) {
                if ch.kind() == "field_declaration" {
                    let text = node_text_clean(
                        ch,
                        ctx,
                        &["raw_string_literal", "interpreted_string_literal"],
                    );
                    push_trimmed(&mut out, text);
                }
            }
        }
        "interface_type" => {
            let mut c = type_node.walk();
            for ch in type_node.named_children(&mut c) {
                if matches!(
                    ch.kind(),
                    "method_elem"
                        | "method_spec"
                        | "type_elem"
                        | "type_identifier"
                        | "qualified_type"
                ) {
                    push_trimmed(&mut out, node_text_clean(ch, ctx, &[]));
                }
            }
        }
        _ => {}
    }
    out
}

pub(crate) fn extract_python_class_fields(node: Node<'_>, ctx: &TsCtx<'_>) -> Vec<String> {
    let Some(body) = node.child_by_field_name("body") else {
        return Vec::new();
    };
    let is_enum = node
        .child_by_field_name("superclasses")
        .is_some_and(|s| ctx.text(s).contains("Enum"));
    let mut out = Vec::new();
    let mut c = body.walk();
    for stmt in body.named_children(&mut c) {
        if stmt.kind() != "expression_statement" {
            continue;
        }
        let Some(assign) = stmt.named_child(0) else {
            continue;
        };
        if assign.kind() != "assignment" {
            continue;
        }
        let Some(left) = assign.child_by_field_name("left") else {
            continue;
        };
        if left.kind() != "identifier" {
            continue;
        }
        let lhs = ctx.text(left).trim();
        if lhs.is_empty() {
            continue;
        }
        if let Some(ty) = assign.child_by_field_name("type") {
            if !lhs.starts_with("__") {
                let ty_clean = node_text_clean(ty, ctx, &[]);
                if !ty_clean.is_empty() {
                    push_trimmed(&mut out, format!("{lhs}: {ty_clean}"));
                }
            }
        } else if is_enum && !lhs.starts_with('_') && assign.child_by_field_name("right").is_some()
        {
            push_trimmed(&mut out, lhs.to_string());
        }
    }
    out
}

pub(crate) fn extract_c_cpp_type_fields(node: Node<'_>, ctx: &TsCtx<'_>) -> Vec<String> {
    let Some(body) = node.child_by_field_name("body") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut c = body.walk();
    if node.kind() == "enum_specifier" {
        for ch in body.named_children(&mut c) {
            if ch.kind() == "enumerator"
                && let Some(name) = ch.child_by_field_name("name")
            {
                push_trimmed(&mut out, collapse_compact_ws(ctx.text(name)));
            }
        }
    } else {
        for ch in body.named_children(&mut c) {
            if ch.kind() == "field_declaration"
                && !ch
                    .child_by_field_name("declarator")
                    .is_some_and(c_contains_func_declarator)
            {
                push_trimmed(&mut out, node_text_clean(ch, ctx, &[]));
            }
        }
    }
    out
}

pub(crate) fn extract_oo_type_fields(node: Node<'_>, ctx: &TsCtx<'_>, kind: &str) -> Vec<String> {
    let Some(body) = node.child_by_field_name("body") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut c = body.walk();
    match kind {
        "enum" => {
            for ch in body.named_children(&mut c) {
                if matches!(
                    ch.kind(),
                    "enum_constant" | "enum_member_declaration" | "enum_case"
                ) && let Some(name) = ch.child_by_field_name("name")
                {
                    push_trimmed(&mut out, collapse_compact_ws(ctx.text(name)));
                }
            }
        }
        "interface" | "struct" => {
            for ch in body.named_children(&mut c) {
                let keep = match ch.kind() {
                    "field_declaration" | "constant_declaration" | "property_declaration" => true,
                    "method_declaration" if kind == "interface" => true,
                    _ => false,
                };
                if keep {
                    let raw = node_text_clean(
                        ch,
                        ctx,
                        &["attribute_list", "annotation", "marker_annotation"],
                    );
                    let head = raw.split('{').next().unwrap_or(&raw).trim();
                    push_trimmed(&mut out, head.to_string());
                }
            }
        }
        _ => {}
    }
    out
}
