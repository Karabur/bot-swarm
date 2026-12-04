#!/usr/bin/env bash
# Builds the skin SDK, bundled skins and the bs-desktop binary, then assembles
# "Bot Swarm.app". Used standalone and by the repository's ./run.sh.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
APP_CRATE_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
REPO_ROOT="$(cd "${APP_CRATE_DIR}/../.." && pwd)"

usage() {
  cat <<'EOF'
Usage: package-macos.sh [--out DIR] [--profile release|debug] [--build-id ID] [--quiet]

  --out DIR        Directory that receives "Bot Swarm.app"
                   (default: target/<profile>/bundle/macos).
  --profile NAME   Cargo profile: release (default; stripped LTO, 25 MB size gate) or debug.
  --build-id ID    Build ID embedded in the binary and Info.plist
                   (default: $BOT_SWARM_BUILD_ID, else computed by build.rs).
  --quiet          Skip the bundle file listing at the end.

Environment: BS_CARGO_OFFLINE=0 lets cargo use the network (default: --offline).
EOF
}

PROFILE="release"
OUT_DIR=""
QUIET=0
while [[ $# -gt 0 ]]; do
  case "$1" in
    --out) OUT_DIR="${2:?--out needs a directory}"; shift 2 ;;
    --profile) PROFILE="${2:?--profile needs release or debug}"; shift 2 ;;
    --build-id) export BOT_SWARM_BUILD_ID="${2:?--build-id needs a value}"; shift 2 ;;
    --quiet) QUIET=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) echo "ERROR: unknown argument: $1" >&2; usage >&2; exit 2 ;;
  esac
done

case "${PROFILE}" in
  release) CARGO_PROFILE_ARGS=(--release) ;;
  debug) CARGO_PROFILE_ARGS=() ;;
  *) echo "ERROR: --profile must be release or debug (got: ${PROFILE})" >&2; exit 2 ;;
esac
CARGO_OFFLINE_ARGS=(--offline)
if [[ "${BS_CARGO_OFFLINE:-1}" == "0" ]]; then
  CARGO_OFFLINE_ARGS=()
fi

OUT_DIR="${OUT_DIR:-${REPO_ROOT}/target/${PROFILE}/bundle/macos}"
mkdir -p "${OUT_DIR}"
OUT_DIR="$(cd "${OUT_DIR}" && pwd)"

