#!/usr/bin/env node
/**
 * agyrs repository hygiene & architecture guard.
 * Every failure prints: WHAT failed, WHERE it is, and HOW to fix it.
 */

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(__dirname, "..");

const MAX_AGENTS_LINES = 150;
const MAX_CRATE_README_LINES = 40;
const MAX_RULE_BYTES = 24_000;
const MAX_PROD_LINES = 1_000;
const MAX_SRC_DEPTH = 3;

const ALLOWED_PRELUDE_GLOBS = new Set(["rayon::prelude::*"]);
const FORBIDDEN_ROOT_DOCS = ["HANDOFF.md", "TODO.md", "NOTES.md"];
const FORBIDDEN_BUCKET_NAMES = new Set([
  "utils.rs",
  "helpers.rs",
  "util.rs",
  "helper.rs",
  "common.rs",
  "misc.rs",
  "utils",
  "helpers",
  "common",
  "misc",
]);

/**
 * Explicit ratchet baseline for pre-existing items scheduled for removal.
 * If an exempted item is fixed, this script fails and instructs you to delete the stale exemption.
 */
const BASELINE_EXEMPTIONS = {
  badNames: [
    "crates/agyrs-analyze/src/common.rs",
    "crates/agyrs-mcp/src/cli/common.rs",
  ],
  prodUnwrap: [
    "crates/agyrs-shell/src/env/child_env.rs:450",
    "crates/agyrs-shell/src/exec/failure_hint/rules.rs:229",
  ],
  intraCrateCycles: [
    "agyrs-edits: plan -> render -> plan",
    "agyrs-outline: lightweight -> ts -> lightweight",
    "agyrs-search: ast -> scan -> ast",
    "agyrs-search: render -> scan -> render",
  ],
};

const errors = [];
const matchedExemptions = {
  badNames: new Set(),
  prodUnwrap: new Set(),
  intraCrateCycles: new Set(),
};

function addError(rule, location, fix) {
  errors.push(`[${rule}] ${location}\n  -> Fix: ${fix}`);
}

function toPosix(p) {
  return path.relative(ROOT, p).split(path.sep).join("/");
}

function readUtf8(filePath) {
  return fs.readFileSync(filePath, "utf8");
}

function walkFiles(dir, predicate = () => true) {
  const out = [];
  if (!fs.existsSync(dir)) return out;
  const stack = [dir];
  while (stack.length > 0) {
    const cur = stack.pop();
    for (const ent of fs.readdirSync(cur, { withFileTypes: true })) {
      const full = path.join(cur, ent.name);
      if (ent.isDirectory()) {
        if (ent.name === "target" || ent.name === ".git" || ent.name === "node_modules") {
          continue;
        }
        stack.push(full);
      } else if (ent.isFile() && predicate(full, ent.name)) {
        out.push(full);
      }
    }
  }
  out.sort();
  return out;
}

function parseWorkspaceMembers(cargoToml) {
  const m = cargoToml.match(/members\s*=\s*\[([\s\S]*?)\]/);
  if (!m) return [];
  return [...m[1].matchAll(/"([^"]+)"/g)].map((x) => x[1]);
}

function parseWorkspaceVersion(cargoToml) {
  const sec = cargoToml.match(/\[workspace\.package\]([\s\S]*?)(?:\n\[|$)/);
  if (!sec) return null;
  const vm = sec[1].match(/^\s*version\s*=\s*"([^"]+)"/m);
  return vm ? vm[1] : null;
}

