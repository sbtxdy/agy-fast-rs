# 模块规格：插件打包、配置模板与本机同步（`plugin/`、`scripts/`、`rules/`、`skills/`）

> 状态：现状基准（v0.4.1，含 Windows 可选 `gitbash-mcp` 双二进制合装）
> 负责目录：`plugin/`、`scripts/sync-plugin.ps1`、`scripts/install-plugin.sh`、`rules/AGENTS.md`、`skills/*/SKILL.md`、`.github/workflows/{ci,release}.yml`

## 1. 解决什么问题（Problem）

代码编过了并不等于插件能安全装到用户本机并正常生效：如果版本号脱节、Windows 上旧版常驻 MCP 进程锁住 `.exe` 导致覆盖失败、安装脚本误冲掉用户自定义的 `mcp_config.json`/`hooks.json`、带空格的安装路径未做 JSON 转义、或配套规则与技能超过宿主 `24,000 B` 截断线，用户升级插件就会直接坏掉。本模块把“打包、模板渲染、跨平台安全安装与发布归档”的契约钉死。

## 2. 可量化达标标准（Success Metrics）

- **三方版本号 100% 对齐**：`Cargo.toml`（`[workspace.package].version`）、`plugin/plugin.json`（`version`）以及发布时的 Git Tag（`v<version>`）必须完全一致，不一致直接阻断同步与发版。
- **规则与技能轻量预算**：`rules/AGENTS.md`、`plugin/AGENTS.gitbash.md`（Windows 双二进制合并规则）与 3 份 `skills/*/SKILL.md` 单文件均须远低于 Antigravity 的 `24,000 B` 规则截断上限。
- **跨平台 4 目标发布包完整性**：Release 流水线覆盖 `windows-x86_64`（`.zip`）、`linux-x86_64`（`.tar.gz`）、`macos-aarch64`（`.tar.gz`）、`macos-x86_64`（`.tar.gz`），附带 `SHA256SUMS.txt` 校验清单。

## 3. 使用场景（User Stories）

- 在 Windows 上升级本机插件时，即使当前会话的旧版 `agy-fast.exe` 或 `gitbash-mcp.exe` 仍在运行并被系统锁住，运行 `pwsh -File scripts/sync-plugin.ps1` 也能无痛热替换新程序、同步规则与技能并保留我的自定义配置。
- 在 Windows 上将独立精简版 `gitbash-mcp.exe` 与 `agy-fast.exe` 整合成二合一插件时，只需传入 `-GitbashBinaryPath <路径>`（可选 `-GitbashSkillPath`、`-GitbashTools`、`-GitbashEagerTools`、`-GitbashBashPath`），即可在同一个插件内完成双程序热替换、双 MCP 服务模板渲染、`gitbash-mcp` 技能同步、统一路由规则落盘与双程序冒烟检查；后续单独升级 `agy-fast` 时也不会误删已合装的 `gitbash-mcp` 技能或覆盖双程序规则源。
- 在 macOS 或 Linux 上首次安装或升级时，运行 `bash scripts/install-plugin.sh` 即可自动渲染本机绝对路径到 `mcp_config.json` 与 `hooks.json`，支持 `--dry-run` 预演与 `--binary` 使用预编译文件。
- 打 `v*` 标签发版时，CI 自动校验版本一致、四平台打包并生成 SHA256 校验和发布到 GitHub Release。

## 4. 验收标准（Acceptance Criteria）

- **版本号严格对齐门禁**：`Cargo.toml` 与 `plugin/plugin.json` 版本不一致时，单元测试、CI、发版流程及两端同步脚本均立即报错退出；推送 `v*` 标签时还强制校验 `tag == v<version>`。
  - 挂钩测试与检查：`agy-mcp::contract_tests::plugin_bundle_templates_version_and_rule_budgets_stay_aligned`、`.github/workflows/ci.yml`（`Verify Cargo.toml and plugin/plugin.json version alignment`）、`.github/workflows/release.yml`（`Resolve release tag and verify version alignment`）
