# Phase 9: Straightforward Mobile Remote Client

> **Pre-Read Required:** [`00-workspace-and-conventions.md`](./00-workspace-and-conventions.md)
> **Milestone:** **`v1.2-mobile` (Roadmap Stage 3 — Complete v1 Scope)**
> **Satisfies:** `FR-U1` (Mobile remote UI only, no custom skins), `SEC-S3`, `SEC-S4`, `RES-3` (Mobile custom-logic reflection).
> **Explicit Non-Goals (Per `POST-4`, `POST-5`):** Do **not** build a custom skin loader/engine or background APNs/FCM push notification infrastructure in Mobile v1. Keep the mobile app maximally straightforward and low-effort to ship and maintain.

> **Decision (2026-12-02).** Native mobile work is postponed: no iOS/Android project, no hardware-backed keys, no Face ID / BiometricPrompt gate yet. The TypeScript client and its tests stay maintained.

---

## Task `T9.1`: Minimal Mobile App Scaffold, Hardware-Backed Identity, & QR Pairing (`apps/bs-mobile`)

- **Depends On:** `T8.4`, `T8.6`
- **Files to Create:**
  - `apps/bs-mobile/{Cargo.toml, tauri.conf.json, package.json, index.html}`
  - `apps/bs-mobile/src-tauri/src/{lib.rs, mobile_identity.rs, peer_client.rs}`
  - `apps/bs-mobile/src/{main.ts, styles.css, views/pairing-view.ts}`
- **Implementation Details (`FR-U1`, `SEC-S4`):**
  - Build a clean, single-purpose Tauri v2 Mobile shell (iOS & Android) bundling `bs-proto` and the client-only subset of `bs-federation` (**zero** `bs-harnesses`, `bs-sandbox`, `bs-plugins`, or local SQLite agent daemon—mobile executes zero bots locally!).
  - Generate & store the mobile device's `AdminClient` Ed25519 private key inside iOS Keychain / Android Keystore (`mobile_identity.rs`), gated by FaceID / Biometrics for signing approvals.
  - Implement QR camera scanner / pasteable `bspair://...` URI pairing (`pairing-view.ts` -> `T8.4` pairing handshake over LAN or Tailscale IP/MagicDNS), persisting paired node endpoints & server cert fingerprints locally.
- **Verification:**
  - Rust unit/integration test of `peer_client.rs` pairing with an in-process `bs-headless` node, persisting pinned certs, and reconnecting over mTLS WebSocket.

> **Status (2026-12-02).** Pairing works without `BarcodeDetector`, which WKWebView (iOS) lacks. The Scan button appears only when `BarcodeDetector` and the camera exist; otherwise a hint asks the user to paste the URI. A Paste button reads the clipboard where the WebView allows it, and the field keeps only the `bspair://` URI from pasted text (for example the whole `URI: …` line of `bot-swarm-daemon pair`). The scanner now checks frames for up to 15 s instead of one frame and always releases the camera. No JS QR decoder is bundled, so iOS has no in-app camera scan.

---

## Task `T9.2`: Node Switcher, Remote Headless Vault Unseal, & Signed Approval Inbox (`apps/bs-mobile`)

> **Status (2026-12-02).** The headless node now fills `untrusted_configs` with every Bot and Project config that waits for trust (path, kind, hash on disk now). The device only shows them; trust stays on the node. `askpass_prompts` stays empty on purpose: `sudo` cannot run inside the kernel sandbox (see Phase 2, T2.4). Approval is not biometric-gated on the device yet.

- **Depends On:** `T8.3`, `T8.6`, `T9.1`
- **Files to Create:**
  - `apps/bs-mobile/src/views/{nodes-view.ts, approval-inbox-view.ts}`
