# Vision & Desired Outcomes

---

## 1. Vision

### User-Specified Vision
Build a **blazing-fast, lightweight native Rust desktop application, headless node daemon, and mobile remote client** with an extendable plugin architecture that orchestrates an **agentic team ("Bot Swarm")** across machines and can **evolve and update itself via AI agents under strict, deterministic user approval**—all without requiring complex developer environment setup on end users' machines.

#### First-Class Persistent "Bots", Typed Concurrent Sessions (`chat` / `task` / `automation`), & Rich Project Context
- **Bots Are Persistent, User-Editable Entities (No Bot-Spawning-Bot):** **Bots** are curated, persistent team members—each owning its **own user-editable workspace** on disk containing its `SOUL.md`, `AGENTS.md`, `memory`, trigger rules, and configuration. Bots **cannot** create or start new Bots; instead, they collaborate with **existing Bots** (many-to-many via group chat), run **multiple concurrent Sessions** on themselves, and delegate fine-grained subtasks inside a session via **ad-hoc Subagents** (which can recursively run their own subagents).
- **Typed Sessions (`chat`, `task`, `automation`) Running in Parallel:** Every session represents a distinct unit of focus a Bot is handling, typed by purpose so interactive conversation never blocks on heavy execution:
  - **`chat` Sessions:** Ongoing, always-responsive conversations (1:1 user DMs or shared group chat channels). While talking in a `chat` session, the user can ask the Bot to spin off a piece of work—and the Bot **spawns a dedicated `task` session** seeded with the relevant distilled context from the conversation, keeping the main `chat` session free to continue brainstorming and kick off additional `task` sessions in parallel.
  - **`task` Sessions:** Focused, goal-scoped work units (spawned from a `chat` session or directly by the user) operating in a clean context window and reporting progress/completion back to the user/chat.
  - **`automation` Sessions:** Autonomous runs woken by **scheduled timers**, **environment events** (`app started`, `screen unlocked`, etc.), or **integration events** (`PR merged`, `new Slack message`, etc.).
- **Project-Bound vs. Global Bots & Composable Project Context:** Bots can be kept **Global** (no-project) or bound to a **Project**—where project-bound Bots are guided to keep project-related state inside the **Project's context** rather than isolated inside private bot memory. A **Project's context** can combine **local folders/repos, SSH remote folders, linked Google Drive folders/Docs, Linear integrations**, and other external sources in any combination.
- **Default "Agentic Team" Workflow:** By default, a project has a **"Main" Bot** that talks with the user and coordinates tasks/subagents, alongside optional peer Bots on the project that both the user and other bots can collaborate with directly.
- **Leaderless Distributed Nodes & Straightforward Mobile Remote UI:** A user's swarm can span multiple machines over **LAN or Tailscale** as a **peer-to-peer federation** (no central hub, no leader elections). Shared Projects link across nodes via a **shared `Project ID`** while keeping independent local state per node and sharing runtime context explicitly via API/bot communication. Nodes run as either a **Desktop GUI + background daemon** or a **headless service** logging to the OS system log, while a **Mobile client** provides a straightforward, fixed remote UI (no custom skins in v1) to monitor and control nodes.

#### Radical Extensibility (Visual Skins, Skin SDK, & Workflows)
- **Winamp-Level Total UI Transformation on Desktop (Built on a Shared Skin SDK):** The **Default Skin** is built entirely out of reusable **Skin SDK** components (chat, task/automation rails, diffs, workflow launchers, inspectors), so custom desktop skins can radically reinvent the interface while reusing battle-tested building blocks:
  - **Animated Iron Man HUD:** A floating character head whose eyes change color based on active status.
  - **Classic Productivity Dashboard (Default Skin):** Traditional project/node sidebar, unblocked `chat` pane, and live parallel `task` / `automation` views built from the Skin SDK.
  - **Software Factory:** Animated worker characters talking with you at the comms desk (`chat`) while managing parallel workbenches (`task`s), sensor stations (`automation`s), and helper drones (`subagent`s).
  - **Sci-Fi Floating Panels:** Abstract holographic nodes connected by glowing pipelines where chat streams, triggers, and parallel tasks visibly flow.
  - **Pixel-Art Heroes & Islands:** Pixel-art heroes (bots) talking at the command tent (`chat`) while dispatching quest runs against monsters (`task` / `automation` sessions) with summoned helpers (`subagent`s) across switchable work-node islands.
- **Built-in Workflows & Deep Logic Extensibility:** Ships with **deterministic workflow pipelines** (steps, conditional branches, loops, and steps like *"run `claude` agent with this prompt"* or *"commit changes"*), runnable as `task` or `automation` sessions with initial context (prompts, files, event payloads).
- **Update-Safe & Shareable:** Local customizations survive official app updates and can be contributed back upstream as fix/feature suggestions.

#### Full User Control & Tamper-Proof Action Record (Future Improvement)
- **The User Always Knows What Agents Did:** Bot Swarm gives the user full control over, and full visibility into, what Bots, sessions and subagents do.
- **Protected Action Record:** The Core records the actions of Bots and agents in a protected place that Bots and agents cannot change or delete. After an incident, the user can use this record to find out what happened, step by step.
- **Layered Retention (Detail Level TBD):** The level of detail is not defined yet. One possible model: keep everything for 1 week, then compact older records step by step into shorter summaries.
- **Status:** Design principle only. Not planned for implementation now. Today's `audit_logs` cover security and access changes only (sandbox, keys, secrets), not every agent action.

