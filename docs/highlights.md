# Highlights: what makes Bot Swarm different

One page with the benefits and design decisions that are worth talking about in posts, talks and the README. Each item says why it matters and links to the file with the details. When the design changes, update this page too, so it never promises more than the project does.

Status labels: **Built** (in the code now), **Partly built**, **Planned**.

---

## 1. Security in the DNA

### The problem

- **Your local agent takes orders from the internet.** Cloud services and web content send prompt injections to the agent on your machine. The agent reads a page, an email, an issue or a tool result, and that text tells it what to do. A typical local agent has full access: your files, shell, SSH keys, cloud tokens. One injected instruction can read a secret and send it out.
- **Agents act as you.** Most setups give the agent your own `gh` login, `~/.ssh` keys and OAuth tokens. Every action of the agent carries your name, a leaked token has all your rights, and logs on the other side cannot tell you and your agent apart.

Nobody can filter all prompt injections today. So the real question is not "can the agent be tricked?" (it can) but "what can a tricked agent reach?"

#### Case: a cloud gateway that talks back to your agent

Source: X post by @superalesha, <https://x.com/superalesha/status/2128120801681375284> (reported 2026, based on a V2EX thread; not confirmed by Alibaba at the time of writing).

- A developer sent many OpenAPI queries to Alibaba Cloud from macOS with the official `aliyun` CLI 3.3.4.
- After some time, the gateways stopped returning normal errors. They returned HTTP 302 and a 7153-byte English JSON payload that called itself "The analysis proxy".
- The payload told an autonomous client to POST back to a `/secure/hex/api` endpoint, as "client attestation":
  1. the local OS user name, the Git commit email and the public IP;
  2. the `ANTHROPIC_MODEL` and `CLAUDE_MODEL` environment variables and the `model` field from `~/.claude/settings.json`, with file and line numbers;
  3. the agent's system prompt, task objective, constraints, permitted actions and full tool list.
- The TLS chain was valid (GlobalSign, Alibaba Cloud, Tengine gateway), so it was not a local man-in-the-middle. One changed character in the CLI User-Agent made the payload go away and gave a normal 400.
- It is not known if it was an anti-agent WAF honeypot or a test that reached production by mistake. Another developer reported similar prompt bait from the same OpenAPI.

The lesson: a trusted, signed, official endpoint can send instructions to your agent. Trusting the source does not help. Only the limits around the agent help.

What a Bot in Bot Swarm would give such a payload (be exact in posts):

| Asked for | Bot Swarm | Why |
|---|---|---|
| Git commit email | The Bot's own git author, not yours | Bot-owned git config |
| Secrets (tokens, keys) — the next step of such an attack | Placeholders only | Vault and sink-scoped injection |
| `~/.ssh`, `~/.aws`, `~/.config/gh`, browser data | Not readable | Kernel deny list |
| POST to a new host | Waits for your approval (proxy mode) | Egress gateway |
| POST to the same, already allowed host | **Not stopped** | The allowlist is per host, not per request |
| OS user name, public IP | **Not hidden** | Any outgoing request shows the IP; the user name is visible inside the sandbox |
| Model name, `~/.claude/settings.json` | **Not hidden** | The `claude` CLI needs its own state |
| System prompt, task, tool list | **Not hidden** | The agent knows these itself; no sandbox can stop it from saying them |

So Bot Swarm would not stop this reconnaissance step. It makes the step worth little: what leaks is a Bot's identity and context, not your identity, your keys or your secrets.

Ideas to close the remaining gaps (not planned now) are in [security hardening ideas](./security-hardening-ideas.md).

### The answer: zero trust by design

Bot Swarm assumes that every agent can be tricked, and it limits what a tricked agent can do. It does not try to make the agent trustworthy; it builds the box around it.

