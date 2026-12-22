# Follow-Up Plan: OS-Sandboxed Bot Browsers & Extendable Secret Providers

> **Pre-Read Required:** [`00-workspace-and-conventions.md`](./00-workspace-and-conventions.md)
> **Milestone:** sandboxed-browser
> **Satisfies:** `FR-U2`, `SEC-U2`, `SEC-U3`, `SEC-S1`, `SEC-S2`, `SEC-U4`, `UX Rule 1`
> **Status (2026-12-22):** Plan approved; Phase B1 implementation in progress.

Bots need lightweight Chrome/Chromium instances that are sandboxed at the OS level at least as
tightly as the Bot's own CLI process, keep persistent profiles, isolate browser files and
secrets from both the user and the Bot, support temporary user handover without interruptions,
and integrate with extendable browser secret providers (Bot Swarm's built-in vault and
1Password).

---

## 1. Recorded Decisions

1. **Core-brokered sibling browser.** Chromium is spawned by Rust Core as a **sibling**
   sandboxed process, never as a child inside the Bot's sandbox. Bots talk to browsers only
   through reserved Core MCP tools (`browser.*`), never raw CDP (`--remote-debugging-port`)
   and never direct profile files.
2. **Always managed `chrome-headless-shell` with CDP pipe (never user's personal Chrome.app).**
   Bot Swarm installs and runs Google's official standalone `chrome-headless-shell` (Chrome for
   Testing) over `--remote-debugging-pipe` (inherited FDs 3/4, zero TCP port). It never
   launches `/Applications/Google Chrome.app`, avoiding shared `com.google.Chrome` macOS TCC /
   Keychain prompts, avoiding AppKit `NSWindow` SIGSEGVs on close when `WindowServer` is
   denied, and allowing `launchservicesd`, `CARenderServer`, `CoreDisplay`, `WindowServer`,
   `pasteboard.1`, and `SecurityServer` to stay completely denied.
3. **Default profile scope: `bot`.** Each Bot gets one persistent profile (`prof_bot_<bot_id>`)
   across Projects by default, because web accounts and sessions normally belong to an
   identity rather than a single repo. `project`, `bot_project`, and `ephemeral` remain
   available overrides in hash-pinned `bot.toml` / `project.toml`.
4. **Default browser network mode: `open_public`.** Public HTTPS/HTTP hosts are allowed by
   default while RFC 1918, link-local / cloud metadata (`169.254.169.254`), and loopback
   addresses stay blocked unless explicitly granted (e.g., `localhost:3000` for a local dev
   server). Users can switch to strict `proxy_allowlist` globally or per Bot/Project in
   Settings.
5. **Strict split between 1Password and Bot Swarm native storage:**
   - **1Password is strictly for user-facing login secrets** — credentials a human would type
     into a website (username, password, optional TOTP, URLs, notes). It exists for user
     convenience (create/edit/rotate a Bot account in 1Password and save it into the
     `"Bot Swarm"` vault).
   - **Cookies, `localStorage`, `IndexedDB`, `Session Storage`, and portable session
     snapshots live exclusively in Bot Swarm's native encrypted secret storage** (macOS
     Keychain `dev.botswarm.vault` / Linux `EncryptedFileVault` + `XChaCha20-Poly1305`
     profile envelope). Session artifacts are never written to 1Password.
6. **1Password cryptographic isolation via vault-scoped Service Account.** 1Password connects
   via a 1-click bootstrap that creates a dedicated `"Bot Swarm"` custom vault and provisions
   a vault-scoped Service Account (`op service-account create ... --vault "Bot Swarm:..."`),
   storing `OP_SERVICE_ACCOUNT_TOKEN` in Bot Swarm's `SecretStore`. 1Password forbids Service
   Accounts from accessing built-in `Personal`/`Private`/`Employee` vaults, so Core can never
   reach the user's personal passwords and background turns never pop Touch ID prompts.
7. **User handover follows UX Rule 1.** A Bot requesting handover (`browser.request_takeover`)
   never pops up a window or steals focus; it waits in the owning chat's `<ApprovalPanel>`.
   Clicking **Take Control** pauses Bot automation (`Owner::User`, blocking shoulder-surfing)
   and opens a Core-owned trusted takeover window (`skin://core-trusted/browser-takeover.html`)
   driven by CDP screencast + input forwarding.

---

## 2. Topology

