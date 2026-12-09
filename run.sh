#!/usr/bin/env bash
# Build Bot Swarm, install it as a new version, and run it (macOS).
#
# Every build goes into its own immutable directory and an atomic `current` symlink points at
# the newest one. A running app keeps executing from its own version directory, so installing
# while it runs is safe; it notices the new `current` and offers "Restart to Update" in the tray.
# User data in ~/.bot-swarm (including packages/local/ overrides) is never touched.
#
# Written for the macOS system bash (3.2): no mapfile, no associative arrays.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PACKAGE_SCRIPT="${REPO_ROOT}/apps/bs-desktop/scripts/package-macos.sh"
INSTALL_ROOT="${BOT_SWARM_INSTALL_ROOT:-${HOME}/Applications/Bot Swarm}"
VERSIONS_DIR="${INSTALL_ROOT}/versions"
CURRENT_LINK="${INSTALL_ROOT}/current"
APP_NAME="Bot Swarm.app"
APP_EXE_REL="Contents/MacOS/bot-swarm"
KEEP_VERSIONS="${BOT_SWARM_KEEP_VERSIONS:-3}"
QUIT_TIMEOUT_SECONDS=15

usage() {
  cat <<'EOF'
Usage: ./run.sh [options]
       ./run.sh [--debug] headless [daemon args...]

Build Bot Swarm, install it as a new version, and run it.

Default: build the skin SDK, bundled skins and the app; install the build as a new version;
point `current` at it; then start the app if it is not running. If it is running, it keeps
running and its tray menu offers "Restart to Update".

Options:
  --restart            Install, then quit the running app and start the new version.
  --no-launch          Install only; do not start the app. Alias: --install-only.
  --debug              Build the debug profile (faster builds; still packaged as an .app).
  --list               List installed versions; mark the current and running ones.
  --rollback           Point `current` at the version before it (add --restart to switch now).
  --relaunch           No build: quit the running app and start the `current` version.
  --clean              Delete old versions now (keeps the newest 3, current and running ones).
  -h, --help           Show this help.

Subcommand:
  headless [args...]   Build bs-headless and run `bot-swarm-daemon` in the foreground.
                       Arguments pass through; the default is `run`. Examples:
                         ./run.sh headless
                         ./run.sh headless run --home /tmp/bs-home --json-logs
                         ./run.sh headless status

Signing:
  A build has an ad-hoc signature, so the Keychain asks again after every update. To stop
  that, put the name of a code-signing certificate from your keychain into
  ~/.bot-swarm/codesign-identity (list them: security find-identity -v -p codesigning).

Environment:
  BOT_SWARM_INSTALL_ROOT   Install root (default: ~/Applications/Bot Swarm).
  BOT_SWARM_KEEP_VERSIONS  Number of newest versions to keep (default: 3).
  BS_CARGO_OFFLINE=0       Let cargo use the network (default: build --offline).

Layout:
  <root>/versions/<version>+<git sha>[-dirty][-debug]-<UTC timestamp>/Bot Swarm.app
  <root>/current -> versions/<newest build>
EOF
}

say() { printf '==> %s\n' "$*"; }
note() { printf '    %s\n' "$*"; }
die() {
  printf 'ERROR: %s\n' "$*" >&2
  exit 1
}

# Prints the canonical (symlink-free) path of an existing directory.
resolve_dir() {
  (cd -P -- "$1" 2>/dev/null && pwd -P)
}

need_cmd() {
  command -v "$1" >/dev/null 2>&1 || die "'$1' not found. $2"
}

require_macos() {
  [[ "$(uname -s)" == "Darwin" ]] ||
    die "The desktop app build is macOS-only. On Linux use: ./run.sh headless"
}

check_cargo() {
  need_cmd cargo "Install Rust from https://rustup.rs (the repo pins its toolchain in rust-toolchain.toml)."
}

check_app_build_prereqs() {
  require_macos
  check_cargo
  need_cmd node "Install Node.js 22 or newer (https://nodejs.org or a version manager such as fnm)."
  need_cmd npm "npm ships with Node.js; reinstall Node.js."
  if [[ ! -x "${REPO_ROOT}/node_modules/.bin/esbuild" ]]; then
    say "node_modules is missing or incomplete; running npm ci"
    (cd "${REPO_ROOT}" && npm ci) || die "npm ci failed. Fix the error above and run ./run.sh again."
  fi
}

