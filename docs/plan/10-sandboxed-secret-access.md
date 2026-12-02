# Phase 10 (Planned): Safe Access to User-Level Secrets from Inside the Sandbox

> **Pre-Read Required:** [`00-workspace-and-conventions.md`](./00-workspace-and-conventions.md)
> **Status:** `RES-4` is done, and tasks `T10.0`–`T10.9` are implemented on macOS (2026-12-02). What is built and what is not verified: [`spikes/res-4-sandbox-extensions-design.md`](./spikes/res-4-sandbox-extensions-design.md) §11a.
> **Satisfies:** `SEC-U2`, `SEC-U3`, `SEC-S1`, `RES-4`.

---

## Current Permission Model (decided 2026-12-01)

- **The sandbox is the main guard, not the CLI's run mode.** Every CLI harness (`claude`, `codex`, `agy`) runs in its full-access ("yolo") mode by default. Bot Swarm confines it with the kernel sandbox (`nono` / Seatbelt on macOS, Landlock on Linux). If no kernel sandbox is available, the runtime fails closed.
- **The deny list is explicit and maintained.** Core entries (Bot Swarm state, the vault, packages, sibling Bot workspaces) are always denied. A user-managed list of personal data (`~/.ssh`, `~/.aws`, `~/.gnupg`, cloud and registry credentials, and so on) is seeded with defaults. The user can review and edit it in **Settings → Sandbox** (a trusted core window) and on headless nodes with `bot-swarm-daemon sandbox …`. Every entry is passed to the sandbox, including entries that are inside a granted path.
- **The macOS backend is the built-in Seatbelt generator (decided 2026-12-01, after `RES-4`).** `nono` stays an optional backend. The spec, the backends and the brokers are separate layers, and a backend must refuse a spec that it cannot enforce in full. See [`spikes/res-4-sandbox-and-secret-access-report.md`](./spikes/res-4-sandbox-and-secret-access-report.md) §2.1.
- **Security features are a separate layer with sandbox extensions (decided 2026-12-01).** A kernel builds a closed base profile; each tool family is opened by a self-contained extension. The built-in extensions are `git`, `ssh`, `docker` and `gh`. Third-party and user-made extensions are packages of kind `sandbox-extension`; they go through the package approval gate and stay off until the user switches them on. Design and tasks `T10.0`–`T10.9`: [`spikes/res-4-sandbox-extensions-design.md`](./spikes/res-4-sandbox-extensions-design.md).
- **`gh` runs under the user's own login by default (decided 2026-12-01).** The token is injected outside the sandbox and must not leak. The user is told that the Bot acts as them. Narrower access needs a Bot token that the user creates on GitHub.
- **Result for v1:** sandboxed full access. Bots cannot read user-level secrets at all. Provider credentials that Bot Swarm owns (signed in through **Providers & Sign-in**) are the only credentials that reach a sandboxed CLI.

## Problem

Real work needs some user-level secrets: `git push` over SSH, `gh` and cloud CLIs, private package registries, and API tokens used by scripts. Today the only safe answer is "denied". Granting the paths would give a prompt-injected agent the raw keys. That breaks `SEC-U3` (no plaintext secrets in agent space).

## Task `RES-4`: Research Spike — Secret Access Without Secret Exposure

- **Goal:** Find, for each secret class, a way for a sandboxed Bot to *use* a secret without being able to *read* or *exfiltrate* it. Write the recommendation and a prototype for at least SSH and one HTTP API token.
- **Secret classes to cover:**
  1. **SSH keys** (`git` over SSH, `ssh`/`scp` to hosts).
  2. **HTTP API tokens** (GitHub, Linear, cloud REST APIs, private registries).
  3. **CLI credential files** (`~/.aws/credentials`, `~/.config/gh/hosts.yml`, `~/.kube/config`, `~/.docker/config.json`, `~/.npmrc`).
  4. **Interactive secrets** (`sudo` passwords, passphrases).
- **Candidate mechanisms to evaluate:**
  - **SSH agent forwarding into the sandbox:** expose a Bot Swarm-owned agent socket (`SSH_AUTH_SOCK`) that holds only the keys the user approved for that Bot, with per-host constraints and optional per-use confirmation. The key bytes never enter the sandbox. Check `nono --allow-unix-socket` and the Landlock equivalent.
  - **Brokered HTTP credentials:** extend the existing localhost credential proxy (`bs-vault` `http_injector`, `{{BS_SECRET:…}}` placeholders) so CLIs send requests with a placeholder and Bot Swarm substitutes the real token only for allowed hosts. Compare with nono's own credential brokering (`credential_store` / phantom fields in nono profiles).
  - **Short-lived, scoped tokens:** mint per-session tokens (GitHub fine-grained or app installation tokens, cloud STS / OIDC) instead of passing long-lived ones.
  - **Phantom credential files:** give the sandbox a generated credential file that contains placeholders, with real values substituted by the proxy at request time.
  - **`SUDO_ASKPASS` / PTY helper:** reuse the existing askpass path with per-request approval.
- **Policy questions to answer:**
  - Which Bots or session kinds (`chat` / `task` / `automation`, and trigger provenance) may use which secret? Tie this to the `PolicyGate` (`on_secret_request`) and `RES-1`.
  - When is a per-use user confirmation required (for example: automation sessions started by external events)?
  - How are uses recorded in the audit log, and how are they shown in Settings?
- **Verification:**
  - A sandboxed Bot can `git push` over SSH to an approved remote, and `cat ~/.ssh/id_*` and reading the agent's keys both fail.
  - A sandboxed `curl` with a placeholder succeeds against an allowed host, fails against any other host, and the real token never appears in process `argv`, environment dumps, stdout/stderr, transcripts, or the World Graph.
- **Deliverable:** a short design note added to `docs/architecture.md` §5.4, plus follow-up implementation tasks (`T10.1`…) in this file.
