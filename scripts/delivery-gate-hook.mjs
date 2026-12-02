#!/usr/bin/env node
/**
 * Optional Antigravity `Stop` lifecycle hook for automatic workspace verification.
 *
 * Opt-in only (disabled by default): set `AGYRS_DELIVERY_GATE=1` to activate.
 * Configure in `.agents/hooks.json` under `"Stop"` with `type: "command"`.
 *
 * Behavior when enabled:
 * - Only intercepts normal turn endings (`terminationReason === "NO_TOOL_CALL"`),
 *   skipping error/canceled/budget stops and preventing loops via `continuationActive`
 *   and `AGYRS_DELIVERY_GATE_MAX_ROUNDS` (default 1).
 * - Resolves workspace-root `verify.ps1` / `verify.sh` (or `AGYRS_DELIVERY_GATE_SCRIPT`)
 *   and refuses symlinks escaping the workspace realpath.
 * - Prefers `agyrs verify` for noise compaction when available, otherwise runs the
 *   script directly with a bounded tail and wraps failures in a dynamic Markdown fence.
 */

import { spawnSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { pathToFileURL } from "node:url";

const DEFAULT_TIMEOUT_MS = 60_000;
const DEFAULT_MAX_OUTPUT_CHARS = 4_000;
const DEFAULT_MAX_ROUNDS = 1;

export function isEnabledFlag(raw) {
  if (typeof raw !== "string") return false;
  return /^(1|true|yes|on)$/i.test(raw.trim());
}

/**
 * Wraps `text` in a Markdown code fence whose backtick length strictly exceeds
 * the longest backtick run inside `text` (minimum 3), preventing embedded fences
 * from breaking the outer prompt/system message.
 */
export function fencedBlock(text, lang = "") {
  const body = String(text ?? "");
  let maxRun = 0;
  for (const m of body.matchAll(/`+/g)) {
    if (m[0].length > maxRun) maxRun = m[0].length;
  }
  const fence = "`".repeat(Math.max(3, maxRun + 1));
  const needsTrailingNl = body.length > 0 && !body.endsWith("\n");
  return `${fence}${lang}\n${body}${needsTrailingNl ? "\n" : ""}${fence}`;
}

export function isRealPathWithin(targetReal, rootReal, isWin = process.platform === "win32") {
  const rel = path.relative(
    isWin ? rootReal.toLowerCase() : rootReal,
    isWin ? targetReal.toLowerCase() : targetReal
  );
  return rel !== "" && !rel.startsWith("..") && !path.isAbsolute(rel);
}

/**
 * Finds a real Windows Git Bash executable while explicitly skipping
 * `System32\bash.exe` (the WSL stub that blocks/fails when no distro is installed).
 */
export function findWindowsBash(env = process.env, existsSync = fs.existsSync) {
  const candidates = [];
  if (env.AGYRS_SHELL_BASH) candidates.push(env.AGYRS_SHELL_BASH);
  const pf = env.ProgramFiles || "C:\\Program Files";
  const pf86 = env["ProgramFiles(x86)"] || "C:\\Program Files (x86)";
  const localApp = env.LOCALAPPDATA || "";
  candidates.push(
    path.join(pf, "Git", "usr", "bin", "bash.exe"),
    path.join(pf, "Git", "bin", "bash.exe"),
    path.join(pf86, "Git", "usr", "bin", "bash.exe"),
    path.join(pf86, "Git", "bin", "bash.exe")
  );
  if (localApp) {
    candidates.push(path.join(localApp, "Programs", "Git", "usr", "bin", "bash.exe"));
  }
  for (const c of candidates) {
    if (!c) continue;
    const lower = c.toLowerCase();
    if (lower.includes("\\system32\\bash.exe") || lower.includes("/system32/bash.exe")) {
      continue;
    }
    if (existsSync(c)) return c;
  }
  return null;
}

export function resolveSafeVerifyScript(cwd, env = process.env, platform = process.platform) {
  let rootReal;
  try {
    rootReal = fs.realpathSync(cwd);
  } catch {
    return null;
  }
  const explicit = typeof env.AGYRS_DELIVERY_GATE_SCRIPT === "string"
    ? env.AGYRS_DELIVERY_GATE_SCRIPT.trim()
    : "";
  const candidates = explicit
    ? [explicit]
    : platform === "win32"
      ? ["verify.ps1", "verify.sh"]
      : ["verify.sh", "verify.ps1"];

  for (const rel of candidates) {
    const abs = path.resolve(rootReal, rel);
    if (!fs.existsSync(abs)) continue;
    let targetReal;
    try {
      targetReal = fs.realpathSync(abs);
    } catch {
      continue;
    }
    if (!isRealPathWithin(targetReal, rootReal, platform === "win32")) {
      continue;
    }
    const stat = fs.statSync(targetReal);
    if (!stat.isFile()) continue;
    return {
      path: targetReal,
      displayName: path.relative(rootReal, targetReal).split(path.sep).join("/"),
      kind: targetReal.toLowerCase().endsWith(".ps1") ? "ps1" : "sh",
    };
  }
  return null;
}

function buildScriptInvocation(script, env = process.env, platform = process.platform) {
  if (script.kind === "ps1") {
    const shell = platform === "win32" ? "pwsh" : "pwsh";
    return {
      command: shell,
      fallbackCommand: platform === "win32" ? "powershell.exe" : null,
      args: ["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File", script.path],
    };
  }
  if (platform === "win32") {
    const bash = findWindowsBash(env);
    if (!bash) return null;
    return { command: bash, fallbackCommand: null, args: [script.path] };
  }
  return { command: "bash", fallbackCommand: null, args: [script.path] };
}

function truncateTail(text, maxChars) {
  const trimmed = String(text ?? "").trim();
  if (trimmed.length <= maxChars) return trimmed;
  return `... (truncated to last ${maxChars} chars)\n${trimmed.slice(-maxChars)}`;
}

function runVerifyScript(cwd, script, env = process.env, platform = process.platform) {
  const invocation = buildScriptInvocation(script, env, platform);
  if (!invocation) return null;

  const timeoutMs = Math.max(
    1_000,
    Number.parseInt(env.AGYRS_DELIVERY_GATE_TIMEOUT_MS || String(DEFAULT_TIMEOUT_MS), 10) ||
      DEFAULT_TIMEOUT_MS
  );
  const timeoutSec = Math.max(1, Math.ceil(timeoutMs / 1_000));
  const agyrsBin = typeof env.AGYRS_BIN === "string" && env.AGYRS_BIN.trim()
    ? env.AGYRS_BIN.trim()
    : null;

  const spawnOpts = {
    cwd,
    encoding: "utf8",
    timeout: timeoutMs,
    windowsHide: true,
    env: { ...env, CI: "1", NO_COLOR: "1" },
    maxBuffer: 4 * 1024 * 1024,
  };

  const execOnce = (cmd, args) => {
    if (agyrsBin && fs.existsSync(agyrsBin)) {
      const wrapped = spawnSync(
        agyrsBin,
        ["verify", "--timeout", String(timeoutSec), "--", cmd, ...args],
        spawnOpts
      );
      if (!wrapped.error) return wrapped;
    }
    return spawnSync(cmd, args, spawnOpts);
  };

  let res = execOnce(invocation.command, invocation.args);
  if (res.error && res.error.code === "ENOENT" && invocation.fallbackCommand) {
    res = execOnce(invocation.fallbackCommand, invocation.args);
  }
  if (res.error && res.error.code === "ENOENT") {
    return null;
  }
  const combined = [res.stdout || "", res.stderr || ""].filter(Boolean).join("\n");
  const timedOut = Boolean(res.error && res.error.code === "ETIMEDOUT");
  const ok = !res.error && res.status === 0;
  return {
    ok,
    exitCode: typeof res.status === "number" ? res.status : -1,
    timedOut,
    output: combined || (res.error ? String(res.error.message || res.error) : ""),
  };
}

/**
 * Evaluates an Antigravity `Stop` hook payload.
 * Returns `null` to allow the agent to stop, or `{ decision: "continue", reason }` to resume.
 */
export function evaluateStopInput(input, env = process.env, runner = runVerifyScript) {
  if (!isEnabledFlag(env.AGYRS_DELIVERY_GATE)) {
    return null;
  }
  if (!input || typeof input !== "object") {
    return null;
  }
  if (input.terminationReason && input.terminationReason !== "NO_TOOL_CALL") {
    return null;
  }
  const maxRounds = Math.max(
    1,
    Number.parseInt(env.AGYRS_DELIVERY_GATE_MAX_ROUNDS || String(DEFAULT_MAX_ROUNDS), 10) ||
      DEFAULT_MAX_ROUNDS
  );
  const execNum = typeof input.executionNum === "number" ? input.executionNum : 0;
  if (input.continuationActive && execNum >= maxRounds) {
    return null;
  }
  if (input.continuationActive && maxRounds <= 1) {
    return null;
  }
  const cwd = typeof input.cwd === "string" && input.cwd.trim() ? input.cwd.trim() : process.cwd();
  const script = resolveSafeVerifyScript(cwd, env);
  if (!script) {
    return null;
  }
  const result = runner(cwd, script, env);
  if (!result || result.ok) {
    return null;
  }
  const maxChars = Math.max(
    512,
    Number.parseInt(env.AGYRS_DELIVERY_GATE_MAX_CHARS || String(DEFAULT_MAX_OUTPUT_CHARS), 10) ||
      DEFAULT_MAX_OUTPUT_CHARS
  );
  const statusLabel = result.timedOut
    ? "timed out"
    : `exited with code ${result.exitCode}`;
  const snippet = truncateTail(result.output || "(no output)", maxChars);
  const reason = [
    `Delivery gate failed: \`${script.displayName}\` ${statusLabel}. Fix the failure and re-verify before finishing:`,
    fencedBlock(snippet, "text"),
  ].join("\n\n");
  return { decision: "continue", reason };
}

function main() {
  if (!isEnabledFlag(process.env.AGYRS_DELIVERY_GATE)) {
    return;
  }
  let raw = "";
  try {
    raw = fs.readFileSync(0, "utf8");
  } catch {
    return;
  }
  let input;
  try {
    input = raw.trim() ? JSON.parse(raw) : {};
  } catch {
    return;
  }
  const decision = evaluateStopInput(input, process.env);
  if (decision) {
    process.stdout.write(`${JSON.stringify(decision)}\n`);
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(path.resolve(process.argv[1])).href) {
  main();
}