cargo_offline_args() {
  if [[ "${BS_CARGO_OFFLINE:-1}" != "0" ]]; then
    printf '%s\n' "--offline"
  fi
}

workspace_version() {
  local version
  version="$(sed -n '/^\[workspace\.package\]/,/^\[/ s/^version *= *"\([^"]*\)".*/\1/p' \
    "${REPO_ROOT}/Cargo.toml" | head -n 1)"
  printf '%s\n' "${version:-0.0.0}"
}

# <version>+<git sha>[-dirty][-debug]-<UTC timestamp>; must match BuildId::parse in live_update.rs.
make_build_id() {
  local profile="$1" sha suffix=""
  sha="$(git -C "${REPO_ROOT}" rev-parse --short HEAD 2>/dev/null || true)"
  sha="${sha:-nogit}"
  if [[ -n "$(git -C "${REPO_ROOT}" status --porcelain 2>/dev/null || true)" ]]; then
    suffix="-dirty"
  fi
  if [[ "${profile}" == "debug" ]]; then
    suffix="${suffix}-debug"
  fi
  printf '%s+%s%s-%s\n' "$(workspace_version)" "${sha}" "${suffix}" "$(date -u +%Y%m%dT%H%M%SZ)"
}

# Build ID (version directory name) that `current` points to, or nothing.
current_build() {
  local target
  [[ -L "${CURRENT_LINK}" ]] || return 0
  target="$(readlink "${CURRENT_LINK}")"
  printf '%s\n' "${target##*/}"
}

# Installed build IDs, oldest first (ordered by the trailing UTC timestamp, then name).
installed_versions() {
  local dir name
  [[ -d "${VERSIONS_DIR}" ]] || return 0
  for dir in "${VERSIONS_DIR}"/*/; do
    [[ -d "${dir}" ]] || continue
    name="$(basename "${dir}")"
    [[ -d "${dir}${APP_NAME}" ]] || continue
    printf '%s\n' "${name}"
  done |
    sed -E -e 's/^(.*-([0-9]{8}T[0-9]{6}Z))$/\2 \1/' -e 't' -e 's/^/00000000T000000Z /' |
    sort |
    cut -d ' ' -f 2-
}

# Lines of "<pid><TAB><executable path>" for every running bot-swarm desktop process,
# wherever it was started from (versioned install, target/ bundle or `cargo run`).
bot_swarm_processes() {
  local pid exe
  ps -axww -o pid=,comm= 2>/dev/null | while read -r pid exe; do
    case "${exe}" in
      */bot-swarm) printf '%s\t%s\n' "${pid}" "${exe}" ;;
    esac
  done
}

# Build ID that an executable path belongs to, or nothing when it is outside VERSIONS_DIR.
build_of_exe() {
  local exe="$1" versions_real exe_dir rel
  versions_real="$(resolve_dir "${VERSIONS_DIR}")" || return 0
  exe_dir="$(resolve_dir "$(dirname "${exe}")")" || return 0
  case "${exe_dir}" in
    "${versions_real}"/*/"${APP_NAME}/Contents/MacOS")
      rel="${exe_dir#"${versions_real}"/}"
      printf '%s\n' "${rel%%/*}"
      ;;
  esac
}

# True when the process is the app itself, not an internal-* helper started from its binary.
is_main_instance() {
  local pid="$1" exe="$2" args
  args="$(ps -ww -o args= -p "${pid}" 2>/dev/null || true)"
  [[ -n "${args}" ]] || return 1
  case "${args#"${exe}"}" in
    " internal-"*) return 1 ;;
  esac
  return 0
}

# Lines of "<build id><TAB><pid>" for processes running from an installed version.
running_builds() {
  local pid exe build
  bot_swarm_processes | while IFS=$'\t' read -r pid exe; do
    build="$(build_of_exe "${exe}")"
    if [[ -n "${build}" ]]; then
      printf '%s\t%s\n' "${build}" "${pid}"
    fi
  done
}

# Lines of "<pid><TAB><executable path>" for running app instances (helpers excluded).
running_app_instances() {
  local pid exe
  bot_swarm_processes | while IFS=$'\t' read -r pid exe; do
    if is_main_instance "${pid}" "${exe}"; then
      printf '%s\t%s\n' "${pid}" "${exe}"
    fi
  done
  return 0
}

# Atomically repoints `current` at versions/<build id> with rename(2), then verifies it.
switch_current() {
  local build="$1" tmp="${INSTALL_ROOT}/.current.tmp.$$"
  [[ -d "${VERSIONS_DIR}/${build}/${APP_NAME}" ]] || die "version not installed: ${build}"
  if [[ -e "${CURRENT_LINK}" && ! -L "${CURRENT_LINK}" ]]; then
    die "${CURRENT_LINK} exists but is not a symlink; move it away and retry."
  fi
  rm -f "${tmp}"
  ln -s "versions/${build}" "${tmp}"
  # Plain `mv`/`ln -sf` would follow the existing symlink into the directory it points to.
  if [[ "$(uname -s)" == "Darwin" ]]; then
    mv -f -h "${tmp}" "${CURRENT_LINK}"
  else
    mv -f -T "${tmp}" "${CURRENT_LINK}"
  fi
  [[ "$(readlink "${CURRENT_LINK}")" == "versions/${build}" ]] ||
    die "failed to point ${CURRENT_LINK} at versions/${build}"
}

# Removes stale staging directories and all but the newest KEEP_VERSIONS versions.
# Never removes the current version or a version that a running process uses.
collect_garbage() {
  local current running versions total index=0 build staging pid
  [[ -d "${VERSIONS_DIR}" ]] || return 0
  [[ "${KEEP_VERSIONS}" =~ ^[1-9][0-9]*$ ]] || die "BOT_SWARM_KEEP_VERSIONS must be a positive integer"

  for staging in "${INSTALL_ROOT}"/.staging.*; do
    [[ -d "${staging}" ]] || continue
    pid="${staging##*.staging.}"
    if [[ ! "${pid}" =~ ^[0-9]+$ ]] || ! kill -0 "${pid}" 2>/dev/null; then
      rm -rf -- "${staging}"
      note "removed stale staging dir $(basename "${staging}")"
    fi
  done

  current="$(current_build)"
  running="$(running_builds | cut -f 1 | sort -u)"
  versions="$(installed_versions)"
  [[ -n "${versions}" ]] || return 0
  total="$(printf '%s\n' "${versions}" | wc -l | tr -d ' ')"

  while IFS= read -r build; do
    index=$((index + 1))
    [[ -n "${build}" ]] || continue
    if ((total - index < KEEP_VERSIONS)); then
      continue
    fi
    if [[ "${build}" == "${current}" ]]; then
      note "kept ${build} (current)"
      continue
    fi
    if [[ -n "${running}" ]] && printf '%s\n' "${running}" | grep -Fxq -- "${build}"; then
      note "kept ${build} (running)"
      continue
    fi
    case "${build}" in
      "" | . | .. | */*) continue ;;
    esac
    rm -rf -- "${VERSIONS_DIR:?}/${build}"
    note "removed ${build}"
  done <<<"${versions}"
}

