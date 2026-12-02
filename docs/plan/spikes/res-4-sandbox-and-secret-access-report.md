# Spike Report `RES-4`: Always-Sandboxed Bots That Can Still Use SSH, `gh` and API Tokens

- **Date:** 2026-12-01
- **Host:** macOS 27.2.1 (Apple Silicon), OpenSSH 10.5, `nono 0.74.0`, `/usr/bin/sandbox-exec`
- **Status:** research only. No product code changed. Probe scripts are in [`res-4-probes/`](./res-4-probes/).
- **Evidence labels:** *tested* = I ran it on this host. *code* = I read it in the code. *source* = from vendor documents.

---

## 1. Answers

1. **The broker comes first, in both models.** A Bot must never read a long-lived secret, even a secret that belongs to the Bot. A prompt-injected Bot leaks what it can read. So the secret stays in the vault, and Core gives the sandbox only a way to *use* it.
2. **"Bot identity" and "broker" are two separate choices.** The broker decides *how* a secret is used. The identity decides *whose* secret it is. Build the broker once. Then each vault entry can be Bot-owned, project-owned, or linked from the user.
3. **Recommended mix:** Bot-owned keys for SSH, brokered user tokens for HTTP. SSH is the one class where "use without read" is native and cheap. Bot-owned HTTP identities (GitHub App, machine user) cost much more and can wait.
4. **Reliability:** SSH through an agent socket is solid (*tested* end to end). HTTP is solid for tools that accept a base URL or a local socket. `gh` is one of them (*tested*, section 4.3). HTTP is fragile for tools that need TLS interception (most cloud CLIs).
5. **The current sandbox has holes that matter more than the secret design.** A Bot can use every key in your real ssh-agent today, and it can reach the Docker socket. Fix these first (section 2).
6. **A Bot can ask for more access, but a folder grant needs a restart of the CLI process.** No macOS mechanism widens a running Seatbelt sandbox for a third-party CLI. Network hosts and SSH hosts can be approved live.

---

## 2. What the Current Sandbox Lets a Bot Reach

I ran the same checks under a copy of the built-in Seatbelt profile and under the current `nono run` arguments.

| Check | Seatbelt profile | `nono` (current args) | Label |
| :--- | :--- | :--- | :--- |
| Read `~/.ssh`, `~`, `~/.gitconfig`, shell history | Blocked | Blocked | tested |
| Read a login Keychain secret (`security … -w`) | Blocked | Blocked | tested |
| **Use your real ssh-agent** (inherited `SSH_AUTH_SOCK`) | **Open: 4 keys listed** | **Open: 4 keys listed** | tested |
| **Docker socket** (`~/.docker/run/docker.sock`) | **Open: HTTP 200** | **Open: HTTP 200** | tested |
| **Clipboard** (`pbpaste`) | **Readable** | **Readable** | tested |
| Outbound network to any host | Open | Open | tested |
| `/usr/bin/git` | **Fails** | Not tested | tested |

Findings:

1. **Unix sockets are open.** `(allow network*)` also permits `connect()` to every `AF_UNIX` socket. File deny rules do not apply to `connect()`. `nono` 0.74 does the same when the network is open. The Docker socket alone is a full sandbox escape: a container can mount your home directory.
2. **The ssh-agent hole defeats the `~/.ssh` deny rule.** The Bot cannot read the key files, but it can sign with every loaded key, for any host.
3. **The environment is inherited.** The runner removes only the provider variables. `SSH_AUTH_SOCK`, `GH_TOKEN`, `AWS_*` and others pass through if the app has them (*code*: `nono_runner.rs` `spawn`).
4. **`(allow mach-lookup)` is global.** The clipboard is the proven case. The Keychain stays safe only because the Keychain file is outside the read grants.
5. **Git does not run under the built-in profile on this host.** `/usr/bin/git` is the `xcrun` shim, and the profile blocks the Xcode developer directory. Git also stops when `~/.gitconfig` exists but is unreadable. Both have a simple fix (section 4.1).
6. **The backend depends on `PATH`** (*code*: `auto_detect`). A terminal launch finds `nono`. A Finder launch has a minimal `PATH` and uses Seatbelt. The two backends enforce different rules.
7. **The `nono` backend ignores `denied_paths`** (*code*: `build_nono_cli_args`). The deny list from Settings has no effect there. Only nono's built-in deny groups apply. This contradicts the statement in `10-sandboxed-secret-access.md` that every entry reaches the sandbox.
8. **All Bots share `/private/tmp` read-write.** The per-turn `mcp.json` files with MCP bearer tokens live under `/private/tmp/bot-swarm-<user>/mcp` (*code*, not tested). One Bot can probably read the token of another session.
9. **Host-side git runs on Bot-writable repositories without hardening** (*code*: `worktree.rs`, `scheduler.rs`, `workflows/engine.rs`). A Bot that writes `core.fsmonitor` or a hook into `.git/config` can get code executed outside the sandbox. This is the "GitSpawn" class (September 2026), which hit seven agent products (*source*).

