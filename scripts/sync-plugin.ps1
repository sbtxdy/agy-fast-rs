<#
.SYNOPSIS
    Installs or syncs the unified `agyrs` Antigravity plugin on Windows
    (`agyrs.exe` code engine + `agyrs-shell.exe` native Windows shell & diagnostics).

.DESCRIPTION
    Verifies Cargo.toml vs plugin/plugin.json version alignment, runs quality gates
    (unless -SkipChecks), builds release `agyrs.exe` and `agyrs-shell.exe` (or uses
    -BinaryPath / -ShellBinaryPath, or auto-detects sibling prebuilt binaries in a
    release archive without Cargo.toml), safely hot-swaps installed Windows binaries
    even while older MCP processes hold file locks, syncs `plugin.json`, `assets/`,
    `LICENSE`, `skills/`, and `rules/AGENTS.md` (preserving locally customized rules
    via `.rules-sha256` unless -ForceRules), renders `mcp_config.json` and `hooks.json`
    on first install (preserving existing user configs unless -ForceTemplates), and
    runs smoke checks against installed binaries.

    Pass -SkipShell to install code-only (`agyrs.exe` + `plugin/rules/AGENTS.unix.md`,
    omitting `mcpServers.shell` and `skills/agyrs-shell`).
#>
[CmdletBinding()]
param(
    [string]$PluginDir = (Join-Path $env:USERPROFILE ".gemini\config\plugins\agyrs"),
    [string]$BinaryPath = "",
    [string]$ShellBinaryPath = "",
    [string]$ShellTools = "exec,exec_batch,log_read,job_start,job_wait,job_list,job_kill",
    [string]$ShellEagerTools = "exec",
    [string]$ShellBashPath = "",
    [switch]$SkipShell,
    [switch]$SkipChecks,
    [switch]$SkipSkills,
    [switch]$SkipRules,
    [switch]$ForceTemplates,
    [switch]$ForceRules,
    [switch]$DryRun,
    [switch]$Verify
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$ValidShellTools = @(
    "exec", "exec_batch", "log_read",
    "job_start", "job_wait", "job_list", "job_kill",
    "doctor", "wsl_doctor", "port_listeners", "file_locks"
)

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

function Assert-ValidShellToolNames {
    param(
        [string[]]$Names,
        [string]$ParamName
    )
    foreach ($name in $Names) {
        if ($ValidShellTools -notcontains $name) {
            throw "Unknown agyrs-shell tool '$name' in -$ParamName. Valid tools: $($ValidShellTools -join ', ')"
        }
    }
}

$CallerCwd = (Get-Location).ProviderPath
$PluginDir = Resolve-CallerAbsolutePath -InputPath $PluginDir -BaseDir $CallerCwd
if ($BinaryPath) {
    $BinaryPath = Resolve-CallerAbsolutePath -InputPath $BinaryPath -BaseDir $CallerCwd
}
if ($ShellBinaryPath) {
    $ShellBinaryPath = Resolve-CallerAbsolutePath -InputPath $ShellBinaryPath -BaseDir $CallerCwd
}
if ($ShellBashPath) {
    $ShellBashPath = Resolve-CallerAbsolutePath -InputPath $ShellBashPath -BaseDir $CallerCwd
}

$RepoRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot "..")).Path
$CargoTomlPath = Join-Path $RepoRoot "Cargo.toml"
$SourcePluginDir = Join-Path $RepoRoot "plugin"
$SourceManifestPath = Join-Path $SourcePluginDir "plugin.json"
$SourceAssetsDir = Join-Path $SourcePluginDir "assets"
$SourceMcpTemplate = Join-Path $SourcePluginDir "mcp_config.template.json"
$SourceHooksTemplate = Join-Path $SourcePluginDir "hooks.template.json"
$SourceRulesDir = Join-Path $SourcePluginDir "rules"
$SourceUnixRulePath = Join-Path $SourceRulesDir "AGENTS.unix.md"
$SourceWindowsRulePath = Join-Path $SourceRulesDir "AGENTS.windows.md"
$SourceLicensePath = Join-Path $RepoRoot "LICENSE"
$SiblingReleaseExe = Join-Path $RepoRoot "agyrs.exe"
$SiblingShellExe = Join-Path $RepoRoot "agyrs-shell.exe"

