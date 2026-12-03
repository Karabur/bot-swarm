# Security policy

Bot Swarm runs AI agents on your machine. It gives them secrets and network access through a kernel sandbox, a credential gateway and an approval gate. A bug in these parts can expose your files, keys or accounts. Please report such bugs privately.

## Report a vulnerability

Do not open a public issue for a security bug.

1. Go to the repository on GitHub: **Security** → **Report a vulnerability**. This opens a private advisory that only the maintainers can see.
2. Tell us:
   - the version or commit (`git rev-parse HEAD`, the first item of the tray menu, or `bot-swarm-daemon --version`),
   - the platform (macOS version, or Linux distribution and kernel),
   - the sandbox backend (Seatbelt, `nono` or `bwrap`),
   - the steps to reproduce, and what an attacker gets.
3. If you cannot use GitHub private reporting, open a public issue that asks for a private contact. Do not put details in that issue.

What to expect:

- We reply within 7 days.
- We tell you if we accept the report, and we keep you informed while we fix it.
- We publish an advisory when a fix is available. We credit you in the advisory and in `CHANGELOG.md`, unless you ask us not to.
- Please give us 90 days to fix the bug before you disclose it.

## Supported versions

Bot Swarm has no stable release yet. All versions are `0.x`.

| Version | Supported |
| :------ | :-------- |
| `main` (latest commit) | Yes |
| The latest `v0.x` release tag, when one exists | Yes |
| Older tags and builds | No. Update first. |

After `v1.0.0`, we will fix security bugs in the latest minor release of each supported major version.

## Scope

In scope. These parts hold the security promises of Bot Swarm:

- **Kernel sandbox**: the Seatbelt profile (macOS), `bwrap` and `nono` (Linux). Examples: an agent writes outside its worktree, reads the Bot Swarm home (`~/.bot-swarm`), reaches the network in proxy mode, or escapes through a git hook or the git common dir.
- **Vault and secrets**: the encrypted vault, Keychain storage, secret leases, `{{BS_SECRET}}` placeholders, the output scrubber and the credential gateway. Examples: a secret value reaches an agent, a log or a transcript; a gateway route sends a credential to the wrong host.
- **Approval gate**: config hash pinning, permission and sudo approvals, signed approvals. Examples: a change to `bot.toml` or `project.toml` takes effect without approval.
- **Plugins and skins**: the QuickJS plugin runtime, package import (zip and git), the `skin://` protocol and the IPC commands that skins can call. Examples: a plugin escapes its permissions or its time and memory limits; a skin calls a command that it must not call.
- **Federation and remote access**: pairing tickets, mTLS, peer roles, the admin socket, replicated group chat. Examples: an unpaired device runs an RPC; a peer node acts as an admin client.
- **MCP bridge**: the stdio and Unix socket bridge between agents and the core. Example: an agent reads a group chat that it is not a member of.

Out of scope:

- Bugs in the agent CLIs (`claude`, `codex` and others) or in model providers. Report them to their vendors. A way to make Bot Swarm give such a CLI more access than its policy allows is in scope.
- Prompt injection that stays inside the access that the user granted to the Bot. Open research item `RES-1` tracks this. A prompt injection that gets more access than the Bot has is in scope.
- Attacks that need root or the same OS user as Bot Swarm, outside the sandbox.
- Denial of service by the local user against their own node.
- Debug builds and `cargo run` setups that turn off a guard on purpose.

## Hardening notes

- [`docs/security-hardening-ideas.md`](./docs/security-hardening-ideas.md) lists known limits and ideas.
- On Linux, run the daemon as its own system user. See [Run a headless node as a dedicated user](./README.md#run-a-headless-node-as-a-dedicated-user).