APP_VERSION="$(sed -n '/^\[workspace\.package\]/,/^\[/ s/^version *= *"\([^"]*\)".*/\1/p' "${REPO_ROOT}/Cargo.toml" | head -n 1)"
APP_VERSION="${APP_VERSION:-0.0.0}"

cd "${REPO_ROOT}"

echo "==> 1. Building @bot-swarm/skin-sdk"
npm run build --workspace=@bot-swarm/skin-sdk

echo "==> 2. Compiling bundled skin TypeScript entrypoints"
ESBUILD_BIN="${REPO_ROOT}/node_modules/.bin/esbuild"
if [[ ! -x "${ESBUILD_BIN}" ]]; then
  echo "ERROR: esbuild binary not found at ${ESBUILD_BIN}" >&2
  exit 1
fi

for skin in skin-classic-dashboard skin-iron-hud skin-rpg-islands; do
  SKIN_DIR="${REPO_ROOT}/packages/bundled/${skin}"
  "${ESBUILD_BIN}" "${SKIN_DIR}/skin.ts" \
    --bundle \
    --format=esm \
    --target=es2022 \
    --platform=browser \
    --alias:@bot-swarm/skin-sdk=skin://sdk/index.js \
    --external:skin://* \
    --outfile="${SKIN_DIR}/skin.js"
done

echo "==> 3. Building ${PROFILE} binary (cargo build ${CARGO_OFFLINE_ARGS[*]-} ${CARGO_PROFILE_ARGS[*]-} -p bs-desktop)"
cargo build ${CARGO_OFFLINE_ARGS[@]+"${CARGO_OFFLINE_ARGS[@]}"} ${CARGO_PROFILE_ARGS[@]+"${CARGO_PROFILE_ARGS[@]}"} -p bs-desktop

RELEASE_BIN="${REPO_ROOT}/target/${PROFILE}/bot-swarm"
if [[ ! -f "${RELEASE_BIN}" ]]; then
  echo "ERROR: ${PROFILE} binary missing at ${RELEASE_BIN}" >&2
  exit 1
fi

if [[ "${PROFILE}" == "release" ]]; then
  MAX_BYTES=$((25 * 1024 * 1024))
  BIN_BYTES=$(wc -c < "${RELEASE_BIN}" | tr -d '[:space:]')
  echo "==> Release binary size: ${BIN_BYTES} bytes (limit: ${MAX_BYTES} bytes)"
  if [[ "${BIN_BYTES}" -ge "${MAX_BYTES}" ]]; then
    echo "ERROR: release binary (${BIN_BYTES} bytes) exceeds 25 MB limit (${MAX_BYTES} bytes)" >&2
    exit 1
  fi
fi

echo "==> 4. Assembling self-contained macOS .app bundle in ${OUT_DIR}"
APP_DIR="${OUT_DIR}/Bot Swarm.app"
CONTENTS_DIR="${APP_DIR}/Contents"
MACOS_DIR="${CONTENTS_DIR}/MacOS"
RESOURCES_DIR="${CONTENTS_DIR}/Resources"

rm -rf "${APP_DIR}"
mkdir -p "${MACOS_DIR}" "${RESOURCES_DIR}/skin-sdk" "${RESOURCES_DIR}/bundled"

cp "${RELEASE_BIN}" "${MACOS_DIR}/bot-swarm"
chmod +x "${MACOS_DIR}/bot-swarm"

# Copy built @bot-swarm/skin-sdk dist assets
cp -R "${REPO_ROOT}/packages/skin-sdk/dist/." "${RESOURCES_DIR}/skin-sdk/"

# Copy bundled packages (plugin-workflows + 3 official skins)
for pkg in plugin-workflows skin-classic-dashboard skin-iron-hud skin-rpg-islands; do
  mkdir -p "${RESOURCES_DIR}/bundled/${pkg}"
  cp -R "${REPO_ROOT}/packages/bundled/${pkg}/." "${RESOURCES_DIR}/bundled/${pkg}/"
done

# Copy app icon (all sizes; regenerate with scripts/render-icons.mjs)
cp "${APP_CRATE_DIR}/icons/icon.icns" "${RESOURCES_DIR}/icon.icns"

# Generate Contents/Info.plist
BUILD_ID_PLIST=""
if [[ -n "${BOT_SWARM_BUILD_ID:-}" ]]; then
  BUILD_ID_PLIST="  <key>BotSwarmBuildId</key>
  <string>${BOT_SWARM_BUILD_ID}</string>"
fi
cat > "${CONTENTS_DIR}/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>en</string>
  <key>CFBundleDisplayName</key>
  <string>Bot Swarm</string>
  <key>CFBundleExecutable</key>
  <string>bot-swarm</string>
  <key>CFBundleIconFile</key>
  <string>icon.icns</string>
  <key>CFBundleIdentifier</key>
  <string>dev.botswarm.desktop</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>Bot Swarm</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>${APP_VERSION}</string>
  <key>CFBundleVersion</key>
  <string>${APP_VERSION}</string>
${BUILD_ID_PLIST}
  <key>LSMinimumSystemVersion</key>
  <string>13.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSFaceIDUsageDescription</key>
  <string>Authenticate high-risk Bot Swarm permission and sudo approvals.</string>
</dict>
</plist>
EOF

echo "==> 5. Signing .app bundle with entitlements (if codesign is available)"
if command -v codesign >/dev/null 2>&1; then
  codesign --force --deep --sign - --entitlements "${APP_CRATE_DIR}/entitlements.plist" "${APP_DIR}"
  codesign --verify --deep --strict "${APP_DIR}"
  echo "    codesign verification passed."
else
  echo "    codesign not found; skipping signing."
fi

echo "==> 6. Bundle summary"
ls -lh "${RELEASE_BIN}"
if [[ "${QUIET}" -eq 1 ]]; then
  echo "    ${APP_DIR}"
else
  find "${APP_DIR}" -maxdepth 3 | sort
fi
