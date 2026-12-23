# Plan 13 audit — OS-Sandboxed Bot Browsers & Extendable Secret Providers

**Reviewed 2026-12-22.** The [feature plan](docs/plan/13-sandboxed-browser-and-secret-providers.md#L184) marks all eight tasks built. **Release recommendation — hold** until the production launch path works and isolation, credential privacy and recovery pass integration tests.

**Evidence scope.** The full review baseline is `f6061cb6931a29ae936cd2ccab7631e715a2df65`. Source links and targeted checks of production launch, network grants, isolation, browser tools, shutdown, managed policies, takeover, providers, redaction and CI use `main` at `4c1a9a08e79eb48565cda2956e6ace780fd5f11c`. Use `git show 4c1a9a0:<path>` to inspect that version. This is a static audit. Application behavior, Linux namespace enforcement, live 1Password operations and actual CI execution require runtime evidence.

**Reading the evidence.** P0.1 blocks the default production launch path. Findings about running tabs describe code paths reachable once a profile starts. The [browser integration test](crates/bs-browser/tests/sandboxed_chrome_e2e.rs#L153) constructs its own caller with an empty deny list and a prebuilt local grant, so it cannot establish production launch or grant translation.

## How to use this audit

Track each checkbox and each SP or RT table row independently. Mark work complete after verifying its acceptance criteria against the candidate build. Record the tested commit, platform and test result in the associated issue or PR. A skipped runtime test leaves the corresponding platform unverified.

| Priority | Work | Suggested order |
| --- | --- | --- |
| P0 | Browser availability and desktop exit | Separate the two sandbox policies, verify each platform, exercise real shutdown |
| P1 | Isolation, credential privacy, recovery and CI | Require platform tests, verify filesystem and proxy boundaries, resolve Bot identity and verify vault selection before using real credentials |
| P2 | Feature completeness and hardening | Complete configuration, lifecycle, takeover and provider workflows |

Preserve pipe-only CDP, fail-closed startup, Core-side DNS resolution, single-vault checks and biometric reveal. Enforce native-only session storage at registration and write time (SP-01c). The plan's documented limitations around nested macOS sandboxing, hardware passkeys and anti-bot challenges are outside these findings.

## P0 — Release blockers

### P0.1 — Production browser launch denies its own working directories

The [Bot deny list](crates/bs-sandbox/src/policy.rs#L267) includes the entire `browsers/` tree. [MCP caller construction](crates/bs-runtime/src/browser_tools.rs#L173) passes that list to the [browser manager](crates/bs-browser/src/manager.rs#L325). The [sandbox validator](crates/bs-browser/src/sandbox.rs#L99) rejects all four active paths and the managed runtime under that tree before spawning Chromium.

- [ ] **P0.1 · B1.2/B1.4** Separate the Bot's deny policy from the browser's grants. Exercise `browser.open` through the production MCP backend with default paths and real user-deny handling. Verify Chromium can access only its runtime and designated active paths, the Bot still cannot access browser storage, and a conflicting user denial still blocks launch.

### P0.2 — Linux launch and proxy isolation need production verification

The [Linux launcher](crates/bs-browser/src/sandbox.rs#L544) uses a [namespace bridge](crates/bs-browser/src/netns_bridge.rs#L1). [Argument tests](crates/bs-browser/src/sandbox.rs#L678) cover sandbox construction. The same path validation in P0.1 still precedes launch. Verify the production path alongside the mount and listener checks in P1.10 and P1.11.

- [ ] **P0.2 · B1.2/B1.3** Verify a real Linux daemon launches Chromium in an isolated network namespace with its CDP pipe intact. Confirm public browsing through Core, explicit local grants, blocked direct network and host DNS access, and safe refusal when the sandbox or relay is missing. Surface unsupported environments in runtime status.

### P0.3 — Desktop exit can panic before profile sealing

**Runtime confirmation required.** The synchronous [desktop entry point](apps/bs-desktop/src/main.rs#L3) reaches an [exit callback](apps/bs-desktop/src/lib.rs#L586) that constructs a Tokio timeout before entering `block_on`. [Tokio documents a panic when the timer is created without a current runtime](https://docs.rs/tokio/latest/tokio/time/fn.timeout.html). This could skip sealing and process-group cleanup even with no active tabs. Both desktop and [headless shutdown](apps/bs-headless/src/daemon.rs#L1881) discard the result of a six-second timeout covering all profiles.

- [ ] **P0.3 · B2.1** Construct timers inside an active runtime and handle incomplete shutdown explicitly. Exercise Quit and Restart to Update with zero, one and several profiles, including a slow close. Verify clean exit, process cleanup, recoverable state and restored test logins after relaunch.

## P1 — Isolation, confidentiality and data integrity

### P1.1 — Shared profiles overwrite session network permissions

[Opening a tab](crates/bs-browser/src/manager.rs#L308) replaces the [profile-wide proxy policy](crates/bs-browser/src/proxy.rs#L303) with the latest caller's allowlist and grants. [Existing tab checks](crates/bs-browser/src/manager.rs#L1923) do not reapply the caller's network policy. Existing tunnels have no policy-revocation signal. Disabling a browser leaves its process and connections running.

- [ ] **P1.1 · B1.3** Keep each session within its effective grants for the entire connection lifetime. Test two sessions with different network modes and local grants sharing an identity, in both opening orders. Verify revocation, tightening the allowlist and disabling browsing affect existing tabs and connections without requiring another open.

### P1.2 — Downloads have no tab or session ownership

[Download setup](crates/bs-browser/src/manager.rs#L407) uses one directory per profile. [List and save](crates/bs-browser/src/manager.rs#L886) check that the caller owns a tab, then operate on the profile's files. [Tab closure](crates/bs-browser/src/manager.rs#L823) removes uploads only. A different session can see or save another tab's downloads, including files created during user control.

- [ ] **P1.2 · B1.4** Bind downloads to their initiating tab, session and control owner. Expose only completed, authorized files. Verify isolation across tabs, sessions and shared Project profiles, including cancellation, takeover, tab closure and cleanup of partial files.

### P1.3 — Blind fill does not establish the full confidentiality guarantee

The [frame check](crates/bs-browser/src/manager.rs#L2076) runs only when the described node has a `frameId`. The [CDP DOM schema](https://raw.githubusercontent.com/ChromeDevTools/devtools-protocol/master/pdl/domains/DOM.pdl) defines that optional field for frame-owner elements. An ordinary input does not establish its owning frame this way. The code proves a top-level URL match but can lack evidence for the target document.

The manager checks the targets together [before retrieval](crates/bs-browser/src/manager.rs#L1091) and [again after retrieval](crates/bs-browser/src/manager.rs#L1136). It then writes username, password and TOTP in separate awaited calls without rechecking the owning document's origin between fields. A page can change during that interval. Cross-origin injection remains unproven.

[Snapshots](crates/bs-browser/src/manager.rs#L638) mask recognized passwords and marked nodes. [Fill and submit](crates/bs-browser/src/manager.rs#L1147) mark only the password, after writing it, and clear protection on Enter dispatch. [Navigation](crates/bs-browser/src/manager.rs#L574) clears it before commit. [Handback](crates/bs-browser/src/manager.rs#L1787) also clears it unconditionally. [Text scrubbing](crates/bs-runtime/src/browser_tools.rs#L885) covers registered values including generated codes, but [registration](crates/bs-runtime/src/browser_tools.rs#L609) waits for the entire fill to succeed. The [screenshot guard](crates/bs-browser/src/manager.rs#L684) checks the password set alone. On a clean tab, a TOTP-only fill leaves it empty. [Saving the PNG](crates/bs-runtime/src/browser_tools.rs#L317) bypasses text redaction, and partial failures can leave unregistered values visible. Username hints are intentional metadata and need a separate disclosure rule.

- [ ] **P1.3a · B4.2** Bind each write to the verified target document and permitted origin. Stop on unresolved or changed contexts. Test allowed, nested, disallowed and detached frames, redirects during provider access and document replacement between successive fields. Verify later fields and submission are withheld on a mismatch.
- [ ] **P1.3b · B4.2** Protect passwords and TOTP before injection and through partial failures. Keep screenshots and snapshots protected until sensitive content is gone. Test a visible TOTP-only field on a clean tab, prevented submission, failed navigation, manual handback, cancellation and a failed second field. Verify tool output and saved PNGs using synthetic secrets.

### P1.4 — Taking control does not exclude in-flight Bot operations

[Ownership checks](crates/bs-browser/src/manager.rs#L1923) release the lock before asynchronous CDP work finishes. An operation can outlive the ownership change. [Request creation](crates/bs-browser/src/manager.rs#L1471) also locks the tab before persistence succeeds, without rollback on failure.

- [ ] **P1.4 · B3.1** Drain or cancel outstanding automation before accepting user input. Force overlap with snapshot, screenshot, credential retrieval and navigation in tests. Verify no Bot action or observation crosses the handover, sibling tabs remain blocked, and failed persistence or window creation leaves a recoverable request.

[Takeover startup](crates/bs-browser/src/manager.rs#L1519) reads `is_active` under the lock, releases it during asynchronous setup and [marks the request active](crates/bs-browser/src/manager.rs#L1623) only after starting the screencast. Two starts can both enter setup. Replacing the task aborts its predecessor, so the evidence supports duplicate initialization but does not establish two persistent streams.

- [ ] **P1.4a · B3.1** Reserve startup atomically per request. Race two starts, cancellation and a failed initialization. Verify one screencast start for concurrent callers, consistent results, no late activation after cancellation and safe retry after failure.

### P1.5 — Full URLs can reach durable logs and Bot responses

[Fill authorization](crates/bs-runtime/src/browser_tools.rs#L586) puts the full committed URL into an origin field. The [audit recorder](crates/bs-core/src/policy_gate.rs#L148) persists the target and the complete action. [Takeover requests](crates/bs-browser/src/manager.rs#L1481) persist the URL, and [resolution](crates/bs-browser/src/manager.rs#L1777) returns the current URL even on cancellation. Callback codes and magic-link parameters may be unknown to the scrubber.

- [ ] **P1.5 · B3.1/B4.2** Separate trusted navigation state from sanitized metadata. Use synthetic callback URLs and inspect audit targets, structured details, takeover rows, approval cards, tool results and transcripts. Confirm sensitive URL components stay out of each sink, including after cancellation.

### P1.6 — Failure paths leave decrypted profiles or lose recent state

[Startup](crates/bs-browser/src/manager.rs#L354) unseals before sandbox validation and CDP initialization. Later errors can leave plaintext outside the running-profile registry. [Shutdown](crates/bs-browser/src/manager.rs#L1854) removes the registry entry before sealing, skips cleanup on seal failure and suppresses individual errors. [Startup recovery](crates/bs-browser/src/manager.rs#L222) deletes abandoned directories, potentially discarding the latest state.

- [ ] **P1.6 · B2.1** Keep unsealed state tracked until sealing and cleanup succeed or durable recovery takes over. Inject validation, spawn, CDP, vault, disk and exit timeout failures (P0.3). After a failed seal, verify the last good envelope survives, the latest test login remains recoverable, and restart reports any unresolved loss before deleting state.

### P1.7 — 1Password sync can grant or restore global Bot access

[Sync](apps/bs-desktop/src/browser_commands.rs#L526) imports new items as global, use-only, without per-use approval. [Default settings](crates/bs-proto/src/config.rs#L537) include global credentials. [Delete](apps/bs-desktop/trusted-assets/browser.html#L451) removes only the local policy for external items, allowing sync to recreate it with global defaults. For a [matching policy](apps/bs-desktop/src/browser_commands.rs#L541), sync preserves scope, Bot access and approval but replaces local origins and expiry with provider metadata. Deleting the policy and retaining an explicit denial therefore have different outcomes.

- [ ] **P1.7 · B4.1/B4.2** Separate discovery from authorization. Require an explicit access decision for new items and preserve revocations and local restrictions. Verify new, restricted, disabled, expired and locally removed items through repeated sync, disconnect, reconnect and restart. Test credential rotation without widening access.

### P1.8 — File exchange reconstructs a different access policy

The [file bridge](crates/bs-runtime/src/browser_tools.rs#L754) rebuilds workspace roots and exclusions instead of consuming the final [session plan](crates/bs-runtime/src/session_security.rs#L259). It misses effective read and write restrictions, suppresses some lookup errors and blocks ordinary saves under the [default working directory](crates/bs-storage/src/workspace_layout.rs#L122) because it rejects any path containing `/.bot-swarm/`. [Upload](crates/bs-browser/src/manager.rs#L848) checks the source type and size, then reopens the pathname via `fs::copy`. A concurrent file or ancestor replacement can change which bytes Core stages. [Download](crates/bs-browser/src/manager.rs#L961) already uses no-follow flags on the final path components. That alone does not protect parent traversal.

- [ ] **P1.8 · B1.4** Use the effective session plan and resolve paths relative to trusted directories. Validate type, size and access on the opened file and copy from that same handle. Exercise leaf and ancestor changes during upload and download, including symlinks. Verify no unauthorized bytes are staged or saved. Compare default workspace, isolated worktree, read-only and missing-policy outcomes with session permissions.

### P1.9 — Bot-scoped records omit part of the Bot identity

The [Bot primary key](crates/bs-storage/src/migrations/001_initial.sql#L19) includes the defining Project and Bot ID. [Bot lookup](crates/bs-storage/src/repos/bots.rs#L103) distinguishes local and global records. [Default profile IDs](crates/bs-storage/src/repos/browser.rs#L130), [settings keys](crates/bs-storage/src/repos/browser.rs#L273) and [credential checks](crates/bs-browser/src/manager.rs#L2000) use the Bot ID alone. Distinct records with the same ID can collide.

- [ ] **P1.9 · B1.1/B2.1/B4.2** Use the resolved Bot identity consistently. Test two project-local Bots with the same ID and a global Bot attached to two Projects. Preserve intentional global sharing and prevent ambiguous existing records from being assigned to the wrong Bot.

### P1.10 — Linux system mounts can include denied paths

The [path validator](crates/bs-browser/src/sandbox.rs#L86) checks overlap for the runtime and four working directories. The [Linux mount builder](crates/bs-browser/src/sandbox.rs#L477) separately binds each existing directory in `/usr`, `/lib`, `/lib64`, `/bin`, `/etc/ssl` and `/etc/fonts` read-only without consulting the deny list. A denied descendant outside the validated paths can remain readable under ordinary file permissions. Other host paths remain hidden through omission from the mount set. P0.1 limits what can presently be demonstrated through production launch.

- [ ] **P1.10 · B1.2** Apply the effective denials to every host binding. Exclude conflicts or refuse launch when safe exclusion is impossible. Test a denied subtree inside a system mount, a denied ancestor, an alias and a newly added binding. Verify an allowed sibling remains usable when launch succeeds.

### P1.11 — The host proxy accepts unrelated local clients

[Proxy startup](crates/bs-browser/src/proxy.rs#L185) always opens a host TCP listener on an ephemeral loopback port, including when Linux uses the Unix domain socket (UDS) bridge. [Request handling](crates/bs-browser/src/proxy.rs#L340) enforces destination policy but does not authenticate the client. A local process able to reach the port can use the profile's egress grants. This finding concerns network access only.

The [UDS listener](crates/bs-browser/src/proxy.rs#L242) binds before setting mode `0600`. Initial access depends on the parent directory and [socket creation permissions](https://man7.org/linux/man-pages/man7/unix.7.html). The [long-path fallback](crates/bs-browser/src/manager.rs#L365) uses the system temporary directory. Exposure during creation depends on the deployment.

- [ ] **P1.11a · B1.3** Omit the host TCP listener when only the UDS is needed. Authenticate or isolate any required TCP listener. Verify that the intended browser can connect, an unrelated local client cannot use its grants, and requests still obey destination policy.
- [ ] **P1.11b · B1.3** Restrict socket access from creation through cleanup, including the short-path fallback. Verify parent permissions, initial socket access under a permissive umask, failed startup and removal on shutdown.

### P1.12 — 1Password vault identity and provisioning rely on caller checks

[Vault validation](crates/bs-vault/src/browser_secrets.rs#L948) requires one accessible vault and checks the pinned ID or expected name. A missing type skips the `USER_CREATED` check. [Fetch](crates/bs-vault/src/browser_secrets.rs#L1509) rechecks the whitelist and passes `--vault`, but the [response parser](crates/bs-vault/src/browser_secrets.rs#L1535) omits vault identity. [Metadata parsing](crates/bs-vault/src/browser_secrets.rs#L1388) uses the returned vault ID for a link only. These gaps leave inconsistent CLI responses undetected. No cross-vault access was demonstrated.

- [ ] **P1.12a · B4.1** Require positive evidence of an eligible vault and validate returned item ownership against the pin. Test missing or unexpected type, multiple vaults, missing or mismatched item vault IDs and a renamed vault with the same ID. Resolve incomplete metadata through a trusted lookup or reject the operation.

[Manual token storage](crates/bs-vault/src/browser_secrets.rs#L1278) validates the provider ID and `ops_` prefix despite documenting vault verification. [Desktop](apps/bs-desktop/src/browser_commands.rs#L398) and [headless](apps/bs-headless/src/admin.rs#L701) callers verify first. [Bootstrap](crates/bs-vault/src/browser_secrets.rs#L1219) also verifies the minted token before persistence.

- [ ] **P1.12b · B4.1** Make the storage contract enforce verification for the intended provider and vault. Test direct storage, setup and rotation. Confirm failed verification leaves the prior token intact.

[Bootstrap commands](crates/bs-vault/src/browser_secrets.rs#L1161) inherit the user's environment and [return raw CLI stderr](crates/bs-vault/src/browser_secrets.rs#L1205). [Runtime calls](crates/bs-vault/src/browser_secrets.rs#L997) isolate the environment and scrub the token. Bootstrap needs the user's authentication context. Disclosure of a real token in errors remains unverified.

- [ ] **P1.12c · B4.1** Limit inherited settings to the required sign-in context and sanitize bootstrap errors. Exercise signed-in setup and failed vault and account creation with synthetic sensitive values in stderr. Verify UI, CLI and logs stay clean.

### P1.13 — CI leaves Linux browser tests and real-browser execution unverified

[macOS CI](.github/workflows/ci.yml#L66) runs workspace tests, including [`bs-browser`](Cargo.toml#L9). The [Linux test package list](.github/workflows/ci.yml#L101) omits that crate. Compiling it as a dependency does not run its tests. The crate declares ten library tests across [proxy](crates/bs-browser/src/proxy.rs#L694) (5), [envelope](crates/bs-browser/src/envelope.rs#L484) (2), [sandbox](crates/bs-browser/src/sandbox.rs#L677) (2) and [bridge](crates/bs-browser/src/netns_bridge.rs#L244) (1). This source count excludes other crates and platform filtering. The separate [browser integration test](crates/bs-browser/tests/sandboxed_chrome_e2e.rs#L86) reports success after printing a skip message if discovery fails.

The integration test checks [password screenshot blocking](crates/bs-browser/tests/sandboxed_chrome_e2e.rs#L229), [a download symlink](crates/bs-browser/tests/sandboxed_chrome_e2e.rs#L265) and [takeover of its one existing tab](crates/bs-browser/tests/sandboxed_chrome_e2e.rs#L293). It does not test a TOTP-only screenshot, upload source replacement or metadata from a second existing tab.

- [ ] **P1.13 · B1.2–B4.2** Run the browser crate's tests explicitly on Linux. Provision a known browser for required Linux and macOS runs and fail those jobs if prerequisites are missing or the browser test skips. Record runtime versions and executed tests. Require regression results for production launch (P0.1–2), fill and sealing failures (P1.3, P1.6), file changes (P1.8), grants, read-only tools, session redaction, creation scopes, identity collisions, staging and IPC (P1.14–20), plus the tool and protocol cases in P2.10–13.

### P1.14 — Host approval also grants private network access

[Caller construction](crates/bs-runtime/src/browser_tools.rs#L162) converts every port-specific host grant into a local endpoint exception. The [proxy](crates/bs-browser/src/proxy.rs#L556) applies that exception to the resolved addresses, so approving a public hostname can also permit a loopback or private destination. [Link-local and metadata addresses](crates/bs-browser/src/proxy.rs#L595) remain blocked. The conversion drops portless grants. [Ordinary access requests](crates/bs-runtime/src/access.rs#L383) reject wildcard syntax, while the [settings allowlist](crates/bs-browser/src/proxy.rs#L653) supports patterns. This affects even a single session with a stable policy, independently of P1.1.

- [ ] **P1.14 · B1.3** Separate hostname approval from explicit local address and port authorization. With a controlled resolver, test public, mixed and changing DNS answers, ordinary portless grants, settings patterns and narrowly granted local services. Verify private access requires matching local authorization and metadata stays blocked.

### P1.15 — Read-only tools apply inconsistent browser and takeover checks

[Tab listing](crates/bs-browser/src/manager.rs#L532) filters by session and redacts the user-controlled tab. It skips the [enabled and profile-wide checks](crates/bs-browser/src/manager.rs#L1923), so sibling URLs and titles can still be returned. [Credential listing without a tab](crates/bs-runtime/src/browser_tools.rs#L530) skips takeover checks and URL filtering. [Enabled, scope, access and expiry checks](crates/bs-browser/src/manager.rs#L991) still apply to that metadata.

- [ ] **P1.15 · B1.4/B3.1/B4.2** Apply the same state checks to read-only entry points. Test two existing tabs in one profile and an independent profile. During takeover and after disabling browsing, verify tab and credential listings with and without a tab ID expose no restricted metadata. Verify handback restores only authorized access.

### P1.16 — Session redaction can miss individual secrets and malformed records

[Secret extraction](crates/bs-vault/src/browser_secrets.rs#L231) registers the serialized cookie collection as a single value and skips web storage. An isolated cookie value can therefore go unmatched. [Capture](crates/bs-browser/src/manager.rs#L1409) currently writes cookies only. [Scrubber construction](crates/bs-vault/src/tracked.rs#L119) retains the outer record but silently skips missing or malformed payloads. The [turn guard](crates/bs-runtime/src/executor.rs#L298) refuses runs only when the scrubber reports incomplete coverage.

- [ ] **P1.16 · B4.1/B4.2** Register individual sensitive values from supported session formats. Mark coverage incomplete when a stored browser payload cannot be safely interpreted. Test individual synthetic cookies, supported storage values, missing fields, malformed outer and inner JSON, blocked turns and safe recovery after repair. Verify redacted output without recording the values.

### P1.17 — Account creation skips effective autofill scopes

[Existing login fill](crates/bs-browser/src/manager.rs#L1066) checks the effective secret scopes. [Account creation](crates/bs-browser/src/manager.rs#L1209) checks tab access and chooses a Bot or Project scope from the caller. It can then [write a login](crates/bs-browser/src/manager.rs#L1259) and fill it without checking that scope. The [settings resolver](crates/bs-storage/src/repos/browser.rs#L303) accepts explicit exclusions even though the editors lack these controls (P2.4).

- [ ] **P1.17 · B4.2** Authorize the selected scope before generating, persisting or injecting credentials. Test empty, excluding and matching scope lists with Bot and Project callers. On denial verify no provider write, policy creation or form change.

### P1.18 — Distinct custom identifiers can produce the same profile key

[Profile naming](crates/bs-storage/src/repos/browser.rs#L119) replaces disallowed characters with underscores. The [desktop save path](apps/bs-desktop/src/ipc_commands.rs#L1756), [ID parser](crates/bs-proto/src/ids.rs#L47) and [workspace validator](crates/bs-storage/src/workspace_layout.rs#L530) permit distinct custom IDs such as `bot_a?b` and `bot_a_b` that yield one profile name. [Generated Bot slugs](crates/bs-core/src/bot_creation.rs#L145) use a narrower alphabet. This collision can occur within one Project even after restoring the defining Project to identity in P1.9.

- [ ] **P1.18 · B1.1/B2.1** Preserve distinct identities in profile keys. Test custom Bot, Project and combined scopes across restart. Verify separate cookies and envelopes, preserve intentional sharing and require explicit resolution of ambiguous legacy profiles.

### P1.19 — Uploads share a profile-wide staging area and survive failed attempts

[Staging](crates/bs-browser/src/manager.rs#L866) copies into a tab directory before resolving the target or attaching the file. Errors leave a copy until later cleanup. Both [Seatbelt](crates/bs-browser/src/sandbox.rs#L254) and [bubblewrap](crates/bs-browser/src/sandbox.rs#L501) grant the browser access to the profile's entire uploads directory. The OS policy alone cannot enforce the [per-tab exchange requirement](docs/plan/13-sandboxed-browser-and-secret-providers.md#L101). Cross-tab renderer access needs runtime verification.

- [ ] **P1.19 · B1.2/B1.4** Validate the target before staging, limit visibility to the authorized transfer and clean up failed or cancelled attempts. Exercise invalid references, attachment failure, simultaneous same-name uploads, takeover and tab closure. Verify isolation across two tabs and two sessions with synthetic files.

### P1.20 — Takeover IPC relies on application-wide approval authority

**Trust-model decision required.** [Core trusts the main skin](apps/bs-desktop/src/ipc_commands.rs#L56) to handle approvals. The [pending query](crates/bs-storage/src/repos/browser.rs#L880) returns all pending and active requests, including URLs. The [panel](packages/skin-sdk/src/components/approvals/use-approval-panel.ts#L103) filters by chat context. [Open](apps/bs-desktop/src/browser_commands.rs#L870) and [cancel](apps/bs-desktop/src/browser_commands.rs#L946) verify the window label without binding the supplied request ID to the displayed context. Open also guards against switching an active takeover. The [owning-chat design](docs/plan/13-sandboxed-browser-and-secret-providers.md#L53) leaves the extent of the skin's authority unclear. No untrusted-window bypass was demonstrated.

- [ ] **P1.20 · B3.1** Decide whether approval authority is global or chat-scoped. For scoped authority, bind list, open and cancel to Core-verified context. For global authority, document the decision and show the owner before action. In both cases minimize returned metadata per P1.5 and test two contexts, stale IDs, active-request switching and untrusted windows.

## P2 — Incomplete user workflows and lifecycle hardening

### P2.1 — Takeover frame delivery lacks permissions and a ready handshake

**Runtime confirmation required.** The [Tauri capability](apps/bs-desktop/capabilities/default.json#L5) omits `core-browser-takeover`. Its [event listeners](apps/bs-desktop/trusted-assets/browser-takeover.html#L187) depend on [Tauri event permissions](https://v2.tauri.app/reference/acl/core-permissions/). [Core starts the screencast](crates/bs-browser/src/manager.rs#L1549) before subscribing to CDP frames. [Desktop forwarding](apps/bs-desktop/src/browser_commands.rs#L899) also starts before the window is ready. A static page can lose its initial frame.

- [ ] **P2.1 · B3.1** Verify the packaged window has minimal event permissions and receives a first frame without page activity. Test first open, reuse, close and reopen on a different request. Confirm input reaches the intended tab and the skin never receives frames.

### P2.2 — A long takeover loses the waiting Bot

The [MCP request](crates/bs-runtime/src/browser_tools.rs#L740) returns pending after 120 seconds and drops its receiver. [Completion](crates/bs-browser/src/manager.rs#L1805) sends the note and result only to that receiver. No scheduler wake or status tool completes the original interaction. The [headless commands](apps/bs-headless/src/browser_cmd.rs#L66) offer no takeover resolution path. The [mobile inbox](apps/bs-mobile/src/views/approval-inbox-view.ts#L206) handles change requests, configuration and askpass prompts only. [B3.1](docs/plan/13-sandboxed-browser-and-secret-providers.md#L193) names the desktop and Skin SDK surfaces. Mobile takeover remains a product scope decision.

- [ ] **P2.2 · B3.1** Verify handback and cancellation before and after 120 seconds, including a user already in control at timeout. Deliver the result and note exactly once to the owning session. Provide a resolution path or decline unsupported headless requests before taking the lock.

### P2.3 — Trusted takeover lacks Fill and Save

[Window state](apps/bs-desktop/src/browser_commands.rs#L1014) returns matching logins for the request's stored URL. The [toolbar](apps/bs-desktop/trusted-assets/browser-takeover.html#L51) never consumes them. Navigation can change the origin during takeover.

- [ ] **P2.3 · B3.1/B4.2** Support account selection, password and TOTP fill, and saving or updating a login with provider selection. Recheck the current committed origin and applicable policy at use time. Test redirects, read-only providers, declined saves and private handback.

### P2.4 — Hash-pinned settings and scope controls are missing

The [plan's TOML example](docs/plan/13-sandboxed-browser-and-secret-providers.md#L166) includes `[browser]`. The [configuration types](crates/bs-proto/src/config.rs#L34) do not wire it into the protected Bot and Project manifests. [Resolution](crates/bs-storage/src/repos/browser.rs#L266) reads SQLite overrides only. [Desktop settings](apps/bs-desktop/trusted-assets/browser.html#L529) always save the node, and [IPC](apps/bs-desktop/src/browser_commands.rs#L303) supplies no secret scopes.

- [ ] **P2.4 · B1.1/B4.2** Implement the documented trusted configuration path and expose effective node, Project and Bot settings, including eligible secret scopes. Test precedence, inheritance, explicit empty scopes and refusal of untrusted manifest changes.

### P2.5 — A partial CLI update resets unrelated restrictions

The [CLI](apps/bs-headless/src/browser_cmd.rs#L230) passes omitted options as null. The [database upsert](crates/bs-storage/src/repos/browser.rs#L331) replaces every column. Changing one option can remove an explicit disable, network restriction or profile scope.

- [ ] **P2.5 · B1.1/B4.2** Distinguish unchanged values from explicit inheritance. Set several restrictions, update one field, restart and check the effective settings. Verify intentional clearing separately at each scope.

### P2.6 — Ephemeral profiles and process resources outlive sessions

The [UI](apps/bs-desktop/trusted-assets/browser.html#L105) promises disposal at session end. [Tab close](crates/bs-browser/src/manager.rs#L796) leaves the process and proxy running. The [runtime](crates/bs-runtime/src/runtime.rs#L584) has startup recovery but no corresponding browser session-end hook. No idle eviction, tab or profile budget, or automatic replacement of a dead CDP process was found.

- [ ] **P2.6 · B1.4/B2.1** Verify completed and cancelled sessions release their tabs, pending requests and ephemeral state. Keep shared profiles alive only while needed. Exercise idle eviction, resource limits, browser crashes and reopening without an application restart.

### P2.7 — Captured sessions have no reuse path

The [MCP description](crates/bs-mcp/src/tools.rs#L1495) promises reuse. [Capture](crates/bs-browser/src/manager.rs#L1392) saves cookies with `storage_json: None`. Neither MCP nor Settings applies a captured bundle to a profile. Automatic profile unsealing is a separate operation.

- [ ] **P2.7 · B4.2** Establish the supported storage types and provide an authorized restore operation or narrow the advertised capability. Verify a test account survives capture and restore into a clean authorized profile. Reject expired, wrong-origin and wrong-scope bundles. Keep session artifacts in native storage.

### P2.8 — A partial archive can replace a valid profile

The [envelope limits](crates/bs-browser/src/envelope.rs#L42) are 16 MiB per file and 128 MiB total. [Archive collection](crates/bs-browser/src/envelope.rs#L237) silently skips read failures and stops when the budget is exhausted. [Publication](crates/bs-browser/src/envelope.rs#L307) still replaces the previous envelope. A multi-file database can lose required components.

- [ ] **P2.8 · B2.1** Detect incomplete collection before publishing. Test an oversized file, exhausted total budget, unreadable database component and failed rename. Preserve the last complete archive, report the failure, and verify restored data through a browser restart.

### P2.9 — Shutdown does not establish that connection workers have finished

The [Linux relay](crates/bs-browser/src/netns_bridge.rs#L130) has one acceptor that increments the 64-connection counter. Workers only decrement it, so the separate check and increment cannot over-admit through competing increments. [Stop](crates/bs-browser/src/netns_bridge.rs#L165) joins only the acceptor. The [wrapper](crates/bs-browser/src/netns_bridge.rs#L98) normally exits after Chromium. [Proxy shutdown](crates/bs-browser/src/proxy.rs#L327) signals [connection tasks](crates/bs-browser/src/proxy.rs#L230) and aborts acceptors without awaiting worker completion. Persistent leaks remain unproven.

[CDP shutdown](crates/bs-browser/src/cdp_pipe.rs#L332) checks group liveness after child exit. [Drop](crates/bs-browser/src/cdp_pipe.rs#L360) signals a retained group directly. Both clear the stored ID. The [liveness probe](crates/bs-sandbox/src/process_group.rs#L53) checks existence and signal permission only. This difference alone does not establish a process-group reuse race.

- [ ] **P2.9 · B1.3/B2.1** Verify bounded shutdown with idle connections, active transfers, upgraded tunnels and a full relay. Exercise normal close, abrupt drop and browser exit before cleanup. Confirm workers terminate, sockets close, process groups are released once and a new profile can start without residual connections.

### P2.10 — Strict allowlist mode cannot request the advertised approval

[Settings](apps/bs-desktop/trusted-assets/browser.html#L112) promises a prompt for each new host. Both [initial startup](crates/bs-browser/src/manager.rs#L380) and [policy refresh](crates/bs-browser/src/manager.rs#L311) supply no authorizer, so the [proxy](crates/bs-browser/src/proxy.rs#L566) refuses unknown hosts. The [session gateway](crates/bs-runtime/src/session_security.rs#L535) has its own approval path.

- [ ] **P2.10 · B1.1/B1.3** Connect the browser to a session-scoped approval path or accurately describe the deny-only behavior. Test allowed, new and refused hosts, timeout, cancellation and policy refresh. Keep private-address checks independent of prompt decisions (P1.14).

### P2.11 — Navigation can report success without a verified commit

[Open](crates/bs-browser/src/manager.rs#L498) and [navigate](crates/bs-browser/src/manager.rs#L583) propagate CDP call errors but ignore the [protocol result's `errorText`](https://raw.githubusercontent.com/ChromeDevTools/devtools-protocol/master/pdl/domains/Page.pdl). Open records the requested URL. Navigate waits 250 ms, reads the current URL and falls back to the requested URL on lookup failure. Neither proves the new document committed.

[Open](crates/bs-runtime/src/browser_tools.rs#L245) and [navigate](crates/bs-runtime/src/browser_tools.rs#L281) submit only the requested URL to the policy gate. [Desktop](apps/bs-desktop/src/state.rs#L217) and [headless](apps/bs-headless/src/daemon.rs#L327) use an [allow-all gate](crates/bs-core/src/policy_gate.rs#L227). Redirect enforcement is a gap for restrictive gates. Proxy destination checks remain independent.

- [ ] **P2.11 · B1.4/B4.2** Distinguish accepted navigation from successful commit. Handle protocol errors, delayed commits, redirects and timeout without reporting a stale or requested URL as confirmed. With a restrictive test gate, verify a denied redirect is stopped before access and the reported result matches the decision.

### P2.12 — A fill with no fields can still submit

The [tool schema](crates/bs-mcp/src/tools.rs#L1462) and [argument parser](crates/bs-runtime/src/browser_tools.rs#L552) allow every field reference to be absent. After the normal authorization checks, the manager can [fetch the credential](crates/bs-browser/src/manager.rs#L1107), skip every field, [dispatch Enter](crates/bs-browser/src/manager.rs#L1160) to the existing focus and record use.

- [ ] **P2.12 · B4.2** Require at least one field in the tool contract and manager. With submission both enabled and disabled, verify empty targets cause no fetch, input, submission or usage record. Retain valid single-field fills.

### P2.13 — Snapshot requests use the wrong accessibility depth parameter

[Snapshot](crates/bs-browser/src/manager.rs#L609) sends `max_depth: 12` to `Accessibility.getFullAXTree`. The [CDP schema](https://raw.githubusercontent.com/ChromeDevTools/devtools-protocol/master/pdl/domains/Accessibility.pdl) defines `depth`. The requested bound is therefore unreliable.

- [ ] **P2.13 · B1.4** Use the supported parameter. Verify the serialized request and run a real Chromium test with an accessibility tree deeper than the limit. Check that expected shallow nodes remain available and deeper descendants are excluded.

## Provider management and additional hardening

Prioritize native provider integrity (SP-01c), credential restrictions (SP-02), CLI trust (SP-08) and runtime trust (RT-01 and RT-02) alongside P1 before enabling real credentials. Treat the remaining rows as P2. SP-01 and SP-05 each have independently testable parts.

| ID | Evidence and impact | Acceptance criteria |
| --- | --- | --- |
| SP-01a | [Desktop](apps/bs-desktop/src/browser_commands.rs#L372) and [daemon](apps/bs-headless/src/admin.rs#L717) reuse `1password` as the instance ID. The [schema](crates/bs-storage/src/migrations/018_browser_and_secret_providers.sql#L25), [item uniqueness](crates/bs-storage/src/migrations/018_browser_and_secret_providers.sql#L56), [ID validation](crates/bs-vault/src/browser_secrets.rs#L848) and [token keys](crates/bs-vault/src/browser_secrets.rs#L911) already accommodate distinct IDs. | Assign stable instance IDs in both setup paths and preserve the existing connection. Connect two vaults, restart, sync, rotate and disconnect one. Verify independent policies, tokens and routing. No schema change appears necessary for this scope. |
| SP-01b | [Provider loading](crates/bs-runtime/src/browser_tools.rs#L69) preserves the row's instance ID but skips every external kind except 1Password. | Persist a second provider kind and verify discovery, capability checks and routing after restart. Handle disabled and unsupported kinds explicitly. |
| SP-01c | [Registration](crates/bs-vault/src/browser_secrets.rs#L1772) can replace the reserved native provider even though unregistration protects it. [Session storage](crates/bs-vault/src/browser_secrets.rs#L1813) checks the payload kind and delegates to whichever provider holds that ID. | Refuse replacement by direct registration and during reload. Verify session writes always reach native storage. |
| SP-02 | The [edit form](apps/bs-desktop/trusted-assets/browser.html#L427) [saves](apps/bs-desktop/trusted-assets/browser.html#L593) approval as false and supplies no notes. [Upsert](apps/bs-desktop/src/browser_commands.rs#L657) can change metadata without updating the payload and resets expiry. [Fill](crates/bs-browser/src/manager.rs#L1071) refuses approval-gated items. The [tool policy handler](crates/bs-runtime/src/browser_tools.rs#L201) also returns an error on a request for approval. | Edit scope, access, expiry and permitted origins. Rotate a password without unintentionally clearing TOTP or notes. Require a per-use decision before fetching. Test approval, denial, cancellation, expiry and a second use requiring fresh approval. Keep the stored payload and displayed metadata consistent. |
| SP-03 | [Headless commands](apps/bs-headless/src/browser_cmd.rs#L133) support connecting a vault but lack the [desktop sync operation](apps/bs-desktop/src/browser_commands.rs#L501). | On a clean daemon, discover existing logins, assign access and reconcile changes without requiring desktop access. Apply P1.7 on both surfaces. |
| SP-04 | [Profile deletion](apps/bs-desktop/src/browser_commands.rs#L326), [disconnect](apps/bs-desktop/src/browser_commands.rs#L485) and [secret deletion](apps/bs-desktop/src/browser_commands.rs#L826) discard cleanup failures. [Headless admin](apps/bs-headless/src/admin.rs#L643) has similar paths. | Distinguish local revocation from provider deletion. Simulate locked storage, read-only providers and failed key or file removal. Report partial outcomes and support safe retries. |
| SP-05a | [TOTP generation](crates/bs-vault/src/browser_secrets.rs#L439) accepts Base32 seeds and `otpauth://` URIs but fixes the algorithm, period and digits to SHA-1, 30 seconds and six digits. | Test supported parameters with known vectors. Honor alternative parameters or reject unsupported configurations explicitly at entry and import. |
| SP-05b | [Fetch](crates/bs-vault/src/browser_secrets.rs#L1565) reads the OTP field's `value`. [Upsert](crates/bs-vault/src/browser_secrets.rs#L1629) writes the input unchanged. [1Password documents URI input](https://www.1password.dev/cli/item-fields) and a [separate current-code option](https://www.1password.dev/cli/reference/management-commands/item#item-get). Raw seed writes need verification. There is no evidence that ordinary JSON `value` contains a generated code. | With a recorded CLI version and isolated vault, create, retrieve, generate, update and retrieve again. Test URI and raw seed input. Normalize or explicitly reject unsupported input. Compare generated codes within the same time interval without recording secrets. |
| SP-06 | The [native provider](crates/bs-vault/src/browser_secrets.rs#L662) advertises web tokens. The [browser proxy](crates/bs-browser/src/proxy.rs#L340) has no corresponding token consumption path. | Define and test authorized use with explicit destination restrictions or stop advertising the capability until supported. |
| SP-07 | [Dynamic secrets](crates/bs-runtime/src/browser_tools.rs#L33) accumulate in a process-global map. No session-end removal was found. | Release and zeroize the session's registered values when the session ends or is cancelled. Verify cleanup during repeated sessions and preserve redaction for remaining sessions. |
| SP-08 | [1Password CLI discovery](crates/bs-vault/src/browser_secrets.rs#L887) falls back to an arbitrary executable on the inherited search path. [Runtime invocation](crates/bs-vault/src/browser_secrets.rs#L1005) gives the selected executable the Service Account token. | Establish executable trust before supplying credentials. Test missing and untrusted binaries with a synthetic token and ensure clear setup guidance. |
| SP-09 | [Sync](apps/bs-desktop/src/browser_commands.rs#L566) writes the metadata cache. [`list_provider_cache`](crates/bs-storage/src/repos/browser.rs#L759) has no callers in the reviewed tree. | Define a consumer and retention rules or remove the unused cache. Verify cleanup after sync, disconnect and provider removal. Keep authorization independent of cached display data. |
| SP-10 | [Fill authorization](crates/bs-browser/src/manager.rs#L1058) uses stored policy, then [fetches the payload live](crates/bs-browser/src/manager.rs#L1107). Provider origins can change between syncs while local permissions still reflect the prior metadata. Reading the same cache would leave this gap. | Define when provider restrictions must be refreshed. Change an origin between syncs and verify a fill cannot use a withdrawn permission. Test stale or unavailable metadata and preserve the local restrictions in P1.7. |
| SP-11 | [Bot policy](crates/bs-browser/src/manager.rs#L1995) checks expiry. Native [listing](crates/bs-vault/src/browser_secrets.rs#L687) and [fetch](crates/bs-vault/src/browser_secrets.rs#L713) do not independently enforce it. [Capture](crates/bs-browser/src/manager.rs#L1413) assigns no bundle deadline. Individual cookie expiry is separate. This does not demonstrate expired Bot access. | Define bundle lifetime and provider handling of expired items. Test just before, at and after expiry through management, direct reads, Bot use and eventual restore under P2.7. Preserve individual cookie deadlines. |
| SP-12 | [TOTP parsing](crates/bs-vault/src/browser_secrets.rs#L443) copies the seed into an ordinary string. [Decoding](crates/bs-vault/src/browser_secrets.rs#L474) uses an ordinary byte vector until success. [Secret collection](crates/bs-vault/src/browser_secrets.rs#L215) clones values into plain strings. [Fill](crates/bs-browser/src/manager.rs#L1108) wraps these copies in [`Zeroizing` only on success](crates/bs-browser/src/manager.rs#L1191). | Minimize copies and protect owned temporary buffers from allocation through drop. Review malformed input, early returns, cancellation and failed injection. Verify cleanup separately from SP-07's session registry. |
| RT-01 | [Runtime discovery](crates/bs-browser/src/runtime.rs#L62) accepts an environment override or a shell on PATH. [Settings](apps/bs-desktop/trusted-assets/browser.html#L285) hides installation after detection. [Download](crates/bs-browser/src/runtime.rs#L165) checks the source and final URLs. [Installation](crates/bs-browser/src/runtime.rs#L369) checks the macOS signature but lacks an equivalent Linux artifact signature or trusted digest check. | Enforce the managed-shell decision in production. Expose version, source and update availability. Verify Linux artifact integrity before replacement and preserve the prior runtime on a failed check. Test update recovery without using personal Chrome. |
| RT-02 | [Core writes](crates/bs-browser/src/manager.rs#L348) the [managed policy JSON](crates/bs-browser/src/runtime.rs#L477) and [Linux mounts it](crates/bs-browser/src/sandbox.rs#L484). Actual enforcement remains unverified, especially on macOS. | Check effective controls in the running shell on each platform, including password saving, autofill, restricted schemes and device permissions. Verify behavior independently of file generation. |

## Verification required for release

Run with a disposable app home, synthetic credentials and dedicated test accounts. Keep raw credentials, browser frames and authentication URLs out of test artifacts. Use the individual acceptance criteria above for regression coverage.

| Required run | What the evidence must establish |
| --- | --- |
| Production MCP on macOS and Linux | A real session opens and uses the managed browser under production policies. Verify denied system paths, hostname and local address grants, proxy client isolation, Linux socket permissions and committed navigation results. Attach CI execution evidence per P1.13. |
| Concurrent sessions | Shared and separate profiles preserve identity, network permissions, download ownership and exclusive takeover across policy changes. Exercise sibling metadata reads, duplicate starts, document changes during fill, upload cleanup and colliding custom identifiers. |
| Packaged desktop | A real approval card opens a private, usable window. Verify approval context, the first frame, input, long handover, handback, cancellation, Quit and Restart to Update. |
| Persistence and failure recovery | Restore a real test login and storage after restart. Exercise partial startup, interrupted shutdown with active connections, vault failure, oversized archives, bundle expiry and ephemeral cleanup. An envelope file's existence alone does not establish restoration. |
| Provider lifecycle | Exercise real CLI bootstrap and manual token setup, vault identity checks, sync, create, fill, OTP round trips, edit, rotation, revocation and disconnect. Use two independent accounts scoped to one isolated vault each. Include stale metadata, denied creation scopes, incomplete session redaction and sanitized failures. The [mock CLI tests](crates/bs-vault/src/browser_secrets.rs#L1964) cover vault selection only. |
| Configuration and management | Compare trusted manifests, desktop and headless effective settings. Verify partial changes, secret approvals and provider reload after restart. |
