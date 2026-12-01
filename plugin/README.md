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

## Attribution

`agy-fast-rs` originated as a Rust rewrite and multi-round evolution of [INK-Q/agy-fast](https://github.com/INK-Q/agy-fast) (MIT License).
