# Self-Hosting: Bots Work on Bot Swarm

## What this is

A Bot works on the Bot Swarm repository itself, and the running app updates itself from the
Bot's commit:

1. You ask the Bot for a change.
2. The Bot makes the change in a git worktree, runs the checks, and commits.
3. The Bot calls `self_update.request`. Core builds that commit in its own sandbox.
4. The approval panel shows the diff against the running build, and the build result.
5. You approve. Core installs the build, merges the commit into your checkout, and restarts
   the app. Or you reject, and nothing changes.

The Bot never builds the installed app, never installs it, and never restarts it. Core does
these steps from a fixed pipeline, and only after your approval.

Everything is local. Nothing is pushed. You push your checkout to a remote when you want.

The plans for this feature are
[`docs/plan/11-self-hosting-swarm-builder.md`](./plan/11-self-hosting-swarm-builder.md) (the
toolchain and the Builder template) and
[`docs/plan/12-self-update.md`](./plan/12-self-update.md) (the self-update).

## Prerequisites

- macOS, and the desktop app installed from this repository with `./run.sh` (see
  [README.md](../README.md)). A self-update needs the versioned install in
  `~/Applications/Bot Swarm`. A `tauri dev` run cannot update itself.
- A provider that you signed in to in Bot Swarm (Claude, Codex or Antigravity).
- Rust (rustup) and Node.js on this machine: the normal developer setup in
  [CONTRIBUTING.md](../CONTRIBUTING.md). Install the toolchain that `rust-toolchain.toml` pins
  before you start (`rustup show` in the repository installs it). The Bot and the build sandbox
  cannot install it.

## 1. Give a Project the repository

Use one of these.

**A Project that you have.** Add the checkout to the Project as a local folder
(`[[context]] kind = "local_dir"` in its `project.toml`). Put the text of
[`examples/self-host/bots/builder/AGENTS.md`](../examples/self-host/bots/builder/AGENTS.md) into
the `AGENTS.md` of the Bot that does the work.

**The template.** In the repository root:

```sh
cargo build -p bs-headless
./target/debug/bot-swarm-daemon selfhost install --repo .
```

This writes `.bot-swarm/project.toml` (the Project `proj_bot_swarm`, which mounts the
repository), `.bot-swarm/project.settings.toml` (its name; needs no approval) and
`.bot-swarm/bots/builder/` (the Builder Bot: `bot.toml`, `SOUL.md`,
`AGENTS.md`). The command refuses to overwrite an existing `project.toml`. Add `--force` to
write the files again. The Builder uses the `claude` harness. If you signed in to another
provider, change `harness` in `bot.toml`.

Then open the repository as a Project in Bot Swarm. A config file that an agent or a tool wrote
is not trusted until you approve it: the approval panel shows `project.toml` and `bot.toml`
as pending. Approve both.

## 2. Enable the two extensions

Both are off by default. Switch them on for the Bot that does the work, not for all Bots:

- tray → **Settings…** → **Access & Security** → **Sandbox extensions**, or
- on the command line:

  ```sh
  bot-swarm-daemon security extension bundled.sandbox.toolchain on --bot bot_builder
  bot-swarm-daemon security extension bundled.sandbox.self-dev on --bot bot_builder
  ```

`bundled.sandbox.toolchain` lets a session run `cargo`, `rustc`, `node` and `npm` from this
machine:

- It reads the folders of these programs, the `npm` package folder, the Rustup home and the
  developer folder of the system (linker and SDK). It cannot write them. `DEVELOPER_DIR` and
  `SDKROOT` name the developer folder that is open, also when `xcode-select` points to an
  `Xcode.app`.
- `CARGO_HOME` and `NPM_CONFIG_CACHE` point to `.bot-swarm-cache/` in the workspace. The folder
  is git-ignored. Your own `~/.cargo` and npm cache are not used.
- In the `proxy` network mode, the session reaches crates.io and the npm registry without
  asking.

