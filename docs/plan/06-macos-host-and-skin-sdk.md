# Phase 6: macOS Desktop Host (Tauri v2), `skin://` Protocol, Native Tray, Trusted Core Modals, & Shared Skin SDK

> **Status (2026-12-13): skin trust.** The active skin is trusted code: a built-in skin, or an installed skin whose files passed the Core security review (architecture §5.3). Its config saves are trusted at once (a file changed outside Bot Swarm is refused until the user decides on it), and it may install and manage packages. Local copies of skins are ignored. The Settings pages stay Core-only. The Packages view shows each package's review and a *Review* action (`package_review`); an unreviewed skin cannot be activated. The `skin.apply` / `skin.reload` Bot tools and the `<home>/skin-sdk` override are removed.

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
     - **Security Boundary (`SEC-S3`):** `approval_resolve` is callable only from the `main-skin` window, which runs trusted code (see the status of `T6.4`).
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

> **Status (2026-12-13): Differs.** The approval panel is part of the Skin SDK: `<ApprovalPanel>` (with `useApprovalPanel`) replaces `<ApprovalSlot>`, because the active skin is trusted code. The `core-approval` WebView, the `core-approval://` protocol, `approval.html`, `approval_panel.rs` and its click delay and keyboard block are deleted. The approval list and resolve commands accept the `main-skin` window (`ensure_approval_caller`); other windows are refused. Core keeps its own checks: the exact reviewed content, the refusal of a stale config hash, Touch ID asked natively on resolve, and audit rows with the actor `skin:<id>`. Mobile and headless remote approvals are unchanged. Verified by tests (Rust caller rules, SDK vitest); not yet clicked through in a running app.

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
  1. **Registry** (`apps/bs-desktop/src/chat_commands.rs`): the host is the source of truth. `chat_commands_list({ bot_id?, project_id?, session_id?, context: "direct" | "group" })` returns `[{ name, description, args_hint?, badge?, takes_args }]`; `chat_command_run({ name, args?, bot_id?, project_id?, session_id? })` returns a result the pane acts on (`{ kind: "new_session", session_id, reused }`). A command is a `CommandDef` in `COMMANDS` (with the contexts it runs in) plus a branch of the dispatcher. An unknown name, or arguments to a command that takes none, is refused.
  2. **Composer** (`Composer.tsx`, `SlashCommandMenu.tsx`, `slash-commands.ts`, `useChatCommands.ts`): while the draft starts with `/` and the caret is in its first word, a popup above the composer lists the matching commands: `/name` (the matched characters marked), its arguments hint, its description cut with "…", and an optional badge; the tooltip is the full description. Matching is case-insensitive over names and descriptions, ranked: exact name, name prefix, name word prefix (after `-`, `_`, `:`), name substring, name subsequence, description substring, description subsequence; by name within a tier. No match: no popup. ↑/↓ move and wrap, Tab completes (`/name ` when the command takes arguments), Enter runs the highlighted command (or completes it when its arguments are missing), Esc closes it and keeps the text (more typing opens it again), a blur or a space closes it, hover highlights, click runs. ⌘Enter keeps starting a Task and Shift+Enter a new line. The textarea has `aria-activedescendant`, `aria-controls` and `aria-autocomplete="list"`; the popup is a `listbox` of `option`s.
  3. **Send:** a message whose first word is `/<known command>` runs the command and is not sent to the Bot; any other text, `/unknown` included, is sent as it is. A command that the host refuses keeps the draft and shows the error.
  4. **`/new`** (`bs-core` `scheduler/new_chat.rs`, `SessionScheduler::start_new_direct_chat`): starts a new direct chat of the Bot in the Project and opens it; since `T6.10` the open chat is not ended. When the Bot already has a blank chat (nothing said in it, no turn queued), `/new` returns that chat (`reused`), so `/new` twice in a row makes one chat. `/new` calls are serialized, so two at once make one chat. The agent CLI's resume id is stored per session, so the first turn of the new chat starts a new CLI conversation. (Before `T6.10`, `/new` ended the old session with a `chat_session_ended` event and started the new one with a "New session started" divider; old chats keep their divider, and the ended marker is ignored now.)
  5. **Edge cases:** the old chat goes on: a running turn finishes there, its tasks report back there, and it takes new messages. A chat from `/new` is created after the boot, so it gets no restart notice. After `/new` the draft is cleared and its images are dropped.