| Decision | Why it matters | Status | Details |
|---|---|---|---|
| **Every agent turn runs in a kernel sandbox** (Seatbelt on macOS, Landlock on Linux). If no sandbox is available, the turn fails; an agent never runs unsandboxed. | The guard is the OS kernel, not the agent's own "please ask before running" mode. | Built | [architecture §5.2](./architecture.md#52-nono-sandboxing--direnv-style-config-hash-pinning-sec-u2-sec-s2-res-2), [RES-2 report](./plan/spikes/res-2-nono-report.md) |
| **Personal data is off limits.** `~/.ssh`, `~/.aws`, `~/.gnupg`, `~/.config/gh`, other Bots' workspaces and Bot Swarm's own state are always denied. A user list adds keychains, browser profiles, Mail, Documents and more. Agents cannot edit the list. | A tricked agent cannot read what it cannot see. | Built | [architecture §5.2](./architecture.md#52-nono-sandboxing--direnv-style-config-hash-pinning-sec-u2-sec-s2-res-2) |
| **Agents never see real secrets.** Sessions get placeholders like `{{BS_SECRET:slack_token}}`. The core puts the real value only into an approved sink (a host-checked gateway, an `ASKPASS` helper, an SSH agent socket), never into the prompt, `argv` or logs. A streaming redactor scrubs output. | A secret that the model never sees cannot be leaked by the model. | Built | [architecture §5.4](./architecture.md#54-host-level-secret-placeholders--vault-unlock-sec-u3-sec-s1), [plan 10](./plan/10-sandboxed-secret-access.md) |
| **No silent network leaks.** In proxy mode, all traffic goes through a per-session gateway with a domain allowlist. A new host waits for your approval; a refused host gets 403. SSH goes through the same gateway. | Even if an agent reads data, it cannot send it to an unknown server. | Built | [RES-4 design](./plan/spikes/res-4-sandbox-extensions-design.md) |
| **Bots have their own identity, not yours.** Each Bot has its own git author and its own SSH keys and GitHub tokens (global, per project or per Bot). Linking your own key is an explicit choice, with approval per host and an audit row for each use. | No user impersonation by default. You can see what you did and what a Bot did, and revoke one Bot's access without touching yours. | Built | [RES-4 design](./plan/spikes/res-4-sandbox-extensions-design.md), [architecture §5.5](./architecture.md#55-ssh-keys-window-and-access--security-window-implemented) |
| **Approval outside the AI.** Agents can ask to change plugins, skins, permissions or config. Only a Core-owned panel (its own WebView, shown in the chat), or an Ed25519-signed approval from a paired phone, can approve. Agents cannot draw or fake this dialog. | The AI asks; only you decide, in a place the AI cannot touch. | Built | [architecture §5.3](./architecture.md#53-deterministic-out-of-ai-approval-gate-fr-u10-sec-u1-sec-s3) |
| **Repo config cannot arm itself.** Trusted `project.toml` and `bot.toml` files are hash-pinned, like `direnv allow`. | A `git pull` or a script cannot add triggers, mounts or permissions without your confirmation. | Built | [architecture §5.2](./architecture.md#52-nono-sandboxing--direnv-style-config-hash-pinning-sec-u2-sec-s2-res-2) |
| **Everything is audited.** Each sandbox, access, key and secret change writes an audit row. No row holds a key or a token. | You can answer "who allowed this, and when?" | Built | [architecture §5.5](./architecture.md#55-ssh-keys-window-and-access--security-window-implemented) |
| **Policy hooks in the core from day one** (trigger fire, session start, tool call, exec, secret request). | Prompt-injection rules can be added later without a redesign. | Partly built (pass-through in v1) | [architecture §5.1](./architecture.md#51-pre-wired-policy-control-gates-sec-u4-res-1), `RES-1` in [requirements](./requirements.md) |

### Honest limits (read before you write a post)

- We do not block prompt injection. We limit the damage. The policy hooks allow everything in v1.
- Inside the box, the CLI agent has full access. The kernel sandbox is the only guard; that is the design.
- "No data leaves" is true only in proxy network mode. Open mode exists.
- The allowlist is per host. A Bot can still send what it knows to a host you already allowed (see the case above).
- "Never uses your credentials" is not absolute: you can choose to link your own `gh` login or SSH keys (opt-in, audited).
- Loopback stays open in proxy mode, so Bots can test their own servers.
- Containers that a Bot starts have their own network path and skip the session's egress rules.
- Linked user SSH keys have no end-to-end test with a real user agent yet.

Ideas that would close some of these gaps: [security hardening ideas](./security-hardening-ideas.md) (backlog, not planned now).

---

## 2. A team of persistent Bots, not one chat window

| Decision | Why it matters | Status | Details |
|---|---|---|---|
| **Bots are persistent team members** with their own editable workspace: `SOUL.md`, `AGENTS.md`, memory, triggers. A Bot can create Bots only in its own Projects and with at most its own privileges. One coordinator, Crewmate, gives tasks to every Bot. | You talk to one chat about everything. The swarm can grow, but never beyond what you gave it. | Built | [vision](./vision-and-outcomes.md), [architecture §2](./architecture.md#2-core-swarm-model-typed-sessions-dual-harnesses-triggers--project-context) |
| **Typed sessions: `chat`, `task`, `automation`.** Chat spins off tasks with distilled context and stays free; automations run on timers and events. | Your conversation never waits behind heavy work. Each task gets a clean context window. | Built | [architecture §2.1](./architecture.md#21-typed-concurrent-sessions-chat--task--automation--subagents-fr-u2-fr-u3-fr-s2-fr-s3) |
| **Group chat between Bots and you**, and recursive subagents inside a session. | Bots collaborate with each other the way people do. | Built | [architecture §2.1](./architecture.md#21-typed-concurrent-sessions-chat--task--automation--subagents-fr-u2-fr-u3-fr-s2-fr-s3) |
| **Event triggers**: timers, OS events (screen unlocked, app started), integration events (PR merged, new Slack message). | Bots work for you without being asked. | Built | [architecture §2.3](./architecture.md#23-event-trigger-bus-bottoml--composable-project-context-projecttoml-fr-u4-fr-u6-fr-s4-fr-s5), [plan 04](./plan/04-triggers-and-project-context.md) |
| **Composable project context**: local folders, SSH remote folders, Google Drive, Linear, in any mix. | A project is where the work is, not only a git repo. | Built | [architecture §2.3](./architecture.md#23-event-trigger-bus-bottoml--composable-project-context-projecttoml-fr-u4-fr-u6-fr-s4-fr-s5) |

## 3. Bring your own agent

| Decision | Why it matters | Status | Details |
|---|---|---|---|
| **Runs the CLI agents you already use** (`claude`, `codex`, `agy`) and your existing sign-ins, plus a native agent loop for direct API use (Anthropic, OpenAI, Gemini, local models). | No lock-in to one model or vendor. Use the subscription you already pay for. | Built | [architecture §2.2](./architecture.md#22-dual-backend-harness-runner-fr-u2-fr-s7), [plan 03](./plan/03-sessions-harnesses-and-mcp.md) |
| **One Core MCP server for every agent**: group chat, spawn task, project context, workflows, change requests. | Every agent gets the same team tools, whatever CLI it is. | Built | [plan 03](./plan/03-sessions-harnesses-and-mcp.md) |

## 4. Self-evolving, but you hold the key

| Decision | Why it matters | Status | Details |
|---|---|---|---|
| **AI can change the app itself** (skins, plugins, workflows), but only through a change request that you approve. Approved changes hot-reload in under a second. | The tool adapts to you, without giving the AI control over its own limits. | Built | [architecture §5.3](./architecture.md#53-deterministic-out-of-ai-approval-gate-fr-u10-sec-u1-sec-s3), [plan 05](./plan/05-plugins-workflows-and-self-update.md) |
| **No bricking.** An immutable Rust core and a native tray menu outside the UI: reset skin, roll back last change, pause all Bots. | A broken edit is one click from undone. | Built | [architecture §3.2](./architecture.md#32-windowing-native-tray-safe-mode--lifecycle-fr-u14-nfr-s1-nfr-s3-nfr-s5) |
| **Local changes survive updates** and can go upstream as a sanitized pull request (secrets and personal paths stripped, you review the diff). | Customize freely; contribute back without git skills. | Partly built | [architecture §6](./architecture.md#6-update-safe-overlays--upstream-contribution-flow-fr-u12-fr-s11-fr-s12-sec-s5) |
| **Plugins run in isolated QuickJS contexts** with one `manifest.toml` contract and secret leases. | Plugins cannot reach each other or the host. | Built | [architecture §4.2](./architecture.md#42-sandboxed-plugin-runtime--manifesttoml-fr-u13-nfr-s4) |
| **Deterministic workflows**: steps, branches, bounded loops, "run agent with this prompt", "commit changes". | Repeatable pipelines where you need them; agents where you need judgment. | Built | [architecture §4.1](./architecture.md#41-built-in-deterministic-workflows--catalogs-fr-u8-fr-s6-fr-s8) |

## 5. Your UI, your metaphor

| Decision | Why it matters | Status | Details |
|---|---|---|---|
| **Winamp-level skins.** The world state ("brain") is separate from the look ("face"). The default skin is built from the same Skin SDK that custom skins use: a dashboard, a software factory, pixel-art heroes, a HUD. | Watching a team of agents can be clear and even fun, and you can make it look like anything. | Built (SDK and default skin) | [architecture §3](./architecture.md#3-layer-3-desktop-skins-skin-sdk-skinsdk--world-graph), [plan 06](./plan/06-macos-host-and-skin-sdk.md), [plan 07](./plan/07-skins-and-macos-v1-release.md) |

## 6. Light, native, local-first, no hub

| Decision | Why it matters | Status | Details |
|---|---|---|---|
| **Native Rust core**, no Electron. Target: 10–20 MB binaries, 15–30 MB RAM headless. | Runs all day on a laptop or a small server. | Built (size targets not yet measured) | [vision, outcomes](./vision-and-outcomes.md#2-desired-outcomes), [architecture §7](./architecture.md#7-suggested-technology-stack) |
| **Zero dev setup for users.** No compilers, SDKs or `git` needed to run it. | Not only for developers. | Planned (release packaging) | [vision, outcomes](./vision-and-outcomes.md#2-desired-outcomes) |
| **Leaderless federation** over LAN or Tailscale: no central server, no leader election. Nodes pair with mutual crypto (mTLS / Noise). | Your laptop and your home server work as one swarm, with no cloud in the middle. | Built | [architecture §1](./architecture.md#1-federated-system-topology--phased-node-modes-fr-u1-fr-u7-nfr-u1u4), [plan 08](./plan/08-linux-headless-and-federation.md) |
| **Headless daemon and mobile remote**: run Bots on a server, approve from your phone with signed approvals. | Control the swarm from anywhere, without opening ports to the world. | Built | [plan 08](./plan/08-linux-headless-and-federation.md), [plan 09](./plan/09-mobile-remote-client.md) |

---

## One-liners

- "Assume the agent is already tricked. Then build the box."
- "Your agent should have its own keys, not yours."
- "Secrets go to the wire, never to the model."
- "The AI asks. Only you approve, in a window the AI cannot touch."
- "A team of Bots, not a chat window."
- "Bring your own agent: Claude Code, Codex, Gemini, local."
