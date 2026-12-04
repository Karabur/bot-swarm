//! The self-host template bundle (`examples/self-host`) parses with the same parsers the
//! runtime uses, and the Builder's instructions name every check and every forbidden action
//! (plan `S1.3`).

use std::collections::BTreeSet;
use std::path::PathBuf;

use bs_plugins::{WorkflowSpec, WorkflowStepSpec};
use bs_proto::{BotManifest, ContextMountSpec, ProjectManifest};

fn self_host_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples/self-host")
}

fn read(relative: &str) -> String {
    let path = self_host_dir().join(relative);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

#[test]
fn project_and_bots_parse() {
    let project: ProjectManifest = toml::from_str(&read("project.toml")).expect("project.toml");
    assert_eq!(project.project_id.as_str(), "proj_bot_swarm");
    let local_dirs: Vec<&PathBuf> = project
        .context
        .iter()
        .filter_map(|mount| match mount {
            ContextMountSpec::LocalDir { path, .. } => Some(path),
            _ => None,
        })
        .collect();
    assert_eq!(local_dirs, vec![&PathBuf::from(".")]);
    assert_eq!(project.context.len(), 1);

    let bot: BotManifest = toml::from_str(&read("bots/builder/bot.toml")).expect("bot.toml");
    assert!(!bot.harness.trim().is_empty());
    assert!(bot.max_concurrent_sessions >= 1);
    for file in ["bots/builder/SOUL.md", "bots/builder/AGENTS.md"] {
        assert!(!read(file).trim().is_empty(), "{file} is empty");
    }
}

#[test]
fn workflows_parse_and_are_unique() {
    let dir = self_host_dir().join("workflows");
    let mut ids = BTreeSet::new();
    let mut implement = None;
    for entry in std::fs::read_dir(&dir).expect("workflows dir") {
        let path = entry.expect("entry").path();
        if path.extension().and_then(|e| e.to_str()) != Some("yaml") {
            continue;
        }
        let spec =
            WorkflowSpec::from_file(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let stem = path.file_stem().and_then(|s| s.to_str()).expect("stem");
        assert_eq!(stem, spec.id, "{}", path.display());
        assert!(ids.insert(spec.id.clone()), "duplicate id {}", spec.id);

        let mut inputs = BTreeSet::new();
        for input in &spec.inputs {
            assert!(inputs.insert(&input.name), "duplicate input {}", input.name);
        }
        let mut steps = BTreeSet::new();
        for step in &spec.steps {
            assert!(steps.insert(step.id()), "duplicate step {}", step.id());
        }
        if spec.id == "swarm-implement" {
            implement = Some(spec);
        }
    }
    assert_eq!(
        ids,
        BTreeSet::from(["swarm-build".to_owned(), "swarm-implement".to_owned()])
    );

    let implement = implement.expect("swarm-implement");
    let step_ids: Vec<&str> = implement.steps.iter().map(WorkflowStepSpec::id).collect();
    assert_eq!(
        step_ids,
        [
            "prepare",
            "implement",
            "review",
            "approve",
            "commit",
            "report"
        ]
    );
    let approve = implement
        .steps
        .iter()
        .find(|step| step.id() == "approve")
        .expect("approve step");
    assert!(matches!(approve, WorkflowStepSpec::HumanApproval { .. }));
    // The approval comes before the commit.
    let position = |id: &str| step_ids.iter().position(|s| *s == id).expect(id);
    assert!(position("approve") < position("commit"));
}

#[test]
fn builder_agents_md_names_every_check() {
    let agents = read("bots/builder/AGENTS.md");
    for needle in [
        "cargo fmt --all -- --check",
        "cargo clippy --workspace --all-targets -- -D warnings",
        "cargo test --workspace",
        "npm run typecheck",
        "npm test",
        "./run.sh",
        "~/.bot-swarm",
    ] {
        assert!(
            agents.contains(needle),
            "AGENTS.md does not name `{needle}`"
        );
    }
}
