//! The `toolchain` extension: the Bot can build and test Rust and Node projects with the
//! toolchain that is installed on this machine.
//!
//! Everything it opens is **read-only**: the folders of `cargo`, `rustc`, `node` and `npm`, the
//! `npm` package folder, the Rustup home, and the developer folder of the system (the linker
//! and the SDK). It never opens `~/.cargo` as a whole (with
//! `credentials.toml`), `~/.npmrc`, or any other user folder. Build caches move into the
//! workspace (`<workspace>/.bot-swarm-cache/`), so no session writes the user's shared caches.
//!
//! It is **off by default**: the user switches it on for a Bot.

use std::path::{Path, PathBuf};

use crate::contract::{
    AccessRequest, Applicability, Ceiling, Contribution, Decision, ExtensionError, ExtensionHost,
    ExtensionManifest, FsRule, NetRule, PathScope, SandboxExtension, SessionSecurityContext,
    UserNotice,
};

/// Identifier of the built-in toolchain extension.
pub const TOOLCHAIN_EXTENSION_ID: &str = "bundled.sandbox.toolchain";

/// Workspace folder that holds the build caches of this extension (git-ignored).
pub const TOOLCHAIN_CACHE_DIR: &str = ".bot-swarm-cache";

/// Executables whose folders the extension may open.
const BINARIES: [&str; 4] = ["cargo", "rustc", "node", "npm"];

/// Package registries the session may reach in proxy mode.
const REGISTRY_HOSTS: [&str; 4] = [
    "crates.io",
    "index.crates.io",
    "static.crates.io",
    "registry.npmjs.org",
];

/// The built-in toolchain extension.
#[derive(Debug, Clone)]
pub struct ToolchainExtension {
    manifest: ExtensionManifest,
    /// The Rustup home that the ceiling names, if the user's home is known.
    rustup_home: Option<PathBuf>,
}

impl Default for ToolchainExtension {
    fn default() -> Self {
        Self::new()
    }
}

impl ToolchainExtension {
    /// Creates the extension for the user's home from the `HOME` of this process.
    pub fn new() -> Self {
        Self::with_home(std::env::var_os("HOME").map(PathBuf::from))
    }

    /// Creates the extension for the user's home `home`. The ceiling opens `<home>/.rustup`.
    pub fn with_home(home: Option<PathBuf>) -> Self {
        let rustup_home = home.map(|home| home.join(".rustup"));
        let mut scopes: Vec<PathScope> = BINARIES
            .iter()
            .map(|name| PathScope::HostBinaryDir((*name).to_owned()))
            .collect();
        let path_prepend = scopes.clone();
        scopes.push(PathScope::HostBinaryPackageDir("npm".to_owned()));
        scopes.push(PathScope::DeveloperDir);
        if let Some(rustup) = &rustup_home {
            scopes.push(PathScope::Absolute(rustup.clone()));
        }
        Self {
            manifest: ExtensionManifest {
                id: TOOLCHAIN_EXTENSION_ID.to_owned(),
                version: "1.0.0".to_owned(),
                description: "Lets the Bot build and test Rust and Node projects with the \
                              toolchain installed on this machine."
                    .to_owned(),
                uses: Vec::new(),
                ceiling: Ceiling {
                    env: vec![
                        "RUSTUP_HOME".to_owned(),
                        "CARGO_HOME".to_owned(),
                        "NPM_CONFIG_CACHE".to_owned(),
                        "DEVELOPER_DIR".to_owned(),
                        "SDKROOT".to_owned(),
                    ],
                    fs_read: scopes,
                    path_prepend,
                    net: REGISTRY_HOSTS.iter().map(|h| (*h).to_owned()).collect(),
                    ..Ceiling::default()
                },
                // It opens host toolchain folders, so the user must switch it on.
                default_enabled: false,
            },
            rustup_home,
        }
    }

    /// The Rustup home to open: `RUSTUP_HOME` of the host, else `<HOME>/.rustup`. Only a
    /// folder that lies inside the ceiling's Rustup home counts; anything else would stop the
    /// session at the kernel's ceiling check.
    fn rustup_home(&self, host: &dyn ExtensionHost) -> Option<PathBuf> {
        let ceiling = self.rustup_home.as_ref()?;
        let candidate = host
            .host_env("RUSTUP_HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                host.host_env("HOME")
                    .map(|home| Path::new(&home).join(".rustup"))
            })?;
        let candidate = host.resolve_path(&candidate);
        (candidate.is_absolute()
            && candidate.starts_with(host.resolve_path(ceiling))
            && host.is_dir(&candidate))
        .then_some(candidate)
    }
}

