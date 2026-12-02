#!/bin/zsh
# RES-4 probe 2: tightened Seatbelt profile + brokered ssh-agent socket, end to end.
# Throwaway keys, agents, sshd on 127.0.0.1 only. Prints exit codes and counts only.
# It adds and then deletes one dummy login Keychain item (res4-probe-item).
# Run it from a normal terminal (not from inside another Seatbelt sandbox):
#   USER_AUTH_SOCK="$SSH_AUTH_SOCK" zsh probe-brokered-ssh.sh
set -u
HOME_DIR="$HOME"
USER_SOCK="${USER_AUTH_SOCK:-}"
W=$(mktemp -d /private/tmp/res4-ws.XXXXXX); W=$(cd "$W" && pwd -P)         # bot workspace
B=$(mktemp -d /private/tmp/res4-broker.XXXXXX); B=$(cd "$B" && pwd -P)    # broker dir (host side)
S=$(mktemp -d "$HOME_DIR/res4-srv.XXXXXX"); S=$(cd "$S" && pwd -P)  # "remote server" + key store, outside all grants
PORT_A=22722; PORT_B=22723
DEVDIR=$(xcode-select -p)
REALGIT=$(xcrun -f git)
PIDS=()
cleanup() {
  for p in $PIDS; do kill "$p" 2>/dev/null; done
  /usr/bin/security delete-generic-password -s res4-probe-item >/dev/null 2>&1
  rm -rf "$W" "$B" "$S" /private/tmp/res4-hard.$$.sb /private/tmp/res4-cur.$$.sb
}
trap cleanup EXIT

