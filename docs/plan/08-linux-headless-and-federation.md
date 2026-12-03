# Phase 8: Linux Support, Headless Syslog Daemon, Remote-Unseal Vault, & Leaderless Federation

> **Pre-Read Required:** [`00-workspace-and-conventions.md`](./00-workspace-and-conventions.md)
> **Milestone:** **`v1.1-federated` (Roadmap Stage 2 — Linux & Distributed Nodes)**
> **Satisfies:** `FR-U1` (Linux + Headless), `FR-U7` (Federation), `FR-S10`, `NFR-U4`, `NFR-S1`, `NFR-S4`, `NFR-S5`, `SEC-U2`, `SEC-U3`, `SEC-S3`, `SEC-S4`.

---

## Task `T8.1`: Linux Desktop Port (`WebKitGTK`, Landlock Sandbox, X11/Wayland Windowing, & `logind`)

- **Depends On:** `T2.5`, `T4.2`, `T6.2`
- **Files to Create / Modify:**
  - `crates/bs-sandbox/src/nono_runner.rs` (enable/verify `#[cfg(target_os = "linux")]` Landlock LSM path + remember `direnv`-style config hash-pinning `T1.5` enforces `.bot-swarm/*.toml` integrity even under additive Landlock rules!)
  - `crates/bs-core/src/triggers/linux_events.rs` (`#[cfg(target_os = "linux")]` — `zbus` D-Bus listener for `org.freedesktop.login1.Session` `Lock`/`Unlock`, `PrepareForSleep`, and `UPower` battery status)
  - `apps/bs-desktop/src/hit_test.rs` (`#[cfg(target_os = "linux")]`):
    - On **X11** (`XQueryPointer` / `XShapeCombineRegion`): support full polygon transparent click-through matching macOS.
    - On **Wayland** (`std::env::var("WAYLAND_DISPLAY")` present): detect compositor restriction on global cursor coordinates and cleanly apply rectangular input region / decorated fallback (`NFR-S5`) without broken unclickable windows.
- **Verification:**
  - Linux CI / VM test suite verifying `NonoSandboxRunner` Landlock denials on `~/.ssh` & `~/.bot-swarm/packages`, `zbus` mock `Unlock` signal triggering `EnvEvent::ScreenUnlocked`, and clean Wayland fallback mode detection.

> **Status (2026-12-03): partial. The Linux desktop is not shipped.** The code paths exist: X11 cursor polling and the Wayland fallback in `apps/bs-desktop/src/hit_test.rs` and `window_manager.rs`, `logind`/`UPower` signals through `gdbus monitor` in `crates/bs-core/src/triggers/linux_events.rs` (not `zbus`), and the `bwrap`/`nono` sandbox. Nobody has run the desktop app on a Linux desktop. There is no Linux desktop package. CI builds and tests `bs-desktop` and `bs-mobile` on Ubuntu 24.04 in the `linux-desktop` job, but that job does not block yet. The supported Linux target is the headless daemon (`T8.2`). Its crates, including `bs-runtime` and `bs-security`, are linted and tested on Linux in the `linux` CI job, with `bwrap`.

---

## Task `T8.2`: UI-Less Headless Daemon Binary & Syslog / `journald` Integration (`apps/bs-headless`)

- **Depends On:** `T3.2`, `T4.1`, `T5.3`
- **Files to Create / Modify:**
  - `apps/bs-headless/{Cargo.toml, src/main.rs, src/cli.rs, src/systemd.rs}`
