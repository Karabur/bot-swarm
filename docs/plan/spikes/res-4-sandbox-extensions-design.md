# Design Note: The Security Layer and Sandbox Extensions

- **Date:** 2026-12-01
- **Status:** implemented on macOS (2026-12-02). Section 11a says what is built, where it differs from this design, and what is not verified.
- **Basis:** [`res-4-sandbox-and-secret-access-report.md`](./res-4-sandbox-and-secret-access-report.md). This note replaces its section 2.1 and its task table.

---

## 1. Decisions Recorded

1. The macOS backend is the built-in Seatbelt generator. `nono` stays a possible backend.
2. Security features live in a separate **security layer**. Features plug into it as **sandbox extensions**.
3. v1 ships built-in extensions only: `git`, `ssh`, `docker` and `gh`.
4. Later, third parties and the user can add or change extensions, the same way they change skins and plugins.
5. For `gh`, the goal now is: the token does not leak. A Bot acts under the user's own `gh` login, and the user is told so. For narrower access, the user creates a Bot token on GitHub.

---

## 2. Shape

```mermaid
flowchart TD
    RT["Runtime (executor)"] -->|"session context"| K
    subgraph SL["Security layer (new crate bs-security)"]
        K["Kernel: base profile, merge, fixed rules, grants, requests"]
        E1["ext: git"] --> K
        E2["ext: ssh"] --> K
        E3["ext: gh"] --> K
        E4["ext: docker"] --> K
        E5["ext: third-party (later)"] -.-> K
    end
    K -->|"SandboxSpec (neutral)"| BE["Backend: Seatbelt | nono | Landlock (bs-sandbox)"]
    K -->|"broker plan"| BR["Broker primitives (bs-vault): ssh agent, HTTP injector, socket filter, askpass"]
    BR -. "sockets only" .-> BE
```

Four parts, each replaceable alone:

| Part | Job | Knows about |
| :--- | :--- | :--- |
| **Kernel** | Builds the base profile, merges what extensions contribute, enforces fixed rules, stores grants, routes access requests | Extensions as a list. No tool names. |
| **Extension** | Knows one tool family. Says what that tool needs and how to give it safely | Its own tool only |
| **Broker primitive** | Holds a secret outside the sandbox and performs one kind of action with it | Secrets. No tool names. |
| **Backend** | Turns the neutral spec into kernel rules | The operating system only |

The short rule: **extensions wire, brokers hold, the kernel decides, the backend enforces.**

---

## 3. The Kernel

The kernel is not extensible. It is the part a reviewer must trust.

**Base profile.** A session with no extension gets only this:

- Read: system paths. Read and write: the workspace and a private session directory.
- Network: the mode of the session (`Blocked`, `ProxyOnly` or `Open`). IP only.
- No Unix socket. No host service (clipboard, Keychain). An empty environment plus a fixed allowlist (`PATH`, `HOME`, `TMPDIR`, `LANG`, `TERM`).

So without the `ssh` extension, no ssh-agent is reachable. Without the `docker` extension, no Docker socket is reachable. A tool is closed until an extension opens it.

**Fixed rules.** The kernel applies these after every merge. No extension can override them:

1. The core deny list (vault, `state.db`, packages, sibling Bot workspaces) and the deny list from Settings always win.
2. An extension gets only what its approved manifest allows (its ceiling).
3. A Unix socket must be inside the session's own run directory. A socket elsewhere needs a named entry in the manifest ceiling and user approval.
4. An extension never receives secret bytes. It passes a `SecretRef` to a broker primitive.
5. If two extensions set the same environment variable or the same generated file, the session does not start.
6. If the backend cannot enforce a field of the final spec, the session does not start.

**Provenance.** The kernel tags every rule in the final spec with the extension that asked for it. Settings can then answer "why can this Bot reach X?", and the audit log can name the extension.

---

## 4. The Extension Contract

Built-in extensions are Rust. Later extensions are packages. Both use the same contract, so built-ins get no private door.

