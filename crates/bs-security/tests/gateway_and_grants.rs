//! Tests for the session gateway plan (the `gh` extension, git over HTTPS), the proxy network
//! mode and access grants. The end-to-end tests run the real `gh`, `git` and `curl` under
//! Seatbelt against a local fake upstream; no request leaves the machine.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::Result;
use bs_proto::{BotId, SessionId, SessionKind};
use bs_security::{
    gh_placeholder_token, AccessRequest, Applicability, AuthScheme, BaseGrants, BrokerSpec,
    Ceiling, Contribution, ExtensionError, ExtensionHost, ExtensionManifest, GatewayEndpoint,
    Grant, GrantScope, GrantSet, HttpRoute, NetRule, NetworkMode, SandboxExtension, SecretOwner,
    SecretRef, SecurityError, SecurityKernel, SessionSecurityContext, SocketFilterPolicy,
    SystemExtensionHost, GH_EXTENSION_ID, GIT_EXTENSION_ID, SECRET_KIND_GITHUB_TOKEN,
    SECRET_KIND_GIT_HTTPS,
};
use tempfile::TempDir;

const TOKEN_SECRET: &str = "github.token.test";

/// A host that finds real binaries and offers one GitHub token.
struct TokenHost {
    system: SystemExtensionHost,
    owner: SecretOwner,
    offer_token: bool,
}

impl TokenHost {
    fn new(owner: SecretOwner) -> Arc<Self> {
        Arc::new(Self {
            system: SystemExtensionHost::new(
                ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"]
                    .into_iter()
                    .map(PathBuf::from)
                    .collect(),
            ),
            owner,
            offer_token: true,
        })
    }

    fn token(&self) -> SecretRef {
        SecretRef::new(TOKEN_SECRET, "your gh login octocat").owned_by(self.owner)
    }
}

impl ExtensionHost for TokenHost {
    fn find_host_binary(&self, name: &str) -> Option<PathBuf> {
        // `gh` may be missing on a build machine; the plan tests need it to "exist".
        self.system
            .find_host_binary(name)
            .or_else(|| (name == "gh").then(|| PathBuf::from("/nonexistent/gh")))
    }
    fn developer_dir(&self) -> Option<PathBuf> {
        self.system.developer_dir()
    }
    fn is_dir(&self, path: &Path) -> bool {
        path.is_dir()
    }
    fn is_file(&self, path: &Path) -> bool {
        path.is_file()
    }
    fn host_env(&self, _name: &str) -> Option<String> {
        None
    }
    fn git_common_dir(&self, workspace: &Path) -> Option<PathBuf> {
        self.system.git_common_dir(workspace)
    }
    fn secret_refs(&self, kind: &str, _ctx: &SessionSecurityContext) -> Vec<SecretRef> {
        if !self.offer_token {
            return Vec::new();
        }
        match kind {
            SECRET_KIND_GITHUB_TOKEN => vec![self.token()],
            SECRET_KIND_GIT_HTTPS => vec![self.token().for_host("github.com")],
            _ => Vec::new(),
        }
    }
}

struct Fixture {
    _tmp: TempDir,
    root: PathBuf,
    workspace: PathBuf,
    session_tmp: PathBuf,
    home: PathBuf,
}

