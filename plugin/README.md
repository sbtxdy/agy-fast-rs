# agy-fast Plugin Bundle

This directory holds the Antigravity plugin manifest (`plugin.json`), logo (`assets/logo.svg`), and path-independent config templates (`mcp_config.template.json`, `hooks.template.json`).

## Installing the Plugin

Run the platform installer from the repository root to compile `agy-fast`, render `mcp_config.json` / `hooks.json` with your local binary path, and sync `rules/` and `skills/` into `~/.gemini/config/plugins/agy-fast/`:

- **Windows (PowerShell)**:
  ```powershell
  pwsh -File scripts/sync-plugin.ps1
  ```
- **macOS / Linux**:
  ```bash
  bash scripts/install-plugin.sh
  ```

Existing `mcp_config.json` and `hooks.json` files are preserved on upgrades unless you pass `-ForceTemplates` (PowerShell) or `--force-templates` (Bash).

## Optional Windows Companion: Bundling `gitbash-mcp`

On Windows, `scripts/sync-plugin.ps1` can bundle a prebuilt slim `gitbash-mcp.exe` (Git Bash / PowerShell 7 / Python / WSL 2 shell & Windows diagnostics) into the same plugin:

```powershell
pwsh -File scripts/sync-plugin.ps1 `
  -GitbashBinaryPath "..\gitbash-mcp-rs\target\release\gitbash-mcp.exe" `
  -ForceTemplates -ForceRules
```

Optional flags: `-GitbashSkillPath <SKILL.md or dir>` (auto-detected from `assets/SKILL.md` when omitted), `-GitbashTools <csv>`, `-GitbashEagerTools <csv|none>` (default `exec,exec_batch,log_read`), and `-GitbashBashPath <bash.exe>`. Subsequent standalone `sync-plugin.ps1` upgrades preserve the bundled `bin/gitbash-mcp.exe`, `skills/gitbash-mcp/`, and unified `plugin/AGENTS.gitbash.md` rule source.

## Attribution

`agy-fast-rs` originated as a Rust rewrite and multi-round evolution of [INK-Q/agy-fast](https://github.com/INK-Q/agy-fast) (MIT License).
