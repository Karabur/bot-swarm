//! Models and reasoning levels of the CLI harnesses.
//!
//! A Bot's `bot.toml` can name a `model` and an `effort`. This module holds the list the model
//! selector shows for each CLI, checks a model name before it goes on a command line, and turns
//! the two settings into the values each CLI takes.
//!
//! The lists are a snapshot (2026-12-03): `claude --help` (2.1.336), `codex debug models`
//! (codex-cli 0.170.0) and `agy models` (agy 1.5.21). A CLI can know more models than its list;
//! the selector therefore also takes a model name the user types.

use crate::cli_runner::CliHarnessKind;
use bs_proto::ReasoningEffort;

use ReasoningEffort::{High, Low, Max, Medium, Xhigh};

/// Longest model name accepted in `bot.toml`.
pub const MAX_MODEL_ID_LEN: usize = 128;

const LOW_TO_HIGH: &[ReasoningEffort] = &[Low, Medium, High];
const LOW_TO_XHIGH: &[ReasoningEffort] = &[Low, Medium, High, Xhigh];
const LOW_TO_MAX: &[ReasoningEffort] = &[Low, Medium, High, Xhigh, Max];

/// One model a CLI harness can run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CliModel {
    /// The name in `bot.toml` (`model = "…"`).
    pub id: &'static str,
    /// The name the selector shows.
    pub label: &'static str,
    /// Reasoning levels the model takes. Empty: the model has no levels.
    pub efforts: &'static [ReasoningEffort],
    /// `Some(default)`: the CLI takes the level as part of the model name (`<id>-<level>`,
    /// for example `gemini-4-neon-high`), and `default` is used when the Bot sets no level.
    /// `None`: the CLI takes the level as its own flag.
    pub effort_in_id: Option<ReasoningEffort>,
}

const fn flag_model(id: &'static str, label: &'static str) -> CliModel {
    CliModel {
        id,
        label,
        efforts: LOW_TO_MAX,
        effort_in_id: None,
    }
}

const fn suffix_model(
    id: &'static str,
    label: &'static str,
    efforts: &'static [ReasoningEffort],
) -> CliModel {
    CliModel {
        id,
        label,
        efforts,
        effort_in_id: Some(Medium),
    }
}

const fn plain_model(id: &'static str, label: &'static str) -> CliModel {
    CliModel {
        id,
        label,
        efforts: &[],
        effort_in_id: None,
    }
}

const CLAUDE_MODELS: &[CliModel] = &[
    flag_model("claude-opus-5-5", "Claude Opus 5.5"),
    flag_model("claude-sonnet-5-5", "Claude Sonnet 5.5"),
    flag_model("claude-fable-5-2", "Claude Fable 5.2"),
    flag_model("claude-haiku-5-5", "Claude Haiku 5.5"),
];

const CODEX_MODELS: &[CliModel] = &[
    flag_model("gpt-6.2-sol", "GPT-6.2 Sol"),
    flag_model("gpt-6.2-astra", "GPT-6.2 Astra"),
    flag_model("gpt-6.1-terra", "GPT-6.1 Terra"),
    flag_model("gpt-6.1-sol", "GPT-6.1 Sol"),
    flag_model("gpt-6-astra", "GPT-6 Astra"),
    flag_model("gpt-6-sol", "GPT-6 Sol"),
    flag_model("gpt-6-luna", "GPT-6 Luna"),
    flag_model("gpt-5.6-luna", "GPT-5.6 Luna"),
];

const AGY_MODELS: &[CliModel] = &[
    suffix_model("gemini-4-neon", "Gemini 4 Neon", LOW_TO_XHIGH),
    suffix_model("gemini-4-carbon", "Gemini 4 Carbon", LOW_TO_HIGH),
    suffix_model("gemini-4-hydrogen", "Gemini 4 Hydrogen", LOW_TO_XHIGH),
    plain_model("gemini-pro-orchestrator-neon", "Orchestrator (Neon)"),
    plain_model("gemini-pro-orchestrator", "Orchestrator (Carbon)"),
    plain_model("gemini-pro-orchestrator-argon", "Orchestrator (Argon)"),
    suffix_model("claude-opus-5-5", "Claude Opus 5.5", LOW_TO_HIGH),
    suffix_model("claude-sonnet-5-5", "Claude Sonnet 5.5", LOW_TO_HIGH),
];

