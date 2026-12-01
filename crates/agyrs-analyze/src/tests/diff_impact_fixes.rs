use super::{TempDirGuard, run_git_sync};
use crate::diff_impact::git::{ContentSource, fetch_file_content};
use crate::diff_impact::signature::extract_signature_fingerprint_with_lang;
use crate::{AnalyzeRuntimeConfig, run_diff_impact};
use agyrs_core::lang::FileLang;
use agyrs_outline::TreeSitterAstAnalyzer;
use serde_json::json;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn encode_utf16le_bom(text: &str) -> Vec<u8> {
    let mut out = vec![0xFF, 0xFE];
    for unit in text.encode_utf16() {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out
}

fn encode_utf16be_bom(text: &str) -> Vec<u8> {
    let mut out = vec![0xFE, 0xFF];
    for unit in text.encode_utf16() {
        out.extend_from_slice(&unit.to_be_bytes());
    }
    out
}

#[test]
fn signature_matrix_handles_generics_type_braces_callbacks_go_py_cpp_and_inline_attrs() {
    let ts_generic = [
        "export function pick<T extends { id: string }>(item: T): { ok: boolean } {",
        "  return { ok: Boolean(item.id) };",
        "}",
    ];
    let (sig, end_ln) =
        extract_signature_fingerprint_with_lang(&ts_generic, 1, 3, Some(FileLang::TypeScript));
    assert_eq!(
        sig,
        "export function pick<T extends { id: string }>(item: T): { ok: boolean }"
    );
    assert_eq!(end_ln, 1);

    let ts_cb = [
        "export const run = (cb: (x: number) => void): { ok: boolean } => {",
        "  cb(1);",
        "  return { ok: true };",
        "};",
    ];
    let (cb_sig, _) =
        extract_signature_fingerprint_with_lang(&ts_cb, 1, 4, Some(FileLang::TypeScript));
    assert_eq!(
        cb_sig,
        "export const run = (cb: (x: number) => void): { ok: boolean } =>"
    );

    let ts_type_v1 = ["export type Config = { host: string; port: number };"];
    let ts_type_v2 = ["export type Config = { host: string; port: string };"];
    let (t1, _) =
        extract_signature_fingerprint_with_lang(&ts_type_v1, 1, 1, Some(FileLang::TypeScript));
    let (t2, _) =
        extract_signature_fingerprint_with_lang(&ts_type_v2, 1, 1, Some(FileLang::TypeScript));
    assert_eq!(t1, "export type Config = { host: string; port: number }");
    assert_ne!(t1, t2);

    let ts_iface = ["export interface User {", "  id: string;", "}"];
    let (iface_sig, _) =
        extract_signature_fingerprint_with_lang(&ts_iface, 1, 3, Some(FileLang::TypeScript));
    assert_eq!(iface_sig, "export interface User { id: string; }");

    let ts_cmp = ["export function cmp(flag = a < b) {", "  return flag;", "}"];
    let (cmp_sig, _) =
        extract_signature_fingerprint_with_lang(&ts_cmp, 1, 3, Some(FileLang::TypeScript));
    assert_eq!(cmp_sig, "export function cmp(flag = a < b)");

    let go_empty = [
        "func notify(done chan struct{}, payload interface{}) struct{} {",
        "    return struct{}{}",
        "}",
    ];
    let (go_sig, _) = extract_signature_fingerprint_with_lang(&go_empty, 1, 3, Some(FileLang::Go));
    assert_eq!(
        go_sig,
        "func notify(done chan struct{}, payload interface{}) struct{}"
    );

    let py_v1 = ["def calc(x: int) -> int: return x + 1"];
    let py_v2 = ["def calc(x: int) -> int: return x + 2"];
    let py_v3 = ["def calc(x: float) -> int: return int(x)"];
    let (p1, _) = extract_signature_fingerprint_with_lang(&py_v1, 1, 1, Some(FileLang::Python));
    let (p2, _) = extract_signature_fingerprint_with_lang(&py_v2, 1, 1, Some(FileLang::Python));
    let (p3, _) = extract_signature_fingerprint_with_lang(&py_v3, 1, 1, Some(FileLang::Python));
    assert_eq!(p1, "def calc(x: int) -> int:");
    assert_eq!(p1, p2);
    assert_ne!(p1, p3);

    let cpp_cls = [
        "class Derived :",
        "    public Base {",
        "public:",
        "    int x;",
        "};",
    ];
    let (cpp_sig, cpp_end) =
        extract_signature_fingerprint_with_lang(&cpp_cls, 1, 5, Some(FileLang::Cpp));
    assert_eq!(cpp_sig, "class Derived : public Base");
    assert_eq!(cpp_end, 2);

    let rust_inline_attr = [
        "#[inline] pub fn calc(a: i32) -> i32",
        "{",
        "    a + 1",
        "}",
    ];
    let (rust_sig, _) =
        extract_signature_fingerprint_with_lang(&rust_inline_attr, 1, 4, Some(FileLang::Rust));
    assert_eq!(rust_sig, "pub fn calc(a: i32) -> i32");

    let ts_inline_dec = ["@Injectable() export class Svc {", "  run() {}", "}"];
    let (dec_sig, _) =
        extract_signature_fingerprint_with_lang(&ts_inline_dec, 1, 3, Some(FileLang::TypeScript));
    assert_eq!(dec_sig, "export class Svc");
}

#[tokio::test]
async fn diff_impact_single_base_includes_untracked_code_files() {
    let dir = TempDirGuard::new("diff-impact-single-untracked");
    run_git_sync(dir.path(), &["init"]);
    dir.write("src/lib.rs", "pub fn stable(x: i32) -> i32 { x }\n");
    run_git_sync(dir.path(), &["add", "."]);
    run_git_sync(dir.path(), &["commit", "-m", "init"]);

    dir.write("src/lib.rs", "pub fn stable(x: i32) -> i32 { x + 1 }\n");
    dir.write(
        "src/brand_new.rs",
        "pub fn brand_new_helper(n: usize) -> usize { n * 2 }\n",
    );

    let out = run_diff_impact(
        json!({ "base": "HEAD", "withCallers": false }),
        dir.path(),
        AnalyzeRuntimeConfig::default(),
        Arc::new(TreeSitterAstAnalyzer),
    )
    .await;

    assert!(!out.is_error, "unexpected error: {}", out.text);
    assert!(
        out.text.contains("### src/brand_new.rs"),
        "expected untracked file in Single base diff:\n{}",
        out.text
    );
    assert!(
        out.text.contains("+ fn brand_new_helper"),
        "expected added symbol for untracked file:\n{}",
        out.text
    );
}

#[tokio::test]
async fn diff_impact_fetches_utf16_git_blobs_and_rejects_binary_blobs() {
    let dir = TempDirGuard::new("diff-impact-utf16-blob");
    run_git_sync(dir.path(), &["init"]);

    let le_src = "export function greet(name: string): string { return name; }\n";
    let be_src = "export function farewell(name: string): string { return name; }\n";
    std::fs::create_dir_all(dir.path().join("src")).expect("create src");
    std::fs::write(dir.path().join("src/u16le.ts"), encode_utf16le_bom(le_src))
        .expect("write utf16le");
    std::fs::write(dir.path().join("src/u16be.ts"), encode_utf16be_bom(be_src))
        .expect("write utf16be");
    std::fs::write(dir.path().join("src/raw.bin"), [0x00u8, 0x01, 0x02, 0x03])
        .expect("write binary");

    run_git_sync(dir.path(), &["add", "."]);
    run_git_sync(dir.path(), &["commit", "-m", "utf16 and binary blobs"]);

    let deadline = Instant::now() + Duration::from_secs(10);
    let head = ContentSource::GitRef("HEAD".to_string());

    let le = fetch_file_content(dir.path(), &head, "src/u16le.ts", deadline)
        .await
        .expect("utf16le git blob should decode");
    assert_eq!(le.as_deref(), Some(le_src));

    let be = fetch_file_content(dir.path(), &head, "src/u16be.ts", deadline)
        .await
        .expect("utf16be git blob should decode");
    assert_eq!(be.as_deref(), Some(be_src));

    let bin = fetch_file_content(dir.path(), &head, "src/raw.bin", deadline).await;
    assert_eq!(bin.unwrap_err(), "binary file");
}

#[tokio::test]
async fn diff_impact_tracks_short_names_lang_gated_ctor_turbofish_and_super_callers() {
    let dir = TempDirGuard::new("diff-impact-caller-fixes");
    run_git_sync(dir.path(), &["init"]);

    dir.write(
        "src/utils.ts",
        "\
export function cn(a: string): string {
  return a;
}

export function t(k: string): string {
  return k;
}

export class BaseSvc {
  constructor(url: string) {}
}
",
    );
    dir.write(
        "src/sub.ts",
        "\
import { cn, BaseSvc } from './utils';

export class ChildSvc extends BaseSvc {
  constructor() {
    super('https://example.com');
  }
}

class Unrelated {
  constructor() {
    super();
  }
}

export const cls = cn('btn');
",
    );
    dir.write(
        "src/rust_box.rs",
        "\
pub struct Boxed<T>(pub T);

impl<T> Boxed<T> {
    pub fn new(v: T) -> Self {
        Self(v)
    }

    pub fn constructor(v: T) -> Self {
        Self(v)
    }

    pub fn wrap(v: T) -> Self {
        Self::new(v)
    }
}
",
    );
    dir.write(
        "src/use_box.rs",
        "\
use crate::rust_box::Boxed;

pub fn demo() {
    let _a = Boxed::<i32>::new(1);
    let _b = Boxed::new::<i32>(2);
}
",
    );
    dir.write(
        "src/py_base.py",
        "\
class BaseStore:
    def __init__(self, path):
        self.path = path
",
    );
    dir.write(
        "src/py_sub.py",
        "\
from py_base import BaseStore

class ChildStore(BaseStore):
    def __init__(self):
        super().__init__('data.db')

class OtherSub(OtherBase):
    def __init__(self):
        super().__init__()
",
    );

    run_git_sync(dir.path(), &["add", "."]);
    run_git_sync(dir.path(), &["commit", "-m", "initial"]);

    dir.write(
        "src/utils.ts",
        "\
export function cn(a: string, b: string): string {
  return a + b;
}

export function t(k: string, ns: string): string {
  return ns + k;
}

export class BaseSvc {
  constructor(url: string, timeoutMs: number) {}
}
",
    );
    dir.write(
        "src/rust_box.rs",
        "\
pub struct Boxed<T>(pub T);

impl<T> Boxed<T> {
    pub fn new(v: T, tag: u8) -> Self {
        let _ = tag;
        Self(v)
    }

    pub fn constructor(v: T, tag: u8) -> Self {
        let _ = tag;
        Self(v)
    }

    pub fn wrap(v: T) -> Self {
        Self::new(v)
    }
}
",
    );
    dir.write(
        "src/py_base.py",
        "\
class BaseStore:
    def __init__(self, path, readonly=False):
        self.path = path
        self.readonly = readonly
",
    );

    let out = run_diff_impact(
        json!({ "withCallers": true }),
        dir.path(),
        AnalyzeRuntimeConfig::default(),
        Arc::new(TreeSitterAstAnalyzer),
    )
    .await;

    assert!(!out.is_error, "unexpected error: {}", out.text);
    let callers = out.text.split("## Impacted Callers").nth(1).unwrap_or("");
    for expected in [
        "### cn (2 callers)",
        "src/sub.ts:15: export const cls = cn('btn');",
        "t [skipped: noise name]",
        "Boxed<T>::constructor [skipped: noise name]",
        "### Boxed::new (3 callers)",
        "src/rust_box.rs:15: Self::new(v)",
        "src/use_box.rs:4: let _a = Boxed::<i32>::new(1);",
        "src/use_box.rs:5: let _b = Boxed::new::<i32>(2);",
        "### BaseSvc.constructor (via new BaseSvc(...)) (1 caller)",
        "src/sub.ts:5: super('https://example.com');",
        "### BaseStore.__init__ (via BaseStore(...)) (1 caller)",
        "src/py_sub.py:5: super().__init__('data.db')",
    ] {
        assert!(
            callers.contains(expected),
            "missing {expected:?} in Impacted Callers:\n{}",
            out.text
        );
    }
    for forbidden in [
        "Boxed.constructor (via new Boxed",
        "src/sub.ts:11:",
        "src/py_sub.py:9:",
    ] {
        assert!(
            !callers.contains(forbidden),
            "unexpected false hit {forbidden:?} in Impacted Callers:\n{}",
            out.text
        );
    }
}

