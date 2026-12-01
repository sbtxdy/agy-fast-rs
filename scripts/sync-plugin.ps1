<#
.SYNOPSIS
    Installs or syncs the `agy-fast` Antigravity plugin on Windows (with optional
    bundled `gitbash-mcp.exe` Windows shell & diagnostics companion).

.DESCRIPTION
    Verifies workspace vs plugin.json version alignment, runs quality gates (unless
    -SkipChecks), builds release `agy-fast.exe` (or uses -BinaryPath, or auto-detects
    a sibling `agy-fast.exe` in a prebuilt release archive without `Cargo.toml`),
    safely swaps installed Windows binaries even while older MCP processes hold file
    locks, syncs `plugin.json`, `assets/`, `LICENSE`, `skills/`, and `rules/`
    (preserving locally customized rules via `.rules-sha256` unless -ForceRules),
    renders `mcp_config.json` and `hooks.json` from `plugin/*.template.json` on first
    install (preserving existing user configs unless -ForceTemplates), and runs smoke checks.

    Pass -GitbashBinaryPath to bundle slimmed-down `gitbash-mcp.exe` into the same
    plugin (`bin/gitbash-mcp.exe`, `mcpServers.gitbash`, `skills/gitbash-mcp/`, and
    `plugin/AGENTS.gitbash.md`). Subsequent standalone `agy-fast` upgrades preserve
    the already-bundled `gitbash-mcp` binary, skill, and unified rule source.
#>
[CmdletBinding()]
param(
    [string]$PluginDir = (Join-Path $env:USERPROFILE ".gemini\config\plugins\agy-fast"),
    [string]$BinaryPath = "",
    [string]$GitbashBinaryPath = "",
    [string]$GitbashSkillPath = "",
    [string]$GitbashTools = "",
    [string]$GitbashEagerTools = "exec,exec_batch,log_read",
    [string]$GitbashBashPath = "",
    [switch]$SkipChecks,
    [switch]$SkipSkills,
    [switch]$SkipRules,
    [switch]$ForceTemplates,
    [switch]$ForceRules,
    [switch]$DryRun
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$ValidGitbashTools = @(
    "exec", "exec_batch", "log_read",
    "job_start", "job_wait", "job_list", "job_kill",
    "doctor", "wsl_doctor", "port_listeners", "file_locks"
)
$GitbashBundleDescriptionSuffix = " Bundled with native Windows gitbash-mcp (Git Bash / PowerShell 7 / Python / WSL 2 shell, batch jobs & Windows diagnostics)."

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

function Split-UniqueCsv {
    param([string]$Csv)
    $result = New-Object System.Collections.Generic.List[string]
    $seen = @{}
    foreach ($part in ($Csv -split ',')) {
        $trimmed = $part.Trim()
        if ([string]::IsNullOrEmpty($trimmed)) {
            continue
        }
        if (-not $seen.ContainsKey($trimmed)) {
            $seen[$trimmed] = $true
            $result.Add($trimmed)
        }
    }
    return ,$result.ToArray()
}

function Assert-ValidGitbashToolNames {
    param(
        [string[]]$Names,
        [string]$ParamName
    )
    foreach ($name in $Names) {
        if ($ValidGitbashTools -notcontains $name) {
            throw "Unknown gitbash-mcp tool '$name' in -$ParamName. Valid tools: $($ValidGitbashTools -join ', ')"
        }
    }
}

$CallerCwd = (Get-Location).ProviderPath
$PluginDir = Resolve-CallerAbsolutePath -InputPath $PluginDir -BaseDir $CallerCwd
if ($BinaryPath) {
    $BinaryPath = Resolve-CallerAbsolutePath -InputPath $BinaryPath -BaseDir $CallerCwd
}
if ($GitbashBinaryPath) {
    $GitbashBinaryPath = Resolve-CallerAbsolutePath -InputPath $GitbashBinaryPath -BaseDir $CallerCwd
}
if ($GitbashSkillPath) {
    $GitbashSkillPath = Resolve-CallerAbsolutePath -InputPath $GitbashSkillPath -BaseDir $CallerCwd
}
if ($GitbashBashPath) {
    $GitbashBashPath = Resolve-CallerAbsolutePath -InputPath $GitbashBashPath -BaseDir $CallerCwd
}

$RepoRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot "..")).Path
$CargoTomlPath = Join-Path $RepoRoot "Cargo.toml"
$SourcePluginDir = Join-Path $RepoRoot "plugin"
$SourceManifestPath = Join-Path $SourcePluginDir "plugin.json"
$SourceAssetsDir = Join-Path $SourcePluginDir "assets"
$SourceMcpTemplate = Join-Path $SourcePluginDir "mcp_config.template.json"
$SourceHooksTemplate = Join-Path $SourcePluginDir "hooks.template.json"
$SourceGitbashRulePath = Join-Path $SourcePluginDir "AGENTS.gitbash.md"
$SourceLicensePath = Join-Path $RepoRoot "LICENSE"
$SiblingReleaseExe = Join-Path $RepoRoot "agy-fast.exe"
$SiblingGitbashExe = Join-Path $RepoRoot "gitbash-mcp.exe"

