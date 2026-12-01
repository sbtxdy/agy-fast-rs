<#
.SYNOPSIS
    Installs or syncs the `agy-fast` Antigravity plugin on Windows.

.DESCRIPTION
    Verifies workspace vs plugin.json version alignment, runs quality gates (unless
    -SkipChecks), builds release `agy-fast.exe` (or uses -BinaryPath, or auto-detects
    a sibling `agy-fast.exe` in a prebuilt release archive without `Cargo.toml`),
    safely swaps the installed Windows binary even while an older MCP process holds
    a file lock, syncs `plugin.json`, `assets/`, `LICENSE`, `skills/`, and `rules/`
    (preserving locally customized rules via `.rules-sha256` unless -ForceRules),
    renders `mcp_config.json` and `hooks.json` from `plugin/*.template.json` on first
    install (preserving existing user configs unless -ForceTemplates), and runs smoke checks.
#>
[CmdletBinding()]
param(
    [string]$PluginDir = (Join-Path $env:USERPROFILE ".gemini\config\plugins\agy-fast"),
    [string]$BinaryPath = "",
    [switch]$SkipChecks,
    [switch]$SkipSkills,
    [switch]$SkipRules,
    [switch]$ForceTemplates,
    [switch]$ForceRules,
    [switch]$DryRun
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

function Resolve-CallerAbsolutePath {
    param(
        [string]$InputPath,
        [string]$BaseDir
    )
    if ([System.IO.Path]::IsPathRooted($InputPath)) {
        return [System.IO.Path]::GetFullPath($InputPath)
    }
    return [System.IO.Path]::GetFullPath((Join-Path $BaseDir $InputPath))
}

$CallerCwd = (Get-Location).ProviderPath
$PluginDir = Resolve-CallerAbsolutePath -InputPath $PluginDir -BaseDir $CallerCwd
if ($BinaryPath) {
    $BinaryPath = Resolve-CallerAbsolutePath -InputPath $BinaryPath -BaseDir $CallerCwd
}

$RepoRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot "..")).Path
$CargoTomlPath = Join-Path $RepoRoot "Cargo.toml"
$SourcePluginDir = Join-Path $RepoRoot "plugin"
$SourceManifestPath = Join-Path $SourcePluginDir "plugin.json"
$SourceAssetsDir = Join-Path $SourcePluginDir "assets"
$SourceMcpTemplate = Join-Path $SourcePluginDir "mcp_config.template.json"
$SourceHooksTemplate = Join-Path $SourcePluginDir "hooks.template.json"
$SourceLicensePath = Join-Path $RepoRoot "LICENSE"
$SiblingReleaseExe = Join-Path $RepoRoot "agy-fast.exe"
$AutoDetectedSiblingBinary = $false
if ($BinaryPath) {
    $ReleaseExe = $BinaryPath
} elseif (-not (Test-Path -LiteralPath $CargoTomlPath) -and (Test-Path -LiteralPath $SiblingReleaseExe -PathType Leaf)) {
    $ReleaseExe = $SiblingReleaseExe
    $AutoDetectedSiblingBinary = $true
} else {
    $ReleaseExe = Join-Path $RepoRoot "target\release\agy-fast.exe"
}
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
$TargetRulesManifest = Join-Path $PluginDir ".rules-sha256"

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

function Get-FileSha256Hex {
    param([string]$Path)
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

function Read-RulesHashManifest {
    param([string]$Path)
    $hashes = @{}
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        return $hashes
    }
    foreach ($line in @(Get-Content -LiteralPath $Path -Encoding UTF8)) {
        if ([string]::IsNullOrWhiteSpace($line)) {
            continue
        }
        $m = [regex]::Match($line, '^([0-9a-fA-F]{64})\s+(.+)$')
        if ($m.Success) {
            $hashes[$m.Groups[2].Value] = $m.Groups[1].Value.ToLowerInvariant()
        }
    }
    return $hashes
}

function Write-RulesHashManifest {
    param(
        [string]$Path,
        [hashtable]$Hashes
    )
    $lines = @()
    foreach ($name in @($Hashes.Keys | Sort-Object)) {
        $lines += "$($Hashes[$name])  $name"
    }
    $content = if ($lines.Count -gt 0) { ($lines -join "`n") + "`n" } else { "" }
    Write-Utf8NoBom -Path $Path -Content $content
}