#[tokio::test]
async fn diff_impact_handles_trait_impl_keys_go_receiver_rename_and_shifted_container_body() {
    let dir = TempDirGuard::new("diff-impact-symbol-fixes");
    run_git_sync(dir.path(), &["init"]);

    dir.write(
        "src/meter.rs",
        "\
pub struct Meter(pub i64);

impl From<u32> for Meter {
    fn from(v: u32) -> Self {
        Self(i64::from(v))
    }
}

impl From<i64> for Meter {
    fn from(v: i64) -> Self {
        Self(v)
    }
}
",
    );
    dir.write(
        "src/server.go",
        "\
package app

type Server struct{}

func (s *Server) Start(addr string) error {
	return nil
}
",
    );
    dir.write(
        "src/holder.ts",
        "\
export class Holder {
  // legacy note outside child methods
  run(): number {
    return 1;
  }
}
",
    );

    run_git_sync(dir.path(), &["add", "."]);
    run_git_sync(dir.path(), &["commit", "-m", "initial"]);

    // Remove only `impl From<u32> for Meter`; `impl From<i64> for Meter` stays intact.
    dir.write(
        "src/meter.rs",
        "\
pub struct Meter(pub i64);

impl From<i64> for Meter {
    fn from(v: i64) -> Self {
        Self(v)
    }
}
",
    );
    // Rename Go receiver variable `s` -> `srv` without changing receiver type `*Server`.
    dir.write(
        "src/server.go",
        "\
package app

type Server struct{}

func (srv *Server) Start(addr string) error {
	return nil
}
",
    );
    // Shift class down by 10 lines, remove container-level comment outside `run()`, and edit `run()`.
    dir.write(
        "src/holder.ts",
        "\
// pad 1
// pad 2
// pad 3
// pad 4
// pad 5
// pad 6
// pad 7
// pad 8
// pad 9
// pad 10
export class Holder {
  run(): number {
    return 2;
  }
}
",
    );

    let out = run_diff_impact(
        json!({ "withCallers": false }),
        dir.path(),
        AnalyzeRuntimeConfig::default(),
        Arc::new(TreeSitterAstAnalyzer),
    )
    .await;

    assert!(!out.is_error, "unexpected error: {}", out.text);
    assert!(
        out.text.contains("- - fn From<u32> for Meter::from"),
        "expected trait-qualified removed impl method:\n{}",
        out.text
    );
    assert!(
        !out.text.contains("From<i64> for Meter"),
        "untouched second trait impl must not cascade:\n{}",
        out.text
    );
    assert!(
        out.text.contains("~ method (srv *Server) Start"),
        "Go receiver rename should match existing method:\n{}",
        out.text
    );
    assert!(
        !out.text.contains("- - method (s *Server) Start")
            && !out.text.contains("- + method (srv *Server) Start"),
        "Go receiver rename must not trigger remove + add:\n{}",
        out.text
    );
    assert!(
        out.text.contains("~ class Holder [body]"),
        "old-side deletion outside child methods must keep container [body]:\n{}",
        out.text
    );
}

