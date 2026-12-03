# agyrs-edits

两阶段原子 CAS 多文件编辑引擎 crate（对应 `apply_edits` 工具与 `agyrs apply` 子命令）。

## 职责边界
- 执行第 0 阶段工作区写边界校验（默认拒绝逃逸 `cwd`，`AGYRS_ALLOW_OUTSIDE_CWD=1` 显式放行）、内存规划与 Tree-sitter 净增语法门禁。
- 在 `COMMIT_MUTEX` + 256 槽文件锁下原子提交、保留编码/BOM/CRLF、失败零残留，并支持提交后内联校验及可选回滚。
- **严禁**直接依赖 `agyrs-outline`，统一通过 `Arc<dyn agyrs_core::AstAnalyzer>` 消费语法检查。

## 对外入口（`src/lib.rs`）
- 执行入口：`run_apply_edits`、`run_apply_edits_with_provider`、`run_apply_edits_request`、`EditsRuntimeConfig`。会话通过 `run_apply_edits_with_services` 或 `run_apply_edits_request_with_services` 注入 `EditServices` 与 `VerifyRunner`，指定命令权限和可选 Windows 锁占用查询。
- 请求与校验契约：`ApplyEditsRequest`、`FileEditInput`、`EditHunk`、`parse_apply_edits_from_json`、`run_standalone_verify`。

## 依赖关系
- Workspace 内部依赖：`agyrs-core`、`agyrs-verify`。
- 被依赖方：`agyrs-mcp`、`agyrs-app`。

## 规格与校验
- 基准规格：[`specs/code/apply-edits.md`](../../specs/code/apply-edits.md)
- L1 快检：`cargo check -p agyrs-edits && cargo nextest run -p agyrs-edits --lib`
- L2 收尾：`cargo clippy -p agyrs-edits --all-targets -- -D warnings && cargo nextest run -p agyrs-edits`
