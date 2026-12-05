#!/usr/bin/env bash
set -euo pipefail

# Installs or syncs the `agyrs` Antigravity plugin on macOS / Linux.
#
# Usage:
#   bash scripts/install-plugin.sh [options]
#
# Options:
#   --plugin-dir <DIR>    Target plugin directory (default: ~/.gemini/config/plugins/agyrs)
#   --binary <PATH>       Use a prebuilt `agyrs` binary instead of compiling
#                         (auto-detects sibling `./agyrs` in release archives without Cargo.toml)
#   --skip-checks         Skip cargo clippy & cargo test
#   --skip-skills         Do not sync skills/
#   --skip-rules          Do not sync rules/
#   --force-templates     Overwrite existing mcp_config.json and hooks.json
#   --force-rules         Overwrite locally customized rules/ files
#   --dry-run             Print planned actions without writing files
#   --verify              Verify installed plugin fingerprints without modifying files

PLUGIN_DIR="${HOME}/.gemini/config/plugins/agyrs"
BINARY_PATH=""
SKIP_CHECKS=0
SKIP_SKILLS=0
SKIP_RULES=0
FORCE_TEMPLATES=0
FORCE_RULES=0
DRY_RUN=0
VERIFY_ONLY=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --plugin-dir)
      if [[ $# -lt 2 || -z "$2" ]]; then
        echo "Error: --plugin-dir requires a non-empty directory argument" >&2
        exit 2
      fi
      PLUGIN_DIR="$2"
      shift 2
      ;;
    --binary)
      if [[ $# -lt 2 || -z "$2" ]]; then
        echo "Error: --binary requires a non-empty file path argument" >&2
        exit 2
      fi
      BINARY_PATH="$2"
      shift 2
      ;;
    --skip-checks)
      SKIP_CHECKS=1
      shift
      ;;
    --skip-skills)
      SKIP_SKILLS=1
      shift
      ;;
    --skip-rules)
      SKIP_RULES=1
      shift
      ;;
    --force-templates)
      FORCE_TEMPLATES=1
      shift
      ;;
    --force-rules)
      FORCE_RULES=1
      shift
      ;;
    --dry-run)
      DRY_RUN=1
      shift
      ;;
    --verify)
      VERIFY_ONLY=1
      shift
      ;;
    -h|--help)
      sed -n '4,19p' "$0"
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      exit 2
      ;;
  esac
done

to_abs_path() {
  local p="$1"
  local base="$2"
  if [[ "${p}" != /* ]]; then
    p="${base}/${p}"
  fi
  local -a parts=()
  local n=0
  local seg
  local IFS='/'
  set -f
  for seg in ${p}; do
    case "${seg}" in
      ""|".")
        continue
        ;;
      "..")
        if [[ "${n}" -gt 0 ]]; then
          n=$((n - 1))
        fi
        ;;
      *)
        parts[$n]="${seg}"
        n=$((n + 1))
        ;;
    esac
  done
  set +f
  if [[ "${n}" -eq 0 ]]; then
    printf '/\n'
  else
    local joined=""
    local i=0
    while [[ "${i}" -lt "${n}" ]]; do
      joined="${joined}/${parts[$i]}"
      i=$((i + 1))
    done
    printf '%s\n' "${joined}"
  fi
}

CALLER_PWD="$(pwd)"
PLUGIN_DIR="$(to_abs_path "${PLUGIN_DIR}" "${CALLER_PWD}")"
if [[ -n "${BINARY_PATH}" ]]; then
  if [[ ! -f "${BINARY_PATH}" ]]; then
    echo "Error: expected binary not found: ${BINARY_PATH}" >&2
    exit 1
  fi
  BINARY_PATH="$(cd "$(dirname "${BINARY_PATH}")" && pwd)/$(basename "${BINARY_PATH}")"
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
CARGO_TOML="${REPO_ROOT}/Cargo.toml"
SOURCE_MANIFEST="${REPO_ROOT}/plugin/plugin.json"
SOURCE_ASSETS="${REPO_ROOT}/plugin/assets"
SOURCE_MCP_TEMPLATE="${REPO_ROOT}/plugin/mcp_config.unix.template.json"
SOURCE_HOOKS_TEMPLATE="${REPO_ROOT}/plugin/hooks.template.json"
SOURCE_RULE="${REPO_ROOT}/plugin/rules/AGENTS.unix.md"
SOURCE_LICENSE="${REPO_ROOT}/LICENSE"
SOURCE_SKILLS="${REPO_ROOT}/skills"
SIBLING_BIN="${REPO_ROOT}/agyrs"

cd "${REPO_ROOT}"

if [[ -f "${CARGO_TOML}" ]]; then
  CARGO_VER="$(awk '/^\[workspace\.package\]/{in_sec=1;next} /^\[/{in_sec=0} in_sec && /^version[[:space:]]*=/{gsub(/.*=[[:space:]]*"|".*/, ""); print; exit}' "${CARGO_TOML}")"
  if [[ -z "${CARGO_VER}" ]]; then
    echo "Error: could not parse [workspace.package] version from ${CARGO_TOML}" >&2
    exit 1
  fi

  if [[ -f "${SOURCE_MANIFEST}" ]]; then
    PLUGIN_NAME="$(sed -n 's/^[[:space:]]*"name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "${SOURCE_MANIFEST}" | head -n 1)"
    if [[ "${PLUGIN_NAME}" != "agyrs" ]]; then
      echo "Error: plugin name mismatch: plugin/plugin.json has '${PLUGIN_NAME}' (expected 'agyrs')." >&2
      exit 1
    fi
    PLUGIN_VER="$(sed -n 's/^[[:space:]]*"version"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "${SOURCE_MANIFEST}" | head -n 1)"
    if [[ "${CARGO_VER}" != "${PLUGIN_VER}" ]]; then
      echo "Error: version mismatch: Cargo.toml has '${CARGO_VER}' but plugin/plugin.json has '${PLUGIN_VER}'." >&2
      exit 1
    fi
    echo "==> Verified Cargo.toml & plugin/plugin.json identity & version alignment (${PLUGIN_NAME} ${CARGO_VER})"
  fi
