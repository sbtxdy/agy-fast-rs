# agyrs

[English](README.md) | **简体中文**

[![CI](https://github.com/sbtxdy/agyrs/actions/workflows/ci.yml/badge.svg)](https://github.com/sbtxdy/agyrs/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/sbtxdy/agyrs)](https://github.com/sbtxdy/agyrs/releases)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-1.96%2B%20(Edition%202024)-orange.svg)](Cargo.toml)

面向 AI 编程代理的原生 Rust **双引擎（MCP 服务 + CLI）** 开发工作台，在一个统一 Cargo 工作区内交付，零外部 `rg` / LSP / Node.js / 脚本运行时依赖：

- **代码引擎（`agyrs` — Windows / macOS / Linux）**：常驻内存实时三元组与 AST 索引、多语言符号大纲、多文件原子 CAS 事务编辑、`diff_impact` 调用影响面、`dep_graph` 静态依赖图、`verify` 噪声压缩校验与毫秒级 `SessionStart` 快照。
- **Windows 终端与诊断引擎（`agyrs-shell` — Windows）**：统一驱动 Git Bash（MSYS2）、PowerShell 7、Python 与 WSL 2，提供 FIFO 并发排队、批量命令门禁、前台超时/取消无损转后台、转存分页与动态紧凑首屏拟合、自动凭据脱敏审计，以及进程内 `port_listeners` / `file_locks` 诊断。

> **项目起源**：代码引擎最初基于 [INK-Q/agy-fast](https://github.com/INK-Q/agy-fast)（Node.js，MIT 协议）用 Rust 重构演进，自 v1.0.0 起与原生 Windows 终端及诊断引擎合并，并于 v2.0.0 在 Windows 端融合为单一二进制与统一 MCP 服务。具体上限、预算与契约以 [`specs/`](specs/) 和 `agyrs schema` 为唯一真源。

## 核心亮点

- **常驻内存工作区引擎**：OS 文件监听（`notify`）+ 分片三元组倒排索引 + LRU 内容与 AST 缓存，编辑提交/回滚时同步写穿失效。
- **零 LSP 代码理解**：内置 Tree-sitter 语法与轻量扫描器，直接提供符号大纲、API 签名骨架、注释/字符串 AST 去噪、`diff_impact` 调用影响面与 `dep_graph` 环检测。
- **多文件原子事务编辑**：两阶段 CAS 提交、跨进程写锁、落盘前 Tree-sitter 净增语法门禁、逆序回滚、UTF-16 BOM / CRLF 无损保真、默认工作区 `cwd` 写入隔离（`AGYRS_ALLOW_OUTSIDE_CWD=1` 放行），以及内联 `verify` 与可选自动回滚。
- **原生 Windows 进程与句柄隔离**：四运行时干净冷启（零空闲预热进程）、`PROC_THREAD_ATTRIBUTE_HANDLE_LIST` 句柄白名单、单命令与服务端双层 Job Object 清理孤儿树、自动凭据脱敏审计，以及亚毫秒级进程内端口/文件锁诊断。

## 工具能力一览

完整参数、边界与内联 Schema 可运行 `agyrs schema [TOOL] --pretty` 查看，详细契约见 [`specs/`](specs/)。

### 代码引擎（Windows `mcpServers.agyrs` / Unix `mcpServers.code`）

| 工具（MCP / CLI） | 核心功能 | 关键特性 |
| :--- | :--- | :--- |
| `batch_search` / `agyrs search` | 文本、正则、Glob 与只读 Git 并行检索 | 进程内 ripgrep、MCP 内存 Trigram 剪枝 / CLI 单遍融合扫盘、AST `enclosing`（`def`/`ref` 与注释/字符串去噪）、目录 Glob、自动 UTF-8/GB18030 回退 |
| `quick_outline` / `agyrs outline` | 符号大纲、API 签名骨架与代码体提取 | Tree-sitter + 轻量格式、目录 `names` 视图、`filter` 与精确多符号 `symbols[]`、`--signatures`、`--body`、行号切片续翻 |
| `apply_edits` / `agyrs apply` | 多文件原子批改、重命名、新建与删除 | 扁平单 hunk 简写或 `hunks[]`、整行 `endTarget` 与 `insert`、正则 `$1`/`\1`、`syntaxCheck`、`verify` + `rollbackOnVerifyFail`、改后 `[api-impact]` 轻预警 |
| `diff_impact` / `agyrs diff-impact` | AST 级 Git Diff 摘要与调用方影响面 | 纯 Rust `gix-odb` 直读（回退 `git cat-file --batch`）、支持 `ref`/`a..b`/`a...b`/`main...WORKTREE`、纳入未跟踪源码与构造函数调用方 |
| `dep_graph` / `agyrs dep-graph` | 静态模块依赖图与循环依赖检测 | 增量图缓存、JS/TS monorepo 与 `tsconfig.json` `references`/`extends`、Rust/Py/Go/C/C++/Vue/Svelte、焦点作用域 Tarjan SCC |
| `agyrs verify` | 压缩噪声的构建/测试校验器 | 受控 `CI=1 NO_COLOR=1` 捕获、短通过原样保留、Cargo 多目标汇总、失败根因与首错源码上下文摘录 |
| `session-start` / `agyrs snapshot` | 毫秒级工作区速览（`SessionStart` 钩子） | `gix-odb` 最近提交 + 并发 `git status`（拆分 `Modified`/`Untracked`）+ 项目清单与顶层目录树 + 规则超限预警 |

### Windows 终端与诊断引擎（`mcpServers.agyrs`）

| 工具（MCP / CLI） | 核心功能 | 关键特性 |
| :--- | :--- | :--- |
| `exec` / `agyrs exec` | 前台命令执行 | 支持 `bash`/`pwsh`/`python`/`wsl`、UTF-8/GB18030/UTF-16LE 流式防乱码、`options.verify_compact` 构建压噪、超时/取消无损转后台；CLI 支持具名/位置 JSON/`--stdin-json` |
| `exec_batch` | 并行或串行命令门禁 | 并发执行或串行门禁（`concurrency: 1`、`fail_fast`、`omit_passing_output`、`options.verify_compact`） |
| `log_read` | 日志快照、分页续读与 RE2 正则筛选 | 磁盘转存分页、动态紧凑首屏拟合、`read_hint` 行首直跳、跨页 ANSI/GB18030 有界恢复 |
| `job_start` / `job_wait` / `job_list` / `job_kill` | 托管后台作业生命周期 | `ready.text` / `ready.port`（内核 TCP 归属校验）、`abort_on_text` / `abort_on_error`、`CTRL_BREAK_EVENT` 优雅停机与整树清理 |
| `doctor` / `wsl_doctor` / `port_listeners` / `file_locks` | 原生只读体检与故障排查 | 默认以 CLI 子命令提供（`doctor`、`wsl-doctor`、`port-listeners`、`file-locks`、`audit`、`schema`），可按需经 `--tools` 暴露到 MCP |

## 安装方式

### 方式一：下载预编译包（推荐）

Windows x86_64 插件 ZIP 内含 `agyrs.exe` 和安装脚本（[GitHub Releases](https://github.com/sbtxdy/agyrs/releases)）。Linux 与 macOS 可使用下方脚本从源码编译安装便携代码引擎。

### 方式二：源码编译并安装为 Antigravity 插件

需 **Rust 1.96+**（Edition 2024）及 C 编译器（编译内置 Tree-sitter 语法）：

```bash
git clone https://github.com/sbtxdy/agyrs.git
cd agyrs
```

**Windows（PowerShell）**——自动校验版本、编译并锁安全热替换 `agyrs.exe`、渲染配置并同步 `rules/` 与 `skills/` 至 `~/.gemini/config/plugins/agyrs/`（可选参数如 `-SkipShell`、`-SkipChecks`、`-ShellBashPath`、`-Verify` 见 [`plugin/README.md`](plugin/README.md)）：

```powershell
pwsh -File scripts/sync-plugin.ps1
```

**macOS / Linux**：

```bash
bash scripts/install-plugin.sh
```

## MCP 客户端配置

Windows 统一 MCP 最简配置示例（[`plugin/`](plugin/) 下的模板同时包含 `--tools`、`--eager-tools` 与默认预算环境变量）：

```json
{
  "mcpServers": {
    "agyrs": {
      "command": "C:/path/to/agyrs.exe",
      "args": ["mcp", "--ipc"],
      "tools": {
        "batch_search": { "eager": true },
        "apply_edits": { "eager": true },
        "exec": { "eager": true }
      }
    }
  }
}
```

可选 `SessionStart` 钩子模板见 [`plugin/hooks.template.json`](plugin/hooks.template.json)。

## 双壳 CLI 快速上手

```bash
agyrs snapshot .
agyrs outline crates/agyrs-mcp/src/cli/mod.rs --exported --signatures
agyrs search -w --role def --code-only "resolve_tool_cwd" -p crates
agyrs apply --json-file patch.json --dry-run --show-diff --syntax-check strict
agyrs diff-impact --base main...WORKTREE
agyrs dep-graph crates/agyrs-core/src/lib.rs --direction both
agyrs verify --timeout 120 cargo test --workspace
agyrs schema batch_search --pretty

# Windows 终端与诊断 CLI
agyrs doctor --json
agyrs port-listeners 8080 --check-excluded --json
agyrs file-locks "D:\path\to\file.lock" --json
printf '%s' '{"command":"echo ok"}' | agyrs exec --stdin-json
```

## Workspace 结构与校验

完整架构约束、Crate 微导航与模块规格由 [`AGENTS.md`](AGENTS.md) 与 [`specs/`](specs/) 统一维护：

- **跨平台代码引擎（`unsafe_code = "forbid"`）**：`crates/agyrs-{core,verify,search,outline,edits,snapshot,analyze,mcp}`（Linux/macOS 便携入口为 `agyrs-code`）。
- **Windows 统一主机与 Win32 隔离**：`crates/agyrs-app` 构建 `agyrs.exe` 组合代码引擎与 `crates/agyrs-shell`；全仓 Win32 FFI 隔离在 `crates/agyrs-win32/src/win32/`。
- **插件、技能与黑盒测试**：`plugin/`、`skills/`、`scripts/`、`specs/` 与 `tests/`（代码、终端与跨引擎统一黑盒套件）。

```bash
# 一键全检（Windows: pwsh -File scripts/check.ps1 l3 -WithE2e / Unix: bash scripts/check.sh l3 --e2e）
node scripts/check-hygiene.mjs
cargo clippy --workspace --all-targets -- -D warnings
cargo test -p agyrs-shell --test architecture --test contract_snapshot
cargo test --workspace
cargo build --release
node tests/run-blackbox-stress.mjs
# Windows 统一跨引擎与终端黑盒测试：
node --test tests/unified-blackbox.mjs
AGYRS_SHELL_BIN="./target/release/agyrs.exe" node --test tests/shell-blackbox/run.mjs
```

安全边界与凭据脱敏说明见 [`SECURITY.md`](SECURITY.md)，贡献规范见 [`CONTRIBUTING.md`](CONTRIBUTING.md)。

## 致谢与开源协议

本项目代码引擎最初基于 [**INK-Q/agy-fast**](https://github.com/INK-Q/agy-fast)（MIT 协议）使用 Rust 重构演进，衷心感谢 [INK-Q](https://github.com/INK-Q) 开创的 Antigravity MCP 加速思路、批量工具设计、严格上下文预算理念与视觉设计。

本项目基于 [MIT License](LICENSE) 开源。
