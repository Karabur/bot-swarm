# Suggested Architecture

> **Attribution Note**
> Architectural mechanisms below combine your explicit structural decisions (`FR-U*`, `NFR-U*`, `SEC-U*` from [requirements.md](./requirements.md)) with **AI-Suggested** protocols, crates, and guardrails (`FR-S*`, `NFR-S*`, `SEC-S*`).

---

## 1. Federated System Topology & Phased Node Modes (`FR-U1`, `FR-U7`, `NFR-U1`–`U4`)

Rollout targets **macOS Desktop first (Phase 1)**, **Linux GUI + Headless Daemon & Federation second (Phase 2)**, and a **straightforward fixed-UI Mobile client third (Phase 3)** (with Windows deferred unless demand emerges):

```mermaid
flowchart TD
    subgraph Mobile["Phase 3: Mobile Client (Remote UI Only — Fixed Straightforward UI, No Skins)"]
        MUI["Minimal Remote Client (Projects, Group Chat, Bot Control, Approvals)"]
    end

    subgraph NodeA["Phase 1+: macOS / Linux Desktop Node (GUI + Background Daemon)"]
        A_L3["Layer 3: Default Skin & Custom Skins (Built on Shared Skin SDK via skin://) + Native Tray"]
        A_L2["Layer 2: Workflows, Context & Integration Connectors, Logic Plugins (QuickJS)"]
        A_L1["Layer 1: Rust Core (Bots, Typed Sessions, Trigger Bus, nono Sandbox, Vault, Approval Gate, SQLite)"]
        A_L3 <--> A_L1
        A_L2 <--> A_L1
    end

    subgraph NodeB["Phase 2+: Linux Headless Node (Daemon Only — Syslog Output)"]
        B_LOG["OS System Log (journald / syslog)"]
        B_L2["Layer 2: Workflows, Context & Integration Connectors, Logic Plugins (QuickJS)"]
        B_L1["Layer 1: Rust Core (Bots, Typed Sessions, Trigger Bus, nono Sandbox, Vault, Approval Gate, SQLite)"]
        B_L2 <--> B_L1
        B_L1 --> B_LOG
    end

    MUI <-->|"mTLS / Tailscale Peer API (World Graph + Signed Approvals)"| A_L1
    MUI <-->|"mTLS / Tailscale Peer API (World Graph + Signed Approvals)"| B_L1
    A_L1 <-->|"Leaderless Peer Federation over LAN / Tailscale (Causal Gossip + RPC)"| B_L1
```

### Federation & Cross-Node Project Model (`FR-U7`, `FR-S10`, `SEC-S4`)
- **Authoritative Local Ownership (Zero Elections):** Each node owns its local Bots, Triggers, Sessions, and local state—avoiding Raft/Paxos consensus and split-brain failures when laptops sleep.
- **Shared `Project ID`, Independent Local State:** Multiple paired nodes (authenticated via mTLS/Noise or verified Tailscale identity) can participate in the same logical **`Project ID`**, keeping independent local disk/context state while syncing Group Chat, Bot rosters, and explicitly shared runtime context via causal append-only logs (Hybrid Logical Clocks + peer cursor gossip).

---

## 2. Core Swarm Model: Typed Sessions, Dual Harnesses, Triggers, & Project Context

```mermaid
flowchart LR
    User["User DM / Group Chat"] <-->|"Always Responsive"| Chat["chat Session (Command Bridge)"]
    Chat -->|"session.spawn_task (Distilled Context)"| Task1["task Session 1 (Focused Scope)"]
    Chat -->|"session.spawn_task (In Parallel)"| Task2["task Session 2 (Focused Scope)"]
    Trig["Event Trigger (Timer / OS / PR Merged)"] -->|"Autonomous Wake"| Auto["automation Session"]

    Bot["Persistent Bot (SOUL.md, AGENTS.md, memory/)"] --- Chat
    Bot --- Task1
    Bot --- Task2
    Bot --- Auto

    Task1 --> SA1["Ad-Hoc Subagent"]
    SA1 --> SA2["Nested Subagent"]
```

### 2.1 Typed Concurrent Sessions (`chat` | `task` | `automation`) & Subagents (`FR-U2`, `FR-U3`, `FR-S2`, `FR-S3`)
Every Bot owns a persistent, user-editable workspace (`SOUL.md`, `AGENTS.md`, `bot.toml`, `memory/`). A Bot can create Bots within its own limits (§2.1.1), and a single Bot runs **multiple concurrent Agent Sessions**, typed by purpose:

1. **`chat` Sessions (Interactive Command Bridge):**
   - Each conversation channel (1:1 User DM vs. a Project Group Chat channel) maps to a distinct `chat` session thread on that Bot, enforcing anti-loop group-chat turn routing (`@bot` addressing, `ack_no_reply`, max autonomous bot-to-bot turns per `FR-S9`).
   - **No-Project mode:** a direct chat does not need a Project. The app calls this place "General". Such a chat (and the tasks it starts) runs in the default working folder `~/.bot-swarm/workdir/`, which exists from the first start. Every Bot can work there, a Project-scoped Bot too (`BotsRepo::find_bot`: the global Bot with that id, else the one Project Bot with it). The side panel shows the folder.
   - A Bot has **several direct chats** per Project, each its own `chat` session (own history, own agent CLI conversation, own FIFO of turns). The app calls them **topics** and lists them on the left side under the Bot and under the Project, named by their first message ([design principles](design-principles.md) §3). `/new` (or the message box on the page of the Bot or the Project) starts another chat and leaves the others as they are; a task's callback goes to the chat that started it (`bs-core` `scheduler/new_chat.rs`).
   - Runs in a **dedicated interactive priority lane** separate from the background worker cap so talking to a Bot is never blocked by heavy background jobs (while turns *within* the same session execute sequentially/steerably in order).
   - Equipped with Core MCP tools (`session.spawn_task`, `session.list`, `session.steer`, `session.cancel`): when asked to work on a task separately, the Bot distills the relevant context/files from `chat` and launches a parallel **`task` session**, keeping `chat` clean and immediately available to plan and launch the next task.
