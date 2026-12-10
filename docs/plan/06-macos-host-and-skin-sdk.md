# Phase 6: macOS Desktop Host (Tauri v2), `skin://` Protocol, Native Tray, Trusted Core Modals, & Shared Skin SDK

> **Pre-Read Required:** [`00-workspace-and-conventions.md`](./00-workspace-and-conventions.md)
> **Milestone:** `v1.0-mac` (Desktop Shell & Dogfooded Skin SDK)
> **Satisfies:** `FR-U1`, `FR-U10`, `FR-U11`, `FR-U13`, `FR-U14`, `FR-S1`, `FR-S6`, `NFR-S1`–`S5`, `SEC-U1`, `SEC-S3`.

---

## Task `T6.1`: Tauri v2 macOS Daemon App, `skin://` Protocol, & Typed IPC (`apps/bs-desktop`)

- **Depends On:** `T3.1`, `T4.1`–`T4.6`, `T5.1`–`T5.6`
- **Files to Create:**
  - `apps/bs-desktop/{Cargo.toml, tauri.conf.json, build.rs}`
  - `apps/bs-desktop/src/{main.rs, skin_protocol.rs, ipc_commands.rs}`
- **Implementation Details (`FR-U1`, `NFR-S1`, `NFR-S2`):**
  1. **Always-On Tray Daemon Lifecycle:** Intercept `WindowEvent::CloseRequested` on the main skin window (`api.prevent_close()`), destroying/hiding the WebView while `bs-core` continues running in the background (~15–30 MB tray-only RAM per `NFR-S3`), and recreating the WebView in `<150ms` when reopened!
  2. **Custom `skin://` Asset Protocol (`skin_protocol.rs`):**
     - Register `register_asynchronous_uri_scheme_protocol("skin", ...)`:
       - `skin://sdk/<path>` serves compiled `@bot-swarm/skin-sdk` JS/CSS modules from embedded/bundled assets.
       - `skin://active/<path>` resolves against the active skin's directory via the 3-layer `OverlayResolver` (`T5.4`) with path-traversal protection and injects a strict `Content-Security-Policy` (`default-src 'self' skin:; connect-src ipc: http://ipc.localhost; object-src 'none'`).
  3. **Typed Skin IPC Commands (`ipc_commands.rs`):**
     - Expose **only** user/skin operational commands to `skin://active` windows: `world_get_snapshot`, `chat_send_message`, `group_chat_post`, `session_spawn_task`, `session_steer`, `session_cancel`, `worktree_get_diff`, `worktree_merge`, `worktree_discard`, `catalog_list`, `catalog_launch`, `bot_read_workspace`, `bot_save_workspace` *(auto-trusts `bot.toml` hash via `T1.5` when saved by user)*, `project_save_manifest`, `plugin_get_settings`, `plugin_save_settings`, `skin_set_hit_regions`, `package_import_zip`, `package_rollback`, `package_submit_upstream_pr`.
     - **Security Boundary (`SEC-S3`):** `approval_resolve` is **NOT** callable from `skin://active` windows—only from the dedicated `core-approval` WebView label (`T6.4`)!
- **Verification:**
  - `cargo check -p bs-desktop` + integration test verifying `skin://active/index.html` and `skin://sdk/index.js` serve with expected CSP headers, `../../etc/passwd` returns `403`, and `approval_resolve` rejects calls originating from window label `"main-skin"`.

---

## Task `T6.2`: Polygon Click-Through Hit-Testing, Multi-Monitor Clamping, & FPS Throttling (`apps/bs-desktop`)

> **Status (2026-12-02).** Polygon hit-testing and the cursor poller run. The window position of each skin is saved when the window moves (debounced, `~/.bot-swarm/window-positions.json`) and used when the skin window opens again. `bs://power-throttle` follows the power source (trigger host OS events), user idle time (CoreGraphics, 15 FPS after 30 s) and window visibility (0 FPS when the skin window is hidden or minimized; being covered by other windows is not detected). It is sent when the target rate changes, checked every 5 s. There is no `MonitorChanged` handling beyond the scale-factor clamp.

- **Depends On:** `T6.1`
- **Files to Create:**
  - `apps/bs-desktop/src/window_manager.rs`
  - `apps/bs-desktop/src/hit_test.rs`
