<#
.SYNOPSIS
    Installs or syncs the `agy-fast` Antigravity plugin on Windows.

.DESCRIPTION
    Verifies workspace vs plugin.json version alignment, runs quality gates (unless
    -SkipChecks), builds release `agy-fast.exe` (or uses -BinaryPath), safely swaps
    the installed Windows binary even while an older MCP process holds a file lock,
    syncs `plugin.json`, `assets/`, `LICENSE`, `skills/`, and `rules/`, renders
    `mcp_config.json` and `hooks.json` from `plugin/*.template.json` on first install
    (preserving existing user configs unless -ForceTemplates), and runs smoke checks.
#>
[CmdletBinding()]
param(
    [string]$PluginDir = (Join-Path $env:USERPROFILE ".gemini\config\plugins\agy-fast"),
    [string]$BinaryPath = "",
    [switch]$SkipChecks,
    [switch]$SkipSkills,
    [switch]$SkipRules,
    [switch]$ForceTemplates,
    [switch]$DryRun
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$CargoTomlPath = Join-Path $RepoRoot "Cargo.toml"
$SourcePluginDir = Join-Path $RepoRoot "plugin"
$SourceManifestPath = Join-Path $SourcePluginDir "plugin.json"
$SourceAssetsDir = Join-Path $SourcePluginDir "assets"
$SourceMcpTemplate = Join-Path $SourcePluginDir "mcp_config.template.json"
$SourceHooksTemplate = Join-Path $SourcePluginDir "hooks.template.json"
$SourceLicensePath = Join-Path $RepoRoot "LICENSE"
$ReleaseExe = if ($BinaryPath) { (Resolve-Path -LiteralPath $BinaryPath).Path } else { Join-Path $RepoRoot "target\release\agy-fast.exe" }
$PluginBinDir = Join-Path $PluginDir "bin"
$TargetExe = Join-Path $PluginBinDir "agy-fast.exe"
$TargetManifestPath = Join-Path $PluginDir "plugin.json"
$TargetAssetsDir = Join-Path $PluginDir "assets"
$TargetMcpConfig = Join-Path $PluginDir "mcp_config.json"
$TargetHooksConfig = Join-Path $PluginDir "hooks.json"
$SourceSkillsDir = Join-Path $RepoRoot "skills"
$TargetSkillsDir = Join-Path $PluginDir "skills"
$SourceRulesDir = Join-Path $RepoRoot "rules"
$TargetRulesDir = Join-Path $PluginDir "rules"

function Invoke-Step {
    param(
        [string]$Label,
        [scriptblock]$Action
    )
    Write-Host "==> $Label" -ForegroundColor Cyan
    & $Action
    if ($LASTEXITCODE -ne 0) {
        throw "Step failed ($LASTEXITCODE): $Label"
    }
}

function ConvertTo-JsonStringContent {
    param([string]$Value)
    return $Value.Replace('\', '\\').Replace('"', '\"')
}

function Write-Utf8NoBom {
    param(
        [string]$Path,
        [string]$Content
    )
    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText($Path, $Content, $utf8NoBom)
}

Push-Location $RepoRoot
try {
    if (Test-Path -LiteralPath $CargoTomlPath) {
        $cargoRaw = Get-Content -LiteralPath $CargoTomlPath -Raw -Encoding UTF8
        $wsVerMatch = [regex]::Match($cargoRaw, '(?ms)\[workspace\.package\][^\[]*?^\s*version\s*=\s*"([^"]+)"')
        if (-not $wsVerMatch.Success) {
            throw "Could not parse [workspace.package] version from $CargoTomlPath"
        }
        $cargoVer = $wsVerMatch.Groups[1].Value

        if (Test-Path -LiteralPath $SourceManifestPath) {
            $srcManifest = Get-Content -LiteralPath $SourceManifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
            $srcVer = [string]$srcManifest.version
            if ($cargoVer -ne $srcVer) {
                throw "Version mismatch: Cargo.toml has '$cargoVer' but $SourceManifestPath has '$srcVer'. Align both before syncing."
            }
            Write-Host "==> Verified Cargo.toml & plugin/plugin.json version alignment ($cargoVer)" -ForegroundColor Cyan
        }
    }

    if (-not $BinaryPath) {
        if (-not $SkipChecks) {
            Invoke-Step "cargo clippy --workspace --all-targets -- -D warnings" {
                cargo clippy --workspace --all-targets -- -D warnings
            }
            Invoke-Step "cargo test --workspace" {
                cargo test --workspace
            }
        }

        Invoke-Step "cargo build --release" {
            cargo build --release
        }
    }

    if (-not (Test-Path -LiteralPath $ReleaseExe)) {
        throw "Expected release binary not found: $ReleaseExe"
    }

    if ($DryRun) {
        Write-Host "[DryRun] Would swap $ReleaseExe -> $TargetExe" -ForegroundColor Yellow
        Write-Host "[DryRun] Would sync plugin manifest/assets/LICENSE -> $PluginDir" -ForegroundColor Yellow
        if ($ForceTemplates -or -not (Test-Path -LiteralPath $TargetMcpConfig)) {
            Write-Host "[DryRun] Would render $SourceMcpTemplate -> $TargetMcpConfig" -ForegroundColor Yellow
        }
        if ($ForceTemplates -or -not (Test-Path -LiteralPath $TargetHooksConfig)) {
            Write-Host "[DryRun] Would render $SourceHooksTemplate -> $TargetHooksConfig" -ForegroundColor Yellow
        }
        if (-not $SkipSkills) {
            Write-Host "[DryRun] Would sync $SourceSkillsDir -> $TargetSkillsDir" -ForegroundColor Yellow
        }
        if (-not $SkipRules) {
            Write-Host "[DryRun] Would sync $SourceRulesDir -> $TargetRulesDir" -ForegroundColor Yellow
        }
        return
    }

    if (-not (Test-Path -LiteralPath $PluginBinDir)) {
        New-Item -ItemType Directory -Path $PluginBinDir -Force | Out-Null
    }

    # Best-effort cleanup of stale renamed binaries from prior swaps.
    Get-ChildItem -LiteralPath $PluginBinDir -Filter "agy-fast.exe.old.*" -ErrorAction SilentlyContinue | ForEach-Object {
        Remove-Item -LiteralPath $_.FullName -Force -ErrorAction SilentlyContinue
    }

    $backupExe = $null
    if (Test-Path -LiteralPath $TargetExe) {
        $stamp = Get-Date -Format "yyyyMMddHHmmss"
        $backupExe = Join-Path $PluginBinDir "agy-fast.exe.old.$stamp"
        Write-Host "==> Renaming active plugin binary -> $(Split-Path -Leaf $backupExe)" -ForegroundColor Cyan
        Move-Item -LiteralPath $TargetExe -Destination $backupExe -Force
    }

    try {
        Write-Host "==> Copying release binary -> $TargetExe" -ForegroundColor Cyan
        Copy-Item -LiteralPath $ReleaseExe -Destination $TargetExe -Force
    } catch {
        if ($backupExe -and (Test-Path -LiteralPath $backupExe) -and -not (Test-Path -LiteralPath $TargetExe)) {
            Move-Item -LiteralPath $backupExe -Destination $TargetExe -Force -ErrorAction SilentlyContinue
        }
        throw
    }

    if ($backupExe -and (Test-Path -LiteralPath $backupExe)) {
        Remove-Item -LiteralPath $backupExe -Force -ErrorAction SilentlyContinue
        if (Test-Path -LiteralPath $backupExe) {
            Write-Host "Note: previous binary is still held by a running process and will be cleaned on the next sync." -ForegroundColor DarkYellow
        }
    }

    if (Test-Path -LiteralPath $SourceManifestPath) {
        Copy-Item -LiteralPath $SourceManifestPath -Destination $TargetManifestPath -Force
    }
    if (Test-Path -LiteralPath $SourceLicensePath) {
        Copy-Item -LiteralPath $SourceLicensePath -Destination (Join-Path $PluginDir "LICENSE") -Force
    }
    if (Test-Path -LiteralPath $SourceAssetsDir) {
        if (-not (Test-Path -LiteralPath $TargetAssetsDir)) {
            New-Item -ItemType Directory -Path $TargetAssetsDir -Force | Out-Null
        }
        Copy-Item -Path (Join-Path $SourceAssetsDir "*") -Destination $TargetAssetsDir -Recurse -Force
    }

    $jsonBin = ConvertTo-JsonStringContent -Value $TargetExe
    $hookCmdBin = if ($TargetExe -match '\s') { "`"$TargetExe`"" } else { $TargetExe }
    $jsonHookBin = ConvertTo-JsonStringContent -Value $hookCmdBin

    if ((Test-Path -LiteralPath $SourceMcpTemplate) -and ($ForceTemplates -or -not (Test-Path -LiteralPath $TargetMcpConfig))) {
        Write-Host "==> Rendering mcp_config.json -> $TargetMcpConfig" -ForegroundColor Cyan
        $rendered = (Get-Content -LiteralPath $SourceMcpTemplate -Raw -Encoding UTF8).Replace("__AGY_FAST_BIN__", $jsonBin)
        Write-Utf8NoBom -Path $TargetMcpConfig -Content $rendered
    }
    if ((Test-Path -LiteralPath $SourceHooksTemplate) -and ($ForceTemplates -or -not (Test-Path -LiteralPath $TargetHooksConfig))) {
        Write-Host "==> Rendering hooks.json -> $TargetHooksConfig" -ForegroundColor Cyan
        $rendered = (Get-Content -LiteralPath $SourceHooksTemplate -Raw -Encoding UTF8).Replace("__AGY_FAST_BIN_CMD__", $jsonHookBin)
        Write-Utf8NoBom -Path $TargetHooksConfig -Content $rendered
    }

    if (-not $SkipSkills -and (Test-Path -LiteralPath $SourceSkillsDir)) {
        Write-Host "==> Syncing skills/ -> $TargetSkillsDir" -ForegroundColor Cyan
        if (-not (Test-Path -LiteralPath $TargetSkillsDir)) {
            New-Item -ItemType Directory -Path $TargetSkillsDir -Force | Out-Null
        }
        $sourceSkillNames = @{}
        Get-ChildItem -LiteralPath $SourceSkillsDir -Directory | ForEach-Object {
            $sourceSkillNames[$_.Name] = $true
            $destSkill = Join-Path $TargetSkillsDir $_.Name
            if (Test-Path -LiteralPath $destSkill) {
                Remove-Item -LiteralPath $destSkill -Recurse -Force
            }
            Copy-Item -LiteralPath $_.FullName -Destination $destSkill -Recurse -Force
        }
        Get-ChildItem -LiteralPath $TargetSkillsDir -Directory | ForEach-Object {
            if (-not $sourceSkillNames.ContainsKey($_.Name)) {
                Write-Host "    Removing stale skill: $($_.Name)" -ForegroundColor DarkYellow
                Remove-Item -LiteralPath $_.FullName -Recurse -Force
            }
        }
    }

    if (-not $SkipRules -and (Test-Path -LiteralPath $SourceRulesDir)) {
        Write-Host "==> Syncing rules/ -> $TargetRulesDir" -ForegroundColor Cyan
        if (-not (Test-Path -LiteralPath $TargetRulesDir)) {
            New-Item -ItemType Directory -Path $TargetRulesDir -Force | Out-Null
        }
        $sourceRuleNames = @{}
        Get-ChildItem -LiteralPath $SourceRulesDir | ForEach-Object {
            $sourceRuleNames[$_.Name] = $true
            $destRule = Join-Path $TargetRulesDir $_.Name
            if (Test-Path -LiteralPath $destRule) {
                Remove-Item -LiteralPath $destRule -Recurse -Force
            }
            Copy-Item -LiteralPath $_.FullName -Destination $destRule -Recurse -Force
        }
        Get-ChildItem -LiteralPath $TargetRulesDir | ForEach-Object {
            if (-not $sourceRuleNames.ContainsKey($_.Name)) {
                Write-Host "    Removing stale rule entry: $($_.Name)" -ForegroundColor DarkYellow
                Remove-Item -LiteralPath $_.FullName -Recurse -Force
            }
        }
    }

    Write-Host "==> Running smoke checks against installed binary" -ForegroundColor Cyan
    $ver = & $TargetExe --version
    if ($LASTEXITCODE -ne 0) {
        throw "Smoke check failed: --version exited with $LASTEXITCODE"
    }
    Write-Host "    $ver" -ForegroundColor Green

    $null = & $TargetExe snapshot $RepoRoot --max-bytes 1200
    if ($LASTEXITCODE -ne 0) {
        throw "Smoke check failed: snapshot exited with $LASTEXITCODE"
    }

    Write-Host "Plugin sync completed cleanly." -ForegroundColor Green
} finally {
    Pop-Location
}
