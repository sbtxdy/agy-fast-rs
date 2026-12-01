#!/usr/bin/env bash
set -euo pipefail

# Installs or syncs the `agy-fast` Antigravity plugin on macOS / Linux.
#
# Usage:
#   bash scripts/install-plugin.sh [options]
#
# Options:
#   --plugin-dir <DIR>    Target plugin directory (default: ~/.gemini/config/plugins/agy-fast)
#   --binary <PATH>       Use a prebuilt `agy-fast` binary instead of compiling
#   --skip-checks         Skip cargo clippy & cargo test
#   --skip-skills         Do not sync skills/
#   --skip-rules          Do not sync rules/
#   --force-templates     Overwrite existing mcp_config.json and hooks.json
#   --dry-run             Print planned actions without writing files

PLUGIN_DIR="${HOME}/.gemini/config/plugins/agy-fast"
BINARY_PATH=""
SKIP_CHECKS=0
SKIP_SKILLS=0
SKIP_RULES=0
FORCE_TEMPLATES=0
DRY_RUN=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --plugin-dir)
      PLUGIN_DIR="$2"
      shift 2
      ;;
    --binary)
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
    --dry-run)
      DRY_RUN=1
      shift
      ;;
    -h|--help)
      sed -n '3,16p' "$0"
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      exit 2
      ;;
  esac
done

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
CARGO_TOML="${REPO_ROOT}/Cargo.toml"
SOURCE_MANIFEST="${REPO_ROOT}/plugin/plugin.json"
SOURCE_ASSETS="${REPO_ROOT}/plugin/assets"
SOURCE_MCP_TEMPLATE="${REPO_ROOT}/plugin/mcp_config.template.json"
SOURCE_HOOKS_TEMPLATE="${REPO_ROOT}/plugin/hooks.template.json"
SOURCE_LICENSE="${REPO_ROOT}/LICENSE"
SOURCE_SKILLS="${REPO_ROOT}/skills"
SOURCE_RULES="${REPO_ROOT}/rules"

cd "${REPO_ROOT}"

if [[ -f "${CARGO_TOML}" ]]; then
  CARGO_VER="$(awk '/^\[workspace\.package\]/{in_sec=1;next} /^\[/{in_sec=0} in_sec && /^version[[:space:]]*=/{gsub(/.*=[[:space:]]*"|".*/, ""); print; exit}' "${CARGO_TOML}")"
  if [[ -z "${CARGO_VER}" ]]; then
    echo "Error: could not parse [workspace.package] version from ${CARGO_TOML}" >&2
    exit 1
  fi

  if [[ -f "${SOURCE_MANIFEST}" ]]; then
    PLUGIN_VER="$(sed -n 's/^[[:space:]]*"version"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "${SOURCE_MANIFEST}" | head -n 1)"
    if [[ "${CARGO_VER}" != "${PLUGIN_VER}" ]]; then
      echo "Error: version mismatch: Cargo.toml has '${CARGO_VER}' but plugin/plugin.json has '${PLUGIN_VER}'." >&2
      exit 1
    fi
    echo "==> Verified Cargo.toml & plugin/plugin.json version alignment (${CARGO_VER})"
  fi
fi

if [[ -z "${BINARY_PATH}" ]]; then
  if [[ "${SKIP_CHECKS}" -eq 0 ]]; then
    echo "==> cargo clippy --workspace --all-targets -- -D warnings"
    cargo clippy --workspace --all-targets -- -D warnings
    echo "==> cargo test --workspace"
    cargo test --workspace
  fi
  echo "==> cargo build --release"
  cargo build --release
  RELEASE_BIN="${REPO_ROOT}/target/release/agy-fast"
else
  RELEASE_BIN="$(cd "$(dirname "${BINARY_PATH}")" && pwd)/$(basename "${BINARY_PATH}")"
fi

if [[ ! -f "${RELEASE_BIN}" ]]; then
  echo "Error: expected binary not found: ${RELEASE_BIN}" >&2
  exit 1
