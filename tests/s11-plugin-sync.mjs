import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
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

function runSyncScript({ repoRoot, pluginDir, binPath, dryRun = false, forceTemplates = false }) {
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
      "-BinaryPath",
      binPath,
      "-SkipChecks",
    ];
    if (dryRun) args.push("-DryRun");
    if (forceTemplates) args.push("-ForceTemplates");
    const stdout = execFileSync(shell, args, {
      cwd: repoRoot,
      encoding: "utf8",
      timeout: 60_000,
      stdio: ["ignore", "pipe", "pipe"],
    });
    return stdout;
  }

  const script = path.join(repoRoot, "scripts", "install-plugin.sh");
  const args = [
    script,
    "--plugin-dir",
    pluginDir,
    "--binary",
    binPath,
    "--skip-checks",
  ];
  if (dryRun) args.push("--dry-run");
  if (forceTemplates) args.push("--force-templates");
  const stdout = execFileSync("bash", args, {
    cwd: repoRoot,
    encoding: "utf8",
    timeout: 60_000,
    stdio: ["ignore", "pipe", "pipe"],
  });
  return stdout;
}

function readJsonNoBom(filePath) {
  const buf = fs.readFileSync(filePath);
  assert.ok(
    !(buf.length >= 3 && buf[0] === 0xef && buf[1] === 0xbb && buf[2] === 0xbf),
    `Expected UTF-8 without BOM: ${filePath}`,
  );
  const raw = buf.toString("utf8");
  return { raw, parsed: JSON.parse(raw) };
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
  const baseTmp = makeTmpDir("s11-plugin");
  // Intentionally include spaces in the target path to verify quoting & JSON escaping.
  const pluginDir = path.join(baseTmp, "agy fast plugin dir");
  const binName = process.platform === "win32" ? "agy-fast.exe" : "agy-fast";
  const targetBin = path.join(pluginDir, "bin", binName);
  const mcpConfigPath = path.join(pluginDir, "mcp_config.json");
  const hooksConfigPath = path.join(pluginDir, "hooks.json");

  let lockHolder = null;
  try {
    // 1. Dry-run must not create or modify any target files.
    const dryOut = runSyncScript({ repoRoot, pluginDir, binPath, dryRun: true });
    assert.ok(dryOut.includes("[DryRun]"), `Expected [DryRun] output, got:\n${dryOut}`);
    assert.equal(fs.existsSync(pluginDir), false, "DryRun must not create target pluginDir");

    // 2. First install into spaced path: renders valid UTF-8 (no BOM) JSON & syncs assets/rules/skills.
    runSyncScript({ repoRoot, pluginDir, binPath });

    assert.ok(fs.existsSync(targetBin), `Missing installed binary: ${targetBin}`);
    assert.ok(fs.existsSync(path.join(pluginDir, "plugin.json")), "Missing plugin.json");
    assert.ok(fs.existsSync(path.join(pluginDir, "LICENSE")), "Missing LICENSE");
    assert.ok(fs.existsSync(path.join(pluginDir, "assets", "logo.svg")), "Missing assets/logo.svg");
    assert.ok(fs.existsSync(path.join(pluginDir, "rules", "AGENTS.md")), "Missing rules/AGENTS.md");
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

    // 3. Upgrade preserves custom user configs, removes stale skills/rules,
    //    and on Windows hot-swaps the binary even while an old MCP process locks it.
    const customMcp = JSON.stringify({ customUserConfig: true, marker: "keep-mcp" }, null, 2);
    const customHooks = JSON.stringify({ customUserHooks: true, marker: "keep-hooks" }, null, 2);
    fs.writeFileSync(mcpConfigPath, customMcp, "utf8");
    fs.writeFileSync(hooksConfigPath, customHooks, "utf8");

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

    runSyncScript({ repoRoot, pluginDir, binPath });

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

    // 4. Force-templates overwrites custom configs and cleans up prior Windows `.old.*` backups.
    runSyncScript({ repoRoot, pluginDir, binPath, forceTemplates: true });

    const { parsed: reRenderedMcp } = readJsonNoBom(mcpConfigPath);
    assert.equal(reRenderedMcp.mcpServers.fast.command, targetBin);
    const { parsed: reRenderedHooks } = readJsonNoBom(hooksConfigPath);
    assert.equal(
      reRenderedHooks["agy-fast-snapshot"].SessionStart[0].command,
      `"${targetBin}" session-start`,
    );

    if (process.platform === "win32") {
      const binEntriesAfter = fs.readdirSync(path.join(pluginDir, "bin"));
      assert.equal(
        binEntriesAfter.some((name) => name.startsWith("agy-fast.exe.old.")),
        false,
        `Stale .old.* binaries should be cleaned on subsequent sync, saw: ${binEntriesAfter.join(", ")}`,
      );
    }

    return {
      ok: true,
      platform: process.platform,
      lockedHotSwapTested,
      elapsedMs: +(performance.now() - t0).toFixed(1),
    };
  } finally {
    await stopChild(lockHolder);
    fs.rmSync(baseTmp, { recursive: true, force: true });
  }
}
