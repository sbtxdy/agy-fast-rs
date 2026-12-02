# 模块规格：插件打包、配置模板与本机同步（`plugin/`、`scripts/`、`skills/`）

> 本轮变更范围见[单二进制增量规格](changes/unified-single-binary.md)第 4 节第 1、12、13 项。

> 负责目录：`plugin/`、`scripts/sync-plugin.ps1`、`scripts/install-plugin.sh`、`scripts/verify-install.mjs`、`skills/*/SKILL.md`、`.github/workflows/{ci,release}.yml`

## 1. 解决什么问题（Problem）

代码编过了并不等于插件能安全装到用户本机并正常生效：如果版本号脱节、Windows 上旧版常驻 MCP 进程锁住 `.exe` 导致覆盖失败、安装脚本误冲掉用户自定义的 `mcp_config.json`/`hooks.json`、带空格或特殊字符（如 `[`、`$`）的安装路径未正确转义，或配套规则与技能超过宿主 `24,000 B` 截断线，用户升级插件就会直接坏掉。本模块把“双引擎统一打包、模板渲染、跨平台安全安装与发布归档”的契约钉死。

## 2. 可量化达标标准（Success Metrics）

- **三方版本号 100% 对齐**：`Cargo.toml`（`[workspace.package].version`）、`plugin/plugin.json`（`version`）以及发布时的 Git Tag（`v<version>`）必须完全一致，不一致直接阻断同步与发版。
- **规则与技能轻量预算**：根目录 `AGENTS.md`、`plugin/rules/AGENTS.unix.md`、`plugin/rules/AGENTS.windows.md` 与 4 份 `skills/agyrs-*/SKILL.md` 单文件均须远低于 Antigravity 的 `24,000 B` 规则截断上限且为 UTF-8 无 BOM。
- **跨平台 4 目标发布包完整性**：Release 流水线覆盖 `windows-x86_64`（`.zip`，内含 `agyrs.exe` 与 `agyrs-shell.exe`）、`linux-x86_64`（`.tar.gz`，内含 `agyrs`）、`macos-aarch64`（`.tar.gz`）、`macos-x86_64`（`.tar.gz`），附带 `SHA256SUMS.txt` 校验清单。

## 3. 使用场景（User Stories）

- 在 Windows 上安装或升级本机 `agyrs` 插件时，即使当前会话的旧版 `agyrs.exe` 或 `agyrs-shell.exe` 仍在运行并被系统锁住，运行 `pwsh -File scripts/sync-plugin.ps1` 也能一次完成双程序热替换、双 MCP 服务（`code` + `shell`）与 `SessionStart` 钩子模板渲染、4 份技能与 Windows 统一规则同步、以及双程序冒烟检查；也可传 `-SkipShell` 安装纯代码引擎版。
- 在 macOS 或 Linux 上首次安装或升级时，运行 `bash scripts/install-plugin.sh` 即可自动编译/安装 `agyrs`、渲染本机绝对路径到 `mcp_config.json` 与 `hooks.json`、同步 3 份跨平台技能（自动排除 Windows 专属 `agyrs-shell`）与 Unix 规则，支持 `--dry-run` 预演与 `--binary` 使用预编译文件。
- 打 `v*` 标签发版时，CI 自动校验版本一致、四平台打包并生成 SHA256 校验和发布到 GitHub Release。

## 4. 验收标准（Acceptance Criteria）

- **版本号与品牌名严格对齐门禁**：`Cargo.toml` 与 `plugin/plugin.json` 版本不一致或 `plugin.json` `name != "agyrs"` 时，单元测试、`scripts/check-hygiene.mjs`、CI、发版流程及两端同步脚本均立即报错退出；推送 `v*` 标签时还强制校验 `tag == v<version>`。
  - 挂钩测试与检查：`agyrs-mcp::contract_tests::plugin_bundle_templates_version_and_rule_budgets_stay_aligned`、`scripts/check-hygiene.mjs`、`.github/workflows/ci.yml`（`Verify Cargo.toml and plugin/plugin.json version alignment`）、`.github/workflows/release.yml`（`Resolve release tag and verify version alignment`）
