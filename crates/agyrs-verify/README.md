# agyrs-verify

L1 共享命令验证与日志压噪 crate，同时服务于独立 `agyrs verify` 与 `apply_edits` 提交后内联校验。

## 职责边界
- 在统一受控环境（`CI=1`、`NO_COLOR=1`、`8 MiB` 捕获上限、超时保护）下执行验证命令。
- 折叠常见构建/测试工具的绿灯进度噪音，精准提取失败摘要与错误定位行。

## 对外入口（`src/lib.rs`）
- 执行入口：`run_standalone_verify`、`execute_and_prepare_verify`、`execute_verify_shell`、`StandaloneVerifyConfig`、`ExecutedVerify`。
- 压噪渲染：`prepare_executed_verify` 按相同规则处理外部执行器捕获的结果；`prepare_compact_command_output`、`render_prepared_to_bytes`、`compact_long_failure_lines`、`format_status_badge`、`extract_first_error_source_context`。
- 子模块：`runner`、`compactor`、`log_rules`、`source_context`。

## 依赖关系
- Workspace 内部依赖：`agyrs-core`。
- 被依赖方：`agyrs-edits`、`agyrs-mcp`、`agyrs-app`。

## 规格与校验
- 基准规格：[`specs/code/mcp-cli-verify.md`](../../specs/code/mcp-cli-verify.md)
- L1 快检：`cargo check -p agyrs-verify && cargo nextest run -p agyrs-verify --lib`
- L2 收尾：`cargo clippy -p agyrs-verify --all-targets -- -D warnings && cargo nextest run -p agyrs-verify`