fi

PLUGIN_BIN_DIR="${PLUGIN_DIR}/bin"
TARGET_BIN="${PLUGIN_BIN_DIR}/agyrs"
TARGET_MCP="${PLUGIN_DIR}/mcp_config.json"
TARGET_HOOKS="${PLUGIN_DIR}/hooks.json"
RULES_MANIFEST="${PLUGIN_DIR}/.rules-sha256"
INSTALL_MANIFEST="${PLUGIN_DIR}/.install-manifest.json"
VERIFY_SCRIPT="${SCRIPT_DIR}/verify-install.mjs"

if [[ "${VERIFY_ONLY}" -eq 1 ]]; then
  if [[ ! -f "${VERIFY_SCRIPT}" ]]; then
    echo "Error: install verification script not found: ${VERIFY_SCRIPT}" >&2
    exit 1
  fi
  if ! command -v node >/dev/null 2>&1; then
    echo "Error: Node.js (node) is required for --verify" >&2
    exit 1
  fi
  verify_args=("${VERIFY_SCRIPT}" "--plugin-dir" "${PLUGIN_DIR}" "--mode" "code-only")
  if [[ -f "${CARGO_TOML}" ]]; then
    verify_args+=("--check-source")
  fi
  exec node "${verify_args[@]}"
fi

AUTO_DETECTED_SIBLING=0
NEED_BUILD=0
if [[ -n "${BINARY_PATH}" ]]; then
  RELEASE_BIN="${BINARY_PATH}"
elif [[ ! -f "${CARGO_TOML}" && -f "${SIBLING_BIN}" ]]; then
  RELEASE_BIN="${SIBLING_BIN}"
  AUTO_DETECTED_SIBLING=1
else
  if [[ ! -f "${CARGO_TOML}" ]]; then
    echo "Error: neither Cargo.toml nor prebuilt sibling binary (${SIBLING_BIN}) was found in ${REPO_ROOT}. Pass --binary explicitly." >&2
    exit 1
  fi
  RELEASE_BIN="${REPO_ROOT}/target/release/agyrs-code"
  NEED_BUILD=1
fi