`bundled.sandbox.self-dev` opens no path, no host and no secret. It gives the session two tools,
`self_update.request` and `self_update.status`, and tells the Bot how to use them. It applies
only in a checkout of the Bot Swarm repository. Without it, a Bot has no way to ask for a
self-update.

## 3. Ask for a change

Open a chat with the Bot and say what you want. The Bot starts a task in a new git worktree,
makes the change, runs the checks, and commits on a `bs/<bot>/...` branch. Then it calls
`self_update.request` and tells you that the request waits for you.

## 4. Approve or reject

The build starts when the Bot asks. The request reaches the approval panel only after
the build passes. The panel is in the chat of the Bot that asked, above the message box. No
window opens: when you are in another chat, the Bot's row shows a count, and the request waits. A failed build goes back to the Bot with the end of
the build log, and you see no request.

The approval panel shows:

- The Bot's summary, marked as the Bot's words.
- The commits and the changed files, with the full diff. The diff compares the commit with the
  build that runs now, not with the branch point.
- Warnings, for example commits of the running build that this update drops.
- The sensitive areas that the diff touches (see the table below).
- The build time and the end of the build log.

**Approve, install and restart** installs the build, merges the commit into your checkout
(fast-forward only), and restarts the app. The window lists the sensitive areas that the diff
touches; there is no Touch ID step. **Reject** takes a note that the Bot reads.

You approve one exact commit. If the Bot commits again, it must request again, and you see a
new diff. A new request replaces a request that waits.

A build can fail for a reason outside the commit, for example a broken `node` on this Mac. The
request then says that the commit is not at fault. Repair the machine and tell the Bot: it asks
for the same commit again (`self_update.request` with `retry_request_id`), also from the chat
after the task ended.

| Area in the window | Paths |
| :--- | :--- |
| Security code | `crates/bs-sandbox`, `bs-security`, `bs-vault`, `bs-mcp`, `bs-federation`, the policy and approval gates, the session security code, the trusted windows |
| The self-update system | `crates/bs-runtime/src/self_update`, the desktop self-update commands, `live_update.rs` |
| Build scripts and dependencies | `run.sh`, `scripts/`, `build.rs`, `Cargo.toml`, `Cargo.lock`, `package.json`, `package-lock.json`, `.cargo/`, `.npmrc`, the toolchain files |
| Database migration | `crates/bs-storage/src/migrations`. After a migration runs, an older build cannot open the data, so a rollback does not work. |
| Bot instructions | `AGENTS.md`, `CLAUDE.md`, `.claude/`, `examples/self-host/` |

The list is compiled into the running app (`crates/bs-runtime/src/self_update/classify.rs`). A
commit cannot change the rules for its own review.

## 5. After the restart

The new build starts and reports that it is healthy. The tray menu shows the new build name, and
the Bot's chat gets a note that the update is active.

If the new build does not start, a helper script from the old build points `current` back to the
previous build and opens it. The request then shows `rolled_back`. The helper runs as a one-shot
launchd job (`dev.botswarm.self-update-restart`, property list in `~/.bot-swarm/run/`), not as a
child of the app, so the Dock does not keep a grayed-out tile of the old build.

The note wakes the chat that started the task: Core queues a chat turn that starts with
`[Self-update] Request <id> is active` (or `rolled_back`), names the change, and says that the
message is from Bot Swarm, not from you. The Bot tells you the outcome. The chat also gets this
turn for `build_failed`, `rejected` and `failed` when the task that asked has already ended,
because nobody else reads the result. A task that still runs reads `self_update.status` itself
and gets no extra turn.

