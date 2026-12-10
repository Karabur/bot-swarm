//! Which changed paths of a self-update are sensitive.
//!
//! The rules are compiled into Core. A file in the repository cannot change them for the build
//! that is under review: the running app decides, not the commit.
//!
//! A flag does not block an update. It names the area in the approval panel, and any flag
//! makes the approval need Touch ID.

use serde::{Deserialize, Serialize};

/// A sensitive area that a diff touches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Flag {
    /// Stable name of the area (`security`, `self_update`, `build`, `migration`, `bot_config`).
    pub kind: String,
    /// What the area is, for the user.
    pub title: String,
    /// The changed paths in the area.
    pub paths: Vec<String>,
}

/// How a rule matches a repository path.
enum Match {
    /// The path is this file, or lies in this folder (the pattern ends with `/`).
    Prefix(&'static str),
    /// The file name (last component) is this, in any folder.
    FileName(&'static str),
}

struct Area {
    kind: &'static str,
    title: &'static str,
    rules: &'static [Match],
}

const AREAS: &[Area] = &[
    Area {
        kind: "security",
        title:
            "Security code: sandbox, security layer, vault, approvals, policy or trusted windows",
        rules: &[
            Match::Prefix("crates/bs-sandbox/"),
            Match::Prefix("crates/bs-security/"),
            Match::Prefix("crates/bs-vault/"),
            Match::Prefix("crates/bs-mcp/"),
            Match::Prefix("crates/bs-federation/"),
            Match::Prefix("crates/bs-proto/src/policy.rs"),
            Match::Prefix("crates/bs-core/src/approval_gate.rs"),
            Match::Prefix("crates/bs-core/src/policy_gate.rs"),
            Match::Prefix("crates/bs-runtime/src/access.rs"),
            Match::Prefix("crates/bs-runtime/src/config.rs"),
            Match::Prefix("crates/bs-runtime/src/config_watch.rs"),
            Match::Prefix("crates/bs-runtime/src/sandbox_policy.rs"),
            Match::Prefix("crates/bs-runtime/src/security_host.rs"),
            Match::Prefix("crates/bs-runtime/src/session_security.rs"),
            Match::Prefix("crates/bs-runtime/src/bot_secrets.rs"),
            Match::Prefix("crates/bs-runtime/src/secret_admin.rs"),
            Match::Prefix("crates/bs-runtime/src/ssh_broker.rs"),
            Match::Prefix("crates/bs-storage/src/config_trust.rs"),
            Match::Prefix("apps/bs-desktop/trusted-assets/"),
            Match::Prefix("apps/bs-desktop/src/trusted_ui/"),
            Match::Prefix("apps/bs-desktop/src/approval_inbox.rs"),
            Match::Prefix("apps/bs-desktop/src/ipc_commands.rs"),
            Match::Prefix("apps/bs-desktop/src/access_commands.rs"),
            Match::Prefix("apps/bs-desktop/src/skin_protocol.rs"),
            Match::Prefix("apps/bs-desktop/capabilities/"),
            Match::Prefix("apps/bs-desktop/entitlements.plist"),
            Match::Prefix("apps/bs-desktop/tauri.conf.json"),
        ],
    },
    Area {
        kind: "self_update",
        title: "The self-update system itself",
        rules: &[
            Match::Prefix("crates/bs-runtime/src/self_update/"),
            Match::Prefix("apps/bs-desktop/src/self_update_commands.rs"),
            Match::Prefix("apps/bs-desktop/src/live_update.rs"),
            Match::Prefix("apps/bs-headless/src/selfdev_cmd.rs"),
        ],
    },
    Area {
        kind: "build",
        title: "Build scripts, toolchain or dependencies (they run code during the build)",
        rules: &[
            Match::Prefix("run.sh"),
            Match::Prefix("rust-toolchain.toml"),
            Match::Prefix("rust-toolchain"),
            Match::Prefix("deny.toml"),
            Match::Prefix(".cargo/"),
            Match::Prefix(".github/"),
            Match::Prefix(".nvmrc"),
            Match::Prefix("scripts/"),
            Match::Prefix("packaging/"),
            Match::Prefix("apps/bs-desktop/scripts/"),
            Match::Prefix("packages/skin-sdk/scripts/"),
            Match::FileName("build.rs"),
            Match::FileName("Cargo.toml"),
            Match::FileName("Cargo.lock"),
            Match::FileName("package.json"),
            Match::FileName("package-lock.json"),
            Match::FileName(".npmrc"),
        ],
    },
    Area {
        kind: "migration",
        title: "Database migration: after it runs, an older build cannot open the data, so a \
                rollback will not work",
        rules: &[
            Match::Prefix("crates/bs-storage/src/migrate.rs"),
            Match::Prefix("crates/bs-storage/src/migrations/"),
        ],
    },
    Area {
        kind: "bot_config",
        title: "Instructions and templates for Bots that work on Bot Swarm",
        rules: &[
            Match::Prefix("examples/self-host/"),
            Match::Prefix(".claude/"),
            Match::FileName("AGENTS.md"),
            Match::FileName("CLAUDE.md"),
        ],
    },
];

/// Folders whose change makes Core run the sandbox tests before it installs the build.
const SANDBOX_GUARD: &[&str] = &["crates/bs-sandbox/", "crates/bs-security/"];

fn matches(rule: &Match, path: &str) -> bool {
    match rule {
        Match::Prefix(prefix) if prefix.ends_with('/') => path.starts_with(prefix),
        Match::Prefix(file) => path == *file,
        Match::FileName(name) => path.rsplit('/').next() == Some(name),
    }
}

/// The sensitive areas that `paths` (repository paths with `/`) touch, in a fixed order.
pub fn classify<S: AsRef<str>>(paths: &[S]) -> Vec<Flag> {
    AREAS
        .iter()
        .filter_map(|area| {
            let mut hit: Vec<String> = paths
                .iter()
                .map(AsRef::as_ref)
                .filter(|path| area.rules.iter().any(|rule| matches(rule, path)))
                .map(str::to_owned)
                .collect();
            hit.sort();
            hit.dedup();
            (!hit.is_empty()).then(|| Flag {
                kind: area.kind.to_owned(),
                title: area.title.to_owned(),
                paths: hit,
            })
        })
        .collect()
}

/// Whether every path of `paths` is skin code: a bundled skin or the Skin SDK. Such a change
/// needs no app build: the Bot applies it with `skin.apply`.
pub fn is_skin_only<S: AsRef<str>>(paths: &[S]) -> bool {
    !paths.is_empty()
        && paths.iter().map(AsRef::as_ref).all(|path| {
            path.starts_with("packages/skin-sdk/")
                || path
                    .strip_prefix("packages/bundled/")
                    .is_some_and(|rest| rest.starts_with("skin-") && rest.contains('/'))
        })
}

/// Whether `paths` change the code that the kernel sandbox tests cover.
pub fn touches_sandbox_guard<S: AsRef<str>>(paths: &[S]) -> bool {
    paths.iter().any(|path| {
        SANDBOX_GUARD
            .iter()
            .any(|prefix| path.as_ref().starts_with(prefix))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(paths: &[&str]) -> Vec<String> {
        classify(paths).into_iter().map(|flag| flag.kind).collect()
    }

    #[test]
    fn skin_only_means_bundled_skins_and_the_sdk() {
        assert!(is_skin_only(&[
            "packages/bundled/skin-iron-hud/IronHud.tsx",
            "packages/skin-sdk/src/components/ChatPane.tsx",
        ]));
        assert!(!is_skin_only(&[
            "packages/bundled/skin-iron-hud/IronHud.tsx",
            "apps/bs-desktop/src/lib.rs",
        ]));
        assert!(!is_skin_only(&[
            "packages/bundled/plugin-workflows/plugin.ts"
        ]));
        assert!(!is_skin_only::<&str>(&[]));
    }

    #[test]
    fn ordinary_code_has_no_flag() {
        assert!(classify(&[
            "crates/bs-core/src/scheduler.rs",
            "packages/bundled/skin-iron-hud/src/App.tsx",
            "docs/self-hosting.md",
            "crates/bs-runtime/src/workflows.rs",
        ])
        .is_empty());
    }

    #[test]
    fn each_sensitive_area_is_flagged() {
        assert_eq!(kinds(&["crates/bs-sandbox/src/policy.rs"]), ["security"]);
        assert_eq!(
            kinds(&["apps/bs-desktop/trusted-assets/approval.html"]),
            ["security"]
        );
        assert_eq!(
            kinds(&["crates/bs-runtime/src/self_update/classify.rs"]),
            ["self_update"]
        );
        assert_eq!(kinds(&["apps/bs-desktop/build.rs"]), ["build"]);
        assert_eq!(kinds(&["crates/bs-core/Cargo.toml"]), ["build"]);
        assert_eq!(kinds(&["Cargo.lock"]), ["build"]);
        assert_eq!(kinds(&["package-lock.json"]), ["build"]);
        assert_eq!(kinds(&["run.sh"]), ["build"]);
        assert_eq!(
            kinds(&["crates/bs-storage/src/migrations/015_new.sql"]),
            ["migration"]
        );
        assert_eq!(
            kinds(&["examples/self-host/bots/builder/AGENTS.md"]),
            ["bot_config"]
        );
    }

    #[test]
    fn a_file_name_rule_does_not_match_a_longer_name() {
        // `rebuild.rs` is not `build.rs`, and `run.sh.md` is not `run.sh`.
        assert!(classify(&["crates/bs-core/src/rebuild.rs", "docs/run.sh.md"]).is_empty());
    }

    #[test]
    fn flags_list_their_paths_once_and_in_area_order() {
        let flags = classify(&[
            "Cargo.lock",
            "crates/bs-vault/src/lib.rs",
            "Cargo.lock",
            "crates/bs-core/src/lib.rs",
        ]);
        assert_eq!(flags.len(), 2);
        assert_eq!(flags[0].kind, "security");
        assert_eq!(flags[1].kind, "build");
        assert_eq!(flags[1].paths, vec!["Cargo.lock".to_owned()]);
    }

    #[test]
    fn sandbox_guard_paths_ask_for_the_sandbox_tests() {
        assert!(touches_sandbox_guard(&["crates/bs-security/src/kernel.rs"]));
        assert!(!touches_sandbox_guard(&["crates/bs-vault/src/lib.rs"]));
    }
}
