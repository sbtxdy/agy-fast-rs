# agy-fast-rs

[English](README.md) | **简体中文**

[![CI](https://github.com/sbtxdy/agy-fast-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/sbtxdy/agy-fast-rs/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/sbtxdy/agy-fast-rs)](https://github.com/sbtxdy/agy-fast-rs/releases)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-1.96%2B%20(Edition%202024)-orange.svg)](Cargo.toml)

面向 AI 编程代理的高性能、单二进制 Rust **一核双壳（MCP 服务 + CLI）** 工作区加速器。零外部 `rg` / LSP / 运行时依赖——编译为单一原生二进制 `agy-fast`，同时驱动常驻 MCP 工具、独立 CLI 子命令、`SessionStart` 钩子与配套 Agent Skills。

> **项目起源**：本项目最初基于开源插件 [INK-Q/agy-fast](https://github.com/INK-Q/agy-fast)（Node.js，MIT 协议）使用 Rust 从零重构，并在此基础上经历了多轮深度演进与功能扩展（常驻内存实时索引引擎、内置 18 语言 Tree-sitter 解析、多文件原子 CAS 事务与校验失败自动回滚、`diff_impact`、`dep_graph`、噪声压缩校验及完整双壳 CLI 等）。

## 核心亮点

- **常驻 MCP 实时工作区引擎**：OS 实时文件监听（`notify`）+ 16 分片并行 Trigram 倒排索引 + 256 MiB LRU 内容缓存 + 64 MiB `FileAstCache` + 编辑提交/回滚同步写穿标脏。
- **零 LSP 结构化代码理解**：内置 18 语言 Tree-sitter 语法解析与 12 类轻量格式扫描器，无需启动重型语言服务器即可提供符号大纲、API 签名骨架、注释/字符串 AST 去噪、`diff_impact` 调用波及面与 `dep_graph` 静态模块依赖/环检测。
- **多文件原子事务编辑**：1–50 文件两阶段原子 CAS 事务、256 槽跨进程分片写锁、落盘前 Tree-sitter 净新增语法门禁、逆序磁盘回滚、UTF-16 BOM / CRLF 无损保真，以及校验失败自动原子回滚。
- **严格的上下文预算控制**：全链路按 UTF-8 字符边界封顶（默认 `9800 B`）、共享前缀 `[Base: "..."]` 折叠、覆盖率诚实横幅（`[incomplete scan: ...]`）与明确的 `[effects: ...]` 编辑副作用头。

## 工具能力一览

| 工具（MCP / CLI） | 核心功能 | 关键特性 |
| :--- | :--- | :--- |
| `batch_search` / `agy-fast search` | 文本、正则、Glob 与只读 Git 并行检索 | 纯进程内 ripgrep 家族、MCP 内存 Trigram 剪枝、CLI 多查询单遍融合扫描、AST `enclosing`（`def`/`ref` 过滤与注释/字符串去噪）、`kind: directory`、`maxDepth`、中英混编码自动回退 |
| `quick_outline` / `agy-fast outline` | 符号大纲、API 签名骨架与单方法精准抽取 | 18 语言 Tree-sitter（TS/TSX/JS/Rust/Python/Go/C/C++/Java/C#/HTML/CSS/JSON/TOML/YAML/Bash/PHP/Ruby）+ 12 轻量格式（MD/Vue/Svelte/SQL/Kotlin/Swift 等）、`Parent.member`/`Parent::member` 过滤、`--signatures`（含紧凑字段预览）、`--body` |
| `apply_edits` / `agy-fast apply` | 1–50 文件原子批改、重命名、新建与删除 | Rayon 全链路并行规划/CAS/staging、整行 `endTarget` 与 `insert: before\|after`、正则 `$1`/`\1`、`syntaxCheck: off\|warn\|strict`、`verify` + `rollbackOnVerifyFail` |
| `diff_impact` / `agy-fast diff-impact` | AST 级 Git Diff 摘要与跨文件调用影响面 | 纯 Rust `gix-odb` 直读对象库（特殊仓库无感回退 `git cat-file --batch`）、`base` 支持 `ref`/`a..b`/`a...b`/`main...WORKTREE`、纳入未跟踪新代码文件与构造函数调用方 |
| `dep_graph` / `agy-fast dep-graph` | 零 LSP 静态模块依赖图与循环依赖检测 | MCP 增量图缓存、JS/TS monorepo（`package.json` `workspaces` / `pnpm-workspace.yaml`）与 `tsconfig.json` `references`/`extends`、Rust/Py/Go/C/C++/Vue/Svelte、聚焦 focus 的 Tarjan SCC 环检测 |
| `agy-fast verify` | 压缩噪声的构建/测试校验器 | 8 MiB 日志捕获（自动注入 `CI=1 NO_COLOR=1`）、短通过输出原样保留、聚合 Cargo 多 target 测试数、按预算精准提取失败根因行 |
| `session-start` / `agy-fast snapshot` | 毫秒级工作区速览（`<50 ms`、`2800 B` 上限） | 纯 Rust `gix-odb` 最近提交 + 并发 `git status`（拆开 Modified/Untracked）+ 统一单遍项目清单与 2 级目录树 |

## 实测性能（v0.4.0）

在 52 万行真实大型仓库与本仓库上对比基线实测（**100% 黄金 SHA-256 哈希字节级一致**）：

| 场景 | 冷态 / 基线 | 常驻 MCP 热态 | 提速倍率 |
| :--- | ---: | ---: | ---: |
| `diff_impact HEAD~3..HEAD` | 2,245 ms | **1.65 ms** | **1,360×** |
| `dep_graph --direction both` | 747 ms | **3.06 ms** | **244×** |
| `batch_search`（10 路混合查询） | 1,123 ms | **7.21 ms** | **155×** |
| 4 工具并发突发请求 | 2,744 ms | **15.57 ms** | **176×** |
| 外部改盘实时监听（`notify`） | — | **中位 1.28 ms**（15/15 命中） | 实时同步 |

冷态扫描与多文件原子批改同时通过并行目录遍历、单遍融合扫描、`gix-odb` 与 Rayon 并行化提速 **2.2×–9.8×**。

## 安装方式

### 方式一：下载预编译二进制（推荐）

前往 [GitHub Releases](https://github.com/sbtxdy/agy-fast-rs/releases) 下载对应平台压缩包（`windows-x86_64`、`linux-x86_64`、`macos-aarch64`、`macos-x86_64`），解压并将 `agy-fast`（或 `agy-fast.exe`）加入 `PATH`。

### 方式二：通过 Cargo 安装

需 **Rust 1.96+**（Edition 2024）及 C 编译器（用于编译 Tree-sitter 语法）：

```bash
cargo install --git https://github.com/sbtxdy/agy-fast-rs agy-mcp
agy-fast --version
```

### 方式三：源码编译并安装为 Antigravity 插件

```bash
git clone https://github.com/sbtxdy/agy-fast-rs.git
cd agy-fast-rs
```

**Windows（PowerShell）**——校验版本、编译、安全 rename 替换运行中 `.exe`、首次自动渲染 `mcp_config.json`/`hooks.json` 并同步 `rules/` 与 `skills/`：

```powershell
pwsh -File scripts/sync-plugin.ps1
```

**macOS / Linux**：

```bash
bash scripts/install-plugin.sh
```

> 传入 `-SkipChecks` / `--skip-checks` 可跳过 clippy 与测试快速重装；传入 `-BinaryPath <路径>` / `--binary <路径>` 可直接安装预编译二进制而无需本地编译。

## MCP 客户端配置

不带子命令（或传 `--tools ...`）启动即进入 MCP stdio 模式（同时兼容 NDJSON 与 `Content-Length` 双帧协议）：

```json
{
  "mcpServers": {
    "fast": {
      "command": "/绝对路径/agy-fast",
      "args": [
        "--tools",
        "batch_search,apply_edits,quick_outline,diff_impact,dep_graph"
      ],
      "env": {
        "AGY_FAST_MAX_INLINE_BYTES": "9800"
      }
    }
  }
}
```

可选的 `SessionStart` 钩子配置见 [`plugin/hooks.template.json`](plugin/hooks.template.json)。

## 双壳 CLI 快速上手

退出码约定严格统一：`0` 成功（stdout）、`1` 工具/业务失败（stderr）、`2` 参数用法或 JSON 解析错误（stderr）：

```bash
agy-fast snapshot .                                                # <50ms 工作区速览
agy-fast outline crates/agy-mcp/src/cli/mod.rs --exported --signatures  # AST 导出 API 签名骨架与紧凑字段预览
agy-fast outline crates/agy-core/src/lib.rs -f "AstAnalyzer::check_syntax" --body  # 按限定路径精准摘取单方法体
agy-fast search -w --role def --code-only "resolve_tool_cwd" -p crates  # 纯代码区查定义（过滤注释/字符串）
agy-fast search -t glob --kind directory --max-depth 2 "*"              # 按深度枚举目录边界
agy-fast search -t git -- log --oneline -n 10                           # 只读 git 快捷查询
agy-fast search --json-stdin < queries.json                             # 1-20 路异构并行批量检索
agy-fast apply --json-file patch.json --dry-run --show-diff --syntax-check strict  # 语法门禁 + 原子批改预演
agy-fast apply --json-file patch.json --verify "cargo test -p agy-core" --rollback-on-verify-fail
agy-fast diff-impact --base main...WORKTREE                             # 分叉点到工作区的 AST Diff 语义与调用影响面
agy-fast dep-graph crates/agy-core/src/lib.rs --direction both          # 静态模块正反向依赖图与环检测
agy-fast verify --timeout 120 cargo test --workspace                    # 折叠噪声的 TDD/回归校验
```

## Workspace 结构

星型拓扑 8-crate 架构，全仓启用 `unsafe_code = "forbid"`、生产代码零 `#[allow(...)]`、严格隔离 C 语法依赖（`agy-search`、`agy-edits`、`agy-analyze` 仅通过 `Arc<dyn agy_core::AstAnalyzer>` 消费 AST）：

- `crates/agy-core`：L0 公共底座（`WorkspaceEngine` 实时引擎、16 分片 `TrigramIndex`、`FileAstCache`、预算截断、多编码、路径守卫、只读 git 守卫、共享 `lex`/`toml` 原语）
- `crates/agy-verify`：L1 命令校验与 8 MiB 日志压缩器
- `crates/agy-search`：`batch_search`（内存 Trigram 检索、并行遍历、单遍融合扫描、AST 过滤）
- `crates/agy-outline`：`quick_outline` 与 `TreeSitterAstAnalyzer`（18 Tree-sitter + 12 轻量格式）
- `crates/agy-edits`：`apply_edits` 两阶段原子 CAS 事务引擎、256 槽写锁、语法门禁与回滚
- `crates/agy-analyze`：`diff_impact`（`gix-odb` 直读 + 调用影响面）与 `dep_graph`（增量依赖图 + Tarjan SCC 环检测）
- `crates/agy-snapshot`：`session-start` 钩子与 `snapshot` 工作区速览
- `crates/agy-mcp`：单二进制双壳入口（`agy-fast`）、`TOOL_SPECS` 单一真源、MCP stdio 服务、CLI 与契约测试
- `plugin/`：Antigravity 插件清单（`plugin.json`）、SVG 图标与路径无关配置模板
- `rules/` 与 `skills/`：通用工具路由规则（`rules/AGENTS.md`）与 3 个配套 Agent Skills
- `tests/`：零外部依赖的 11 场景端到端黑盒回归与压测套件（S1–S11）

架构铁律详见 [`AGENTS.md`](AGENTS.md)，贡献流程详见 [`CONTRIBUTING.md`](CONTRIBUTING.md)。

## 开发与校验命令

```bash
cargo clippy --workspace --all-targets -- -D warnings   # 静态门禁（零告警、禁 unsafe）
cargo test --workspace                                  # 全量单元与集成测试
cargo build --release                                   # 编译 release 单一二进制
node tests/run-blackbox-stress.mjs --json               # 自包含 S1–S11 端到端黑盒回归与压测
```

## 致谢与起源

本项目最初基于 [**INK-Q/agy-fast**](https://github.com/INK-Q/agy-fast)（MIT 协议）使用 Rust 重构，并经过多轮架构重构与功能迭代演进而来。衷心感谢 [INK-Q](https://github.com/INK-Q) 在原版项目中开创的 Antigravity MCP 加速思路、核心批量工具设计（`batch_search`、`apply_edits`、`quick_outline`、`SessionStart` 快照）、严格的上下文预算理念与品牌视觉设计。

## 开源协议

本项目基于 [MIT License](LICENSE) 开源。