- **Verification:** `cargo test -p bs-core` (`several_chats_per_bot_are_listed_newest_first`, `new_chat_keeps_the_old_chat_and_its_running_turn`, `two_new_chats_at_once_create_one_chat`, `a_session_from_new_after_a_restart_gets_no_restart_notice`), `cargo test -p bs-desktop --test chat_commands --test ipc_contract`, `cargo test -p bs-runtime --test runtime_e2e a_session_from_new_starts_a_fresh_cli_conversation` (needs a host where the runtime e2e tests can create their security folder); `npm test` (`ChatPane.slash-commands.test.tsx`, `contract.test.ts`).

---

## Task `T6.10`: Several chats per Bot, listed under the Bot in the sidebar (`bs-core`, `bs-storage`, `apps/bs-desktop`, `packages/skin-sdk`, `skin-classic-dashboard`)

> **Status (2026-12-09): Built.** Not tried in a running app yet: the tests cover the scheduler with mock executors, the host commands, and the roster, the chat pane and the classic dashboard in `happy-dom`.

- **Depends On:** `T6.6`, `T6.9`
- **What it does:**
  1. **Model** (`bs-core` `scheduler/new_chat.rs`): a Bot's direct chats in a Project are its `chat` sessions without a group channel key. Each keeps its own history, agent CLI conversation and FIFO of turns (the chat lane was already keyed per session). No chat ends: any of them can be reopened and takes new messages. `SessionScheduler::list_direct_chats` lists them newest activity first (`updated_at_ms`: a turn started or ended) with a title: the first user message with text, its first line with the white space collapsed, cut at 60 characters with "…"; "New chat" until there is one. `latest_direct_chat` is the most recently used one.
  2. **Routing:** a task callback goes to the chat that started the task (its `origin_session_id`), and a Bot Swarm notice (a self-update outcome) to the chat it names; the restart notice goes in front of the next turn of each older session, whichever chat it is. Nothing is redirected to the newest chat.
  3. **Storage** (`bs-storage` `SessionsRepo::list_direct_chats`): one query returns the chats with the text of their first user message.
  4. **Host** (`apps/bs-desktop`): `chat_list({ bot_id, project_id? })` returns `[{ session_id, title, created_at_ms, updated_at_ms }]`, newest first. `chat_history` without a session id reads the Bot's latest chat. The IPC contract (`packages/skin-sdk/contract/`) is regenerated.
  5. **SDK** (`packages/skin-sdk`): `useBotChats(botId, projectId)` loads `chat_list` and loads it again when a chat session of the Bot changes in the World. `<BotRoster>` shows the chats under each Bot (indented, the open one marked with `--bs-selected`): the 5 newest, plus the open one when it is older, and a "Show more" / "Show less" row. A click on a chat calls `onSelectChat(botId, sessionId)`; a click on the Bot calls `onSelectBot(botId, latestSessionId)`. The Bot's "+" (shown on hover and focus, next to the pencil) runs `/new` and opens the chat. `<ChatPane>` keys a direct chat by its session, keeps the transcript of each chat, takes the open chat in `sessionId` and reports the chat it shows with `onSessionChange` (the latest chat it loaded, the chat a first message started, the chat `/new` opened).
  6. **Skin** (`skin-classic-dashboard`): keeps the open chat for each Project and Bot and passes it between the roster and the pane.
- **Not done:** deleting or renaming a chat. The other bundled skins have no roster and show the Bot's latest chat, as before.
- **Verification:** `cargo test -p bs-core` (`several_chats_per_bot_are_listed_newest_first`, `an_older_chat_can_be_reopened_and_takes_new_messages`, `new_chat_keeps_the_old_chat_and_its_running_turn`, `task_callbacks_go_to_the_chat_that_spawned_the_task`, `a_notice_turn_goes_to_the_chat_it_names`, `a_chat_is_named_by_the_first_line_of_its_first_message`), `cargo test -p bs-storage --test storage_integration list_direct_chats`, `cargo test -p bs-desktop --test chat_commands`; `npm test` (`BotRoster.test.tsx`, `ChatPane.conversations.test.tsx`, `ChatPane.slash-commands.test.tsx`, `skin-classic-dashboard.test.tsx`, `contract.test.ts`).

