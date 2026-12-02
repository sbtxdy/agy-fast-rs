import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import {
  evaluateStopInput,
  fencedBlock,
  findWindowsBash,
  resolveSafeVerifyScript,
} from "./delivery-gate-hook.mjs";

test("fencedBlock dynamically exceeds embedded backtick runs", () => {
  const plain = fencedBlock("ok\n", "text");
  assert.equal(plain, "```text\nok\n```");

  const withTriple = fencedBlock("```js\nfail()\n```", "text");
  assert.ok(withTriple.startsWith("````text\n"));
  assert.ok(withTriple.endsWith("\n````"));

  const withQuad = fencedBlock("````\nboom\n````");
  assert.ok(withQuad.startsWith("`````\n"));
  assert.ok(withQuad.endsWith("\n`````"));
});

test("findWindowsBash skips System32 WSL stub and returns Git Bash", () => {
  const fakeEnv = {
    AGYRS_SHELL_BASH: "C:\\Windows\\System32\\bash.exe",
    ProgramFiles: "C:\\Program Files",
  };
  const found = findWindowsBash(fakeEnv, (p) =>
    p.toLowerCase().endsWith("\\git\\usr\\bin\\bash.exe") ||
    p.toLowerCase().endsWith("\\system32\\bash.exe")
  );
  assert.equal(found, "C:\\Program Files\\Git\\usr\\bin\\bash.exe");
});

test("evaluateStopInput respects opt-in flag, terminationReason, continuationActive, and runner outcome", () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), "agyrs-gate-"));
  try {
    fs.writeFileSync(path.join(tmp, "verify.sh"), "#!/usr/bin/env bash\nexit 0\n", "utf8");
    const envOn = { AGYRS_DELIVERY_GATE: "1" };

    // Disabled by default
    assert.equal(
      evaluateStopInput({ cwd: tmp, terminationReason: "NO_TOOL_CALL" }, {}),
      null
    );

    // Non-normal termination reasons are ignored
    assert.equal(
      evaluateStopInput({ cwd: tmp, terminationReason: "USER_CANCELED" }, envOn),
      null
    );

    // continuationActive prevents infinite Stop-hook loop under default maxRounds=1
    assert.equal(
      evaluateStopInput(
        { cwd: tmp, terminationReason: "NO_TOOL_CALL", continuationActive: true, executionNum: 1 },
        envOn
      ),
      null
    );

    // Passing verify script allows stop
    assert.equal(
      evaluateStopInput(
        { cwd: tmp, terminationReason: "NO_TOOL_CALL", continuationActive: false, executionNum: 0 },
        envOn,
        () => ({ ok: true, exitCode: 0, timedOut: false, output: "all good" })
      ),
      null
    );

    // Failing verify script returns continue decision with dynamic fence
    const res = evaluateStopInput(
      { cwd: tmp, terminationReason: "NO_TOOL_CALL", continuationActive: false, executionNum: 0 },
      envOn,
      () => ({
        ok: false,
        exitCode: 1,
        timedOut: false,
        output: "assertion failed:\n```\nexpected 1, got 2\n```",
      })
    );
    assert.ok(res);
    assert.equal(res.decision, "continue");
    assert.ok(res.reason.includes("verify.sh"));
    assert.ok(res.reason.includes("````text\n"));
    assert.ok(res.reason.includes("expected 1, got 2"));
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test("resolveSafeVerifyScript rejects symlink escaping workspace root", () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "agyrs-gate-sym-"));
  const ws = path.join(root, "ws");
  const outside = path.join(root, "outside");
  fs.mkdirSync(ws);
  fs.mkdirSync(outside);
  const externalScript = path.join(outside, "evil.sh");
  fs.writeFileSync(externalScript, "echo escaped\n", "utf8");
  const linkPath = path.join(ws, "verify.sh");

  let linked = false;
  try {
    fs.symlinkSync(externalScript, linkPath, "file");
    linked = true;
  } catch {
    // Windows without Developer Mode / symlink privilege: fall back to direct path escape test
  }

  try {
    if (linked) {
      assert.equal(resolveSafeVerifyScript(ws, {}), null);
    }
    assert.equal(
      resolveSafeVerifyScript(ws, { AGYRS_DELIVERY_GATE_SCRIPT: "../outside/evil.sh" }),
      null
    );
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});