if [[ "${DRY_RUN}" -eq 1 ]]; then
  if [[ "${AUTO_DETECTED_SIBLING}" -eq 1 ]]; then
    echo "[DryRun] Auto-detected prebuilt sibling binary: ${RELEASE_BIN}"
  elif [[ "${NEED_BUILD}" -eq 1 ]]; then
    if [[ "${SKIP_CHECKS}" -eq 0 ]]; then
      echo "[DryRun] Would run cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace"
    fi
    echo "[DryRun] Would run cargo build --release -p agyrs-mcp"
  fi
  echo "[DryRun] Would install ${RELEASE_BIN} -> ${TARGET_BIN}"
  echo "[DryRun] Would sync plugin manifest/assets/LICENSE -> ${PLUGIN_DIR}"
  if [[ "${FORCE_TEMPLATES}" -eq 1 || ! -f "${TARGET_MCP}" ]]; then
    echo "[DryRun] Would render ${SOURCE_MCP_TEMPLATE} -> ${TARGET_MCP}"
  fi
  if [[ "${FORCE_TEMPLATES}" -eq 1 || ! -f "${TARGET_HOOKS}" ]]; then
    echo "[DryRun] Would render ${SOURCE_HOOKS_TEMPLATE} -> ${TARGET_HOOKS}"
  fi
  [[ "${SKIP_SKILLS}" -eq 0 ]] && echo "[DryRun] Would sync ${SOURCE_SKILLS} -> ${PLUGIN_DIR}/skills"
  if [[ "${SKIP_RULES}" -eq 0 ]]; then
    if [[ "${FORCE_RULES}" -eq 1 ]]; then
      echo "[DryRun] Would sync ${SOURCE_RULE} -> ${PLUGIN_DIR}/rules/AGENTS.md (forcing overwrite of customized rules)"
    else
      echo "[DryRun] Would sync ${SOURCE_RULE} -> ${PLUGIN_DIR}/rules/AGENTS.md (preserving customized rules via .rules-sha256)"
    fi
  fi
  echo "[DryRun] Would write dual-fingerprint install manifest -> ${INSTALL_MANIFEST}"
  exit 0
fi

if [[ "${AUTO_DETECTED_SIBLING}" -eq 1 ]]; then
  echo "==> Auto-detected prebuilt binary: ${RELEASE_BIN}"
elif [[ "${NEED_BUILD}" -eq 1 ]]; then
  if [[ "${SKIP_CHECKS}" -eq 0 ]]; then
    echo "==> cargo clippy --workspace --all-targets -- -D warnings"
    cargo clippy --workspace --all-targets -- -D warnings
    echo "==> cargo test --workspace"
    cargo test --workspace
  fi
  echo "==> cargo build --release -p agyrs-mcp"
  build_git_sha="${AGYRS_BUILD_GIT_SHA:-}"
  build_git_dirty="${AGYRS_BUILD_GIT_DIRTY:-}"
  if [[ -z "${build_git_sha}" || -z "${build_git_dirty}" ]] && command -v git >/dev/null 2>&1; then
    if git -C "${REPO_ROOT}" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
      if [[ -z "${build_git_sha}" ]]; then
        build_git_sha="$(git -C "${REPO_ROOT}" rev-parse --short=12 HEAD 2>/dev/null || true)"
      fi
      if [[ -z "${build_git_dirty}" ]]; then
        if [[ -n "$(git -C "${REPO_ROOT}" status --porcelain --untracked-files=no 2>/dev/null || true)" ]]; then
          build_git_dirty="true"
        else
          build_git_dirty="false"
        fi
      fi
    fi
  fi
  if [[ -n "${build_git_sha}" && -n "${build_git_dirty}" ]]; then
    AGYRS_BUILD_GIT_SHA="${build_git_sha}" AGYRS_BUILD_GIT_DIRTY="${build_git_dirty}" cargo build --release -p agyrs-mcp
  elif [[ -n "${build_git_sha}" ]]; then
    AGYRS_BUILD_GIT_SHA="${build_git_sha}" cargo build --release -p agyrs-mcp
  elif [[ -n "${build_git_dirty}" ]]; then
    AGYRS_BUILD_GIT_DIRTY="${build_git_dirty}" cargo build --release -p agyrs-mcp
  else
    cargo build --release -p agyrs-mcp
  fi
fi

if [[ ! -f "${RELEASE_BIN}" ]]; then
  echo "Error: expected binary not found: ${RELEASE_BIN}" >&2
  exit 1
fi

mkdir -p "${PLUGIN_BIN_DIR}"

