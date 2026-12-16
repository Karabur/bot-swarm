# Requirements

Every requirement below is categorized into **User-Specified** (explicitly stated or decided by you), **AI-Suggested** (recommended engineering and safety guardrails), **Postponed** (deferred to a later phase), or **Open Research** (requires targeted spikes).

---

## 1. Functional Requirements

### User-Specified Functional Requirements
| ID | Requirement | Notes / Decisions |
| :--- | :--- | :--- |
| **FR-U1** | **Phased Multi-Mode Clients (Desktop, Headless, Mobile)** | **Phase 1:** macOS Desktop GUI + background daemon. **Phase 2:** Linux Desktop + UI-less **headless service** logging to OS system log. **Phase 3:** **Mobile remote UI** (straightforward fixed UI without skin support; minimal effort to ship). **Future (on demand):** Windows. |
| **FR-U2** | **Persistent Editable Bot Workspaces & Typed Concurrent Sessions (`chat` / `task` / `automation`)** | **Bots** are persistent, user-curated stateful entities—each with its **own user-editable workspace** (`SOUL.md`, `AGENTS.md`, `memory`, trigger rules, config). **A Bot can create new Bots, but only in the Projects it is attached to and never with more privileges than its own** (`bot.create`). **A single Bot handles multiple concurrent Agent Sessions** typed by purpose: **`chat`** (1:1 user DMs or group chat channels), **`task`** (focused goal-driven work), and **`automation`** (event-triggered runs). Fine-grained subtasks inside any session use **ad-hoc recursive Subagents**; standalone bot-less sessions are also supported. Every node has one **coordinator Bot, Crewmate**: the user talks to it in one chat about everything that goes on, and it sends tasks and requests to every other Bot (`bot.delegate_task`). All Bot-to-Bot communication goes through the Core API (Core MCP tools). |
| **FR-U3** | **Spawning Parallel `task` Sessions from `chat`** | During an ongoing `chat` session, the user can ask the Bot to work on a task separately—the Bot creates a new sibling **`task` session** seeded with the required context from the conversation so it executes in a clean, focused scope while the user continues talking in the main `chat` session and spins off additional `task` sessions in parallel. |
| **FR-U4** | **Event-Driven `automation` Triggers (Timer, Environment, Integration)** | Bots can automatically launch **`automation` sessions** (or workflows) on: (a) **Timers** (cron schedules, recurring intervals, one-shot timers), (b) **Environment events** (`app started`, `screen unlocked`, etc.), and (c) **Integration events** (`PR merged`, `new Slack message`, Linear updates, webhooks, etc.). |
| **FR-U5** | **Project-Bound State Hygiene & Bot Group Chat** | Bots can be **Global** or **Project-bound**; project-bound Bots are guided to store project-related state inside the **Project's context** rather than hoarding it privately in the Bot's workspace. Bots are aware of their environment/sibling Bots and communicate **many-to-many** via group chat. |
| **FR-U6** | **Composable Multi-Source Project Context** | A Project's context is not limited to a single local directory—it can combine **local folders/repos, SSH remote folders, linked Google Drive folders/Docs, Linear integrations**, and other external context sources in any combination. |
| **FR-U7** | **Leaderless Federation & Shared `Project ID`s** | Distributed nodes connect directly over **LAN or Tailscale** with no central hub and no leader elections. Cross-node projects share a logical **`Project ID`** while keeping **independent local context/state** per node; runtime context is shared explicitly via API and Bot communications. |
| **FR-U8** | **Built-in Deterministic Workflows & Logic Plugins** | Ships with **deterministic workflow support** (steps, conditional branches, loops, e.g., *"run `claude` agent with this prompt"*, *"commit changes"*). Agents can define workflows, and users (or triggers / `task` sessions) can run workflows with initial context (prompt, files, event payload, etc.). |
| **FR-U9** | **Hybrid Storage for Project Configs & Bot Workspaces** | Projects backed by a local repo store shareable project definitions/workflows in `.bot-swarm/` (for Git versioning), while purely remote/cloud projects (e.g., SSH + Google Drive + Linear) anchor under `~/.bot-swarm/projects/<id>/`; runtime logs, session DBs, and secrets live in `~/.bot-swarm/`. |
| **FR-U10** | **AI Self-Updating with Deterministic User Approval** | Agents can request changes to plugins, skins, or app behavior, but **all app modifications require strict deterministic user approval** enforced inside Rust Core outside AI control; agents only submit requests and receive approval/rejection results. |
| **FR-U11** | **Winamp-Level Desktop Skins + Shared Skin SDK** | Desktop supports radical visual/structural skins (Iron Man status HUD, Classic Dashboard, **Software Factory** walking characters, **Sci-Fi Floating Panels** glowing pipelines, **Pixel-Art RPG Islands**). **The Default Skin is built entirely from reusable Skin SDK components**, making every Default Skin component available in the SDK for custom skins. |
| **FR-U12** | **Persistence of Local Changes & Upstream PRs** | Official updates never overwrite local user/AI modifications (`packages/local/`), and users have a built-in workflow to submit local fixes/features upstream. |
| **FR-U13** | **Declarative Skin-Agnostic Plugin Settings** | Plugins declare configuration schemas (`[settings]`) rendered consistently across desktop skins. |
| **FR-U14** | **Native OS Tray Recovery & Lifecycle Handling** | Desktop nodes include a native OS tray menu (safe-mode skin reset, rollback, pause bots/triggers) and handle multi-monitor/DPI coordinate clamping, OS sleep/wake timer catch-up, battery throttling, and inspectable audit logs. |

