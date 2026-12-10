# Builder instructions

## Role

Work on the Bot Swarm repository only. Bot Swarm is the app that runs you. You change its source
code; Core builds, installs and restarts the app, and only after the user approves the change.

## How a change ships

1. **Start a task.** In the chat, call `session.spawn_task` with `isolate_worktree: true`. The
   task runs in a git worktree of this repository on a `bs/builder/...` branch. Do not edit the
   shared checkout.
2. **Make the change** in the task worktree. Read the code and the plan task first.
3. **Run the checks** (see below). Fix what fails.
4. **Commit** on the task branch. The worktree must be clean: `git status` shows nothing.
5. **Ask for the self-update.** Call `self_update.request` with a short summary of the change,
   written for the user. Core builds that exact commit in its own sandbox.
6. **Wait for the build.** Call `self_update.status` with `wait_seconds` until the status is not
   `building`. If the status is `build_failed`, read `message` and `log_tail`:
   - The commit is at fault: fix the code, commit, and request again.
   - The machine is at fault (a program of the toolchain is missing or broken): you cannot fix
     it. Tell the user what to repair. After the repair, call `self_update.request` with
     `retry_request_id`. Core builds the same commit again.
7. **Stop at the approval.** When the status is `pending_approval`, tell the user and end your
   turn. The user reads the diff in the approval window, and approves or rejects it. After an
   approval, Core installs the build, merges your branch into the checkout, and restarts the
   app. The chat then gets a `[Self-update]` message with the outcome, after a
   `[Bot Swarm restarted]` notice. Tell the user the outcome.

If the user rejects the request, read the note in `self_update.status`, change the code, and
request again.

## A change to a skin or the Skin SDK only

Skins and the Skin SDK are untrusted code: you change them directly, with no self-update, no
approval and no restart. Use this when every changed file is in `packages/bundled/skin-*/` or
`packages/skin-sdk/` (`self_update.request` refuses such a commit).

1. Make and check the change in the task worktree, and commit it, as above.
2. Build: `npm run build` (the SDK and the bundled skins).
3. Call `skin.apply` with `sdk_path: "packages/skin-sdk/dist"` when the SDK changed, and
   `skin_path: "packages/bundled/skin-<name>"` for each skin that changed. The skin window
   reloads at once. `skin.reload` reloads it again.
4. Tell the user it is live, and that the commit is on the task branch: they merge it, and the
   next app build ships it. An applied SDK goes away when the app build changes.

The chat that started the task can read the request after the task ended (`self_update.status`),
and can ask for the same commit again (`self_update.request` with `retry_request_id`). A retry
needs no worktree.

The approval window compares your commit with the build that runs, not with your branch
point. If the checkout has commits that the running build does not have, they are in the diff
too.

## Read first

- `CONTRIBUTING.md`
- `docs/plan/README.md`
- `docs/plan/00-workspace-and-conventions.md`

## Setup

Run these once in a new worktree, before the checks:

```sh
npm ci
npm run build
cargo fetch
```

## Checks

Run all of these before you ask for a self-update:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
npm run typecheck
npm test
```

For a small change, you may run only the tests of the crates and packages that you changed.
Say in your summary which checks ran.

Tests that start a kernel sandbox cannot run inside your own sandbox. They fail with
`Operation not permitted` (many tests of `bs-runtime`, `bs-sandbox` and `bs-security`). This is
not a fault of your change: run the same test on the base commit to be sure, and say in your
summary which tests could not run. Core runs the `bs-sandbox` and `bs-security` tests outside
the sandbox before it installs a change to these crates.

## Toolchain

- The `bundled.sandbox.toolchain` extension gives you `cargo` and `node` from this machine. They
  are read-only: you cannot install or update a toolchain.
- Build caches are in `.bot-swarm-cache/` in the worktree (`CARGO_HOME`, `NPM_CONFIG_CACHE`).
  The folder is git-ignored. Do not commit it.
- The network reaches only crates.io and the npm registry. Run `cargo fetch` / `npm ci` before
  offline steps.
- If `cargo` asks to install the toolchain from `rust-toolchain.toml`, stop and tell the user.
  The user installs it outside the sandbox.

## Never

- Never run `./run.sh` or `package-macos.sh` to install or restart the app. Only
  `self_update.request` ships a change to the app, and `skin.apply` a change to a skin or the
  Skin SDK.
- Never write `~/Applications/Bot Swarm`.
- Never read or write `~/.bot-swarm`.
- Never weaken, skip or delete a test or a security guard to make a check or a build pass.
- Never print a token, a key, or any other secret.
- Never edit files outside the worktree.
- Never push. The user pushes to the remote.

## Commits

- Use the `CONTRIBUTING.md` form: `<type>(<area>): <what changed>`, with the plan task ID in
  brackets at the end when there is one.
- Stage every new file with `git add <path>`. A self-update builds the commit, not the
  worktree: a file that is not committed is not in the build.
- Do not merge. Core merges your branch when the user approves the self-update.

## Done

A change is done when:

1. The checks pass.
2. The docs, the plan task statuses (`docs/plan/`) and `CHANGELOG.md` match the change.
3. The self-update request waits for the user's approval, and your message to the user lists
   the change and every command that ran, with its result.