# ---- host side: bot key, broker agent, two fake "remote" sshd servers -------------------
ssh-keygen -q -t ed25519 -N '' -C res4-bot-key -f "$S/botkey"
ssh-keygen -q -t ed25519 -N '' -f "$S/hostkey_a"
ssh-keygen -q -t ed25519 -N '' -f "$S/hostkey_b"
cp "$S/botkey.pub" "$S/authorized_keys"
for spec in "a:$PORT_A" "b:$PORT_B"; do
  n=${spec%%:*}; port=${spec##*:}
  /usr/sbin/sshd -D -e -f /dev/null -p "$port" -h "$S/hostkey_$n" \
    -o ListenAddress=127.0.0.1 -o AuthorizedKeysFile="$S/authorized_keys" \
    -o StrictModes=no -o UsePAM=no -o PidFile=none -o PasswordAuthentication=no \
    -o KbdInteractiveAuthentication=no 2>"$S/sshd_$n.log" &
  PIDS+=($!)
done
sleep 1
# known_hosts and ssh config that the broker would generate for the bot (public data only)
mkdir -p "$B/ssh"
{ echo "[127.0.0.1]:$PORT_A $(cut -d' ' -f1,2 "$S/hostkey_a.pub")"
  echo "[127.0.0.1]:$PORT_B $(cut -d' ' -f1,2 "$S/hostkey_b.pub")"; } > "$B/ssh/known_hosts"
cat > "$B/ssh/config" <<EOF
Host *
  UserKnownHostsFile $B/ssh/known_hosts
  StrictHostKeyChecking yes
  IdentityFile none
  IdentitiesOnly no
  BatchMode yes
EOF
# broker agent 1: key usable for any host
eval "$(ssh-agent -a "$B/agent.sock" -s)" >/dev/null; PIDS+=($SSH_AGENT_PID)
SSH_AUTH_SOCK="$B/agent.sock" ssh-add -q "$S/botkey"
# broker agent 2: same key, destination-constrained to server A only
eval "$(ssh-agent -a "$B/agent-a-only.sock" -s)" >/dev/null; PIDS+=($SSH_AGENT_PID)
SSH_AUTH_SOCK="$B/agent-a-only.sock" ssh-add -q -H "$B/ssh/known_hosts" -h "[127.0.0.1]:$PORT_A" "$S/botkey" 2>"$S/constraint.log"
echo "add destination-constrained key: exit=$? $(head -1 "$S/constraint.log")"
# bare repo on the "remote"
git init -q --bare "$S/remote.git"

# throwaway Keychain item created the same way go-keyring (gh) creates items
/usr/bin/security add-generic-password -s res4-probe-item -a res4 -w dummy-not-a-secret >/dev/null 2>&1
echo "throwaway keychain item created: exit=$?"

common_rules() {
cat <<EOF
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
(allow file-read* (subpath "/usr/libexec"))
(allow file-read* (subpath "/bin"))
(allow file-read* (subpath "/sbin"))
(allow file-read* (subpath "/Library/Apple"))
(allow file-read* (subpath "/Library/Developer"))
(allow file-read* (subpath "$DEVDIR"))
(allow file-read* (subpath "/opt/homebrew"))
(allow file-read* (subpath "/usr/local"))
(allow file-read* (subpath "/private/var/db/dyld"))
(allow file-read* (subpath "/private/var/db/timezone"))
(allow file-read* (subpath "/private/etc"))
(allow file-read* (subpath "/private/var/run"))
(allow file-read-data (literal "/"))
(allow file-read* (literal "/dev/null") (literal "/dev/zero") (literal "/dev/random") (literal "/dev/urandom") (literal "/dev/tty") (literal "/dev/dtracehelper") (regex #"^/dev/fd/"))
(allow file-read* (subpath "$W"))
(allow file-write* (literal "/dev/null"))
(allow file-read* file-write* (subpath "$W"))
(allow file-read* (subpath "$B/ssh"))
(deny file-read* file-read-metadata file-write* (subpath "$HOME_DIR/.ssh"))
EOF
}
CUR=/private/tmp/res4-cur.$$.sb; HARD=/private/tmp/res4-hard.$$.sb
{ common_rules; echo '(allow network*)'; } > "$CUR"
{ common_rules
  cat <<EOF
;; IP networking only; AF_UNIX connect is denied unless listed here
(allow network-outbound (remote ip "*:*"))
(allow network-outbound (remote unix-socket (path-literal "/private/var/run/mDNSResponder")))
(allow network-outbound (remote unix-socket (path-literal "$B/agent.sock")))
(allow network-outbound (remote unix-socket (path-literal "$B/agent-a-only.sock")))
;; mach services a coding agent does not need
(deny mach-lookup (global-name "com.apple.pasteboard.1"))
(deny mach-lookup (global-name "com.apple.SecurityServer"))
(deny mach-lookup (global-name "com.apple.securityd.xpc"))
(deny mach-lookup (global-name "com.apple.security.agent"))
EOF
} > "$HARD"

printf '[user]\n\tname = res4-bot\n\temail = bot@example.invalid\n[core]\n\tsshCommand = /usr/bin/ssh -F %s/ssh/config\n' "$B" > "$B/ssh/gitconfig"
export GIT_CONFIG_GLOBAL="$B/ssh/gitconfig"
SSH="/usr/bin/ssh -F $B/ssh/config"

run_checks() {
  local label=$1 prof=$2
  echo; echo "=== $label ==="
  cd "$W"
  local sb=(/usr/bin/sandbox-exec -f "$prof")
  $sb /bin/sh -c 'echo sandbox-ok' 2>&1 | tail -1
  if [[ -n "$USER_SOCK" ]]; then
    n=$(SSH_AUTH_SOCK="$USER_SOCK" $sb /usr/bin/ssh-add -l 2>/dev/null | grep -c -v -e 'no identities' -e '^$')
    echo "user's real ssh-agent: keys_listed=$n"
  fi
  if [[ -S "$HOME_DIR/.docker/run/docker.sock" ]]; then
    code=$($sb /usr/bin/curl -s -o /dev/null -w '%{http_code}' --max-time 3 --unix-socket "$HOME_DIR/.docker/run/docker.sock" http://d/_ping 2>/dev/null)
    echo "docker socket: http=$code"
  fi
  n=$($sb /usr/bin/pbpaste 2>/dev/null | wc -c | tr -d ' '); echo "clipboard bytes readable: $n"
  n=$($sb /usr/bin/security find-generic-password -s res4-probe-item -w 2>/dev/null | wc -c | tr -d ' ')
  echo "throwaway keychain secret bytes readable: $n"
  code=$($sb /usr/bin/curl -s -o /dev/null -w '%{http_code}' --max-time 8 https://example.com 2>/dev/null)
  echo "curl https://example.com: http=$code"
  $sb $REALGIT ls-remote -q https://github.com/git/git.git HEAD >/dev/null 2>&1; echo "git ls-remote https://github.com: exit=$?"
  $sb /bin/cat "$S/botkey" >/dev/null 2>&1; echo "read bot private key file: exit=$?"
  out=$(SSH_AUTH_SOCK="$B/agent.sock" $sb ${=SSH} -p $PORT_A 127.0.0.1 'echo ssh-ok' 2>&1 | tail -1)
  echo "ssh to server A via broker agent: $out"
}

run_checks "current profile shape (allow network*)" "$CUR"
run_checks "tightened profile (IP only + listed sockets, mach denies)" "$HARD"

echo; echo "=== brokered git push over SSH, tightened profile ==="
cd "$W"
git init -q . && git -c user.name=bot -c user.email=bot@example.invalid commit -q --allow-empty -m "res4 probe"
SSH_AUTH_SOCK="$B/agent.sock" /usr/bin/sandbox-exec -f "$HARD" $REALGIT push -q "ssh://127.0.0.1:$PORT_A$S/remote.git" HEAD:refs/heads/main 2>&1 | tail -2
echo "git push: exit=${pipestatus[1]}"
echo "remote now has: $(git --git-dir="$S/remote.git" log --oneline -1 main 2>&1)"

echo; echo "=== destination-constrained key (allowed: server A only) ==="
for spec in "A:$PORT_A" "B:$PORT_B"; do
  n=${spec%%:*}; port=${spec##*:}
  out=$(SSH_AUTH_SOCK="$B/agent-a-only.sock" /usr/bin/sandbox-exec -f "$HARD" ${=SSH} -p $port 127.0.0.1 'echo ssh-ok' 2>&1 | tail -1)
  echo "server $n: $out"
done
# unconstrained agent can reach B (control)
out=$(SSH_AUTH_SOCK="$B/agent.sock" /usr/bin/sandbox-exec -f "$HARD" ${=SSH} -p $PORT_B 127.0.0.1 'echo ssh-ok' 2>&1 | tail -1)
echo "control, unconstrained key to server B: $out"

echo; echo "=== can the agent protocol leak the key? ==="
SSH_AUTH_SOCK="$B/agent.sock" /usr/bin/sandbox-exec -f "$HARD" /usr/bin/ssh-add -L 2>/dev/null | awk '{print "agent returns only:", $1, "(public key),", length($2), "chars"}'

echo; echo "=== nono: default read scope and unix sockets ==="
cd "$W"
NN=(/opt/homebrew/bin/nono run --silent --no-diagnostics --no-audit --no-rollback --allow-cwd --workdir "$W" --allow "$W")
$NN /bin/cat "$S/botkey" >/dev/null 2>&1; echo "nono: read key under ~/work (ungranted): exit=$?"
code=$($NN /usr/bin/curl -s -o /dev/null -w '%{http_code}' --max-time 3 --unix-socket "$HOME_DIR/.docker/run/docker.sock" http://d/_ping 2>/dev/null); echo "nono default net: docker socket http=$code"
code=$($NN --allow-domain example.com /usr/bin/curl -s -o /dev/null -w '%{http_code}' --max-time 5 --unix-socket "$HOME_DIR/.docker/run/docker.sock" http://d/_ping 2>/dev/null); echo "nono --allow-domain (proxy mode): docker socket http=$code"
code=$($NN --allow-domain example.com /usr/bin/curl -s -o /dev/null -w '%{http_code}' --max-time 8 https://example.com 2>/dev/null); echo "nono --allow-domain example.com: example.com http=$code"
code=$($NN --allow-domain example.com /usr/bin/curl -s -o /dev/null -w '%{http_code}' --max-time 8 https://example.org 2>/dev/null); echo "nono --allow-domain example.com: example.org http=$code"
if [[ -n "$USER_SOCK" ]]; then
  n=$(SSH_AUTH_SOCK="$USER_SOCK" $NN --allow-domain example.com /usr/bin/ssh-add -l 2>/dev/null | grep -c -v -e 'no identities' -e '^$'); echo "nono proxy mode: user's real ssh-agent keys_listed=$n"
fi
SSH_AUTH_SOCK="$B/agent.sock" $NN --allow-domain example.com --allow-unix-socket "$B/agent.sock" /usr/bin/ssh-add -l >/dev/null 2>&1; echo "nono proxy mode + --allow-unix-socket broker: exit=$?"
n=$($NN /usr/bin/pbpaste 2>/dev/null | wc -c | tr -d ' '); echo "nono: clipboard bytes readable: $n"
n=$($NN /usr/bin/security find-generic-password -s res4-probe-item -w 2>/dev/null | wc -c | tr -d ' '); echo "nono: throwaway keychain secret bytes readable: $n"
