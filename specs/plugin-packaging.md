# 模块规格：插件打包、配置模板与本机同步（`plugin/`、`scripts/`、`skills/`）

> 负责目录：`plugin/`、`scripts/sync-plugin.ps1`、`scripts/install-plugin.sh`、`scripts/verify-install.mjs`、`scripts/prefix-budget.mjs`、`skills/*/SKILL.md`、`.github/workflows/{ci,release}.yml`

## 1. 解决什么问题（Problem）

代码编过了并不等于插件能安全装到用户本机并正常生效：如果版本号脱节、Windows 上旧版常驻 MCP 进程锁住 `.exe` 导致覆盖失败、安装脚本误冲掉用户自定义的 `mcp_config.json`/`hooks.json`、带空格或特殊字符（如 `[`、`$`）的安装路径未正确转义，或配套规则与技能超过宿主 `24,000 B` 截断线，用户升级插件就会直接坏掉。本模块把“双引擎统一打包、模板渲染、跨平台安全安装与发布归档”的契约钉死。

## 2. 可量化达标标准（Success Metrics）

- **三方版本号 100% 对齐**：`Cargo.toml`（`[workspace.package].version`）、`plugin/plugin.json`（`version`）以及发布时的 Git Tag（`v<version>`）必须完全一致，不一致直接阻断同步与发版。
- **规则与技能轻量预算**：根目录 `AGENTS.md`、`plugin/rules/AGENTS.unix.md`、`plugin/rules/AGENTS.windows.md`、`plugin/rules/AGENTS.windows-code.md` 与 4 份 `skills/agyrs-*/SKILL.md` 单文件均须远低于 Antigravity 的 `24,000 B` 规则截断上限且为 UTF-8 无 BOM。
- **Windows 交付形态**：标签发布生成 Windows x86_64 ZIP 和 SHA-256 校验文件。插件有一个 `bin/agyrs.exe` 和一个 `mcpServers.agyrs` 注册项，默认 12 个工具、3 个 eager。Linux 与 macOS 的代码引擎继续从源码构建与安装。

## 3. 使用场景（User Stories）

- 用户从旧 Windows 插件升级时，已有代码和终端工具合到同一服务，自定义 Bash、只读限制和工具名单继续生效。
- Windows 上可用 `-SkipShell` 选择代码 profile。Linux 或 macOS 使用 `bash scripts/install-plugin.sh` 安装可移植代码引擎，沿用 `mcpServers.code` 和三份技能。
- 发布 Windows 插件前，用 `-Verify` 读取安装清单、检查指纹、按已装配置握手并列出可用工具。

## 4. 验收标准（Acceptance Criteria）

- **版本号与品牌名严格对齐门禁**：`Cargo.toml` 与 `plugin/plugin.json` 版本不一致或 `plugin.json` `name != "agyrs"` 时，单元测试、`scripts/check-hygiene.mjs`、CI、发版流程及两端同步脚本均立即报错退出；推送 `v*` 标签时还强制校验 `tag == v<version>`。
  - 挂钩测试与检查：`agyrs-mcp::contract_tests::plugin_bundle_templates_version_and_rule_budgets_stay_aligned`、`scripts/check-hygiene.mjs`、`.github/workflows/ci.yml`（`Verify Cargo.toml and plugin/plugin.json version alignment`）、`.github/workflows/release.yml`（`Resolve release tag and verify version alignment`）