/// The real folder of host executable `name`, after its symbolic links.
fn binary_dir(host: &dyn ExtensionHost, name: &str) -> Option<PathBuf> {
    let binary = host.find_host_binary(name)?;
    host.resolve_path(&binary)
        .parent()
        .filter(|dir| dir.is_absolute())
        .map(Path::to_path_buf)
}

/// The `npm` package folder (`.../node_modules/npm`), when `npm` is the usual script link.
/// Any other layout gets no package folder, so the grant never grows to a whole prefix.
fn npm_package_dir(host: &dyn ExtensionHost) -> Option<PathBuf> {
    let package = binary_dir(host, "npm")?.parent()?.to_path_buf();
    let is_npm = package.file_name().is_some_and(|name| name == "npm");
    let in_node_modules = package
        .parent()
        .and_then(Path::file_name)
        .is_some_and(|name| name == "node_modules");
    (is_npm && in_node_modules).then_some(package)
}

impl SandboxExtension for ToolchainExtension {
    fn manifest(&self) -> &ExtensionManifest {
        &self.manifest
    }

    fn detect(&self, _ctx: &SessionSecurityContext, host: &dyn ExtensionHost) -> Applicability {
        if host.find_host_binary("cargo").is_some() || host.find_host_binary("node").is_some() {
            Applicability::Applies
        } else {
            Applicability::NotApplicable(
                "neither cargo nor node is installed on this machine".to_owned(),
            )
        }
    }

    fn prepare(
        &self,
        ctx: &SessionSecurityContext,
        host: &dyn ExtensionHost,
    ) -> Result<Contribution, ExtensionError> {
        let workspace = host.resolve_path(&ctx.workspace_root);
        let cache = workspace.join(TOOLCHAIN_CACHE_DIR);
        let mut contribution = Contribution::default();
        let add_dir = |contribution: &mut Contribution, dir: PathBuf| {
            if !contribution.path_prepend.contains(&dir) {
                contribution.fs.push(FsRule::read(dir.clone()));
                contribution.path_prepend.push(dir);
            }
        };

        let rust = host.find_host_binary("cargo").is_some();
        if rust {
            for name in ["cargo", "rustc"] {
                if let Some(dir) = binary_dir(host, name) {
                    add_dir(&mut contribution, dir);
                }
            }
            // Rustup's toolchains live here. The agent's `HOME` is not the user's, so the
            // variable must name it.
            if let Some(rustup) = self.rustup_home(host) {
                contribution.fs.push(FsRule::read(rustup.clone()));
                contribution
                    .env
                    .insert("RUSTUP_HOME".to_owned(), path_string(&rustup));
            }
            contribution
                .env
                .insert("CARGO_HOME".to_owned(), path_string(&cache.join("cargo")));
            // The linker and the SDK. Without the variables, `cc` asks `xcrun` for the
            // developer folder that the user selected, which can be an `Xcode.app` that the
            // sandbox does not open. The variables name the folder that is open.
            if let Some(developer) = host.developer_dir() {
                let sdk = [
                    developer.join("SDKs/MacOSX.sdk"),
                    developer.join("Platforms/MacOSX.platform/Developer/SDKs/MacOSX.sdk"),
                ]
                .into_iter()
                .find(|sdk| host.is_dir(sdk));
                if let Some(sdk) = sdk {
                    contribution
                        .env
                        .insert("SDKROOT".to_owned(), path_string(&sdk));
                }
                contribution
                    .env
                    .insert("DEVELOPER_DIR".to_owned(), path_string(&developer));
                contribution.fs.push(FsRule::read(developer));
            }
        }
        let node = host.find_host_binary("node").is_some();
        if node {
            for name in ["node", "npm"] {
                if let Some(dir) = binary_dir(host, name) {
                    add_dir(&mut contribution, dir);
                }
            }
            if let Some(package) = npm_package_dir(host) {
                contribution.fs.push(FsRule::read(package));
            }
            contribution.env.insert(
                "NPM_CONFIG_CACHE".to_owned(),
                path_string(&cache.join("npm")),
            );
        }
        if !rust && !node {
            return Err(ExtensionError::Unavailable(
                "neither cargo nor node is installed on this machine".to_owned(),
            ));
        }
        contribution
            .network
            .extend(REGISTRY_HOSTS.iter().map(|host| NetRule::host(*host)));
        contribution.notices.push(UserNotice {
            text: "This Bot can run cargo and node from this machine. It reads the toolchain \
                   folders but cannot change them, and its build caches stay in the workspace."
                .to_owned(),
        });
        contribution.preamble = Some(format!(
            "Toolchain: the Rust/Node toolchain is read-only. Build caches go to \
             `{TOOLCHAIN_CACHE_DIR}/` in the workspace (CARGO_HOME, NPM_CONFIG_CACHE). Network is \
             limited to crates.io and the npm registry. Run `cargo fetch` / `npm ci` once \
             before offline steps."
        ));
        Ok(contribution)
    }