---

## Task `T6.11`: Projects and Bots in the sidebar, Project icons, Project focus (`bs-proto`, `bs-storage`, `bs-core`, `apps/bs-desktop`, `packages/skin-sdk`, `skin-classic-dashboard`)

> **Status (2026-12-12): Built.** Not tried in the desktop app yet: the tests cover the host commands and the SDK components and the dashboard in `happy-dom`; the dashboard was also checked in Chrome with mock IPC data.

- **Depends On:** `T6.10`
- **What it does:**
  1. **Model:** a Project has an optional `icon` (in `project.settings.toml`; see the note in 2.): a Lucide icon name in kebab-case (`rocket`, `building-2`). `WorldProject.icon` carries it. A direct chat belongs to the Project it was started in (its session's `project_id`); the Bot gets that Project's scope, mounts summary and `context.*` tools there, as before.
  2. **Host:** `project_set_icon({ project_id, icon })` saves the icon (`null` or blank clears it; 1–64 characters of `[a-z0-9-]`, no `-` at either end), *(2026-12-13: the icon, the name and the Bots live in the unprotected `project.settings.toml`; a change applies at once from any caller, also while `project.toml` waits for approval, and never changes its trust. See `docs/architecture.md` §2.3.)* `chat_list({ bot_id, project_id?, all_projects? })`: with `all_projects` it lists the Bot's chats in every Project and outside any; each item has `project_id`. Storage: `SessionsRepo::list_direct_chats(DirectChatScope, bot_id)`.
  3. **SDK:** `<ProjectList>` (replaces `<NodeProjectSwitcher>`; no node strip): each row shows the Project's icon (a button that opens `<ProjectIconPicker>`), its name and approval badge; a click opens the group chat; on hover a focus button (`aria-pressed`, stays on while focused) and a "new chat" button. `<BotRoster>` lists every Bot (only the focused Project's with `focusProjectId`) with its chats in all Projects (`useBotChats(botId)` without a Project), each chat row with `<ProjectIcon>`; a Bot row opens its latest chat, or the picker when it has none; its "new chat" button opens the picker. `<ChatStartPicker>`: a popover with a search box; on a Project it lists Bots, on a Bot it lists Projects, members first (headings "In <Project>" / "Other Bots", "<Bot>'s Projects" / "Other Projects"); a Project-scoped Bot joins no other Project. A pick that is not a member shows an inline "Add <Bot> to <Project>?" with "Add bot to project" and "Cancel"; confirm runs `project_attach_bot`, then `/new`. ↑/↓ and Enter work from the search box; Escape closes. `<ProjectIconPicker>`: search over every Lucide icon, 8-column grid (arrow keys, Enter), the current icon first, "Use initial" clears. `<ProjectDetails>`: the Project's icon, name and `[[context]]` sources. The full Lucide set (`utils/lucide-catalog.ts`) is a separate chunk loaded on first use; `ICONS` imports single icon modules so the main bundle stays small.
  4. **Skin** (`skin-classic-dashboard`): the view is a Project's group chat or a Bot's chat in a Project. Focus state lives in the skin. The right side panel shows `<ProjectDetails>` of the open chat's Project above the Tasks rail; it opens by itself when there is a Project or a Task, and a panel button hides it. ⌘0 opens the group chat of the open Project; ⌘1..⌘9 open Bots in sidebar order.
- **Verification:** `cargo test -p bs-storage --test storage_integration list_direct_chats`, `cargo test -p bs-desktop --test chat_commands --test project_bots --test ipc_contract`; `npm test` (`BotRoster.test.tsx`, `projects.test.tsx`, `lucide-catalog.test.ts`, `skin-classic-dashboard.test.tsx`, `contract.test.ts`).

---

