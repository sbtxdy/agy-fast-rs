# agyrs-snapshot

高速并发仓库启动快照生成 crate（对应 `agyrs snapshot` 与 `SessionStart` Hook）。

## 职责边界
- 在有界超时与字节预算内采集 Git 分支/状态/近期提交、项目清单摘要与顶层目录树。
- 面向宿主 Hook 严格 fail-open，跳过文件系统根目录、家目录与已安装插件目录，并校验工作区规则单文件 `24 KB` 截断风险。

## 对外入口（`src/lib.rs`）
- `build_workspace_snapshot`：直接针对工作区目录生成预算内文本快照。
- `run_session_start_from_stdin`：解析宿主 `SessionStart` Hook JSON 输入并输出安全响应。

## 依赖关系
- Workspace 内部依赖：`agyrs-core`。
- 被依赖方：`agyrs-mcp`。

## 规格与校验
- 基准规格：[`specs/code/mcp-cli-verify.md`](../../specs/code/mcp-cli-verify.md)
- L1 快检：`cargo check -p agyrs-snapshot && cargo nextest run -p agyrs-snapshot --lib`
- L2 收尾：`cargo clippy -p agyrs-snapshot --all-targets -- -D warnings && cargo nextest run -p agyrs-snapshot`