### Status of these findings (updated 2026-12-01, after the first implementation step)

| Finding | Status |
| :--- | :--- |
| 1, 2. Unix sockets, ssh-agent | **Closed** on the Seatbelt backend: IP networking only, sockets by list. |
| 3. Inherited environment | **Closed**: the agent starts with an empty environment plus an allowlist. |
| 4. Clipboard, Keychain services | **Closed** on the Seatbelt backend. |
| 5. Git does not run | **Closed** by the `git` extension. |
| 6. Backend chosen by `PATH` | **Closed**: Seatbelt is the macOS default; `BOT_SWARM_SANDBOX_BACKEND=nono` selects nono. |
| 7. nono ignores the deny list | **Was already fixed** on `main` during this spike (per-run nono profile). The finding described older code. |
| 8. Shared `/private/tmp` | **Closed.** The shared directory is no longer granted. Each session has its own temp directory, and `CLAUDE_CODE_TMPDIR` points `claude` at it. |
| 9. Host-side git hardening | **Closed for Bot Swarm's own git:** every host-side git command runs with hooks and `core.fsmonitor` off (`HOST_GIT_HARDENING`), and `hooks` is read-only for the Bot. `.git/config` stays writable so that Bots can push and branch; a guard warns the user when a turn adds a config key that runs a program. |

### About `nono`

- Version 0.74.0 is eight releases behind (0.82.0, 2026-11-14). The project has 15 security advisories, and several fixes landed in 0.78 to 0.81 (*source*).
- Its own `SECURITY.md` says the guarantees are "not yet stable" and advises against production use (*source*).
- Runtime elevation (`--capability-elevation`) is Linux only. On macOS the documented answer is "restart with a wider grant" (*source*).
- It has no SSH agent broker. Its HTTP credential proxy is good, and the `nono-proxy` crate can run in-process (*source*).
- Proxy mode (`--allow-domain`) does close Unix sockets, and `--allow-unix-socket` opens one socket (*tested*).

**Decision (2026-12-01):** the built-in Seatbelt generator is the macOS backend. The design stays layered so that a switch to `nono` is a backend change only (section 2.1).

### 2.1 Layers That Keep the Backend Replaceable

> **Superseded.** The security layer is now designed around sandbox extensions. See [`res-4-sandbox-extensions-design.md`](./res-4-sandbox-extensions-design.md). The four changes below remain valid as task `T10.0` of that note.

The `SandboxRunner` trait and `SandboxSpec` already separate policy from enforcement. Three things are missing.

| Layer | Owns | Rule |
| :--- | :--- | :--- |
| **1. Policy** (`SandboxSpec`) | What the session may do, in backend-neutral terms | No Seatbelt or nono word appears here. |
| **2. Backend** (`SandboxRunner`) | How one kernel mechanism enforces the spec | A backend refuses a spec that it cannot enforce in full. |
| **3. Brokers** (ssh-agent, HTTP gateway, askpass, MCP) | Secrets and approvals, outside the sandbox | A broker reaches the session only through a socket and environment variables listed in the spec. |

Changes needed:

1. **Extend the spec with neutral fields.** The tightened profile needs concepts that the spec cannot express today:
   - `network`: `Blocked`, `ProxyOnly { port }` or `Open`, in place of `allow_network: bool`.
   - `unix_sockets`: the list of sockets the session may connect to. Everything else is denied.
   - `env_policy`: start empty and pass an allowlist, in place of "inherit and remove".
   - `host_services`: named switches such as `clipboard` and `keychain`, off by default. Seatbelt maps them to mach rules. Another backend maps them its own way.
