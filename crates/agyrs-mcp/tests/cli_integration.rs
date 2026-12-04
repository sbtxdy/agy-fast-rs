//! End-to-end binary integration tests for `agyrs` dual-shell CLI and MCP compatibility.

use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

const BIN: &str = env!("CARGO_BIN_EXE_agyrs-code");

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "agyrs-cli-it-{prefix}-{}-{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self { path: dir }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn run_bin(args: &[&str], cwd: Option<&Path>, stdin_bytes: Option<&[u8]>) -> Output {
    run_bin_with_env(args, cwd, stdin_bytes, &[], &[])
}

fn run_bin_with_env(
    args: &[&str],
    cwd: Option<&Path>,
    stdin_bytes: Option<&[u8]>,
    set_envs: &[(&str, &str)],
    remove_envs: &[&str],
) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    for key in remove_envs {
        cmd.env_remove(key);
    }
    for (k, v) in set_envs {
        cmd.env(k, v);
    }
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    if stdin_bytes.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    let mut child = cmd.spawn().expect("spawn agyrs binary");
    if let Some(bytes) = stdin_bytes {
        let mut stdin = child.stdin.take().expect("take stdin");
        if let Err(err) = stdin.write_all(bytes)
            && err.kind() != std::io::ErrorKind::BrokenPipe
        {
            panic!("write stdin: {err}");
        }
    }
    child.wait_with_output().expect("wait agyrs")
}