Push-Location -LiteralPath $RepoRoot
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

    if ($AutoDetectedSiblingBinary) {
        Write-Host "==> Auto-detected prebuilt binary: $ReleaseExe" -ForegroundColor Cyan
    } elseif (-not $BinaryPath) {
        if (-not (Test-Path -LiteralPath $CargoTomlPath)) {
            throw "Neither Cargo.toml nor prebuilt sibling binary ($SiblingReleaseExe) was found in $RepoRoot. Pass -BinaryPath explicitly."
        }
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

    if (-not (Test-Path -LiteralPath $ReleaseExe -PathType Leaf)) {
        throw "Expected release binary not found: $ReleaseExe"
    }

    if ($DryRun) {
        if ($AutoDetectedSiblingBinary) {
            Write-Host "[DryRun] Auto-detected prebuilt sibling binary: $ReleaseExe" -ForegroundColor Yellow
        }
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
            if ($ForceRules) {
                Write-Host "[DryRun] Would sync $SourceRulesDir -> $TargetRulesDir (forcing overwrite of customized rules)" -ForegroundColor Yellow
            } else {
                Write-Host "[DryRun] Would sync $SourceRulesDir -> $TargetRulesDir (preserving customized rules via .rules-sha256)" -ForegroundColor Yellow
            }
        }
        return
    }

    [System.IO.Directory]::CreateDirectory($PluginBinDir) | Out-Null

    # Best-effort cleanup of stale renamed binaries from prior swaps.
    Get-ChildItem -LiteralPath $PluginBinDir -Filter "agy-fast.exe.old.*" -ErrorAction SilentlyContinue | ForEach-Object {
        Remove-Item -LiteralPath $_.FullName -Force -ErrorAction SilentlyContinue
    }

    $backupExe = $null
    if (Test-Path -LiteralPath $TargetExe) {
        $stamp = "$(Get-Date -Format 'yyyyMMddHHmmssfff')-$PID"
        $backupExe = Join-Path $PluginBinDir "agy-fast.exe.old.$stamp"
        Write-Host "==> Renaming active plugin binary -> $(Split-Path -Leaf $backupExe)" -ForegroundColor Cyan
        Move-Item -LiteralPath $TargetExe -Destination $backupExe -Force
    }

    try {
        Write-Host "==> Copying release binary -> $TargetExe" -ForegroundColor Cyan
        Copy-Item -LiteralPath $ReleaseExe -Destination $TargetExe -Force
    } catch {
        if ($backupExe -and (Test-Path -LiteralPath $backupExe)) {
            if (Test-Path -LiteralPath $TargetExe) {
                Remove-Item -LiteralPath $TargetExe -Force -ErrorAction SilentlyContinue
            }
            if (-not (Test-Path -LiteralPath $TargetExe)) {
                Move-Item -LiteralPath $backupExe -Destination $TargetExe -Force -ErrorAction SilentlyContinue
            }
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
        [System.IO.Directory]::CreateDirectory($TargetAssetsDir) | Out-Null
        Get-ChildItem -LiteralPath $SourceAssetsDir | ForEach-Object {
            $destAsset = Join-Path $TargetAssetsDir $_.Name
            if ($_.PSIsContainer -and (Test-Path -LiteralPath $destAsset)) {
                Remove-Item -LiteralPath $destAsset -Recurse -Force
            }
            Copy-Item -LiteralPath $_.FullName -Destination $destAsset -Recurse -Force
        }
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
        [System.IO.Directory]::CreateDirectory($TargetSkillsDir) | Out-Null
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
        [System.IO.Directory]::CreateDirectory($TargetRulesDir) | Out-Null
        $oldHashes = Read-RulesHashManifest -Path $TargetRulesManifest
        $newHashes = @{}
        $sourceRuleNames = @{}
        Get-ChildItem -LiteralPath $SourceRulesDir | ForEach-Object {
            $name = $_.Name
            $sourceRuleNames[$name] = $true
            $destRule = Join-Path $TargetRulesDir $name
            if ($_.PSIsContainer) {
                if (Test-Path -LiteralPath $destRule) {
                    Remove-Item -LiteralPath $destRule -Recurse -Force
                }
                Copy-Item -LiteralPath $_.FullName -Destination $destRule -Recurse -Force
                return
            }

            $srcHash = Get-FileSha256Hex -Path $_.FullName
            if (-not (Test-Path -LiteralPath $destRule)) {
                Copy-Item -LiteralPath $_.FullName -Destination $destRule -Force
                $newHashes[$name] = $srcHash
            } elseif (Test-Path -LiteralPath $destRule -PathType Container) {
                Remove-Item -LiteralPath $destRule -Recurse -Force
                Copy-Item -LiteralPath $_.FullName -Destination $destRule -Force
                $newHashes[$name] = $srcHash
            } else {
                $dstHash = Get-FileSha256Hex -Path $destRule
                if ($dstHash -eq $srcHash) {
                    $newHashes[$name] = $srcHash
                } elseif ($ForceRules) {
                    Write-Host "    Overwriting rule (-ForceRules): $name" -ForegroundColor DarkYellow
                    Copy-Item -LiteralPath $_.FullName -Destination $destRule -Force
                    $newHashes[$name] = $srcHash
                } elseif ($oldHashes.ContainsKey($name) -and $oldHashes[$name] -eq $dstHash) {
                    Write-Host "    Upgrading unmodified default rule: $name" -ForegroundColor Cyan
                    Copy-Item -LiteralPath $_.FullName -Destination $destRule -Force
                    $newHashes[$name] = $srcHash
                } else {
                    Write-Host "    Preserving customized rule: $name (pass -ForceRules to overwrite)" -ForegroundColor Yellow
                    if ($oldHashes.ContainsKey($name)) {
                        $newHashes[$name] = $oldHashes[$name]
                    }
                }
            }
        }
        Get-ChildItem -LiteralPath $TargetRulesDir | ForEach-Object {
            if (-not $sourceRuleNames.ContainsKey($_.Name)) {
                Write-Host "    Removing stale rule entry: $($_.Name)" -ForegroundColor DarkYellow
                Remove-Item -LiteralPath $_.FullName -Recurse -Force
            }
        }
        Write-RulesHashManifest -Path $TargetRulesManifest -Hashes $newHashes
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
