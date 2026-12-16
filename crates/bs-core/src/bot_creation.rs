//! Bots that create Bots (`FR-U2`, `bot.create`).
//!
//! The new Bot's `bot.toml` is derived from its creator's, so it never has more than the
//! creator: the same harness and CLI mode, a subset of the creator's secrets, at most the
//! creator's background session cap, no triggers, and never the coordinator role. It is attached
//! only to Projects that the creator works in. Model and effort are settings, not privileges: the
//! creator may pick them for the harness they share.

use bs_proto::{BotId, BotManifest, ProjectId, ReasoningEffort};

/// `bot.create` refuses a new Bot when the node already has this many Bots. It stops a loop of
/// Bots that create Bots; the user can still add Bots in the app.
pub const MAX_BOTS_FOR_BOT_CREATE: usize = 50;
/// Longest name of a Bot made with `bot.create`, in characters.
pub const MAX_CREATED_BOT_NAME_LEN: usize = 80;
/// Longest role of a Bot made with `bot.create`, in characters.
pub const MAX_CREATED_BOT_ROLE_LEN: usize = 200;
/// Longest slug part of a generated Bot ID.
const MAX_SLUG_LEN: usize = 40;

/// What a Bot asks for in `bot.create`, apart from the files and the Projects.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewBotRequest {
    pub name: String,
    pub role: Option<String>,
    pub allowed_secrets: Vec<String>,
    pub max_concurrent_sessions: Option<usize>,
    pub model: Option<String>,
    pub effort: Option<ReasoningEffort>,
}

/// The manifest of a Bot that `creator` makes. Refuses everything that would give the new Bot
/// more than `creator` has.
pub fn derive_child_manifest(
    creator: &BotManifest,
    request: &NewBotRequest,
) -> Result<BotManifest, String> {
    let name = request.name.trim().to_owned();
    if name.is_empty() {
        return Err("the Bot needs a name".to_owned());
    }
    if name.chars().count() > MAX_CREATED_BOT_NAME_LEN {
        return Err(format!(
            "the name is longer than {MAX_CREATED_BOT_NAME_LEN} characters"
        ));
    }
    if name.chars().any(char::is_control) {
        return Err("the name has control characters".to_owned());
    }
    let role = request
        .role
        .as_deref()
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .map(str::to_owned);
    if let Some(role) = &role {
        if role.chars().count() > MAX_CREATED_BOT_ROLE_LEN || role.chars().any(char::is_control) {
            return Err(format!(
                "the role must be one line of at most {MAX_CREATED_BOT_ROLE_LEN} characters"
            ));
        }
    }

    let mut allowed_secrets: Vec<String> = Vec::new();
    for secret in &request.allowed_secrets {
        let secret = secret.trim();
        if !creator.allowed_secrets.iter().any(|own| own == secret) {
            return Err(format!(
                "secret `{secret}` is not in your own allowed_secrets; a new Bot can only get \
                 secrets you have"
            ));
        }
        if !allowed_secrets.iter().any(|s| s == secret) {
            allowed_secrets.push(secret.to_owned());
        }
    }

    let own_cap = creator.max_concurrent_sessions.max(1);
    let max_concurrent_sessions = request.max_concurrent_sessions.unwrap_or(own_cap);
    if max_concurrent_sessions == 0 || max_concurrent_sessions > own_cap {
        return Err(format!(
            "max_concurrent_sessions must be from 1 to {own_cap} (your own cap)"
        ));
    }

    let model = request
        .model
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_owned)
        .or_else(|| creator.model.clone());

    Ok(BotManifest {
        id: None,
        name,
        role,
        harness: creator.harness.clone(),
        max_concurrent_sessions,
        triggers: Vec::new(),
        allowed_secrets,
        cli_mode: creator.cli_mode,
        model,
        effort: request.effort.or(creator.effort),
        coordinator: false,
    })
}

/// The Projects a new Bot is attached to: `requested`, or the creator's current Project when
/// none is named. Each must be one of `creator_projects`.
pub fn child_projects(
    creator_projects: &[ProjectId],
    current_project: Option<&ProjectId>,
    requested: &[ProjectId],
) -> Result<Vec<ProjectId>, String> {
    let requested: Vec<ProjectId> = if requested.is_empty() {
        current_project.into_iter().cloned().collect()
    } else {
        requested.to_vec()
    };
    if requested.is_empty() {
        return Err(
            "name at least one Project in `project_ids`: a Bot creates Bots only in the \
             Projects it works in"
                .to_owned(),
        );
    }
    let mut out: Vec<ProjectId> = Vec::new();
    for project in requested {
        if !creator_projects.contains(&project) {
            return Err(format!(
                "you are not attached to Project `{project}`; a Bot creates Bots only in the \
                 Projects it works in"
            ));
        }
        if !out.contains(&project) {
            out.push(project);
        }
    }
    Ok(out)
}

