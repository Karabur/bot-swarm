# Bot Swarm

Bot Swarm turns local CLI agents (`claude`, `codex`, `agy`) into a team that you talk to. You don't manage sessions, folders and agents. You talk to Bots, the same way you talk to teammates.

It is a native desktop app for macOS and a headless server for Linux. Both run on your own machines.

## Why Bot Swarm

Local CLI agents are strong, but each one runs a single session in a single folder. The first wave of tools wraps them in a project view: select a repo, start a thread, select the agent, watch it work. That helps, but you are still the dispatcher. You remember which project has which thread, which agent knows what, what waits for your answer and what to start next. With five projects, this bookkeeping becomes your job.

Bot Swarm is the next step after these project wrappers. It hides the CLI agents, sessions and worktrees behind Bots, and it takes the work of managing many projects on itself:

- **Bots are teammates, not sessions.** A Bot has a name, a character (`SOUL.md`), working rules (`AGENTS.md`), memory, and its own identity (git author, keys, tokens). It remembers last week's work.
- **One chat for everything.** You tell Crewmate, the coordinator Bot, what you need. Crewmate knows every Bot, every Project and every running task. It gives work to the right Bot and tells you when something is done or needs you.
- **Work runs in parallel, and the conversation stays free.** A Bot starts a focused `task` from your chat and keeps talking with you. Automations wake Bots on a schedule or on an event, such as a merged pull request or a Slack message.
- **Projects keep their own context.** A Project can combine local folders, repos, SSH hosts, documents and trackers. Bots in a Project keep shared knowledge there, not in private memory.
- **A team that grows itself.** A Bot can create helper Bots when the work needs them, but never with more access than its own.
- **No interruptions.** Work that needs you waits in its own chat, with a badge. Nothing jumps in front of what you are doing.
- **Safe by default.** Every agent turn runs in an OS kernel sandbox. Bots get placeholders instead of real secrets, and they act under their own identity, not yours. See [Highlights](./docs/highlights.md).

## Where it is going

The goal: you work with Bot Swarm as you work with a small team. You say what you need. The team splits the work, does it across your Projects and machines, and comes back with results and questions. You review and decide; you don't dispatch.

The next steps on the way there:

- **One swarm on many machines.** Your laptop, a home server and a cloud VM join over LAN or Tailscale, with no central server.
- **Your team in your pocket.** A mobile app to follow the work and answer questions.
- **Any look you like.** Skins can change the whole interface, from a classic dashboard to a pixel-art world.
- **An app that improves itself.** Bots change the app and its skins, and nothing applies without your approval.
- **Later:** voice, a marketplace, cost controls and Windows.

