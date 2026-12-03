# agyrs 工程维护细则

> 本文件收纳日常开发与大重构的展开细则，作为根目录 [`AGENTS.md`](../AGENTS.md) 工程规范的按需补充；核心红线、分级校验与子域导航仍以根目录 `AGENTS.md` 和 `specs/` 为唯一真源。

---

## 1. 协作与分级执行细则

- **工程决策原则**：架构分层、依赖选型、目录拆分、算法实现与常规分支合并按「稳妥、简洁、优先复用现有代码、控制新增依赖」原则独立推进，沟通聚焦结论与影响，不堆砌无关细节。
- **变更确认边界**：仅在涉及功能取舍、数据安全/破坏性风险或外部阻塞时暂停确认，讲清影响并给出 **2–3 个选项（标明推荐项及后果）**。
- **小改直接做**：修改文案/提示、局限在单 crate 内部且不改变外部接口/数据格式/跨模块行为的小 Bug、局部清理、补测试或同步文档 → 读对应 `specs/` 与 crate `README.md` → 改完跑 L1/L2 → 简明汇报改动与验证结果。
- **大改走 SDD 四步**（新增功能、改核心流程、改跨 crate 契约、改工具 Schema/输出/预算、改 `win32/` `unsafe` 或并发锁/缓存/文件监听、改 Non-Goals）：
  1. **Specify**：更新对应 `specs/<域>/<模块>.md`，或多模块大改建临时稿 `specs/changes/<主题>.md`，写齐 6 板块（问题、量化指标、使用场景、挂真实测试锚点的验收标准、Non-Goals、Constraints），写成 WHAT 而非伪代码。开工前确认 **3 项要点**（预期行为变化、不受影响的既有能力、验证方式）。
  2. **Plan**：自行拆成可独立验证的小步骤，明确受影响文件、依赖方向与测试锚点。
  3. **Implement & Spec-Anchored**：按规格实现并将核心验收条件固化为真实自动化测试，同步维护 Spec 锚点，严禁编造或悬空锚点。
  4. **Validate**：真跑 L1/L2/L3 与真实端到端实测；多模块、≥10 生产文件、`agyrs-win32` FFI、安全边界、持久化或并发锁改动必须切换独立审查视角（优先派 `reviewer`/`verifier` 子代理，否则按“假测试 / 滥加 `#[allow]` / 新增裸 `unwrap` / 残留套壳 / 破坏旧功能 / 违背 Non-Goals / Spec 悬空锚点”逐项核查）。验收通过后**立刻**合回基准 Spec 并删除 `specs/changes/` 临时稿。

---

## 2. Rust 代码与体积卫生细则

- **文件粒度与命名**：生产代码（`#[cfg(test)]` 之前）以 400–600 行为参考甜区，严禁新增 >1000 行的上帝文件（`agyrs-shell`、`agyrs-win32`、`agyrs-app` 保持由 `tests/architecture.rs` 强守卫的 ≤700 行红线）；单 crate `src/` 深度 ≤3 层；严禁 `utils.rs`、`helpers.rs`、`common.rs`、`misc.rs` 垃圾桶命名。
- **物理边界与显式导入**：用 crate 边界与 `pub(crate)` 锁死内部实现，对外契约由 `lib.rs` 显式具名导出；严禁 `pub use xxx::*;` 及非标准 prelude（如 `rayon::prelude::*`）的 `use xxx::*;`。
- **反过度工程**：不自造复杂 `macro_rules!`/过程宏，不为单实现套空壳 `Trait + Adapter`，严控 `#[cfg(feature = "...")]` 扩散；业务路径禁用裸 `.unwrap()` 与静默吞错。
- **磁盘与忽略防爆**：`.gitignore` 与 `.ignore` 共同隔离 `target/` 与大二进制；严禁整目录拷贝仓库备份，也严禁随意开多个独立 `target/` 的 worktree（确需多 worktree 时复用共享 `CARGO_TARGET_DIR` / `sccache`）。
- **四严禁与防漂移**：严禁作弊凑绿灯（禁跳过检查、放宽断言、加 `#[allow(clippy::...)]` 或全 mock 假测试）；严禁套壳糊弄；严禁机械拆碎与顺手扩范围（撞见非本次问题记进 `specs/` 待办不顺手改）。

---

## 3. 双引擎关键技术不变量

