# Reference Projects & Inspirations

External bot/agent projects worth revisiting for product, UX, workflow, and packaging ideas.

---

## SAMS — "An office for your AI agents"

- **URL:** <https://samsai.co/>
- **Machine-readable surfaces:** <https://samsai.co/llms.txt>, <https://samsai.co/llms-full.txt>, <https://samsai.co/skills.json>, <https://samsai.co/resources.json>, <https://samsai.co/blueprint.md> (every page also has a `.md` twin)
- **What it is:** A macOS (Apple Silicon) desktop app and public skill/blueprint library by Axial Studio that wraps existing local CLI coding agents (Claude Code, Codex) in a visual "one-person office" metaphor—bots at desks organized into departments, overseen by a central coordinator ("Chief").

### Ideas worth drawing inspiration from

1. **Spatial "office / desks" metaphor (Skin idea):**
   - Each role (Release Manager, Content Manager, UI Designer, Test Writer, Red Teamer, etc.) sits at its own desk in one room with glanceable states: actively working, standing up / waiting on your input, or asleep (e.g., *"Asleep since 10:42"*).
   - Direct fit for a custom Bot Swarm desktop skin built on the Skin SDK (alongside the Software Factory and Pixel-Art Heroes concepts in [vision-and-outcomes.md](./vision-and-outcomes.md)).

2. **"Chief" coordinator in the middle of the room:**
   - Sits centrally, listens/talks in real time, keeps unified session history across tools, tells you what is waiting and where, and dispatches new work to the right bot at its desk.
   - Strong parallel to Bot Swarm's **Crewmate** coordinator—worth watching how SAMS handles status roll-ups ("what is waiting and where") and cross-tool history.

3. **Batched approval gates (`/approval-gate`):**
   - Instead of interrupting the operator with dozens of micro-prompts, SAMS queues external/high-risk actions (publishing, spending money, external outreach) and batches them into a few streamlined approval passes per day with an explicit yes/no audit trail.
   - Useful UX inspiration for Bot Swarm's out-of-AI approval queue when multiple background `task` and `automation` sessions request approvals concurrently.

4. **Daily shift report with "witness marks" (`/morning-page`):**
   - A compact ~40-line daily brief for the owner's desk: what needs attention, what worked, what is booked, and what is next.
   - Notably uses **witness marks** to distinguish metrics verified against an actual source/service record from assumed or unverified numbers—great pattern for Bot Swarm's scheduled `automation` summaries and ledgers (e.g., `post-ledger`).

5. **Non-coding operational tracks & portable skills:**
   - Organizes modular skills (`~/.claude/skills/`) into clear tracks beyond just coding: *Marketing office*, *Creative studio*, *Build software*, *Research and taste*, and *Run your agents*.
   - Skills work standalone in plain CLI harnesses and inside the visual office app. Also includes a bootstrap skill (`/office-setup`) that audits connectors/tools and writes baseline rules.
   - Public blueprint chapters and skills are explicitly tagged by proof level (*Measured*, *Design*, *Draft*) so users know what is battle-tested vs. theoretical.

6. **BYO subscriptions positioning:**
   - Explicit product framing: *"sells the office, not the models"*—runs on top of the user's existing Claude/Codex plans with zero extra token markup. Aligns closely with Bot Swarm's "Bring your own agent" highlight.

7. **Agent-first documentation & distribution:**
   - Publishing `/llms.txt`, `/llms-full.txt`, `.md` twins for every web page, and JSON manifests (`/skills.json`, `/resources.json`) lets agents install workflows and read docs directly without scraping HTML. Worth considering for Bot Swarm's own docs, skins, and workflow catalogs later.

---

## TypingMind Custom (TypingMind for Teams)

- **URL:** <https://custom.typingmind.com/>
- **What it is:** A white-label, bring-your-own-keys (BYOK) AI chat workspace for teams, enterprises, and agencies (cloud-hosted or self-hosted via Docker) that centralizes multiple LLM providers, custom AI agents, MCP/plugin integrations, knowledge bases, and enterprise governance behind one customizable frontend.

### Ideas worth drawing inspiration from

1. **Multi-provider BYOK workspace without exposing raw keys:**
   - Connects OpenAI, Anthropic, Google Gemini, Azure OpenAI, AWS Bedrock, OpenRouter, and local endpoints (Ollama/LM Studio) centrally so users get curated models and agents without handling provider API keys directly.
   - Aligns with Bot Swarm's vault/secret-placeholder design and native API harness, and offers a useful model if Bot Swarm later supports shared or multi-user nodes.

2. **Granular, reusable usage limits & cost controls ("Limit Groups"):**
   - Caps message counts, message lengths, and token/character spend across four scopes—global, per-model, per-agent, and per-user—paired with token and cost analytics dashboards.
   - Strong pattern for Bot Swarm budget guardrails on scheduled `automation` and background `task` sessions so a runaway loop cannot silently burn through API quotas.

3. **Multi-mode plugin & MCP model with per-tool toggles:**
   - Supports plugins implemented as sandboxed JavaScript, declarative HTTP Actions (with JMESPath response filtering and separate admin vs. per-user settings), or MCP servers (both a remote MCP store and a local private connector via `npx`/`uvx`/Docker).
   - Lets operators toggle individual tools on or off inside an MCP server to block destructive actions—a clean UX pattern for Bot Swarm's QuickJS plugins and MCP tool permissions.

4. **Scoped Projects & Knowledge Bases with clickable citations:**
   - Projects isolate chat history, custom instructions, files, and model settings per workspace; Knowledge Bases index uploaded documents alongside live connectors (Google Drive, Notion, Confluence, GitHub) and surface clickable source citations in responses.
   - Good UX benchmark alongside Bot Swarm's composable `project.toml` context mounts (local folders, SSH, Google Drive, Linear) and future retrieval/citation views.

5. **Interactive Artifacts & Canvas editor:**
   - Moves iterative writing, code, and UI mockup work out of a linear chat stream into a side-by-side interactive Canvas with live rendering and direct edits.
   - Worth tracking as a Skin SDK surface for reviewing Bot drafts, reports, and generated UI alongside chat.

6. **White-label theming & lightweight UI overrides:**
   - Offers custom domains, branding, welcome messages, color palettes, and custom CSS/HTML/JS injection so teams and agencies can tailor the interface without maintaining a fork.
   - Complements Bot Swarm's Skin SDK: full custom skins cover radical layout changes, while lightweight palette/brand/CSS overlays lower the bar for everyday customization.

7. **GitHub-installable Markdown Skills & portable Agent bundles:**
   - Installs modular Markdown-based AI Skills straight from GitHub repositories and packages custom agents (system instructions, model pairing, scoped knowledge, and plugins) for easy sharing and import/export.
   - Closely parallels Bot Swarm's portable Bot workspaces (`SOUL.md`, `AGENTS.md`, `bot.toml`) and future skill/template catalog UX.