echo "==> Staging and verifying candidate binary -> ${TARGET_BIN}"
TMP_BIN="${TARGET_BIN}.tmp.$$"
cp "${RELEASE_BIN}" "${TMP_BIN}"
chmod +x "${TMP_BIN}"
if ! "${TMP_BIN}" --version > /dev/null || ! "${TMP_BIN}" snapshot "${REPO_ROOT}" --max-bytes 1200 > /dev/null; then
  rm -f "${TMP_BIN}"
  echo "Error: candidate binary failed preflight checks (--version / snapshot): ${RELEASE_BIN}" >&2
  exit 1
fi
mv -f "${TMP_BIN}" "${TARGET_BIN}"

[[ -f "${SOURCE_MANIFEST}" ]] && cp "${SOURCE_MANIFEST}" "${PLUGIN_DIR}/plugin.json"
[[ -f "${SOURCE_LICENSE}" ]] && cp "${SOURCE_LICENSE}" "${PLUGIN_DIR}/LICENSE"
if [[ -d "${SOURCE_ASSETS}" ]]; then
  mkdir -p "${PLUGIN_DIR}/assets"
  cp -R "${SOURCE_ASSETS}/." "${PLUGIN_DIR}/assets/"
fi

json_escape() {
  printf '%s' "$1" | sed -e 's/\\/\\\\/g' -e 's/"/\\"/g'
}

render_template() {
  local src="$1"
  local dst="$2"
  local token="$3"
  local value="$4"
  TOKEN="${token}" VALUE="${value}" awk '{
    t = ENVIRON["TOKEN"];
    v = ENVIRON["VALUE"];
    while ((i = index($0, t)) > 0) {
      $0 = substr($0, 1, i - 1) v substr($0, i + length(t));
    }
    print;
  }' "${src}" > "${dst}"
}

JSON_BIN="$(json_escape "${TARGET_BIN}")"
if [[ "${TARGET_BIN}" == *[[:space:]]* ]]; then
  JSON_HOOK_BIN="$(json_escape "\"${TARGET_BIN}\"")"
else
  JSON_HOOK_BIN="${JSON_BIN}"
fi

render_legacy_mcp_v30() {
  local dst="$1"
  local inline_bytes="$2"
  local with_ipc="$3"
  local ipc_line=""
  if [[ "${with_ipc}" -eq 1 ]]; then
    ipc_line=$',\n        "--ipc"'
  fi
  cat > "${dst}" <<EOF
{
  "mcpServers": {
    "code": {
      "command": "${JSON_BIN}",
      "args": [
        "--tools",
        "batch_search,apply_edits,quick_outline,diff_impact,dep_graph"${ipc_line}
      ],
      "env": {
        "AGYRS_MAX_INLINE_BYTES": "${inline_bytes}"
      },
      "tools": {
        "batch_search": {
          "eager": true
        },
        "apply_edits": {
          "eager": true
        }
      }
    }
  }
}
EOF
}

render_legacy_mcp_v31() {
  local dst="$1"
  local inline_bytes="$2"
  cat > "${dst}" <<EOF
{
  "mcpServers": {
    "code": {
      "command": "${JSON_BIN}",
      "args": [
        "--tools",
        "batch_search,apply_edits,quick_outline,diff_impact,dep_graph,read_slices,checkpoint",
        "--ipc"
      ],
      "env": {
        "AGYRS_MAX_INLINE_BYTES": "${inline_bytes}"
      },
      "tools": {
        "batch_search": {
          "eager": true
        },
        "apply_edits": {
          "eager": true
        }
      }
    }
  }
}
EOF
}

render_legacy_hooks_v31() {
  local dst="$1"
  cat > "${dst}" <<EOF
{
  "agyrs-snapshot": {
    "SessionStart": [
      {
        "type": "command",
        "command": "${JSON_HOOK_BIN} session-start",
        "timeout": 5
      }
    ],
    "PostToolUse": [
      {
        "matcher": "^(edit_file|write_file)\$",
        "hooks": [
          {
            "type": "command",
            "command": "${JSON_HOOK_BIN} hook-post-tool",
            "timeout": 2
          }
        ]
      }
    ]
  }
}
EOF
}

