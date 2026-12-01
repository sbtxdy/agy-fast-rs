//! Unit tests for AST syntax checking, noise span extraction, and static import extraction.

use crate::TreeSitterAstAnalyzer;
use agy_core::{AstAnalyzer, ImportedModule, NoiseKind, NoiseSpan};
use std::path::Path;

fn assert_span_exact(
    spans: &[NoiseSpan],
    lines: &[&str],
    line: usize,
    kind: NoiseKind,
    expected: &str,
) {
    assert!(
        spans
            .iter()
            .any(|s| s.line == line && s.kind == kind && &lines[line - 1][s.start_byte..s.end_byte] == expected),
        "missing {kind:?} span {expected:?} on line {line}: {spans:?}"
    );
}

fn assert_span_covers(spans: &[NoiseSpan], kind: NoiseKind, offset: usize) {
    assert!(
        spans
            .iter()
            .any(|s| s.kind == kind && s.start_byte <= offset && offset < s.end_byte),
        "missing {kind:?} span covering byte {offset}: {spans:?}"
    );
}

fn assert_import(
    imps: &[ImportedModule],
    spec: &str,
    kind: &str,
    reexport: Option<bool>,
    line: Option<usize>,
) {
    assert!(
        imps.iter().any(|m| {
            m.specifier == spec
                && m.kind == kind
                && reexport.is_none_or(|r| m.is_reexport == r)
                && line.is_none_or(|l| m.line == l)
        }),
        "missing import ({spec:?}, {kind:?}, reexport={reexport:?}, line={line:?}) in {imps:?}"
    );
}

#[test]
fn check_syntax_reports_clean_broken_and_unsupported_paths() {
    let analyzer = TreeSitterAstAnalyzer;

    for (name, src) in [
        ("lib.rs", "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n"),
        ("index.ts", "export const sum = (a: number, b: number): number => a + b;\n"),
        ("data.json", "{\"ok\": true, \"n\": 42}\n"),
    ] {
        let rep = analyzer.check_syntax(Path::new(name), src);
        assert!(rep.supported && rep.issues.is_empty(), "expected clean for {name}: {rep:?}");
    }

    let broken_rs = analyzer.check_syntax(
        Path::new("broken.rs"),
        "pub fn broken(x: i32) -> i32 {\n    let y = ;\n    x\n}\n",
    );
    assert!(broken_rs.supported && !broken_rs.issues.is_empty());
    assert_eq!(broken_rs.issues[0].line, 2);
    assert!(broken_rs.issues[0].column >= 1);
    assert!(broken_rs.issues[0].snippet.contains("let y ="));

    let broken_ts = analyzer.check_syntax(
        Path::new("broken.ts"),
        "export function greet(name: string {\n  return name;\n}\n",
    );
    assert!(broken_ts.supported && !broken_ts.issues.is_empty());
    assert_eq!(broken_ts.issues[0].line, 1);
    assert!(broken_ts.issues[0].column >= 1);

    let broken_json =
        analyzer.check_syntax(Path::new("broken.json"), "{\n  \"a\": 1,\n  \"b\":\n}\n");
    assert!(broken_json.supported && !broken_json.issues.is_empty());
    assert!(broken_json.issues[0].line == 3 || broken_json.issues[0].line == 4);

    // JSONC / tsconfig / jsconfig must be treated as unsupported (no false positives on comments)
    let jsonc_src = "{\n  // legal jsonc comment\n  \"compilerOptions\": { \"strict\": true }\n}\n";
    for jsonc_name in [
        "settings.jsonc",
        "tsconfig.json",
        "tsconfig.app.json",
        "jsconfig.json",
        "jsconfig.base.json",
    ] {
        let rep = analyzer.check_syntax(Path::new(jsonc_name), jsonc_src);
        assert!(!rep.supported && rep.issues.is_empty(), "expected unsupported for {jsonc_name}: {rep:?}");
    }

    // Approximate dialect extensions must return unsupported to avoid false syntax warnings
    for (name, sample) in [
        ("theme.scss", "$primary: #333;\n@mixin btn { color: $primary; }\n"),
        ("vars.less", "@base: #f938ab;\n.box { color: @base; }\n"),
        ("header.h", "namespace demo { class Widget { public: int id; }; }\n"),
        (".zshrc", "setopt HIST_IGNORE_DUPS\n(( count++ ))\n"),
        ("env.zsh", "typeset -A map=(a 1 b 2)\n"),
    ] {
        let rep = analyzer.check_syntax(Path::new(name), sample);
        assert!(!rep.supported && rep.issues.is_empty(), "expected unsupported for {name}: {rep:?}");
    }

    // Non-Tree-sitter path and > 2 MiB file return unsupported
    assert!(!analyzer.check_syntax(Path::new("README.md"), "# Heading\n").supported);
    let oversized = "fn a() {}\n".repeat(250_000);
    assert!(oversized.len() > 2 * 1024 * 1024);
    assert!(!analyzer.check_syntax(Path::new("huge.rs"), &oversized).supported);
}

