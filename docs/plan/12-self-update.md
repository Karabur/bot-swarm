# Follow-Up Plan: Self-Update (the Swarm Ships Its Own Changes)

> **Pre-Read Required:** [`00-workspace-and-conventions.md`](./00-workspace-and-conventions.md)
> **Milestone:** self-host preview (no release tag)
> **Satisfies:** `FR-U10`, `FR-U12`, `SEC-U1`, `SEC-S3`
> **Status (2026-12-08):** `SU.1`–`SU.8` built, macOS only. All automated checks pass. The
> manual acceptance checklist in [`docs/self-hosting.md`](../self-hosting.md) is not run yet:
> it needs the desktop app, a signed-in provider and a real restart.

Plan [`11`](./11-self-hosting-swarm-builder.md) let a Bot change the Bot Swarm repository and
stopped at a commit. The user merged, built, installed and restarted. This plan closes the
loop: the Bot asks, Core builds, the user approves one exact commit, and Core installs it and
restarts the app.

It replaces two parts of plan `11`: the `swarm-implement` and `swarm-build` workflows (deleted),
and invariant 3 and 5 of its §3 (see [§2](#2-security-invariants) below). It also covers the
deferred item `S2.3` (an approval request for a change to the Rust core).

---

## 1. The Flow

```text
Bot (task worktree)        Core                           User
-------------------        ----                           ----
edit, check, commit
self_update.request  --->  record the request
                           diff against the running build
                           build the commit in a sandbox
self_update.status   <---  build_failed (log tail)
fix, commit, request
                           pending_approval          --->  approval panel:
                                                           diff, flags, warnings, log
                           <------------------------------  approve
                           guard tests (if flagged)
                           install, switch `current`
                           ff-merge into the checkout
                           restart helper, exit
                           new build: health marker
                           status active             --->  note in the Bot's chat
```

Everything is local. Nothing in the flow pushes.

A commit that changes only skin code (`packages/bundled/skin-*`, `packages/skin-sdk/`) uses
this flow too. Skins are trusted code (architecture §5.3), and Bots cannot change a skin in any
other way for now.

---

## 2. Security Invariants

Every change to the self-update code must keep these true. A test shows each one.

1. **Off by default.** The `self_update.*` tools exist only in a session where the
   `bundled.sandbox.self-dev` extension is active. The extension is off by default and applies
   only in a checkout of the Bot Swarm repository.
2. **The Bot never runs a dangerous step.** Build, install, merge and restart are Core code with
   fixed arguments. The Bot gives a summary, and nothing else: the repository comes from the
   Project record, the worktree from the session record, and the commit from the worktree
   `HEAD`.
3. **The user approves an exact commit.** The diff, the build, the install and the merge all
   use the commit ID of the request. A new commit needs a new request.
4. **The diff is against the running build.** The base is the commit of the build that runs,
   not the branch point. Commits that the update drops show as a warning.
5. **Only the trusted approval panel approves.** `self_update_resolve` accepts only the
   `main-skin` window, whose skin is trusted code (since 2026-12-13; before, the `core-approval` WebView). A flagged diff is marked in the panel; it needs no Touch ID (removed 2026-12-09:
   the panel is the gate, and the extra prompt added friction, not a boundary).
6. **The sensitive-path rules are in the running app.** A commit cannot change the rules that
   review it.
7. **The build is contained.** Own kernel sandbox, empty environment, no network, writes only
   in `<home>/self-dev/work`, no read of the user's home or of the Bot Swarm home. Source comes
   from the git object store. Core refuses to build when the sandbox backend cannot enforce the
   spec.
8. **Dependency downloads run no commit code.** Only `cargo fetch --locked` and
   `npm ci --ignore-scripts` can use the network, and never for a commit with `.cargo/` or
   `.npmrc`.
9. **A sandbox change passes its own tests before the install.** A diff in `crates/bs-sandbox`
   or `crates/bs-security` makes Core run the tests of both crates after the approval.
10. **A build that does not start is rolled back.** The old build leaves a helper that waits
    for the health marker of the new build and restores the previous build without it.

One limit stays: the installed app is not sandboxed. An approved change runs with the user's
rights. The approval is the gate.

---

## 3. Tasks

| Task | Short name | Status |
| :--- | :--- | :--- |
| `SU.1` | `self-dev` sandbox extension | Built |
| `SU.2` | Request store and sensitive-path rules | Built |
| `SU.3` | Sandboxed build pipeline | Built |
| `SU.4` | Service, Bot tools and `selfdev check` | Built |
| `SU.5` | Install, restart helper and rollback | Built |
| `SU.6` | Approval panel and desktop commands | Built |
| `SU.7` | Builder template, runbook and CHANGELOG | Built, manual checklist open |
| `SU.8` | Outcome callback and restart notice | Built |

### Task `SU.1`: `self-dev` Sandbox Extension (`crates/bs-security`)

> **Status (2026-12-08):** Built. `SelfDevExtension` in
> `crates/bs-security/src/extensions/self_dev.rs` (3 tests). ID `bundled.sandbox.self-dev`, off
> by default, uses `bundled.sandbox.toolchain`, empty ceiling. It contributes a notice and a
> preamble only. `detect` needs `apps/bs-desktop/scripts/package-macos.sh` in the workspace.
> `session_security.rs` tells the service which sessions have it.

### Task `SU.2`: Request Store and Sensitive-Path Rules (`crates/bs-runtime`)

> **Status (2026-12-08):** Built. `self_update/store.rs`: one folder for each request in
> `<home>/self-dev/requests/<id>/` (`request.json`, `diff.patch`, `build.log`), written by
> rename. No table in `state.db`, so no migration. `self_update/classify.rs` (5 tests): the
> areas `security`, `self_update`, `build`, `migration` and `bot_config`.

Statuses: `building`, `build_failed`, `pending_approval`, `rejected`, `superseded`,
`installing`, `installed`, `active`, `failed`, `rolled_back`.

### Task `SU.3`: Sandboxed Build Pipeline (`crates/bs-runtime`)

> **Status (2026-12-08):** Built. `self_update/pipeline.rs` (3 tests, plus the live Seatbelt
> test in `tests/self_update.rs`). A real run of `selfdev check` built commit `e2ca38c` in 65 s,
> including `codesign` inside the sandbox.

- Build area `<home>/self-dev`: `trusted/` (the last approved build tree) and `work/` (the build
  under review). `work/` starts as an APFS clone of `trusted/`, so a build is incremental and
  an unapproved build never changes `trusted/`. An approval promotes `work/` to `trusted/`.
- The source is fetched from the repository into `work/src` and checked out detached.
- The build area has its own Cargo home and npm cache. The user's caches are not read.
- Core takes the first `node` on the search path that runs (`node --version`), and the `npm`
  next to it. A machine can have a broken copy, for example a Homebrew `node` after a library
  upgrade. When Core cannot prepare a build, the message of the request says that the commit
  is not at fault.
- The build runs `apps/bs-desktop/scripts/package-macos.sh --out … --profile … --build-id …`
  of the commit. The default profile is `debug`, because it builds much faster. `./run.sh`
  builds `release` by default. `BOT_SWARM_SELF_UPDATE_PROFILE=release` in the environment of
  the app selects a release build.

### Task `SU.4`: Service, Bot Tools and `selfdev check`

> **Status (2026-12-08):** Built. `SelfUpdateService` in `self_update/mod.rs`, the tools in
> `self_update/tools.rs`, wired in `mcp_backend.rs`. `apps/bs-headless/src/selfdev_cmd.rs` adds
> `bot-swarm-daemon selfdev check [--repo] [--commit] [--release] [--promote]`.

- `self_update.request { summary }`: refuses a session without a task worktree, a dirty
  worktree, an empty diff, and a second request while one builds or installs. A new request
  supersedes requests that wait.
- `self_update.request { retry_request_id }`: builds the commit of an earlier request again
  (`build_failed`, `failed` or `superseded`). It needs no worktree, so the chat that started
  the task can call it after the task ended. A rejected commit is not built again.
- `self_update.status { request_id?, wait_seconds? }`: a request of the session, or of a task
  that the session started, with a `next` hint and the end of the build log.
- Each step writes an audit row (`self_update.*`). The session and its origin chat get a
  session event when the status changes.

### Task `SU.5`: Install, Restart Helper and Rollback

> **Status (2026-12-08):** Built. `self_update/install.rs` (5 tests, which run the real helper
> script against fake apps). The install uses the layout of `./run.sh`:
> `versions/<build id>/Bot Swarm.app` and the `current` link.

- The install refuses when the running build is not the base of the request, or when `current`
  is not the running build.
- The merge into the checkout is fast-forward only. A failure is a note, not an error: the
  build is installed and the user merges.
- The helper waits for the old process, opens the new app, and waits for
  `<home>/run/self-update-healthy` to hold the new build ID (300 s, or 20 s with no process).
  Without it, the helper kills the new app, points `current` back, and opens the previous app.
- The helper is a one-shot launchd job in the user's GUI domain (`bs_runtime::helper_process`),
  not a child of the app. A child keeps the old app's Dock tile, grayed out ("background tasks
  running"), and a click on it started the old build next to the new one. *Restart to Update*
  starts its helper the same way. A copy that finds the home lock taken exits quietly.
- With `<home>/codesign-identity` set, Core signs the approved build with that identity
  before it publishes the bundle (`codesign --force --deep --preserve-metadata=entitlements`).
  The designated requirement then stays the same across builds, so the Keychain does not ask
  again after an update. The build sandbox never has the key. `./run.sh` signs the same way.
  When signing fails, the build keeps its ad-hoc signature and the request has a note.
- At start-up the app writes the marker (`confirm_startup`) and sets the request to `active`, or
  to `rolled_back` when the previous build runs again.

### Task `SU.6`: Approval Panel and Desktop Commands (`apps/bs-desktop`)

> **Status (2026-12-08):** Built. `self_update_commands.rs` (`self_update_list`,
> `self_update_resolve`), a section in `trusted-assets/approval.html`, keys `self-update:<id>`
> in the approval inbox, `tray::exit_for_self_update`. Page tests in
> `tests/approval-page.test.ts`.
>
> **Status (2026-12-09):** The approval window is now the approval panel in the chat of the
> Bot that asked (`approval_inbox.rs`, architecture §5.3). No window opens for a request.
> Since 2026-12-13 the panel is `<ApprovalPanel>` of the Skin SDK, and `self_update_resolve`
> accepts the `main-skin` window (the active skin is trusted code).

### Task `SU.7`: Builder Template, Runbook and CHANGELOG

> **Status (2026-12-08):** Built, manual checklist open. `examples/self-host/bots/builder/AGENTS.md`
> describes the self-update flow. The two workflows are deleted, and `selfhost install` no
> longer writes them. `docs/self-hosting.md` is the runbook and holds the acceptance checklist.

### Task `SU.8`: Outcome Callback and Restart Notice (`crates/bs-core`, `crates/bs-runtime`)

> **Status (2026-12-08):** Built. In the first real run the user approved a self-update, the
> app restarted, and the status became `active`, but the Bot's chat was never told: the
> session event and the live output line do not reach the Bot's next turn.

- **Outcome callback.** `SelfUpdateService::notify` also queues a marked chat turn
  (`[Self-update] Request <id> is <status>: …`, origin `ChatTurnOrigin::SelfUpdate`) in the
  chat that started the task, with `SessionScheduler::deliver_notice_turn`, like a task
  callback. It does so for `active` and `rolled_back`, and for `build_failed`, `rejected` and
  `failed` when the asking session has ended. A task session never gets this turn. The message
  is in the chat history as a `system` event `bot_swarm_notice`, which API harnesses read.
- **Restart notice.** `bs_core::RestartNotices`: the runtime declares the boot before restart
  recovery; recovery records what each session lost (a cut-off turn and its subagents,
  requeued or failed tasks, expired access requests). The first turn of every session created
  before the boot gets a `[Bot Swarm restarted]` notice in front of its turn input (chat turns
  and background turns; not workflow runs), once per session per boot. The turn input, not the
  system preamble, so that `claude --resume` sees it as a message.
- **Boot record.** `<home>/run/boot-state.json` (`bs_runtime::boot_state`): build ID, start
  time, process ID, and the time of a clean shutdown (`shutdown_agents` writes it). No database
  change, so a rollback is not affected. A missing or unreadable file makes the previous build
  unknown. The desktop app names its build with `AgentRuntime::set_build_id`. The restart
  reason comes from the self-update activation record that `confirm_startup` closes later.

---

## 4. Verification

```sh
cargo test -p bs-security self_dev
cargo test -p bs-runtime --lib self_update
cargo test -p bs-runtime --test self_update --test self_host_templates
cargo test -p bs-headless selfhost
npm test --workspace apps/bs-desktop
./target/debug/bot-swarm-daemon selfdev check --repo . --commit HEAD
```

`tests/self_update.rs` covers: the approved flow from request to `active`; reject and supersede;
the refusals; a failed build and its fix; the rollback report; the dropped-commit warnings; the
tool gate; no network for a commit with `.cargo/`; and the live sandbox (write outside, read
outside, home, `.git`, network, inherited secret). The live test skips itself when the test
process is already inside Seatbelt.

---

### First real run (2026-12-08)

The first request from the installed app failed: the app found the Homebrew `node`, which did
not run, before the working `fnm` one. Fixes: the `node` probe above; the `fnm` default folder
on the default search path; `retry_request_id`; `self_update.status` without an ID from the
chat that started the task; and `DEVELOPER_DIR` / `SDKROOT` from the toolchain extension, so
`cargo` links in a Bot session when `xcode-select` points to an `Xcode.app`.

---

## 5. Deferred Work

- **Linux.** The pipeline runs `package-macos.sh` and uses `clonefile`. A headless Linux node
  cannot update itself yet.
- **A check of the new build in use.** The health marker shows that the app started. A build
  that starts, but fails later, needs `./run.sh --rollback`.
- **A data snapshot before a migration.** A flagged migration warns that a rollback does not
  work. Core does not yet take a `state.db` snapshot for the rollback helper to restore.
- **A sandbox for the guard tests.** The `bs-sandbox` and `bs-security` tests run after the
  approval and outside the build sandbox, because a sandbox test cannot run inside Seatbelt.
- **Old requests.** Request folders are small and are not pruned.
- **Sandbox tests in a Bot session.** Tests that start a kernel sandbox fail inside the Bot's
  sandbox (`Operation not permitted`). They do not skip themselves yet.