/// The models the selector lists for a CLI harness, best first.
pub const fn cli_models(kind: CliHarnessKind) -> &'static [CliModel] {
    match kind {
        CliHarnessKind::Claude => CLAUDE_MODELS,
        CliHarnessKind::Codex => CODEX_MODELS,
        CliHarnessKind::Agy => AGY_MODELS,
    }
}

/// The default concrete model for a CLI harness (first listed model).
pub const fn default_cli_model(kind: CliHarnessKind) -> &'static CliModel {
    &cli_models(kind)[0]
}

/// The listed model with this `id`, if any.
pub fn find_cli_model(kind: CliHarnessKind, id: &str) -> Option<&'static CliModel> {
    cli_models(kind).iter().find(|m| m.id == id)
}

/// The default reasoning level for `model` on `kind`, or `None` when the model has no levels.
pub fn default_cli_effort(kind: CliHarnessKind, model: &str) -> Option<ReasoningEffort> {
    match find_cli_model(kind, model) {
        Some(listed) if listed.efforts.is_empty() => None,
        Some(listed) => listed
            .effort_in_id
            .or_else(|| listed.efforts.contains(&Medium).then_some(Medium))
            .or_else(|| listed.efforts.first().copied()),
        None => Some(Medium),
    }
}

/// Checks a model name from `bot.toml` or from the selector, and returns it trimmed.
///
/// The name becomes one argument of the CLI's command line. It must start with a letter or a
/// digit, so it can never be read as an option (`--…`), and it holds only the characters model
/// names use.
pub fn validate_model_id(raw: &str) -> std::result::Result<&str, String> {
    let id = raw.trim();
    if id.is_empty() {
        return Err("the model name is empty".to_owned());
    }
    if id.len() > MAX_MODEL_ID_LEN {
        return Err(format!(
            "the model name is longer than {MAX_MODEL_ID_LEN} characters"
        ));
    }
    let first_ok = id.chars().next().is_some_and(|c| c.is_ascii_alphanumeric());
    let rest_ok = id.chars().all(|c| {
        c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ':' | '/' | '@' | '[' | ']')
    });
    if !first_ok || !rest_ok {
        return Err(format!(
            "`{id}` is not a model name (letters, digits and . _ - : / @ [ ], starting with a \
             letter or a digit)"
        ));
    }
    Ok(id)
}

/// The model and the reasoning level as one CLI takes them.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CliModelArgs {
    /// Value of the CLI's model option. `None`: do not pass the option.
    pub model: Option<String>,
    /// Value of the CLI's reasoning option. `None`: do not pass the option.
    pub effort: Option<ReasoningEffort>,
}