## Task `T6.12`: Finish and resume a chat (`bs-storage`, `bs-core`, `apps/bs-desktop`, `packages/skin-sdk`)

> **Status (2026-12-13): Built.** Not tried in the desktop app yet: the tests cover storage, the scheduler, the host commands, and the roster and chat pane in `happy-dom`.

- **Depends On:** `T6.10`, `T6.11`
- **What it does:**
  1. **Storage:** migration `016_finished_chats.sql` adds `sessions.finished_at_ms` (`NULL`: active). `SessionsRepo::set_direct_chat_finished` sets or clears it with `updated_at_ms`, only for a direct chat (a `chat` session without a group channel key), and finishes only an idle chat (terminal state, no queued turn) in the same statement; `session_finished_at` reads it; `list_direct_chats` returns it. `upsert_session` does not touch it, so a turn keeps the mark.
  2. **Core** (`scheduler/new_chat.rs`): `finish_direct_chat` and `resume_direct_chat`. Both set `updated_at_ms`, so a resumed chat is the Bot's newest, and update the World session (an old chat that is not in the World yet goes in, idle), so the skins load the chat list again. A chat that works or waits (a turn runs, waits for input or is queued) cannot be finished: "stop it before you finish it". A user message to a finished chat is refused ("resume it to write in it"); a task callback or a notice still runs in it. `latest_direct_chat` skips finished chats, and `/new` does not reuse a finished blank chat.
  3. **Host:** `chat_finish({ session_id })`, `chat_resume({ session_id })`; `ChatListItem.finished_at_ms`. IPC contract regenerated.
  4. **SDK:** `<BotRoster>`: each active chat row has a "Finish" button (`circle-check`) on hover or focus, off while the chat's World session is `queued`, `thinking`, `acting`, `waiting_input` or `waiting_subagents` (title "Stop the work in this chat to finish it"). Finished chats leave the active list for a "Completed N" toggle, the last item under the Bot, collapsed by default; collapsed, it still shows the open chat when that chat is finished. A click on the Bot opens its newest active chat (or the picker). `<ChatPane>`: for a finished direct chat (from `useBotChats`), the history stays and a "This chat is finished." bar with Resume takes the composer's place; Resume calls `chat_resume`, and the composer comes back. Neither the roster nor the pane switches the open chat by itself.
- **Not done:** finishing from the chat pane or a slash command; finishing a group chat.
- **Verification:** `cargo test -p bs-storage --test storage_integration finish`, `cargo test -p bs-core finish` (`a_finished_chat_takes_no_message_until_resumed`, `a_working_chat_cannot_be_finished`), `cargo test -p bs-desktop --test chat_commands --test ipc_contract`; `npm test` (`BotRoster.test.tsx`, `ChatPane.conversations.test.tsx`, `contract.test.ts`).

---

## Task `T6.13`: The crew: topics under Bots and Projects, pages, Overview (`packages/skin-sdk`, `skin-classic-dashboard`)

> **Status (2026-12-23): Built.** Step 1 of the "Order of work" in [`docs/design-principles.md`](../design-principles.md), which is the specification. Interface only: no change of the Core, the IPC or the storage. The tests cover the components and the dashboard in `happy-dom`; the dashboard was also checked in WebKit with mock data (light, dark, 800 px wide).

