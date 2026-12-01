import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { performance } from "node:perf_hooks";

function findWindowsShell() {
  for (const exe of ["pwsh", "powershell"]) {
    try {
      execFileSync(exe, ["-NoProfile", "-Command", "$PSVersionTable.PSVersion.ToString()"], {
        stdio: "ignore",
        timeout: 15_000,
      });
      return exe;
    } catch {
      // Try next PowerShell host.
    }
  }
  throw new Error("Neither `pwsh` nor `powershell` was found in PATH on Windows");
}

function runSyncScript({
  repoRoot,
  cwd = repoRoot,
  pluginDir,
  binPath = "",
  gitbashBinPath = "",
  gitbashSkillPath = "",
  gitbashTools = "",
  gitbashEagerTools = "",
  gitbashBashPath = "",
  skipChecks = true,
  dryRun = false,
  forceTemplates = false,
  forceRules = false,
}) {
  if (process.platform === "win32") {
    const shell = findWindowsShell();
    const script = path.join(repoRoot, "scripts", "sync-plugin.ps1");
    const args = [
      "-NoProfile",
      ...(shell === "powershell" ? ["-ExecutionPolicy", "Bypass"] : []),
      "-File",
      script,
      "-PluginDir",
      pluginDir,
    ];
    if (binPath) {
      args.push("-BinaryPath", binPath);
    }
    if (gitbashBinPath) {
      args.push("-GitbashBinaryPath", gitbashBinPath);
    }
    if (gitbashSkillPath) {
      args.push("-GitbashSkillPath", gitbashSkillPath);
    }
    if (gitbashTools) {
      args.push("-GitbashTools", gitbashTools);
    }
    if (gitbashEagerTools) {
      args.push("-GitbashEagerTools", gitbashEagerTools);
    }
    if (gitbashBashPath) {
      args.push("-GitbashBashPath", gitbashBashPath);
    }
    if (skipChecks) args.push("-SkipChecks");
    if (dryRun) args.push("-DryRun");
    if (forceTemplates) args.push("-ForceTemplates");
    if (forceRules) args.push("-ForceRules");
    const stdout = execFileSync(shell, args, {
      cwd,
      encoding: "utf8",
      timeout: 60_000,
      stdio: ["ignore", "pipe", "pipe"],
    });
    return stdout;
  }

  const script = path.join(repoRoot, "scripts", "install-plugin.sh");
  const args = [script, "--plugin-dir", pluginDir];
  if (binPath) {
    args.push("--binary", binPath);
  }
  if (skipChecks) args.push("--skip-checks");
  if (dryRun) args.push("--dry-run");
  if (forceTemplates) args.push("--force-templates");
  if (forceRules) args.push("--force-rules");
  const stdout = execFileSync("bash", args, {
    cwd,
    encoding: "utf8",
    timeout: 60_000,
    stdio: ["ignore", "pipe", "pipe"],
  });
  return stdout;
}

function sha256File(filePath) {
  return crypto.createHash("sha256").update(fs.readFileSync(filePath)).digest("hex");
}

function assertNoUtf8Bom(filePath) {
  const buf = fs.readFileSync(filePath);
  assert.ok(
    !(buf.length >= 3 && buf[0] === 0xef && buf[1] === 0xbb && buf[2] === 0xbf),
    `Expected UTF-8 without BOM: ${filePath}`,
  );
  return buf;
}

function readJsonNoBom(filePath) {
  const buf = assertNoUtf8Bom(filePath);
  const raw = buf.toString("utf8");
  return { raw, parsed: JSON.parse(raw) };
}

