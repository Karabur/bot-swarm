# bs-headless (`bot-swarm-daemon`)

The UI-less Bot Swarm node. It runs bots, tasks and triggers, and logs to journald, syslog or JSON
on stderr. Remote devices (the mobile app, desktop nodes, other headless nodes) connect to it
over the network.

## Run the daemon

```sh
bot-swarm-daemon run --listen 0.0.0.0:9443
```

Without `--listen`, the node accepts no remote connections. It still serves the local admin
socket at `<home>/run/admin.sock` (mode `0600`).

`bot-swarm-daemon install-service` writes a systemd unit that runs
`run --listen 0.0.0.0:9443` by default. Use `--listen <host:port>` to change the address, or
`--no-listen` to install a service without remote access. A headless node needs the listener for
remote vault unseal, so keep it on unless you use `--systemd-creds`.

The unit sets `HOME` for the daemon and its agents and makes it writable: agent CLIs keep their
config there (`~/.claude`, `~/.codex`). It is `$HOME` for `--user`, the home of the `--run-as`
user for a system unit, or `--service-home <path>`. Agents may not read the Bot Swarm home, so
`install-service` refuses a `HOME` that is the Bot Swarm home or inside it. Keep the Bot Swarm
home below `HOME` (the default `~/.bot-swarm` is).

## The vault

`bot-swarm-daemon init-vault` creates the encrypted vault. The passphrase must have at least 12
characters and at least 6 different characters.

`init-vault` and `unseal` never take the passphrase on the command line. In a terminal, they ask
for it with echo off (`init-vault` asks twice). For scripts, pipe it to stdin, or give
`--passphrase-file <path>`: the first line of that file is used. Keep that file readable only by
you (`chmod 600`); the command warns if other users can read it. The key is derived with Argon2id (64 MiB, 3
passes). A vault made by an older version with lower costs still opens, and is re-encrypted with
the current costs on the next unseal.

The vault starts locked after every restart. Unseal it with `bot-swarm-daemon unseal` or from a
paired admin client. After 3 wrong passphrases in a row, each further attempt must wait: 1 s,
then 2 s, 4 s and so on, up to 15 minutes. After 10 wrong passphrases in a row, unseal is locked
for an hour after each further failure. A correct passphrase resets the count. A restart also
resets it.

## The federation port

`--listen` opens one TCP port. Each connection selects its protocol with TLS ALPN:

| ALPN id     | Protocol                                   | Used by                  | Authentication                          |
| :---------- | :----------------------------------------- | :----------------------- | :-------------------------------------- |
| `bs-pair/1` | 1-time pairing ceremony                    | any device, once         | valid ticket from `bot-swarm-daemon pair` |
| `bs-ws/1`   | JSON-RPC over an mTLS WebSocket            | admin clients (mobile app) | pinned certificate with role `admin_client` |
| `bs-peer/1` | length-prefixed JSON-RPC over mTLS         | peer nodes               | pinned certificate with role `peer_node` |
| (none)      | same as `bs-peer/1`                        | older peer clients       | pinned certificate with role `peer_node` |

Pairing and RPC use the same port on purpose. A paired device stores the ticket's `host:port` and
reconnects to that address for RPC.

An unpaired device fails at the TLS handshake on `bs-ws/1` and `bs-peer/1`. On `bs-pair/1` it can
only run the pairing ceremony. That ceremony fails without a ticket that the running daemon
issued, that is less than 5 minutes old, and that was not used before.

## Pair a device

1. Start the daemon with `--listen` (see above).
2. On the server, mint a ticket:

   ```sh
   bot-swarm-daemon pair --role admin-client
   ```

   The ticket holds the address devices connect to. Without `--endpoint`, the daemon uses its
   `--listen` address, or this machine's LAN address if it listens on all interfaces (`0.0.0.0`).
   If the daemon listens only on loopback, or cannot find an address, the command fails and asks
   for `--endpoint`. Give `--endpoint` for a Tailscale or NAT address:

   ```sh
   bot-swarm-daemon pair --role admin-client --endpoint 100.64.0.42:9443
   ```

   The command asks the running daemon for the ticket over the admin socket. If the daemon is
   not running, the command fails: only the running daemon can accept its tickets.

   `--role` goes into the ticket. The node records that role for the device, not the role the
   device claims: a phone needs `admin-client`, another node needs `peer-node`. A device of the
   other role cannot use the ticket. Pairing never replaces a paired peer: a device that reuses
   a paired node id or certificate with a different key is refused.
3. Scan the printed `bspair://` URI in the mobile app, or paste it.

## Unpair a device

List the paired devices and nodes, then unpair the one you no longer trust (a lost phone, a
sold machine):

```sh
bot-swarm-daemon peers
bot-swarm-daemon unpair <peer_id>
```

The node removes the peer from `paired_peers` and from the certificate pin cache, and closes the
peer's open connections at once. New connections from it fail at the TLS handshake. If the daemon
is not running, `unpair` edits `state.db` directly.

There is no key rotation yet. To give a device a new key, unpair it, reset its identity, and pair
it again with a new ticket. If a node loses its identity file, it gets a new node id; unpair the
old id on each peer and pair again.

## Remote tasks and merges

- A task that a remote client spins off goes into the node's `SessionScheduler`. The node's
  session executor runs it. With `use_worktree`, the task gets its own git worktree under
  `<home>/worktrees/<project_id>/`. This needs a trusted project with a git repository on this
  node. If that is not available, the request fails and nothing is enqueued.
- A remote merge merges the task branch into the current `HEAD` of the project repository. The
  task must be finished and its worktree must have no uncommitted changes. On success, the node
  removes the worktree and deletes the branch. On a conflict or any other failure, the node
  aborts the merge, keeps the worktree and branch, and returns the reason to the client.
