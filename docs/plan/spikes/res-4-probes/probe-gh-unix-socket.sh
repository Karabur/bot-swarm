#!/bin/zsh
# RES-4 probe 3: does `gh` send plain HTTP through `http_unix_socket`, so that a host-side
# broker can inject the real token without TLS interception?
# A fake broker listens on a Unix socket, prints what it receives and answers one request.
# `gh` gets only a placeholder token. Run it from a normal terminal.
set -u
D=$(mktemp -d /private/tmp/res4-gh.XXXXXX)
trap 'rm -rf "$D"' EXIT
mkdir -p "$D/cfg"
cat > "$D/srv.py" <<'EOF'
import socket, sys
s = socket.socket(socket.AF_UNIX); s.bind(sys.argv[1]); s.listen(1)
c, _ = s.accept()
data = c.recv(65536)
if data[:1] == b'\x16':
    print("RECEIVED: TLS ClientHello (encrypted)")
else:
    head = data.split(b"\r\n\r\n")[0].decode(errors="replace").split("\r\n")
    print("RECEIVED plaintext:", head[0])
    for h in head[1:]:
        if h.lower().startswith(("host:", "authorization:")):
            print("  ", h)
    body = b'{"login":"broker-injected-identity"}'
    c.sendall(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: %d\r\n\r\n" % len(body) + body)
c.close()
EOF
printf 'http_unix_socket: %s\n' "$D/b.sock" > "$D/cfg/config.yml"
python3 "$D/srv.py" "$D/b.sock" > "$D/srv.log" 2>&1 &
sleep 1
echo "gh output: $(GH_CONFIG_DIR="$D/cfg" GH_TOKEN=BS_PLACEHOLDER_not_a_token gh api user 2>&1 | head -3)"
sleep 0.5
cat "$D/srv.log"