/// Turns a Bot's `model` and `effort` into the values `kind` takes.
///
/// - Without a model, uses [`default_cli_model`] for `kind`.
/// - A listed model takes only its own levels; an unset or unsupported level uses
///   [`default_cli_effort`].
/// - A model whose level is part of its name becomes `<id>-<level>`.
/// - A model that is not listed (typed by the user) is passed as it is, with the level.
pub fn cli_model_args(
    kind: CliHarnessKind,
    model: Option<&str>,
    effort: Option<ReasoningEffort>,
) -> CliModelArgs {
    let raw = model.map(str::trim).filter(|m| !m.is_empty());
    let listed = match raw {
        Some(id) => match find_cli_model(kind, id) {
            Some(found) => found,
            None => {
                return CliModelArgs {
                    model: Some(id.to_owned()),
                    effort,
                };
            }
        },
        None => default_cli_model(kind),
    };
    let effort = effort
        .filter(|level| listed.efforts.contains(level))
        .or_else(|| default_cli_effort(kind, listed.id));
    match listed.effort_in_id {
        Some(default) => CliModelArgs {
            model: Some(format!(
                "{}-{}",
                listed.id,
                effort.unwrap_or(default).as_str()
            )),
            effort: None,
        },
        None => CliModelArgs {
            model: Some(listed.id.to_owned()),
            effort,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KINDS: [CliHarnessKind; 3] = [
        CliHarnessKind::Claude,
        CliHarnessKind::Codex,
        CliHarnessKind::Agy,
    ];

    #[test]
    fn every_listed_model_is_valid_and_listed_once() {
        for kind in KINDS {
            let models = cli_models(kind);
            assert!(!models.is_empty());
            for model in models {
                assert_eq!(validate_model_id(model.id), Ok(model.id));
                assert!(!model.label.trim().is_empty());
                assert_eq!(
                    models.iter().filter(|m| m.id == model.id).count(),
                    1,
                    "{} is listed twice",
                    model.id
                );
                if let Some(default) = model.effort_in_id {
                    assert!(model.efforts.contains(&default), "{}", model.id);
                }
                let mut sorted = model.efforts.to_vec();
                sorted.sort();
                sorted.dedup();
                assert_eq!(sorted, model.efforts, "{} levels are in order", model.id);
            }
        }
    }

    #[test]
    fn a_model_name_can_never_be_an_option() {
        for bad in [
            "",
            "   ",
            "--dangerously-skip-permissions",
            "-m",
            "opus --resume x",
            "a\"b",
            "a;b",
            "a$(b)",
            "a\nb",
            ".hidden",
        ] {
            assert!(validate_model_id(bad).is_err(), "{bad:?} must be refused");
        }
        assert!(validate_model_id(&"a".repeat(MAX_MODEL_ID_LEN + 1)).is_err());
        for good in [
            "opus",
            " claude-fable-5-2 ",
            "gpt-6.2-sol",
            "us.anthropic.claude-opus-5-5",
            "accounts/acme/models/x@2",
            "claude-opus-5-5[1m]",
        ] {
            assert_eq!(validate_model_id(good), Ok(good.trim()));
        }
    }

    #[test]
    fn no_settings_resolve_to_concrete_defaults() {
        assert_eq!(
            cli_model_args(CliHarnessKind::Claude, None, None),
            CliModelArgs {
                model: Some("claude-opus-5-5".to_owned()),
                effort: Some(Medium),
            }
        );
        assert_eq!(
            cli_model_args(CliHarnessKind::Claude, Some("  "), None),
            CliModelArgs {
                model: Some("claude-opus-5-5".to_owned()),
                effort: Some(Medium),
            }
        );
        assert_eq!(
            cli_model_args(CliHarnessKind::Codex, None, None),
            CliModelArgs {
                model: Some("gpt-6.2-sol".to_owned()),
                effort: Some(Medium),
            }
        );
        assert_eq!(
            cli_model_args(CliHarnessKind::Agy, None, None),
            CliModelArgs {
                model: Some("gemini-4-neon-medium".to_owned()),
                effort: None,
            }
        );
    }

    #[test]
    fn a_level_without_a_model_uses_the_default_model_with_that_level() {
        assert_eq!(
            cli_model_args(CliHarnessKind::Claude, None, Some(High)),
            CliModelArgs {
                model: Some("claude-opus-5-5".to_owned()),
                effort: Some(High)
            }
        );
    }

    #[test]
    fn a_listed_model_takes_only_its_own_levels() {
        assert_eq!(
            cli_model_args(CliHarnessKind::Claude, Some("claude-fable-5-2"), Some(Max)),
            CliModelArgs {
                model: Some("claude-fable-5-2".to_owned()),
                effort: Some(Max)
            }
        );
        // The orchestrator models have no levels.
        assert_eq!(
            cli_model_args(
                CliHarnessKind::Agy,
                Some("gemini-pro-orchestrator"),
                Some(High)
            ),
            CliModelArgs {
                model: Some("gemini-pro-orchestrator".to_owned()),
                effort: None
            }
        );
    }

    #[test]
    fn agy_takes_the_level_in_the_model_name() {
        let args = |effort| cli_model_args(CliHarnessKind::Agy, Some("gemini-4-neon"), effort);
        assert_eq!(
            args(Some(Xhigh)).model.as_deref(),
            Some("gemini-4-neon-xhigh")
        );
        assert_eq!(args(Some(Xhigh)).effort, None);
        // No level, or one the model does not have: the default level.
        assert_eq!(args(None).model.as_deref(), Some("gemini-4-neon-medium"));
        assert_eq!(
            args(Some(Max)).model.as_deref(),
            Some("gemini-4-neon-medium")
        );
    }

    fn request(model: Option<&str>, effort: Option<ReasoningEffort>) -> crate::TurnRequest {
        let principal = bs_mcp::McpSessionPrincipal {
            node_id: bs_proto::NodeId::new("node_test"),
            project_id: None,
            bot_id: None,
            session_id: bs_proto::SessionId::new_ulid(),
            session_kind: bs_proto::SessionKind::Chat,
            trigger_provenance: bs_proto::TriggerProvenance::UserInteractive,
            subagent_id: None,
            coordinator: false,
        };
        let mut req = crate::TurnRequest::new(principal, "cli:claude", "/tmp/ws", "hello");
        req.model = model.map(ToOwned::to_owned);
        req.effort = effort;
        req.external_session_id = Some("sess_1".to_owned());
        req
    }

    fn has_pair(args: &[String], flag: &str, value: &str) -> bool {
        args.windows(2).any(|w| w[0] == flag && w[1] == value)
    }

    #[test]
    fn every_cli_gets_the_model_and_the_level_in_its_own_form() {
        use crate::cli_runner::{agy, claude, codex};
        let path = std::path::Path::new("/tmp/m.json");

        let args = claude::build_claude_args(&request(Some("claude-fable-5-2"), Some(High)), path);
        assert!(has_pair(&args, "--model", "claude-fable-5-2"));
        assert!(has_pair(&args, "--effort", "high"));
        assert_eq!(args.last().map(String::as_str), Some("hello"));

        let args = codex::build_codex_args(&request(Some("gpt-6.2-sol"), Some(Xhigh)), path);
        assert!(has_pair(&args, "-m", "gpt-6.2-sol"));
        assert!(has_pair(&args, "-c", "model_reasoning_effort=\"xhigh\""));
        // Exec-level options come before the `resume` subcommand.
        let resume = args.iter().position(|a| a == "resume");
        assert!(args.iter().position(|a| a == "-m") < resume);
        assert!(args.iter().rposition(|a| a == "-c") < resume);

        let args = agy::build_agy_args(&request(Some("gemini-4-neon"), Some(High)), path);
        assert!(has_pair(&args, "--model", "gemini-4-neon-high"));
        assert!(!args.iter().any(|a| a == "--effort"));
    }

    #[test]
    fn a_bot_without_settings_runs_the_concrete_defaults() {
        use crate::cli_runner::{agy, claude, codex};
        let path = std::path::Path::new("/tmp/m.json");
        let req = request(None, None);

        let claude_args = claude::build_claude_args(&req, path);
        assert!(has_pair(&claude_args, "--model", "claude-opus-5-5"));
        assert!(has_pair(&claude_args, "--effort", "medium"));

        let codex_args = codex::build_codex_args(&req, path);
        assert!(has_pair(&codex_args, "-m", "gpt-6.2-sol"));
        assert!(has_pair(&codex_args, "-c", "model_reasoning_effort=\"medium\""));

        let agy_args = agy::build_agy_args(&req, path);
        assert!(has_pair(&agy_args, "--model", "gemini-4-neon-medium"));
        assert!(!agy_args.iter().any(|a| a == "--effort"));
    }

    #[test]
    fn a_typed_model_is_passed_as_it_is() {
        assert_eq!(
            cli_model_args(CliHarnessKind::Agy, Some("gemini-4-neon-high"), Some(Low)),
            CliModelArgs {
                model: Some("gemini-4-neon-high".to_owned()),
                effort: Some(Low)
            }
        );
        assert_eq!(
            cli_model_args(CliHarnessKind::Claude, Some("opus"), None),
            CliModelArgs {
                model: Some("opus".to_owned()),
                effort: None
            }
        );
    }
}