```mermaid
flowchart TD
    subgraph BotSandbox["OS Sandbox A: Bot CLI Process (bs-sandbox)"]
        Bot["Agent CLI (claude / codex / agy)"]
    end

    subgraph Core["Rust Core (Trusted Host Process)"]
        MCP["Core MCP Server (bs-mcp)\nbrowser.* tools"]
        BM["BrowserManager & CDP Broker (bs-browser)\n• Tab ownership & Takeover lock\n• Origin-verified blind autofill\n• Upload/download file mediator"]
        BP["Browser Egress Proxy\n• DNS-rebinding & SSRF guard\n• open_public / proxy_allowlist"]
        SP["BrowserSecretProviderRegistry (bs-vault)\n• BuiltinVaultProvider (Logins + Sessions + WebTokens)\n• OnePasswordProvider (User-facing Logins ONLY)"]
        PE["ProfileEnvelope Sealer\n(XChaCha20-Poly1305 at rest)"]
    end

    subgraph BrowserSandbox["OS Sandbox B: Chromium Sibling Process (tighter than Bot)"]
        Chrome["Headless Chromium / chrome-headless-shell\n• --remote-debugging-pipe (FD 3/4, no TCP)\n• --use-mock-keychain / --password-store=basic\n• --proxy-server=http://127.0.0.1:<port>\n• RW: active profile + tmp + exchange ONLY"]
    end

    subgraph TrustedUI["Core-Owned Trusted Windows (skin://core-trusted/)"]
        Takeover["core-browser-takeover\n• CDP Screencast + Input forward\n• Unspoofable URL bar + Fill/Save"]
        Settings["core-settings\n• Browser & Secret Providers\n• 1-Click 1Password setup & Secret Manager"]
    end

    Bot <-->|"Core MCP UDS"| MCP
    MCP <--> BM
    BM <-->|"Inherited FD 3/4 pipe"| Chrome
    Chrome -->|"Loopback proxy port ONLY"| BP
    BM <--> SP
    BM <--> PE
    BM <-->|"Screencast & input IPC"| Takeover
    Settings <--> SP
    Settings <--> BM
```

---

## 3. Security Invariants

1. **Strictly tighter than the Bot's sandbox.** Chromium receives RW access **only** to its
   active profile dir, private temp dir, and per-tab exchange dir. It has zero access to any
   Bot repo/worktree/memory, `~/.ssh`, `~/Documents`, user Chrome/Safari/Firefox profiles,
   `~/.bot-swarm/{state.db,vault,packages,bots}`, macOS Keychain, clipboard, WindowServer,
   LaunchServices, or the `bs-mcp` socket.
2. **Fail-closed OS enforcement.** If the host sandbox backend cannot enforce the browser
   spec, the browser refuses to launch.
3. **Zero TCP CDP port.** Core communicates with Chromium over `--remote-debugging-pipe`
   (FDs 3 & 4 inherited across `fork`/`exec`). No local port or socket is open to other
   processes or DNS-rebinding web pages.
4. **Proxy-only egress with SSRF protection.** On macOS, Seatbelt closes all non-loopback IP
   traffic, closes `mDNSResponder`, and opens only the Browser Egress Proxy's loopback TCP
   port. On Linux, `bwrap --unshare-net` isolates the network namespace behind a proxy relay.
   Core resolves DNS itself and rejects RFC 1918, link-local, metadata (`169.254.169.254`),
   and ungranted loopback IPs.
5. **No OS Keychain access by Chromium; encrypted profile at rest.** Chromium runs with
   `--use-mock-keychain` (macOS) / `--password-store=basic` (Linux) and managed policy
   `PasswordManagerEnabled: false`. Core seals sensitive profile state (`Cookies`, `Local
   Storage`, `Session Storage`, `IndexedDB`) into `state.enc` with `XChaCha20-Poly1305` using
   a per-profile 256-bit key in `bs-vault::SecretStore`.
6. **Zero plaintext secrets to Bots.** `browser.list_credentials` returns metadata only.
   `browser.fill_credential` verifies the actual committed CDP frame origin against
   `allowed_origins`, verifies password targets are `<input type="password">`, checks
   `PolicyGate`, injects directly via CDP, zeroizes memory, and registers the secret in
   `SecretScrubber`. No raw `Runtime.evaluate` / `document.cookie` readback is exposed on
   authenticated origins.
7. **1Password boundary.** `OnePasswordProvider` stores/reads **only** `BrowserSecretKind::Login`
   items in its dedicated vault (`"Bot Swarm"`). Attempts to persist `SessionBundle` or
   cookies to 1Password are rejected at the provider boundary. Runtime `op` invocations run
   with `env_clear()` + `OP_SERVICE_ACCOUNT_TOKEN` only (never Desktop App IPC).
8. **No shoulder-surfing during user handover.** While `Owner::User` holds the takeover lock,
   Bot `browser.*` calls are paused/refused and no screencast frames, DOM snapshots, or user
   keystrokes are recorded in Bot transcripts or memory.
9. **Core-mediated uploads & downloads.** `Page.setInterceptFileChooserDialog` and
   `Browser.setDownloadBehavior` keep Chromium out of Bot workspaces and user folders. Core
   validates Bot upload paths against the Bot's `SessionPlan` read grants and deny lists, and
   validates download save destinations against the Bot's write grants and `write_denied_paths`.

---

## 4. Disk Layout