- **Implementation Details (`FR-U14`, `NFR-S3`, `NFR-S5`):**
  1. **Skin Window Configuration:** When switching skins, apply `manifest.window` (`transparent`, `decorations`, `always_on_top`, `default_size`).
  2. **Polygon / Mask Click-Through (`hit_test.rs`):**
     - Skins with `click_through_transparent = true` call `skin_set_hit_regions(polygons: Vec<Vec<[f32; 2]>>)` whenever layout/pose changes.
     - While `click_through_transparent` is active, run a lightweight native cursor poller (`60 Hz` only when cursor is within 40px of window bounds; `5 Hz` when far away) reading macOS `NSEvent::mouseLocation`, running point-in-polygon (`ray-casting`) against `polygons`, and toggling `window.set_ignore_cursor_events(!is_inside_opaque_region)`—avoiding the classic WebView dead-zone where ignored windows stop receiving `mousemove`!
  3. **Multi-Monitor / DPI Coordinate Clamping (`FR-U14`):**
     - Persist window position per skin; on startup and `MonitorChanged` events, verify at least a `80x80` logical pixel region of the window intersects an active monitor's visible work area—if stranded off-screen (e.g., external monitor unplugged), re-center smoothly onto the primary monitor!
  4. **Battery & Occlusion Throttling (`NFR-S3`):**
     - Emit `bs://power-throttle` (`target_fps = 60 | 15 | 0`) to the active skin based on battery state (`T4.2`), window occlusion (`NSWindowOcclusionState`), and user idle timer.
- **Verification:**
  - Unit tests for ray-casting point-in-polygon hit-testing (concave helmet polygon + holes) and off-screen multi-monitor bounding-box clamping across Retina `scale_factor = 2.0` displays.
  - `cargo test -p bs-desktop`

---

## Task `T6.3`: Native OS System Tray Safe-Mode Menu (`apps/bs-desktop`)

> **Status (2026-12-02).** The tray tooltip and title (`…` working, `!` needs attention, `‖` paused) follow World Graph changes without the WebView. *Quit* asks first when `task` or `automation` sessions run: the first click changes its label to say how many would stop, and a second click within 15 s cancels every running session (3 s limit) and quits. There is no native dialog plugin, so the confirmation is in the menu. The broken-skin smoke test is not automated.

- **Depends On:** `T5.4`, `T6.1`
- **Files to Create:**
  - `apps/bs-desktop/src/tray.rs`
- **Implementation Details (`FR-U14`):**
  - Build native macOS menu-bar tray icon (`tauri::tray::TrayIconBuilder`) updated live from `WorldGraph` aggregate status (`idle` / `working` / `needs_attention` badge) and operating **100% independently of WebView JS**:
    - *Show / Focus Bot Swarm*
    - *Command Palette (`Cmd+Shift+Space`)*
    - *Switch Skin ->* (`Classic Dashboard (Safe Default)`, plus all discovered skins)
    - *Emergency: Rollback Last Local Change* (invokes `snapshots::rollback_latest` + reloads Default Skin)
    - *Pause / Resume All Bots & Triggers* (toggles atomic flag in `T4.1`)
    - *Settings…* (opens the trusted Core Settings window; the Audit Log is one of its pages)
    - *Quit Bot Swarm* (gracefully cancels active sessions or confirms if `task`s are running)
- **Verification:**
  - Smoke test breaking `packages/local/broken-skin/index.html` with syntax garbage -> clicking *Switch Skin -> Classic Dashboard (Safe Default)* and *Rollback Last Local Change* from native tray restores working UI in `<1s`.

---

## Task `T6.4`: Unspoofable Trusted Core Windows (`core-approval://` + TouchID & `Cmd+K` Palette) (`apps/bs-desktop`)

> **Status (2026-12-02).** `Cmd+Shift+Space` opens the trusted Command Palette from any app (`tauri-plugin-global-shortcut`, used from Rust only; no web page can call the plugin). A global `Cmd+K` is not used: it would take that key from every other app. If another app owns the shortcut, registration fails with a log line and the tray item still works. Not verified in a running app yet. TouchID calls `LAContext` in-process through `objc2-local-authentication` (device-owner policy: Touch ID, or the account password), with a 2-minute limit; no Swift toolchain is needed. The prompt itself was not tried in a running app; a test checks the binding without a prompt.