function spawnExclusiveFileLockWindows(filePath) {
  const shell = findWindowsShell();
  const cmd = [
    "$fs = [System.IO.File]::Open($env:AGY_LOCK_PATH, [System.IO.FileMode]::Open, [System.IO.FileAccess]::ReadWrite, [System.IO.FileShare]::None)",
    "try { [Console]::Out.WriteLine('LOCKED'); [Console]::Out.Flush(); [void][Console]::In.ReadLine() } finally { $fs.Dispose() }",
  ].join("; ");
  return new Promise((resolve, reject) => {
    const child = spawn(shell, ["-NoProfile", "-Command", cmd], {
      env: { ...process.env, AGY_LOCK_PATH: filePath },
      stdio: ["pipe", "pipe", "pipe"],
      windowsHide: true,
    });
    let stdout = "";
    let stderr = "";
    let settled = false;
    const timer = setTimeout(() => {
      if (!settled) {
        settled = true;
        try {
          child.kill();
        } catch {}
        reject(new Error(`Timed out waiting for exclusive lock on ${filePath}. stderr=${stderr}`));
      }
    }, 15_000);

    child.on("error", (err) => {
      if (!settled) {
        settled = true;
        clearTimeout(timer);
        reject(err);
      }
    });

    child.stderr.setEncoding("utf8");
    child.stderr.on("data", (chunk) => {
      stderr += chunk;
    });

    child.stdout.setEncoding("utf8");
    child.stdout.on("data", (chunk) => {
      stdout += chunk;
      if (!settled && stdout.includes("LOCKED")) {
        settled = true;
        clearTimeout(timer);
        resolve(child);
      }
    });

    child.once("exit", (code) => {
      if (!settled) {
        settled = true;
        clearTimeout(timer);
        reject(new Error(`Exclusive lock helper exited early (${code}). stderr=${stderr}`));
      }
    });
  });
}

function spawnLockedMcpProcess(exePath) {
  return new Promise((resolve, reject) => {
    const child = spawn(exePath, ["mcp"], {
      stdio: ["pipe", "pipe", "pipe"],
      windowsHide: true,
    });
    let buf = "";
    let settled = false;
    const timer = setTimeout(() => {
      if (!settled) {
        settled = true;
        try {
          child.kill();
        } catch {}
        reject(new Error(`Timed out waiting for initialize from ${exePath}`));
      }
    }, 15_000);

    child.on("error", (err) => {
      if (!settled) {
        settled = true;
        clearTimeout(timer);
        reject(err);
      }
    });

    child.stdout.setEncoding("utf8");
    child.stdout.on("data", (chunk) => {
      buf += chunk;
      const nl = buf.indexOf("\n");
      if (nl !== -1 && !settled) {
        const line = buf.slice(0, nl).trim();
        if (line) {
          const msg = JSON.parse(line);
          if (msg.id === 1 && msg.result) {
            settled = true;
            clearTimeout(timer);
            resolve(child);
          }
        }
      }
    });

    const req = JSON.stringify({
      jsonrpc: "2.0",
      id: 1,
      method: "initialize",
      params: {
        protocolVersion: "2024-11-05",
        capabilities: {},
        clientInfo: { name: "s11-lock-holder", version: "1.0" },
      },
    });
    child.stdin.write(`${req}\n`);
  });
}

function stopChild(child) {
  if (!child) return Promise.resolve();
  return new Promise((resolve) => {
    if (child.exitCode !== null || child.killed) {
      resolve();
      return;
    }
    const timer = setTimeout(() => {
      try {
        child.kill("SIGKILL");
      } catch {}
    }, 3_000);
    child.once("exit", () => {
      clearTimeout(timer);
      resolve();
    });
    try {
      child.stdin.end();
    } catch {}
    try {
      child.kill();
    } catch {}
  });
}

/**
 * S11: End-to-end verification of `scripts/sync-plugin.ps1` (Windows) and
 * `scripts/install-plugin.sh` (macOS/Linux) in an isolated temp directory with
 * spaces in its path — never touching the user's real plugin installation.
 */