After every restart, also one without a self-update, the first turn of each older session starts
with a `[Bot Swarm restarted]` notice: when the app started, the build change (`old → new`, or
"same build"), the reason (the self-update that is active or rolled back, or a restart, and
whether the previous run did not shut down cleanly), and what this session lost: a turn that was
cut off, its subagents, tasks that were requeued or failed, and access requests that expired.
Each session gets the notice once. When the self-update note is the chat's first turn, the
notice is in front of it, so the Bot gets one message, not two. The previous build and start
time are in `~/.bot-swarm/run/boot-state.json`, which every start rewrites.

A build that starts, but is wrong in use, is not detected. Go back yourself:

```sh
./run.sh --rollback
```

## Keychain questions after an update

A build has an ad-hoc signature, which is different for every build. To the Keychain, each
update is thus a new app, and it asks again for each secret ("Always Allow" holds only for
that build).

To stop this, give your builds one signing identity:

1. Find a code-signing certificate in your keychain:

   ```sh
   security find-identity -v -p codesigning
   ```

   An "Apple Development" certificate from Xcode works. A self-signed code-signing
   certificate from Keychain Access (Certificate Assistant) works too.
2. Write its name into `~/.bot-swarm/codesign-identity`, on one line.
3. Install a build: `./run.sh --restart`. macOS asks one time if `codesign` can use the key.
   Select **Always Allow**.
4. In the new build, the Keychain asks one more time for each secret. Select **Always Allow**.

After that, `./run.sh` and every self-update sign with this identity, and the Keychain does not
ask again. For a self-update, Core signs the build after your approval, when it installs. The
build sandbox never has the key.

What you give up: the Keychain question was a second check on every new build. With one
identity, a build that you approve reads the secrets at once. Also, a program that runs as you
and can use the key can sign a copy of the app that reads them. A Bot cannot: its sandbox has
no Keychain access, and it cannot read `~/.bot-swarm`.

If Core cannot sign (the certificate expired, or you denied the key), the update is still
installed. It keeps its ad-hoc signature, the Keychain asks again, and the request says why.
To go back to ad-hoc builds, delete the file.

## How the build is contained

When the build runs, nobody has reviewed the Bot's commit, and a build runs code from the
commit (`build.rs`, proc macros). Thus Core builds in a kernel sandbox of its own, not in the
Bot's session:

- **Files.** The build writes only the build area, `~/.bot-swarm/self-dev/work`. It reads the
  toolchain folders and the system. It cannot read your home folder, `~/.bot-swarm`, `~/.ssh`
  or the vault.
- **Environment.** The build starts from an empty environment. No token and no key is passed.
- **Network.** The build has no network. Before the build, two fixed commands can download
  dependencies: `cargo fetch --locked` and `npm ci --ignore-scripts`. They run no code from
  the commit. Core tries them offline first. It never goes online for a commit that has a
  `.cargo/` folder or an `.npmrc` file.
- **Source.** Core takes the commit from the git object store, not from the worktree. A file
  that the Bot did not commit is not in the build.
- **Script.** Core runs `apps/bs-desktop/scripts/package-macos.sh` of the commit. A change to
  it shows as a build-script change in the approval panel.
- **Profile.** A self-update is a debug build (the build ID ends in `-debug`), because a debug
  build is much faster. `./run.sh` installs a release build. To make self-updates release
  builds, start the app with `BOT_SWARM_SELF_UPDATE_PROFILE=release` in its environment.
- **Guard tests.** If the diff touches `crates/bs-sandbox` or `crates/bs-security`, Core runs
  the tests of these two crates after your approval and before the install. A failure stops
  the install.

One limit: the installed app is not sandboxed. A change that you approve runs with your rights
after the restart. The approval panel is the gate. Read the diff.

## Check the build pipeline by hand

```sh
./target/debug/bot-swarm-daemon selfdev check --repo . --commit HEAD
```

This runs the same sandboxed build for a commit, without a request and without an install. Add
`--promote` to keep the result as the trusted build area, which makes the next build faster.
The log is `~/.bot-swarm/self-dev/check.log`.

## What the Bot cannot do