### AI-Suggested Functional Requirements
| ID | Requirement | Rationale |
| :--- | :--- | :--- |
| **FR-S1** | **Semantic World Graph with Typed Sessions (`chat` / `task` / `automation`)** | Expose `session.kind` (`chat` \| `task` \| `automation`), `origin_session_id` (linking spawned `task`s back to their `chat`), and nested `Subagent` trees in the World Graph so skins distinguish active conversation from background tasks and automations cleanly. |
| **FR-S2** | **`chat`-to-`task` Context Handoff & Completion Callbacks** | Expose Core MCP/host tools (`session.spawn_task`, `session.list`, `session.steer`, `session.cancel`) so a Bot in `chat` (either 1:1 DM or Group Chat) can launch a focused `task` session with a distilled brief + file/context refs, inspect or steer running tasks on user request, and receive automatic completion/blocker notifications back in `chat`. |
| **FR-S3** | **Unblocked `chat` Priority, Intra-Session Turn Ordering, & Safe Memory Writes** | Separate interactive `chat` turns from the bounded `max_concurrent_sessions` background pool (`task` + `automation`) so `chat` never stalls behind heavy jobs; execute **concurrently across distinct sessions** while **serializing/steering back-to-back turns within any single session**; serialize/append Bot `memory/` writes so parallel sessions never clobber notes. |
| **FR-S4** | **Zero-Hub Trigger Bus (Timers, OS Hooks, & Integration Streams)** | Combine a persistent SQLite cron/timer scheduler, native OS lifecycle listeners (macOS `NSWorkspace` screen unlock, Linux `logind`), and NAT-friendly integration transports (outbound WebSockets like Slack Socket Mode, Tailscale Funnel / local webhook endpoints, and cursor-based connector polling). |
| **FR-S5** | **Pluggable Project Context Connectors** | Model Project context as a composable list of **Context Mounts** (`local_dir`, `ssh_dir`, `google_drive`, `linear`, plus plugin/MCP-defined connectors), authenticated via the Core Vault so agents never see raw OAuth tokens or SSH private keys. |
| **FR-S6** | **Plugin-Registered Catalogs, Launchers, & Agent Tools** | Let logic plugins register browsable collections (e.g., `Workflows`), typed launch schemas (`prompt`, `files`, `context_items`, `project`, `select`), and agent-callable tools—rendered via Skin SDK components or a built-in **Core Command Palette (`Cmd+K`)** fallback. |
| **FR-S7** | **Dual-Backend Harness Runner (Native API Loop + External CLIs via Core MCP)** | Provide tool parity across (a) a **Native API Agent Loop** in Rust (built-in file/search/`exec`/subagent tools for direct Anthropic/OpenAI/Gemini/local APIs) and (b) **External CLI Harnesses** (`claude`, `codex`, `agy` run in structured stream-JSON mode)—both wired into the Local Core MCP server and emitting identical World Graph telemetry. |
| **FR-S8** | **Durable Workflow Journal & Loop Circuit Breakers** | Persist workflow step/branch/loop checkpoints in SQLite across skin reloads or daemon restarts, emit DAG topology to skins, and enforce `max_iterations` + step timeouts. |
| **FR-S9** | **Group Chat Turn-Routing & Anti-Loop Guards** | Enforce `@bot` addressing, `ack_no_reply` signals, and max consecutive autonomous bot-to-bot replies to prevent infinite group-chat loops. |
| **FR-S10** | **Leaderless Causal Log Sync** | Sync cross-node group chat and shared `Project ID` metadata via append-only causal logs (Hybrid Logical Clocks + peer cursor gossip) without elections. |
| **FR-S11** | **Local `.zip` / Git Package Import & Atomic State Rollback** | Support importing external skin/plugin packages from local `.zip` or Git URLs (while Marketplace is postponed), and snapshot namespaced plugin state alongside `packages/local/` for 1-click rollback. |
| **FR-S12** | **Non-Blocking 3-Way Merge & Override Graduation** | Keep local overrides working across updates via versioned Host APIs (`api_version`), offer async 3-way merges (`diffy`), and graduate local overrides once upstream merges a user's fix. |
| **FR-S13** | **Worktree Isolation & Branch Merge Lifecycle** | Spin up isolated `git worktree` checkouts (`bs/<bot>/<task>`) when parallel `task`/`automation` sessions mutate a local Git mount simultaneously; on completion, surface diff/merge/PR actions back to `chat`/Skin SDK and prune completed or discarded worktrees. |