export async function s11PluginPackagingAndSync({ repoRoot, binPath, makeTmpDir }) {
  const t0 = performance.now();
  const baseTmp = fs.realpathSync.native(makeTmpDir("s11-plugin"));
  // Intentionally include spaces in the target path to verify quoting & JSON escaping.
  const pluginDir = path.join(baseTmp, "agy fast plugin dir");
  const binName = process.platform === "win32" ? "agy-fast.exe" : "agy-fast";
  const targetBin = path.join(pluginDir, "bin", binName);
  const mcpConfigPath = path.join(pluginDir, "mcp_config.json");
  const hooksConfigPath = path.join(pluginDir, "hooks.json");

  const targetRulesPath = path.join(pluginDir, "rules", "AGENTS.md");
  const rulesManifestPath = path.join(pluginDir, ".rules-sha256");
  const repoDefaultRuleRaw = fs.readFileSync(path.join(repoRoot, "rules", "AGENTS.md"), "utf8");

  let lockHolder = null;
  let sourceLockHolder = null;
  try {
    // 1. Dry-run must not create or modify any target files.
    const dryOut = runSyncScript({ repoRoot, pluginDir, binPath, dryRun: true });
    assert.ok(dryOut.includes("[DryRun]"), `Expected [DryRun] output, got:\n${dryOut}`);
    assert.ok(
      dryOut.includes(".rules-sha256"),
      `Expected [DryRun] rules preservation hint, got:\n${dryOut}`,
    );
    assert.equal(fs.existsSync(pluginDir), false, "DryRun must not create target pluginDir");

    // 2. First install into spaced path: renders valid UTF-8 (no BOM) JSON & syncs assets/rules/skills.
    runSyncScript({ repoRoot, pluginDir, binPath });

    assert.ok(fs.existsSync(targetBin), `Missing installed binary: ${targetBin}`);
    assert.ok(fs.existsSync(path.join(pluginDir, "plugin.json")), "Missing plugin.json");
    assert.ok(fs.existsSync(path.join(pluginDir, "LICENSE")), "Missing LICENSE");
    assert.ok(fs.existsSync(path.join(pluginDir, "assets", "logo.svg")), "Missing assets/logo.svg");
    assert.ok(fs.existsSync(targetRulesPath), "Missing rules/AGENTS.md");
    assert.ok(fs.existsSync(rulesManifestPath), "Missing .rules-sha256 manifest in plugin root");
    assert.equal(
      fs.existsSync(path.join(pluginDir, "rules", ".rules-sha256")),
      false,
      ".rules-sha256 must NOT live inside rules/ where the host would load it as a rule",
    );
    assertNoUtf8Bom(rulesManifestPath);
    assert.ok(
      fs.existsSync(path.join(pluginDir, "skills", "agy-fast-cli", "SKILL.md")),
      "Missing synced skill",
    );

    const { raw: mcpRaw, parsed: mcpJson } = readJsonNoBom(mcpConfigPath);
    assert.ok(!mcpRaw.includes("__AGY_FAST_BIN__"), "Unrendered __AGY_FAST_BIN__ placeholder");
    assert.equal(mcpJson.mcpServers.fast.command, targetBin);

    const { raw: hooksRaw, parsed: hooksJson } = readJsonNoBom(hooksConfigPath);
    assert.ok(!hooksRaw.includes("__AGY_FAST_BIN_CMD__"), "Unrendered __AGY_FAST_BIN_CMD__ placeholder");
    assert.equal(
      hooksJson["agy-fast-snapshot"].SessionStart[0].command,
      `"${targetBin}" session-start`,
      "Spaced binary path must be quoted inside hooks.json command",
    );

    // 3. Upgrade preserves custom user configs & customized rules, removes stale skills/rules,
    //    and on Windows hot-swaps the binary even while an old MCP process locks it.
    const customMcp = JSON.stringify({ customUserConfig: true, marker: "keep-mcp" }, null, 2);
    const customHooks = JSON.stringify({ customUserHooks: true, marker: "keep-hooks" }, null, 2);
    const customRule = "# Custom User Rules\nKeep my local tool routing preferences.\n";
    fs.writeFileSync(mcpConfigPath, customMcp, "utf8");
    fs.writeFileSync(hooksConfigPath, customHooks, "utf8");
    fs.writeFileSync(targetRulesPath, customRule, "utf8");

    const staleSkillDir = path.join(pluginDir, "skills", "stale-obsolete-skill");
    const staleRulePath = path.join(pluginDir, "rules", "STALE_RULE.md");
    fs.mkdirSync(staleSkillDir, { recursive: true });
    fs.writeFileSync(path.join(staleSkillDir, "SKILL.md"), "# stale\n", "utf8");
    fs.writeFileSync(staleRulePath, "# stale\n", "utf8");

    let lockedHotSwapTested = false;
    if (process.platform === "win32") {
      lockHolder = await spawnLockedMcpProcess(targetBin);
      lockedHotSwapTested = true;
    }

    const upgradeOut = runSyncScript({ repoRoot, pluginDir, binPath });

    assert.equal(
      fs.readFileSync(mcpConfigPath, "utf8"),
      customMcp,
      "Upgrade without force-templates must preserve existing mcp_config.json",
    );
    assert.equal(
      fs.readFileSync(hooksConfigPath, "utf8"),
      customHooks,
      "Upgrade without force-templates must preserve existing hooks.json",
    );
    assert.equal(
      fs.readFileSync(targetRulesPath, "utf8"),
      customRule,
      "Upgrade without force-rules must preserve locally customized rules/AGENTS.md",
    );
    assert.ok(
      upgradeOut.includes("Preserving customized rule: AGENTS.md"),
      `Expected customized rule preservation message, got:\n${upgradeOut}`,
    );
    assert.equal(fs.existsSync(staleSkillDir), false, "Upgrade must remove stale skill directory");
    assert.equal(fs.existsSync(staleRulePath), false, "Upgrade must remove stale rule file");

    if (lockHolder) {
      const binEntries = fs.readdirSync(path.join(pluginDir, "bin"));
      assert.ok(
        binEntries.some((name) => name.startsWith("agy-fast.exe.old.")),
        `Expected locked previous binary backup in bin/, saw: ${binEntries.join(", ")}`,
      );
      await stopChild(lockHolder);
      lockHolder = null;
    }

    // 4. Force-templates + force-rules overwrites custom configs/rules and cleans up prior Windows `.old.*` backups.
    runSyncScript({ repoRoot, pluginDir, binPath, forceTemplates: true, forceRules: true });

    const { parsed: reRenderedMcp } = readJsonNoBom(mcpConfigPath);
    assert.equal(reRenderedMcp.mcpServers.fast.command, targetBin);
    const { parsed: reRenderedHooks } = readJsonNoBom(hooksConfigPath);
    assert.equal(
      reRenderedHooks["agy-fast-snapshot"].SessionStart[0].command,
      `"${targetBin}" session-start`,
    );
    assert.equal(
      fs.readFileSync(targetRulesPath, "utf8"),
      repoDefaultRuleRaw,
      "force-rules must restore rules/AGENTS.md to the repository default",
    );

    if (process.platform === "win32") {
      const binEntriesAfter = fs.readdirSync(path.join(pluginDir, "bin"));
      assert.equal(
        binEntriesAfter.some((name) => name.startsWith("agy-fast.exe.old.")),
        false,
        `Stale .old.* binaries should be cleaned on subsequent sync, saw: ${binEntriesAfter.join(", ")}`,
      );
    }

    // 5. Simulated prebuilt release archive (no Cargo.toml):
    //    auto-detects sibling binary without passing --binary/-BinaryPath or --skip-checks/-SkipChecks,
    //    resolves relative --plugin-dir/-PluginDir against caller cwd (including spaces & [brackets]),
    //    and auto-upgrades unmodified default rules when upstream rule changes.
    const releasePkgDir = path.join(baseTmp, "release-pkg");
    fs.mkdirSync(releasePkgDir, { recursive: true });
    const pkgSiblingBin = path.join(releasePkgDir, binName);
    fs.copyFileSync(binPath, pkgSiblingBin);
    if (process.platform !== "win32") {
      fs.chmodSync(pkgSiblingBin, 0o755);
    }
    fs.copyFileSync(path.join(repoRoot, "LICENSE"), path.join(releasePkgDir, "LICENSE"));
    for (const dirName of ["plugin", "rules", "skills", "scripts"]) {
      fs.cpSync(path.join(repoRoot, dirName), path.join(releasePkgDir, dirName), { recursive: true });
    }
    assert.equal(
      fs.existsSync(path.join(releasePkgDir, "Cargo.toml")),
      false,
      "Simulated release package must not contain Cargo.toml",
    );

    const callerCwd = path.join(baseTmp, "caller-workdir");
    fs.mkdirSync(callerCwd, { recursive: true });
    const relPluginDir = path.join("nested", "rel [v1] plugin");
    const expectedAbsPluginDir = path.resolve(callerCwd, relPluginDir);
    const expectedAbsBin = path.join(expectedAbsPluginDir, "bin", binName);

    const releaseInstallOut = runSyncScript({
      repoRoot: releasePkgDir,
      cwd: callerCwd,
      pluginDir: relPluginDir,
      binPath: "",
      skipChecks: false,
    });
    assert.ok(
      releaseInstallOut.includes("Auto-detected prebuilt binary"),
      `Expected sibling binary auto-detection message, got:\n${releaseInstallOut}`,
    );
    assert.ok(fs.existsSync(expectedAbsBin), `Missing auto-detected installed binary: ${expectedAbsBin}`);
    assert.ok(
      fs.existsSync(path.join(expectedAbsPluginDir, "assets", "logo.svg")),
      "Assets copy must work for paths containing [brackets] and spaces",
    );

    const { parsed: relMcp } = readJsonNoBom(path.join(expectedAbsPluginDir, "mcp_config.json"));
    assert.equal(
      relMcp.mcpServers.fast.command,
      expectedAbsBin,
      "Relative pluginDir must resolve to absolute command path in mcp_config.json",
    );
    const { parsed: relHooks } = readJsonNoBom(path.join(expectedAbsPluginDir, "hooks.json"));
    assert.equal(
      relHooks["agy-fast-snapshot"].SessionStart[0].command,
      `"${expectedAbsBin}" session-start`,
    );

    // Unmodified default rule auto-upgrades cleanly when upstream package rule updates.
    const updatedRuleV2 = `${repoDefaultRuleRaw}\n<!-- upgraded-rule-v2 -->\n`;
    fs.writeFileSync(path.join(releasePkgDir, "rules", "AGENTS.md"), updatedRuleV2, "utf8");
    const ruleAutoUpgradeOut = runSyncScript({
      repoRoot: releasePkgDir,
      cwd: callerCwd,
      pluginDir: relPluginDir,
      binPath: "",
      skipChecks: false,
    });
    assert.ok(
      ruleAutoUpgradeOut.includes("Upgrading unmodified default rule: AGENTS.md"),
      `Expected unmodified default rule auto-upgrade message, got:\n${ruleAutoUpgradeOut}`,
    );
    assert.equal(
      fs.readFileSync(path.join(expectedAbsPluginDir, "rules", "AGENTS.md"), "utf8"),
      updatedRuleV2,
      "Unmodified default rule should auto-upgrade without force-rules",
    );

    // On Unix, verify missing option values fail cleanly with exit code 2 (not unbound $2).
    if (process.platform !== "win32") {
      const shScript = path.join(repoRoot, "scripts", "install-plugin.sh");
      for (const flag of ["--plugin-dir", "--binary"]) {
        let missingErr = null;
        try {
          execFileSync("bash", [shScript, flag], {
            cwd: repoRoot,
            encoding: "utf8",
            stdio: ["ignore", "pipe", "pipe"],
          });
        } catch (err) {
          missingErr = err;
        }
        assert.ok(missingErr, `Expected ${flag} with missing value to fail`);
        assert.equal(missingErr.status, 2, `Expected exit 2 for missing ${flag} value`);
        assert.ok(
          String(missingErr.stderr || "").includes(`requires a non-empty`),
          `Expected friendly missing-value message for ${flag}, got: ${missingErr.stderr}`,
        );
      }
    }

    // 6. Windows copy-failure fault injection: when Copy-Item throws while replacing an active
    //    binary, sync-plugin.ps1 catch block must restore the renamed .old.* backup to targetBin.
    let rollbackFaultInjected = false;
    if (process.platform === "win32") {
      const originalHash = sha256File(targetBin);
      const lockedSourceExe = path.join(baseTmp, "unreadable-source.exe");
      fs.writeFileSync(lockedSourceExe, "corrupted-locked-payload", "utf8");

      sourceLockHolder = await spawnExclusiveFileLockWindows(lockedSourceExe);

      let copyErr = null;
      try {
        runSyncScript({ repoRoot, pluginDir, binPath: lockedSourceExe });
      } catch (err) {
        copyErr = err;
      } finally {
        await stopChild(sourceLockHolder);
        sourceLockHolder = null;
      }

      assert.ok(copyErr, "Expected sync-plugin.ps1 to fail when source binary is exclusively locked");
      assert.notEqual(copyErr.status, 0, "Expected non-zero exit code on binary copy failure");
      assert.ok(fs.existsSync(targetBin), "Catch rollback must restore target binary after copy failure");
      assert.equal(
        sha256File(targetBin),
        originalHash,
        "Restored binary after copy failure must match pre-failure backup byte-for-byte",
      );
      const binEntriesAfterRollback = fs.readdirSync(path.join(pluginDir, "bin"));
      assert.equal(
        binEntriesAfterRollback.some((name) => name.startsWith("agy-fast.exe.old.")),
        false,
        `Rollback must move .old.* backup back to targetBin with no backup left behind, saw: ${binEntriesAfterRollback.join(", ")}`,
      );
      const verOut = execFileSync(targetBin, ["--version"], {
        encoding: "utf8",
        stdio: ["ignore", "pipe", "pipe"],
      });
      assert.match(verOut.trim(), /^agy-fast \d+\.\d+\.\d+$/);
      rollbackFaultInjected = true;
    }

    // 7. Windows dual-binary companion mode (-GitbashBinaryPath):
    //    auto-detects assets/SKILL.md, renders dual-server mcp_config.json, uses plugin/AGENTS.gitbash.md,
    //    hot-swaps locked gitbash-mcp.exe, supports --eager-tools none, preserves companion skill/rule
    //    across subsequent standalone agy-fast upgrades, validates tool names, and rolls back on copy failure.
    let gitbashBundleTested = false;
    let gitbashLockHolder = null;
    if (process.platform === "win32") {
      try {
        const repoGitbashRuleRaw = fs.readFileSync(
          path.join(repoRoot, "plugin", "AGENTS.gitbash.md"),
          "utf8",
        );
        const gbSourceRepo = path.join(baseTmp, "gitbash source repo");
        const gbSourceExe = path.join(gbSourceRepo, "target", "release", "gitbash-mcp.exe");
        const gbSourceSkill = path.join(gbSourceRepo, "assets", "SKILL.md");
        fs.mkdirSync(path.dirname(gbSourceExe), { recursive: true });
        fs.mkdirSync(path.dirname(gbSourceSkill), { recursive: true });
        // Reuse agy-fast binary as a self-contained executable stub supporting `--version` and MCP `initialize`.
        fs.copyFileSync(binPath, gbSourceExe);
        const skillMarker = "---\nname: gitbash-mcp\ndescription: test companion skill\n---\n# gitbash-mcp test\n";
        fs.writeFileSync(gbSourceSkill, skillMarker, "utf8");

        const unifiedDir = path.join(baseTmp, "agy $& $$ fast unified dir");
        const unifiedFastBin = path.join(unifiedDir, "bin", "agy-fast.exe");
        const unifiedGbBin = path.join(unifiedDir, "bin", "gitbash-mcp.exe");
        const unifiedMcpPath = path.join(unifiedDir, "mcp_config.json");
        const unifiedSkillPath = path.join(unifiedDir, "skills", "gitbash-mcp", "SKILL.md");
        const unifiedRulePath = path.join(unifiedDir, "rules", "AGENTS.md");

        runSyncScript({
          repoRoot,
          pluginDir: unifiedDir,
          binPath,
          gitbashBinPath: gbSourceExe,
        });

        assert.ok(fs.existsSync(unifiedFastBin), "Missing unified agy-fast.exe");
        assert.ok(fs.existsSync(unifiedGbBin), "Missing unified gitbash-mcp.exe");
        assert.equal(
          fs.readFileSync(unifiedSkillPath, "utf8"),
          skillMarker,
          "Companion assets/SKILL.md should auto-detect and sync into skills/gitbash-mcp/SKILL.md",
        );
        assert.equal(
          fs.readFileSync(unifiedRulePath, "utf8"),
          repoGitbashRuleRaw,
          "Unified bundle should install plugin/AGENTS.gitbash.md into rules/AGENTS.md",
        );

        const { parsed: unifiedManifest } = readJsonNoBom(path.join(unifiedDir, "plugin.json"));
        assert.ok(
          String(unifiedManifest.description || "").includes("gitbash-mcp"),
          "Unified plugin.json description should advertise bundled gitbash-mcp",
        );

        const { parsed: unifiedMcp } = readJsonNoBom(unifiedMcpPath);
        assert.equal(unifiedMcp.mcpServers.fast.command, unifiedFastBin);
        assert.equal(unifiedMcp.mcpServers.gitbash.command, unifiedGbBin);
        assert.deepEqual(unifiedMcp.mcpServers.gitbash.args, [
          "--eager-tools",
          "exec,exec_batch,log_read",
        ]);
        assert.equal(unifiedMcp.mcpServers.gitbash.env.GITBASH_COMPACT_DEFAULT, "1");
        assert.equal(unifiedMcp.mcpServers.gitbash.env.GITBASH_REQUIRE_CWD, "1");
        assert.equal(unifiedMcp.mcpServers.gitbash.tools.exec.eager, true);
        assert.equal(unifiedMcp.mcpServers.gitbash.tools.exec_batch.eager, true);
        assert.equal(unifiedMcp.mcpServers.gitbash.tools.log_read.eager, true);

        // Hot-swap locked gitbash-mcp.exe and verify --tools + --eager-tools none rendering.
        gitbashLockHolder = await spawnLockedMcpProcess(unifiedGbBin);
        runSyncScript({
          repoRoot,
          pluginDir: unifiedDir,
          binPath,
          gitbashBinPath: gbSourceExe,
          gitbashTools: "exec,log_read,file_locks",
          gitbashEagerTools: "none",
          forceTemplates: true,
        });
        const unifiedBinEntries = fs.readdirSync(path.join(unifiedDir, "bin"));
        assert.ok(
          unifiedBinEntries.some((name) => name.startsWith("gitbash-mcp.exe.old.")),
          `Expected locked gitbash-mcp backup in bin/, saw: ${unifiedBinEntries.join(", ")}`,
        );
        const { parsed: lazyMcp } = readJsonNoBom(unifiedMcpPath);
        assert.deepEqual(lazyMcp.mcpServers.gitbash.args, [
          "--tools",
          "exec,log_read,file_locks",
          "--eager-tools",
          "none",
        ]);
        assert.equal(
          lazyMcp.mcpServers.gitbash.tools,
          undefined,
          "--eager-tools none should omit eager tools map",
        );
        await stopChild(gitbashLockHolder);
        gitbashLockHolder = null;

        // Subsequent standalone agy-fast upgrade must preserve bundled gitbash-mcp skill,
        // unified AGENTS.gitbash.md rule source, and plugin.json description, and clean `.old.*`.
        runSyncScript({ repoRoot, pluginDir: unifiedDir, binPath });
        assert.equal(
          fs.readFileSync(unifiedSkillPath, "utf8"),
          skillMarker,
          "Standalone upgrade must NOT delete bundled skills/gitbash-mcp/SKILL.md",
        );
        assert.equal(
          fs.readFileSync(unifiedRulePath, "utf8"),
          repoGitbashRuleRaw,
          "Standalone upgrade must NOT downgrade unified rules/AGENTS.md",
        );
        const { parsed: keptManifest } = readJsonNoBom(path.join(unifiedDir, "plugin.json"));
        assert.ok(String(keptManifest.description || "").includes("gitbash-mcp"));
        const unifiedBinAfterStandalone = fs.readdirSync(path.join(unifiedDir, "bin"));
        assert.equal(
          unifiedBinAfterStandalone.some((name) => name.startsWith("gitbash-mcp.exe.old.")),
          false,
          `Stale gitbash-mcp.exe.old.* should be cleaned on subsequent sync, saw: ${unifiedBinAfterStandalone.join(", ")}`,
        );

        // Unknown or blank -GitbashTools fails fast before mutating disk.
        for (const badTools of ["exec,totally_unknown_tool", " , "]) {
          let invalidToolErr = null;
          try {
            runSyncScript({
              repoRoot,
              pluginDir: unifiedDir,
              binPath,
              gitbashBinPath: gbSourceExe,
              gitbashTools: badTools,
            });
          } catch (err) {
            invalidToolErr = err;
          }
          assert.ok(invalidToolErr, `Invalid -GitbashTools (${badTools}) should fail fast`);
          assert.notEqual(invalidToolErr.status, 0);
        }

        // Copy-failure fault injection restores gitbash-mcp.exe byte-for-byte.
        const origGbHash = sha256File(unifiedGbBin);
        const lockedGbSrc = path.join(baseTmp, "unreadable-gitbash.exe");
        fs.writeFileSync(lockedGbSrc, "locked-gitbash-payload", "utf8");
        sourceLockHolder = await spawnExclusiveFileLockWindows(lockedGbSrc);
        let gbCopyErr = null;
        try {
          runSyncScript({
            repoRoot,
            pluginDir: unifiedDir,
            binPath,
            gitbashBinPath: lockedGbSrc,
          });
        } catch (err) {
          gbCopyErr = err;
        } finally {
          await stopChild(sourceLockHolder);
          sourceLockHolder = null;
        }
        assert.ok(gbCopyErr, "Locked gitbash-mcp source should fail copy");
        assert.equal(
          sha256File(unifiedGbBin),
          origGbHash,
          "Catch rollback must restore gitbash-mcp.exe byte-for-byte",
        );
        gitbashBundleTested = true;
      } finally {
        await stopChild(gitbashLockHolder);
      }
    }

    return {
      ok: true,
      platform: process.platform,
      lockedHotSwapTested,
      customRulesProtected: true,
      releaseAutoDetectTested: true,
      rollbackFaultInjected,
      gitbashBundleTested,
      elapsedMs: +(performance.now() - t0).toFixed(1),
    };
  } finally {
    await stopChild(lockHolder);
    await stopChild(sourceLockHolder);
    fs.rmSync(baseTmp, { recursive: true, force: true });
  }
}