launch_current() {
  local target app
  target="$(resolve_dir "${CURRENT_LINK}")" || die "${CURRENT_LINK} does not point to an installed version"
  app="${target}/${APP_NAME}"
  say "Starting ${target##*/}"
  # -n: always start a new instance; Launch Services would otherwise just focus another copy
  # with the same bundle ID. The resolved path lets the app find its own version directory.
  if ! open -n "${app}"; then
    die "could not start the app. Start it with: open -n \"${app}\""
  fi
}

# Sends SIGTERM to every running app instance and waits for them to exit (SIGKILL after a timeout).
quit_running_instances() {
  local instances pid exe waited=0 alive
  instances="$(running_app_instances)"
  [[ -n "${instances}" ]] || return 0
  while IFS=$'\t' read -r pid exe; do
    say "Quitting running Bot Swarm (pid ${pid}, ${exe})"
    kill -TERM "${pid}" 2>/dev/null || true
  done <<<"${instances}"

  while :; do
    alive=""
    while IFS=$'\t' read -r pid exe; do
      if kill -0 "${pid}" 2>/dev/null; then alive="${alive} ${pid}"; fi
    done <<<"${instances}"
    [[ -n "${alive}" ]] || return 0
    if ((waited >= QUIT_TIMEOUT_SECONDS * 5)); then
      say "Still running after ${QUIT_TIMEOUT_SECONDS}s; sending SIGKILL to${alive}"
      # shellcheck disable=SC2086 # word splitting of the PID list is intended
      kill -KILL ${alive} 2>/dev/null || true
      sleep 1
      return 0
    fi
    sleep 0.2
    waited=$((waited + 1))
  done
}

