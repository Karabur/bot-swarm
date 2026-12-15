//! Canonical system preamble builder with environment info, Bot context,
//! sibling Bot handles, and Project-State Hygiene rules (`T3.3`, `FR-U5`).

use bs_proto::{BotId, NodeId, ProjectId};
use bs_storage::{BotContext, MemoryEntry};

/// Canonical Project-State Hygiene instruction injected into Project-bound Bot sessions (`FR-U5`).
pub const PROJECT_STATE_HYGIENE_RULE: &str = "Store durable project decisions, specs, and shared notes in the Project Context (`.bot-swarm/context/` or project docs) via `context.write_project_note` rather than private bot `memory/`, so users and sibling bots share one source of truth.";

/// Memory rule injected into every Bot session: the Bot keeps what it learns in Bot Swarm's
/// memory, not in the agent CLI's own memory, so every harness (Claude, Codex, Gemini, API
/// runners) sees the same memory and the user can read the files.
pub const BOT_MEMORY_RULE: &str = "Use Bot Swarm memory for anything you want to remember \
across sessions: save with the Bot Swarm `memory.append` tool (in Claude Code: `mcp__bot-swarm__memory_append`), \
fix or remove wrong entries with `memory.delete`. Do NOT use your agent CLI's own memory \
(for example Claude Code auto-memory or `CLAUDE.md`/`MEMORY.md` files, Codex memories, Gemini \
`save_memory`/`GEMINI.md`): this Bot can run on other harnesses and models, and only Bot Swarm \
memory is shared by all of them and shown to the user. The entries are plain Markdown files in \
the `memory/` folder of your Bot workspace; the recent ones are part of this prompt.";

/// Summary of a sibling Bot active in the same Project or Global scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiblingBotInfo {
    pub bot_id: BotId,
    pub slug: String,
    pub name: String,
    pub role: Option<String>,
}

/// Inputs required to assemble a Bot session's canonical system preamble.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptContext {
    pub node_id: NodeId,
    pub node_name: String,
    pub os: String,
    pub project_id: Option<ProjectId>,
    pub project_name: Option<String>,
    pub bot_id: BotId,
    pub bot_name: String,
    pub bot_role: Option<String>,
    pub soul_md: String,
    pub agents_md: String,
    pub recent_memories: Vec<MemoryEntry>,
    pub sibling_bots: Vec<SiblingBotInfo>,
    pub project_context_summary: Option<String>,
}

impl PromptContext {
    /// Populates `soul_md`, `agents_md`, and `recent_memories` from a loaded [`BotContext`].
    pub fn with_bot_context(mut self, ctx: &BotContext) -> Self {
        self.soul_md = ctx.soul_md.clone();
        self.agents_md = ctx.agents_md.clone();
        self.recent_memories = ctx.recent_memories.clone();
        self
    }
}

/// Builds the canonical system preamble injected into every Bot session (`FR-U5`).
#[derive(Debug, Default, Clone, Copy)]
pub struct PromptBuilder;

impl PromptBuilder {
    /// Creates a new [`PromptBuilder`].
    pub fn new() -> Self {
        Self
    }