fi

PLUGIN_BIN_DIR="${PLUGIN_DIR}/bin"
TARGET_BIN="${PLUGIN_BIN_DIR}/agy-fast"
TARGET_MCP="${PLUGIN_DIR}/mcp_config.json"
TARGET_HOOKS="${PLUGIN_DIR}/hooks.json"

if [[ "${DRY_RUN}" -eq 1 ]]; then
  echo "[DryRun] Would install ${RELEASE_BIN} -> ${TARGET_BIN}"
  echo "[DryRun] Would sync plugin manifest/assets/LICENSE -> ${PLUGIN_DIR}"
  if [[ "${FORCE_TEMPLATES}" -eq 1 || ! -f "${TARGET_MCP}" ]]; then
    echo "[DryRun] Would render ${SOURCE_MCP_TEMPLATE} -> ${TARGET_MCP}"
  fi
  if [[ "${FORCE_TEMPLATES}" -eq 1 || ! -f "${TARGET_HOOKS}" ]]; then
    echo "[DryRun] Would render ${SOURCE_HOOKS_TEMPLATE} -> ${TARGET_HOOKS}"
  fi
  [[ "${SKIP_SKILLS}" -eq 0 ]] && echo "[DryRun] Would sync ${SOURCE_SKILLS} -> ${PLUGIN_DIR}/skills"
  [[ "${SKIP_RULES}" -eq 0 ]] && echo "[DryRun] Would sync ${SOURCE_RULES} -> ${PLUGIN_DIR}/rules"
  exit 0
fi

mkdir -p "${PLUGIN_BIN_DIR}"

echo "==> Installing binary -> ${TARGET_BIN}"
TMP_BIN="${TARGET_BIN}.tmp.$$"
cp "${RELEASE_BIN}" "${TMP_BIN}"
chmod +x "${TMP_BIN}"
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

if [[ -f "${SOURCE_MCP_TEMPLATE}" && ( "${FORCE_TEMPLATES}" -eq 1 || ! -f "${TARGET_MCP}" ) ]]; then
  echo "==> Rendering mcp_config.json -> ${TARGET_MCP}"
  render_template "${SOURCE_MCP_TEMPLATE}" "${TARGET_MCP}" "__AGY_FAST_BIN__" "${JSON_BIN}"
fi

if [[ -f "${SOURCE_HOOKS_TEMPLATE}" && ( "${FORCE_TEMPLATES}" -eq 1 || ! -f "${TARGET_HOOKS}" ) ]]; then
  echo "==> Rendering hooks.json -> ${TARGET_HOOKS}"
  render_template "${SOURCE_HOOKS_TEMPLATE}" "${TARGET_HOOKS}" "__AGY_FAST_BIN_CMD__" "${JSON_HOOK_BIN}"
fi

if [[ "${SKIP_SKILLS}" -eq 0 && -d "${SOURCE_SKILLS}" ]]; then
  echo "==> Syncing skills/ -> ${PLUGIN_DIR}/skills"
  rm -rf "${PLUGIN_DIR}/skills"
  mkdir -p "${PLUGIN_DIR}/skills"
  cp -R "${SOURCE_SKILLS}/." "${PLUGIN_DIR}/skills/"
fi

if [[ "${SKIP_RULES}" -eq 0 && -d "${SOURCE_RULES}" ]]; then
  echo "==> Syncing rules/ -> ${PLUGIN_DIR}/rules"
  rm -rf "${PLUGIN_DIR}/rules"
  mkdir -p "${PLUGIN_DIR}/rules"
  cp -R "${SOURCE_RULES}/." "${PLUGIN_DIR}/rules/"
fi

echo "==> Running smoke checks against installed binary"
VER="$("${TARGET_BIN}" --version)"
echo "    ${VER}"
"${TARGET_BIN}" snapshot "${REPO_ROOT}" --max-bytes 1200 > /dev/null

echo "Plugin install completed cleanly."