# What to do after `current` changed: start, restart, or tell the user how to switch.
# $3 is the command that restarts into the new version without undoing the change;
# $4 the verb for messages ("Installed" or "Switched to").
after_switch() {
  local build="$1" launch_if_idle="$2" restart_cmd="$3" verb="$4" instances pid exe unmanaged=""
  if [[ "${NO_LAUNCH}" -eq 1 ]]; then
    say "${verb} ${build}. Not starting it (--no-launch)."
    return 0
  fi
  if [[ "${RESTART}" -eq 1 ]]; then
    quit_running_instances
    launch_current
    return 0
  fi
  instances="$(running_app_instances)"
  if [[ -z "${instances}" ]]; then
    if [[ "${launch_if_idle}" -eq 1 ]]; then
      launch_current
    else
      say "current -> ${build}. Start it with: ./run.sh --relaunch"
    fi
    return 0
  fi
  while IFS=$'\t' read -r pid exe; do
    if [[ -z "$(build_of_exe "${exe}")" ]]; then
      unmanaged="${unmanaged}${unmanaged:+, }pid ${pid} (${exe})"
    fi
  done <<<"${instances}"
  if [[ -n "${unmanaged}" ]]; then
    say "${verb} ${build}. Bot Swarm is running outside the versioned install: ${unmanaged}."
    note "That copy cannot offer Restart to Update. Quit it, or run ${restart_cmd}"
  else
    say "${verb} ${build}. The running app will offer Restart to Update; or run ${restart_cmd}"
  fi
}

# The user's code-signing identity: the first line of <Bot Swarm home>/codesign-identity that
# is not empty and not a comment. Prints nothing when no identity is set.
signing_identity() {
  local file="${BOT_SWARM_HOME:-${HOME}/.bot-swarm}/codesign-identity" id=""
  if [[ -f "${file}" ]]; then
    id="$(sed -e 's/^[[:space:]]*//' -e 's/[[:space:]]*$//' -e '/^$/d' -e '/^#/d' "${file}" | head -n 1)"
  fi
  case "${id}" in -*) id="" ;; esac
  printf '%s\n' "${id}"
}

# Signs the built app with the user's identity, if one is set. An ad-hoc signature is different
# for every build, so the Keychain asks again after every update. One identity keeps the
# permission. Core does the same when it installs a self-update (self_update/install.rs).
sign_with_identity() {
  local app="$1" id
  id="$(signing_identity)"
  [[ -n "${id}" ]] || return 0
  say "Signing with ${id}"
  if codesign --force --deep --preserve-metadata=entitlements --sign "${id}" "${app}" \
    && codesign --verify --deep --strict "${app}"; then
    note "signed: the Keychain keeps its permission across updates"
  else
    note "WARNING: could not sign with this identity. The build keeps its ad-hoc signature,"
    note "so the Keychain asks again."
  fi
}

cmd_install() {
  local profile="$1" build staging dest
  check_app_build_prereqs
  build="$(make_build_id "${profile}")"
  dest="${VERSIONS_DIR}/${build}"
  [[ ! -e "${dest}" ]] || die "${dest} already exists; run ./run.sh again"
  mkdir -p "${VERSIONS_DIR}"

  # Build into a staging dir next to versions/ and publish it with one rename, so a
  # half-built version never appears under versions/.
  staging="${INSTALL_ROOT}/.staging.$$"
  rm -rf -- "${staging}"
  mkdir -p "${staging}"
  STAGING_DIR="${staging}"
  trap 'if [[ -n "${STAGING_DIR:-}" ]]; then rm -rf -- "${STAGING_DIR}"; fi' EXIT

  say "Building ${build} (${profile})"
  "${PACKAGE_SCRIPT}" --out "${staging}" --profile "${profile}" --build-id "${build}" --quiet
  [[ -x "${staging}/${APP_NAME}/${APP_EXE_REL}" ]] || die "packaging did not produce ${APP_NAME}"
  sign_with_identity "${staging}/${APP_NAME}"

  mv "${staging}" "${dest}"
  STAGING_DIR=""
  switch_current "${build}"
  say "Installed ${dest}"
  note "current -> versions/${build}"

  say "Cleaning old versions (keeping the newest ${KEEP_VERSIONS})"
  collect_garbage
  after_switch "${build}" 1 "./run.sh --restart" "Installed"
}