- **Implementation Details (`FR-U1`, `NFR-U4`, `NFR-S1`):**
  - **Zero GUI Dependencies:** `apps/bs-headless/Cargo.toml` must **not** depend on `tauri`, `wry`, `tao`, or `webkit2gtk` (`cargo tree -p bs-headless` verified clean so minimal Ubuntu/Debian headless servers need zero X11/GTK shared libraries!).
  - **System Log Output (`NFR-U4`):** Configure `tracing_subscriber` routing structured events directly to `tracing_journald::layer()` on Linux (falling back to `syslog` / `oslog` on macOS headless or JSON stderr under container supervisors).
  - **Admin Subcommands (`cli.rs` via `clap`):**
    - `bot-swarm-daemon run` (runs daemon loop; handles `SIGTERM`/`SIGINT` graceful shutdown)
    - `bot-swarm-daemon status` (connects over local `~/.bot-swarm/run/admin.sock` printing node health, vault lock state, peers, and active sessions)
    - `bot-swarm-daemon pair` (prints 1-time pairing URI + ASCII QR code in terminal for Desktop/Mobile pairing)
    - `bot-swarm-daemon install-service` (`systemd.rs`: generates user or system `bot-swarm.service` unit file).
- **Verification:**
  - Assert `cargo tree -p bs-headless | grep -E "tauri|wry|webkit"` returns empty, verify idle RSS `< 25 MB`, and test `run` + `status` + graceful `SIGTERM` shutdown in `TempDir`.

> **Status (2026-12-02).** `pair` prints a real QR code of the `bspair://` URI (`qrcode` crate, Unicode half blocks, light modules inked for light-on-dark terminals, `crates/bs-federation/src/qr.rs`), then the plain URI to paste. A test decodes the rendered text back to the URI with `rqrr`. `run --listen` now also announces the listener on LAN mDNS (off with `--no-mdns`) and runs group chat gossip with paired peer nodes (see `T8.4`, `T8.5`).

---

## Task `T8.3`: Encrypted Headless Disk Vault (`Remote Unseal` + Optional `systemd-creds`) (`crates/bs-vault`)

- **Depends On:** `T2.1`, `T8.2`
- **Files to Create:**
  - `crates/bs-vault/src/encrypted_file_vault.rs`
- **Implementation Details (`SEC-U3`):**
  - Dependencies: `chacha20poly1305` (`XChaCha20Poly1305`), `argon2` (`Argon2id`), `rand`, `zeroize`.
  - Store secrets encrypted at `~/.bot-swarm/vault/vault.enc`. On daemon boot, the vault starts in **`VaultState::Locked`** (the decrypted `Zeroizing<[u8; 32]>` master key exists **only in RAM** once unlocked, never written to disk):
    1. **Default Mode — Remote Unseal (`unseal_with_passphrase_or_key`):** Node comes online over mTLS/Tailscale reporting `vault_state = "locked"` in `WorldNode`; a paired Mac Desktop or Mobile client invokes `vault_unseal` over the authenticated mTLS peer API, unlocking `vault.enc` in RAM and resuming secret-dependent triggers/sessions.
    2. **Opt-In Unattended Mode (`systemd-creds`):** If `CREDENTIALS_DIRECTORY` env var (`LoadCredentialEncrypted=bs_vault_key`) is set by `systemd` (TPM2/host-sealed), read the key once at startup into `Zeroizing` memory and transition directly to `Unlocked`.
- **Verification:**
  - Unit tests: initialize vault -> write 3 secrets -> drop vault instance (simulating reboot) -> reload from disk -> assert `Locked` rejects `resolve_for_sink` with `VaultLocked` -> `unseal` with wrong key fails -> `unseal` with right key unlocks in RAM and resolves secrets -> inspect `TempDir` asserting raw master key & plaintext secrets never appear anywhere on disk.
  - `cargo test -p bs-vault`

---

## Task `T8.4`: Leaderless Peer Pairing (`mTLS` + Ed25519), LAN mDNS, & Tailscale Discovery (`crates/bs-federation`)

- **Depends On:** `T1.2`, `T1.3`
- **Files to Create:**
  - `crates/bs-federation/src/{identity.rs, pairing.rs, discovery.rs, transport.rs, lib.rs}`