- **Windows 单二进制安装与迁移**
  - 默认安装目录为 `~/.gemini/config/plugins/agyrs`。源码安装构建 `agyrs-app`。发行目录自动采用同级 `agyrs.exe`。`-BinaryPath` 可以指定产物，复制前核验其版本与所选工具。支持 `-SkipChecks`、`-DryRun`、相对安装目录及带空格、方括号、美元符号的路径。
  - 迁移合并旧 `code` 和 `shell` 条目，保留第三方注册、工具过滤、附加参数、用户环境及工具元数据。`AGYRS_BASH` 为首选变量，旧 `AGYRS_SHELL_BASH` 作为兼容别名。旧服务显式指定不同工作区时，在替换前报告冲突。
  - 默认 eager 为 `batch_search`、`apply_edits`、`exec`。四个诊断默认走 CLI，也可通过 `-ShellTools` 开启。显式 `-ShellEagerTools`、`-ShellBashPath` 或 `-SkipShell` 可以更新已有配置。Windows `-SkipShell`（`code` profile）安装专用路由规则 `plugin/rules/AGENTS.windows-code.md` 至 `rules/AGENTS.md`（不引导受限 profile 下禁用的内联或 CLI `verify`），并在合并模板环境时跳过 `AGYRS_SHELL_*` 变量以避免污染 code-only 配置（`verify-install.mjs --check-source` 在 Windows `code-only` 模式下同步对账 `AGENTS.windows-code.md`）。
  - 热替换通过在目标目录改名保留旧映像，复制失败恢复原程序。配置采用同目录临时文件原子替换，配置更新失败恢复原程序。迁移后移除旧 `agyrs-shell.exe`；占用中的旧映像暂存为 `*.old.*`，下次同步或 Windows `agyrs mcp` 启动时静默 best-effort 清理已解锁残留（挂钩测试 `agyrs-app::windows::tests::startup_cleanup_removes_only_unlocked_old_agyrs_binaries`）。
  - 插件默认配置模板（`plugin/mcp_config.template.json` 与 `plugin/mcp_config.unix.template.json`）默认启用 `--ipc`；其中 `plugin/mcp_config.template.json` 完整收口 5 项默认预算环境变量（`AGYRS_MAX_INLINE_BYTES` 与 4 项 `AGYRS_SHELL_*`），由 `sync-plugin.ps1` 在全新安装及 `-ForceTemplates` 时继承。升级保留既有统一 `mcp_config.json`（未传 `-ForceTemplates`）时，若缺失 `--ipc` 或启用终端但 `AGYRS_SHELL_DEFAULT_PREVIEW_BYTES` 缺失/仍为旧默认值 `4096`，输出醒目非破坏性 `NOTICE` 升级提示且绝不覆写磁盘配置。
  - 原地同步技能与资源，保留自定义规则与 hooks。内容清单记录版本、构建指纹、单二进制字节 SHA-256 和 LF 归一化的托管文件指纹。已安装产物需通过 `--version`、`--build-info` 和 `snapshot`。
  - 挂钩测试：`node tests/run-blackbox-stress.mjs`（`S11`，覆盖旧配置迁移、受限工具名单、代码 profile、路径转义、锁定映像热替换、内容指纹与失败恢复）。
- **macOS / Linux 原子安装与同步（`scripts/install-plugin.sh`）**：
  - 支持 `--plugin-dir`（默认 `~/.gemini/config/plugins/agyrs`，相对路径转绝对路径）、`--binary`（无 `Cargo.toml` 时自动探测同级 `agyrs`）、`--skip-checks`、`--skip-skills`、`--skip-rules`、`--force-templates`、`--force-rules`、`--dry-run`、`--verify` 及缺失选项值返回退出码 `2`；通过临时文件 + `chmod +x` + `mv -f` 原子替换二进制。
  - 首次渲染 `mcp_config.json` 与 `hooks.json` 正确转义空格/反斜杠/引号；同步 `skills/` 时自动排除 Windows 专属 `agyrs-shell`；安装 `plugin/rules/AGENTS.unix.md` 至 `rules/AGENTS.md` 并受 `.rules-sha256` 保护；完成后跑 `--version`/`--build-info` 与 `snapshot` 冒烟检查并写入同构 `.install-manifest.json`。
  - 挂钩测试：`node tests/run-blackbox-stress.mjs`（`S11`，`tests/s11-plugin-sync.mjs`，在 Linux/macOS CI 环境下自动执行）
