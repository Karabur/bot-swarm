# Bot Swarm — Project Documentation

> **Attribution Convention**
> Throughout these documents, every item is explicitly split between:
> - **User-Specified** — Goals, domain model, requirements, security mandates, rollout phases, and decisions directly stated by you.
> - **AI-Suggested** — Technical protocols, crates, and safety guardrails proposed to satisfy those requirements (open for review or revision).
> - **Postponed / Open Research** — Deferred features (Marketplace, Voice I/O, Cost Controls, Mobile Skins & Push Notifications, Windows) and active spikes (`nono` sandbox evaluation, prompt-injection policies, mobile custom-logic UI).

## Documents

1. **[Vision & Desired Outcomes](./docs/vision-and-outcomes.md)**
   Core product vision: persistent user-editable Bots (`SOUL.md`, `AGENTS.md`, `memory`) running concurrent typed sessions (**`chat`**, **`task`**, and event-driven **`automation`**) plus recursive ad-hoc Subagents; composable multi-source Project Context (local folders, SSH, Google Drive/Docs, Linear); leaderless LAN/Tailscale node federation; Winamp-level desktop skins built on a shared Skin SDK; built-in deterministic workflows; phased platform rollout; and measurable success criteria.
2. **[Requirements](./docs/requirements.md)**
   Complete functional (`FR-U1`–`U14`, `FR-S1`–`S13`), non-functional (`NFR-U1`–`U4`, `NFR-S1`–`S5`), and security requirements (`SEC-U1`–`U4`, `SEC-S1`–`S5`), plus postponed scope (`POST-1`–`6`) and targeted research spikes (`RES-1`–`3`).
3. **[Suggested Architecture](./docs/architecture.md)**
   Rust-first architecture across macOS, Linux (GUI + Headless syslog daemon), and Mobile (straightforward fixed remote UI); dual API/CLI harness backends; typed session priority pools & `session.spawn_task` context handoffs; `bot.toml` triggers & `project.toml` multi-source context mounts; Semantic World Graph + dogfooded Skin SDK; `nono` sandboxing + `direnv`-style config hash-pinning; and sink-scoped secret substitution.
4. **[Complete v1 Implementation Plan](./docs/plan/README.md)**
   Dependency-ordered 9-phase implementation plan (`53` atomic tasks across [`docs/plan/`](./docs/plan/)) with locked Cargo/JS workspace conventions, SQLite schemas, IPC/MCP contracts, security invariants, and per-task verification commands engineered for execution by smaller coding models.

## Build and run (macOS)

Prerequisites: Rust (rustup; the toolchain is pinned in `rust-toolchain.toml`) and Node.js 20+. `./run.sh` runs `npm ci` if `node_modules` is missing.

```sh
./run.sh              # build, install as a new version, start the app if it is not running
./run.sh --restart    # build, install, quit the running app, start the new version
./run.sh --debug      # faster debug build, still packaged as an .app
./run.sh --no-launch  # build and install only
./run.sh --list       # installed versions; marks current and running ones
./run.sh --rollback   # point `current` at the previous version (add --restart to switch now)
./run.sh --relaunch   # no build: quit the running app and start the current version
./run.sh --clean      # delete old versions now
./run.sh headless     # build and run the UI-less daemon (bot-swarm-daemon run) in the foreground
./run.sh headless status --home /tmp/bs-home   # any daemon arguments pass through
```

**Live update.** Each build goes into its own directory, and a `current` symlink points at the newest one:

```text
~/Applications/Bot Swarm/versions/<version>+<git sha>[-dirty][-debug]-<UTC timestamp>/Bot Swarm.app
~/Applications/Bot Swarm/current -> versions/<newest build>
```

- `current` changes with one atomic rename, and an installed version is never modified. So you can install while the app runs: it keeps running from its own version directory.
- The running app checks `current` every 5 seconds. When it points to another build, the tray menu shows **Restart to Update (<build>)**. Click it to quit and start the new version; the new version starts only after the old process has exited. Or run `./run.sh --restart`.
- `./run.sh` keeps the newest 3 versions (`BOT_SWARM_KEEP_VERSIONS`). It never deletes the current version or a version that a running process uses.
- Set `BOT_SWARM_INSTALL_ROOT` to install somewhere else (for example, to test).
- Your data is not part of an install. `~/.bot-swarm` (state, bots, projects, and `packages/local/` overrides) is never changed by an update or a rollback. On start, the app copies its bundled packages into `~/.bot-swarm/packages/bundled`, and local overrides continue to take priority over them.
- An app started outside the install root (`cargo run`, `target/release/bundle/macos`) does not check for updates.

This is a local developer flow. Distribution to other machines needs a signed remote updater (`tauri-plugin-updater` with Ed25519 keys and an update server) and Apple notarization. That is follow-up work for `T7.5`.

## Sandbox and permissions

Bot Swarm runs every CLI agent (`claude`, `codex`, `agy`) inside the OS kernel sandbox (`nono`, or the built-in macOS Seatbelt profile). The sandbox is the guard: inside it, the CLIs run with full access by default, because agent turns cannot answer permission prompts. If no kernel sandbox is available, agent runs fail instead of running unsandboxed.

A deny list keeps paths away from every Bot, even inside a granted project folder or worktree:

- **Built-in entries** (always on): `~/.ssh`, `~/.aws`, `~/.gnupg`, `~/.config/gh`, Bot Swarm's own state in `~/.bot-swarm`, and other Bots' workspaces.
- **Your entries**: start with common personal-data locations (cloud credentials, registry tokens, shell history, keychains, browser profiles, Mail and Messages, `~/Documents`, `~/Desktop`, `~/Downloads`). A project inside a denied folder still works for its own Bot.

To review or edit the list:

- Desktop: tray menu → **Settings…** → Sandbox. You can add or remove entries, edit notes, test whether Bots can read a path, and change the default CLI run mode (`full_access` or `cli_default`).
- Headless: `bot-swarm-daemon sandbox list`, `sandbox deny <path> --note "why"`, `sandbox allow <path>`, `sandbox check <path>`, `sandbox mode [full_access|cli_default]`.
- Per Bot: set `cli_mode = "cli_default"` in `bot.toml` to keep that CLI's own permission prompts.

Changes apply to the next agent turn and are recorded in the audit log. See [architecture §5.2](./docs/architecture.md) for details.

## Rollout Roadmap (User-Specified)

1. **Phase 1 — macOS Desktop + Core Foundation:** Native Rust GUI + background daemon, persistent Bots with user-editable workspaces (`SOUL.md`, `AGENTS.md`, `memory`), typed concurrent sessions (`chat` spawning parallel focused `task`s + event-driven `automation`s), recursive ad-hoc subagents, many-to-many group chat, composable Project Context connectors, Default Skin built 100% from the **Skin SDK**, built-in **Deterministic Workflows**, macOS Keychain + host secret placeholders, deterministic Core approval gate, and **`nono`** CLI sandbox spike (with separate-OS-user fallback).
2. **Phase 2 — Linux + Distributed Nodes:** Linux Desktop & UI-less Headless service (syslog/`journald`), leaderless LAN/Tailscale federation, shared `Project ID`s with independent per-node state, and headless vault unlock (remote unlock default + optional `systemd-creds`).
3. **Phase 3 — Mobile Remote Client:** Straightforward, minimal-effort remote UI (no custom skins in v1).
4. **Future / On-Demand:** Windows support (if demand warrants), App Marketplace, Voice I/O, Mobile Push Notifications, and LLM Cost Controls.