- **Depends On:** `T6.10`, `T6.11`, `T6.12`. It replaces their interface: `<ProjectList>`, `<BotRoster>`, `<ChatStartPicker>`, `<NewChatBar>`, the Project focus button and the "Completed N" toggle are deleted. The host commands stay.
- **What it does:**
  1. **Place** (`components/crew/topics.ts`): a skin holds one `CrewPlace`: `overview`, `page` (a Bot, a Project, or both), `topic`, `everyone` or `files`. `door` says if the user came from the Bot or from the Project. A topic is a direct chat session. `useCrewTopics()` returns all of them with their sign (`needs`, `working`), which also counts the Tasks that the topic started.
  2. **Left side** (`<CrewSidebar>`): search, Overview with the number of waiting decisions, Crew, Projects. One flat list under each Bot and each Project; topics of the same Project (or Bot) are together and fold to one line; the line opens the page of the two. Open lists and folded groups are remembered (`localStorage`, `bs-crew-lists`). ⌘K puts the results in place of the lists; the last result asks the first Bot.
  3. **Pages** (`<TopicPage>`, `<Overview>`, `<TopicHeader>`): the page keeps its start box in the middle and current and finished topics in collapsed groups at the bottom. `<StartBox>` always starts a new topic (`/new`, then the message); the Project name or "To: …" asks only for what the page does not say, and a Bot that is not in the Project is added after an inline question.
  4. **Marks:** `<ProjectMark>` and `<ProjectIcon>` show the Lucide icon of the Project, else two letters (`projectLetters`), and a circle for General. `<BotFace>` draws a face from the id of the Bot.
  5. **Drafts** (`useDraft`): each topic and each page keeps its own unsent text and images while the app runs.
  6. **Skin** (`skin-classic-dashboard`): starts on the Overview. The right side is closed until the user opens it or starts a Task. ⌘1..⌘9 open the pages of the Bots, ⌘0 "Everyone", ⌘P the files of the open Project.
- **Not done:** see "Order of work" in the design principles.
- **Verification:** `npm test` (`CrewSidebar.test.tsx`, `crew-pages.test.tsx`, `projects.test.tsx`, `ChatPane.*.test.tsx`, `skin-classic-dashboard.test.tsx`), `npm run typecheck`.

---

## Task `T6.14`: The crew, step 2: titles, order, search, profiles, decision cards, sides (`bs-storage`, `bs-core`, `bs-desktop`, `packages/skin-sdk`, `skin-classic-dashboard`)

> **Status (2026-12-23): Built.** Steps 2 to 4 of the "Order of work" in [`docs/design-principles.md`](../design-principles.md), as far as that list says. No database migration. The dashboard was also checked in WebKit with mock data (light, dark, 800 px wide); the real app was not clicked through.

- **Depends On:** `T6.13`.
- **What the Core got:**
  1. **Titles:** `chat_rename` writes a `chat_title` event into the session. An empty title makes it automatic again. `chat_list` also returns `last_text` (one line, without Markdown marks) and `last_from_user`.
  2. **Crew settings:** `crew_settings_get`, `crew_set_order` and `crew_set_face` keep one JSON value in the settings table: the order of the Bots, the order of the Projects, and the chosen faces.
  3. **Search:** `crew_search_messages` reads the newest messages of all topics and of "Everyone" (`bs-storage` `message_search.rs`). There is no index.
  4. **Profile:** `bot_memory_forget` deletes one memory of a Bot, `bot_grants_list` lists the permissions that apply to it, and `bot_grant_take_back` deletes one of its own.
- **What the interface got:**
  1. **Order** (`useReorder`): drag, or ⌥↑ and ⌥↓. `WorldStore.getBots()` and `getProjects()` return the user's order in each skin; `getLeadBot()` returns the coordinator.
  2. **Search** (`useMessageSearch`): the group "Messages" from two letters on. A result opens its topic at the message and marks it for a moment.
  3. **Profile** (`<BotProfile>`, `<FacePicker>`): opens on the right side from the face or from "About <Bot>". Name, job and both texts change in place. "Bot details" opens the full editor.
  4. **Decisions** (`<ApprovalPanel>`, `<DecisionReview>`): the face, the question, the reason, the answers. The narrowest permission is the first button, and the wider ones are under "More choices". Package, settings, pull-request and self-update decisions open in a review with all details.
  5. **Sides** (`<ResizeHandle>`): the widths and what is open are in `localStorage` (`bs-dash-sides`). A double click on the edge brings the normal width back.
- **Not done:** see "Order of work" in the design principles.
- **Verification:** `cargo test -p bs-storage -p bs-core -p bs-desktop` (`tests/crew.rs`, `tests/ipc_contract.rs`), `npm test` (`BotProfile.test.tsx`, `ApprovalPanel.test.tsx`, `CrewSidebar.test.tsx`, `crew-pages.test.tsx`, `skin-classic-dashboard.test.tsx`), `npm run typecheck`.
