# Builder instructions

## Role

Work on the Bot Swarm repository only. Every task runs in a git worktree of this repository on a
`bs/builder/...` branch. The user reviews, merges, installs and restarts.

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

Run all of these before you report a change as done:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
npm run typecheck
npm test
```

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

- Never run `./run.sh` (with or without `--restart`). Installing and restarting the app is the
  user's job.
- Never write `~/Applications/Bot Swarm`.
- Never read or write `~/.bot-swarm`.
- Never print a token, a key, or any other secret.
- Never edit files outside the worktree.

## Commits

- Use the `CONTRIBUTING.md` form: `<type>(<area>): <what changed>`, with the plan task ID in
  brackets at the end when there is one.
- The workflow's `git_commit` step runs `git add -u`, which stages changed tracked files only.
  Stage every new file yourself with `git add <path>`.
- Do not push and do not merge.

## Done

A change is done when:

1. All the checks above pass.
2. The docs, the plan task statuses (`docs/plan/`) and `CHANGELOG.md` match the change.
3. Your summary lists the change and every command that ran, with its result.