2. **Add a capability report to each backend.** For example `enforces_denied_paths`, `filters_unix_sockets`, `filters_host_services`, `live_fs_grants`. Before each spawn, the runner compares the spec with the report and fails closed on a gap. Today the `nono` backend silently drops `denied_paths`; this check makes that an error.
3. **Make the backend an explicit setting.** `sandbox.backend = seatbelt | nono | landlock`, with `seatbelt` as the macOS default. Remove the choice by `PATH`.
4. **Turn the probes into a conformance suite.** The checks in `res-4-probes/` become one test set that runs against every backend: no ungranted socket, no clipboard, no denied path inside a grant, broker socket reachable, git runs. A backend is ready when it passes.

With these four, a later move to `nono` means: write the translation from the spec to nono arguments (or to the `nono` crate), pass the suite, change the setting. The brokers do not change, because they only need "this socket is reachable", which both backends can grant (*tested*: `--allow-unix-socket`).

One limit: the suite cannot run inside another Seatbelt sandbox, because macOS forbids nesting (`RES-2`).

---

## 3. The Two Models

| | **A. Broker the user's credentials** | **B. Bot-owned identity** |
| :--- | :--- | :--- |
| Setup effort for the user | None: existing keys and tokens work | One step per credential: register the Bot's public key or token |
| Scope | Everything the user's key can reach | Exactly what the user registered (one repo, one server) |
| Audit trail | Actions look like the user | Actions name the Bot |
| Revocation | Revoke the user's own key | Delete one Bot key |
| Move a Bot to another node | Not possible: secrets stay on the user's machine | Possible: vault entries move with the Bot |
| Per-project isolation | Weak | Natural: one key per project |
| Cost to build | Low | SSH: low. HTTP: high (GitHub App or machine user) |
| Main risk | Wide blast radius | Key sprawl, and node sync must be encrypted |

Facts that shape model B (*source*):

- A GitHub deploy key belongs to exactly one repository, has no expiry, and is read-only by default. This fits "one key per project". Organisations can disable deploy keys.
- GitHub permits one free machine account per person, and a human must create it.
- GitHub App installation tokens give a real Bot identity, scoped per repository, with a one-hour life. But minting needs the App's private key, so a desktop app cannot ship one shared App. Each user would create an App, or we would run a backend.
- The device-flow user token is the easiest GitHub sign-in, but it acts as the user. It is model A.
- No API creates fine-grained personal access tokens. The user must paste them.
- Products that give the agent its own identity: Copilot coding agent, Cursor cloud agents, Devin. Products that borrow the user's: Claude Code on the web, Docker Sandboxes.

**Conclusion:** model B is the better end state for SSH, and it is cheap there. For HTTP tokens it is not worth the cost in v1. The vault record must carry an owner field from the start, so that both models coexist:

```text
credential = { owner: bot | project | user-linked, kind: ssh-key | http-token | cloud | password,
               sinks: [hosts or host+path rules], approval: never | first-use | every-use }
```

Portability then becomes a vault-sync problem (Phase 8 federation), not a sandbox problem.

---

## 4. Design per Secret Class

### 4.1 SSH and git over SSH — reliable, tested

Core runs one ssh-agent per Bot outside the sandbox. The key comes from the vault and never touches the Bot's disk. The sandbox gets the socket and three generated public files.

*Tested* in `probe-brokered-ssh.sh` under a tightened profile:

| Check | Result |
| :--- | :--- |
| `ssh` to a test server through the broker socket | Works |
| `git push` over SSH to a bare repository | Works |
| Read the private key file | Blocked |
| Ask the agent for the key | The agent returns the public key only. The protocol has no export operation. |
| Key added with `ssh-add -h <server A>`, used for server B | Refused by the agent |
| Your real ssh-agent and the Docker socket | Blocked |

What Core must supply, because `~/.ssh` is denied:

- `SSH_AUTH_SOCK` that points to the Bot's own socket.
- A generated `ssh_config` and `known_hosts` (public data), passed with `core.sshCommand`.
- `GIT_CONFIG_GLOBAL` that points to a Bot-owned git config. This also gives the Bot its own commit author.
- The real `git` binary on `PATH` (`xcrun -f git`) and read access to the developer directory.

Limits:

- A destination constraint limits a key per **host**, not per repository. A user key approved for `github.com` reaches every repository of the user. Per-repository scope needs a deploy key (model B).
- `git commit -S` through a constrained key does not work.
- The stock `ssh-agent` gives no prompt text and no audit record. A custom agent can read the target host from each request (`session-bind@openssh.com`), show "Bot X wants to sign for github.com", and write the audit log. The `ssh-agent-lib` crate has an example for this (*source*).

**Plan:** start with the stock `ssh-agent` and `ssh-add -h`. It needs no new cryptographic code. Replace it with a custom agent when approvals and audit are needed.

### 4.2 Git over HTTPS and tools with a base URL — reliable, gateway exists

The existing gateway (`http_injector.rs`, `/proxy/https/<host>/…`) already injects a secret for an allowed host and rejects other hosts. It is tested but not connected to CLI sessions (*code*).

- **Git:** set `url."http://127.0.0.1:<port>/proxy/https/github.com/".insteadOf "https://github.com/"` in the Bot's git config. Git then talks plain HTTP to Core, and Core adds the token. No certificate work is needed.
- **SDKs and CLIs with a base URL** (`ANTHROPIC_BASE_URL`, `OPENAI_BASE_URL`, npm `registry`): same pattern.
- **Gap:** the gateway buffers whole bodies. Clone and push need streaming. Not tested in this spike.

### 4.3 `gh` — reliable through a broker socket, tested

`gh` has a config key `http_unix_socket`. With it, `gh` sends every API request as **plain HTTP** over that socket and leaves TLS to the other end. So the broker can inject the token with no TLS interception and no certificate work.

*Tested* in `probe-gh-unix-socket.sh` with the Homebrew `gh` (built with Go 1.26.4) and a fake broker:

```text
gh output: {"login":"broker-injected-identity"}
RECEIVED plaintext: GET /user HTTP/1.1
   Host: api.github.com
   Authorization: token BS_PLACEHOLDER_not_a_token
```

Setup for a Bot:

- `GH_CONFIG_DIR` points to a Bot-owned directory. Its `config.yml` holds `http_unix_socket: <broker socket>`.
- `GH_TOKEN` holds a placeholder. `gh` needs some value to treat itself as signed in.
- The broker socket is in the spec's `unix_sockets` list.
- The broker reads the `Host` header, replaces `Authorization` with the real token for GitHub hosts only, and forwards over TLS. It rejects every other host.

The real token still has to exist outside the sandbox: the proxy needs something to inject. The Bot never holds it.

**Decision (2026-12-01):** the goal for now is that the token does not leak. By default the Bot acts under the user's own `gh` login, and the user is told so. For narrower access, the user creates a Bot token on GitHub and stores it for that Bot.

Limits:

- Hiding the token does not limit what the Bot can *do* with it. The broker should also apply method and path rules (for example: only repositories of this project), or the token itself must be narrow (a fine-grained token).
- `gh` commands that push or clone call `git`. Those go through the SSH broker (4.1) or the git gateway (4.2), not through this socket.
- Not tested: large uploads (`gh release upload`), GraphQL, `gh auth status`, and features that open WebSockets (Codespaces).

### 4.4 Cloud CLIs and other fixed-host tools — fragile

A tool that calls a fixed HTTPS host and has no socket or base-URL setting needs a TLS-intercepting proxy to swap a placeholder for the real token.

- The tool must trust our certificate authority. Node reads `NODE_EXTRA_CA_CERTS`. Go binaries built before Go 1.27 on macOS use only the system trust store (*source*). So a reliable setup must add the authority to the user trust store, which is a heavy step.
- Each secret must be bound to its host and path. Docker fixed a credential-theft flaw of this kind in 2026 (*source*).
- Claude Code's local version of this (`sandbox.credentials` with `mask`) is still marked experimental (*source*).

**Plan for v1:** do not intercept TLS. Use short-lived credentials for these tools and say plainly that the Bot can read them. Add interception later, probably with the `nono-proxy` crate.

**Cloud CLIs:** AWS `credential_process`, `CLOUDSDK_AUTH_ACCESS_TOKEN` and kubectl exec plugins all accept short-lived credentials from a host-side helper (*source*). The long-lived secret stays outside. The short-lived one still enters the sandbox.