```rust
// The design sketch. The built trait is in `crates/bs-security/src/contract.rs`.
pub trait SandboxExtension: Send + Sync {
    fn manifest(&self) -> &ExtensionManifest;
    /// Is this extension useful here? (for example: is `docker` installed, is this a git repo)
    fn detect(&self, ctx: &SessionSecurityContext) -> Applicability;
    /// What the session needs. Pure: no side effects, no secrets.
    fn prepare(&self, ctx: &SessionSecurityContext, host: &dyn ExtensionHost)
        -> Result<Contribution, ExtensionError>;
    /// Decide an access request that belongs to this extension.
    fn decide(&self, req: &AccessRequest, ctx: &SessionSecurityContext) -> Decision;
    /// Checks that prove the extension's promise (run by the conformance suite).
    fn self_test(&self) -> Vec<ProbeSpec>;
}

pub struct Contribution {
    pub fs: Vec<FsRule>,                 // read / write / deny, by path
    pub env: BTreeMap<String, String>,   // values are public; never a secret
    pub path_prepend: Vec<PathBuf>,
    pub network: Vec<NetRule>,           // host[:port] the session may reach
    pub files: Vec<GeneratedFile>,       // config files, written by the kernel into the session dir
    pub brokers: Vec<BrokerSpec>,        // which primitive to start, with which SecretRef and rules
    pub notices: Vec<UserNotice>,        // shown to the user in the trusted window
    pub preamble: Option<String>,        // told to the Bot: what works, how to ask for more
}
```

`ExtensionHost` is the only way an extension talks to Core. It gives: settings of this extension, the session directory, lookups for host binaries, and `SecretRef` handles by name. It does not give secret values, file access, or process spawn.

`Decision` is `Allow`, `Deny`, `AskUser { prompt }` or `NotMine`.

**Manifest.** An extension uses the existing `manifest.toml` contract with a new kind:

```toml
id = "bundled.sandbox.ssh"
kind = "sandbox-extension"
version = "1.0.0"
api_version = 1

[settings.allowed_hosts]             # rendered by the Skin SDK, like any plugin setting
type = "string_list"
default = []
label = "Hosts this Bot may reach over SSH"

[ceiling]                            # the most this extension may ever contribute
brokers = ["ssh_agent"]
secrets = ["ssh-key"]                # kinds, not names
env = ["SSH_AUTH_SOCK", "GIT_SSH_COMMAND"]
net = ["*:22"]
fs_read = ["$SESSION_DIR"]
```

---

## 5. Broker Primitives

Core owns a small fixed set. Extensions choose and configure them. They cannot add one.

| Primitive | What it does | Exists today |
| :--- | :--- | :--- |
| `ssh_agent` | One agent socket per session. Keys from the vault, limited to listed hosts. | No. Tested with stock `ssh-agent` in the spike. |
| `http_injector` | Listens on localhost TCP or a Unix socket. Adds a secret to requests for listed hosts, with method and path rules. Rejects other hosts. | Yes, TCP only (`http_injector.rs`). Not connected to CLI sessions. |
| `socket_filter` | Sits between the session and a host Unix socket that speaks HTTP. Allows, rewrites or rejects each request by rule. | No |
| `askpass` | Answers a password prompt after user approval. | Yes (`askpass.rs`) |

A new kind of secret use means a new primitive in Core, with a review. This is deliberate: primitives are the only code that touches secret bytes.

---

## 6. Built-in Extensions

Each extension is one module with its own settings, tests and probes. It depends on the contract only, not on another extension's code. Where one needs another, the manifest says so (`uses = ["ssh"]`).

### 6.1 `git`