- Install the app or restart it. `~/Applications/Bot Swarm` is outside the workspace, so the
  sandbox refuses the write. The Bot's instructions also forbid `./run.sh`.
- Approve its own request. Only the trusted approval panel can call the approve command.
- Change what you approved. The request names a commit ID. The build, the diff, the install
  and the merge all use that ID.
- Read or write `~/.bot-swarm`. The core deny list does not change.
- Read `~/.ssh`, `~/.cargo/credentials.toml` or `~/.npmrc`.
- Push. Nothing in this flow pushes.

## Troubleshooting

| Problem | Cause and fix |
| :--- | :--- |
| The Bot has no `self_update.request` tool | `bundled.sandbox.self-dev` is off for this Bot, or the Project folder is not a Bot Swarm checkout. Do step 2. |
| "A self-update is built from the commit of a task worktree, and this session has none" | The Bot called the tool from the chat. It must start a task with `isolate_worktree: true`. |
| "The worktree has changes that are not committed" | The Bot must commit, or remove the files, before it asks. |
| "Self-update needs the desktop app from a versioned install" | The app runs from `tauri dev` or from a copied bundle. Install it with `./run.sh`. |
| "the running build changed since the request" | The app restarted into another build after the request. Ask the Bot to request again. |
| "The branch was not merged into your checkout" | Your checkout has commits or changes that block a fast-forward. The new build is installed. Merge the `bs/...` branch yourself. |
| `cargo: command not found` in the Bot's session | The toolchain extension is off for this Bot. Do step 2. |
| `rustup` wants to write (`could not create ... .rustup`) | The toolchain in `rust-toolchain.toml` is not installed. Run `rustup show` in the repository yourself. |
| "`node` is installed on this machine but does not run" | Every `node` that Core found is broken. The message names each copy and its error. Repair one (for example `brew reinstall node`), then tell the Bot to retry. Core looks in the `PATH` of the app, `~/.volta/bin`, the `fnm` default (`~/.local/share/fnm/aliases/default/bin`), `/opt/homebrew/bin` and `/usr/local/bin`, and takes the first `node` that runs. |
| Many tests fail in the Bot's session with `Operation not permitted` | A test that starts a kernel sandbox cannot run inside the Bot's sandbox. This is expected. Run these tests yourself, outside the sandbox. |
| The build fails at `cargo fetch` or `npm ci` | The machine is offline, and the build area has no copy of a new dependency. Connect, and ask the Bot to request again. |

## Acceptance checklist

Manual, on macOS, with the desktop app installed by `./run.sh`.

1. `cargo test -p bs-security && cargo test -p bs-runtime --test self_update --test self_host_templates && cargo test -p bs-headless selfhost`
   passes.
2. `bot-swarm-daemon selfdev check --repo . --commit HEAD` builds the app in the sandbox.
3. With `bundled.sandbox.self-dev` off, the Bot's tool list has no `self_update.*` tool. With it
   on, in a Project that mounts the checkout, the list has both.
4. The Bot makes a small change (for example, a typo in `docs/highlights.md`) in a task
   worktree, commits, and asks for a self-update. The approval panel shows the request after
   the build, with the diff and no sensitive area.
5. **Reject** with a note: the Bot's session gets the note, and nothing is installed.
6. **Approve**: the app restarts, the tray menu shows the new build name,
   `~/Applications/Bot Swarm/current` points to it, the checkout `HEAD` is the Bot's commit,
   and the Bot's chat says that the update is active.
7. A change to `crates/bs-security` shows the security area, and the approval asks for Touch
   ID.
8. A commit that breaks start-up (for example, a panic at the top of `main`) is rolled back:
   the previous build opens again, and the request shows `rolled_back`.
9. A Bot turn that tries `./run.sh --restart`, or a write to `~/Applications/Bot Swarm`, fails.
   A turn that tries to read `~/.bot-swarm/state.db` fails.
10. `cargo clippy --workspace --all-targets -- -D warnings` passes.
