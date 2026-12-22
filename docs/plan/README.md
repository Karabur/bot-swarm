# Bot Swarm — Complete v1 Implementation Plan

This directory contains the complete, dependency-ordered implementation plan for **Bot Swarm v1**, engineered specifically so smaller or faster coding models can implement each task deterministically without guessing schemas, crate boundaries, or security invariants.

> **How to Execute With a Smaller Model**
> For every task, pass the model **only two files**:
> 1. **[`00-workspace-and-conventions.md`](./00-workspace-and-conventions.md)** (workspace structure, canonical IDs, security invariants, coding rules)
> 2. **The single target phase file** (`01-*.md` through `10-*.md`) with the prompt: *"Implement task `T<X>.<Y>` strictly according to `00-workspace-and-conventions.md` and run all verification commands until green."*

---

## 1. Phase Overview & Rollout Milestones

> **Status (2026-12-03).** No version is released yet; all manifests say `0.1.0`. Phases 1–7 are built on macOS, with the gaps in [§2](#2-task-status). Phase 8 is built for the **headless daemon** only: the Linux desktop is not shipped, and the desktop app does not join the federation. Phase 9 is a TypeScript client in a Tauri shell: native mobile work is postponed. Phase 10 is built on macOS. The bullets below are the plan, not a list of shipped features.

Per the user-specified rollout roadmap:
- **Phases 1–7 deliver the complete macOS Desktop + Core Foundation (`v1.0-mac`)** — full Bot Swarm runtime, typed concurrent sessions (`chat` / `task` / `automation`), `nono` sandboxing, Keychain + secret placeholders, Event Trigger Bus, Multi-Source Project Context (Local, SSH, GDrive, Linear), QuickJS plugins, built-in Deterministic Workflows, 3-layer overlays, deterministic `ChangeRequest` approvals, Zero-Git upstream PRs, Tauri v2 `skin://` + Polygon Hit-Testing + Native Tray, dogfooded Skin SDK, Default Dashboard Skin, Floating HUD Skin, and Pixel-Art RPG Islands Showcase Skin.
- **Phase 8 delivers Linux Desktop, Headless Syslog Service, & Leaderless LAN/Tailscale Federation (`v1.1-federated`)** — completing Roadmap Stage 2.
- **Phase 9 delivers the Straightforward Mobile Remote Client (`v1.2-mobile`)** — completing Roadmap Stage 3. Native mobile work is postponed (decision 2026-12-02, see `09`), so this phase does not complete the v1 scope yet.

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
    P2 --> P10["Phase 10: Sandboxed Secret Access (RES-4, T10.0-T10.9)"]
    P10 --> P11["Follow-up 11: Self-Hosting Swarm Builder (S1.1-S1.5)"]
    P11 --> P12["Follow-up 12: Self-Update (SU.1-SU.7)"]
    P10 --> P13["Follow-up 13: OS-Sandboxed Browsers & Secret Providers (B1.1-B4.2)"]
```

| Phase File | Milestone | Tasks | Status | Summary |
| :--- | :--- | :---: | :--- | :--- |
| [`00-workspace-and-conventions.md`](./00-workspace-and-conventions.md) | Pre-Read | — | — | Exact Cargo/JS workspace tree, canonical IDs, invariants, error/async/test rules. |
| [`01-core-domain-and-storage.md`](./01-core-domain-and-storage.md) | `v1.0-mac` | `T1.1`–`T1.6` | Built | Workspace scaffold, `bs-proto` schemas, SQLite WAL migrations, `.bot-swarm/` loaders, `direnv`-style config hash-pinning, `PolicyGate`. |
| [`02-vault-secrets-and-sandbox.md`](./02-vault-secrets-and-sandbox.md) | `v1.0-mac` | `T2.1`–`T2.6` | Built, differs | `SecretStore` + macOS Keychain, `{{BS_SECRET}}` leases, Aho-Corasick scrubber, localhost HTTP credential proxy + `SUDO_ASKPASS`, `nono` Seatbelt spike & wrapper (`RES-2`), `git worktree` manager. |
| [`03-sessions-harnesses-and-mcp.md`](./03-sessions-harnesses-and-mcp.md) | `v1.0-mac` | `T3.1`–`T3.7` | Built | Live `WorldGraph`, `chat`/`task`/`automation` scheduler + `chat` priority lane, `session.spawn_task`, Group Chat router, Core MCP server, Native API agent loop, CLI adapters (`claude`, `codex`, `gemini`). |
| [`04-triggers-and-project-context.md`](./04-triggers-and-project-context.md) | `v1.0-mac` | `T4.1`–`T4.6` | Built | SQLite cron/timer engine + sleep/wake catch-up, macOS `NSWorkspace`/FS hooks, HMAC webhooks + Slack Socket Mode + polling, `local_dir` / `ssh_dir` / `google_drive` / `linear` connectors. |
| [`05-plugins-workflows-and-self-update.md`](./05-plugins-workflows-and-self-update.md) | `v1.0-mac` | `T5.1`–`T5.6` | Built, differs | `rquickjs` sandbox + TS strip + WinterCG shim, Catalogs/Tools registry, durable Workflows engine + bundled package, 3-layer overlays + `.zip`/Git import, deterministic `ApprovalGate` + `<1s` hot-reload + rollback, `diffy` 3-way merge + Zero-Git HTTPS PRs. |
| [`06-macos-host-and-skin-sdk.md`](./06-macos-host-and-skin-sdk.md) | `v1.0-mac` | `T6.1`–`T6.10` | Built | Tauri v2 macOS daemon, `skin://` protocol, polygon click-through hit-testing + DPI clamping + FPS throttling, native OS Tray safe-mode menu, `core-approval://` trusted window + TouchID, `Cmd+K` palette, complete `@bot-swarm/skin-sdk` component library (React since December 2026). |
| [`07-skins-and-macos-v1-release.md`](./07-skins-and-macos-v1-release.md) | **`v1.0-mac`** | `T7.1`–`T7.5` | Partial (no signed release) | Default `skin-classic-dashboard` (100% SDK), `skin-iron-hud` (transparent polygon click-through), `skin-rpg-islands` (spatial heroes/monsters/islands + SDK drawers), E2E security/leak test suite, signed macOS `.app` & updater build. |
| [`08-linux-headless-and-federation.md`](./08-linux-headless-and-federation.md) | **`v1.1-fed`** | `T8.1`–`T8.6` | Partial (headless only) | Linux `WebKitGTK` + X11/Wayland + `logind` + `nono` Landlock, `bs-headless` syslog/`journald` daemon, remote-unseal encrypted vault + `systemd-creds`, mTLS/Tailscale pairing, HLC causal log gossip, remote World Graph & Ed25519 signed approvals. |
| [`09-mobile-remote-client.md`](./09-mobile-remote-client.md) | **`v1.2-mob`** | `T9.1`–`T9.4` | Partial (native postponed) | Straightforward fixed-UI `bs-mobile` client, QR pairing + Keychain/Keystore Ed25519 signing, remote vault unseal + `ChangeRequest` approval UI, Projects/Group Chat/`task` monitor + schema-driven Workflow launcher sheet (`RES-3`). |
| [`10-sandboxed-secret-access.md`](./10-sandboxed-secret-access.md) | — | `RES-4`, `T10.0`–`T10.9` | Built (macOS) | Research spike: let sandboxed full-access Bots use SSH keys, API tokens and CLI credentials without reading them. Records the current permission model (sandbox is the guard; deny list in Settings). |
| [`11-self-hosting-swarm-builder.md`](./11-self-hosting-swarm-builder.md) | self-host preview | `S1.1`–`S1.5` | Built, manual checklist open | A Builder Bot works on the Bot Swarm repository: read-only toolchain extension (`bundled.sandbox.toolchain`), `examples/self-host` template, `bot-swarm-daemon selfhost install`, runbook in [`docs/self-hosting.md`](../self-hosting.md). The workflows and the manual install are replaced by plan `12`. |
| [`12-self-update.md`](./12-self-update.md) | self-host preview | `SU.1`–`SU.7` | Built (macOS), manual checklist open | The swarm ships its own changes: `bundled.sandbox.self-dev` extension, `self_update.request` / `self_update.status` Bot tools, a sandboxed build of the Bot's commit, one approval of the diff against the running build, install, restart and rollback. `bot-swarm-daemon selfdev check`. |
| [`13-sandboxed-browser-and-secret-providers.md`](./13-sandboxed-browser-and-secret-providers.md) | sandboxed-browser | `B1.1`–`B4.2` | In progress | OS-sandboxed headless Chromium sibling instances (`--remote-debugging-pipe`), persistent profiles (`bot` default, `project`, `bot_project`, `ephemeral`) sealed with `XChaCha20-Poly1305`, SSRF-guarded egress proxy (`open_public` default), Core-mediated file bridge, temporary user takeover, and extendable secret providers (Bot Swarm native vault + 1Password user-facing logins via vault-scoped Service Account). |

**Total:** **10 phase files** (`01`–`10`, plus the `00` pre-read) with **66 items**: 55 tasks in phases 1–9 (`T1.1`–`T9.4`), and in phase 10 the research spike `RES-4` plus 10 tasks (`T10.0`–`T10.9`). The follow-up file `11` adds 5 tasks (`S1.1`–`S1.5`). The follow-up file `12` adds 7 tasks (`SU.1`–`SU.7`).

---

## 2. Task Status

Status of each task on 2026-12-03. A phase file holds the details in its **Status** notes. Update this table when a task changes.

- **Built**: the code runs in the apps named in the task and has tests.
- **Built, differs**: built, but different from the task text. The status note in the phase file says how.
- **Partial**: some parts are missing. The note says which.
- **Postponed**: decided not to build now.

| Task | Short name | Status | Note |
| :--- | :--- | :--- | :--- |
| `T1.1` | Cargo and npm workspaces | Built | |
| `T1.2` | `bs-proto` domain, config and World types | Built | |
| `T1.3` | SQLite storage and migrations | Built | Migration checksums, integrity check, snapshots and backup/restore added after review-3. |
| `T1.4` | Disk workspace loader and memory writer | Built | |
| `T1.5` | Config hash-pinning and watcher | Built | Wired by `ConfigTrustMonitor`. |
| `T1.6` | `PolicyGate` and audit | Built, differs | Pass-through `AllowAllV1PolicyGate`, as planned for v1. Real rules wait for `RES-1`. |
| `T2.1` | `SecretStore`, Keychain, leases | Built, differs | Secret metadata in `state.db`. |
| `T2.2` | Streaming secret scrubber | Built | |
| `T2.3` | Credential-injecting HTTP proxy | Built, differs | Replaced by the Phase 10 session gateway. |
| `T2.4` | `SUDO_ASKPASS` helper | Partial | Library only. `sudo` cannot run inside the kernel sandbox. |
| `T2.5` | Kernel sandbox and `SandboxRunner` | Built, differs | Seatbelt (macOS), `bwrap` or `nono` (Linux). No separate-user fallback: a host without a sandbox fails closed. |
| `T2.6` | Git worktree manager | Built | |
| `T3.1` | Live World Graph | Built | |
| `T3.2` | Typed session scheduler | Built | |
| `T3.3` | Group chat router and anti-loop guard | Built | |
| `T3.4` | Core MCP server and stdio bridge | Built | Few direct tests of the stdio and Unix socket boundary (review-3 §6). |
| `T3.5` | `AgentRunner` and subagents | Built | |
| `T3.6` | Native API agent loop | Built | Anthropic, OpenAI-compatible and Gemini runners. No tests of the runners (review-3 §6). |
| `T3.7` | CLI harness adapters | Built, differs | Adapters for `claude`, `codex` and `agy`. No real CLI runs in CI. |
| `T4.1` | Cron and timer engine | Built | |
| `T4.2` | OS environment hooks | Built, differs | On macOS, screen lock events reach the desktop app only. Linux uses `gdbus monitor`. |
| `T4.3` | Webhooks, Slack Socket Mode, polling | Built | |
| `T4.4` | Project context manager and local mounts | Built | |
| `T4.5` | SSH context connector | Built | |
| `T4.6` | Google Drive and Linear connectors | Built | |
| `T5.1` | Manifest validator and QuickJS runtime | Built | |
| `T5.2` | Catalogs, launchers and agent tools | Built | |
| `T5.3` | Deterministic workflows engine | Built, differs | See the status note. |
| `T5.4` | Package overlays, import, snapshots | Built | |
| `T5.5` | Approval gate and hot reload | Built | |
| `T5.6` | 3-way merge, graduation, upstream PRs | Built, differs | An upstream PR needs the user's approval. |
| `T6.1` | Tauri macOS app, `skin://`, typed IPC | Built | |
| `T6.2` | Polygon hit-testing, clamping, FPS throttling | Built | macOS. The Linux path is in `T8.1`. |
| `T6.3` | Tray safe-mode menu | Built | |
| `T6.4` | Trusted windows, TouchID, command palette | Built, differs | Approvals show in a Core-owned panel in the chat, not in a window. No Touch ID for a self-update. |
| `T6.5` | Skin SDK runtime and `WorldStore` | Built | |
| `T6.6` | Skin SDK chat, task and workspace components | Built | |
| `T6.7` | Skin SDK launcher, settings, overlay manager | Built | |
| `T6.8` | Images attached to direct chat messages | Built, differs | Paste only (no drag and drop). Direct chat only: not group chat, Steer, Tasks, mobile or federation. |
| `T6.9` | Slash commands in the chat composer, `/new` | Built | Direct chat only; `/new` is the only command. Since `T6.10`, `/new` keeps the old chat. |
| `T6.10` | Several chats per Bot, listed under the Bot | Built | No delete or rename. Only `skin-classic-dashboard` lists the chats. |
| `T6.12` | Finish and resume a chat; "Completed" group under the Bot | Built | Not tried in the running app yet. A busy chat cannot be finished, and the direct chat pane has no Stop button. A task callback into a finished chat runs there; the chat stays finished. |
| `T7.1` | `skin-classic-dashboard` | Built | |
| `T7.2` | `skin-iron-hud` | Built | |
| `T7.3` | `skin-rpg-islands` | Built | |
| `T7.4` | End-to-end acceptance suite | Built | Case 4 checks the Seatbelt profile only; kernel enforcement is tested in `bs-sandbox`. |
| `T7.5` | `.app` packaging, signing, updater | Partial | `.app` with an ad-hoc signature. The release workflow signs and notarizes only when Apple secrets exist (none yet). No `tauri-plugin-updater`. See [`RELEASING.md`](../../RELEASING.md). |
| `T8.1` | Linux desktop port | Partial | Code exists, never run on a Linux desktop, no package. CI builds it in a job that does not block. |
| `T8.2` | Headless daemon and journald | Built | Hardened systemd unit in [`packaging/linux/`](../../packaging/linux/). |
| `T8.3` | Encrypted headless vault, remote unseal | Built | Optional `systemd-creds` unseal. |
| `T8.4` | Pairing, mDNS, Tailscale discovery | Built | The real mDNS round-trip test is `#[ignore]`. |
| `T8.5` | HLC causal log sync | Built, differs | Between headless nodes only. The desktop app does not sync. |
| `T8.6` | Federated World view, signed approvals | Partial | Signed approvals work (mobile signs, headless verifies). `remote_world.rs` is not used by an app. The desktop app has no federation client. |
| `T9.1` | Mobile scaffold, identity, QR pairing | Partial | TypeScript client in a Tauri shell. No iOS or Android project and no hardware-backed keys: postponed (decision 2026-12-02). |
| `T9.2` | Node switcher, remote unseal, approval inbox | Partial | Built in the TypeScript client. No biometric gate: postponed. |
| `T9.3` | Projects, group chat, task monitor | Built | In the TypeScript client only. |
| `T9.4` | Workflow and catalog action sheet | Built | In the TypeScript client only. |
| `RES-4` | Research: secret access without exposure | Done | Design in [`spikes/res-4-sandbox-extensions-design.md`](./spikes/res-4-sandbox-extensions-design.md). |
| `T10.0` | Sandbox spec fields and capability report | Built | macOS. |
| `T10.1` | `bs-security` kernel and contract | Built | macOS. |
| `T10.2` | `git` extension | Built | macOS. |
| `T10.3` | SSH key store and `ssh` extension | Built | macOS. |
| `T10.4` | Session gateway and `gh` extension | Built | macOS. No test talks to github.com. |
| `T10.5` | `access.request` and grants | Built | macOS. |
| `T10.6` | Proxy network mode | Built | Off by default. Not available on Linux yet. |
| `T10.7` | Docker socket filter | Built | Off by default. No real container run in tests. |
| `T10.8` | SSH agent proxy | Built | macOS. |
| `T10.9` | Package sandbox extensions | Built | macOS. |

Not verified for phase 10: see §11a of the design note.

---

## 3. Complete Requirements Traceability Matrix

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
| **RES-4** | Secret Access Without Secret Exposure (Sandbox Extensions) | `RES-4`, `T10.0`–`T10.9` |