$AutoDetectedSiblingBinary = $false
if ($BinaryPath) {
    $ReleaseExe = $BinaryPath
} elseif (-not (Test-Path -LiteralPath $CargoTomlPath) -and (Test-Path -LiteralPath $SiblingReleaseExe -PathType Leaf)) {
    $ReleaseExe = $SiblingReleaseExe
    $AutoDetectedSiblingBinary = $true
} else {
    $ReleaseExe = Join-Path $RepoRoot "target\release\agy-fast.exe"
}

$AutoDetectedSiblingGitbash = $false
$SourceGitbashExe = ""
if ($GitbashBinaryPath) {
    $SourceGitbashExe = $GitbashBinaryPath
} elseif (-not (Test-Path -LiteralPath $CargoTomlPath) -and (Test-Path -LiteralPath $SiblingGitbashExe -PathType Leaf)) {
    $SourceGitbashExe = $SiblingGitbashExe
    $AutoDetectedSiblingGitbash = $true
}

$PluginBinDir = Join-Path $PluginDir "bin"
$TargetExe = Join-Path $PluginBinDir "agy-fast.exe"
$TargetGitbashExe = Join-Path $PluginBinDir "gitbash-mcp.exe"
$TargetManifestPath = Join-Path $PluginDir "plugin.json"
$TargetAssetsDir = Join-Path $PluginDir "assets"
$TargetMcpConfig = Join-Path $PluginDir "mcp_config.json"
$TargetHooksConfig = Join-Path $PluginDir "hooks.json"
$SourceSkillsDir = Join-Path $RepoRoot "skills"
$TargetSkillsDir = Join-Path $PluginDir "skills"
$SourceRulesDir = Join-Path $RepoRoot "rules"
$TargetRulesDir = Join-Path $PluginDir "rules"
$TargetRulesManifest = Join-Path $PluginDir ".rules-sha256"

# Validate optional companion gitbash-mcp inputs upfront before mutating disk state.
$InstallingGitbash = -not [string]::IsNullOrWhiteSpace($SourceGitbashExe)
if ($InstallingGitbash -and -not (Test-Path -LiteralPath $SourceGitbashExe -PathType Leaf)) {
    throw "Expected gitbash-mcp binary not found: $SourceGitbashExe"
}

$ResolvedGitbashSkill = ""
if ($GitbashSkillPath) {
    if (-not (Test-Path -LiteralPath $GitbashSkillPath)) {
        throw "Expected gitbash-mcp skill path not found: $GitbashSkillPath"
    }
    if ((Test-Path -LiteralPath $GitbashSkillPath -PathType Container) -and -not (Test-Path -LiteralPath (Join-Path $GitbashSkillPath "SKILL.md") -PathType Leaf)) {
        throw "GitbashSkillPath directory does not contain SKILL.md: $GitbashSkillPath"
    }
    $ResolvedGitbashSkill = $GitbashSkillPath
} elseif ($InstallingGitbash) {
    $gbBinDir = Split-Path -Parent $SourceGitbashExe
    $candidateSkills = New-Object System.Collections.Generic.List[string]
    if ($gbBinDir) {
        $candidateSkills.Add((Join-Path $gbBinDir "SKILL.md"))
        $candidateSkills.Add((Join-Path $gbBinDir "assets\SKILL.md"))
        $gbParent1 = Split-Path -Parent $gbBinDir
        if ($gbParent1) {
            $gbParent2 = Split-Path -Parent $gbParent1
            if ($gbParent2) {
                $candidateSkills.Add((Join-Path $gbParent2 "assets\SKILL.md"))
            }
        }
    }
    foreach ($cand in $candidateSkills) {
        if (Test-Path -LiteralPath $cand -PathType Leaf) {
            $ResolvedGitbashSkill = $cand
            break
        }
    }
}