fn fixture() -> Result<Fixture> {
    // `/private/tmp` keeps socket paths short (a Unix socket path is limited to ~100 bytes).
    let tmp = tempfile::Builder::new()
        .prefix("bsgw")
        .tempdir_in("/private/tmp")?;
    let root = std::fs::canonicalize(tmp.path())?;
    let workspace = root.join("ws");
    let session_tmp = root.join("tmp");
    let home = root.join("home");
    for dir in [&workspace, &session_tmp, &home, &root.join("s")] {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::create_dir_all(home.join(".ssh"))?;
    Ok(Fixture {
        _tmp: tmp,
        root,
        workspace,
        session_tmp,
        home,
    })
}

fn endpoint(fx: &Fixture, port: u16) -> GatewayEndpoint {
    GatewayEndpoint {
        socket: fx.root.join("s").join("gw.sock"),
        port,
        token: "sessiontoken".to_owned(),
    }
}

fn context(
    fx: &Fixture,
    network: NetworkMode,
    gateway: Option<GatewayEndpoint>,
) -> SessionSecurityContext {
    SessionSecurityContext {
        session_id: SessionId::new("sess_gw"),
        session_kind: SessionKind::Chat,
        bot_id: Some(BotId::new("bot_main")),
        bot_name: Some("Main".to_owned()),
        project_id: None,
        workspace_root: fx.workspace.clone(),
        trusted_git_common_dir: None,
        session_dir: SecurityKernel::session_dir(&fx.root.join("s")),
        session_tmp: fx.session_tmp.clone(),
        socket_dir: fx.root.join("s"),
        network,
        gateway,
        enabled_extensions: [GIT_EXTENSION_ID, GH_EXTENSION_ID]
            .into_iter()
            .map(str::to_owned)
            .collect(),
        extension_grants: Default::default(),
    }
}

fn base(fx: &Fixture) -> BaseGrants {
    let mut env = BTreeMap::new();
    env.insert("PATH".to_owned(), "/usr/bin:/bin".to_owned());
    env.insert("HOME".to_owned(), fx.home.to_string_lossy().into_owned());
    env.insert(
        "TMPDIR".to_owned(),
        fx.session_tmp.to_string_lossy().into_owned(),
    );
    BaseGrants {
        writable: vec![fx.session_tmp.clone()],
        denied: vec![fx.home.join(".ssh")],
        env,
        session_tmp: fx.session_tmp.clone(),
        ..BaseGrants::default()
    }
}

fn gateway_of(plan: &bs_security::SessionPlan) -> Option<(&[HttpRoute], Option<&Vec<NetRule>>)> {
    plan.brokers.iter().find_map(|broker| match broker {
        BrokerSpec::HttpGateway {
            routes,
            egress_allow,
            ..
        } => Some((routes.as_slice(), egress_allow.as_ref())),
        _ => None,
    })
}

#[test]
fn gh_and_git_route_github_through_the_gateway_and_never_hold_the_token() -> Result<()> {
    let fx = fixture()?;
    let kernel = SecurityKernel::with_builtin_extensions(TokenHost::new(SecretOwner::User));
    let ctx = context(&fx, NetworkMode::Open, Some(endpoint(&fx, 45678)));
    let plan = kernel.plan_session(&ctx, base(&fx), &|id| {
        id == GIT_EXTENSION_ID || id == GH_EXTENSION_ID
    })?;

    let (routes, egress) = gateway_of(&plan).expect("a gateway");
    assert!(egress.is_none(), "open mode has no proxy");
    let route = |host: &str| routes.iter().find(|r| r.host == host);
    let api = route("api.github.com").expect("api route");
    let credential = api.credential.as_ref().expect("api credential");
    assert_eq!(credential.scheme, AuthScheme::Token);
    assert_eq!(credential.secret.name, TOKEN_SECRET);
    assert!(route("uploads.github.com").is_some_and(|r| r.credential.is_some()));
    assert!(route("*.githubusercontent.com").is_some_and(|r| r.credential.is_none()));
    let git = route("github.com").expect("git route");
    assert_eq!(
        git.credential.as_ref().map(|c| c.scheme.clone()),
        Some(AuthScheme::BasicPassword {
            username: "x-access-token".to_owned()
        })
    );

    // `gh` gets a placeholder and the socket. The agent may connect to that socket.
    assert_eq!(
        plan.env.get("GH_TOKEN").cloned(),
        Some(gh_placeholder_token("sessiontoken"))
    );
    let gh_config = std::fs::read_to_string(
        PathBuf::from(plan.env.get("GH_CONFIG_DIR").cloned().unwrap_or_default())
            .join("config.yml"),
    )?;
    assert!(gh_config.contains(&format!(
        "http_unix_socket: \"{}\"",
        fx.root.join("s/gw.sock").display()
    )));
    assert!(plan
        .unix_socket_connect
        .contains(&fx.root.join("s/gw.sock")));

    // Git sends https://github.com/ to the gateway's URL door.
    let gitconfig = std::fs::read_to_string(
        plan.env
            .get("GIT_CONFIG_GLOBAL")
            .cloned()
            .unwrap_or_default(),
    )?;
    assert!(
        gitconfig.contains(
            "[url \"http://127.0.0.1:45678/sessiontoken/https/github.com/\"]\n\tinsteadOf = https://github.com/"
        ),
        "{gitconfig}"
    );

    // The user is told that the Bot acts as the user.
    assert!(plan.notices.iter().any(|n| n.text.contains("as you")));
    assert!(plan.preamble.contains("acts as the user"));
    // No generated file and no variable holds a secret name's value: there is none to hold.
    assert!(!plan.env.values().any(|v| v.contains(TOKEN_SECRET)));

    // A stored Bot token: no "as you".
    let kernel = SecurityKernel::with_builtin_extensions(TokenHost::new(SecretOwner::Bot));
    let plan = kernel.plan_session(&ctx, base(&fx), &|id| id == GH_EXTENSION_ID)?;
    assert!(plan.notices.iter().all(|n| !n.text.contains("as you")));

    // Without a token or without a gateway, the extension steps aside and opens nothing.
    let no_token = Arc::new(TokenHost {
        system: SystemExtensionHost::default(),
        owner: SecretOwner::User,
        offer_token: false,
    });
    let plan =
        SecurityKernel::with_builtin_extensions(no_token)
            .plan_session(&ctx, base(&fx), &|id| id == GH_EXTENSION_ID)?;
    assert!(plan.active_extensions.is_empty());
    assert!(gateway_of(&plan).is_none());
    assert!(!plan.env.contains_key("GH_TOKEN"));
    Ok(())
}

/// An extension whose contribution the test chooses.
struct Scripted {
    manifest: ExtensionManifest,
    contribution: Contribution,
}

impl Scripted {
    fn new(ceiling: Ceiling, contribution: Contribution) -> Arc<Self> {
        Arc::new(Self {
            manifest: ExtensionManifest {
                id: "test.scripted".to_owned(),
                version: "0.0.1".to_owned(),
                description: "test".to_owned(),
                uses: Vec::new(),
                ceiling,
                default_enabled: false,
            },
            contribution,
        })
    }
}

impl SandboxExtension for Scripted {
    fn manifest(&self) -> &ExtensionManifest {
        &self.manifest
    }
    fn detect(&self, _: &SessionSecurityContext, _: &dyn ExtensionHost) -> Applicability {
        Applicability::Applies
    }
    fn prepare(
        &self,
        _: &SessionSecurityContext,
        _: &dyn ExtensionHost,
    ) -> Result<Contribution, ExtensionError> {
        Ok(self.contribution.clone())
    }
}

fn violation(fx: &Fixture, ceiling: Ceiling, contribution: Contribution) -> Result<String> {
    let kernel = SecurityKernel::new(TokenHost::new(SecretOwner::Bot));
    kernel.register(Scripted::new(ceiling, contribution));
    let ctx = context(fx, NetworkMode::Open, Some(endpoint(fx, 45678)));
    match kernel.plan_session(&ctx, base(fx), &|_| true) {
        Err(SecurityError::ExtensionViolation { reason, .. }) => Ok(reason),
        Err(other) => anyhow::bail!("unexpected error: {other}"),
        Ok(_) => anyhow::bail!("the kernel accepted a contribution it must refuse"),
    }
}

#[test]
fn the_ceiling_limits_gateway_hosts_secrets_network_rules_and_filters() -> Result<()> {
    let fx = fixture()?;
    let token = TokenHost::new(SecretOwner::Bot).token();
    let routed = |route: HttpRoute| Contribution {
        http_routes: vec![route],
        ..Contribution::default()
    };

    // A host outside the ceiling.
    let reason = violation(
        &fx,
        Ceiling {
            http_hosts: vec!["api.example.com".to_owned()],
            ..Ceiling::default()
        },
        routed(HttpRoute::passthrough("evil.example.com")),
    )?;
    assert!(
        reason.contains("gateway host `evil.example.com`"),
        "{reason}"
    );

    // A credential without the broker in the ceiling.
    let reason = violation(
        &fx,
        Ceiling {
            http_hosts: vec!["*".to_owned()],
            secrets: vec![SECRET_KIND_GITHUB_TOKEN.to_owned()],
            ..Ceiling::default()
        },
        routed(HttpRoute::with_credential(
            "api.example.com",
            token.clone(),
            AuthScheme::Bearer,
        )),
    )?;
    assert!(reason.contains("http_injector"), "{reason}");

    // A secret that the host does not offer for a kind in the ceiling: an extension cannot
    // name an arbitrary vault secret.
    for secrets in [Vec::new(), vec![SECRET_KIND_GITHUB_TOKEN.to_owned()]] {
        let reason = violation(
            &fx,
            Ceiling {
                http_hosts: vec!["*".to_owned()],
                brokers: vec!["http_injector".to_owned()],
                secrets: secrets.clone(),
                ..Ceiling::default()
            },
            routed(HttpRoute::with_credential(
                "api.example.com",
                if secrets.is_empty() {
                    token.clone()
                } else {
                    SecretRef::new("provider.anthropic.oauth", "someone else's secret")
                },
                AuthScheme::Bearer,
            )),
        )?;
        assert!(reason.contains("is not offered"), "{reason}");
    }

    // Only the kernel starts the gateway.
    let reason = violation(
        &fx,
        Ceiling {
            brokers: vec!["http_injector".to_owned()],
            ..Ceiling::default()
        },
        Contribution {
            brokers: vec![BrokerSpec::HttpGateway {
                endpoint: endpoint(&fx, 1),
                routes: Vec::new(),
                egress_allow: None,
            }],
            ..Contribution::default()
        },
    )?;
    assert!(reason.contains("only the kernel"), "{reason}");

    // A network rule outside the ceiling.
    let reason = violation(
        &fx,
        Ceiling {
            net: vec!["*.example.com".to_owned()],
            ..Ceiling::default()
        },
        Contribution {
            network: vec![NetRule::host("*")],
            ..Contribution::default()
        },
    )?;
    assert!(reason.contains("network host `*`"), "{reason}");

    // A socket filter: the host socket must be in the ceiling, and a container may mount only
    // what the agent can already reach.
    let docker_sock = fx.home.join("docker.sock");
    let filter = |mount: &Path| Contribution {
        brokers: vec![BrokerSpec::SocketFilter {
            socket: fx.root.join("s").join("docker.sock"),
            upstream: docker_sock.clone(),
            policy: SocketFilterPolicy::Docker {
                session_label: "sess_gw".to_owned(),
                writable_mounts: vec![mount.to_path_buf()],
                readable_mounts: Vec::new(),
                denied_paths: Vec::new(),
                write_denied_paths: Vec::new(),
            },
        }],
        ..Contribution::default()
    };
    let reason = violation(
        &fx,
        Ceiling {
            brokers: vec!["socket_filter".to_owned()],
            ..Ceiling::default()
        },
        filter(&fx.workspace),
    )?;
    assert!(reason.contains("is not in its ceiling"), "{reason}");
    let reason = violation(
        &fx,
        Ceiling {
            brokers: vec!["socket_filter".to_owned()],
            external_unix_sockets: vec![docker_sock.clone()],
            ..Ceiling::default()
        },
        filter(&fx.home),
    )?;
    assert!(reason.contains("outside the workspace"), "{reason}");
    Ok(())
}

#[test]
fn proxy_mode_sends_the_network_through_the_gateway_and_grants_widen_the_plan() -> Result<()> {
    let fx = fixture()?;
    let kernel = SecurityKernel::with_builtin_extensions(TokenHost::new(SecretOwner::Bot));
    let data = fx.root.join("data");
    let secrets = fx.home.join(".ssh").join("keys");
    std::fs::create_dir_all(&data)?;
    std::fs::create_dir_all(&secrets)?;
    let grant = |what: AccessRequest| Grant {
        what,
        scope: GrantScope::Bot,
    };
    let mut grants = base(&fx);
    grants.egress_allowlist = vec!["registry.npmjs.org".to_owned()];
    grants.grants = GrantSet::new(vec![
        grant(AccessRequest::Path {
            path: data.clone(),
            write: true,
        }),
        // A grant can never open the deny list.
        grant(AccessRequest::Path {
            path: secrets.clone(),
            write: false,
        }),
        grant(AccessRequest::NetworkHost {
            host: "internal.example.com".to_owned(),
            port: Some(8443),
        }),
        // A local service the user granted on a fixed port.
        grant(AccessRequest::NetworkHost {
            host: "localhost".to_owned(),
            port: Some(5432),
        }),
    ]);

    let ctx = context(&fx, NetworkMode::Proxy, Some(endpoint(&fx, 45678)));
    let plan = kernel.plan_session(&ctx, grants.clone(), &|id| id == GH_EXTENSION_ID)?;
    assert_eq!(plan.network, NetworkMode::Proxy);
    for name in ["HTTPS_PROXY", "HTTP_PROXY", "https_proxy", "http_proxy"] {
        assert_eq!(
            plan.env.get(name).map(String::as_str),
            Some("http://bot-swarm:sessiontoken@127.0.0.1:45678"),
            "{name}"
        );
    }
    // Only the gateway's own address bypasses the proxy; other local services go through it.
    assert_eq!(
        plan.env.get("NO_PROXY").map(String::as_str),
        Some("127.0.0.1")
    );
    // Review-3 S-M3: the sandbox opens the gateway port and granted local ports, not all of
    // loopback.
    assert_eq!(plan.loopback_ports, vec![45678, 5432]);
    let (_, egress) = gateway_of(&plan).expect("a gateway");
    let allowed: Vec<(String, Option<u16>)> = egress
        .expect("proxy mode has an allow list")
        .iter()
        .map(|rule| (rule.host.clone(), rule.port))
        .collect();
    assert!(allowed.contains(&("registry.npmjs.org".to_owned(), None)));
    assert!(allowed.contains(&("internal.example.com".to_owned(), Some(8443))));
    assert!(
        allowed.contains(&("api.github.com".to_owned(), None)),
        "a routed host is reachable"
    );
    assert!(plan.preamble.contains("through a proxy"));

    // The granted folder is writable; the denied one is not opened, and the user is told.
    assert!(plan.writable.contains(&data));
    assert!(!plan.readable.contains(&secrets) && !plan.writable.contains(&secrets));
    assert!(plan
        .notices
        .iter()
        .any(|n| n.text.contains("is not applied") && n.text.contains(".ssh")));
    assert!(plan
        .provenance
        .iter()
        .any(|p| p.source == "grant" && p.rule.contains("data")));

    let mut spec = bs_sandbox::SandboxSpec::new(&fx.workspace);
    spec.allow_network = true;
    plan.apply_to_spec(&mut spec);
    assert!(spec.local_network_only);
    assert_eq!(spec.loopback_ports, vec![45678, 5432]);

    // Proxy mode without a gateway cannot work, so the session does not start.
    let without = context(&fx, NetworkMode::Proxy, None);
    assert!(kernel.plan_session(&without, grants, &|_| false).is_err());

    // Open mode with no extension: no gateway is started at all.
    let open = context(&fx, NetworkMode::Open, Some(endpoint(&fx, 45678)));
    let plan = kernel.plan_session(&open, base(&fx), &|_| false)?;
    assert!(gateway_of(&plan).is_none());
    assert!(!plan.env.contains_key("HTTPS_PROXY"));
    Ok(())
}

/// Review-3 S-H4: a deny root (the Bot Swarm home) that the deny list names only in part,
/// around the session's own paths, still refuses every grant inside or around it, and no
/// socket directory may contain it.
#[test]
fn a_deny_root_refuses_grants_that_the_carved_deny_list_does_not_name() -> Result<()> {
    let fx = fixture()?;
    let kernel = SecurityKernel::new(TokenHost::new(SecretOwner::Bot));
    let bs_home = fx.home.join(".bot-swarm");
    let run = bs_home.join("run");
    // Created after the deny list was made, so the list does not name it.
    let other_session = run.join("s").join("othersession");
    std::fs::create_dir_all(&other_session)?;
    let grant = |path: &Path, write: bool| Grant {
        what: AccessRequest::Path {
            path: path.to_path_buf(),
            write,
        },
        scope: GrantScope::Bot,
    };
    let mut grants = base(&fx);
    grants.denied.push(run.join("admin.sock"));
    grants.deny_roots = vec![bs_home.clone()];
    grants.grants = GrantSet::new(vec![
        grant(&run, true),
        grant(&other_session, true),
        grant(&fx.home, false),
    ]);
    let ctx = context(&fx, NetworkMode::Open, None);
    let plan = kernel.plan_session(&ctx, grants.clone(), &|_| false)?;
    for path in [&run, &other_session, &fx.home] {
        assert!(
            !plan.writable.contains(path) && !plan.readable.contains(path),
            "a grant for {} must not be applied",
            path.display()
        );
        assert!(
            !plan.unix_socket_dirs.contains(path),
            "{} must not become a socket directory",
            path.display()
        );
    }
    assert_eq!(
        plan.notices
            .iter()
            .filter(|n| n.text.contains("is not applied"))
            .count(),
        3
    );

    // A workspace around the deny root is no socket directory either.
    let mut wide = context(&fx, NetworkMode::Open, None);
    wide.workspace_root = fx.home.clone();
    let plan = kernel.plan_session(&wide, grants, &|_| false)?;
    assert!(!plan.unix_socket_dirs.contains(&fx.home));
    assert!(plan.unix_socket_dirs.contains(&fx.session_tmp));
    Ok(())
}

/// What the fake upstream saw: request line and `Authorization` header of each request.
type Seen = Arc<Mutex<Vec<(String, Option<String>)>>>;

/// A local HTTP server that records each request and answers with a small JSON body.
async fn fake_upstream() -> Result<(String, Seen)> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let seen: Seen = Arc::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let recorder = Arc::clone(&seen);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let recorder = Arc::clone(&recorder);
            tokio::spawn(async move {
                let mut raw = Vec::new();
                let mut chunk = [0u8; 4096];
                while !raw.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => raw.extend_from_slice(&chunk[..n]),
                    }
                }
                let head = String::from_utf8_lossy(&raw).into_owned();
                let mut lines = head.split("\r\n");
                let request_line = lines.next().unwrap_or_default().to_owned();
                let authorization = lines
                    .find(|line| line.to_ascii_lowercase().starts_with("authorization:"))
                    .map(|line| line[14..].trim().to_owned());
                recorder
                    .lock()
                    .expect("lock")
                    .push((request_line, authorization));
                let body = br#"{"login":"from-the-fake-upstream"}"#;
                let _ = stream
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                             Content-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await;
                let _ = stream.write_all(body).await;
            });
        }
    });
    Ok((base, seen))
}

