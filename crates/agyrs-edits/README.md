# agyrs-edits

两阶段原子 CAS 多文件编辑引擎 crate（对应 `apply_edits` 工具与 `agyrs apply` 子命令）。

## 职责边界
- 执行工作区写边界与只读目录校验、内存规划、Tree-sitter 净增语法门禁、文件锁提交、编码保真与逆序回滚。
- 支持提交后内联校验及可选回滚，并允许宿主注入 `EditServices` / `VerifyRunner` 对接共享执行器与文件锁归因。
- **硬红线**：严禁直接依赖 `agyrs-outline`，统一通过 `Arc<dyn agyrs_core::AstAnalyzer>` 消费语法检查。

## 入口与依赖
- 对外契约以 `src/lib.rs` 为准（含默认与服务注入两套执行入口、强类型请求与键白名单）。
- Workspace 正向依赖：`agyrs-core`、`agyrs-verify`（`dev-dependencies` 含 `agyrs-outline`）。

## 规格与校验
- 基准规格：[`specs/code/apply-edits.md`](../../specs/code/apply-edits.md)
- 快速校验：`pwsh -File scripts/check.ps1 l1 agyrs-edits` / `l2 agyrs-edits`