function parseCrateDependenciesSection(cargoToml) {
  const sec = cargoToml.match(/^\[dependencies\]([\s\S]*?)(?:\n\[|$)/m);
  if (!sec) return [];
  return [...sec[1].matchAll(/^\s*([a-zA-Z0-9_-]+)\s*=/gm)].map((x) => x[1]);
}

function isTestOnlyRs(filePath, srcDir) {
  const relParts = path.relative(srcDir, filePath).split(path.sep);
  if (relParts.includes("tests")) return true;
  const base = path.basename(filePath);
  return (
    base === "tests.rs" ||
    base === "test_support.rs" ||
    base === "test_helpers.rs" ||
    base.endsWith("_tests.rs") ||
    base.endsWith("_test.rs")
  );
}

function splitProdLines(lines) {
  for (let i = 0; i < lines.length; i++) {
    if (/^\s*#\[cfg\(test\)\]/.test(lines[i])) {
      return lines.slice(0, i);
    }
  }
  return lines;
}

// ---------------------------------------------------------------------------
// 1. Root constitution, rule size limits, forbidden shadow docs, version sync
// ---------------------------------------------------------------------------
function checkDocsAndManifests(members) {
  const agentsPath = path.join(ROOT, "AGENTS.md");
  if (!fs.existsSync(agentsPath)) {
    addError("CONSTITUTION", "AGENTS.md missing", "Create root AGENTS.md (<= 150 lines) with navigation table and core rules.");
  } else {
    const text = readUtf8(agentsPath);
    const lineCount = text.split(/\r?\n/).length;
    const byteSize = Buffer.byteLength(text, "utf8");
    if (lineCount > MAX_AGENTS_LINES) {
      addError(
        "CONSTITUTION_LINES",
        `AGENTS.md has ${lineCount} lines (limit ${MAX_AGENTS_LINES})`,
        "Move detailed notes into docs/maintenance.md so AGENTS.md stays <= 150 lines."
      );
    }
    if (byteSize >= MAX_RULE_BYTES) {
      addError(
        "RULE_SIZE_CAP",
        `AGENTS.md is ${byteSize} bytes (limit < ${MAX_RULE_BYTES})`,
        "Trim AGENTS.md below 24,000 bytes to prevent host truncation."
      );
    }
  }

  for (const forbidden of FORBIDDEN_ROOT_DOCS) {
    if (fs.existsSync(path.join(ROOT, forbidden))) {
      addError(
        "SHADOW_DOC",
        `Forbidden root file ${forbidden} exists`,
        "Merge any active notes into AGENTS.md, specs/, or docs/, then delete this file."
      );
    }
  }

  for (const dirName of ["plugin", "skills"]) {
    for (const md of walkFiles(path.join(ROOT, dirName), (_, name) => name.endsWith(".md"))) {
      const sz = fs.statSync(md).size;
      if (sz >= MAX_RULE_BYTES) {
        addError(
          "RULE_SIZE_CAP",
          `${toPosix(md)} is ${sz} bytes (limit < ${MAX_RULE_BYTES})`,
          "Shorten or split reference details so each rule/skill file stays under 24,000 bytes."
        );
      }
    }
  }

  const rootCargo = readUtf8(path.join(ROOT, "Cargo.toml"));
  const wsVersion = parseWorkspaceVersion(rootCargo);
  const pluginJson = JSON.parse(readUtf8(path.join(ROOT, "plugin", "plugin.json")));
  if (!wsVersion || wsVersion !== pluginJson.version) {
    addError(
      "VERSION_LOCKSTEP",
      `Cargo.toml (${wsVersion}) != plugin/plugin.json (${pluginJson.version})`,
      "Update [workspace.package].version in Cargo.toml and version in plugin/plugin.json to match."
    );
  }

  for (const member of members) {
    const readmePath = path.join(ROOT, member, "README.md");
    if (!fs.existsSync(readmePath)) {
      addError(
        "CRATE_README_MISSING",
        `${member}/README.md is missing`,
        `Create ${member}/README.md (<= ${MAX_CRATE_README_LINES} lines) describing scope, public entrypoints, dependencies, and L1/L2 commands.`
      );
    } else {
      const lineCount = readUtf8(readmePath).split(/\r?\n/).length;
      if (lineCount > MAX_CRATE_README_LINES) {
        addError(
          "CRATE_README_LINES",
          `${member}/README.md has ${lineCount} lines (limit ${MAX_CRATE_README_LINES})`,
          `Trim ${member}/README.md to <= ${MAX_CRATE_README_LINES} lines; put long details in specs/ or docs/.`
        );
      }
    }
  }
}

// ---------------------------------------------------------------------------
// 2. Relative markdown links & Spec 6-section + test anchor integrity
// ---------------------------------------------------------------------------
function checkMarkdownLinksAndSpecs(members) {
  const mdFiles = [
    path.join(ROOT, "AGENTS.md"),
    ...walkFiles(path.join(ROOT, "docs"), (_, n) => n.endsWith(".md")),
    ...walkFiles(path.join(ROOT, "specs"), (_, n) => n.endsWith(".md")),
    ...members
      .map((m) => path.join(ROOT, m, "README.md"))
      .filter((p) => fs.existsSync(p)),
  ];

  for (const md of mdFiles) {
    if (!fs.existsSync(md)) continue;
    const text = readUtf8(md);
    const rel = toPosix(md);
    for (const m of text.matchAll(/\[[^\]]+\]\(([^)]+)\)/g)) {
      const href = m[1].split("#")[0].trim();
      if (!href || /^(https?:|mailto:)/i.test(href)) continue;
      const target = path.resolve(path.dirname(md), href);
      if (!fs.existsSync(target)) {
        addError(
          "BROKEN_LINK",
          `${rel} -> (${href})`,
          `Update or remove the broken relative link in ${rel}.`
        );
      }
    }
  }

  // Build crate function index for spec anchor checks.
  const crateFns = new Map();
  const allFns = new Set();
  for (const member of members) {
    const crateName = path.basename(member);
    const fnSet = new Set();
    for (const rs of walkFiles(path.join(ROOT, member), (_, n) => n.endsWith(".rs"))) {
      const txt = readUtf8(rs);
      for (const m of txt.matchAll(/\bfn\s+([a-zA-Z0-9_]+)\s*\(/g)) {
        fnSet.add(m[1]);
        allFns.add(m[1]);
      }
    }
    crateFns.set(crateName, fnSet);
    crateFns.set(crateName.replaceAll("-", "_"), fnSet);
  }

  const knownNonTestPaths = new Set([
    "tokio::spawn",
    "std::process::exit",
    "std::env::temp_dir",
    "gix_odb::Store",
    "agyrs_core::AstAnalyzer",
    "agyrs_core::lang::is_lockfile_path",
    "cli::run_cli",
    "CliAction::ServeMcp",
  ]);

  for (const spec of walkFiles(path.join(ROOT, "specs"), (_, n) => n.endsWith(".md"))) {
    const rel = toPosix(spec);
    if (rel === "specs/changes/README.md") continue;
    const txt = readUtf8(spec);
    const h2 = [...txt.matchAll(/^##\s+(.+)$/gm)];
    if (h2.length < 6) {
      addError(
        "SPEC_SECTIONS",
        `${rel} has only ${h2.length} level-2 headings (requires 6)`,
        "Include all 6 sections: Problem, Metrics, Scenarios, Acceptance Criteria, Non-Goals, Constraints."
      );
    }

    for (const m of txt.matchAll(/`([a-z0-9_-]+(?:::[a-zA-Z0-9_]+)+)`/g)) {
      const anchor = m[1];
      if (knownNonTestPaths.has(anchor)) continue;
      const parts = anchor.split("::");
      const leaf = parts[parts.length - 1];
      if (/^[A-Z]/.test(leaf)) continue;
      const head = parts[0];
      const exists = crateFns.has(head) ? crateFns.get(head).has(leaf) : allFns.has(leaf);
      if (!exists) {
        addError(
          "DANGLING_SPEC_ANCHOR",
          `${rel} references missing symbol \`${anchor}\``,
          `Point ${rel} to a real test function name or mark it explicitly as [待补测试].`
        );
      }
    }
  }
}

// ---------------------------------------------------------------------------
// 3. Crate dependency boundaries & Rust production code hygiene
// ---------------------------------------------------------------------------
function checkCratesAndRustHygiene(members) {
  const noOutlineDeps = new Set(["agyrs-search", "agyrs-edits", "agyrs-analyze"]);

  for (const member of members) {
    const crateName = path.basename(member);
    const crateDir = path.join(ROOT, member);
    const cargoText = readUtf8(path.join(crateDir, "Cargo.toml"));
    const deps = parseCrateDependenciesSection(cargoText);

    if (crateName === "agyrs-core" && deps.some((d) => d.startsWith("tree-sitter"))) {
      addError(
        "CORE_NO_TREESITTER",
        `${member}/Cargo.toml depends on tree-sitter`,
        "Remove tree-sitter from agyrs-core; keep C grammars quarantined to agyrs-outline."
      );
    }
    if (noOutlineDeps.has(crateName) && deps.includes("agyrs-outline")) {
      addError(
        "STAR_LAYER_VIOLATION",
        `${member}/Cargo.toml directly depends on agyrs-outline`,
        "Consume AST exclusively via Arc<dyn agyrs_core::AstAnalyzer>."
      );
    }

    const srcDir = path.join(crateDir, "src");
    if (!fs.existsSync(srcDir)) continue;

    for (const rs of walkFiles(srcDir, (_, n) => n.endsWith(".rs"))) {
      const rel = toPosix(rs);
      const relInSrc = path.relative(srcDir, rs).split(path.sep);
      const testOnly = isTestOnlyRs(rs, srcDir);

      // Check forbidden bucket names (both files & dirs in src/)
      if (relInSrc.some((seg) => FORBIDDEN_BUCKET_NAMES.has(seg.toLowerCase()))) {
        if (BASELINE_EXEMPTIONS.badNames.includes(rel)) {
          matchedExemptions.badNames.add(rel);
        } else {
          addError(
            "FORBIDDEN_BUCKET_NAME",
            rel,
            "Rename this file/directory to a specific capability name (never utils/helpers/common/misc)."
          );
        }
      }

      if (testOnly) continue;

      if (relInSrc.length > MAX_SRC_DEPTH) {
        addError(
          "SRC_DEPTH",
          `${rel} has src/ depth ${relInSrc.length} (limit ${MAX_SRC_DEPTH})`,
          "Flatten nested module directories so every production file stays within 3 levels under src/."
        );
      }

      const rawLines = readUtf8(rs).split(/\r?\n/);
      const prodLines = splitProdLines(rawLines);

      if (prodLines.length > MAX_PROD_LINES) {
        addError(
          "FILE_TOO_LONG",
          `${rel} has ${prodLines.length} production lines (limit ${MAX_PROD_LINES})`,
          "Split this file along clear sub-usecases into cohesive sibling modules (target 400-600 lines)."
        );
      }

      for (let i = 0; i < prodLines.length; i++) {
        const lineNo = i + 1;
        const trimmed = prodLines[i].trim();
        if (trimmed.startsWith("//")) continue;

        if (/\bpub\s+use\s+[^;]*::\*/.test(trimmed)) {
          addError(
            "GLOB_REEXPORT",
            `${rel}:${lineNo}: ${trimmed}`,
            "Replace `pub use ...::*` with explicit named re-exports."
          );
        } else {
          const gm = trimmed.match(/\buse\s+([^;]+::\*)/);
          if (gm && !ALLOWED_PRELUDE_GLOBS.has(gm[1].trim())) {
            addError(
              "GLOB_IMPORT",
              `${rel}:${lineNo}: ${trimmed}`,
              "Replace wildcard import with explicit named imports (only rayon::prelude::* is allowed)."
            );
          }
        }

        if (/#!?\[allow\(\s*clippy::/.test(trimmed)) {
          addError(
            "CLIPPY_ALLOW",
            `${rel}:${lineNo}: ${trimmed}`,
            "Remove #[allow(clippy::...)] and fix the underlying clippy finding cleanly."
          );
        }

        if (/\.unwrap\(\)/.test(trimmed)) {
          const key = `${rel}:${lineNo}`;
          if (BASELINE_EXEMPTIONS.prodUnwrap.includes(key)) {
            matchedExemptions.prodUnwrap.add(key);
          } else {
            addError(
              "PROD_UNWRAP",
              `${key}: ${trimmed}`,
              "Avoid bare .unwrap() in production paths; handle None/Err via if-let, match, ?, or a documented invariant."
            );
          }
        }
      }

      // Check serde(deny_unknown_fields) combined with serde(flatten) on the same struct
      const prodText = prodLines.join("\n");
      for (const sm of prodText.matchAll(
        /#\[serde\([^\]]*deny_unknown_fields[^\]]*\)\][\s\S]{0,300}?struct\s+([A-Za-z0-9_]+)\s*\{([\s\S]*?)\n\}/g
      )) {
        if (/#\[serde\([^\]]*flatten[^\]]*\)\]/.test(sm[2])) {
          addError(
            "SERDE_FLATTEN_DENY",
            `${rel} struct ${sm[1]} combines deny_unknown_fields with flatten`,
            "Remove #[serde(deny_unknown_fields)] on flattened structs or perform manual strict field parsing."
          );
        }
      }
    }

    // Intra-crate top-level module cycle check for code engine crates
    // (agyrs-shell already enforces a stricter 7-tier DAG via tests/architecture.rs)
    if (crateName !== "agyrs-shell") {
      checkIntraCrateModuleCycles(crateName, srcDir);
    }
  }
}

function checkIntraCrateModuleCycles(crateName, srcDir) {
  const mods = new Set();
  for (const ent of fs.readdirSync(srcDir, { withFileTypes: true })) {
    if (
      ent.name === "lib.rs" ||
      ent.name === "main.rs" ||
      ent.name === "tests" ||
      ent.name === "tests.rs" ||
      ent.name.endsWith("_tests.rs")
    ) {
      continue;
    }
    if (ent.isDirectory()) mods.add(ent.name);
    else if (ent.isFile() && ent.name.endsWith(".rs")) mods.add(ent.name.slice(0, -3));
  }

  const adj = new Map([...mods].map((m) => [m, new Set()]));
  for (const m of mods) {
    const dirPath = path.join(srcDir, m);
    const files = fs.existsSync(dirPath) && fs.statSync(dirPath).isDirectory()
      ? walkFiles(dirPath, (_, n) => n.endsWith(".rs"))
      : [path.join(srcDir, `${m}.rs`)];
    for (const f of files) {
      if (!fs.existsSync(f) || isTestOnlyRs(f, srcDir)) continue;
      const prod = splitProdLines(readUtf8(f).split(/\r?\n/));
      for (const line of prod) {
        if (line.trim().startsWith("//")) continue;
        for (const match of line.matchAll(/\bcrate::([a-zA-Z0-9_]+)/g)) {
          const target = match[1];
          if (mods.has(target) && target !== m) {
            adj.get(m).add(target);
          }
        }
      }
    }
  }

  // Detect unique canonical cycles (rotate each cycle so lexicographically smallest node is first)
  const canonicalCycles = new Set();
  const sortedMods = [...mods].sort();
  for (const start of sortedMods) {
    const stack = [[start, [start]]];
    const visited = new Set();
    while (stack.length > 0) {
      const [node, trail] = stack.pop();
      for (const next of [...adj.get(node)].sort()) {
        if (next === start) {
          const minIdx = trail.reduce((best, cur, i) => (cur < trail[best] ? i : best), 0);
          const rotated = [...trail.slice(minIdx), ...trail.slice(0, minIdx), trail[minIdx]];
          canonicalCycles.add(`${crateName}: ${rotated.join(" -> ")}`);
        } else if (!trail.includes(next) && !visited.has(`${node}->${next}`)) {
          visited.add(`${node}->${next}`);
          stack.push([next, [...trail, next]]);
        }
      }
    }
  }

  for (const cyc of [...canonicalCycles].sort()) {
    if (BASELINE_EXEMPTIONS.intraCrateCycles.includes(cyc)) {
      matchedExemptions.intraCrateCycles.add(cyc);
    } else {
      addError(
        "INTRA_CRATE_CYCLE",
        cyc,
        "Break this mutual module import by extracting shared types/helpers into a lower-level module or moving orchestration upward."
      );
    }
  }
}

function checkStaleExemptions() {
  for (const [kind, list] of Object.entries(BASELINE_EXEMPTIONS)) {
    for (const item of list) {
      if (!matchedExemptions[kind].has(item)) {
        addError(
          "STALE_EXEMPTION",
          `BASELINE_EXEMPTIONS.${kind} still lists fixed item "${item}"`,
          `Delete "${item}" from BASELINE_EXEMPTIONS.${kind} in scripts/check-hygiene.mjs to lock in the ratchet.`
        );
      }
    }
  }
}

const rootCargo = readUtf8(path.join(ROOT, "Cargo.toml"));
const members = parseWorkspaceMembers(rootCargo);
checkDocsAndManifests(members);
checkMarkdownLinksAndSpecs(members);
checkCratesAndRustHygiene(members);
checkStaleExemptions();

if (errors.length > 0) {
  console.error(`agyrs hygiene check FAILED (${errors.length} issue(s)):\n`);
  for (const err of errors) {
    console.error(err + "\n");
  }
  process.exit(1);
}

const activeExemptions = Object.values(BASELINE_EXEMPTIONS).reduce((sum, arr) => sum + arr.length, 0);
console.log(
  `agyrs hygiene check PASSED (crates=${members.length}, active_baseline_exemptions=${activeExemptions}).`
);