```text
~/.bot-swarm/browsers/               # Mode 0700; inside ~/.bot-swarm (denied to every Bot)
├── runtimes/
│   └── chromium-<version>/          # Optional managed Chrome for Testing / headless-shell (RO)
├── profiles/
│   └── <profile_id>/                # prof_bot_<bot_id> | prof_proj_<proj_id> | prof_bp_<bot>_<proj>
│       ├── meta.json                # Non-sensitive metadata
│       ├── state.enc                # XChaCha20-Poly1305 sealed Cookies / LocalStorage / IndexedDB
│       └── cache/                   # Disposable HTTP/code cache
└── active/
    └── <profile_id>/                # Exists ONLY while Chromium runs; wiped on stop
        ├── user-data/               # Unsealed Chromium user-data-dir
        ├── tmp/                     # Synthetic HOME & TMPDIR
        ├── policies.json            # Managed Chromium policy (RO to browser)
        └── exchange/
            ├── uploads/<tab_id>/    # RO to browser
            └── downloads/<tab_id>/  # RW to browser
```

---

## 5. Config & Database Schema

### Hash-Pinned Config (`bot.toml` / `project.toml`)
```toml
[browser]
enabled = true
profile_scope = "bot"                # "bot" (default) | "project" | "bot_project" | "ephemeral"
network_policy = "open_public"       # "open_public" (default) | "proxy_allowlist"
secret_scopes = ["bot", "project"]   # scopes eligible for blind autofill
```

### SQLite Migration `018_browser_and_secret_providers.sql`
- `browser_profiles (profile_id, scope, bot_id, project_id, created_at_ms, last_used_at_ms)`
- `browser_secret_providers (provider_id, kind, display_name, config_json, enabled, read_only, created_at_ms, updated_at_ms)`
- `browser_secret_policies (secret_id, provider_id, external_item_id, kind, label, allowed_origins_json, username_hint, has_totp, scope, bot_id, project_id, bot_access, require_per_use_approval, expires_at_ms, last_used_at_ms, last_used_by_bot, created_at_ms, updated_at_ms)`
- `browser_secret_cache (provider_id, external_item_id, meta_json, fetched_at_ms)`
- `browser_takeover_requests (request_id, profile_id, tab_id, session_id, bot_id, project_id, reason, url, status, user_note, created_at_ms, resolved_at_ms)`

---

## 6. Tasks & Phased Rollout

| Task | Short name | Crate(s) | Status |
| :--- | :--- | :--- | :--- |
| `B1.1` | Proto config (`BrowserConfig`, `BrowserProfileScope`, `BrowserNetworkPolicy`, `PolicyAction`) & SQLite migration `018` | `bs-proto`, `bs-storage` | Built |
| `B1.2` | macOS Seatbelt + Linux `bwrap` browser sandbox spec & real Chrome spike | `bs-sandbox`, `bs-browser` | Built (verified on macOS Chrome 159) |
| `B1.3` | `--remote-debugging-pipe` CDP client & `BrowserEgressProxy` (SSRF/DNS guard) | `bs-browser` | Built |
| `B1.4` | `BrowserManager` (1-process-per-profile, tab multiplexer, snapshot/act/screenshot, upload/download bridge) | `bs-browser` | Built |
| `B2.1` | Persistent profile lifecycle & `XChaCha20-Poly1305` `ProfileEnvelope` sealing | `bs-browser`, `bs-storage` | Built |
| `B3.1` | Temporary User Handover lock & CDP screencast/input router (core built); `ApprovalInbox` card & `core-browser-takeover` window (UI next) | `bs-browser`, `bs-runtime`, `apps/bs-desktop`, `packages/skin-sdk` | Partial (core + MCP built; desktop UI next) |
| `B4.1` | Extendable `BrowserSecretProvider` trait, `BuiltinVaultProvider` (Logins + Sessions + WebTokens), `OnePasswordProvider` (user-facing Logins only + 1-click Service Account bootstrap + TOTP) | `bs-vault` | Built |
| `B4.2` | Core MCP `browser.*` tools, blind origin-verified autofill, blind login registration, native session capture (core built); Settings UI (`core-browser`) & headless CLI (next) | `bs-mcp`, `bs-runtime`, `apps/bs-desktop`, `apps/bs-headless` | Partial (MCP + runtime built; Settings UI & headless CLI next) |

---

## 7. Known Limits

1. **macOS nested Seatbelt (`--no-sandbox`).** macOS forbids nested `sandbox_init()`. Chromium runs with `--no-sandbox` inside Bot Swarm's tighter outer Seatbelt profile. A renderer RCE could reach cookies of other tabs inside the *same* profile, though it remains trapped from user files, Keychain, WindowServer, clipboard, Bot repos, MCP, and direct network. Future hardening: `Virtualization.framework` microVM launcher behind `BrowserLauncher`.
2. **Hardware WebAuthn / Touch ID Passkey / Apple Pay.** Headless sandboxed Chromium cannot reach macOS Secure Enclave or USB FIDO2 keys; passwords, TOTP, OAuth, and email/SMS MFA work in Takeover mode.
3. **Aggressive anti-bot sites.** `--headless=new` matches Chromium's full engine, reducing false positives; interactive CAPTCHAs are handled via `browser.request_takeover`.