---

## 2. Non-Functional Requirements

### User-Specified Non-Functional Requirements
| ID | Requirement |
| :--- | :--- |
| **NFR-U1** | **Native Rust Core:** Desktop daemon, headless service, and core runtime built natively in Rust (targeting macOS first, then Linux, then Mobile; Windows only on future demand). |
| **NFR-U2** | **Blazing Fast & Lightweight:** Fast startup, snappy UI, low CPU and memory usage across desktop and headless modes. |
| **NFR-U3** | **Zero Complex Dev Setup for End Users:** Runs out of the box without Rust toolchains, compilers, or manual SDK setup. |
| **NFR-U4** | **System Log Integration on Headless Nodes:** Headless Linux/macOS service runs with zero GUI dependencies and writes structured logs to the OS system log (`journald`/`syslog`, Unified Log). |

### AI-Suggested Non-Functional Requirements
| ID | Requirement | Rationale |
| :--- | :--- | :--- |
| **NFR-S1** | **OS WebView on Desktop (No Electron) & WebView-Free Headless** | Use `wry`/Tauri v2 (`WKWebView` on macOS, `WebKitGTK` on Linux) for tiny ~10–15 MB desktop binaries, and compile out GUI dependencies entirely on headless builds. |
| **NFR-S2** | **Sub-Second Skin & Plugin Hot-Reload** | Approved local edits reload in <1s without dropping running CLI harness child processes or active Bot sessions. |
| **NFR-S3** | **Tiered Memory & Battery Throttling** | ~15–30 MB idle RAM in headless/tray-only mode; automatic FPS throttling on animated desktop skins when idle, occluded, or on battery. |
| **NFR-S4** | **Versioned Host & Federation Protocols** | Version plugin Host APIs (`api_version`) and LAN/Tailscale peer wire APIs so mixed-version nodes interoperate cleanly. |
| **NFR-S5** | **Desktop Window Hit-Testing & Wayland Fallback** | Support polygon/alpha cursor click-through for non-rectangular floating skins on macOS and Linux/X11, with clean rectangular/decorated fallback on Wayland compositors that block global cursor coordinate queries. |

---

## 3. Security & Safety Requirements

