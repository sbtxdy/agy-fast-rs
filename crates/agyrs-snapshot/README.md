# agyrs-snapshot

高速并发仓库启动快照生成 crate（对应 `agyrs snapshot` 与 `SessionStart` Hook）。

## 职责边界
- 在有界超时与字节预算内采集静态前置的项目清单/文档/顶层目录树（遵循 `.antigravityignore`）与可选易变 Git 状态/近期提交。
- 面向宿主 Hook 严格 fail-open，支持 Antigravity 与 Claude Code 双协议及子代理自动免 Git，跳过系统根目录、家目录与已安装插件目录，并预警超限规则文件。

## 入口与依赖
- 对外契约以 `src/lib.rs` 为准（工作区快照与 `SessionStart` Hook 入口）。
- Workspace 正向依赖：`agyrs-core`。

## 规格与校验
- 基准规格：[`specs/code/mcp-cli-verify.md`](../../specs/code/mcp-cli-verify.md)
- 快速校验：`pwsh -File scripts/check.ps1 l1 agyrs-snapshot` / `l2 agyrs-snapshot`