/// A free Bot ID for `name`: `bot_<slug>`, then `bot_<slug>-2`, `bot_<slug>-3`, ... `taken`
/// says whether an ID (or its workspace folder) is in use.
pub fn unique_bot_id(name: &str, taken: impl Fn(&BotId) -> bool) -> BotId {
    let slug = bot_slug(name);
    let mut n = 1usize;
    loop {
        let candidate = if n == 1 {
            BotId::new(format!("bot_{slug}"))
        } else {
            BotId::new(format!("bot_{slug}-{n}"))
        };
        if !taken(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

/// `name` as a lowercase slug of `a-z`, `0-9` and `-` (`"Release Guardian"` →
/// `release-guardian`). `bot` when nothing is left.
pub fn bot_slug(name: &str) -> String {
    let mut slug = String::new();
    for c in name.trim().chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            slug.push(c);
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
        if slug.len() >= MAX_SLUG_LEN {
            break;
        }
    }
    let slug = slug.trim_matches('-').to_owned();
    if slug.is_empty() {
        "bot".to_owned()
    } else {
        slug
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bs_proto::{CliMode, TriggerAction, TriggerSpec};

    fn creator() -> BotManifest {
        BotManifest {
            id: Some(BotId::new("bot_lead")),
            name: "Lead".to_owned(),
            role: None,
            harness: "claude".to_owned(),
            max_concurrent_sessions: 3,
            triggers: vec![TriggerSpec::Timer {
                id: None,
                cron: None,
                tz: None,
                interval_sec: Some(60),
                catch_up: Default::default(),
                action: TriggerAction::SessionPrompt {
                    session_prompt: "tick".to_owned(),
                },
            }],
            allowed_secrets: vec!["github".to_owned(), "linear".to_owned()],
            cli_mode: Some(CliMode::CliDefault),
            model: Some("claude-opus-5-5".to_owned()),
            effort: Some(ReasoningEffort::High),
            coordinator: true,
        }
    }

    fn request(name: &str) -> NewBotRequest {
        NewBotRequest {
            name: name.to_owned(),
            ..NewBotRequest::default()
        }
    }

    #[test]
    fn child_inherits_and_never_widens() {
        let child = derive_child_manifest(&creator(), &request("  Helper ")).expect("child");
        assert_eq!(child.name, "Helper");
        assert_eq!(child.harness, "claude");
        assert_eq!(child.cli_mode, Some(CliMode::CliDefault));
        assert_eq!(child.max_concurrent_sessions, 3);
        assert_eq!(child.model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(child.effort, Some(ReasoningEffort::High));
        assert!(child.allowed_secrets.is_empty(), "no secrets unless asked");
        assert!(child.triggers.is_empty(), "triggers are never copied");
        assert!(!child.coordinator, "a created Bot is never the coordinator");
    }

    #[test]
    fn secrets_must_be_a_subset() {
        let ok = derive_child_manifest(
            &creator(),
            &NewBotRequest {
                allowed_secrets: vec!["github".to_owned(), "github".to_owned()],
                ..request("A")
            },
        )
        .expect("subset");
        assert_eq!(ok.allowed_secrets, vec!["github".to_owned()]);
        let err = derive_child_manifest(
            &creator(),
            &NewBotRequest {
                allowed_secrets: vec!["aws".to_owned()],
                ..request("A")
            },
        )
        .expect_err("aws is not the creator's");
        assert!(err.contains("aws"), "{err}");
    }

    #[test]
    fn session_cap_is_at_most_the_creators() {
        for bad in [0, 4] {
            assert!(derive_child_manifest(
                &creator(),
                &NewBotRequest {
                    max_concurrent_sessions: Some(bad),
                    ..request("A")
                },
            )
            .is_err());
        }
        let ok = derive_child_manifest(
            &creator(),
            &NewBotRequest {
                max_concurrent_sessions: Some(1),
                ..request("A")
            },
        )
        .expect("1 is fine");
        assert_eq!(ok.max_concurrent_sessions, 1);
    }

    #[test]
    fn names_and_roles_are_checked() {
        assert!(derive_child_manifest(&creator(), &request("   ")).is_err());
        assert!(derive_child_manifest(&creator(), &request(&"x".repeat(81))).is_err());
        assert!(derive_child_manifest(&creator(), &request("a\nb")).is_err());
        let blank_role = derive_child_manifest(
            &creator(),
            &NewBotRequest {
                role: Some("  ".to_owned()),
                ..request("A")
            },
        )
        .expect("blank role");
        assert_eq!(blank_role.role, None);
    }

    #[test]
    fn projects_must_be_the_creators() {
        let a = ProjectId::new("proj_a");
        let b = ProjectId::new("proj_b");
        let mine = [a.clone()];
        assert_eq!(
            child_projects(&mine, Some(&a), &[]).expect("current"),
            vec![a.clone()]
        );
        assert_eq!(
            child_projects(&mine, None, &[a.clone(), a.clone()]).expect("named"),
            vec![a.clone()]
        );
        assert!(
            child_projects(&mine, None, &[]).is_err(),
            "no Project at all"
        );
        assert!(
            child_projects(&mine, Some(&a), &[b]).is_err(),
            "not the creator's"
        );
    }

    #[test]
    fn ids_are_slugs_and_unique() {
        assert_eq!(bot_slug("Release Guardian!"), "release-guardian");
        assert_eq!(bot_slug("  ***  "), "bot");
        assert_eq!(bot_slug("Ünïcode Bot"), "n-code-bot");
        let taken = |id: &BotId| matches!(id.as_str(), "bot_helper" | "bot_helper-2");
        assert_eq!(unique_bot_id("Helper", taken).as_str(), "bot_helper-3");
    }
}