#[test]
fn check_syntax_pinpoints_unclosed_delimiters_past_leading_items() {
    let analyzer = TreeSitterAstAnalyzer;

    // Leading valid `use` on line 1 + unclosed `{` on line 3 must pinpoint line 3, not line 1.
    let rs_unclosed = "\
use crate::config::{AppConfig, default_config};

pub fn run_job(cfg: &AppConfig) -> u64 {
    cfg.timeout_ms * u64::from(cfg.retry_limit)


pub fn run_default() -> u64 {
    let cfg = default_config();
    run_job(&cfg)
}
";
    let rs_rep = analyzer.check_syntax(Path::new("service.rs"), rs_unclosed);
    assert!(rs_rep.supported && !rs_rep.issues.is_empty());
    assert!(
        rs_rep.issues[0].line == 3 || rs_rep.issues[0].line == 4,
        "expected unclosed brace error inside run_job (L3-L4) instead of leading use (L1), got: {:?}",
        rs_rep.issues
    );
    assert!(
        !rs_rep.issues[0].snippet.contains("use crate::config"),
        "must not report leading valid import line, got: {:?}",
        rs_rep.issues
    );

    // Single-function EOF unclosed `{` after leading `use` must also avoid `1:1`.
    let rs_eof_unclosed = "\
use std::path::Path;

pub fn open_only(p: &Path) -> bool {
    p.exists()
";
    let rs_eof_rep = analyzer.check_syntax(Path::new("eof_unclosed.rs"), rs_eof_unclosed);
    assert!(rs_eof_rep.supported && !rs_eof_rep.issues.is_empty());
    assert!(
        rs_eof_rep.issues[0].line >= 3,
        "expected EOF unclosed brace error on/after line 3, not line 1, got: {:?}",
        rs_eof_rep.issues
    );

    // TypeScript: leading valid import + unclosed function brace on line 3.
    let ts_unclosed = "\
import { helper } from './helper';

export function compute(x: number): number {
  const y = helper(x);

export function ok(): number {
  return 1;
}
";
    let ts_rep = analyzer.check_syntax(Path::new("calc.ts"), ts_unclosed);
    assert!(ts_rep.supported && !ts_rep.issues.is_empty());
    assert!(
        ts_rep.issues[0].line >= 3,
        "expected TS error on/after line 3, not leading import, got: {:?}",
        ts_rep.issues
    );
}

#[test]
fn extract_noise_spans_handles_comments_strings_templates_and_crlf() {
    let analyzer = TreeSitterAstAnalyzer;

    // Rust: single-line comment, inline string + trailing comment, multi-line block comment, CRLF
    let rs_src = "// header comment\r\nfn demo() {\r\n    let msg = \"hello world\"; // trailing\r\n    /* block\r\n       comment */\r\n}\r\n";
    let rs_spans = analyzer.extract_noise_spans(Path::new("demo.rs"), rs_src);
    let rs_lines: Vec<&str> = rs_src.split('\n').map(|l| l.trim_end_matches('\r')).collect();

    assert!(
        rs_spans
            .windows(2)
            .all(|w| (w[0].line, w[0].start_byte) <= (w[1].line, w[1].start_byte))
    );
    for sp in &rs_spans {
        let line_text = rs_lines[sp.line - 1];
        assert!(sp.end_byte <= line_text.len(), "span {sp:?} exceeds line: {line_text:?}");
        let slice = &line_text[sp.start_byte..sp.end_byte];
        assert!(!slice.contains('\r') && !slice.contains('\n'));
    }

    assert_span_exact(&rs_spans, &rs_lines, 1, NoiseKind::Comment, "// header comment");
    assert_span_exact(&rs_spans, &rs_lines, 3, NoiseKind::StringLiteral, "\"hello world\"");
    assert_span_exact(&rs_spans, &rs_lines, 3, NoiseKind::Comment, "// trailing");
    assert_span_exact(&rs_spans, &rs_lines, 4, NoiseKind::Comment, "/* block");
    assert_span_exact(&rs_spans, &rs_lines, 5, NoiseKind::Comment, "       comment */");

    // JS template string with interpolation must NOT mark `${compute(arg)}` as noise
    let js_line = "const out = `prefix ${compute(\"inner\")} suffix`; // tail";
    let js_spans = analyzer.extract_noise_spans(Path::new("tpl.ts"), js_line);

    let compute_start = js_line.find("compute").expect("compute offset");
    let compute_end = compute_start + "compute".len();
    assert!(
        !js_spans
            .iter()
            .any(|s| s.line == 1 && s.start_byte < compute_end && compute_start < s.end_byte),
        "interpolation code `compute` was wrongly marked as noise: {js_spans:?}"
    );
    assert_span_covers(&js_spans, NoiseKind::StringLiteral, js_line.find("prefix").expect("prefix"));
    assert_span_covers(&js_spans, NoiseKind::StringLiteral, js_line.find("suffix").expect("suffix"));
    assert_span_covers(&js_spans, NoiseKind::StringLiteral, js_line.find("inner").expect("inner"));
    assert_span_exact(&js_spans, &[js_line], 1, NoiseKind::Comment, "// tail");

    // Python f-string with interpolation must NOT mark `user.name` as noise
    let py_line = "msg = f\"hello {user.name} world\"";
    let py_spans = analyzer.extract_noise_spans(Path::new("tpl.py"), py_line);
    let expr_start = py_line.find("user.name").expect("expr offset");
    let expr_end = expr_start + "user.name".len();
    assert!(
        !py_spans
            .iter()
            .any(|s| s.line == 1 && s.start_byte < expr_end && expr_start < s.end_byte),
        "f-string interpolation `user.name` was wrongly marked as noise: {py_spans:?}"
    );
    assert_span_covers(&py_spans, NoiseKind::StringLiteral, py_line.find("hello").expect("hello"));
}

#[test]
fn extract_imports_covers_ts_rust_python_go_c_java_csharp_php_ruby_and_vue() {
    let analyzer = TreeSitterAstAnalyzer;

    // TS/JS: import, reexport, dynamic import(), require()
    let ts_src = "\
import { a } from './alpha';
export { b } from './beta';
export * from './gamma';
const cjs = require('./cjs');
async function load() {
  return import('./lazy');
}
";
    let ts_imps = analyzer.extract_imports(Path::new("app.ts"), ts_src);
    assert_import(&ts_imps, "./alpha", "import", Some(false), Some(1));
    assert_import(&ts_imps, "./beta", "reexport", Some(true), Some(2));
    assert_import(&ts_imps, "./gamma", "reexport", Some(true), Some(3));
    assert_import(&ts_imps, "./cjs", "require", Some(false), Some(4));
    assert_import(&ts_imps, "./lazy", "import", Some(false), Some(6));

    // Vue SFC <script> shifted line numbers
    let vue_src = "<template><div/></template>\n<script lang=\"ts\">\nimport Foo from './Foo.vue';\n</script>\n";
    let vue_imps = analyzer.extract_imports(Path::new("App.vue"), vue_src);
    assert_eq!(vue_imps.len(), 1);
    assert_eq!(vue_imps[0].specifier, "./Foo.vue");
    assert_eq!(vue_imps[0].line, 3);

    // Rust: nested braces, alias stripping, pub use reexport, external mod vs inline mod super:: normalization
    let rs_src = "\
use crate::foo::{bar, baz::qux as q};
pub use crate::api::{self, Client as ApiClient};
use super::parent_mod;
mod sub;
pub mod pub_sub;
mod inline_tests {
    use super::*;
    use super::helper;
    use super::super::grandparent;
}
";
    let rs_imps = analyzer.extract_imports(Path::new("lib.rs"), rs_src);
    assert_import(&rs_imps, "crate::foo::bar", "use", Some(false), None);
    assert_import(&rs_imps, "crate::foo::baz::qux", "use", Some(false), None);
    assert_import(&rs_imps, "crate::api", "use", Some(true), None);
    assert_import(&rs_imps, "crate::api::Client", "use", Some(true), None);
    assert_import(&rs_imps, "super::parent_mod", "use", None, None);
    assert_import(&rs_imps, "sub", "mod", Some(false), Some(4));
    assert_import(&rs_imps, "pub_sub", "mod", None, Some(5));
    assert!(
        !rs_imps.iter().any(|m| m.specifier == "inline_tests" && m.kind == "mod"),
        "inline `mod inline_tests {{ ... }}` must be excluded: {rs_imps:?}"
    );
    assert!(
        !rs_imps.iter().any(|m| m.specifier == "super::*"),
        "inline `use super::*;` stays in-file and must not emit a parent import: {rs_imps:?}"
    );
    assert_import(&rs_imps, "self::helper", "use", None, None);
    assert_import(&rs_imps, "super::grandparent", "use", None, None);

    // Python: absolute, relative, from-submod, and wildcard imports
    let py_src = "\
import os.path
import json as j, sys
from .foo import bar
from ..pkg.mod import x, y as z
from . import helper, util as u
from .foo import *
from pkg import submod, util as pu
from pkg import *
";
    let py_imps = analyzer.extract_imports(Path::new("mod.py"), py_src);
    let py_specs: Vec<&str> = py_imps.iter().map(|m| m.specifier.as_str()).collect();
    for expected in [
        "os.path",
        "json",
        "sys",
        ".foo.bar",
        "..pkg.mod.x",
        "..pkg.mod.y",
        ".helper",
        ".util",
        ".foo",
        "pkg.submod",
        "pkg.util",
        "pkg",
    ] {
        assert!(
            py_specs.contains(&expected),
            "missing python import {expected}: {py_specs:?}"
        );
    }

    // Go: single and block imports
    let go_src = "package main\nimport \"fmt\"\nimport (\n    \"os\"\n    h \"net/http\"\n)\n";
    let go_imps = analyzer.extract_imports(Path::new("main.go"), go_src);
    assert_eq!(go_imps.len(), 3);
    assert_eq!(go_imps[0].specifier, "fmt");
    assert_eq!(go_imps[1].specifier, "os");
    assert_eq!(go_imps[2].specifier, "net/http");
    assert_eq!(go_imps[2].line, 5);

    // C / C++ includes
    let c_imps = analyzer.extract_imports(Path::new("main.c"), "#include \"local.h\"\n#include <stdio.h>\n");
    assert_eq!(c_imps.len(), 2);
    assert_eq!((c_imps[0].specifier.as_str(), c_imps[0].kind.as_str()), ("local.h", "include"));
    assert_eq!((c_imps[1].specifier.as_str(), c_imps[1].kind.as_str()), ("<stdio.h>", "include"));

    // Java, C#, PHP, Ruby
    let java_imps = analyzer.extract_imports(Path::new("App.java"), "import java.util.List;\nimport java.io.*;\n");
    assert_eq!(java_imps.len(), 2);
    assert_eq!(java_imps[0].specifier, "java.util.List");
    assert_eq!(java_imps[1].specifier, "java.io.*");

    let cs_imps = analyzer.extract_imports(Path::new("Program.cs"), "using System.Text;\nusing IO = System.IO;\n");
    assert_eq!(cs_imps.len(), 2);
    assert_eq!(cs_imps[0].specifier, "System.Text");
    assert_eq!(cs_imps[1].specifier, "System.IO");

    let php_imps = analyzer.extract_imports(
        Path::new("index.php"),
        "<?php\nuse App\\Models\\{User, Post as BlogPost};\nrequire_once 'bootstrap.php';\n",
    );
    assert_import(&php_imps, "App\\Models\\User", "use", None, None);
    assert_import(&php_imps, "App\\Models\\Post", "use", None, None);
    assert_import(&php_imps, "bootstrap.php", "require", None, None);

    let rb_imps = analyzer.extract_imports(Path::new("app.rb"), "require 'json'\nrequire_relative './helper'\n");
    assert_eq!(rb_imps.len(), 2);
    assert_eq!((rb_imps[0].specifier.as_str(), rb_imps[0].kind.as_str()), ("json", "require"));
    assert_eq!((rb_imps[1].specifier.as_str(), rb_imps[1].kind.as_str()), ("./helper", "require_relative"));
}

#[test]
fn b2_extract_imports_captures_rust_qualified_paths_and_filters_false_positives() {
    let analyzer = TreeSitterAstAnalyzer;
    let rs_src = "\
use agy_core::paths::already_used;

pub fn demo<T: agy_core::AstAnalyzer>(arg: Foo<agy_core::Bar>) -> crate::types::Res {
    let _ = agy_core::paths::already_used();
    let _ = agy_core::paths::rel_posix_under();
    let _ = agy_core::paths::rel_posix_under();
    let _ = crate::paths::resolve_path();
    let _ = super::sibling::helper();
    let _ = ::agy_core::limits::DEFAULT_CAP;
    let _ = serde_json::json!({ \"ok\": true });
    let _ = <T as agy_core::traits::Runner>::run();
    let _ = agy_core::boxed::Wrapper::<crate::model::Item>::new();

    // False positives that must NOT be emitted as kind=\"path\"
    let _ = Self::default();
    let _ = String::from(\"hi\");
    let _ = Option::Some(1);
    let _ = Vec::new();
    let _ = Path::new(\".\");
    let _ = std::fs::read(\"a\");
    let _ = core::mem::size_of::<u8>();
    let _ = alloc::vec::Vec::<u8>::new();
    let _ = u64::from(1u32);
    let _ = usize::MAX;
    let _ = x::single_letter();
    todo!()
}

mod inline_tests {
    fn check() {
        let _ = super::helper::run();
        let _ = super::super::root_mod::ping();
        let _ = self::local_only();
    }
}
";
    let imps = analyzer.extract_imports(Path::new("src/demo.rs"), rs_src);

    assert_import(&imps, "agy_core::paths::already_used", "use", Some(false), Some(1));
    assert!(
        !imps
            .iter()
            .any(|m| m.specifier == "agy_core::paths::already_used" && m.kind == "path"),
        "already `use`-imported path must not duplicate as kind=\"path\": {imps:?}"
    );

    assert_import(&imps, "agy_core::AstAnalyzer", "path", Some(false), Some(3));
    assert_import(&imps, "agy_core::Bar", "path", Some(false), Some(3));
    assert_import(&imps, "crate::types::Res", "path", Some(false), Some(3));
    assert_import(&imps, "agy_core::paths::rel_posix_under", "path", Some(false), Some(5));
    assert_eq!(
        imps.iter()
            .filter(|m| m.specifier == "agy_core::paths::rel_posix_under")
            .count(),
        1,
        "repeated qualified path must deduplicate to first line: {imps:?}"
    );
    assert_import(&imps, "crate::paths::resolve_path", "path", Some(false), Some(7));
    assert_import(&imps, "super::sibling::helper", "path", Some(false), Some(8));
    assert_import(&imps, "::agy_core::limits::DEFAULT_CAP", "path", Some(false), Some(9));
    assert_import(&imps, "serde_json::json", "path", Some(false), Some(10));
    assert_import(&imps, "agy_core::traits::Runner", "path", Some(false), Some(11));
    assert_import(&imps, "agy_core::boxed::Wrapper", "path", Some(false), Some(12));
    assert_import(&imps, "crate::model::Item", "path", Some(false), Some(12));

    // Inline mod normalization
    assert_import(&imps, "self::helper::run", "path", Some(false), Some(31));
    assert_import(&imps, "super::root_mod::ping", "path", Some(false), Some(32));
    assert!(
        !imps.iter().any(|m| m.specifier.contains("local_only")),
        "inline mod `self::local_only` must be dropped: {imps:?}"
    );

    // False-positive rejection
    for forbidden in [
        "Self::default",
        "String::from",
        "Option::Some",
        "Vec::new",
        "Path::new",
        "std::fs::read",
        "core::mem::size_of",
        "alloc::vec::Vec",
        "u64::from",
        "usize::MAX",
        "x::single_letter",
    ] {
        assert!(
            !imps.iter().any(|m| m.specifier == forbidden),
            "false positive qualified path {forbidden} should be filtered: {imps:?}"
        );
    }
}
