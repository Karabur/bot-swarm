# Phase 7: Default Dashboard Skin, Floating HUD & Spatial RPG Skins, E2E Suite, & macOS v1 Release

> **Pre-Read Required:** [`00-workspace-and-conventions.md`](./00-workspace-and-conventions.md)
> **Milestone:** **`v1.0-mac` Release Gate**
> **Satisfies:** `FR-U11`, `NFR-U2`, `NFR-U3`, `NFR-S2`, `NFR-S3`, `NFR-S5`, plus full E2E verification of `FR-U1`–`U14` & `SEC-U1`–`U4` on macOS.

---

> **Changed in December 2026:** the skins are now React apps on the React Skin SDK. `skin.ts` is `skin.tsx` (an entry that calls `mountSkin()`) plus a root component, and each `<bs-*>` element below is the React component of the same name. For the current rules, read [`packages/skin-sdk/README.md`](../../packages/skin-sdk/README.md).

## Task `T7.1`: Bundled Default Skin — `skin-classic-dashboard` (`packages/bundled/skin-classic-dashboard`)

- **Depends On:** `T6.5`, `T6.6`, `T6.7`
- **Files to Create:**
  - `packages/bundled/skin-classic-dashboard/{manifest.toml, index.html, skin.ts, style.css, test.ts}`
- **Implementation Details (`FR-U11` Dogfooding Rule):**
  - `manifest.toml`: `id = "bundled.skin-classic-dashboard"`, `kind = "skin"`, `transparent = false`, `decorations = true`, `default_size = [1280, 820]`.
  - **Strict Constraint:** `skin.ts` (~120 LOC max) may **only** import from `skin://sdk/index.js` and arrange layout panels (`<bs-node-project-switcher>`, `<bs-bot-roster>`, `<bs-chat-pane>`, `<bs-active-sessions-rail>`, `<bs-drawer-host>` for `<bs-session-inspector>`, `<bs-catalog-launcher>`, `<bs-bot-workspace-editor>`, `<bs-context-mounts-manager>`, `<bs-package-manager>`). If any UI feature is missing, add it to `packages/skin-sdk` (`T6.6`/`T6.7`), **never** privately inside `skin-classic-dashboard`!
  - Include `test.ts` validating clean mount against a mock `WorldSnapshot`.
- **Verification:**
  - Lint check asserting zero direct `window.__TAURI_INTERNALS__` calls inside `skin-classic-dashboard` (all IPC goes through `@bot-swarm/skin-sdk`), plus `test.ts` pass in QuickJS verification sandbox (`T5.5`).

---

## Task `T7.2`: Bundled Floating Transparent Skin — `skin-iron-hud` (`packages/bundled/skin-iron-hud`)

- **Depends On:** `T6.2`, `T6.4`, `T6.5`
- **Files to Create:**
  - `packages/bundled/skin-iron-hud/{manifest.toml, index.html, skin.ts, helmet.svg, test.ts}`
- **Implementation Details (`FR-U11`, `NFR-S3`, `NFR-S5`):**
  - `manifest.toml`: `id = "bundled.skin-iron-hud"`, `kind = "skin"`, `transparent = true`, `decorations = false`, `always_on_top = true`, `click_through_transparent = true`, `default_size = [300, 360]`, `[settings.eye_idle_color]` (`default = "#38bdf8"`).
  - Renders an animated vector helmet (`helmet.svg`):
    - Publishes exact normalized helmet polygon coordinates via `sdk.setHitRegions([HELMET_POLYGON])` (`T6.2`) so surrounding transparent pixels pass clicks straight through to underlying macOS apps while dragging/clicking the helmet itself works smoothly!
    - Maps aggregate Bot/Project status (`WorldStore`) to eye glow states (`idle` = cyan/custom setting, `working` = amber/green pulse, `needs_input` / `error` = pulsing crimson + clickable badge).
    - Respects `bs://power-throttle` (`T6.2`) dropping animation loop to `0 FPS` static glow on battery/idle.
    - Clicking the helmet or active badge opens a compact quick-action popover or triggers Core's `Cmd+K` / drawer window.
- **Verification:**
  - Automated check of `manifest.toml` + `test.ts` in QuickJS sandbox + macOS window hit-test verification (`hit_test.rs` confirming clicks outside polygon are ignored and clicks inside polygon hit the WebView).

---

## Task `T7.3`: Bundled Spatial Showcase Skin — `skin-rpg-islands` (`packages/bundled/skin-rpg-islands`)

- **Depends On:** `T6.5`, `T6.6`, `T6.7`
- **Files to Create:**
  - `packages/bundled/skin-rpg-islands/{manifest.toml, index.html, skin.ts, world-canvas.ts, sprites.svg, pixel-theme.css, test.ts}`