matches_legacy_mcp_default() {
  local target="$1"
  local tmp="${target}.legacy.$$"
  local b i
  for b in 9800 16384; do
    for i in 0 1; do
      render_legacy_mcp_v30 "${tmp}" "${b}" "${i}"
      if cmp -s "${target}" "${tmp}"; then
        rm -f "${tmp}"
        return 0
      fi
    done
  done
  for b in 9800 16384; do
    render_legacy_mcp_v31 "${tmp}" "${b}"
    if cmp -s "${target}" "${tmp}"; then
      rm -f "${tmp}"
      return 0
    fi
  done
  rm -f "${tmp}"
  return 1
}

matches_legacy_hooks_default() {
  local target="$1"
  local tmp="${target}.legacy.$$"
  render_legacy_hooks_v31 "${tmp}"
  if cmp -s "${target}" "${tmp}"; then
    rm -f "${tmp}"
    return 0
  fi
  rm -f "${tmp}"
  return 1
}

if [[ -f "${SOURCE_MCP_TEMPLATE}" ]]; then
  if [[ "${FORCE_TEMPLATES}" -eq 1 || ! -f "${TARGET_MCP}" ]]; then
    echo "==> Rendering mcp_config.json -> ${TARGET_MCP}"
    render_template "${SOURCE_MCP_TEMPLATE}" "${TARGET_MCP}" "__AGYRS_BIN__" "${JSON_BIN}"
  elif matches_legacy_mcp_default "${TARGET_MCP}"; then
    echo "==> Upgrading unmodified default mcp_config.json -> ${TARGET_MCP}"
    render_template "${SOURCE_MCP_TEMPLATE}" "${TARGET_MCP}" "__AGYRS_BIN__" "${JSON_BIN}"
  else
    missing_mcp=()
    if grep -Fq '"--tools"' "${TARGET_MCP}"; then
      grep -Fq 'read_slices' "${TARGET_MCP}" || missing_mcp+=("read_slices")
      grep -Fq 'checkpoint' "${TARGET_MCP}" || missing_mcp+=("checkpoint")
    fi
    grep -Fq '"--ipc"' "${TARGET_MCP}" || missing_mcp+=("--ipc")
    if grep -Fq '"16384"' "${TARGET_MCP}"; then
      missing_mcp+=("AGYRS_MAX_INLINE_BYTES=9800")
    fi
    if [[ "${#missing_mcp[@]}" -gt 0 ]]; then
      echo "NOTICE: preserved customized ${TARGET_MCP}, which omits newer defaults (${missing_mcp[*]}). Pass --force-templates or update it manually."
    fi
  fi
fi

if [[ -f "${SOURCE_HOOKS_TEMPLATE}" ]]; then
  if [[ "${FORCE_TEMPLATES}" -eq 1 || ! -f "${TARGET_HOOKS}" ]]; then
    echo "==> Rendering hooks.json -> ${TARGET_HOOKS}"
    render_template "${SOURCE_HOOKS_TEMPLATE}" "${TARGET_HOOKS}" "__AGYRS_BIN_CMD__" "${JSON_HOOK_BIN}"
  elif matches_legacy_hooks_default "${TARGET_HOOKS}"; then
    echo "==> Upgrading unmodified default hooks.json -> ${TARGET_HOOKS}"
    render_template "${SOURCE_HOOKS_TEMPLATE}" "${TARGET_HOOKS}" "__AGYRS_BIN_CMD__" "${JSON_HOOK_BIN}"
  fi
fi