fn stdout_str(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr_str(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test]
fn help_version_and_unknown_subcommand_exit_codes() {
    let help = run_bin(&["--help"], None, None);
    assert_eq!(help.status.code(), Some(0));
    let out = stdout_str(&help);
    for sub in [
        "snapshot",
        "search",
        "outline",
        "apply",
        "verify",
        "diff-impact",
        "dep-graph",
        "schema",
        "mcp",
    ] {
        assert!(out.contains(sub), "help missing {sub}: {out}");
    }

    let ver = run_bin(&["--version"], None, None);
    assert_eq!(ver.status.code(), Some(0));
    assert!(stdout_str(&ver).starts_with("agyrs "));

    let build_info = run_bin(&["--build-info"], None, None);
    assert_eq!(build_info.status.code(), Some(0));
    let bi_json: serde_json::Value =
        serde_json::from_str(stdout_str(&build_info).trim()).expect("valid --build-info JSON");
    assert_eq!(bi_json["name"], "agyrs");
    assert_eq!(bi_json["version"], env!("CARGO_PKG_VERSION"));
    assert!(bi_json["git_sha"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(bi_json["profile"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(bi_json["target"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(bi_json["git_dirty"].is_boolean() || bi_json["git_dirty"].is_null());

    let sub_help = run_bin(&["help", "search"], None, None);
    assert_eq!(sub_help.status.code(), Some(0));
    assert!(stdout_str(&sub_help).contains("--enclosing"));

    let unknown = run_bin(&["does-not-exist"], None, None);
    assert_eq!(unknown.status.code(), Some(2));
    assert!(stderr_str(&unknown).contains("unknown subcommand"));
}

#[test]
fn snapshot_and_outline_subcommands() {
    let ws = TempDirGuard::new("snap-outline");
    let root = ws.path();
    std::fs::create_dir_all(root.join("src")).expect("mkdir src");
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"demo-cli\"\nversion = \"0.1.0\"\n",
    )
    .expect("write Cargo.toml");
    std::fs::write(
        root.join("src/lib.rs"),
        "pub fn exported_fn(x: i32) -> i32 {\n    private_helper(x)\n}\n\nfn private_helper(x: i32) -> i32 {\n    x + 1\n}\n",
    )
    .expect("write lib.rs");

    let snap = run_bin(&["snapshot", "--max-bytes", "1500"], Some(root), None);
    assert_eq!(snap.status.code(), Some(0), "stderr: {}", stderr_str(&snap));
    let snap_out = stdout_str(&snap);
    assert!(snap_out.contains("Cargo.toml (demo-cli)"), "{snap_out}");
    assert!(snap_out.len() <= 1505, "len={}", snap_out.len());

    let outline = run_bin(&["outline", "src/lib.rs", "--exported"], Some(root), None);
    assert_eq!(
        outline.status.code(),
        Some(0),
        "stderr: {}",
        stderr_str(&outline)
    );
    let out_text = stdout_str(&outline);
    assert!(out_text.contains("exported_fn"), "{out_text}");
    assert!(!out_text.contains("private_helper"), "{out_text}");

    let missing = run_bin(&["outline", "src/missing.rs"], Some(root), None);
    assert_eq!(missing.status.code(), Some(1));
    assert!(stderr_str(&missing).contains("ERROR"));

    // Explicit --max-chars > 16384 must auto-raise default inline_max_bytes without --max-bytes.
    let mut big_src = String::new();
    for i in 0..400 {
        big_src.push_str(&format!(
            "pub fn generated_symbol_name_for_budget_test_{i:03}(value: i32) -> i32 {{ value + {i} }}\n"
        ));
    }
    std::fs::write(root.join("src/big.rs"), big_src).expect("write big.rs");
    let big_outline = run_bin(
        &["outline", "src/big.rs", "--max-chars", "20000"],
        Some(root),
        None,
    );
    assert_eq!(
        big_outline.status.code(),
        Some(0),
        "stderr: {}",
        stderr_str(&big_outline)
    );
    let big_out = stdout_str(&big_outline);
    assert!(
        big_out.len() > 16_384,
        "outline --max-chars 20000 should exceed default 16384B cap (got {}B)",
        big_out.len()
    );
}

#[test]
fn outline_directory_view_and_kinds_subcommand() {
    let ws = TempDirGuard::new("outline-dir-kinds");
    let root = ws.path();
    std::fs::create_dir_all(root.join("src/sub")).expect("mkdir src/sub");
    std::fs::write(
        root.join("src/lib.rs"),
        "pub struct Engine;\npub fn boot() {}\nfn internal_boot() {}\n",
    )
    .expect("write lib.rs");
    std::fs::write(
        root.join("src/sub/worker.rs"),
        "pub enum Status { Idle, Busy }\npub fn tick() {}\n",
    )
    .expect("write worker.rs");
    std::fs::write(root.join("src/sub/priv.rs"), "struct PrivateOnly;\n").expect("write priv.rs");

    // 1. Directory input defaults to compact names view + exported focus.
    let dir_auto = run_bin(&["outline", "src"], Some(root), None);
    assert_eq!(
        dir_auto.status.code(),
        Some(0),
        "stderr: {}",
        stderr_str(&dir_auto)
    );
    let auto_text = stdout_str(&dir_auto);
    assert!(auto_text.contains("struct: Engine"), "{auto_text}");
    assert!(auto_text.contains("enum: Status"), "{auto_text}");
    assert!(!auto_text.contains("PrivateOnly"), "{auto_text}");

    // 2. --no-exported + --kinds (and --type alias) includes private structs and filters out fns.
    let kinds_out = run_bin(
        &["outline", "src", "--no-exported", "--type", "struct,enum"],
        Some(root),
        None,
    );
    assert_eq!(
        kinds_out.status.code(),
        Some(0),
        "stderr: {}",
        stderr_str(&kinds_out)
    );
    let kinds_text = stdout_str(&kinds_out);
    assert!(kinds_text.contains("Engine"), "{kinds_text}");
    assert!(kinds_text.contains("Status"), "{kinds_text}");
    assert!(kinds_text.contains("PrivateOnly"), "{kinds_text}");
    assert!(!kinds_text.contains("boot"), "{kinds_text}");

    // 3. --view standard forces line-ranged outline on directory.
    let std_out = run_bin(
        &["outline", "src", "--view", "standard", "-k", "fn"],
        Some(root),
        None,
    );
    assert_eq!(
        std_out.status.code(),
        Some(0),
        "stderr: {}",
        stderr_str(&std_out)
    );
    let std_text = stdout_str(&std_out);
    assert!(std_text.contains("L2 [fn] boot"), "{std_text}");
    assert!(std_text.contains("L2 [fn] tick"), "{std_text}");
    assert!(!std_text.contains("Engine"), "{std_text}");

    // 4. Invalid --view returns CLI usage exit code 2.
    let bad_view = run_bin(&["outline", "src", "--view", "bogus"], Some(root), None);
    assert_eq!(bad_view.status.code(), Some(2));
    assert!(stderr_str(&bad_view).contains("invalid --view"));

    // 5. CLI --json-stdin with higher-priority mode must not be downgraded by --view,
    //    and CLI emits matching precedence notes.
    let json_prec = run_bin(
        &["outline", "--json-stdin", "--view", "names"],
        Some(root),
        Some(br#"{"paths":["src/lib.rs"],"signatures":true}"#),
    );
    assert_eq!(
        json_prec.status.code(),
        Some(0),
        "stderr: {}",
        stderr_str(&json_prec)
    );
    let json_prec_text = stdout_str(&json_prec);
    assert!(
        json_prec_text.contains("[note: signatures takes precedence over view]"),
        "{json_prec_text}"
    );
    assert!(json_prec_text.contains("pub fn boot()"), "{json_prec_text}");
}

#[test]
fn search_single_flags_and_bom_json_stdin_batch() {
    let ws = TempDirGuard::new("search");
    let root = ws.path();
    std::fs::create_dir_all(root.join("src")).expect("mkdir src");
    std::fs::write(
        root.join("src/app.rs"),
        "pub fn compute_total(a: i32) -> i32 {\n    a * 2\n}\n\npub fn caller() -> i32 {\n    compute_total(21)\n}\n",
    )
    .expect("write app.rs");

    let single = run_bin(
        &["search", "-w", "--enclosing", "compute_total", "-p", "src"],
        Some(root),
        None,
    );
    assert_eq!(
        single.status.code(),
        Some(0),
        "stderr: {}",
        stderr_str(&single)
    );
    let single_out = stdout_str(&single);
    assert!(single_out.contains("1 def, 1 ref"), "{single_out}");
    assert!(single_out.contains("caller"), "{single_out}");

    // Batch JSON via stdin with leading UTF-8 BOM (Windows PowerShell scenario).
    let batch_json = format!(
        "\u{feff}{}",
        json!([
            { "type": "glob", "pattern": "**/*.rs", "withStats": true },
            { "type": "text", "pattern": "compute_total", "outputMode": "count" }
        ])
    );
    let batch = run_bin(
        &["search", "--json-stdin"],
        Some(root),
        Some(batch_json.as_bytes()),
    );
    assert_eq!(
        batch.status.code(),
        Some(0),
        "stderr: {}",
        stderr_str(&batch)
    );
    let batch_out = stdout_str(&batch);
    assert!(batch_out.contains("## Query 1 [glob]"), "{batch_out}");
    assert!(batch_out.contains("## Query 2 [text]"), "{batch_out}");
    assert!(batch_out.contains("src/app.rs"), "{batch_out}");
}

#[test]
fn apply_dry_run_commit_and_failure_rollback() {
    let ws = TempDirGuard::new("apply");
    let root = ws.path();
    let target = root.join("hello.txt");
    std::fs::write(&target, "line1\nold_val = 1\nline3\n").expect("write hello.txt");

    let patch = json!([
        {
            "path": "hello.txt",
            "hunks": [
                { "target": "old_val = 1", "replacement": "new_val = 42" }
            ]
        }
    ])
    .to_string();

    // Dry-run via stdin with diff preview leaves disk untouched.
    let dry = run_bin(
        &["apply", "--json-stdin", "--dry-run", "--show-diff"],
        Some(root),
        Some(patch.as_bytes()),
    );
    assert_eq!(dry.status.code(), Some(0), "stderr: {}", stderr_str(&dry));
    let dry_out = stdout_str(&dry);
    assert!(dry_out.contains("Dry run validated"), "{dry_out}");
    assert!(dry_out.contains("-old_val = 1"), "{dry_out}");
    assert!(dry_out.contains("+new_val = 42"), "{dry_out}");
    assert_eq!(
        std::fs::read_to_string(&target).expect("read"),
        "line1\nold_val = 1\nline3\n"
    );

    // Real commit via --json-file.
    let patch_file = root.join("patch.json");
    std::fs::write(&patch_file, &patch).expect("write patch.json");
    let commit = run_bin(
        &["apply", "--json-file", patch_file.to_str().expect("utf8")],
        Some(root),
        None,
    );
    assert_eq!(
        commit.status.code(),
        Some(0),
        "stderr: {}",
        stderr_str(&commit)
    );
    assert_eq!(
        std::fs::read_to_string(&target).expect("read"),
        "line1\nnew_val = 42\nline3\n"
    );

    // Re-applying same patch fails cleanly with exit 1 on stderr.
    let again = run_bin(
        &["apply", "--json-file", patch_file.to_str().expect("utf8")],
        Some(root),
        None,
    );
    assert_eq!(again.status.code(), Some(1));
    assert!(stderr_str(&again).contains("0 files modified"));
}

#[test]
fn verify_pass_and_fail_exit_codes() {
    let ws = TempDirGuard::new("verify");
    let root = ws.path();

    let pass = run_bin(&["verify", "echo", "cli-verify-pass"], Some(root), None);
    assert_eq!(pass.status.code(), Some(0), "stderr: {}", stderr_str(&pass));
    assert!(stdout_str(&pass).contains("Verify [PASS in "));

    let fail = run_bin(
        &["verify", "echo cli-verify-fail >&2 && exit 1"],
        Some(root),
        None,
    );
    assert_eq!(fail.status.code(), Some(1));
    let err = stderr_str(&fail);
    assert!(err.contains("Verify [FAIL"), "{err}");
    assert!(err.contains("cli-verify-fail"), "{err}");
}

#[test]
fn mcp_default_and_explicit_subcommand_remain_compatible() {
    let wire = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"it","version":"1.0"}}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
        "\n",
    );

    // Default (no subcommand) still runs MCP with all registered tools.
    let def_out = run_bin(&[], None, Some(wire.as_bytes()));
    assert_eq!(
        def_out.status.code(),
        Some(0),
        "stderr: {}",
        stderr_str(&def_out)
    );
    let def_lines: Vec<Value> = stdout_str(&def_out)
        .lines()
        .map(|l| serde_json::from_str(l).expect("valid json"))
        .collect();
    assert_eq!(def_lines.len(), 2);
    assert_eq!(
        def_lines[1]["result"]["tools"]
            .as_array()
            .expect("tools")
            .len(),
        agyrs_mcp::tools::TOOL_SPECS.len()
    );

    // Explicit `mcp --tools quick_outline,diff_impact` registers only those 2 tools.
    let mcp_out = run_bin(
        &["mcp", "--tools", "quick_outline,diff_impact"],
        None,
        Some(wire.as_bytes()),
    );
    assert_eq!(
        mcp_out.status.code(),
        Some(0),
        "stderr: {}",
        stderr_str(&mcp_out)
    );
    let mcp_lines: Vec<Value> = stdout_str(&mcp_out)
        .lines()
        .map(|l| serde_json::from_str(l).expect("valid json"))
        .collect();
    let tools = mcp_lines[1]["result"]["tools"].as_array().expect("tools");
    assert_eq!(tools.len(), 2);
    assert_eq!(tools[0]["name"], "quick_outline");
    assert_eq!(tools[1]["name"], "diff_impact");
}

#[test]
fn new_cli_flags_and_analyze_subcommands_end_to_end() {
    let ws = TempDirGuard::new("analyze-e2e");
    let root = ws.path();
    std::fs::create_dir_all(root.join("src")).expect("mkdir src");
    std::fs::write(
        root.join("src/a.ts"),
        "import { helper } from './b';\n/** Adds one. */\nexport function alpha(x: number): number {\n  // helper comment\n  const s = 'helper';\n  return helper(x);\n}\n",
    )
    .expect("write a.ts");
    std::fs::write(
        root.join("src/b.ts"),
        "import { alpha } from './a';\nexport function helper(n: number): number {\n  return n > 0 ? alpha(n - 1) : 0;\n}\n",
    )
    .expect("write b.ts");

    // Outline API signatures and read the named implementation.
    let sigs = run_bin(&["outline", "src/a.ts", "--signatures"], Some(root), None);
    assert_eq!(sigs.status.code(), Some(0), "stderr: {}", stderr_str(&sigs));
    let sigs_out = stdout_str(&sigs);
    assert!(sigs_out.contains("Adds one."), "{sigs_out}");
    assert!(sigs_out.contains("export function alpha"), "{sigs_out}");
    assert!(!sigs_out.contains("return helper(x);"), "{sigs_out}");

    let body = run_bin(&["read", "src/a.ts::alpha"], Some(root), None);
    assert_eq!(body.status.code(), Some(0), "stderr: {}", stderr_str(&body));
    assert!(stdout_str(&body).contains("return helper(x);"));

    // search --code-only --role ref
    let searched = run_bin(
        &[
            "search",
            "helper",
            "-p",
            "src",
            "--code-only",
            "--role",
            "ref",
        ],
        Some(root),
        None,
    );
    assert_eq!(
        searched.status.code(),
        Some(0),
        "stderr: {}",
        stderr_str(&searched)
    );
    let searched_out = stdout_str(&searched);
    assert!(searched_out.contains("return helper(x);"), "{searched_out}");
    assert!(!searched_out.contains("helper comment"), "{searched_out}");
    assert!(
        !searched_out.contains("const s = 'helper'"),
        "{searched_out}"
    );

    // dep-graph with cycle detection
    let dg = run_bin(&["dep-graph", "src/a.ts"], Some(root), None);
    assert_eq!(dg.status.code(), Some(0), "stderr: {}", stderr_str(&dg));
    let dg_out = stdout_str(&dg);
    assert!(dg_out.contains("src/b.ts"), "{dg_out}");
    assert!(dg_out.contains("Cycles"), "{dg_out}");

    // apply --syntax-check strict rejects broken TS without modifying disk
    let bad_patch = json!([
        {
            "path": "src/a.ts",
            "hunks": [
                { "target": "return helper(x);", "replacement": "return helper(x;" }
            ]
        }
    ])
    .to_string();
    let strict_err = run_bin(
        &["apply", "--json-stdin", "--syntax-check", "strict"],
        Some(root),
        Some(bad_patch.as_bytes()),
    );
    assert_eq!(strict_err.status.code(), Some(1));
    assert!(stderr_str(&strict_err).contains("Syntax check failed"));
    assert!(
        std::fs::read_to_string(root.join("src/a.ts"))
            .expect("read a.ts")
            .contains("return helper(x);")
    );
}

#[test]
fn cli_usage_errors_return_exit_code_2_consistently() {
    let ws = TempDirGuard::new("cli-usage-exit2");
    let root = ws.path();
    std::fs::write(root.join("a.ts"), "export const x = 1;\n").expect("write a.ts");

    // Mixing query-level flags with --json-stdin must fail explicitly (exit 2), not silently drop flags.
    let mixed = run_bin(
        &["search", "--json-stdin", "--mode", "summary"],
        Some(root),
        Some(br#"[{"type":"text","pattern":"x"}]"#),
    );
    assert_eq!(
        mixed.status.code(),
        Some(2),
        "stderr: {}",
        stderr_str(&mixed)
    );
    assert!(stderr_str(&mixed).contains("cannot be mixed"));

    // Invalid enum values across search, outline, and dep-graph must all return exit 2.
    let bad_mode = run_bin(&["search", "--mode", "bogus", "x"], Some(root), None);
    assert_eq!(bad_mode.status.code(), Some(2));

    let bad_enc = run_bin(
        &["outline", "--encoding", "latin9", "a.ts"],
        Some(root),
        None,
    );
    assert_eq!(bad_enc.status.code(), Some(2));

    let bad_dir = run_bin(&["dep-graph", "-d", "sideways", "a.ts"], Some(root), None);
    assert_eq!(bad_dir.status.code(), Some(2));
}

fn run_git_sync(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=Test User",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.autocrlf=false",
        ])
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        .output()
        .expect("spawn git");
    assert!(
        output.status.success(),
        "git {args:?} failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn verify_quotes_shell_metacharacters_in_multi_token_commands() {
    let ws = TempDirGuard::new("verify-quote");
    let root = ws.path();

    let cases: &[&[&str]] = &[
        &["verify", "test", "console.log(1)", "=", "console.log(1)"],
        &["verify", "test", "a;b&c|d", "=", "a;b&c|d"],
        &["verify", "test", "don't", "=", "don't"],
        &["verify", "test", "x", "!=", "x$AGY_UNSET_VAR_TEST"],
        &["verify", "test", "", "=", ""],
    ];
    for args in cases {
        let out = run_bin(args, Some(root), None);
        assert_eq!(
            out.status.code(),
            Some(0),
            "args={args:?}, stdout={}, stderr={}",
            stdout_str(&out),
            stderr_str(&out)
        );
        assert!(stdout_str(&out).contains("Verify [PASS in "));
    }
}

#[test]
fn search_git_preserves_subcommand_flags_and_apostrophe_queries() {
    let ws = TempDirGuard::new("search-git-flags");
    let root = ws.path();
    run_git_sync(root, &["init"]);
    std::fs::create_dir_all(root.join("src")).expect("mkdir src");
    std::fs::write(root.join("src/hello.txt"), "HELLO_WORLD\n").expect("write hello.txt");
    run_git_sync(root, &["add", "."]);
    run_git_sync(root, &["commit", "-m", "don't break quoting"]);
    std::fs::write(root.join("untracked.txt"), "pending\n").expect("write untracked.txt");

    // `-s` after `status` must pass through to `git status -s` instead of search's `-s`.
    let status_short = run_bin(&["search", "-t", "git", "status", "-s"], Some(root), None);
    assert_eq!(
        status_short.status.code(),
        Some(0),
        "stderr: {}",
        stderr_str(&status_short)
    );
    assert!(
        stdout_str(&status_short).contains("?? untracked.txt"),
        "expected short git status output, got: {}",
        stdout_str(&status_short)
    );

    // `-i` after `grep` must pass through to `git grep -i` instead of search's `-i`.
    let grep_ci = run_bin(
        &["search", "-t", "git", "grep", "-i", "hello_world"],
        Some(root),
        None,
    );
    assert_eq!(
        grep_ci.status.code(),
        Some(0),
        "stderr: {}",
        stderr_str(&grep_ci)
    );
    assert!(
        stdout_str(&grep_ci).contains("HELLO_WORLD"),
        "expected case-insensitive git grep match, got: {}",
        stdout_str(&grep_ci)
    );

    // Single quotes in git flags (`--grep=don't`) must round-trip without Unterminated quote.
    let log_grep = run_bin(
        &["search", "-t", "git", "log", "--oneline", "--grep=don't"],
        Some(root),
        None,
    );
    assert_eq!(
        log_grep.status.code(),
        Some(0),
        "stderr: {}",
        stderr_str(&log_grep)
    );
    assert!(
        stdout_str(&log_grep).contains("don't break quoting"),
        "expected commit message match, got: {}",
        stdout_str(&log_grep)
    );

    // Search options before the git subcommand and explicit `--` must still work.
    let with_cwd = run_bin(
        &[
            "search",
            "-t",
            "git",
            "--cwd",
            root.to_str().expect("utf8 root"),
            "status",
            "-s",
        ],
        None,
        None,
    );
    assert_eq!(
        with_cwd.status.code(),
        Some(0),
        "stderr: {}",
        stderr_str(&with_cwd)
    );
    assert!(stdout_str(&with_cwd).contains("?? untracked.txt"));

    let with_sep = run_bin(
        &["search", "-t", "git", "--", "status", "-s"],
        Some(root),
        None,
    );
    assert_eq!(
        with_sep.status.code(),
        Some(0),
        "stderr: {}",
        stderr_str(&with_sep)
    );
    assert!(stdout_str(&with_sep).contains("?? untracked.txt"));
}

#[test]
fn search_max_depth_cli_valid_and_invalid_bounds() {
    let ws = TempDirGuard::new("search-max-depth");
    let root = ws.path();
    std::fs::create_dir_all(root.join("a/b")).expect("mkdir a/b");
    std::fs::write(root.join("top.txt"), "needle_depth\n").expect("write top.txt");
    std::fs::write(root.join("a/level2.txt"), "needle_depth\n").expect("write level2.txt");
    std::fs::write(root.join("a/b/level3.txt"), "needle_depth\n").expect("write level3.txt");

    let d1 = run_bin(
        &["search", "--max-depth", "1", "needle_depth"],
        Some(root),
        None,
    );
    assert_eq!(d1.status.code(), Some(0), "stderr: {}", stderr_str(&d1));
    let d1_out = stdout_str(&d1);
    assert!(d1_out.contains("top.txt"), "{d1_out}");
    assert!(!d1_out.contains("level2.txt"), "{d1_out}");
    assert!(!d1_out.contains("level3.txt"), "{d1_out}");

    let d2 = run_bin(
        &["search", "--max-depth=2", "needle_depth"],
        Some(root),
        None,
    );
    assert_eq!(d2.status.code(), Some(0), "stderr: {}", stderr_str(&d2));
    let d2_out = stdout_str(&d2);
    assert!(d2_out.contains("top.txt"), "{d2_out}");
    assert!(d2_out.contains("level2.txt"), "{d2_out}");
    assert!(!d2_out.contains("level3.txt"), "{d2_out}");

    for bad in ["0", "33", "not-a-number"] {
        let out = run_bin(
            &["search", "--max-depth", bad, "needle_depth"],
            Some(root),
            None,
        );
        assert_eq!(
            out.status.code(),
            Some(2),
            "expected exit 2 for --max-depth {bad}, stderr: {}",
            stderr_str(&out)
        );
    }

    let mixed = run_bin(
        &["search", "--json-stdin", "--max-depth", "2"],
        Some(root),
        Some(br#"[{"type":"text","pattern":"needle_depth"}]"#),
    );
    assert_eq!(
        mixed.status.code(),
        Some(2),
        "stderr: {}",
        stderr_str(&mixed)
    );
    assert!(stderr_str(&mixed).contains("cannot be mixed"));
}

#[test]
fn cli_regressions_diff_impact_ext_diff_single_json_cwd_and_flag_checks() {
    let ws = TempDirGuard::new("cli-regressions");
    let root = ws.path();
    run_git_sync(root, &["init"]);
    std::fs::create_dir_all(root.join("src")).expect("mkdir src");
    std::fs::write(
        root.join("src/api.ts"),
        "export function fetchItem(id: string): string {\n  return id;\n}\n",
    )
    .expect("write api.ts");
    std::fs::write(
        root.join("src/caller.ts"),
        "import { fetchItem } from './api';\nexport const res = fetchItem('1');\n",
    )
    .expect("write caller.ts");
    run_git_sync(root, &["add", "."]);
    run_git_sync(root, &["commit", "-m", "init"]);

    // Modify signature + add untracked code file, then run `diff-impact --base HEAD`.
    std::fs::write(
        root.join("src/api.ts"),
        "export function fetchItem(id: string, strict: boolean): string {\n  return strict ? id : '';\n}\n",
    )
    .expect("modify api.ts");
    std::fs::write(
        root.join("src/extra.ts"),
        "export function brandNewFn(): number { return 1; }\n",
    )
    .expect("write extra.ts");

    let di = run_bin(&["diff-impact", "--base", "HEAD"], Some(root), None);
    assert_eq!(di.status.code(), Some(0), "stderr: {}", stderr_str(&di));
    let di_out = stdout_str(&di);
    assert!(di_out.contains("SIG CHANGED"), "{di_out}");
    assert!(di_out.contains("src/caller.ts"), "{di_out}");
    assert!(di_out.contains("brandNewFn"), "{di_out}");

    // Real git config diff.external must NOT execute under `search -t git diff` (--no-ext-diff).
    let marker = root.join("pwned-ext-diff.txt");
    run_git_sync(
        root,
        &[
            "config",
            "diff.external",
            &format!(
                "sh -c 'echo PWNED > \"{}\"'",
                marker.to_string_lossy().replace('\\', "/")
            ),
        ],
    );
    let git_diff = run_bin(
        &["search", "-t", "GIT", "diff", "--", "src/api.ts"],
        Some(root),
        None,
    );
    assert_eq!(
        git_diff.status.code(),
        Some(0),
        "stderr: {}",
        stderr_str(&git_diff)
    );
    assert!(
        stdout_str(&git_diff).contains("strict: boolean"),
        "{}",
        stdout_str(&git_diff)
    );
    assert!(!marker.exists(), "diff.external must never execute");

    // Single-query JSON stdin with `cwd` inside the object must honor `cwd`.
    let single_json = json!({
        "type": "text",
        "pattern": "brandNewFn",
        "cwd": root.to_string_lossy()
    })
    .to_string();
    let single = run_bin(
        &["search", "--json-stdin"],
        Some(&std::env::temp_dir()),
        Some(single_json.as_bytes()),
    );
    assert_eq!(
        single.status.code(),
        Some(0),
        "stderr: {}",
        stderr_str(&single)
    );
    assert!(
        stdout_str(&single).contains("src/extra.ts"),
        "{}",
        stdout_str(&single)
    );

    // Unknown root / mcp flags fail fast with exit 2 instead of hanging in stdio MCP server.
    for args in [&["--definitely-unknown-flag"][..], &["mcp", "--bogus"][..]] {
        let out = run_bin(args, Some(root), None);
        assert_eq!(
            out.status.code(),
            Some(2),
            "args={args:?}, stderr={}",
            stderr_str(&out)
        );
    }

    // apply --max-verify-chars below MIN_VERIFY_MAX_CHARS (200) must exit 2.
    let bad_mvc = run_bin(
        &["apply", "--max-verify-chars", "50"],
        Some(root),
        Some(b"[]"),
    );
    assert_eq!(
        bad_mvc.status.code(),
        Some(2),
        "stderr: {}",
        stderr_str(&bad_mvc)
    );
}

#[test]
fn apply_cwd_boundary_blocks_by_default_and_allows_env_opt_out() {
    let parent = TempDirGuard::new("apply-cwd-env");
    let ws = parent.path().join("ws");
    let outside = parent.path().join("outside");
    std::fs::create_dir_all(&ws).expect("mkdir ws");
    std::fs::create_dir_all(&outside).expect("mkdir outside");
    let target = outside.join("ext.txt");
    std::fs::write(&target, "val = 1\n").expect("seed ext.txt");

    let payload = json!({
        "edits": [{
            "path": "../outside/ext.txt",
            "hunks": [{ "target": "val = 1", "replacement": "val = 2" }]
        }]
    })
    .to_string();

    // 1. Default (env unset): rejected with exit 1 and 0 disk changes.
    let blocked = run_bin_with_env(
        &["apply", "--json-stdin"],
        Some(&ws),
        Some(payload.as_bytes()),
        &[],
        &["AGYRS_ALLOW_OUTSIDE_CWD"],
    );
    assert_eq!(
        blocked.status.code(),
        Some(1),
        "stderr: {}",
        stderr_str(&blocked)
    );
    assert!(
        stderr_str(&blocked).contains("outside workspace cwd")
            && stderr_str(&blocked).contains("AGYRS_ALLOW_OUTSIDE_CWD=1"),
        "stderr: {}",
        stderr_str(&blocked)
    );
    assert_eq!(
        std::fs::read_to_string(&target).expect("unchanged"),
        "val = 1\n"
    );

    // 2. With AGYRS_ALLOW_OUTSIDE_CWD=1: succeeds with exit 0.
    let allowed = run_bin_with_env(
        &["apply", "--json-stdin"],
        Some(&ws),
        Some(payload.as_bytes()),
        &[("AGYRS_ALLOW_OUTSIDE_CWD", "1")],
        &[],
    );
    assert_eq!(
        allowed.status.code(),
        Some(0),
        "stdout={}, stderr={}",
        stdout_str(&allowed),
        stderr_str(&allowed)
    );
    assert_eq!(
        std::fs::read_to_string(&target).expect("updated"),
        "val = 2\n"
    );
}

#[test]
fn cli_writable_dirs_allow_cross_repo_edits_and_keep_other_boundaries() {
    let parent = TempDirGuard::new("writable-dirs");
    let ws = parent.path().join("workspace");
    for name in ["workspace", "lib", "ui", "deny", "lib/private"] {
        std::fs::create_dir_all(parent.path().join(name)).expect("mkdir fixture");
    }
    let apply = |args: Value| {
        run_bin_with_env(
            &[
                "apply",
                "--json-stdin",
                "--writable-dir",
                "../lib",
                "--writable-dir=../ui",
                "--read-only-dir",
                "../lib/private",
            ],
            Some(&ws),
            Some(args.to_string().as_bytes()),
            &[],
            &["AGYRS_ALLOW_OUTSIDE_CWD"],
        )
    };
    let create = apply(json!({"edits": [
        {"path": "local.txt", "create": "local"},
        {"path": "../lib/a.txt", "create": "external"},
        {"path": "../ui/b.txt", "create": "external"}
    ]}));
    assert!(create.status.success(), "{}", stderr_str(&create));
    for (path, message) in [
        ("../deny/file.txt", "outside workspace cwd"),
        ("../lib/private/file.txt", "read-only directory"),
        ("../ui/.git/config", "Git internal"),
    ] {
        let blocked = apply(json!({"edits":[{"path":"../lib/a.txt","renameTo":path}]}));
        assert!(
            stderr_str(&blocked).contains(message),
            "{}",
            stderr_str(&blocked)
        );
        assert!(!ws.join(path).exists());
        assert_eq!(
            std::fs::read_to_string(ws.join("../lib/a.txt")).expect("source intact"),
            "external"
        );
    }
    let verify = apply(json!({"edits":[{"path":"new.txt","create":"new"}],
        "verify":{"command":"echo checked","cwd":"../lib"}}));
    assert!(
        stderr_str(&verify).contains("verify.cwd"),
        "{}",
        stderr_str(&verify)
    );
    assert!(!ws.join("new.txt").exists());
    #[cfg(windows)]
    let alias = std::os::windows::fs::symlink_dir(ws.join("../deny"), ws.join("../lib/link"));
    #[cfg(unix)]
    let alias = std::os::unix::fs::symlink(ws.join("../deny"), ws.join("../lib/link"));
    if alias.is_ok() {
        let escaped =
            apply(json!({"edits":[{"path":"../lib/link/escape.txt","create":"escaped"}]}));
        assert!(
            stderr_str(&escaped).contains("via symlink"),
            "{}",
            stderr_str(&escaped)
        );
        assert!(!ws.join("../deny/escape.txt").exists());
    }
}

#[test]
fn cli_mcp_flag_misuse_emits_actionable_hints() {
    let ws = TempDirGuard::new("cli-mcp-hints");
    let cases: &[(&[&str], &str)] = &[
        (&["search", "--outputMode", "summary", "foo"], "'--mode'"),
        (&["search", "--maxResults", "10", "foo"], "'--max-results'"),
        (&["outline", "--exportedOnly", "a.rs"], "'--exported'"),
        (&["apply", "--dryRun"], "'--dry-run'"),
        (&["apply", "--verifyCwd", "sub"], "'--verify-cwd <DIR>'"),
        (&["apply", "--maxChars", "1000"], "'--max-verify-chars <N>'"),
        (&["snapshot", "--maxChars", "1000"], "'--max-bytes <N>'"),
        (&["diff-impact", "--withCallers"], "'--with-callers'"),
        (&["dep-graph", "--detectCycles", "a.rs"], "'--no-cycles'"),
        (
            &["search", "--toolSummary", "hi", "foo"],
            "MCP-only metadata",
        ),
    ];
    for (args, expected_hint) in cases {
        let out = run_bin(args, Some(ws.path()), None);
        assert_eq!(
            out.status.code(),
            Some(2),
            "args={args:?}, stderr={}",
            stderr_str(&out)
        );
        let err = stderr_str(&out);
        assert!(
            err.contains("Hint:") && err.contains(expected_hint),
            "args={args:?}, expected {expected_hint} in stderr: {err}"
        );
    }
}

#[test]
fn apply_verify_cwd_flag_and_validation() {
    let parent = TempDirGuard::new("apply-verify-cwd");
    let ws = parent.path().join("ws");
    let sub = ws.join("sub");
    let outside = parent.path().join("outside");
    std::fs::create_dir_all(&sub).expect("mkdir sub");
    std::fs::create_dir_all(&outside).expect("mkdir outside");
    std::fs::write(sub.join("marker.txt"), "ok\n").expect("seed marker");
    let target = ws.join("hello.txt");
    std::fs::write(&target, "val = 1\n").expect("seed hello.txt");

    let patch = json!([
        {
            "path": "hello.txt",
            "hunks": [{ "target": "val = 1", "replacement": "val = 2" }]
        }
    ])
    .to_string();

    // 1. `--verify-cwd` without `--verify` fails fast with exit 2.
    let no_verify = run_bin(
        &["apply", "--json-stdin", "--verify-cwd", "sub"],
        Some(&ws),
        Some(patch.as_bytes()),
    );
    assert_eq!(
        no_verify.status.code(),
        Some(2),
        "stderr: {}",
        stderr_str(&no_verify)
    );
    assert!(
        stderr_str(&no_verify).contains("--verify-cwd")
            && stderr_str(&no_verify).contains("--verify"),
        "stderr: {}",
        stderr_str(&no_verify)
    );

    // 2. Blank `--verify-cwd` fails fast with exit 2.
    let blank_cwd = run_bin(
        &[
            "apply",
            "--json-stdin",
            "--verify",
            "echo ok",
            "--verify-cwd",
            "   ",
        ],
        Some(&ws),
        Some(patch.as_bytes()),
    );
    assert_eq!(
        blank_cwd.status.code(),
        Some(2),
        "stderr: {}",
        stderr_str(&blank_cwd)
    );
    assert!(stderr_str(&blank_cwd).contains("--verify-cwd"));

    // 3. Escaping `--verify-cwd` is blocked by workspace boundary (exit 1, zero disk writes).
    let escaped = run_bin_with_env(
        &[
            "apply",
            "--json-stdin",
            "--verify",
            "echo ok",
            "--verify-cwd",
            "../outside",
        ],
        Some(&ws),
        Some(patch.as_bytes()),
        &[],
        &["AGYRS_ALLOW_OUTSIDE_CWD"],
    );
    assert_eq!(
        escaped.status.code(),
        Some(1),
        "stderr: {}",
        stderr_str(&escaped)
    );
    assert!(
        stderr_str(&escaped).contains("verify.cwd")
            && stderr_str(&escaped).contains("escape workspace cwd"),
        "stderr: {}",
        stderr_str(&escaped)
    );
    assert_eq!(
        std::fs::read_to_string(&target).expect("unchanged"),
        "val = 1\n"
    );

    // 4. Valid `--verify` + `--verify-cwd sub` executes inside `sub` and commits edits.
    let ok = run_bin(
        &[
            "apply",
            "--json-stdin",
            "--verify",
            "test -f marker.txt",
            "--verify-cwd",
            "sub",
        ],
        Some(&ws),
        Some(patch.as_bytes()),
    );
    assert_eq!(
        ok.status.code(),
        Some(0),
        "stdout={}, stderr={}",
        stdout_str(&ok),
        stderr_str(&ok)
    );
    assert!(
        stdout_str(&ok).contains("Verify [PASS in "),
        "{}",
        stdout_str(&ok)
    );
    assert_eq!(
        std::fs::read_to_string(&target).expect("updated"),
        "val = 2\n"
    );
}

#[test]
fn non_tty_missing_positionals_return_usage_error_instead_of_reading_stdin() {
    let ws = TempDirGuard::new("non-tty-usage");
    let cases: &[(&[&str], &str)] = &[
        (&["search"], "missing search <PATTERN>"),
        (&["outline"], "provide at least one file path"),
        (
            &["dep-graph"],
            "provide at least one file or directory path",
        ),
    ];

    for (args, expected) in cases {
        for stdin_payload in [None, Some(&b""[..]), Some(&b"{\"ignored\":true}"[..])] {
            let out = run_bin(args, Some(ws.path()), stdin_payload);
            assert_eq!(
                out.status.code(),
                Some(2),
                "args={args:?}, stdin={stdin_payload:?}, stderr={}",
                stderr_str(&out)
            );
            let err = stderr_str(&out);
            assert!(
                err.contains(expected)
                    && !err.contains("empty JSON input")
                    && !err.contains("invalid JSON input"),
                "args={args:?}, stdin={stdin_payload:?}, expected usage error '{expected}', got: {err}"
            );
        }
    }
}

#[test]
fn outline_rejects_removed_source_selectors() {
    for flag in ["--start-line", "--end-line", "--include-body", "--body"] {
        let out = run_bin(&["outline", "lib.rs", flag], None, None);
        assert_eq!(out.status.code(), Some(2), "{}", stderr_str(&out));
        assert!(stderr_str(&out).contains(flag));
    }
}

#[test]
fn schema_subcommand_end_to_end() {
    let all = run_bin(&["schema"], None, None);
    assert_eq!(all.status.code(), Some(0), "stderr: {}", stderr_str(&all));
    let all_stdout = stdout_str(&all);
    let trimmed_all = all_stdout.trim_end_matches(['\r', '\n']);
    assert!(
        !trimmed_all.contains('\n'),
        "default `agyrs schema` must emit single-line compact JSON: {all_stdout}"
    );
    let parsed_all: Value = serde_json::from_str(trimmed_all).expect("valid schema json");
    let tools = parsed_all["tools"].as_array().expect("tools array");
    assert_eq!(tools.len(), 7);
    assert_eq!(tools[0]["name"], "batch_search");
    assert_eq!(tools[0]["cli_subcommand"], "search");

    let by_mcp = run_bin(&["schema", "batch_search"], None, None);
    assert_eq!(
        by_mcp.status.code(),
        Some(0),
        "stderr: {}",
        stderr_str(&by_mcp)
    );
    let parsed_mcp: Value = serde_json::from_str(stdout_str(&by_mcp).trim()).expect("mcp json");
    assert_eq!(parsed_mcp, tools[0]);

    let by_cli_pretty = run_bin(&["schema", "search", "--pretty"], None, None);
    assert_eq!(
        by_cli_pretty.status.code(),
        Some(0),
        "stderr: {}",
        stderr_str(&by_cli_pretty)
    );
    let pretty_stdout = stdout_str(&by_cli_pretty);
    assert!(
        pretty_stdout.lines().count() > 5,
        "--pretty must emit multi-line indented JSON: {pretty_stdout}"
    );
    let parsed_cli: Value = serde_json::from_str(&pretty_stdout).expect("pretty json");
    assert_eq!(parsed_cli, tools[0]);

    let help = run_bin(&["schema", "--help"], None, None);
    assert_eq!(help.status.code(), Some(0));
    let help_out = stdout_str(&help);
    assert!(help_out.contains("Usage: agyrs schema"), "{help_out}");
    assert!(help_out.contains("--pretty"), "{help_out}");

    let unk = run_bin(&["schema", "unknown_tool_xyz"], None, None);
    assert_eq!(unk.status.code(), Some(2));
    let unk_err = stderr_str(&unk);
    for token in [
        "batch_search",
        "search",
        "apply_edits",
        "apply",
        "quick_outline",
        "outline",
        "diff_impact",
        "diff-impact",
        "dep_graph",
        "dep-graph",
    ] {
        assert!(
            unk_err.contains(token),
            "unknown tool error missing valid name '{token}': {unk_err}"
        );
    }

    let extra = run_bin(&["schema", "search", "outline"], None, None);
    assert_eq!(extra.status.code(), Some(2));
    assert!(
        stderr_str(&extra).contains("unexpected extra argument"),
        "{}",
        stderr_str(&extra)
    );

    let bad_flag = run_bin(&["schema", "--unknown"], None, None);
    assert_eq!(bad_flag.status.code(), Some(2));
}

#[test]
fn mcp_resources_protocol_end_to_end() {
    let ws = TempDirGuard::new("mcp-resources");
    std::fs::write(ws.path().join("README.md"), "# MCP Resources E2E\n").expect("write readme");

    let wire = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"it","version":"1.0"}}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":2,"method":"resources/list"}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":3,"method":"resources/templates/list"}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":4,"method":"resources/read","params":{"uri":"skill://agyrs-recon/SKILL.md"}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":5,"method":"resources/read","params":{"uri":"agyrs://snapshot"}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":6,"method":"resources/read","params":{"uri":"skill://../AGENTS.md"}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":7,"method":"resources/read","params":{}}"#,
        "\n",
    );

    let out = run_bin(&["mcp"], Some(ws.path()), Some(wire.as_bytes()));
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr_str(&out));
    let replies: Vec<Value> = stdout_str(&out)
        .lines()
        .map(|l| serde_json::from_str(l).expect("valid json line"))
        .collect();
    assert_eq!(replies.len(), 7, "replies: {replies:?}");

    let by_id = |id: i64| -> &Value {
        replies
            .iter()
            .find(|r| r["id"] == json!(id))
            .unwrap_or_else(|| panic!("missing reply id {id}"))
    };

    assert!(
        by_id(1)["result"]["capabilities"]
            .get("resources")
            .is_none()
    );
    assert_eq!(by_id(2)["result"]["resources"], json!([]));
    assert_eq!(by_id(3)["result"]["resourceTemplates"], json!([]));
    assert_eq!(by_id(4)["error"]["code"], -32002);
    assert_eq!(by_id(5)["error"]["code"], -32002);
    assert_eq!(by_id(6)["error"]["code"], -32002);
    assert_eq!(by_id(7)["error"]["code"], -32602);
}