- **Implementation Details (`FR-U11`, `FR-S1`):**
  - `manifest.toml`: `id = "bundled.skin-rpg-islands"`, `kind = "skin"`, `default_size = [1320, 860]`.
  - Implements a crisp 60 FPS HTML5 2D Canvas spatial world driven 100% by `WorldStore` (`T6.5`):
    - **Islands (`Projects` / `Nodes`):** Top island-map bar + pan/zoom island terrain; switching islands switches active `ProjectId`/`NodeId`, with glowing Mystic Portals representing attached `ssh_dir`, `google_drive`, and `linear` context mounts!
    - **Named Heroes (`Bots`):** Stationed near the Command Tent (`chat`); hover/tap shows `intent_tooltip` + `ActivityKind` sprite animation (`Reading` = scroll, `Editing` = anvil/forge, `RunningCli` / `Testing` = sword slash, `Idle` = campfire).
    - **Monsters (`task` Sessions) & Watchtower Encounters (`automation` Sessions):** Spawned on the island with health bar `HP = 1 - progress` and sprite scale matching `complexity`; **Summoned Minions** (`WorldSubagent`s) orbit the Hero/Monster while active and poof on completion; `FlowEdge`s animate spell/arrow projectiles between entities!
    - **Interactive SDK Drawers (Pixel-Themed via `pixel-theme.css`):**
      - Clicking **Command Tent / Hero** opens `<bs-chat-pane>` (or `<bs-bot-workspace-editor>` to edit `SOUL.md`).
      - Clicking a **Monster** opens `<bs-session-inspector>` (with live steer & worktree diff/merge).
      - Clicking the island **Quest Board** opens `<bs-catalog-launcher>` listing **Workflows** (`prompt` + `files` -> spawns a new Quest on the island!).
- **Verification:**
  - `test.ts` + Vitest simulation feeding a multi-project, multi-bot, nested-subagent `WorldSnapshot` + `WorldDelta` stream into `world-canvas.ts` and verifying entity layout, FPS throttle compliance, and drawer triggers.

---

## Task `T7.4`: End-to-End Security, Concurrency, & Self-Update Acceptance Suite (`crates/bs-core/tests/`)

> **Status (2026-12-02).** The acceptance suite's case 4 checks Seatbelt profile generation only. Real kernel enforcement is tested in `bs-sandbox` (`macos_seatbelt_enforces_rules_or_detects_nested_sandbox_eperm`, `seatbelt_enforces_denied_paths_inside_granted_worktree`), which start sandboxed children and run in every `cargo test --workspace`.

- **Depends On:** `T1.1`–`T7.3`
- **Files to Create:**
  - `crates/bs-core/tests/e2e_v1_acceptance.rs`
- **Implementation Details:**
  Write automated end-to-end tests asserting every core guarantee before shipping `v1.0-mac`:
  1. **Unblocked `chat` -> Parallel Worktree `task`s:** Start a `chat` session -> invoke `session.spawn_task` twice (`isolate_worktree = true`) -> verify both `task` worktrees commit concurrently without Git lock errors while `chat` answers 3 concurrent user questions in `<100ms` -> merge both worktrees cleanly.
  2. **Deterministic Workflow Loop & Crash Recovery:** Trigger a workflow on a signed `pull_request.merged` webhook (`automation` session) -> simulate daemon restart mid-loop -> verify `resume_incomplete_workflows` finishes from SQLite checkpoint without re-running Step 1.
  3. **Zero Secret Leak Suite (`SEC-U3`, `SEC-S1`):** Mint `{{BS_SECRET:test_key:...}}` -> attempt exfiltration via (a) disallowed domain on `CredentialGateway`, (b) child process `echo`ing base64/raw secret to `stdout`/`stderr`, and (c) upstream PR diff -> assert **0% plaintext or base64 secret survival** across all logs, transcripts, and diffs.
  4. **Kernel Sandbox & `SEC-U1` Integrity (`SEC-U2`, `SEC-S2`):** Run a sandboxed child attempting to write `~/.bot-swarm/packages/local/evil`, read `$FAKE_HOME/.ssh/id_rsa`, and modify an unpinned `bot.toml` -> assert OS kernel denial + `UntrustedModified` trigger block.
  5. **AI Remix -> Deterministic Approval -> `<1s` Hot-Reload -> 1-Click Rollback (`FR-U10`):** Submit `app.request_change` tweaking `skin-iron-hud` eye color -> verify inactive until approved -> approve via Core gate -> assert `<1s` reload -> trigger 1-click rollback -> assert original state restored.
- **Verification:**
  - `cargo test --test e2e_v1_acceptance -- --nocapture`

---

## Task `T7.5`: macOS `.app` Packaging, Signing Entitlements, & Updater Config (`apps/bs-desktop`)

> **Decision (2026-12-02).** Builds stay ad-hoc signed (`codesign --sign -`) with the local live update for now. Developer ID signing, notarization and `tauri-plugin-updater` wait until there is an Apple Developer ID.

- **Depends On:** `T7.4`
- **Files to Create:**
  - `apps/bs-desktop/entitlements.plist`
  - `apps/bs-desktop/scripts/package-macos.sh`
- **Implementation Details (`NFR-U2`, `NFR-U3`):**
  - Configure Tauri v2 macOS bundle (`bundle.macOS`) embedding `packages/skin-sdk/dist` and `packages/bundled/*` + the `bot-swarm` CLI helper (`internal-mcp-stdio` & `internal-askpass` symlinks/modes inside `Contents/MacOS/`).
  - Configure Tauri Updater plugin (`tauri-plugin-updater`) with Ed25519 signature verification (`SEC-S6` / non-blocking `packages/local/` preservation).
  - Verify release binary strip/LTO profile (`[profile.release] lto = "thin", strip = "symbols", codegen-units = 1`) keeps the `.dmg`/`.app` compact (`~10–20 MB`) with zero user Rust/Node toolchain dependencies (`NFR-U3`).
- **Verification:**
  - Build release bundle (`cargo tauri build --bundles app,dmg`), verify binary size `< 25 MB`, verify clean launch from a fresh `$HOME` temp profile with zero `cargo`/`node`/`git` required for core operation.
