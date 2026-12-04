//! The Settings → Sandbox file tree: what Bots may reach, one folder at a time.
//!
//! Each node gets a status from the effective deny list ([`DenyRules`], the same evaluation as
//! "Test a path"):
//!
//! - **denied**: a core or user entry covers the path. The tree never lists inside it.
//! - **mixed**: not denied, but a deny entry lies inside it.
//! - **allowed**: no deny entry covers it or lies inside it.
//!
//! "Allowed" means "not on the deny list". A Bot still reaches a path only when the sandbox
//! grants it for a run (its workspace, the project, the CLI's own folders).
//!
//! A deny entry whose path does not exist (for example the seeded `~/.kube`) is still shown, as a
//! node with `exists: false`, so that the user can see and remove it.

use crate::sandbox_policy::{
    expand_settings_path, DenyRule, DenyRules, DenySource, SandboxPolicyPaths,
};
use bs_sandbox::canonicalize_best_effort;
use bs_storage::{StorageDb, StorageError};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::path::{Component, Path};

/// At most this many children of one folder are returned; the rest are left out.
pub const MAX_TREE_CHILDREN: usize = 2000;

/// Status of one node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TreeStatus {
    /// Not on the deny list, and no deny entry inside.
    Allowed,
    /// A deny entry covers the path.
    Denied,
    /// Not denied itself, but deny entries lie inside.
    Mixed,
}

/// One file or folder of the Settings tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TreeNode {
    /// File name (`~` and `/` for the roots).
    pub name: String,
    /// Absolute path, as listed (not resolved through symlinks). Pass it back to list children.
    pub path: String,
    /// The form a "Deny" action stores: `~/...` under the home folder, else absolute.
    pub deny_form: String,
    pub is_dir: bool,
    pub is_symlink: bool,
    /// `false` for a deny entry whose path is missing on this node.
    pub exists: bool,
    pub status: TreeStatus,
    /// Denied: the matched entry's reason (core) or note (user).
    pub reason: Option<String>,
    /// Denied: which list matched.
    pub source: Option<DenySource>,
    /// Denied: the matched entry (absolute for core, stored form for user).
    pub matched_entry: Option<String>,
    /// Denied: the plain-language answer, including the per-Bot exception.
    pub explanation: Option<String>,
    /// Denied by the per-Bot entry (`~/.bot-swarm/bots`): each Bot still reaches its own folder.
    pub per_bot: bool,
    /// The stored form of the user entry that is exactly this path. Only such nodes can be
    /// un-denied from the tree.
    pub user_entry: Option<String>,
    /// `true` when a core entry is exactly this path (read-only).
    pub core_entry: bool,
    /// Mixed: how many deny entries lie inside.
    pub denied_inside: usize,
    /// Denied: your deny entries inside this path. The tree does not list a denied folder, so
    /// they are named here to stay removable.
    pub nested_user_entries: Vec<String>,
}

/// Children of one folder (or the roots).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TreeListing {
    /// The folder that was listed; `None` for the roots.
    pub path: Option<String>,
    pub children: Vec<TreeNode>,
    /// `true` when the folder has more than [`MAX_TREE_CHILDREN`] entries.
    pub truncated: bool,
}

/// What a path looks like on disk, without following it into a denied folder.
#[derive(Debug, Clone, Copy, Default)]
struct DiskInfo {
    exists: bool,
    is_dir: bool,
    is_symlink: bool,
}

fn disk_info(path: &Path) -> DiskInfo {
    let Ok(link) = std::fs::symlink_metadata(path) else {
        return DiskInfo::default();
    };
    let is_symlink = link.file_type().is_symlink();
    let is_dir = if is_symlink {
        std::fs::metadata(path).is_ok_and(|m| m.is_dir())
    } else {
        link.is_dir()
    };
    DiskInfo {
        exists: true,
        is_dir,
        is_symlink,
    }
}

/// `~/rel` when `path` is inside the home folder, else the absolute path.
fn deny_form(path: &Path, user_home: Option<&Path>) -> String {
    if let Some(rel) = user_home.and_then(|h| path.strip_prefix(h).ok()) {
        if rel.as_os_str().is_empty() {
            return "~".to_owned();
        }
        return format!("~/{}", rel.to_string_lossy());
    }
    path.to_string_lossy().into_owned()
}