| | |
| :--- | :--- |
| **Purpose** | Git works in the sandbox, for any git host, and cannot be turned into an escape. |
| **Contributes** | The real `git` binary on `PATH` and read access to the developer directory. A Bot-owned git config through `GIT_CONFIG_GLOBAL` (author name of the Bot). Write access to the repository's git directory, also when the session runs in a linked worktree. A deny-write rule for the `hooks` directory. |
| **Bot can** | Commit, branch, merge, pull, push, and add worktrees (inside the workspace or its temp directory). |
| **Config guard** | `.git/config` stays writable, because normal work writes it. Before and after each turn the runtime lists the config keys that run programs (`core.fsmonitor`, `core.hooksPath`, `!` aliases, filters). A new one gives the user a security notice. |
| **HTTPS remotes** | For each configured host: an `insteadOf` rule that sends git to an `http_injector`, which adds the token. |
| **SSH remotes** | `uses = ["ssh"]`. It sets `core.sshCommand` to the config that the `ssh` extension generates. |
| **Host side** | It also owns a helper that builds hardened git commands (`core.fsmonitor=false`, no hooks). All Core code that runs git on a Bot-writable repository must use it. |
| **Limit** | The config guard warns after the fact; it does not prevent. Hook installers (`pre-commit install`) fail, because `hooks` is read-only. |

### 6.2 `ssh`

| | |
| :--- | :--- |
| **Purpose** | `ssh`, `scp`, `rsync` and git over SSH work. The key never enters the sandbox. |
| **Contributes** | An `ssh_agent` broker. `SSH_AUTH_SOCK`. A generated `ssh_config` and `known_hosts`. Port 22 for the allowed hosts. |
| **Key source** | Three scopes in the vault: a global key, one key per project, one key per Bot. A session gets its Bot's key, its project's key and the global key, and no other. Linking a key from the user's own agent comes later, with the custom agent. |
| **Key management** | The trusted **SSH Keys** window: create, replace and delete a key per scope, and copy its public key. |
| **Requests** | A new host returns `AskUser`. With the custom agent, the approval is live. |
| **User notice** | "This Bot can open SSH sessions to: `<hosts>` with key `<fingerprint>`." |
| **Limit** | No host limit yet: a key works on every host where the user registered its public key. Known hosts are trusted on first use and kept per session. |

### 6.3 `gh`

`gh` is not git: it calls the GitHub API with its own login. A separate extension lets the `git` extension stay neutral about hosts.

| | |
| :--- | :--- |
| **Purpose** | `gh` works. The token does not leak. |
| **Contributes** | A Bot-owned `GH_CONFIG_DIR` whose `config.yml` sets `http_unix_socket` to an `http_injector` socket. A placeholder `GH_TOKEN`. |
| **Token source, default** | The user's own `gh` login. Core reads it outside the sandbox when the broker starts (`gh auth token`) and keeps it in memory only. |
| **Token source, narrow** | A Bot token that the user created on GitHub and stored in the vault for this Bot or project. |
| **User notice** | "This Bot uses GitHub as **you** (`<login>`), with every right of your `gh` login. To limit it, add a Bot token." Shown when the extension is enabled for a Bot, and in Settings while the default source is in use. |
| **Shares with `git`** | If enabled, the same token serves `https://github.com` remotes through the `git` extension's injector. |
| **Limit** | The Bot cannot read the token, but it can do everything the token allows. |

### 6.4 `docker`

Access to the Docker socket equals access to the host. So this extension is **off by default**, and its design is the least proven. Nothing here was tested in the spike.

| Mode | What the Bot gets |
| :--- | :--- |
| `off` (default) | No socket. `docker` commands fail with a clear message from the preamble. |
| `filtered` | `DOCKER_HOST` points to a `socket_filter` broker in front of the real socket. |

Rules of the filter in `filtered` mode:

- Bind mounts only from paths that the session may already read or write. Never the Docker socket itself.
- No `privileged`, no added capabilities, no host network, host PID or devices.
- Every container, network and volume gets a session label. The Bot sees and controls only objects with its own label.
- No swarm, plugin or system-wide prune calls.
- Private image pulls: the filter adds the registry credential. `DOCKER_CONFIG` points to an empty Bot-owned directory.

Known weak points:

- A container has its own network path. It does not pass through the session's egress rules.
- Filters that inspect request bodies have been bypassed before (Docker authorization plugins, CVE-2024-41110). The filter must parse strictly and reject what it does not understand.
- `docker build` runs arbitrary steps in the daemon.

A stronger later option is a separate Docker engine per Bot in its own virtual machine, with only the workspace shared. It costs memory and setup.

