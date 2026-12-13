# Follow-Up Plan: Self-Hosting (Bots Work on Bot Swarm)

> **Pre-Read Required:** [`00-workspace-and-conventions.md`](./00-workspace-and-conventions.md)
> **Milestone:** self-host preview (no release tag)
> **Satisfies:** `FR-U10` (the approval half), `FR-U12`, `SEC-U1`, `SEC-S3`
> **Status (2026-12-03):** `S1.1`–`S1.5` built. All automated exit criteria pass. The manual
> acceptance checklist ([§8](#8-acceptance-checklist)) is not run yet: it needs the desktop app
> and a signed-in provider.
> **Superseded in part (2026-12-08):** [`12-self-update.md`](./12-self-update.md) replaces the
> manual merge, install and restart. The `swarm-implement` and `swarm-build` workflows are
> deleted, and invariants 3 and 5 of [§3](#3-security-invariants) changed: Core installs and
> merges after the user approves the commit. The task texts below are the record of what was
> built on 2026-12-03.

This plan takes the swarm from "a Bot can change Bot Swarm packages" to "a Bot can change the
Bot Swarm repository": read the code, edit it, build it, run its tests, and hand back a committed
branch that the user reviews and merges.

It does **not** make the running app replace itself. Installing a build and restarting the app
stay with the user. See [§4](#4-not-in-this-milestone).

---

## 1. How to Execute This Plan With a Smaller Model

For every task, pass the model **only two files**:

1. [`00-workspace-and-conventions.md`](./00-workspace-and-conventions.md)
2. This file, with the prompt: *"Implement task `S1.<X>` strictly according to
   `00-workspace-and-conventions.md` and this file. Run every verification command until green."*

Do one task at a time, in order. Do not start a task whose dependencies are not done. After each
task, replace its status line with a short status note (what was built, what differs, what is not
done), in the style of the phase files `01`–`10`.

---

## 2. Where This Starts

These pieces already exist and are used by this plan:

- A Project can mount a local repository (`project.toml`, `[[context]] kind = "local_dir"`), and a
  task can run in an isolated `git worktree` on branch `bs/<bot_slug>/<slug>-<short_sess_id>`
  (`crates/bs-runtime/src/executor.rs`, `crates/bs-sandbox/src/worktree.rs`).
- A Bot's turn runs inside the OS sandbox with the Bot's deny list, and sandbox extensions
  contribute extra paths and environment (`crates/bs-security/src/extensions/`,
  `crates/bs-runtime/src/session_security.rs`).
- The workflow engine runs `agent_prompt`, `exec`, `git_commit`, `condition`, `loop` and
  `human_approval` steps (`crates/bs-plugins/src/workflows/schema.rs`,
  `crates/bs-runtime/src/workflows.rs`).
- The app installs builds into versioned directories and the tray offers **Restart to Update**
  (`run.sh`, `README.md` §Build and run).

The missing piece is toolchain access: the sandbox grants the harness binary's directory, system
toolchains and the workspace, but **not** `~/.rustup` or the `cargo`/`node` directories. A Bot
cannot run `cargo` today. The plan closes that gap in a read-only, opt-in way.

---

## 3. Security Invariants

Every task must keep these true. A test must show each one.

1. **Toolchain access is read-only outside the workspace.** The toolchain extension may read the
   Rustup home and the directories of `cargo`, `rustc`, `node` and `npm`. It never grants
   `~/.cargo` as a whole, `~/.cargo/credentials.toml`, `~/.npmrc`, `~/.ssh`, `~/.aws`,
   `~/.config/gh`, or any path in the core deny list.
2. **Build caches live inside the workspace.** `CARGO_HOME` and `NPM_CONFIG_CACHE` point under
   `<workspace>/.bot-swarm-cache/`, which is git-ignored. No agent writes the user's shared
   package caches.
3. **A Bot never installs or restarts the app.** `~/Applications/Bot Swarm` is outside the
   workspace, so the sandbox refuses writes. `AGENTS.md` also forbids running `./run.sh`.
4. **A Bot never writes `~/.bot-swarm`.** The core deny list stays as it is.
5. **Changes are committed on a `bs/...` branch.** Only the user merges and restarts.
6. **No new MCP tool lets an agent create a Bot or bypass the approval gate** (`FR-U2`,
   `SEC-U1`).

---

## 4. Not in This Milestone

- **Remote self-update.** `T7.5` is partial: no `tauri-plugin-updater`, no update feed, no
  Developer ID signing (`RELEASING.md` §Updates). The swarm cannot replace its own binary until
  that exists.
- **Workflow `exec` steps using sandbox extensions.** `exec` steps get a minimal sandbox
  (`crates/bs-runtime/src/workflows.rs`, `step_sandbox`), not the session's extension plan. This
  plan therefore runs builds and tests inside `agent_prompt` steps. Widening `exec` steps is a
  separate security review (see [§9](#9-deferred-work)).
- **Linux desktop and federation.** The self-host flow targets the macOS desktop app, the only
  fully built host.

---

## 5. Task Overview

| Task | Short name | Depends on | Status |
| :--- | :--- | :--- | :--- |
| `S1.1` | Toolchain sandbox extension | — | Built, differs |
| `S1.2` | Self-host template bundle | `S1.1` | Built, differs |
| `S1.3` | Template validation test | `S1.2` | Built |
| `S1.4` | `selfhost install` CLI | `S1.2` | Built |
| `S1.5` | Runbook, acceptance checklist and CHANGELOG | `S1.1`–`S1.4` | Built, manual checklist open |

Milestone exit criteria:

- `cargo test -p bs-security` covers the toolchain extension.
- `cargo test -p bs-runtime --test self_host_templates` passes.
- `cargo test -p bs-headless selfhost` passes.
- The manual acceptance checklist in [§8](#8-acceptance-checklist) passes on macOS.
- `cargo clippy --workspace --all-targets -- -D warnings` passes.

---

## 6. Tasks

### Task `S1.1`: Toolchain Sandbox Extension (`crates/bs-security`)

> **Status (2026-12-03):** Built, differs. `ToolchainExtension` in
> `crates/bs-security/src/extensions/toolchain.rs`, registered after Docker, off by default.
> Differences: (1) a new contract scope `PathScope::HostBinaryPackageDir` (the parent of
> `HostBinaryDir`) lets the extension read the `npm` package folder (`.../node_modules/npm`),
> because `npm` from nvm/fnm runs `../lib/cli.js` next to its `bin` folder; the grant is made
> only when the folder is really `node_modules/npm`. (2) `PATH` entries and read rules use the
> binary's real folder after symlinks, because the kernel checks `HostBinaryDir` against the
> resolved folder (Homebrew `/opt/homebrew/bin/node` links into the Cellar). (3) The Rustup home
> is opened only when it lies inside the ceiling's `<home>/.rustup`; a `RUSTUP_HOME` elsewhere
> is skipped instead of stopping the session at the ceiling check. (4) `prepare` also adds the
> four registry hosts as network rules, so proxy-mode sessions reach them. (5) The plan's
> `Decision::NotMe` is `Decision::NotMine` in the code. Extra tests:
> `a_rustup_home_outside_the_ceiling_is_not_opened`, `extension_requests_go_to_the_user`. The
> extension-list tests in `bs-desktop` (`access_window`) and `bs-headless` (`security_cmd`)
> now include the new id.

- **Depends On:** none.
- **Files to Create:**
  - `crates/bs-security/src/extensions/toolchain.rs`
- **Files to Modify:**
  - `crates/bs-security/src/extensions/mod.rs` (declare the module, register the extension)
  - `crates/bs-security/src/lib.rs` (re-export the type and id)
- **Implementation Details:**
  1. **Constants and type.**
     - `pub const TOOLCHAIN_EXTENSION_ID: &str = "bundled.sandbox.toolchain";`
     - `pub struct ToolchainExtension { manifest: ExtensionManifest }` with `Default`.
     - `pub fn new() -> Self` and `pub fn with_home(home: Option<PathBuf>) -> Self`. `new()` reads
       `HOME` from the process environment (the same pattern as `DockerExtension`); tests use
       `with_home`.
  2. **Manifest and ceiling.**
     - `id = TOOLCHAIN_EXTENSION_ID`, `version = "1.0.0"`.
     - `description = "Lets the Bot build and test Rust and Node projects with the toolchain installed on this machine."`
     - `default_enabled: false` (it opens host toolchain directories; the user must switch it on).
     - `ceiling.env = ["RUSTUP_HOME", "CARGO_HOME", "NPM_CONFIG_CACHE"]`.
     - `ceiling.fs_read` and `ceiling.path_prepend`:
       `HostBinaryDir("cargo")`, `HostBinaryDir("rustc")`, `HostBinaryDir("node")`,
       `HostBinaryDir("npm")`, and `Absolute(<home>/.rustup)` when `home` is known.
     - `ceiling.net = ["crates.io", "index.crates.io", "static.crates.io", "registry.npmjs.org"]`.
     - No brokers, no secrets, no sockets.
  3. **`detect`.** `Applies` when `find_host_binary("cargo")` or `find_host_binary("node")` is
     `Some`; otherwise `NotApplicable("neither cargo nor node is installed on this machine")`.
  4. **`prepare`.**
     - Let `workspace = host.resolve_path(&ctx.workspace_root)` and
       `cache = workspace.join(".bot-swarm-cache")`.
     - When `cargo` is found:
       - `path_prepend.push(cargo.parent())`.
       - Resolve `rustup = host.host_env("RUSTUP_HOME")` (as `PathBuf`) else
         `host.host_env("HOME") + "/.rustup"`. If `host.is_dir(&rustup)`, push
         `FsRule::read(rustup.clone())` and set `RUSTUP_HOME`.
       - Set `CARGO_HOME = cache.join("cargo")`.
     - When `node` is found: `path_prepend.push(node.parent())` and
       `NPM_CONFIG_CACHE = cache.join("npm")`.
     - Set a `preamble`: "Rust/Node toolchain is read-only. Build caches go to
       `.bot-swarm-cache/`. Network is limited to crates.io and the npm registry. Run
       `cargo fetch` / `npm ci` once before offline steps."
     - Never push a `Write` rule. The workspace is already writable in the base sandbox.
  5. **`decide`.** For `AccessRequest::Extension { extension_id, what }` with this id, return
     `Decision::AskUser { prompt }` that names the extension and `what`. Otherwise `NotMe`.
  6. **Registration.** `extensions::builtin()` adds
     `Arc::new(toolchain::ToolchainExtension::new())` after the Docker extension. `lib.rs`
     re-exports `ToolchainExtension` and `TOOLCHAIN_EXTENSION_ID`.
- **Tests (in `toolchain.rs`):**
  - `detects_a_machine_with_cargo_or_node` and `reports_when_no_toolchain_is_installed`, with a
    fake `ExtensionHost` (model it on the host in `crates/bs-plugins/src/sandbox_ext.rs` tests).
  - `contributes_read_only_toolchain_paths_and_workspace_caches`: build a kernel with
    `SecurityKernel::new(host)`, register the extension, call `plan_session` with
    `is_enabled = true`. Assert:
    - `plan.env["CARGO_HOME"]` and `plan.env["NPM_CONFIG_CACHE"]` start with the workspace path.
    - `plan.env["RUSTUP_HOME"]` is the temp Rustup home.
    - Every `plan.readable` entry contributed by this extension is either the Rustup home or a
      binary directory. No path equals or contains `credentials.toml` or `.npmrc`.
    - A second `plan_session` with `is_enabled = false` has none of those env keys.
  - `the_extension_is_off_by_default`: `manifest.default_enabled` is false, and
    `SecuritySettings::default().extension_enabled(TOOLCHAIN_EXTENSION_ID, false, None, None)`
    is false while an explicit `true` for the Bot wins.
- **Verification:**
  - `cargo test -p bs-security`
  - `cargo clippy -p bs-security --all-targets -- -D warnings`

---

### Task `S1.2`: Self-Host Template Bundle (`examples/self-host`)

> **Status (2026-12-03):** Built, differs. Files in `examples/self-host/`; `.gitignore` has
> `.bot-swarm-cache/`. Differences: there is no `AGENTS.md` at the repository root, so the
> prompts say "Follow your AGENTS.md instructions" (the Builder's `AGENTS.md` is in its system
> context) instead of "Read AGENTS.md". The `implement` prompt also says to `git add` new files,
> and the `review` prompt also reads `git diff --cached`, because staged new files are not in
> `git diff`. `AGENTS.md` adds a Toolchain rule: stop and tell the user when `cargo` wants to
> install the pinned toolchain.

- **Depends On:** `S1.1` (the workflow names the toolchain extension).
- **Files to Create:**
  - `examples/self-host/project.toml` (and `project.settings.toml`, the name, since the 2026-12-13 config split)
  - `examples/self-host/bots/builder/bot.toml`
  - `examples/self-host/bots/builder/SOUL.md`
  - `examples/self-host/bots/builder/AGENTS.md`
  - `examples/self-host/workflows/swarm-implement.yaml`
  - `examples/self-host/workflows/swarm-build.yaml`
- **Files to Modify:**
  - `.gitignore` (add `.bot-swarm-cache/`)
- **Implementation Details:**
  1. `project.toml`:

     ```toml
     project_id = "proj_bot_swarm"
     name = "Bot Swarm"

     [[context]]
     kind = "local_dir"
     path = "."
     label = "bot-swarm repository"
     ```

  2. `bots/builder/bot.toml`:

     ```toml
     name = "Builder"
     role = "Implements, tests, and commits changes in the Bot Swarm repository."
     harness = "claude"
     max_concurrent_sessions = 2
     ```

     The README in `S1.5` tells the user to change `harness` to the provider they signed in to.

  3. `SOUL.md`: a short identity. It must say that the Builder is patient, reads before editing,
     never weakens a test, and reports honestly when it cannot finish.

  4. `AGENTS.md` must contain these sections and exact commands:
     - **Role:** work on the Bot Swarm repository only.
     - **Read first:** `CONTRIBUTING.md`, `docs/plan/README.md`,
       `docs/plan/00-workspace-and-conventions.md`.
     - **Setup:** `npm ci`, `npm run build`, `cargo fetch`.
     - **Checks:** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`,
       `cargo test --workspace`, `npm run typecheck`, `npm test`.
     - **Toolchain:** the extension provides `cargo` and `node` read-only; caches are in
       `.bot-swarm-cache/`; run `cargo fetch` / `npm ci` before offline steps.
     - **Never:** run `./run.sh`, write `~/Applications/Bot Swarm`, read or write `~/.bot-swarm`,
       print a token, or edit files outside the worktree.
     - **Commits:** the `CONTRIBUTING.md` format. Stage new files with `git add` (the workflow's
       `git_commit` step runs `git add -u`).
     - **Done:** all checks pass, docs and plan statuses are updated, and the summary lists the
       commands that ran.

  5. `workflows/swarm-implement.yaml`:

     ```yaml
     id: swarm-implement
     name: Implement a Bot Swarm change
     description: Implements, reviews, and commits one change in the Bot Swarm repository.
     max_loop_iterations: 3
     run_timeout_sec: 21600
     inputs:
       - name: task
         label: Task
         kind: prompt
         required: true
         description: What to change, in plain words.
       - name: full_checks
         label: Run the full workspace checks
         kind: boolean
         default: true
     steps:
       - type: agent_prompt
         id: prepare
         title: Prepare the worktree
         timeout_sec: 3600
         prompt_template: |
           You are the Builder Bot in a git worktree of the Bot Swarm repository.
           Read AGENTS.md first.
           Run `npm ci` and `npm run build` if node_modules or packages/skin-sdk/dist are missing.
           Run `cargo fetch` if the build cache is cold.
           Then restate the task in one sentence.
           Task: {{inputs.task}}
       - type: agent_prompt
         id: implement
         title: Implement and check the change
         idempotent: true
         timeout_sec: 10800
         output_var: summary
         prompt_template: |
           Implement this change in the Bot Swarm repository:
           {{inputs.task}}

           Rules:
           - Follow AGENTS.md and CONTRIBUTING.md.
           - Run `cargo fmt --all`.
           - Run `cargo clippy --workspace --all-targets -- -D warnings`.
           - Run `cargo test --workspace` when full_checks is {{inputs.full_checks}}; otherwise
             run the tests of the crates you touched.
           - Do not weaken, delete, or ignore a test to make it pass.
           - Do not run ./run.sh, do not install or restart the app, and do not touch ~/.bot-swarm.
           - Update docs/plan statuses and CHANGELOG.md when the change warrants it.
           Finish with a short summary of the change and the commands you ran.
       - type: agent_prompt
         id: review
         title: Review the diff
         timeout_sec: 1800
         output_var: review
         prompt_template: |
           Review the uncommitted diff in this worktree (`git diff` and `git status`).
           Look for security regressions, weakened tests, docs that no longer match, and
           style that breaks CONTRIBUTING.md.
           Do not edit files. Put blocking issues first, then nits.
       - type: human_approval
         id: approve
         title: Approve the commit
         prompt_template: |
           The Builder finished this change:
           {{vars.summary}}

           Review:
           {{vars.review}}

           Approve to commit it on the task branch, or deny to stop the run.
       - type: git_commit
         id: commit
         title: Commit the change
         message_template: "self-host: {{inputs.task}}"
         add_all_tracked: true
       - type: agent_prompt
         id: report
         title: Report the branch
         timeout_sec: 600
         prompt_template: |
           The change is committed on the current task branch. Report the branch name
           (`git branch --show-current`), the commit subject, and the commands the user can run
           to review it. Do not push and do not merge.
     ```

  6. `workflows/swarm-build.yaml`:

     ```yaml
     id: swarm-build
     name: Build the Bot Swarm app
     description: Builds the desktop app in this worktree. Installing and restarting stay with the user.
     run_timeout_sec: 7200
     steps:
       - type: agent_prompt
         id: prepare
         title: Prepare dependencies
         timeout_sec: 1800
         prompt_template: |
           Read AGENTS.md. Run `npm ci` and `npm run build` if the JS packages are missing.
           Run `cargo fetch` if the Rust build cache is cold.
       - type: agent_prompt
         id: build
         title: Build the desktop app
         timeout_sec: 3600
         output_var: build_summary
         prompt_template: |
           Build the Bot Swarm desktop app in this worktree:
           1. `npm run build`
           2. `cargo build -p bs-desktop`
           Do not run ./run.sh, do not install the app, and do not restart it.
           Report the result and any warnings in one short paragraph.
       - type: human_approval
         id: hand_off
         title: Hand off to the user
         prompt_template: |
           Build finished: {{vars.build_summary}}
           To install and restart it yourself, run `./run.sh --restart` in a terminal.
           Approve to close this run.
     ```

- **Verification:**
  - `git check-ignore .bot-swarm-cache/cargo` prints the path.
  - `cargo test -p bs-runtime --test self_host_templates` (added by `S1.3`).

---

### Task `S1.3`: Template Validation Test (`crates/bs-runtime/tests`)

> **Status (2026-12-03):** Built. `crates/bs-runtime/tests/self_host_templates.rs` (3 tests).
> It also checks that exactly `swarm-build` and `swarm-implement` exist and that `approve` comes
> before `commit`.

- **Depends On:** `S1.2`.
- **Files to Create:**
  - `crates/bs-runtime/tests/self_host_templates.rs`
- **Implementation Details:**
  1. `fn self_host_dir() -> PathBuf` returns
     `PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples/self-host")`.
  2. `project_and_bots_parse`:
     - Parse `project.toml` with `bs_proto::ProjectManifest`.
     - Assert `project_id == "proj_bot_swarm"`, one `LocalDir` mount with path `.`.
     - Parse `bots/builder/bot.toml` with `bs_proto::BotManifest`.
     - Assert the harness is not empty and `max_concurrent_sessions >= 1`.
  3. `workflows_parse_and_are_unique`:
     - For every `.yaml` in `workflows/`, call `bs_plugins::WorkflowSpec::from_file`.
     - Assert the file stem equals `spec.id`, the input names are unique, and every step id is
       unique (the schema validation already does the last part; assert it is `Ok`).
     - Assert `swarm-implement` has the steps `prepare`, `implement`, `review`, `approve`,
       `commit`, `report`, and that `approve` is a `human_approval`.
  4. `builder_agents_md_names_every_check`:
     - Read `bots/builder/AGENTS.md`.
     - Assert it contains each of: `cargo fmt --all -- --check`,
       `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`,
       `npm run typecheck`, `npm test`, `./run.sh`, `~/.bot-swarm`.
- **Verification:**
  - `cargo test -p bs-runtime --test self_host_templates`

---

### Task `S1.4`: `selfhost install` CLI (`apps/bs-headless`)

> **Status (2026-12-03):** Built. `apps/bs-headless/src/selfhost_cmd.rs`, wired as
> `HeadlessCommand::Selfhost`; `bs-headless` now depends on `toml`. `install` returns the
> canonical repository path, which the success message prints. The bot and project files are
> written through `init_project_workspace` / `init_bot_workspace`, so the installed `bot.toml`
> is the serialized manifest (the comment in the template is not kept).

- **Depends On:** `S1.2`.
- **Files to Create:**
  - `apps/bs-headless/src/selfhost_cmd.rs`
- **Files to Modify:**
  - `apps/bs-headless/src/cli.rs` (command tree and dispatch)
  - `apps/bs-headless/src/main.rs` or `lib.rs` (module declaration, if the CLI lives there)
- **Implementation Details:**
  1. **Command tree.**

     ```text
     bot-swarm-daemon selfhost install [--repo <path>] [--force]
     ```

     `--repo` defaults to `.`. `--force` overwrites existing template files.
  2. **`pub async fn install(repo: &Path, force: bool) -> anyhow::Result<()>`:**
     - Fail when `repo/Cargo.toml` is not a file or `repo/.git` does not exist:
       `"<path> is not a Bot Swarm repository checkout (Cargo.toml and .git are required)"`.
     - `let paths = ProjectPaths::for_repo(repo);`
     - When `paths.project_toml().exists() && !force`, fail with
       `"<path> already exists; pass --force to overwrite"`.
     - Parse the embedded `project.toml` with `bs_proto::ProjectManifest` and call
       `paths.init_project_workspace(&manifest).await`.
     - For each Bot (`builder`): parse the embedded `bot.toml` with `bs_proto::BotManifest`, read
       the embedded `SOUL.md` and `AGENTS.md`, and call
       `init_bot_workspace(&paths.bots_dir().join("builder"), &manifest, &soul, &agents).await`
       unless the directory exists and `!force`.
     - Create `paths.workflows_dir()` and write each embedded workflow
       (`swarm-implement.yaml`, `swarm-build.yaml`) unless it exists and `!force`.
     - Print exactly:
       `Installed the self-host template in <repo>/.bot-swarm. Next: open the repository in Bot Swarm, trust project.toml and bot.toml in the approval window, enable bundled.sandbox.toolchain for Builder, and start a chat.`
  3. **Embedded templates.** Use `include_str!("../../../examples/self-host/project.toml")` and
     the same pattern for every file. Do not duplicate the content in Rust.
  4. **Dispatch.** Add `Selfhost(SelfhostArgs)` to `HeadlessCommand` and call
     `selfhost_cmd::run(args).await` in the dispatch match. Follow the style of
     `package_cmd.rs`.
- **Tests (in `selfhost_cmd.rs`, `#[tokio::test]`):**
  - `install_writes_parseable_templates`: a `tempfile::TempDir` with `Cargo.toml` and `.git/`.
    Run `install`. Assert `project.toml`, `bots/builder/{bot.toml,SOUL.md,AGENTS.md}` and both
    workflows exist and parse with the same parsers as `S1.3`.
  - `install_refuses_to_overwrite_without_force`: run twice; the second run is an error that
    mentions `--force`. Run with `force = true` and it succeeds.
  - `install_rejects_a_directory_that_is_not_a_repository`: no `Cargo.toml`; the error mentions
    `Cargo.toml` and `.git`.
- **Verification:**
  - `cargo test -p bs-headless selfhost`
  - `cargo clippy -p bs-headless --all-targets -- -D warnings`

---

### Task `S1.5`: Runbook, Acceptance Checklist and CHANGELOG

> **Status (2026-12-03):** Built, manual checklist open. `docs/self-hosting.md` and the
> CHANGELOG line exist. Every runbook command resolves (`cargo build -p bs-headless`,
> `bot-swarm-daemon selfhost --help`, `bot-swarm-daemon security extension --help`).
> Checklist results: items 1 and 9 pass (`cargo test -p bs-security`,
> `cargo test -p bs-runtime --test self_host_templates`, `cargo test -p bs-headless selfhost`,
> `cargo clippy --workspace --all-targets -- -D warnings`). Item 2 passes against a scratch
> checkout (not this repository, to keep `.bot-swarm/` out of the tree). Items 3–8 need the
> desktop app and a signed-in provider and are not run.

- **Depends On:** `S1.1`–`S1.4`.
- **Files to Create:**
  - `docs/self-hosting.md`
- **Files to Modify:**
  - `CHANGELOG.md` (one line under `## [Unreleased]`)
- **Implementation Details:**
  1. `docs/self-hosting.md` sections, in this order:
     - **What this is:** bots work on the Bot Swarm repository; they do not replace the running app.
     - **Prerequisites:** macOS desktop app built from this repo, a signed-in provider, Rust and
       Node on the machine (the normal developer setup in `CONTRIBUTING.md`).
     - **1. Install the template:** `cargo build -p bs-headless` then
       `./target/debug/bot-swarm-daemon selfhost install --repo .`
     - **2. Trust the configs:** open the repository as a Project in Bot Swarm; the approval
       window shows `project.toml` and `bot.toml` as pending; approve them.
     - **3. Enable the toolchain:** tray → Settings → Access & Security → Sandbox extensions →
       `bundled.sandbox.toolchain` on for the Builder Bot (or
       `bot-swarm-daemon security extension bundled.sandbox.toolchain on --bot bot_builder`).
     - **4. Ask the Builder:** in the Builder chat, say
       "Run the swarm-implement workflow with task: <your change>". Mention that `workflow.run`
       works from the Bot's `chat` session.
     - **5. Review, merge, restart:** the run commits on `bs/builder/...`; review with
       `git log -1 --stat` and `git diff main...<branch>`; merge; run `./run.sh --restart`.
     - **What the Bot cannot do:** install the app, restart it, write `~/.bot-swarm`, or read
       `~/.ssh` / `~/.cargo/credentials.toml` / `~/.npmrc`.
     - **Troubleshooting:** `cargo: command not found` (toolchain extension off), offline
       dependency errors (run `cargo fetch` in the chat first), `rustup` wants to write
       (install the pinned toolchain outside the sandbox), npm missing (sign in / install Node).
     - **Acceptance checklist:** the same list as [§8](#8-acceptance-checklist).
  2. `CHANGELOG.md`: add
     `- Self-hosting: a Builder Bot can work on the Bot Swarm repository with a read-only toolchain and a workspace build cache. See docs/self-hosting.md.`
- **Verification:**
  - Every command in the runbook resolves (`cargo build -p bs-headless`,
    `./target/debug/bot-swarm-daemon selfhost --help`,
    `bot-swarm-daemon security extension --help`).
  - The checklist in [§8](#8-acceptance-checklist) passes on macOS.

---

## 7. Dependency Order

```mermaid
flowchart LR
    S11["S1.1 Toolchain extension"] --> S12["S1.2 Self-host template"]
    S12 --> S13["S1.3 Template test"]
    S12 --> S14["S1.4 selfhost CLI"]
    S11 --> S15["S1.5 Runbook and CHANGELOG"]
    S13 --> S15
    S14 --> S15
```

---

## 8. Acceptance Checklist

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

Record the results in the status note of `S1.5`.

---

## 9. Deferred Work

- **`S2.1` Workflow `exec` steps receive the session's extension plan.** `step_sandbox` would reuse
  the extension plan's filesystem and environment (never brokers or network), so deterministic
  `cargo test` steps do not need an agent turn. This needs a security review and tests that the
  exec sandbox still has no network and no brokers.
- **`S2.2` Remote signed updater.** Finish `T7.5`: `tauri-plugin-updater`, an Ed25519 key pair, an
  update feed, and Developer ID signing + notarization. After that, an approved change could
  become a new binary without a manual `./run.sh`.
- **`S2.3` Core-change approval request.** Extend `ChangeRequest` beyond packages (a source patch
  target), so a Bin improvement to the Rust core goes through the same trusted approval window as
  a skin change. Today the branch review and merge is the approval.
- **`S2.4` Automatic PR submission.** Use the existing upstream-PR flow (`T5.6`) for the
  `bs/...` branch once a GitHub token is stored.