    /// Assembles the canonical system preamble for a Bot session.
    pub fn build_system_preamble(&self, ctx: &PromptContext) -> String {
        let mut sections = Vec::new();

        // 1. Host & Scope Environment Summary
        let mut env_lines = vec![
            "## Environment".to_owned(),
            format!("- Host Node: `{}` ({})", ctx.node_name, ctx.node_id),
            format!("- OS: `{}`", ctx.os),
            format!(
                "- Active Bot: `{}` ({}){}",
                ctx.bot_name,
                ctx.bot_id,
                ctx.bot_role
                    .as_deref()
                    .map(|r| format!(" — {r}"))
                    .unwrap_or_default()
            ),
        ];
        if let Some(proj_id) = &ctx.project_id {
            let proj_label = ctx
                .project_name
                .as_deref()
                .unwrap_or_else(|| proj_id.as_str());
            env_lines.push(format!("- Project Scope: `{proj_label}` (`{proj_id}`)"));
        } else {
            env_lines.push(
                "- Scope: no Project. You work in the default working folder, which every Bot \
                 shares."
                    .to_owned(),
            );
        }
        sections.push(env_lines.join("\n"));

        // 2. Bot SOUL.md & AGENTS.md
        if !ctx.soul_md.trim().is_empty() {
            sections.push(format!("## Bot Soul (`SOUL.md`)\n{}", ctx.soul_md.trim()));
        }
        if !ctx.agents_md.trim().is_empty() {
            sections.push(format!(
                "## Operating Guidelines (`AGENTS.md`)\n{}",
                ctx.agents_md.trim()
            ));
        }

        // 3. Memory rule (every session), then recent memory (full entries, in load order, so nothing the Bot saved is dropped)
        sections.push(format!("## Memory\n{BOT_MEMORY_RULE}"));
        if !ctx.recent_memories.is_empty() {
            let mut mem_lines = vec!["## Recent Private Memory (`memory/`)".to_owned()];
            for entry in &ctx.recent_memories {
                let content = entry.content.trim();
                mem_lines.push(format!(
                    "\n### `{}`\n{}",
                    entry.file_name,
                    if content.is_empty() {
                        "(empty)"
                    } else {
                        content
                    }
                ));
            }
            sections.push(mem_lines.join("\n"));
        }

        // 4. Sibling Bots in Scope
        let siblings: Vec<&SiblingBotInfo> = ctx
            .sibling_bots
            .iter()
            .filter(|s| s.bot_id != ctx.bot_id)
            .collect();
        if !siblings.is_empty() {
            let mut sib_lines = vec![
                "## Sibling Bots in Scope".to_owned(),
                "You can address sibling Bots in group chat using their `@slug` handles:"
                    .to_owned(),
            ];
            for sib in siblings {
                let role_suffix = sib
                    .role
                    .as_deref()
                    .map(|r| format!(" ({r})"))
                    .unwrap_or_default();
                sib_lines.push(format!(
                    "- `@{}`, name: `{}` (`{}`){role_suffix}",
                    sib.slug, sib.name, sib.bot_id
                ));
            }
            sections.push(sib_lines.join("\n"));
        }

        // 5. Project Context Summary & Project-State Hygiene Rule (`FR-U5`)
        if ctx.project_id.is_some() {
            let mut proj_lines = vec![
                "## Project-State Hygiene".to_owned(),
                PROJECT_STATE_HYGIENE_RULE.to_owned(),
            ];
            if let Some(summary) = &ctx.project_context_summary {
                if !summary.trim().is_empty() {
                    proj_lines.push(String::new());
                    proj_lines.push(summary.trim().to_owned());
                }
            }
            sections.push(proj_lines.join("\n"));
        }

        sections.join("\n\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn prompt_builder_includes_environment_siblings_memory_and_project_hygiene() {
        let builder = PromptBuilder::new();
        let ctx = PromptContext {
            node_id: NodeId::new("node_mac_studio"),
            node_name: "Mac Studio".to_owned(),
            os: "macos".to_owned(),
            project_id: Some(ProjectId::new("proj_billing")),
            project_name: Some("Acme Billing".to_owned()),
            bot_id: BotId::new("bot_main"),
            bot_name: "Main".to_owned(),
            bot_role: Some("Coordinator".to_owned()),
            soul_md: "Be concise and verify assumptions.".to_owned(),
            agents_md: "Run cargo test before reporting success.".to_owned(),
            recent_memories: vec![MemoryEntry {
                path: PathBuf::from("/tmp/mem.md"),
                file_name: "1764470000000-01j9-notes.md".to_owned(),
                content: "# Tax Notes\nVerified rounding mode.".to_owned(),
                modified_ms: Some(1_764_470_000_000),
            }],
            sibling_bots: vec![
                SiblingBotInfo {
                    bot_id: BotId::new("bot_main"),
                    slug: "main".to_owned(),
                    name: "Main".to_owned(),
                    role: Some("Coordinator".to_owned()),
                },
                SiblingBotInfo {
                    bot_id: BotId::new("bot_reviewer"),
                    slug: "reviewer".to_owned(),
                    name: "Reviewer".to_owned(),
                    role: Some("Security & PR Review".to_owned()),
                },
            ],
            project_context_summary: Some("Mounts: local_dir `.`".to_owned()),
        };

        let preamble = builder.build_system_preamble(&ctx);
        assert!(preamble.contains("node_mac_studio"));
        assert!(preamble.contains("macos"));
        assert!(preamble.contains("Be concise and verify assumptions."));
        assert!(preamble.contains("Run cargo test before reporting success."));
        assert!(preamble.contains("1764470000000-01j9-notes.md"));
        assert!(preamble.contains("Verified rounding mode."));
        assert!(preamble.contains("@reviewer"));
        // Deterministic: the same inputs give the same bytes.
        assert_eq!(preamble, builder.build_system_preamble(&ctx));
        assert!(!preamble.contains("@main"));
        assert!(preamble.contains(PROJECT_STATE_HYGIENE_RULE));
        assert!(preamble.contains(BOT_MEMORY_RULE));
        assert!(preamble.contains("Mounts: local_dir `.`"));
    }

    #[test]
    fn global_bot_preamble_omits_project_hygiene_rule() {
        let builder = PromptBuilder::new();
        let ctx = PromptContext {
            node_id: NodeId::new("node_mac"),
            node_name: "Mac".to_owned(),
            os: "macos".to_owned(),
            project_id: None,
            project_name: None,
            bot_id: BotId::new("bot_personal"),
            bot_name: "Personal".to_owned(),
            bot_role: None,
            soul_md: "Helpful assistant.".to_owned(),
            agents_md: String::new(),
            recent_memories: Vec::new(),
            sibling_bots: Vec::new(),
            project_context_summary: None,
        };

        let preamble = builder.build_system_preamble(&ctx);
        assert!(preamble.contains("Scope: no Project"));
        assert!(!preamble.contains(PROJECT_STATE_HYGIENE_RULE));
        // Every Bot keeps its memory in Bot Swarm, also without a Project or saved entries.
        assert!(preamble.contains(BOT_MEMORY_RULE));
        assert!(preamble.contains("mcp__bot-swarm__memory_append"));
    }
}