/// Builds the node for `path` (as listed) from the deny rules.
pub fn evaluate_node(
    rules: &DenyRules,
    paths: &SandboxPolicyPaths,
    name: String,
    path: &Path,
) -> TreeNode {
    let info = disk_info(path);
    let resolved = canonicalize_best_effort(path);
    let covering: Option<&DenyRule> = rules.covering(&resolved);
    let exact = |source: DenySource| {
        rules
            .rules()
            .iter()
            .find(|r| r.source == source && r.path == resolved)
    };
    let user_entry = exact(DenySource::User).map(|r| r.entry.clone());
    let core_entry = exact(DenySource::Core).is_some();
    let denied_inside = if covering.is_some() {
        0
    } else {
        rules.inside(&resolved).count()
    };
    let nested_user_entries = if covering.is_some() {
        rules
            .inside(&resolved)
            .filter(|r| r.source == DenySource::User)
            .map(|r| r.entry.clone())
            .collect()
    } else {
        Vec::new()
    };
    let status = match (covering, denied_inside) {
        (Some(_), _) => TreeStatus::Denied,
        (None, 0) => TreeStatus::Allowed,
        (None, _) => TreeStatus::Mixed,
    };
    TreeNode {
        name,
        path: path.to_string_lossy().into_owned(),
        deny_form: deny_form(path, paths.user_home.as_deref()),
        is_dir: info.is_dir || (!info.exists && rules.inside(&resolved).next().is_some()),
        is_symlink: info.is_symlink,
        exists: info.exists,
        status,
        reason: covering.map(|r| r.reason.clone()),
        source: covering.map(|r| r.source),
        matched_entry: covering.map(|r| r.entry.clone()),
        explanation: covering.map(DenyRule::explanation),
        per_bot: covering.is_some_and(|r| r.per_bot),
        user_entry,
        core_entry,
        denied_inside,
        nested_user_entries,
    }
}

fn sort_nodes(nodes: &mut [TreeNode]) {
    nodes.sort_by(|a, b| match (a.is_dir, b.is_dir) {
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        _ => a
            .name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.name.cmp(&b.name)),
    });
}

/// The roots: the home folder, plus `/` when a deny entry lies outside the home folder (or the
/// home folder is unknown).
pub fn tree_roots(rules: &DenyRules, paths: &SandboxPolicyPaths) -> TreeListing {
    let mut children = Vec::new();
    let home = paths.user_home.as_deref();
    if let Some(home) = home {
        children.push(evaluate_node(rules, paths, "~".to_owned(), home));
    }
    let home_resolved = home.map(canonicalize_best_effort);
    let outside_home = rules.rules().iter().any(|r| {
        home_resolved
            .as_ref()
            .is_none_or(|h| !r.path.starts_with(h))
    });
    if outside_home {
        children.push(evaluate_node(rules, paths, "/".to_owned(), Path::new("/")));
    }
    TreeListing {
        path: None,
        children,
        truncated: false,
    }
}

/// Lists the children of `dir` (absolute) with their status.
///
/// Refuses a folder that a deny entry covers: the tree never shows what is inside a denied
/// folder. Includes hidden files. A missing deny entry inside `dir` shows as a node with
/// `exists: false` (or as a missing folder on the way to it).
pub fn tree_children(
    rules: &DenyRules,
    paths: &SandboxPolicyPaths,
    dir: &Path,
) -> Result<TreeListing, StorageError> {
    if !dir.is_absolute() {
        return Err(StorageError::InvalidArgument(format!(
            "`{}` is not an absolute path",
            dir.display()
        )));
    }
    if dir
        .components()
        .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return Err(StorageError::InvalidArgument(format!(
            "`{}` must not contain `.` or `..`",
            dir.display()
        )));
    }
    let resolved = canonicalize_best_effort(dir);
    if let Some(rule) = rules.covering(&resolved) {
        return Err(StorageError::InvalidArgument(format!(
            "`{}` is denied ({}), so its contents are not listed",
            dir.display(),
            rule.entry
        )));
    }

    let info = disk_info(dir);
    let mut children = Vec::new();
    let mut truncated = false;
    if info.exists {
        if !info.is_dir {
            return Err(StorageError::InvalidArgument(format!(
                "`{}` is not a folder",
                dir.display()
            )));
        }
        let entries = std::fs::read_dir(dir).map_err(|e| {
            StorageError::InvalidArgument(format!("cannot list `{}`: {e}", dir.display()))
        })?;
        for entry in entries.flatten() {
            if children.len() >= MAX_TREE_CHILDREN {
                truncated = true;
                break;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            children.push(evaluate_node(
                rules,
                paths,
                name,
                &dir.join(entry.file_name()),
            ));
        }
    }

    // Deny entries inside `dir` whose first step is missing on disk.
    let mut missing: Vec<String> = Vec::new();
    for rule in rules.inside(&resolved) {
        let Ok(rel) = rule.path.strip_prefix(&resolved) else {
            continue;
        };
        let Some(Component::Normal(first)) = rel.components().next() else {
            continue;
        };
        let name = first.to_string_lossy().into_owned();
        if !dir.join(first).exists()
            && std::fs::symlink_metadata(dir.join(first)).is_err()
            && !missing.contains(&name)
        {
            missing.push(name);
        }
    }
    if !info.exists && missing.is_empty() {
        return Err(StorageError::InvalidArgument(format!(
            "`{}` does not exist",
            dir.display()
        )));
    }
    for name in missing {
        let path = dir.join(&name);
        children.push(evaluate_node(rules, paths, name, &path));
    }

    sort_nodes(&mut children);
    Ok(TreeListing {
        path: Some(dir.to_string_lossy().into_owned()),
        children,
        truncated,
    })
}