- **Windows 统一双二进制安全热替换与同步（`scripts/sync-plugin.ps1`）**：
  - 默认目标目录为 `~/.gemini/config/plugins/agyrs`；默认先跑 `cargo clippy`、`cargo test` 与 `cargo build --release` 同时产出 `agyrs.exe` 与 `agyrs-shell.exe`（可用 `-SkipChecks` / `-BinaryPath` / `-ShellBinaryPath` / `-SkipShell` 定制；在无 `Cargo.toml` 的 Release 解压目录内自动探测同级 `agyrs.exe` 与 `agyrs-shell.exe`）；`-DryRun` 不修改任何磁盘文件；相对 `-PluginDir` 自动转为绝对路径；全链路使用 `-LiteralPath` 防 `[`/`]` 通配符故障，JSON 拼接采用索引切分保 `$&`/`$$` 字面量原样。
  - 目标 `agyrs.exe` / `agyrs-shell.exe` 存在时先改名为带时间戳与 PID 的 `*.old.<stamp>-<PID>` 再复制新文件，复制失败自动把旧备份移回原位；下次同步自动清理残留 `.old.*` 文件。
  - 首次安装按 UTF-8 无 BOM 渲染 `mcp_config.json`（`mcpServers.code` 替换 `__AGYRS_BIN__`，仅 `batch_search`/`apply_edits` 标记 `eager`；含 shell 时并写入 `mcpServers.shell` 及 `AGYRS_SHELL_*` 默认环境变量，默认 `--tools` 为 7 个有状态工具 `exec,exec_batch,log_read,job_start,job_wait,job_list,job_kill` 且 `--eager-tools` 为 `exec`，4 个无状态诊断工具改走 CLI 且仍可通过 `-ShellTools` 按需开启；非合法工具名在动盘前快速失败）和 `hooks.json`（替换 `__AGYRS_BIN_CMD__`，路径含空格自动加引号并做 JSON 转义）；升级默认保留已有用户配置，仅 `-ForceTemplates` 覆盖。
  - 同步 `plugin.json`、`assets/`、`LICENSE`、`skills/`（按目录内原地覆写避免触发宿主文件监听器共享锁，清理过期技能；`-SkipShell` 时排除 `agyrs-shell`）与 `rules/AGENTS.md`（双二进制用 `plugin/rules/AGENTS.windows.md`，纯代码版用 `plugin/rules/AGENTS.unix.md`；通过插件根目录 `.rules-sha256` 自动升级未改动默认规则、**默认保留用户自定义改动的规则文件**，仅 `-ForceRules` 覆盖）；最后对已安装程序跑 `agyrs --version`、`agyrs --build-info`、`agyrs snapshot` 及 `agyrs-shell --version`/`--build-info` 冒烟检查，并落盘双层内容指纹清单 `.install-manifest.json`（含二进制字节 SHA-256、编译期来源与跨平台 LF 归一化 `bundle_sha256`/`managed_files`）；支持 `-Verify` 免改盘核验已装插件。
  - 挂钩测试：`node tests/run-blackbox-stress.mjs`（`S11`，`tests/s11-plugin-sync.mjs`，含双二进制与 `-SkipShell` 模式、真实锁定进程热替换、空格/`[brackets]`/`$&`/`$$` 路径转义、自定义规则保留与 `-ForceRules` 覆盖、Release 预编译包免参探测、`verify-install.mjs` / `-Verify` 实测对账与篡改拦截、以及 `agyrs.exe` / `agyrs-shell.exe` 双复制失败回滚故障注入）
- **macOS / Linux 原子安装与同步（`scripts/install-plugin.sh`）**：
  - 支持 `--plugin-dir`（默认 `~/.gemini/config/plugins/agyrs`，相对路径转绝对路径）、`--binary`（无 `Cargo.toml` 时自动探测同级 `agyrs`）、`--skip-checks`、`--skip-skills`、`--skip-rules`、`--force-templates`、`--force-rules`、`--dry-run`、`--verify` 及缺失选项值返回退出码 `2`；通过临时文件 + `chmod +x` + `mv -f` 原子替换二进制。
  - 首次渲染 `mcp_config.json` 与 `hooks.json` 正确转义空格/反斜杠/引号；同步 `skills/` 时自动排除 Windows 专属 `agyrs-shell`；安装 `plugin/rules/AGENTS.unix.md` 至 `rules/AGENTS.md` 并受 `.rules-sha256` 保护；完成后跑 `--version`/`--build-info` 与 `snapshot` 冒烟检查并写入同构 `.install-manifest.json`。
  - 挂钩测试：`node tests/run-blackbox-stress.mjs`（`S11`，`tests/s11-plugin-sync.mjs`，在 Linux/macOS CI 环境下自动执行）
