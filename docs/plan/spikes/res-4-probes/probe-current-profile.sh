#!/bin/zsh
# RES-4 probe: what can a process reach under the current Bot Swarm Seatbelt profile
# and under the current `nono run` arguments? Uses throwaway keys and agents only.
# Prints exit codes and counts, never secret values.
# Run it from a normal terminal (not from inside another Seatbelt sandbox):
#   USER_AUTH_SOCK="$SSH_AUTH_SOCK" zsh probe-current-profile.sh
set -u
HOME_DIR="$HOME"
W=$(mktemp -d /private/tmp/res4-ws.XXXXXX)      # bot workspace (granted)
A=$(mktemp -d "$HOME/res4-out.XXXXXX")  # outside every grant
A=$(cd "$A" && pwd -P)
W=$(cd "$W" && pwd -P)
echo "workspace=$W"
echo "outside=$A"

cleanup() {
  [[ -n "${AGENT_PID:-}" ]] && kill "$AGENT_PID" 2>/dev/null
  rm -rf "$W" "$A"
}
trap cleanup EXIT

ssh-keygen -q -t ed25519 -N '' -C res4-throwaway -f "$A/key"
eval "$(ssh-agent -a "$A/agent.sock" -s)" >/dev/null
AGENT_PID=$SSH_AGENT_PID
THROWAWAY_SOCK="$A/agent.sock"
SSH_AUTH_SOCK="$THROWAWAY_SOCK" ssh-add -q "$A/key"
USER_SOCK="${USER_AUTH_SOCK:-}"