### User-Specified Security Requirements
| ID | Requirement | Notes / Decisions |
| :--- | :--- | :--- |
| **SEC-U1** | **Deterministic Out-of-AI Approval Gate** | All changes to the app itself (skins, plugins, permissions, core config) require deterministic Core-enforced user approval outside AI control. Agents only submit change requests and receive approval/rejection results. |
| **SEC-U2** | **Host-Level OS Sandbox (`nono`) or Separate-User Isolation** | Protect `~/.bot-swarm/` (preventing CLI agents from bypassing `SEC-U1` or tampering with other Bots' workspaces) and user personal data/secrets (`~/.ssh`, `~/.aws`, etc.) by wrapping agent/CLI processes with **`nono`** (`nolabs-ai/nono` — Seatbelt on macOS, Landlock on Linux) or falling back to a **separate OS user** if kernel wrapper edge cases prove too fragile. |
| **SEC-U3** | **Keychain Vault & Host-Level Secret Placeholder Substitution** | Store secrets (API keys, OAuth tokens for Slack/Google Drive/Linear/GitHub, SSH keys, `sudo` passwords) in OS Keychain / Core vault, isolate auth headers, and issue temporary placeholders to agent sessions—substituting real values strictly at the host/core level. *(Phase 2 headless Linux vault defaults to remote unlock over Tailscale/LAN with optional `systemd-creds` unattended unlock.)* |
| **SEC-U4** | **Pre-Wired Security Policy Control Points (Pass-Through in v1)** | Build deterministic policy gates/interceptors into the Core runtime architecture around trigger activation, session launch (aware of `chat` / `task` / `automation` kind), tool calls, `exec`, context connector writes, and secret requests—shipping as "allow-all" pass-through in v1 while role/prompt-injection rules are researched (`RES-1`). |

### AI-Suggested Security Guardrails
| ID | Requirement | Rationale |
| :--- | :--- | :--- |
| **SEC-S1** | **Sink-Scoped Secret Injection & Output Scrubbing** | Bind secret placeholders (`{{BS_SECRET:...}}`) to policy-approved sinks (domain-checked localhost credential proxy for `curl`/HTTP/OAuth connectors, `SUDO_ASKPASS` PTY pipe for `sudo`, SSH agent socket forwarding, or protected FDs—never `ps`-visible `argv`), and scrub subprocess `stdout`/`stderr`/logs with an Aho-Corasick streaming redactor. |
| **SEC-S2** | **Bot Workspace Scoping, Config Hash-Pinning, & Webhook Verification** | Scope CLI writes to the Bot's own `memory/` and assigned Project mounts (protecting sibling Bots' `SOUL.md`/`AGENTS.md`); **cryptographically hash-pin approved `bot.toml` and `project.toml` files in `state.db` (`direnv allow`-style)** so neither an agent editing `.bot-swarm/` inside a repo (notably on Linux Landlock where rules are additive) nor a `git pull` can silently activate new triggers/permissions without user confirmation; and verify HMAC/OAuth signatures on inbound webhooks. |
| **SEC-S3** | **Trusted Approval Surface & Signed Remote Approvals** | Render approvals only in trusted UI: the approval panel of the active skin, which is built-in or passed the Core security review. Core re-checks each decision (exact reviewed content, stale hashes, Touch ID for sensitive approvals) and audits it. Accept Ed25519-signed remote approvals from paired Desktop/Mobile clients for headless nodes. |
| **SEC-S4** | **mTLS / Noise Pairing Across LAN & Tailscale** | Require mutual cryptographic pairing (QR / 1-time token or verified Tailscale node identity) for all peer node and mobile connections. |
| **SEC-S5** | **Secret & PII Sanitization on Upstream PRs** | Scan and strip credentials and personal paths before uploading any upstream fix suggestion, with mandatory user diff review. |

---

## 4. Postponed Scope & Open Research

### Postponed Features (Deferred to Future Phases)
| ID | Feature | Status |
| :--- | :--- | :--- |
| **POST-1** | **App Marketplace** | Postponed; will be defined in detail later (local `.zip`/Git import covers early sharing). |
| **POST-2** | **Voice Input & Output (STT / TTS)** | Postponed. |
| **POST-3** | **LLM Spend & Token Cost Controls** | Postponed for future. |
| **POST-4** | **Custom Skins on Mobile** | Postponed; Mobile v1 uses a fixed, minimal-effort UI. |
| **POST-5** | **Mobile Background Push Notifications** | Postponed. |
| **POST-6** | **Windows OS Support** | Deferred unless future demand justifies it. |

### Open Research & Design Spikes
| ID | Topic | Scope & Goal |
| :--- | :--- | :--- |
| **RES-1** | **Prompt-Injection & Role Isolation Policy** | Research Bot- vs. Session-kind (`chat` / `task` / `automation`) vs. Role-level taint/permission policies to plug into Core's pre-wired `SEC-U4` control points. |
| **RES-2** | **`nono` Sandbox Evaluation vs. Separate OS User** | Spike `nono` (`crates.io/crates/nono` / `nono-cli`) on macOS (Phase 1) and Linux (Phase 2) wrapping `claude` + `git` while scoping Bot workspaces and blocking `~/.bot-swarm/packages`, `~/.ssh`, `~/.aws`; evaluate ergonomics vs. running agents under a dedicated OS user. |
| **RES-3** | **Mobile Reflection of Custom Logic (Phase 3)** | Determine the simplest way for the fixed no-skin Mobile v1 UI to list/trigger custom plugin catalogs such as Workflows. |
| **RES-4** | **Safe Access to User-Level Secrets from Inside the Sandbox** | Bots run CLIs in full-access mode confined by the kernel sandbox and a maintained deny list (editable in Settings). Research how a sandboxed Bot can *use* SSH keys, API tokens, and CLI credential files without being able to read them (agent-socket forwarding, brokered HTTP credentials, short-lived scoped tokens). See [`plan/10-sandboxed-secret-access.md`](./plan/10-sandboxed-secret-access.md). |