$HasCargoToml = Test-Path -LiteralPath $CargoTomlPath -PathType Leaf
$AutoDetectedSiblingBinary = $false
if ($BinaryPath) {
    $ReleaseExe = $BinaryPath
} elseif (-not $HasCargoToml -and (Test-Path -LiteralPath $SiblingReleaseExe -PathType Leaf)) {
    $ReleaseExe = $SiblingReleaseExe
    $AutoDetectedSiblingBinary = $true
} else {
    $ReleaseExe = Join-Path $RepoRoot "target\release\agyrs.exe"
}

$AutoDetectedSiblingShell = $false
$SourceShellExe = ""
$NeedCargoBuild = (-not $BinaryPath) -and (-not $AutoDetectedSiblingBinary)
if (-not $SkipShell) {
    if ($ShellBinaryPath) {
        $SourceShellExe = $ShellBinaryPath
    } elseif ($NeedCargoBuild -and $HasCargoToml) {
        $SourceShellExe = Join-Path $RepoRoot "target\release\agyrs-shell.exe"
    } elseif (-not $HasCargoToml -and (Test-Path -LiteralPath $SiblingShellExe -PathType Leaf)) {
        $SourceShellExe = $SiblingShellExe
        $AutoDetectedSiblingShell = $true
    } elseif ($BinaryPath) {
        $binSiblingShell = Join-Path (Split-Path -Parent $BinaryPath) "agyrs-shell.exe"
        if (Test-Path -LiteralPath $binSiblingShell -PathType Leaf) {
            $SourceShellExe = $binSiblingShell
            $AutoDetectedSiblingShell = $true
        }
    }
}

$PluginBinDir = Join-Path $PluginDir "bin"
$TargetExe = Join-Path $PluginBinDir "agyrs.exe"
$TargetShellExe = Join-Path $PluginBinDir "agyrs-shell.exe"
$TargetManifestPath = Join-Path $PluginDir "plugin.json"
$TargetAssetsDir = Join-Path $PluginDir "assets"
$TargetMcpConfig = Join-Path $PluginDir "mcp_config.json"
$TargetHooksConfig = Join-Path $PluginDir "hooks.json"
$SourceSkillsDir = Join-Path $RepoRoot "skills"
$TargetSkillsDir = Join-Path $PluginDir "skills"
$TargetRulesDir = Join-Path $PluginDir "rules"
$TargetRulesManifest = Join-Path $PluginDir ".rules-sha256"
$TargetInstallManifest = Join-Path $PluginDir ".install-manifest.json"
$VerifyScriptPath = Join-Path $PSScriptRoot "verify-install.mjs"

if ($Verify) {
    if (-not (Test-Path -LiteralPath $VerifyScriptPath -PathType Leaf)) {
        throw "Install verification script not found: $VerifyScriptPath"
    }
    $nodeCmd = Get-Command node -ErrorAction SilentlyContinue
    if (-not $nodeCmd) {
        throw "Node.js (`node`) is required for -Verify."
    }
    $verifyArgs = @($VerifyScriptPath, "--plugin-dir", $PluginDir)
    if ($HasCargoToml) {
        $verifyArgs += "--check-source"
    }
    if ($SkipShell) {
        $verifyArgs += @("--mode", "code-only")
    }
    & $nodeCmd.Source @verifyArgs
    exit $LASTEXITCODE
}

# Validate explicit binary and shell inputs upfront before mutating disk state.
if ($BinaryPath -and -not (Test-Path -LiteralPath $BinaryPath -PathType Leaf)) {
    throw "Expected agyrs binary not found: $BinaryPath"
}
$InstallingShell = (-not $SkipShell) -and (-not [string]::IsNullOrWhiteSpace($SourceShellExe))
if ($ShellBinaryPath -and (-not $SkipShell) -and -not (Test-Path -LiteralPath $ShellBinaryPath -PathType Leaf)) {
    throw "Expected agyrs-shell binary not found: $ShellBinaryPath"
}

$ShellToolList = Split-UniqueCsv -Csv $ShellTools
if ($PSBoundParameters.ContainsKey("ShellTools") -and $ShellToolList.Count -eq 0) {
    throw "-ShellTools requires at least one valid tool name (got '$ShellTools'). Valid tools: $($ValidShellTools -join ', ')"
}
Assert-ValidShellToolNames -Names $ShellToolList -ParamName "ShellTools"