---

## 7. A Session, Step by Step

1. The runtime gives the kernel the session context: Bot, project, session kind, trigger origin, workspace, stored grants.
2. The kernel picks the enabled extensions. An extension must be enabled at node level, and by the project or the Bot. `project.toml` and `bot.toml` are hash-pinned, so an edit in the repository cannot enable one silently.
3. The kernel calls `detect`, then `prepare`, on each one.
4. The kernel checks each contribution against the ceiling and the fixed rules, then merges.
5. The kernel writes the generated files and starts the brokers. Brokers live as long as the session.
6. The kernel hands the `SandboxSpec` to the backend. The backend checks that it can enforce every field, then starts the CLI.
7. At session end, the kernel stops the brokers, revokes the leases and deletes the session directory.

**Access requests.** The Bot calls the Core MCP tool `access.request`. The kernel asks each extension's `decide` until one claims it. Paths belong to the kernel itself.

| Request | Owner | Takes effect |
| :--- | :--- | :--- |
| Folder | Kernel | After a restart of the CLI with `--resume` |
| Network host | Kernel (egress proxy) | Live |
| SSH host | `ssh` | Live with the custom agent; restart before that |
| Git remote or local config change | `git` | Core applies the change outside the sandbox |
| Docker action that the filter rejects | `docker` | Live |

Every `AskUser` goes to the trusted approval window. A request can never unlock an entry of the deny list. Sessions that an external trigger started get no prompt.

---

## 8. Third-Party and Ad Hoc Extensions (Later)

The contract in section 4 is the public surface. A package extension has two parts:

- **`manifest.toml`** with `kind = "sandbox-extension"`, settings and the ceiling.
- **`extension.js`**, run in the existing QuickJS runtime. It exports `detect`, `prepare` and `decide` as pure functions: context in, JSON out. It has no file, network or process access.

The kernel validates the JSON against the contribution schema and cuts it to the ceiling. So the worst a hostile extension can do is ask for everything in its ceiling, and the user approved that ceiling.

Rules for this tier:

- It uses the same three overlays as other packages (bundled, imported, `packages/local/`) and the same approval gate (`SEC-U1`).
- The approval window shows the **ceiling delta** in plain words: new brokers, secret kinds, sockets, hosts and paths.
- A Bot may propose a new or changed extension through a `ChangeRequest`. It can never apply one. The packages directory stays denied to every Bot.
- A sandbox extension is the most powerful package kind. It is never enabled by import alone, and Settings marks it apart from skins and plugins.
- An extension cannot add a broker primitive, change a fixed rule, or touch another extension's files.

A purely declarative form (manifest only, with a static `[contribute]` table) covers simple cases such as "let this Bot reach `api.linear.app` with secret X". It needs no script.

---

## 9. Crate Layout

| Crate | Holds |
| :--- | :--- |
| `bs-sandbox` | Backends only: `SandboxSpec` (neutral), `SandboxRunner`, capability report, Seatbelt, nono, Landlock. |
| `bs-vault` | Secret store, leases, scrubber, and the broker primitives. |
| `bs-security` (new) | Kernel, extension contract, grant store, request routing, and `extensions/{git,ssh,gh,docker}`. |
| `bs-plugins` | Loader for `kind = "sandbox-extension"` packages (later). |
| `bs-runtime` | Calls `bs-security` in place of today's hand-built path lists in `executor.rs` and `config.rs`. |

---

## 10. Tasks