- **双层内容指纹实测对账（`scripts/verify-install.mjs`）**：
  - 独立零依赖校验已装插件目录（`--plugin-dir`、`--mode auto|unified|code-only`、`--check-source`、`--strict-source`、`--json`）：核对 `.install-manifest.json` 与磁盘 LF 归一化 `managed_files`/`bundle_sha256`、核对二进制字节 SHA-256 并实跑 `--version`/`--build-info` 与双引擎同源性（`version`/`git_sha`/`profile`）、放行 `rules_customized: true` 用户规则并预警残留 `.old.*` 锁文件；`--check-source` 同步对账仓库源码树与本地 Release 产物漂移。
  - 挂钩测试：`node tests/run-blackbox-stress.mjs`（`S11`，`tests/s11-plugin-sync.mjs`）
- **配置模板、工具名单、出口可达性与配套规则防漂移**：
  - `plugin/mcp_config.template.json` 注册的 `mcpServers.code` `--tools` 清单、`eager` 标记与 `AGYRS_MAX_INLINE_BYTES` 与 `crates/agyrs-mcp/src/tools.rs` 保持一致；`plugin/hooks.template.json` 指向 `agyrs-snapshot` / `__AGYRS_BIN_CMD__ session-start`。
  - 根目录 `AGENTS.md`、`plugin/rules/AGENTS.{unix,windows}.md` 与 4 份 `skills/agyrs-*/SKILL.md` 均低于 `24,000 B` 且 `AGENTS.windows.md` 包含 `agyrs_code`/`agyrs_shell`/`agyrs verify`/`file-locks`/`port-listeners` 且无任何旧品牌或退役参数残留；`scripts/check-hygiene.mjs` 额外守卫 `.sh` 的 macOS bash 3.2 `$VAR<非ASCII>` 陷阱、`.ps1` 非 ASCII 缺 UTF-8 BOM 陷阱、双二进制 `build.rs` 溯源环境变量、`agyrs-edits` 不指向默认隐藏 MCP 诊断工具以及 `sync-plugin.ps1` 默认 `-ShellTools` 与 `AGENTS.windows.md` 锁步；可选 `Stop` 交付门 `scripts/delivery-gate-hook.mjs` 默认关闭（仅 `AGYRS_DELIVERY_GATE=1` 启用）并采用动态反引号围栏包裹失败日志。
  - 挂钩测试：`agyrs-mcp::contract_tests::plugin_bundle_templates_version_and_rule_budgets_stay_aligned`、`node --test scripts/delivery-gate-hook.test.mjs`

## 5. 明确不做什么（Non-Goals）

- **不强杀正在运行的宿主或其他会话进程**：Windows 同步脚本通过改名旧 `.exe` 实现安全替换，绝不暴力 `taskkill` 正在服务的进程。
- **不静默覆盖用户已定制的本机配置文件与规则**：升级同步默认跳过已存在的 `mcp_config.json`、`hooks.json` 以及本地已修改的 `rules/AGENTS.md`（未修改的默认规则自动升级）。
- **不在仓库里硬编码任何个人绝对路径**：模板一律使用 `__AGYRS_BIN__` / `__AGYRS_BIN_CMD__` 占位符，由安装脚本在目标机器上按实际路径渲染。

## 6. 技术约束（Constraints）

- **零外部运行时依赖的脚本实现**：Windows 脚本仅依赖标准 PowerShell，macOS/Linux 脚本仅依赖标准 `bash`/`awk`/`sed`。
- **编码与权限规范**：渲染出的 JSON 配置文件必须为 UTF-8 无 BOM；Unix 打包物须确保二进制与 `scripts/install-plugin.sh` 具备可执行权限。
- **打包内容清单**：每份 Release 压缩包必须包含平台对应可执行文件、`LICENSE`、`README.md`、`README.zh-CN.md`、`CHANGELOG.md`、`SECURITY.md` 以及 `plugin/`、`skills/`、`scripts/` 目录。