- **Implementation Details (`SEC-U1`, `SEC-U3`, `SEC-S3`):**
  1. **Nodes & Vault Status View (`nodes-view.ts`):**
     - Shows paired Desktop and Headless nodes (`online` / `offline`, active session count, *Pause All Bots* emergency toggle, and `VaultState`).
     - When a headless Linux node reports `vault_state == "locked"`, renders a prominent **Unlock Vault** sheet sending the passphrase/key over the mTLS channel into the server's RAM (`T8.3`).
  2. **Deterministic Signed Approval Inbox (`approval-inbox-view.ts`):**
     - Lists pending `ChangeRequest`s (with mobile-friendly unified diff + highlighted `PermissionDelta` pills), untrusted `bot.toml`/`project.toml` hashes, and `SUDO_ASKPASS` prompts across all connected nodes.
     - Tapping **Approve** triggers FaceID/Biometric unlock of the mobile Ed25519 key (`T9.1`), signs `(node_id, req_id, payload_sha256, Approve, timestamp_ms)`, and submits it to the target node (`T8.6`).
- **Verification:**
  - End-to-end test: headless node starts `Locked` -> mobile `peer_client` unseals vault -> headless Bot submits `ChangeRequest` -> mobile client signs approval -> headless node verifies Ed25519 signature and hot-reloads package.

---

## Task `T9.3`: Mobile Projects, Group Chat, Bot `chat`, & Live `task` / `automation` Monitor (`apps/bs-mobile`)

- **Depends On:** `T9.1`
- **Files to Create:**
  - `apps/bs-mobile/src/views/{project-chat-view.ts, tasks-monitor-view.ts}`
- **Implementation Details (`FR-U1`–`FR-U5`):**
  - Clean bottom-tab navigation (`Chat`, `Tasks`, `Approvals`, `Nodes`) styled with responsive native-feeling touch CSS:
    1. **Chat Tab (`project-chat-view.ts`):** Switch between Projects and channels (Project Group Chat or 1:1 Bot `chat` with `@bot` tap-pills); stream live markdown replies; tap *"Spin off as Task"* on any message or simply tell the Bot in chat to start a parallel `task` session (`FR-U3`).
    2. **Tasks & Automations Tab (`tasks-monitor-view.ts`):** Live list of running/completed `task` and `automation` sessions across connected nodes showing progress, nested `Subagent` counts, streaming tool summaries, **Live Steer / Cancel** buttons, and **1-Click Merge Branch** for completed worktree tasks (`FR-S13`).
- **Verification:**
  - Vitest UI state tests against mock multi-node `WorldSnapshot` + `WorldDelta` streams verifying chat send, `@bot` mentions, live task steer/cancel, and worktree merge actions.

---

## Task `T9.4`: Schema-Driven Workflow & Catalog Action Sheet on Mobile (`apps/bs-mobile`)

- **Depends On:** `T5.2`, `T5.3`, `T9.3`
- **Files to Create:**
  - `apps/bs-mobile/src/views/catalog-sheet.ts`
- **Implementation Details (`RES-3`, `FR-U8`, `FR-S6`):**
  - Resolves `RES-3` (*how the fixed no-skin Mobile UI reflects custom logic like Workflows*) with minimal code and zero custom skin runtime:
    - Add a **"Run..." (`+`) button** in the Project header that calls `catalog_list(node_id, project_id)` over the peer API.
    - Renders any registered Catalog (built-in **Workflows** as well as user/AI-added logic plugin catalogs!) as a native-style bottom sheet list, generating clean mobile form inputs directly from `launch_schema` (`Prompt`, remote `FileList` / `ContextItems` search picker, `Bot` selector, `Select`, `Boolean`) and launching the selected workflow as a `task` session on the target node!
    - Displays `WorldSession::dag_steps` as a compact vertical step checklist inside `tasks-monitor-view.ts`.
- **Verification:**
  - Component + integration test verifying that adding a new `.yaml` workflow (or custom QuickJS catalog plugin) on a remote node immediately appears in Mobile's `catalog-sheet.ts` and launches with typed parameters—without rebuilding the mobile app.
