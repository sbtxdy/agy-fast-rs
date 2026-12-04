# agyrs-verify

L1 共享命令验证与日志压噪 crate，同时服务于独立 `agyrs verify` 与 `apply_edits` 提交后内联校验。

## 职责边界
- 在受控环境与超时/捕获上限下执行验证命令，并折叠常见构建/测试工具的绿灯进度噪音。
- 失败时提取根因摘要，并在预算内摘录工作区受限的首错源码上下文。

## 入口与依赖
- 对外契约以 `src/lib.rs` 为准（公开模块：`compactor`、`log_rules`、`runner`、`source_context`；内部模块 `terminal_norm`、`template_fold`，外置单测 `log_rules_tests`）。
- Workspace 正向依赖：`agyrs-core`。

## 规格与校验
- 基准规格：[`specs/code/mcp-cli-verify.md`](../../specs/code/mcp-cli-verify.md)
- 快速校验：`pwsh -File scripts/check.ps1 l1 agyrs-verify` / `l2 agyrs-verify`