#[tokio::test]
async fn diff_impact_reports_accurate_hint_for_non_ast_untracked_files_only() {
    let dir = TempDirGuard::new("diff-impact-non-ast-untracked");
    run_git_sync(dir.path(), &["init"]);
    dir.write("src/lib.rs", "pub fn keep() -> i32 { 1 }\n");
    run_git_sync(dir.path(), &["add", "."]);
    run_git_sync(dir.path(), &["commit", "-m", "initial"]);

    dir.write("notes.txt", "release checklist\n");

    let out = run_diff_impact(
        json!({ "withCallers": false }),
        dir.path(),
        AnalyzeRuntimeConfig::default(),
        Arc::new(TreeSitterAstAnalyzer),
    )
    .await;

    assert!(!out.is_error, "unexpected error: {}", out.text);
    assert!(
        out.text.contains("No git diff changes detected."),
        "expected no-diff header:\n{}",
        out.text
    );
    assert!(
        out.text.contains(
            "Untracked files (1): notes.txt (non-AST, oversized, or over-cap; not eligible for AST symbol diff)"
        ),
        "expected accurate non-AST untracked hint:\n{}",
        out.text
    );
    assert!(
        !out.text.contains("stage or commit"),
        "outdated `stage or commit` advice must not appear:\n{}",
        out.text
    );
}