/// End to end on macOS: the real `gh`, `git` and `curl` run under Seatbelt with the kernel's
/// plan. The gateway adds the credential; the tools never hold it.
#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread")]
async fn gh_git_and_the_proxy_work_under_seatbelt_through_the_gateway() -> Result<()> {
    use bs_sandbox::{
        is_nested_seatbelt_eperm, KernelSandboxRunner, NoopScrubber, SandboxRunner, SandboxSpec,
        TextScrubber,
    };
    use bs_vault::{
        basic_authorization, token_authorization, EgressAuthorizer, EgressFuture, GatewayRoute,
        SessionGateway, SessionGatewayConfig,
    };

    let host = TokenHost::new(SecretOwner::User);
    let Some(gh) = host.system.find_host_binary("gh") else {
        eprintln!("skipping: gh is not installed");
        return Ok(());
    };
    if host.system.developer_dir().is_none() {
        eprintln!("skipping: no developer toolchain is installed");
        return Ok(());
    }
    let fx = fixture()?;
    let (upstream, seen) = fake_upstream().await?;
    let upstream_port: u16 = upstream.rsplit(':').next().unwrap_or_default().parse()?;

    // Core binds the TCP door first, so the plan knows the port.
    let tcp = std::net::TcpListener::bind("127.0.0.1:0")?;
    let gateway_endpoint = endpoint(&fx, tcp.local_addr()?.port());
    let kernel = SecurityKernel::with_builtin_extensions(host);
    let ctx = context(&fx, NetworkMode::Proxy, Some(gateway_endpoint.clone()));
    let plan = kernel.plan_session(&ctx, base(&fx), &|id| {
        id == GIT_EXTENSION_ID || id == GH_EXTENSION_ID
    })?;

    // Start the gateway the way the runtime does, with a known token and the fake upstream.
    let (routes, _) = gateway_of(&plan).expect("a gateway");
    let routes = routes
        .iter()
        .map(|route| {
            let authorization = route.credential.as_ref().map(|c| match &c.scheme {
                AuthScheme::BasicPassword { username } => {
                    basic_authorization(username, "REAL-TOKEN")
                }
                _ => token_authorization("REAL-TOKEN"),
            });
            let mut gateway_route = GatewayRoute::new(route.host.clone(), authorization);
            gateway_route.upstream_base = Some(upstream.clone());
            gateway_route
        })
        .collect();
    struct OnlyLocalhost;
    impl EgressAuthorizer for OnlyLocalhost {
        fn authorize<'a>(&'a self, host: &'a str, _port: u16) -> EgressFuture<'a> {
            Box::pin(async move { host == "localhost" })
        }
    }
    let _gateway = SessionGateway::start(
        &tokio::runtime::Handle::current(),
        SessionGatewayConfig {
            unix_socket: gateway_endpoint.socket.clone(),
            tcp_listener: Some(tcp),
            token: gateway_endpoint.token.clone(),
            routes,
            egress: Some(Arc::new(OnlyLocalhost)),
            secret_leases: None,
        },
    )?;

    let mut spec = SandboxSpec::new(&fx.workspace);
    spec.allow_network = true;
    spec.writable_paths.push(fx.workspace.clone());
    // The CLI's install folder, as the runtime grants it for a CLI binary.
    spec.readable_paths.push(PathBuf::from("/opt/homebrew"));
    spec.readable_paths.push(PathBuf::from("/usr/local"));
    plan.apply_to_spec(&mut spec);
    assert!(spec.local_network_only);

    let runner = KernelSandboxRunner::macos_seatbelt()?;
    let scrubber: Arc<dyn TextScrubber> = Arc::new(NoopScrubber);
    let sh = |script: String| {
        let (runner, spec, scrubber) = (runner.clone(), spec.clone(), Arc::clone(&scrubber));
        async move {
            runner
                .run_captured(
                    &spec,
                    Path::new("/bin/sh"),
                    &["-c".to_owned(), script],
                    scrubber,
                )
                .await
        }
    };
    let probe = sh("echo ok".to_owned()).await?;
    if is_nested_seatbelt_eperm(&probe) {
        eprintln!("skipping: running inside an outer Seatbelt sandbox");
        return Ok(());
    }

    // 1. `gh` talks to the gateway over the Unix socket and gets the upstream's answer.
    let api = sh(format!("{} api user", gh.display())).await?;
    assert_eq!(api.exit_code, Some(0), "gh must work: {}", api.stderr);
    assert!(
        api.stdout.contains("from-the-fake-upstream"),
        "{}",
        api.stdout
    );
    // The agent sees only the placeholder.
    let env = sh("echo \"$GH_TOKEN\"".to_owned()).await?;
    assert_eq!(env.stdout.trim(), gh_placeholder_token("sessiontoken"));

    // 2. Git over HTTPS goes to the gateway's URL door. The fake upstream is no git server,
    //    so git fails after the request; the request itself is what this test checks.
    let _ = sh("git ls-remote https://github.com/acme/app.git 2>&1".to_owned()).await?;

    // 3. Proxy mode: a direct connection to an outside address is blocked by the sandbox, a
    //    refused host gets 403 from the gateway, and an allowed host passes.
    let direct = sh(
        "curl -s --noproxy '*' --max-time 5 -o /dev/null -w '%{http_code}' http://1.1.1.1/; echo \" exit=$?\""
            .to_owned(),
    )
    .await?;
    assert!(
        direct.stdout.contains("000") && !direct.stdout.contains("exit=0"),
        "a direct outside connection must fail: {}",
        direct.stdout
    );
    let refused = sh(
        "curl -s --noproxy '' --max-time 10 -o /dev/null -w '%{http_code}' http://blocked.example.test/"
            .to_owned(),
    )
    .await?;
    assert_eq!(refused.stdout.trim(), "403", "{}", refused.stderr);
    let allowed = sh(format!(
        "curl -s --noproxy '' --max-time 10 http://localhost:{upstream_port}/through-proxy"
    ))
    .await?;
    assert!(
        allowed.stdout.contains("from-the-fake-upstream"),
        "an allowed host must pass the proxy: {} {}",
        allowed.stdout,
        allowed.stderr
    );
    // Review-3 S-M3: other loopback ports are closed. A local service is not reachable
    // directly unless the user granted its port.
    let direct_loopback =
        format!("curl -s --max-time 10 http://127.0.0.1:{upstream_port}/direct-loopback");
    let loopback = sh(direct_loopback.clone()).await?;
    assert!(
        !loopback.stdout.contains("from-the-fake-upstream"),
        "an ungranted loopback port must be closed: {}",
        loopback.stdout
    );
    let mut granted = spec.clone();
    granted.loopback_ports.push(upstream_port);
    let loopback = runner
        .run_captured(
            &granted,
            Path::new("/bin/sh"),
            &["-c".to_owned(), direct_loopback],
            Arc::clone(&scrubber),
        )
        .await?;
    assert!(
        loopback.stdout.contains("from-the-fake-upstream"),
        "a granted loopback port is reachable: {} {}",
        loopback.stdout,
        loopback.stderr
    );

    let seen = seen.lock().expect("lock").clone();
    let find = |needle: &str| seen.iter().find(|(line, _)| line.contains(needle));
    let (_, gh_auth) = find("GET /user ").expect("the gh request reached the upstream");
    assert_eq!(gh_auth.as_deref(), Some("token REAL-TOKEN"));
    let (_, git_auth) =
        find("/acme/app.git/info/refs").expect("the git request reached the upstream");
    assert_eq!(
        git_auth.as_deref(),
        Some(basic_authorization("x-access-token", "REAL-TOKEN").as_str())
    );
    assert!(find("/through-proxy").is_some());
    assert!(find("/direct-loopback").is_some());
    // The placeholder never reaches the upstream.
    assert!(seen
        .iter()
        .all(|(_, auth)| auth.as_deref().is_none_or(|a| !a.contains("placeholder"))));
    Ok(())
}