- **Windows 安全热替换与同步（`scripts/sync-plugin.ps1`）**：
  - 默认先跑 `cargo clippy`、`cargo test` 与 `cargo build --release`（可用 `-SkipChecks` / `-BinaryPath` 跳过或复用预编译件；在无 `Cargo.toml` 的 Release 解压目录内自动探测同级 `agy-fast.exe`）；`-DryRun` 不修改任何磁盘文件；自定义相对 `-PluginDir` 自动转为绝对路径；全链路使用 `-LiteralPath` 防 `[`/`]` 通配符故障。
  - 目标 `agy-fast.exe` 存在时先改名为带时间戳的 `agy-fast.exe.old.<stamp>` 再复制新文件，复制失败自动把旧备份移回原位；下次同步自动清理残留 `.old.*` 文件。
  - 首次安装按 UTF-8 无 BOM 渲染 `mcp_config.json`（替换 `__AGY_FAST_BIN__`）和 `hooks.json`（替换 `__AGY_FAST_BIN_CMD__`，路径含空格自动加引号并做 JSON 转义）；升级时默认保留已有用户配置，仅 `-ForceTemplates` 覆盖。
  - 同步 `plugin.json`、`assets/`、`LICENSE`、`skills/` 与 `rules/`（对已存在的资源/技能目录采用目录内原地覆写 + 清理过期子项，避免删除正被宿主文件监听器打开句柄的目录触发 Windows 共享锁错误），并清理目标目录下源仓库已删除的过期技能/规则条目；对 `rules/` 记录已同步校验和（存放在插件根目录 `.rules-sha256` 避免被宿主当规则加载），升级时自动更新未改动的默认规则、**默认保留用户自定义改动的规则文件**（仅 `-ForceRules` 覆盖）；最后对已安装程序跑 `--version` 与 `snapshot` 冒烟检查。
  - **可选 Windows 双二进制伴随合装（`-GitbashBinaryPath`）**：
    - 未传 `-GitbashBinaryPath` 且无同级 `gitbash-mcp.exe`、目标插件也未安装 `bin/gitbash-mcp.exe` 时，行为与单程序版 100% 一致。
    - 传入 `-GitbashBinaryPath`（或在无 `Cargo.toml` 的解压目录内探测到同级 `gitbash-mcp.exe`）时，复用同一套 `.old.<stamp>-<PID>` 重命名热替换 + 复制失败回滚机制安装 `bin/gitbash-mcp.exe`；自动解析或按 `-GitbashSkillPath` 同步 `skills/gitbash-mcp/SKILL.md`；渲染 `mcp_config.json` 时同时写入 `mcpServers.fast` 与 `mcpServers.gitbash`（对齐 `--tools` / `--eager-tools` 与 Antigravity `tools.<name>.eager` 标记及默认环境变量，未传 `-ForceTemplates` 时依然保留已有用户 `mcp_config.json`）；安装后的 `plugin.json` 描述如实标明附带 Windows `gitbash-mcp`；默认规则源切换为 `plugin/AGENTS.gitbash.md`（仍受 `.rules-sha256` 自定义保护）；并对 `bin/gitbash-mcp.exe --version` 执行冒烟校验。
    - 当目标插件已存在 `bin/gitbash-mcp.exe` 时，后续不传 `-GitbashBinaryPath` 单独升级 `agy-fast.exe` 也不会误删 `skills/gitbash-mcp/`，并继续保持双程序描述与 `plugin/AGENTS.gitbash.md` 默认规则源。
  - 挂钩测试：`node tests/run-blackbox-stress.mjs`（`S11`，`tests/s11-plugin-sync.mjs`，含真实锁定进程热替换、含空格路径转义、自定义规则保留与 `-ForceRules` 覆盖、Release 预编译包免参探测、复制失败恢复旧备份故障注入，以及 Windows 双二进制合装/锁定热替换/后续单升级保技能测试）
- **macOS / Linux 原子安装与同步（`scripts/install-plugin.sh`）**：
  - 支持 `--plugin-dir`（相对路径自动转绝对路径）、`--binary`（无 `Cargo.toml` 时自动探测同级 `agy-fast`）、`--skip-checks`、`--skip-skills`、`--skip-rules`、`--force-templates`、`--force-rules`、`--dry-run` 及缺失选项值友好报错；通过临时文件 + `chmod +x` + `mv -f` 原子替换二进制。
  - 首次渲染 `mcp_config.json` 与 `hooks.json` 时正确转义空格路径与反斜杠/引号，升级默认保留用户自定义配置与定制规则（仅 `--force-templates`/`--force-rules` 覆盖）；完成后跑 `--version` 与 `snapshot` 冒烟检查。
  - 挂钩测试：`node tests/run-blackbox-stress.mjs`（`S11`，`tests/s11-plugin-sync.mjs`，在 Linux/macOS CI 环境下自动执行）
- **配置模板、工具名单与配套规则防漂移**：
  - `plugin/mcp_config.template.json` 注册的 `--tools` 清单（`batch_search,apply_edits,quick_outline,diff_impact,dep_graph`）和 `eager` 标记与 `crates/agy-mcp/src/tools.rs` 保持一致；`plugin/hooks.template.json` 配置有效且指向 `session-start`（5 秒超时）。
  - `rules/AGENTS.md`、`plugin/AGENTS.gitbash.md` 与 `skills/{agy-fast-recon,agy-fast-atomic-refactor,agy-fast-cli}/SKILL.md` 内容与实际工具参数一致且单文件低于 `24,000 B`（`plugin/AGENTS.gitbash.md` 不得残留已移除的 `compact_mode`/`request_status`/`request_id` 参数）。
  - 挂钩测试：`agy-mcp::contract_tests::plugin_bundle_templates_version_and_rule_budgets_stay_aligned`

## 5. 明确不做什么（Non-Goals）

- **不强杀正在运行的宿主或其他会话进程**：Windows 同步脚本通过改名旧 `.exe` 实现安全替换，绝不暴力 `taskkill` 正在服务的进程。
- **不静默覆盖用户已定制的本机配置文件与规则**：升级同步默认跳过已存在的 `mcp_config.json`、`hooks.json` 以及本地已修改的 `rules/` 文件（未修改的默认规则正常自动升级），防止冲掉用户自定义环境变量、参数或工具路由规则。
- **不在仓库里硬编码任何个人绝对路径**：模板一律使用 `__AGY_FAST_BIN__` / `__AGY_FAST_BIN_CMD__` 占位符，由安装脚本在目标机器上按实际路径渲染。

## 6. 技术约束（Constraints）

- **零外部运行时依赖的脚本实现**：Windows 脚本仅依赖标准 PowerShell，macOS/Linux 脚本仅依赖标准 `bash`/`awk`/`sed`，不要求用户预装额外脚本包。
- **编码与权限规范**：渲染出的 JSON 配置文件必须为 UTF-8 无 BOM；Unix 打包物须确保二进制与 `scripts/install-plugin.sh` 具备可执行权限。
- **打包内容清单**：每份 Release 压缩包必须包含可执行文件、`LICENSE`、`README.md`、`README.zh-CN.md`、`CHANGELOG.md` 以及 `plugin/`、`rules/`、`skills/`、`scripts/` 目录。