/// The Settings IPC entry point: the roots for an empty `raw`, else the children of `raw`
/// (absolute, `~` or `~/...`). Reads the user deny list from `db`.
pub async fn sandbox_tree_children(
    db: &StorageDb,
    paths: &SandboxPolicyPaths,
    raw: Option<&str>,
) -> Result<TreeListing, StorageError> {
    let rules = DenyRules::load(db, paths).await?;
    let raw = raw.map(str::trim).filter(|r| !r.is_empty());
    let paths = paths.clone();
    match raw {
        None => Ok(tree_roots(&rules, &paths)),
        Some(raw) => {
            let dir = expand_settings_path(raw, &paths)?;
            tokio::task::spawn_blocking(move || tree_children(&rules, &paths, &dir))
                .await
                .map_err(|e| StorageError::InvalidArgument(format!("tree listing failed: {e}")))?
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bs_storage::SandboxDenyRecord;
    use std::path::PathBuf;

    struct Fixture {
        _tmp: tempfile::TempDir,
        home: PathBuf,
        paths: SandboxPolicyPaths,
    }

    fn fixture() -> Fixture {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = canonicalize_best_effort(tmp.path()).join("home");
        for dir in [
            ".ssh",
            ".bot-swarm/bots/main",
            "work/app/src",
            "work/app/secrets",
            "Documents/taxes",
        ] {
            std::fs::create_dir_all(home.join(dir)).expect("mkdir");
        }
        std::fs::write(home.join(".ssh/id_ed25519"), "k").expect("write");
        std::fs::write(home.join(".zshrc"), "x").expect("write");
        std::fs::write(home.join("work/app/README.md"), "x").expect("write");
        let paths = SandboxPolicyPaths {
            user_home: Some(home.clone()),
            bot_swarm_home: home.join(".bot-swarm"),
        };
        Fixture {
            _tmp: tmp,
            home,
            paths,
        }
    }

    fn user(path: &str, note: &str) -> SandboxDenyRecord {
        SandboxDenyRecord {
            path: path.to_owned(),
            note: note.to_owned(),
            origin: "user".to_owned(),
            created_at_ms: 0,
            updated_at_ms: 0,
        }
    }

    fn child<'a>(listing: &'a TreeListing, name: &str) -> &'a TreeNode {
        listing
            .children
            .iter()
            .find(|n| n.name == name)
            .unwrap_or_else(|| panic!("no `{name}` in {:?}", listing.children))
    }

    #[test]
    fn statuses_follow_the_core_and_user_deny_lists() -> anyhow::Result<()> {
        let f = fixture();
        let rules = DenyRules::new(
            &f.paths,
            &[
                user("~/work/app/secrets", "client keys"),
                user("~/.kube", ""),
            ],
        );

        let roots = tree_roots(&rules, &f.paths);
        assert_eq!(roots.children.len(), 1, "every entry is inside home");
        let home = &roots.children[0];
        assert_eq!((home.name.as_str(), home.status), ("~", TreeStatus::Mixed));
        assert!(home.denied_inside >= 3);

        let top = tree_children(&rules, &f.paths, &f.home)?;
        // Hidden files are listed; folders come first.
        assert!(top.children.iter().any(|n| n.name == ".zshrc"));
        assert!(top.children.first().is_some_and(|n| n.is_dir));

        let ssh = child(&top, ".ssh");
        assert_eq!(ssh.status, TreeStatus::Denied);
        assert_eq!(ssh.source, Some(DenySource::Core));
        assert!(ssh.core_entry && ssh.user_entry.is_none());
        assert_eq!(ssh.reason.as_deref(), Some("SSH private keys"));

        let bs = child(&top, ".bot-swarm");
        assert_eq!(bs.status, TreeStatus::Denied);
        assert!(bs
            .reason
            .as_deref()
            .is_some_and(|r| r.contains("Bot Swarm")));

        let work = child(&top, "work");
        assert_eq!((work.status, work.denied_inside), (TreeStatus::Mixed, 1));
        assert_eq!(work.deny_form, "~/work");

        // A missing user entry still shows, so that it can be removed.
        let kube = child(&top, ".kube");
        assert!(!kube.exists);
        assert_eq!(kube.status, TreeStatus::Denied);
        assert_eq!(kube.user_entry.as_deref(), Some("~/.kube"));

        let docs = child(&top, "Documents");
        assert_eq!((docs.status, docs.denied_inside), (TreeStatus::Allowed, 0));
        assert!(docs.reason.is_none() && docs.source.is_none());

        let app = tree_children(&rules, &f.paths, &f.home.join("work/app"))?;
        let secrets = child(&app, "secrets");
        assert_eq!(secrets.status, TreeStatus::Denied);
        assert_eq!(secrets.source, Some(DenySource::User));
        assert_eq!(secrets.user_entry.as_deref(), Some("~/work/app/secrets"));
        assert_eq!(secrets.reason.as_deref(), Some("client keys"));
        assert!(secrets
            .explanation
            .as_deref()
            .is_some_and(|e| e.contains("Exception")));
        assert_eq!(child(&app, "src").status, TreeStatus::Allowed);
        assert_eq!(child(&app, "README.md").status, TreeStatus::Allowed);
        assert!(!child(&app, "README.md").is_dir);
        Ok(())
    }

    #[test]
    fn a_denied_folder_is_never_listed() {
        let f = fixture();
        let rules = DenyRules::new(&f.paths, &[user("~/Documents", "")]);
        for denied in [
            f.home.join(".ssh"),
            f.home.join(".bot-swarm"),
            f.home.join(".bot-swarm/bots/main"),
            f.home.join("Documents"),
            f.home.join("Documents/taxes"),
        ] {
            let err = tree_children(&rules, &f.paths, &denied).unwrap_err();
            assert!(err.to_string().contains("not listed"), "{err}");
        }
        // `..` cannot walk around the check.
        assert!(tree_children(&rules, &f.paths, &f.home.join("work/../.ssh")).is_err());
        assert!(tree_children(&rules, &f.paths, Path::new("relative")).is_err());

        // A user entry inside a denied folder is named on that folder, so it can be removed.
        let rules = DenyRules::new(
            &f.paths,
            &[user("~/Documents", ""), user("~/Documents/taxes", "")],
        );
        let top = tree_children(&rules, &f.paths, &f.home).expect("home");
        assert_eq!(
            child(&top, "Documents").nested_user_entries,
            vec!["~/Documents/taxes".to_owned()]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_into_a_denied_folder_is_denied_and_not_listed() -> anyhow::Result<()> {
        let f = fixture();
        let rules = DenyRules::new(&f.paths, &[]);
        std::os::unix::fs::symlink(f.home.join(".ssh"), f.home.join("work/keys"))?;
        let work = tree_children(&rules, &f.paths, &f.home.join("work"))?;
        let keys = child(&work, "keys");
        assert!(keys.is_symlink && keys.is_dir);
        assert_eq!(keys.status, TreeStatus::Denied);
        assert_eq!(keys.deny_form, "~/work/keys");
        assert!(tree_children(&rules, &f.paths, &f.home.join("work/keys")).is_err());
        Ok(())
    }

    #[test]
    fn the_per_bot_entry_and_entries_outside_home_are_reported() -> anyhow::Result<()> {
        let f = fixture();
        // A Bot Swarm home outside the user's home shows the per-Bot entry and a `/` root.
        let bs_home = f.home.parent().expect("parent").join("bs");
        std::fs::create_dir_all(bs_home.join("bots/main"))?;
        let paths = SandboxPolicyPaths {
            user_home: Some(f.home.clone()),
            bot_swarm_home: bs_home.clone(),
        };
        let rules = DenyRules::new(&paths, &[]);
        let roots = tree_roots(&rules, &paths);
        let slash = child(&roots, "/");
        assert_eq!(slash.status, TreeStatus::Mixed);

        let bots = evaluate_node(&rules, &paths, "bots".to_owned(), &bs_home.join("bots"));
        assert_eq!(bots.status, TreeStatus::Denied);
        assert!(bots.per_bot && bots.core_entry);
        assert!(bots
            .explanation
            .as_deref()
            .is_some_and(|e| e.contains("except the Bot")));
        assert_eq!(bots.deny_form, bs_home.join("bots").to_string_lossy());

        // A missing folder on the way to a deny entry is shown and can be opened.
        let rules = DenyRules::new(&f.paths, &[user("~/gone/deep/secret", "")]);
        let top = tree_children(&rules, &f.paths, &f.home)?;
        let gone = child(&top, "gone");
        assert!(!gone.exists && gone.is_dir);
        assert_eq!(gone.status, TreeStatus::Mixed);
        let deep = tree_children(&rules, &f.paths, &f.home.join("gone"))?;
        assert_eq!(child(&deep, "deep").status, TreeStatus::Mixed);
        assert!(tree_children(&rules, &f.paths, &f.home.join("nothing-here")).is_err());
        Ok(())
    }
}