$GitbashToolList = Split-UniqueCsv -Csv $GitbashTools
if ($PSBoundParameters.ContainsKey("GitbashTools") -and $GitbashToolList.Count -eq 0) {
    throw "-GitbashTools requires at least one valid tool name (got '$GitbashTools'). Valid tools: $($ValidGitbashTools -join ', ')"
}
Assert-ValidGitbashToolNames -Names $GitbashToolList -ParamName "GitbashTools"

$GitbashEagerTrimmed = $GitbashEagerTools.Trim()
$GitbashEagerList = @()
if ($GitbashEagerTrimmed -and ($GitbashEagerTrimmed.ToLowerInvariant() -ne "none")) {
    $GitbashEagerList = Split-UniqueCsv -Csv $GitbashEagerTrimmed
    Assert-ValidGitbashToolNames -Names $GitbashEagerList -ParamName "GitbashEagerTools"
    if ($GitbashToolList.Count -gt 0) {
        if ($PSBoundParameters.ContainsKey("GitbashEagerTools")) {
            foreach ($eagerName in $GitbashEagerList) {
                if ($GitbashToolList -notcontains $eagerName) {
                    throw "Tool '$eagerName' in -GitbashEagerTools is not included in -GitbashTools ($($GitbashToolList -join ','))"
                }
            }
        } else {
            $GitbashEagerList = @($GitbashEagerList | Where-Object { $GitbashToolList -contains $_ })
        }
    }
}

$HasBundledGitbash = $InstallingGitbash -or (Test-Path -LiteralPath $TargetGitbashExe -PathType Leaf)
if ($PSBoundParameters.ContainsKey("GitbashSkillPath") -and -not $HasBundledGitbash) {
    throw "-GitbashSkillPath requires -GitbashBinaryPath (or an already-installed bin/gitbash-mcp.exe in $PluginDir)."
}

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

function Sync-DirectoryInPlace {
    param(
        [string]$SourceDir,
        [string]$DestDir
    )
    # Sync files in place without deleting existing directories that a running host
    # (e.g. Antigravity's ReadDirectoryChangesW watcher) may hold open on Windows.
    [System.IO.Directory]::CreateDirectory($DestDir) | Out-Null
    $expected = @{}
    Get-ChildItem -LiteralPath $SourceDir -Force | ForEach-Object {
        $expected[$_.Name] = $true
        $destChild = Join-Path $DestDir $_.Name
        if ($_.PSIsContainer) {
            if ((Test-Path -LiteralPath $destChild -PathType Leaf)) {
                Remove-Item -LiteralPath $destChild -Force
            }
            Sync-DirectoryInPlace -SourceDir $_.FullName -DestDir $destChild
        } else {
            if ((Test-Path -LiteralPath $destChild -PathType Container)) {
                Remove-Item -LiteralPath $destChild -Recurse -Force
            }
            Copy-Item -LiteralPath $_.FullName -Destination $destChild -Force
        }
    }
    Get-ChildItem -LiteralPath $DestDir -Force | ForEach-Object {
        if (-not $expected.ContainsKey($_.Name)) {
            Remove-Item -LiteralPath $_.FullName -Recurse -Force
        }
    }
}