| Task | Content | Depends on |
| :--- | :--- | :--- |
| `T10.0` | **Neutral spec and backend check.** New spec fields (network mode, Unix sockets, environment allowlist, host services). Capability report with a fail-closed check. Explicit backend setting, Seatbelt default on macOS. | — |
| `T10.1` | **Kernel.** `bs-security` crate: base profile, contract types, merge, fixed rules, provenance, session directory. Move the path logic out of `executor.rs`. With no extension enabled, the holes from the spike are closed. Conformance suite from the probes. | `T10.0` |
| `T10.2` | **`git` extension**, HTTPS part without a token, plus the hardened host-side git helper. | `T10.1` |
| `T10.3` | **`ssh_agent` primitive and `ssh` extension.** Bot-owned keys, key screen in the UI, owner field on vault records. | `T10.1` |
| `T10.4` | **`http_injector` for sessions.** Unix-socket listener, method and path rules, streaming. Then the **`gh` extension** with the user notice, and token injection for git over HTTPS. | `T10.2` |
| `T10.5` | **Access requests.** MCP tool, `decide` routing, trusted window, grant store with scopes, restart with resume. | `T10.1` |
| `T10.6` | **Egress proxy** with a domain allowlist and live host approval. | `T10.4` |
| `T10.7` | **`socket_filter` primitive and `docker` extension** (`filtered` mode). | `T10.1` |
| `T10.8` | **Custom SSH agent**: link a user key, per-host approval, audit. | `T10.3`, `T10.5` |
| `T10.9` | **Package extensions**: manifest kind, QuickJS loader, ceiling delta in the approval window, declarative form. | `T10.1`, `T10.5` |

`T10.0` and `T10.1` fix the current product and are useful with no extension at all.

---

## 11. Open Points

1. **`.git/config` (decided 2026-12-02).** It stays writable so that Bots can push, branch, merge and use worktrees. A guard reports new config keys that run programs. Only `hooks` is read-only.
2. **Reading the user's `gh` token.** `gh auth token` run by Core is simple. It means Core touches the user's Keychain entry at each session start.
3. **Docker `filtered` mode** is a design only. It needs its own spike before `T10.7`.
4. **Linux.** Landlock cannot deny a path inside a grant, and it filters Unix sockets only with extra work. The capability check will reject some specs there until the Linux backend grows.

---

## 11a. Implementation Status (2026-12-02)

| Task | State | Notes |
| :--- | :--- | :--- |
| `T10.0` | Done | New spec fields, capability report, fail-closed check, Seatbelt default. The network has three states now: blocked, open, and loopback only (for proxy mode). |
| `T10.1` | Done | `bs-security` crate: kernel, contract, fixed rules, provenance, generated files, broker plan, grants, settings. Wired into every CLI turn. |
| `T10.2` | Done | `git` extension, config guard, hardened host-side git, and git over HTTPS through the session gateway. |
| `T10.3` | Done | Key store with three scopes, `ssh` extension, trusted SSH Keys window. |
| `T10.4` | Done | Session gateway (`http_injector`), `gh` extension, GitHub token store with three scopes, fallback to the user's own `gh` login. |
| `T10.5` | Done | MCP tools `access.request` and `access.status`, grant store with scopes, restart of the CLI after a folder grant, trusted Access window, headless commands. |
| `T10.6` | Done, off by default | Proxy network mode: loopback-only sandbox, the gateway as proxy, allowlist, live approval of a new host. The node default stays `open` until `codex` and `agy` are tested with it. |
| `T10.7` | Done, off by default | `socket_filter` broker for the Docker Engine API and the `docker` extension. |
| `T10.8` | Done | Agent proxy in front of the stock agent: host of each signature, per-host approval, audit, linked user keys. |
| `T10.9` | Done | Package kind `sandbox-extension`: declarative form, script form, ceiling delta in the approval window, extension secrets. |

### How the built layer differs from the sections above