**Status:** no release yet. The macOS app builds and runs from source, and the headless server and federation between servers work. See the [rollout roadmap](#rollout-roadmap-user-specified) for details.

## Documentation

> **Attribution Convention**
> Throughout these documents, every item is explicitly split between:
> - **User-Specified** — Goals, domain model, requirements, security mandates, rollout phases, and decisions directly stated by you.
> - **AI-Suggested** — Technical protocols, crates, and safety guardrails proposed to satisfy those requirements (open for review or revision).
> - **Postponed / Open Research** — Deferred features (Marketplace, Voice I/O, Cost Controls, Mobile Skins & Push Notifications, Windows) and active spikes (`nono` sandbox evaluation, prompt-injection policies, mobile custom-logic UI).

1. **[Vision & Desired Outcomes](./docs/vision-and-outcomes.md)**
   Core product vision: persistent user-editable Bots (`SOUL.md`, `AGENTS.md`, `memory`) running concurrent typed sessions (**`chat`**, **`task`**, and event-driven **`automation`**) plus recursive ad-hoc Subagents; composable multi-source Project Context (local folders, SSH, Google Drive/Docs, Linear); leaderless LAN/Tailscale node federation; Winamp-level desktop skins built on a shared Skin SDK; built-in deterministic workflows; phased platform rollout; and measurable success criteria.
2. **[Requirements](./docs/requirements.md)**
   Complete functional (`FR-U1`–`U14`, `FR-S1`–`S13`), non-functional (`NFR-U1`–`U4`, `NFR-S1`–`S5`), and security requirements (`SEC-U1`–`U4`, `SEC-S1`–`S5`), plus postponed scope (`POST-1`–`6`) and targeted research spikes (`RES-1`–`3`).
3. **[Suggested Architecture](./docs/architecture.md)**
   Rust-first architecture across macOS, Linux (GUI + Headless syslog daemon), and Mobile (straightforward fixed remote UI); dual API/CLI harness backends; typed session priority pools & `session.spawn_task` context handoffs; `bot.toml` triggers & `project.toml` multi-source context mounts; Semantic World Graph + dogfooded Skin SDK; `nono` sandboxing + `direnv`-style config hash-pinning; and sink-scoped secret substitution.
4. **[Highlights](./docs/highlights.md)**
   The benefits and design decisions worth talking about (zero-trust security, Bots with their own identity, bring your own agent, approved self-evolution, skins, local-first federation), each with a link to the details and an honest-limits list.
5. **[UX Rules](./docs/ux-rules.md)**
   Rules for every screen. The first: one context, no interruptions. Work waits in its own context until the user goes there.
6. **[Complete v1 Implementation Plan](./docs/plan/README.md)**
   Dependency-ordered implementation plan in 10 phase files (`55` tasks in phases 1–9, plus `RES-4` and `T10.0`–`T10.9` in phase 10, across [`docs/plan/`](./docs/plan/)) with locked Cargo/JS workspace conventions, SQLite schemas, IPC/MCP contracts, security invariants, and per-task verification commands engineered for execution by smaller coding models. It has a status for each task.

## Build and run (macOS)

Prerequisites: Rust (rustup; the toolchain is pinned in `rust-toolchain.toml`) and Node.js 22 or newer (`.nvmrc` holds the version that CI uses). `./run.sh` runs `npm ci` if `node_modules` is missing.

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

## Signing in to providers

Bots run agent CLIs (`claude`, `codex`, `agy`) inside the OS kernel sandbox. The sandbox blocks your personal CLI logins (`~/.claude`, `~/.codex`, `~/.gemini`, …) and the macOS Keychain. So Bot Swarm keeps its own credential for each provider and gives only that credential to the sandboxed CLI:

| Provider | Sign-in methods | Where the credential lives | What the CLI gets |
| :--- | :--- | :--- | :--- |
| `claude` | Sign in with Claude (runs `claude setup-token` for you), paste a `claude setup-token` token, or paste an Anthropic API key | Bot Swarm's Keychain items (desktop) or the encrypted vault (headless) | `CLAUDE_CODE_OAUTH_TOKEN` or `ANTHROPIC_API_KEY` (environment, never argv), `CLAUDE_CONFIG_DIR=~/.bot-swarm/providers/claude/config` |
| `codex` | ChatGPT in the browser, ChatGPT device code, or an OpenAI API key | `~/.bot-swarm/providers/codex/home/auth.json` (file storage) | `CODEX_HOME` pointing at that directory |
| `agy` | Google (paste-code sign-in) or a Gemini API key | `~/.bot-swarm/providers/agy/home` (file storage), or the key in the Keychain/vault | `HOME` pointing at that directory, `GEMINI_API_KEY` for a key |
| `anthropic`, `openai`, `gemini` | API key | Keychain/vault under the names `anthropic`, `openai`, `gemini` | Leased to `api:*` harnesses; a Bot must list the name in `allowed_secrets` |

- Sign-in commands run outside the sandbox (they open a browser and receive the OAuth callback), with an app-owned `HOME`/config directory, a 15-minute limit, and redacted output.
- A turn whose provider is not signed in fails with "Sign in to … in Bot Swarm → Providers & Sign-in".
- Credentials of the host environment (`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GEMINI_API_KEY`, …) are removed from the CLI's environment. The injected credential is redacted from the CLI's output.
- CLI harness credentials do not need `allowed_secrets`: the harness in the user-approved, hash-pinned `bot.toml` is the grant. `allowed_secrets` still controls `api:*` keys and other secrets (`SEC-S1`).
- Because turns are headless, `claude` runs with `--permission-mode bypassPermissions` and `agy` with `--dangerously-skip-permissions`. Bot Swarm adds these flags only when the CLI runs inside the kernel sandbox. Without a sandbox, the turn does not run.
- Sign-in and sign-out events go to the audit log (no secrets).

**Desktop.** Open the tray menu, click **Settings…** and select **Providers & Sign-in** in the sidebar. Skins can open the same page (`providers_open_window`), but only this Core window can see status or start a sign-in.

**Headless.** Unseal the vault first. The sign-in runs in your terminal, then the daemon stores the credential in the vault:

```sh
bot-swarm-daemon provider status
bot-swarm-daemon provider login claude                      # claude setup-token flow
bot-swarm-daemon provider login claude --method paste-token
bot-swarm-daemon provider login codex --method device-code
bot-swarm-daemon provider logout claude
```

**Verify Claude end to end (desktop).**

1. Run `./run.sh` (or `./run.sh --restart` if Bot Swarm is running).
2. In the tray menu, click **Settings…**, then select **Providers & Sign-in**.
3. In the **Claude Code (claude)** row, select **Sign in with Claude (subscription)** and click **Sign in**.
4. Sign in in the browser. If the browser shows a code, paste it into the field and click **Submit**.
5. Make sure that the row shows **signed in**.
6. Send a chat message to a Bot whose `bot.toml` has `harness = "claude"` (for example, the sample **Code Reviewer** Bot).
7. Make sure that the Bot replies. If the turn fails with an authentication error, sign in again.

## Model and reasoning level

Each Bot runs one provider (`claude`, `codex`, `agy`, or an API provider), one model and one reasoning level. The chat composer shows them at the bottom right, for example **Fable 5.2 High**.

To change them:

1. Open a direct chat with the Bot.
2. Click the model indicator at the bottom of the composer.
3. Select a provider in the top row. A provider whose CLI is not installed shows no usable models.
4. Select a model. If the model is not in the list, type its name in **Search models…** and select **Use “name”**.
5. Select a level in the **Effort** row below the list (Low, Med, High, XHigh or Max). **Default** lets the CLI decide.

The choice is saved in the Bot's `bot.toml` and applies to the next turn of every session of that Bot:

```toml
harness = "claude"
model = "claude-fable-5-2"   # no key: the CLI's own default model
effort = "high"              # low | medium | high | xhigh | max; no key: the CLI's own default
```

An API Bot (`harness = "api:<provider>/<model>"`) names its model in `harness` and has no reasoning level.

The model lists are a snapshot of what each CLI offered when this version was built. They are in `crates/bs-harnesses/src/models.rs`.

## Images in chat

In the direct chat with a Bot, you can attach images to a message:

1. Paste an image into the message box (for example a screenshot: ⌘⌃⇧4 copies one).
2. A thumbnail shows above the text, and `[image 1]` is put where the cursor is. Refer to the image by that name in your text. **✕** on a thumbnail removes the image and its name.
3. Send. A message can have only images and no text.

Limits: PNG, JPEG, GIF and WebP only; at most 8 images in a message; at most 10 MB each. If the clipboard also holds text (for example a copy from a word processor), the text is pasted.

How the Bot sees the images:

- **`claude` and `agy`:** the prompt lists each image with a path in the session's temporary folder, for example `[image 1] /…/sessions/sess_…/attachments/att_….png (image/png, 123 KB)`. The CLI opens the file with its file-reading tool.
- **`codex`:** the images are attached with `--image`, and the prompt lists their paths too.
- **API Bots** (`api:anthropic/…`, `api:openai/…`, `api:gemini/…`, `api:ollama/…`): the images go to the model as image parts of the message. Later turns get only a note that the message had images.

The transcript shows the images; click one to see it full size. They are stored in `~/.bot-swarm/attachments/<session>/` and deleted when the messages that use them are deleted.

Not in this version: drag and drop of image files, images in group chat, with **Steer**, in a background Task (⌘Enter), and in the mobile app. Images are not sent to paired nodes. The secret scrubber does not look inside images: do not attach a picture of a secret.

## Slash commands in chat

In the direct chat with a Bot, type `/` at the start of the message box. A popup above the box lists the commands; type to filter them by name or description. **↑**/**↓** choose, **Tab** completes the name, **Enter** (or a click) runs the command, **Esc** closes the popup and keeps your text. Hover a command to read its whole description.

A message that starts with a known command runs the command; it is not sent to the Bot. Text that starts with any other `/word` is sent to the Bot as a normal message.

| Command | What it does |
| --- | --- |
| `/new` | Ends this session and starts a new one in the same chat. The Bot starts a fresh conversation: it does not see the earlier messages (its own memory and the project notes stay). A reply that is running is cancelled. Tasks the Bot started before keep running and report back in the new session. Open access requests of the old session expire. The draft, and images in it, are cleared. `/new` again right away keeps the new, empty session. |

Group chat has no commands yet.

## Sandbox and permissions

Bot Swarm runs every CLI agent (`claude`, `codex`, `agy`) inside the OS kernel sandbox (`nono`, or the built-in macOS Seatbelt profile). The sandbox is the guard: inside it, the CLIs run with full access by default, because agent turns cannot answer permission prompts. If no kernel sandbox is available, agent runs fail instead of running unsandboxed.

A deny list keeps paths away from every Bot, even inside a granted project folder or worktree:

- **Built-in entries** (always on): `~/.ssh`, `~/.aws`, `~/.gnupg`, `~/.config/gh`, Bot Swarm's own state in `~/.bot-swarm`, and other Bots' workspaces.
- **Your entries**: start with common personal-data locations (cloud credentials, registry tokens, shell history, keychains, browser profiles, Mail and Messages, `~/Documents`, `~/Desktop`, `~/Downloads`). A project inside a denied folder still works for its own Bot.

To review or edit the list:

- Desktop: tray menu → **Settings…** → **Sandbox**. You can add or remove entries, edit notes, test whether Bots can read a path, and change the default CLI run mode (`full_access` or `cli_default`).
- Headless: `bot-swarm-daemon sandbox list`, `sandbox deny <path> --note "why"`, `sandbox allow <path>`, `sandbox check <path>`, `sandbox mode [full_access|cli_default]`.
- Per Bot: set `cli_mode = "cli_default"` in `bot.toml` to keep that CLI's own permission prompts.

Changes apply to the next agent turn and are recorded in the audit log. See [architecture §5.2](./docs/architecture.md) for details.

### Bot secrets

A Bot secret is an API token or password that a Bot can use without seeing it.

1. Store the secret with the hosts that may receive it:
   - Desktop: tray menu → **Settings…** → **Access & Security** → **Bot secrets**.
   - Headless (vault unsealed): `bot-swarm-daemon secret set stripe --host api.stripe.com`. The command asks for the value with echo off.
2. Add the name to the Bot's `bot.toml`: `allowed_secrets = ["stripe"]`.

In each CLI turn, the Bot gets a placeholder in `$BS_SECRET_STRIPE` and the gateway URL in `$BS_SECRET_GATEWAY`. The Bot sends the request through the gateway with the placeholder in a header or the query string:

```sh
curl -H "Authorization: Bearer $BS_SECRET_STRIPE" "$BS_SECRET_GATEWAY/api.stripe.com/v1/charges"
```

- Bot Swarm puts in the real value only for the hosts you stored. A request to another host gets HTTP 403, and the value is not sent.
- If the answer contains the value, Bot Swarm replaces it with `<REDACTED:…>`.
- The placeholder stops working when the turn ends.
- A placeholder in the request body is not replaced.
- Every stored secret is also removed from agent output, API error text, the audit view and upstream pull-request diffs.
- `sudo` cannot run inside the kernel sandbox, so a Bot cannot use a secret as a `sudo` password.

### Integrations (webhooks and Slack)

An event from GitHub, Slack or Linear can start a Bot's automation. The Bot's `bot.toml` needs a matching trigger:

```toml
[[triggers]]
kind = "integration"
connector = "github"
event = "pull_request.merged"
action = { session_prompt = "Review what was merged" }
```

**Webhooks.** Bot Swarm listens on `127.0.0.1:8787` when you turn webhooks on. Each hook has its own URL, `/webhooks/<connector>/<hook_id>`, and its own signing secret. A request without a valid signature gets HTTP 401, and no Bot sees it. To receive webhooks from the internet, forward to the listener on purpose, for example with `tailscale funnel`.

**Slack Socket Mode.** Bot Swarm connects to Slack itself, so no port must be open. It needs a Slack app-level token (`xapp-…`, scope `connections:write`). No Bot sees the token.

To set them up:

- Desktop: tray menu → **Settings…** → **Access & Security** → **Integrations**.
- Headless (vault unsealed):

  ```sh
  bot-swarm-daemon integration hook add github main-repo   # asks for the signing secret
  bot-swarm-daemon integration webhooks on --port 8787
  bot-swarm-daemon integration slack-token                 # asks for the xapp- token
  bot-swarm-daemon integration slack on
  bot-swarm-daemon integration show
  ```

### Sandbox backend

The OS kernel sandbox is the only guard for agents. If it is not available, agent runs fail; Bot Swarm never runs an agent with a weaker policy.

- macOS: the built-in Seatbelt profile. To use the `nono` CLI instead, set `BOT_SWARM_SANDBOX_BACKEND=nono` before you start Bot Swarm (`nono` must be on `PATH`).
- Linux: `nono` or `bwrap` from `PATH`.

### Run a headless node as a dedicated user

On a server, run the daemon as its own system user. Unix permissions then keep the daemon and every agent it starts out of all other accounts, on top of the kernel sandbox.

Use the hardened systemd unit in [`packaging/linux/`](./packaging/linux/). [`packaging/linux/README.md`](./packaging/linux/README.md) gives the steps: make the `botswarm` user, install the binary and the unit, make the vault, start and unseal.

The service user's `HOME` is `/var/lib/bot-swarm`, and the Bot Swarm home is `/var/lib/bot-swarm/.bot-swarm`. Keep the Bot Swarm home below `HOME`, not equal to it: agents may not read the Bot Swarm home, but they must read their own CLI config in `HOME`.

`bot-swarm-daemon install-service --run-as <user>` writes a simpler unit for the same purpose. See [`apps/bs-headless/README.md`](./apps/bs-headless/README.md).

## Rollout Roadmap (User-Specified)

> **Status (2026-12-03).** This is the plan, not a list of shipped features. No version is released yet. What exists today:
> - **Phase 1 (macOS):** built and runs from source (`./run.sh`). The app has only an ad-hoc signature, so it runs on the Mac that built it. There is no signed release and no remote updater.
> - **Phase 2 (Linux and federation):** the headless daemon and federation between headless nodes are built. The Linux desktop is **not** shipped: its code was never run on a Linux desktop. The macOS desktop app does not join the federation.
> - **Phase 3 (mobile):** a TypeScript remote client in a Tauri shell. Native iOS and Android work is postponed.
>
> Per-task status: [`docs/plan/README.md` §2](./docs/plan/README.md#2-task-status).

1. **Phase 1 — macOS Desktop + Core Foundation:** Native Rust GUI + background daemon, persistent Bots with user-editable workspaces (`SOUL.md`, `AGENTS.md`, `memory`), typed concurrent sessions (`chat` spawning parallel focused `task`s + event-driven `automation`s), recursive ad-hoc subagents, many-to-many group chat, composable Project Context connectors, Default Skin built 100% from the **Skin SDK**, built-in **Deterministic Workflows**, macOS Keychain + host secret placeholders, deterministic Core approval gate, and **`nono`** CLI sandbox spike (with separate-OS-user fallback).
2. **Phase 2 — Linux + Distributed Nodes:** Linux Desktop & UI-less Headless service (syslog/`journald`), leaderless LAN/Tailscale federation, shared `Project ID`s with independent per-node state, and headless vault unlock (remote unlock default + optional `systemd-creds`).
3. **Phase 3 — Mobile Remote Client:** Straightforward, minimal-effort remote UI (no custom skins in v1).
4. **Future / On-Demand:** Windows support (if demand warrants), App Marketplace, Voice I/O, Mobile Push Notifications, and LLM Cost Controls.

## License

Bot Swarm is dual-licensed under the MIT License ([LICENSE-MIT](./LICENSE-MIT)) or the Apache License, Version 2.0 ([LICENSE-APACHE](./LICENSE-APACHE)), at your option. Unless you state otherwise, a contribution that you submit for inclusion in this project is dual-licensed in the same way, with no other terms or conditions.