function Install-BinaryWithHotSwap {
    param(
        [string]$SourceExe,
        [string]$TargetPath,
        [string]$BinDir
    )
    $leaf = Split-Path -Leaf $TargetPath

    # Best-effort cleanup of stale renamed binaries from prior swaps.
    Get-ChildItem -LiteralPath $BinDir -Filter "$leaf.old.*" -ErrorAction SilentlyContinue | ForEach-Object {
        Remove-Item -LiteralPath $_.FullName -Force -ErrorAction SilentlyContinue
    }

    $backupExe = $null
    if (Test-Path -LiteralPath $TargetPath) {
        $stamp = "$(Get-Date -Format 'yyyyMMddHHmmssfff')-$PID"
        $backupExe = Join-Path $BinDir "$leaf.old.$stamp"
        Write-Host "==> Renaming active plugin binary -> $(Split-Path -Leaf $backupExe)" -ForegroundColor Cyan
        Move-Item -LiteralPath $TargetPath -Destination $backupExe -Force
    }

    try {
        Write-Host "==> Copying release binary -> $TargetPath" -ForegroundColor Cyan
        Copy-Item -LiteralPath $SourceExe -Destination $TargetPath -Force
    } catch {
        if ($backupExe -and (Test-Path -LiteralPath $backupExe)) {
            if (Test-Path -LiteralPath $TargetPath) {
                Remove-Item -LiteralPath $TargetPath -Force -ErrorAction SilentlyContinue
            }
            if (-not (Test-Path -LiteralPath $TargetPath)) {
                Move-Item -LiteralPath $backupExe -Destination $TargetPath -Force -ErrorAction SilentlyContinue
            }
        }
        throw
    }

    if ($backupExe -and (Test-Path -LiteralPath $backupExe)) {
        Remove-Item -LiteralPath $backupExe -Force -ErrorAction SilentlyContinue
        if (Test-Path -LiteralPath $backupExe) {
            Write-Host "Note: previous binary ($leaf) is still held by a running process and will be cleaned on the next sync." -ForegroundColor DarkYellow
        }
    }
}

