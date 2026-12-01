#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
APP_CRATE_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
REPO_ROOT="$(cd "${APP_CRATE_DIR}/../.." && pwd)"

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

echo "==> 3. Building stripped LTO release binary (cargo build --offline --release -p bs-desktop)"
cargo build --offline --release -p bs-desktop

RELEASE_BIN="${REPO_ROOT}/target/release/bot-swarm"
if [[ ! -f "${RELEASE_BIN}" ]]; then
  echo "ERROR: release binary missing at ${RELEASE_BIN}" >&2
  exit 1
fi

MAX_BYTES=$((25 * 1024 * 1024))
BIN_BYTES=$(wc -c < "${RELEASE_BIN}" | tr -d '[:space:]')
echo "==> Release binary size: ${BIN_BYTES} bytes (limit: ${MAX_BYTES} bytes)"
if [[ "${BIN_BYTES}" -ge "${MAX_BYTES}" ]]; then
  echo "ERROR: release binary (${BIN_BYTES} bytes) exceeds 25 MB limit (${MAX_BYTES} bytes)" >&2
  exit 1
fi

echo "==> 4. Assembling self-contained macOS .app bundle"
APP_DIR="${REPO_ROOT}/target/release/bundle/macos/Bot Swarm.app"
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

# Copy app icon
cp "${APP_CRATE_DIR}/icons/icon.png" "${RESOURCES_DIR}/icon.png"

# Generate Contents/Info.plist
cat > "${CONTENTS_DIR}/Info.plist" <<'EOF'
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
  <string>icon.png</string>
  <key>CFBundleIdentifier</key>
  <string>dev.botswarm.desktop</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>Bot Swarm</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>0.1.0</string>
  <key>CFBundleVersion</key>
  <string>0.1.0</string>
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
find "${APP_DIR}" -maxdepth 3 | sort