if [[ "${SKIP_SKILLS}" -eq 0 && -d "${SOURCE_SKILLS}" ]]; then
  echo "==> Syncing skills/ -> ${PLUGIN_DIR}/skills"
  rm -rf "${PLUGIN_DIR}/skills"
  mkdir -p "${PLUGIN_DIR}/skills"
  for skill_dir in "${SOURCE_SKILLS}"/*; do
    [[ -d "${skill_dir}" ]] || continue
    skill_name="$(basename "${skill_dir}")"
    [[ "${skill_name}" == "agyrs-shell" ]] && continue
    cp -R "${skill_dir}" "${PLUGIN_DIR}/skills/${skill_name}"
  done
fi

sha256_file() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print tolower($1)}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print tolower($1)}'
  else
    echo "Error: neither sha256sum nor shasum is available to verify rules/ checksums" >&2
    exit 1
  fi
}

lookup_recorded_rule_hash() {
  local manifest="$1"
  local name="$2"
  [[ -f "${manifest}" ]] || return 1
  awk -v target="${name}" '
    {
      hash = $1
      sub(/^[^[:space:]]+[[:space:]]+/, "")
      if ($0 == target) {
        print tolower(hash)
        found = 1
        exit 0
      }
    }
    END { if (!found) exit 1 }
  ' "${manifest}"
}

sha256_stdin() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum | awk '{print tolower($1)}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 | awk '{print tolower($1)}'
  else
    echo "Error: neither sha256sum nor shasum is available to compute checksums" >&2
    exit 1
  fi
}

is_normalized_text_file() {
  local base
  base="$(basename "$1")"
  case "${base}" in
    LICENSE|README)
      return 0
      ;;
  esac
  local ext="${base##*.}"
  if [[ "${ext}" == "${base}" ]]; then
    return 1
  fi
  ext="$(printf '%s' "${ext}" | tr '[:upper:]' '[:lower:]')"
  case "${ext}" in
    md|json|txt|toml|yml|yaml|sh|bash|ps1|py|js|mjs|cjs|ts|rs|svg)
      return 0
      ;;
    *)
      return 1
      ;;
  esac
}

sha256_normalized_file() {
  if is_normalized_text_file "$1"; then
    if command -v node >/dev/null 2>&1; then
      node -e '
        const fs = require("node:fs");
        const crypto = require("node:crypto");
        const raw = fs.readFileSync(process.argv[1]);
        const out = Buffer.allocUnsafe(raw.length);
        let j = 0;
        for (let i = 0; i < raw.length; i++) {
          if (raw[i] === 0x0d && i + 1 < raw.length && raw[i + 1] === 0x0a) continue;
          out[j++] = raw[i];
        }
        process.stdout.write(crypto.createHash("sha256").update(out.subarray(0, j)).digest("hex") + "\n");
      ' "$1"
    elif command -v python3 >/dev/null 2>&1; then
      python3 -c '
import hashlib, sys
data = open(sys.argv[1], "rb").read().replace(b"\r\n", b"\n")
print(hashlib.sha256(data).hexdigest())
' "$1"
    elif command -v perl >/dev/null 2>&1; then
      perl -e '
        open my $fh, "<:raw", $ARGV[0] or die $!;
        local $/;
        my $data = <$fh>;
        close $fh;
        $data =~ s/\r\n/\n/g;
        binmode STDOUT;
        print $data;
      ' "$1" | sha256_stdin
    else
      awk '{ sub(/\r$/, ""); printf "%s%s", (NR > 1 ? "\n" : ""), $0 } END { if (NR > 0) printf "\n" }' "$1" | sha256_stdin
    fi
  else
    sha256_file "$1"
  fi
}

RULES_CUSTOMIZED="false"
if [[ "${SKIP_RULES}" -eq 0 && -f "${SOURCE_RULE}" ]]; then
  echo "==> Syncing rules/ -> ${PLUGIN_DIR}/rules"
  mkdir -p "${PLUGIN_DIR}/rules"
  TMP_MANIFEST="${RULES_MANIFEST}.tmp.$$"
  : > "${TMP_MANIFEST}"

  name="AGENTS.md"
  dst_entry="${PLUGIN_DIR}/rules/${name}"
  src_hash="$(sha256_file "${SOURCE_RULE}")"
  old_hash=""
  if old_hash="$(lookup_recorded_rule_hash "${RULES_MANIFEST}" "${name}" 2>/dev/null)"; then
    :
  else
    old_hash=""
  fi

  if [[ ! -e "${dst_entry}" ]]; then
    cp "${SOURCE_RULE}" "${dst_entry}"
    printf '%s  %s\n' "${src_hash}" "${name}" >> "${TMP_MANIFEST}"
  elif [[ -d "${dst_entry}" ]]; then
    rm -rf "${dst_entry}"
    cp "${SOURCE_RULE}" "${dst_entry}"
    printf '%s  %s\n' "${src_hash}" "${name}" >> "${TMP_MANIFEST}"
  else
    dst_hash="$(sha256_file "${dst_entry}")"
    if [[ "${dst_hash}" == "${src_hash}" ]]; then
      printf '%s  %s\n' "${src_hash}" "${name}" >> "${TMP_MANIFEST}"
    elif [[ "${FORCE_RULES}" -eq 1 ]]; then
      echo "    Overwriting rule (--force-rules): ${name}"
      cp "${SOURCE_RULE}" "${dst_entry}"
      printf '%s  %s\n' "${src_hash}" "${name}" >> "${TMP_MANIFEST}"
    elif [[ -n "${old_hash}" && "${dst_hash}" == "${old_hash}" ]]; then
      echo "    Upgrading unmodified default rule: ${name}"
      cp "${SOURCE_RULE}" "${dst_entry}"
      printf '%s  %s\n' "${src_hash}" "${name}" >> "${TMP_MANIFEST}"
    else
      echo "    Preserving customized rule: ${name} (pass --force-rules to overwrite)"
      RULES_CUSTOMIZED="true"
      if [[ -n "${old_hash}" ]]; then
        printf '%s  %s\n' "${old_hash}" "${name}" >> "${TMP_MANIFEST}"
      fi
    fi
  fi

  for dst_other in "${PLUGIN_DIR}/rules"/*; do
    [[ -e "${dst_other}" ]] || continue
    other_name="$(basename "${dst_other}")"
    if [[ "${other_name}" != "${name}" ]]; then
      echo "    Removing stale rule entry: ${other_name}"
      rm -rf "${dst_other}"
    fi
  done

  LC_ALL=C sort -k2 "${TMP_MANIFEST}" > "${TMP_MANIFEST}.sorted"
  mv -f "${TMP_MANIFEST}.sorted" "${RULES_MANIFEST}"
  rm -f "${TMP_MANIFEST}"
elif [[ "${SKIP_RULES}" -eq 1 && -f "${PLUGIN_DIR}/rules/AGENTS.md" ]]; then
  if [[ -f "${SOURCE_RULE}" ]]; then
    dst_norm="$(sha256_normalized_file "${PLUGIN_DIR}/rules/AGENTS.md")"
    src_norm="$(sha256_normalized_file "${SOURCE_RULE}")"
    if [[ "${dst_norm}" != "${src_norm}" ]]; then
      RULES_CUSTOMIZED="true"
    fi
  elif [[ -f "${INSTALL_MANIFEST}" ]] && grep -q '"rules_customized":[[:space:]]*true' "${INSTALL_MANIFEST}" 2>/dev/null; then
    RULES_CUSTOMIZED="true"
  fi
fi

echo "==> Running smoke checks against installed binary"
VER="$("${TARGET_BIN}" --version)"
echo "    ${VER}"
"${TARGET_BIN}" snapshot "${REPO_ROOT}" --max-bytes 1200 > /dev/null

BUILD_INFO_JSON="null"
if raw_bi="$("${TARGET_BIN}" --build-info 2>/dev/null)"; then
  raw_bi_trimmed="$(printf '%s' "${raw_bi}" | tr -d '\r\n')"
  if [[ "${raw_bi_trimmed}" == \{*\} ]]; then
    BUILD_INFO_JSON="${raw_bi_trimmed}"
  fi
fi

BIN_SHA="$(sha256_file "${TARGET_BIN}")"
BIN_BYTES="$(wc -c < "${TARGET_BIN}" | tr -d '[:space:]')"
SYNCED_AT="$(date -u +%Y-%m-%dT%H:%M:%SZ)"

SRC_KIND="archive"
SRC_GIT_SHA="null"
SRC_GIT_DIRTY="null"
if [[ -f "${CARGO_TOML}" ]]; then
  SRC_KIND="repo"
  if command -v git >/dev/null 2>&1; then
    if git_sha="$(git -C "${REPO_ROOT}" rev-parse --short=12 HEAD 2>/dev/null)"; then
      if [[ -n "${git_sha}" ]]; then
        SRC_GIT_SHA="\"$(json_escape "${git_sha}")\""
      fi
    fi
    if git_status="$(git -C "${REPO_ROOT}" status --porcelain 2>/dev/null)"; then
      if [[ -z "${git_status}" ]]; then
        SRC_GIT_DIRTY="false"
      else
        SRC_GIT_DIRTY="true"
      fi
    fi
  fi
fi

MANIFEST_PLUGIN_VER="null"
if [[ -f "${PLUGIN_DIR}/plugin.json" ]]; then
  parsed_pver="$(sed -n 's/^[[:space:]]*"version"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "${PLUGIN_DIR}/plugin.json" | head -n 1)"
  if [[ -n "${parsed_pver}" ]]; then
    MANIFEST_PLUGIN_VER="\"$(json_escape "${parsed_pver}")\""
  fi
fi

TMP_REL_LIST="${INSTALL_MANIFEST}.files.$$"
TMP_BUNDLE_LINES="${INSTALL_MANIFEST}.bundle.$$"
: > "${TMP_REL_LIST}"
[[ -f "${PLUGIN_DIR}/plugin.json" ]] && printf '%s\n' "plugin.json" >> "${TMP_REL_LIST}"
[[ -f "${PLUGIN_DIR}/LICENSE" ]] && printf '%s\n' "LICENSE" >> "${TMP_REL_LIST}"
[[ -f "${PLUGIN_DIR}/rules/AGENTS.md" ]] && printf '%s\n' "rules/AGENTS.md" >> "${TMP_REL_LIST}"
for sub in assets skills; do
  if [[ -d "${PLUGIN_DIR}/${sub}" ]]; then
    (cd "${PLUGIN_DIR}" && find "${sub}" -type f | sed 's|^\./||') >> "${TMP_REL_LIST}"
  fi
done
LC_ALL=C sort -u "${TMP_REL_LIST}" > "${TMP_REL_LIST}.sorted"

: > "${TMP_BUNDLE_LINES}"
MANAGED_JSON_ENTRIES=""
while IFS= read -r rel_path; do
  [[ -z "${rel_path}" ]] && continue
  file_sha="$(sha256_normalized_file "${PLUGIN_DIR}/${rel_path}")"
  printf '%s  %s\n' "${rel_path}" "${file_sha}" >> "${TMP_BUNDLE_LINES}"
  if [[ -n "${MANAGED_JSON_ENTRIES}" ]]; then
    MANAGED_JSON_ENTRIES="${MANAGED_JSON_ENTRIES},"$'\n'
  fi
  MANAGED_JSON_ENTRIES="${MANAGED_JSON_ENTRIES}    \"$(json_escape "${rel_path}")\": \"${file_sha}\""
done < "${TMP_REL_LIST}.sorted"

BUNDLE_SHA="$(sha256_file "${TMP_BUNDLE_LINES}")"
rm -f "${TMP_REL_LIST}" "${TMP_REL_LIST}.sorted" "${TMP_BUNDLE_LINES}"

TMP_INSTALL_MANIFEST="${INSTALL_MANIFEST}.tmp.$$"
{
  printf '{\n'
  printf '  "schema_version": 1,\n'
  printf '  "plugin_name": "agyrs",\n'
  printf '  "plugin_version": %s,\n' "${MANIFEST_PLUGIN_VER}"
  printf '  "mode": "code-only",\n'
  printf '  "synced_at": "%s",\n' "${SYNCED_AT}"
  printf '  "source": {\n'
  printf '    "kind": "%s",\n' "${SRC_KIND}"
  printf '    "git_sha": %s,\n' "${SRC_GIT_SHA}"
  printf '    "git_dirty": %s\n' "${SRC_GIT_DIRTY}"
  printf '  },\n'
  printf '  "binaries": {\n'
  printf '    "agyrs": {\n'
  printf '      "path": "bin/agyrs",\n'
  printf '      "sha256": "%s",\n' "${BIN_SHA}"
  printf '      "bytes": %s,\n' "${BIN_BYTES}"
  printf '      "version": "%s",\n' "$(json_escape "${VER}")"
  printf '      "build_info": %s\n' "${BUILD_INFO_JSON}"
  printf '    }\n'
  printf '  },\n'
  printf '  "bundle_sha256": "%s",\n' "${BUNDLE_SHA}"
  printf '  "rules_customized": %s,\n' "${RULES_CUSTOMIZED}"
  if [[ -n "${MANAGED_JSON_ENTRIES}" ]]; then
    printf '  "managed_files": {\n%s\n  }\n' "${MANAGED_JSON_ENTRIES}"
  else
    printf '  "managed_files": {}\n'
  fi
  printf '}\n'
} > "${TMP_INSTALL_MANIFEST}"
mv -f "${TMP_INSTALL_MANIFEST}" "${INSTALL_MANIFEST}"
echo "==> Wrote install manifest -> ${INSTALL_MANIFEST} (bundle=${BUNDLE_SHA:0:12})"

echo "Plugin install completed cleanly."
