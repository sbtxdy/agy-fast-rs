# Windows 单二进制验收记录

## 范围与平台

Windows 插件使用一个 `agyrs.exe` 和一个 `mcpServers.agyrs` 配置项（Antigravity 运行时按 `<plugin>_<server>` 命名空间将其展开为 `agyrs_agyrs`）。版本标签仅构建 Windows 插件包，代码引擎继续在 Linux 和 macOS 构建、测试和使用。原有 CLI 子命令、编辑事务回滚和日志分页沿用基准规格。

| 旧宿主 MCP 名 | 新宿主 MCP 名（`mcpServers.agyrs`） | 工具名 |
| --- | --- | --- |
| `agyrs_code_<工具名>` | `agyrs_agyrs_<工具名>` | `batch_search`、`apply_edits`、`quick_outline`、`diff_impact`、`dep_graph` |
| `agyrs_shell_<工具名>` | `agyrs_agyrs_<工具名>` | `exec`、`exec_batch`、`log_read`、`job_start`、`job_wait`、`job_list`、`job_kill` |
| `agyrs_shell_<诊断名>` | `agyrs_agyrs_<诊断名>` | `doctor`、`wsl_doctor`、`port_listeners`、`file_locks`（显式启用） |

## 融合前基线

2026-12-03，Windows x86_64 Release 构建 `770019c0a209`。两个文件合计 41,000,448 B。两个列表合计 19,306 B。默认 12 工具的字节数在融合后实测，本轮保留完整定义。

| 项目 | 代码引擎 | 终端引擎 |
| --- | ---: | ---: |
| 二进制大小 | 32,364,544 B | 8,635,904 B |
| 已安装默认工具数 | 5 | 7 |
| `tools/list` 响应 | 5,674 B | 13,632 B |
| `--version` p50 | 4.72 ms | — |
| `session-start` p50 | 38.46 ms | — |

列表按协议 `2025-11-25` 初始化，测量 ID 为 2 的 NDJSON 响应的 UTF-8 字节数，排除帧换行。启动耗时从创建子进程前计至退出与读取输出结束，预热 1 次后取 20 次的中位数。`session-start` 使用仓库根目录作为 `cwd`。

## 融合产物

同一台 Windows 机器、同一仓库、同样的热启动取样方法。以下为合入前的 Release 实测。

| 项目 | 融合产物 | 验收依据 |
| --- | ---: | --- |
| 默认 MCP 工具 | 12 个，3 个 eager | 可选工具共 16 个。默认 eager 为 `batch_search`、`apply_edits` 和 `exec` |
| `tools/list` | 19,337 B | 比原两服务合计增加 31 B，保留原工具的参数、说明和注解 |
| `agyrs.exe` | 40,646,144 B | 比原两程序合计少 354,304 B |
| `--version` p50 | 7.55 ms | 目标 <20 ms |
| `session-start` p50 | 38.48 ms | 目标 <50 ms |

在仓库根目录对一次真实 `session-start` 设置 `GIT_TRACE2_EVENT`，快照包含最近提交，Git 子进程只出现 `status`。提交记录从仓库对象库读取；对象库无法读取时才回退到 `git log`。

## 验证范围

- Windows 使用 `pwsh -File scripts/check.ps1 l3 -WithE2e`。真实统一程序通过代码引擎 S1–S12、终端 17 项和跨引擎 7 项黑盒，覆盖日志逐页校验、单次启动审计、权限、超时、回滚、占用者 PID 和作业回收。
- 在独立临时目录先安装旧版并配置 Bash 和工具过滤，再用新安装脚本升级。`verify-install.mjs` 用安装参数实际握手并列工具。`agy plugin validate --strict --json` 识别出 1 个 MCP 服务、1 个钩子、1 份规则和 4 个技能，0 项发现。
- Linux 在 WSL2 的 ext4 文件系统运行全仓 Clippy 与测试。macOS arm64 在 Linux 上交叉检查全部 targets 并编译 Rust 库和两个 Windows 专用程序的空入口；原生 CLI 链接与运行依赖 macOS SDK，由三平台 CI 的 macOS 任务覆盖。
