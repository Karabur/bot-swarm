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
