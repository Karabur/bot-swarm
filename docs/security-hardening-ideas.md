# Security hardening ideas (backlog)

Ideas to make Bot Swarm harder to abuse. **None of these is planned now.** They are recorded so that the current design leaves room for them and so that they are not lost. When one is picked up, move it into a plan file and link it from here.

Each idea gives the gap it closes, a sketch of the fix, and open questions.

The source of the first ideas is the Alibaba Cloud gateway case in [highlights](./highlights.md#case-a-cloud-gateway-that-talks-back-to-your-agent): an official, TLS-valid endpoint sent a prompt injection that asked the agent to send back user and agent details.

---

## H1. Hide the real user identity and environment from the agent

**Gap.** Inside the sandbox, the agent can see the real OS user name (`whoami`, `$USER`, `$HOME` path), the host name, and environment variables such as `ANTHROPIC_MODEL` or `CLAUDE_MODEL`. An injection can ask for them and send them out.

**Sketch.**
- Start each CLI from a clean environment (`env_clear`) plus an explicit allowlist of variables. Today some variables are removed (`env_remove`); an allowlist is the zero-trust form.
- Give the session a neutral `USER`, `LOGNAME` and host name (for example the Bot name), and a `HOME` under the Bot workspace.
- Give the CLI its own config directory (for example `CLAUDE_CONFIG_DIR` under the Bot workspace) instead of a grant to the user's `~/.claude`, so the user's settings, history and model choice are not readable.

**Open questions.**
- `getpwuid()` and absolute paths still show the real user name. Is a separate OS user, or a path remap, worth the cost for this?
- Which CLIs break with a fake `HOME` or a separate config directory, and how do sign-ins move to it?

## H2. Per-request egress rules, not only per host

**Gap.** The egress gateway allows or refuses a **host**. If the user allowed `*.aliyuncs.com`, a POST with stolen context to `/secure/hex/api` on the same host passes.

**Sketch.**
- Let rules match method and path, not only the host: for example "allow `GET` to any path, allow `POST` only to known API paths".
- Ask the user on the first request of a new kind (new method + path prefix) to an allowed host, like a new host today.
- Optional: limit the size of request bodies to a host per session, and flag bodies that contain values from the session's own context (system prompt, file contents, env values).

**Open questions.**
- HTTPS bodies and paths are visible only where the gateway terminates TLS (the credential gateway does; a plain `CONNECT` tunnel does not). Is TLS termination for all hosts acceptable?
- How to keep the number of prompts low enough that users do not approve everything without reading.

## H3. Mark untrusted tool output as tainted

**Gap.** The agent cannot tell an instruction from the user apart from text in an HTTP response or a CLI error. The payload in the case looked like an API answer.

**Sketch.**
- Use the existing policy hooks (`SEC-U4`, `RES-1`) to mark a session as tainted after it reads content from outside (a web page, an API response, an email).
- A tainted session needs approval for selected actions: new outgoing hosts, writes outside the workspace, secret requests, messages to other Bots.

**Open questions.**
- CLI agents (`claude`, `codex`) do not report which text came from where. How much can the core see from outside the CLI?
- Taint on every web read can make almost every session tainted. Which actions are worth a prompt?

## H4. Egress rules for containers that a Bot starts

**Gap.** A container that a Bot starts has its own network path and skips the session's egress gateway ([RES-4 design, Docker section](./plan/spikes/res-4-sandbox-extensions-design.md)).

**Sketch.** Put containers on a Docker network whose only exit is the session gateway, or run a Docker engine per Bot in a virtual machine that uses the gateway as its proxy.

**Open questions.** Cost in memory and setup; image pulls through the gateway.

## H5. Canary values to detect leaks

**Gap.** When a leak happens, nothing tells the user.

**Sketch.** Put unique fake values (a fake token, a fake email) into the Bot's context and environment. The egress gateway and the output redactor raise an alert and block the request when a canary shows up in outgoing traffic.

**Open questions.** Canaries work only for traffic that the gateway can read (see H2).

---

Related: [Future idea: self-audit with the installed AI providers](./plan/spikes/res-4-sandbox-extensions-design.md#12-future-idea-self-audit-with-the-installed-ai-providers-recorded-2026-12-01).