function Format-GitbashMcpServerJson {
    param(
        [string]$BinPath,
        [string[]]$ToolsFilter,
        [string[]]$EagerTools,
        [string]$BashPath
    )
    $escapedBin = ConvertTo-JsonStringContent -Value $BinPath

    $argsList = New-Object System.Collections.Generic.List[string]
    if ($ToolsFilter.Count -gt 0) {
        $argsList.Add("--tools")
        $argsList.Add(($ToolsFilter -join ","))
    }
    $argsList.Add("--eager-tools")
    if ($EagerTools.Count -gt 0) {
        $argsList.Add(($EagerTools -join ","))
    } else {
        $argsList.Add("none")
    }

    $argsLines = @($argsList | ForEach-Object { "        `"$(ConvertTo-JsonStringContent -Value $_)`"" }) -join ",`n"

    $envEntries = New-Object System.Collections.Generic.List[string]
    $envEntries.Add('        "GITBASH_COMPACT_DEFAULT": "1"')
    $envEntries.Add('        "GITBASH_STRUCTURED_CONTENT": "0"')
    $envEntries.Add('        "GITBASH_REQUIRE_CWD": "1"')
    $envEntries.Add('        "GITBASH_DEFAULT_PREVIEW_BYTES": "4096"')
    if ($BashPath) {
        $envEntries.Add("        `"GITBASH_BASH`": `"$(ConvertTo-JsonStringContent -Value $BashPath)`"")
    }
    $envBlock = ($envEntries.ToArray()) -join ",`n"

    $lines = New-Object System.Collections.Generic.List[string]
    $lines.Add('    "gitbash": {')
    $lines.Add("      `"command`": `"$escapedBin`",")
    $lines.Add('      "args": [')
    $lines.Add($argsLines)
    $lines.Add('      ],')
    $lines.Add('      "env": {')
    $lines.Add($envBlock)
    if ($EagerTools.Count -gt 0) {
        $lines.Add('      },')
        $lines.Add('      "tools": {')
        $toolBlocks = New-Object System.Collections.Generic.List[string]
        foreach ($toolName in $EagerTools) {
            $toolBlocks.Add("        `"$toolName`": {`n          `"eager`": true`n        }")
        }
        $lines.Add(($toolBlocks.ToArray()) -join ",`n")
        $lines.Add('      }')
    } else {
        $lines.Add('      }')
    }
    $lines.Add('    }')
    return ($lines.ToArray()) -join "`n"
}

function Render-McpConfigJson {
    param(
        [string]$TemplateContent,
        [string]$FastBinPath,
        [bool]$IncludeGitbash,
        [string]$GitbashBinPath,
        [string[]]$ToolsFilter,
        [string[]]$EagerTools,
        [string]$BashPath
    )
    $jsonFastBin = ConvertTo-JsonStringContent -Value $FastBinPath
    $rendered = $TemplateContent.Replace("__AGY_FAST_BIN__", $jsonFastBin)
    if (-not $IncludeGitbash) {
        return $rendered
    }

    $gitbashBlock = Format-GitbashMcpServerJson -BinPath $GitbashBinPath -ToolsFilter $ToolsFilter -EagerTools $EagerTools -BashPath $BashPath
    $normalized = $rendered.Replace("`r`n", "`n")
    $closingMatch = [regex]::Match($normalized, '(?m)\n  \}\n\}\s*$')
    if ($closingMatch.Success) {
        # Splice by index rather than [regex]::Replace so `$` sequences (e.g. `$$`, `$&`) in Windows paths stay literal.
        $combined = $normalized.Substring(0, $closingMatch.Index) + ",`n$gitbashBlock`n  }`n}`n"
        $null = $combined | ConvertFrom-Json
        return $combined
    }

    # Fallback if template formatting changes unexpectedly.
    $doc = $normalized | ConvertFrom-Json
    $gbObj = ("{$gitbashBlock}" | ConvertFrom-Json).gitbash
    $doc.mcpServers | Add-Member -NotePropertyName "gitbash" -NotePropertyValue $gbObj -Force
    $fallback = ($doc | ConvertTo-Json -Depth 10).Replace("`r`n", "`n") + "`n"
    $null = $fallback | ConvertFrom-Json
    return $fallback
}

function Write-PluginManifest {
    param(
        [string]$SourcePath,
        [string]$TargetPath,
        [bool]$BundledWithGitbash
    )
    if (-not $BundledWithGitbash) {
        Copy-Item -LiteralPath $SourcePath -Destination $TargetPath -Force
        return
    }
    $raw = (Get-Content -LiteralPath $SourcePath -Raw -Encoding UTF8).Replace("`r`n", "`n")
    $parsed = $raw | ConvertFrom-Json
    $origDesc = [string]$parsed.description
    if ($origDesc -match 'gitbash-mcp') {
        Write-Utf8NoBom -Path $TargetPath -Content $raw
        return
    }
    $newDesc = $origDesc + $GitbashBundleDescriptionSuffix
    $oldEscaped = ConvertTo-JsonStringContent -Value $origDesc
    $newEscaped = ConvertTo-JsonStringContent -Value $newDesc
    $updated = $raw.Replace("`"description`": `"$oldEscaped`"", "`"description`": `"$newEscaped`"")
    $verified = $updated | ConvertFrom-Json
    if ([string]$verified.description -ne $newDesc) {
        $parsed.description = $newDesc
        $updated = ($parsed | ConvertTo-Json -Depth 10).Replace("`r`n", "`n") + "`n"
    }
    Write-Utf8NoBom -Path $TargetPath -Content $updated
}

$ResolvedGitbashBash = $GitbashBashPath
if ($HasBundledGitbash -and -not $ResolvedGitbashBash) {
    $defaultGitBash = "C:\Program Files\Git\usr\bin\bash.exe"
    if (Test-Path -LiteralPath $defaultGitBash -PathType Leaf) {
        $ResolvedGitbashBash = $defaultGitBash
    }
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

    if ($AutoDetectedSiblingGitbash) {
        Write-Host "==> Auto-detected sibling gitbash-mcp binary: $SourceGitbashExe" -ForegroundColor Cyan
    }

    if ($DryRun) {
        if ($AutoDetectedSiblingBinary) {
            Write-Host "[DryRun] Auto-detected prebuilt sibling binary: $ReleaseExe" -ForegroundColor Yellow
        }
        Write-Host "[DryRun] Would swap $ReleaseExe -> $TargetExe" -ForegroundColor Yellow
        if ($InstallingGitbash) {
            Write-Host "[DryRun] Would swap $SourceGitbashExe -> $TargetGitbashExe" -ForegroundColor Yellow
        }
        Write-Host "[DryRun] Would sync plugin manifest/assets/LICENSE -> $PluginDir" -ForegroundColor Yellow
        if ($ForceTemplates -or -not (Test-Path -LiteralPath $TargetMcpConfig)) {
            if ($HasBundledGitbash) {
                Write-Host "[DryRun] Would render $SourceMcpTemplate (with gitbash companion) -> $TargetMcpConfig" -ForegroundColor Yellow
            } else {
                Write-Host "[DryRun] Would render $SourceMcpTemplate -> $TargetMcpConfig" -ForegroundColor Yellow
            }
        }
        if ($ForceTemplates -or -not (Test-Path -LiteralPath $TargetHooksConfig)) {
            Write-Host "[DryRun] Would render $SourceHooksTemplate -> $TargetHooksConfig" -ForegroundColor Yellow
        }
        if (-not $SkipSkills) {
            Write-Host "[DryRun] Would sync $SourceSkillsDir -> $TargetSkillsDir" -ForegroundColor Yellow
            if ($ResolvedGitbashSkill) {
                Write-Host "[DryRun] Would sync gitbash-mcp skill ($ResolvedGitbashSkill) -> $(Join-Path $TargetSkillsDir 'gitbash-mcp')" -ForegroundColor Yellow
            } elseif ($HasBundledGitbash) {
                Write-Host "[DryRun] Would preserve bundled skill: gitbash-mcp" -ForegroundColor Yellow
            }
        }
        if (-not $SkipRules) {
            $ruleModeNote = if ($HasBundledGitbash -and (Test-Path -LiteralPath $SourceGitbashRulePath -PathType Leaf)) { " using plugin/AGENTS.gitbash.md" } else { "" }
            if ($ForceRules) {
                Write-Host "[DryRun] Would sync $SourceRulesDir -> $TargetRulesDir$ruleModeNote (forcing overwrite of customized rules)" -ForegroundColor Yellow
            } else {
                Write-Host "[DryRun] Would sync $SourceRulesDir -> $TargetRulesDir$ruleModeNote (preserving customized rules via .rules-sha256)" -ForegroundColor Yellow
            }
        }
        return
    }

    [System.IO.Directory]::CreateDirectory($PluginBinDir) | Out-Null

    Install-BinaryWithHotSwap -SourceExe $ReleaseExe -TargetPath $TargetExe -BinDir $PluginBinDir
    if ($InstallingGitbash) {
        Install-BinaryWithHotSwap -SourceExe $SourceGitbashExe -TargetPath $TargetGitbashExe -BinDir $PluginBinDir
    } elseif ($HasBundledGitbash) {
        # Best-effort cleanup of stale renamed gitbash-mcp backups on standalone agy-fast syncs.
        Get-ChildItem -LiteralPath $PluginBinDir -Filter "gitbash-mcp.exe.old.*" -ErrorAction SilentlyContinue | ForEach-Object {
            Remove-Item -LiteralPath $_.FullName -Force -ErrorAction SilentlyContinue
        }
    }

    if (Test-Path -LiteralPath $SourceManifestPath) {
        Write-PluginManifest -SourcePath $SourceManifestPath -TargetPath $TargetManifestPath -BundledWithGitbash $HasBundledGitbash
    }
    if (Test-Path -LiteralPath $SourceLicensePath) {
        Copy-Item -LiteralPath $SourceLicensePath -Destination (Join-Path $PluginDir "LICENSE") -Force
    }
    if (Test-Path -LiteralPath $SourceAssetsDir) {
        Sync-DirectoryInPlace -SourceDir $SourceAssetsDir -DestDir $TargetAssetsDir
    }

    $hookCmdBin = if ($TargetExe -match '\s') { "`"$TargetExe`"" } else { $TargetExe }
    $jsonHookBin = ConvertTo-JsonStringContent -Value $hookCmdBin

    if ((Test-Path -LiteralPath $SourceMcpTemplate) -and ($ForceTemplates -or -not (Test-Path -LiteralPath $TargetMcpConfig))) {
        Write-Host "==> Rendering mcp_config.json -> $TargetMcpConfig" -ForegroundColor Cyan
        $tplRaw = Get-Content -LiteralPath $SourceMcpTemplate -Raw -Encoding UTF8
        $rendered = Render-McpConfigJson `
            -TemplateContent $tplRaw `
            -FastBinPath $TargetExe `
            -IncludeGitbash $HasBundledGitbash `
            -GitbashBinPath $TargetGitbashExe `
            -ToolsFilter $GitbashToolList `
            -EagerTools $GitbashEagerList `
            -BashPath $ResolvedGitbashBash
        Write-Utf8NoBom -Path $TargetMcpConfig -Content $rendered
    } elseif ($InstallingGitbash -and (Test-Path -LiteralPath $TargetMcpConfig -PathType Leaf)) {
        $existingMcpRaw = Get-Content -LiteralPath $TargetMcpConfig -Raw -Encoding UTF8
        if ($existingMcpRaw -notmatch '"gitbash"\s*:') {
            Write-Host "Note: existing mcp_config.json preserved (missing 'gitbash' entry); pass -ForceTemplates to re-render with gitbash." -ForegroundColor Yellow
        }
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
            Sync-DirectoryInPlace -SourceDir $_.FullName -DestDir $destSkill
        }
        if ($ResolvedGitbashSkill) {
            $sourceSkillNames["gitbash-mcp"] = $true
            $destGitbashSkill = Join-Path $TargetSkillsDir "gitbash-mcp"
            Write-Host "    Syncing companion skill: gitbash-mcp" -ForegroundColor Cyan
            if (Test-Path -LiteralPath $ResolvedGitbashSkill -PathType Container) {
                Sync-DirectoryInPlace -SourceDir $ResolvedGitbashSkill -DestDir $destGitbashSkill
            } else {
                [System.IO.Directory]::CreateDirectory($destGitbashSkill) | Out-Null
                Copy-Item -LiteralPath $ResolvedGitbashSkill -Destination (Join-Path $destGitbashSkill "SKILL.md") -Force
                Get-ChildItem -LiteralPath $destGitbashSkill -Force | ForEach-Object {
                    if ($_.Name -ne "SKILL.md") {
                        Remove-Item -LiteralPath $_.FullName -Recurse -Force
                    }
                }
            }
        } elseif ($HasBundledGitbash) {
            $sourceSkillNames["gitbash-mcp"] = $true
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
        $useGitbashRule = $HasBundledGitbash -and (Test-Path -LiteralPath $SourceGitbashRulePath -PathType Leaf)
        Get-ChildItem -LiteralPath $SourceRulesDir | ForEach-Object {
            $name = $_.Name
            $sourceRuleNames[$name] = $true
            $destRule = Join-Path $TargetRulesDir $name
            if ($_.PSIsContainer) {
                Sync-DirectoryInPlace -SourceDir $_.FullName -DestDir $destRule
                return
            }

            $effectiveSrcPath = if ($useGitbashRule -and ($name -eq "AGENTS.md")) { $SourceGitbashRulePath } else { $_.FullName }
            $srcHash = Get-FileSha256Hex -Path $effectiveSrcPath
            if (-not (Test-Path -LiteralPath $destRule)) {
                Copy-Item -LiteralPath $effectiveSrcPath -Destination $destRule -Force
                $newHashes[$name] = $srcHash
            } elseif (Test-Path -LiteralPath $destRule -PathType Container) {
                Remove-Item -LiteralPath $destRule -Recurse -Force
                Copy-Item -LiteralPath $effectiveSrcPath -Destination $destRule -Force
                $newHashes[$name] = $srcHash
            } else {
                $dstHash = Get-FileSha256Hex -Path $destRule
                if ($dstHash -eq $srcHash) {
                    $newHashes[$name] = $srcHash
                } elseif ($ForceRules) {
                    Write-Host "    Overwriting rule (-ForceRules): $name" -ForegroundColor DarkYellow
                    Copy-Item -LiteralPath $effectiveSrcPath -Destination $destRule -Force
                    $newHashes[$name] = $srcHash
                } elseif ($oldHashes.ContainsKey($name) -and $oldHashes[$name] -eq $dstHash) {
                    Write-Host "    Upgrading unmodified default rule: $name" -ForegroundColor Cyan
                    Copy-Item -LiteralPath $effectiveSrcPath -Destination $destRule -Force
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

    if ($InstallingGitbash) {
        $gbVer = & $TargetGitbashExe --version
        if ($LASTEXITCODE -ne 0 -or [string]::IsNullOrWhiteSpace(($gbVer -join ""))) {
            throw "Smoke check failed: gitbash-mcp --version exited with $LASTEXITCODE"
        }
        Write-Host "    $($gbVer -join ' ')" -ForegroundColor Green
    }

    Write-Host "Plugin sync completed cleanly." -ForegroundColor Green
} finally {
    Pop-Location
}