- **One gateway per session, owned by the kernel (sections 5 and 6).** Extensions do not start their own `http_injector`. They contribute *routes* (`http_routes`) and network rules, and the kernel starts one gateway with all of them. The gateway has two doors: a Unix socket (for `gh`) and a loopback TCP port. The TCP port serves a URL form `/<token>/https/<host>/…` (for git) and, in proxy mode, the proxy forms. Reason: git and proxies cannot use a Unix socket, and a session should have one port.
- **A secret reference is checked (section 3, rule 4).** A contribution may name only a secret that the host offers to this session for a secret kind in the extension's ceiling. So a package extension cannot name a provider credential.
- **`decide` gets the request only**, not the session context. A request that names an extension goes to that extension; an approved one reaches the extension on the next turn (`extension_grants`).
- **SSH (section 6.2).** The session talks to a proxy agent. It holds no key. Behind it runs a private stock `ssh-agent` (Bot Swarm-owned keys) and, for linked keys, the user's own agent. OpenSSH tells the agent the host key of each connection (`session-bind@openssh.com`), and the stock agent checks the host's signature. The proxy signs only an SSH login for a bound session. So a signature cannot serve another host, and the agent signs no other data (no commit signing). Agent forwarding through a Bot is refused. A grant is per **host key**, not per host name: only the key is proven.
- **Docker (section 6.4).** Builds use the classic builder (`DOCKER_BUILDKIT=0`): the filter cannot inspect a BuildKit session, so it refuses one. Registry credentials are not added by the filter yet. Image removal is refused. `docker compose` may be missing, because the CLI config directory is an empty Bot-owned one.
- **Package extensions (section 8).** The script defines the functions `detect(input)` and `prepare(input)`; there is no `decide` in the script. A request that names the extension always asks the user. Tables are `[ceiling]`, `[detect]`, `[contribute]`. A secret for a package extension lives under the vault prefix `ext.` and has the kind `vault:<name>`; no other vault name is open to packages. The kernel **refuses** a contribution that passes the ceiling (the session does not start); it does not cut it down.
- **Settings.** Extension switches (node, project, Bot), network mode, allowlist and linked keys live in `state.db`, not in `project.toml` or `bot.toml`. A Bot cannot write that file, and each change writes an audit row.
- **Brokers live for one turn.** The runtime starts them before the CLI and stops them when the turn ends. The session directory is not deleted at session end yet.

### Choices made during implementation

- **Linux:** a gap blocks the run, as on macOS (review-3 S-H2). `bwrap` enforces write-denied paths and limits Unix sockets through its mount namespace; Landlock through `nono` cannot, so turns on it are refused. Loopback-only traffic (proxy mode) is not available on Linux yet.
- **Backend setting:** the environment variable `BOT_SWARM_SANDBOX_BACKEND` (`seatbelt` or `nono`, macOS). The separate-user fallback was removed on 2026-12-02; the kernel sandbox is the only guard.
- **Temp directory:** the shared `/private/tmp` is not granted. Each session has its own temp directory, and `CLAUDE_CODE_TMPDIR` points `claude` at it.
- **SSH in proxy mode.** `ssh` cannot use an HTTP proxy. The `ssh` extension adds a `ProxyCommand` helper that opens a tunnel through the gateway's Unix socket, so SSH targets pass the same network rules. The helper is a small Perl script (one process); a shell pipeline could not stop cleanly when the gateway refuses a host. Without `perl`, SSH is not available in proxy mode, and the Bot is told so. A new SSH host then asks twice: once for the network host, once for the use of the key.
- **Proxy mode opens only the gateway port on loopback** (review-3 S-M3). Earlier the whole loopback interface was open, so a Bot could reach the user's local databases, dev servers and model servers. Now the sandbox allows the gateway's TCP port and the ports of local services the user granted (`localhost:<port>`); `NO_PROXY` is `127.0.0.1` only, so `localhost` requests go through the gateway, which asks the user. Trade-off: a test that starts its own server on loopback fails in proxy mode. The proxy needs the session token, so one session cannot use the proxy of another.
- **Socket paths:** `~/.bot-swarm/run/s/<end of the session id>/`. With a very long home path they move to `/private/tmp/bot-swarm-s-<uid>/`.
- **The user's `gh` token** is read with `gh auth token` when a turn starts, outside the sandbox, and kept in memory only (open point 2).
- **Left in the runtime:** the workspace, CLI binary and provider paths are still computed in `executor.rs` and passed to the kernel as base grants.

### Verified by tests on macOS