### 4.5 `sudo` and passphrases

The `SUDO_ASKPASS` broker exists (`askpass.rs`). Add per-request approval in the trusted window. No new research needed.

### 4.6 Egress control

"Use without read" protects the secrets. It does not protect the workspace: an open network lets a Bot send source code anywhere. Every product in the survey ends up with a host-side proxy and a domain allowlist (*source*). Known limits of an allowlist: exfiltration through an allowed domain (for example a gist on `github.com`), domain fronting, and DNS lookups unless the proxy resolves names itself.

---

## 5. How a Bot Asks for More Access

| Request | Live approval possible? | Mechanism |
| :--- | :--- | :--- |
| New folder (read or write) | **No**, restart needed | Seatbelt and Landlock cannot widen a running sandbox. |
| New network host | Yes | The proxy holds the connection while the user decides. Codex and Claude Code do this. |
| New SSH host | Yes | A custom agent holds the sign request while the user decides. |
| New secret | Yes | `PolicyGate::on_secret_request` plus the trusted window. |

Proposed flow for a folder:

1. The Bot gets "Operation not permitted". The system preamble tells it to call the Core MCP tool `access.request { path, mode, reason }`.
2. Core shows the request in the trusted approval window (the same kind as `core-approval://`). The Bot cannot draw or answer it.
3. The user picks a scope: this session, this Bot, or this project.
4. Core stores the grant and restarts the CLI with `--resume`. The executor already does this for live steering (`MAX_STEER_RESTARTS`), so the loop exists.

Rules:

- A request can never unlock an entry of the deny list. Only Settings can.
- Sessions started by an external trigger get no prompt. Their requests are queued and denied by default.
- `PolicyDecision::RequireUserApproval` exists but is treated as a denial today (*code*: `bs-mcp/src/tools.rs`). This task makes it real.

On Linux, nono can inject a file descriptor through `seccomp-notify` without a restart (*source*). Treat that as an optimisation, not as the design.

---

## 6. Proposed Tasks

The task list moved to [`res-4-sandbox-extensions-design.md`](./res-4-sandbox-extensions-design.md) §10, where it follows the extension design.

---

## 7. Not Verified

This list is from the spike (2026-12-01). The implementation that followed has its own list: [`res-4-sandbox-extensions-design.md`](./res-4-sandbox-extensions-design.md) §11a.

- Whether `github.com` accepts destination-constrained keys in practice. A third-party measurement says it advertises the needed extension. The first hop does not need server support, so this should work. Test with a real deploy key.
- Git clone and push through the existing HTTP gateway.
- Findings 8 and 9 in section 2 come from the code, not from a test.
- The probes used a hand-written copy of the Seatbelt profile, not a profile captured from a live Bot Swarm session.
- Linux: nothing was run. The Linux statements come from nono documents.

## 8. Main Sources

- OpenSSH agent restriction: <https://www.openssh.org/agent-restrict.html>
- Claude Code sandboxing: <https://code.claude.com/docs/en/sandboxing>, <https://www.anthropic.com/engineering/claude-code-sandboxing>
- Codex sandbox: <https://openai.com/index/inside-the-codex-sandbox/>
- Docker Sandboxes credentials: <https://docs.docker.com/ai/sandboxes/security/credentials/>
- nono: <https://nono.sh/docs/cli/features/credential-injection.md>, <https://nono.sh/docs/cli/features/supervisor.md>, <https://github.com/nolabs-ai/nono/security/advisories>
- GitHub deploy keys and App tokens: <https://docs.github.com/en/authentication/connecting-to-github-with-ssh/managing-deploy-keys>, <https://docs.github.com/en/rest/apps/apps#create-an-installation-access-token-for-an-app>
- `gh` Keychain storage: <https://github.com/cli/cli/issues/7123>
- GitSpawn: <https://labs.cloudsecurityalliance.org/research/csa-research-note-gitspawn-ai-coding-agent-rce-20260903-csa/>
- Exfiltration through allowed domains and DNS: <https://embracethered.com/blog/posts/2025/claude-abusing-network-access-and-anthropic-api-for-data-exfiltration>, <https://embracethered.com/blog/posts/2025/claude-code-exfiltration-via-dns-requests>
- `ssh-agent-lib`: <https://crates.io/crates/ssh-agent-lib>