> **Status (2026-12-09): Differs.** No approval window any more. Approvals show in the **approval panel**: the same `core-approval` WebView, in a window without a frame that is a child of the main window and covers a box that the skin reserves (`<ApprovalSlot>`). It shows only the items of the open context, and nothing opens by itself ([UX rule 1](../ux-rules.md#1-one-context-no-interruptions), architecture §5.3). Files: `approval_panel.rs`, `approval_inbox.rs`; `trusted_ui/access_window.rs` is deleted. The text below describes the first design. Verified in a running app: the panel shows over the slot at the correct place and size, a click on **Review** opens the card and the slot grows with it, and the panel hides when the item goes away. Not verified in a running app yet: an approve or deny click to the end, the panel when the main window moves, changes size or hides, and the keyboard focus.

- **Depends On:** `T5.5`, `T6.1`
- **Files to Create:**
  - `apps/bs-desktop/src/trusted_ui/{mod.rs, approval_window.rs, touchid_macos.rs, palette_window.rs}`
  - `apps/bs-desktop/trusted-assets/{approval.html, approval.ts, palette.html, palette.ts}` (compiled into Rust binary via `include_bytes!`, **never** overridable by `packages/local/`!)
- **Implementation Details (`SEC-U1`, `SEC-S3`, `FR-S6`):**
  1. **Isolated `core-approval://` Window (`approval_window.rs`):**
     - Spawned by Rust Core whenever an item enters the approval queue:
       - `ChangeRequest` (`T5.5`): renders side-by-side unified diff + highlighted `PermissionDelta` badges (`exec`, `net`, `fs`) + rationale + requesting Bot/Session provenance.
       - Untrusted `bot.toml` / `project.toml` (`T1.5`): shows exact config diff before trusting new `[[triggers]]` or `[[context]]` mounts.
       - One-off high-risk Secret / `SUDO_ASKPASS` prompt (`T2.4`).
     - Supports optional **macOS TouchID (`LAContext::evaluatePolicy`)** (`touchid_macos.rs`) on `Approve` for `sudo` and `exec`-adding `ChangeRequest`s!
     - `approval_resolve` Tauri command strictly checks `webview_window.label() == "core-approval"`.
  2. **Built-in `Cmd+K` Core Command Palette (`palette_window.rs` — `FR-S6`):**
     - Global shortcut (`Cmd+Shift+Space` / `Cmd+K` when focused) opens a crisp, Core-hosted launcher overlay capable of listing/launching **Workflows & Plugin Catalogs**, switching skins, or messaging any Bot—guaranteeing minimal skins (like `skin-iron-hud`) never lose access to new logic features!
- **Verification:**
  - Security test asserting `approval_resolve` invoked from any non-`"core-approval"` window returns `Err(SecurityViolation)`, and verifying `ChangeRequest` approve/reject flow end-to-end.

---

> **Changed in December 2026:** the SDK is now a React 19 component library, not custom elements. Each `<bs-*>` element below is the React component of the same name (`<bs-chat-pane>` is `<ChatPane>`), `<bs-drawer-host>` is `useDrawer()`, and a skin starts with `mountSkin()`. The file lists below show the first build. For the current layout and rules, read [`packages/skin-sdk/README.md`](../../packages/skin-sdk/README.md).

## Task `T6.5`: `@bot-swarm/skin-sdk` Core Runtime, Reactive `WorldStore`, & Theme Tokens (`packages/skin-sdk`)

- **Depends On:** `T6.1`
- **Files to Create:**
  - `packages/skin-sdk/{package.json, tsconfig.json, vite.config.ts}`
  - `packages/skin-sdk/src/{index.ts, ipc.ts, world-store.ts, theme.css, drawer-host.ts}`
- **Implementation Details (`FR-U11`, `FR-S1`):**
  - Zero heavy framework lock-in: build with standard **Custom Elements (Web Components / Lit or vanilla typed CustomElements)** + Shadow DOM / CSS Custom Properties (`--bs-bg`, `--bs-surface`, `--bs-text`, `--bs-accent`, `--bs-font-sans`, `--bs-font-mono`, `--bs-border-radius`) so an RPG pixel-art skin can style SDK drawers with pixel fonts/borders just by setting CSS variables!
  - `WorldStore` (`world-store.ts`):
    - Hydrates via `world_get_snapshot()`, subscribes to `bs://world-delta` and `bs://power-throttle` events, exposes reactive selectors (`getProjects()`, `getBots(projectId)`, `getSessions(botId, kind)`, `getSubagentTree(sessionId)`, `getRecentFlows(filter)`), and reconnects cleanly on `<1s` skin hot-reload.
  - `<bs-drawer-host>`: reusable slide-over / modal container any spatial skin can summon programmatically (`sdk.openBotChat(botId)`, `sdk.openSessionInspector(sessionId)`, `sdk.openWorkflowLauncher(projectId)`, `sdk.openBotEditor(botId)`).
- **Verification:**
  - Vitest unit tests in `packages/skin-sdk` testing `WorldStore` snapshot hydration + all `WorldDelta` patch cases + selector reactivity.
  - `npm test --workspace=@bot-swarm/skin-sdk`

---

## Task `T6.6`: `@bot-swarm/skin-sdk` Swarm, Chat, Task, & Workspace Components (`packages/skin-sdk`)

- **Depends On:** `T6.5`
- **Files to Create:**
  - `packages/skin-sdk/src/components/{node-project-switcher.ts, context-mounts-manager.ts, bot-roster.ts, bot-workspace-editor.ts, chat-pane.ts, active-sessions-rail.ts, session-inspector.ts}`
- **Implementation Details (`FR-U2`, `FR-U3`, `FR-U6`, `FR-U11`, `FR-S13`):**
  - Implement all core operational widgets used by the Default Skin:
    1. `<bs-node-project-switcher>` & `<bs-context-mounts-manager>`: switch/create Projects and add/test `local_dir`, `ssh_dir`, `google_drive`, and `linear` context mounts (`project.toml`).
    2. `<bs-bot-roster>` & `<bs-bot-workspace-editor>`: view Project/Global Bots (with live session badges) and edit `SOUL.md`, `AGENTS.md`, `bot.toml` (including visual/TOML `[[triggers]]` editor), and `memory/` entries.
    3. `<bs-chat-pane>`: supports both 1:1 Bot `chat` and Many-to-Many Project Group Chat (`@bot` autocomplete, streaming markdown + syntax-highlighted code blocks, quick *"Spin off as Task"* action button, and inline `TaskCallbackEvent` completion/merge cards).
    4. `<bs-active-sessions-rail>` & `<bs-session-inspector>`: live list of parallel `task` and `automation` sessions per Bot/Project; clicking any session shows streaming tool calls, nested `Subagent` tree, live **Steer / Cancel** controls, and—when a `task` has a `worktree_branch`—a built-in **Unified Diff + 1-Click Merge / Discard** bar (`FR-S13`)!
- **Verification:**
  - Component tests (`vitest` + `happy-dom`) mounting each `<bs-*>` element against a mock `WorldStore` & IPC stub and verifying user interactions emit exact typed IPC payloads.

---

## Task `T6.7`: `@bot-swarm/skin-sdk` Catalogs/Workflows Launcher, Plugin Settings, & Overlay Manager (`packages/skin-sdk`)

- **Depends On:** `T6.5`
- **Files to Create:**
  - `packages/skin-sdk/src/components/{catalog-launcher.ts, workflow-dag-view.ts, plugin-settings-form.ts, package-manager.ts}`
- **Implementation Details (`FR-U8`, `FR-U11`, `FR-U12`, `FR-U13`, `FR-S6`):**
  1. `<bs-catalog-launcher>`: queries `catalog_list()` (rendering **Workflows** and any custom plugin catalogs) and auto-generates a launch form from `launch_schema` (`Prompt` textarea, `FileList` workspace picker, `ContextItems` selector across GDrive/Linear/SSH mounts, target `Bot`/`Project` dropdown).
  2. `<bs-workflow-dag-view>`: renders `WorldSession::dag_steps` (sequential steps, conditional branches, active loop iteration counter, step statuses) as a clean interactive SVG graph.
  3. `<bs-plugin-settings-form>`: renders `manifest.toml` `[settings]` schemas (`FR-U13`) for any skin or plugin.
  4. `<bs-package-manager>`: lists bundled/installed/local packages, imports/exports `.zip` packages, triggers 1-click snapshot rollback, shows **Override Graduation** banners (`T5.6`), and walks through sanitized **Zero-Git Upstream PR submission** (`T5.6`).
- **Verification:**
  - Component tests verifying schema-to-form rendering across all `LaunchParamField` and `SettingFieldSchema` types, DAG SVG rendering for branched/looping workflows, and bundle build (`npm run build --workspace=@bot-swarm/skin-sdk`).

---

## Task `T6.8`: Images attached to direct chat messages (`packages/skin-sdk`, `apps/bs-desktop`, `bs-core`, `bs-runtime`, `bs-harnesses`)

> **Status (2026-12-08): Built, differs.** Direct Bot chat only, paste only. Not done: drag and drop of files (Tauri's file-drop handler, on by default, takes a file drop before the page sees it; turning it off would let WKWebView open a dropped file in the skin window, which has no navigation guard), group chat, `session_steer`, background Tasks, the mobile app and federation (each would need a migration or changes to signed gossip). Not tried in a running app yet: the tests cover paste and the overlay in `happy-dom`, and the harnesses with fake runners.

- **Depends On:** `T6.6`, `T3.2`, `T3.6`, `T3.7`
- **What it does:**
  1. **Composer** (`Composer.tsx`, `ChatPane.tsx`, `attachments.ts`): a pasted image (PNG, JPEG, GIF, WebP; a paste with plain text stays a text paste) gets a thumbnail above the text and an `[image N]` token in place of the selection. **✕** removes the image and its token. The thumbnail decides what is sent, not the token. Limits in the skin: 8 images, 10 MiB each, with an inline error. A message may have images and no text. Images are refused with **Steer** and for ⌘Enter Tasks. The optimistic message shows the images (`data:` URLs); Retry sends them again.
  2. **Wire:** `chat_send_message` takes `attachments: [{ mime, bytes_base64, name?, label? }]`. The host (`chat_attachments.rs`) checks again: count, size before and after base64 decoding, the MIME allowlist and the magic bytes; it makes `att_<ulid>` ids and stores `<home>/attachments/<session_id>/<id>.<ext>` (`0600`). A skin never sends a path. Uploads are checked before a session is started; stored files are removed when the turn cannot be queued.
  3. **Core:** no migration. The `user` session event is `{ "text", "attachments": [{ id, label, mime, size, name }] }`. `ChatTurnOrigin::User` is a struct variant with `#[serde(default)] attachments`, so old `{"origin":"user"}` rows read. Restart replay keeps the attachments. `ChatTurn` and `SessionTurnContext` carry them; the prompt stays the user's text.
  4. **Harnesses:** a CLI turn copies its files into `<session_tmp>/attachments/` (readable and writable by the sandboxed CLI already, so no sandbox rule changes; links planted there are not followed) and lists them after the prompt. `codex` also gets `--image=<path>` (an option of `exec` and `exec resume` in codex-cli 0.170), followed by `--`. `claude` and `agy` (no image flag in agy 1.5) open the files. API runners send native image parts: Anthropic `image`/`base64` blocks, OpenAI-compatible `image_url` data URLs, Gemini `inline_data`. The history of later API turns has a text note instead of the image. Image bytes are not scrubbed for secrets.
  5. **History:** `chat_history` returns `attachments` metadata. `chat_attachment_get(session_id, attachment_id)` returns `{ mime, data_url, size }`: the session must be a chat session, the id must be `att_<ulid>`, and the file must be a regular file of that session's folder with matching magic bytes. `Message.tsx` shows thumbnails and a full-size overlay. The skin CSP already allows `img-src data:`.
  6. **Clean-up:** the storage maintenance pass (`StorageDb::sweep_chat_attachments`) deletes files that no `user` event or queued turn of their session names (after retention, or when the session is gone), with a one-hour grace period.
- **Verification:** `cargo test -p bs-proto -p bs-storage -p bs-core -p bs-harnesses -p bs-runtime -p bs-desktop`; `npm test` (`ChatPane.attachments.test.tsx`, `contract.test.ts`).

---

## Task `T6.9`: Slash commands in the chat composer, and `/new` (`packages/skin-sdk`, `apps/bs-desktop`, `bs-core`)

> **Status (2026-12-09): Built.** One command, `/new`, in a Bot's direct chat. A group chat has no commands yet. Not tried in a running app yet: the tests cover the popup in `happy-dom` and the host with mock executors.

- **Depends On:** `T6.6`, `T3.2`, `T6.8`
- **What it does:**
  1. **Registry** (`apps/bs-desktop/src/chat_commands.rs`): the host is the source of truth. `chat_commands_list({ bot_id?, project_id?, session_id?, context: "direct" | "group" })` returns `[{ name, description, args_hint?, badge?, takes_args }]`; `chat_command_run({ name, args?, bot_id?, project_id?, session_id? })` returns a result the pane acts on (`{ kind: "new_session", session_id, ended_session_id?, reused }`). A command is a `CommandDef` in `COMMANDS` (with the contexts it runs in) plus a branch of the dispatcher. An unknown name, or arguments to a command that takes none, is refused.
  2. **Composer** (`Composer.tsx`, `SlashCommandMenu.tsx`, `slash-commands.ts`, `useChatCommands.ts`): while the draft starts with `/` and the caret is in its first word, a popup above the composer lists the matching commands: `/name` (the matched characters marked), its arguments hint, its description cut with "…", and an optional badge; the tooltip is the full description. Matching is case-insensitive over names and descriptions, ranked: exact name, name prefix, name word prefix (after `-`, `_`, `:`), name substring, name subsequence, description substring, description subsequence; by name within a tier. No match: no popup. ↑/↓ move and wrap, Tab completes (`/name ` when the command takes arguments), Enter runs the highlighted command (or completes it when its arguments are missing), Esc closes it and keeps the text (more typing opens it again), a blur or a space closes it, hover highlights, click runs. ⌘Enter keeps starting a Task and Shift+Enter a new line. The textarea has `aria-activedescendant`, `aria-controls` and `aria-autocomplete="list"`; the popup is a `listbox` of `option`s.
  3. **Send:** a message whose first word is `/<known command>` runs the command and is not sent to the Bot; any other text, `/unknown` included, is sent as it is. A command that the host refuses keeps the draft and shows the error.
  4. **`/new`** (`bs-core` `scheduler/new_chat.rs`, `SessionScheduler::start_new_direct_chat`): in one step, serialized with other `/new` calls and with the delivery of task callbacks and notices, it creates a new chat session for the Bot and Project and ends the current one. A running or queued turn is cancelled first, as with Stop, and the old session keeps `Cancelled` (the state Stop gives a chat, so the cut-off reply reads the same). An idle session ends `Completed`: the conversation finished normally. A chat's idle state is `Completed` too, so a `chat_session_ended` event marks the session as ended; an ended session takes no new message, and `chat_history` without a session id shows the Bot's current session (the most recently used one that has not ended). The new session starts with a `chat_session_started` event, which the transcript shows as a "New session started" divider; the old session's transcript stays readable by its id. The agent CLI's resume id is stored per session, so the first turn of the new session starts a new CLI conversation.
  5. **Edge cases:** tasks started from the old session keep running; their callbacks (and Bot Swarm notices, such as a self-update outcome) go to the chat's current session, with a note that the task came from an earlier session, and callback turns that were queued or running in the old session at `/new` move to the new one. The old session's open access requests expire. A session from `/new` is created after the boot, so it gets no restart notice. `/new` on a blank session (nothing said yet) keeps it, so `/new` twice in a row ends one session only. `/new` in a chat with no session starts one. After `/new` the draft is cleared and its images are dropped.
- **Verification:** `cargo test -p bs-core` (`new_chat_*`, `two_new_chats_at_once_end_the_session_once`, `task_callbacks_after_new_reach_the_current_session`, `a_session_from_new_after_a_restart_gets_no_restart_notice`), `cargo test -p bs-desktop --test chat_commands --test ipc_contract`, `cargo test -p bs-runtime --test runtime_e2e a_session_from_new_starts_a_fresh_cli_conversation` (needs a host where the runtime e2e tests can create their security folder); `npm test` (`ChatPane.slash-commands.test.tsx`, `contract.test.ts`).