- The real `claude` CLI reaches its API under the profile, in open mode and in proxy mode (through the gateway).
- Real `git` under Seatbelt: commit, branch, merge, `git worktree add`, a commit from a linked worktree.
- The real `gh` under Seatbelt: `gh api user` over the Unix socket. A local fake upstream sees the real token; the sandbox holds a placeholder.
- Real `git` over HTTPS: the request goes to the gateway and arrives upstream with the credential.
- Proxy mode with real `curl`: a direct outside connection fails, a refused host gets 403, an allowed host passes, an ungranted loopback port is closed and a granted one is open.
- In proxy mode, `ssh` and `git push` over SSH reach the test `sshd` through the gateway tunnel; a host that the network rules refuse fails with a clear message.
- A Bot pushes over SSH to a local test `sshd` through the agent proxy. The proxy saw the server's real host key. A refused host fails. Signing a file through the agent fails.
- The real `docker` CLI against the real daemon (29.10.1) through the filter: `version`, `ps`, and refusals of `--privileged`, a host mount, the host network, host PID, an added capability and swarm. The real socket is not reachable from the sandbox.
- A folder request restarts the turn with the folder; the deny list cannot be asked past; a session that no user started cannot ask.
- A new host in proxy mode waits for the user; a refusal gives 403; an approval holds.
- A package extension is off until switched on; a hostile script that passes its ceiling stops the session; a failing or looping script only switches its own extension off.

### Not verified

- **GitHub itself.** No test talks to github.com. The token path (`gh auth token`, a stored token) and the TLS leg to `api.github.com` are not run by a test. Git **push** over HTTPS (a large streamed body to a real git server) is not tested; only the request head is.
- **A real container run through the Docker filter.** No small image was on the test machine, and the test pulls none. The filter's handling of attach and exec streams is tested against a fake daemon only.
- **`codex` and `agy`** in the closed profile, without the shared `/tmp`, and in proxy mode.
- **The trusted windows** (SSH Keys, Access & Security) were not opened in the running app. Their command logic is tested. The page script of the Access window was run in a scripted DOM for its first five parts; the two parts added last (your own SSH keys, secrets for package extensions) were only checked to parse.
- **Headless:** secrets for package extensions cannot be stored from the command line yet. The settings and grants can.
- **Linked user keys** with a real user agent. The proxy path for them has no end-to-end test.
- **Host key names.** The built-in fingerprints for github.com and gitlab.com come from memory of the published values. A wrong one can only fail to match; check them before relying on the names.
- **Linux.** Nothing was run there.

### Known weak points

- A granted token still does everything the token allows. The gateway hides it; it does not narrow it.
- An allowed host can carry data out (a gist on `github.com`). The allowlist limits where, not what.
- A container has its own network path. It does not pass the session's network rules.
- The Docker filter checks a mount path a moment before the daemon uses it. A Bot could swap a folder for a symlink in between.
- The proxy does not resolve names itself before the allow check against private addresses. A name on the allowlist that points to an internal address would pass.
- The config guard for `.git/config` warns after the fact.

---

## 12. Future Idea: Self-Audit with the Installed AI Providers (recorded 2026-12-01)

Not planned yet. Recorded so that the layer leaves room for it.

Bot Swarm already has signed-in AI providers. It can use them to review its own security surface:

| When | What the audit reads | Question it answers |
| :--- | :--- | :--- |
| A new or changed extension is installed | Manifest, ceiling, script, and the diff to the last approved version | Does the code do only what the manifest says? |
| An update arrives from upstream | The diff of the update | Does it look compromised (supply-chain attack)? |
| A marketplace extension is offered | The whole package | Is it safe to offer to the user? |
| On a schedule | The live security layer: enabled extensions, grants, ceilings, deny lists, recent audit log | Did the setup drift into an unsafe state? |

Constraints to keep when this is designed:

- The audit **advises**. The deterministic approval gate (`SEC-U1`) still decides. A clean audit never approves by itself.
- The audited code is hostile input. It can try to talk the auditor into a clean result. So the auditor runs in the closed base profile, with no extension and no network beyond its provider, and its answer is a fixed schema, not free text.
- Two different providers should agree before a result counts as clean. One compromised or fooled model must not be enough.
- The result appears in the trusted approval window, next to the ceiling delta.

Hooks that this design already offers: provenance on every rule (section 3), the ceiling delta (section 8), and `self_test` probes (section 4).