cmd_list() {
  local versions current running build marks pids
  versions="$(installed_versions)"
  printf 'Install root: %s\n' "${INSTALL_ROOT}"
  if [[ -z "${versions}" ]]; then
    printf '  (no versions installed)\n'
    return 0
  fi
  current="$(current_build)"
  running="$(running_builds)"
  # Newest first.
  printf '%s\n' "${versions}" | sed -n '1!G;h;$p' | while IFS= read -r build; do
    marks=""
    if [[ "${build}" == "${current}" ]]; then marks=" [current]"; fi
    pids="$(printf '%s\n' "${running}" | awk -F '\t' -v b="${build}" '$1 == b { printf "%s%s", sep, $2; sep = "," }')"
    if [[ -n "${pids}" ]]; then marks="${marks} [running: pid ${pids}]"; fi
    printf '  %s%s\n' "${build}" "${marks}"
  done
}

cmd_rollback() {
  local versions current previous="" build
  versions="$(installed_versions)"
  current="$(current_build)"
  [[ -n "${current}" ]] || die "no current version under ${INSTALL_ROOT}"
  while IFS= read -r build; do
    [[ "${build}" == "${current}" ]] && break
    previous="${build}"
  done <<<"${versions}"
  [[ -n "${previous}" ]] || die "no version older than ${current} is installed"
  switch_current "${previous}"
  say "Rolled back: current -> versions/${previous} (was ${current})"
  after_switch "${previous}" 0 "./run.sh --relaunch" "Switched to"
}

cmd_relaunch() {
  require_macos
  [[ -n "$(current_build)" ]] || die "no current version under ${INSTALL_ROOT}; run ./run.sh first"
  quit_running_instances
  launch_current
}

cmd_clean() {
  say "Cleaning old versions in ${INSTALL_ROOT} (keeping the newest ${KEEP_VERSIONS})"
  collect_garbage
}

cmd_headless() {
  local profile="$1" bin
  shift
  check_cargo
  local -a cargo_args=(build -p bs-headless)
  if [[ "${profile}" == "release" ]]; then cargo_args+=(--release); fi
  if [[ -n "$(cargo_offline_args)" ]]; then cargo_args+=(--offline); fi
  say "Building bs-headless (${profile})"
  (cd "${REPO_ROOT}" && cargo "${cargo_args[@]}")
  bin="${REPO_ROOT}/target/${profile}/bot-swarm-daemon"
  [[ -x "${bin}" ]] || die "build did not produce ${bin}"
  if [[ $# -eq 0 ]]; then set -- run; fi
  say "Running bot-swarm-daemon $*"
  exec "${bin}" "$@"
}

main() {
  local action="install" profile="release" headless=0
  RESTART=0
  NO_LAUNCH=0
  while [[ $# -gt 0 ]]; do
    case "$1" in
      --restart) RESTART=1 ;;
      --no-launch | --install-only) NO_LAUNCH=1 ;;
      --debug) profile="debug" ;;
      --list) action="list" ;;
      --rollback) action="rollback" ;;
      --clean) action="clean" ;;
      --relaunch) action="relaunch" ;;
      -h | --help) usage; return 0 ;;
      headless)
        headless=1
        shift
        break
        ;;
      *)
        printf 'ERROR: unknown argument: %s\n\n' "$1" >&2
        usage >&2
        return 2
        ;;
    esac
    shift
  done
  if [[ "${RESTART}" -eq 1 && "${NO_LAUNCH}" -eq 1 ]]; then
    die "--restart and --no-launch cannot be used together"
  fi

  if [[ "${headless}" -eq 1 ]]; then
    cmd_headless "${profile}" "$@"
  fi
  case "${action}" in
    install) cmd_install "${profile}" ;;
    list) cmd_list ;;
    rollback) cmd_rollback ;;
    relaunch) cmd_relaunch ;;
    clean) cmd_clean ;;
  esac
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  main "$@"
fi