- **Implementation Details (`FR-U7`, `NFR-S4`, `SEC-S4`):**
  1. **Node & Client Cryptographic Identity (`identity.rs`):**
     - Generate persistent Ed25519 identity keypair (`ed25519-dalek` + self-signed X.509 certificate via `rcgen` binding `NodeId` / `ClientId` in SAN). Store private key in `SecretStore` (or `0600` key file if pre-unseal node transport identity).
  2. **1-Time Pairing Ceremony (`pairing.rs`):**
     - `pair` generates a short-lived (`5 min`) single-use token `bspair://<ip_or_tailscale_dns>:<port>?fp=<cert_sha256>&secret=<256bit_b64>`.
     - Joining peer/mobile connects over TLS (`rustls`), verifies server cert fingerprint == `fp`, proves possession of `secret` via HMAC over TLS exporter binding (`RFC 9266`), and both sides exchange & pin each other's Ed25519 public keys + `role` (`PeerNode` vs `AdminClient` Desktop/Mobile) in `paired_peers` SQLite table!
  3. **Discovery & Transport (`discovery.rs`, `transport.rs`):**
     - **LAN:** `mdns-sd` advertising `_botswarm._tcp.local.` (exposing only opaque `NodeId` + protocol `wire_version = 1`; zero sensitive metadata prior to mTLS handshake!).
     - **Tailscale:** Query local Tailscale daemon socket (`/var/run/tailscale/tailscaled.sock` / macOS LocalAPI `whois` & `status`) to auto-discover MagicDNS/Tailnet IPs of paired nodes when roaming off-LAN.
     - **Transport:** Bidirectional framed JSON-RPC / WebSocket over mutually authenticated `rustls` (`RequireAnyAuthenticatedClient` pinned strictly against `paired_peers`). Unpaired peers fail at TLS handshake!
- **Verification:**
  - Spin up two in-process nodes (`NodeA`, `NodeB`) on `127.0.0.1` ephemeral ports -> assert connection before pairing fails TLS -> complete `pairing.rs` token exchange -> assert mutual mTLS connection succeeds, `wire_version` negotiates cleanly, and a rogue 3rd cert is rejected at handshake.
  - `cargo test -p bs-federation`

> **Status (2026-12-02).** LAN discovery is real: `MdnsSdLanDiscoveryBackend` (`crates/bs-federation/src/mdns.rs`, feature `mdns`, `mdns-sd` crate) advertises `_botswarm._tcp.local.` with TXT `node_id` + `wire_version` only, and browses for other nodes. The headless daemon turns it on with its listener. Tailscale LocalAPI (`/var/run/tailscale/tailscaled.sock`) is a second source when the socket exists; it matches a tailnet peer to a paired node by the host of `paired_peers.last_endpoint` (IP, MagicDNS name, or host name), because tailnet peers carry no `NodeId`. `select_dial_candidates` (`gossip.rs`) keeps only paired `PeerNode` records: discovery never pairs, admin clients and unpaired announcements are never dialed, and each dial pins the expected peer's certificate. A discovered endpoint that works is stored as `last_endpoint`. Tests: parsing/filtering unit tests; a real multicast advertise-and-browse round trip is `#[ignore]` (needs host multicast; passes on macOS outside the sandbox). Not done: the desktop app has no federation listener, so it neither announces nor gossips; the macOS Tailscale app's LocalAPI (no Unix socket) is not supported.

---

## Task `T8.5`: Leaderless HLC Causal Log Sync for Shared `Project ID`s & Group Chat (`crates/bs-federation`)

- **Depends On:** `T1.2`, `T1.3`, `T3.3`, `T8.4`
- **Files to Create:**
  - `crates/bs-federation/src/causal_sync.rs`
- **Implementation Details (`FR-U7`, `FR-S10`):**
  - **Zero Leader Election:** Each node remains sole authority for its own local `Bots`, `Sessions`, and local filesystem context (`FR-U7`).
  - For any shared **`Project ID`** (`project.toml` matching across paired nodes) and cross-node **Group Chat** channels:
    - Replicate `group_messages` and shared `ProjectMemberBot` presence announcements via anti-entropy cursor gossip (`peer_sync_cursors` table from `T1.3`):
    - On connect (and live stream thereafter): Peer A sends `{ channel_id, since_hlc }` -> Peer B streams missing `group_messages` ordered by `HlcTimestamp` -> Peer A calls `hlc_clock.observe(remote_hlc)`, inserts idempotently (`INSERT OR IGNORE INTO group_messages`), and triggers local `GroupChatRouter` (`T3.3`) if a newly arrived remote message `@mentions` a Bot hosted on Peer A!
    - Expose explicit cross-node Bot RPC (`federation.share_context_snippet`) so Bots on different nodes sharing a `Project ID` can pass distilled findings/diffs explicitly over the API (`FR-U7`).