- **双层内容指纹实测对账（`scripts/verify-install.mjs`）**：
  - 独立零依赖校验已装插件目录（`--plugin-dir`、`--mode auto|unified|code-only`、`--check-source`、`--strict-source`、`--json`）：核对 `.install-manifest.json` 与磁盘 LF 归一化 `managed_files`/`bundle_sha256`、核对二进制字节 SHA-256 并实跑 `--version`/`--build-info` ，并以安装参数检查 MCP 握手与 `tools/list`、放行 `rules_customized: true` 用户规则并预警残留 `.old.*` 锁文件；`--check-source` 同步对账仓库源码树与本地 Release 产物漂移。
  - 挂钩测试：`node tests/run-blackbox-stress.mjs`（`S11`，`tests/s11-plugin-sync.mjs`）
- **配置模板、工具名单、出口可达性与配套规则防漂移**：
  - Windows 模板 `plugin/mcp_config.template.json` 的公开工具与 `agyrs-app` 注册表一致，且其 `env` 包含全部 5 项默认环境变量。Unix 使用 `plugin/mcp_config.unix.template.json`；快照钩子命令为 `__AGYRS_BIN_CMD__ session-start`。
  - 根规则与技能保留 24,000 B 上限。Windows 统一路由对接 `mcpServers.agyrs`（Antigravity 运行时按 `<plugin>_<server>` 展开为 `agyrs_agyrs`），诊断 CLI 为 `agyrs file-locks`、`agyrs port-listeners` 等；Windows `-SkipShell` 专用规则 `plugin/rules/AGENTS.windows-code.md` 同样受 24,000 B / UTF-8 无 BOM 与禁用令牌校验。默认代码/终端单域 Schema 的既有约束仍通过自动测试。
  - Windows 配置挂钩测试：`agyrs-app::registry::tests::windows_plugin_template_matches_the_public_default_surface`。
  - 挂钩测试：`agyrs-mcp::contract_tests::plugin_bundle_templates_version_and_rule_budgets_stay_aligned`
- **Turn-0 前缀确定性与 Token 预算门禁（`scripts/prefix-budget.mjs`）**：对规则模板、全部 Skill YAML frontmatter、双次冷启 MCP `tools/list` 规范 JSON SHA-256（含零 stderr 校验）与双次冷启 `SessionStart` 静态前缀 SHA-256（含 Antigravity/Claude Code 双协议与静态先于 Git 顺序校验）建立统一预算红线，并在 `scripts/check.ps1` / `scripts/check.sh` 的 L3 E2E 中自动把关。
  - 挂钩检查：`node scripts/prefix-budget.mjs`

## 5. 明确不做什么（Non-Goals）

- **不强杀正在运行的宿主或其他会话进程**：Windows 同步脚本通过改名旧 `.exe` 实现安全替换，绝不暴力 `taskkill` 正在服务的进程。
- **不静默覆盖用户已定制的本机配置文件与规则**：升级按上述规则迁移已管理的 Windows MCP 条目，保留其他设置、已有 `hooks.json` 以及本地已修改的 `rules/AGENTS.md`（未修改的默认规则自动升级）。
- **不在仓库里硬编码任何个人绝对路径**：模板一律使用 `__AGYRS_BIN__` / `__AGYRS_BIN_CMD__` 占位符，由安装脚本在目标机器上按实际路径渲染。

## 6. 技术约束（Constraints）

- **零外部运行时依赖的脚本实现**：Windows 脚本仅依赖标准 PowerShell，macOS/Linux 脚本仅依赖标准 `bash`/`awk`/`sed`。
- **编码与权限规范**：渲染出的 JSON 配置文件必须为 UTF-8 无 BOM；Unix 打包物须确保二进制与 `scripts/install-plugin.sh` 具备可执行权限。
- **打包内容清单**：每份 Release 压缩包必须包含平台对应可执行文件、`LICENSE`、`README.md`、`README.zh-CN.md`、`CHANGELOG.md`、`SECURITY.md` 以及 `plugin/`、`skills/`、`scripts/` 目录。
