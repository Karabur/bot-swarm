# Security positioning: "security in the DNA"

Material for blog posts, X threads and talks. It is not a spec. Every claim below points to the design or code that backs it, so a post never promises more than the product does.

## The problem (the hook for posts)

### 1. Your local agent takes orders from the internet

Source: X post by @superalesha, <https://x.com/superalesha/status/2128120801681375284> (recorded 2026-12-02; the page needs a login, so the text is not copied here).

The point of the post: cloud providers and online services send content that contains prompt injections to the agent on your machine. The agent reads a web page, an email, an issue, an API response or a tool result, and that text tells it what to do next. A typical local agent runs with full access: your files, your shell, your SSH keys, your cloud tokens, your browser sessions. One injected instruction is enough to read a secret and send it out.

Nobody can filter all prompt injections today. Any text an agent reads can carry them. So the real question is not "can the agent be tricked?" (it can) but "what can a tricked agent reach?"

### 2. Agents act as you

Most agent setups give the agent the user's own credentials: your `gh` login, your `~/.ssh` keys, your `~/.aws` profile, your OAuth tokens. Then:

- Every action of the agent looks like your action. A commit, a message, a deploy or a deleted bucket carries your name.
- A leaked token is your token, with all your rights, not a narrow token for one task.
- Audit logs on the other side cannot tell you and your agent apart.

This is user impersonation by design, and it is the default in most tools.

## The Bot Swarm answer

**Security in the DNA.** Bot Swarm is built on a zero-trust model. It assumes every agent can be tricked, and it limits what a tricked agent can do. It puts strict limits around each Bot, stops secrets from leaking, and does not let agents act as the user.

We do not claim to stop prompt injection. We make it cheap: a tricked Bot is still inside its box.

### Pillars and what backs them

| Pillar | What it means for the user | Backed by |
|---|---|---|
| **Kernel sandbox for every agent turn** | Each CLI agent (Claude Code, Codex, Gemini/agy) runs inside an OS kernel sandbox (Seatbelt on macOS, Landlock on Linux). It sees only its project and its own Bot memory. If no sandbox is available, the turn fails; Bot Swarm never runs an agent unsandboxed. | `docs/architecture.md` §5.2, `SEC-U2` |
| **Personal data is off limits** | `~/.ssh`, `~/.aws`, `~/.gnupg`, `~/.config/gh`, other Bots' workspaces and Bot Swarm's own state are always denied. A user deny list adds shell history, keychains, browser profiles, Mail/Messages, Documents/Desktop/Downloads. Deny rules win over every grant. Agents cannot edit the list. | `docs/architecture.md` §5.2 |
| **Agents never see real secrets** | Sessions get placeholders like `{{BS_SECRET:slack_token}}`. The core puts the real value only into an approved sink (a host-checked credential gateway, an `ASKPASS` helper, an SSH agent socket), never into the prompt, `argv` or logs. A streaming redactor scrubs output. Target: 0% of vaulted secrets in prompts, transcripts, `argv`, output or PR diffs. | `SEC-U3`, `SEC-S1`, `docs/vision-and-outcomes.md` outcome 4 |
| **No data leak by network** | In proxy mode, all egress goes through a per-session gateway with a domain allowlist. A new host waits for the user's approval; a refused host gets 403. SSH goes through the same gateway. | `docs/plan/spikes/res-4-sandbox-extensions-design.md` (T10.0, T10.4, T10.6) |
| **Bots have their own identity, not yours** | Each Bot has its own git author, and its own SSH keys and GitHub tokens in three vault scopes (global, per project, per Bot). A session gets only its Bot's and project's credentials. Linking a user's own key is an explicit choice, with per-host approval and an audit row for each use. | RES-4 design (T10.3, T10.4, T10.8) |
| **Out-of-AI approval gate** | Agents can ask to change plugins, skins, permissions or config, but only a Core-owned window (or an Ed25519-signed approval from a paired phone) can approve. Agents cannot draw or fake this dialog. | `FR-U10`, `SEC-U1`, `SEC-S3`, `docs/architecture.md` §5.3 |
| **Repo config cannot arm itself** | Trusted `project.toml` / `bot.toml` files are hash-pinned. A `git pull` or a script that edits them cannot add triggers, mounts or permissions until the user confirms. | `docs/architecture.md` §5.2 (config hash-pinning) |
| **Everything is audited** | Every sandbox, access, key and secret change writes an `audit_logs` row. No row holds a key or a token. | `docs/architecture.md` §5.2 and §5.5 (audit) |
| **Peers are paired, not trusted** | Remote nodes and the mobile client connect only after mutual cryptographic pairing (mTLS / Noise or verified Tailscale identity). | `SEC-S4` |

### One-line versions

- "Assume the agent is already compromised. Then build the box."
- "Your agent should have its own keys, not yours."
- "A prompt injection should cost you nothing but a refused request."
- "Secrets go to the wire, never to the model."
- "The AI asks. Only you approve, in a window the AI cannot touch."

## Honest limits (do not over-claim)

Check this list before each post. Update it when the status changes.

- **Prompt-injection policy hooks are pass-through in v1.** The control points exist (`SEC-U4`), but role and taint rules are still research (`RES-1`). Say "limits the damage", not "blocks prompt injection".
- **Inside the box, the agent has full access.** The CLI runs in its own bypass mode, and the kernel sandbox is the only guard. That is the design, but say so plainly.
- **Open network mode exists.** Proxy mode with the allowlist is the strict mode. Do not claim "no egress" for a node in open mode.
- **The user can choose to share their own credentials** (fallback to the user's `gh` login, linked user SSH keys). It is opt-in and audited, but "never uses your credentials" is false as an absolute.
- **Loopback stays open in proxy mode** so Bots can test their own servers. The gateway needs a per-session token, so one session cannot use another's gateway.
- **Containers** started by a Bot have their own network path and do not pass the session's egress rules.
- **Linked user keys** have no end-to-end test with a real user agent yet.

## Post ideas

1. React to the X post: "Your local agent takes orders from the internet. Here is what it can reach." Show a typical agent's reach vs. a Bot's reach (diagram: home directory, keys, network).
2. "Stop giving agents your credentials": per-Bot git author, per-Bot keys and tokens, audit trail that tells you and your Bots apart.
3. "Secrets go to the wire, never to the model": placeholders, the gateway, the redactor.
4. "The approval dialog the AI cannot draw": the out-of-AI approval gate and signed mobile approvals.
5. Demo: run a known prompt-injection page against a Bot in proxy mode and show the refused host and the audit row.
