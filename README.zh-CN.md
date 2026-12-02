# agyrs

[English](README.md) | **简体中文**

[![CI](https://github.com/sbtxdy/agyrs/actions/workflows/ci.yml/badge.svg)](https://github.com/sbtxdy/agyrs/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/sbtxdy/agyrs)](https://github.com/sbtxdy/agyrs/releases)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-1.96%2B%20(Edition%202024)-orange.svg)](Cargo.toml)

面向 AI 编程代理的高性能原生 Rust **双引擎（MCP 服务 + CLI）** 开发工作台，零外部 `rg` / LSP / Node.js / 脚本运行时依赖，在一个统一仓库内同时交付两套核心引擎：

- **`agyrs`**（Windows / macOS / Linux）：跨平台工作区代码引擎——常驻内存实时三元组与 AST 索引、18 种 Tree-sitter + 12 种轻量格式大纲、多文件原子 CAS 事务编辑、`diff_impact` 调用影响面、`dep_graph` 静态依赖图、`verify` 噪声压缩校验与毫秒级 `SessionStart` 启动快照。
- **`agyrs-shell`**（Windows）：原生 Windows 终端与系统诊断引擎——统一驱动 Git Bash（MSYS2）、PowerShell 7、Python 与 WSL 2，提供 FIFO 并发排队、批量命令门禁、前台超时/取消无损转后台、4 KiB 紧凑首屏拟合、64 MiB 转存分页、自动凭据脱敏审计与进程内 `port_listeners` / `file_locks` 诊断。

> **项目起源**：代码引擎最初基于开源插件 [INK-Q/agy-fast](https://github.com/INK-Q/agy-fast)（Node.js，MIT 协议）使用 Rust 从零重构并持续演进；自 v1.0.0 起与原生 Windows Rust 终端及诊断引擎合并为统一的 **`agyrs`** 工作台。

## 核心亮点

- **常驻内存实时工作区引擎（`agyrs`）**：OS 文件监听（`notify`）+ 16 分片并行 Trigram 倒排索引 + 256 MiB LRU 内容缓存 + 64 MiB `FileAstCache` + 编辑提交/回滚同步写穿标脏。
- **零 LSP 结构化代码理解（`agyrs`）**：内置 18 种 Tree-sitter 语法与 12 类轻量扫描器，无需启动重型语言服务器即可提供符号大纲、API 签名骨架、注释/字符串 AST 去噪、`diff_impact` 调用影响面与 `dep_graph` 静态模块依赖/环检测。
- **多文件原子事务编辑（`agyrs`）**：1–50 文件两阶段 CAS 事务、256 槽跨进程写锁、落盘前 Tree-sitter 净新增语法门禁、逆序回滚、UTF-16 BOM / CRLF 无损保真、默认工作区 `cwd` 写入隔离（`AGYRS_ALLOW_OUTSIDE_CWD=1` 放行），以及校验失败自动回滚。
- **原生 Windows 终端与诊断（`agyrs-shell`）**：`bash` / `pwsh` / `python` / `wsl` 四运行时干净冷启（零空闲预热进程）、`PROC_THREAD_ATTRIBUTE_HANDLE_LIST` 杜绝管道泄露、单命令与服务端双层 Job Object 清理孤儿树、64 MiB 转存日志与 4 KiB 紧凑首屏、自动凭据脱敏审计，以及进程内原生 `port_listeners` / `file_locks`。

## 工具能力一览

### 代码引擎（`agyrs` — `mcpServers.code`）

| 工具（MCP / CLI） | 核心功能 | 关键特性 |
| :--- | :--- | :--- |
| `batch_search` / `agyrs search` | 文本、正则、Glob 与只读 Git 并行检索 | 进程内 ripgrep、MCP 内存 Trigram 剪枝、CLI 单遍融合扫描、AST `enclosing`（`def`/`ref` 与注释/字符串去噪）、`kind: directory`、`maxDepth`、中英混编码自动回退 |
| `quick_outline` / `agyrs outline` | 符号大纲、API 签名骨架与单方法抽取 | 18 Tree-sitter + 12 轻量格式、`Parent.member`/`Parent::member` 过滤、`--signatures`（含紧凑字段预览）、`--body` |
| `apply_edits` / `agyrs apply` | 1–50 文件原子批改、重命名、新建与删除 | Rayon 并行规划/CAS/staging、整行 `endTarget` 与 `insert`、正则 `$1`/`\1`、`syntaxCheck: off\|warn\|strict`、`verify` + `rollbackOnVerifyFail` |
| `diff_impact` / `agyrs diff-impact` | AST 级 Git Diff 摘要与跨文件调用影响面 | 纯 Rust `gix-odb` 直读（自动回退 `git cat-file --batch`）、支持 `ref`/`a..b`/`a...b`/`main...WORKTREE`、纳入未跟踪代码文件与构造函数调用方 |
| `dep_graph` / `agyrs dep-graph` | 零 LSP 静态模块依赖图与循环依赖检测 | MCP 增量图缓存、JS/TS monorepo 与 `tsconfig.json` `references`/`extends`、Rust/Py/Go/C/C++/Vue/Svelte、焦点作用域 Tarjan SCC 环检测 |
| `agyrs verify` | 压缩噪声的构建/测试校验器 | 8 MiB 日志捕获（`CI=1 NO_COLOR=1`）、短通过原样保留、聚合 Cargo 多目标测试数、提取失败根因行 |
| `session-start` / `agyrs snapshot` | 毫秒级工作区速览（`<50 ms`、`2800 B` 上限） | `gix-odb` 最近提交 + 并发 `git status`（拆分 `Modified`/`Untracked`）+ 单遍清单/2 级目录树 + 24 KB 规则截断预警 |

### Windows 终端与诊断引擎（`agyrs-shell` — `mcpServers.shell`）

| 工具（MCP / CLI） | 核心功能 | 关键特性 |
| :--- | :--- | :--- |
| `exec` / `agyrs-shell exec` | 前台命令执行 | 支持 `bash`/`pwsh`/`python`/`wsl`、UTF-8/GB18030/UTF-16LE 流式防乱码、1 MiB stdin、前台超时/取消无损转后台；CLI 支持具名参数、位置 JSON 与 `--stdin-json` |
| `exec_batch` | 1–8 路并行或串行命令门禁 | 最多 4 路并发，或 `concurrency: 1` + `fail_fast: true` + `omit_passing_output: true` 串行门禁 |
| `log_read` | 日志快照、分页续读与正则筛选 | 64 MiB 磁盘转存、4 KiB 首屏拟合、`read_hint` 行首直跳、跨页 ANSI/GB18030 有界恢复 |
| `job_start` / `job_wait` / `job_list` / `job_kill` | 托管后台作业生命周期 | `ready.text` / `ready.port`（内核 TCP 归属校验）、`abort_on_text`、`CTRL_BREAK_EVENT` 优雅停机与整树清理 |
| `doctor` / `wsl_doctor` / `port_listeners` / `file_locks` | 原生只读体检与故障排查 | 同内核暴露独立 CLI（`doctor`、`wsl-doctor`、`port-listeners`、`file-locks`、`audit`、`schema`） |

## 安装方式

### 方式一：下载预编译包（推荐）

前往 [GitHub Releases](https://github.com/sbtxdy/agyrs/releases) 下载对应平台压缩包（`windows-x86_64.zip` 内含 `agyrs.exe` 与 `agyrs-shell.exe`；Linux/macOS `.tar.gz` 内含 `agyrs`），解压后运行自带安装脚本或加入 `PATH`。

### 方式二：源码编译并安装为 Antigravity 插件

需 **Rust 1.96+**（Edition 2024）及 C 编译器（编译 Tree-sitter 语法）：

```bash
git clone https://github.com/sbtxdy/agyrs.git
cd agyrs
```

**Windows（PowerShell）**——自动校验版本一致、编译并安全热替换 `agyrs.exe` 与 `agyrs-shell.exe`、渲染 `mcp_config.json`/`hooks.json` 并同步规则与 4 份技能至 `~/.gemini/config/plugins/agyrs/`：

```powershell
pwsh -File scripts/sync-plugin.ps1
```

> 传入 `-SkipShell` 可仅安装纯代码引擎；`-SkipChecks` 跳过 clippy 与测试；`-ShellBashPath <bash.exe>` 指定 Git Bash 路径。

**macOS / Linux**：

```bash
bash scripts/install-plugin.sh
```

## MCP 客户端配置

Windows 双引擎配置示例（macOS / Linux 仅需配置 `code` 项）：

```json
{
  "mcpServers": {
    "code": {
      "command": "/绝对路径/agyrs",
      "args": ["--tools", "batch_search,apply_edits,quick_outline,diff_impact,dep_graph"],
      "env": {
        "AGYRS_MAX_INLINE_BYTES": "9800"
      },
      "tools": {
        "batch_search": { "eager": true },
        "apply_edits": { "eager": true }
      }
    },
    "shell": {
      "command": "/绝对路径/agyrs-shell.exe",
      "args": [
        "--tools",
        "exec,exec_batch,log_read,job_start,job_wait,job_list,job_kill",
        "--eager-tools",
        "exec"
      ],
      "env": {
        "AGYRS_SHELL_COMPACT_DEFAULT": "1",
        "AGYRS_SHELL_STRUCTURED_CONTENT": "0",
        "AGYRS_SHELL_REQUIRE_CWD": "1",
        "AGYRS_SHELL_DEFAULT_PREVIEW_BYTES": "4096"
      },
      "tools": {
        "exec": { "eager": true }
      }
    }
  }
}
```

可选 `SessionStart` 钩子模板见 [`plugin/hooks.template.json`](plugin/hooks.template.json)。

## 双壳 CLI 快速上手

```bash
agyrs snapshot .                                                    # <50ms 工作区速览
agyrs outline crates/agyrs-mcp/src/cli/mod.rs --exported --signatures
agyrs search -w --role def --code-only "resolve_tool_cwd" -p crates
agyrs apply --json-file patch.json --dry-run --show-diff --syntax-check strict
agyrs diff-impact --base main...WORKTREE
agyrs dep-graph crates/agyrs-core/src/lib.rs --direction both
agyrs verify --timeout 120 cargo test --workspace

# Windows 终端与诊断 CLI
agyrs-shell doctor --json
agyrs-shell port-listeners 8080 --check-excluded --json
agyrs-shell file-locks "D:\path\to\file.lock" --json
printf '%s' '{"command":"echo ok"}' | agyrs-shell exec --stdin-json
```

## Workspace 结构与 SDD 规范

9-crate 统一 Cargo 工作区，全部模块行为契约与安全红线由 [`AGENTS.md`](AGENTS.md) 与 [`specs/`](specs/) 统一维护：

- **代码引擎（8 crate，`unsafe_code = "forbid"`，生产零 `#[allow(...)]`）**：`crates/agyrs-core`（L0）、`crates/agyrs-verify`（L1）、`crates/agyrs-search`、`crates/agyrs-outline`、`crates/agyrs-edits`、`crates/agyrs-analyze`、`crates/agyrs-snapshot`、`crates/agyrs-mcp`（产出 `agyrs`）。
- **Windows 终端与诊断引擎（单 crate 7 层 DAG，`unsafe` 严锁在 `src/win32/`）**：`crates/agyrs-shell`（产出 `agyrs-shell`，非 Windows 平台下 `#[cfg(windows)]` 自动隔离，零额外依赖）。
- **插件、技能与 SDD**：`plugin/`（清单、模板、Unix/Windows 路由规则）、`skills/`（`agyrs-recon`、`agyrs-atomic-refactor`、`agyrs-cli`、`agyrs-shell`）、`scripts/`（安装与热替换脚本）、`specs/`（`code/`、`shell/`、`plugin-packaging.md`）、`tests/`（代码 S1–S12 与终端 17 项端到端黑盒套件）。

## 开发与校验命令

```bash
cargo clippy --workspace --all-targets -- -D warnings
cargo test -p agyrs-shell --test architecture --test contract_snapshot
cargo test --workspace
cargo build --release
node tests/run-blackbox-stress.mjs
# Windows 终端端到端黑盒测试：
AGYRS_SHELL_BIN="./target/release/agyrs-shell.exe" node --test tests/shell-blackbox/run.mjs
```

安全边界与凭据脱敏说明见 [`SECURITY.md`](SECURITY.md)，贡献规范见 [`CONTRIBUTING.md`](CONTRIBUTING.md)。

## 致谢与开源协议

本项目代码引擎最初基于 [**INK-Q/agy-fast**](https://github.com/INK-Q/agy-fast)（MIT 协议）使用 Rust 重构演进，衷心感谢 [INK-Q](https://github.com/INK-Q) 开创的 Antigravity MCP 加速思路、批量工具设计、严格上下文预算理念与视觉设计。

本项目基于 [MIT License](LICENSE) 开源。