    fn decide(&self, request: &AccessRequest) -> Decision {
        match request {
            AccessRequest::Extension { extension_id, what }
                if extension_id == TOOLCHAIN_EXTENSION_ID =>
            {
                Decision::AskUser {
                    prompt: format!(
                        "The toolchain extension ({TOOLCHAIN_EXTENSION_ID}) asks for: {what}"
                    ),
                }
            }
            _ => Decision::NotMine,
        }
    }
}

fn path_string(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::Arc;

    use bs_proto::{BotId, SessionId, SessionKind};
    use tempfile::TempDir;

    use super::*;
    use crate::contract::NetworkMode;
    use crate::kernel::{BaseGrants, SecurityKernel, SessionPlan};
    use crate::settings::SecuritySettings;

    /// A host whose binaries and environment the test chooses.
    #[derive(Default)]
    struct FakeHost {
        binaries: BTreeMap<String, PathBuf>,
        env: BTreeMap<String, String>,
        developer_dir: Option<PathBuf>,
    }

    impl ExtensionHost for FakeHost {
        fn find_host_binary(&self, name: &str) -> Option<PathBuf> {
            self.binaries.get(name).cloned()
        }
        fn developer_dir(&self) -> Option<PathBuf> {
            self.developer_dir.clone()
        }
        fn is_dir(&self, path: &Path) -> bool {
            path.is_dir()
        }
        fn is_file(&self, path: &Path) -> bool {
            path.is_file()
        }
        fn resolve_path(&self, path: &Path) -> PathBuf {
            std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
        }
        fn host_env(&self, name: &str) -> Option<String> {
            self.env.get(name).cloned()
        }
        fn git_common_dir(&self, _workspace: &Path) -> Option<PathBuf> {
            None
        }
    }

    /// A fake machine: a home with `.cargo/bin`, `.rustup`, `.cargo/credentials.toml` and
    /// `.npmrc`, and an nvm-style Node install whose `npm` links into its package folder.
    struct Machine {
        _tmp: TempDir,
        root: PathBuf,
        home: PathBuf,
        workspace: PathBuf,
        cargo_bin: PathBuf,
        node_bin: PathBuf,
        npm_package: PathBuf,
    }

    fn machine() -> Machine {
        let tmp = TempDir::new().expect("temp dir");
        let root = std::fs::canonicalize(tmp.path()).expect("canonical temp dir");
        let home = root.join("home");
        let cargo_bin = home.join(".cargo/bin");
        let node_prefix = home.join(".nvm/versions/node/v22.0.0");
        let node_bin = node_prefix.join("bin");
        let npm_package = node_prefix.join("lib/node_modules/npm");
        let workspace = root.join("ws");
        for dir in [
            &cargo_bin,
            &home.join(".rustup/toolchains"),
            &node_bin,
            &npm_package.join("bin"),
            &workspace,
            &root.join("sockets"),
            &root.join("tmp"),
        ] {
            std::fs::create_dir_all(dir).expect("create dir");
        }
        for file in [
            cargo_bin.join("cargo"),
            cargo_bin.join("rustc"),
            node_bin.join("node"),
            npm_package.join("bin/npm-cli.js"),
            home.join(".cargo/credentials.toml"),
            home.join(".npmrc"),
        ] {
            std::fs::write(&file, "").expect("write file");
        }
        std::os::unix::fs::symlink(npm_package.join("bin/npm-cli.js"), node_bin.join("npm"))
            .expect("npm link");
        Machine {
            _tmp: tmp,
            root,
            home,
            workspace,
            cargo_bin,
            node_bin,
            npm_package,
        }
    }

    fn host_with(m: &Machine, binaries: &[&str]) -> FakeHost {
        let all = BTreeMap::from([
            ("cargo", m.cargo_bin.join("cargo")),
            ("rustc", m.cargo_bin.join("rustc")),
            ("node", m.node_bin.join("node")),
            ("npm", m.node_bin.join("npm")),
        ]);
        FakeHost {
            binaries: binaries
                .iter()
                .map(|name| ((*name).to_owned(), all[name].clone()))
                .collect(),
            env: BTreeMap::from([("HOME".to_owned(), path_string(&m.home))]),
            developer_dir: None,
        }
    }

    fn context(m: &Machine) -> SessionSecurityContext {
        let sockets = m.root.join("sockets");
        SessionSecurityContext {
            session_id: SessionId::new("sess_toolchain"),
            session_kind: SessionKind::Task,
            bot_id: Some(BotId::new("bot_builder")),
            bot_name: Some("Builder".to_owned()),
            project_id: None,
            workspace_root: m.workspace.clone(),
            trusted_git_common_dir: None,
            session_dir: SecurityKernel::session_dir(&sockets),
            session_tmp: m.root.join("tmp"),
            socket_dir: sockets,
            network: NetworkMode::Open,
            gateway: None,
            enabled_extensions: BTreeSet::new(),
            extension_grants: BTreeMap::new(),
        }
    }

    fn plan_for(m: &Machine, host: FakeHost, enabled: bool) -> SessionPlan {
        let kernel = SecurityKernel::new(Arc::new(host));
        kernel.register(Arc::new(ToolchainExtension::with_home(Some(
            m.home.clone(),
        ))));
        let base = BaseGrants {
            denied: vec![m.home.join(".ssh"), m.home.join(".bot-swarm")],
            session_tmp: m.root.join("tmp"),
            ..BaseGrants::default()
        };
        kernel
            .plan_session(&context(m), base, &|_| enabled)
            .expect("plan")
    }

    #[test]
    fn detects_a_machine_with_cargo_or_node() {
        let m = machine();
        let extension = ToolchainExtension::with_home(Some(m.home.clone()));
        for binaries in [&["cargo"][..], &["node"][..], &["cargo", "node"][..]] {
            assert_eq!(
                extension.detect(&context(&m), &host_with(&m, binaries)),
                Applicability::Applies,
                "{binaries:?}"
            );
        }
    }

    #[test]
    fn reports_when_no_toolchain_is_installed() {
        let m = machine();
        let extension = ToolchainExtension::with_home(Some(m.home.clone()));
        assert_eq!(
            extension.detect(&context(&m), &host_with(&m, &[])),
            Applicability::NotApplicable(
                "neither cargo nor node is installed on this machine".to_owned()
            )
        );
    }

    #[test]
    fn contributes_read_only_toolchain_paths_and_workspace_caches() {
        let m = machine();
        let full = || host_with(&m, &["cargo", "rustc", "node", "npm"]);
        let plan = plan_for(&m, full(), true);
        assert_eq!(
            plan.active_extensions,
            vec![TOOLCHAIN_EXTENSION_ID.to_owned()]
        );

        for key in ["CARGO_HOME", "NPM_CONFIG_CACHE"] {
            let value = PathBuf::from(&plan.env[key]);
            assert!(
                value.starts_with(m.workspace.join(TOOLCHAIN_CACHE_DIR)),
                "{key} = {}",
                value.display()
            );
        }
        let rustup = m.home.join(".rustup");
        assert_eq!(PathBuf::from(&plan.env["RUSTUP_HOME"]), rustup);

        // Read-only: nothing this extension adds is writable.
        assert!(plan.writable.iter().all(|p| !p.starts_with(&m.home)));
        let allowed = [
            rustup.clone(),
            m.cargo_bin.clone(),
            m.node_bin.clone(),
            m.npm_package.join("bin"),
            m.npm_package.clone(),
        ];
        let contributed: Vec<&PathBuf> = plan
            .readable
            .iter()
            .filter(|p| p.starts_with(&m.root))
            .filter(|p| !p.starts_with(m.root.join("sockets")))
            .collect();
        assert!(!contributed.is_empty());
        for path in contributed {
            assert!(
                allowed.contains(path),
                "unexpected read: {}",
                path.display()
            );
            let text = path.to_string_lossy();
            assert!(!text.contains("credentials.toml") && !text.contains(".npmrc"));
            assert_ne!(path, &m.home.join(".cargo"), "never ~/.cargo as a whole");
            assert!(!m.home.starts_with(path), "never the home or above it");
        }

        // Switched off: none of it.
        let off = plan_for(&m, full(), false);
        for key in ["CARGO_HOME", "NPM_CONFIG_CACHE", "RUSTUP_HOME"] {
            assert!(!off.env.contains_key(key), "{key}");
        }
        assert!(off.readable.iter().all(|p| !p.starts_with(&m.home)));
    }

    /// `cc` asks `xcrun` for the selected developer folder, which the sandbox may not open.
    /// With cargo, the extension names the folder that is open, and its SDK.
    #[test]
    fn a_rust_build_gets_the_developer_folder_and_its_sdk() {
        let m = machine();
        let developer = m.root.join("Developer");
        let sdk = developer.join("SDKs/MacOSX.sdk");
        std::fs::create_dir_all(&sdk).expect("sdk");
        let host = |binaries: &[&str]| FakeHost {
            developer_dir: Some(developer.clone()),
            ..host_with(&m, binaries)
        };

        let plan = plan_for(&m, host(&["cargo", "rustc"]), true);
        assert_eq!(PathBuf::from(&plan.env["DEVELOPER_DIR"]), developer);
        assert_eq!(PathBuf::from(&plan.env["SDKROOT"]), sdk);
        assert!(plan.readable.contains(&developer));
        assert!(!plan.writable.iter().any(|p| p.starts_with(&developer)));

        // Node alone links nothing, and a session without the extension gets none of it.
        for plan in [
            plan_for(&m, host(&["node", "npm"]), true),
            plan_for(&m, host(&["cargo", "rustc"]), false),
        ] {
            assert!(!plan.env.contains_key("DEVELOPER_DIR"));
            assert!(!plan.env.contains_key("SDKROOT"));
            assert!(!plan.readable.contains(&developer));
        }
    }

    #[test]
    fn a_rustup_home_outside_the_ceiling_is_not_opened() {
        let m = machine();
        let elsewhere = m.root.join("elsewhere");
        std::fs::create_dir_all(&elsewhere).expect("dir");
        let mut host = host_with(&m, &["cargo"]);
        host.env
            .insert("RUSTUP_HOME".to_owned(), path_string(&elsewhere));
        let plan = plan_for(&m, host, true);
        assert!(!plan.env.contains_key("RUSTUP_HOME"));
        assert!(!plan.readable.contains(&elsewhere));
    }

    #[test]
    fn the_extension_is_off_by_default() {
        let extension = ToolchainExtension::with_home(None);
        assert!(!extension.manifest().default_enabled);
        let mut settings = SecuritySettings::default();
        assert!(!settings.extension_enabled(TOOLCHAIN_EXTENSION_ID, false, None, None));
        settings
            .bots
            .entry("bot_builder".to_owned())
            .or_default()
            .extensions
            .insert(TOOLCHAIN_EXTENSION_ID.to_owned(), true);
        assert!(settings.extension_enabled(
            TOOLCHAIN_EXTENSION_ID,
            false,
            Some("bot_builder"),
            None
        ));
        assert!(!settings.extension_enabled(
            TOOLCHAIN_EXTENSION_ID,
            false,
            Some("bot_other"),
            None
        ));
    }

    #[test]
    fn extension_requests_go_to_the_user() {
        let extension = ToolchainExtension::with_home(None);
        let decision = extension.decide(&AccessRequest::Extension {
            extension_id: TOOLCHAIN_EXTENSION_ID.to_owned(),
            what: "write ~/.rustup".to_owned(),
        });
        assert!(
            matches!(&decision, Decision::AskUser { prompt } if prompt.contains("write ~/.rustup")),
            "{decision:?}"
        );
        let other = extension.decide(&AccessRequest::Extension {
            extension_id: "bundled.sandbox.git".to_owned(),
            what: "x".to_owned(),
        });
        assert_eq!(other, Decision::NotMine);
    }
}