2. **`task` Sessions (Focused Goal-Driven Execution):**
   - Spawned from a `chat` session (`origin_session_id` tracked) or directly by the user; standalone bot-less sessions (`bot_id = null`) are also supported as temporary contractor/mercenary entities.
   - Operates in a **focused context scope** (distilled brief + selected files/context mounts + Bot's `SOUL.md`/`AGENTS.md`), spawns **ad-hoc recursive Subagents** for fine-grained parallel steps, and posts lightweight completion or `needs_input` callbacks back to the originating `chat`.
   - **Git Worktree Lifecycle (`FR-S13`):** Mutating `task` (or `automation`) sessions on a shared local repo run inside isolated `git worktree` checkouts (`bs/<bot>/<task-slug>`), surfacing a Diff / Merge / PR action upon completion and auto-pruning finished/discarded worktrees.
3. **`automation` Sessions (Event-Driven Runs):**
   - Spawned automatically by the **Event Trigger Bus** (`timer`, `environment`, or `integration` events) to run an autonomous prompt or deterministic **Workflow** (`FR-U4`, `FR-U8`), sharing the Bot's bounded `max_concurrent_sessions` background pool with `task` sessions.

- **Conflict-Free Memory & Project-State Hygiene (`FR-U5`, `FR-S3`):** Concurrent sessions write Bot `memory/` via append-only entry files (`memory/entries/<ts>-<session_id>.md`) or Core-serialized atomic writes, while system context guides Project-bound Bots to store shared project knowledge inside the **Project's context**.

#### 2.1.1 Bots that create Bots, and the coordinator (Crewmate)

All of this goes through Core MCP tools. A Bot never writes another Bot's files.

- **`bot.create`** (every session of a Bot). Core makes a global Bot and attaches it to Projects (`project.settings.toml` `bots`). The new Bot never gets more than its creator (`bs-core` `bot_creation.rs`):
  - Projects: only Projects the creator is attached to (default: the creator's current Project). A Bot outside every Project cannot create Bots.
  - The same `harness` and `cli_mode` as the creator.
  - `allowed_secrets`: a subset of the creator's.
  - `max_concurrent_sessions`: at most the creator's.
  - No `triggers`, and never `coordinator`.
  - `model` and `effort` are settings, not privileges: the creator may pick them (default: its own).
  - Core writes the workspace and pins the `bot.toml` that it wrote, so the new Bot is ready at once (audit row `bot.create`, actor `bot:<creator>`). The user can change the new Bot in the app like any other Bot.
  - A node with 50 Bots refuses `bot.create`. This stops a loop of Bots that create Bots. The user can still add Bots in the app.
- **The coordinator** is the Bot with `coordinator = true` in its hash-pinned `bot.toml`. Only the user can set this flag; `bot.create` never sets it. On start, Core creates **Crewmate** (`bot_crewmate`, a global Bot) when no Bot is the coordinator (`bs-runtime` `bots.rs`). On a fresh install Crewmate is a starter Bot of the starter Project; on an older install it starts without a Project, and the user attaches it. A deleted Crewmate comes back on the next start; to keep Crewmate without the role, set `coordinator = false` in its `bot.toml`. The skin lists the coordinator first.
  - The user talks to Crewmate in one chat about everything that goes on.
  - `swarm.list_bots` gives the coordinator every Bot of the node, its Projects and its running sessions. `project.list` and `project.get_settings` expose every Project's non-security metadata (`name`, `icon`, attached `bots`, `pending_config_trust`), and `project.update_settings` lets the coordinator (or a Bot inside its own Project) change non-security display settings (`name`, `icon`) in `project.settings.toml` without touching attached `bots`, `[[context]]` mounts, or `project.toml` trust. `session.list` (with `bot_id`) and `session.get` read the sessions of every Bot.
  - **`bot.delegate_task`** (coordinator chat sessions only) starts a `task` session of another Bot, in a Project that the Bot is attached to or without a Project. The brief is the task's prompt; the Bot does not see the coordinator's chat. The task's callback comes back to the coordinator's chat ("The task … that you gave to @bot …"; `TaskCallbackEvent.delegated_to`).
  - Any Bot may steer or cancel the tasks that its own chats gave to other Bots. Reading a session does not give control of it.
  - On a Project channel ("Everyone"), a user message without a mention (or with `@everyone` / `@all`) wakes every Bot attached to the Project; each Bot answers if its role fits or it has something distinct to add, else stays silent (`NO_REPLY`). Mentioning `@<slug>` wakes only that Bot.
- **`bot.*` is Core's namespace.** Plugins cannot register a tool there, and an extra tool with such a name is never listed or called.

### 2.2 Dual-Backend Harness Runner (`FR-U2`, `FR-S7`)
Rust Core provides tool and telemetry parity across both execution backends:
- **Native API Agent Backend:** Built-in Rust agent loop talking directly to configured LLM APIs (Anthropic, OpenAI, Gemini, Ollama/local) with native file/search, `nono`-sandboxed `exec`, recursive subagent spawning, and Core MCP tools.
- **External CLI Harness Backend:** Wraps installed CLI agents (`claude`, `codex`, `agy`) inside `nono` in structured non-interactive `stream-json` mode (bridging permission prompts to Core UI so background runs never hang on TTY) and injects the **Local Core MCP Server** (Group Chat, `session.spawn_task`, Project Context Connectors, Workflows, `ChangeRequest`).

### 2.3 Event Trigger Bus (`bot.toml`) & Composable Project Context (`project.toml`, `project.settings.toml`) (`FR-U4`, `FR-U6`, `FR-S4`, `FR-S5`)

Example **`bot.toml`** (inside a Bot's workspace):
```toml
name = "Release-Guardian"
harness = "claude"                   # or "api:anthropic/claude-sonnet", "codex", etc.
model = "claude-fable-5-2"           # Optional, CLI harnesses: the model. Default: the CLI's own
effort = "high"                      # Optional, CLI harnesses: low | medium | high | xhigh | max
max_concurrent_sessions = 4          # Caps background task + automation pool (chat stays unblocked)

[[triggers]]
kind = "timer"
cron = "0 9 * * 1-5"
tz = "America/New_York"              # Optional IANA zone; default is this machine's local time zone (DST-aware)
action = { session_prompt = "Check overnight Linear blockers and post summary to group chat." }

[[triggers]]
kind = "environment"
event = "screen.unlocked"            # app.started | screen.unlocked | node.online | fs.changed
cooldown_sec = 1800
action = { session_prompt = "Summarize completed task and automation sessions while I was away." }

[[triggers]]
kind = "integration"
connector = "github"
event = "pull_request.merged"        # Outbound socket (Slack), HMAC webhook (Tailscale/LAN), or polling
action = { workflow = "post-merge-verify" }
```

A Project has two config files:

- **`project.toml` is protected.** It holds the Project ID and the `[[context]]` sources: what the Project's Bots can reach. It is hash-pinned (§5.2), and the sandbox lets Bots read it but never write it.
- **`project.settings.toml` is not protected.** It holds the name, the icon and the attached Bots. A change applies at once, with no approval, from the app or from a Bot of the Project. Core checks it first: the name is not empty, the icon is a Lucide name, and each Bot exists on this node and may join the Project. An invalid file is ignored (log line and `project.settings_invalid` audit row); the last good settings stay. A Project whose `project.toml` waits for approval still runs no session.

Example **`project.toml`** (combining local, SSH, and cloud context sources):
```toml
project_id = "proj_acme_billing"     # Shared across federated nodes participating in this project

[[context]]
kind = "local_dir"
path = "."                           # Mounted into nono; supports per-task git worktrees

[[context]]
kind = "ssh_dir"
host = "staging.internal"
path = "/srv/billing"
credential = "{{BS_SECRET:staging_ssh}}" # Accessed via Vault-backed Core SSH/SFTP MCP tools

[[context]]
kind = "google_drive"
folder_id = "1AbCdEfGhIjKlMnOp"
credential = "{{BS_SECRET:gdrive_oauth}}" # Live Core MCP tools + optional context-cache/ mirror

[[context]]
kind = "linear"
team = "ACME"
credential = "{{BS_SECRET:linear_token}}"
```

Example **`project.settings.toml`**:
```toml
name = "Acme Billing"
icon = "receipt"                     # Lucide icon name; leave it out to show two letters of the name
bots = ["bot_main", "bot_reviewer"]  # Global Bots attached to this Project (they can run sessions here)
```

### 2.4 Disk Layout (`FR-U2`, `FR-U9`)
```text
<local-project-folder>/              # Projects with a primary local repo/folder
└── .bot-swarm/
    ├── project.toml                 # Shared Project ID + [[context]] mounts (hash-pinned in state.db; Bots read only)
    ├── project.settings.toml        # Name, icon, attached Bots (not pinned; Bots may edit it)
    ├── context/                     # Shared project-level notes/state written by Project Bots & users
    ├── workflows/                   # Git-versionable deterministic Workflow pipelines (*.yaml / *.toml)
    └── bots/<bot-slug>/             # Older repo-committed Project Bot workspaces (still loaded; new Bots are global):
        ├── bot.toml                 #   Provider/harness, max_concurrent_sessions, [[triggers]] (hash-pinned)
        ├── SOUL.md                  #   Bot persona & style (user-editable)
        ├── AGENTS.md                #   Operating instructions & conventions (user-editable)
        └── memory/                  #   Append-safe episodic notes & state (user-editable)

~/.bot-swarm/
├── bots/<bot-slug>/                 # Global Bot workspaces; a Project lists the Bots it uses in project.settings.toml `bots`
├── projects/<project-id>/           # Local anchor for purely remote/cloud projects + worktrees/ + context-cache/
├── workdir/                         # Default working folder: chats and tasks without a Project run here (every Bot shares it)
├── state.db                         # Typed session logs, timers, workflow checkpoints, trusted config hashes
├── vault/                           # Encrypted vault on headless Linux (macOS uses OS Keychain)
└── packages/                        # 3-layer extension overlay: local/ > installed/ (.zip/git) > bundled/
```

---

## 3. Layer 3: Desktop Skins, Skin SDK (`skin://sdk`), & World Graph

### 3.1 Dogfooded Skin SDK & Typed Session Mapping (`FR-U11`, `FR-S1`)
- **Every UI component in the Default Skin (Classic Dashboard) is built as part of the Shared Skin SDK (`skin://sdk`)**—including the `chat` pane, active `task` / `automation` rail, worktree diff/merge reviewer, Bot Workspace & Trigger Editor (`SOUL.md` / `AGENTS.md` / `bot.toml`), Project Context Manager, and Workflow Launcher.
- Custom skins build their 2D/SVG/WebGL world over the **Semantic World Graph** (`NFR-S2` <1s hot-reload) and mount CSS-themeable Skin SDK drawers on demand. The SDK is a React component library ([`packages/skin-sdk/README.md`](../packages/skin-sdk/README.md)); a skin is a React app that calls `mountSkin()`:

| Graph Primitive | Iron Man HUD | Classic Dashboard (Default Skin) | Software Factory | Sci-Fi Pipelines | Pixel-Art RPG Islands |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **`Node` / `Project`** | Global health rollup | Node, Project, & Context sidebar | Factory floors & loading docks | Server & cloud clusters | **Islands** + portals to cloud/SSH mounts |
| **`Bot` + `chat` Session** | Eye state + quick chat | Always-ready Main Chat pane | **Foreman / Worker** at the comms desk | Central AI core console | **Named Hero** at the command tent |
| **`task` Sessions (`0..N`)** | Active task indicator | Parallel Task cards + branch merge | **Dedicated Work Orders** on assembly benches | Branched execution conduits | **Quest Runs** fighting Monsters (`HP = 1 - progress`) |
| **`automation` Sessions** | Event pulse cues | Automation feed & trigger runs | **Automated Sensor / Conveyor Stations** | Event-sparked autonomous pipes | **Watchtower / Patrol Encounters** |
| **`Subagents` & `Flow`** | Activity shimmer | Nested subagent tree & message stream | **Helper drones** & item hand-offs | Dynamic sub-nodes & **glowing packets** | **Summoned minions** & spell/attack effects |

### 3.2 Windowing, Native Tray Safe Mode, & Lifecycle (`FR-U14`, `NFR-S1`, `NFR-S3`, `NFR-S5`)
- **Custom `skin://` Protocol + Polygon Hit-Testing:** Serves skins in native OS WebViews without localhost ports; transparent floating desktop skins publish hit-region polygons/masks to Rust Core for cursor click-through on macOS and Linux/X11 (with clean rectangular fallback on Wayland compositors that block global cursor queries).
- **Native OS Tray Escape Hatch:** Built into Rust Core (`tray-icon`) outside WebView control (*Reset to Default Skin*, *Rollback Last Change*, *Pause All Bots & Triggers*, *Settings…*). The Audit Log is a page of the Core-owned Settings window.
- **OS Lifecycle:** Multi-monitor/DPI coordinate clamping, sleep/wake cron catch-up policies, native OS environment listeners (`NSWorkspace` on macOS, `logind` on Linux), battery/occluded FPS throttling, and structured `journald`/`syslog` logging on headless nodes.

---

## 4. Layer 2: Built-in Workflows, Connectors, & Extension Manifest

### 4.1 Built-in Deterministic Workflows & Catalogs (`FR-U8`, `FR-S6`, `FR-S8`)
Ships on Day 1 as a built-in official package (forkable into `packages/local/`):
- Supports deterministic steps, conditional branches, and bounded loops (`max_iterations` + step timeouts) with steps like *"run `claude` agent with this prompt"* or *"commit changes"*.
- Runnable manually as a `task` session, spawned from `chat` (`session.spawn_task` with `workflow`), called by agents (`workflow.define` / `workflow.run`), or bound to an Event Trigger as an `automation` session—persisting checkpoints in `state.db` and registering a browsable Catalog + typed Launch Schema rendered by the Skin SDK and Core `Cmd+K` Command Palette.

### 4.2 Sandboxed Plugin Runtime & `manifest.toml` (`FR-U13`, `NFR-S4`)
Logic plugins and connectors run in per-plugin isolated QuickJS contexts (~1–2 MB overhead, WinterCG shim + fast TypeScript stripping). Every skin, plugin, or bundle uses one `manifest.toml` contract:

```toml
id = "bundled.deterministic-workflows"
kind = "plugin"                      # "skin" | "plugin" | "bundle"
version = "1.0.0"
api_version = 1
base_upstream_rev = "sha256:9f86d08..." # Present when forked into packages/local/

[window]                             # Optional (for skins)
transparent = false
decorations = true
click_through_transparent = false   # Clicks on transparent pixels pass through (same as polygon_hit_test)
default_size = [1280, 820]           # Optional; same as width + height

[settings.default_max_iterations]    # Rendered skin-agnostically via Skin SDK (FR-U13)
type = "integer"
default = 5
label = "Default Max Loop Iterations"

[permissions]
exec = ["claude", "git"]             # Scoped to approved Project mounts / worktrees
net = []
fs = ["$PROJECT_ROOT"]
```

---

## 5. Core Security: `nono` Sandboxing, Config Pinning, Approvals, & Secrets

### 5.1 Pre-Wired Policy Control Gates (`SEC-U4`, `RES-1`)
Every sensitive action passes through a synchronous **`PolicyGate` trait** in Rust Core:
- `on_trigger_fire`, `on_session_start` *(carries `session.kind`: `chat` | `task` | `automation` and trigger provenance)*, `on_subagent_spawn`, `on_tool_call`, `on_context_access`, `on_exec_spawn`, `on_group_chat_route`, `on_secret_request`.
- **v1 Behavior:** Deterministic **allow-all pass-through** (aside from mandatory `SEC-U1`/`SEC-U2`/`SEC-U3` rules below) so role/taint isolation policies plug in later without refactoring.

### 5.2 `nono` Sandboxing & `direnv`-Style Config Hash-Pinning (`SEC-U2`, `SEC-S2`, `RES-2`)
- **Primary Path (`nono` Kernel Sandbox):** Embed/wrap **`nono`** (`nolabs-ai/nono` — **Seatbelt** on macOS in Phase 1, **Landlock** on Linux in Phase 2). Each CLI session gets read/write access only to its assigned Project's local mounts (or isolated `git worktree`) and its own Bot `memory/`, blocking `~/.bot-swarm/packages/` (`SEC-U1`), global sibling Bots, and personal user files (`~/.ssh`, `~/.aws`, `~/.gnupg`). *(Fallback: dedicated unprivileged OS user if kernel sandbox edge cases arise in `RES-2`.)*
- **Permission model (implemented, User-Specified):** the kernel sandbox is the guard, not the CLI's own run mode.
  - Every CLI turn runs inside the kernel sandbox. If no sandbox is available, the turn fails closed; Bot Swarm never runs a CLI agent unsandboxed.
  - Inside the sandbox, CLIs run with **full access** by default, because turns are headless and cannot answer permission prompts: `claude --permission-mode bypassPermissions`, `codex exec --dangerously-bypass-approvals-and-sandbox` (codex's own `sandbox-exec`/Landlock sandbox cannot nest inside nono), `agy --dangerously-skip-permissions` (never `--sandbox`). Full access is used only when the runner is a real kernel sandbox (`nono`, `macos_seatbelt`, `linux_landlock`).
  - The default mode is a node setting (`full_access` | `cli_default`) in Settings; a Bot can override it with `cli_mode = "cli_default"` in its hash-pinned `bot.toml`.
- **Deny list (implemented):** paths that no Bot can read or write, even inside a granted folder.
  - **Core entries** are compiled in and always enforced: `~/.ssh`, `~/.aws`, `~/.gnupg`, `~/.config/gh`, `~/.bot-swarm/{packages,vault,state.db*,node.json}`, every sibling Bot workspace, and the per-run sandbox profile directory.
  - **Project folders (`~/.bot-swarm/projects/`):** a session in Project P, by a Bot that P attaches, can read and write `projects/P/context/` and `projects/P/project.settings.toml`, and read `projects/P/workflows/` and `projects/P/project.toml`. Other Projects, `worktrees/` and `context-cache/` stay denied. A global Bot runs in a Project only when `project.settings.toml` lists it in `bots` and `project.toml` is trusted; otherwise the session is refused (`BotNotAttached`) or the turn is blocked.
  - **Repository-backed Projects:** the session may write in the repository, but `<repo>/.bot-swarm/project.toml` is write-denied (it stays readable). `project.settings.toml` next to it stays writable. Workflow `exec` steps get the same rule.
  - **User entries** live in `state.db` (`sandbox_deny_paths`, migration 003). `state.db` is itself on the core list, so no agent can edit the list. It is seeded once with personal-data defaults (cloud and registry credentials, shell history, keychains, browser profiles, Mail/Messages, and on macOS `~/Documents`, `~/Desktop`, `~/Downloads`; Linux equivalents on Linux). Removed seed entries stay removed.
  - The runtime reads both lists for every CLI turn, so changes apply to the next turn without a restart. A user entry that contains the session's own workspace or project is not applied to that session (a project inside `~/Documents` still runs; its siblings stay denied). If the list cannot be read, the turn is blocked.
  - **Enforcement:** `nono run` flags can only grant access, so each run gets a generated nono profile (mode `0600`, in a `0700` directory under `~/.bot-swarm/sandbox/` that is itself denied) that extends nono's `default` profile and lists the deny paths under `filesystem.deny`; it is passed with `--profile` and deleted after the run. On macOS nono turns it into Seatbelt deny rules that win over every grant. The built-in Seatbelt fallback emits the same deny rules after all allow rules. On Linux, nono refuses to start when a deny path overlaps a grant (fail closed), and the Landlock ruleset rejects writable grants that overlap a deny path. Every backend refuses a turn that needs a rule it cannot enforce (fail closed, on Linux too). On Linux `bwrap` is preferred: it binds write-denied paths (`.git/hooks`, the kernel session directory) read-only over the writable binds and binds only the listed Unix sockets, so the private SSH agent socket and other sockets stay outside the mount namespace. Landlock through nono cannot do either, so turns on it are refused; proxy network mode is refused on Linux until a backend can limit IP traffic to the gateway.
  - **Review and edit:** desktop tray → **Settings…** → **Sandbox**, a page of the Core-owned `core-settings` window (`skin://core-trusted/settings.html`; skins can only open the window with `settings_open_window`). It shows the core entries with reasons (read-only), the user list (add, remove, edit note), **Test a path** ("is this path readable by Bots?"), and the default CLI mode. Headless: `bot-swarm-daemon sandbox list | deny <path> [--note] | allow <path> | check <path> | mode [<mode>]`. Every change writes an `audit_logs` row (`sandbox.deny_add`, `sandbox.deny_note`, `sandbox.deny_remove`, `sandbox.cli_mode_set`).
  - Safe access to user-level secrets (SSH keys, API tokens) from inside the sandbox is out of scope here (separate research step).
- **Config Hash-Pinning (`direnv allow`-Style):** Because `.bot-swarm/` can live inside a Git-tracked project folder (and Linux Landlock rules are strictly additive on parent paths), Rust Core stores cryptographic hashes of user-trusted `project.toml` and `bot.toml` configs in `state.db` (`project.settings.toml` is not pinned; see §2.3). Edits made through Bot Swarm's UI auto-update the trusted hash; external modifications on disk (e.g., from `git pull` or a rogue script inside the repo) cannot silently activate new `[[triggers]]`, mounts, or permissions until confirmed by the user.

### 5.3 Deterministic Out-of-AI Approval Gate (`FR-U10`, `SEC-U1`, `SEC-S3`)
```mermaid
sequenceDiagram
    participant Bot as Bot / Session
    participant Core as Rust Core (Deterministic Gate)
    participant Sandbox as Verification Sandbox
    participant TrustedUI as Core Approval Panel / Paired Client

    Bot->>Core: Submit ChangeRequest (diff + target package + rationale)
    Core->>Sandbox: Lint + validate manifest + run sandboxed test.js
    Sandbox-->>Core: Validation result
    Core->>TrustedUI: Show sanitized diff + permission delta (unspoofable Core UI)
    TrustedUI-->>Core: Native or Ed25519-Signed User Approve / Reject
    Core->>Core: If approved: snapshot code + plugin state, write packages/local/, hot-reload (<1s)
    Core-->>Bot: ApprovalResult (applied | rejected)
```

**The approval panel (desktop).** Every item that waits for the user's decision shows in the approval panel of its context: self-updates, package change requests, configs that wait for trust, paused workflow steps, upstream pull requests and access requests.

- **It is part of the skin.** The panel is `<ApprovalPanel>` of the Skin SDK. A skin puts it in a view (above the message box of a chat, at the top of the Packages view) with what the user looks at there: a Bot, a Project, or the Packages view. The skin is trusted code (a built-in skin, or a reviewed one, see below), so the approval calls (`self_update_list`, `approval_list_pending`, `config_trust_list_pending`, `workflow_approvals_list`, `upstream_prs_pending`, `access_requests_pending` and their `*_resolve` commands) accept the `main-skin` window (`ensure_approval_caller`). Any other window is refused.
- **What waits where.** Core sends the key, the kind and the owner of each waiting item (`approvals_state`, event `bs://approvals`, `approval_inbox.rs`), after it moved items of Bots and Projects that no longer exist. The panel shows the items whose owner matches its context, reads them with the list calls, and reads them again when the keys change. `<ApprovalBadge>` shows counts from the same state.
- **Small and large decisions.** An access request, a workflow step and a browser takeover have their answers on the card. A package change, a config, a pull request and a self-update show a summary with **Review**; the skin opens `<DecisionReview>` beside the chat, with all details above the answers. A panel without `onReview` opens the review in place.
- **Text is text.** The panel shows each kind with the same information as before: the Bot's rationale, summary or reason as plain text marked as the Bot's words, the diff, the permission-delta badges, the exact config content with its trigger or context-mount count, the self-update flags, warnings, commits, files and build log. Nothing that a Bot wrote is rendered as HTML.
- **Core checks each decision itself.** The approval of a config sends the hash of the content that the user read; Core refuses it when the file changed since then. A package change is applied from the reviewed bytes. Touch ID for a sensitive approval is asked by Core, natively, when the decision arrives. The audit row of a decision names the skin (`skin:<id>`).
- **Nothing opens by itself.** An approval waits in its context until the user goes there ([UX rule 1](./ux-rules.md#1-one-context-no-interruptions)). The tray menu, the Bot rows and the Packages button show counts.

**Skins and extensions are trusted code, after a security review.** The skin runs in `main-skin` as Bot Swarm's own UI (`IpcCaller::Skin`): like a Core window, it may save configs and manage packages. Only two kinds of package run:

- **Built-in packages** (`packages/bundled/`), shipped with the app build.
- **Reviewed external packages** (`packages/installed/`): the Core security review passed for the exact files on disk (the tree hash is in `package_reviews`). An installed skin, plugin or sandbox extension without a passing review for its current files does not load and cannot be activated. The Packages view shows it as *not reviewed*, with a *Review* action (`package_review`).

Local overrides (`packages/local/`) of a plugin come only from change requests that the user approved, and keep working. A local copy of a skin is ignored: the active skin resolves from the bundled or a reviewed installed layer only.

- **Import** (zip or Git, desktop or headless admin): Core stages the package, runs `run_package_verification`, then the security review. A failed review installs nothing and returns the findings (audit row `package.review`, `deny`); there is no override. A passing review is recorded and the package is installed at once (audit rows `package.review` and `package.import`). There is no import change request.
- **The security review** is a separate LLM call that Core owns (`PackageReviewer` in `bs-core`, `LlmPackageReviewer` in `bs-runtime`). It has no tools. The first backend is the Anthropic API with the `anthropic` key from the vault, through `VaultHttpClient` and a lease pinned to `api.anthropic.com` that is revoked afterwards. The fallback is the signed-in Claude CLI in the kernel sandbox: no MCP, no tools, the prompt on stdin, a fresh empty work folder, JSON output. The model is `claude-opus-5-5` with a fixed system prompt. The package files go into the prompt as delimited data, with a size cap; the answer is strict JSON (`verdict`, `summary`, `findings`). An error, a timeout, an unreadable answer or no provider is a failed review. The review fails credential access, data exfiltration, obfuscated code, dynamic code loading, security-relevant host commands, UI that imitates approvals or settings or approves things, and anything outside the stated purpose of the package.
- **Bots cannot change skins for now.** `app.request_change` refuses a skin. A change to a built-in skin or the Skin SDK is an app change and ships through a self-update. (Bot changes to skins with their own security review come later.)
- **Project settings.** A change of a Project's name, icon or Bots goes to `project.settings.toml` and applies at once; a context change in `project.toml` from the skin is approved with the save.
- **What stays with Core.** The Settings pages are Core-only (`ensure_trusted_*`). Approvals are answered in the skin's approval panel, and Core re-checks each decision (above). A config file changed outside Bot Swarm (a Bot, `git pull`) is never approved by a save from the UI: the save is refused until the user approves or rejects the outside edit in the approval panel. A window that is not part of Bot Swarm's UI (`IpcCaller::UnknownWindow`) cannot install or manage packages, and its config saves wait for the user.

### 5.4 Host-Level Secret Placeholders & Vault Unlock (`SEC-U3`, `SEC-S1`)
1. **Vault Storage & Unlock:** Phase 1 macOS uses native **macOS Keychain** (`keyring`); Phase 2 headless Linux uses an encrypted vault defaulting to **Remote Unlock ("Unseal")** over Tailscale/LAN (key in server RAM only), with optional **`systemd-creds` / TPM2** auto-unlock.
2. **Sink-Scoped Substitution (Never `ps`-Visible `argv`):** Sessions receive placeholders (`{{BS_SECRET:slack_token}}`); Core injects real secrets strictly into policy-approved sinks (domain-checked localhost credential proxy for `curl`/HTTP/OAuth, `SUDO_ASKPASS` PTY helper for `sudo`, Vault-managed SSH sockets) and scrubs subprocess `stdout`/`stderr`/logs with an **Aho-Corasick streaming redactor**.

### 5.5 Settings Window: SSH Keys and Access & Security (implemented)

One Core-owned window, **Settings** (`core-settings`, tray → **Settings…**), holds every settings page. Its sidebar switches between them: **Providers & Sign-in**, **Access & Security**, **Sandbox**, **SSH Keys** and **Audit Log**. The tray has no separate item for a page.

- **Pages.** Each page is compiled into the app and served only to the Settings window (`skin://core-trusted/<page>`). Core adds the shared styles and the sidebar when it serves a page. A skin cannot load these pages and cannot call their commands.
- **Rights of a page.** A command of a page works only while the Settings window shows that page. Core reads the page from the URL of the window and gives the call the caller label of that page (`core-providers`, `core-access`, `core-settings`, `core-ssh-keys`, `core-audit`). So the script of one page cannot call the commands of another page. A Settings window on any other URL has no rights.
- **A page that needs the user.** The window never opens by itself ([UX rule 1](./ux-rules.md#1-one-context-no-interruptions)). A new access request waits in the approval panel of the chat it belongs to (§5.3). The Access & Security page lists it too.

Two of the pages decide what a Bot can reach beyond its own workspace. The design of the layer behind them is in [`res-4-sandbox-extensions-design.md`](./plan/spikes/res-4-sandbox-extensions-design.md).

- **SSH Keys** (caller label `core-ssh-keys`). The user creates, replaces and deletes a Bot Swarm-owned SSH key for each scope (global, project, Bot), and copies its public key. Only the public key and the fingerprint reach the page. The private key stays in the vault.
- **Access & Security** (caller label `core-access`). The page has seven parts:
  1. **Waiting requests.** A Bot asks for a folder, a network host or an SSH host. The user denies the request, or allows it for one of the scopes that the request offers (this time, this session, this Bot, this project, every Bot). Core writes the summary. The Bot writes the reason, so the page shows it as a marked quote, as plain text. The Settings window comes up by itself when a new request arrives.
  2. **Grants.** The user sees every stored grant and can remove it. The user can also add a grant by hand: a folder (read, or read and change) or a network host, for one Bot, one project or every Bot.
  3. **Sandbox extensions.** Each extension is on, off or on its default. One Bot or one project can differ from the node.
  4. **Network.** The node-wide mode is `open` or `proxy` (through the gateway). In proxy mode a Bot reaches only the allowed hosts, and a new host asks the user first. The page edits the list of allowed hosts, the mode of one Bot or project, and the switch "ask before a Bot uses an SSH key on a new host".
  5. **GitHub tokens for Bots.** The user stores or deletes a token for each scope. The token goes from the page to the vault. No command returns a token. Without a stored token, a Bot uses the user's own `gh` login and acts as the user.
  6. **Your own SSH keys for Bots.** The user links a key of the user's own SSH agent to every Bot, one Bot or one project. The key stays in that agent. On each host that the user then allows, the Bot acts as the user.
  7. **Secrets for package extensions.** The user stores a named secret. A sandbox extension from a package refers to it as `vault:<name>`, and only for the hosts in its approved ceiling. Only names come back to the page.
- **Rules that no answer can change.** A request or a grant never opens an entry of the deny list. A session that an external trigger started gets no prompt.
- **Headless.** The same actions work on `state.db` without a running daemon:
  - `bot-swarm-daemon access list | approve <id> --scope <once|session|bot|project|global> | deny <id> | grant (--folder <path> [--write] | --host <host>) --scope <bot|project|global> [--id <id>] | revoke <id>`
  - `bot-swarm-daemon security show | extension <id> <on|off|default> [--bot <id> | --project <id>] | network <open|proxy> [--bot <id> | --project <id>] | allow-host <host> | disallow-host <host> | ssh-host-approval <on|off> | ssh-keys | link-ssh-key <fingerprint> [--bot <id> | --project <id>] | unlink-ssh-key <fingerprint> [--bot <id> | --project <id>]`
  - Not in headless yet: secrets for package extensions (the headless vault must be unsealed first).
- **Audit.** Every change writes an `audit_logs` row. The actor is `trusted_window:core-ssh-keys` for the SSH Keys page, `user` for the Access & Security page, and `headless_cli` for the commands. For `access.request` the actor is the Bot (or the session, when it has no Bot). No row holds a private key or a token.

| `action_kind` | Written when |
| :--- | :--- |
| `ssh_key.generate` | The user creates or replaces an SSH key |
| `ssh_key.delete` | The user deletes an SSH key |
| `access.request` | A Bot, the network gateway or the SSH agent asks for access |
| `access.approve` | The user allows a request, or adds a grant by hand |
| `access.deny` | The user refuses a request |
| `access.revoke` | The user removes a grant |
| `security.settings` | The user changes an extension switch, the network mode, the allowed hosts or the SSH host switch |
| `github_token.set` | The user stores or replaces a GitHub token |
| `github_token.delete` | The user deletes a GitHub token |
| `extension_secret.set` | The user stores or replaces a secret for package extensions |
| `extension_secret.delete` | The user deletes such a secret |
| `ssh_key.use` | A Bot used, or was refused, an SSH key on a host (the actor is the Bot; the target is the host name or host key) |

---

## 6. Update-Safe Overlays & Upstream Contribution Flow (`FR-U12`, `FR-S11`, `FR-S12`, `SEC-S5`)

- **3-Layer Resolution:** `packages/local/` (user-approved overrides + snapshotted plugin state) > `packages/installed/` (`.zip`/Git imports) > `bundled/` (Default Skin + Skin SDK, Workflows, core Connectors).
- **Non-Blocking Updates & Upstream PRs:** Core updates via signed bundles; local overrides keep running via `api_version` compatibility, support async 3-way merge (`diffy`) + **Override Graduation**, and submit secret/PII-sanitized PRs over HTTPS (GitHub Device OAuth or relay) with zero `git` CLI setup required.

---

## 7. Suggested Technology Stack

| Subsystem | Primary Choice | Phase Introduced | Rationale |
| :--- | :--- | :--- | :--- |
| **Core Runtime & Triggers** | Rust + `tokio` + `rusqlite` + OS event hooks | Phase 1 (macOS) | Single codebase powering Desktop/Headless, typed sessions, cron timers, & OS hooks. |
| **Desktop UI & Skin SDK** | **Tauri v2** (`wry` + `tao`) + React 19 / TS SDK | Phase 1 (macOS) | Native `WKWebView` (macOS) & `WebKitGTK` (Linux), `skin://` protocol, native tray. |
| **CLI Process Sandbox** | **`nono`** crate / CLI (fallback: separate OS user) | Phase 1 (macOS) | Kernel Seatbelt (macOS) & Landlock (Linux) scoping Bot/Project dirs & blocking `~/.ssh`/`~/.bot-swarm`. |
| **Logic & Connectors** | **`rquickjs`** + WinterCG shim + Core MCP Server | Phase 1 (macOS) | <2 MB overhead, instant hot-reload, unified Workflows + Context & Trigger connectors. |
| **Secrets & Redaction** | `keyring` + `aho-corasick` + Core Proxy / `ASKPASS` | Phase 1 (macOS) | Native macOS Keychain first; remote-unsealed vault on Linux; output scrubbing everywhere. |
| **Federation & Syslog** | QUIC/HTTPS WebSockets + mDNS/Tailscale + `tracing-journald` | Phase 2 (Linux) | Leaderless peer sync over LAN/Tailscale + native Linux headless logging. |
| **Mobile Remote Client** | Lightweight Fixed Tauri Mobile or Tailscale Web App | Phase 3 (Mobile) | Minimal-effort fixed remote UI without custom skin complexity. |

---

## 8. Open Spikes & Phase 1 Vertical Slice

### Targeted Spikes (`RES-1`–`RES-3`)
1. **`RES-2` (`nono` Spike — First in Phase 1):** Validate `nono` Seatbelt profiles on macOS wrapping `claude` + `git` with worktree isolation, `~/.ssh` / `~/.bot-swarm/packages` blocking, and localhost credential proxy access.
2. **`RES-1` (Policy Gate Rules — Ongoing):** Prototype taint/role policies over `PolicyGate` (`session.kind` + trigger provenance) without blocking Phase 1 delivery.
3. **`RES-3` (Mobile Custom-Logic UI — Phase 3):** Design lightweight schema-driven action sheets on Mobile v1 for triggering Workflows.

### Phase 1 macOS Vertical Slice Milestone
- Native Rust + Tauri v2 macOS daemon & tray with **Default Dashboard Skin** built from `skin://sdk` + **1 spatial skin** (e.g., Software Factory or RPG Islands) consuming the live World Graph.
- Project with `.bot-swarm/` (`Main` Bot + peer Bot in Group Chat), unblocked `chat` spawning parallel worktree-isolated `task` sessions (`claude` CLI + native API), plus 1 timer/environment `automation` trigger and built-in **Deterministic Workflows**.
- macOS Keychain placeholder substitution (`{{BS_SECRET:...}}`) + unspoofable Core `ChangeRequest` approval hot-reloading a live skin/workflow tweak in <1s.