### 3.1 代码引擎（`crates/agyrs-{core,verify,search,outline,edits,snapshot,analyze,mcp}`）
- 8 个 crate 全部继承工作区 `unsafe_code = "forbid"`，生产代码零 `#[allow(...)]`。
- L0 `agyrs-core` 严禁引入 Tree-sitter，也不得硬编码工具名、Schema 或示例；`agyrs-search`、`agyrs-edits`、`agyrs-analyze` 严禁在 `[dependencies]` 中依赖 `agyrs-outline`，统一通过 `Arc<dyn agyrs_core::AstAnalyzer>` 消费 AST。
- `apply_edits` 默认在第 0 阶段以 `[effects: none]` 拒绝任何逃逸 `cwd` 的写/改名/删及 `verify.cwd`（含 `../`、越界绝对路径、符号链接逃逸）；跨工作区写入仅由 `AGYRS_ALLOW_OUTSIDE_CWD=1` 放行。
- 提交后内联校验语义不可变更：`apply_edits` 原子落盘成功且 `rollbackOnVerifyFail == false` 时，即使内联 `verify` 失败，必须返回 `is_error == false` 与 `[effects: applied — ...]`；仅当 `rollbackOnVerifyFail == true` 时回滚并返回 `is_error == true`。
- 所有响应严格 `<= inline_max_bytes`（默认 `9,800 B`，合法 UTF-8 边界截断）；统一和便携 CLI 入口退出前必须刷新 stdio 并调用 `std::process::exit(...)`。
- Windows 句柄安全与四处防漂移：`WorkspaceEngine` 在 `std::env::temp_dir()` 下自动跳过目录监听改用 stat-diff；`gix_odb::Store` 读完即释放防 mmap 锁；`apply_edits` 在 `COMMIT_MUTEX` + 256 槽锁下提交、失败零残留；参数与上限改动必须同步 `tools.rs`、`cli/*.rs`、`cli/help.rs` 与 `contract_tests.rs`。

### 3.2 Windows 终端与诊断引擎（`crates/agyrs-shell`）
- 7 层严格单向无环 DAG（`shared(T0) 与外部 agyrs-win32(T1) ← env/output/audit(T2) ← exec(T3) ← jobs/diag(T4) ← session(T5) ← mcp/cli(T6) ← main`）、仅独立 `agyrs-win32/src/win32/` FFI 模块允许 `unsafe`、生产文件 ≤700 行与 `crates/agyrs-shell/docs/REPO_MAP.md` 1:1 映射，均由 `crates/agyrs-shell/tests/architecture.rs` 强守卫。
- 所有 Win32 句柄必须 RAII 封装，`PROC_THREAD_ATTRIBUTE_HANDLE_LIST` 经 `ScopedAttrList<'a>` 守护；命令一律干净冷启（零常驻 shell 池）；`ServerJob` 存进程全局 `OUTER_SERVER_JOB`；主进程严禁 `FreeConsole`/`AttachConsole`（优雅中断走 `__win32-console-break`）；关闭移交竞态由单锁 `TrackedHandles` 保护。
- 审计与诊断命令行经 `audit::redaction` 脱敏，所有异步审计必须经 `audit::spawn_audit_append` 先登记刷盘屏障再 spawn。
- 11 工具手写内联 Schema（SSOT 在 `src/shared/schemas.rs`，零 `$ref`/`$defs`/`anyOf`/`oneOf`/`outputSchema`，强制 `additionalProperties: false`，守住 `12,000 B / 24,000 B` 预算），支持 `--tools`/`--eager-tools`/`--read-only`/`--workspace`（默认统一插件包注册 5 个代码工具及 7 个执行/作业工具，4 个无状态诊断走 CLI）并在 `tools/call` 拦截隐藏工具；规范名 `AGYRS_BASH` 与 13 个 `AGYRS_SHELL_*` 设置（`SETTING_DESCRIPTIONS` 共 14 项）对称解析，严禁在 `#[serde(flatten)]` 上叠加 `#[serde(deny_unknown_fields)]`。

---

## 4. 分支、发布与本机插件同步

- 大改动一律在独立分支分步提交；合并回本地 `main` 前先打备份 tag（`backup/...`），正常合并（绝不强推），**绝不自动推送远端**，交付时提供清晰的回退命令。
- `Cargo.toml` 的 `[workspace.package].version` 必须与 `plugin/plugin.json` 严格一致；`AGENTS.md` 及所有插件规则/技能单文件必须远低于 `24,000 B`。
- 本机插件同步（校验版本、编译 Release、安全热替换、同步规则技能并跑冒烟）：
  - Windows：`pwsh -File scripts/sync-plugin.ps1`（加 `-SkipShell` 安装纯代码版）
  - macOS / Linux：`bash scripts/install-plugin.sh`