$ShellEagerTrimmed = $ShellEagerTools.Trim()
$ShellEagerList = @()
if ($ShellEagerTrimmed -and ($ShellEagerTrimmed.ToLowerInvariant() -ne "none")) {
    $ShellEagerList = Split-UniqueCsv -Csv $ShellEagerTrimmed
    Assert-ValidShellToolNames -Names $ShellEagerList -ParamName "ShellEagerTools"
    if ($ShellToolList.Count -gt 0) {
        if ($PSBoundParameters.ContainsKey("ShellEagerTools")) {
            foreach ($eagerName in $ShellEagerList) {
                if ($ShellToolList -notcontains $eagerName) {
                    throw "Tool '$eagerName' in -ShellEagerTools is not included in -ShellTools ($($ShellToolList -join ','))"
                }
            }
        } else {
            $ShellEagerList = @($ShellEagerList | Where-Object { $ShellToolList -contains $_ })
        }
    }
}

$HasShell = (-not $SkipShell) -and ($InstallingShell -or (Test-Path -LiteralPath $TargetShellExe -PathType Leaf))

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

function Test-IsNormalizedTextFile {
    param([string]$Path)
    $leaf = [System.IO.Path]::GetFileName($Path)
    if ($leaf -eq "LICENSE" -or $leaf -eq "README") {
        return $true
    }
    $ext = [System.IO.Path]::GetExtension($Path).ToLowerInvariant()
    $textExts = @(
        ".md", ".json", ".txt", ".toml", ".yml", ".yaml",
        ".sh", ".bash", ".ps1", ".py", ".js", ".mjs", ".cjs", ".ts", ".rs", ".svg"
    )
    return ($textExts -contains $ext)
}

function Get-BytesSha256Hex {
    param([byte[]]$Bytes)
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        $hash = $sha.ComputeHash($Bytes)
        return ([System.BitConverter]::ToString($hash)).Replace('-', '').ToLowerInvariant()
    } finally {
        $sha.Dispose()
    }
}

function Get-NormalizedFileSha256Hex {
    param([string]$Path)
    $bytes = [System.IO.File]::ReadAllBytes($Path)
    if ((Test-IsNormalizedTextFile -Path $Path) -and ([System.Array]::IndexOf($bytes, [byte]13) -ge 0)) {
        $buf = New-Object byte[] $bytes.Length
        $w = 0
        for ($i = 0; $i -lt $bytes.Length; $i++) {
            if ($bytes[$i] -eq 13 -and ($i + 1) -lt $bytes.Length -and $bytes[$i + 1] -eq 10) {
                continue
            }
            $buf[$w] = $bytes[$i]
            $w++
        }
        $trimmed = New-Object byte[] $w
        [System.Buffer]::BlockCopy($buf, 0, $trimmed, 0, $w)
        return Get-BytesSha256Hex -Bytes $trimmed
    }
    return Get-BytesSha256Hex -Bytes $bytes
}