#[tokio::test]
async fn diff_impact_rejects_windows_drive_relative_and_control_char_paths() {
    let dir = TempDirGuard::new("diff-impact-checked-paths");
    run_git_sync(dir.path(), &["init"]);
    dir.write("src/lib.rs", "pub fn keep() -> i32 { 1 }\n");
    run_git_sync(dir.path(), &["add", "."]);
    run_git_sync(dir.path(), &["commit", "-m", "initial"]);

    let analyzer = Arc::new(TreeSitterAstAnalyzer);

    if cfg!(windows) {
        for bad in ["C:foo", r"\foo", "/foo/bar"] {
            let bad_path = run_diff_impact(
                json!({ "paths": [bad], "withCallers": false }),
                dir.path(),
                AnalyzeRuntimeConfig::default(),
                analyzer.clone(),
            )
            .await;
            assert!(
                bad_path.is_error && bad_path.text.contains("Windows drive-relative path"),
                "expected drive-relative rejection for diff_impact path {bad:?}, got: {}",
                bad_path.text
            );

            let bad_cwd = run_diff_impact(
                json!({ "withCallers": false }),
                Path::new(bad),
                AnalyzeRuntimeConfig::default(),
                analyzer.clone(),
            )
            .await;
            assert!(
                bad_cwd.is_error && bad_cwd.text.contains("Windows drive-relative path"),
                "expected drive-relative rejection for diff_impact cwd {bad:?}, got: {}",
                bad_cwd.text
            );
        }
    }

    let ctrl_path = run_diff_impact(
        json!({ "paths": ["src/a\0b.rs"], "withCallers": false }),
        dir.path(),
        AnalyzeRuntimeConfig::default(),
        analyzer.clone(),
    )
    .await;
    assert!(
        ctrl_path.is_error && ctrl_path.text.contains("control characters"),
        "expected control-char rejection for diff_impact path, got: {}",
        ctrl_path.text
    );

    let ctrl_cwd = run_diff_impact(
        json!({ "withCallers": false }),
        Path::new("bad\ncwd"),
        AnalyzeRuntimeConfig::default(),
        analyzer,
    )
    .await;
    assert!(
        ctrl_cwd.is_error && ctrl_cwd.text.contains("control characters"),
        "expected control-char rejection for diff_impact cwd, got: {}",
        ctrl_cwd.text
    );
}
