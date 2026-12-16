# Contributing

Thank you for your help. This file tells you how to build, test and submit a change.

## Before you start

- For a security bug, do not open an issue. Read [SECURITY.md](./SECURITY.md).
- For a large change, open an issue first and describe the change.
- Read [`docs/plan/README.md`](./docs/plan/README.md). It gives the task list, the status of each phase and the conventions in [`docs/plan/00-workspace-and-conventions.md`](./docs/plan/00-workspace-and-conventions.md).

## Set up

You need:

- Rust through `rustup`. `rust-toolchain.toml` pins the version, `rustfmt` and `clippy`. Run `rustup toolchain install` in the repository.
- Node.js 22 or newer, and npm. `.nvmrc` holds the version that CI uses (`nvm use` or `fnm use` reads it).
- macOS 13 or later for the desktop app (`apps/bs-desktop`). On Linux, you can build and test the core crates and the headless daemon.
- Linux tests of the sandbox need `bubblewrap` and unprivileged user namespaces.

Then install the JavaScript packages and build them once. The desktop crate bundles `packages/skin-sdk/dist`, so build the TypeScript before any `cargo` command that compiles `bs-desktop`:

```sh
npm ci
npm run build
```

## Build and test

CI runs these commands. Run them before you submit a change.

On macOS (the full workspace):

```sh
npm run build
npm run typecheck
npm test
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

On Linux (the core crates and the headless daemon):

```sh
cargo clippy --locked --all-targets \
  -p bs-proto -p bs-storage -p bs-vault -p bs-sandbox -p bs-security -p bs-mcp \
  -p bs-harnesses -p bs-plugins -p bs-core -p bs-runtime -p bs-federation -p bs-headless \
  -- -D warnings
BS_REQUIRE_BWRAP_TEST=1 cargo test --locked \
  -p bs-proto -p bs-storage -p bs-vault -p bs-sandbox -p bs-security -p bs-mcp \
  -p bs-harnesses -p bs-plugins -p bs-core -p bs-runtime -p bs-federation -p bs-headless
```

To build the desktop and mobile shells on Linux, install the Tauri dependencies first (`libwebkit2gtk-4.1-dev`, `libgtk-3-dev`, `libayatana-appindicator3-dev`, `librsvg2-dev`, `libxdo-dev`; see the `linux-desktop` job in `.github/workflows/ci.yml`). Then run `npm ci`, `npm run build` and `cargo build -p bs-desktop -p bs-mobile`. CI runs this job, but it does not block yet.

To test one crate, use `cargo test -p <crate>`.

To check dependencies (licenses, advisories, sources), install `cargo-deny` and run:

```sh
cargo deny check
npm audit --audit-level=high
```

To run the app on macOS, use `./run.sh`. See the [README](./README.md#build-and-run-macos).

## Rules for code

- Production code must not panic. `clippy::unwrap_used` is `deny` in the workspace. Tests can use `unwrap()` and `expect()`.
- Format Rust code with `cargo fmt --all`. `rustfmt.toml` holds the settings. `.editorconfig` sets indentation and line endings for other files.
- Clippy must pass with `-D warnings`.
- Add a test for each bug fix where you can. Put a regression test next to the code it covers, or in the crate's `tests/` folder.
- Do not commit generated build output, `target/`, `node_modules/` or secrets.
- A change to a security guard (sandbox, vault, gateway, approvals, plugin limits, federation roles) needs a test that shows the guard refuses the bad case.
- Follow the [UX rules](./docs/ux-rules.md) for every screen. Keep work in its context, make the main task easy to complete and use the [visual review checklist](./docs/ux-rules.md#implement-and-review) before submitting UI changes.

## Commit messages

Use this form:

```text
<type>(<area>): <what changed>
```

- `<type>` is one of `feat`, `fix`, `test`, `docs`, `refactor`, `ci`, `chore`.
- `<area>` is the crate or app without the `bs-` prefix, for example `core`, `runtime`, `vault`, `sandbox`, `desktop`, `skin-sdk`, `headless`. Use a comma list for more than one area: `fix(core,runtime): ...`.
- Write the subject in plain words, in the present tense. Say what the change does, not how.
- If the change closes a review finding or a plan task, put its ID at the end in brackets, for example `(review-3 R14)` or `(T8.2)`.
- In the body, explain why, and say what is not done yet.

Examples from the history:

```text
fix(core): timer slots are claimed, dispatched, then advanced (review-3 R14)
feat(security): package sandbox extensions with a ceiling, a script form and a ceiling delta
test(sandbox,vault): cover nono profile checks, live bwrap, KDF header bounds (review-3 S-TESTS)
```

## Pull requests

- Keep one topic per pull request. Small pull requests get reviewed faster.
- CI must pass.
- Add a line to the `Unreleased` section of [CHANGELOG.md](./CHANGELOG.md) for a change that users can see.
- Update the docs when you change behavior. If you finish or change a plan task, update its status in [`docs/plan/README.md`](./docs/plan/README.md).

## License

By contributing, you agree that your contribution is licensed under the MIT License or the Apache License 2.0, at the user's option, with no other terms. See [LICENSE-MIT](./LICENSE-MIT) and [LICENSE-APACHE](./LICENSE-APACHE).
