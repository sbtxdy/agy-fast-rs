# Windows 单二进制验收记录

## 范围与平台

Windows 插件使用一个 `agyrs.exe` 和一个 `agyrs` MCP 服务。版本标签仅构建 Windows 插件包，代码引擎继续在 Linux 和 macOS 构建、测试和使用。原有 CLI 子命令、编辑事务回滚和日志分页沿用基准规格。

| 旧 MCP 名 | 新 MCP 名 | 工具名 |
| --- | --- | --- |
| `agyrs_code_<工具名>` | `agyrs_<工具名>` | `batch_search`、`apply_edits`、`quick_outline`、`diff_impact`、`dep_graph` |
| `agyrs_shell_<工具名>` | `agyrs_<工具名>` | `exec`、`exec_batch`、`log_read`、`job_start`、`job_wait`、`job_list`、`job_kill` |
| `agyrs_shell_<诊断名>` | `agyrs_<诊断名>` | `doctor`、`wsl_doctor`、`port_listeners`、`file_locks`（显式启用） |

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