### Phased Rollout Strategy (User-Specified)
1. **Phase 1 — macOS Desktop + Core Foundation:** Native Rust daemon + GUI on macOS, persistent Bots (`SOUL.md`, `AGENTS.md`, `memory`) with typed concurrent sessions (`chat`, `task`, `automation`), Event Triggers (timers, macOS environment hooks, integrations), Group Chat, multi-source Project Context foundations, Default Skin + Skin SDK, built-in Workflows, OS Keychain + host secret placeholders, deterministic Core approval gate, and CLI sandboxing (`nono` spike / separate-user fallback).
2. **Phase 2 — Linux + Distributed Federated Nodes:** Linux Desktop & Headless syslog daemon, leaderless LAN/Tailscale node federation, shared `Project ID` coordination, and headless vault unlock (remote unlock default + optional `systemd-creds`).
3. **Phase 3 — Mobile Remote UI:** Straightforward, minimal-effort remote UI client (no skin support in mobile v1; reflection of custom logic like workflows TBD).
4. **Future / On-Demand — Windows & Postponed Ecosystem Features:** Windows support (if demand warrants), App Marketplace, Voice I/O, Mobile Push Notifications, and LLM Cost Controls.

### AI-Suggested Vision Elaborations
- **Unblocked Command Bridge UX:** Separating `chat` sessions from background `task` and `automation` sessions keeps the user's conversation crisp and instantaneous while parallel deep-work tasks run in clean, focused context scopes.
- **Strict Separation of World State ("Brain") and Visual Metaphor ("Face"):** Model nodes, projects, persistent bots, typed concurrent sessions (`chat` / `task` / `automation`), recursive subagents, triggers, and message flows in a universal **Semantic World Graph**.
- **Pre-Wired Security Control Points:** Build deterministic approval gates, secret sinks, and pass-through policy hooks (aware of session type and trigger provenance) into the Rust core from Day 1.

---

## 2. Desired Outcomes

### User-Specified Desired Outcomes
1. **Effortless End-User Experience:** Runs out of the box with zero developer toolchain setup (`cargo`, compilers, or SDKs not required).
2. **Native Performance & Low Footprint:** Fast startup, snappy UI, and lightweight operation across macOS/Linux desktop and headless Linux services.
3. **Persistent Bots with Parallel `chat`, `task`, & `automation` Sessions:** Users can converse continuously with a Bot in `chat`, spin off focused `task` sessions in parallel with curated context, and rely on `automation` sessions for scheduled/event-driven work—scaling subtasks inside any session via recursive ad-hoc subagents.
4. **Composable Multi-Source Project Context:** Projects unify local folders, SSH remote folders, Google Drive/Docs, Linear, and other integrations, with project-bound Bots keeping shared project state in the project context.
5. **Leaderless Multi-Node Federation & Practical Mobile Control:** Nodes on LAN/Tailscale coordinate directly without elections; mobile ships with minimal friction as a clean remote control UI.
6. **Safe, User-Approved Self-Evolution & Host-Protected Secrets:** Deterministic Core approval for all app changes, OS-level protection of `~/.bot-swarm/`, Bot workspaces, and personal secrets (`~/.ssh`, etc.), and host-level placeholder injection for credentials (`sudo`, `curl`, API keys).
7. **High-Leverage Skin Authoring via Skin SDK:** Custom desktop skins achieve Winamp-level creativity while reusing Default Skin SDK components for complex sub-views.
8. **Update-Safe Local Customizations & Upstream Contributions:** Official updates preserve local changes, and local fixes/features can be submitted upstream.

### Postponed / Later-Phase Outcomes (User-Decided)
- **App Marketplace** (postponed; to be specified in detail later).
- **Voice Input & Output (STT / TTS)** (postponed).
- **LLM Spend & Token Cost Controls** (postponed).
- **Custom Skins & Background Push Notifications on Mobile** (postponed; mobile v1 uses a fixed, straightforward UI).
- **Tamper-Proof Record of All Agent Actions** (future improvement; detail level and layered retention to be defined).
- **Windows Support** (deferred unless future demand justifies it).

### AI-Suggested Success Criteria & Measurable Outcomes
1. **Compact Native Footprint:** ~10–20 MB desktop/headless binaries (no bundled Chromium/Electron), ~15–30 MB RAM in headless or tray-only mode, and <120 MB with automatic idle/battery FPS throttling when running animated desktop skins.
2. **Always-Instant `chat` + Sub-Second Hot-Reload:** `chat` turns never wait behind saturated background `task`/`automation` queues, and user-approved skin or plugin edits hot-reload in <1 second without terminating active sessions.
3. **Zero-Bricking & 1-Click Rollback:** Immutable Rust core + native OS tray Safe Mode guarantees any broken skin or plugin edit can be reverted in one click alongside snapshotted plugin state.
4. **Zero Plaintext Secret Exposure:** 0% of vaulted credentials (`sudo` passwords, API keys, OAuth/SSH tokens) appear in session prompts, transcripts, CLI process `argv`, stdout/stderr captures, or upstream PR diffs.
5. **Non-Blocking Core Upgrades & Clean Graduation:** Official binary updates never block on local override conflicts (`api_version` backward compatibility), and local fixes cleanly graduate once merged upstream.
