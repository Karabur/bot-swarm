# Bot Swarm — Complete v1 Implementation Plan

This directory contains the complete, dependency-ordered implementation plan for **Bot Swarm v1**, engineered specifically so smaller or faster coding models can implement each task deterministically without guessing schemas, crate boundaries, or security invariants.

> **How to Execute With a Smaller Model**
> For every task, pass the model **only two files**:
> 1. **[`00-workspace-and-conventions.md`](./00-workspace-and-conventions.md)** (workspace structure, canonical IDs, security invariants, coding rules)
> 2. **The single target phase file** (`01-*.md` through `09-*.md`) with the prompt: *"Implement task `T<X>.<Y>` strictly according to `00-workspace-and-conventions.md` and run all verification commands until green."*

---

## 1. Phase Overview & Rollout Milestones

Per the user-specified rollout roadmap:
- **Phases 1–7 deliver the complete macOS Desktop + Core Foundation (`v1.0-mac`)** — full Bot Swarm runtime, typed concurrent sessions (`chat` / `task` / `automation`), `nono` sandboxing, Keychain + secret placeholders, Event Trigger Bus, Multi-Source Project Context (Local, SSH, GDrive, Linear), QuickJS plugins, built-in Deterministic Workflows, 3-layer overlays, deterministic `ChangeRequest` approvals, Zero-Git upstream PRs, Tauri v2 `skin://` + Polygon Hit-Testing + Native Tray, dogfooded Skin SDK, Default Dashboard Skin, Floating HUD Skin, and Pixel-Art RPG Islands Showcase Skin.
- **Phase 8 delivers Linux Desktop, Headless Syslog Service, & Leaderless LAN/Tailscale Federation (`v1.1-federated`)** — completing Roadmap Stage 2.
- **Phase 9 delivers the Straightforward Mobile Remote Client (`v1.2-mobile`)** — completing Roadmap Stage 3 and 100% of non-postponed v1 scope.

```mermaid
flowchart TD
    P0["00: Workspace & Conventions"] --> P1["Phase 1: Core Domain, SQLite, Config Pinning & PolicyGate (T1.1-T1.6)"]
    P1 --> P2["Phase 2: Vault, Secret Placeholders, Scrubber, nono Sandbox & Worktrees (T2.1-T2.6)"]
    P2 --> P3["Phase 3: World Graph, Typed Sessions, Group Chat, MCP & Harnesses (T3.1-T3.7)"]
    P3 --> P4["Phase 4: Trigger Bus & Multi-Source Project Context Connectors (T4.1-T4.6)"]
    P3 --> P5["Phase 5: QuickJS Plugins, Workflows, Overlays, Approvals & PRs (T5.1-T5.6)"]
    P4 --> P6["Phase 6: macOS Tauri Host, skin://, Tray, Core Modals & Skin SDK (T6.1-T6.7)"]
    P5 --> P6
    P6 --> P7["Phase 7: Default Dashboard, HUD & RPG Skins + macOS v1 Release (T7.1-T7.5)"]
    P7 --> P8["Phase 8: Linux, Headless Syslog Daemon, Vault Unseal & Federation (T8.1-T8.6)"]
    P8 --> P9["Phase 9: Straightforward Mobile Remote Client (T9.1-T9.4)"]
```