- **Verification:**
  - Partition simulation test: `NodeA` and `NodeB` share `proj_acme` -> disconnect link -> post 5 messages on `NodeA` and 5 concurrent messages on `NodeB` -> reconnect link -> assert both nodes converge to the **exact same 10-message HLC-ordered transcript** with zero duplicates and `@bot_on_b` wakes up on `NodeB`!
  - `cargo test -p bs-federation`

> **Status (2026-12-02).** Gossip runs: `FederationGossip` (`crates/bs-federation/src/gossip.rs`) pulls every round (default 15 s) from each discovered, paired peer node over framed mTLS, paging 500 messages per request, with exponential backoff per peer (15 s doubling to 15 min). The headless daemon starts it with the federation listener and pulls the `general` channel of every trusted Project, `global:general`, and every channel that already has messages. A synced message that `@mentions` a local Bot goes to `GroupChatRouter::route_synced_message`, which wakes the Bot through the scheduler without storing the message again; a remote Bot message counts as a bot-to-bot turn, so the anti-loop pause also holds across nodes. Test: `apps/bs-headless/tests/federation_gossip.rs` (two daemons on loopback TCP: discovery, pull, remote mention wakes the Bot, the Bot's answer flows back, a stranger on the LAN is not dialed). Not done: pull only (no live push stream), so latency is up to one interval; a channel that exists only on the remote node is not pulled until a local message or Project creates it; a paired node is trusted for every channel it asks for.

---

## Task `T8.6`: Federated World Graph View & Ed25519-Signed Remote Approvals (`crates/bs-federation`, `apps/bs-desktop`)

- **Depends On:** `T5.5`, `T6.4`, `T8.3`, `T8.5`
- **Files to Create / Modify:**
  - `crates/bs-federation/src/remote_world.rs`
  - `crates/bs-federation/src/signed_approvals.rs`
- **Implementation Details (`FR-U7`, `SEC-S3`):**
  1. **Multi-Node World Graph Aggregation (`remote_world.rs`):**
     - Desktop (and Mobile) clients subscribe to `WorldSnapshot` + `WorldDelta` streams from all reachable paired nodes, merging them into one federated `WorldStore` keyed by `NodeId`—so in `skin-rpg-islands` (`T7.3`) or `skin-classic-dashboard` (`T7.1`), **switching Islands / Nodes** seamlessly switches between your local MacBook and your remote Linux GPU/headless server, and allows sending `chat` messages or launching `Workflows` on any paired node!
  2. **Ed25519-Signed Remote Approvals (`signed_approvals.rs` — `SEC-S3`):**
     - When a headless node (e.g., `NodeB`) queues a `ChangeRequest` (`T5.5`), untrusted config hash (`T1.5`), or `SUDO_ASKPASS` prompt (`T2.4`), it broadcasts `ApprovalRequested` with canonical payload hash `sha256(req_canonical_json)` to paired `AdminClient` devices.
     - Approving in `core-approval://` on `NodeA` (or Mobile in Phase 9) signs `(node_id, req_id, payload_sha256, decision, timestamp_ms)` with the admin device's Ed25519 private key.
     - `NodeB`'s Rust Core deterministically verifies the Ed25519 signature against `paired_peers` (`role == AdminClient`, freshness `<= 120s`, exact `payload_sha256` match) before applying! Local agents on `NodeB` cannot forge an admin signature.
- **Verification:**
  - Integration test: headless `NodeB` submits `ChangeRequest` -> `NodeA` signs approval -> `NodeB` verifies signature and applies update; test replayed signature, tampered diff hash, and signature from non-admin `PeerNode` role -> all deterministically rejected by `NodeB`!
  - `cargo test -p bs-federation`