#[test]
fn phase_c_ipc_bridge_live_host_forwarding_write_through_and_cleanup() {
    use std::time::{Duration, Instant};

    let ws = TempDirGuard::new("ipc-bridge-ws");
    let ipc_dir = TempDirGuard::new("ipc-bridge-rt");
    std::fs::create_dir_all(ws.path().join("src")).expect("mkdir src");
    std::fs::write(
        ws.path().join("src/lib.rs"),
        "pub fn alpha_marker() -> i32 { 1 }\n",
    )
    .expect("write lib.rs");

    // 1. Default `agyrs mcp` (without --ipc) must NOT create any discovery files.
    let quiet_out = Command::new(BIN)
        .args(["mcp"])
        .current_dir(ws.path())
        .env("AGYRS_IPC_DIR", ipc_dir.path())
        .env_remove("AGYRS_SESSION_IPC")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn quiet mcp");
    let quiet_res = quiet_out.wait_with_output().expect("wait quiet mcp");
    assert!(quiet_res.status.success());
    let files_after_quiet: Vec<_> = std::fs::read_dir(ipc_dir.path())
        .expect("read ipc dir")
        .flatten()
        .collect();
    assert!(
        files_after_quiet.is_empty(),
        "default MCP without --ipc must stay opt-in off"
    );

    // 2. Start live `agyrs mcp --ipc` and wait for session-<pid>.json to appear.
    let grant = TempDirGuard::new("ipc-writable-root");
    let alias_dir = TempDirGuard::new("ipc-grant-alias");
    let alias = alias_dir.path().join("sibling");
    #[cfg(windows)]
    let link_dir = std::os::windows::fs::symlink_dir;
    #[cfg(unix)]
    let link_dir = std::os::unix::fs::symlink;
    let grant_name = if link_dir(grant.path(), &alias).is_ok() {
        alias.as_path()
    } else {
        grant.path()
    };
    let mut host = Command::new(BIN)
        .args(["mcp", "--ipc", "--writable-dir"])
        .arg(grant_name)
        .current_dir(ws.path())
        .env("AGYRS_IPC_DIR", ipc_dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn ipc mcp host");

    let expected_discovery = ipc_dir.path().join(format!("session-{}.json", host.id()));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !expected_discovery.is_file() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        expected_discovery.is_file(),
        "expected discovery file {}",
        expected_discovery.display()
    );

    // Warm the host cache and verify CLI search + outline + apply write-through via IPC.
    let search1 = Command::new(BIN)
        .args(["search", "alpha_marker"])
        .current_dir(ws.path())
        .env("AGYRS_IPC_DIR", ipc_dir.path())
        .output()
        .expect("run cli search 1");
    assert_eq!(search1.status.code(), Some(0), "{}", stderr_str(&search1));
    assert!(stdout_str(&search1).contains("alpha_marker"));

    let outline = Command::new(BIN)
        .args(["outline", "src/lib.rs"])
        .current_dir(ws.path())
        .env("AGYRS_IPC_DIR", ipc_dir.path())
        .output()
        .expect("run cli outline");
    assert_eq!(outline.status.code(), Some(0), "{}", stderr_str(&outline));
    assert!(stdout_str(&outline).contains("alpha_marker"));

    // Apply edit through IPC; host WorkspaceEngine must invalidate immediately.
    let patch = r#"{"edits":[{"path":"src/lib.rs","hunks":[{"target":"alpha_marker","replacement":"beta_marker"}]}]}"#;
    let mut apply_child = Command::new(BIN)
        .args(["apply", "--json-stdin"])
        .current_dir(ws.path())
        .env("AGYRS_IPC_DIR", ipc_dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn cli apply");
    apply_child
        .stdin
        .take()
        .expect("stdin")
        .write_all(patch.as_bytes())
        .expect("write patch");
    let apply_out = apply_child.wait_with_output().expect("wait apply");
    assert_eq!(
        apply_out.status.code(),
        Some(0),
        "stderr: {}",
        stderr_str(&apply_out)
    );

    let search2 = Command::new(BIN)
        .args(["search", "beta_marker"])
        .current_dir(ws.path())
        .env("AGYRS_IPC_DIR", ipc_dir.path())
        .output()
        .expect("run cli search 2");
    assert_eq!(search2.status.code(), Some(0), "{}", stderr_str(&search2));
    assert!(
        stdout_str(&search2).contains("beta_marker"),
        "expected write-through search hit, got: {}",
        stdout_str(&search2)
    );

    let ipc = ipc_dir.path().to_str().expect("UTF-8 fixture");
    let scoped = |args: &[&str], input: Option<&[u8]>| {
        run_bin_with_env(
            args,
            Some(ws.path()),
            input,
            &[("AGYRS_IPC_DIR", ipc)],
            &["AGYRS_ALLOW_OUTSIDE_CWD"],
        )
    };
    let mark = scoped(&["checkpoint", "mark", "before-external"], None);
    assert!(mark.status.success(), "{}", stderr_str(&mark));
    let external_file = grant_name.join("child/file.txt");
    let edit = json!({"edits":[{"path":external_file,"create":"granted"}]}).to_string();
    let changed = scoped(&["apply", "--json-stdin"], Some(edit.as_bytes()));
    assert!(changed.status.success(), "{}", stderr_str(&changed));
    assert_eq!(
        std::fs::read_to_string(&external_file).expect("external content"),
        "granted"
    );
    let dir_selector = grant_name.join("child");
    let selectors = [
        dir_selector.to_str().expect("UTF-8 directory"),
        external_file.to_str().expect("UTF-8 file"),
    ];
    if grant_name == alias {
        #[cfg(windows)]
        std::fs::remove_dir(&alias).expect("remove directory symlink");
        #[cfg(unix)]
        std::fs::remove_file(&alias).expect("remove directory symlink");
        link_dir(alias_dir.path(), &alias).expect("retarget grant alias");
        let denied = scoped(
            &[
                "checkpoint",
                "rollback",
                "before-external",
                "--path",
                selectors[1],
            ],
            None,
        );
        assert!(
            !denied.status.success(),
            "changed alias must not select a tracked file"
        );
        assert!(grant.path().join("child/file.txt").exists());
        #[cfg(windows)]
        std::fs::remove_dir(&alias).expect("remove redirected symlink");
        #[cfg(unix)]
        std::fs::remove_file(&alias).expect("remove redirected symlink");
        link_dir(grant.path(), &alias).expect("restore original alias");
    }
    let rolled = scoped(
        &[
            "checkpoint",
            "rollback",
            "before-external",
            "--path",
            selectors[0],
            "--path",
            selectors[1],
        ],
        None,
    );
    assert!(rolled.status.success(), "{}", stderr_str(&rolled));
    assert!(
        !grant.path().join("child").exists(),
        "rollback removes transaction-created directory"
    );

    let local_grant = TempDirGuard::new("ipc-cli-local-grant");
    let local_file = local_grant.path().join("local.txt");
    let local_edit = json!({"edits":[{"path":local_file,"create":"local grant"}]}).to_string();
    let local = scoped(
        &[
            "apply",
            "--json-stdin",
            "--writable-dir",
            local_grant.path().to_str().expect("UTF-8 fixture"),
        ],
        Some(local_edit.as_bytes()),
    );
    assert!(local.status.success(), "{}", stderr_str(&local));
    let deletion = json!({"edits":[{"path":local_file,"delete":true}]}).to_string();
    let denied = scoped(&["apply", "--json-stdin"], Some(deletion.as_bytes()));
    assert!(
        stderr_str(&denied).contains("outside workspace cwd"),
        "{}",
        stderr_str(&denied)
    );
    assert!(
        local_file.exists(),
        "a CLI grant must never change the resident host policy"
    );

    // 3. Wrong explicit token and `--no-ipc` must both silently fall back and still succeed.
    let disc_raw = std::fs::read_to_string(&expected_discovery).expect("read discovery json");
    let disc_json: Value = serde_json::from_str(&disc_raw).expect("parse discovery json");
    let endpoint = disc_json["endpoint"].as_str().expect("endpoint");

    let bad_tok_out = Command::new(BIN)
        .args(["search", "beta_marker"])
        .current_dir(ws.path())
        .env("AGYRS_IPC_DIR", ipc_dir.path())
        .env("AGYRS_IPC_ENDPOINT", endpoint)
        .env("AGYRS_IPC_TOKEN", "wrong-token-0000000000000000000000")
        .output()
        .expect("run search with wrong token");
    assert_eq!(
        bad_tok_out.status.code(),
        Some(0),
        "bad token must silently fall back: {}",
        stderr_str(&bad_tok_out)
    );
    assert!(stdout_str(&bad_tok_out).contains("beta_marker"));

    let no_ipc_out = Command::new(BIN)
        .args(["search", "--no-ipc", "beta_marker"])
        .current_dir(ws.path())
        .env("AGYRS_IPC_DIR", ipc_dir.path())
        .output()
        .expect("run search --no-ipc");
    assert_eq!(no_ipc_out.status.code(), Some(0));
    assert!(stdout_str(&no_ipc_out).contains("beta_marker"));

    // 4. Close host MCP stdin and verify graceful exit removes session-<pid>.json.
    drop(host.stdin.take());
    let host_out = host.wait_with_output().expect("wait host shutdown");
    assert!(
        host_out.status.success(),
        "host stderr: {}",
        stderr_str(&host_out)
    );
    assert!(
        !expected_discovery.exists(),
        "discovery file must be cleaned up on host exit"
    );
}

#[test]
fn cli_json_max_chars_raises_default_max_bytes_across_read_tools() {
    let ws = TempDirGuard::new("json-max-chars");
    let root = ws.path();
    run_git_sync(root, &["init"]);
    std::fs::create_dir_all(root.join("src")).expect("mkdir src");
    std::fs::write(
        root.join("src/impact.rs"),
        "pub fn seed_fn() -> i32 { 0 }\n",
    )
    .expect("write seed impact.rs");
    run_git_sync(root, &["add", "."]);
    run_git_sync(root, &["commit", "-m", "init"]);

    // 1. Seed large Rust file for `outline` and `search`.
    let mut big_symbols = String::new();
    for i in 0..750 {
        big_symbols.push_str(&format!(
            "pub fn generated_budget_symbol_{i:03}(longer_argument_name: i32) -> i32 {{ longer_argument_name + {i} }}\n"
        ));
    }
    std::fs::write(root.join("src/big_symbols.rs"), big_symbols).expect("write big_symbols.rs");

    // Generate one complete symbol section between the 16 KiB default and the 20,000-byte override.
    let mut big_impact = String::from("pub fn seed_fn() -> i32 { 0 }\n");
    for i in 0..400 {
        big_impact.push_str(&format!(
            "pub fn added_diff_impact_budget_fn_{i:03}(input_val: i32) -> i32 {{ input_val + {i} }}\n"
        ));
    }
    std::fs::write(root.join("src/impact.rs"), big_impact).expect("write big impact.rs");

    // 3. Seed 750 TypeScript modules imported by `src/entry.ts` for `dep-graph`.
    let mut entry_ts = String::new();
    for i in 0..750 {
        let mod_name = format!("dep_graph_budget_module_{i:03}");
        std::fs::write(
            root.join(format!("src/{mod_name}.ts")),
            format!("export const v = {i};\n"),
        )
        .expect("write ts module");
        entry_ts.push_str(&format!(
            "import {{ v as v_{i:03} }} from './{mod_name}';\n"
        ));
    }
    entry_ts.push_str("export const total = v_000;\n");
    std::fs::write(root.join("src/entry.ts"), entry_ts).expect("write entry.ts");

    let cases: [(&str, String); 4] = [
        (
            "search",
            json!({
                "queries": [{
                    "type": "text",
                    "pattern": "generated_budget_symbol_",
                    "path": "src/big_symbols.rs",
                    "maxResults": 200
                }],
                "maxChars": 20000
            })
            .to_string(),
        ),
        (
            "outline",
            json!({
                "paths": ["src/big_symbols.rs"],
                "maxChars": 20000
            })
            .to_string(),
        ),
        (
            "diff-impact",
            json!({
                "base": "HEAD",
                "paths": ["src/impact.rs"],
                "withCallers": false,
                "maxChars": 20000
            })
            .to_string(),
        ),
        (
            "dep-graph",
            json!({
                "paths": ["src/entry.ts"],
                "direction": "deps",
                "detectCycles": false,
                "maxChars": 20000
            })
            .to_string(),
        ),
    ];

    for (subcmd, payload) in &cases {
        let raised = run_bin_with_env(
            &[subcmd, "--json-stdin", "--no-ipc"],
            Some(root),
            Some(payload.as_bytes()),
            &[],
            &["AGYRS_MAX_INLINE_BYTES"],
        );
        assert_eq!(
            raised.status.code(),
            Some(0),
            "{subcmd} raised stderr: {}",
            stderr_str(&raised)
        );
        let raised_out = stdout_str(&raised);
        let raised_len = raised_out.trim_end_matches(['\r', '\n']).len();
        assert!(
            raised_len > 16_384,
            "{subcmd} JSON maxChars=20000 should exceed default 16384B cap (got {raised_len}B)"
        );
        assert!(
            raised_len <= 20_000,
            "{subcmd} JSON maxChars=20000 must stay within 20000B budget (got {raised_len}B)"
        );

        let capped = run_bin_with_env(
            &[subcmd, "--json-stdin", "--no-ipc", "--max-bytes", "9800"],
            Some(root),
            Some(payload.as_bytes()),
            &[],
            &["AGYRS_MAX_INLINE_BYTES"],
        );
        assert_eq!(
            capped.status.code(),
            Some(0),
            "{subcmd} capped stderr: {}",
            stderr_str(&capped)
        );
        let capped_out = stdout_str(&capped);
        let capped_len = capped_out.trim_end_matches(['\r', '\n']).len();
        assert!(
            capped_len <= 9_800,
            "{subcmd} explicit --max-bytes 9800 must cap output (got {capped_len}B)"
        );
    }
}
