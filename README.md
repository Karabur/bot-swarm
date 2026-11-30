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

## Rollout Roadmap (User-Specified)

1. **Phase 1 — macOS Desktop + Core Foundation:** Native Rust GUI + background daemon, persistent Bots with user-editable workspaces (`SOUL.md`, `AGENTS.md`, `memory`), typed concurrent sessions (`chat` spawning parallel focused `task`s + event-driven `automation`s), recursive ad-hoc subagents, many-to-many group chat, composable Project Context connectors, Default Skin built 100% from the **Skin SDK**, built-in **Deterministic Workflows**, macOS Keychain + host secret placeholders, deterministic Core approval gate, and **`nono`** CLI sandbox spike (with separate-OS-user fallback).
2. **Phase 2 — Linux + Distributed Nodes:** Linux Desktop & UI-less Headless service (syslog/`journald`), leaderless LAN/Tailscale federation, shared `Project ID`s with independent per-node state, and headless vault unlock (remote unlock default + optional `systemd-creds`).
3. **Phase 3 — Mobile Remote Client:** Straightforward, minimal-effort remote UI (no custom skins in v1).
4. **Future / On-Demand:** Windows support (if demand warrants), App Marketplace, Voice I/O, Mobile Push Notifications, and LLM Cost Controls.