function Get-RelativePosixPath {
    param(
        [string]$BaseDir,
        [string]$FullPath
    )
    $baseNorm = $BaseDir.TrimEnd('\', '/') + [System.IO.Path]::DirectorySeparatorChar
    if ($FullPath.StartsWith($baseNorm, [System.StringComparison]::OrdinalIgnoreCase)) {
        return $FullPath.Substring($baseNorm.Length).Replace('\', '/')
    }
    return $FullPath.Replace('\', '/')
}

function Collect-ManagedFileFingerprints {
    param([string]$InstallDir)
    $map = @{}
    $topFiles = @("plugin.json", "LICENSE")
    foreach ($name in $topFiles) {
        $p = Join-Path $InstallDir $name
        if (Test-Path -LiteralPath $p -PathType Leaf) {
            $map[$name] = Get-NormalizedFileSha256Hex -Path $p
        }
    }
    $ruleFile = Join-Path $InstallDir "rules\AGENTS.md"
    if (Test-Path -LiteralPath $ruleFile -PathType Leaf) {
        $map["rules/AGENTS.md"] = Get-NormalizedFileSha256Hex -Path $ruleFile
    }
    foreach ($sub in @("assets", "skills")) {
        $subDir = Join-Path $InstallDir $sub
        if (-not (Test-Path -LiteralPath $subDir -PathType Container)) {
            continue
        }
        Get-ChildItem -LiteralPath $subDir -Recurse -File -Force | ForEach-Object {
            $rel = Get-RelativePosixPath -BaseDir $InstallDir -FullPath $_.FullName
            $map[$rel] = Get-NormalizedFileSha256Hex -Path $_.FullName
        }
    }
    $sortedKeys = [string[]]@($map.Keys)
    [System.Array]::Sort($sortedKeys, [System.StringComparer]::Ordinal)
    $ordered = [ordered]@{}
    $sb = New-Object System.Text.StringBuilder
    foreach ($k in $sortedKeys) {
        $h = $map[$k]
        $ordered[$k] = $h
        [void]$sb.Append("$k  $h`n")
    }
    $utf8 = New-Object System.Text.UTF8Encoding($false)
    $bundleSha = Get-BytesSha256Hex -Bytes ($utf8.GetBytes($sb.ToString()))
    return @{
        files = $ordered
        bundle_sha256 = $bundleSha
    }
}

function Try-GetBinaryBuildInfo {
    param([string]$ExePath)
    $prevPref = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    try {
        $raw = & $ExePath --build-info 2>$null
        if ($LASTEXITCODE -ne 0) {
            return $null
        }
        $joined = ($raw -join "`n").Trim()
        if ([string]::IsNullOrWhiteSpace($joined)) {
            return $null
        }
        return ($joined | ConvertFrom-Json)
    } catch {
        return $null
    } finally {
        $ErrorActionPreference = $prevPref
    }
}

function Get-SourceGitInfo {
    param(
        [string]$RootDir,
        [bool]$IsRepo,
        [switch]$TrackedOnly
    )
    $info = [ordered]@{
        kind = if ($IsRepo) { "repo" } else { "archive" }
        git_sha = $null
        git_dirty = $null
    }
    if (-not $IsRepo) {
        return $info
    }
    $gitCmd = Get-Command git -ErrorAction SilentlyContinue
    if (-not $gitCmd) {
        return $info
    }
    $prevPref = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    try {
        $sha = (& $gitCmd.Source -C $RootDir rev-parse --short=12 HEAD 2>$null)
        if ($LASTEXITCODE -eq 0 -and -not [string]::IsNullOrWhiteSpace(($sha -join ""))) {
            $info["git_sha"] = ($sha -join "").Trim()
        }
        $porcelainArgs = @("-C", $RootDir, "status", "--porcelain")
        if ($TrackedOnly) {
            $porcelainArgs += "--untracked-files=no"
        }
        $porcelain = (& $gitCmd.Source @porcelainArgs 2>$null)
        if ($LASTEXITCODE -eq 0) {
            $info["git_dirty"] = -not [string]::IsNullOrWhiteSpace(($porcelain -join ""))
        }
    } catch {
        # Keep null provenance outside git repositories.
    } finally {
        $ErrorActionPreference = $prevPref
    }
    return $info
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

function Format-ShellMcpServerJson {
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
    $envEntries.Add('        "AGYRS_SHELL_COMPACT_DEFAULT": "1"')
    $envEntries.Add('        "AGYRS_SHELL_STRUCTURED_CONTENT": "0"')
    $envEntries.Add('        "AGYRS_SHELL_REQUIRE_CWD": "1"')
    $envEntries.Add('        "AGYRS_SHELL_DEFAULT_PREVIEW_BYTES": "4096"')
    if ($BashPath) {
        $envEntries.Add("        `"AGYRS_SHELL_BASH`": `"$(ConvertTo-JsonStringContent -Value $BashPath)`"")
    }
    $envBlock = ($envEntries.ToArray()) -join ",`n"

    $lines = New-Object System.Collections.Generic.List[string]
    $lines.Add('    "shell": {')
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
        [string]$CodeBinPath,
        [bool]$IncludeShell,
        [string]$ShellBinPath,
        [string[]]$ToolsFilter,
        [string[]]$EagerTools,
        [string]$BashPath
    )
    $jsonCodeBin = ConvertTo-JsonStringContent -Value $CodeBinPath
    $rendered = $TemplateContent.Replace("__AGYRS_BIN__", $jsonCodeBin)
    if (-not $IncludeShell) {
        return $rendered
    }

    $shellBlock = Format-ShellMcpServerJson -BinPath $ShellBinPath -ToolsFilter $ToolsFilter -EagerTools $EagerTools -BashPath $BashPath
    $normalized = $rendered.Replace("`r`n", "`n")
    $closingMatch = [regex]::Match($normalized, '(?m)\n  \}\n\}\s*$')
    if ($closingMatch.Success) {
        # Splice by index rather than [regex]::Replace so `$` sequences (e.g. `$$`, `$&`) in Windows paths stay literal.
        $combined = $normalized.Substring(0, $closingMatch.Index) + ",`n$shellBlock`n  }`n}`n"
        $null = $combined | ConvertFrom-Json
        return $combined
    }

    $doc = $normalized | ConvertFrom-Json
    $shellObj = ("{$shellBlock}" | ConvertFrom-Json).shell
    $doc.mcpServers | Add-Member -NotePropertyName "shell" -NotePropertyValue $shellObj -Force
    $fallback = ($doc | ConvertTo-Json -Depth 10).Replace("`r`n", "`n") + "`n"
    $null = $fallback | ConvertFrom-Json
    return $fallback
}

$ResolvedShellBash = $ShellBashPath
if ($HasShell -and -not $ResolvedShellBash) {
    $defaultGitBash = "C:\Program Files\Git\usr\bin\bash.exe"
    if (Test-Path -LiteralPath $defaultGitBash -PathType Leaf) {
        $ResolvedShellBash = $defaultGitBash
    }
}

Push-Location -LiteralPath $RepoRoot
try {
    if ($HasCargoToml) {
        $cargoRaw = Get-Content -LiteralPath $CargoTomlPath -Raw -Encoding UTF8
        $wsVerMatch = [regex]::Match($cargoRaw, '(?ms)\[workspace\.package\][^\[]*?^\s*version\s*=\s*"([^"]+)"')
        if (-not $wsVerMatch.Success) {
            throw "Could not parse [workspace.package] version from $CargoTomlPath"
        }
        $cargoVer = $wsVerMatch.Groups[1].Value

        if (Test-Path -LiteralPath $SourceManifestPath) {
            $srcManifest = Get-Content -LiteralPath $SourceManifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
            $srcName = [string]$srcManifest.name
            if ($srcName -ne "agyrs") {
                throw "Plugin name mismatch: $SourceManifestPath has name '$srcName' (expected 'agyrs')."
            }
            $srcVer = [string]$srcManifest.version
            if ($cargoVer -ne $srcVer) {
                throw "Version mismatch: Cargo.toml has '$cargoVer' but $SourceManifestPath has '$srcVer'. Align both before syncing."
            }
            Write-Host "==> Verified Cargo.toml & plugin/plugin.json identity & version alignment ($srcName $cargoVer)" -ForegroundColor Cyan
        }
    }

    $EffectiveRulePath = if ($HasShell -and (Test-Path -LiteralPath $SourceWindowsRulePath -PathType Leaf)) {
        $SourceWindowsRulePath
    } else {
        $SourceUnixRulePath
    }

    if ($DryRun) {
        if ($AutoDetectedSiblingBinary) {
            Write-Host "[DryRun] Auto-detected prebuilt sibling binary: $ReleaseExe" -ForegroundColor Yellow
        } elseif (-not $BinaryPath) {
            if (-not $HasCargoToml) {
                throw "Neither Cargo.toml nor prebuilt sibling binary ($SiblingReleaseExe) was found in $RepoRoot. Pass -BinaryPath explicitly."
            }
            if (-not $SkipChecks) {
                Write-Host "[DryRun] Would run cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace" -ForegroundColor Yellow
            }
            $buildCmd = if ($SkipShell) { "cargo build --release -p agyrs-mcp" } else { "cargo build --release" }
            Write-Host "[DryRun] Would run $buildCmd" -ForegroundColor Yellow
        }
        Write-Host "[DryRun] Would swap $ReleaseExe -> $TargetExe" -ForegroundColor Yellow
        if ($InstallingShell) {
            Write-Host "[DryRun] Would swap $SourceShellExe -> $TargetShellExe" -ForegroundColor Yellow
        }
        Write-Host "[DryRun] Would sync plugin manifest/assets/LICENSE -> $PluginDir" -ForegroundColor Yellow
        if ($ForceTemplates -or -not (Test-Path -LiteralPath $TargetMcpConfig)) {
            $modeNote = if ($HasShell) { " (code + shell)" } else { " (code only)" }
            Write-Host "[DryRun] Would render $SourceMcpTemplate$modeNote -> $TargetMcpConfig" -ForegroundColor Yellow
        }
        if ($ForceTemplates -or -not (Test-Path -LiteralPath $TargetHooksConfig)) {
            Write-Host "[DryRun] Would render $SourceHooksTemplate -> $TargetHooksConfig" -ForegroundColor Yellow
        }
        if (-not $SkipSkills) {
            Write-Host "[DryRun] Would sync $SourceSkillsDir -> $TargetSkillsDir" -ForegroundColor Yellow
        }
        if (-not $SkipRules) {
            $ruleLabel = Split-Path -Leaf $EffectiveRulePath
            if ($ForceRules) {
                Write-Host "[DryRun] Would sync $ruleLabel -> $(Join-Path $TargetRulesDir 'AGENTS.md') (forcing overwrite of customized rules)" -ForegroundColor Yellow
            } else {
                Write-Host "[DryRun] Would sync $ruleLabel -> $(Join-Path $TargetRulesDir 'AGENTS.md') (preserving customized rules via .rules-sha256)" -ForegroundColor Yellow
            }
        }
        Write-Host "[DryRun] Would write dual-fingerprint install manifest -> $TargetInstallManifest" -ForegroundColor Yellow
        return
    }

    if ($AutoDetectedSiblingBinary) {
        Write-Host "==> Auto-detected prebuilt binary: $ReleaseExe" -ForegroundColor Cyan
    } elseif (-not $BinaryPath) {
        if (-not $HasCargoToml) {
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

        $buildGit = Get-SourceGitInfo -RootDir $RepoRoot -IsRepo $HasCargoToml -TrackedOnly
        $prevBuildSha = $env:AGYRS_BUILD_GIT_SHA
        $prevBuildDirty = $env:AGYRS_BUILD_GIT_DIRTY
        $injectedBuildSha = $false
        $injectedBuildDirty = $false
        try {
            if (-not $prevBuildSha -and $buildGit.git_sha) {
                $env:AGYRS_BUILD_GIT_SHA = $buildGit.git_sha
                $injectedBuildSha = $true
            }
            if (-not $prevBuildDirty -and $null -ne $buildGit.git_dirty) {
                $env:AGYRS_BUILD_GIT_DIRTY = if ($buildGit.git_dirty) { "true" } else { "false" }
                $injectedBuildDirty = $true
            }
            if ($SkipShell) {
                Invoke-Step "cargo build --release -p agyrs-mcp" {
                    cargo build --release -p agyrs-mcp
                }
            } else {
                Invoke-Step "cargo build --release" {
                    cargo build --release
                }
            }
        } finally {
            if ($injectedBuildSha) {
                Remove-Item Env:AGYRS_BUILD_GIT_SHA -ErrorAction SilentlyContinue
            }
            if ($injectedBuildDirty) {
                Remove-Item Env:AGYRS_BUILD_GIT_DIRTY -ErrorAction SilentlyContinue
            }
        }
    }

    if (-not (Test-Path -LiteralPath $ReleaseExe -PathType Leaf)) {
        throw "Expected release binary not found: $ReleaseExe"
    }

    if ($AutoDetectedSiblingShell) {
        Write-Host "==> Auto-detected sibling agyrs-shell binary: $SourceShellExe" -ForegroundColor Cyan
    }
    if ($InstallingShell -and -not (Test-Path -LiteralPath $SourceShellExe -PathType Leaf)) {
        throw "Expected agyrs-shell release binary not found: $SourceShellExe"
    }

    [System.IO.Directory]::CreateDirectory($PluginBinDir) | Out-Null

    Install-BinaryWithHotSwap -SourceExe $ReleaseExe -TargetPath $TargetExe -BinDir $PluginBinDir
    if ($InstallingShell) {
        Install-BinaryWithHotSwap -SourceExe $SourceShellExe -TargetPath $TargetShellExe -BinDir $PluginBinDir
    } elseif ($HasShell) {
        Get-ChildItem -LiteralPath $PluginBinDir -Filter "agyrs-shell.exe.old.*" -ErrorAction SilentlyContinue | ForEach-Object {
            Remove-Item -LiteralPath $_.FullName -Force -ErrorAction SilentlyContinue
        }
    }

    if (Test-Path -LiteralPath $SourceManifestPath) {
        Copy-Item -LiteralPath $SourceManifestPath -Destination $TargetManifestPath -Force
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
            -CodeBinPath $TargetExe `
            -IncludeShell $HasShell `
            -ShellBinPath $TargetShellExe `
            -ToolsFilter $ShellToolList `
            -EagerTools $ShellEagerList `
            -BashPath $ResolvedShellBash
        Write-Utf8NoBom -Path $TargetMcpConfig -Content $rendered
    } elseif ($InstallingShell -and (Test-Path -LiteralPath $TargetMcpConfig -PathType Leaf)) {
        $existingMcpRaw = Get-Content -LiteralPath $TargetMcpConfig -Raw -Encoding UTF8
        if ($existingMcpRaw -notmatch '"shell"\s*:') {
            Write-Host "Note: existing mcp_config.json preserved (missing 'shell' entry); pass -ForceTemplates to re-render with shell." -ForegroundColor Yellow
        }
    }

    if ((Test-Path -LiteralPath $SourceHooksTemplate) -and ($ForceTemplates -or -not (Test-Path -LiteralPath $TargetHooksConfig))) {
        Write-Host "==> Rendering hooks.json -> $TargetHooksConfig" -ForegroundColor Cyan
        $rendered = (Get-Content -LiteralPath $SourceHooksTemplate -Raw -Encoding UTF8).Replace("__AGYRS_BIN_CMD__", $jsonHookBin)
        Write-Utf8NoBom -Path $TargetHooksConfig -Content $rendered
    }

    if (-not $SkipSkills -and (Test-Path -LiteralPath $SourceSkillsDir)) {
        Write-Host "==> Syncing skills/ -> $TargetSkillsDir" -ForegroundColor Cyan
        [System.IO.Directory]::CreateDirectory($TargetSkillsDir) | Out-Null
        $sourceSkillNames = @{}
        Get-ChildItem -LiteralPath $SourceSkillsDir -Directory | ForEach-Object {
            if ((-not $HasShell) -and ($_.Name -eq "agyrs-shell")) {
                return
            }
            $sourceSkillNames[$_.Name] = $true
            $destSkill = Join-Path $TargetSkillsDir $_.Name
            Sync-DirectoryInPlace -SourceDir $_.FullName -DestDir $destSkill
        }
        Get-ChildItem -LiteralPath $TargetSkillsDir -Directory | ForEach-Object {
            if (-not $sourceSkillNames.ContainsKey($_.Name)) {
                Write-Host "    Removing stale skill: $($_.Name)" -ForegroundColor DarkYellow
                Remove-Item -LiteralPath $_.FullName -Recurse -Force
            }
        }
    }

    $RulesCustomized = $false
    if (-not $SkipRules -and (Test-Path -LiteralPath $EffectiveRulePath -PathType Leaf)) {
        Write-Host "==> Syncing rules/ -> $TargetRulesDir" -ForegroundColor Cyan
        [System.IO.Directory]::CreateDirectory($TargetRulesDir) | Out-Null
        $oldHashes = Read-RulesHashManifest -Path $TargetRulesManifest
        $newHashes = @{}
        $ruleName = "AGENTS.md"
        $destRule = Join-Path $TargetRulesDir $ruleName
        $srcHash = Get-FileSha256Hex -Path $EffectiveRulePath

        if (-not (Test-Path -LiteralPath $destRule)) {
            Copy-Item -LiteralPath $EffectiveRulePath -Destination $destRule -Force
            $newHashes[$ruleName] = $srcHash
        } elseif (Test-Path -LiteralPath $destRule -PathType Container) {
            Remove-Item -LiteralPath $destRule -Recurse -Force
            Copy-Item -LiteralPath $EffectiveRulePath -Destination $destRule -Force
            $newHashes[$ruleName] = $srcHash
        } else {
            $dstHash = Get-FileSha256Hex -Path $destRule
            if ($dstHash -eq $srcHash) {
                $newHashes[$ruleName] = $srcHash
            } elseif ($ForceRules) {
                Write-Host "    Overwriting rule (-ForceRules): $ruleName" -ForegroundColor DarkYellow
                Copy-Item -LiteralPath $EffectiveRulePath -Destination $destRule -Force
                $newHashes[$ruleName] = $srcHash
            } elseif ($oldHashes.ContainsKey($ruleName) -and $oldHashes[$ruleName] -eq $dstHash) {
                Write-Host "    Upgrading unmodified default rule: $ruleName" -ForegroundColor Cyan
                Copy-Item -LiteralPath $EffectiveRulePath -Destination $destRule -Force
                $newHashes[$ruleName] = $srcHash
            } else {
                Write-Host "    Preserving customized rule: $ruleName (pass -ForceRules to overwrite)" -ForegroundColor Yellow
                $RulesCustomized = $true
                if ($oldHashes.ContainsKey($ruleName)) {
                    $newHashes[$ruleName] = $oldHashes[$ruleName]
                }
            }
        }

        Get-ChildItem -LiteralPath $TargetRulesDir | ForEach-Object {
            if ($_.Name -ne $ruleName) {
                Write-Host "    Removing stale rule entry: $($_.Name)" -ForegroundColor DarkYellow
                Remove-Item -LiteralPath $_.FullName -Recurse -Force
            }
        }
        Write-RulesHashManifest -Path $TargetRulesManifest -Hashes $newHashes
    } elseif ($SkipRules) {
        $destRule = Join-Path $TargetRulesDir "AGENTS.md"
        if (Test-Path -LiteralPath $destRule -PathType Leaf) {
            if (Test-Path -LiteralPath $EffectiveRulePath -PathType Leaf) {
                $dstNorm = Get-NormalizedFileSha256Hex -Path $destRule
                $srcNorm = Get-NormalizedFileSha256Hex -Path $EffectiveRulePath
                if ($dstNorm -ne $srcNorm) {
                    $RulesCustomized = $true
                }
            } elseif (Test-Path -LiteralPath $TargetInstallManifest -PathType Leaf) {
                try {
                    $prevManifest = Get-Content -LiteralPath $TargetInstallManifest -Raw -Encoding UTF8 | ConvertFrom-Json
                    if ($prevManifest.rules_customized -eq $true) {
                        $RulesCustomized = $true
                    }
                } catch {}
            }
        }
    }

    Write-Host "==> Running smoke checks against installed binaries" -ForegroundColor Cyan
    $ver = (& $TargetExe --version) -join " "
    if ($LASTEXITCODE -ne 0) {
        throw "Smoke check failed: agyrs --version exited with $LASTEXITCODE"
    }
    $ver = $ver.Trim()
    Write-Host "    $ver" -ForegroundColor Green
    $codeBuildInfo = Try-GetBinaryBuildInfo -ExePath $TargetExe

    $null = & $TargetExe snapshot $RepoRoot --max-bytes 1200
    if ($LASTEXITCODE -ne 0) {
        throw "Smoke check failed: agyrs snapshot exited with $LASTEXITCODE"
    }

    $shellVer = $null
    $shellBuildInfo = $null
    if ($HasShell -and (Test-Path -LiteralPath $TargetShellExe -PathType Leaf)) {
        $shellVerRaw = & $TargetShellExe --version
        if ($LASTEXITCODE -ne 0 -or [string]::IsNullOrWhiteSpace(($shellVerRaw -join ""))) {
            throw "Smoke check failed: agyrs-shell --version exited with $LASTEXITCODE"
        }
        $shellVer = ($shellVerRaw -join " ").Trim()
        Write-Host "    $shellVer" -ForegroundColor Green
        $shellBuildInfo = Try-GetBinaryBuildInfo -ExePath $TargetShellExe
    }

    $pluginVerForManifest = $null
    if (Test-Path -LiteralPath $TargetManifestPath -PathType Leaf) {
        try {
            $pluginVerForManifest = [string](Get-Content -LiteralPath $TargetManifestPath -Raw -Encoding UTF8 | ConvertFrom-Json).version
        } catch {
            $pluginVerForManifest = $null
        }
    }
    $binariesMap = [ordered]@{
        agyrs = [ordered]@{
            path = "bin/agyrs.exe"
            sha256 = Get-FileSha256Hex -Path $TargetExe
            bytes = (Get-Item -LiteralPath $TargetExe).Length
            version = $ver
            build_info = $codeBuildInfo
        }
    }
    if ($HasShell -and (Test-Path -LiteralPath $TargetShellExe -PathType Leaf)) {
        $binariesMap["agyrs_shell"] = [ordered]@{
            path = "bin/agyrs-shell.exe"
            sha256 = Get-FileSha256Hex -Path $TargetShellExe
            bytes = (Get-Item -LiteralPath $TargetShellExe).Length
            version = $shellVer
            build_info = $shellBuildInfo
        }
    }
    $bundleFp = Collect-ManagedFileFingerprints -InstallDir $PluginDir
    $installManifestObj = [ordered]@{
        schema_version = 1
        plugin_name = "agyrs"
        plugin_version = $pluginVerForManifest
        mode = if ($HasShell) { "unified" } else { "code-only" }
        synced_at = (Get-Date).ToUniversalTime().ToString("yyyy-MM-ddTHH:mm:ssZ")
        source = Get-SourceGitInfo -RootDir $RepoRoot -IsRepo $HasCargoToml
        binaries = $binariesMap
        bundle_sha256 = $bundleFp.bundle_sha256
        rules_customized = $RulesCustomized
        managed_files = $bundleFp.files
    }
    $manifestJson = ($installManifestObj | ConvertTo-Json -Depth 10).Replace("`r`n", "`n") + "`n"
    Write-Utf8NoBom -Path $TargetInstallManifest -Content $manifestJson
    Write-Host "==> Wrote install manifest -> $TargetInstallManifest (bundle=$($bundleFp.bundle_sha256.Substring(0, 12)))" -ForegroundColor Cyan

    Write-Host "Plugin sync completed cleanly." -ForegroundColor Green
} finally {
    Pop-Location
}