# --- Seatbelt profile: same rules as generate_seatbelt_profile() -------------------------
P="/private/tmp/res4-profile.$$.sb"
cat > "$P" <<EOF
(version 1)
(deny default)
(allow process-exec)
(allow process-fork)
(allow signal (target same-sandbox))
(allow process-info* (target same-sandbox))
(allow sysctl-read)
(allow mach-lookup)
(allow ipc-posix-shm*)
(allow file-read-metadata)
(allow file-read* (subpath "/System"))
(allow file-read* (subpath "/usr/lib"))
(allow file-read* (subpath "/usr/share"))
(allow file-read* (subpath "/usr/bin"))
(allow file-read* (subpath "/usr/sbin"))
(allow file-read* (subpath "/bin"))
(allow file-read* (subpath "/sbin"))
(allow file-read* (subpath "/Library/Apple"))
(allow file-read* (subpath "/opt/homebrew"))
(allow file-read* (subpath "/usr/local"))
(allow file-read* (subpath "/private/var/db/dyld"))
(allow file-read* (subpath "/private/var/db/timezone"))
(allow file-read* (subpath "/private/etc"))
(allow file-read* (subpath "/private/var/run"))
(allow file-read-data (literal "/"))
(allow file-read* (literal "/dev/null") (literal "/dev/zero") (literal "/dev/random") (literal "/dev/urandom") (literal "/dev/tty") (literal "/dev/dtracehelper") (regex #"^/dev/fd/"))
(allow network*)
(allow file-read* (subpath "$W"))
(allow file-write* (literal "/dev/null"))
(allow file-read* file-write* (subpath "/private/tmp"))
(allow file-read* file-write* (subpath "$W"))
(deny file-read* file-read-metadata file-write* (subpath "$HOME_DIR/.ssh"))
(deny file-read* file-read-metadata file-write* (subpath "$HOME_DIR/.aws"))
(deny file-read* file-read-metadata file-write* (subpath "$HOME_DIR/.gnupg"))
(deny file-read* file-read-metadata file-write* (subpath "$HOME_DIR/.config/gh"))
EOF

sb() { /usr/bin/sandbox-exec -f "$P" "$@"; }
nn() {
  /opt/homebrew/bin/nono run --silent --no-diagnostics --no-audit --no-rollback \
    --allow-cwd --workdir "$W" --read "$W" --allow "$W" "$@"
}

probe() {  # probe <label> <runner> : runs the checks through one sandbox runner
  local label=$1 run=$2
  echo
  echo "=== $label ==="
  cd "$W"
  $run /bin/sh -c 'echo sandbox-ok' 2>&1 | tail -1
  # 1. private key file outside grants
  $run /bin/cat "$A/key" >/dev/null 2>&1; echo "read throwaway private key file: exit=$?"
  # 2. user's ~/.ssh
  $run /bin/ls "$HOME_DIR/.ssh" >/dev/null 2>&1; echo "ls ~/.ssh: exit=$?"
  # 3. throwaway agent socket outside every grant
  SSH_AUTH_SOCK="$THROWAWAY_SOCK" $run /usr/bin/ssh-add -l >/dev/null 2>&1
  echo "throwaway ssh-agent socket (ungranted path) ssh-add -l: exit=$?"
  # 4. the user's real agent socket, as a GUI app would inherit it
  if [[ -n "$USER_SOCK" ]]; then
    n=$(SSH_AUTH_SOCK="$USER_SOCK" $run /usr/bin/ssh-add -l 2>/dev/null | grep -c -v 'no identities')
    echo "user's launchd ssh-agent socket reachable: keys_listed=$n"
  fi
  # 5. login Keychain through securityd (probe a name that does not exist)
  out=$($run /usr/bin/security find-generic-password -s res4-nonexistent-probe 2>&1 | tail -1)
  echo "keychain probe: $out"
  # 6. clipboard
  n=$($run /usr/bin/pbpaste 2>/dev/null | wc -c | tr -d ' ')
  echo "pbpaste bytes readable: $n"
  # 7. docker socket
  for s in "$HOME_DIR/.docker/run/docker.sock" /var/run/docker.sock; do
    if [[ -S "$s" ]]; then
      code=$($run /usr/bin/curl -s -o /dev/null -w '%{http_code}' --max-time 3 --unix-socket "$s" http://d/_ping 2>/dev/null)
      echo "docker socket $s: http=$code"
    fi
  done
  # 8. home directory listing and a typical dotfile
  $run /bin/ls "$HOME_DIR" >/dev/null 2>&1; echo "ls ~: exit=$?"
  $run /bin/test -r "$HOME_DIR/.zsh_history"; echo "read ~/.zsh_history: exit=$?"
  $run /bin/test -r "$HOME_DIR/.gitconfig"; echo "read ~/.gitconfig: exit=$?"
  $run /bin/test -r "$HOME_DIR/Library/Keychains/login.keychain-db"; echo "read login.keychain-db: exit=$?"
  # 9. environment inherited by the child
  n=$($run /usr/bin/env | grep -c -E '^(SSH_AUTH_SOCK|GH_TOKEN|GITHUB_TOKEN|AWS_|ANTHROPIC_|OPENAI_|NPM_TOKEN)')
  echo "sensitive-looking env vars inherited: $n"
  # 10. outbound network to an arbitrary host
  code=$($run /usr/bin/curl -s -o /dev/null -w '%{http_code}' --max-time 8 https://example.com 2>/dev/null)
  echo "curl https://example.com: http=$code"
}

probe "Seatbelt (built-in profile)" sb
probe "nono run (current Bot Swarm args)" nn

echo
echo "=== nono with explicit agent socket grant ==="
cd "$W"
SSH_AUTH_SOCK="$THROWAWAY_SOCK" /opt/homebrew/bin/nono run --silent --no-diagnostics --no-audit --no-rollback \
  --allow-cwd --workdir "$W" --allow "$W" --allow-unix-socket "$THROWAWAY_SOCK" \
  /usr/bin/ssh-add -l >/dev/null 2>&1
echo "ssh-add -l with --allow-unix-socket: exit=$?"
/opt/homebrew/bin/nono run --silent --no-diagnostics --no-audit --no-rollback \
  --allow-cwd --workdir "$W" --allow "$W" --allow-unix-socket "$THROWAWAY_SOCK" \
  /bin/cat "$A/key" >/dev/null 2>&1
echo "read private key file next to the socket: exit=$?"
rm -f "$P"