| Phase File | Milestone | Tasks | Summary |
| :--- | :--- | :---: | :--- |
| [`00-workspace-and-conventions.md`](./00-workspace-and-conventions.md) | Pre-Read | — | Exact Cargo/JS workspace tree, canonical IDs, invariants, error/async/test rules. |
| [`01-core-domain-and-storage.md`](./01-core-domain-and-storage.md) | `v1.0-mac` | `T1.1`–`T1.6` | Workspace scaffold, `bs-proto` schemas, SQLite WAL migrations, `.bot-swarm/` loaders, `direnv`-style config hash-pinning, `PolicyGate`. |
| [`02-vault-secrets-and-sandbox.md`](./02-vault-secrets-and-sandbox.md) | `v1.0-mac` | `T2.1`–`T2.6` | `SecretStore` + macOS Keychain, `{{BS_SECRET}}` leases, Aho-Corasick scrubber, localhost HTTP credential proxy + `SUDO_ASKPASS`, `nono` Seatbelt spike & wrapper (`RES-2`), `git worktree` manager. |
| [`03-sessions-harnesses-and-mcp.md`](./03-sessions-harnesses-and-mcp.md) | `v1.0-mac` | `T3.1`–`T3.7` | Live `WorldGraph`, `chat`/`task`/`automation` scheduler + `chat` priority lane, `session.spawn_task`, Group Chat router, Core MCP server, Native API agent loop, CLI adapters (`claude`, `codex`, `gemini`). |
| [`04-triggers-and-project-context.md`](./04-triggers-and-project-context.md) | `v1.0-mac` | `T4.1`–`T4.6` | SQLite cron/timer engine + sleep/wake catch-up, macOS `NSWorkspace`/FS hooks, HMAC webhooks + Slack Socket Mode + polling, `local_dir` / `ssh_dir` / `google_drive` / `linear` connectors. |
| [`05-plugins-workflows-and-self-update.md`](./05-plugins-workflows-and-self-update.md) | `v1.0-mac` | `T5.1`–`T5.6` | `rquickjs` sandbox + TS strip + WinterCG shim, Catalogs/Tools registry, durable Workflows engine + bundled package, 3-layer overlays + `.zip`/Git import, deterministic `ApprovalGate` + `<1s` hot-reload + rollback, `diffy` 3-way merge + Zero-Git HTTPS PRs. |
| [`06-macos-host-and-skin-sdk.md`](./06-macos-host-and-skin-sdk.md) | `v1.0-mac` | `T6.1`–`T6.7` | Tauri v2 macOS daemon, `skin://` protocol, polygon click-through hit-testing + DPI clamping + FPS throttling, native OS Tray safe-mode menu, `core-approval://` trusted window + TouchID, `Cmd+K` palette, complete `@bot-swarm/skin-sdk` Web Components. |
| [`07-skins-and-macos-v1-release.md`](./07-skins-and-macos-v1-release.md) | **`v1.0-mac`** | `T7.1`–`T7.5` | Default `skin-classic-dashboard` (100% SDK), `skin-iron-hud` (transparent polygon click-through), `skin-rpg-islands` (spatial heroes/monsters/islands + SDK drawers), E2E security/leak test suite, signed macOS `.app` & updater build. |
| [`08-linux-headless-and-federation.md`](./08-linux-headless-and-federation.md) | **`v1.1-fed`** | `T8.1`–`T8.6` | Linux `WebKitGTK` + X11/Wayland + `logind` + `nono` Landlock, `bs-headless` syslog/`journald` daemon, remote-unseal encrypted vault + `systemd-creds`, mTLS/Tailscale pairing, HLC causal log gossip, remote World Graph & Ed25519 signed approvals. |
| [`09-mobile-remote-client.md`](./09-mobile-remote-client.md) | **`v1.2-mob`** | `T9.1`–`T9.4` | Straightforward fixed-UI `bs-mobile` client, QR pairing + Keychain/Keystore Ed25519 signing, remote vault unseal + `ChangeRequest` approval UI, Projects/Group Chat/`task` monitor + schema-driven Workflow launcher sheet (`RES-3`). |
| [`10-sandboxed-secret-access.md`](./10-sandboxed-secret-access.md) | Planned | `RES-4` | Research spike: let sandboxed full-access Bots use SSH keys, API tokens and CLI credentials without reading them. Records the current permission model (sandbox is the guard; deny list in Settings). |

**Total Atomic Tasks:** **53 tasks** (`T1.1`–`T9.4`).

---

## 2. Complete Requirements Traceability Matrix

Every non-postponed requirement from [`../requirements.md`](../requirements.md) is covered below:

| Req ID | Summary | Implementing Tasks |
| :--- | :--- | :--- |
| **FR-U1** | Desktop GUI, Headless Syslog Daemon, & Fixed Mobile Remote UI | `T6.1`–`T6.4`, `T8.1`, `T8.2`, `T9.1`–`T9.4` |
| **FR-U2** | Persistent Editable Bot Workspaces (`SOUL.md`/`AGENTS.md`/`memory`), Typed Concurrent Sessions, Recursive Subagents, No Bot-Spawning | `T1.2`, `T1.4`, `T3.2`, `T3.5`–`T3.7`, `T6.6` |
| **FR-U3** | Spawning Parallel `task` Sessions from `chat` with Distilled Context | `T3.2`, `T3.4`, `T6.6` |
| **FR-U4** | Event-Driven `automation` Triggers (Timer, Environment, Integration) | `T4.1`, `T4.2`, `T4.3` |
| **FR-U5** | Project-Bound State Hygiene & Many-to-Many Bot Group Chat | `T3.3`, `T3.4`, `T4.4` |
| **FR-U6** | Composable Multi-Source Project Context (Local, SSH, GDrive, Linear) | `T1.2`, `T4.4`, `T4.5`, `T4.6` |
| **FR-U7** | Leaderless LAN/Tailscale Federation & Shared `Project ID`s | `T8.4`, `T8.5`, `T8.6` |
| **FR-U8** | Built-in Deterministic Workflows & Extendable Logic Plugins | `T5.1`, `T5.2`, `T5.3` |
| **FR-U9** | Hybrid Storage (`.bot-swarm/` in Repo + `~/.bot-swarm/` Anchors & DB) | `T1.3`, `T1.4` |
| **FR-U10** | AI Self-Updating with Deterministic Core User Approval | `T5.5`, `T6.4` |
| **FR-U11** | Winamp-Level Desktop Skins + Dogfooded Shared Skin SDK | `T6.5`–`T6.7`, `T7.1`–`T7.3` |
| **FR-U12** | Update-Safe Local Overrides & Upstream PR Submission | `T5.4`, `T5.6` |
| **FR-U13** | Declarative Skin-Agnostic Plugin Settings (`[settings]`) | `T5.1`, `T6.7` |
| **FR-U14** | Native OS Tray Safe-Mode Menu & Desktop Lifecycle Handling | `T4.1`, `T6.2`, `T6.3` |
| **FR-S1**–**S3** | Semantic World Graph, `chat`->`task` Callbacks, Unblocked `chat` Priority & Safe Memory | `T1.4`, `T3.1`, `T3.2` |
| **FR-S4**–**S5** | Zero-Hub Trigger Transports & Vault-Authenticated Context Connectors | `T4.1`–`T4.6` |
| **FR-S6**–**S8** | Catalogs/Launchers + `Cmd+K` Fallback, Dual API/CLI Harnesses + Core MCP, Durable Workflow Journal | `T3.4`–`T3.7`, `T5.2`, `T5.3`, `T6.4`, `T6.7` |
| **FR-S9**–**S10** | Group Chat Anti-Loop Guards & HLC Causal Log Sync | `T1.3`, `T3.3`, `T8.5` |
| **FR-S11**–**S13** | `.zip`/Git Import + State Rollback, `diffy` 3-Way Merge + Graduation, `git worktree` Branch Lifecycle | `T2.6`, `T5.4`–`T5.6`, `T6.6` |
| **NFR-U1**–**U4**, **S1**–**S5** | Native Rust, Lightweight, Zero User Toolchain, Syslog, OS WebView, `<1s` Reload, FPS Throttling, Versioned APIs, Wayland Fallback | `T1.1`, `T5.5`, `T6.1`, `T6.2`, `T7.5`, `T8.1`, `T8.2` |
| **SEC-U1**–**U4**, **S1**–**S5** | Out-of-AI Approval Gate, `nono`/User Sandbox, Keychain + Sink-Scoped Placeholders + Scrubber, `PolicyGate`, Config Hash-Pinning, mTLS Pairing, PR Sanitizer | `T1.5`, `T1.6`, `T2.1`–`T2.5`, `T5.5`, `T5.6`, `T6.4`, `T7.4`, `T8.3`, `T8.4`, `T8.6` |
| **RES-1**–**RES-3** | PolicyGate Seam, `nono` Spike, Mobile Custom-Logic Action Sheet | `T1.6`, `T2.5`, `T9.4` |
