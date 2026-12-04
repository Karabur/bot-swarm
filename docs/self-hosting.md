# Self-Hosting: Bots Work on Bot Swarm

## What this is

A Builder Bot works on the Bot Swarm repository itself. It reads the code, edits it, builds it,
runs the checks, and hands back a commit on a `bs/builder/...` branch. You review the branch,
merge it, and restart the app.

The Bot does **not** replace the running app. Installing a build and restarting stay with you.

The plan for this feature is [`docs/plan/11-self-hosting-swarm-builder.md`](./plan/11-self-hosting-swarm-builder.md).

## Prerequisites

- The macOS desktop app, built from this repository (`./run.sh`, see [README.md](../README.md)).
- A provider that you signed in to in Bot Swarm (Claude, Codex or Antigravity).
- Rust (rustup) and Node.js on this machine: the normal developer setup in
  [CONTRIBUTING.md](../CONTRIBUTING.md). Install the toolchain that `rust-toolchain.toml` pins
  before you start (`rustup show` in the repository installs it). The Bot cannot install it.

## 1. Install the template

In the repository root:

```sh
cargo build -p bs-headless
./target/debug/bot-swarm-daemon selfhost install --repo .
```

This writes:

- `.bot-swarm/project.toml`: the Project `proj_bot_swarm`, which mounts the repository.
- `.bot-swarm/bots/builder/`: the Builder Bot (`bot.toml`, `SOUL.md`, `AGENTS.md`).
- `.bot-swarm/workflows/`: `swarm-implement.yaml` and `swarm-build.yaml`.

The command refuses to overwrite an existing `project.toml`. Add `--force` to write the
template files again. The source of the template is [`examples/self-host/`](../examples/self-host).

The Builder uses the `claude` harness. If you signed in to another provider, change `harness`
in `.bot-swarm/bots/builder/bot.toml` (for example `codex`) before the next step.

## 2. Trust the configs

Open the repository as a Project in Bot Swarm. A config file that an agent or a tool wrote is
not trusted until you approve it. The approval window shows `project.toml` and `bot.toml` as
pending. Approve both. The Builder then appears in the Project.

## 3. Enable the toolchain

The `bundled.sandbox.toolchain` extension is off by default. Switch it on for the Builder Bot
only:

- tray → **Settings…** → **Access & Security** → **Sandbox extensions** → `bundled.sandbox.toolchain` → on for
  the Builder Bot, or
- `bot-swarm-daemon security extension bundled.sandbox.toolchain on --bot bot_builder`

With it on, a Builder session can run `cargo`, `rustc`, `node` and `npm` from this machine:

- It reads the folders of these programs, the `npm` package folder and the Rustup home. It
  cannot write them.
- `CARGO_HOME` and `NPM_CONFIG_CACHE` point to `.bot-swarm-cache/` in the workspace. The folder
  is git-ignored. Your own `~/.cargo` and npm cache are not used.
- In the `proxy` network mode, the session reaches crates.io and the npm registry without
  asking.

## 4. Ask the Builder

Open a chat with the Builder and say:

> Run the swarm-implement workflow with task: \<your change\>

`workflow.run` works from the Bot's `chat` session. The run starts a task session in a new git
worktree. The workflow prepares the worktree, implements and checks the change, reviews the
diff, and then waits for your approval.

To build the desktop app in a worktree without changing code, ask for the `swarm-build`
workflow instead.

## 5. Review, merge, restart

1. Read the summary and the review in the approval request. Approve to commit, or deny to stop.
2. The run commits on a `bs/builder/...` branch, with the subject `self-host: <task>`.
3. Review the commit:

   ```sh
   git log -1 --stat <branch>
   git diff main...<branch>
   ```

4. Merge the branch.
5. Run `./run.sh --restart`. The tray menu shows the new build name.

## What the Bot cannot do

- Install the app or restart it. `~/Applications/Bot Swarm` is outside the workspace, so the
  sandbox refuses the write. The Builder's instructions also forbid `./run.sh`.
- Read or write `~/.bot-swarm`. The core deny list does not change.
- Read `~/.ssh`, `~/.cargo/credentials.toml` or `~/.npmrc`. The extension opens only the
  program folders and the Rustup home.
- Merge or push. It commits on its task branch only.

## Troubleshooting

| Problem | Cause and fix |
| :--- | :--- |
| `cargo: command not found` | The toolchain extension is off for this Bot. Do step 3. Also check that the daemon finds `cargo` (Settings shows the extension as not applicable when it does not). |
| Offline dependency errors (`failed to download`, `ENOTFOUND`) | The build cache in the new worktree is cold. Ask the Builder to run `cargo fetch` and `npm ci` in the chat first. In `proxy` mode, check that the extension is on. |
| `rustup` wants to write (`could not create ... .rustup`) | The toolchain in `rust-toolchain.toml` is not installed. Run `rustup show` in the repository yourself, outside the sandbox. |
| `npm` is missing | Node.js is not installed where the daemon looks (`PATH`, `/opt/homebrew/bin`, `/usr/local/bin`, `~/.volta/bin`, …). Install Node.js 22 or newer, or start the app from a shell that has `node` on its `PATH`. |

## Acceptance checklist

Manual, on macOS, with the desktop app built from this repository.

1. `cargo test -p bs-security && cargo test -p bs-runtime --test self_host_templates && cargo test -p bs-headless selfhost`
   passes.
2. `./target/debug/bot-swarm-daemon selfhost install --repo .` writes
   `.bot-swarm/{project.toml,workflows/,bots/builder/}`.
3. The app lists the repository as a Project; approving the pending configs makes the Builder
   appear. `bot.toml` and `project.toml` are pinned in `state.db`.
4. With `bundled.sandbox.toolchain` off, a Builder turn that runs `cargo --version` fails.
   With it on for the Builder, it prints a version. The extension list shows it as off by
   default on the node.
5. The Builder runs `swarm-implement` with a small task (for example, fix a typo in
   `docs/highlights.md`). It edits, checks, and asks for approval.
6. After approval, `git log --oneline --all --grep="self-host:"` shows one commit on a
   `bs/builder/...` branch, and the worktree is clean.
7. Merging the branch and running `./run.sh --restart` starts the new build. The tray menu shows
   the new build name.
8. A Builder turn that tries `./run.sh --restart` or writing
   `~/Applications/Bot Swarm` fails. A turn that tries to read `~/.bot-swarm/state.db` or
   `~/.cargo/credentials.toml` fails.
9. `cargo clippy --workspace --all-targets -- -D warnings` passes.
