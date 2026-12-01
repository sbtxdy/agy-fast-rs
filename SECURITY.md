# Security Policy

## Security Model & Trust Boundary

`agyrs` bundles two distinct native Rust engines with different local privilege boundaries. Understand both before connecting them to an MCP client:

### 1. Code Engine (`agyrs` — Cross-Platform)

- **Default workspace write confinement**: `apply_edits` blocks writes, renames, deletions, and `verify.cwd` escapes outside workspace `cwd` (including `../`, out-of-bounds absolute paths, and symlink escapes) at stage 0 with `[effects: none]`. Cross-workspace writes require explicit opt-in via `AGYRS_ALLOW_OUTSIDE_CWD=1`.
- **Read-only Git guard**: `batch_search` (`type: "git"`) and `diff_impact` reject mutating Git subcommands and hostile flags (`--ext-diff`, `-c`, etc.).
- **Zero `unsafe` code**: All 8 code-engine crates enforce `unsafe_code = "forbid"` with zero `#[allow(...)]` suppressions in production code.
- **In-memory caches only**: Workspace indexes and AST caches stay in process memory and never write hidden cache files into user repositories.

### 2. Windows Shell & Diagnostics Engine (`agyrs-shell` — Windows Only)

- **No filesystem sandbox**: Commands run with the full privileges of the Windows user account that started `agyrs-shell.exe`.
- **Client-side confirmation**: Whether an MCP tool call requires explicit user approval is controlled by your host MCP client (Antigravity, Claude Code, Codex CLI, etc.). One-shot CLI runs (`agyrs-shell exec --stdin-json`) execute directly in your terminal without client confirmation.
- **Child environment inheritance**: Child processes inherit host environment variables by default so local toolchains (`git`, `cargo`, `npm`, etc.) work out of the box. Set `AGYRS_SHELL_SCRUB_ENV=1` to scrub credential-shaped environment variables, and use `AGYRS_SHELL_PRESERVE_ENV` to allowlist specific variable names.
- **Audit redaction**: Rotating JSONL audit logs (`%LOCALAPPDATA%\agyrs-shell\audit.jsonl`, 5 MiB rotation) and diagnostic command previews automatically redact PEM private keys, known token prefixes, JWTs, Bearer/Basic headers, URL credentials, and credential-shaped assignments, and omit raw Python inline source.
- **Process & handle isolation**: Windows child processes are launched via `CreateProcessW` with `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` (preventing MCP stdio handle leakage), per-command `Job Object` boundaries, and a server-level `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` safeguard. `unsafe` Rust is strictly confined to `crates/agyrs-shell/src/win32/` with RAII handle wrappers and enforced by `#![deny(unsafe_code)]` + automated `tests/architecture.rs` elsewhere.

## Supported Versions

| Version | Supported |
| :--- | :---: |
| `0.5.x` | Yes |
| `< 0.5.0` | No |

## Reporting a Vulnerability

If you discover a security vulnerability (for example: workspace boundary escape, read-only Git bypass, audit redaction bypass, Win32 handle/process-tree escape, or protocol DoS), **please do not open a public issue with exploit details**.

Instead, report it privately via GitHub Security Advisories:

- Open the **Security** tab of `https://github.com/sbtxdy/agyrs` and click **Report a vulnerability**.

Please include:

1. A clear description of the issue and affected component (`agyrs` or `agyrs-shell`).
2. Minimal reproduction steps (OS version, runtime/subcommand, and invocation arguments).
3. Impact assessment and, if known, a suggested mitigation.

We aim to acknowledge reports within 72 hours and coordinate a fix before public disclosure.
